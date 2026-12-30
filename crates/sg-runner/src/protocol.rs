//! What the Shared Core and an Origin Runner say to each other: one JSON object on each line.

use std::collections::BTreeMap;
use std::io::{self, BufRead, Read, Write};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::catalog::{CatalogError, CatalogSnapshot, SymbolKind, SymbolRef};

pub const PROTOCOL_VERSION: u32 = 1;
/// Longest line, with its line break.
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

/// A visitor or an object of the Shared Space. The Runner keeps a shadow of each under this, whatever
/// ids its engine gives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Visitor(u64),
    Object(u64),
}

/// The first message, from either side. Both have to agree on all but the `revision` and the
/// `capabilities`, or neither goes on.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Handshake {
    pub protocol: u32,
    pub space_id: String,
    pub origin_id: String,
    /// Of the Catalog that the Shared Space pins, or that the Runner has loaded.
    pub catalog_digest: String,
    /// The build of the Runner. Empty from the Shared Core.
    #[serde(default)]
    pub revision: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// The epoch that the next one follows. The Runner repeats what the Shared Core says.
    pub epoch: u64,
}

/// Something that changes in the world. Runners propose it, scripts edit it, and the Shared Space
/// applies it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Effect {
    /// Begins, or begins anew, for `seconds`, or until it is removed if they are 0.
    BuffApplied {
        target: Subject,
        buff: SymbolRef,
        seconds: f32,
    },
    BuffRemoved {
        target: Subject,
        buff: SymbolRef,
    },
    /// Adds to a number, as damage and healing do.
    AttributeChanged {
        target: Subject,
        attribute: String,
        amount: f32,
    },
    FlyText {
        target: Subject,
        text: String,
        #[serde(default = "white")]
        color: u32,
    },
    /// Plays a client effect at someone.
    EffectPlayed {
        target: Subject,
        effect: String,
    },
    /// Tells a visitor something that nobody says.
    Message {
        target: Subject,
        text: String,
    },
    /// Opens a window that the Runner knows as `window`. The answer comes with [`Call::SuiReply`].
    WindowOpened {
        target: Subject,
        window: String,
        style: WindowStyle,
        title: String,
        prompt: String,
        #[serde(default)]
        items: Vec<String>,
        #[serde(default)]
        max_length: u32,
        #[serde(default = "ok")]
        ok: String,
        #[serde(default)]
        cancel: String,
    },
    WindowClosed {
        target: Subject,
        window: String,
    },
    /// Anything else. The Shared Space gives it no meaning, so that it is for scripts to turn into
    /// something else.
    Custom {
        target: Subject,
        name: String,
        #[serde(default)]
        data: Value,
    },
}

/// What a client opens for a [`Effect::WindowOpened`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowStyle {
    Message,
    List,
    Input,
}

fn white() -> u32 {
    0xFF_FFFF
}

fn ok() -> String {
    "OK".into()
}

impl Effect {
    pub fn target(&self) -> Subject {
        match self {
            Self::BuffApplied { target, .. }
            | Self::BuffRemoved { target, .. }
            | Self::AttributeChanged { target, .. }
            | Self::FlyText { target, .. }
            | Self::EffectPlayed { target, .. }
            | Self::Message { target, .. }
            | Self::WindowOpened { target, .. }
            | Self::WindowClosed { target, .. }
            | Self::Custom { target, .. } => *target,
        }
    }

    /// The symbol of an Origin Galaxy that it is about.
    pub fn symbol(&self) -> Option<&SymbolRef> {
        match self {
            Self::BuffApplied { buff, .. } | Self::BuffRemoved { buff, .. } => Some(buff),
            _ => None,
        }
    }

    /// Checks that whatever it names is in the Catalog, and is of the kind that belongs there.
    pub fn check(&self, catalog: &CatalogSnapshot) -> Result<(), CatalogError> {
        self.symbol()
            .map_or(Ok(()), |symbol| catalog.check_as(SymbolKind::Buffs, symbol))
    }

    /// How many bytes it takes up in a message.
    pub fn wire_bytes(&self) -> usize {
        serde_json::to_vec(self).map_or(usize::MAX, |json| json.len())
    }
}

/// A number of a character with what it can be at most.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Gauge {
    pub current: f32,
    pub maximum: f32,
}

/// Something that a character wears or holds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Equipment {
    pub template: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stats: BTreeMap<String, f64>,
    /// Whatever else its engine has for it.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub native: BTreeMap<String, Value>,
}

