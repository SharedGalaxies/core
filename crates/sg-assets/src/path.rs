//! Anti-traversal asset path validation, per-galaxy namespace isolation, SWG extension allowlist,
//! and MSB-first IEEE 802.3 SWG CRC32 matching `client-tools` `Crc.cpp` and `sg-adapter-common`.

/// Maximum allowed byte length of any canonical or namespaced SWG virtual asset path.
pub const MAX_ASSET_PATH_LEN: usize = 240;

/// The data files a game client loads from its archives, by extension.
///
/// Everything a scene, a module or a wearable can be made of is here. Files that hold code or
/// change the client itself are not: executables, libraries, scripts, configuration, user
/// interface pages, and compiled or source shader programs (`vsh`, `psh`, `inc`). A pack's shaders
/// (`sht`) and effects (`eft`) use the shader programs every client has.
pub const ALLOWED_ASSET_EXTENSIONS: &[&str] = &[
    // Object templates, data tables, terrain environments, and every other plain IFF.
    "iff", "tab", // Appearances, meshes, skeletons and animations.
    "apt", "msh", "lod", "cmp", "mgn", "lmg", "sat", "skt", "lat", "ans", "ash", "spr", "swh",
    "ltn", "lsb", "prt", "pst", "sfp", "mkr", // Buildings and their interiors.
    "pob", "flr", "ilf", // Terrain and what stands on it.
    "trn", "ws", // Shaders, textures and colors.
    "sht", "eft", "dds", "tga", "trt", "pal", "plt", // Effects, sound and force feedback.
    "cef", "cdf", "snd", "wav", "mp3", "ffe", // Client text.
    "stf",
];

/// Classification of a dependency path referenced by a streamed file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DependencyScope {
    /// Internal asset of the same publisher (`shared/<origin_galaxy_id>/...`).
    Internal,
    /// Stock base asset expected to resolve from the client's local base archives.
    ExternalBase,
}

/// Errors produced when validating galaxy identifiers, bundle identifiers, namespaces, or paths.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PathError {
    #[error("invalid origin_galaxy_id `{0}`: must match ^[a-z0-9][a-z0-9_-]{{0,63}}$")]
    InvalidOriginGalaxyId(String),
    #[error("invalid bundle_id `{0}`: must match ^[a-z0-9][a-z0-9._-]{{0,63}}$")]
    InvalidBundleId(String),
    #[error("invalid namespace_prefix `{0}`: expected `shared/<origin_galaxy_id>/`")]
    InvalidNamespacePrefix(String),
    #[error("asset path must not be empty")]
    EmptyPath,
    #[error("asset path `{path}` length {len} exceeds maximum {max} bytes")]
    PathTooLong {
        path: String,
        len: usize,
        max: usize,
    },
    #[error("asset path `{0}` contains non-ASCII or control characters")]
    NonAsciiOrControl(String),
    #[error("asset path `{0}` contains uppercase ASCII characters")]
    UppercaseCharacter(String),
    #[error("asset path `{0}` contains forbidden separator, colon, or empty path component")]
    ForbiddenSeparatorOrChar(String),
    #[error("asset path `{0}` contains traversal segment `.` or `..`")]
    TraversalSegment(String),
    #[error("asset path `{path}` has missing or disallowed extension ({ext:?})")]
    DisallowedExtension { path: String, ext: Option<String> },
    #[error("asset path `{path}` escapes required namespace `{namespace_prefix}`")]
    EscapesNamespace {
        path: String,
        namespace_prefix: String,
    },
    #[error(
        "asset path `{path}` references another galaxy namespace outside `{namespace_prefix}`"
    )]
    CrossGalaxyReference {
        path: String,
        namespace_prefix: String,
    },
    #[error("canonical asset path `{0}` must not begin with reserved `shared/` prefix")]
    CanonicalUsesSharedPrefix(String),
}

/// Validates the identifier of an asset pack's publisher against `^[a-z0-9][a-z0-9_-]{0,63}$`.
///
/// A publisher is an Origin Galaxy or a creator of Shared Spaces and modules. Manifests and the C
/// ABI name either one `origin_galaxy_id`.
pub fn validate_origin_galaxy_id(id: &str) -> Result<(), PathError> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(PathError::InvalidOriginGalaxyId(id.to_owned()));
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(PathError::InvalidOriginGalaxyId(id.to_owned()));
    }
    if !bytes[1..]
        .iter()
        .all(|&b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
    {
        return Err(PathError::InvalidOriginGalaxyId(id.to_owned()));
    }
    Ok(())
}

