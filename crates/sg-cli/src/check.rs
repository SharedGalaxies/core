//! Checks a node's configuration without starting the node: every scene, module, script, asset pack and
//! option, and what visitors need for each Shared Space.
//!
//! The Spaces are built and their scripts run as the node itself does it, only without a network. So
//! what passes here starts there, once the node has its keys.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Deserialize;
use sg_gateway::trial::{Seen, Trial};
use sg_modules::{AssetPackId, Required, RequirementId, ResolvedSpace, ASSETS_CLASSIC_BASE_V1};
use sg_platform_api::hosting::{ChosenModule, SpaceBuild};
use sg_script::{Limits, Program};
use sg_space::scene::catalogue::classic_files;
use sg_space::{ClientProfile, PackContents, SpaceConfig, SpaceOccupancy, SpacePolicy};

use crate::config::{
    build_space_config, resolve, runner_client_profiles, validate_runner_selection,
    AssetPackConfig, Library, ModuleConfig, Recipe, ScriptConfig, ServerConfig,
};
use crate::hosting::{read_files, HostingConfig, Stock};
use crate::platform::PlatformConfig;

/// Most files that a warning lists.
const MOST_LISTED: usize = 5;
/// The endings of scripts and their data, as opposed to texts for people.
const SCRIPT_ENDINGS: [&str; 4] = ["luau", "lua", "json", "tab"];

/// A configuration, and the folder that its paths are relative to.
pub struct Setup {
    pub config: ServerConfig,
    base_dir: PathBuf,
}

/// What a node adds to its configuration for creators to make Shared Spaces of.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostingFile {
    #[serde(default)]
    asset_packs: Vec<AssetPackConfig>,
    #[serde(default)]
    modules: Vec<ModuleConfig>,
    #[serde(default)]
    manifest_signing_keys: BTreeMap<String, Vec<String>>,
    hosting: HostingConfig,
}

/// Everything there is to run a Shared Space or an offered scene.
pub struct Runnable {
    pub config: SpaceConfig,
    pub policy: SpacePolicy,
    pub program: Program,
    /// What is known to be in the asset packs.
    pub contents: BTreeMap<AssetPackId, PackContents>,
    /// Pinned Origin Galaxy client profiles (Catalog + `pack_files`) from `[[runners]]`.
    pub profiles: Vec<ClientProfile>,
}

impl Setup {
    /// Reads a configuration, and the `[hosting]` part from a file of its own if there is one.
    pub fn open(config: &Path, hosting: Option<&Path>) -> Result<Self> {
        let base_dir = folder_of(config);
        let mut config = ServerConfig::from_file(config)?;
        if let Some(path) = hosting {
            let shown = path.display();
            let text =
                fs::read_to_string(path).with_context(|| format!("failed to read `{shown}`"))?;
            let file: HostingFile =
                toml::from_str(&text).with_context(|| format!("failed to parse `{shown}`"))?;
            ensure!(
                config.hosting.is_none(),
                "the configuration has a `[hosting]` table already, and `{shown}` another one"
            );
            add_hosting(&mut config, file, &base_dir, &folder_of(path));
        }
        Ok(Self { config, base_dir })
    }