/// What is known of a character when its shadow begins. Whatever is missing here is up to the Runner.
/// The numbers are absolute, and each [`Effect::AttributeChanged`] afterwards adds to them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Snapshot {
    /// The object template of the character.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, Gauge>,
    /// By the name that the engines of the game have for it: `upright`, `crouched`, `prone`, `sitting` or
    /// `lyingDown`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub posture: Option<String>,
    /// Skill modifiers and other numbers without a maximum.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stats: BTreeMap<String, f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub equipment: Vec<Equipment>,
    /// Whatever else is known, in the terms of the engine that it is from.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub native: BTreeMap<String, Value>,
}

/// How the shadows of a Runner change. A Runner takes it in without running any trigger of its scripts.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum ShadowPatch {
    /// Someone is there from now on, with what is known of the character.
    Enter {
        subject: Subject,
        name: String,
        /// The Origin Galaxy that they are from.
        home: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<Snapshot>,
    },
    Leave {
        subject: Subject,
    },
    Apply {
        effect: Effect,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncShadow {
    pub space_id: String,
    /// The one after the last, unless `resync`.
    pub epoch: u64,
    /// Whether the Runner first forgets every shadow that it has. Only then may epochs be missing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resync: bool,
    pub patches: Vec<ShadowPatch>,
}

/// What to run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "payload",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum Call {
    Command {
        command: SymbolRef,
        #[serde(default)]
        target: Option<Subject>,
        #[serde(default)]
        args: Value,
    },
    /// A choice from the radial menu of an object.
    MenuSelect { object: Subject, item: String },
    SuiReply {
        window: String,
        confirmed: bool,
        /// Counted from 0.
        #[serde(default)]
        row: Option<u32>,
        #[serde(default)]
        text: String,
    },
    /// The timers of the visit that are due, such as those of `messageTo`. A Runner runs none by itself.
    Timers {},
    Custom {
        name: String,
        #[serde(default)]
        data: Value,
    },
}

impl Call {
    /// The symbol of an Origin Galaxy that it is about.
    pub fn symbol(&self) -> Option<&SymbolRef> {
        match self {
            Self::Command { command, .. } => Some(command),
            _ => None,
        }
    }

    /// Checks that whatever it names is in the Catalog, and is of the kind that belongs there.
    pub fn check(&self, catalog: &CatalogSnapshot) -> Result<(), CatalogError> {
        self.symbol().map_or(Ok(()), |symbol| {
            catalog.check_as(SymbolKind::Commands, symbol)
        })
    }
}

/// Runs something on shadows as they are at `revision`, the epoch of the last change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Invoke {
    pub tx_id: u64,
    pub revision: u64,
    pub actor: Subject,
    #[serde(flatten)]
    pub call: Call,
}

/// What came of an [`Invoke`]. None of it holds until a [`CommitDelta`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProposedEffects {
    pub tx_id: u64,
    pub effects: Vec<Effect>,
    /// What the Runner knows its speculative changes by, for its log.
    #[serde(default)]
    pub handle: String,
    /// Why it did not run. It has no effects then.
    #[serde(default)]
    pub error: Option<String>,
    /// When to send [`Call::Timers`], counted from now.
    #[serde(default)]
    pub next_timer_ms: Option<u64>,
}

/// What the Shared Space made of the proposal. The Runner's shadows end up like this, and whatever it
/// changed that is not here is undone, while what its scripts keep to themselves stays.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitDelta {
    pub tx_id: u64,
    /// The one after the last.
    pub epoch: u64,
    pub applied_effects: Vec<Effect>,
}

/// Undoes all that came of an [`Invoke`], also what scripts keep to themselves.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Abort {
    pub tx_id: u64,
    #[serde(default)]
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum Message {
    Handshake(Handshake),
    SyncShadow(SyncShadow),
    Invoke(Invoke),
    ProposedEffects(ProposedEffects),
    CommitDelta(CommitDelta),
    Abort(Abort),
}

pub fn write_message(to: &mut impl Write, message: &Message) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    if line.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a message has up to {MAX_MESSAGE_BYTES} bytes, not {}",
                line.len()
            ),
        ));
    }
    to.write_all(&line)?;
    to.flush()
}

/// Waits for the next message. `None` once the other side has closed the connection.
pub fn read_message(from: &mut impl BufRead) -> io::Result<Option<Message>> {
    let invalid = |message: String| io::Error::new(io::ErrorKind::InvalidData, message);
    let mut line = Vec::new();
    from.take(MAX_MESSAGE_BYTES as u64)
        .read_until(b'\n', &mut line)?;
    if line.is_empty() {
        return Ok(None);
    }
    if !line.ends_with(b"\n") {
        return Err(invalid(format!(
            "a message ends with a line break within {MAX_MESSAGE_BYTES} bytes"
        )));
    }
    let message = serde_json::from_slice(&line);
    message
        .map(Some)
        .map_err(|error| invalid(error.to_string()))
}
