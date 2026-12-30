//! Shared Core CLI helpers: TOML configuration loading, Ed25519 keygen and token minting.

pub mod check;
pub mod config;
pub mod hosting;
pub mod keys;
pub mod platform;
pub mod scenes;
pub mod try_space;

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use rand::RngCore;
use sg_space::{AdapterTokenClaims, AdapterTokenIssuer, StubTokenIssuer, VisitTokenClaims};

/// Generates an unpredictable 128-bit single-use `admission_id` encoded as base64url.
pub fn generate_admission_id() -> String {
    let mut bytes = [0u8; 16];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Mints a signed Ed25519 `visit_token` (`sgvt2.<claims>.<sig>` when `node_audience` or
/// `admission_id` is set, or legacy `sgvt1.<claims>.<sig>` when both are omitted).
#[allow(clippy::too_many_arguments)]
pub fn mint_visit_token(
    signing_key: SigningKey,
    origin_galaxy_id: String,
    canonical_character_id: String,
    space_id: String,
    ttl_secs: u64,
    issued_at_unix: Option<u64>,
    node_audience: Option<String>,
    admission_id: Option<String>,
) -> Result<String> {
    if origin_galaxy_id.trim().is_empty() {
        bail!("`--origin` must not be empty");
    }
    if canonical_character_id.trim().is_empty() {
        bail!("`--character` must not be empty");
    }
    if space_id.trim().is_empty() {
        bail!("`--space` must not be empty");
    }
    if node_audience
        .as_deref()
        .is_some_and(|aud| aud.trim().is_empty())
    {
        bail!("`--audience` must not be empty");
    }
    if admission_id
        .as_deref()
        .is_some_and(|id| id.trim().is_empty())
    {
        bail!("`--admission-id` must not be empty");
    }
    let (issued_at_unix, expires_at_unix) = lifetime(ttl_secs, issued_at_unix)?;
    let claims = VisitTokenClaims {
        origin_galaxy_id,
        canonical_character_id,
        space_id,
        issued_at_unix,
        expires_at_unix,
        node_audience,
        admission_id,
    };
    StubTokenIssuer::new(signing_key)
        .try_issue(&claims)
        .map_err(|err| anyhow::anyhow!("invalid visit token claims: {err}"))
}

/// Mints a signed Ed25519 adapter `auth_token` (`sg-adapter-v2:<claims>.<sig>` when
/// `node_audience` is set, or legacy `sg-adapter-v1:<claims>.<sig>` otherwise).
pub fn mint_adapter_token(
    signing_key: SigningKey,
    origin_galaxy_id: String,
    ttl_secs: u64,
    issued_at_unix: Option<u64>,
    node_audience: Option<String>,
) -> Result<String> {
    if origin_galaxy_id.trim().is_empty() {
        bail!("`--origin` must not be empty");
    }
    if node_audience
        .as_deref()
        .is_some_and(|aud| aud.trim().is_empty())
    {
        bail!("`--audience` must not be empty");
    }
    let (issued_at_unix, expires_at_unix) = lifetime(ttl_secs, issued_at_unix)?;
    let claims = AdapterTokenClaims {
        origin_galaxy_id,
        issued_at_unix,
        expires_at_unix,
        node_audience,
    };
    Ok(AdapterTokenIssuer::new(signing_key).issue(&claims))
}

/// When a token issued at `issued_at_unix`, or now, is issued and expires.
fn lifetime(ttl_secs: u64, issued_at_unix: Option<u64>) -> Result<(u64, u64)> {
    if ttl_secs == 0 {
        bail!("`--ttl-secs` must be positive");
    }
    let issued_at = issued_at_unix.unwrap_or_else(|| {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    });
    Ok((issued_at, issued_at.saturating_add(ttl_secs)))
}
