//! Linking characters on a galaxy's website, against a real one over HTTP. What a link does to
//! characters and accounts is in `ownership.rs`.

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use reqwest::Url;
use serde_json::json;
use sg_mock_origin::{Endpoint, Fault, TOKEN_PATH};
use sg_platform::config::GalaxyStatus;
use sg_platform::store::SqliteStore;
use support::{consent, refusal, Browser, Galaxies, TestPlatform, DANCER, OTHER, SHADE, VOS};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use tokio::task::JoinHandle;

const LOWLIGHT: &str = "/api/v1/me/links/lowlight";

/// Everything this process has logged.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn log() -> &'static Log {
    static LOG: OnceLock<Log> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Log::default();
        let writer = log.clone();
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .init();
        log
    })
}

async fn world() -> (Galaxies, TestPlatform, Browser) {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    (galaxies, platform, browser)
}

#[tokio::test]
async fn a_player_links_the_characters_they_tick_and_each_starts_hidden() {
    let (_galaxies, platform, mut browser) = world().await;
    browser.publish().await;
    let ends_at = browser.link("lowlight", "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, "/passport");
    let passport = browser.passport().await;
    assert_eq!(passport.links.len(), 1);
    assert_eq!(passport.links[0].galaxy_id, "lowlight");
    let [vos] = &passport.characters[..] else {
        panic!("{:?}", passport.characters)
    };
    assert_eq!(vos.character.name, "Mirren Vos");
    assert_eq!(vos.character.title, "Master Musician");
    assert_eq!(vos.history[0].title, "Master Musician");
    assert!(!vos.public);
    assert!(passport.as_others_see_it.characters.is_empty());
    assert!(passport.as_others_see_it.history.is_empty());

    browser.link("tidewater", "tide-mirren", &[DANCER]).await;
    let passport = browser.passport().await;
    assert_eq!(passport.characters.len(), 2);
    assert!(passport
        .characters
        .iter()
        .all(|character| !character.public));

    // One switch turns on one character.
    browser.show("Mirren", true).await;
    let public = platform.browser().get("/api/v1/passports/mirren").await;
    assert!(public.body.contains("Dancer"));
    assert!(!public.body.contains("Vos"));
    browser.show("Mirren", false).await;
    let public = platform.browser().get("/api/v1/passports/mirren").await;
    assert!(!public.body.contains("Dancer"));
}

#[tokio::test]
async fn neither_side_learns_or_logs_more_than_it_must() {
    let log = log();
    let (galaxies, _platform, mut browser) = world().await;
    let mut other = browser.clone();
    other.sign_up("unmistakable-handle").await;
    let authorize_url = other.start_link("lowlight").await;
    let callback = consent(&authorize_url, "station-mirren", &[VOS], "allow").await;
    assert_eq!(other.follow(&callback).await, "/passport");
    let shell_id = other.shell_id("Mirren Vos").await;

    let query = |url: &str, name: &str| {
        let url = Url::parse("http://x").unwrap().join(url).unwrap();
        let mut pairs = url.query_pairs();
        pairs.find(|(key, _)| key == name).unwrap().1.into_owned()
    };
    let session = other.cookies["sg_session"].clone();
    let recorded = galaxies.lowlight.requests();
    for req in &recorded {
        assert!(
            !req.headers.contains_key(reqwest::header::COOKIE),
            "the galaxy received a Cookie header on {}",
            req.uri
        );
        for private in ["unmistakable-handle", &session, &shell_id] {
            assert!(!req.uri.contains(private), "the galaxy saw {private}");
            assert!(!req.body.contains(private), "the galaxy saw {private}");
            for value in req.headers.values() {
                assert!(
                    !value.to_str().unwrap_or("").contains(private),
                    "the galaxy saw {private}"
                );
            }
        }
    }
    let parameters: Vec<String> = Url::parse(&authorize_url)
        .unwrap()
        .query_pairs()
        .map(|(name, _)| name.into_owned())
        .collect();
    let expected = [
        "response_type",
        "client_id",
        "redirect_uri",
        "scope",
        "state",
        "code_challenge",
        "code_challenge_method",
    ];
    assert_eq!(parameters, expected);

    // Verify MockOrigin cryptographically validated the matching PKCE verifier and bearer token.
    let authorize_challenge = query(&authorize_url, "code_challenge");
    let exchanges = galaxies.lowlight.verified_pkce_exchanges();
    assert_eq!(exchanges.len(), 1);
    assert_eq!(exchanges[0].code_challenge, authorize_challenge);
    assert!((43..=128).contains(&exchanges[0].verifier_len));

    let bearer_auths = galaxies.lowlight.verified_bearer_auths();
    assert_eq!(bearer_auths.len(), 1);
    assert_eq!(
        bearer_auths[0].access_token_sha256,
        exchanges[0].access_token_sha256
    );

    // Recorded requests must still redact the PKCE verifier, code, and bearer token.
    let token_request = recorded
        .iter()
        .find(|request| request.uri == "/oauth/token")
        .unwrap();
    assert_eq!(
        query(&format!("/?{}", token_request.body), "code_verifier"),
        "[redacted]"
    );
    assert_eq!(
        query(&format!("/?{}", token_request.body), "code"),
        "[redacted]"
    );
    let characters_request = recorded.last().unwrap();
    assert_eq!(
        characters_request.headers["authorization"]
            .to_str()
            .unwrap(),
        "Bearer [redacted]"
    );

    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("/link/{galaxy_id}/callback"), "{logged}");
    let own_lines: String = logged
        .lines()
        .filter(|line| line.contains("sg_platform"))
        .collect();
    assert!(!own_lines.is_empty());
    for secret in [
        "unmistakable-handle",
        "station-mirren",
        VOS,
        &session,
        &shell_id,
        &query(&callback, "code"),
        &query(&callback, "state"),
    ] {
        assert!(!own_lines.contains(secret), "{secret} was logged");
    }
    assert_eq!(
        galaxies.lowlight.find_verified_secret(&own_lines),
        None,
        "verified PKCE verifier or bearer token was logged"
    );
    // The other browser of this test is somebody else.
    assert!(browser.passport().await.characters.is_empty());
}

