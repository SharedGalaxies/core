//! Connects Origin Adapters to the Shared Spaces of a [`SpaceManager`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sg_proto::{AdapterHello, ErrorCode, ErrorResponse, Heartbeat, Payload};
use sg_script::{Limits, Program, Verdict};
use sg_space::{
    AdapterTokenVerifier, ClientProfile, Delivery, HostError, Now, SpaceConfig, SpaceEvent,
    SpaceManager, SpaceOccupancy, SpacePolicy,
};

use crate::handler::{AdapterConnection, Frame, GatewayHandler, Outbound};
use crate::questions::{change, question_of};
use crate::runners::RunnerEndpoint;
use crate::scripts::{self, Job, Scripts, ScriptsError};

/// How long something that a visitor does waits for scripts to decide about it, from its arrival. It is
/// short enough not to be felt, and much longer than scripts take that work as they should.
pub(crate) const DECISION_TIME: Duration = Duration::from_millis(250);
/// Most things that a visitor can have done before the first of them is decided. If there are more,
/// scripts are not waited for.
const MAX_WAITING: usize = 256;
/// Most heartbeats of an adapter that can wait for what its visitors did before. If there are more,
/// scripts are not waited for. None is left out, since an adapter may hold something back until a
/// certain one returns.
const MAX_ECHOES: usize = 256;

/// The handler of a gateway that hosts Shared Spaces.
pub struct SpaceGatewayHandler {
    /// `None`, for tests only, trusts every peer to name its own Origin Galaxy.
    adapter_verifier: Option<AdapterTokenVerifier>,
    state: Arc<Mutex<State>>,
}

/// Behind one lock, held while deliveries are queued, so every adapter sees events in the order
/// they happened. Queuing never waits.
pub(crate) struct State {
    pub(crate) clock: Clock,
    pub(crate) manager: SpaceManager,
    /// Keyed by Origin Galaxy.
    adapters: HashMap<String, AdapterConnection>,
    /// Keyed by the ID of their Shared Space.
    pub(crate) scripts: HashMap<String, Scripts>,
    /// Pinned Origin Galaxy Catalogs and optional live Runner TCP endpoints, keyed by `origin_id`.
    pub(crate) runners: BTreeMap<String, RunnerEndpoint>,
    /// The scripts have ended with the gateway, and no others start.
    pub(crate) closed: bool,
    /// What visitors do while scripts decide about it or something before it, keyed by visit. It
    /// happens in the order in which it arrived.
    waiting: HashMap<u64, VecDeque<Waiting>>,
    /// The visits of those that are not decided yet.
    undecided: HashMap<u64, u64>,
    last_waiting: u64,
    /// By the ID of the connection, for those adapters whose visitors are waiting.
    backlogs: HashMap<u64, Backlog>,
}

/// What time it is for the Shared Spaces and their scripts.
#[derive(Clone)]
pub(crate) enum Clock {
    Real,
    /// Time that goes on only when a trial says so.
    Set(Arc<Mutex<SetTime>>),
}

pub(crate) struct SetTime {
    began: Instant,
    began_unix: u64,
    since: Duration,
}

impl Clock {
    pub fn set(began_unix: u64) -> Self {
        Self::Set(Arc::new(Mutex::new(SetTime {
            began: Instant::now(),
            began_unix,
            since: Duration::ZERO,
        })))
    }

    pub fn read(&self) -> Now {
        match self {
            Self::Real => Now::read(),
            Self::Set(time) => {
                let time = time.lock().unwrap_or_else(PoisonError::into_inner);
                Now {
                    // `turn_to` only takes instants that there are, so this is always one of them.
                    instant: time.began + time.since,
                    unix: time.began_unix.saturating_add(time.since.as_secs()),
                }
            }
        }
    }

    /// Seconds since the Unix epoch, with fractions.
    pub fn unix_time(&self) -> f64 {
        match self {
            Self::Real => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH);
                now.map_or(0.0, |now| now.as_secs_f64())
            }
            Self::Set(time) => {
                let time = time.lock().unwrap_or_else(PoisonError::into_inner);
                time.began_unix as f64 + time.since.as_secs_f64()
            }
        }
    }

    /// Turns a set clock to an instant, unless it is past that. A real one goes its own way.
    pub fn turn_to(&self, instant: Instant) {
        if let Self::Set(time) = self {
            let mut time = time.lock().unwrap_or_else(PoisonError::into_inner);
            time.since = time
                .since
                .max(instant.saturating_duration_since(time.began));
        }
    }
}

