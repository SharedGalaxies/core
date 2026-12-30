//! Symlink-resistant, handle-based filesystem helpers (`openat` / `mkdirat` / `renameat` /
//! `unlinkat` + `O_NOFOLLOW` on Unix, `FILE_FLAG_OPEN_REPARSE_POINT` + no-delete share mode
//! handle validation + post-validation `SetFileInformationByHandle` on Windows).
//!
//! Eliminates check-then-open and rename/eviction TOCTOU races when reading input directories
//! (`BundleBuilder`), serving local dev assets (`DevAssetServer`), and creating/cleaning/
//! evicting/promoting cache files (`AssetCache`, through long-lived [`DirHandle`]s).

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as UnixMetadataExt;

/// Kernel identity of a file or directory: `(dev, ino)` on Unix, volume serial number and file index
/// on Windows. Unique among files that exist at the same time; a deleted file's identity can be
/// reused once no handle to it remains open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileIdentity {
    volume: u64,
    index: u64,
}

impl std::fmt::Display for FileIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:016x}-{:016x}", self.volume, self.index)
    }
}

/// Identity and size of an open file. An equal stamp does not prove equal contents: a file can be
/// rewritten in place, and a new file can reuse a deleted one's identity. File times are left out
/// because a writer can restore them on some platforms, so only hashing the contents settles it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) identity: FileIdentity,
    pub(crate) len: u64,
}

#[cfg(unix)]
pub(crate) fn file_stamp(file: &File) -> io::Result<FileStamp> {
    let meta = file.metadata()?;
    Ok(FileStamp {
        identity: FileIdentity {
            volume: meta.dev(),
            index: meta.ino(),
        },
        len: meta.len(),
    })
}

/// Number of directory entries that name the open file.
#[cfg(unix)]
fn link_count(file: &File) -> io::Result<u64> {
    Ok(file.metadata()?.nlink())
}

#[cfg(windows)]
pub(crate) use win_helpers::file_stamp;
#[cfg(windows)]
use win_helpers::link_count;

#[cfg(not(any(unix, windows)))]
pub(crate) fn file_stamp(_file: &File) -> io::Result<FileStamp> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "file identity is unsupported on this platform",
    ))
}

#[cfg(not(any(unix, windows)))]
fn link_count(_file: &File) -> io::Result<u64> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "hard link counts are unsupported on this platform",
    ))
}

#[derive(Debug, thiserror::Error)]
#[error("file has more than one hard link")]
struct HardLinkedError;

/// Fails if the open file has another name, through which writing to it would change a file outside
/// the cache. [`is_hard_link_error`] recognizes the error.
pub(crate) fn reject_hard_linked(file: &File) -> io::Result<()> {
    if link_count(file)? > 1 {
        return Err(io::Error::other(HardLinkedError));
    }
    Ok(())
}

/// Returns `true` when `err` was reported by [`reject_hard_linked`].
pub(crate) fn is_hard_link_error(err: &io::Error) -> bool {
    err.get_ref().is_some_and(|e| e.is::<HardLinkedError>())
}

pub(crate) fn file_identity(file: &File) -> io::Result<FileIdentity> {
    Ok(file_stamp(file)?.identity)
}

/// Type of a directory entry, never following symlinks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EntryKind {
    File,
    Dir,
    Symlink,
    Other,
}

/// One entry returned by [`DirHandle::entries`].
#[derive(Clone, Debug)]
pub(crate) struct DirEntryInfo {
    pub(crate) name: String,
    pub(crate) kind: EntryKind,
    pub(crate) len: u64,
    pub(crate) modified: SystemTime,
}

/// Validated directory handle that keeps referring to the directory it was opened on.
///
/// Every operation resolves names relative to the pinned directory, so replacing the directory or
/// any of its ancestors with a symlink after [`DirHandle::open`] can never redirect a read,
/// creation, rename, or unlink. On Unix the handle is an `O_DIRECTORY | O_NOFOLLOW` descriptor used
/// with the `*at` syscalls; on Windows it is held without `FILE_SHARE_DELETE`, which blocks
/// renaming or replacing the directory while the handle is open.
#[cfg(unix)]
#[derive(Debug)]
pub(crate) struct DirHandle {
    path: PathBuf,
    fd: OwnedFd,
}

