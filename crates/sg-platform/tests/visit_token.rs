//! Who gets a visit token, what it says, and that it shows up nowhere else.

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sg_modules::{
    AssetPackRequirement, GalaxySupport, SignedManifestRef, SpaceRequirements,
    ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1,
};
use sg_platform::app::App;
use sg_platform::config::{Config, Opening, SpaceConfig};
use sg_platform::live::LIVE_SECS;
use sg_platform::store::{Choice, SqliteStore, Store};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::{
    Access, ClientError, DefaultPolicy, GalaxyPolicy, HostedSpace, NodeHeartbeat, Rule, VisitGrant,
    VisitRequest,
};
use sg_space::{
    AdapterTokenClaims, AdapterTokenIssuer, TokenError, VisitTokenClaims, VisitTokenVerifier,
};
use support::{adapter_key, header, refusal, Answer, TestPlatform, AUDIENCE, START};

const CANTINA: &str = "cantina";
/// Only for The Long Table, whose chapter on three galaxies is guild 77.
const MUSTER: &str = "muster";
/// Opens for its dates.
const MARKET: &str = "market";
const PINNED: &str = "sha256:0123";

fn space(space_id: &str) -> SpaceConfig {
    SpaceConfig {
        space_id: space_id.into(),
        node_id: "node-1".into(),
        name: space_id.into(),
        blurb: String::new(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        hosted_by: None,
        schedulers: vec!["mirren".into()],
        opening: Opening::Always,
        access: Access::Public,
        listed: true,
        tags: Vec::new(),
    }
}

fn set_entry(store: &Arc<dyn Store>, galaxy: &str, space_id: &str, rule: Option<Rule>) {
    let entry = Choice::Entry;
    store.set_rule(galaxy, entry, space_id, rule).unwrap();
}

fn allow(store: &Arc<dyn Store>, galaxy: &str, space_id: &str) {
    set_entry(store, galaxy, space_id, Some(Rule::Allow));
}

fn clear(store: &Arc<dyn Store>, galaxy: &str, space_id: &str) {
    set_entry(store, galaxy, space_id, None);
}

/// Every Space is open, and Lowlight and Tidewater allow them.
async fn platform() -> TestPlatform {
    let platform = closed_platform().await;
    report(&platform, 1, |_| {});
    platform
}

/// No node has reported yet.
async fn closed_platform() -> TestPlatform {
    let configure = |config: &mut Config| {
        config.spaces = vec![
            space(CANTINA),
            SpaceConfig {
                access: Access::Guild {
                    slug: "the-long-table".into(),
                },
                ..space(MUSTER)
            },
            SpaceConfig {
                opening: Opening::Scheduled,
                ..space(MARKET)
            },
        ];
    };
    let live = |app: &mut App| app.spaces = app.live.clone();
    let store = SqliteStore::in_memory().unwrap();
    let platform = TestPlatform::start_with(store, configure, live).await;
    for galaxy in ["lowlight", "tidewater"] {
        for space_id in [CANTINA, MUSTER, MARKET] {
            let store = &platform.app.store;
            allow(store, galaxy, space_id);
        }
    }
    platform
}

/// `node-1` reports its Spaces, each as `change` leaves it.
fn report(platform: &TestPlatform, seq: u64, change: impl Fn(&mut HostedSpace)) {
    let now = platform.app.clock.now();
    let spaces = [CANTINA, MUSTER, MARKET].map(|space_id| {
        let mut hosted = HostedSpace {
            space_id: space_id.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            visitors: 3,
            max_visitors: 4,
            galaxies: ["lowlight".to_owned()].into(),
            requirements: SpaceRequirements::new(
                [SYS_SPATIAL_V1],
                [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
            ),
            present: Default::default(),
        };
        change(&mut hosted);
        hosted
    });
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: "boot".into(),
        seq,
        sent_at_unix: now,
        spaces: spaces.into(),
    };
    platform.app.live.accept(heartbeat, now).unwrap();
}

async fn ask_with(platform: &TestPlatform, headers: HeaderMap, space: &str, body: Value) -> Answer {
    let path = format!("/api/v1/spaces/{space}/visit-token");
    let mut adapter = platform.browser();
    adapter.origin = None;
    adapter
        .send_with(Method::POST, &path, headers, Some(body))
        .await
}

async fn ask(platform: &TestPlatform, galaxy: &str, space: &str, body: Value) -> Answer {
    ask_with(platform, platform.adapter_headers(galaxy), space, body).await
}

fn han() -> Value {
    json!({ "canonical_character_id": "han" })
}

#[track_caller]
fn granted(answer: &Answer) -> VisitGrant {
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    assert_eq!(answer.headers["cache-control"], "no-store");
    answer.json()
}

/// Reads a token as the Shared Core `node` would for an adapter of `galaxy`.
fn read(
    platform: &TestPlatform,
    grant: &VisitGrant,
    galaxy: &str,
    node: &str,
    now: u64,
) -> Result<VisitTokenClaims, TokenError> {
    let mut verifier = VisitTokenVerifier::empty().with_node_audience(node);
    for galaxy in ["lowlight", "tidewater"] {
        let key = platform.app.secrets.visit_key(galaxy).unwrap();
        verifier.allow_issuer_for_origin(key.verifying_key(), galaxy);
    }
    verifier.verify(&grant.visit_token, galaxy, &grant.space_id, now)
}

// ---------------------------------------------------------- The token

/// ADR-0005: nobody needs a Platform Account to visit, and what a player links or unlinks changes no
/// visit.
#[tokio::test]
async fn linking_and_unlinking_change_no_visit() {
    let platform = platform().await;
    let enter = async || {
        let grant = granted(&ask(&platform, "lowlight", CANTINA, han()).await);
        read(&platform, &grant, "lowlight", "node-1", START).unwrap()
    };
    let before = enter().await;
    let mut player = platform.browser();
    player.sign_up("player").await;
    platform.link(&player, "lowlight", "han", "Han");
    let while_linked = enter().await;
    player.unlink("Han").await;
    let after = enter().await;
    for claims in [before, while_linked, after] {
        assert_eq!(claims.canonical_character_id, "han");
        assert_eq!(claims.expires_at_unix, START + 120);
    }
}

#[tokio::test]
async fn a_token_is_for_one_character_one_space_and_one_node() {
    let platform = platform().await;
    let grant = granted(&ask(&platform, "lowlight", CANTINA, han()).await);
    assert!(grant.visit_token.starts_with("sgvt2."));
    assert_eq!(grant.space_id, CANTINA);
    assert_eq!(grant.gateway_url, "ws://127.0.0.1:7700");
    assert_eq!(grant.node_audience, "node-1");
    assert_eq!(grant.expires_at_unix, START + 120);

    let claims = read(&platform, &grant, "lowlight", "node-1", START).unwrap();
    assert_eq!(claims.origin_galaxy_id, "lowlight");
    assert_eq!(claims.canonical_character_id, "han");
    assert_eq!(claims.space_id, CANTINA);
    assert_eq!(claims.issued_at_unix, START);
    assert_eq!(claims.expires_at_unix, START + 120);
    assert_eq!(claims.node_audience.as_deref(), Some("node-1"));

    assert!(read(&platform, &grant, "lowlight", "node-1", START + 119).is_ok());
    assert_eq!(
        read(&platform, &grant, "lowlight", "node-1", START + 120),
        Err(TokenError::Expired)
    );
    assert_eq!(
        read(&platform, &grant, "lowlight", "node-2", START),
        Err(TokenError::WrongAudience)
    );
    assert!(read(&platform, &grant, "tidewater", "node-1", START).is_err());

    // Every token can be redeemed once by itself.
    let again = granted(&ask(&platform, "lowlight", CANTINA, han()).await);
    let again = read(&platform, &again, "lowlight", "node-1", START).unwrap();
    assert!(claims.admission_id.as_ref().unwrap().len() >= 22);
    assert_ne!(claims.admission_id, again.admission_id);
}

#[tokio::test]
async fn the_galaxy_comes_from_the_adapter_token_and_not_from_the_body() {
    let platform = platform().await;
    let claim = json!({
        "canonical_character_id": "han",
        "origin_galaxy_id": "tidewater",
        "space_id": MUSTER,
        "node_audience": "node-2",
    });
    let grant = granted(&ask(&platform, "lowlight", CANTINA, claim).await);
    let claims = read(&platform, &grant, "lowlight", "node-1", START).unwrap();
    assert_eq!(claims.origin_galaxy_id, "lowlight");
    assert_eq!(claims.space_id, CANTINA);

    // Nor does the header alone decide.
    let mut headers = platform.adapter_headers("lowlight");
    headers.insert("sg-origin-galaxy", header("tidewater"));
    let answer = ask_with(&platform, headers, CANTINA, han()).await;
    assert_eq!(answer.error(), refusal(401, "invalid_adapter_token"));
}

#[tokio::test]
async fn a_visit_needs_no_platform_account() {
    let platform = platform().await;
    // Nobody ever signed up here, and the galaxy asks in its own name.
    let client = PlatformClient::new(&platform.public_url)
        .unwrap()
        .with_adapter_token("lowlight", adapter_token("lowlight", AUDIENCE, START + 60));
    let request = VisitRequest {
        canonical_character_id: "a stranger".into(),
        origin_guild_id: None,
        client: None,
    };
    let grant = client.visit_token(CANTINA, &request).await.unwrap();
    let claims = read(&platform, &grant, "lowlight", "node-1", START).unwrap();
    assert_eq!(claims.canonical_character_id, "a stranger");
}

// ---------------------------------------------------------- The checks

fn adapter_token(galaxy: &str, audience: &str, expires_at_unix: u64) -> String {
    AdapterTokenIssuer::new(adapter_key(galaxy)).issue(&AdapterTokenClaims {
        origin_galaxy_id: galaxy.into(),
        issued_at_unix: START,
        expires_at_unix,
        node_audience: Some(audience.into()),
    })
}

#[tokio::test]
async fn an_adapter_token_is_needed() {
    let platform = platform().await;
    let refused = refusal(401, "invalid_adapter_token");
    let answer = ask_with(&platform, HeaderMap::new(), CANTINA, han()).await;
    assert_eq!(answer.error(), refused);
    // Expired, for a Shared Core node, and signed by another galaxy.
    for token in [
        adapter_token("lowlight", AUDIENCE, START),
        adapter_token("lowlight", "node-1", START + 60),
        adapter_token("tidewater", AUDIENCE, START + 60),
    ] {
        let mut headers = HeaderMap::new();
        headers.insert("authorization", header(&format!("Bearer {token}")));
        headers.insert("sg-origin-galaxy", header("lowlight"));
        let answer = ask_with(&platform, headers, CANTINA, han()).await;
        assert_eq!(answer.error(), refused);
    }
}

#[tokio::test]
async fn the_space_must_be_listed() {
    let platform = platform().await;
    let answer = ask(&platform, "lowlight", "nowhere", han()).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
}

#[tokio::test]
async fn the_galaxy_must_allow_the_space() {
    let platform = platform().await;
    let refused = refusal(403, "space_not_approved");
    let answer = ask(&platform, "emberwake", CANTINA, han()).await;
    assert_eq!(answer.error(), refused);

    // Withdrawing works at once.
    granted(&ask(&platform, "lowlight", CANTINA, han()).await);
    let store = &platform.app.store;
    clear(store, "lowlight", CANTINA);
    let answer = ask(&platform, "lowlight", CANTINA, han()).await;
    assert_eq!(answer.error(), refused);
}

#[tokio::test]
async fn a_galaxy_that_allows_by_default_blocks_single_spaces() {
    let platform = platform().await;
    let store = &platform.app.store;
    let policy = GalaxyPolicy {
        entry: DefaultPolicy::DefaultAllow,
        ..GalaxyPolicy::default()
    };
    store.set_policy("emberwake", policy).unwrap();
    granted(&ask(&platform, "emberwake", CANTINA, han()).await);
    set_entry(store, "emberwake", CANTINA, Some(Rule::Block));
    let answer = ask(&platform, "emberwake", CANTINA, han()).await;
    assert_eq!(answer.error(), refusal(403, "space_not_approved"));
    // That is Emberwake's choice, and Northstar still denies by default.
    let answer = ask(&platform, "northstar", CANTINA, han()).await;
    assert_eq!(answer.error(), refusal(403, "space_not_approved"));
}

#[tokio::test]
async fn everything_missing_is_named_with_whose_it_is() {
    let platform = platform().await;
    report(&platform, 2, |space| {
        space.requirements = SpaceRequirements::new(
            ["sg.shared.capability.dance.v1", "sg.server.script.music.v1"],
            [
                AssetPackRequirement::local("sg.shared.assets.stage.v1"),
                AssetPackRequirement::local("sg.shared.assets.lights.v1"),
            ],
        );
    });
    let answer = ask(&platform, "lowlight", CANTINA, han()).await;
    assert_eq!(answer.error(), refusal(409, "requirements_missing"));
    assert_eq!(
        answer.json::<Value>()["error"]["details"],
        json!({
            "galaxy": {
                "requirements": ["sg.server.script.music.v1", "sg.shared.capability.dance.v1"],
                "asset_packs": ["sg.shared.assets.stage.v1", "sg.shared.assets.lights.v1"],
            },
            "client": {
                "requirements": ["sg.shared.capability.dance.v1"],
                "asset_packs": ["sg.shared.assets.stage.v1", "sg.shared.assets.lights.v1"],
            },
        })
    );

    // With what the client says, its part is told apart. A script is up to the galaxy alone.
    let mut old_client = han();
    old_client["client"] = json!({
        "capabilities": [SYS_SPATIAL_V1],
        "asset_packs": [{"id": "sg.shared.assets.stage.v1"}],
    });
    let answer = ask(&platform, "lowlight", CANTINA, old_client).await;
    assert_eq!(
        answer.json::<Value>()["error"]["details"]["client"],
        json!({"requirements": ["sg.shared.capability.dance.v1"], "asset_packs": ["sg.shared.assets.lights.v1"]})
    );
}

/// What a galaxy can do is no proof that one player's client can.
#[tokio::test]
async fn a_client_that_says_nothing_gets_no_token_for_what_only_its_galaxy_can_do() {
    let platform = platform().await;
    let support = GalaxySupport::new(
        [
            SYS_SPATIAL_V1,
            SYS_ASSETS_STREAM_V1,
            "sg.shared.capability.dance.v1",
        ],
        [ASSETS_CLASSIC_BASE_V1],
    );
    let store = &platform.app.store;
    store.set_support("lowlight", &support).unwrap();
    let manifest = SignedManifestRef::new("https://assets.example/m.json", "c2ln").unwrap();
    let streamed = SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::streamable(
            "sg.shared.assets.stage.v1",
            manifest,
        )],
    );
    let dancing = SpaceRequirements::new([SYS_SPATIAL_V1, "sg.shared.capability.dance.v1"], []);
    for (seq, requirements, capability, missing) in [
        (
            2,
            streamed,
            SYS_ASSETS_STREAM_V1,
            json!({"requirements": [], "asset_packs": ["sg.shared.assets.stage.v1"]}),
        ),
        (
            3,
            dancing,
            "sg.shared.capability.dance.v1",
            json!({"requirements": ["sg.shared.capability.dance.v1"], "asset_packs": []}),
        ),
    ] {
        report(&platform, seq, |space| {
            space.requirements = requirements.clone();
        });
        // The list still offers the room, since a client may have it.
        let shown = platform
            .browser()
            .get("/api/v1/spaces/cantina?galaxy=lowlight")
            .await
            .ok();
        assert_eq!(shown.json::<Value>()["entry"]["kind"], "can_enter");

        let with = |client: Value| {
            let mut body = han();
            body["client"] = client;
            body
        };
        for silent in [
            han(),
            with(Value::Null),
            with(json!({"capabilities": [SYS_SPATIAL_V1], "asset_packs": []})),
        ] {
            let answer = ask(&platform, "lowlight", CANTINA, silent).await;
            assert_eq!(answer.error(), refusal(409, "requirements_missing"));
            assert_eq!(
                answer.json::<Value>()["error"]["details"],
                json!({
                    "galaxy": {"requirements": [], "asset_packs": []},
                    "client": missing,
                })
            );
        }
        let able = with(json!({
            "capabilities": [SYS_SPATIAL_V1, capability],
            "asset_packs": [],
        }));
        granted(&ask(&platform, "lowlight", CANTINA, able).await);
    }
}

