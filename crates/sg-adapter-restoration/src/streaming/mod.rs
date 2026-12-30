//! Loading-screen asset streaming, `sg.client.capability.assets_stream.v1`: what a visitor's game
//! client still has to get before it can show a Shared Space.
//!
//! [`PackStreaming`] compares what the Shared Core announces with what the client says that it has,
//! fetches and verifies the manifests of the rest, and says which asset packs the client has to
//! mount. It knows nothing of how an adapter talks to its clients. The adapter passes on each
//! [`Step`] and lets the visitor arrive with the last one.

mod packs;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use sg_adapter_common::client::AdapterClientConfig;
use sg_assets::{
    encode_verifying_key, AssetFetcher, AssetManifest, FetchError, FetchPolicy, ManifestTrustStore,
    ManifestVerifier, SignedAssetManifest,
};
use sg_modules::{AssetPackId, SYS_ASSETS_STREAM_V1};
use sg_proto::{AssetPackClaim, ClientSupport, StreamManifestDescriptor};
use tokio::task::{AbortHandle, JoinSet};
use tokio::time::{sleep_until, Instant};

use crate::link::EnteredVisit;
use crate::presentation::Presenter;
use packs::{
    obtain_packs, source_of, MountedFiles, ObtainedPacks, SharedManifests, VerifiedPack, WantedPack,
};

#[derive(Clone, Debug, Default)]
pub struct AssetStreamingConfig {
    /// Whether clients that can stream asset packs are told to.
    pub enabled: bool,
    /// Ed25519 verifying keys for validating signed asset pack manifests, pinned to their
    /// publishers: Origin Galaxies and creators. With keys but without streaming, clients can still
    /// have the packs installed as mods.
    pub trust_store: ManifestTrustStore,
    /// Allows `http://127.0.0.1`, `http://[::1]`, and `http://localhost` manifest/bundle URLs
    /// for local development and CI tests. Remote URLs remain strictly `https://`.
    pub allow_loopback_http_manifests: bool,
    /// Locally verified manifests whose `(pack_id, signature)` bindings are already trusted without
    /// contacting a remote CDN. They say nothing about what clients have:
    /// [`Presenter::with_installed`] does.
    pub preverified_manifests: Vec<SignedAssetManifest>,
}

/// Verified metadata of an asset pack that a client is to mount.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreparedAssetManifest {
    pub pack_id: String,
    pub origin_galaxy_id: String,
    pub namespace_prefix: String,
    pub manifest_url: String,
    pub signature: String,
    pub pinned_public_keys_b64: Vec<String>,
    /// Whether the client can do without the pack. It then reports as mounted what it could get.
    pub optional: bool,
}

/// What a client is asked to mount while it loads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountRequest {
    /// Every report about the request has to name it. An earlier one is out of date.
    pub id: u64,
    pub space_id: String,
    pub manifests: Vec<PreparedAssetManifest>,
    pub deadline_ms: u64,
}

/// What a client can display once it has everything that it is going to get.
#[derive(Clone, Debug)]
pub struct ClientPacks {
    pub presenter: Presenter,
    /// The packs that it mounted, for the Shared Core to know.
    pub acquired: Vec<AssetPackClaim>,
}

/// How a visitor's way into a Shared Space goes on.
#[derive(Clone, Debug)]
pub enum Step {
    /// The manifests are on their way. [`PackStreaming::next`] tells when they are there.
    Fetching,
    /// The client has to mount asset packs. [`PackStreaming::mounted`] or [`PackStreaming::failed`]
    /// goes on.
    Mount(MountRequest),
    /// The visitor can arrive.
    Ready(ClientPacks),
    /// The visitor has to go home, for this reason.
    Refused(String),
}

/// What a Shared Space asks of a visitor's client and what that has.
struct Needs {
    space_id: String,
    /// The announced versions of the packs that the space requires.
    required: Vec<StreamManifestDescriptor>,
    /// The packs that the space admits.
    admitted: BTreeSet<AssetPackId>,
    /// Packs that Origin Galaxies publish so that others can see their characters as they are.
    optional: Vec<StreamManifestDescriptor>,
    client: ClientSupport,
}

