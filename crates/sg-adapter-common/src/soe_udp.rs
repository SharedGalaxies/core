//! Byte-exact SOE `UdpLibrary` protocol v2 framing, encryption, CRC32, and SWG message envelopes.
//!
//! Matches both the SOE lineage (`SWG-Source` / SWG Restoration `UdpLibrary.cpp`) and SWGEmu's
//! `engine3` (`BaseProtocol.cpp` / `BasePacketHandler.cpp`) on the shared v2 wire subset:
//!
//! - Handshake: `0x00 0x01` Connect / `0x00 0x02` Confirm (`crc_bytes=2`, `enc0=1 (zlib)`,
//!   `enc1=4 (XOR)`, `max_pkt=496`)
//! - Session CRC32: reflected IEEE `0xEDB88320` seeded with `crc_seed`, 2-byte big-endian trailer
//! - Session encryption: zlib deflate + trailing `0x00`/`0x01` flag, followed by chained 32-bit XOR
//! - Channel-1 reliable framing: `0x09` Reliable1, `0x0D` Fragment1 (`u32_be` total length on first
//!   fragment), `0x15` AckAll1, `0x03` Multi, `0x05` Disconnect, `0x06` KeepAlive, `0x19` Group
//! - Game message envelope: `u16_le operand_count` + `u32_le cmd_crc` where `cmd_crc` is MSB-first
//!   IEEE 802.3 CRC32 (`0x04C11DB7`, init/xorout `0xFFFFFFFF`) over the ASCII message name.

use std::collections::BTreeMap;
use std::io::{Read, Write};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;

/// SOE `UdpLibrary` protocol version negotiated in `0x00 0x01` Connect.
pub const SOE_PROTOCOL_VERSION: u32 = 2;
/// Standard SOE CRC trailer length in bytes.
pub const DEFAULT_CRC_BYTES: u8 = 2;
/// Standard SOE UDP maximum raw packet size (MTU) in bytes.
pub const DEFAULT_MAX_PACKET_SIZE: u32 = 496;
/// Overhead for a `Fragment1` packet: 2B opcode + 2B seq + 1B compression flag + 2B CRC trailer.
pub const FRAGMENT1_OVERHEAD: usize = 7;

/// Encryption method: none.
pub const ENCRYPT_NONE: u8 = 0;
/// Encryption method: zlib compression with trailing `0x00`/`0x01` flag (`enc0 = 1`).
pub const ENCRYPT_ZLIB: u8 = 1;
/// Encryption method: chained 32-bit XOR (`enc1 = 4`).
pub const ENCRYPT_XOR: u8 = 4;

/// Safety cap for inflated packet payload size (prevents zip bombs).
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024;
/// Safety cap for one fragmented message, and for everything a [`FragmentReassembler`] buffers
/// (4 MiB).
pub const MAX_REASSEMBLED_BYTES: usize = 4 * 1024 * 1024;

/// SOE UDP v2 control/framing opcodes (preceded by `0x00`).
pub mod soe_op {
    pub const ZERO_ESCAPE: u8 = 0x00;
    pub const CONNECT: u8 = 0x01;
    pub const CONFIRM: u8 = 0x02;
    pub const MULTI: u8 = 0x03;
    pub const DISCONNECT: u8 = 0x05;
    pub const KEEP_ALIVE: u8 = 0x06;
    pub const CLOCK_SYNC: u8 = 0x07;
    pub const CLOCK_REFLECT: u8 = 0x08;
    pub const RELIABLE1: u8 = 0x09;
    pub const FRAGMENT1: u8 = 0x0D;
    pub const ACK1: u8 = 0x11;
    pub const ACK_ALL1: u8 = 0x15;
    pub const GROUP: u8 = 0x19;
    pub const ORDERED: u8 = 0x1A;
    pub const ORDERED2: u8 = 0x1B;
    pub const PORT_ALIVE: u8 = 0x1C;
    pub const UNREACHABLE: u8 = 0x1D;
}

/// Well-known SWG game message opcode CRCs (MSB-first IEEE 802.3 CRC32 of the ASCII class name).
pub mod swg_op {
    use super::swg_crc32;

    pub const LOGIN_CLIENT_ID: u32 = swg_crc32(b"LoginClientId");
    pub const BASELINES_MESSAGE: u32 = swg_crc32(b"BaselinesMessage");
    pub const DELTAS_MESSAGE: u32 = swg_crc32(b"DeltasMessage");
    pub const OBJ_CONTROLLER_MESSAGE: u32 = swg_crc32(b"ObjControllerMessage");
    pub const CMD_START_SCENE: u32 = swg_crc32(b"CmdStartScene");
    pub const SCENE_CREATE_OBJECT_BY_CRC: u32 = swg_crc32(b"SceneCreateObjectByCrc");

    pub const SCENE_END_BASELINES: u32 = swg_crc32(b"SceneEndBaselines");
    pub const SCENE_DESTROY_OBJECT: u32 = swg_crc32(b"SceneDestroyObject");
    pub const CMD_SCENE_READY: u32 = swg_crc32(b"CmdSceneReady");
    pub const UPDATE_TRANSFORM_MESSAGE: u32 = swg_crc32(b"UpdateTransformMessage");
    pub const UPDATE_TRANSFORM_WITH_PARENT_MESSAGE: u32 =
        swg_crc32(b"UpdateTransformWithParentMessage");
    pub const SELECT_CHARACTER: u32 = swg_crc32(b"SelectCharacter");
    pub const CLIENT_ID_MSG: u32 = swg_crc32(b"ClientIdMsg");
    pub const LOGOUT_MESSAGE: u32 = swg_crc32(b"LogoutMessage");
    pub const CHAT_SPATIAL_MESSAGE: u32 = swg_crc32(b"ChatSpatialMessage");
    pub const SUI_CREATE_PAGE_MESSAGE: u32 = swg_crc32(b"SuiCreatePageMessage");
    pub const SUI_EVENT_NOTIFICATION: u32 = swg_crc32(b"SuiEventNotification");
    pub const SUI_FORCE_CLOSE_PAGE: u32 = swg_crc32(b"SuiForceClosePage");
}

/// Errors produced during SOE UDP v2 encoding, decoding, or fragment reassembly.
#[derive(Debug, thiserror::Error)]
pub enum SoeError {
    #[error("packet too short: expected at least {expected} bytes, got {actual}")]
    Truncated { expected: usize, actual: usize },

