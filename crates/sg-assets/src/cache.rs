//! Content-addressed bounded LRU disk cache with atomic writes, multi-process coordination,
//! and cross-process active `MountLease` pinning.
//!
//! On-disk layout under `root_dir`:
//! - `blobs/<sha256[0..2]>/<sha256>.tre` — verified `.tre` v5 bundle chunks
//! - `manifests/<sha256>.json` — verified signed manifest JSON documents
//! - `tmp/` — staging directory for atomic write + `sync_all()` + rename
//! - `leases/` — cross-process shared-locked lease files pinning active blobs against eviction
//! - `.cache.lock` — shared presence lock held while any client has the cache open; records which
//!   `leases/` directory those clients use
//! - `.cache.mutate.lock` — short-lived reader/writer lock serializing cross-process mutations
//!
//! Every directory above is pinned by a [`DirHandle`] when the cache opens, and all file access
//! goes through those handles, so replacing the root or a subdirectory later can neither redirect
//! a read nor make cleanup delete files outside the cache.
//!
//! Lock order: `.cache.mutate.lock`, then the in-process registry of live caches or a cache's
//! `state` mutex. Neither in-process lock is ever held while waiting for another process, so
//! dropping handles and releasing leases never wait on a sibling.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File, TryLockError};
use std::io::{Read, Seek as _, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest as _, Sha256};

use crate::manifest::{is_sha256_hex, sha256_hex};
use crate::safe_fs::{file_stamp, DirHandle, EntryKind, FileStamp};

/// Default disk cache quota for `.tre` v5 blobs (2 GiB).
pub const DEFAULT_CACHE_QUOTA_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Maximum number of distinct blobs a single [`MountLease`] can pin.
pub const MAX_LEASE_DIGESTS: usize = 65_536;

/// Configuration for [`AssetCache`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheConfig {
    pub root_dir: PathBuf,
    pub quota_bytes: u64,
}

impl CacheConfig {
    /// Creates a cache configuration at `root_dir` with [`DEFAULT_CACHE_QUOTA_BYTES`] (2 GiB).
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            quota_bytes: DEFAULT_CACHE_QUOTA_BYTES,
        }
    }

    /// Sets the maximum total byte size allowed for cached `.tre` blobs.
    pub fn with_quota_bytes(mut self, quota_bytes: u64) -> Self {
        self.quota_bytes = quota_bytes;
        self
    }
}

/// Snapshot of [`AssetCache`] usage and lease statistics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheStats {
    pub blob_count: usize,
    pub blob_bytes: u64,
    pub manifest_count: usize,
    pub manifest_bytes: u64,
    pub pinned_blob_count: usize,
    pub pinned_blob_bytes: u64,
    pub active_leases: usize,
    pub quota_bytes: u64,
}

/// Active mount lease pinning a set of content-addressed blobs against LRU eviction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountLease {
    pub lease_id: u64,
    pub pinned_blobs: Vec<String>,
}

impl MountLease {
    pub fn id(&self) -> u64 {
        self.lease_id
    }

    pub fn pinned_blobs(&self) -> &[String] {
        &self.pinned_blobs
    }
}

/// Temporary staging file inside `<cache_root>/tmp/` created exclusively (`O_CREAT | O_EXCL |
/// O_NOFOLLOW`) that retains its validated open handle and deletes itself on drop unless promoted.
///
/// Retains a handle to its originating [`AssetCache`] so the cache's presence lock and sequence
/// counter stay alive through drop cleanup, preventing filename reuse across cache reopens.
#[derive(Debug)]
pub struct TempCacheFile {
    owner: AssetCache,
    file_name: String,
    path: PathBuf,
    file: Option<File>,
    disarmed: bool,
}

impl TempCacheFile {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Clones the exclusively created open file descriptor for crate-internal streaming and
    /// verification (`AssetSettler`), which drops all clones before `promote_blob_from_temp`.
    pub(crate) fn try_clone_file(&self) -> std::io::Result<File> {
        let file = self
            .file
            .as_ref()
            .ok_or_else(|| std::io::Error::other("staging file handle unavailable"))?;
        file.try_clone()
    }

    /// Writes `buf` completely to the exclusively created staging file without exposing a raw
    /// clonable OS handle.
    pub fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("staging file handle unavailable"))?;
        file.write_all(buf)
    }

    /// Synchronizes the staging file data and metadata to disk.
    pub fn sync_all(&mut self) -> std::io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("staging file handle unavailable"))?;
        file.sync_all()
    }

    pub(crate) fn disarm(&mut self) {
        self.file = None;
        self.disarmed = true;
    }
}

impl Write for TempCacheFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("staging file handle unavailable"))?;
        file.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("staging file handle unavailable"))?;
        file.flush()
    }
}

impl Drop for TempCacheFile {
    fn drop(&mut self) {
        self.file = None;
        if !self.disarmed {
            let _ = self.owner.inner().dirs.tmp.unlink(&[&self.file_name]);
        }
        // `self.owner` is dropped after `Drop::drop` returns, keeping the cache presence lock and
        // `LIVE_CACHES` entry active until this staging file is unlinked.
    }
}

/// Internal unexposed commit inode used only during promotion while `&AssetCache` is borrowed.
struct PrivateCommitFile<'a> {
    tmp_dir: &'a DirHandle,
    file_name: String,
    path: PathBuf,
    file: Option<File>,
    disarmed: bool,
}

impl PrivateCommitFile<'_> {
    fn disarm(&mut self) {
        self.file = None;
        self.disarmed = true;
    }
}

impl Drop for PrivateCommitFile<'_> {
    fn drop(&mut self) {
        self.file = None;
        if !self.disarmed {
            let _ = self.tmp_dir.unlink(&[&self.file_name]);
        }
    }
}

/// Typed errors produced by [`AssetCache`] operations.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CacheError {
    #[error("cache quota_bytes must be greater than zero")]
    InvalidQuota,
    #[error("invalid lowercase 64-char sha256 digest `{0}`")]
    InvalidSha256(String),
    #[error("blob size must be greater than zero")]
    EmptyBlob,
    #[error("blob digest mismatch: expected `{expected}`, computed `{actual}`")]
    DigestMismatch { expected: String, actual: String },
    #[error("staged temp file size {actual} does not match expected {expected} bytes")]
    SizeMismatch { expected: u64, actual: u64 },
    #[error(
        "cache quota exceeded: need {required} bytes, only {available} evictable bytes of {quota} byte quota ({pinned_bytes} bytes pinned by active mount leases)"
    )]
    QuotaExceeded {
        required: u64,
        available: u64,
        quota: u64,
        pinned_bytes: u64,
    },
    #[error("blob `{0}` is not present in cache")]
    BlobNotFound(String),
    #[error("cache path `{}` must not be a symlink", path.display())]
    SymlinkNotAllowed { path: PathBuf },
    #[error("cache lock file `{}` must not have other hard links", path.display())]
    HardLinkNotAllowed { path: PathBuf },
    #[error("staged cache file at `{}` was substituted before promotion", path.display())]
    StagedFileSubstituted { path: PathBuf },
    #[error("cached blob at `{}` was replaced or modified after it was verified", path.display())]
    BlobSubstituted { path: PathBuf },
    #[error("deadline passed while verifying cached blob at `{}`", path.display())]
    VerificationTimeout { path: PathBuf },
    #[error(
        "lease directory `{}` is not confirmed as the one used by other clients of this cache",
        path.display()
    )]
    LeaseDirectoryMismatch { path: PathBuf },
    #[error("staging file `{}` does not belong to this cache root", path.display())]
    ForeignTempFile { path: PathBuf },
    #[error("cache root `{}` is exclusively locked by another process", path.display())]
    CacheLocked { path: PathBuf },
    #[error("timed out waiting for another client to release cache lock `{}`", path.display())]
    LockTimeout { path: PathBuf },
    #[error("mount lease of {digests} blobs exceeds the limit of {max}")]
    LeaseTooLarge { digests: usize, max: usize },
    #[error("cache I/O error at `{}`: {message}", path.display())]
    Io { path: PathBuf, message: String },
}

const PRESENCE_LOCK_FILENAME: &str = ".cache.lock";
/// First word of the record in `.cache.lock`, followed by the identity of `leases/`.
const PRESENCE_RECORD_TAG: &str = "sg-cache-leases.v1";
const MUTATE_LOCK_FILENAME: &str = ".cache.mutate.lock";
const STAGE_FILE_PREFIX: &str = "sg-stage-";
const STAGE_FILE_SUFFIX: &str = ".tmp";
const LEASE_FILE_PREFIX: &str = "sg-lease-";
const LEASE_FILE_SUFFIX: &str = ".lease";
/// Encoded size of one pinned digest: 64 hexadecimal characters and a newline.
const LEASE_LINE_BYTES: usize = 65;
/// Largest lease file the writer can produce and the reader accepts.
const MAX_LEASE_BYTES: usize = MAX_LEASE_DIGESTS * LEASE_LINE_BYTES;
/// Bytes hashed between two checks of a deadline.
const HASH_CHUNK_BYTES: usize = 256 * 1024;
/// Interval between attempts to take a contended lock before a deadline.
const LOCK_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// Pinned handles for the cache root and each of its subdirectories.
#[derive(Debug)]
struct CacheDirs {
    root: DirHandle,
    blobs: DirHandle,
    manifests: DirHandle,
    tmp: DirHandle,
    /// Shared with every [`ActiveLease`] so its file is removed from the directory it was
    /// created in.
    leases: Arc<DirHandle>,
}

impl CacheDirs {
    fn open(root_dir: &Path) -> Result<Self, CacheError> {
        let root = DirHandle::open(root_dir).map_err(|e| map_safe_fs_err(root_dir, e))?;
        let subdir = |name: &str| {
            let path = root_dir.join(name);
            reject_symlink_if_exists(&path)?;
            fs::create_dir_all(&path).map_err(|e| io_err(&path, e))?;
            ensure_real_directory(&path)?;
            root.open_subdir(name)
                .map_err(|e| map_safe_fs_err(&path, e))
        };
        Ok(Self {
            blobs: subdir("blobs")?,
            manifests: subdir("manifests")?,
            tmp: subdir("tmp")?,
            leases: Arc::new(subdir("leases")?),
            root,
        })
    }

    /// Fails if any cache directory was replaced since it was pinned. Pathnames returned to
    /// callers would then no longer name the files checked through the pinned handles, and
    /// sibling clients would no longer see this client's leases.
    fn verify_attached(&self) -> Result<(), CacheError> {
        for dir in [
            &self.root,
            &self.blobs,
            &self.manifests,
            &self.tmp,
            &*self.leases,
        ] {
            dir.verify_attached()
                .map_err(|e| map_safe_fs_err(dir.path(), e))?;
        }
        Ok(())
    }

