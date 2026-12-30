//! TOML configuration loading for `shared-core`, and the running node it describes.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use ed25519_dalek::VerifyingKey;
use serde::{Deserialize, Serialize};
use sg_assets::manifest::AssetManifest;
use sg_assets::{ManifestTrustStore, ManifestVerifier, SignedAssetManifest};
use sg_collision::{classic_cantina_collision, CollisionWorld};
use sg_gateway::{
    GatewayConfig, GatewayServer, HostControl, OccupancyReader, RunnerEndpoint, SpaceGatewayHandler,
};
use sg_modules::{
    resolve as resolve_requirements, AssetPackId, AssetPackRequirement, ModuleLibrary, Needs,
    RequirementId, ResolvedSpace, SignedManifestRef, SpaceDefinition, SpaceRequirements,
    SpaceScript, ASSETS_CLASSIC_BASE_V1, SYS_FLIGHT_V1,
};
use sg_platform_api::hosting::ChosenModule;
use sg_runner::CatalogSnapshot;
use sg_script::{Limits, Package, Program};
use sg_space::scene::catalogue::classic_files;
use sg_space::scene::{BuiltScene, Scene};
use sg_space::{
    AdapterTokenVerifier, CharacterRef, ClientProfile, PackContents, SpaceConfig, SpaceManager,
    SpaceOccupancy, SpacePolicy, SupplementalBuff, TrustStore, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};

use crate::hosting::{Follower, Following, HostingConfig, Stock};
use crate::keys::{encode_verifying_key, parse_verifying_key};
use crate::platform::{check_report_size, Cadence, PlatformConfig, Publisher, Reporter};
use crate::scenes;

pub const DEFAULT_BIND_ADDR: &str = "127.0.0.1:7700";
pub const BUILTIN_CLASSIC_CANTINA: &str = "classic-cantina";

fn default_bind() -> String {
    DEFAULT_BIND_ADDR.to_owned()
}

fn default_max_visitors() -> usize {
    64
}

fn default_spatial_chat_range() -> f32 {
    DEFAULT_SPATIAL_CHAT_RANGE
}

/// Top-level TOML configuration file for `shared-core serve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ServerConfig {
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default)]
    pub heartbeat_interval_ms: Option<u64>,
    #[serde(default)]
    pub idle_timeout_ms: Option<u64>,
    #[serde(default)]
    pub handshake_timeout_ms: Option<u64>,
    #[serde(default)]
    pub max_frame_bytes: Option<u32>,
    #[serde(default)]
    pub outbound_queue_frames: Option<usize>,
    /// Allows a `bind` address beyond loopback. Set this only when an external TLS terminator is the
    /// one thing that can reach it: the gateway itself speaks plaintext WebSocket.
    #[serde(default)]
    pub allow_non_loopback_plaintext: bool,
    /// Allows `http://127.0.0.1`, `http://[::1]`, and `http://localhost` stream manifest URLs for
    /// local development and CI tests. Remote URLs remain strictly `https://`.
    #[serde(default)]
    pub allow_loopback_http_manifests: bool,
    /// Base64-encoded 32-byte Ed25519 public keys trusted globally to issue visit and adapter tokens.
    /// Intended for local development and single-operator nodes only; refused when `[visit_issuers]`
    /// or `[platform]` is configured so Origin Galaxies cannot authenticate as one another.
    #[serde(default)]
    pub issuer_public_keys: Vec<String>,
    /// Origin-scoped issuer public keys (`origin_galaxy_id -> [base64 Ed25519 keys]`).
    /// Required for adapter keys whenever `[visit_issuers]` or `[platform]` is configured.
    #[serde(default)]
    pub scoped_issuer_public_keys: BTreeMap<String, Vec<String>>,
    /// Origin-scoped Ed25519 public keys (`origin_galaxy_id -> [base64/base64url Ed25519 keys]`)
    /// pinned to verify signed asset pack manifests. Every streamable asset pack of a space
    /// needs a key pinned for the galaxy or creator that signs it.
    #[serde(default)]
    pub manifest_signing_keys: BTreeMap<String, Vec<String>>,
    /// Optional Shared Core node audience binding required on verified tokens.
    #[serde(default)]
    pub node_audience: Option<String>,
    /// If present, the only keys trusted to issue visit tokens (`origin_galaxy_id -> [base64 Ed25519
    /// keys]`). `[scoped_issuer_public_keys]` then verifies each galaxy's adapter tokens for that
    /// galaxy alone, so whoever may let a galaxy's players in cannot also connect as that galaxy,
    /// and one galaxy cannot authenticate as another.
    #[serde(default)]
    pub visit_issuers: Option<BTreeMap<String, Vec<String>>>,
    /// The Platform to report to. It needs `node_audience`, which the Platform's visit tokens carry.
    #[serde(default)]
    pub platform: Option<PlatformConfig>,
    /// The asset packs that the spaces use. `sg.shared.assets.classic_base.v1` needs no entry
    /// unless it is pinned or streamed.
    #[serde(default)]
    pub asset_packs: Vec<AssetPackConfig>,
    /// The Script Modules that the spaces use.
    #[serde(default)]
    pub modules: Vec<ModuleConfig>,
    /// What creators can make Shared Spaces of on the Platform's website, for this node to host.
    #[serde(default)]
    pub hosting: Option<HostingConfig>,
    /// Pinned Origin Galaxy Catalogs and optional live Origin Runner TCP endpoints.
    #[serde(default)]
    pub runners: Vec<RunnerEntryConfig>,
    /// Hosted Shared Spaces.
    #[serde(default)]
    pub spaces: Vec<SpaceEntryConfig>,
}

/// One pinned Origin Galaxy Catalog and optional live Origin Runner TCP endpoint.
///
/// Transport note: `sg-runner` v1 over TCP assumes a trusted local/loopback channel or an
/// externally authenticated/encrypted tunnel (such as mTLS or WireGuard). The v1 Handshake pins
/// Catalog agreement only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerEntryConfig {
    /// Origin Galaxy identifier (must match `origin_id` inside `catalog_path`).
    pub origin_id: String,
    /// Path to the pinned Origin Catalog dump produced by the Runner (relative to the config file's directory).
    pub catalog_path: PathBuf,
    /// Optional TCP `host:port` of a live Origin Runner speaking `sg-runner` v1.
    /// Omit to pin only the galaxy's client presentation profile without a live Runner process.
    #[serde(default)]
    pub address: Option<String>,
    /// Additional asset-pack paths known to be present on every client of this Origin Galaxy.
    #[serde(default)]
    pub pack_files: Vec<String>,
}

/// One hosted Shared Space entry in the TOML configuration.
///
/// It says what the space is made of. What it requires of visitors is worked out from that, and
/// stays as it is for as long as the node runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceEntryConfig {
    pub space_id: String,
    #[serde(default)]
    pub scene_id: Option<String>,
    /// A `scene.toml` that describes the scene (relative to the config file's directory).
    #[serde(default)]
    pub scene_path: Option<PathBuf>,
    /// Path to a compiled `.sgcol` file, for a scene that is the interior of one building which every
    /// client has (resolved relative to the config file's directory).
    #[serde(default)]
    pub collision_path: Option<PathBuf>,
    /// Name of a built-in collision fixture (e.g. `"classic-cantina"`).
    #[serde(default)]
    pub builtin_fixture: Option<String>,
    #[serde(default = "default_max_visitors")]
    pub max_visitors: usize,
    #[serde(default = "default_spatial_chat_range")]
    pub spatial_chat_range: f32,
    /// Optional preparation deadline in milliseconds for deferred (`defer_ready = true`) visits.
    #[serde(default)]
    pub prepare_timeout_ms: Option<u64>,
    /// The Script Modules that the space loads and the Capabilities that it turns on. Every space
    /// has `sg.shared.capability.spatial.v1`.
    #[serde(default)]
    pub uses: Vec<RequirementId>,
    /// Those that the space uses for the visitors who have them, such as the modules of several
    /// galaxies. Nobody is turned away for lack of one.
    #[serde(default)]
    pub uses_optional: Vec<RequirementId>,
    /// What visitors need who watch only, besides what the scene uses and
    /// `sg.shared.capability.spatial.v1`. Whoever lacks something else enters as a spectator.
    /// Without it, the space has no spectators.
    #[serde(default)]
    pub spectators: Option<Vec<RequirementId>>,
    /// What the scene uses. A `scene_path` and a built-in fixture add their own.
    #[serde(default)]
    pub scene: SceneConfig,
    /// The space's own scripts.
    #[serde(default)]
    pub scripts: Vec<ScriptConfig>,
    /// The scripts and Script Modules that decide a question, such as `visitor.say`, in the order in
    /// which they are asked. Every question that more than one of them wants to decide needs an
    /// entry. Those that an entry leaves out have no say.
    #[serde(default)]
    pub decisions: BTreeMap<String, Vec<String>>,
    /// Origin Runners connected to this space (`origin_id` values from `[[runners]]`).
    /// When omitted, connects every `[[runners]]` entry that specifies an `address`.
    #[serde(default)]
    pub runners: Option<Vec<String>>,
    #[serde(default)]
    pub moderators: Vec<ModeratorConfig>,
}

