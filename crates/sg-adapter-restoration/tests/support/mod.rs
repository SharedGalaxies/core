//! A live Shared Core and characters to send there.
#![allow(dead_code)] // Each test binary uses a different subset.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sg_adapter_common::client::{AdapterClientConfig, AdapterToken};
use sg_adapter_common::content_catalog::classic_base_catalog;
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::entry::{EntryMode, InWorldGuardState, ReturnCheckpoint};
use sg_adapter_restoration::dialect::Restoration;
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_client::{InstalledClient, Place};
use sg_collision::{classic_cantina_collision, CollisionWorld};
use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
use sg_modules::{
    AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_EVENTS_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1,
};
use sg_proto::{AssetPackClaim, CharacterShell, ClientSupport, WearableSlot};
use sg_script::{Limits, Package, Program};
use sg_space::scene::fixture::XWING;
use sg_space::{
    AdapterTokenClaims, AdapterTokenIssuer, AdapterTokenVerifier, CharacterRef, PackContents,
    SpaceConfig, SpaceManager, SpacePolicy, StubTokenIssuer, VisitTokenClaims, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};

pub const CANTINA: &str = "cantina";
pub const GALAXY: &str = "restoration";
/// A wearable of Restoration's own that is in no admitted asset pack.
pub const CUSTOM_ROBE: &str = "object/tangible/wearables/robe/shared_robe_mandalorian_s99.iff";
/// The asset pack of [`CUSTOM_ROBE`].
pub const CUSTOM_PACK: &str = "resto.shared.assets.mandalorian_robes.v1";
pub const FOYER: u32 = 1;
pub const BAR: u32 = 2;

pub fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([42; 32])
}

fn adapter_issuer() -> AdapterTokenIssuer {
    AdapterTokenIssuer::from_seed([43; 32])
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

/// Lets an adapter connect as `galaxy`.
pub fn adapter_token(galaxy: &str) -> AdapterToken {
    adapter_issuer()
        .issue(&AdapterTokenClaims {
            origin_galaxy_id: galaxy.into(),
            issued_at_unix: unix_now(),
            expires_at_unix: unix_now() + 300,
            ..Default::default()
        })
        .into()
}

/// A Shared Core hosting the classic cantina.
pub async fn start_core(moderators: &[(&str, &str)]) -> GatewayServer {
    start_core_with(moderators, |config| config).await
}

pub async fn start_core_with(
    moderators: &[(&str, &str)],
    adjust: impl FnOnce(GatewayConfig) -> GatewayConfig,
) -> GatewayServer {
    host_cantina(moderators, &[], adjust).await
}

/// A Shared Core whose cantina also uses the given Capabilities.
pub async fn start_core_offering(packs: &[&str]) -> GatewayServer {
    host_cantina(&[], packs, |config| config).await
}

async fn host_cantina(
    moderators: &[(&str, &str)],
    packs: &[&str],
    adjust: impl FnOnce(GatewayConfig) -> GatewayConfig,
) -> GatewayServer {
    let cantina = cantina_space(CANTINA, moderators, packs, &[ASSETS_CLASSIC_BASE_V1]);
    host([cantina], adjust).await
}

/// A Shared Space in the classic cantina that needs the given packs.
pub fn cantina_space(
    space_id: &str,
    moderators: &[(&str, &str)],
    capabilities: &[&str],
    asset_packs: &[&str],
) -> SpaceConfig {
    let sgcol = classic_cantina_collision().to_bytes().unwrap();
    SpaceConfig {
        space_id: space_id.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: CollisionWorld::from_bytes(&sgcol).unwrap().into(),
        max_visitors: 50,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1].iter().chain(capabilities).copied(),
            asset_packs
                .iter()
                .map(|pack| AssetPackRequirement::local(*pack)),
        ),
        moderators: moderators
            .iter()
            .map(|(galaxy, character)| CharacterRef::new(*galaxy, *character))
            .collect(),
    }
}

/// The classic cantina for clients whose classic content is exactly that of the adapters' catalog.
pub fn pinned_cantina() -> SpaceConfig {
    let hash = classic_base_catalog().pack_hash(&ASSETS_CLASSIC_BASE_V1.into());
    let classic = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    SpaceConfig {
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1],
            [classic.with_catalog_hash(hash.unwrap())],
        ),
        ..cantina_space(CANTINA, &[], &[], &[])
    }
}

