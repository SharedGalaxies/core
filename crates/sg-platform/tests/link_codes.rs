//! Codes that link a character from inside the game, with a galaxy that has no website.

mod support;

use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sg_platform::config::GalaxyStatus;
use sg_platform::store::SqliteStore;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::ClientError;
use support::{refusal, Answer, Browser, Galaxies, TestPlatform, SHADE, VOS};

const CODES: &str = "/api/v1/me/link-codes";
const CLAIM: &str = "/api/v1/origin/link-claim";

async fn claim(platform: &TestPlatform, galaxy_id: &str, code: &str, id: &str) -> Answer {
    let body = json!({ "code": code, "canonical_character_id": id, "display_name": "Vos" });
    claim_with(platform, galaxy_id, body).await
}

async fn claim_with(platform: &TestPlatform, galaxy_id: &str, body: Value) -> Answer {
    let headers = platform.adapter_headers(galaxy_id);
    let mut galaxy = platform.browser();
    // An Origin Adapter is no browser.
    galaxy.origin = None;
    let send = galaxy.send_with(Method::POST, CLAIM, headers, Some(body));
    send.await
}

async fn player(platform: &TestPlatform, handle: &str) -> Browser {
    let mut browser = platform.browser();
    browser.sign_up(handle).await;
    browser
}

#[tokio::test]
async fn a_code_links_the_character_that_enters_it() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut mirren = player(&platform, "mirren").await;
    mirren.publish().await;
    let answer = mirren.post(CODES, json!({ "galaxy_id": "lowlight" })).await;
    assert_eq!(answer.status, StatusCode::CREATED);
    let made: Value = answer.json();
    let code = made["code"].as_str().unwrap();
    assert_eq!(code.len(), "SG-XXXX-XXXX".len());
    assert!(code.starts_with("SG-"));
    assert_eq!(made["expires_at_unix"], support::START + 600);

    let claimed = galaxies.lowlight.enter_code(VOS, code).await.unwrap();
    assert_eq!(claimed.canonical_character_id, VOS);
    let own = mirren.passport().await;
    let [vos] = &own.characters[..] else {
        panic!("{:?}", own.characters)
    };
    assert_eq!(vos.character.name, "Mirren Vos");
    assert_eq!(vos.character.title, "Master Musician");
    assert_eq!(
        vos.history.len(),
        1,
        "the galaxy's signed records come along"
    );
    assert!(!vos.public);
    assert!(own.as_others_see_it.characters.is_empty());
    assert_eq!(own.links[0].galaxy_id, "lowlight");
    assert_eq!(own.link_events[0].event, "linked");

    let again = galaxies.lowlight.enter_code(SHADE, code).await;
    let Err(ClientError::Refused { status, error }) = again else {
        panic!("{again:?}")
    };
    assert_eq!((status, &error.code[..]), (404, "unknown_code"));
    assert_eq!(mirren.passport().await.characters.len(), 1);
}

#[tokio::test]
async fn a_galaxy_needs_no_website_to_have_its_characters_linked() {
    // No galaxy of this Platform has OAuth endpoints.
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let galaxies: Value = mirren.get("/api/v1/galaxies").await.ok().json();
    for galaxy in galaxies.as_array().unwrap() {
        assert_eq!(galaxy["link_by_code"], true);
        assert_eq!(galaxy["link_by_website"], false);
    }
    let code = mirren.link_code(None).await;
    let body = json!({
        "code": code.to_lowercase().replace('-', " "), "canonical_character_id": "501",
        "display_name": "Vos", "species": "object/creature/player/bothan_male.iff",
        "profession": "Ranger",
    });
    let answer = claim_with(&platform, "northstar", body).await.ok();
    assert!(!answer.body.contains("mirren"), "{}", answer.body);
    let own = mirren.passport().await;
    assert_eq!(own.characters[0].character.title, "Ranger");
    let export: Value = mirren.get("/api/v1/me/export").await.ok().json();
    let species = &export["characters"][0]["shell"]["species_template"];
    assert_eq!(species, "object/creature/player/bothan_male.iff");
}