impl SpaceEntryConfig {
    pub(crate) fn policy(&self) -> SpacePolicy {
        let mut policy = SpacePolicy::default();
        if let Some(ms) = self.prepare_timeout_ms {
            policy.prepare_timeout = Duration::from_millis(ms);
        }
        policy
    }
}

/// An asset pack that scenes, scripts and Script Modules can use.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetPackConfig {
    pub id: AssetPackId,
    /// Where visitors who do not have the pack installed stream it from.
    #[serde(default)]
    pub stream_manifest_url: Option<String>,
    /// Signature of the manifest at `stream_manifest_url`. Set both or neither.
    #[serde(default)]
    pub stream_manifest_signature: Option<String>,
    /// The publisher that signs the manifest: an Origin Galaxy or a creator. Without it, a pack
    /// named `<publisher>.shared.assets.<name>.v<N>`, or the same with `community.` before it,
    /// counts as that publisher's.
    #[serde(default, alias = "stream_manifest_publisher")]
    pub stream_manifest_origin: Option<String>,
    /// A local copy of the signed manifest (relative to the config file's directory), to be
    /// verified against `manifest_signing_keys` on startup.
    #[serde(default)]
    pub stream_manifest_path: Option<PathBuf>,
    /// The fingerprint that an installed pack must have, as `shared-core assets build` prints it:
    /// `catalog_hash`, of its list of templates, or `files_hash`, of all its files.
    #[serde(default)]
    pub catalog_hash: Option<String>,
    /// Which version of the pack `files` and `buffs` are about: the `files_hash` that `shared-core assets
    /// build` prints. The manifest at `stream_manifest_path` says so as well. Without either they are
    /// refused, as a `catalog_hash` can be the same for a version with other files. Only
    /// `sg.shared.assets.classic_base.v1` has no versions.
    #[serde(default)]
    pub files_hash: Option<String>,
    /// Paths of effects, sounds and other files that are known to be in the pack. Clients that have the
    /// pack in this version are shown these. Those in the manifest at `stream_manifest_path` are known
    /// without it.
    #[serde(default)]
    pub files: Vec<String>,
    /// Buffs that the pack adds to clients with `sg.client.capability.supplemental_buffs.v1`.
    #[serde(default)]
    pub buffs: Vec<PackBuffConfig>,
}

/// A buff as an asset pack defines it for clients.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackBuffConfig {
    pub name: String,
    pub crc: u32,
    #[serde(default)]
    pub icon: String,
}

/// A Script Module and what it uses itself. What its own modules use follows from their entries.
///
/// One that has scripts runs on this node, so no galaxy has to support it, unless its `module.toml`
/// says that it is `origin_bound`. One without a `path` always takes the support of a galaxy.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleConfig {
    pub id: RequirementId,
    /// Directory with the module's `module.toml` and scripts (relative to the config file's
    /// directory). What these use needs no entry in `requires` and `asset_packs`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub requires: Vec<RequirementId>,
    #[serde(default)]
    pub asset_packs: Vec<AssetPackId>,
}

/// What the scene of a Shared Space uses.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneConfig {
    #[serde(default)]
    pub requires: Vec<RequirementId>,
    #[serde(default)]
    pub asset_packs: Vec<AssetPackId>,
}

/// A script that comes with a Shared Space, and what it uses. No galaxy has to support the script
/// itself.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptConfig {
    pub name: String,
    /// Directory with `module.toml` and scripts, as for a Script Module. Its `id` is `name`.
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub requires: Vec<RequirementId>,
    #[serde(default)]
    pub asset_packs: Vec<AssetPackId>,
}

/// Refuses names that no asset pack can have.
fn needs(requires: &[RequirementId], asset_packs: &[AssetPackId]) -> Result<Needs> {
    let packs = asset_packs.iter().map(|id| AssetPackId::parse(id.as_str()));
    let packs = packs.collect::<Result<Vec<_>, _>>()?;
    Ok(Needs::new(requires.iter().cloned(), packs))
}

/// Reads the package that belongs to an entry, and adds what it uses to `needs`.
fn load_package(
    id: &str,
    path: Option<&Path>,
    base_dir: Option<&Path>,
    needs: &mut Needs,
) -> Result<Option<Arc<Package>>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let path = resolve(path, base_dir);
    let package = Package::load(&path)
        .with_context(|| format!("failed to load `{id}` from `{}`", path.display()))?;
    if package.id() != id {
        let (found, path) = (package.id(), path.display());
        bail!("`{id}` is configured with the path `{path}`, where `{found}` is");
    }
    needs.requires.extend(package.needs().requires.clone());
    needs.optional.extend(package.needs().optional.clone());
    let packs = &package.needs().asset_packs;
    needs.asset_packs.extend(packs.clone());
    Ok(Some(Arc::new(package)))
}

/// The Script Modules and asset packs of the configuration.
#[derive(Default)]
pub(crate) struct Library {
    /// What everything needs.
    pub definitions: ModuleLibrary,
    /// The same for each module, by its ID.
    pub needs: BTreeMap<RequirementId, Needs>,
    /// The modules that have scripts.
    pub(crate) packages: BTreeMap<RequirementId, Arc<Package>>,
    /// What is known to be in the asset packs.
    contents: BTreeMap<AssetPackId, PackContents>,
}

impl Library {
    /// Whether somebody has seen a template in an asset pack.
    pub(crate) fn has_template(&self, pack: &str, template: &str) -> bool {
        let listed = self.contents.iter().any(|(id, contents)| {
            id.as_str() == pack
                && (contents.files.contains(template) || contents.templates.contains(template))
        });
        listed || (pack == ASSETS_CLASSIC_BASE_V1 && classic_files().contains(template))
    }

    /// What is known to be in each asset pack.
    pub(crate) fn contents(&self) -> &BTreeMap<AssetPackId, PackContents> {
        &self.contents
    }

    /// The files that are known to be in any of the asset packs.
    pub(crate) fn pack_files(&self) -> BTreeSet<&str> {
        let contents = self.contents.values();
        contents
            .flat_map(|c| &c.files)
            .map(String::as_str)
            .collect()
    }
}

impl AssetPackConfig {
    /// Whether spaces ask for one version of it, so that what is in there need not be in others.
    fn has_versions(&self) -> bool {
        let pinned = self.catalog_hash.as_ref().filter(|hash| !hash.is_empty());
        pinned.is_some() || self.stream_manifest_url.is_some()
    }

