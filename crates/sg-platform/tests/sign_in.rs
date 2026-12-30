//! Signing in from any direction, and attaching and removing methods.

mod support;

use std::time::Duration;

use reqwest::{redirect, StatusCode};
use serde_json::{json, Value};
use sg_mock_origin::provider::{MockProvider, ProviderSetup, IDENTITY_PATH};
use sg_mock_origin::{AUTHORIZE_PATH, TOKEN_PATH};
use sg_platform::config::{Config, GalaxyStatus, SignInConfig};
use sg_platform::store::SqliteStore;
use support::{consent, refusal, Answer, Browser, Galaxies, TestPlatform, SHADE, VOS};

const START: &str = "/api/v1/sign-in";
const FINISH: &str = "/api/v1/sign-in/finish";
const METHODS: &str = "/api/v1/me/sign-in-methods";
const LATE: &str = "/passport?sign_in=sign_in_expired";

/// Two galaxies, Discord and Google, and a Platform that knows all of them.
struct World {
    galaxies: Galaxies,
    discord: MockProvider,
    google: MockProvider,
    platform: TestPlatform,
}

async fn world() -> World {
    world_with(SqliteStore::in_memory().unwrap(), |_| {}).await
}

async fn world_with(store: SqliteStore, change: impl FnOnce(&mut Config)) -> World {
    let galaxies = Galaxies::start().await;
    let provider = |name: &str| {
        ProviderSetup::new(name)
            .with_account("1001", "Mirren.Vos")
            .with_account("1002", "sorrel")
    };
    let discord = MockProvider::start(provider("Discord")).await.unwrap();
    let google = MockProvider::start(provider("Google")).await.unwrap();
    let platform = TestPlatform::start_with(
        store,
        |config| {
            galaxies.configure(config);
            for (id, provider) in [("discord", &discord), ("google", &google)] {
                config.sign_in.push(SignInConfig {
                    id: id.into(),
                    client_id: "shared-galaxies".into(),
                    authorization_endpoint: Some(provider.endpoint(AUTHORIZE_PATH)),
                    token_endpoint: Some(provider.endpoint(TOKEN_PATH)),
                    identity_endpoint: Some(provider.endpoint(IDENTITY_PATH)),
                    ..Default::default()
                });
            }
            change(config);
        },
        |app| {
            app.secrets
                .set_client_secret("discord", "for the test only");
            app.origins = sg_platform::oauth::OriginClient::new(Duration::from_millis(500));
        },
    )
    .await;
    galaxies.admit(&platform);
    discord.update(|setup| setup.client_secret = Some("for the test only".into()));
    for (id, provider) in [("discord", &discord), ("google", &google)] {
        let back = format!("{}/sign-in/{id}/callback", platform.public_url);
        provider.update(|setup| setup.redirect_uris.push(back));
    }
    World {
        galaxies,
        discord,
        google,
        platform,
    }
}

/// Starts with a provider and returns its address.
async fn start(browser: &mut Browser, path: &str, method: Value) -> String {
    let started: Value = browser.post(path, method).await.ok().json();
    assert_eq!(started["next"], "redirect");
    started["authorize_url"].as_str().unwrap().to_owned()
}

/// Says who one is at a mock provider and returns the address it leads back to.
async fn approve(authorize_url: &str, account: &str) -> String {
    let http = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let page = http.get(authorize_url).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let page = page.text().await.unwrap();
    let (_, request) = page.split_once("name=\"request\" value=\"").unwrap();
    let request = request.split_once('"').unwrap().0;
    let action = authorize_url.split('?').next().unwrap();
    let form = [("request", request), ("account", account)];
    let answer = http.post(action).form(&form).send().await.unwrap();
    let back = answer.headers()["location"].to_str().unwrap();
    let back = reqwest::Url::parse(back).unwrap();
    format!("{}?{}", back.path(), back.query().unwrap())
}

