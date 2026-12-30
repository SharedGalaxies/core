//! Loading-screen asset streaming (`sg.client.capability.assets_stream.v1`) end to end: a live
//! Shared Core, servers with signed asset packs, and an Origin Adapter whose clients mount them.

mod support;

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sg_adapter_common::client::ClientError;
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::content_catalog::{classic_base_catalog, TemplateKind};
use sg_adapter_common::entry::ExitReason;
use sg_adapter_restoration::link::{
    full_client_support, EntryAdmission, LinkError, LinkEvent, SharedCoreLink,
};
use sg_adapter_restoration::presentation::{PresentedCharacter, Presenter};
use sg_adapter_restoration::streaming::{AssetStreamingConfig, MountRequest};
use sg_adapter_restoration::test_adapter::{
    Action, RunningAdapter, TestAdapter, TestAdapterConfig, Turn, View,
};
use sg_adapter_restoration::test_client::Place;
use sg_assets::{
    decode_verifying_key, encode_verifying_key, swg_crc32_normalized, AssetCache, AssetFetcher,
    AssetManifest, AssetSettler, BundleBuildConfig, BundleBuilder, CacheConfig, DevAssetServer,
    FetchPolicy, ManifestSigner, ManifestTemplateKind, ManifestTrustStore, SignedAssetManifest,
    StreamManifestDescriptor,
};
use sg_gateway::{
    AdapterConnection, Frame, GatewayConfig, GatewayHandler, GatewayServer, SpaceGatewayHandler,
};
use sg_modules::{
    AssetPackRequirement, SignedManifestRef, SpaceRequirements, ASSETS_CLASSIC_BASE_V1,
    SYS_ASSETS_STREAM_V1, SYS_DOUBLE_HOOKS_V1, SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    AdapterHello, AssetPackClaim, CharacterShell, ClientSupport, ErrorCode, ErrorResponse,
    MoveIntent, Payload, SceneEntity, SpatialChat, Transform, WearableSlot,
};
use sg_script::Program;
use sg_space::{SpaceConfig, SpaceManager, SpacePolicy, VisitTokenVerifier};
use support::{
    admission, admission_to, cantina_space, core_client, handler, host_scripted_spaces,
    host_with_policy, issuer, one_script, within, CANTINA, GALAXY,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};

const LOWLIGHT: &str = "lowlight";
const MARKET: &str = "market";
const FESTIVAL_PACK: &str = "lowlight.shared.assets.festival_wear.v1";
const FESTIVAL_ROBE_CANONICAL: &str = "object/tangible/wearables/robe/shared_festival.iff";
const FESTIVAL_ROBE_MOUNTED: &str =
    "shared/lowlight/object/tangible/wearables/robe/shared_festival.iff";

static DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let n = DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "sg-asset-streaming-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn make_iff_chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(tag);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn make_iff_form(form_type: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    let body_len: usize = 4 + children.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(8 + body_len);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.extend_from_slice(form_type);
    for child in children {
        out.extend_from_slice(child);
    }
    out
}

struct FestivalFixture {
    _root: TempDir,
    server: DevAssetServer,
    signer: ManifestSigner,
    manifest_url: String,
    signature: String,
    catalog_hash: String,
    mounted_crc: u32,
    manifest: AssetManifest,
}

impl FestivalFixture {
    async fn start() -> Self {
        Self::declaring(FESTIVAL_ROBE_CANONICAL).await
    }

    /// A signed pack whose one template is a wearable at `canonical_path`.
    async fn declaring(canonical_path: &str) -> Self {
        Self::published_by(LOWLIGHT, FESTIVAL_PACK, canonical_path).await
    }

    async fn published_by(publisher: &str, pack: &str, canonical_path: &str) -> Self {
        Self::textured(publisher, pack, canonical_path, b"DDS festival-texture").await
    }

    async fn textured(publisher: &str, pack: &str, canonical_path: &str, texture: &[u8]) -> Self {
        let root = TempDir::new("dev-assets");
        let server = DevAssetServer::bind_loopback(root.0.clone()).await.unwrap();
        let signer = ManifestSigner::from_seed([0x5a; 32]);
        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let mut cfg = BundleBuildConfig::new(
            pack,
            publisher,
            format!("{}/blobs", server.base_url()),
            now_unix.saturating_sub(10),
        );
        cfg.expires_at_unix = Some(now_unix + 3600);
        cfg.allow_loopback_http = true;

        let robe_iff = make_iff_form(
            b"SHOT",
            &[
                make_iff_form(
                    b"DERV",
                    &[make_iff_chunk(
                        b"XXXX",
                        b"object/tangible/wearables/robe/shared_robe_base.iff\0",
                    )],
                ),
                make_iff_chunk(
                    b"XXXX",
                    b"appearanceFilename\0\x01appearance/festival_robe.apt\0",
                ),
            ],
        );
        let apt_iff = make_iff_form(
            b"APT ",
            &[make_iff_chunk(
                b"NAME",
                b"appearance/mesh/festival_robe_l0.msh\0",
            )],
        );
        let msh_iff = make_iff_form(
            b"MESH",
            &[make_iff_form(
                b"SPS ",
                &[make_iff_chunk(b"NAME", b"texture/festival_robe.dds\0")],
            )],
        );

        let mut builder = BundleBuilder::new(cfg).unwrap();
        builder
            .add_template(canonical_path, ManifestTemplateKind::Wearable, robe_iff)
            .unwrap()
            .add_file("appearance/festival_robe.apt", apt_iff)
            .unwrap()
            .add_file("appearance/mesh/festival_robe_l0.msh", msh_iff)
            .unwrap()
            .add_file("texture/festival_robe.dds", texture.to_vec())
            .unwrap();

        let built = builder.build(&signer).unwrap();
        DevAssetServer::stage_built_pack(&root.0, "festival_wear", &built).unwrap();

        let manifest_url = server.manifest_url("festival_wear");
        let signature = built.signed_manifest.signature.clone();
        let catalog_hash = built
            .signed_manifest
            .manifest
            .catalog_hash()
            .expect("festival manifest declares a template");
        let mounted_crc = swg_crc32_normalized(&format!("shared/{publisher}/{canonical_path}"));
        assert_eq!(
            built.signed_manifest.manifest.templates[0].mounted_crc,
            mounted_crc
        );

        Self {
            _root: root,
            server,
            signer,
            manifest_url,
            signature,
            catalog_hash,
            mounted_crc,
            manifest: built.signed_manifest.manifest,
        }
    }

    fn trust_store(&self) -> ManifestTrustStore {
        ManifestTrustStore::empty()
            .with_origin_key(&self.manifest.origin_galaxy_id, self.signer.verifying_key())
            .unwrap()
    }

    fn signed(&self) -> SignedAssetManifest {
        SignedAssetManifest {
            manifest: self.manifest.clone(),
            signature: self.signature.clone(),
        }
    }

    /// The claims of a client that has this version of the pack as a mod.
    fn as_mod(&self) -> Vec<AssetPackClaim> {
        let mut claims = installed(&self.catalog_hash);
        claims.push(AssetPackClaim {
            pack_id: self.manifest.asset_pack_id.to_string(),
            catalog_hash: self.manifest.files_hash(),
        });
        claims
    }

    /// The Shared Space, for which the hash of the files is the version of the pack.
    fn space_pinned_by_files(&self) -> SpaceConfig {
        let mut space = self.space_config(16);
        space.requirements.asset_packs[1].catalog_hash = Some(self.manifest.files_hash());
        space
    }

    /// The pack as an Origin Galaxy publishes it, for whoever wants it.
    fn published(&self) -> sg_proto::StreamManifestDescriptor {
        sg_proto::StreamManifestDescriptor {
            pack_id: self.manifest.asset_pack_id.to_string(),
            manifest_url: self.manifest_url.clone(),
            signature: self.signature.clone(),
            ..Default::default()
        }
    }

    fn space_config(&self, max_visitors: usize) -> SpaceConfig {
        self.space_config_at(&self.manifest_url, max_visitors)
    }

    fn space_config_at(&self, manifest_url: &str, max_visitors: usize) -> SpaceConfig {
        let manifest_ref =
            SignedManifestRef::new_loopback_http(manifest_url, &self.signature).unwrap();
        let mut space = cantina_space(CANTINA, &[], &[], &[]);
        space.max_visitors = max_visitors;
        space.requirements = SpaceRequirements::new(
            [SYS_SPATIAL_V1],
            [
                AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1),
                AssetPackRequirement::streamable(FESTIVAL_PACK, manifest_ref)
                    .with_catalog_hash(&self.catalog_hash),
            ],
        );
        space
    }
}

/// The admission of someone from Lowlight in the festival robe, between a classic shirt and boots.
fn dressed_up(character: &str) -> EntryAdmission {
    let worn = [
        (ASSETS_CLASSIC_BASE_V1, WEARABLE_SHIRT),
        (FESTIVAL_PACK, FESTIVAL_ROBE_CANONICAL),
        (ASSETS_CLASSIC_BASE_V1, WEARABLE_BOOTS),
    ];
    let wearables = worn.map(|(pack, template)| WearableSlot {
        asset_pack_id: pack.into(),
        template_path: template.into(),
        customization_vars: BTreeMap::new(),
    });
    EntryAdmission {
        shell: CharacterShell {
            canonical_character_id: character.into(),
            origin_galaxy_id: LOWLIGHT.into(),
            display_name: character.to_uppercase(),
            species_template: SPECIES_TWILEK_FEMALE.into(),
            scale: 1.0,
            wearables: wearables.into(),
            ..Default::default()
        },
        ..admission(LOWLIGHT, character)
    }
}

/// Remote visitor from `lowlight` wearing the custom festival robe plus classic shirt & boots.
struct LowlightWitness {
    link: SharedCoreLink,
    client: ClientSupport,
    /// Where the witness arrived, by visit.
    visits: Vec<(u64, Transform)>,
    joined_visits: Vec<u64>,
}

impl LowlightWitness {
    async fn join(core: &GatewayServer, festival: &FestivalFixture) -> Self {
        Self::join_publishing(core, festival, None).await
    }

    async fn join_publishing(
        core: &GatewayServer,
        festival: &FestivalFixture,
        published: Option<sg_proto::StreamManifestDescriptor>,
    ) -> Self {
        let mut catalog = classic_base_catalog();
        catalog.register_with_crc(
            FESTIVAL_PACK,
            FESTIVAL_ROBE_CANONICAL,
            festival.mounted_crc,
            TemplateKind::Wearable,
        );
        let cfg = core_client(core, LOWLIGHT)
            .with_asset_packs([ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK])
            .with_published_packs(published);
        // Its client has the pack in this version, by either fingerprint.
        let hashes = [
            festival.catalog_hash.clone(),
            festival.manifest.files_hash(),
        ];
        let mut client = full_client_support(&cfg, &catalog);
        client
            .asset_packs
            .extend(hashes.map(|catalog_hash| AssetPackClaim {
                pack_id: FESTIVAL_PACK.into(),
                catalog_hash,
            }));
        let mut witness = Self {
            link: SharedCoreLink::connect(cfg, &catalog).await.unwrap(),
            client,
            visits: Vec::new(),
            joined_visits: Vec::new(),
        };
        witness.enter("vex").await;
        witness
    }

    async fn enter(&mut self, character: &str) {
        let entry = EntryAdmission {
            client: Some(self.client.clone()),
            ..dressed_up(character)
        };
        self.link.begin_entry(&entry, false).await.unwrap();
        self.link.request_entry(character).await.unwrap();
        loop {
            match within("lowlight witness enters", self.link.next_event()).await {
                LinkEvent::Entered(entered) => {
                    self.visits.push((entered.visit_id, entered.transform));
                    break;
                }
                LinkEvent::Returned(action) => panic!("witness rejected: {action:?}"),
                LinkEvent::CoreLost(_) => panic!("core lost"),
                _ => {}
            }
        }
    }

    /// Waits until a visitor is heard to say `text`.
    async fn hear(&mut self, text: &str) {
        loop {
            if let LinkEvent::Frame {
                payload: Payload::SpatialChat(chat),
                ..
            } = within("speech", self.link.next_event()).await
            {
                if chat.text == text {
                    return;
                }
            }
        }
    }

