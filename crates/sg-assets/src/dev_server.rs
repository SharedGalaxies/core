//! Lightweight async HTTP/1.1 loopback-only static dev asset server.
//!
//! Serves `/manifests/<name>.json` and `/blobs/<sha256>.tre` from a local directory root with
//! `Content-Length`, strong SHA-256 `ETag`, `If-None-Match`, `Accept-Ranges: bytes`, single-range
//! `Range` (`206 Partial Content` / `416 Range Not Satisfiable`), and an atomic request counter
//! for zero-HTTP cache-hit verification in CI tests.

use std::fs;
use std::io::SeekFrom;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::builder::BuiltPack;

const MAX_REQUEST_HEAD_BYTES: usize = 16 * 1024;
const STREAM_BUF_BYTES: usize = 64 * 1024;

/// Errors produced by [`DevAssetServer`].
#[derive(Debug, thiserror::Error)]
pub enum DevServerError {
    #[error("dev asset server must bind strictly to a loopback address (got {0})")]
    NonLoopbackBind(SocketAddr),
    #[error("failed to bind dev asset server on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to query local_addr on dev asset server: {0}")]
    LocalAddr(#[source] std::io::Error),
    #[error("I/O error at `{}`: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// Filesystem paths written by [`DevAssetServer::stage_built_pack`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StagedPackPaths {
    pub manifest_path: PathBuf,
    pub blob_paths: Vec<PathBuf>,
}

/// Async loopback-only HTTP/1.1 static asset server for local development, demos, and CI tests.
pub struct DevAssetServer {
    local_addr: SocketAddr,
    root_dir: PathBuf,
    request_count: Arc<AtomicU64>,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl DevAssetServer {
    /// Binds a dev asset server on an ephemeral loopback port (`127.0.0.1:0`) serving `root_dir`.
    pub async fn bind_loopback(root_dir: impl Into<PathBuf>) -> Result<Self, DevServerError> {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        Self::bind(addr, root_dir).await
    }

    /// Binds a dev asset server on `addr` (which MUST be loopback) serving `root_dir`.
    pub async fn bind(
        addr: SocketAddr,
        root_dir: impl Into<PathBuf>,
    ) -> Result<Self, DevServerError> {
        if !addr.ip().is_loopback() {
            return Err(DevServerError::NonLoopbackBind(addr));
        }

        let root_dir = root_dir.into();
        let listener = TcpListener::bind(addr)
            .await
            .map_err(|source| DevServerError::Bind { addr, source })?;
        let local_addr = listener.local_addr().map_err(DevServerError::LocalAddr)?;

        let request_count = Arc::new(AtomicU64::new(0));
        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);

        let serve_root = root_dir.clone();
        let serve_counter = Arc::clone(&request_count);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = shutdown_rx.changed() => {
                        if changed.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _peer)) => {
                                let root = serve_root.clone();
                                let counter = Arc::clone(&serve_counter);
                                tokio::spawn(async move {
                                    let _ = handle_connection(stream, &root, &counter).await;
                                });
                            }
                            Err(err) => {
                                tracing::debug!(error = %err, "dev asset server accept error");
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(Self {
            local_addr,
            root_dir,
            request_count,
            shutdown_tx,
            task: Some(task),
        })
    }

