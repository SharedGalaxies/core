//! A Shared Space that writes down what scripts do to it.

#![allow(dead_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use sg_script::*;

#[derive(Default)]
pub struct Recorder {
    next_id: Cell<u32>,
    pub log: RefCell<Vec<String>>,
    pub windows: RefCell<BTreeMap<(u64, u32), Window>>,
    pub objects: RefCell<BTreeMap<u64, (String, Spawn)>>,
    /// What the scene starts with.
    pub placed: RefCell<Vec<Placed>>,
    pub scene: Cell<SceneInfo>,
    /// The ground is level, at this height.
    pub ground: Cell<Option<f32>>,
    pub water: Cell<Option<f32>>,
    pub changes: RefCell<Vec<(String, u64, Change)>>,
    pub performances: RefCell<Vec<Performance>>,
    pub told: RefCell<Vec<(Option<Vec<u64>>, String)>>,
    /// The rules that hold, by id, with the package that set them up.
    pub rules: RefCell<BTreeMap<u64, (String, Rules)>>,
    /// What galaxies have yet to answer, by id, with the package that asks and the visitor.
    pub requests: RefCell<BTreeMap<u64, (String, u64, OriginRequest)>>,
    /// How visitors fly, for those who do.
    pub flights: RefCell<BTreeMap<u64, Flight>>,
    pub shots: RefCell<Vec<Shot>>,
    /// Everything shown of a game, as text.
    pub shown: RefCell<Vec<String>>,
    /// Visitors who have left, which scripts have yet to hear of.
    pub gone: RefCell<BTreeSet<u64>>,
    /// CPU time that it takes to create an object.
    pub spawn_time: Cell<Duration>,
    /// CPU time that it takes to remove an object.
    pub removal_time: Cell<Duration>,
}

#[cfg(unix)]
fn thread_cpu_time() -> Duration {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::try_from(time).unwrap()
}