    /// Paces to and fro at 10 Hz and answers whatever it hears, for ever.
    async fn pace_and_answer(mut self) {
        let (visit_id, start) = self.visits[0];
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        for client_seq in 1.. {
            loop {
                tokio::select! {
                    _ = ticks.tick() => break,
                    event = self.link.next_event() => match event {
                        LinkEvent::Frame { payload: Payload::SpatialChat(chat), .. } => {
                            let text = format!("re: {}", chat.text);
                            let answer = SpatialChat { text, ..Default::default() };
                            self.link.send(visit_id, answer).await;
                        }
                        LinkEvent::CoreLost(_) => return,
                        _ => {}
                    }
                }
            }
            let step = if client_seq % 2 == 0 { 0.0 } else { 0.1 };
            let intent = MoveIntent {
                client_seq,
                target: Some(Transform {
                    z: start.z + step,
                    ..start
                }),
                speed: 1.0,
            };
            self.link.send(visit_id, intent).await;
        }
    }

    async fn drain(&mut self, window: Duration) {
        let deadline = tokio::time::Instant::now() + window;
        while let Ok(event) = tokio::time::timeout_at(deadline, self.link.next_event()).await {
            if let LinkEvent::Frame {
                payload: Payload::VisitorJoined(joined),
                ..
            } = event
            {
                if let Some(visitor) = joined.visitor {
                    self.joined_visits.push(visitor.visit_id);
                }
            }
        }
    }

    async fn wait_for_joined(&mut self, visit_id: u64) {
        if self.joined_visits.contains(&visit_id) {
            return;
        }
        let found = timeout(Duration::from_secs(5), async {
            loop {
                match self.link.next_event().await {
                    LinkEvent::Frame {
                        payload: Payload::VisitorJoined(joined),
                        ..
                    } => {
                        if let Some(visitor) = joined.visitor {
                            self.joined_visits.push(visitor.visit_id);
                            if visitor.visit_id == visit_id {
                                return;
                            }
                        }
                    }
                    LinkEvent::CoreLost(_) => panic!("core lost while waiting for VisitorJoined"),
                    _ => {}
                }
            }
        })
        .await;
        assert!(
            found.is_ok(),
            "timed out waiting for VisitorJoined({visit_id})"
        );
    }
}

/// A galaxy without a game, whose visitors have whatever game client a test says.
struct Peer {
    adapter: RunningAdapter,
    /// How many turns are of no interest any more.
    passed: usize,
}

impl Peer {
    /// Connects as soon as the Shared Core is done with an earlier peer of the same galaxy.
    async fn connect(config: TestAdapterConfig) -> Self {
        let duplicate = ErrorCode::DuplicateOriginGalaxy;
        let connected = async {
            loop {
                match TestAdapter::connect(config.clone()).await {
                    Err(LinkError::Unavailable(ClientError::HandshakeRejected(error)))
                        if error.code() == duplicate =>
                    {
                        sleep(Duration::from_millis(1)).await;
                    }
                    connected => return connected.unwrap(),
                }
            }
        };
        let adapter = within("the connection", connected).await;
        Self {
            adapter: RunningAdapter::start(adapter),
            passed: 0,
        }
    }

    async fn admit(&self, admission: &EntryAdmission) {
        let mut adapter = self.adapter.lock().await;
        adapter.enter(admission).await.unwrap();
    }

    /// Sends a character into the cantina. Its client has the asset packs of the galaxy if `claims`
    /// name none, and only speaks of what every client can do if there are no `capabilities`.
    async fn enter(
        &self,
        character: &str,
        capabilities: Vec<String>,
        mut claims: Vec<AssetPackClaim>,
    ) {
        if claims.is_empty() {
            let adapter = self.adapter.lock().await;
            claims.clone_from(&adapter.default_client().asset_packs);
        }
        let capabilities = if capabilities.is_empty() {
            vec![SYS_SPATIAL_V1.into()]
        } else {
            capabilities
        };
        let admission = EntryAdmission {
            client: Some(ClientSupport {
                capabilities,
                asset_packs: claims,
            }),
            ..admission(GALAXY, character)
        };
        self.admit(&admission).await;
    }

    /// What has happened on the way of `character`.
    async fn turns(&self, character: &str) -> Vec<Turn> {
        let adapter = self.adapter.lock().await;
        let turns = adapter.turns()[self.passed..].iter();
        let turns = turns.filter(|(whose, _)| whose == character);
        turns.map(|(_, turn)| turn.clone()).collect()
    }

    /// Waits for a turn on the way of `character`.
    async fn wait<T>(&self, what: &str, character: &str, fits: impl Fn(&Turn) -> Option<T>) -> T {
        let look = |adapter: &TestAdapter| {
            let mut turns = adapter.turns()[self.passed..].iter();
            turns.find_map(|(whose, turn)| fits(turn).filter(|_| whose == character))
        };
        self.adapter
            .until(&format!("{character} {what}"), look)
            .await
    }

    /// What the client of `character` is told to mount.
    async fn request(&self, character: &str) -> MountRequest {
        self.wait("is to mount packs", character, |turn| match turn {
            Turn::Prepare(request) => Some(request.clone()),
            _ => None,
        })
        .await
    }

    /// The id of what the client of `character` is told to mount.
    async fn prepare(&self, character: &str) -> u64 {
        self.request(character).await.id
    }

    /// The same with the packs, and whether each is optional.
    async fn asked_for(&self, character: &str) -> (u64, Vec<(String, bool)>) {
        let request = self.request(character).await;
        let packs = request.manifests.into_iter();
        let packs = packs.map(|manifest| (manifest.pack_id, manifest.optional));
        (request.id, packs.collect())
    }

    async fn was_asked(&self, character: &str) -> bool {
        let turns = self.turns(character).await;
        turns.iter().any(|turn| matches!(turn, Turn::Prepare(_)))
    }

    async fn has_arrived(&self, character: &str) -> bool {
        self.turns(character).await.contains(&Turn::Arrived)
    }

    async fn mounted(&self, character: &str, id: u64, packs: &[&str]) -> bool {
        let packs: Vec<String> = packs.iter().map(|pack| (*pack).to_owned()).collect();
        let mut adapter = self.adapter.lock().await;
        adapter.assets_ready(character, id, &packs)
    }

    async fn assets_ready(&self, character: &str, id: u64) -> bool {
        self.mounted(character, id, &[FESTIVAL_PACK]).await
    }

    async fn assets_failed(&self, character: &str, id: u64, reason: &str) -> bool {
        let mut adapter = self.adapter.lock().await;
        adapter.assets_failed(character, id, reason)
    }

    /// Waits until `character` arrives, and reports its client as loaded.
    async fn load(&self, character: &str) {
        self.wait("arrives", character, |turn| {
            matches!(turn, Turn::Arrived).then_some(())
        })
        .await;
        assert!(self.adapter.lock().await.ready(character).await);
    }

    async fn say(&self, character: &str, text: &str) {
        self.adapter.act(character, Action::Say(text.into())).await;
    }

    async fn leave(&self, character: &str) {
        assert!(self.adapter.lock().await.leave(character));
    }

    /// Why `character` goes home.
    async fn returned(&self, character: &str) -> ExitReason {
        self.wait("goes home", character, |turn| match turn {
            Turn::Returned(action) => Some(action.reason.clone()),
            _ => None,
        })
        .await
    }

    /// Why `character` was not let in.
    async fn rejected(&self, character: &str) -> String {
        match self.returned(character).await {
            ExitReason::EntryRejected { reason } => reason,
            other => panic!("{character} went home for another reason: {other:?}"),
        }
    }

    /// The packs that the client of `character` does not need any more.
    async fn unmounted(&self, character: &str) -> Vec<String> {
        self.wait("can unmount packs", character, |turn| match turn {
            Turn::Unmount(packs) => Some(packs.clone()),
            _ => None,
        })
        .await
    }

    /// The outfit in which the client of `character`, who is there, shows somebody else.
    async fn worn(&self, character: &str, name: &str) -> (Vec<String>, Vec<u32>) {
        let look = |adapter: &TestAdapter| {
            let view = adapter.view(character);
            let shown = view.named(name).filter(|_| view.is_there);
            shown.map(|(_, other)| outfit_of(&other.looks))
        };
        let what = format!("{character} to see {name}");
        self.adapter.until(&what, look).await
    }

    async fn view(&self, character: &str) -> View {
        self.adapter.view(character).await
    }

    /// Passes over everything that has happened.
    async fn clear_seen(&mut self) {
        self.passed = self.adapter.lock().await.turns().len();
    }

    async fn shutdown(self) {
        self.adapter.stop().await;
    }
}

fn streaming_config(
    core: &GatewayServer,
    festival: &FestivalFixture,
    prepare_timeout: Duration,
) -> TestAdapterConfig {
    TestAdapterConfig {
        prepare_timeout,
        asset_streaming: AssetStreamingConfig {
            enabled: true,
            trust_store: festival.trust_store(),
            allow_loopback_http_manifests: true,
            preverified_manifests: Vec::new(),
        },
        ..TestAdapterConfig::classic(core_client(core, GALAXY))
    }
}

