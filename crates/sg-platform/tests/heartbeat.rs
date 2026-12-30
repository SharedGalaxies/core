//! What Shared Core nodes report, and which Shared Spaces are live because of it.

mod support;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use reqwest::StatusCode;
use serde_json::{json, Value};
use sg_modules::{AssetPackRequirement, SignedManifestRef, SpaceRequirements, SYS_SPATIAL_V1};
use sg_platform::app::App;
use sg_platform::config::{Config, NodeConfig, Opening, SpaceConfig};
use sg_platform::live::LIVE_SECS;
use sg_platform::store::SqliteStore;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::signed::{encode_public_key, seal, SignedRecord};
use sg_platform_api::{Access, ErrorBody, HostedSpace, NodeHeartbeat, SpaceRow, SpaceStatus};
use support::{refusal, test_key, Answer, TempDir, TestPlatform, AUDIENCE, START};

const CANTINA: &str = "cantina";
const MARKET: &str = "market";

fn space(space_id: &str, node_id: &str) -> SpaceConfig {
    SpaceConfig {
        space_id: space_id.into(),
        node_id: node_id.into(),
        name: space_id.into(),
        blurb: String::new(),
        scene_id: "classic/configured".into(),
        hosted_by: None,
        schedulers: Vec::new(),
        opening: Opening::Always,
        access: Access::Public,
        listed: true,
        tags: Vec::new(),
    }
}

/// The cantina is on `node-1`, the market on `node-2`.
fn configure(config: &mut Config) {
    config.nodes.push(NodeConfig {
        node_id: "node-2".into(),
        gateway_url: "ws://127.0.0.1:7702".into(),
        node_audience: "node-2".into(),
        public_keys: vec![encode_public_key(&test_key("node-2").verifying_key())],
    });
    config.spaces = vec![space(CANTINA, "node-1"), space(MARKET, "node-2")];
}

fn live(app: &mut App) {
    app.spaces = app.live.clone();
}

async fn platform() -> TestPlatform {
    TestPlatform::start_with(SqliteStore::in_memory().unwrap(), configure, live).await
}

fn hosted(space_id: &str, visitors: u32) -> HostedSpace {
    HostedSpace {
        space_id: space_id.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        visitors,
        max_visitors: 64,
        galaxies: ["lowlight".to_owned(), "tidewater".to_owned()].into(),
        requirements: SpaceRequirements::new([SYS_SPATIAL_V1], []),
        present: Default::default(),
    }
}

fn heartbeat(boot_id: &str, seq: u64, sent_at_unix: u64) -> NodeHeartbeat {
    NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: boot_id.into(),
        seq,
        sent_at_unix,
        spaces: vec![hosted(CANTINA, 18)],
    }
}

async fn report(platform: &TestPlatform, key: &SigningKey, heartbeat: &NodeHeartbeat) -> Answer {
    send(platform, "node-1", &seal(key, heartbeat)).await
}

async fn send(platform: &TestPlatform, node_id: &str, sealed: &str) -> Answer {
    let mut node = platform.browser();
    node.origin = None;
    node.post(
        &format!("/api/v1/nodes/{node_id}/heartbeat"),
        json!({ "heartbeat": sealed }),
    )
    .await
}

async fn status(platform: &TestPlatform, space_id: &str) -> SpaceStatus {
    let rows: Vec<SpaceRow> = platform.browser().get("/api/v1/spaces").await.ok().json();
    let mut rows = rows.into_iter();
    rows.find(|row| row.space_id == space_id).unwrap().status
}

fn is_open(status: &SpaceStatus) -> bool {
    matches!(status, SpaceStatus::Open { .. })
}

#[tokio::test]
async fn a_reported_space_is_open_until_45_seconds_after_the_last_heartbeat() {
    let platform = platform().await;
    let key = test_key("node-1");
    assert_eq!(status(&platform, CANTINA).await, SpaceStatus::Offline);

    let answer = report(&platform, &key, &heartbeat("boot", 1, START)).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert_eq!(answer.headers["cache-control"], "no-store");
    assert_eq!(
        status(&platform, CANTINA).await,
        SpaceStatus::Open {
            visitors: 18,
            max_visitors: 64,
            galaxies: ["lowlight".to_owned(), "tidewater".to_owned()].into(),
        }
    );

    platform.advance(44);
    assert!(is_open(&status(&platform, CANTINA).await));
    platform.advance(1);
    assert_eq!(status(&platform, CANTINA).await, SpaceStatus::Offline);

    report(&platform, &key, &heartbeat("boot", 2, START + 45))
        .await
        .ok();
    assert!(is_open(&status(&platform, CANTINA).await));
}

