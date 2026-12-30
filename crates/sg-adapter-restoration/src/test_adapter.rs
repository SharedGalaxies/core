//! An Origin Galaxy without a game: a Shared Core client that keeps what each of its visitors is shown.
//!
//! [`TestAdapter`] speaks `sg-proto` over the same [`SharedCoreLink`] as the [`edge`](crate::edge)
//! adapter and gets clients their asset packs with [`PackStreaming`]. It sends no game message, so
//! end-to-end tests use it for the galaxies whose client protocol does not matter, beside the
//! simulated game clients of [`test_client`](crate::test_client). Everything in it goes by the names
//! that the Shared Core gives: visit ids, entity ids and cell numbers.
//!
//! Nothing happens but in [`TestAdapter::run`], which tests call until they see what they wait for.
//! A [`RunningAdapter`] calls it by itself.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::entry::{EntryPlan, ExitReason, ReturnAction};
use sg_modules::{
    AssetPackId, SYS_ASSETS_STREAM_V1, SYS_DOUBLE_HOOKS_V1, SYS_EVENTS_V1, SYS_FLIGHT_V1,
    SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_proto::{
    ActionShown, AssetPackClaim, CharacterShell, ClientSupport, CommandIntent, DisplayFrame,
    EmoteAction, ErrorResponse, FlightFrame, FlightIntent, FlightPose, FlightState, GalaxyEvent,
    HookFrame, ModerationAction, ModerationCommand, ModuleFrame, MoveCorrection, OriginCall,
    OriginRule, OriginTrigger, Payload, Posture, PostureChange, Rotation, SceneDescriptor,
    SceneEntity, SceneEntityUsed, SceneFrame, ScenePerformance, ShipLook, ShotIntent, ShotShown,
    SpaceNotification, SpatialChat, StateShown, SuiOpen, SuiResponse, TableLookup, Transform,
    Vector3, Visitor,
};
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::{sleep, timeout_at, Instant};

use crate::hooks::{self, Answer, Calls, JsonObject, Questions, Verdict};
use crate::link::{
    installed_client_support, require_supported, EnteredVisit, EntryAdmission, LinkError,
    LinkEvent, SharedCoreLink, Standing,
};
use crate::movement::{CorrectionVerdict, MoveTracker};
use crate::presentation::{PresentedCharacter, PresentedObject, PresentedTemplate, Presenter};
use crate::ship::Ship;
use crate::streaming::{AssetStreamingConfig, ClientPacks, MountRequest, PackStreaming, Step};
use crate::test_client::Place;

/// How long [`TestAdapter::run`] takes in one go while the adapter waits for something.
const FRAME: Duration = Duration::from_millis(2);
/// How long anything may take that a test waits for.
const PATIENCE: Duration = Duration::from_secs(5);

/// Someone or something in a Shared Space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Subject {
    /// By visit id.
    Visitor(u64),
    /// By entity id.
    Object(u64),
}

impl Subject {
    /// Who or what a frame is about, which leaves the other id at 0.
    fn of(visit_id: u64, entity_id: u64) -> Option<Self> {
        match (visit_id, entity_id) {
            (0, 0) => None,
            (visit_id, 0) => Some(Self::Visitor(visit_id)),
            (_, entity_id) => Some(Self::Object(entity_id)),
        }
    }

    /// The visit id and the entity id for a frame.
    fn ids(subject: Option<Self>) -> (u64, u64) {
        match subject {
            None => (0, 0),
            Some(Self::Visitor(visit_id)) => (visit_id, 0),
            Some(Self::Object(entity_id)) => (0, entity_id),
        }
    }
}

/// Something that a visitor does.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// The visitor walked on, and may have to go back.
    Move {
        place: Place,
        speed: f32,
    },
    /// The ship that the visitor flies is somewhere else, or turned otherwise.
    Fly {
        /// Of the last [`ShownShip`] in [`View::ship_placements`].
        placement: u32,
        pose: FlightPose,
    },
    Fire {
        weapon: String,
        mount: u32,
        origin: Vector3,
        direction: Vector3,
        target: Option<Subject>,
        data: JsonObject,
    },
    Say(String),
    Emote {
        emote: String,
        /// The visit that it is meant for.
        target: Option<u64>,
    },
    TakePosture(Posture),
    AnswerWindow(SuiResponse),
    /// Uses the object with this entity id.
    Use(u64),
    GalaxyEvent {
        name: String,
        data: JsonObject,
    },
    /// The [`Verdict`] comes under the `hook_id`. A command that the rules of the space block goes no
    /// further, as in a galaxy.
    Command {
        hook_id: u64,
        command: String,
        tags: Vec<String>,
        target: Option<Subject>,
        args: JsonObject,
    },
    Trigger {
        /// 0 if it has happened already, and nobody waits for a [`Verdict`].
        hook_id: u64,
        name: String,
        data: JsonObject,
    },
    /// What came of one of the [`View::calls`] or [`View::lookups`].
    Answer {
        call_id: u64,
        answer: Answer,
    },
    Leave,
}

/// Another visitor, as one visitor's client shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Other {
    pub shell: CharacterShell,
    /// How the client draws it.
    pub looks: PresentedCharacter,
    pub place: Place,
    pub speed: f32,
    pub posture: Posture,
    /// What it flies.
    pub ship: Option<ShownShip>,
    /// What its galaxy says that the ship is.
    ship_look: Option<ShipLook>,
}

/// A ship, as one visitor's client shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownShip {
    pub looks: PresentedObject,
    pub pose: FlightPose,
    /// How often the Shared Space has put the visitor's own ship somewhere, and how fast that may fly.
    pub placement: u32,
    pub top_speed: f32,
}

/// An object of a Shared Space, as one visitor's client shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownObject {
    pub entity: SceneEntity,
    /// `None` if the client does not have it, and shows nothing.
    pub looks: Option<PresentedObject>,
    pub place: Place,
}

