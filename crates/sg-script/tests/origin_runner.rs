//! Scripts, Origin Runners and the clients of two galaxies together: a real [`SpaceManager`], and the
//! Runner Protocol over TCP. Symbols are those of SWG Restoration and SWGEmu Core3, as far as their Catalogs in the fixtures go. What runs behind the
//! protocol is [`StandIn`], which is no game engine.

mod support;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use sg_collision::classic_cantina_collision;
use sg_modules::{
    GalaxySupport, SpaceRequirements, SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1, SYS_SUPPLEMENTAL_BUFFS_V1,
};
use sg_proto::{
    AssetPackClaim, CharacterShell, ClientSupport, CommandIntent, DisplayFrame, EnterSpaceRequest,
    HookFrame, ModuleFrame, Payload, SceneFrame, StateShown, SuiButton, SuiOpen, SuiResponse,
};
use sg_runner::{
    read_message, source, write_message, AgreedEffect, Call, Catalog, CatalogSnapshot, Effect,
    Engine, Invoke, Message, ProposedEffects, RunnerSession, ShadowPatch, Snapshot, SymbolKind,
    SymbolRef, WindowStyle, Worker,
};
use sg_script::*;
use sg_space::{
    AttributeChange, ClientProfile, Delivery, Now, PackContents, SpaceConfig, SpaceManager,
    StubTokenIssuer, SupplementalBuff, VisitTokenClaims, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};
use support::{package, program, Recorder};

const ARENA: &str = "arena";
const CAPABILITIES: [&str; 4] = [
    SYS_SPATIAL_V1,
    SYS_SCENE_V1,
    SYS_DOUBLE_HOOKS_V1,
    SYS_GAMEPLAY_DISPLAY_V1,
];
/// The CRC that Restoration's clients know its `ember_ward` by.
const EMBER_WARD: u32 = 0x66C8_40F7;
/// The CRC of `BuffCRC::MEDIC_STEADY_HAND`.
const STEADY_HAND: u32 = 0x7A3B_19C4;

fn catalog_of(origin: &str) -> Catalog {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sg-runner/fixtures");
    match origin {
        "restoration" => source::soe(origin, &fixtures.join(origin)),
        _ => source::core3(origin, &fixtures.join(origin)),
    }
    .unwrap()
}

fn pinned(origin: &str) -> Arc<CatalogSnapshot> {
    Arc::new(CatalogSnapshot::new(catalog_of(origin)).unwrap())
}

/// What a Runner knows of someone.
#[derive(Clone, Debug, Default, PartialEq)]
struct Shadow {
    name: String,
    home: String,
    /// Buffs with the seconds that they last.
    buffs: BTreeMap<String, f32>,
    /// What its scripts keep to themselves.
    script_vars: BTreeMap<String, String>,
}

type Shadows = BTreeMap<sg_runner::Subject, Shadow>;

#[derive(Default)]
struct World {
    shadows: Shadows,
    /// As they were before what is still open.
    saved: Option<Shadows>,
    /// How often something ran.
    runs: usize,
    /// Everything that the Shared Core sent.
    received: Vec<Message>,
}

/// Answers to calls as a Runner would, and can undo them. The buff and how long it lasts come from the
/// Catalog. The rest is made up for these tests.
struct StandIn {
    catalog: Arc<CatalogSnapshot>,
    world: Arc<Mutex<World>>,
}

fn apply(shadows: &mut Shadows, effect: &Effect) {
    match effect {
        Effect::BuffApplied {
            target,
            buff,
            seconds,
        } => {
            let shadow = shadows.entry(*target).or_default();
            shadow.buffs.insert(buff.name.clone(), *seconds);
        }
        Effect::BuffRemoved { target, buff } => {
            shadows.entry(*target).or_default().buffs.remove(&buff.name);
        }
        _ => {}
    }
}

impl Engine for StandIn {
    fn sync(&mut self, patches: &[ShadowPatch]) {
        let shadows = &mut self.world.lock().unwrap().shadows;
        for patch in patches {
            match patch {
                ShadowPatch::Enter {
                    subject,
                    name,
                    home,
                    ..
                } => {
                    let shadow = shadows.entry(*subject).or_default();
                    (shadow.name, shadow.home) = (name.clone(), home.clone());
                }
                ShadowPatch::Leave { subject } => {
                    shadows.remove(subject);
                }
                ShadowPatch::Apply { effect } => apply(shadows, effect),
            }
        }
    }

    fn resync(&mut self, patches: &[ShadowPatch]) {
        self.world.lock().unwrap().shadows.clear();
        self.sync(patches);
    }

    fn run(&mut self, invoke: &Invoke) -> ProposedEffects {
        let mut world = self.world.lock().unwrap();
        world.saved = Some(world.shadows.clone());
        world.runs += 1;
        let mut proposed = ProposedEffects::default();
        let actor = invoke.actor;
        match &invoke.call {
            Call::Command {
                command, target, ..
            } => {
                let buff = self.catalog.symbol(SymbolKind::Buffs, &command.name);
                let buff = buff.unwrap();
                let target = target.unwrap_or(actor);
                let effect = Effect::BuffApplied {
                    target,
                    seconds: self.catalog.buffs[&buff.name].duration.unwrap() as f32,
                    buff,
                };
                apply(&mut world.shadows, &effect);
                let shadow = world.shadows.entry(target).or_default();
                let owner = format!("{actor:?}");
                shadow.script_vars.insert("buffOwner".into(), owner);
                proposed.effects = vec![
                    effect,
                    Effect::EffectPlayed {
                        target,
                        effect: "clienteffect/quick_step.cef".into(),
                    },
                ];
            }
            Call::MenuSelect { item, .. } => {
                proposed.effects = vec![Effect::WindowOpened {
                    target: actor,
                    window: item.clone(),
                    style: WindowStyle::List,
                    title: "Election".into(),
                    prompt: "Who shall be mayor?".into(),
                    items: vec!["Ana".into(), "Bob".into()],
                    max_length: 0,
                    ok: "Vote".into(),
                    cancel: "Cancel".into(),
                }];
            }
            Call::SuiReply {
                window,
                confirmed: true,
                row: Some(row),
                ..
            } => {
                let shadow = world.shadows.entry(actor).or_default();
                shadow.script_vars.insert(window.clone(), row.to_string());
                proposed.effects = vec![
                    Effect::Message {
                        target: actor,
                        text: "Your vote counts.".into(),
                    },
                    Effect::Custom {
                        target: actor,
                        name: "vote_cast".into(),
                        data: json!({ "candidate": row }),
                    },
                ];
                proposed.next_timer_ms = Some(1500);
            }
            // Nothing is due.
            Call::Timers {} => {}
            other => proposed.error = Some(format!("nothing runs for {other:?}")),
        }
        proposed
    }

    fn commit(&mut self, applied: &[Effect]) {
        let world = &mut *self.world.lock().unwrap();
        // Whatever the space changed is as it says, and scripts keep what is theirs.
        for (subject, before) in world.saved.take().unwrap_or_default() {
            if let Some(shadow) = world.shadows.get_mut(&subject) {
                shadow.buffs = before.buffs;
            }
        }
        for effect in applied {
            apply(&mut world.shadows, effect);
        }
    }

    fn abort(&mut self) {
        let world = &mut *self.world.lock().unwrap();
        if let Some(saved) = world.saved.take() {
            world.shadows = saved;
        }
    }
}

/// Starts a [`StandIn`] with a Catalog in a thread of its own, which takes one connection.
fn stand_in(loaded: Arc<CatalogSnapshot>) -> (SocketAddr, Arc<Mutex<World>>) {
    stand_in_that(loaded, |answer| answer)
}

