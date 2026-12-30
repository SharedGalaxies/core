//! Pure-Rust native unencrypted SWG `.tre` v5 (`TAG_TREE` / `TAG_0005`) archive writer,
//! strict binary-search reader, and manifest verifier.
//!
//! Layout matches `client-tools` `TreeFile_SearchNode.h:183-214` and
//! `TreeFile_SearchNode.cpp:277-725` directly so built chunks mount without conversion.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;

use crate::lookup::resolve_lookup;
use crate::manifest::{
    sha256_hex, AssetManifest, MAX_BUNDLE_CHUNK_BYTES, MAX_FILES_PER_MANIFEST,
    MAX_FILE_UNCOMPRESSED_BYTES, MAX_PACK_TOTAL_BYTES,
};
use crate::path::{
    is_allowed_asset_extension, parse_namespace_prefix, swg_crc32, swg_crc32_normalized,
    validate_namespaced_path, PathError, MAX_ASSET_PATH_LEN,
};

/// `TAG(T,R,E,E)` (`0x54524545`), stored little-endian (`45 45 52 54`) at offset 0 of `.tre`.
pub const TRE_TAG_TREE: u32 = 0x5452_4545;

/// `TAG_0005` (`0x30303035`), unencrypted SWG `.tre` v5 version tag.
pub const TRE_TAG_0005: u32 = 0x3030_3035;

/// `TAG_0006` (`0x30303036`), encrypted/v6 `.tre` version tag (rejected for streamed bundles).
pub const TRE_TAG_0006: u32 = 0x3030_3036;

/// Exact byte size of `HeaderV5` (9 little-endian `u32` fields).
pub const TRE_HEADER_V5_SIZE: usize = 36;

/// Exact byte size of `TableOfContentsEntryV5` (`u32` + 5 `i32` little-endian fields).
pub const TRE_TOC_ENTRY_V5_SIZE: usize = 24;

/// `TreeFile::SearchTree::CT_none`.
pub const TRE_COMPRESSOR_NONE: u32 = 0;

/// `TreeFile::SearchTree::CT_zlib`.
pub const TRE_COMPRESSOR_ZLIB: u32 = 2;

/// The client's list of object templates. A mod must carry a longer one, because a client without
/// streaming knows no other templates.
pub(crate) const OBJECT_TEMPLATE_TABLE: &str = "misc/object_template_crc_string_table.iff";

/// Longest name in a mod's archive, which the client's path buffers hold.
const MAX_MOD_NAME_LEN: usize = 255;
const MAX_MOD_ENTRIES: usize = 1 << 16;
const MAX_MOD_TOTAL_BYTES: u64 = 4 << 30;

/// Which files an archive may hold.
#[derive(Clone, Debug, PartialEq, Eq)]
enum TreScope {
    /// Those of one publisher, below its namespace prefix. This is what clients stream.
    Namespace(String),
    /// Those of any publisher, the other names the client looks for them by, and the list of
    /// object templates. No other stock path is possible.
    Mod,
}

impl TreScope {
    fn check(&self, path: &str) -> Result<(), PathError> {
        let namespace = match self {
            Self::Namespace(prefix) => prefix.clone(),
            Self::Mod if path == OBJECT_TEMPLATE_TABLE => return Ok(()),
            Self::Mod => {
                if path.len() > MAX_MOD_NAME_LEN {
                    return Err(PathError::PathTooLong {
                        path: path.to_owned(),
                        len: path.len(),
                        max: MAX_MOD_NAME_LEN,
                    });
                }
                if let Some(file) = resolve_lookup(path) {
                    // Neither rule looks at what is before or between the parts it uses.
                    let clean = !path.contains("//")
                        && !path.starts_with('/')
                        && !path.split('/').any(|part| part == "." || part == "..")
                        && path.bytes().all(|byte| {
                            matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'/' | b'_' | b'-' | b'.' | b'+')
                        });
                    if !clean || !is_allowed_asset_extension(path) {
                        return Err(PathError::ForbiddenSeparatorOrChar(path.to_owned()));
                    }
                    return self.check(&file);
                }
                let publisher = path.strip_prefix("shared/").and_then(|p| p.split_once('/'));
                let Some((publisher, _)) = publisher else {
                    return Err(PathError::EscapesNamespace {
                        path: path.to_owned(),
                        namespace_prefix: "shared/".into(),
                    });
                };
                format!("shared/{publisher}/")
            }
        };
        validate_namespaced_path(path, &namespace)
    }

    fn max_archive_bytes(&self) -> u64 {
        match self {
            Self::Namespace(_) => MAX_BUNDLE_CHUNK_BYTES,
            Self::Mod => i32::MAX as u64,
        }
    }

    fn max_entries(&self) -> usize {
        match self {
            Self::Namespace(_) => MAX_FILES_PER_MANIFEST,
            Self::Mod => MAX_MOD_ENTRIES,
        }
    }

    fn max_name_len(&self) -> usize {
        match self {
            Self::Namespace(_) => MAX_ASSET_PATH_LEN,
            Self::Mod => MAX_MOD_NAME_LEN,
        }
    }

    fn max_total_bytes(&self) -> u64 {
        match self {
            Self::Namespace(_) => MAX_PACK_TOTAL_BYTES,
            Self::Mod => MAX_MOD_TOTAL_BYTES,
        }
    }
}

/// Compression algorithm used for a `.tre` v5 payload, TOC, or filename block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreCompression {
    None,
    Zlib,
}

impl TreCompression {
    pub const fn to_raw(self) -> u32 {
        match self {
            Self::None => TRE_COMPRESSOR_NONE,
            Self::Zlib => TRE_COMPRESSOR_ZLIB,
        }
    }

