//! SWG asset bundle builder: ingests SWG files, scans IFF chunks for asset references,
//! namespaces custom files under `shared/<origin_galaxy_id>/...` (rewriting intra-bundle IFF
//! string references while preserving stock base references), packs size-bounded `.tre` v5
//! chunks, and emits a signed [`SignedAssetManifest`].

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use sg_modules::AssetPackId;

use crate::iff_schema::{NameField, NameKind, Place};
use crate::lookup::{
    lookup_names, scoped_base_name, FLORA_EXTENSIONS, PREPENDED_FOLDERS, TERRAIN_COMPANIONS,
};
use crate::manifest::{
    sha256_hex, validate_asset_url, AssetManifest, BundleChunk, ManifestError, ManifestFile,
    ManifestSigner, ManifestTemplate, ManifestTemplateKind, SignedAssetManifest,
    MANIFEST_SCHEMA_VERSION, MAX_BUNDLE_CHUNK_BYTES, MAX_CHUNKS_PER_MANIFEST,
    MAX_FILE_UNCOMPRESSED_BYTES,
};
use crate::path::{
    is_allowed_asset_extension, namespace_prefix_for, swg_crc32_normalized,
    validate_canonical_path, validate_namespaced_path, validate_origin_galaxy_id,
    validate_path_syntax, PathError,
};
use crate::tre::{
    TreCompression, TreError, TreV5Builder, TRE_HEADER_V5_SIZE, TRE_TOC_ENTRY_V5_SIZE,
};

const MAX_IFF_DEPTH: usize = 64;

/// Longest name, including those of [`lookup_names`], that fits the client's path buffers.
const MAX_LOOKUP_NAME_LEN: usize = 255;

/// Configuration for [`BundleBuilder`].
#[derive(Clone, Debug)]
pub struct BundleBuildConfig {
    pub asset_pack_id: AssetPackId,
    pub origin_galaxy_id: String,
    /// Base URL where `<sha256>.tre` chunk files will be hosted (e.g. `https://cdn.lowlight.example/blobs`).
    pub base_url: String,
    pub issued_at_unix: u64,
    pub expires_at_unix: Option<u64>,
    /// Maximum byte size per emitted `.tre` v5 chunk (clamped to [`MAX_BUNDLE_CHUNK_BYTES`]).
    pub max_chunk_bytes: u64,
    pub file_compression: TreCompression,
    pub toc_compression: TreCompression,
    pub name_block_compression: TreCompression,
    /// Allows `http://127.0.0.1...`, `http://[::1]...`, or `http://localhost...` base URLs for
    /// local development and tests.
    pub allow_loopback_http: bool,
}

impl BundleBuildConfig {
    /// Creates a configuration with standard zlib compression and [`MAX_BUNDLE_CHUNK_BYTES`] limit.
    pub fn new(
        asset_pack_id: impl Into<AssetPackId>,
        origin_galaxy_id: impl Into<String>,
        base_url: impl Into<String>,
        issued_at_unix: u64,
    ) -> Self {
        Self {
            asset_pack_id: asset_pack_id.into(),
            origin_galaxy_id: origin_galaxy_id.into(),
            base_url: base_url.into(),
            issued_at_unix,
            expires_at_unix: None,
            max_chunk_bytes: MAX_BUNDLE_CHUNK_BYTES,
            file_compression: TreCompression::Zlib,
            toc_compression: TreCompression::Zlib,
            name_block_compression: TreCompression::Zlib,
            allow_loopback_http: false,
        }
    }
}

/// One built, content-addressed `.tre` v5 chunk produced by [`BundleBuilder::build`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltChunk {
    pub id: String,
    pub filename: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub bytes: Vec<u8>,
}

/// Complete output of [`BundleBuilder::build`]: signed manifest plus all `.tre` v5 chunk payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltPack {
    pub signed_manifest: SignedAssetManifest,
    pub chunks: Vec<BuiltChunk>,
}

/// Filesystem paths written by [`BuiltPack::write_to_dir`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuiltPackPaths {
    pub manifest_path: PathBuf,
    pub blob_paths: Vec<PathBuf>,
}

impl BuiltPack {
    /// Writes `manifest.json` and `blobs/<sha256>.tre` files under `out_dir`.
    ///
    /// Serializes `manifest.json` using pretty-printed JSON when it fits within
    /// `MAX_MANIFEST_BYTES`, falling back to compact JSON otherwise, and returning an error if
    /// even compact JSON exceeds `MAX_MANIFEST_BYTES`.
    pub fn write_to_dir(&self, out_dir: impl AsRef<Path>) -> Result<BuiltPackPaths, BuilderError> {
        let manifest_json = self.signed_manifest.to_bounded_json_bytes()?;

        let out_dir = out_dir.as_ref();
        let blobs_dir = out_dir.join("blobs");
        fs::create_dir_all(&blobs_dir).map_err(|e| BuilderError::Io {
            path: blobs_dir.clone(),
            message: e.to_string(),
        })?;

        let mut blob_paths = Vec::with_capacity(self.chunks.len());
        for chunk in &self.chunks {
            let blob_path = blobs_dir.join(&chunk.filename);
            fs::write(&blob_path, &chunk.bytes).map_err(|e| BuilderError::Io {
                path: blob_path.clone(),
                message: e.to_string(),
            })?;
            blob_paths.push(blob_path);
        }

        let manifest_path = out_dir.join("manifest.json");
        fs::write(&manifest_path, manifest_json).map_err(|e| BuilderError::Io {
            path: manifest_path.clone(),
            message: e.to_string(),
        })?;

        Ok(BuiltPackPaths {
            manifest_path,
            blob_paths,
        })
    }
}

