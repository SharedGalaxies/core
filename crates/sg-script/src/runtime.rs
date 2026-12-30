//! Runs the scripts of one Shared Space.

mod api;
mod origin;
mod registry;
mod sandbox;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use mlua::{Function, Lua};
use sg_runner::{CatalogSnapshot, ProposedEffects};

use crate::host::{Host, OriginReply, Place, PlacedScript, VisitorInfo, WindowAnswer};
use crate::limits::Limits;
use crate::package::AttachTo;
use crate::program::Program;
use crate::value::{Handle, Value};
use registry::{Due, Registry};
use sandbox::{cpu_time, Clock, Vm};

/// Most calls from one package into another that can be waiting for each other.
const MAX_NESTED_CALLS: usize = 16;
/// Longest error or message that is logged, in characters.
const MAX_LOG_CHARS: usize = 2000;
/// Who a message is from that is about no package in particular. No package can have this id.
const SPACE: &str = "space";

/// Something that happened, or a question that is asked.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    pub name: String,
    pub visitor: Option<u64>,
    pub object: Option<u64>,
    pub data: Value,
}

/// What scripts decided about something that a visitor is about to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Verdict {
    /// Nobody objects.
    Proceed,
    Refuse,
    /// It happens with these fields replaced.
    Change(BTreeMap<String, Value>),
}

/// Why the scripts of a Shared Space cannot start.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StartError {
    #[error("the script engine does not start: {0}")]
    Engine(String),
    #[error("`{script}` of `{package}` does not start: {message}")]
    Script {
        package: String,
        script: String,
        message: String,
    },
    /// A symbol of an Origin Galaxy is not what a package was written for, or a Catalog is not the one
    /// that the space pins. `package` is `space` if it is about no package in particular.
    #[error("`{package}` does not fit the Origin Catalogs: {message}")]
    Catalog { package: String, message: String },
}

/// What a running script is attached to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Target {
    Space,
    Attached(Handle),
}

/// One running attachment of a script.
struct Instance {
    vm: usize,
    script: String,
    target: Target,
    /// What it is to be started with. Once it starts, only its Luau state has this, where it counts
    /// towards the limit on memory.
    args: Value,
    /// It has run its `on_stop` handlers, or is about to, and cannot set up anything new.
    stopping: bool,
    /// An [`Action::Stop`] for it waits for its turn.
    stop_queued: bool,
    children: BTreeSet<u64>,
    parent: Option<u64>,
}

struct Object {
    /// The script that created it. `None` if it is a part of the scene, and belongs to every package.
    instance: Option<u64>,
    /// What the scene calls it.
    key: Option<String>,
    template: String,
    use_range: Option<f32>,
    place: Place,
    name: String,
    data: Value,
}

#[derive(Default)]
struct State {
    next_id: u64,
    visitors: BTreeMap<u64, Rc<VisitorInfo>>,
    objects: BTreeMap<u64, Object>,
    /// The objects that the scene has a name for.
    placed: BTreeMap<String, u64>,
    instances: BTreeMap<u64, Instance>,
    registry: Registry,
    /// What scripts brought about while they ran, in the order in which they did. It is dealt with after
    /// they return.
    pending: VecDeque<Pending>,
    /// The Origin Galaxies whose Runners have shadows that differ from the space. Nothing runs there
    /// before they are [reconciled](Runtime::reconcile).
    stale_runners: BTreeSet<String>,
    /// Those of them to tell anew as soon as none of their transactions is open.
    reconcile_when_idle: BTreeSet<String>,
    /// Those that have been told anew, and run nothing until scripts are through with
    /// `runner.reconciled`. Each with what tells whether they got through.
    held_runners: BTreeMap<String, Rc<Replay>>,
    /// Those for which scripts did not get through with that. They are told anew once something else
    /// happens, as the same cycle has no room for it.
    interrupted_runners: BTreeSet<String>,
}

impl State {
    fn exists(&self, target: Target) -> bool {
        match target {
            Target::Space => true,
            Target::Attached(Handle::Visitor(id)) => self.visitors.contains_key(&id),
            Target::Attached(Handle::Object(id)) => self.objects.contains_key(&id),
        }
    }
}

struct Pending {
    /// What the action is a part of.
    cycle: Rc<Cell<Cycle>>,
    /// The replay that it comes of, if any.
    replay: Option<Rc<Replay>>,
    action: Action,
}

/// Scripts putting back what they projected onto a Runner, as they do on `runner.reconciled`. It takes in
/// all that comes of that event, and nothing that happened before it in the same [`Cycle`].
#[derive(Default)]
struct Replay {
    /// Some of it was dropped or broken off, because something was used up: steps, time or memory.
    is_cut_short: Cell<bool>,
    /// The replay that this one comes of, which is not done without it.
    parent: Option<Rc<Replay>>,
}