impl SpaceGatewayHandler {
    /// Admits only Origin Adapters whose `AdapterHello.auth_token` `verifier` accepts.
    pub fn authenticated(manager: SpaceManager, verifier: AdapterTokenVerifier) -> Self {
        let mut handler = Self::unauthenticated_for_tests(manager);
        handler.adapter_verifier = Some(verifier);
        handler
    }

    /// Lets any peer connect as any Origin Galaxy. For tests of what happens after authentication;
    /// everything else uses [`Self::authenticated`].
    #[doc(hidden)]
    pub fn unauthenticated_for_tests(manager: SpaceManager) -> Self {
        Self {
            adapter_verifier: None,
            state: Arc::new(Mutex::new(State::new(manager, Clock::Real))),
        }
    }

    /// A view of how busy the Shared Spaces are, for as long as anyone wants to look. Take it before
    /// the handler goes to a [`GatewayServer`](crate::GatewayServer).
    pub fn occupancy_reader(&self) -> OccupancyReader {
        OccupancyReader {
            state: self.state.clone(),
        }
    }

    /// A way to host and close Shared Spaces while the gateway runs. Take it before the handler goes to
    /// a [`GatewayServer`](crate::GatewayServer).
    pub fn host_control(&self) -> HostControl {
        HostControl {
            state: Arc::downgrade(&self.state),
        }
    }

    /// Registers a pinned Origin Galaxy Catalog and optional live Origin Runner TCP endpoint.
    /// Also pins the galaxy's client capability profile on the underlying [`SpaceManager`].
    pub fn add_runner(&self, endpoint: RunnerEndpoint) {
        let mut state = self.state();
        let origin = endpoint.catalog.origin_id.clone();
        state.manager.pin_client(
            &origin,
            ClientProfile {
                catalog: endpoint.catalog.clone(),
                pack_files: endpoint.pack_files.clone(),
            },
        );
        state.runners.insert(origin, endpoint);
    }

    /// Runs the scripts of a hosted Shared Space for as long as the gateway. Do this before the handler
    /// goes to a [`GatewayServer`](crate::GatewayServer), so that they see every visitor enter.
    ///
    /// Returns once the scripts attached to the space have started. An error means that the space would
    /// not be as its creator wants it, and none of its scripts run then.
    pub fn run_scripts(
        &self,
        space_id: &str,
        program: Program,
        limits: Limits,
    ) -> Result<(), ScriptsError> {
        scripts::start(&self.state, space_id, program, limits, None)
    }

    /// Like [`Self::run_scripts`], connecting only the named Origin Runners (all registered Catalogs
    /// remain pinned for client presentation).
    pub fn run_scripts_with_runners(
        &self,
        space_id: &str,
        program: Program,
        limits: Limits,
        selected_runners: Option<BTreeSet<String>>,
    ) -> Result<(), ScriptsError> {
        scripts::start(&self.state, space_id, program, limits, selected_runners)
    }

    /// Goes on without the scripts if they have not decided by the deadline.
    fn expect_decision(&self, id: u64, deadline: Instant) {
        let state = Arc::downgrade(&self.state);
        tokio::spawn(async move {
            tokio::time::sleep_until(deadline.into()).await;
            if let Some(state) = state.upgrade() {
                lock(&state).awaits_decision(id);
            }
        });
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

pub(crate) fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads how busy the Shared Spaces of a running gateway are. Clones look at the same gateway.
#[derive(Clone)]
pub struct OccupancyReader {
    state: Arc<Mutex<State>>,
}

impl OccupancyReader {
    /// What is true right now. Visitors wait only while it is copied, never for what the caller then
    /// does with it.
    pub fn read(&self) -> Vec<SpaceOccupancy> {
        lock(&self.state).manager.occupancy()
    }
}

impl fmt::Debug for OccupancyReader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OccupancyReader").finish_non_exhaustive()
    }
}

