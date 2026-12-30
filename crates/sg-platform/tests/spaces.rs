//! The list of Shared Spaces, their dates, hosted nights, rules and in-game windows.

mod support;

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use rusqlite::Connection;
use serde_json::{json, Value};
use sg_modules::{
    AssetPackRequirement, MissingSupport, SignedManifestRef, SpaceRequirements,
    ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1,
};
use sg_platform::app::App;
use sg_platform::compat::Standing;
use sg_platform::config::{Config, GalaxyStatus, Opening, SpaceConfig};
use sg_platform::live::NewDate;
use sg_platform::store::{HiddenKind, SpaceStore, SqliteStore};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::{
    Access, DefaultPolicy, EntryVerdict, GalaxyPolicy, HostedSpace, Listing, NodeHeartbeat,
    OriginSpace, PresenceKey, RequirementNames, SpaceDirectory, SpaceReach, SpaceRow, SpaceStatus,
    Story, Tag, NEXT_PAGE_HEADER,
};
use sg_proto::{SuiKind, SuiOpen};
use support::{
    header, refusal, Answer, Browser, TempDir, TestPlatform, ADMIN_TOKEN, AUDIENCE, START,
};

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;
const EVENTS: &str = "/api/v1/spaces/cantina/events";

fn space(space_id: &str, opening: Opening) -> SpaceConfig {
    SpaceConfig {
        space_id: space_id.into(),
        node_id: "node-1".into(),
        name: format!("The {space_id}"),
        blurb: "Live music.".into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        hosted_by: Some("the-long-table".into()),
        schedulers: vec!["mirren".into(), "sorrel".into()],
        opening,
        access: Access::Public,
        listed: true,
        tags: vec!["entertainers".into()],
    }
}

async fn platform_with(spaces: Vec<SpaceConfig>) -> TestPlatform {
    let configure = |config: &mut Config| config.spaces = spaces;
    let live = |app: &mut App| app.spaces = app.live.clone();
    TestPlatform::start_with(SqliteStore::in_memory().unwrap(), configure, live).await
}

/// A cantina that opens for its dates.
async fn platform() -> TestPlatform {
    platform_with(vec![space("cantina", Opening::Scheduled)]).await
}

/// `node-1` reports these Spaces and how many visitors each has. `seq` has to rise.
fn report(platform: &TestPlatform, seq: u64, rooms: &[(&str, u32)]) {
    report_with(platform, seq, rooms, &[]);
}

/// The same from a node that also says who is there, by galaxy and character ID.
fn report_with(platform: &TestPlatform, seq: u64, rooms: &[(&str, u32)], who: &[(&str, &str)]) {
    report_sent(platform, seq, platform.app.clock.now(), rooms, who);
}

/// The same from a node whose clock said `sent_at` when it looked, and whose report arrives now.
fn report_sent(
    platform: &TestPlatform,
    seq: u64,
    sent_at: u64,
    rooms: &[(&str, u32)],
    who: &[(&str, &str)],
) {
    let now = platform.app.clock.now();
    let key = presence_key(platform);
    let marks = |space_id: &str| {
        let marks = who
            .iter()
            .map(|(galaxy, character)| key.mark("boot", seq, space_id, galaxy, character));
        marks.collect()
    };
    let spaces = rooms.iter().map(|(space_id, visitors)| HostedSpace {
        space_id: (*space_id).into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        visitors: *visitors,
        max_visitors: 64,
        galaxies: ["lowlight".to_owned()].into(),
        requirements: SpaceRequirements::new([SYS_SPATIAL_V1], []),
        present: marks(space_id),
    });
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: "boot".into(),
        seq,
        sent_at_unix: sent_at,
        spaces: spaces.collect(),
    };
    let live = &platform.app.live;
    live.accept(heartbeat.clone(), now).unwrap();
    live.count_hosted_nights(&heartbeat, key, now).unwrap();
}

/// What `node-1` marks its visitors with.
fn presence_key(platform: &TestPlatform) -> &PresenceKey {
    platform.app.secrets.presence_key("node-1").unwrap()
}

async fn signed_up(platform: &TestPlatform, handle: &str) -> Browser {
    let mut browser = platform.browser();
    browser.sign_up(handle).await;
    browser
}

async fn add_date(browser: &mut Browser, starts_at: u64, ends_at: u64) -> Answer {
    let when = json!({"starts_at_unix": starts_at, "ends_at_unix": ends_at});
    browser.post(EVENTS, when).await
}

/// Adds a date that must be accepted, and returns its ID.
async fn date(browser: &mut Browser, starts_at: u64, ends_at: u64) -> String {
    let answer = add_date(browser, starts_at, ends_at).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    let event: Value = answer.json();
    assert_eq!(event["starts_at_unix"], starts_at);
    assert_eq!(event["ends_at_unix"], ends_at);
    event["event_id"].as_str().unwrap().to_owned()
}

async fn rows(platform: &TestPlatform, query: &str) -> Vec<SpaceRow> {
    let address = format!("/api/v1/spaces{query}");
    platform.browser().get(&address).await.ok().json()
}

fn ids(rows: &[SpaceRow]) -> Vec<&str> {
    rows.iter().map(|row| row.space_id.as_str()).collect()
}

async fn act_for(platform: &TestPlatform, galaxy: &str, method: Method, path: &str) -> Answer {
    let headers = platform.adapter_headers(galaxy);
    platform
        .browser()
        .send_with(method, path, headers, None)
        .await
}

/// Puts what a galaxy chose.
async fn choose(platform: &TestPlatform, galaxy: &str, path: &str, choice: Value) {
    let headers = platform.adapter_headers(galaxy);
    let answer = platform
        .browser()
        .send_with(Method::PUT, path, headers, Some(choice))
        .await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT, "{}", answer.body);
}

async fn approve(platform: &TestPlatform, galaxy: &str, space_id: &str) {
    let path = format!("/api/v1/origin/spaces/{space_id}/entry");
    choose(platform, galaxy, &path, json!({"rule": "allow"})).await;
}

/// Lists a guild under the slug of its name.
async fn found(owner: &mut Browser, name: &str, tags: &[&str]) {
    let guild = json!({ "name": name, "kind": "guild", "tags": tags });
    owner.post("/api/v1/communities", guild).await.ok();
}

// --------------------------------------------------------------- The list

#[tokio::test]
async fn open_spaces_come_first_then_those_with_a_date_then_the_rest() {
    let always = |space_id| space(space_id, Opening::Always);
    let platform = platform_with(vec![
        always("dark"),
        always("later"),
        always("sooner"),
        always("open"),
        SpaceConfig {
            tags: vec!["pilots".into()],
            ..always("hangar")
        },
    ])
    .await;
    let mut mirren = signed_up(&platform, "mirren").await;
    found(&mut mirren, "The Long Table", &[]).await;
    for (space_id, starts_at) in [("later", START + DAY), ("sooner", START + HOUR)] {
        let when = json!({"starts_at_unix": starts_at, "ends_at_unix": starts_at + HOUR});
        let events = format!("/api/v1/spaces/{space_id}/events");
        mirren.post(&events, when).await.ok();
    }
    report(&platform, 1, &[("open", 0), ("hangar", 2)]);

    let listed = rows(&platform, "").await;
    assert_eq!(ids(&listed), ["open", "hangar", "sooner", "later", "dark"]);
    assert!(matches!(
        listed[0].status,
        SpaceStatus::Open { visitors: 0, .. }
    ));
    assert!(matches!(listed[2].status, SpaceStatus::Scheduled { .. }));
    assert_eq!(listed[4].status, SpaceStatus::Offline);
    let host = listed[0].hosted_by.as_ref().unwrap();
    assert_eq!(
        (&*host.slug, &*host.name),
        ("the-long-table", "The Long Table")
    );
    assert!(listed.iter().all(|row| row.entry.is_none()));

    let tagged = rows(&platform, "?tag=entertainers").await;
    assert_eq!(ids(&tagged), ["open", "sooner", "later", "dark"]);
    assert_eq!(ids(&rows(&platform, "?tag=pilots").await), ["hangar"]);
    assert!(rows(&platform, "?tag=crafting").await.is_empty());
}

#[tokio::test]
async fn visitors_are_never_counted_by_galaxy() {
    let platform = platform_with(vec![space("cantina", Opening::Always)]).await;
    report(&platform, 1, &[("cantina", 18)]);
    for address in ["/api/v1/spaces", "/api/v1/spaces/cantina"] {
        let answer = platform.browser().get(address).await.ok();
        let row: Value = answer.json();
        let row = if row.is_array() { &row[0] } else { &row };
        assert_eq!(
            row["status"],
            json!({
                "kind": "open",
                "visitors": 18,
                "max_visitors": 64,
                "galaxies": ["lowlight"],
            })
        );
    }
}

