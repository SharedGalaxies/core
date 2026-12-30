//! Signed records: `<prefix><base64url JSON>.<base64url signature>`.
//!
//! The Ed25519 signature covers the prefix and the encoded claims exactly as sent. No JSON has to be
//! canonicalised to check one, and the prefix keeps one kind of record from passing as another.

use std::collections::{BTreeMap, BTreeSet};

use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sg_modules::{
    AssetPackId, AssetPackRequirement, ManifestRefError, RequirementId, SignedManifestRef,
    SpaceRequirements,
};

use crate::hosting::{Catalogue, NodeSync};
use crate::{HistoryAttestation, HostedSpace, NodeHeartbeat};

pub trait SignedRecord: Serialize + DeserializeOwned {
    const PREFIX: &'static str;
}

impl SignedRecord for HistoryAttestation {
    const PREFIX: &'static str = "sgha1.";
}

impl SignedRecord for NodeHeartbeat {
    const PREFIX: &'static str = "sgnh1.";
}

impl SignedRecord for NodeSync {
    const PREFIX: &'static str = "sgns1.";
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignedError {
    #[error("the record is malformed")]
    Malformed,
    #[error("the record was altered or not signed by a trusted key")]
    Untrusted,
}

/// Why opening a [`NodeHeartbeat`] failed after separating authentication from post-authentication
/// payload and stream manifest validation.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HeartbeatOpenError {
    /// Framing, prefix, signature encoding, signature verification, or node/audience binding failed.
    #[error("the heartbeat is not signed by this node for this Platform")]
    Unauthenticated,
    /// Authentication succeeded, but the signed claims failed base64url or JSON schema decoding.
    #[error("the heartbeat payload is invalid: {0}")]
    InvalidPayload(String),
    /// Authentication succeeded, but a stream manifest reference failed URL or signature validation.
    #[error("invalid stream manifest reference in heartbeat: {0}")]
    InvalidManifest(#[from] ManifestRefError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Opened<T> {
    pub record: T,
    /// Which of the trusted keys signed it.
    pub key: VerifyingKey,
}

/// Signs `record`.
pub fn seal<T: SignedRecord>(key: &SigningKey, record: &T) -> String {
    let claims = serde_json::to_vec(record).expect("records hold only what JSON can express");
    let signed = format!("{}{}", T::PREFIX, URL_SAFE_NO_PAD.encode(claims));
    let signature = key.sign(signed.as_bytes());
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

fn verify_signed_claims<'a>(
    text: &'a str,
    prefix: &str,
    trusted: &[VerifyingKey],
) -> Result<(&'a str, VerifyingKey), SignedError> {
    let (signed, signature) = text.rsplit_once('.').ok_or(SignedError::Malformed)?;
    let claims = signed.strip_prefix(prefix).ok_or(SignedError::Malformed)?;
    let signature = URL_SAFE_NO_PAD
        .decode(signature)
        .ok()
        .and_then(|bytes| Signature::from_slice(&bytes).ok())
        .ok_or(SignedError::Malformed)?;
    let key = trusted
        .iter()
        .find(|key| key.verify_strict(signed.as_bytes(), &signature).is_ok())
        .ok_or(SignedError::Untrusted)?;
    Ok((claims, *key))
}

/// Reads a record that one of the `trusted` keys signed. Claims are not looked at before that.
pub fn open<T: SignedRecord>(
    text: &str,
    trusted: &[VerifyingKey],
) -> Result<Opened<T>, SignedError> {
    let (claims, key) = verify_signed_claims(text, T::PREFIX, trusted)?;
    let record = URL_SAFE_NO_PAD
        .decode(claims)
        .ok()
        .and_then(|json| serde_json::from_slice(&json).ok())
        .ok_or(SignedError::Malformed)?;
    Ok(Opened { record, key })
}

/// Verifies a sealed [`NodeHeartbeat`] for `expected_node_id` and `expected_audience`, keeping
/// authentication failures distinct from post-authentication payload/manifest parse errors.
///
/// When `allow_loopback_http_manifests` is `false`, stream manifest URLs must be `https://`.
/// When `true`, loopback `http://` URLs (`127.0.0.1`, `[::1]`, `localhost`) are validated via
/// [`SignedManifestRef::new_loopback_http`]; non-loopback `http://` remains rejected.
pub fn open_heartbeat(
    text: &str,
    trusted: &[VerifyingKey],
    expected_node_id: &str,
    expected_audience: &str,
    allow_loopback_http_manifests: bool,
) -> Result<Opened<NodeHeartbeat>, HeartbeatOpenError> {
    let (claims, key) = verify_signed_claims(text, NodeHeartbeat::PREFIX, trusted)
        .map_err(|_| HeartbeatOpenError::Unauthenticated)?;
    let json = URL_SAFE_NO_PAD
        .decode(claims)
        .map_err(|err| HeartbeatOpenError::InvalidPayload(err.to_string()))?;
    let raw: RawNodeHeartbeat = serde_json::from_slice(&json)
        .map_err(|err| HeartbeatOpenError::InvalidPayload(err.to_string()))?;
    if raw.node_id != expected_node_id || raw.audience != expected_audience {
        return Err(HeartbeatOpenError::Unauthenticated);
    }
    let record = raw.into_heartbeat(allow_loopback_http_manifests)?;
    Ok(Opened { record, key })
}

#[derive(Deserialize)]
struct RawNodeHeartbeat {
    node_id: String,
    audience: String,
    boot_id: String,
    seq: u64,
    sent_at_unix: u64,
    spaces: Vec<RawHostedSpace>,
}

#[derive(Deserialize)]
struct RawHostedSpace {
    space_id: String,
    scene_id: String,
    visitors: u32,
    max_visitors: u32,
    galaxies: BTreeSet<String>,
    requirements: RawSpaceRequirements,
    #[serde(default)]
    present: BTreeSet<String>,
}

#[derive(Deserialize)]
struct RawSpaceRequirements {
    requires: BTreeSet<RequirementId>,
    #[serde(default)]
    asset_packs: Vec<RawAssetPackRequirement>,
    #[serde(default)]
    optional: BTreeMap<RequirementId, BTreeSet<RequirementId>>,
    #[serde(default)]
    spectators: Option<BTreeSet<RequirementId>>,
}

#[derive(Deserialize)]
struct RawAssetPackRequirement {
    id: AssetPackId,
    #[serde(default)]
    stream_manifest: Option<RawManifestRef>,
    #[serde(default)]
    catalog_hash: Option<String>,
}

#[derive(Deserialize)]
struct RawManifestRef {
    url: String,
    signature: String,
    #[serde(default)]
    origin_galaxy_id: Option<String>,
}

/// Verifies a sealed [`NodeSync`] for `expected_node_id` and `expected_audience`, by the same rules as
/// [`open_heartbeat`].
pub fn open_node_sync(
    text: &str,
    trusted: &[VerifyingKey],
    expected_node_id: &str,
    expected_audience: &str,
    allow_loopback_http_manifests: bool,
) -> Result<NodeSync, HeartbeatOpenError> {
    let (claims, _) = verify_signed_claims(text, NodeSync::PREFIX, trusted)
        .map_err(|_| HeartbeatOpenError::Unauthenticated)?;
    let invalid = |reason: String| HeartbeatOpenError::InvalidPayload(reason);
    let json = URL_SAFE_NO_PAD.decode(claims);
    let json = json.map_err(|error| invalid(error.to_string()))?;
    let raw: NodeSync<RawAssetPackRequirement> =
        serde_json::from_slice(&json).map_err(|error| invalid(error.to_string()))?;
    if raw.node_id != expected_node_id || raw.audience != expected_audience {
        return Err(HeartbeatOpenError::Unauthenticated);
    }
    let checked = |raw: Catalogue<RawAssetPackRequirement>| {
        let packs = raw.asset_packs.into_iter();
        let packs = packs.map(|pack| pack.checked(allow_loopback_http_manifests));
        Ok::<_, ManifestRefError>(Catalogue {
            asset_packs: packs.collect::<Result<_, _>>()?,
            scenes: raw.scenes,
            modules: raw.modules,
            max_spaces: raw.max_spaces,
            sleep_after_secs: raw.sleep_after_secs,
        })
    };
    Ok(NodeSync {
        catalogue: raw.catalogue.map(checked).transpose()?,
        node_id: raw.node_id,
        audience: raw.audience,
        boot_id: raw.boot_id,
        seq: raw.seq,
        sent_at_unix: raw.sent_at_unix,
        spaces: raw.spaces,
    })
}

impl RawAssetPackRequirement {
    fn checked(self, allow_loopback_http: bool) -> Result<AssetPackRequirement, ManifestRefError> {
        let manifest = self.stream_manifest.map(|raw| {
            let manifest = if allow_loopback_http {
                SignedManifestRef::new_loopback_http(raw.url, raw.signature)?
            } else {
                SignedManifestRef::new(raw.url, raw.signature)?
            };
            Ok(match raw.origin_galaxy_id {
                Some(origin) => manifest.with_origin_galaxy_id(origin),
                None => manifest,
            })
        });
        Ok(AssetPackRequirement {
            id: self.id,
            stream_manifest: manifest.transpose()?,
            catalog_hash: self.catalog_hash,
        })
    }
}

impl RawSpaceRequirements {
    fn checked(self, allow_loopback_http: bool) -> Result<SpaceRequirements, ManifestRefError> {
        let asset_packs = self.asset_packs.into_iter();
        let asset_packs = asset_packs.map(|pack| pack.checked(allow_loopback_http));
        Ok(SpaceRequirements {
            requires: self.requires,
            asset_packs: asset_packs.collect::<Result<_, _>>()?,
            optional: self.optional,
            spectators: self.spectators,
        })
    }
}

/// Reads requirements that came with a heartbeat and were kept as JSON, by the same rules as
/// [`open_heartbeat`]. `None` if they do not hold any more.
pub fn read_requirements(
    json: &str,
    allow_loopback_http_manifests: bool,
) -> Option<SpaceRequirements> {
    let raw: RawSpaceRequirements = serde_json::from_str(json).ok()?;
    raw.checked(allow_loopback_http_manifests).ok()
}

impl RawNodeHeartbeat {
    fn into_heartbeat(
        self,
        allow_loopback_http_manifests: bool,
    ) -> Result<NodeHeartbeat, ManifestRefError> {
        let spaces = self.spaces.into_iter().map(|space| {
            Ok(HostedSpace {
                space_id: space.space_id,
                scene_id: space.scene_id,
                visitors: space.visitors,
                max_visitors: space.max_visitors,
                galaxies: space.galaxies,
                requirements: space.requirements.checked(allow_loopback_http_manifests)?,
                present: space.present,
            })
        });
        Ok(NodeHeartbeat {
            node_id: self.node_id,
            audience: self.audience,
            boot_id: self.boot_id,
            seq: self.seq,
            sent_at_unix: self.sent_at_unix,
            spaces: spaces.collect::<Result<_, _>>()?,
        })
    }
}

/// A public key as configuration files and proofs carry it: standard base64.
pub fn encode_public_key(key: &VerifyingKey) -> String {
    STANDARD.encode(key.as_bytes())
}

/// Reads a public key from standard or URL-safe base64, with or without padding.
pub fn parse_public_key(text: &str) -> Option<VerifyingKey> {
    VerifyingKey::from_bytes(&parse_key_bytes(text)?).ok()
}

/// Reads a private key from standard or URL-safe base64, with or without padding.
pub fn parse_signing_key(text: &str) -> Option<SigningKey> {
    parse_key_bytes(text).map(|seed| SigningKey::from_bytes(&seed))
}

fn parse_key_bytes(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
        .iter()
        .find_map(|engine| engine.decode(text).ok())?
        .try_into()
        .ok()
}
