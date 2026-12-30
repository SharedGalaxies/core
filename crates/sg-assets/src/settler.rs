//! End-to-end transitive dependency `AssetSettler` with bounded concurrent downloads,
//! full `.tre` v5 + SHA-256 verification before cache promotion, and atomic `MountLease` pinning.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, Semaphore};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;

use crate::cache::{check_lease_size, AssetCache, CacheError, LeasedBlob, TempCacheFile};
use crate::fetcher::{AssetFetcher, FetchError};
use crate::manifest::{
    sha256_hex, AssetManifest, BundleChunk, ManifestError, ManifestTemplate, ManifestTrustStore,
    ManifestVerifier, SignedAssetManifest,
};
use crate::safe_fs::FileStamp;
use crate::tre::{verify_tre_v5_against_manifest_cancellable, TreError};

/// Default maximum concurrent chunk downloads during a single `settle()` operation.
pub const DEFAULT_MAX_CONCURRENT_DOWNLOADS: usize = 4;

/// Reference to a signed asset pack manifest advertised by `Shared Core`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamManifestDescriptor {
    /// `module_id` is its name in the C ABI, which game clients are built against.
    #[serde(rename = "module_id", alias = "moduleId")]
    pub pack_id: String,
    #[serde(alias = "manifestUrl")]
    pub manifest_url: String,
    pub signature: String,
    /// The expected publisher, an Origin Galaxy or a creator, bound by Shared Core or the caller.
    #[serde(default, alias = "originGalaxyId")]
    pub origin_galaxy_id: Option<String>,
}

/// Verified, cached, and pinned assets for one settled asset pack.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledPack {
    /// `module_id` is its name in the C ABI, which game clients are built against.
    #[serde(rename = "module_id")]
    pub pack_id: String,
    pub origin_galaxy_id: String,
    pub namespace_prefix: String,
    pub local_tre_paths: Vec<PathBuf>,
    pub templates: Vec<ManifestTemplate>,
}

/// Complete result of an atomic [`AssetSettler::settle`] operation.
///
/// The caller MUST call [`AssetSettler::release_lease`] (or [`AssetCache::release_lease`]) with
/// `lease_id` once the Shared Space is unmounted so cached blobs become eligible for LRU eviction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledSpaceAssets {
    pub lease_id: u64,
    /// `modules` is its name in the C ABI, which game clients are built against.
    #[serde(rename = "modules")]
    pub packs: Vec<SettledPack>,
}

/// Live settlement progress snapshot delivered to optional progress callbacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettleProgress {
    pub percent: u32,
    pub completed_chunks: usize,
    pub total_chunks: usize,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
}

/// Thread-safe callback invoked as settlement downloads and verifies chunks.
pub type ProgressCallback = Arc<dyn Fn(SettleProgress) + Send + Sync>;

/// Optional configuration for a single [`AssetSettler::settle_with_options`] call.
#[derive(Clone, Default)]
pub struct SettleOptions {
    /// Override current Unix timestamp (seconds) for deterministic expiry verification.
    pub now_unix: Option<u64>,
    /// Optional per-pack subset of root file paths (namespaced `shared/<origin>/...`) for
    /// transitive dependency closure. Packs not listed settle every file they have: a scene, a
    /// sound or a string table is used by name and no template leads to it.
    pub required_template_roots: Option<BTreeMap<String, Vec<String>>>,
    /// Packs that are welcome but not needed. One that cannot be settled in a part of the time, or
    /// that would replace a file of a pack before it, is left out of the result instead of failing
    /// the settlement.
    pub optional_packs: BTreeSet<String>,
    /// Maximum concurrent chunk downloads of all packs together (`1..=4`, default `4`).
    pub max_concurrent_downloads: Option<usize>,
    /// Optional live progress callback.
    pub on_progress: Option<ProgressCallback>,
}

impl SettleOptions {
    pub fn with_now_unix(mut self, now_unix: u64) -> Self {
        self.now_unix = Some(now_unix);
        self
    }

    pub fn with_required_template_roots(mut self, roots: BTreeMap<String, Vec<String>>) -> Self {
        self.required_template_roots = Some(roots);
        self
    }

    pub fn with_optional_packs(mut self, packs: impl IntoIterator<Item = String>) -> Self {
        self.optional_packs = packs.into_iter().collect();
        self
    }

    pub fn with_max_concurrent_downloads(mut self, limit: usize) -> Self {
        self.max_concurrent_downloads = Some(limit);
        self
    }

    pub fn with_progress_callback(mut self, cb: ProgressCallback) -> Self {
        self.on_progress = Some(cb);
        self
    }
}