#[tokio::test]
async fn a_code_ends_with_its_time_its_session_and_the_next_code() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let unknown = refusal(404, "unknown_code");

    let first = mirren.link_code(None).await;
    let second = mirren.link_code(None).await;
    let answer = claim(&platform, "lowlight", &first, "501").await;
    assert_eq!(answer.error(), unknown);
    platform.advance(10 * 60);
    let answer = claim(&platform, "lowlight", &second, "501").await;
    assert_eq!(answer.error(), unknown);

    let third = mirren.link_code(None).await;
    mirren.delete("/api/v1/session").await.ok();
    let answer = claim(&platform, "lowlight", &third, "501").await;
    assert_eq!(answer.error(), unknown);
    let answer = mirren.post(CODES, json!({})).await;
    assert_eq!(answer.error(), refusal(401, "not_signed_in"));

    mirren.sign_in("mirren").await;
    let fourth = mirren.link_code(None).await;
    mirren.delete("/api/v1/me").await.ok();
    let answer = claim(&platform, "lowlight", &fourth, "501").await;
    assert_eq!(answer.error(), unknown);
}

#[tokio::test]
async fn a_code_for_one_galaxy_is_not_spent_in_another() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let code = mirren.link_code(Some("lowlight")).await;
    let answer = claim(&platform, "tidewater", &code, "501").await;
    assert_eq!(answer.error(), refusal(404, "unknown_code"));
    claim(&platform, "lowlight", &code, "501").await.ok();
    let own = mirren.passport().await;
    assert_eq!(own.characters[0].character.galaxy_id, "lowlight");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_code_entered_twice_at_once_links_one_character() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let code = mirren.link_code(None).await;
    let client = PlatformClient::new(&platform.public_url).unwrap();
    let client = client.with_adapter_token("lowlight", platform.adapter_token("lowlight"));
    let tries: Vec<_> = (0..12)
        .map(|number| {
            let (client, code) = (client.clone(), code.clone());
            tokio::spawn(async move {
                let claim = json!({
                    "code": code, "canonical_character_id": number.to_string(),
                    "display_name": "Vos",
                });
                let claim = serde_json::from_value(claim).unwrap();
                client.claim_link(&claim).await.is_ok()
            })
        })
        .collect();
    let mut linked = 0;
    for answer in tries {
        linked += usize::from(answer.await.unwrap());
    }
    assert_eq!(linked, 1);
    assert_eq!(mirren.passport().await.characters.len(), 1);
}

#[tokio::test]
async fn a_claim_describes_one_character_of_the_galaxy_that_makes_it() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let code = mirren.link_code(None).await;
    let good = json!({ "code": code, "canonical_character_id": "501", "display_name": "Vos" });
    let shell = |galaxy_id: &str, id: &str| {
        serde_json::to_value(sg_proto::CharacterShell {
            origin_galaxy_id: galaxy_id.into(),
            canonical_character_id: id.into(),
            ..Default::default()
        })
        .unwrap()
    };
    for (field, wrong) in [
        ("canonical_character_id", json!("")),
        ("canonical_character_id", json!("x".repeat(257))),
        ("display_name", json!("")),
        ("display_name", json!("\u{202e}\n")),
        ("shell", shell("tidewater", "501")),
        ("shell", shell("lowlight", "502")),
        ("account", json!("mirren")),
    ] {
        let mut body = good.clone();
        body[field] = wrong;
        let answer = claim_with(&platform, "lowlight", body).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{field}");
    }
    // Only the galaxy itself says who plays there, and none of it cost the player the code.
    let answer = mirren.post(CLAIM, good.clone()).await;
    assert_eq!(answer.error(), refusal(401, "invalid_adapter_token"));
    let mut whole = good;
    whole["shell"] = shell("lowlight", "501");
    claim_with(&platform, "lowlight", whole).await.ok();
}

#[tokio::test]
async fn only_a_galaxy_that_takes_codes_gets_one() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            config.galaxies[0].status = GalaxyStatus::Closed;
            config.galaxies[1].link_codes = false;
        },
        |_| {},
    )
    .await;
    let mut mirren = player(&platform, "mirren").await;
    let ids: Value = mirren.get("/api/v1/galaxies").await.ok().json();
    let id = |at: usize| ids[at]["galaxy_id"].as_str().unwrap().to_owned();
    for (galaxy_id, expected) in [
        (id(0), refusal(409, "no_link_codes")),
        (id(1), refusal(409, "no_link_codes")),
        ("nowhere".into(), refusal(404, "unknown_galaxy")),
    ] {
        let answer = mirren.post(CODES, json!({ "galaxy_id": galaxy_id })).await;
        assert_eq!(answer.error(), expected, "{galaxy_id}");
    }
    let code = mirren.link_code(None).await;
    let answer = claim(&platform, &id(0), &code, "501").await;
    assert_eq!(answer.error(), refusal(401, "invalid_adapter_token"));
    let answer = claim(&platform, &id(1), &code, "501").await;
    assert_eq!(answer.error(), refusal(409, "no_link_codes"));
    claim(&platform, &id(2), &code, "501").await.ok();
}

