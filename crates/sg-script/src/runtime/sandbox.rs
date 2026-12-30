//! A Luau state that can compute and nothing else, and the bounds on it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::{Lua, LuaOptions, StdLib, VmState};

use crate::host::Host;
use crate::limits::Limits;

/// How often Luau asks whether to go on, per look at the clock. It asks at every call and at every
/// turn of a loop.
const CHECKS_PER_LOOK: u32 = 16;

const PRELUDE: &str = include_str!("../prelude.luau");

/// Globals that could load code, tell the state of the garbage collector, or make code slow by
/// changing its environment.
const REMOVED_GLOBALS: [&str; 10] = [
    "collectgarbage",
    "debug",
    "gcinfo",
    "getfenv",
    "loadstring",
    "newproxy",
    "os",
    "require",
    "setfenv",
    "_G",
];

/// CPU time of this thread. Unlike the time on the wall, it does not run while other programs keep the
/// machine busy.
#[cfg(unix)]
pub(super) fn cpu_time() -> Duration {
    let time = rustix::time::clock_gettime(rustix::time::ClockId::ThreadCPUTime);
    Duration::new(
        time.tv_sec.unsigned_abs(),
        u32::try_from(time.tv_nsec).unwrap_or(0),
    )
}

/// CPU time of this thread on Windows (`GetThreadTimes` returns 100 ns intervals).
#[cfg(windows)]
pub(super) fn cpu_time() -> Duration {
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
    // SAFETY: `GetCurrentThread` returns a valid pseudo-handle and all four out-pointers are valid.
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

/// When the innermost call into a package has to be over.
#[derive(Clone, Copy)]
pub(super) struct Deadline {
    /// The CPU time cannot be over before this, and it is much cheaper to look at.
    wall: Instant,
    cpu: Duration,
    passed: bool,
}

/// Stops calls that take too long.
#[derive(Default)]
pub(super) struct Clock {
    deadline: Cell<Option<Deadline>>,
    checks: Cell<u32>,
}

impl Clock {
    /// Begins a call and returns the deadline of the one that it is part of, which gives it half of
    /// the time it has left.
    pub fn begin(&self, call_time: Duration) -> Option<Deadline> {
        let now = cpu_time();
        let outer = self.deadline.get();
        let left = match outer {
            Some(outer) => outer.cpu.saturating_sub(now) / 2,
            None => call_time,
        };
        self.deadline.set(Some(Deadline {
            wall: Instant::now() + left,
            cpu: now + left,
            passed: false,
        }));
        outer
    }

    pub fn end(&self, outer: Option<Deadline>) {
        self.deadline.set(outer);
    }

    /// Whether the current call took too long, and was stopped.
    pub fn has_passed(&self) -> bool {
        self.deadline.get().is_some_and(|deadline| deadline.passed)
    }

    fn check(&self) -> bool {
        let Some(deadline) = self.deadline.get() else {
            return true;
        };
        if deadline.passed {
            return false;
        }
        let checks = self.checks.get().wrapping_add(1);
        self.checks.set(checks);
        if checks % CHECKS_PER_LOOK != 0
            || Instant::now() < deadline.wall
            || cpu_time() < deadline.cpu
        {
            return true;
        }
        // Catching the error does not help: the next check fails as well.
        self.deadline.set(Some(Deadline {
            passed: true,
            ..deadline
        }));
        false
    }
}

/// An amount that is used up and comes back over time.
pub(super) struct Bucket {
    level: Cell<f64>,
    filled: Cell<Instant>,
    burst: f64,
    per_second: f64,
}

impl Bucket {
    pub fn new(burst: f64, per_second: f64, now: Instant) -> Self {
        Self {
            level: Cell::new(burst),
            filled: Cell::new(now),
            burst,
            per_second,
        }
    }

    /// Uses up `amount`, or nothing if there is less.
    pub fn take(&self, amount: f64, now: Instant) -> bool {
        let passed = now.duration_since(self.filled.replace(now)).as_secs_f64();
        let level = (self.level.get() + passed * self.per_second).min(self.burst);
        let enough = level >= amount;
        self.level.set(if enough { level - amount } else { level });
        enough
    }
}

/// What a package runs in.
pub(super) struct Vm {
    /// `None` after the package was stopped.
    pub lua: RefCell<Option<Lua>>,
    /// CPU seconds.
    pub cpu: Bucket,
    pub effects: Bucket,
    /// The package used more CPU time than it may.
    pub exhausted: Cell<bool>,
}

impl Vm {
    pub fn new(limits: &Limits, clock: Rc<Clock>, host: &dyn Host) -> mlua::Result<Self> {
        let libraries = StdLib::COROUTINE
            | StdLib::TABLE
            | StdLib::STRING
            | StdLib::UTF8
            | StdLib::BIT
            | StdLib::MATH
            | StdLib::BUFFER
            | StdLib::VECTOR;
        let lua = Lua::new_with(libraries, LuaOptions::default())?;
        for name in REMOVED_GLOBALS {
            lua.globals().raw_set(name, mlua::Value::Nil)?;
        }
        lua.load(PRELUDE).set_name("=prelude").exec()?;
        if let Some(seed) = host.random_seed() {
            let math: mlua::Table = lua.globals().raw_get("math")?;
            math.raw_get::<mlua::Function>("randomseed")?
                .call::<()>(seed)?;
        }
        lua.set_memory_limit(limits.memory)?;
        lua.set_interrupt(move |_| match clock.check() {
            true => Ok(VmState::Continue),
            false => Err(mlua::Error::runtime("the script takes too long")),
        });
        let now = host.now();
        Ok(Self {
            lua: RefCell::new(Some(lua)),
            cpu: Bucket::new(limits.cpu_burst.as_secs_f64(), limits.cpu_share, now),
            effects: Bucket::new(limits.effects_burst, limits.effects_per_second, now),
            exhausted: Cell::new(false),
        })
    }
}
