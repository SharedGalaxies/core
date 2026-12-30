//! How a node tells the Platform who is in a room, and nobody else.

use std::fmt;

use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use sha2::{Digest, Sha256};

const BLOCK_BYTES: usize = 64;

/// The secret that one node shares with one Platform. Character IDs are public or easy to guess, so
/// without it a heartbeat would tell whoever reads one which of them are in the room.
#[derive(Clone, PartialEq, Eq)]
pub struct PresenceKey([u8; 32]);

impl PresenceKey {
    /// `bytes` must be random. Neither side may use them for anything else.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Reads what [`Self::encode`] wrote, with or without space around it.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = STANDARD.decode(text.trim()).ok()?;
        bytes.try_into().ok().map(Self)
    }

    /// Base64, for the key's file.
    pub fn encode(&self) -> String {
        STANDARD.encode(self.0)
    }

    /// Stands for one visitor in one room of one heartbeat. It is different in every heartbeat, so it
    /// does not follow a visitor around, and only who has the key can compare it with a character.
    pub fn mark(
        &self,
        boot_id: &str,
        seq: u64,
        space_id: &str,
        origin_galaxy_id: &str,
        canonical_character_id: &str,
    ) -> String {
        let mut message = b"sg-presence-v2".to_vec();
        message.extend(seq.to_be_bytes());
        for part in [boot_id, space_id, origin_galaxy_id, canonical_character_id] {
            // With its length in front, no part can pass for the end of another.
            message.extend((part.len() as u64).to_be_bytes());
            message.extend(part.as_bytes());
        }
        URL_SAFE_NO_PAD.encode(&hmac_sha256(&self.0, &message)[..12])
    }
}

impl fmt::Debug for PresenceKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PresenceKey(..)")
    }
}

/// HMAC-SHA256 (RFC 2104) for keys of up to one block, which are the only ones here.
fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let pad = |with: u8| {
        let mut block = [with; BLOCK_BYTES];
        for (byte, key) in block.iter_mut().zip(key) {
            *byte ^= key;
        }
        block
    };
    debug_assert!(key.len() <= BLOCK_BYTES);
    let inner = Sha256::new_with_prefix(pad(0x36)).chain_update(message);
    let outer = Sha256::new_with_prefix(pad(0x5c)).chain_update(inner.finalize());
    outer.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test cases 1, 2 and 3 of RFC 4231.
    #[test]
    fn the_mac_is_hmac_sha256() {
        for (key, message, expected) in [
            (
                &[0x0b; 20][..],
                &b"Hi There"[..],
                "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7",
            ),
            (
                b"Jefe",
                b"what do ya want for nothing?",
                "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843",
            ),
            (
                &[0xaa; 20],
                &[0xdd; 50],
                "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe",
            ),
        ] {
            let mac = hmac_sha256(key, message);
            let mac: String = mac.iter().map(|byte| format!("{byte:02x}")).collect();
            assert_eq!(mac, expected);
        }
    }

    #[test]
    fn a_key_is_read_from_its_file_and_not_shown() {
        let key = PresenceKey::from_bytes([7; 32]);
        assert_eq!(
            PresenceKey::parse(&format!(" {}\n", key.encode())),
            Some(key.clone())
        );
        for wrong in ["", "not a key", &STANDARD.encode([7; 31])] {
            assert_eq!(PresenceKey::parse(wrong), None, "{wrong}");
        }
        assert_eq!(format!("{key:?}"), "PresenceKey(..)");
    }
}