/// A visitor whose client may lack asset packs.
struct Preparation {
    id: u64,
    needs: Needs,
    /// When the client has to be done.
    deadline: Instant,
    /// What the client can display, once `stage` is [`Stage::Mounting`] with all of the required
    /// asset packs.
    presenter: Presenter,
    stage: Stage,
}

enum Stage {
    /// A background task fetches the manifests.
    Fetching(AbortHandle),
    /// The client was told to mount asset packs.
    Mounting(Mounting),
}

#[derive(Default)]
struct Mounting {
    required: Vec<VerifiedPack>,
    /// Packs the client may fail to get.
    optional: Vec<VerifiedPack>,
    /// When to go on without the `optional` ones, if none is required. The visitor's own time to
    /// arrive runs on.
    give_up_optional: Option<Instant>,
}

/// The manifests for a [`Preparation`], by character and preparation id.
type FetchedManifests = (String, u64, Result<ObtainedPacks, String>);

/// Gets the clients of one Origin Galaxy's visitors the asset packs that they lack.
pub struct PackStreaming {
    config: AssetStreamingConfig,
    /// Presents everything the galaxy's own clients have.
    installed: Presenter,
    /// The asset packs that the galaxy's own client files include.
    asset_packs: BTreeSet<AssetPackId>,
    fetcher: Option<AssetFetcher>,
    /// Running fetches add to them at any time.
    manifests: SharedManifests,
    /// One task for each preparation in [`Stage::Fetching`].
    fetches: JoinSet<FetchedManifests>,
    /// By character.
    preparations: BTreeMap<String, Preparation>,
    last_id: u64,
    /// The packs that each character's client was asked to mount.
    asked: BTreeMap<String, Vec<String>>,
}

impl PackStreaming {
    /// `presenter` presents what the galaxy's own clients have, which `shared_core` declares. If
    /// streaming is enabled, that declares it as well from now on.
    pub fn new(
        config: AssetStreamingConfig,
        shared_core: &mut AdapterClientConfig,
        presenter: &Presenter,
    ) -> Result<Self, FetchError> {
        if config.enabled {
            *shared_core = shared_core.clone().with_handler(SYS_ASSETS_STREAM_V1);
        }
        // Installed mods are checked against their manifests as well.
        let verifies = !config.trust_store.is_empty();
        let fetcher = if config.enabled || verifies {
            let policy = FetchPolicy::default()
                .with_allow_loopback_http(config.allow_loopback_http_manifests);
            Some(AssetFetcher::new(policy)?)
        } else {
            None
        };
        let declared = shared_core.all_asset_packs();
        let declared = declared.iter().map(|id| AssetPackId::from(id.as_str()));
        let asset_packs = declared.chain(presenter.admitted().iter().cloned());

        let manifests = SharedManifests::default();
        for signed in &config.preverified_manifests {
            let signed = Arc::new(signed.clone());
            manifests.lock().verified.insert(signed);
        }
        let installed = presenter.clone().for_galaxy(&shared_core.origin_galaxy_id);
        Ok(Self {
            installed: installed.with_files(shared_core.installed.clone()),
            asset_packs: asset_packs.collect(),
            fetcher,
            manifests,
            fetches: JoinSet::new(),
            preparations: BTreeMap::new(),
            last_id: 0,
            asked: BTreeMap::new(),
            config,
        })
    }

    /// Finds out what the client of a visitor that the Shared Core let in still needs. It has until
    /// `deadline`.
    pub fn begin(
        &mut self,
        entered: &EnteredVisit,
        client: ClientSupport,
        deadline: Instant,
    ) -> Step {
        let scene = entered.scene_descriptor.iter();
        let announced = scene.flat_map(|scene| &scene.stream_manifests);
        let required = announced.filter(|descriptor| {
            let pack = AssetPackId::from(descriptor.pack_id.as_str());
            entered.asset_packs.contains(&pack)
        });
        let needs = Needs {
            space_id: entered.space_id.clone(),
            required: required.cloned().collect(),
            admitted: entered.asset_packs.clone(),
            optional: entered.optional_packs.clone(),
            client,
        };
        let character = &entered.canonical_character_id;
        match self.obtain(character, needs, deadline) {
            Ok(step) => step,
            Err(reason) => Step::Refused(reason),
        }
    }

