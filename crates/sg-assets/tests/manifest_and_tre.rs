use std::collections::BTreeMap;
use std::io::Write;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use flate2::write::ZlibEncoder;
use flate2::Compression;
use sg_adapter_common::content_catalog::{ContentCatalog, TemplateKind};
use sg_adapter_common::soe_udp::swg_crc32_normalized as adapter_swg_crc32_normalized;
use sg_assets::{
    decode_verifying_key, encode_verifying_key, is_allowed_asset_extension, namespace_prefix_for,
    scan_iff_dependencies, swg_crc32, swg_crc32_normalized, validate_asset_url, validate_bundle_id,
    validate_canonical_path, validate_dependency_path, validate_namespaced_path,
    validate_origin_galaxy_id, verify_tre_v5_against_manifest, AssetManifest, BuilderError,
    BuiltPack, BundleBuildConfig, BundleBuilder, BundleChunk, DependencyScope, ManifestError,
    ManifestFile, ManifestSigner, ManifestTemplate, ManifestTemplateKind, ManifestTrustStore,
    ManifestVerifier, PathError, SignedAssetManifest, TreCompression, TreEntryMeta, TreError,
    TreV5Builder, TreV5Header, TreV5Reader, ALLOWED_ASSET_EXTENSIONS, MANIFEST_SCHEMA_VERSION,
    MAX_ASSET_PATH_LEN, MAX_DEP_DEPTH, MAX_FILE_UNCOMPRESSED_BYTES, MAX_MANIFEST_BYTES,
    SIGNATURE_PREFIX, TRE_COMPRESSOR_NONE, TRE_COMPRESSOR_ZLIB, TRE_HEADER_V5_SIZE, TRE_TAG_0005,
    TRE_TAG_0006, TRE_TAG_TREE, TRE_TOC_ENTRY_V5_SIZE,
};
use sg_modules::AssetPackId;
use sha2::{Digest, Sha256};

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut s = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Helper to build a valid SWG big-endian IFF FORM containing child chunks/forms.
fn iff_chunk(tag: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(tag);
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn iff_form(form_type: &[u8; 4], children: &[Vec<u8>]) -> Vec<u8> {
    let body_len: usize = 4 + children.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(8 + body_len);
    out.extend_from_slice(b"FORM");
    out.extend_from_slice(&(body_len as u32).to_be_bytes());
    out.extend_from_slice(form_type);
    for child in children {
        out.extend_from_slice(child);
    }
    out
}

fn make_wearable_fixture_files() -> BTreeMap<&'static str, Vec<u8>> {
    // 1. Shared wearable object template referencing stock base + custom .apt
    let mut xxxx_appearance = Vec::new();
    xxxx_appearance.extend_from_slice(b"appearanceFilename\0");
    xxxx_appearance.push(0x01);
    xxxx_appearance.extend_from_slice(b"appearance/festival_robe.apt\0");

    let shared_festival_iff = iff_form(
        b"SHOT",
        &[iff_form(
            b"0007",
            &[
                iff_form(
                    b"DERV",
                    &[iff_chunk(
                        b"XXXX",
                        b"object/tangible/wearables/robe/shared_robe_base.iff\0",
                    )],
                ),
                iff_chunk(b"XXXX", &xxxx_appearance),
            ],
        )],
    );

    // 2. .apt -> .lod
    let apt = iff_form(
        b"APT ",
        &[iff_form(
            b"0000",
            &[iff_chunk(b"NAME", b"appearance/lod/festival_robe.lod\0")],
        )],
    );

    // 3. .lod -> .msh
    let lod = iff_form(
        b"DTLA",
        &[iff_form(
            b"0007",
            &[iff_form(
                b"DATA",
                &[iff_chunk(
                    b"CHLD",
                    b"\x00\x00\x00\x01appearance/mesh/festival_robe_l0.msh\0",
                )],
            )],
        )],
    );

    // 4. .msh -> .sht
    let msh = iff_form(
        b"MESH",
        &[iff_form(
            b"0005",
            &[iff_form(
                b"SPS ",
                &[iff_chunk(b"NAME", b"shader/festival_robe.sht\0")],
            )],
        )],
    );

    // 5. .sht -> .dds
    let sht = iff_form(
        b"SSHT",
        &[iff_form(
            b"0000",
            &[iff_chunk(b"NAME", b"texture/festival_robe_d.dds\0")],
        )],
    );

    // 6. .dds binary payload (non-IFF)
    let mut dds = Vec::from(&b"DDS "[..]);
    dds.extend_from_slice(&[0x7C, 0x00, 0x00, 0x00]);
    dds.extend(std::iter::repeat_n(0xABu8, 256));

    let mut files = BTreeMap::new();
    files.insert(
        "object/tangible/wearables/robe/shared_festival.iff",
        shared_festival_iff,
    );
    files.insert("appearance/festival_robe.apt", apt);
    files.insert("appearance/lod/festival_robe.lod", lod);
    files.insert("appearance/mesh/festival_robe_l0.msh", msh);
    files.insert("shader/festival_robe.sht", sht);
    files.insert("texture/festival_robe_d.dds", dds);
    files
}

fn make_minimal_manifest(origin: &str, url: &str) -> AssetManifest {
    let prefix = namespace_prefix_for(origin).unwrap();
    let mounted = format!("{prefix}object/tangible/wearables/robe/shared_festival.iff");
    let data = b"synthetic-template-payload";
    AssetManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        asset_pack_id: AssetPackId::from("lowlight.shared.assets.festival_wear.v1"),
        origin_galaxy_id: origin.to_owned(),
        namespace_prefix: prefix,
        issued_at_unix: 1_766_500_000,
        expires_at_unix: Some(1_798_036_000),
        bundles: vec![BundleChunk {
            id: "chunk-000".into(),
            url: url.into(),
            sha256: sha256_hex(b"dummy-tre-bytes"),
            size_bytes: 128,
        }],
        files: vec![ManifestFile {
            path: mounted.clone(),
            bundle_id: "chunk-000".into(),
            size_bytes: data.len() as u64,
            sha256: sha256_hex(data),
            deps: vec!["object/tangible/wearables/robe/shared_robe_base.iff".into()],
        }],
        templates: vec![ManifestTemplate {
            canonical_path: "object/tangible/wearables/robe/shared_festival.iff".into(),
            mounted_path: mounted.clone(),
            mounted_crc: swg_crc32_normalized(&mounted),
            kind: ManifestTemplateKind::Wearable,
            root_file: mounted,
        }],
        key_id: None,
    }
}

/// Crafts a raw uncompressed `.tre` v5 buffer directly from custom `(path, crc, length, offset, payload)`
/// entries without builder-side validation, used to test `TreV5Reader` security rejections.
fn craft_raw_tre_v5(
    version: u32,
    entries: &[(&str, u32, i32, i32, i32, Vec<u8>)],
    trailing_bytes: &[u8],
) -> Vec<u8> {
    let mut out = vec![0u8; TRE_HEADER_V5_SIZE];
    let mut raw_toc = Vec::new();
    let mut raw_names = Vec::new();

    for (path, crc, length, compressor, compressed_len_override, payload) in entries {
        let offset = out.len() as i32;
        out.extend_from_slice(payload);
        let name_offset = raw_names.len() as i32;
        raw_names.extend_from_slice(path.as_bytes());
        raw_names.push(0);

        raw_toc.extend_from_slice(&crc.to_le_bytes());
        raw_toc.extend_from_slice(&length.to_le_bytes());
        raw_toc.extend_from_slice(&offset.to_le_bytes());
        raw_toc.extend_from_slice(&compressor.to_le_bytes());
        raw_toc.extend_from_slice(&compressed_len_override.to_le_bytes());
        raw_toc.extend_from_slice(&name_offset.to_le_bytes());
    }

    let toc_offset = out.len() as u32;
    let size_of_toc = raw_toc.len() as u32;
    let size_of_name_block = raw_names.len() as u32;
    out.extend_from_slice(&raw_toc);
    out.extend_from_slice(&raw_names);
    out.extend_from_slice(trailing_bytes);

    let header = TreV5Header {
        token: TRE_TAG_TREE,
        version,
        number_of_files: entries.len() as u32,
        toc_offset,
        toc_compressor: TRE_COMPRESSOR_NONE,
        size_of_toc,
        block_compressor: TRE_COMPRESSOR_NONE,
        size_of_name_block,
        uncomp_size_of_name_block: size_of_name_block,
    };
    out[0..TRE_HEADER_V5_SIZE].copy_from_slice(&header.encode());
    out
}

// =================================================================================================
// 1. Path, Namespace, Extension & CRC32 Tests
// =================================================================================================