/// The whole way with a provider. Returns where the player ends up.
async fn with_provider(browser: &mut Browser, path: &str, id: &str, account: &str) -> String {
    let method = json!({ "method": "external", "provider_id": id });
    let url = start(browser, path, method).await;
    let back = approve(&url, account).await;
    browser.follow(&back).await
}

/// The whole way with an Origin Galaxy.
async fn with_galaxy(browser: &mut Browser, path: &str, player: &str, ticked: &[&str]) -> String {
    let method = json!({ "method": "origin", "galaxy_id": "lowlight" });
    let url = start(browser, path, method).await;
    let back = consent(&url, player, ticked, "allow").await;
    browser.follow(&back).await
}

async fn create(browser: &mut Browser, handle: &str) -> Answer {
    browser.choose_handle(handle).await
}

async fn handle(browser: &mut Browser) -> String {
    browser.passport().await.as_others_see_it.handle
}

async fn methods(browser: &mut Browser) -> Vec<Value> {
    browser.get(METHODS).await.ok().json()
}

/// Removes the method of this provider.
async fn detach(browser: &mut Browser, provider: &str) -> Answer {
    let methods = methods(browser).await;
    let method = methods.iter().find(|own| own["provider"] == provider);
    let id = method.unwrap()["identity_id"].as_str().unwrap();
    browser.delete(&format!("{METHODS}/{id}")).await
}

// -------------------------------------------------------------------- Email

#[tokio::test]
async fn a_code_by_mail_works_once_where_it_was_asked_for() {
    let platform = TestPlatform::start().await;
    platform.browser().sign_up("mirren").await;
    let late = refusal(400, "sign_in_expired");

    let mut browser = platform.browser();
    let code = browser.ask_for_mail(START, "mirren").await;
    // Whoever reads the mail, or talks the player out of the code, is in another browser.
    let mut thief = platform.browser();
    assert_eq!(thief.finish_email(&code).await.error(), late);
    thief.ask_for_mail(START, "thief").await;
    assert_eq!(thief.finish_email(&code).await.error(), late);

    let typed = code.to_lowercase().replace('-', " ");
    let cookies = browser.cookies.clone();
    browser.finish_email(&typed).await.ok();
    assert_eq!(handle(&mut browser).await, "mirren");
    let mut again = platform.browser();
    again.cookies = cookies;
    assert_eq!(again.finish_email(&code).await.error(), late);

    let code = again.ask_for_mail(START, "mirren").await;
    platform.advance(10 * 60);
    assert_eq!(again.finish_email(&code).await.error(), late);
}

#[tokio::test]
async fn a_code_cannot_be_guessed_or_sent_without_end() {
    let platform = TestPlatform::start().await;
    platform.browser().sign_up("mirren").await;
    let mut guesser = platform.browser();
    let code = guesser.ask_for_mail(START, "mirren").await;
    for guess in [
        "AAAA-AAAA",
        "BBBB-BBBB",
        "CCCC-CCCC",
        "DDDD-DDDD",
        "EEEE-EEEE",
    ] {
        assert_ne!(guess, code);
        let answer = guesser.finish_email(guess).await;
        assert_eq!(answer.error(), refusal(400, "sign_in_expired"));
    }
    let answer = guesser.finish_email(&code).await;
    assert_eq!(answer.error(), refusal(400, "sign_in_expired"));

    // Two were sent so far. Case makes no other mailbox.
    for _ in 0..3 {
        platform.browser().ask_for_mail(START, "mirren").await;
    }
    let start = json!({ "method": "email", "address": "Mirren@Example.org" });
    let answer = platform.browser().post(START, start).await;
    assert_eq!(answer.error(), refusal(429, "too_many_attempts"));
    platform.browser().ask_for_mail(START, "sorrel").await;
    for wrong in ["", "mirren", "a@b.example\nBcc: c@d.example"] {
        let start = json!({ "method": "email", "address": wrong });
        let answer = platform.browser().post(START, start).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"));
    }
}