    /// Reports that a client has settled what [`Step::Mount`] asked of it, with the packs that it
    /// mounted.
    ///
    /// The visitor is refused if any required pack is missing. So it is if the client had one already
    /// and a manifest that arrived in the meantime tells that this is not the right version. An
    /// optional one that is missing only leaves out what it would have shown.
    ///
    /// `None` if the pending request is not the one with this `id`: the report is out of date.
    pub fn mounted(&mut self, character: &str, id: u64, mounted_packs: &[String]) -> Option<Step> {
        self.mounting(character, id)?;
        let Preparation {
            needs,
            presenter,
            stage: Stage::Mounting(mounting),
            ..
        } = self.preparations.remove(character)?
        else {
            return None;
        };
        let is_mounted = |(pack, _): &VerifiedPack| mounted_packs.contains(&pack.pack_id);
        let missing = mounting.required.iter().find(|pack| !is_mounted(pack));
        if let Some((missing, _)) = missing {
            let missing = &missing.pack_id;
            let reason = format!("client did not mount required streamed asset pack `{missing}`");
            return Some(Step::Refused(reason));
        }
        let mut optional = mounting.optional;
        optional.retain(is_mounted);
        // They were compatible all together, so they are without those that did not arrive.
        let files = &mut MountedFiles::default();
        let (presenter, optional) = with_optional(presenter, files, &optional);
        let acquired = mounting.required.iter().chain(&optional);
        let acquired = acquired.map(|(descriptor, signed)| AssetPackClaim {
            pack_id: descriptor.pack_id.clone(),
            catalog_hash: signed.manifest.files_hash(),
        });
        let acquired = acquired.collect();
        Some(self.ready(&needs, presenter, &mounting.required, acquired))
    }

    /// Reports that a client failed to settle or mount what [`Step::Mount`] asked of it. Without any
    /// optional pack in it, the visitor is refused. Otherwise the client is asked again for the
    /// required ones alone, or the visitor arrives without any.
    ///
    /// `None` if the pending request is not the one with this `id`: the report is out of date.
    pub fn failed(&mut self, character: &str, id: u64, reason: &str) -> Option<Step> {
        if self.mounting(character, id)?.optional.is_empty() {
            self.preparations.remove(character);
            return Some(Step::Refused(reason.to_owned()));
        }
        tracing::warn!(reason, "going without the optional asset packs");
        self.go_on_without_optional(character)
    }

    /// Waits until a visitor's way goes on by itself: its manifests are there, or its client took too
    /// long over packs that it can do without. Nothing is lost if this is dropped before.
    pub async fn next(&mut self) -> (String, Step) {
        loop {
            let waiting = self.preparations.iter();
            let waiting = waiting.filter_map(|(character, preparation)| match &preparation.stage {
                Stage::Mounting(mounting) => Some((mounting.give_up_optional?, character.clone())),
                Stage::Fetching(_) => None,
            });
            let first = waiting.min();
            let given_up = async {
                match &first {
                    Some((at, character)) => {
                        sleep_until(*at).await;
                        character.clone()
                    }
                    None => std::future::pending().await,
                }
            };
            let (character, step) = tokio::select! {
                Some(fetched) = self.fetches.join_next() => match fetched {
                    Ok((character, id, fetched)) => {
                        let step = self.manifests_fetched(&character, id, fetched);
                        (character, step)
                    }
                    Err(error) => {
                        // The visitor goes home when its time is up.
                        if !error.is_cancelled() {
                            tracing::error!(%error, "a manifest fetch failed");
                        }
                        continue;
                    }
                },
                character = given_up => {
                    let step = self.go_on_without_optional(&character);
                    (character, step)
                }
            };
            if let Some(step) = step {
                return (character, step);
            }
        }
    }

