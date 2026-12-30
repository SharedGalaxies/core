//! Hosts the Shared Spaces that creators make on the Platform's website.
//!
//! The node offers scenes and Script Modules, and asks the Platform every second which Spaces to run.
//! It builds them only from what it offers. While the Platform cannot be reached, those that run go
//! on.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, ensure, Context, Result};
use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sg_gateway::HostControl;
use sg_modules::{AssetPackId, AssetPackRequirement, Needs, RequirementId, SpaceRequirements};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::hosting::{
    Catalogue, ChosenModule, HostingState, ModuleOffer, NodeSync, OptionKind, OptionSpec,
    SceneOffer, SpaceBuild, SpaceReport, SyncReport, WantedSpace,
};
use sg_platform_api::{signed, ClientError, RequirementNames, MAX_REQUEST_BYTES};
use sg_script::{Limits, Package, Program};
use sg_space::{
    SpaceManager, SpaceOccupancy, SpacePolicy, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
};
use tokio::task::JoinHandle;

use crate::config::{
    Library, Made, ModeratorConfig, ModuleConfig, Recipe, SceneConfig, ScriptConfig,
    SpaceEntryConfig,
};
use crate::generate_admission_id;
use crate::platform::{credentials, PlatformConfig};

/// Between two questions to the Platform.
const INTERVAL: Duration = Duration::from_secs(1);
/// Longest wait after the Platform did not answer.
const LONGEST_RETRY: Duration = Duration::from_secs(15);
/// Longest explanation of why a Space does not start, as bytes of the JSON that tells the Platform.
const MAX_REASON_BYTES: usize = 300;
/// The length of the IDs that the Platform gives to creators' Spaces.
const SPACE_ID_CHARS: usize = 32;
/// The file in which a module's scripts find what the creator chose.
const OPTIONS_FILE: &str = "options.json";
/// What visitors of a Space are told that stops, starts again or is taken down.
const CLOSED: &str = "This Shared Space has closed or is starting again.";

fn default_max_spaces() -> u32 {
    20
}

fn default_sleep_after_secs() -> u64 {
    600
}

fn default_max_visitors() -> usize {
    64
}

fn default_spatial_chat_range() -> f32 {
    DEFAULT_SPATIAL_CHAT_RANGE
}

/// The `[hosting]` table: what creators can make Shared Spaces of on this node. It needs `[platform]`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostingConfig {
    /// How many of their Spaces run at once. Those that sleep do not count.
    #[serde(default = "default_max_spaces")]
    pub max_spaces: u32,
    /// How long a Space runs with nobody in it before it goes to sleep.
    #[serde(default = "default_sleep_after_secs")]
    pub sleep_after_secs: u64,
    pub scenes: Vec<OfferedSceneConfig>,
    /// Which of the `[[modules]]` creators can pick.
    #[serde(default)]
    pub modules: Vec<OfferedModuleConfig>,
}

/// A scene that creators can pick. Apart from its description, it is a `[[spaces]]` entry without a
/// `space_id`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfferedSceneConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub blurb: String,
    #[serde(default)]
    pub scene_id: Option<String>,
    #[serde(default)]
    pub scene_path: Option<PathBuf>,
    #[serde(default)]
    pub collision_path: Option<PathBuf>,
    #[serde(default)]
    pub builtin_fixture: Option<String>,
    #[serde(default = "default_max_visitors")]
    pub max_visitors: usize,
    #[serde(default = "default_spatial_chat_range")]
    pub spatial_chat_range: f32,
    #[serde(default)]
    pub uses: Vec<RequirementId>,
    #[serde(default)]
    pub uses_optional: Vec<RequirementId>,
    #[serde(default)]
    pub spectators: Option<Vec<RequirementId>>,
    #[serde(default)]
    pub scene: SceneConfig,
    #[serde(default)]
    pub scripts: Vec<ScriptConfig>,
    /// Who is asked first about a question. The modules that a creator picks come after those that
    /// are listed here, in the creator's order. What comes with the scene and is left out has no say.
    #[serde(default)]
    pub decisions: BTreeMap<String, Vec<String>>,
    /// Origin Runners connected to spaces created from this offered scene (`origin_id` values
    /// from `[[runners]]`). When omitted, connects every live Runner configured on the node.
    #[serde(default)]
    pub runners: Option<Vec<String>>,
    /// They moderate every Space with this scene.
    #[serde(default)]
    pub moderators: Vec<ModeratorConfig>,
}

