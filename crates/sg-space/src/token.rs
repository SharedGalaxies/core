//! Signed proof that a character may enter a Shared Space, and that an Origin Adapter speaks for its
//! Origin Galaxy.
//!
//! Unrestricted legacy tokens use v1 prefixes (`sgvt1.<claims>.<signature>` for visits and
//! `sg-adapter-v1:<claims>.<signature>` for adapters). Any token carrying `node_audience` or
//! `admission_id` is signed under a distinct v2 prefix and signing domain
//! (`sgvt2.<claims>.<signature>` / `sg-adapter-v2:<claims>.<signature>`) so legacy v1 verifiers
//! cannot accept audience-bound or single-use credentials without enforcing those claims.
//!
//! Verifiers support both **origin-scoped issuer bindings** (`allow_issuer_for_origin`), so a
//! compromised key for Galaxy A can never mint tokens for Galaxy B, and **global issuers**
//! (`allow_global_issuer` / `new`) for single-platform or local dev setups.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::sync::{Arc, Mutex, PoisonError};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const VISIT_PREFIX_V1: &str = "sgvt1.";
const VISIT_PREFIX_V2: &str = "sgvt2.";
const ADAPTER_PREFIX_V1: &str = "sg-adapter-v1:";
const ADAPTER_PREFIX_V2: &str = "sg-adapter-v2:";

/// Maximum allowed byte length of a single-use `admission_id` claim.
pub const MAX_ADMISSION_ID_LEN: usize = 128;

/// Default maximum number of live single-use `admission_id` entries retained in memory globally.
pub const DEFAULT_MAX_REPLAY_ENTRIES: usize = 65_536;

/// Default maximum number of live single-use `admission_id` entries retained per Origin Galaxy.
pub const DEFAULT_MAX_REPLAY_ENTRIES_PER_ORIGIN: usize = 4_096;

/// Default maximum remaining lifetime (in seconds) allowed for a single-use visit token.
pub const DEFAULT_MAX_REPLAY_TTL_SECS: u64 = 86_400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokenVersion {
    V1,
    V2,
}

/// What a visit token asserts. Times are seconds since the Unix epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisitTokenClaims {
    pub origin_galaxy_id: String,
    pub canonical_character_id: String,
    pub space_id: String,
    /// Informational; only `expires_at_unix` limits when the token can be used.
    pub issued_at_unix: u64,
    /// The first second at which the token no longer grants entry. A visit may outlast its token.
    pub expires_at_unix: u64,
    /// Optional Shared Core node audience binding (`aud`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_audience: Option<String>,
    /// Optional single-use admission identifier (`jti`) rejected on replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_id: Option<String>,
}

/// What an adapter token asserts. Times are seconds since the Unix epoch.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterTokenClaims {
    /// The Origin Galaxy the holder may connect as.
    pub origin_galaxy_id: String,
    /// Informational; only `expires_at_unix` limits when the token can be used.
    pub issued_at_unix: u64,
    /// The first second at which the token no longer opens a connection. A connection may outlast
    /// its token.
    pub expires_at_unix: u64,
    /// Optional Shared Core node audience binding (`aud`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_audience: Option<String>,
}

/// Why a token is not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TokenError {
    #[error("the token is malformed")]
    Malformed,
    #[error("the token was altered or not signed by a trusted issuer")]
    Untrusted,
    #[error("the token issuer is not authorized to vouch for this Origin Galaxy")]
    IssuerNotAuthorizedForOrigin,
    #[error("the token has expired")]
    Expired,
    #[error("the token was issued to another Origin Galaxy")]
    WrongOriginGalaxy,
    #[error("the token is for another Shared Space")]
    WrongSpace,
    #[error("the token is bound to another Shared Core node audience")]
    WrongAudience,
    #[error("the single-use visit token has already been redeemed")]
    Replayed,
    #[error("the single-use visit token replay cache is full")]
    ReplayCacheFull,
    #[error("the single-use visit token lifetime exceeds the maximum allowed")]
    LifetimeTooLong,
}

/// Issues visit tokens from a local key, standing in for the Platform.
pub struct StubTokenIssuer {
    key: SigningKey,
}

impl StubTokenIssuer {
    pub fn new(key: SigningKey) -> Self {
        Self { key }
    }

