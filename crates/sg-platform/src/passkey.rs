//! Passkeys: the parts of Web Authentication Level 3 that a site needs which asks for no attestation
//! and always wants the device to check its user.
//!
//! `ring` and `ed25519-dalek` check the signatures. The one CBOR structure that has to be read is the
//! public key (RFC 9052), for which the few types in it are enough.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ring::signature::{
    RsaPublicKeyComponents, UnparsedPublicKey, ECDSA_P256_SHA256_ASN1, RSA_PKCS1_2048_8192_SHA256,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// COSE algorithms, the preferred one first. Windows needs the last one.
pub const ALGORITHMS: [i64; 3] = [ES256, EDDSA, RS256];
const ES256: i64 = -7;
const EDDSA: i64 = -8;
const RS256: i64 = -257;

/// Longest credential ID that the standard allows.
const MAX_ID_BYTES: usize = 1023;
/// The hash of the site's ID, a byte of flags and a counter.
const HEADER_BYTES: usize = 37;
const USER_PRESENT: u8 = 0x01;
const USER_VERIFIED: u8 = 0x04;
const CAN_BE_COPIED: u8 = 0x08;
const IS_COPIED: u8 = 0x10;
const HAS_CREDENTIAL: u8 = 0x40;

/// The answer is not a valid proof. Why is nothing its sender needs to know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalid;

/// Which site a passkey is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    /// The host, to which browsers tie a passkey.
    pub id: String,
    /// What the browser says it was on.
    pub origin: String,
}

impl Site {
    /// `None` if browsers make no passkeys there, which need a domain name.
    pub fn of(public_url: &str) -> Option<Self> {
        let url = reqwest::Url::parse(public_url).ok()?;
        url.domain().map(|domain| Self {
            id: domain.to_owned(),
            origin: public_url.to_owned(),
        })
    }
}

/// A new passkey, as the browser sends it. Everything is Base64url without padding.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    pub client_data: String,
    pub authenticator_data: String,
}

/// A signature by a passkey, as the browser sends it.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Assertion {
    pub credential_id: String,
    pub client_data: String,
    pub authenticator_data: String,
    pub signature: String,
    /// The user ID that the passkey was made with.
    pub user_handle: String,
}

/// What is stored of a passkey.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Credential {
    key: Key,
    user_id: String,
    /// 0 for one that does not count, as those do that are on several devices.
    count: u32,
}

/// All numbers are Base64url.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "alg")]
enum Key {
    Es256 { x: String, y: String },
    EdDsa { x: String },
    Rs256 { n: String, e: String },
}

#[derive(Deserialize)]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default, rename = "crossOrigin")]
    cross_origin: bool,
}

fn decode(text: &str) -> Result<Vec<u8>, Invalid> {
    URL_SAFE_NO_PAD.decode(text).map_err(|_| Invalid)
}

/// The challenge that an answer is to, before anything about it is checked.
pub fn challenge_of(client_data: &str) -> Result<String, Invalid> {
    let data: ClientData = serde_json::from_slice(&decode(client_data)?).map_err(|_| Invalid)?;
    Ok(data.challenge)
}

/// Checks a new passkey that was asked for with `user_id`. Returns its ID and what to store of it.
pub fn register(
    answer: &Registration,
    site: &Site,
    challenge: &str,
    user_id: &str,
) -> Result<(String, String), Invalid> {
    check_client_data(&answer.client_data, "webauthn.create", site, challenge)?;
    let data = decode(&answer.authenticator_data)?;
    let (flags, count) = check_header(&data, site)?;
    if flags & HAS_CREDENTIAL == 0 {
        return Err(Invalid);
    }
    // 16 bytes say which make the device is, which is nobody's business here.
    let mut rest = Reader(&data[HEADER_BYTES..]);
    rest.take(16)?;
    let length = usize::from(u16::from_be_bytes([rest.byte()?, rest.byte()?]));
    if !(1..=MAX_ID_BYTES).contains(&length) {
        return Err(Invalid);
    }
    let id = rest.take(length)?;
    let key = rest.key()?;
    let credential = Credential {
        key,
        user_id: user_id.to_owned(),
        count,
    };
    let credential = serde_json::to_string(&credential).map_err(|_| Invalid)?;
    Ok((URL_SAFE_NO_PAD.encode(id), credential))
}

/// Checks a signature against what was stored. Returns what to store from now on.
pub fn verify(
    answer: &Assertion,
    site: &Site,
    challenge: &str,
    stored: &str,
) -> Result<String, Invalid> {
    let client_data = check_client_data(&answer.client_data, "webauthn.get", site, challenge)?;
    let data = decode(&answer.authenticator_data)?;
    let (_, count) = check_header(&data, site)?;
    let mut credential: Credential = serde_json::from_str(stored).map_err(|_| Invalid)?;
    // The browser chose the passkey without being told whose it wants.
    if answer.user_handle != credential.user_id {
        return Err(Invalid);
    }
    let mut signed = data;
    signed.extend(Sha256::digest(client_data));
    credential.key.check(&signed, &decode(&answer.signature)?)?;
    // A device that counts never goes back, unless there are two of what there should be one of.
    if (count > 0 || credential.count > 0) && count <= credential.count {
        return Err(Invalid);
    }
    credential.count = count;
    serde_json::to_string(&credential).map_err(|_| Invalid)
}