    fn blob_path(&self, sha256: &str) -> PathBuf {
        self.blobs
            .path()
            .join(&sha256[0..2])
            .join(blob_filename(sha256))
    }

    fn manifest_path(&self, sha256: &str) -> PathBuf {
        self.manifests.path().join(manifest_filename(sha256))
    }

    fn open_blob(&self, sha256: &str) -> std::io::Result<File> {
        self.blobs
            .open_file(&[&sha256[0..2], &blob_filename(sha256)])
    }
}

fn blob_filename(sha256: &str) -> String {
    format!("{sha256}.tre")
}

fn manifest_filename(sha256: &str) -> String {
    format!("{sha256}.json")
}

/// Short-lived cross-process lock guard on `<root>/.cache.mutate.lock`.
///
/// `deadline: None` waits for as long as another client holds the lock.
struct MutationGuard {
    file: File,
}

impl MutationGuard {
    fn exclusive_until(root: &DirHandle, deadline: Option<Instant>) -> Result<Self, CacheError> {
        Self::acquire(root, deadline, File::lock, File::try_lock)
    }

    fn shared_until(root: &DirHandle, deadline: Option<Instant>) -> Result<Self, CacheError> {
        Self::acquire(root, deadline, File::lock_shared, File::try_lock_shared)
    }

    fn acquire(
        root: &DirHandle,
        deadline: Option<Instant>,
        lock: fn(&File) -> std::io::Result<()>,
        try_lock: fn(&File) -> Result<(), TryLockError>,
    ) -> Result<Self, CacheError> {
        let path = root.path().join(MUTATE_LOCK_FILENAME);
        let file = root
            .open_lock_file(MUTATE_LOCK_FILENAME)
            .map_err(|e| map_safe_fs_err(&path, e))?;
        let Some(deadline) = deadline else {
            lock(&file).map_err(|e| io_err(&path, e))?;
            return Ok(Self { file });
        };
        loop {
            match try_lock(&file) {
                Ok(()) => return Ok(Self { file }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(err)) => return Err(io_err(&path, err)),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(CacheError::LockTimeout { path });
            }
            std::thread::sleep(LOCK_POLL_INTERVAL.min(remaining));
        }
    }
}

impl Drop for MutationGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

#[derive(Clone, Debug)]
struct CachedEntry {
    path: PathBuf,
    size_bytes: u64,
    last_access_seq: u64,
}

/// Lease file owned by this process. Dropping it unlocks and unlinks the file.
///
/// Removal needs no `.cache.mutate.lock`: the name is unique to this lease, and a sibling that
/// scans at the same moment sees either a live lease or none. Releasing a lease therefore never
/// waits for, or fails because of, another process.
#[derive(Debug)]
struct ActiveLease {
    leases_dir: Arc<DirHandle>,
    file_name: String,
    blobs: Vec<String>,
    /// Shared OS lock held on `<leases_dir>/<file_name>` for the lifetime of this lease.
    /// Other processes probe liveness via non-blocking `try_lock()` (exclusive), which fails with
    /// `WouldBlock` while this handle is open and succeeds if this process releases or crashes.
    file: Option<File>,
}

impl Drop for ActiveLease {
    fn drop(&mut self) {
        let Some(file) = self.file.take() else {
            return;
        };
        match self.leases_dir.unlink_open_file(&self.file_name, file) {
            Ok(()) => {}
            // Already reaped by a sibling.
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(
                path = %self.leases_dir.path().join(&self.file_name).display(),
                error = %err,
                "released mount lease but left its file in place"
            ),
        }
    }
}

#[derive(Debug)]
struct CacheState {
    blobs: HashMap<String, CachedEntry>,
    blob_bytes: u64,
    manifests: HashMap<String, CachedEntry>,
    manifest_bytes: u64,
    pinned_counts: HashMap<String, usize>,
    active_leases: HashMap<u64, ActiveLease>,
    next_access_seq: u64,
    next_lease_id: u64,
}

impl CacheState {
    fn new() -> Self {
        Self {
            blobs: HashMap::new(),
            blob_bytes: 0,
            manifests: HashMap::new(),
            manifest_bytes: 0,
            pinned_counts: HashMap::new(),
            active_leases: HashMap::new(),
            next_access_seq: 1,
            next_lease_id: 1,
        }
    }

    fn next_seq(&mut self) -> u64 {
        let seq = self.next_access_seq;
        self.next_access_seq = self.next_access_seq.saturating_add(1);
        seq
    }

    fn record_blob_hit(&mut self, sha256: &str, path: PathBuf, size_bytes: u64) -> PathBuf {
        let seq = self.next_seq();
        if let Some(entry) = self.blobs.get_mut(sha256) {
            let old_size = entry.size_bytes;
            entry.size_bytes = size_bytes;
            entry.last_access_seq = seq;
            let ret_path = entry.path.clone();
            if old_size != size_bytes {
                self.blob_bytes = self
                    .blob_bytes
                    .saturating_sub(old_size)
                    .saturating_add(size_bytes);
            }
            return ret_path;
        }
        self.blobs.insert(
            sha256.to_owned(),
            CachedEntry {
                path: path.clone(),
                size_bytes,
                last_access_seq: seq,
            },
        );
        self.blob_bytes = self.blob_bytes.saturating_add(size_bytes);
        path
    }

    fn record_manifest_hit(&mut self, key_sha256: &str, path: PathBuf, size_bytes: u64) {
        let seq = self.next_seq();
        if let Some(entry) = self.manifests.get_mut(key_sha256) {
            let old_size = entry.size_bytes;
            entry.size_bytes = size_bytes;
            entry.last_access_seq = seq;
            if old_size != size_bytes {
                self.manifest_bytes = self
                    .manifest_bytes
                    .saturating_sub(old_size)
                    .saturating_add(size_bytes);
            }
            return;
        }
        self.manifests.insert(
            key_sha256.to_owned(),
            CachedEntry {
                path,
                size_bytes,
                last_access_seq: seq,
            },
        );
        self.manifest_bytes = self.manifest_bytes.saturating_add(size_bytes);
    }

    fn is_pinned_with(&self, sha256: &str, external: &CrossProcessLeases) -> bool {
        external.uncertain
            || self.pinned_counts.get(sha256).copied().unwrap_or(0) > 0
            || external.pinned_blobs.contains(sha256)
    }

    /// Blob bytes that eviction must not touch.
    fn unevictable_blob_bytes(&self, external: &CrossProcessLeases) -> u64 {
        if external.uncertain {
            self.blob_bytes
        } else {
            self.pinned_stats_with(&external.pinned_blobs).1
        }
    }

    fn forget_blob(&mut self, sha256: &str) {
        if let Some(stale) = self.blobs.remove(sha256) {
            self.blob_bytes = self.blob_bytes.saturating_sub(stale.size_bytes);
        }
    }

    fn total_bytes(&self) -> u64 {
        self.blob_bytes.saturating_add(self.manifest_bytes)
    }

    fn pinned_stats_with(&self, external_pinned: &HashSet<String>) -> (usize, u64) {
        let mut count = 0usize;
        let mut bytes = 0u64;
        for (sha256, &refs) in &self.pinned_counts {
            if refs > 0 {
                count += 1;
                if let Some(entry) = self.blobs.get(sha256) {
                    bytes = bytes.saturating_add(entry.size_bytes);
                }
            }
        }
        for sha256 in external_pinned {
            if self.pinned_counts.get(sha256).copied().unwrap_or(0) == 0 {
                count += 1;
                if let Some(entry) = self.blobs.get(sha256) {
                    bytes = bytes.saturating_add(entry.size_bytes);
                }
            }
        }
        (count, bytes)
    }

    fn local_lease_filenames(&self) -> HashSet<String> {
        self.active_leases
            .values()
            .map(|lease| lease.file_name.clone())
            .collect()
    }
}

#[derive(Default)]
struct CrossProcessLeases {
    pinned_blobs: HashSet<String>,
    active_lease_count: usize,
    /// Set when some lease could not be read completely, so any blob may be pinned by it. Eviction
    /// must then treat every blob as pinned.
    uncertain: bool,
}

/// Cached blob opened and pinned in one critical section by [`AssetCache::get_blob_and_lease`].
#[derive(Debug)]
pub(crate) struct LeasedBlob {
    pub(crate) path: PathBuf,
    /// Handle opened through the pinned `blobs/` directory. Verify contents through this handle,
    /// never by reopening `path`.
    pub(crate) file: File,
    /// Identity and size of `file`.
    pub(crate) stamp: FileStamp,
    pub(crate) lease: MountLease,
}

#[derive(Debug)]
struct CacheInner {
    canonical_root: PathBuf,
    dirs: CacheDirs,
    quota_bytes: u64,
    instance_id: u64,
    temp_seq: AtomicU64,
    state: Mutex<CacheState>,
    /// Shared OS presence lock on `.cache.lock` held for the lifetime of this cache root instance.
    /// Allows multiple game clients to open the same cache directory concurrently while blocking
    /// external exclusive locks and coordinating sole-opener orphan temp cleanup.
    _presence_lock: File,
}

impl CacheInner {
    fn lock_exclusive(&self, deadline: Option<Instant>) -> Result<MutationGuard, CacheError> {
        let guard = MutationGuard::exclusive_until(&self.dirs.root, deadline)?;
        self.dirs.verify_attached()?;
        Ok(guard)
    }

    fn lock_shared(&self, deadline: Option<Instant>) -> Result<MutationGuard, CacheError> {
        let guard = MutationGuard::shared_until(&self.dirs.root, deadline)?;
        self.dirs.verify_attached()?;
        Ok(guard)
    }
}

static LIVE_CACHES: OnceLock<Mutex<HashMap<PathBuf, Weak<CacheInner>>>> = OnceLock::new();
static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

fn live_caches() -> &'static Mutex<HashMap<PathBuf, Weak<CacheInner>>> {
    LIVE_CACHES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn live_cache(
    registry: &HashMap<PathBuf, Weak<CacheInner>>,
    canonical_root: &Path,
) -> Option<AssetCache> {
    let inner = registry.get(canonical_root).and_then(Weak::upgrade)?;
    Some(AssetCache { inner: Some(inner) })
}

fn next_instance_id() -> u64 {
    NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)
}