/// The world that a client loads for a scene that brings its own.
#[derive(Clone, Debug, PartialEq)]
pub struct ShownWorld {
    /// Path of the terrain file.
    pub terrain: String,
    pub clock_seconds: u32,
    /// In the order of the scene.
    pub buildings: Vec<PresentedTemplate>,
}

/// What one visitor is shown, and what its galaxy is asked about it. What was said and done remains here
/// after the visitor went home, and begins anew with its next visit.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub visit_id: u64,
    pub space_id: String,
    /// Whether the visitor has everything that it needs to be in the space, and is there.
    pub is_there: bool,
    pub standing: Standing,
    pub world: Option<ShownWorld>,
    /// Where the visitor is, as far as its own client knows.
    pub place: Place,
    pub corrections: Vec<Place>,
    /// Everybody else in the space, by visit id.
    pub others: BTreeMap<u64, Other>,
    /// By entity id.
    pub objects: BTreeMap<u64, ShownObject>,
    /// Who said something, and what.
    pub chat: Vec<(u64, String)>,
    /// Who did what, and for whom.
    pub emotes: Vec<(u64, Option<u64>, String)>,
    pub windows: BTreeMap<u32, SuiOpen>,
    pub performances: Vec<ScenePerformance>,
    pub notices: Vec<String>,
    /// The current number and the maximum.
    pub attributes: BTreeMap<Subject, BTreeMap<String, (f32, f32)>>,
    /// Those that have begun and not ended.
    pub states: BTreeMap<Subject, BTreeMap<String, StateShown>>,
    /// Whom text floated up from, the text and its color.
    pub fly_texts: Vec<(Subject, String, u32)>,
    pub actions: Vec<ActionShown>,
    pub shots: Vec<ShotShown>,
    /// What the visitor flies.
    pub ship: Option<ShownShip>,
    /// Where the visitor's ship was put, the arrival first.
    pub ship_placements: Vec<ShownShip>,
    /// What the space tells the visitor's galaxy.
    pub notifications: Vec<SpaceNotification>,
    pub rules: Vec<OriginRule>,
    /// Commands that the rules blocked, which nobody was asked about.
    pub blocked: Vec<String>,
    pub verdicts: Vec<Verdict>,
    pub calls: Vec<OriginCall>,
    pub lookups: Vec<TableLookup>,
}

impl View {
    /// The visit id of somebody else by the name that the client shows.
    pub fn named(&self, name: &str) -> Option<(u64, &Other)> {
        let mut others = self.others.iter();
        let (visit_id, other) = others.find(|(_, other)| other.looks.display_name == name)?;
        Some((*visit_id, other))
    }

    /// The entity id of an object that the client shows under a name.
    pub fn thing(&self, name: &str) -> Option<(u64, &ShownObject)> {
        let mut objects = self.objects.iter();
        let (id, object) = objects.find(|(_, object)| {
            object
                .looks
                .as_ref()
                .is_some_and(|looks| looks.name == name)
        })?;
        Some((*id, object))
    }

    /// Whether the client shows somebody or something.
    fn shows(&self, subject: Subject) -> bool {
        match subject {
            Subject::Visitor(id) => id == self.visit_id || self.others.contains_key(&id),
            Subject::Object(id) => {
                let object = self.objects.get(&id);
                object.is_some_and(|object| object.looks.is_some())
            }
        }
    }

    fn meet(&mut self, visitor: &Visitor, presenter: &Presenter) {
        let shell = visitor.character_shell.clone().unwrap_or_default();
        let known = self.others.remove(&visitor.visit_id);
        let (ship, ship_look) = known.map_or((None, None), |known| (known.ship, known.ship_look));
        let other = Other {
            looks: presenter.present(&shell),
            shell,
            place: place_of(&visitor.transform.unwrap_or_default()),
            speed: 0.0,
            posture: known_posture(visitor.posture),
            ship,
            ship_look,
        };
        self.others.insert(visitor.visit_id, other);
    }

    fn show_object(&mut self, entity: &SceneEntity, presenter: &Presenter) {
        let object = ShownObject {
            entity: entity.clone(),
            looks: presenter.present_object(entity),
            place: place_of(&entity.transform.unwrap_or_default()),
        };
        self.objects.insert(entity.entity_id, object);
    }

    fn forget(&mut self, subject: Subject) {
        match subject {
            Subject::Visitor(id) => _ = self.others.remove(&id),
            Subject::Object(id) => _ = self.objects.remove(&id),
        }
        self.attributes.remove(&subject);
        self.states.remove(&subject);
    }

    /// The client goes back to its own world.
    fn go_home(&mut self) {
        self.is_there = false;
        self.world = None;
        self.others.clear();
        self.objects.clear();
        self.windows.clear();
        self.attributes.clear();
        self.states.clear();
        self.rules.clear();
        self.ship = None;
    }
}

/// A turn on the way of a visitor, in the order in which its game client would hear of it.
#[derive(Clone, Debug, PartialEq)]
pub enum Turn {
    /// The client has to mount asset packs, which [`TestAdapter::assets_ready`] or
    /// [`TestAdapter::assets_failed`] answers.
    Prepare(MountRequest),
    /// The visitor is in the space, and waits for [`TestAdapter::ready`].
    Arrived,
    Returned(ReturnAction),
    /// The client does not need these packs any more.
    Unmount(Vec<String>),
}

#[derive(Clone, Debug)]
pub struct TestAdapterConfig {
    pub shared_core: AdapterClientConfig,
    /// Presents everything the galaxy's own clients have. The adapter limits it to the asset
    /// packs that the Shared Core says the space admits.
    pub presenter: Presenter,
    /// How long a visitor may take from entering until [`TestAdapter::ready`].
    pub prepare_timeout: Duration,
    pub asset_streaming: AssetStreamingConfig,
}