/// Typed errors produced by [`AssetSettler`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SettleError {
    #[error("asset settlement exceeded deadline of {deadline_ms} ms")]
    DeadlineExceeded { deadline_ms: u64 },
    #[error("conflicting stream manifest descriptors for pack `{pack_id}`")]
    ConflictingDescriptor { pack_id: String },
    #[error("conflicting mounted asset path `{path}` between `{first_pack}` and `{second_pack}`")]
    ConflictingAssetPath {
        path: String,
        first_pack: String,
        second_pack: String,
    },
    #[error("manifest validation or signature verification failed: {0}")]
    Manifest(#[from] ManifestError),
    #[error("asset fetch failed: {0}")]
    Fetch(#[from] FetchError),
    #[error("disk cache operation failed: {0}")]
    Cache(#[from] CacheError),
    #[error(".tre v5 verification failed: {0}")]
    Tre(#[from] TreError),
    #[error("chunk `{bundle_id}` downloaded size {actual} does not match manifest {expected}")]
    ChunkSizeMismatch {
        bundle_id: String,
        expected: u64,
        actual: u64,
    },
    #[error(
        "chunk `{bundle_id}` downloaded sha256 `{actual}` does not match manifest `{expected}`"
    )]
    ChunkDigestMismatch {
        bundle_id: String,
        expected: String,
        actual: String,
    },
    #[error("I/O error at `{}`: {message}", path.display())]
    Io { path: PathBuf, message: String },
    #[error("background verification task failed: {0}")]
    TaskJoin(String),
}

impl SettleError {
    /// Reports a cache operation that ran into the settlement deadline as the missed deadline.
    fn from_cache(err: CacheError, deadline_ms: u64) -> Self {
        match err {
            CacheError::LockTimeout { .. } | CacheError::VerificationTimeout { .. } => {
                Self::DeadlineExceeded { deadline_ms }
            }
            other => Self::Cache(other),
        }
    }
}

/// Coordinates manifest fetching/verification, transitive dependency closure, bounded concurrent
/// chunk downloads, full `.tre` v5 integrity checks, and atomic `MountLease` pinning.
#[derive(Clone, Debug)]
pub struct AssetSettler {
    cache: AssetCache,
    fetcher: AssetFetcher,
}

impl AssetSettler {
    pub fn new(cache: AssetCache, fetcher: AssetFetcher) -> Self {
        Self { cache, fetcher }
    }

    pub fn cache(&self) -> &AssetCache {
        &self.cache
    }

    pub fn fetcher(&self) -> &AssetFetcher {
        &self.fetcher
    }

    /// Releases a previously returned [`SettledSpaceAssets::lease_id`] from the underlying cache.
    pub fn release_lease(&self, lease_id: u64) -> bool {
        self.cache.release_lease(lease_id)
    }

    /// Settles all `descriptors` against `trust_store` within `deadline` using default options.
    pub async fn settle(
        &self,
        descriptors: &[StreamManifestDescriptor],
        trust_store: &ManifestTrustStore,
        deadline: Duration,
    ) -> Result<SettledSpaceAssets, SettleError> {
        self.settle_with_options(descriptors, trust_store, deadline, SettleOptions::default())
            .await
    }

    /// Settles all `descriptors` against `trust_store` within `deadline` with explicit options.
    ///
    /// Guarantees all-or-nothing semantics, except for
    /// [`optional_packs`](SettleOptions::optional_packs): on any error or timeout, all spawned background tasks
    /// are aborted and joined before returning, all temporary staging files and partial pins are
    /// cleaned up, and no unverified blobs or manifests are promoted into [`AssetCache`].
    ///
    /// Waiting for a cache lock held by another client counts against `deadline`, and rollback
    /// never waits for one, so a stalled sibling process cannot hold up the return.
    ///
    /// Progress callbacks are invoked strictly synchronously on the settling task and never after
    /// this future resolves.
    pub async fn settle_with_options(
        &self,
        descriptors: &[StreamManifestDescriptor],
        trust_store: &ManifestTrustStore,
        deadline: Duration,
        mut options: SettleOptions,
    ) -> Result<SettledSpaceAssets, SettleError> {
        let callback = options.on_progress.take();
        let emit_progress = callback.is_some();
        self.settle_with_local_progress(
            descriptors,
            trust_store,
            deadline,
            options,
            emit_progress,
            move |progress| {
                if let Some(ref cb) = callback {
                    cb(progress);
                }
            },
        )
        .await
    }

    /// Internal settlement entry point that dispatches [`SettleProgress`] updates strictly
    /// synchronously on the calling task via `on_progress`, without requiring `on_progress` to be
    /// `Send` or `Sync` (used by the C FFI facade so raw `user_data` pointers never cross threads).
    pub(crate) async fn settle_with_local_progress<F>(
        &self,
        descriptors: &[StreamManifestDescriptor],
        trust_store: &ManifestTrustStore,
        deadline: Duration,
        mut options: SettleOptions,
        emit_progress: bool,
        mut on_progress: F,
    ) -> Result<SettledSpaceAssets, SettleError>
    where
        F: FnMut(SettleProgress),
    {
        let optional_packs = std::mem::take(&mut options.optional_packs);
        let (optional, required): (Vec<_>, Vec<_>) = descriptors
            .iter()
            .cloned()
            .partition(|desc| optional_packs.contains(&desc.pack_id));
        // One limit for all packs of this settlement, however many are settled at the same time.
        let concurrency = options
            .max_concurrent_downloads
            .unwrap_or(DEFAULT_MAX_CONCURRENT_DOWNLOADS)
            .clamp(1, DEFAULT_MAX_CONCURRENT_DOWNLOADS);
        let downloads = Arc::new(Semaphore::new(concurrency));
        if optional.is_empty() {
            let settled = self.settle_set(
                &required,
                trust_store,
                deadline,
                options,
                &downloads,
                emit_progress,
                on_progress,
            );
            return settled.await.map(LeasedSet::into_assets);
        }

        let deadline_ms = deadline.as_millis().min(u64::MAX as u128) as u64;
        let deadline_at = Instant::now() + deadline;
        let mut phases = ProgressPhases::new(1 + optional.len());
        let mut settled = self
            .settle_set(
                &required,
                trust_store,
                deadline,
                options.clone(),
                &downloads,
                emit_progress,
                |progress| on_progress(phases.during(progress)),
            )
            .await?;
        phases.next();

        let left = deadline_at.saturating_duration_since(Instant::now());
        let budget = optional_budget(deadline, left);
        let permits = Arc::new(Semaphore::new(MAX_CONCURRENT_OPTIONAL_PACKS));
        let budget_ends = Instant::now() + budget;
        // One pack that takes all the time it has must not cost the others their common lease.
        let packs_end = budget_ends - budget / 5;
        let mut tasks = JoinSet::new();
        for (index, desc) in optional.into_iter().enumerate() {
            let (settler, trust_store) = (self.clone(), trust_store.clone());
            let (options, permits) = (options.clone(), Arc::clone(&permits));
            let downloads = Arc::clone(&downloads);
            tasks.spawn(async move {
                let _permit = permits.acquire_owned().await;
                let left = packs_end.saturating_duration_since(Instant::now());
                let pack = std::slice::from_ref(&desc);
                let set = settler
                    .settle_set(pack, &trust_store, left, options, &downloads, false, |_| {})
                    .await;
                (index, desc.pack_id.clone(), set)
            });
        }
        // Each set holds its own lease, also while it waits here to be collected, and releases it
        // when it is dropped.
        let mut extras = BTreeMap::new();
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok((index, _, Ok(set))) => {
                    extras.insert(index, set);
                }
                Ok((_, pack_id, Err(error))) => {
                    tracing::warn!(pack_id, %error, "going on without an optional asset pack");
                }
                Err(error) => tracing::warn!(%error, "an optional asset pack was not settled"),
            }
            if emit_progress {
                phases.next();
                on_progress(phases.now());
            }
        }

        let mut merged = settled.set.clone();
        for extra in extras.values() {
            merged.add(&extra.set);
        }
        if merged.assets.packs.len() > settled.set.assets.packs.len() {
            // This may wait for a sibling that holds the cache's lock. The required packs have a
            // lease of their own, so it is not worth more than the time for optional packs.
            let blobs = merged.blobs.clone();
            let lease = self
                .cache
                .acquire_lease_until(blobs, Some(budget_ends.into_std()));
            match lease {
                Ok(lease) => {
                    let guard = RollbackLeaseGuard::new(self.cache.clone());
                    guard.track(lease.lease_id);
                    merged.assets.lease_id = lease.lease_id;
                    settled = LeasedSet {
                        set: merged,
                        lease: guard,
                    };
                }
                Err(error) => {
                    tracing::warn!(%error, "going on without the optional asset packs");
                }
            }
        }
        drop(extras);
        if Instant::now() >= deadline_at {
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }
        if emit_progress {
            on_progress(phases.finished());
            // The callback ran caller code, so the blobs are verified again.
            self.cache
                .verify_blobs(&settled.set.blobs, Some(deadline_at.into_std()))
                .map_err(|err| SettleError::from_cache(err, deadline_ms))?;
            if Instant::now() >= deadline_at {
                return Err(SettleError::DeadlineExceeded { deadline_ms });
            }
        }
        Ok(settled.into_assets())
    }

    /// Settles all of `descriptors` or nothing. `downloads` limits the downloads at any time.
    #[allow(clippy::too_many_arguments)]
    async fn settle_set<F>(
        &self,
        descriptors: &[StreamManifestDescriptor],
        trust_store: &ManifestTrustStore,
        deadline: Duration,
        options: SettleOptions,
        downloads: &Arc<Semaphore>,
        emit_progress: bool,
        mut on_progress: F,
    ) -> Result<LeasedSet, SettleError>
    where
        F: FnMut(SettleProgress),
    {
        let deadline_ms = deadline.as_millis().min(u64::MAX as u128) as u64;
        let deadline_at = Instant::now() + deadline;
        let lock_deadline = Some(deadline_at.into_std());
        let cache_err = |err| SettleError::from_cache(err, deadline_ms);

        // 1. Deduplicate descriptors and reject conflicting definitions for the same pack_id.
        let mut unique_descriptors: Vec<&StreamManifestDescriptor> = Vec::new();
        let mut seen_by_pack: HashMap<&str, &StreamManifestDescriptor> = HashMap::new();
        for desc in descriptors {
            if let Some(&prev) = seen_by_pack.get(desc.pack_id.as_str()) {
                if prev != desc {
                    return Err(SettleError::ConflictingDescriptor {
                        pack_id: desc.pack_id.clone(),
                    });
                }
                continue;
            }
            seen_by_pack.insert(desc.pack_id.as_str(), desc);
            unique_descriptors.push(desc);
        }

        if unique_descriptors.is_empty() {
            if Instant::now() >= deadline_at {
                return Err(SettleError::DeadlineExceeded { deadline_ms });
            }
            if emit_progress {
                on_progress(SettleProgress {
                    percent: 100,
                    completed_chunks: 0,
                    total_chunks: 0,
                    downloaded_bytes: 0,
                    total_bytes: 0,
                });
            }
            if Instant::now() >= deadline_at {
                return Err(SettleError::DeadlineExceeded { deadline_ms });
            }
            return Ok(LeasedSet {
                set: SettledSet::default(),
                lease: RollbackLeaseGuard::new(self.cache.clone()),
            });
        }

        let now_unix = options.now_unix.unwrap_or_else(current_unix_seconds);
        let allow_loopback_http = self.fetcher.policy().allow_loopback_http;
        let verifier = ManifestVerifier::new(trust_store.clone())
            .with_allow_loopback_http(allow_loopback_http);

        // 2. Fetch (or load from cache) and strictly verify every manifest. Newly fetched
        //    manifests are committed to AssetCache only once the entire settlement succeeds.
        struct PlannedPack {
            manifest: Arc<AssetManifest>,
            required_chunks: Vec<BundleChunk>,
            selected_templates: Vec<ManifestTemplate>,
        }

        let mut planned_packs: Vec<PlannedPack> = Vec::with_capacity(unique_descriptors.len());
        let mut pending_manifests: Vec<(String, Vec<u8>)> = Vec::new();

        for desc in unique_descriptors {
            // Always validate manifest URL against policy before checking cache.
            self.fetcher.validate_url(&desc.manifest_url)?;

            let cache_key = manifest_cache_key(
                &desc.pack_id,
                &desc.signature,
                desc.origin_galaxy_id.as_deref(),
            );
            let cached_bytes = self
                .cache
                .get_manifest_until(&cache_key, lock_deadline)
                .map_err(cache_err)?;
            let signed = match verify_cached_manifest(cached_bytes, desc, &verifier, now_unix)? {
                Some(cached) => cached,
                None => {
                    let raw = tokio::time::timeout_at(
                        deadline_at,
                        self.fetcher.fetch_manifest_bytes(&desc.manifest_url),
                    )
                    .await
                    .map_err(|_| SettleError::DeadlineExceeded { deadline_ms })??;
                    let parsed = SignedAssetManifest::from_json_bytes(&raw)?;
                    verifier.verify_for_origin(
                        &parsed,
                        &desc.pack_id,
                        &desc.signature,
                        desc.origin_galaxy_id.as_deref(),
                        now_unix,
                    )?;
                    pending_manifests.push((cache_key, raw));
                    parsed
                }
            };

            let manifest = signed.manifest;
            let (roots, selected_templates) = select_closure_roots(
                &manifest,
                options
                    .required_template_roots
                    .as_ref()
                    .and_then(|map| map.get(manifest.asset_pack_id.as_str())),
            );
            let root_refs: Vec<&str> = roots.iter().map(String::as_str).collect();
            let closure_files = manifest.transitive_closure(&root_refs)?;

            let required_bundle_ids: BTreeSet<&str> = closure_files
                .iter()
                .map(|file| file.bundle_id.as_str())
                .collect();

            let mut required_chunks = Vec::new();
            for chunk in &manifest.bundles {
                if required_bundle_ids.contains(chunk.id.as_str()) {
                    // Validate every required chunk URL and policy size cap upfront.
                    self.fetcher.validate_url(&chunk.url)?;
                    if chunk.size_bytes > self.fetcher.policy().max_chunk_bytes {
                        return Err(SettleError::Fetch(FetchError::ResponseTooLarge {
                            url: chunk.url.clone(),
                            limit: self.fetcher.policy().max_chunk_bytes,
                            actual: Some(chunk.size_bytes),
                        }));
                    }
                    required_chunks.push(chunk.clone());
                }
            }

            planned_packs.push(PlannedPack {
                manifest: Arc::new(manifest),
                required_chunks,
                selected_templates,
            });
        }

        // 2b. Reject conflicting mounted dependency paths across all selected packs/archives
        //     before downloading or promoting any blobs: two packs from the same origin must not
        //     map the same virtual path to different file digests.
        let mut seen_paths: HashMap<&str, (&str, &str)> = HashMap::new();
        for planned in &planned_packs {
            let selected_bundles: BTreeSet<&str> = planned
                .required_chunks
                .iter()
                .map(|c| c.id.as_str())
                .collect();
            let pack_id = planned.manifest.asset_pack_id.as_str();
            for file in planned
                .manifest
                .files
                .iter()
                .filter(|f| selected_bundles.contains(f.bundle_id.as_str()))
            {
                if let Some(&(first_pack, first_sha)) = seen_paths.get(file.path.as_str()) {
                    if first_sha != file.sha256.as_str() {
                        return Err(SettleError::ConflictingAssetPath {
                            path: file.path.clone(),
                            first_pack: first_pack.to_owned(),
                            second_pack: pack_id.to_owned(),
                        });
                    }
                } else {
                    seen_paths.insert(file.path.as_str(), (pack_id, file.sha256.as_str()));
                }
            }
        }

        // 3. Deduplicate required chunks across all planned packs by content-addressed sha256.
        struct ChunkTarget {
            chunk: BundleChunk,
            /// Every `(manifest, bundle_id)` that references this blob sha256.
            verifications: Vec<(Arc<AssetManifest>, String)>,
        }

        let mut chunk_targets: BTreeMap<String, ChunkTarget> = BTreeMap::new();
        for planned in &planned_packs {
            for chunk in &planned.required_chunks {
                let entry = chunk_targets
                    .entry(chunk.sha256.clone())
                    .or_insert_with(|| ChunkTarget {
                        chunk: chunk.clone(),
                        verifications: Vec::new(),
                    });
                entry
                    .verifications
                    .push((Arc::clone(&planned.manifest), chunk.id.clone()));
            }
        }

        let total_chunks = chunk_targets.len();
        // The consolidated lease must be able to pin every chunk; refuse before downloading.
        check_lease_size(total_chunks)?;
        let total_bytes: u64 = chunk_targets
            .values()
            .map(|target| target.chunk.size_bytes)
            .sum();

        let (progress_tx, mut progress_rx) = if emit_progress {
            let (tx, rx) = mpsc::unbounded_channel();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let progress = Arc::new(ProgressTracker::new(total_chunks, total_bytes, progress_tx));
        progress.emit();
        drain_progress(&mut progress_rx, &mut on_progress, deadline_at);
        if Instant::now() >= deadline_at {
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        // Guard releases any temporary pins automatically if settlement fails or is cancelled.
        let rollback_guard = RollbackLeaseGuard::new(self.cache.clone());
        let cancel_verify = Arc::new(AtomicBool::new(false));
        let mut cancel_on_drop = CancelOnDropGuard::new(Arc::clone(&cancel_verify));
        let blocking_verifiers: Arc<Mutex<Vec<JoinHandle<Result<(), SettleError>>>>> =
            Arc::new(Mutex::new(Vec::new()));

        // 4. Separate cache hits from missing chunks; pin and verify cache hits immediately.
        //    Each blob keeps the stamp of the file that was verified, so the final checks can prove
        //    that the returned path still names that file.
        let mut resolved: BTreeMap<String, (PathBuf, FileStamp)> = BTreeMap::new();
        let mut to_download: Vec<ChunkTarget> = Vec::new();

        for (sha256, target) in chunk_targets {
            let cached = self
                .cache
                .get_blob_and_lease(&sha256, lock_deadline)
                .map_err(cache_err)?;
            if let Some(LeasedBlob {
                path,
                file,
                stamp,
                lease,
            }) = cached
            {
                rollback_guard.track(lease.lease_id);

                let verified = tokio::time::timeout_at(
                    deadline_at,
                    verify_tre_handle_for_all(
                        &path,
                        file,
                        target.verifications,
                        Arc::clone(&cancel_verify),
                        Arc::clone(&blocking_verifiers),
                    ),
                )
                .await;
                match verified {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        cancel_verify.store(true, Ordering::Relaxed);
                        drain_blocking_verifiers(&blocking_verifiers).await;
                        rollback_guard.release_all_now();
                        return Err(err);
                    }
                    Err(_) => {
                        cancel_verify.store(true, Ordering::Relaxed);
                        drain_blocking_verifiers(&blocking_verifiers).await;
                        rollback_guard.release_all_now();
                        return Err(SettleError::DeadlineExceeded { deadline_ms });
                    }
                }
                progress.add_bytes(target.chunk.size_bytes);
                progress.complete_chunk();
                drain_progress(&mut progress_rx, &mut on_progress, deadline_at);
                resolved.insert(sha256, (path, stamp));
            } else {
                to_download.push(target);
            }
        }

        // 5. Download and verify all missing chunks into staging temp files with bounded
        //    concurrency (max 4). Promotion into AssetCache is deferred until EVERY chunk passes
        //    verification so any single failure leaves AssetCache completely unpolluted.
        struct VerifiedStagedChunk {
            sha256: String,
            size_bytes: u64,
            temp_file: TempCacheFile,
        }

        let mut join_set: JoinSet<Result<VerifiedStagedChunk, SettleError>> = JoinSet::new();

        for target in to_download {
            let permit_sem = Arc::clone(downloads);
            let cache = self.cache.clone();
            let fetcher = self.fetcher.clone();
            let progress = Arc::clone(&progress);
            let cancel_flag = Arc::clone(&cancel_verify);
            let verifiers = Arc::clone(&blocking_verifiers);

            join_set.spawn(async move {
                let _permit = permit_sem
                    .acquire_owned()
                    .await
                    .map_err(|e| SettleError::TaskJoin(e.to_string()))?;

                let temp_file = cache.create_temp_file()?;
                let write_std_file = temp_file.try_clone_file().map_err(|e| SettleError::Io {
                    path: temp_file.path().to_path_buf(),
                    message: e.to_string(),
                })?;
                let open_tokio_file = tokio::fs::File::from_std(write_std_file);
                let max_bytes = fetcher.policy().max_chunk_bytes;
                let reported = Arc::new(AtomicU64::new(0));
                let reported_cb = Arc::clone(&reported);
                let progress_ref = Arc::clone(&progress);
                let chunk_cap = target.chunk.size_bytes;

                let fetched = fetcher
                    .fetch_chunk_to_open_file(
                        &target.chunk.url,
                        temp_file.path(),
                        open_tokio_file,
                        max_bytes,
                        move |so_far, _| {
                            let clamped = so_far.min(chunk_cap);
                            let prev = reported_cb.fetch_max(clamped, Ordering::Relaxed);
                            if clamped > prev {
                                progress_ref.add_bytes(clamped - prev);
                            }
                        },
                    )
                    .await?;

                if fetched.size_bytes != target.chunk.size_bytes {
                    return Err(SettleError::ChunkSizeMismatch {
                        bundle_id: target.chunk.id.clone(),
                        expected: target.chunk.size_bytes,
                        actual: fetched.size_bytes,
                    });
                }
                if fetched.sha256 != target.chunk.sha256 {
                    return Err(SettleError::ChunkDigestMismatch {
                        bundle_id: target.chunk.id.clone(),
                        expected: target.chunk.sha256.clone(),
                        actual: fetched.sha256,
                    });
                }

                // Strictly verify .tre v5 layout + every file SHA-256 directly from the SAME
                // validated staging handle BEFORE promoting into cache.
                let verify_std_file = temp_file.try_clone_file().map_err(|e| SettleError::Io {
                    path: temp_file.path().to_path_buf(),
                    message: e.to_string(),
                })?;
                verify_tre_handle_for_all(
                    temp_file.path(),
                    verify_std_file,
                    target.verifications,
                    cancel_flag,
                    verifiers,
                )
                .await?;

                let already_reported = reported.load(Ordering::Relaxed);
                if already_reported < target.chunk.size_bytes {
                    progress.add_bytes(target.chunk.size_bytes - already_reported);
                }
                progress.complete_chunk();

                Ok(VerifiedStagedChunk {
                    sha256: target.chunk.sha256,
                    size_bytes: fetched.size_bytes,
                    temp_file,
                })
            });
        }

        let mut verified_staged: Vec<VerifiedStagedChunk> = Vec::new();
        let mut download_failure: Option<SettleError> = None;
        if !join_set.is_empty() {
            let sleep = tokio::time::sleep_until(deadline_at);
            tokio::pin!(sleep);

            while !join_set.is_empty() {
                tokio::select! {
                    biased;
                    _ = &mut sleep => {
                        download_failure = Some(SettleError::DeadlineExceeded { deadline_ms });
                        break;
                    }
                    maybe_progress = recv_progress(&mut progress_rx), if progress_rx.is_some() => {
                        match maybe_progress {
                            Some(snapshot) => on_progress(snapshot),
                            None => progress_rx = None,
                        }
                    }
                    joined = join_set.join_next() => {
                        match joined {
                            Some(Ok(Ok(staged))) => {
                                drain_progress(&mut progress_rx, &mut on_progress, deadline_at);
                                verified_staged.push(staged);
                            }
                            Some(Ok(Err(err))) => {
                                download_failure = Some(err);
                                break;
                            }
                            Some(Err(join_err)) => {
                                download_failure = Some(SettleError::TaskJoin(join_err.to_string()));
                                break;
                            }
                            None => break,
                        }
                    }
                }
            }
        }
        if let Some(err) = download_failure {
            cancel_verify.store(true, Ordering::Relaxed);
            abort_and_drain(&mut join_set).await;
            drain_blocking_verifiers(&blocking_verifiers).await;
            drop(verified_staged);
            rollback_guard.release_all_now();
            return Err(err);
        }
        drain_blocking_verifiers(&blocking_verifiers).await;
        cancel_on_drop.disarm();

        if Instant::now() >= deadline_at {
            drop(verified_staged);
            rollback_guard.release_all_now();
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        // 6. All chunks passed full verification. Promote staged chunks into AssetCache, pinning
        //    each as it lands so later promotions in this same visit cannot evict earlier ones,
        //    and rechecking the deadline before and after each synchronous promotion step.
        for staged in verified_staged {
            if Instant::now() >= deadline_at {
                rollback_guard.release_all_now();
                return Err(SettleError::DeadlineExceeded { deadline_ms });
            }
            let (dest_path, stamp, temp_lease) = self
                .cache
                .promote_blob_from_temp_and_lease(
                    staged.temp_file,
                    &staged.sha256,
                    staged.size_bytes,
                    lock_deadline,
                )
                .map_err(cache_err)?;
            rollback_guard.track(temp_lease.lease_id);
            if Instant::now() >= deadline_at {
                rollback_guard.release_all_now();
                return Err(SettleError::DeadlineExceeded { deadline_ms });
            }
            resolved.insert(staged.sha256, (dest_path, stamp));
        }

        for (cache_key, raw) in pending_manifests {
            if Instant::now() >= deadline_at {
                rollback_guard.release_all_now();
                return Err(SettleError::DeadlineExceeded { deadline_ms });
            }
            self.cache
                .put_manifest_until(&cache_key, &raw, lock_deadline)
                .map_err(cache_err)?;
        }

        if Instant::now() >= deadline_at {
            rollback_guard.release_all_now();
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        // 7. Atomically acquire one consolidated MountLease covering every blob in the space,
        //    then release all temporary per-chunk leases (zero unpinned window). Guard the final
        //    lease so any late deadline expiry or callback unwind releases it cleanly. A blob
        //    replaced since it was verified fails the settlement instead of being returned.
        let verified_blobs: BTreeMap<_, _> = resolved
            .iter()
            .map(|(sha256, (_, stamp))| (sha256.clone(), Some(*stamp)))
            .collect();
        let final_lease = self
            .cache
            .acquire_lease_until(verified_blobs.clone(), lock_deadline)
            .map_err(cache_err)?;
        let final_lease_guard = RollbackLeaseGuard::new(self.cache.clone());
        final_lease_guard.track(final_lease.lease_id);
        rollback_guard.release_all_now();

        if Instant::now() >= deadline_at {
            final_lease_guard.release_all_now();
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        let files = seen_paths
            .into_iter()
            .map(|(path, (_, sha256))| (path.to_owned(), sha256.to_owned()))
            .collect();
        let mut packs = Vec::with_capacity(planned_packs.len());
        for planned in planned_packs {
            let local_tre_paths: Vec<PathBuf> = planned
                .required_chunks
                .iter()
                .map(|chunk| {
                    resolved
                        .get(&chunk.sha256)
                        .map(|(path, _)| path.clone())
                        .expect("all required chunks resolved before building SettledPack")
                })
                .collect();

            packs.push(SettledPack {
                pack_id: planned.manifest.asset_pack_id.as_str().to_owned(),
                origin_galaxy_id: planned.manifest.origin_galaxy_id.clone(),
                namespace_prefix: planned.manifest.namespace_prefix.clone(),
                local_tre_paths,
                templates: planned.selected_templates,
            });
        }

        if Instant::now() >= deadline_at {
            final_lease_guard.release_all_now();
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        progress.finish();
        drain_progress(&mut progress_rx, &mut on_progress, deadline_at);

        if Instant::now() >= deadline_at {
            final_lease_guard.release_all_now();
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        // The callbacks ran caller code after the lease was taken, so the blobs are verified again
        // while the guard can still release that lease.
        self.cache
            .verify_blobs(&verified_blobs, lock_deadline)
            .map_err(cache_err)?;
        if Instant::now() >= deadline_at {
            final_lease_guard.release_all_now();
            return Err(SettleError::DeadlineExceeded { deadline_ms });
        }

        Ok(LeasedSet {
            set: SettledSet {
                assets: SettledSpaceAssets {
                    lease_id: final_lease.lease_id,
                    packs,
                },
                blobs: verified_blobs,
                files,
            },
            lease: final_lease_guard,
        })
    }
}

/// How long all optional packs together, with the lease on them, may take when `left` of `deadline`
/// remains.
///
/// Nobody waits long for what can be done without. The last third belongs to the caller, who still
/// has to mount the packs and load what they are for.
fn optional_budget(deadline: Duration, left: Duration) -> Duration {
    (left / 2).min(left.saturating_sub(deadline / 3))
}

/// How many optional packs are settled at the same time.
const MAX_CONCURRENT_OPTIONAL_PACKS: usize = 4;

/// A [`SettledSet`] with the lease on its blobs, which is released unless somebody takes them with
/// [`into_assets`](Self::into_assets).
struct LeasedSet {
    set: SettledSet,
    lease: RollbackLeaseGuard,
}

impl LeasedSet {
    fn into_assets(self) -> SettledSpaceAssets {
        self.lease.disarm();
        self.set.assets
    }
}

/// Settled packs, with what it takes to add others to them.
#[derive(Clone)]
struct SettledSet {
    assets: SettledSpaceAssets,
    /// The leased blobs by digest.
    blobs: BTreeMap<String, Option<FileStamp>>,
    /// The digest of every mounted file by path.
    files: BTreeMap<String, String>,
}

impl Default for SettledSet {
    fn default() -> Self {
        Self {
            assets: SettledSpaceAssets {
                lease_id: 0,
                packs: Vec::new(),
            },
            blobs: BTreeMap::new(),
            files: BTreeMap::new(),
        }
    }
}

impl SettledSet {
    /// Adds the packs of `other`, unless they would change a file that is already here.
    fn add(&mut self, other: &SettledSet) {
        let clash = other
            .files
            .iter()
            .find(|(path, sha256)| self.files.get(*path).is_some_and(|here| here != *sha256));
        let new_blobs = other.blobs.keys().filter(|b| !self.blobs.contains_key(*b));
        let too_many = check_lease_size(self.blobs.len() + new_blobs.count()).is_err();
        if clash.is_some() || too_many {
            let packs: Vec<_> = other.assets.packs.iter().map(|p| &p.pack_id).collect();
            let path = clash.map(|(path, _)| path.as_str());
            tracing::warn!(
                ?packs,
                path,
                "optional asset pack does not fit with the others"
            );
            return;
        }
        self.assets.packs.extend(other.assets.packs.clone());
        self.blobs.extend(other.blobs.clone());
        self.files.extend(other.files.clone());
    }
}

/// Joins the progress of several settlements, so that it never goes back.
struct ProgressPhases {
    phase: usize,
    phases: usize,
    last: SettleProgress,
}

impl ProgressPhases {
    fn new(phases: usize) -> Self {
        Self {
            phase: 0,
            phases,
            last: SettleProgress {
                percent: 0,
                completed_chunks: 0,
                total_chunks: 0,
                downloaded_bytes: 0,
                total_bytes: 0,
            },
        }
    }

    fn during(&mut self, progress: SettleProgress) -> SettleProgress {
        let done = self.phase * 100 + progress.percent as usize;
        // 100 is for when everything is there.
        let percent = (done / self.phases).min(99) as u32;
        self.last = SettleProgress {
            percent,
            ..progress
        };
        self.last
    }

    fn next(&mut self) {
        self.phase += 1;
    }

    fn now(&mut self) -> SettleProgress {
        let nothing_more = SettleProgress {
            percent: 0,
            ..self.last
        };
        self.during(nothing_more)
    }

    fn finished(&self) -> SettleProgress {
        SettleProgress {
            percent: 100,
            ..self.last
        }
    }
}

/// Parses a cached manifest document, returning `None` when absent or unparseable.
fn verify_cached_manifest(
    cached_bytes: Option<Vec<u8>>,
    desc: &StreamManifestDescriptor,
    verifier: &ManifestVerifier,
    now_unix: u64,
) -> Result<Option<SignedAssetManifest>, SettleError> {
    let Some(cached_bytes) = cached_bytes else {
        return Ok(None);
    };
    let Ok(parsed) = SignedAssetManifest::from_json_bytes(&cached_bytes) else {
        return Ok(None);
    };
    // Re-verify signature, descriptor binding, expected origin, trust store, and expiry even on cache hit.
    verifier.verify_for_origin(
        &parsed,
        &desc.pack_id,
        &desc.signature,
        desc.origin_galaxy_id.as_deref(),
        now_unix,
    )?;
    Ok(Some(parsed))
}

fn manifest_cache_key(pack_id: &str, signature: &str, expected_origin: Option<&str>) -> String {
    let origin = expected_origin.unwrap_or("");
    let input = format!("sg-manifest-cache.v2\n{pack_id}\n{origin}\n{signature}");
    sha256_hex(input.as_bytes())
}

struct CancelOnDropGuard {
    flag: Arc<AtomicBool>,
    disarmed: bool,
}

impl CancelOnDropGuard {
    fn new(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            disarmed: false,
        }
    }

    fn disarm(&mut self) {
        self.disarmed = true;
    }
}

impl Drop for CancelOnDropGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.flag.store(true, Ordering::Relaxed);
        }
    }
}

fn select_closure_roots(
    manifest: &AssetManifest,
    explicit_roots: Option<&Vec<String>>,
) -> (Vec<String>, Vec<ManifestTemplate>) {
    if let Some(roots) = explicit_roots {
        let root_set: BTreeSet<&str> = roots.iter().map(String::as_str).collect();
        let selected_templates = manifest
            .templates
            .iter()
            .filter(|t| root_set.contains(t.root_file.as_str()))
            .cloned()
            .collect();
        (roots.clone(), selected_templates)
    } else {
        let roots = manifest.files.iter().map(|f| f.path.clone()).collect();
        (roots, manifest.templates.clone())
    }
}

async fn run_blocking_verifier<R>(
    verifications: Vec<(Arc<AssetManifest>, String)>,
    cancel: Arc<AtomicBool>,
    tracked: Arc<Mutex<Vec<JoinHandle<Result<(), SettleError>>>>>,
    read_bytes: R,
) -> Result<(), SettleError>
where
    R: FnOnce() -> Result<Vec<u8>, SettleError> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    let handle = tokio::task::spawn_blocking(move || {
        let res = (|| {
            if cancel.load(Ordering::Relaxed) {
                return Ok(());
            }
            let bytes = read_bytes()?;
            for (manifest, bundle_id) in verifications {
                if !verify_tre_v5_against_manifest_cancellable(
                    &bytes, &manifest, &bundle_id, &cancel,
                )? {
                    return Ok(());
                }
            }
            Ok::<(), SettleError>(())
        })();
        let _ = tx.send(res.clone());
        res
    });
    tracked
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(handle);
    rx.await.map_err(|e| SettleError::TaskJoin(e.to_string()))?
}