/// Errors produced while scanning IFF dependencies or building an asset pack bundle.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum BuilderError {
    #[error("path or identifier error: {0}")]
    Path(#[from] PathError),
    #[error("manifest error: {0}")]
    Manifest(#[from] ManifestError),
    #[error(".tre v5 build error: {0}")]
    Tre(#[from] TreError),
    #[error("invalid base_url `{0}`")]
    InvalidBaseUrl(String),
    #[error("invalid max_chunk_bytes {0} (must be between 1 and {MAX_BUNDLE_CHUNK_BYTES})")]
    InvalidMaxChunkBytes(u64),
    #[error("no files added to bundle builder")]
    EmptyInput,
    #[error("duplicate input file `{0}`")]
    DuplicateFile(String),
    #[error("input file `{0}` is empty (zero-length assets are forbidden)")]
    EmptyFile(String),
    #[error("input file `{path}` size {size} exceeds maximum {max} bytes")]
    FileTooLarge { path: String, size: u64, max: u64 },
    #[error("declared template `{0}` was not added as an input file")]
    UnknownTemplateFile(String),
    #[error("IFF parse error in `{path}`: {reason}")]
    IffParse { path: String, reason: String },
    #[error(
        "`{path}` would name `{name}`, longer than the {MAX_BUFFERED_NAME_LEN} bytes that \
         the client reads there"
    )]
    NameTooLong { path: String, name: String },
    #[error(
        "`{path}` mentions the pack's `{reference}` in chunk {chunk} of {form}, whose layout is not \
         known, so the name cannot be changed to where the pack's files are mounted"
    )]
    UnknownReference {
        path: String,
        form: String,
        chunk: String,
        reference: String,
    },
    #[error("single file `{path}` cannot fit within max_chunk_bytes ({max_chunk_bytes} bytes)")]
    FileExceedsMaxChunkBytes { path: String, max_chunk_bytes: u64 },
    #[error("partitioning produced {count} chunks, exceeding maximum {max}")]
    TooManyChunks { count: usize, max: usize },
    #[error("symlink `{}` is not allowed in bundle input directory", path.display())]
    SymlinkNotAllowed { path: PathBuf },
    #[error("input path `{}` escapes bundle root `{}`", path.display(), root.display())]
    PathEscapesRoot { path: PathBuf, root: PathBuf },
    #[error("I/O error at `{}`: {message}", path.display())]
    Io { path: PathBuf, message: String },
}

/// Builds a signed asset pack manifest and size-bounded `.tre` v5 chunks from SWG asset files.
#[derive(Clone, Debug)]
pub struct BundleBuilder {
    config: BundleBuildConfig,
    namespace_prefix: String,
    /// Canonical path -> raw input bytes.
    files: BTreeMap<String, Vec<u8>>,
    /// Explicit template declarations: canonical path -> template kind.
    explicit_templates: BTreeMap<String, ManifestTemplateKind>,
}

impl BundleBuilder {
    /// Creates a new [`BundleBuilder`] after validating origin, URL, and chunk-size policy.
    pub fn new(config: BundleBuildConfig) -> Result<Self, BuilderError> {
        validate_origin_galaxy_id(&config.origin_galaxy_id)?;
        let namespace_prefix = namespace_prefix_for(&config.origin_galaxy_id)?;
        if config.max_chunk_bytes == 0 || config.max_chunk_bytes > MAX_BUNDLE_CHUNK_BYTES {
            return Err(BuilderError::InvalidMaxChunkBytes(config.max_chunk_bytes));
        }
        let probe_url = format!("{}/probe.tre", config.base_url.trim_end_matches('/'));
        if !validate_asset_url(&probe_url, config.allow_loopback_http) {
            return Err(BuilderError::InvalidBaseUrl(config.base_url));
        }
        Ok(Self {
            config,
            namespace_prefix,
            files: BTreeMap::new(),
            explicit_templates: BTreeMap::new(),
        })
    }

    /// Returns this builder's virtual namespace prefix (`shared/<origin_galaxy_id>/`).
    pub fn namespace_prefix(&self) -> &str {
        &self.namespace_prefix
    }

    /// Adds a single asset file. Accepts either a canonical path (e.g.
    /// `appearance/festival_robe.apt`) or a path already prefixed with this builder's
    /// `namespace_prefix`.
    pub fn add_file(
        &mut self,
        path: impl AsRef<str>,
        bytes: Vec<u8>,
    ) -> Result<&mut Self, BuilderError> {
        let canonical = self.normalize_input_to_canonical(path.as_ref())?;
        if bytes.is_empty() {
            return Err(BuilderError::EmptyFile(canonical));
        }
        if bytes.len() as u64 > MAX_FILE_UNCOMPRESSED_BYTES {
            return Err(BuilderError::FileTooLarge {
                path: canonical,
                size: bytes.len() as u64,
                max: MAX_FILE_UNCOMPRESSED_BYTES,
            });
        }
        if self.files.contains_key(&canonical) {
            return Err(BuilderError::DuplicateFile(canonical));
        }
        self.files.insert(canonical, bytes);
        Ok(self)
    }

