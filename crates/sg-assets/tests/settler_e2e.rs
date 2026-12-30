use std::collections::BTreeMap;
use std::ffi::{c_char, c_void, CStr, CString};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sg_assets::ffi::{
    sg_assets_release_lease, sg_assets_settle, sg_assets_settle_with_progress,
    sg_assets_settler_free, sg_assets_settler_new, sg_assets_string_free,
};
use sg_assets::{
    encode_verifying_key, validate_fetch_url, validate_redirect_target, AssetCache, AssetFetcher,
    AssetSettler, BuiltPack, BundleBuildConfig, BundleBuilder, CacheConfig, CacheError,
    DevAssetServer, DevServerError, FetchError, FetchPolicy, ManifestError, ManifestSigner,
    ManifestTemplateKind, ManifestTrustStore, SettleError, SettleOptions, SettleProgress,
    SettledSpaceAssets, StreamManifestDescriptor, TreCompression, TreV5Reader, MAX_LEASE_DIGESTS,
    MAX_REDIRECTS,
};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("sg-assets-e2e-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Test Root CA + signed loopback leaf certificate (valid 2020-01-01..2099-12-31,
/// SAN: IP:127.0.0.1, DNS:localhost) used exclusively to verify real TLS HTTPS->HTTP
/// redirect downgrade rejection in-process.
const TEST_LOOPBACK_CA_PEM: &[u8] = b"\
-----BEGIN CERTIFICATE-----\n\
MIIC5zCCAc+gAwIBAgIBATANBgkqhkiG9w0BAQsFADAUMRIwEAYDVQQDDAkxMjcu\n\
MC4wLjEwIBcNMjAwMTAxMDAwMDAwWhgPMjA5OTEyMzEyMzU5NTlaMBQxEjAQBgNV\n\
BAMMCTEyNy4wLjAuMTCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAOeo\n\
mheBQ3OQWCPpKiWS8NyVLxgUf0X0cuyYPjEEtiaCxDTX9wPz7vYvff3lIRMwy2O6\n\
w6KpYRRj5Hoa/EpCvydil59yPrapnZMqgoiRnsl3Y2rPAh2srcDsdO9iQn+62fhS\n\
urhvYTVz3KFrnLiQDQvR1sikK5zXhXhoM+p5nLrHxC92aGixV/yfK90nIjEQlRga\n\
W9eQdgGi/CNtDRjzvzFBZR5HXR/TW+c07mo9WWh/X++XRkY2mDvaPYy5QGQYEp7d\n\
T355wWaTJ3EtgWCWi83WiWbNmG0ivfUVKrlabj1Z7EWENofss1J+eBpmbeV1mcw9\n\
wivfcKXluSm2WK8wn58CAwEAAaNCMEAwDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8B\n\
Af8EBAMCAQYwHQYDVR0OBBYEFNzOGDEW4/7wKSyhTvtdccEWUbE6MA0GCSqGSIb3\n\
DQEBCwUAA4IBAQAAmN+RRayM7ZnbDSAngy1HTmpFSfd7B/s/aq/VSENztNblzU5C\n\
3A+NapNHMi91MCmvo3shTMdK/T01inqgW/CBLtUCDZhxoDJ5taXE7IvFEMO3Ge8k\n\
yGkYhGbxGF5wliLIoBNetjPh0wSGQcqHW1EYWi603+L7G/YbvsYWuY1S+OpeN0aW\n\
Ov6I/4PmwykEI1Mb7WgK0qBWb/HRh9KtCeiOyhFyIkJcRVQZcJQ+LoyLOxzBRLZb\n\
pZeMIELTFuIVw8nRH/G53rTJiAc699yCxdP7RwYw543SnFT4DxBEfnJJFrd9SR6r\n\
CTgzgJ/kEqlJ20qMY3LtftcExCexhNBnDFYA\n\
-----END CERTIFICATE-----\n";

const TEST_LOOPBACK_LEAF_PEM: &[u8] = b"\
-----BEGIN CERTIFICATE-----\n\
MIIC9jCCAd6gAwIBAgIBAjANBgkqhkiG9w0BAQsFADAUMRIwEAYDVQQDDAkxMjcu\n\
MC4wLjEwIBcNMjAwMTAxMDAwMDAwWhgPMjA5OTEyMzEyMzU5NTlaMBQxEjAQBgNV\n\
BAMMCTEyNy4wLjAuMTCCASIwDQYJKoZIhvcNAQEBBQADggEPADCCAQoCggEBAJ+6\n\
R6IP+a3vLzGvROyWInAr0lkb/bkCq3qLAfydVe6ll7WYSNDHbmLOBgeDkn02gFo1\n\
CRbmsv53C6d46GO4noy4bCdfKC/93CTKhFrDf0RgE4jkpzpzrcjuKz270dsLMjs+\n\
5YVYw1TeZ9x3M64VaW3fsRXT9KhhHWWUD5FcBKqUAksQUro/eF1nSRNuSP6BzqPE\n\
l8mXXEGHu+hOXTKLq+zQKVWnNdr4Z8uwaxTPh1Yu0ot6shXdHg8eMOqps5U5/OKB\n\
1cz3FMK7HdZr2uEWX1mKX9oRqvFQQSi8to6hQ0uWuddrTjG8XaXJfhKYLLctwCm9\n\
a5/E9Yx2F3IyhwUVQH0CAwEAAaNRME8wDAYDVR0TAQH/BAIwADAOBgNVHQ8BAf8E\n\
BAMCBaAwEwYDVR0lBAwwCgYIKwYBBQUHAwEwGgYDVR0RBBMwEYcEfwAAAYIJbG9j\n\
YWxob3N0MA0GCSqGSIb3DQEBCwUAA4IBAQDMoR1lnasuuhGshVUCRpxPYCZYtwUe\n\
WskewvRpCnRGTWU7h0fKrXThPKAP5n0K0nlp2vJasOzgvkyOKM7TuHSCJ9CAKbvQ\n\
ssBS//k8Q0z6rZdXVGcVkGOhGqqMcwbVonnxIf91QYZvsW9XaPQG3sEKqCZwCYHC\n\
BmSS1PmNOO64jxghZCtPlL+h5KQYBM5tHeAQAHHMGb2/lw2lCglRoT7cYonrhTzZ\n\
6pird/4pG+r+nVHgUx4/wiosfVf5qSwf+REulcjx5NgDsgDOzrQtORA+joJ0jEHD\n\
kMotVAhTa5T86ccVUdjKtKFWOygMvQFTKRFOcZ9x4gFVueF0R7JYFMuV\n\
-----END CERTIFICATE-----\n";

const TEST_LOOPBACK_LEAF_KEY_PEM: &[u8] = b"\
-----BEGIN PRIVATE KEY-----\n\
MIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQCfukeiD/mt7y8x\n\
r0TsliJwK9JZG/25Aqt6iwH8nVXupZe1mEjQx25izgYHg5J9NoBaNQkW5rL+dwun\n\
eOhjuJ6MuGwnXygv/dwkyoRaw39EYBOI5Kc6c63I7is9u9HbCzI7PuWFWMNU3mfc\n\
dzOuFWlt37EV0/SoYR1llA+RXASqlAJLEFK6P3hdZ0kTbkj+gc6jxJfJl1xBh7vo\n\
Tl0yi6vs0ClVpzXa+GfLsGsUz4dWLtKLerIV3R4PHjDqqbOVOfzigdXM9xTCux3W\n\
a9rhFl9Zil/aEarxUEEovLaOoUNLlrnXa04xvF2lyX4SmCy3LcApvWufxPWMdhdy\n\
MocFFUB9AgMBAAECggEAZqDtN98l4TFG1Ji2I4GP3Rz7CdBnZQGnJpS8kRCSz0TM\n\
xpxzZNpPPeL8ksViUVu8ermK/pD6v2/EKDYSs0hDb01sCJwmmTd2xJjvE9Z7JnbI\n\
9nNcU71SE0GcvQy6GREHlHOkS9qtnxFMEKbyqM8PL87D3K+Uir/jgInyusYyJVry\n\
M10lqT5pBVJCxi5RPiktYRgZDrZnc264CTyjAJ7V1uZiFV4Q2rjAAo0Xthm3pwU4\n\
WDjXby5lA55cisjG2KnZCUjo4WP2fMm0rwYINI+ooTVcMv2XgaWLlTy+OzpE1GT0\n\
SIE9qupqiyICcbAsmdDbjpHyE73bfccAZC5qG9lArQKBgQDUmLHi9LZyiorPdhVH\n\
DRIBgJ/4AiZFmbpxR+9S9vrtXHmQlPiI0iXeDFMu6iZgEZG30oBmMbVVK6FBkB5Y\n\
iGby2ChyXGAFOH3x5rqEFOhf+jyw4r0SHeN03CwH7ZZFFceo6NgiUWYlC4xly2bJ\n\
kQ8ROoW74AxkhB6R1JEYvw52mwKBgQDAVmirDl9xlv69AkQj6xZTnQDBIEWjOcsF\n\
YbTG8yEu+YL29iTp+3r7ur/P13XylcNaqFZMjDR0AEQSo1NiYqTWTzrTc7jSGK32\n\
A1yMJCgITcbD/ivOjgDZiQ9VK4SR2IoBY9m/LkG5dZtGOn7IfMxKzyhQTzJWMqI5\n\
rqLSOW8KxwKBgEFFVDAjA7Ts9is1zNiQmbueWv7Q4iEyTnyjIkYtj+K6JpSOODQB\n\
mSCwVgWsW/XYzw1J8qPtlQe+KncvoTF7R2g9l0VtOQnBS2Gufgs5RBLbiDCinHvo\n\
c0IYqugQOLejNTaVrm3y4dJz1joWlctC3wZiGlcRNZzSt3P8eEPJvM4LAoGAL530\n\
4cx4IqYQQPjrp7zO1Tp8clOsCeIH+jgbSlns8DVDkCKWNvtUkjfEvw8Hm1wqdipQ\n\
2zimz8U1FSwsO6JSTuBknu76ZcFIaCyi3+sfohanS+SEMeoEGdcN3bcdZgInAHsY\n\
8HTiPqj4HSXkN3x2E1tADsncm2yDryYmF0eyzwcCgYA0mS8BKNrJxswuev0Mm1ut\n\
4dgOde/wetnG3rWVS9QMiaNV1aekI7gujq0xyKYmBBpp6XBh051R8y1nlzEpCOe0\n\
BFlnxaqRmH4pNua//RTLJPi680OTyw+ffV9cmnkfKby++Enzk2AOF7B8zsAW/AyT\n\
tUejEvDZEbm31tsBuOP30Q==\n\
-----END PRIVATE KEY-----\n";

fn make_iff_chunk(tag: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(tag);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn make_iff_form(form_type: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    let payload_len: usize = 4 + children.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(8 + payload_len);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&(payload_len as u32).to_be_bytes());
    out.extend_from_slice(form_type);
    for child in children {
        out.extend_from_slice(child);
    }
    out
}

/// An IFF that names the given files where the client reads such names in this kind of file.
fn make_string_ref_iff(form_type: &[u8; 4], refs: &[&str], pad_len: usize) -> Vec<u8> {
    let mut chunks: Vec<Vec<u8>> = refs
        .iter()
        .map(|path| {
            let name = [path.as_bytes(), b"\0"].concat();
            match form_type {
                b"SHOT" if path.starts_with("object/") => {
                    make_iff_form(b"DERV", &[make_iff_chunk(b"XXXX", &name)])
                }
                b"SHOT" => {
                    let parameter = [b"appearanceFilename\0\x01", name.as_slice()].concat();
                    make_iff_chunk(b"XXXX", &parameter)
                }
                b"MESH" => make_iff_form(b"SPS ", &[make_iff_chunk(b"NAME", &name)]),
                _ => make_iff_chunk(b"NAME", &name),
            }
        })
        .collect();
    if pad_len > 0 {
        // Pseudo-random incompressible payload so chunk splitting is deterministic.
        let mut pad = Vec::with_capacity(pad_len);
        let mut x: u32 = 0x1234_5678 ^ (pad_len as u32);
        for _ in 0..pad_len {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            pad.push((x >> 16) as u8);
        }
        chunks.push(make_iff_chunk(b"DATA", &pad));
    }
    make_iff_form(form_type, &chunks)
}

fn pseudo_random_bytes(seed: u32, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let mut x = seed;
    for _ in 0..len {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        out.push((x >> 24) as u8);
    }
    out
}

fn sha256_hex_bytes(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Builds a multi-chunk signed pack with two independent template dependency trees plus an
/// unreferenced orphan file, spread across multiple `.tre` v5 chunks.
fn build_multi_chunk_pack(base_url: &str, signer: &ManifestSigner) -> BuiltPack {
    let mut config = BundleBuildConfig::new(
        "lowlight.shared.assets.festival_wear.v1",
        "lowlight",
        format!("{base_url}/blobs"),
        1_766_500_000,
    );
    config.allow_loopback_http = true;
    config.file_compression = TreCompression::None;
    config.toc_compression = TreCompression::None;
    config.name_block_compression = TreCompression::None;
    // Force chunk splitting so each ~2.5 KiB asset group lands in its own chunk.
    config.max_chunk_bytes = 3_200;

    let mut builder = BundleBuilder::new(config).expect("bundle builder");

    // Template A (wearable): iff -> apt -> msh -> dds (plus stock base ref).
    let robe_iff = make_string_ref_iff(
        b"SHOT",
        &[
            "object/tangible/wearables/robe/shared_robe_base.iff",
            "appearance/festival_robe.apt",
        ],
        600,
    );
    let robe_apt = make_string_ref_iff(b"APT ", &["appearance/mesh/festival_robe_l0.msh"], 600);
    let robe_msh = make_string_ref_iff(b"MESH", &["texture/festival_robe.dds"], 1_400);
    let robe_dds = pseudo_random_bytes(0xAA01, 2_000);

    // Template B (unused hat) -> isolated texture in a separate chunk.
    let hat_iff = make_string_ref_iff(b"SHOT", &["texture/unused_hat.dds"], 600);
    let hat_dds = pseudo_random_bytes(0xBB02, 2_200);

    // Unreferenced orphan texture (not reachable from either template) in its own chunk.
    let orphan_dds = pseudo_random_bytes(0xCC03, 2_400);

    builder
        .add_template(
            "object/tangible/wearables/robe/shared_festival.iff",
            ManifestTemplateKind::Wearable,
            robe_iff,
        )
        .unwrap();
    builder
        .add_file("appearance/festival_robe.apt", robe_apt)
        .unwrap();
    builder
        .add_file("appearance/mesh/festival_robe_l0.msh", robe_msh)
        .unwrap();
    builder
        .add_file("texture/festival_robe.dds", robe_dds)
        .unwrap();
    builder
        .add_template(
            "object/tangible/wearables/hat/shared_unused_hat.iff",
            ManifestTemplateKind::Wearable,
            hat_iff,
        )
        .unwrap();
    builder.add_file("texture/unused_hat.dds", hat_dds).unwrap();
    builder
        .add_file("texture/zz_orphan_unused.dds", orphan_dds)
        .unwrap();

    let built = builder.build(signer).expect("build multi-chunk pack");
    assert!(
        built.chunks.len() >= 4,
        "expected >= 4 chunks for selective closure test, got {}",
        built.chunks.len()
    );
    built
}

#[tokio::test]
async fn multi_chunk_transitive_closure_and_zero_http_cache_hit() {
    let srv_dir = TempDir::new("srv-closure");
    let cache_dir = TempDir::new("cache-closure");

    let server = DevAssetServer::bind_loopback(srv_dir.path())
        .await
        .expect("bind dev server");

    let signer = ManifestSigner::from_seed([0x11; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).expect("stage built pack");

    let manifest = &built.signed_manifest.manifest;
    let orphan_file = manifest
        .files
        .iter()
        .find(|f| f.path.ends_with("zz_orphan_unused.dds"))
        .expect("orphan file");
    let orphan_chunk = manifest
        .bundles
        .iter()
        .find(|b| b.id == orphan_file.bundle_id)
        .expect("orphan chunk");
    let hat_tex = manifest
        .files
        .iter()
        .find(|f| f.path.ends_with("unused_hat.dds"))
        .expect("hat tex");
    let hat_chunk = manifest
        .bundles
        .iter()
        .find(|b| b.id == hat_tex.bundle_id)
        .expect("hat chunk");

    let trust_store = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();
    let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).expect("open cache");
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache.clone(), fetcher);

    let descriptor = StreamManifestDescriptor {
        pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
        manifest_url: server.manifest_url("festival"),
        signature: built.signed_manifest.signature.clone(),
        origin_galaxy_id: None,
    };

    // Pass duplicate descriptor AND request only the robe template root to verify both
    // descriptor deduplication and selective transitive dependency closure.
    let progress_events = Arc::new(Mutex::new(Vec::<SettleProgress>::new()));
    let events_clone = Arc::clone(&progress_events);
    let mut roots = BTreeMap::new();
    roots.insert(
        "lowlight.shared.assets.festival_wear.v1".to_owned(),
        vec!["shared/lowlight/object/tangible/wearables/robe/shared_festival.iff".to_owned()],
    );

    let settled = settler
        .settle_with_options(
            &[descriptor.clone(), descriptor.clone()],
            &trust_store,
            Duration::from_secs(10),
            SettleOptions::default()
                .with_now_unix(1_766_500_010)
                .with_required_template_roots(roots.clone())
                .with_progress_callback(Arc::new(move |p| {
                    events_clone.lock().unwrap().push(p);
                })),
        )
        .await
        .expect("first settle succeeds");

    assert_ne!(settled.lease_id, 0);
    assert_eq!(settled.packs.len(), 1);
    let pack = &settled.packs[0];
    assert_eq!(pack.pack_id, "lowlight.shared.assets.festival_wear.v1");
    assert_eq!(pack.origin_galaxy_id, "lowlight");
    assert_eq!(pack.namespace_prefix, "shared/lowlight/");
    assert_eq!(pack.templates.len(), 1);
    assert_eq!(
        pack.templates[0].canonical_path,
        "object/tangible/wearables/robe/shared_festival.iff"
    );

    // Only chunks required by robe's transitive closure should have been downloaded & cached;
    // neither the orphan chunk nor the unrequested hat texture chunk (when distinct) is fetched.
    assert!(
        !cache.contains_blob(&orphan_chunk.sha256),
        "orphan chunk must not be downloaded"
    );
    let robe_closure = manifest
        .transitive_closure(&["shared/lowlight/object/tangible/wearables/robe/shared_festival.iff"])
        .unwrap();
    let robe_bundle_ids: std::collections::BTreeSet<&str> =
        robe_closure.iter().map(|f| f.bundle_id.as_str()).collect();
    assert_eq!(pack.local_tre_paths.len(), robe_bundle_ids.len());
    if !robe_bundle_ids.contains(hat_chunk.id.as_str()) {
        assert!(
            !cache.contains_blob(&hat_chunk.sha256),
            "unrequested hat chunk must not be downloaded"
        );
    }

    // Every mounted .tre path exists on disk and parses cleanly as a namespaced .tre v5 archive.
    for path in &pack.local_tre_paths {
        let bytes = fs::read(path).expect("read cached .tre");
        let reader = TreV5Reader::parse(&bytes, "shared/lowlight/").expect("valid .tre v5");
        assert!(!reader.entries().is_empty());
    }

    // Progress callback reached 100%.
    let events = progress_events.lock().unwrap();
    assert!(!events.is_empty());
    assert_eq!(events.last().unwrap().percent, 100);

    // Exact HTTP request count: 1 manifest + N required chunks.
    assert_eq!(server.request_count(), 1 + robe_bundle_ids.len() as u64);

    // Second settle for the exact same roots must hit AssetCache with ZERO HTTP requests!
    server.reset_request_count();
    let settled_again = settler
        .settle_with_options(
            &[descriptor.clone()],
            &trust_store,
            Duration::from_secs(10),
            SettleOptions::default()
                .with_now_unix(1_766_500_020)
                .with_required_template_roots(roots),
        )
        .await
        .expect("second settle succeeds from cache");

    assert_eq!(
        server.request_count(),
        0,
        "second settle must make zero HTTP requests"
    );
    assert_ne!(settled_again.lease_id, settled.lease_id);
    assert_eq!(settled_again.packs, settled.packs);
    assert_eq!(cache.stats().active_leases, 2);

    // Without a selection every file is settled, also those that no template leads to: scenes,
    // sounds and texts are used by name.
    let settled_all = settler
        .settle_with_options(
            &[descriptor],
            &trust_store,
            Duration::from_secs(10),
            SettleOptions::default().with_now_unix(1_766_500_030),
        )
        .await
        .expect("default settle succeeds");
    assert_eq!(settled_all.packs[0].templates.len(), 2);
    assert_eq!(
        settled_all.packs[0].local_tre_paths.len(),
        manifest.bundles.len()
    );
    assert!(cache.contains_blob(&orphan_chunk.sha256));

    assert!(settler.release_lease(settled.lease_id));
    assert!(settler.release_lease(settled_again.lease_id));
    assert!(settler.release_lease(settled_all.lease_id));
    assert_eq!(cache.stats().active_leases, 0);
    assert_eq!(cache.stats().pinned_blob_count, 0);

    server.shutdown().await;
}

#[tokio::test]
async fn atomic_failures_corrupt_chunk_bad_sig_https_downgrade_and_oversized() {
    let signer = ManifestSigner::from_seed([0x22; 32]);
    let trust_store = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();

    // --- Case 1: Corrupted chunk byte fails atomically without polluting AssetCache ---
    {
        let srv_dir = TempDir::new("srv-corrupt");
        let cache_dir = TempDir::new("cache-corrupt");
        let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();

        let built = build_multi_chunk_pack(&server.base_url(), &signer);
        let staged =
            DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).expect("stage");

        // Corrupt the first chunk file on disk by flipping 1 bit.
        let mut corrupt_bytes = fs::read(&staged.blob_paths[0]).unwrap();
        let last = corrupt_bytes.len() - 1;
        corrupt_bytes[last] ^= 0x01;
        fs::write(&staged.blob_paths[0], corrupt_bytes).unwrap();

        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        let fetcher =
            AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
        let settler = AssetSettler::new(cache.clone(), fetcher);

        let desc = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: server.manifest_url("festival"),
            signature: built.signed_manifest.signature.clone(),
            origin_galaxy_id: None,
        };

        let err = settler
            .settle_with_options(
                &[desc],
                &trust_store,
                Duration::from_secs(10),
                SettleOptions::default().with_now_unix(1_766_500_010),
            )
            .await
            .expect_err("corrupted chunk must fail settlement");
        assert!(
            matches!(err, SettleError::ChunkDigestMismatch { .. }),
            "expected ChunkDigestMismatch, got {err:?}"
        );
        assert_eq!(
            cache.stats().blob_count,
            0,
            "failed settle must not pollute AssetCache with any blobs"
        );
        assert_eq!(
            cache.stats().manifest_count,
            0,
            "failed settle must not pollute AssetCache with manifests"
        );
        assert_eq!(
            cache.stats().active_leases,
            0,
            "failed settle must release all partial leases"
        );
        assert_eq!(cache.stats().pinned_blob_count, 0);
        // No leftover staging files in tmp/.
        assert_eq!(
            fs::read_dir(cache_dir.path().join("tmp")).unwrap().count(),
            0
        );
        server.shutdown().await;
    }

    // --- Case 2: Swapped manifest signature rejected before fetching any blobs ---
    {
        let srv_dir = TempDir::new("srv-badsig");
        let cache_dir = TempDir::new("cache-badsig");
        let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();

        let built = build_multi_chunk_pack(&server.base_url(), &signer);
        DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        let fetcher =
            AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
        let settler = AssetSettler::new(cache.clone(), fetcher);

        // Descriptor expects a different signature than the manifest served by the CDN.
        let other_signer = ManifestSigner::from_seed([0x33; 32]);
        let other_signed = other_signer
            .sign_with_options(built.signed_manifest.manifest.clone(), true)
            .unwrap();

        let desc = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: server.manifest_url("festival"),
            signature: other_signed.signature,
            origin_galaxy_id: None,
        };

        let err = settler
            .settle(&[desc], &trust_store, Duration::from_secs(10))
            .await
            .expect_err("swapped signature must fail");
        assert!(
            matches!(err, SettleError::Manifest(ManifestError::SignatureMismatch)),
            "expected SignatureMismatch, got {err:?}"
        );
        assert_eq!(cache.stats().blob_count, 0);
        assert_eq!(cache.stats().manifest_count, 0);
        assert_eq!(cache.stats().active_leases, 0);
        server.shutdown().await;
    }

    // --- Case 3: Real TLS HTTPS -> HTTP redirect downgrade rejected atomically ---
    {
        let cache_dir = TempDir::new("cache-downgrade");
        let tls_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let tls_addr = tls_listener.local_addr().unwrap();

        let certs: Vec<CertificateDer<'static>> =
            CertificateDer::pem_slice_iter(TEST_LOOPBACK_LEAF_PEM)
                .collect::<Result<Vec<_>, _>>()
                .expect("parse test leaf cert");
        let key =
            PrivateKeyDer::from_pem_slice(TEST_LOOPBACK_LEAF_KEY_PEM).expect("parse test key");
        let server_cfg = rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .expect("build rustls ServerConfig");
        let acceptor = TlsAcceptor::from(Arc::new(server_cfg));

        let redirect_task = tokio::spawn(async move {
            if let Ok((tcp, _)) = tls_listener.accept().await {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    let mut req_buf = [0u8; 2048];
                    let _ = tls.read(&mut req_buf).await;
                    let response = format!(
                        "HTTP/1.1 302 Found\r\n\
                         Location: http://127.0.0.1:{}/manifests/festival.json\r\n\
                         Content-Length: 0\r\n\
                         Connection: close\r\n\r\n",
                        tls_addr.port()
                    );
                    let _ = tls.write_all(response.as_bytes()).await;
                    let _ = tls.shutdown().await;
                }
            }
        });

        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        let fetcher = AssetFetcher::with_extra_root_certs_pem(
            // Even with allow_loopback_http = true, HTTPS -> HTTP downgrade MUST fail!
            FetchPolicy::default().with_allow_loopback_http(true),
            &[TEST_LOOPBACK_CA_PEM],
        )
        .expect("init fetcher with test CA");
        let settler = AssetSettler::new(cache.clone(), fetcher);

        let desc = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: format!("https://127.0.0.1:{}/manifests/festival.json", tls_addr.port()),
            signature: "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            origin_galaxy_id: None,
        };

        let err = settler
            .settle(&[desc], &trust_store, Duration::from_secs(10))
            .await
            .expect_err("HTTPS -> HTTP redirect downgrade must fail");
        assert!(
            matches!(
                err,
                SettleError::Fetch(FetchError::HttpsDowngradeRedirect { .. })
            ),
            "expected HttpsDowngradeRedirect, got {err:?}"
        );
        assert_eq!(cache.stats().blob_count, 0);
        assert_eq!(cache.stats().manifest_count, 0);
        assert_eq!(cache.stats().active_leases, 0);
        let _ = redirect_task.await;
    }

    // --- Case 4: Oversized chunk exceeding max_chunk_bytes aborts early without polluting cache ---
    {
        let srv_dir = TempDir::new("srv-oversized");
        let cache_dir = TempDir::new("cache-oversized");
        let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();

        let built = build_multi_chunk_pack(&server.base_url(), &signer);
        DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        // Set max_chunk_bytes smaller than the built chunks.
        let fetcher = AssetFetcher::new(
            FetchPolicy::default()
                .with_allow_loopback_http(true)
                .with_max_chunk_bytes(512),
        )
        .unwrap();
        let settler = AssetSettler::new(cache.clone(), fetcher);

        let desc = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: server.manifest_url("festival"),
            signature: built.signed_manifest.signature.clone(),
            origin_galaxy_id: None,
        };

        let err = settler
            .settle(&[desc], &trust_store, Duration::from_secs(10))
            .await
            .expect_err("chunk exceeding max_chunk_bytes must fail");
        assert!(
            matches!(err, SettleError::Fetch(FetchError::ResponseTooLarge { .. })),
            "expected ResponseTooLarge, got {err:?}"
        );
        assert_eq!(cache.stats().blob_count, 0);
        assert_eq!(cache.stats().active_leases, 0);
        server.shutdown().await;
    }

    // --- Case 5: Streaming server exceeding max_chunk_bytes without Content-Length aborts early ---
    {
        let cache_dir = TempDir::new("cache-stream-cap");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let stream_task = tokio::spawn(async move {
            if let Ok((mut tcp, _)) = listener.accept().await {
                let mut req = [0u8; 1024];
                let _ = tcp.read(&mut req).await;
                // Omit Content-Length and stream 4 KiB > 1 KiB cap.
                let _ = tcp
                    .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n")
                    .await;
                let payload = vec![0xABu8; 4096];
                let _ = tcp.write_all(&payload).await;
            }
        });

        let _cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        let fetcher = AssetFetcher::new(
            FetchPolicy::default()
                .with_allow_loopback_http(true)
                .with_max_chunk_bytes(1024),
        )
        .unwrap();
        let dest = cache_dir.path().join("oversized.tre");
        let err = fetcher
            .fetch_chunk_to_file(
                &format!("http://127.0.0.1:{}/blobs/big.tre", addr.port()),
                &dest,
                1024,
                |_, _| {},
            )
            .await
            .expect_err("oversized stream must abort early");
        assert!(
            matches!(err, FetchError::ResponseTooLarge { limit: 1024, .. }),
            "expected ResponseTooLarge, got {err:?}"
        );
        assert_eq!(
            fs::read_dir(cache_dir.path().join("tmp")).unwrap().count(),
            0
        );
        let _ = stream_task.await;
    }

    // --- Case 6: Redirect loop exceeding max_redirects (3) fails with TooManyRedirects ---
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let loop_task = tokio::spawn(async move {
            for hop in 0..5 {
                if let Ok((mut tcp, _)) = listener.accept().await {
                    let mut req = [0u8; 1024];
                    let _ = tcp.read(&mut req).await;
                    let resp = format!(
                        "HTTP/1.1 302 Found\r\nLocation: /hop-{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        hop + 1
                    );
                    let _ = tcp.write_all(resp.as_bytes()).await;
                }
            }
        });

        let fetcher =
            AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
        let err = fetcher
            .fetch_manifest_bytes(&format!("http://127.0.0.1:{}/hop-0", addr.port()))
            .await
            .expect_err("redirect loop must fail");
        assert_eq!(err, FetchError::TooManyRedirects { max: 3 });
        loop_task.abort();
    }

    // --- Case 7: Conflicting descriptors for the same pack_id rejected ---
    {
        let cache_dir = TempDir::new("cache-conflict");
        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        let fetcher =
            AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
        let settler = AssetSettler::new(cache, fetcher);
        let d1 = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: "http://127.0.0.1:9999/manifests/a.json".into(),
            signature: "ed25519:sig-a".into(),
            origin_galaxy_id: None,
        };
        let d2 = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: "http://127.0.0.1:9999/manifests/b.json".into(),
            signature: "ed25519:sig-b".into(),
            origin_galaxy_id: None,
        };
        let err = settler
            .settle(&[d1, d2], &trust_store, Duration::from_secs(5))
            .await
            .expect_err("conflicting descriptors must fail");
        assert!(matches!(err, SettleError::ConflictingDescriptor { .. }));
    }

    // --- Case 8: Deadline timeout fails cleanly ---
    {
        let cache_dir = TempDir::new("cache-timeout");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stall_task = tokio::spawn(async move {
            if let Ok((_tcp, _)) = listener.accept().await {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });

        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        let fetcher =
            AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
        let settler = AssetSettler::new(cache.clone(), fetcher);
        let desc = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: format!("http://127.0.0.1:{}/manifests/slow.json", addr.port()),
            signature: "ed25519:sig".into(),
            origin_galaxy_id: None,
        };
        let err = settler
            .settle(&[desc], &trust_store, Duration::from_millis(120))
            .await
            .expect_err("stalled server must exceed deadline");
        assert!(matches!(err, SettleError::DeadlineExceeded { .. }));
        assert_eq!(cache.stats().active_leases, 0);
        stall_task.abort();
    }
}

