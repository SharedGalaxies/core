//! The parts of the Protobuf-JSON mapping that differ from serde's defaults: 64-bit integers are
//! strings, enums are names, and bytes are base64. Integers and enums are also accepted as numbers.

use std::fmt::Display;
use std::str::FromStr;

use serde::{de::Error, Deserialize, Deserializer, Serializer};

/// An enum whose values have Protobuf names.
pub trait ProtoEnum: Copy + TryFrom<i32> + Into<i32> + 'static {
    const NAMES: &'static [(Self, &'static str)];
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NumberOrString<N> {
    Number(N),
    String(String),
}

impl<N: FromStr<Err: Display>> NumberOrString<N> {
    fn into_number<E: Error>(self) -> Result<N, E> {
        match self {
            Self::Number(number) => Ok(number),
            Self::String(string) => string.parse().map_err(E::custom),
        }
    }
}

pub mod uint64 {
    use super::*;

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        NumberOrString::deserialize(deserializer)?.into_number()
    }
}

pub mod repeated_uint64 {
    use super::*;

    pub fn serialize<S: Serializer>(values: &[u64], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(values.iter().map(u64::to_string))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u64>, D::Error> {
        Vec::<NumberOrString<u64>>::deserialize(deserializer)?
            .into_iter()
            .map(NumberOrString::into_number)
            .collect()
    }
}

pub fn serialize_enum<E: ProtoEnum, S: Serializer>(
    value: &i32,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let name = E::NAMES
        .iter()
        .find(|(known, _)| (*known).into() == *value)
        .map(|(_, name)| *name);
    match name {
        Some(name) => serializer.serialize_str(name),
        None => serializer.serialize_i32(*value),
    }
}

pub fn deserialize_enum<'de, E: ProtoEnum, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<i32, D::Error> {
    match NumberOrString::deserialize(deserializer)? {
        NumberOrString::Number(value) => Ok(value),
        NumberOrString::String(string) => E::NAMES
            .iter()
            .find(|(_, name)| *name == string)
            .map(|(value, _)| (*value).into())
            .ok_or_else(|| D::Error::custom(format_args!("unknown enum value `{string}`"))),
    }
}

pub mod base64 {
    use super::*;

    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        decode(&String::deserialize(deserializer)?)
            .ok_or_else(|| D::Error::custom("invalid base64"))
    }

    fn encode(bytes: &[u8]) -> String {
        let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let mut group = [0; 4];
            group[1..=chunk.len()].copy_from_slice(chunk);
            let bits = u32::from_be_bytes(group);
            for position in 0..4 {
                if position <= chunk.len() {
                    let index = bits >> (18 - 6 * position) & 0x3f;
                    text.push(ALPHABET[index as usize].into());
                } else {
                    text.push('=');
                }
            }
        }
        text
    }

    /// Accepts the standard and URL-safe alphabets, padded or not, as Protobuf-JSON requires.
    fn decode(text: &str) -> Option<Vec<u8>> {
        let digits = text
            .strip_suffix("==")
            .or_else(|| text.strip_suffix('='))
            .unwrap_or(text)
            .as_bytes();
        let mut bytes = Vec::with_capacity(digits.len() * 3 / 4);
        for chunk in digits.chunks(4) {
            if chunk.len() == 1 {
                return None;
            }
            let mut bits = 0;
            for (position, digit) in chunk.iter().enumerate() {
                let digit = match digit {
                    b'-' => b'+',
                    b'_' => b'/',
                    other => *other,
                };
                let value = ALPHABET.iter().position(|known| *known == digit)?;
                bits |= (value as u32) << (18 - 6 * position);
            }
            bytes.extend_from_slice(&bits.to_be_bytes()[1..chunk.len()]);
        }
        Some(bytes)
    }
}