    /// Writes a [`BuiltPack`] into `root_dir` using the server's expected layout:
    /// `<root_dir>/manifests/<manifest_name>.json` and `<root_dir>/blobs/<sha256>.tre`.
    pub fn stage_built_pack(
        root_dir: impl AsRef<Path>,
        manifest_name: &str,
        built: &BuiltPack,
    ) -> Result<StagedPackPaths, DevServerError> {
        let root = root_dir.as_ref();
        let manifests_dir = root.join("manifests");
        let blobs_dir = root.join("blobs");
        fs::create_dir_all(&manifests_dir).map_err(|source| DevServerError::Io {
            path: manifests_dir.clone(),
            source,
        })?;
        fs::create_dir_all(&blobs_dir).map_err(|source| DevServerError::Io {
            path: blobs_dir.clone(),
            source,
        })?;

        let mut blob_paths = Vec::with_capacity(built.chunks.len());
        for chunk in &built.chunks {
            let blob_path = blobs_dir.join(&chunk.filename);
            fs::write(&blob_path, &chunk.bytes).map_err(|source| DevServerError::Io {
                path: blob_path.clone(),
                source,
            })?;
            blob_paths.push(blob_path);
        }

        let clean_name = manifest_name.strip_suffix(".json").unwrap_or(manifest_name);
        let manifest_path = manifests_dir.join(format!("{clean_name}.json"));
        let json =
            built
                .signed_manifest
                .to_bounded_json_bytes()
                .map_err(|e| DevServerError::Io {
                    path: manifest_path.clone(),
                    source: std::io::Error::other(e.to_string()),
                })?;
        fs::write(&manifest_path, json).map_err(|source| DevServerError::Io {
            path: manifest_path.clone(),
            source,
        })?;

        Ok(StagedPackPaths {
            manifest_path,
            blob_paths,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Returns the HTTP base URL for this loopback server (e.g. `http://127.0.0.1:54321`).
    pub fn base_url(&self) -> String {
        match self.local_addr {
            SocketAddr::V4(v4) => format!("http://{}:{}", v4.ip(), v4.port()),
            SocketAddr::V6(v6) => format!("http://[{}]:{}", v6.ip(), v6.port()),
        }
    }

    /// Returns the URL for `/manifests/<name>.json`.
    pub fn manifest_url(&self, name: &str) -> String {
        let clean = name.strip_suffix(".json").unwrap_or(name);
        format!("{}/manifests/{clean}.json", self.base_url())
    }

    /// Returns the URL for `/blobs/<sha256>.tre`.
    pub fn blob_url(&self, sha256: &str) -> String {
        let clean = sha256.strip_suffix(".tre").unwrap_or(sha256);
        format!("{}/blobs/{clean}.tre", self.base_url())
    }

    /// Returns the total number of HTTP requests handled by this server since startup or reset.
    pub fn request_count(&self) -> u64 {
        self.request_count.load(Ordering::Relaxed)
    }

    /// Resets the HTTP request counter to zero.
    pub fn reset_request_count(&self) {
        self.request_count.store(0, Ordering::Relaxed);
    }

    /// Stops accepting new connections and awaits background task exit.
    pub async fn shutdown(mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

impl Drop for DevAssetServer {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn handle_connection(
    mut stream: TcpStream,
    root_dir: &Path,
    request_count: &AtomicU64,
) -> std::io::Result<()> {
    let head = match read_request_head(&mut stream).await? {
        Some(head) => head,
        None => return Ok(()),
    };

    request_count.fetch_add(1, Ordering::Relaxed);

    let head_str = match std::str::from_utf8(&head) {
        Ok(s) => s,
        Err(_) => {
            write_simple_response(&mut stream, 400, "Bad Request", b"invalid UTF-8 request")
                .await?;
            return Ok(());
        }
    };

    let mut lines = head_str.split("\r\n");
    let Some(request_line) = lines.next() else {
        write_simple_response(&mut stream, 400, "Bad Request", b"empty request").await?;
        return Ok(());
    };
    let mut parts = request_line.split_whitespace();
    let (Some(method), Some(raw_target), Some(version)) =
        (parts.next(), parts.next(), parts.next())
    else {
        write_simple_response(&mut stream, 400, "Bad Request", b"malformed request line").await?;
        return Ok(());
    };
    if !version.starts_with("HTTP/1.") {
        write_simple_response(
            &mut stream,
            505,
            "HTTP Version Not Supported",
            b"HTTP/1.x required",
        )
        .await?;
        return Ok(());
    }

    let is_head = match method {
        "GET" => false,
        "HEAD" => true,
        _ => {
            let resp = "HTTP/1.1 405 Method Not Allowed\r\nAllow: GET, HEAD\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            stream.write_all(resp.as_bytes()).await?;
            return Ok(());
        }
    };

    let mut range_header: Option<String> = None;
    let mut if_none_match: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name_lower = name.trim().to_ascii_lowercase();
            let value_trimmed = value.trim();
            if name_lower == "range" {
                range_header = Some(value_trimmed.to_owned());
            } else if name_lower == "if-none-match" {
                if_none_match = Some(value_trimmed.to_owned());
            }
        }
    }

    let path_only = raw_target.split(['?', '#']).next().unwrap_or("");
    let Some((std_file, content_type)) = resolve_route(root_dir, path_only) else {
        write_simple_response(&mut stream, 404, "Not Found", b"not found").await?;
        return Ok(());
    };

    let mut file = File::from_std(std_file);
    let meta = match file.metadata().await {
        Ok(m) if m.is_file() => m,
        _ => {
            write_simple_response(&mut stream, 404, "Not Found", b"not found").await?;
            return Ok(());
        }
    };
    let total_len = meta.len();
    let etag = compute_file_etag(&mut file).await?;

    if let Some(ref inm) = if_none_match {
        if inm.trim() == etag || inm.trim() == "*" {
            let resp = format!(
                "HTTP/1.1 304 Not Modified\r\nETag: {etag}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
            );
            stream.write_all(resp.as_bytes()).await?;
            return Ok(());
        }
    }

    if let Some(range_val) = range_header {
        match parse_single_byte_range(&range_val, total_len) {
            Some((start, end)) => {
                let len = end - start + 1;
                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\n\
                     Content-Type: {content_type}\r\n\
                     Content-Length: {len}\r\n\
                     Content-Range: bytes {start}-{end}/{total_len}\r\n\
                     Accept-Ranges: bytes\r\n\
                     ETag: {etag}\r\n\
                     Connection: close\r\n\r\n"
                );
                stream.write_all(header.as_bytes()).await?;
                if !is_head {
                    stream_file_range(&mut stream, &mut file, start, len).await?;
                }
            }
            None => {
                let resp = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\n\
                     Content-Range: bytes */{total_len}\r\n\
                     Content-Length: 0\r\n\
                     Connection: close\r\n\r\n"
                );
                stream.write_all(resp.as_bytes()).await?;
            }
        }
        return Ok(());
    }

    let header = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {total_len}\r\n\
         Accept-Ranges: bytes\r\n\
         ETag: {etag}\r\n\
         Connection: close\r\n\r\n"
    );
    stream.write_all(header.as_bytes()).await?;
    if !is_head {
        stream_file_range(&mut stream, &mut file, 0, total_len).await?;
    }
    Ok(())
}

async fn read_request_head(stream: &mut TcpStream) -> std::io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Ok(Some(buf))
            };
        }
        buf.extend_from_slice(&chunk[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            return Ok(Some(buf));
        }
        if buf.len() > MAX_REQUEST_HEAD_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request headers exceeded maximum size",
            ));
        }
    }
}