#[test]
fn lru_eviction_and_pinned_mount_lease_quota_refusal() {
    let dir = TempDir::new("cache-lru");
    // Quota fits two 500-byte blobs (1100 bytes total), not three.
    let cache =
        AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_100)).expect("open cache");

    let blob_a = pseudo_random_bytes(1, 500);
    let blob_b = pseudo_random_bytes(2, 500);
    let blob_c = pseudo_random_bytes(3, 500);
    let sha_a = sha256_hex_bytes(&blob_a);
    let sha_b = sha256_hex_bytes(&blob_b);
    let sha_c = sha256_hex_bytes(&blob_c);

    let path_a = cache.put_blob_bytes(&sha_a, &blob_a).expect("put A");
    let path_b = cache.put_blob_bytes(&sha_b, &blob_b).expect("put B");
    assert!(path_a.starts_with(dir.path().join("blobs").join(&sha_a[0..2])));
    assert!(path_b.is_file());

    // Touch A so B becomes the least-recently-used blob.
    assert_eq!(cache.get_blob(&sha_a), Some(path_a.clone()));

    // Inserting C must evict B (LRU) and retain A and C.
    let path_c = cache.put_blob_bytes(&sha_c, &blob_c).expect("put C");
    assert!(path_c.is_file());
    assert!(cache.contains_blob(&sha_a));
    assert!(!cache.contains_blob(&sha_b));
    assert!(!path_b.exists());
    assert!(cache.contains_blob(&sha_c));
    assert_eq!(cache.stats().blob_bytes, 1_000);

    // Pin BOTH A and C under an active MountLease.
    let lease = cache
        .acquire_lease(&[sha_a.clone(), sha_c.clone()])
        .expect("acquire lease");
    assert_eq!(cache.stats().active_leases, 1);
    assert_eq!(cache.stats().pinned_blob_count, 2);
    assert_eq!(cache.stats().pinned_blob_bytes, 1_000);

    // Inserting B must now fail with QuotaExceeded WITHOUT evicting A or C.
    let err = cache
        .put_blob_bytes(&sha_b, &blob_b)
        .expect_err("pinned blobs must prevent eviction");
    assert!(
        matches!(
            err,
            CacheError::QuotaExceeded {
                required: 500,
                quota: 1_100,
                pinned_bytes: 1_000,
                ..
            }
        ),
        "expected QuotaExceeded, got {err:?}"
    );
    assert!(cache.contains_blob(&sha_a));
    assert!(cache.contains_blob(&sha_c));
    assert!(!cache.contains_blob(&sha_b));

    // Releasing the lease unpins A and C so inserting B now succeeds by evicting the LRU blob.
    assert!(cache.release_lease(lease.lease_id));
    assert!(!cache.release_lease(lease.lease_id));
    assert_eq!(cache.stats().active_leases, 0);
    assert_eq!(cache.stats().pinned_blob_count, 0);

    cache
        .put_blob_bytes(&sha_b, &blob_b)
        .expect("put B succeeds after lease release");
    assert!(cache.contains_blob(&sha_b));
    assert_eq!(cache.stats().blob_bytes, 1_000);

    // Drop an orphaned owned staging file and reopen the cache to verify startup recovery + index scan.
    let stray_tmp = dir.path().join("tmp").join("sg-stage-1234-1.tmp");
    fs::write(&stray_tmp, b"partial").unwrap();
    drop(cache);

    let reopened = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_100))
        .expect("reopen cache");
    assert!(
        !stray_tmp.exists(),
        "orphaned staging tmp file must be cleaned on open"
    );
    assert_eq!(reopened.stats().blob_count, 2);
    assert_eq!(reopened.stats().blob_bytes, 1_000);
    assert!(reopened.contains_blob(&sha_b));
}