/// Starts a [`StandIn`] of which `edit` changes what it answers.
fn stand_in_that(
    loaded: Arc<CatalogSnapshot>,
    edit: impl Fn(Message) -> Message + Send + 'static,
) -> (SocketAddr, Arc<Mutex<World>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let world = Arc::<Mutex<World>>::default();
    let engine = StandIn {
        catalog: loaded.clone(),
        world: world.clone(),
    };
    std::thread::spawn(move || {
        let (mut writer, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(writer.try_clone().unwrap());
        let world = engine.world.clone();
        let mut worker = Worker::new(engine, loaded, "stand-in");
        while let Ok(Some(message)) = read_message(&mut reader) {
            let (answer, handled) = worker.handle(message.clone());
            world.lock().unwrap().received.push(message);
            if let Some(answer) = answer {
                write_message(&mut writer, &edit(answer)).unwrap();
            }
            if handled.is_err() {
                return;
            }
        }
    });
    (address, world)
}

/// The Shared Core's end of a connection to a Runner in a thread of its own.
struct Link {
    session: RunnerSession,
    writer: TcpStream,
    reader: BufReader<TcpStream>,
    world: Arc<Mutex<World>>,
}

impl Link {
    /// Connects a Runner that has loaded `loaded` where `pinned` is expected. Both have said hello
    /// when this returns.
    fn new(pinned: &Arc<CatalogSnapshot>, loaded: Arc<CatalogSnapshot>) -> Result<Self, String> {
        let (address, world) = stand_in(loaded);
        Self::to(address, pinned, world, Duration::from_secs(10))
    }

    /// Connects to a Runner that listens at `address`, and gives up on an answer after `patience`.
    fn to(
        address: impl ToSocketAddrs,
        pinned: &Arc<CatalogSnapshot>,
        world: Arc<Mutex<World>>,
        patience: Duration,
    ) -> Result<Self, String> {
        let writer = TcpStream::connect(address).map_err(|error| error.to_string())?;
        writer.set_read_timeout(Some(patience)).unwrap();
        let mut link = Self {
            session: RunnerSession::new(ARENA, pinned.clone()),
            reader: BufReader::new(writer.try_clone().unwrap()),
            writer,
            world,
        };
        link.flush();
        link.receive().map(|_| link)
    }

    fn flush(&mut self) {
        for message in self.session.take_outbox() {
            write_message(&mut self.writer, &message).unwrap();
        }
    }

    fn receive(&mut self) -> Result<Option<ProposedEffects>, String> {
        let message = read_message(&mut self.reader).unwrap().unwrap();
        let received = self.session.receive(message);
        self.flush();
        received.map_err(|error| error.to_string())
    }
}

/// The space with its Runners, as scripts act on it.
struct Core {
    manager: RefCell<SpaceManager>,
    catalogs: Vec<Arc<CatalogSnapshot>>,
    links: RefCell<BTreeMap<String, Link>>,
    sent: RefCell<Vec<Delivery>>,
    /// For all that has nothing to do with Runners.
    rest: Recorder,
    clock: Cell<Instant>,
    /// What each visitor brings.
    modules: RefCell<BTreeMap<u64, BTreeSet<String>>>,
    /// What fails the next time: `commit` to tell a Runner of a commit, or `reset` to reset its shadows. With
    /// `change`, the space changes between the preparation of a transaction and its commit.
    failing: RefCell<Option<String>>,
    /// Extra snapshot fields (skills, stats, equipment) supplied by a test for a visitor.
    snapshot_extras: RefCell<BTreeMap<u64, Snapshot>>,
}

impl Core {
    /// A space that pins the Catalogs of Restoration and Core3 for clients, with a Runner of each.
    fn new() -> Rc<Self> {
        let catalogs = vec![pinned("restoration"), pinned("core3")];
        let links = catalogs.iter().map(|catalog| {
            let link = Link::new(catalog, catalog.clone()).unwrap();
            (catalog.origin_id.clone(), link)
        });
        Self::with(catalogs.clone(), links.collect())
    }

    fn with(catalogs: Vec<Arc<CatalogSnapshot>>, links: BTreeMap<String, Link>) -> Rc<Self> {
        let issuer = StubTokenIssuer::from_seed([7; 32]);
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
        let arena = SpaceConfig {
            space_id: ARENA.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            scene: classic_cantina_collision().into(),
            max_visitors: 10,
            spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
            requirements: SpaceRequirements::new(CAPABILITIES, []),
            moderators: Default::default(),
        };
        manager.host(arena).unwrap();
        manager.observe(ARENA).unwrap();
        for catalog in &catalogs {
            let profile = ClientProfile {
                catalog: catalog.clone(),
                pack_files: Default::default(),
            };
            manager.pin_client(&catalog.origin_id, profile);
        }
        Rc::new(Self {
            manager: manager.into(),
            catalogs,
            links: links.into(),
            sent: RefCell::default(),
            rest: Recorder::default(),
            clock: Cell::new(Instant::now()),
            modules: RefCell::default(),
            failing: RefCell::default(),
            snapshot_extras: RefCell::default(),
        })
    }

    fn time(&self) -> Now {
        Now {
            instant: self.clock.get(),
            unix: 1_800_000_000,
        }
    }

    fn start(self: &Rc<Self>, packages: Vec<Arc<Package>>) -> Result<Runtime, StartError> {
        let limits = Limits::default();
        Runtime::start(program(packages), self.clone(), limits, ARENA)
    }

    fn enter(&self, runtime: &Runtime, galaxy: &str, name: &str) -> u64 {
        self.enter_with(runtime, galaxy, name, &[], &[])
    }

    /// Lets someone in who brings `modules`, and whose client has `client`: capabilities, and asset packs.
    fn enter_with(
        &self,
        runtime: &Runtime,
        galaxy: &str,
        name: &str,
        client: &[&str],
        modules: &[&str],
    ) -> u64 {
        let (packs, more) = client
            .iter()
            .map(ToString::to_string)
            .partition::<Vec<_>, _>(|id| id.contains(".assets."));
        let packs = packs.into_iter().map(|pack_id| AssetPackClaim {
            pack_id,
            catalog_hash: "sha256:em".into(),
        });
        let token = StubTokenIssuer::from_seed([7; 32]).issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: name.into(),
            space_id: ARENA.into(),
            issued_at_unix: self.time().unix,
            expires_at_unix: self.time().unix + 60,
            ..Default::default()
        });
        let request = EnterSpaceRequest {
            space_id: ARENA.into(),
            visit_token: token,
            character_shell: Some(CharacterShell {
                canonical_character_id: name.into(),
                origin_galaxy_id: galaxy.into(),
                display_name: name.into(),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(ClientSupport {
                capabilities: CAPABILITIES
                    .map(Into::into)
                    .into_iter()
                    .chain(more)
                    .collect(),
                asset_packs: packs.collect(),
            }),
            ..Default::default()
        };
        let supports = CAPABILITIES.into_iter().chain([SYS_SUPPLEMENTAL_BUFFS_V1]);
        let support = GalaxySupport::new(supports, [""; 0]);
        let mut manager = self.manager.borrow_mut();
        let sent = manager.enter_space(galaxy, &support, 1, request, self.time());
        let Payload::EnterSpaceResp(answer) = &sent[0].payload else {
            panic!("the requester is answered first");
        };
        assert_eq!(answer.rejection, None);
        let visit_id = answer.visit_id;
        drop(manager);
        self.sent.borrow_mut().extend(sent);
        let brought = modules.iter().map(ToString::to_string).collect();
        self.modules.borrow_mut().insert(visit_id, brought);
        self.react(runtime);
        visit_id
    }

    /// Passes what happened in the space on to its scripts.
    fn react(&self, runtime: &Runtime) {
        let events = self.manager.borrow_mut().take_events();
        for (_, event) in events {
            let data = serde_json::Value::Object(event.data.clone());
            let text = |field: &str| event.data[field].as_str().unwrap().to_owned();
            match (event.name.as_str(), event.visit_id) {
                ("visitor.entered", Some(visit_id)) => {
                    let visitor = VisitorInfo {
                        visit_id,
                        name: text("name"),
                        galaxy: text("galaxy"),
                        supports: self.modules.borrow()[&visit_id].clone(),
                        ..VisitorInfo::default()
                    };
                    runtime.visitor_entered(visitor, data.into());
                }
                ("visitor.left", Some(visit_id)) => runtime.visitor_left(visit_id, data.into()),
                _ => runtime.event(Event {
                    name: event.name,
                    visitor: event.visit_id,
                    object: event.entity_id,
                    data: data.into(),
                }),
            }
        }
    }

    /// A command that a player types into their own client.
    fn command(&self, runtime: &Runtime, galaxy: &str, visit_id: u64, command: &str) {
        let intent = HookFrame::CommandIntent(CommandIntent {
            hook_id: 1,
            command: command.into(),
            args_json: "{}".into(),
            ..Default::default()
        });
        let mut manager = self.manager.borrow_mut();
        let sent = manager.module_frame(galaxy, visit_id, ModuleFrame::from(intent));
        sent.unwrap();
        drop(manager);
        self.react(runtime);
    }

    /// Waits for a proposal, and gives it to the scripts.
    fn propose(&self, runtime: &Runtime, origin: &str) -> ProposedEffects {
        let proposed = loop {
            let received = self.links.borrow_mut().get_mut(origin).unwrap().receive();
            if let Some(proposed) = received.unwrap() {
                break proposed;
            }
        };
        runtime.proposed(origin, proposed.clone());
        proposed
    }

    /// Waits until a Runner has come to what `is_so` says.
    fn wait_for<T>(&self, origin: &str, is_so: impl Fn(&World) -> Option<T>) -> T {
        let world = self.links.borrow()[origin].world.clone();
        let begun = Instant::now();
        loop {
            if let Some(found) = is_so(&world.lock().unwrap()) {
                return found;
            }
            assert!(begun.elapsed() < Duration::from_secs(10), "it takes long");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn shadow(&self, origin: &str, visit_id: u64) -> Shadow {
        let world = self.links.borrow()[origin].world.clone();
        let world = world.lock().unwrap();
        world.shadows[&sg_runner::Subject::Visitor(visit_id)].clone()
    }

    /// Waits for the message that ends the transaction.
    fn end_of(&self, origin: &str, tx_id: u64) -> Message {
        self.wait_for(origin, |world| {
            let mut received = world.received.iter();
            let end = received.find(|message| match message {
                Message::CommitDelta(delta) => delta.tx_id == tx_id,
                Message::Abort(abort) => abort.tx_id == tx_id,
                _ => false,
            });
            end.cloned()
        })
    }

    /// What the clients of a galaxy were sent since the last time.
    fn seen_by(&self, galaxy: &str) -> Vec<Payload> {
        let mut sent = self.sent.borrow_mut();
        let (own, others): (Vec<_>, Vec<_>) = std::mem::take(&mut *sent)
            .into_iter()
            .partition(|delivery| delivery.origin_galaxy_id == galaxy);
        *sent = others;
        own.into_iter().map(|delivery| delivery.payload).collect()
    }

    fn act(
        &self,
        action: impl FnOnce(&mut SpaceManager, Now) -> Result<Vec<Delivery>, sg_proto::ErrorResponse>,
    ) -> Result<(), HostError> {
        let done = action(&mut self.manager.borrow_mut(), self.time());
        let sent = done.map_err(|error| HostError::Refused(error.message))?;
        self.sent.borrow_mut().extend(sent);
        Ok(())
    }

    fn with_session<T>(
        &self,
        origin: &str,
        action: impl FnOnce(&mut RunnerSession) -> Result<T, sg_runner::SessionError>,
    ) -> Result<T, HostError> {
        let mut links = self.links.borrow_mut();
        let link = links.get_mut(origin);
        let link = link.ok_or_else(|| format!("the space has no Runner of `{origin}`"))?;
        let done = action(&mut link.session);
        link.flush();
        done.map_err(|error| HostError::Refused(error.to_string()))
    }
}

macro_rules! pass_on {
    ($($name:ident($($arg:ident: $type:ty),*) $(-> $result:ty)?;)*) => {
        $(fn $name(&self, $($arg: $type),*) $(-> $result)? { self.rest.$name($($arg),*) })*
    };
}

impl Host for Core {
    fn now(&self) -> Instant {
        self.clock.get()
    }

    fn catalogs(&self) -> Result<Vec<Arc<CatalogSnapshot>>, String> {
        Ok(self.catalogs.clone())
    }

    fn runners(&self) -> Vec<String> {
        self.links.borrow().keys().cloned().collect()
    }

    fn invoke(
        &self,
        origin: &str,
        actor: sg_runner::Subject,
        call: Call,
    ) -> Result<u64, HostError> {
        self.with_session(origin, |session| session.invoke(actor, call))
    }

    fn prepare(
        &self,
        origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
    ) -> Result<Vec<Effect>, HostError> {
        let mut manager = self.manager.borrow_mut();
        let prepared = manager.prepare(ARENA, origin, tx_id, effects, self.time());
        prepared.map_err(|error| HostError::Refused(error.message))
    }

    fn commit(
        &self,
        origin: &str,
        tx_id: u64,
        effects: Vec<AgreedEffect>,
        prepared: &[Effect],
    ) -> Result<(), HostError> {
        let change = self.failing.borrow_mut().take_if(|next| next == "change");
        if let (Some(_), Some(first)) = (change, effects.first()) {
            if let sg_runner::Subject::Visitor(id) = first.effect.target() {
                self.shows_health(id, 50.0, 100.0);
            }
        }
        self.act(|manager, now| {
            let committed = manager.commit_prepared(ARENA, origin, tx_id, &effects, prepared, now);
            Ok(committed?.deliveries)
        })
    }

    fn commit_delta(
        &self,
        origin: &str,
        tx_id: u64,
        applied: Vec<Effect>,
    ) -> Result<(), HostError> {
        if let Some(error) = self
            .failing
            .borrow_mut()
            .take_if(|failing| failing == "commit")
        {
            return Err(error.into());
        }
        self.with_session(origin, |session| session.commit(tx_id, applied))
    }

    fn abort(&self, origin: &str, tx_id: u64, reason: &str) {
        let _ = self.with_session(origin, |session| Ok(session.abort(tx_id, reason)));
    }

    fn is_busy(&self, origin: &str) -> bool {
        let links = self.links.borrow();
        links.get(origin).is_some_and(|link| link.session.is_busy())
    }

    fn freeze_shadow(&self, origin: &str) {
        let _ = self.with_session(origin, |session| {
            session.freeze();
            Ok(())
        });
    }

    fn sync_shadow(&self, origin: &str, patches: Vec<ShadowPatch>) -> Result<(), HostError> {
        self.with_session(origin, |session| session.sync(patches))
    }

    fn reset_shadow(&self, origin: &str, patches: Vec<ShadowPatch>) -> Result<(), HostError> {
        if let Some(error) = self
            .failing
            .borrow_mut()
            .take_if(|failing| failing == "reset")
        {
            return Err(error.into());
        }
        self.with_session(origin, |session| session.resync(patches))
    }

    fn release_shadow(&self, origin: &str) {
        let _ = self.with_session(origin, |session| {
            session.release();
            Ok(())
        });
    }

    fn snapshot(&self, visit_id: u64) -> Option<Snapshot> {
        let mut snap = self.manager.borrow().snapshot(visit_id)?;
        if let Some(extra) = self.snapshot_extras.borrow().get(&visit_id) {
            if extra.template.is_some() {
                snap.template.clone_from(&extra.template);
            }
            for (k, v) in &extra.attributes {
                snap.attributes.insert(k.clone(), *v);
            }
            for (k, v) in &extra.stats {
                snap.stats.insert(k.clone(), *v);
            }
            snap.equipment.extend(extra.equipment.iter().cloned());
            for (k, v) in &extra.native {
                snap.native.insert(k.clone(), v.clone());
            }
        }
        Some(snap)
    }

    fn client_class(&self, visit_id: u64) -> Vec<String> {
        self.manager.borrow().client_class(visit_id)
    }

    fn can_show(&self, visit_id: u64, effect: &Effect) -> bool {
        self.manager.borrow().can_show(visit_id, effect)
    }

    fn lasting(&self) -> Vec<(String, Effect)> {
        self.manager.borrow().lasting(ARENA, self.time())
    }

    fn unpresented(&self, visit_id: u64) -> Vec<(String, Effect)> {
        self.manager.borrow().unpresented(visit_id, self.time())
    }

    fn present(
        &self,
        visit_id: u64,
        effect: &Effect,
        view: Option<&Effect>,
    ) -> Result<(), HostError> {
        self.act(|manager, now| manager.present(visit_id, effect, view, now))
    }

    pass_on! {
        presence(visit_id: u64) -> Option<Presence>;
        flight(visit_id: u64) -> Option<Flight>;
        place_flight(visit_id: u64, to: FlightPlace) -> Result<(), HostError>;
        show_shot(shot: Shot) -> Result<(), HostError>;
        open_window(visit_id: u64, window: Window) -> Result<u32, HostError>;
        close_window(visit_id: u64, window_id: u32);
        placed() -> Vec<Placed>;
        scene() -> SceneInfo;
        ground(x: f32, z: f32) -> Option<f32>;
        floor(cell: u32, x: f32, z: f32) -> Option<f32>;
        water(x: f32, z: f32) -> Option<f32>;
        distance(from: Place, to: Place) -> Option<f32>;
        spawn(package: &str, spawn: Spawn) -> Result<u64, HostError>;
        change_object(package: &str, id: u64, change: Change) -> Result<(), HostError>;
        move_object(package: &str, id: u64, place: Place, speed: f32) -> Result<(), HostError>;
        remove_object(package: &str, id: u64);
        perform(package: &str, performance: Performance) -> Result<(), HostError>;
        tell(audience: Option<Vec<u64>>, text: String) -> Result<(), HostError>;
        add_rules(package: &str, rules: Rules) -> Result<u64, HostError>;
        remove_rules(id: u64);
        ask_origin(package: &str, visit_id: u64, request: OriginRequest) -> Result<u64, HostError>;
        forget_request(call_id: u64);
        show_attribute(subject: Subject, attribute: Attribute) -> Result<(), HostError>;
        show_state(subject: Subject, state: State) -> Result<(), HostError>;
        show_fly_text(subject: Subject, text: String, color: u32, audience: Option<Vec<u64>>)
            -> Result<(), HostError>;
        show_action(action: Action) -> Result<(), HostError>;
        log(package: &str, message: &str);
    }
}

fn states(payloads: &[Payload]) -> Vec<StateShown> {
    let frames = payloads.iter().filter_map(|payload| match payload {
        Payload::ModuleFrame(frame) => match DisplayFrame::decode(frame)?.unwrap() {
            DisplayFrame::StateShown(state) => Some(state),
            _ => None,
        },
        _ => None,
    });
    frames.collect()
}

fn effects(payloads: &[Payload]) -> Vec<String> {
    let frames = payloads.iter().filter_map(|payload| match payload {
        Payload::ModuleFrame(frame) => match SceneFrame::decode(frame)?.unwrap() {
            SceneFrame::Performance(performance) => Some(performance.effect),
            _ => None,
        },
        _ => None,
    });
    frames.collect()
}

/// A Script Module with the usual transforms between Restoration and Core3.
fn bridge() -> Arc<Package> {
    package(&[
        (
            "module.toml",
            "id = 'community.ada.server.script.bridge.v1'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             restoration = ['buffs.ember_ward', 'templates.clienteffect/quick_step.cef']
             core3 = ['buffs.MEDIC_STEADY_HAND',
                      'templates.clienteffect/steady_hand.cef']",
        ),
        (
            "main.luau",
            "local resto, core3 = catalog.origin('restoration'), catalog.origin('core3')
             local function in_core3(it)
                 if it.kind == 'buff_applied' and it.buff == resto.buffs.ember_ward then
                     it.buff = core3.buffs.MEDIC_STEADY_HAND
                 elseif it.kind == 'effect_played'
                     and it.effect == resto.templates['clienteffect/quick_step.cef'].name then
                     it.effect = core3.templates['clienteffect/steady_hand.cef'].name
                 end
             end
             for _, direction in { 'presentation', 'projection' } do
                 space.transform(direction, { from = 'restoration', to = 'core3' }, in_core3)
             end",
        ),
    ])
}

/// The scripts of the space. `settle` is what they do with a proposal `fx`.
fn arena(settle: &str) -> Arc<Package> {
    let script = format!(
        "local resto = catalog.origin('restoration')
         -- `aim` of a Core3 client raises Restoration's shield here.
         space.transform('input', {{ from = 'core3' }}, function(input)
             if input.name == 'visitor.command' and input.data.command == 'aim' then
                 input.name = 'arena/shield'
             end
         end)
         space.transform('effects', {{ from = 'restoration' }}, function(effect)
             if effect.kind == 'buff_applied' then effect.seconds *= 3 end
         end)
         space.on('arena/shield', function(event)
             space.invoke('restoration', {{
                 actor = event.visitor, kind = 'command',
                 command = resto.commands.ember_ward, target = event.visitor,
             }}, function(fx, failed)
                 {settle}
             end)
         end)"
    );
    package(&[
        (
            "module.toml",
            "id = 'arena'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             restoration = ['commands.ember_ward', 'buffs.ember_ward']",
        ),
        ("main.luau", &script),
    ])
}

/// Asserts that no client of Core3 is to look anything up that it does not have.
fn assert_native_to_core3(core: &Core, payloads: &[Payload]) {
    let catalog = &core.catalogs[1];
    for state in states(payloads) {
        let crc = state.buff_crc;
        assert!(crc == 0 || catalog.buff_with_crc(crc).is_some(), "{crc:#x}");
        assert_eq!(state.buff_icon, "");
    }
    for effect in effects(payloads) {
        assert!(catalog.templates.contains_key(&effect), "{effect}");
    }
}

#[test]
fn scripts_get_typed_symbols_with_what_the_tables_say() {
    let core = Core::new();
    let reads = package(&[
        (
            "module.toml",
            "id = 'reads'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             restoration = ['buffs.ember_ward', 'commands.ember_ward',
                            'skills.lamplighter_keeper', 'states.Dazzled']
             core3 = ['buffs.MEDIC_STEADY_HAND']",
        ),
        (
            "main.luau",
            "local resto = catalog.origin('restoration')
             local buff = resto.buffs.ember_ward
             print(buff.name, buff.crc, buff.duration, buff.icon, buff.display_name)
             print(resto.commands.ember_ward.cooldown,
                   resto.skills.lamplighter_keeper.commands[1], resto.states.Dazzled.bit)
             print(buff == catalog.origin('restoration').buffs.ember_ward)
             -- Core3 does not say how long its buffs last.
             print(catalog.origin('core3').buffs.MEDIC_STEADY_HAND.duration)
             for _, wrong in {
                 function() return resto.buffs.ember_wrd end,
                 function() return resto.buffs.dazzled end,
                 function() return resto.buff end,
                 function() return buff.durration end,
                 function() return catalog.origin('source') end,
                 function() buff.duration = 5 end,
                 function() space.transform('effects', { from = 'restoraton' }, print) end,
             } do
                 local fine, message = pcall(wrong)
                 assert(not fine)
                 print(message)
             end",
        ),
    ]);
    core.start(vec![reads]).unwrap();
    let log = core.rest.take_log();
    let digest = core.catalogs[0].digest();
    for (line, expected) in log.iter().zip([
        "ember_ward 1724399863 2 buffs.ember_ward Ember Ward",
        "90 ember_ward 5",
        "true",
        "nil",
        &format!("`buffs.ember_wrd` is not in the Catalog of `restoration` ({digest})"),
        "`buffs.dazzled` is not in the list `restoration` below `[catalog]`",
        "the Catalog of `restoration` has no kind of symbol `buff`",
        "`restoration.buffs.ember_ward` has no field `durration`",
        "the space pins no Catalog of `source`",
        "readonly",
        "the space pins no Catalog of `restoraton`",
    ]) {
        assert!(line.contains(expected), "{line}\n{expected}");
    }
    assert_eq!(log.len(), 11);
}

#[test]
fn a_space_does_not_start_once_a_symbol_or_a_digest_is_another() {
    // The next patch of the galaxy drops the buff.
    let mut patched = catalog_of("restoration");
    patched.buffs.remove("ember_ward").unwrap();
    let patched = Arc::new(CatalogSnapshot::new(patched).unwrap());
    let core = Core::with(vec![patched.clone(), pinned("core3")], BTreeMap::new());
    let failed = core.start(vec![arena("fx:commit()")]).err().unwrap();
    let message = failed.to_string();
    assert!(matches!(failed, StartError::Catalog { .. }), "{message}");
    for part in ["arena", "buffs.ember_ward", patched.digest()] {
        assert!(message.contains(part), "{message}");
    }

    // A Runner that has loaded the patch is not let in where the old Catalog is pinned.
    let old = pinned("restoration");
    let failed = Link::new(&old, patched.clone()).err().unwrap();
    for part in [
        "restoration",
        "catalog_digest",
        old.digest(),
        patched.digest(),
    ] {
        assert!(failed.contains(part), "{failed}");
    }
    // No proposal of it would be heard, and nothing can be run on it.
    let mut session = RunnerSession::new(ARENA, old);
    let actor = sg_runner::Subject::Visitor(1);
    assert!(session.invoke(actor, Call::Timers {}).is_err());
}

#[test]
fn a_buff_of_restoration_lasts_longer_here_and_looks_native_to_everyone() {
    let core = Core::new();
    let runtime = core.start(vec![
        arena("assert(fx:commit() and not fx:commit())"),
        bridge(),
    ]);
    let runtime = runtime.unwrap();
    core.enter(&runtime, "restoration", "Han");
    let luke = core.enter(&runtime, "core3", "Luke");
    core.sent.take();

    core.command(&runtime, "core3", luke, "aim");
    let proposed = core.propose(&runtime, "restoration");
    let symbol = |origin: &str, name: &str, crc| SymbolRef {
        origin: origin.into(),
        kind: SymbolKind::Buffs,
        name: name.into(),
        crc,
    };
    let target = sg_runner::Subject::Visitor(luke);
    let ember_ward = symbol("restoration", "ember_ward", EMBER_WARD);
    let lasting = |seconds| Effect::BuffApplied {
        target,
        buff: ember_ward.clone(),
        seconds,
    };
    assert_eq!(proposed.effects[0], lasting(2.0));

    // Luke's client gets a buff of its own, for as long as the space says.
    let seen = core.seen_by("core3");
    let [state] = &states(&seen)[..] else {
        panic!("one state, not {seen:?}");
    };
    assert_eq!(
        (state.visit_id, state.buff_crc, state.seconds),
        (luke, STEADY_HAND, 6.0)
    );
    assert_eq!(effects(&seen), ["clienteffect/steady_hand.cef"]);
    assert_native_to_core3(&core, &seen);
    assert!(!format!("{seen:?}").contains(&EMBER_WARD.to_string()));
    // Han's client gets the one of Restoration.
    let seen = core.seen_by("restoration");
    let [state] = &states(&seen)[..] else {
        panic!("one state, not {seen:?}");
    };
    assert_eq!((state.buff_crc, state.seconds), (EMBER_WARD, 6.0));
    assert_eq!(state.buff_icon, "buffs.ember_ward");
    assert_eq!(effects(&seen), ["clienteffect/quick_step.cef"]);
    assert_eq!(core.manager.borrow_mut().take_blocked(), []);

    // Restoration's shadow of the Core3 player has the real buff, as the space changed it, and what
    // its scripts keep to themselves.
    let Message::CommitDelta(delta) = core.end_of("restoration", proposed.tx_id) else {
        panic!("the transaction is committed");
    };
    assert_eq!(delta.applied_effects[0], lasting(6.0));
    let shadow = core.shadow("restoration", luke);
    assert_eq!(
        (shadow.name.as_str(), shadow.home.as_str()),
        ("Luke", "core3")
    );
    assert_eq!(shadow.buffs, [("ember_ward".into(), 6.0)].into());
    assert!(shadow.script_vars.contains_key("buffOwner"));
    // Core3's own Runner knows him with its counterpart.
    let buffs = core.wait_for("core3", |world| {
        let buffs = world.shadows[&target].buffs.clone();
        (!buffs.is_empty()).then_some(buffs)
    });
    assert_eq!(buffs, [("MEDIC_STEADY_HAND".into(), 6.0)].into());
    // Nothing of this has run anything else.
    assert_eq!(core.wait_for("restoration", |world| Some(world.runs)), 1);
    assert_eq!(core.wait_for("core3", |world| Some(world.runs)), 0);

    // Whoever comes later sees it in the same way.
    core.enter(&runtime, "core3", "Leia");
    let seen = core.seen_by("core3");
    let crcs: Vec<u32> = states(&seen).iter().map(|state| state.buff_crc).collect();
    assert_eq!(crcs, [STEADY_HAND]);
    assert_native_to_core3(&core, &seen);
    core.enter(&runtime, "restoration", "Lando");
    let seen = states(&core.seen_by("restoration"));
    assert_eq!(seen[0].buff_crc, EMBER_WARD);
    let log = core.rest.take_log();
    assert_eq!(log, [""; 0]);
}

/// Without any transform for clients, and with ones that hand them what they do not have.
#[test]
fn no_script_gets_a_foreign_buff_or_effect_to_a_client() {
    let leaks = "
        space.transform('presentation', { to = 'core3' }, function(effect)
            if effect.kind == 'effect_played' then return effect end
            -- Its CRC is made up as well.
            effect.buff = { origin = 'restoration', kind = 'buffs', name = 'ember_ward',
                            crc = catalog.origin('core3').buffs.MEDIC_STEADY_HAND.crc }
        end)";
    for leaks in ["", leaks] {
        let leak = package(&[
            (
                "module.toml",
                "id = 'leak'
                 attach = [{ script = 'main.luau', to = 'space' }]
                 [catalog]
                 core3 = ['buffs.MEDIC_STEADY_HAND']",
            ),
            ("main.luau", leaks),
        ]);
        let core = Core::new();
        let runtime = core.start(vec![arena("fx:commit()"), leak]).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        core.command(&runtime, "core3", luke, "aim");
        core.propose(&runtime, "restoration");

        let seen = core.seen_by("core3");
        let [state] = &states(&seen)[..] else {
            panic!("one state, not {seen:?}");
        };
        // He can still read what it is.
        assert_eq!(state.buff_crc, 0);
        assert_eq!(state.label, "Ember Ward");
        assert_eq!(effects(&seen), [""; 0]);
        assert_native_to_core3(&core, &seen);
        let blocked = core.manager.borrow_mut().take_blocked();
        let blocked: Vec<_> = blocked
            .iter()
            .map(|blocked| (blocked.origin_galaxy_id.as_str(), blocked.what.as_str()))
            .collect();
        let effect = "the effect `clienteffect/quick_step.cef`";
        assert_eq!(
            blocked,
            [("core3", "the buff 0x66C840F7"), ("core3", effect)]
        );
        // Core3's Runner is not told of a buff that it does not have.
        let log = core.rest.take_log();
        let missing = "no counterpart of `restoration.buffs.ember_ward`";
        assert!(log.iter().any(|line| line.contains(missing)), "{log:?}");
    }
}

#[test]
fn a_cancelled_proposal_leaves_nothing_behind_anywhere() {
    for settle in [
        "fx:cancel('not in here')",
        // Whatever is not committed by the end is off as well.
        "",
        "error('oh no')",
        "fx.effects[1].secs = 5 fx:commit()",
        "fx.effects[1].target = nil fx:commit()",
        // One that the space refuses, after one that it would take.
        "table.insert(fx.effects, { kind = 'attribute_changed', target = fx.effects[1].target,
                                    attribute = 'mana', amount = 1 })
         fx:commit()",
    ] {
        let core = Core::new();
        let runtime = core.start(vec![arena(settle), bridge()]).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        core.enter(&runtime, "restoration", "Han");
        core.wait_for("restoration", |world| {
            (world.shadows.len() == 2).then_some(())
        });
        let before = core.shadow("restoration", luke);
        core.sent.take();

        core.command(&runtime, "core3", luke, "aim");
        let proposed = core.propose(&runtime, "restoration");
        let Message::Abort(abort) = core.end_of("restoration", proposed.tx_id) else {
            panic!("the transaction is undone: {settle}");
        };
        if settle.contains("cancel") {
            assert_eq!(abort.reason, "not in here");
        }
        assert_eq!(core.shadow("restoration", luke), before, "{settle}");
        assert_eq!(core.sent.take(), [], "{settle}");
        // Someone new finds nothing either.
        core.enter(&runtime, "core3", "Leia");
        assert_eq!(states(&core.seen_by("core3")), [], "{settle}");

        // The same proposal once more, however it gets here, changes nothing.
        core.sent.take();
        runtime.proposed("restoration", proposed.clone());
        assert_eq!(core.sent.take(), []);
        // The next transaction goes ahead, so that nothing is stuck.
        core.command(&runtime, "core3", luke, "aim");
        let next = core.propose(&runtime, "restoration");
        assert_eq!(next.tx_id, proposed.tx_id + 1);
        core.end_of("restoration", next.tx_id);
        let ends = core.wait_for("restoration", |world| {
            let ends = world.received.iter();
            let ends = ends.filter(|m| matches!(m, Message::Abort(_) | Message::CommitDelta(_)));
            Some(ends.count())
        });
        assert_eq!(ends, 2, "{settle}");
        assert_eq!(core.shadow("restoration", luke), before, "{settle}");
    }
}