#[tokio::test]
async fn unpatched_client_is_rejected_with_admission_rejected_for_missing_streamed_pack() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let mut witness = LowlightWitness::join(&core, &festival).await;
    let config = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(config).await;

    // Unpatched client advertises only sg.shared.capability.spatial.v1 (no
    // sg.client.capability.assets_stream.v1).
    peer.enter("han", vec![SYS_SPATIAL_V1.into()], Vec::new())
        .await;
    let reason = peer.rejected("han").await;
    assert!(reason.contains(FESTIVAL_PACK), "{reason}");
    let refusals = peer.adapter.lock().await.take_refusals();
    let [(character, refusal)] = refusals.as_slice() else {
        panic!("expected one refusal, got {refusals:?}");
    };
    assert_eq!(character, "han");
    assert_eq!(refusal.code(), ErrorCode::AdmissionRejected);
    assert!(refusal.message.contains(FESTIVAL_PACK), "{refusal:?}");

    witness.drain(Duration::from_millis(150)).await;
    assert!(witness.joined_visits.is_empty());
    let turns = peer.turns("han").await;
    assert!(
        matches!(turns[..], [Turn::Returned(_)]),
        "unpatched rejection must neither mount, place nor unmount: {turns:#?}"
    );

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn streaming_client_mounts_a_pack_sees_who_wears_it_and_unmounts_on_leave_and_core_loss() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let mut witness = LowlightWitness::join(&core, &festival).await;
    let config = streaming_config(&core, &festival, Duration::from_secs(30));
    let mut peer = Peer::connect(config).await;

    // 1. Streaming-capable client enters.
    peer.enter("han", streaming(), Vec::new()).await;
    let request = peer.request("han").await;
    assert_eq!(request.space_id, CANTINA);
    assert!(request.deadline_ms > 0);
    let manifests = request.manifests;
    assert_eq!(manifests.len(), 1);
    assert_eq!(manifests[0].pack_id, FESTIVAL_PACK);
    assert_eq!(manifests[0].origin_galaxy_id, LOWLIGHT);
    assert_eq!(manifests[0].namespace_prefix, "shared/lowlight/");
    assert_eq!(manifests[0].manifest_url, festival.manifest_url);
    assert_eq!(manifests[0].signature, festival.signature);
    assert_eq!(
        manifests[0].pinned_public_keys_b64,
        vec![encode_verifying_key(&festival.signer.verifying_key())]
    );

    // Han must NOT arrive until the client has mounted the pack.
    sleep(Duration::from_millis(100)).await;
    assert!(!peer.has_arrived("han").await);

    // Run real AssetSettler against DevAssetServer with what the client was told.
    let cache_dir = TempDir::new("client-cache");
    let cache = AssetCache::open(CacheConfig::new(&cache_dir.0)).unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache, fetcher);
    let mut client_trust = ManifestTrustStore::empty();
    for key_b64 in &manifests[0].pinned_public_keys_b64 {
        let vk = decode_verifying_key(key_b64).unwrap();
        client_trust
            .pin_origin_key(&manifests[0].origin_galaxy_id, vk)
            .unwrap();
    }
    let settled = settler
        .settle(
            &[StreamManifestDescriptor {
                pack_id: manifests[0].pack_id.clone(),
                manifest_url: manifests[0].manifest_url.clone(),
                signature: manifests[0].signature.clone(),
                origin_galaxy_id: Some(manifests[0].origin_galaxy_id.clone()),
            }],
            &client_trust,
            Duration::from_secs(10),
        )
        .await
        .expect("client settlement succeeds against DevAssetServer");
    assert_eq!(settled.packs.len(), 1);
    assert_eq!(settled.packs[0].templates.len(), 1);
    assert_eq!(
        settled.packs[0].templates[0].mounted_path,
        FESTIVAL_ROBE_MOUNTED
    );
    assert_eq!(
        settled.packs[0].templates[0].mounted_crc,
        festival.mounted_crc
    );

    // 2. The client has mounted the pack -> Han arrives and sees Vex.
    assert!(peer.assets_ready("han", request.id).await);
    peer.wait("arrives", "han", |turn| {
        matches!(turn, Turn::Arrived).then_some(())
    })
    .await;
    // Classic species keeps its path; zero dropped wearables; exact mounted path & CRC!
    let view = peer.view("han").await;
    let (_, vex) = view.named("VEX").unwrap();
    assert_eq!(vex.looks.species_path, SPECIES_TWILEK_FEMALE);
    assert_eq!(vex.looks.dropped, []);
    let worn = outfit_of(&vex.looks);
    assert_eq!(worn, outfit(FESTIVAL_ROBE_MOUNTED));
    assert_eq!(worn.1[1], festival.mounted_crc);

    // Witness must NOT see VisitorJoined until the client has loaded!
    witness.drain(Duration::from_millis(120)).await;
    assert!(
        witness.joined_visits.is_empty(),
        "VisitorJoined arrived before VisitReady"
    );

    // 3. The client has loaded -> Shared Core announces VisitorJoined.
    peer.load("han").await;
    witness.wait_for_joined(view.visit_id).await;

    // 4. Han leaves -> goes home, and the client can unmount the pack.
    peer.clear_seen().await;
    peer.leave("han").await;
    assert_eq!(peer.returned("han").await, ExitReason::LeaveSpace);
    assert_eq!(peer.unmounted("han").await, [FESTIVAL_PACK]);
    settler.release_lease(settled.lease_id);

    // 5. A second visitor enters; then the Shared Core shuts down -> home and unmount as well!
    peer.clear_seen().await;
    peer.enter("leia", streaming(), Vec::new()).await;
    let preparation_id = peer.prepare("leia").await;
    peer.assets_ready("leia", preparation_id).await;
    peer.load("leia").await;

    peer.clear_seen().await;
    core.shutdown().await;
    assert_eq!(peer.returned("leia").await, ExitReason::CoreDisconnected);
    assert_eq!(peer.unmounted("leia").await, [FESTIVAL_PACK]);

    peer.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn assets_failed_rolls_back_cleanly_without_announcing_visitor_joined() {
    let festival = FestivalFixture::start().await;
    // Capacity = 2: 1 witness + 1 visitor slot so any leaked visit would trigger SpaceFull!
    let core = host_with_policy([festival.space_config(2)], SpacePolicy::default(), |c| c).await;
    let mut witness = LowlightWitness::join(&core, &festival).await;
    let config = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(config).await;

    peer.enter("han", streaming(), Vec::new()).await;
    let preparation_id = peer.prepare("han").await;
    peer.assets_failed("han", preparation_id, "disk quota exceeded")
        .await;
    assert_eq!(peer.rejected("han").await, "disk quota exceeded");
    assert_eq!(peer.unmounted("han").await, [FESTIVAL_PACK]);
    assert!(!peer.has_arrived("han").await);

    witness.drain(Duration::from_millis(150)).await;
    assert!(
        witness.joined_visits.is_empty(),
        "VisitorJoined must never be announced after a failure"
    );

    // Verify zero leaked visit capacity: Leia immediately enters the sole remaining slot.
    peer.enter("leia", streaming(), Vec::new()).await;
    peer.prepare("leia").await;

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn prepare_timeout_expires_cleanly_without_leaking_visit_or_announcing_joined() {
    let festival = FestivalFixture::start().await;
    let short_timeout = Duration::from_millis(250);
    let policy = SpacePolicy::default().with_prepare_timeout(short_timeout);
    // Capacity = 2: 1 witness + 1 visitor slot.
    let core = host_with_policy([festival.space_config(2)], policy, |c| c).await;
    let mut witness = LowlightWitness::join(&core, &festival).await;
    let peer = Peer::connect(streaming_config(&core, &festival, short_timeout)).await;

    peer.enter("han", streaming(), Vec::new()).await;
    peer.prepare("han").await;
    // Do NOT report anything: let prepare_timeout expire.
    peer.rejected("han").await;
    assert_eq!(peer.unmounted("han").await, [FESTIVAL_PACK]);
    assert!(!peer.has_arrived("han").await);

    witness.drain(Duration::from_millis(150)).await;
    assert!(
        witness.joined_visits.is_empty(),
        "VisitorJoined must never be announced after prepare_timeout"
    );

    // Verify capacity was released cleanly by entering Leia.
    peer.enter("leia", streaming(), Vec::new()).await;
    peer.prepare("leia").await;

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn fast_path_mounts_nothing_when_visitor_already_holds_pack_locally() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;

    // Configure an adapter + presenter that already holds lowlight.shared.assets.festival_wear.v1
    // locally.
    let mut catalog = classic_base_catalog();
    catalog.register_with_crc(
        FESTIVAL_PACK,
        FESTIVAL_ROBE_CANONICAL,
        festival.mounted_crc,
        TemplateKind::Wearable,
    );
    let packs = catalog.pack_ids();
    let presenter = Presenter::new(catalog, packs, SPECIES_HUMAN_MALE).unwrap();

    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    cfg.shared_core = cfg
        .shared_core
        .with_asset_packs([ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK]);
    cfg.presenter = presenter;

    let peer = Peer::connect(cfg).await;
    let claims = installed(&festival.catalog_hash);
    peer.enter("han", streaming(), claims).await;

    // Fast path goes straight to the arrival with nothing to mount!
    peer.load("han").await;
    assert!(!peer.was_asked("han").await);

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

fn streaming() -> Vec<String> {
    vec![SYS_SPATIAL_V1.into(), SYS_ASSETS_STREAM_V1.into()]
}

/// The claims of a client that has the festival pack installed in the version with `hash`.
fn installed(hash: &str) -> Vec<AssetPackClaim> {
    [(ASSETS_CLASSIC_BASE_V1, ""), (FESTIVAL_PACK, hash)]
        .map(|(pack_id, catalog_hash)| AssetPackClaim {
            pack_id: pack_id.into(),
            catalog_hash: catalog_hash.into(),
        })
        .into()
}

/// The claims of a client with nothing but the classic content.
fn classic_only() -> Vec<AssetPackClaim> {
    installed("")[..1].to_vec()
}

/// A streaming adapter for a galaxy that also distributes the festival pack with its own client,
/// under the canonical paths.
fn config_with_installed_festival(
    core: &GatewayServer,
    festival: &FestivalFixture,
    prepare_timeout: Duration,
) -> TestAdapterConfig {
    let mut cfg = streaming_config(core, festival, prepare_timeout);
    cfg.presenter = cfg.presenter.with_installed(&festival.manifest).unwrap();
    cfg.shared_core = cfg
        .shared_core
        .with_asset_packs([ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK]);
    cfg
}

/// The robe between shirt and boots, with their CRCs.
fn outfit(robe: &str) -> (Vec<String>, Vec<u32>) {
    let paths = [WEARABLE_SHIRT, robe, WEARABLE_BOOTS];
    let crcs = paths.map(swg_crc32_normalized);
    (paths.map(str::to_owned).into(), crcs.into())
}

/// The same of somebody as a client shows them.
fn outfit_of(looks: &PresentedCharacter) -> (Vec<String>, Vec<u32>) {
    let worn = looks.wearables.iter();
    worn.map(|worn| (worn.template_path.clone(), worn.template_crc))
        .unzip()
}

#[tokio::test]
async fn a_manifest_server_that_stalls_holds_up_nobody_but_the_visitor_who_needs_it() {
    let festival = FestivalFixture::start().await;
    // Accepts connections and never says anything.
    let silent = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/manifest.json", silent.local_addr().unwrap());
    let stalling = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
        }
    });
    // An adapter that is silent for as long as the fetch takes would be cut off.
    let space = festival.space_config_at(&url, 16);
    let core = host_with_policy([space], SpacePolicy::default(), |mut config| {
        config.heartbeat_interval = Duration::from_millis(100);
        config.idle_timeout = Duration::from_millis(700);
        config
    })
    .await;
    let vex = LowlightWitness::join(&core, &festival).await;
    let pacing = tokio::spawn(vex.pace_and_answer());
    let prepare_timeout = Duration::from_millis(1_500);
    let cfg = config_with_installed_festival(&core, &festival, prepare_timeout);
    let peer = Peer::connect(cfg).await;

    // Han has the pack installed, so that nothing has to be fetched.
    let claims = installed(&festival.catalog_hash);
    peer.enter("han", vec![SYS_SPATIAL_V1.into()], claims).await;
    peer.load("han").await;
    let shown = peer.view("han").await;
    let (vex, _) = shown.named("VEX").unwrap();

    let entered_at = Instant::now();
    peer.enter("leia", streaming(), classic_only()).await;
    let mut moved_at = vec![entered_at];
    let mut place = shown.others[&vex].place;
    let mut said = 0;
    let mut spoke_at = entered_at;
    let returned_at = loop {
        if spoke_at.elapsed() > Duration::from_millis(100) {
            spoke_at = Instant::now();
            peer.say("han", &format!("line {said}")).await;
            let step = Action::Move {
                place: Place {
                    yaw: said as f32 * 0.1,
                    ..shown.place
                },
                speed: 1.0,
            };
            peer.adapter.act("han", step).await;
            said += 1;
        }
        sleep(Duration::from_millis(5)).await;
        assert!(entered_at.elapsed() < prepare_timeout * 3, "Leia is stuck");
        let now = peer.view("han").await.others[&vex].place;
        if now != place {
            place = now;
            moved_at.push(Instant::now());
        }
        match &peer.turns("leia").await[..] {
            [] => {}
            [Turn::Returned(action)] => {
                let rejected = matches!(action.reason, ExitReason::EntryRejected { .. });
                assert!(rejected, "{action:?}");
                break entered_at.elapsed();
            }
            turns => panic!("Leia has nothing to mount or unmount: {turns:?}"),
        }
    };
    let chat = peer.view("han").await.chat;
    let answers = chat.iter().filter(|(speaker, _)| *speaker == vex);
    let answers: Vec<_> = answers.map(|(_, text)| text).collect();
    assert!(answers.iter().all(|text| text.starts_with("re: line ")));
    let answers = answers.len();
    let slack = Duration::from_millis(500);
    assert!(
        (prepare_timeout - slack..prepare_timeout + slack).contains(&returned_at),
        "returned after {returned_at:?}"
    );
    let gaps = moved_at.windows(2).map(|pair| pair[1] - pair[0]);
    let longest = gaps.max().unwrap();
    assert!(longest < Duration::from_millis(600), "{longest:?}");
    assert!(moved_at.len() > 8, "only {} moves", moved_at.len());
    assert!(answers > 5, "only {answers} answers to {said} lines");

    // Han is still there afterwards.
    assert_eq!(peer.turns("han").await, [Turn::Arrived]);
    peer.say("han", "still here").await;
    let answered = |adapter: &TestAdapter| {
        let mut chat = adapter.view("han").chat.into_iter();
        chat.find(|(_, text)| text == "re: still here")
    };
    peer.adapter.until("an answer to Han", answered).await;

    pacing.abort();
    stalling.abort();
    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn rules_are_there_when_a_client_has_its_packs() {
    let festival = FestivalFixture::start().await;
    let source = "require('sg.server.capability.double_hooks.v1').add_rules{ { block = true, notice = 'No.' } }";
    let program = Program::new([one_script("rules", source)], &BTreeMap::new()).unwrap();
    let mut space = festival.space_config(16);
    space
        .requirements
        .requires
        .insert(SYS_DOUBLE_HOOKS_V1.into());
    let core = host_scripted_spaces([(space, program)], SpacePolicy::default()).await;
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    cfg.shared_core = cfg.shared_core.with_handler(SYS_DOUBLE_HOOKS_V1);
    let peer = Peer::connect(cfg).await;

    let mut capabilities = streaming();
    capabilities.push(SYS_DOUBLE_HOOKS_V1.into());
    peer.enter("han", capabilities, Vec::new()).await;
    let preparation_id = peer.prepare("han").await;
    // Long enough for the Shared Core to say what it has to say.
    sleep(Duration::from_millis(100)).await;
    assert!(!peer.has_arrived("han").await);
    peer.assets_ready("han", preparation_id).await;
    peer.load("han").await;
    let rules = peer.view("han").await.rules;
    let [rule] = rules.as_slice() else {
        panic!("expected one rule, got {rules:?}");
    };
    assert_eq!((rule.block, &*rule.notice), (true, "No."));

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn an_outdated_local_copy_does_not_replace_streaming() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;

    let outdated = format!("sha256:{}", "0".repeat(64));
    for (character, hash) in [("han", outdated.as_str()), ("leia", "")] {
        peer.enter(character, streaming(), installed(hash)).await;
        let preparation_id = peer.prepare(character).await;
        assert!(!peer.has_arrived(character).await);
        peer.assets_ready(character, preparation_id).await;
        peer.load(character).await;
    }

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn late_reports_about_assets_change_nothing() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let mut witness = LowlightWitness::join(&core, &festival).await;
    let cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    let mut peer = Peer::connect(cfg).await;

    // The first attempt fails, and the second is under way when more news of the first arrives.
    peer.enter("han", streaming(), Vec::new()).await;
    let first = peer.prepare("han").await;
    peer.assets_failed("han", first, "no network").await;
    assert_eq!(peer.rejected("han").await, "no network");
    assert_eq!(peer.unmounted("han").await, [FESTIVAL_PACK]);
    peer.clear_seen().await;
    peer.enter("han", streaming(), Vec::new()).await;
    let second = peer.prepare("han").await;
    assert_ne!(first, second);
    assert!(!peer.assets_failed("han", first, "no network").await);
    assert!(!peer.assets_ready("han", first).await);
    sleep(Duration::from_millis(150)).await;
    let turns = peer.turns("han").await;
    assert!(matches!(turns[..], [Turn::Prepare(_)]), "{turns:?}");
    peer.assets_ready("han", second).await;
    peer.load("han").await;
    peer.say("han", "made it").await;
    witness.hear("made it").await;

    // Nor can a report end or repeat a visit that has begun.
    peer.clear_seen().await;
    for preparation_id in [first, second, second + 1] {
        let failed = peer.assets_failed("han", preparation_id, "too late");
        assert!(!failed.await);
        assert!(!peer.assets_ready("han", preparation_id).await);
    }
    sleep(Duration::from_millis(150)).await;
    assert_eq!(peer.turns("han").await, []);
    peer.say("han", "still here").await;
    witness.hear("still here").await;

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn a_signed_manifest_that_redefines_a_species_is_refused_before_anyone_mounts_it() {
    let hostile = FestivalFixture::declaring(SPECIES_HUMAN_MALE).await;
    let core = host_with_policy([hostile.space_config(16)], SpacePolicy::default(), |c| c).await;
    let cfg = streaming_config(&core, &hostile, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;
    for character in ["han", "leia"] {
        peer.enter(character, streaming(), Vec::new()).await;
        let reason = peer.rejected(character).await;
        assert!(reason.contains(SPECIES_HUMAN_MALE), "{reason}");
        assert!(!peer.was_asked(character).await);
    }
    peer.shutdown().await;
    core.shutdown().await;
    hostile.server.shutdown().await;
}

#[tokio::test]
async fn a_failed_preparation_leaves_no_streamed_templates_behind() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let _witness = LowlightWitness::join(&core, &festival).await;
    let cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;

    peer.enter("han", streaming(), classic_only()).await;
    let preparation_id = peer.prepare("han").await;
    peer.assets_failed("han", preparation_id, "disk full").await;
    peer.returned("han").await;

    let claims = installed(&festival.catalog_hash);
    peer.enter("leia", vec![SYS_SPATIAL_V1.into()], claims)
        .await;
    let worn = peer.worn("leia", "VEX").await;
    assert_eq!(worn, outfit(FESTIVAL_ROBE_CANONICAL));

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn players_are_shown_the_templates_that_their_own_client_has() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let mut witness = LowlightWitness::join(&core, &festival).await;
    let cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;

    // Han streamed the pack.
    peer.enter("han", streaming(), classic_only()).await;
    let preparation_id = peer.prepare("han").await;
    peer.assets_ready("han", preparation_id).await;
    let worn = peer.worn("han", "VEX").await;
    assert_eq!(worn, outfit(FESTIVAL_ROBE_MOUNTED));
    peer.load("han").await;

    // Leia has it installed.
    let claims = installed(&festival.catalog_hash);
    peer.enter("leia", vec![SYS_SPATIAL_V1.into()], claims)
        .await;
    let worn = peer.worn("leia", "VEX").await;
    assert_eq!(worn, outfit(FESTIVAL_ROBE_CANONICAL));
    peer.load("leia").await;

    // Both are here when Nyx arrives.
    witness.enter("nyx").await;
    let worn = peer.worn("han", "NYX").await;
    assert_eq!(worn, outfit(FESTIVAL_ROBE_MOUNTED));
    let worn = peer.worn("leia", "NYX").await;
    assert_eq!(worn, outfit(FESTIVAL_ROBE_CANONICAL));

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn an_outfit_travels_between_two_galaxies_with_its_asset_pack() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;

    // Lowlight's own clients have the robe installed, and none of them can stream.
    let mut lowlight = TestAdapterConfig::classic(
        core_client(&core, LOWLIGHT).with_asset_packs([ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK]),
    );
    lowlight.presenter = lowlight
        .presenter
        .with_installed(&festival.manifest)
        .unwrap();
    let theirs = Peer::connect(lowlight).await;
    theirs.admit(&dressed_up("vex")).await;
    theirs.load("vex").await;

    let ours = streaming_config(&core, &festival, Duration::from_secs(30));
    let ours = Peer::connect(ours).await;
    ours.enter("han", streaming(), Vec::new()).await;
    let preparation_id = ours.prepare("han").await;
    ours.assets_ready("han", preparation_id).await;
    let worn = ours.worn("han", "VEX").await;
    assert_eq!(worn, outfit(FESTIVAL_ROBE_MOUNTED));
    assert_eq!(worn.1[1], festival.mounted_crc);

    theirs.shutdown().await;
    ours.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn local_fast_path_skips_dead_cdn_when_space_binds_catalog_hash() {
    let festival = FestivalFixture::start().await;
    // Bind a dead URL (closed port) to simulate a complete CDN outage.
    let dead = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr = dead.local_addr().unwrap();
    drop(dead);
    let dead_url = format!("http://{dead_addr}/manifests/festival_wear.json");

    let core = host_with_policy(
        [festival.space_config_at(&dead_url, 16)],
        SpacePolicy::default(),
        |c| c,
    )
    .await;

    // Adapter has the exact matching festival pack installed locally, and streaming enabled.
    let cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(5));
    let peer = Peer::connect(cfg).await;
    peer.enter("leia", streaming(), installed(&festival.catalog_hash))
        .await;
    // Must arrive immediately without hitting the dead CDN or mounting anything.
    peer.load("leia").await;
    assert!(!peer.was_asked("leia").await);

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn stale_local_adapter_catalog_does_not_bypass_streaming() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;

    // Adapter has an older/different version of FESTIVAL_PACK installed locally, so its
    // `pack_hash` differs from `festival.catalog_hash`, even though the client claims the new hash.
    let mut stale_catalog = classic_base_catalog();
    stale_catalog.register(
        FESTIVAL_PACK,
        "object/tangible/wearables/robe/shared_old_festival_robe.iff",
        TemplateKind::Wearable,
    );
    let admitted = [
        sg_modules::AssetPackId::from(ASSETS_CLASSIC_BASE_V1),
        sg_modules::AssetPackId::from(FESTIVAL_PACK),
    ]
    .into();
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(10));
    cfg.shared_core = cfg
        .shared_core
        .with_asset_packs([ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK]);
    cfg.presenter = Presenter::new(stale_catalog, admitted, SPECIES_HUMAN_MALE).unwrap();

    let peer = Peer::connect(cfg).await;
    peer.enter("leia", streaming(), installed(&festival.catalog_hash))
        .await;
    // Because the adapter's installed catalog hash is stale, it must NOT silently go on with stale
    // templates; it fetches the verified manifest and has the client mount the pack.
    let prep_id = peer.prepare("leia").await;
    peer.assets_ready("leia", prep_id).await;

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn configured_signer_origin_rejects_manifest_signed_by_other_trusted_origin() {
    let festival = FestivalFixture::start().await;
    // Space descriptor pins expected signer origin to "origin-a", while the served manifest is
    // genuinely signed by `lowlight`.
    let manifest_ref =
        SignedManifestRef::new_loopback_http(&festival.manifest_url, &festival.signature)
            .unwrap()
            .with_origin_galaxy_id("origin-a");
    let mut space = cantina_space(CANTINA, &[], &[], &[]);
    space.requirements = SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [
            AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1),
            AssetPackRequirement::streamable(FESTIVAL_PACK, manifest_ref),
        ],
    );
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;

    // The adapter trusts BOTH `origin-a` and `lowlight`.
    let mut trust = festival.trust_store();
    trust
        .pin_origin_key(
            "origin-a",
            ManifestSigner::from_seed([0x99; 32]).verifying_key(),
        )
        .unwrap();
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(10));
    cfg.asset_streaming.trust_store = trust;

    let peer = Peer::connect(cfg).await;
    peer.enter("han", streaming(), Vec::new()).await;
    let reason = peer.rejected("han").await;
    assert!(
        reason.contains("origin_galaxy_id") || reason.contains("origin-a"),
        "expected origin mismatch rejection, got: {reason}"
    );

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn non_streaming_client_with_stale_adapter_catalog_is_rejected_before_it_arrives() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;

    // Adapter has a stale installed catalog for FESTIVAL_PACK while streaming is disabled.
    let mut stale_catalog = classic_base_catalog();
    stale_catalog.register(
        FESTIVAL_PACK,
        "object/tangible/wearables/robe/shared_old_festival_robe.iff",
        TemplateKind::Wearable,
    );
    let admitted = [
        sg_modules::AssetPackId::from(ASSETS_CLASSIC_BASE_V1),
        sg_modules::AssetPackId::from(FESTIVAL_PACK),
    ]
    .into();
    let mut cfg = TestAdapterConfig::classic(core_client(&core, GALAXY));
    cfg.shared_core = cfg
        .shared_core
        .with_asset_packs([ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK]);
    cfg.presenter = Presenter::new(stale_catalog, admitted, SPECIES_HUMAN_MALE).unwrap();

    let peer = Peer::connect(cfg).await;
    // Non-streaming client claims the new manifest hash and passes Shared Core admission, but the
    // adapter must refuse it rather than show stale local templates.
    peer.enter("leia", Vec::new(), installed(&festival.catalog_hash))
        .await;
    let reason = peer.rejected("leia").await;
    assert!(
        reason.contains("catalog_hash"),
        "expected stale local catalog rejection, got: {reason}"
    );
    assert!(!peer.has_arrived("leia").await);

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn asset_packs_are_mounted_and_unmounted_for_the_space_that_needs_them() {
    let festival = FestivalFixture::start().await;
    let spaces = [CANTINA, MARKET].map(|space_id| SpaceConfig {
        space_id: space_id.into(),
        ..festival.space_config(16)
    });
    let core = host_with_policy(spaces, SpacePolicy::default(), |c| c).await;
    let config = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(config).await;
    let visitors = [("han", CANTINA), ("leia", MARKET)];
    for (character, space_id) in visitors {
        let admission = admission_with(space_id, character, streaming(), Vec::new());
        peer.admit(&admission).await;
    }
    for (character, space_id) in visitors {
        let request = peer.request(character).await;
        assert_eq!(request.space_id, space_id);
    }

    // Each arrives in its own space, and gives back only what it mounted there.
    for (character, space_id) in visitors {
        let id = peer.prepare(character).await;
        assert!(peer.assets_ready(character, id).await);
        peer.load(character).await;
        assert_eq!(peer.view(character).await.space_id, space_id);
    }
    peer.leave("leia").await;
    assert_eq!(peer.unmounted("leia").await, [FESTIVAL_PACK]);
    assert!(peer.view("han").await.is_there);
    let turns = peer.turns("han").await;
    assert!(matches!(turns[..], [Turn::Prepare(_), Turn::Arrived]));
    peer.leave("han").await;
    assert_eq!(peer.unmounted("han").await, [FESTIVAL_PACK]);
}