#[test]
fn non_loopback_http_and_credentials_unconditionally_rejected() {
    let disallowed_even_with_loopback = [
        "http://example.com/manifests/a.json",
        "http://cdn.lowlight.example/blobs/chunk.tre",
        "http://192.168.1.50:8780/blobs/chunk.tre",
        "http://127.0.0.2:8780/blobs/chunk.tre",
        "http://0.0.0.0:8780/blobs/chunk.tre",
        "http://localhost.evil.com/blobs/chunk.tre",
        "http://[::2]:8780/blobs/chunk.tre",
        "http://user:pass@127.0.0.1:8780/blobs/chunk.tre",
        "https://user:pass@cdn.lowlight.example/blobs/chunk.tre",
        "https://user@cdn.lowlight.example/blobs/chunk.tre",
        "ftp://127.0.0.1/blobs/chunk.tre",
        "file:///etc/passwd",
    ];
    for url in disallowed_even_with_loopback {
        assert!(
            validate_fetch_url(url, true).is_err(),
            "expected `{url}` to be rejected even when allow_loopback_http = true"
        );
        assert!(
            validate_fetch_url(url, false).is_err(),
            "expected `{url}` to be rejected when allow_loopback_http = false"
        );
    }

    let loopback_http = [
        "http://127.0.0.1:8780/manifests/a.json",
        "http://[::1]:8780/manifests/a.json",
        "http://localhost:8780/manifests/a.json",
    ];
    for url in loopback_http {
        assert!(
            validate_fetch_url(url, true).is_ok(),
            "expected `{url}` to be accepted when allow_loopback_http = true"
        );
        assert!(
            validate_fetch_url(url, false).is_err(),
            "expected `{url}` to be rejected when allow_loopback_http = false"
        );
    }

    assert!(validate_fetch_url("https://cdn.lowlight.example/blobs/abc.tre", false).is_ok());

    // Redirect policy checks: HTTPS -> HTTP downgrade always forbidden; loopback -> remote HTTP forbidden.
    let https_origin = validate_fetch_url("https://cdn.lowlight.example/a", true).unwrap();
    assert!(matches!(
        validate_redirect_target(&https_origin, "http://127.0.0.1:8780/b", true),
        Err(FetchError::HttpsDowngradeRedirect { .. })
    ));
    let loopback_origin = validate_fetch_url("http://127.0.0.1:8780/a", true).unwrap();
    assert!(matches!(
        validate_redirect_target(&loopback_origin, "http://evil.example/b", true),
        Err(FetchError::DisallowedUrl { .. })
    ));
}

#[tokio::test]
async fn dev_asset_server_headers_etag_range_and_loopback_enforcement() {
    let dir = TempDir::new("dev-server-http");

    // Non-loopback bind must be rejected.
    let non_loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0);
    let err = DevAssetServer::bind(non_loopback, dir.path())
        .await
        .err()
        .expect("0.0.0.0 bind must fail");
    assert!(matches!(err, DevServerError::NonLoopbackBind(_)));

    let server = DevAssetServer::bind_loopback(dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x44; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(dir.path(), "festival", &built).unwrap();

    let chunk = &built.chunks[0];
    let blob_url = server.blob_url(&chunk.sha256);
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    // Full GET returns 200 with Content-Length, ETag, Accept-Ranges.
    let resp = client.get(&blob_url).send().await.unwrap();
    assert_eq!(resp.status(), reqwest::StatusCode::OK);
    let etag = resp
        .headers()
        .get("etag")
        .expect("ETag header")
        .to_str()
        .unwrap()
        .to_owned();
    assert_eq!(etag, format!("\"{}\"", chunk.sha256));
    assert_eq!(
        resp.headers()
            .get("accept-ranges")
            .unwrap()
            .to_str()
            .unwrap(),
        "bytes"
    );
    let body = resp.bytes().await.unwrap();
    assert_eq!(body.as_ref(), chunk.bytes.as_slice());

    // If-None-Match returns 304 Not Modified.
    let resp_304 = client
        .get(&blob_url)
        .header("If-None-Match", &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(resp_304.status(), reqwest::StatusCode::NOT_MODIFIED);

    // Byte Range returns 206 Partial Content with exact slice.
    let resp_range = client
        .get(&blob_url)
        .header("Range", "bytes=10-41")
        .send()
        .await
        .unwrap();
    assert_eq!(resp_range.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        resp_range
            .headers()
            .get("content-range")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("bytes 10-41/{}", chunk.bytes.len())
    );
    let partial = resp_range.bytes().await.unwrap();
    assert_eq!(partial.as_ref(), &chunk.bytes[10..=41]);

    // Suffix Range returns last 16 bytes.
    let resp_suffix = client
        .get(&blob_url)
        .header("Range", "bytes=-16")
        .send()
        .await
        .unwrap();
    assert_eq!(resp_suffix.status(), reqwest::StatusCode::PARTIAL_CONTENT);
    let suffix = resp_suffix.bytes().await.unwrap();
    assert_eq!(suffix.as_ref(), &chunk.bytes[chunk.bytes.len() - 16..]);

    // Out-of-bounds Range returns 416.
    let resp_416 = client
        .get(&blob_url)
        .header("Range", "bytes=9999999-99999999")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp_416.status(),
        reqwest::StatusCode::RANGE_NOT_SATISFIABLE
    );

    // Path traversal returns 404.
    let resp_404 = client
        .get(format!("{}/blobs/../../etc/passwd", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_404.status(), reqwest::StatusCode::NOT_FOUND);

    server.shutdown().await;
}

unsafe extern "C" fn test_progress_cb(percent: u32, user_data: *mut c_void) {
    if !user_data.is_null() {
        let max_seen = &*(user_data as *const AtomicU32);
        max_seen.fetch_max(percent, Ordering::Relaxed);
    }
}

#[tokio::test]
async fn c_ffi_roundtrip_with_progress_and_error_handling() {
    let srv_dir = TempDir::new("srv-ffi");
    let cache_dir = TempDir::new("cache-ffi");

    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x55; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

    let cache_dir_c = CString::new(cache_dir.path().to_str().unwrap()).unwrap();
    let pack = serde_json::json!({
        "module_id": "lowlight.shared.assets.festival_wear.v1",
        "manifest_url": server.manifest_url("festival"),
        "signature": built.signed_manifest.signature,
        "origin_galaxy_id": "lowlight",
        "pinned_public_keys_b64": [encode_verifying_key(&signer.verifying_key())]
    });
    let request = |descriptors: &[&serde_json::Value]| {
        let request = serde_json::json!({
            "descriptors": descriptors,
            "now_unix": 1_766_500_050u64
        });
        CString::new(request.to_string()).unwrap()
    };
    let mut gone = pack.clone();
    gone["module_id"] = "lowlight.shared.assets.gone.v1".into();
    gone["manifest_url"] = server.manifest_url("gone").into();
    let request_c = request(&[&pack]);
    let gone_is_required_c = request(&[&pack, &gone]);
    gone["optional"] = true.into();
    let gone_is_optional_c = request(&[&pack, &gone]);

    // Run blocking FFI calls on a dedicated OS thread (just like C++ SgAssetMountManager does)
    // so the Tokio runtime inside SgAssetsSettler does not nest inside the test runtime.
    let (settled_first, settled_second, max_progress, bad_url_err) =
        tokio::task::spawn_blocking(move || unsafe {
            let settler = sg_assets_settler_new(cache_dir_c.as_ptr(), 0, true);
            assert!(!settler.is_null(), "sg_assets_settler_new returned NULL");

            // 1. First settle with progress callback.
            let max_percent = AtomicU32::new(0);
            let mut out_result: *mut c_char = ptr::null_mut();
            let mut out_error: *mut c_char = ptr::null_mut();
            let ok = sg_assets_settle_with_progress(
                settler,
                request_c.as_ptr(),
                10_000,
                Some(test_progress_cb),
                (&max_percent as *const AtomicU32) as *mut c_void,
                &mut out_result,
                &mut out_error,
            );
            assert!(ok, "expected sg_assets_settle_with_progress to succeed");
            assert!(out_error.is_null());
            assert!(!out_result.is_null());

            let result_str = CStr::from_ptr(out_result).to_str().unwrap().to_owned();
            sg_assets_string_free(out_result);
            let parsed_first: SettledSpaceAssets =
                serde_json::from_str(&result_str).expect("parse SettledSpaceAssets JSON");

            // 2. Second settle via 5-argument sg_assets_settle hits cache. A pack that cannot be
            //    had fails it, unless the pack is optional.
            let mut out_result2: *mut c_char = ptr::null_mut();
            let mut out_error2: *mut c_char = ptr::null_mut();
            assert!(!sg_assets_settle(
                settler,
                gone_is_required_c.as_ptr(),
                10_000,
                &mut out_result2,
                &mut out_error2,
            ));
            sg_assets_string_free(out_error2);
            let ok2 = sg_assets_settle(
                settler,
                gone_is_optional_c.as_ptr(),
                10_000,
                &mut out_result2,
                &mut out_error2,
            );
            assert!(ok2);
            assert!(out_error2.is_null());
            let result_str2 = CStr::from_ptr(out_result2).to_str().unwrap().to_owned();
            sg_assets_string_free(out_result2);
            let parsed_second: SettledSpaceAssets = serde_json::from_str(&result_str2).unwrap();

            // 3. Error path: non-loopback http:// rejected with populated out_error.
            let bad_req = CString::new(
                serde_json::json!({
                    "descriptors": [{
                        "module_id": "lowlight.shared.assets.festival_wear.v1",
                        "manifest_url": "http://example.com/bad.json",
                        "signature": "ed25519:abc"
                    }]
                })
                .to_string(),
            )
            .unwrap();
            let mut out_bad_res: *mut c_char = ptr::null_mut();
            let mut out_bad_err: *mut c_char = ptr::null_mut();
            let ok_bad = sg_assets_settle(
                settler,
                bad_req.as_ptr(),
                5_000,
                &mut out_bad_res,
                &mut out_bad_err,
            );
            assert!(!ok_bad);
            assert!(out_bad_res.is_null());
            assert!(!out_bad_err.is_null());
            let bad_err_str = CStr::from_ptr(out_bad_err).to_str().unwrap().to_owned();
            sg_assets_string_free(out_bad_err);

            // 4. Null-safety & lease release.
            assert!(!sg_assets_settle(
                ptr::null_mut(),
                request_c.as_ptr(),
                5_000,
                &mut out_bad_res,
                ptr::null_mut()
            ));
            assert!(sg_assets_release_lease(settler, parsed_first.lease_id));
            assert!(!sg_assets_release_lease(settler, parsed_first.lease_id));
            assert!(sg_assets_release_lease(settler, parsed_second.lease_id));

            // 5. Cleanup (including NULL no-ops).
            sg_assets_string_free(ptr::null_mut());
            sg_assets_settler_free(ptr::null_mut());
            sg_assets_settler_free(settler);

            (
                parsed_first,
                parsed_second,
                max_percent.load(Ordering::Relaxed),
                bad_err_str,
            )
        })
        .await
        .expect("FFI thread completed without panic");

    assert_eq!(max_progress, 100);
    assert_eq!(settled_first.packs.len(), 1);
    assert_eq!(settled_second.packs, settled_first.packs);
    assert!(
        bad_url_err.contains("http://"),
        "expected transport policy error, got `{bad_url_err}`"
    );
    for path in &settled_first.packs[0].local_tre_paths {
        assert!(path.is_file(), "settled .tre path must exist: {path:?}");
    }

    server.shutdown().await;
}

const PROBE_LIVE_MAGIC: u64 = 0x5A5A_1234_ABCD_EF01;
const PROBE_POISON_MAGIC: u64 = 0xDEAD_DEAD_DEAD_DEAD;

struct FfiTimeoutProbe {
    caller_thread: ThreadId,
    magic: AtomicU64,
    returned: AtomicBool,
    callbacks_before_return: AtomicUsize,
    callbacks_after_return: AtomicUsize,
    wrong_thread_callbacks: AtomicUsize,
}

unsafe extern "C" fn timeout_probe_cb(_percent: u32, user_data: *mut c_void) {
    assert!(!user_data.is_null());
    let probe = &*(user_data as *const FfiTimeoutProbe);
    if std::thread::current().id() != probe.caller_thread {
        probe.wrong_thread_callbacks.fetch_add(1, Ordering::SeqCst);
    }
    if probe.returned.load(Ordering::SeqCst)
        || probe.magic.load(Ordering::SeqCst) != PROBE_LIVE_MAGIC
    {
        probe.callbacks_after_return.fetch_add(1, Ordering::SeqCst);
    } else {
        probe.callbacks_before_return.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn c_ffi_timeout_drains_workers_and_never_invokes_callback_after_return() {
    let cache_dir = TempDir::new("cache-ffi-timeout-uaf");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base_url = format!("http://127.0.0.1:{}", addr.port());

    let signer = ManifestSigner::from_seed([0x77; 32]);
    let built = build_multi_chunk_pack(&base_url, &signer);
    let manifest_bytes = built.signed_manifest.to_json_bytes().unwrap();
    let chunk_bytes_by_name: Arc<BTreeMap<String, Vec<u8>>> = Arc::new(
        built
            .chunks
            .iter()
            .map(|c| (format!("/blobs/{}", c.filename), c.bytes.clone()))
            .collect(),
    );

    // Slow server: serves the manifest immediately, then trickles chunk bytes in tiny slices so
    // live progress callbacks fire in-flight BEFORE and would continue AFTER the FFI deadline if
    // workers were not aborted & joined and progress were not synchronously dispatched.
    let manifest_bytes_srv = Arc::new(manifest_bytes);
    let chunks_srv = Arc::clone(&chunk_bytes_by_name);
    let server_task = tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let manifest_bytes_conn = Arc::clone(&manifest_bytes_srv);
            let chunks_conn = Arc::clone(&chunks_srv);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let Ok(n) = tcp.read(&mut req_buf).await else {
                    return;
                };
                let req_str = String::from_utf8_lossy(&req_buf[..n]);
                let path = req_str
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("");

                if path == "/manifests/festival.json" {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        manifest_bytes_conn.len()
                    );
                    let _ = tcp.write_all(header.as_bytes()).await;
                    let _ = tcp.write_all(&manifest_bytes_conn).await;
                    return;
                }

                if let Some(blob) = chunks_conn.get(path) {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        blob.len()
                    );
                    if tcp.write_all(header.as_bytes()).await.is_err() {
                        return;
                    }
                    // Send initial slices immediately so progress callbacks actively fire, then
                    // trickle slowly well past the 150 ms deadline.
                    for slice in blob.chunks(64) {
                        if tcp.write_all(slice).await.is_err() {
                            return;
                        }
                        let _ = tcp.flush().await;
                        tokio::time::sleep(Duration::from_millis(12)).await;
                    }
                }
            });
        }
    });

    let cache_dir_c = CString::new(cache_dir.path().to_str().unwrap()).unwrap();
    let request_json = serde_json::json!({
        "descriptors": [{
            "module_id": "lowlight.shared.assets.festival_wear.v1",
            "manifest_url": format!("{base_url}/manifests/festival.json"),
            "signature": built.signed_manifest.signature,
            "origin_galaxy_id": "lowlight",
            "pinned_public_keys_b64": [encode_verifying_key(&signer.verifying_key())]
        }],
        "now_unix": 1_766_500_050u64
    })
    .to_string();
    let request_c = CString::new(request_json).unwrap();

    let (before, after, wrong_thread, err_str) = tokio::task::spawn_blocking(move || unsafe {
        let settler = sg_assets_settler_new(cache_dir_c.as_ptr(), 0, true);
        assert!(!settler.is_null());

        let probe = Box::new(FfiTimeoutProbe {
            caller_thread: std::thread::current().id(),
            magic: AtomicU64::new(PROBE_LIVE_MAGIC),
            returned: AtomicBool::new(false),
            callbacks_before_return: AtomicUsize::new(0),
            callbacks_after_return: AtomicUsize::new(0),
            wrong_thread_callbacks: AtomicUsize::new(0),
        });
        let probe_ptr = (&*probe as *const FfiTimeoutProbe) as *mut c_void;

        let mut out_result: *mut c_char = ptr::null_mut();
        let mut out_error: *mut c_char = ptr::null_mut();
        let ok = sg_assets_settle_with_progress(
            settler,
            request_c.as_ptr(),
            150,
            Some(timeout_probe_cb),
            probe_ptr,
            &mut out_result,
            &mut out_error,
        );

        // Immediately poison `user_data` upon return before any further waiting.
        probe.returned.store(true, Ordering::SeqCst);
        probe.magic.store(PROBE_POISON_MAGIC, Ordering::SeqCst);

        assert!(!ok, "slow download must time out");
        assert!(out_result.is_null());
        assert!(!out_error.is_null());
        let err_msg = CStr::from_ptr(out_error).to_str().unwrap().to_owned();
        sg_assets_string_free(out_error);

        // Keep waiting while the slow server continues writing to prove zero late callbacks fire.
        std::thread::sleep(Duration::from_millis(300));

        let before = probe.callbacks_before_return.load(Ordering::SeqCst);
        let after = probe.callbacks_after_return.load(Ordering::SeqCst);
        let wrong_thread = probe.wrong_thread_callbacks.load(Ordering::SeqCst);

        drop(probe);
        sg_assets_settler_free(settler);

        (before, after, wrong_thread, err_msg)
    })
    .await
    .expect("FFI timeout thread finished cleanly");

    server_task.abort();

    assert!(
        err_str.contains("deadline"),
        "expected deadline error, got `{err_str}`"
    );
    assert!(
        before >= 1,
        "expected live progress callbacks to fire before timeout (got {before})"
    );
    assert_eq!(
        wrong_thread, 0,
        "all FFI progress callbacks must execute strictly on the calling thread"
    );
    assert_eq!(
        after, 0,
        "zero FFI progress callbacks may fire after sg_assets_settle_with_progress returns"
    );
    assert_eq!(
        fs::read_dir(cache_dir.path().join("tmp")).unwrap().count(),
        0,
        "timed-out worker staging files must be cleaned up before return"
    );
}