    /// Adds a template file and explicitly registers its [`ManifestTemplateKind`].
    pub fn add_template(
        &mut self,
        path: impl AsRef<str>,
        kind: ManifestTemplateKind,
        bytes: Vec<u8>,
    ) -> Result<&mut Self, BuilderError> {
        let canonical = self.normalize_input_to_canonical(path.as_ref())?;
        self.add_file(&canonical, bytes)?;
        self.explicit_templates.insert(canonical, kind);
        Ok(self)
    }

    /// Explicitly declares (or overrides) the [`ManifestTemplateKind`] for a canonical template
    /// path in this bundle.
    pub fn declare_template(
        &mut self,
        path: impl AsRef<str>,
        kind: ManifestTemplateKind,
    ) -> Result<&mut Self, BuilderError> {
        let canonical = self.normalize_input_to_canonical(path.as_ref())?;
        self.explicit_templates.insert(canonical, kind);
        Ok(self)
    }

    /// Recursively ingests all files from `input_dir` using their relative paths.
    ///
    /// Rejects any symlink (file or directory) encountered at or below `input_dir` and verifies
    /// canonical path containment under `input_dir`.
    pub fn add_directory(
        &mut self,
        input_dir: impl AsRef<Path>,
    ) -> Result<&mut Self, BuilderError> {
        let root = input_dir.as_ref();
        let root_meta = fs::symlink_metadata(root).map_err(|e| BuilderError::Io {
            path: root.to_path_buf(),
            message: e.to_string(),
        })?;
        if root_meta.file_type().is_symlink() {
            return Err(BuilderError::SymlinkNotAllowed {
                path: root.to_path_buf(),
            });
        }
        let canonical_root = fs::canonicalize(root).map_err(|e| BuilderError::Io {
            path: root.to_path_buf(),
            message: e.to_string(),
        })?;

        let mut discovered = Vec::new();
        collect_dir_files(root, &canonical_root, root, &mut discovered)?;
        discovered.sort_by(|a, b| a.0.cmp(&b.0));

        for (rel_path, bytes) in discovered {
            self.add_file(&rel_path, bytes)?;
        }
        Ok(self)
    }

