//! Canonical wire protocol (`sg-proto v1`) for Shared Galaxies.
//!
//! The reference schema is `proto/sg_proto_v1.proto`. Every WebSocket message carries one
//! [`SgEnvelope`], encoded and decoded with a [`WireFormat`].

mod flight;
mod json;
mod messages;
mod notification;

pub use messages::*;
pub use notification::*;

/// Value of [`SgEnvelope::protocol_version`] for this schema.
pub const PROTOCOL_VERSION: u32 = 1;

/// How a connection encodes its envelopes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WireFormat {
    /// Protobuf, in binary WebSocket messages.
    #[default]
    Protobuf,
    /// Protobuf-JSON, in text WebSocket messages. For local development and inspection.
    Json,
}

/// A frame that could not be encoded or decoded.
#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("invalid Protobuf frame: {0}")]
    Protobuf(#[from] prost::DecodeError),
    #[error("invalid JSON frame: {0}")]
    Json(#[from] serde_json::Error),
}

impl WireFormat {
    pub fn encode(self, envelope: &SgEnvelope) -> Result<Vec<u8>, WireError> {
        match self {
            WireFormat::Protobuf => Ok(prost::Message::encode_to_vec(envelope)),
            WireFormat::Json => Ok(serde_json::to_vec(envelope)?),
        }
    }

    /// Decodes one frame. Unknown fields are ignored, so a payload that this schema does not know
    /// decodes as `None`.
    pub fn decode(self, frame: &[u8]) -> Result<SgEnvelope, WireError> {
        match self {
            WireFormat::Protobuf => Ok(prost::Message::decode(frame)?),
            WireFormat::Json => Ok(serde_json::from_slice(frame)?),
        }
    }
}