/// The claims of a client with another version of the classic content than [`pinned_cantina`] asks
/// for.
pub fn unpatched() -> ClientSupport {
    ClientSupport {
        capabilities: vec![SYS_SPATIAL_V1.into()],
        asset_packs: vec![AssetPackClaim {
            pack_id: ASSETS_CLASSIC_BASE_V1.into(),
            catalog_hash: "sha256:0123".into(),
        }],
    }
}

/// A Shared Core that hosts `spaces` and admits only adapters with a valid token.
pub async fn host(
    spaces: impl IntoIterator<Item = SpaceConfig>,
    adjust: impl FnOnce(GatewayConfig) -> GatewayConfig,
) -> GatewayServer {
    host_with_policy(spaces, SpacePolicy::default(), adjust).await
}

/// A package of scripts from the text of its files.
pub fn package(files: &[(&str, &str)]) -> Arc<Package> {
    let files = files.iter();
    let files = files.map(|(path, text)| (path.to_string(), text.to_string()));
    Arc::new(Package::from_files(files.collect()).unwrap())
}

/// A package of one script that is attached to the whole Shared Space.
pub fn one_script(id: &str, source: &str) -> Arc<Package> {
    let manifest = format!("id = '{id}'\nattach = [{{ script = 'main.luau', to = 'space' }}]");
    package(&[("module.toml", &manifest), ("main.luau", source)])
}

/// A Shared Core whose cantinas use `sg.shared.capability.scene.v1` and run the given packages.
pub async fn host_scripted(cantinas: &[(&str, Program)]) -> GatewayServer {
    let classic = [ASSETS_CLASSIC_BASE_V1];
    let spaces = cantinas.iter().map(|(id, program)| {
        let space = cantina_space(id, &[], &[SYS_SCENE_V1], &classic);
        (space, program.clone())
    });
    host_scripted_spaces(spaces, SpacePolicy::default()).await
}

pub async fn host_scripted_spaces(
    spaces: impl IntoIterator<Item = (SpaceConfig, Program)>,
    policy: SpacePolicy,
) -> GatewayServer {
    host_scripted_within(spaces, policy, Limits::default()).await
}

pub async fn host_scripted_within(
    spaces: impl IntoIterator<Item = (SpaceConfig, Program)>,
    policy: SpacePolicy,
    limits: Limits,
) -> GatewayServer {
    host_scripted_with(classic_contents(), spaces, policy, limits).await
}

/// The same with what is known to be in the classic base pack.
pub async fn host_scripted_with(
    classic: PackContents,
    spaces: impl IntoIterator<Item = (SpaceConfig, Program)>,
    policy: SpacePolicy,
    limits: Limits,
) -> GatewayServer {
    let (spaces, programs): (Vec<_>, Vec<_>) = spaces.into_iter().unzip();
    let handler = handler_with(classic, spaces.clone(), policy);
    for (space, program) in spaces.iter().zip(programs) {
        let run = handler.run_scripts(&space.space_id, program, limits);
        run.unwrap();
    }
    let config = GatewayConfig::new(handler);
    GatewayServer::bind("127.0.0.1:0", config).await.unwrap()
}

/// The configuration of an adapter that knows everything scripts can do.
pub fn scripted_client(core: &GatewayServer, galaxy: &str) -> AdapterClientConfig {
    let config = core_client(core, galaxy);
    config
        .with_handler(SYS_SCENE_V1)
        .with_handler(SYS_EVENTS_V1)
}

/// What the scenes and scripts of these tests show, as if somebody had seen it in the pack.
pub fn classic_contents() -> PackContents {
    let shown = [
        "clienteffect/a.cef",
        "clienteffect/lamp.cef",
        "clienteffect/pl_force_lightning.cef",
        "clienteffect/saber_heavy.cef",
        "clienteffect/saber_plain.cef",
        "clienteffect/sparks.cef",
        "clienteffect/spotlight.cef",
        "object/tangible/furniture/shared_ghost.iff",
        SPECIES_RODIAN_MALE,
        WEARABLE_SHIRT,
        XWING,
        "sound/lamp.snd",
        "sound/music_band.snd",
        "sound/ui_ping.snd",
    ];
    PackContents {
        files: shown
            .into_iter()
            .chain(village::TEMPLATES)
            .map(Into::into)
            .collect(),
        ..PackContents::default()
    }
}

