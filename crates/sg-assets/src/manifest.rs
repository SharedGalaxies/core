//! Signed asset pack manifest v2 (`sg-asset-manifest.v2`), canonical Ed25519 signing,
//! origin-pinned `ManifestTrustStore`, and strict verification.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sg_modules::{is_valid_manifest_url, AssetPackId};
use sha2::{Digest, Sha256};

use crate::path::{
    namespace_prefix_for, swg_crc32_normalized, validate_bundle_id, validate_canonical_path,
    validate_dependency_path, validate_namespaced_path, validate_origin_galaxy_id, DependencyScope,
    PathError,
};

/// Current asset pack manifest schema version.
pub const MANIFEST_SCHEMA_VERSION: u32 = 2;

/// Domain separation prefix prepended to canonical manifest JSON before Ed25519 signing.
pub const MANIFEST_SIGNING_DOMAIN: &[u8] = b"sg-asset-manifest-v2\n";

/// Required prefix on encoded Ed25519 manifest signatures.
pub const SIGNATURE_PREFIX: &str = "ed25519:";

/// Maximum raw JSON byte size accepted for a manifest document (2 MiB).
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

/// Maximum byte size of a single `.tre` v5 bundle chunk (64 MiB).
pub const MAX_BUNDLE_CHUNK_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum uncompressed byte size of any single file inside a bundle (32 MiB).
pub const MAX_FILE_UNCOMPRESSED_BYTES: u64 = 32 * 1024 * 1024;

/// Maximum total byte size across all chunks or uncompressed files in one asset pack (256 MiB).
pub const MAX_PACK_TOTAL_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum number of files declared in a single manifest.
pub const MAX_FILES_PER_MANIFEST: usize = 4_096;

/// Maximum number of template roots declared in a single manifest.
pub const MAX_TEMPLATES_PER_MANIFEST: usize = 1_024;

/// Maximum number of `.tre` v5 chunks declared in a single manifest.
pub const MAX_CHUNKS_PER_MANIFEST: usize = 32;

/// Maximum allowed directed dependency depth within a manifest's internal dependency graph.
pub const MAX_DEP_DEPTH: usize = 32;

/// Template classification matching `sg_adapter_common::content_catalog::TemplateKind`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManifestTemplateKind {
    Species,
    Wearable,
    Terrain,
    Building,
    Cell,
    Other,
}

impl ManifestTemplateKind {
    /// Returns the canonical lowercase string used in `ContentCatalog::pack_hash`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Species => "species",
            Self::Wearable => "wearable",
            Self::Terrain => "terrain",
            Self::Building => "building",
            Self::Cell => "cell",
            Self::Other => "other",
        }
    }
}

/// Content-addressed `.tre` v5 archive chunk declared in a [`AssetManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleChunk {
    pub id: String,
    pub url: String,
    pub sha256: String,
    pub size_bytes: u64,
}

/// Individual namespaced file entry declared in a [`AssetManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub bundle_id: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default)]
    pub deps: Vec<String>,
}

/// Template root entry mapping a canonical SWG template path to its isolated mounted path and CRC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestTemplate {
    pub canonical_path: String,
    pub mounted_path: String,
    pub mounted_crc: u32,
    pub kind: ManifestTemplateKind,
    pub root_file: String,
}

/// Unsigned asset pack manifest v2 payload.
///
/// Field order is fixed and contains no floating-point values. Together with strictly sorted
/// `bundles`, `files`, `deps`, and `templates`, `serde_json::to_vec` produces deterministic
/// canonical bytes across platforms.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetManifest {
    pub schema_version: u32,
    pub asset_pack_id: AssetPackId,
    pub origin_galaxy_id: String,
    pub namespace_prefix: String,
    pub issued_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_unix: Option<u64>,
    pub bundles: Vec<BundleChunk>,
    pub files: Vec<ManifestFile>,
    pub templates: Vec<ManifestTemplate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
}

/// Signed asset pack manifest v2 JSON document.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedAssetManifest {
    #[serde(flatten)]
    pub manifest: AssetManifest,
    pub signature: String,
}