/// Two players of one galaxy in each of two spaces, whose packs are not the same. One of each two has
/// streamed the pack of the space and the other has it installed.
#[tokio::test]
async fn looks_stay_in_the_space_whose_content_they_are_made_of() {
    const HARVEST_PACK: &str = "lowlight.shared.assets.harvest_wear.v1";
    const HARVEST_ROBE: &str = "object/tangible/wearables/robe/shared_harvest.iff";
    let harvest_mounted = format!("shared/{LOWLIGHT}/{HARVEST_ROBE}");
    let festival = FestivalFixture::start().await;
    let harvest = FestivalFixture::published_by(LOWLIGHT, HARVEST_PACK, HARVEST_ROBE).await;
    let space_of = |pack: &FestivalFixture, space_id: &str| {
        let url = SignedManifestRef::new_loopback_http(&pack.manifest_url, &pack.signature);
        let mut space = pack.space_config(16);
        space.space_id = space_id.into();
        let id = pack.manifest.asset_pack_id.to_string();
        space.requirements.asset_packs[1] = AssetPackRequirement::streamable(id, url.unwrap())
            .with_catalog_hash(&pack.catalog_hash);
        space
    };
    let spaces = [space_of(&festival, CANTINA), space_of(&harvest, MARKET)];
    let core = host_with_policy(spaces, SpacePolicy::default(), |c| c).await;
    let packs = [ASSETS_CLASSIC_BASE_V1, FESTIVAL_PACK, HARVEST_PACK];

    // This galaxy ships both packs with its client, but some players do not have them yet.
    let mut config = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
    config.presenter = config.presenter.with_installed(&harvest.manifest).unwrap();
    config.shared_core = config.shared_core.with_asset_packs(packs);
    let peer = Peer::connect(config).await;
    let claims = |pack: &FestivalFixture| {
        vec![AssetPackClaim {
            pack_id: pack.manifest.asset_pack_id.to_string(),
            catalog_hash: pack.catalog_hash.clone(),
        }]
    };
    let enter = async |space_id: &str, character: &str, claims: Vec<AssetPackClaim>| {
        let streams = claims.is_empty();
        peer.admit(&admission_with(space_id, character, streaming(), claims))
            .await;
        if streams {
            let request = peer.request(character).await;
            let packs = request.manifests.iter();
            let packs: Vec<&str> = packs.map(|manifest| &*manifest.pack_id).collect();
            assert!(peer.mounted(character, request.id, &packs).await);
        }
        peer.load(character).await;
    };
    // The orders differ, so that nobody is shown somebody by the turn of the players.
    enter(CANTINA, "han", Vec::new()).await;
    enter(CANTINA, "leia", claims(&festival)).await;
    enter(MARKET, "luke", claims(&harvest)).await;
    enter(MARKET, "wedge", Vec::new()).await;

    // Visitors who wear both robes.
    let mut config = TestAdapterConfig::classic(core_client(&core, LOWLIGHT));
    config.shared_core = config.shared_core.with_asset_packs(packs);
    for pack in [&festival, &harvest] {
        config.presenter = config.presenter.with_installed(&pack.manifest).unwrap();
    }
    let lowlight = Peer::connect(config).await;
    let arrive = async |space_id: &str, character: &str| {
        let mut shell = dressed_up(character).shell;
        let mut robe = shell.wearables[1].clone();
        robe.asset_pack_id = HARVEST_PACK.into();
        robe.template_path = HARVEST_ROBE.into();
        shell.wearables.insert(2, robe);
        let entry = EntryAdmission {
            shell,
            ..admission_to(space_id, LOWLIGHT, character)
        };
        lowlight.admit(&entry).await;
        lowlight.load(character).await;
    };
    arrive(CANTINA, "greedo").await;
    arrive(MARKET, "lobot").await;
    // A newcomer is shown who is there already.
    enter(MARKET, "biggs", Vec::new()).await;
    assert_eq!(
        peer.worn("han", "GREEDO").await,
        outfit(FESTIVAL_ROBE_MOUNTED)
    );
    assert_eq!(
        peer.worn("leia", "GREEDO").await,
        outfit(FESTIVAL_ROBE_CANONICAL)
    );
    assert_eq!(peer.worn("luke", "LOBOT").await, outfit(HARVEST_ROBE));
    assert_eq!(peer.worn("wedge", "LOBOT").await, outfit(&harvest_mounted));
    assert_eq!(peer.worn("biggs", "LOBOT").await, outfit(&harvest_mounted));

    // That Han leaves changes nothing for the others, in whichever space.
    let before = peer.view("wedge").await.others;
    peer.leave("han").await;
    assert_eq!(peer.unmounted("han").await, [FESTIVAL_PACK]);
    arrive(CANTINA, "dengar").await;
    arrive(MARKET, "bossk").await;
    for name in ["GREEDO", "DENGAR"] {
        let worn = peer.worn("leia", name).await;
        assert_eq!(worn, outfit(FESTIVAL_ROBE_CANONICAL), "{name}");
    }
    for name in ["LOBOT", "BOSSK"] {
        assert_eq!(peer.worn("luke", name).await, outfit(HARVEST_ROBE));
        for character in ["wedge", "biggs"] {
            let worn = peer.worn(character, name).await;
            assert_eq!(worn, outfit(&harvest_mounted), "{character} sees {name}");
        }
    }
    let after = peer.view("wedge").await.others;
    assert!(before
        .iter()
        .all(|(id, other)| after.get(id) == Some(other)));
    for (character, others) in [
        ("leia", ["DENGAR", "GREEDO"].as_slice()),
        ("luke", &["BIGGS", "BOSSK", "LOBOT", "WEDGE"]),
        ("wedge", &["BIGGS", "BOSSK", "LOBOT", "LUKE"]),
    ] {
        let others_there = peer.view(character).await.others;
        let names = others_there.values();
        let mut names: Vec<&str> = names.map(|other| &*other.looks.display_name).collect();
        names.sort();
        assert_eq!(names, others, "around {character}");
    }

    peer.shutdown().await;
    lowlight.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
    harvest.server.shutdown().await;
}