/// Thread-safe, cloneable handle to a bounded LRU content-addressed disk cache.
///
/// Multiple calls to [`AssetCache::open`] targeting the same canonical root directory in the same
/// process share one coordinated [`CacheInner`] (one presence lock, one staging sequence, and one
/// authoritative local `MountLease` table). Separate OS processes targeting the same root
/// coordinate via a shared presence lock (`.cache.lock`), short-lived mutation locks
/// (`.cache.mutate.lock`), and shared-locked per-lease files in `leases/` so multiple simultaneous
/// clients share cached blobs and respect each other's active `MountLease` pins.
#[derive(Clone, Debug)]
pub struct AssetCache {
    inner: Option<Arc<CacheInner>>,
}

impl Drop for AssetCache {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.take() {
            // Serialize final drop of `CacheInner` (and release of `_presence_lock`) with
            // `AssetCache::open` so a concurrent opener in this process observes clean teardown.
            let mut registry = live_caches().lock().unwrap_or_else(|e| e.into_inner());
            let key = inner.canonical_root.clone();
            drop(inner);
            if registry
                .get(&key)
                .is_some_and(|weak| weak.strong_count() == 0)
            {
                registry.remove(&key);
            }
        }
    }
}

impl AssetCache {
    fn inner(&self) -> &CacheInner {
        self.inner.as_ref().expect("AssetCache is live until Drop")
    }

    /// Opens or initializes an [`AssetCache`] at `config.root_dir`.
    ///
    /// Multiple processes may safely open the same `root_dir` concurrently: each holds a shared
    /// presence lock on `.cache.lock` and serializes mutations with `.cache.mutate.lock`. When
    /// this process is the sole live opener, orphaned staging files in `tmp/` from prior crashes
    /// are cleaned up automatically. Fails with [`CacheError::CacheLocked`] only if an external
    /// holder maintains an exclusive lock on `.cache.lock`, and with
    /// [`CacheError::LeaseDirectoryMismatch`] if `leases/` was replaced while another client has
    /// the cache open, because neither client could then see the other's pins.
    pub fn open(config: CacheConfig) -> Result<Self, CacheError> {
        if config.quota_bytes == 0 {
            return Err(CacheError::InvalidQuota);
        }

        reject_symlink_if_exists(&config.root_dir)?;
        fs::create_dir_all(&config.root_dir).map_err(|e| io_err(&config.root_dir, e))?;
        ensure_real_directory(&config.root_dir)?;
        let canonical_root =
            fs::canonicalize(&config.root_dir).map_err(|e| io_err(&config.root_dir, e))?;

        if let Some(existing) = live_cache(
            &live_caches().lock().unwrap_or_else(|e| e.into_inner()),
            &canonical_root,
        ) {
            return Ok(existing);
        }

        let dirs = CacheDirs::open(&config.root_dir)?;
        // Wait for siblings before taking the registry lock, which every handle drop needs.
        let _mutate_guard = MutationGuard::exclusive_until(&dirs.root, None)?;
        let mut registry = live_caches().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = live_cache(&registry, &canonical_root) {
            return Ok(existing);
        }

        // The directories were pinned before the mutation lock was held.
        dirs.verify_attached()?;
        let presence_lock = acquire_presence_lock(&dirs)?;
        let mut state = CacheState::new();
        // Reap any stale lease files left behind by crashed processes and index cached files. A
        // lease that cannot be read only restricts eviction, which scans again, never startup.
        scan_external_active_leases(&dirs.leases, &state)?;
        sync_state_from_disk(&dirs, &mut state)?;

        let inner = Arc::new(CacheInner {
            canonical_root: canonical_root.clone(),
            dirs,
            quota_bytes: config.quota_bytes,
            instance_id: next_instance_id(),
            temp_seq: AtomicU64::new(1),
            state: Mutex::new(state),
            _presence_lock: presence_lock,
        });
        registry.insert(canonical_root, Arc::downgrade(&inner));

        Ok(Self { inner: Some(inner) })
    }

    pub fn root_dir(&self) -> &Path {
        self.inner().dirs.root.path()
    }

    pub fn quota_bytes(&self) -> u64 {
        self.inner().quota_bytes
    }

    /// Computes the canonical on-disk path `<root>/blobs/<sha256[0..2]>/<sha256>.tre`.
    pub fn blob_path(&self, sha256: &str) -> Result<PathBuf, CacheError> {
        validate_sha256(sha256)?;
        Ok(self.inner().dirs.blob_path(sha256))
    }

    /// Computes the canonical on-disk path `<root>/manifests/<sha256>.json`.
    pub fn manifest_path(&self, sha256: &str) -> Result<PathBuf, CacheError> {
        validate_sha256(sha256)?;
        Ok(self.inner().dirs.manifest_path(sha256))
    }

    /// Allocates a unique staging path inside `<root>/tmp/` via exclusive `O_NOFOLLOW` creation
    /// that auto-deletes on drop unless promoted via [`Self::promote_blob_from_temp`].
    pub fn create_temp_file(&self) -> Result<TempCacheFile, CacheError> {
        let seq = self.inner().temp_seq.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = format!("{STAGE_FILE_PREFIX}{pid}-{seq}{STAGE_FILE_SUFFIX}");
        let tmp_dir = &self.inner().dirs.tmp;
        let path = tmp_dir.path().join(&file_name);
        let file = tmp_dir
            .create_exclusive(&file_name)
            .map_err(|err| map_safe_fs_err(&path, err))?;
        Ok(TempCacheFile {
            owner: self.clone(),
            file_name,
            path,
            file: Some(file),
            disarmed: false,
        })
    }