#[test]
fn origin_galaxy_and_bundle_id_validation() {
    assert!(validate_origin_galaxy_id("lowlight").is_ok());
    assert!(validate_origin_galaxy_id("swgr-main_01").is_ok());
    assert!(validate_origin_galaxy_id("a").is_ok());
    assert!(validate_origin_galaxy_id(&"a".repeat(64)).is_ok());

    for bad in [
        "",
        "Lowlight",
        "-leading",
        "_leading",
        "has.dot",
        "has/slash",
        "has space",
        &"a".repeat(65),
    ] {
        assert!(
            matches!(
                validate_origin_galaxy_id(bad),
                Err(PathError::InvalidOriginGalaxyId(_))
            ),
            "expected rejection for origin `{bad}`"
        );
    }

    assert!(validate_bundle_id("chunk-000").is_ok());
    assert!(validate_bundle_id("chunk.001_a").is_ok());
    assert!(validate_bundle_id("-bad").is_err());
    assert!(validate_bundle_id("BAD").is_err());
    assert_eq!(
        namespace_prefix_for("lowlight").unwrap(),
        "shared/lowlight/"
    );
}

#[test]
fn path_validator_rejects_traversal_and_forbidden_extensions() {
    let prefix = "shared/lowlight/";

    // Valid namespaced path for every allowed extension.
    for ext in ALLOWED_ASSET_EXTENSIONS {
        let p = format!("{prefix}appearance/item.{ext}");
        assert!(
            is_allowed_asset_extension(&p),
            "ext .{ext} should be allowed"
        );
        assert!(
            validate_namespaced_path(&p, prefix).is_ok(),
            "path `{p}` should be valid"
        );
    }

    // Exact 240-byte path passes; 241-byte path fails.
    let base = format!("{prefix}appearance/");
    let stem_240 = "a".repeat(MAX_ASSET_PATH_LEN - base.len() - 4);
    let path_240 = format!("{base}{stem_240}.iff");
    assert_eq!(path_240.len(), MAX_ASSET_PATH_LEN);
    assert!(validate_namespaced_path(&path_240, prefix).is_ok());

    let path_241 = format!("{base}{stem_240}x.iff");
    assert_eq!(path_241.len(), MAX_ASSET_PATH_LEN + 1);
    assert!(matches!(
        validate_namespaced_path(&path_241, prefix),
        Err(PathError::PathTooLong { .. })
    ));

    // Security attack matrix.
    let bad_vectors = [
        "",
        "../shared/lowlight/a.iff",
        "shared/lowlight/../other/a.iff",
        "shared/lowlight/./a.iff",
        "shared/lowlight/..",
        "/shared/lowlight/a.iff",
        "shared/lowlight/a.iff/",
        "shared/lowlight//a.iff",
        "shared\\lowlight\\a.iff",
        "shared/lowlight/sub\\a.iff",
        "C:\\shared\\lowlight\\a.iff",
        "shared/lowlight/c:a.iff",
        "shared/lowlight/a\0.iff",
        "shared/lowlight/a\n.iff",
        "shared/lowlight/Upper.iff",
        "shared/lowlight/caf\u{00e9}.iff",
        "shared/other/appearance/a.iff",
        "object/tangible/wearables/robe/shared_robe_s01.iff",
        "shared/lowlight/shared/other/a.iff",
        "shared/lowlight/bin/payload.dll",
        "shared/lowlight/bin/payload.exe",
        "shared/lowlight/config/client.cfg",
        "shared/lowlight/script/evil.lua",
        "shared/lowlight/script/evil.py",
        "shared/lowlight/.iff",
        "shared/lowlight/no_extension",
    ];
    for vec in bad_vectors {
        assert!(
            validate_namespaced_path(vec, prefix).is_err(),
            "vector `{vec:?}` MUST be rejected"
        );
    }

    // Canonical path rejects `shared/` prefix.
    assert!(matches!(
        validate_canonical_path("shared/lowlight/object/a.iff"),
        Err(PathError::CanonicalUsesSharedPrefix(_))
    ));
    assert!(validate_canonical_path("object/tangible/wearables/robe/shared_festival.iff").is_ok());

    // Dependency scope classification.
    assert_eq!(
        validate_dependency_path("shared/lowlight/appearance/a.apt", prefix).unwrap(),
        DependencyScope::Internal
    );
    assert_eq!(
        validate_dependency_path(
            "object/tangible/wearables/robe/shared_robe_base.iff",
            prefix
        )
        .unwrap(),
        DependencyScope::ExternalBase
    );
    assert!(matches!(
        validate_dependency_path("shared/other/appearance/a.apt", prefix),
        Err(PathError::CrossGalaxyReference { .. })
    ));
}

#[test]
fn swg_crc32_matches_adapter_common_exactly() {
    let samples = [
        "",
        "object/creature/player/shared_human_male.iff",
        "object/tangible/wearables/robe/shared_festival.iff",
        "shared/lowlight/object/tangible/wearables/robe/shared_festival.iff",
        "Object\\Tangible\\Wearables\\Robe\\Shared_Festival.IFF",
        "appearance/ply_tato_cantina_s01.pob",
    ];
    for sample in samples {
        assert_eq!(
            swg_crc32_normalized(sample),
            adapter_swg_crc32_normalized(sample),
            "CRC mismatch for `{sample}`"
        );
    }
    assert_eq!(
        swg_crc32(b"shared/lowlight/appearance/festival_robe.apt"),
        swg_crc32_normalized("SHARED\\LOWLIGHT\\APPEARANCE\\FESTIVAL_ROBE.APT")
    );
}

// =================================================================================================
// 2. Signed asset pack manifest v2 Tests
// =================================================================================================

#[test]
fn manifest_sign_verify_roundtrip_and_tamper_rejection() {
    let signer = ManifestSigner::from_seed([7u8; 32]);
    let manifest = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    let signed = signer.sign(manifest).expect("manifest signs cleanly");

    assert!(signed.signature.starts_with("ed25519:"));
    assert!(!signed.signature.contains(char::is_whitespace));
    assert_eq!(
        signed.manifest.key_id.as_deref(),
        Some(signer.key_id().as_str())
    );

    // Verify JSON round-trip preserves flat schema and exact signature verification.
    let json_bytes = signed.to_json_bytes().unwrap();
    let json_value: serde_json::Value = serde_json::from_slice(&json_bytes).unwrap();
    assert_eq!(json_value["schema_version"], 2);
    assert_eq!(json_value["origin_galaxy_id"], "lowlight");
    assert_eq!(json_value["signature"], signed.signature);
    let parsed = SignedAssetManifest::from_json_bytes(&json_bytes).unwrap();
    assert_eq!(parsed, signed);

    // Key encoding round-trip helper.
    let vk_b64 = encode_verifying_key(&signer.verifying_key());
    assert_eq!(
        decode_verifying_key(&vk_b64).unwrap(),
        signer.verifying_key()
    );

    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();
    let verifier = ManifestVerifier::new(trust);

    verifier
        .verify(
            &parsed,
            "lowlight.shared.assets.festival_wear.v1",
            &signed.signature,
            1_770_000_000,
        )
        .expect("valid manifest verifies");

    // Tamper with issued_at_unix -> UntrustedSignature
    let mut tampered = parsed.clone();
    tampered.manifest.issued_at_unix += 1;
    assert_eq!(
        verifier.verify(
            &tampered,
            "lowlight.shared.assets.festival_wear.v1",
            &tampered.signature,
            1_770_000_000
        ),
        Err(ManifestError::UntrustedSignature)
    );

    // Descriptor signature mismatch -> SignatureMismatch
    assert_eq!(
        verifier.verify(
            &parsed,
            "lowlight.shared.assets.festival_wear.v1",
            "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            1_770_000_000
        ),
        Err(ManifestError::SignatureMismatch)
    );

    // Pack ID mismatch -> PackIdMismatch
    assert!(matches!(
        verifier.verify(
            &parsed,
            "lowlight.shared.assets.other_pack.v1",
            &signed.signature,
            1_770_000_000
        ),
        Err(ManifestError::PackIdMismatch { .. })
    ));

    // Expired manifest -> Expired
    assert!(matches!(
        verifier.verify(
            &parsed,
            "lowlight.shared.assets.festival_wear.v1",
            &signed.signature,
            1_798_036_000
        ),
        Err(ManifestError::Expired { .. })
    ));

    // Key pinned only to galaxy-b cannot verify lowlight -> KeyNotAuthorizedForOrigin
    let wrong_origin_trust = ManifestTrustStore::empty()
        .with_origin_key("galaxy-b", signer.verifying_key())
        .unwrap();
    let wrong_origin_verifier = ManifestVerifier::new(wrong_origin_trust);
    assert_eq!(
        wrong_origin_verifier.verify(
            &parsed,
            "lowlight.shared.assets.festival_wear.v1",
            &signed.signature,
            1_770_000_000
        ),
        Err(ManifestError::KeyNotAuthorizedForOrigin {
            origin_galaxy_id: "lowlight".into()
        })
    );

    // Binding an expected origin rejects a manifest signed by another trusted origin.
    let both_trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap()
        .with_origin_key("galaxy-b", signer.verifying_key())
        .unwrap();
    let both_verifier = ManifestVerifier::new(both_trust);
    assert_eq!(
        both_verifier.verify_for_origin(
            &parsed,
            "lowlight.shared.assets.festival_wear.v1",
            &signed.signature,
            Some("galaxy-b"),
            1_770_000_000,
        ),
        Err(ManifestError::OriginMismatch {
            expected: "galaxy-b".into(),
            actual: "lowlight".into(),
        })
    );
}