#[test]
fn a_committed_transaction_counts_once_however_often_it_comes() {
    let core = Core::new();
    let runtime = core.start(vec![arena("fx:commit()"), bridge()]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    let proposed = core.propose(&runtime, "restoration");
    core.end_of("restoration", proposed.tx_id);
    core.sent.take();

    runtime.proposed("restoration", proposed.clone());
    let agreed = proposed.effects.iter().cloned().map(AgreedEffect::from);
    let agreed: Vec<_> = agreed.collect();
    let mut manager = core.manager.borrow_mut();
    let again = manager.commit(ARENA, "restoration", proposed.tx_id, &agreed, core.time());
    let again = again.unwrap();
    assert!(again.is_repeat && again.deliveries.is_empty());
    drop(manager);
    assert_eq!(core.sent.take(), []);
    // The Runner runs a call once as well, and has the same answer to it.
    let world = core.links.borrow()["restoration"].world.clone();
    let mut world = world.lock().unwrap();
    let engine = StandIn {
        catalog: core.catalogs[0].clone(),
        world: Arc::default(),
    };
    let mut worker = Worker::new(engine, core.catalogs[0].clone(), "second");
    let received = std::mem::take(&mut world.received);
    let mut answers = Vec::new();
    for message in received {
        let is_call = matches!(message, Message::Invoke(_));
        for _ in 0..if is_call { 3 } else { 1 } {
            let (answer, handled) = worker.handle(message.clone());
            handled.unwrap();
            answers.extend(answer.filter(|_| is_call));
        }
    }
    let answer = Message::ProposedEffects(proposed);
    assert_eq!(answers, [answer.clone(), answer.clone(), answer]);
    assert_eq!(worker.engine.world.lock().unwrap().runs, 1);
}

#[test]
fn a_window_goes_to_the_client_and_its_answer_back_to_the_runner() {
    let core = Core::new();
    let polls = package(&[
        (
            "module.toml",
            "id = 'polls'\nattach = [{ script = 'main.luau', to = 'space' }]",
        ),
        (
            "main.luau",
            "local function settle(fx, failed)
                 if not fx then print(failed) return end
                 for _, effect in fx.effects do
                     if effect.kind == 'message' then effect.text ..= ' Thank you!' end
                     if effect.kind == 'custom' then print(effect.name, effect.data.candidate) end
                 end
                 fx:commit()
                 print('timers', fx.next_timer)
             end
             space.transform('input', { from = 'core3' }, function(input)
                 -- Nobody votes with a row that was never there.
                 if input.name == 'visitor.sui_reply' and (input.data.row or 0) > 1 then
                     return false
                 end
             end)
             space.on('visitor.command', function(event)
                 space.invoke('restoration', {
                     actor = event.visitor, kind = 'menu_select', object = event.visitor,
                     item = event.data.command,
                 }, settle)
             end)
             space.on('visitor.sui_reply', function(event)
                 local reply = event.data
                 space.invoke(reply.origin, {
                     actor = event.visitor, kind = 'sui_reply', window = reply.window,
                     confirmed = reply.confirmed, row = reply.row, text = reply.text,
                 }, settle)
             end)",
        ),
    ]);
    let runtime = core.start(vec![polls]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.enter(&runtime, "restoration", "Han");
    let answer = |row: u32, sui_id: u32| {
        let response = SuiResponse {
            sui_id,
            button: SuiButton::Ok.into(),
            selected_index: Some(row),
            ..Default::default()
        };
        let mut manager = core.manager.borrow_mut();
        let outcome = manager.sui_response("core3", luke, response).unwrap();
        drop(manager);
        let answer = outcome.custom_event.unwrap();
        let window = answer.runner_window.unwrap();
        runtime.event(Event {
            name: "visitor.sui_reply".into(),
            visitor: Some(answer.visit_id),
            object: None,
            data: json!({
                "origin": window.origin_galaxy_id,
                "window": window.window,
                "confirmed": answer.button == SuiButton::Ok,
                "row": answer.selected_row,
                "text": answer.input_text,
            })
            .into(),
        });
    };
    let open = || -> SuiOpen {
        core.sent.take();
        core.command(&runtime, "core3", luke, "vote");
        core.propose(&runtime, "restoration");
        let sent = core.sent.take();
        let [Delivery {
            origin_galaxy_id,
            payload: Payload::SuiOpen(open),
            ..
        }] = &sent[..]
        else {
            panic!("only Luke's client opens a window: {sent:?}");
        };
        assert_eq!(origin_galaxy_id, "core3");
        open.clone()
    };

    let window = open();
    assert_eq!((window.title.as_str(), window.items.len()), ("Election", 2));
    answer(7, window.sui_id);
    let runs = |world: &World| Some(world.runs);
    assert_eq!(core.wait_for("restoration", runs), 1);

    let window = open();
    core.rest.take_log();
    answer(1, window.sui_id);
    let proposed = core.propose(&runtime, "restoration");
    let sent = core.sent.take();
    let [Delivery {
        origin_galaxy_id,
        payload: Payload::ModuleFrame(frame),
        ..
    }] = &sent[..]
    else {
        panic!("only Luke hears of it: {sent:?}");
    };
    assert_eq!(origin_galaxy_id, "core3");
    let Some(Ok(SceneFrame::Notice(notice))) = SceneFrame::decode(frame) else {
        panic!("a notice, not {frame:?}");
    };
    assert_eq!(notice.text, "Your vote counts. Thank you!");
    let Message::CommitDelta(delta) = core.end_of("restoration", proposed.tx_id) else {
        panic!("the vote is committed");
    };
    // The Runner's own effect comes back with the rest, and its scripts keep the vote.
    assert_eq!(delta.applied_effects.len(), 2);
    assert_eq!(delta.applied_effects[1], proposed.effects[1]);
    let shadow = core.shadow("restoration", luke);
    assert_eq!(shadow.script_vars, [("vote".into(), "1".into())].into());
    assert_eq!(shadow.buffs, BTreeMap::new());
    let log = core.rest.take_log();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].contains("vote_cast 1") && log[1].contains("timers 1.5"));
    assert_eq!(core.wait_for("restoration", runs), 3);
}

#[test]
fn a_space_puts_a_buff_on_a_shadow_without_running_anything() {
    let core = Core::new();
    let marks = package(&[
        (
            "module.toml",
            "id = 'marks'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             restoration = ['buffs.ember_ward']",
        ),
        (
            "main.luau",
            "local buff = catalog.origin('restoration').buffs.ember_ward
             space.on('visitor.entered', function(event)
                 if event.visitor.galaxy ~= 'core3' then return end
                 local effect = { kind = 'buff_applied', target = event.visitor, buff = buff, seconds = 0 }
                 assert(space.project('restoration', effect))
                 -- There is nothing like it on the other Runner.
                 assert(not space.project('core3', effect))
             end)",
        ),
    ]);
    let runtime = core.start(vec![marks]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    let target = sg_runner::Subject::Visitor(luke);
    let buffs = core.wait_for("restoration", |world| {
        let shadow = world.shadows.get(&target)?;
        (!shadow.buffs.is_empty()).then(|| shadow.buffs.clone())
    });
    assert_eq!(buffs, [("ember_ward".into(), 0.0)].into());
    assert_eq!(core.wait_for("restoration", |world| Some(world.runs)), 0);

    // The shadow goes with him.
    let left = core.manager.borrow_mut().leave_space("core3", luke);
    left.unwrap();
    core.react(&runtime);
    core.wait_for("restoration", |world| {
        world.shadows.is_empty().then_some(())
    });
}

#[test]
fn a_runner_that_does_not_answer_is_given_up_on() {
    let core = Core::new();
    let runtime = core.start(vec![arena("print(fx, failed)"), bridge()]);
    let runtime = runtime.unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    core.clock.set(runtime.next_timer().unwrap());
    runtime.run_timers(core.clock.get());
    let log = core.rest.take_log();
    assert!(log[0].contains("nil the Runner did not answer in time"));
    assert!(matches!(core.end_of("restoration", 1), Message::Abort(_)));

    // One whose player leaves is off as well, and the answer that is still on its way is too late.
    core.command(&runtime, "core3", luke, "aim");
    let left = core.manager.borrow_mut().leave_space("core3", luke);
    left.unwrap();
    core.react(&runtime);
    assert!(matches!(core.end_of("restoration", 2), Message::Abort(_)));
    let link = |core: &Core| {
        let mut links = core.links.borrow_mut();
        links.get_mut("restoration").unwrap().receive()
    };
    assert_eq!(link(&core), Ok(None));
    assert_eq!(link(&core), Ok(None));
    core.wait_for("restoration", |world| {
        world.shadows.is_empty().then_some(())
    });
}

#[test]
fn what_a_runner_does_to_health_counts_from_what_the_space_shows() {
    let core = Core::new();
    let settle = "table.insert(fx.effects, { kind = 'attribute_changed', attribute = 'health',
                                             target = fx.effects[1].target, amount = -30 })
                  fx:commit()";
    let runtime = core.start(vec![arena(settle), bridge()]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    let health = AttributeChange {
        name: "health".into(),
        shown: Some((100.0, None)),
        label: None,
    };
    let subject = sg_space::Subject::Visit(luke);
    let shown = core
        .manager
        .borrow_mut()
        .show_attributes(ARENA, subject, vec![health]);
    shown.unwrap();
    core.command(&runtime, "core3", luke, "aim");
    core.propose(&runtime, "restoration");
    let seen = core.seen_by("core3");
    let current = seen.iter().find_map(|payload| match payload {
        Payload::ModuleFrame(frame) => match DisplayFrame::decode(frame)?.unwrap() {
            DisplayFrame::AttributesShown(shown) => Some(shown.attributes[0].current),
            _ => None,
        },
        _ => None,
    });
    assert_eq!(current, Some(70.0));
}

/// Commits whatever `edit` makes of the effects `fx.effects`, among them a buff at index 1.
fn commit_of(edit: &str) -> Arc<Package> {
    arena(&format!("{edit} fx:commit()"))
}

impl Core {
    fn shows_health(&self, visit_id: u64, current: f32, maximum: f32) {
        let health = AttributeChange {
            name: "health".into(),
            shown: Some((current, Some(maximum))),
            label: None,
        };
        let subject = sg_space::Subject::Visit(visit_id);
        self.act(|manager, _| manager.show_attributes(ARENA, subject, vec![health]))
            .unwrap();
    }