    /// Creates an unexposed, distinct private commit inode (`0000` on Unix, `FILE_SHARE_READ`
    /// only on Windows) inside `<root>/tmp/` used exclusively during promotion so no handle
    /// retained to a caller-visible staging inode can ever mutate a promoted cache blob.
    fn create_private_commit_file(&self) -> Result<PrivateCommitFile<'_>, CacheError> {
        let seq = self.inner().temp_seq.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let file_name = format!("{STAGE_FILE_PREFIX}{pid}-{seq}{STAGE_FILE_SUFFIX}");
        let tmp_dir = &self.inner().dirs.tmp;
        let path = tmp_dir.path().join(&file_name);
        let file = tmp_dir
            .create_private(&file_name)
            .map_err(|err| map_safe_fs_err(&path, err))?;
        Ok(PrivateCommitFile {
            tmp_dir,
            file_name,
            path,
            file: Some(file),
            disarmed: false,
        })
    }

    /// Returns `true` if `sha256` is currently present on disk without updating LRU.
    pub fn contains_blob(&self, sha256: &str) -> bool {
        if !is_sha256_hex(sha256) {
            return false;
        }
        let Ok(_read_guard) = self.inner().lock_shared(None) else {
            return false;
        };
        self.inner().dirs.open_blob(sha256).is_ok()
    }

    /// Looks up a cached `.tre` blob by `sha256`, advancing its LRU recency on hit.
    pub fn get_blob(&self, sha256: &str) -> Option<PathBuf> {
        if !is_sha256_hex(sha256) {
            return None;
        }
        let on_disk_size = {
            let _read_guard = self.inner().lock_shared(None).ok()?;
            match self.inner().dirs.open_blob(sha256) {
                Ok(file) => file.metadata().ok().map(|meta| meta.len()),
                Err(_) => None,
            }
        };

        let mut state = self.inner().state.lock().unwrap();
        let Some(size_bytes) = on_disk_size else {
            state.forget_blob(sha256);
            return None;
        };
        let path = self.inner().dirs.blob_path(sha256);
        Some(state.record_blob_hit(sha256, path, size_bytes))
    }

    /// Atomically looks up a cached `.tre` blob and acquires a cross-process [`MountLease`] on it
    /// inside a single mutation critical section so no sibling process can evict it between lookup
    /// and pinning. Contents are not verified here; the returned handle is for doing so.
    ///
    /// Fails with [`CacheError::LockTimeout`] if a sibling holds the mutation lock past `deadline`.
    pub(crate) fn get_blob_and_lease(
        &self,
        sha256: &str,
        deadline: Option<Instant>,
    ) -> Result<Option<LeasedBlob>, CacheError> {
        validate_sha256(sha256)?;
        let inner = self.inner();
        let path = inner.dirs.blob_path(sha256);
        let _mutate_guard = inner.lock_exclusive(deadline)?;
        let mut state = inner.state.lock().unwrap();

        let file = match inner.dirs.open_blob(sha256) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                state.forget_blob(sha256);
                return Ok(None);
            }
            Err(err) => return Err(map_safe_fs_err(&path, err)),
        };

        let stamp = file_stamp(&file).map_err(|e| io_err(&path, e))?;
        let lease = acquire_lease_locked(
            &mut state,
            &inner.dirs,
            inner.instance_id,
            BTreeMap::from([(sha256.to_owned(), Some(stamp))]),
        )?;
        Ok(Some(LeasedBlob {
            path,
            file,
            stamp,
            lease,
        }))
    }

    /// Atomically writes `bytes` to a temp file, verifies `sha256`, calls `sync_all()`, and
    /// promotes it into `<root>/blobs/<hh>/<sha256>.tre`, enforcing quota via LRU eviction of
    /// unpinned blobs.
    pub fn put_blob_bytes(&self, sha256: &str, bytes: &[u8]) -> Result<PathBuf, CacheError> {
        validate_sha256(sha256)?;
        if bytes.is_empty() {
            return Err(CacheError::EmptyBlob);
        }
        let actual = sha256_hex(bytes);
        if actual != sha256 {
            return Err(CacheError::DigestMismatch {
                expected: sha256.to_owned(),
                actual,
            });
        }

        let mut temp = self.create_temp_file()?;
        let temp_path = temp.path().to_path_buf();
        temp.write_all(bytes).map_err(|e| io_err(&temp_path, e))?;
        temp.sync_all().map_err(|e| io_err(&temp_path, e))?;

        self.promote_blob_from_temp(temp, sha256, bytes.len() as u64)
    }

    /// Atomically promotes a pre-verified staged temp file into `<root>/blobs/<hh>/<sha256>.tre`
    /// after calling `sync_all()` and enforcing the disk quota via LRU eviction of unpinned blobs.
    ///
    /// If the quota cannot be satisfied without evicting blobs held by active [`MountLease`]s
    /// (in this process or any sibling process sharing `root_dir`), returns
    /// [`CacheError::QuotaExceeded`] without evicting any blobs or polluting the cache. Only an
    /// unpinned copy of `sha256` itself that failed verification is removed in that case.
    pub fn promote_blob_from_temp(
        &self,
        temp: TempCacheFile,
        sha256: &str,
        expected_size_bytes: u64,
    ) -> Result<PathBuf, CacheError> {
        let (path, _, _) =
            self.promote_blob_from_temp_inner(temp, sha256, expected_size_bytes, false, None)?;
        Ok(path)
    }

    /// Atomically promotes a verified staged temp file and pins it with a cross-process
    /// [`MountLease`] before releasing the mutation lock so no sibling process can evict it before
    /// the caller mounts it. The returned stamp identifies the verified cached file.
    ///
    /// Fails with [`CacheError::LockTimeout`] if a sibling holds the mutation lock past `deadline`.
    pub(crate) fn promote_blob_from_temp_and_lease(
        &self,
        temp: TempCacheFile,
        sha256: &str,
        expected_size_bytes: u64,
        deadline: Option<Instant>,
    ) -> Result<(PathBuf, FileStamp, MountLease), CacheError> {
        let (path, stamp, lease) =
            self.promote_blob_from_temp_inner(temp, sha256, expected_size_bytes, true, deadline)?;
        Ok((path, stamp, lease.expect("lease requested")))
    }

    fn promote_blob_from_temp_inner(
        &self,
        mut temp: TempCacheFile,
        sha256: &str,
        expected_size_bytes: u64,
        acquire_pin: bool,
        deadline: Option<Instant>,
    ) -> Result<(PathBuf, FileStamp, Option<MountLease>), CacheError> {
        if !std::ptr::eq(self.inner(), temp.owner.inner()) {
            return Err(CacheError::ForeignTempFile {
                path: temp.path().to_path_buf(),
            });
        }
        validate_sha256(sha256)?;
        if expected_size_bytes == 0 {
            return Err(CacheError::EmptyBlob);
        }

        // Verify staged size, permissions, identity, and exact digest directly from the validated
        // open handle (never reopening by pathname), then copy the verified bytes into a brand-new
        // unexposed inode so any writable handle retained on `temp.path()` cannot mutate the
        // promoted blob.
        let staged_path = temp.path().to_path_buf();
        let staged_handle = temp
            .file
            .as_mut()
            .ok_or_else(|| io_err(&staged_path, std::io::Error::other("missing staging fd")))?;
        let meta = staged_handle
            .metadata()
            .map_err(|e| io_err(&staged_path, e))?;
        if meta.len() != expected_size_bytes {
            return Err(CacheError::SizeMismatch {
                expected: expected_size_bytes,
                actual: meta.len(),
            });
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // Staging files are created with mode `0400` (zero write bits). If write bits were
            // added before promotion, an external handle may have been opened for writing.
            if (meta.permissions().mode() & 0o222) != 0 {
                return Err(CacheError::StagedFileSubstituted { path: staged_path });
            }
        }
        staged_handle
            .sync_all()
            .map_err(|e| io_err(&staged_path, e))?;
        #[cfg(unix)]
        let expected_id =
            crate::safe_fs::file_identity(staged_handle).map_err(|e| io_err(&staged_path, e))?;
        #[cfg(unix)]
        {
            let tmp_dir = &self.inner().dirs.tmp;
            if tmp_dir.entry_identity(&temp.file_name).ok() != Some(expected_id) {
                return Err(CacheError::StagedFileSubstituted { path: staged_path });
            }
        }

        staged_handle
            .seek(SeekFrom::Start(0))
            .map_err(|e| io_err(&staged_path, e))?;
        let mut verified_bytes =
            Vec::with_capacity(usize::try_from(expected_size_bytes).unwrap_or(0));
        staged_handle
            .take(expected_size_bytes.saturating_add(1))
            .read_to_end(&mut verified_bytes)
            .map_err(|e| io_err(&staged_path, e))?;
        if verified_bytes.len() as u64 != expected_size_bytes
            || sha256_hex(&verified_bytes) != sha256
        {
            return Err(CacheError::StagedFileSubstituted { path: staged_path });
        }

        let inner = self.inner();
        let dirs = &inner.dirs;
        let dest_path = dirs.blob_path(sha256);
        let filename = blob_filename(sha256);
        let dest_components = [&sha256[0..2], filename.as_str()];

        let _mutate_guard = inner.lock_exclusive(deadline)?;
        let mut state = inner.state.lock().unwrap();

        // Fast path: check disk directly under the mutation lock so a blob already promoted by a
        // sibling process is reused without overwriting an open/mounted `.tre` file. Only a file
        // whose full digest matches, read through the validated handle, is reused; anything else
        // is replaced below.
        let reusable = match dirs.open_blob(sha256) {
            Ok(mut existing) => verified_stamp(&mut existing, expected_size_bytes, sha256)
                .unwrap_or_else(|err| {
                    tracing::warn!(path = %dest_path.display(), error = %err, "replacing unreadable cached blob");
                    None
                }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) if crate::safe_fs::is_symlink_error(&err) => {
                return Err(CacheError::SymlinkNotAllowed { path: dest_path });
            }
            Err(err) => {
                tracing::warn!(path = %dest_path.display(), error = %err, "replacing unreadable cached blob");
                None
            }
        };

        if let Some(stamp) = reusable {
            let dest_path = state.record_blob_hit(sha256, dest_path, expected_size_bytes);
            let lease = if acquire_pin {
                Some(acquire_lease_locked(
                    &mut state,
                    dirs,
                    inner.instance_id,
                    BTreeMap::from([(sha256.to_owned(), Some(stamp))]),
                )?)
            } else {
                None
            };
            return Ok((dest_path, stamp, lease));
        }

        // Refresh on-disk occupancy and active cross-process leases before quota enforcement.
        sync_state_from_disk(dirs, &mut state)?;
        let cross_leases = scan_external_active_leases(&dirs.leases, &state)?;
        if let Err(err) = ensure_quota_capacity(
            &mut state,
            &cross_leases,
            dirs,
            inner.quota_bytes,
            CacheKey::Blob(sha256),
            expected_size_bytes,
        ) {
            // A stored copy that failed verification is of no use to anyone, so it does not get to
            // keep its space when its replacement cannot be stored.
            if !state.is_pinned_with(sha256, &cross_leases) {
                let CacheState {
                    blobs, blob_bytes, ..
                } = &mut *state;
                if let Err(cleanup) =
                    remove_cached_entry(blobs, blob_bytes, sha256, &dirs.blobs, &dest_components)
                {
                    tracing::warn!(error = %cleanup, "left an unusable cached blob in place");
                }
            }
            return Err(err);
        }

        // Write verified bytes into a brand-new, unexposed commit inode (`0000` on Unix) so even
        // a retained writable fd pointing at `temp` stays isolated on the unlinked staging inode.
        let mut commit_temp = self.create_private_commit_file()?;
        let commit_path = commit_temp.path.clone();
        {
            let commit_handle = commit_temp
                .file
                .as_mut()
                .ok_or_else(|| io_err(&commit_path, std::io::Error::other("missing commit fd")))?;
            commit_handle
                .write_all(&verified_bytes)
                .map_err(|e| io_err(&commit_path, e))?;
            commit_handle
                .sync_all()
                .map_err(|e| io_err(&commit_path, e))?;
        }
        let commit_handle = commit_temp
            .file
            .as_ref()
            .ok_or_else(|| io_err(&commit_path, std::io::Error::other("missing commit fd")))?;
        #[cfg(unix)]
        let commit_id =
            crate::safe_fs::file_identity(commit_handle).map_err(|e| io_err(&commit_path, e))?;

        // Mark read-only (`0444`) before promotion on Unix; propagate any failure before rename so
        // armed `commit_temp` unlinks the `0000` inode instead of publishing an unreadable blob.
        crate::safe_fs::set_file_readonly(commit_handle).map_err(|e| io_err(&commit_path, e))?;
        #[cfg(not(unix))]
        {
            // Windows does not allow renaming an open file handle without FILE_SHARE_DELETE.
            commit_temp.file = None;
        }
        dirs.tmp
            .rename_into(&commit_temp.file_name, &dirs.blobs, &dest_components, true)
            .map_err(|e| map_safe_fs_err(&dest_path, e))?;
        commit_temp.disarm();

        // Confirm the promoted destination is the exact fresh commit inode and verified content.
        let mut promoted = dirs
            .open_blob(sha256)
            .map_err(|e| map_safe_fs_err(&dest_path, e))?;
        #[cfg(unix)]
        let same_inode = crate::safe_fs::file_identity(&promoted)
            .map_err(|e| io_err(&dest_path, e))?
            == commit_id;
        #[cfg(not(unix))]
        let same_inode = true;
        let verified = if same_inode {
            verified_stamp(&mut promoted, expected_size_bytes, sha256)
                .map_err(|e| io_err(&dest_path, e))?
        } else {
            None
        };
        // Explicitly close the promoted handle BEFORE any mismatch cleanup (required on Windows
        // where `SHARE_NO_DELETE` blocks deletion while open).
        drop(promoted);
        let Some(stamp) = verified else {
            let _ = dirs.blobs.unlink(&dest_components);
            return Err(CacheError::StagedFileSubstituted { path: dest_path });
        };

        let seq = state.next_seq();
        if let Some(prev) = state.blobs.insert(
            sha256.to_owned(),
            CachedEntry {
                path: dest_path.clone(),
                size_bytes: expected_size_bytes,
                last_access_seq: seq,
            },
        ) {
            state.blob_bytes = state.blob_bytes.saturating_sub(prev.size_bytes);
        }
        state.blob_bytes = state.blob_bytes.saturating_add(expected_size_bytes);

        let lease = if acquire_pin {
            Some(acquire_lease_locked(
                &mut state,
                dirs,
                inner.instance_id,
                BTreeMap::from([(sha256.to_owned(), Some(stamp))]),
            )?)
        } else {
            None
        };

        // `temp` remains armed so dropping it unlinks the staging inode.
        Ok((dest_path, stamp, lease))
    }

    /// Atomically pins all `blob_sha256s` under a new cross-process [`MountLease`].
    ///
    /// Pinned blobs are never evicted by LRU (by this process or any sibling process sharing
    /// `root_dir`) until [`Self::release_lease`] is called for every lease referencing them or
    /// the owning process terminates. More than [`MAX_LEASE_DIGESTS`] distinct blobs are refused
    /// with [`CacheError::LeaseTooLarge`].
    pub fn acquire_lease(&self, blob_sha256s: &[String]) -> Result<MountLease, CacheError> {
        let blobs = blob_sha256s.iter().map(|sha| (sha.clone(), None)).collect();
        self.acquire_lease_until(blobs, None)
    }

    /// [`Self::acquire_lease`] that fails with [`CacheError::LockTimeout`] if a sibling holds the
    /// mutation lock past `deadline`.
    ///
    /// A blob given with the stamp of the file that was verified is pinned only if it passes
    /// [`Self::verify_blobs`]. That runs before the mutation lock is taken, so hashing a large set
    /// does not stall siblings; under the lock the blob must still be the same file.
    pub(crate) fn acquire_lease_until(
        &self,
        blobs: BTreeMap<String, Option<FileStamp>>,
        deadline: Option<Instant>,
    ) -> Result<MountLease, CacheError> {
        for digest in blobs.keys() {
            validate_sha256(digest)?;
        }
        check_lease_size(blobs.len())?;
        self.verify_blobs(&blobs, deadline)?;

        let inner = self.inner();
        let _mutate_guard = inner.lock_exclusive(deadline)?;
        let mut state = inner.state.lock().unwrap();
        acquire_lease_locked(&mut state, &inner.dirs, inner.instance_id, blobs)
    }

    /// Fails with [`CacheError::BlobSubstituted`] unless every blob given with a stamp is still that
    /// file, and its contents, read through the open handle, still have the digest that names it.
    /// Contents are hashed every time, because no file metadata proves them unchanged.
    ///
    /// Fails with [`CacheError::VerificationTimeout`] once `deadline` passes. Takes no lock; callers
    /// that need the blobs to stay in the cache must hold a lease on them.
    pub(crate) fn verify_blobs(
        &self,
        blobs: &BTreeMap<String, Option<FileStamp>>,
        deadline: Option<Instant>,
    ) -> Result<(), CacheError> {
        let dirs = &self.inner().dirs;
        dirs.verify_attached()?;
        for (digest, stamp) in blobs {
            let Some(stamp) = stamp else {
                continue;
            };
            let path = dirs.blob_path(digest);
            let mut file = match dirs.open_blob(digest) {
                Ok(file) => file,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    return Err(CacheError::BlobNotFound(digest.clone()));
                }
                Err(err) => return Err(map_safe_fs_err(&path, err)),
            };
            if file_stamp(&file).map_err(|e| io_err(&path, e))? != *stamp {
                return Err(CacheError::BlobSubstituted { path });
            }
            match file_matches(&mut file, stamp.len, digest, deadline) {
                Ok(Some(true)) => {}
                Ok(Some(false)) => return Err(CacheError::BlobSubstituted { path }),
                Ok(None) => return Err(CacheError::VerificationTimeout { path }),
                Err(err) => return Err(io_err(&path, err)),
            }
        }
        Ok(())
    }

    /// Releases a previously acquired mount lease, unlocking and deleting its cross-process lease
    /// file and decrementing local pin counts on its blobs. Never waits for another process.
    ///
    /// Returns `true` if `lease_id` was active and released, or `false` if unknown/already released.
    pub fn release_lease(&self, lease_id: u64) -> bool {
        if lease_id == 0 {
            return false;
        }
        let mut state = self.inner().state.lock().unwrap();
        let Some(lease) = state.active_leases.remove(&lease_id) else {
            return false;
        };
        for digest in &lease.blobs {
            if let Some(count) = state.pinned_counts.get_mut(digest) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    state.pinned_counts.remove(digest);
                }
            }
        }
        // Unlinks while `state` is held, so this process never scans its own lease as a sibling's.
        drop(lease);
        true
    }

    /// Atomically stores a verified manifest document under `<root>/manifests/<sha256>.json`.
    pub fn put_manifest(&self, key_sha256: &str, json_bytes: &[u8]) -> Result<PathBuf, CacheError> {
        self.put_manifest_until(key_sha256, json_bytes, None)
    }

    /// [`Self::put_manifest`] that fails with [`CacheError::LockTimeout`] if a sibling holds the
    /// mutation lock past `deadline`.
    pub(crate) fn put_manifest_until(
        &self,
        key_sha256: &str,
        json_bytes: &[u8],
        deadline: Option<Instant>,
    ) -> Result<PathBuf, CacheError> {
        validate_sha256(key_sha256)?;
        let dest_path = self.manifest_path(key_sha256)?;
        let mut temp = self.create_temp_file()?;
        let temp_path = temp.path().to_path_buf();
        temp.write_all(json_bytes)
            .map_err(|e| io_err(&temp_path, e))?;
        temp.sync_all().map_err(|e| io_err(&temp_path, e))?;

        let inner = self.inner();
        let dirs = &inner.dirs;
        let _mutate_guard = inner.lock_exclusive(deadline)?;
        let mut state = inner.state.lock().unwrap();
        sync_state_from_disk(dirs, &mut state)?;
        let cross_leases = scan_external_active_leases(&dirs.leases, &state)?;

        let size = json_bytes.len() as u64;
        ensure_quota_capacity(
            &mut state,
            &cross_leases,
            dirs,
            inner.quota_bytes,
            CacheKey::Manifest(key_sha256),
            size,
        )?;

        temp.file = None;
        dirs.tmp
            .rename_into(
                &temp.file_name,
                &dirs.manifests,
                &[&manifest_filename(key_sha256)],
                false,
            )
            .map_err(|e| map_safe_fs_err(&dest_path, e))?;
        temp.disarm();

        let seq = state.next_seq();
        if let Some(prev) = state.manifests.insert(
            key_sha256.to_owned(),
            CachedEntry {
                path: dest_path.clone(),
                size_bytes: size,
                last_access_seq: seq,
            },
        ) {
            state.manifest_bytes = state.manifest_bytes.saturating_sub(prev.size_bytes);
        }
        state.manifest_bytes = state.manifest_bytes.saturating_add(size);
        Ok(dest_path)
    }

    /// Reads a cached manifest document from `<root>/manifests/<sha256>.json` if present, using
    /// nonblocking no-follow open so symlinks or FIFOs can never block or escape.
    pub fn get_manifest(&self, key_sha256: &str) -> Result<Option<Vec<u8>>, CacheError> {
        self.get_manifest_until(key_sha256, None)
    }

    /// [`Self::get_manifest`] that fails with [`CacheError::LockTimeout`] if a sibling holds the
    /// mutation lock past `deadline`.
    pub(crate) fn get_manifest_until(
        &self,
        key_sha256: &str,
        deadline: Option<Instant>,
    ) -> Result<Option<Vec<u8>>, CacheError> {
        validate_sha256(key_sha256)?;
        let path = self.manifest_path(key_sha256)?;
        let bytes = {
            let _read_guard = self.inner().lock_shared(deadline)?;
            let manifests_dir = &self.inner().dirs.manifests;
            match manifests_dir.open_file(&[&manifest_filename(key_sha256)]) {
                Ok(mut file) => {
                    let mut bytes = Vec::new();
                    file.read_to_end(&mut bytes).map_err(|e| io_err(&path, e))?;
                    Some(bytes)
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
                Err(err) if crate::safe_fs::is_symlink_error(&err) => {
                    return Err(CacheError::SymlinkNotAllowed { path });
                }
                Err(err) => return Err(io_err(&path, err)),
            }
        };

        let Some(bytes) = bytes else {
            return Ok(None);
        };
        let size = bytes.len() as u64;
        let mut state = self.inner().state.lock().unwrap();
        state.record_manifest_hit(key_sha256, path, size);
        Ok(Some(bytes))
    }

    /// Returns a point-in-time snapshot of cache occupancy and lease pinning statistics across
    /// all processes sharing this cache root.
    pub fn stats(&self) -> CacheStats {
        let inner = self.inner();
        let mutate_guard = inner.lock_exclusive(None);
        let mut state = inner.state.lock().unwrap();
        let cross_leases = if mutate_guard.is_ok() {
            let _ = sync_state_from_disk(&inner.dirs, &mut state);
            scan_external_active_leases(&inner.dirs.leases, &state).unwrap_or_default()
        } else {
            CrossProcessLeases::default()
        };
        let (pinned_blob_count, pinned_blob_bytes) =
            state.pinned_stats_with(&cross_leases.pinned_blobs);
        CacheStats {
            blob_count: state.blobs.len(),
            blob_bytes: state.blob_bytes,
            manifest_count: state.manifests.len(),
            manifest_bytes: state.manifest_bytes,
            pinned_blob_count,
            pinned_blob_bytes,
            active_leases: state
                .active_leases
                .len()
                .saturating_add(cross_leases.active_lease_count),
            quota_bytes: self.inner().quota_bytes,
        }
    }
}