impl TestAdapterConfig {
    /// A galaxy whose clients have the classic files.
    pub fn classic(shared_core: AdapterClientConfig) -> Self {
        Self {
            shared_core,
            presenter: Presenter::classic(),
            prepare_timeout: Duration::from_secs(30),
            asset_streaming: AssetStreamingConfig::default(),
        }
    }
}

/// A character whose client has not loaded the space.
struct Loading {
    until: Instant,
    client: ClientSupport,
    ship: Ship,
    /// The asset packs that the client mounted, for the Shared Core to know.
    acquired: Vec<AssetPackClaim>,
}

/// A visitor that the Shared Core let in.
struct Visit {
    character: String,
    entered: EnteredVisit,
    presenter: Presenter,
    moves: MoveTracker,
    helm: Option<Helm>,
}

/// The seat of a visitor who flies.
struct Helm {
    /// What the Shared Core is told that the ship is.
    look: ShipLook,
    /// Whether it was told, unless it did not take in the flight that said so.
    told_ship: bool,
    last_move: u64,
    last_shot: u64,
}

/// See the [module](self).
pub struct TestAdapter {
    link: SharedCoreLink,
    streaming: PackStreaming,
    installed: Presenter,
    prepare_timeout: Duration,
    loading: BTreeMap<String, Loading>,
    /// By visit id.
    visits: BTreeMap<u64, Visit>,
    /// By character.
    views: BTreeMap<String, View>,
    /// With the character and the visit in which it did that.
    actions: Vec<(String, Option<u64>, Action)>,
    calls: Calls,
    questions: Questions,
    refusals: Vec<(String, ErrorResponse)>,
    turns: Vec<(String, Turn)>,
}

impl TestAdapter {
    /// Fails if `config` declares support for what neither this adapter nor its streaming implements.
    pub async fn connect(mut config: TestAdapterConfig) -> Result<Self, LinkError> {
        let mut supported = vec![
            SYS_SPATIAL_V1,
            SYS_SCENE_V1,
            SYS_EVENTS_V1,
            SYS_WORLD_V1,
            SYS_DOUBLE_HOOKS_V1,
            SYS_GAMEPLAY_DISPLAY_V1,
            SYS_FLIGHT_V1,
        ];
        if config.asset_streaming.enabled {
            supported.push(SYS_ASSETS_STREAM_V1);
        }
        require_supported(&mut config.shared_core, &supported)?;
        let presenter = config.presenter;
        let manifests = config.asset_streaming.preverified_manifests.clone();
        let streaming =
            PackStreaming::new(config.asset_streaming, &mut config.shared_core, &presenter);
        let client = installed_client_support(&config.shared_core, &presenter, &manifests);
        let galaxy = config.shared_core.origin_galaxy_id.clone();
        let installed = presenter.clone().for_galaxy(&galaxy);
        let link = SharedCoreLink::connect(config.shared_core, presenter.catalog()).await?;
        Ok(Self {
            link: link.with_default_client(client),
            streaming: streaming.expect("a way to fetch manifests"),
            installed,
            prepare_timeout: config.prepare_timeout,
            loading: BTreeMap::new(),
            visits: BTreeMap::new(),
            views: BTreeMap::new(),
            actions: Vec::new(),
            calls: Calls::default(),
            questions: Questions::default(),
            refusals: Vec::new(),
            turns: Vec::new(),
        })
    }

    /// What a visitor is and was shown.
    pub fn view(&self, character: &str) -> View {
        self.views.get(character).cloned().unwrap_or_default()
    }

    /// Whether a character is in a Shared Space, whose objects and visitors its client knows.
    pub fn is_there(&self, character: &str) -> bool {
        self.views.get(character).is_some_and(|view| view.is_there)
    }

    pub fn visit_of(&self, character: &str) -> Option<u64> {
        self.link.visit_of(character)
    }

    /// What a client supports whose admission does not say.
    pub fn default_client(&self) -> &ClientSupport {
        self.link.default_client()
    }

    /// Characters that began entering and have not returned.
    pub fn active_entries(&self) -> usize {
        self.link.active_count()
    }

    /// Everything that happened on the way of the visitors, by character.
    pub fn turns(&self) -> &[(String, Turn)] {
        &self.turns
    }

    /// The characters that went home, in order.
    pub fn returned(&self) -> Vec<&ReturnAction> {
        let turns = self.turns.iter();
        let returned = turns.filter_map(|(_, turn)| match turn {
            Turn::Returned(action) => Some(action),
            _ => None,
        });
        returned.collect()
    }

    /// Takes what the Shared Core refused to do, with the character that asked for it.
    pub fn take_refusals(&mut self) -> Vec<(String, ErrorResponse)> {
        std::mem::take(&mut self.refusals)
    }

    /// Sends a character on its way into a Shared Space.
    pub async fn enter(&mut self, admission: &EntryAdmission) -> Result<EntryPlan, LinkError> {
        // Whoever left has to be gone from the Shared Core before someone else can take the place.
        self.link.flush_leaving().await;
        let plan = self.link.begin_entry(admission, true).await?;
        let character = &admission.canonical_character_id;
        let client = admission.client.as_ref();
        let loading = Loading {
            until: Instant::now() + self.prepare_timeout,
            client: client.unwrap_or(self.link.default_client()).clone(),
            ship: admission.ship.clone().unwrap_or_default(),
            acquired: Vec::new(),
        };
        self.loading.insert(character.clone(), loading);
        if let Err(error) = self.link.request_entry(character).await {
            self.reject(character, error.to_string());
            return Err(error);
        }
        Ok(plan)
    }

    /// Has a character enter whose client lacks nothing, and waits until it can be seen. Returns its
    /// visit id.
    pub async fn visit(&mut self, admission: EntryAdmission) -> u64 {
        let character = &admission.canonical_character_id;
        self.enter(&admission).await.expect("to be let in");
        let deadline = Instant::now() + PATIENCE;
        while !self.is_there(character) {
            let turns = &self.turns;
            assert!(
                Instant::now() < deadline,
                "{character} does not arrive: {turns:?}"
            );
            self.run(FRAME).await;
        }
        assert!(self.ready(character).await);
        self.view(character).visit_id
    }