#[tokio::test]
async fn a_restarted_platform_waits_for_the_next_heartbeat() {
    let first = platform().await;
    let key = test_key("node-1");
    report(&first, &key, &heartbeat("boot", 7, START))
        .await
        .ok();
    first.stop().await;

    let second = platform().await;
    assert_eq!(status(&second, CANTINA).await, SpaceStatus::Offline);
    report(&second, &key, &heartbeat("boot", 8, START))
        .await
        .ok();
    assert!(is_open(&status(&second, CANTINA).await));
}

#[tokio::test]
async fn an_orderly_shutdown_closes_the_rooms_at_once() {
    let platform = platform().await;
    let key = test_key("node-1");
    report(&platform, &key, &heartbeat("boot", 1, START))
        .await
        .ok();
    let last = NodeHeartbeat {
        spaces: Vec::new(),
        ..heartbeat("boot", 2, START)
    };
    report(&platform, &key, &last).await.ok();
    assert_eq!(status(&platform, CANTINA).await, SpaceStatus::Offline);
}

#[tokio::test]
async fn only_the_node_itself_can_report_for_this_platform() {
    let platform = platform().await;
    let own_key = test_key("node-1");
    let good = heartbeat("boot", 1, START);
    let refused = refusal(401, "invalid_heartbeat");

    let wrong_key = report(&platform, &test_key("node-2"), &good).await;
    assert_eq!(wrong_key.error(), refused);

    let for_another = NodeHeartbeat {
        audience: "elsewhere.test".into(),
        ..good.clone()
    };
    let wrong_audience = report(&platform, &own_key, &for_another).await;
    assert_eq!(wrong_audience.error(), refused);

    // Signed by node-1, in the name of node-2, sent to either address.
    let as_another = NodeHeartbeat {
        node_id: "node-2".into(),
        spaces: vec![hosted(MARKET, 3)],
        ..good.clone()
    };
    for address in ["node-1", "node-2", "nobody"] {
        let answer = send(&platform, address, &seal(&own_key, &as_another)).await;
        assert_eq!(answer.error(), refused, "{address}");
    }
    let answer = send(&platform, "node-2", &seal(&own_key, &good)).await;
    assert_eq!(answer.error(), refused);

    let mut altered = seal(&own_key, &good);
    altered.insert(10, 'x');
    for text in ["", "sgnh1.", "sgnh1.e30.e30", &altered] {
        assert_eq!(send(&platform, "node-1", text).await.error(), refused);
    }
    let mut anyone = platform.browser();
    let answer = anyone
        .post("/api/v1/nodes/node-1/heartbeat", json!({}))
        .await;
    assert_eq!(answer.error(), refused);

    assert_eq!(status(&platform, CANTINA).await, SpaceStatus::Offline);
    assert_eq!(status(&platform, MARKET).await, SpaceStatus::Offline);
}

#[tokio::test]
async fn a_nodes_clock_may_be_a_minute_off() {
    let key = test_key("node-1");
    for (sent_at, accepted) in [
        (START - 61, false),
        (START - 60, true),
        (START + 60, true),
        (START + 61, false),
    ] {
        let platform = platform().await;
        let answer = report(&platform, &key, &heartbeat("boot", 1, sent_at)).await;
        if accepted {
            assert_eq!(answer.status, StatusCode::NO_CONTENT, "{sent_at}");
        } else {
            assert_eq!(answer.error(), refusal(409, "clock_skew"), "{sent_at}");
        }
        assert_eq!(is_open(&status(&platform, CANTINA).await), accepted);
    }
}

#[tokio::test]
async fn a_repeated_or_earlier_heartbeat_is_refused() {
    let platform = platform().await;
    let key = test_key("node-1");
    let stale = refusal(409, "stale_heartbeat");
    let fifth = heartbeat("boot", 5, START);
    report(&platform, &key, &fifth).await.ok();

    assert_eq!(report(&platform, &key, &fifth).await.error(), stale);
    // A later time does not make up for a lower number.
    let fourth = heartbeat("boot", 4, START + 1);
    assert_eq!(report(&platform, &key, &fourth).await.error(), stale);

    // A refused one does not keep the room alive either.
    platform.advance(45);
    assert_eq!(report(&platform, &key, &fifth).await.error(), stale);
    assert_eq!(status(&platform, CANTINA).await, SpaceStatus::Offline);
}