    pub fn from_raw(raw: u32) -> Result<Self, TreError> {
        match raw {
            TRE_COMPRESSOR_NONE => Ok(Self::None),
            TRE_COMPRESSOR_ZLIB => Ok(Self::Zlib),
            other => Err(TreError::UnsupportedCompressor(other)),
        }
    }
}

/// 36-byte little-endian `HeaderV5` matching `TreeFile_SearchNode.h:183-194`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TreV5Header {
    pub token: u32,
    pub version: u32,
    pub number_of_files: u32,
    pub toc_offset: u32,
    pub toc_compressor: u32,
    pub size_of_toc: u32,
    pub block_compressor: u32,
    pub size_of_name_block: u32,
    pub uncomp_size_of_name_block: u32,
}

impl TreV5Header {
    pub fn encode(&self) -> [u8; TRE_HEADER_V5_SIZE] {
        let mut out = [0u8; TRE_HEADER_V5_SIZE];
        out[0..4].copy_from_slice(&self.token.to_le_bytes());
        out[4..8].copy_from_slice(&self.version.to_le_bytes());
        out[8..12].copy_from_slice(&self.number_of_files.to_le_bytes());
        out[12..16].copy_from_slice(&self.toc_offset.to_le_bytes());
        out[16..20].copy_from_slice(&self.toc_compressor.to_le_bytes());
        out[20..24].copy_from_slice(&self.size_of_toc.to_le_bytes());
        out[24..28].copy_from_slice(&self.block_compressor.to_le_bytes());
        out[28..32].copy_from_slice(&self.size_of_name_block.to_le_bytes());
        out[32..36].copy_from_slice(&self.uncomp_size_of_name_block.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, TreError> {
        if bytes.len() < TRE_HEADER_V5_SIZE {
            return Err(TreError::TruncatedArchive {
                needed: TRE_HEADER_V5_SIZE,
                available: bytes.len(),
            });
        }
        Ok(Self {
            token: u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
            version: u32::from_le_bytes(bytes[4..8].try_into().unwrap()),
            number_of_files: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
            toc_offset: u32::from_le_bytes(bytes[12..16].try_into().unwrap()),
            toc_compressor: u32::from_le_bytes(bytes[16..20].try_into().unwrap()),
            size_of_toc: u32::from_le_bytes(bytes[20..24].try_into().unwrap()),
            block_compressor: u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
            size_of_name_block: u32::from_le_bytes(bytes[28..32].try_into().unwrap()),
            uncomp_size_of_name_block: u32::from_le_bytes(bytes[32..36].try_into().unwrap()),
        })
    }
}

/// Validated metadata for one entry inside a `.tre` v5 archive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreEntryMeta {
    pub path: String,
    pub crc: u32,
    pub uncompressed_length: u32,
    pub offset: u32,
    pub compression: TreCompression,
    pub compressed_length: u32,
    pub file_name_offset: u32,
}

/// Errors produced while building, reading, or verifying `.tre` v5 archives.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TreError {
    #[error("invalid path or namespace: {0}")]
    Path(#[from] PathError),
    #[error("archive is empty (must contain at least one file)")]
    EmptyArchive,
    #[error("archive entry count {count} exceeds maximum {max}")]
    TooManyEntries { count: usize, max: usize },
    #[error("duplicate archive entry `{0}`")]
    DuplicateEntry(String),
    #[error("zero-length entry `{0}` is forbidden (deletion tombstone hazard)")]
    DeletionTombstone(String),
    #[error("archive size {size} exceeds maximum {max} bytes")]
    ArchiveTooLarge { size: u64, max: u64 },
    #[error("uncompressed size {size} exceeds maximum {max} bytes")]
    UncompressedSizeExceeded { size: u64, max: u64 },
    #[error("truncated archive: needed {needed} bytes, only {available} available")]
    TruncatedArchive { needed: usize, available: usize },
    #[error("invalid .tre magic token 0x{0:08x} (expected TAG_TREE 0x{TRE_TAG_TREE:08x})")]
    InvalidMagic(u32),
    #[error(
        "encrypted or unsupported .tre version 0x{0:08x} (only unencrypted TAG_0005 is allowed)"
    )]
    EncryptedOrUnsupportedVersion(u32),
    #[error("unsupported .tre compressor tag {0}")]
    UnsupportedCompressor(u32),
    #[error("invalid header layout: {0}")]
    InvalidHeaderLayout(String),
    #[error("trailing {0} unreferenced bytes after .tre filename block")]
    TrailingBytes(usize),
    #[error("invalid filename block: {0}")]
    InvalidNameBlock(String),
    #[error("invalid TOC entry bounds for `{context}`: {reason}")]
    InvalidEntryBounds { context: String, reason: String },
    #[error("overlapping payload extents in .tre archive")]
    OverlappingPayloads,
    #[error("TOC entry `{path}` CRC 0x{actual:08x} does not match expected 0x{expected:08x}")]
    EntryCrcMismatch {
        path: String,
        expected: u32,
        actual: u32,
    },
    #[error("TOC is not strictly sorted by (crc ASC, lowercase path ASC) at `{path}`")]
    UnsortedToc { path: String },
    #[error("zlib compression/decompression failed: {0}")]
    CompressionFailed(String),
    #[error("inflated length mismatch: expected {expected} bytes, got {actual}")]
    UncompressedLengthMismatch { expected: usize, actual: usize },
    #[error("archive entry `{0}` not found")]
    EntryNotFound(String),
    #[error("bundle_id `{0}` not found in manifest")]
    UnknownBundleId(String),
    #[error("bundle `{bundle_id}` byte size {actual} does not match manifest {expected}")]
    ChunkSizeMismatch {
        bundle_id: String,
        expected: u64,
        actual: u64,
    },
    #[error("bundle `{bundle_id}` sha256 `{actual}` does not match manifest `{expected}`")]
    ChunkDigestMismatch {
        bundle_id: String,
        expected: String,
        actual: String,
    },
    #[error("file `{path}` missing from bundle `{bundle_id}`")]
    MissingManifestFile { bundle_id: String, path: String },
    #[error("bundle `{bundle_id}` contains undeclared file `{path}`")]
    UndeclaredArchiveEntry { bundle_id: String, path: String },
    #[error("file `{path}` uncompressed size {actual} does not match manifest {expected}")]
    FileSizeMismatch {
        path: String,
        expected: u64,
        actual: u64,
    },
    #[error("file `{path}` sha256 `{actual}` does not match manifest `{expected}`")]
    FileDigestMismatch {
        path: String,
        expected: String,
        actual: String,
    },
}