    /// Checks everything. This runs scripts, so it takes a thread with [`Trial::STACK_BYTES`].
    pub fn check(&self) -> Report {
        let mut report = Report::default();
        if let Err(error) = self.config.check_access() {
            let warning = format!("the node does not start yet: {error:#}");
            report.warnings.push(warning);
        }
        if self.config.spaces.is_empty() && self.config.hosting.is_none() {
            let problem = "there is neither a Shared Space in `[[spaces]]` nor a `[hosting]` table";
            report.problems.push(problem.to_owned());
        }
        let (library, problems) = self.config.collect_library(Some(&self.base_dir));
        let problems = problems.iter().map(|problem| format!("{problem:#}"));
        report.problems.extend(problems);
        let runner_endpoints = match self.config.load_runners(Some(&self.base_dir)) {
            Ok(endpoints) => endpoints,
            Err(error) => {
                report.problems.push(format!("{error:#}"));
                Vec::new()
            }
        };
        let profiles = runner_client_profiles(&runner_endpoints);
        report.modules = self.config.modules.len();
        let library = Arc::new(library);

        let mut ids = BTreeSet::new();
        let mut hosted = Vec::new();
        let mut unseen = Vec::new();
        for entry in &self.config.spaces {
            let id = &entry.space_id;
            let what = format!("space `{id}`");
            if !ids.insert(id) {
                let problem = format!("{what}: another one has the same `space_id`");
                report.problems.push(problem);
            }
            if let Err(error) =
                validate_runner_selection(&what, entry.runners.as_deref(), &runner_endpoints)
            {
                report.problems.push(format!("{error:#}"));
            }
            let recipe = Recipe::load(entry, Some(&self.base_dir), &library);
            let run = || {
                let (config, program) = build_space_config(entry, Some(&self.base_dir), &library)?;
                hosted.push(when_empty(&config));
                unseen.extend(unseen_objects(&what, &config, &library, &profiles));
                start(Runnable {
                    config,
                    policy: entry.policy(),
                    program,
                    contents: library.contents().clone(),
                    profiles: profiles.clone(),
                })
            };
            report.space(what.clone(), recipe, run);
        }
        report.warnings.extend(unseen);
        let hosting = self.config.hosting.as_ref();
        let stock = hosting.and_then(|hosting| {
            self.check_hosting(hosting, &library, &runner_endpoints, &profiles, &mut report)
        });
        // Creators' Spaces take a Platform, even if the configuration does not name it yet.
        let unnamed = hosting.map(|_| PlatformConfig::default());
        if let Some(platform) = self.config.platform.clone().or(unnamed) {
            let checked = self.config.check_reports(&platform, hosted, stock.as_ref());
            let problem = checked.err().map(|error| format!("{error:#}"));
            report.problems.extend(problem);
        }
        self.look_for_files(&profiles, &mut report);
        report
    }

    /// Returns all that is offered, if it can be loaded together.
    fn check_hosting(
        &self,
        hosting: &HostingConfig,
        library: &Arc<Library>,
        runner_endpoints: &[sg_gateway::RunnerEndpoint],
        profiles: &[ClientProfile],
        report: &mut Report,
    ) -> Option<Stock> {
        let base_dir = Some(&*self.base_dir);
        let load = |hosting: &HostingConfig| {
            Stock::load(hosting, &self.config.modules, base_dir, library.clone())
        };
        // One scene or module at a time, so that all of what is wrong comes out and not only the first.
        let mut good = HostingConfig {
            scenes: Vec::new(),
            modules: Vec::new(),
            ..hosting.clone()
        };
        let mut ids = BTreeSet::new();
        let mut unseen = Vec::new();
        for scene in &hosting.scenes {
            let what = format!("offered scene `{}`", scene.id);
            let is_new = ids.insert(&scene.id);
            if !is_new {
                let problem = format!("{what}: another one has the same `id`");
                report.problems.push(problem);
            }
            if let Err(error) =
                validate_runner_selection(&what, scene.runners.as_deref(), runner_endpoints)
            {
                report.problems.push(format!("{error:#}"));
            }
            let recipe = Recipe::load(&scene.entry(), base_dir, library);
            let alone = HostingConfig {
                scenes: vec![scene.clone()],
                ..good.clone()
            };
            let run = || {
                let stock = load(&alone)?;
                let (config, program) = stock.prepare(&scene.id, &build_of(&scene.id, None))?;
                unseen.extend(unseen_objects(&what, &config, library, profiles));
                start(Runnable {
                    config,
                    policy: SpacePolicy::default(),
                    program,
                    contents: library.contents().clone(),
                    profiles: profiles.to_vec(),
                })
            };
            if report.space(what.clone(), recipe, run) && is_new {
                good.scenes.push(scene.clone());
            }
        }
        report.warnings.append(&mut unseen);
        if good.scenes.is_empty() {
            if hosting.scenes.is_empty() {
                let problem = "`[hosting]` offers no scene in `[[hosting.scenes]]`";
                report.problems.push(problem.to_owned());
            }
            return None;
        }
        for module in &hosting.modules {
            let alone = HostingConfig {
                scenes: good.scenes.clone(),
                modules: vec![module.clone()],
                ..good.clone()
            };
            match load(&alone) {
                Ok(stock) => {
                    self.try_module(&module.id, &stock, &good, library, profiles, report);
                    good.modules.push(module.clone());
                }
                Err(error) => {
                    let problem = format!("offered module `{}`: {error:#}", module.id);
                    report.problems.push(problem);
                }
            }
        }
        // What is good alone need not go together.
        if good.scenes.len() != hosting.scenes.len() || good.modules.len() != hosting.modules.len()
        {
            return None;
        }
        match load(hosting) {
            Ok(stock) => Some(stock),
            Err(error) => {
                report.problems.push(format!("`[hosting]`: {error:#}"));
                None
            }
        }
    }

