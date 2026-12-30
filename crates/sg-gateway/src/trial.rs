//! One Shared Space with its scripts on the thread of whoever tries it out, without a network and
//! without waiting.
//!
//! A [`Trial`] treats what visitors do as a gateway does: the same spaces, the same questions to
//! scripts, the same limits. It only has a clock of its own, which stands still until it is told to go
//! on, and random numbers that are the same each time. So a trial goes the same way whenever it is
//! repeated, and hours pass in no time.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::mem;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use sg_modules::{AssetPackId, GalaxySupport};
use sg_proto::{
    CharacterShell, ClientSupport, EnterSpaceRequest, EnterSpaceResponse, ErrorCode, ErrorResponse,
    Payload, Transform,
};
use sg_runner::CatalogSnapshot;
use sg_script::{Limits, Program, Runtime};
use sg_space::scene::Scene;
use sg_space::{
    ClientProfile, PackContents, SpaceConfig, SpaceManager, SpacePolicy, StubTokenIssuer,
    VisitTokenClaims, VisitTokenVerifier,
};
use tokio::sync::Notify;

use crate::handler::{AdapterConnection, Frame, Outbound, Outbox};
use crate::queue::{queue, QueueReceiver, QueueSender};
use crate::runners::SpaceRunners;
use crate::scripts::{questions_of, work, JobQueue, OnTrial, Scripts, SpaceHost, STACK_BYTES};
use crate::spaces::{lock, Clock, HostingError, State, DECISION_TIME};

/// The clock on the wall of every trial starts at noon on 1 January 2026, UTC.
const BEGAN_UNIX: u64 = 1_767_268_800;
/// Most things that scripts can bring about at one time, and most turns that their timers can take in
/// one wait, before a trial gives up on them.
const MAX_AT_ONCE: usize = 100_000;
/// More than a trial sends between two looks at it.
const ROOM: usize = 1 << 18;

/// Something that happened in a trial, in the order in which it did.
#[derive(Clone, Debug, PartialEq)]
pub enum Seen {
    /// The Shared Core sent this to the galaxy of a visit.
    Sent { visit_id: u64, payload: Payload },
    /// A package printed something, or something went wrong in it.
    Logged {
        package: String,
        message: String,
        failed: bool,
    },
}

/// Collects what happens.
pub(crate) struct Record {
    sent: QueueReceiver,
    seen: Vec<Seen>,
}

impl Record {
    fn collect(&mut self) {
        while let Some(Outbound { visit_id, payload }) = self.sent.try_recv() {
            self.seen.push(Seen::Sent { visit_id, payload });
        }
    }

    pub fn log(&mut self, package: &str, message: &str, failed: bool) {
        self.collect();
        self.seen.push(Seen::Logged {
            package: package.to_owned(),
            message: message.to_owned(),
            failed,
        });
    }
}

pub(crate) fn recorded(record: &Mutex<Record>) -> MutexGuard<'_, Record> {
    record.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Why a trial cannot go on.
#[derive(Debug, thiserror::Error)]
pub enum TrialError {
    #[error("{}", .0.message)]
    Refused(ErrorResponse),
    #[error(
        "the scripts never come to rest: one thing keeps leading to another at once, or timers go off \
         too often for so long a wait"
    )]
    Restless,
    #[error("nobody can wait longer than {} days at a time", Trial::LONGEST_WAIT.as_secs() / 86_400)]
    TooLong,
}

impl From<ErrorResponse> for TrialError {
    fn from(error: ErrorResponse) -> Self {
        Self::Refused(error)
    }
}

/// See the [module](self).
pub struct Trial {
    state: Arc<Mutex<State>>,
    clock: Clock,
    space_id: String,
    issuer: StubTokenIssuer,
    /// `None` for a space without scripts.
    scripts: Option<(Runtime, Arc<JobQueue>)>,
    galaxies: HashMap<String, AdapterConnection>,
    to_galaxies: QueueSender,
    record: Arc<Mutex<Record>>,
    last_seq: u64,
}

impl Trial {
    /// The stack that a thread needs for scripts that call each other as deeply as they may.
    pub const STACK_BYTES: usize = STACK_BYTES;
    /// The longest [wait](Self::wait), which is as long as a script can set a timer for.
    pub const LONGEST_WAIT: Duration = Duration::from_secs(30 * 24 * 3600);

    /// Opens a Shared Space and runs its scripts for the first time. `seed` is what `math.random`
    /// starts from. `contents` is what is known to be in the asset packs, as on the node.
    pub fn begin(
        config: SpaceConfig,
        contents: BTreeMap<AssetPackId, PackContents>,
        policy: SpacePolicy,
        program: Program,
        limits: Limits,
        seed: i32,
    ) -> Result<Self, HostingError> {
        Self::begin_with_profiles(config, contents, Vec::new(), policy, program, limits, seed)
    }

