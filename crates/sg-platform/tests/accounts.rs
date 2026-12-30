//! Platform Accounts, sessions and what an owner writes on their Passport.

mod support;

use std::collections::BTreeSet;

use axum::extract::FromRequestParts;
use axum::http::Request;
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sg_platform::auth::{OriginGalaxy, TokenHash};
use sg_platform::config::GalaxyStatus;
use sg_platform::store::SqliteStore;
use sg_platform_api::{HistoryEntry, Provenance, PublicPassport};
use sg_space::{AdapterTokenClaims, AdapterTokenIssuer};
use support::{adapter_key, header, refusal, TempDir, TestPlatform, ADMIN_TOKEN, AUDIENCE, START};

const PASSPORT: &str = "/api/v1/me/passport";

#[tokio::test]
async fn an_account_signs_in_and_out_again() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    browser.get(PASSPORT).await.ok();

    let session = browser.cookies.clone();
    let answer = browser.delete("/api/v1/session").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert!(browser.cookies.is_empty());
    // The session is over, not only forgotten by the browser.
    browser.cookies = session;
    assert_eq!(
        browser.get(PASSPORT).await.error(),
        refusal(401, "not_signed_in")
    );
    browser.sign_in("mirren").await;
    browser.get(PASSPORT).await.ok();
}

#[tokio::test]
async fn handles_are_unique_and_simple() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    for handle in [
        "ab",
        "Mirren",
        "mir ren",
        "mirr_n",
        "mirrén",
        "a-name-that-is-far-too-long",
    ] {
        let answer = browser.choose_handle(handle).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{handle}");
    }
    // The proof stays for another try.
    let mut other = platform.browser();
    assert_eq!(other.prove_email("other").await, "choose_handle");
    let answer = other.choose_handle("mirren");
    assert_eq!(answer.await.error(), refusal(409, "handle_taken"));
    let answer = other.choose_handle("sorrel");
    answer.await.ok();
    // And is used up with that.
    let answer = other.choose_handle("brannoc");
    assert_eq!(answer.await.error(), refusal(401, "not_proved"));
}

#[tokio::test]
async fn a_password_is_not_taken_and_not_repeated() {
    let platform = TestPlatform::start().await;
    let body = json!({"held_id": "", "handle": "mirren", "password": "hunter2"});
    let answer = platform.browser().post("/api/v1/accounts", body).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
    assert!(!answer.body.contains("hunter2"));
}

#[tokio::test]
async fn a_session_ends_after_thirty_days() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    platform.advance(30 * 24 * 60 * 60 - 1);
    browser.get(PASSPORT).await.ok();
    platform.advance(1);
    assert_eq!(
        browser.get(PASSPORT).await.error(),
        refusal(401, "not_signed_in")
    );
}

#[tokio::test]
async fn the_session_cookie_is_out_of_reach_for_scripts_and_other_sites() {
    let https = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| config.public_url = "https://platform.test".into(),
        |_| {},
    )
    .await;
    let loopback = TestPlatform::start().await;
    for (platform, name, secure) in [
        (https, "__Host-sg_session=", true),
        (loopback, "sg_session=", false),
    ] {
        let mut browser = platform.browser();
        assert_eq!(browser.prove_email("mirren").await, "choose_handle");
        let answer = browser.choose_handle("mirren").await.ok();
        let cookie = answer.headers["set-cookie"].to_str().unwrap();
        assert!(cookie.starts_with(name), "{cookie}");
        for attribute in [
            "; Path=/",
            "; HttpOnly",
            "; SameSite=Lax",
            "; Max-Age=2592000",
        ] {
            assert!(cookie.contains(attribute), "{cookie}");
        }
        assert_eq!(cookie.contains("; Secure"), secure, "{cookie}");
        assert!(!cookie.contains("Domain"), "{cookie}");
    }
}