/// A Shared Space that everybody can enter with their own files.
fn plain_cantina() -> SpaceConfig {
    cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1])
}

/// The looks of someone whose robe a client does not have.
fn without_robe() -> (Vec<String>, Vec<u32>) {
    let paths = [WEARABLE_SHIRT, WEARABLE_BOOTS];
    (
        paths.map(str::to_owned).into(),
        paths.map(swg_crc32_normalized).into(),
    )
}

#[tokio::test]
async fn a_published_pack_shows_a_galaxys_characters_as_they_are_to_whoever_has_it() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([plain_cantina()], SpacePolicy::default(), |c| c).await;
    let mut witness =
        LowlightWitness::join_publishing(&core, &festival, Some(festival.published())).await;
    let cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;

    // Han's client gets the pack and Leia's does not. Both are let in.
    for (character, mounted) in [("han", true), ("leia", false)] {
        peer.enter(character, streaming(), Vec::new()).await;
        let (preparation_id, asked) = peer.asked_for(character).await;
        assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), true)]);
        let mounted = if mounted { &[FESTIVAL_PACK][..] } else { &[] };
        peer.mounted(character, preparation_id, mounted).await;
        peer.load(character).await;
    }
    // Lando's cannot even stream.
    let classic = vec![SYS_SPATIAL_V1.into()];
    peer.enter("lando", classic, Vec::new()).await;
    peer.load("lando").await;

    // Someone who arrives later is no surprise to anybody either.
    witness.enter("nyx").await;
    for name in ["VEX", "NYX"] {
        let worn = peer.worn("han", name).await;
        assert_eq!(worn, outfit(FESTIVAL_ROBE_MOUNTED));
        for character in ["leia", "lando"] {
            assert_eq!(peer.worn(character, name).await, without_robe());
        }
    }

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn a_late_arrival_in_unknown_clothes_disturbs_nobody() {
    let festival = FestivalFixture::start().await;
    let core = host_with_policy([plain_cantina()], SpacePolicy::default(), |c| c).await;
    let cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;
    peer.enter("han", streaming(), Vec::new()).await;
    peer.load("han").await;

    // A galaxy that connects only now, whether it publishes what its characters wear or not.
    let published = Some(festival.published());
    let mut witness = LowlightWitness::join_publishing(&core, &festival, published).await;
    let worn = peer.worn("han", "VEX").await;
    assert_eq!(worn, without_robe());
    peer.say("han", "nice shirt").await;
    witness.hear("nice shirt").await;
    assert_eq!(peer.turns("han").await, [Turn::Arrived]);

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn a_published_pack_that_cannot_be_had_or_trusted_keeps_nobody_out() {
    let festival = FestivalFixture::start().await;
    let hostile = FestivalFixture::declaring(SPECIES_HUMAN_MALE).await;
    // Takes connections and never answers.
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = stalled.local_addr().unwrap();
    let dead = sg_proto::StreamManifestDescriptor {
        manifest_url: format!("http://{address}/manifest.json"),
        ..festival.published()
    };
    let cases = [
        (dead, festival.trust_store()),
        // Nobody here knows that galaxy's key.
        (festival.published(), ManifestTrustStore::empty()),
        // It would turn humans into something else.
        (hostile.published(), hostile.trust_store()),
    ];
    for (published, trust_store) in cases {
        let core = host_with_policy([plain_cantina()], SpacePolicy::default(), |c| c).await;
        let _witness = LowlightWitness::join_publishing(&core, &festival, Some(published)).await;
        let mut cfg = streaming_config(&core, &festival, Duration::from_secs(3));
        cfg.asset_streaming.trust_store = trust_store;
        let peer = Peer::connect(cfg).await;
        // Nobody waits for a pack that was not there a moment ago.
        for (character, patience) in [("han", 2500), ("leia", 700)] {
            peer.enter(character, streaming(), Vec::new()).await;
            let loaded = timeout(Duration::from_millis(patience), peer.load(character));
            loaded.await.expect("in time");
            assert!(!peer.was_asked(character).await);
            assert_eq!(peer.worn(character, "VEX").await, without_robe());
        }
        peer.shutdown().await;
        core.shutdown().await;
    }
    festival.server.shutdown().await;
    hostile.server.shutdown().await;
}

#[tokio::test]
async fn a_client_that_fails_over_an_optional_pack_gets_in_with_what_the_space_requires() {
    let festival = FestivalFixture::start().await;
    let masks = "masquerade.shared.assets.masks.v1";
    let mask = "object/tangible/wearables/helmet/shared_mask.iff";
    let masks = FestivalFixture::published_by("masquerade", masks, mask).await;
    let core = host_with_policy([festival.space_config(16)], SpacePolicy::default(), |c| c).await;
    let _witness = LowlightWitness::join(&core, &festival).await;
    let publisher = core_client(&core, "masquerade").with_published_packs([masks.published()]);
    let _publisher = SharedCoreLink::connect(publisher, &classic_base_catalog())
        .await
        .unwrap();
    // Creators and galaxies are pinned alike, each to its own key.
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(3));
    let key = masks.signer.verifying_key();
    let trust_store = &mut cfg.asset_streaming.trust_store;
    trust_store.pin_origin_key("masquerade", key).unwrap();
    let mut peer = Peer::connect(cfg).await;

    let festival_pack = (FESTIVAL_PACK.to_owned(), false);
    let masks_pack = (masks.manifest.asset_pack_id.to_string(), true);
    peer.enter("han", streaming(), Vec::new()).await;
    let (first, asked) = peer.asked_for("han").await;
    assert_eq!(asked, [festival_pack.clone(), masks_pack.clone()]);
    peer.clear_seen().await;
    peer.assets_failed("han", first, "no room").await;
    let (second, asked) = peer.asked_for("han").await;
    assert_eq!(asked, [festival_pack.clone()]);
    // News of the first attempt is out of date.
    assert!(!peer.assets_ready("han", first).await);
    assert!(!peer.assets_failed("han", first, "no room").await);
    peer.assets_ready("han", second).await;
    peer.load("han").await;

    // What is left of the first attempt is unmounted as well.
    peer.clear_seen().await;
    peer.leave("han").await;
    let pack_ids = peer.unmounted("han").await;
    assert_eq!(pack_ids, [festival_pack.0, masks_pack.0]);

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
    masks.server.shutdown().await;
}

/// A Shared Core that keeps which packs the clients got on their way in.
struct ReadyRecorder {
    space: SpaceGatewayHandler,
    acquired: Arc<Mutex<Vec<Vec<AssetPackClaim>>>>,
}