#[tokio::test]
async fn one_space_is_shown_with_its_dates() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    let second = date(&mut mirren, START + 2 * DAY, START + 2 * DAY + HOUR).await;
    let first = date(&mut mirren, START + DAY, START + DAY + HOUR).await;

    let detail = platform.browser().get("/api/v1/spaces/cantina").await.ok();
    let detail: Value = detail.json();
    assert_eq!(detail["name"], "The cantina");
    assert_eq!(detail["status"]["event_id"], *first);
    let dates = detail["dates"].as_array().unwrap();
    let ids: Vec<&Value> = dates.iter().map(|date| &date["event_id"]).collect();
    assert_eq!(ids, [&json!(first), &json!(second)]);
    // Who added it is nobody's business.
    assert_eq!(dates[0].as_object().unwrap().len(), 3);

    let next = platform.app.live.next_date("cantina", START).unwrap();
    assert_eq!(next, Some(START + DAY));
    let next = platform.app.live.next_date("cantina", START + DAY).unwrap();
    assert_eq!(next, Some(START + 2 * DAY));

    let unknown = platform.browser().get("/api/v1/spaces/nowhere").await;
    assert_eq!(unknown.error(), refusal(404, "unknown_space"));
}

// ------------------------------------------------------------- Way in

/// `node-1` reports what each of these Spaces requires.
fn report_requiring(platform: &TestPlatform, seq: u64, spaces: &[(&str, SpaceRequirements)]) {
    let spaces = spaces.iter().map(|(space_id, requirements)| HostedSpace {
        space_id: (*space_id).into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        visitors: 0,
        max_visitors: 64,
        galaxies: Default::default(),
        requirements: requirements.clone(),
        present: Default::default(),
    });
    let now = platform.app.clock.now();
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: "boot".into(),
        seq,
        sent_at_unix: now,
        spaces: spaces.collect(),
    };
    platform.app.live.accept(heartbeat, now).unwrap();
}

/// Rooms with different requirements: `plain`, `pinned`, `streamed` and `strict`.
fn demanding() -> Vec<(&'static str, SpaceRequirements)> {
    let manifest = SignedManifestRef::new("https://assets.example/m.json", "c2ln").unwrap();
    let classic = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    let needs = |pack| SpaceRequirements::new([SYS_SPATIAL_V1], [pack]);
    vec![
        ("plain", needs(classic.clone())),
        ("pinned", needs(classic.with_catalog_hash("sha256:1"))),
        (
            "streamed",
            needs(AssetPackRequirement::streamable(STAGE, manifest)),
        ),
        (
            "strict",
            SpaceRequirements::new(
                ["sg.server.script.dance.v1", "sg.shared.capability.music.v1"],
                [AssetPackRequirement::local(STAGE)],
            ),
        ),
    ]
}

const STAGE: &str = "sg.shared.assets.stage.v1";

fn lacking(requirements: &[&str], asset_packs: &[&str]) -> EntryVerdict {
    EntryVerdict::Unsupported {
        galaxy: MissingSupport {
            requirements: requirements.iter().map(|id| (*id).into()).collect(),
            asset_packs: asset_packs.iter().map(|id| (*id).into()).collect(),
        },
        client: MissingSupport::default(),
    }
}

#[tokio::test]
async fn a_galaxy_sees_whether_its_players_can_enter() {
    let always = |space_id| space(space_id, Opening::Always);
    let ids = ["plain", "pinned", "streamed", "strict", "new", "denied"];
    let platform = platform_with(ids.map(always).into()).await;
    for space_id in &ids[..5] {
        approve(&platform, "lowlight", space_id).await;
    }
    report_requiring(&platform, 1, &demanding());
    let entry = async || {
        let rows = rows(&platform, "?galaxy=lowlight").await;
        ids.map(|id| {
            let row = rows.iter().find(|row| row.space_id == id).unwrap();
            row.entry.clone().unwrap()
        })
    };
    let configured = [
        EntryVerdict::CanEnter,
        EntryVerdict::DependsOnClient {
            asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
        },
        lacking(&[], &[STAGE]),
        lacking(
            &["sg.server.script.dance.v1", "sg.shared.capability.music.v1"],
            &[STAGE],
        ),
        EntryVerdict::Unknown,
        EntryVerdict::NotApproved,
    ];
    assert_eq!(entry().await, configured);

    // What the adapter sends replaces the configuration, and the last one counts.
    let mut lowlight = platform.browser();
    for (supports, streamed) in [
        (
            vec![SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1],
            EntryVerdict::CanEnter,
        ),
        (vec![SYS_SPATIAL_V1], lacking(&[], &[STAGE])),
    ] {
        let support = json!({
            "supports": supports,
            "asset_packs": [ASSETS_CLASSIC_BASE_V1],
        });
        let headers = platform.adapter_headers("lowlight");
        let path = "/api/v1/origin/support";
        let answer = lowlight
            .send_with(Method::PUT, path, headers, Some(support))
            .await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT);
        assert_eq!(entry().await[2], streamed);
    }

    // Another galaxy allows nothing by default.
    let tidewater = rows(&platform, "?galaxy=tidewater").await;
    assert!(tidewater
        .iter()
        .all(|row| row.entry == Some(EntryVerdict::NotApproved)));
    let nobody = platform
        .browser()
        .get("/api/v1/spaces?galaxy=nowhere")
        .await;
    assert_eq!(nobody.error(), refusal(400, "invalid_request"));
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Terminals leave out what a galaxy lacks something for, so the operator reads why, once.
#[tokio::test]
async fn the_log_names_what_keeps_a_space_off_the_terminals_of_a_galaxy() {
    let always = |space_id| space(space_id, Opening::Always);
    let all = ["plain", "strict", "denied", "terminal_blocked"]
        .map(always)
        .to_vec();
    let platform = platform_with(all).await;
    for space_id in ["plain", "strict", "terminal_blocked"] {
        approve(&platform, "lowlight", space_id).await;
    }
    choose(
        &platform,
        "lowlight",
        "/api/v1/origin/spaces/terminal_blocked/terminal",
        json!({"rule": "block"}),
    )
    .await;
    let mut rooms = demanding();
    let req = rooms[3].1.clone();
    rooms.push(("denied", req.clone()));
    rooms.push(("terminal_blocked", req));
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    {
        let _guard = tracing::subscriber::set_default(subscriber);
        report_requiring(&platform, 1, &rooms);
        report_requiring(&platform, 2, &rooms);
    }
    let captured = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let warnings: Vec<_> = captured
        .lines()
        .filter(|line| line.contains("terminals leave it out"))
        .collect();
    // Only `strict` is shown on terminals; `denied` and `terminal_blocked` are not.
    assert_eq!(warnings.len(), 1, "{captured}");
    for named in [
        "galaxy_id=\"lowlight\"",
        "space_id=\"strict\"",
        "sg.server.script.dance.v1, sg.shared.capability.music.v1, sg.shared.assets.stage.v1",
    ] {
        assert!(warnings[0].contains(named), "{captured}");
    }

    // Approving `denied` later reevaluates it and logs why terminals still leave it out.
    let after = Log::default();
    let writer = after.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    approve(&platform, "lowlight", "denied").await;
    drop(_guard);
    let after = String::from_utf8(after.0.lock().unwrap().clone()).unwrap();
    assert!(
        after
            .lines()
            .any(|line| line.contains("terminals leave it out")
                && line.contains("space_id=\"denied\"")),
        "expected warning when approving previously denied space: {after}"
    );
}

/// The creator and the owner of a galaxy see the same missing names as its players do, before any of
/// them tries the door.
#[tokio::test]
async fn creators_and_galaxy_owners_see_what_is_missing() {
    let platform = platform_with(vec![
        space("strict", Opening::Always),
        space("new", Opening::Always),
    ])
    .await;
    approve(&platform, "lowlight", "strict").await;
    let [.., strict] = &demanding()[..] else {
        unreachable!()
    };
    report_requiring(&platform, 1, std::slice::from_ref(strict));
    // Nobody has to wait for the Space to be open to learn this.
    platform.advance(DAY);
    let missing = lacking(
        &["sg.server.script.dance.v1", "sg.shared.capability.music.v1"],
        &[STAGE],
    );
    let requires = RequirementNames::from(&strict.1);

    let mut creator = platform.browser();
    let reach = creator.get("/api/v1/spaces/strict/galaxies").await;
    let reach: SpaceReach = reach.ok().json();
    assert_eq!(reach.requires, Some(requires.clone()));
    assert_eq!(reach.galaxies.len(), platform.app.config.galaxies.len());
    for galaxy in reach.galaxies {
        assert_eq!(galaxy.allowed, galaxy.galaxy_id == "lowlight");
        assert_eq!(galaxy.support, missing);
    }
    let new = creator.get("/api/v1/spaces/new/galaxies").await;
    let new: SpaceReach = new.ok().json();
    assert_eq!(new.requires, None);
    assert_eq!(new.galaxies[0].support, EntryVerdict::Unknown);

    let owned = act_for(&platform, "tidewater", Method::GET, "/api/v1/origin/spaces").await;
    let owned: Vec<OriginSpace> = owned.ok().json();
    assert_eq!(owned.len(), 2);
    assert_eq!(
        owned[0],
        OriginSpace {
            space_id: "strict".into(),
            name: "The strict".into(),
            requires: Some(requires),
            allowed: false,
            entry_rule: None,
            on_terminals: false,
            terminal_rule: None,
            support: missing,
        }
    );
    let nobody = platform.browser().get("/api/v1/origin/spaces").await;
    assert_eq!(nobody.error(), refusal(401, "invalid_adapter_token"));
    let nowhere = creator.get("/api/v1/spaces/nowhere/galaxies").await;
    assert_eq!(nowhere.error(), refusal(404, "unknown_space"));
}