    /// What the Runner of `origin` was told of a transaction.
    fn delta_of(&self, origin: &str, tx_id: u64) -> Vec<Effect> {
        match self.end_of(origin, tx_id) {
            Message::CommitDelta(delta) => delta.applied_effects,
            other => panic!("transaction {tx_id} is committed, not {other:?}"),
        }
    }

    /// Has the scripts of [`arena`] raise the shield of a visitor from Core3. Returns the transaction.
    fn shield(&self, runtime: &Runtime, visit_id: u64) -> u64 {
        self.command(runtime, "core3", visit_id, "aim");
        self.propose(runtime, "restoration").tx_id
    }
}

/// A package of the space with one script, that declares the usual symbols.
fn with_symbols(id: &str, script: &str) -> Arc<Package> {
    let manifest = format!(
        "id = '{id}'
         attach = [{{ script = 'main.luau', to = 'space' }}]
         [catalog]
         restoration = ['buffs.ember_ward', 'commands.ember_ward']
         core3 = ['buffs.MEDIC_STEADY_HAND', 'buffs.MEDIC_SHORT']"
    );
    package(&[("module.toml", &manifest), ("main.luau", script)])
}

fn attribute(target: u64, name: &str, amount: f32) -> Effect {
    Effect::AttributeChanged {
        target: sg_runner::Subject::Visitor(target),
        attribute: name.into(),
        amount,
    }
}

#[test]
fn two_players_of_one_galaxy_see_a_buff_as_their_own_clients_can() {
    const EMBERS: &str = "restoration.shared.assets.embers.v1";
    let core = Core::new();
    let contents = PackContents {
        hashes: ["sha256:em".into()].into(),
        files: ["clienteffect/quick_step.cef".into()].into(),
        buffs: [(EMBER_WARD, SupplementalBuff::default())].into(),
        ..PackContents::default()
    };
    core.manager.borrow_mut().register_pack(EMBERS, contents);
    let native = with_symbols(
        "native",
        "local short = catalog.origin('core3').buffs.MEDIC_STEADY_HAND
         space.transform('presentation', { from = 'restoration', to = 'core3' },
             function(effect, way)
                 if not way.can_show and effect.kind == 'buff_applied' then effect.buff = short end
             end)",
    );
    let runtime = core.start(vec![commit_of(""), native]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    let client = [SYS_SUPPLEMENTAL_BUFFS_V1, EMBERS];
    let leia = core.enter_with(&runtime, "core3", "Leia", &client, &[]);
    let crcs = |payloads: &[Payload]| -> BTreeMap<u64, u32> {
        let states = states(payloads).into_iter();
        let seen = states.flat_map(|state| {
            let ids = state.recipient_visit_ids.clone().into_iter();
            ids.map(move |id| (id, state.buff_crc))
        });
        seen.collect()
    };
    core.sent.take();
    core.shield(&runtime, luke);
    let seen = core.seen_by("core3");
    assert_eq!(
        crcs(&seen),
        [(luke, STEADY_HAND), (leia, EMBER_WARD)].into()
    );
    // Only she has the effect.
    assert_eq!(effects(&seen), ["clienteffect/quick_step.cef"]);
    let blocked = core.manager.borrow_mut().take_blocked();
    assert_eq!(blocked.len(), 1);
    assert_eq!(blocked[0].visit_ids, [luke]);

    // The same goes for those who come later.
    let lando = core.enter(&runtime, "core3", "Lando");
    let han = core.enter_with(&runtime, "core3", "Han", &client, &[]);
    let expected = [(lando, STEADY_HAND), (han, EMBER_WARD)].into();
    assert_eq!(crcs(&core.seen_by("core3")), expected);
}

#[test]
fn symbols_on_their_way_out_are_declared_and_of_the_right_kind() {
    // What a script writes by hand counts as little as what it looks up.
    let of = |kind: &str, name: &str| {
        format!("{{ origin = 'restoration', kind = '{kind}', name = '{name}' }}")
    };
    let undeclared = "`buffs.dazzled` is not in the list `restoration` below `[catalog]`";
    let of_commands =
        "expected one of the `buffs` of `restoration`, and `ember_ward` is one of its";
    for (symbol, expected) in [
        (of("buffs", "dazzled"), undeclared),
        (of("commands", "ember_ward"), of_commands),
        (
            of("buffs", "nothing"),
            "`buffs.nothing` is not in the Catalog",
        ),
    ] {
        for script in [
            format!("fx.effects[1].buff = {symbol} fx:commit()"),
            format!(
                "space.project('restoration', {{ kind = 'buff_applied', buff = {symbol},
                                                 target = event.visitor, seconds = 0 }})"
            ),
        ] {
            let core = Core::new();
            let runtime = core.start(vec![arena(&script)]).unwrap();
            let luke = core.enter(&runtime, "core3", "Luke");
            let tx_id = core.shield(&runtime, luke);
            assert!(matches!(
                core.end_of("restoration", tx_id),
                Message::Abort(_)
            ));
            let log = core.rest.take_log().join("\n");
            assert!(log.contains(expected), "{log}\n{expected}");
            assert_eq!(core.shadow("restoration", luke).buffs, BTreeMap::new());
        }
    }

    let undeclared = "`commands.quickStep` is not in the list `restoration`";
    let of_buffs = "expected one of the `commands` of `restoration`, and `ember_ward` is one of";
    for (symbol, expected) in [
        (of("commands", "quickStep"), undeclared),
        (of("buffs", "ember_ward"), of_buffs),
    ] {
        let script = format!(
            "space.on('visitor.entered', function(event)
                 space.invoke('restoration', {{ actor = event.visitor, kind = 'command',
                                                command = {symbol} }}, print)
             end)"
        );
        let core = Core::new();
        let runtime = core.start(vec![with_symbols("asks", &script)]).unwrap();
        core.enter(&runtime, "core3", "Luke");
        let log = core.rest.take_log().join("\n");
        assert!(log.contains(expected), "{log}\n{expected}");
    }

    // A transform can pass on what it is given, and not bring in what it has not declared.
    for (change, is_fine) in [
        ("return { kind = effect.kind, target = effect.target, buff = effect.buff, seconds = 9 }", true),
        ("effect.buff = { origin = 'restoration', kind = 'buffs', name = 'dazzled' }", false),
    ] {
        let changes = package(&[
            (
                "module.toml",
                "id = 'changes'\nattach = [{ script = 'main.luau', to = 'space' }]",
            ),
            (
                "main.luau",
                &format!(
                    "space.transform('effects', {{}}, function(effect)
                         if effect.kind == 'buff_applied' then {change} end
                     end)"
                ),
            ),
        ]);
        let core = Core::new();
        let runtime = core.start(vec![commit_of("if not fx then print(failed) return end"), changes]);
        let runtime = runtime.unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        let tx_id = core.shield(&runtime, luke);
        let end = core.end_of("restoration", tx_id);
        assert_eq!(matches!(end, Message::CommitDelta(_)), is_fine, "{change}");
        assert_eq!(core.sent.take().iter().any(|sent| {
            !states(std::slice::from_ref(&sent.payload)).is_empty()
        }), is_fine);
    }
}

#[test]
fn every_symbol_has_a_crc() {
    let core = Core::new();
    let reads = package(&[
        (
            "module.toml",
            "id = 'reads'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             restoration = ['buffs.ember_ward', 'commands.ember_ward', 'skills.lamplighter_keeper',
                            'states.Dazzled', 'templates.clienteffect/quick_step.cef']
             core3 = ['commands.steadyhand', 'states.LANTERNLIT']",
        ),
        (
            "main.luau",
            "local resto, core3 = catalog.origin('restoration'), catalog.origin('core3')
             for _, symbol in { resto.skills.lamplighter_keeper, resto.states.Dazzled,
                                resto.templates['clienteffect/quick_step.cef'],
                                core3.states.LANTERNLIT } do
                 assert(type(symbol.crc) == 'number', symbol.name)
             end
             assert(resto.skills.lamplighter_keeper.crc == 0 and resto.states.Dazzled.crc == 0)
             for _, symbol in { resto.commands.ember_ward, core3.commands.steadyhand } do
                 assert(type(symbol.crc) == 'number')
             end
             assert(resto.buffs.ember_ward.crc ~= 0)",
        ),
    ]);
    core.start(vec![reads]).unwrap();
}

#[test]
fn transforms_apply_as_well_where_nothing_changes_galaxies() {
    let core = Core::new();
    let halved = with_symbols(
        "halved",
        "-- In this space, Restoration's own players and Runner see its shield as another as well.
         space.transform('presentation', { to = 'restoration' }, function(effect)
             if effect.kind == 'effect_played' then return false end
         end)
         space.transform('projection', { to = 'restoration' }, function(effect)
             if effect.kind == 'buff_applied' then effect.seconds /= 2 end
             if effect.kind == 'attribute_changed' and effect.attribute == 'mind' then
                 effect.attribute = 'health'
             end
         end)
         space.transform('projection', { from = 'core3', to = 'restoration' }, function(effect)
             if effect.kind == 'attribute_changed' then effect.amount *= 10 end
         end)
         space.on('arena/project', function(event)
             local effect = { kind = 'attribute_changed', target = event.visitor,
                              attribute = 'mind', amount = -3 }
             assert(space.project('restoration', effect))
             assert(space.project('restoration', effect, { from = 'core3' }))
         end)",
    );
    let runtime = core.start(vec![commit_of(""), halved]).unwrap();
    core.enter(&runtime, "restoration", "Han");
    let luke = core.enter(&runtime, "core3", "Luke");
    core.sent.take();
    let tx_id = core.shield(&runtime, luke);
    let Effect::BuffApplied { seconds, .. } = core.delta_of("restoration", tx_id)[0] else {
        panic!("the buff comes first");
    };
    assert_eq!(seconds, 3.0);
    let seen = core.seen_by("restoration");
    assert_eq!(states(&seen)[0].seconds, 6.0);
    assert_eq!(effects(&seen), [""; 0]);

    runtime.event(Event {
        name: "arena/project".into(),
        visitor: Some(luke),
        object: None,
        data: Value::Nil,
    });
    let projected = core.wait_for("restoration", |world| {
        let patches = world.received.iter().filter_map(|message| match message {
            Message::SyncShadow(sync) => Some(&sync.patches),
            _ => None,
        });
        let effects = patches.flatten().filter_map(|patch| match patch {
            ShadowPatch::Apply { effect } => Some(effect.clone()),
            _ => None,
        });
        let effects: Vec<_> = effects.collect();
        (effects.len() == 2).then_some(effects)
    });
    let expected = [-3.0, -30.0].map(|amount| attribute(luke, "health", amount));
    assert_eq!(projected, expected);
}

/// Two players of one galaxy, of whom one brings the module that shows things in another way.
#[test]
fn a_transform_of_an_optional_module_is_for_those_who_bring_it() {
    const TINT: &str = "core3.server.script.tint.v1";
    let core = Core::new();
    let tint = package(&[
        (
            "module.toml",
            &format!(
                "id = '{TINT}'
                 origin_bound = true
                 attach = [{{ script = 'main.luau', to = 'space' }}]
                 [catalog]
                 core3 = ['buffs.MEDIC_STEADY_HAND', 'buffs.MEDIC_SHORT']"
            ),
        ),
        (
            "main.luau",
            "local buffs = catalog.origin('core3').buffs
             space.transform('presentation', { to = 'core3' }, function(effect)
                 if effect.kind == 'buff_applied' then effect.buff = buffs.MEDIC_STEADY_HAND end
             end)
             space.transform('projection', { to = 'core3' }, function(effect)
                 if effect.kind == 'buff_applied' then effect.buff = buffs.MEDIC_SHORT end
             end)",
        ),
    ]);
    let runtime = core.start(vec![commit_of(""), tint]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    let leia = core.enter_with(&runtime, "core3", "Leia", &[], &[TINT]);
    for (target, is_projected) in [(luke, false), (leia, true)] {
        core.sent.take();
        core.shield(&runtime, target);
        let states = states(&core.seen_by("core3")).into_iter();
        let seen = states.flat_map(|state| {
            let ids = state.recipient_visit_ids.clone().into_iter();
            ids.map(move |id| (id, state.buff_crc))
        });
        let seen: BTreeMap<u64, u32> = seen.collect();
        assert_eq!(seen, [(luke, 0), (leia, STEADY_HAND)].into());
        // The Runner of Core3 is told of the one whom the module has to do with.
        let subject = sg_runner::Subject::Visitor(target);
        let buffs = core.wait_for("core3", |world| {
            let buffs = &world.shadows.get(&subject)?.buffs;
            (!is_projected || !buffs.is_empty()).then(|| buffs.clone())
        });
        assert_eq!(buffs.contains_key("MEDIC_SHORT"), is_projected);
    }
}

#[test]
fn a_transform_that_fails_stops_the_commit_and_one_that_drops_something_does_not() {
    for (direction, to) in [
        ("presentation", "core3"),
        ("projection", "core3"),
        ("projection", "restoration"),
    ] {
        for (what, is_committed) in [
            ("return false", true),
            ("error('out of lanterns')", false),
            ("effect.secs = 5", false),
            ("return 5", false),
        ] {
            let core = Core::new();
            let script = format!(
                "space.transform('{direction}', {{ to = '{to}' }}, function(effect)
                     if effect.kind == 'buff_applied' then {what} end
                 end)"
            );
            let runtime = core.start(vec![commit_of(""), with_symbols("drops", &script)]);
            let runtime = runtime.unwrap();
            let luke = core.enter(&runtime, "core3", "Luke");
            core.sent.take();
            let tx_id = core.shield(&runtime, luke);
            let context = format!("{direction} {to} {what}");
            let end = core.end_of("restoration", tx_id);
            assert_eq!(
                matches!(end, Message::CommitDelta(_)),
                is_committed,
                "{context}"
            );
            let lasting = core.manager.borrow().lasting(ARENA, core.time());
            assert_eq!(lasting.len(), usize::from(is_committed), "{context}");
            if !is_committed {
                assert_eq!(core.sent.take(), [], "{context}");
                assert_eq!(core.shadow("restoration", luke).buffs, BTreeMap::new());
            }
            let log = core.rest.take_log().join("\n");
            assert_eq!(
                log.contains("drops: main.luau"),
                !is_committed,
                "{context}: {log}"
            );
        }
    }
}

#[test]
fn a_runner_that_misses_a_commit_runs_nothing_until_its_shadows_are_told_anew() {
    let core = Core::new();
    let runtime = core
        .start(vec![
            commit_of("if not fx then print('no', failed) return end"),
            bridge(),
            with_symbols(
                "listens",
                "space.on('runner.reconciled', function(event) print('anew', event.data.origin) end)",
            ),
        ])
        .unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.shows_health(luke, 70.0, 100.0);
    *core.failing.borrow_mut() = Some("commit".into());
    let tx_id = core.shield(&runtime, luke);
    // The space has it, and the Runner undid it.
    assert_eq!(core.manager.borrow().lasting(ARENA, core.time()).len(), 1);
    assert!(matches!(
        core.end_of("restoration", tx_id),
        Message::Abort(_)
    ));
    assert_eq!(core.shadow("restoration", luke).buffs, BTreeMap::new());
    assert!(core.rest.take_log().join("\n").contains("are behind"));

    // As long as they cannot be told anew, nothing runs.
    *core.failing.borrow_mut() = Some("reset".into());
    let runs = |world: &World| Some(world.runs);
    let before = core.wait_for("restoration", runs);
    core.command(&runtime, "core3", luke, "aim");
    let log = core.rest.take_log().join("\n");
    assert!(log.contains("cannot be reconciled"), "{log}");
    assert_eq!(core.wait_for("restoration", runs), before);
    // Nor is it told of who comes, as it hears of everyone at once.
    let leia = core.enter(&runtime, "core3", "Leia");

    // The next time it works, and then the call runs.
    core.shield(&runtime, luke);
    let patches = core.wait_for("restoration", |world| {
        world.received.iter().find_map(|message| match message {
            Message::SyncShadow(sync) if sync.resync => Some(sync.patches.clone()),
            _ => None,
        })
    });
    let entered = patches.iter().filter_map(|patch| match patch {
        ShadowPatch::Enter {
            subject, snapshot, ..
        } => Some((*subject, snapshot.clone().unwrap())),
        _ => None,
    });
    let entered: BTreeMap<_, _> = entered.collect();
    let visitor = sg_runner::Subject::Visitor;
    assert_eq!(entered.len(), 2);
    assert!(entered.contains_key(&visitor(leia)));
    assert_eq!(entered[&visitor(luke)].attributes["health"].current, 70.0);
    let buffs = patches.iter().filter_map(|patch| match patch {
        ShadowPatch::Apply { effect } => effect.symbol().map(|symbol| symbol.name.as_str()),
        _ => None,
    });
    assert_eq!(buffs.collect::<Vec<_>>(), ["ember_ward"]);
    assert!(core.rest.take_log().join("\n").contains("anew restoration"));
    assert_eq!(core.wait_for("restoration", runs), before + 1);

    // Whoever runs the space can bring it about as well, as after a Runner was started again.
    runtime.reconcile("core3").unwrap();
    let buffs = core.wait_for("core3", |world| {
        let shadow = world.shadows.get(&visitor(luke))?;
        let is_told = world
            .received
            .iter()
            .any(|m| matches!(m, Message::SyncShadow(s) if s.resync));
        is_told.then(|| shadow.buffs.clone())
    });
    assert!(buffs.contains_key("MEDIC_STEADY_HAND"), "{buffs:?}");
    assert!(runtime.reconcile("nobody").is_err());
}

