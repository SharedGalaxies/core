//! A passkey in software: what a browser and a device make of a challenge together.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::Signer;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub enum Key {
    Es256(EcdsaKeyPair),
    EdDsa(ed25519_dalek::SigningKey),
}

/// Everything that it says is a field, so that a test can have it say something else.
pub struct Authenticator {
    pub key: Key,
    pub credential_id: Vec<u8>,
    /// The user ID that it was made with.
    pub user_handle: String,
    pub site_id: String,
    pub origin: String,
    /// The user is present (1) and was checked (4).
    pub flags: u8,
    /// Counts up with each use, unless it is 0.
    pub count: u32,
}

pub fn encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

impl Authenticator {
    /// One with an ES256 key, on the page at `origin`.
    pub fn new(site_id: &str, origin: &str) -> Self {
        let random = SystemRandom::new();
        let kind = &ECDSA_P256_SHA256_ASN1_SIGNING;
        let key = EcdsaKeyPair::generate_pkcs8(kind, &random).unwrap();
        let key = EcdsaKeyPair::from_pkcs8(kind, key.as_ref(), &random).unwrap();
        Self {
            credential_id: key.public_key().as_ref()[1..33].to_vec(),
            key: Key::Es256(key),
            user_handle: encode(b"mirren"),
            site_id: site_id.into(),
            origin: origin.into(),
            flags: 5,
            count: 0,
        }
    }

    pub fn client_data(&self, kind: &str, challenge: &str) -> String {
        let data = json!({
            "type": kind, "challenge": challenge, "origin": self.origin, "crossOrigin": false,
        });
        encode(data.to_string().as_bytes())
    }

    fn header(&self, more_flags: u8) -> Vec<u8> {
        let mut data = Sha256::digest(&self.site_id).to_vec();
        data.push(self.flags | more_flags);
        data.extend(self.count.to_be_bytes());
        data
    }

    fn cose_key(&self) -> Vec<u8> {
        match &self.key {
            Key::Es256(key) => {
                let point = key.public_key().as_ref();
                let x = [&[0x21, 0x58, 32], &point[1..33]].concat();
                let y = [&[0x22, 0x58, 32], &point[33..]].concat();
                [&[0xa5, 1, 2, 3, 0x26, 0x20, 1][..], &x, &y].concat()
            }
            Key::EdDsa(key) => {
                let x = key.verifying_key().to_bytes();
                [&[0xa4, 1, 1, 3, 0x27, 0x20, 6, 0x21, 0x58, 32][..], &x].concat()
            }
        }
    }

    /// Answers `navigator.credentials.create`.
    pub fn create(&self, challenge: &str) -> Value {
        let mut data = self.header(0x40);
        data.extend([0; 16]);
        data.extend((self.credential_id.len() as u16).to_be_bytes());
        data.extend(&self.credential_id);
        data.extend(self.cose_key());
        json!({
            "client_data": self.client_data("webauthn.create", challenge),
            "authenticator_data": encode(&data),
        })
    }

    /// Answers `navigator.credentials.get`.
    pub fn get(&mut self, challenge: &str) -> Value {
        if self.count > 0 {
            self.count += 1;
        }
        let client_data = self.client_data("webauthn.get", challenge);
        let data = self.header(0);
        let hash = Sha256::digest(URL_SAFE_NO_PAD.decode(&client_data).unwrap());
        let signed = [&data[..], &hash].concat();
        let signature = match &self.key {
            Key::Es256(key) => {
                let signature = key.sign(&SystemRandom::new(), &signed).unwrap();
                signature.as_ref().to_vec()
            }
            Key::EdDsa(key) => key.sign(&signed).to_bytes().to_vec(),
        };
        json!({
            "credential_id": encode(&self.credential_id),
            "client_data": client_data,
            "authenticator_data": encode(&data),
            "signature": encode(&signature),
            "user_handle": self.user_handle,
        })
    }
}