/// Verifies the archive open as `file` against every manifest that references it. `path` only labels
/// errors and is never opened.
async fn verify_tre_handle_for_all(
    path: &Path,
    mut file: std::fs::File,
    verifications: Vec<(Arc<AssetManifest>, String)>,
    cancel: Arc<AtomicBool>,
    tracked: Arc<Mutex<Vec<JoinHandle<Result<(), SettleError>>>>>,
) -> Result<(), SettleError> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let path_owned = path.to_path_buf();
    run_blocking_verifier(verifications, cancel, tracked, move || {
        file.seek(SeekFrom::Start(0)).map_err(|e| SettleError::Io {
            path: path_owned.clone(),
            message: e.to_string(),
        })?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(|e| SettleError::Io {
            path: path_owned,
            message: e.to_string(),
        })?;
        Ok(bytes)
    })
    .await
}

async fn drain_blocking_verifiers(tracked: &Arc<Mutex<Vec<JoinHandle<Result<(), SettleError>>>>>) {
    let handles: Vec<_> = {
        let mut guard = tracked.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *guard)
    };
    for handle in handles {
        let _ = handle.await;
    }
}

fn current_unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

struct RollbackLeaseGuard {
    cache: AssetCache,
    lease_ids: Mutex<Vec<u64>>,
}