impl GatewayHandler for ReadyRecorder {
    fn authenticate(&self, hello: &AdapterHello) -> Result<(), ErrorResponse> {
        self.space.authenticate(hello)
    }

    fn adapter_connected(&self, adapter: &AdapterConnection) -> Result<(), ErrorResponse> {
        self.space.adapter_connected(adapter)
    }

    fn frame_received(
        &self,
        adapter: &AdapterConnection,
        frame: Frame,
    ) -> Result<(), ErrorResponse> {
        if let Payload::VisitReady(ready) = &frame.payload {
            let mut acquired = self.acquired.lock().unwrap();
            acquired.push(ready.acquired_packs.clone());
        }
        self.space.frame_received(adapter, frame)
    }

    fn adapter_disconnected(&self, adapter: &AdapterConnection) {
        self.space.adapter_disconnected(adapter);
    }
}

/// The Shared Core says what a client lacks before that has mounted anything.
#[tokio::test]
async fn a_player_is_not_told_that_a_pack_is_missing_which_its_client_has_mounted() {
    let festival = FestivalFixture::start().await;
    let mut space = festival.space_config(16);
    space.requirements.requires.insert(SYS_SCENE_V1.into());
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.allow_loopback_http_packs(true);
    manager.host(space).unwrap();
    // Nobody has said what is in these, so that the Shared Core counts both packs as missing.
    for (pack, template) in [
        (FESTIVAL_PACK, FESTIVAL_ROBE_CANONICAL),
        (
            ASSETS_CLASSIC_BASE_V1,
            "object/tangible/test/shared_unheard_of.iff",
        ),
    ] {
        let entity = SceneEntity {
            module_id: "test".into(),
            template_path: template.into(),
            asset_pack_id: pack.into(),
            transform: Some(manager.spawn(CANTINA).unwrap()),
            ..Default::default()
        };
        manager.show_entity(CANTINA, entity).unwrap();
    }
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    let core = GatewayServer::bind("127.0.0.1:0", GatewayConfig::new(handler));
    let core = core.await.unwrap();
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    cfg.shared_core = cfg.shared_core.with_handler(SYS_SCENE_V1);
    let peer = Peer::connect(cfg).await;

    let mut capabilities = streaming();
    capabilities.push(SYS_SCENE_V1.into());
    peer.enter("han", capabilities, Vec::new()).await;
    let (preparation_id, _) = peer.asked_for("han").await;
    let standing = peer.view("han").await.standing;
    assert_eq!(standing.missing_from_client.len(), 2, "{standing:?}");
    peer.assets_ready("han", preparation_id).await;
    peer.load("han").await;
    let standing = peer.view("han").await.standing;
    assert_eq!(standing.missing_from_client, [ASSETS_CLASSIC_BASE_V1]);
    assert!(!standing.is_spectator);
    let explained = format!(
        "You may not be shown everything here: your client lacks {ASSETS_CLASSIC_BASE_V1}."
    );
    assert_eq!(standing.explained(), Some(explained));

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

#[tokio::test]
async fn the_shared_core_is_told_which_packs_a_client_has_mounted_and_of_no_others() {
    let festival = FestivalFixture::start().await;
    let masks = "masquerade.shared.assets.masks.v1";
    let mask = "object/tangible/wearables/helmet/shared_mask.iff";
    let masks = FestivalFixture::published_by("masquerade", masks, mask).await;
    let acquired = Arc::default();
    let recorder = ReadyRecorder {
        space: handler([festival.space_config(16)], SpacePolicy::default()),
        acquired: Arc::clone(&acquired),
    };
    let core = GatewayServer::bind("127.0.0.1:0", GatewayConfig::new(recorder));
    let core = core.await.unwrap();
    let publisher = core_client(&core, "masquerade").with_published_packs([masks.published()]);
    let _publisher = SharedCoreLink::connect(publisher, &classic_base_catalog())
        .await
        .unwrap();
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    let key = masks.signer.verifying_key();
    let trust_store = &mut cfg.asset_streaming.trust_store;
    trust_store.pin_origin_key("masquerade", key).unwrap();
    let peer = Peer::connect(cfg).await;

    let of = |pack: &FestivalFixture| AssetPackClaim {
        pack_id: pack.manifest.asset_pack_id.to_string(),
        catalog_hash: pack.manifest.files_hash(),
    };
    let everything = [&festival, &masks];
    // Leia's client goes without the pack that the space only offers.
    for (character, mounted) in [("han", &everything[..]), ("leia", &everything[..1])] {
        peer.enter(character, streaming(), Vec::new()).await;
        let (preparation_id, asked) = peer.asked_for(character).await;
        assert_eq!(asked.len(), 2, "{asked:?}");
        let expected: Vec<_> = mounted.iter().map(|pack| of(pack)).collect();
        let packs: Vec<&str> = expected.iter().map(|pack| &*pack.pack_id).collect();
        peer.mounted(character, preparation_id, &packs).await;
        peer.load(character).await;
        let told = within("the visit to be ready", async {
            loop {
                if let Some(told) = acquired.lock().unwrap().pop() {
                    return told;
                }
                sleep(Duration::from_millis(5)).await;
            }
        });
        assert_eq!(told.await, expected, "{character}");
    }

    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
    masks.server.shutdown().await;
}

/// The festival pack as it was before its textures changed. Its templates are the same.
async fn older_festival() -> FestivalFixture {
    let (pack, robe) = (FESTIVAL_PACK, FESTIVAL_ROBE_CANONICAL);
    FestivalFixture::textured(LOWLIGHT, pack, robe, b"DDS older texture").await
}

#[tokio::test]
async fn a_streaming_client_with_another_version_or_publishers_mod_gets_the_pack() {
    let festival = FestivalFixture::start().await;
    let older = older_festival().await;
    // Another creator that everybody trusts signed the same name and templates.
    let (pack, robe) = (FESTIVAL_PACK, FESTIVAL_ROBE_CANONICAL);
    let rival = FestivalFixture::published_by("masquerade", pack, robe).await;
    for space in [festival.space_config(16), festival.space_pinned_by_files()] {
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
        let key = rival.signer.verifying_key();
        let trust_store = &mut cfg.asset_streaming.trust_store;
        trust_store.pin_origin_key("masquerade", key).unwrap();
        let peer = Peer::connect(cfg).await;
        for (character, other) in [("han", &older), ("leia", &rival)] {
            assert_eq!(other.catalog_hash, festival.catalog_hash);
            assert_ne!(other.manifest.files_hash(), festival.manifest.files_hash());
            peer.enter(character, streaming(), other.as_mod()).await;
            let (preparation, asked) = peer.asked_for(character).await;
            assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), false)]);
            peer.assets_ready(character, preparation).await;
            peer.load(character).await;
        }
        // Neither can the rival's mod replace the pack where nothing can be streamed.
        let classic = vec![SYS_SPATIAL_V1.to_owned()];
        peer.enter("lando", classic, rival.as_mod()).await;
        let reason = peer.rejected("lando").await;
        assert!(reason.contains(FESTIVAL_PACK), "{reason}");
        peer.shutdown().await;
        core.shutdown().await;
    }
}

#[tokio::test]
async fn a_galaxys_own_older_files_are_not_the_ones_that_a_space_pins() {
    let festival = FestivalFixture::start().await;
    let space = festival.space_pinned_by_files();
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
    let mut cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
    cfg.asset_streaming.preverified_manifests = vec![festival.signed()];
    let peer = Peer::connect(cfg).await;
    // Han's client was updated and Leia's was not.
    let current = installed(&festival.manifest.files_hash());
    peer.enter("han", streaming(), current).await;
    peer.load("han").await;
    let older = older_festival().await.as_mod();
    peer.enter("leia", streaming(), older).await;
    let (_, asked) = peer.asked_for("leia").await;
    assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), false)]);
    peer.shutdown().await;
    core.shutdown().await;
}

/// A pinned catalog hash is the same for every version with these templates. What a client says
/// about its files is not.
#[tokio::test]
async fn a_galaxys_own_older_files_are_seen_where_a_space_pins_the_catalog() {
    let festival = FestivalFixture::start().await;
    let older = older_festival().await;
    let (pack, robe) = (FESTIVAL_PACK, FESTIVAL_ROBE_CANONICAL);
    let rival = FestivalFixture::published_by("masquerade", pack, robe).await;
    let classic = vec![SYS_SPATIAL_V1.to_owned()];
    // The adapter knows the manifest already, or gets it when a client's claims call for it.
    for known in [true, false] {
        let space = festival.space_config(16);
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let mut cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
        if known {
            cfg.asset_streaming.preverified_manifests = vec![festival.signed()];
        }
        let peer = Peer::connect(cfg).await;

        // Two claims that agree with the space, and a client that only knows its catalog.
        let catalog_only = installed(&festival.catalog_hash);
        for (character, capabilities, claims) in [
            ("han", streaming(), festival.as_mod()),
            ("luke", classic.clone(), festival.as_mod()),
            ("wedge", streaming(), catalog_only.clone()),
            ("biggs", classic.clone(), catalog_only),
        ] {
            peer.enter(character, capabilities, claims).await;
            peer.load(character).await;
            assert!(!peer.was_asked(character).await);
        }

        for (streams, refused, other) in [("leia", "lando", &older), ("jabba", "bossk", &rival)] {
            assert_eq!(other.catalog_hash, festival.catalog_hash);
            assert_ne!(other.manifest.files_hash(), festival.manifest.files_hash());
            peer.enter(streams, streaming(), other.as_mod()).await;
            let (preparation, asked) = peer.asked_for(streams).await;
            assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), false)]);
            peer.assets_ready(streams, preparation).await;
            peer.load(streams).await;

            peer.enter(refused, classic.clone(), other.as_mod()).await;
            let reason = peer.rejected(refused).await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
        }
        peer.shutdown().await;
        core.shutdown().await;
    }
}

/// A Space that pins no hash still announces who signed which version.
#[tokio::test]
async fn a_galaxys_own_older_files_are_seen_where_a_space_pins_nothing() {
    let festival = FestivalFixture::start().await;
    let older = older_festival().await;
    let mut space = festival.space_config(16);
    space.requirements.asset_packs[1].catalog_hash = None;
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
    let time = Duration::from_secs(30);
    let mut fetching = config_with_installed_festival(&core, &festival, time);
    fetching.asset_streaming.enabled = false;
    let mut knowing = fetching.clone();
    knowing.asset_streaming.preverified_manifests = vec![festival.signed()];
    // Without keys there is no way to tell what the space announces.
    let mut unknowing = fetching.clone();
    unknowing.asset_streaming.trust_store = ManifestTrustStore::empty();

    for (cfg, tells) in [(fetching, true), (knowing, true), (unknowing, false)] {
        let peer = Peer::connect(cfg).await;
        let classic = vec![SYS_SPATIAL_V1.to_owned()];
        for (character, claims, enters) in [
            // The first one, for whom the manifest has to be fetched.
            ("lando", older.as_mod(), false),
            ("luke", festival.as_mod(), tells),
            ("biggs", installed(&festival.catalog_hash), true),
            ("wedge", installed(""), true),
        ] {
            peer.enter(character, classic.clone(), claims).await;
            if enters {
                peer.load(character).await;
            } else {
                let reason = peer.rejected(character).await;
                assert!(reason.contains(FESTIVAL_PACK), "{reason}");
            }
        }
        peer.shutdown().await;
    }
    core.shutdown().await;
}