    /// Reports that a visitor's client has loaded the space. The Shared Core then announces the visitor
    /// to others. What the visitor does before that goes no further. Returns whether it is there.
    pub async fn ready(&mut self, character: &str) -> bool {
        if !self.is_there(character) {
            return false;
        }
        let visit_id = self.view(character).visit_id;
        if let Some(loaded) = self.loading.remove(character) {
            if let Err(error) = self.link.visit_ready(visit_id, loaded.acquired).await {
                self.reject(character, error.to_string());
                self.link.flush_leaving().await;
                return false;
            }
        }
        true
    }

    /// Reports that a client mounted these packs of a [`Turn::Prepare`]. Returns whether that is still
    /// waited for.
    pub fn assets_ready(&mut self, character: &str, id: u64, mounted: &[String]) -> bool {
        let step = self.streaming.mounted(character, id, mounted);
        self.go_on(character, step)
    }

    /// Reports that a client could not mount the packs of a [`Turn::Prepare`]. Returns whether that is
    /// still waited for.
    pub fn assets_failed(&mut self, character: &str, id: u64, reason: &str) -> bool {
        let step = self.streaming.failed(character, id, reason);
        self.go_on(character, step)
    }

    fn go_on(&mut self, character: &str, step: Option<Step>) -> bool {
        let goes_on = step.is_some();
        if let Some(step) = step {
            self.step(character, step);
        }
        goes_on
    }

    /// Brings a character home. Returns whether it was away.
    pub fn leave(&mut self, character: &str) -> bool {
        self.end(character, ExitReason::LeaveSpace)
    }

    /// Moderates a visitor on behalf of one who may be a moderator of the Shared Space.
    pub async fn moderate(
        &mut self,
        character: &str,
        action: ModerationAction,
        target_visit_id: u64,
        reason: &str,
    ) {
        let command = ModerationCommand {
            action: action.into(),
            target_visit_id,
            reason: reason.into(),
        };
        let visit_id = self
            .link
            .visit_of(character)
            .expect("a moderator who is there");
        self.link.send(visit_id, command).await;
    }

    /// Has a visitor do something in the next [`run`](Self::run), unless the visit is over by then.
    pub fn act(&mut self, character: &str, action: Action) {
        let visit_id = self.link.visit_of(character);
        self.actions.push((character.to_owned(), visit_id, action));
    }

    /// Sends a frame about any visit as it is, also about one that is over, which no action can be.
    pub async fn send(&mut self, visit_id: u64, payload: impl Into<Payload>) {
        self.link.send(visit_id, payload).await;
    }

    /// Passes on what visitors did, and takes in for `time` what the Shared Core says.
    pub async fn run(&mut self, time: Duration) {
        let deadline = Instant::now() + time;
        for (character, visit_id, action) in std::mem::take(&mut self.actions) {
            if self.link.visit_of(&character) == visit_id {
                self.pass_on(&character, action).await;
            }
        }
        let loading = self.loading.iter();
        let late = loading.filter(|(_, loading)| loading.until <= Instant::now());
        let late: Vec<String> = late.map(|(character, _)| character.clone()).collect();
        for character in late {
            let reason = "the client did not finish loading in time";
            self.reject(&character, reason.into());
        }
        self.link.flush_leaving().await;
        loop {
            // Neither loses anything if the other is first.
            let news = async {
                tokio::select! {
                    event = self.link.next_event() => Ok(event),
                    step = self.streaming.next() => Err(step),
                }
            };
            match timeout_at(deadline, news).await {
                Ok(Ok(event)) => self.apply(event).await,
                Ok(Err((character, step))) => self.step(&character, step),
                Err(_) => return,
            }
        }
    }