/// Acquires a cross-process lease while both the exclusive [`MutationGuard`] and `state` are held.
///
/// A blob given with a stamp must still be that file. Its contents are not read here.
fn acquire_lease_locked(
    state: &mut CacheState,
    dirs: &CacheDirs,
    instance_id: u64,
    blobs: BTreeMap<String, Option<FileStamp>>,
) -> Result<MountLease, CacheError> {
    let pinned_blobs: Vec<String> = blobs.keys().cloned().collect();
    let payload = encode_lease(&pinned_blobs)?;

    // Check that every requested blob exists on disk as a non-symlink regular file, and is still
    // the file the caller opened, before allocating a lease ID or writing a lease file.
    let mut verified_sizes: Vec<(String, PathBuf, u64)> = Vec::with_capacity(blobs.len());
    for (digest, expected) in blobs {
        let path = dirs.blob_path(&digest);
        match dirs.open_blob(&digest) {
            Ok(file) => {
                let current = file_stamp(&file).map_err(|e| io_err(&path, e))?;
                if expected.is_some_and(|expected| expected != current) {
                    return Err(CacheError::BlobSubstituted { path });
                }
                verified_sizes.push((digest, path, current.len));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                state.forget_blob(&digest);
                return Err(CacheError::BlobNotFound(digest));
            }
            Err(err) => return Err(map_safe_fs_err(&path, err)),
        }
    }

    let lease_id = state.next_lease_id;
    let pid = std::process::id();
    let file_name = format!("{LEASE_FILE_PREFIX}{pid}-{instance_id}-{lease_id}{LEASE_FILE_SUFFIX}");
    let lease_path = dirs.leases.path().join(&file_name);

    let mut file = dirs
        .leases
        .create_exclusive(&file_name)
        .map_err(|e| map_safe_fs_err(&lease_path, e))?;
    let setup_res = file
        .write_all(&payload)
        .and_then(|()| file.sync_all())
        .and_then(|()| file.lock_shared());
    // Owns the file from here on, so a failed setup also removes it.
    let lease = ActiveLease {
        leases_dir: Arc::clone(&dirs.leases),
        file_name,
        blobs: pinned_blobs.clone(),
        file: Some(file),
    };
    setup_res.map_err(|err| io_err(&lease_path, err))?;

    state.next_lease_id = state.next_lease_id.saturating_add(1);
    for (digest, path, size_bytes) in verified_sizes {
        state.record_blob_hit(&digest, path, size_bytes);
        *state.pinned_counts.entry(digest).or_insert(0) += 1;
    }
    state.active_leases.insert(lease_id, lease);

    Ok(MountLease {
        lease_id,
        pinned_blobs,
    })
}

