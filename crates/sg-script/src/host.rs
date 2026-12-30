//! What scripts can do to the Shared Space that runs them.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use sg_runner::{AgreedEffect, Call, CatalogSnapshot, Effect, ShadowPatch, Snapshot};

use crate::value::Value;

/// Where something is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Place {
    pub cell: u32,
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub yaw: f32,
    /// The quaternion x, y, z and w of something that is turned by more than its yaw, which then only
    /// follows from this.
    pub rotation: Option<[f32; 4]>,
}

/// Where a ship is and how it moves.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlightPlace {
    pub place: Place,
    /// Metres per second along the axes of the scene.
    pub velocity: [f32; 3],
    /// From -1 to 1.
    pub throttle: f32,
}

/// The ship of a visitor.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Flight {
    pub at: FlightPlace,
    /// Empty until the visitor's galaxy has said it, as are the others.
    pub template: String,
    pub asset_pack: String,
    pub ship_name: String,
}

/// A shot as it looks. Nothing follows from it.
#[derive(Clone, Debug, PartialEq)]
pub struct Shot {
    pub shooter: Subject,
    pub target: Option<Subject>,
    pub weapon: String,
    pub mount: u32,
    pub origin: [f32; 3],
    pub direction: [f32; 3],
    /// The visitors to show it to, or everyone who flies.
    pub audience: Option<Vec<u64>>,
}

/// Who a visitor is. It does not change during a visit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisitorInfo {
    pub visit_id: u64,
    pub name: String,
    pub galaxy: String,
    /// Identifies the character within its galaxy, over all its visits.
    pub character: String,
    pub title: String,
    /// Watches, and takes no part in what the scripts run.
    pub is_spectator: bool,
    /// The Capabilities and Script Modules that the visitor's galaxy brings to this space.
    pub supports: BTreeSet<String>,
}

/// What a visitor is doing right now.
#[derive(Clone, Debug, PartialEq)]
pub struct Presence {
    pub place: Place,
    /// As in "sitting".
    pub posture: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowKind {
    Message,
    List,
    Input,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    pub kind: WindowKind,
    pub title: String,
    pub prompt: String,
    /// The rows of a [`WindowKind::List`].
    pub items: Vec<String>,
    /// Characters that a [`WindowKind::Input`] takes.
    pub max_length: u32,
    pub ok: String,
    /// No such button if empty.
    pub cancel: String,
}

/// A visitor's answer to a [`Window`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowAnswer {
    pub visit_id: u64,
    pub window_id: u32,
    pub confirmed: bool,
    /// Counted from 0.
    pub row: Option<u32>,
    pub text: String,
}

/// An object to put into the scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Spawn {
    pub template: String,
    /// The asset pack of `template`, or empty for the classic one.
    pub asset_pack: String,
    pub name: String,
    /// What using the object is called. Empty if visitors cannot use it.
    pub use_label: String,
    /// How far away a visitor can use the object, in metres, if not as far as usual.
    pub use_range: Option<f32>,
    pub place: Place,
}

/// What to change about an object. `None` leaves something as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Change {
    pub template: Option<String>,
    /// The asset pack of the template, or empty for the classic one.
    pub asset_pack: Option<String>,
    pub name: Option<String>,
    /// Empty if visitors cannot use the object any more.
    pub use_label: Option<String>,
    pub use_range: Option<f32>,
}

/// An object that is part of the scene before any script runs. It belongs to every package.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Placed {
    pub id: u64,
    /// What the scene calls it.
    pub key: Option<String>,
    pub template: String,
    pub name: String,
    /// How far away a visitor can use it, in metres, if not as far as usual.
    pub use_range: Option<f32>,
    pub place: Place,
    /// What the scene says about it, for scripts to read.
    pub data: Value,
    pub scripts: Vec<PlacedScript>,
}

/// What a scene is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SceneKind {
    /// Visitors stay inside its buildings.
    #[default]
    Indoor,
    Outdoor,
    /// Visitors fly through it.
    Space,
}

/// What does not change about a scene.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SceneInfo {
    pub kind: SceneKind,
    /// Where visitors arrive.
    pub spawn: Place,
    /// The lowest and the highest x and z of where visitors can go. `None` if that is not known.
    pub area: Option<([f32; 2], [f32; 2])>,
    /// The lowest and the highest y, if there is such a limit.
    pub height: Option<(f32, f32)>,
}

