//! What is on its way to one game client.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sg_adapter_common::soe_udp::{GameMessage, SoeSessionCodec};

use crate::session::{CloseReason, ReliableSession};

/// Messages that may wait for the session to have room. A scene with as many cells and objects as a
/// Shared Space can have is about a third of it. Other visitors do not count, however many there
/// are: the client is told of them [as it has room](Outbox::has_room).
const MAX_STAGED: usize = 32_768;
const MAX_STAGED_BYTES: usize = 8 * 1024 * 1024;

/// The reliable session of a game client, and the messages that it has no room for yet.
///
/// A large scene is more than a session holds. The rest of it waits here and follows as the client
/// acknowledges what came before. Everything else that is sent meanwhile goes behind it, so the
/// client hears of nothing before it knows the scene.
///
/// The session closes with [`CloseReason::Backlog`] if the client is so slow that too much waits.
/// One that stops acknowledging runs into the session's own deadline.
#[derive(Debug)]
pub(super) struct Outbox {
    session: ReliableSession,
    staged: VecDeque<GameMessage>,
    /// Bytes in the bodies of the `staged` messages.
    staged_bytes: usize,
}

impl Outbox {
    pub fn new(codec: SoeSessionCodec, now: Instant) -> Self {
        Self {
            session: ReliableSession::new(codec, now),
            staged: VecDeque::new(),
            staged_bytes: 0,
        }
    }

    /// Queues a message for delivery after all earlier ones.
    pub fn send(&mut self, message: &GameMessage) {
        if self.session.is_closed() {
            return;
        }
        if self.staged.is_empty() && self.session.has_room_for(message) {
            self.session.send(message);
            return;
        }
        self.staged_bytes += message.body.len();
        self.staged.push_back(message.clone());
        if self.staged.len() > MAX_STAGED || self.staged_bytes > MAX_STAGED_BYTES {
            self.session.close(CloseReason::Backlog);
            self.forget_staged();
        }
    }

    /// The datagrams to send now, as [`ReliableSession::poll`] returns them.
    pub fn poll(&mut self, now: Instant) -> Vec<Vec<u8>> {
        self.hand_over();
        let datagrams = self.session.poll(now);
        if self.session.is_closed() {
            self.forget_staged();
        }
        datagrams
    }

    /// Whether nothing waits, so that more can be sent that is in no hurry.
    pub fn has_room(&mut self) -> bool {
        self.hand_over();
        self.staged.is_empty() && !self.session.is_closed()
    }

    /// Gives the session what it has room for.
    fn hand_over(&mut self) {
        while let Some(message) = self.staged.front() {
            if !self.session.has_room_for(message) {
                break;
            }
            self.session.send(message);
            self.staged_bytes -= message.body.len();
            self.staged.pop_front();
        }
    }

    fn forget_staged(&mut self) {
        self.staged = VecDeque::new();
        self.staged_bytes = 0;
    }

    /// Whether the client has acknowledged everything.
    pub fn is_flushed(&self) -> bool {
        self.staged.is_empty() && self.session.is_flushed()
    }

    pub fn receive(&mut self, datagram: &[u8], now: Instant) -> Vec<GameMessage> {
        self.session.receive(datagram, now)
    }

    pub fn disconnect(&mut self) -> Vec<Vec<u8>> {
        self.forget_staged();
        self.session.disconnect()
    }

    pub fn codec(&self) -> &SoeSessionCodec {
        self.session.codec()
    }

    pub fn is_closed(&self) -> bool {
        self.session.is_closed()
    }

    pub fn close_reason(&self) -> Option<CloseReason> {
        self.session.close_reason()
    }

    /// See [`ReliableSession::clock`].
    pub fn clock(&self, now: Instant) -> u32 {
        self.session.clock(now)
    }

    pub fn silence(&self, now: Instant) -> Duration {
        self.session.silence(now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(now: Instant) -> (Outbox, ReliableSession) {
        let codec = SoeSessionCodec::new(1, 0xDEAD_BEEF);
        (
            Outbox::new(codec.clone(), now),
            ReliableSession::new(codec, now),
        )
    }

    fn message(number: u32, len: usize) -> GameMessage {
        GameMessage::new(2, number, vec![number as u8; len])
    }

    #[test]
    fn more_than_a_session_holds_arrives_in_order_with_what_is_sent_meanwhile() {
        let mut now = Instant::now();
        let (mut outbox, mut client) = pair(now);
        for number in 0..12_000 {
            outbox.send(&message(number, 100));
        }
        assert!(!outbox.staged.is_empty());
        let mut sent = 12_000;
        let mut received = Vec::new();
        while !outbox.is_flushed() {
            assert_eq!(outbox.close_reason(), None);
            for datagram in outbox.poll(now) {
                received.extend(client.receive(&datagram, now));
            }
            // News while the rest is still waiting.
            if !outbox.staged.is_empty() {
                outbox.send(&message(sent, 20));
                sent += 1;
            }
            for datagram in client.poll(now) {
                outbox.receive(&datagram, now);
            }
            now += Duration::from_millis(10);
        }
        assert!(sent > 12_000);
        let numbers = received.iter().map(|message| message.cmd_crc);
        assert!(numbers.eq(0..sent), "in order, without a gap");
        assert_eq!(outbox.staged_bytes, 0);
    }

    #[test]
    fn a_message_of_any_size_that_a_session_takes_gets_its_turn() {
        let mut now = Instant::now();
        let (mut outbox, mut client) = pair(now);
        let sizes = [100, 1_500_000, 100];
        for (number, len) in sizes.into_iter().enumerate() {
            outbox.send(&message(number as u32, len));
        }
        let mut received = Vec::new();
        for _ in 0..1_000 {
            for datagram in outbox.poll(now) {
                received.extend(client.receive(&datagram, now));
            }
            for datagram in client.poll(now) {
                outbox.receive(&datagram, now);
            }
            now += Duration::from_millis(10);
        }
        let lengths: Vec<_> = received.iter().map(|message| message.body.len()).collect();
        assert_eq!(lengths, sizes);
        assert!(outbox.is_flushed());
    }

    #[test]
    fn a_client_that_takes_nothing_is_given_up_on() {
        let now = Instant::now();
        for (len, limit) in [(0, MAX_STAGED), (4_096, MAX_STAGED_BYTES / 4_096)] {
            let (mut outbox, _) = pair(now);
            let mut sent = 0;
            while !outbox.is_closed() {
                outbox.send(&message(1, len));
                outbox.poll(now);
                sent += 1;
                assert!(sent <= 2 * limit, "no limit for messages of {len} bytes");
                assert!(outbox.staged.len() <= MAX_STAGED);
                assert!(outbox.staged_bytes <= MAX_STAGED_BYTES);
            }
            assert!(sent > limit);
            assert_eq!(outbox.close_reason(), Some(CloseReason::Backlog));
            assert!(outbox.is_flushed(), "nothing is kept for it");
        }

        // One that falls silent is given up on however little there is for it.
        let (mut outbox, _) = pair(now);
        for number in 0..10_000 {
            outbox.send(&message(number, 100));
        }
        outbox.poll(now);
        assert!(outbox.poll(now + Duration::from_secs(90)).is_empty());
        assert_eq!(outbox.close_reason(), Some(CloseReason::AckTimeout));
        assert!(outbox.is_flushed());
    }
}