/// Typed errors produced during manifest parsing, validation, signing, or verification.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("manifest JSON size {size} exceeds maximum {max} bytes")]
    ManifestTooLarge { size: usize, max: usize },
    #[error("failed to parse or serialize manifest JSON: {0}")]
    Json(String),
    #[error("unsupported manifest schema_version {0} (expected {MANIFEST_SCHEMA_VERSION})")]
    UnsupportedSchemaVersion(u32),
    #[error("invalid asset_pack_id `{0}`")]
    InvalidAssetPackId(String),
    #[error("invalid key_id `{0}`")]
    InvalidKeyId(String),
    #[error("invalid path or identifier: {0}")]
    Path(#[from] PathError),
    #[error("namespace_prefix `{actual}` does not match expected `{expected}`")]
    NamespacePrefixMismatch { expected: String, actual: String },
    #[error("manifest must declare at least one bundle chunk")]
    EmptyBundles,
    #[error("bundle chunk count {count} exceeds maximum {max}")]
    TooManyBundles { count: usize, max: usize },
    #[error("bundle chunks must be sorted strictly ascending with unique ids (at `{0}`)")]
    UnsortedOrDuplicateBundle(String),
    #[error("bundle `{bundle_id}` has invalid or disallowed URL `{url}`")]
    InvalidBundleUrl { bundle_id: String, url: String },
    #[error("invalid lowercase 64-char sha256 digest `{digest}` for `{context}`")]
    InvalidSha256 { context: String, digest: String },
    #[error("bundle `{bundle_id}` size {size} is outside 1..={max} bytes")]
    InvalidBundleSize {
        bundle_id: String,
        size: u64,
        max: u64,
    },
    #[error("total pack size {total} exceeds maximum {max} bytes")]
    PackTotalBytesExceeded { total: u64, max: u64 },
    #[error("manifest must declare at least one file")]
    EmptyFiles,
    #[error("file count {count} exceeds maximum {max}")]
    TooManyFiles { count: usize, max: usize },
    #[error("files must be sorted strictly ascending with unique paths (at `{0}`)")]
    UnsortedOrDuplicateFile(String),
    #[error("file `{path}` references unknown bundle_id `{bundle_id}`")]
    UnknownBundleId { path: String, bundle_id: String },
    #[error("file `{path}` uncompressed size {size} is outside 1..={max} bytes")]
    InvalidFileSize { path: String, size: u64, max: u64 },
    #[error(
        "file `{path}` deps must be sorted strictly ascending without duplicates (at `{dep}`)"
    )]
    UnsortedOrDuplicateDep { path: String, dep: String },
    #[error("file `{file}` references missing internal dependency `{dep}`")]
    MissingInternalDependency { file: String, dep: String },
    #[error("internal dependency cycle detected involving `{path}`")]
    DependencyCycle { path: String },
    #[error("internal dependency chain from `{path}` exceeds max depth {max}")]
    DependencyDepthExceeded { path: String, max: usize },
    #[error("template count {count} exceeds maximum {max}")]
    TooManyTemplates { count: usize, max: usize },
    #[error("templates must be sorted strictly ascending with unique canonical_path (at `{0}`)")]
    UnsortedOrDuplicateTemplate(String),
    #[error("duplicate template mounted_crc 0x{0:08x}")]
    DuplicateMountedCrc(u32),
    #[error(
        "template `{canonical_path}` mounted_path `{actual}` does not match expected `{expected}`"
    )]
    TemplateMountedPathMismatch {
        canonical_path: String,
        expected: String,
        actual: String,
    },
    #[error(
        "template `{canonical_path}` mounted_crc 0x{actual:08x} does not match expected 0x{expected:08x}"
    )]
    TemplateCrcMismatch {
        canonical_path: String,
        expected: u32,
        actual: u32,
    },
    #[error("template `{canonical_path}` root_file `{root_file}` must equal mounted_path `{mounted_path}` and exist in manifest files")]
    TemplateRootFileInvalid {
        canonical_path: String,
        mounted_path: String,
        root_file: String,
    },
    #[error("manifest signature does not match expected descriptor signature")]
    SignatureMismatch,
    #[error("manifest asset_pack_id `{actual}` does not match expected `{expected}`")]
    PackIdMismatch { expected: String, actual: String },
    #[error("manifest origin_galaxy_id `{actual}` does not match expected `{expected}`")]
    OriginMismatch { expected: String, actual: String },
    #[error("malformed Ed25519 signature string")]
    MalformedSignature,
    #[error("manifest expired at {expires_at_unix} (now {now_unix})")]
    Expired { expires_at_unix: u64, now_unix: u64 },
    #[error("manifest signature key is not authorized for publisher `{origin_galaxy_id}`")]
    KeyNotAuthorizedForOrigin { origin_galaxy_id: String },
    #[error("manifest signature did not verify against any trusted key")]
    UntrustedSignature,
    #[error("invalid Ed25519 verifying key encoding")]
    InvalidVerifyingKey,
    #[error("requested closure root `{0}` does not exist in manifest files")]
    UnknownClosureRoot(String),
}

/// Computes lowercase hexadecimal SHA-256 of `data`.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Returns `true` if `s` is exactly 64 lowercase ASCII hexadecimal characters.
pub(crate) fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Encodes an Ed25519 [`VerifyingKey`] as unpadded base64url (43 chars).
pub fn encode_verifying_key(key: &VerifyingKey) -> String {
    URL_SAFE_NO_PAD.encode(key.to_bytes())
}

/// Decodes an Ed25519 [`VerifyingKey`] from unpadded base64url.
pub fn decode_verifying_key(encoded: &str) -> Result<VerifyingKey, ManifestError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| ManifestError::InvalidVerifyingKey)?;
    let array: [u8; 32] = bytes
        .try_into()
        .map_err(|_| ManifestError::InvalidVerifyingKey)?;
    VerifyingKey::from_bytes(&array).map_err(|_| ManifestError::InvalidVerifyingKey)
}

