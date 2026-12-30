//! Origin Runners as the Shared Core knows them: what they export, and how it talks to them.
//!
//! A [`CatalogSnapshot`] holds the symbols of one Origin Galaxy as its engine emitted them. A
//! [`RunnerSession`] keeps the Shared Core's side of the Runner Protocol and a [`Worker`] the
//! Runner's. Neither does any I/O: they take and give [`Message`]s, which [`write_message`] and
//! [`read_message`] put on a TCP or Unix socket as one line of JSON each.

mod agreed;
mod catalog;
mod protocol;
mod session;
pub mod source;
mod worker;

pub use agreed::AgreedEffect;
pub use catalog::{
    Buff, BuffEffect, BuffEffectKind, Catalog, CatalogError, CatalogSnapshot, Command, Entry,
    Skill, State, SymbolKind, SymbolRef, Table, Template, CATALOG_SCHEMA_VERSION,
};
pub use protocol::{
    read_message, write_message, Abort, Call, CommitDelta, Effect, Equipment, Gauge, Handshake,
    Invoke, Message, ProposedEffects, ShadowPatch, Snapshot, Subject, SyncShadow, WindowStyle,
    MAX_MESSAGE_BYTES, PROTOCOL_VERSION,
};
pub use session::{RunnerSession, SessionError};
pub use worker::{Engine, Worker, WorkerError};
