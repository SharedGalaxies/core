//! Async HTTPS bundle & manifest fetcher backed by `reqwest` + `rustls-tls-webpki-roots`.
//!
//! Enforces strict transport security:
//! - Remote URLs MUST use `https://` verified against WebPKI roots (no OpenSSL).
//! - Embedded URL credentials (`user:pass@`) are always rejected.
//! - Redirects are capped (default 3), and HTTPS -> HTTP redirect downgrades are unconditionally
//!   forbidden even when `allow_loopback_http` is enabled.
//! - Plaintext `http://` is permitted ONLY when `FetchPolicy::allow_loopback_http` is `true` AND
//!   the authority host is strictly `127.0.0.1`, `[::1]`, or `localhost`.
//! - Bundle chunks stream directly to disk while computing SHA-256 and enforcing byte caps without
//!   buffering whole chunks in RAM.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::LOCATION;
use reqwest::redirect::Policy as RedirectPolicy;
use reqwest::{Certificate, Client, Response, StatusCode, Url};
use sha2::{Digest, Sha256};
use tokio::fs::File;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::time::Instant;

use crate::manifest::{validate_asset_url, MAX_BUNDLE_CHUNK_BYTES, MAX_MANIFEST_BYTES};

/// Spec §5 hard ceiling on HTTP redirects followed per fetch.
pub const MAX_REDIRECTS: usize = 3;

/// Default maximum HTTP redirects followed per fetch.
pub const DEFAULT_MAX_REDIRECTS: usize = MAX_REDIRECTS;

/// Transport, timeout, redirect, and byte-cap policy for [`AssetFetcher`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchPolicy {
    /// Permits plaintext `http://` strictly to `127.0.0.1`, `[::1]`, or `localhost`.
    pub allow_loopback_http: bool,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_manifest_bytes: usize,
    pub max_chunk_bytes: u64,
    pub max_redirects: usize,
}

impl Default for FetchPolicy {
    fn default() -> Self {
        Self {
            allow_loopback_http: false,
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(60),
            max_manifest_bytes: MAX_MANIFEST_BYTES,
            max_chunk_bytes: MAX_BUNDLE_CHUNK_BYTES,
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
    }
}

impl FetchPolicy {
    pub fn with_allow_loopback_http(mut self, allow: bool) -> Self {
        self.allow_loopback_http = allow;
        self
    }

    pub fn with_connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = timeout;
        self
    }

    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    pub fn with_max_manifest_bytes(mut self, max_bytes: usize) -> Self {
        self.max_manifest_bytes = max_bytes;
        self
    }

    pub fn with_max_chunk_bytes(mut self, max_bytes: u64) -> Self {
        self.max_chunk_bytes = max_bytes;
        self
    }

    pub fn with_max_redirects(mut self, max_redirects: usize) -> Self {
        self.max_redirects = max_redirects;
        self
    }
}

/// Metadata returned when streaming a remote chunk directly to a local file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedFile {
    pub size_bytes: u64,
    pub sha256: String,
}

/// Typed errors produced by [`AssetFetcher`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("invalid fetch policy: {0}")]
    InvalidPolicy(String),
    #[error("failed to initialize HTTP/TLS client: {0}")]
    ClientInit(String),
    #[error("URL `{url}` rejected by transport policy: {reason}")]
    DisallowedUrl { url: String, reason: String },
    #[error("HTTPS to HTTP redirect downgrade forbidden: `{from}` -> `{to}`")]
    HttpsDowngradeRedirect { from: String, to: String },
    #[error("exceeded maximum redirect hops ({max})")]
    TooManyRedirects { max: usize },
    #[error("invalid redirect response from `{url}`: {reason}")]
    InvalidRedirect { url: String, reason: String },
    #[error("request to `{url}` timed out")]
    Timeout { url: String },
    #[error("HTTP status {status} while fetching `{url}`")]
    HttpStatus { url: String, status: u16 },
    #[error("response from `{url}` exceeded maximum allowed size of {limit} bytes")]
    ResponseTooLarge {
        url: String,
        limit: u64,
        actual: Option<u64>,
    },
    #[error("network transport error while fetching `{url}`: {message}")]
    Transport { url: String, message: String },
    #[error("disk I/O error at `{}`: {message}", path.display())]
    Io { path: PathBuf, message: String },
}

/// Async HTTPS-first fetcher for manifests and `.tre` v5 bundle chunks.
#[derive(Clone, Debug)]
pub struct AssetFetcher {
    client: Client,
    policy: FetchPolicy,
}