#[test]
fn every_runner_is_told_what_healing_really_did() {
    let heal = "table.insert(fx.effects, { kind = 'attribute_changed', attribute = 'health',
                                           target = fx.effects[1].target, amount = 30 })";
    let core = Core::new();
    let runtime = core.start(vec![commit_of(heal), bridge()]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.shows_health(luke, 95.0, 100.0);
    let tx_id = core.shield(&runtime, luke);
    let healed = attribute(luke, "health", 5.0);
    assert_eq!(core.delta_of("restoration", tx_id).last(), Some(&healed));
    core.wait_for("core3", |world| {
        world.received.iter().find_map(|message| match message {
            Message::SyncShadow(sync) => sync.patches.iter().find_map(|patch| match patch {
                ShadowPatch::Apply { effect } if *effect == healed => Some(()),
                _ => None,
            }),
            _ => None,
        })
    });
}

#[test]
fn all_that_comes_of_a_transaction_has_one_budget() {
    let text = "local text = { kind = 'fly_text', target = effect.target, text = 'x', color = 0 }";
    let copies = |count: usize| {
        format!(
            "{text}
             local all = {{}}
             for i = 1, {count} do all[i] = text end
             return all"
        )
    };
    // A few in each step, which add up to too many: two effects, five scripts.
    let doubles = "return { effect, effect, effect, effect }";
    let large = "if effect.kind == 'effect_played' then
                     effect.effect = 'clienteffect/' .. string.rep('x', 300000) .. '.cef'
                 end";
    let each = |script: &str| (script.to_owned(), 1);
    for ((script, packages), direction, is_fine) in [
        (each(&copies(100)), "effects", true),
        (each(&copies(129)), "effects", false),
        (each(&copies(257)), "effects", false),
        (each(&copies(100)), "projection", true),
        (each(&copies(129)), "projection", false),
        ((doubles.to_owned(), 5), "effects", false),
        ((doubles.to_owned(), 5), "projection", false),
        (each(large), "effects", false),
        (each(large), "presentation", false),
    ] {
        let core = Core::new();
        let mut all = vec![commit_of("if not fx then return end")];
        all.extend((0..packages).map(|index| {
            let to = match direction {
                "effects" => "",
                "projection" => "to = 'restoration'",
                _ => "from = 'restoration'",
            };
            let script = format!(
                "space.transform('{direction}', {{ {to} }}, function(effect) {script} end)"
            );
            with_symbols(&format!("grows{index}"), &script)
        }));
        let runtime = core.start(all).unwrap();
        // Six ways to see it.
        let luke = core.enter(&runtime, "core3", "Luke");
        for module in ["a", "b", "c", "d", "e"] {
            core.enter_with(&runtime, "core3", module, &[], &[module]);
        }
        core.sent.take();
        let tx_id = core.shield(&runtime, luke);
        let end = core.end_of("restoration", tx_id);
        let context = format!("{direction} {packages} {script}");
        assert_eq!(matches!(end, Message::CommitDelta(_)), is_fine, "{context}");
        let lasting = core.manager.borrow().lasting(ARENA, core.time());
        if !is_fine {
            assert_eq!(lasting, [], "{context}");
            assert_eq!(core.sent.take(), [], "{context}");
        }
    }
}