    /// What is known to be in the pack, if anything. `signed` is its verified manifest.
    fn contents(&self, signed: Option<&SignedAssetManifest>) -> Result<Option<PackContents>> {
        if signed.is_none() && self.files.is_empty() && self.buffs.is_empty() {
            return Ok(None);
        }
        let id = &self.id;
        let manifest = signed.map(|signed| &signed.manifest);
        let listed = self.files_hash.as_ref().filter(|hash| !hash.is_empty());
        match (listed, manifest.map(AssetManifest::files_hash)) {
            (Some(listed), Some(actual)) if *listed != actual => bail!(
                "asset pack `{id}` has the `files_hash` `{listed}`, but its stream manifest has \
                 `{actual}`"
            ),
            (None, None) if id.as_str() != ASSETS_CLASSIC_BASE_V1 || self.has_versions() => bail!(
                "asset pack `{id}` lists `files` or `buffs` without saying which version has them: \
                 set its `files_hash` or `stream_manifest_path`"
            ),
            _ => {}
        }
        let mut contents = PackContents {
            hashes: listed.into_iter().cloned().collect(),
            files: self.files.iter().cloned().collect(),
            ..PackContents::default()
        };
        for PackBuffConfig { name, crc, icon } in &self.buffs {
            let buff = SupplementalBuff {
                name: name.clone(),
                icon: icon.clone(),
            };
            if *crc == 0 || contents.buffs.insert(*crc, buff).is_some() {
                bail!(
                    "buff `{name}` of asset pack `{}` needs a `crc` of its own, other than 0",
                    self.id
                );
            }
        }
        if let Some(SignedAssetManifest {
            manifest,
            signature,
        }) = signed
        {
            contents.hashes.insert(manifest.files_hash());
            contents.hashes.insert(signature.clone());
            contents.template_hashes.extend(manifest.catalog_hash());
            let files = manifest.files.iter().map(|file| file.path.clone());
            contents.files.extend(files);
            for template in &manifest.templates {
                let canonical = template.canonical_path.clone();
                contents.templates.insert(canonical.clone());
                contents.files.insert(canonical);
                contents.files.insert(template.mounted_path.clone());
            }
        }
        Ok(Some(contents))
    }

    fn to_requirement(&self, allow_loopback_http: bool) -> Result<AssetPackRequirement> {
        let id = AssetPackId::parse(self.id.as_str())?;
        let requirement = match (&self.stream_manifest_url, &self.stream_manifest_signature) {
            (None, None) => AssetPackRequirement::local(id.clone()),
            (Some(url), Some(signature)) => {
                let manifest = if allow_loopback_http {
                    SignedManifestRef::new_loopback_http(url, signature)
                } else {
                    SignedManifestRef::new(url, signature)
                }
                .with_context(|| format!("invalid stream manifest for `{id}`"))?;
                AssetPackRequirement::streamable(id.clone(), manifest)
            }
            _ => bail!(
                "asset pack `{id}` must set both `stream_manifest_url` and \
                 `stream_manifest_signature`, or neither"
            ),
        };
        Ok(requirement.with_catalog_hash(self.catalog_hash.as_deref().unwrap_or_default()))
    }

    /// Checks that adapters will be able to trust this pack's stream manifest, if it has one: its
    /// publisher has a key in `trust`, and the local copy, if there is one, is what the space
    /// announces and has a valid signature. Also binds the resolved signer (and verified
    /// `catalog_hash`, when a local copy is verified) onto `requirement` so `EnterSpaceResponse`
    /// enforces both end to end. Returns the local copy.
    fn check_stream_manifest(
        &self,
        requirement: &mut AssetPackRequirement,
        trust: &ManifestTrustStore,
        allow_loopback_http: bool,
        base_dir: Option<&Path>,
    ) -> Result<Option<SignedAssetManifest>> {
        let declared_origin = self.stream_manifest_origin.as_deref();
        let path = self.stream_manifest_path.as_deref();
        let pack = requirement.id.clone();
        let id = pack.as_str();
        let Some(announced) = requirement.stream_manifest.clone() else {
            if declared_origin.is_some() || path.is_some() {
                bail!(
                    "asset pack `{id}` sets `stream_manifest_origin` or \
                     `stream_manifest_path` without `stream_manifest_url`"
                );
            }
            return Ok(None);
        };

        let expected_origin = declared_origin.or_else(|| pack.publisher());

        let signed = path
            .map(|path| -> Result<SignedAssetManifest> {
                let path = resolve(path, base_dir);
                let shown = path.display();
                let raw = fs::read(&path)
                    .with_context(|| format!("failed to read stream manifest `{shown}`"))?;
                let signed = SignedAssetManifest::from_json_bytes(&raw)
                    .with_context(|| format!("failed to parse stream manifest `{shown}`"))?;
                ManifestVerifier::new(trust.clone())
                    .with_allow_loopback_http(allow_loopback_http)
                    .verify_for_origin(
                        &signed,
                        id,
                        announced.signature(),
                        expected_origin,
                        unix_now(),
                    )
                    .with_context(|| format!("stream manifest `{shown}` of `{id}` is not valid"))?;
                Ok(signed)
            })
            .transpose()?;
        let manifest = signed.as_ref().map(|signed| &signed.manifest);
        if let Some(manifest) = manifest {
            let actual = manifest.default_hash();
            match &requirement.catalog_hash {
                Some(expected) if !manifest.matches_hash(expected) => bail!(
                    "asset pack `{id}` requires `catalog_hash` `{expected}`, but its stream \
                     manifest has `{actual}`"
                ),
                Some(_) => {}
                None => requirement.catalog_hash = Some(actual),
            }
        }

        let Some(origin) =
            expected_origin.or_else(|| manifest.map(|manifest| manifest.origin_galaxy_id.as_str()))
        else {
            bail!(
                "asset pack `{id}` does not name the publisher that signs its stream \
                 manifest: set `stream_manifest_origin`"
            );
        };
        if trust.keys_for_origin(origin).is_empty() {
            bail!(
                "the stream manifest of `{id}` is signed by `{origin}`, which has no key in \
                 `manifest_signing_keys` (set `stream_manifest_origin` if another publisher \
                 signs it)"
            );
        }
        requirement.stream_manifest = Some(announced.with_origin_galaxy_id(origin));
        Ok(signed)
    }
}

/// A path from the configuration, which may be relative to the directory of its file.
pub(crate) fn resolve(path: &Path, base_dir: Option<&Path>) -> PathBuf {
    // Joining an absolute path replaces the base.
    base_dir.map_or_else(|| path.to_owned(), |dir| dir.join(path))
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs())
}

/// Moderator identity entry, scoped to one Shared Space and keyed by `(origin_galaxy_id, canonical_character_id)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeratorConfig {
    pub origin_galaxy_id: String,
    pub canonical_character_id: String,
}