pub(crate) fn check_lease_size(digests: usize) -> Result<(), CacheError> {
    if digests > MAX_LEASE_DIGESTS {
        return Err(CacheError::LeaseTooLarge {
            digests,
            max: MAX_LEASE_DIGESTS,
        });
    }
    Ok(())
}

/// Encodes a lease file: one digest per line, at most [`MAX_LEASE_BYTES`] in total.
fn encode_lease(digests: &[String]) -> Result<Vec<u8>, CacheError> {
    check_lease_size(digests.len())?;
    let mut payload = Vec::with_capacity(digests.len() * LEASE_LINE_BYTES);
    for digest in digests {
        validate_sha256(digest)?;
        payload.extend_from_slice(digest.as_bytes());
        payload.push(b'\n');
    }
    Ok(payload)
}

/// Decodes a complete lease file, rejecting oversized, truncated, or malformed contents instead of
/// returning only some of its pins.
fn decode_lease(reader: impl Read) -> std::io::Result<Vec<String>> {
    let malformed = |reason| std::io::Error::new(std::io::ErrorKind::InvalidData, reason);
    let mut bytes = Vec::new();
    reader
        .take(MAX_LEASE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_LEASE_BYTES {
        return Err(malformed("lease file is too large"));
    }
    bytes
        .chunks(LEASE_LINE_BYTES)
        .map(|line| {
            line.strip_suffix(b"\n")
                .and_then(|digest| std::str::from_utf8(digest).ok())
                .filter(|digest| is_sha256_hex(digest))
                .map(str::to_owned)
                .ok_or_else(|| malformed("lease file is malformed"))
        })
        .collect()
}

/// Returns whether `file`, read from its current position, holds exactly `size_bytes` bytes with
/// digest `sha256`, or `None` if `deadline` passed before that was known.
fn file_matches(
    file: &mut File,
    size_bytes: u64,
    sha256: &str,
    deadline: Option<Instant>,
) -> std::io::Result<Option<bool>> {
    if file.metadata()?.len() != size_bytes {
        return Ok(Some(false));
    }
    let mut hasher = Sha256::new();
    let mut reader = file.take(size_bytes.saturating_add(1));
    let mut hashed = 0u64;
    let mut buf = vec![0u8; HASH_CHUNK_BYTES];
    loop {
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Ok(None);
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                hasher.update(&buf[..read]);
                hashed += read as u64;
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(Some(
        hashed == size_bytes && format!("{:x}", hasher.finalize()) == sha256,
    ))
}

/// Returns the stamp of `file` if it holds exactly `size_bytes` bytes with digest `sha256`.
fn verified_stamp(
    file: &mut File,
    size_bytes: u64,
    sha256: &str,
) -> std::io::Result<Option<FileStamp>> {
    let stamp = file_stamp(file)?;
    let matches = file_matches(file, size_bytes, sha256, None)? == Some(true);
    Ok(matches.then_some(stamp))
}

fn validate_sha256(digest: &str) -> Result<(), CacheError> {
    if is_sha256_hex(digest) {
        Ok(())
    } else {
        Err(CacheError::InvalidSha256(digest.to_owned()))
    }
}

/// Cache entry named by its content or manifest key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CacheKey<'a> {
    Blob(&'a str),
    Manifest(&'a str),
}

/// Evicts least-recently-used entries until `incoming` fits at `size_bytes` within `quota`.
///
/// An entry already stored under `incoming` is about to be replaced: its bytes are discounted, and
/// it is never chosen as a victim because that would count its space twice. While `leases` is
/// uncertain no blob is evicted. Nothing is evicted unless `incoming` then fits.
fn ensure_quota_capacity(
    state: &mut CacheState,
    leases: &CrossProcessLeases,
    dirs: &CacheDirs,
    quota: u64,
    incoming: CacheKey<'_>,
    size_bytes: u64,
) -> Result<(), CacheError> {
    let quota_exceeded = |state: &CacheState| {
        let pinned_bytes = state.unevictable_blob_bytes(leases);
        CacheError::QuotaExceeded {
            required: size_bytes,
            available: quota.saturating_sub(pinned_bytes),
            quota,
            pinned_bytes,
        }
    };
    if size_bytes > quota {
        return Err(quota_exceeded(state));
    }

    let replaced = match incoming {
        CacheKey::Blob(digest) => state.blobs.get(digest),
        CacheKey::Manifest(digest) => state.manifests.get(digest),
    }
    .map_or(0, |entry| entry.size_bytes);
    let projected = state
        .total_bytes()
        .saturating_sub(replaced)
        .saturating_add(size_bytes);
    let needed_to_free = projected.saturating_sub(quota);
    if needed_to_free == 0 {
        return Ok(());
    }

    let mut evictable: Vec<(u64, u8, String, u64)> = state
        .blobs
        .iter()
        .filter(|(digest, _)| {
            incoming != CacheKey::Blob(digest.as_str()) && !state.is_pinned_with(digest, leases)
        })
        .map(|(digest, entry)| (entry.last_access_seq, 0u8, digest.clone(), entry.size_bytes))
        .chain(
            state
                .manifests
                .iter()
                .filter(|(digest, _)| incoming != CacheKey::Manifest(digest.as_str()))
                .map(|(digest, entry)| {
                    (entry.last_access_seq, 1u8, digest.clone(), entry.size_bytes)
                }),
        )
        .collect();
    evictable.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });

    let mut victims: Vec<(u8, String)> = Vec::new();
    let mut freed = 0u64;
    for (_, kind, digest, sz) in evictable {
        victims.push((kind, digest));
        freed = freed.saturating_add(sz);
        if freed >= needed_to_free {
            break;
        }
    }
    if freed < needed_to_free {
        return Err(quota_exceeded(state));
    }

    for (kind, digest) in victims {
        if kind == 0 {
            remove_cached_entry(
                &mut state.blobs,
                &mut state.blob_bytes,
                &digest,
                &dirs.blobs,
                &[&digest[0..2], &blob_filename(&digest)],
            )?;
        } else {
            remove_cached_entry(
                &mut state.manifests,
                &mut state.manifest_bytes,
                &digest,
                &dirs.manifests,
                &[&manifest_filename(&digest)],
            )?;
        }
    }

    Ok(())
}

fn remove_cached_entry(
    entries: &mut HashMap<String, CachedEntry>,
    byte_total: &mut u64,
    digest: &str,
    dir: &DirHandle,
    rel_components: &[&str],
) -> Result<(), CacheError> {
    let Some(entry) = entries.remove(digest) else {
        return Ok(());
    };
    if let Err(err) = dir.unlink(rel_components) {
        if err.kind() != std::io::ErrorKind::NotFound {
            let path = entry.path.clone();
            entries.insert(digest.to_owned(), entry);
            return Err(map_safe_fs_err(&path, err));
        }
    }
    *byte_total = byte_total.saturating_sub(entry.size_bytes);
    Ok(())
}

fn reject_symlink_if_exists(path: &Path) -> Result<(), CacheError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(CacheError::SymlinkNotAllowed {
            path: path.to_path_buf(),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(io_err(path, err)),
    }
}

fn ensure_real_directory(path: &Path) -> Result<(), CacheError> {
    let meta = fs::symlink_metadata(path).map_err(|e| io_err(path, e))?;
    if meta.file_type().is_symlink() {
        return Err(CacheError::SymlinkNotAllowed {
            path: path.to_path_buf(),
        });
    }
    if !meta.file_type().is_dir() {
        return Err(CacheError::Io {
            path: path.to_path_buf(),
            message: "expected a directory".to_owned(),
        });
    }
    Ok(())
}

fn is_owned_staging_filename(name: &str) -> bool {
    let Some(middle) = name
        .strip_prefix(STAGE_FILE_PREFIX)
        .and_then(|s| s.strip_suffix(STAGE_FILE_SUFFIX))
    else {
        return false;
    };
    let Some((pid, seq)) = middle.split_once('-') else {
        return false;
    };
    !pid.is_empty()
        && !seq.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && seq.bytes().all(|b| b.is_ascii_digit())
}

fn is_owned_lease_filename(name: &str) -> bool {
    let Some(middle) = name
        .strip_prefix(LEASE_FILE_PREFIX)
        .and_then(|s| s.strip_suffix(LEASE_FILE_SUFFIX))
    else {
        return false;
    };
    let mut parts = middle.split('-');
    let (Some(pid), Some(inst), Some(lease_id), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    !pid.is_empty()
        && !inst.is_empty()
        && !lease_id.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && inst.bytes().all(|b| b.is_ascii_digit())
        && lease_id.bytes().all(|b| b.is_ascii_digit())
}

/// Takes this process's shared presence lock on `.cache.lock`, first cleaning up orphaned staging
/// files and recording the pinned `leases/` directory when no other process has the cache open.
///
/// Fails with [`CacheError::LeaseDirectoryMismatch`] unless the pinned `leases/` is the recorded one,
/// so every live client publishes and scans leases in the same directory. Each of them holds that
/// directory open, which keeps its identity from being reused by a replacement.
///
/// Never blocks: an exclusive holder is reported as [`CacheError::CacheLocked`], including one that
/// gets in while the exclusive probe is converted to a shared lock, which is not atomic.
fn acquire_presence_lock(dirs: &CacheDirs) -> Result<File, CacheError> {
    let path = dirs.root.path().join(PRESENCE_LOCK_FILENAME);
    let file = dirs
        .root
        .open_lock_file(PRESENCE_LOCK_FILENAME)
        .map_err(|e| map_safe_fs_err(&path, e))?;
    let leases_path = dirs.leases.path();
    let leases_id = dirs.leases.identity().map_err(|e| io_err(leases_path, e))?;
    let record = format!("{PRESENCE_RECORD_TAG} {leases_id}\n");
    match file.try_lock() {
        Ok(()) => {
            cleanup_tmp_dir(&dirs.tmp)?;
            if !has_presence_record(&file, &record) {
                write_presence_record(&file, &record).map_err(|e| map_safe_fs_err(&path, e))?;
            }
            // Windows cannot convert a held lock; Unix converts it in place below.
            #[cfg(not(unix))]
            file.unlock().map_err(|e| io_err(&path, e))?;
            #[cfg(test)]
            tests::run_during_downgrade(&file);
        }
        Err(TryLockError::WouldBlock) => {}
        Err(TryLockError::Error(err)) => return Err(io_err(&path, err)),
    }
    match file.try_lock_shared() {
        Ok(()) if has_presence_record(&file, &record) => Ok(file),
        Ok(()) => Err(CacheError::LeaseDirectoryMismatch {
            path: leases_path.to_path_buf(),
        }),
        Err(TryLockError::WouldBlock) => Err(CacheError::CacheLocked { path }),
        Err(TryLockError::Error(err)) => Err(io_err(&path, err)),
    }
}

/// Returns whether `.cache.lock` holds exactly `record`. An unreadable file does not. Callers hold a
/// lock on `file`, without which Windows refuses the read while another client writes.
fn has_presence_record(mut file: &File, record: &str) -> bool {
    let mut found = Vec::new();
    file.seek(SeekFrom::Start(0))
        .and_then(|_| file.take(record.len() as u64 + 1).read_to_end(&mut found))
        .is_ok()
        && found == record.as_bytes()
}

/// Replaces the contents of `.cache.lock` while `file` holds it exclusively. A hard link made since
/// the file was opened is refused before anything is truncated.
fn write_presence_record(mut file: &File, record: &str) -> std::io::Result<()> {
    crate::safe_fs::reject_hard_linked(file)?;
    file.set_len(0)?;
    file.seek(SeekFrom::Start(0))?;
    file.write_all(record.as_bytes())?;
    file.sync_all()
}

fn cleanup_tmp_dir(tmp_dir: &DirHandle) -> Result<(), CacheError> {
    let entries = tmp_dir.entries().map_err(|e| io_err(tmp_dir.path(), e))?;
    for entry in entries {
        if entry.kind == EntryKind::File && is_owned_staging_filename(&entry.name) {
            let _ = tmp_dir.unlink(&[&entry.name]);
        }
    }
    Ok(())
}

/// Scans `<root>/leases/` while the exclusive [`MutationGuard`] is held, collecting all blobs
/// pinned by live sibling processes and reaping any stale lease files whose owning processes have
/// exited.
///
/// A lease that cannot be read completely marks the result `uncertain` instead of failing, so it
/// blocks blob eviction without keeping clients from opening the cache. Symlinks are refused.
fn scan_external_active_leases(
    leases_dir: &DirHandle,
    state: &CacheState,
) -> Result<CrossProcessLeases, CacheError> {
    let mut result = CrossProcessLeases::default();
    let mark_uncertain = |result: &mut CrossProcessLeases, path: &Path, err: &std::io::Error| {
        tracing::warn!(
            path = %path.display(),
            error = %err,
            "cannot read mount leases; no cached blob will be evicted"
        );
        result.uncertain = true;
    };

    let entries = match leases_dir.entries() {
        Ok(entries) => entries,
        Err(err) => {
            mark_uncertain(&mut result, leases_dir.path(), &err);
            return Ok(result);
        }
    };
    let local_files = state.local_lease_filenames();
    for entry in entries {
        let path = leases_dir.path().join(&entry.name);
        if entry.kind == EntryKind::Symlink {
            return Err(CacheError::SymlinkNotAllowed { path });
        }
        if entry.kind != EntryKind::File
            || !is_owned_lease_filename(&entry.name)
            || local_files.contains(&entry.name)
        {
            continue;
        }

        let mut file = match leases_dir.open_file(&[&entry.name]) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                mark_uncertain(&mut result, &path, &err);
                continue;
            }
        };

        // Live lease owners hold a shared lock (`lock_shared()`). Probing with a non-blocking
        // exclusive lock (`try_lock()`) returns `WouldBlock` while the owner is alive and `Ok(())`
        // once the owner has released the lease or crashed.
        match file.try_lock() {
            Ok(()) => match leases_dir.unlink_open_file(&entry.name, file) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                // The name may now belong to a lease that was not inspected.
                Err(err) => mark_uncertain(&mut result, &path, &err),
            },
            Err(TryLockError::WouldBlock) => {
                result.active_lease_count = result.active_lease_count.saturating_add(1);
                match decode_lease(&mut file) {
                    Ok(digests) => result.pinned_blobs.extend(digests),
                    Err(err) => mark_uncertain(&mut result, &path, &err),
                }
            }
            Err(TryLockError::Error(err)) => mark_uncertain(&mut result, &path, &err),
        }
    }

    Ok(result)
}

