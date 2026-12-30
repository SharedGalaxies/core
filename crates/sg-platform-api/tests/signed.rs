use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::SigningKey;
use sg_platform_api::signed::{
    encode_public_key, open, parse_public_key, seal, Opened, SignedError,
};
use sg_platform_api::{HistoryAttestation, NodeHeartbeat};

fn key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn attestation() -> HistoryAttestation {
    HistoryAttestation {
        record_id: "r-1".into(),
        revision: 1,
        origin_galaxy_id: "lowlight".into(),
        canonical_character_id: "501".into(),
        character_name: "Mirren Vos".into(),
        title: "Master Musician".into(),
        when: "2025".into(),
        issued_at_unix: 1_750_000_000,
    }
}

#[test]
fn a_sealed_record_opens_with_the_key_that_signed_it() {
    let text = seal(&key(1), &attestation());
    assert!(text.starts_with("sgha1."));
    let trusted = [key(2).verifying_key(), key(1).verifying_key()];
    assert_eq!(
        open(&text, &trusted),
        Ok(Opened {
            record: attestation(),
            key: key(1).verifying_key()
        })
    );
}

#[test]
fn no_changed_character_goes_unnoticed() {
    let text = seal(&key(1), &attestation());
    let trusted = [key(1).verifying_key()];
    for at in 0..text.len() {
        let mut altered = text.clone().into_bytes();
        altered[at] = if altered[at] == b'A' { b'B' } else { b'A' };
        let altered = String::from_utf8(altered).unwrap();
        assert!(
            open::<HistoryAttestation>(&altered, &trusted).is_err(),
            "character {at}"
        );
    }
}

#[test]
fn claims_cannot_be_swapped_under_a_signature() {
    let text = seal(&key(1), &attestation());
    let signature = text.rsplit_once('.').unwrap().1;
    let mut forged = attestation();
    forged.title = "Jedi Master".into();
    let claims = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap());
    let result = open::<HistoryAttestation>(
        &format!("sgha1.{claims}.{signature}"),
        &[key(1).verifying_key()],
    );
    assert_eq!(result, Err(SignedError::Untrusted));
}

#[test]
fn an_untrusted_key_is_refused() {
    let text = seal(&key(1), &attestation());
    let others = [key(2).verifying_key()];
    assert_eq!(
        open::<HistoryAttestation>(&text, &others),
        Err(SignedError::Untrusted)
    );
    assert_eq!(
        open::<HistoryAttestation>(&text, &[]),
        Err(SignedError::Untrusted)
    );
}

#[test]
fn one_kind_of_record_does_not_pass_as_another() {
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: "platform".into(),
        boot_id: "b".into(),
        seq: 1,
        sent_at_unix: 1,
        spaces: Vec::new(),
    };
    let trusted = [key(1).verifying_key()];
    let text = seal(&key(1), &heartbeat);
    assert!(text.starts_with("sgnh1."));
    assert_eq!(
        open::<HistoryAttestation>(&text, &trusted),
        Err(SignedError::Malformed)
    );
    let relabelled = text.replacen("sgnh1.", "sgha1.", 1);
    assert_eq!(
        open::<HistoryAttestation>(&relabelled, &trusted),
        Err(SignedError::Untrusted)
    );
}

#[test]
fn malformed_text_is_refused() {
    let trusted = [key(1).verifying_key()];
    for text in [
        "",
        ".",
        "sgha1.",
        "sgha1..",
        "sgha1.e30",
        "sgha1.e30.AAAA",
        "sgha1.!.!",
    ] {
        assert_eq!(
            open::<HistoryAttestation>(text, &trusted),
            Err(SignedError::Malformed),
            "{text}"
        );
    }
}

#[test]
fn a_public_key_survives_its_text_form() {
    let public = key(7).verifying_key();
    assert_eq!(parse_public_key(&encode_public_key(&public)), Some(public));
    assert_eq!(parse_public_key("AAAA"), None);
    assert_eq!(parse_public_key("not a key"), None);
}