    /// Runs a module in every offered scene, as a creator can. It may well be made for one of them.
    fn try_module(
        &self,
        id: &RequirementId,
        stock: &Stock,
        hosting: &HostingConfig,
        library: &Library,
        profiles: &[ClientProfile],
        report: &mut Report,
    ) {
        for scene in &hosting.scenes {
            let prepared = stock.prepare(&scene.id, &build_of(&scene.id, Some(id)));
            let started = prepared.and_then(|(config, program)| {
                start(Runnable {
                    config,
                    policy: SpacePolicy::default(),
                    program,
                    contents: library.contents().clone(),
                    profiles: profiles.to_vec(),
                })
            });
            if let Err(error) = started {
                let scene = &scene.id;
                let warning = format!("`{id}` does not run in the scene `{scene}`: {error:#}");
                report.warnings.push(warning);
            }
        }
    }

    /// Warns of the client files in scripts and their data that nobody knows of.
    fn look_for_files(&self, profiles: &[ClientProfile], report: &mut Report) {
        let modules = self.config.modules.iter();
        let modules = modules.map(|module| (module.id.as_str(), &module.path));
        let named = |script: &'_ ScriptConfig| (script.name.clone(), script.path.clone());
        let spaces = self.config.spaces.iter().flat_map(|space| &space.scripts);
        let hosting = self.config.hosting.iter();
        let offered = hosting.flat_map(|hosting| &hosting.scenes);
        let offered = offered.flat_map(|scene| &scene.scripts);
        // The same script can come with several scenes.
        let packages: BTreeSet<(String, PathBuf)> = modules
            .map(|(id, path)| (id.to_owned(), path.clone()))
            .chain(spaces.chain(offered).map(named))
            .filter_map(|(id, path)| {
                let path = resolve(&path?, Some(&self.base_dir));
                Some((id, fs::canonicalize(path).ok()?))
            })
            .collect();
        // Whatever is wrong with the packs has been reported.
        let (library, _) = self.config.collect_library(Some(&self.base_dir));
        let listed = library.pack_files();
        let is_known_by_profile = |file: &str| {
            profiles.iter().any(|profile| {
                profile.pack_files.contains(file) || profile.catalog.templates.contains_key(file)
            })
        };
        let is_wanted = |path: &Path| {
            let ending = path.extension().and_then(|ending| ending.to_str());
            ending.is_some_and(|ending| SCRIPT_ENDINGS.contains(&ending))
        };
        for (id, path) in packages {
            let mut files = BTreeMap::new();
            // What cannot be read has been reported.
            if read_files(&path, "", &is_wanted, &mut files).is_err() {
                continue;
            }
            let named: BTreeSet<_> = files.values().flat_map(|text| files_in(text)).collect();
            let mut unknown = named;
            unknown.retain(|file| {
                !classic_files().contains(file)
                    && !listed.contains(*file)
                    && !is_known_by_profile(file)
            });
            let unknown: Vec<_> = unknown.into_iter().collect();
            if !unknown.is_empty() {
                let some = some_of(&unknown);
                report.warnings.push(format!(
                    "`{id}` names client files that are not on the starter list of \
                     `{ASSETS_CLASSIC_BASE_V1}`, nor in the `files` of an asset pack, so nobody \
                     checked that they exist, and clients are not shown them: {some}"
                ));
            }
        }
    }

