//! Issuing and verifying Ed25519 visit and adapter tokens.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sg_space::{
    AdapterTokenClaims, AdapterTokenIssuer, AdapterTokenVerifier, StubTokenIssuer, TokenError,
    VisitTokenClaims, VisitTokenVerifier, MAX_ADMISSION_ID_LEN,
};

const NOW: u64 = 1_800_000_000;

fn claims() -> VisitTokenClaims {
    VisitTokenClaims {
        origin_galaxy_id: "restoration".into(),
        canonical_character_id: "resto:ch_1".into(),
        space_id: "cantina".into(),
        issued_at_unix: NOW - 10,
        expires_at_unix: NOW + 60,
        ..Default::default()
    }
}

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([7; 32])
}

fn verify(token: &str) -> Result<VisitTokenClaims, TokenError> {
    VisitTokenVerifier::new([issuer().verifying_key()]).verify(token, "restoration", "cantina", NOW)
}

#[test]
fn a_valid_token_yields_its_claims() {
    assert_eq!(verify(&issuer().issue(&claims())), Ok(claims()));
}

#[test]
fn any_configured_issuer_is_trusted() {
    let rotated = StubTokenIssuer::from_seed([8; 32]);
    let verifier = VisitTokenVerifier::new([issuer().verifying_key(), rotated.verifying_key()]);

    for issuer in [issuer(), rotated] {
        let token = issuer.issue(&claims());
        assert_eq!(
            verifier.verify(&token, "restoration", "cantina", NOW),
            Ok(claims())
        );
    }
}

#[test]
fn a_token_from_an_unknown_issuer_is_untrusted() {
    let token = StubTokenIssuer::from_seed([9; 32]).issue(&claims());
    assert_eq!(verify(&token), Err(TokenError::Untrusted));

    let nobody = VisitTokenVerifier::new([]);
    assert_eq!(
        nobody.verify(&issuer().issue(&claims()), "restoration", "cantina", NOW),
        Err(TokenError::Untrusted)
    );
}

#[test]
fn a_token_cannot_be_altered() {
    let token = issuer().issue(&claims());
    let [version, _, signature] = token.split('.').collect::<Vec<_>>()[..] else {
        panic!("unexpected token layout: {token}");
    };
    let forged = VisitTokenClaims {
        expires_at_unix: u64::MAX,
        ..claims()
    };
    let forged = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&forged).unwrap());
    assert_eq!(
        verify(&format!("{version}.{forged}.{signature}")),
        Err(TokenError::Untrusted)
    );

    for position in 0..token.len() {
        let mut altered = token.clone().into_bytes();
        altered[position] = if altered[position] == b'A' {
            b'B'
        } else {
            b'A'
        };
        let altered = String::from_utf8(altered).unwrap();
        assert!(verify(&altered).is_err(), "accepted {altered}");
    }
}

#[test]
fn malformed_tokens_are_rejected() {
    let token = issuer().issue(&claims());
    let [version, body, signature] = token.split('.').collect::<Vec<_>>()[..] else {
        panic!("unexpected token layout: {token}");
    };
    for malformed in [
        String::new(),
        "not a token".into(),
        "..".into(),
        "é.é.é".into(),
        format!("{body}.{signature}"),
        format!("other.{body}.{signature}"),
        format!("{version}.{body}"),
        format!("{version}.{body}."),
        format!("{version}.{body}.!!!"),
        format!("{version}.{body}.{}", &signature[..signature.len() - 4]),
        format!("{token}.extra"),
        format!("{token}="),
    ] {
        assert_eq!(
            verify(&malformed),
            Err(TokenError::Malformed),
            "{malformed:?}"
        );
    }
}

#[test]
fn a_token_expires_at_its_expiry_time() {
    let expiring_at = |expires_at_unix| {
        verify(&issuer().issue(&VisitTokenClaims {
            expires_at_unix,
            ..claims()
        }))
    };
    assert!(expiring_at(NOW + 1).is_ok());
    assert_eq!(expiring_at(NOW), Err(TokenError::Expired));
    assert_eq!(expiring_at(NOW - 1), Err(TokenError::Expired));
}