/// Links as Mirren and expects `failure`, with nothing stored.
async fn fails(browser: &mut Browser, callback: &str, failure: &str) {
    let ends_at = browser.follow(callback).await;
    assert_eq!(ends_at, format!("/passport?link={failure}"));
    let passport = browser.passport().await;
    assert!(passport.links.is_empty(), "{failure}");
    assert!(passport.characters.is_empty(), "{failure}");
}

#[tokio::test]
async fn a_denied_unknown_or_late_answer_links_nothing() {
    let (galaxies, platform, mut browser) = world().await;
    let url = browser.start_link("lowlight").await;
    let denied = consent(&url, "station-mirren", &[VOS], "deny").await;
    fails(&mut browser, &denied, "denied").await;
    // A spent attempt stays spent, even with a good code.
    let state = denied.split("state=").nth(1).unwrap();
    let forged = format!("/link/lowlight/callback?code=good&state={state}");
    fails(&mut browser, &forged, "expired").await;

    fails(
        &mut browser,
        "/link/lowlight/callback?code=x&state=made-up",
        "expired",
    )
    .await;
    fails(&mut browser, "/link/lowlight/callback", "expired").await;
    fails(
        &mut browser,
        "/link/nowhere/callback?code=x&state=y",
        "expired",
    )
    .await;

    let url = browser.start_link("lowlight").await;
    let late = consent(&url, "station-mirren", &[VOS], "allow").await;
    platform.advance(10 * 60);
    fails(&mut browser, &late, "expired").await;

    // A later start replaces the earlier one.
    let first = browser.start_link("lowlight").await;
    browser.start_link("lowlight").await;
    let callback = consent(&first, "station-mirren", &[VOS], "allow").await;
    fails(&mut browser, &callback, "expired").await;

    // A code is never taken to another galaxy than the one that gave it.
    let url = browser.start_link("lowlight").await;
    let callback = consent(&url, "station-mirren", &[VOS], "allow").await;
    let elsewhere = callback.replace("/lowlight/", "/tidewater/");
    fails(&mut browser, &elsewhere, "expired").await;
    assert!(galaxies.tidewater.requests().is_empty());

    let error = {
        let url = Url::parse(&browser.start_link("lowlight").await).unwrap();
        let state = url
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1;
        format!("/link/lowlight/callback?error=server_error&state={state}")
    };
    fails(&mut browser, &error, "galaxy_refused").await;
}