impl ServerConfig {
    /// Reads and parses a TOML configuration file from disk.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file `{}`", path.display()))?;
        Self::from_toml_str(&raw)
            .with_context(|| format!("failed to parse TOML config `{}`", path.display()))
    }

    /// Parses a TOML configuration from a string.
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        toml::from_str(raw).context("invalid TOML syntax or schema")
    }

    /// Builds a ready-to-use local `--dev-demo` configuration hosting `classic-cantina`.
    pub fn dev_demo(bind: String, verifying_key: &VerifyingKey) -> Self {
        Self {
            bind,
            heartbeat_interval_ms: None,
            idle_timeout_ms: None,
            handshake_timeout_ms: None,
            max_frame_bytes: None,
            outbound_queue_frames: None,
            allow_non_loopback_plaintext: false,
            allow_loopback_http_manifests: false,
            issuer_public_keys: vec![encode_verifying_key(verifying_key)],
            scoped_issuer_public_keys: BTreeMap::new(),
            manifest_signing_keys: BTreeMap::new(),
            node_audience: None,
            visit_issuers: None,
            platform: None,
            asset_packs: Vec::new(),
            modules: Vec::new(),
            hosting: None,
            runners: Vec::new(),
            spaces: vec![SpaceEntryConfig {
                space_id: BUILTIN_CLASSIC_CANTINA.to_owned(),
                scene_id: Some("classic/tatooine_cantina_s01".to_owned()),
                scene_path: None,
                collision_path: None,
                builtin_fixture: Some(BUILTIN_CLASSIC_CANTINA.to_owned()),
                max_visitors: 64,
                spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
                prepare_timeout_ms: None,
                uses: Vec::new(),
                uses_optional: Vec::new(),
                spectators: None,
                scene: SceneConfig::default(),
                scripts: Vec::new(),
                decisions: BTreeMap::new(),
                runners: None,
                moderators: Vec::new(),
            }],
        }
    }

    /// Builds an origin-pinned [`ManifestTrustStore`] from `manifest_signing_keys`.
    pub fn build_manifest_trust_store(&self) -> Result<ManifestTrustStore> {
        let mut store = ManifestTrustStore::empty();
        for (origin, keys) in &self.manifest_signing_keys {
            for (idx, encoded) in keys.iter().enumerate() {
                let key = parse_verifying_key(encoded).with_context(|| {
                    format!("invalid key at `manifest_signing_keys.{origin}[{idx}]`")
                })?;
                store
                    .pin_origin_key(origin.as_str(), key)
                    .with_context(|| {
                        format!("invalid origin `{origin}` in `manifest_signing_keys`")
                    })?;
            }
        }
        Ok(store)
    }

    /// Collects the asset packs and Script Modules that the spaces can use, and checks that adapters
    /// can trust every stream manifest.
    fn build_library(&self, base_dir: Option<&Path>) -> Result<Library> {
        let (library, problems) = self.collect_library(base_dir);
        problems.into_iter().next().map_or(Ok(library), Err)
    }

    /// The same, with everything that is wrong. What cannot be loaded still counts as defined, so that
    /// nothing that uses it seems to be wrong as well.
    pub(crate) fn collect_library(&self, base_dir: Option<&Path>) -> (Library, Vec<anyhow::Error>) {
        let mut library = Library::default();
        let mut problems = Vec::new();
        let trust = self.build_manifest_trust_store();
        let trust = trust.unwrap_or_else(|error| {
            problems.push(error);
            ManifestTrustStore::empty()
        });
        for entry in &self.asset_packs {
            let mut pack = AssetPackRequirement::local(entry.id.clone());
            let checked = entry
                .to_requirement(self.allow_loopback_http_manifests)
                .and_then(|requirement| {
                    pack = requirement;
                    entry.check_stream_manifest(
                        &mut pack,
                        &trust,
                        self.allow_loopback_http_manifests,
                        base_dir,
                    )
                })
                .and_then(|manifest| entry.contents(manifest.as_ref()));
            let contents = checked.unwrap_or_else(|error| {
                problems.push(error);
                None
            });
            // What an entry says of its version does not hold for that of another entry.
            match library.definitions.add_asset_pack(pack) {
                Ok(()) => {
                    let contents = contents.map(|contents| (entry.id.clone(), contents));
                    library.contents.extend(contents);
                }
                Err(error) => problems.push(error.into()),
            }
        }
        for module in &self.modules {
            let id = &module.id;
            let mut needs = needs(&module.requires, &module.asset_packs).unwrap_or_else(|error| {
                problems.push(error.context(format!("`{id}` needs something that cannot be")));
                Needs::default()
            });
            let path = module.path.as_deref();
            let package = load_package(id.as_str(), path, base_dir, &mut needs);
            let is_broken = package.is_err();
            let package = package.unwrap_or_else(|error| {
                problems.push(error);
                None
            });
            let runs_here = package.as_ref().is_some_and(|own| !own.is_origin_bound());
            let added = if runs_here || is_broken {
                let definitions = &mut library.definitions;
                definitions.add_portable_module(id.clone(), needs.clone())
            } else {
                library.definitions.add_module(id.clone(), needs.clone())
            };
            problems.extend(added.err().map(Into::into));
            library.needs.insert(id.clone(), needs);
            library
                .packages
                .extend(package.map(|package| (id.clone(), package)));
        }
        (library, problems)
    }

    /// Builds a [`GatewayConfig`] backed by a configured [`SpaceManager`]. Only
    /// [`Self::start_server`] also reports to the Platform.
    pub fn build_gateway_config(&self, base_dir: Option<&Path>) -> Result<GatewayConfig> {
        Ok(self.build(base_dir)?.gateway)
    }

    /// Whether the node knows whom to trust, and everything else that it needs to connect galaxies and
    /// a Platform. Returns who may connect as a galaxy, and who may let visitors in.
    pub(crate) fn check_access(&self) -> Result<(TrustStore, TrustStore)> {
        let has_scoped = self
            .scoped_issuer_public_keys
            .values()
            .any(|keys| !keys.is_empty());
        if self.issuer_public_keys.is_empty() && !has_scoped {
            bail!(
                "configuration must declare at least one Ed25519 key in `issuer_public_keys` \
                 or `scoped_issuer_public_keys`"
            );
        }
        if (self.visit_issuers.is_some() || self.platform.is_some())
            && !self.issuer_public_keys.is_empty()
        {
            bail!(
                "`issuer_public_keys` grants global authority across all Origin Galaxies and \
                 cannot be used with `[visit_issuers]` or `[platform]`; bind each galaxy's \
                 adapter keys under `[scoped_issuer_public_keys]` instead"
            );
        }
        let audience = self.node_audience.as_deref().unwrap_or_default();
        if self.platform.is_some() && audience.trim().is_empty() {
            bail!(
                "`[platform]` needs `node_audience`: the Platform's visit tokens are bound to it"
            );
        }
        if self.hosting.is_some() && self.platform.is_none() {
            bail!("`[hosting]` needs `[platform]`, where creators make their Shared Spaces");
        }
        let mut trust = TrustStore::empty();
        for (idx, encoded) in self.issuer_public_keys.iter().enumerate() {
            let key = parse_verifying_key(encoded)
                .with_context(|| format!("invalid key at `issuer_public_keys[{idx}]`"))?;
            trust.allow_global_issuer(key);
        }
        allow_scoped(
            &mut trust,
            "scoped_issuer_public_keys",
            &self.scoped_issuer_public_keys,
        )?;
        let mut visit_trust = match &self.visit_issuers {
            None => trust.clone(),
            Some(issuers) => {
                if issuers.values().all(Vec::is_empty) {
                    bail!("`[visit_issuers]` is present but trusts no key, so nobody could enter");
                }
                let mut visit_trust = TrustStore::empty();
                allow_scoped(&mut visit_trust, "visit_issuers", issuers)?;
                visit_trust
            }
        };
        if let Some(audience) = &self.node_audience {
            trust.set_node_audience(audience.as_str());
            visit_trust.set_node_audience(audience.as_str());
        }
        Ok((trust, visit_trust))
    }

    /// Checks that a Platform will read everything that the node has to tell it, with every space
    /// of `[[spaces]]` and of creators as full as can be.
    pub(crate) fn check_reports(
        &self,
        platform: &PlatformConfig,
        mut spaces: Vec<SpaceOccupancy>,
        stock: Option<&Stock>,
    ) -> Result<()> {
        if let Some(stock) = stock {
            stock.check_sync_size(platform)?;
            spaces.extend(stock.fullest()?);
        }
        // Every adapter key is bound to a galaxy here, so visitors come from no other.
        let origins = self.scoped_issuer_public_keys.keys().cloned().collect();
        check_report_size(platform, &origins, &spaces)
    }

    fn build(&self, base_dir: Option<&Path>) -> Result<Built> {
        let (trust, visit_trust) = self.check_access()?;
        if self.spaces.is_empty() && self.hosting.is_none() {
            bail!("configuration must declare at least one Shared Space in `[[spaces]]`");
        }
        let library = Arc::new(self.build_library(base_dir)?);
        let stock = self
            .hosting
            .as_ref()
            .map(|hosting| Stock::load(hosting, &self.modules, base_dir, library.clone()))
            .transpose()?;
        let adapter_verifier = AdapterTokenVerifier::from_trust_store(trust);
        let visit_verifier = VisitTokenVerifier::from_trust_store(visit_trust);

        let mut manager = SpaceManager::new(visit_verifier);
        manager.allow_loopback_http_packs(self.allow_loopback_http_manifests);
        for (pack, contents) in &library.contents {
            manager.register_pack(pack.as_str(), contents.clone());
        }
        let runner_endpoints = self.load_runners(base_dir)?;
        self.validate_all_runner_selections(&runner_endpoints)?;

        let mut programs = Vec::new();
        for entry in &self.spaces {
            let (space_config, program) = build_space_config(entry, base_dir, &library)
                .with_context(|| format!("failed to configure space `{}`", entry.space_id))?;
            manager
                .host_with_policy(space_config, entry.policy())
                .with_context(|| format!("failed to host space `{}`", entry.space_id))?;
            let selected = entry
                .runners
                .as_ref()
                .map(|list| list.iter().cloned().collect::<BTreeSet<_>>());
            programs.push((&entry.space_id, program, selected));
        }

        let handler = SpaceGatewayHandler::authenticated(manager, adapter_verifier);
        for endpoint in runner_endpoints {
            handler.add_runner(endpoint);
        }
        for (space_id, program, selected) in programs {
            if !program.is_empty() {
                handler
                    .run_scripts_with_runners(space_id, program, Limits::default(), selected)
                    .with_context(|| format!("failed to run the scripts of space `{space_id}`"))?;
            }
        }
        let occupancy = handler.occupancy_reader();
        if let Some(platform) = &self.platform {
            self.check_reports(platform, occupancy.read(), stock.as_ref())?;
        }
        let control = handler.host_control();
        let mut gateway = GatewayConfig::new(handler);
        gateway.allow_non_loopback_plaintext = self.allow_non_loopback_plaintext;
        if let Some(ms) = self.heartbeat_interval_ms {
            gateway.heartbeat_interval = Duration::from_millis(ms);
        }
        if let Some(ms) = self.idle_timeout_ms {
            gateway.idle_timeout = Duration::from_millis(ms);
        }
        if let Some(ms) = self.handshake_timeout_ms {
            gateway.handshake_timeout = Duration::from_millis(ms);
        }
        if let Some(bytes) = self.max_frame_bytes {
            gateway.max_frame_bytes = bytes;
        }
        if let Some(frames) = self.outbound_queue_frames {
            gateway.outbound_queue_frames = frames;
        }
        Ok(Built {
            gateway,
            occupancy,
            hosting: stock.map(|stock| (stock, control)),
        })
    }

    /// Loads pinned Origin Galaxy Catalogs and optional live Runner endpoints from `[[runners]]`.
    pub(crate) fn load_runners(&self, base_dir: Option<&Path>) -> Result<Vec<RunnerEndpoint>> {
        let mut seen = BTreeSet::new();
        let mut endpoints = Vec::with_capacity(self.runners.len());
        for entry in &self.runners {
            let origin = entry.origin_id.trim();
            if origin.is_empty() {
                bail!("`[[runners]]` entry must specify a non-empty `origin_id`");
            }
            if !seen.insert(origin.to_owned()) {
                bail!("duplicate `[[runners]]` entry for `origin_id` `{origin}`");
            }
            let path = resolve(&entry.catalog_path, base_dir);
            let raw = fs::read(&path).with_context(|| {
                format!(
                    "failed to read Catalog dump `{}` for Origin Runner `{origin}`",
                    path.display()
                )
            })?;
            let catalog = Arc::new(CatalogSnapshot::from_dump(&raw).with_context(|| {
                format!(
                    "invalid Catalog dump `{}` for Origin Runner `{origin}`",
                    path.display()
                )
            })?);
            if catalog.origin_id != origin {
                bail!(
                    "`[[runners]]` entry `{origin}` points to Catalog `{}`, whose `origin_id` is `{}`",
                    path.display(),
                    catalog.origin_id
                );
            }
            let address = match &entry.address {
                Some(addr) => {
                    let trimmed = addr.trim();
                    validate_runner_address(origin, trimmed)?;
                    Some(trimmed.to_owned())
                }
                None => None,
            };
            let endpoint = match address {
                Some(addr) => RunnerEndpoint::live(catalog, addr),
                None => RunnerEndpoint::catalog_only(catalog),
            }
            .with_pack_files(entry.pack_files.iter().cloned().collect());
            endpoints.push(endpoint);
        }
        Ok(endpoints)
    }

    /// Validates `runners` selections on every configured space and offered scene against
    /// `endpoints`. Shared by `serve`, `config check`, and `space try`.
    pub(crate) fn validate_all_runner_selections(
        &self,
        endpoints: &[RunnerEndpoint],
    ) -> Result<()> {
        for entry in &self.spaces {
            validate_runner_selection(
                &format!("space `{}`", entry.space_id),
                entry.runners.as_deref(),
                endpoints,
            )?;
        }
        if let Some(hosting) = &self.hosting {
            for scene in &hosting.scenes {
                validate_runner_selection(
                    &format!("offered scene `{}`", scene.id),
                    scene.runners.as_deref(),
                    endpoints,
                )?;
            }
        }
        Ok(())
    }

    /// Binds and starts the gateway, and the reports to the Platform if one is configured.
    pub async fn start_server(&self, base_dir: Option<&Path>) -> Result<SharedCore> {
        let Built {
            gateway: gateway_config,
            occupancy,
            hosting,
        } = self.build(base_dir)?;
        let follower = self
            .platform
            .as_ref()
            .zip(hosting)
            .map(|(platform, (stock, control))| Follower::new(platform, base_dir, stock, control))
            .transpose()?;
        let reporter = self
            .platform
            .as_ref()
            .map(|platform| {
                Reporter::new(platform, base_dir, occupancy.clone(), Cadence::default())
            })
            .transpose()?;
        let gateway = GatewayServer::bind(&self.bind, gateway_config)
            .await
            .with_context(|| format!("failed to bind gateway on `{}`", self.bind))?;
        Ok(SharedCore {
            gateway,
            occupancy,
            publisher: reporter.map(Reporter::start),
            following: follower.map(Follower::start),
        })
    }
}

