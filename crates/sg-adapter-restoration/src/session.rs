//! The reliable channel of an SOE UDP v2 session, for either end of the connection.
//!
//! [`ReliableSession`] performs no I/O. The owner feeds it received datagrams, queues messages, and
//! sends whatever [`poll`](ReliableSession::poll) returns.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use sg_adapter_common::soe_udp::{
    fragment_payload, FragmentReassembler, GameMessage, SoePacket, SoeSessionCodec,
};

/// Unacknowledged packets allowed on the wire.
const WINDOW: usize = 64;
/// How far ahead of the next expected packet an early one may be.
const MAX_EARLY: u16 = 256;
/// Bytes held in packets that arrived early. Beyond it they are dropped, and the peer resends them.
const MAX_EARLY_BYTES: usize = 512 * 1024;
/// The total length in front of the first fragment of a message.
const FRAGMENT_PREFIX: usize = 4;
/// Packets the peer has not acknowledged, sent or not.
const MAX_BACKLOG: usize = 8_192;
const MAX_BACKLOG_BYTES: usize = 2 * 1024 * 1024;
/// How long the peer may leave any one packet unacknowledged, from the first time it was sent
/// (`oldestUnacknowledgedTimeout` in `ConfigSharedNetwork`).
const ACK_DEADLINE: Duration = Duration::from_secs(90);
/// The initial resend delay before the first round-trip sample arrives.
const FIRST_RESEND: Duration = Duration::from_millis(1500);
/// The longest resend delay (`resendDelayCap`).
const MAX_RESEND: Duration = Duration::from_secs(5);
/// The round trip that `UdpLibrary` assumes at first. It makes the resend delay `FIRST_RESEND`.
const FIRST_ROUND_TRIP: Duration = Duration::from_millis(800);
/// The resend delay is this percentage of the average round trip (`resendDelayPercent`) ...
const RESEND_PERCENT: u32 = 125;
/// ... plus this (`resendDelayAdjust`).
const RESEND_ADJUST: Duration = Duration::from_millis(500);
/// Added to the average round trip when a packet has to be resent.
const RESEND_PENALTY: Duration = Duration::from_millis(100);
/// Added to the average round trip when the peer shows that a resend was unnecessary.
const NEEDLESS_RESEND_PENALTY: Duration = Duration::from_millis(400);
/// How far ahead of the last one an ordered packet counts as newer, and not as late.
const ORDERED_RANGE: u16 = 30_000;
const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// "Application" in the SOE list of disconnect reasons.
const REASON_APPLICATION: u16 = 6;

/// Why a session is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseReason {
    /// The peer disconnected.
    Peer,
    /// This end disconnected.
    Local,
    /// A reliable packet from the peer cannot be used, and it will not send another.
    Protocol,
    /// The peer left a packet unacknowledged for too long.
    AckTimeout,
    /// More is waiting for the peer's acknowledgement than this end is willing to hold.
    Backlog,
}

#[derive(Debug)]
struct InFlight {
    seq: u16,
    packet: SoePacket,
    first_sent_at: Instant,
    last_sent_at: Instant,
}

/// The average round trip and the resend delay that follows from it, as in `UdpReliableChannel`.
#[derive(Debug)]
struct RoundTrip {
    average: Duration,
    has_sample: bool,
}

impl RoundTrip {
    fn new() -> Self {
        Self {
            average: FIRST_ROUND_TRIP,
            has_sample: false,
        }
    }

    /// Counts a packet that the peer acknowledged at `now`.
    ///
    /// A packet sent more than once tells nothing, as the acknowledgement may be for any of them.
    fn acknowledged(&mut self, packet: &InFlight, now: Instant) {
        if packet.last_sent_at == packet.first_sent_at {
            let sample = now.saturating_duration_since(packet.first_sent_at);
            self.average = (self.average * 3 + sample) / 4;
            self.has_sample = true;
        }
    }

    fn slow_down(&mut self, penalty: Duration) {
        self.average = (self.average + penalty).min(MAX_RESEND);
    }

    fn resend_delay(&self) -> Duration {
        let computed = self.average * RESEND_PERCENT / 100 + RESEND_ADJUST;
        if self.has_sample {
            computed.min(MAX_RESEND)
        } else {
            computed.clamp(FIRST_RESEND, MAX_RESEND)
        }
    }
}

/// Lets through what is newer than everything before it on an unreliable ordered channel.
#[derive(Debug, Default)]
struct OrderedChannel {
    /// `UdpLibrary` numbers the first packet 1.
    last: u16,
}

impl OrderedChannel {
    fn admits(&mut self, seq: u16) -> bool {
        let newer = (1..ORDERED_RANGE).contains(&seq.wrapping_sub(self.last));
        if newer {
            self.last = seq;
        }
        newer
    }
}