/// The Space announces a new version but still pins the files of the one before, which the galaxy
/// and its players have.
#[tokio::test]
async fn a_pin_of_older_files_does_not_replace_the_announced_version() {
    let festival = FestivalFixture::start().await;
    let older = older_festival().await;
    let mut space = festival.space_config(16);
    space.requirements.asset_packs[1].catalog_hash = Some(older.manifest.files_hash());
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
    for preverified in [
        vec![older.signed()],
        vec![older.signed(), festival.signed()],
    ] {
        let mut cfg = config_with_installed_festival(&core, &older, Duration::from_secs(30));
        cfg.asset_streaming.preverified_manifests = preverified;
        let peer = Peer::connect(cfg).await;
        let classic = vec![SYS_SPATIAL_V1.to_owned()];
        for (character, capabilities, claims) in [
            ("han", classic, older.as_mod()),
            ("leia", streaming(), older.as_mod()),
            // The adapter speaks for this one, by the manifest it has.
            ("luke", Vec::new(), Vec::new()),
        ] {
            peer.enter(character, capabilities, claims).await;
            let reason = peer.rejected(character).await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
        }
        peer.shutdown().await;
    }
    core.shutdown().await;

    // Once the pin is of the new version as well, clients that say nothing about their files still
    // have the older ones, whichever manifests the adapter knows.
    let classic = vec![SYS_SPATIAL_V1.to_owned()];
    for space in [festival.space_pinned_by_files(), festival.space_config(16)] {
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        for preverified in [
            vec![older.signed(), festival.signed()],
            vec![festival.signed(), older.signed()],
            vec![festival.signed()],
        ] {
            let mut cfg = config_with_installed_festival(&core, &older, Duration::from_secs(30));
            cfg.asset_streaming.preverified_manifests = preverified;

            // An admission that leaves out the client.
            let peer = Peer::connect(cfg).await;
            peer.admit(&admission(GALAXY, "biggs")).await;
            let asked = peer.request("biggs").await.manifests;
            assert_eq!(asked[0].signature, festival.signature);
            assert!(!asked[0].optional);
            for (character, claims) in [
                ("leia", Vec::new()),
                ("wedge", installed(&older.catalog_hash)),
            ] {
                peer.enter(character, streaming(), claims).await;
                let (preparation, asked) = peer.asked_for(character).await;
                assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), false)]);
                peer.assets_ready(character, preparation).await;
                peer.load(character).await;
            }
            // Without streaming there is no way to get the new files. A client that does not even
            // name its capabilities cannot stream.
            for (character, capabilities) in [("luke", Vec::new()), ("han", classic.clone())] {
                peer.enter(character, capabilities, Vec::new()).await;
                let reason = peer.rejected(character).await;
                assert!(reason.contains(FESTIVAL_PACK), "{reason}");
            }
            peer.shutdown().await;
        }
        core.shutdown().await;
    }
}

/// The admission of a client with the classic content and `claims`.
fn admission_with(
    space_id: &str,
    character: &str,
    capabilities: Vec<String>,
    claims: Vec<AssetPackClaim>,
) -> EntryAdmission {
    let claims = classic_only().into_iter().chain(claims);
    EntryAdmission {
        client: Some(ClientSupport {
            capabilities,
            asset_packs: claims.collect(),
        }),
        ..admission_to(space_id, GALAXY, character)
    }
}

/// Lets a streaming client without the festival pack into the cantina that requires it, so that the
/// adapter verifies the manifest.
async fn stream_into_the_cantina(peer: &Peer) {
    let han = admission_with(CANTINA, "han", streaming(), Vec::new());
    peer.admit(&han).await;
    let id = peer.prepare("han").await;
    assert!(peer.assets_ready("han", id).await);
    peer.load("han").await;
}

/// Two Spaces announce the same signed manifest at different addresses, and one of them still pins
/// the templates that the galaxy's own clients have. What the adapter learned for one Space counts
/// for the other.
#[tokio::test]
async fn a_manifest_verified_for_one_space_is_known_at_any_address() {
    let festival = FestivalFixture::start().await;
    let retired = "object/tangible/wearables/robe/shared_retired.iff";
    let retired = FestivalFixture::declaring(retired).await;
    assert_ne!(retired.catalog_hash, festival.catalog_hash);
    // Nobody ever answers there, and nobody has to.
    let elsewhere = format!("{}/moved/manifest.json", festival.server.base_url());
    for publisher in [None, Some(LOWLIGHT)] {
        let mut market = SpaceConfig {
            space_id: MARKET.into(),
            ..festival.space_config_at(&elsewhere, 16)
        };
        let mut reference =
            SignedManifestRef::new_loopback_http(&elsewhere, &festival.signature).unwrap();
        if let Some(publisher) = publisher {
            reference = reference.with_origin_galaxy_id(publisher);
        }
        market.requirements.asset_packs[1] =
            AssetPackRequirement::streamable(FESTIVAL_PACK, reference)
                .with_catalog_hash(&retired.catalog_hash);
        let spaces = [festival.space_config(16), market];
        let core = host_with_policy(spaces, SpacePolicy::default(), |c| c).await;
        let config = config_with_installed_festival(&core, &retired, Duration::from_secs(30));
        let peer = Peer::connect(config).await;

        // Before, the pinned hash is all there is to go by.
        let classic = vec![SYS_SPATIAL_V1.to_owned()];
        let catalog_only = installed(&retired.catalog_hash);
        let luke = admission_with(MARKET, "luke", classic.clone(), catalog_only.clone());
        peer.admit(&luke).await;
        peer.load("luke").await;
        assert!(!peer.was_asked("luke").await);

        stream_into_the_cantina(&peer).await;

        // The manifest contradicts the pin, whichever way the client could get the pack.
        for (character, capabilities) in [("leia", classic), ("lando", streaming())] {
            let admission = admission_with(MARKET, character, capabilities, catalog_only.clone());
            peer.admit(&admission).await;
            let reason = peer.rejected(character).await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
            assert!(!peer.was_asked(character).await);
        }
        peer.shutdown().await;
        core.shutdown().await;
    }
    festival.server.shutdown().await;
}

/// A visitor whose claims call for the announced manifest is sent home, as the Space pins another
/// version. From then on, neither does the pin alone let anyone in.
#[tokio::test]
async fn a_manifest_that_contradicts_its_own_space_is_remembered() {
    let festival = FestivalFixture::start().await;
    let retired = "object/tangible/wearables/robe/shared_retired.iff";
    let retired = FestivalFixture::declaring(retired).await;
    let mut space = festival.space_config(16);
    space.requirements.asset_packs[1].catalog_hash = Some(retired.catalog_hash.clone());
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
    let classic = vec![SYS_SPATIAL_V1.to_owned()];
    let catalog_only = installed(&retired.catalog_hash);
    for telling in [classic.clone(), streaming()] {
        let config = config_with_installed_festival(&core, &retired, Duration::from_secs(30));
        let peer = Peer::connect(config).await;
        // Before, the pinned hash is all there is to go by.
        peer.enter("luke", classic.clone(), catalog_only.clone())
            .await;
        peer.load("luke").await;
        for (character, capabilities, claims) in [
            ("han", telling, retired.as_mod()),
            ("leia", classic.clone(), catalog_only.clone()),
            ("lando", streaming(), catalog_only.clone()),
        ] {
            peer.enter(character, capabilities, claims).await;
            let reason = peer.rejected(character).await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
        }
        peer.shutdown().await;
    }
    core.shutdown().await;
    festival.server.shutdown().await;
}

/// That a manifest is known says nothing about an address where it was never fetched.
#[tokio::test]
async fn an_optional_pack_is_not_streamed_from_an_address_that_does_not_work() {
    let festival = FestivalFixture::start().await;
    let market = SpaceConfig {
        space_id: MARKET.into(),
        ..plain_cantina()
    };
    let spaces = [festival.space_config(16), market];
    let core = host_with_policy(spaces, SpacePolicy::default(), |c| c).await;
    let dead = sg_proto::StreamManifestDescriptor {
        manifest_url: format!("{}/moved/manifest.json", festival.server.base_url()),
        ..festival.published()
    };
    let publisher = core_client(&core, LOWLIGHT).with_published_packs([dead]);
    let _publisher = SharedCoreLink::connect(publisher, &classic_base_catalog())
        .await
        .unwrap();
    let config = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(config).await;
    stream_into_the_cantina(&peer).await;

    // Leia would have to stream it, and Luke has it as a mod.
    for (character, claims) in [("leia", Vec::new()), ("luke", festival.as_mod())] {
        let admission = admission_with(MARKET, character, streaming(), claims);
        peer.admit(&admission).await;
        peer.load(character).await;
        assert!(!peer.was_asked(character).await);
    }
    core.shutdown().await;
    festival.server.shutdown().await;
}

/// A server for manifests that answers nothing by itself, and the address of one there.
async fn manual_server() -> (TcpListener, String) {
    let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/manifest.json", server.local_addr().unwrap());
    (server, url)
}

/// The next request for a manifest, to [`answer`].
async fn request(server: &TcpListener) -> TcpStream {
    let (request, _) = within("a request", server.accept()).await.unwrap();
    let mut request = BufReader::new(request);
    let mut line = String::new();
    while line != "\r\n" {
        line.clear();
        within("a header", request.read_line(&mut line))
            .await
            .unwrap();
    }
    request.into_inner()
}

/// Answers one request for a manifest, and waits until the client has the answer.
async fn answer(mut request: TcpStream, status: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    request.write_all(head.as_bytes()).await.unwrap();
    request.write_all(body).await.unwrap();
    request.shutdown().await.unwrap();
    let mut rest = Vec::new();
    // However the client closes the connection, it is done with it.
    let _ = within("the client", request.read_to_end(&mut rest)).await;
}

/// Two visitors ask for a manifest at the same time. The address works for the first and then no
/// more, which is the latest that is known about it.
#[tokio::test]
async fn an_address_that_stopped_working_is_left_alone() {
    let festival = FestivalFixture::start().await;
    let (server, url) = manual_server().await;
    let published = sg_proto::StreamManifestDescriptor {
        manifest_url: url,
        ..festival.published()
    };
    let core = host_with_policy([plain_cantina()], SpacePolicy::default(), |c| c).await;
    let _witness = LowlightWitness::join_publishing(&core, &festival, Some(published)).await;
    let cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    let peer = Peer::connect(cfg).await;

    let mut requests = Vec::new();
    for character in ["han", "leia"] {
        peer.enter(character, streaming(), Vec::new()).await;
        requests.push(request(&server).await);
    }
    let [han, leia] = <[TcpStream; 2]>::try_from(requests).unwrap();
    let manifest = festival.signed().to_json_bytes().unwrap();
    answer(han, "200 OK", &manifest).await;
    let (_, asked) = peer.asked_for("han").await;
    assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), true)]);
    answer(leia, "503 Service Unavailable", b"").await;
    peer.load("leia").await;

    // Luke would have to stream the pack. Wedge has it as a mod and needs no address.
    for (character, claims) in [("luke", Vec::new()), ("wedge", festival.as_mod())] {
        peer.enter(character, streaming(), claims).await;
        peer.load(character).await;
        assert!(!peer.was_asked(character).await);
    }
    assert_eq!(peer.worn("leia", "VEX").await, without_robe());
    let robed = outfit(FESTIVAL_ROBE_MOUNTED);
    assert_eq!(peer.worn("wedge", "VEX").await, robed);
    peer.shutdown().await;
    core.shutdown().await;
    festival.server.shutdown().await;
}

/// A pack of another creator than the festival pack's.
async fn masks() -> FestivalFixture {
    let mask = "object/tangible/wearables/helmet/shared_mask.iff";
    FestivalFixture::published_by("masquerade", "masquerade.shared.assets.masks.v1", mask).await
}

/// Lets an adapter trust the creator of `pack` as well.
fn trust(config: &mut TestAdapterConfig, pack: &FestivalFixture) {
    let trust_store = &mut config.asset_streaming.trust_store;
    let key = pack.signer.verifying_key();
    trust_store
        .pin_origin_key(&pack.manifest.origin_galaxy_id, key)
        .unwrap();
}

/// A galaxy that publishes `pack` at `url`, for as long as the link is there.
async fn publisher_of(core: &GatewayServer, pack: &FestivalFixture, url: &str) -> SharedCoreLink {
    let published = sg_proto::StreamManifestDescriptor {
        manifest_url: url.into(),
        ..pack.published()
    };
    let galaxy = &pack.manifest.origin_galaxy_id;
    let config = core_client(core, galaxy).with_published_packs([published]);
    let link = SharedCoreLink::connect(config, &classic_base_catalog()).await;
    link.unwrap()
}

/// Han's fetch of one required pack gets nowhere, and he leaves. The address of the other one, which
/// he did get, never answers again.
#[tokio::test]
async fn a_manifest_outlives_the_visitor_who_left_before_the_next_one_came() {
    let festival = FestivalFixture::start().await;
    let masks = masks().await;
    let (festival_server, festival_url) = manual_server().await;
    let (masks_server, masks_url) = manual_server().await;
    let mut space = festival.space_config_at(&festival_url, 16);
    let announced = SignedManifestRef::new_loopback_http(&masks_url, &masks.signature).unwrap();
    let mask = masks.manifest.asset_pack_id.as_str();
    let required = AssetPackRequirement::streamable(mask, announced);
    space.requirements.asset_packs.push(required);
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
    let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
    trust(&mut cfg, &masks);
    let peer = Peer::connect(cfg).await;

    peer.enter("han", streaming(), Vec::new()).await;
    let manifest = festival.signed().to_json_bytes().unwrap();
    answer(request(&festival_server).await, "200 OK", &manifest).await;
    let _stalled = request(&masks_server).await;
    peer.leave("han").await;
    peer.returned("han").await;

    peer.enter("leia", streaming(), Vec::new()).await;
    let manifest = masks.signed().to_json_bytes().unwrap();
    answer(request(&masks_server).await, "200 OK", &manifest).await;
    let (_, asked) = peer.asked_for("leia").await;
    let expected = [FESTIVAL_PACK, mask].map(|pack| (pack.to_owned(), false));
    assert_eq!(asked, expected);
    peer.shutdown().await;
    core.shutdown().await;
}