#[test]
fn multi_handle_cache_preserves_staging_files_leases_and_holds_lockfile() {
    let dir = TempDir::new("cache-multi-handle");
    let cache1 =
        AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_100)).expect("open #1");

    let blob_a = pseudo_random_bytes(11, 500);
    let blob_b = pseudo_random_bytes(12, 500);
    let blob_c = pseudo_random_bytes(13, 500);
    let sha_a = sha256_hex_bytes(&blob_a);
    let sha_b = sha256_hex_bytes(&blob_b);
    let sha_c = sha256_hex_bytes(&blob_c);

    cache1.put_blob_bytes(&sha_a, &blob_a).expect("put A");
    cache1.put_blob_bytes(&sha_b, &blob_b).expect("put B");
    let lease1 = cache1
        .acquire_lease(&[sha_a.clone(), sha_b.clone()])
        .expect("pin A & B via handle 1");

    // Create a live staging file via handle 1.
    let mut staging = cache1.create_temp_file().expect("create staging file");
    staging
        .write_all(b"in-flight-chunk")
        .expect("write staging data");

    // Open a second handle on the exact same cache root.
    let cache2 =
        AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_100)).expect("open #2");

    // 1. Handle 2 MUST NOT delete handle 1's live staging file.
    assert!(
        staging.path().is_file(),
        "opening second cache handle must not delete live staging files"
    );
    assert_eq!(fs::read(staging.path()).unwrap(), b"in-flight-chunk");

    // 2. Handle 2 shares handle 1's authoritative pin table and cannot evict pinned blobs.
    assert_eq!(cache2.stats().active_leases, 1);
    assert_eq!(cache2.stats().pinned_blob_count, 2);
    let err = cache2
        .put_blob_bytes(&sha_c, &blob_c)
        .expect_err("handle 2 must not evict blobs pinned by handle 1");
    assert!(
        matches!(err, CacheError::QuotaExceeded { .. }),
        "expected QuotaExceeded, got {err:?}"
    );
    assert!(cache1.contains_blob(&sha_a));
    assert!(cache1.contains_blob(&sha_b));

    // 3. Shared presence lockfile is held while any handle is open: another sibling client can
    //    acquire a shared lock concurrently, while an exclusive lock is blocked until all handles
    //    drop (and an externally held exclusive lock causes AssetCache::open to fail).
    let lock_path = dir.path().join(".cache.lock");
    assert!(lock_path.is_file());
    let independent = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lockfile");
    independent
        .try_lock_shared()
        .expect("sibling process must be able to acquire shared presence lock");
    independent.unlock().expect("release shared presence probe");
    assert!(
        matches!(independent.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "cache lockfile must block exclusive locks while a handle is open"
    );

    // Dropping handle 1 alone keeps lockfile held because handle 2 is still live.
    drop(staging);
    assert!(cache2.release_lease(lease1.lease_id));
    drop(cache1);
    assert!(
        matches!(independent.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "cache lockfile must stay held until last in-process handle drops"
    );

    // Dropping handle 2 releases the OS lockfile cleanly. A process that another test is starting
    // holds a copy of the handle until it runs its own program.
    drop(cache2);
    let released = (0..100).any(|_| {
        let locked = independent.try_lock().is_ok();
        if !locked {
            std::thread::sleep(Duration::from_millis(20));
        }
        locked
    });
    assert!(released, "lockfile must be released once all handles drop");

    // While another holder holds `.cache.lock`, opening AssetCache fails with CacheLocked.
    let locked_err = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_100))
        .expect_err("externally held lockfile must block AssetCache::open");
    assert!(
        matches!(locked_err, CacheError::CacheLocked { .. }),
        "expected CacheLocked, got {locked_err:?}"
    );
    drop(independent);

    // Once external lock is released, reopening succeeds cleanly.
    let reopened = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_100))
        .expect("reopen after lock release");
    assert_eq!(reopened.stats().blob_count, 2);
}

#[cfg(unix)]
#[tokio::test]
async fn dev_asset_server_rejects_file_and_directory_symlinks_escaping_root() {
    use std::os::unix::fs::symlink;

    let base = TempDir::new("dev-server-symlink");
    let srv_dir = base.path().join("serve");
    let outside_dir = base.path().join("outside");
    fs::create_dir_all(srv_dir.join("blobs")).unwrap();
    fs::create_dir_all(srv_dir.join("manifests")).unwrap();
    fs::create_dir_all(&outside_dir).unwrap();

    let secret_file = outside_dir.join("secret.txt");
    fs::write(&secret_file, b"OUTSIDE_SECRET_PAYLOAD").unwrap();
    symlink(&secret_file, srv_dir.join("blobs/leak.tre")).unwrap();
    symlink(&secret_file, srv_dir.join("manifests/leak.json")).unwrap();

    let server = DevAssetServer::bind_loopback(&srv_dir).await.unwrap();
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let resp_blob = client
        .get(format!("{}/blobs/leak.tre", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_blob.status(), reqwest::StatusCode::NOT_FOUND);

    let resp_manifest = client
        .get(format!("{}/manifests/leak.json", server.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_manifest.status(), reqwest::StatusCode::NOT_FOUND);
    server.shutdown().await;

    // Directory symlink for `blobs/` pointing outside the serving root must also return 404.
    let srv_dir2 = base.path().join("serve_dir_sym");
    fs::create_dir_all(&srv_dir2).unwrap();
    fs::write(outside_dir.join("outside.tre"), b"OUTSIDE_TRE").unwrap();
    symlink(&outside_dir, srv_dir2.join("blobs")).unwrap();

    let server2 = DevAssetServer::bind_loopback(&srv_dir2).await.unwrap();
    let resp_dir_sym = client
        .get(format!("{}/blobs/outside.tre", server2.base_url()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp_dir_sym.status(), reqwest::StatusCode::NOT_FOUND);
    server2.shutdown().await;
}

#[test]
fn fetcher_rejects_max_redirects_above_spec_ceiling() {
    for allowed in 0..=MAX_REDIRECTS {
        assert!(
            AssetFetcher::new(FetchPolicy::default().with_max_redirects(allowed)).is_ok(),
            "max_redirects={allowed} should be accepted"
        );
    }
    for disallowed in [MAX_REDIRECTS + 1, 10, usize::MAX] {
        let err = AssetFetcher::new(FetchPolicy::default().with_max_redirects(disallowed))
            .expect_err("max_redirects above ceiling must be rejected");
        assert!(
            matches!(err, FetchError::InvalidPolicy(_)),
            "expected InvalidPolicy for max_redirects={disallowed}, got {err:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn cache_rejects_symlinked_tmp_dir_and_preserves_unowned_sentinel_files() {
    use std::os::unix::fs::symlink;

    let base = TempDir::new("cache-tmp-symlink");
    let victim_dir = base.path().join("outside_victim");
    fs::create_dir_all(&victim_dir).unwrap();
    let victim_sentinel = victim_dir.join("do_not_delete.txt");
    fs::write(&victim_sentinel, b"MUST_SURVIVE").unwrap();

    // Case 1: symlinked `tmp/` inside cache root must be rejected without deleting anything.
    let cache_sym = base.path().join("cache_sym");
    fs::create_dir_all(&cache_sym).unwrap();
    symlink(&victim_dir, cache_sym.join("tmp")).unwrap();
    let err = AssetCache::open(CacheConfig::new(&cache_sym).with_quota_bytes(1024 * 1024))
        .expect_err("symlinked tmp/ directory must be rejected");
    assert!(
        matches!(err, CacheError::SymlinkNotAllowed { .. }),
        "expected SymlinkNotAllowed, got {err:?}"
    );
    assert!(
        victim_sentinel.is_file(),
        "external sentinel file must survive symlinked tmp/ open rejection"
    );

    // Case 2: real `tmp/` cleans only owned `sg-stage-<pid>-<seq>.tmp` files and preserves others.
    let cache_real = base.path().join("cache_real");
    fs::create_dir_all(cache_real.join("tmp")).unwrap();
    let foreign_file = cache_real.join("tmp/user_notes.txt");
    let orphan_stage = cache_real.join("tmp/sg-stage-99999-1.tmp");
    fs::write(&foreign_file, b"KEEP_ME").unwrap();
    fs::write(&orphan_stage, b"STALE_STAGE").unwrap();

    let _cache =
        AssetCache::open(CacheConfig::new(&cache_real).with_quota_bytes(1024 * 1024)).unwrap();
    assert!(
        foreign_file.is_file(),
        "non-staging files in tmp/ must never be deleted by startup cleanup"
    );
    assert!(
        !orphan_stage.exists(),
        "orphaned sg-stage-*.tmp file should be cleaned on startup"
    );
}

#[test]
fn cache_enforces_disk_quota_across_manifests_and_blobs() {
    let dir = TempDir::new("cache-manifest-quota");
    let cache = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(500)).unwrap();

    let m1_bytes = vec![b'a'; 200];
    let m2_bytes = vec![b'b'; 200];
    let m3_bytes = vec![b'c'; 200];
    let k1 = "1".repeat(64);
    let k2 = "2".repeat(64);
    let k3 = "3".repeat(64);

    cache.put_manifest(&k1, &m1_bytes).unwrap();
    cache.put_manifest(&k2, &m2_bytes).unwrap();
    assert_eq!(cache.stats().manifest_bytes, 400);

    // Storing a third 200-byte manifest exceeds 500-byte quota and must evict the LRU manifest.
    cache.put_manifest(&k3, &m3_bytes).unwrap();
    let stats = cache.stats();
    assert!(
        stats.blob_bytes + stats.manifest_bytes <= stats.quota_bytes,
        "total cache bytes ({}) must stay within quota ({})",
        stats.blob_bytes + stats.manifest_bytes,
        stats.quota_bytes
    );
    assert!(cache.get_manifest(&k1).unwrap().is_none());
    assert!(cache.get_manifest(&k2).unwrap().is_some());
    assert!(cache.get_manifest(&k3).unwrap().is_some());
}

#[tokio::test]
async fn settler_rejects_conflicting_mounted_dependency_path_across_packs() {
    let srv_dir = TempDir::new("srv-conflict");
    let cache_dir = TempDir::new("cache-conflict");
    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x71; 32]);

    let build_one = |pack_id: &str, dds_bytes: &[u8]| {
        let mut cfg = BundleBuildConfig::new(
            pack_id,
            "lowlight",
            format!("{}/blobs", server.base_url()),
            1_770_000_000,
        );
        cfg.allow_loopback_http = true;
        let mut b = BundleBuilder::new(cfg).unwrap();
        b.add_file("texture/shared_dep.dds", dds_bytes.to_vec())
            .unwrap();
        b.build(&signer).unwrap()
    };

    let mod_a = build_one("lowlight.shared.assets.mod_a.v1", b"VERSION_A_BYTES");
    let mod_b = build_one("lowlight.shared.assets.mod_b.v1", b"VERSION_B_DIFFERENT");
    DevAssetServer::stage_built_pack(srv_dir.path(), "mod_a", &mod_a).unwrap();
    DevAssetServer::stage_built_pack(srv_dir.path(), "mod_b", &mod_b).unwrap();

    let cache =
        AssetCache::open(CacheConfig::new(cache_dir.path()).with_quota_bytes(16 * 1024 * 1024))
            .unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache.clone(), fetcher);
    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();

    let err = settler
        .settle(
            &[
                StreamManifestDescriptor {
                    pack_id: "lowlight.shared.assets.mod_a.v1".into(),
                    manifest_url: server.manifest_url("mod_a"),
                    signature: mod_a.signed_manifest.signature.clone(),
                    origin_galaxy_id: Some("lowlight".into()),
                },
                StreamManifestDescriptor {
                    pack_id: "lowlight.shared.assets.mod_b.v1".into(),
                    manifest_url: server.manifest_url("mod_b"),
                    signature: mod_b.signed_manifest.signature.clone(),
                    origin_galaxy_id: Some("lowlight".into()),
                },
            ],
            &trust,
            Duration::from_secs(10),
        )
        .await
        .expect_err("conflicting mounted dependency path across packs must be rejected");
    assert!(
        matches!(err, SettleError::ConflictingAssetPath { ref path, .. } if path == "shared/lowlight/texture/shared_dep.dds"),
        "expected ConflictingAssetPath, got {err:?}"
    );
    assert_eq!(cache.stats().blob_count, 0);
    server.shutdown().await;
}

#[tokio::test]
async fn settler_progress_never_double_counts_chunk_bytes() {
    let srv_dir = TempDir::new("srv-progress");
    let cache_dir = TempDir::new("cache-progress");
    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x72; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

    let cache =
        AssetCache::open(CacheConfig::new(cache_dir.path()).with_quota_bytes(32 * 1024 * 1024))
            .unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache, fetcher);
    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();

    let snapshots: Arc<Mutex<Vec<SettleProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let snapshots_cb = Arc::clone(&snapshots);
    let opts = SettleOptions::default()
        .with_now_unix(1_770_000_000)
        .with_max_concurrent_downloads(1)
        .with_progress_callback(Arc::new(move |snap| {
            snapshots_cb.lock().unwrap().push(snap);
        }));

    let settled = settler
        .settle_with_options(
            &[StreamManifestDescriptor {
                pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
                manifest_url: server.manifest_url("festival"),
                signature: built.signed_manifest.signature.clone(),
                origin_galaxy_id: Some("lowlight".into()),
            }],
            &trust,
            Duration::from_secs(10),
            opts,
        )
        .await
        .unwrap();

    let recorded = snapshots.lock().unwrap();
    assert!(recorded.len() >= 3);
    let total_bytes = recorded.last().unwrap().total_bytes;
    assert!(total_bytes > 0);
    let mut prev_bytes = 0u64;
    for snap in recorded.iter() {
        assert!(
            snap.downloaded_bytes <= snap.total_bytes,
            "progress double-counted bytes: {} > {}",
            snap.downloaded_bytes,
            snap.total_bytes
        );
        assert!(snap.downloaded_bytes >= prev_bytes);
        prev_bytes = snap.downloaded_bytes;
        assert!(snap.percent <= 100);
    }
    assert_eq!(recorded.last().unwrap().downloaded_bytes, total_bytes);
    assert_eq!(recorded.last().unwrap().percent, 100);

    settler.release_lease(settled.lease_id);
    server.shutdown().await;
}

#[cfg(unix)]
#[test]
fn cache_rejects_symlinked_staging_target_and_symlinked_blob_shard() {
    use std::os::unix::fs::symlink;

    let base = TempDir::new("cache-sec-hardening");
    let outside = base.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let victim_file = outside.join("important.dat");
    fs::write(&victim_file, b"DO_NOT_TRUNCATE").unwrap();

    // Case 1: pre-planted symlink at the exact predictable staging filename must NOT be followed
    // or truncated by `create_temp_file()`.
    let cache_dir = base.path().join("cache1");
    let cache =
        AssetCache::open(CacheConfig::new(&cache_dir).with_quota_bytes(1024 * 1024)).unwrap();
    let predicted = cache_dir
        .join("tmp")
        .join(format!("sg-stage-{}-1.tmp", std::process::id()));
    symlink(&victim_file, &predicted).unwrap();
    assert!(
        cache.create_temp_file().is_err(),
        "exclusive O_NOFOLLOW staging creation must reject pre-existing symlink"
    );
    assert_eq!(
        fs::read(&victim_file).unwrap(),
        b"DO_NOT_TRUNCATE",
        "external symlink target must never be truncated"
    );
    drop(cache);

    // Case 2: symlinked blob shard directory must be rejected on open without indexing or
    // deleting matching `.tre` files outside the cache.
    let cache_dir2 = base.path().join("cache2");
    fs::create_dir_all(cache_dir2.join("blobs")).unwrap();
    let ext_shard = base.path().join("ext_shard");
    fs::create_dir_all(&ext_shard).unwrap();
    let ext_tre = ext_shard.join(format!("{}.tre", "aa".repeat(32)));
    fs::write(&ext_tre, b"EXTERNAL_TRE").unwrap();
    symlink(&ext_shard, cache_dir2.join("blobs/aa")).unwrap();

    let err = AssetCache::open(CacheConfig::new(&cache_dir2).with_quota_bytes(1024))
        .expect_err("symlinked blob shard directory must be rejected on open");
    assert!(
        matches!(err, CacheError::SymlinkNotAllowed { .. }),
        "expected SymlinkNotAllowed, got {err:?}"
    );
    assert!(ext_tre.is_file());
}