#[tokio::test]
async fn a_used_callback_does_not_work_again() {
    let (_galaxies, _platform, mut browser) = world().await;
    let url = browser.start_link("lowlight").await;
    let callback = consent(&url, "station-mirren", &[VOS], "allow").await;
    assert_eq!(browser.follow(&callback).await, "/passport");
    browser.delete(LOWLIGHT).await.ok();
    fails(&mut browser, &callback, "expired").await;
}

#[tokio::test]
async fn a_callback_counts_only_in_the_session_that_asked_for_it() {
    let (_galaxies, platform, mut browser) = world().await;
    let mut attacker = platform.browser();
    attacker.sign_up("attacker").await;

    // The attacker's game account must not end up on Mirren's Passport.
    let url = attacker.start_link("lowlight").await;
    let callback = consent(&url, "station-other", &[OTHER], "allow").await;
    fails(&mut browser, &callback, "other_session").await;
    fails(&mut attacker, &callback, "expired").await;

    // Nor in another session of the same account, which may be on another machine.
    let url = attacker.start_link("lowlight").await;
    let callback = consent(&url, "station-other", &[OTHER], "allow").await;
    let mut second = platform.browser();
    second.sign_in("attacker").await;
    fails(&mut second, &callback, "other_session").await;

    let url = browser.start_link("lowlight").await;
    let callback = consent(&url, "station-mirren", &[VOS], "allow").await;
    let ends_at = platform.browser().follow(&callback).await;
    assert_eq!(ends_at, "/passport?link=not_signed_in");
    fails(&mut browser, &callback, "expired").await;
}

#[tokio::test]
async fn a_galaxy_that_fails_or_misleads_links_nothing() {
    let (galaxies, _platform, mut browser) = world().await;
    // Gives the mock a used code to repeat.
    browser.link("lowlight", "station-mirren", &[VOS]).await;
    browser.delete(LOWLIGHT).await.ok();

    for (fault, failure) in [
        (Fault::Stall(Endpoint::Token), "galaxy_unavailable"),
        (Fault::Stall(Endpoint::Characters), "galaxy_unavailable"),
        (Fault::Redirect(Endpoint::Token), "galaxy_unavailable"),
        (Fault::Redirect(Endpoint::Characters), "galaxy_unavailable"),
        (Fault::RepeatCode, "galaxy_refused"),
        (Fault::Flood, "invalid_answer"),
    ] {
        galaxies.lowlight.set_fault(Some(fault));
        let url = browser.start_link("lowlight").await;
        let callback = consent(&url, "station-mirren", &[VOS], "allow").await;
        fails(&mut browser, &callback, failure).await;
    }
    galaxies.lowlight.set_fault(None);
    let requests = galaxies.lowlight.requests();
    assert!(requests.iter().all(|request| request.uri != "/elsewhere"));

    // One wrong shell spoils the whole answer.
    galaxies.lowlight.update(|galaxy| {
        galaxy.players[0].characters[1].shell.origin_galaxy_id = "tidewater".into();
    });
    let url = browser.start_link("lowlight").await;
    let callback = consent(&url, "station-mirren", &[VOS, SHADE], "allow").await;
    fails(&mut browser, &callback, "invalid_answer").await;

    galaxies.lowlight.update(|galaxy| {
        galaxy.players[0].characters[1].shell.canonical_character_id = String::new();
        galaxy.players[0].characters[1].shell.origin_galaxy_id = "lowlight".into();
    });
    let url = browser.start_link("lowlight").await;
    let callback = consent(&url, "station-mirren", &[VOS, ""], "allow").await;
    fails(&mut browser, &callback, "invalid_answer").await;
}

#[tokio::test]
async fn the_code_is_worth_nothing_without_the_verifier() {
    let (galaxies, _platform, mut browser) = world().await;
    // Somebody swaps the challenge on its way to the galaxy for their own.
    let url = Url::parse(&browser.start_link("lowlight").await).unwrap();
    let mut tampered = url.clone();
    tampered.query_pairs_mut().clear();
    for (name, value) in url.query_pairs() {
        let value = if name == "code_challenge" {
            "A".repeat(43)
        } else {
            value.into_owned()
        };
        tampered.query_pairs_mut().append_pair(&name, &value);
    }
    let callback = consent(tampered.as_str(), "station-mirren", &[VOS], "allow").await;
    fails(&mut browser, &callback, "galaxy_refused").await;
    let requests = galaxies.lowlight.requests();
    let asked = |path: &str| requests.iter().any(|request| request.uri == path);
    assert!(asked("/oauth/token"));
    assert!(!asked("/sg/v1/me/characters"));
}