    /// Processes all input files (scanning and rewriting intra-bundle IFF references into
    /// `shared/<origin_galaxy_id>/...`), packs size-bounded `.tre` v5 chunks, and signs the
    /// resulting [`AssetManifest`] with `signer`.
    pub fn build(self, signer: &ManifestSigner) -> Result<BuiltPack, BuilderError> {
        if self.files.is_empty() {
            return Err(BuilderError::EmptyInput);
        }

        // Verify all explicitly declared templates correspond to input files.
        for canonical in self.explicit_templates.keys() {
            if !self.files.contains_key(canonical) {
                return Err(BuilderError::UnknownTemplateFile(canonical.clone()));
            }
        }

        // Map canonical path -> mounted path (`shared/<origin>/<canonical>`).
        let mut canonical_to_mounted = BTreeMap::new();
        for canonical in self.files.keys() {
            let mounted = format!("{}{canonical}", self.namespace_prefix);
            let names = lookup_names(&self.namespace_prefix, canonical);
            if let Some(name) = names.into_iter().find(|n| n.len() > MAX_LOOKUP_NAME_LEN) {
                return Err(BuilderError::Path(PathError::PathTooLong {
                    len: name.len(),
                    path: name,
                    max: MAX_LOOKUP_NAME_LEN,
                }));
            }
            canonical_to_mounted.insert(canonical.clone(), mounted);
        }
        let pack = PackPaths {
            publisher: &self.config.origin_galaxy_id,
            namespace_prefix: &self.namespace_prefix,
            canonical_to_mounted: &canonical_to_mounted,
        };

        // Process each file: scan + rewrite IFF intra-bundle refs, compute post-rewrite sha256.
        struct ProcessedFile {
            canonical_path: String,
            mounted_path: String,
            bytes: Vec<u8>,
            sha256: String,
            deps: Vec<String>,
        }

        let mut processed: Vec<ProcessedFile> = Vec::with_capacity(self.files.len());
        for (canonical, raw_bytes) in self.files {
            let mounted = canonical_to_mounted[&canonical].clone();
            let (final_bytes, deps) = rewrite_and_collect_deps(&canonical, &raw_bytes, &pack)?;
            if final_bytes.len() as u64 > MAX_FILE_UNCOMPRESSED_BYTES {
                return Err(BuilderError::FileTooLarge {
                    path: mounted,
                    size: final_bytes.len() as u64,
                    max: MAX_FILE_UNCOMPRESSED_BYTES,
                });
            }
            let sha256 = sha256_hex(&final_bytes);
            processed.push(ProcessedFile {
                canonical_path: canonical,
                mounted_path: mounted,
                bytes: final_bytes,
                sha256,
                deps,
            });
        }
        processed.sort_by(|a, b| a.mounted_path.cmp(&b.mounted_path));

        // Partition files into size-bounded .tre v5 chunks.
        let mut built_chunks: Vec<BuiltChunk> = Vec::new();
        let mut file_bundle_assignments: BTreeMap<String, String> = BTreeMap::new();

        let mut current_indices: Vec<usize> = Vec::new();
        let mut current_worst_case_bytes: u64 = TRE_HEADER_V5_SIZE as u64;

        let build_chunk_bytes =
            |indices: &[usize], files: &[ProcessedFile]| -> Result<Vec<u8>, TreError> {
                let mut tre = TreV5Builder::new(&self.namespace_prefix)?
                    .with_file_compression(self.config.file_compression)
                    .with_toc_compression(self.config.toc_compression)
                    .with_name_block_compression(self.config.name_block_compression)
                    .with_max_archive_bytes(self.config.max_chunk_bytes);
                for &idx in indices {
                    tre.add_file(&files[idx].mounted_path, files[idx].bytes.clone())?;
                }
                tre.build()
            };

        let finalize_chunk = |indices: &[usize],
                              files: &[ProcessedFile],
                              built_chunks: &mut Vec<BuiltChunk>,
                              assignments: &mut BTreeMap<String, String>|
         -> Result<(), BuilderError> {
            if built_chunks.len() >= MAX_CHUNKS_PER_MANIFEST {
                return Err(BuilderError::TooManyChunks {
                    count: built_chunks.len() + 1,
                    max: MAX_CHUNKS_PER_MANIFEST,
                });
            }
            let tre_bytes = build_chunk_bytes(indices, files)?;
            let chunk_id = format!("chunk-{:03}", built_chunks.len());
            let sha256 = sha256_hex(&tre_bytes);
            let filename = format!("{sha256}.tre");
            let url = format!("{}/{filename}", self.config.base_url.trim_end_matches('/'));
            let size_bytes = tre_bytes.len() as u64;

            for &idx in indices {
                assignments.insert(files[idx].mounted_path.clone(), chunk_id.clone());
            }
            built_chunks.push(BuiltChunk {
                id: chunk_id,
                filename,
                url,
                sha256,
                size_bytes,
                bytes: tre_bytes,
            });
            Ok(())
        };

        for idx in 0..processed.len() {
            let entry_overhead = processed[idx].bytes.len() as u64
                + TRE_TOC_ENTRY_V5_SIZE as u64
                + (processed[idx].mounted_path.len() as u64 + 1);

            if current_indices.is_empty() {
                if TRE_HEADER_V5_SIZE as u64 + entry_overhead > self.config.max_chunk_bytes {
                    // Verify whether compression allows this single file to fit.
                    if let Err(TreError::ArchiveTooLarge { .. }) =
                        build_chunk_bytes(&[idx], &processed)
                    {
                        return Err(BuilderError::FileExceedsMaxChunkBytes {
                            path: processed[idx].mounted_path.clone(),
                            max_chunk_bytes: self.config.max_chunk_bytes,
                        });
                    }
                }
                current_indices.push(idx);
                current_worst_case_bytes = TRE_HEADER_V5_SIZE as u64 + entry_overhead;
                continue;
            }

            if current_worst_case_bytes.saturating_add(entry_overhead)
                <= self.config.max_chunk_bytes
            {
                current_indices.push(idx);
                current_worst_case_bytes += entry_overhead;
                continue;
            }

            // Conservative bound exceeded: trial-build with compression to check exact fit.
            let mut candidate = current_indices.clone();
            candidate.push(idx);
            match build_chunk_bytes(&candidate, &processed) {
                Ok(_) => {
                    current_indices = candidate;
                    current_worst_case_bytes =
                        current_worst_case_bytes.saturating_add(entry_overhead);
                }
                Err(TreError::ArchiveTooLarge { .. }) => {
                    finalize_chunk(
                        &current_indices,
                        &processed,
                        &mut built_chunks,
                        &mut file_bundle_assignments,
                    )?;
                    // Verify the new file fits on its own in a fresh chunk.
                    if TRE_HEADER_V5_SIZE as u64 + entry_overhead > self.config.max_chunk_bytes {
                        if let Err(TreError::ArchiveTooLarge { .. }) =
                            build_chunk_bytes(&[idx], &processed)
                        {
                            return Err(BuilderError::FileExceedsMaxChunkBytes {
                                path: processed[idx].mounted_path.clone(),
                                max_chunk_bytes: self.config.max_chunk_bytes,
                            });
                        }
                    }
                    current_indices.clear();
                    current_indices.push(idx);
                    current_worst_case_bytes = TRE_HEADER_V5_SIZE as u64 + entry_overhead;
                }
                Err(other) => return Err(BuilderError::Tre(other)),
            }
        }

        if !current_indices.is_empty() {
            finalize_chunk(
                &current_indices,
                &processed,
                &mut built_chunks,
                &mut file_bundle_assignments,
            )?;
        }

        // Build manifest arrays (all strictly sorted).
        let bundles: Vec<BundleChunk> = built_chunks
            .iter()
            .map(|c| BundleChunk {
                id: c.id.clone(),
                url: c.url.clone(),
                sha256: c.sha256.clone(),
                size_bytes: c.size_bytes,
            })
            .collect();

        let files: Vec<ManifestFile> = processed
            .iter()
            .map(|f| ManifestFile {
                path: f.mounted_path.clone(),
                bundle_id: file_bundle_assignments[&f.mounted_path].clone(),
                size_bytes: f.bytes.len() as u64,
                sha256: f.sha256.clone(),
                deps: f.deps.clone(),
            })
            .collect();

        let mut templates: Vec<ManifestTemplate> = Vec::new();
        for f in &processed {
            let kind = self
                .explicit_templates
                .get(&f.canonical_path)
                .copied()
                .or_else(|| infer_template_kind(&f.canonical_path));
            if let Some(kind) = kind {
                let mounted_crc = swg_crc32_normalized(&f.mounted_path);
                templates.push(ManifestTemplate {
                    canonical_path: f.canonical_path.clone(),
                    mounted_path: f.mounted_path.clone(),
                    mounted_crc,
                    kind,
                    root_file: f.mounted_path.clone(),
                });
            }
        }
        templates.sort_by(|a, b| a.canonical_path.cmp(&b.canonical_path));

        let manifest = AssetManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            asset_pack_id: self.config.asset_pack_id,
            origin_galaxy_id: self.config.origin_galaxy_id,
            namespace_prefix: self.namespace_prefix,
            issued_at_unix: self.config.issued_at_unix,
            expires_at_unix: self.config.expires_at_unix,
            bundles,
            files,
            templates,
            key_id: Some(signer.key_id()),
        };