#[test]
fn cache_manifest_replacement_excludes_self_from_eviction_and_stays_within_quota() {
    let dir = TempDir::new("cache-manifest-replace");
    let cache = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(500)).unwrap();

    let k1 = "1".repeat(64);
    let k2 = "2".repeat(64);
    cache.put_manifest(&k1, &[b'a'; 200]).unwrap();
    cache.put_manifest(&k2, &[b'b'; 200]).unwrap();

    // Replacing the oldest 200-byte manifest (`k1`) with 350 bytes under a 500-byte quota must
    // evict `k2` (NOT self-evict `k1`) and stay strictly <= 500 bytes.
    cache.put_manifest(&k1, &[b'x'; 350]).unwrap();
    let stats = cache.stats();
    assert_eq!(stats.manifest_bytes, 350);
    assert!(stats.blob_bytes + stats.manifest_bytes <= stats.quota_bytes);
    assert!(cache.get_manifest(&k2).unwrap().is_none());
    assert_eq!(cache.get_manifest(&k1).unwrap().unwrap().len(), 350);

    // With a pinned 300-byte blob + 200-byte manifest (500/500), replacing that manifest with
    // 350 bytes must fail with QuotaExceeded instead of exceeding quota.
    let dir2 = TempDir::new("cache-manifest-replace-pinned");
    let cache2 = AssetCache::open(CacheConfig::new(dir2.path()).with_quota_bytes(500)).unwrap();
    let blob = vec![b'z'; 300];
    let blob_sha = sha256_hex_bytes(&blob);
    cache2.put_blob_bytes(&blob_sha, &blob).unwrap();
    let lease = cache2.acquire_lease(&[blob_sha]).unwrap();
    cache2.put_manifest(&k1, &[b'm'; 200]).unwrap();
    let err = cache2
        .put_manifest(&k1, &[b'n'; 350])
        .expect_err("growing manifest past pinned quota must fail");
    assert!(matches!(err, CacheError::QuotaExceeded { .. }));
    let stats2 = cache2.stats();
    assert_eq!(stats2.blob_bytes + stats2.manifest_bytes, 500);
    cache2.release_lease(lease.lease_id);
}

#[tokio::test]
async fn settler_and_ffi_enforce_expected_origin_when_multiple_origins_trusted() {
    let srv_dir = TempDir::new("srv-origin-bind");
    let cache_dir = TempDir::new("cache-origin-bind");
    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer_a = ManifestSigner::from_seed([0xA1; 32]);
    let signer_b = ManifestSigner::from_seed([0xB2; 32]);

    let mut cfg = BundleBuildConfig::new(
        "sg.shared.assets.festival.v1",
        "origin-b",
        format!("{}/blobs", server.base_url()),
        1_770_000_000,
    );
    cfg.allow_loopback_http = true;
    let mut b = BundleBuilder::new(cfg).unwrap();
    b.add_file("texture/banner.dds", b"ORIGIN_B_DDS".to_vec())
        .unwrap();
    let built_b = b.build(&signer_b).unwrap();
    DevAssetServer::stage_built_pack(srv_dir.path(), "fest", &built_b).unwrap();

    let cache =
        AssetCache::open(CacheConfig::new(cache_dir.path()).with_quota_bytes(16 * 1024 * 1024))
            .unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache, fetcher);
    let trust = ManifestTrustStore::empty()
        .with_origin_key("origin-a", signer_a.verifying_key())
        .unwrap()
        .with_origin_key("origin-b", signer_b.verifying_key())
        .unwrap();

    // Settler trusts BOTH origin-a and origin-b, but descriptor binds origin-a: must reject origin-b.
    let err = settler
        .settle(
            &[StreamManifestDescriptor {
                pack_id: "sg.shared.assets.festival.v1".into(),
                manifest_url: server.manifest_url("fest"),
                signature: built_b.signed_manifest.signature.clone(),
                origin_galaxy_id: Some("origin-a".into()),
            }],
            &trust,
            Duration::from_secs(10),
        )
        .await
        .expect_err("descriptor bound to origin-a must reject manifest signed by origin-b");
    assert!(
        matches!(
            err,
            SettleError::Manifest(ManifestError::OriginMismatch { .. })
        ),
        "expected OriginMismatch, got {err:?}"
    );

    // Same check through the C FFI entrypoint (`sg_assets_settle`) on a dedicated OS thread.
    let cache_dir_c = CString::new(cache_dir.path().to_str().unwrap()).unwrap();
    let req = serde_json::json!({
        "pinned_keys": {
            "origin-a": [encode_verifying_key(&signer_a.verifying_key())],
            "origin-b": [encode_verifying_key(&signer_b.verifying_key())],
        },
        "descriptors": [{
            "module_id": "sg.shared.assets.festival.v1",
            "manifest_url": server.manifest_url("fest"),
            "signature": built_b.signed_manifest.signature,
            "origin_galaxy_id": "origin-a",
        }],
        "now_unix": 1_770_000_000u64,
    });
    let req_c = CString::new(req.to_string()).unwrap();
    let (ok, err_msg) = tokio::task::spawn_blocking(move || unsafe {
        let handle = sg_assets_settler_new(cache_dir_c.as_ptr(), 16 * 1024 * 1024, true);
        assert!(!handle.is_null());
        let mut out_result: *mut c_char = ptr::null_mut();
        let mut out_error: *mut c_char = ptr::null_mut();
        let ok = sg_assets_settle(
            handle,
            req_c.as_ptr(),
            10_000,
            &mut out_result,
            &mut out_error,
        );
        let msg = if !out_error.is_null() {
            let s = CStr::from_ptr(out_error).to_string_lossy().into_owned();
            sg_assets_string_free(out_error);
            s
        } else {
            String::new()
        };
        if !out_result.is_null() {
            sg_assets_string_free(out_result);
        }
        sg_assets_settler_free(handle);
        (ok, msg)
    })
    .await
    .unwrap();
    assert!(
        !ok,
        "FFI settle must reject origin-b manifest when descriptor names origin-a"
    );
    assert!(
        err_msg.contains("origin-a") || err_msg.contains("origin_galaxy_id"),
        "expected origin mismatch error from FFI, got: {err_msg}"
    );
    server.shutdown().await;
}

#[test]
fn cache_rejects_in_place_staged_mutation_and_foreign_cache_promotion() {
    let dir_a = TempDir::new("cache-inplace-a");
    let dir_b = TempDir::new("cache-inplace-b");
    let cache_a =
        AssetCache::open(CacheConfig::new(dir_a.path()).with_quota_bytes(1024 * 1024)).unwrap();
    let cache_b =
        AssetCache::open(CacheConfig::new(dir_b.path()).with_quota_bytes(1024 * 1024)).unwrap();

    let good = b"VERIFIED_TRE_BYTES_12345";
    let evil = b"EVIL_SUBSTITUTION__12345";
    assert_eq!(good.len(), evil.len());
    let sha = sha256_hex_bytes(good);

    // Case 1: staging files must refuse additional writable opens (so no external caller can
    // retain a writable handle across promotion into a read-only pinned blob).
    let mut temp = cache_a.create_temp_file().unwrap();
    temp.write_all(good).unwrap();
    temp.sync_all().unwrap();
    let second_writer = fs::OpenOptions::new().write(true).open(temp.path());
    assert!(
        second_writer.is_err(),
        "staging file must refuse additional writable opens during staging"
    );

    // Even if a same-user process forces write bits onto the staging file and opens a writer
    // (or overwrites equal-length bytes in place), promotion must reject it and leave no blob.
    #[cfg(unix)]
    {
        use std::io::{Seek as _, Write as _};
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let mut ext = fs::OpenOptions::new()
            .write(true)
            .open(temp.path())
            .unwrap();
        ext.seek(std::io::SeekFrom::Start(0)).unwrap();
        ext.write_all(evil).unwrap();
        ext.sync_all().unwrap();
        let err_inplace = cache_a
            .promote_blob_from_temp(temp, &sha, good.len() as u64)
            .expect_err("chmod/in-place mutation must be rejected at promotion");
        assert!(
            matches!(err_inplace, CacheError::StagedFileSubstituted { .. }),
            "expected StagedFileSubstituted for chmod/in-place mutation, got {err_inplace:?}"
        );
        assert_eq!(cache_a.stats().blob_count, 0);
        assert!(!cache_a.blob_path(&sha).unwrap().exists());

        // Retained-writer attack: temporarily widen mode to 0600, open a writable fd, restore
        // 0400, promote and pin the blob, then write through the retained fd. Because promotion
        // writes verified bytes into a distinct fresh inode, the pinned 0444 blob stays untouched.
        let mut temp_retained = cache_a.create_temp_file().unwrap();
        temp_retained.write_all(good).unwrap();
        temp_retained.sync_all().unwrap();
        fs::set_permissions(temp_retained.path(), fs::Permissions::from_mode(0o600)).unwrap();
        let mut retained_writer = fs::OpenOptions::new()
            .write(true)
            .open(temp_retained.path())
            .unwrap();
        fs::set_permissions(temp_retained.path(), fs::Permissions::from_mode(0o400)).unwrap();

        let promoted_path = cache_a
            .promote_blob_from_temp(temp_retained, &sha, good.len() as u64)
            .expect("distinct-inode promotion must succeed cleanly");
        let lease = cache_a
            .acquire_lease(std::slice::from_ref(&sha))
            .expect("pin promoted blob");

        retained_writer.seek(std::io::SeekFrom::Start(0)).unwrap();
        retained_writer.write_all(evil).unwrap();
        retained_writer.sync_all().unwrap();

        assert_ne!(
            retained_writer.metadata().unwrap().ino(),
            fs::metadata(&promoted_path).unwrap().ino(),
            "promoted blob must reside on a distinct inode from the staging file"
        );
        assert_eq!(
            fs::read(&promoted_path).unwrap(),
            good,
            "retained writer to staging inode must not be able to mutate promoted pinned blob"
        );
        assert!(
            fs::OpenOptions::new()
                .write(true)
                .open(&promoted_path)
                .is_err(),
            "promoted blob must remain read-only on Unix"
        );
        assert!(cache_a.release_lease(lease.lease_id));
    }
    #[cfg(not(unix))]
    {
        drop(temp);
        let mut mismatch_temp = cache_a.create_temp_file().unwrap();
        mismatch_temp.write_all(evil).unwrap();
        mismatch_temp.sync_all().unwrap();
        let err_inplace = cache_a
            .promote_blob_from_temp(mismatch_temp, &sha, good.len() as u64)
            .expect_err("equal-length digest mismatch must be rejected at promotion");
        assert!(
            matches!(err_inplace, CacheError::StagedFileSubstituted { .. }),
            "expected StagedFileSubstituted for digest mismatch, got {err_inplace:?}"
        );
        assert_eq!(cache_a.stats().blob_count, 0);
        assert!(!cache_a.blob_path(&sha).unwrap().exists());

        let mut clean_temp = cache_a.create_temp_file().unwrap();
        clean_temp.write_all(good).unwrap();
        clean_temp.sync_all().unwrap();
        let promoted_path = cache_a
            .promote_blob_from_temp(clean_temp, &sha, good.len() as u64)
            .expect("clean staging file promotes cleanly");
        assert_eq!(fs::read(&promoted_path).unwrap(), good);
    }

    // Case 2: promoting cache C's staging handle through cache B when both have the EXACT same
    // staging filename (`seq = 1`) must be rejected without touching cache B's live staging file.
    let dir_c = TempDir::new("cache-inplace-c");
    let cache_c =
        AssetCache::open(CacheConfig::new(dir_c.path()).with_quota_bytes(1024 * 1024)).unwrap();
    let mut foreign_c = cache_c.create_temp_file().unwrap();
    foreign_c.write_all(good).unwrap();
    let mut own_b = cache_b.create_temp_file().unwrap();
    own_b.write_all(b"CACHE_B_LIVE_STAGE").unwrap();
    assert_eq!(
        foreign_c.path().file_name(),
        own_b.path().file_name(),
        "regression test must exercise an exact staging filename collision across roots"
    );
    let own_b_path = own_b.path().to_path_buf();

    let err_foreign = cache_b
        .promote_blob_from_temp(foreign_c, &sha, good.len() as u64)
        .expect_err("promoting a foreign cache's TempCacheFile must be rejected");
    assert!(
        matches!(err_foreign, CacheError::ForeignTempFile { .. }),
        "expected ForeignTempFile, got {err_foreign:?}"
    );
    assert_eq!(
        fs::read(&own_b_path).unwrap(),
        b"CACHE_B_LIVE_STAGE",
        "cache B's same-named staging file must remain intact"
    );
    assert_eq!(cache_b.stats().blob_count, 0);
    drop(own_b);
}

#[test]
fn stale_staging_handle_keeps_cache_alive_across_reopen() {
    let dir = TempDir::new("cache-stale-stage-reopen");
    let cache1 =
        AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1024 * 1024)).unwrap();

    let mut stale = cache1.create_temp_file().unwrap();
    stale.write_all(b"STALE_STAGE_1").unwrap();
    let stale_path = stale.path().to_path_buf();
    drop(cache1);

    // Reopening the same root while `stale` is still alive must share the originating cache
    // instance (preserving its sequence counter and skipping tmp cleanup) so a new staging file
    // never collides with `stale`'s filename.
    let cache2 =
        AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1024 * 1024)).unwrap();
    let mut live = cache2.create_temp_file().unwrap();
    live.write_all(b"LIVE_STAGE_2").unwrap();
    let live_path = live.path().to_path_buf();

    assert_ne!(
        stale_path.file_name(),
        live_path.file_name(),
        "reopened cache must not reuse the filename of a live staging handle"
    );
    assert!(stale_path.is_file());
    assert!(live_path.is_file());

    // Dropping the older handle must remove only its own staging file and never touch `live`.
    drop(stale);
    assert!(!stale_path.exists());
    assert!(live_path.is_file());
    assert_eq!(fs::read(&live_path).unwrap(), b"LIVE_STAGE_2");
    drop(live);
    assert!(!live_path.exists());
}

#[tokio::test]
async fn settler_releases_final_lease_when_final_progress_callback_exceeds_deadline() {
    let srv_dir = TempDir::new("srv-slow-final-cb");
    let cache_dir = TempDir::new("cache-slow-final-cb");

    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x67; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

    let cache =
        AssetCache::open(CacheConfig::new(cache_dir.path()).with_quota_bytes(32 * 1024 * 1024))
            .unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache.clone(), fetcher);

    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();

    let desc = StreamManifestDescriptor {
        pack_id: built
            .signed_manifest
            .manifest
            .asset_pack_id
            .as_str()
            .to_owned(),
        manifest_url: server.manifest_url("festival"),
        signature: built.signed_manifest.signature.clone(),
        origin_galaxy_id: Some("lowlight".into()),
    };

    let pinned_during_final_cb = Arc::new(AtomicUsize::new(0));
    let pinned_during_final_cb_tx = Arc::clone(&pinned_during_final_cb);
    let cache_cb = cache.clone();
    let options =
        SettleOptions::default().with_progress_callback(Arc::new(move |p: SettleProgress| {
            let stats = cache_cb.stats();
            if p.percent == 100 && stats.active_leases == 1 && stats.pinned_blob_count > 0 {
                pinned_during_final_cb_tx.store(stats.pinned_blob_count, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(1_050));
            }
        }));

    let err = settler
        .settle_with_options(&[desc], &trust, Duration::from_millis(1_000), options)
        .await
        .expect_err("slow final progress callback exceeding deadline must return DeadlineExceeded");
    assert!(
        pinned_during_final_cb.load(Ordering::SeqCst) > 0,
        "test must delay specifically on the final callback observing the active consolidated lease"
    );
    assert!(
        matches!(err, SettleError::DeadlineExceeded { deadline_ms: 1_000 }),
        "expected DeadlineExceeded, got {err:?}"
    );
    assert_eq!(
        cache.stats().active_leases,
        0,
        "final lease must be released when final progress callback overruns deadline"
    );
    assert_eq!(
        cache.stats().pinned_blob_count,
        0,
        "no blobs may remain pinned after final deadline expiry"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn settler_reports_deadline_exceeded_ahead_of_blob_not_found_after_slow_final_callback() {
    let srv_dir = TempDir::new("srv-slow-final-cb-delete");
    let cache_dir = TempDir::new("cache-slow-final-cb-delete");

    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x68; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

    let cache =
        AssetCache::open(CacheConfig::new(cache_dir.path()).with_quota_bytes(32 * 1024 * 1024))
            .unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache.clone(), fetcher);

    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();

    let desc = StreamManifestDescriptor {
        pack_id: built
            .signed_manifest
            .manifest
            .asset_pack_id
            .as_str()
            .to_owned(),
        manifest_url: server.manifest_url("festival"),
        signature: built.signed_manifest.signature.clone(),
        origin_galaxy_id: Some("lowlight".into()),
    };

    let sha = built.chunks[0].sha256.clone();
    let blob_path = cache_dir
        .path()
        .join(format!("blobs/{}/{sha}.tre", &sha[..2]));
    let removed_in_cb = Arc::new(AtomicBool::new(false));
    let removed_in_cb_tx = Arc::clone(&removed_in_cb);
    let cache_cb = cache.clone();
    let options =
        SettleOptions::default().with_progress_callback(Arc::new(move |p: SettleProgress| {
            let stats = cache_cb.stats();
            if p.percent == 100
                && stats.active_leases == 1
                && stats.pinned_blob_count > 0
                && !removed_in_cb_tx.swap(true, Ordering::SeqCst)
            {
                fs::remove_file(&blob_path).unwrap();
                std::thread::sleep(Duration::from_millis(1300));
            }
        }));

    let err = settler
        .settle_with_options(&[desc], &trust, Duration::from_millis(1_000), options)
        .await
        .expect_err("slow final callback that removes a blob must fail with DeadlineExceeded");
    assert!(
        removed_in_cb.load(Ordering::SeqCst),
        "test must remove the blob and sleep inside the final progress callback"
    );
    assert_eq!(
        err,
        SettleError::DeadlineExceeded { deadline_ms: 1_000 },
        "DeadlineExceeded must take precedence over BlobNotFound"
    );
    assert_eq!(
        cache.stats().active_leases,
        0,
        "final lease must be released on deadline expiry"
    );
    assert_eq!(
        cache.stats().pinned_blob_count,
        0,
        "no blobs may remain pinned after final deadline expiry"
    );

    server.shutdown().await;
}