#[test]
fn manifest_structural_dependency_and_url_policy_rejections() {
    // URL policy checks
    assert!(validate_asset_url(
        "https://cdn.lowlight.example/blobs/a.tre",
        false
    ));
    assert!(!validate_asset_url(
        "http://cdn.lowlight.example/blobs/a.tre",
        false
    ));
    assert!(!validate_asset_url(
        "http://cdn.lowlight.example/blobs/a.tre",
        true
    ));
    assert!(!validate_asset_url(
        "https://user:pass@cdn.lowlight.example/a.tre",
        false
    ));
    assert!(!validate_asset_url(
        "http://127.0.0.1:8780/blobs/a.tre",
        false
    ));
    assert!(validate_asset_url(
        "http://127.0.0.1:8780/blobs/a.tre",
        true
    ));
    assert!(validate_asset_url("http://[::1]:8780/blobs/a.tre", true));
    assert!(validate_asset_url(
        "http://localhost:8780/blobs/a.tre",
        true
    ));

    // Oversized JSON rejected before parse
    let oversized = vec![b' '; MAX_MANIFEST_BYTES + 1];
    assert!(matches!(
        SignedAssetManifest::from_json_bytes(&oversized),
        Err(ManifestError::ManifestTooLarge { .. })
    ));

    // Unsorted files rejected
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.files.push(ManifestFile {
        path: "shared/lowlight/appearance/a.apt".into(),
        bundle_id: "chunk-000".into(),
        size_bytes: 16,
        sha256: sha256_hex(b"a"),
        deps: vec![],
    });
    assert!(matches!(
        m.validate(false),
        Err(ManifestError::UnsortedOrDuplicateFile(_))
    ));

    // Missing internal dependency rejected
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.files[0]
        .deps
        .push("shared/lowlight/appearance/missing.apt".into());
    assert!(matches!(
        m.validate(false),
        Err(ManifestError::MissingInternalDependency { .. })
    ));

    // Cross-galaxy dependency rejected
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.files[0]
        .deps
        .push("shared/other_galaxy/appearance/steal.apt".into());
    assert!(matches!(
        m.validate(false),
        Err(ManifestError::Path(PathError::CrossGalaxyReference { .. }))
    ));

    // Dependency cycle rejected
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.files = vec![
        ManifestFile {
            path: "shared/lowlight/appearance/a.apt".into(),
            bundle_id: "chunk-000".into(),
            size_bytes: 10,
            sha256: sha256_hex(b"a"),
            deps: vec!["shared/lowlight/appearance/b.apt".into()],
        },
        ManifestFile {
            path: "shared/lowlight/appearance/b.apt".into(),
            bundle_id: "chunk-000".into(),
            size_bytes: 10,
            sha256: sha256_hex(b"b"),
            deps: vec!["shared/lowlight/appearance/a.apt".into()],
        },
    ];
    m.templates.clear();
    assert!(matches!(
        m.validate(false),
        Err(ManifestError::DependencyCycle { .. })
    ));

    // Dependency chain depth 32 passes; depth 33 fails.
    let make_chain = |edges: usize| {
        let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
        m.templates.clear();
        m.files = (0..=edges)
            .map(|i| {
                let path = format!("shared/lowlight/appearance/node_{i:03}.apt");
                let deps = if i < edges {
                    vec![format!("shared/lowlight/appearance/node_{:03}.apt", i + 1)]
                } else {
                    vec![]
                };
                ManifestFile {
                    path,
                    bundle_id: "chunk-000".into(),
                    size_bytes: 8,
                    sha256: sha256_hex(b"node"),
                    deps,
                }
            })
            .collect();
        m
    };
    assert!(make_chain(MAX_DEP_DEPTH).validate(false).is_ok());
    assert!(matches!(
        make_chain(MAX_DEP_DEPTH + 1).validate(false),
        Err(ManifestError::DependencyDepthExceeded { .. })
    ));

    // Tampered template CRC rejected
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.templates[0].mounted_crc ^= 1;
    assert!(matches!(
        m.validate(false),
        Err(ManifestError::TemplateCrcMismatch { .. })
    ));
}

#[test]
fn manifest_catalog_hash_matches_content_catalog_pack_hash() {
    let pack_id = AssetPackId::from("lowlight.shared.assets.festival_wear.v1");
    let mut catalog = ContentCatalog::new();
    catalog.register(
        pack_id.clone(),
        "object/tangible/wearables/robe/shared_festival.iff",
        TemplateKind::Wearable,
    );
    catalog.register(
        pack_id.clone(),
        "object/creature/player/shared_chiss_male.iff",
        TemplateKind::Species,
    );

    let prefix = "shared/lowlight/";
    let p1 = "object/creature/player/shared_chiss_male.iff";
    let p2 = "object/tangible/wearables/robe/shared_festival.iff";
    let m1 = format!("{prefix}{p1}");
    let m2 = format!("{prefix}{p2}");

    let manifest = AssetManifest {
        schema_version: MANIFEST_SCHEMA_VERSION,
        asset_pack_id: pack_id.clone(),
        origin_galaxy_id: "lowlight".into(),
        namespace_prefix: prefix.into(),
        issued_at_unix: 100,
        expires_at_unix: None,
        bundles: vec![BundleChunk {
            id: "chunk-000".into(),
            url: "https://cdn.lowlight.example/blobs/chunk.tre".into(),
            sha256: sha256_hex(b"chunk"),
            size_bytes: 64,
        }],
        files: vec![
            ManifestFile {
                path: m1.clone(),
                bundle_id: "chunk-000".into(),
                size_bytes: 4,
                sha256: sha256_hex(b"chiss"),
                deps: vec![],
            },
            ManifestFile {
                path: m2.clone(),
                bundle_id: "chunk-000".into(),
                size_bytes: 4,
                sha256: sha256_hex(b"robe"),
                deps: vec![],
            },
        ],
        templates: vec![
            ManifestTemplate {
                canonical_path: p1.into(),
                mounted_path: m1.clone(),
                mounted_crc: swg_crc32_normalized(&m1),
                kind: ManifestTemplateKind::Species,
                root_file: m1,
            },
            ManifestTemplate {
                canonical_path: p2.into(),
                mounted_path: m2.clone(),
                mounted_crc: swg_crc32_normalized(&m2),
                kind: ManifestTemplateKind::Wearable,
                root_file: m2,
            },
        ],
        key_id: None,
    };

    assert!(manifest.validate(false).is_ok());
    assert_eq!(manifest.catalog_hash(), catalog.pack_hash(&pack_id));
}

// =================================================================================================
// 3. Native `.tre` v5 Builder, Binary Layout & Security Verifier Tests
// =================================================================================================