        let signed_manifest =
            signer.sign_with_options(manifest, self.config.allow_loopback_http)?;

        Ok(BuiltPack {
            signed_manifest,
            chunks: built_chunks,
        })
    }

    fn normalize_input_to_canonical(&self, raw: &str) -> Result<String, BuilderError> {
        let canonical = if let Some(stripped) = raw.strip_prefix(&self.namespace_prefix) {
            validate_canonical_path(stripped)?;
            stripped.to_owned()
        } else if raw.starts_with("shared/") {
            return Err(BuilderError::Path(PathError::CrossGalaxyReference {
                path: raw.to_owned(),
                namespace_prefix: self.namespace_prefix.clone(),
            }));
        } else {
            validate_canonical_path(raw)?;
            raw.to_owned()
        };
        let mounted = format!("{}{}", self.namespace_prefix, canonical);
        validate_namespaced_path(&mounted, &self.namespace_prefix)?;
        Ok(canonical)
    }
}

/// Folders of the templates of what a character can wear or hold.
const WEARABLE_FOLDERS: [&str; 3] = [
    "object/tangible/wearables/",
    "object/tangible/hair/",
    "object/weapon/",
];

/// Infers a [`ManifestTemplateKind`] for standard SWG shared object templates
/// (`object/**/shared_*.iff`).
fn infer_template_kind(canonical_path: &str) -> Option<ManifestTemplateKind> {
    if !canonical_path.starts_with("object/") || !canonical_path.ends_with(".iff") {
        return None;
    }
    let file_name = canonical_path.rsplit('/').next()?;
    if !file_name.starts_with("shared_") {
        return None;
    }
    if canonical_path.starts_with("object/creature/player/") {
        Some(ManifestTemplateKind::Species)
    } else if WEARABLE_FOLDERS
        .iter()
        .any(|folder| canonical_path.starts_with(folder))
    {
        Some(ManifestTemplateKind::Wearable)
    } else if canonical_path.starts_with("object/building/") {
        Some(ManifestTemplateKind::Building)
    } else if canonical_path.starts_with("object/cell/") {
        Some(ManifestTemplateKind::Cell)
    } else {
        Some(ManifestTemplateKind::Other)
    }
}

fn collect_dir_files(
    root: &Path,
    canonical_root: &Path,
    dir: &Path,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), BuilderError> {
    #[cfg(unix)]
    {
        let root_fd = crate::safe_fs::open_dir_nofollow(root).map_err(|e| {
            if crate::safe_fs::is_symlink_error(&e) {
                BuilderError::SymlinkNotAllowed {
                    path: root.to_path_buf(),
                }
            } else {
                BuilderError::Io {
                    path: root.to_path_buf(),
                    message: e.to_string(),
                }
            }
        })?;
        let _ = (canonical_root, dir);
        use std::os::fd::{AsRawFd, BorrowedFd};
        // SAFETY: `root_fd` remains open for the duration of the recursive walk.
        let borrowed = unsafe { BorrowedFd::borrow_raw(root_fd.as_raw_fd()) };
        return collect_dir_files_at(root, borrowed, "", out);
    }

    #[cfg(not(unix))]
    {
        use std::io::Read as _;

        let entries = fs::read_dir(dir).map_err(|e| BuilderError::Io {
            path: dir.to_path_buf(),
            message: e.to_string(),
        })?;
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| BuilderError::Io {
                path: dir.to_path_buf(),
                message: e.to_string(),
            })?;
            children.push(entry.path());
        }
        children.sort();

        for path in children {
            let meta = fs::symlink_metadata(&path).map_err(|e| BuilderError::Io {
                path: path.clone(),
                message: e.to_string(),
            })?;
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                return Err(BuilderError::SymlinkNotAllowed { path });
            }
            if file_type.is_dir() {
                collect_dir_files(root, canonical_root, &path, out)?;
            } else if file_type.is_file() {
                let rel = path.strip_prefix(root).map_err(|e| BuilderError::Io {
                    path: path.clone(),
                    message: e.to_string(),
                })?;
                let comp_strs: Vec<String> = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                let comp_refs: Vec<&str> = comp_strs.iter().map(String::as_str).collect();
                let mut file = crate::safe_fs::open_contained_file_nofollow(root, &comp_refs)
                    .map_err(|e| {
                        if crate::safe_fs::is_symlink_error(&e) {
                            BuilderError::SymlinkNotAllowed { path: path.clone() }
                        } else {
                            BuilderError::Io {
                                path: path.clone(),
                                message: e.to_string(),
                            }
                        }
                    })?;
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes).map_err(|e| BuilderError::Io {
                    path: path.clone(),
                    message: e.to_string(),
                })?;
                out.push((comp_strs.join("/"), bytes));
            }
        }
        let _ = canonical_root;
        Ok(())
    }
}