/// Validates a manifest or bundle URL.
///
/// Remote URLs MUST use `https://` with no embedded credentials, whitespace, or control
/// characters. Plaintext `http://` is permitted ONLY when `allow_loopback_http` is `true` AND
/// the authority host is strictly `127.0.0.1`, `[::1]`, or `localhost`.
pub fn validate_asset_url(url: &str, allow_loopback_http: bool) -> bool {
    is_valid_manifest_url(url, allow_loopback_http)
}

fn is_valid_pack_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace())
}

fn is_valid_key_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b.is_ascii_whitespace())
}

impl AssetManifest {
    /// Produces the domain-separated canonical signing input:
    /// `b"sg-asset-manifest-v2\n" || serde_json::to_vec(self)`.
    pub fn canonical_signing_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        let json = serde_json::to_vec(self).map_err(|e| ManifestError::Json(e.to_string()))?;
        if json.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::ManifestTooLarge {
                size: json.len(),
                max: MAX_MANIFEST_BYTES,
            });
        }
        let mut out = Vec::with_capacity(MANIFEST_SIGNING_DOMAIN.len() + json.len());
        out.extend_from_slice(MANIFEST_SIGNING_DOMAIN);
        out.extend_from_slice(&json);
        Ok(out)
    }

    /// Computes the canonical asset pack catalog fingerprint (`sha256:<hex>`), matching
    /// `sg_adapter_common::content_catalog::ContentCatalog::pack_hash` byte-for-byte.
    ///
    /// Returns `None` if `self.templates` is empty.
    pub fn catalog_hash(&self) -> Option<String> {
        if self.templates.is_empty() {
            return None;
        }
        let mut sorted: Vec<(&str, ManifestTemplateKind)> = self
            .templates
            .iter()
            .map(|t| (t.canonical_path.as_str(), t.kind))
            .collect();
        sorted.sort_unstable_by(|a, b| a.0.cmp(b.0));

        let mut listing = format!("sg-content-catalog.v1\n{}\n", self.asset_pack_id.as_str());
        for (path, kind) in sorted {
            listing.extend([kind.as_str(), " ", path, "\n"]);
        }
        Some(format!("sha256:{}", sha256_hex(listing.as_bytes())))
    }

    /// Computes the fingerprint of the pack's contents (`sha256:<hex>`): its publisher, every file
    /// wherever it is hosted, and every template with the kind and CRC that it is registered under.
    ///
    /// Every pack has one. It changes with any file or template, where
    /// [`catalog_hash`](Self::catalog_hash) changes only with the list of templates.
    pub fn files_hash(&self) -> String {
        let mut listing = format!(
            "sg-asset-pack-files.v1\n{}\n{}\n",
            self.asset_pack_id.as_str(),
            self.origin_galaxy_id
        );
        for file in &self.files {
            listing.extend([file.sha256.as_str(), " ", &file.path, "\n"]);
        }
        // No kind is as long as a digest, so these lines cannot be read as files. A file can be
        // registered as a template in one version of a pack and not in another, and a client that
        // lacks the CRC cannot create the object.
        let mut templates: Vec<_> = self.templates.iter().collect();
        templates.sort_unstable_by(|a, b| a.canonical_path.cmp(&b.canonical_path));
        for template in templates {
            let (kind, crc) = (template.kind.as_str(), template.mounted_crc);
            let _ = writeln!(listing, "{kind} {crc:08x} {}", template.canonical_path);
        }
        format!("sha256:{}", sha256_hex(listing.as_bytes()))
    }

    /// Whether `pinned`, the hash in a Space's or module's asset pack requirement, is of this pack.
    /// Either fingerprint will do.
    pub fn matches_hash(&self, pinned: &str) -> bool {
        self.files_hash() == pinned || self.catalog_hash().as_deref() == Some(pinned)
    }

    /// The hash to pin this pack by when its publisher names none: that of its catalog, or of its
    /// files if it has no templates.
    pub fn default_hash(&self) -> String {
        self.catalog_hash().unwrap_or_else(|| self.files_hash())
    }

    /// Validates all structural, namespace, sorting, size-cap, CRC, and dependency-graph
    /// invariants of this manifest.
    pub fn validate(&self, allow_loopback_http: bool) -> Result<(), ManifestError> {
        if self.schema_version != MANIFEST_SCHEMA_VERSION {
            return Err(ManifestError::UnsupportedSchemaVersion(self.schema_version));
        }
        if !is_valid_pack_id(self.asset_pack_id.as_str()) {
            return Err(ManifestError::InvalidAssetPackId(
                self.asset_pack_id.as_str().to_owned(),
            ));
        }
        validate_origin_galaxy_id(&self.origin_galaxy_id)?;
        let expected_prefix = namespace_prefix_for(&self.origin_galaxy_id)?;
        if self.namespace_prefix != expected_prefix {
            return Err(ManifestError::NamespacePrefixMismatch {
                expected: expected_prefix,
                actual: self.namespace_prefix.clone(),
            });
        }
        if let Some(ref key_id) = self.key_id {
            if !is_valid_key_id(key_id) {
                return Err(ManifestError::InvalidKeyId(key_id.clone()));
            }
        }

        // Validate bundles
        if self.bundles.is_empty() {
            return Err(ManifestError::EmptyBundles);
        }
        if self.bundles.len() > MAX_CHUNKS_PER_MANIFEST {
            return Err(ManifestError::TooManyBundles {
                count: self.bundles.len(),
                max: MAX_CHUNKS_PER_MANIFEST,
            });
        }
        let mut bundle_ids: HashMap<&str, &BundleChunk> =
            HashMap::with_capacity(self.bundles.len());
        let mut prev_bundle_id: Option<&str> = None;
        let mut total_bundle_bytes: u64 = 0;
        for chunk in &self.bundles {
            validate_bundle_id(&chunk.id)?;
            if let Some(prev) = prev_bundle_id {
                if chunk.id.as_str() <= prev {
                    return Err(ManifestError::UnsortedOrDuplicateBundle(chunk.id.clone()));
                }
            }
            prev_bundle_id = Some(chunk.id.as_str());

            if !validate_asset_url(&chunk.url, allow_loopback_http) {
                return Err(ManifestError::InvalidBundleUrl {
                    bundle_id: chunk.id.clone(),
                    url: chunk.url.clone(),
                });
            }
            if !is_sha256_hex(&chunk.sha256) {
                return Err(ManifestError::InvalidSha256 {
                    context: format!("bundle {}", chunk.id),
                    digest: chunk.sha256.clone(),
                });
            }
            if chunk.size_bytes == 0 || chunk.size_bytes > MAX_BUNDLE_CHUNK_BYTES {
                return Err(ManifestError::InvalidBundleSize {
                    bundle_id: chunk.id.clone(),
                    size: chunk.size_bytes,
                    max: MAX_BUNDLE_CHUNK_BYTES,
                });
            }
            total_bundle_bytes = total_bundle_bytes.checked_add(chunk.size_bytes).ok_or(
                ManifestError::PackTotalBytesExceeded {
                    total: u64::MAX,
                    max: MAX_PACK_TOTAL_BYTES,
                },
            )?;
            if total_bundle_bytes > MAX_PACK_TOTAL_BYTES {
                return Err(ManifestError::PackTotalBytesExceeded {
                    total: total_bundle_bytes,
                    max: MAX_PACK_TOTAL_BYTES,
                });
            }
            bundle_ids.insert(chunk.id.as_str(), chunk);
        }

        // Validate files
        if self.files.is_empty() {
            return Err(ManifestError::EmptyFiles);
        }
        if self.files.len() > MAX_FILES_PER_MANIFEST {
            return Err(ManifestError::TooManyFiles {
                count: self.files.len(),
                max: MAX_FILES_PER_MANIFEST,
            });
        }
        let mut files_by_path: HashMap<&str, usize> = HashMap::with_capacity(self.files.len());
        let mut prev_file_path: Option<&str> = None;
        let mut total_uncompressed_bytes: u64 = 0;
        for (idx, file) in self.files.iter().enumerate() {
            validate_namespaced_path(&file.path, &self.namespace_prefix)?;
            if let Some(prev) = prev_file_path {
                if file.path.as_str() <= prev {
                    return Err(ManifestError::UnsortedOrDuplicateFile(file.path.clone()));
                }
            }
            prev_file_path = Some(file.path.as_str());

            if !bundle_ids.contains_key(file.bundle_id.as_str()) {
                return Err(ManifestError::UnknownBundleId {
                    path: file.path.clone(),
                    bundle_id: file.bundle_id.clone(),
                });
            }
            if file.size_bytes == 0 || file.size_bytes > MAX_FILE_UNCOMPRESSED_BYTES {
                return Err(ManifestError::InvalidFileSize {
                    path: file.path.clone(),
                    size: file.size_bytes,
                    max: MAX_FILE_UNCOMPRESSED_BYTES,
                });
            }
            total_uncompressed_bytes = total_uncompressed_bytes
                .checked_add(file.size_bytes)
                .ok_or(ManifestError::PackTotalBytesExceeded {
                    total: u64::MAX,
                    max: MAX_PACK_TOTAL_BYTES,
                })?;
            if total_uncompressed_bytes > MAX_PACK_TOTAL_BYTES {
                return Err(ManifestError::PackTotalBytesExceeded {
                    total: total_uncompressed_bytes,
                    max: MAX_PACK_TOTAL_BYTES,
                });
            }
            if !is_sha256_hex(&file.sha256) {
                return Err(ManifestError::InvalidSha256 {
                    context: format!("file {}", file.path),
                    digest: file.sha256.clone(),
                });
            }

            let mut prev_dep: Option<&str> = None;
            for dep in &file.deps {
                if let Some(prev) = prev_dep {
                    if dep.as_str() <= prev {
                        return Err(ManifestError::UnsortedOrDuplicateDep {
                            path: file.path.clone(),
                            dep: dep.clone(),
                        });
                    }
                }
                prev_dep = Some(dep.as_str());
                validate_dependency_path(dep, &self.namespace_prefix)?;
            }

            files_by_path.insert(file.path.as_str(), idx);
        }

        // Validate internal dependency completeness, acyclicity, and max depth.
        self.validate_dependency_graph(&files_by_path)?;

        // Validate templates
        if self.templates.len() > MAX_TEMPLATES_PER_MANIFEST {
            return Err(ManifestError::TooManyTemplates {
                count: self.templates.len(),
                max: MAX_TEMPLATES_PER_MANIFEST,
            });
        }
        let mut prev_canonical: Option<&str> = None;
        let mut seen_crcs: BTreeSet<u32> = BTreeSet::new();
        for template in &self.templates {
            validate_canonical_path(&template.canonical_path)?;
            if let Some(prev) = prev_canonical {
                if template.canonical_path.as_str() <= prev {
                    return Err(ManifestError::UnsortedOrDuplicateTemplate(
                        template.canonical_path.clone(),
                    ));
                }
            }
            prev_canonical = Some(template.canonical_path.as_str());

            let expected_mounted = format!("{}{}", self.namespace_prefix, template.canonical_path);
            if template.mounted_path != expected_mounted {
                return Err(ManifestError::TemplateMountedPathMismatch {
                    canonical_path: template.canonical_path.clone(),
                    expected: expected_mounted,
                    actual: template.mounted_path.clone(),
                });
            }
            let expected_crc = swg_crc32_normalized(&template.mounted_path);
            if template.mounted_crc != expected_crc {
                return Err(ManifestError::TemplateCrcMismatch {
                    canonical_path: template.canonical_path.clone(),
                    expected: expected_crc,
                    actual: template.mounted_crc,
                });
            }
            if !seen_crcs.insert(template.mounted_crc) {
                return Err(ManifestError::DuplicateMountedCrc(template.mounted_crc));
            }
            if template.root_file != template.mounted_path
                || !files_by_path.contains_key(template.root_file.as_str())
            {
                return Err(ManifestError::TemplateRootFileInvalid {
                    canonical_path: template.canonical_path.clone(),
                    mounted_path: template.mounted_path.clone(),
                    root_file: template.root_file.clone(),
                });
            }
        }

        Ok(())
    }

    fn validate_dependency_graph(
        &self,
        files_by_path: &HashMap<&str, usize>,
    ) -> Result<(), ManifestError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum State {
            Unvisited,
            Visiting,
            Visited(usize),
        }

        struct Frame {
            idx: usize,
            next_dep: usize,
            max_child_depth: Option<usize>,
        }

        let mut states = vec![State::Unvisited; self.files.len()];
        let mut stack: Vec<Frame> = Vec::with_capacity(MAX_DEP_DEPTH + 1);

        for start_idx in 0..self.files.len() {
            if states[start_idx] != State::Unvisited {
                continue;
            }

            states[start_idx] = State::Visiting;
            stack.push(Frame {
                idx: start_idx,
                next_dep: 0,
                max_child_depth: None,
            });

            while let Some((cur_idx, dep_pos)) = stack.last().map(|f| (f.idx, f.next_dep)) {
                let deps = &self.files[cur_idx].deps;
                if dep_pos < deps.len() {
                    stack.last_mut().expect("stack non-empty").next_dep = dep_pos + 1;
                    let dep = &deps[dep_pos];

                    let scope = validate_dependency_path(dep, &self.namespace_prefix)?;
                    if scope != DependencyScope::Internal {
                        continue;
                    }

                    let Some(&dep_idx) = files_by_path.get(dep.as_str()) else {
                        return Err(ManifestError::MissingInternalDependency {
                            file: self.files[cur_idx].path.clone(),
                            dep: dep.clone(),
                        });
                    };

                    match states[dep_idx] {
                        State::Visiting => {
                            return Err(ManifestError::DependencyCycle {
                                path: self.files[dep_idx].path.clone(),
                            });
                        }
                        State::Visited(child_depth) => {
                            if stack.len().saturating_add(child_depth) > MAX_DEP_DEPTH {
                                return Err(ManifestError::DependencyDepthExceeded {
                                    path: self.files[stack[0].idx].path.clone(),
                                    max: MAX_DEP_DEPTH,
                                });
                            }
                            let top = stack.last_mut().expect("stack non-empty");
                            top.max_child_depth = Some(match top.max_child_depth {
                                Some(cur) => cur.max(child_depth),
                                None => child_depth,
                            });
                        }
                        State::Unvisited => {
                            // Descending to `dep_idx` creates a path of `stack.len()` edges from
                            // `stack[0]`. Enforce `MAX_DEP_DEPTH` immediately on descent so deep
                            // chains fail without allocating unbounded frames.
                            if stack.len() > MAX_DEP_DEPTH {
                                return Err(ManifestError::DependencyDepthExceeded {
                                    path: self.files[stack[0].idx].path.clone(),
                                    max: MAX_DEP_DEPTH,
                                });
                            }
                            states[dep_idx] = State::Visiting;
                            stack.push(Frame {
                                idx: dep_idx,
                                next_dep: 0,
                                max_child_depth: None,
                            });
                        }
                    }
                } else {
                    let finished = stack.pop().expect("stack non-empty");
                    let depth = match finished.max_child_depth {
                        Some(d) => d + 1,
                        None => 0,
                    };
                    if depth > MAX_DEP_DEPTH {
                        return Err(ManifestError::DependencyDepthExceeded {
                            path: self.files[finished.idx].path.clone(),
                            max: MAX_DEP_DEPTH,
                        });
                    }
                    states[finished.idx] = State::Visited(depth);
                    if let Some(parent) = stack.last_mut() {
                        parent.max_child_depth = Some(match parent.max_child_depth {
                            Some(cur) => cur.max(depth),
                            None => depth,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    /// Computes the deterministic BFS transitive closure of internal files reachable from
    /// `root_files` (each expected to be a namespaced path in `self.files`), sorted ascending
    /// by path.
    pub fn transitive_closure(
        &self,
        root_files: &[&str],
    ) -> Result<Vec<&ManifestFile>, ManifestError> {
        let files_by_path: HashMap<&str, usize> = self
            .files
            .iter()
            .enumerate()
            .map(|(idx, f)| (f.path.as_str(), idx))
            .collect();

        let mut visited: BTreeSet<usize> = BTreeSet::new();
        let mut queue: VecDeque<usize> = VecDeque::new();
        for &root in root_files {
            let Some(&idx) = files_by_path.get(root) else {
                return Err(ManifestError::UnknownClosureRoot(root.to_owned()));
            };
            if visited.insert(idx) {
                queue.push_back(idx);
            }
        }

        while let Some(idx) = queue.pop_front() {
            for dep in &self.files[idx].deps {
                if dep.starts_with(&self.namespace_prefix) {
                    let Some(&dep_idx) = files_by_path.get(dep.as_str()) else {
                        return Err(ManifestError::MissingInternalDependency {
                            file: self.files[idx].path.clone(),
                            dep: dep.clone(),
                        });
                    };
                    if visited.insert(dep_idx) {
                        queue.push_back(dep_idx);
                    }
                }
            }
        }

        Ok(visited.into_iter().map(|idx| &self.files[idx]).collect())
    }
}

impl SignedAssetManifest {
    /// Parses a [`SignedAssetManifest`] from raw JSON bytes, enforcing [`MAX_MANIFEST_BYTES`].
    pub fn from_json_bytes(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::ManifestTooLarge {
                size: bytes.len(),
                max: MAX_MANIFEST_BYTES,
            });
        }
        serde_json::from_slice(bytes).map_err(|e| ManifestError::Json(e.to_string()))
    }

    /// Serializes this signed manifest to compact JSON bytes.
    pub fn to_json_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        serde_json::to_vec(self).map_err(|e| ManifestError::Json(e.to_string()))
    }

    /// Serializes this signed manifest to pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, ManifestError> {
        serde_json::to_string_pretty(self).map_err(|e| ManifestError::Json(e.to_string()))
    }

    /// Serializes this signed manifest to pretty-printed JSON bytes if the result fits within
    /// [`MAX_MANIFEST_BYTES`], falling back to compact JSON bytes if pretty-printing exceeds the
    /// cap, and returning [`ManifestError::ManifestTooLarge`] if even compact JSON exceeds
    /// [`MAX_MANIFEST_BYTES`].
    pub fn to_bounded_json_bytes(&self) -> Result<Vec<u8>, ManifestError> {
        let pretty =
            serde_json::to_vec_pretty(self).map_err(|e| ManifestError::Json(e.to_string()))?;
        if pretty.len() <= MAX_MANIFEST_BYTES {
            return Ok(pretty);
        }
        let compact = serde_json::to_vec(self).map_err(|e| ManifestError::Json(e.to_string()))?;
        if compact.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::ManifestTooLarge {
                size: compact.len(),
                max: MAX_MANIFEST_BYTES,
            });
        }
        Ok(compact)
    }
}