#[tokio::test]
async fn starting_does_not_say_who_has_an_account() {
    let platform = TestPlatform::start().await;
    platform.browser().sign_up("mirren").await;
    let mut answers = Vec::new();
    for name in ["mirren", "nobody"] {
        let start = json!({ "method": "email", "address": format!("{name}@example.org") });
        let answer = platform.browser().post(START, start).await.ok();
        answers.push(answer.body);
    }
    assert_eq!(answers[0], answers[1]);
}

// ------------------------------------------------------- Discord and Google

#[tokio::test]
async fn an_external_provider_makes_an_account_and_signs_in_to_it() {
    let world = world().await;
    let mut browser = world.platform.browser();
    let offered: Value = browser.get(START).await.ok().json();
    let expected = json!([
        { "id": "discord", "name": "Discord" }, { "id": "google", "name": "Google" }
    ]);
    assert_eq!(offered["providers"], expected);
    assert_eq!(offered["email"], true);

    for (id, provider, name) in [
        ("discord", "Discord", "mirren"),
        ("google", "Google", "other"),
    ] {
        let mut browser = world.platform.browser();
        let ends_at = with_provider(&mut browser, START, id, "1001").await;
        assert_eq!(ends_at, "/passport?sign_in=new");
        let held: Value = browser.get("/api/v1/sign-in/held").await.ok().json();
        assert_eq!(held["provider"], provider);
        // Google knows an address, which is no name to go by in public.
        let suggested = if id == "discord" { "mirren-vos" } else { "" };
        assert_eq!(held["suggested_handle"], suggested);
        create(&mut browser, name).await.ok();
        assert!(!browser.cookies.contains_key("sg_sign_in"));

        let mut elsewhere = world.platform.browser();
        let ends_at = with_provider(&mut elsewhere, START, id, "1001").await;
        assert_eq!(ends_at, "/passport");
        assert_eq!(handle(&mut elsewhere).await, name);
    }

    // They know the player by an ID that stays, and the name follows.
    world.discord.update(|setup| {
        setup.accounts[0].name = "renamed".into();
        setup.accounts[1].name = "Mirren.Vos".into();
    });
    with_provider(&mut browser, START, "discord", "1001").await;
    assert_eq!(handle(&mut browser).await, "mirren");
    assert_eq!(methods(&mut browser).await[0]["label"], "renamed");
    let mut impostor = world.platform.browser();
    let ends_at = with_provider(&mut impostor, START, "discord", "1002").await;
    assert_eq!(ends_at, "/passport?sign_in=new");
}

#[tokio::test]
async fn a_callback_counts_once_in_the_browser_that_started() {
    let world = world().await;
    let mut attacker = world.platform.browser();
    let mut victim = world.platform.browser();
    let discord = || json!({ "method": "external", "provider_id": "discord" });

    // The victim must not end up in the attacker's account.
    let url = start(&mut attacker, START, discord()).await;
    let back = approve(&url, "1002").await;
    assert_eq!(victim.follow(&back).await, LATE);
    start(&mut victim, START, discord()).await;
    assert_eq!(victim.follow(&back).await, LATE);
    let cookies = attacker.cookies.clone();
    assert_eq!(attacker.follow(&back).await, "/passport?sign_in=new");
    let mut again = world.platform.browser();
    again.cookies = cookies;
    assert_eq!(again.follow(&back).await, LATE);

    // A code of one provider never goes to another.
    let url = start(&mut victim, START, discord()).await;
    let back = approve(&url, "1001").await;
    let elsewhere = back.replace("/discord/", "/google/");
    assert_eq!(victim.follow(&elsewhere).await, LATE);

    let url = start(&mut victim, START, discord()).await;
    let back = approve(&url, "nobody").await;
    let ends_at = victim.follow(&back).await;
    assert_eq!(ends_at, "/passport?sign_in=denied");

    let url = start(&mut victim, START, discord()).await;
    let back = approve(&url, "1001").await;
    world.platform.advance(10 * 60);
    assert_eq!(victim.follow(&back).await, LATE);
    assert_eq!(victim.follow("/sign-in/discord/callback").await, LATE);
    victim.get("/api/v1/me/passport").await.error();
}