#[tokio::test]
async fn a_pinned_catalog_is_proved_by_the_client() {
    let platform = platform().await;
    report(&platform, 2, |space| {
        let pinned = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
        space.requirements =
            SpaceRequirements::new([SYS_SPATIAL_V1], [pinned.with_catalog_hash(PINNED)]);
    });
    let holding = |catalog_hash: &str| {
        json!({
            "canonical_character_id": "han",
            "client": {
                "capabilities": [SYS_SPATIAL_V1],
                "asset_packs": [
                    {"id": ASSETS_CLASSIC_BASE_V1, "catalog_hash": catalog_hash},
                ],
            },
        })
    };
    let refused = refusal(409, "requirements_missing");
    let answer = ask(&platform, "lowlight", CANTINA, han()).await;
    assert_eq!(answer.error(), refused);
    let answer = ask(&platform, "lowlight", CANTINA, holding("sha256:other")).await;
    assert_eq!(answer.error(), refused);
    granted(&ask(&platform, "lowlight", CANTINA, holding(PINNED)).await);
}

#[tokio::test]
async fn a_guilds_space_takes_the_characters_own_guild() {
    let platform = platform().await;
    let refused = refusal(403, "guild_members_only");
    let in_guild = |character: &str, guild: Value| {
        json!({
            "canonical_character_id": character,
            "origin_guild_id": guild,
        })
    };
    let member = in_guild("mirren-vos", json!("77"));
    granted(&ask(&platform, "lowlight", MUSTER, member.clone()).await);

    // The same player's other character is judged by its own guild, and nothing says it is theirs.
    for guild in [json!("guild-of-shade"), json!(""), Value::Null] {
        let shade = in_guild("shade", guild);
        let answer = ask(&platform, "lowlight", MUSTER, shade).await;
        assert_eq!(answer.error(), refused);
    }
    let answer = ask(&platform, "lowlight", MUSTER, han()).await;
    assert_eq!(answer.error(), refused);
    // Guild 77 of a galaxy without a chapter is some other guild.
    let store = &platform.app.store;
    allow(store, "northstar", MUSTER);
    let answer = ask(&platform, "northstar", MUSTER, member).await;
    assert_eq!(answer.error(), refused);
}