#[test]
fn tre_v5_binary_layout_and_binary_search_parity() {
    let prefix = "shared/lowlight/";
    let files = [
        (
            "shared/lowlight/texture/festival_robe_d.dds",
            vec![0x42u8; 4096],
        ),
        (
            "shared/lowlight/appearance/festival_robe.apt",
            b"FORM\x00\x00\x00\x04APT ".to_vec(),
        ),
        (
            "shared/lowlight/shader/festival_robe.sht",
            b"repeatable-shader-bytes-".repeat(64),
        ),
    ];

    // Uncompressed build: verify exact byte offsets of HeaderV5 (36 B) and TOC entries (24 B).
    let mut uncompressed = TreV5Builder::new(prefix)
        .unwrap()
        .with_file_compression(TreCompression::None)
        .with_toc_compression(TreCompression::None)
        .with_name_block_compression(TreCompression::None);
    for (p, data) in &files {
        uncompressed.add_file(*p, data.clone()).unwrap();
    }
    let raw_bytes = uncompressed.build().unwrap();

    // Check exact HeaderV5 magic bytes: TAG_TREE = 0x54524545 LE ("EERT"), TAG_0005 = 0x30303035 LE ("5000")
    assert_eq!(&raw_bytes[0..4], b"EERT");
    assert_eq!(&raw_bytes[4..8], b"5000");

    let reader = TreV5Reader::parse(&raw_bytes, prefix).unwrap();
    let hdr = reader.header();
    assert_eq!(hdr.token, TRE_TAG_TREE);
    assert_eq!(hdr.version, TRE_TAG_0005);
    assert_eq!(hdr.number_of_files, 3);
    assert_eq!(hdr.size_of_toc as usize, 3 * TRE_TOC_ENTRY_V5_SIZE);
    assert_eq!(hdr.toc_compressor, TRE_COMPRESSOR_NONE);
    assert_eq!(hdr.block_compressor, TRE_COMPRESSOR_NONE);

    // Entries MUST be strictly sorted by (crc ASC, lowercase path ASC).
    for pair in reader.entries().windows(2) {
        assert!(
            (pair[0].crc, pair[0].path.as_str()) < (pair[1].crc, pair[1].path.as_str()),
            "TOC not sorted by (crc, path)"
        );
    }

    for (p, data) in &files {
        assert_eq!(reader.read_file(p).unwrap(), *data);
    }

    // Zlib-compressed build: verify compression shrinks archive and round-trips identically.
    let mut compressed = TreV5Builder::new(prefix).unwrap();
    for (p, data) in &files {
        compressed.add_file(*p, data.clone()).unwrap();
    }
    let z_bytes = compressed.build().unwrap();
    assert!(z_bytes.len() < raw_bytes.len());

    let z_reader = TreV5Reader::parse(&z_bytes, prefix).unwrap();
    for (p, data) in &files {
        assert_eq!(z_reader.read_file(p).unwrap(), *data);
    }
}

#[test]
fn tre_v5_rejects_encrypted_tombstones_traversal_and_zip_bombs() {
    let prefix = "shared/lowlight/";
    let valid_path = "shared/lowlight/appearance/a.apt";
    let valid_crc = swg_crc32(valid_path.as_bytes());

    // 1. Builder rejects zero-length deletion tombstone directly.
    let mut builder = TreV5Builder::new(prefix).unwrap();
    assert!(matches!(
        builder.add_file(valid_path, Vec::new()),
        Err(TreError::DeletionTombstone(_))
    ));

    // 2. Reader rejects encrypted TAG_0006 archive.
    let v6 = craft_raw_tre_v5(
        TRE_TAG_0006,
        &[(valid_path, valid_crc, 4, 0, 0, b"data".to_vec())],
        &[],
    );
    assert_eq!(
        TreV5Reader::parse(&v6, prefix).unwrap_err(),
        TreError::EncryptedOrUnsupportedVersion(TRE_TAG_0006)
    );

    // 3. Reader rejects crafted zero-length deletion tombstone (`length == 0`).
    let tombstone = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(valid_path, valid_crc, 0, 0, 0, Vec::new())],
        &[],
    );
    assert_eq!(
        TreV5Reader::parse(&tombstone, prefix).unwrap_err(),
        TreError::DeletionTombstone(valid_path.into())
    );

    // 4. Reader rejects out-of-namespace stock override path.
    let stock_path = "object/tangible/wearables/robe/shared_robe_s01.iff";
    let stock_tre = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(
            stock_path,
            swg_crc32(stock_path.as_bytes()),
            4,
            0,
            0,
            b"evil".to_vec(),
        )],
        &[],
    );
    assert!(matches!(
        TreV5Reader::parse(&stock_tre, prefix),
        Err(TreError::Path(PathError::EscapesNamespace { .. }))
    ));

    // 5. Reader rejects disallowed extension (.dll).
    let dll_path = "shared/lowlight/bin/hook.dll";
    let dll_tre = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(
            dll_path,
            swg_crc32(dll_path.as_bytes()),
            4,
            0,
            0,
            b"MZ\x90\x00".to_vec(),
        )],
        &[],
    );
    assert!(matches!(
        TreV5Reader::parse(&dll_tre, prefix),
        Err(TreError::Path(PathError::DisallowedExtension { .. }))
    ));

    // 6. Reader rejects trailing unreferenced bytes.
    let trailing = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(valid_path, valid_crc, 4, 0, 0, b"data".to_vec())],
        b"smuggled",
    );
    assert_eq!(
        TreV5Reader::parse(&trailing, prefix).unwrap_err(),
        TreError::TrailingBytes(8)
    );

    // 7. Reader rejects zlib inflation bomb (declared 32 bytes, actually inflates to 8192 bytes).
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    encoder.write_all(&vec![0u8; 8192]).unwrap();
    let bomb_zlib = encoder.finish().unwrap();
    let bomb_tre = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(
            valid_path,
            valid_crc,
            32, // lies about uncompressed length
            TRE_COMPRESSOR_ZLIB as i32,
            bomb_zlib.len() as i32,
            bomb_zlib,
        )],
        &[],
    );
    let bomb_reader = TreV5Reader::parse(&bomb_tre, prefix).unwrap();
    assert!(matches!(
        bomb_reader.read_file(valid_path),
        Err(TreError::UncompressedLengthMismatch { .. })
    ));

    // 8. Reader rejects entry declaring uncompressed length > MAX_FILE_UNCOMPRESSED_BYTES.
    let huge_tre = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(
            valid_path,
            valid_crc,
            (MAX_FILE_UNCOMPRESSED_BYTES + 1) as i32,
            TRE_COMPRESSOR_ZLIB as i32,
            4,
            b"abcd".to_vec(),
        )],
        &[],
    );
    assert!(matches!(
        TreV5Reader::parse(&huge_tre, prefix),
        Err(TreError::UncompressedSizeExceeded { .. })
    ));
}

// =================================================================================================
// 4. BundleBuilder, IFF Rewriting, Chunk Partitioning & Manifest Verification Tests
// =================================================================================================