#[cfg(unix)]
#[test]
fn cache_rejects_staged_file_substitution_before_promotion() {
    let dir = TempDir::new("cache-stage-sub");
    let cache =
        AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1024 * 1024)).unwrap();
    let good = b"VERIFIED_TRE_BYTES_12345";
    let evil = b"EVIL_SUBSTITUTION__12345";
    assert_eq!(good.len(), evil.len());
    let sha = sha256_hex_bytes(good);

    // Concurrent pathname swap with an equal-sized different file must fail identity check.
    let mut temp2 = cache.create_temp_file().unwrap();
    temp2.write_all(good).unwrap();
    temp2.sync_all().unwrap();
    let staged_path = temp2.path().to_path_buf();
    fs::remove_file(&staged_path).unwrap();
    fs::write(&staged_path, evil).unwrap();

    let err = cache
        .promote_blob_from_temp(temp2, &sha, good.len() as u64)
        .expect_err("substituted staged file must be rejected at promotion");
    assert!(
        matches!(err, CacheError::StagedFileSubstituted { .. }),
        "expected StagedFileSubstituted, got {err:?}"
    );
    assert_eq!(cache.stats().blob_count, 0);
    assert!(!cache.contains_blob(&sha));
    assert!(!cache.blob_path(&sha).unwrap().exists());
}

#[tokio::test]
async fn settler_rejects_conflicting_descriptor_origins_in_either_order() {
    let cache_dir = TempDir::new("cache-desc-origin-conflict");
    let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
    let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler = AssetSettler::new(cache, fetcher);
    let trust = ManifestTrustStore::empty();

    let unbound = StreamManifestDescriptor {
        pack_id: "sg.shared.assets.festival.v1".into(),
        manifest_url: "http://127.0.0.1:9999/manifests/f.json".into(),
        signature: "ed25519:sig".into(),
        origin_galaxy_id: None,
    };
    let bound = StreamManifestDescriptor {
        origin_galaxy_id: Some("origin-a".into()),
        ..unbound.clone()
    };

    for pair in [vec![unbound.clone(), bound.clone()], vec![bound, unbound]] {
        let err = settler
            .settle(&pair, &trust, Duration::from_secs(5))
            .await
            .expect_err("conflicting descriptor origin_galaxy_id must be rejected in either order");
        assert!(
            matches!(err, SettleError::ConflictingDescriptor { .. }),
            "expected ConflictingDescriptor, got {err:?}"
        );
    }
}

#[tokio::test]
async fn fetch_chunk_to_file_preserves_destination_on_rejected_url() {
    let dir = TempDir::new("fetch-preserve-dest");
    let dest = dir.path().join("existing.tre");
    fs::write(&dest, b"1234567").unwrap();

    let fetcher = AssetFetcher::new(FetchPolicy::default()).unwrap();
    let err = fetcher
        .fetch_chunk_to_file("http://example.com/evil.tre", &dest, 1024, |_, _| {})
        .await
        .expect_err("non-https URL must be rejected");
    assert!(matches!(err, FetchError::DisallowedUrl { .. }));
    assert_eq!(
        fs::read(&dest).unwrap(),
        b"1234567",
        "rejected URL must never truncate an existing destination file"
    );
}

#[cfg(unix)]
#[test]
fn cache_rejects_symlinked_leases_dir_and_lockfiles() {
    use std::os::unix::fs::symlink;

    let base = TempDir::new("cache-leases-symlink");
    let outside_dir = base.path().join("outside");
    fs::create_dir_all(&outside_dir).unwrap();
    let victim_file = outside_dir.join("sentinel.txt");
    fs::write(&victim_file, b"DO_NOT_TOUCH").unwrap();

    // Case 1: symlinked `leases/` directory must be rejected without touching external files.
    let cache_sym_leases = base.path().join("cache_sym_leases");
    fs::create_dir_all(&cache_sym_leases).unwrap();
    symlink(&outside_dir, cache_sym_leases.join("leases")).unwrap();
    let err = AssetCache::open(CacheConfig::new(&cache_sym_leases).with_quota_bytes(1024 * 1024))
        .expect_err("symlinked leases/ directory must be rejected");
    assert!(
        matches!(err, CacheError::SymlinkNotAllowed { .. }),
        "expected SymlinkNotAllowed, got {err:?}"
    );
    assert_eq!(fs::read(&victim_file).unwrap(), b"DO_NOT_TOUCH");

    // Case 2: symlinked `.cache.lock` and `.cache.mutate.lock` must be rejected.
    for lock_name in [".cache.lock", ".cache.mutate.lock"] {
        let cache_sym_lock = base.path().join(format!("cache_sym_{lock_name}"));
        fs::create_dir_all(&cache_sym_lock).unwrap();
        symlink(&victim_file, cache_sym_lock.join(lock_name)).unwrap();
        let err = AssetCache::open(CacheConfig::new(&cache_sym_lock).with_quota_bytes(1024 * 1024))
            .expect_err("symlinked cache lockfile must be rejected");
        assert!(
            matches!(err, CacheError::SymlinkNotAllowed { .. }),
            "expected SymlinkNotAllowed for {lock_name}, got {err:?}"
        );
        assert_eq!(fs::read(&victim_file).unwrap(), b"DO_NOT_TOUCH");
    }

    // Case 3: real `leases/` reaps stale unlocked `sg-lease-*.lease` files while preserving
    // unowned files and rejecting symlinked lease files.
    let cache_real = base.path().join("cache_real");
    fs::create_dir_all(cache_real.join("leases")).unwrap();
    let foreign_note = cache_real.join("leases/keep_me.txt");
    let stale_lease = cache_real.join("leases/sg-lease-99999-1-1.lease");
    fs::write(&foreign_note, b"KEEP_FOREIGN").unwrap();
    fs::write(&stale_lease, format!("{}\n", "a".repeat(64))).unwrap();

    let cache =
        AssetCache::open(CacheConfig::new(&cache_real).with_quota_bytes(1024 * 1024)).unwrap();
    assert!(
        foreign_note.is_file(),
        "unowned files in leases/ must never be deleted"
    );
    assert!(
        !stale_lease.exists(),
        "unlocked stale sg-lease-*.lease file must be reaped on startup"
    );
    drop(cache);

    symlink(
        &victim_file,
        cache_real.join("leases/sg-lease-88888-1-1.lease"),
    )
    .unwrap();
    let err = AssetCache::open(CacheConfig::new(&cache_real).with_quota_bytes(1024 * 1024))
        .expect_err("symlinked lease file must be rejected");
    assert!(
        matches!(err, CacheError::SymlinkNotAllowed { .. }),
        "expected SymlinkNotAllowed for symlinked lease file, got {err:?}"
    );
    assert_eq!(fs::read(&victim_file).unwrap(), b"DO_NOT_TOUCH");
}

/// Child-process worker entry point invoked by the real multi-process tests below via
/// `Command::new(std::env::current_exe())`. No-ops immediately when run directly by `cargo test`.
#[test]
fn multi_process_cache_worker() {
    use std::io::{BufRead as _, BufReader, Write as _};

    let Ok(mode) = std::env::var("SG_ASSETS_MULTI_PROC_WORKER") else {
        return;
    };
    let cache_dir = PathBuf::from(
        std::env::var("SG_ASSETS_WORKER_CACHE_DIR").expect("missing worker cache dir"),
    );

    let stdin = std::io::stdin();
    let mut stdin_lines = BufReader::new(stdin.lock()).lines();
    let mut stdout = std::io::stdout();

    match mode.as_str() {
        "settler_hold_lease" => {
            let manifest_url =
                std::env::var("SG_ASSETS_WORKER_MANIFEST_URL").expect("missing manifest url");
            let signature = std::env::var("SG_ASSETS_WORKER_SIGNATURE").expect("missing signature");
            let pack_id = std::env::var("SG_ASSETS_WORKER_PACK_ID").expect("missing pack_id");
            let origin = std::env::var("SG_ASSETS_WORKER_ORIGIN").expect("missing origin");
            let pubkey_b64 =
                std::env::var("SG_ASSETS_WORKER_PUBKEY_B64").expect("missing pubkey_b64");

            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("worker tokio runtime");

            let cache =
                AssetCache::open(CacheConfig::new(&cache_dir).with_quota_bytes(32 * 1024 * 1024))
                    .expect("worker open cache");
            let fetcher = AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true))
                .expect("worker fetcher");
            let settler = AssetSettler::new(cache, fetcher);
            let verifying_key =
                sg_assets::decode_verifying_key(&pubkey_b64).expect("decode worker verifying key");
            let trust = ManifestTrustStore::empty()
                .with_origin_key(origin.clone(), verifying_key)
                .expect("pin worker origin key");

            let settled = rt
                .block_on(settler.settle_with_options(
                    &[StreamManifestDescriptor {
                        pack_id,
                        manifest_url,
                        signature,
                        origin_galaxy_id: Some(origin),
                    }],
                    &trust,
                    Duration::from_secs(10),
                    SettleOptions::default().with_now_unix(1_766_500_010),
                ))
                .expect("worker settle succeeds");

            writeln!(stdout, "READY {}", settled.lease_id).unwrap();
            stdout.flush().unwrap();

            // Keep cache + lease alive until parent sends RELEASE.
            if let Some(Ok(cmd)) = stdin_lines.next() {
                assert_eq!(cmd.trim(), "RELEASE");
            }
            assert!(
                settler.release_lease(settled.lease_id),
                "worker lease release must succeed"
            );
            writeln!(stdout, "RELEASED").unwrap();
            stdout.flush().unwrap();
        }
        "pin_and_evict" => {
            let quota: u64 = std::env::var("SG_ASSETS_WORKER_QUOTA")
                .expect("missing quota")
                .parse()
                .expect("parse quota");
            let cache = AssetCache::open(CacheConfig::new(&cache_dir).with_quota_bytes(quota))
                .expect("worker open cache");

            let blob_a = pseudo_random_bytes(41, 500);
            let blob_b = pseudo_random_bytes(42, 500);
            let sha_a = sha256_hex_bytes(&blob_a);
            let sha_b = sha256_hex_bytes(&blob_b);

            cache.put_blob_bytes(&sha_a, &blob_a).expect("worker put A");
            cache.put_blob_bytes(&sha_b, &blob_b).expect("worker put B");

            // Create a live staging file in `tmp/` to prove sibling open never deletes it.
            let mut staging = cache.create_temp_file().expect("worker staging file");
            staging
                .write_all(b"WORKER_LIVE_STAGE_BYTES")
                .expect("write worker staging");
            let staging_path = staging.path().to_path_buf();

            let lease_ab = cache
                .acquire_lease(&[sha_a.clone(), sha_b.clone()])
                .expect("worker pin A & B");

            writeln!(stdout, "PINNED_BOTH {}", staging_path.display()).unwrap();
            stdout.flush().unwrap();

            let mut lease_a: Option<u64> = None;
            let mut lease_ac: Option<u64> = None;

            for line in stdin_lines.by_ref() {
                let cmd = line.expect("read parent command");
                let trimmed = cmd.trim();
                if trimmed == "PIN_ONLY_A" {
                    // Verify staging file survived sibling open.
                    assert_eq!(
                        fs::read(&staging_path).expect("read surviving staging file"),
                        b"WORKER_LIVE_STAGE_BYTES"
                    );
                    drop(staging);
                    let new_lease = cache
                        .acquire_lease(std::slice::from_ref(&sha_a))
                        .expect("worker pin A");
                    assert!(cache.release_lease(lease_ab.lease_id));
                    lease_a = Some(new_lease.lease_id);
                    writeln!(stdout, "PINNED_A").unwrap();
                    stdout.flush().unwrap();
                    break;
                }
            }

            // Wait for parent to insert C, then pin A & C and wait to be killed (crash test).
            let blob_c = pseudo_random_bytes(43, 500);
            let sha_c = sha256_hex_bytes(&blob_c);
            for line in stdin_lines {
                let cmd = line.expect("read parent command 2");
                let trimmed = cmd.trim();
                if trimmed == "PIN_A_AND_C" {
                    let combined = cache
                        .acquire_lease(&[sha_a.clone(), sha_c.clone()])
                        .expect("worker pin A & C promoted by parent");
                    if let Some(old) = lease_a.take() {
                        assert!(cache.release_lease(old));
                    }
                    lease_ac = Some(combined.lease_id);
                    writeln!(stdout, "PINNED_AC").unwrap();
                    stdout.flush().unwrap();
                } else if trimmed == "EXIT" {
                    if let Some(id) = lease_ac.take() {
                        cache.release_lease(id);
                    }
                    break;
                }
            }
        }
        "hold_mutate_lock" => {
            let lock_file = open_mutate_lock(&cache_dir);
            lock_file.lock().expect("worker lock mutation lockfile");
            writeln!(stdout, "LOCKED").unwrap();
            stdout.flush().unwrap();
            // Hold the lock until the parent replies or closes the pipe.
            let _ = stdin_lines.next();
        }
        other => panic!("unexpected worker mode `{other}`"),
    }
}

fn spawn_cache_worker(
    mode: &str,
    cache_dir: &Path,
    extra_env: &[(&str, String)],
) -> std::process::Child {
    let exe = std::env::current_exe().expect("current test binary path");
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--exact")
        .arg("multi_process_cache_worker")
        .arg("--nocapture")
        .env("SG_ASSETS_MULTI_PROC_WORKER", mode)
        .env("SG_ASSETS_WORKER_CACHE_DIR", cache_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::inherit());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.spawn().expect("spawn multi-process cache worker")
}