#[tokio::test]
async fn the_space_must_be_open() {
    let platform = closed_platform().await;
    let refused = refusal(409, "space_not_open");
    let answer = ask(&platform, "lowlight", CANTINA, han()).await;
    assert_eq!(answer.error(), refused);
    assert!(answer.json::<Value>()["error"].get("details").is_none());

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let when = json!({"starts_at_unix": START + 30, "ends_at_unix": START + 60});
    let events = format!("/api/v1/spaces/{MARKET}/events");
    mirren.post(&events, when).await.ok();
    report(&platform, 1, |_| {});
    let answer = ask(&platform, "lowlight", MARKET, han()).await;
    assert_eq!(answer.error(), refused);
    assert_eq!(
        answer.json::<Value>()["error"]["details"],
        json!({ "starts_at_unix": START + 30 })
    );
    platform.advance(30);
    granted(&ask(&platform, "lowlight", MARKET, han()).await);
    platform.advance(15);
    let answer = ask(&platform, "lowlight", MARKET, han()).await;
    assert_eq!(answer.error(), refused, "45 seconds after the heartbeat");
}

#[tokio::test]
async fn a_full_space_takes_nobody() {
    let platform = platform().await;
    report(&platform, 2, |space| space.visitors = space.max_visitors);
    let answer = ask(&platform, "lowlight", CANTINA, han()).await;
    assert_eq!(answer.error(), refusal(409, "space_full"));
}