#[cfg(unix)]
fn collect_dir_files_at(
    dir_path: &Path,
    dir_fd: std::os::fd::BorrowedFd<'_>,
    rel_prefix: &str,
    out: &mut Vec<(String, Vec<u8>)>,
) -> Result<(), BuilderError> {
    use std::io::Read as _;
    use std::os::fd::{AsRawFd, BorrowedFd};

    let entries = fs::read_dir(dir_path).map_err(|e| BuilderError::Io {
        path: dir_path.to_path_buf(),
        message: e.to_string(),
    })?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| BuilderError::Io {
            path: dir_path.to_path_buf(),
            message: e.to_string(),
        })?;
        let name = entry.file_name().to_string_lossy().into_owned();
        names.push(name);
    }
    names.sort();

    for name in names {
        let child_path = dir_path.join(&name);
        let rel_str = if rel_prefix.is_empty() {
            name.clone()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let meta = fs::symlink_metadata(&child_path).map_err(|e| BuilderError::Io {
            path: child_path.clone(),
            message: e.to_string(),
        })?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            return Err(BuilderError::SymlinkNotAllowed { path: child_path });
        }
        if ft.is_dir() {
            let sub_fd = crate::safe_fs::open_dir_at_nofollow(dir_fd, &name).map_err(|e| {
                if crate::safe_fs::is_symlink_error(&e) {
                    BuilderError::SymlinkNotAllowed {
                        path: child_path.clone(),
                    }
                } else {
                    BuilderError::Io {
                        path: child_path.clone(),
                        message: e.to_string(),
                    }
                }
            })?;
            // SAFETY: `sub_fd` stays open across the recursive call.
            let borrowed = unsafe { BorrowedFd::borrow_raw(sub_fd.as_raw_fd()) };
            collect_dir_files_at(&child_path, borrowed, &rel_str, out)?;
        } else if ft.is_file() {
            let mut file = crate::safe_fs::open_file_at_nofollow(dir_fd, &name).map_err(|e| {
                if crate::safe_fs::is_symlink_error(&e) {
                    BuilderError::SymlinkNotAllowed {
                        path: child_path.clone(),
                    }
                } else {
                    BuilderError::Io {
                        path: child_path.clone(),
                        message: e.to_string(),
                    }
                }
            })?;
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).map_err(|e| BuilderError::Io {
                path: child_path,
                message: e.to_string(),
            })?;
            out.push((rel_str, bytes));
        }
    }
    Ok(())
}

/// Lists the paths of the files that an SWG IFF file (`FORM ...`) names in full, sorted, without
/// duplicates and normalized to lowercase `/` paths.
///
/// Other files (e.g. `.dds`, `.wav`, `.mp3`, `.pal`) return an empty vector.
pub fn scan_iff_dependencies(bytes: &[u8]) -> Result<Vec<String>, BuilderError> {
    if !looks_like_iff(bytes) {
        return Ok(Vec::new());
    }
    let parse_error = |reason| BuilderError::IffParse {
        path: "<memory>".into(),
        reason,
    };
    let mut node = IffNode::parse(bytes).map_err(parse_error)?;
    let mut deps = BTreeSet::new();
    node.for_each_chunk(&Place::default(), &mut |place, tag, data| {
        for field in place
            .names(tag, data)
            .map_err(parse_error)?
            .unwrap_or_default()
        {
            let name = normalize_reference(&data[field.range]);
            if is_whole_path(&name, field.kind) {
                deps.insert(name);
            }
        }
        Ok(())
    })?;
    Ok(deps.into_iter().collect())
}

fn looks_like_iff(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"FORM"
}

/// Where the files of the pack being built are mounted.
struct PackPaths<'a> {
    publisher: &'a str,
    namespace_prefix: &'a str,
    canonical_to_mounted: &'a BTreeMap<String, String>,
}

/// Whether a name states the folder and extension of the file it leads to.
fn is_whole_path(name: &str, kind: NameKind) -> bool {
    matches!(kind, NameKind::File | NameKind::Shader) && validate_path_syntax(name).is_ok()
}

/// Longest name that the client reads from a terrain or sprite; its buffers hold one more byte.
const MAX_BUFFERED_NAME_LEN: usize = 99;

/// The name that the client derives other names from: up to the first dot after the last slash.
fn base_name(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.split('.').next().unwrap_or(file)
}

/// What a name in one of the pack's files means, and how it must read once mounted.
struct Reference {
    mounted: String,
    written: String,
}