fn list_without_symlinks(dir: &DirHandle) -> Result<Vec<crate::safe_fs::DirEntryInfo>, CacheError> {
    let entries = dir.entries().map_err(|e| io_err(dir.path(), e))?;
    match entries.iter().find(|e| e.kind == EntryKind::Symlink) {
        Some(link) => Err(CacheError::SymlinkNotAllowed {
            path: dir.path().join(&link.name),
        }),
        None => Ok(entries),
    }
}

enum ScannedKind {
    Blob,
    Manifest,
}

/// Synchronizes in-memory blob and manifest indexes against `<root>/blobs` and `<root>/manifests`
/// while preserving local LRU recency for already-known entries, removing entries evicted by
/// sibling processes, and indexing newly promoted entries in ascending `mtime` order.
fn sync_state_from_disk(dirs: &CacheDirs, state: &mut CacheState) -> Result<(), CacheError> {
    let mut found_blobs: HashMap<String, (PathBuf, u64, SystemTime)> = HashMap::new();
    let mut found_manifests: HashMap<String, (PathBuf, u64, SystemTime)> = HashMap::new();

    // Scan blob shards, rejecting any symlinked shard directory or symlinked blob file.
    for shard in list_without_symlinks(&dirs.blobs)? {
        if shard.kind != EntryKind::Dir
            || shard.name.len() != 2
            || !shard
                .name
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            continue;
        }
        let shard_dir = dirs
            .blobs
            .open_subdir(&shard.name)
            .map_err(|e| map_safe_fs_err(&dirs.blobs.path().join(&shard.name), e))?;
        for file in list_without_symlinks(&shard_dir)? {
            let Some(digest) = file.name.strip_suffix(".tre") else {
                continue;
            };
            if file.kind != EntryKind::File
                || !is_sha256_hex(digest)
                || !digest.starts_with(&shard.name)
            {
                continue;
            }
            found_blobs.insert(
                digest.to_owned(),
                (dirs.blob_path(digest), file.len, file.modified),
            );
        }
    }

    // Scan manifests, rejecting symlinks.
    for file in list_without_symlinks(&dirs.manifests)? {
        let Some(digest) = file.name.strip_suffix(".json") else {
            continue;
        };
        if file.kind != EntryKind::File || !is_sha256_hex(digest) {
            continue;
        }
        found_manifests.insert(
            digest.to_owned(),
            (dirs.manifest_path(digest), file.len, file.modified),
        );
    }

    // Drop entries that no longer exist on disk, update sizes for existing ones, and collect
    // newly discovered entries from sibling processes to insert in deterministic mtime order.
    state
        .blobs
        .retain(|digest, _| found_blobs.contains_key(digest));
    state
        .manifests
        .retain(|digest, _| found_manifests.contains_key(digest));

    let mut newly_found: Vec<(SystemTime, u8, String, PathBuf, u64, ScannedKind)> = Vec::new();
    for (digest, (path, size_bytes, mtime)) in found_blobs {
        if let Some(existing) = state.blobs.get_mut(&digest) {
            existing.path = path;
            existing.size_bytes = size_bytes;
        } else {
            newly_found.push((mtime, 0, digest, path, size_bytes, ScannedKind::Blob));
        }
    }
    for (digest, (path, size_bytes, mtime)) in found_manifests {
        if let Some(existing) = state.manifests.get_mut(&digest) {
            existing.path = path;
            existing.size_bytes = size_bytes;
        } else {
            newly_found.push((mtime, 1, digest, path, size_bytes, ScannedKind::Manifest));
        }
    }

    newly_found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    for (_, _, digest, path, size_bytes, kind) in newly_found {
        let seq = state.next_seq();
        let entry = CachedEntry {
            path,
            size_bytes,
            last_access_seq: seq,
        };
        match kind {
            ScannedKind::Blob => {
                state.blobs.insert(digest, entry);
            }
            ScannedKind::Manifest => {
                state.manifests.insert(digest, entry);
            }
        }
    }

    state.blob_bytes = state
        .blobs
        .values()
        .fold(0u64, |acc, e| acc.saturating_add(e.size_bytes));
    state.manifest_bytes = state
        .manifests
        .values()
        .fold(0u64, |acc, e| acc.saturating_add(e.size_bytes));
    Ok(())
}

fn io_err(path: &Path, err: std::io::Error) -> CacheError {
    CacheError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}

