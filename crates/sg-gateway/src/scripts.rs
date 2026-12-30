//! Runs the scripts of Shared Spaces next to them.
//!
//! Each Shared Space with scripts has a thread for them. The space tells it what happened through a
//! [`JobQueue`], which never makes anyone wait, and the scripts act on the space through
//! [`SpaceHost`], which holds the lock on the spaces only for as long as one action takes. So scripts
//! that are slow or stuck delay nothing but themselves.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::io::BufReader;
use std::net::TcpStream;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::rc::Rc;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::Instant;

use sg_collision::{Aabb, Area, Bounds, Ground, Outside, SceneCollision, Vec3};
use sg_modules::ASSETS_CLASSIC_BASE_V1;
use sg_proto::{
    ActionShown, ErrorCode, ErrorResponse, FlightPose, OriginCall, OriginRule, Rotation,
    RuleNumber, SceneEntity, ScenePerformance, StateShown, SuiButton, TableLookup, Transform,
    Vector3,
};
use sg_runner::{
    AgreedEffect, Call, CatalogSnapshot, Effect, Message, ProposedEffects, ShadowPatch, Snapshot,
};
use sg_script::{
    Action, Attribute, Change, Event, Flight, FlightPlace, Host, HostError, Limits, OriginReply,
    OriginRequest, Performance, Performer, Place, Placed, PlacedScript, Presence, Program, Rule,
    Rules, Runtime, SceneInfo, SceneKind, Spawn, StartError, Subject, VisitorInfo, Window,
    WindowAnswer, WindowKind,
};
use sg_space::{
    posture_name, AttributeChange, CustomSuiEvent, Delivery, EntityChange, OriginAnswer, RuleSet,
    Shot, SpaceEvent, SpaceManager, SuiPrompt,
};

use crate::questions::is_asked;
use crate::runners::{RunnerEndpoint, ShutdownSignal, SpaceRunners};
use crate::spaces::{lock, Clock, State};
use crate::trial::{recorded, Record};

/// Most jobs that wait for the scripts of one space. More are left out, except for those that scripts
/// cannot do without. There are only as many of these as there are visitors, windows and calls to galaxies.
const MAX_QUEUED_JOBS: usize = 1024;
/// Most decoded Origin Runner frames and bytes buffered in one space's queue before disconnecting.
const MAX_QUEUED_RUNNER_MESSAGES: usize = 64;
const MAX_QUEUED_RUNNER_BYTES: usize = 8 * 1024 * 1024;
/// Enough for scripts that call each other as deeply as the sandbox lets them.
pub(crate) const STACK_BYTES: usize = 16 * 1024 * 1024;