impl Replay {
    fn cut_short(&self) {
        let mut next = Some(self);
        while let Some(replay) = next {
            replay.is_cut_short.set(true);
            next = replay.parent.as_deref();
        }
    }
}

enum Action {
    Start(u64),
    Stop(u64),
    ObjectGone(u64),
    Event(Event),
}

/// A call into a package that has not returned.
struct Frame {
    vm: usize,
    instance: u64,
}

/// What is left of the bounds on everything that comes of one thing that happened.
#[derive(Clone, Copy)]
struct Cycle {
    steps: usize,
    /// In CPU time.
    ends: Duration,
    /// When another cycle took over. The time until it goes on does not count.
    paused: Duration,
    /// Calls end with it as well. Otherwise it only lets no others begin.
    ends_calls: bool,
    /// The package that was called last, other than by another one.
    last_vm: Option<usize>,
    /// It has been logged that what is left is dropped.
    reported: bool,
}

impl Cycle {
    fn new(limits: &Limits) -> Self {
        let now = cpu_time();
        Self {
            steps: limits.cycle_steps,
            ends: now + limits.cycle_time,
            paused: now,
            ends_calls: false,
            last_vm: None,
            reported: false,
        }
    }

    /// The cycle of a timer, which is over by the time `ends`.
    fn of_timer(limits: &Limits, ends: Duration) -> Self {
        let cycle = Self::new(limits);
        Self {
            ends: cycle.ends.min(ends),
            ends_calls: true,
            ..cycle
        }
    }

    fn is_over(&self) -> bool {
        self.steps == 0 || cpu_time() >= self.ends
    }
}

struct Inner {
    program: Rc<Program>,
    host: Rc<dyn Host>,
    limits: Limits,
    space_id: String,
    started: Instant,
    vms: Vec<Vm>,
    /// The pinned Catalogs, by the id of the Origin Galaxy.
    catalogs: BTreeMap<String, Arc<CatalogSnapshot>>,
    clock: Rc<Clock>,
    /// Of what is dealt with right now.
    cycle: RefCell<Rc<Cell<Cycle>>>,
    /// That of what is dealt with right now.
    replay: RefCell<Option<Rc<Replay>>>,
    frames: RefCell<Vec<Frame>>,
    /// CPU time of calls that were made by the innermost call and have returned.
    nested_time: Cell<Duration>,
    state: RefCell<State>,
}

/// The running scripts of one Shared Space.
///
/// Each method returns once all scripts have reacted, which takes a bounded time.
pub struct Runtime {
    inner: Rc<Inner>,
}

impl Runtime {
    /// Starts every script that is attached to the space or to an object of its scene. If one of them fails, nothing is left of what
    /// they did to the space.
    pub fn start(
        program: Program,
        host: Rc<dyn Host>,
        limits: Limits,
        space_id: &str,
    ) -> Result<Self, StartError> {
        let engine = |error: mlua::Error| StartError::Engine(error.to_string());
        let catalogs = origin::pinned_catalogs(&program, &*host)?;
        let clock = Rc::new(Clock::default());
        let vms = program.packages.iter();
        let vms: Result<_, _> = vms
            .map(|_| Vm::new(&limits, clock.clone(), &*host))
            .collect();
        let inner = Rc::new(Inner {
            program: Rc::new(program),
            started: host.now(),
            host,
            cycle: RefCell::new(Rc::new(Cell::new(Cycle::new(&limits)))),
            replay: RefCell::default(),
            limits,
            space_id: space_id.to_owned(),
            vms: vms.map_err(engine)?,
            catalogs,
            clock,
            frames: RefCell::default(),
            nested_time: Cell::default(),
            state: RefCell::default(),
        });
        for index in 0..inner.vms.len() {
            api::install(&inner, index).map_err(engine)?;
        }
        for (question, package) in inner.program.turned_down() {
            let message = format!("has no say in `{question}`, as the space's `decisions` settle");
            inner.host.log(package, &message);
        }

        let scripts = inner.take_placed();
        let runtime = Self { inner };
        let started = runtime.start_attached();
        if let Err(error) = started.and_then(|()| runtime.start_placed(scripts)) {
            // What still waits for its turn does not begin any more.
            runtime.inner.state.borrow_mut().pending.clear();
            runtime.stop();
            return Err(error);
        }
        Ok(runtime)
    }