/// A gateway that is ready to be started, and what looks after it.
struct Built {
    gateway: GatewayConfig,
    occupancy: OccupancyReader,
    hosting: Option<(Stock, HostControl)>,
}

/// A running Shared Core node. Dropping it stops everything at once.
pub struct SharedCore {
    gateway: GatewayServer,
    occupancy: OccupancyReader,
    publisher: Option<Publisher>,
    following: Option<Following>,
}

impl SharedCore {
    pub fn local_addr(&self) -> SocketAddr {
        self.gateway.local_addr()
    }

    /// How busy each Shared Space is that the node hosts right now.
    pub fn occupancy(&self) -> Vec<SpaceOccupancy> {
        self.occupancy.read()
    }

    /// Closes every connection and tells the Platform, if there is one, that the node stops.
    pub async fn shutdown(self) {
        drop(self.following);
        let farewell = async {
            if let Some(publisher) = self.publisher {
                publisher.shutdown().await;
            }
        };
        tokio::join!(self.gateway.shutdown(), farewell);
    }
}

/// Loads a TOML configuration file and starts its [`SharedCore`].
pub async fn start_from_file(path: &Path, bind_override: Option<&str>) -> Result<SharedCore> {
    let mut config = ServerConfig::from_file(path)?;
    if let Some(bind) = bind_override {
        config.bind = bind.to_owned();
    }
    config.start_server(path.parent()).await
}

/// Converts loaded [`RunnerEndpoint`]s into full [`ClientProfile`]s (Catalog + `pack_files`).
pub(crate) fn runner_client_profiles(endpoints: &[RunnerEndpoint]) -> Vec<ClientProfile> {
    endpoints
        .iter()
        .map(|endpoint| ClientProfile {
            catalog: endpoint.catalog.clone(),
            pack_files: endpoint.pack_files.clone(),
        })
        .collect()
}