    /// Like [`Self::begin`], with pinned Origin Galaxy [`ClientProfile`]s (Catalog + `pack_files`)
    /// so offline checks and trials match production capability checks and `[catalog]` lookups.
    pub fn begin_with_profiles(
        config: SpaceConfig,
        contents: BTreeMap<AssetPackId, PackContents>,
        profiles: Vec<ClientProfile>,
        policy: SpacePolicy,
        program: Program,
        limits: Limits,
        seed: i32,
    ) -> Result<Self, HostingError> {
        let issuer = StubTokenIssuer::from_seed([1; 32]);
        let space_id = config.space_id.clone();
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
        manager.allow_loopback_http_packs(true);
        for (pack, contents) in contents {
            manager.register_pack(pack.as_str(), contents);
        }
        let mut catalogs = Vec::with_capacity(profiles.len());
        for profile in profiles {
            catalogs.push(profile.catalog.clone());
            let origin = profile.catalog.origin_id.clone();
            manager.pin_client(&origin, profile);
        }
        manager.host_with_policy(config, policy)?;

        let clock = Clock::set(BEGAN_UNIX);
        let state = Arc::new(Mutex::new(State::new(manager, clock.clone())));
        let (to_galaxies, sent) = queue(ROOM, ROOM);
        let record = Arc::new(Mutex::new(Record {
            sent,
            seen: Vec::new(),
        }));
        let mut trial = Self {
            state,
            clock,
            space_id,
            issuer,
            scripts: None,
            galaxies: HashMap::new(),
            to_galaxies,
            record,
            last_seq: 0,
        };
        if !program.is_empty() {
            trial.start(program, limits, seed, catalogs)?;
        }
        Ok(trial)
    }

    fn start(
        &mut self,
        program: Program,
        limits: Limits,
        seed: i32,
        catalogs: Vec<Arc<CatalogSnapshot>>,
    ) -> Result<(), HostingError> {
        let scripts = Scripts::on_this_thread(questions_of(&program));
        let queue = scripts.queue.clone();
        {
            let mut state = lock(&self.state);
            let observed = state.manager.observe(&self.space_id);
            observed.expect("the space of a trial is hosted");
            state.scripts.insert(self.space_id.clone(), scripts);
        }
        let host = SpaceHost {
            state: Arc::downgrade(&self.state),
            space_id: self.space_id.clone(),
            runners: Rc::new(RefCell::new(SpaceRunners::with_catalogs(
                self.space_id.clone(),
                catalogs,
                queue.clone(),
            ))),
            trial: Some(OnTrial {
                clock: self.clock.clone(),
                record: self.record.clone(),
                seed,
            }),
        };
        let runtime = Runtime::start(program, Rc::new(host), limits, &self.space_id)
            .map_err(|error| HostingError::Scripts(error.into()))?;
        if let Some(scripts) = lock(&self.state).scripts.get_mut(&self.space_id) {
            scripts.have_started();
        }
        self.scripts = Some((runtime, queue));
        Ok(())
    }

    /// Connects a galaxy, or changes what it supports from now on.
    pub fn connect(&mut self, galaxy: &str, support: GalaxySupport) {
        let outbox = Outbox {
            outbound: self.to_galaxies.clone(),
            optional: self.to_galaxies.clone(),
            overflow: Arc::new(Notify::new()),
        };
        let id = self.galaxies.len() as u64 + 1;
        let adapter = AdapterConnection::new(id, galaxy.to_owned(), support, Vec::new(), outbox);
        lock(&self.state).connect(&adapter);
        self.galaxies.insert(galaxy.to_owned(), adapter);
    }

