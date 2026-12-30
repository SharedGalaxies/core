//! Keeps a visitor's moves and the Shared Core's corrections in step.
//!
//! The Shared Core judges moves in order and answers only the ones it rejects. By the time a
//! correction arrives, the adapter may have sent further moves that were accepted, and going back
//! to the corrected place would undo them. A correction is therefore final only if it answers the
//! last move sent. After an older one, [`MoveTracker`] holds back further moves until a fence sent
//! behind the last move returns. By then the Shared Core has judged that move as well: either a
//! correction for it came first, or it was accepted.

use sg_proto::{MoveIntent, Transform};

/// What to do about a correction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CorrectionVerdict {
    /// It answers the last move, so the visitor is where it says.
    Apply,
    /// Newer moves are still to be judged. Send a fence and pass it to [`MoveTracker::hold`].
    SendFence,
    /// The answer to the last move decides, and a fence is already on its way.
    Ignore,
}

/// The moves of one visitor.
#[derive(Debug, Default)]
pub struct MoveTracker {
    last_seq: u64,
    hold: Option<Hold>,
}

#[derive(Debug)]
struct Hold {
    fence: u64,
    /// The latest move made in the meantime.
    newest: Option<(Transform, f32)>,
}

impl MoveTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The intent to send for a move, or `None` while moves are held back.
    pub fn moved(&mut self, target: Transform, speed: f32) -> Option<MoveIntent> {
        match &mut self.hold {
            Some(hold) => {
                hold.newest = Some((target, speed));
                None
            }
            None => {
                self.last_seq += 1;
                Some(MoveIntent {
                    client_seq: self.last_seq,
                    target: Some(target),
                    speed,
                })
            }
        }
    }

    /// Takes in a correction of the move `client_seq`.
    pub fn corrected(&mut self, client_seq: u64) -> CorrectionVerdict {
        if client_seq >= self.last_seq {
            // Moves made since then started from a place the visitor never reached.
            self.hold = None;
            CorrectionVerdict::Apply
        } else if self.hold.is_none() {
            CorrectionVerdict::SendFence
        } else {
            CorrectionVerdict::Ignore
        }
    }

    /// Holds moves back until `fence` returns.
    pub fn hold(&mut self, fence: u64) {
        self.hold = Some(Hold {
            fence,
            newest: None,
        });
    }

    /// Takes in an explicit `MoveAck` sequence from the Shared Core.
    ///
    /// If moves were held back after a stale correction and `seq` acknowledges the latest move
    /// sent, releases the hold immediately without waiting for a heartbeat fence.
    pub fn acknowledged(&mut self, seq: u64) -> Option<MoveIntent> {
        if seq != self.last_seq {
            return None;
        }
        let hold = self.hold.take()?;
        let (target, speed) = hold.newest?;
        self.moved(target, speed)
    }

    /// Takes in a returned fence. If moves were held back for it, the last one sent was accepted,
    /// and the latest one made since then is to be sent now.
    pub fn fence_returned(&mut self, fence: u64) -> Option<MoveIntent> {
        let hold = self.hold.take_if(|hold| hold.fence == fence)?;
        let (target, speed) = hold.newest?;
        self.moved(target, speed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(x: f32) -> Transform {
        Transform {
            x,
            ..Default::default()
        }
    }

    fn sent(intent: Option<MoveIntent>) -> Option<(u64, f32)> {
        intent.map(|intent| (intent.client_seq, intent.target.unwrap().x))
    }

    #[test]
    fn a_correction_of_the_last_move_applies_at_once() {
        let mut moves = MoveTracker::new();
        assert_eq!(sent(moves.moved(at(1.0), 5.0)), Some((1, 1.0)));
        assert_eq!(moves.corrected(1), CorrectionVerdict::Apply);
        assert_eq!(sent(moves.moved(at(2.0), 5.0)), Some((2, 2.0)));
    }

    #[test]
    fn a_stale_correction_is_dropped_once_the_newer_move_turns_out_accepted() {
        let mut moves = MoveTracker::new();
        moves.moved(at(1.0), 5.0);
        moves.moved(at(2.0), 5.0);
        assert_eq!(moves.corrected(1), CorrectionVerdict::SendFence);
        moves.hold(10);
        assert_eq!(moves.moved(at(3.0), 5.0), None);
        assert_eq!(moves.moved(at(4.0), 5.0), None);
        assert_eq!(moves.fence_returned(9), None, "another visitor's fence");
        assert_eq!(sent(moves.fence_returned(10)), Some((3, 4.0)));
        assert_eq!(sent(moves.moved(at(5.0), 5.0)), Some((4, 5.0)));
    }

    #[test]
    fn of_several_corrections_the_last_one_applies() {
        let mut moves = MoveTracker::new();
        for x in [1.0, 2.0, 3.0] {
            moves.moved(at(x), 5.0);
        }
        assert_eq!(moves.corrected(1), CorrectionVerdict::SendFence);
        moves.hold(10);
        assert_eq!(moves.corrected(2), CorrectionVerdict::Ignore);
        assert_eq!(moves.moved(at(4.0), 5.0), None);
        assert_eq!(moves.corrected(3), CorrectionVerdict::Apply);
        // The move made meanwhile led on from a rejected one.
        assert_eq!(moves.fence_returned(10), None);
        assert_eq!(sent(moves.moved(at(0.5), 5.0)), Some((4, 0.5)));
    }

    #[test]
    fn move_ack_for_latest_move_releases_hold_without_waiting_for_fence() {
        let mut moves = MoveTracker::new();
        moves.moved(at(1.0), 5.0);
        moves.moved(at(2.0), 5.0);
        assert_eq!(moves.corrected(1), CorrectionVerdict::SendFence);
        moves.hold(10);
        assert_eq!(moves.moved(at(3.0), 5.0), None);
        assert_eq!(moves.moved(at(4.0), 5.0), None);
        // Ack for an older sequence does not release the hold.
        assert_eq!(moves.acknowledged(1), None);
        // Ack for the latest sent move (2) releases immediately and flushes move (4.0) as seq 3.
        assert_eq!(sent(moves.acknowledged(2)), Some((3, 4.0)));
        // A later returning fence is now a harmless no-op.
        assert_eq!(moves.fence_returned(10), None);
    }

    #[test]
    fn move_ack_preserves_full_64_bit_sequences_above_u32_max() {
        let mut moves = MoveTracker {
            last_seq: u32::MAX as u64,
            hold: None,
        };
        assert_eq!(
            sent(moves.moved(at(1.0), 5.0)),
            Some(((u32::MAX as u64) + 1, 1.0))
        );
        assert_eq!(
            sent(moves.moved(at(2.0), 5.0)),
            Some(((u32::MAX as u64) + 2, 2.0))
        );
        assert_eq!(
            moves.corrected((u32::MAX as u64) + 1),
            CorrectionVerdict::SendFence
        );
        moves.hold(10);
        assert_eq!(moves.moved(at(3.0), 5.0), None);
        // Truncated 32-bit sequence must NOT match.
        assert_eq!(moves.acknowledged(2), None);
        // Full 64-bit sequence matches and flushes the queued move.
        assert_eq!(
            sent(moves.acknowledged((u32::MAX as u64) + 2)),
            Some(((u32::MAX as u64) + 3, 3.0))
        );
    }
}