#[tokio::test]
async fn a_refresh_keeps_visibility_and_follows_the_players_ticks() {
    let (galaxies, platform, mut browser) = world().await;
    browser.publish().await;
    browser.link("lowlight", "station-mirren", &[VOS]).await;
    browser.show("Mirren Vos", true).await;
    let before = browser.passport().await;

    galaxies.lowlight.update(|galaxy| {
        galaxy.players[0].characters[0].shell.title = "Bandleader".into();
    });
    platform.advance(60);
    browser
        .link("lowlight", "station-mirren", &[VOS, SHADE])
        .await;
    let after = browser.passport().await;
    assert_eq!(after.links.len(), 1);
    assert_eq!(
        after.links[0].linked_at_unix,
        before.links[0].linked_at_unix
    );
    assert_eq!(
        after.links[0].refreshed_at_unix,
        before.links[0].refreshed_at_unix + 60
    );
    let [vos, shade] = &after.characters[..] else {
        panic!("{:?}", after.characters)
    };
    assert_eq!(
        vos.character.shell_id,
        before.characters[0].character.shell_id
    );
    assert_eq!(vos.character.title, "Bandleader");
    assert_eq!(vos.history, before.characters[0].history);
    assert!(vos.public);
    assert!(!shade.public);

    // Unticked is unlinked, and comes back as it was.
    browser.link("lowlight", "station-mirren", &[SHADE]).await;
    let without = browser.passport().await;
    assert_eq!(without.characters.len(), 1);
    assert_eq!(without.characters[0].character.name, "Shade");
    assert_eq!(without.unlinked[0].character.name, "Mirren Vos");
    assert!(without.as_others_see_it.characters.is_empty());
    assert!(without.as_others_see_it.history.is_empty());
    browser
        .link("lowlight", "station-mirren", &[VOS, SHADE])
        .await;
    let again = browser.passport().await;
    assert_eq!(again.characters, after.characters);
    assert_eq!(again.as_others_see_it, after.as_others_see_it);
}

#[tokio::test]
async fn only_open_galaxies_with_a_login_can_be_linked() {
    let galaxies = Galaxies::start().await;
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            galaxies.configure(config);
            config.galaxies[0].status = GalaxyStatus::Closed;
        },
        |_| {},
    )
    .await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    for (galaxy_id, expected) in [
        ("lowlight", refusal(409, "galaxy_closed")),
        ("northstar", refusal(409, "galaxy_closed")), // has no login endpoints
        ("nowhere", refusal(404, "unknown_galaxy")),
    ] {
        let body = json!({ "galaxy_id": galaxy_id });
        let answer = browser.post("/api/v1/me/links", body).await;
        assert_eq!(answer.error(), expected, "{galaxy_id}");
    }
}

#[tokio::test]
async fn too_many_characters_change_nothing() {
    let (galaxies, platform, mut browser) = world().await;
    browser.publish().await;
    galaxies.lowlight.update(|galaxy| {
        for number in 0..63 {
            let id = format!("ll-extra-{number}");
            let extra = galaxy.character(&id, &format!("Extra {number}"), "");
            galaxy.players[0].characters.push(extra);
        }
    });
    let extras: Vec<String> = (0..63).map(|number| format!("ll-extra-{number}")).collect();
    let mut ticked = vec![VOS, SHADE];
    browser.link("lowlight", "station-mirren", &ticked).await;
    browser.show("Mirren Vos", true).await;
    let before = browser.passport().await;
    platform.advance(60);

    // With both of them and all the others, there are 65.
    ticked.extend(extras.iter().map(String::as_str));
    let ends_at = browser.link("lowlight", "station-mirren", &ticked).await;
    assert_eq!(ends_at, "/passport?link=too_many_characters");
    assert_eq!(browser.passport().await, before);

    ticked.pop();
    let ends_at = browser.link("lowlight", "station-mirren", &ticked).await;
    assert_eq!(ends_at, "/passport");
    let after = browser.passport().await;
    assert_eq!(after.characters.len(), 64);
    assert_eq!(after.as_others_see_it, before.as_others_see_it);
}

