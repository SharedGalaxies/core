//! The Runner's side of the Runner Protocol: which messages count, and how often. What runs the code of
//! an Origin Galaxy is an [`Engine`].

use std::sync::Arc;

use crate::catalog::CatalogSnapshot;
use crate::protocol::{
    Effect, Handshake, Invoke, Message, ProposedEffects, ShadowPatch, PROTOCOL_VERSION,
};

/// Runs the code of an Origin Galaxy on shadows that nobody saves.
pub trait Engine {
    /// Changes shadows without running any trigger.
    fn sync(&mut self, patches: &[ShadowPatch]);
    /// Forgets every shadow, with what scripts keep about it, and then changes shadows as [`Self::sync`]
    /// does.
    fn resync(&mut self, patches: &[ShadowPatch]);
    /// Runs something, and remembers how to undo it. The `tx_id` of the answer is filled in.
    fn run(&mut self, invoke: &Invoke) -> ProposedEffects;
    /// Makes shadows what the Shared Space says that they are, without running any trigger, and keeps
    /// what scripts keep to themselves.
    fn commit(&mut self, applied: &[Effect]);
    /// Undoes all of the last [`Self::run`].
    fn abort(&mut self);
}

/// Why a connection cannot go on.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkerError {
    #[error("the Shared Core pins the Catalog `{pinned}`, and this Runner has `{loaded}`")]
    OtherCatalog { pinned: String, loaded: String },
    #[error("the Shared Core went on with epoch {next}, and the last one here is {last}")]
    MissedEpoch { last: u64, next: u64 },
    #[error("the Shared Core broke the protocol: {0}")]
    Protocol(String),
}

/// Whether nothing is missing between two epochs. Shadows that lack a change are not what the Shared
/// Space has.
fn follows(last: u64, next: u64) -> Result<(), WorkerError> {
    if last.checked_add(1) == Some(next) {
        Ok(())
    } else {
        Err(WorkerError::MissedEpoch { last, next })
    }
}

struct Transaction {
    answer: ProposedEffects,
    is_open: bool,
}

pub struct Worker<E> {
    pub engine: E,
    catalog: Arc<CatalogSnapshot>,
    revision: String,
    /// The last epoch that it took in. `None` before the handshake.
    epoch: Option<u64>,
    /// The last one it ran.
    last: Option<Transaction>,
}

impl<E: Engine> Worker<E> {
    pub fn new(engine: E, catalog: Arc<CatalogSnapshot>, revision: impl Into<String>) -> Self {
        Self {
            engine,
            catalog,
            revision: revision.into(),
            epoch: None,
            last: None,
        }
    }

    /// Takes in a message, and returns the answer to send, if there is one. After an error the answer
    /// is still to be sent, and then the connection ends.
    pub fn handle(&mut self, message: Message) -> (Option<Message>, Result<(), WorkerError>) {
        let broken = |reason: &str| (None, Err(WorkerError::Protocol(reason.to_owned())));
        let Some(epoch) = self.epoch else {
            return match message {
                Message::Handshake(handshake) => self.greet(handshake),
                _ => broken("it did not begin with a handshake"),
            };
        };
        match message {
            Message::SyncShadow(sync) if sync.epoch > epoch => {
                if self.last.as_ref().is_some_and(|last| last.is_open) {
                    return broken("shadows cannot change while a transaction is open");
                }
                if sync.resync {
                    self.engine.resync(&sync.patches);
                } else if let Err(missed) = follows(epoch, sync.epoch) {
                    return (None, Err(missed));
                } else {
                    self.engine.sync(&sync.patches);
                }
                self.epoch = Some(sync.epoch);
            }
            Message::Invoke(invoke) => return self.run(epoch, &invoke),
            Message::CommitDelta(delta) if delta.epoch > epoch => {
                if let Err(missed) = follows(epoch, delta.epoch) {
                    return (None, Err(missed));
                }
                match self
                    .last
                    .as_mut()
                    .filter(|last| last.answer.tx_id == delta.tx_id)
                {
                    Some(last) if last.is_open => last.is_open = false,
                    _ => return broken("it commits a transaction that is not open"),
                }
                self.epoch = Some(delta.epoch);
                self.engine.commit(&delta.applied_effects);
            }
            Message::Abort(abort) => {
                let last = self.last.as_mut();
                let last = last.filter(|last| last.answer.tx_id == abort.tx_id && last.is_open);
                if let Some(last) = last {
                    last.is_open = false;
                    self.engine.abort();
                }
            }
            // It took these in before.
            Message::SyncShadow(_) | Message::CommitDelta(_) => {}
            Message::Handshake(_) | Message::ProposedEffects(_) => {
                return broken("it sent a message that only begins or answers");
            }
        }
        (None, Ok(()))
    }

    fn greet(&mut self, other: Handshake) -> (Option<Message>, Result<(), WorkerError>) {
        let loaded = self.catalog.digest().to_owned();
        let answer = Message::Handshake(Handshake {
            protocol: PROTOCOL_VERSION,
            space_id: other.space_id,
            origin_id: self.catalog.origin_id.clone(),
            catalog_digest: loaded.clone(),
            revision: self.revision.clone(),
            capabilities: self.catalog.capabilities.iter().cloned().collect(),
            epoch: other.epoch,
        });
        let agreed = if other.protocol != PROTOCOL_VERSION {
            let version = other.protocol;
            Err(WorkerError::Protocol(format!(
                "it speaks version {version}"
            )))
        } else if other.catalog_digest != loaded {
            let pinned = other.catalog_digest;
            Err(WorkerError::OtherCatalog { pinned, loaded })
        } else {
            self.epoch = Some(other.epoch);
            Ok(())
        };
        (Some(answer), agreed)
    }

    fn run(&mut self, epoch: u64, invoke: &Invoke) -> (Option<Message>, Result<(), WorkerError>) {
        let broken = |reason: &str| (None, Err(WorkerError::Protocol(reason.to_owned())));
        if let Some(last) = &self.last {
            if invoke.tx_id == last.answer.tx_id {
                // It is asked again, as after an answer that got lost, and runs nothing again.
                return (Some(Message::ProposedEffects(last.answer.clone())), Ok(()));
            }
            if invoke.tx_id < last.answer.tx_id {
                return (None, Ok(()));
            }
            if last.is_open {
                return broken("it began a transaction while another is open");
            }
        }
        if invoke.revision != epoch {
            return broken("it wants to run something on shadows that are not here");
        }
        let answer = ProposedEffects {
            tx_id: invoke.tx_id,
            ..self.engine.run(invoke)
        };
        self.last = Some(Transaction {
            answer: answer.clone(),
            is_open: true,
        });
        (Some(Message::ProposedEffects(answer)), Ok(()))
    }
}