    #[error("CRC mismatch: expected 0x{expected:04X}, got 0x{actual:04X}")]
    CrcMismatch { expected: u16, actual: u16 },

    #[error("invalid compression flag byte: 0x{0:02X}")]
    InvalidCompressionFlag(u8),

    #[error("zlib compression/decompression failed: {0}")]
    Zlib(String),

    #[error("unsupported SOE opcode: 0x00 0x{0:02X}")]
    UnsupportedOpcode(u8),

    #[error("unsupported encryption method: {0}")]
    UnsupportedEncryptMethod(u8),

    #[error("unsupported crc_bytes length: {0} (expected 0 or 2)")]
    UnsupportedCrcBytes(u8),

    #[error("encoded datagram size {actual} exceeds max_packet_size {max}")]
    PacketTooLarge { actual: usize, max: usize },

    #[error("sub-packet length {0} exceeds maximum SOE variable-length limit (65535)")]
    SubPacketTooLarge(usize),

    #[error("Multi member length {0} exceeds its single length byte (255)")]
    MultiMemberTooLarge(usize),

    #[error("trailing bytes in container packet: {0} unread bytes")]
    TrailingBytes(usize),

    #[error("invalid fragment: {0}")]
    InvalidFragment(String),

    #[error("reliable packet {seq} interrupts an unfinished fragmented message")]
    FragmentInterrupted { seq: u16 },

    #[error("expected Confirm packet, got different SOE packet")]
    ExpectedConfirm,
}

// ---------------------------------------------------------------------------------------------
// SWG MSB-first IEEE 802.3 CRC32 (0x04C11DB7, init 0xFFFFFFFF, xorout 0xFFFFFFFF)

const fn make_swg_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const SWG_CRC32_TABLE: [u32; 256] = make_swg_crc32_table();

/// Computes SWG's MSB-first IEEE 802.3 CRC32 (`0x04C11DB7`, init/xorout `0xFFFFFFFF`).
///
/// Matches `Crc::calculate` in SWG Source/Restoration and `String::hashCode` in SWGEmu `engine3`.
pub const fn swg_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0;
    while i < bytes.len() {
        let idx = ((crc >> 24) as u8 ^ bytes[i]) as usize;
        crc = (crc << 8) ^ SWG_CRC32_TABLE[idx];
        i += 1;
    }
    !crc
}

/// Computes SWG's MSB-first IEEE 802.3 CRC32 over an exact UTF-8/ASCII string (e.g. message name).
pub fn swg_crc32_str(name: &str) -> u32 {
    swg_crc32(name.as_bytes())
}

/// Computes SWG's normalized template CRC32 (ASCII lowercased, `\` converted to `/`),
/// matching `Crc::normalizeAndCalculate`.
pub fn swg_crc32_normalized(path: &str) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in path.as_bytes() {
        let normalized = match b {
            b'\\' => b'/',
            b'A'..=b'Z' => b.to_ascii_lowercase(),
            other => other,
        };
        let idx = ((crc >> 24) as u8 ^ normalized) as usize;
        crc = (crc << 8) ^ SWG_CRC32_TABLE[idx];
    }
    !crc
}

// ---------------------------------------------------------------------------------------------
// SOE UDP Session CRC32 (reflected 0xEDB88320 seeded with crc_seed)

/// Computes SOE `UdpLibrary`'s reflected CRC32 (`0xEDB88320`) seeded with `crc_seed`.
///
/// Feeds the 4 little-endian bytes of `crc_seed` followed by `data` into standard reflected
/// IEEE CRC32 (init `0xFFFFFFFF`, xorout `0xFFFFFFFF`), matching `UdpMisc::Crc32` and
/// `BaseProtocol::generateCrc`.
pub fn soe_crc32(data: &[u8], crc_seed: u32) -> u32 {
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&crc_seed.to_le_bytes());
    hasher.update(data);
    hasher.finalize()
}

/// Returns the 2-byte big-endian SOE CRC trailer (`(soe_crc32 & 0xFFFF).to_be_bytes()`).
pub fn soe_crc16_trailer(data: &[u8], crc_seed: u32) -> [u8; 2] {
    (soe_crc32(data, crc_seed) as u16).to_be_bytes()
}

// ---------------------------------------------------------------------------------------------
// SOE Chained 32-bit XOR (enc1 = 4)

/// Encrypts `buf` in-place using SOE `UdpLibrary`'s chained 32-bit XOR (`enc1 = 4`).
///
/// Each 4-byte little-endian block is XORed with `key`, and `key` becomes the ciphertext block.
/// Remaining trailing bytes (`len % 4`) are each XORed with `(key & 0xFF) as u8`.
pub fn xor_encrypt(buf: &mut [u8], crc_seed: u32) {
    let mut key = crc_seed;
    let mut chunks = buf.chunks_exact_mut(4);
    for chunk in chunks.by_ref() {
        let plain = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let cipher = plain ^ key;
        chunk.copy_from_slice(&cipher.to_le_bytes());
        key = cipher;
    }
    let tail_key = (key & 0xFF) as u8;
    for byte in chunks.into_remainder() {
        *byte ^= tail_key;
    }
}

/// Decrypts `buf` in-place using SOE `UdpLibrary`'s chained 32-bit XOR (`enc1 = 4`).
pub fn xor_decrypt(buf: &mut [u8], crc_seed: u32) {
    let mut key = crc_seed;
    let mut chunks = buf.chunks_exact_mut(4);
    for chunk in chunks.by_ref() {
        let cipher = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let plain = cipher ^ key;
        chunk.copy_from_slice(&plain.to_le_bytes());
        key = cipher;
    }
    let tail_key = (key & 0xFF) as u8;
    for byte in chunks.into_remainder() {
        *byte ^= tail_key;
    }
}

// ---------------------------------------------------------------------------------------------
// SOE Zlib compression + trailing 0x00/0x01 flag (enc0 = 1)

/// Controls outbound zlib compression when `enc0 == ENCRYPT_ZLIB`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompressionMode {
    /// Compress with zlib (`0x01` flag) when it strictly shrinks the payload; otherwise send raw
    /// with `0x00` flag.
    #[default]
    Auto,
    /// Never compress outbound payloads (always emit raw + `0x00` flag, like `engine3` default).
    Disabled,
    /// Always deflate outbound payloads with zlib and emit `0x01` flag (useful in tests).
    Always,
}