    fn start_attached(&self) -> Result<(), StartError> {
        let inner = &self.inner;
        let program = inner.program.clone();
        for (vm, package) in program.packages.iter().enumerate() {
            for attachment in &package.attachments {
                if attachment.to != AttachTo::Space {
                    continue;
                }
                if !self.start_first(vm, &attachment.script, Target::Space, Value::Nil)? {
                    // Its other scripts do not start any more, which concerns no other package.
                    break;
                }
            }
        }
        inner.settle();
        Ok(())
    }

    /// Starts the scripts that the scene attaches to its objects.
    fn start_placed(&self, scripts: Vec<(u64, PlacedScript)>) -> Result<(), StartError> {
        let inner = &self.inner;
        for (object, placed) in scripts {
            let PlacedScript {
                package,
                script,
                args,
            } = placed;
            let failed = |message: String| StartError::Script {
                package: package.clone(),
                script: script.clone(),
                message,
            };
            let Some(vm) = inner.program.index_of(&package) else {
                let message = "the scene attaches it, but the space does not use its package";
                return Err(failed(message.into()));
            };
            let Some(path) = inner.program.packages[vm].find_script(&script) else {
                let message = "the scene attaches it, but there is no such script";
                return Err(failed(message.into()));
            };
            let target = Target::Attached(Handle::Object(object));
            if inner.vms[vm].lua.borrow().is_none() {
                continue;
            }
            // The scripts of the space may have removed it already.
            if inner.state.borrow().exists(target) {
                self.start_first(vm, &path, target, args)?;
            }
        }
        inner.settle();
        Ok(())
    }

    /// Runs a script without which the space does not start. Returns whether its package is still
    /// running afterwards.
    fn start_first(
        &self,
        vm: usize,
        script: &str,
        target: Target,
        args: Value,
    ) -> Result<bool, StartError> {
        let inner = &self.inner;
        inner.begin_cycle();
        let started = inner
            .add_instance(vm, script, target, args, None)
            .and_then(|id| inner.run_script(id));
        started.map_err(|error| StartError::Script {
            package: inner.program.packages[vm].id.clone(),
            script: script.to_owned(),
            message: error.to_string(),
        })?;
        // To clean up after a package counts against the script that used up its time.
        inner.stop_exhausted();
        Ok(inner.vms[vm].lua.borrow().is_some())
    }

    /// Starts the scripts that are attached to visitors, and passes on `visitor.entered` with `data`.
    pub fn visitor_entered(&self, visitor: VisitorInfo, data: Value) {
        let inner = &self.inner;
        let id = visitor.visit_id;
        let patch = origin::enter(&visitor, inner.host.snapshot(id));
        let known = inner.state.borrow_mut().visitors.insert(id, visitor.into());
        if known.is_some() {
            return;
        }
        inner.begin_cycle();
        inner.sync_runners(&patch);
        inner.present_to(id);
        // What these transforms took is not at the expense of the scripts that hear of the visitor.
        inner.begin_cycle();
        let program = inner.program.clone();
        for (vm, package) in program.packages.iter().enumerate() {
            if inner.vms[vm].exhausted.get() {
                // Its scripts cannot start, and to try would take a step from the other packages.
                continue;
            }
            if !inner.reaches(vm, Some(id)) {
                continue;
            }
            for attachment in &package.attachments {
                if attachment.to == AttachTo::Visitors {
                    let target = Target::Attached(Handle::Visitor(id));
                    match inner.add_instance(vm, &attachment.script, target, Value::Nil, None) {
                        Ok(id) => inner.queue(Action::Start(id)),
                        Err(error) => inner.report(vm, &error.to_string()),
                    }
                }
            }
        }
        inner.queue(Action::Event(Event {
            name: "visitor.entered".into(),
            visitor: Some(id),
            object: None,
            data,
        }));
        inner.settle();
    }

    /// Passes on `visitor.left`, and then stops all that is attached to the visitor.
    pub fn visitor_left(&self, visit_id: u64, data: Value) {
        let inner = &self.inner;
        if !inner.state.borrow().visitors.contains_key(&visit_id) {
            return;
        }
        inner.begin_cycle();
        inner.queue(Action::Event(Event {
            name: "visitor.left".into(),
            visitor: Some(visit_id),
            object: None,
            data,
        }));
        inner.settle();
        inner.state.borrow_mut().visitors.remove(&visit_id);
        inner.release(Handle::Visitor(visit_id));
        inner.settle();
        inner.sync_runners(&origin::leave(visit_id));
    }

    /// Passes on anything else that happened. What a visitor does goes through the transforms of inputs
    /// first: `visitor.command`, `object.used`, and `visitor.sui_reply`, which is the answer to a window
    /// of an Origin Runner, with the `origin` and the `window` in its data.
    pub fn event(&self, event: Event) {
        self.inner.begin_cycle();
        for event in self.inner.transform_input(event) {
            self.inner.queue(Action::Event(event));
        }
        self.inner.settle();
    }