/// Validates a `host:port` (or `[ipv6]:port`) TCP address offline without requiring DNS lookup.
fn validate_runner_address(origin: &str, address: &str) -> Result<()> {
    if address.is_empty() {
        bail!("`[[runners]]` entry `{origin}` has an empty `address`");
    }
    let (host, port_str) = if let Some(rest) = address.strip_prefix('[') {
        let Some((host, tail)) = rest.split_once("]:") else {
            bail!(
                "`[[runners]]` entry `{origin}` has invalid `address` `{address}`: expected \
                 `[ipv6]:port`"
            );
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            bail!(
                "`[[runners]]` entry `{origin}` has invalid IPv6 address in `address` `{address}`"
            );
        }
        (host, tail)
    } else {
        let Some((host, port)) = address.rsplit_once(':') else {
            bail!(
                "`[[runners]]` entry `{origin}` has invalid `address` `{address}`: expected \
                 `host:port`"
            );
        };
        if host.contains(':') {
            bail!(
                "`[[runners]]` entry `{origin}` has invalid `address` `{address}`: bracket IPv6 \
                 addresses as `[ipv6]:port`"
            );
        }
        (host, port)
    };
    if host.is_empty() || host.chars().any(char::is_whitespace) {
        bail!("`[[runners]]` entry `{origin}` has invalid host in `address` `{address}`");
    }
    let port: u16 = port_str.parse().map_err(|_| {
        anyhow!("`[[runners]]` entry `{origin}` has invalid port in `address` `{address}`")
    })?;
    if port == 0 {
        bail!("`[[runners]]` entry `{origin}` cannot use port 0 in `address` `{address}`");
    }
    Ok(())
}

/// Validates an optional `runners = [...]` selection list for one space or offered scene.
pub(crate) fn validate_runner_selection(
    owner: &str,
    selected: Option<&[String]>,
    endpoints: &[RunnerEndpoint],
) -> Result<()> {
    let Some(selected) = selected else {
        return Ok(());
    };
    let mut seen = BTreeSet::new();
    for origin in selected {
        if !seen.insert(origin.as_str()) {
            bail!("{owner}: duplicate Origin Runner `{origin}` in `runners`");
        }
        match endpoints
            .iter()
            .find(|endpoint| endpoint.catalog.origin_id == *origin)
        {
            Some(endpoint) if endpoint.address.is_some() => {}
            Some(_) => bail!(
                "{owner}: Origin Runner `{origin}` is Catalog-only (no `address` in `[[runners]]`)"
            ),
            None => {
                bail!("{owner}: unknown Origin Runner `{origin}` (not declared in `[[runners]]`)")
            }
        }
    }
    Ok(())
}

/// Trusts each galaxy's keys for that galaxy alone. `table` names them in errors.
fn allow_scoped(
    trust: &mut TrustStore,
    table: &str,
    issuers: &BTreeMap<String, Vec<String>>,
) -> Result<()> {
    for (origin, keys) in issuers {
        if origin.trim().is_empty() {
            bail!("`{table}` contains an empty origin galaxy id");
        }
        for (idx, encoded) in keys.iter().enumerate() {
            let key = parse_verifying_key(encoded)
                .with_context(|| format!("invalid key at `{table}.{origin}[{idx}]`"))?;
            trust.allow_issuer_for_origin(key, origin.as_str());
        }
    }
    Ok(())
}

pub(crate) fn build_space_config(
    entry: &SpaceEntryConfig,
    base_dir: Option<&Path>,
    library: &Library,
) -> Result<(SpaceConfig, Program)> {
    if entry.space_id.trim().is_empty() {
        bail!("`space_id` must not be empty");
    }
    let recipe = Recipe::load(entry, base_dir, library)?;
    let Made {
        config,
        packages,
        optional,
    } = recipe.make(&[], library)?;
    let program = Program::new(packages, &entry.decisions)?;
    Ok((config, program.with_optional(&optional)))
}

/// A Shared Space that a [`Recipe`] made.
pub(crate) struct Made {
    pub config: SpaceConfig,
    /// All that it runs.
    pub packages: Vec<Arc<Package>>,
    /// See [`ResolvedSpace::optional_modules`].
    pub optional: BTreeMap<RequirementId, BTreeSet<RequirementId>>,
}

/// A scene with everything that comes with it, of which Shared Spaces can be made.
pub(crate) struct Recipe {
    pub scene_id: String,
    pub decisions: BTreeMap<String, Vec<String>>,
    /// What the creator should look at, though the scene can be used.
    pub warnings: Vec<String>,
    definition: SpaceDefinition,
    /// The library with what the scene defines itself.
    definitions: ModuleLibrary,
    /// The space's own scripts.
    packages: Vec<Arc<Package>>,
    /// The space without modules that are added to it later, and what these require.
    config: SpaceConfig,
}

impl Recipe {
    pub fn load(
        entry: &SpaceEntryConfig,
        base_dir: Option<&Path>,
        library: &Library,
    ) -> Result<Self> {
        let built = load_scene(entry, base_dir)?;
        let warnings: Vec<_> = built.warnings.iter().map(ToString::to_string).collect();
        for warning in &warnings {
            tracing::warn!(space_id = entry.space_id, "{warning}");
        }
        let scene_id = entry
            .scene_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(built.scene_id);

        let mut scene = needs(&entry.scene.requires, &entry.scene.asset_packs)?;
        scene.requires.extend(built.requires);
        let mut definitions = library.definitions.clone();
        for pack in built.asset_packs {
            scene.asset_packs.insert(pack.id.clone());
            define_scene_pack(&mut definitions, pack)?;
        }
        if entry.builtin_fixture.as_deref() == Some(BUILTIN_CLASSIC_CANTINA) {
            scene.asset_packs.insert(ASSETS_CLASSIC_BASE_V1.into());
        }
        let mut scripts = Vec::new();
        let mut packages = Vec::new();
        for script in &entry.scripts {
            let mut needs = needs(&script.requires, &script.asset_packs)?;
            let path = script.path.as_deref();
            let package = load_package(&script.name, path, base_dir, &mut needs)?;
            let name = script.name.clone();
            // The scripts of a space are for everyone in it, and nobody has to support them.
            if package.as_ref().is_some_and(|own| own.is_origin_bound()) {
                bail!(
                    "`{name}` is `origin_bound`, so it cannot be one of the space's `scripts`: list it in \
                     `[[modules]]`, and in the `uses` or `uses_optional` of the space"
                );
            }
            packages.extend(package);
            scripts.push(SpaceScript { name, needs });
        }

        let mut moderators = BTreeSet::new();
        for m in &entry.moderators {
            if m.origin_galaxy_id.trim().is_empty() || m.canonical_character_id.trim().is_empty() {
                bail!("moderator entries must specify both `origin_galaxy_id` and `canonical_character_id`");
            }
            moderators.insert(CharacterRef::new(
                m.origin_galaxy_id.clone(),
                m.canonical_character_id.clone(),
            ));
        }
        Ok(Self {
            scene_id: scene_id.clone(),
            decisions: entry.decisions.clone(),
            warnings,
            definition: SpaceDefinition {
                scene,
                uses: entry.uses.iter().cloned().collect(),
                uses_optional: entry.uses_optional.iter().cloned().collect(),
                scripts,
                spectators: entry.spectators.clone().map(BTreeSet::from_iter),
            },
            definitions,
            packages,
            config: SpaceConfig {
                space_id: entry.space_id.clone(),
                scene_id,
                scene: built.scene,
                max_visitors: entry.max_visitors,
                spatial_chat_range: entry.spatial_chat_range,
                requirements: SpaceRequirements::default(),
                moderators,
            },
        })
    }

