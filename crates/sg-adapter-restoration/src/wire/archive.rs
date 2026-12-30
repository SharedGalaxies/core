//! SOE `Archive` primitives.

/// Longest string or container this codec reads, well above anything the adapter exchanges.
const MAX_ELEMENTS: usize = 1 << 20;

/// Why wire bytes could not be decoded.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WireError {
    #[error("message ends {missing} bytes early")]
    Truncated { missing: usize },
    #[error("{0} unread bytes after the message")]
    TrailingBytes(usize),
    #[error("expected {expected}, got message 0x{got:08X}")]
    UnexpectedMessage { expected: &'static str, got: u32 },
    #[error("unsupported client version {got:?}, expected {expected:?}")]
    VersionMismatch { expected: &'static str, got: String },
    #[error("{what} has {got} fields, expected {expected}")]
    FieldCount {
        what: &'static str,
        expected: u16,
        got: u16,
    },
    #[error("invalid {0}")]
    Invalid(&'static str),
}

/// A value with an SOE `Archive` representation.
pub trait Archive: Sized {
    fn put(&self, writer: &mut ArchiveWriter);
    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError>;
}

#[derive(Debug, Default)]
pub struct ArchiveWriter {
    bytes: Vec<u8>,
}

impl ArchiveWriter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn raw(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// Writes a container size.
    pub fn count(&mut self, len: usize) {
        (len as u32).put(self);
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

#[derive(Debug)]
pub struct ArchiveReader<'a> {
    bytes: &'a [u8],
}

impl<'a> ArchiveReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    pub fn raw(&mut self, len: usize) -> Result<&'a [u8], WireError> {
        if len > self.bytes.len() {
            return Err(WireError::Truncated {
                missing: len - self.bytes.len(),
            });
        }
        let (head, tail) = self.bytes.split_at(len);
        self.bytes = tail;
        Ok(head)
    }

    /// Reads everything that is left.
    pub fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.bytes)
    }

    /// Reads a container size.
    pub fn count(&mut self) -> Result<usize, WireError> {
        let count = u32::get(self)? as usize;
        if count > MAX_ELEMENTS {
            return Err(WireError::Invalid("container size"));
        }
        Ok(count)
    }

    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Succeeds if everything was read.
    pub fn finish(self) -> Result<(), WireError> {
        match self.bytes.len() {
            0 => Ok(()),
            unread => Err(WireError::TrailingBytes(unread)),
        }
    }
}

macro_rules! archive_scalars {
    ($($ty:ty),*) => {
        $(impl Archive for $ty {
            fn put(&self, writer: &mut ArchiveWriter) {
                writer.raw(&self.to_le_bytes());
            }

            fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
                let bytes = reader.raw(std::mem::size_of::<$ty>())?;
                Ok(<$ty>::from_le_bytes(bytes.try_into().expect("exact length")))
            }
        })*
    };
}

archive_scalars!(u8, i8, u16, i16, u32, i32, u64, i64, f32);

impl Archive for bool {
    fn put(&self, writer: &mut ArchiveWriter) {
        u8::from(*self).put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok(u8::get(reader)? != 0)
    }
}

/// `std::string`. Bytes that are not UTF-8 are replaced, which only affects foreign text.
impl Archive for String {
    fn put(&self, writer: &mut ArchiveWriter) {
        if self.len() < usize::from(u16::MAX) {
            (self.len() as u16).put(writer);
        } else {
            u16::MAX.put(writer);
            writer.count(self.len());
        }
        writer.raw(self.as_bytes());
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let len = match u16::get(reader)? {
            u16::MAX => reader.count()?,
            len => usize::from(len),
        };
        Ok(String::from_utf8_lossy(reader.raw(len)?).into_owned())
    }
}

/// `Unicode::String`.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Unicode(pub String);

impl From<&str> for Unicode {
    fn from(text: &str) -> Self {
        Self(text.to_owned())
    }
}

impl From<String> for Unicode {
    fn from(text: String) -> Self {
        Self(text)
    }
}

impl Archive for Unicode {
    fn put(&self, writer: &mut ArchiveWriter) {
        writer.count(self.0.encode_utf16().count());
        for unit in self.0.encode_utf16() {
            unit.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let len = reader.count()?;
        let units: Vec<u16> = reader
            .raw(len * 2)?
            .chunks_exact(2)
            .map(|unit| u16::from_le_bytes([unit[0], unit[1]]))
            .collect();
        Ok(Self(String::from_utf16_lossy(&units)))
    }
}

/// `std::vector` and `AutoArray`.
impl<T: Archive> Archive for Vec<T> {
    fn put(&self, writer: &mut ArchiveWriter) {
        writer.count(self.len());
        for item in self {
            item.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let count = reader.count()?;
        (0..count).map(|_| T::get(reader)).collect()
    }
}

/// `std::pair`.
impl<A: Archive, B: Archive> Archive for (A, B) {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.0.put(writer);
        self.1.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok((A::get(reader)?, B::get(reader)?))
    }
}

/// `Vector`, in meters with Y up.
pub type Vec3 = [f32; 3];

impl Archive for Vec3 {
    fn put(&self, writer: &mut ArchiveWriter) {
        for component in self {
            component.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok([f32::get(reader)?, f32::get(reader)?, f32::get(reader)?])
    }
}

/// `Quaternion`, archived as `x, y, z, w`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::from_yaw(0.0)
    }
}

impl Quat {
    /// A rotation about the vertical axis, in radians.
    pub fn from_yaw(yaw: f32) -> Self {
        let (sin, cos) = (yaw / 2.0).sin_cos();
        Self {
            x: 0.0,
            y: sin,
            z: 0.0,
            w: cos,
        }
    }

    /// The rotation about the vertical axis, within half a turn of zero.
    pub fn yaw(self) -> f32 {
        use std::f32::consts::{PI, TAU};
        let yaw = 2.0 * self.y.atan2(self.w);
        if yaw > PI {
            yaw - TAU
        } else if yaw < -PI {
            yaw + TAU
        } else {
            yaw
        }
    }
}

impl Archive for Quat {
    fn put(&self, writer: &mut ArchiveWriter) {
        for component in [self.x, self.y, self.z, self.w] {
            component.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            x: f32::get(reader)?,
            y: f32::get(reader)?,
            z: f32::get(reader)?,
            w: f32::get(reader)?,
        })
    }
}