impl AssetFetcher {
    /// Creates an [`AssetFetcher`] using `rustls` + WebPKI roots and the provided [`FetchPolicy`].
    pub fn new(policy: FetchPolicy) -> Result<Self, FetchError> {
        Self::with_extra_root_certs_pem(policy, &[])
    }

    /// Creates an [`AssetFetcher`] with additional PEM-encoded root CA certificates appended on top
    /// of the built-in WebPKI roots (useful for private CAs and loopback TLS integration tests).
    pub fn with_extra_root_certs_pem(
        policy: FetchPolicy,
        extra_root_certs_pem: &[&[u8]],
    ) -> Result<Self, FetchError> {
        if policy.max_redirects > MAX_REDIRECTS {
            return Err(FetchError::InvalidPolicy(format!(
                "max_redirects {} exceeds ceiling of {MAX_REDIRECTS}",
                policy.max_redirects
            )));
        }
        if policy.max_manifest_bytes == 0 || policy.max_manifest_bytes > MAX_MANIFEST_BYTES {
            return Err(FetchError::InvalidPolicy(format!(
                "max_manifest_bytes {} must be within 1..={MAX_MANIFEST_BYTES}",
                policy.max_manifest_bytes
            )));
        }
        if policy.max_chunk_bytes == 0 || policy.max_chunk_bytes > MAX_BUNDLE_CHUNK_BYTES {
            return Err(FetchError::InvalidPolicy(format!(
                "max_chunk_bytes {} must be within 1..={MAX_BUNDLE_CHUNK_BYTES}",
                policy.max_chunk_bytes
            )));
        }

        let mut builder = Client::builder()
            .use_rustls_tls()
            .redirect(RedirectPolicy::none())
            .connect_timeout(policy.connect_timeout)
            .no_proxy();

        for pem in extra_root_certs_pem {
            let cert =
                Certificate::from_pem(pem).map_err(|e| FetchError::ClientInit(e.to_string()))?;
            builder = builder.add_root_certificate(cert);
        }

        let client = builder
            .build()
            .map_err(|e| FetchError::ClientInit(e.to_string()))?;

        Ok(Self { client, policy })
    }

    pub fn policy(&self) -> &FetchPolicy {
        &self.policy
    }

    /// Validates an initial URL against this fetcher's [`FetchPolicy`].
    pub fn validate_url(&self, raw_url: &str) -> Result<Url, FetchError> {
        validate_fetch_url(raw_url, self.policy.allow_loopback_http)
    }

    /// Validates a redirect hop from `from` to `location` against this fetcher's [`FetchPolicy`],
    /// rejecting HTTPS -> HTTP downgrades unconditionally.
    pub fn validate_redirect(&self, from: &Url, location: &str) -> Result<Url, FetchError> {
        validate_redirect_target(from, location, self.policy.allow_loopback_http)
    }

    /// Fetches a signed manifest JSON document in memory, strictly enforcing
    /// `policy.max_manifest_bytes`, redirect limits, and `policy.request_timeout`.
    pub async fn fetch_manifest_bytes(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        let limit = self.policy.max_manifest_bytes as u64;
        let deadline = Instant::now() + self.policy.request_timeout;
        let (final_url, mut response) = self.send_with_redirects(url, deadline).await?;

        if let Some(content_len) = response.content_length() {
            if content_len > limit {
                return Err(FetchError::ResponseTooLarge {
                    url: final_url.to_string(),
                    limit,
                    actual: Some(content_len),
                });
            }
        }

        let capacity = response
            .content_length()
            .map(|n| {
                (n as usize)
                    .min(self.policy.max_manifest_bytes)
                    .min(64 * 1024)
            })
            .unwrap_or(0);
        let mut out = Vec::with_capacity(capacity);

        loop {
            let remaining = remaining_until(deadline, final_url.as_str())?;
            let next_chunk = tokio::time::timeout(remaining, response.chunk())
                .await
                .map_err(|_| FetchError::Timeout {
                    url: final_url.to_string(),
                })?
                .map_err(|e| FetchError::Transport {
                    url: final_url.to_string(),
                    message: e.to_string(),
                })?;

            let Some(chunk) = next_chunk else {
                break;
            };
            let new_len = out.len().saturating_add(chunk.len());
            if new_len as u64 > limit {
                return Err(FetchError::ResponseTooLarge {
                    url: final_url.to_string(),
                    limit,
                    actual: Some(new_len as u64),
                });
            }
            out.extend_from_slice(&chunk);
        }

        Ok(out)
    }