#[tokio::test]
async fn an_entry_rule_can_be_set_and_cleared() {
    let platform = platform_with(vec![space("cantina", Opening::Always)]).await;
    report_requiring(&platform, 1, &[("cantina", SpaceRequirements::default())]);
    let entry = async || {
        let rows = rows(&platform, "?galaxy=lowlight").await;
        rows[0].entry.clone().unwrap()
    };
    let path = "/api/v1/origin/spaces/cantina/entry";
    assert_eq!(entry().await, EntryVerdict::NotApproved);
    // Repeating either changes nothing.
    for _ in 0..2 {
        approve(&platform, "lowlight", "cantina").await;
        assert_eq!(entry().await, EntryVerdict::CanEnter);
    }
    for _ in 0..2 {
        let answer = act_for(&platform, "lowlight", Method::DELETE, path).await;
        assert_eq!(answer.status, StatusCode::NO_CONTENT);
        assert_eq!(entry().await, EntryVerdict::NotApproved);
    }
    let nowhere = "/api/v1/origin/spaces/nowhere/entry";
    let answer = act_for(&platform, "lowlight", Method::DELETE, nowhere).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
}

#[tokio::test]
async fn each_galaxy_chooses_its_own_default() {
    let platform = platform_with(vec![
        space("cantina", Opening::Always),
        space("market", Opening::Always),
    ])
    .await;
    report(&platform, 1, &[("cantina", 0), ("market", 0)]);
    let enterable = async |galaxy: &str| {
        let rows = rows(&platform, &format!("?galaxy={galaxy}")).await;
        let mut open: Vec<String> = rows
            .into_iter()
            .filter(|row| row.entry == Some(EntryVerdict::CanEnter))
            .map(|row| row.space_id)
            .collect();
        open.sort();
        open
    };
    const POLICY: &str = "/api/v1/origin/policy";
    let policy: GalaxyPolicy = act_for(&platform, "lowlight", Method::GET, POLICY)
        .await
        .ok()
        .json();
    assert_eq!(policy, GalaxyPolicy::default());

    // Lowlight lets everything in but what it blocks. Tidewater still lets in only what it allows.
    let default_allow = json!({"entry": "default_allow", "terminal": "default_allow"});
    choose(&platform, "lowlight", POLICY, default_allow).await;
    assert_eq!(enterable("lowlight").await, ["cantina", "market"]);
    assert!(enterable("tidewater").await.is_empty());
    let market = "/api/v1/origin/spaces/market/entry";
    choose(&platform, "lowlight", market, json!({"rule": "block"})).await;
    choose(&platform, "tidewater", market, json!({"rule": "allow"})).await;
    assert_eq!(enterable("lowlight").await, ["cantina"]);
    assert_eq!(enterable("tidewater").await, ["market"]);

    // A rule outlives the default that it was an exception to.
    let default_deny = json!({"entry": "default_deny", "terminal": "default_allow"});
    choose(&platform, "lowlight", POLICY, default_deny).await;
    assert!(enterable("lowlight").await.is_empty());

    let nonsense = json!({"entry": "sometimes", "terminal": "default_allow"});
    let headers = platform.adapter_headers("lowlight");
    let answer = platform
        .browser()
        .send_with(Method::PUT, POLICY, headers, Some(nonsense))
        .await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
}

/// What the terminals of a galaxy show, as its Origin Adapter asks for it.
async fn on_terminals(platform: &TestPlatform, galaxy: &str) -> Vec<SpaceRow> {
    let client = PlatformClient::new(&platform.public_url)
        .unwrap()
        .with_adapter_token(galaxy, platform.adapter_token(galaxy));
    client.terminal_spaces().await.unwrap()
}

/// The `cantina` that everyone sees, a `backroom` that is not listed and a `den` for the guild
/// [`GUILD`]. Lowlight lets its players enter each of them.
async fn with_private_rooms() -> TestPlatform {
    let platform = platform_with(vec![
        space("cantina", Opening::Always),
        SpaceConfig {
            listed: false,
            ..space("backroom", Opening::Always)
        },
        SpaceConfig {
            access: Access::Guild { slug: GUILD.into() },
            ..space("den", Opening::Always)
        },
    ])
    .await;
    let [.., strict] = &demanding()[..] else {
        unreachable!()
    };
    let rooms = ["cantina", "backroom", "den"].map(|id| (id, strict.1.clone()));
    report_requiring(&platform, 1, &rooms);
    for space_id in ["cantina", "backroom", "den"] {
        approve(&platform, "lowlight", space_id).await;
    }
    platform
}

/// The guild `77` on Lowlight is a chapter of it.
const GUILD: &str = "the-long-table";

#[tokio::test]
async fn what_a_private_space_needs_is_not_for_everyone() {
    let platform = with_private_rooms().await;
    let mut anyone = platform.browser();
    let mut other = signed_up(&platform, "brannoc").await;
    for reader in [&mut anyone, &mut other] {
        let open = reader.get("/api/v1/spaces/cantina/galaxies").await.ok();
        assert!(open.json::<SpaceReach>().requires.is_some());
        // The answer is that for a Space that does not exist.
        let nowhere = reader.get("/api/v1/spaces/nowhere/galaxies").await;
        assert_eq!(nowhere.error(), refusal(404, "unknown_space"));
        for space_id in ["backroom", "den"] {
            let path = format!("/api/v1/spaces/{space_id}/galaxies");
            let hidden = reader.get(&path).await;
            assert_eq!(
                (hidden.status, hidden.body),
                (nowhere.status, nowhere.body.clone()),
                "{space_id}"
            );
        }
    }

    // Nor does a public read say how a galaxy decided about it or what is missing there.
    let listed = rows(&platform, "?galaxy=lowlight").await;
    assert_eq!(ids(&listed), ["cantina", "den"]);
    assert!(listed[0].entry.is_some());
    assert_eq!(listed[1].entry, None);
    for space_id in ["backroom", "den"] {
        let path = format!("/api/v1/spaces/{space_id}?galaxy=lowlight");
        let row: SpaceRow = anyone.get(&path).await.ok().json();
        assert_eq!(row.entry, None, "{space_id}");
    }
}

#[tokio::test]
async fn hosts_guild_members_and_the_operator_see_what_a_private_space_needs() {
    let platform = with_private_rooms().await;
    let sees = async |reader: &mut Browser, headers: HeaderMap| {
        let mut seen = Vec::new();
        for space_id in ["backroom", "den"] {
            let path = format!("/api/v1/spaces/{space_id}/galaxies");
            let answer = reader
                .send_with(Method::GET, &path, headers.clone(), None)
                .await;
            if answer.status.is_success() {
                assert_eq!(answer.headers["cache-control"], "no-store");
                let reach: SpaceReach = answer.json();
                assert!(reach.requires.is_some());
                assert!(reach.galaxies.iter().any(|galaxy| galaxy.allowed));
                seen.push(space_id);
            } else {
                assert_eq!(answer.error(), refusal(404, "unknown_space"));
            }
        }
        seen
    };
    let nothing = HeaderMap::new;

    let mut operator = nothing();
    let token = format!("Bearer {ADMIN_TOKEN}");
    operator.insert("authorization", header(&token));
    let everything = ["backroom", "den"];
    assert_eq!(sees(&mut platform.browser(), operator).await, everything);
    let mut wrong = nothing();
    wrong.insert("authorization", header("Bearer guess"));
    assert!(sees(&mut platform.browser(), wrong).await.is_empty());
    // An Origin Adapter reads its own list. This route is for people.
    let adapter = platform.adapter_headers("lowlight");
    assert!(sees(&mut platform.browser(), adapter).await.is_empty());

    let mut mirren = signed_up(&platform, "mirren").await;
    assert_eq!(sees(&mut mirren, nothing()).await, everything);
    // Whoever takes over a scheduler's name is not the scheduler.
    mirren.delete("/api/v1/me").await.ok();
    let mut taker = signed_up(&platform, "mirren").await;
    assert!(sees(&mut taker, nothing()).await.is_empty());

    let mut member = signed_up(&platform, "brannoc").await;
    assert!(sees(&mut member, nothing()).await.is_empty());
    platform.link(&member, "lowlight", "ll-brannoc", "Brannoc");
    assert!(sees(&mut member, nothing()).await.is_empty());
    // The same guild ID is another guild on another galaxy.
    platform.link_member(&member, "northstar", "ns-brannoc", "Brannoc", Some("77"));
    assert!(sees(&mut member, nothing()).await.is_empty());
    platform.link_member(&member, "tidewater", "tw-brannoc", "Brannoc", Some("77"));
    assert_eq!(sees(&mut member, nothing()).await, ["den"]);
}

/// Nothing tells the Platform that a character left its guild, so what its galaxy said about it holds
/// for an hour.
#[tokio::test]
async fn a_stale_guild_link_does_not_show_what_the_guilds_space_needs() {
    const DEN: &str = "/api/v1/spaces/den/galaxies";
    let platform = with_private_rooms().await;
    let mut member = signed_up(&platform, "brannoc").await;
    let link = |member: &Browser, guild: Option<&str>| {
        platform.link_member(member, "lowlight", "ll-brannoc", "Brannoc", guild);
    };
    link(&member, Some("77"));
    platform.advance(HOUR - 1);
    member.get(DEN).await.ok();
    platform.advance(1);
    let refused = refusal(404, "unknown_space");
    assert_eq!(member.get(DEN).await.error(), refused);
    // A link to another galaxy says nothing about this one.
    platform.link(&member, "tidewater", "tw-brannoc", "Brannoc");
    assert_eq!(member.get(DEN).await.error(), refused);

    // The galaxy confirms it again, and then says that the character has left.
    link(&member, Some("77"));
    member.get(DEN).await.ok();
    link(&member, None);
    assert_eq!(member.get(DEN).await.error(), refused);
}