    /// Forgets a visitor who went home, and returns the packs that its client can unmount.
    pub fn end(&mut self, character: &str) -> Vec<String> {
        let ended = self.preparations.remove(character);
        if let Some(Stage::Fetching(fetch)) = ended.map(|ended| ended.stage) {
            fetch.abort();
        }
        self.asked.remove(character).unwrap_or_default()
    }

    fn mounting(&self, character: &str, id: u64) -> Option<&Mounting> {
        let pending = self.preparations.get(character)?;
        match &pending.stage {
            Stage::Mounting(mounting) if pending.id == id => Some(mounting),
            _ => None,
        }
    }

    fn next_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Goes on with a visitor who can be in the Shared Space if its client has the asset packs.
    fn obtain(&mut self, character: &str, needs: Needs, deadline: Instant) -> Result<Step, String> {
        let client = &needs.client;
        let optional = needs.optional.iter();
        let optional = optional.map(|descriptor| AssetPackId::from(descriptor.pack_id.as_str()));
        let mut packs = needs.admitted.clone();
        packs.extend(optional.filter(|pack| self.has_own_pack(client, pack)));
        let presenter = self.installed.limited_to(&packs);
        let presenter = presenter.map_err(|error| error.to_string())?;

        let required = self.packs_to_obtain(&needs)?;
        let optional = self.optional_packs_to_obtain(&needs);
        let wanted = !(required.is_empty() && optional.is_empty());
        let Some(fetcher) = self.fetcher.clone().filter(|_| wanted) else {
            return Ok(self.ready(&needs, presenter, &[], Vec::new()));
        };

        let verifier = ManifestVerifier::new(self.config.trust_store.clone())
            .with_allow_loopback_http(self.config.allow_loopback_http_manifests);
        let id = self.next_id();
        let visitor = character.to_owned();
        let manifests = self.manifests.clone();
        let fetch = self.fetches.spawn(async move {
            let packs = obtain_packs(
                &fetcher, &verifier, &manifests, required, optional, deadline,
            );
            (visitor, id, packs.await)
        });
        let preparation = Preparation {
            id,
            needs,
            deadline,
            presenter,
            stage: Stage::Fetching(fetch),
        };
        self.preparations.insert(character.to_owned(), preparation);
        Ok(Step::Fetching)
    }

    /// Goes on with a visitor whose manifests are there: its client mounts the asset packs it
    /// lacks, or it arrives at once if it lacks none.
    fn manifests_fetched(
        &mut self,
        character: &str,
        id: u64,
        fetched: Result<ObtainedPacks, String>,
    ) -> Option<Step> {
        let current = self.preparations.get(character);
        if current.is_none_or(|preparation| preparation.id != id) {
            return None;
        }
        let preparation = self.preparations.remove(character)?;
        let step = fetched.and_then(|packs| self.prepare(character, preparation, packs));
        Some(step.unwrap_or_else(Step::Refused))
    }

