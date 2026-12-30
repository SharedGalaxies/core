//! The Shared Core's side of the Runner Protocol.

use std::collections::VecDeque;
use std::sync::Arc;

use crate::catalog::{CatalogError, CatalogSnapshot};
use crate::protocol::{
    Abort, Call, CommitDelta, Effect, Handshake, Invoke, Message, ProposedEffects, ShadowPatch,
    Subject, SyncShadow, MAX_MESSAGE_BYTES, PROTOCOL_VERSION,
};

/// Why a Runner cannot be used, or did not do what it was asked for.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("the Runner of `{origin}` is not admitted: {reason}")]
    NotAdmitted { origin: String, reason: String },
    #[error("the Runner of `{origin}` broke the protocol: {reason}")]
    Protocol { origin: String, reason: String },
    #[error("transaction {tx_id} of the Runner of `{origin}` is not open")]
    NotOpen { origin: String, tx_id: u64 },
    #[error("the shadows of the Runner of `{origin}` are not what the Shared Space has, and have to be synchronized anew")]
    Stale { origin: String },
    #[error("transaction {tx_id} of the Runner of `{origin}` is still open")]
    Busy { origin: String, tx_id: u64 },
    #[error("a change of the shadows takes up {bytes} bytes, and a message has room for {most}")]
    TooLarge { bytes: usize, most: usize },
    #[error(transparent)]
    Catalog(#[from] CatalogError),
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    /// It has not said who it is.
    Greeting,
    Ready,
    /// For good, and why.
    Refused(String),
}

/// A transaction that the Runner has been sent and that is neither committed nor aborted. There is
/// never more than one: an engine that changes its objects in place cannot undo one transaction from
/// under another.
#[derive(Clone, Copy, Debug)]
struct Open {
    tx_id: u64,
    is_answered: bool,
}

/// Splits changes up so that each part fits into a message that has room for `most` bytes of them. There
/// is always at least one part. An error if one of them does not fit into any.
fn in_parts(patches: Vec<ShadowPatch>, most: usize) -> Result<Vec<Vec<ShadowPatch>>, SessionError> {
    let mut parts = vec![Vec::new()];
    let mut bytes = 0;
    for patch in patches {
        let more = bytes_of(&patch);
        if more > most {
            return Err(SessionError::TooLarge { bytes: more, most });
        }
        if bytes + more > most / 2 && bytes > 0 {
            parts.push(Vec::new());
            bytes = 0;
        }
        bytes += more;
        parts.last_mut().expect("there is one").push(patch);
    }
    Ok(parts)
}

/// What a change takes up in a message, with the comma.
fn bytes_of(patch: &ShadowPatch) -> usize {
    serde_json::to_vec(patch).map_or(usize::MAX, |json| json.len() + 1)
}

enum Queued {
    Sync {
        patches: Vec<ShadowPatch>,
        resync: bool,
    },
    Invoke {
        tx_id: u64,
        actor: Subject,
        call: Call,
    },
}

/// The connection of one Shared Space to one Origin Runner.
///
/// Whoever holds it sends what [`Self::take_outbox`] returns, in order, and passes on what arrives.
pub struct RunnerSession {
    space_id: String,
    catalog: Arc<CatalogSnapshot>,
    phase: Phase,
    epoch: u64,
    last_tx: u64,
    open: Option<Open>,
    /// Whether the shadows differ from what the Shared Space has. Nothing runs on them until a
    /// [`Self::resync`].
    is_stale: bool,
    /// Whether whoever keeps the shadows is still putting on them what a [`Self::resync`] did not say.
    /// Changes go through, and nothing runs until the [`Self::release`].
    is_held: bool,
    /// What waits until the open transaction is over.
    queue: VecDeque<Queued>,
    outbox: Vec<Message>,
}

