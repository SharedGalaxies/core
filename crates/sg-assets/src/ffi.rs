//! Panic-safe C ABI facade for native C++ clients (`client-tools`).
//!
//! Public C declarations live in `crates/sg-assets/include/sg_assets.h`.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;
use std::time::Duration;

use serde::Deserialize;

use crate::cache::{AssetCache, CacheConfig, DEFAULT_CACHE_QUOTA_BYTES};
use crate::fetcher::{AssetFetcher, FetchPolicy};
use crate::manifest::{decode_verifying_key, ManifestTrustStore};
use crate::settler::{AssetSettler, SettleOptions, SettleProgress, StreamManifestDescriptor};

/// Optional C progress callback invoked with `(percent_0_to_100, user_data)` during settlement.
///
/// Invoked strictly synchronously on the thread calling `sg_assets_settle_with_progress`, and
/// never after `sg_assets_settle_with_progress` returns.
pub type SgAssetsProgressCallback = Option<unsafe extern "C" fn(u32, *mut c_void)>;

/// Opaque handle owning the disk cache, HTTPS fetcher, and async runtime for C/C++ callers.
pub struct SgAssetsSettler {
    runtime: tokio::runtime::Runtime,
    settler: AssetSettler,
}

#[derive(Debug, Deserialize)]
struct FfiSettleRequest {
    descriptors: Vec<FfiDescriptor>,
    #[serde(default)]
    pinned_keys: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    required_template_roots: Option<BTreeMap<String, Vec<String>>>,
    #[serde(default)]
    now_unix: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct FfiDescriptor {
    #[serde(rename = "module_id", alias = "moduleId")]
    pack_id: String,
    #[serde(alias = "manifestUrl")]
    manifest_url: String,
    signature: String,
    #[serde(default, alias = "originGalaxyId")]
    origin_galaxy_id: Option<String>,
    #[serde(default, alias = "pinnedPublicKeysB64")]
    pinned_public_keys_b64: Vec<String>,
    /// The client can enter without this pack.
    #[serde(default)]
    optional: bool,
}

/// Creates a new opaque [`SgAssetsSettler`] handle backed by `cache_dir`.
///
/// Passing `quota_bytes == 0` selects [`DEFAULT_CACHE_QUOTA_BYTES`] (2 GiB).
/// Returns `NULL` if `cache_dir` is null/invalid UTF-8 or cache/TLS/runtime initialization fails.
///
/// # Safety
/// `cache_dir` must be a valid NUL-terminated UTF-8 C string (or null, which returns `NULL`).
#[no_mangle]
pub unsafe extern "C" fn sg_assets_settler_new(
    cache_dir: *const c_char,
    quota_bytes: u64,
    allow_loopback_http: bool,
) -> *mut SgAssetsSettler {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if cache_dir.is_null() {
            return ptr::null_mut();
        }
        let Ok(cache_dir_str) = CStr::from_ptr(cache_dir).to_str() else {
            return ptr::null_mut();
        };
        if cache_dir_str.is_empty() {
            return ptr::null_mut();
        }

        let effective_quota = if quota_bytes == 0 {
            DEFAULT_CACHE_QUOTA_BYTES
        } else {
            quota_bytes
        };
        let cache = match AssetCache::open(
            CacheConfig::new(cache_dir_str).with_quota_bytes(effective_quota),
        ) {
            Ok(cache) => cache,
            Err(_) => return ptr::null_mut(),
        };

        let policy = FetchPolicy::default().with_allow_loopback_http(allow_loopback_http);
        let fetcher = match AssetFetcher::new(policy) {
            Ok(fetcher) => fetcher,
            Err(_) => return ptr::null_mut(),
        };

        let runtime = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("sg-assets-ffi")
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(_) => return ptr::null_mut(),
        };

        let settler = AssetSettler::new(cache, fetcher);
        Box::into_raw(Box::new(SgAssetsSettler { runtime, settler }))
    }));

    result.unwrap_or(ptr::null_mut())
}