#[tokio::test]
async fn the_later_of_two_starts_wins_for_good() {
    let platform = platform().await;
    let key = test_key("node-1");
    let stale = refusal(409, "stale_heartbeat");
    let first = heartbeat("first", 100, START);
    report(&platform, &key, &first).await.ok();

    // A new start counts from 1 again, but has to be later.
    let same_second = heartbeat("second", 1, START);
    assert_eq!(report(&platform, &key, &same_second).await.error(), stale);
    platform.advance(2);
    let mut second = heartbeat("second", 1, START + 2);
    second.spaces[0].visitors = 3;
    report(&platform, &key, &second).await.ok();

    // Neither a replay nor something newly sent brings the first start back.
    assert_eq!(report(&platform, &key, &first).await.error(), stale);
    let later = heartbeat("first", 101, START + 3);
    assert_eq!(report(&platform, &key, &later).await.error(), stale);
    let SpaceStatus::Open { visitors, .. } = status(&platform, CANTINA).await else {
        panic!("the second start hosts the cantina");
    };
    assert_eq!(visitors, 3);
}

#[tokio::test]
async fn a_signed_heartbeat_with_the_host_in_the_room_counts_a_hosted_night() {
    let scheduled = |config: &mut Config| {
        configure(config);
        config.spaces[0].schedulers = vec!["mirren".into()];
    };
    let store = SqliteStore::in_memory().unwrap();
    let platform = TestPlatform::start_with(store, scheduled, live).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    platform.link(&mirren, "lowlight", "501", "Mirren Vos");
    mirren.show("Mirren Vos", true).await;
    let edit = json!({"published": true, "show_hosted": true});
    mirren.patch("/api/v1/me/passport", edit).await.ok();
    let night = json!({"starts_at_unix": START, "ends_at_unix": START + 600});
    mirren
        .post("/api/v1/spaces/cantina/events", night)
        .await
        .ok();

    let key = test_key("node-1");
    let presence_key = platform.app.secrets.presence_key("node-1").unwrap();
    let with = |seq, who: [(&str, &str); 2]| NodeHeartbeat {
        spaces: vec![HostedSpace {
            present: who
                .map(|(galaxy, id)| presence_key.mark("boot", seq, CANTINA, galaxy, id))
                .into(),
            ..hosted(CANTINA, 2)
        }],
        ..heartbeat("boot", seq, START)
    };
    let strangers = with(1, [("lowlight", "777"), ("tidewater", "501")]);
    report(&platform, &key, &strangers).await.ok();
    let mut visitor = platform.browser();
    let before = visitor.get("/api/v1/passports/mirren").await.ok();
    assert!(
        !before.body.contains("Shared Space event"),
        "{}",
        before.body
    );

    let company = with(2, [("lowlight", "777"), ("lowlight", "501")]);
    report(&platform, &key, &company).await.ok();
    let after = visitor.get("/api/v1/passports/mirren").await.ok();
    assert!(after.body.contains("1 Shared Space event hosted"));
    // The marks are for the count alone.
    for address in ["/api/v1/spaces", "/api/v1/spaces/cantina"] {
        let answer = visitor.get(address).await.ok();
        assert!(!answer.body.contains("present"), "{}", answer.body);
    }
}

#[tokio::test]
async fn a_node_speaks_only_for_its_own_spaces() {
    let platform = platform().await;
    let reach = NodeHeartbeat {
        spaces: vec![hosted(MARKET, 9), hosted("unlisted", 9), hosted(CANTINA, 2)],
        ..heartbeat("boot", 1, START)
    };
    report(&platform, &test_key("node-1"), &reach).await.ok();

    assert!(is_open(&status(&platform, CANTINA).await));
    assert_eq!(status(&platform, MARKET).await, SpaceStatus::Offline);
    let rows: Vec<Value> = platform.browser().get("/api/v1/spaces").await.ok().json();
    assert_eq!(rows.len(), 2);
}