/// Pure-Rust builder for unencrypted SWG `.tre` v5 (`TAG_TREE` / `TAG_0005`) archives.
#[derive(Clone, Debug)]
pub struct TreV5Builder {
    scope: TreScope,
    file_compression: TreCompression,
    toc_compression: TreCompression,
    name_block_compression: TreCompression,
    max_archive_bytes: u64,
    entries: BTreeMap<String, Vec<u8>>,
    /// Further names of entries.
    aliases: BTreeMap<String, String>,
}

impl TreV5Builder {
    /// Creates a new builder restricted to files strictly inside `namespace_prefix`
    /// (`shared/<origin_galaxy_id>/`).
    pub fn new(namespace_prefix: impl Into<String>) -> Result<Self, TreError> {
        let prefix = namespace_prefix.into();
        parse_namespace_prefix(&prefix)?;
        Ok(Self::with_scope(TreScope::Namespace(prefix)))
    }

    /// Creates a builder for an archive that players install themselves.
    pub(crate) fn for_mod() -> Self {
        Self::with_scope(TreScope::Mod)
    }

    fn with_scope(scope: TreScope) -> Self {
        Self {
            max_archive_bytes: scope.max_archive_bytes(),
            scope,
            file_compression: TreCompression::Zlib,
            toc_compression: TreCompression::Zlib,
            name_block_compression: TreCompression::Zlib,
            entries: BTreeMap::new(),
            aliases: BTreeMap::new(),
        }
    }

    pub fn with_file_compression(mut self, compression: TreCompression) -> Self {
        self.file_compression = compression;
        self
    }

    pub fn with_toc_compression(mut self, compression: TreCompression) -> Self {
        self.toc_compression = compression;
        self
    }

    pub fn with_name_block_compression(mut self, compression: TreCompression) -> Self {
        self.name_block_compression = compression;
        self
    }

    pub fn with_max_archive_bytes(mut self, max_bytes: u64) -> Self {
        self.max_archive_bytes = max_bytes.min(self.scope.max_archive_bytes());
        self
    }

    /// Adds a namespaced file to the archive. Rejects invalid paths, out-of-namespace paths,
    /// zero-length files (tombstones), oversized files, and duplicate paths.
    pub fn add_file(
        &mut self,
        path: impl Into<String>,
        data: Vec<u8>,
    ) -> Result<&mut Self, TreError> {
        let path = path.into();
        self.check_new_name(&path)?;
        if data.is_empty() {
            return Err(TreError::DeletionTombstone(path));
        }
        if data.len() as u64 > MAX_FILE_UNCOMPRESSED_BYTES {
            return Err(TreError::UncompressedSizeExceeded {
                size: data.len() as u64,
                max: MAX_FILE_UNCOMPRESSED_BYTES,
            });
        }
        self.entries.insert(path, data);
        Ok(self)
    }

    /// Gives an added file another name, which takes no more space than the name.
    pub(crate) fn add_alias(&mut self, name: String, of: &str) -> Result<(), TreError> {
        self.check_new_name(&name)?;
        if !self.entries.contains_key(of) {
            return Err(TreError::EntryNotFound(of.to_owned()));
        }
        self.aliases.insert(name, of.to_owned());
        Ok(())
    }

    fn check_new_name(&self, path: &str) -> Result<(), TreError> {
        self.scope.check(path)?;
        if self.entries.contains_key(path) || self.aliases.contains_key(path) {
            return Err(TreError::DuplicateEntry(path.to_owned()));
        }
        let (count, max) = (
            self.entries.len() + self.aliases.len() + 1,
            self.scope.max_entries(),
        );
        if count > max {
            return Err(TreError::TooManyEntries { count, max });
        }
        Ok(())
    }