#[derive(Debug)]
pub struct ReliableSession {
    codec: SoeSessionCodec,
    /// Encoded game messages not yet assigned to packets.
    queued: VecDeque<Vec<u8>>,
    /// Packets that the `queued` messages will take up at most.
    queued_packets: usize,
    /// Bytes that the `queued` messages will take up, split into fragments where necessary.
    queued_bytes: usize,
    /// Numbered packets waiting for room in the window.
    ready: VecDeque<(u16, SoePacket)>,
    /// Oldest first, both by number and by when they were first sent.
    in_flight: VecDeque<InFlight>,
    round_trip: RoundTrip,
    /// Content of the `ready` and `in_flight` packets.
    packet_bytes: usize,
    next_seq: u16,
    expected_seq: u16,
    early: BTreeMap<u16, SoePacket>,
    early_bytes: usize,
    ordered: OrderedChannel,
    ordered2: OrderedChannel,
    reassembler: FragmentReassembler,
    ack_due: bool,
    pending_control: Vec<SoePacket>,
    started_at: Instant,
    total_packets_sent: u64,
    total_packets_received: u64,
    heard_at: Instant,
    sent_at: Instant,
    closed: Option<CloseReason>,
}

impl ReliableSession {
    pub fn new(codec: SoeSessionCodec, now: Instant) -> Self {
        Self {
            codec,
            queued: VecDeque::new(),
            queued_packets: 0,
            queued_bytes: 0,
            ready: VecDeque::new(),
            in_flight: VecDeque::new(),
            round_trip: RoundTrip::new(),
            packet_bytes: 0,
            next_seq: 0,
            expected_seq: 0,
            early: BTreeMap::new(),
            early_bytes: 0,
            ordered: OrderedChannel::default(),
            ordered2: OrderedChannel::default(),
            reassembler: FragmentReassembler::new(),
            ack_due: false,
            pending_control: Vec::new(),
            started_at: now,
            total_packets_sent: 0,
            total_packets_received: 0,
            heard_at: now,
            sent_at: now,
            closed: None,
        }
    }

    /// Milliseconds on the clock that clients set theirs by.
    pub fn clock(&self, now: Instant) -> u32 {
        now.saturating_duration_since(self.started_at).as_millis() as u32
    }

    pub fn codec(&self) -> &SoeSessionCodec {
        &self.codec
    }

    /// Queues a message for in-order delivery.
    ///
    /// Closes the session if the peer has let too much pile up, counting a large message as the
    /// fragments it will become. A message sent on a closed session is dropped.
    pub fn send(&mut self, message: &GameMessage) {
        if self.is_closed() {
            return;
        }
        let message = message.encode();
        let (packets, bytes) = self.projected_size(message.len());
        self.queued_packets += packets;
        self.queued_bytes += bytes;
        self.queued.push_back(message);
        if self.backlog() > MAX_BACKLOG || self.backlog_bytes() > MAX_BACKLOG_BYTES {
            self.close(CloseReason::Backlog);
        }
    }

    /// Whether a message can be sent now without coming near the limit of what may pile up. Always
    /// so if nothing does, since a message that is too large then will never fit.
    pub fn has_room_for(&self, message: &GameMessage) -> bool {
        let (packets, bytes) = self.projected_size(message.encoded_len());
        // The other half leaves room for what grouping adds to the messages.
        self.is_flushed()
            || self.backlog() + packets <= MAX_BACKLOG / 2
                && self.backlog_bytes() + bytes <= MAX_BACKLOG_BYTES / 2
    }

    /// How many packets and bytes a message of `len` bytes turns into, unless it shares a packet.
    fn projected_size(&self, len: usize) -> (usize, usize) {
        let room = self.codec.max_fragment_chunk_len();
        if len <= room {
            return (1, len);
        }
        let bytes = len + FRAGMENT_PREFIX;
        (bytes.div_ceil(room.max(1)), bytes)
    }

    /// Packets the peer has not acknowledged, and those that queued messages will need.
    fn backlog(&self) -> usize {
        self.queued_packets + self.ready.len() + self.in_flight.len()
    }

    fn backlog_bytes(&self) -> usize {
        self.queued_bytes + self.packet_bytes
    }

    /// Whether the peer has acknowledged everything sent so far.
    pub fn is_flushed(&self) -> bool {
        self.backlog() == 0
    }

    /// Whether the session is over. Nothing is sent or received any more.
    pub fn is_closed(&self) -> bool {
        self.closed.is_some()
    }

    pub fn close_reason(&self) -> Option<CloseReason> {
        self.closed
    }

    /// Ends the session and frees what it holds.
    pub(crate) fn close(&mut self, reason: CloseReason) {
        if self.closed.is_some() {
            return;
        }
        if !matches!(reason, CloseReason::Peer | CloseReason::Local) {
            tracing::warn!(
                ?reason,
                backlog = self.backlog(),
                backlog_bytes = self.backlog_bytes(),
                "closing SOE session"
            );
        }
        self.closed = Some(reason);
        self.queued.clear();
        self.queued_packets = 0;
        self.queued_bytes = 0;
        self.ready.clear();
        self.in_flight.clear();
        self.packet_bytes = 0;
        self.early.clear();
        self.early_bytes = 0;
        self.reassembler.clear();
        self.ack_due = false;
        self.pending_control.clear();
    }