    /// Uses a 32-byte Ed25519 secret key.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self::new(SigningKey::from_bytes(&seed))
    }

    /// The public key a [`VisitTokenVerifier`] must trust to accept this issuer's tokens.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    /// Validates and signs `claims`, rejecting empty or oversized `admission_id` values.
    pub fn try_issue(&self, claims: &VisitTokenClaims) -> Result<String, TokenError> {
        if claims
            .admission_id
            .as_deref()
            .is_some_and(|id| id.is_empty() || id.len() > MAX_ADMISSION_ID_LEN)
        {
            return Err(TokenError::Malformed);
        }
        let prefix = if claims.node_audience.is_some() || claims.admission_id.is_some() {
            VISIT_PREFIX_V2
        } else {
            VISIT_PREFIX_V1
        };
        Ok(sign(&self.key, prefix, claims))
    }

    /// Signs `claims`.
    ///
    /// # Panics
    ///
    /// Panics if `claims.admission_id` is empty or exceeds [`MAX_ADMISSION_ID_LEN`] bytes; use
    /// [`Self::try_issue`] for fallible signing.
    pub fn issue(&self, claims: &VisitTokenClaims) -> String {
        self.try_issue(claims)
            .expect("visit token admission_id must be non-empty and within MAX_ADMISSION_ID_LEN")
    }
}

/// Issues adapter tokens from a local key.
pub struct AdapterTokenIssuer {
    key: SigningKey,
}

impl AdapterTokenIssuer {
    pub fn new(key: SigningKey) -> Self {
        Self { key }
    }

    /// Uses a 32-byte Ed25519 secret key.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self::new(SigningKey::from_bytes(&seed))
    }

    /// The public key an [`AdapterTokenVerifier`] must trust to accept this issuer's tokens.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    pub fn issue(&self, claims: &AdapterTokenClaims) -> String {
        let prefix = if claims.node_audience.is_some() {
            ADAPTER_PREFIX_V2
        } else {
            ADAPTER_PREFIX_V1
        };
        sign(&self.key, prefix, claims)
    }
}

/// Shared issuer trust and audience configuration used by both [`VisitTokenVerifier`] and
/// [`AdapterTokenVerifier`].
#[derive(Clone, Debug, Default)]
pub struct TrustStore {
    global: Vec<VerifyingKey>,
    by_origin: BTreeMap<String, Vec<VerifyingKey>>,
    node_audience: Option<String>,
}

impl TrustStore {
    /// Creates a trust store where every key in `trusted` is a global issuer.
    pub fn new(trusted: impl IntoIterator<Item = VerifyingKey>) -> Self {
        let mut store = Self::empty();
        for key in trusted {
            store.allow_global_issuer(key);
        }
        store
    }

    /// Creates a trust store with no trusted issuers yet.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Trusts `key` to issue tokens for any Origin Galaxy.
    pub fn allow_global_issuer(&mut self, key: VerifyingKey) -> &mut Self {
        if !self.global.contains(&key) {
            self.global.push(key);
        }
        self
    }

    /// Builder form of [`Self::allow_global_issuer`].
    pub fn with_global_issuer(mut self, key: VerifyingKey) -> Self {
        self.allow_global_issuer(key);
        self
    }

    /// Trusts `key` to issue tokens exclusively for `origin_galaxy_id`.
    pub fn allow_issuer_for_origin(
        &mut self,
        key: VerifyingKey,
        origin_galaxy_id: impl Into<String>,
    ) -> &mut Self {
        let keys = self.by_origin.entry(origin_galaxy_id.into()).or_default();
        if !keys.contains(&key) {
            keys.push(key);
        }
        self
    }

    /// Builder form of [`Self::allow_issuer_for_origin`].
    pub fn with_issuer_for_origin(
        mut self,
        key: VerifyingKey,
        origin_galaxy_id: impl Into<String>,
    ) -> Self {
        self.allow_issuer_for_origin(key, origin_galaxy_id);
        self
    }

    /// Requires verified tokens to carry matching `node_audience`.
    pub fn set_node_audience(&mut self, audience: impl Into<String>) -> &mut Self {
        let audience = audience.into();
        self.node_audience = (!audience.is_empty()).then_some(audience);
        self
    }

    /// Builder form of [`Self::set_node_audience`].
    pub fn with_node_audience(mut self, audience: impl Into<String>) -> Self {
        self.set_node_audience(audience);
        self
    }

    fn check_audience(&self, claimed: Option<&str>) -> Result<(), TokenError> {
        let claimed = claimed.filter(|aud| !aud.is_empty());
        match (self.node_audience.as_deref(), claimed) {
            (Some(expected), Some(actual)) if expected == actual => Ok(()),
            (Some(_), _) => Err(TokenError::WrongAudience),
            (None, Some(_)) => Err(TokenError::WrongAudience),
            (None, None) => Ok(()),
        }
    }