#[test]
fn bundle_builder_rewrites_iff_refs_preserves_stock_and_verifies_end_to_end() {
    let signer = ManifestSigner::from_seed([42u8; 32]);
    let fixtures = make_wearable_fixture_files();

    // Direct IFF scanner sees both stock base and custom apt reference before namespacing.
    let raw_deps =
        scan_iff_dependencies(&fixtures["object/tangible/wearables/robe/shared_festival.iff"])
            .unwrap();
    assert_eq!(
        raw_deps,
        vec![
            "appearance/festival_robe.apt".to_owned(),
            "object/tangible/wearables/robe/shared_robe_base.iff".to_owned(),
        ]
    );
    // Non-IFF binary (.dds) returns empty dependencies cleanly.
    assert!(
        scan_iff_dependencies(&fixtures["texture/festival_robe_d.dds"])
            .unwrap()
            .is_empty()
    );

    let config = BundleBuildConfig::new(
        "lowlight.shared.assets.festival_wear.v1",
        "lowlight",
        "https://cdn.lowlight.example/blobs",
        1_766_500_000,
    );
    let mut builder = BundleBuilder::new(config).unwrap();
    for (path, bytes) in &fixtures {
        builder.add_file(path, bytes.clone()).unwrap();
    }
    let built = builder.build(&signer).expect("bundle builds cleanly");

    assert_eq!(built.chunks.len(), 1);
    let manifest = &built.signed_manifest.manifest;
    assert_eq!(manifest.files.len(), fixtures.len());
    assert_eq!(manifest.templates.len(), 1);
    assert_eq!(
        manifest.templates[0].canonical_path,
        "object/tangible/wearables/robe/shared_festival.iff"
    );
    assert_eq!(
        manifest.templates[0].mounted_path,
        "shared/lowlight/object/tangible/wearables/robe/shared_festival.iff"
    );
    assert_eq!(manifest.templates[0].kind, ManifestTemplateKind::Wearable);

    // Verify signed manifest via ManifestVerifier.
    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();
    let verifier = ManifestVerifier::new(trust);
    verifier
        .verify(
            &built.signed_manifest,
            "lowlight.shared.assets.festival_wear.v1",
            &built.signed_manifest.signature,
            1_766_500_010,
        )
        .expect("built manifest verifies");

    // Verify .tre v5 chunk against manifest.
    verify_tre_v5_against_manifest(&built.chunks[0].bytes, manifest, &built.chunks[0].id)
        .expect("chunk verifies against manifest");

    // Verify rewritten IFF inside the .tre v5 has namespaced custom ref AND unprefixed stock base!
    let tre_reader =
        TreV5Reader::parse(&built.chunks[0].bytes, &manifest.namespace_prefix).unwrap();
    let rewritten_iff = tre_reader
        .read_file("shared/lowlight/object/tangible/wearables/robe/shared_festival.iff")
        .unwrap();
    let rewritten_deps = scan_iff_dependencies(&rewritten_iff).unwrap();
    assert_eq!(
        rewritten_deps,
        vec![
            "object/tangible/wearables/robe/shared_robe_base.iff".to_owned(),
            "shared/lowlight/appearance/festival_robe.apt".to_owned(),
        ]
    );

    // Verify full transitive closure from the template root reaches all 6 custom files.
    let closure = manifest
        .transitive_closure(&[&manifest.templates[0].root_file])
        .unwrap();
    assert_eq!(closure.len(), 6);

    // Verify catalog_hash() matches ContentCatalog::pack_hash().
    let mut catalog = ContentCatalog::new();
    catalog.register(
        "lowlight.shared.assets.festival_wear.v1",
        "object/tangible/wearables/robe/shared_festival.iff",
        TemplateKind::Wearable,
    );
    assert_eq!(
        manifest.catalog_hash(),
        catalog.pack_hash(&AssetPackId::from(
            "lowlight.shared.assets.festival_wear.v1"
        ))
    );

    // Corrupting a single byte in the .tre chunk fails verify_tre_v5_against_manifest.
    let mut corrupted_chunk = built.chunks[0].bytes.clone();
    let last = corrupted_chunk.len() - 1;
    corrupted_chunk[last] ^= 0xFF;
    assert!(matches!(
        verify_tre_v5_against_manifest(&corrupted_chunk, manifest, &built.chunks[0].id),
        Err(TreError::ChunkDigestMismatch { .. })
    ));

    // Undeclared extra file smuggled into a matching-digest chunk is rejected.
    let mut smuggled_builder = TreV5Builder::new(&manifest.namespace_prefix).unwrap();
    for entry in tre_reader.entries() {
        smuggled_builder
            .add_file(&entry.path, tre_reader.read_entry(entry).unwrap())
            .unwrap();
    }
    smuggled_builder
        .add_file(
            "shared/lowlight/texture/smuggled.dds",
            b"DDS extra".to_vec(),
        )
        .unwrap();
    let smuggled_bytes = smuggled_builder.build().unwrap();
    let mut forged_manifest = manifest.clone();
    forged_manifest.bundles[0].sha256 = sha256_hex(&smuggled_bytes);
    forged_manifest.bundles[0].size_bytes = smuggled_bytes.len() as u64;
    assert!(matches!(
        verify_tre_v5_against_manifest(&smuggled_bytes, &forged_manifest, "chunk-000"),
        Err(TreError::UndeclaredArchiveEntry { .. })
    ));
}

#[test]
fn bundle_builder_splits_chunks_within_max_chunk_bytes_and_ingests_directory() {
    let signer = ManifestSigner::from_seed([99u8; 32]);
    let fixtures = make_wearable_fixture_files();

    // Create a temp directory for directory ingestion and output write verification.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base_tmp =
        std::env::temp_dir().join(format!("sg-assets-test-{}-{nonce}", std::process::id()));
    let in_dir = base_tmp.join("input");
    let out_dir = base_tmp.join("output");
    for (rel, bytes) in &fixtures {
        let p = in_dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, bytes).unwrap();
    }

    let mut config = BundleBuildConfig::new(
        "lowlight.shared.assets.festival_wear.v1",
        "lowlight",
        "http://127.0.0.1:8780/blobs",
        1_766_500_000,
    );
    config.allow_loopback_http = true;
    config.file_compression = TreCompression::None;
    config.toc_compression = TreCompression::None;
    config.name_block_compression = TreCompression::None;
    // Small limit forces multiple .tre v5 chunks while still fitting each individual fixture.
    config.max_chunk_bytes = 512;

    let mut builder = BundleBuilder::new(config).unwrap();
    builder.add_directory(&in_dir).unwrap();
    let built = builder.build(&signer).unwrap();

    assert!(
        built.chunks.len() >= 2,
        "expected multi-chunk split, got {} chunk(s)",
        built.chunks.len()
    );
    for chunk in &built.chunks {
        assert!(
            chunk.size_bytes <= 512,
            "chunk {} size {} exceeded 512 bytes",
            chunk.id,
            chunk.size_bytes
        );
        verify_tre_v5_against_manifest(&chunk.bytes, &built.signed_manifest.manifest, &chunk.id)
            .expect("split chunk verifies");
    }

    let written = built.write_to_dir(&out_dir).unwrap();
    assert!(written.manifest_path.is_file());
    assert_eq!(written.blob_paths.len(), built.chunks.len());
    for bp in &written.blob_paths {
        assert!(bp.is_file());
    }

    // Verify with loopback HTTP explicitly enabled (and rejected when disabled).
    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", signer.verifying_key())
        .unwrap();
    assert!(matches!(
        ManifestVerifier::new(trust.clone()).verify(
            &built.signed_manifest,
            "lowlight.shared.assets.festival_wear.v1",
            &built.signed_manifest.signature,
            1_766_500_010
        ),
        Err(ManifestError::InvalidBundleUrl { .. })
    ));
    ManifestVerifier::new(trust)
        .with_allow_loopback_http(true)
        .verify(
            &built.signed_manifest,
            "lowlight.shared.assets.festival_wear.v1",
            &built.signed_manifest.signature,
            1_766_500_010,
        )
        .expect("loopback manifest verifies when opted in");

    let _ = std::fs::remove_dir_all(&base_tmp);
}

#[test]
fn bundle_builder_rejects_cross_galaxy_iff_ref_and_oversized_single_file() {
    let signer = ManifestSigner::from_seed([5u8; 32]);

    // Cross-galaxy reference embedded inside IFF chunk fails build.
    let cross_iff = iff_form(
        b"APT ",
        &[iff_form(
            b"0000",
            &[iff_chunk(
                b"NAME",
                b"shared/rival_galaxy/appearance/stolen.lod\0",
            )],
        )],
    );
    let config = BundleBuildConfig::new(
        "lowlight.shared.assets.bad.v1",
        "lowlight",
        "https://cdn.lowlight.example/blobs",
        100,
    );
    let mut builder = BundleBuilder::new(config).unwrap();
    builder.add_file("appearance/bad.apt", cross_iff).unwrap();
    assert!(matches!(
        builder.build(&signer),
        Err(BuilderError::Path(PathError::CrossGalaxyReference { .. }))
    ));

    // Single incompressible file exceeding max_chunk_bytes fails cleanly.
    let mut tiny_cfg = BundleBuildConfig::new(
        "lowlight.shared.assets.tiny.v1",
        "lowlight",
        "https://cdn.lowlight.example/blobs",
        100,
    );
    tiny_cfg.max_chunk_bytes = 64;
    tiny_cfg.file_compression = TreCompression::None;
    let mut builder = BundleBuilder::new(tiny_cfg).unwrap();
    builder
        .add_file("texture/big.dds", vec![0xAA; 128])
        .unwrap();
    assert!(matches!(
        builder.build(&signer),
        Err(BuilderError::FileExceedsMaxChunkBytes { .. })
    ));
}