#[tokio::test]
async fn a_closed_galaxy_vouches_for_no_guild_member() {
    let configure = |config: &mut Config| {
        config.spaces = vec![SpaceConfig {
            access: Access::Guild { slug: GUILD.into() },
            ..space("den", Opening::Always)
        }];
        let mut galaxies = config.galaxies.iter_mut();
        let lowlight = galaxies.find(|galaxy| galaxy.galaxy_id == "lowlight");
        lowlight.unwrap().status = GalaxyStatus::Closed;
    };
    let store = SqliteStore::in_memory().unwrap();
    let platform = TestPlatform::start_with(store, configure, |app| {
        app.spaces = app.live.clone();
    })
    .await;
    let mut member = signed_up(&platform, "brannoc").await;
    for (galaxy, sees) in [("lowlight", false), ("tidewater", true)] {
        platform.link_member(&member, galaxy, "brannoc", "Brannoc", Some("77"));
        let answer = member.get("/api/v1/spaces/den/galaxies").await;
        assert_eq!(answer.status.is_success(), sees, "{galaxy}");
    }
}

#[tokio::test]
async fn only_a_galaxy_sees_what_its_terminals_show_beyond_the_website() {
    let platform = with_private_rooms().await;
    // A terminal leaves out what its galaxy does not support.
    let everything = ["backroom", "cantina", "den"];
    let simple = SpaceRequirements::new([SYS_SPATIAL_V1], []);
    report_requiring(&platform, 2, &everything.map(|id| (id, simple.clone())));
    let mut anyone = platform.browser();
    for path in [
        "/api/v1/spaces?on=terminal&galaxy=lowlight",
        "/api/v1/terminal/spaces?galaxy=lowlight",
    ] {
        let shown = anyone.get(path).await.ok();
        assert!(shown.body.contains("The cantina"), "{path}");
        for hidden in ["The backroom", "The den"] {
            assert!(!shown.body.contains(hidden), "{path}: {hidden}");
        }
    }

    const LIST: &str = "/api/v1/origin/terminal/spaces";
    let nobody = anyone.get(LIST).await;
    assert_eq!(nobody.error(), refusal(401, "invalid_adapter_token"));
    let shown = on_terminals(&platform, "lowlight").await;
    let mut names = ids(&shown);
    names.sort_unstable();
    assert_eq!(names, everything);
    assert!(shown.iter().all(|row| row.entry.is_some()));
    // One galaxy learns nothing about the terminals of another.
    assert!(on_terminals(&platform, "tidewater").await.is_empty());

    let den = "/api/v1/origin/spaces/den/terminal";
    choose(&platform, "lowlight", den, json!({"rule": "block"})).await;
    let shown = on_terminals(&platform, "lowlight").await;
    assert!(!ids(&shown).contains(&"den"));
}

/// The galaxy lets everything in but the rivals, or nothing at all, and changes between the two in one
/// step. So it never lets the rivals in, and whoever reads the default from before a change and the
/// rules from after it would.
#[test]
fn a_change_of_policy_is_never_seen_half_done() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let store = SqliteStore::open(&path).unwrap();
    let config = support::config("https://platform.example.org");
    let done = AtomicBool::new(false);
    let mut seen = BTreeSet::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let db = Connection::open(&path).unwrap();
            db.busy_timeout(Duration::from_secs(5)).unwrap();
            db.pragma_update(None, "synchronous", "OFF").unwrap();
            while !done.load(Ordering::Relaxed) {
                for change in [
                    "BEGIN IMMEDIATE;
                     REPLACE INTO galaxy_support VALUES ('lowlight', '{\"supports\": [\"sg.shared.capability.a.v1\"]}');
                     REPLACE INTO galaxy_policies VALUES ('lowlight', 'default_allow', 'default_allow');
                     REPLACE INTO space_rules VALUES ('lowlight', 'entry', 'rivals', 'block');
                     REPLACE INTO space_rules VALUES ('lowlight', 'terminal', 'rivals', 'block');
                     COMMIT;",
                    "BEGIN IMMEDIATE;
                     REPLACE INTO galaxy_support VALUES ('lowlight', '{\"supports\": []}');
                     REPLACE INTO galaxy_policies VALUES ('lowlight', 'default_deny', 'default_deny');
                     DELETE FROM space_rules;
                     COMMIT;",
                ] {
                    db.execute_batch(change).unwrap();
                }
            }
        });
        let started = Instant::now();
        let mut torn = 0;
        while started.elapsed() < Duration::from_secs(1) {
            let standing = Standing::load(&config, &store, "lowlight").unwrap();
            torn += u32::from(standing.allows("rivals"));
            let now = store.policy_snapshot("lowlight").unwrap();
            let policy = now.policy.unwrap_or_default();
            let state = [
                now.support
                    .is_some_and(|support| !support.supports.is_empty()),
                policy.entry == DefaultPolicy::DefaultAllow,
                !now.entry_rules.is_empty(),
                !now.terminal_rules.is_empty(),
            ];
            seen.insert(state);
        }
        done.store(true, Ordering::Relaxed);
        assert_eq!(torn, 0);
    });
    assert_eq!(seen, [[false; 4], [true; 4]].into());
}

#[tokio::test]
async fn terminals_and_the_website_are_separate_choices() {
    let platform = platform_with(vec![
        space("cantina", Opening::Always),
        SpaceConfig {
            listed: false,
            ..space("backroom", Opening::Always)
        },
        space("market", Opening::Always),
    ])
    .await;
    report(
        &platform,
        1,
        &[("cantina", 0), ("backroom", 0), ("market", 0)],
    );
    for space_id in ["cantina", "backroom"] {
        approve(&platform, "lowlight", space_id).await;
    }
    let on_terminals = async || on_terminals(&platform, "lowlight").await;

    // The website does not list the back room, and Lowlight's players cannot enter the market.
    assert_eq!(ids(&rows(&platform, "").await), ["cantina", "market"]);
    assert_eq!(ids(&on_terminals().await), ["cantina", "backroom"]);
    assert!(self::on_terminals(&platform, "tidewater").await.is_empty());
    // Whoever has its address still finds the back room.
    platform.browser().get("/api/v1/spaces/backroom").await.ok();

    // Off the terminals, and still open to Lowlight's players and on the website.
    let cantina = "/api/v1/origin/spaces/cantina/terminal";
    choose(&platform, "lowlight", cantina, json!({"rule": "block"})).await;
    assert_eq!(ids(&on_terminals().await), ["backroom"]);
    let listed = rows(&platform, "?galaxy=lowlight").await;
    assert_eq!(listed[0].entry, Some(EntryVerdict::CanEnter));

    // With nothing on terminals by default, only what is allowed there shows.
    let quiet = json!({"entry": "default_deny", "terminal": "default_deny"});
    choose(&platform, "lowlight", "/api/v1/origin/policy", quiet).await;
    assert!(on_terminals().await.is_empty());
    choose(&platform, "lowlight", cantina, json!({"rule": "allow"})).await;
    assert_eq!(ids(&on_terminals().await), ["cantina"]);

    let nowhere = platform.browser().get("/api/v1/spaces?on=terminal").await;
    assert_eq!(nowhere.error(), refusal(400, "invalid_request"));
}

#[tokio::test]
async fn what_a_space_requires_is_known_after_a_restart() {
    let directory = TempDir::new();
    let path = directory.path("platform.sqlite");
    let start = async || {
        let configure = |config: &mut Config| {
            config.spaces = vec![space("strict", Opening::Always)];
            config.galaxies[0].policy.entry = DefaultPolicy::DefaultAllow;
        };
        let live = |app: &mut App| app.spaces = app.live.clone();
        TestPlatform::start_with(SqliteStore::open(&path).unwrap(), configure, live).await
    };
    let first = start().await;
    let [.., strict] = &demanding()[..] else {
        unreachable!()
    };
    report_requiring(&first, 1, std::slice::from_ref(strict));
    first.stop().await;

    let second = start().await;
    let row = rows(&second, "?galaxy=lowlight").await.remove(0);
    assert_eq!(row.status, SpaceStatus::Offline);
    let missing = lacking(
        &["sg.server.script.dance.v1", "sg.shared.capability.music.v1"],
        &[STAGE],
    );
    assert_eq!(row.entry, Some(missing));
}

#[tokio::test]
async fn a_closed_galaxy_can_enter_nothing() {
    let store = SqliteStore::in_memory().unwrap();
    let configure = |config: &mut Config| {
        config.spaces = vec![space("cantina", Opening::Always)];
        config.galaxies[0].status = GalaxyStatus::Closed;
        config.galaxies[0].policy.entry = DefaultPolicy::DefaultAllow;
    };
    let live = |app: &mut App| app.spaces = app.live.clone();
    let platform = TestPlatform::start_with(store, configure, live).await;
    let galaxy_id = platform.app.config.galaxies[0].galaxy_id.clone();
    let rows = rows(&platform, &format!("?galaxy={galaxy_id}")).await;
    assert_eq!(rows[0].entry, Some(EntryVerdict::NotApproved));
    let on_terminals = platform.app.live.terminal_rows(&galaxy_id, START).unwrap();
    assert!(on_terminals.is_empty());
}