    /// Passes what the Runner of `origin` proposes on to the script that had it run something. The Runner
    /// undoes it unless the script commits it right away.
    pub fn proposed(&self, origin: &str, proposed: ProposedEffects) {
        self.inner.begin_cycle();
        self.inner.proposed(origin, proposed);
        self.inner.settle();
    }

    /// Tells the Runner of `origin` anew what all its shadows are, as after it was started again or missed a
    /// change. If one of its transactions is open, that happens as soon as it is over, with the state that
    /// it leaves behind. Until it succeeds, nothing else runs there. `space.invoke` also tries it when it
    /// has to. Afterwards, scripts get the event `runner.reconciled` with the `origin`, and what waited runs
    /// only once they are through with it.
    pub fn reconcile(&self, origin: &str) -> Result<(), String> {
        self.inner.begin_cycle();
        let done = self.inner.reconcile(origin);
        self.inner.settle();
        done.map(drop).map_err(|error| error.to_string())
    }

    /// Passes a visitor's answer on to the script that opened the window.
    pub fn answer(&self, answer: WindowAnswer) {
        self.inner.begin_cycle();
        self.inner.answer(answer);
        self.inner.settle();
    }

    /// Passes the answer of a visitor's galaxy on to the script that asked for it, if it still waits.
    pub fn reply(&self, reply: OriginReply) {
        let inner = &self.inner;
        inner.begin_cycle();
        let mut state = inner.state.borrow_mut();
        let taken = state.registry.take_request(reply.visit_id, reply.call_id);
        drop(state);
        if let Some((vm, instance, Some(function))) = taken {
            inner.call_handler(vm, instance, &function, |lua| {
                api::reply_values(inner, lua, &reply.result)
            });
        }
        inner.settle();
    }

    /// Asks the packages that decide a question about something that a visitor is about to do. The
    /// question has the shape of an event. Nobody objects if they do not get to an answer.
    pub fn decide(&self, question: Event) -> Verdict {
        self.inner.begin_cycle();
        let verdict = match self.inner.ask(question, Value::Nil) {
            Ok(Value::Bool(false)) => Verdict::Refuse,
            Ok(Value::Map(changes)) => Verdict::Change(changes),
            _ => Verdict::Proceed,
        };
        self.inner.settle();
        verdict
    }

    /// When the next timer is due.
    pub fn next_timer(&self) -> Option<Instant> {
        self.inner.state.borrow().registry.next_timer()
    }

    /// Runs the timers that are due. Together with all that comes of them, they take no longer than one
    /// call may, so that whatever else waits gets its turn. Only the scripts that stop because of them
    /// still get the time to do so.
    ///
    /// Once half of the time is over, the other timers are left for the next time. So each of them has
    /// at least the other half, whatever those before it took.
    pub fn run_timers(&self, now: Instant) {
        let limits = &self.inner.limits;
        let begun = cpu_time();
        while cpu_time() < begun + limits.call_time / 2 {
            let due = self.inner.state.borrow_mut().registry.take_due(now);
            let Some((vm, instance, function, due)) = due else {
                return;
            };
            let cycle = Cycle::of_timer(limits, begun + limits.call_time);
            self.inner.enter_cycle(Rc::new(Cell::new(cycle)));
            match (due, function) {
                (Due::Timer, None) => {}
                (Due::Timer, Some(function)) => {
                    self.inner.call_handler(vm, instance, &function, |_| Ok(()));
                }
                (Due::Request(id), function) => {
                    self.inner.host.forget_request(id);
                    if let Some(function) = function {
                        let late = Err("the galaxy did not answer in time".to_owned());
                        self.inner.call_handler(vm, instance, &function, |lua| {
                            api::reply_values(&self.inner, lua, &late)
                        });
                    }
                }
                (Due::Invocation(origin, tx_id), function) => {
                    let late = origin::LATE;
                    self.inner.host.abort(&origin, tx_id, late);
                    if let Some(function) = function {
                        let args = (mlua::Value::Nil, late);
                        self.inner
                            .call_handler(vm, instance, &function, |_| Ok(args));
                    }
                }
            }
            self.inner.settle();
        }
    }

    /// Stops all scripts.
    pub fn stop(self) {
        let inner = &self.inner;
        inner.begin_cycle();
        let ids: Vec<u64> = inner.state.borrow().instances.keys().copied().collect();
        for id in ids {
            // Even if a script has asked for that already, as a failed start drops what waits.
            inner.queue(Action::Stop(id));
        }
        inner.settle();
    }
}