pub fn handler(
    spaces: impl IntoIterator<Item = SpaceConfig>,
    policy: SpacePolicy,
) -> SpaceGatewayHandler {
    handler_with(classic_contents(), spaces, policy)
}

fn handler_with(
    classic: PackContents,
    spaces: impl IntoIterator<Item = SpaceConfig>,
    policy: SpacePolicy,
) -> SpaceGatewayHandler {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.allow_loopback_http_packs(true);
    manager.register_pack(ASSETS_CLASSIC_BASE_V1, classic);
    for space in spaces {
        manager.host_with_policy(space, policy.clone()).unwrap();
    }
    let verifier = AdapterTokenVerifier::new([adapter_issuer().verifying_key()]);
    SpaceGatewayHandler::authenticated(manager, verifier)
}

pub async fn host_with_policy(
    spaces: impl IntoIterator<Item = SpaceConfig>,
    policy: SpacePolicy,
    adjust: impl FnOnce(GatewayConfig) -> GatewayConfig,
) -> GatewayServer {
    let handler = handler(spaces, policy);
    let config = adjust(GatewayConfig::new(handler));
    GatewayServer::bind("127.0.0.1:0", config).await.unwrap()
}

pub fn core_client(core: &GatewayServer, galaxy: &str) -> AdapterClientConfig {
    let url = format!("ws://{}", core.local_addr());
    AdapterClientConfig::new(url, galaxy, "restoration-test", adapter_token(galaxy))
}

pub fn worn(path: &str, color: i32) -> WearableSlot {
    WearableSlot {
        asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
        template_path: path.into(),
        customization_vars: [("/private/index_color_1".into(), color)].into(),
    }
}

/// A character whose outfit has a custom robe between two classic items.
pub fn shell(galaxy: &str, character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: character.to_uppercase(),
        species_template: SPECIES_TWILEK_FEMALE.into(),
        scale: 0.93,
        customization_vars: [
            ("/shared_owner/index_color_skin".into(), 7),
            ("/shared_owner/blend_fat".into(), 255),
        ]
        .into(),
        wearables: vec![
            worn(WEARABLE_SHIRT, 0),
            WearableSlot {
                asset_pack_id: CUSTOM_PACK.into(),
                ..worn(CUSTOM_ROBE, 5)
            },
            worn(WEARABLE_BOOTS, 12),
        ],
        title: "Smuggler".into(),
        biography: String::new(),
    }
}

/// A character's stable object id at home.
pub fn home_oid(character: &str) -> u64 {
    character.bytes().fold(44_000_000_000, |oid, byte| {
        oid * 7 % 90_000_000_007 + u64::from(byte)
    })
}

pub fn token(character: &str) -> Vec<u8> {
    format!("login-{character}").into_bytes()
}

pub fn checkpoint() -> ReturnCheckpoint {
    ReturnCheckpoint::outdoor("tatooine", [3528.5, 5.25, -4804.75], 1.25)
}

/// A cell of a building at home.
pub const HOME_CELL: u64 = 1_082_877;
pub const HOME_CELL_NUMBER: u32 = 6;

/// A place inside [`HOME_CELL`].
pub fn indoor_checkpoint() -> ReturnCheckpoint {
    ReturnCheckpoint::indoor(
        "naboo",
        HOME_CELL,
        [-3.75, 1.5, 12.25],
        [3480.25, 6.75, -4790.5],
        -0.5,
    )
}

fn visit_token(issuer: &StubTokenIssuer, galaxy: &str, character: &str, space: &str) -> String {
    issuer.issue(&VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: space.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    })
}

/// A visit token for the cantina that looks right but is signed by a stranger.
pub fn forged_token(galaxy: &str, character: &str) -> String {
    visit_token(
        &StubTokenIssuer::from_seed([1; 32]),
        galaxy,
        character,
        CANTINA,
    )
}

/// Entry from character select.
pub fn admission(galaxy: &str, character: &str) -> EntryAdmission {
    admission_to(CANTINA, galaxy, character)
}

pub fn admission_to(space_id: &str, galaxy: &str, character: &str) -> EntryAdmission {
    EntryAdmission {
        canonical_character_id: character.into(),
        home_oid: home_oid(character),
        space_id: space_id.into(),
        visit_token: visit_token(&issuer(), galaxy, character, space_id),
        shell: shell(galaxy, character),
        mode: EntryMode::CharacterSelect,
        in_world: None,
        client: None,
        ship: None,
    }
}