    /// What it uses directly, all told.
    pub fn needs(&self) -> Needs {
        let mut all = self.definition.scene.clone();
        all.requires.extend(self.definition.uses.iter().cloned());
        all.optional
            .extend(self.definition.uses_optional.iter().cloned());
        for script in &self.definition.scripts {
            all.requires.extend(script.needs.requires.iter().cloned());
            all.optional.extend(script.needs.optional.iter().cloned());
            all.asset_packs
                .extend(script.needs.asset_packs.iter().cloned());
        }
        all
    }

    /// What whoever only watches needs directly, if anybody can: what is listed for them, and what
    /// the scene itself uses. Nobody has to fly to watch.
    pub fn spectators(&self) -> Option<Vec<RequirementId>> {
        let listed = self.definition.spectators.as_ref()?;
        let scene = self.definition.scene.requires.iter();
        let scene = scene.filter(|id| id.as_str() != SYS_FLIGHT_V1);
        let all: BTreeSet<_> = listed.iter().chain(scene).cloned().collect();
        Some(all.into_iter().collect())
    }

    pub fn asset_pack(&self, id: &AssetPackId) -> Option<&AssetPackRequirement> {
        self.definitions.asset_pack(id)
    }

    /// What a Shared Space that also uses `picked` requires, and because of what.
    pub fn resolve(&self, picked: &[ChosenModule]) -> Result<ResolvedSpace> {
        let mut definition = self.definition.clone();
        for chosen in picked {
            let uses = if chosen.optional {
                &mut definition.uses_optional
            } else {
                &mut definition.uses
            };
            uses.insert(chosen.id.clone());
        }
        Ok(resolve_requirements(&definition, &self.definitions)?)
    }

    /// Makes a Shared Space that also uses `picked`.
    pub fn make(&self, picked: &[ChosenModule], library: &Library) -> Result<Made> {
        let resolved = self.resolve(picked)?;
        tracing::info!(
            space_id = self.config.space_id,
            "requires {}",
            explained(&resolved)
        );
        for (id, takes) in &resolved.requirements.optional {
            let takes: Vec<&str> = takes.iter().map(RequirementId::as_str).collect();
            let takes = takes.join(", ");
            tracing::info!(
                space_id = self.config.space_id,
                "has `{id}` for visitors with: {takes}"
            );
        }
        let modules = resolved
            .modules
            .iter()
            .filter_map(|id| library.packages.get(id));
        let packages: Vec<_> = self.packages.iter().chain(modules).cloned().collect();
        check_attached_scripts(&self.config.scene, &packages)?;
        let config = SpaceConfig {
            requirements: resolved.requirements,
            ..self.config.clone()
        };
        Ok(Made {
            config,
            packages,
            optional: resolved.optional_modules,
        })
    }
}

/// Every requirement with what needs it.
fn explained(resolved: &ResolvedSpace) -> String {
    let requirements = resolved.needed_by.iter().map(|(required, needed_by)| {
        let needed_by: Vec<String> = needed_by.iter().map(ToString::to_string).collect();
        format!("{required} (for {})", needed_by.join(", "))
    });
    requirements.collect::<Vec<_>>().join("; ")
}

/// Adds a pack that a scene uses. A world that clients have installed needs no entry in the
/// configuration, as its fingerprint is that of the scene's terrain. Any other pack is left to the
/// configuration, which says where visitors get it.
fn define_scene_pack(definitions: &mut ModuleLibrary, pack: AssetPackRequirement) -> Result<()> {
    let Some(hash) = &pack.catalog_hash else {
        return Ok(());
    };
    let Some(known) = definitions.asset_pack(&pack.id) else {
        definitions.add_asset_pack(pack)?;
        return Ok(());
    };
    if known.catalog_hash.as_ref() != Some(hash) {
        bail!(
            "`{}` stands for the installed world with the fingerprint `{hash}`, but the \
             configuration defines it otherwise. Remove its entry from `[[asset_packs]]`",
            pack.id
        );
    }
    Ok(())
}

/// Checks that the space runs the scripts that its scene attaches to objects.
fn check_attached_scripts(scene: &Scene, packages: &[Arc<Package>]) -> Result<()> {
    for object in &scene.objects {
        for attached in &object.scripts {
            let known = packages.iter().any(|known| known.id() == attached.package);
            if !known {
                let object = object.id.as_deref().unwrap_or(&object.entity.template_path);
                bail!(
                    "the scene attaches `{}` of `{}` to `{object}`, but that is neither a module of \
                     the space nor one of the space's `scripts`",
                    attached.script,
                    attached.package
                );
            }
        }
    }
    Ok(())
}

fn load_scene(entry: &SpaceEntryConfig, base_dir: Option<&Path>) -> Result<BuiltScene> {
    let sources = [
        entry.scene_path.is_some(),
        entry.collision_path.is_some(),
        entry.builtin_fixture.is_some(),
    ];
    if sources.into_iter().filter(|given| *given).count() != 1 {
        bail!("must specify exactly one of `scene_path`, `collision_path` and `builtin_fixture`");
    }
    if let Some(path) = &entry.scene_path {
        return scenes::load(&resolve(path, base_dir));
    }
    let collision = load_collision(entry, base_dir)?;
    Ok(BuiltScene {
        scene_id: collision.metadata.scene_id.clone(),
        scene: collision.into(),
        requires: BTreeSet::new(),
        asset_packs: Vec::new(),
        warnings: Vec::new(),
    })
}

