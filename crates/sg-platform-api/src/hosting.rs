//! Shared Spaces that creators make on the website, and how a Shared Core node learns to host them.
//!
//! A node that hosts them offers a [`Catalogue`]. A creator picks a scene and Script Modules from it,
//! which is a [`SpaceBuild`]. The Platform and the node both check a build with
//! [`Catalogue::check`] and work out what it requires with [`Catalogue::resolve`], so what a creator
//! is shown beforehand is what visitors then need.
//!
//! The node asks the Platform again and again which Spaces it wants, with a signed [`NodeSync`]. No
//! node has to accept connections for it.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sg_modules::{
    resolve, AssetPackRequirement, ModuleLibrary, Needs, RequirementId, ResolvedSpace,
    SpaceDefinition,
};

use crate::{RequirementNames, SpaceReach};

/// Most Script Modules that a creator can pick for one Space.
pub const MAX_CHOSEN_MODULES: usize = 32;
/// Longest text that an option can hold, whatever its module allows.
pub const MAX_OPTION_CHARS: usize = 1000;
/// Longest JSON of one build.
pub const MAX_BUILD_BYTES: usize = 16 * 1024;
/// Longest [`HostingState::Failed`] reason that is kept.
pub const MAX_REASON_CHARS: usize = 500;

// ---------------------------------------------------------------- Catalogue

/// What a node offers to creators.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Catalogue<P = AssetPackRequirement> {
    pub scenes: Vec<SceneOffer>,
    /// Those that creators can pick, and all that these need.
    pub modules: Vec<ModuleOffer>,
    /// The asset packs that `scenes` and `modules` use.
    pub asset_packs: Vec<P>,
    /// How many creators' Spaces can be awake at once.
    pub max_spaces: u32,
    /// How long a Space stays awake with nobody in it.
    pub sleep_after_secs: u64,
}

impl Default for Catalogue {
    fn default() -> Self {
        Self {
            scenes: Vec::new(),
            modules: Vec::new(),
            asset_packs: Vec::new(),
            max_spaces: 0,
            sleep_after_secs: 0,
        }
    }
}

/// A scene that a Space can be made of.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SceneOffer {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub blurb: String,
    /// What clients load.
    pub scene_id: String,
    pub max_visitors: u32,
    /// What it uses directly, with the scripts and modules that come with it. `spectators` has
    /// everything that whoever only watches needs directly.
    pub needs: RequirementNames,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ModuleOffer {
    pub id: RequirementId,
    pub name: String,
    #[serde(default)]
    pub blurb: String,
    /// Whether creators can pick it. One that they cannot is there because others need it.
    pub offered: bool,
    /// Whether this module runs on the Shared Core alone, so galaxies need only its transitive
    /// requirements rather than declaring support for the module itself.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub portable: bool,
    /// Whether a pick of it starts out as [`ChosenModule::optional`] on the website.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// What it uses directly.
    pub needs: RequirementNames,
    #[serde(default)]
    pub options: Vec<OptionSpec>,
}

/// Something that a creator can set about a Script Module. Its scripts read it with
/// `require("./options.json")`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OptionSpec {
    pub key: String,
    pub label: String,
    #[serde(flatten)]
    pub kind: OptionKind,
}

/// What an option can be, and what it is unless the creator says otherwise.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OptionKind {
    /// One line.
    Text {
        default: String,
        max_chars: usize,
    },
    Number {
        default: f64,
        min: f64,
        max: f64,
        /// Between two numbers that it can be, counted from `min`. Without it, every number from
        /// `min` to `max` will do.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        step: Option<f64>,
    },
    Flag {
        default: bool,
    },
    Choice {
        default: String,
        choices: Vec<String>,
    },
}