    fn prepare(
        &mut self,
        character: &str,
        mut preparation: Preparation,
        packs: ObtainedPacks,
    ) -> Result<Step, String> {
        let client = &preparation.needs.client;
        let streams = self.streams(client);
        let mut to_mount = Vec::new();
        let mut displayed = Vec::new();
        // The client has one file under each name, whichever pack it comes from.
        let mut files = MountedFiles::default();
        for pack in packs.required {
            let manifest = &pack.1.manifest;
            if self.descriptor_held_locally(client, &pack.0, Some(manifest)) {
                continue;
            }
            let added = files.add(manifest);
            added.map_err(|conflict| conflict.to_string())?;
            displayed.push(pack.1.clone());
            if self.has_as_mod(client, manifest) {
                continue;
            }
            if !streams {
                let pack = &pack.0.pack_id;
                return Err(format!(
                    "the client does not have the right version of `{pack}` installed"
                ));
            }
            to_mount.push(pack);
        }
        let displayed = displayed.iter().map(|signed| &signed.manifest);
        let presenter = preparation.presenter.with_mounted(displayed);
        let presenter = presenter.map_err(|conflict| conflict.to_string())?;

        let optional = packs.optional.into_iter();
        let (as_mods, others): (Vec<_>, Vec<_>) =
            optional.partition(|(_, signed)| self.has_as_mod(client, &signed.manifest));
        let presenter = with_optional(presenter, &mut files, &as_mods).0;
        let optional = if streams {
            // What does not fit with the rest is not worth mounting.
            with_optional(presenter.clone(), &mut files, &others).1
        } else {
            Vec::new()
        };
        preparation.presenter = presenter;
        Ok(self.mount(character, preparation, to_mount, optional))
    }

    /// Starts over with only the required asset packs of a client that was told to mount optional
    /// ones too.
    fn go_on_without_optional(&mut self, character: &str) -> Option<Step> {
        let mut preparation = self.preparations.remove(character)?;
        let Stage::Mounting(mounting) = &mut preparation.stage else {
            self.preparations.insert(character.to_owned(), preparation);
            return None;
        };
        let required = std::mem::take(&mut mounting.required);
        preparation.id = self.next_id();
        Some(self.mount(character, preparation, required, Vec::new()))
    }

    /// Has the client mount asset packs, unless there are none to mount.
    fn mount(
        &mut self,
        character: &str,
        mut preparation: Preparation,
        required: Vec<VerifiedPack>,
        optional: Vec<VerifiedPack>,
    ) -> Step {
        if required.is_empty() && optional.is_empty() {
            return self.ready(&preparation.needs, preparation.presenter, &[], Vec::new());
        }
        let prepared = |(descriptor, signed): &VerifiedPack, optional: bool| {
            let trust_store = &self.config.trust_store;
            let keys = trust_store.keys_for_origin(&signed.manifest.origin_galaxy_id);
            PreparedAssetManifest {
                pack_id: descriptor.pack_id.clone(),
                origin_galaxy_id: signed.manifest.origin_galaxy_id.clone(),
                namespace_prefix: signed.manifest.namespace_prefix.clone(),
                manifest_url: descriptor.manifest_url.clone(),
                signature: descriptor.signature.clone(),
                pinned_public_keys_b64: keys.iter().map(encode_verifying_key).collect(),
                optional,
            }
        };
        let manifests: Vec<PreparedAssetManifest> = required
            .iter()
            .map(|pack| prepared(pack, false))
            .chain(optional.iter().map(|pack| prepared(pack, true)))
            .collect();

        let now = Instant::now();
        let mut allowed = preparation.deadline.saturating_duration_since(now);
        let mut give_up_optional = None;
        // A client that also has to get required packs does that first, in all the time there is. It
        // tells by itself when it goes on without the others.
        if required.is_empty() {
            // Leaves time to enter without them.
            allowed = allowed * 2 / 3;
            give_up_optional = Some(now + allowed + allowed / 10);
        }
        // After a second attempt this still has what is left of the first.
        let asked = self.asked.entry(character.to_owned()).or_default();
        for manifest in &manifests {
            if !asked.contains(&manifest.pack_id) {
                asked.push(manifest.pack_id.clone());
            }
        }
        let request = MountRequest {
            id: preparation.id,
            space_id: preparation.needs.space_id.clone(),
            manifests,
            deadline_ms: allowed.as_millis().clamp(1, u64::MAX as u128) as u64,
        };
        preparation.stage = Stage::Mounting(Mounting {
            required,
            optional,
            give_up_optional,
        });
        self.preparations.insert(character.to_owned(), preparation);
        Step::Mount(request)
    }