/// Ed25519 signer for [`AssetManifest`] documents.
pub struct ManifestSigner {
    key: SigningKey,
}

impl ManifestSigner {
    pub fn new(key: SigningKey) -> Self {
        Self { key }
    }

    /// Constructs a signer from a 32-byte Ed25519 seed.
    pub fn from_seed(seed: [u8; 32]) -> Self {
        Self::new(SigningKey::from_bytes(&seed))
    }

    /// Returns the Ed25519 verifying key corresponding to this signer.
    pub fn verifying_key(&self) -> VerifyingKey {
        self.key.verifying_key()
    }

    /// Returns the default `key_id` (unpadded base64url of the first 8 bytes of the public key).
    pub fn key_id(&self) -> String {
        URL_SAFE_NO_PAD.encode(&self.verifying_key().to_bytes()[..8])
    }

    /// Validates and signs `manifest`, requiring `https://` bundle URLs.
    pub fn sign(&self, manifest: AssetManifest) -> Result<SignedAssetManifest, ManifestError> {
        self.sign_with_options(manifest, false)
    }

    /// Validates and signs `manifest`, optionally allowing loopback `http://` bundle URLs for
    /// local development or CI tests.
    pub fn sign_with_options(
        &self,
        mut manifest: AssetManifest,
        allow_loopback_http: bool,
    ) -> Result<SignedAssetManifest, ManifestError> {
        if manifest.key_id.is_none() {
            manifest.key_id = Some(self.key_id());
        }
        manifest.validate(allow_loopback_http)?;
        let signing_input = manifest.canonical_signing_bytes()?;
        let sig = self.key.sign(&signing_input);
        let signature = format!(
            "{SIGNATURE_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(sig.to_bytes())
        );
        let signed = SignedAssetManifest {
            manifest,
            signature,
        };
        let compact_len = signed.to_json_bytes()?.len();
        if compact_len > MAX_MANIFEST_BYTES {
            return Err(ManifestError::ManifestTooLarge {
                size: compact_len,
                max: MAX_MANIFEST_BYTES,
            });
        }
        Ok(signed)
    }
}