impl OptionSpec {
    /// Why `value` cannot be the option's, for the creator.
    pub fn check(&self, value: &Value) -> Result<(), String> {
        let label = &self.label;
        match &self.kind {
            OptionKind::Text { max_chars, .. } => {
                let max = (*max_chars).min(MAX_OPTION_CHARS);
                let fits = value.as_str().is_some_and(|text| {
                    text.chars().count() <= max && !text.chars().any(char::is_control)
                });
                fits.then_some(()).ok_or_else(|| {
                    format!("\u{201c}{label}\u{201d} is one line of up to {max} characters.")
                })
            }
            OptionKind::Number { min, max, step, .. } => value
                .as_f64()
                .filter(|number| (*min..=*max).contains(number))
                .filter(|number| step.is_none_or(|step| is_on_a_step(number - min, step)))
                .map(|_| ())
                .ok_or_else(|| {
                    let steps = step.map(|step| format!(" in steps of {step}"));
                    let steps = steps.unwrap_or_default();
                    format!("\u{201c}{label}\u{201d} is a number from {min} to {max}{steps}.")
                }),
            OptionKind::Flag { .. } => value
                .as_bool()
                .map(|_| ())
                .ok_or_else(|| format!("\u{201c}{label}\u{201d} is on or off.")),
            OptionKind::Choice { choices, .. } => value
                .as_str()
                .filter(|text| choices.iter().any(|choice| choice == text))
                .map(|_| ())
                .ok_or_else(|| {
                    format!("\u{201c}{label}\u{201d} is one of: {}.", choices.join(", "))
                }),
        }
    }
}

/// Whether `distance` is a whole number of steps, as far as numbers with a fraction can tell. No
/// number is if `step` is not above 0.
fn is_on_a_step(distance: f64, step: f64) -> bool {
    if !(step.is_finite() && step > 0.0) {
        return false;
    }
    let steps = distance / step;
    // Rounding is off by more the more steps there are. The least allows for a `distance` that is the
    // difference of two much larger numbers, and the most stays far below any part of a step that
    // somebody could mean.
    let tolerance = (1e-12 * steps.abs()).clamp(1e-9, 1e-6);
    (steps - steps.round()).abs() <= tolerance
}

/// What a Space is made of, as its creator picked it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceBuild {
    /// [`SceneOffer::id`]
    pub scene: String,
    /// Scripts that decide the same question are asked in this order.
    #[serde(default)]
    pub modules: Vec<ChosenModule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChosenModule {
    pub id: RequirementId,
    /// Whether the Space uses it only for the visitors who have what it needs. Nobody is turned
    /// away for lack of it then.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub optional: bool,
    /// Those that are left out have their default.
    #[serde(default)]
    pub options: BTreeMap<String, Value>,
}

impl Catalogue {
    pub fn scene(&self, id: &str) -> Option<&SceneOffer> {
        self.scenes.iter().find(|scene| scene.id == id)
    }

    pub fn module(&self, id: &RequirementId) -> Option<&ModuleOffer> {
        self.modules.iter().find(|module| module.id == *id)
    }

    /// Why this node cannot host `build`, for its creator.
    pub fn check(&self, build: &SpaceBuild) -> Result<(), String> {
        if self.scene(&build.scene).is_none() {
            return Err(format!("There is no scene `{}` to pick.", build.scene));
        }
        if build.modules.len() > MAX_CHOSEN_MODULES {
            return Err(format!(
                "A Shared Space takes up to {MAX_CHOSEN_MODULES} modules."
            ));
        }
        let mut seen = BTreeSet::new();
        for chosen in &build.modules {
            let id = &chosen.id;
            let module = self
                .module(id)
                .filter(|module| module.offered)
                .ok_or_else(|| format!("There is no module `{id}` to pick."))?;
            if !seen.insert(id) {
                return Err(format!("`{id}` is picked twice."));
            }
            for (key, value) in &chosen.options {
                let spec = module.options.iter().find(|spec| spec.key == *key);
                let spec = spec.ok_or_else(|| format!("`{id}` has no option `{key}`."))?;
                spec.check(value)?;
            }
        }
        let bytes = serde_json::to_vec(build).map_or(usize::MAX, |json| json.len());
        if bytes > MAX_BUILD_BYTES {
            return Err("The options are too long together.".to_owned());
        }
        Ok(())
    }