    /// Encodes all added entries into a canonical, binary-searchable `.tre` v5 byte buffer.
    pub fn build(self) -> Result<Vec<u8>, TreError> {
        if self.entries.is_empty() {
            return Err(TreError::EmptyArchive);
        }

        // Compute CRC and sort strictly by (crc ASC, lowercase path ASC) to match
        // TreeFile::SearchTree::localExists binary search order.
        let files = self.entries.keys().map(|path| (path, path));
        let mut sorted: Vec<(u32, &str, &str)> = files
            .chain(&self.aliases)
            .map(|(name, file)| (swg_crc32(name.as_bytes()), name.as_str(), file.as_str()))
            .collect();
        sorted.sort_unstable();

        let mut total_uncomp: u64 = 0;
        let max_total = self.scope.max_total_bytes();
        for (_, _, file) in &sorted {
            total_uncomp = total_uncomp.saturating_add(self.entries[*file].len() as u64);
            if total_uncomp > max_total {
                return Err(TreError::UncompressedSizeExceeded {
                    size: total_uncomp,
                    max: max_total,
                });
            }
        }

        let mut out = Vec::new();
        out.resize(TRE_HEADER_V5_SIZE, 0u8);

        let mut raw_toc = Vec::with_capacity(sorted.len() * TRE_TOC_ENTRY_V5_SIZE);
        let mut raw_names = Vec::new();

        // Where each file's bytes were put: offset, compressor and compressed length.
        let mut written: HashMap<&str, (i32, i32, i32)> = HashMap::new();
        for (crc, path, file) in &sorted {
            let data = &self.entries[*file];
            let length =
                i32::try_from(data.len()).map_err(|_| TreError::UncompressedSizeExceeded {
                    size: data.len() as u64,
                    max: MAX_FILE_UNCOMPRESSED_BYTES,
                })?;
            let (offset, compressor, compressed_length) = match written.get(file) {
                Some(&payload) => payload,
                None => {
                    let payload = write_payload(&mut out, data, self.file_compression)?;
                    written.insert(file, payload);
                    payload
                }
            };

            let file_name_offset =
                i32::try_from(raw_names.len()).map_err(|_| TreError::ArchiveTooLarge {
                    size: raw_names.len() as u64,
                    max: i32::MAX as u64,
                })?;
            raw_names.extend_from_slice(path.as_bytes());
            raw_names.push(0u8);

            // TableOfContentsEntryV5 (24 bytes, little-endian)
            raw_toc.extend_from_slice(&crc.to_le_bytes());
            raw_toc.extend_from_slice(&length.to_le_bytes());
            raw_toc.extend_from_slice(&offset.to_le_bytes());
            raw_toc.extend_from_slice(&compressor.to_le_bytes());
            raw_toc.extend_from_slice(&compressed_length.to_le_bytes());
            raw_toc.extend_from_slice(&file_name_offset.to_le_bytes());
        }

        let toc_offset = u32::try_from(out.len()).map_err(|_| TreError::ArchiveTooLarge {
            size: out.len() as u64,
            max: self.max_archive_bytes,
        })?;

        let (toc_compressor, toc_bytes) = encode_tre_block(raw_toc, self.toc_compression)?;

        let uncomp_size_of_name_block =
            u32::try_from(raw_names.len()).map_err(|_| TreError::ArchiveTooLarge {
                size: raw_names.len() as u64,
                max: self.max_archive_bytes,
            })?;
        let (block_compressor, name_bytes) =
            encode_tre_block(raw_names, self.name_block_compression)?;

        let size_of_toc =
            u32::try_from(toc_bytes.len()).map_err(|_| TreError::ArchiveTooLarge {
                size: toc_bytes.len() as u64,
                max: self.max_archive_bytes,
            })?;
        let size_of_name_block =
            u32::try_from(name_bytes.len()).map_err(|_| TreError::ArchiveTooLarge {
                size: name_bytes.len() as u64,
                max: self.max_archive_bytes,
            })?;

        out.extend_from_slice(&toc_bytes);
        out.extend_from_slice(&name_bytes);

        if out.len() as u64 > self.max_archive_bytes {
            return Err(TreError::ArchiveTooLarge {
                size: out.len() as u64,
                max: self.max_archive_bytes,
            });
        }

        let header = TreV5Header {
            token: TRE_TAG_TREE,
            version: TRE_TAG_0005,
            number_of_files: sorted.len() as u32,
            toc_offset,
            toc_compressor,
            size_of_toc,
            block_compressor,
            size_of_name_block,
            uncomp_size_of_name_block,
        };
        out[0..TRE_HEADER_V5_SIZE].copy_from_slice(&header.encode());
        Ok(out)
    }
}

/// Appends a file's bytes and returns their offset, compressor and compressed length.
fn write_payload(
    out: &mut Vec<u8>,
    data: &[u8],
    compression: TreCompression,
) -> Result<(i32, i32, i32), TreError> {
    let too_large = |size: usize| TreError::ArchiveTooLarge {
        size: size as u64,
        max: i32::MAX as u64,
    };
    let offset = i32::try_from(out.len()).map_err(|_| too_large(out.len()))?;
    if compression == TreCompression::Zlib {
        let compressed = zlib_compress(data)?;
        if compressed.len() < data.len() {
            let length =
                i32::try_from(compressed.len()).map_err(|_| too_large(compressed.len()))?;
            out.extend_from_slice(&compressed);
            return Ok((offset, TRE_COMPRESSOR_ZLIB as i32, length));
        }
    }
    out.extend_from_slice(data);
    Ok((offset, TRE_COMPRESSOR_NONE as i32, 0))
}

/// Strict zero-copy `.tre` v5 reader and validator.
#[derive(Clone, Debug)]
pub struct TreV5Reader<'a> {
    data: &'a [u8],
    header: TreV5Header,
    entries: Vec<TreEntryMeta>,
}

impl<'a> TreV5Reader<'a> {
    /// Parses and validates an unencrypted `.tre` v5 archive against `namespace_prefix`.
    ///
    /// Rejects encrypted/non-v5 archives, deletion tombstones (`length == 0`), out-of-namespace
    /// paths, disallowed extensions, duplicate or unsorted TOC entries, overlapping payloads,
    /// trailing unreferenced bytes, and oversized/zip-bomb TOC or name blocks.
    pub fn parse(data: &'a [u8], namespace_prefix: &str) -> Result<Self, TreError> {
        parse_namespace_prefix(namespace_prefix)?;
        Self::parse_scope(data, &TreScope::Namespace(namespace_prefix.to_owned()))
    }