impl Inner {
    /// Learns which objects the scene starts with, and returns the scripts that belong to them.
    fn take_placed(&self) -> Vec<(u64, PlacedScript)> {
        let mut scripts = Vec::new();
        let mut state = self.state.borrow_mut();
        for placed in self.host.placed() {
            let object = Object {
                instance: None,
                key: placed.key.clone(),
                template: placed.template,
                use_range: placed.use_range,
                place: placed.place,
                name: placed.name,
                data: placed.data,
            };
            state.objects.insert(placed.id, object);
            if let Some(key) = placed.key {
                state.placed.insert(key, placed.id);
            }
            scripts.extend(placed.scripts.into_iter().map(|script| (placed.id, script)));
        }
        scripts
    }

    /// Has something dealt with later, as a part of the current cycle and replay.
    fn queue(&self, action: Action) {
        let pending = self.pending(action);
        self.state.borrow_mut().pending.push_back(pending);
    }

    fn pending(&self, action: Action) -> Pending {
        Pending {
            cycle: self.cycle(),
            replay: self.replay.borrow().clone(),
            action,
        }
    }

    /// Has a script stopped later. Until then, to ask for it again changes nothing. As it costs scripts
    /// nothing to ask, only the first time may take up room in the queue.
    fn queue_stop(&self, id: u64) {
        let first = {
            let mut state = self.state.borrow_mut();
            let instance = state.instances.get_mut(&id);
            instance.is_some_and(|i| !i.stopping && !std::mem::replace(&mut i.stop_queued, true))
        };
        if first {
            self.queue(Action::Stop(id));
        }
    }

    fn log(&self, vm: usize, message: &str) {
        self.host
            .log(&self.program.packages[vm].id, &shortened(message));
    }

    /// Logs that something went wrong in a package.
    fn report(&self, vm: usize, message: &str) {
        let package = &self.program.packages[vm].id;
        self.host.report(package, &shortened(message));
    }

    /// Calls into a package on behalf of one of its running scripts.
    fn call<R>(
        &self,
        vm: usize,
        instance: u64,
        call: impl FnOnce(&Lua) -> mlua::Result<R>,
    ) -> mlua::Result<R> {
        let lua = self.vms[vm].lua.borrow().clone();
        let Some(lua) = lua.filter(|_| !self.vms[vm].exhausted.get()) else {
            return Err(self.stopped(vm));
        };
        if self.frames.borrow().len() >= MAX_NESTED_CALLS {
            return Err(mlua::Error::runtime(
                "too many packages are waiting for each other",
            ));
        }
        if self.frames.borrow().is_empty() {
            let cycle = self.cycle();
            cycle.set(Cycle {
                last_vm: Some(vm),
                ..cycle.get()
            });
        }
        self.frames.borrow_mut().push(Frame { vm, instance });
        let outer_time = self.nested_time.replace(Duration::ZERO);
        let outer_clock = self.clock.begin(self.time_for(instance));
        let begun = cpu_time();

        let result = call(&lua);
        if let Err(error) = &result {
            if is_memory_error(error) {
                self.cut_short();
                // What the call left behind would fail the next one as well.
                let _ = lua.gc_collect();
            }
        }

        let total = cpu_time().saturating_sub(begun);
        if self.clock.has_passed() {
            self.cut_short();
        }
        self.clock.end(outer_clock);
        let own = total.saturating_sub(self.nested_time.get());
        self.nested_time.set(outer_time + total);
        self.frames.borrow_mut().pop();
        if !self.vms[vm].cpu.take(own.as_secs_f64(), self.host.now()) {
            self.vms[vm].exhausted.set(true);
            self.cut_short();
        }
        result
    }

    /// Why a package that used more than its share cannot be called.
    fn stopped(&self, vm: usize) -> mlua::Error {
        let id = &self.program.packages[vm].id;
        mlua::Error::runtime(format!("`{id}` has been stopped"))
    }

    /// CPU time of a call into a script that is not part of another call.
    fn time_for(&self, instance: u64) -> Duration {
        let most = self.limits.call_time;
        let cycle = self.cycle().get();
        let state = self.state.borrow();
        // One that is about to end has to be able to clean up.
        let stopping = state.instances.get(&instance).is_some_and(|i| i.stopping);
        if cycle.ends_calls && !stopping {
            most.min(cycle.ends.saturating_sub(cpu_time()))
        } else {
            most
        }
    }

    /// Calls a function that a script has set up. A failure concerns that script alone.
    fn call_handler<A: mlua::IntoLuaMulti>(
        &self,
        vm: usize,
        instance: u64,
        function: &Function,
        args: impl FnOnce(&Lua) -> mlua::Result<A>,
    ) {
        let result = self.call(vm, instance, |lua| function.call::<()>(args(lua)?));
        if let Err(error) = result {
            self.script_failed(vm, instance, &error);
        }
    }