    async fn pass_on(&mut self, character: &str, action: Action) {
        let hook_id = match &action {
            Action::Command { hook_id, .. } | Action::Trigger { hook_id, .. } => Some(*hook_id),
            _ => None,
        };
        let hook_id = hook_id.filter(|hook_id| *hook_id != 0);
        let is_ready = self.is_there(character) && !self.loading.contains_key(character);
        let visit_id = self.link.visit_of(character);
        let visit = visit_id.and_then(|visit_id| self.visits.get_mut(&visit_id));
        let (Some(visit), Some(view)) = (visit, self.views.get_mut(character)) else {
            return;
        };
        let visit_id = view.visit_id;
        if action == Action::Leave {
            self.leave(character);
            return;
        }
        let asks = matches!(action, Action::Command { .. } | Action::Trigger { .. });
        if !is_ready || (asks && !visit.entered.takes_commands) {
            // The Shared Core never decides about it.
            view.verdicts.extend(hook_id.map(Verdict::refusal));
            return;
        }
        let payload = match action {
            Action::Move { place, speed } => {
                view.place = place;
                let [x, y, z] = place.position;
                let target = Transform {
                    cell_id: place.cell,
                    x,
                    y,
                    z,
                    yaw: place.yaw,
                };
                visit.moves.moved(target, speed).map(Payload::from)
            }
            Action::Fly { placement, pose } => {
                let ship = view.ship.as_mut();
                // Before the ship was where it was put, it does not matter where it was.
                let ship = ship.filter(|ship| ship.placement == placement);
                let (Some(helm), Some(ship)) = (&mut visit.helm, ship) else {
                    return;
                };
                ship.pose = pose;
                helm.last_move += 1;
                let is_told = std::mem::replace(&mut helm.told_ship, true);
                let intent = FlightIntent {
                    client_seq: helm.last_move,
                    placement,
                    pose: Some(pose),
                    ship: (!is_told).then(|| helm.look.clone()),
                };
                Some(FlightFrame::FlightIntent(intent).into())
            }
            Action::Fire {
                weapon,
                mount,
                origin,
                direction,
                target,
                data,
            } => {
                let Some(helm) = &mut visit.helm else {
                    return;
                };
                helm.last_shot += 1;
                let (target_visit_id, target_entity_id) = Subject::ids(target);
                let shot = ShotIntent {
                    shot_seq: helm.last_shot,
                    weapon,
                    mount,
                    origin: Some(origin),
                    direction: Some(direction),
                    target_visit_id,
                    target_entity_id,
                    data_json: json(data),
                };
                Some(FlightFrame::ShotIntent(shot).into())
            }
            Action::Say(text) => {
                let said = SpatialChat {
                    text,
                    ..Default::default()
                };
                Some(said.into())
            }
            Action::Emote { emote, target } => {
                let action = EmoteAction {
                    emote,
                    target_visit_id: target.unwrap_or_default(),
                    ..Default::default()
                };
                Some(action.into())
            }
            Action::TakePosture(posture) => {
                let change = PostureChange {
                    posture: posture.into(),
                    ..Default::default()
                };
                Some(change.into())
            }
            Action::AnswerWindow(answer) => {
                view.windows.remove(&answer.sui_id);
                Some(answer.into())
            }
            Action::Use(entity_id) => Some(SceneFrame::Used(SceneEntityUsed { entity_id }).into()),
            Action::GalaxyEvent { name, data } => {
                let data_json = json(data);
                Some(GalaxyEvent { name, data_json }.into())
            }
            Action::Command {
                hook_id,
                command,
                tags,
                target,
                args,
            } => {
                if hooks::blocking(&view.rules, &command, &tags).is_some() {
                    view.blocked.push(command);
                    return;
                }
                let (target_visit_id, target_entity_id) = Subject::ids(target);
                let intent = CommandIntent {
                    hook_id,
                    command,
                    command_tags: tags,
                    target_visit_id,
                    target_entity_id,
                    args_json: json(args),
                };
                Some(HookFrame::CommandIntent(intent).into())
            }
            Action::Trigger {
                hook_id,
                name,
                data,
            } => {
                let trigger = OriginTrigger {
                    hook_id,
                    name,
                    data_json: json(data),
                };
                Some(HookFrame::OriginTrigger(trigger).into())
            }
            Action::Answer { call_id, answer } => {
                let call_id = self.calls.close_for(call_id, visit_id);
                call_id.map(|call_id| hooks::reply(call_id, answer).into())
            }
            Action::Leave => unreachable!("they are gone"),
        };
        let Some(payload) = payload else {
            return;
        };
        let sent = self.link.send(visit_id, payload).await;
        if let (Some(hook_id), Some(frame)) = (hook_id, sent) {
            let now = std::time::Instant::now();
            self.questions.ask(frame, visit_id, hook_id, now);
        }
    }

    async fn apply(&mut self, event: LinkEvent) {
        match event {
            LinkEvent::Entered(entered) => self.entered(entered),
            LinkEvent::Returned(action) => {
                self.refusals.extend(self.link.take_entry_rejection());
                self.is_home(action);
                self.link.flush_leaving().await;
            }
            LinkEvent::CoreLost(actions) => {
                for action in actions {
                    self.is_home(action);
                }
            }
            LinkEvent::Frame { visit_id, payload } => match payload {
                Payload::MoveCorrection(correction) => self.correct(visit_id, &correction).await,
                Payload::MoveAck(ack) => {
                    let visit = self.visits.get_mut(&visit_id);
                    let next = visit.and_then(|visit| visit.moves.acknowledged(ack.seq));
                    if let Some(intent) = next {
                        self.link.send(visit_id, intent).await;
                    }
                }
                payload => self.frame(visit_id, payload),
            },
            LinkEvent::FenceReturned(fence) => {
                for (visit_id, visit) in &mut self.visits {
                    if let Some(intent) = visit.moves.fence_returned(fence) {
                        self.link.send(*visit_id, intent).await;
                    }
                }
            }
        }
    }