/// Every page of the list, one Space at a time.
async fn pages(platform: &TestPlatform, query: &str) -> Vec<String> {
    let mut address = format!("/api/v1/spaces?limit=1{query}");
    let mut found = Vec::new();
    loop {
        let answer = platform.browser().get(&address).await.ok();
        let page: Vec<SpaceRow> = answer.json();
        assert_eq!(page.len(), 1, "{address}");
        found.push(page[0].space_id.clone());
        let Some(next) = answer.headers.get(NEXT_PAGE_HEADER) else {
            return found;
        };
        address = format!(
            "/api/v1/spaces?limit=1{query}&before={}",
            next.to_str().unwrap()
        );
    }
}

#[tokio::test]
async fn the_list_comes_in_pages() {
    let mut spaces: Vec<SpaceConfig> = (0..60)
        .map(|number| space(&format!("room-{number:02}"), Opening::Always))
        .collect();
    spaces[7].tags = vec!["pilots".into()];
    spaces[9].tags = vec!["pilots".into()];
    let platform = platform_with(spaces).await;
    let mut mirren = signed_up(&platform, "mirren").await;
    for (space_id, starts_at) in [("room-50", START + DAY), ("room-51", START + HOUR)] {
        let when = json!({"starts_at_unix": starts_at, "ends_at_unix": starts_at + HOUR});
        let events = format!("/api/v1/spaces/{space_id}/events");
        mirren.post(&events, when).await.ok();
    }
    report(&platform, 1, &[("room-59", 1), ("room-09", 1)]);

    let everything = pages(&platform, "").await;
    assert_eq!(everything.len(), 60);
    let front = ["room-09", "room-59", "room-51", "room-50", "room-00"];
    assert_eq!(everything[..5], front);
    assert_eq!(
        pages(&platform, "&tag=pilots").await,
        ["room-09", "room-07"]
    );

    // A page holds 50 unless less is asked for, and never more.
    for query in ["", "?limit=50", "?limit=1000"] {
        let address = format!("/api/v1/spaces{query}");
        let answer = platform.browser().get(&address).await.ok();
        assert!(answer.headers.contains_key(NEXT_PAGE_HEADER), "{query}");
        let page: Vec<SpaceRow> = answer.json();
        assert_eq!(ids(&page), everything[..50], "{query}");
    }
    for (query, code) in [
        ("limit=0", "invalid_request"),
        ("before=nonsense", "invalid_cursor"),
    ] {
        let address = format!("/api/v1/spaces?{query}");
        let answer = platform.browser().get(&address).await;
        assert_eq!(answer.error(), refusal(400, code), "{query}");
    }

    // The client that Origin Adapters use reads them all.
    let client = PlatformClient::new(&platform.public_url).unwrap();
    let listed = client.spaces(None).await.unwrap();
    assert_eq!(ids(&listed), everything);
}

#[tokio::test]
async fn a_space_that_opens_or_closes_between_two_pages_is_on_one_of_them() {
    let names = ["a", "b", "c", "d", "e"].map(|name| format!("room-{name}"));
    let spaces = names.iter().map(|name| space(name, Opening::Always));
    let platform = platform_with(spaces.collect()).await;
    // What is open while each page is read. Rooms move in the list in both directions.
    let open: [&[(&str, u32)]; 5] = [
        &[("room-c", 1), ("room-d", 1)],
        &[("room-d", 1), ("room-c", 1), ("room-a", 1)],
        &[],
        &[("room-a", 1), ("room-b", 1), ("room-c", 1)],
        &[("room-e", 1)],
    ];
    let mut found = Vec::new();
    let mut before = String::new();
    for (seq, rooms) in open.into_iter().enumerate() {
        report(&platform, seq as u64 + 1, rooms);
        let address = format!("/api/v1/spaces?limit=1&before={before}");
        let answer = platform.browser().get(&address).await.ok();
        let page: Vec<SpaceRow> = answer.json();
        found.extend(ids(&page).into_iter().map(str::to_owned));
        let next = answer.headers.get(NEXT_PAGE_HEADER);
        assert_eq!(next.is_some(), seq < 4, "{seq}");
        before = next.map_or(String::new(), |next| next.to_str().unwrap().to_owned());
    }
    // Each page has the first room of the list as it is then, of those that no page had.
    assert_eq!(found, ["room-c", "room-a", "room-b", "room-d", "room-e"]);
}

async fn opened_at(platform: &TestPlatform) -> Option<u64> {
    rows(platform, "").await[0].opened_at_unix
}

#[tokio::test]
async fn a_space_opened_when_it_opened_until_it_closes() {
    let platform = platform_with(vec![space("cantina", Opening::Always)]).await;
    assert_eq!(opened_at(&platform).await, None);
    for seq in 1..=4 {
        report(&platform, seq, &[("cantina", seq as u32)]);
        assert_eq!(opened_at(&platform).await, Some(START));
        platform.advance(30);
    }
    // The node says that the room is gone, and then that it is back.
    report(&platform, 5, &[]);
    assert_eq!(opened_at(&platform).await, None);
    platform.advance(10);
    report(&platform, 6, &[("cantina", 0)]);
    assert_eq!(opened_at(&platform).await, Some(START + 130));
    // The node falls silent for longer than it counts as live.
    platform.advance(60);
    assert_eq!(opened_at(&platform).await, None);
    report(&platform, 7, &[("cantina", 0)]);
    assert_eq!(opened_at(&platform).await, Some(START + 190));
}

#[tokio::test]
async fn a_scheduled_space_opened_with_the_first_of_its_dates_without_a_gap() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    for hours in [1, 2, 4] {
        date(
            &mut mirren,
            START + hours * HOUR,
            START + (hours + 1) * HOUR,
        )
        .await;
    }
    let run = Some(START + HOUR);
    let expected = [None, run, run, None, Some(START + 4 * HOUR)];
    // The node hosts the room all the time.
    for seq in 0..5 * HOUR / 30 {
        report(&platform, seq + 1, &[("cantina", 0)]);
        if seq % 20 == 0 {
            let hour = seq * 30 / HOUR;
            assert_eq!(opened_at(&platform).await, expected[hour as usize], "{seq}");
        }
        platform.advance(30);
    }
}

#[tokio::test]
async fn open_spaces_are_in_the_feed_once_however_long_reading_it_takes() {
    let spaces = ["first", "second", "third"].map(|name| space(name, Opening::Always));
    let platform = platform_with(spaces.into()).await;
    let rooms = [("first", 1), ("second", 1), ("third", 1)];
    report(&platform, 1, &rooms[..2]);
    let mut found = Vec::new();
    let mut before = String::new();
    for seq in 2.. {
        let address = format!("/api/v1/holonet?limit=1{before}");
        let answer = platform.browser().get(&address).await.ok();
        let page: Vec<Story> = answer.json();
        found.extend(page.into_iter().filter_map(|story| story.space_id));
        let Some(next) = answer.headers.get(NEXT_PAGE_HEADER) else {
            break;
        };
        before = format!("&before={}", next.to_str().unwrap());
        platform.advance(2);
        // One more opens, which is news for whoever starts to read now.
        report(&platform, seq, &rooms);
    }
    assert_eq!(found, ["second", "first"]);
    let feed: Vec<Story> = platform.browser().get("/api/v1/holonet").await.ok().json();
    let dated: Vec<(&str, u64)> = feed
        .iter()
        .map(|story| (story.space_id.as_deref().unwrap(), story.published_at_unix))
        .collect();
    let expected = [("third", START + 2), ("second", START), ("first", START)];
    assert_eq!(dated, expected);
}

#[tokio::test]
async fn a_host_is_named_as_its_listing_is_now() {
    let configured = SpaceConfig {
        tags: Vec::new(),
        ..space("cantina", Opening::Always)
    };
    let platform = platform_with(vec![configured]).await;
    report(&platform, 1, &[("cantina", 3)]);
    // The host of the Space, and the community of the story that is made from it.
    let host = async || {
        let space: Value = platform
            .browser()
            .get("/api/v1/spaces/cantina")
            .await
            .ok()
            .json();
        let listed: Vec<Value> = platform.browser().get("/api/v1/spaces").await.ok().json();
        assert_eq!(listed[0]["hosted_by"], space["hosted_by"]);
        let feed: Vec<Value> = platform.browser().get("/api/v1/holonet").await.ok().json();
        assert_eq!(feed[0]["space_id"], "cantina");
        assert_eq!(feed[0]["community"], space["hosted_by"]);
        assert_eq!(
            feed[0]["tags"].as_array().unwrap().is_empty(),
            space["hosted_by"].is_null()
        );
        space["hosted_by"].clone()
    };
    let named = |name: &str| json!({ "slug": "the-long-table", "name": name });
    assert_eq!(host().await, Value::Null, "no such listing yet");

    let mut mirren = signed_up(&platform, "mirren").await;
    found(&mut mirren, "The Long Table", &["entertainers"]).await;
    assert_eq!(host().await, named("The Long Table"));
    let rename = json!({ "name": "The Longer Table" });
    let listing = "/api/v1/communities/the-long-table";
    mirren.patch(listing, rename).await.ok();
    assert_eq!(host().await, named("The Longer Table"));

    let store = &platform.app.store;
    let hide = |hidden| {
        store
            .set_hidden(HiddenKind::Listing, "the-long-table", hidden)
            .unwrap();
    };
    hide(true);
    assert_eq!(host().await, Value::Null);
    hide(false);
    assert_eq!(host().await, named("The Longer Table"));
    mirren.delete(listing).await.ok();
    assert_eq!(host().await, Value::Null);
}