#[tokio::test]
async fn a_provider_that_refuses_or_is_unknown_signs_nobody_in() {
    let world = world().await;
    let mut browser = world.platform.browser();
    let unknown = json!({ "method": "external", "provider_id": "nowhere" });
    let answer = browser.post(START, unknown).await;
    assert_eq!(answer.error(), refusal(409, "method_unavailable"));

    let discord = json!({ "method": "external", "provider_id": "discord" });
    let url = start(&mut browser, START, discord.clone()).await;
    let back = approve(&url, "1001").await;
    let change = |secret: &str| {
        let secret = secret.to_owned();
        world
            .discord
            .update(|setup| setup.client_secret = Some(secret));
    };
    change("another");
    let ends_at = browser.follow(&back).await;
    assert_eq!(ends_at, "/passport?sign_in=refused");

    change("for the test only");
    let url = start(&mut browser, START, discord).await;
    let back = approve(&url, "1001").await;
    world.discord.stop().await;
    let ends_at = browser.follow(&back).await;
    assert_eq!(ends_at, "/passport?sign_in=no_answer");
}

// ----------------------------------------------------------- Origin Galaxies

#[tokio::test]
async fn signing_in_with_a_galaxy_brings_the_ticked_characters_along() {
    let world = world().await;
    let mut browser = world.platform.browser();
    let ends_at = with_galaxy(&mut browser, START, "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, "/passport?sign_in=new");
    let held: Value = browser.get("/api/v1/sign-in/held").await.ok().json();
    assert_eq!(held["provider"], "Lowlight");
    assert_eq!(held["characters"], json!(["Mirren Vos"]));
    assert_eq!(held["suggested_handle"], "mirren-vos");
    assert_eq!(held["label"], "", "the game account stays in the game");
    create(&mut browser, "mirren").await.ok();
    let own = browser.passport().await;
    assert_eq!(own.characters.len(), 1);
    assert!(!own.characters[0].public);
    assert_eq!(own.characters[0].history.len(), 1);

    // A later sign-in adds what is ticked and takes nothing away.
    let mut elsewhere = world.platform.browser();
    let ends_at = with_galaxy(&mut elsewhere, START, "station-mirren", &[SHADE]).await;
    assert_eq!(ends_at, "/passport");
    let own = elsewhere.passport().await;
    assert_eq!(own.as_others_see_it.handle, "mirren");
    assert_eq!(own.characters.len(), 2);
    let ends_at = with_galaxy(&mut elsewhere, START, "station-mirren", &[]).await;
    assert_eq!(ends_at, "/passport");
    assert_eq!(elsewhere.passport().await.characters.len(), 2);

    // Without a character, somebody can still sign up.
    let mut other = world.platform.browser();
    with_galaxy(&mut other, START, "station-other", &[]).await;
    create(&mut other, "sorrel").await.ok();
    assert!(other.passport().await.characters.is_empty());
}

#[tokio::test]
async fn linking_characters_lets_a_galaxy_sign_nobody_in() {
    let world = world().await;
    let mut mirren = world.platform.browser();
    mirren.sign_up("mirren").await;
    let link = mirren.link("lowlight", "station-mirren", &[VOS]).await;
    assert_eq!(link, "/passport");
    let mut galaxy = world.platform.browser();
    let ends_at = with_galaxy(&mut galaxy, START, "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, "/passport?sign_in=new");
}

#[tokio::test]
async fn nobody_is_locked_out_when_a_galaxy_goes_away() {
    let dir = support::TempDir::new();
    let path = dir.path("platform.sqlite");
    let world = world_with(SqliteStore::open(&path).unwrap(), |_| {}).await;
    let mut browser = world.platform.browser();
    with_galaxy(&mut browser, START, "station-mirren", &[VOS]).await;
    create(&mut browser, "mirren").await.ok();
    let answer = detach(&mut browser, "Lowlight").await;
    assert_eq!(answer.error(), refusal(409, "last_sign_in_method"));
    let code = browser.ask_for_mail(METHODS, "mirren").await;
    browser.finish_email(&code).await.ok();
    world.platform.stop().await;

    // The galaxy closes for good.
    let platform = TestPlatform::start_with(
        SqliteStore::open(&path).unwrap(),
        |config| {
            world.galaxies.configure(config);
            config.galaxies[0].status = GalaxyStatus::Closed;
        },
        |_| {},
    )
    .await;
    let mut browser = platform.browser();
    let offered: Value = browser.get(START).await.ok().json();
    let expected = json!([{ "id": "tidewater", "name": "Tidewater" }]);
    assert_eq!(offered["galaxies"], expected);
    let method = json!({ "method": "origin", "galaxy_id": "lowlight" });
    let answer = browser.post(START, method).await;
    assert_eq!(answer.error(), refusal(409, "method_unavailable"));

    browser.sign_in("mirren").await;
    let own = methods(&mut browser).await;
    assert_eq!(
        (&own[0]["works"], &own[0]["removable"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(
        (&own[1]["works"], &own[1]["removable"]),
        (&json!(true), &json!(false))
    );
    // What does not work any more is no way in that could be left.
    let answer = detach(&mut browser, "Email").await;
    assert_eq!(answer.error(), refusal(409, "last_sign_in_method"));
    detach(&mut browser, "Lowlight").await.ok();
    browser.show("Mirren Vos", true).await;
    browser.delete("/api/v1/me/links/lowlight").await.ok();
    assert!(browser.passport().await.links.is_empty());
}

/// The way in closes while somebody chooses a handle.
#[tokio::test]
async fn no_account_begins_with_a_method_that_lets_nobody_in() {
    let dir = support::TempDir::new();
    let path = dir.path("platform.sqlite");
    let world = world_with(SqliteStore::open(&path).unwrap(), |_| {}).await;
    let mut player = world.platform.browser();
    let ends_at = with_galaxy(&mut player, START, "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, "/passport?sign_in=new");
    let mut by_mail = world.platform.browser();
    assert_eq!(by_mail.prove_email("sorrel").await, "choose_handle");
    world.platform.stop().await;

    let platform = TestPlatform::start_with(
        SqliteStore::open(&path).unwrap(),
        |config| {
            world.galaxies.configure(config);
            config.galaxies[0].status = GalaxyStatus::Closed;
        },
        |_| {},
    )
    .await;
    for (before, is_let_in) in [(player, false), (by_mail, true)] {
        let mut browser = platform.browser();
        browser.cookies = before.cookies;
        let answer = create(&mut browser, "mirren").await;
        if is_let_in {
            answer.ok();
        } else {
            assert_eq!(answer.error(), refusal(409, "method_unavailable"));
        }
    }
}

/// The operator takes email out of the configuration after the mail has gone.
#[tokio::test]
async fn a_code_from_a_closed_way_in_neither_signs_in_nor_attaches() {
    let dir = support::TempDir::new();
    let path = dir.path("platform.sqlite");
    let platform =
        TestPlatform::start_with(SqliteStore::open(&path).unwrap(), |_| {}, |_| {}).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let mut elsewhere = platform.browser();
    let to_sign_in = elsewhere.ask_for_mail(START, "mirren").await;
    let to_attach = mirren.ask_for_mail(METHODS, "another").await;
    platform.stop().await;

    let store = SqliteStore::open(&path).unwrap();
    let platform = TestPlatform::start_with(store, |_| {}, |app| app.mail = None).await;
    for (before, code) in [(elsewhere, to_sign_in), (mirren, to_attach)] {
        let mut browser = platform.browser();
        browser.cookies = before.cookies;
        let answer = browser.finish_email(&code).await;
        assert_eq!(answer.error(), refusal(409, "method_unavailable"));
    }
}

/// Somebody else proves the character while its first player chooses a handle.
#[tokio::test]
async fn characters_that_wait_for_a_handle_go_to_a_later_proof() {
    let world = world().await;
    let mut mirren = world.platform.browser();
    with_galaxy(&mut mirren, START, "station-mirren", &[VOS, SHADE]).await;
    let mut sorrel = world.platform.browser();
    sorrel.sign_up("sorrel").await;
    sorrel.link_in_game(&world.galaxies.lowlight, VOS).await;
    create(&mut mirren, "mirren").await.ok();
    let own = mirren.passport().await;
    assert_eq!(own.characters.len(), 1);
    assert_eq!(own.characters[0].character.name, "Shade");
    assert_eq!(sorrel.passport().await.characters.len(), 1);
}

/// The later proof was made by an account that is gone by the time the first player goes on.
#[tokio::test]
async fn a_deleted_account_does_not_bring_an_older_proof_back() {
    let world = world().await;
    let mut mirren = world.platform.browser();
    with_galaxy(&mut mirren, START, "station-mirren", &[VOS, SHADE]).await;
    let mut sorrel = world.platform.browser();
    sorrel.sign_up("sorrel").await;
    sorrel.link_in_game(&world.galaxies.lowlight, VOS).await;
    sorrel.delete("/api/v1/me").await.ok();
    create(&mut mirren, "mirren").await.ok();
    let own = mirren.passport().await.characters;
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].character.name, "Shade");
    // A new proof counts at once.
    mirren.link_in_game(&world.galaxies.lowlight, VOS).await;
    assert_eq!(mirren.passport().await.characters.len(), 2);
}

/// Two tabs of one browser: the first still shows the sign-up that the second has replaced.
#[tokio::test]
async fn a_page_finishes_only_the_sign_up_that_it_shows() {
    let world = world().await;
    let mut browser = world.platform.browser();
    assert_eq!(browser.prove_email("mirren").await, "choose_handle");
    let shown: Value = browser.get("/api/v1/sign-in/held").await.ok().json();
    assert_eq!(browser.prove_email("another").await, "choose_handle");
    let new = json!({ "held_id": shown["held_id"], "handle": "mirren" });
    let answer = browser.post("/api/v1/accounts", new).await;
    assert_eq!(answer.error(), refusal(409, "other_sign_up"));
    create(&mut browser, "mirren").await.ok();
    let methods: Value = browser.get(METHODS).await.ok().json();
    assert!(methods.to_string().contains("another@example.org"));
}

#[tokio::test]
async fn a_galaxy_can_link_characters_without_signing_anybody_in() {
    let world = world_with(SqliteStore::in_memory().unwrap(), |config| {
        config.galaxies[0].oauth.as_mut().unwrap().sign_in = false;
    })
    .await;
    let mut browser = world.platform.browser();
    let method = json!({ "method": "origin", "galaxy_id": "lowlight" });
    let answer = browser.post(START, method).await;
    assert_eq!(answer.error(), refusal(409, "method_unavailable"));
    browser.sign_up("mirren").await;
    let ends_at = browser.link("lowlight", "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, "/passport");
    let galaxies: Value = browser.get("/api/v1/galaxies").await.ok().json();
    let ways = |at: usize| {
        let galaxy = &galaxies[at];
        ["link_by_code", "link_by_website", "sign_in"].map(|way| galaxy[way] == true)
    };
    assert_eq!(ways(0), [true, true, false]);
}

#[tokio::test]
async fn an_answer_that_breaks_the_contract_signs_nobody_in() {
    let world = world().await;
    world.galaxies.lowlight.update(|galaxy| {
        galaxy.players[0].characters[1].shell.origin_galaxy_id = "tidewater".into();
    });
    let mut browser = world.platform.browser();
    let ticked = [VOS, SHADE];
    let ends_at = with_galaxy(&mut browser, START, "station-mirren", &ticked).await;
    assert_eq!(ends_at, "/passport?sign_in=invalid_answer");
    let answer = create(&mut browser, "mirren").await;
    assert_eq!(answer.error(), refusal(401, "not_proved"));
}

// ------------------------------------------------------ Attaching, removing

#[tokio::test]
async fn every_attached_method_leads_to_the_same_account() {
    let world = world().await;
    let mut browser = world.platform.browser();
    browser.sign_up("mirren").await;
    let attached = "/passport?sign_in=attached";
    let ends_at = with_provider(&mut browser, METHODS, "discord", "1001").await;
    assert_eq!(ends_at, attached);
    let ends_at = with_provider(&mut browser, METHODS, "google", "1001").await;
    assert_eq!(ends_at, attached);
    let ends_at = with_galaxy(&mut browser, METHODS, "station-mirren", &[VOS]).await;
    assert_eq!(ends_at, attached);
    assert_eq!(browser.passport().await.characters.len(), 1);
    // Once more changes nothing.
    with_provider(&mut browser, METHODS, "discord", "1001").await;
    let own = methods(&mut browser).await;
    let providers: Vec<&Value> = own.iter().map(|own| &own["provider"]).collect();
    assert_eq!(providers, ["Email", "Discord", "Google", "Lowlight"]);

    for id in ["discord", "google"] {
        let mut elsewhere = world.platform.browser();
        with_provider(&mut elsewhere, START, id, "1001").await;
        assert_eq!(handle(&mut elsewhere).await, "mirren");
    }
    let mut elsewhere = world.platform.browser();
    with_galaxy(&mut elsewhere, START, "station-mirren", &[]).await;
    assert_eq!(handle(&mut elsewhere).await, "mirren");

    let export = browser.get("/api/v1/me/export").await.ok();
    let export: Value = export.json();
    assert_eq!(export["sign_in_methods"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn a_method_of_somebody_else_is_refused_without_a_name() {
    let world = world().await;
    let mut mirren = world.platform.browser();
    with_provider(&mut mirren, START, "discord", "1001").await;
    create(&mut mirren, "mirren").await.ok();
    with_galaxy(&mut mirren, METHODS, "station-mirren", &[VOS]).await;

    let mut sorrel = world.platform.browser();
    sorrel.sign_up("sorrel").await;
    let in_use = "/passport?sign_in=method_in_use";
    let ends_at = with_provider(&mut sorrel, METHODS, "discord", "1001").await;
    assert_eq!(ends_at, in_use);
    // The characters that came with the proof do not move either.
    let ticked = [VOS, SHADE];
    let ends_at = with_galaxy(&mut sorrel, METHODS, "station-mirren", &ticked).await;
    assert_eq!(ends_at, in_use);
    assert!(sorrel.passport().await.characters.is_empty());
    assert_eq!(mirren.passport().await.characters.len(), 1);
    let code = mirren.ask_for_mail(METHODS, "sorrel").await;
    let answer = mirren.finish_email(&code).await;
    assert_eq!(answer.error(), refusal(409, "method_in_use"));
    assert!(!answer.body.contains("sorrel"));
    assert_eq!(methods(&mut sorrel).await.len(), 1);

    // Somebody else gets the method while the player chooses a handle.
    let mut late = world.platform.browser();
    with_provider(&mut late, START, "google", "1001").await;
    with_provider(&mut mirren, METHODS, "google", "1001").await;
    let answer = create(&mut late, "late").await;
    assert_eq!(answer.error(), refusal(409, "method_in_use"));
    // The handle is still free.
    late.sign_up("late").await;
}

#[tokio::test]
async fn a_method_is_attached_to_the_session_that_asked() {
    let world = world().await;
    let mut mirren = world.platform.browser();
    mirren.sign_up("mirren").await;
    let google = json!({ "method": "external", "provider_id": "google" });
    let signed_out = "/passport?sign_in=not_signed_in";

    // Whoever signs in in the same browser meanwhile does not get the method.
    let url = start(&mut mirren, METHODS, google.clone()).await;
    let back = approve(&url, "1001").await;
    let sign_in = mirren.cookies["sg_sign_in"].clone();
    mirren.sign_up("sorrel").await;
    mirren.cookies.insert("sg_sign_in".into(), sign_in);
    assert_eq!(mirren.follow(&back).await, signed_out);

    let url = start(&mut mirren, METHODS, google).await;
    let back = approve(&url, "1001").await;
    mirren.delete("/api/v1/session").await.ok();
    assert_eq!(
        mirren.follow(&back).await,
        LATE,
        "it ended with the session"
    );
    let answer = mirren
        .post(METHODS, json!({ "method": "new_passkey" }))
        .await;
    assert_eq!(answer.error(), refusal(401, "not_signed_in"));
}

#[tokio::test]
async fn a_method_can_go_while_another_one_stays() {
    let world = world().await;
    let mut browser = world.platform.browser();
    browser.sign_up("mirren").await;
    assert_eq!(methods(&mut browser).await[0]["removable"], false);
    let answer = detach(&mut browser, "Email").await;
    assert_eq!(answer.error(), refusal(409, "last_sign_in_method"));
    with_provider(&mut browser, METHODS, "discord", "1001").await;
    let own = methods(&mut browser).await;
    assert!(own.iter().all(|own| own["removable"] == true));

    // Somebody else's method is none of one's own.
    let mut other = world.platform.browser();
    other.sign_up("sorrel").await;
    with_provider(&mut other, METHODS, "google", "1002").await;
    let id = own[0]["identity_id"].as_str().unwrap();
    let answer = other.delete(&format!("{METHODS}/{id}")).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));

    // Whoever came in through the method is out with it.
    let mut elsewhere = world.platform.browser();
    elsewhere.sign_in("mirren").await;
    detach(&mut browser, "Email").await.ok();
    let answer = elsewhere.get("/api/v1/me/passport").await;
    assert_eq!(answer.error(), refusal(401, "not_signed_in"));
    assert_eq!(handle(&mut browser).await, "mirren");
    let answer = detach(&mut browser, "Discord").await;
    assert_eq!(answer.error(), refusal(409, "last_sign_in_method"));
    // The mailbox is free again.
    let outcome = world.platform.browser().prove_email("mirren").await;
    assert_eq!(outcome, "choose_handle");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_removals_at_once_leave_a_way_in() {
    let world = world().await;
    let mut browser = world.platform.browser();
    browser.sign_up("mirren").await;
    for round in 0..8 {
        if round > 0 {
            let missing = methods(&mut browser).await[0]["provider"] == "Discord";
            if missing {
                let code = browser
                    .ask_for_mail(METHODS, &format!("mirren-{round}"))
                    .await;
                browser.finish_email(&code).await.ok();
            }
        }
        with_provider(&mut browser, METHODS, "discord", "1001").await;
        let own = methods(&mut browser).await;
        assert_eq!(own.len(), 2);
        let tries = own.iter().map(|own| {
            let mut tab = browser.clone();
            let path = format!("{METHODS}/{}", own["identity_id"].as_str().unwrap());
            tokio::spawn(async move { tab.delete(&path).await.status })
        });
        let tries: Vec<_> = tries.collect();
        let mut removed = 0;
        for answer in tries {
            removed += usize::from(answer.await.unwrap() == StatusCode::NO_CONTENT);
        }
        assert_eq!(removed, 1);
        assert_eq!(methods(&mut browser).await.len(), 1);
    }
}

#[tokio::test]
async fn a_method_and_an_account_never_belong_to_a_name_alone() {
    let world = world().await;
    // The same verified address at two providers and in a mailbox is three ways in.
    world
        .google
        .update(|setup| setup.accounts[0].email = "mirren@example.org".into());
    let mut browser = world.platform.browser();
    browser.sign_up("mirren").await;
    let mut other = world.platform.browser();
    let ends_at = with_provider(&mut other, START, "google", "1001").await;
    assert_eq!(
        ends_at, "/passport?sign_in=new",
        "nothing merges by address"
    );
    let unknown = json!({ "method": "email", "address": "a@example.org", "password": "hunter2" });
    let answer = other.post(START, unknown).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
    let answer = other.post(FINISH, json!({ "method": "nothing" })).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
}