    /// Takes a visitor back after a rejected move, unless it has validly moved on since.
    async fn correct(&mut self, visit_id: u64, correction: &MoveCorrection) {
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return;
        };
        match visit.moves.corrected(correction.client_seq) {
            CorrectionVerdict::Apply => {
                let place = place_of(&correction.transform.unwrap_or_default());
                if let Some(view) = self.views.get_mut(&visit.character) {
                    view.place = place;
                    view.corrections.push(place);
                }
            }
            CorrectionVerdict::SendFence => visit.moves.hold(self.link.fence().await),
            CorrectionVerdict::Ignore => {}
        }
    }

    fn entered(&mut self, entered: EnteredVisit) {
        let character = entered.canonical_character_id.clone();
        let Some(loading) = self.loading.get(&character) else {
            return;
        };
        let (client, until) = (loading.client.clone(), loading.until);
        let presenter = self.installed.clone();
        let mut view = View {
            visit_id: entered.visit_id,
            space_id: entered.space_id.clone(),
            standing: entered.standing.clone(),
            place: place_of(&entered.transform),
            ..Default::default()
        };
        for visitor in &entered.visitors {
            view.meet(visitor, &presenter);
        }
        for entity in &entered.entities {
            view.show_object(entity, &presenter);
        }
        self.views.insert(character.clone(), view);
        let step = self.streaming.begin(&entered, client, until);
        let visit = Visit {
            character: character.clone(),
            presenter,
            moves: MoveTracker::new(),
            helm: None,
            entered,
        };
        self.visits.insert(visit.entered.visit_id, visit);
        self.step(&character, step);
    }

    fn step(&mut self, character: &str, step: Step) {
        match step {
            Step::Fetching => {}
            Step::Mount(request) => self.log(character, Turn::Prepare(request)),
            Step::Ready(packs) => {
                if let Err(reason) = self.arrive(character, packs) {
                    self.reject(character, reason);
                }
            }
            Step::Refused(reason) => self.reject(character, reason),
        }
    }

    /// Lets a visitor arrive whose client has all that it is going to get, or tells what it cannot do
    /// without.
    fn arrive(&mut self, character: &str, packs: ClientPacks) -> Result<(), String> {
        let visit_id = self.link.visit_of(character).unwrap_or_default();
        let (Some(visit), Some(view), Some(loading)) = (
            self.visits.get_mut(&visit_id),
            self.views.get_mut(character),
            self.loading.get_mut(character),
        ) else {
            return Ok(());
        };
        let ClientPacks {
            presenter,
            acquired,
        } = packs;
        let entered = &visit.entered;
        let scene = entered.scene_descriptor.as_ref();
        let world = scene.map(|scene| world_of(scene, &presenter, &loading.client));
        view.world = world.transpose()?.flatten();
        if entered.flight_speed > 0.0 {
            let look = loading.ship.look.clone();
            // The Shared Core does not know every ship of a galaxy. Others then see the common one too.
            let common = common_ship(&look.name);
            let mut looks = [look, common].into_iter();
            let known = looks.find_map(|look| Some((presenter.present_ship(&look)?, look)));
            let (looks, look) = known.ok_or("the game client has no ship that it could fly")?;
            let Transform { x, y, z, yaw, .. } = entered.transform;
            let turned = Rotation::from_angles(yaw, 0.0, 0.0);
            let ship = ShownShip {
                looks,
                pose: FlightPose::at_rest(Vector3::new(x, y, z), turned),
                placement: 0,
                top_speed: entered.flight_speed,
            };
            view.ship_placements.push(ship.clone());
            view.ship = Some(ship);
            visit.helm = Some(Helm {
                look,
                told_ship: false,
                last_move: 0,
                last_shot: 0,
            });
        }
        for other in view.others.values_mut() {
            other.looks = presenter.present(&other.shell);
        }
        for object in view.objects.values_mut() {
            object.looks = presenter.present_object(&object.entity);
        }
        // The Shared Core spoke of what the client had before it mounted anything.
        let has = |id: &String| acquired.iter().any(|pack| pack.pack_id == *id);
        view.standing.missing_from_client.retain(|id| !has(id));
        view.is_there = true;
        loading.acquired = acquired;
        visit.presenter = presenter;
        self.log(character, Turn::Arrived);
        Ok(())
    }

    fn reject(&mut self, character: &str, reason: String) {
        self.end(character, ExitReason::EntryRejected { reason });
    }

    fn end(&mut self, character: &str, reason: ExitReason) -> bool {
        let ended = self.link.end(character, reason);
        let was_away = ended.is_ok();
        if let Ok(action) = ended {
            self.is_home(action);
        }
        was_away
    }

    fn is_home(&mut self, action: ReturnAction) {
        let character = action.canonical_character_id.clone();
        self.loading.remove(&character);
        if let Some(visit_id) = action.visit_id {
            self.visits.remove(&visit_id);
            self.calls.forget_visit(visit_id);
            self.questions.forget_visit(visit_id);
        }
        if let Some(view) = self.views.get_mut(&character) {
            view.go_home();
        }
        self.log(&character, Turn::Returned(action));
        let mounted = self.streaming.end(&character);
        if !mounted.is_empty() {
            self.log(&character, Turn::Unmount(mounted));
        }
    }

    fn log(&mut self, character: &str, turn: Turn) {
        self.turns.push((character.to_owned(), turn));
    }

    /// The views of visitors who are in a space or on their way there, with what their clients can show.
    fn visiting(&mut self) -> impl Iterator<Item = (&mut View, &mut Visit)> {
        // By character, since a Shared Core that restarted gives the ids of earlier visits again.
        let views = self.views.iter_mut();
        let mut views: BTreeMap<&str, &mut View> = views
            .map(|(character, view)| (&**character, view))
            .collect();
        let visits = self.visits.values_mut();
        visits.filter_map(move |visit| Some((views.remove(&*visit.character)?, visit)))
    }

    /// The same for those that a frame is for.
    fn told<'a>(
        &'a mut self,
        recipients: &'a [u64],
    ) -> impl Iterator<Item = (&'a mut View, &'a mut Visit)> {
        let visiting = self.visiting();
        visiting.filter(|(view, _)| recipients.contains(&view.visit_id))
    }

    fn frame(&mut self, visit_id: u64, payload: Payload) {
        match payload {
            Payload::VisitorJoined(joined) => {
                let Some(visitor) = &joined.visitor else {
                    return;
                };
                for (view, visit) in self.visiting() {
                    if view.space_id == joined.space_id && view.visit_id != visitor.visit_id {
                        view.meet(visitor, &visit.presenter);
                    }
                }
            }
            Payload::VisitorLeft(_) => {
                for (view, _) in self.visiting() {
                    view.forget(Subject::Visitor(visit_id));
                }
            }
            Payload::VisitorTransform(moved) => {
                let place = place_of(&moved.transform.unwrap_or_default());
                for (view, _) in self.visiting() {
                    if let Some(other) = view.others.get_mut(&visit_id) {
                        (other.place, other.speed) = (place, moved.speed);
                    }
                }
            }
            Payload::PostureChange(change) => {
                let posture = known_posture(change.posture);
                for (view, _) in self.told(&change.recipient_visit_ids) {
                    if let Some(other) = view.others.get_mut(&visit_id) {
                        other.posture = posture;
                    }
                }
            }
            Payload::SpatialChat(chat) => {
                for (view, _) in self.told(&chat.recipient_visit_ids) {
                    view.chat.push((visit_id, chat.text.clone()));
                }
            }
            Payload::EmoteAction(action) => {
                let target = Some(action.target_visit_id).filter(|target| *target != 0);
                for (view, _) in self.told(&action.recipient_visit_ids) {
                    view.emotes.push((visit_id, target, action.emote.clone()));
                }
            }
            Payload::SuiOpen(window) => {
                for (view, _) in self.told(&[visit_id]) {
                    view.windows.insert(window.sui_id, window.clone());
                }
            }
            Payload::SuiClose(close) => {
                for (view, _) in self.told(&[visit_id]) {
                    view.windows.remove(&close.sui_id);
                }
            }
            Payload::ErrorResponse(error) => {
                let refused = self.questions.refused(visit_id, error.request_seq);
                for (view, visit) in self.told(&[visit_id]) {
                    view.verdicts.extend(refused.map(Verdict::refusal));
                    // It may be about the flight that said what the ship is. To hear it twice changes
                    // nothing.
                    if let Some(helm) = &mut visit.helm {
                        helm.told_ship = false;
                    }
                }
                if let Some(character) = self.link.character_of(visit_id) {
                    self.refusals.push((character.to_owned(), error));
                }
            }
            Payload::SpaceNotification(notification) => {
                for (view, _) in self.told(&[visit_id]) {
                    view.notifications.push(notification.clone());
                }
            }
            Payload::ModuleFrame(frame) => self.module_frame(visit_id, &frame),
            _ => tracing::debug!(visit_id, "ignoring frame from Shared Core"),
        }
    }

    fn module_frame(&mut self, visit_id: u64, frame: &ModuleFrame) {
        if let Some(Ok(frame)) = HookFrame::decode(frame) {
            self.hook_frame(visit_id, frame);
        } else if let Some(Ok(frame)) = FlightFrame::decode(frame) {
            self.flight_frame(visit_id, frame);
        } else if let Some(Ok(frame)) = DisplayFrame::decode(frame) {
            for (view, _) in self.told(frame.recipients()) {
                display(view, &frame);
            }
        } else if let Some(Ok(frame)) = SceneFrame::decode(frame) {
            for (view, visit) in self.told(frame.recipients()) {
                show(view, &visit.presenter, &frame);
            }
        }
    }

    fn hook_frame(&mut self, visit_id: u64, frame: HookFrame) {
        match frame {
            HookFrame::OriginRules(told) => {
                for (view, _) in self.told(&told.recipient_visit_ids) {
                    view.rules.clone_from(&told.rules);
                }
            }
            HookFrame::HookVerdict(verdict) => {
                self.questions.answered(visit_id, verdict.hook_id);
                for (view, _) in self.told(&[visit_id]) {
                    view.verdicts.push(Verdict::from(&verdict));
                }
            }
            HookFrame::OriginCall(call) => {
                let call_id = self.calls.open(visit_id, call.call_id);
                for (view, _) in self.told(&[visit_id]) {
                    let call = call.clone();
                    view.calls.push(OriginCall { call_id, ..call });
                }
            }
            HookFrame::TableLookup(lookup) => {
                let call_id = self.calls.open(visit_id, lookup.call_id);
                for (view, _) in self.told(&[visit_id]) {
                    let lookup = lookup.clone();
                    view.lookups.push(TableLookup { call_id, ..lookup });
                }
            }
            // Only an Origin Adapter says the rest.
            _ => {}
        }
    }

    fn flight_frame(&mut self, visit_id: u64, frame: FlightFrame) {
        match frame {
            FlightFrame::FlightCorrection(correction) => {
                for (view, visit) in self.told(&[visit_id]) {
                    let (Some(helm), Some(ship)) = (&mut visit.helm, &mut view.ship) else {
                        return;
                    };
                    // Whatever flights are on their way from before this are dropped.
                    helm.told_ship = false;
                    ship.placement = correction.placement;
                    ship.pose = correction.pose.unwrap_or_default();
                    view.ship_placements.push(ship.clone());
                }
            }
            FlightFrame::FlightState(state) => {
                for (view, visit) in self.told(&state.recipient_visit_ids) {
                    show_flight(view, &visit.presenter, &state);
                }
            }
            FlightFrame::ShotShown(shot) => {
                let shooter = Subject::of(shot.visit_id, shot.entity_id);
                for (view, _) in self.told(&shot.recipient_visit_ids) {
                    if shooter.is_some_and(|shooter| view.shows(shooter)) {
                        view.shots.push(shot.clone());
                    }
                }
            }
            // Only an Origin Adapter says these.
            FlightFrame::FlightIntent(_) | FlightFrame::ShotIntent(_) => {}
        }
    }
}