impl OfferedSceneConfig {
    pub(crate) fn entry(&self) -> SpaceEntryConfig {
        SpaceEntryConfig {
            space_id: self.id.clone(),
            scene_id: self.scene_id.clone(),
            scene_path: self.scene_path.clone(),
            collision_path: self.collision_path.clone(),
            builtin_fixture: self.builtin_fixture.clone(),
            max_visitors: self.max_visitors,
            spatial_chat_range: self.spatial_chat_range,
            prepare_timeout_ms: None,
            uses: self.uses.clone(),
            uses_optional: self.uses_optional.clone(),
            scene: self.scene.clone(),
            scripts: self.scripts.clone(),
            decisions: self.decisions.clone(),
            runners: self.runners.clone(),
            spectators: self.spectators.clone(),
            moderators: self.moderators.clone(),
        }
    }
}

/// A Script Module that creators can pick.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfferedModuleConfig {
    /// One of the `[[modules]]`.
    pub id: RequirementId,
    pub name: String,
    #[serde(default)]
    pub blurb: String,
    /// Whether the website suggests it for those visitors alone who have what it needs. Creators
    /// can decide otherwise. Without it, that is so for modules of one galaxy (`origin_bound`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optional: Option<bool>,
    /// What creators can set. The module has an `options.json` with the defaults, and its scripts read
    /// what was chosen with `require("./options.json")`.
    #[serde(default)]
    pub options: Vec<OptionConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionConfig {
    /// Its name in `options.json`.
    pub key: String,
    pub label: String,
    pub kind: OptionKindName,
    /// For `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<usize>,
    /// For `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    /// For `number`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    /// For `number`: how far apart the numbers are that it can be, counted from `min`. Without it,
    /// every number from `min` to `max` will do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    /// For `choice`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choices: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OptionKindName {
    Text,
    Number,
    Flag,
    Choice,
}

impl OptionConfig {
    fn spec(&self, default: &Value) -> Result<OptionSpec> {
        let text = || default.as_str().unwrap_or_default().to_owned();
        let kind = match self.kind {
            OptionKindName::Text => OptionKind::Text {
                default: text(),
                max_chars: self.max_chars.unwrap_or(100),
            },
            OptionKindName::Number => {
                let (Some(min), Some(max)) = (self.min, self.max) else {
                    bail!("a number needs `min` and `max`");
                };
                if let Some(step) = self.step {
                    ensure!(
                        step.is_finite() && step > 0.0,
                        "`step` is a number above 0, not {step}"
                    );
                }
                OptionKind::Number {
                    default: default.as_f64().unwrap_or(f64::NAN),
                    min,
                    max,
                    step: self.step,
                }
            }
            OptionKindName::Flag => OptionKind::Flag {
                default: default == &Value::Bool(true),
            },
            OptionKindName::Choice => OptionKind::Choice {
                default: text(),
                choices: self.choices.clone(),
            },
        };
        let spec = OptionSpec {
            key: self.key.clone(),
            label: self.label.clone(),
            kind,
        };
        let checked = spec.check(default);
        checked
            .map_err(|reason| anyhow!("the default in `{OPTIONS_FILE}` does not fit: {reason}"))?;
        Ok(spec)
    }
}

/// A Script Module that is loaded anew for each Space, with its options.
struct WithOptions {
    files: BTreeMap<String, String>,
    defaults: Map<String, Value>,
}

impl WithOptions {
    /// Reads a package that has been loaded before, so its files are known to be good.
    fn read(directory: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        read_files(directory, "", &|_| true, &mut files)?;
        let defaults = files.get(OPTIONS_FILE).with_context(|| {
            format!("it has options, but no `{OPTIONS_FILE}` with their defaults")
        })?;
        let defaults = serde_json::from_str(defaults)
            .with_context(|| format!("`{OPTIONS_FILE}` is not a JSON object"))?;
        Ok(Self { files, defaults })
    }

    fn package(&self, chosen: &BTreeMap<String, Value>) -> Result<Package> {
        let mut options = self.defaults.clone();
        options.extend(chosen.clone());
        let mut files = self.files.clone();
        files.insert(OPTIONS_FILE.to_owned(), Value::Object(options).to_string());
        Ok(Package::from_files(files)?)
    }
}