/// Why a Shared Space cannot be hosted on a running gateway.
#[derive(Debug, thiserror::Error)]
pub enum HostingError {
    #[error(transparent)]
    Space(#[from] HostError),
    #[error("its scripts do not run: {0}")]
    Scripts(#[from] ScriptsError),
    #[error("the gateway has stopped")]
    Stopped,
}

/// Hosts and closes Shared Spaces on a running gateway. It does not keep the gateway alive.
///
/// Its methods wait for scripts to start or end, so call them where that may take a while.
#[derive(Clone)]
pub struct HostControl {
    state: Weak<Mutex<State>>,
}

impl HostControl {
    /// Opens a Shared Space, and returns once its scripts have started. If they do not, the space is
    /// not hosted either.
    pub fn host(
        &self,
        config: SpaceConfig,
        policy: SpacePolicy,
        program: Program,
        limits: Limits,
    ) -> Result<(), HostingError> {
        self.host_with_runners(config, policy, program, limits, None)
    }

    /// Like [`Self::host`], connecting only the selected Origin Runners when `selected_runners` is `Some`.
    pub fn host_with_runners(
        &self,
        config: SpaceConfig,
        policy: SpacePolicy,
        program: Program,
        limits: Limits,
        selected_runners: Option<BTreeSet<String>>,
    ) -> Result<(), HostingError> {
        let state = self.state.upgrade().ok_or(HostingError::Stopped)?;
        let space_id = config.space_id.clone();
        lock(&state).manager.host_with_policy(config, policy)?;
        if program.is_empty() {
            return Ok(());
        }
        let started = scripts::start(&state, &space_id, program, limits, selected_runners);
        started.map_err(|error| {
            let mut state = lock(&state);
            let told = state.manager.unhost(&space_id, "This Shared Space closed.");
            state.finish(told.unwrap_or_default());
            error.into()
        })
    }

    /// Ends the scripts of a Shared Space and then the space. Its visitors go home and are told
    /// `reason`. Returns whether it was hosted.
    pub fn unhost(&self, space_id: &str, reason: &str) -> bool {
        let Some(state) = self.state.upgrade() else {
            return false;
        };
        scripts::stop_one(&state, space_id);
        let mut state = lock(&state);
        for visit_id in state.manager.visit_ids(space_id).unwrap_or_default() {
            state.go_on_without_scripts(visit_id);
        }
        let told = state.manager.unhost(space_id, reason);
        let was_hosted = told.is_some();
        state.finish(told.unwrap_or_default());
        was_hosted
    }

    /// Whether nobody is in a hosted Shared Space or on the way in.
    pub fn is_empty(&self, space_id: &str) -> bool {
        let state = self.state.upgrade();
        let visits = state.and_then(|state| lock(&state).manager.visit_ids(space_id));
        visits.is_some_and(|visits| visits.is_empty())
    }
}

impl fmt::Debug for HostControl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostControl").finish_non_exhaustive()
    }
}

/// Something that a visitor is about to do.
struct Waiting {
    /// Grows with the time of arrival.
    id: u64,
    adapter: AdapterConnection,
    frame: Frame,
    /// When it goes on without the scripts. That includes the time for which it waits for its turn, so
    /// that a visitor is never kept waiting for longer.
    deadline: Instant,
    /// Scripts have been asked.
    asked: bool,
    /// `None` until that is settled.
    verdict: Option<Verdict>,
}

/// What an adapter still has to be answered.
#[derive(Default)]
struct Backlog {
    /// The visits of everything that waits, by its id.
    waiting: BTreeMap<u64, u64>,
    /// In the order in which they arrived.
    echoes: VecDeque<Echo>,
}

/// A heartbeat to be returned after the answers to everything that the adapter sent before it, since
/// that is what adapters take it for.
struct Echo {
    visit_id: u64,
    heartbeat: Heartbeat,
    /// The last thing that waited when it arrived.
    behind: u64,
}

impl State {
    pub(crate) fn new(manager: SpaceManager, clock: Clock) -> Self {
        Self {
            clock,
            manager,
            adapters: HashMap::new(),
            scripts: HashMap::new(),
            runners: BTreeMap::new(),
            closed: false,
            waiting: HashMap::new(),
            undecided: HashMap::new(),
            last_waiting: 0,
            backlogs: HashMap::new(),
        }
    }

    /// Lets what happens in the Shared Spaces reach an Origin Adapter from now on.
    pub(crate) fn connect(&mut self, adapter: &AdapterConnection) {
        let origin = adapter.origin_galaxy_id().to_owned();
        self.adapters.insert(origin, adapter.clone());
    }