/// A [`TestAdapter`] that runs all the time, for tests with more than it to wait for.
///
/// Its connection to the Shared Core breaks off when the last clone is dropped, as if it crashed.
#[derive(Clone)]
pub struct RunningAdapter(Arc<Mutex<TestAdapter>>);

impl RunningAdapter {
    pub fn start(adapter: TestAdapter) -> Self {
        let adapter = Arc::new(Mutex::new(adapter));
        let running = Arc::downgrade(&adapter);
        tokio::spawn(async move {
            while let Some(adapter) = running.upgrade() {
                adapter.lock().await.run(FRAME).await;
                drop(adapter);
                sleep(FRAME / 2).await;
            }
        });
        Self(adapter)
    }

    /// Breaks off the connection, which it has done when this returns. No other clone may be left.
    pub async fn stop(self) {
        let deadline = Instant::now() + PATIENCE;
        let mut shared = self.0;
        while let Err(in_use) = Arc::try_unwrap(shared).map(drop) {
            assert!(Instant::now() < deadline, "the adapter is still in use");
            shared = in_use;
            sleep(FRAME).await;
        }
    }

    /// The adapter between two runs. It stands still until this is dropped.
    pub async fn lock(&self) -> MutexGuard<'_, TestAdapter> {
        self.0.lock().await
    }

    /// Waits until `look` finds something.
    pub async fn until<T>(&self, what: &str, look: impl Fn(&TestAdapter) -> Option<T>) -> T {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let adapter = self.lock().await;
            if let Some(found) = look(&adapter) {
                return found;
            }
            let turns = adapter.turns();
            assert!(
                Instant::now() < deadline,
                "waited in vain for {what}: {turns:#?}"
            );
            drop(adapter);
            sleep(FRAME).await;
        }
    }

    /// Has a character enter whose client lacks nothing, and waits until it can be seen. Returns its
    /// visit id.
    pub async fn visit(&self, admission: &EntryAdmission) -> u64 {
        let character = &admission.canonical_character_id;
        let entered = self.lock().await.enter(admission).await;
        entered.expect("to be let in");
        let arrival = format!("{character} to arrive");
        self.until(&arrival, |adapter| {
            adapter.is_there(character).then_some(())
        })
        .await;
        let mut adapter = self.lock().await;
        assert!(adapter.ready(character).await);
        adapter.view(character).visit_id
    }

    pub async fn view(&self, character: &str) -> View {
        self.lock().await.view(character)
    }

    /// Has a visitor do something as soon as possible.
    pub async fn act(&self, character: &str, action: Action) {
        self.lock().await.act(character, action);
    }
}