impl RunnerSession {
    /// Greets a Runner that has to run with exactly this Catalog.
    pub fn new(space_id: impl Into<String>, catalog: Arc<CatalogSnapshot>) -> Self {
        let mut session = Self {
            space_id: space_id.into(),
            catalog,
            phase: Phase::Greeting,
            epoch: 0,
            last_tx: 0,
            open: None,
            is_stale: false,
            is_held: false,
            queue: VecDeque::new(),
            outbox: Vec::new(),
        };
        session.greet();
        session
    }

    fn greet(&mut self) {
        self.outbox = vec![Message::Handshake(Handshake {
            protocol: PROTOCOL_VERSION,
            space_id: self.space_id.clone(),
            origin_id: self.catalog.origin_id.clone(),
            catalog_digest: self.catalog.digest().to_owned(),
            revision: String::new(),
            capabilities: Vec::new(),
            epoch: self.epoch,
        })];
    }

    /// Starts over with a new connection, whose Runner knows nothing. Epochs and transactions go on
    /// counting. Returns the transactions that are lost; nothing
    /// runs until a [`Self::resync`] says again what the shadows are, and a [`Self::release`] follows.
    pub fn reconnect(&mut self) -> Vec<u64> {
        let queued = std::mem::take(&mut self.queue);
        let queued = queued.into_iter().filter_map(|queued| match queued {
            Queued::Invoke { tx_id, .. } => Some(tx_id),
            Queued::Sync { .. } => None,
        });
        let lost = self.open.take().map(|open| open.tx_id);
        let lost = lost.into_iter().chain(queued).collect();
        self.phase = Phase::Greeting;
        self.is_stale = true;
        self.is_held = false;
        self.greet();
        lost
    }