    /// Sends what came of something to the Origin Adapters, and tells scripts what happened.
    pub(crate) fn finish(&mut self, deliveries: Vec<Delivery>) {
        let mut batches: BTreeMap<String, Vec<Outbound>> = BTreeMap::new();
        for delivery in deliveries {
            let Some(adapter) = self.adapters.get(&delivery.origin_galaxy_id) else {
                continue;
            };
            match delivery.payload {
                Payload::SpaceNotification(mut notification) => {
                    notification.occurred_at_unix = self.clock.read().unix;
                    adapter.send_optional(delivery.visit_id, notification);
                }
                payload => {
                    let visit_id = delivery.visit_id;
                    let batch = batches.entry(delivery.origin_galaxy_id).or_default();
                    batch.push(Outbound { visit_id, payload });
                }
            }
        }
        for (origin, batch) in batches {
            self.adapters[&origin].send_batch(batch);
        }
        for (space_id, event) in self.manager.take_events() {
            if let Some(scripts) = self.scripts.get(&space_id) {
                scripts.queue.push(Job::Event(event));
            }
        }
        for (space_id, answer) in self.manager.take_answers() {
            if let Some(scripts) = self.scripts.get(&space_id) {
                scripts.queue.push(Job::Reply(answer));
            }
        }
    }

    /// Whether scripts decide about a frame, and then the question that it raises.
    fn question_about(&self, origin: &str, frame: &Frame) -> Option<(&Scripts, SpaceEvent)> {
        let visit_id = frame.visit_id;
        let space_id = self.manager.space_with(origin, visit_id)?;
        let scripts = self.scripts.get(space_id)?;
        let question = match &frame.payload {
            Payload::ModuleFrame(frame) => self.manager.hook_question(origin, visit_id, frame),
            payload => question_of(visit_id, payload),
        }?;
        let silent = matches!(
            frame.payload,
            Payload::SpatialChat(_) | Payload::EmoteAction(_)
        ) && self.manager.is_muted(visit_id);
        (!silent && scripts.decide(&question.name)).then_some((scripts, question))
    }

    /// Asks scripts about a frame under this id, or returns `false` if it is not up to them or it is too
    /// late. They are asked only once all that the visitor did before has happened, since they may
    /// decide by it.
    fn ask(&self, id: u64, adapter: &AdapterConnection, frame: &Frame, deadline: Instant) -> bool {
        if self.clock.read().instant >= deadline {
            return false;
        }
        self.question_about(adapter.origin_galaxy_id(), frame)
            .is_some_and(|(scripts, question)| scripts.queue.push(Job::Decide { id, question }))
    }

    /// Carries a frame out, or has it wait for scripts or for what the visitor did before, but not past
    /// the deadline. Returns its id if it waits.
    pub(crate) fn receive(
        &mut self,
        adapter: &AdapterConnection,
        frame: Frame,
        deadline: Instant,
    ) -> Result<Option<u64>, ErrorResponse> {
        let visit_id = frame.visit_id;
        let of_adapter = |waiting: &VecDeque<Waiting>| {
            let first = waiting.front();
            first.is_some_and(|first| first.adapter.id() == adapter.id())
        };
        let mut behind_others = self.waiting.get(&visit_id).is_some_and(of_adapter);
        if behind_others && matches!(frame.payload, Payload::LeaveSpace(_)) {
            // Whoever leaves is not kept waiting, and does nothing more.
            for waiting in self.waiting.remove(&visit_id).into_iter().flatten() {
                self.undecided.remove(&waiting.id);
                self.answered(adapter, waiting.id);
            }
            behind_others = false;
        }
        if behind_others && self.waiting[&visit_id].len() >= MAX_WAITING {
            tracing::warn!(
                visit_id,
                "scripts are not waited for, as too much waits already"
            );
            self.go_on_without_scripts(visit_id);
            behind_others = false;
        }

        let id = self.last_waiting + 1;
        let asked = !behind_others && self.ask(id, adapter, &frame, deadline);
        if !asked && !behind_others {
            return self.carry_out(adapter, frame).map(|()| None);
        }
        self.last_waiting = id;
        self.undecided.insert(id, visit_id);
        let backlog = self.backlogs.entry(adapter.id()).or_default();
        backlog.waiting.insert(id, visit_id);
        self.waiting
            .entry(visit_id)
            .or_default()
            .push_back(Waiting {
                id,
                adapter: adapter.clone(),
                frame,
                deadline,
                asked,
                verdict: None,
            });
        Ok(Some(id))
    }