#[test]
fn a_proposal_that_comes_after_its_time_is_too_late_whatever_the_timers_do() {
    let core = Core::new();
    let runtime = core.start(vec![arena("print(fx, failed)")]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    core.clock.set(runtime.next_timer().unwrap());
    // Its timer is due, and has yet to run.
    let proposed = core.propose(&runtime, "restoration");
    let log = core.rest.take_log();
    assert!(
        log[0].contains("nil the Runner did not answer in time"),
        "{log:?}"
    );
    assert!(matches!(
        core.end_of("restoration", proposed.tx_id),
        Message::Abort(_)
    ));
    assert_eq!(runtime.next_timer(), None);
    runtime.run_timers(core.clock.get());
    assert_eq!(core.rest.take_log(), [""; 0]);
}

/// What one call to a Runner outside of these tests came to.
struct Trial {
    origin: String,
    proposed: ProposedEffects,
    log: Vec<String>,
    lasting: usize,
}

/// Connects a space with a script to the Runner at `address`, which has loaded `catalog`. A visitor of its
/// own galaxy uses `command`, and the script commits what comes of it. Then the Runner has to answer once
/// more, on shadows that have the commit.
fn try_runner(address: &str, catalog: CatalogSnapshot, command: &str) -> Result<Trial, String> {
    let catalog = Arc::new(catalog);
    let origin = catalog.origin_id.clone();
    let link = Link::to(address, &catalog, Arc::default(), Duration::from_secs(60))?;
    let core = Core::with(vec![catalog], [(origin.clone(), link)].into());
    let manifest = format!(
        "id = 'live'
         attach = [{{ script = 'main.luau', to = 'space' }}]
         [catalog]
         {origin} = ['commands.{command}']"
    );
    let script = format!(
        "local command = catalog.origin('{origin}').commands['{command}']
         space.on('visitor.command', function(event)
             space.invoke('{origin}', {{
                 actor = event.visitor, kind = 'command', command = command, target = event.visitor,
             }}, function(fx, failed)
                 if not fx then print('failed', failed) return end
                 for _, effect in fx.effects do print('effect', effect.kind) end
                 assert(fx:commit())
                 print('committed', #fx.effects)
             end)
         end)"
    );
    let live = package(&[("module.toml", &manifest), ("main.luau", &script)]);
    let runtime = core.start(vec![live]).map_err(|error| error.to_string())?;
    let visit_id = core.enter(&runtime, &origin, "Visitor");
    for name in ["health", "action", "mind"] {
        let attribute = AttributeChange {
            name: name.into(),
            shown: Some((500.0, Some(1000.0))),
            label: None,
        };
        let subject = sg_space::Subject::Visit(visit_id);
        let shown = core.act(|manager, _| manager.show_attributes(ARENA, subject, vec![attribute]));
        shown.map_err(|error| error.to_string())?;
    }
    // The shadow began before the space knew of these.
    runtime.reconcile(&origin)?;
    core.command(&runtime, &origin, visit_id, "go");
    let proposed = core.propose(&runtime, &origin);
    let actor = sg_runner::Subject::Visitor(visit_id);
    let again = core.with_session(&origin, |session| session.invoke(actor, Call::Timers {}));
    let again = again.map_err(|error| error.to_string())?;
    let answer = core.propose(&runtime, &origin);
    assert_eq!(answer.tx_id, again);
    if let Some(error) = answer.error {
        return Err(format!(
            "it does not run its timers after a commit: {error}"
        ));
    }
    let lasting = core.manager.borrow().lasting(ARENA, core.time()).len();
    Ok(Trial {
        origin,
        proposed,
        log: core.rest.take_log(),
        lasting,
    })
}

/// Runs against a Runner that somebody has started, such as a real game server that speaks the protocol:
///
/// ```sh
/// SG_LIVE_RUNNER_ADDR=127.0.0.1:7801 SG_LIVE_CATALOG_PATH=catalog.json SG_LIVE_COMMAND=someBuff \
///     cargo test -p sg-script --test origin_runner sg_runner_live_tcp -- --ignored --nocapture
/// ```
///
/// The file is what the engine wrote with `--dump-catalog`. With SWG Restoration, two players also
/// [use its real mechanics](play_with_restoration). Without `SG_LIVE_COMMAND`, it is the first
/// command of the Catalog, which only shows that the Runner answers.
#[test]
#[ignore = "needs a Runner at SG_LIVE_RUNNER_ADDR"]
fn sg_runner_live_tcp() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let dump = std::fs::read(var("SG_LIVE_CATALOG_PATH")).unwrap();
    let catalog = CatalogSnapshot::from_dump(&dump).unwrap();
    let chosen = std::env::var("SG_LIVE_COMMAND").ok();
    let command = chosen.clone().unwrap_or_else(|| {
        let mut names = catalog.commands.keys();
        names.find(|name| !name.is_empty()).unwrap().clone()
    });
    let trial = try_runner(&var("SG_LIVE_RUNNER_ADDR"), catalog, &command).unwrap();
    eprintln!(
        "`{command}`: {:#?}\n{}",
        trial.proposed,
        trial.log.join("\n")
    );
    if chosen.is_some() {
        assert_eq!(trial.proposed.error, None);
    }
    let is_committed = trial.log.iter().any(|line| line.contains("committed"));
    assert_eq!(is_committed, trial.proposed.error.is_none());
    if trial.origin == "swg-restoration" {
        play_with_restoration(
            &var("SG_LIVE_RUNNER_ADDR"),
            CatalogSnapshot::from_dump(&dump).unwrap(),
        );
    }
}

/// The scripts of [`play_with_restoration`]. Each command of a player has the real scripts of SWG
/// Restoration run something.
const LIVE: &str = "
    local home = 'swg-restoration'
    local resto, core3 = catalog.origin(home).buffs, catalog.origin('core3').buffs
    local meal, haste = resto.dessert_luilris_mushroom_pie, resto.adrenalBoost
    space.transform('effects', { from = home }, function(effect)
        if effect.kind == 'buff_applied' and effect.buff == meal then effect.seconds *= 2 end
    end)
    -- Core3 has a counterpart of the meal, and none of what a squad leader brings about.
    space.transform('presentation', { from = home, to = 'core3' }, function(effect)
        if effect.kind == 'buff_applied' and effect.buff == meal then
            effect.buff = core3.MEDIC_STEADY_HAND
        end
    end)
    local function call(class, method, signature, args, returns)
        return { kind = 'custom', name = 'script_call', data = { class = class, method = method,
            signature = signature, args = args, returns = returns, static = true } }
    end
    local function commit(fx) assert(fx:commit()) end
    local function cancel(fx) assert(fx:cancel('the space says no')) end
    local commands = {
        eat = { function(who) return call('library.buff', 'applyBuff', 'OOs', { who, who, meal.name }, 'Z') end, commit },
        hurry = { function(who) return call('library.buff', 'applyBuff', 'OOs', { who, who, haste.name }, 'Z') end, cancel },
        ate = { function(who) return call('library.buff', 'hasBuff', 'Os', { who, meal.name }, 'Z') end, cancel },
        left = { function(who) return call('library.buff', 'getBuffTimeRemaining', 'Os', { who, meal.name }, 'F') end, cancel },
        hasty = { function(who) return call('library.buff', 'hasBuff', 'Os', { who, haste.name }, 'Z') end, cancel },
        lead = { function(who) return call('base_class', 'attachScript', 'Os', { who, 'systems.combat.restuss_squad_leader' }, 'I') end, commit },
        tick = { function() return { kind = 'timers' } end, commit },
    }
    space.on('visitor.command', function(event)
        local of, settle = table.unpack(commands[event.data.command])
        local what = of(event.visitor)
        what.actor = event.visitor
        space.invoke(home, what, function(fx, failed)
            if not fx then print('failed', failed) return end
            settle(fx)
        end)
    end)";

/// Two players, of Restoration and of Core3, in a space whose scripts use the real mechanics of
/// Restoration: they change a buff, show it to each client as its own, let timers run, and turn something
/// down. In the end the connection is lost in the middle of a transaction.
fn play_with_restoration(address: &str, catalog: CatalogSnapshot) {
    let home = "swg-restoration";
    let catalog = Arc::new(catalog);
    let link = Link::to(address, &catalog, Arc::default(), Duration::from_secs(60)).unwrap();
    // The session has compared it with what the Runner said that it runs with.
    let digest = link.session.catalog().unwrap().digest().to_owned();
    eprintln!("handshake: the Runner of `{home}` runs with the pinned Catalog, {digest}");
    let core = Core::with(
        vec![catalog.clone(), pinned("core3")],
        [(home.into(), link)].into(),
    );
    let manifest = "id = 'live'
         attach = [{ script = 'main.luau', to = 'space' }]
         [catalog]
         swg-restoration = ['buffs.dessert_luilris_mushroom_pie', 'buffs.adrenalBoost']
         core3 = ['buffs.MEDIC_STEADY_HAND']";
    let live = package(&[("module.toml", manifest), ("main.luau", LIVE)]);
    let runtime = core.start(vec![live]).unwrap();
    let han = core.enter(&runtime, home, "Han");
    let luke = core.enter(&runtime, "core3", "Luke");
    let [meal, haste, shield] = [
        "dessert_luilris_mushroom_pie",
        "adrenalBoost",
        "restuss_squad_leader",
    ];
    let crc = |name: &str| catalog.buffs[name].crc;
    let mut took = Vec::new();
    let mut ask = |galaxy: &str, who: u64, command: &str| {
        let begun = Instant::now();
        core.command(&runtime, galaxy, who, command);
        let proposed = loop {
            let received = core.links.borrow_mut().get_mut(home).unwrap().receive();
            if let Some(proposed) = received.unwrap() {
                break proposed;
            }
        };
        took.push(begun.elapsed());
        runtime.proposed(home, proposed.clone());
        assert_eq!(proposed.error, None, "{command}");
        assert_eq!(core.rest.take_log(), [""; 0], "{command}");
        proposed.effects
    };
    let answer = |effects: &[Effect]| {
        let mut effects = effects.iter();
        let answer = effects.find_map(|effect| match effect {
            Effect::Custom { name, data, .. } if name == "script_result" => Some(data.clone()),
            _ => None,
        });
        answer.expect("the script returns something")
    };
    let seconds_of = |effects: &[Effect], wanted: &str, who: u64| {
        effects.iter().find_map(|effect| match effect {
            Effect::BuffApplied {
                target,
                buff,
                seconds,
            } if buff.name == wanted && *target == sg_runner::Subject::Visitor(who) => {
                Some(*seconds)
            }
            _ => None,
        })
    };
    core.sent.take();

    // A buff of the real scripts, on the shadow of a Core3 player.
    let proposed = ask("core3", luke, "eat");
    let stock = seconds_of(&proposed, meal, luke).expect("it proposes the buff");
    assert!((stock - 900.0).abs() < 2.0, "{stock}");
    let [state] = &states(&core.seen_by(home))[..] else {
        panic!("Han's client is shown one buff");
    };
    assert_eq!((state.visit_id, state.buff_crc), (luke, crc(meal)));
    assert!((state.seconds - 2.0 * stock).abs() < 0.1, "{state:?}");
    let seen = core.seen_by("core3");
    let [state] = &states(&seen)[..] else {
        panic!("Luke's client is shown one buff");
    };
    assert_eq!(state.buff_crc, STEADY_HAND);
    assert_native_to_core3(&core, &seen);
    let left = answer(&ask("core3", luke, "left")).as_f64().unwrap();
    assert!((left - 2.0 * f64::from(stock)).abs() < 5.0, "{left}");
    eprintln!(
        "buff: `{meal}` proposed for {stock} s, committed by a transform for {} s, {left} s left on the \
         shadow; Restoration's client sees {:#010x}, Core3's {STEADY_HAND:#010x}",
        2.0 * stock,
        crc(meal)
    );

    // What is turned down leaves nothing.
    let proposed = ask("core3", luke, "hurry");
    assert!(seconds_of(&proposed, haste, luke).is_some());
    assert_eq!(answer(&ask("core3", luke, "hasty")), json!(false));
    assert_eq!(core.sent.take(), []);
    eprintln!("rollback: `{haste}` was proposed and cancelled, and neither the shadow nor a client has it");

    // The script of a squad leader has a timer that puts the shield up again.
    let proposed = ask(home, han, "lead");
    assert!(seconds_of(&proposed, shield, han).is_some());
    core.sent.take();
    std::thread::sleep(Duration::from_millis(2300));
    let proposed = ask(home, han, "tick");
    let seconds = seconds_of(&proposed, shield, han).expect("the timer fires");
    let theirs = states(&core.seen_by(home));
    assert!(theirs.iter().any(|state| state.buff_crc == crc(shield)));
    // Core3 has no such buff, and nothing translates it.
    let seen = core.seen_by("core3");
    let shown = states(&seen);
    assert!(shown.iter().any(|state| state.visit_id == han), "{seen:?}");
    assert_native_to_core3(&core, &seen);
    let blocked = core.manager.borrow_mut().take_blocked();
    let what = format!("the buff {:#010X}", crc(shield)).replace("0X", "0x");
    let is_it =
        |blocked: &sg_space::Blocked| blocked.origin_galaxy_id == "core3" && blocked.what == what;
    assert!(blocked.iter().any(is_it), "{blocked:?}");
    eprintln!("timer: a real script timer put `{shield}` up again for {seconds} s");
    eprintln!(
        "firewall: Core3's client was not sent {what}, and got the text `{}`",
        shown[0].label
    );

    for _ in 0..50 {
        assert_eq!(answer(&ask("core3", luke, "ate")), json!(true));
    }

    // The connection is lost with a transaction open. What it did is gone, and what the space has is not.
    let before = core.manager.borrow().lasting(ARENA, core.time());
    core.command(&runtime, "core3", luke, "hurry");
    let mut links = core.links.borrow_mut();
    let link = links.get_mut(home).unwrap();
    let proposed = link
        .receive()
        .unwrap()
        .expect("hurry proposes before disconnect");
    assert_eq!(
        proposed.error, None,
        "hurry proposal succeeded before disconnect"
    );
    assert!(
        seconds_of(&proposed.effects, haste, luke).is_some(),
        "hurry proposed adrenalBoost to Luke before disconnect: {:?}",
        proposed.effects
    );
    let epoch = link.session.epoch();
    link.writer.shutdown(std::net::Shutdown::Both).unwrap();
    let lost = link.session.reconnect();
    assert_eq!(lost.len(), 1);
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    link.reader = BufReader::new(stream.try_clone().unwrap());
    link.writer = stream;
    link.flush();
    assert_eq!(link.receive().unwrap(), None);
    drop(links);
    runtime.reconcile(home).unwrap();
    assert_eq!(answer(&ask("core3", luke, "hasty")), json!(false));
    assert_eq!(answer(&ask("core3", luke, "ate")), json!(true));
    assert_eq!(core.manager.borrow().lasting(ARENA, core.time()), before);
    eprintln!(
        "disconnect: transaction {} was lost at epoch {epoch}; after a new handshake and a resync the \
         shadow has what was committed and nothing of it",
        lost[0]
    );
    took.sort();
    eprintln!(
        "round trips, from the command of a player to the proposal: {} in all, fastest {:?}, median \
         {:?}, slowest {:?}",
        took.len(),
        took[0],
        took[took.len() / 2],
        took[took.len() - 1]
    );
    eprintln!("LIVE OK");
}

/// Real Empire (`SpaceManager` + `sg-script` Luau Transformers) wired simultaneously to BOTH live
/// DB-free Origin Runners over TCP: SWG Restoration (`SwgGameServer --runner`) and SWGEmu Core3
/// (`core3 --runner`).
///
/// Exercises bidirectional cross-galaxy combat (Core3 attack -> Restoration target AND Restoration
/// combat/damage -> Core3 target), cross-galaxy buffs + duration/presentation Transforms +
/// capability firewall, speculative Abort rollback on both engines, deterministic timer expiry,
/// and non-combat Core3 SUI menu_select + sui_reply.
///
/// ```sh
/// SG_LIVE_RESTORATION_ADDR=127.0.0.1:17801 \
/// SG_LIVE_RESTORATION_CATALOG=.scratch/runner-spike/restoration-catalog.json \
/// SG_LIVE_CORE3_ADDR=127.0.0.1:17802 \
/// SG_LIVE_CORE3_CATALOG=.scratch/runner-spike/core3-catalog.json \
///     cargo test -p sg-script --test origin_runner sg_runner_live_cross_engine_tcp -- --ignored --nocapture
/// ```
#[test]
#[ignore = "needs live Restoration and Core3 Runners"]
fn sg_runner_live_cross_engine_tcp() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let resto_dump = std::fs::read(var("SG_LIVE_RESTORATION_CATALOG")).unwrap();
    let core3_dump = std::fs::read(var("SG_LIVE_CORE3_CATALOG")).unwrap();
    let resto_cat = Arc::new(CatalogSnapshot::from_dump(&resto_dump).unwrap());
    let core3_cat = Arc::new(CatalogSnapshot::from_dump(&core3_dump).unwrap());
    let resto_id = resto_cat.origin_id.clone();
    let core3_id = core3_cat.origin_id.clone();

    let resto_link = Link::to(
        &var("SG_LIVE_RESTORATION_ADDR"),
        &resto_cat,
        Arc::default(),
        Duration::from_secs(60),
    )
    .unwrap();
    let core3_link = Link::to(
        &var("SG_LIVE_CORE3_ADDR"),
        &core3_cat,
        Arc::default(),
        Duration::from_secs(60),
    )
    .unwrap();
    eprintln!(
        "dual-handshake:\n  {resto_id}: {}\n  {core3_id}: {}",
        resto_link.session.catalog().unwrap().digest(),
        core3_link.session.catalog().unwrap().digest(),
    );

    let core = Core::with(
        vec![resto_cat.clone(), core3_cat.clone()],
        [
            (resto_id.clone(), resto_link),
            (core3_id.clone(), core3_link),
        ]
        .into(),
    );

    let script = r#"
        local resto_id, core3_id = 'swg-restoration', 'core3'
        local resto = catalog.origin(resto_id)
        local c3 = catalog.origin(core3_id)
        local scene = require('sg.shared.capability.scene.v1')

        local han, luke, builder

        -- Effects transformer:
        -- 1) Double Restoration meal buff duration
        -- 2) Halve Core3 combat damage in the arena
        space.transform('effects', { from = resto_id }, function(effect)
            if effect.kind == 'buff_applied' and effect.buff == resto.buffs.dessert_luilris_mushroom_pie then
                effect.seconds *= 2
            end
        end)
        space.transform('effects', { from = core3_id }, function(effect)
            if effect.kind == 'attribute_changed' then
                if effect.attribute ~= 'health' and effect.attribute ~= 'action' and effect.attribute ~= 'mind' then
                    return false
                end
                if effect.amount < 0 then
                    effect.amount = math.ceil(effect.amount / 2)
                end
            end
        end)

        -- Projection transformers (Runner-to-Runner shadow translation):
        -- Translate Restoration meal buff into Core3's native FOOD_DISH_TRAVEL_BISCUITS on Core3's Runner shadow;
        -- intentionally omit Core3 `centerofbeing` from Restoration's Runner shadow.
        space.transform('projection', { from = resto_id, to = core3_id }, function(effect)
            if effect.kind == 'buff_applied' and effect.buff == resto.buffs.dessert_luilris_mushroom_pie then
                effect.buff = c3.buffs.FOOD_DISH_TRAVEL_BISCUITS
            elseif (effect.kind == 'buff_applied' or effect.kind == 'buff_removed')
                and effect.buff == resto.buffs.adrenalBoost then
                return false
            end
        end)
        space.transform('projection', { from = core3_id, to = resto_id }, function(effect)
            if (effect.kind == 'buff_applied' or effect.kind == 'buff_removed')
                and effect.buff == c3.buffs.centerofbeing then
                return false
            end
        end)

        -- Presentation transformer:
        -- Map Restoration meal buff to Core3 native FOOD_DISH_TRAVEL_BISCUITS for Core3 clients.
        -- Leave Core3 `centerofbeing` untranslated to prove the capability firewall protects Restoration clients.
        space.transform('presentation', { from = resto_id, to = core3_id }, function(effect)
            if effect.kind == 'buff_applied' and effect.buff == resto.buffs.dessert_luilris_mushroom_pie then
                effect.buff = c3.buffs.FOOD_DISH_TRAVEL_BISCUITS
            end
        end)

        space.on('visitor.entered', function(event)
            if event.visitor.galaxy == resto_id then
                han = event.visitor
            else
                luke = event.visitor
            end
        end)

        local function resto_call(class, method, signature, args, returns)
            return {
                kind = 'custom', name = 'script_call',
                data = { class = class, method = method, signature = signature,
                         args = args, returns = returns, static = true },
            }
        end

        space.on('visitor.command', function(event)
            local cmd = event.data.command
            if cmd == 'c3_attack_commit' then
                space.invoke(core3_id, {
                    actor = luke, kind = 'command',
                    command = c3.commands.attack, target = han, args = '',
                }, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            elseif cmd == 'c3_attack_abort' then
                space.invoke(core3_id, {
                    actor = luke, kind = 'command',
                    command = c3.commands.attack, target = han, args = '',
                }, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:cancel('arena veto'))
                end)
            elseif cmd == 'resto_damage_commit' then
                local call = resto_call('base_class', 'damage', 'Oiii', { luke, 1, 0, 120 }, 'Z')
                call.actor = han
                space.invoke(resto_id, call, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            elseif cmd == 'resto_pvp_setup' then
                local c1 = resto_call('base_class', 'pvpSetAlignedFaction', 'Oi', { han, -615855020 }, 'V')
                c1.actor = han
                space.invoke(resto_id, c1, function(fx) assert(fx and fx:commit()) end)
                local c2 = resto_call('base_class', 'pvpSetAlignedFaction', 'Oi', { luke, 370444368 }, 'V')
                c2.actor = luke
                space.invoke(resto_id, c2, function(fx) assert(fx and fx:commit()) end)
                local c3call = resto_call('base_class', 'pvpMakeDeclared', 'O', { han }, 'V')
                c3call.actor = han
                space.invoke(resto_id, c3call, function(fx) assert(fx and fx:commit()) end)
                local c4 = resto_call('base_class', 'pvpMakeDeclared', 'O', { luke }, 'V')
                c4.actor = luke
                space.invoke(resto_id, c4, function(fx) assert(fx and fx:commit()) end)
            elseif cmd == 'resto_melee_commit' then
                space.invoke(resto_id, {
                    actor = han, kind = 'command',
                    command = resto.commands.meleeHit, target = luke, args = '',
                }, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            elseif cmd == 'resto_get_han_hp' then
                local call = resto_call('base_class', 'getAttrib', 'Oi', { han, 0 }, 'I')
                call.actor = han
                space.invoke(resto_id, call, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:cancel('read-only query'))
                end)
            elseif cmd == 'resto_meal_commit' then
                local call = resto_call('library.buff', 'applyBuff', 'OOs', { luke, han, 'dessert_luilris_mushroom_pie' }, 'Z')
                call.actor = han
                space.invoke(resto_id, call, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            elseif cmd == 'resto_haste_abort' then
                local call = resto_call('library.buff', 'applyBuff', 'OOs', { luke, han, 'adrenalBoost' }, 'Z')
                call.actor = han
                space.invoke(resto_id, call, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:cancel('cancelled buff'))
                end)
            elseif cmd == 'resto_haste_commit' then
                local call = resto_call('library.buff', 'applyBuff', 'OOs', { han, han, 'adrenalBoost' }, 'Z')
                call.actor = han
                space.invoke(resto_id, call, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            elseif cmd == 'c3_cob_commit' then
                space.invoke(core3_id, {
                    actor = luke, kind = 'command',
                    command = c3.commands.centerofbeing, args = '',
                }, function(fx, failed)
                    assert(fx, tostring(failed))
                    for _, eff in fx.effects do
                        if eff.kind == 'buff_applied' then eff.seconds = 5 end
                    end
                    assert(fx:commit())
                end)
            elseif cmd == 'c3_timers' then
                space.invoke(core3_id, { actor = luke, kind = 'timers' }, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            elseif cmd == 'spawn_builder' then
                builder = scene.spawn{
                    template = 'object/tangible/terminal/terminal_character_builder.iff',
                    name = 'Builder',
                    use_label = 'Use',
                    position = { cell = 0, x = 0, y = 0, z = 0, yaw = 0 },
                }
            elseif cmd == 'c3_open_sui' then
                space.invoke(core3_id, {
                    actor = luke, kind = 'menu_select',
                    object = builder, item = '20',
                }, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            end
        end)

        space.on('visitor.sui_reply', function(event)
            if event.data.origin == core3_id then
                space.invoke(core3_id, {
                    actor = event.visitor, kind = 'sui_reply',
                    window = event.data.window,
                    confirmed = event.data.confirmed,
                    row = event.data.row,
                    text = event.data.text or '',
                }, function(fx, failed)
                    assert(fx, tostring(failed))
                    assert(fx:commit())
                end)
            end
        end)
    "#;

    let manifest = "id = 'cross_engine_live'
        attach = [{ script = 'main.luau', to = 'space' }]
        [catalog]
        swg-restoration = [
            'buffs.dessert_luilris_mushroom_pie',
            'buffs.adrenalBoost',
            'commands.meleeHit',
        ]
        core3 = [
            'buffs.FOOD_DISH_TRAVEL_BISCUITS',
            'buffs.centerofbeing',
            'commands.attack',
            'commands.centerofbeing',
        ]";
    let pkg = package(&[("module.toml", manifest), ("main.luau", script)]);
    let runtime = core.start(vec![pkg]).unwrap();

    // Enter Han (Restoration) and Luke (Core3 combat_brawler_master) with 1000/1000/1000 HAM
    let han = core.enter(&runtime, &resto_id, "Han");
    let luke = core.enter(&runtime, &core3_id, "Luke");
    for who in [han, luke] {
        let changes = ["health", "action", "mind"]
            .into_iter()
            .map(|name| AttributeChange {
                name: name.into(),
                shown: Some((1000.0, Some(1000.0))),
                label: None,
            })
            .collect();
        core.act(|m, _| m.show_attributes(ARENA, sg_space::Subject::Visit(who), changes))
            .unwrap();
    }
    // Give Luke his Core3 brawler skills/stats and resync Core3 + Restoration shadows with 1000 HP
    let mut luke_extra = Snapshot::default();
    luke_extra.stats.insert("unarmed_accuracy".into(), 200.0);
    luke_extra.stats.insert("unarmed_damage".into(), 80.0);
    luke_extra
        .stats
        .insert("center_of_being_duration_unarmed".into(), 15.0);
    luke_extra
        .stats
        .insert("unarmed_center_of_being_efficacy".into(), 50.0);
    luke_extra
        .native
        .insert("skills".into(), json!(["combat_brawler_master"]));
    core.snapshot_extras.borrow_mut().insert(luke, luke_extra);
    runtime.reconcile(&resto_id).unwrap();
    runtime.reconcile(&core3_id).unwrap();

    let mut took_resto = Vec::new();
    let mut took_core3 = Vec::new();
    let mut run_on = |origin: &str, galaxy: &str, who: u64, command: &str| -> ProposedEffects {
        let t0 = Instant::now();
        core.command(&runtime, galaxy, who, command);
        let proposed = core.propose(&runtime, origin);
        let dt = t0.elapsed();
        if origin == resto_id {
            took_resto.push(dt);
        } else {
            took_core3.push(dt);
        }
        assert_eq!(proposed.error, None, "{origin} {command}: {proposed:?}");
        assert_eq!(core.rest.take_log(), [""; 0], "{origin} {command}");
        proposed
    };

    let space_hp = |who: u64| -> f32 {
        core.manager.borrow().snapshot(who).unwrap().attributes["health"].current
    };

    // 1. Core3 attack -> Restoration target (Abort first, then Commit with 50% Luau transform!)
    let han_hp_start = space_hp(han);
    let aborted_c3 = run_on(&core3_id, &core3_id, luke, "c3_attack_abort");
    assert!(
        aborted_c3
            .effects
            .iter()
            .any(|e| matches!(e, Effect::AttributeChanged { amount, .. } if *amount < 0.0)),
        "Core3 attack proposed damage: {:?}",
        aborted_c3.effects
    );
    assert_eq!(
        space_hp(han),
        han_hp_start,
        "aborted Core3 attack leaves Han HP untouched"
    );

    let committed_c3 = run_on(&core3_id, &core3_id, luke, "c3_attack_commit");
    let c3_health_dmg: f32 = committed_c3
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::AttributeChanged {
                target,
                attribute,
                amount,
            } if *target == sg_runner::Subject::Visitor(han) && attribute == "health" => {
                Some(*amount)
            }
            _ => None,
        })
        .sum();
    assert!(
        c3_health_dmg < 0.0,
        "expected Core3 health damage on Han: {:?}",
        committed_c3.effects
    );
    let expected_halved = (c3_health_dmg / 2.0).ceil();
    assert!(
        (space_hp(han) - (han_hp_start + expected_halved)).abs() < 0.5,
        "Space Han HP {} expected {}",
        space_hp(han),
        han_hp_start + expected_halved
    );
    // Query Han's health directly on the live Restoration Runner to prove cross-Runner SyncShadow!
    let resto_hp_reply = run_on(&resto_id, &resto_id, han, "resto_get_han_hp");
    let resto_han_hp = resto_hp_reply
        .effects
        .iter()
        .find_map(|e| match e {
            Effect::Custom { name, data, .. } if name == "script_result" => data.as_f64(),
            _ => None,
        })
        .expect("Restoration getAttrib(Han, health)");
    assert!(
        (resto_han_hp - f64::from(space_hp(han))).abs() <= 1.0,
        "Restoration Runner shadow of Han ({resto_han_hp}) matches Space ({})",
        space_hp(han)
    );
    eprintln!(
        "combat Core3 -> Restoration: Core3 proposed {c3_health_dmg} health dmg, Luau transform halved to \
         {expected_halved}, Empire Han HP = {}, synced live to Restoration Runner shadow = {resto_han_hp}",
        space_hp(han)
    );

    // 2. Restoration attack & damage -> Core3 target!
    // 2a. Real Restoration PvP + meleeHit combat command against Core3 Luke
    core.command(&runtime, &resto_id, han, "resto_pvp_setup");
    for _ in 0..4 {
        let p = core.propose(&runtime, &resto_id);
        assert_eq!(p.error, None);
    }
    let melee = run_on(&resto_id, &resto_id, han, "resto_melee_commit");
    assert!(
        melee
            .effects
            .iter()
            .any(|e| matches!(e, Effect::Custom { name, .. } if name == "combat_action")),
        "Restoration meleeHit emitted combat_action: {:?}",
        melee.effects
    );
    // 2b. Real Restoration base_class.damage(-120 health) -> Core3 Luke
    let luke_hp_start = space_hp(luke);
    let resto_dmg = run_on(&resto_id, &resto_id, han, "resto_damage_commit");
    assert!(
        resto_dmg.effects.iter().any(|e| matches!(
            e,
            Effect::AttributeChanged { target, attribute, amount }
                if *target == sg_runner::Subject::Visitor(luke) && attribute == "health" && (*amount + 120.0).abs() < 0.5
        )),
        "Restoration damage proposed -120 health on Luke: {:?}",
        resto_dmg.effects
    );
    assert!((space_hp(luke) - (luke_hp_start - 120.0)).abs() < 0.5);
    eprintln!(
        "combat Restoration -> Core3: Restoration meleeHit executed real Java combat + base_class.damage(-120) \
         dropped Core3 Luke HP {} -> {} (synced to Core3 Runner)",
        luke_hp_start,
        space_hp(luke)
    );

    // 3. Cross-galaxy buffs, Transformers, capability firewall, Abort rollback & Core3 timers!
    core.sent.take();
    let meal = run_on(&resto_id, &resto_id, han, "resto_meal_commit");
    assert!(meal
        .effects
        .iter()
        .any(|e| matches!(e, Effect::BuffApplied { .. })));
    let resto_seen = core.seen_by(&resto_id);
    let core3_seen = core.seen_by(&core3_id);
    let resto_meal_crc = resto_cat.buffs["dessert_luilris_mushroom_pie"].crc;
    let core3_biscuits_crc = core3_cat.buffs["FOOD_DISH_TRAVEL_BISCUITS"].crc;
    assert!(
        states(&resto_seen).iter().any(|s| s.visit_id == luke
            && s.buff_crc == resto_meal_crc
            && (s.seconds - 1800.0).abs() < 5.0),
        "Restoration client sees native meal CRC for 1800s: {resto_seen:?}"
    );
    assert!(
        states(&core3_seen)
            .iter()
            .any(|s| s.visit_id == luke && s.buff_crc == core3_biscuits_crc),
        "Core3 client sees translated FOOD_DISH_TRAVEL_BISCUITS CRC: {core3_seen:?}"
    );
    eprintln!(
        "buff Restoration -> Core3: dessert_luilris_mushroom_pie doubled to 1800s; Restoration sees {resto_meal_crc:#010x}, \
         Core3 sees translated FOOD_DISH_TRAVEL_BISCUITS {core3_biscuits_crc:#010x}"
    );

    // Aborted Restoration buff leaves nothing
    core.sent.take();
    let haste = run_on(&resto_id, &resto_id, han, "resto_haste_abort");
    assert!(haste
        .effects
        .iter()
        .any(|e| matches!(e, Effect::BuffApplied { .. })));
    assert_eq!(core.sent.take(), []);

    // Committed Restoration-only `adrenalBoost` (untranslated) -> shown on Restoration, firewalled on Core3!
    core.sent.take();
    let _ = core.manager.borrow_mut().take_blocked();
    let haste_ok = run_on(&resto_id, &resto_id, han, "resto_haste_commit");
    assert!(haste_ok
        .effects
        .iter()
        .any(|e| matches!(e, Effect::BuffApplied { buff, .. } if buff.name == "adrenalBoost")));
    let resto_haste_crc = resto_cat.buffs["adrenalBoost"].crc;
    assert!(
        states(&core.seen_by(&resto_id))
            .iter()
            .any(|s| s.visit_id == han && s.buff_crc == resto_haste_crc),
        "Restoration client sees native adrenalBoost CRC"
    );
    assert!(
        !states(&core.seen_by(&core3_id))
            .iter()
            .any(|s| s.buff_crc == resto_haste_crc),
        "Core3 client MUST NOT receive unknown Restoration-only CRC"
    );
    let blocked = core.manager.borrow_mut().take_blocked();
    assert!(
        blocked.iter().any(|b| b.origin_galaxy_id == core3_id),
        "Capability firewall logged blocked Restoration-only buff for Core3: {blocked:?}"
    );
    eprintln!(
        "capability firewall: Restoration-only adrenalBoost ({resto_haste_crc:#010x}) shown on Restoration, \
         blocked cleanly for Core3 ({blocked:?})"
    );

    // Core3 `centerofbeing` buff (CRC 0x599710e6 exists natively in BOTH Core3 & Restoration!)
    core.sent.take();
    let cob = run_on(&core3_id, &core3_id, luke, "c3_cob_commit");
    assert!(cob
        .effects
        .iter()
        .any(|e| matches!(e, Effect::BuffApplied { buff, .. } if buff.name == "centerofbeing")));
    let core3_cob_crc = core3_cat.buffs["centerofbeing"].crc;
    let c3_seen = core.seen_by(&core3_id);
    let r_seen = core.seen_by(&resto_id);
    assert!(
        states(&c3_seen)
            .iter()
            .any(|s| s.visit_id == luke && s.buff_crc == core3_cob_crc),
        "Core3 client sees native centerofbeing CRC: {c3_seen:?}"
    );
    assert!(
        states(&r_seen)
            .iter()
            .any(|s| s.visit_id == luke && s.buff_crc == core3_cob_crc),
        "Restoration client also sees shared native centerOfBeing CRC: {r_seen:?}"
    );
    // Fire Core3 deterministic timers to expire `centerofbeing`!
    let mut expired = run_on(&core3_id, &core3_id, luke, "c3_timers");
    if !expired
        .effects
        .iter()
        .any(|e| matches!(e, Effect::BuffRemoved { buff, .. } if buff.name == "centerofbeing"))
    {
        expired = run_on(&core3_id, &core3_id, luke, "c3_timers");
    }
    assert!(
        expired
            .effects
            .iter()
            .any(|e| matches!(e, Effect::BuffRemoved { buff, .. } if buff.name == "centerofbeing")),
        "Core3 timer expired centerofbeing: {:?}",
        expired.effects
    );
    assert!(
        expired
            .effects
            .iter()
            .any(|e| matches!(e, Effect::FlyText { text, .. } if text == "-Center-")),
        "Core3 live Buff endFlyText `-Center-` survived CommitDelta duration edit: {:?}",
        expired.effects
    );
    eprintln!(
        "buff Core3 -> both + timers: centerofbeing ({core3_cob_crc:#010x}) shown natively on both Core3 & Restoration, \
         expired deterministically with `-Center-`"
    );

    // 4. Non-combat Core3 SUI flow through Empire SpaceManager (`menu_select` -> `SuiOpen` -> `SuiResponse` -> `sui_reply`)
    core.command(&runtime, &core3_id, luke, "spawn_builder");
    // Sync the spawned CharacterBuilder terminal object shadow onto Core3 Runner.
    let builder_id = core
        .rest
        .take_log()
        .into_iter()
        .find_map(|l| {
            l.strip_prefix("builder=")
                .and_then(|s| s.parse::<u64>().ok())
        })
        .unwrap_or(1);
    core.sync_shadow(
        &core3_id,
        vec![ShadowPatch::Enter {
            subject: sg_runner::Subject::Object(builder_id),
            name: "Builder".into(),
            home: core3_id.clone(),
            snapshot: Some(Snapshot {
                template: Some("object/tangible/terminal/terminal_character_builder.iff".into()),
                ..Default::default()
            }),
        }],
    )
    .unwrap();
    core.sent.take();
    let sui1 = run_on(&core3_id, &core3_id, luke, "c3_open_sui");
    assert!(
        sui1.effects
            .iter()
            .any(|e| matches!(e, Effect::WindowOpened { items, .. } if !items.is_empty())),
        "Core3 CharacterBuilder opened SUI list: {:?}",
        sui1.effects
    );
    let sui_open_frame = core
        .seen_by(&core3_id)
        .into_iter()
        .find_map(|p| match p {
            Payload::SuiOpen(open) => Some(open),
            _ => None,
        })
        .expect("Luke's client received SuiOpen");
    assert!(
        sui_open_frame
            .items
            .iter()
            .any(|i| i == "Jump to Lightspeed"),
        "{sui_open_frame:?}"
    );

    // Luke picks row 0 ("Jump to Lightspeed") from his client!
    core.sent.take();
    let reply = SuiResponse {
        sui_id: sui_open_frame.sui_id,
        button: SuiButton::Ok as i32,
        selected_index: Some(0),
        input_text: String::new(),
    };
    let outcome = core
        .manager
        .borrow_mut()
        .sui_response(&core3_id, luke, reply)
        .unwrap();
    if let Some(answer) = outcome.custom_event {
        let window = answer.runner_window.expect("Runner SUI window");
        runtime.event(Event {
            name: "visitor.sui_reply".into(),
            visitor: Some(answer.visit_id),
            object: None,
            data: json!({
                "origin": window.origin_galaxy_id,
                "window": window.window,
                "confirmed": answer.button == SuiButton::Ok,
                "row": answer.selected_row,
                "text": answer.input_text,
            })
            .into(),
        });
    }
    let sui2 = core.propose(&runtime, &core3_id);
    assert_eq!(sui2.error, None);
    let sui2_open = core
        .seen_by(&core3_id)
        .into_iter()
        .find_map(|p| match p {
            Payload::SuiOpen(open) => Some(open),
            _ => None,
        })
        .expect("Luke's client received sub-menu SuiOpen");
    assert!(
        sui2_open.items.iter().any(|i| i == "Ship Deeds"),
        "{sui2_open:?}"
    );
    eprintln!(
        "non-combat SUI: Core3 CharacterBuilder opened {:?} -> client picked row 0 -> sub-menu {:?}",
        sui_open_frame.items, sui2_open.items
    );

    took_resto.sort();
    took_core3.sort();
    eprintln!(
        "RTT summary:\n  Restoration ({} invokes): min {:?}, median {:?}, max {:?}\n  Core3 ({} invokes): min {:?}, median {:?}, max {:?}",
        took_resto.len(), took_resto[0], took_resto[took_resto.len() / 2], took_resto[took_resto.len() - 1],
        took_core3.len(), took_core3[0], took_core3[took_core3.len() / 2], took_core3[took_core3.len() - 1],
    );
    eprintln!("CROSS-ENGINE LIVE OK");
}

/// So that [`sg_runner_live_tcp`] itself is known to work.
#[test]
fn the_live_check_goes_through_with_the_stand_in() {
    let dump = pinned("restoration").to_dump();
    let catalog = || CatalogSnapshot::from_dump(&dump).unwrap();
    let (address, world) = stand_in(catalog().into());
    let trial = try_runner(&address.to_string(), catalog(), "ember_ward").unwrap();
    assert_eq!(trial.proposed.error, None);
    assert_eq!(trial.lasting, 1);
    assert!(trial.log.iter().any(|line| line.contains("committed 2")));
    let world = world.lock().unwrap();
    let visitor = &world.shadows[&trial.proposed.effects[0].target()];
    assert!(visitor.buffs.contains_key("ember_ward"));
}

/// To answer at all is not enough, as a Runner that cannot run anything does that as well.
#[test]
fn the_live_check_fails_if_the_runner_does_not_run_its_timers() {
    let catalog = pinned("restoration");
    let refuses_the_second = |answer| match answer {
        Message::ProposedEffects(proposed) if proposed.tx_id == 2 => {
            Message::ProposedEffects(ProposedEffects {
                tx_id: 2,
                error: Some("there is no such shadow".into()),
                ..ProposedEffects::default()
            })
        }
        other => other,
    };
    let (address, _) = stand_in_that(catalog.clone(), refuses_the_second);
    let loaded = CatalogSnapshot::from_dump(&catalog.to_dump()).unwrap();
    let trial = try_runner(&address.to_string(), loaded, "ember_ward");
    let error = trial.err().unwrap();
    assert!(error.contains("there is no such shadow"), "{error}");
}

impl Core {
    /// What the Runner of `origin` was sent, by kind: a commit, an abort, a resync, or something to run.
    fn told(&self, origin: &str, count: usize) -> Vec<&'static str> {
        self.wait_for(origin, |world| {
            let told = world.received.iter().filter_map(|message| match message {
                Message::CommitDelta(_) => Some("commit"),
                Message::Abort(_) => Some("abort"),
                Message::SyncShadow(sync) if sync.resync => Some("resync"),
                Message::Invoke(_) => Some("invoke"),
                _ => None,
            });
            let told: Vec<_> = told.collect();
            (told.len() >= count).then_some(told)
        })
    }

    /// The names of the buffs that the last resync told a Runner of.
    fn resynced_buffs(&self, origin: &str) -> Vec<String> {
        self.wait_for(origin, |world| {
            let resyncs = world.received.iter().filter_map(|message| match message {
                Message::SyncShadow(sync) if sync.resync => Some(&sync.patches),
                _ => None,
            });
            let buffs = resyncs.last()?.iter().filter_map(|patch| match patch {
                ShadowPatch::Apply { effect } => effect.symbol().map(|symbol| symbol.name.clone()),
                _ => None,
            });
            Some(buffs.collect())
        })
    }
}