    fn script_failed(&self, vm: usize, instance: u64, error: &mlua::Error) {
        if self.vms[vm].exhausted.get() || !self.vms[vm].effects.take(1.0, self.host.now()) {
            return;
        }
        let script = {
            let state = self.state.borrow();
            let instance = state.instances.get(&instance);
            instance.map_or_else(String::new, |instance| format!("{}: ", instance.script))
        };
        self.report(vm, &format!("{script}{error}"));
    }

    fn cycle(&self) -> Rc<Cell<Cycle>> {
        self.cycle.borrow().clone()
    }

    /// Starts to count anew, as something happened that scripts did not bring about.
    fn begin_cycle(&self) {
        self.enter_cycle(Rc::new(Cell::new(Cycle::new(&self.limits))));
    }

    /// Goes on with a cycle, and pauses the current one.
    fn enter_cycle(&self, next: Rc<Cell<Cycle>>) {
        let current = self.cycle();
        if Rc::ptr_eq(&current, &next) {
            return;
        }
        let now = cpu_time();
        current.set(Cycle {
            paused: now,
            ..current.get()
        });
        let cycle = next.get();
        next.set(Cycle {
            ends: cycle.ends + now.saturating_sub(cycle.paused),
            ..cycle
        });
        self.cycle.replace(next);
    }

    /// Deals with everything that scripts brought about, including what comes of that in turn.
    ///
    /// Packages could keep each other busy for ever, so that this ends with the [`Cycle`]. Whatever is
    /// gone by then is still cleaned up. When scripts have just started, each of them has a cycle of its
    /// own.
    fn settle(self: &Rc<Self>) {
        debug_assert!(self.frames.borrow().is_empty());
        self.resume_interrupted();
        loop {
            self.stop_exhausted();
            let next = self.state.borrow_mut().pending.pop_front();
            let replay = next.as_ref().and_then(|next| next.replay.clone());
            self.replay.replace(replay);
            let Some(next) = next else {
                if self.release_held() || self.reconcile_idle() {
                    continue;
                }
                return;
            };
            self.enter_cycle(next.cycle);
            match next.action {
                Action::Start(id) => {
                    let vm = self.state.borrow().instances.get(&id).map(|i| i.vm);
                    if !vm.is_some_and(|vm| self.take_step(vm)) {
                        self.stop_instance(id);
                    } else if let Err(error) = self.run_script(id) {
                        if let Some(vm) = vm {
                            self.script_failed(vm, id, &error);
                        }
                        self.stop_instance(id);
                    }
                }
                Action::Stop(id) => self.stop_instance(id),
                Action::ObjectGone(id) => self.release(Handle::Object(id)),
                Action::Event(event) => self.dispatch(&event),
            }
        }
    }

    /// Whether a package can do one more thing in this cycle. If not, the first one to ask is told.
    fn take_step(&self, vm: usize) -> bool {
        let current = self.cycle();
        let cycle = current.get();
        if cycle.is_over() {
            self.report_cut_off(Some(vm));
            return false;
        }
        current.set(Cycle {
            steps: cycle.steps - 1,
            ..cycle
        });
        true
    }

    /// Logs that the cycle is over, unless that has been done already. It is put down to a package, or to
    /// the space if none has had a turn.
    fn report_cut_off(&self, vm: Option<usize>) {
        self.cut_short();
        let current = self.cycle();
        let cycle = current.get();
        if cycle.reported {
            return;
        }
        current.set(Cycle {
            reported: true,
            ..cycle
        });
        let message = "scripts bring about too much at once, and what is left of it is dropped";
        match vm {
            Some(vm) => self.report(vm, message),
            None => self.host.report(SPACE, message),
        }
    }

    /// Notes that not everything gets done that is dealt with right now, which matters to a [`Replay`].
    fn cut_short(&self) {
        if let Some(replay) = &*self.replay.borrow() {
            replay.cut_short();
        }
    }

    /// Takes a package out that used more than its share. The others go on.
    fn stop_exhausted(self: &Rc<Self>) {
        for (index, vm) in self.vms.iter().enumerate() {
            if !vm.exhausted.get() || vm.lua.borrow().is_none() {
                continue;
            }
            self.report(
                index,
                "is stopped until the space restarts, since its scripts take too much time",
            );
            let instances = |state: &State| -> Vec<u64> {
                let instances = state.instances.iter();
                let own = instances.filter(|(_, instance)| instance.vm == index);
                own.map(|(id, _)| *id).collect()
            };
            let ids = instances(&self.state.borrow());
            for id in ids {
                self.stop_instance(id);
            }
            let lua = vm.lua.take();
            drop(lua);
        }
    }