    /// Whether scripts can still decide about something. If it is past its deadline, it goes on without
    /// them now, whoever notices first.
    pub(crate) fn awaits_decision(&mut self, id: u64) -> bool {
        let waiting = self.undecided.get(&id);
        let waiting = waiting.and_then(|visit_id| self.waiting.get(visit_id));
        let mut waiting = waiting.into_iter().flatten();
        let Some(waiting) = waiting.find(|waiting| waiting.id == id) else {
            return false;
        };
        if self.clock.read().instant < waiting.deadline {
            return true;
        }
        tracing::warn!("scripts took too long to decide, and are not waited for");
        self.settle(id, Verdict::Proceed);
        false
    }

    /// Takes in what scripts decided about something, unless the visitor is gone or it is too late.
    pub(crate) fn decided(&mut self, id: u64, verdict: Verdict) {
        if self.awaits_decision(id) {
            self.settle(id, verdict);
        }
    }

    fn settle(&mut self, id: u64, verdict: Verdict) {
        let Some(visit_id) = self.undecided.remove(&id) else {
            return;
        };
        let mut waiting = self.waiting.get_mut(&visit_id).into_iter().flatten();
        if let Some(waiting) = waiting.find(|waiting| waiting.id == id) {
            waiting.verdict = Some(verdict);
        }
        self.go_on(visit_id);
    }

    /// Carries out what a visitor did, up to the first thing that scripts still have time to decide.
    fn go_on(&mut self, visit_id: u64) {
        while let Some(waiting) = self.waiting.get_mut(&visit_id) {
            let Some(mut next) = waiting.pop_front() else {
                self.waiting.remove(&visit_id);
                break;
            };
            if next.verdict.is_none() {
                // Its own timeout may come after that of something behind it.
                let in_time = self.clock.read().instant < next.deadline;
                next.asked = in_time
                    && (next.asked || self.ask(next.id, &next.adapter, &next.frame, next.deadline));
                if next.asked {
                    self.waiting.entry(visit_id).or_default().push_front(next);
                    break;
                }
                self.undecided.remove(&next.id);
            }
            let Waiting {
                id,
                adapter,
                frame,
                verdict,
                ..
            } = next;
            let seq = frame.seq;
            let verdict = verdict.unwrap_or(Verdict::Proceed);
            if let Err(error) = self.conclude(&adapter, frame, verdict) {
                adapter.send(visit_id, error.in_reply_to(seq));
            }
            self.answered(&adapter, id);
        }
    }

    /// Carries out all that a visitor did, whatever scripts would decide.
    fn go_on_without_scripts(&mut self, visit_id: u64) {
        for waiting in self.waiting.get_mut(&visit_id).into_iter().flatten() {
            self.undecided.remove(&waiting.id);
            waiting.verdict.get_or_insert(Verdict::Proceed);
        }
        self.go_on(visit_id);
    }

    fn conclude(
        &mut self,
        adapter: &AdapterConnection,
        mut frame: Frame,
        verdict: Verdict,
    ) -> Result<(), ErrorResponse> {
        let visit_id = frame.visit_id;
        let changes = match verdict {
            Verdict::Proceed => return self.carry_out(adapter, frame),
            Verdict::Refuse => return self.refuse(adapter, visit_id, &frame.payload),
            Verdict::Change(changes) => changes,
        };
        let asked = frame.payload.clone();
        change(&mut frame.payload, &changes);
        if frame.payload == asked {
            return self.carry_out(adapter, frame);
        }
        if let (Payload::MoveIntent(asked), Payload::MoveIntent(intent)) = (&asked, &frame.payload)
        {
            if let Some(asked) = asked.target {
                let origin = adapter.origin_galaxy_id();
                let now = self.clock.read();
                let moved = self
                    .manager
                    .redirect_visitor(origin, visit_id, asked, *intent, now)?;
                self.finish(moved);
                return Ok(());
            }
        }
        if let Payload::ModuleFrame(_) = &asked {
            let done = match self.redirect_flight(adapter, &frame) {
                Some(done) => done,
                None => self.carry_out(adapter, frame),
            };
            if done.is_err() {
                // The galaxy still waits, and is not to go ahead with what scripts wanted changed.
                self.refuse(adapter, visit_id, &asked)?;
            }
            return done;
        }
        let changed = frame.payload.clone();
        self.carry_out(adapter, frame)?;
        // The visitor's client shows the posture that it asked for.
        if let (Payload::PostureChange(change), Some((_, posture))) =
            (&changed, self.manager.presence(visit_id))
        {
            if change.posture == i32::from(posture) {
                self.refuse(adapter, visit_id, &changed)?;
            }
        }
        Ok(())
    }