/// Why the scripts of a Shared Space cannot run.
#[derive(Debug, thiserror::Error)]
pub enum ScriptsError {
    #[error("{0}")]
    UnknownSpace(String),
    #[error("Shared Space `{0}` already runs its scripts")]
    AlreadyRunning(String),
    #[error(transparent)]
    Start(#[from] StartError),
    #[error("the thread for the scripts does not start: {0}")]
    Thread(#[from] std::io::Error),
    #[error("Origin Runner error: {0}")]
    Runner(String),
    #[error("the scripts stopped before they were ready")]
    Ended,
}

/// Something for the scripts of a space to react to.
pub(crate) enum Job {
    Event(SpaceEvent),
    Answer(CustomSuiEvent),
    /// What a visitor's galaxy answered to a script.
    Reply(OriginAnswer),
    /// Something that a visitor is about to do, which waits under this id.
    Decide {
        id: u64,
        question: SpaceEvent,
    },
    /// A message read from a live Origin Runner TCP connection.
    RunnerMessage {
        origin: String,
        conn_id: u64,
        message: Message,
        bytes: usize,
    },
    /// A live Origin Runner TCP connection dropped or broke protocol.
    RunnerDisconnected {
        origin: String,
        conn_id: u64,
        reason: String,
    },
    /// A background reconnector established a fresh TCP connection and received Handshake.
    RunnerReconnected {
        origin: String,
        conn_id: u64,
        stream: TcpStream,
        reader: BufReader<TcpStream>,
        reply: Message,
    },
}

impl Job {
    fn visit_id(&self) -> Option<u64> {
        match self {
            Self::Event(event) => event.visit_id,
            Self::Answer(answer) => Some(answer.visit_id),
            Self::Reply(reply) => Some(reply.visit_id),
            Self::Decide { question, .. } => question.visit_id,
            Self::RunnerMessage { .. }
            | Self::RunnerDisconnected { .. }
            | Self::RunnerReconnected { .. } => None,
        }
    }
}

/// What is next for the thread of the scripts.
enum Next {
    Job(Job),
    Timer,
    Closed,
}

#[derive(Default)]
struct Jobs {
    waiting: VecDeque<Job>,
    closed: bool,
    /// Whether jobs are being left out, so that this is logged once each time.
    overrun: bool,
    /// Timers were next the last time.
    timers_ran: bool,
    /// How many jobs still come before the next timers.
    before_timers: usize,
    /// Queued Origin Runner frames and approximate wire bytes.
    runner_messages: usize,
    runner_bytes: usize,
}

impl Jobs {
    fn account_pop(&mut self, job: &Job) {
        if let Job::RunnerMessage { bytes, .. } = job {
            self.runner_messages = self.runner_messages.saturating_sub(1);
            self.runner_bytes = self.runner_bytes.saturating_sub(*bytes);
        }
    }
    /// Leaves a visit out altogether if scripts have not heard yet that it began.
    fn forget_unseen(&mut self, visit_id: Option<u64>) -> bool {
        let unseen = self.waiting.iter().any(|job| {
            matches!(job, Job::Event(event)
                if event.name == SpaceEvent::VISITOR_ENTERED && event.visit_id == visit_id)
        });
        if unseen {
            self.waiting.retain(|job| job.visit_id() != visit_id);
        }
        unseen
    }
}

/// The jobs of one Shared Space.
#[derive(Default)]
pub(crate) struct JobQueue {
    jobs: Mutex<Jobs>,
    changed: Condvar,
}

impl JobQueue {
    fn jobs(&self) -> MutexGuard<'_, Jobs> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds a job, or returns `false` if there is no room for it.
    pub fn push(&self, job: Job) -> bool {
        let mut jobs = self.jobs();
        if jobs.closed {
            return false;
        }
        if let Job::Event(event) = &job {
            // Where a visitor was before does not matter to a script that is behind.
            if [SpaceEvent::VISITOR_MOVED, SpaceEvent::VISITOR_FLEW].contains(&&*event.name) {
                // Not past anything else, which may depend on it.
                if let Some(Job::Event(last)) = jobs.waiting.back_mut() {
                    if last.name == event.name && last.visit_id == event.visit_id {
                        last.data.clone_from(&event.data);
                        return true;
                    }
                }
            }
            if event.name == SpaceEvent::VISITOR_LEFT && jobs.waiting.len() >= MAX_QUEUED_JOBS {
                // Otherwise the queue would grow with everyone who comes and goes.
                if jobs.forget_unseen(event.visit_id) {
                    return true;
                }
            }
        }
        if let Job::RunnerMessage { bytes, .. } = &job {
            if jobs.runner_messages >= MAX_QUEUED_RUNNER_MESSAGES
                || jobs.runner_bytes.saturating_add(*bytes) > MAX_QUEUED_RUNNER_BYTES
            {
                return false;
            }
            jobs.runner_messages += 1;
            jobs.runner_bytes = jobs.runner_bytes.saturating_add(*bytes);
            jobs.waiting.push_back(job);
            self.changed.notify_one();
            return true;
        }
        let essential = match &job {
            Job::Event(event) => {
                [SpaceEvent::VISITOR_ENTERED, SpaceEvent::VISITOR_LEFT].contains(&&*event.name)
            }
            Job::Answer(_)
            | Job::Reply(_)
            | Job::RunnerDisconnected { .. }
            | Job::RunnerReconnected { .. } => true,
            Job::Decide { .. } | Job::RunnerMessage { .. } => false,
        };
        if jobs.waiting.len() >= MAX_QUEUED_JOBS && !essential {
            if !std::mem::replace(&mut jobs.overrun, true) {
                tracing::warn!("scripts are too far behind and miss some of what happens");
            }
            return false;
        }
        jobs.waiting.push_back(job);
        self.changed.notify_one();
        true
    }

    pub fn close(&self) {
        self.jobs().closed = true;
        self.changed.notify_one();
    }

    /// The names and visits of the events that wait.
    #[cfg(test)]
    pub fn events(&self) -> Vec<(String, Option<u64>)> {
        let jobs = self.jobs();
        let events = jobs.waiting.iter().filter_map(|job| match job {
            Job::Event(event) => Some((event.name.clone(), event.visit_id)),
            _ => None,
        });
        events.collect()
    }

    /// The ids of the decisions that wait.
    #[cfg(test)]
    pub fn decisions(&self) -> Vec<u64> {
        let jobs = self.jobs();
        let decisions = jobs.waiting.iter().filter_map(|job| match job {
            Job::Decide { id, .. } => Some(*id),
            _ => None,
        });
        decisions.collect()
    }

    /// The next job, if one waits. For a trial, which has nothing to wait for.
    pub fn pop(&self) -> Option<Job> {
        let mut jobs = self.jobs();
        let job = jobs.waiting.pop_front()?;
        jobs.account_pop(&job);
        Some(job)
    }

    /// Waits for the next job, or for a timer that is due before there is one.
    ///
    /// Timers and jobs take turns, as either can go on for ever: between timers comes every job that
    /// waited when the last ones had run.
    fn next(&self, timer: Option<Instant>) -> Next {
        let mut jobs = self.jobs();
        if std::mem::take(&mut jobs.timers_ran) {
            jobs.before_timers = jobs.waiting.len();
        }
        loop {
            if jobs.closed {
                return Next::Closed;
            }
            let left = timer.map(|due| due.saturating_duration_since(Instant::now()));
            let turn_of_timers = jobs.before_timers == 0 || jobs.waiting.is_empty();
            if turn_of_timers && left.is_some_and(|left| left.is_zero()) {
                jobs.timers_ran = true;
                return Next::Timer;
            }
            if let Some(job) = jobs.waiting.pop_front() {
                jobs.account_pop(&job);
                jobs.before_timers = jobs.before_timers.saturating_sub(1);
                if jobs.waiting.is_empty() {
                    jobs.overrun = false;
                }
                return Next::Job(job);
            }
            jobs = match left {
                Some(left) => {
                    let waited = self.changed.wait_timeout(jobs, left);
                    waited.unwrap_or_else(PoisonError::into_inner).0
                }
                None => {
                    let waited = self.changed.wait(jobs);
                    waited.unwrap_or_else(PoisonError::into_inner)
                }
            };
        }
    }
}

/// The scripts of one Shared Space, as seen from the space.
pub(crate) struct Scripts {
    pub queue: Arc<JobQueue>,
    /// Interrupts in-progress Runner handshakes/reconnects on shutdown.
    pub shutdown: Arc<ShutdownSignal>,
    /// The questions that some package decides.
    questions: HashSet<String>,
    /// All of them have run for the first time.
    ready: bool,
    /// `None` if they run on the thread of a trial.
    thread: Option<JoinHandle<()>>,
}

impl Scripts {
    /// Scripts that run on this thread, with their queue in the hands of whoever runs them.
    pub fn on_this_thread(questions: HashSet<String>) -> Self {
        Self {
            queue: Arc::default(),
            shutdown: Arc::default(),
            questions,
            ready: false,
            thread: None,
        }
    }

    pub fn close(&self) {
        self.shutdown.close();
        self.queue.close();
    }

    pub fn have_started(&mut self) {
        self.ready = true;
    }

    /// Returns once their thread is over. Their queue has to be closed.
    fn join(self) {
        if let Some(thread) = self.thread {
            let _ = thread.join();
        }
    }

    pub fn decide(&self, question: &str) -> bool {
        self.ready && self.questions.contains(question)
    }
}

#[cfg(test)]
impl Scripts {
    /// Scripts that decide a question, and do so only when a test says it.
    pub fn deciding(question: &str) -> Self {
        let mut scripts = Self::on_this_thread([question.to_owned()].into());
        scripts.have_started();
        scripts
    }
}

/// Ends the scripts of every space, and returns once their threads are over. No others start then.
pub(crate) fn stop(state: &Mutex<State>) {
    let scripts = {
        let mut state = lock(state);
        state.closed = true;
        std::mem::take(&mut state.scripts)
    };
    for scripts in scripts.values() {
        scripts.close();
    }
    // They may need the state to finish, so it is not locked here.
    for scripts in scripts.into_values() {
        scripts.join();
    }
}

/// Ends the scripts of one space, and returns once their thread is over. The space goes on without them.
pub(crate) fn stop_one(state: &Mutex<State>, space_id: &str) {
    let scripts = lock(state).scripts.remove(space_id);
    if let Some(scripts) = scripts {
        scripts.close();
        scripts.join();
    }
}

/// The questions of a gateway that some package decides.
pub(crate) fn questions_of(program: &Program) -> HashSet<String> {
    let decided = program.questions().filter(|question| is_asked(question));
    decided.map(str::to_owned).collect()
}

/// Starts the scripts of a Shared Space, and returns once all of them have run for the first time.
pub(crate) fn start(
    state: &Arc<Mutex<State>>,
    space_id: &str,
    program: Program,
    limits: Limits,
    selected_runners: Option<BTreeSet<String>>,
) -> Result<(), ScriptsError> {
    let questions = questions_of(&program);
    let queue = Arc::new(JobQueue::default());
    let shutdown = Arc::new(ShutdownSignal::default());
    let (started, start) = sync_channel(1);
    {
        // The scripts take their place before they run, so that no others can start for the space.
        let mut locked = lock(state);
        if locked.closed {
            return Err(ScriptsError::Ended);
        }
        if locked.scripts.contains_key(space_id) {
            return Err(ScriptsError::AlreadyRunning(space_id.to_owned()));
        }
        let observed = locked.manager.observe(space_id);
        observed.map_err(|error| ScriptsError::UnknownSpace(error.message))?;
        let endpoints: BTreeMap<String, RunnerEndpoint> = locked.runners.clone();
        let space_id_owned = space_id.to_owned();
        let state_weak = Arc::downgrade(state);
        let jobs = queue.clone();
        let runner_shutdown = shutdown.clone();
        let thread = std::thread::Builder::new()
            .name(format!("scripts {space_id}"))
            .stack_size(STACK_BYTES)
            .spawn(move || {
                let run = || {
                    let runners = match SpaceRunners::connect(
                        space_id_owned.clone(),
                        &endpoints,
                        selected_runners.as_ref(),
                        jobs.clone(),
                        runner_shutdown,
                    ) {
                        Ok(runners) => Rc::new(RefCell::new(runners)),
                        Err(error) => {
                            let _ = started.send(Err(error));
                            return;
                        }
                    };
                    let host = SpaceHost {
                        state: state_weak,
                        space_id: space_id_owned.clone(),
                        runners: runners.clone(),
                        trial: None,
                    };
                    run(host, runners, program, limits, &jobs, &started);
                };
                if catch_unwind(AssertUnwindSafe(run)).is_err() {
                    tracing::error!(
                        space_id = space_id_owned,
                        "the scripts of the space ended unexpectedly"
                    );
                }
                jobs.close();
            })?;
        let scripts = Scripts {
            queue,
            shutdown,
            questions,
            ready: false,
            thread: Some(thread),
        };
        locked.scripts.insert(space_id.to_owned(), scripts);
    }

    let started = start.recv().unwrap_or(Err(ScriptsError::Ended));
    let mut locked = lock(state);
    if let Err(error) = started {
        let failed = locked.scripts.remove(space_id);
        drop(locked);
        if let Some(failed) = failed {
            failed.join();
        }
        return Err(error);
    }
    // They are gone if the gateway stopped in the meantime.
    let scripts = locked.scripts.get_mut(space_id);
    scripts.ok_or(ScriptsError::Ended)?.ready = true;
    Ok(())
}

fn run(
    host: SpaceHost,
    runners: Rc<RefCell<SpaceRunners>>,
    program: Program,
    limits: Limits,
    queue: &JobQueue,
    started: &SyncSender<Result<(), ScriptsError>>,
) {
    let state = host.state.clone();
    let space_id = host.space_id.clone();
    let runtime = match Runtime::start(program, Rc::new(host), limits, &space_id) {
        Ok(runtime) => runtime,
        Err(error) => {
            runners.borrow_mut().shutdown();
            let _ = started.send(Err(error.into()));
            return;
        }
    };
    let _ = started.send(Ok(()));
    loop {
        match queue.next(runtime.next_timer()) {
            Next::Closed => break,
            Next::Timer => runtime.run_timers(Instant::now()),
            Next::Job(job) => work(&runtime, &state, Some(&runners), job),
        }
    }
    runtime.stop();
    runners.borrow_mut().shutdown();
}

/// Has the scripts of a space do a job.
pub(crate) fn work(
    runtime: &Runtime,
    state: &Weak<Mutex<State>>,
    runners: Option<&RefCell<SpaceRunners>>,
    job: Job,
) {
    match job {
        Job::Event(event) => react(runtime, event),
        Job::Answer(answer) => {
            if let Some(window) = answer.runner_window {
                runtime.event(Event {
                    name: "visitor.sui_reply".into(),
                    visitor: Some(answer.visit_id),
                    object: None,
                    data: serde_json::json!({
                        "origin": window.origin_galaxy_id,
                        "window": window.window,
                        "confirmed": answer.button == SuiButton::Ok,
                        "row": answer.selected_row,
                        "text": answer.input_text,
                    })
                    .into(),
                });
            } else {
                runtime.answer(WindowAnswer {
                    visit_id: answer.visit_id,
                    window_id: answer.sui_id,
                    confirmed: answer.button == SuiButton::Ok,
                    row: answer.selected_row,
                    text: answer.input_text,
                });
            }
        }
        Job::Reply(answer) => runtime.reply(OriginReply {
            visit_id: answer.visit_id,
            call_id: answer.call_id,
            result: answer.result.map(Into::into),
        }),
        Job::Decide { id, question } => {
            let waits = state
                .upgrade()
                .is_some_and(|state| lock(&state).awaits_decision(id));
            if waits {
                let verdict = runtime.decide(script_event(question));
                if let Some(state) = state.upgrade() {
                    lock(&state).decided(id, verdict);
                }
            }
        }
        Job::RunnerMessage {
            origin,
            conn_id,
            message,
            ..
        } => {
            let proposed = runners
                .and_then(|runners| runners.borrow_mut().on_message(&origin, conn_id, message));
            if let Some(proposed) = proposed {
                runtime.proposed(&origin, proposed);
            }
        }
        Job::RunnerDisconnected {
            origin,
            conn_id,
            reason,
        } => {
            let lost = runners
                .map(|runners| {
                    runners
                        .borrow_mut()
                        .on_disconnected(&origin, conn_id, &reason)
                })
                .unwrap_or_default();
            for tx_id in lost {
                runtime.proposed(
                    &origin,
                    ProposedEffects {
                        tx_id,
                        error: Some(format!("the Runner of `{origin}` disconnected: {reason}")),
                        ..ProposedEffects::default()
                    },
                );
            }
        }
        Job::RunnerReconnected {
            origin,
            conn_id,
            stream,
            reader,
            reply,
        } => {
            let ready = runners.is_some_and(|runners| {
                runners
                    .borrow_mut()
                    .on_reconnected(&origin, conn_id, stream, reader, reply)
            });
            if ready {
                if let Err(error) = runtime.reconcile(&origin) {
                    tracing::warn!(origin, "{error}");
                }
            }
        }
    }
}

fn react(runtime: &Runtime, event: SpaceEvent) {
    let Some(visit_id) = event.visit_id else {
        return runtime.event(script_event(event));
    };
    match event.name.as_str() {
        SpaceEvent::VISITOR_ENTERED => {
            let text = |field: &str| {
                let value = event.data.get(field).and_then(|value| value.as_str());
                value.unwrap_or_default().to_owned()
            };
            let galaxy = text("galaxy");
            let supports = event.data.get("supports").and_then(|ids| ids.as_array());
            let supports = supports.into_iter().flatten().filter_map(|id| id.as_str());
            let visitor = VisitorInfo {
                visit_id,
                name: text("name"),
                character: format!("{galaxy}/{}", text("character")),
                galaxy,
                title: text("title"),
                is_spectator: text("role") == "spectator",
                supports: supports.map(str::to_owned).collect(),
            };
            runtime.visitor_entered(visitor, serde_json::Value::Object(event.data).into());
        }
        SpaceEvent::VISITOR_LEFT => {
            runtime.visitor_left(visit_id, serde_json::Value::Object(event.data).into());
        }
        _ => runtime.event(script_event(event)),
    }
}

fn script_event(event: SpaceEvent) -> Event {
    Event {
        name: event.name,
        visitor: event.visit_id,
        object: event.entity_id,
        data: serde_json::Value::Object(event.data).into(),
    }
}

/// A Shared Space, as its scripts act on it.
pub(crate) struct SpaceHost {
    /// Scripts do not keep a gateway alive.
    pub state: Weak<Mutex<State>>,
    pub space_id: String,
    pub runners: Rc<RefCell<SpaceRunners>>,
    /// What is different in a trial.
    pub trial: Option<OnTrial>,
}

type Outcome<T> = Result<(T, Vec<Delivery>), ErrorResponse>;

/// The time and the record of a [`Trial`](crate::trial::Trial).
pub(crate) struct OnTrial {
    pub clock: Clock,
    pub record: Arc<Mutex<Record>>,
    pub seed: i32,
}

impl SpaceHost {
    fn clock(&self) -> &Clock {
        self.trial.as_ref().map_or(&Clock::Real, |on| &on.clock)
    }

    /// Does something to the spaces, and tells the Origin Adapters what came of it.
    fn act<T>(
        &self,
        action: impl FnOnce(&mut SpaceManager, &str) -> Outcome<T>,
    ) -> Result<T, HostError> {
        let state = self.state.upgrade().ok_or("the space is closed")?;
        let mut state = lock(&state);
        let done = action(&mut state.manager, &self.space_id);
        let (value, deliveries) = done.map_err(|error| match error.code() {
            ErrorCode::UnknownVisit => HostError::Gone,
            _ => HostError::Refused(error.message),
        })?;
        state.finish(deliveries);
        Ok(value)
    }

    /// Looks at the ground of the scene, if it has any.
    fn on_ground(&self, look: impl FnOnce(&Ground) -> Option<f32>) -> Option<f32> {
        let state = self.state.upgrade()?;
        let state = lock(&state);
        match &state.manager.scene(&self.space_id)?.collision.outside {
            Outside::Ground(ground) => look(ground),
            _ => None,
        }
    }
}

fn rotation(place: &Place) -> Option<Rotation> {
    let [x, y, z, w] = place.rotation?;
    Some(Rotation { x, y, z, w })
}

/// Something in the scene, which only has a rotation if that is more than a yaw.
fn turned(transform: &Transform, rotation: Option<Rotation>) -> Place {
    Place {
        rotation: rotation.map(|Rotation { x, y, z, w }| [x, y, z, w]),
        ..place(transform)
    }
}

fn vector([x, y, z]: [f32; 3]) -> Vector3 {
    Vector3 { x, y, z }
}

fn transform(place: &Place) -> Transform {
    Transform {
        cell_id: place.cell,
        x: place.x,
        y: place.y,
        z: place.z,
        yaw: place.yaw,
    }
}

fn place(transform: &Transform) -> Place {
    Place {
        cell: transform.cell_id,
        x: transform.x,
        y: transform.y,
        z: transform.z,
        yaw: transform.yaw,
        rotation: None,
    }
}

/// An asset pack as scripts name it, for whom the classic one has no name.
fn asset_pack(id: String) -> String {
    if id.is_empty() {
        ASSETS_CLASSIC_BASE_V1.to_owned()
    } else {
        id
    }
}

fn subject(subject: Subject) -> sg_space::Subject {
    match subject {
        Subject::Visitor(id) => sg_space::Subject::Visit(id),
        Subject::Object(id) => sg_space::Subject::Entity(id),
    }
}

fn origin_rule(rule: Rule) -> OriginRule {
    let numbers = rule.numbers.into_iter().map(|number| RuleNumber {
        name: number.name,
        number: number.number,
        replaces: number.replaces,
    });
    OriginRule {
        commands: rule.commands,
        command_tags: rule.tags,
        block: rule.block,
        suppress_fly_text: rule.suppress_fly_text,
        numbers: numbers.collect(),
        notice: rule.notice,
        suppress: rule.suppress,
    }
}

/// The lowest and the highest x and z of some areas together.
fn around(areas: impl Iterator<Item = Area>) -> Option<([f32; 2], [f32; 2])> {
    let corners = areas.map(|area| (area.min, area.max));
    corners.reduce(|(min, max), (other_min, other_max)| {
        let lowest = [min[0].min(other_min[0]), min[1].min(other_min[1])];
        let highest = [max[0].max(other_max[0]), max[1].max(other_max[1])];
        (lowest, highest)
    })
}

/// What scripts can know of a scene.
fn scene_info(scene: &SceneCollision, spawn: Place) -> SceneInfo {
    let mut info = SceneInfo {
        spawn,
        ..SceneInfo::default()
    };
    let corners = match &scene.outside {
        Outside::Closed => {
            let buildings = scene.buildings.iter();
            info.area = around(buildings.filter_map(|building| building.footprint()));
            return info;
        }
        Outside::Ground(ground) => {
            info.kind = SceneKind::Outdoor;
            info.area = Some((ground.area.min, ground.area.max));
            return info;
        }
        Outside::Open(corners) => {
            info.kind = SceneKind::Outdoor;
            *corners
        }
        Outside::Space(airspace) => {
            info.kind = SceneKind::Space;
            match airspace.bounds {
                Bounds::Box(corners) => corners,
                Bounds::Sphere { center, radius } => {
                    let Vec3 { x, y, z } = center;
                    Aabb {
                        min: Vec3::new(x - radius, y - radius, z - radius),
                        max: Vec3::new(x + radius, y + radius, z + radius),
                    }
                }
            }
        }
    };
    let Aabb { min, max } = corners;
    info.area = Some(([min.x, min.z], [max.x, max.z]));
    info.height = Some((min.y, max.y));
    info
}

impl Host for SpaceHost {
    fn now(&self) -> Instant {
        self.clock().read().instant
    }

    fn unix_time(&self) -> f64 {
        self.clock().unix_time()
    }

    fn random_seed(&self) -> Option<i32> {
        self.trial.as_ref().map(|on| on.seed)
    }

    fn presence(&self, visit_id: u64) -> Option<Presence> {
        let state = self.state.upgrade()?;
        let state = lock(&state);
        let (transform, posture) = state.manager.presence(visit_id)?;
        let flight = state.manager.flight(visit_id);
        Some(Presence {
            place: turned(&transform, flight.and_then(|flight| flight.pose.rotation)),
            posture: posture_name(posture).to_owned(),
        })
    }

    fn flight(&self, visit_id: u64) -> Option<Flight> {
        let state = self.state.upgrade()?;
        let flight = lock(&state).manager.flight(visit_id)?;
        let Vector3 { x, y, z } = flight.pose.velocity.unwrap_or_default();
        let ship = flight.ship.unwrap_or_default();
        Some(Flight {
            at: FlightPlace {
                place: turned(&flight.pose.flattened(), flight.pose.rotation),
                velocity: [x, y, z],
                throttle: flight.pose.throttle,
            },
            template: ship.template_path,
            asset_pack: ship.asset_pack_id,
            ship_name: ship.name,
        })
    }

    fn place_flight(&self, visit_id: u64, to: FlightPlace) -> Result<(), HostError> {
        let place = to.place;
        let level = || Rotation::from_angles(place.yaw, 0.0, 0.0);
        let pose = FlightPose {
            position: Some(vector([place.x, place.y, place.z])),
            rotation: Some(rotation(&place).unwrap_or_else(level)),
            velocity: Some(vector(to.velocity)),
            throttle: to.throttle,
        };
        self.act(|spaces, space_id| {
            let placed = spaces.place_flight(space_id, visit_id, pose, self.clock().read())?;
            Ok(((), placed))
        })
    }

    fn show_shot(&self, shot: sg_script::Shot) -> Result<(), HostError> {
        let (shooter, target) = (subject(shot.shooter), shot.target.map(subject));
        let audience = shot.audience;
        let shot = Shot {
            weapon: shot.weapon,
            mount: shot.mount,
            origin: vector(shot.origin),
            direction: vector(shot.direction),
        };
        self.act(|spaces, space_id| {
            let shown = spaces.show_shot(space_id, shooter, target, shot, audience.as_deref())?;
            Ok(((), shown))
        })
    }

    fn open_window(&self, visit_id: u64, window: Window) -> Result<u32, HostError> {
        let Window {
            kind,
            title,
            prompt,
            items,
            max_length,
            ok: ok_label,
            cancel: cancel_label,
        } = window;
        let prompt = match kind {
            WindowKind::Message => SuiPrompt::MessageBox {
                title,
                prompt,
                ok_label,
                cancel_label,
            },
            WindowKind::List => SuiPrompt::ListBox {
                title,
                prompt,
                items,
                ok_label,
                cancel_label,
            },
            WindowKind::Input => SuiPrompt::InputBox {
                title,
                prompt,
                max_input_length: max_length,
                ok_label,
                cancel_label,
            },
        };
        self.act(|spaces, space_id| spaces.open_window(space_id, visit_id, prompt))
    }

    fn close_window(&self, visit_id: u64, window_id: u32) {
        // The visitor may have closed it or left in the meantime.
        let _ = self.act(|spaces, space_id| {
            let closed = spaces.close_window(space_id, visit_id, window_id)?;
            Ok(((), closed))
        });
    }

    fn placed(&self) -> Vec<Placed> {
        let Some(state) = self.state.upgrade() else {
            return Vec::new();
        };
        let objects = lock(&state).manager.scene_objects(&self.space_id);
        let placed = objects.into_iter().map(|(id, object)| Placed {
            id,
            key: object.id,
            template: object.entity.template_path,
            name: object.entity.name,
            use_range: object.use_range,
            place: object
                .entity
                .transform
                .map(|at| turned(&at, object.entity.orientation))
                .unwrap_or_default(),
            data: serde_json::Value::Object(object.data).into(),
            scripts: object
                .scripts
                .into_iter()
                .map(|attached| PlacedScript {
                    package: attached.package,
                    script: attached.script,
                    args: serde_json::Value::Object(attached.args).into(),
                })
                .collect(),
        });
        placed.collect()
    }

    fn scene(&self) -> SceneInfo {
        let Some(state) = self.state.upgrade() else {
            return SceneInfo::default();
        };
        let state = lock(&state);
        let spawn = state.manager.spawn(&self.space_id);
        let spawn = spawn.map(|at| place(&at)).unwrap_or_default();
        let scene = state.manager.scene(&self.space_id);
        scene.map_or_else(SceneInfo::default, |scene| {
            scene_info(&scene.collision, spawn)
        })
    }

    fn ground(&self, x: f32, z: f32) -> Option<f32> {
        self.on_ground(|ground| ground.height(x, z))
    }

    fn floor(&self, cell: u32, x: f32, z: f32) -> Option<f32> {
        if cell == 0 {
            return self.ground(x, z);
        }
        let state = self.state.upgrade()?;
        let state = lock(&state);
        let scene = state.manager.scene(&self.space_id)?;
        scene.collision.floor(cell, x, z)
    }

    fn water(&self, x: f32, z: f32) -> Option<f32> {
        self.on_ground(|ground| {
            let floor = ground.height(x, z)?;
            ground.water.filter(|water| *water > floor)
        })
    }

    fn distance(&self, from: Place, to: Place) -> Option<f32> {
        let state = self.state.upgrade()?;
        let state = lock(&state);
        let (from, to) = (transform(&from), transform(&to));
        state.manager.distance(&self.space_id, &from, &to)
    }

    fn change_object(&self, package: &str, id: u64, change: Change) -> Result<(), HostError> {
        let change = EntityChange {
            template_path: change.template,
            asset_pack_id: change.asset_pack.map(asset_pack),
            name: change.name,
            use_label: change.use_label,
            use_range: change.use_range,
        };
        self.act(|spaces, space_id| {
            let changed = spaces.change_entity(space_id, package, id, change)?;
            Ok(((), changed))
        })
    }

    fn spawn(&self, package: &str, spawn: Spawn) -> Result<u64, HostError> {
        let entity = SceneEntity {
            module_id: package.to_owned(),
            template_path: spawn.template,
            transform: Some(transform(&spawn.place)),
            orientation: rotation(&spawn.place),
            asset_pack_id: asset_pack(spawn.asset_pack),
            name: spawn.name,
            use_label: spawn.use_label,
            ..Default::default()
        };
        self.act(|spaces, space_id| spaces.show_entity_within(space_id, entity, spawn.use_range))
    }

    fn move_object(
        &self,
        package: &str,
        id: u64,
        place: Place,
        speed: f32,
    ) -> Result<(), HostError> {
        self.act(|spaces, space_id| {
            let (place, orientation) = (transform(&place), rotation(&place));
            let moved = spaces.move_entity(space_id, package, id, place, orientation, speed)?;
            Ok(((), moved))
        })
    }

    fn remove_object(&self, package: &str, id: u64) {
        let _ = self.act(|spaces, space_id| {
            let hidden = spaces.hide_entity(space_id, package, id)?;
            Ok(((), hidden))
        });
    }

    fn perform(&self, _package: &str, performance: Performance) -> Result<(), HostError> {
        let (entity_id, visit_id, place) = match performance.performer {
            Performer::Nobody => (0, 0, None),
            Performer::Visitor(id) => (0, id, None),
            Performer::Object(id) => (id, 0, None),
            Performer::Place(place) => (0, 0, Some(transform(&place))),
        };
        let audience = performance.audience;
        let performance = ScenePerformance {
            recipient_visit_ids: Vec::new(),
            entity_id,
            visit_id,
            transform: place,
            animation: performance.animation,
            sound: performance.sound,
            effect: performance.effect,
            speech: performance.speech,
        };
        self.act(|spaces, space_id| {
            let shown = spaces.perform(space_id, performance, audience.as_deref())?;
            Ok(((), shown))
        })
    }

    fn tell(&self, audience: Option<Vec<u64>>, text: String) -> Result<(), HostError> {
        self.act(|spaces, space_id| {
            let told = spaces.notice(space_id, &text, audience.as_deref())?;
            Ok(((), told))
        })
    }

    fn add_rules(&self, package: &str, rules: Rules) -> Result<u64, HostError> {
        let rules = RuleSet {
            package: package.to_owned(),
            visit_id: rules.visitor,
            modules: rules.modules,
            rules: rules.rules.into_iter().map(origin_rule).collect(),
        };
        self.act(|spaces, space_id| spaces.add_rules(space_id, rules))
    }

    fn remove_rules(&self, id: u64) {
        let _ = self.act(|spaces, space_id| Ok(((), spaces.remove_rules(space_id, id)?)));
    }

    fn ask_origin(
        &self,
        package: &str,
        visit_id: u64,
        request: OriginRequest,
    ) -> Result<u64, HostError> {
        let module_id = package.to_owned();
        self.act(|spaces, space_id| match request {
            OriginRequest::Call {
                operation,
                args,
                target,
            } => {
                let call = OriginCall {
                    module_id,
                    operation,
                    args_json: args.to_string(),
                    ..Default::default()
                };
                spaces.call_origin(space_id, visit_id, call, target.map(subject))
            }
            OriginRequest::Lookup { table, row } => {
                let lookup = TableLookup {
                    module_id,
                    table,
                    row,
                    ..Default::default()
                };
                spaces.look_up(space_id, visit_id, lookup)
            }
        })
    }

    fn forget_request(&self, call_id: u64) {
        let _ = self.act(|spaces, space_id| {
            spaces.forget_call(space_id, call_id)?;
            Ok(((), Vec::new()))
        });
    }

    fn show_attribute(&self, who: Subject, attribute: Attribute) -> Result<(), HostError> {
        let change = AttributeChange {
            name: attribute.name,
            shown: attribute.shown,
            label: attribute.label,
        };
        self.act(|spaces, space_id| {
            let shown = spaces.show_attributes(space_id, subject(who), vec![change])?;
            Ok(((), shown))
        })
    }

    fn show_state(&self, who: Subject, state: sg_script::State) -> Result<(), HostError> {
        let state = StateShown {
            name: state.name,
            active: state.active,
            label: state.label,
            effect: state.effect,
            seconds: state.seconds,
            ..Default::default()
        };
        self.act(|spaces, space_id| {
            let shown = spaces.show_state(space_id, subject(who), state, self.clock().read())?;
            Ok(((), shown))
        })
    }

    fn show_fly_text(
        &self,
        who: Subject,
        text: String,
        color: u32,
        audience: Option<Vec<u64>>,
    ) -> Result<(), HostError> {
        self.act(|spaces, space_id| {
            let who = subject(who);
            let shown = spaces.show_fly_text(space_id, who, &text, color, audience.as_deref())?;
            Ok(((), shown))
        })
    }

    fn show_action(&self, action: Action) -> Result<(), HostError> {
        let (actor, target) = (subject(action.actor), action.target.map(subject));
        let audience = action.audience;
        let looks = ActionShown {
            animation: action.animation,
            reaction: action.reaction,
            travel_effect: action.travel_effect,
            effect: action.effect,
            ..Default::default()
        };
        self.act(|spaces, space_id| {
            let audience = audience.as_deref();
            let shown = spaces.show_action(space_id, actor, target, looks, audience)?;
            Ok(((), shown))
        })
    }

    fn catalogs(&self) -> Result<Vec<Arc<CatalogSnapshot>>, String> {
        Ok(self.runners.borrow().catalogs())
    }

    fn runners(&self) -> Vec<String> {
        self.runners.borrow().runner_origins()
    }

    fn invoke(
        &self,
        origin: &str,
        actor: sg_runner::Subject,
        call: Call,
    ) -> Result<u64, HostError> {
        self.runners
            .borrow_mut()
            .with_session(origin, |session| session.invoke(actor, call))
    }

    fn prepare(
        &self,
        origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
    ) -> Result<Vec<Effect>, HostError> {
        let state = self.state.upgrade().ok_or("the space is closed")?;
        let mut state = lock(&state);
        state
            .manager
            .prepare(&self.space_id, origin, tx_id, effects, self.clock().read())
            .map_err(|error| HostError::Refused(error.message))
    }

    fn commit(
        &self,
        origin: &str,
        tx_id: u64,
        effects: Vec<AgreedEffect>,
        prepared: &[Effect],
    ) -> Result<(), HostError> {
        let state = self.state.upgrade().ok_or("the space is closed")?;
        let mut state = lock(&state);
        self.runners.borrow().ensure_live(origin)?;
        let committed = state
            .manager
            .commit_prepared(
                &self.space_id,
                origin,
                tx_id,
                &effects,
                prepared,
                self.clock().read(),
            )
            .map_err(|error| match error.code() {
                ErrorCode::UnknownVisit => HostError::Gone,
                _ => HostError::Refused(error.message),
            })?;
        state.finish(committed.deliveries);
        Ok(())
    }

    fn commit_delta(
        &self,
        origin: &str,
        tx_id: u64,
        applied: Vec<Effect>,
    ) -> Result<(), HostError> {
        self.runners
            .borrow_mut()
            .with_session(origin, |session| session.commit(tx_id, applied))
    }

    fn abort(&self, origin: &str, tx_id: u64, reason: &str) {
        let _ = self.runners.borrow_mut().with_session(origin, |session| {
            session.abort(tx_id, reason);
            Ok(())
        });
    }

    fn sync_shadow(&self, origin: &str, patches: Vec<ShadowPatch>) -> Result<(), HostError> {
        self.runners
            .borrow_mut()
            .with_session(origin, |session| session.sync(patches))
    }

    fn is_busy(&self, origin: &str) -> bool {
        self.runners.borrow().is_busy(origin)
    }

    fn freeze_shadow(&self, origin: &str) {
        let _ = self.runners.borrow_mut().with_session(origin, |session| {
            session.freeze();
            Ok(())
        });
    }

    fn reset_shadow(&self, origin: &str, patches: Vec<ShadowPatch>) -> Result<(), HostError> {
        self.runners
            .borrow_mut()
            .with_session(origin, |session| session.resync(patches))
    }

    fn release_shadow(&self, origin: &str) {
        let _ = self.runners.borrow_mut().with_session(origin, |session| {
            session.release();
            Ok(())
        });
    }

    fn snapshot(&self, visit_id: u64) -> Option<Snapshot> {
        let state = self.state.upgrade()?;
        let snapshot = lock(&state).manager.snapshot(visit_id);
        snapshot
    }

    fn client_class(&self, visit_id: u64) -> Vec<String> {
        let Some(state) = self.state.upgrade() else {
            return Vec::new();
        };
        let class = lock(&state).manager.client_class(visit_id);
        class
    }

    fn can_show(&self, visit_id: u64, effect: &Effect) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        let allowed = lock(&state).manager.can_show(visit_id, effect);
        allowed
    }

    fn lasting(&self) -> Vec<(String, Effect)> {
        let Some(state) = self.state.upgrade() else {
            return Vec::new();
        };
        let lasting = lock(&state)
            .manager
            .lasting(&self.space_id, self.clock().read());
        lasting
    }

    fn unpresented(&self, visit_id: u64) -> Vec<(String, Effect)> {
        let Some(state) = self.state.upgrade() else {
            return Vec::new();
        };
        let unpresented = lock(&state)
            .manager
            .unpresented(visit_id, self.clock().read());
        unpresented
    }

    fn present(
        &self,
        visit_id: u64,
        effect: &Effect,
        view: Option<&Effect>,
    ) -> Result<(), HostError> {
        self.act(|spaces, _| {
            let shown = spaces.present(visit_id, effect, view, self.clock().read())?;
            Ok(((), shown))
        })
    }

    fn log(&self, package: &str, message: &str) {
        if let Some(on) = &self.trial {
            return recorded(&on.record).log(package, message, false);
        }
        tracing::info!(space_id = self.space_id, package, "{message}");
    }

    fn report(&self, package: &str, message: &str) {
        match &self.trial {
            Some(on) => recorded(&on.record).log(package, message, true),
            None => self.log(package, message),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(queue: &JobQueue, name: &str, visit_id: u64, x: f32) -> bool {
        let serde_json::Value::Object(data) = serde_json::json!({ "x": x }) else {
            unreachable!();
        };
        queue.push(Job::Event(SpaceEvent {
            name: name.to_owned(),
            visit_id: Some(visit_id),
            entity_id: None,
            data,
        }))
    }

    #[test]
    fn a_move_replaces_only_the_one_right_before_it() {
        let queue = JobQueue::default();
        for (name, visit_id, x) in [
            (SpaceEvent::VISITOR_MOVED, 1, 1.0),
            (SpaceEvent::VISITOR_MOVED, 1, 2.0),
            (SpaceEvent::OBJECT_USED, 1, 0.0),
            (SpaceEvent::VISITOR_MOVED, 1, 3.0),
            (SpaceEvent::VISITOR_MOVED, 2, 4.0),
            (SpaceEvent::VISITOR_MOVED, 1, 5.0),
            (SpaceEvent::VISITOR_MOVED, 1, 6.0),
        ] {
            assert!(push(&queue, name, visit_id, x));
        }
        let jobs = queue.jobs();
        let waiting = jobs.waiting.iter().map(|job| match job {
            Job::Event(event) => (
                event.name.as_str(),
                event.visit_id,
                event.data["x"].as_f64(),
            ),
            _ => unreachable!(),
        });
        assert_eq!(
            waiting.collect::<Vec<_>>(),
            [
                (SpaceEvent::VISITOR_MOVED, Some(1), Some(2.0)),
                (SpaceEvent::OBJECT_USED, Some(1), Some(0.0)),
                (SpaceEvent::VISITOR_MOVED, Some(1), Some(3.0)),
                (SpaceEvent::VISITOR_MOVED, Some(2), Some(4.0)),
                (SpaceEvent::VISITOR_MOVED, Some(1), Some(6.0)),
            ]
        );
    }

    #[test]
    fn timers_and_jobs_take_turns() {
        let queue = JobQueue::default();
        let add = |x: u16| assert!(push(&queue, SpaceEvent::VISITOR_SAID, 1, x.into()));
        let due = Some(Instant::now());
        let next = || match queue.next(due) {
            Next::Job(Job::Event(event)) => event.data["x"].as_f64(),
            Next::Timer => None,
            _ => unreachable!(),
        };
        add(1);
        assert_eq!(next(), None);
        // This one came while the timers ran.
        add(2);
        assert_eq!(next(), Some(1.0));
        // And this one has to let the timers go first.
        add(3);
        assert_eq!(next(), Some(2.0));
        assert_eq!(next(), None);
        assert_eq!(next(), Some(3.0));
        // Without any jobs, there is nothing to wait for.
        assert_eq!([next(), next()], [None; 2]);
    }

    #[test]
    fn coming_and_going_does_not_pile_up_behind_scripts_that_are_stuck() {
        let queue = JobQueue::default();
        // Scripts know of this one.
        push(&queue, SpaceEvent::VISITOR_ENTERED, 1, 0.0);
        assert!(matches!(queue.next(None), Next::Job(_)));
        for visit_id in 2..20_000 {
            assert!(push(&queue, SpaceEvent::VISITOR_ENTERED, visit_id, 0.0));
            push(&queue, SpaceEvent::VISITOR_SAID, visit_id, 0.0);
            assert!(push(&queue, SpaceEvent::VISITOR_LEFT, visit_id, 0.0));
        }
        assert!(push(&queue, SpaceEvent::VISITOR_LEFT, 1, 0.0));
        assert!(push(&queue, SpaceEvent::VISITOR_ENTERED, 20_000, 0.0));

        let events = queue.events();
        assert!(events.len() <= MAX_QUEUED_JOBS + 3, "{}", events.len());
        let entered = |id| (SpaceEvent::VISITOR_ENTERED.to_owned(), Some(id));
        let left = |id| (SpaceEvent::VISITOR_LEFT.to_owned(), Some(id));
        // Everyone scripts hear of also leaves, and those who are there now are not left out.
        for (name, visit_id) in &events {
            let visit_id = visit_id.unwrap();
            if name == SpaceEvent::VISITOR_ENTERED && visit_id != 20_000 {
                assert!(events.contains(&left(visit_id)), "{visit_id}");
            }
        }
        assert!(events.ends_with(&[left(1), entered(20_000)]));
    }

    #[test]
    fn commit_refuses_when_runner_fails_while_waiting_for_state_lock() {
        use std::net::TcpListener;
        use std::sync::atomic::Ordering;

        use sg_collision::classic_cantina_collision;
        use sg_modules::{
            AssetPackRequirement, SpaceRequirements, SYS_GAMEPLAY_DISPLAY_V1, SYS_SPATIAL_V1,
        };
        use sg_runner::{
            read_message, write_message, AgreedEffect, Buff, Catalog, CatalogSnapshot, Effect,
            Message, Subject as RunnerSubject, SymbolKind, SymbolRef, CATALOG_SCHEMA_VERSION,
        };
        use sg_space::{
            SpaceConfig, StubTokenIssuer, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
        };

        let mut cat = Catalog {
            origin_id: "restoration".into(),
            schema_version: CATALOG_SCHEMA_VERSION,
            ..Default::default()
        };
        cat.buffs.insert(
            "ember_ward".into(),
            Buff {
                crc: 0x1111_2222,
                display_name: Some("Ember Ward".into()),
                ..Default::default()
            },
        );
        let catalog = Arc::new(CatalogSnapshot::new(cat).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let cat_bg = catalog.clone();
        let server = std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                if let Ok(Some(Message::Handshake(mut h))) = read_message(&mut reader) {
                    h.catalog_digest = cat_bg.digest().to_owned();
                    let _ = write_message(&mut writer, &Message::Handshake(h));
                    while let Ok(Some(_)) = read_message(&mut reader) {}
                }
            }
        });

        let issuer = StubTokenIssuer::from_seed([3; 32]);
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
        manager
            .host(SpaceConfig {
                space_id: "arena".into(),
                scene_id: "classic/tatooine_cantina_s01".into(),
                scene: classic_cantina_collision().into(),
                max_visitors: 4,
                spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
                requirements: SpaceRequirements::new(
                    [SYS_SPATIAL_V1, SYS_GAMEPLAY_DISPLAY_V1],
                    [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
                ),
                moderators: Default::default(),
            })
            .unwrap();
        let state = Arc::new(Mutex::new(State::new(manager, Clock::Real)));
        let queue = Arc::new(JobQueue::default());
        let shutdown = Arc::new(ShutdownSignal::default());
        let mut endpoints = BTreeMap::new();
        endpoints.insert(
            "restoration".into(),
            RunnerEndpoint::live(catalog, addr.to_string()),
        );
        let runners =
            SpaceRunners::connect("arena".into(), &endpoints, None, queue, shutdown).unwrap();
        let conn_failed = runners.conn_failed_for_test("restoration");
        let runners = Rc::new(RefCell::new(runners));
        let host = SpaceHost {
            state: Arc::downgrade(&state),
            space_id: "arena".into(),
            runners: runners.clone(),
            trial: None,
        };

        // Hold the gateway state mutex on another thread while `host.commit` enters and blocks
        // on `lock(&state)`, flip `conn_failed` to true, then release the mutex.
        let (locked_tx, locked_rx) = sync_channel(1);
        let state_bg = state.clone();
        let failed_bg = conn_failed.clone();
        let holder = std::thread::spawn(move || {
            let guard = lock(&state_bg);
            let _ = locked_tx.send(());
            std::thread::sleep(std::time::Duration::from_millis(50));
            failed_bg.store(true, Ordering::Release);
            drop(guard);
        });
        locked_rx.recv().unwrap();

        let effect = Effect::BuffApplied {
            target: RunnerSubject::Visitor(1),
            buff: SymbolRef {
                origin: "restoration".into(),
                kind: SymbolKind::Buffs,
                name: "ember_ward".into(),
                crc: 0x1111_2222,
            },
            seconds: 10.0,
        };
        let err = host
            .commit(
                "restoration",
                1,
                vec![AgreedEffect::from(effect.clone())],
                &[effect],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("connection failed"),
            "unexpected error: {err}"
        );
        holder.join().unwrap();
        assert!(lock(&state)
            .manager
            .lasting("arena", Clock::Real.read())
            .is_empty());
        runners.borrow_mut().shutdown();
        let _ = server.join();
    }
}