#[cfg(windows)]
fn thread_cpu_time() -> Duration {
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    extern "system" {
        fn GetCurrentThread() -> *mut core::ffi::c_void;
        fn GetThreadTimes(
            thread: *mut core::ffi::c_void,
            creation: *mut FileTime,
            exit: *mut FileTime,
            kernel: *mut FileTime,
            user: *mut FileTime,
        ) -> i32;
    }
    let to_u64 = |ft: FileTime| (u64::from(ft.high) << 32) | u64::from(ft.low);
    let mut creation = FileTime { low: 0, high: 0 };
    let mut exit = FileTime { low: 0, high: 0 };
    let mut kernel = FileTime { low: 0, high: 0 };
    let mut user = FileTime { low: 0, high: 0 };
    let ok = unsafe {
        GetThreadTimes(
            GetCurrentThread(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return Duration::ZERO;
    }
    let ticks_100ns = to_u64(kernel).saturating_add(to_u64(user));
    Duration::new(
        ticks_100ns / 10_000_000,
        ((ticks_100ns % 10_000_000) * 100) as u32,
    )
}

/// Uses up CPU time of this thread. How long that takes depends on what else the machine does, but what
/// it counts for in the limits does not.
fn spend(time: Duration) {
    let begun = thread_cpu_time();
    while thread_cpu_time().saturating_sub(begun) < time {}
}

impl Recorder {
    fn next_id(&self) -> u32 {
        self.next_id.set(self.next_id.get() + 1);
        self.next_id.get()
    }

    fn check_here(&self, subject: Subject) -> Result<(), HostError> {
        match subject {
            Subject::Visitor(id) if self.gone.borrow().contains(&id) => Err(HostError::Gone),
            _ => Ok(()),
        }
    }

    /// Everything logged since the last call.
    pub fn take_log(&self) -> Vec<String> {
        self.log.take()
    }

    /// The id of the open window with this title.
    pub fn window(&self, visit_id: u64, title: &str) -> u32 {
        let windows = self.windows.borrow();
        let mut found = windows
            .iter()
            .filter(|((visit, _), w)| *visit == visit_id && w.title == title);
        found.next().expect("no such window").0 .1
    }
}

impl Host for Recorder {
    fn presence(&self, visit_id: u64) -> Option<Presence> {
        self.check_here(Subject::Visitor(visit_id)).ok()?;
        let place = Place {
            x: visit_id as f32,
            ..Place::default()
        };
        Some(Presence {
            place,
            posture: "standing".into(),
        })
    }

    fn flight(&self, visit_id: u64) -> Option<Flight> {
        self.flights.borrow().get(&visit_id).cloned()
    }

    fn place_flight(&self, visit_id: u64, to: FlightPlace) -> Result<(), HostError> {
        self.check_here(Subject::Visitor(visit_id))?;
        let mut flights = self.flights.borrow_mut();
        let flight = flights
            .get_mut(&visit_id)
            .ok_or("the visitor does not fly")?;
        flight.at = to;
        Ok(())
    }

    fn show_shot(&self, shot: Shot) -> Result<(), HostError> {
        self.check_here(shot.shooter)?;
        self.shots.borrow_mut().push(shot);
        Ok(())
    }

    fn open_window(&self, visit_id: u64, window: Window) -> Result<u32, HostError> {
        self.check_here(Subject::Visitor(visit_id))?;
        let id = self.next_id();
        self.windows.borrow_mut().insert((visit_id, id), window);
        Ok(id)
    }

    fn close_window(&self, visit_id: u64, window_id: u32) {
        self.windows.borrow_mut().remove(&(visit_id, window_id));
    }

    fn placed(&self) -> Vec<Placed> {
        self.placed.borrow().clone()
    }

    fn scene(&self) -> SceneInfo {
        self.scene.get()
    }

    fn ground(&self, _: f32, _: f32) -> Option<f32> {
        self.ground.get()
    }

    fn floor(&self, _: u32, _: f32, _: f32) -> Option<f32> {
        self.ground.get()
    }

    fn water(&self, _: f32, _: f32) -> Option<f32> {
        self.water.get()
    }

    fn distance(&self, from: Place, to: Place) -> Option<f32> {
        let square = (from.x - to.x).powi(2) + (from.y - to.y).powi(2) + (from.z - to.z).powi(2);
        (from.cell == to.cell).then(|| square.sqrt())
    }

    fn change_object(&self, package: &str, id: u64, change: Change) -> Result<(), HostError> {
        let change = (package.to_owned(), id, change);
        self.changes.borrow_mut().push(change);
        Ok(())
    }

    fn spawn(&self, package: &str, spawn: Spawn) -> Result<u64, HostError> {
        if spawn.template.is_empty() {
            return Err("there is no template".into());
        }
        spend(self.spawn_time.get());
        let id = self.next_id().into();
        self.objects
            .borrow_mut()
            .insert(id, (package.to_owned(), spawn));
        Ok(id)
    }

    fn move_object(&self, _: &str, id: u64, place: Place, _: f32) -> Result<(), HostError> {
        self.objects
            .borrow_mut()
            .get_mut(&id)
            .expect("unknown object")
            .1
            .place = place;
        Ok(())
    }

    fn remove_object(&self, _: &str, id: u64) {
        spend(self.removal_time.get());
        self.objects.borrow_mut().remove(&id);
    }

    fn perform(&self, _: &str, performance: Performance) -> Result<(), HostError> {
        if performance.animation == "no such/../path" {
            return Err("the animation is not a path".into());
        }
        if let Performer::Visitor(id) = performance.performer {
            self.check_here(Subject::Visitor(id))?;
        }
        self.performances.borrow_mut().push(performance);
        Ok(())
    }

    fn tell(&self, audience: Option<Vec<u64>>, text: String) -> Result<(), HostError> {
        self.told.borrow_mut().push((audience, text));
        Ok(())
    }

    fn add_rules(&self, package: &str, rules: Rules) -> Result<u64, HostError> {
        let id = self.next_id().into();
        let rules = (package.to_owned(), rules);
        self.rules.borrow_mut().insert(id, rules);
        Ok(id)
    }

    fn remove_rules(&self, id: u64) {
        self.rules.borrow_mut().remove(&id);
    }

    fn ask_origin(
        &self,
        package: &str,
        visit_id: u64,
        request: OriginRequest,
    ) -> Result<u64, HostError> {
        let id = self.next_id().into();
        let request = (package.to_owned(), visit_id, request);
        self.requests.borrow_mut().insert(id, request);
        Ok(id)
    }

    fn forget_request(&self, call_id: u64) {
        self.requests.borrow_mut().remove(&call_id);
    }

    fn show_attribute(&self, subject: Subject, attribute: Attribute) -> Result<(), HostError> {
        self.check_here(subject)?;
        let mut shown = format!("{subject:?} {} {:?}", attribute.name, attribute.shown);
        if let Some(label) = attribute.label {
            shown += &format!(" `{label}`");
        }
        self.shown.borrow_mut().push(shown);
        Ok(())
    }

    fn show_state(&self, subject: Subject, state: State) -> Result<(), HostError> {
        self.check_here(subject)?;
        let State { name, active, .. } = state;
        let shown = format!("{subject:?} {name} {active} {}", state.seconds);
        self.shown.borrow_mut().push(shown);
        Ok(())
    }

    fn show_fly_text(
        &self,
        subject: Subject,
        text: String,
        color: u32,
        audience: Option<Vec<u64>>,
    ) -> Result<(), HostError> {
        self.check_here(subject)?;
        let shown = format!("{subject:?} `{text}` {color:06x} {audience:?}");
        self.shown.borrow_mut().push(shown);
        Ok(())
    }

    fn show_action(&self, action: Action) -> Result<(), HostError> {
        let Action { actor, target, .. } = action;
        self.check_here(actor)?;
        target.map_or(Ok(()), |target| self.check_here(target))?;
        let shown = format!("{actor:?} {} {target:?}", action.animation);
        self.shown.borrow_mut().push(shown);
        Ok(())
    }

    fn log(&self, package: &str, message: &str) {
        self.log.borrow_mut().push(format!("{package}: {message}"));
    }
}

pub fn package(files: &[(&str, &str)]) -> Arc<Package> {
    let files = files
        .iter()
        .map(|(path, text)| (path.to_string(), text.to_string()));
    Arc::new(Package::from_files(files.collect()).unwrap())
}

/// A package with a single script, attached to the space.
pub fn single(id: &str, script: &str) -> Arc<Package> {
    let manifest =
        format!("id = \"{id}\"\nattach = [{{ script = \"main.luau\", to = \"space\" }}]");
    package(&[("module.toml", &manifest), ("main.luau", script)])
}

pub fn program(packages: Vec<Arc<Package>>) -> Program {
    Program::new(packages, &BTreeMap::new()).unwrap()
}

pub fn start_with(program: Program, limits: Limits) -> (Runtime, Rc<Recorder>) {
    let host = Rc::new(Recorder::default());
    let runtime = Runtime::start(program, host.clone(), limits, "test_space").unwrap();
    (runtime, host)
}

pub fn start(packages: Vec<Arc<Package>>) -> (Runtime, Rc<Recorder>) {
    start_with(program(packages), Limits::default())
}

pub fn visitor(visit_id: u64, name: &str) -> VisitorInfo {
    VisitorInfo {
        visit_id,
        name: name.into(),
        galaxy: "home".into(),
        character: format!("home/{visit_id}"),
        title: String::new(),
        is_spectator: false,
        supports: Default::default(),
    }
}

pub fn enter(runtime: &Runtime, visit_id: u64, name: &str) {
    runtime.visitor_entered(visitor(visit_id, name), Value::Nil);
}

pub fn event(name: &str, visitor: Option<u64>, data: serde_json::Value) -> Event {
    Event {
        name: name.into(),
        visitor,
        object: None,
        data: data.into(),
    }
}