    /// Time since the peer was last heard.
    pub fn silence(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.heard_at)
    }

    /// Takes in a datagram and returns the game messages it completes, in order.
    ///
    /// Datagrams that do not decode are dropped, as if lost.
    pub fn receive(&mut self, datagram: &[u8], now: Instant) -> Vec<GameMessage> {
        let mut payloads = Vec::new();
        if self.is_closed() {
            return Vec::new();
        }
        match self.codec.decode_datagram(datagram) {
            Ok(packet) => {
                self.heard_at = now;
                self.total_packets_received += 1;
                self.accept(packet, &mut payloads, now);
            }
            Err(error) => tracing::debug!(%error, "dropping SOE datagram"),
        }
        payloads
            .iter()
            .filter_map(|payload| GameMessage::decode(payload).ok())
            .collect()
    }

    fn accept(&mut self, packet: SoePacket, payloads: &mut Vec<Vec<u8>>, now: Instant) {
        if self.is_closed() {
            return;
        }
        match packet {
            SoePacket::Multi { packets } => {
                for packet in packets {
                    self.accept(packet, payloads, now);
                }
            }
            SoePacket::Reliable1 { seq, .. } | SoePacket::Fragment1 { seq, .. } => {
                let ahead = seq.wrapping_sub(self.expected_seq);
                let fits = self.early_bytes + content_len(&packet) <= MAX_EARLY_BYTES;
                if ahead == 0 {
                    self.hold(seq, packet);
                    let mut advanced = false;
                    while let Some(packet) = self.early.remove(&self.expected_seq) {
                        self.early_bytes -= content_len(&packet);
                        self.expected_seq = self.expected_seq.wrapping_add(1);
                        advanced = true;
                        self.deliver(packet, payloads);
                    }
                    if advanced {
                        self.ack_due = true;
                    }
                } else if ahead < MAX_EARLY && fits {
                    // Out-of-order future packet: acknowledge individually (`Ack1`) rather than
                    // repeating `AckAll1(expected-1)`, which UdpLibrary penalizes as a resend.
                    self.hold(seq, packet);
                    self.pending_control.push(SoePacket::Ack1 { seq });
                } else if ahead >= u16::MAX / 2 {
                    // Duplicate of an already-delivered packet: re-ack cumulatively so sender clears it.
                    self.ack_due = true;
                }
            }
            SoePacket::Ack1 { seq } => {
                if let Some(pos) = self.in_flight.iter().position(|packet| packet.seq == seq) {
                    if let Some(packet) = self.in_flight.remove(pos) {
                        self.acknowledged(&packet, now);
                    }
                }
            }
            SoePacket::AckAll1 { seq } => {
                if (1..=u16::MAX / 2).contains(&self.oldest_pending().wrapping_sub(seq)) {
                    self.round_trip.slow_down(NEEDLESS_RESEND_PENALTY);
                }
                while self
                    .in_flight
                    .front()
                    .is_some_and(|packet| seq.wrapping_sub(packet.seq) < u16::MAX / 2)
                {
                    let packet = self.in_flight.pop_front().expect("checked above");
                    self.acknowledged(&packet, now);
                }
            }
            SoePacket::ClockSync {
                timestamp,
                our_sent,
                our_received,
                ..
            } => {
                let server_sync_stamp = self.clock(now);
                self.pending_control.push(SoePacket::ClockReflect {
                    timestamp,
                    server_sync_stamp,
                    your_sent: our_sent,
                    your_received: our_received,
                    our_sent: self.total_packets_sent,
                    our_received: self.total_packets_received,
                });
            }
            SoePacket::Raw(payload) => unpack_unreliable(payload, payloads),
            SoePacket::Ordered { seq, payload } => {
                if self.ordered.admits(seq) {
                    unpack_unreliable(payload, payloads);
                }
            }
            SoePacket::Ordered2 { seq, payload } => {
                if self.ordered2.admits(seq) {
                    unpack_unreliable(payload, payloads);
                }
            }
            SoePacket::Group { messages } => payloads.extend(messages),
            SoePacket::Disconnect { conn_id, .. } => {
                if conn_id == self.codec.conn_id {
                    self.close(CloseReason::Peer);
                }
            }
            SoePacket::KeepAlive
            | SoePacket::ClockReflect { .. }
            | SoePacket::PortAlive
            | SoePacket::Connect { .. }
            | SoePacket::Confirm { .. } => {}
        }
    }

    /// Keeps a reliable packet until it is its turn.
    fn hold(&mut self, seq: u16, packet: SoePacket) {
        self.early_bytes += content_len(&packet);
        if let Some(replaced) = self.early.insert(seq, packet) {
            self.early_bytes -= content_len(&replaced);
        }
    }

    fn acknowledged(&mut self, packet: &InFlight, now: Instant) {
        self.packet_bytes -= content_len(&packet.packet);
        self.round_trip.acknowledged(packet, now);
    }

    /// The number of the first packet that the peer has not acknowledged, sent or not.
    fn oldest_pending(&self) -> u16 {
        let sent = self.in_flight.front().map(|packet| packet.seq);
        let ready = || self.ready.front().map(|(seq, _)| *seq);
        sent.or_else(ready).unwrap_or(self.next_seq)
    }

    fn deliver(&mut self, packet: SoePacket, payloads: &mut Vec<Vec<u8>>) {
        let payload = match packet {
            SoePacket::Reliable1 { seq, payload } => self
                .reassembler
                .accept_unfragmented(seq)
                .map(|()| Some(payload)),
            SoePacket::Fragment1 { seq, data } => self.reassembler.push(seq, &data),
            _ => return,
        };
        let messages = payload.and_then(|payload| match payload {
            Some(payload) => SoePacket::unpack_reliable_payload(&payload),
            None => Ok(Vec::new()),
        });
        match messages {
            Ok(messages) => payloads.extend(messages),
            Err(error) => {
                // The packet was acknowledged, so its content is lost for good.
                tracing::warn!(%error, "undecodable reliable packet");
                self.close(CloseReason::Protocol);
            }
        }
    }

    /// The datagrams to send now: acknowledgements, new packets, resends and keep-alives.
    ///
    /// Closes the session if the peer has left a packet unacknowledged for too long, whatever it
    /// acknowledged since.
    pub fn poll(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let overdue = self.in_flight.front().is_some_and(|oldest| {
            now.saturating_duration_since(oldest.first_sent_at) >= ACK_DEADLINE
        });
        if overdue {
            self.close(CloseReason::AckTimeout);
        }
        if self.is_closed() {
            return Vec::new();
        }
        let mut packets = std::mem::take(&mut self.pending_control);
        if std::mem::take(&mut self.ack_due) {
            packets.push(SoePacket::AckAll1 {
                seq: self.expected_seq.wrapping_sub(1),
            });
        }
        let resend_delay = self.round_trip.resend_delay();
        for packet in &mut self.in_flight {
            if now.saturating_duration_since(packet.last_sent_at) >= resend_delay {
                packet.last_sent_at = now;
                packets.push(packet.packet.clone());
                self.round_trip.slow_down(RESEND_PENALTY);
            }
        }
        self.pack_queued();
        if self.is_closed() {
            return Vec::new();
        }
        while self.in_flight.len() < WINDOW {
            let Some((seq, packet)) = self.ready.pop_front() else {
                break;
            };
            packets.push(packet.clone());
            self.in_flight.push_back(InFlight {
                seq,
                packet,
                first_sent_at: now,
                last_sent_at: now,
            });
        }
        if packets.is_empty() && now.saturating_duration_since(self.sent_at) >= KEEP_ALIVE {
            packets.push(SoePacket::KeepAlive);
        }
        if !packets.is_empty() {
            self.sent_at = now;
            self.total_packets_sent += packets.len() as u64;
        }
        self.encode(&packets)
    }

    /// The datagram that ends the session.
    pub fn disconnect(&mut self) -> Vec<Vec<u8>> {
        self.close(CloseReason::Local);
        self.encode(&[SoePacket::Disconnect {
            conn_id: self.codec.conn_id,
            reason: REASON_APPLICATION,
        }])
    }

    fn encode(&self, packets: &[SoePacket]) -> Vec<Vec<u8>> {
        packets
            .iter()
            .filter_map(|packet| match self.codec.encode_datagram(packet) {
                Ok(datagram) => Some(datagram),
                Err(error) => {
                    tracing::error!(%error, "cannot encode SOE packet");
                    None
                }
            })
            .collect()
    }

    /// Groups small messages into packets and splits large ones.
    fn pack_queued(&mut self) {
        let room = self.codec.max_fragment_chunk_len();
        self.queued_packets = 0;
        self.queued_bytes = 0;
        while let Some(message) = self.queued.pop_front() {
            if message.len() > room {
                match fragment_payload(self.next_seq, &message, room) {
                    Ok((fragments, next_seq)) => {
                        for (index, fragment) in fragments.into_iter().enumerate() {
                            let seq = self.next_seq.wrapping_add(index as u16);
                            if !self.make_ready(seq, fragment) {
                                return;
                            }
                        }
                        self.next_seq = next_seq;
                    }
                    Err(error) => tracing::error!(%error, "dropping oversized game message"),
                }
                continue;
            }

            // A group adds two bytes, and up to three per message.
            let mut group = vec![message];
            let mut size = 2 + 3 + group[0].len();
            while let Some(next) = self.queued.front() {
                size += 3 + next.len();
                if size > room {
                    break;
                }
                group.extend(self.queued.pop_front());
            }
            let seq = self.next_seq;
            self.next_seq = seq.wrapping_add(1);
            let packet = if group.len() == 1 {
                SoePacket::Reliable1 {
                    seq,
                    payload: group.remove(0),
                }
            } else {
                match SoePacket::reliable_group(seq, group) {
                    Ok(packet) => packet,
                    Err(error) => unreachable!("group members fit in a packet: {error}"),
                }
            };
            if !self.make_ready(seq, packet) {
                return;
            }
        }
    }

    fn make_ready(&mut self, seq: u16, packet: SoePacket) -> bool {
        let bytes = content_len(&packet);
        if self.ready.len() + self.in_flight.len() + 1 > MAX_BACKLOG
            || self.packet_bytes + bytes > MAX_BACKLOG_BYTES
        {
            self.close(CloseReason::Backlog);
            return false;
        }
        self.packet_bytes += bytes;
        self.ready.push_back((seq, packet));
        true
    }
}