    /// What visitors of `build` need, through every module, and what each of it is needed for.
    pub fn resolve(&self, build: &SpaceBuild) -> Result<ResolvedSpace, String> {
        self.check(build)?;
        let mut library = ModuleLibrary::default();
        for pack in &self.asset_packs {
            let added = library.add_asset_pack(pack.clone());
            added.map_err(|error| error.to_string())?;
        }
        for module in &self.modules {
            let added = if module.portable {
                library.add_portable_module(module.id.clone(), needs(&module.needs))
            } else {
                library.add_module(module.id.clone(), needs(&module.needs))
            };
            added.map_err(|error| error.to_string())?;
        }
        let scene = self.scene(&build.scene).expect("the build was checked");
        let Needs {
            requires: mut uses,
            optional: mut uses_optional,
            asset_packs,
        } = needs(&scene.needs);
        for chosen in &build.modules {
            let uses = if chosen.optional {
                &mut uses_optional
            } else {
                &mut uses
            };
            uses.insert(chosen.id.clone());
        }
        let definition = SpaceDefinition {
            // Spectators need whatever a scene requires, and the offer lists that for them already.
            // What its scripts and modules require is not for them.
            scene: Needs::new([""; 0], asset_packs),
            uses,
            uses_optional,
            scripts: Vec::new(),
            spectators: scene.needs.spectators.clone().map(BTreeSet::from_iter),
        };
        resolve(&definition, &library).map_err(|error| error.to_string())
    }
}

fn needs(names: &RequirementNames) -> Needs {
    let mut needs = Needs::new(
        names.requirements.iter().cloned(),
        names.asset_packs.iter().cloned(),
    );
    needs.optional.extend(names.optional.iter().cloned());
    needs
}

// --------------------------------------------------------- Node and Platform

/// What a node says about the creators' Spaces it hosts, to hear which ones it should. Signed as
/// `sgns1.<claims>.<signature>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSync<P = AssetPackRequirement> {
    pub node_id: String,
    /// The Platform it is addressed to.
    pub audience: String,
    /// Random for each start of the node. `seq` rises within it.
    pub boot_id: String,
    pub seq: u64,
    pub sent_at_unix: u64,
    /// Sent when the Platform asks for it.
    #[serde(default = "Option::default", skip_serializing_if = "Option::is_none")]
    pub catalogue: Option<Catalogue<P>>,
    pub spaces: Vec<SpaceReport>,
}

/// How one creator's Space is doing on its node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpaceReport {
    pub space_id: String,
    pub revision: u64,
    #[serde(flatten)]
    pub state: HostingState,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum HostingState {
    Running {
        /// For how long nobody has been there or on the way in.
        idle_secs: u64,
    },
    /// The node will not try this revision again while the Platform keeps wanting it.
    Failed { reason: String },
}

/// Body of `POST /api/v1/nodes/{node_id}/spaces`: a sealed [`NodeSync`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SyncReport {
    pub sync: String,
}

/// Every creator's Space that the node should host now. It closes all others.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SyncAnswer {
    pub spaces: Vec<WantedSpace>,
    /// The Platform does not have the node's [`Catalogue`].
    #[serde(default)]
    pub send_catalogue: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WantedSpace {
    pub space_id: String,
    /// Rises with every start. A node that hosts an earlier one starts the Space again.
    pub revision: u64,
    pub build: SpaceBuild,
}

// ------------------------------------------------------ Creator and Platform

/// Who may enter a creator's Space, if their galaxy lets them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpaceAccess {
    /// Everyone.
    Public,
    /// Whoever has its link. No list and no terminal shows it.
    Link,
    /// Members of a guild that the creator listed among the Communities.
    Community { slug: String },
}

/// Where a creator's Space is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Lifecycle {
    /// It has not been started yet.
    Draft,
    /// Its node has yet to say that it runs.
    Starting,
    Running,
    /// Nobody was there for a while, so its node does not run it. The next visit wakes it.
    IdleSleeping,
    Stopped,
    /// The Platform's operator closed it. Its creator cannot start it.
    TakenDown,
}

impl Lifecycle {
    /// Whether players can enter it, if need be after it woke.
    pub fn is_open(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::IdleSleeping)
    }

    /// Whether a node should be running it.
    pub fn is_awake(self) -> bool {
        matches!(self, Self::Starting | Self::Running)
    }
}