#[tokio::test]
async fn the_database_holds_no_code_and_no_token() {
    let directory = TempDir::new();
    let path = directory.path("platform.sqlite");
    let platform =
        TestPlatform::start_with(SqliteStore::open(&path).unwrap(), |_| {}, |_| {}).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    let token = browser.cookies["sg_session"].clone();
    let link_code = browser.link_code(None).await;
    let methods = "/api/v1/me/sign-in-methods";
    let mail_code = browser.ask_for_mail(methods, "other").await;
    let browser_token = browser.cookies["sg_sign_in"].clone();
    platform.stop().await;
    let mut stored = Vec::new();
    for entry in std::fs::read_dir(path.parent().unwrap()).unwrap() {
        let path = entry.unwrap().path();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{} is readable by others", path.display());
        }
        stored.extend(std::fs::read(path).unwrap());
    }
    let holds = |text: &str| stored.windows(text.len()).any(|at| at == text.as_bytes());
    assert!(holds("mirren"));
    for secret in [&token, &browser_token] {
        assert!(!holds(secret));
    }
    for code in [link_code.strip_prefix("SG-").unwrap(), &mail_code] {
        assert!(!holds(code) && !holds(&code.replace('-', "")));
        // Nor a hash that somebody with the database could search all codes for.
        let plain = TokenHash::of(&code.replace('-', ""));
        let is_there = stored.windows(32).any(|at| at == plain.as_bytes());
        assert_eq!(is_there, code != mail_code, "only a Link Code, for minutes");
    }
}

#[tokio::test]
async fn deleting_an_account_leaves_nothing_of_it() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    browser.publish().await;
    let entry = json!({"title": "Plays slitherhorn, badly"});
    browser.post("/api/v1/me/history", entry).await.ok();
    let mut elsewhere = platform.browser();
    elsewhere.sign_in("mirren").await;

    let answer = browser.delete("/api/v1/me").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert!(browser.cookies.is_empty());
    assert_eq!(
        elsewhere.get(PASSPORT).await.error(),
        refusal(401, "not_signed_in")
    );
    let answer = browser.get("/api/v1/passports/mirren").await;
    assert_eq!(answer.error(), refusal(404, "not_found"));

    browser.sign_up("mirren").await;
    let passport = browser.passport().await;
    assert!(!passport.published);
    assert!(passport.as_others_see_it.history.is_empty());
}

#[tokio::test]
async fn a_passport_is_nobodys_business_until_it_is_published() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    let mut visitor = platform.browser();
    let unused = visitor.get("/api/v1/passports/nobody").await;
    let unpublished = visitor.get("/api/v1/passports/mirren").await;
    assert_eq!(
        (unpublished.status, &unpublished.body),
        (unused.status, &unused.body)
    );

    let edit = json!({
        "display_name": "Mirren",
        "role": "Entertainer",
        "tagline": "Entertainer first. Wherever the music is.",
        "plays_as": ["Musician", "Cantina host", "Roleplay events"],
        "around": "Saturday and Sunday evenings",
        "published": true,
    });
    browser.patch(PASSPORT, edit).await.ok();
    let public: PublicPassport = visitor.get("/api/v1/passports/mirren").await.ok().json();
    assert_eq!(public.display_name, "Mirren");
    assert_eq!(public.role, "Entertainer");
    assert_eq!(
        public.plays_as,
        ["Musician", "Cantina host", "Roleplay events"]
    );
    assert_eq!(public, browser.passport().await.as_others_see_it);

    browser
        .patch(PASSPORT, json!({"published": false}))
        .await
        .ok();
    let again = visitor.get("/api/v1/passports/mirren").await;
    assert_eq!((again.status, &again.body), (unused.status, &unused.body));
    // One field changed, and the others stayed.
    assert_eq!(
        browser.passport().await.as_others_see_it.role,
        "Entertainer"
    );
}

#[tokio::test]
async fn text_on_a_passport_is_short_and_plain() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    for edit in [
        json!({"display_name": ""}),
        json!({"display_name": "x".repeat(41)}),
        json!({"tagline": "two\nlines"}),
        json!({"role": "\u{202e}reniatretnE"}),
        json!({"around": "x".repeat(81)}),
        json!({"plays_as": ["a", "b", "c", "d", "e", "f", "g"]}),
        json!({"plays_as": [""]}),
        json!({"handle": "other"}),
    ] {
        let answer = browser.patch(PASSPORT, edit.clone()).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{edit}");
    }
    // Markup is text like any other. Pages show it as such.
    let edit = json!({"tagline": "<script>alert(1)</script>"});
    browser.patch(PASSPORT, edit).await.ok();
}