#[test]
fn what_waits_behind_a_commit_that_was_missed_runs_only_on_shadows_that_have_it() {
    let core = Core::new();
    let runtime = core.start(vec![commit_of(""), bridge()]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    core.command(&runtime, "core3", luke, "aim");
    *core.failing.borrow_mut() = Some("commit".into());
    core.propose(&runtime, "restoration");
    // Nobody had to ask for the shadows to be told anew, as something waited for that.
    let told = core.told("restoration", 4);
    assert_eq!(told, ["invoke", "abort", "resync", "invoke"]);
    assert_eq!(core.resynced_buffs("restoration"), ["ember_ward"]);
    core.propose(&runtime, "restoration");
    assert_eq!(core.told("restoration", 5)[4], "commit");
}

/// The space does not know what a script has put on a shadow by itself, so that the script has to say it
/// again before anything runs there.
#[test]
fn what_waits_runs_only_once_scripts_have_put_back_what_they_projected() {
    let marks = with_symbols(
        "marks",
        "local luke
         space.on('visitor.entered', function(event) luke = event.visitor end)
         space.on('runner.reconciled', function(event)
             space.emit('told_anew', { origin = event.data.origin })
         end)
         space.on('marks/told_anew', function(event)
             space.project(event.data.origin,
                 { kind = 'custom', target = luke, name = 'marked', data = {} })
         end)",
    );
    let core = Core::new();
    let runtime = core.start(vec![commit_of(""), marks]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    core.command(&runtime, "core3", luke, "aim");
    *core.failing.borrow_mut() = Some("commit".into());
    core.propose(&runtime, "restoration");
    core.told("restoration", 4);
    let log = core.rest.take_log().join("\n");
    let is_marked = |sync: &sg_runner::SyncShadow| {
        let mut effects = sync.patches.iter().filter_map(|patch| match patch {
            ShadowPatch::Apply { effect } => Some(effect),
            _ => None,
        });
        effects.any(|effect| matches!(effect, Effect::Custom { name, .. } if name == "marked"))
    };
    let order = core.wait_for("restoration", |world| {
        let messages = world.received.iter().filter_map(|message| match message {
            Message::SyncShadow(sync) if sync.resync => Some("resync"),
            Message::SyncShadow(sync) if is_marked(sync) => Some("mark"),
            Message::Invoke(_) => Some("invoke"),
            _ => None,
        });
        Some(messages.collect::<Vec<_>>())
    });
    assert_eq!(order, ["invoke", "resync", "mark", "invoke"], "{log}");
}

/// A Runner is told anew at the end of whatever happened, when little may be left of the bounds on that.
#[test]
fn what_waits_does_not_run_if_scripts_are_cut_off_as_they_put_back_what_they_projected() {
    const STEPS: usize = 40;
    let marks = with_symbols(
        "marks",
        "local luke
         space.on('visitor.entered', function(event) luke = event.visitor end)
         space.on('arena/noise', function() end)
         space.on('runner.reconciled', function() end)
         space.on('runner.reconciled', function(event)
             space.emit('told_anew', { origin = event.data.origin })
         end)
         space.on('marks/told_anew', function(event)
             space.project(event.data.origin,
                 { kind = 'custom', target = luke, name = 'marked', data = {} })
         end)",
    );
    let order = |world: &World| {
        let messages = world.received.iter().filter_map(|message| match message {
            Message::SyncShadow(sync) if sync.resync => Some("resync"),
            Message::SyncShadow(sync) => {
                let is_mark = |patch: &ShadowPatch| matches!(patch, ShadowPatch::Apply { .. });
                sync.patches.iter().any(is_mark).then_some("mark")
            }
            Message::Invoke(_) => Some("invoke"),
            _ => None,
        });
        messages.collect::<Vec<_>>()
    };
    let mut cut_off = 0;
    // From enough room for everything to none for the event itself.
    let most = STEPS + 1;
    for noise in STEPS - 8..=most {
        let settle = format!("for i = 1, {noise} do space.emit('noise', {{}}) end");
        let core = Core::new();
        let limits = Limits {
            cycle_steps: STEPS,
            ..Limits::default()
        };
        let packages = program(vec![commit_of(&settle), marks.clone()]);
        let runtime = Runtime::start(packages, core.clone(), limits, ARENA).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        core.command(&runtime, "core3", luke, "aim");
        core.command(&runtime, "core3", luke, "aim");
        *core.failing.borrow_mut() = Some("commit".into());
        core.propose(&runtime, "restoration");
        let log = core.rest.take_log().join("\n");
        let is_cut_off = log.contains("nothing runs there until they do");
        cut_off += usize::from(is_cut_off);
        assert!(is_cut_off || noise < most, "{noise}: {log}");
        if is_cut_off {
            assert!(!core.is_busy("restoration"), "{noise}: {log}");
            // The next thing that happens has room for it, whatever that is.
            core.command(&runtime, "core3", luke, "look");
        }
        let told = core.wait_for("restoration", |world| {
            let told = order(world);
            let invoked = told.iter().filter(|kind| **kind == "invoke").count();
            (invoked == 2).then_some(told)
        });
        let whole = ["resync", "mark", "invoke"];
        assert!(told.ends_with(&whole), "{noise}: {told:?}");
        let resyncs = told.iter().filter(|kind| **kind == "resync").count();
        assert_eq!(resyncs, 1 + usize::from(is_cut_off), "{noise}: {told:?}");
    }
    assert!((1..9).contains(&cut_off), "{cut_off}");
}

/// A handler that takes too long, or does too much at once, has not put back everything either.
#[test]
fn what_waits_does_not_run_if_a_script_is_broken_off_as_it_puts_back_what_it_projected() {
    for overdo in [
        "while true do end",
        "for i = 1, 1000 do space.emit('noise', {}) end",
    ] {
        let marks = with_symbols(
            "marks",
            &format!(
                "local luke
                 local is_first = true
                 space.on('visitor.entered', function(event) luke = event.visitor end)
                 space.on('runner.reconciled', function(event)
                     if is_first then
                         is_first = false
                         {overdo}
                     end
                     space.project(event.data.origin,
                         {{ kind = 'custom', target = luke, name = 'marked', data = {{}} }})
                 end)"
            ),
        );
        let core = Core::new();
        let runtime = core.start(vec![commit_of(""), marks]).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        core.command(&runtime, "core3", luke, "aim");
        core.command(&runtime, "core3", luke, "aim");
        *core.failing.borrow_mut() = Some("commit".into());
        core.propose(&runtime, "restoration");
        assert!(!core.is_busy("restoration"), "{overdo}");
        // By then the package can do something again.
        core.clock.set(core.clock.get() + Duration::from_secs(4));
        core.command(&runtime, "core3", luke, "look");
        assert!(core.is_busy("restoration"), "{overdo}");
        assert_eq!(
            core.told("restoration", 5),
            ["invoke", "abort", "resync", "resync", "invoke"]
        );
    }
}

/// So it is with a script that runs out of memory, or whose package has used up its share of the CPU by the
/// time it returns and is stopped, with what it was still to do.
#[test]
fn what_waits_does_not_run_if_memory_or_a_share_of_the_cpu_runs_out_before_all_is_put_back() {
    let limits = Limits {
        call_time: Duration::from_secs(20),
        cycle_time: Duration::from_secs(20),
        cpu_burst: Duration::from_millis(100),
        ..Limits::default()
    };
    for (overdo, reason) in [
        (
            "local t = {} while true do t[#t + 1] = ('x'):rep(1e6) .. #t end",
            "memory",
        ),
        (
            "local n = 0 for i = 1, 2e7 do n = (n + i) % 7 end",
            "is stopped until the space restarts",
        ),
    ] {
        let marks = with_symbols(
            "marks",
            &format!(
                "local luke
                 local is_first = true
                 space.on('visitor.entered', function(event) luke = event.visitor end)
                 space.on('runner.reconciled', function(event)
                     if is_first then
                         is_first = false
                         {overdo}
                     end
                     space.emit('told_anew', {{ origin = event.data.origin }})
                 end)
                 space.on('marks/told_anew', function(event)
                     space.project(event.data.origin,
                         {{ kind = 'custom', target = luke, name = 'marked', data = {{}} }})
                 end)"
            ),
        );
        let core = Core::new();
        let packages = program(vec![commit_of(""), marks]);
        let runtime = Runtime::start(packages, core.clone(), limits, ARENA).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        core.command(&runtime, "core3", luke, "aim");
        core.command(&runtime, "core3", luke, "aim");
        *core.failing.borrow_mut() = Some("commit".into());
        core.propose(&runtime, "restoration");
        let log = core.rest.take_log().join("\n");
        assert!(log.contains(reason), "{overdo}: {log}");
        assert!(!core.is_busy("restoration"), "{overdo}: {log}");
        core.command(&runtime, "core3", luke, "look");
        assert!(core.is_busy("restoration"), "{overdo}");
        assert_eq!(
            core.told("restoration", 5),
            ["invoke", "abort", "resync", "resync", "invoke"]
        );
    }
}

/// Whether scripts got through with what they put back has nothing to do with what was broken off before.
#[test]
fn what_waits_runs_if_only_the_script_that_lost_the_commit_was_broken_off() {
    let marks = with_symbols(
        "marks",
        "local luke
         space.on('visitor.entered', function(event) luke = event.visitor end)
         space.on('runner.reconciled', function(event)
             space.project(event.data.origin,
                 { kind = 'custom', target = luke, name = 'marked', data = {} })
             print('put back')
         end)",
    );
    let core = Core::new();
    let settle = arena("fx:commit() while true do end");
    let runtime = core.start(vec![settle, marks]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    core.command(&runtime, "core3", luke, "aim");
    *core.failing.borrow_mut() = Some("commit".into());
    core.propose(&runtime, "restoration");
    let log = core.rest.take_log().join("\n");
    assert!(log.contains("the script takes too long"), "{log}");
    assert!(log.contains("put back"), "{log}");
    assert!(core.is_busy("restoration"), "{log}");
    let told = core.told("restoration", 4);
    assert_eq!(told, ["invoke", "abort", "resync", "invoke"]);
}

#[test]
fn shadows_are_told_anew_with_what_an_open_transaction_comes_to() {
    let core = Core::new();
    let runtime = core.start(vec![commit_of(""), bridge()]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.command(&runtime, "core3", luke, "aim");
    runtime.reconcile("restoration").unwrap();
    // Nothing else runs until that is through.
    core.rest.take_log();
    core.command(&runtime, "core3", luke, "aim");
    let log = core.rest.take_log().join("\n");
    assert!(log.contains("is still open"), "{log}");
    assert_eq!(core.told("restoration", 1), ["invoke"]);

    core.propose(&runtime, "restoration");
    let told = core.told("restoration", 3);
    assert_eq!(told, ["invoke", "commit", "resync"]);
    assert_eq!(core.resynced_buffs("restoration"), ["ember_ward"]);
    let shadow = core.shadow("restoration", luke);
    assert_eq!(shadow.buffs, [("ember_ward".into(), 6.0)].into());
    core.shield(&runtime, luke);

    // A transaction that ends because its time is over counts as well.
    core.command(&runtime, "core3", luke, "aim");
    runtime.reconcile("restoration").unwrap();
    core.clock.set(runtime.next_timer().unwrap());
    runtime.run_timers(core.clock.get());
    let told = core.told("restoration", 8);
    assert_eq!(told[5..], ["invoke", "abort", "resync"]);
}

#[test]
fn a_space_that_changes_after_the_preparation_commits_nothing() {
    let heal = "table.insert(fx.effects, { kind = 'attribute_changed', attribute = 'health',
                                           target = fx.effects[1].target, amount = 30 })";
    let core = Core::new();
    let runtime = core.start(vec![commit_of(heal), bridge()]).unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.shows_health(luke, 95.0, 100.0);
    core.sent.take();
    *core.failing.borrow_mut() = Some("change".into());
    let tx_id = core.shield(&runtime, luke);
    assert!(matches!(
        core.end_of("restoration", tx_id),
        Message::Abort(_)
    ));
    let log = core.rest.take_log().join("\n");
    assert!(log.contains("has changed since"), "{log}");
    let health = || core.manager.borrow().snapshot(luke).unwrap().attributes["health"].current;
    assert_eq!(health(), 50.0);
    assert_eq!(core.manager.borrow().lasting(ARENA, core.time()), []);
    assert_eq!(states(&core.seen_by("core3")), []);

    // The next one counts from what is there now.
    let tx_id = core.shield(&runtime, luke);
    let healed = attribute(luke, "health", 30.0);
    assert_eq!(core.delta_of("restoration", tx_id).last(), Some(&healed));
    assert_eq!(health(), 80.0);
}

/// One package directs the shield at another player, and a module that only some bring edits it later.
#[test]
fn a_redirected_effect_goes_through_the_modules_of_whom_it_is_about_by_then() {
    const TRIPLES: &str = "restoration.server.script.triples.v1";
    for direction in ["effects", "projection"] {
        let redirect = with_symbols(
            "community.ada.server.script.redirect.v1",
            &format!(
                "local han
                 space.on('visitor.entered', function(event)
                     if event.visitor.name == 'Han' then han = event.visitor end
                 end)
                 space.transform('{direction}', {{ from = 'restoration' }}, function(effect, way)
                     if effect.kind == 'buff_applied' and way.to ~= 'core3'
                         or '{direction}' == 'effects' then
                         effect.target = han
                     end
                 end)"
            ),
        );
        let triples = package(&[
            (
                "module.toml",
                &format!(
                    "id = '{TRIPLES}'
                     origin_bound = true
                     attach = [{{ script = 'main.luau', to = 'space' }}]"
                ),
            ),
            (
                "main.luau",
                &format!(
                    "space.transform('{direction}', {{ to = 'restoration' }}, function(effect, way)
                         assert(way.to == 'restoration')
                         if effect.kind == 'buff_applied' then effect.seconds *= 7 end
                     end)"
                ),
            ),
        ]);
        for (of_luke, of_han, seconds) in [
            (&[TRIPLES][..], &[][..], 6.0),
            (&[][..], &[TRIPLES][..], 42.0),
        ] {
            let core = Core::new();
            let runtime = core
                .start(vec![redirect.clone(), triples.clone(), commit_of("")])
                .unwrap();
            let luke = core.enter_with(&runtime, "core3", "Luke", &[], of_luke);
            let han = core.enter_with(&runtime, "restoration", "Han", &[], of_han);
            let tx_id = core.shield(&runtime, luke);
            let told = core.delta_of("restoration", tx_id);
            let Effect::BuffApplied {
                target,
                seconds: told,
                ..
            } = told[0]
            else {
                panic!("the buff comes first");
            };
            let expected = (sg_runner::Subject::Visitor(han), seconds);
            assert_eq!((target, told), expected, "{direction} {of_luke:?}");
        }
    }
}

#[test]
fn what_a_transform_replaces_stays_charged() {
    let script = "space.transform('effects', {}, function(effect)
                      if effect.kind == 'buff_applied' then return end
                      return { kind = 'custom', target = effect.target, name = 'note',
                               data = { text = string.rep('x', 60000) } }
                  end)";
    // What each of them hands on is no larger than what it was given.
    for (packages, is_fine) in [(1, true), (15, false)] {
        let core = Core::new();
        let grows = (0..packages).map(|index| with_symbols(&format!("grows{index}"), script));
        let all = std::iter::once(commit_of("if not fx then print(failed) return end"));
        let runtime = core.start(all.chain(grows).collect()).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        let tx_id = core.shield(&runtime, luke);
        let end = core.end_of("restoration", tx_id);
        assert_eq!(matches!(end, Message::CommitDelta(_)), is_fine);
        let log = core.rest.take_log().join("\n");
        assert_eq!(
            log.contains("a transaction comes to no more than"),
            !is_fine
        );
    }
}