/// A script that the scene attaches to an object.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlacedScript {
    pub package: String,
    pub script: String,
    pub args: Value,
}

/// Who performs a [`Performance`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Performer {
    /// Nobody. A sound plays for each listener alone.
    #[default]
    Nobody,
    Visitor(u64),
    Object(u64),
    Place(Place),
}

/// Something that happens once and leaves nothing behind.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Performance {
    pub performer: Performer,
    pub animation: String,
    pub sound: String,
    pub effect: String,
    pub speech: String,
    /// The visitors to show it to, or everyone who is near enough.
    pub audience: Option<Vec<u64>>,
}

/// A visitor or an object, as something that a game is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Subject {
    Visitor(u64),
    Object(u64),
}

/// A rule that the galaxies of visitors apply by themselves to what the unsaved doubles do. It holds
/// for the commands it names and those of its kinds, or for everything if it says neither.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rule {
    /// One that ends in `*` stands for every name that begins so.
    pub commands: Vec<String>,
    pub tags: Vec<String>,
    pub block: bool,
    /// Kinds of outcome that the galaxy holds back, such as "damage".
    pub suppress: Vec<String>,
    pub suppress_fly_text: bool,
    pub numbers: Vec<NumberRule>,
    /// Tells the player why it is blocked, if not empty.
    pub notice: String,
}

/// Changes a number that a galaxy's mechanics use.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NumberRule {
    pub name: String,
    pub number: f32,
    /// Used instead of the galaxy's own number, which is otherwise multiplied by it.
    pub replaces: bool,
}

/// Rules that are set up together.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Rules {
    /// The visitor they are for, or everyone.
    pub visitor: Option<u64>,
    /// Only for visitors who have one of these modules, if the package is not for everyone.
    pub modules: Option<BTreeSet<String>>,
    pub rules: Vec<Rule>,
}

/// Something to ask of a visitor's galaxy.
#[derive(Clone, Debug, PartialEq)]
pub enum OriginRequest {
    /// Does something with the unsaved double.
    Call {
        operation: String,
        args: serde_json::Value,
        target: Option<Subject>,
    },
    /// Reads a row of a table that the galaxy runs with.
    Lookup { table: String, row: String },
}

/// What came of an [`OriginRequest`].
#[derive(Clone, Debug, PartialEq)]
pub struct OriginReply {
    pub visit_id: u64,
    pub call_id: u64,
    pub result: Result<Value, String>,
}

/// What to show of an attribute from now on.
#[derive(Clone, Debug, PartialEq)]
pub struct Attribute {
    pub name: String,
    /// The current number, and the maximum if that changes. `None` to show it no longer.
    pub shown: Option<(f32, Option<f32>)>,
    /// What players read in place of the name, if that changes.
    pub label: Option<String>,
}

/// A buff or another condition to show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub name: String,
    /// False to end it.
    pub active: bool,
    pub label: String,
    pub effect: String,
    /// 0 until it is ended.
    pub seconds: f32,
}

/// Something that one does, perhaps to another, as it looks. Whatever is empty is left out.
#[derive(Clone, Debug, PartialEq)]
pub struct Action {
    pub actor: Subject,
    pub target: Option<Subject>,
    pub animation: String,
    pub reaction: String,
    /// Travels from the actor to the target.
    pub travel_effect: String,
    pub effect: String,
    /// The visitors to show it to, or everyone who is near enough.
    pub audience: Option<Vec<u64>>,
}

/// Why the Shared Space did not do what a script asked for.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    /// It is about a visitor who has left. Scripts hear of that a moment later than it happens, so
    /// this is no mistake of theirs. What only shows something then returns false or nil.
    #[error("the visitor is gone")]
    Gone,
    /// What is wrong, for the script's author. It is raised as an error.
    #[error("{0}")]
    Refused(String),
}

impl From<String> for HostError {
    fn from(message: String) -> Self {
        Self::Refused(message)
    }
}

impl From<&str> for HostError {
    fn from(message: &str) -> Self {
        Self::Refused(message.to_owned())
    }
}

const NO_RUNNERS: &str = "the space has no Origin Runners";

/// The Shared Space, as seen by its scripts. An `Err` says what is wrong, for the script's author.
///
/// `package` is the package that asks. It owns the objects that it creates.
pub trait Host {
    /// What time it is for timers and limits. It never goes back.
    fn now(&self) -> Instant {
        Instant::now()
    }