impl PackPaths<'_> {
    fn mounted(&self, canonical: &str) -> Option<&String> {
        self.canonical_to_mounted.get(canonical)
    }

    /// Finds the pack's file that a name leads the client to.
    fn find(&self, name: &str, kind: NameKind) -> Option<Reference> {
        let (mounted, written) = match kind {
            NameKind::File => {
                let mounted = self.mounted(name).or_else(|| self.file_in_folder(name))?;
                // Written whole, for the client to find by the first rule of [`crate::lookup`].
                (mounted, mounted.clone())
            }
            NameKind::TerrainPlant => {
                // The client keeps only the base name and tries each kind of appearance.
                let base = base_name(name);
                let plant = FLORA_EXTENSIONS
                    .iter()
                    .find_map(|ext| self.mounted(&format!("appearance/{base}.{ext}")))?;
                (plant, scoped_base_name(self.publisher, base))
            }
            NameKind::Shader => {
                let name = name.strip_prefix("shader/").unwrap_or(name);
                let name = name.strip_suffix(".sht").unwrap_or(name);
                self.without_extension(&format!("shader/{name}"), ".sht")?
            }
            NameKind::TerrainBitmap => {
                self.without_extension(&format!("terrain/{name}"), ".tga")?
            }
            NameKind::StringTable => self.string_table(name)?,
        };
        Some(Reference {
            mounted: mounted.clone(),
            written,
        })
    }

    /// The mounted path of a file that the client looks for in one of a few folders.
    fn file_in_folder(&self, name: &str) -> Option<&String> {
        if !is_allowed_asset_extension(name) {
            return None;
        }
        PREPENDED_FOLDERS
            .iter()
            .find_map(|folder| self.mounted(&format!("{folder}{name}")))
    }

    fn without_extension(&self, path: &str, extension: &str) -> Option<(&String, String)> {
        let mounted = self.mounted(&format!("{path}{extension}"))?;
        Some((mounted, mounted.strip_suffix(extension)?.to_owned()))
    }

    /// Finds the string table of a name, in English if the pack has it in several languages.
    fn string_table(&self, name: &str) -> Option<(&String, String)> {
        let file = format!("{name}.stf");
        let of_language = |canonical: &&String| {
            canonical
                .strip_prefix("string/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(_, rest)| rest == file)
        };
        let mounted = self.mounted(&format!("string/en/{file}")).or_else(|| {
            let mut tables = self.canonical_to_mounted.keys().filter(of_language);
            self.mounted(tables.next()?)
        })?;
        Some((mounted, mounted.strip_suffix(".stf")?.to_owned()))
    }

    /// Finds the path of one of the pack's files, as it was before mounting, at the end of a string
    /// in a chunk of unknown layout.
    fn mentioned_in(&self, data: &[u8]) -> Option<String> {
        data.split(|&byte| byte == 0).find_map(|text| {
            let is_path_byte = |byte: &&u8| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'\\' | b'_' | b'-' | b'.')
            };
            let length = text.iter().rev().take_while(is_path_byte).count();
            let text = normalize_reference(&text[text.len() - length..]);
            // Bytes of a number before the string can look like letters of its first folder.
            let folder = text.find('/')?;
            (0..folder)
                .map(|start| &text[start..])
                .find(|path| self.canonical_to_mounted.contains_key(*path))
                .map(str::to_owned)
        })
    }
}

/// Points a file's references at the pack's files, and lists every file it needs.
fn rewrite_and_collect_deps(
    canonical_path: &str,
    raw_bytes: &[u8],
    pack: &PackPaths<'_>,
) -> Result<(Vec<u8>, Vec<String>), BuilderError> {
    let mut deps = BTreeSet::new();
    let terrain = canonical_path.ends_with(".trn");
    let mut out_bytes = None;
    if looks_like_iff(raw_bytes) {
        let mut node = IffNode::parse(raw_bytes).map_err(|reason| BuilderError::IffParse {
            path: canonical_path.to_owned(),
            reason,
        })?;
        let mut rewriter = Rewriter {
            pack,
            path: canonical_path,
            deps: &mut deps,
            changed: false,
        };
        node.for_each_chunk(&Place::default(), &mut |place, tag, data| {
            rewriter.rewrite_chunk(place, tag, data)
        })?;
        out_bytes = rewriter.changed.then(|| node.encode());
    }
    if terrain {
        let base = base_name(canonical_path);
        let companions = TERRAIN_COMPANIONS
            .iter()
            .filter_map(|(folder, ext)| pack.mounted(&format!("{folder}{base}.{ext}")));
        deps.extend(companions.cloned());
    }
    // A terrain, for one, states its own name.
    if let Some(own) = pack.mounted(canonical_path) {
        deps.remove(own);
    }
    Ok((
        out_bytes.unwrap_or_else(|| raw_bytes.to_vec()),
        deps.into_iter().collect(),
    ))
}

struct Rewriter<'a> {
    pack: &'a PackPaths<'a>,
    path: &'a str,
    deps: &'a mut BTreeSet<String>,
    changed: bool,
}

impl Rewriter<'_> {
    fn rewrite_chunk(
        &mut self,
        place: &Place,
        tag: [u8; 4],
        data: &mut Vec<u8>,
    ) -> Result<(), BuilderError> {
        let names = place
            .names(tag, data)
            .map_err(|reason| BuilderError::IffParse {
                path: self.path.to_owned(),
                reason,
            })?;
        let Some(names) = names else {
            return match self.pack.mentioned_in(data) {
                None => Ok(()),
                Some(reference) => Err(BuilderError::UnknownReference {
                    path: self.path.to_owned(),
                    form: place.form(),
                    chunk: tag.escape_ascii().to_string().trim_end().to_owned(),
                    reference,
                }),
            };
        };
        let mut rebuilt = Vec::with_capacity(data.len() + names.len() * 24);
        let mut copied = 0;
        for NameField { range, kind } in names {
            let raw = &data[range.clone()];
            let name = normalize_reference(raw);
            let written = self.reference(name, kind)?;
            if let Some(written) = written.filter(|written| written.as_bytes() != raw) {
                rebuilt.extend_from_slice(&data[copied..range.start]);
                rebuilt.extend_from_slice(written.as_bytes());
                copied = range.end;
                self.changed = true;
            }
        }
        rebuilt.extend_from_slice(&data[copied..]);
        *data = rebuilt;
        Ok(())
    }

    /// Records the file that a name leads to. Returns how to write the name if that file is one of
    /// the pack's.
    fn reference(&mut self, name: String, kind: NameKind) -> Result<Option<String>, BuilderError> {
        let whole_path = is_whole_path(&name, kind);
        if whole_path && name.starts_with(self.pack.namespace_prefix) {
            self.deps.insert(name.clone());
            return Ok(Some(name));
        }
        if let Some(found) = self.pack.find(&name, kind) {
            let buffered = matches!(
                kind,
                NameKind::Shader | NameKind::TerrainPlant | NameKind::TerrainBitmap
            );
            if buffered && found.written.len() > MAX_BUFFERED_NAME_LEN {
                return Err(BuilderError::NameTooLong {
                    path: self.path.to_owned(),
                    name: found.written,
                });
            }
            self.deps.insert(found.mounted);
            return Ok(Some(found.written));
        }
        if whole_path {
            if name.starts_with("shared/") {
                return Err(BuilderError::Path(PathError::CrossGalaxyReference {
                    path: name,
                    namespace_prefix: self.pack.namespace_prefix.to_owned(),
                }));
            }
            // A stock file: the name stays as it is.
            self.deps.insert(name);
        }
        Ok(None)
    }
}