#[test]
fn open_heartbeat_respects_loopback_http_opt_in_and_separates_auth_from_payload_errors() {
    use ed25519_dalek::Signer;
    use sg_modules::{
        AssetPackRequirement, ManifestRefError, SignedManifestRef, SpaceRequirements,
        SYS_SPATIAL_V1,
    };
    use sg_platform_api::signed::{open_heartbeat, HeartbeatOpenError, SignedRecord};
    use sg_platform_api::HostedSpace;

    let signing_key = key(9);
    let trusted = [signing_key.verifying_key()];
    let sign_raw = |k: &SigningKey, json: &str| {
        let signed = format!(
            "{}{}",
            NodeHeartbeat::PREFIX,
            URL_SAFE_NO_PAD.encode(json.as_bytes())
        );
        let sig = k.sign(signed.as_bytes());
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    };

    // Valid heartbeat with loopback HTTP manifest constructed via new_loopback_http.
    let loopback_manifest =
        SignedManifestRef::new_loopback_http("http://127.0.0.1:8780/m.json", "ed25519:sig")
            .unwrap()
            .with_origin_galaxy_id("lowlight");
    let hb = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: "platform.test".into(),
        boot_id: "boot-1".into(),
        seq: 1,
        sent_at_unix: 1_800_000_000,
        spaces: vec![HostedSpace {
            space_id: "cantina".into(),
            scene_id: "classic/cantina".into(),
            visitors: 1,
            max_visitors: 64,
            galaxies: ["lowlight".to_owned()].into(),
            requirements: SpaceRequirements::new(
                [SYS_SPATIAL_V1],
                [AssetPackRequirement::streamable(
                    "lowlight.shared.assets.festival.v1",
                    loopback_manifest.clone(),
                )],
            ),
            present: ["a-mark".to_owned()].into(),
        }],
    };
    let sealed_loopback = seal(&signing_key, &hb);

    // Default `open` and `open_heartbeat(..., false)` both reject loopback HTTP.
    assert_eq!(
        open::<NodeHeartbeat>(&sealed_loopback, &trusted),
        Err(SignedError::Malformed)
    );
    assert_eq!(
        open_heartbeat(&sealed_loopback, &trusted, "node-1", "platform.test", false),
        Err(HeartbeatOpenError::InvalidManifest(
            ManifestRefError::InvalidUrl
        ))
    );

    // Opt-in `allow_loopback_http_manifests = true` accepts loopback HTTP and preserves origin.
    let opened =
        open_heartbeat(&sealed_loopback, &trusted, "node-1", "platform.test", true).unwrap();
    assert_eq!(opened.record, hb);

    // Non-loopback HTTP remains rejected even when `allow_loopback_http_manifests = true`.
    let remote_http_json = serde_json::to_string(&hb)
        .unwrap()
        .replace("http://127.0.0.1:8780/m.json", "http://example.com/m.json");
    let sealed_remote_http = sign_raw(&signing_key, &remote_http_json);
    assert_eq!(
        open_heartbeat(
            &sealed_remote_http,
            &trusted,
            "node-1",
            "platform.test",
            true
        ),
        Err(HeartbeatOpenError::InvalidManifest(
            ManifestRefError::InvalidUrl
        ))
    );

    // Bad key, wrong audience, or wrong node_id remain `Unauthenticated`.
    assert_eq!(
        open_heartbeat(
            &sealed_loopback,
            &[key(2).verifying_key()],
            "node-1",
            "platform.test",
            true
        ),
        Err(HeartbeatOpenError::Unauthenticated)
    );
    assert_eq!(
        open_heartbeat(&sealed_loopback, &trusted, "node-1", "other.test", false),
        Err(HeartbeatOpenError::Unauthenticated)
    );
    assert_eq!(
        open_heartbeat(&sealed_loopback, &trusted, "node-2", "platform.test", false),
        Err(HeartbeatOpenError::Unauthenticated)
    );

    // Valid signature over malformed JSON schema reports `InvalidPayload` (not `Unauthenticated`).
    let bad_schema = sign_raw(&signing_key, r#"{"node_id":"node-1"}"#);
    assert!(matches!(
        open_heartbeat(&bad_schema, &trusted, "node-1", "platform.test", false),
        Err(HeartbeatOpenError::InvalidPayload(_))
    ));
}