    fn open<C: DeserializeOwned>(
        &self,
        v1_prefix: &str,
        v2_prefix: &str,
        origin_galaxy_id: &str,
        token: &str,
    ) -> Result<(TokenVersion, C), TokenError> {
        let (signed, signature) = token.rsplit_once('.').ok_or(TokenError::Malformed)?;
        let (version, encoded_claims) = if let Some(rest) = signed.strip_prefix(v2_prefix) {
            (TokenVersion::V2, rest)
        } else if let Some(rest) = signed.strip_prefix(v1_prefix) {
            (TokenVersion::V1, rest)
        } else {
            return Err(TokenError::Malformed);
        };
        let claims = URL_SAFE_NO_PAD
            .decode(encoded_claims)
            .map_err(|_| TokenError::Malformed)?;
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .ok()
            .and_then(|signature| Signature::from_slice(&signature).ok())
            .ok_or(TokenError::Malformed)?;

        let authorized_keys = self
            .global
            .iter()
            .chain(self.by_origin.get(origin_galaxy_id).into_iter().flatten());
        let verified_for_origin = authorized_keys
            .into_iter()
            .any(|key| key.verify_strict(signed.as_bytes(), &signature).is_ok());

        if !verified_for_origin {
            let verified_elsewhere = self
                .by_origin
                .iter()
                .filter(|(origin, _)| origin.as_str() != origin_galaxy_id)
                .flat_map(|(_, keys)| keys.iter())
                .any(|key| key.verify_strict(signed.as_bytes(), &signature).is_ok());
            return Err(if verified_elsewhere {
                TokenError::IssuerNotAuthorizedForOrigin
            } else {
                TokenError::Untrusted
            });
        }
        let parsed = serde_json::from_slice(&claims).map_err(|_| TokenError::Malformed)?;
        Ok((version, parsed))
    }
}

macro_rules! delegate_trust_store {
    ($verifier:ident) => {
        impl $verifier {
            /// Creates a verifier where every key in `trusted` is a global issuer (dev/single-platform).
            pub fn new(trusted: impl IntoIterator<Item = VerifyingKey>) -> Self {
                Self::from_trust_store(TrustStore::new(trusted))
            }

            /// Creates a verifier with no trusted issuers yet.
            pub fn empty() -> Self {
                Self::from_trust_store(TrustStore::empty())
            }

            /// Trusts `key` to issue tokens for any Origin Galaxy.
            pub fn allow_global_issuer(&mut self, key: VerifyingKey) -> &mut Self {
                self.trust.allow_global_issuer(key);
                self
            }

            /// Builder form of [`Self::allow_global_issuer`].
            pub fn with_global_issuer(mut self, key: VerifyingKey) -> Self {
                self.allow_global_issuer(key);
                self
            }

            /// Trusts `key` to issue tokens exclusively for `origin_galaxy_id`.
            pub fn allow_issuer_for_origin(
                &mut self,
                key: VerifyingKey,
                origin_galaxy_id: impl Into<String>,
            ) -> &mut Self {
                self.trust.allow_issuer_for_origin(key, origin_galaxy_id);
                self
            }

            /// Builder form of [`Self::allow_issuer_for_origin`].
            pub fn with_issuer_for_origin(
                mut self,
                key: VerifyingKey,
                origin_galaxy_id: impl Into<String>,
            ) -> Self {
                self.allow_issuer_for_origin(key, origin_galaxy_id);
                self
            }

            /// Requires verified tokens to carry matching `node_audience`.
            pub fn set_node_audience(&mut self, audience: impl Into<String>) -> &mut Self {
                self.trust.set_node_audience(audience);
                self
            }

            /// Builder form of [`Self::set_node_audience`].
            pub fn with_node_audience(mut self, audience: impl Into<String>) -> Self {
                self.set_node_audience(audience);
                self
            }
        }
    };
}

type ReplayKey = [u8; 32];
type OriginKey = [u8; 32];

fn replay_key(origin_galaxy_id: &str, admission_id: &str) -> ReplayKey {
    let mut hasher = Sha256::new();
    hasher.update((origin_galaxy_id.len() as u64).to_le_bytes());
    hasher.update(origin_galaxy_id.as_bytes());
    hasher.update([0u8]);
    hasher.update((admission_id.len() as u64).to_le_bytes());
    hasher.update(admission_id.as_bytes());
    hasher.finalize().into()
}

fn origin_key(origin_galaxy_id: &str) -> OriginKey {
    Sha256::digest(origin_galaxy_id.as_bytes()).into()
}

