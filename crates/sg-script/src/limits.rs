//! What one package may use.

use std::time::Duration;

/// Bounds on the packages of a Shared Space. Except for those on a cycle, they hold for each package
/// alone, so that one cannot use up what belongs to another.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// Memory of the package's Luau state, in bytes.
    pub memory: usize,
    /// CPU time of one call into the package. The call is then aborted with an error.
    pub call_time: Duration,
    /// The part of a CPU core that the package may use in the long run.
    pub cpu_share: f64,
    /// CPU time that the package may use beyond its share before it is stopped for good.
    pub cpu_burst: Duration,
    /// Things done to the Shared Space, such as sounds, speech and events sent, per second in the long
    /// run.
    pub effects_per_second: f64,
    /// How many of these can happen at once.
    pub effects_burst: f64,
    /// Scripts running, over all their attachments.
    pub max_instances: usize,
    /// Handlers and timers.
    pub max_handlers: usize,
    /// Windows open for one visitor. The Shared Core allows 8 for all packages together.
    pub max_windows_per_visitor: usize,
    /// Requests that one visitor's galaxy has yet to answer.
    pub max_requests_per_visitor: usize,
    /// How long a galaxy may take to answer. A script is then told that it did not.
    pub answer_time: Duration,
    /// Handlers and deciders called and scripts started, over all packages, because of one thing that
    /// happened. A cycle includes the events that they send and the questions that they ask in turn.
    /// What is left of it is then dropped.
    pub cycle_steps: usize,
    /// CPU time of such a cycle.
    pub cycle_time: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            memory: 32 * 1024 * 1024,
            call_time: Duration::from_millis(50),
            cpu_share: 0.2,
            cpu_burst: Duration::from_secs(1),
            effects_per_second: 100.0,
            effects_burst: 400.0,
            max_instances: 1024,
            max_handlers: 8192,
            max_windows_per_visitor: 3,
            max_requests_per_visitor: 16,
            answer_time: Duration::from_secs(5),
            cycle_steps: 4096,
            cycle_time: Duration::from_millis(500),
        }
    }
}