fn normalize_reference(raw: &[u8]) -> String {
    raw.iter()
        .map(|&byte| match byte {
            b'\\' => '/',
            other => (other as char).to_ascii_lowercase(),
        })
        .collect()
}

/// Minimal SWG big-endian IFF AST used for lossless dependency scanning and string rewriting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum IffNode {
    Form {
        form_type: [u8; 4],
        children: Vec<IffNode>,
    },
    Chunk {
        tag: [u8; 4],
        data: Vec<u8>,
    },
}

impl IffNode {
    /// Calls `visit` with every chunk and its place, in order.
    fn for_each_chunk(
        &mut self,
        place: &Place,
        visit: &mut dyn FnMut(&Place, [u8; 4], &mut Vec<u8>) -> Result<(), BuilderError>,
    ) -> Result<(), BuilderError> {
        match self {
            Self::Form {
                form_type,
                children,
            } => {
                let chunks = children.iter().filter_map(|child| match child {
                    Self::Chunk { tag, data } => Some((*tag, data.as_slice())),
                    Self::Form { .. } => None,
                });
                let inner = place.within(*form_type, chunks);
                children
                    .iter_mut()
                    .try_for_each(|child| child.for_each_chunk(&inner, visit))
            }
            Self::Chunk { tag, data } => visit(place, *tag, data),
        }
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let (node, consumed) = Self::parse_at(bytes, 0, 0)?;
        if consumed != bytes.len() {
            return Err(format!(
                "trailing {} bytes after root IFF node",
                bytes.len() - consumed
            ));
        }
        Ok(node)
    }

    fn parse_at(bytes: &[u8], offset: usize, depth: usize) -> Result<(Self, usize), String> {
        if depth > MAX_IFF_DEPTH {
            return Err(format!("IFF nesting exceeds max depth {MAX_IFF_DEPTH}"));
        }
        if bytes.len().saturating_sub(offset) < 8 {
            return Err(format!("truncated IFF header at offset {offset}"));
        }
        let tag: [u8; 4] = bytes[offset..offset + 4].try_into().unwrap();
        let size = u32::from_be_bytes(bytes[offset + 4..offset + 8].try_into().unwrap()) as usize;
        let body_start = offset + 8;
        let body_end = body_start
            .checked_add(size)
            .ok_or_else(|| "IFF chunk size overflow".to_owned())?;
        if body_end > bytes.len() {
            return Err(format!(
                "IFF node at offset {offset} declares {size} bytes, exceeding buffer length {}",
                bytes.len()
            ));
        }

        if &tag == b"FORM" {
            if size < 4 {
                return Err(format!("FORM at offset {offset} has size {size} < 4"));
            }
            let form_type: [u8; 4] = bytes[body_start..body_start + 4].try_into().unwrap();
            let mut cursor = body_start + 4;
            let mut children = Vec::new();
            while cursor < body_end {
                let (child, next) = Self::parse_at(bytes, cursor, depth + 1)?;
                children.push(child);
                cursor = next;
            }
            if cursor != body_end {
                return Err(format!(
                    "FORM child bounds mismatch at offset {cursor} != {body_end}"
                ));
            }
            Ok((
                Self::Form {
                    form_type,
                    children,
                },
                body_end,
            ))
        } else {
            Ok((
                Self::Chunk {
                    tag,
                    data: bytes[body_start..body_end].to_vec(),
                },
                body_end,
            ))
        }
    }

    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    fn encode_into(&self, out: &mut Vec<u8>) {
        match self {
            Self::Form {
                form_type,
                children,
            } => {
                let mut body = Vec::new();
                body.extend_from_slice(form_type);
                for child in children {
                    child.encode_into(&mut body);
                }
                let size = u32::try_from(body.len()).expect("IFF FORM size fits u32");
                out.extend_from_slice(b"FORM");
                out.extend_from_slice(&size.to_be_bytes());
                out.extend_from_slice(&body);
            }
            Self::Chunk { tag, data } => {
                let size = u32::try_from(data.len()).expect("IFF chunk size fits u32");
                out.extend_from_slice(tag);
                out.extend_from_slice(&size.to_be_bytes());
                out.extend_from_slice(data);
            }
        }
    }
}