    /// Streams a bundle chunk directly to `dest_path` on disk while computing SHA-256 and
    /// enforcing `max_bytes.min(policy.max_chunk_bytes)` without buffering the chunk in RAM.
    ///
    /// URL validation, HTTP connection, and response header checks run BEFORE creating or
    /// truncating `dest_path`.
    ///
    /// Calls `on_progress(bytes_received, content_length)` after each received chunk.
    pub async fn fetch_chunk_to_file<F>(
        &self,
        url: &str,
        dest_path: &Path,
        max_bytes: u64,
        on_progress: F,
    ) -> Result<FetchedFile, FetchError>
    where
        F: FnMut(u64, Option<u64>),
    {
        let (final_url, response, deadline, limit) =
            self.prepare_chunk_request(url, max_bytes).await?;
        let file = File::create(dest_path)
            .await
            .map_err(|e| io_err(dest_path, e))?;
        self.stream_response_to_file(
            final_url,
            response,
            deadline,
            dest_path,
            file,
            limit,
            on_progress,
        )
        .await
    }

    /// Streams a bundle chunk directly into an already-opened, exclusively created staging `file`
    /// handle (avoiding any path reopen / symlink swap TOCTOU window).
    pub async fn fetch_chunk_to_open_file<F>(
        &self,
        url: &str,
        dest_path: &Path,
        file: File,
        max_bytes: u64,
        on_progress: F,
    ) -> Result<FetchedFile, FetchError>
    where
        F: FnMut(u64, Option<u64>),
    {
        let (final_url, response, deadline, limit) =
            self.prepare_chunk_request(url, max_bytes).await?;
        self.stream_response_to_file(
            final_url,
            response,
            deadline,
            dest_path,
            file,
            limit,
            on_progress,
        )
        .await
    }