// --------------------------------------------------------------- Dates

#[tokio::test]
async fn only_schedulers_add_dates() {
    let platform = platform().await;
    let mut stranger = signed_up(&platform, "stranger").await;
    let answer = add_date(&mut stranger, START + HOUR, START + 2 * HOUR).await;
    assert_eq!(answer.error(), refusal(403, "not_a_scheduler"));

    let mut nobody = platform.browser();
    let answer = add_date(&mut nobody, START + HOUR, START + 2 * HOUR).await;
    assert_eq!(answer.error(), refusal(401, "not_signed_in"));

    let mut mirren = signed_up(&platform, "mirren").await;
    let elsewhere = "/api/v1/spaces/nowhere/events";
    let answer = mirren.post(elsewhere, json!({})).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
    date(&mut mirren, START + HOUR, START + 2 * HOUR).await;
}

#[tokio::test]
async fn whoever_takes_over_a_schedulers_handle_is_no_scheduler() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    date(&mut mirren, START + HOUR, START + 2 * HOUR).await;
    mirren.delete("/api/v1/me").await.ok();

    let mut attacker = signed_up(&platform, "mirren").await;
    let answer = add_date(&mut attacker, START + 3 * HOUR, START + 4 * HOUR).await;
    assert_eq!(answer.error(), refusal(403, "not_a_scheduler"));
    // The other scheduler still is one.
    let mut sorrel = signed_up(&platform, "sorrel").await;
    date(&mut sorrel, START + 3 * HOUR, START + 4 * HOUR).await;
}

#[tokio::test]
async fn a_date_is_one_that_a_calendar_can_show() {
    const IN_2101: u64 = 4_133_980_800; // 2101-01-01T00:00:00Z
    const LAST: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    for (starts_at, ends_at) in [
        (0, HOUR),
        (10_000_000_000_000, 10_000_000_000_000 + HOUR),
        (LAST, LAST + 1),
        (LAST + 1, LAST + HOUR),
        (i64::MAX as u64 - HOUR, i64::MAX as u64),
        (u64::MAX - HOUR, u64::MAX),
    ] {
        let answer = add_date(&mut mirren, starts_at, ends_at).await;
        assert_eq!(
            answer.error(),
            refusal(400, "invalid_request"),
            "{starts_at}"
        );
    }
    let in_2101 = date(&mut mirren, IN_2101, IN_2101 + HOUR).await;
    mirren.delete(&format!("{EVENTS}/{in_2101}")).await.ok();
    date(&mut mirren, LAST - HOUR, LAST).await;
    let calendar = "/api/v1/spaces/cantina/next.ics";
    let calendar = platform.browser().get(calendar).await.ok().body;
    assert!(
        calendar.contains("DTEND:99991231T235959Z\r\n"),
        "{calendar}"
    );
    assert!(matches!(
        rows(&platform, "").await[0].status,
        SpaceStatus::Scheduled {
            ends_at_unix: LAST,
            ..
        }
    ));
}

#[tokio::test]
async fn a_date_lasts_up_to_12_hours_and_lies_ahead() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    let refused = [
        (START + HOUR, START + 13 * HOUR + 1),
        (START + HOUR, START + HOUR),
        (START + 2 * HOUR, START + HOUR),
        (START - 2 * HOUR, START - HOUR),
        (START - HOUR, START + HOUR),
        (u64::MAX - 1, u64::MAX),
    ];
    for (starts_at, ends_at) in refused {
        let answer = add_date(&mut mirren, starts_at, ends_at).await;
        assert_eq!(
            answer.error(),
            refusal(400, "invalid_request"),
            "{starts_at}"
        );
    }
    date(&mut mirren, START + HOUR, START + 13 * HOUR).await;
    // One that starts right now may have begun while it was typed.
    date(&mut mirren, START - 60, START + HOUR).await;
    // Only the number of dates ahead is limited, not how far ahead they are.
    date(&mut mirren, START + 367 * DAY, START + 367 * DAY + HOUR).await;
}

#[tokio::test]
async fn dates_of_one_space_do_not_overlap() {
    let platform = platform_with(vec![
        space("cantina", Opening::Scheduled),
        space("market", Opening::Scheduled),
    ])
    .await;
    let mut mirren = signed_up(&platform, "mirren").await;
    let mut sorrel = signed_up(&platform, "sorrel").await;
    let (from, to) = (START + 10 * HOUR, START + 12 * HOUR);
    date(&mut mirren, from, to).await;
    for (starts_at, ends_at) in [
        (from, to),
        (from - HOUR, from + 1),
        (to - 1, to + HOUR),
        (from + 60, to - 60),
        (from - 60, to + 60),
    ] {
        let answer = add_date(&mut sorrel, starts_at, ends_at).await;
        assert_eq!(answer.error(), refusal(409, "dates_overlap"));
    }
    // One may start when the other ends, and another Space has its own evenings.
    date(&mut sorrel, to, to + HOUR).await;
    date(&mut sorrel, from - HOUR, from).await;
    let when = json!({"starts_at_unix": from, "ends_at_unix": to});
    mirren.post("/api/v1/spaces/market/events", when).await.ok();
}

#[tokio::test]
async fn a_space_has_at_most_12_dates_ahead() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    for day in 1..=12 {
        date(&mut mirren, START + day * DAY, START + day * DAY + HOUR).await;
    }
    let mut sorrel = signed_up(&platform, "sorrel").await;
    let one_more = (START + 13 * DAY, START + 13 * DAY + HOUR);
    let answer = add_date(&mut sorrel, one_more.0, one_more.1).await;
    assert_eq!(answer.error(), refusal(409, "too_many_dates"));

    platform.advance(DAY + HOUR);
    date(&mut sorrel, one_more.0, one_more.1).await;
}

#[tokio::test]
async fn who_added_a_date_can_cancel_it() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    let mut sorrel = signed_up(&platform, "sorrel").await;
    let event_id = date(&mut mirren, START + HOUR, START + 2 * HOUR).await;
    let event = format!("{EVENTS}/{event_id}");

    let answer = sorrel.delete(&event).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));
    assert_eq!(mirren.delete(&event).await.status, StatusCode::NO_CONTENT);
    let again = mirren.delete(&event).await;
    assert_eq!(again.error(), refusal(404, "not_found"));
    assert_eq!(rows(&platform, "").await[0].status, SpaceStatus::Offline);
}

#[tokio::test]
async fn a_scheduled_space_is_open_during_its_dates_only() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    let event_id = date(&mut mirren, START + 30, START + 60).await;
    let status = async || rows(&platform, "").await.remove(0).status;

    // Its node hosts it all the time.
    report(&platform, 1, &[("cantina", 0)]);
    let scheduled = SpaceStatus::Scheduled {
        event_id,
        starts_at_unix: START + 30,
        ends_at_unix: START + 60,
    };
    assert_eq!(status().await, scheduled);
    platform.advance(30);
    assert!(matches!(status().await, SpaceStatus::Open { .. }));
    report(&platform, 2, &[("cantina", 0)]);
    platform.advance(30);
    assert_eq!(status().await, SpaceStatus::Offline);
}

#[tokio::test]
async fn a_date_that_the_operator_hid_does_not_open_the_space() {
    let platform = platform().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    let event_id = date(&mut mirren, START, START + HOUR).await;
    report(&platform, 1, &[("cantina", 5)]);
    assert!(matches!(
        rows(&platform, "").await[0].status,
        SpaceStatus::Open { .. }
    ));

    let store = &platform.app.store;
    store
        .set_hidden(HiddenKind::Event, &event_id, true)
        .unwrap();
    assert_eq!(rows(&platform, "").await[0].status, SpaceStatus::Offline);
    let detail = platform.browser().get("/api/v1/spaces/cantina").await;
    assert_eq!(detail.json::<Value>()["dates"], json!([]));
}

// ------------------------------------------------------- Hosted nights

/// The account behind a published Passport.
fn account_id(platform: &TestPlatform, handle: &str) -> String {
    let profile = platform.app.store.public_profile(handle).unwrap();
    profile.unwrap().account_id
}

const VOS: (&str, &str) = ("lowlight", "501");
const GUEST: (&str, &str) = ("lowlight", "777");
const STRANGER: (&str, &str) = ("tidewater", "501");

/// Mirren, with a public Passport that shows one character, and how many nights count for them.
async fn host(platform: &TestPlatform) -> (Browser, impl Fn() -> u32 + use<'_>) {
    let mut mirren = signed_up(platform, "mirren").await;
    mirren.publish().await;
    platform.link(&mirren, VOS.0, VOS.1, "Mirren Vos");
    mirren.show("Mirren Vos", true).await;
    let account = account_id(platform, "mirren");
    let nights = move || platform.app.live.nights_hosted(&account).unwrap();
    (mirren, nights)
}