    /// Carries out a flight that scripts changed. `None` for a frame that is none.
    fn redirect_flight(
        &mut self,
        adapter: &AdapterConnection,
        frame: &Frame,
    ) -> Option<Result<(), ErrorResponse>> {
        let Payload::ModuleFrame(flight) = &frame.payload else {
            return None;
        };
        let (origin, now) = (adapter.origin_galaxy_id(), self.clock.read());
        let manager = &mut self.manager;
        let flown = manager.redirect_flight(origin, frame.visit_id, flight, now)?;
        Some(flown.map(|deliveries| self.finish(deliveries)))
    }

    /// Drops everything that waits for an adapter that is gone.
    fn forget_adapter(&mut self, adapter: &AdapterConnection) {
        let Some(backlog) = self.backlogs.remove(&adapter.id()) else {
            return;
        };
        for (id, visit_id) in backlog.waiting {
            self.undecided.remove(&id);
            self.waiting.remove(&visit_id);
        }
    }

    /// Returns a heartbeat, now or behind what waits.
    fn echo(&mut self, adapter: &AdapterConnection, visit_id: u64, heartbeat: Heartbeat) {
        let Some(backlog) = self.backlogs.get_mut(&adapter.id()) else {
            return adapter.send(visit_id, heartbeat);
        };
        backlog.echoes.push_back(Echo {
            visit_id,
            heartbeat,
            behind: self.last_waiting,
        });
        if backlog.echoes.len() <= MAX_ECHOES {
            return;
        }
        let origin_galaxy_id = adapter.origin_galaxy_id();
        tracing::warn!(
            origin_galaxy_id,
            "scripts are not waited for, as too many heartbeats wait already"
        );
        let visits: BTreeSet<u64> = backlog.waiting.values().copied().collect();
        for visit_id in visits {
            self.go_on_without_scripts(visit_id);
        }
    }

    /// Returns the heartbeats that waited only for the answer to this.
    fn answered(&mut self, adapter: &AdapterConnection, id: u64) {
        let Some(backlog) = self.backlogs.get_mut(&adapter.id()) else {
            return;
        };
        backlog.waiting.remove(&id);
        let first = backlog.waiting.keys().next().copied();
        while let Some(echo) = backlog.echoes.front() {
            if first.is_some_and(|first| first <= echo.behind) {
                break;
            }
            adapter.send(echo.visit_id, echo.heartbeat);
            backlog.echoes.pop_front();
        }
        if first.is_none() {
            self.backlogs.remove(&adapter.id());
        }
    }

    /// Lets a visitor's client know what is really the case instead of what it asked for, and may
    /// already show.
    fn refuse(
        &mut self,
        adapter: &AdapterConnection,
        visit_id: u64,
        asked: &Payload,
    ) -> Result<(), ErrorResponse> {
        let origin = adapter.origin_galaxy_id();
        let deliveries = match asked {
            Payload::MoveIntent(intent) => self.manager.refuse_move(origin, visit_id, intent)?,
            Payload::PostureChange(_) => self.manager.refuse_posture(origin, visit_id)?,
            Payload::ModuleFrame(frame) => self.manager.refuse_hook(origin, visit_id, frame)?,
            _ => Vec::new(),
        };
        self.finish(deliveries);
        Ok(())
    }