    /// Lets a visitor arrive whose client has mounted the required packs `mounted`, unless it lacks
    /// another one after all.
    fn ready(
        &self,
        needs: &Needs,
        presenter: Presenter,
        mounted: &[VerifiedPack],
        acquired: Vec<AssetPackClaim>,
    ) -> Step {
        match self.still_has_required(needs, mounted) {
            Ok(()) => Step::Ready(ClientPacks {
                presenter,
                acquired,
            }),
            Err(reason) => Step::Refused(reason),
        }
    }

    /// Checks the required packs that a client did not have to mount against the manifests that are
    /// known by now. While it got the others ready, another visitor's fetch can have shown that a
    /// pinned hash is not of the version that the space announces, or that the client has other
    /// files.
    fn still_has_required(&self, needs: &Needs, mounted: &[VerifiedPack]) -> Result<(), String> {
        let client = &needs.client;
        for descriptor in &needs.required {
            if mounted.iter().any(|(pack, _)| pack == descriptor) {
                continue;
            }
            let known = self.known_manifest(descriptor);
            let manifest = known.as_deref().map(|signed| &signed.manifest);
            if !self.descriptor_held_locally(client, descriptor, manifest)
                && !self.own_files_will_do(client, descriptor, manifest)
                && !manifest.is_some_and(|manifest| self.has_as_mod(client, manifest))
            {
                let pack = &descriptor.pack_id;
                return Err(format!(
                    "the client's files of `{pack}` are not those that the space asks for"
                ));
            }
        }
        Ok(())
    }

    /// Whether a client can be told to stream asset packs.
    fn streams(&self, client: &ClientSupport) -> bool {
        let mut capabilities = client.capabilities.iter();
        self.config.enabled && capabilities.any(|id| id == SYS_ASSETS_STREAM_V1)
    }

    /// The asset packs of the Shared Space that the visitor's client has to stream, or has
    /// installed as a mod, so that their manifests are needed. So are those of the galaxy's own
    /// packs whose files, by what the client says, may be of another version. The others are part
    /// of the galaxy's own files.
    ///
    /// Fails if the client or this adapter's catalog has another version of one of those than the
    /// space announces, or if nothing here can tell: what the client is told to show would not be
    /// there.
    fn packs_to_obtain(&self, needs: &Needs) -> Result<Vec<WantedPack>, String> {
        let client = &needs.client;
        let streams = self.streams(client);
        let mut wanted = Vec::new();
        for descriptor in &needs.required {
            let pack = AssetPackId::from(descriptor.pack_id.as_str());
            let known = self.known_manifest(descriptor);
            let manifest = known.as_deref().map(|signed| &signed.manifest);
            if self.descriptor_held_locally(client, descriptor, manifest) {
                continue;
            }
            let own = self.is_own(&pack);
            let files_unclaimed = self.claimed_files(client, &pack).is_empty();
            // Only the announced manifest can tell which version a mod has, or the galaxy's own
            // files. The latter do not agree with it if it is known already.
            let telling = if own {
                manifest.is_none() && !files_unclaimed
            } else {
                let mut claims = client.asset_packs.iter();
                claims.any(|claim| claim.pack_id == descriptor.pack_id)
            };
            if streams || (telling && self.fetcher.is_some()) {
                wanted.push((descriptor.clone(), known));
                continue;
            }
            if self.own_files_will_do(client, descriptor, manifest) {
                continue;
            }
            let pinned = &descriptor.catalog_hash;
            if pinned.is_empty() || self.has_installed(&pack, pinned, manifest) {
                return Err(format!(
                    "the client's files of `{pack}` are not known to be those that the space asks \
                     for"
                ));
            }
            return Err(format!(
                "adapter installed catalog for `{pack}` does not match required catalog_hash \
                 `{pinned}`"
            ));
        }
        Ok(wanted)
    }