#[tokio::test]
async fn a_character_has_an_id() {
    let platform = platform().await;
    let long = "x".repeat(257);
    for id in [json!(""), json!(" "), json!(long), json!(7), Value::Null] {
        let body = json!({ "canonical_character_id": id });
        let answer = ask(&platform, "lowlight", CANTINA, body).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"));
    }
}

/// Starts with everything wrong and puts one thing right after another.
#[tokio::test]
async fn the_first_check_that_fails_decides() {
    let platform = closed_platform().await;
    let store = &platform.app.store;
    for space_id in [MUSTER, MARKET] {
        clear(store, "lowlight", space_id);
    }
    store
        .set_support("lowlight", &GalaxySupport::default())
        .unwrap();
    let nobody = json!({ "canonical_character_id": "" });

    let answer = ask_with(&platform, HeaderMap::new(), "nowhere", nobody.clone()).await;
    assert_eq!(answer.error(), refusal(401, "invalid_adapter_token"));
    let answer = ask(&platform, "lowlight", "nowhere", nobody.clone()).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
    let answer = ask(&platform, "lowlight", MUSTER, nobody).await;
    assert_eq!(answer.error(), refusal(403, "space_not_approved"));

    allow(store, "lowlight", MUSTER);
    // It ran before, so what it requires is known while it is closed.
    report(&platform, 1, |_| {});
    platform.advance(LIVE_SECS);
    let answer = ask(&platform, "lowlight", MUSTER, han()).await;
    assert_eq!(answer.error(), refusal(409, "requirements_missing"));

    let support = platform.app.config.galaxy("lowlight").unwrap().support();
    store.set_support("lowlight", &support).unwrap();
    let answer = ask(&platform, "lowlight", MUSTER, han()).await;
    assert_eq!(answer.error(), refusal(403, "guild_members_only"));

    let member = json!({"canonical_character_id": "han", "origin_guild_id": "77"});
    let answer = ask(&platform, "lowlight", MUSTER, member.clone()).await;
    assert_eq!(answer.error(), refusal(409, "space_not_open"));

    report(&platform, 2, |space| space.visitors = 4);
    let answer = ask(&platform, "lowlight", MUSTER, member.clone()).await;
    assert_eq!(answer.error(), refusal(409, "space_full"));

    report(&platform, 3, |_| {});
    granted(&ask(&platform, "lowlight", MUSTER, member).await);
}

