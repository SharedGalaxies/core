use thiserror::Error;

/// Errors produced during IFF parsing, `.pob`/`.flr` compilation, `.sgcol` serialization,
/// or collision file I/O.
#[derive(Debug, Error)]
pub enum CollisionError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("invalid .sgcol magic header (expected SGCL)")]
    InvalidMagic,

    #[error("unsupported .sgcol format version {0}")]
    UnsupportedVersion(u16),

    #[error("truncated .sgcol buffer: {0}")]
    TruncatedData(String),

    #[error("unexpected trailing bytes in .sgcol buffer ({0} extra bytes)")]
    TrailingBytes(usize),

    #[error(".sgcol checksum mismatch: expected 0x{expected:08x}, computed 0x{actual:08x}")]
    ChecksumMismatch { expected: u32, actual: u32 },

    #[error("malformed .sgcol payload: {0}")]
    MalformedPayload(String),

    #[error("IFF parse error: {0}")]
    IffParse(String),

    #[error("missing floor file '{floor_file}' referenced by cell '{cell_name}'")]
    MissingFloorFile {
        cell_name: String,
        floor_file: String,
    },

    #[error("invalid geometry: {0}")]
    InvalidGeometry(String),

    #[error("invalid spawn '{name}': {reason}")]
    InvalidSpawn { name: String, reason: String },
}