pub(crate) fn read_files(
    directory: &Path,
    prefix: &str,
    is_wanted: &dyn Fn(&Path) -> bool,
    files: &mut BTreeMap<String, String>,
) -> Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = entry.path();
        if entry.metadata()?.is_dir() {
            read_files(&path, &format!("{prefix}{name}/"), is_wanted, files)?;
        } else if is_wanted(&path) {
            files.insert(format!("{prefix}{name}"), std::fs::read_to_string(&path)?);
        }
    }
    Ok(())
}

struct OfferedScene {
    recipe: Recipe,
    /// The packages that it runs before a creator picks any.
    own: BTreeSet<String>,
    /// Selected Origin Runners for spaces created from this scene, or `None` for all live Runners.
    runners: Option<BTreeSet<String>>,
}

/// Everything that creators' Spaces are made of on this node, checked and loaded.
pub(crate) struct Stock {
    catalogue: Catalogue,
    scenes: BTreeMap<String, OfferedScene>,
    library: Arc<Library>,
    with_options: BTreeMap<RequirementId, WithOptions>,
}

impl Stock {
    pub fn load(
        config: &HostingConfig,
        modules: &[ModuleConfig],
        base_dir: Option<&Path>,
        library: Arc<Library>,
    ) -> Result<Self> {
        ensure!(
            !config.scenes.is_empty(),
            "`[hosting]` needs `[[hosting.scenes]]`"
        );
        ensure!(config.max_spaces > 0, "`hosting.max_spaces` must not be 0");
        ensure!(
            config.max_spaces as usize <= MAX_REQUEST_BYTES / SPACE_ID_CHARS,
            "`hosting.max_spaces` is {}, and the Platform reads reports of {MAX_REQUEST_BYTES} bytes, \
             which cannot name so many Shared Spaces",
            config.max_spaces
        );
        ensure!(
            config.sleep_after_secs > 0,
            "`hosting.sleep_after_secs` must not be 0"
        );
        let mut packs: BTreeMap<AssetPackId, AssetPackRequirement> = BTreeMap::new();
        let mut scenes = BTreeMap::new();
        let mut scene_offers = Vec::new();
        for offered in &config.scenes {
            let id = &offered.id;
            let recipe = Recipe::load(&offered.entry(), base_dir, &library)
                .with_context(|| format!("failed to load the scene `{id}` of `[hosting]`"))?;
            let needs = recipe.needs();
            for pack in &needs.asset_packs {
                let known = recipe.asset_pack(pack);
                let known = known.with_context(|| {
                    format!("the scene `{id}` uses the asset pack `{pack}`, which is not defined")
                })?;
                if packs
                    .insert(pack.clone(), known.clone())
                    .is_some_and(|other| other != *known)
                {
                    bail!("two scenes of `[hosting]` use `{pack}` with different files");
                }
            }
            scene_offers.push(SceneOffer {
                id: id.clone(),
                name: offered.name.clone(),
                blurb: offered.blurb.clone(),
                scene_id: recipe.scene_id.clone(),
                max_visitors: u32::try_from(offered.max_visitors).unwrap_or(u32::MAX),
                needs: RequirementNames {
                    spectators: recipe.spectators(),
                    ..names(&needs)
                },
            });
            let made = recipe
                .make(&[], &library)
                .with_context(|| format!("the scene `{id}` of `[hosting]` cannot run"))?;
            let own = made.packages.iter().map(|package| package.id().to_owned());
            let own = own.collect();
            let runners = offered
                .runners
                .as_ref()
                .map(|list| list.iter().cloned().collect());
            let scene = OfferedScene {
                recipe,
                own,
                runners,
            };
            if scenes.insert(id.clone(), scene).is_some() {
                bail!("two scenes of `[hosting]` have the id `{id}`");
            }
        }

        let mut with_options = BTreeMap::new();
        let mut module_offers = Vec::new();
        for offered in &config.modules {
            let is_known = modules.iter().any(|module| module.id == offered.id);
            ensure!(is_known, "`{}` is not one of the `[[modules]]`", offered.id);
        }
        for module in modules {
            let id = &module.id;
            let needs = library.needs.get(id).cloned().unwrap_or_default();
            for pack in &needs.asset_packs {
                let known = library.definitions.asset_pack(pack);
                let known = known.with_context(|| {
                    format!("`{id}` uses the asset pack `{pack}`, which is not defined")
                })?;
                packs.insert(pack.clone(), known.clone());
            }
            let mut listed = config.modules.iter().filter(|offered| offered.id == *id);
            let offered = listed.next();
            ensure!(listed.next().is_none(), "`[hosting]` lists `{id}` twice");
            let mut options = Vec::new();
            if let Some(offered) = offered.filter(|offered| !offered.options.is_empty()) {
                let path = module.path.as_deref();
                let path = path.with_context(|| format!("`{id}` has options, but no `path`"))?;
                let path = base_dir.map_or_else(|| path.to_owned(), |dir| dir.join(path));
                let package = WithOptions::read(&path)
                    .with_context(|| format!("cannot offer the options of `{id}`"))?;
                for option in &offered.options {
                    let key = &option.key;
                    let spec = package
                        .defaults
                        .get(key)
                        .with_context(|| format!("`{OPTIONS_FILE}` of `{id}` has no `{key}`"));
                    let spec = option.spec(spec?);
                    options.push(spec.with_context(|| format!("the option `{key}` of `{id}`"))?);
                }
                with_options.insert(id.clone(), package);
            }
            let portable = library.packages.get(id);
            let portable = portable.is_some_and(|package| !package.is_origin_bound());
            module_offers.push(ModuleOffer {
                id: id.clone(),
                name: offered.map_or_else(|| id.to_string(), |offered| offered.name.clone()),
                blurb: offered.map_or_else(String::new, |offered| offered.blurb.clone()),
                offered: offered.is_some(),
                portable,
                optional: offered.is_some_and(|offered| offered.optional.unwrap_or(!portable)),
                needs: names(&needs),
                options,
            });
        }
        let stock = Self {
            catalogue: Catalogue {
                scenes: scene_offers,
                modules: module_offers,
                asset_packs: packs.into_values().collect(),
                max_spaces: config.max_spaces,
                sleep_after_secs: config.sleep_after_secs,
            },
            scenes,
            library,
            with_options,
        };
        // Whatever cannot work is found now, and not by a creator.
        for scene in &stock.catalogue.scenes {
            let build = SpaceBuild {
                scene: scene.id.clone(),
                modules: Vec::new(),
            };
            let checked = stock.prepare("check", &build).and_then(|(config, _)| {
                let nobody = VisitTokenVerifier::new([]);
                SpaceManager::new(nobody).host(config)?;
                Ok(())
            });
            checked
                .with_context(|| format!("the scene `{}` of `[hosting]` cannot run", scene.id))?;
        }
        Ok(stock)
    }