// ------------------------------------------------------------- Secrecy

/// Everything the whole test binary logs, at the most talkative level.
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
            .with_ansi(false)
            .with_max_level(tracing::Level::TRACE)
            .with_writer(move || writer.clone())
            .init();
        log
    })
}

#[tokio::test]
async fn tokens_appear_in_no_log_line_error_or_debug_output() {
    let log = log();
    let platform = platform().await;
    let adapter_token = adapter_token("lowlight", AUDIENCE, START + 60);
    let client = PlatformClient::new(&platform.public_url)
        .unwrap()
        .with_adapter_token("lowlight", &adapter_token);
    let request = VisitRequest {
        canonical_character_id: "han-the-unlogged".into(),
        origin_guild_id: None,
        client: None,
    };
    let grant = client.visit_token(CANTINA, &request).await.unwrap();
    let refused = client.visit_token(MUSTER, &request).await.unwrap_err();
    assert!(matches!(refused, ClientError::Refused { status: 403, .. }));

    let said = format!("{grant:?} {client:?} {refused:?} {refused}");
    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(logged.contains("/api/v1/spaces/{space_id}/visit-token"));
    assert!(logged.contains("speaker=\"lowlight\""));
    // The signature alone would do to notice one that is shown in part.
    let signature = |token: &str| token.rsplit_once('.').unwrap().1.to_owned();
    for token in [&grant.visit_token, &adapter_token] {
        for text in [&said, &logged] {
            assert!(!text.contains(token.as_str()));
            assert!(!text.contains(&signature(token)));
        }
    }
    // Who asked to visit what is not kept either.
    assert!(!logged.contains("han-the-unlogged"));
}