    fn add_instance(
        &self,
        vm: usize,
        script: &str,
        target: Target,
        args: Value,
        parent: Option<u64>,
    ) -> mlua::Result<u64> {
        let mut state = self.state.borrow_mut();
        let count = state.instances.values().filter(|i| i.vm == vm).count();
        if count >= self.limits.max_instances {
            return Err(mlua::Error::runtime("too many scripts are running"));
        }
        if !state.exists(target) {
            return Err(mlua::Error::runtime("cannot attach to what is gone"));
        }
        state.next_id += 1;
        let id = state.next_id;
        if let Some(parent) = parent {
            match state.instances.get_mut(&parent) {
                Some(parent) if !parent.stopping => parent.children.insert(id),
                _ => return Err(mlua::Error::runtime("the script has stopped")),
            };
        }
        let instance = Instance {
            vm,
            script: script.to_owned(),
            target,
            args,
            stopping: false,
            stop_queued: false,
            children: BTreeSet::new(),
            parent,
        };
        state.instances.insert(id, instance);
        Ok(id)
    }

    fn run_script(self: &Rc<Self>, id: u64) -> mlua::Result<()> {
        let (vm, script) = {
            let state = self.state.borrow();
            match state.instances.get(&id) {
                Some(instance) if !instance.stopping && state.exists(instance.target) => {
                    (instance.vm, instance.script.clone())
                }
                // It was stopped, or lost what it is attached to, before its turn.
                _ => return Ok(()),
            }
        };
        self.call(vm, id, |lua| api::run_attached(self, lua, vm, id, &script))
    }

    /// Ends a script and everything that it has set up.
    fn stop_instance(self: &Rc<Self>, id: u64) {
        let (vm, children) = {
            let mut state = self.state.borrow_mut();
            let Some(instance) = state.instances.get_mut(&id) else {
                return;
            };
            if std::mem::replace(&mut instance.stopping, true) {
                return;
            }
            (instance.vm, std::mem::take(&mut instance.children))
        };
        for child in children {
            self.stop_instance(child);
        }
        let handlers = self.state.borrow().registry.stop_handlers(id);
        for function in handlers {
            self.call_handler(vm, id, &function, |_| Ok(()));
        }

        let (removed, objects) = {
            let mut state = self.state.borrow_mut();
            let removed = state.registry.remove_instance(id);
            let owned = state.objects.iter().filter(|(_, o)| o.instance == Some(id));
            let objects: Vec<u64> = owned.map(|(id, _)| *id).collect();
            if let Some(parent) = state.instances.remove(&id).and_then(|i| i.parent) {
                if let Some(parent) = state.instances.get_mut(&parent) {
                    parent.children.remove(&id);
                }
            }
            (removed, objects)
        };
        for kind in removed {
            kind.undo(&*self.host);
        }
        for object in objects {
            self.remove_object(vm, object);
        }
    }

    fn remove_object(&self, vm: usize, id: u64) {
        // This also stops the scripts that have just lost their turn.
        let gone = self.pending(Action::ObjectGone(id));
        {
            let mut state = self.state.borrow_mut();
            let State {
                objects,
                instances,
                pending,
                ..
            } = &mut *state;
            if objects.remove(&id).is_none() {
                return;
            }
            let target = Target::Attached(Handle::Object(id));
            pending.retain(|pending| match &pending.action {
                Action::Start(id) => instances.get(id).is_some_and(|i| i.target != target),
                _ => true,
            });
            pending.push_back(gone);
        }
        self.host.remove_object(&self.program.packages[vm].id, id);
    }

    /// Lets go of a visitor or object that is gone, with all that is attached to it.
    fn release(self: &Rc<Self>, handle: Handle) {
        let attached: Vec<u64> = {
            let state = self.state.borrow();
            let instances = state.instances.iter();
            instances
                .filter(|(_, instance)| instance.target == Target::Attached(handle))
                .map(|(id, _)| *id)
                .collect()
        };
        for id in attached {
            self.stop_instance(id);
        }
        // Its windows, rules and requests went with it, but a Runner still has to undo what it began.
        let removed = self.state.borrow_mut().registry.remove_subject(handle);
        for kind in removed {
            if matches!(kind, registry::Kind::Invocation { .. }) {
                kind.undo(&*self.host);
            }
        }
        for vm in &self.vms {
            if let Some(lua) = vm.lua.borrow().as_ref() {
                api::forget(lua, handle);
            }
        }
    }

    /// Whether a package has to do with a visitor, and so with an event or question about one, also if
    /// another package came up with it. One that is bound to a galaxy, or that the space uses only for
    /// some, has so only with those that bring it. What is about no visitor is for every package.
    fn reaches(&self, vm: usize, visitor: Option<u64>) -> bool {
        let Some((visitor, modules)) = visitor.zip(self.program.is_for(vm)) else {
            return true;
        };
        let state = self.state.borrow();
        let visitor = state.visitors.get(&visitor);
        visitor.is_some_and(|visitor| !visitor.supports.is_disjoint(&modules))
    }