/// Origin-scoped Ed25519 verifying key store for asset pack manifests.
///
/// Each Origin Galaxy pins its own verifying key(s) so a key belonging to Galaxy A can never
/// verify a manifest claiming `origin_galaxy_id = "galaxy-b"`.
#[derive(Clone, Debug, Default)]
pub struct ManifestTrustStore {
    by_origin: BTreeMap<String, Vec<VerifyingKey>>,
    #[cfg(test)]
    global_testing_keys: Vec<VerifyingKey>,
}

impl ManifestTrustStore {
    /// Creates an empty trust store with no trusted keys.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Pins `key` exclusively to `origin_galaxy_id`.
    pub fn pin_origin_key(
        &mut self,
        origin_galaxy_id: impl Into<String>,
        key: VerifyingKey,
    ) -> Result<&mut Self, PathError> {
        let origin = origin_galaxy_id.into();
        validate_origin_galaxy_id(&origin)?;
        let keys = self.by_origin.entry(origin).or_default();
        if !keys.contains(&key) {
            keys.push(key);
        }
        Ok(self)
    }

    /// Builder form of [`Self::pin_origin_key`].
    pub fn with_origin_key(
        mut self,
        origin_galaxy_id: impl Into<String>,
        key: VerifyingKey,
    ) -> Result<Self, PathError> {
        self.pin_origin_key(origin_galaxy_id, key)?;
        Ok(self)
    }