#[tokio::test]
async fn a_player_can_say_twenty_things_about_themselves() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    for entry in [
        json!({"title": ""}),
        json!({"title": "x".repeat(81)}),
        json!({"title": "Plays slitherhorn", "when": "last year"}),
        json!({"title": "Jedi", "provenance": {"kind": "origin", "galaxy_id": "lowlight"}}),
    ] {
        let answer = browser.post("/api/v1/me/history", entry.clone()).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{entry}");
    }
    let mut entries: Vec<HistoryEntry> = Vec::new();
    for count in 1..=20 {
        let entry = json!({"title": format!("Entry {count}"), "when": "2025-06"});
        let answer = browser.post("/api/v1/me/history", entry).await.ok();
        entries.push(answer.json());
    }
    let one_more = json!({"title": "Entry 21"});
    let answer = browser.post("/api/v1/me/history", one_more.clone()).await;
    assert_eq!(answer.error(), refusal(409, "history_full"));
    assert_eq!(browser.passport().await.as_others_see_it.history, entries);
    assert!(entries
        .iter()
        .all(|entry| entry.provenance == Provenance::SelfAuthored));

    let first = format!("/api/v1/me/history/{}", entries[0].entry_id);
    let mut other = platform.browser();
    other.sign_up("sorrel").await;
    assert_eq!(
        other.delete(&first).await.error(),
        refusal(404, "not_found")
    );
    browser.delete(&first).await.ok();
    assert_eq!(
        browser.delete(&first).await.error(),
        refusal(404, "not_found")
    );
    browser.post("/api/v1/me/history", one_more).await.ok();
}

#[tokio::test]
async fn the_operator_can_take_a_passport_down_and_put_it_back() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    browser.publish().await;
    let mut visitor = platform.browser();
    let hide = async |token: &str, hidden: bool| {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", header(&format!("Bearer {token}")));
        let body = json!({"kind": "passport", "id": "mirren", "hidden": hidden});
        platform
            .browser()
            .send_with(Method::POST, "/api/v1/admin/hidden", headers, Some(body))
            .await
    };
    for token in ["", "wrong", &ADMIN_TOKEN[1..]] {
        assert_eq!(
            hide(token, true).await.error(),
            refusal(401, "invalid_admin_token")
        );
    }
    visitor.get("/api/v1/passports/mirren").await.ok();

    hide(ADMIN_TOKEN, true).await.ok();
    let hidden = visitor.get("/api/v1/passports/mirren").await;
    assert_eq!(
        hidden.body,
        visitor.get("/api/v1/passports/nobody").await.body
    );
    // It is not a ban: the owner still has everything.
    assert!(browser.passport().await.published);

    hide(ADMIN_TOKEN, false).await.ok();
    visitor.get("/api/v1/passports/mirren").await.ok();
}

