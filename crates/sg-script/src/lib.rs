//! Runs the scripts of a Shared Space.
//!
//! A [`Package`] is a directory of Luau scripts, data tables and text: a Script Module, or the
//! scripts that belong to one Shared Space. A [`Program`] is every package of a Shared Space, with
//! the order in which they decide what more than one of them wants to decide. A [`Runtime`] runs a
//! program.
//!
//! Each package has a Luau state of its own, without access to files, network, environment or other
//! packages' variables, and with bounds on its memory and time. What it can do to the Shared Space is
//! what [`Host`] offers. A runtime does no I/O, is not `Send`, and blocks its caller for as long as
//! scripts run, so it belongs on a thread that nothing else waits for.

mod host;
mod limits;
mod package;
mod program;
mod runtime;
mod scan;
mod table;
mod value;

pub use host::{
    Action, Attribute, Change, Flight, FlightPlace, Host, HostError, NumberRule, OriginReply,
    OriginRequest, Performance, Performer, Place, Placed, PlacedScript, Presence, Rule, Rules,
    SceneInfo, SceneKind, Shot, Spawn, State, Subject, VisitorInfo, Window, WindowAnswer,
    WindowKind,
};
pub use limits::Limits;
pub use package::{
    AttachTo, Attachment, Package, PackageError, MAX_PACKAGE_BYTES, MAX_PACKAGE_FILES,
};
pub use program::{Program, ProgramError};
pub use runtime::{Event, Runtime, StartError, Verdict};
pub use value::{Value, ValueError};