#[test]
fn a_token_is_bound_to_its_origin_galaxy_and_space() {
    let elsewhere = VisitTokenClaims {
        space_id: "starport".into(),
        ..claims()
    };
    assert_eq!(
        verify(&issuer().issue(&elsewhere)),
        Err(TokenError::WrongSpace)
    );

    let other_galaxy = VisitTokenClaims {
        origin_galaxy_id: "swg-source".into(),
        ..claims()
    };
    assert_eq!(
        verify(&issuer().issue(&other_galaxy)),
        Err(TokenError::WrongOriginGalaxy)
    );
}

fn adapter_claims() -> AdapterTokenClaims {
    AdapterTokenClaims {
        origin_galaxy_id: "restoration".into(),
        issued_at_unix: NOW - 10,
        expires_at_unix: NOW + 60,
        ..Default::default()
    }
}

/// Holds the same key as `issuer`.
fn adapter_issuer() -> AdapterTokenIssuer {
    AdapterTokenIssuer::from_seed([7; 32])
}

fn verify_adapter(token: &str) -> Result<AdapterTokenClaims, TokenError> {
    AdapterTokenVerifier::new([adapter_issuer().verifying_key()]).verify(token, "restoration", NOW)
}

#[test]
fn an_adapter_token_is_bound_to_its_issuer_origin_galaxy_and_expiry() {
    let token = adapter_issuer().issue(&adapter_claims());
    assert!(token.starts_with("sg-adapter-v1:"), "{token}");
    assert_eq!(verify_adapter(&token), Ok(adapter_claims()));

    let stranger = AdapterTokenIssuer::from_seed([9; 32]).issue(&adapter_claims());
    assert_eq!(verify_adapter(&stranger), Err(TokenError::Untrusted));
    let other_galaxy = adapter_issuer().issue(&AdapterTokenClaims {
        origin_galaxy_id: "swg-source".into(),
        ..adapter_claims()
    });
    assert_eq!(
        verify_adapter(&other_galaxy),
        Err(TokenError::WrongOriginGalaxy)
    );
    let expired = adapter_issuer().issue(&AdapterTokenClaims {
        expires_at_unix: NOW,
        ..adapter_claims()
    });
    assert_eq!(verify_adapter(&expired), Err(TokenError::Expired));
    assert_eq!(verify_adapter(""), Err(TokenError::Malformed));
}

#[test]
fn visit_and_adapter_tokens_from_one_key_are_not_interchangeable() {
    let visit = issuer().issue(&claims());
    let adapter = adapter_issuer().issue(&adapter_claims());
    assert_eq!(verify_adapter(&visit), Err(TokenError::Malformed));
    assert_eq!(verify(&adapter), Err(TokenError::Malformed));

    // Swapping the prefix breaks the signature, which covers it.
    let relabelled = visit.replacen("sgvt1.", "sg-adapter-v1:", 1);
    assert_eq!(verify_adapter(&relabelled), Err(TokenError::Untrusted));
    let relabelled = adapter.replacen("sg-adapter-v1:", "sgvt1.", 1);
    assert_eq!(verify(&relabelled), Err(TokenError::Untrusted));
}