fn load_collision(entry: &SpaceEntryConfig, base_dir: Option<&Path>) -> Result<CollisionWorld> {
    match (&entry.collision_path, &entry.builtin_fixture) {
        (Some(path), _) => {
            let resolved = resolve(path, base_dir);
            let bytes = fs::read(&resolved).with_context(|| {
                format!("failed to read `.sgcol` collision file `{}`", resolved.display())
            })?;
            CollisionWorld::from_bytes(&bytes).map_err(|err| {
                anyhow!(
                    "failed to decode `.sgcol` collision file `{}`: {err}",
                    resolved.display()
                )
            })
        }
        (_, fixture) => match fixture.as_deref().unwrap_or_default() {
            BUILTIN_CLASSIC_CANTINA => Ok(classic_cantina_collision()),
            other => bail!(
                "unknown `builtin_fixture` `{other}`; supported fixtures: `{BUILTIN_CLASSIC_CANTINA}`"
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use sg_assets::{BundleBuildConfig, BundleBuilder, ManifestSigner, ManifestTemplateKind};

    use super::*;

    #[test]
    fn a_pack_holds_what_its_manifest_and_its_entry_say_in_that_version_only() {
        let id = "sg.shared.assets.festival.v1";
        let entry = |more: &str| -> AssetPackConfig {
            toml::from_str(&format!("id = \"{id}\"\n{more}")).unwrap()
        };
        assert_eq!(entry("").contents(None).unwrap(), None);
        let more = "files = [\"sound/bell.snd\"]\nbuffs = [{ name = \"glow\", crc = 5 }]";
        let of_version = format!("files_hash = \"sha256:ab\"\n{more}");
        let listed = entry(&of_version).contents(None).unwrap().unwrap();
        assert_eq!(listed.hashes, ["sha256:ab".to_owned()].into());
        assert_eq!(listed.files, ["sound/bell.snd".to_owned()].into());
        assert_eq!(listed.buffs[&5].name, "glow");
        let twice = "files_hash = \"sha256:ab\"
                     buffs = [{ name = \"glow\", crc = 5 }, { name = \"glim\", crc = 5 }]";
        assert!(entry(twice).contents(None).is_err());

        let issued_at = unix_now();
        let config = BundleBuildConfig::new(id, "lowlight", "https://cdn.example/blobs", issued_at);
        let mut builder = BundleBuilder::new(config).unwrap();
        let robe = "object/tangible/wearables/robe/shared_festival.iff";
        let iff = b"FORM\0\0\0\x04SHOT".to_vec();
        let added = builder.add_template(robe, ManifestTemplateKind::Wearable, iff);
        added.unwrap();
        let built = builder.build(&ManifestSigner::from_seed([9; 32])).unwrap();
        let signed = built.signed_manifest;
        let known = entry(more).contents(Some(&signed)).unwrap().unwrap();
        assert!(known.files.contains(robe) && known.files.contains("sound/bell.snd"));
        // The list of templates says nothing about the other files, nor about buffs.
        let hashes = [signed.manifest.files_hash(), signed.signature.clone()];
        assert_eq!(known.hashes, hashes.into());
        let of_templates = signed.manifest.catalog_hash().unwrap();
        assert_eq!(known.template_hashes, [of_templates].into());
        assert_eq!(known.templates, [robe.to_owned()].into());
        // The entry is about another version than the manifest.
        assert!(entry(&of_version).contents(Some(&signed)).is_err());
    }

    #[test]
    fn files_and_buffs_need_a_version_that_their_contents_tell() {
        let known = |raw: &str| {
            toml::from_str::<AssetPackConfig>(raw)
                .unwrap()
                .contents(None)
        };
        for more in [
            "files = [\"sound/bell.snd\"]",
            "buffs = [{ name = \"glow\", crc = 5 }]",
            // It can be that of the templates alone.
            "files = [\"sound/bell.snd\"]\ncatalog_hash = \"sha256:ab\"",
        ] {
            let festival = format!("id = \"sg.shared.assets.festival.v1\"\n{more}");
            let error = known(&festival).unwrap_err().to_string();
            assert!(error.contains("files_hash"), "{error}");
        }
        let classic = format!("id = \"{ASSETS_CLASSIC_BASE_V1}\"\nfiles = [\"sound/bell.snd\"]");
        assert!(known(&classic).unwrap().is_some());
        // Unless spaces ask for one version of it.
        let pinned = format!("{classic}\ncatalog_hash = \"sha256:ab\"");
        assert!(known(&pinned).is_err());
        let versioned = format!("{pinned}\nfiles_hash = \"sha256:cd\"");
        assert!(known(&versioned).unwrap().is_some());
    }

    /// The files of an entry without a version count for all clients, which must not be so for a pack that
    /// another entry pins.
    #[test]
    fn a_pack_that_is_declared_twice_is_refused_and_keeps_what_the_first_entry_says() {
        let plain = format!("id = \"{ASSETS_CLASSIC_BASE_V1}\"\nfiles = [\"sound/bell.snd\"]");
        let pinned = format!(
            "id = \"{ASSETS_CLASSIC_BASE_V1}\"\ncatalog_hash = \"sha256:ab\"\n\
             files_hash = \"sha256:cd\"\nfiles = [\"sound/gong.snd\"]"
        );
        let key = ManifestSigner::from_seed([9; 32]).verifying_key();
        for (first, second) in [(&plain, &pinned), (&pinned, &plain), (&plain, &plain)] {
            let entries: [AssetPackConfig; 2] =
                [first, second].map(|raw| toml::from_str(raw).unwrap());
            let mut config = ServerConfig::dev_demo("127.0.0.1:0".into(), &key);
            config.asset_packs = vec![entries[0].clone()];
            let (alone, problems) = config.collect_library(None);
            assert!(problems.is_empty(), "{problems:?}");
            config.asset_packs = entries.into();
            let (library, problems) = config.collect_library(None);
            let problems: Vec<_> = problems.iter().map(ToString::to_string).collect();
            let [problem] = problems.as_slice() else {
                panic!("{problems:?}");
            };
            assert!(problem.contains("defined twice"), "{problem}");
            assert_eq!(library.contents(), alone.contents());
            assert!(config.build_library(None).is_err());
        }
    }

    #[test]
    fn runners_config_loads_live_and_catalog_only_entries_and_rejects_mismatches() {
        let dir = std::env::temp_dir().join(format!("sg-cli-runners-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let make_dump = |origin: &str, filename: &str| {
            let cat = sg_runner::Catalog {
                origin_id: origin.into(),
                schema_version: sg_runner::CATALOG_SCHEMA_VERSION,
                ..Default::default()
            };
            let snap = sg_runner::CatalogSnapshot::new(cat).unwrap();
            fs::write(dir.join(filename), snap.to_dump()).unwrap();
        };
        make_dump("restoration", "resto.json");
        make_dump("core3", "core3.json");

        let key = ManifestSigner::from_seed([7; 32]).verifying_key();
        let mut config = ServerConfig::dev_demo("127.0.0.1:0".into(), &key);
        config.runners = vec![
            RunnerEntryConfig {
                origin_id: "restoration".into(),
                catalog_path: PathBuf::from("resto.json"),
                address: Some("127.0.0.1:7801".into()),
                pack_files: vec!["effect/custom.cef".into()],
            },
            RunnerEntryConfig {
                origin_id: "core3".into(),
                catalog_path: PathBuf::from("core3.json"),
                address: None,
                pack_files: Vec::new(),
            },
        ];
        let loaded = config.load_runners(Some(&dir)).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].catalog.origin_id, "restoration");
        assert_eq!(loaded[0].address.as_deref(), Some("127.0.0.1:7801"));
        assert!(loaded[0].pack_files.contains("effect/custom.cef"));
        assert_eq!(loaded[1].catalog.origin_id, "core3");
        assert_eq!(loaded[1].address, None);

        // Origin mismatch in Catalog dump is refused.
        config.runners[0].origin_id = "wrong".into();
        let err = config.load_runners(Some(&dir)).unwrap_err().to_string();
        assert!(err.contains("restoration"), "{err}");

        // Duplicate origin_id is refused.
        config.runners[0].origin_id = "core3".into();
        config.runners[0].catalog_path = PathBuf::from("core3.json");
        let err = config.load_runners(Some(&dir)).unwrap_err().to_string();
        assert!(err.contains("duplicate"), "{err}");

        // Empty or invalid address syntax is refused offline.
        config.runners.pop();
        config.runners[0].address = Some("   ".into());
        let err = config.load_runners(Some(&dir)).unwrap_err().to_string();
        assert!(err.contains("empty `address`"), "{err}");

        for bad in [
            "127.0.0.1",
            "127.0.0.1:notaport",
            "127.0.0.1:0",
            ":7801",
            "::1:7801",
            "[invalid]:7801",
        ] {
            config.runners[0].address = Some(bad.into());
            assert!(
                config.load_runners(Some(&dir)).is_err(),
                "expected invalid address `{bad}` to be rejected"
            );
        }

        // Valid IPv6 bracketed address succeeds.
        config.runners[0].address = Some("[::1]:7801".into());
        let endpoints = config.load_runners(Some(&dir)).unwrap();
        assert_eq!(endpoints[0].address.as_deref(), Some("[::1]:7801"));

        // Space runner selection validation rejects unknown, catalog-only, and duplicate entries.
        let mut both = ServerConfig::dev_demo("127.0.0.1:0".into(), &key);
        both.runners = vec![
            RunnerEntryConfig {
                origin_id: "restoration".into(),
                catalog_path: PathBuf::from("resto.json"),
                address: Some("127.0.0.1:7801".into()),
                pack_files: Vec::new(),
            },
            RunnerEntryConfig {
                origin_id: "core3".into(),
                catalog_path: PathBuf::from("core3.json"),
                address: None,
                pack_files: Vec::new(),
            },
        ];
        let loaded = both.load_runners(Some(&dir)).unwrap();
        both.spaces[0].runners = Some(vec!["restoration".into()]);
        both.validate_all_runner_selections(&loaded).unwrap();

        both.spaces[0].runners = Some(vec!["missing".into()]);
        let err = both
            .validate_all_runner_selections(&loaded)
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown Origin Runner"), "{err}");

        both.spaces[0].runners = Some(vec!["core3".into()]);
        let err = both
            .validate_all_runner_selections(&loaded)
            .unwrap_err()
            .to_string();
        assert!(err.contains("Catalog-only"), "{err}");

        both.spaces[0].runners = Some(vec!["restoration".into(), "restoration".into()]);
        let err = both
            .validate_all_runner_selections(&loaded)
            .unwrap_err()
            .to_string();
        assert!(err.contains("duplicate"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