fn map_safe_fs_err(path: &Path, err: std::io::Error) -> CacheError {
    if crate::safe_fs::is_symlink_error(&err) {
        CacheError::SymlinkNotAllowed {
            path: path.to_path_buf(),
        }
    } else if crate::safe_fs::is_hard_link_error(&err) {
        CacheError::HardLinkNotAllowed {
            path: path.to_path_buf(),
        }
    } else {
        io_err(path, err)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type DowngradeHook = Box<dyn FnOnce(&File)>;

    thread_local! {
        static DURING_DOWNGRADE: std::cell::RefCell<Option<DowngradeHook>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Runs the hook a test installed on this thread, between the exclusive probe of `.cache.lock`
    /// and the attempt to take it shared. The exclusive lock is still held on Unix, whose conversion
    /// releases it internally, and already released on Windows.
    pub(super) fn run_during_downgrade(lock_file: &File) {
        if let Some(hook) = DURING_DOWNGRADE.with(|slot| slot.borrow_mut().take()) {
            hook(lock_file);
        }
    }

    #[test]
    fn failed_set_file_readonly_cleans_temp_inode_and_allows_retry() {
        let dir = std::env::temp_dir().join(format!(
            "sg-assets-cache-fchmod-fail-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let payload = b"VERIFIED_BLOB_PAYLOAD_FOR_FCHMOD_RETRY";
        let sha = sha256_hex(payload);

        let cache = AssetCache::open(CacheConfig::new(&dir).with_quota_bytes(1024 * 1024)).unwrap();
        crate::safe_fs::fail_next_set_file_readonly();
        let err = cache
            .put_blob_bytes(&sha, payload)
            .expect_err("failed set_file_readonly must abort promotion before rename");
        assert!(
            matches!(err, CacheError::Io { .. }),
            "expected CacheError::Io, got {err:?}"
        );
        assert!(!cache.contains_blob(&sha));
        assert_eq!(cache.stats().blob_count, 0);
        assert!(!cache.blob_path(&sha).unwrap().exists());
        assert_eq!(
            fs::read_dir(dir.join("tmp")).unwrap().count(),
            0,
            "failed promotion must unlink armed commit temp inode"
        );
        drop(cache);

        // Reopening under normal permissions must NOT see a poisoned unreadable blob, and retry
        // must succeed with readable verified contents.
        let reopened =
            AssetCache::open(CacheConfig::new(&dir).with_quota_bytes(1024 * 1024)).unwrap();
        assert!(!reopened.contains_blob(&sha));
        assert_eq!(reopened.stats().blob_count, 0);

        let promoted = reopened
            .put_blob_bytes(&sha, payload)
            .expect("retry after transient set_file_readonly failure must succeed");
        assert!(reopened.contains_blob(&sha));
        assert_eq!(fs::read(&promoted).unwrap(), payload);

        drop(reopened);
        let _ = fs::remove_dir_all(&dir);
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!(
                "sg-assets-cache-{label}-{}-{nanos}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn external_exclusive_lock_won_during_presence_downgrade_reports_cache_locked() {
        let dir = TestDir::new("presence-downgrade");
        let external = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.0.join(PRESENCE_LOCK_FILENAME))
            .unwrap();

        // Converting an flock drops the held lock before taking the new one. Reproduce another
        // process taking the exclusive lock in that window.
        let contender = external.try_clone().unwrap();
        DURING_DOWNGRADE.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move |lock_file: &File| {
                // Windows has already released it, and unlocking twice is an error there.
                if cfg!(unix) {
                    lock_file.unlock().unwrap();
                }
                contender.try_lock().unwrap();
            }));
        });

        let started = Instant::now();
        let err = AssetCache::open(CacheConfig::new(&dir.0))
            .expect_err("losing the presence lock during the downgrade must fail the open");
        assert!(
            matches!(err, CacheError::CacheLocked { .. }),
            "expected CacheLocked, got {err:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            DURING_DOWNGRADE.with(|slot| slot.borrow().is_none()),
            "open must have reached the downgrade"
        );

        // Neither the registry nor the mutation lock stays held after the failure.
        external.unlock().unwrap();
        AssetCache::open(CacheConfig::new(&dir.0)).expect("open succeeds once the lock is free");
    }

    #[test]
    fn lease_on_a_verified_blob_requires_the_same_file_with_the_same_contents() {
        let dir = TestDir::new("verified-lease");
        let cache = AssetCache::open(CacheConfig::new(&dir.0)).unwrap();
        let payload = b"VERIFIED_BLOB_PAYLOAD";
        let sha = sha256_hex(payload);
        let promote = || {
            let mut temp = cache.create_temp_file().unwrap();
            temp.write_all(payload).unwrap();
            cache
                .promote_blob_from_temp_and_lease(temp, &sha, payload.len() as u64, None)
                .unwrap()
        };
        let lease_verified = |stamp: FileStamp| {
            cache.acquire_lease_until(BTreeMap::from([(sha.clone(), Some(stamp))]), None)
        };
        let live_leases = || fs::read_dir(dir.0.join("leases")).unwrap().count();

        // Both a freshly written blob and one that promotion reuses are recognized.
        let (path, stamp, first) = promote();
        let (_, reused_stamp, second) = promote();
        assert_eq!(stamp, reused_stamp);
        let verified = lease_verified(stamp).unwrap();
        for lease in [first, second, verified] {
            assert!(cache.release_lease(lease.lease_id));
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            // New metadata on the same file is accepted, because its contents decide.
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
            let lease = lease_verified(stamp).unwrap();
            assert!(cache.release_lease(lease.lease_id));
        }

        // An expired deadline stops verification before it can succeed.
        let intact = BTreeMap::from([(sha.clone(), Some(stamp))]);
        assert_eq!(
            cache.verify_blobs(&intact, Some(Instant::now())),
            Err(CacheError::VerificationTimeout { path: path.clone() })
        );
        cache.verify_blobs(&intact, None).unwrap();

        // Rewritten in place: still the same file, with the same length and write time but other
        // contents. No metadata tells it apart, even in a stamp taken after the rewrite.
        let written_at = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, vec![b'X'; payload.len()]).unwrap();
        let rewritten = fs::OpenOptions::new().write(true).open(&path).unwrap();
        rewritten.set_modified(written_at).unwrap();
        assert_eq!(
            rewritten.metadata().unwrap().modified().unwrap(),
            written_at
        );
        assert_eq!(file_stamp(&rewritten).unwrap(), stamp);
        drop(rewritten);
        let substituted = Err(CacheError::BlobSubstituted { path: path.clone() });
        assert_eq!(lease_verified(stamp), substituted);

        // Replaced by a new file, which some filesystems give the deleted file's inode number.
        fs::remove_file(&path).unwrap();
        fs::write(&path, vec![b'Y'; payload.len()]).unwrap();
        assert_eq!(lease_verified(stamp), substituted);

        assert_eq!(live_leases(), 0);
        assert_eq!(cache.stats().active_leases, 0);
    }

    #[test]
    fn presence_lock_requires_the_recorded_lease_directory_while_shared() {
        let dir = TestDir::new("presence-record");
        let lock_path = dir.0.join(PRESENCE_LOCK_FILENAME);
        let config = CacheConfig::new(&dir.0);
        drop(AssetCache::open(config.clone()).unwrap());
        let recorded = fs::read(&lock_path).unwrap();
        assert!(recorded.starts_with(PRESENCE_RECORD_TAG.as_bytes()));

        // Another client that has the cache open prevents the record from being rewritten.
        let join_with_record = |record: &[u8]| {
            fs::write(&lock_path, record).unwrap();
            let sibling = File::open(&lock_path).unwrap();
            sibling.lock_shared().unwrap();
            AssetCache::open(config.clone()).map(drop)
        };
        let mismatch = Err(CacheError::LeaseDirectoryMismatch {
            path: dir.0.join("leases"),
        });
        let longer = [recorded.as_slice(), b"x"].concat();
        for bad in [&b""[..], &recorded[..recorded.len() - 1], &longer, b"\xFF"] {
            assert_eq!(join_with_record(bad), mismatch);
        }
        assert_eq!(join_with_record(&recorded), Ok(()));

        // A sole opener replaces a stale record with its own.
        fs::write(&lock_path, longer).unwrap();
        AssetCache::open(config).unwrap();
        assert_eq!(fs::read(&lock_path).unwrap(), recorded);
    }

    #[test]
    fn hard_linked_lock_files_are_refused_without_changing_the_other_name() {
        const SENTINEL: &[u8] = b"EXTERNAL FILE THAT MUST SURVIVE";
        let base = TestDir::new("hard-linked-locks");
        for lock_name in [PRESENCE_LOCK_FILENAME, MUTATE_LOCK_FILENAME] {
            let sentinel = base.0.join(format!("sentinel{lock_name}"));
            fs::write(&sentinel, SENTINEL).unwrap();
            let root = base.0.join(format!("cache{lock_name}"));
            fs::create_dir_all(&root).unwrap();
            let lock_path = root.join(lock_name);
            fs::hard_link(&sentinel, &lock_path).unwrap();

            let err = AssetCache::open(CacheConfig::new(&root)).unwrap_err();
            assert_eq!(
                err,
                CacheError::HardLinkNotAllowed {
                    path: lock_path.clone()
                }
            );
            assert_eq!(fs::read(&sentinel).unwrap(), SENTINEL);

            // The refused open leaves nothing behind that blocks a later one.
            fs::remove_file(&lock_path).unwrap();
            AssetCache::open(CacheConfig::new(&root)).unwrap();
            assert_eq!(fs::read(&sentinel).unwrap(), SENTINEL);
        }

        // A link made after the lock file was opened is refused before the file is truncated.
        let root = DirHandle::open(&base.0).unwrap();
        let file = root.open_lock_file("late.lock").unwrap();
        (&file).write_all(SENTINEL).unwrap();
        fs::hard_link(base.0.join("late.lock"), base.0.join("late.link")).unwrap();
        let err = write_presence_record(&file, "record").unwrap_err();
        assert!(crate::safe_fs::is_hard_link_error(&err));
        assert_eq!(fs::read(base.0.join("late.link")).unwrap(), SENTINEL);
    }

    #[test]
    fn largest_lease_round_trips_every_digest_and_larger_ones_are_refused() {
        let digests: Vec<String> = (0..MAX_LEASE_DIGESTS)
            .map(|i| format!("{i:064x}"))
            .collect();
        let payload = encode_lease(&digests).expect("a lease at the limit is encodable");
        assert_eq!(payload.len(), MAX_LEASE_BYTES);

        // A sibling scanning a live lease of the maximum size sees every pin.
        let dir = TestDir::new("max-lease");
        let lease_path = dir.0.join("sg-lease-99999-1-1.lease");
        fs::write(&lease_path, &payload).unwrap();
        let owner = File::open(&lease_path).unwrap();
        owner.lock_shared().unwrap();
        let leases_dir = DirHandle::open(&dir.0).unwrap();
        let scanned = scan_external_active_leases(&leases_dir, &CacheState::new()).unwrap();
        assert!(!scanned.uncertain);
        assert_eq!(scanned.active_lease_count, 1);
        assert_eq!(scanned.pinned_blobs.len(), MAX_LEASE_DIGESTS);
        assert!(digests.iter().all(|d| scanned.pinned_blobs.contains(d)));

        let mut too_many = digests;
        too_many.push("f".repeat(64));
        assert_eq!(
            encode_lease(&too_many),
            Err(CacheError::LeaseTooLarge {
                digests: MAX_LEASE_DIGESTS + 1,
                max: MAX_LEASE_DIGESTS,
            })
        );

        // The reader refuses anything it cannot read completely instead of dropping pins.
        let mut oversized = payload.clone();
        oversized.extend_from_slice(&payload[..LEASE_LINE_BYTES]);
        assert!(decode_lease(oversized.as_slice()).is_err());
        assert!(decode_lease(&payload[..LEASE_LINE_BYTES * 2 - 1]).is_err());
        assert!(decode_lease(&payload[..LEASE_LINE_BYTES + 10]).is_err());
        assert_eq!(decode_lease(&payload[..0]).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn mutation_guard_deadline_expires_only_while_the_lock_is_contended() {
        let dir = TestDir::new("guard-deadline");
        let root = DirHandle::open(&dir.0).unwrap();
        let soon = || Some(Instant::now() + Duration::from_millis(40));

        let shared = MutationGuard::shared_until(&root, soon()).unwrap();
        MutationGuard::shared_until(&root, soon()).expect("readers do not exclude each other");
        assert!(matches!(
            MutationGuard::exclusive_until(&root, soon()),
            Err(CacheError::LockTimeout { .. })
        ));
        drop(shared);

        let exclusive = MutationGuard::exclusive_until(&root, soon()).unwrap();
        assert!(matches!(
            MutationGuard::shared_until(&root, soon()),
            Err(CacheError::LockTimeout { .. })
        ));
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(exclusive);
        });
        let patient = Some(Instant::now() + Duration::from_secs(10));
        MutationGuard::exclusive_until(&root, patient)
            .expect("a lock released before the deadline is acquired");
        release.join().unwrap();
    }
}