/// Entry from the game world, to return to [`checkpoint`].
pub fn in_world_admission(galaxy: &str, character: &str) -> EntryAdmission {
    EntryAdmission {
        mode: EntryMode::InWorldAddon,
        in_world: Some(InWorldGuardState {
            in_combat: false,
            in_trade: false,
            checkpoint: checkpoint(),
        }),
        ..admission(galaxy, character)
    }
}

/// The CRC under which the Restoration client knows a template.
pub fn client_crc(path: &str) -> u32 {
    Restoration::template(path)
}

/// Beyond the wall beside the portal. From the end of [`through_the_portal`] it is a step of less
/// than four metres, which the speed limit allows, so that only the wall can stop it.
pub fn beyond_the_wall() -> Place {
    bar(2.5, -0.5)
}

pub fn foyer(x: f32, z: f32) -> Place {
    Place::new(FOYER, x, 0.0, z)
}

pub fn bar(x: f32, z: f32) -> Place {
    Place::new(BAR, x, 0.0, z)
}

/// From the arrival point through the portal into the cantina.
pub fn through_the_portal() -> Vec<Place> {
    vec![foyer(0.0, -0.2), bar(0.0, 0.2), bar(0.0, 2.5)]
}

pub async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

pub mod witness {
    //! A visitor from a third galaxy that records what the Shared Core tells it.

    use sg_adapter_common::content_catalog::classic_base_catalog;
    use sg_adapter_restoration::link::{LinkEvent, SharedCoreLink};
    use sg_gateway::GatewayServer;
    use sg_proto::Payload;

    use super::{admission, core_client, within};

    const GALAXY: &str = "witness-galaxy";

    #[derive(Clone, Debug, PartialEq)]
    pub enum News {
        Joined(u64),
        Left(u64),
        Said(u64, String),
    }

    pub struct Witness {
        link: SharedCoreLink,
    }

    impl Witness {
        pub async fn join(core: &GatewayServer) -> Self {
            let config = core_client(core, GALAXY);
            let mut link = SharedCoreLink::connect(config, &classic_base_catalog())
                .await
                .unwrap();
            link.begin_entry(&admission(GALAXY, "biggs"), false)
                .await
                .unwrap();
            link.request_entry("biggs").await.unwrap();
            let event = within("the witness", link.next_event()).await;
            assert!(matches!(event, LinkEvent::Entered(_)), "{event:?}");
            Self { link }
        }

        /// Everything new, including all that the Shared Core has done until now.
        pub async fn news(&mut self) -> Vec<News> {
            let fence = self.link.fence().await;
            let mut news = Vec::new();
            loop {
                match within("the fence", self.link.next_event()).await {
                    LinkEvent::FenceReturned(number) if number == fence => return news,
                    LinkEvent::Frame { visit_id, payload } => news.extend(read(visit_id, payload)),
                    _ => {}
                }
            }
        }

        /// The next piece of news.
        pub async fn next(&mut self) -> News {
            loop {
                let event = within("news", self.link.next_event()).await;
                if let LinkEvent::Frame { visit_id, payload } = event {
                    if let Some(news) = read(visit_id, payload) {
                        return news;
                    }
                }
            }
        }
    }

    fn read(visit_id: u64, payload: Payload) -> Option<News> {
        match payload {
            Payload::VisitorJoined(joined) => Some(News::Joined(joined.visitor?.visit_id)),
            Payload::VisitorLeft(_) => Some(News::Left(visit_id)),
            Payload::SpatialChat(chat) => Some(News::Said(visit_id, chat.text)),
            _ => None,
        }
    }
}

pub mod scripted {
    //! A Shared Core that lets everyone in and otherwise only does what a test tells it to.

    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use sg_gateway::{AdapterConnection, Frame, GatewayConfig, GatewayHandler, GatewayServer};
    use sg_modules::ASSETS_CLASSIC_BASE_V1;
    use sg_proto::{
        EnterSpaceResponse, ErrorCode, ErrorResponse, HookFrame, HookVerdict, MoveCorrection,
        MoveIntent, MoveRejection, Payload, Transform,
    };

