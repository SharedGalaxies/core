//! References to the signed manifests that asset packs are streamed from.

use std::net::{Ipv4Addr, Ipv6Addr};

use serde::{Deserialize, Serialize};

/// Where an asset pack's signed stream manifest is published, and its signature (ADR-0004).
///
/// Holding one means the URL is a well-formed `https://` URL and a signature is present. Whoever
/// fetches the manifest must still check the signature against the bytes it receives.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "UncheckedManifestRef")]
pub struct SignedManifestRef {
    url: String,
    signature: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin_galaxy_id: Option<String>,
}

/// Why a stream manifest cannot be referenced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ManifestRefError {
    #[error("a stream manifest URL must be an `https://` URL with a host and no whitespace")]
    InvalidUrl,
    #[error("a stream manifest must have a signature without whitespace")]
    InvalidSignature,
}

impl SignedManifestRef {
    pub fn new(
        url: impl Into<String>,
        signature: impl Into<String>,
    ) -> Result<Self, ManifestRefError> {
        let (url, signature) = (url.into(), signature.into());
        if !is_https_url(&url) {
            return Err(ManifestRefError::InvalidUrl);
        }
        if signature.is_empty() || signature.contains(char::is_whitespace) {
            return Err(ManifestRefError::InvalidSignature);
        }
        Ok(Self {
            url,
            signature,
            origin_galaxy_id: None,
        })
    }

    /// Accepts `https://` URLs as well as plaintext `http://` URLs strictly targeting loopback
    /// (`127.0.0.1`, `[::1]`, or `localhost`) for local development and CI tests.
    pub fn new_loopback_http(
        url: impl Into<String>,
        signature: impl Into<String>,
    ) -> Result<Self, ManifestRefError> {
        let (url, signature) = (url.into(), signature.into());
        if !is_valid_manifest_url(&url, true) {
            return Err(ManifestRefError::InvalidUrl);
        }
        if signature.is_empty() || signature.contains(char::is_whitespace) {
            return Err(ManifestRefError::InvalidSignature);
        }
        Ok(Self {
            url,
            signature,
            origin_galaxy_id: None,
        })
    }

    /// Binds the expected Origin Galaxy signer for this stream manifest. Empty clears it.
    pub fn with_origin_galaxy_id(mut self, origin_galaxy_id: impl Into<String>) -> Self {
        let origin = origin_galaxy_id.into();
        self.origin_galaxy_id = (!origin.is_empty()).then_some(origin);
        self
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn signature(&self) -> &str {
        &self.signature
    }

    pub fn origin_galaxy_id(&self) -> Option<&str> {
        self.origin_galaxy_id.as_deref()
    }
}

#[derive(Deserialize)]
struct UncheckedManifestRef {
    url: String,
    signature: String,
    #[serde(default)]
    origin_galaxy_id: Option<String>,
}

impl TryFrom<UncheckedManifestRef> for SignedManifestRef {
    type Error = ManifestRefError;

    fn try_from(unchecked: UncheckedManifestRef) -> Result<Self, Self::Error> {
        let mut manifest = Self::new(unchecked.url, unchecked.signature)?;
        if let Some(origin) = unchecked.origin_galaxy_id {
            manifest = manifest.with_origin_galaxy_id(origin);
        }
        Ok(manifest)
    }
}

/// Validates a stream manifest or chunk URL according to the Shared Galaxies URL policy:
/// `https://host[:port][/path][?query][#fragment]`, or loopback `http://` when
/// `allow_loopback_http` is true. Credentials, whitespace, and control chars are refused.
pub fn is_valid_manifest_url(url: &str, allow_loopback_http: bool) -> bool {
    is_https_url(url) || (allow_loopback_http && is_loopback_http_url(url))
}

fn split_url_authority<'a>(rest: &'a str, url: &str) -> Option<&'a str> {
    if url.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    Some(authority)
}

/// Accepts `https://host[:port][/path][?query][#fragment]`, where the host is a DNS name, an IPv4
/// address or a bracketed IPv6 address. Credentials in the URL are refused.
fn is_https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some(authority) = split_url_authority(rest, url) else {
        return false;
    };
    let (valid_host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            return false;
        };
        (host.parse::<Ipv6Addr>().is_ok(), after)
    } else {
        let (host, port) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
        (is_ipv4_or_dns_name(host), port)
    };
    valid_host && is_valid_optional_port(port)
}