#[test]
fn tre_v5_rejects_unsorted_duplicate_overlapping_crc_mismatch_and_manifest_file_tampering() {
    let prefix = "shared/lowlight/";
    let p_a = "shared/lowlight/appearance/a.apt";
    let p_b = "shared/lowlight/appearance/b.apt";
    let crc_a = swg_crc32(p_a.as_bytes());
    let crc_b = swg_crc32(p_b.as_bytes());
    let (lo_path, lo_crc, hi_path, hi_crc) = if (crc_a, p_a) < (crc_b, p_b) {
        (p_a, crc_a, p_b, crc_b)
    } else {
        (p_b, crc_b, p_a, crc_a)
    };

    // 1. Unsorted TOC entries (high CRC before low CRC) rejected.
    let unsorted = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[
            (hi_path, hi_crc, 4, 0, 0, b"1111".to_vec()),
            (lo_path, lo_crc, 4, 0, 0, b"2222".to_vec()),
        ],
        &[],
    );
    assert!(matches!(
        TreV5Reader::parse(&unsorted, prefix),
        Err(TreError::UnsortedToc { .. })
    ));

    // 2. Duplicate TOC entries rejected.
    let dup = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[
            (lo_path, lo_crc, 4, 0, 0, b"1111".to_vec()),
            (lo_path, lo_crc, 4, 0, 0, b"2222".to_vec()),
        ],
        &[],
    );
    assert!(matches!(
        TreV5Reader::parse(&dup, prefix),
        Err(TreError::DuplicateEntry(_))
    ));

    // 3. Entry CRC mismatch rejected.
    let bad_crc = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[(lo_path, lo_crc ^ 0xDEAD_BEEF, 4, 0, 0, b"1111".to_vec())],
        &[],
    );
    assert!(matches!(
        TreV5Reader::parse(&bad_crc, prefix),
        Err(TreError::EntryCrcMismatch { .. })
    ));

    // 4. Overlapping payload extents rejected.
    let mut overlap = craft_raw_tre_v5(
        TRE_TAG_0005,
        &[
            (lo_path, lo_crc, 8, 0, 0, b"12345678".to_vec()),
            (hi_path, hi_crc, 8, 0, 0, b"abcdefgh".to_vec()),
        ],
        &[],
    );
    // Patch entry 1's offset to overlap entry 0's payload (offset 36 + 4 = 40).
    let toc_offset = u32::from_le_bytes(overlap[12..16].try_into().unwrap()) as usize;
    let entry1_offset_field = toc_offset + TRE_TOC_ENTRY_V5_SIZE + 8;
    overlap[entry1_offset_field..entry1_offset_field + 4].copy_from_slice(&40i32.to_le_bytes());
    assert_eq!(
        TreV5Reader::parse(&overlap, prefix).unwrap_err(),
        TreError::OverlappingPayloads
    );

    // 5. File SHA-256 mismatch inside a matching-chunk-digest .tre rejected.
    let mut builder = TreV5Builder::new(prefix).unwrap();
    builder
        .add_file(lo_path, b"actual-file-bytes".to_vec())
        .unwrap();
    let tre_bytes = builder.build().unwrap();
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.bundles[0].sha256 = sha256_hex(&tre_bytes);
    m.bundles[0].size_bytes = tre_bytes.len() as u64;
    m.files = vec![ManifestFile {
        path: lo_path.into(),
        bundle_id: "chunk-000".into(),
        size_bytes: b"actual-file-bytes".len() as u64,
        sha256: sha256_hex(b"different-file-bytes"),
        deps: vec![],
    }];
    m.templates.clear();
    assert!(matches!(
        verify_tre_v5_against_manifest(&tre_bytes, &m, "chunk-000"),
        Err(TreError::FileDigestMismatch { .. })
    ));

    // 6. Missing manifest file inside a matching-chunk-digest .tre rejected.
    m.files[0].sha256 = sha256_hex(b"actual-file-bytes");
    m.files.push(ManifestFile {
        path: hi_path.into(),
        bundle_id: "chunk-000".into(),
        size_bytes: 4,
        sha256: sha256_hex(b"miss"),
        deps: vec![],
    });
    assert!(matches!(
        verify_tre_v5_against_manifest(&tre_bytes, &m, "chunk-000"),
        Err(TreError::MissingManifestFile { .. })
    ));

    // 7. Case-insensitive/backslash lookup parity with TreeFile::find.
    let reader = TreV5Reader::parse(&tre_bytes, prefix).unwrap();
    assert!(reader
        .find(&lo_path.to_uppercase().replace('/', "\\"))
        .is_some());
}

// =================================================================================================
// 5. Security Regression Tests (Deep Chains, Symlinks, Manifest Size Cap, TRE Bounds, Full Matrix)
// =================================================================================================

fn raw_sign_manifest(manifest: AssetManifest, seed: [u8; 32]) -> SignedAssetManifest {
    let signing_key = SigningKey::from_bytes(&seed);
    let signing_input = manifest
        .canonical_signing_bytes()
        .expect("canonical signing bytes");
    let sig = signing_key.sign(&signing_input);
    let signature = format!(
        "{SIGNATURE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(sig.to_bytes())
    );
    SignedAssetManifest {
        manifest,
        signature,
    }
}

#[test]
fn manifest_rejects_4096_node_dependency_chain_without_stack_overflow_and_verifies_signature_first()
{
    let make_4096_chain = |reverse: bool| -> AssetManifest {
        let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
        m.templates.clear();
        let node_sha = sha256_hex(b"node");
        m.files = (0..4_096usize)
            .map(|i| {
                let path = format!("shared/lowlight/appearance/n{i:04}.apt");
                let deps = if !reverse && i + 1 < 4_096 {
                    vec![format!("shared/lowlight/appearance/n{:04}.apt", i + 1)]
                } else if reverse && i > 0 {
                    vec![format!("shared/lowlight/appearance/n{:04}.apt", i - 1)]
                } else {
                    vec![]
                };
                ManifestFile {
                    path,
                    bundle_id: "chunk-000".into(),
                    size_bytes: 8,
                    sha256: node_sha.clone(),
                    deps,
                }
            })
            .collect();
        m
    };

    // Execute on a deliberately tiny 256 KiB stack to prove traversal is strictly iterative.
    let forward = make_4096_chain(false);
    let reverse = make_4096_chain(true);
    let handle = std::thread::Builder::new()
        .name("tiny-stack-dep-check".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let err_fwd = forward
                .validate(false)
                .expect_err("4096-node forward chain must be rejected");
            assert!(
                matches!(
                    err_fwd,
                    ManifestError::DependencyDepthExceeded {
                        max: MAX_DEP_DEPTH,
                        ..
                    }
                ),
                "expected DependencyDepthExceeded, got {err_fwd:?}"
            );

            let err_rev = reverse
                .validate(false)
                .expect_err("4096-node reverse chain must be rejected");
            assert!(
                matches!(
                    err_rev,
                    ManifestError::DependencyDepthExceeded {
                        max: MAX_DEP_DEPTH,
                        ..
                    }
                ),
                "expected DependencyDepthExceeded, got {err_rev:?}"
            );

            // Signature verification MUST run BEFORE dependency graph traversal.
            let trusted_seed = [0x71u8; 32];
            let untrusted_seed = [0x72u8; 32];
            let trusted_vk = SigningKey::from_bytes(&trusted_seed).verifying_key();
            let trust = ManifestTrustStore::empty()
                .with_origin_key("lowlight", trusted_vk)
                .unwrap();
            let verifier = ManifestVerifier::new(trust);

            let untrusted_signed = raw_sign_manifest(forward.clone(), untrusted_seed);
            let untrusted_err = verifier
                .verify(
                    &untrusted_signed,
                    "lowlight.shared.assets.festival_wear.v1",
                    &untrusted_signed.signature,
                    1_770_000_000,
                )
                .expect_err("untrusted 4096-node chain must fail signature verification first");
            assert_eq!(untrusted_err, ManifestError::UntrustedSignature);

            // A genuinely trusted signature still gets rejected with DependencyDepthExceeded.
            let trusted_signed = raw_sign_manifest(forward, trusted_seed);
            let depth_err = verifier
                .verify(
                    &trusted_signed,
                    "lowlight.shared.assets.festival_wear.v1",
                    &trusted_signed.signature,
                    1_770_000_000,
                )
                .expect_err("signed 4096-node chain must fail DependencyDepthExceeded");
            assert!(
                matches!(
                    depth_err,
                    ManifestError::DependencyDepthExceeded {
                        max: MAX_DEP_DEPTH,
                        ..
                    }
                ),
                "expected DependencyDepthExceeded, got {depth_err:?}"
            );
        })
        .expect("spawn tiny-stack thread");
    handle
        .join()
        .expect("tiny-stack thread must not overflow stack or panic");
}

#[cfg(unix)]
#[test]
fn bundle_builder_rejects_file_and_directory_symlinks_escaping_root() {
    use std::os::unix::fs::symlink;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base_tmp =
        std::env::temp_dir().join(format!("sg-assets-symlink-{}-{nonce}", std::process::id()));
    let outside_dir = base_tmp.join("outside");
    let secret_file = outside_dir.join("secret.iff");
    std::fs::create_dir_all(&outside_dir).unwrap();
    std::fs::write(&secret_file, b"TOP_SECRET_OUTSIDE_DATA").unwrap();

    // 1. File symlink pointing outside input root is rejected.
    let in_file_sym = base_tmp.join("in_file_sym");
    std::fs::create_dir_all(in_file_sym.join("appearance")).unwrap();
    symlink(&secret_file, in_file_sym.join("appearance/leak.iff")).unwrap();

    let cfg = BundleBuildConfig::new(
        "lowlight.shared.assets.sym1.v1",
        "lowlight",
        "https://cdn.lowlight.example/blobs",
        100,
    );
    let mut builder = BundleBuilder::new(cfg.clone()).unwrap();
    assert!(
        matches!(
            builder.add_directory(&in_file_sym),
            Err(BuilderError::SymlinkNotAllowed { .. })
        ),
        "file symlink escaping input root must be rejected"
    );

    // 2. Directory symlink pointing outside input root is rejected.
    let in_dir_sym = base_tmp.join("in_dir_sym");
    std::fs::create_dir_all(&in_dir_sym).unwrap();
    symlink(&outside_dir, in_dir_sym.join("appearance")).unwrap();

    let mut builder = BundleBuilder::new(cfg.clone()).unwrap();
    assert!(
        matches!(
            builder.add_directory(&in_dir_sym),
            Err(BuilderError::SymlinkNotAllowed { .. })
        ),
        "directory symlink escaping input root must be rejected"
    );

    // 3. Root directory itself being a symlink is rejected.
    let root_sym = base_tmp.join("root_sym");
    symlink(&outside_dir, &root_sym).unwrap();
    let mut builder = BundleBuilder::new(cfg).unwrap();
    assert!(
        matches!(
            builder.add_directory(&root_sym),
            Err(BuilderError::SymlinkNotAllowed { .. })
        ),
        "symlink input root must be rejected"
    );

    let _ = std::fs::remove_dir_all(&base_tmp);
}