#[tokio::test]
async fn a_live_node_says_what_its_space_requires() {
    let platform = platform().await;
    let entry = "/api/v1/origin/spaces/cantina/entry";
    let mut lowlight = platform.browser();
    let headers = platform.adapter_headers("lowlight");
    lowlight
        .send_with(
            reqwest::Method::PUT,
            entry,
            headers,
            Some(json!({"rule": "allow"})),
        )
        .await
        .ok();
    let see = "/api/v1/spaces/cantina?galaxy=lowlight";
    let row: Value = lowlight.get(see).await.ok().json();
    assert_eq!(row["entry"]["kind"], "unknown");
    assert_eq!(row["scene_id"], "classic/configured");

    let mut stricter = heartbeat("boot", 1, START);
    stricter.spaces[0].requirements = SpaceRequirements::new(["sg.shared.capability.dance.v1"], []);
    let client = PlatformClient::new(&platform.public_url).unwrap();
    client
        .heartbeat(&test_key("node-1"), &stricter)
        .await
        .unwrap();

    let row: Value = lowlight.get(see).await.ok().json();
    assert_eq!(row["entry"]["kind"], "unsupported");
    assert_eq!(
        row["entry"]["galaxy"]["requirements"],
        json!(["sg.shared.capability.dance.v1"])
    );
    assert_eq!(row["scene_id"], "classic/tatooine_cantina_s01");

    // When the node is gone, this is still the last that anyone knows.
    platform.advance(LIVE_SECS);
    let row: Value = lowlight.get(see).await.ok().json();
    assert_eq!(row["status"]["kind"], "offline");
    assert_eq!(row["entry"]["kind"], "unsupported");
}

#[tokio::test]
async fn a_replayed_heartbeat_opens_no_room_after_a_restart() {
    let directory = TempDir::new();
    let path = directory.path("platform.sqlite");
    let start =
        async || TestPlatform::start_with(SqliteStore::open(&path).unwrap(), configure, live).await;
    let key = test_key("node-1");
    let stale = refusal(409, "stale_heartbeat");

    let first = start().await;
    let old_boot = heartbeat("old boot", 9, START);
    report(&first, &key, &old_boot).await.ok();
    let open = heartbeat("boot", 1, START + 1);
    report(&first, &key, &open).await.ok();
    let closed = NodeHeartbeat {
        spaces: Vec::new(),
        ..heartbeat("boot", 2, START + 2)
    };
    report(&first, &key, &closed).await.ok();
    assert_eq!(status(&first, CANTINA).await, SpaceStatus::Offline);
    first.stop().await;

    // All of it is still recent enough for the clock check.
    let second = start().await;
    let ended = heartbeat("old boot", 10, START + 30);
    for replay in [&open, &closed, &old_boot, &ended] {
        let answer = report(&second, &key, replay).await;
        assert_eq!(answer.error(), stale, "{replay:?}");
        assert_eq!(status(&second, CANTINA).await, SpaceStatus::Offline);
    }
    report(&second, &key, &heartbeat("boot", 3, START + 3))
        .await
        .ok();
    assert!(is_open(&status(&second, CANTINA).await));
}

#[tokio::test]
async fn heartbeats_can_be_numbered_as_high_as_they_go() {
    let platform = platform().await;
    let key = test_key("node-1");
    let half = i64::MAX as u64;
    for seq in [half, half + 1, u64::MAX] {
        report(&platform, &key, &heartbeat("boot", seq, START))
            .await
            .ok();
    }
    for seq in [half, half + 1, u64::MAX] {
        let answer = report(&platform, &key, &heartbeat("boot", seq, START)).await;
        assert_eq!(answer.error(), refusal(409, "stale_heartbeat"), "{seq}");
    }
}

fn seal_raw_heartbeat(key: &SigningKey, claims: &Value) -> String {
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    let signed = format!("{}{encoded}", NodeHeartbeat::PREFIX);
    let signature = key.sign(signed.as_bytes());
    format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature.to_bytes()))
}

fn heartbeat_with_manifest(seq: u64, manifest: SignedManifestRef) -> NodeHeartbeat {
    let mut hb = heartbeat("boot", seq, START);
    hb.spaces[0].requirements = SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::streamable(
            "lowlight.shared.assets.festival.v1",
            manifest,
        )],
    );
    hb
}