    /// The Catalog that the Runner has proven to run with. An error until then, so that no script
    /// starts with another.
    pub fn catalog(&self) -> Result<&Arc<CatalogSnapshot>, SessionError> {
        self.check_ready()?;
        Ok(&self.catalog)
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Whether a transaction is open, so that a [`Self::resync`] has to wait.
    pub fn is_busy(&self) -> bool {
        self.open.is_some()
    }

    /// Says that the shadows are not what the Shared Space has any more. Nothing that waits is sent until a
    /// [`Self::resync`], also once the open transaction is over.
    pub fn freeze(&mut self) {
        self.is_stale = true;
    }

    /// How many bytes of changes fit into one message.
    fn room(&self) -> usize {
        let empty = Message::SyncShadow(SyncShadow {
            space_id: self.space_id.clone(),
            epoch: u64::MAX,
            resync: true,
            patches: Vec::new(),
        });
        // A line break ends it.
        let around = serde_json::to_vec(&empty).map_or(MAX_MESSAGE_BYTES, |json| json.len() + 1);
        MAX_MESSAGE_BYTES.saturating_sub(around)
    }

    /// The messages to send, in order.
    pub fn take_outbox(&mut self) -> Vec<Message> {
        std::mem::take(&mut self.outbox)
    }

    fn check_ready(&self) -> Result<(), SessionError> {
        let reason = match &self.phase {
            Phase::Ready => return Ok(()),
            Phase::Greeting => "it has not said which Catalog it runs with",
            Phase::Refused(reason) => reason,
        };
        Err(SessionError::NotAdmitted {
            origin: self.catalog.origin_id.clone(),
            reason: reason.to_owned(),
        })
    }

    /// Takes in a message. Returns a proposal to decide about, unless it is one that nobody waits for,
    /// such as the answer to a transaction that is over.
    pub fn receive(&mut self, message: Message) -> Result<Option<ProposedEffects>, SessionError> {
        match (message, &self.phase) {
            (Message::Handshake(handshake), Phase::Greeting) => {
                if let Err(reason) = self.agree(&handshake) {
                    self.phase = Phase::Refused(reason);
                    self.queue.clear();
                    self.check_ready()?;
                }
                self.phase = Phase::Ready;
                self.advance();
                Ok(None)
            }
            (Message::ProposedEffects(proposed), Phase::Ready) => self.proposed(proposed),
            (_, Phase::Ready) => Err(self.broken("it may only answer to what it is to run")),
            _ => {
                self.check_ready()?;
                Ok(None)
            }
        }
    }

    fn agree(&self, other: &Handshake) -> Result<(), String> {
        for (what, pinned, said) in [
            (
                "protocol",
                &*PROTOCOL_VERSION.to_string(),
                &*other.protocol.to_string(),
            ),
            ("origin_id", &self.catalog.origin_id, &other.origin_id),
            ("space_id", &self.space_id, &other.space_id),
            (
                "catalog_digest",
                self.catalog.digest(),
                &other.catalog_digest,
            ),
            ("epoch", &self.epoch.to_string(), &other.epoch.to_string()),
        ] {
            if pinned != said {
                return Err(format!(
                    "its `{what}` is `{said}`, and the Shared Space pins `{pinned}`"
                ));
            }
        }
        Ok(())
    }

    fn broken(&self, reason: impl Into<String>) -> SessionError {
        SessionError::Protocol {
            origin: self.catalog.origin_id.clone(),
            reason: reason.into(),
        }
    }

    fn proposed(
        &mut self,
        proposed: ProposedEffects,
    ) -> Result<Option<ProposedEffects>, SessionError> {
        let tx_id = proposed.tx_id;
        if tx_id > self.last_tx {
            return Err(self.broken(format!("nobody began transaction {tx_id}")));
        }
        match &mut self.open {
            Some(open) if open.tx_id == tx_id && !open.is_answered => open.is_answered = true,
            _ => return Ok(None),
        }
        // Nothing of a proposal is used if it names something that is not in the pinned Catalog.
        let mut effects = proposed.effects.iter();
        if let Err(error) = effects.try_for_each(|effect| effect.check(&self.catalog)) {
            self.abort(tx_id, &error.to_string());
            return Ok(Some(ProposedEffects {
                tx_id,
                error: Some(error.to_string()),
                ..ProposedEffects::default()
            }));
        }
        Ok(Some(proposed))
    }

    /// Changes the shadows, once no transaction is open. Between a [`Self::resync`] and the
    /// [`Self::release`], that comes before whatever waits to run.
    pub fn sync(&mut self, patches: Vec<ShadowPatch>) -> Result<(), SessionError> {
        self.check_current()?;
        self.check_patches(&patches)?;
        let bytes = patches.iter().map(bytes_of).fold(0, usize::saturating_add);
        let most = self.room();
        if bytes > most {
            return Err(SessionError::TooLarge { bytes, most });
        }
        let change = Queued::Sync {
            patches,
            resync: false,
        };
        let is_call = |queued: &Queued| matches!(queued, Queued::Invoke { .. });
        let first_call = self.queue.iter().position(is_call);
        match first_call.filter(|_| self.is_held) {
            Some(index) => self.queue.insert(index, change),
            None => self.queue.push_back(change),
        }
        self.advance();
        Ok(())
    }

    /// Says anew what all the shadows are. It takes the place of the changes that still wait, and comes
    /// before whatever else does. After an error, everything is as it was, and what was stale still is.
    ///
    /// The Shared Space may not know of everything that was on the shadows. So nothing runs before the
    /// [`Self::release`], and what [`Self::sync`] adds until then is there when it does.
    ///
    /// It is an error while a transaction is open: the state that `patches` tell of would be older than
    /// what that one comes to, and undo it.
    pub fn resync(&mut self, patches: Vec<ShadowPatch>) -> Result<(), SessionError> {
        self.check_ready()?;
        if let Some(Open { tx_id, .. }) = self.open {
            let origin = self.catalog.origin_id.clone();
            return Err(SessionError::Busy { origin, tx_id });
        }
        self.check_patches(&patches)?;
        // What is known of everyone at once may not fit into one message.
        let mut parts = in_parts(patches, self.room())?;
        self.queue
            .retain(|queued| !matches!(queued, Queued::Sync { .. }));
        while let Some(patches) = parts.pop() {
            let resync = parts.is_empty();
            self.queue.push_front(Queued::Sync { patches, resync });
        }
        self.is_stale = false;
        self.is_held = true;
        self.advance();
        Ok(())
    }

    /// Says that the shadows are complete after a [`Self::resync`], so that what waits can run.
    pub fn release(&mut self) {
        self.is_held = false;
        self.advance();
    }

    fn check_patches(&self, patches: &[ShadowPatch]) -> Result<(), CatalogError> {
        patches.iter().try_for_each(|patch| match patch {
            ShadowPatch::Apply { effect } => effect.check(&self.catalog),
            ShadowPatch::Enter { .. } | ShadowPatch::Leave { .. } => Ok(()),
        })
    }

    /// Whether the shadows are what the Shared Space has.
    fn check_current(&self) -> Result<(), SessionError> {
        self.check_ready()?;
        if self.is_stale {
            let origin = self.catalog.origin_id.clone();
            return Err(SessionError::Stale { origin });
        }
        Ok(())
    }

    /// Has the Runner run something, once no transaction is open and the shadows are complete. Returns
    /// the id of the transaction.
    pub fn invoke(&mut self, actor: Subject, call: Call) -> Result<u64, SessionError> {
        self.check_current()?;
        call.check(&self.catalog)?;
        self.last_tx += 1;
        let tx_id = self.last_tx;
        self.queue.push_back(Queued::Invoke { tx_id, actor, call });
        self.advance();
        Ok(tx_id)
    }

    /// Tells the Runner what has been applied, after the Shared Space did so. If that cannot be said in
    /// terms of the Catalog, the Runner undoes the transaction, and its shadows have to be
    /// [synchronized anew](Self::resync).
    pub fn commit(&mut self, tx_id: u64, applied: Vec<Effect>) -> Result<(), SessionError> {
        self.check_ready()?;
        let is_open = |open: &Open| open.tx_id == tx_id && open.is_answered;
        if !self.open.as_ref().is_some_and(is_open) {
            let origin = self.catalog.origin_id.clone();
            return Err(SessionError::NotOpen { origin, tx_id });
        }
        let mut effects = applied.iter();
        if let Err(error) = effects.try_for_each(|effect| effect.check(&self.catalog)) {
            self.freeze();
            self.abort(tx_id, &error.to_string());
            return Err(error.into());
        }
        self.open = None;
        self.epoch += 1;
        self.outbox.push(Message::CommitDelta(CommitDelta {
            tx_id,
            epoch: self.epoch,
            applied_effects: applied,
        }));
        self.advance();
        Ok(())
    }

    /// Has the Runner undo a transaction, also one that it has yet to answer. Returns whether there was
    /// anything to end: one that is over stays as it is.
    pub fn abort(&mut self, tx_id: u64, reason: &str) -> bool {
        if self.open.is_some_and(|open| open.tx_id == tx_id) {
            self.open = None;
            self.outbox.push(Message::Abort(Abort {
                tx_id,
                reason: reason.to_owned(),
            }));
            self.advance();
            return true;
        }
        // The Runner has never heard of one that still waits.
        let before = self.queue.len();
        self.queue
            .retain(|queued| !matches!(queued, Queued::Invoke { tx_id: id, .. } if *id == tx_id));
        self.queue.len() != before
    }

    fn advance(&mut self) {
        while self.phase == Phase::Ready && !self.is_stale && self.open.is_none() {
            let is_call = matches!(self.queue.front(), Some(Queued::Invoke { .. }));
            if is_call && self.is_held {
                return;
            }
            let Some(next) = self.queue.pop_front() else {
                return;
            };
            self.outbox.push(match next {
                Queued::Sync { patches, resync } => {
                    self.epoch += 1;
                    Message::SyncShadow(SyncShadow {
                        space_id: self.space_id.clone(),
                        epoch: self.epoch,
                        resync,
                        patches,
                    })
                }
                Queued::Invoke { tx_id, actor, call } => {
                    self.open = Some(Open {
                        tx_id,
                        is_answered: false,
                    });
                    Message::Invoke(Invoke {
                        tx_id,
                        revision: self.epoch,
                        actor,
                        call,
                    })
                }
            });
        }
    }
}
