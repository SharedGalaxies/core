//! History that a galaxy signed: what is accepted, how it is shown, and that it outlives both the
//! galaxy and the Platform.

mod support;

use std::path::Path;
use std::process::{Command, Output};

use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use sg_platform::config::GalaxyStatus;
use sg_platform::history::{verify_export, Export};
use sg_platform::live::NewDate;
use sg_platform::store::SqliteStore;
use sg_platform_api::signed::{encode_public_key, open, parse_public_key, seal};
use sg_platform_api::{
    AttestationProof, Galaxy, GalaxyKeys, HistoryAttestation, HistoryKey, HostedSpace,
    NodeHeartbeat, Provenance, PublicPassport,
};
use support::{
    history_key, refusal, test_key, Browser, Galaxies, TempDir, TestPlatform, DANCER, SHADE, START,
    VOS,
};

fn record(record_id: &str, revision: u32, title: &str) -> HistoryAttestation {
    HistoryAttestation {
        record_id: record_id.into(),
        revision,
        origin_galaxy_id: "lowlight".into(),
        canonical_character_id: VOS.into(),
        character_name: "Mirren Vos".into(),
        title: title.into(),
        when: "2025".into(),
        issued_at_unix: 1_750_000_000,
    }
}

/// Sets what Lowlight sends as the history of Mirren Vos, and links.
async fn link_with(galaxies: &Galaxies, browser: &mut Browser, history: Vec<String>) {
    galaxies.lowlight.update(|galaxy| {
        galaxy.players[0].characters[0].history = history;
    });
    let ends_at = browser.link("lowlight", "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, "/passport");
}

async fn titles(browser: &mut Browser) -> Vec<String> {
    let passport = browser.passport().await;
    let history = &passport.characters[0].history;
    history.iter().map(|entry| entry.title.clone()).collect()
}

/// A Passport like the one in the mock-up.
async fn mirren(browser: &mut Browser) {
    browser.sign_up("mirren").await;
    let edit = json!({
        "display_name": "Mirren",
        "role": "Entertainer",
        "tagline": "Entertainer first. Wherever the music is.",
        "plays_as": ["Musician", "Cantina host", "Roleplay events"],
        "around": "Saturday and Sunday evenings",
        "show_hosted": true,
        "published": true,
    });
    browser.patch("/api/v1/me/passport", edit).await.ok();
    let own_words = json!({"title": "Plays slitherhorn, badly"});
    browser.post("/api/v1/me/history", own_words).await.ok();
    browser
        .link("lowlight", "station-mirren", &[VOS, SHADE])
        .await;
    browser.link("tidewater", "tide-mirren", &[DANCER]).await;
    browser.show("Mirren Vos", true).await;
    browser.show("Mirren", true).await;
}

/// The nights of the mock-up, all in the past.
fn host_41_nights(platform: &TestPlatform) {
    let store = &platform.app.store;
    let account_id = store.public_profile("mirren").unwrap().unwrap().account_id;
    for night in 1..=41 {
        let starts_at_unix = START - night * 24 * 60 * 60;
        let date = NewDate {
            event_id: format!("night-{night}"),
            space_id: "classic-cantina".into(),
            account_id: account_id.clone(),
            starts_at_unix,
            ends_at_unix: starts_at_unix + 60 * 60,
        };
        store.add_date(&date, START).unwrap().unwrap();
        let counted = store.count_hosted_night("classic-cantina", starts_at_unix, &|_, _| true);
        assert!(counted.unwrap());
    }
}

#[tokio::test]
async fn the_passport_of_the_mock_up_reads_back() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    mirren(&mut browser).await;
    host_41_nights(&platform);
    let mut visitor = platform.browser();
    let public: PublicPassport = visitor.get("/api/v1/passports/mirren").await.ok().json();
    assert_eq!(public.role, "Entertainer");
    assert_eq!(public.display_name, "Mirren");
    assert_eq!(public.around, "Saturday and Sunday evenings");
    let characters: Vec<_> = public
        .characters
        .iter()
        .map(|c| (c.name.as_str(), c.galaxy_id.as_str(), c.title.as_str()))
        .collect();
    let expected = [
        ("Mirren Vos", "lowlight", "Master Musician"),
        ("Mirren", "tidewater", "Dancer"),
    ];
    assert_eq!(characters, expected);
    let history: Vec<_> = public
        .history
        .iter()
        .map(|e| (e.title.as_str(), e.when.as_str(), e.provenance.clone()))
        .collect();
    let origin = |galaxy_id: &str| Provenance::Origin {
        galaxy_id: galaxy_id.into(),
    };
    let expected = [
        ("Master Musician", "2025", origin("lowlight")),
        (
            "Founding member, The Long Table",
            "2026",
            origin("tidewater"),
        ),
        (
            "41 Shared Space events hosted",
            "",
            Provenance::SharedSpaces,
        ),
        ("Plays slitherhorn, badly", "", Provenance::SelfAuthored),
    ];
    assert_eq!(history, expected);

    // The owner sees the third character, and the same page as everyone in the preview.
    let own = browser.passport().await;
    assert_eq!(own.as_others_see_it, public);
    let hidden: Vec<_> = own.characters.iter().filter(|c| !c.public).collect();
    assert_eq!(hidden.len(), 1);
    assert_eq!(hidden[0].character.name, "Shade");
    assert_eq!(hidden[0].history[0].title, "Ran the Kessel route");

    // Hosted nights are off until the owner turns them on.
    let edit = json!({"show_hosted": false});
    browser.patch("/api/v1/me/passport", edit).await.ok();
    let public = visitor.get("/api/v1/passports/mirren").await;
    assert!(!public.body.contains("events hosted"));
}