#[tokio::test]
async fn a_night_counts_once_the_host_and_a_guest_were_there_during_it() {
    let platform = platform().await;
    let (mut mirren, nights) = host(&platform).await;
    date(&mut mirren, START + 100, START + 200).await;
    date(&mut mirren, START + 200, START + 300).await;
    date(&mut mirren, START + 300, START + 400).await;

    report_with(&platform, 1, &[("cantina", 9)], &[VOS, GUEST]);
    assert_eq!(nights(), 0, "before the first date");
    platform.advance(100);
    report_with(&platform, 2, &[("cantina", 1)], &[VOS]);
    assert_eq!(nights(), 0, "one visitor is not company");
    report_with(&platform, 3, &[("cantina", 2)], &[VOS, GUEST]);
    report_with(&platform, 4, &[("cantina", 30)], &[VOS, GUEST]);
    assert_eq!(nights(), 1, "counted once");

    // Nobody came to the second, and the third had no room to come to.
    platform.advance(100);
    report(&platform, 5, &[("cantina", 0)]);
    platform.advance(100);
    report(&platform, 6, &[]);
    platform.advance(100);
    report_with(&platform, 7, &[("cantina", 2)], &[VOS, GUEST]);
    assert_eq!(nights(), 1, "after the last date");
}

#[tokio::test]
async fn visitors_do_not_make_a_hosted_night_without_the_host() {
    let platform = platform().await;
    let (mut mirren, nights) = host(&platform).await;
    date(&mut mirren, START, START + HOUR).await;

    // One of them has the ID of Mirren's character, but on another galaxy.
    report_with(&platform, 1, &[("cantina", 2)], &[GUEST, STRANGER]);
    assert_eq!(nights(), 0, "two strangers");
    report(&platform, 2, &[("cantina", 2)]);
    assert_eq!(nights(), 0, "a node that does not say who is there");

    // Another player who may also set dates here is not the host of this one.
    let sorrel = signed_up(&platform, "sorrel").await;
    platform.link(&sorrel, STRANGER.0, STRANGER.1, "Sorrel Tane");
    let mut sorrel = sorrel;
    sorrel.publish().await;
    sorrel.show("Sorrel Tane", true).await;
    report_with(&platform, 3, &[("cantina", 2)], &[GUEST, STRANGER]);
    assert_eq!(nights(), 0, "another scheduler");

    report_with(&platform, 4, &[("cantina", 2)], &[GUEST, VOS]);
    assert_eq!(nights(), 1, "the host and one guest");
    let sorrels = account_id(&platform, "sorrel");
    assert_eq!(platform.app.live.nights_hosted(&sorrels).unwrap(), 0);
}

/// With a night on the count, the one other visitor would know whose character Shade is.
#[tokio::test]
async fn a_night_does_not_count_for_a_character_that_the_host_hides() {
    let platform = platform().await;
    let (mut mirren, nights) = host(&platform).await;
    date(&mut mirren, START, START + HOUR).await;
    mirren.show("Mirren Vos", false).await;
    report_with(&platform, 1, &[("cantina", 2)], &[VOS, GUEST]);
    assert_eq!(nights(), 0);
    mirren.show("Mirren Vos", true).await;
    report_with(&platform, 2, &[("cantina", 2)], &[VOS, GUEST]);
    assert_eq!(nights(), 1);
}

#[tokio::test]
async fn a_mark_counts_only_in_its_own_room_and_heartbeat() {
    let mut elsewhere = space("market", Opening::Always);
    elsewhere.schedulers.clear();
    let platform = platform_with(vec![space("cantina", Opening::Scheduled), elsewhere]).await;
    let (mut mirren, nights) = host(&platform).await;
    date(&mut mirren, START, START + HOUR).await;
    let live = &platform.app.live;
    let key = presence_key(&platform);
    let report_marked = |seq, mark: String| {
        let rooms = [("cantina", mark), ("market", String::new())];
        let rooms = rooms.map(|(space_id, mark)| HostedSpace {
            space_id: space_id.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            visitors: 2,
            max_visitors: 64,
            galaxies: Default::default(),
            requirements: Default::default(),
            present: [mark].into(),
        });
        let heartbeat = NodeHeartbeat {
            node_id: "node-1".into(),
            audience: AUDIENCE.into(),
            boot_id: "boot".into(),
            seq,
            sent_at_unix: START,
            spaces: rooms.into(),
        };
        live.accept(heartbeat.clone(), START).unwrap();
        live.count_hosted_nights(&heartbeat, key, START).unwrap();
    };
    report_marked(1, key.mark("boot", 1, "market", VOS.0, VOS.1));
    report_marked(2, key.mark("boot", 1, "cantina", VOS.0, VOS.1));
    report_marked(3, key.mark("earlier", 3, "cantina", VOS.0, VOS.1));
    // Everything in a mark but the key is public, and another key is as good as none.
    let other = PresenceKey::from_bytes([7; 32]);
    report_marked(4, other.mark("boot", 4, "cantina", VOS.0, VOS.1));
    assert_eq!(nights(), 0);
    report_marked(5, key.mark("boot", 5, "cantina", VOS.0, VOS.1));
    assert_eq!(nights(), 1);
    // Nobody can ask who was there.
    let room = live.room(live.space("cantina").unwrap(), START).unwrap();
    assert!(room.present.is_empty());
}

#[tokio::test]
async fn a_night_counts_by_when_the_node_looked() {
    let platform = platform().await;
    let (mut mirren, nights) = host(&platform).await;
    date(&mut mirren, START + 10, START + 50).await;
    let rooms = [("cantina", 2)];

    // The doors open while this one is on its way.
    platform.advance(20);
    report_sent(&platform, 1, START, &rooms, &[VOS, GUEST]);
    assert_eq!(nights(), 0, "10 seconds before the start");
    platform.advance(35);
    report_sent(&platform, 2, START + 50, &rooms, &[VOS, GUEST]);
    assert_eq!(nights(), 0, "at the end, when it is over");
    report_sent(&platform, 3, START + 49, &rooms, &[VOS, GUEST]);
    assert_eq!(
        nights(),
        1,
        "during it, though the report came after the end"
    );
}

#[tokio::test]
async fn a_clock_that_is_ahead_counts_no_night_early() {
    let platform = platform().await;
    let (mut mirren, nights) = host(&platform).await;
    date(&mut mirren, START + 10, START + 50).await;
    report_sent(&platform, 1, START + 30, &[("cantina", 2)], &[VOS, GUEST]);
    assert_eq!(nights(), 0);
}

/// Mirren cancels and Sorrel takes the hour while a report of Mirren's visit is being counted. Sorrel
/// was not there, whichever comes first.
#[tokio::test(flavor = "multi_thread")]
async fn a_night_never_counts_for_whoever_takes_its_place() {
    let directory = TempDir::new();
    let path = directory.path("platform.sqlite");
    let configure =
        |config: &mut Config| config.spaces = vec![space("cantina", Opening::Scheduled)];
    let live = |app: &mut App| app.spaces = app.live.clone();
    let store = SqliteStore::open(&path).unwrap();
    let platform = TestPlatform::start_with(store, configure, live).await;
    let (mut mirren, mirrens) = host(&platform).await;
    let mut sorrel = signed_up(&platform, "sorrel").await;
    sorrel.publish().await;
    let [mirrens_id, sorrels_id] = ["mirren", "sorrel"].map(|who| account_id(&platform, who));
    let sorrels = || platform.app.live.nights_hosted(&sorrels_id).unwrap();
    let replace = {
        let (path, mirrens_id, sorrels_id) = (path.clone(), mirrens_id, sorrels_id.clone());
        move |event_id: String, starts_at_unix: u64| {
            // A connection of its own, so only the transaction keeps it out.
            let store = SqliteStore::open(&path).unwrap();
            let cancelled = store.cancel_date("cantina", &event_id, &mirrens_id, START + 1);
            assert!(cancelled.unwrap());
            let taken = NewDate {
                event_id: "sorrels".into(),
                space_id: "cantina".into(),
                account_id: sorrels_id,
                starts_at_unix,
                ends_at_unix: START + HOUR,
            };
            store.add_date(&taken, START + 1).unwrap().unwrap();
        }
    };

    let event_id = date(&mut mirren, START, START + HOUR).await;
    let replacing = std::cell::RefCell::new(None);
    let is_present = |galaxy: &str, character: &str| {
        let (replace, event_id) = (replace.clone(), event_id.clone());
        // The hour is free again from when Mirren's counted night is cut short.
        let thread = std::thread::spawn(move || replace(event_id, START + 1));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!thread.is_finished(), "nothing comes between");
        *replacing.borrow_mut() = Some(thread);
        (galaxy, character) == VOS
    };
    let counted = platform
        .app
        .store
        .count_hosted_night("cantina", START + 1, &is_present);
    assert!(counted.unwrap());
    replacing.into_inner().unwrap().join().unwrap();
    assert_eq!((mirrens(), sorrels()), (1, 0));

    // The hour is Sorrel's now, and Mirren is still the one who is there.
    platform.advance(1);
    report_with(&platform, 1, &[("cantina", 2)], &[VOS, GUEST]);
    assert_eq!((mirrens(), sorrels()), (1, 0));
}