/// Validates a bundle chunk identifier against `^[a-z0-9][a-z0-9._-]{0,63}$`.
pub fn validate_bundle_id(id: &str) -> Result<(), PathError> {
    let bytes = id.as_bytes();
    if bytes.is_empty() || bytes.len() > 64 {
        return Err(PathError::InvalidBundleId(id.to_owned()));
    }
    if !matches!(bytes[0], b'a'..=b'z' | b'0'..=b'9') {
        return Err(PathError::InvalidBundleId(id.to_owned()));
    }
    if !bytes[1..]
        .iter()
        .all(|&b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
    {
        return Err(PathError::InvalidBundleId(id.to_owned()));
    }
    Ok(())
}

/// Returns the isolated virtual namespace prefix `"shared/<origin_galaxy_id>/"`.
pub fn namespace_prefix_for(origin_galaxy_id: &str) -> Result<String, PathError> {
    validate_origin_galaxy_id(origin_galaxy_id)?;
    Ok(format!("shared/{origin_galaxy_id}/"))
}

/// Validates that `namespace_prefix` has the exact shape `"shared/<valid_origin_galaxy_id>/"`
/// and returns the embedded `origin_galaxy_id`.
pub fn parse_namespace_prefix(namespace_prefix: &str) -> Result<&str, PathError> {
    let Some(rest) = namespace_prefix.strip_prefix("shared/") else {
        return Err(PathError::InvalidNamespacePrefix(
            namespace_prefix.to_owned(),
        ));
    };
    let Some(origin_id) = rest.strip_suffix('/') else {
        return Err(PathError::InvalidNamespacePrefix(
            namespace_prefix.to_owned(),
        ));
    };
    validate_origin_galaxy_id(origin_id)
        .map_err(|_| PathError::InvalidNamespacePrefix(namespace_prefix.to_owned()))?;
    Ok(origin_id)
}

/// Returns `true` if `path` ends with a non-empty filename stem and a lowercase extension in
/// [`ALLOWED_ASSET_EXTENSIONS`].
pub fn is_allowed_asset_extension(path: &str) -> bool {
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty() && ALLOWED_ASSET_EXTENSIONS.contains(&ext)
}

/// Validates that `path` leads from the root to a file that a pack can hold or refer to.
pub(crate) fn validate_path_syntax(path: &str) -> Result<(), PathError> {
    if path.is_empty() {
        return Err(PathError::EmptyPath);
    }
    if path.len() > MAX_ASSET_PATH_LEN {
        return Err(PathError::PathTooLong {
            path: path.to_owned(),
            len: path.len(),
            max: MAX_ASSET_PATH_LEN,
        });
    }
    for b in path.bytes() {
        if !b.is_ascii() || b.is_ascii_control() {
            return Err(PathError::NonAsciiOrControl(path.to_owned()));
        }
        if b.is_ascii_uppercase() {
            return Err(PathError::UppercaseCharacter(path.to_owned()));
        }
        if !matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'/' | b'_' | b'-' | b'.') {
            return Err(PathError::ForbiddenSeparatorOrChar(path.to_owned()));
        }
    }
    if path.starts_with('/') || path.ends_with('/') || path.contains("//") || !path.contains('/') {
        return Err(PathError::ForbiddenSeparatorOrChar(path.to_owned()));
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err(PathError::ForbiddenSeparatorOrChar(path.to_owned()));
        }
        if segment == "." || segment == ".." {
            return Err(PathError::TraversalSegment(path.to_owned()));
        }
    }
    if !is_allowed_asset_extension(path) {
        let ext = path
            .rsplit('/')
            .next()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, e)| e.to_owned());
        return Err(PathError::DisallowedExtension {
            path: path.to_owned(),
            ext,
        });
    }
    Ok(())
}

/// Validates a canonical (unprefixed) SWG asset path such as
/// `object/tangible/wearables/robe/shared_festival.iff`.
pub fn validate_canonical_path(path: &str) -> Result<(), PathError> {
    validate_path_syntax(path)?;
    if path.starts_with("shared/") {
        return Err(PathError::CanonicalUsesSharedPrefix(path.to_owned()));
    }
    Ok(())
}