    /// Whether it trusts nobody.
    pub fn is_empty(&self) -> bool {
        self.by_origin.values().all(Vec::is_empty)
    }

    /// Returns the verifying keys pinned to `origin_galaxy_id`.
    pub fn keys_for_origin(&self, origin_galaxy_id: &str) -> &[VerifyingKey] {
        self.by_origin
            .get(origin_galaxy_id)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Trusts `key` for any Origin Galaxy. Compiled only in unit test builds.
    #[cfg(test)]
    pub fn allow_global_key_for_testing(&mut self, key: VerifyingKey) -> &mut Self {
        if !self.global_testing_keys.contains(&key) {
            self.global_testing_keys.push(key);
        }
        self
    }

    /// Builder form of [`Self::allow_global_key_for_testing`].
    #[cfg(test)]
    pub fn with_global_key_for_testing(mut self, key: VerifyingKey) -> Self {
        self.allow_global_key_for_testing(key);
        self
    }
}

/// Verifies [`SignedAssetManifest`] documents against an origin-pinned [`ManifestTrustStore`].
#[derive(Clone, Debug)]
pub struct ManifestVerifier {
    trust_store: ManifestTrustStore,
    allow_loopback_http: bool,
}

impl ManifestVerifier {
    /// Creates a strict verifier (HTTPS-only bundle URLs).
    pub fn new(trust_store: ManifestTrustStore) -> Self {
        Self {
            trust_store,
            allow_loopback_http: false,
        }
    }