/// Validated directory handle that keeps referring to the directory it was opened on.
#[cfg(not(unix))]
#[derive(Debug)]
pub(crate) struct DirHandle {
    path: PathBuf,
    resolved: PathBuf,
    #[cfg(windows)]
    pinned: File,
}

impl DirHandle {
    /// Pathname the handle was opened with, for display and caller-facing file paths only.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(any(unix, windows))]
fn entry_mismatch_error() -> io::Error {
    io::Error::other("directory entry no longer refers to the expected file")
}

fn detached_dir_error() -> io::Error {
    io::Error::other("directory was replaced after it was opened")
}

#[cfg(any(target_os = "android", target_os = "netbsd", target_os = "openbsd"))]
use libc::__errno as errno_location;
#[cfg(all(
    unix,
    not(any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "dragonfly",
        target_os = "android",
        target_os = "netbsd",
        target_os = "openbsd"
    ))
))]
use libc::__errno_location as errno_location;
#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "dragonfly"
))]
use libc::__error as errno_location;

#[cfg(unix)]
struct DirStream(*mut libc::DIR);

#[cfg(unix)]
impl Drop for DirStream {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null stream returned by `fdopendir` and closed exactly once.
        unsafe { libc::closedir(self.0) };
    }
}

#[cfg(unix)]
fn stat_at_nofollow(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `dir` is a valid open directory fd, `name` is NUL-terminated, and `stat` is writable.
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fstatat` succeeded and initialized `stat`.
    Ok(unsafe { stat.assume_init() })
}

#[cfg(unix)]
impl DirHandle {
    /// Opens `path` as a real directory, refusing a symlink in its final component.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        Ok(Self {
            path: path.to_path_buf(),
            fd: open_dir_nofollow(path)?,
        })
    }

    /// Opens the direct child directory `component` without following symlinks.
    pub(crate) fn open_subdir(&self, component: &str) -> io::Result<Self> {
        Ok(Self {
            path: self.path.join(component),
            fd: open_dir_at_nofollow(self.fd.as_fd(), component)?,
        })
    }

    /// Fails unless [`Self::path`] still names the pinned directory.
    pub(crate) fn verify_attached(&self) -> io::Result<()> {
        let current = std::fs::symlink_metadata(&self.path)?;
        if current.file_type().is_symlink() {
            return Err(io::Error::from_raw_os_error(libc::ELOOP));
        }
        let current = FileIdentity {
            volume: current.dev(),
            index: current.ino(),
        };
        if current != self.identity()? {
            return Err(detached_dir_error());
        }
        Ok(())
    }

    /// Identity of the pinned directory, which no other directory can have while this handle lives.
    pub(crate) fn identity(&self) -> io::Result<FileIdentity> {
        file_identity(&File::from(self.fd.try_clone()?))
    }

    /// Lists every UTF-8 named entry of the pinned directory. An error while reading is always
    /// reported, never returned as a shortened listing.
    pub(crate) fn entries(&self) -> io::Result<Vec<DirEntryInfo>> {
        // Reopen `.` so each listing has its own directory offset.
        // SAFETY: `self.fd` is a valid open directory fd and the name is NUL-terminated.
        let raw = unsafe {
            libc::openat(
                self.fd.as_raw_fd(),
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a freshly opened directory fd whose ownership passes to the stream.
        let stream = unsafe { libc::fdopendir(raw) };
        if stream.is_null() {
            let err = io::Error::last_os_error();
            // SAFETY: `fdopendir` failed, so `raw` is still owned here.
            unsafe { libc::close(raw) };
            return Err(err);
        }
        let stream = DirStream(stream);

        let mut out = Vec::new();
        loop {
            // `readdir` returns null both at the end and on error; only errno tells them apart.
            // SAFETY: `errno_location` returns this thread's valid errno pointer.
            unsafe { *errno_location() = 0 };
            // SAFETY: `stream` is open and used by this thread only.
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(0) {
                    return Ok(out);
                }
                return Err(err);
            }
            // SAFETY: `entry` is valid until the next `readdir`, and `d_name` is NUL-terminated.
            let name = unsafe { CStr::from_ptr(std::ptr::addr_of!((*entry).d_name).cast()) };
            if name == c"." || name == c".." {
                continue;
            }
            let Ok(name_str) = name.to_str() else {
                continue;
            };
            let stat = match stat_at_nofollow(self.fd.as_fd(), name) {
                Ok(stat) => stat,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let kind = match stat.st_mode & libc::S_IFMT {
                libc::S_IFREG => EntryKind::File,
                libc::S_IFDIR => EntryKind::Dir,
                libc::S_IFLNK => EntryKind::Symlink,
                _ => EntryKind::Other,
            };
            let modified = std::time::Duration::new(
                u64::try_from(stat.st_mtime).unwrap_or(0),
                u32::try_from(stat.st_mtime_nsec).unwrap_or(0),
            );
            out.push(DirEntryInfo {
                name: name_str.to_owned(),
                kind,
                len: u64::try_from(stat.st_size).unwrap_or(0),
                modified: SystemTime::UNIX_EPOCH + modified,
            });
        }
    }

    /// Identity of the regular file currently named `component`, without following symlinks.
    #[allow(clippy::unnecessary_cast)] // `dev_t` and `ino_t` widths differ between platforms.
    pub(crate) fn entry_identity(&self, component: &str) -> io::Result<FileIdentity> {
        validate_component(component)?;
        let stat = stat_at_nofollow(self.fd.as_fd(), &component_to_cstring(component)?)?;
        if stat.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "entry is not a regular file",
            ));
        }
        Ok(FileIdentity {
            volume: stat.st_dev as u64,
            index: stat.st_ino as u64,
        })
    }

    fn open_parent<'a>(
        &self,
        components: &'a [&'a str],
        create_intermediate: bool,
    ) -> io::Result<(OwnedFd, &'a str)> {
        walk_to_parent_nofollow(self.fd.try_clone()?, components, create_intermediate)
    }

    /// Opens the regular file at `components` read-only, refusing symlinks at every hop.
    pub(crate) fn open_file(&self, components: &[&str]) -> io::Result<File> {
        let (dir, leaf) = self.open_parent(components, false)?;
        open_file_at_nofollow(dir.as_fd(), leaf)
    }

    /// Atomically creates a brand-new read-write file (mode `0400`) without following symlinks.
    pub(crate) fn create_exclusive(&self, component: &str) -> io::Result<File> {
        create_exclusive_file_at_mode(self.fd.as_fd(), component, 0o400)
    }

    /// Like [`Self::create_exclusive`], but with mode `0000` so no other handle can be opened.
    pub(crate) fn create_private(&self, component: &str) -> io::Result<File> {
        create_exclusive_file_at_mode(self.fd.as_fd(), component, 0o000)
    }

    /// Opens or creates the regular lockfile `component` without following symlinks, refusing one
    /// that has other hard links.
    pub(crate) fn open_lock_file(&self, component: &str) -> io::Result<File> {
        open_or_create_lock_file_at(self.fd.as_fd(), component)
    }

    /// Unlinks `components`; a symlink in the final component is itself removed, never followed.
    pub(crate) fn unlink(&self, components: &[&str]) -> io::Result<()> {
        let (dir, leaf) = self.open_parent(components, false)?;
        unlink_file_at(dir.as_fd(), leaf)
    }

    /// Unlinks `component` only while it still names the exact file open as `file`, then closes
    /// `file`. A substituted entry is left untouched and reported as an error.
    pub(crate) fn unlink_open_file(&self, component: &str, file: File) -> io::Result<()> {
        if self.entry_identity(component)? != file_identity(&file)? {
            return Err(entry_mismatch_error());
        }
        // `file` stays open across the unlink so its inode number cannot be reused meanwhile.
        unlink_file_at(self.fd.as_fd(), component)
    }

    /// Renames the direct child `component` to `dst_components` inside `dst`, optionally creating
    /// intermediate destination directories.
    pub(crate) fn rename_into(
        &self,
        component: &str,
        dst: &DirHandle,
        dst_components: &[&str],
        create_dst_parent: bool,
    ) -> io::Result<()> {
        validate_component(component)?;
        let (dst_dir, dst_leaf) = dst.open_parent(dst_components, create_dst_parent)?;
        let c_src = component_to_cstring(component)?;
        let c_dst = component_to_cstring(dst_leaf)?;
        // SAFETY: both directory fds are open and both leaf names are NUL-terminated components.
        let rc = unsafe {
            libc::renameat(
                self.fd.as_raw_fd(),
                c_src.as_ptr(),
                dst_dir.as_raw_fd(),
                c_dst.as_ptr(),
            )
        };
        if rc < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(unix))]
impl DirHandle {
    /// Opens `path` as a real directory, refusing a symlink or reparse point.
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        #[cfg(windows)]
        let pinned = win_helpers::open_pinned_dir(path)?;
        Ok(Self {
            path: path.to_path_buf(),
            resolved: std::fs::canonicalize(path)?,
            #[cfg(windows)]
            pinned,
        })
    }

    /// Opens the direct child directory `component`, refusing a symlink or reparse point.
    pub(crate) fn open_subdir(&self, component: &str) -> io::Result<Self> {
        validate_component(component)?;
        let mut sub = Self::open(&self.resolved.join(component))?;
        sub.path = self.path.join(component);
        Ok(sub)
    }

    /// Fails unless [`Self::path`] still resolves to the pinned directory.
    pub(crate) fn verify_attached(&self) -> io::Result<()> {
        if std::fs::canonicalize(&self.path)? != self.resolved {
            return Err(detached_dir_error());
        }
        Ok(())
    }

    /// Identity of the pinned directory, which no other directory can have while this handle lives.
    pub(crate) fn identity(&self) -> io::Result<FileIdentity> {
        #[cfg(windows)]
        return file_identity(&self.pinned);
        #[cfg(not(windows))]
        return file_identity(&File::open(&self.resolved)?);
    }

    /// Lists every UTF-8 named entry of the pinned directory. An error while reading is always
    /// reported, never returned as a shortened listing.
    pub(crate) fn entries(&self) -> io::Result<Vec<DirEntryInfo>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&self.resolved)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let file_type = meta.file_type();
            let kind = if file_type.is_symlink() {
                EntryKind::Symlink
            } else if file_type.is_dir() {
                EntryKind::Dir
            } else if file_type.is_file() {
                EntryKind::File
            } else {
                EntryKind::Other
            };
            out.push(DirEntryInfo {
                name,
                kind,
                len: meta.len(),
                modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
            });
        }
        Ok(out)
    }

    /// Opens the regular file at `components` read-only, refusing reparse points at every hop.
    pub(crate) fn open_file(&self, components: &[&str]) -> io::Result<File> {
        open_contained_file_nofollow(&self.resolved, components)
    }

    /// Atomically creates a brand-new read-write file that no second handle can open for writing.
    pub(crate) fn create_exclusive(&self, component: &str) -> io::Result<File> {
        create_exclusive_file_in_dir(&self.resolved, component)
    }

    /// Same as [`Self::create_exclusive`], whose share mode already refuses other writers.
    pub(crate) fn create_private(&self, component: &str) -> io::Result<File> {
        self.create_exclusive(component)
    }

    /// Opens or creates the regular lockfile `component` without following reparse points, refusing
    /// one that has other hard links.
    pub(crate) fn open_lock_file(&self, component: &str) -> io::Result<File> {
        open_or_create_lock_file(&self.resolved, component)
    }

    /// Unlinks the regular file at `components`, refusing reparse points at every hop.
    pub(crate) fn unlink(&self, components: &[&str]) -> io::Result<()> {
        #[cfg(windows)]
        return unlink_contained_file(&self.resolved, components, None);
        #[cfg(not(windows))]
        return unlink_contained_file(&self.resolved, components);
    }

    /// Unlinks `component` only while it still names the exact file open as `file`. The handle is
    /// closed first because an open handle without `FILE_SHARE_DELETE` blocks deletion.
    pub(crate) fn unlink_open_file(&self, component: &str, file: File) -> io::Result<()> {
        #[cfg(windows)]
        {
            let expected = file_identity(&file)?;
            drop(file);
            unlink_contained_file(&self.resolved, &[component], Some(expected))
        }
        #[cfg(not(windows))]
        {
            drop(file);
            self.unlink(&[component])
        }
    }

    /// Renames the direct child `component` to `dst_components` inside `dst`, optionally creating
    /// intermediate destination directories.
    pub(crate) fn rename_into(
        &self,
        component: &str,
        dst: &DirHandle,
        dst_components: &[&str],
        create_dst_parent: bool,
    ) -> io::Result<()> {
        rename_contained_file(
            &self.resolved,
            &[component],
            &dst.resolved,
            dst_components,
            create_dst_parent,
        )
    }
}

#[cfg(test)]
thread_local! {
    static FAIL_NEXT_SET_READONLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn fail_next_set_file_readonly() {
    FAIL_NEXT_SET_READONLY.with(|flag| flag.set(true));
}

#[cfg(test)]
fn take_injected_set_readonly_error() -> io::Result<()> {
    let should_fail = FAIL_NEXT_SET_READONLY.with(|flag| flag.replace(false));
    if should_fail {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "injected set_file_readonly failure",
        ));
    }
    Ok(())
}

/// Marks a verified open file handle read-only (`0444` on Unix) to prevent in-place modification
/// after verification.
#[cfg(unix)]
pub(crate) fn set_file_readonly(file: &File) -> io::Result<()> {
    #[cfg(test)]
    take_injected_set_readonly_error()?;
    // SAFETY: `file.as_raw_fd()` is a valid open file descriptor.
    let rc = unsafe { libc::fchmod(file.as_raw_fd(), 0o444) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(unix))]
pub(crate) fn set_file_readonly(_file: &File) -> io::Result<()> {
    #[cfg(test)]
    take_injected_set_readonly_error()?;
    Ok(())
}

/// Returns `true` when `err` indicates a symlink or reparse point was encountered under no-follow.
#[cfg(unix)]
pub(crate) fn is_symlink_error(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::ELOOP))
}

#[cfg(not(unix))]
pub(crate) fn is_symlink_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
}

/// Validates a single path segment name so it cannot traverse (`..`, `.`, `/`, `\0`, empty).
fn validate_component(component: &str) -> io::Result<()> {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.contains('/')
        || component.contains('\\')
        || component.contains('\0')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid path component `{component}`"),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn path_to_cstring(path: &Path) -> io::Result<CString> {
    CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))
}

#[cfg(unix)]
fn component_to_cstring(component: &str) -> io::Result<CString> {
    CString::new(component.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL"))
}

#[cfg(unix)]
pub(crate) fn open_dir_nofollow(path: &Path) -> io::Result<OwnedFd> {
    let c_path = path_to_cstring(path)?;
    // SAFETY: `c_path` is a valid NUL-terminated C string; `open` flags require a real directory
    // and refuse symlinks on the final path component.
    let fd = unsafe {
        libc::open(
            c_path.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened valid file descriptor owned exclusively here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(unix)]
pub(crate) fn open_dir_at_nofollow(parent: BorrowedFd<'_>, component: &str) -> io::Result<OwnedFd> {
    validate_component(component)?;
    let c_name = CString::new(component.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL"))?;
    // SAFETY: `parent` is a valid open directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened valid file descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// Walks from `root` to the parent of the last component with `openat(O_NOFOLLOW)` at every hop.
#[cfg(unix)]
fn walk_to_parent_nofollow<'a>(
    root: OwnedFd,
    components: &'a [&'a str],
    create_intermediate: bool,
) -> io::Result<(OwnedFd, &'a str)> {
    if components.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty relative path",
        ));
    }
    let mut dir = root;
    for &comp in &components[..components.len() - 1] {
        validate_component(comp)?;
        if create_intermediate {
            let c_name = CString::new(comp.as_bytes()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL")
            })?;
            // SAFETY: `dir` is a valid open directory fd and `c_name` is NUL-terminated.
            let rc = unsafe { libc::mkdirat(dir.as_raw_fd(), c_name.as_ptr(), 0o700) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EEXIST) {
                    return Err(err);
                }
            }
        }
        dir = open_dir_at_nofollow(dir.as_fd(), comp)?;
    }
    let leaf = components[components.len() - 1];
    validate_component(leaf)?;
    Ok((dir, leaf))
}

#[cfg(unix)]
pub(crate) fn open_file_at_nofollow(parent: BorrowedFd<'_>, component: &str) -> io::Result<File> {
    validate_component(component)?;
    let c_name = CString::new(component.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL"))?;
    // Pass `O_NONBLOCK` so opening a FIFO never blocks before regular-file validation rejects it.
    // SAFETY: `parent` is a valid open directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened valid file descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "target is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(unix)]
fn create_exclusive_file_at_mode(
    parent: BorrowedFd<'_>,
    component: &str,
    mode: libc::c_uint,
) -> io::Result<File> {
    validate_component(component)?;
    let c_name = CString::new(component.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL"))?;
    // Open `O_RDWR` with non-writable inode permissions so ONLY this exclusively created fd can
    // write during staging: any subsequent `open(path, O_WRONLY | O_RDWR)` fails with `EACCES`.
    // SAFETY: `parent` is a valid open directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly created regular file descriptor owned exclusively here.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Opens or creates a regular lockfile `component` directly inside `dir` without following
/// symlinks.
#[cfg(unix)]
fn open_or_create_lock_file_at(dir: BorrowedFd<'_>, component: &str) -> io::Result<File> {
    validate_component(component)?;
    let c_name = CString::new(component.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL"))?;
    // SAFETY: `dir` is a valid open directory fd and `c_name` is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c_name.as_ptr(),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a freshly opened valid file descriptor.
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "lock target is not a regular file",
        ));
    }
    reject_hard_linked(&file)?;
    Ok(file)
}

#[cfg(windows)]
mod win_helpers {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};

    use super::{validate_component, FileIdentity, FileStamp};

    pub(crate) const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    pub(crate) const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    pub(crate) const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    // Omit `FILE_SHARE_DELETE` (0x4) so no concurrent writer can rename, delete, or swap a held
    // directory with a junction while traversal, promotion, or deletion is in progress.
    pub(crate) const SHARE_NO_DELETE: u32 = 0x0000_0001 | 0x0000_0002;
    // Allow only `FILE_SHARE_READ` (0x1) on staging files so no second handle can open the file
    // for writing or deletion while staged.
    pub(crate) const SHARE_READ_ONLY: u32 = 0x0000_0001;
    pub(crate) const DELETE_ACCESS: u32 = 0x0001_0000;
    const FILE_DISPOSITION_INFO_CLASS: u32 = 4;

    #[repr(C)]
    struct FileDispositionInfo {
        delete_file: u8,
    }

    /// Win32 `BY_HANDLE_FILE_INFORMATION`, whose `FILETIME` fields are pairs of `u32`.
    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: [u32; 2],
        last_access_time: [u32; 2],
        last_write_time: [u32; 2],
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            h_file: *mut c_void,
            lp_file_information: *mut ByHandleFileInformation,
        ) -> i32;
        fn SetFileInformationByHandle(
            h_file: *mut c_void,
            file_information_class: u32,
            lp_file_information: *const c_void,
            dw_buffer_size: u32,
        ) -> i32;
    }

    fn file_information(file: &File) -> io::Result<ByHandleFileInformation> {
        let mut info = ByHandleFileInformation::default();
        // SAFETY: `file.as_raw_handle()` is a valid open handle and `info` matches the Win32
        // `BY_HANDLE_FILE_INFORMATION` layout.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info)
    }

    /// Number of directory entries that name the open file.
    pub(crate) fn link_count(file: &File) -> io::Result<u64> {
        Ok(u64::from(file_information(file)?.number_of_links))
    }

    pub(crate) fn file_stamp(file: &File) -> io::Result<FileStamp> {
        let join = |high: u32, low: u32| (u64::from(high) << 32) | u64::from(low);
        let info = file_information(file)?;
        Ok(FileStamp {
            identity: FileIdentity {
                volume: u64::from(info.volume_serial_number),
                index: join(info.file_index_high, info.file_index_low),
            },
            len: join(info.file_size_high, info.file_size_low),
        })
    }

    pub(crate) fn mark_handle_for_deletion(file: &File) -> io::Result<()> {
        let info = FileDispositionInfo { delete_file: 1 };
        // SAFETY: `file.as_raw_handle()` is a valid open handle with `DELETE` access, and `info`
        // matches Win32 `FILE_DISPOSITION_INFO` layout for `FileDispositionInfo` (class 4).
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FILE_DISPOSITION_INFO_CLASS,
                (&info as *const FileDispositionInfo).cast::<c_void>(),
                std::mem::size_of::<FileDispositionInfo>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn open_pinned_dir(dir: &Path) -> io::Result<File> {
        let handle = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_NO_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(dir)?;
        let meta = handle.metadata()?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "directory cannot be a symlink or reparse point",
            ));
        }
        Ok(handle)
    }

    /// Walks `root` and every intermediate directory component, pinning each open directory handle
    /// without `FILE_SHARE_DELETE` so none can be renamed or swapped for a junction until the
    /// returned guard vector is dropped.
    pub(crate) fn pin_parent_chain<'a>(
        root: &Path,
        components: &'a [&'a str],
        create_intermediate: bool,
    ) -> io::Result<(Vec<File>, PathBuf, &'a str)> {
        if components.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty relative path",
            ));
        }
        let mut held = Vec::with_capacity(components.len());
        held.push(open_pinned_dir(root)?);
        let canonical_root = std::fs::canonicalize(root)?;
        let mut cur = canonical_root;
        for &comp in &components[..components.len() - 1] {
            validate_component(comp)?;
            cur.push(comp);
            if create_intermediate {
                match std::fs::create_dir(&cur) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(err),
                }
            }
            held.push(open_pinned_dir(&cur)?);
        }
        let leaf = components[components.len() - 1];
        validate_component(leaf)?;
        Ok((held, cur, leaf))
    }
}

#[cfg(windows)]
fn create_exclusive_file_in_dir(dir: &Path, component: &str) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    validate_component(component)?;
    let _pinned_dir = win_helpers::open_pinned_dir(dir)?;
    let path = dir.join(component);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(win_helpers::SHARE_READ_ONLY)
        .custom_flags(win_helpers::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & win_helpers::FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "created staging target is not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn create_exclusive_file_in_dir(dir: &Path, component: &str) -> io::Result<File> {
    validate_component(component)?;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dir.join(component))
}

#[cfg(windows)]
fn open_or_create_lock_file(dir: &Path, component: &str) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    validate_component(component)?;
    let _pinned_dir = win_helpers::open_pinned_dir(dir)?;
    let path = dir.join(component);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(win_helpers::SHARE_NO_DELETE)
        .custom_flags(win_helpers::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & win_helpers::FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "lock target is a symlink/reparse point or not a regular file",
        ));
    }
    reject_hard_linked(&file)?;
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
fn open_or_create_lock_file(dir: &Path, component: &str) -> io::Result<File> {
    validate_component(component)?;
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join(component))
}

#[cfg(unix)]
fn unlink_file_at(parent: BorrowedFd<'_>, component: &str) -> io::Result<()> {
    validate_component(component)?;
    let c_name = CString::new(component.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "component contains NUL"))?;
    // SAFETY: `parent` is a valid open directory fd and `c_name` is NUL-terminated.
    let rc = unsafe { libc::unlinkat(parent.as_raw_fd(), c_name.as_ptr(), 0) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// On Windows, pins every parent directory without `FILE_SHARE_DELETE` (preventing junction swaps),
/// opens the leaf without `FILE_FLAG_DELETE_ON_CLOSE`, validates that it is a non-reparse regular
/// file (and, when given, the exact `expected` file), and only AFTER validation marks the handle
/// for deletion via `SetFileInformationByHandle`.
#[cfg(windows)]
fn unlink_contained_file(
    root: &Path,
    components: &[&str],
    expected: Option<FileIdentity>,
) -> io::Result<()> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    let (_held_dirs, mut parent_path, leaf) =
        win_helpers::pin_parent_chain(root, components, false)?;
    parent_path.push(leaf);
    let handle = OpenOptions::new()
        .access_mode(win_helpers::DELETE_ACCESS)
        .share_mode(0)
        .custom_flags(win_helpers::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&parent_path)?;
    let meta = handle.metadata()?;
    if (meta.file_attributes() & win_helpers::FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to unlink non-regular file or reparse point",
        ));
    }
    if let Some(expected) = expected {
        if file_identity(&handle)? != expected {
            return Err(entry_mismatch_error());
        }
    }
    win_helpers::mark_handle_for_deletion(&handle)?;
    drop(handle);
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn unlink_contained_file(_root: &Path, _components: &[&str]) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "handle-relative unlink is unsupported on this platform",
    ))
}

/// Renames `src_components` inside `src_root` to `dst_components` inside `dst_root` while every
/// parent directory is pinned without `FILE_SHARE_DELETE`.
#[cfg(windows)]
fn rename_contained_file(
    src_root: &Path,
    src_components: &[&str],
    dst_root: &Path,
    dst_components: &[&str],
    create_dst_parent: bool,
) -> io::Result<()> {
    let (_held_src, mut src_path, src_leaf) =
        win_helpers::pin_parent_chain(src_root, src_components, false)?;
    let (_held_dst, mut dst_path, dst_leaf) =
        win_helpers::pin_parent_chain(dst_root, dst_components, create_dst_parent)?;
    src_path.push(src_leaf);
    dst_path.push(dst_leaf);
    std::fs::rename(&src_path, &dst_path)
}

#[cfg(not(any(unix, windows)))]
fn rename_contained_file(
    _src_root: &Path,
    _src_components: &[&str],
    _dst_root: &Path,
    _dst_components: &[&str],
    _create_dst_parent: bool,
) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "handle-relative rename is unsupported on this platform",
    ))
}

/// Walks `components` relative to `root` using `openat` + `O_NOFOLLOW` at every hop, returning an
/// open regular [`File`] handle that cannot be swapped by a concurrent symlink replacement.
#[cfg(unix)]
pub(crate) fn open_contained_file_nofollow(root: &Path, components: &[&str]) -> io::Result<File> {
    let (dir, leaf) = walk_to_parent_nofollow(open_dir_nofollow(root)?, components, false)?;
    open_file_at_nofollow(dir.as_fd(), leaf)
}

/// Opens a contained file on Windows by pinning every parent directory without `FILE_SHARE_DELETE`
/// (preventing concurrent rename or junction replacement), then opening the leaf with
/// `FILE_FLAG_OPEN_REPARSE_POINT` and verifying it is a non-reparse regular file before returning
/// that single validated [`File`] handle.
#[cfg(windows)]
pub(crate) fn open_contained_file_nofollow(root: &Path, components: &[&str]) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    let (_held_dirs, mut parent_path, leaf) =
        win_helpers::pin_parent_chain(root, components, false)?;
    parent_path.push(leaf);
    let file = OpenOptions::new()
        .read(true)
        .share_mode(win_helpers::SHARE_NO_DELETE)
        .custom_flags(win_helpers::FILE_FLAG_OPEN_REPARSE_POINT)
        .open(&parent_path)?;
    let meta = file.metadata()?;
    if (meta.file_attributes() & win_helpers::FILE_ATTRIBUTE_REPARSE_POINT) != 0 || !meta.is_file()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "target is a symlink/reparse point or not a regular file",
        ));
    }
    Ok(file)
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn open_contained_file_nofollow(_root: &Path, _components: &[&str]) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlink-safe handle-based file opening is unsupported on this platform",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn dir_handle_ignores_replaced_path_and_never_unlinks_substituted_entry() {
        let base = std::env::temp_dir().join(format!(
            "sg-assets-dir-handle-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let dir = base.join("dir");
        let outside = base.join("outside");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("entry"), b"OUTSIDE").unwrap();

        let handle = DirHandle::open(&dir).unwrap();
        handle.verify_attached().unwrap();
        let file = handle.create_exclusive("entry").unwrap();
        let swapped = handle.create_exclusive("swapped").unwrap();

        // Replace the directory path with a symlink: the handle keeps using the pinned directory.
        let moved = base.join("moved");
        fs::rename(&dir, &moved).unwrap();
        symlink(&outside, &dir).unwrap();
        assert!(is_symlink_error(&handle.verify_attached().unwrap_err()));
        let mut names: Vec<String> = handle
            .entries()
            .unwrap()
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        names.sort();
        assert_eq!(names, ["entry", "swapped"]);
        handle.unlink_open_file("entry", file).unwrap();
        assert!(!moved.join("entry").exists());
        assert_eq!(fs::read(outside.join("entry")).unwrap(), b"OUTSIDE");

        // A different regular file or a symlink under the same name must survive.
        let second_handle = handle.open_file(&["swapped"]).unwrap();
        fs::remove_file(moved.join("swapped")).unwrap();
        fs::write(moved.join("swapped"), b"REPLACEMENT").unwrap();
        assert!(handle.unlink_open_file("swapped", swapped).is_err());
        assert_eq!(fs::read(moved.join("swapped")).unwrap(), b"REPLACEMENT");
        fs::remove_file(moved.join("swapped")).unwrap();
        symlink(outside.join("entry"), moved.join("swapped")).unwrap();
        assert!(handle.unlink_open_file("swapped", second_handle).is_err());
        assert!(moved.join("swapped").is_symlink());

        // A real directory at the old path is still not the pinned one.
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        assert!(handle.verify_attached().is_err());

        fs::remove_dir_all(&base).unwrap();
    }
}
