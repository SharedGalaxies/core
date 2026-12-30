//! `AutoDelta` containers and small composite types that appear in object baselines.

use super::archive::{Archive, ArchiveReader, ArchiveWriter, WireError};
use super::objects::BaselinesMessage;
use super::GameWire;

/// `AutoDeltaVector` and `AutoDeltaSet` baselines: the size, the change counter, then the items.
#[derive(Clone, Debug, PartialEq)]
pub struct DeltaVec<T>(pub Vec<T>);

impl<T> Default for DeltaVec<T> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<T: Archive> Archive for DeltaVec<T> {
    fn put(&self, writer: &mut ArchiveWriter) {
        writer.count(self.0.len());
        0_u32.put(writer);
        for item in &self.0 {
            item.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let count = reader.count()?;
        u32::get(reader)?;
        let items: Result<Vec<T>, WireError> = (0..count).map(|_| T::get(reader)).collect();
        Ok(Self(items?))
    }
}

/// `AutoDeltaMap` baselines: every pair is preceded by an "add" command byte.
#[derive(Clone, Debug, PartialEq)]
pub struct DeltaMap<K, V>(pub Vec<(K, V)>);

const MAP_ADD: u8 = 0;

impl<K, V> Default for DeltaMap<K, V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: Archive, V: Archive> Archive for DeltaMap<K, V> {
    fn put(&self, writer: &mut ArchiveWriter) {
        writer.count(self.0.len());
        0_u32.put(writer);
        for (key, value) in &self.0 {
            MAP_ADD.put(writer);
            key.put(writer);
            value.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let count = reader.count()?;
        u32::get(reader)?;
        let mut pairs = Vec::new();
        for _ in 0..count {
            if u8::get(reader)? != MAP_ADD {
                return Err(WireError::Invalid("baseline map command"));
            }
            pairs.push((K::get(reader)?, V::get(reader)?));
        }
        Ok(Self(pairs))
    }
}

/// An `AutoDelta` container the adapter always leaves empty, such as waypoints or buffs: a visitor
/// brings no home gameplay state into a Shared Space.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EmptyContainer;

impl Archive for EmptyContainer {
    fn put(&self, writer: &mut ArchiveWriter) {
        writer.count(0);
        0_u32.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let count = reader.count()?;
        u32::get(reader)?;
        match count {
            0 => Ok(Self),
            _ => Err(WireError::Invalid("container, expected an empty one")),
        }
    }
}

/// `BitArray`: byte count, bit count, bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BitArray {
    pub bits: u32,
    pub bytes: Vec<u8>,
}

impl Archive for BitArray {
    fn put(&self, writer: &mut ArchiveWriter) {
        writer.count(self.bytes.len());
        self.bits.put(writer);
        writer.raw(&self.bytes);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let len = reader.count()?;
        let bits = u32::get(reader)?;
        Ok(Self {
            bits,
            bytes: reader.raw(len)?.to_vec(),
        })
    }
}

/// `MatchMakingId`: a 128-bit profile mask in a counted array.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchMakingId(pub Vec<u32>);

impl Default for MatchMakingId {
    fn default() -> Self {
        Self(vec![0; 4])
    }
}

impl Archive for MatchMakingId {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.0.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Vec::get(reader).map(Self)
    }
}

archive_struct! {
    /// A reference into a string table.
    pub struct StringId {
        pub table: String,
        pub index: u32,
        pub text: String,
    }
}

/// One item of a creature's `m_wearableData`, from which observers build its outfit.
///
/// The client looks `template_crc` up in its object template list and abandons the rest of the
/// outfit if it is missing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WearableEntry {
    pub appearance: String,
    pub arrangement: i32,
    pub oid: u64,
    pub template_crc: u32,
    /// Packages 3 and 6 of a weapon.
    pub weapon: Option<Box<[BaselinesMessage; 2]>>,
}

impl Archive for WearableEntry {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.appearance.put(writer);
        self.arrangement.put(writer);
        self.oid.put(writer);
        self.template_crc.put(writer);
        self.weapon.is_some().put(writer);
        for baseline in self.weapon.iter().flat_map(|both| both.iter()) {
            (BaselinesMessage::MEMBERS + 1).put(writer);
            BaselinesMessage::CRC.put(writer);
            baseline.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let mut entry = Self {
            appearance: Archive::get(reader)?,
            arrangement: Archive::get(reader)?,
            oid: Archive::get(reader)?,
            template_crc: Archive::get(reader)?,
            weapon: None,
        };
        // A weapon is followed by its own baselines, each a complete message.
        if bool::get(reader)? {
            let mut baseline = || {
                let (_members, crc) = <(u16, u32)>::get(reader)?;
                if crc != BaselinesMessage::CRC {
                    return Err(WireError::Invalid("weapon baseline"));
                }
                BaselinesMessage::get(reader)
            };
            entry.weapon = Some(Box::new([baseline()?, baseline()?]));
        }
        Ok(entry)
    }
}