#[tokio::test]
async fn codes_are_neither_guessed_nor_made_without_end() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    for _ in 0..20 {
        let answer = claim(&platform, "lowlight", "AAAA-AAAA", "501").await;
        assert_eq!(answer.error(), refusal(404, "unknown_code"));
    }
    let code = mirren.link_code(None).await;
    let answer = claim(&platform, "lowlight", &code, "501").await;
    assert_eq!(answer.error(), refusal(429, "too_many_attempts"));
    // Nobody else has to wait for that player.
    claim(&platform, "lowlight", &code, "502").await.ok();

    for _ in 1..20 {
        mirren.link_code(None).await;
    }
    let answer = mirren.post(CODES, json!({})).await;
    assert_eq!(answer.error(), refusal(429, "too_many_attempts"));
}

/// The page that shows a code asks about that code, and nobody else can.
#[tokio::test]
async fn the_session_that_got_a_code_hears_what_became_of_it() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let mut sorrel = player(&platform, "sorrel").await;
    let make = async |player: &mut Browser| -> (String, String) {
        let made = player.post("/api/v1/me/link-codes", json!({})).await;
        let made: Value = made.ok().json();
        let path = format!(
            "/api/v1/me/link-codes/{}",
            made["code_id"].as_str().unwrap()
        );
        (made["code"].as_str().unwrap().into(), path)
    };
    let (code, path) = make(&mut mirren).await;
    let waiting = mirren.get(&path).await.ok();
    assert_eq!(waiting.json::<Value>(), json!({ "used": false }));
    assert_eq!(sorrel.get(&path).await.error(), refusal(404, "not_found"));

    // Something else happens to a link of the same account.
    platform.link(&mirren, "tidewater", "900", "Somebody");
    let waiting = mirren.get(&path).await.ok();
    assert_eq!(waiting.json::<Value>(), json!({ "used": false }));

    let first = claim(&platform, "lowlight", &code, "501").await.ok();
    let used: Value = mirren.get(&path).await.ok().json();
    let own = mirren.passport().await;
    let name = &own.characters.last().unwrap().character.name;
    assert_eq!(used, json!({ "used": true, "linked": name }));
    let again = claim(&platform, "lowlight", &code, "501").await;
    assert_eq!(again.error(), refusal(404, "unknown_code"));

    // The game says the same of a character that was public and comes back.
    mirren.show(name, true).await;
    mirren.unlink(name).await;
    let (code, later) = make(&mut mirren).await;
    assert_eq!(mirren.get(&path).await.error(), refusal(404, "not_found"));
    let second = claim(&platform, "lowlight", &code, "501").await.ok();
    assert_eq!(first.body, second.body);
    assert!(second.body.contains("as you left it"));
    let own = mirren.passport().await;
    assert!(own
        .characters
        .iter()
        .any(|own| own.character.name == *name && own.public));

    platform.advance(10 * 60);
    assert_eq!(mirren.get(&later).await.error(), refusal(404, "not_found"));
}

/// As many records as are read, each longer than the one in the runbook.
#[tokio::test]
async fn a_claim_can_bring_a_whole_history() {
    let platform = TestPlatform::start().await;
    let mut mirren = player(&platform, "mirren").await;
    let code = mirren.link_code(None).await;
    let record = |at: usize| sg_platform_api::HistoryAttestation {
        record_id: format!("lowlight-record-{at}"),
        revision: 1,
        origin_galaxy_id: "lowlight".into(),
        canonical_character_id: "501".into(),
        character_name: "Mirren Vos".into(),
        title: format!("Master Musician of the harbor festival, night {at}"),
        when: "2025-08-01".into(),
        issued_at_unix: 1_800_000_000,
    };
    let key = support::history_key("lowlight");
    let history: Vec<String> = (0..200)
        .map(|at| sg_platform_api::signed::seal(&key, &record(at)))
        .collect();
    let body = json!({
        "code": code, "canonical_character_id": "501", "display_name": "Mirren Vos",
        "history": history,
    });
    assert!(body.to_string().len() > sg_platform_api::MAX_REQUEST_BYTES);
    claim_with(&platform, "lowlight", body.clone()).await.ok();
    assert_eq!(mirren.passport().await.characters[0].history.len(), 200);

    // It is still bounded.
    let mut endless = body;
    endless["display_name"] = "x".repeat(sg_platform_api::MAX_CLAIM_BYTES).into();
    let answer = claim_with(&platform, "lowlight", endless).await;
    assert_eq!(answer.status, 413);
}