    /// The most that creators' Spaces can add to a report about this node: as many as can run, each
    /// with everything that there is to require.
    pub fn fullest(&self) -> Result<Vec<SpaceOccupancy>> {
        let mut requirements = SpaceRequirements::default();
        let mut packs = BTreeMap::new();
        for scene in &self.catalogue.scenes {
            let offered = self.catalogue.modules.iter().filter(|m| m.offered);
            let alone = offered.flat_map(|module| {
                [false, true].map(|optional| {
                    vec![ChosenModule {
                        id: module.id.clone(),
                        optional,
                        options: BTreeMap::new(),
                    }]
                })
            });
            for modules in std::iter::once(Vec::new()).chain(alone) {
                let build = SpaceBuild {
                    scene: scene.id.clone(),
                    modules,
                };
                let resolved = self
                    .catalogue
                    .resolve(&build)
                    .map_err(|error| anyhow!(error))?;
                requirements.requires.extend(resolved.requirements.requires);
                for (id, takes) in resolved.requirements.optional {
                    requirements.optional.entry(id).or_default().extend(takes);
                }
                if let Some(to_watch) = resolved.requirements.spectators {
                    let spectators = requirements.spectators.get_or_insert_default();
                    spectators.extend(to_watch);
                }
                let used = resolved.requirements.asset_packs.into_iter();
                packs.extend(used.map(|pack| (pack.id.clone(), pack)));
            }
        }
        requirements.asset_packs = packs.into_values().collect();
        let scene_ids = self.catalogue.scenes.iter().map(|scene| &scene.scene_id);
        let max_visitors = self.catalogue.scenes.iter().map(|scene| scene.max_visitors);
        let full = SpaceOccupancy {
            space_id: "0".repeat(SPACE_ID_CHARS),
            scene_id: scene_ids
                .max_by_key(|id| id.len())
                .cloned()
                .unwrap_or_default(),
            visitors: 0,
            max_visitors: max_visitors.max().unwrap_or(0) as usize,
            galaxies: BTreeSet::new(),
            characters: Default::default(),
            requirements,
        };
        Ok(vec![full; self.catalogue.max_spaces as usize])
    }