/// Shows a visitor what a Shared Space does by itself.
fn show(view: &mut View, presenter: &Presenter, frame: &SceneFrame) {
    match frame {
        SceneFrame::Shown(shown) => {
            if let Some(entity) = &shown.entity {
                view.show_object(entity, presenter);
            }
        }
        SceneFrame::Moved(moved) => {
            if let Some(object) = view.objects.get_mut(&moved.entity_id) {
                object.entity.transform = moved.transform;
                object.entity.orientation = moved.orientation;
                object.place = place_of(&moved.transform.unwrap_or_default());
            }
        }
        SceneFrame::Removed(removed) => view.forget(Subject::Object(removed.entity_id)),
        SceneFrame::Performance(performance) => view.performances.push(performance.clone()),
        SceneFrame::Notice(notice) => view.notices.push(notice.text.clone()),
        // Only an Origin Adapter says this.
        SceneFrame::Used(_) => {}
    }
}

/// Shows a visitor what scripts want of a game, as far as its client has whom that is about.
fn display(view: &mut View, frame: &DisplayFrame) {
    match frame {
        DisplayFrame::AttributesShown(shown) => {
            let subject = Subject::of(shown.visit_id, shown.entity_id);
            let Some(subject) = subject.filter(|subject| view.shows(*subject)) else {
                return;
            };
            let known = view.attributes.entry(subject).or_default();
            for attribute in &shown.attributes {
                if attribute.removed {
                    known.remove(&attribute.name);
                } else {
                    let numbers = (attribute.current, attribute.maximum);
                    known.insert(attribute.name.clone(), numbers);
                }
            }
        }
        DisplayFrame::StateShown(shown) => {
            let subject = Subject::of(shown.visit_id, shown.entity_id);
            let Some(subject) = subject.filter(|subject| view.shows(*subject)) else {
                return;
            };
            let known = view.states.entry(subject).or_default();
            if shown.active {
                known.insert(shown.name.clone(), shown.clone());
            } else {
                known.remove(&shown.name);
            }
        }
        DisplayFrame::FlyText(shown) => {
            let subject = Subject::of(shown.visit_id, shown.entity_id);
            if let Some(subject) = subject.filter(|subject| view.shows(*subject)) {
                let text = (subject, shown.text.clone(), shown.color);
                view.fly_texts.push(text);
            }
        }
        DisplayFrame::ActionShown(shown) => {
            let actor = Subject::of(shown.actor_visit_id, shown.actor_entity_id);
            let target = Subject::of(shown.target_visit_id, shown.target_entity_id);
            let mut involved = actor.iter().chain(&target);
            if involved.any(|subject| view.shows(*subject)) {
                view.actions.push(shown.clone());
            }
        }
    }
}

fn show_flight(view: &mut View, presenter: &Presenter, state: &FlightState) {
    let (Some(other), Some(pose)) = (view.others.get_mut(&state.visit_id), state.pose) else {
        return;
    };
    other.place = place_of(&pose.flattened());
    if state.ship.is_some() {
        other.ship_look.clone_from(&state.ship);
    }
    let look = other.ship_look.as_ref();
    let name = look.map_or("", |look| look.name.as_str());
    let looks = look.and_then(|look| presenter.present_ship(look));
    let looks = looks.or_else(|| presenter.present_ship(&common_ship(name)));
    other.ship = looks.map(|looks| ShownShip {
        looks,
        pose,
        placement: 0,
        top_speed: 0.0,
    });
}

/// The ship that every client has, under a name.
fn common_ship(name: &str) -> ShipLook {
    ShipLook {
        name: name.to_owned(),
        ..Ship::default().look
    }
}

/// What a client loads for a scene that brings its own world, or which part of it the client lacks.
fn world_of(
    scene: &SceneDescriptor,
    presenter: &Presenter,
    client: &ClientSupport,
) -> Result<Option<ShownWorld>, String> {
    let Some(world) = &scene.world else {
        return Ok(None);
    };
    let terrain = presenter.present_terrain(world, client).ok_or_else(|| {
        let (path, pack) = (&world.terrain_path, &world.asset_pack_id);
        format!("the game client does not have the terrain `{path}` of `{pack}`")
    })?;
    let buildings = scene.buildings.iter().map(|building| {
        let (path, pack) = (&building.template_path, &building.asset_pack_id);
        let shown = presenter.present_building(&AssetPackId::from(pack.as_str()), path);
        shown.ok_or_else(|| {
            format!("the game client does not have the building `{path}` of `{pack}`")
        })
    });
    Ok(Some(ShownWorld {
        terrain,
        clock_seconds: world.clock_seconds(),
        buildings: buildings.collect::<Result<_, _>>()?,
    }))
}

fn place_of(transform: &Transform) -> Place {
    Place {
        cell: transform.cell_id,
        position: [transform.x, transform.y, transform.z],
        yaw: transform.yaw,
    }
}

fn known_posture(posture: i32) -> Posture {
    match Posture::try_from(posture) {
        Ok(Posture::Unspecified) | Err(_) => Posture::Standing,
        Ok(posture) => posture,
    }
}

fn json(data: JsonObject) -> String {
    hooks::json(data).expect("no more data than a Shared Core takes")
}