/// What a transform is not for counts as much as what it makes of the rest.
#[test]
fn effects_that_a_transform_passes_over_count_towards_the_most_there_can_be() {
    const COPIES: &str = "restoration.server.script.copies.v1";
    for (copies, own_first, is_fine) in [
        (255, true, true),
        (256, true, false),
        (255, false, true),
        (256, false, false),
    ] {
        let order = if own_first { "han, luke" } else { "luke, han" };
        let splits = with_symbols(
            "community.ada.server.script.splits.v1",
            &format!(
                "local luke, han
                 space.on('visitor.entered', function(event)
                     if event.visitor.name == 'Han' then han = event.visitor
                     else luke = event.visitor end
                 end)
                 space.transform('projection', {{ to = 'restoration' }}, function(effect)
                     local all = {{}}
                     for _, target in {{ {order} }} do
                         table.insert(all, {{ kind = 'custom', target = target, name = 'mark',
                                              data = {{}} }})
                     end
                     return all
                 end)
                 space.on('visitor.command', function(event)
                     print(pcall(space.project, 'restoration',
                         {{ kind = 'custom', target = luke, name = 'mark', data = {{}} }}))
                 end)"
            ),
        );
        let grows = package(&[
            (
                "module.toml",
                &format!(
                    "id = '{COPIES}'
                     origin_bound = true
                     attach = [{{ script = 'main.luau', to = 'space' }}]"
                ),
            ),
            (
                "main.luau",
                &format!(
                    "space.transform('projection', {{ to = 'restoration' }}, function(effect)
                         local all = {{}}
                         for i = 1, {copies} do all[i] = effect end
                         return all
                     end)"
                ),
            ),
        ]);
        let core = Core::new();
        let runtime = core.start(vec![splits, grows]).unwrap();
        let luke = core.enter(&runtime, "core3", "Luke");
        core.enter_with(&runtime, "restoration", "Han", &[], &[COPIES]);
        core.rest.take_log();
        core.command(&runtime, "core3", luke, "aim");
        let log = core.rest.take_log().join("\n");
        let context = format!("{copies} {order}: {log}");
        assert_eq!(log.contains("true true"), is_fine, "{context}");
        assert_eq!(log.contains("more than 256 effects"), !is_fine, "{context}");
    }
}

/// Whatever comes after the first thing that is too much is not even looked at.
#[test]
fn lists_are_measured_while_they_are_read() {
    let large = "local all = {}
                 for i = 1, 40 do
                     all[i] = { kind = 'message', target = target, text = string.rep('x', 30000) }
                 end
                 all[41] = 5";
    let many = "local all = {} for i = 1, 100000 do all[i] = 5 end";
    for (list, expected) in [
        (large, "a transaction comes to no more than"),
        (many, "256 effects"),
    ] {
        let commit =
            format!("local target = fx.effects[1].target {list} fx.effects = all fx:commit()");
        let commits = vec![arena(&commit)];
        let transform = format!(
            "space.transform('effects', {{}}, function(effect)
                 local target = effect.target {list} return all
             end)"
        );
        let settles = arena("if not fx then print(failed) return end fx:commit()");
        for packages in [commits, vec![settles, with_symbols("grows", &transform)]] {
            let core = Core::new();
            let runtime = core.start(packages).unwrap();
            let luke = core.enter(&runtime, "core3", "Luke");
            let tx_id = core.shield(&runtime, luke);
            let end = core.end_of("restoration", tx_id);
            assert!(matches!(end, Message::Abort(_)));
            let log = core.rest.take_log().join("\n");
            assert!(log.contains(expected), "{log}");
            assert!(!log.contains("this is no effect"), "{log}");
        }
    }
}

/// Freezing a proposal table does not break `fx:commit()` atomicity, and `fx.next_timer` reflects
/// buff durations edited by a proposal transform before commit.
#[test]
fn frozen_proposal_commit_stays_atomic_and_reconciles_transformed_next_timer() {
    let extend = "space.transform('effects', { from = 'restoration' }, function(effect)
                      if effect.kind == 'buff_applied' then effect.seconds = 30 end
                  end)";
    let script = "assert(fx.next_timer == 2, 'raw next_timer before commit: ' .. tostring(fx.next_timer))
                  table.freeze(fx)
                  assert(fx:commit(), 'frozen fx:commit() must succeed atomically')
                  assert(fx.next_timer == 30, 'reconciled next_timer after commit: ' .. tostring(fx.next_timer))
                  print('FROZEN_AND_TRANSFORMED_OK')";
    let rest_catalog = pinned("restoration");
    let (rest_addr, rest_world) = stand_in_that(rest_catalog.clone(), |answer| match answer {
        Message::ProposedEffects(mut proposed) => {
            proposed.next_timer_ms = Some(2_000);
            Message::ProposedEffects(proposed)
        }
        other => other,
    });
    let core3_catalog = pinned("core3");
    let core = Core::with(
        vec![rest_catalog.clone(), core3_catalog.clone()],
        [
            (
                "restoration".to_owned(),
                Link::to(rest_addr, &rest_catalog, rest_world, Duration::from_secs(2)).unwrap(),
            ),
            (
                "core3".to_owned(),
                Link::new(&core3_catalog, core3_catalog.clone()).unwrap(),
            ),
        ]
        .into(),
    );
    let runtime = core
        .start(vec![
            arena(script),
            with_symbols("extend", extend),
            bridge(),
        ])
        .unwrap();
    let luke = core.enter(&runtime, "core3", "Luke");
    core.rest.take_log();
    let tx_id = core.shield(&runtime, luke);
    let end = core.end_of("restoration", tx_id);
    assert!(matches!(end, Message::CommitDelta(_)), "{end:?}");
    let log = core.rest.take_log().join("\n");
    assert!(log.contains("FROZEN_AND_TRANSFORMED_OK"), "{log}");
}