#[test]
fn origin_scoped_issuer_cannot_mint_visit_or_adapter_tokens_for_another_galaxy() {
    let galaxy_a_visit_issuer = StubTokenIssuer::from_seed([11; 32]);
    let galaxy_b_visit_issuer = StubTokenIssuer::from_seed([22; 32]);
    let global_visit_issuer = StubTokenIssuer::from_seed([33; 32]);

    let visit_verifier = VisitTokenVerifier::empty()
        .with_issuer_for_origin(galaxy_a_visit_issuer.verifying_key(), "galaxy-a")
        .with_issuer_for_origin(galaxy_b_visit_issuer.verifying_key(), "galaxy-b")
        .with_global_issuer(global_visit_issuer.verifying_key());

    let a_claims = VisitTokenClaims {
        origin_galaxy_id: "galaxy-a".into(),
        ..claims()
    };
    let b_claims = VisitTokenClaims {
        origin_galaxy_id: "galaxy-b".into(),
        ..claims()
    };

    // Valid scoped tokens succeed for their own galaxy.
    assert_eq!(
        visit_verifier.verify(
            &galaxy_a_visit_issuer.issue(&a_claims),
            "galaxy-a",
            "cantina",
            NOW
        ),
        Ok(a_claims.clone())
    );
    assert_eq!(
        visit_verifier.verify(
            &galaxy_b_visit_issuer.issue(&b_claims),
            "galaxy-b",
            "cantina",
            NOW
        ),
        Ok(b_claims.clone())
    );
    // Global issuer still works for any galaxy.
    assert_eq!(
        visit_verifier.verify(
            &global_visit_issuer.issue(&b_claims),
            "galaxy-b",
            "cantina",
            NOW
        ),
        Ok(b_claims.clone())
    );

    // Stolen Galaxy A key forging a Galaxy B token is rejected.
    let forged_for_b = galaxy_a_visit_issuer.issue(&b_claims);
    assert_eq!(
        visit_verifier.verify(&forged_for_b, "galaxy-b", "cantina", NOW),
        Err(TokenError::IssuerNotAuthorizedForOrigin)
    );
    // Presenting Galaxy A's forged B-claims token on Galaxy A fails origin mismatch.
    assert_eq!(
        visit_verifier.verify(&forged_for_b, "galaxy-a", "cantina", NOW),
        Err(TokenError::WrongOriginGalaxy)
    );

    // Same isolation holds for AdapterTokenVerifier.
    let galaxy_a_adapter_issuer = AdapterTokenIssuer::from_seed([44; 32]);
    let galaxy_b_adapter_issuer = AdapterTokenIssuer::from_seed([55; 32]);
    let adapter_verifier = AdapterTokenVerifier::empty()
        .with_issuer_for_origin(galaxy_a_adapter_issuer.verifying_key(), "galaxy-a")
        .with_issuer_for_origin(galaxy_b_adapter_issuer.verifying_key(), "galaxy-b");

    let a_adapter = AdapterTokenClaims {
        origin_galaxy_id: "galaxy-a".into(),
        ..adapter_claims()
    };
    let b_adapter = AdapterTokenClaims {
        origin_galaxy_id: "galaxy-b".into(),
        ..adapter_claims()
    };
    assert_eq!(
        adapter_verifier.verify(&galaxy_a_adapter_issuer.issue(&a_adapter), "galaxy-a", NOW),
        Ok(a_adapter)
    );
    assert_eq!(
        adapter_verifier.verify(&galaxy_a_adapter_issuer.issue(&b_adapter), "galaxy-b", NOW),
        Err(TokenError::IssuerNotAuthorizedForOrigin)
    );
}

#[test]
fn node_audience_and_single_use_admission_id_replay_protection_are_enforced() {
    let verifier =
        VisitTokenVerifier::new([issuer().verifying_key()]).with_node_audience("core-us-west-1");

    // Token without node_audience is rejected when verifier requires one.
    assert_eq!(
        verifier.verify(&issuer().issue(&claims()), "restoration", "cantina", NOW),
        Err(TokenError::WrongAudience)
    );

    // Token with wrong audience is rejected.
    let wrong_aud = VisitTokenClaims {
        node_audience: Some("core-eu-central-1".into()),
        ..claims()
    };
    assert_eq!(
        verifier.verify(&issuer().issue(&wrong_aud), "restoration", "cantina", NOW),
        Err(TokenError::WrongAudience)
    );

    // Single-use token with matching audience succeeds once, then is rejected on replay.
    let single_use = VisitTokenClaims {
        node_audience: Some("core-us-west-1".into()),
        admission_id: Some("adm-001".into()),
        ..claims()
    };
    let token = issuer().issue(&single_use);
    assert_eq!(
        verifier.verify(&token, "restoration", "cantina", NOW),
        Ok(single_use.clone())
    );
    assert_eq!(
        verifier.verify(&token, "restoration", "cantina", NOW + 1),
        Err(TokenError::Replayed)
    );

    // A fresh admission_id succeeds.
    let next_use = VisitTokenClaims {
        admission_id: Some("adm-002".into()),
        ..single_use
    };
    assert_eq!(
        verifier.verify(
            &issuer().issue(&next_use),
            "restoration",
            "cantina",
            NOW + 1
        ),
        Ok(next_use)
    );

    // AdapterTokenVerifier enforces node_audience as well.
    let adapter_verifier = AdapterTokenVerifier::new([adapter_issuer().verifying_key()])
        .with_node_audience("core-us-west-1");
    assert_eq!(
        adapter_verifier.verify(
            &adapter_issuer().issue(&adapter_claims()),
            "restoration",
            NOW
        ),
        Err(TokenError::WrongAudience)
    );
    let scoped_adapter = AdapterTokenClaims {
        node_audience: Some("core-us-west-1".into()),
        ..adapter_claims()
    };
    assert_eq!(
        adapter_verifier.verify(&adapter_issuer().issue(&scoped_adapter), "restoration", NOW),
        Ok(scoped_adapter)
    );
}