/// Synchronously settles all descriptors in `request_json` within `deadline_ms`.
///
/// On success returns `true`, writes a newly allocated JSON string to `*out_result_json`, and
/// leaves `*out_error` as `NULL`. On failure returns `false`, leaves `*out_result_json` as
/// `NULL`, and writes an allocated error description to `*out_error` (if non-null).
///
/// Caller owns any non-null strings written to `*out_result_json` / `*out_error` and MUST free
/// them with [`sg_assets_string_free`].
///
/// # Safety
/// `settler` must be a live handle returned by [`sg_assets_settler_new`]; `request_json` must be a
/// valid NUL-terminated UTF-8 string; `out_result_json` and `out_error` (when non-null) must be
/// valid writable pointers.
#[no_mangle]
pub unsafe extern "C" fn sg_assets_settle(
    settler: *mut SgAssetsSettler,
    request_json: *const c_char,
    deadline_ms: u64,
    out_result_json: *mut *mut c_char,
    out_error: *mut *mut c_char,
) -> bool {
    sg_assets_settle_with_progress(
        settler,
        request_json,
        deadline_ms,
        None,
        ptr::null_mut(),
        out_result_json,
        out_error,
    )
}

/// Synchronously settles all descriptors in `request_json` within `deadline_ms`, optionally
/// invoking `on_progress(percent, user_data)` with live progress updates (`0..=100`).
///
/// # Safety
/// Same invariants as [`sg_assets_settle`]. If `on_progress` is non-null, it and `user_data`
/// must remain valid for the duration of this call; callbacks execute strictly synchronously on
/// the calling thread and never after this function returns.
#[no_mangle]
pub unsafe extern "C" fn sg_assets_settle_with_progress(
    settler: *mut SgAssetsSettler,
    request_json: *const c_char,
    deadline_ms: u64,
    on_progress: SgAssetsProgressCallback,
    user_data: *mut c_void,
    out_result_json: *mut *mut c_char,
    out_error: *mut *mut c_char,
) -> bool {
    if !out_result_json.is_null() {
        *out_result_json = ptr::null_mut();
    }
    if !out_error.is_null() {
        *out_error = ptr::null_mut();
    }

    let outcome = catch_unwind(AssertUnwindSafe(|| {
        if settler.is_null() {
            return Err("settler handle must not be null".to_owned());
        }
        if request_json.is_null() {
            return Err("request_json must not be null".to_owned());
        }
        if out_result_json.is_null() {
            return Err("out_result_json must not be null".to_owned());
        }
        if deadline_ms == 0 {
            return Err("deadline_ms must be greater than zero".to_owned());
        }

        let req_str = CStr::from_ptr(request_json)
            .to_str()
            .map_err(|e| format!("request_json is not valid UTF-8: {e}"))?;
        let req: FfiSettleRequest = serde_json::from_str(req_str)
            .map_err(|e| format!("failed to parse request_json: {e}"))?;

        let mut trust_store = ManifestTrustStore::empty();
        for (origin, keys_b64) in &req.pinned_keys {
            for encoded in keys_b64 {
                let key = decode_verifying_key(encoded)
                    .map_err(|e| format!("invalid pinned key for origin `{origin}`: {e}"))?;
                trust_store
                    .pin_origin_key(origin.clone(), key)
                    .map_err(|e| format!("invalid origin `{origin}` in pinned_keys: {e}"))?;
            }
        }

        let mut descriptors = Vec::with_capacity(req.descriptors.len());
        let required: BTreeSet<_> = (req.descriptors.iter())
            .filter(|desc| !desc.optional)
            .map(|desc| desc.pack_id.clone())
            .collect();
        let mut optional = Vec::new();
        for desc in req.descriptors {
            if !desc.pinned_public_keys_b64.is_empty() {
                let Some(origin) = desc.origin_galaxy_id.as_deref() else {
                    return Err(format!(
                        "descriptor `{}` supplied pinned_public_keys_b64 without origin_galaxy_id",
                        desc.pack_id
                    ));
                };
                for encoded in &desc.pinned_public_keys_b64 {
                    let key = decode_verifying_key(encoded).map_err(|e| {
                        format!("invalid pinned key on descriptor `{}`: {e}", desc.pack_id)
                    })?;
                    trust_store.pin_origin_key(origin, key).map_err(|e| {
                        format!(
                            "invalid origin_galaxy_id `{origin}` on descriptor `{}`: {e}",
                            desc.pack_id
                        )
                    })?;
                }
            }
            if desc.optional && !required.contains(&desc.pack_id) {
                optional.push(desc.pack_id.clone());
            }
            descriptors.push(StreamManifestDescriptor {
                pack_id: desc.pack_id,
                manifest_url: desc.manifest_url,
                signature: desc.signature,
                origin_galaxy_id: desc.origin_galaxy_id,
            });
        }

        let mut options = SettleOptions::default().with_optional_packs(optional);
        if let Some(now_unix) = req.now_unix {
            options = options.with_now_unix(now_unix);
        }
        if let Some(roots) = req.required_template_roots {
            options = options.with_required_template_roots(roots);
        }

        let handle = &*settler;
        let settled = handle
            .runtime
            .block_on(handle.settler.settle_with_local_progress(
                &descriptors,
                &trust_store,
                Duration::from_millis(deadline_ms),
                options,
                on_progress.is_some(),
                |progress: SettleProgress| {
                    if let Some(cb) = on_progress {
                        cb(progress.percent, user_data);
                    }
                },
            ))
            .map_err(|e| e.to_string())?;

        serde_json::to_string(&settled).map_err(|e| format!("failed to serialize result JSON: {e}"))
    }));

    match outcome {
        Ok(Ok(json)) => {
            *out_result_json = into_c_string(json);
            true
        }
        Ok(Err(err_msg)) => {
            if !out_error.is_null() {
                *out_error = into_c_string(err_msg);
            }
            false
        }
        Err(_) => {
            if !out_error.is_null() {
                *out_error = into_c_string("internal panic in sg_assets_settle".to_owned());
            }
            false
        }
    }
}