#[tokio::test]
async fn a_galaxy_speaks_only_with_a_current_token_for_this_platform() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| config.galaxies[1].status = GalaxyStatus::Closed,
        |_| {},
    )
    .await;
    let caller = async |signer: &str, claims: AdapterTokenClaims, claimed: &str| {
        let token = AdapterTokenIssuer::new(adapter_key(signer)).issue(&claims);
        let request = Request::builder()
            .header("authorization", format!("Bearer {token}"))
            .header("sg-origin-galaxy", claimed)
            .body(())
            .unwrap();
        OriginGalaxy::from_request_parts(&mut request.into_parts().0, &platform.app).await
    };
    let claims = |galaxy_id: &str| AdapterTokenClaims {
        origin_galaxy_id: galaxy_id.into(),
        issued_at_unix: START,
        expires_at_unix: START + 60,
        node_audience: Some(AUDIENCE.into()),
    };
    let lowlight = caller("lowlight", claims("lowlight"), "lowlight").await;
    assert_eq!(lowlight.unwrap(), OriginGalaxy("lowlight".into()));

    let for_a_node = AdapterTokenClaims {
        node_audience: Some("node-1".into()),
        ..claims("lowlight")
    };
    let for_anyone = AdapterTokenClaims {
        node_audience: None,
        ..claims("lowlight")
    };
    let expired = AdapterTokenClaims {
        expires_at_unix: START,
        ..claims("lowlight")
    };
    for (signer, claims, claimed) in [
        ("lowlight", for_a_node, "lowlight"),
        ("lowlight", for_anyone, "lowlight"),
        ("lowlight", expired, "lowlight"),
        ("emberwake", claims("lowlight"), "lowlight"),
        ("lowlight", claims("lowlight"), "emberwake"),
        ("lowlight", claims("emberwake"), "emberwake"),
        ("tidewater", claims("tidewater"), "tidewater"), // closed
        ("nobody", claims("nobody"), "nobody"),
    ] {
        let refused = caller(signer, claims.clone(), claimed).await.unwrap_err();
        assert_eq!(refused.detail.code, "invalid_adapter_token", "{claims:?}");
    }
}

#[tokio::test]
async fn an_export_holds_every_inbox_item_story_and_date() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            let space = json!({
                "space_id": "cantina",
                "node_id": "node-1",
                "name": "Cantina",
                "scene_id": "classic/cantina_s01",
                "schedulers": ["mirren"],
                "opening": "scheduled",
                "access": { "kind": "public" },
            });
            config.spaces = vec![serde_json::from_value(space).unwrap()];
        },
        |app| app.spaces = app.live.clone(),
    )
    .await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;

    for number in 0..10 {
        let notice = json!({
            "slug": format!("notice-{number}"), "name": "Drummer wanted", "kind": "looking_for"
        });
        mirren.post("/api/v1/communities", notice).await.ok();
    }
    let mut sent = BTreeSet::new();
    for sender in 0..6 {
        let mut sender_browser = platform.browser();
        sender_browser.sign_up(&format!("sender-{sender}")).await;
        for number in 0..10 {
            let message = format!("Reply {sender} to {number}");
            let path = format!("/api/v1/communities/notice-{number}/replies");
            let reply = json!({ "message": message });
            sender_browser.post(&path, reply).await.ok();
            sent.insert(message);
        }
    }

    let guild = json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" });
    mirren.post("/api/v1/communities", guild).await.ok();
    let claim = json!({ "galaxy_id": "lowlight" });
    let guild = "/api/v1/communities/the-long-table";
    mirren.post(&format!("{guild}/chapters"), claim).await.ok();
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("lowlight"),
            Some(json!({ "origin_guild_id": "77", "members": 38 })),
        )
        .await
        .ok();
    for number in 0..2 {
        let story = json!({ "galaxy_id": "lowlight", "headline": format!("Story {number}") });
        mirren.post(&format!("{guild}/stories"), story).await.ok();
    }
    let hour = 60 * 60;
    let starts = [START + hour, START + 48 * hour];
    for starts_at in starts {
        let when = json!({ "starts_at_unix": starts_at, "ends_at_unix": starts_at + hour });
        let events = "/api/v1/spaces/cantina/events";
        mirren.post(events, when).await.ok();
    }

    let export: Value = mirren.get("/api/v1/me/export").await.ok().json();
    let held = |list: &str, field: &str| -> Vec<Value> {
        let items = export["directory"][list].as_array().unwrap();
        items.iter().map(|item| item[field].clone()).collect()
    };
    let messages: Vec<Value> = held("inbox", "message");
    assert_eq!(messages.len(), 60);
    let messages: BTreeSet<String> = messages
        .iter()
        .map(|message| message.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(messages, sent);
    assert_eq!(held("stories", "headline"), ["Story 1", "Story 0"]);
    assert_eq!(held("events", "starts_at_unix"), starts);
    assert_eq!(held("listings", "slug").len(), 11);
    // The page itself still shows the newest 50.
    let page: Vec<Value> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(page.len(), 50);
}