#[derive(Clone, Copy, Debug)]
struct ReplayEntry {
    expires_at_unix: u64,
    origin: OriginKey,
}

/// Bounded, origin-namespaced replay cache with per-origin quotas and amortized O(log N) expiry
/// pruning over compact fixed-size SHA-256 keys.
#[derive(Debug, Default)]
struct ReplayCache {
    /// Active redeemed `SHA-256(origin, admission_id)` entries mapped to their expiry and origin.
    entries: HashMap<ReplayKey, ReplayEntry>,
    /// Active entry count per Origin Galaxy so one origin cannot exhaust capacity for others.
    per_origin_counts: HashMap<OriginKey, usize>,
    /// Min-heap of `(expires_at_unix, key)` for amortized O(log N) expiration pruning.
    expirations: BinaryHeap<Reverse<(u64, ReplayKey)>>,
}

impl ReplayCache {
    fn prune_expired(&mut self, now_unix: u64) {
        while let Some(Reverse((expires_at, _))) = self.expirations.peek() {
            if *expires_at > now_unix {
                break;
            }
            let Reverse((expires_at, key)) = self.expirations.pop().expect("peeked entry");
            if self
                .entries
                .get(&key)
                .is_some_and(|entry| entry.expires_at_unix == expires_at)
            {
                if let Some(removed) = self.entries.remove(&key) {
                    if let Some(count) = self.per_origin_counts.get_mut(&removed.origin) {
                        *count -= 1;
                        if *count == 0 {
                            self.per_origin_counts.remove(&removed.origin);
                        }
                    }
                }
            }
        }
    }

    fn redeem(
        &mut self,
        origin_galaxy_id: &str,
        admission_id: &str,
        expires_at_unix: u64,
        now_unix: u64,
        max_entries: usize,
        max_entries_per_origin: usize,
    ) -> Result<(), TokenError> {
        self.prune_expired(now_unix);
        let key = replay_key(origin_galaxy_id, admission_id);
        if self.entries.contains_key(&key) {
            return Err(TokenError::Replayed);
        }
        let origin = origin_key(origin_galaxy_id);
        let origin_count = self.per_origin_counts.get(&origin).copied().unwrap_or(0);
        if origin_count >= max_entries_per_origin || self.entries.len() >= max_entries {
            return Err(TokenError::ReplayCacheFull);
        }
        self.entries.insert(
            key,
            ReplayEntry {
                expires_at_unix,
                origin,
            },
        );
        *self.per_origin_counts.entry(origin).or_insert(0) += 1;
        self.expirations.push(Reverse((expires_at_unix, key)));
        Ok(())
    }
}

/// Checks visit tokens against the issuers a Shared Core trusts, enforcing optional origin-scoped
/// issuer bindings, `node_audience`, and bounded single-use `admission_id` replay prevention.
#[derive(Clone, Debug)]
pub struct VisitTokenVerifier {
    trust: TrustStore,
    max_replay_entries: usize,
    max_replay_entries_per_origin: usize,
    max_replay_ttl_secs: u64,
    replay_cache: Arc<Mutex<ReplayCache>>,
}

impl Default for VisitTokenVerifier {
    fn default() -> Self {
        Self::from_trust_store(TrustStore::default())
    }
}

delegate_trust_store!(VisitTokenVerifier);

impl VisitTokenVerifier {
    /// Builds a verifier from an existing [`TrustStore`].
    pub fn from_trust_store(trust: TrustStore) -> Self {
        Self {
            trust,
            max_replay_entries: DEFAULT_MAX_REPLAY_ENTRIES,
            max_replay_entries_per_origin: DEFAULT_MAX_REPLAY_ENTRIES_PER_ORIGIN,
            max_replay_ttl_secs: DEFAULT_MAX_REPLAY_TTL_SECS,
            replay_cache: Arc::new(Mutex::new(ReplayCache::default())),
        }
    }

    /// Sets the global maximum number of active single-use admission entries held in the replay
    /// cache. When saturated after pruning expired entries, new single-use admissions fail closed.
    pub fn set_max_replay_entries(&mut self, max_entries: usize) -> &mut Self {
        self.max_replay_entries = max_entries;
        self
    }

    /// Builder form of [`Self::set_max_replay_entries`].
    pub fn with_max_replay_entries(mut self, max_entries: usize) -> Self {
        self.set_max_replay_entries(max_entries);
        self
    }

    /// Sets the per-origin maximum number of active single-use admission entries held in the
    /// replay cache so one Origin Galaxy cannot exhaust capacity for others.
    pub fn set_max_replay_entries_per_origin(&mut self, max_entries: usize) -> &mut Self {
        self.max_replay_entries_per_origin = max_entries;
        self
    }

