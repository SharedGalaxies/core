//! Signed asset pack manifest v2 (`sg-asset-manifest.v2`), path and namespace validation,
//! native unencrypted SWG `.tre` v5 archive building/verification, `BundleBuilder`, bounded LRU
//! content-addressed disk cache, HTTPS fetcher, transitive `AssetSettler`, loopback dev asset
//! server, and panic-safe C ABI (`include/sg_assets.h`).
//!
//! Implements the asset-streaming runtime for `sg.client.capability.assets_stream.v1` (ADR-0004).

pub mod builder;
pub mod cache;
pub mod dev_server;
pub mod fetcher;
pub mod ffi;
mod iff_schema;
pub mod lookup;
pub mod manifest;
pub mod modpack;
pub mod path;
pub(crate) mod safe_fs;
pub mod settler;
pub mod tre;

pub use builder::{
    scan_iff_dependencies, BuilderError, BuiltChunk, BuiltPack, BuiltPackPaths, BundleBuildConfig,
    BundleBuilder,
};
pub use cache::{
    AssetCache, CacheConfig, CacheError, CacheStats, MountLease, TempCacheFile,
    DEFAULT_CACHE_QUOTA_BYTES, MAX_LEASE_DIGESTS,
};
pub use dev_server::{DevAssetServer, DevServerError, StagedPackPaths};
pub use fetcher::{
    validate_fetch_url, validate_redirect_target, AssetFetcher, FetchError, FetchPolicy,
    FetchedFile, DEFAULT_MAX_REDIRECTS, MAX_REDIRECTS,
};
pub use lookup::{lookup_names, resolve_lookup, terrain_scene_path};
pub use manifest::{
    decode_verifying_key, encode_verifying_key, validate_asset_url, AssetManifest, BundleChunk,
    ManifestError, ManifestFile, ManifestSigner, ManifestTemplate, ManifestTemplateKind,
    ManifestTrustStore, ManifestVerifier, SignedAssetManifest, MANIFEST_SCHEMA_VERSION,
    MANIFEST_SIGNING_DOMAIN, MAX_BUNDLE_CHUNK_BYTES, MAX_CHUNKS_PER_MANIFEST, MAX_DEP_DEPTH,
    MAX_FILES_PER_MANIFEST, MAX_FILE_UNCOMPRESSED_BYTES, MAX_MANIFEST_BYTES, MAX_PACK_TOTAL_BYTES,
    MAX_TEMPLATES_PER_MANIFEST, SIGNATURE_PREFIX,
};
pub use modpack::{
    verify_mod, ModPack, ModPackBuilder, ModPackEntry, ModPackError, ModReceipt,
    MOD_RECEIPT_SCHEMA_VERSION,
};
pub use path::{
    is_allowed_asset_extension, namespace_prefix_for, swg_crc32, swg_crc32_normalized,
    validate_bundle_id, validate_canonical_path, validate_dependency_path,
    validate_namespaced_path, validate_origin_galaxy_id, DependencyScope, PathError,
    ALLOWED_ASSET_EXTENSIONS, MAX_ASSET_PATH_LEN,
};
pub use settler::{
    AssetSettler, ProgressCallback, SettleError, SettleOptions, SettleProgress, SettledPack,
    SettledSpaceAssets, StreamManifestDescriptor, DEFAULT_MAX_CONCURRENT_DOWNLOADS,
};
pub use tre::{
    verify_tre_v5_against_manifest, TreCompression, TreEntryMeta, TreError, TreV5Builder,
    TreV5Header, TreV5Reader, TRE_COMPRESSOR_NONE, TRE_COMPRESSOR_ZLIB, TRE_HEADER_V5_SIZE,
    TRE_TAG_0005, TRE_TAG_0006, TRE_TAG_TREE, TRE_TOC_ENTRY_V5_SIZE,
};