    /// Everything to run a Shared Space of `[[spaces]]`, or an offered scene, by its id.
    pub fn runnable(&self, id: &str) -> Result<Runnable> {
        let base_dir = Some(&*self.base_dir);
        let (library, problems) = self.config.collect_library(base_dir);
        if let Some(problem) = problems.into_iter().next() {
            return Err(problem);
        }
        let contents = library.contents().clone();
        let runner_endpoints = self.config.load_runners(base_dir)?;
        let profiles = runner_client_profiles(&runner_endpoints);
        if let Some(entry) = self.config.spaces.iter().find(|entry| entry.space_id == id) {
            validate_runner_selection(
                &format!("space `{id}`"),
                entry.runners.as_deref(),
                &runner_endpoints,
            )?;
            let (config, program) = build_space_config(entry, base_dir, &library)?;
            return Ok(Runnable {
                config,
                policy: entry.policy(),
                program,
                contents,
                profiles,
            });
        }
        let hosting = self.config.hosting.as_ref();
        let scenes = hosting.map_or(&[][..], |hosting| &hosting.scenes);
        if let Some((hosting, scene)) = hosting.zip(scenes.iter().find(|scene| scene.id == id)) {
            validate_runner_selection(
                &format!("offered scene `{id}`"),
                scene.runners.as_deref(),
                &runner_endpoints,
            )?;
            let modules = &self.config.modules;
            let stock = Stock::load(hosting, modules, base_dir, Arc::new(library))?;
            let (config, program) = stock.prepare(id, &build_of(id, None))?;
            return Ok(Runnable {
                config,
                policy: SpacePolicy::default(),
                program,
                contents,
                profiles,
            });
        }
        let spaces = self.config.spaces.iter().map(|space| &space.space_id);
        let known: Vec<_> = spaces.chain(scenes.iter().map(|scene| &scene.id)).collect();
        let known: Vec<_> = known.iter().map(|id| format!("`{id}`")).collect();
        bail!("there is no `{id}`, only {}", known.join(", "))
    }
}

fn folder_of(file: &Path) -> PathBuf {
    let folder = file.parent().filter(|folder| *folder != Path::new(""));
    folder.unwrap_or(Path::new(".")).to_owned()
}

/// Adds the tables of a hosting file, whose paths are relative to a folder of its own.
fn add_hosting(config: &mut ServerConfig, file: HostingFile, base_dir: &Path, folder: &Path) {
    let HostingFile {
        asset_packs,
        modules,
        manifest_signing_keys,
        mut hosting,
    } = file;
    // A path that is relative to where the command runs has to stay so.
    let place = |path: PathBuf| std::path::absolute(folder.join(&path)).unwrap_or(path);
    let same = |a: &Option<PathBuf>, b: &Option<PathBuf>| {
        let real = |path: &Option<PathBuf>| {
            let path = path.as_deref().map(|path| resolve(path, Some(base_dir)));
            path.map(|path| fs::canonicalize(&path).unwrap_or(path))
        };
        real(a) == real(b)
    };
    for mut module in modules {
        module.path = module.path.map(place);
        // A file for creators lists the modules that its scenes need, which the node may have already.
        let known = config.modules.iter().any(|known| {
            known.id == module.id
                && known.requires == module.requires
                && known.asset_packs == module.asset_packs
                && same(&known.path, &module.path)
        });
        if !known {
            config.modules.push(module);
        }
    }
    let of_node = config.asset_packs.len();
    for mut pack in asset_packs {
        pack.stream_manifest_path = pack.stream_manifest_path.map(place);
        // The same goes for packs. One that the node defines otherwise is there twice, which the check
        // reports.
        let known = config.asset_packs[..of_node].iter().any(|known| {
            let known_there = AssetPackConfig {
                stream_manifest_path: pack.stream_manifest_path.clone(),
                ..known.clone()
            };
            known_there == pack && same(&known.stream_manifest_path, &pack.stream_manifest_path)
        });
        if !known {
            config.asset_packs.push(pack);
        }
    }
    for scene in &mut hosting.scenes {
        scene.scene_path = scene.scene_path.take().map(place);
        scene.collision_path = scene.collision_path.take().map(place);
        for script in &mut scene.scripts {
            script.path = script.path.take().map(place);
        }
    }
    for (publisher, keys) in manifest_signing_keys {
        let known = config.manifest_signing_keys.entry(publisher).or_default();
        known.extend(keys);
    }
    config.hosting = Some(hosting);
}