/// Stands between the Platform and Lowlight's token endpoint, and lets one request through for
/// each permit of `open`.
#[derive(Default)]
struct Gate {
    arrived: Notify,
    open: Notify,
}

impl Gate {
    /// Starts the gate and returns its address.
    async fn before(self: Arc<Self>, endpoint: String) -> String {
        let forward = move |body: String| async move {
            self.arrived.notify_one();
            self.open.notified().await;
            let answer = reqwest::Client::new()
                .post(endpoint)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body)
                .send()
                .await
                .unwrap();
            let status = answer.status();
            let json = [("content-type", "application/json")];
            (status, json, answer.text().await.unwrap())
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let router = axum::Router::new().route("/token", axum::routing::post(forward));
        tokio::spawn(async { axum::serve(listener, router).await.unwrap() });
        url
    }
}

/// Mirren's browser is back from the galaxy and its answer takes long. The clock stands still.
#[tokio::test]
async fn a_slow_answer_does_not_undo_what_was_proved_meanwhile() {
    let galaxies = Galaxies::start().await;
    let gate = Arc::new(Gate::default());
    let token_endpoint = galaxies.lowlight.endpoint(TOKEN_PATH);
    let token_endpoint = gate.clone().before(token_endpoint).await;
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            galaxies.configure(config);
            config.galaxies[0].oauth.as_mut().unwrap().token_endpoint = token_endpoint;
        },
        |_| {},
    )
    .await;
    galaxies.admit(&platform);
    let [mut mirren, mut sorrel] = [platform.browser(), platform.browser()];
    mirren.sign_up("mirren").await;
    sorrel.sign_up("sorrel").await;
    let claim = async |player: &mut Browser, name: &str| {
        let code = player.link_code(None).await;
        let headers = platform.adapter_headers("lowlight");
        let claim = json!({ "code": code, "canonical_character_id": VOS, "display_name": name });
        let mut game = platform.browser();
        let path = "/api/v1/origin/link-claim";
        let claimed = game.send_with(reqwest::Method::POST, path, headers, Some(claim));
        claimed.await.ok();
    };
    let names = async |player: &mut Browser| -> Vec<String> {
        let characters = player.passport().await.characters.into_iter();
        characters.map(|own| own.character.name).collect()
    };
    let slow_answer = async |player: &mut Browser, ticked: &[&str]| {
        let url = player.start_link("lowlight").await;
        let callback = consent(&url, "station-mirren", ticked, "allow").await;
        let mut tab = player.clone();
        let answer = tokio::spawn(async move { tab.follow(&callback).await });
        gate.arrived.notified().await;
        answer
    };

    let answer = slow_answer(&mut mirren, &[VOS, SHADE]).await;
    claim(&mut sorrel, "Vos in the game").await;
    gate.open.notify_one();
    assert_eq!(answer.await.unwrap(), "/passport");
    assert_eq!(names(&mut sorrel).await, ["Vos in the game"]);
    assert_eq!(names(&mut mirren).await, ["Shade"], "nobody else proved it");

    // The same for older news about one's own character.
    let answer = slow_answer(&mut mirren, &[VOS, SHADE]).await;
    claim(&mut mirren, "Vos of late").await;
    gate.open.notify_one();
    answer.await.unwrap();
    assert_eq!(names(&mut mirren).await, ["Shade", "Vos of late"]);
    assert!(names(&mut sorrel).await.is_empty());

    // The slow answer still told whose it is, so leaving it out later unlinks it.
    let answer = slow_answer(&mut mirren, &[SHADE]).await;
    gate.open.notify_one();
    answer.await.unwrap();
    assert_eq!(names(&mut mirren).await, ["Shade"]);
}