    async fn prepare_chunk_request(
        &self,
        url: &str,
        max_bytes: u64,
    ) -> Result<(Url, Response, Instant, u64), FetchError> {
        let limit = max_bytes.min(self.policy.max_chunk_bytes);
        let deadline = Instant::now() + self.policy.request_timeout;
        let (final_url, response) = self.send_with_redirects(url, deadline).await?;
        if let Some(len) = response.content_length() {
            if len > limit {
                return Err(FetchError::ResponseTooLarge {
                    url: final_url.to_string(),
                    limit,
                    actual: Some(len),
                });
            }
        }
        Ok((final_url, response, deadline, limit))
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_response_to_file<F>(
        &self,
        final_url: Url,
        mut response: Response,
        deadline: Instant,
        dest_path: &Path,
        file: File,
        limit: u64,
        mut on_progress: F,
    ) -> Result<FetchedFile, FetchError>
    where
        F: FnMut(u64, Option<u64>),
    {
        let content_length = response.content_length();
        let mut writer = BufWriter::with_capacity(64 * 1024, file);
        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;

        loop {
            let remaining = remaining_until(deadline, final_url.as_str())?;
            let next_chunk = tokio::time::timeout(remaining, response.chunk())
                .await
                .map_err(|_| FetchError::Timeout {
                    url: final_url.to_string(),
                })?
                .map_err(|e| FetchError::Transport {
                    url: final_url.to_string(),
                    message: e.to_string(),
                })?;

            let Some(chunk) = next_chunk else {
                break;
            };
            let next_total = total_bytes.saturating_add(chunk.len() as u64);
            if next_total > limit {
                return Err(FetchError::ResponseTooLarge {
                    url: final_url.to_string(),
                    limit,
                    actual: Some(next_total),
                });
            }
            hasher.update(&chunk);
            writer
                .write_all(&chunk)
                .await
                .map_err(|e| io_err(dest_path, e))?;
            total_bytes = next_total;
            on_progress(total_bytes, content_length);
        }

        writer.flush().await.map_err(|e| io_err(dest_path, e))?;
        writer
            .into_inner()
            .sync_all()
            .await
            .map_err(|e| io_err(dest_path, e))?;

        let digest = hasher.finalize();
        let mut sha256 = String::with_capacity(64);
        for b in digest {
            let _ = write!(sha256, "{b:02x}");
        }

        Ok(FetchedFile {
            size_bytes: total_bytes,
            sha256,
        })
    }

    async fn send_with_redirects(
        &self,
        initial_url: &str,
        deadline: Instant,
    ) -> Result<(Url, Response), FetchError> {
        let mut current = self.validate_url(initial_url)?;
        let mut redirects_followed = 0usize;

        loop {
            let remaining = remaining_until(deadline, current.as_str())?;
            let response = tokio::time::timeout(remaining, self.client.get(current.clone()).send())
                .await
                .map_err(|_| FetchError::Timeout {
                    url: current.to_string(),
                })?
                .map_err(|e| FetchError::Transport {
                    url: current.to_string(),
                    message: e.to_string(),
                })?;

            let status = response.status();
            if is_redirect_status(status) {
                if redirects_followed >= self.policy.max_redirects {
                    return Err(FetchError::TooManyRedirects {
                        max: self.policy.max_redirects,
                    });
                }
                let location_header = response.headers().get(LOCATION).ok_or_else(|| {
                    FetchError::InvalidRedirect {
                        url: current.to_string(),
                        reason: format!("status {} missing Location header", status.as_u16()),
                    }
                })?;
                let location =
                    location_header
                        .to_str()
                        .map_err(|_| FetchError::InvalidRedirect {
                            url: current.to_string(),
                            reason: "non-ASCII Location header".into(),
                        })?;

                current = self.validate_redirect(&current, location)?;
                redirects_followed += 1;
                continue;
            }

            if status != StatusCode::OK {
                return Err(FetchError::HttpStatus {
                    url: current.to_string(),
                    status: status.as_u16(),
                });
            }

            return Ok((current, response));
        }
    }
}

/// Validates a raw URL string against the strict HTTPS-first transport policy.
pub fn validate_fetch_url(raw_url: &str, allow_loopback_http: bool) -> Result<Url, FetchError> {
    if !validate_asset_url(raw_url, allow_loopback_http) {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            reason: if raw_url.contains('@') {
                "URL credentials are forbidden".into()
            } else if raw_url.starts_with("http://") {
                if allow_loopback_http {
                    "plaintext http:// is only allowed for 127.0.0.1, [::1], or localhost".into()
                } else {
                    "plaintext http:// is disabled by policy (https:// required)".into()
                }
            } else {
                "invalid or disallowed scheme/authority".into()
            },
        });
    }

    let parsed = Url::parse(raw_url).map_err(|e| FetchError::DisallowedUrl {
        url: raw_url.to_owned(),
        reason: e.to_string(),
    })?;

    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            reason: "URL credentials are forbidden".into(),
        });
    }

    match parsed.scheme() {
        "https" => Ok(parsed),
        "http" if allow_loopback_http && is_strict_loopback_host(parsed.host_str()) => Ok(parsed),
        "http" => Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            reason: "plaintext http:// is only allowed for 127.0.0.1, [::1], or localhost".into(),
        }),
        other => Err(FetchError::DisallowedUrl {
            url: raw_url.to_owned(),
            reason: format!("unsupported scheme `{other}`"),
        }),
    }
}

/// Resolves `location` relative to `from` and validates that the redirect target obeys policy
/// and never downgrades from `https://` to plaintext `http://`.
pub fn validate_redirect_target(
    from: &Url,
    location: &str,
    allow_loopback_http: bool,
) -> Result<Url, FetchError> {
    if location.is_empty() || location.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return Err(FetchError::InvalidRedirect {
            url: from.to_string(),
            reason: "empty or invalid Location header".into(),
        });
    }

    let resolved = from
        .join(location)
        .map_err(|e| FetchError::InvalidRedirect {
            url: from.to_string(),
            reason: e.to_string(),
        })?;

    // Unconditionally forbid HTTPS -> HTTP downgrade, even on loopback.
    if from.scheme() == "https" && resolved.scheme() != "https" {
        return Err(FetchError::HttpsDowngradeRedirect {
            from: from.to_string(),
            to: resolved.to_string(),
        });
    }

    validate_fetch_url(resolved.as_str(), allow_loopback_http)
}

fn is_strict_loopback_host(host: Option<&str>) -> bool {
    matches!(host, Some("127.0.0.1" | "[::1]" | "localhost"))
}

fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn remaining_until(deadline: Instant, url: &str) -> Result<Duration, FetchError> {
    let now = Instant::now();
    if now >= deadline {
        Err(FetchError::Timeout {
            url: url.to_owned(),
        })
    } else {
        Ok(deadline - now)
    }
}

fn io_err(path: &Path, err: std::io::Error) -> FetchError {
    FetchError::Io {
        path: path.to_path_buf(),
        message: err.to_string(),
    }
}