    /// What [`ScriptedCore`] does with commands and triggers.
    #[derive(Clone, Copy, Debug, Default, PartialEq)]
    pub enum Hooks {
        /// The space does not use `sg.server.capability.double_hooks.v1`.
        #[default]
        Unused,
        /// It uses it, and answers only with [`ScriptedCore::decide`].
        Silent,
        /// It uses it, and refuses to read them.
        Refused,
    }

    #[derive(Clone, Default)]
    pub struct ScriptedCore {
        moves: Arc<Mutex<Vec<MoveIntent>>>,
        /// Corrections to send as soon as the move with that index arrives.
        answers: Arc<Mutex<Vec<(usize, Vec<MoveCorrection>)>>>,
        visit_tokens: Arc<Mutex<Vec<String>>>,
        leaves: Arc<Mutex<Vec<u64>>>,
        reject_visit_ready: Arc<AtomicBool>,
        hooks: Arc<Mutex<Hooks>>,
        /// What adapters asked about doubles, with the visits.
        asked: Arc<Mutex<Vec<(u64, HookFrame)>>>,
        adapter: Arc<Mutex<Option<AdapterConnection>>>,
    }

    pub const ARRIVAL: Transform = Transform {
        cell_id: 1,
        x: 0.0,
        y: 0.0,
        z: -3.0,
        yaw: 0.0,
    };

    impl ScriptedCore {
        pub async fn start(&self) -> GatewayServer {
            let config = GatewayConfig::new(self.clone());
            GatewayServer::bind("127.0.0.1:0", config).await.unwrap()
        }

        /// Once `count` moves have arrived, rejects the ones with the given sequence numbers.
        pub fn after(&self, count: usize, rejected: &[u64], back_to: Transform) {
            let corrections = rejected.iter().map(|&client_seq| MoveCorrection {
                client_seq,
                transform: Some(back_to),
                reason: MoveRejection::Blocked.into(),
                ack_seq: client_seq,
            });
            let mut answers = self.answers.lock().unwrap();
            answers.push((count, corrections.collect()));
        }

        /// X of the target of every move so far.
        pub fn targets(&self) -> Vec<f32> {
            let moves = self.moves.lock().unwrap();
            moves
                .iter()
                .map(|intent| intent.target.unwrap().x)
                .collect()
        }

        /// The visit token of every entry so far.
        pub fn visit_tokens(&self) -> Vec<String> {
            self.visit_tokens.lock().unwrap().clone()
        }

        pub fn with_hooks(hooks: Hooks) -> Self {
            let core = Self::default();
            *core.hooks.lock().unwrap() = hooks;
            core
        }

        /// The commands and triggers so far, with their visits.
        pub fn asked(&self) -> Vec<(u64, HookFrame)> {
            self.asked.lock().unwrap().clone()
        }