    /// The packs of other galaxies' characters that this visitor's client can stream, or may have
    /// installed as a mod. None of them is worth asking for that could not be trusted, or that
    /// could not be had a moment ago.
    fn optional_packs_to_obtain(&self, needs: &Needs) -> Vec<WantedPack> {
        let client = &needs.client;
        let streams = self.streams(client);
        let optional = needs.optional.iter().filter(|descriptor| {
            let pack = AssetPackId::from(descriptor.pack_id.as_str());
            let mut claims = client.asset_packs.iter();
            let claimed = claims.any(|claim| claim.pack_id == descriptor.pack_id);
            let trust_store = &self.config.trust_store;
            let keys = trust_store.keys_for_origin(&descriptor.origin_galaxy_id);
            !needs.admitted.contains(&pack)
                && !self.has_own_pack(client, &pack)
                && (streams || claimed)
                && !keys.is_empty()
        });
        let manifests = self.manifests.lock();
        let wanted = optional.filter_map(|descriptor| {
            let source = source_of(descriptor);
            // To stream the pack, the client has to reach the address as well.
            let known = manifests.verified.announced_by(descriptor);
            let known = known.filter(|signed| {
                manifests.is_reachable(&source) || self.has_as_mod(client, &signed.manifest)
            });
            let worth_asking = known.is_some() || !manifests.is_unavailable(&source);
            worth_asking.then(|| (descriptor.clone(), known.cloned()))
        });
        wanted.collect()
    }

    /// Whether `pack` is part of the galaxy's own files and the visitor's client has them.
    fn has_own_pack(&self, client: &ClientSupport, pack: &AssetPackId) -> bool {
        let installed = self.installed.catalog().pack_hash(pack).unwrap_or_default();
        let mut claims = client.asset_packs.iter();
        self.asset_packs.contains(pack)
            && claims.any(|claim| claim.pack_id == pack.as_str() && claim.catalog_hash == installed)
    }

    /// Whether the galaxy's own files include `pack` in the version with the fingerprint
    /// `expected_hash`.
    ///
    /// The installed catalog has no hash of files. That one counts only if it is of `announced`, the
    /// manifest with the signature that the space announces.
    fn has_installed(
        &self,
        pack: &AssetPackId,
        expected_hash: &str,
        announced: Option<&AssetManifest>,
    ) -> bool {
        let installed = self.installed.catalog().pack_hash(pack);
        self.is_own(pack)
            && (installed.as_deref() == Some(expected_hash)
                || announced.is_some_and(|manifest| {
                    manifest.catalog_hash() == installed && manifest.matches_hash(expected_hash)
                }))
    }

    /// Whether a claim to have this pack means the galaxy's own files, which have other paths than
    /// those of a mod. A galaxy can also sign packs that its players get as a mod only.
    fn is_own(&self, pack: &AssetPackId) -> bool {
        self.asset_packs.contains(pack)
    }

    /// Whether the visitor's client has the files of `manifest` as a mod, where a client that
    /// streams the pack has them.
    ///
    /// Only the hash of the files tells. That of the catalog is the same for an older version with
    /// other textures, and for a pack of another publisher with this name and these templates.
    fn has_as_mod(&self, client: &ClientSupport, manifest: &AssetManifest) -> bool {
        let pack = &manifest.asset_pack_id;
        let mut claims = client.asset_packs.iter();
        let files = manifest.files_hash();
        !self.is_own(pack)
            && claims.any(|claim| claim.pack_id == pack.as_str() && claim.catalog_hash == files)
    }

    /// The manifest that `descriptor` announces, if it was verified before, for whichever Shared
    /// Space and from whichever address.
    fn known_manifest(
        &self,
        descriptor: &StreamManifestDescriptor,
    ) -> Option<Arc<SignedAssetManifest>> {
        let manifests = self.manifests.lock();
        manifests.verified.announced_by(descriptor).cloned()
    }