/// Applies SOE zlib framing (`enc0 = 1`): body bytes followed by `0x00` (raw) or `0x01` (zlib).
pub fn compress_with_flag(plain: &[u8], mode: CompressionMode) -> Result<Vec<u8>, SoeError> {
    if mode == CompressionMode::Disabled {
        let mut out = Vec::with_capacity(plain.len() + 1);
        out.extend_from_slice(plain);
        out.push(0x00);
        return Ok(out);
    }

    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(plain)
        .map_err(|e| SoeError::Zlib(e.to_string()))?;
    let mut compressed = encoder
        .finish()
        .map_err(|e| SoeError::Zlib(e.to_string()))?;

    if mode == CompressionMode::Always || compressed.len() < plain.len() {
        compressed.push(0x01);
        Ok(compressed)
    } else {
        let mut out = Vec::with_capacity(plain.len() + 1);
        out.extend_from_slice(plain);
        out.push(0x00);
        Ok(out)
    }
}

/// Reverses SOE zlib framing (`enc0 = 1`), checking the trailing `0x00`/`0x01` flag byte.
pub fn decompress_with_flag(buf: &[u8]) -> Result<Vec<u8>, SoeError> {
    let (&flag, body) = buf.split_last().ok_or(SoeError::Truncated {
        expected: 1,
        actual: 0,
    })?;
    match flag {
        0x00 => Ok(body.to_vec()),
        0x01 => {
            let decoder = ZlibDecoder::new(body);
            let mut limited = decoder.take((MAX_DECOMPRESSED_BYTES + 1) as u64);
            let mut out = Vec::new();
            limited
                .read_to_end(&mut out)
                .map_err(|e| SoeError::Zlib(e.to_string()))?;
            if out.len() > MAX_DECOMPRESSED_BYTES {
                return Err(SoeError::Zlib(format!(
                    "decompressed payload exceeds {MAX_DECOMPRESSED_BYTES} byte limit"
                )));
            }
            Ok(out)
        }
        other => Err(SoeError::InvalidCompressionFlag(other)),
    }
}

// ---------------------------------------------------------------------------------------------
// Game Message Envelope

/// An SWG game network message envelope (`u16_le operand_count` + `u32_le cmd_crc` + body).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameMessage {
    pub operand_count: u16,
    pub cmd_crc: u32,
    pub body: Vec<u8>,
}

impl GameMessage {
    /// Creates a new game message with an explicit `cmd_crc`.
    pub fn new(operand_count: u16, cmd_crc: u32, body: Vec<u8>) -> Self {
        Self {
            operand_count,
            cmd_crc,
            body,
        }
    }

    /// Creates a new game message computing `cmd_crc` from the ASCII class name.
    pub fn from_name(operand_count: u16, name: &str, body: Vec<u8>) -> Self {
        Self {
            operand_count,
            cmd_crc: swg_crc32_str(name),
            body,
        }
    }

    /// Encodes `u16_le operand_count` + `u32_le cmd_crc` + `body`.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.encoded_len());
        out.extend_from_slice(&self.operand_count.to_le_bytes());
        out.extend_from_slice(&self.cmd_crc.to_le_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    /// Length of what [`encode`](Self::encode) returns.
    pub fn encoded_len(&self) -> usize {
        6 + self.body.len()
    }

    /// Decodes a game message envelope from wire bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, SoeError> {
        if bytes.len() < 6 {
            return Err(SoeError::Truncated {
                expected: 6,
                actual: bytes.len(),
            });
        }
        let operand_count = u16::from_le_bytes([bytes[0], bytes[1]]);
        let cmd_crc = u32::from_le_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]);
        Ok(Self {
            operand_count,
            cmd_crc,
            body: bytes[6..].to_vec(),
        })
    }
}

// ---------------------------------------------------------------------------------------------
// SOE `Group` Length Prefix (`u8` < 255, or `0xFF` + `u16_be`)
//
// `Multi` members have a plain `u8` length instead, in which 255 is an ordinary value.

fn write_soe_len(out: &mut Vec<u8>, len: usize) -> Result<(), SoeError> {
    if len < 0xFF {
        out.push(len as u8);
        Ok(())
    } else if len <= u16::MAX as usize {
        out.push(0xFF);
        out.extend_from_slice(&(len as u16).to_be_bytes());
        Ok(())
    } else {
        Err(SoeError::SubPacketTooLarge(len))
    }
}

fn read_soe_len(input: &[u8], cursor: &mut usize) -> Result<usize, SoeError> {
    if *cursor >= input.len() {
        return Err(SoeError::Truncated {
            expected: *cursor + 1,
            actual: input.len(),
        });
    }
    let first = input[*cursor];
    *cursor += 1;
    if first < 0xFF {
        Ok(first as usize)
    } else {
        if *cursor + 2 > input.len() {
            return Err(SoeError::Truncated {
                expected: *cursor + 2,
                actual: input.len(),
            });
        }
        let len = u16::from_be_bytes([input[*cursor], input[*cursor + 1]]) as usize;
        *cursor += 2;
        Ok(len)
    }
}

// ---------------------------------------------------------------------------------------------
// SOE UDP v2 Packets