#[tokio::test]
async fn only_what_the_galaxy_signed_for_this_character_counts() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;

    let key = history_key("lowlight");
    let good = seal(&key, &record("good", 1, "Master Musician"));
    let (signed, signature) = good.rsplit_once('.').unwrap();
    let other_claims = seal(&key, &record("other", 1, "Jedi Master"));
    let other_claims = other_claims.rsplit_once('.').unwrap().0;
    let mut first = signature.chars();
    let first = if first.next() == Some('A') { "B" } else { "A" };
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: support::AUDIENCE.into(),
        boot_id: "b".into(),
        seq: 1,
        sent_at_unix: 1,
        spaces: Vec::<HostedSpace>::new(),
    };
    let forged = |change: fn(&mut HistoryAttestation)| {
        let mut record = record("forged", 1, "Jedi Master");
        change(&mut record);
        seal(&key, &record)
    };
    let refused = vec![
        // Altered claims, altered signature, no signature.
        format!("{other_claims}.{signature}"),
        format!("{signed}.{first}{}", &signature[1..]),
        signed.to_owned(),
        String::new(),
        // Another galaxy's key, and a key of nobody.
        seal(&history_key("tidewater"), &record("t", 1, "Jedi Master")),
        seal(&test_key("nobody"), &record("n", 1, "Jedi Master")),
        // Another galaxy, another character.
        forged(|record| record.origin_galaxy_id = "tidewater".into()),
        forged(|record| record.canonical_character_id = SHADE.into()),
        // Another kind of record.
        seal(&key, &heartbeat),
        good.replacen("sgha1.", "sgnh1.", 1),
        // Text that could not be shown as signed.
        forged(|record| record.title = String::new()),
        forged(|record| record.title = "Jedi\nMaster".into()),
        forged(|record| record.when = "long ago".into()),
        forged(|record| record.record_id = String::new()),
    ];
    let mut history = refused;
    history.push(good);
    // The link still succeeds with what does verify.
    link_with(&galaxies, &mut browser, history).await;
    assert_eq!(titles(&mut browser).await, ["Master Musician"]);
}

#[tokio::test]
async fn a_higher_revision_replaces_and_a_lower_one_is_ignored() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    let key = history_key("lowlight");
    let send = |revision, title| vec![seal(&key, &record("r", revision, title))];
    link_with(&galaxies, &mut browser, send(2, "Musician")).await;
    let entry_id = browser.passport().await.characters[0].history[0]
        .entry_id
        .clone();
    for (revision, title, shown) in [
        (1, "Novice", "Musician"),
        (2, "Same revision, other words", "Musician"),
        (3, "Master Musician", "Master Musician"),
        (2, "Musician", "Master Musician"),
    ] {
        link_with(&galaxies, &mut browser, send(revision, title)).await;
        assert_eq!(titles(&mut browser).await, [shown]);
    }
    let history = &browser.passport().await.characters[0].history;
    assert_eq!(history[0].entry_id, entry_id);
    // A record the galaxy no longer sends was signed all the same.
    link_with(&galaxies, &mut browser, Vec::new()).await;
    assert_eq!(titles(&mut browser).await, ["Master Musician"]);
}

