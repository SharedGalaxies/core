//! The string form of an object's customization variables (`CustomizationData`).
//!
//! The binary form is a version, a count and the variables. Version 2 packs an id below 128 and a
//! flag for a two-byte value in one byte; every client reads it. Version 3 is Restoration's own: an
//! id, a size and the value, for the ids it added. A client drops all variables of a version it
//! does not know, so version 3 is written only when a variable needs it. Bytes that would end a C
//! string or start an escape are escaped, an end marker is added, and the result is encoded as
//! UTF-8 one byte per character.

use std::collections::BTreeMap;

use super::archive::WireError;

const VERSION_CLASSIC: u8 = 2;
const VERSION_WIDE_IDS: u8 = 3;
/// The last id that names the same variable in every galaxy's client.
const LAST_CLASSIC_ID: u8 = 117;
/// Marks a two-byte value in version 2.
const TWO_BYTES: u8 = 0x80;
const ESCAPE: u8 = 0xFF;
const ESCAPED_ZERO: u8 = 0x01;
const ESCAPED_ESCAPE: u8 = 0x02;
const END: u8 = 0x03;

/// Variable names by id, starting at 1, from the client's `customization_id_manager`.
const NAMES: &str = include_str!("../../data/customization_ids.txt");

fn id_of(name: &str) -> Option<u8> {
    let index = NAMES.lines().position(|known| known == name)?;
    u8::try_from(index + 1).ok()
}

fn name_of(id: u8) -> Option<&'static str> {
    NAMES.lines().nth(usize::from(id).checked_sub(1)?)
}

/// Encodes `vars` for `appearanceData`.
///
/// Variables the client has no id for, and values beyond 16 bits, are left out: the client keeps
/// its default for them.
pub fn encode_customization(vars: &BTreeMap<String, i32>) -> String {
    let known: Vec<(u8, i16)> = vars
        .iter()
        .filter_map(|(name, &value)| Some((id_of(name)?, i16::try_from(value).ok()?)))
        .collect();
    let Ok(count) = u8::try_from(known.len()) else {
        return String::new();
    };
    if count == 0 {
        return String::new();
    }
    let version = if known.iter().all(|&(id, _)| id <= LAST_CLASSIC_ID) {
        VERSION_CLASSIC
    } else {
        VERSION_WIDE_IDS
    };
    let mut body = Vec::new();
    for (id, value) in known {
        let bytes = value.to_le_bytes();
        let short = u8::try_from(value).is_ok();
        let value = if short { &bytes[..1] } else { &bytes[..] };
        match (version, short) {
            (VERSION_CLASSIC, true) => body.push(id),
            (VERSION_CLASSIC, false) => body.push(id | TWO_BYTES),
            _ => body.extend([id, if short { 1 } else { 2 }]),
        }
        body.extend(value);
    }

    let mut text = String::new();
    for byte in [version, count].into_iter().chain(body) {
        match byte {
            0 => text.extend([char::from(ESCAPE), char::from(ESCAPED_ZERO)]),
            ESCAPE => text.extend([char::from(ESCAPE), char::from(ESCAPED_ESCAPE)]),
            other => text.push(char::from(other)),
        }
    }
    text.extend([char::from(ESCAPE), char::from(END)]);
    text
}

/// Decodes `appearanceData` as the client does. Ids without a name are skipped.
pub fn decode_customization(text: &str) -> Result<BTreeMap<String, i32>, WireError> {
    const INVALID: WireError = WireError::Invalid("customization data");
    if text.is_empty() {
        return Ok(BTreeMap::new());
    }

    let mut bytes = Vec::new();
    let mut chars = text.chars().map(|c| u8::try_from(u32::from(c)));
    while let Some(byte) = chars.next() {
        match byte.map_err(|_| INVALID)? {
            ESCAPE => match chars.next() {
                Some(Ok(ESCAPED_ZERO)) => bytes.push(0),
                Some(Ok(ESCAPED_ESCAPE)) => bytes.push(ESCAPE),
                Some(Ok(END)) => break,
                _ => return Err(INVALID),
            },
            plain => bytes.push(plain),
        }
    }

    let [version, count, rest @ ..] = bytes.as_slice() else {
        return Err(INVALID);
    };
    let mut rest = rest;
    let mut vars = BTreeMap::new();
    for _ in 0..*count {
        let (id, size, tail) = match (*version, rest) {
            (VERSION_CLASSIC, [id, tail @ ..]) => (id & !TWO_BYTES, 1 + usize::from(id >> 7), tail),
            (VERSION_WIDE_IDS, [id, size, tail @ ..]) => (*id, usize::from(*size), tail),
            _ => return Err(INVALID),
        };
        let value = match (size, tail) {
            (1, [value, ..]) => i32::from(*value),
            (2, [low, high, ..]) => i32::from(i16::from_le_bytes([*low, *high])),
            _ => return Err(INVALID),
        };
        rest = &tail[size..];
        if let Some(name) = name_of(id) {
            vars.insert(name.to_owned(), value);
        }
    }
    Ok(vars)
}
