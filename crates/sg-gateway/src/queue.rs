//! The queue of frames to one Origin Adapter.
//!
//! What one thing brings about goes in as one [batch](QueueSender::send), however many frames that
//! are: whoever enters a Shared Space is shown everything in it at once. A batch takes one place,
//! and the connection writes it frame by frame, as fast as the adapter reads, before anything that
//! came later.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::vec;

use tokio::sync::mpsc;

use crate::handler::Outbound;

/// Makes a queue with room for a number of batches, and for a number of frames in all of them
/// together. So an adapter that has stopped reading takes up only so much memory.
pub(crate) fn queue(batches: usize, frames: usize) -> (QueueSender, QueueReceiver) {
    let (sender, receiver) = mpsc::channel(batches.max(1));
    let waiting = Arc::new(AtomicUsize::new(0));
    let sender = QueueSender {
        batches: sender,
        waiting: waiting.clone(),
        most_waiting: frames.max(1),
    };
    let receiver = QueueReceiver {
        batches: receiver,
        current: Vec::new().into_iter(),
        waiting,
    };
    (sender, receiver)
}

#[derive(Clone)]
pub(crate) struct QueueSender {
    batches: mpsc::Sender<Vec<Outbound>>,
    /// The frames that nobody has received yet.
    waiting: Arc<AtomicUsize>,
    most_waiting: usize,
}

/// There is no room, since whoever should receive the frames has fallen too far behind.
#[derive(Debug)]
pub(crate) struct Full;

impl QueueSender {
    /// Adds frames that nothing else comes between, all or none of them. There is no room if more
    /// frames than the queue holds would wait then, so a batch that is larger than that never fits. A
    /// queue that nobody receives from any more discards them.
    pub fn send(&self, batch: Vec<Outbound>) -> Result<(), Full> {
        let frames = batch.len();
        if frames == 0 {
            return Ok(());
        }
        let mut waiting = self.waiting.load(Ordering::Relaxed);
        loop {
            let total = waiting.checked_add(frames);
            let Some(total) = total.filter(|total| *total <= self.most_waiting) else {
                return Err(Full);
            };
            let (order, failed) = (Ordering::Relaxed, Ordering::Relaxed);
            let counted = self
                .waiting
                .compare_exchange_weak(waiting, total, order, failed);
            match counted {
                Ok(_) => break,
                Err(now) => waiting = now,
            }
        }
        self.batches.try_send(batch).or_else(|error| {
            self.waiting.fetch_sub(frames, Ordering::Relaxed);
            match error {
                mpsc::error::TrySendError::Full(_) => Err(Full),
                mpsc::error::TrySendError::Closed(_) => Ok(()),
            }
        })
    }
}

pub(crate) struct QueueReceiver {
    batches: mpsc::Receiver<Vec<Outbound>>,
    /// The rest of the batch that is being received.
    current: vec::IntoIter<Outbound>,
    waiting: Arc<AtomicUsize>,
}

impl QueueReceiver {
    /// The next frame, or `None` once there is no sender any more. Nothing is lost if this is
    /// cancelled.
    pub async fn recv(&mut self) -> Option<Outbound> {
        loop {
            if let Some(frame) = self.rest_of_batch() {
                return Some(frame);
            }
            self.current = self.batches.recv().await?.into_iter();
        }
    }

    /// The next frame if one is waiting.
    pub fn try_recv(&mut self) -> Option<Outbound> {
        loop {
            if let Some(frame) = self.rest_of_batch() {
                return Some(frame);
            }
            self.current = self.batches.try_recv().ok()?.into_iter();
        }
    }

    fn rest_of_batch(&mut self) -> Option<Outbound> {
        let frame = self.current.next()?;
        self.waiting.fetch_sub(1, Ordering::Relaxed);
        Some(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn batch(visits: std::ops::Range<u64>) -> Vec<Outbound> {
        let frame = |visit_id| Outbound {
            visit_id,
            payload: sg_proto::LeaveSpace {}.into(),
        };
        visits.map(frame).collect()
    }

    fn drain(receiver: &mut QueueReceiver) -> Vec<u64> {
        let frames = std::iter::from_fn(|| receiver.try_recv());
        frames.map(|frame| frame.visit_id).collect()
    }

    #[tokio::test]
    async fn batches_of_any_size_arrive_whole_and_in_order() {
        let (sender, mut receiver) = queue(3, 100);
        sender.send(batch(0..100)).unwrap();
        // All of them count until they are received, one by one.
        sender.send(batch(100..101)).unwrap_err();
        for expected in 0..5 {
            assert_eq!(receiver.recv().await.unwrap().visit_id, expected);
        }
        sender.send(batch(100..106)).unwrap_err();
        sender.send(batch(0..0)).unwrap();
        sender.send(batch(100..101)).unwrap();
        sender.send(batch(101..105)).unwrap();
        sender.send(batch(105..106)).unwrap_err();
        assert_eq!(drain(&mut receiver), Vec::from_iter(5..105));
        drop(sender);
        assert!(receiver.recv().await.is_none());
    }

    #[test]
    fn no_batch_takes_a_queue_past_its_limit_of_frames() {
        for (most, waiting, more) in [(10, 0, 100), (10, 0, 11), (1 << 16, 65_535, 10_000)] {
            let (sender, mut receiver) = queue(8, most);
            sender.send(batch(0..waiting)).unwrap();
            sender.send(batch(waiting..waiting + more)).unwrap_err();
            assert_eq!(sender.waiting.load(Ordering::Relaxed), waiting as usize);
            // What was refused takes up nothing, so the rest of the room is still there.
            sender.send(batch(waiting..most as u64)).unwrap();
            sender.send(batch(0..1)).unwrap_err();
            assert_eq!(drain(&mut receiver), Vec::from_iter(0..most as u64));
            assert_eq!(sender.waiting.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn a_queue_has_room_for_only_so_many_batches() {
        let (sender, mut receiver) = queue(2, 1000);
        sender.send(batch(0..3)).unwrap();
        sender.send(batch(3..4)).unwrap();
        for _ in 0..2000 {
            sender.send(batch(4..5)).unwrap_err();
        }
        assert_eq!(drain(&mut receiver), [0, 1, 2, 3]);
        // What was refused takes up nothing.
        sender.send(batch(4..5)).unwrap();
        assert_eq!(drain(&mut receiver), [4]);
        drop(receiver);
        sender.send(batch(5..6)).unwrap();
    }
}