#[tokio::test]
async fn a_night_that_already_counts_ends_when_it_is_cancelled() {
    let platform = platform().await;
    let (mut mirren, nights) = host(&platform).await;
    let event_id = date(&mut mirren, START, START + HOUR).await;
    report_with(&platform, 1, &[("cantina", 2)], &[VOS, GUEST]);
    platform.advance(10);

    let event = format!("{EVENTS}/{event_id}");
    assert_eq!(mirren.delete(&event).await.status, StatusCode::NO_CONTENT);
    assert_eq!(rows(&platform, "").await[0].status, SpaceStatus::Offline);
    assert_eq!(nights(), 1);

    // It is over, so it cannot be cancelled away either.
    let again = mirren.delete(&event).await;
    assert_eq!(again.error(), refusal(404, "not_found"));
}

#[tokio::test]
async fn a_late_starting_date_cannot_overlap_an_ended_one_or_claim_its_heartbeat() {
    let platform = platform().await;
    let (mut mirren, mirrens) = host(&platform).await;
    let mut sorrel = signed_up(&platform, "sorrel").await;
    sorrel.publish().await;
    platform.link(&sorrel, STRANGER.0, STRANGER.1, "Sorrel Tane");
    sorrel.show("Sorrel Tane", true).await;
    let sorrels_id = account_id(&platform, "sorrel");
    let sorrels = || platform.app.live.nights_hosted(&sorrels_id).unwrap();

    // Event A runs with Sorrel attending as a guest and ends at START + 60.
    date(&mut mirren, START, START + 60).await;
    platform.advance(30);
    report_with(&platform, 1, &[("cantina", 2)], &[VOS, STRANGER]);
    assert_eq!((mirrens(), sorrels()), (1, 0));

    // After Event A ends, Sorrel tries to schedule an overlapping retroactive date within the
    // 5-minute grace window.
    platform.advance(40); // now = START + 70
    let retroactive = add_date(&mut sorrel, START + 40, START + HOUR).await;
    assert_eq!(retroactive.error(), refusal(409, "dates_overlap"));

    // Starting at Event A's boundary does not overlap, and a delayed heartbeat from Event A still
    // cannot credit Sorrel.
    date(&mut sorrel, START + 60, START + HOUR).await;
    report_sent(
        &platform,
        2,
        START + 50,
        &[("cantina", 2)],
        &[STRANGER, GUEST],
    );
    assert_eq!((mirrens(), sorrels()), (1, 0));
}

#[tokio::test]
async fn cancelling_a_running_date_does_not_free_its_elapsed_time_for_retroactive_overlap() {
    let platform = platform().await;
    let (mut mirren, mirrens) = host(&platform).await;
    let mut sorrel = signed_up(&platform, "sorrel").await;
    sorrel.publish().await;
    platform.link(&sorrel, STRANGER.0, STRANGER.1, "Sorrel Tane");
    sorrel.show("Sorrel Tane", true).await;
    let sorrels_id = account_id(&platform, "sorrel");
    let sorrels = || platform.app.live.nights_hosted(&sorrels_id).unwrap();

    // Case 1: uncounted running date cancelled mid-event.
    let first = date(&mut mirren, START, START + HOUR).await;
    platform.advance(30); // now = START + 30
    assert_eq!(
        mirren.delete(&format!("{EVENTS}/{first}")).await.status,
        StatusCode::NO_CONTENT
    );
    let overlap = add_date(&mut sorrel, START + 10, START + HOUR).await;
    assert_eq!(overlap.error(), refusal(409, "dates_overlap"));
    report_sent(
        &platform,
        1,
        START + 20,
        &[("cantina", 2)],
        &[STRANGER, GUEST],
    );
    assert_eq!((mirrens(), sorrels()), (0, 0));

    // Case 2: already-counted running date cancelled mid-event.
    let second = date(&mut mirren, START + 30, START + HOUR).await;
    report_with(&platform, 2, &[("cantina", 2)], &[VOS, STRANGER]);
    assert_eq!((mirrens(), sorrels()), (1, 0));
    platform.advance(30); // now = START + 60
    assert_eq!(
        mirren.delete(&format!("{EVENTS}/{second}")).await.status,
        StatusCode::NO_CONTENT
    );
    let overlap = add_date(&mut sorrel, START + 40, START + HOUR).await;
    assert_eq!(overlap.error(), refusal(409, "dates_overlap"));
    // Non-overlapping scheduling from now forward still succeeds.
    date(&mut sorrel, START + 60, START + HOUR).await;
    report_sent(
        &platform,
        3,
        START + 50,
        &[("cantina", 2)],
        &[STRANGER, GUEST],
    );
    assert_eq!((mirrens(), sorrels()), (1, 0));
}

// ----------------------------------------------------- In-game windows

#[tokio::test]
async fn pages_can_show_the_in_game_windows() {
    let platform = TestPlatform::start().await;
    let mut mirren = signed_up(&platform, "mirren").await;
    found(&mut mirren, "The Long Table", &["entertainers"]).await;
    for (galaxy_id, guild_id) in [("lowlight", "77"), ("tidewater", "12"), ("emberwake", "3")] {
        let claim = json!({ "galaxy_id": galaxy_id });
        let chapters = "/api/v1/communities/the-long-table/chapters";
        mirren.post(chapters, claim).await.ok();
        let headers = platform.adapter_headers(galaxy_id);
        let path = "/api/v1/origin/chapters/the-long-table";
        let guild = json!({ "origin_guild_id": guild_id, "members": 20 });
        platform
            .browser()
            .send_with(Method::PUT, path, headers, Some(guild))
            .await
            .ok();
    }
    let window = async |address: &str| -> SuiOpen {
        let address = format!("/api/v1/terminal/{address}");
        platform.browser().get(&address).await.ok().json()
    };
    let spaces = window("spaces?galaxy=lowlight").await;
    assert_eq!(spaces.kind, i32::from(SuiKind::ListBox));
    assert_eq!(spaces.title, "Shared Spaces terminal");
    assert_eq!(spaces.items[0], "Mirren's Saturday Cantina  [18 here]");
    assert!(!spaces.items.iter().any(|item| item.contains("Fashion")));

    let tabs = window("communities").await;
    assert_eq!(tabs.title, "Community directory");
    assert_eq!(tabs.items[0], "Entertainers");
    let listings = window("communities?tag=entertainers").await;
    assert_eq!(listings.title, "Community directory: Entertainers");
    assert!(listings
        .items
        .contains(&"The Long Table  [Guild, 3 galaxies]".to_owned()));
    assert_eq!(window("holonet").await.title, "Holonet");

    for nowhere in ["guilds", "communities?tag=gambling"] {
        let address = format!("/api/v1/terminal/{nowhere}");
        let answer = platform.browser().get(&address).await;
        assert_eq!(answer.error(), refusal(404, "not_found"));
    }
}

#[tokio::test]
async fn the_in_game_windows_show_what_the_pages_show() {
    let platform = platform_with(vec![space("cantina", Opening::Always)]).await;
    let mut mirren = signed_up(&platform, "mirren").await;
    found(&mut mirren, "The Long Table", &["entertainers"]).await;
    let notice = json!({
        "name": "Drummer wanted", "kind": "looking_for", "tags": ["entertainers"]
    });
    mirren.post("/api/v1/communities", notice).await.ok();
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/news",
            platform.adapter_headers("lowlight"),
            Some(json!({ "section": "galaxy_news", "headline": "Harbor days" })),
        )
        .await
        .ok();
    // A row is the name and then a note in brackets.
    let window = async |address: &str| -> Vec<String> {
        let address = format!("/api/v1/terminal/{address}");
        let window: SuiOpen = platform.browser().get(&address).await.ok().json();
        let names = window.items.iter();
        names
            .map(|item| item.split("  [").next().unwrap().to_owned())
            .collect()
    };
    let compare = async || {
        let mut web = platform.browser();
        let tags: Vec<Tag> = web.get("/api/v1/tags").await.ok().json();
        let labels: Vec<String> = tags.into_iter().map(|tag| tag.label).collect();
        assert_eq!(window("communities").await, labels);

        let tagged = "communities?tag=entertainers";
        let listings: Vec<Listing> = web.get(&format!("/api/v1/{tagged}")).await.ok().json();
        let names: Vec<String> = listings.into_iter().map(|listing| listing.name).collect();
        assert_eq!(window(tagged).await, names);

        let stories: Vec<Story> = web.get("/api/v1/holonet").await.ok().json();
        let headlines: Vec<String> = stories.into_iter().map(|story| story.headline).collect();
        assert_eq!(window("holonet").await, headlines);
        (names, headlines)
    };

    report(&platform, 1, &[("cantina", 3)]);
    let (names, headlines) = compare().await;
    assert_eq!(names, ["Drummer wanted", "The Long Table"]);
    assert_eq!(headlines, ["The cantina is open now", "Harbor days"]);

    // On day 30, the notice is over. The cantina closed long ago.
    platform.advance(30 * DAY);
    let (names, headlines) = compare().await;
    assert_eq!(names, ["The Long Table"]);
    assert_eq!(headlines, ["Harbor days"]);
}
