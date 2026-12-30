//! Ed25519 keypair generation and base64 encoding/decoding for token issuers.

use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};

/// Base64-encoded Ed25519 keypair for local development and configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneratedKeypair {
    pub public_key: String,
    pub private_key: String,
}

/// Generates a fresh Ed25519 signing/verifying keypair encoded in standard base64.
pub fn generate_keypair() -> GeneratedKeypair {
    let signing = SigningKey::generate(&mut OsRng);
    let verifying = signing.verifying_key();
    GeneratedKeypair {
        public_key: encode_verifying_key(&verifying),
        private_key: encode_signing_key(&signing),
    }
}

pub fn encode_verifying_key(key: &VerifyingKey) -> String {
    STANDARD.encode(key.to_bytes())
}

pub fn encode_signing_key(key: &SigningKey) -> String {
    STANDARD.encode(key.to_bytes())
}

/// Parses a 32-byte Ed25519 private signing key from standard or URL-safe base64.
pub fn parse_signing_key(encoded: &str) -> Result<SigningKey> {
    let bytes = decode_key_bytes(encoded).context("invalid base64 private key")?;
    Ok(SigningKey::from_bytes(&bytes))
}

/// Parses a 32-byte Ed25519 public verifying key from standard or URL-safe base64.
pub fn parse_verifying_key(encoded: &str) -> Result<VerifyingKey> {
    let bytes = decode_key_bytes(encoded).context("invalid base64 public key")?;
    VerifyingKey::from_bytes(&bytes).map_err(|err| anyhow!("invalid Ed25519 public key: {err}"))
}

fn decode_key_bytes(encoded: &str) -> Result<[u8; 32]> {
    let trimmed = encoded.trim();
    let decoded = STANDARD
        .decode(trimmed)
        .or_else(|_| STANDARD_NO_PAD.decode(trimmed))
        .or_else(|_| URL_SAFE.decode(trimmed))
        .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed))
        .map_err(|err| anyhow!("failed to decode base64 key: {err}"))?;
    decoded
        .try_into()
        .map_err(|raw: Vec<u8>| anyhow!("expected 32-byte Ed25519 key, got {} bytes", raw.len()))
}