#[test]
fn built_pack_write_to_dir_falls_back_to_compact_and_enforces_max_manifest_bytes() {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let base_tmp = std::env::temp_dir().join(format!(
        "sg-assets-manifest-cap-{}-{nonce}",
        std::process::id()
    ));
    let out_compact = base_tmp.join("compact_fallback");
    let out_too_big = base_tmp.join("too_big");

    // Craft a valid signed manifest where pretty JSON > 2 MiB but compact JSON <= 2 MiB.
    let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
    m.templates.clear();
    let sha = sha256_hex(b"payload");
    let shared_deps: Vec<String> = (0..10)
        .map(|d| format!("object/tangible/wearables/robe/shared_base_{d:02}.iff"))
        .collect();
    m.files = (0..2_600usize)
        .map(|i| ManifestFile {
            path: format!("shared/lowlight/appearance/item_{i:04}.apt"),
            bundle_id: "chunk-000".into(),
            size_bytes: 16,
            sha256: sha.clone(),
            deps: shared_deps.clone(),
        })
        .collect();

    let signer = ManifestSigner::from_seed([0x66; 32]);
    let signed = signer
        .sign(m)
        .expect("manifest with compact JSON <= 2 MiB signs cleanly");

    let pretty_len = serde_json::to_vec_pretty(&signed).unwrap().len();
    let compact_len = serde_json::to_vec(&signed).unwrap().len();
    assert!(
        pretty_len > MAX_MANIFEST_BYTES,
        "test setup expected pretty_len ({pretty_len}) > MAX_MANIFEST_BYTES ({MAX_MANIFEST_BYTES})"
    );
    assert!(
        compact_len <= MAX_MANIFEST_BYTES,
        "test setup expected compact_len ({compact_len}) <= MAX_MANIFEST_BYTES ({MAX_MANIFEST_BYTES})"
    );

    let built = BuiltPack {
        signed_manifest: signed.clone(),
        chunks: Vec::new(),
    };
    let written = built
        .write_to_dir(&out_compact)
        .expect("write_to_dir should fall back to compact JSON");
    let disk_bytes = std::fs::read(&written.manifest_path).unwrap();
    assert!(
        disk_bytes.len() <= MAX_MANIFEST_BYTES,
        "written manifest.json ({} bytes) exceeded MAX_MANIFEST_BYTES",
        disk_bytes.len()
    );
    let reparsed =
        SignedAssetManifest::from_json_bytes(&disk_bytes).expect("reparse compact manifest");
    assert_eq!(reparsed, signed);

    // Now construct a manifest whose compact JSON also exceeds MAX_MANIFEST_BYTES.
    let mut oversized = signed;
    let more_deps: Vec<String> = (0..20)
        .map(|d| format!("object/tangible/wearables/robe/shared_extra_long_base_dep_{d:02}.iff"))
        .collect();
    for file in &mut oversized.manifest.files {
        file.deps.extend(more_deps.iter().cloned());
    }
    assert!(serde_json::to_vec(&oversized).unwrap().len() > MAX_MANIFEST_BYTES);
    let built_too_big = BuiltPack {
        signed_manifest: oversized,
        chunks: Vec::new(),
    };
    let err = built_too_big
        .write_to_dir(&out_too_big)
        .expect_err("compact manifest > MAX_MANIFEST_BYTES must fail");
    assert!(
        matches!(
            err,
            BuilderError::Manifest(ManifestError::ManifestTooLarge { .. })
        ),
        "expected ManifestTooLarge, got {err:?}"
    );
    assert!(!out_too_big.join("manifest.json").exists());

    let _ = std::fs::remove_dir_all(&base_tmp);
}

#[test]
fn tre_v5_read_entry_rejects_fabricated_out_of_bounds_and_foreign_entries() {
    let prefix = "shared/lowlight/";

    let mut builder_a = TreV5Builder::new(prefix)
        .unwrap()
        .with_file_compression(TreCompression::None);
    builder_a
        .add_file(
            "shared/lowlight/appearance/a.apt",
            b"payload-a-data".to_vec(),
        )
        .unwrap();
    let bytes_a = builder_a.build().unwrap();
    let reader_a = TreV5Reader::parse(&bytes_a, prefix).unwrap();

    let mut builder_b = TreV5Builder::new(prefix)
        .unwrap()
        .with_file_compression(TreCompression::None);
    builder_b
        .add_file("shared/lowlight/appearance/b.apt", b"payload-b".to_vec())
        .unwrap();
    let bytes_b = builder_b.build().unwrap();
    let reader_b = TreV5Reader::parse(&bytes_b, prefix).unwrap();

    // 1. Fabricated out-of-bounds uncompressed entry.
    let oob_none = TreEntryMeta {
        path: "shared/lowlight/appearance/a.apt".into(),
        crc: swg_crc32(b"shared/lowlight/appearance/a.apt"),
        uncompressed_length: 4_096,
        offset: 999_999,
        compression: TreCompression::None,
        compressed_length: 0,
        file_name_offset: 0,
    };
    assert!(matches!(
        reader_a.read_entry(&oob_none),
        Err(TreError::InvalidEntryBounds { .. })
    ));

    // 2. Arithmetic-overflow offset + length.
    let overflow_entry = TreEntryMeta {
        path: "shared/lowlight/appearance/a.apt".into(),
        crc: swg_crc32(b"shared/lowlight/appearance/a.apt"),
        uncompressed_length: 128,
        offset: u32::MAX,
        compression: TreCompression::None,
        compressed_length: 0,
        file_name_offset: 0,
    };
    assert!(matches!(
        reader_a.read_entry(&overflow_entry),
        Err(TreError::InvalidEntryBounds { .. })
    ));

    // 3. Fabricated out-of-bounds zlib entry.
    let oob_zlib = TreEntryMeta {
        path: "shared/lowlight/appearance/a.apt".into(),
        crc: swg_crc32(b"shared/lowlight/appearance/a.apt"),
        uncompressed_length: 2_048,
        offset: 999_999,
        compression: TreCompression::Zlib,
        compressed_length: 1_024,
        file_name_offset: 0,
    };
    assert!(matches!(
        reader_a.read_entry(&oob_zlib),
        Err(TreError::InvalidEntryBounds { .. })
    ));

    // 4. Foreign entry from another valid TreV5Reader (even though offset fits in bytes_a).
    let foreign_entry = &reader_b.entries()[0];
    assert!(matches!(
        reader_a.read_entry(foreign_entry),
        Err(TreError::InvalidEntryBounds { .. })
    ));

    // 5. Genuine entry from reader_a still reads cleanly.
    assert_eq!(
        reader_a.read_entry(&reader_a.entries()[0]).unwrap(),
        b"payload-a-data"
    );
}

