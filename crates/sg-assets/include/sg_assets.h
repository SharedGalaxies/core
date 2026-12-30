/*
 * sg_assets.h — Panic-safe C ABI for Shared Galaxies custom asset streaming (sg.client.capability.assets_stream.v1).
 *
 * All strings are UTF-8, NUL-terminated. Any non-NULL string returned via an out-parameter
 * (`*out_result_json` or `*out_error`) MUST be released with `sg_assets_string_free`.
 */

#ifndef SG_ASSETS_H
#define SG_ASSETS_H

#include <stdbool.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/** Opaque handle owning the content-addressed disk cache, HTTPS fetcher, and async runtime. */
typedef struct SgAssetsSettler SgAssetsSettler;

/**
 * Optional progress callback invoked during settlement with `percent` in `0..=100`.
 *
 * Threading: invoked strictly synchronously on the thread calling
 * `sg_assets_settle_with_progress`, and never after `sg_assets_settle_with_progress` returns.
 */
typedef void (*SgAssetsProgressCallback)(uint32_t percent, void *user_data);

/**
 * Creates a new settler backed by `cache_dir`.
 *
 * - `cache_dir`: NUL-terminated UTF-8 path to the local cache root (created if absent).
 * - `quota_bytes`: maximum byte quota for cached `.tre` blobs; pass `0` for the default 2 GiB.
 * - `allow_loopback_http`: when `true`, permits plaintext `http://` strictly to `127.0.0.1`,
 *   `[::1]`, or `localhost` for local dev/CI; remote non-loopback URLs always require `https://`.
 *
 * Returns `NULL` on error. Free the returned handle with `sg_assets_settler_free`.
 */
SgAssetsSettler *sg_assets_settler_new(
    const char *cache_dir,
    uint64_t quota_bytes,
    bool allow_loopback_http
);

/**
 * Synchronously fetches, verifies, caches, and pins all asset packs described in `request_json`.
 *
 * Expected `request_json` schema:
 * {
 *   "descriptors": [
 *     {
 *       "module_id": "lowlight.shared.assets.festival_wear.v1",
 *       "manifest_url": "https://cdn.lowlight.example/manifests/festival.json",
 *       "signature": "ed25519:<base64url-nopad-64bytes>",
 *       "origin_galaxy_id": "lowlight",
 *       "pinned_public_keys_b64": ["<base64url-nopad-32bytes>"],
 *       "optional": false
 *     }
 *   ],
 *   "pinned_keys": {
 *     "lowlight": ["<base64url-nopad-32bytes>"]
 *   }
 * }
 *
 * `optional` may be left out, and then counts as `false`. An optional pack that cannot be had in
 * time, or that clashes with another, is missing from `modules` and does not fail the call. Report
 * only the packs in `modules` as mounted.
 *
 * On success (`true`):
 * - `*out_result_json` receives a newly allocated JSON string matching `SettledSpaceAssets`:
 *   `{ "lease_id": <u64>, "modules": [{ "module_id", "origin_galaxy_id", "namespace_prefix", "local_tre_paths", "templates" }] }`
 * - `*out_error` (if non-NULL) is set to `NULL`.
 *
 * On failure (`false`):
 * - `*out_result_json` (if non-NULL) is set to `NULL`.
 * - `*out_error` (if non-NULL) receives a newly allocated error string.
 */
bool sg_assets_settle(
    SgAssetsSettler *settler,
    const char *request_json,
    uint64_t deadline_ms,
    char **out_result_json,
    char **out_error
);

/**
 * Same as `sg_assets_settle`, with an optional `on_progress` callback and `user_data` pointer.
 */
bool sg_assets_settle_with_progress(
    SgAssetsSettler *settler,
    const char *request_json,
    uint64_t deadline_ms,
    SgAssetsProgressCallback on_progress,
    void *user_data,
    char **out_result_json,
    char **out_error
);

/**
 * Releases an active mount lease (`lease_id` from `SettledSpaceAssets`) so its cached `.tre` blobs
 * become eligible for LRU eviction after unmounting from `TreeFile`.
 *
 * Returns `true` if the lease was active and released, `false` otherwise.
 */
bool sg_assets_release_lease(SgAssetsSettler *settler, uint64_t lease_id);

/** Frees a string previously returned via `*out_result_json` or `*out_error`. Safe on `NULL`. */
void sg_assets_string_free(char *ptr);

/** Destroys a settler handle created by `sg_assets_settler_new`. Safe on `NULL`. */
void sg_assets_settler_free(SgAssetsSettler *settler);

#ifdef __cplusplus
} /* extern "C" */
#endif

#endif /* SG_ASSETS_H */