        pub async fn wait_for_asked(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.asked().len() < count {
                assert!(Instant::now() < deadline, "only got {:?}", self.asked());
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        /// Lets something go ahead, in the name of a visit.
        pub fn decide(&self, visit_id: u64, hook_id: u64) {
            let verdict = HookFrame::HookVerdict(HookVerdict {
                hook_id,
                allowed: true,
                data_json: "{}".into(),
            });
            let adapter = self.adapter.lock().unwrap();
            adapter.as_ref().unwrap().send(visit_id, verdict);
        }

        /// Simulates a legacy Core that ignores `defer_ready` and rejects `VisitReady` with
        /// `UnexpectedPayload`.
        pub fn reject_visit_ready(&self) {
            self.reject_visit_ready.store(true, Ordering::Release);
        }

        /// Visit ids for which `LeaveSpace` arrived.
        pub fn leaves(&self) -> Vec<u64> {
            self.leaves.lock().unwrap().clone()
        }

        pub async fn wait_for_leaves(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.leaves().len() < count {
                assert!(
                    Instant::now() < deadline,
                    "only got leaves {:?}",
                    self.leaves()
                );
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }

        pub async fn wait_for_moves(&self, count: usize) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.targets().len() < count {
                assert!(Instant::now() < deadline, "only got {:?}", self.targets());
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }

    impl GatewayHandler for ScriptedCore {
        fn frame_received(
            &self,
            adapter: &AdapterConnection,
            frame: Frame,
        ) -> Result<(), ErrorResponse> {
            match frame.payload {
                Payload::EnterSpace(request) => {
                    self.visit_tokens.lock().unwrap().push(request.visit_token);
                    *self.adapter.lock().unwrap() = Some(adapter.clone());
                    adapter.send(
                        0,
                        EnterSpaceResponse {
                            request_seq: frame.seq,
                            space_id: request.space_id,
                            visit_id: frame.seq,
                            transform: Some(ARRIVAL),
                            asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
                            takes_commands: *self.hooks.lock().unwrap() != Hooks::Unused,
                            ..Default::default()
                        },
                    );
                }
                Payload::MoveIntent(intent) => {
                    let mut moves = self.moves.lock().unwrap();
                    moves.push(intent);
                    let mut answers = self.answers.lock().unwrap();
                    answers.retain(|(count, corrections)| {
                        let due = *count == moves.len();
                        if due {
                            for correction in corrections {
                                adapter.send(frame.visit_id, *correction);
                            }
                        }
                        !due
                    });
                }
                Payload::VisitReady(_) if self.reject_visit_ready.load(Ordering::Acquire) => {
                    return Err(ErrorResponse::new(
                        ErrorCode::UnexpectedPayload,
                        "this legacy Shared Core does not support VisitReady",
                    ));
                }
                Payload::ModuleFrame(module) => {
                    if let Some(Ok(asked)) = HookFrame::decode(&module) {
                        self.asked.lock().unwrap().push((frame.visit_id, asked));
                        if *self.hooks.lock().unwrap() != Hooks::Silent {
                            return Err(ErrorResponse::new(
                                ErrorCode::ModuleNotDeclared,
                                "the space does not use `sg.server.capability.double_hooks.v1`",
                            ));
                        }
                    }
                }
                Payload::LeaveSpace(_) => {
                    self.leaves.lock().unwrap().push(frame.visit_id);
                }
                _ => {}
            }
            Ok(())
        }
    }
}

pub mod peer {
    //! Galaxies without a game, driven frame by frame.

    use std::time::{Duration, Instant};

    use sg_adapter_common::client::AdapterClientConfig;
    use sg_adapter_restoration::test_adapter::{TestAdapter, TestAdapterConfig};
    use sg_adapter_restoration::test_client::Place;
    use sg_gateway::GatewayServer;

    use super::core_client;

    /// How long a frame waits for the Shared Core.
    pub const FRAME: Duration = Duration::from_millis(2);

    pub async fn start(core: &GatewayServer, galaxy: &str) -> TestAdapter {
        start_with(core_client(core, galaxy)).await
    }

    pub async fn start_with(shared_core: AdapterClientConfig) -> TestAdapter {
        let config = TestAdapterConfig::classic(shared_core);
        TestAdapter::connect(config).await.unwrap()
    }

    pub fn near(place: Place, goal: Place) -> bool {
        let close = |axis: usize| (place.position[axis] - goal.position[axis]).abs() < 0.01;
        place.cell == goal.cell && (0..3).all(close)
    }

    /// Runs frames of every galaxy until `condition` holds.
    pub async fn run_until<const N: usize>(
        peers: &mut [&mut TestAdapter; N],
        what: &str,
        condition: impl Fn([&TestAdapter; N]) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition(peers.each_ref().map(|peer| &**peer)) {
            assert!(Instant::now() < deadline, "waited in vain until {what}");
            for peer in peers.iter_mut() {
                peer.run(FRAME).await;
            }
        }
    }
}

pub mod village {
    //! A scene with a world of its own that no galaxy knows: two houses, a stall and a speeder on a
    //! field, made of files that every client has.

    use std::collections::BTreeMap;

    use sg_adapter_common::client::AdapterClientConfig;
    use sg_adapter_common::installed::InstalledFiles;
    use sg_adapter_restoration::test_client::Place;
    use sg_gateway::GatewayServer;
    use sg_modules::{SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_WORLD_V1};
    use sg_space::scene::fixture::{self, HALL, HUT, SPEEDER, STALL};
    use sg_space::scene::{build, check_installed_world, installed_world_pack, SceneDescription};
    use sg_space::{SpaceConfig, DEFAULT_SPATIAL_CHAT_RANGE};

    use super::scripted_client;

    pub const TEMPLATES: [&str; 4] = [HUT, HALL, STALL, SPEEDER];
    pub const WORLD: &str = "sg.shared.assets.world.test_village.v1";
    pub const TERRAIN: &str = "terrain/test_village.trn";
    /// The height of the field, and of the floors in the houses when one stands on it.
    pub const GROUND: f32 = 5.0;
    pub const FLOOR: f32 = 0.3;

    /// The village as a Shared Space, with changes to its description.
    pub fn space(space_id: &str, change: impl FnOnce(&mut SceneDescription)) -> SpaceConfig {
        space_of(space_id, &fixture::village_files(), change)
    }

    /// The same, made of other files.
    pub fn space_of(
        space_id: &str,
        files: &BTreeMap<String, Vec<u8>>,
        change: impl FnOnce(&mut SceneDescription),
    ) -> SpaceConfig {
        let mut description = fixture::village();
        description.pack = Some(ASSETS_CLASSIC_BASE_V1.into());
        description.world.pack = None;
        change(&mut description);
        let built = build(&description, files).unwrap();
        SpaceConfig {
            space_id: space_id.into(),
            scene_id: built.scene_id,
            scene: built.scene,
            max_visitors: 20,
            spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
            requirements: SpaceRequirements {
                requires: built.requires,
                asset_packs: built.asset_packs,
                ..Default::default()
            },
            moderators: Default::default(),
        }
    }

    /// What a galaxy lists of its client's files, which has nothing to do with the village.
    pub fn client_files() -> InstalledFiles {
        let hash = check_installed_world(&fixture::village_files(), "test_village").unwrap();
        let pack = installed_world_pack("test_village").to_string();
        assert_eq!(pack, WORLD);
        InstalledFiles {
            worlds: [(pack, hash)].into(),
            templates: TEMPLATES.map(String::from).into(),
        }
    }

    /// The configuration of an adapter that can show any scene made of its client's files.
    pub fn client(core: &GatewayServer, galaxy: &str) -> AdapterClientConfig {
        scripted_client(core, galaxy)
            .with_handler(SYS_WORLD_V1)
            .with_installed(client_files())
    }

    pub fn field(x: f32, z: f32) -> Place {
        Place::new(0, x, GROUND, z)
    }

    /// A place in the hut, whose cells are 1 and 2, or in the hall, whose cells are 3 to 5.
    pub fn room(cell: u32, x: f32, z: f32) -> Place {
        Place::new(cell, x, FLOOR, z)
    }

    /// The porch of the hut is part of the outdoors.
    pub fn porch() -> Place {
        Place::new(0, 0.0, GROUND + FLOOR, 9.0)
    }
}

pub mod sector {
    //! The scene and the packages in `spaces/sector`, as creators get them. Its files are stand-ins,
    //! because the real ones are the game's.

    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::sync::Arc;

    use sg_adapter_common::client::AdapterClientConfig;
    use sg_adapter_common::installed::InstalledFiles;
    use sg_adapter_restoration::test_client::ClientLogin;
    use sg_gateway::GatewayServer;
    use sg_modules::{
        resolve, ModuleLibrary, Needs, SpaceDefinition, SpaceScript, SYS_FLIGHT_V1, SYS_WORLD_V1,
    };
    use sg_script::{Limits, Package, Program};
    use sg_space::scene::fixture::{space_terrain, template, XWING};
    use sg_space::scene::{build, check_installed_world, installed_world_pack, SceneDescription};
    use sg_space::{SpaceConfig, SpacePolicy, DEFAULT_SPATIAL_CHAT_RANGE};

    use super::{host_scripted_within, scripted_client};

    pub const SECTOR: &str = "sector";
    const WORLD: &str = "space_light1";
    /// What the script of the sector puts there besides what the scene names.
    const SPAWNED: &str = "object/static/space/asteroid/shared_asteroid_iron_small_01.iff";

    fn folder() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spaces/sector")
    }

    pub fn package(path: &str) -> Arc<Package> {
        Arc::new(Package::load(&folder().join(path)).unwrap())
    }

    /// The combat module with other options than those that it comes with.
    pub fn dogfight(options: serde_json::Value) -> Arc<Package> {
        let mut files = BTreeMap::new();
        for file in std::fs::read_dir(folder().join("modules/dogfight")).unwrap() {
            let file = file.unwrap();
            let text = std::fs::read_to_string(file.path()).unwrap();
            files.insert(file.file_name().into_string().unwrap(), text);
        }
        let mut chosen: serde_json::Value = serde_json::from_str(&files["options.json"]).unwrap();
        for (name, value) in options.as_object().unwrap() {
            assert!(chosen.get(name).is_some(), "there is no option `{name}`");
            chosen[name] = value.clone();
        }
        files.insert("options.json".into(), chosen.to_string());
        Arc::new(Package::from_files(files).unwrap())
    }

    pub fn scene() -> SceneDescription {
        let text = std::fs::read_to_string(folder().join("scene.toml")).unwrap();
        toml::from_str(&text).unwrap()
    }

    fn templates() -> BTreeSet<String> {
        let named = scene().objects.into_iter().map(|object| object.template);
        named.chain([XWING.into(), SPAWNED.into()]).collect()
    }

    fn files() -> BTreeMap<String, Vec<u8>> {
        let terrain = (format!("terrain/{WORLD}.trn"), space_terrain(16_384.0));
        let templates = templates().into_iter();
        let templates = templates.map(|name| (name, template(None, None)));
        templates.chain([terrain]).collect()
    }

    /// What a galaxy lists of its client's files.
    pub fn client_files() -> InstalledFiles {
        let hash = check_installed_world(&files(), WORLD).unwrap();
        InstalledFiles {
            worlds: [(installed_world_pack(WORLD).to_string(), hash)].into(),
            templates: templates(),
        }
    }

    /// A Shared Core with the sector, where the rules are those of the `packages`.
    #[derive(Default)]
    pub struct Sector<'a> {
        pub packages: Vec<Arc<Package>>,
        pub decisions: &'a [(&'a str, &'a [&'a str])],
        pub spectators: Option<&'a [&'a str]>,
        /// What to change of the scene.
        pub change: Option<fn(&mut SceneDescription)>,
    }

    impl Sector<'_> {
        pub fn space(&self) -> SpaceConfig {
            let mut scene = scene();
            if let Some(change) = self.change {
                change(&mut scene);
            }
            let built = build(&scene, &files()).unwrap();
            let mut library = ModuleLibrary::default();
            for pack in &built.asset_packs {
                library.add_asset_pack(pack.clone()).unwrap();
            }
            let (modules, own): (Vec<_>, Vec<_>) = self
                .packages
                .iter()
                .partition(|package| package.id().contains(".server.script."));
            for module in &modules {
                let needs = module.needs().clone();
                library
                    .add_portable_module(module.id().into(), needs)
                    .unwrap();
            }
            let scripts = own.iter().map(|script| SpaceScript {
                name: script.id().into(),
                needs: script.needs().clone(),
            });
            let definition = SpaceDefinition {
                scene: Needs::new(
                    built.requires.iter().cloned(),
                    built.asset_packs.iter().map(|pack| pack.id.clone()),
                ),
                uses: modules.iter().map(|module| module.id().into()).collect(),
                scripts: scripts.collect(),
                spectators: self
                    .spectators
                    .map(|ids| ids.iter().map(|id| (*id).into()).collect()),
                ..Default::default()
            };
            SpaceConfig {
                space_id: SECTOR.into(),
                scene_id: built.scene_id,
                scene: built.scene,
                max_visitors: 20,
                spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
                requirements: resolve(&definition, &library).unwrap().requirements,
                moderators: Default::default(),
            }
        }

        pub async fn host(self) -> GatewayServer {
            let space = self.space();
            let decisions = self.decisions.iter().map(|(question, order)| {
                let order = order.iter().map(|id| id.to_string()).collect();
                (question.to_string(), order)
            });
            let program = Program::new(self.packages, &decisions.collect()).unwrap();
            let policy = SpacePolicy::default();
            host_scripted_within([(space, program)], policy, Limits::default()).await
        }
    }

    /// The configuration of an adapter for a galaxy whose clients have the files of the sector, and
    /// which supports what `supports` names besides scenes and flight.
    pub fn client(core: &GatewayServer, galaxy: &str, supports: &[&str]) -> AdapterClientConfig {
        let known = scripted_client(core, galaxy).with_handler(SYS_WORLD_V1);
        let known = known.with_handler(SYS_FLIGHT_V1);
        let supports = supports.iter();
        supports
            .fold(known, |config, id| config.with_handler(*id))
            .with_installed(client_files())
    }

    /// A game client that has the templates of the sector.
    pub fn login(login: ClientLogin) -> ClientLogin {
        let templates = templates();
        templates
            .iter()
            .fold(login, |login, template| login.with_template(template))
    }
}