/// What a creator says about a Space. Body of `POST /api/v1/me/spaces` and
/// `PUT /api/v1/me/spaces/{space_id}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceDraft {
    pub name: String,
    #[serde(default)]
    pub blurb: String,
    pub build: SpaceBuild,
    pub access: SpaceAccess,
    /// Whether the website lists it.
    pub listed: bool,
    /// Start it, or start it again, with this.
    #[serde(default)]
    pub start: bool,
}

/// A Space as its creator and the operator see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CreatorSpace {
    pub space_id: String,
    pub name: String,
    pub blurb: String,
    pub build: SpaceBuild,
    pub access: SpaceAccess,
    pub listed: bool,
    pub state: Lifecycle,
    /// It is open, but its scene or modules were changed since it started.
    pub needs_restart: bool,
    /// Why it stopped by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takedown_reason: Option<String>,
    /// How many visitors are there now.
    pub visitors: u32,
    /// A page about how to enter.
    pub link: String,
    /// The same for a launcher or the character select screen.
    pub launch_uri: String,
    /// Latest first.
    pub log: Vec<LogEntry>,
}

/// Something that was done to a Space.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogEntry {
    pub at_unix: u64,
    /// `creator`, `operator` or `node`
    pub by: String,
    /// `created`, `changed`, `started`, `stopped`, `failed`, `taken_down` or `restored`
    pub what: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
}

/// Answer of `GET /api/v1/me/spaces`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MySpaces {
    /// Whether the player may create Spaces.
    pub invited: bool,
    pub limit: u32,
    pub spaces: Vec<CreatorSpace>,
}

/// Body of `POST /api/v1/me/spaces/preview`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    pub build: SpaceBuild,
    /// The Space it is for, if there is one already. Galaxies may have decided about it.
    #[serde(default)]
    pub space_id: Option<String>,
}

/// Which galaxies could join a build, and what stops the others.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preview {
    #[serde(flatten)]
    pub reach: SpaceReach,
    /// What each requirement and asset pack is needed for, by its name.
    pub needed_by: BTreeMap<String, Vec<String>>,
}

/// Body of `PUT /api/v1/admin/spaces/{space_id}/takedown`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Takedown {
    /// Shown to the creator.
    pub reason: String,
}

/// An account that may create Spaces, as the operator sees it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvitedCreator {
    pub handle: String,
    pub invited_at_unix: u64,
    pub spaces: u32,
}