#[test]
fn full_traversal_and_security_matrix_rejected_at_manifest_and_tre_levels() {
    let prefix = "shared/lowlight/";
    let seed = [0x88u8; 32];
    let vk = SigningKey::from_bytes(&seed).verifying_key();
    let trust = ManifestTrustStore::empty()
        .with_origin_key("lowlight", vk)
        .unwrap();
    let verifier = ManifestVerifier::new(trust);

    let too_long_241 = format!("shared/lowlight/texture/{}.dds", "a".repeat(213));
    assert_eq!(too_long_241.len(), 241);

    let bad_vectors: Vec<&str> = vec![
        "",
        "../shared/lowlight/a.iff",
        "shared/lowlight/../other/a.iff",
        "shared/lowlight/./a.iff",
        "shared/lowlight/..",
        "/shared/lowlight/a.iff",
        "shared/lowlight/a.iff/",
        "shared/lowlight//a.iff",
        "shared\\lowlight\\a.iff",
        "shared/lowlight/sub\\a.iff",
        "C:\\shared\\lowlight\\a.iff",
        "shared/lowlight/c:a.iff",
        "shared/lowlight/texture/festival blue.dds",
        "festival.dds",
        "shared/lowlight/a\0.iff",
        "shared/lowlight/a\n.iff",
        "shared/lowlight/a\r.iff",
        "shared/lowlight/a\t.iff",
        "shared/lowlight/a\x1f.iff",
        "shared/lowlight/Upper.iff",
        "shared/lowlight/caf\u{00e9}.iff",
        "shared/other/appearance/a.iff",
        "object/tangible/wearables/robe/shared_robe_s01.iff",
        "shared/lowlight/shared/other/a.iff",
        "shared/lowlight/bin/payload.dll",
        "shared/lowlight/bin/payload.exe",
        "shared/lowlight/config/client.cfg",
        "shared/lowlight/script/evil.lua",
        "shared/lowlight/script/evil.py",
        "shared/lowlight/.iff",
        "shared/lowlight/no_extension",
        too_long_241.as_str(),
    ];

    let payload = b"evil-payload".to_vec();
    let payload_sha = sha256_hex(&payload);

    for vec in bad_vectors {
        // --- A. Manifest verification level (file.path) ---
        let mut m = make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
        m.templates.clear();
        m.files = vec![ManifestFile {
            path: vec.to_owned(),
            bundle_id: "chunk-000".into(),
            size_bytes: payload.len() as u64,
            sha256: payload_sha.clone(),
            deps: vec![],
        }];
        assert!(
            m.validate(false).is_err(),
            "AssetManifest::validate MUST reject file.path `{vec:?}`"
        );
        let signed = raw_sign_manifest(m.clone(), seed);
        assert!(
            verifier
                .verify(
                    &signed,
                    "lowlight.shared.assets.festival_wear.v1",
                    &signed.signature,
                    1_770_000_000,
                )
                .is_err(),
            "ManifestVerifier::verify MUST reject signed manifest with file.path `{vec:?}`"
        );

        // --- B. Manifest verification level (file.deps) ---
        // Stock base references (like `object/tangible/.../shared_robe_s01.iff`) are legitimately
        // allowed as ExternalBase deps; every other attack vector MUST be rejected in `deps`.
        let mut m_dep =
            make_minimal_manifest("lowlight", "https://cdn.lowlight.example/blobs/a.tre");
        m_dep.files[0].deps = vec![vec.to_owned()];
        if vec == "object/tangible/wearables/robe/shared_robe_s01.iff" {
            assert!(
                m_dep.validate(false).is_ok(),
                "legitimate stock ExternalBase dep should be accepted"
            );
        } else {
            assert!(
                m_dep.validate(false).is_err(),
                "AssetManifest::validate MUST reject dep `{vec:?}`"
            );
            let signed_dep = raw_sign_manifest(m_dep, seed);
            assert!(
                verifier
                    .verify(
                        &signed_dep,
                        "lowlight.shared.assets.festival_wear.v1",
                        &signed_dep.signature,
                        1_770_000_000,
                    )
                    .is_err(),
                "ManifestVerifier::verify MUST reject signed manifest with dep `{vec:?}`"
            );
        }

        // --- C. `.tre` v5 verification level (TreV5Reader::parse + verify_tre_v5_against_manifest) ---
        let tre_bytes = craft_raw_tre_v5(
            TRE_TAG_0005,
            &[(
                vec,
                swg_crc32(vec.as_bytes()),
                payload.len() as i32,
                0,
                0,
                payload.clone(),
            )],
            &[],
        );
        assert!(
            TreV5Reader::parse(&tre_bytes, prefix).is_err(),
            "TreV5Reader::parse MUST reject entry path `{vec:?}`"
        );
        m.bundles[0].sha256 = sha256_hex(&tre_bytes);
        m.bundles[0].size_bytes = tre_bytes.len() as u64;
        assert!(
            verify_tre_v5_against_manifest(&tre_bytes, &m, "chunk-000").is_err(),
            "verify_tre_v5_against_manifest MUST reject entry path `{vec:?}`"
        );
    }
}

#[test]
fn bundle_builder_rewrites_custom_top_level_dir_matching_stock_suffix() {
    let signer = ManifestSigner::from_seed([0x66; 32]);
    let cfg = BundleBuildConfig::new(
        "lowlight.shared.assets.custom_dir.v1",
        "lowlight",
        "https://cdn.lowlight.example/blobs",
        1_770_000_000,
    );
    let mut builder = BundleBuilder::new(cfg).unwrap();
    // `customtexture/robe.dds` ends with `texture/robe.dds`, where a stock file could be.
    let mesh_iff = iff_form(
        b"MESH",
        &[iff_form(
            b"SPS ",
            &[iff_chunk(b"NAME", b"customtexture/robe.dds\0")],
        )],
    );
    let robe_iff = iff_form(
        b"SHOT",
        &[iff_chunk(
            b"XXXX",
            b"appearanceFilename\0\x01appearance/custom_robe.msh\0",
        )],
    );
    builder
        .add_template(
            "object/tangible/wearables/robe/shared_custom_robe.iff",
            ManifestTemplateKind::Wearable,
            robe_iff,
        )
        .unwrap()
        .add_file("appearance/custom_robe.msh", mesh_iff)
        .unwrap()
        .add_file("customtexture/robe.dds", b"CUSTOM_DDS_BYTES".to_vec())
        .unwrap();

    let built = builder.build(&signer).unwrap();
    let manifest = &built.signed_manifest.manifest;
    let mesh_entry = manifest
        .files
        .iter()
        .find(|f| f.path == "shared/lowlight/appearance/custom_robe.msh")
        .unwrap();
    assert_eq!(
        mesh_entry.deps,
        vec!["shared/lowlight/customtexture/robe.dds".to_owned()],
        "custom top-level directory must be rewritten into shared/<origin>/, not stripped to stock texture/"
    );
    let closure = manifest
        .transitive_closure(&[
            "shared/lowlight/object/tangible/wearables/robe/shared_custom_robe.iff",
        ])
        .unwrap();
    assert!(
        closure
            .iter()
            .any(|f| f.path == "shared/lowlight/customtexture/robe.dds"),
        "transitive closure must include shared/lowlight/customtexture/robe.dds"
    );

    // Names of stock files stay as they are even when the bundle has files at the end of their
    // paths (`tables/loot.tab`, `data/robe.iff`).
    let cfg2 = BundleBuildConfig::new(
        "lowlight.shared.assets.stock_precedence.v1",
        "lowlight",
        "https://cdn.lowlight.example/blobs",
        1_770_000_000,
    );
    let mut b2 = BundleBuilder::new(cfg2).unwrap();
    let stock_iff = iff_form(
        b"SHOT",
        &[
            iff_chunk(b"XXXX", b"movementDatatable\0\x01datatables/loot.tab\0"),
            iff_chunk(b"XXXX", b"clientDataFile\0\x01clientdata/robe.iff\0"),
        ],
    );
    b2.add_template(
        "object/tangible/wearables/robe/shared_stock_ref.iff",
        ManifestTemplateKind::Wearable,
        stock_iff,
    )
    .unwrap()
    .add_file("tables/loot.tab", b"BUNDLED_TABLE".to_vec())
    .unwrap()
    .add_file("data/robe.iff", b"BUNDLED_DATA".to_vec())
    .unwrap();
    let built2 = b2.build(&signer).unwrap();
    let entry2 = built2
        .signed_manifest
        .manifest
        .files
        .iter()
        .find(|f| f.path == "shared/lowlight/object/tangible/wearables/robe/shared_stock_ref.iff")
        .unwrap();
    assert_eq!(
        entry2.deps,
        vec![
            "clientdata/robe.iff".to_owned(),
            "datatables/loot.tab".to_owned()
        ]
    );
    let reader2 = TreV5Reader::parse(&built2.chunks[0].bytes, "shared/lowlight/").unwrap();
    let rewritten = reader2
        .read_entry(
            reader2
                .find("shared/lowlight/object/tangible/wearables/robe/shared_stock_ref.iff")
                .unwrap(),
        )
        .unwrap();
    let rewritten_str = String::from_utf8_lossy(&rewritten);
    assert!(rewritten_str.contains("datatables/loot.tab"));
    assert!(rewritten_str.contains("clientdata/robe.iff"));
    assert!(!rewritten_str.contains("datashared/"));
    assert!(!rewritten_str.contains("clientshared/"));
}