    /// Seconds since 1970, by the clock on the wall.
    fn unix_time(&self) -> f64 {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        now.map_or(0.0, |now| now.as_secs_f64())
    }

    /// What `math.random` starts from, so that it goes the same way each time. `None` for a
    /// different one each time.
    fn random_seed(&self) -> Option<i32> {
        None
    }

    /// `None` for a visitor who is gone.
    fn presence(&self, visit_id: u64) -> Option<Presence>;

    /// How a visitor flies. `None` for one who is gone or does not.
    fn flight(&self, visit_id: u64) -> Option<Flight>;
    /// Puts a visitor's ship somewhere.
    fn place_flight(&self, visit_id: u64, to: FlightPlace) -> Result<(), HostError>;
    fn show_shot(&self, shot: Shot) -> Result<(), HostError>;

    /// Opens a window and returns its id, which is unique for the visitor.
    fn open_window(&self, visit_id: u64, window: Window) -> Result<u32, HostError>;
    /// Closes a window, if it is still open.
    fn close_window(&self, visit_id: u64, window_id: u32);

    /// The objects that the scene starts with.
    fn placed(&self) -> Vec<Placed>;
    fn scene(&self) -> SceneInfo;
    /// The height of the ground outdoors. `None` where there is none or visitors may not go.
    fn ground(&self, x: f32, z: f32) -> Option<f32>;
    /// The height of the floor in a cell, or of the ground in cell 0. `None` where nobody can stand.
    fn floor(&self, cell: u32, x: f32, z: f32) -> Option<f32>;
    /// The height of the water outdoors. `None` where the ground is dry.
    fn water(&self, x: f32, z: f32) -> Option<f32>;
    /// Metres between two places. `None` if there is no saying, as between separate interiors.
    fn distance(&self, from: Place, to: Place) -> Option<f32>;

    fn spawn(&self, package: &str, spawn: Spawn) -> Result<u64, HostError>;
    fn change_object(&self, package: &str, id: u64, change: Change) -> Result<(), HostError>;
    /// Moves an object at `speed` metres per second, or at once if it is 0.
    fn move_object(
        &self,
        package: &str,
        id: u64,
        place: Place,
        speed: f32,
    ) -> Result<(), HostError>;
    fn remove_object(&self, package: &str, id: u64);
    fn perform(&self, package: &str, performance: Performance) -> Result<(), HostError>;
    /// Shows text that nobody says to the given visitors, or to everyone.
    fn tell(&self, audience: Option<Vec<u64>>, text: String) -> Result<(), HostError>;

    /// Sets rules up, and returns the id for [`Self::remove_rules`].
    fn add_rules(&self, package: &str, rules: Rules) -> Result<u64, HostError>;
    fn remove_rules(&self, id: u64);
    /// Asks a visitor's galaxy for something. The answer comes to
    /// [`Runtime::reply`](crate::Runtime::reply) with the returned id.
    fn ask_origin(
        &self,
        package: &str,
        visit_id: u64,
        request: OriginRequest,
    ) -> Result<u64, HostError>;
    /// Nobody waits for the answer to a request any more.
    fn forget_request(&self, call_id: u64);

    /// Shows an attribute to everyone, for as long as the subject is there.
    fn show_attribute(&self, subject: Subject, attribute: Attribute) -> Result<(), HostError>;
    fn show_state(&self, subject: Subject, state: State) -> Result<(), HostError>;
    /// Lets text float up, in a color as in 0xRRGGBB.
    fn show_fly_text(
        &self,
        subject: Subject,
        text: String,
        color: u32,
        audience: Option<Vec<u64>>,
    ) -> Result<(), HostError>;
    fn show_action(&self, action: Action) -> Result<(), HostError>;

    /// The pinned Catalogs of every Origin Galaxy that the space has to do with: those with a Runner,
    /// and those of visitors' clients. An error, such as a Runner with another Catalog, keeps the space
    /// from starting.
    fn catalogs(&self) -> Result<Vec<Arc<CatalogSnapshot>>, String> {
        Ok(Vec::new())
    }

    /// The Origin Galaxies that have a Runner here.
    fn runners(&self) -> Vec<String> {
        Vec::new()
    }