    fn carry_out(
        &mut self,
        adapter: &AdapterConnection,
        frame: Frame,
    ) -> Result<(), ErrorResponse> {
        let origin = adapter.origin_galaxy_id();
        let now = self.clock.read();
        let manager = &mut self.manager;
        let deliveries = match frame.payload {
            Payload::EnterSpace(request) => {
                manager.enter_space(origin, adapter.support(), frame.seq, request, now)
            }
            Payload::LeaveSpace(_) => manager.leave_space(origin, frame.visit_id)?,
            Payload::VisitReady(ready) => {
                manager.visit_ready(origin, frame.visit_id, ready, now)?
            }
            Payload::MoveIntent(intent) => {
                manager.move_visitor(origin, frame.visit_id, intent, now)?
            }
            Payload::SpatialChat(chat) => manager.spatial_chat(origin, frame.visit_id, chat)?,
            Payload::EmoteAction(emote) => manager.emote_action(origin, frame.visit_id, emote)?,
            Payload::PostureChange(change) => {
                manager.posture_change(origin, frame.visit_id, change)?
            }
            Payload::SuiResponse(response) => {
                let outcome = manager.sui_response(origin, frame.visit_id, response)?;
                if let Some(answer) = outcome.custom_event {
                    // Only scripts open such windows.
                    let space_id = manager.space_with(origin, frame.visit_id);
                    if let Some(scripts) = space_id.and_then(|id| self.scripts.get(id)) {
                        scripts.queue.push(Job::Answer(answer));
                    }
                }
                outcome.deliveries
            }
            Payload::ModCommand(command) => manager.moderate(origin, frame.visit_id, command)?,
            Payload::ModuleFrame(module_frame) => {
                // The space limits what a module sends by the second, so it has to know the time.
                manager.sweep_expired_preparations(now.instant);
                manager.module_frame(origin, frame.visit_id, module_frame)?
            }
            _ => {
                return Err(ErrorResponse::new(
                    ErrorCode::UnexpectedPayload,
                    "this Shared Core does not support this payload",
                ))
            }
        };
        self.finish(deliveries);
        Ok(())
    }
}

/// A gateway that ends without being shut down does not wait for its scripts, but ends them.
impl Drop for SpaceGatewayHandler {
    fn drop(&mut self) {
        let mut state = self.state();
        state.closed = true;
        for scripts in state.scripts.values() {
            scripts.close();
        }
    }
}

impl GatewayHandler for SpaceGatewayHandler {
    fn authenticate(&self, hello: &AdapterHello) -> Result<(), ErrorResponse> {
        let Some(verifier) = &self.adapter_verifier else {
            return Ok(());
        };
        verifier
            .verify(&hello.auth_token, &hello.origin_galaxy_id, Now::read().unix)
            .map(|_| ())
            .map_err(|error| {
                let origin_galaxy_id = &hello.origin_galaxy_id;
                tracing::warn!(origin_galaxy_id, %error, "Origin Adapter not authenticated");
                ErrorResponse::new(ErrorCode::InvalidAdapterToken, error.to_string())
            })
    }

    fn adapter_connected(&self, adapter: &AdapterConnection) -> Result<(), ErrorResponse> {
        let origin = adapter.origin_galaxy_id();
        let supports = &adapter.support().supports;
        if let Some(id) = supports.iter().find(|id| !id.can_be_supported_by(origin)) {
            return Err(ErrorResponse::new(
                ErrorCode::NotAuthorized,
                format!("`{origin}` cannot support `{id}`, which another Origin Galaxy publishes"),
            ));
        }
        let mut state = self.state();
        state
            .manager
            .publish_packs(origin, adapter.published_packs())?;
        state.connect(adapter);
        Ok(())
    }

    fn frame_received(
        &self,
        adapter: &AdapterConnection,
        frame: Frame,
    ) -> Result<(), ErrorResponse> {
        // Before it waits for the lock, which is part of the time that the visitor waits.
        let deadline = Instant::now() + DECISION_TIME;
        let undecided = self.state().receive(adapter, frame, deadline)?;
        if let Some(id) = undecided {
            self.expect_decision(id, deadline);
        }
        Ok(())
    }

    fn heartbeat_received(&self, adapter: &AdapterConnection, visit_id: u64, heartbeat: Heartbeat) {
        self.state().echo(adapter, visit_id, heartbeat);
    }

    fn adapter_disconnected(&self, adapter: &AdapterConnection) {
        let origin = adapter.origin_galaxy_id();
        let mut state = self.state();
        state.adapters.remove(origin);
        state.forget_adapter(adapter);
        let deliveries = state.manager.adapter_disconnected(origin);
        state.finish(deliveries);
    }

    fn tick(&self) {
        let mut state = self.state();
        state
            .manager
            .sweep_expired_preparations(Now::read().instant);
        state.finish(Vec::new());
    }

    fn stop(&self) {
        scripts::stop(&self.state);
    }
}

#[cfg(test)]
mod tests;