    /// Explicitly enables or disables loopback `http://` bundle URLs (`127.0.0.1`, `[::1]`,
    /// `localhost`) for local development and CI tests.
    pub fn with_allow_loopback_http(mut self, allow: bool) -> Self {
        self.allow_loopback_http = allow;
        self
    }

    /// Returns the underlying trust store.
    pub fn trust_store(&self) -> &ManifestTrustStore {
        &self.trust_store
    }

    /// Strictly verifies a fetched manifest against an expected `StreamManifestDescriptor`
    /// (`expected_pack_id`, `expected_signature`), current Unix timestamp, structural
    /// invariants, and origin-pinned Ed25519 keys.
    pub fn verify(
        &self,
        signed: &SignedAssetManifest,
        expected_pack_id: &str,
        expected_signature: &str,
        now_unix: u64,
    ) -> Result<(), ManifestError> {
        self.verify_for_origin(signed, expected_pack_id, expected_signature, None, now_unix)
    }

    /// Strictly verifies a fetched manifest against an expected `StreamManifestDescriptor`,
    /// additionally binding `expected_origin` when supplied by Shared Core.
    pub fn verify_for_origin(
        &self,
        signed: &SignedAssetManifest,
        expected_pack_id: &str,
        expected_signature: &str,
        expected_origin: Option<&str>,
        now_unix: u64,
    ) -> Result<(), ManifestError> {
        if signed.signature != expected_signature {
            return Err(ManifestError::SignatureMismatch);
        }
        if signed.manifest.asset_pack_id.as_str() != expected_pack_id {
            return Err(ManifestError::PackIdMismatch {
                expected: expected_pack_id.to_owned(),
                actual: signed.manifest.asset_pack_id.as_str().to_owned(),
            });
        }
        if let Some(expected) = expected_origin.filter(|origin| !origin.is_empty()) {
            if signed.manifest.origin_galaxy_id != expected {
                return Err(ManifestError::OriginMismatch {
                    expected: expected.to_owned(),
                    actual: signed.manifest.origin_galaxy_id.clone(),
                });
            }
        }
        self.verify_standalone(signed, now_unix)
    }