/// Leia has the required pack as far as anyone knows, and is only held up by an optional one. In
/// the meantime Han's claims call for the announced manifest, which tells that she does not.
#[tokio::test]
async fn a_required_pack_is_checked_again_before_a_visitor_arrives() {
    let festival = FestivalFixture::start().await;
    let retired = "object/tangible/wearables/robe/shared_retired.iff";
    let retired = FestivalFixture::declaring(retired).await;
    let older = older_festival().await;
    let masks = masks().await;
    // The space pins another version than it announces, or templates that older files have as well.
    for own in [&retired, &older] {
        // Leia's client waits for the manifest of the optional pack, or for its files.
        for mounting in [false, true] {
            let (masks_server, masks_url) = manual_server().await;
            let mut space = festival.space_config(16);
            space.requirements.asset_packs[1].catalog_hash = Some(own.catalog_hash.clone());
            let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
            let _publisher = publisher_of(&core, &masks, &masks_url).await;
            let mut cfg = config_with_installed_festival(&core, own, Duration::from_secs(30));
            trust(&mut cfg, &masks);
            let peer = Peer::connect(cfg).await;

            let catalog_only = installed(&own.catalog_hash);
            peer.enter("leia", streaming(), catalog_only).await;
            let request = request(&masks_server).await;
            let (mut waiting, mut preparation) = (Some(request), 0);
            if mounting {
                let manifest = masks.signed().to_json_bytes().unwrap();
                answer(waiting.take().unwrap(), "200 OK", &manifest).await;
                let mask = masks.manifest.asset_pack_id.to_string();
                let asked;
                (preparation, asked) = peer.asked_for("leia").await;
                assert_eq!(asked, [(mask, true)]);
            }

            let classic = vec![SYS_SPATIAL_V1.to_owned()];
            peer.enter("han", classic, own.as_mod()).await;
            let reason = peer.rejected("han").await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");

            match waiting {
                Some(request) => answer(request, "503 Service Unavailable", b"").await,
                None => assert!(peer.assets_ready("leia", preparation).await),
            }
            let reason = peer.rejected("leia").await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
            assert!(!peer.has_arrived("leia").await);
            peer.shutdown().await;
            core.shutdown().await;
        }
    }
}

/// Han gets the manifest of an optional pack at once and that of a required one much later. In the
/// meantime the address of the first stops working, which Leia finds out.
#[tokio::test]
async fn a_slow_required_pack_does_not_make_older_news_of_an_address_the_latest() {
    let festival = FestivalFixture::start().await;
    let masks = masks().await;
    let (festival_server, festival_url) = manual_server().await;
    let (masks_server, masks_url) = manual_server().await;
    let space = festival.space_config_at(&festival_url, 16);
    let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
    let _publisher = publisher_of(&core, &masks, &masks_url).await;
    let mut cfg = config_with_installed_festival(&core, &festival, Duration::from_secs(30));
    trust(&mut cfg, &masks);
    let peer = Peer::connect(cfg).await;

    peer.enter("han", streaming(), classic_only()).await;
    let required = request(&festival_server).await;
    let optional = request(&masks_server).await;
    // The others have the required pack installed.
    let has_festival = installed(&festival.catalog_hash);
    peer.enter("leia", streaming(), has_festival.clone()).await;
    let failing = request(&masks_server).await;

    let manifest = masks.signed().to_json_bytes().unwrap();
    answer(optional, "200 OK", &manifest).await;
    answer(failing, "503 Service Unavailable", b"").await;
    peer.load("leia").await;
    let manifest = festival.signed().to_json_bytes().unwrap();
    answer(required, "200 OK", &manifest).await;
    let (_, asked) = peer.asked_for("han").await;
    let mask = masks.manifest.asset_pack_id.to_string();
    assert_eq!(asked, [(FESTIVAL_PACK.to_owned(), false), (mask, true)]);

    peer.enter("luke", streaming(), has_festival).await;
    peer.load("luke").await;
    assert!(!peer.was_asked("luke").await);
    peer.shutdown().await;
    core.shutdown().await;
}

/// Its own clients do not come with the pack, so who signed it says nothing about their files.
#[tokio::test]
async fn a_pack_that_a_galaxy_signs_can_be_a_mod_for_its_own_players() {
    let (pack, robe) = (FESTIVAL_PACK, FESTIVAL_ROBE_CANONICAL);
    let festival = FestivalFixture::published_by(GALAXY, pack, robe).await;
    let older = FestivalFixture::textured(GALAXY, pack, robe, b"DDS older texture").await;
    let mounted = format!("shared/{GALAXY}/{robe}");
    let classic = vec![SYS_SPATIAL_V1.to_owned()];
    for space in [festival.space_config(16), festival.space_pinned_by_files()] {
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let _witness = LowlightWitness::join(&core, &festival).await;
        for (streams, capabilities) in [(false, classic.clone()), (true, streaming())] {
            let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
            cfg.asset_streaming.enabled = streams;
            let peer = Peer::connect(cfg).await;
            peer.enter("han", capabilities, festival.as_mod()).await;
            peer.load("han").await;
            assert_eq!(peer.worn("han", "VEX").await, outfit(&mounted));
            assert!(!peer.was_asked("han").await);

            peer.enter("lando", classic.clone(), older.as_mod()).await;
            let reason = peer.rejected("lando").await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
            peer.shutdown().await;
        }
        core.shutdown().await;
    }
}

#[tokio::test]
async fn an_optional_pack_never_changes_a_file_of_a_required_one() {
    let festival = FestivalFixture::start().await;
    let hat = "object/tangible/wearables/hat/shared_festival.iff";
    let hats = "lowlight.shared.assets.festival_hats.v1";
    let same = FestivalFixture::published_by(LOWLIGHT, hats, hat).await;
    let other = FestivalFixture::textured(LOWLIGHT, hats, hat, b"DDS another texture").await;
    let festival_pack = (FESTIVAL_PACK.to_owned(), false);
    for (optional, fits) in [(same, true), (other, false)] {
        let space = festival.space_config(16);
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let published = Some(optional.published());
        let _witness = LowlightWitness::join_publishing(&core, &festival, published).await;
        let cfg = streaming_config(&core, &festival, Duration::from_secs(30));
        let peer = Peer::connect(cfg).await;
        let welcome = fits.then(|| (hats.to_owned(), true));

        // Han streams the required pack.
        peer.enter("han", streaming(), Vec::new()).await;
        let (_, asked) = peer.asked_for("han").await;
        let expected: Vec<_> = [festival_pack.clone()]
            .into_iter()
            .chain(welcome.clone())
            .collect();
        assert_eq!(asked, expected);

        // Leia has it as a mod.
        peer.enter("leia", streaming(), festival.as_mod()).await;
        if let Some(welcome) = welcome {
            assert_eq!(peer.asked_for("leia").await.1, [welcome]);
        } else {
            peer.load("leia").await;
            assert!(!peer.was_asked("leia").await);
        }
        peer.shutdown().await;
        core.shutdown().await;
    }
}

#[tokio::test]
async fn optional_packs_take_no_time_from_required_ones() {
    let festival = FestivalFixture::start().await;
    let masks = "masquerade.shared.assets.masks.v1";
    let mask = "object/tangible/wearables/helmet/shared_mask.iff";
    let masks = FestivalFixture::published_by("masquerade", masks, mask).await;
    // Takes connections and never answers.
    let stalled = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = stalled.local_addr().unwrap();
    let dead = sg_proto::StreamManifestDescriptor {
        manifest_url: format!("http://{address}/manifest.json"),
        ..masks.published()
    };
    const TIME: Duration = Duration::from_secs(5);
    for (published, asked_too) in [(masks.published(), true), (dead, false)] {
        let space = festival.space_config(16);
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let publisher = core_client(&core, "masquerade").with_published_packs([published]);
        let _publisher = SharedCoreLink::connect(publisher, &classic_base_catalog())
            .await
            .unwrap();
        let mut cfg = streaming_config(&core, &festival, TIME);
        let key = masks.signer.verifying_key();
        let trust_store = &mut cfg.asset_streaming.trust_store;
        trust_store.pin_origin_key("masquerade", key).unwrap();
        let peer = Peer::connect(cfg).await;

        let started = Instant::now();
        peer.enter("han", streaming(), Vec::new()).await;
        let request = peer.request("han").await;
        assert_eq!(request.manifests.len(), 1 + usize::from(asked_too));
        // A manifest that does not come costs a tenth of the time, and downloads cost nothing.
        let allowed = Duration::from_millis(request.deadline_ms);
        assert!(allowed >= TIME * 4 / 5, "{allowed:?}");

        // The required pack arrives just in time, and nobody starts over before.
        let slow = TIME * 4 / 5;
        sleep(slow.saturating_sub(started.elapsed())).await;
        assert_eq!(peer.turns("han").await.len(), 1);
        assert!(peer.assets_ready("han", request.id).await);
        peer.load("han").await;
        peer.shutdown().await;
        core.shutdown().await;
    }
}

#[tokio::test]
async fn a_player_whose_client_nobody_describes_has_the_galaxys_files_by_either_hash() {
    let festival = FestivalFixture::start().await;
    for space in [festival.space_config(16), festival.space_pinned_by_files()] {
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let config = |galaxy_streams: bool| {
            let time = Duration::from_secs(30);
            let mut cfg = config_with_installed_festival(&core, &festival, time);
            cfg.asset_streaming.enabled = galaxy_streams;
            cfg.asset_streaming.preverified_manifests = vec![festival.signed()];
            cfg
        };

        // An admission that leaves out the client.
        let peer = Peer::connect(config(false)).await;
        peer.admit(&admission(GALAXY, "han")).await;
        peer.load("han").await;
        peer.shutdown().await;

        // One that leaves out the client's files.
        let peer = Peer::connect(config(true)).await;
        peer.enter("leia", Vec::new(), Vec::new()).await;
        peer.load("leia").await;
        assert!(!peer.was_asked("leia").await);
        peer.shutdown().await;
        core.shutdown().await;
    }
}

#[tokio::test]
async fn a_client_that_installed_the_pack_as_a_mod_needs_no_streaming() {
    let festival = FestivalFixture::start().await;

    // Required by the space under either fingerprint, or optional.
    for (space, published) in [
        (festival.space_config(16), None),
        (festival.space_pinned_by_files(), None),
        (plain_cantina(), Some(festival.published())),
    ] {
        let required = published.is_none();
        let core = host_with_policy([space], SpacePolicy::default(), |c| c).await;
        let _witness = LowlightWitness::join_publishing(&core, &festival, published).await;
        let mut cfg = streaming_config(&core, &festival, Duration::from_secs(30));
        cfg.asset_streaming.enabled = false;
        let peer = Peer::connect(cfg).await;

        let classic = vec![SYS_SPATIAL_V1.to_owned()];
        peer.enter("han", classic.clone(), festival.as_mod()).await;
        peer.load("han").await;
        let worn = peer.worn("han", "VEX").await;
        assert_eq!(worn, outfit(FESTIVAL_ROBE_MOUNTED));
        assert!(!peer.was_asked("han").await);

        // Another version of the mod is as good as none, even with the same templates.
        let outdated = older_festival().await.as_mod();
        assert_eq!(outdated[1], festival.as_mod()[1]);
        peer.enter("leia", classic, outdated).await;
        if required {
            let reason = peer.rejected("leia").await;
            assert!(reason.contains(FESTIVAL_PACK), "{reason}");
        } else {
            peer.load("leia").await;
            assert_eq!(peer.worn("leia", "VEX").await, without_robe());
        }
        peer.shutdown().await;
        core.shutdown().await;
    }
    festival.server.shutdown().await;
}