    fn dispatch(self: &Rc<Self>, event: &Event) {
        let cycle = self.cycle().get();
        if cycle.is_over() {
            // To look for its handlers takes time as well, and many events may be left. So whoever had
            // the last turn is told, and not the one whose turn it would be.
            self.report_cut_off(cycle.last_vm);
            return;
        }
        let handlers = self.state.borrow().registry.event_handlers(event);
        for id in handlers {
            // An earlier handler may have removed a later one.
            let found = self.state.borrow().registry.function(id);
            if let Some((vm, instance, function)) = found {
                if !self.reaches(vm, event.visitor) {
                    continue;
                }
                if self.vms[vm].exhausted.get() {
                    // It cannot be called, and to try would take a step from the other packages.
                    self.cut_short();
                    continue;
                }
                if !self.take_step(vm) {
                    return;
                }
                self.call_handler(vm, instance, &function, |lua| {
                    api::event_table(self, lua, event)
                });
            }
        }
    }

    fn answer(self: &Rc<Self>, answer: WindowAnswer) {
        let key = (answer.visit_id, answer.window_id);
        let taken = self.state.borrow_mut().registry.take_window(key);
        let Some((vm, instance, function, items)) = taken else {
            return;
        };
        let Some(function) = function else {
            return;
        };
        self.call_handler(vm, instance, &function, |lua| {
            api::answer_table(lua, &answer, &items)
        });
    }

    /// Asks the deciders of a question in turn, and then the package that defines it. `default` is
    /// the answer if none of them has one.
    fn ask(self: &Rc<Self>, question: Event, default: Value) -> mlua::Result<Value> {
        let none = Vec::new();
        let packages = self.program.deciders.get(&question.name).unwrap_or(&none);
        let chain = self.state.borrow().registry.deciders(&question, packages);
        self.ask_next(chain.into(), 0, question, default)
    }

    /// Asks the deciders from `index` of `chain` on until one has an answer. Each can ask the ones after
    /// it with its `next`. Each takes a step of the [`Cycle`], and it is an error if there is none left.
    /// Those of a package that has nothing to do with the visitor in question are passed over, whoever
    /// defines it included. So are those of a package that has been stopped, but without the one who
    /// defines the question there is no answer then.
    fn ask_next(
        self: &Rc<Self>,
        chain: Rc<[u64]>,
        index: usize,
        question: Event,
        default: Value,
    ) -> mlua::Result<Value> {
        for (index, id) in chain.iter().enumerate().skip(index) {
            let found = self.state.borrow().registry.function(*id);
            let Some((vm, instance, function)) = found else {
                continue;
            };
            if !self.reaches(vm, question.visitor) {
                continue;
            }
            let defines = self.state.borrow().registry.is_definition(*id);
            if self.vms[vm].exhausted.get() {
                if defines {
                    return Err(self.stopped(vm));
                }
                continue;
            }
            if !self.take_step(vm) {
                return Err(mlua::Error::runtime(
                    "scripts bring about too much at once to answer the question",
                ));
            }
            let rest = Rc::new(api::Rest {
                chain: chain.clone(),
                index: index + 1,
                question: question.clone(),
                default: default.clone(),
                outcome: RefCell::new(None),
            });
            let result = self.call(vm, instance, |lua| {
                let table = api::event_table(self, lua, &question)?;
                let next = api::next_function(self, lua, &rest)?;
                Value::from_lua(&function.call::<mlua::Value>((table, next))?)
            });
            // This also ends its `next`.
            let passed_on = Rc::into_inner(rest).and_then(|rest| rest.outcome.into_inner());
            match result {
                // The one who asked has to know that there is no answer.
                Err(error) if defines => return Err(error),
                Err(error) => self.script_failed(vm, instance, &error),
                Ok(Value::Nil) if defines => return Ok(default),
                // It has no opinion.
                Ok(Value::Nil) => {}
                Ok(answer) => return Ok(answer),
            }
            // The ones after it have had their turn, even if they failed.
            if let Some(outcome) = passed_on {
                return outcome;
            }
        }
        Ok(default)
    }
}

fn is_memory_error(error: &mlua::Error) -> bool {
    match error {
        mlua::Error::MemoryError(_) => true,
        mlua::Error::CallbackError { cause, .. } => is_memory_error(cause),
        _ => false,
    }
}

fn shortened(message: &str) -> String {
    message.chars().take(MAX_LOG_CHARS).collect()
}