/// Somebody signs in with the galaxy, and unlinks it elsewhere before it answers. One character is
/// linked then, one was unlinked before, and one was never linked.
#[tokio::test]
async fn a_slow_sign_in_brings_back_nothing_of_a_galaxy_that_was_unlinked() {
    let galaxies = Galaxies::start().await;
    let gate = Arc::new(Gate::default());
    let token_endpoint = galaxies.lowlight.endpoint(TOKEN_PATH);
    let token_endpoint = gate.clone().before(token_endpoint).await;
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            galaxies.configure(config);
            let oauth = config.galaxies[0].oauth.as_mut().unwrap();
            oauth.token_endpoint = token_endpoint;
            oauth.sign_in = true;
        },
        |_| {},
    )
    .await;
    galaxies.admit(&platform);
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren.publish().await;
    let start = async |browser: &mut Browser, path: &str, ticked: &[&str]| {
        let method = json!({ "method": "origin", "galaxy_id": "lowlight" });
        let started: serde_json::Value = browser.post(path, method).await.ok().json();
        let url = started["authorize_url"].as_str().unwrap();
        let callback = consent(url, "station-mirren", ticked, "allow").await;
        let mut tab = browser.clone();
        let answer = tokio::spawn(async move { (tab.follow(&callback).await, tab) });
        gate.arrived.notified().await;
        answer
    };
    let attached = start(&mut mirren, "/api/v1/me/sign-in-methods", &[VOS]).await;
    gate.open.notify_one();
    assert_eq!(attached.await.unwrap().0, "/passport?sign_in=attached");
    mirren.link_in_game(&galaxies.lowlight, SHADE).await;
    mirren.show("Mirren Vos", true).await;
    mirren.unlink("Mirren Vos").await;

    let mut elsewhere = platform.browser();
    let everyone = [VOS, SHADE, "extra-1"];
    galaxies.lowlight.update(|galaxy| {
        let extra = galaxy.character("extra-1", "Extra", "");
        let player = galaxy.players.iter_mut();
        let mut player = player.filter(|player| player.name == "station-mirren");
        player.next().unwrap().characters.push(extra);
    });
    let answer = start(&mut elsewhere, "/api/v1/sign-in", &everyone).await;
    mirren.delete(LOWLIGHT).await.ok();
    gate.open.notify_one();
    let (ends_at, mut elsewhere) = answer.await.unwrap();
    assert_eq!(ends_at, "/passport", "the sign-in itself is fine");
    assert!(elsewhere.passport().await.characters.is_empty());
    let public = platform.browser().get("/api/v1/passports/mirren").await;
    assert!(!public.ok().body.contains("Vos"));

    // One that begins later counts.
    let answer = start(&mut elsewhere, "/api/v1/sign-in", &everyone).await;
    gate.open.notify_one();
    answer.await.unwrap();
    assert_eq!(elsewhere.passport().await.characters.len(), 3);
}

#[tokio::test]
async fn an_answer_that_comes_after_an_unlink_or_a_sign_out_links_nothing() {
    let galaxies = Galaxies::start().await;
    let gate = Arc::new(Gate::default());
    let token_endpoint = galaxies.lowlight.endpoint(TOKEN_PATH);
    let token_endpoint = gate.clone().before(token_endpoint).await;
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            galaxies.configure(config);
            config.galaxies[0].oauth.as_mut().unwrap().token_endpoint = token_endpoint;
        },
        |_| {},
    )
    .await;
    galaxies.admit(&platform);
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    let link = async |browser: &mut Browser| {
        gate.open.notify_one();
        let ends_at = browser.link("lowlight", "station-mirren", &[VOS]).await;
        gate.arrived.notified().await;
        assert_eq!(ends_at, "/passport");
    };
    /// Starts a refresh and returns once the galaxy has been asked.
    async fn stall(browser: &mut Browser, gate: &Gate) -> JoinHandle<String> {
        let url = browser.start_link("lowlight").await;
        let callback = consent(&url, "station-mirren", &[VOS], "allow").await;
        let mut other_tab = browser.clone();
        let refresh = tokio::spawn(async move { other_tab.follow(&callback).await });
        gate.arrived.notified().await;
        refresh
    }

    link(&mut browser).await;
    let refresh = stall(&mut browser, &gate).await;
    browser.delete(LOWLIGHT).await.ok();
    gate.open.notify_one();
    assert_eq!(refresh.await.unwrap(), "/passport?link=superseded");
    let passport = browser.passport().await;
    assert!(passport.links.is_empty() && passport.characters.is_empty());

    // A link that is started after the unlink counts, and so does one after that.
    link(&mut browser).await;
    link(&mut browser).await;
    let before = browser.passport().await;
    platform.advance(60);
    let refresh = stall(&mut browser, &gate).await;
    browser.delete("/api/v1/session").await.ok();
    gate.open.notify_one();
    assert_eq!(refresh.await.unwrap(), "/passport?link=not_signed_in");
    browser.sign_in("mirren").await;
    assert_eq!(browser.passport().await, before);
}