/// The messages of an unreliable packet, which may be grouped like those of a reliable one.
fn unpack_unreliable(payload: Vec<u8>, payloads: &mut Vec<Vec<u8>>) {
    match SoePacket::unpack_reliable_payload(&payload) {
        Ok(messages) => payloads.extend(messages),
        Err(_) => payloads.push(payload),
    }
}

/// Length of what a reliable packet carries.
fn content_len(packet: &SoePacket) -> usize {
    match packet {
        SoePacket::Reliable1 { payload, .. } => payload.len(),
        SoePacket::Fragment1 { data, .. } => data.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(now: Instant) -> (ReliableSession, ReliableSession) {
        let codec = SoeSessionCodec::new(1, 0xDEAD_BEEF);
        (
            ReliableSession::new(codec.clone(), now),
            ReliableSession::new(codec, now),
        )
    }

    fn message(number: u32, len: usize) -> GameMessage {
        GameMessage::new(2, number, vec![number as u8; len])
    }

    /// Runs both ends over a network that treats the nth datagram as `fate(n)` says, and returns
    /// what `b` received.
    fn exchange(
        a: &mut ReliableSession,
        b: &mut ReliableSession,
        start: Instant,
        expected: usize,
        fate: impl Fn(usize) -> Fate,
    ) -> Vec<GameMessage> {
        let mut received = Vec::new();
        let mut sent = 0;
        let mut now = start;
        for _ in 0..2_000 {
            for a_to_b in [true, false] {
                let (from, to) = if a_to_b {
                    (&mut *a, &mut *b)
                } else {
                    (&mut *b, &mut *a)
                };
                let mut arriving = Vec::new();
                for datagram in from.poll(now) {
                    sent += 1;
                    match fate(sent) {
                        Fate::Lost => {}
                        Fate::Twice => arriving.extend([datagram.clone(), datagram]),
                        Fate::Overtakes => arriving.insert(0, datagram),
                        Fate::Arrives => arriving.push(datagram),
                    }
                }
                for datagram in arriving {
                    let messages = to.receive(&datagram, now);
                    if a_to_b {
                        received.extend(messages);
                    }
                }
            }
            if received.len() >= expected && a.is_flushed() {
                break;
            }
            now += Duration::from_millis(50);
        }
        received
    }

    /// Spreads out `n`, so that loss does not fall into step with the resend cycle.
    fn scramble(n: usize) -> usize {
        (n as u32).wrapping_mul(0x9E37_79B1) as usize >> 16
    }

    enum Fate {
        Arrives,
        Lost,
        Twice,
        Overtakes,
    }

    #[test]
    fn messages_arrive_once_and_in_order_over_a_bad_network() {
        let start = Instant::now();
        let (mut a, mut b) = pair(start);
        // Small messages that are grouped, and some large enough to be fragmented.
        let sent: Vec<_> = (0..400)
            .map(|number| message(number, if number % 50 == 7 { 3_000 } else { 40 }))
            .collect();
        for message in &sent {
            a.send(message);
        }
        let received = exchange(&mut a, &mut b, start, sent.len(), |n| {
            match scramble(n) % 7 {
                0 | 3 => Fate::Lost,
                1 => Fate::Twice,
                5 => Fate::Overtakes,
                _ => Fate::Arrives,
            }
        });
        let numbers = |messages: &[GameMessage]| -> Vec<u32> {
            messages.iter().map(|message| message.cmd_crc).collect()
        };
        assert_eq!(numbers(&received), numbers(&sent));
        assert_eq!(received, sent);
        assert!(a.is_flushed());
    }

    #[test]
    fn sequence_numbers_wrap() {
        let start = Instant::now();
        let (mut a, mut b) = pair(start);
        a.next_seq = u16::MAX - 3;
        b.expected_seq = u16::MAX - 3;
        let sent: Vec<_> = (0..12).map(|number| message(number, 450)).collect();
        for message in &sent {
            a.send(message);
        }
        let received = exchange(&mut a, &mut b, start, sent.len(), |n| {
            match scramble(n) % 3 {
                0 => Fate::Lost,
                _ => Fate::Arrives,
            }
        });
        assert_eq!(received, sent);
    }

    #[test]
    fn small_messages_share_a_datagram() {
        let now = Instant::now();
        let (mut a, _) = pair(now);
        for number in 0..5 {
            a.send(&message(number, 40));
        }
        assert_eq!(a.poll(now).len(), 1);
        assert!(!a.is_flushed());
    }

    #[test]
    fn a_disconnect_closes_the_peer_and_silence_is_measured() {
        let now = Instant::now();
        let (mut a, mut b) = pair(now);
        let later = now + Duration::from_secs(9);
        assert_eq!(b.silence(later), Duration::from_secs(9));
        for datagram in a.disconnect() {
            b.receive(&datagram, later);
        }
        assert!(b.is_closed());
        assert_eq!(b.silence(later), Duration::ZERO);
    }

    #[test]
    fn an_idle_session_sends_keep_alives() {
        let now = Instant::now();
        let (mut a, _) = pair(now);
        assert!(a.poll(now + Duration::from_secs(1)).is_empty());
        assert_eq!(a.poll(now + KEEP_ALIVE).len(), 1);
        assert!(a.poll(now + KEEP_ALIVE).is_empty());
    }

    /// Sends `packets` to `session` in one datagram each.
    fn feed(session: &mut ReliableSession, packets: &[SoePacket], now: Instant) -> usize {
        let codec = session.codec().clone();
        packets
            .iter()
            .map(|packet| {
                let datagram = codec.encode_datagram(packet).unwrap();
                session.receive(&datagram, now).len()
            })
            .sum()
    }

    #[test]
    fn a_peer_that_only_sends_keep_alives_is_disconnected() {
        let start = Instant::now();
        let (mut a, _) = pair(start);
        a.send(&message(1, 40));
        assert_eq!(a.poll(start).len(), 1);
        let mut now = start;
        while a.close_reason().is_none() {
            now += Duration::from_secs(1);
            assert!(now <= start + ACK_DEADLINE, "still open");
            feed(&mut a, &[SoePacket::KeepAlive], now);
            a.poll(now);
        }
        assert_eq!(a.close_reason(), Some(CloseReason::AckTimeout));
        assert_eq!(a.silence(now), Duration::ZERO);
        assert!(a.poll(now).is_empty());
        assert_eq!(a.backlog_bytes(), 0);
        assert_eq!(a.disconnect().len(), 1);
    }

    #[test]
    fn a_slow_peer_and_idle_time_do_not_count_as_a_stall() {
        let start = Instant::now();
        let (mut a, _) = pair(start);
        let mut now = start;
        for seq in 0..20 {
            a.send(&message(1, 400));
            assert!(!a.poll(now).is_empty());
            now += ACK_DEADLINE - Duration::from_millis(1);
            a.poll(now);
            feed(&mut a, &[SoePacket::AckAll1 { seq }], now);
            assert_eq!(a.close_reason(), None);
        }
        assert!(a.is_flushed());
        assert_eq!(a.backlog_bytes(), 0);
        // The clock starts again with the next packet, not with the last acknowledgement.
        now += ACK_DEADLINE * 3;
        a.send(&message(7, 40));
        a.poll(now);
        assert_eq!(a.close_reason(), None);
    }

    #[test]
    fn acknowledging_later_packets_does_not_excuse_an_earlier_one() {
        let start = Instant::now();
        let (mut a, _) = pair(start);
        a.send(&message(0, 40));
        a.poll(start);
        // The peer keeps up with everything except the very first packet.
        let mut now = start;
        for seq in 1..90 {
            now += Duration::from_secs(1);
            a.send(&message(u32::from(seq), 40));
            a.poll(now);
            feed(&mut a, &[SoePacket::Ack1 { seq }], now);
            assert_eq!(a.close_reason(), None);
            assert_eq!(a.in_flight.len(), 1);
        }
        a.poll(start + ACK_DEADLINE - Duration::from_millis(1));
        assert_eq!(a.close_reason(), None);
        a.poll(start + ACK_DEADLINE);
        assert_eq!(a.close_reason(), Some(CloseReason::AckTimeout));
    }

    /// Polls every 10 ms from `sent_at`, and returns how long after the previous one each of the
    /// next `count` transmissions follows.
    fn resend_gaps(a: &mut ReliableSession, sent_at: Instant, count: usize) -> Vec<u128> {
        let (mut last, mut now) = (sent_at, sent_at);
        let mut gaps = Vec::new();
        while gaps.len() < count {
            now += Duration::from_millis(10);
            assert!(now < sent_at + ACK_DEADLINE, "no resend");
            if !a.poll(now).is_empty() {
                gaps.push((now - last).as_millis());
                last = now;
            }
        }
        gaps
    }

    #[test]
    fn resends_slow_down_with_every_timeout_up_to_a_limit() {
        let start = Instant::now();
        let (mut a, _) = pair(start);
        a.send(&message(1, 40));
        a.poll(start);
        // Every timeout adds 100 ms to the average of 800 ms, and 125 % of that to the delay.
        // Rounded up to the next poll.
        let gaps = resend_gaps(&mut a, start, 5);
        assert_eq!(gaps, [1500, 1630, 1750, 1880, 2000]);
        for _ in 0..100 {
            a.round_trip.slow_down(RESEND_PENALTY);
        }
        assert_eq!(a.round_trip.average, MAX_RESEND);
        assert_eq!(a.round_trip.resend_delay(), MAX_RESEND);
    }

    #[test]
    fn the_resend_delay_follows_the_round_trip() {
        let start = Instant::now();
        // One message at a time, acknowledged after `round_trip`.
        let measure = |round_trip: Duration, resend_first: bool| {
            let (mut a, _) = pair(start);
            let mut now = start;
            for seq in 0..40 {
                a.send(&message(1, 40));
                a.poll(now);
                if resend_first {
                    a.poll(now + MAX_RESEND);
                }
                now += round_trip;
                feed(&mut a, &[SoePacket::AckAll1 { seq }], now);
            }
            a.send(&message(1, 40));
            a.poll(now);
            (a.round_trip.average, resend_gaps(&mut a, now, 1)[0])
        };
        let near = |average: Duration, expected: u64| {
            average.abs_diff(Duration::from_millis(expected)) < Duration::from_millis(5)
        };
        // 125 % of the round trip and 500 ms.
        let (average, delay) = measure(Duration::from_millis(1400), false);
        assert!(near(average, 1400), "{average:?}");
        assert!((2240..=2260).contains(&delay), "{delay}");
        // Once RTT is measured, no 1500 ms floor applies: at 20 ms RTT, 1.25 * 20 + 500 = 525 ms
        // (rounded up to the next 10 ms poll).
        let (average, delay) = measure(Duration::from_millis(20), false);
        assert!(near(average, 20), "{average:?}");
        assert!(
            (520..=540).contains(&delay),
            "expected ~525ms, got {delay}ms"
        );
        // High RTT still caps at MAX_RESEND (5000 ms).
        let (_, delay) = measure(Duration::from_secs(20), false);
        assert_eq!(delay, MAX_RESEND.as_millis());
        // It is unknown which transmission an acknowledgement is for, so there is no sample.
        let (average, _) = measure(MAX_RESEND + Duration::from_millis(1), true);
        assert_eq!(average, FIRST_ROUND_TRIP + 40 * RESEND_PENALTY);
    }

    #[test]
    fn one_acknowledgement_moves_the_average_by_a_quarter() {
        let start = Instant::now();
        let (mut a, _) = pair(start);
        for number in 0..2 {
            a.send(&message(number, 400));
        }
        assert_eq!(a.poll(start).len(), 2);
        let now = start + Duration::from_millis(1200);
        feed(&mut a, &[SoePacket::Ack1 { seq: 1 }], now);
        assert_eq!(a.round_trip.average, Duration::from_millis(900));
        feed(&mut a, &[SoePacket::Ack1 { seq: 1 }], now);
        assert_eq!(a.round_trip.average, Duration::from_millis(900));
        feed(&mut a, &[SoePacket::AckAll1 { seq: 1 }], now);
        assert_eq!(a.round_trip.average, Duration::from_millis(975));
        // Only a needless resend is acknowledged once more.
        feed(&mut a, &[SoePacket::AckAll1 { seq: 1 }], now);
        assert_eq!(a.round_trip.average, Duration::from_millis(1375));
    }

    type Channel = fn(u16) -> SoePacket;

    /// Both ordered channels, sending a message each.
    const CHANNELS: [Channel; 2] = [
        |seq| SoePacket::Ordered {
            seq,
            payload: message(1, 8).encode(),
        },
        |seq| SoePacket::Ordered2 {
            seq,
            payload: message(2, 8).encode(),
        },
    ];

    #[test]
    fn ordered_packets_are_delivered_once_and_never_late() {
        let now = Instant::now();
        for ordered in CHANNELS {
            let (_, mut b) = pair(now);
            let mut delivered = |seq| feed(&mut b, &[ordered(seq)], now) == 1;
            assert!(delivered(1));
            assert!(!delivered(1), "a duplicate");
            assert!(delivered(2));
            assert!(delivered(5), "lost packets are not waited for");
            assert!(!delivered(5), "a duplicate");
            assert!(!delivered(4), "overtaken by 5");
            assert!(!delivered(1), "a late duplicate");
            assert!(delivered(6));
        }
    }

    #[test]
    fn ordered_sequence_numbers_wrap() {
        let now = Instant::now();
        for ordered in CHANNELS {
            let (_, mut b) = pair(now);
            let mut delivered = |seq| feed(&mut b, &[ordered(seq)], now) == 1;
            for seq in [29_999, 59_998, 65_534, 65_535] {
                assert!(delivered(seq));
            }
            assert!(delivered(0), "0 follows 65535");
            assert!(!delivered(0), "a duplicate");
            assert!(!delivered(65_535), "overtaken by 0");
            assert!(delivered(1));
            // As far ahead as this, a packet is taken for a late one.
            assert!(!delivered(1 + ORDERED_RANGE));
            assert!(delivered(ORDERED_RANGE));
        }
    }

    #[test]
    fn ordered_channels_are_numbered_independently() {
        let now = Instant::now();
        let (_, mut b) = pair(now);
        let [first, second] = CHANNELS;
        assert_eq!(
            feed(&mut b, &[first(9), second(3), first(10), second(4)], now),
            4
        );
        assert_eq!(feed(&mut b, &[first(4), second(4)], now), 0);
        assert_eq!(feed(&mut b, &[second(10)], now), 1);
    }

    #[test]
    fn what_a_peer_leaves_unacknowledged_is_bounded() {
        let now = Instant::now();
        for (len, limit) in [(0, MAX_BACKLOG), (1_000, MAX_BACKLOG_BYTES / 1_000)] {
            let (mut a, _) = pair(now);
            let mut sent = 0;
            while !a.is_closed() {
                a.send(&message(1, len));
                // Half of the traffic is packed and on the wire, half is waiting.
                if sent == limit / 2 {
                    a.poll(now);
                }
                sent += 1;
                assert!(sent <= 2 * limit, "no limit for messages of {len} bytes");
                assert!(a.backlog() <= MAX_BACKLOG);
                assert!(a.backlog_bytes() <= MAX_BACKLOG_BYTES);
            }
            assert_eq!(a.close_reason(), Some(CloseReason::Backlog));
            a.send(&message(1, len));
            assert!(a.is_flushed());
        }
    }

    #[test]
    fn a_message_counts_as_the_fragments_it_becomes() {
        let now = Instant::now();
        let mut codec = SoeSessionCodec::new(1, 0xDEAD_BEEF);
        codec.max_packet_size = 64;
        let room = codec.max_fragment_chunk_len();
        let header = message(1, 0).encode().len();
        let largest = MAX_BACKLOG * room - FRAGMENT_PREFIX - header;
        assert!(
            largest < MAX_BACKLOG_BYTES,
            "the number of packets is the limit"
        );

        let mut fits = ReliableSession::new(codec.clone(), now);
        fits.send(&message(1, largest));
        assert_eq!(fits.backlog(), MAX_BACKLOG);
        let projected = fits.backlog_bytes();
        assert_eq!(fits.poll(now).len(), WINDOW);
        assert_eq!(
            (fits.backlog(), fits.backlog_bytes()),
            (MAX_BACKLOG, projected)
        );

        // One byte more is one packet too many, and is refused before it is split up.
        let mut too_large = ReliableSession::new(codec.clone(), now);
        too_large.send(&message(1, largest + 1));
        assert_eq!(too_large.close_reason(), Some(CloseReason::Backlog));
        assert!(too_large.ready.is_empty() && too_large.queued.is_empty());
        assert!(too_large.poll(now).is_empty());

        // Packets that already wait count as well.
        let mut busy = ReliableSession::new(codec, now);
        busy.send(&message(1, largest / 2));
        busy.poll(now);
        assert_eq!(busy.close_reason(), None);
        busy.send(&message(1, largest / 2 + 2 * room));
        assert_eq!(busy.close_reason(), Some(CloseReason::Backlog));
    }

    #[test]
    fn a_reliable_packet_inside_a_fragmented_message_ends_the_session() {
        let now = Instant::now();
        let (_, mut b) = pair(now);
        let whole = message(1, 20).encode();
        let (mut fragments, next_seq) =
            fragment_payload(0, &message(2, 900).encode(), 480).unwrap();
        fragments.truncate(1);
        let stray = |seq| SoePacket::Reliable1 {
            seq,
            payload: whole.clone(),
        };
        assert_eq!(feed(&mut b, &fragments, now), 0);
        assert!(!b.is_closed());
        assert_eq!(feed(&mut b, &[stray(1), stray(next_seq)], now), 0);
        assert_eq!(b.close_reason(), Some(CloseReason::Protocol));
    }

    #[test]
    fn early_packets_are_bounded_in_bytes_and_still_arrive() {
        let now = Instant::now();
        let (_, mut b) = pair(now);
        // Zeros compress well, so one datagram carries far more than its own size.
        let packet = |seq| SoePacket::Reliable1 {
            seq,
            payload: GameMessage::new(2, 1, vec![0; 60_000]).encode(),
        };
        let early: Vec<_> = (1..40).map(packet).collect();
        assert_eq!(feed(&mut b, &early, now), 0);
        assert!(b.early_bytes <= MAX_EARLY_BYTES);
        let kept = b.early.len();
        assert_eq!(feed(&mut b, &[packet(0)], now), 1 + kept);
        assert_eq!(b.early_bytes, 0);
        // The peer resends what was dropped.
        let resent: Vec<_> = (1 + kept as u16..40).map(packet).collect();
        assert_eq!(feed(&mut b, &resent, now), resent.len());
    }

    #[test]
    fn grouped_framing_overhead_cannot_exceed_the_backlog_byte_cap() {
        let now = Instant::now();
        let (mut a, _) = pair(now);
        let header = message(1, 0).encode().len();
        // Encoded sizes: 2_097_128 + 10 + 10 = 2_097_148 (fits MAX_BACKLOG_BYTES = 2_097_152),
        // but fragment prefix (+4) plus group framing (+2 + 1 + 1 = +4) pushes packed bytes to
        // 2_097_156, which must close the session rather than exceed MAX_BACKLOG_BYTES.
        let big = message(1, 2_097_128 - header);
        let small = message(2, 10 - header);
        assert_eq!(big.encode().len(), 2_097_128);
        assert_eq!(small.encode().len(), 10);

        a.send(&big);
        a.send(&small);
        a.send(&small);
        let sent = a.poll(now);
        assert_eq!(a.close_reason(), Some(CloseReason::Backlog));
        assert!(sent.is_empty());
        assert!(a.backlog_bytes() <= MAX_BACKLOG_BYTES);
    }

    #[test]
    fn garbage_is_ignored() {
        let now = Instant::now();
        let (mut a, _) = pair(now);
        assert!(a.receive(&[0, 9, 1, 2, 3, 4], now).is_empty());
        assert!(a.receive(&[], now).is_empty());
        assert!(!a.is_closed());
    }
}