#[tokio::test]
async fn loopback_http_manifests_require_opt_in_and_return_400_when_disallowed() {
    let platform = platform().await;
    let key = test_key("node-1");

    for (index, url) in [
        "http://127.0.0.1:8780/manifest.json",
        "http://localhost:8780/manifest.json",
        "http://[::1]:8780/manifest.json",
    ]
    .into_iter()
    .enumerate()
    {
        let manifest = SignedManifestRef::new_loopback_http(url, "ed25519:sig").unwrap();
        let hb = heartbeat_with_manifest((index + 1) as u64, manifest);
        let answer = report(&platform, &key, &hb).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{url}");
        let body: ErrorBody = answer.json();
        assert!(
            body.error.message.contains("https://")
                && body.error.message.contains("allow_loopback_http_manifests"),
            "expected clear manifest URL guidance, got: {}",
            body.error.message
        );
    }

    // Validly signed heartbeat whose JSON fails schema decoding also returns 400 (not 401).
    let malformed = seal_raw_heartbeat(&key, &json!({ "node_id": "node-1", "audience": AUDIENCE }));
    let answer = send(&platform, "node-1", &malformed).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));

    // Bad signature / wrong key still returns 401.
    let manifest =
        SignedManifestRef::new_loopback_http("http://127.0.0.1:8780/manifest.json", "ed25519:sig")
            .unwrap();
    let bad_sig = report(
        &platform,
        &test_key("node-2"),
        &heartbeat_with_manifest(10, manifest),
    )
    .await;
    assert_eq!(bad_sig.error(), refusal(401, "invalid_heartbeat"));

    assert_eq!(status(&platform, CANTINA).await, SpaceStatus::Offline);
}

#[tokio::test]
async fn loopback_http_manifests_opt_in_accepts_loopback_and_still_rejects_remote_http() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            configure(config);
            config.allow_loopback_http_manifests = true;
        },
        live,
    )
    .await;
    let key = test_key("node-1");

    // Loopback HTTP manifests are accepted with 204 when explicitly opted in.
    for (index, url) in [
        "http://127.0.0.1:8780/manifest.json",
        "http://localhost:8780/manifest.json",
        "http://[::1]:8780/manifest.json",
    ]
    .into_iter()
    .enumerate()
    {
        let manifest = SignedManifestRef::new_loopback_http(url, "ed25519:sig")
            .unwrap()
            .with_origin_galaxy_id("lowlight");
        let hb = heartbeat_with_manifest((index + 1) as u64, manifest);
        let answer = report(&platform, &key, &hb).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT, "{url}");
        assert!(is_open(&status(&platform, CANTINA).await));
    }

    // Non-loopback plaintext HTTP remains rejected with 400 even with opt-in enabled.
    let remote_http = seal_raw_heartbeat(
        &key,
        &json!({
            "node_id": "node-1",
            "audience": AUDIENCE,
            "boot_id": "boot",
            "seq": 10,
            "sent_at_unix": START,
            "spaces": [{
                "space_id": CANTINA,
                "scene_id": "classic/tatooine_cantina_s01",
                "visitors": 2,
                "max_visitors": 64,
                "galaxies": ["lowlight"],
                "requirements": {
                    "requires": [SYS_SPATIAL_V1],
                    "asset_packs": [{
                        "id": "lowlight.shared.assets.festival.v1",
                        "stream_manifest": {
                            "url": "http://example.com/manifest.json",
                            "signature": "ed25519:sig"
                        }
                    }]
                }
            }]
        }),
    );
    let remote_answer = send(&platform, "node-1", &remote_http).await;
    assert_eq!(remote_answer.error(), refusal(400, "invalid_request"));

    // Bad signature / wrong key / wrong audience still return 401.
    let manifest =
        SignedManifestRef::new_loopback_http("http://127.0.0.1:8780/manifest.json", "ed25519:sig")
            .unwrap();
    let hb = heartbeat_with_manifest(11, manifest);
    let wrong_key = report(&platform, &test_key("node-2"), &hb).await;
    assert_eq!(wrong_key.error(), refusal(401, "invalid_heartbeat"));

    let mut wrong_audience_hb = hb.clone();
    wrong_audience_hb.audience = "other.platform.test".into();
    let wrong_audience = report(&platform, &key, &wrong_audience_hb).await;
    assert_eq!(wrong_audience.error(), refusal(401, "invalid_heartbeat"));
}