/// Validates that `path` is a safe, strictly namespaced virtual asset path under
/// `namespace_prefix` (`shared/<origin_galaxy_id>/...`).
pub fn validate_namespaced_path(path: &str, namespace_prefix: &str) -> Result<(), PathError> {
    parse_namespace_prefix(namespace_prefix)?;
    validate_path_syntax(path)?;
    let Some(relative) = path.strip_prefix(namespace_prefix) else {
        if path.starts_with("shared/") {
            return Err(PathError::CrossGalaxyReference {
                path: path.to_owned(),
                namespace_prefix: namespace_prefix.to_owned(),
            });
        }
        return Err(PathError::EscapesNamespace {
            path: path.to_owned(),
            namespace_prefix: namespace_prefix.to_owned(),
        });
    };
    if relative.is_empty() {
        return Err(PathError::EscapesNamespace {
            path: path.to_owned(),
            namespace_prefix: namespace_prefix.to_owned(),
        });
    }
    if relative.starts_with("shared/") {
        return Err(PathError::CanonicalUsesSharedPrefix(relative.to_owned()));
    }
    Ok(())
}

/// Validates a dependency entry inside a manifest file and classifies it as either an internal
/// dependency under `namespace_prefix` or an external stock base reference.
///
/// Cross-galaxy references (`shared/<other_galaxy>/...`) are rejected.
pub fn validate_dependency_path(
    dep: &str,
    namespace_prefix: &str,
) -> Result<DependencyScope, PathError> {
    parse_namespace_prefix(namespace_prefix)?;
    validate_path_syntax(dep)?;
    if dep.starts_with(namespace_prefix) {
        validate_namespaced_path(dep, namespace_prefix)?;
        Ok(DependencyScope::Internal)
    } else if dep.starts_with("shared/") {
        Err(PathError::CrossGalaxyReference {
            path: dep.to_owned(),
            namespace_prefix: namespace_prefix.to_owned(),
        })
    } else {
        Ok(DependencyScope::ExternalBase)
    }
}

/// Generates SWG's MSB-first IEEE 802.3 CRC32 lookup table (polynomial `0x04C11DB7`),
/// matching `client-tools` `sharedFoundation/Crc.cpp` and `sg_adapter_common::soe_udp`.
const fn generate_swg_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000_0000) != 0 {
                crc = (crc << 1) ^ 0x04C1_1DB7;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const SWG_CRC32_TABLE: [u32; 256] = generate_swg_crc32_table();

/// Computes SWG's MSB-first IEEE 802.3 CRC32 (init `0xFFFFFFFF`, xorout `0xFFFFFFFF`),
/// matching `Crc::calculate(const char *)` in `client-tools/src/.../Crc.cpp:65-75`.
pub const fn swg_crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0;
    while i < bytes.len() {
        let idx = ((crc >> 24) as u8 ^ bytes[i]) as usize;
        crc = (crc << 8) ^ SWG_CRC32_TABLE[idx];
        i += 1;
    }
    !crc
}

/// Computes SWG's normalized template CRC32 (ASCII lowercased, `\` converted to `/`),
/// matching `Crc::normalizeAndCalculate` and `sg_adapter_common::soe_udp::swg_crc32_normalized`.
pub fn swg_crc32_normalized(path: &str) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in path.as_bytes() {
        let normalized = match b {
            b'\\' => b'/',
            b'A'..=b'Z' => b.to_ascii_lowercase(),
            other => other,
        };
        let idx = ((crc >> 24) as u8 ^ normalized) as usize;
        crc = (crc << 8) ^ SWG_CRC32_TABLE[idx];
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_table_spot_checks_match_client_tools_crc_cpp() {
        // Exact entries from client-tools/src/.../sharedFoundation/src/shared/Crc.cpp
        assert_eq!(SWG_CRC32_TABLE[0], 0x0000_0000);
        assert_eq!(SWG_CRC32_TABLE[1], 0x04C1_1DB7);
        assert_eq!(SWG_CRC32_TABLE[2], 0x0982_3B6E);
        assert_eq!(SWG_CRC32_TABLE[255], 0xB1F7_40B4);
        assert_eq!(swg_crc32(b""), 0x0000_0000);
    }
}