/// A decoded SOE `UdpLibrary` v2 packet (plaintext inner structure).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SoePacket {
    /// `0x00 0x01`: Client session request.
    Connect {
        protocol_version: u32,
        conn_id: u32,
        max_packet_size: u32,
    },
    /// `0x00 0x02`: Server session confirm.
    Confirm {
        conn_id: u32,
        crc_seed: u32,
        crc_bytes: u8,
        encrypt_method: [u8; 2],
        max_packet_size: u32,
    },
    /// `0x00 0x03`: Multi-packet datagram bundling several sub-packets of at most 255 bytes each.
    Multi { packets: Vec<SoePacket> },
    /// `0x00 0x05`: Session disconnect.
    Disconnect { conn_id: u32, reason: u16 },
    /// `0x00 0x06`: Session keep-alive.
    KeepAlive,
    /// `0x00 0x07`: Client/server clock synchronization probe.
    ClockSync {
        timestamp: u16,
        master_ping: u32,
        average_ping: u32,
        low_ping: u32,
        high_ping: u32,
        last_ping: u32,
        our_sent: u64,
        our_received: u64,
    },
    /// `0x00 0x08`: Clock synchronization reflection reply.
    ClockReflect {
        timestamp: u16,
        server_sync_stamp: u32,
        your_sent: u64,
        your_received: u64,
        our_sent: u64,
        our_received: u64,
    },
    /// `0x00 0x09`: Channel-1 reliable packet.
    Reliable1 { seq: u16, payload: Vec<u8> },
    /// `0x00 0x0D`: Channel-1 fragmented reliable packet.
    ///
    /// The first fragment of a fragmented message begins with a `u32_be` total length prefix.
    Fragment1 { seq: u16, data: Vec<u8> },
    /// `0x00 0x11`: Channel-1 single-packet ACK for `seq`.
    Ack1 { seq: u16 },
    /// `0x00 0x15`: Channel-1 cumulative ACK up to and including `seq`.
    AckAll1 { seq: u16 },
    /// `0x00 0x19`: Grouped game messages (`u8` len or `0xFF + u16_be` per message).
    Group { messages: Vec<Vec<u8>> },
    /// `0x00 0x1A`: Unreliable ordered channel 1 packet.
    Ordered { seq: u16, payload: Vec<u8> },
    /// `0x00 0x1B`: Unreliable ordered channel 2 packet.
    Ordered2 { seq: u16, payload: Vec<u8> },
    /// `0x00 0x1C`: Port-alive heartbeat.
    PortAlive,
    /// Raw/unreliable game payload (encoded with `0x00` escape if its first byte is `0x00`).
    Raw(Vec<u8>),
}

impl SoePacket {
    /// Constructs a standard v2 `Connect` handshake packet (`max_packet_size = 496`).
    pub fn connect(conn_id: u32) -> Self {
        Self::Connect {
            protocol_version: SOE_PROTOCOL_VERSION,
            conn_id,
            max_packet_size: DEFAULT_MAX_PACKET_SIZE,
        }
    }

    /// Constructs a standard v2 `Confirm` handshake packet (`crc_bytes=2, enc0=zlib, enc1=XOR, max=496`).
    pub fn confirm(conn_id: u32, crc_seed: u32) -> Self {
        Self::Confirm {
            conn_id,
            crc_seed,
            crc_bytes: DEFAULT_CRC_BYTES,
            encrypt_method: [ENCRYPT_ZLIB, ENCRYPT_XOR],
            max_packet_size: DEFAULT_MAX_PACKET_SIZE,
        }
    }

    /// Wraps multiple game messages inside a `0x00 0x19` `Group` carried by `0x00 0x09` `Reliable1`.
    pub fn reliable_group(seq: u16, messages: Vec<Vec<u8>>) -> Result<Self, SoeError> {
        let group = Self::Group { messages }.encode_inner()?;
        Ok(Self::Reliable1 {
            seq,
            payload: group,
        })
    }

    /// Unpacks a `Reliable1` payload (which may be a single game message or a `0x00 0x19` `Group`)
    /// into individual game message byte buffers.
    pub fn unpack_reliable_payload(payload: &[u8]) -> Result<Vec<Vec<u8>>, SoeError> {
        if payload.len() >= 2 && payload[0] == 0x00 && payload[1] == soe_op::GROUP {
            match Self::decode_inner(payload)? {
                Self::Group { messages } => Ok(messages),
                _ => unreachable!("0x00 0x19 always decodes as Group"),
            }
        } else {
            Ok(vec![payload.to_vec()])
        }
    }

    /// Returns true if this packet is an unencrypted handshake packet (`Connect` or `Confirm`).
    pub fn is_handshake(&self) -> bool {
        matches!(self, Self::Connect { .. } | Self::Confirm { .. })
    }

    /// Encodes the plaintext inner SOE packet bytes (before compression, XOR, and CRC).
    pub fn encode_inner(&self) -> Result<Vec<u8>, SoeError> {
        let mut out = Vec::new();
        match self {
            Self::Connect {
                protocol_version,
                conn_id,
                max_packet_size,
            } => {
                out.extend_from_slice(&[0x00, soe_op::CONNECT]);
                out.extend_from_slice(&protocol_version.to_be_bytes());
                out.extend_from_slice(&conn_id.to_be_bytes());
                out.extend_from_slice(&max_packet_size.to_be_bytes());
            }
            Self::Confirm {
                conn_id,
                crc_seed,
                crc_bytes,
                encrypt_method,
                max_packet_size,
            } => {
                out.extend_from_slice(&[0x00, soe_op::CONFIRM]);
                out.extend_from_slice(&conn_id.to_be_bytes());
                out.extend_from_slice(&crc_seed.to_be_bytes());
                out.push(*crc_bytes);
                out.push(encrypt_method[0]);
                out.push(encrypt_method[1]);
                out.extend_from_slice(&max_packet_size.to_be_bytes());
            }
            Self::Multi { packets } => {
                out.extend_from_slice(&[0x00, soe_op::MULTI]);
                for sub in packets {
                    let sub_bytes = sub.encode_inner()?;
                    let len = u8::try_from(sub_bytes.len())
                        .map_err(|_| SoeError::MultiMemberTooLarge(sub_bytes.len()))?;
                    out.push(len);
                    out.extend_from_slice(&sub_bytes);
                }
            }
            Self::Disconnect { conn_id, reason } => {
                out.extend_from_slice(&[0x00, soe_op::DISCONNECT]);
                out.extend_from_slice(&conn_id.to_be_bytes());
                out.extend_from_slice(&reason.to_be_bytes());
            }
            Self::KeepAlive => {
                out.extend_from_slice(&[0x00, soe_op::KEEP_ALIVE]);
            }
            Self::ClockSync {
                timestamp,
                master_ping,
                average_ping,
                low_ping,
                high_ping,
                last_ping,
                our_sent,
                our_received,
            } => {
                out.extend_from_slice(&[0x00, soe_op::CLOCK_SYNC]);
                out.extend_from_slice(&timestamp.to_be_bytes());
                out.extend_from_slice(&master_ping.to_be_bytes());
                out.extend_from_slice(&average_ping.to_be_bytes());
                out.extend_from_slice(&low_ping.to_be_bytes());
                out.extend_from_slice(&high_ping.to_be_bytes());
                out.extend_from_slice(&last_ping.to_be_bytes());
                out.extend_from_slice(&our_sent.to_be_bytes());
                out.extend_from_slice(&our_received.to_be_bytes());
            }
            Self::ClockReflect {
                timestamp,
                server_sync_stamp,
                your_sent,
                your_received,
                our_sent,
                our_received,
            } => {
                out.extend_from_slice(&[0x00, soe_op::CLOCK_REFLECT]);
                out.extend_from_slice(&timestamp.to_be_bytes());
                out.extend_from_slice(&server_sync_stamp.to_be_bytes());
                out.extend_from_slice(&your_sent.to_be_bytes());
                out.extend_from_slice(&your_received.to_be_bytes());
                out.extend_from_slice(&our_sent.to_be_bytes());
                out.extend_from_slice(&our_received.to_be_bytes());
            }
            Self::Reliable1 { seq, payload } => {
                out.extend_from_slice(&[0x00, soe_op::RELIABLE1]);
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(payload);
            }
            Self::Fragment1 { seq, data } => {
                out.extend_from_slice(&[0x00, soe_op::FRAGMENT1]);
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(data);
            }
            Self::Ack1 { seq } => {
                out.extend_from_slice(&[0x00, soe_op::ACK1]);
                out.extend_from_slice(&seq.to_be_bytes());
            }
            Self::AckAll1 { seq } => {
                out.extend_from_slice(&[0x00, soe_op::ACK_ALL1]);
                out.extend_from_slice(&seq.to_be_bytes());
            }
            Self::Group { messages } => {
                out.extend_from_slice(&[0x00, soe_op::GROUP]);
                for msg in messages {
                    write_soe_len(&mut out, msg.len())?;
                    out.extend_from_slice(msg);
                }
            }
            Self::Ordered { seq, payload } => {
                out.extend_from_slice(&[0x00, soe_op::ORDERED]);
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(payload);
            }
            Self::Ordered2 { seq, payload } => {
                out.extend_from_slice(&[0x00, soe_op::ORDERED2]);
                out.extend_from_slice(&seq.to_be_bytes());
                out.extend_from_slice(payload);
            }
            Self::PortAlive => {
                out.extend_from_slice(&[0x00, soe_op::PORT_ALIVE]);
            }
            Self::Raw(bytes) => {
                if bytes.is_empty() {
                    return Err(SoeError::Truncated {
                        expected: 1,
                        actual: 0,
                    });
                }
                if bytes[0] == 0x00 {
                    out.push(0x00);
                }
                out.extend_from_slice(bytes);
            }
        }
        Ok(out)
    }