fn check_client_data(
    encoded: &str,
    kind: &str,
    site: &Site,
    challenge: &str,
) -> Result<Vec<u8>, Invalid> {
    let bytes = decode(encoded)?;
    let data: ClientData = serde_json::from_slice(&bytes).map_err(|_| Invalid)?;
    let fits = data.kind == kind
        && data.challenge == challenge
        && data.origin == site.origin
        && !data.cross_origin;
    fits.then_some(bytes).ok_or(Invalid)
}

fn check_header(data: &[u8], site: &Site) -> Result<(u8, u32), Invalid> {
    let header = data.get(..HEADER_BYTES).ok_or(Invalid)?;
    let flags = header[32];
    let wanted = USER_PRESENT | USER_VERIFIED;
    let is_odd = flags & (CAN_BE_COPIED | IS_COPIED) == IS_COPIED;
    if header[..32] != Sha256::digest(&site.id)[..] || flags & wanted != wanted || is_odd {
        return Err(Invalid);
    }
    let count = header[33..].try_into().map_err(|_| Invalid)?;
    Ok((flags, u32::from_be_bytes(count)))
}

impl Key {
    fn check(&self, signed: &[u8], signature: &[u8]) -> Result<(), Invalid> {
        match self {
            Self::Es256 { x, y } => {
                let point = [&[4][..], &decode(x)?, &decode(y)?].concat();
                UnparsedPublicKey::new(&ECDSA_P256_SHA256_ASN1, point)
                    .verify(signed, signature)
                    .map_err(|_| Invalid)
            }
            Self::EdDsa { x } => {
                let key = decode(x)?.try_into().map_err(|_| Invalid)?;
                let key = ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| Invalid)?;
                let signature =
                    ed25519_dalek::Signature::from_slice(signature).map_err(|_| Invalid)?;
                key.verify_strict(signed, &signature).map_err(|_| Invalid)
            }
            Self::Rs256 { n, e } => RsaPublicKeyComponents {
                n: decode(n)?,
                e: decode(e)?,
            }
            .verify(&RSA_PKCS1_2048_8192_SHA256, signed, signature)
            .map_err(|_| Invalid),
        }
    }
}

struct Reader<'a>(&'a [u8]);

enum Item<'a> {
    Number(i64),
    Bytes(&'a [u8]),
}

impl<'a> Reader<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], Invalid> {
        let (taken, rest) = self.0.split_at_checked(length).ok_or(Invalid)?;
        self.0 = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, Invalid> {
        Ok(self.take(1)?[0])
    }

    /// The type of a CBOR item and its value or length.
    fn head(&mut self) -> Result<(u8, usize), Invalid> {
        let first = self.byte()?;
        let value = match first & 0x1f {
            value @ 0..=23 => usize::from(value),
            24 => usize::from(self.byte()?),
            25 => usize::from(u16::from_be_bytes([self.byte()?, self.byte()?])),
            _ => return Err(Invalid),
        };
        Ok((first >> 5, value))
    }

    fn item(&mut self) -> Result<Item<'a>, Invalid> {
        match self.head()? {
            (0, value) => Ok(Item::Number(value as i64)),
            (1, value) => Ok(Item::Number(-1 - value as i64)),
            (2, length) => Ok(Item::Bytes(self.take(length)?)),
            _ => Err(Invalid),
        }
    }

    /// A `COSE_Key`. What follows it are extensions that nobody asked for.
    fn key(&mut self) -> Result<Key, Invalid> {
        let (5, pairs @ 0..=8) = self.head()? else {
            return Err(Invalid);
        };
        let mut numbers = [None; 3]; // 1: the type, 3: the algorithm, -1: the curve
        let mut parts: [Option<&[u8]>; 3] = [None; 3]; // -1, -2 and -3
        for _ in 0..pairs {
            let Item::Number(label) = self.item()? else {
                return Err(Invalid);
            };
            match (label, self.item()?) {
                (1, Item::Number(value)) => numbers[0] = Some(value),
                (3, Item::Number(value)) => numbers[1] = Some(value),
                (-1, Item::Number(value)) => numbers[2] = Some(value),
                (label @ -3..=-1, Item::Bytes(bytes)) => {
                    parts[(-1 - label) as usize] = Some(bytes);
                }
                _ => return Err(Invalid),
            }
        }
        let text = |bytes: &[u8]| URL_SAFE_NO_PAD.encode(bytes);
        match (numbers, parts) {
            ([Some(2), Some(ES256), Some(1)], [None, Some(x), Some(y)])
                if x.len() == 32 && y.len() == 32 =>
            {
                Ok(Key::Es256 {
                    x: text(x),
                    y: text(y),
                })
            }
            ([Some(1), Some(EDDSA), Some(6)], [None, Some(x), None]) if x.len() == 32 => {
                Ok(Key::EdDsa { x: text(x) })
            }
            ([Some(3), Some(RS256), None], [Some(n), Some(e), None])
                if (256..=1024).contains(&n.len()) && (1..=8).contains(&e.len()) =>
            {
                Ok(Key::Rs256 {
                    n: text(n),
                    e: text(e),
                })
            }
            _ => Err(Invalid),
        }
    }
}