    /// Parses the archive of a mod as strictly. Several of its names may share one file's bytes.
    pub(crate) fn parse_mod(data: &'a [u8]) -> Result<Self, TreError> {
        Self::parse_scope(data, &TreScope::Mod)
    }

    fn parse_scope(data: &'a [u8], scope: &TreScope) -> Result<Self, TreError> {
        if data.len() as u64 > scope.max_archive_bytes() {
            return Err(TreError::ArchiveTooLarge {
                size: data.len() as u64,
                max: scope.max_archive_bytes(),
            });
        }
        let header = TreV5Header::decode(data)?;
        if header.token != TRE_TAG_TREE {
            return Err(TreError::InvalidMagic(header.token));
        }
        if header.version != TRE_TAG_0005 {
            return Err(TreError::EncryptedOrUnsupportedVersion(header.version));
        }
        if header.number_of_files == 0 {
            return Err(TreError::EmptyArchive);
        }
        let num_files = header.number_of_files as usize;
        if num_files > scope.max_entries() {
            return Err(TreError::TooManyEntries {
                count: num_files,
                max: scope.max_entries(),
            });
        }

        let toc_compression = TreCompression::from_raw(header.toc_compressor)?;
        let name_compression = TreCompression::from_raw(header.block_compressor)?;

        let toc_offset = header.toc_offset as usize;
        if toc_offset < TRE_HEADER_V5_SIZE || toc_offset >= data.len() {
            return Err(TreError::InvalidHeaderLayout(format!(
                "toc_offset {toc_offset} outside {}..{}",
                TRE_HEADER_V5_SIZE,
                data.len()
            )));
        }

        let expected_toc_uncomp = num_files
            .checked_mul(TRE_TOC_ENTRY_V5_SIZE)
            .ok_or_else(|| TreError::InvalidHeaderLayout("TOC size overflow".into()))?;

        let (toc_bytes, name_block_offset) = match toc_compression {
            TreCompression::None => {
                if header.size_of_toc != 0 && header.size_of_toc as usize != expected_toc_uncomp {
                    return Err(TreError::InvalidHeaderLayout(format!(
                        "uncompressed size_of_toc {} != expected {}",
                        header.size_of_toc, expected_toc_uncomp
                    )));
                }
                let end = toc_offset
                    .checked_add(expected_toc_uncomp)
                    .ok_or_else(|| TreError::InvalidHeaderLayout("TOC end overflow".into()))?;
                if end > data.len() {
                    return Err(TreError::TruncatedArchive {
                        needed: end,
                        available: data.len(),
                    });
                }
                (data[toc_offset..end].to_vec(), end)
            }
            TreCompression::Zlib => {
                let comp_len = header.size_of_toc as usize;
                if comp_len == 0 {
                    return Err(TreError::InvalidHeaderLayout(
                        "compressed TOC has zero size_of_toc".into(),
                    ));
                }
                let end = toc_offset
                    .checked_add(comp_len)
                    .ok_or_else(|| TreError::InvalidHeaderLayout("TOC end overflow".into()))?;
                if end > data.len() {
                    return Err(TreError::TruncatedArchive {
                        needed: end,
                        available: data.len(),
                    });
                }
                let inflated = zlib_inflate_exact(
                    &data[toc_offset..end],
                    expected_toc_uncomp,
                    expected_toc_uncomp,
                )?;
                (inflated, end)
            }
        };

        let max_name_block_bytes = scope.max_entries() * (scope.max_name_len() + 1);
        let uncomp_name_len = header.uncomp_size_of_name_block as usize;
        if uncomp_name_len == 0 {
            return Err(TreError::InvalidNameBlock(
                "uncomp_size_of_name_block must be > 0".into(),
            ));
        }
        if uncomp_name_len > max_name_block_bytes {
            return Err(TreError::UncompressedSizeExceeded {
                size: uncomp_name_len as u64,
                max: max_name_block_bytes as u64,
            });
        }

        let (name_block, archive_end) = match name_compression {
            TreCompression::None => {
                if header.size_of_name_block != 0
                    && header.size_of_name_block as usize != uncomp_name_len
                {
                    return Err(TreError::InvalidHeaderLayout(format!(
                        "uncompressed size_of_name_block {} != uncomp_size_of_name_block {}",
                        header.size_of_name_block, uncomp_name_len
                    )));
                }
                let end = name_block_offset
                    .checked_add(uncomp_name_len)
                    .ok_or_else(|| TreError::InvalidHeaderLayout("name block overflow".into()))?;
                if end > data.len() {
                    return Err(TreError::TruncatedArchive {
                        needed: end,
                        available: data.len(),
                    });
                }
                (data[name_block_offset..end].to_vec(), end)
            }
            TreCompression::Zlib => {
                let comp_len = header.size_of_name_block as usize;
                if comp_len == 0 {
                    return Err(TreError::InvalidHeaderLayout(
                        "compressed name block has zero size_of_name_block".into(),
                    ));
                }
                let end = name_block_offset
                    .checked_add(comp_len)
                    .ok_or_else(|| TreError::InvalidHeaderLayout("name block overflow".into()))?;
                if end > data.len() {
                    return Err(TreError::TruncatedArchive {
                        needed: end,
                        available: data.len(),
                    });
                }
                let inflated = zlib_inflate_exact(
                    &data[name_block_offset..end],
                    uncomp_name_len,
                    max_name_block_bytes,
                )?;
                (inflated, end)
            }
        };

        if archive_end != data.len() {
            return Err(TreError::TrailingBytes(data.len() - archive_end));
        }
        if *name_block.last().unwrap_or(&1) != 0 {
            return Err(TreError::InvalidNameBlock(
                "filename block is not NUL-terminated".into(),
            ));
        }

        let mut entries = Vec::with_capacity(num_files);
        let mut payload_spans: Vec<(usize, usize)> = Vec::with_capacity(num_files);
        let mut prev_sort_key: Option<(u32, String)> = None;
        let mut total_uncompressed: u64 = 0;

        for i in 0..num_files {
            let base = i * TRE_TOC_ENTRY_V5_SIZE;
            let raw = &toc_bytes[base..base + TRE_TOC_ENTRY_V5_SIZE];
            let crc = u32::from_le_bytes(raw[0..4].try_into().unwrap());
            let length = i32::from_le_bytes(raw[4..8].try_into().unwrap());
            let offset = i32::from_le_bytes(raw[8..12].try_into().unwrap());
            let compressor_raw = i32::from_le_bytes(raw[12..16].try_into().unwrap());
            let compressed_length = i32::from_le_bytes(raw[16..20].try_into().unwrap());
            let file_name_offset = i32::from_le_bytes(raw[20..24].try_into().unwrap());

            if file_name_offset < 0 || (file_name_offset as usize) >= name_block.len() {
                return Err(TreError::InvalidNameBlock(format!(
                    "entry {i} file_name_offset {file_name_offset} out of bounds"
                )));
            }
            let name_slice = &name_block[file_name_offset as usize..];
            let nul_pos = name_slice.iter().position(|&b| b == 0).ok_or_else(|| {
                TreError::InvalidNameBlock(format!("entry {i} filename not NUL-terminated"))
            })?;
            let path = std::str::from_utf8(&name_slice[..nul_pos])
                .map_err(|e| TreError::InvalidNameBlock(format!("entry {i} invalid UTF-8: {e}")))?
                .to_owned();

            // Enforce deletion tombstone prohibition before general bounds so callers get the
            // specific security error.
            if length == 0 {
                return Err(TreError::DeletionTombstone(path));
            }
            if length < 0 {
                return Err(TreError::InvalidEntryBounds {
                    context: path,
                    reason: format!("negative uncompressed length {length}"),
                });
            }
            let uncompressed_length = length as u32;
            if uncompressed_length as u64 > MAX_FILE_UNCOMPRESSED_BYTES {
                return Err(TreError::UncompressedSizeExceeded {
                    size: uncompressed_length as u64,
                    max: MAX_FILE_UNCOMPRESSED_BYTES,
                });
            }
            total_uncompressed = total_uncompressed.saturating_add(uncompressed_length as u64);
            if total_uncompressed > scope.max_total_bytes() {
                return Err(TreError::UncompressedSizeExceeded {
                    size: total_uncompressed,
                    max: scope.max_total_bytes(),
                });
            }

            scope.check(&path)?;

            let expected_crc = swg_crc32(path.as_bytes());
            if crc != expected_crc {
                return Err(TreError::EntryCrcMismatch {
                    path,
                    expected: expected_crc,
                    actual: crc,
                });
            }

            let sort_key = (crc, path.to_ascii_lowercase());
            if let Some(ref prev) = prev_sort_key {
                match sort_key.cmp(prev) {
                    std::cmp::Ordering::Equal => return Err(TreError::DuplicateEntry(path)),
                    std::cmp::Ordering::Less => return Err(TreError::UnsortedToc { path }),
                    std::cmp::Ordering::Greater => {}
                }
            }
            prev_sort_key = Some(sort_key);

            if compressor_raw < 0 {
                return Err(TreError::UnsupportedCompressor(compressor_raw as u32));
            }
            let compression = TreCompression::from_raw(compressor_raw as u32)?;

            if offset < TRE_HEADER_V5_SIZE as i32 {
                return Err(TreError::InvalidEntryBounds {
                    context: path,
                    reason: format!("payload offset {offset} overlaps HeaderV5"),
                });
            }
            let payload_start = offset as usize;

            let (stored_len, validated_comp_len) = match compression {
                TreCompression::None => {
                    if compressed_length != 0 && compressed_length != length {
                        return Err(TreError::InvalidEntryBounds {
                            context: path,
                            reason: format!(
                                "CT_none entry has invalid compressed_length {compressed_length} (expected 0 or {length})"
                            ),
                        });
                    }
                    (uncompressed_length as usize, compressed_length as u32)
                }
                TreCompression::Zlib => {
                    if compressed_length <= 0 {
                        return Err(TreError::InvalidEntryBounds {
                            context: path,
                            reason: format!(
                                "CT_zlib entry must have compressed_length > 0, got {compressed_length}"
                            ),
                        });
                    }
                    (compressed_length as usize, compressed_length as u32)
                }
            };

            let payload_end = payload_start.checked_add(stored_len).ok_or_else(|| {
                TreError::InvalidEntryBounds {
                    context: path.clone(),
                    reason: "payload range overflow".into(),
                }
            })?;
            if payload_end > toc_offset {
                return Err(TreError::InvalidEntryBounds {
                    context: path,
                    reason: format!(
                        "payload range {payload_start}..{payload_end} exceeds toc_offset {toc_offset}"
                    ),
                });
            }
            payload_spans.push((payload_start, payload_end));

            entries.push(TreEntryMeta {
                path,
                crc,
                uncompressed_length,
                offset: offset as u32,
                compression,
                compressed_length: validated_comp_len,
                file_name_offset: file_name_offset as u32,
            });
        }

        // Reject overlapping payload extents.
        payload_spans.sort_unstable();
        if *scope == TreScope::Mod {
            payload_spans.dedup();
        }
        for pair in payload_spans.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(TreError::OverlappingPayloads);
            }
        }

        Ok(Self {
            data,
            header,
            entries,
        })
    }

    pub fn header(&self) -> TreV5Header {
        self.header
    }

    pub fn entries(&self) -> &[TreEntryMeta] {
        &self.entries
    }

    /// Binary-searches the TOC by `(crc ASC, ASCII case-insensitive path ASC)` matching
    /// `TreeFile::find` + `TreeFile::SearchTree::localExists` (`TreeFile_SearchNode.cpp:587-611`).
    pub fn find(&self, path: &str) -> Option<&TreEntryMeta> {
        let crc = swg_crc32_normalized(path);
        let normalized: String = path
            .chars()
            .map(|c| match c {
                '\\' => '/',
                other => other.to_ascii_lowercase(),
            })
            .collect();
        self.entries
            .binary_search_by(|entry| {
                entry
                    .crc
                    .cmp(&crc)
                    .then_with(|| entry.path.cmp(&normalized))
            })
            .ok()
            .map(|idx| &self.entries[idx])
    }

    /// Reads and (when zlib-compressed) strictly inflates `entry`, validating that `entry`
    /// belongs to this archive and that its byte range is within archive bounds using checked
    /// arithmetic, while enforcing exact declared uncompressed size and
    /// [`MAX_FILE_UNCOMPRESSED_BYTES`] to defeat zip bombs.
    pub fn read_entry(&self, entry: &TreEntryMeta) -> Result<Vec<u8>, TreError> {
        if self.find(&entry.path) != Some(entry) {
            return Err(TreError::InvalidEntryBounds {
                context: entry.path.clone(),
                reason: "entry does not match any validated entry in this .tre archive".into(),
            });
        }
        if entry.uncompressed_length == 0 {
            return Err(TreError::DeletionTombstone(entry.path.clone()));
        }
        if entry.uncompressed_length as u64 > MAX_FILE_UNCOMPRESSED_BYTES {
            return Err(TreError::UncompressedSizeExceeded {
                size: entry.uncompressed_length as u64,
                max: MAX_FILE_UNCOMPRESSED_BYTES,
            });
        }
        let start = entry.offset as usize;
        if start < TRE_HEADER_V5_SIZE {
            return Err(TreError::InvalidEntryBounds {
                context: entry.path.clone(),
                reason: format!("payload offset {start} overlaps HeaderV5"),
            });
        }
        let stored_len = match entry.compression {
            TreCompression::None => entry.uncompressed_length as usize,
            TreCompression::Zlib => {
                if entry.compressed_length == 0 {
                    return Err(TreError::InvalidEntryBounds {
                        context: entry.path.clone(),
                        reason: "CT_zlib entry must have compressed_length > 0".into(),
                    });
                }
                entry.compressed_length as usize
            }
        };
        let end = start
            .checked_add(stored_len)
            .ok_or_else(|| TreError::InvalidEntryBounds {
                context: entry.path.clone(),
                reason: "payload range overflow".into(),
            })?;
        let toc_offset = self.header.toc_offset as usize;
        if end > toc_offset || end > self.data.len() {
            return Err(TreError::InvalidEntryBounds {
                context: entry.path.clone(),
                reason: format!(
                    "payload range {start}..{end} exceeds archive bounds (toc_offset={toc_offset}, len={})",
                    self.data.len()
                ),
            });
        }
        let slice = self
            .data
            .get(start..end)
            .ok_or_else(|| TreError::InvalidEntryBounds {
                context: entry.path.clone(),
                reason: format!("payload range {start}..{end} out of archive bounds"),
            })?;

        match entry.compression {
            TreCompression::None => Ok(slice.to_vec()),
            TreCompression::Zlib => zlib_inflate_exact(
                slice,
                entry.uncompressed_length as usize,
                MAX_FILE_UNCOMPRESSED_BYTES as usize,
            ),
        }
    }

    /// Locates `path` via binary search and returns its verified uncompressed bytes.
    pub fn read_file(&self, path: &str) -> Result<Vec<u8>, TreError> {
        let entry = self
            .find(path)
            .ok_or_else(|| TreError::EntryNotFound(path.to_owned()))?;
        self.read_entry(entry)
    }
}