/// What the node reports about a Shared Space that nobody is in.
fn when_empty(config: &SpaceConfig) -> SpaceOccupancy {
    SpaceOccupancy {
        space_id: config.space_id.clone(),
        scene_id: config.scene_id.clone(),
        visitors: 0,
        max_visitors: config.max_visitors,
        galaxies: BTreeSet::new(),
        characters: BTreeSet::new(),
        requirements: config.requirements.clone(),
    }
}

fn build_of(scene: &str, module: Option<&RequirementId>) -> SpaceBuild {
    let modules = module.map(|id| ChosenModule {
        id: id.clone(),
        optional: false,
        options: BTreeMap::new(),
    });
    SpaceBuild {
        scene: scene.to_owned(),
        modules: modules.into_iter().collect(),
    }
}

/// Hosts a Space and has its scripts run for the first time.
fn start(run: Runnable) -> Result<()> {
    let Runnable {
        config,
        policy,
        program,
        contents,
        profiles,
    } = run;
    let mut trial = Trial::begin_with_profiles(
        config,
        contents,
        profiles,
        policy,
        program,
        Limits::default(),
        1,
    )?;
    for seen in trial.take() {
        match seen {
            Seen::Logged {
                package,
                message,
                failed: true,
            } => return Err(anyhow!("`{package}` fails: {message}")),
            _ => continue,
        }
    }
    Ok(())
}

/// The paths of client files in a text, such as a script.
fn files_in(text: &str) -> impl Iterator<Item = &str> {
    let in_path = |letter: char| letter.is_ascii_alphanumeric() || "/_-.".contains(letter);
    let words = text.split(move |letter| !in_path(letter));
    words.filter(|word| {
        [
            ("object/", ".iff"),
            ("sound/", ".snd"),
            ("clienteffect/", ".cef"),
        ]
        .iter()
        .any(|(start, end)| word.starts_with(start) && word.ends_with(end))
    })
}

/// What a check found.
#[derive(Debug, Default)]
pub struct Report {
    pub spaces: Vec<SpaceSummary>,
    /// How many `[[modules]]` there are.
    pub modules: usize,
    /// What keeps the node or a Space from running.
    pub problems: Vec<String>,
    /// What somebody should look at.
    pub warnings: Vec<String>,
}

/// What visitors need for a Shared Space.
#[derive(Debug)]
pub struct SpaceSummary {
    /// As in "space `cantina`".
    pub what: String,
    pub scene_id: String,
    pub resolved: ResolvedSpace,
}

impl Report {
    /// Takes in a Space, or what is wrong with it. Returns whether it runs.
    fn space(
        &mut self,
        what: String,
        recipe: Result<Recipe>,
        run: impl FnOnce() -> Result<()>,
    ) -> bool {
        let summary = recipe.and_then(|recipe| {
            let warnings = recipe.warnings.iter();
            let warnings = warnings.map(|warning| format!("{what}: {warning}"));
            self.warnings.extend(warnings);
            Ok(SpaceSummary {
                what: what.clone(),
                scene_id: recipe.scene_id.clone(),
                resolved: recipe.resolve(&[])?,
            })
        });
        match summary.and_then(|summary| run().map(|()| summary)) {
            Ok(summary) => self.spaces.push(summary),
            Err(error) => {
                self.problems.push(format!("{what}: {error:#}"));
                return false;
            }
        }
        true
    }

    /// Whether everything is as it should be. `strict` allows no warnings either.
    pub fn passes(&self, strict: bool) -> bool {
        self.problems.is_empty() && !(strict && !self.warnings.is_empty())
    }
}