    /// Builder form of [`Self::set_max_replay_entries_per_origin`].
    pub fn with_max_replay_entries_per_origin(mut self, max_entries: usize) -> Self {
        self.set_max_replay_entries_per_origin(max_entries);
        self
    }

    /// Sets the maximum remaining lifetime (in seconds) accepted for single-use visit tokens.
    pub fn set_max_replay_ttl_secs(&mut self, max_ttl_secs: u64) -> &mut Self {
        self.max_replay_ttl_secs = max_ttl_secs;
        self
    }

    /// Builder form of [`Self::set_max_replay_ttl_secs`].
    pub fn with_max_replay_ttl_secs(mut self, max_ttl_secs: u64) -> Self {
        self.set_max_replay_ttl_secs(max_ttl_secs);
        self
    }

    /// Returns the token's claims if it lets a character of `origin_galaxy_id` enter `space_id` now.
    pub fn verify(
        &self,
        token: &str,
        origin_galaxy_id: &str,
        space_id: &str,
        now_unix: u64,
    ) -> Result<VisitTokenClaims, TokenError> {
        let (version, claims): (TokenVersion, VisitTokenClaims) =
            self.trust
                .open(VISIT_PREFIX_V1, VISIT_PREFIX_V2, origin_galaxy_id, token)?;
        if version == TokenVersion::V1
            && (claims.node_audience.is_some() || claims.admission_id.is_some())
        {
            return Err(TokenError::Malformed);
        }
        if claims.node_audience.as_deref().is_some_and(str::is_empty)
            || claims
                .admission_id
                .as_deref()
                .is_some_and(|id| id.is_empty() || id.len() > MAX_ADMISSION_ID_LEN)
        {
            return Err(TokenError::Malformed);
        }
        if now_unix >= claims.expires_at_unix {
            return Err(TokenError::Expired);
        }
        if claims.origin_galaxy_id != origin_galaxy_id {
            return Err(TokenError::WrongOriginGalaxy);
        }
        if claims.space_id != space_id {
            return Err(TokenError::WrongSpace);
        }
        self.trust.check_audience(claims.node_audience.as_deref())?;

        if let Some(admission_id) = &claims.admission_id {
            let remaining_ttl = claims.expires_at_unix.saturating_sub(now_unix);
            if remaining_ttl > self.max_replay_ttl_secs {
                return Err(TokenError::LifetimeTooLong);
            }
            let mut cache = self
                .replay_cache
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.redeem(
                origin_galaxy_id,
                admission_id,
                claims.expires_at_unix,
                now_unix,
                self.max_replay_entries,
                self.max_replay_entries_per_origin,
            )?;
        }
        Ok(claims)
    }
}

/// Checks adapter tokens against the issuers a Shared Core trusts, supporting origin-scoped issuer
/// bindings and optional `node_audience`.
#[derive(Clone, Debug, Default)]
pub struct AdapterTokenVerifier {
    trust: TrustStore,
}

delegate_trust_store!(AdapterTokenVerifier);

impl AdapterTokenVerifier {
    /// Builds a verifier from an existing [`TrustStore`].
    pub fn from_trust_store(trust: TrustStore) -> Self {
        Self { trust }
    }

    /// Returns the token's claims if its holder may connect as `origin_galaxy_id` now.
    pub fn verify(
        &self,
        token: &str,
        origin_galaxy_id: &str,
        now_unix: u64,
    ) -> Result<AdapterTokenClaims, TokenError> {
        let (version, claims): (TokenVersion, AdapterTokenClaims) = self.trust.open(
            ADAPTER_PREFIX_V1,
            ADAPTER_PREFIX_V2,
            origin_galaxy_id,
            token,
        )?;
        if version == TokenVersion::V1 && claims.node_audience.is_some() {
            return Err(TokenError::Malformed);
        }
        if claims.node_audience.as_deref().is_some_and(str::is_empty) {
            return Err(TokenError::Malformed);
        }
        if now_unix >= claims.expires_at_unix {
            return Err(TokenError::Expired);
        }
        if claims.origin_galaxy_id != origin_galaxy_id {
            return Err(TokenError::WrongOriginGalaxy);
        }
        self.trust.check_audience(claims.node_audience.as_deref())?;
        Ok(claims)
    }
}

fn sign(key: &SigningKey, prefix: &str, claims: &impl Serialize) -> String {
    let claims = serde_json::to_vec(claims).expect("claims hold only strings and integers");
    let signed = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(claims));
    let signature = key.sign(signed.as_bytes());
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}