    /// Lets a character in who comes from a connected galaxy. An answer with a `rejection` says why
    /// not.
    pub fn enter(
        &mut self,
        shell: CharacterShell,
        client: ClientSupport,
    ) -> Result<EnterSpaceResponse, TrialError> {
        let now = self.clock.read().unix;
        let galaxy = shell.origin_galaxy_id.clone();
        let visit_token = self.issuer.issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.clone(),
            canonical_character_id: shell.canonical_character_id.clone(),
            space_id: self.space_id.clone(),
            issued_at_unix: now,
            expires_at_unix: now + 60,
            ..Default::default()
        });
        let request = EnterSpaceRequest {
            space_id: self.space_id.clone(),
            visit_token,
            character_shell: Some(shell),
            defer_ready: false,
            client_support: Some(client),
        };
        let before = self.look(<[Seen]>::len);
        self.send(&galaxy, 0, request)?;
        let answer = self.look(|seen| {
            seen[before..].iter().find_map(|seen| match seen {
                Seen::Sent {
                    payload: Payload::EnterSpaceResp(answer),
                    ..
                } => Some(answer.clone()),
                _ => None,
            })
        });
        answer.ok_or_else(|| {
            let message = "the Shared Core did not answer the request to enter";
            ErrorResponse::new(ErrorCode::UnexpectedPayload, message).into()
        })
    }

    /// Has a visitor of a galaxy do something, and scripts react to it.
    pub fn send(
        &mut self,
        galaxy: &str,
        visit_id: u64,
        payload: impl Into<Payload>,
    ) -> Result<(), TrialError> {
        let Some(adapter) = self.galaxies.get(galaxy) else {
            let message = format!("`{galaxy}` is not connected");
            return Err(ErrorResponse::new(ErrorCode::NotAuthorized, message).into());
        };
        self.last_seq += 1;
        let frame = Frame {
            seq: self.last_seq,
            visit_id,
            payload: payload.into(),
        };
        let deadline = self.clock.read().instant + DECISION_TIME;
        lock(&self.state).receive(adapter, frame, deadline)?;
        self.settle()
    }

    /// Lets time go by, up to [`Self::LONGEST_WAIT`]. Whatever scripts wanted to do in it happens, in
    /// its order.
    pub fn wait(&mut self, time: Duration) -> Result<(), TrialError> {
        if time > Self::LONGEST_WAIT {
            return Err(TrialError::TooLong);
        }
        let until = self.clock.read().instant.checked_add(time);
        let until = until.ok_or(TrialError::TooLong)?;
        self.settle()?;
        for _ in 0..MAX_AT_ONCE {
            let timer = self.scripts.as_ref().and_then(|(run, _)| run.next_timer());
            let due = timer.filter(|due| *due <= until);
            self.clock.turn_to(due.unwrap_or(until));
            if due.is_some() {
                if let Some((runtime, _)) = &self.scripts {
                    runtime.run_timers(self.clock.read().instant);
                }
            }
            self.settle()?;
            if due.is_none() {
                return Ok(());
            }
        }
        Err(TrialError::Restless)
    }

    /// Lets scripts do all that they have to do now.
    fn settle(&mut self) -> Result<(), TrialError> {
        {
            let mut state = lock(&self.state);
            let now = self.clock.read().instant;
            state.manager.sweep_expired_preparations(now);
            state.finish(Vec::new());
        }
        let Some((runtime, queue)) = &self.scripts else {
            return Ok(());
        };
        let state = Arc::downgrade(&self.state);
        for _ in 0..MAX_AT_ONCE {
            let Some(job) = queue.pop() else {
                return Ok(());
            };
            work(runtime, &state, None, job);
        }
        Err(TrialError::Restless)
    }

    /// How long the trial has lasted by its own clock.
    pub fn elapsed(&self) -> Duration {
        let elapsed = self.clock.unix_time() - BEGAN_UNIX as f64;
        Duration::from_secs_f64(elapsed.max(0.0))
    }

    /// Where a visitor is, or `None` for one who is gone.
    pub fn place(&self, visit_id: u64) -> Option<Transform> {
        let state = lock(&self.state);
        state.manager.presence(visit_id).map(|(place, _)| place)
    }

    /// Whether a script still waits for a galaxy to answer this call or table lookup. It does not
    /// once the time for it is over, or once the script ended or gave up on it.
    pub fn awaits_call(&self, call_id: u64) -> bool {
        lock(&self.state)
            .manager
            .awaits_call(&self.space_id, call_id)
    }

    /// Looks at the scene of the space.
    pub fn scene<T>(&self, look: impl FnOnce(&Scene) -> T) -> T {
        let state = lock(&self.state);
        let scene = state.manager.scene(&self.space_id);
        look(scene.expect("the space of a trial is hosted"))
    }

    /// The ids that the scene gives its objects, by those of the entities that visitors see.
    pub fn scene_ids(&self) -> Vec<(u64, String)> {
        let objects = lock(&self.state).manager.scene_objects(&self.space_id);
        let named = objects.into_iter();
        named
            .filter_map(|(id, object)| Some((id, object.id?)))
            .collect()
    }

    fn look<T>(&self, look: impl FnOnce(&[Seen]) -> T) -> T {
        let mut record = recorded(&self.record);
        record.collect();
        look(&record.seen)
    }

    /// What happened since the last call.
    pub fn take(&mut self) -> Vec<Seen> {
        let mut record = recorded(&self.record);
        record.collect();
        mem::take(&mut record.seen)
    }

    /// Ends the scripts, which may still do something then.
    pub fn end(mut self) -> Vec<Seen> {
        if let Some((runtime, queue)) = self.scripts.take() {
            queue.close();
            runtime.stop();
        }
        self.take()
    }
}

#[cfg(test)]
mod tests;