/// Releases an active mount lease returned inside `SettledSpaceAssets::lease_id`.
///
/// Returns `true` if `lease_id` was active and released, or `false` if `settler` is null or the
/// lease was unknown/already released.
///
/// # Safety
/// `settler` must be null or a live handle returned by [`sg_assets_settler_new`].
#[no_mangle]
pub unsafe extern "C" fn sg_assets_release_lease(
    settler: *mut SgAssetsSettler,
    lease_id: u64,
) -> bool {
    let result = catch_unwind(AssertUnwindSafe(|| {
        if settler.is_null() {
            return false;
        }
        (&*settler).settler.release_lease(lease_id)
    }));
    result.unwrap_or(false)
}

/// Frees a NUL-terminated string allocated by `sg_assets_*` (`*out_result_json` / `*out_error`).
///
/// Passing `NULL` is a safe no-op.
///
/// # Safety
/// `ptr` must be null or a pointer previously allocated by `sg_assets_*` and not yet freed.
#[no_mangle]
pub unsafe extern "C" fn sg_assets_string_free(ptr: *mut c_char) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !ptr.is_null() {
            drop(CString::from_raw(ptr));
        }
    }));
}

/// Destroys a settler handle created by [`sg_assets_settler_new`] and shuts down its runtime.
///
/// Passing `NULL` is a safe no-op.
///
/// # Safety
/// `settler` must be null or a live handle returned by [`sg_assets_settler_new`] that is not
/// concurrently in use on another thread.
#[no_mangle]
pub unsafe extern "C" fn sg_assets_settler_free(settler: *mut SgAssetsSettler) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if !settler.is_null() {
            drop(Box::from_raw(settler));
        }
    }));
}

fn into_c_string(s: String) -> *mut c_char {
    let sanitized = if s.as_bytes().contains(&0) {
        s.replace('\0', " ")
    } else {
        s
    };
    CString::new(sanitized)
        .expect("interior NUL bytes sanitized above")
        .into_raw()
}