    /// Verifies a [`SignedAssetManifest`] without an external descriptor binding (for example,
    /// offline CLI verification).
    ///
    /// Ed25519 signature verification runs BEFORE structural validation and dependency graph
    /// traversal so untrusted manifests are rejected immediately.
    pub fn verify_standalone(
        &self,
        signed: &SignedAssetManifest,
        now_unix: u64,
    ) -> Result<(), ManifestError> {
        let sig = parse_ed25519_signature(&signed.signature)?;
        let signing_input = signed.manifest.canonical_signing_bytes()?;
        let origin = signed.manifest.origin_galaxy_id.as_str();

        #[cfg(test)]
        let verified_for_origin = self
            .trust_store
            .global_testing_keys
            .iter()
            .chain(self.trust_store.keys_for_origin(origin).iter())
            .any(|key| key.verify_strict(&signing_input, &sig).is_ok());

        #[cfg(not(test))]
        let verified_for_origin = self
            .trust_store
            .keys_for_origin(origin)
            .iter()
            .any(|key| key.verify_strict(&signing_input, &sig).is_ok());

        if !verified_for_origin {
            let verified_elsewhere = self
                .trust_store
                .by_origin
                .iter()
                .filter(|(other_origin, _)| other_origin.as_str() != origin)
                .flat_map(|(_, keys)| keys.iter())
                .any(|key| key.verify_strict(&signing_input, &sig).is_ok());

            return if verified_elsewhere {
                Err(ManifestError::KeyNotAuthorizedForOrigin {
                    origin_galaxy_id: origin.to_owned(),
                })
            } else {
                Err(ManifestError::UntrustedSignature)
            };
        }

        if let Some(expires_at_unix) = signed.manifest.expires_at_unix {
            if now_unix >= expires_at_unix {
                return Err(ManifestError::Expired {
                    expires_at_unix,
                    now_unix,
                });
            }
        }

        signed.manifest.validate(self.allow_loopback_http)?;
        Ok(())
    }
}

/// Parses an `"ed25519:<base64url-nopad-64bytes>"` signature string.
pub fn parse_ed25519_signature(encoded: &str) -> Result<Signature, ManifestError> {
    if encoded.contains(char::is_whitespace) {
        return Err(ManifestError::MalformedSignature);
    }
    let Some(b64) = encoded.strip_prefix(SIGNATURE_PREFIX) else {
        return Err(ManifestError::MalformedSignature);
    };
    let raw = URL_SAFE_NO_PAD
        .decode(b64)
        .map_err(|_| ManifestError::MalformedSignature)?;
    Signature::from_slice(&raw).map_err(|_| ManifestError::MalformedSignature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn global_testing_key_and_expected_origin_enforcement() {
        let signer = ManifestSigner::from_seed([0x44; 32]);
        let payload = b"test";
        let manifest = AssetManifest {
            schema_version: MANIFEST_SCHEMA_VERSION,
            asset_pack_id: AssetPackId::from("lowlight.shared.assets.test.v1"),
            origin_galaxy_id: "lowlight".into(),
            namespace_prefix: "shared/lowlight/".into(),
            issued_at_unix: 1_770_000_000,
            expires_at_unix: Some(1_780_000_000),
            key_id: Some(signer.key_id()),
            bundles: vec![BundleChunk {
                id: "chunk-000".into(),
                url: "https://cdn.lowlight.example/blobs/a.tre".into(),
                sha256: sha256_hex(payload),
                size_bytes: payload.len() as u64,
            }],
            files: vec![ManifestFile {
                path: "shared/lowlight/texture/a.dds".into(),
                bundle_id: "chunk-000".into(),
                size_bytes: payload.len() as u64,
                sha256: sha256_hex(payload),
                deps: vec![],
            }],
            templates: vec![],
        };
        let signed = signer.sign(manifest).unwrap();

        let global_trust =
            ManifestTrustStore::empty().with_global_key_for_testing(signer.verifying_key());
        let verifier = ManifestVerifier::new(global_trust);
        assert!(verifier
            .verify_for_origin(
                &signed,
                "lowlight.shared.assets.test.v1",
                &signed.signature,
                Some("lowlight"),
                1_770_000_000,
            )
            .is_ok());
        assert_eq!(
            verifier.verify_for_origin(
                &signed,
                "lowlight.shared.assets.test.v1",
                &signed.signature,
                Some("other-galaxy"),
                1_770_000_000,
            ),
            Err(ManifestError::OriginMismatch {
                expected: "other-galaxy".into(),
                actual: "lowlight".into(),
            })
        );
    }
}