    /// Checks that the Platform will read what this node offers, even if every space fails.
    pub fn check_sync_size(&self, platform: &PlatformConfig) -> Result<()> {
        let failed = SpaceReport {
            space_id: "0".repeat(SPACE_ID_CHARS),
            revision: u64::MAX,
            state: HostingState::Failed {
                reason: "x".repeat(MAX_REASON_BYTES),
            },
        };
        let longest = NodeSync {
            node_id: platform.node_id.clone(),
            audience: platform.audience.clone(),
            boot_id: generate_admission_id(),
            seq: u64::MAX,
            sent_at_unix: u64::MAX,
            catalogue: Some(self.catalogue.clone()),
            spaces: vec![failed; self.catalogue.max_spaces as usize],
        };
        // Every key makes signatures of the same length.
        let report = SyncReport {
            sync: signed::seal(&SigningKey::from_bytes(&[0; 32]), &longest),
        };
        let bytes = serde_json::to_vec(&report).map_or(usize::MAX, |body| body.len());
        ensure!(
            bytes <= MAX_REQUEST_BYTES,
            "`[hosting]` offers too much: telling the Platform about it takes {bytes} bytes, and it \
             reads {MAX_REQUEST_BYTES}; offer fewer scenes, modules or options, or a lower `max_spaces`"
        );
        Ok(())
    }

    pub(crate) fn prepare(
        &self,
        space_id: &str,
        build: &SpaceBuild,
    ) -> Result<(sg_space::SpaceConfig, Program)> {
        let told = self.catalogue.resolve(build);
        let told = told.map_err(|reason| anyhow!(reason))?.requirements;
        let OfferedScene { recipe, own, .. } = self
            .scenes
            .get(&build.scene)
            .context("there is no such scene")?;
        let Made {
            mut config,
            mut packages,
            optional,
        } = recipe.make(&build.modules, &self.library)?;
        // The Platform goes by the catalogue when it says who can enter.
        ensure!(
            config.requirements == told,
            "it requires something else than what this node told the Platform"
        );
        config.space_id = space_id.to_owned();
        for package in &mut packages {
            let chosen = build.modules.iter().find(|m| m.id.as_str() == package.id());
            let Some(chosen) = chosen.filter(|chosen| !chosen.options.is_empty()) else {
                continue;
            };
            if let Some(with_options) = self.with_options.get(&chosen.id) {
                *package = Arc::new(with_options.package(&chosen.options)?);
            }
        }
        let picked: Vec<RequirementId> = build.modules.iter().map(|m| m.id.clone()).collect();
        let program = in_order(packages, own, &recipe.decisions, &picked)?;
        Ok((config, program.with_optional(&optional)))
    }

    pub(crate) fn runners_for(&self, scene_id: &str) -> Option<BTreeSet<String>> {
        self.scenes
            .get(scene_id)
            .and_then(|scene| scene.runners.clone())
    }
}

/// Settles who is asked first about each question: those that `preferred` lists, then the modules in the
/// order in which they were picked, then the rest. If `preferred` has the question, what comes with the
/// scene and is not listed there has no say. `own` are the packages that come with the scene.
fn in_order(
    packages: Vec<Arc<Package>>,
    own: &BTreeSet<String>,
    preferred: &BTreeMap<String, Vec<String>>,
    picked: &[RequirementId],
) -> Result<Program> {
    let mut decisions: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for package in &packages {
        for question in package.decides() {
            let claimants = decisions.entry(question.clone()).or_default();
            claimants.push(package.id().to_owned());
        }
    }
    for (question, claimants) in &mut decisions {
        let first = preferred.get(question);
        if let Some(first) = first {
            claimants.retain(|id| first.contains(id) || !own.contains(id));
        }
        claimants.sort_by_key(|id| {
            let listed = first.and_then(|first| first.iter().position(|known| known == id));
            let picked = picked.iter().position(|known| known.as_str() == id);
            (listed.unwrap_or(usize::MAX), picked.unwrap_or(usize::MAX))
        });
    }
    Ok(Program::new(packages, &decisions)?)
}