/// What visitors need, in the words of whoever has to get it.
impl fmt::Display for SpaceSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ResolvedSpace {
            requirements,
            modules,
            needed_by,
            ..
        } = &self.resolved;
        let list = |ids: &BTreeSet<RequirementId>| {
            let ids: Vec<&str> = ids.iter().map(RequirementId::as_str).collect();
            ids.join(", ")
        };
        writeln!(f, "{} (scene `{}`)", self.what, self.scene_id)?;
        if !modules.is_empty() {
            let modules: Vec<_> = modules.iter().map(RequirementId::as_str).collect();
            writeln!(f, "  runs modules: {}", modules.join(", "))?;
        }
        writeln!(f, "  every visitor's galaxy needs:")?;
        for id in &requirements.requires {
            let reasons = needed_by.get(&Required::Requirement(id.clone()));
            let reasons = reasons.map(|reasons| {
                let reasons: Vec<_> = reasons.iter().map(ToString::to_string).collect();
                format!("  (for {})", reasons.join(", "))
            });
            writeln!(f, "    {id}{}", reasons.unwrap_or_default())?;
        }
        writeln!(f, "  every visitor's client needs the asset packs:")?;
        for pack in &requirements.asset_packs {
            let how = match (&pack.stream_manifest, &pack.catalog_hash) {
                (Some(_), _) => "  (installed or streamed)".to_owned(),
                (None, Some(hash)) => format!("  (installed, with the fingerprint {hash})"),
                (None, None) => String::new(),
            };
            writeln!(f, "    {}{how}", pack.id)?;
        }
        let own: Vec<_> = requirements
            .asset_packs
            .iter()
            .filter(|pack| pack.stream_manifest.is_none())
            .map(|pack| pack.id.as_str())
            .collect();
        if !own.is_empty() {
            writeln!(
                f,
                "  only galaxies that list {} among their asset packs can enter, and the terminals of the \
                 others leave this out: see \"What an Origin Galaxy does, once\" in docs/scenes.md",
                own.join(" and ")
            )?;
        }
        for (id, takes) in &requirements.optional {
            let mut takes = takes.clone();
            takes.remove(id);
            match takes.is_empty() {
                true => writeln!(f, "  optional: {id}")?,
                false => writeln!(f, "  optional: {id}, together with {}", list(&takes))?,
            }
        }
        match &requirements.spectators {
            Some(takes) => writeln!(
                f,
                "  whoever lacks some of it can watch with: {}",
                list(takes)
            ),
            None => writeln!(
                f,
                "  whoever lacks some of it cannot enter, not even to watch"
            ),
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for space in &self.spaces {
            writeln!(f, "{space}")?;
        }
        for warning in &self.warnings {
            writeln!(f, "warning: {warning}")?;
        }
        for problem in &self.problems {
            writeln!(f, "problem: {problem}")?;
        }
        write!(
            f,
            "spaces={} modules={} warnings={} problems={}",
            self.spaces.len(),
            self.modules,
            self.warnings.len(),
            self.problems.len()
        )
    }
}

/// Warns of the objects in a scene that clients are not shown, since nobody has seen their templates in
/// the asset packs that they are said to be in. Matches runtime template admission rules in
/// `sg-space::presentation`: named non-base packs require pack-specific evidence, classic base also
/// accepts Catalog templates, and empty pack accepts Catalog templates or `pack_files`.
fn unseen_objects(
    what: &str,
    config: &SpaceConfig,
    library: &Library,
    profiles: &[ClientProfile],
) -> Option<String> {
    let entities = config.scene.objects.iter().map(|object| &object.entity);
    let unseen = entities
        .filter(|entity| {
            let pack = entity.asset_pack_id.as_str();
            let path = entity.template_path.as_str();
            if library.has_template(pack, path) {
                return false;
            }
            if pack.is_empty() {
                return !profiles.iter().any(|profile| {
                    profile.pack_files.contains(path)
                        || profile.catalog.templates.contains_key(path)
                });
            }
            if pack == ASSETS_CLASSIC_BASE_V1 {
                return !profiles
                    .iter()
                    .any(|profile| profile.catalog.templates.contains_key(path));
            }
            true
        })
        .map(|entity| entity.template_path.as_str());
    let unseen: BTreeSet<_> = unseen.collect();
    let unseen: Vec<_> = unseen.into_iter().collect();
    (!unseen.is_empty()).then(|| {
        format!(
            "{what}: clients are not shown the objects with these templates, which no list has for \
             their asset pack, and so players can enter only as spectators, if at all. Add those that you have checked to the `files` of the pack in \
             `[[asset_packs]]`: {}",
            some_of(&unseen)
        )
    })
}

/// The first few of a list, for a warning.
fn some_of(files: &[&str]) -> String {
    let some = files[..files.len().min(MOST_LISTED)].join(", ");
    let more = if files.len() > MOST_LISTED {
        ", ..."
    } else {
        ""
    };
    some + more
}