/// Accepts `http://host[:port][/path][?query][#fragment]` strictly when `host` is `127.0.0.1`,
/// `[::1]`, or `localhost`. Credentials in the URL are refused.
fn is_loopback_http_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let Some(authority) = split_url_authority(rest, url) else {
        return false;
    };
    let (valid_host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        let Some((host, after)) = bracketed.split_once(']') else {
            return false;
        };
        let is_loopback = host
            .parse::<Ipv6Addr>()
            .is_ok_and(|ip| ip == Ipv6Addr::LOCALHOST);
        (is_loopback, after)
    } else {
        let (host, port) = authority.split_at(authority.find(':').unwrap_or(authority.len()));
        (host == "127.0.0.1" || host == "localhost", port)
    };
    valid_host && is_valid_optional_port(port)
}

fn is_valid_optional_port(port: &str) -> bool {
    port.is_empty()
        || port.strip_prefix(':').is_some_and(|digits| {
            !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && digits.parse::<u16>().is_ok_and(|port| port != 0)
        })
}

/// A name whose last label is a number, decimal or hexadecimal, can only be an IPv4 address. URL
/// parsers disagree on forms like `127.1` or `0x7f000001`, so just the dotted decimal one counts.
fn is_ipv4_or_dns_name(host: &str) -> bool {
    let last = host.rsplit('.').next().unwrap_or_default();
    let hex = last.strip_prefix("0x").or_else(|| last.strip_prefix("0X"));
    let numeric = last.bytes().all(|b| b.is_ascii_digit())
        || hex.is_some_and(|digits| digits.bytes().all(|b| b.is_ascii_hexdigit()));
    if numeric {
        return host.parse::<Ipv4Addr>().is_ok();
    }
    // Letters, digits and inner hyphens, within the lengths of RFC 1035.
    host.len() <= 253
        && host.split('.').all(|label| {
            (1..=63).contains(&label.len())
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_stays_strictly_https_while_loopback_http_permits_only_loopback() {
        for loopback in [
            "http://127.0.0.1/manifest.json",
            "http://127.0.0.1:8780/manifests/festival.json",
            "http://[::1]/manifest.json",
            "http://[::1]:8780/manifests/festival.json",
            "http://localhost/manifest.json",
            "http://localhost:8780/manifests/festival.json",
        ] {
            assert_eq!(
                SignedManifestRef::new(loopback, "ed25519:sig"),
                Err(ManifestRefError::InvalidUrl),
                "new() must reject {loopback}"
            );
            let parsed = SignedManifestRef::new_loopback_http(loopback, "ed25519:sig")
                .unwrap_or_else(|e| panic!("new_loopback_http must accept {loopback}: {e}"));
            assert_eq!(parsed.url(), loopback);
        }

        // HTTPS URLs are also accepted by new_loopback_http.
        assert!(SignedManifestRef::new_loopback_http(
            "https://cdn.lowlight.example/manifest.json",
            "ed25519:sig"
        )
        .is_ok());

        for rejected in [
            "http://example.com/manifest.json",
            "http://127.0.0.2/manifest.json",
            "http://127.1/manifest.json",
            "http://0.0.0.0:8780/manifest.json",
            "http://[::2]:8780/manifest.json",
            "http://localhost.evil.com/manifest.json",
            "http://user:pass@127.0.0.1:8780/manifest.json",
            "http://127.0.0.1:0/manifest.json",
            "http://127.0.0.1:8780/manifest.json ",
            "ftp://127.0.0.1/manifest.json",
        ] {
            assert_eq!(
                SignedManifestRef::new_loopback_http(rejected, "ed25519:sig"),
                Err(ManifestRefError::InvalidUrl),
                "new_loopback_http must reject {rejected}"
            );
        }

        assert_eq!(
            SignedManifestRef::new_loopback_http("http://127.0.0.1:8780/m.json", ""),
            Err(ManifestRefError::InvalidSignature)
        );
        assert_eq!(
            SignedManifestRef::new_loopback_http("http://127.0.0.1:8780/m.json", "bad sig"),
            Err(ManifestRefError::InvalidSignature)
        );
    }
}