    /// Decodes a plaintext inner SOE packet (after CRC verification, XOR decryption, and inflate).
    pub fn decode_inner(bytes: &[u8]) -> Result<Self, SoeError> {
        if bytes.is_empty() {
            return Err(SoeError::Truncated {
                expected: 1,
                actual: 0,
            });
        }
        if bytes[0] != 0x00 {
            return Ok(Self::Raw(bytes.to_vec()));
        }
        if bytes.len() < 2 {
            return Err(SoeError::Truncated {
                expected: 2,
                actual: bytes.len(),
            });
        }
        let op = bytes[1];
        let body = &bytes[2..];
        match op {
            soe_op::CONNECT => {
                if body.len() < 12 {
                    return Err(SoeError::Truncated {
                        expected: 14,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Connect {
                    protocol_version: u32::from_be_bytes([body[0], body[1], body[2], body[3]]),
                    conn_id: u32::from_be_bytes([body[4], body[5], body[6], body[7]]),
                    max_packet_size: u32::from_be_bytes([body[8], body[9], body[10], body[11]]),
                })
            }
            soe_op::CONFIRM => {
                if body.len() < 15 {
                    return Err(SoeError::Truncated {
                        expected: 17,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Confirm {
                    conn_id: u32::from_be_bytes([body[0], body[1], body[2], body[3]]),
                    crc_seed: u32::from_be_bytes([body[4], body[5], body[6], body[7]]),
                    crc_bytes: body[8],
                    encrypt_method: [body[9], body[10]],
                    max_packet_size: u32::from_be_bytes([body[11], body[12], body[13], body[14]]),
                })
            }
            soe_op::MULTI => {
                let mut cursor = 0;
                let mut packets = Vec::new();
                while cursor < body.len() {
                    let sub_len = usize::from(body[cursor]);
                    cursor += 1;
                    if cursor + sub_len > body.len() {
                        return Err(SoeError::Truncated {
                            expected: 2 + cursor + sub_len,
                            actual: bytes.len(),
                        });
                    }
                    let sub = Self::decode_inner(&body[cursor..cursor + sub_len])?;
                    cursor += sub_len;
                    packets.push(sub);
                }
                Ok(Self::Multi { packets })
            }
            soe_op::DISCONNECT => {
                if body.len() < 4 {
                    return Err(SoeError::Truncated {
                        expected: 6,
                        actual: bytes.len(),
                    });
                }
                let reason = if body.len() >= 6 {
                    u16::from_be_bytes([body[4], body[5]])
                } else {
                    0
                };
                Ok(Self::Disconnect {
                    conn_id: u32::from_be_bytes([body[0], body[1], body[2], body[3]]),
                    reason,
                })
            }
            soe_op::ZERO_ESCAPE => Ok(Self::Raw(bytes[1..].to_vec())),
            soe_op::KEEP_ALIVE => Ok(Self::KeepAlive),
            soe_op::CLOCK_SYNC => {
                if body.len() < 38 {
                    return Err(SoeError::Truncated {
                        expected: 40,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::ClockSync {
                    timestamp: u16::from_be_bytes([body[0], body[1]]),
                    master_ping: u32::from_be_bytes([body[2], body[3], body[4], body[5]]),
                    average_ping: u32::from_be_bytes([body[6], body[7], body[8], body[9]]),
                    low_ping: u32::from_be_bytes([body[10], body[11], body[12], body[13]]),
                    high_ping: u32::from_be_bytes([body[14], body[15], body[16], body[17]]),
                    last_ping: u32::from_be_bytes([body[18], body[19], body[20], body[21]]),
                    our_sent: u64::from_be_bytes(body[22..30].try_into().unwrap()),
                    our_received: u64::from_be_bytes(body[30..38].try_into().unwrap()),
                })
            }
            soe_op::CLOCK_REFLECT => {
                if body.len() < 38 {
                    return Err(SoeError::Truncated {
                        expected: 40,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::ClockReflect {
                    timestamp: u16::from_be_bytes([body[0], body[1]]),
                    server_sync_stamp: u32::from_be_bytes([body[2], body[3], body[4], body[5]]),
                    your_sent: u64::from_be_bytes(body[6..14].try_into().unwrap()),
                    your_received: u64::from_be_bytes(body[14..22].try_into().unwrap()),
                    our_sent: u64::from_be_bytes(body[22..30].try_into().unwrap()),
                    our_received: u64::from_be_bytes(body[30..38].try_into().unwrap()),
                })
            }
            soe_op::RELIABLE1 => {
                if body.len() < 2 {
                    return Err(SoeError::Truncated {
                        expected: 4,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Reliable1 {
                    seq: u16::from_be_bytes([body[0], body[1]]),
                    payload: body[2..].to_vec(),
                })
            }
            soe_op::FRAGMENT1 => {
                if body.len() < 2 {
                    return Err(SoeError::Truncated {
                        expected: 4,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Fragment1 {
                    seq: u16::from_be_bytes([body[0], body[1]]),
                    data: body[2..].to_vec(),
                })
            }
            soe_op::ACK1 => {
                if body.len() < 2 {
                    return Err(SoeError::Truncated {
                        expected: 4,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Ack1 {
                    seq: u16::from_be_bytes([body[0], body[1]]),
                })
            }
            soe_op::ACK_ALL1 => {
                if body.len() < 2 {
                    return Err(SoeError::Truncated {
                        expected: 4,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::AckAll1 {
                    seq: u16::from_be_bytes([body[0], body[1]]),
                })
            }
            soe_op::GROUP => {
                let mut cursor = 0;
                let mut messages = Vec::new();
                while cursor < body.len() {
                    let msg_len = read_soe_len(body, &mut cursor)?;
                    if cursor + msg_len > body.len() {
                        return Err(SoeError::Truncated {
                            expected: 2 + cursor + msg_len,
                            actual: bytes.len(),
                        });
                    }
                    messages.push(body[cursor..cursor + msg_len].to_vec());
                    cursor += msg_len;
                }
                Ok(Self::Group { messages })
            }
            soe_op::ORDERED => {
                if body.len() < 2 {
                    return Err(SoeError::Truncated {
                        expected: 4,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Ordered {
                    seq: u16::from_be_bytes([body[0], body[1]]),
                    payload: body[2..].to_vec(),
                })
            }
            soe_op::ORDERED2 => {
                if body.len() < 2 {
                    return Err(SoeError::Truncated {
                        expected: 4,
                        actual: bytes.len(),
                    });
                }
                Ok(Self::Ordered2 {
                    seq: u16::from_be_bytes([body[0], body[1]]),
                    payload: body[2..].to_vec(),
                })
            }
            soe_op::PORT_ALIVE => Ok(Self::PortAlive),
            other => Err(SoeError::UnsupportedOpcode(other)),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// SOE Session Codec (handshake -> zlib+flag -> chained XOR -> seeded CRC32)

/// Session-scoped SOE UDP v2 datagram codec.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoeSessionCodec {
    pub conn_id: u32,
    pub crc_seed: u32,
    pub crc_bytes: u8,
    pub encrypt_method: [u8; 2],
    pub max_packet_size: u32,
    pub compression_mode: CompressionMode,
}

impl SoeSessionCodec {
    /// Creates a standard SWG SOE UDP v2 session codec (`crc_bytes=2, enc0=zlib, enc1=XOR, max=496`).
    pub fn new(conn_id: u32, crc_seed: u32) -> Self {
        Self {
            conn_id,
            crc_seed,
            crc_bytes: DEFAULT_CRC_BYTES,
            encrypt_method: [ENCRYPT_ZLIB, ENCRYPT_XOR],
            max_packet_size: DEFAULT_MAX_PACKET_SIZE,
            compression_mode: CompressionMode::Auto,
        }
    }

    /// Creates a session codec from a negotiated `0x00 0x02` `Confirm` packet.
    pub fn from_confirm(packet: &SoePacket) -> Result<Self, SoeError> {
        match *packet {
            SoePacket::Confirm {
                conn_id,
                crc_seed,
                crc_bytes,
                encrypt_method,
                max_packet_size,
            } => {
                if crc_bytes != 0 && crc_bytes != 2 {
                    return Err(SoeError::UnsupportedCrcBytes(crc_bytes));
                }
                for method in encrypt_method {
                    if !matches!(method, ENCRYPT_NONE | ENCRYPT_ZLIB | ENCRYPT_XOR) {
                        return Err(SoeError::UnsupportedEncryptMethod(method));
                    }
                }
                Ok(Self {
                    conn_id,
                    crc_seed,
                    crc_bytes,
                    encrypt_method,
                    max_packet_size,
                    compression_mode: CompressionMode::Auto,
                })
            }
            _ => Err(SoeError::ExpectedConfirm),
        }
    }

    /// Sets the outbound compression policy.
    pub fn with_compression_mode(mut self, mode: CompressionMode) -> Self {
        self.compression_mode = mode;
        self
    }

    /// Returns the maximum payload bytes that fit inside a single `Fragment1` data chunk for this
    /// session's `max_packet_size` (worst-case uncompressed, accounting for opcode, seq, flag, CRC).
    pub fn max_fragment_chunk_len(&self) -> usize {
        let flag_overhead = if self.encrypt_method.contains(&ENCRYPT_ZLIB) {
            1
        } else {
            0
        };
        let overhead = 2 + 2 + flag_overhead + self.crc_bytes as usize;
        (self.max_packet_size as usize).saturating_sub(overhead)
    }

    /// Encodes an [`SoePacket`] into a ready-to-send UDP datagram.
    ///
    /// Handshake packets (`Connect`, `Confirm`) are emitted raw; all other packets pass through
    /// `enc0` -> `enc1` on the bytes after the 1- or 2-byte SOE header, followed by the seeded
    /// 2-byte big-endian CRC trailer.
    pub fn encode_datagram(&self, packet: &SoePacket) -> Result<Vec<u8>, SoeError> {
        let inner = packet.encode_inner()?;
        if packet.is_handshake() {
            return Ok(inner);
        }

        let header_len = if inner[0] == 0x00 { 2 } else { 1 };
        let header = &inner[..header_len];
        let mut body = inner[header_len..].to_vec();

        for method in self.encrypt_method {
            match method {
                ENCRYPT_NONE => {}
                ENCRYPT_ZLIB => {
                    body = compress_with_flag(&body, self.compression_mode)?;
                }
                ENCRYPT_XOR => {
                    xor_encrypt(&mut body, self.crc_seed);
                }
                other => return Err(SoeError::UnsupportedEncryptMethod(other)),
            }
        }

        let mut datagram = Vec::with_capacity(header.len() + body.len() + self.crc_bytes as usize);
        datagram.extend_from_slice(header);
        datagram.extend_from_slice(&body);

        match self.crc_bytes {
            0 => {}
            2 => {
                let trailer = soe_crc16_trailer(&datagram, self.crc_seed);
                datagram.extend_from_slice(&trailer);
            }
            other => return Err(SoeError::UnsupportedCrcBytes(other)),
        }

        if datagram.len() > self.max_packet_size as usize {
            return Err(SoeError::PacketTooLarge {
                actual: datagram.len(),
                max: self.max_packet_size as usize,
            });
        }
        Ok(datagram)
    }

    /// Decodes a received UDP datagram into an [`SoePacket`].
    pub fn decode_datagram(&self, datagram: &[u8]) -> Result<SoePacket, SoeError> {
        if datagram.len() >= 2
            && datagram[0] == 0x00
            && matches!(datagram[1], soe_op::CONNECT | soe_op::CONFIRM)
        {
            return SoePacket::decode_inner(datagram);
        }

        let crc_len = self.crc_bytes as usize;
        if datagram.len() < 1 + crc_len {
            return Err(SoeError::Truncated {
                expected: 1 + crc_len,
                actual: datagram.len(),
            });
        }

        let payload_without_crc = match self.crc_bytes {
            0 => datagram,
            2 => {
                let split = datagram.len() - 2;
                let expected =
                    u16::from_be_bytes(soe_crc16_trailer(&datagram[..split], self.crc_seed));
                let actual = u16::from_be_bytes([datagram[split], datagram[split + 1]]);
                if expected != actual {
                    return Err(SoeError::CrcMismatch { expected, actual });
                }
                &datagram[..split]
            }
            other => return Err(SoeError::UnsupportedCrcBytes(other)),
        };

        let header_len = if payload_without_crc[0] == 0x00 { 2 } else { 1 };
        if payload_without_crc.len() < header_len {
            return Err(SoeError::Truncated {
                expected: header_len,
                actual: payload_without_crc.len(),
            });
        }

        let header = &payload_without_crc[..header_len];
        let mut body = payload_without_crc[header_len..].to_vec();

        // Reverse encryption stages in reverse order (enc1 then enc0).
        for &method in self.encrypt_method.iter().rev() {
            match method {
                ENCRYPT_NONE => {}
                ENCRYPT_XOR => {
                    xor_decrypt(&mut body, self.crc_seed);
                }
                ENCRYPT_ZLIB => {
                    body = decompress_with_flag(&body)?;
                }
                other => return Err(SoeError::UnsupportedEncryptMethod(other)),
            }
        }

        let mut plain = Vec::with_capacity(header.len() + body.len());
        plain.extend_from_slice(header);
        plain.extend_from_slice(&body);
        SoePacket::decode_inner(&plain)
    }
}

// ---------------------------------------------------------------------------------------------
// Channel-1 Fragmentation & Reassembly

/// Splits `payload` into Channel-1 `0x00 0x0D` (`Fragment1`) packets starting at `start_seq`.
///
/// The first fragment prefixes the total payload length as `u32_be` per SOE `UdpLibrary` and
/// `BaseFragmentedPacket`. Returns the generated packets and the next unused sequence number.
pub fn fragment_payload(
    start_seq: u16,
    payload: &[u8],
    max_fragment_chunk: usize,
) -> Result<(Vec<SoePacket>, u16), SoeError> {
    if max_fragment_chunk <= 4 {
        return Err(SoeError::InvalidFragment(format!(
            "max_fragment_chunk must exceed 4 bytes for length prefix, got {max_fragment_chunk}"
        )));
    }
    if payload.len() > MAX_REASSEMBLED_BYTES {
        return Err(SoeError::InvalidFragment(format!(
            "payload length {} exceeds max fragmented size {MAX_REASSEMBLED_BYTES}",
            payload.len()
        )));
    }

    let total_len = payload.len() as u32;
    let first_data_len = payload.len().min(max_fragment_chunk - 4);
    let mut first_chunk = Vec::with_capacity(4 + first_data_len);
    first_chunk.extend_from_slice(&total_len.to_be_bytes());
    first_chunk.extend_from_slice(&payload[..first_data_len]);

    let mut seq = start_seq;
    let mut packets = vec![SoePacket::Fragment1 {
        seq,
        data: first_chunk,
    }];
    seq = seq.wrapping_add(1);

    let mut offset = first_data_len;
    while offset < payload.len() {
        let end = (offset + max_fragment_chunk).min(payload.len());
        packets.push(SoePacket::Fragment1 {
            seq,
            data: payload[offset..end].to_vec(),
        });
        seq = seq.wrapping_add(1);
        offset = end;
    }

    Ok((packets, seq))
}

/// Reassembles Channel-1 `0x00 0x0D` (`Fragment1`) packets into complete message payloads.
///
/// Fragments that arrive early wait until the ones before them have come. Everything buffered, the
/// message being built and the waiting fragments together, stays within
/// [`MAX_REASSEMBLED_BYTES`]. An error drops the buffered state.
#[derive(Clone, Debug, Default)]
pub struct FragmentReassembler {
    active: Option<InFlightFragment>,
    pending: BTreeMap<u16, Vec<u8>>,
    /// Total length of the `pending` fragments.
    pending_bytes: usize,
}

#[derive(Clone, Debug)]
struct InFlightFragment {
    expected_seq: u16,
    total_len: usize,
    buffer: Vec<u8>,
}

impl FragmentReassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a fragmented message is still missing fragments.
    pub fn in_progress(&self) -> bool {
        self.active.is_some()
    }

    /// Bytes held for the message being built and for fragments that arrived early.
    pub fn buffered_bytes(&self) -> usize {
        self.active.as_ref().map_or(0, |active| active.buffer.len()) + self.pending_bytes
    }

    /// Feeds one `Fragment1` packet (`seq`, `data`). Returns `Ok(Some(payload))` when the
    /// fragmented message completes, or `Ok(None)` while awaiting more fragments.
    pub fn push(&mut self, seq: u16, data: &[u8]) -> Result<Option<Vec<u8>>, SoeError> {
        let result = self.accept(seq, data);
        if result.is_err() {
            self.clear();
        }
        result
    }

    /// Checks that the unfragmented reliable packet `seq` may be delivered now.
    ///
    /// A sender finishes a fragmented message before it sends anything else on the channel, so a
    /// packet in between means the stream is corrupt.
    pub fn accept_unfragmented(&mut self, seq: u16) -> Result<(), SoeError> {
        if self.in_progress() {
            self.clear();
            return Err(SoeError::FragmentInterrupted { seq });
        }
        Ok(())
    }

    fn accept(&mut self, seq: u16, data: &[u8]) -> Result<Option<Vec<u8>>, SoeError> {
        let Some(active) = &self.active else {
            self.start(seq, data)?;
            return self.drain_ready();
        };
        let ahead = seq.wrapping_sub(active.expected_seq);
        if ahead == 0 {
            self.make_room(seq, data.len())?;
            if let Some(active) = &mut self.active {
                Self::append_chunk(active, data)?;
            }
            self.drain_ready()
        } else if ahead < 0x8000 {
            self.hold(seq, data)?;
            Ok(None)
        } else {
            // A repeat of a fragment that is already part of the message.
            Ok(None)
        }
    }

    fn start(&mut self, seq: u16, data: &[u8]) -> Result<(), SoeError> {
        let Some((prefix, initial)) = data.split_first_chunk::<4>() else {
            return Err(SoeError::InvalidFragment(
                "first fragment shorter than 4-byte total length prefix".into(),
            ));
        };
        let total_len = u32::from_be_bytes(*prefix) as usize;
        if total_len > MAX_REASSEMBLED_BYTES {
            return Err(SoeError::InvalidFragment(format!(
                "declared fragmented length {total_len} exceeds limit {MAX_REASSEMBLED_BYTES}"
            )));
        }
        self.make_room(seq, initial.len())?;
        // The buffer grows with the data that arrives, not with the length the peer declares.
        let mut active = InFlightFragment {
            expected_seq: seq,
            total_len,
            buffer: Vec::new(),
        };
        Self::append_chunk(&mut active, initial)?;
        self.active = Some(active);
        Ok(())
    }

    fn hold(&mut self, seq: u16, data: &[u8]) -> Result<(), SoeError> {
        self.make_room(seq, data.len())?;
        self.pending_bytes += data.len();
        self.pending.insert(seq, data.to_vec());
        Ok(())
    }

    /// Checks that `len` bytes of fragment `seq` fit beside everything buffered. They replace a copy
    /// of the fragment that is already waiting.
    fn make_room(&mut self, seq: u16, len: usize) -> Result<(), SoeError> {
        if let Some(replaced) = self.pending.remove(&seq) {
            self.pending_bytes -= replaced.len();
        }
        let total = self.buffered_bytes() + len;
        if total > MAX_REASSEMBLED_BYTES {
            return Err(SoeError::InvalidFragment(format!(
                "buffering {total} bytes of fragments exceeds limit {MAX_REASSEMBLED_BYTES}"
            )));
        }
        Ok(())
    }

    fn append_chunk(active: &mut InFlightFragment, data: &[u8]) -> Result<(), SoeError> {
        if active.buffer.len() + data.len() > active.total_len {
            return Err(SoeError::InvalidFragment(format!(
                "fragment overflow: have {} + {} > declared {}",
                active.buffer.len(),
                data.len(),
                active.total_len
            )));
        }
        active.buffer.extend_from_slice(data);
        active.expected_seq = active.expected_seq.wrapping_add(1);
        Ok(())
    }

    fn drain_ready(&mut self) -> Result<Option<Vec<u8>>, SoeError> {
        while let Some(active) = &mut self.active {
            if active.buffer.len() == active.total_len {
                return Ok(self.active.take().map(|active| active.buffer));
            }
            let Some(chunk) = self.pending.remove(&active.expected_seq) else {
                break;
            };
            self.pending_bytes -= chunk.len();
            Self::append_chunk(active, &chunk)?;
        }
        Ok(None)
    }

    /// Resets any partially reassembled fragment state.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Independent reference implementation matching `engine3/BaseProtocol.cpp`'s 0xEDB88320 table.
    fn reference_reflected_crc32(data: &[u8], crc_seed: u32) -> u32 {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                if (c & 1) != 0 {
                    c = (c >> 1) ^ 0xEDB8_8320;
                } else {
                    c >>= 1;
                }
            }
            *slot = c;
        }
        let mut crc = 0xFFFF_FFFFu32;
        for b in crc_seed.to_le_bytes().iter().chain(data.iter()) {
            crc = (crc >> 8) ^ table[((crc ^ u32::from(*b)) & 0xFF) as usize];
        }
        !crc
    }

    #[test]
    fn exact_known_swg_opcode_crcs() {
        assert_eq!(swg_op::LOGIN_CLIENT_ID, 0x4113_1F96);
        assert_eq!(swg_op::BASELINES_MESSAGE, 0x68A7_5F0C);
        assert_eq!(swg_op::DELTAS_MESSAGE, 0x1286_2153);
        assert_eq!(swg_op::OBJ_CONTROLLER_MESSAGE, 0x80CE_5E46);
        assert_eq!(swg_op::CMD_START_SCENE, 0x3AE6_DFAE);
        assert_eq!(swg_op::SCENE_CREATE_OBJECT_BY_CRC, 0xFE89_DDEA);
    }

    #[test]
    fn seeded_crc32_matches_reference_table() {
        let data = b"\x00\x09\x00\x01hello star wars galaxies";
        for seed in [0u32, 1, 0x1234_5678, 0xDEAD_BEEF, 0xFFFF_FFFF] {
            assert_eq!(soe_crc32(data, seed), reference_reflected_crc32(data, seed));
        }
    }

    #[test]
    fn xor_round_trip_all_tail_lengths() {
        let seed = 0xA5C3_19F7;
        for len in 0..=25 {
            let original: Vec<u8> = (0..len)
                .map(|i| (i as u8).wrapping_mul(37).wrapping_add(7))
                .collect();
            let mut buf = original.clone();
            xor_encrypt(&mut buf, seed);
            if len > 0 {
                assert_ne!(buf, original, "length {len} should be encrypted");
            }
            xor_decrypt(&mut buf, seed);
            assert_eq!(buf, original);
        }
    }
}