fn resolve_route(root_dir: &Path, path: &str) -> Option<(std::fs::File, &'static str)> {
    if path.contains("..") || path.contains('\\') || path.contains('\0') {
        return None;
    }

    if let Some(rest) = path.strip_prefix("/manifests/") {
        let stem = rest.strip_suffix(".json")?;
        if !is_safe_segment(stem) {
            return None;
        }
        let filename = format!("{stem}.json");
        if let Ok(primary) =
            crate::safe_fs::open_contained_file_nofollow(root_dir, &["manifests", &filename])
        {
            return Some((primary, "application/json"));
        }
        if stem == "manifest" {
            if let Ok(fallback) =
                crate::safe_fs::open_contained_file_nofollow(root_dir, &["manifest.json"])
            {
                return Some((fallback, "application/json"));
            }
        }
        return None;
    }

    if let Some(rest) = path.strip_prefix("/blobs/") {
        let stem = rest.strip_suffix(".tre")?;
        if !is_safe_segment(stem) {
            return None;
        }
        let filename = format!("{stem}.tre");
        if let Ok(blob_file) =
            crate::safe_fs::open_contained_file_nofollow(root_dir, &["blobs", &filename])
        {
            return Some((blob_file, "application/octet-stream"));
        }
    }

    None
}

fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 128
        && !segment.starts_with('.')
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn parse_single_byte_range(header: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header.strip_prefix("bytes=")?.trim();
    // Single byte range only.
    if spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    if start_str.is_empty() {
        // Suffix range: bytes=-N
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        Some((start, total_len - 1))
    } else if end_str.is_empty() {
        // Open-ended range: bytes=start-
        let start: u64 = start_str.parse().ok()?;
        if start >= total_len {
            return None;
        }
        Some((start, total_len - 1))
    } else {
        let start: u64 = start_str.parse().ok()?;
        let end: u64 = end_str.parse().ok()?;
        if start > end || start >= total_len {
            return None;
        }
        let clamped_end = end.min(total_len - 1);
        Some((start, clamped_end))
    }
}

async fn compute_file_etag(file: &mut File) -> std::io::Result<String> {
    file.seek(SeekFrom::Start(0)).await?;
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    let mut hasher = sha2::Sha256::new();
    use sha2::Digest as _;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(66);
    out.push('"');
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out.push('"');
    Ok(out)
}

async fn stream_file_range(
    stream: &mut TcpStream,
    file: &mut File,
    start: u64,
    len: u64,
) -> std::io::Result<()> {
    file.seek(SeekFrom::Start(start)).await?;
    let mut limited = file.take(len);
    let mut buf = vec![0u8; STREAM_BUF_BYTES];
    loop {
        let n = limited.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        stream.write_all(&buf[..n]).await?;
    }
    stream.flush().await
}

async fn write_simple_response(
    stream: &mut TcpStream,
    code: u16,
    reason: &str,
    body: &[u8],
) -> std::io::Result<()> {
    let header = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await
}