    /// Has a Runner run something, and returns the id of the transaction. The proposal comes to
    /// [`Runtime::proposed`](crate::Runtime::proposed).
    fn invoke(
        &self,
        _origin: &str,
        _actor: sg_runner::Subject,
        _call: Call,
    ) -> Result<u64, HostError> {
        Err(NO_RUNNERS.into())
    }

    /// What each effect of a transaction would do, in their order, such as by how much an attribute would
    /// really change. It leaves no trace in the space.
    fn prepare(
        &self,
        _origin: &str,
        _tx_id: u64,
        _effects: &[AgreedEffect],
    ) -> Result<Vec<Effect>, HostError> {
        Err(NO_RUNNERS.into())
    }

    /// Applies the outcome of a transaction to the space, all of it or, with an error, none. `prepared` is
    /// what [`Self::prepare`] said that each effect would do, and what Runners are about to be told. If the
    /// space has changed since, so that they would do anything else, that is an error as well.
    fn commit(
        &self,
        _origin: &str,
        _tx_id: u64,
        _effects: Vec<AgreedEffect>,
        _prepared: &[Effect],
    ) -> Result<(), HostError> {
        Err(NO_RUNNERS.into())
    }

    /// Tells the Runner of a transaction what the space has applied of it.
    fn commit_delta(
        &self,
        _origin: &str,
        _tx_id: u64,
        _applied: Vec<Effect>,
    ) -> Result<(), HostError> {
        Err(NO_RUNNERS.into())
    }

    /// Has a Runner undo a transaction, if it is still open.
    fn abort(&self, _origin: &str, _tx_id: u64, _reason: &str) {}

    /// Changes the shadows of a Runner, without running any trigger of its scripts.
    fn sync_shadow(&self, _origin: &str, _patches: Vec<ShadowPatch>) -> Result<(), HostError> {
        Err(NO_RUNNERS.into())
    }

    /// Whether a transaction of a Runner is open. Its shadows cannot be told anew until that is over.
    fn is_busy(&self, _origin: &str) -> bool {
        false
    }

    /// The shadows of a Runner are not what the space has any more. Nothing that waits for it is sent until
    /// [`Self::reset_shadow`], also not once the open transaction ends.
    fn freeze_shadow(&self, _origin: &str) {}

    /// Has a Runner forget all its shadows, and says what they are from now on. Nothing runs there until
    /// [`Self::release_shadow`], and [`Self::sync_shadow`] still changes them before that.
    fn reset_shadow(&self, _origin: &str, _patches: Vec<ShadowPatch>) -> Result<(), HostError> {
        Err(NO_RUNNERS.into())
    }

    /// The shadows of a Runner are complete after [`Self::reset_shadow`], with all that scripts have put
    /// back. What waits for it can run.
    fn release_shadow(&self, _origin: &str) {}

    /// What is known of a visitor's character, for the shadow of it to begin with.
    fn snapshot(&self, _visit_id: u64) -> Option<Snapshot> {
        None
    }

    /// What tells a visitor's client apart from others of its galaxy, in what it can be shown.
    fn client_class(&self, _visit_id: u64) -> Vec<String> {
        Vec::new()
    }

    /// Whether a visitor's client is known to have what it takes to show an effect as it is.
    fn can_show(&self, _visit_id: u64, _effect: &Effect) -> bool {
        false
    }

    /// The buffs of Runners in the space, each with the Origin Galaxy of its Runner and for as long as it
    /// still lasts.
    fn lasting(&self) -> Vec<(String, Effect)> {
        Vec::new()
    }

    /// Those of [`Self::lasting`] of which nobody has said how this visitor, who came later, sees them.
    fn unpresented(&self, _visit_id: u64) -> Vec<(String, Effect)> {
        Vec::new()
    }

    /// Shows a visitor one of [`Self::unpresented`] as `view`, or nothing of it.
    fn present(
        &self,
        _visit_id: u64,
        _effect: &Effect,
        _view: Option<&Effect>,
    ) -> Result<(), HostError> {
        Err(NO_RUNNERS.into())
    }

    /// Something that the package's author or the Shared Space's creator should know. `package` is
    /// `space` if it is about no package in particular.
    fn log(&self, package: &str, message: &str);

    /// Logs that something went wrong in a package, such as an error that no script caught.
    fn report(&self, package: &str, message: &str) {
        self.log(package, message);
    }
}