#[test]
fn replay_cache_is_origin_namespaced_bounded_and_recovers_after_expiry() {
    let galaxy_a_issuer = StubTokenIssuer::from_seed([12; 32]);
    let galaxy_b_issuer = StubTokenIssuer::from_seed([13; 32]);
    let verifier = VisitTokenVerifier::empty()
        .with_issuer_for_origin(galaxy_a_issuer.verifying_key(), "galaxy-a")
        .with_issuer_for_origin(galaxy_b_issuer.verifying_key(), "galaxy-b")
        .with_max_replay_entries(2)
        .with_max_replay_ttl_secs(120);

    // Two different origins can each redeem the same `admission_id` independently.
    let a_claims = VisitTokenClaims {
        origin_galaxy_id: "galaxy-a".into(),
        admission_id: Some("adm-001".into()),
        expires_at_unix: NOW + 10,
        ..claims()
    };
    let b_claims = VisitTokenClaims {
        origin_galaxy_id: "galaxy-b".into(),
        admission_id: Some("adm-001".into()),
        expires_at_unix: NOW + 20,
        ..claims()
    };
    let a_token = galaxy_a_issuer.issue(&a_claims);
    let b_token = galaxy_b_issuer.issue(&b_claims);

    assert_eq!(
        verifier.verify(&a_token, "galaxy-a", "cantina", NOW),
        Ok(a_claims)
    );
    assert_eq!(
        verifier.verify(&b_token, "galaxy-b", "cantina", NOW),
        Ok(b_claims)
    );
    // Each origin's own token is rejected on replay.
    assert_eq!(
        verifier.verify(&a_token, "galaxy-a", "cantina", NOW + 1),
        Err(TokenError::Replayed)
    );
    assert_eq!(
        verifier.verify(&b_token, "galaxy-b", "cantina", NOW + 1),
        Err(TokenError::Replayed)
    );

    // Cache now holds 2 live entries (capacity = 2). A third single-use token fails closed.
    let c_claims = VisitTokenClaims {
        origin_galaxy_id: "galaxy-a".into(),
        admission_id: Some("adm-002".into()),
        expires_at_unix: NOW + 30,
        ..claims()
    };
    let c_token = galaxy_a_issuer.issue(&c_claims);
    assert_eq!(
        verifier.verify(&c_token, "galaxy-a", "cantina", NOW + 5),
        Err(TokenError::ReplayCacheFull)
    );

    // Once galaxy-a's first entry expires at NOW + 10, pruning frees capacity and adm-002 succeeds.
    assert_eq!(
        verifier.verify(&c_token, "galaxy-a", "cantina", NOW + 10),
        Ok(c_claims)
    );
    // And adm-002 itself is now protected against replay.
    assert_eq!(
        verifier.verify(&c_token, "galaxy-a", "cantina", NOW + 11),
        Err(TokenError::Replayed)
    );

    // A single-use token whose remaining lifetime exceeds max_replay_ttl_secs is rejected.
    let too_long = VisitTokenClaims {
        origin_galaxy_id: "galaxy-a".into(),
        admission_id: Some("adm-long".into()),
        expires_at_unix: NOW + 10_000,
        ..claims()
    };
    assert_eq!(
        verifier.verify(
            &galaxy_a_issuer.issue(&too_long),
            "galaxy-a",
            "cantina",
            NOW + 25
        ),
        Err(TokenError::LifetimeTooLong)
    );
}