impl RollbackLeaseGuard {
    fn new(cache: AssetCache) -> Self {
        Self {
            cache,
            lease_ids: Mutex::new(Vec::new()),
        }
    }

    fn track(&self, lease_id: u64) {
        // 0 stands for no lease.
        if lease_id != 0 {
            self.lease_ids.lock().unwrap().push(lease_id);
        }
    }

    fn disarm(&self) {
        self.lease_ids.lock().unwrap().clear();
    }

    fn release_all_now(&self) {
        let ids: Vec<u64> = {
            let mut guard = self.lease_ids.lock().unwrap();
            std::mem::take(&mut *guard)
        };
        for id in ids {
            self.cache.release_lease(id);
        }
    }
}

impl Drop for RollbackLeaseGuard {
    fn drop(&mut self) {
        self.release_all_now();
    }
}

async fn abort_and_drain<T: 'static>(join_set: &mut JoinSet<T>) {
    join_set.abort_all();
    while join_set.join_next().await.is_some() {}
}

async fn recv_progress(
    rx: &mut Option<mpsc::UnboundedReceiver<SettleProgress>>,
) -> Option<SettleProgress> {
    match rx.as_mut() {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

fn drain_progress<F: FnMut(SettleProgress)>(
    rx: &mut Option<mpsc::UnboundedReceiver<SettleProgress>>,
    on_progress: &mut F,
    deadline_at: Instant,
) {
    if let Some(rx) = rx.as_mut() {
        while Instant::now() < deadline_at {
            let Ok(snapshot) = rx.try_recv() else {
                break;
            };
            on_progress(snapshot);
        }
    }
}

struct ProgressTracker {
    total_chunks: usize,
    total_bytes: u64,
    completed_chunks: AtomicUsize,
    downloaded_bytes: AtomicU64,
    last_percent: AtomicU64,
    tx: Option<mpsc::UnboundedSender<SettleProgress>>,
}

impl ProgressTracker {
    fn new(
        total_chunks: usize,
        total_bytes: u64,
        tx: Option<mpsc::UnboundedSender<SettleProgress>>,
    ) -> Self {
        Self {
            total_chunks,
            total_bytes,
            completed_chunks: AtomicUsize::new(0),
            downloaded_bytes: AtomicU64::new(0),
            last_percent: AtomicU64::new(u64::MAX),
            tx,
        }
    }

    fn add_bytes(&self, delta: u64) {
        if delta == 0 {
            return;
        }
        self.downloaded_bytes.fetch_add(delta, Ordering::Relaxed);
        self.emit_if_changed(false);
    }

    fn complete_chunk(&self) {
        self.completed_chunks.fetch_add(1, Ordering::Relaxed);
        self.emit_if_changed(false);
    }

    fn emit(&self) {
        self.emit_if_changed(true);
    }

    fn finish(&self) {
        self.downloaded_bytes
            .store(self.total_bytes, Ordering::Relaxed);
        self.completed_chunks
            .store(self.total_chunks, Ordering::Relaxed);
        self.emit_if_changed(true);
    }

    fn emit_if_changed(&self, force: bool) {
        let Some(ref tx) = self.tx else {
            return;
        };
        let completed = self.completed_chunks.load(Ordering::Relaxed);
        let downloaded = self
            .downloaded_bytes
            .load(Ordering::Relaxed)
            .min(self.total_bytes);
        let percent = if self.total_bytes == 0 {
            if self.total_chunks == 0 || completed >= self.total_chunks {
                100
            } else {
                ((completed * 100) / self.total_chunks) as u32
            }
        } else if completed >= self.total_chunks && downloaded >= self.total_bytes {
            100
        } else {
            ((downloaded.saturating_mul(100)) / self.total_bytes).min(99) as u32
        };

        let prev = self.last_percent.swap(percent as u64, Ordering::Relaxed);
        if force || prev != percent as u64 {
            let _ = tx.send(SettleProgress {
                percent,
                completed_chunks: completed,
                total_chunks: self.total_chunks,
                downloaded_bytes: downloaded,
                total_bytes: self.total_bytes,
            });
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::builder::{BundleBuildConfig, BundleBuilder};
    use crate::cache::CacheConfig;
    use crate::manifest::ManifestSigner;

    #[test]
    fn optional_packs_leave_time_to_load_after_a_slow_required_one() {
        let budget = |left| {
            let left = Duration::from_secs(left);
            optional_budget(Duration::from_secs(30), left).as_secs()
        };
        assert_eq!([budget(30), budget(24), budget(20)], [15, 12, 10]);
        assert_eq!([budget(16), budget(10), budget(6), budget(0)], [6, 0, 0, 0]);
    }

    #[tokio::test]
    async fn cache_hit_verification_reads_the_leased_handle_not_the_pathname() {
        let dir = std::env::temp_dir().join(format!(
            "sg-assets-settler-handle-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let config = BundleBuildConfig::new(
            "lowlight.shared.assets.handle.v1",
            "lowlight",
            "https://assets.example/blobs",
            1_766_500_000,
        );
        let mut builder = BundleBuilder::new(config).unwrap();
        builder
            .add_file("texture/handle.dds", vec![7u8; 400])
            .unwrap();
        let built = builder.build(&ManifestSigner::from_seed([3; 32])).unwrap();
        let manifest = Arc::new(built.signed_manifest.manifest.clone());
        let bundle = manifest.bundles[0].clone();
        let bytes = built.chunks[0].bytes.clone();

        let cache = AssetCache::open(CacheConfig::new(&dir)).unwrap();
        cache.put_blob_bytes(&bundle.sha256, &bytes).unwrap();
        let verify = |blob: LeasedBlob| {
            let verifications = vec![(Arc::clone(&manifest), bundle.id.clone())];
            async move {
                verify_tre_handle_for_all(
                    &blob.path,
                    blob.file,
                    verifications,
                    Arc::new(AtomicBool::new(false)),
                    Arc::new(Mutex::new(Vec::new())),
                )
                .await
            }
        };
        let lookup = || {
            cache
                .get_blob_and_lease(&bundle.sha256, None)
                .unwrap()
                .unwrap()
        };

        // Substituting the pathname after the lookup does not change what is verified, and the
        // substitute cannot be pinned as the verified file.
        let leased = lookup();
        let (path, stamp) = (leased.path.clone(), leased.stamp);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, vec![0u8; bytes.len()]).unwrap();
        verify(leased)
            .await
            .expect("verification must read the validated handle");
        assert_eq!(
            cache.acquire_lease_until(BTreeMap::from([(bundle.sha256.clone(), Some(stamp))]), None),
            Err(CacheError::BlobSubstituted { path })
        );

        // A corrupted blob found by the lookup itself is still rejected.
        let err = verify(lookup()).await.unwrap_err();
        assert!(
            matches!(err, SettleError::Tre(TreError::ChunkDigestMismatch { .. })),
            "expected ChunkDigestMismatch, got {err:?}"
        );

        drop(cache);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