fn names(needs: &Needs) -> RequirementNames {
    RequirementNames {
        requirements: needs.requires.iter().cloned().collect(),
        asset_packs: needs.asset_packs.iter().cloned().collect(),
        optional: needs.optional.iter().cloned().collect(),
        spectators: None,
    }
}

/// The beginning of `reason` that takes up at most [`MAX_REASON_BYTES`] in JSON, however many bytes
/// its characters have and whether or not they are escaped there. [`Stock::check_sync_size`] counts on
/// that.
fn short_reason(reason: &str) -> String {
    let mut left = MAX_REASON_BYTES;
    let fits = |character: &char| {
        let quoted = serde_json::to_string(character).expect("a character is valid JSON");
        let rest = left.checked_sub(quoted.len() - 2);
        left = rest.unwrap_or(0);
        rest.is_some()
    };
    reason.chars().take_while(fits).collect()
}

/// The creators' Spaces on this node.
struct Host {
    stock: Stock,
    control: HostControl,
    spaces: BTreeMap<String, Hosted>,
}

struct Hosted {
    revision: u64,
    state: State,
}

enum State {
    Running { empty_since: Option<Instant> },
    Failed(String),
}

impl Host {
    /// How each Space is doing, for the Platform.
    fn reports(&mut self) -> Vec<SpaceReport> {
        let now = Instant::now();
        let spaces = self.spaces.iter_mut().map(|(space_id, hosted)| {
            let state = match &mut hosted.state {
                State::Running { empty_since } => {
                    if self.control.is_empty(space_id) {
                        empty_since.get_or_insert(now);
                    } else {
                        *empty_since = None;
                    }
                    let idle = empty_since.map(|since| now.duration_since(since).as_secs());
                    HostingState::Running {
                        idle_secs: idle.unwrap_or(0),
                    }
                }
                State::Failed(reason) => HostingState::Failed {
                    reason: reason.clone(),
                },
            };
            SpaceReport {
                space_id: space_id.clone(),
                revision: hosted.revision,
                state,
            }
        });
        spaces.collect()
    }

    /// Closes what is not wanted any more and hosts what is new. Returns whether anything changed.
    fn follow(&mut self, wanted: Vec<WantedSpace>) -> bool {
        let is_wanted = |space_id: &String, revision| {
            let mut wanted = wanted.iter();
            wanted.any(|space| space.space_id == *space_id && space.revision == revision)
        };
        let gone: Vec<String> = self
            .spaces
            .iter()
            .filter(|(space_id, hosted)| !is_wanted(space_id, hosted.revision))
            .map(|(space_id, _)| space_id.clone())
            .collect();
        let mut changed = !gone.is_empty();
        for space_id in gone {
            let hosted = self.spaces.remove(&space_id);
            if hosted.is_some_and(|hosted| matches!(hosted.state, State::Running { .. })) {
                self.control.unhost(&space_id, CLOSED);
                tracing::info!(space_id, "closed a creator's Shared Space");
            }
        }
        for space in wanted {
            if self.spaces.contains_key(&space.space_id) {
                continue;
            }
            changed = true;
            let started = Instant::now();
            let state = match self.host(&space) {
                Ok(()) => {
                    let ms = started.elapsed().as_millis() as u64;
                    tracing::info!(
                        space_id = space.space_id,
                        ms,
                        "hosts a creator's Shared Space"
                    );
                    State::Running {
                        empty_since: Some(Instant::now()),
                    }
                }
                Err(error) => {
                    let reason = format!("{error:#}");
                    tracing::warn!(
                        space_id = space.space_id,
                        reason,
                        "cannot host a Shared Space"
                    );
                    State::Failed(short_reason(&reason))
                }
            };
            let revision = space.revision;
            self.spaces
                .insert(space.space_id, Hosted { revision, state });
        }
        changed
    }

    fn host(&self, space: &WantedSpace) -> Result<()> {
        let running = self.spaces.values();
        let running = running.filter(|space| matches!(space.state, State::Running { .. }));
        ensure!(
            running.count() < self.stock.catalogue.max_spaces as usize,
            "this node runs as many Shared Spaces as it can"
        );
        let (config, program) = self.stock.prepare(&space.space_id, &space.build)?;
        let selected = self.stock.runners_for(&space.build.scene);
        let policy = SpacePolicy::default();
        self.control
            .host_with_runners(config, policy, program, Limits::default(), selected)?;
        Ok(())
    }
}

/// Asks the Platform which Spaces to host, and hosts them.
pub(crate) struct Follower {
    client: PlatformClient,
    key: SigningKey,
    node_id: String,
    audience: String,
    host: Host,
}