#[test]
fn v2_tokens_cannot_be_downgraded_to_legacy_v1_verifiers_and_v1_forbids_v2_claims() {
    use ed25519_dalek::{Signature, Signer, SigningKey};

    // Simulate a legacy v1 verifier that only accepts `sgvt1.` / `sg-adapter-v1:` and ignores
    // unknown JSON claims.
    let legacy_v1_accepts = |prefix: &str, token: &str, key: ed25519_dalek::VerifyingKey| -> bool {
        let Some((signed, sig_b64)) = token.rsplit_once('.') else {
            return false;
        };
        if !signed.starts_with(prefix) {
            return false;
        }
        let Ok(sig_bytes) = URL_SAFE_NO_PAD.decode(sig_b64) else {
            return false;
        };
        let Ok(sig) = Signature::from_slice(&sig_bytes) else {
            return false;
        };
        key.verify_strict(signed.as_bytes(), &sig).is_ok()
    };

    let visit_aud = VisitTokenClaims {
        node_audience: Some("core-us-west-1".into()),
        ..claims()
    };
    let visit_jti = VisitTokenClaims {
        admission_id: Some("adm-v2".into()),
        ..claims()
    };
    let adapter_aud = AdapterTokenClaims {
        node_audience: Some("core-us-west-1".into()),
        ..adapter_claims()
    };

    let visit_aud_tok = issuer().issue(&visit_aud);
    let visit_jti_tok = issuer().issue(&visit_jti);
    let adapter_aud_tok = adapter_issuer().issue(&adapter_aud);

    // Restricted tokens use distinct v2 prefixes so legacy v1 verifiers reject them outright.
    assert!(visit_aud_tok.starts_with("sgvt2."), "{visit_aud_tok}");
    assert!(visit_jti_tok.starts_with("sgvt2."), "{visit_jti_tok}");
    assert!(
        adapter_aud_tok.starts_with("sg-adapter-v2:"),
        "{adapter_aud_tok}"
    );
    assert!(!legacy_v1_accepts(
        "sgvt1.",
        &visit_aud_tok,
        issuer().verifying_key()
    ));
    assert!(!legacy_v1_accepts(
        "sgvt1.",
        &visit_jti_tok,
        issuer().verifying_key()
    ));
    assert!(!legacy_v1_accepts(
        "sg-adapter-v1:",
        &adapter_aud_tok,
        adapter_issuer().verifying_key()
    ));

    // Current verifiers accept v2 tokens and enforce aud / jti.
    let aud_verifier =
        VisitTokenVerifier::new([issuer().verifying_key()]).with_node_audience("core-us-west-1");
    assert_eq!(
        aud_verifier.verify(&visit_aud_tok, "restoration", "cantina", NOW),
        Ok(visit_aud.clone())
    );
    let jti_verifier = VisitTokenVerifier::new([issuer().verifying_key()]);
    assert_eq!(
        jti_verifier.verify(&visit_jti_tok, "restoration", "cantina", NOW),
        Ok(visit_jti.clone())
    );
    assert_eq!(
        jti_verifier.verify(&visit_jti_tok, "restoration", "cantina", NOW),
        Err(TokenError::Replayed)
    );
    let adapter_aud_verifier = AdapterTokenVerifier::new([adapter_issuer().verifying_key()])
        .with_node_audience("core-us-west-1");
    assert_eq!(
        adapter_aud_verifier.verify(&adapter_aud_tok, "restoration", NOW),
        Ok(adapter_aud.clone())
    );

    // Hand-signed legacy v1 tokens illegally embedding `node_audience` or `admission_id` are
    // rejected by the current verifier.
    let raw_key = SigningKey::from_bytes(&[7; 32]);
    let sign_raw = |prefix: &str, body: Vec<u8>| {
        let signed = format!("{prefix}{}", URL_SAFE_NO_PAD.encode(body));
        let sig = raw_key.sign(signed.as_bytes());
        format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()))
    };
    let illegal_v1_visit_aud = sign_raw("sgvt1.", serde_json::to_vec(&visit_aud).unwrap());
    let illegal_v1_visit_jti = sign_raw("sgvt1.", serde_json::to_vec(&visit_jti).unwrap());
    let illegal_v1_adapter_aud =
        sign_raw("sg-adapter-v1:", serde_json::to_vec(&adapter_aud).unwrap());

    assert_eq!(
        aud_verifier.verify(&illegal_v1_visit_aud, "restoration", "cantina", NOW),
        Err(TokenError::Malformed)
    );
    assert_eq!(
        jti_verifier.verify(&illegal_v1_visit_jti, "restoration", "cantina", NOW),
        Err(TokenError::Malformed)
    );
    assert_eq!(
        adapter_aud_verifier.verify(&illegal_v1_adapter_aud, "restoration", NOW),
        Err(TokenError::Malformed)
    );
}