/// Strictly verifies a `.tre` v5 bundle chunk against its [`AssetManifest`] declaration:
/// 1. Chunk byte length and SHA-256 match `manifest.bundles[bundle_id]`.
/// 2. `.tre` v5 header, TOC, filename block, namespace, extension allowlist, tombstone ban,
///    payload bounds, and sort order all pass [`TreV5Reader::parse`].
/// 3. Exact 1-to-1 file set match (no missing files and no undeclared smuggled entries).
/// 4. Every file inflates within its declared size and matches `ManifestFile.sha256`.
pub fn verify_tre_v5_against_manifest(
    tre_bytes: &[u8],
    manifest: &AssetManifest,
    bundle_id: &str,
) -> Result<(), TreError> {
    verify_tre_v5_against_manifest_inner(tre_bytes, manifest, bundle_id, None)
}

/// Variant of [`verify_tre_v5_against_manifest`] that cooperatively aborts early when `cancel`
/// becomes `true` (returning `Ok(false)` on cancellation, `Ok(true)` when fully verified).
pub(crate) fn verify_tre_v5_against_manifest_cancellable(
    archive_bytes: &[u8],
    manifest: &AssetManifest,
    bundle_id: &str,
    cancel: &AtomicBool,
) -> Result<bool, TreError> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(false);
    }
    match verify_tre_v5_against_manifest_inner(archive_bytes, manifest, bundle_id, Some(cancel)) {
        Ok(()) => Ok(!cancel.load(Ordering::Relaxed)),
        Err(err) => Err(err),
    }
}