impl Follower {
    pub fn new(
        config: &PlatformConfig,
        base_dir: Option<&Path>,
        stock: Stock,
        control: HostControl,
    ) -> Result<Self> {
        let (client, key) = credentials(config, base_dir)?;
        Ok(Self {
            client,
            key,
            node_id: config.node_id.clone(),
            audience: config.audience.clone(),
            host: Host {
                stock,
                control,
                spaces: BTreeMap::new(),
            },
        })
    }

    fn sync(
        &self,
        boot_id: &str,
        seq: u64,
        with_catalogue: bool,
        spaces: Vec<SpaceReport>,
    ) -> NodeSync {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        NodeSync {
            node_id: self.node_id.clone(),
            audience: self.audience.clone(),
            boot_id: boot_id.to_owned(),
            seq,
            sent_at_unix: now.map_or(0, |now| now.as_secs()),
            catalogue: with_catalogue.then(|| self.host.stock.catalogue.clone()),
            spaces,
        }
    }

    pub fn start(self) -> Following {
        Following(tokio::spawn(self.run()))
    }

    async fn run(mut self) {
        let boot_id = generate_admission_id();
        let mut with_catalogue = true;
        let mut retry = INTERVAL;
        let mut last_error = None;
        for seq in 1.. {
            let reports = self.host.reports();
            let sync = self.sync(&boot_id, seq, with_catalogue, reports);
            let wait = match self.client.sync_spaces(&self.key, &sync).await {
                Ok(answer) => {
                    if last_error.take().is_some() || seq == 1 {
                        tracing::info!("the Platform says which creators' Shared Spaces to host");
                    }
                    with_catalogue = answer.send_catalogue;
                    retry = INTERVAL;
                    // Building a scene and starting scripts take a while.
                    let mut host = self.host;
                    let followed = tokio::task::spawn_blocking(move || {
                        let changed = host.follow(answer.spaces);
                        (host, changed)
                    });
                    let Ok((host, changed)) = followed.await else {
                        tracing::error!("hosting creators' Shared Spaces ended unexpectedly");
                        return;
                    };
                    self.host = host;
                    if changed || with_catalogue {
                        Duration::ZERO
                    } else {
                        INTERVAL
                    }
                }
                Err(error) => {
                    let reason = match &error {
                        ClientError::Refused { error, .. } => error.code.clone(),
                        other => other.to_string(),
                    };
                    if last_error.as_ref() != Some(&reason) {
                        tracing::warn!(%error, "cannot ask the Platform which Shared Spaces to host");
                    }
                    last_error = Some(reason);
                    let wait = retry;
                    retry = (retry * 2).min(LONGEST_RETRY);
                    wait
                }
            };
            tokio::time::sleep(wait).await;
        }
    }
}

/// A running [`Follower`], until it is dropped.
pub(crate) struct Following(JoinHandle<()>);

impl Drop for Following {
    fn drop(&mut self) {
        self.0.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The longest report about a space that failed, as [`Stock::check_sync_size`] takes it to be, is
    /// the longest whatever the reason is written in.
    #[test]
    fn no_reason_takes_up_more_than_the_check_counts_on() {
        let bytes = |reason: String| {
            let report = SpaceReport {
                space_id: "0".repeat(SPACE_ID_CHARS),
                revision: u64::MAX,
                state: HostingState::Failed { reason },
            };
            serde_json::to_vec(&report).unwrap().len()
        };
        let counted_on = bytes("x".repeat(MAX_REASON_BYTES));
        for (text, characters) in [
            ("x", 300),
            ("\u{e9}", 150),
            ("\u{661f}", 100),
            ("\u{1f680}", 75),
            ("\"", 150),
            ("\\", 150),
            ("\n", 150),
            ("\u{1}", 50),
        ] {
            let reason = short_reason(&text.repeat(1000));
            assert_eq!(reason, text.repeat(characters), "{text:?}");
            assert_eq!(bytes(reason), counted_on, "{text:?}");
        }
        // The rest is left out from the first character on that does not fit.
        let long = format!("{}\u{661f}x", "x".repeat(298));
        assert_eq!(short_reason(&long), "x".repeat(298));
        let short = "failed to load `m\u{f3}dulo`:\n\"\u{661f}\"";
        assert_eq!(short_reason(short), short);
    }
}