#[test]
fn oversized_admission_id_is_rejected_on_signing_and_verification() {
    use ed25519_dalek::{Signer, SigningKey};

    let exact_limit = VisitTokenClaims {
        admission_id: Some("a".repeat(MAX_ADMISSION_ID_LEN)),
        ..claims()
    };
    let token = issuer().try_issue(&exact_limit).unwrap();
    let verifier = VisitTokenVerifier::new([issuer().verifying_key()]);
    assert_eq!(
        verifier.verify(&token, "restoration", "cantina", NOW),
        Ok(exact_limit)
    );

    let oversized = VisitTokenClaims {
        admission_id: Some("a".repeat(MAX_ADMISSION_ID_LEN + 1)),
        ..claims()
    };
    assert_eq!(issuer().try_issue(&oversized), Err(TokenError::Malformed));

    let empty = VisitTokenClaims {
        admission_id: Some(String::new()),
        ..claims()
    };
    assert_eq!(issuer().try_issue(&empty), Err(TokenError::Malformed));

    // Even if a rogue issuer signs a v2 token bypassing StubTokenIssuer, verify rejects it.
    let raw_key = SigningKey::from_bytes(&[7; 32]);
    let body = serde_json::to_vec(&oversized).unwrap();
    let signed = format!("sgvt2.{}", URL_SAFE_NO_PAD.encode(body));
    let sig = raw_key.sign(signed.as_bytes());
    let rogue_token = format!("{signed}.{}", URL_SAFE_NO_PAD.encode(sig.to_bytes()));
    assert_eq!(
        verifier.verify(&rogue_token, "restoration", "cantina", NOW),
        Err(TokenError::Malformed)
    );
}

#[test]
fn per_origin_replay_quota_isolates_saturated_origin_from_other_origins() {
    let galaxy_a_issuer = StubTokenIssuer::from_seed([21; 32]);
    let galaxy_b_issuer = StubTokenIssuer::from_seed([22; 32]);
    let verifier = VisitTokenVerifier::empty()
        .with_issuer_for_origin(galaxy_a_issuer.verifying_key(), "galaxy-a")
        .with_issuer_for_origin(galaxy_b_issuer.verifying_key(), "galaxy-b")
        .with_max_replay_entries(16)
        .with_max_replay_entries_per_origin(2);

    let mint = |issuer: &StubTokenIssuer, origin: &str, id: &str, expires_at_unix: u64| {
        let claims = VisitTokenClaims {
            origin_galaxy_id: origin.into(),
            admission_id: Some(id.into()),
            expires_at_unix,
            ..claims()
        };
        let token = issuer.issue(&claims);
        (token, claims)
    };

    // Origin A fills its per-origin quota (2 entries).
    let (a1_tok, a1) = mint(&galaxy_a_issuer, "galaxy-a", "a-1", NOW + 10);
    let (a2_tok, a2) = mint(&galaxy_a_issuer, "galaxy-a", "a-2", NOW + 20);
    let (a3_tok, a3) = mint(&galaxy_a_issuer, "galaxy-a", "a-3", NOW + 30);
    assert_eq!(verifier.verify(&a1_tok, "galaxy-a", "cantina", NOW), Ok(a1));
    assert_eq!(verifier.verify(&a2_tok, "galaxy-a", "cantina", NOW), Ok(a2));
    assert_eq!(
        verifier.verify(&a3_tok, "galaxy-a", "cantina", NOW + 1),
        Err(TokenError::ReplayCacheFull)
    );

    // Origin B is unaffected by Origin A's saturation and redeems cleanly up to its own quota.
    let (b1_tok, b1) = mint(&galaxy_b_issuer, "galaxy-b", "b-1", NOW + 30);
    let (b2_tok, b2) = mint(&galaxy_b_issuer, "galaxy-b", "b-2", NOW + 30);
    assert_eq!(
        verifier.verify(&b1_tok, "galaxy-b", "cantina", NOW + 1),
        Ok(b1)
    );
    assert_eq!(
        verifier.verify(&b2_tok, "galaxy-b", "cantina", NOW + 1),
        Ok(b2)
    );
    assert_eq!(
        verifier.verify(&b1_tok, "galaxy-b", "cantina", NOW + 2),
        Err(TokenError::Replayed)
    );

    // Once Origin A's first entry expires, its per-origin count drops and it can redeem again.
    assert_eq!(
        verifier.verify(&a3_tok, "galaxy-a", "cantina", NOW + 10),
        Ok(a3)
    );
}