    /// Whether the visitor's client AND this adapter's installed catalog both have the pack of
    /// `descriptor` in the version that it announces, so that the visitor can arrive without
    /// any fetch. `manifest` is the announced one, if it is known.
    ///
    /// A pinned hash of the catalog is enough while neither the client's files nor the announced
    /// manifest are known. Older files with the same templates have the same.
    fn descriptor_held_locally(
        &self,
        client: &ClientSupport,
        descriptor: &StreamManifestDescriptor,
        manifest: Option<&AssetManifest>,
    ) -> bool {
        let pack = AssetPackId::from(descriptor.pack_id.as_str());
        let pinned = &descriptor.catalog_hash;
        let expected: Vec<String> = match manifest {
            // The space pins another version than it announces.
            Some(manifest) if !pinned.is_empty() && !manifest.matches_hash(pinned) => return false,
            Some(manifest) if pinned.is_empty() => {
                let hashes = [manifest.catalog_hash(), Some(manifest.files_hash())];
                hashes.into_iter().flatten().collect()
            }
            None if pinned.is_empty() => return false,
            _ => vec![pinned.clone()],
        };
        let claims = &client.asset_packs;
        let held = expected.iter().any(|hash| {
            let mut claims = claims.iter();
            self.has_installed(&pack, hash, manifest)
                && claims
                    .any(|claim| claim.pack_id == descriptor.pack_id && claim.catalog_hash == *hash)
        });
        held && self.files_agree(client, &pack, manifest)
    }

    /// Whether the galaxy's own files will do for a pack that the space pins to no hash: nothing
    /// speaks against them, unless they have other templates than `manifest`, the announced one.
    fn own_files_will_do(
        &self,
        client: &ClientSupport,
        descriptor: &StreamManifestDescriptor,
        manifest: Option<&AssetManifest>,
    ) -> bool {
        let pack = AssetPackId::from(descriptor.pack_id.as_str());
        let installed = self.installed.catalog().pack_hash(&pack);
        descriptor.catalog_hash.is_empty()
            && self.is_own(&pack)
            && self.files_agree(client, &pack, manifest)
            && manifest.is_none_or(|manifest| manifest.catalog_hash() == installed)
    }

    /// Whether the files that the visitor's client has of `pack`, one of the galaxy's own, are those
    /// of `announced` as far as anyone knows. A client that says nothing about them has those that
    /// the galaxy installed.
    fn files_agree(
        &self,
        client: &ClientSupport,
        pack: &AssetPackId,
        announced: Option<&AssetManifest>,
    ) -> bool {
        let claimed = self.claimed_files(client, pack);
        let Some(files) = announced.map(AssetManifest::files_hash) else {
            return claimed.is_empty();
        };
        if claimed.is_empty() {
            let installed = self.installed.installed_files(pack);
            return installed.is_none_or(|installed| installed == files);
        }
        claimed.contains(&files.as_str())
    }

    /// What the visitor's client says about its files of `pack`: every hash but that of the
    /// installed catalog, which is the same for older files with these templates.
    fn claimed_files<'a>(&self, client: &'a ClientSupport, pack: &AssetPackId) -> Vec<&'a str> {
        let installed = self.installed.catalog().pack_hash(pack).unwrap_or_default();
        let claims = client.asset_packs.iter();
        claims
            .filter(|claim| claim.pack_id == pack.as_str())
            .map(|claim| claim.catalog_hash.as_str())
            .filter(|hash| !hash.is_empty() && *hash != installed)
            .collect()
    }
}

/// The presenter for a client that also has `packs`, and those of them that go with what it had and
/// with each other. `files` are those the client has, and then also has.
fn with_optional(
    mut presenter: Presenter,
    files: &mut MountedFiles,
    packs: &[VerifiedPack],
) -> (Presenter, Vec<VerifiedPack>) {
    let mut fitting = Vec::new();
    for pack in packs {
        let manifest = &pack.1.manifest;
        let with_pack = match presenter.with_mounted([manifest]) {
            Ok(with_pack) => with_pack,
            Err(conflict) => {
                tracing::warn!(%conflict, "leaving out an optional asset pack");
                continue;
            }
        };
        if let Err(conflict) = files.add(manifest) {
            tracing::warn!(%conflict, "leaving out an optional asset pack");
            continue;
        }
        presenter = with_pack;
        fitting.push(pack.clone());
    }
    (presenter, fitting)
}