fn read_worker_line(
    reader: &mut std::io::BufReader<std::process::ChildStdout>,
    expected_prefix: &str,
) -> String {
    use std::io::BufRead as _;

    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read worker stdout");
        assert!(
            n > 0,
            "worker exited before emitting `{expected_prefix}` line"
        );
        let trimmed = line.trim();
        if trimmed.starts_with(expected_prefix) {
            return trimmed.to_owned();
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_process_concurrent_settlers_share_cache_with_zero_http_hit() {
    use std::io::{BufReader, Write as _};

    let srv_dir = TempDir::new("mp-srv");
    let cache_dir = TempDir::new("mp-cache");
    let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
    let signer = ManifestSigner::from_seed([0x88; 32]);
    let built = build_multi_chunk_pack(&server.base_url(), &signer);
    DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();

    let pubkey_b64 = encode_verifying_key(&signer.verifying_key());
    let manifest_url = server.manifest_url("festival");
    let signature = built.signed_manifest.signature.clone();
    let pack_id = built
        .signed_manifest
        .manifest
        .asset_pack_id
        .as_str()
        .to_owned();
    let origin = built.signed_manifest.manifest.origin_galaxy_id.clone();

    // Process 1 settles via HTTP and stays alive holding its AssetCache and MountLease.
    let mut child = spawn_cache_worker(
        "settler_hold_lease",
        cache_dir.path(),
        &[
            ("SG_ASSETS_WORKER_MANIFEST_URL", manifest_url.clone()),
            ("SG_ASSETS_WORKER_SIGNATURE", signature.clone()),
            ("SG_ASSETS_WORKER_PACK_ID", pack_id.clone()),
            ("SG_ASSETS_WORKER_ORIGIN", origin.clone()),
            ("SG_ASSETS_WORKER_PUBKEY_B64", pubkey_b64.clone()),
        ],
    );
    let mut child_stdin = child.stdin.take().unwrap();
    let mut child_stdout = BufReader::new(child.stdout.take().unwrap());

    let ready_line = read_worker_line(&mut child_stdout, "READY ");
    assert!(ready_line.starts_with("READY "));
    assert!(
        server.request_count() >= 2,
        "Process 1 must have downloaded manifest + chunks over HTTP"
    );

    // Reset HTTP request counter while Process 1 is STILL ALIVE holding its cache + lease.
    server.reset_request_count();

    // Process 2 opens the EXACT SAME cache_dir concurrently (no CacheLocked!) and settles with
    // ZERO HTTP requests, sharing blobs & manifest promoted by Process 1.
    let cache2 =
        AssetCache::open(CacheConfig::new(cache_dir.path()).with_quota_bytes(32 * 1024 * 1024))
            .expect("Process 2 must open shared cache_dir concurrently without CacheLocked");
    let fetcher2 =
        AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
    let settler2 = AssetSettler::new(cache2.clone(), fetcher2);
    let trust = ManifestTrustStore::empty()
        .with_origin_key(origin.clone(), signer.verifying_key())
        .unwrap();

    let settled2 = settler2
        .settle_with_options(
            &[StreamManifestDescriptor {
                pack_id: pack_id.clone(),
                manifest_url: manifest_url.clone(),
                signature: signature.clone(),
                origin_galaxy_id: Some(origin.clone()),
            }],
            &trust,
            Duration::from_secs(10),
            SettleOptions::default().with_now_unix(1_766_500_020),
        )
        .await
        .expect("Process 2 settle must succeed concurrently against shared cache");
    assert_eq!(
        server.request_count(),
        0,
        "Process 2 must get a 0-HTTP cache hit from blobs cached by Process 1"
    );
    assert_eq!(
        cache2.stats().active_leases,
        2,
        "stats must reflect both Process 1 and Process 2 active leases"
    );

    // Also verify a C FFI client handle (`sg_assets_settler_new`) succeeds concurrently with 0 HTTP!
    let cache_dir_c = CString::new(cache_dir.path().to_str().unwrap()).unwrap();
    let ffi_req = serde_json::json!({
        "pinned_keys": { origin.clone(): [pubkey_b64] },
        "descriptors": [{
            "module_id": pack_id,
            "manifest_url": manifest_url,
            "signature": signature,
            "origin_galaxy_id": origin,
        }],
        "now_unix": 1_766_500_030u64,
    });
    let ffi_req_c = CString::new(ffi_req.to_string()).unwrap();
    let ffi_ok = tokio::task::spawn_blocking(move || unsafe {
        let handle = sg_assets_settler_new(cache_dir_c.as_ptr(), 32 * 1024 * 1024, true);
        assert!(
            !handle.is_null(),
            "C FFI sg_assets_settler_new must succeed concurrently with another process"
        );
        let mut out_json: *mut c_char = ptr::null_mut();
        let mut out_err: *mut c_char = ptr::null_mut();
        let ok = sg_assets_settle(
            handle,
            ffi_req_c.as_ptr(),
            10_000,
            &mut out_json,
            &mut out_err,
        );
        assert!(ok, "C FFI settle must succeed concurrently");
        let parsed: SettledSpaceAssets =
            serde_json::from_str(CStr::from_ptr(out_json).to_str().unwrap()).unwrap();
        sg_assets_string_free(out_json);
        if !out_err.is_null() {
            sg_assets_string_free(out_err);
        }
        assert!(sg_assets_release_lease(handle, parsed.lease_id));
        sg_assets_settler_free(handle);
        ok
    })
    .await
    .unwrap();
    assert!(ffi_ok);
    assert_eq!(
        server.request_count(),
        0,
        "C FFI concurrent settle must also make 0 HTTP requests"
    );

    // Ask Process 1 to release its lease and exit cleanly.
    writeln!(child_stdin, "RELEASE").unwrap();
    child_stdin.flush().unwrap();
    let released_line = read_worker_line(&mut child_stdout, "RELEASED");
    assert_eq!(released_line, "RELEASED");
    let status = child.wait().expect("wait worker exit");
    assert!(status.success(), "worker exited with {status:?}");

    assert_eq!(cache2.stats().active_leases, 1);
    assert!(settler2.release_lease(settled2.lease_id));
    assert_eq!(cache2.stats().active_leases, 0);
    assert_eq!(cache2.stats().pinned_blob_count, 0);
    assert_eq!(
        fs::read_dir(cache_dir.path().join("leases"))
            .unwrap()
            .count(),
        0,
        "all lease files must be cleaned up after both processes release their leases"
    );

    server.shutdown().await;
}

#[test]
fn multi_process_lease_pinning_eviction_and_crash_recovery() {
    use std::io::{BufReader, Write as _};

    let dir = TempDir::new("mp-lease-evict");
    let quota = 1_100u64; // Fits two 500-byte blobs, not three.

    let blob_a = pseudo_random_bytes(41, 500);
    let blob_b = pseudo_random_bytes(42, 500);
    let blob_c = pseudo_random_bytes(43, 500);
    let sha_a = sha256_hex_bytes(&blob_a);
    let sha_b = sha256_hex_bytes(&blob_b);
    let sha_c = sha256_hex_bytes(&blob_c);

    // Process 1 puts A & B, creates a live staging file, and pins both A & B.
    let mut child = spawn_cache_worker(
        "pin_and_evict",
        dir.path(),
        &[("SG_ASSETS_WORKER_QUOTA", quota.to_string())],
    );
    let mut child_stdin = child.stdin.take().unwrap();
    let mut child_stdout = BufReader::new(child.stdout.take().unwrap());

    let pinned_both = read_worker_line(&mut child_stdout, "PINNED_BOTH ");
    let worker_stage_path = PathBuf::from(pinned_both.strip_prefix("PINNED_BOTH ").unwrap());
    assert!(worker_stage_path.is_file());

    // Process 2 opens the SAME cache_dir concurrently while Process 1 is live.
    let cache2 = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(quota))
        .expect("Process 2 must open shared cache without CacheLocked");

    // 1. Opening Process 2 MUST NOT wipe Process 1's live staging file.
    assert!(
        worker_stage_path.is_file(),
        "Process 2 startup must preserve Process 1's live staging file"
    );

    // 2. Process 2 sees Process 1's cached blobs and active cross-process lease pins.
    assert!(cache2.contains_blob(&sha_a));
    assert!(cache2.contains_blob(&sha_b));
    let stats = cache2.stats();
    assert_eq!(stats.blob_count, 2);
    assert_eq!(stats.blob_bytes, 1_000);
    assert_eq!(stats.active_leases, 1);
    assert_eq!(stats.pinned_blob_count, 2);
    assert_eq!(stats.pinned_blob_bytes, 1_000);

    // 3. Process 2 CANNOT evict blobs A or B while Process 1 holds its MountLease!
    let err = cache2
        .put_blob_bytes(&sha_c, &blob_c)
        .expect_err("Process 2 must refuse to evict blobs pinned by Process 1");
    assert!(
        matches!(
            err,
            CacheError::QuotaExceeded {
                required: 500,
                quota: 1_100,
                pinned_bytes: 1_000,
                ..
            }
        ),
        "expected QuotaExceeded with 1000 pinned bytes, got {err:?}"
    );
    assert!(cache2.contains_blob(&sha_a));
    assert!(cache2.contains_blob(&sha_b));
    assert!(!cache2.contains_blob(&sha_c));

    // 4. Process 1 pins ONLY A (unpinning B). Process 2 putting C MUST evict B and keep A!
    writeln!(child_stdin, "PIN_ONLY_A").unwrap();
    child_stdin.flush().unwrap();
    assert_eq!(read_worker_line(&mut child_stdout, "PINNED_A"), "PINNED_A");

    cache2
        .put_blob_bytes(&sha_c, &blob_c)
        .expect("Process 2 put C must succeed by evicting unpinned B while preserving pinned A");
    assert!(
        cache2.contains_blob(&sha_a),
        "Process 1's pinned blob A must survive eviction"
    );
    assert!(
        !cache2.contains_blob(&sha_b),
        "unpinned blob B must be evicted to fit C"
    );
    assert!(cache2.contains_blob(&sha_c));

    // 5. Process 1 pins BOTH A and C (including C promoted by Process 2!), then is HARD-KILLED
    //    without releasing its lease. Process 2 must first be blocked, then automatically recover
    //    and reap the dead lease file after the crash!
    writeln!(child_stdin, "PIN_A_AND_C").unwrap();
    child_stdin.flush().unwrap();
    assert_eq!(
        read_worker_line(&mut child_stdout, "PINNED_AC"),
        "PINNED_AC"
    );

    let err2 = cache2
        .put_blob_bytes(&sha_b, &blob_b)
        .expect_err("Process 1 pinning A & C must block Process 2 from evicting either");
    assert!(matches!(err2, CacheError::QuotaExceeded { .. }));

    // Simulate sudden crash (SIGKILL / TerminateProcess): no Drop or release_lease runs!
    child.kill().expect("kill worker process");
    let _ = child.wait();

    // Immediately after crash, OS has released Process 1's flock on its lease file, so Process 2
    // reaps the stale lease file and succeeds in evicting an unpinned blob to store B.
    cache2
        .put_blob_bytes(&sha_b, &blob_b)
        .expect("Process 2 must automatically recover from crashed Process 1's stale lease");
    assert!(cache2.contains_blob(&sha_b));
    assert_eq!(cache2.stats().active_leases, 0);
    assert_eq!(cache2.stats().pinned_blob_count, 0);
    assert_eq!(
        fs::read_dir(dir.path().join("leases")).unwrap().count(),
        0,
        "stale lease file from crashed Process 1 must be automatically unlinked"
    );
}

fn open_mutate_lock(cache_dir: &Path) -> fs::File {
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(cache_dir.join(".cache.mutate.lock"))
        .expect("open mutation lockfile")
}

/// Served multi-chunk pack plus everything needed to settle it into a cache.
struct SettleFixture {
    server: DevAssetServer,
    _srv_dir: TempDir,
    built: BuiltPack,
    trust: ManifestTrustStore,
    descriptor: StreamManifestDescriptor,
}

impl SettleFixture {
    async fn new(label: &str) -> Self {
        let srv_dir = TempDir::new(label);
        let server = DevAssetServer::bind_loopback(srv_dir.path()).await.unwrap();
        let signer = ManifestSigner::from_seed([0x5A; 32]);
        let built = build_multi_chunk_pack(&server.base_url(), &signer);
        DevAssetServer::stage_built_pack(srv_dir.path(), "festival", &built).unwrap();
        let trust = ManifestTrustStore::empty()
            .with_origin_key("lowlight", signer.verifying_key())
            .unwrap();
        let descriptor = StreamManifestDescriptor {
            pack_id: "lowlight.shared.assets.festival_wear.v1".into(),
            manifest_url: server.manifest_url("festival"),
            signature: built.signed_manifest.signature.clone(),
            origin_galaxy_id: Some("lowlight".into()),
        };
        Self {
            server,
            _srv_dir: srv_dir,
            built,
            trust,
            descriptor,
        }
    }

    async fn settle(
        &self,
        cache: &AssetCache,
        deadline: Duration,
        on_progress: impl Fn(SettleProgress) + Send + Sync + 'static,
    ) -> Result<SettledSpaceAssets, SettleError> {
        let fetcher =
            AssetFetcher::new(FetchPolicy::default().with_allow_loopback_http(true)).unwrap();
        AssetSettler::new(cache.clone(), fetcher)
            .settle_with_options(
                std::slice::from_ref(&self.descriptor),
                &self.trust,
                deadline,
                SettleOptions::default()
                    .with_now_unix(1_766_500_010)
                    .with_progress_callback(Arc::new(on_progress)),
            )
            .await
    }
}

#[test]
fn promotion_replaces_same_length_corrupted_destination() {
    let dir = TempDir::new("cache-corrupt-dest");
    // Fits exactly two blobs, so replacing the corrupted one must not need extra room.
    let cache = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(1_000)).unwrap();
    let good = pseudo_random_bytes(71, 500);
    let neighbor = pseudo_random_bytes(72, 500);
    let sha = sha256_hex_bytes(&good);
    let neighbor_sha = sha256_hex_bytes(&neighbor);
    cache.put_blob_bytes(&neighbor_sha, &neighbor).unwrap();

    let dest = cache.blob_path(&sha).unwrap();
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, pseudo_random_bytes(73, 500)).unwrap();

    let promoted = cache.put_blob_bytes(&sha, &good).unwrap();
    assert_eq!(promoted, dest);
    assert_eq!(fs::read(&promoted).unwrap(), good);
    assert!(
        cache.contains_blob(&neighbor_sha),
        "replacing a corrupted blob must not evict its neighbors"
    );
    assert_eq!(cache.stats().blob_bytes, 1_000);

    // A destination that already holds the verified bytes is reused, not rewritten.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let inode = fs::metadata(&dest).unwrap().ino();
        cache.put_blob_bytes(&sha, &good).unwrap();
        assert_eq!(fs::metadata(&dest).unwrap().ino(), inode);
    }
}

#[tokio::test]
async fn settle_never_returns_corrupted_blob_planted_between_miss_and_promotion() {
    let fixture = SettleFixture::new("srv-planted-blob").await;
    let cache_dir = TempDir::new("cache-planted-blob");
    let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();

    let targets: Vec<(PathBuf, usize)> = fixture
        .built
        .signed_manifest
        .manifest
        .bundles
        .iter()
        .map(|b| (cache.blob_path(&b.sha256).unwrap(), b.size_bytes as usize))
        .collect();
    let planted = Arc::new(AtomicBool::new(false));
    let planted_cb = Arc::clone(&planted);

    // Bytes are only reported after every cache lookup has missed and before any promotion.
    let settled = fixture
        .settle(&cache, Duration::from_secs(10), move |p| {
            if p.downloaded_bytes > 0 && !planted_cb.swap(true, Ordering::SeqCst) {
                for (path, len) in &targets {
                    assert!(!path.exists());
                    fs::create_dir_all(path.parent().unwrap()).unwrap();
                    fs::write(path, vec![0xEE; *len]).unwrap();
                }
            }
        })
        .await
        .expect("settle replaces the planted files");

    assert!(planted.load(Ordering::SeqCst));
    let paths = &settled.packs[0].local_tre_paths;
    assert!(!paths.is_empty());
    for path in paths {
        let digest = sha256_hex_bytes(&fs::read(path).unwrap());
        assert_eq!(path.file_stem().unwrap().to_str().unwrap(), digest);
    }
    assert!(cache.release_lease(settled.lease_id));
    fixture.server.shutdown().await;
}

#[test]
fn replacing_a_corrupted_blob_still_enforces_the_quota() {
    let dir = TempDir::new("cache-corrupt-quota");
    let cache = AssetCache::open(CacheConfig::new(dir.path()).with_quota_bytes(600)).unwrap();
    let good = pseudo_random_bytes(74, 500);
    let neighbor = pseudo_random_bytes(75, 500);
    let sha = sha256_hex_bytes(&good);
    let neighbor_sha = sha256_hex_bytes(&neighbor);
    cache.put_blob_bytes(&neighbor_sha, &neighbor).unwrap();
    let lease = cache
        .acquire_lease(std::slice::from_ref(&neighbor_sha))
        .unwrap();

    let dest = cache.blob_path(&sha).unwrap();
    fs::create_dir_all(dest.parent().unwrap()).unwrap();
    fs::write(&dest, pseudo_random_bytes(76, 500)).unwrap();
    assert_eq!(cache.stats().blob_bytes, 1_000);

    // The incoming blob is no larger than the one it replaces, but the total would stay at 1,000.
    assert_eq!(
        cache.put_blob_bytes(&sha, &good),
        Err(CacheError::QuotaExceeded {
            required: 500,
            available: 100,
            quota: 600,
            pinned_bytes: 500,
        })
    );
    assert!(!dest.exists(), "the corrupted copy must not keep its space");
    assert!(cache.contains_blob(&neighbor_sha));
    assert_eq!(cache.stats().blob_bytes, 500);

    // With the neighbor unpinned it is evicted, although the replaced file has the same size.
    assert!(cache.release_lease(lease.lease_id));
    fs::write(&dest, pseudo_random_bytes(76, 500)).unwrap();
    cache.put_blob_bytes(&sha, &good).unwrap();
    assert_eq!(fs::read(&dest).unwrap(), good);
    assert!(!cache.contains_blob(&neighbor_sha));
    assert_eq!(cache.stats().blob_bytes, 500);
}