/// One entry of `GET /api/v1/admin/spaces`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AdminSpace {
    pub owner: String,
    pub node_id: String,
    #[serde(flatten)]
    pub space: CreatorSpace,
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1, SYS_SPATIAL_V1};

    use super::*;

    fn names(requirements: &[&str], packs: &[&str]) -> RequirementNames {
        RequirementNames {
            requirements: requirements.iter().map(|id| (*id).into()).collect(),
            asset_packs: packs.iter().map(|id| (*id).into()).collect(),
            optional: Vec::new(),
            spectators: None,
        }
    }

    fn catalogue() -> Catalogue {
        let module = |id: &str, offered, needs, options| ModuleOffer {
            id: id.into(),
            name: id.to_owned(),
            blurb: String::new(),
            offered,
            portable: false,
            optional: false,
            needs,
            options,
        };
        let options = json!([
            { "key": "greeting", "label": "Greeting", "kind": "text", "default": "Hi", "max_chars": 5 },
            { "key": "price", "label": "Price", "kind": "number", "default": 5, "min": 0, "max": 9 },
            { "key": "loud", "label": "Loud", "kind": "flag", "default": false },
            { "key": "mood", "label": "Mood", "kind": "choice", "default": "calm", "choices": ["calm", "wild"] },
        ]);
        let options = serde_json::from_value(options).unwrap();
        Catalogue {
            scenes: vec![SceneOffer {
                id: "cantina".into(),
                name: "Cantina".into(),
                blurb: String::new(),
                scene_id: "classic/cantina".into(),
                max_visitors: 40,
                needs: names(&[], &[ASSETS_CLASSIC_BASE_V1]),
            }],
            modules: vec![
                module(
                    "sg.server.script.lounge.v1",
                    true,
                    names(&["sg.server.script.cards.v1"], &[]),
                    options,
                ),
                module(
                    "sg.server.script.cards.v1",
                    false,
                    names(&[SYS_SCENE_V1], &["sg.shared.assets.cards.v1"]),
                    vec![],
                ),
            ],
            asset_packs: vec![AssetPackRequirement::local("sg.shared.assets.cards.v1")],
            max_spaces: 20,
            sleep_after_secs: 600,
        }
    }

    fn build(options: Value) -> SpaceBuild {
        let lounge = json!({ "id": "sg.server.script.lounge.v1", "options": options });
        serde_json::from_value(json!({ "scene": "cantina", "modules": [lounge] })).unwrap()
    }

    #[test]
    fn a_build_needs_everything_that_its_modules_need() {
        let resolved = catalogue().resolve(&build(json!({}))).unwrap();
        let names = RequirementNames::from(&resolved.requirements);
        let requirements: Vec<&str> = names.requirements.iter().map(|id| id.as_str()).collect();
        assert_eq!(
            requirements,
            [
                "sg.server.script.cards.v1",
                "sg.server.script.lounge.v1",
                SYS_SCENE_V1,
                SYS_SPATIAL_V1
            ]
        );
        let packs: Vec<&str> = names.asset_packs.iter().map(|id| id.as_str()).collect();
        assert_eq!(packs, ["sg.shared.assets.cards.v1", ASSETS_CLASSIC_BASE_V1]);
    }

    #[test]
    fn only_options_that_a_module_has_can_be_set_and_only_to_what_it_takes() {
        let good = json!({ "greeting": "Hallo", "price": 0.5, "loud": true, "mood": "wild" });
        catalogue().check(&build(good)).unwrap();
        for bad in [
            json!({ "greeting": "Hello!" }),
            json!({ "greeting": "a\nb" }),
            json!({ "greeting": 5 }),
            json!({ "price": 10 }),
            json!({ "price": "5" }),
            json!({ "loud": "yes" }),
            json!({ "mood": "bored" }),
            json!({ "color": "red" }),
        ] {
            assert!(catalogue().check(&build(bad.clone())).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_number_with_a_step_is_on_one_counted_from_its_least() {
        let spec = |min: f64, step| OptionSpec {
            key: "price".into(),
            label: "Price".into(),
            kind: OptionKind::Number {
                default: min,
                min,
                max: 10.0,
                step,
            },
        };
        let fits = |min, step, value: f64| spec(min, step).check(&json!(value)).is_ok();
        for (min, step, good, bad) in [
            (1.0, 1.0, [1.0, 2.0, 10.0], [1.5, 0.0, 11.0]),
            (0.5, 2.0, [0.5, 2.5, 8.5], [2.0, 9.0, 10.5]),
            (0.0, 0.1, [0.3, 0.7, 9.9], [0.05, 0.31, 9.99]),
        ] {
            for value in good {
                assert!(fits(min, Some(step), value), "{value} by {step}");
            }
            for value in bad {
                assert!(!fits(min, Some(step), value), "{value} by {step}");
            }
        }
        assert!(fits(1.0, None, 1.234));
        let error = spec(1.0, Some(0.5)).check(&json!(1.2)).unwrap_err();
        assert!(error.contains("from 1 to 10 in steps of 0.5"), "{error}");
    }

    #[test]
    fn a_part_of_a_step_is_none_however_many_steps_there_are() {
        for (distance, step) in [
            (2.0, 1.0),
            (500_000_000.0, 1.0),
            (0.3, 0.1),
            (1_234_567.8, 0.1),
            (99.75, 0.25),
            (12_345.67, 0.01),
            // Counted from a `min` that is far from 0.
            (100.007 - 100.0, 0.001),
            (1_000_000.1 - 1_000_000.0, 0.1),
        ] {
            assert!(is_on_a_step(distance, step), "{distance} by {step}");
        }
        for (distance, step) in [
            (10_000_000.01, 1.0),
            (500_000_000.5, 1.0),
            (1_234_567.85, 0.1),
            (12_345.675, 0.01),
            // Nothing is a step away from anything.
            (2.0, 0.0),
            (0.0, 0.0),
            (2.0, -1.0),
            (2.0, f64::INFINITY),
            (2.0, f64::NAN),
        ] {
            assert!(!is_on_a_step(distance, step), "{distance} by {step}");
        }
    }

    /// A pick that is optional turns nobody away, and a scene has a bench if it says so.
    #[test]
    fn what_is_optional_and_who_can_watch_is_told_from_what_everyone_needs() {
        const HOOKS: &str = "sg.server.capability.double_hooks.v1";
        const EVENTS: &str = "sg.server.capability.events.v1";
        const LOUNGE: &str = "sg.server.script.lounge.v1";
        let mut catalogue = catalogue();
        catalogue.scenes[0].needs = RequirementNames {
            optional: vec![EVENTS.into()],
            spectators: Some(vec![SYS_SCENE_V1.into()]),
            ..names(&[SYS_SCENE_V1, HOOKS], &[ASSETS_CLASSIC_BASE_V1])
        };
        let resolve = |optional| {
            let mut build = build(json!({}));
            build.modules[0].optional = optional;
            catalogue.resolve(&build).unwrap().requirements
        };
        let ids = |ids: &[&str]| ids.iter().map(|id| RequirementId::from(*id)).collect();
        let without: BTreeSet<_> = ids(&[SYS_SCENE_V1, HOOKS, SYS_SPATIAL_V1]);
        let to_watch: BTreeSet<_> = ids(&[SYS_SCENE_V1, SYS_SPATIAL_V1]);

        let optional = resolve(true);
        assert_eq!(optional.requires, without);
        assert_eq!(optional.spectators, Some(to_watch.clone()));
        let cards = "sg.server.script.cards.v1";
        assert_eq!(optional.optional[&LOUNGE.into()], ids(&[LOUNGE, cards]));
        assert!(optional.optional.contains_key(&EVENTS.into()));

        let required = resolve(false);
        assert_eq!(required.requires, &without | &ids(&[LOUNGE, cards]));
        assert_eq!(required.spectators, Some(to_watch));
        assert!(!required.optional.contains_key(&LOUNGE.into()));

        // What the scene cannot do without stays required, however it is picked.
        catalogue.scenes[0].needs.requirements.push(LOUNGE.into());
        let mut build = build(json!({}));
        build.modules[0].optional = true;
        let both = catalogue.resolve(&build).unwrap().requirements;
        assert!(both.requires.contains(&LOUNGE.into()));
        assert!(!both.optional.contains_key(&LOUNGE.into()));

        // So it does if no galaxy has to support it.
        catalogue.modules[0].portable = true;
        let both = catalogue.resolve(&build).unwrap().requirements;
        assert!(both.requires.contains(&cards.into()));
        assert!(!both.optional.contains_key(&LOUNGE.into()));
    }

    #[test]
    fn a_pick_is_required_unless_it_says_otherwise() {
        let old = json!({ "id": "sg.server.script.lounge.v1", "options": {} });
        let mut chosen: ChosenModule = serde_json::from_value(old.clone()).unwrap();
        assert!(!chosen.optional);
        assert_eq!(serde_json::to_value(&chosen).unwrap(), old);
        chosen.optional = true;
        assert_eq!(serde_json::to_value(&chosen).unwrap()["optional"], true);
    }

    #[test]
    fn only_what_is_offered_can_be_picked_and_only_once() {
        let pick = |scene: &str, modules: &[&str]| {
            let modules = modules.iter().map(|id| ChosenModule {
                id: (*id).into(),
                optional: false,
                options: BTreeMap::new(),
            });
            catalogue().check(&SpaceBuild {
                scene: scene.into(),
                modules: modules.collect(),
            })
        };
        pick("cantina", &[]).unwrap();
        pick("cantina", &["sg.server.script.lounge.v1"]).unwrap();
        assert!(pick("palace", &[]).is_err());
        assert!(pick("cantina", &["sg.server.script.cards.v1"]).is_err());
        assert!(pick("cantina", &["sg.server.script.none.v1"]).is_err());
        assert!(pick(
            "cantina",
            &["sg.server.script.lounge.v1", "sg.server.script.lounge.v1"]
        )
        .is_err());
    }
}