fn verify_tre_v5_against_manifest_inner(
    archive_bytes: &[u8],
    manifest: &AssetManifest,
    bundle_id: &str,
    cancel: Option<&AtomicBool>,
) -> Result<(), TreError> {
    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Ok(());
    }
    let chunk = manifest
        .bundles
        .iter()
        .find(|b| b.id == bundle_id)
        .ok_or_else(|| TreError::UnknownBundleId(bundle_id.to_owned()))?;

    let actual_chunk_size = archive_bytes.len() as u64;
    if actual_chunk_size != chunk.size_bytes {
        return Err(TreError::ChunkSizeMismatch {
            bundle_id: bundle_id.to_owned(),
            expected: chunk.size_bytes,
            actual: actual_chunk_size,
        });
    }
    let actual_chunk_digest = sha256_hex(archive_bytes);
    if actual_chunk_digest != chunk.sha256 {
        return Err(TreError::ChunkDigestMismatch {
            bundle_id: bundle_id.to_owned(),
            expected: chunk.sha256.clone(),
            actual: actual_chunk_digest,
        });
    }

    if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
        return Ok(());
    }
    let reader = TreV5Reader::parse(archive_bytes, &manifest.namespace_prefix)?;

    let mut expected_files: HashMap<&str, (u64, &str)> = HashMap::new();
    for file in &manifest.files {
        if file.bundle_id == bundle_id {
            expected_files.insert(file.path.as_str(), (file.size_bytes, file.sha256.as_str()));
        }
    }

    for entry in reader.entries() {
        if !expected_files.contains_key(entry.path.as_str()) {
            return Err(TreError::UndeclaredArchiveEntry {
                bundle_id: bundle_id.to_owned(),
                path: entry.path.clone(),
            });
        }
    }

    for (path, (expected_size, expected_sha256)) in expected_files {
        if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Ok(());
        }
        let entry = reader
            .find(path)
            .ok_or_else(|| TreError::MissingManifestFile {
                bundle_id: bundle_id.to_owned(),
                path: path.to_owned(),
            })?;
        if entry.uncompressed_length as u64 != expected_size {
            return Err(TreError::FileSizeMismatch {
                path: path.to_owned(),
                expected: expected_size,
                actual: entry.uncompressed_length as u64,
            });
        }
        let data = reader.read_entry(entry)?;
        if data.len() as u64 != expected_size {
            return Err(TreError::FileSizeMismatch {
                path: path.to_owned(),
                expected: expected_size,
                actual: data.len() as u64,
            });
        }
        let actual_digest = sha256_hex(&data);
        if actual_digest != expected_sha256 {
            return Err(TreError::FileDigestMismatch {
                path: path.to_owned(),
                expected: expected_sha256.to_owned(),
                actual: actual_digest,
            });
        }
    }

    Ok(())
}