#[tokio::test]
async fn settle_fails_when_a_verified_blob_is_substituted_before_the_final_lease() {
    let fixture = SettleFixture::new("srv-substituted-blob").await;
    let cache_dir = TempDir::new("cache-substituted-blob");
    let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
    let settled = fixture
        .settle(&cache, Duration::from_secs(10), |_| {})
        .await
        .unwrap();
    assert!(cache.release_lease(settled.lease_id));
    let paths = settled.packs[0].local_tre_paths.clone();
    assert!(paths.len() >= 2);

    for victim in paths {
        let original = fs::read(&victim).unwrap();
        let substituted = Arc::new(AtomicBool::new(false));
        let on_progress = {
            let (victim, substituted) = (victim.clone(), Arc::clone(&substituted));
            let (len, leases_dir) = (original.len(), cache_dir.path().join("leases"));
            // Completion of the last cache hit is reported after every blob was verified and
            // before the final lease is taken.
            move |p: SettleProgress| {
                if p.completed_chunks == p.total_chunks && !substituted.swap(true, Ordering::SeqCst)
                {
                    let live_leases = fs::read_dir(&leases_dir).unwrap().count();
                    assert_eq!(live_leases, p.total_chunks, "only temporary leases exist");
                    fs::remove_file(&victim).unwrap();
                    fs::write(&victim, vec![0xEE; len]).unwrap();
                }
            }
        };

        let err = fixture
            .settle(&cache, Duration::from_secs(10), on_progress)
            .await
            .expect_err("a substituted blob must never be returned");
        assert!(substituted.load(Ordering::SeqCst));
        assert_eq!(
            err,
            SettleError::Cache(CacheError::BlobSubstituted {
                path: victim.clone()
            })
        );
        assert_eq!(cache.stats().active_leases, 0);
        assert_eq!(
            fs::read_dir(cache_dir.path().join("leases"))
                .unwrap()
                .count(),
            0
        );

        fs::remove_file(&victim).unwrap();
        fs::write(&victim, original).unwrap();
    }

    let settled = fixture
        .settle(&cache, Duration::from_secs(10), |_| {})
        .await
        .expect("settle succeeds with the original contents back in place");
    assert!(cache.release_lease(settled.lease_id));
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn settle_fails_when_the_final_progress_callback_changes_a_blob() {
    let fixture = SettleFixture::new("srv-final-callback").await;
    let replace = |path: &Path| {
        let len = fs::read(path).unwrap().len();
        fs::remove_file(path).unwrap();
        fs::write(path, vec![0xEE; len]).unwrap();
    };
    // Same file, length, and write time, with other contents.
    let rewrite_in_place = |path: &Path| {
        let before = fs::metadata(path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        fs::write(path, vec![0xEE; before.len() as usize]).unwrap();
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(before.modified().unwrap()).unwrap();
        let after = file.metadata().unwrap();
        assert_eq!(after.len(), before.len());
        assert_eq!(after.modified().unwrap(), before.modified().unwrap());
    };
    let tampers: [(&str, fn(&Path)); 2] = [("replaced", replace), ("rewritten", rewrite_in_place)];

    for (label, tamper) in tampers {
        let cache_dir = TempDir::new(&format!("cache-final-callback-{label}"));
        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        // The last digest in order is also the last one the final verification reads.
        let victim = fixture
            .built
            .chunks
            .iter()
            .map(|chunk| cache.blob_path(&sha256_hex_bytes(&chunk.bytes)).unwrap())
            .max()
            .unwrap();
        let tampered = Arc::new(AtomicUsize::new(0));
        let on_progress = {
            let (victim, tampered) = (victim.clone(), Arc::clone(&tampered));
            let leases_dir = cache_dir.path().join("leases");
            // Downloads are promoted only after all of them were reported complete, so the blob
            // exists during the final callback alone.
            move |p: SettleProgress| {
                if p.percent == 100 && victim.exists() {
                    let live_leases = fs::read_dir(&leases_dir).unwrap().count();
                    assert_eq!(live_leases, 1, "only the consolidated lease exists");
                    tamper(&victim);
                    tampered.fetch_add(1, Ordering::SeqCst);
                }
            }
        };

        let err = fixture
            .settle(&cache, Duration::from_secs(10), on_progress)
            .await
            .expect_err("a blob changed by the final callback must never be returned");
        assert_eq!(tampered.load(Ordering::SeqCst), 1, "{label}");
        assert_eq!(
            err,
            SettleError::Cache(CacheError::BlobSubstituted { path: victim }),
            "{label}"
        );
        assert_eq!(cache.stats().active_leases, 0, "{label}");
        assert_eq!(cache.stats().pinned_blob_count, 0, "{label}");
        let leases = fs::read_dir(cache_dir.path().join("leases")).unwrap();
        assert_eq!(leases.count(), 0, "{label}");
    }
    fixture.server.shutdown().await;
}

/// Windows refuses to rename a directory that a client holds open.
#[cfg(unix)]
#[test]
fn client_joining_after_the_lease_directory_was_replaced_cannot_evict_pinned_blobs() {
    use std::io::BufReader;

    let dir = TempDir::new("cache-leases-moved");
    let config = CacheConfig::new(dir.path()).with_quota_bytes(1_100);
    let [blob_a, blob_b, blob_c] = [41, 42, 43].map(|seed| pseudo_random_bytes(seed, 500));
    let [sha_a, sha_b, sha_c] = [&blob_a, &blob_b, &blob_c].map(|blob| sha256_hex_bytes(blob));

    // Another process pins both blobs, which fill the quota.
    let mut child = spawn_cache_worker(
        "pin_and_evict",
        dir.path(),
        &[("SG_ASSETS_WORKER_QUOTA", "1100".to_owned())],
    );
    let mut child_stdout = BufReader::new(child.stdout.take().unwrap());
    read_worker_line(&mut child_stdout, "PINNED_BOTH ");

    let leases = dir.path().join("leases");
    let moved = dir.path().join("leases-moved");
    fs::rename(&leases, &moved).unwrap();

    // Opening once creates an empty `leases/`; the second attempt finds it in place.
    for _ in 0..2 {
        let joined = AssetCache::open(config.clone())
            .and_then(|cache| cache.put_blob_bytes(&sha_c, &blob_c).map(drop));
        assert_eq!(
            joined,
            Err(CacheError::LeaseDirectoryMismatch {
                path: leases.clone()
            })
        );
        for (sha, blob) in [(&sha_a, &blob_a), (&sha_b, &blob_b)] {
            let path = dir.path().join(format!("blobs/{}/{sha}.tre", &sha[..2]));
            assert_eq!(&fs::read(path).unwrap(), blob, "a pinned blob was evicted");
        }
    }

    // With the original directory back, the sibling's pins are visible and respected.
    fs::remove_dir(&leases).unwrap();
    fs::rename(&moved, &leases).unwrap();
    let cache = AssetCache::open(config.clone()).expect("the recorded directory is accepted");
    assert!(matches!(
        cache.put_blob_bytes(&sha_c, &blob_c),
        Err(CacheError::QuotaExceeded {
            pinned_bytes: 1_000,
            ..
        })
    ));
    drop(cache);

    // Once no client is left, a new `leases/` is simply adopted.
    child.kill().unwrap();
    child.wait().unwrap();
    fs::rename(&leases, &moved).unwrap();
    let cache = AssetCache::open(config).expect("a sole opener records its own directory");
    cache.put_blob_bytes(&sha_c, &blob_c).unwrap();
    assert!(cache.contains_blob(&sha_c));
}

#[cfg(unix)]
#[test]
fn lease_cleanup_never_leaves_the_pinned_directory_after_path_replacement() {
    use std::os::unix::fs::symlink;

    // (replaced path relative to the cache root, whether the lease is released or dropped)
    for (case, (replaced, release)) in
        [("", true), ("", false), ("leases", true), ("leases", false)]
            .into_iter()
            .enumerate()
    {
        let base = TempDir::new(&format!("cache-swap-{case}"));
        let root = base.path().join("cache");
        let cache = AssetCache::open(CacheConfig::new(&root).with_quota_bytes(600)).unwrap();
        let blob = pseudo_random_bytes(81, 500);
        let sha = sha256_hex_bytes(&blob);
        cache.put_blob_bytes(&sha, &blob).unwrap();
        let lease = cache.acquire_lease(std::slice::from_ref(&sha)).unwrap();
        let staging = cache.create_temp_file().unwrap();

        let entry_name = |dir: PathBuf| {
            let mut entries = fs::read_dir(dir).unwrap();
            entries.next().unwrap().unwrap().file_name()
        };
        let lease_name = entry_name(root.join("leases"));
        let stage_name = entry_name(root.join("tmp"));

        // Mirror the cache layout outside it, with files of the exact names cleanup will unlink.
        let outside = base.path().join("outside");
        let sentinels = [
            Path::new("leases").join(&lease_name),
            Path::new("tmp").join(&stage_name),
            Path::new("blobs")
                .join(&sha[..2])
                .join(format!("{sha}.tre")),
        ]
        .map(|relative| outside.join(relative));
        for sentinel in &sentinels {
            fs::create_dir_all(sentinel.parent().unwrap()).unwrap();
            fs::write(sentinel, b"OUTSIDE").unwrap();
        }
        fs::create_dir_all(outside.join("manifests")).unwrap();

        let original = base.path().join("original");
        let (link, target) = if replaced.is_empty() {
            (root.clone(), outside.clone())
        } else {
            (root.join(replaced), outside.join(replaced))
        };
        fs::rename(&link, &original).unwrap();
        symlink(target, link).unwrap();

        // Nothing may be stored in, evicted from, or handed out of a replaced cache.
        let other = pseudo_random_bytes(82, 500);
        let err = cache
            .put_blob_bytes(&sha256_hex_bytes(&other), &other)
            .expect_err("a replaced cache directory must be refused");
        assert!(
            matches!(err, CacheError::SymlinkNotAllowed { .. }),
            "expected SymlinkNotAllowed, got {err:?}"
        );
        assert!(cache.get_blob(&sha).is_none());

        drop(staging);
        if release {
            assert!(cache.release_lease(lease.lease_id));
            assert!(!cache.release_lease(lease.lease_id));
        }
        drop(cache);

        for sentinel in &sentinels {
            assert_eq!(
                fs::read(sentinel).unwrap(),
                b"OUTSIDE",
                "cleanup must not touch {}",
                sentinel.display()
            );
        }
        let pinned_leases = if replaced.is_empty() {
            original.join("leases")
        } else {
            original
        };
        assert_eq!(
            fs::read_dir(pinned_leases).unwrap().count(),
            0,
            "the lease file must be removed from the directory it was created in"
        );
    }
}

#[cfg(unix)]
#[test]
fn release_lease_leaves_a_substituted_lease_entry_in_place() {
    let dir = TempDir::new("cache-lease-entry-swap");
    let cache = AssetCache::open(CacheConfig::new(dir.path())).unwrap();
    let blob = pseudo_random_bytes(83, 500);
    let sha = sha256_hex_bytes(&blob);
    cache.put_blob_bytes(&sha, &blob).unwrap();
    let lease = cache.acquire_lease(std::slice::from_ref(&sha)).unwrap();

    let mut entries = fs::read_dir(dir.path().join("leases")).unwrap();
    let lease_path = entries.next().unwrap().unwrap().path();
    fs::remove_file(&lease_path).unwrap();
    fs::write(&lease_path, b"SUBSTITUTE").unwrap();

    assert!(cache.release_lease(lease.lease_id));
    assert_eq!(fs::read(&lease_path).unwrap(), b"SUBSTITUTE");
}

#[tokio::test]
async fn settle_honors_deadline_while_another_process_holds_the_mutation_lock() {
    use std::io::{BufReader, Write as _};

    let fixture = SettleFixture::new("srv-stalled-sibling").await;
    let cache_dir = TempDir::new("cache-stalled-sibling");
    let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();

    let mut child = spawn_cache_worker("hold_mutate_lock", cache_dir.path(), &[]);
    let mut child_stdin = child.stdin.take().unwrap();
    let mut child_stdout = BufReader::new(child.stdout.take().unwrap());
    read_worker_line(&mut child_stdout, "LOCKED");

    // Threads of this process that wait for a sibling without a deadline must not hold anything
    // `settle` needs.
    let blob = pseudo_random_bytes(91, 500);
    let sha = sha256_hex_bytes(&blob);
    let blocked_put = std::thread::spawn({
        let (cache, sha) = (cache.clone(), sha.clone());
        move || cache.put_blob_bytes(&sha, &blob)
    });
    let other_dir = TempDir::new("cache-stalled-open");
    let other_lock = open_mutate_lock(other_dir.path());
    other_lock.lock().unwrap();
    let blocked_open = std::thread::spawn({
        let config = CacheConfig::new(other_dir.path());
        move || AssetCache::open(config).map(drop)
    });
    std::thread::sleep(Duration::from_millis(50));
    assert!(!blocked_put.is_finished() && !blocked_open.is_finished());

    let started = std::time::Instant::now();
    let err = fixture
        .settle(&cache, Duration::from_millis(150), |_| {})
        .await
        .expect_err("a held mutation lock must not outlast the deadline");
    let elapsed = started.elapsed();
    assert_eq!(err, SettleError::DeadlineExceeded { deadline_ms: 150 });
    assert!(
        elapsed >= Duration::from_millis(150) && elapsed < Duration::from_millis(600),
        "settle returned after {elapsed:?}"
    );

    writeln!(child_stdin, "UNLOCK").unwrap();
    assert!(child.wait().unwrap().success());
    drop(other_lock);
    blocked_put.join().unwrap().expect("blocked put completes");
    blocked_open
        .join()
        .unwrap()
        .expect("blocked open completes");

    let settled = fixture
        .settle(&cache, Duration::from_secs(10), |_| {})
        .await
        .expect("settle succeeds once the lock is free");
    assert!(cache.release_lease(settled.lease_id));
    fixture.server.shutdown().await;
}

#[tokio::test]
async fn settle_rolls_back_promptly_when_the_mutation_lock_stalls_midway() {
    let fixture = SettleFixture::new("srv-stalled-midway").await;

    // Stall once while pinning cache hits and once while promoting downloaded chunks.
    for warm in [true, false] {
        let cache_dir = TempDir::new("cache-stalled-midway");
        let leases_dir = cache_dir.path().join("leases");
        let cache = AssetCache::open(CacheConfig::new(cache_dir.path())).unwrap();
        if warm {
            let settled = fixture
                .settle(&cache, Duration::from_secs(10), |_| {})
                .await
                .unwrap();
            assert!(settled.packs[0].local_tre_paths.len() >= 2);
            assert!(cache.release_lease(settled.lease_id));
        }

        let lock = Arc::new(open_mutate_lock(cache_dir.path()));
        let stalled = Arc::new(AtomicBool::new(false));
        let on_progress = {
            let (lock, stalled) = (Arc::clone(&lock), Arc::clone(&stalled));
            let leases_dir = leases_dir.clone();
            move |p: SettleProgress| {
                if p.downloaded_bytes > 0 && !stalled.swap(true, Ordering::SeqCst) {
                    lock.lock().unwrap();
                    let live_leases = fs::read_dir(&leases_dir).unwrap().count();
                    assert_eq!(live_leases, usize::from(warm));
                }
            }
        };

        let started = std::time::Instant::now();
        let err = fixture
            .settle(&cache, Duration::from_millis(1_000), on_progress)
            .await
            .expect_err("a lock taken midway must not outlast the deadline");
        let elapsed = started.elapsed();
        assert_eq!(err, SettleError::DeadlineExceeded { deadline_ms: 1_000 });
        assert!(
            elapsed < Duration::from_millis(1_500),
            "settle returned after {elapsed:?}"
        );
        assert!(stalled.load(Ordering::SeqCst));

        // Rollback finished although the lock is still held.
        assert_eq!(fs::read_dir(&leases_dir).unwrap().count(), 0);
        assert_eq!(
            fs::read_dir(cache_dir.path().join("tmp")).unwrap().count(),
            0
        );
        lock.unlock().unwrap();
        assert_eq!(cache.stats().active_leases, 0);
    }
    fixture.server.shutdown().await;
}

#[test]
fn acquire_lease_refuses_more_digests_than_a_lease_file_holds() {
    let dir = TempDir::new("cache-lease-limit");
    let cache = AssetCache::open(CacheConfig::new(dir.path())).unwrap();
    let digests: Vec<String> = (0..=MAX_LEASE_DIGESTS)
        .map(|i| format!("{i:064x}"))
        .collect();

    let err = cache.acquire_lease(&digests).unwrap_err();
    assert_eq!(
        err,
        CacheError::LeaseTooLarge {
            digests: MAX_LEASE_DIGESTS + 1,
            max: MAX_LEASE_DIGESTS,
        }
    );
    // At the limit the size is accepted and the lookup of the absent blobs fails instead.
    assert!(matches!(
        cache.acquire_lease(&digests[1..]),
        Err(CacheError::BlobNotFound(_))
    ));
    assert_eq!(fs::read_dir(dir.path().join("leases")).unwrap().count(), 0);
    assert_eq!(cache.stats().active_leases, 0);
}

#[test]
fn unreadable_lease_does_not_block_open_but_blocks_blob_eviction() {
    let blobs: Vec<Vec<u8>> = (0..3).map(|i| pseudo_random_bytes(101 + i, 500)).collect();
    let shas: Vec<String> = blobs.iter().map(|b| sha256_hex_bytes(b)).collect();

    let mut half_written = format!("{}\n", shas[0]).into_bytes();
    half_written.extend_from_slice(&shas[1].as_bytes()[..20]);
    let cases: [(&str, &[u8], bool); 3] = [
        ("invalid-utf8", b"\xFF\xFE\x80 not a digest\n", true),
        ("half-written", &half_written, true),
        ("no-permission", b"", false),
    ];

    for (label, contents, readable) in cases {
        let dir = TempDir::new(&format!("cache-bad-lease-{label}"));
        let config = CacheConfig::new(dir.path()).with_quota_bytes(1_100);
        let seed = AssetCache::open(config.clone()).unwrap();
        seed.put_blob_bytes(&shas[0], &blobs[0]).unwrap();
        seed.put_blob_bytes(&shas[1], &blobs[1]).unwrap();
        drop(seed);

        let lease_path = dir.path().join("leases/sg-lease-99999-1-1.lease");
        fs::write(&lease_path, contents).unwrap();
        let owner = fs::File::open(&lease_path).unwrap();
        owner.lock_shared().unwrap();
        if !readable {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                fs::set_permissions(&lease_path, fs::Permissions::from_mode(0o000)).unwrap();
            }
            if fs::File::open(&lease_path).is_ok() {
                continue; // Permissions do not apply to this platform or user.
            }
        }

        let cache = AssetCache::open(config)
            .unwrap_or_else(|err| panic!("{label}: open must succeed, got {err:?}"));
        let err = cache.put_blob_bytes(&shas[2], &blobs[2]).unwrap_err();
        assert!(
            matches!(
                err,
                CacheError::QuotaExceeded {
                    required: 500,
                    pinned_bytes: 1_000,
                    ..
                }
            ),
            "{label}: expected QuotaExceeded, got {err:?}"
        );
        assert!(cache.contains_blob(&shas[0]) && cache.contains_blob(&shas[1]));
        assert!(lease_path.exists(), "{label}: a live lease is never reaped");
        // Storing something that needs no eviction still works.
        cache.put_manifest(&shas[2], &[b'm'; 50]).unwrap();

        // Once its owner is gone the lease is reaped and eviction resumes.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            fs::set_permissions(&lease_path, fs::Permissions::from_mode(0o400)).unwrap();
        }
        drop(owner);
        cache.put_blob_bytes(&shas[2], &blobs[2]).unwrap();
        assert!(!lease_path.exists());
        assert!(!cache.contains_blob(&shas[0]));
    }
}