fn set_history_keys(config: &mut sg_platform::config::Config, keys: &[(&SigningKey, bool)]) {
    config.galaxies[0].history_public_keys = keys
        .iter()
        .map(|(key, retired)| HistoryKey {
            key: encode_public_key(&key.verifying_key()),
            retired: *retired,
        })
        .collect();
}

#[tokio::test]
async fn a_retired_key_signs_nothing_new_and_still_verifies_the_old() {
    let galaxies = Galaxies::start().await;
    let directory = TempDir::new();
    let path = directory.path("platform.sqlite");
    let platform = galaxies.platform(SqliteStore::open(&path).unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    let old_key = history_key("lowlight");
    let old = seal(&old_key, &record("old", 1, "Master Musician"));
    link_with(&galaxies, &mut browser, vec![old.clone()]).await;
    platform.stop().await;

    let new_key = test_key("lowlight's next key");
    let platform = TestPlatform::start_with(
        SqliteStore::open(&path).unwrap(),
        |config| {
            galaxies.configure(config);
            set_history_keys(config, &[(&old_key, true), (&new_key, false)]);
        },
        |_| {},
    )
    .await;
    galaxies.admit(&platform);
    let mut browser = platform.browser();
    browser.sign_in("mirren").await;
    let history = vec![
        old,
        seal(&old_key, &record("late", 1, "Signed too late")),
        seal(&old_key, &record("old", 2, "Changed too late")),
        seal(&new_key, &record("new", 1, "Bandleader")),
    ];
    link_with(&galaxies, &mut browser, history).await;
    assert_eq!(
        titles(&mut browser).await,
        ["Master Musician", "Bandleader"]
    );

    let export = browser.get("/api/v1/me/export").await.ok().body;
    let keys = browser.get("/api/v1/galaxies/keys").await.ok().body;
    let verified = verify_export(&export, &keys).unwrap();
    let retired: Vec<bool> = verified.iter().map(|entry| entry.key_retired).collect();
    assert_eq!(retired.iter().filter(|retired| **retired).count(), 1);
    assert_eq!(retired.len(), 2);
}

/// Runs `sg-platform verify` in a process of its own.
fn verify(directory: &TempDir, export: &str, trust: &Path) -> Output {
    let path = directory.path("export.json");
    std::fs::write(&path, export).unwrap();
    Command::new(env!("CARGO_BIN_EXE_sg-platform"))
        .arg("verify")
        .arg("--trust")
        .arg(trust)
        .arg(path)
        .output()
        .unwrap()
}

#[tokio::test]
async fn history_outlives_the_galaxy_that_signed_it() {
    let galaxies = Galaxies::start().await;
    let directory = TempDir::new();
    let path = directory.path("platform.sqlite");
    let platform = galaxies.platform(SqliteStore::open(&path).unwrap()).await;
    let mut browser = platform.browser();
    mirren(&mut browser).await;
    host_41_nights(&platform);
    let before: PublicPassport = browser.get("/api/v1/passports/mirren").await.ok().json();
    let cookies = browser.cookies.clone();
    platform.stop().await;

    // Lowlight shuts down, and the operator marks it closed.
    let pinned_key = history_key("lowlight").verifying_key();
    galaxies.lowlight.stop().await;
    galaxies.tidewater.stop().await;
    let platform = TestPlatform::start_with(
        SqliteStore::open(&path).unwrap(),
        |config| config.galaxies[0].status = GalaxyStatus::Closed,
        |_| {},
    )
    .await;
    let mut visitor = platform.browser();
    let listed: Vec<Galaxy> = visitor.get("/api/v1/galaxies").await.ok().json();
    assert_eq!((listed.len(), listed[0].open), (4, false));
    let after: PublicPassport = visitor.get("/api/v1/passports/mirren").await.ok().json();
    assert_eq!(after, before);

    let entry = &after.history[0];
    let proof: AttestationProof = visitor
        .get(&format!("/api/v1/attestations/{}", entry.entry_id))
        .await
        .ok()
        .json();
    let opened = open::<HistoryAttestation>(&proof.signed, &[pinned_key]).unwrap();
    assert_eq!(opened.record, proof.claims);
    assert_eq!(opened.record.title, entry.title);
    assert_eq!(parse_public_key(&proof.public_key), Some(pinned_key));
    // What a player says or the network recorded has no proof to show.
    for entry in &after.history[2..] {
        let path = format!("/api/v1/attestations/{}", entry.entry_id);
        assert_eq!(visitor.get(&path).await.error(), refusal(404, "not_found"));
    }

    let keys: Vec<GalaxyKeys> = visitor.get("/api/v1/galaxies/keys").await.ok().json();
    let trust = directory.path("keys.json");
    std::fs::write(&trust, serde_json::to_string(&keys).unwrap()).unwrap();
    let mut browser = platform.browser();
    browser.cookies = cookies;
    let export = browser.get("/api/v1/me/export").await.ok().body;
    platform.stop().await;

    // From here on, nothing runs but the verifier.
    let output = verify(&directory, &export, &trust);
    let shown = String::from_utf8(output.stdout).unwrap();
    assert!(output.status.success(), "{shown}");
    assert!(
        shown.contains("signed by \"lowlight\": \"Master Musician\", 2025"),
        "{shown}"
    );
    assert!(shown.contains("3 history entries verified"), "{shown}");

    // Every changed character of every signature is noticed, and one is enough.
    let parsed: Export = serde_json::from_str(&export).unwrap();
    let signed = &parsed.attestations[0].signed;
    let at = export.find(signed.as_str()).unwrap();
    for offset in 0..signed.len() {
        let mut altered = export.clone().into_bytes();
        let byte = &mut altered[at + offset];
        *byte = if *byte == b'A' { b'B' } else { b'A' };
        let altered = String::from_utf8(altered).unwrap();
        let keys = std::fs::read_to_string(&trust).unwrap();
        assert!(
            verify_export(&altered, &keys).is_err(),
            "character {offset}"
        );
    }
    let altered = export.replacen(
        &signed[..20],
        &signed[..20].replacen("sgha1.e", "sgha1.f", 1),
        1,
    );
    assert_ne!(altered, export);
    assert!(!verify(&directory, &altered, &trust).status.success());

    // A verified entry cannot be relabelled, moved or added around the signatures either.
    let tampered = |change: fn(&mut Value)| {
        let mut export: Value = serde_json::from_str(&export).unwrap();
        change(&mut export);
        export.to_string()
    };
    let owned = "/passport/characters/0/history/0";
    assert!(serde_json::from_str::<Value>(&export)
        .unwrap()
        .pointer(owned)
        .is_some());
    for altered in [
        tampered(|e| e["passport"]["characters"][0]["history"][0]["title"] = json!("Jedi")),
        tampered(|e| e["passport"]["as_others_see_it"]["history"][0]["when"] = json!("1999")),
        tampered(|e| {
            e["passport"]["as_others_see_it"]["history"][3]["provenance"] =
                json!({"kind": "origin", "galaxy_id": "lowlight"});
        }),
        tampered(|e| e["attestations"][0]["claims"]["title"] = json!("Jedi")),
        tampered(|e| e["attestations"] = json!([])),
        tampered(|e| e["characters"] = json!([])),
        tampered(|e| {
            let twice = e["attestations"][0].clone();
            e["attestations"].as_array_mut().unwrap().push(twice);
        }),
    ] {
        assert!(
            !verify(&directory, &altered, &trust).status.success(),
            "{altered}"
        );
    }

    // A key that is only in the export is no key, and a galaxy cannot vouch for another.
    let tidewater_as_lowlight: Vec<GalaxyKeys> = keys
        .iter()
        .map(|galaxy| GalaxyKeys {
            history_public_keys: match galaxy.galaxy_id.as_str() {
                "lowlight" => keys[1].history_public_keys.clone(),
                "tidewater" => keys[0].history_public_keys.clone(),
                _ => galaxy.history_public_keys.clone(),
            },
            ..galaxy.clone()
        })
        .collect();
    for trusted in [Vec::new(), keys[1..].to_vec(), tidewater_as_lowlight] {
        std::fs::write(&trust, serde_json::to_string(&trusted).unwrap()).unwrap();
        let output = verify(&directory, &export, &trust);
        assert!(!output.status.success());
        assert!(!output.stderr.is_empty());
    }
}

#[tokio::test]
async fn a_forged_record_signed_by_a_key_of_the_forger_fails_offline() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    mirren(&mut browser).await;
    let keys = browser.get("/api/v1/galaxies/keys").await.ok().body;
    let export = browser.get("/api/v1/me/export").await.ok().body;
    assert_eq!(verify_export(&export, &keys).unwrap().len(), 3);

    let mut export: Export = serde_json::from_str(&export).unwrap();
    let forger = test_key("forger");
    let proof = &mut export.attestations[0];
    proof.signed = seal(&forger, &proof.claims);
    proof.public_key = encode_public_key(&forger.verifying_key());
    let forged = serde_json::to_string(&export).unwrap();
    assert!(verify_export(&forged, &keys).is_err());
}