fn encode_tre_block(raw: Vec<u8>, compression: TreCompression) -> Result<(u32, Vec<u8>), TreError> {
    match compression {
        TreCompression::None => Ok((TRE_COMPRESSOR_NONE, raw)),
        TreCompression::Zlib => {
            let compressed = zlib_compress(&raw)?;
            if compressed.len() < raw.len() {
                Ok((TRE_COMPRESSOR_ZLIB, compressed))
            } else {
                Ok((TRE_COMPRESSOR_NONE, raw))
            }
        }
    }
}

fn zlib_compress(input: &[u8]) -> Result<Vec<u8>, TreError> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(input)
        .map_err(|e| TreError::CompressionFailed(e.to_string()))?;
    encoder
        .finish()
        .map_err(|e| TreError::CompressionFailed(e.to_string()))
}

fn zlib_inflate_exact(
    compressed: &[u8],
    expected_len: usize,
    max_len: usize,
) -> Result<Vec<u8>, TreError> {
    if expected_len > max_len {
        return Err(TreError::UncompressedSizeExceeded {
            size: expected_len as u64,
            max: max_len as u64,
        });
    }
    let mut decoder = ZlibDecoder::new(compressed);
    let mut out = Vec::with_capacity(expected_len.min(64 * 1024));
    let limit = (expected_len as u64).saturating_add(1);
    (&mut decoder)
        .take(limit)
        .read_to_end(&mut out)
        .map_err(|e| TreError::CompressionFailed(e.to_string()))?;
    if out.len() != expected_len {
        return Err(TreError::UncompressedLengthMismatch {
            expected: expected_len,
            actual: out.len(),
        });
    }
    // Verify the stream finished cleanly without truncated or trailing data.
    let mut probe = [0u8; 1];
    let extra = decoder
        .read(&mut probe)
        .map_err(|e| TreError::CompressionFailed(e.to_string()))?;
    if extra != 0 {
        return Err(TreError::UncompressedLengthMismatch {
            expected: expected_len,
            actual: expected_len + extra,
        });
    }
    if decoder.total_in() != compressed.len() as u64 {
        return Err(TreError::CompressionFailed(format!(
            "zlib stream consumed {} of {} compressed bytes",
            decoder.total_in(),
            compressed.len()
        )));
    }
    Ok(out)
}
