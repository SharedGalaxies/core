//! Shared Spaces that creators make on the website: who may, what they are told beforehand, and how a
//! Space starts, sleeps, wakes and ends.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sg_modules::{
    AssetPackClaim, AssetPackRequirement, ClientSupport, ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1,
};
use sg_platform::app::App;
use sg_platform::hosting::REACHABLE_SECS;
use sg_platform::store::{SpaceRefusal, SqliteStore, Start, MAX_SPACES};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::hosting::{
    AdminSpace, Catalogue, CreatorSpace, HostingState, InvitedCreator, Lifecycle, ModuleOffer,
    MySpaces, NodeSync, OptionKind, OptionSpec, Preview, SceneOffer, SpaceReport, SyncAnswer,
};
use sg_platform_api::signed::encode_public_key;
use sg_platform_api::{
    ClientError, DefaultPolicy, EntryLink, EntryVerdict, GalaxyPolicy, HostedSpace, NodeHeartbeat,
    OriginSpace, RequirementNames, SpaceReach, SpaceRow, SpaceStatus, VisitGrant,
};
use support::{
    cookies, header, refusal, run_page, test_key, Answer, Browser, TestPlatform, ADMIN_TOKEN,
    AUDIENCE,
};

const LOUNGE: &str = "sg.server.script.lounge.v1";
const CARDS: &str = "sg.server.script.cards.v1";
const SLEEP_AFTER: u64 = 600;
/// Longer than anyone with a visit token is waited for.
const NOBODY_EXPECTED: u64 = 200;

fn names(requirements: &[&str], packs: &[&str]) -> RequirementNames {
    RequirementNames {
        requirements: requirements.iter().map(|id| (*id).into()).collect(),
        asset_packs: packs.iter().map(|id| (*id).into()).collect(),
        optional: Default::default(),
        spectators: None,
    }
}

/// A lounge that needs the cards, which need more than any galaxy has at first.
fn catalogue() -> Catalogue {
    let scene = |id: &str, name: &str, max_visitors| SceneOffer {
        id: id.into(),
        name: name.into(),
        blurb: String::new(),
        scene_id: format!("classic/{id}"),
        max_visitors,
        needs: names(&[], &[ASSETS_CLASSIC_BASE_V1]),
    };
    let greeting = OptionSpec {
        key: "greeting".into(),
        label: "Greeting".into(),
        kind: OptionKind::Text {
            default: "Hi".into(),
            max_chars: 20,
        },
    };
    let price = OptionSpec {
        key: "price".into(),
        label: "Price".into(),
        kind: OptionKind::Number {
            default: 5.0,
            min: 0.0,
            max: 9.0,
            step: Some(0.5),
        },
    };
    Catalogue {
        scenes: vec![
            scene("cantina", "Cantina", 40),
            scene("bunker", "Bunker", 2),
        ],
        modules: vec![
            ModuleOffer {
                id: LOUNGE.into(),
                name: "Lounge".into(),
                blurb: String::new(),
                offered: true,
                portable: false,
                optional: false,
                needs: names(&[CARDS], &[]),
                options: vec![greeting, price],
            },
            ModuleOffer {
                id: CARDS.into(),
                name: CARDS.into(),
                blurb: String::new(),
                offered: false,
                portable: false,
                optional: false,
                needs: names(&[SYS_SCENE_V1], &["sg.shared.assets.cards.v1"]),
                options: vec![],
            },
        ],
        asset_packs: vec![AssetPackRequirement::local("sg.shared.assets.cards.v1")],
        max_spaces: 2,
        sleep_after_secs: SLEEP_AFTER,
    }
}

/// A node that does what the Platform says.
struct Node {
    node_id: &'static str,
    catalogue: Catalogue,
    boot_id: String,
    seq: u64,
    /// The revision and idle time of each Space that it runs.
    running: BTreeMap<String, (u64, u64)>,
    failed: BTreeMap<String, (u64, String)>,
}

impl Node {
    /// `node-1`
    fn new(boot_id: &str) -> Self {
        Self::with("node-1", boot_id, catalogue())
    }

    fn with(node_id: &'static str, boot_id: &str, catalogue: Catalogue) -> Self {
        Self {
            node_id,
            catalogue,
            boot_id: boot_id.into(),
            seq: 0,
            running: BTreeMap::new(),
            failed: BTreeMap::new(),
        }
    }

    fn message(&mut self, now: u64) -> NodeSync {
        self.seq += 1;
        let running = self.running.iter().map(|(id, (revision, idle_secs))| {
            let idle_secs = *idle_secs;
            (id, *revision, HostingState::Running { idle_secs })
        });
        let failed = self.failed.iter().map(|(id, (revision, reason))| {
            let reason = reason.clone();
            (id, *revision, HostingState::Failed { reason })
        });
        NodeSync {
            node_id: self.node_id.into(),
            audience: AUDIENCE.into(),
            boot_id: self.boot_id.clone(),
            seq: self.seq,
            sent_at_unix: now,
            catalogue: Some(self.catalogue.clone()),
            spaces: running
                .chain(failed)
                .map(|(space_id, revision, state)| SpaceReport {
                    space_id: space_id.clone(),
                    revision,
                    state,
                })
                .collect(),
        }
    }

    /// Reports and then runs exactly what is wanted. What it runs already goes on.
    async fn ask(&mut self, platform: &TestPlatform) -> SyncAnswer {
        let client = PlatformClient::new(&platform.public_url).unwrap();
        let message = self.message(platform.app.clock.now());
        let answer = client
            .sync_spaces(&test_key(self.node_id), &message)
            .await
            .unwrap();
        let before = std::mem::take(&mut self.running);
        for wanted in &answer.spaces {
            let known = before.get(&wanted.space_id);
            let known = known.filter(|(revision, _)| *revision == wanted.revision);
            let state = known.copied().unwrap_or((wanted.revision, 0));
            self.running.insert(wanted.space_id.clone(), state);
        }
        answer
    }

    /// Asks until the Platform knows that what it wanted runs.
    async fn settle(&mut self, platform: &TestPlatform) -> SyncAnswer {
        self.ask(platform).await;
        self.ask(platform).await
    }

    fn idle(&mut self, secs: u64) {
        for (_, idle) in self.running.values_mut() {
            *idle = secs;
        }
    }

    fn runs(&self) -> BTreeSet<&str> {
        self.running.keys().map(String::as_str).collect()
    }
}

/// Lowlight lets everything in and Tidewater nothing, so far.
async fn start(store: SqliteStore) -> TestPlatform {
    TestPlatform::start_with(
        store,
        |config| {
            let mut second = config.nodes[0].clone();
            second.node_id = "node-2".into();
            second.node_audience = "node-2".into();
            second.public_keys = vec![encode_public_key(&test_key("node-2").verifying_key())];
            config.nodes.push(second);
            for galaxy in &mut config.galaxies {
                if galaxy.galaxy_id == "lowlight" {
                    galaxy.supports.insert(CARDS.into());
                    galaxy.supports.insert(LOUNGE.into());
                    galaxy.supports.insert(SYS_SCENE_V1.into());
                    galaxy
                        .asset_packs
                        .insert("sg.shared.assets.cards.v1".into());
                    galaxy.policy = GalaxyPolicy {
                        entry: DefaultPolicy::DefaultAllow,
                        terminal: DefaultPolicy::DefaultAllow,
                    };
                }
            }
        },
        |app: &mut App| app.spaces = app.live.clone(),
    )
    .await
}

/// A Platform with its node, and a creator who is signed in.
async fn studio() -> (TestPlatform, Node, Browser) {
    let platform = start(SqliteStore::in_memory().unwrap()).await;
    let mut node = Node::new("boot-1");
    node.settle(&platform).await;
    let mirren = creator(&platform, "mirren").await;
    (platform, node, mirren)
}

async fn creator(platform: &TestPlatform, handle: &str) -> Browser {
    let mut browser = platform.browser();
    browser.sign_up(handle).await;
    let path = format!("/api/v1/admin/creators/{handle}");
    operate(platform, Method::PUT, &path, None).await.ok();
    browser
}

async fn operate(
    platform: &TestPlatform,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Answer {
    let mut headers = HeaderMap::new();
    let token = format!("Bearer {ADMIN_TOKEN}");
    headers.insert("authorization", header(&token));
    let mut operator = platform.browser();
    operator.origin = None;
    operator.send_with(method, path, headers, body).await
}

async fn as_galaxy(
    platform: &TestPlatform,
    galaxy: &str,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> Answer {
    let mut adapter = platform.browser();
    adapter.origin = None;
    let headers = platform.adapter_headers(galaxy);
    adapter.send_with(method, path, headers, body).await
}

async fn visit(platform: &TestPlatform, galaxy: &str, space_id: &str) -> Answer {
    visit_from(platform, galaxy, None, space_id).await
}

async fn visit_from(
    platform: &TestPlatform,
    galaxy: &str,
    guild_id: Option<&str>,
    space_id: &str,
) -> Answer {
    let body = json!({ "canonical_character_id": "han", "origin_guild_id": guild_id });
    let path = format!("/api/v1/spaces/{space_id}/visit-token");
    as_galaxy(platform, galaxy, Method::POST, &path, Some(body)).await
}

/// From Lowlight, with a game that has all that the lounge needs at first.
async fn visit_lounge(platform: &TestPlatform, space_id: &str) -> Answer {
    let capabilities = [SYS_SPATIAL_V1, SYS_SCENE_V1];
    let packs = [ASSETS_CLASSIC_BASE_V1, "sg.shared.assets.cards.v1"];
    let packs = packs.map(|pack| AssetPackClaim::new(pack, None));
    let client = ClientSupport::new(capabilities, packs);
    let body = json!({ "canonical_character_id": "han", "client": client });
    let path = format!("/api/v1/spaces/{space_id}/visit-token");
    as_galaxy(platform, "lowlight", Method::POST, &path, Some(body)).await
}

/// Refused because Lowlight lacks the dice of [`other_lounge`].
#[track_caller]
fn assert_lacks_dice(answer: &Answer) {
    assert_eq!(answer.error(), refusal(409, "requirements_missing"));
    let lacks = &answer.json::<Value>()["error"]["details"]["galaxy"]["requirements"];
    assert_eq!(*lacks, json!(["sg.shared.capability.dice.v1"]));
}

fn draft() -> Value {
    json!({
        "name": "The Quiet Table",
        "blurb": "Cards after dark.",
        "build": { "scene": "cantina", "modules": [] },
        "access": { "kind": "public" },
        "listed": true,
    })
}

/// `draft`, with `changes` over it.
fn draft_with(changes: Value) -> Value {
    let mut draft = draft();
    let fields = changes.as_object().unwrap().clone();
    draft.as_object_mut().unwrap().extend(fields);
    draft
}

fn started(changes: Value) -> Value {
    let mut draft = draft_with(changes);
    draft["start"] = true.into();
    draft
}

async fn create(browser: &mut Browser, draft: Value) -> CreatorSpace {
    let answer = browser.post("/api/v1/me/spaces", draft).await;
    assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    answer.json()
}

async fn mine(browser: &mut Browser) -> MySpaces {
    browser.get("/api/v1/me/spaces").await.ok().json()
}

/// The one Space that the creator has.
async fn only(browser: &mut Browser) -> CreatorSpace {
    let mut spaces = mine(browser).await.spaces;
    assert_eq!(spaces.len(), 1);
    spaces.remove(0)
}

async fn listed(platform: &TestPlatform) -> Vec<SpaceRow> {
    platform
        .browser()
        .get("/api/v1/spaces")
        .await
        .ok()
        .json::<Vec<SpaceRow>>()
}

async fn on_terminals(platform: &TestPlatform, galaxy: &str) -> Vec<SpaceRow> {
    as_galaxy(
        platform,
        galaxy,
        Method::GET,
        "/api/v1/origin/terminal/spaces",
        None,
    )
    .await
    .ok()
    .json()
}

fn what(space: &CreatorSpace) -> Vec<&str> {
    space.log.iter().map(|entry| &*entry.what).collect()
}

// -------------------------------------------------------- Who may create

#[tokio::test]
async fn only_invited_creators_can_make_spaces() {
    let platform = start(SqliteStore::in_memory().unwrap()).await;
    Node::new("boot-1").settle(&platform).await;
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;
    assert!(!mine(&mut sorrel).await.invited);
    let preview = json!({ "build": draft()["build"] });
    for answer in [
        sorrel.post("/api/v1/me/spaces", draft()).await,
        sorrel.post("/api/v1/me/spaces/preview", preview).await,
        sorrel.get("/api/v1/me/spaces/offers").await,
    ] {
        assert_eq!(answer.error(), refusal(403, "not_a_creator"));
    }

    let path = "/api/v1/admin/creators/sorrel";
    operate(&platform, Method::PUT, path, None).await.ok();
    assert!(mine(&mut sorrel).await.invited);
    create(&mut sorrel, draft()).await;
    let creators: Vec<InvitedCreator> =
        operate(&platform, Method::GET, "/api/v1/admin/creators", None)
            .await
            .ok()
            .json();
    assert_eq!(creators.len(), 1);
    assert_eq!((&*creators[0].handle, creators[0].spaces), ("sorrel", 1));

    let nobody = "/api/v1/admin/creators/nobody";
    let answer = operate(&platform, Method::PUT, nobody, None).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));
    let answer = sorrel.put(path, json!({})).await;
    assert_eq!(answer.error(), refusal(401, "invalid_admin_token"));
}

#[tokio::test]
async fn a_creator_whose_invitation_ends_keeps_their_spaces_but_none_runs() {
    let (platform, mut node, mut mirren) = studio().await;
    let space = create(&mut mirren, started(json!({}))).await;
    node.settle(&platform).await;
    let path = "/api/v1/admin/creators/mirren";
    operate(&platform, Method::DELETE, path, None).await.ok();

    let now = only(&mut mirren).await;
    assert_eq!(now.state, Lifecycle::Stopped);
    assert!(now.problem.unwrap().contains("invitation"));
    node.ask(&platform).await;
    assert!(node.running.is_empty());
    let own = format!("/api/v1/me/spaces/{}", space.space_id);
    let again = mirren.post(&format!("{own}/start"), json!({})).await;
    assert_eq!(again.error(), refusal(403, "not_a_creator"));
    let edited = mirren.put(&own, draft()).await;
    assert_eq!(edited.error(), refusal(403, "not_a_creator"));
    mirren.delete(&own).await.ok();
}

#[tokio::test]
async fn nobody_reaches_into_the_spaces_of_another_creator() {
    let (platform, _node, mut mirren) = studio().await;
    let space = create(&mut mirren, draft()).await;
    let mut sorrel = creator(&platform, "sorrel").await;
    assert!(mine(&mut sorrel).await.spaces.is_empty());
    let own = format!("/api/v1/me/spaces/{}", space.space_id);
    let preview = json!({ "build": draft()["build"], "space_id": space.space_id });
    for answer in [
        sorrel.put(&own, draft()).await,
        sorrel.delete(&own).await,
        sorrel.post(&format!("{own}/start"), json!({})).await,
        sorrel.post(&format!("{own}/stop"), json!({})).await,
        sorrel.post("/api/v1/me/spaces/preview", preview).await,
    ] {
        assert_eq!(answer.error(), refusal(404, "unknown_space"));
    }
    assert_eq!(only(&mut mirren).await, space);
}

// ----------------------------------------------------------- The preview

#[tokio::test]
async fn the_preview_names_what_stops_each_galaxy() {
    let (platform, mut node, mut mirren) = studio().await;
    let lounge = json!({ "scene": "cantina", "modules": [{ "id": LOUNGE }] });
    let preview: Preview = mirren
        .post("/api/v1/me/spaces/preview", json!({ "build": lounge }))
        .await
        .ok()
        .json();
    let requires = preview.reach.requires.clone().unwrap();
    assert!(requires.requirements.contains(&CARDS.into()));
    assert!(requires.requirements.contains(&SYS_SCENE_V1.into()));
    assert!(requires
        .asset_packs
        .contains(&"sg.shared.assets.cards.v1".into()));
    let of = |galaxy: &str| {
        let mut galaxies = preview.reach.galaxies.iter();
        galaxies.find(|reach| reach.galaxy_id == galaxy).unwrap()
    };
    assert_eq!(preview.reach.galaxies.len(), 4);
    assert!(of("lowlight").allowed);
    assert_eq!(of("lowlight").support, EntryVerdict::CanEnter);
    assert!(!of("tidewater").allowed);
    let EntryVerdict::Unsupported { galaxy, .. } = &of("tidewater").support else {
        panic!("{:?}", of("tidewater"));
    };
    let mut missing: Vec<&str> = galaxy.requirements.iter().map(|id| id.as_str()).collect();
    missing.sort_unstable();
    assert_eq!(missing, [CARDS, LOUNGE, SYS_SCENE_V1]);
    let packs: Vec<&str> = galaxy.asset_packs.iter().map(|id| id.as_str()).collect();
    assert_eq!(packs, ["sg.shared.assets.cards.v1"]);
    // Which of the picks brought it in, through the module that nobody picks.
    let because = preview.needed_by["sg.shared.assets.cards.v1"].join(" ");
    assert!(because.contains(CARDS), "{because}");

    // What visitors then need is what the preview said.
    let space = create(&mut mirren, started(json!({ "build": lounge }))).await;
    node.settle(&platform).await;
    let path = format!("/api/v1/spaces/{}/galaxies", space.space_id);
    let reach: SpaceReach = mirren.get(&path).await.ok().json();
    assert_eq!(reach, preview.reach);
    let answer = visit(&platform, "tidewater", &space.space_id).await;
    assert_eq!(answer.error(), refusal(403, "space_not_approved"));
}

#[tokio::test]
async fn the_preview_of_a_space_shows_what_galaxies_decided_about_it() {
    let (platform, _node, mut mirren) = studio().await;
    let space = create(&mut mirren, started(json!({}))).await;
    let entry = format!("/api/v1/origin/spaces/{}/entry", space.space_id);
    for (galaxy, rule) in [("lowlight", "block"), ("tidewater", "allow")] {
        let body = Some(json!({ "rule": rule }));
        as_galaxy(&platform, galaxy, Method::PUT, &entry, body)
            .await
            .ok();
    }
    for (space_id, lowlight) in [(Some(&space.space_id), false), (None, true)] {
        let body = json!({ "build": draft()["build"], "space_id": space_id });
        let answer = mirren.post("/api/v1/me/spaces/preview", body).await;
        let preview: Preview = answer.ok().json();
        for reach in preview.reach.galaxies {
            match &*reach.galaxy_id {
                "lowlight" => assert_eq!(reach.allowed, lowlight),
                "tidewater" => assert_eq!(reach.allowed, !lowlight),
                _ => assert!(!reach.allowed),
            }
        }
    }
}

#[tokio::test]
async fn only_what_the_node_offers_can_be_made() {
    let (platform, _node, mut mirren) = studio().await;
    let offers: Catalogue = mirren.get("/api/v1/me/spaces/offers").await.ok().json();
    // The cards come with the lounge, and are nothing to pick.
    let ids: Vec<&str> = offers.modules.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, [LOUNGE]);
    let greeting = |text: &str| json!([{ "id": LOUNGE, "options": { "greeting": text } }]);
    for bad in [
        json!({ "build": { "scene": "palace", "modules": [] } }),
        json!({ "build": { "scene": "cantina", "modules": [{ "id": CARDS }] } }),
        json!({ "build": { "scene": "cantina", "modules": greeting(&"x".repeat(21)) } }),
        json!({ "name": "" }),
        json!({ "name": "x".repeat(61) }),
        json!({ "name": "two\nlines" }),
        json!({ "blurb": "x".repeat(281) }),
        json!({ "access": { "kind": "link" } }),
        json!({ "access": { "kind": "community", "slug": "the-long-table" } }),
        json!({ "owner": "sorrel" }),
    ] {
        let answer = mirren
            .post("/api/v1/me/spaces", draft_with(bad.clone()))
            .await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{bad}");
    }
    assert!(mine(&mut mirren).await.spaces.is_empty());

    platform.advance(REACHABLE_SECS);
    let answer = mirren.post("/api/v1/me/spaces", draft()).await;
    assert_eq!(answer.error(), refusal(503, "no_hosting"));
}

// --------------------------------------------------- From start to stop

#[tokio::test]
async fn a_space_goes_from_draft_to_running_to_stopped() {
    let (platform, mut node, mut mirren) = studio().await;
    let space = create(&mut mirren, draft()).await;
    let id = space.space_id.clone();
    assert_eq!(space.state, Lifecycle::Draft);
    assert!(node.ask(&platform).await.spaces.is_empty());
    // Nobody else knows of a draft.
    assert!(listed(&platform).await.is_empty());
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));

    let start = format!("/api/v1/me/spaces/{id}/start");
    let begun: CreatorSpace = mirren.post(&start, json!({})).await.ok().json();
    assert_eq!(begun.state, Lifecycle::Starting);
    node.ask(&platform).await;
    assert_eq!(node.runs(), [&*id].into());
    node.ask(&platform).await;
    let running = only(&mut mirren).await;
    assert_eq!(running.state, Lifecycle::Running);
    assert_eq!(what(&running), ["started", "created"]);

    let grant: VisitGrant = visit(&platform, "lowlight", &id).await.ok().json();
    assert_eq!(grant.space_id, id);
    let rows = listed(&platform).await;
    assert_eq!((&*rows[0].name, rows.len()), ("The Quiet Table", 1));
    assert!(matches!(rows[0].status, SpaceStatus::Open { .. }));
    assert_eq!(on_terminals(&platform, "lowlight").await.len(), 1);
    assert!(on_terminals(&platform, "tidewater").await.is_empty());

    let stop = format!("/api/v1/me/spaces/{id}/stop");
    let stopped: CreatorSpace = mirren.post(&stop, json!({})).await.ok().json();
    assert_eq!(stopped.state, Lifecycle::Stopped);
    node.ask(&platform).await;
    assert!(node.running.is_empty());
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(409, "space_not_open"));

    mirren.delete(&format!("/api/v1/me/spaces/{id}")).await.ok();
    assert!(mine(&mut mirren).await.spaces.is_empty());
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
}

/// ADR-0008: what a running Space requires stays the same until it starts again.
#[tokio::test]
async fn a_changed_space_stays_as_it_was_until_it_starts_again() {
    let (platform, mut node, mut mirren) = studio().await;
    let space = create(&mut mirren, started(json!({}))).await;
    let own = format!("/api/v1/me/spaces/{}", space.space_id);
    let first = node.settle(&platform).await.spaces.remove(0);
    let reach = format!("/api/v1/spaces/{}/galaxies", space.space_id);
    let before: SpaceReach = mirren.get(&reach).await.ok().json();

    let options = json!([{ "id": LOUNGE, "options": { "greeting": "Hallo" } }]);
    let build = json!({ "scene": "bunker", "modules": options });
    let changed = draft_with(json!({ "name": "Renamed", "build": build }));
    let edited: CreatorSpace = mirren.put(&own, changed.clone()).await.ok().json();
    assert!(edited.needs_restart);
    assert_eq!(edited.name, "Renamed");
    assert_eq!(node.ask(&platform).await.spaces, [first.clone()]);
    let between: SpaceReach = mirren.get(&reach).await.ok().json();
    assert_eq!(between, before);

    let mut again = changed;
    again["start"] = true.into();
    let restarted: CreatorSpace = mirren.put(&own, again).await.ok().json();
    assert!(!restarted.needs_restart);
    assert_eq!(restarted.state, Lifecycle::Starting);
    let second = node.ask(&platform).await.spaces.remove(0);
    assert!(second.revision > first.revision);
    assert_eq!(json!(second.build), build);
    let after: SpaceReach = mirren.get(&reach).await.ok().json();
    assert_ne!(after, before);
    let restarted = node.ask(&platform).await;
    assert_eq!(restarted.spaces, [second]);
    assert_eq!(only(&mut mirren).await.state, Lifecycle::Running);
}

/// Says that this many visitors are in the only Space of `node-1`.
fn count_in(platform: &TestPlatform, space_id: &str, seq: u64, visitors: u32) {
    let now = platform.app.clock.now();
    let room = HostedSpace {
        space_id: space_id.into(),
        scene_id: "from the node".into(),
        visitors,
        max_visitors: 40,
        galaxies: ["lowlight".to_owned()].into(),
        requirements: Default::default(),
        present: Default::default(),
    };
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: "boot".into(),
        seq,
        sent_at_unix: now,
        spaces: vec![room],
    };
    platform.app.live.accept(heartbeat, now).unwrap();
}

/// The scene of the only listed Space, how many are there and how many fit.
async fn room(platform: &TestPlatform) -> (String, u32, u32) {
    let row = listed(platform).await.remove(0);
    let SpaceStatus::Open {
        visitors,
        max_visitors,
        ..
    } = row.status
    else {
        panic!("{row:?}");
    };
    (row.scene_id, visitors, max_visitors)
}

#[tokio::test]
async fn a_smaller_scene_that_is_saved_does_not_fill_the_running_space() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    let own = format!("/api/v1/me/spaces/{id}");
    node.settle(&platform).await;
    count_in(&platform, &id, 1, 3);
    let cantina = |visitors| ("classic/cantina".to_owned(), visitors, 40);
    assert_eq!(room(&platform).await, cantina(3));

    let bunker = json!({ "build": { "scene": "bunker", "modules": [] } });
    mirren.put(&own, draft_with(bunker)).await.ok();
    assert_eq!(room(&platform).await, cantina(3));
    visit(&platform, "lowlight", &id).await.ok();

    // Sleep is no new start either, and what wakes is what slept.
    platform.advance(NOBODY_EXPECTED);
    count_in(&platform, &id, 2, 0);
    node.idle(SLEEP_AFTER);
    node.ask(&platform).await;
    assert_eq!(only(&mut mirren).await.state, Lifecycle::IdleSleeping);
    assert_eq!(room(&platform).await, cantina(0));

    let start = format!("{own}/start");
    mirren.post(&start, json!({})).await.ok();
    node.settle(&platform).await;
    count_in(&platform, &id, 3, 1);
    assert_eq!(room(&platform).await, ("classic/bunker".to_owned(), 1, 2));
    visit(&platform, "lowlight", &id).await.ok();
    count_in(&platform, &id, 4, 2);
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(409, "space_full"));
}

/// Another tab can save and start between the look at a Space and its start.
#[tokio::test]
async fn a_start_never_brings_an_older_build_back() {
    let (platform, _node, mut mirren) = studio().await;
    let id = create(&mut mirren, draft()).await.space_id;
    let own = format!("/api/v1/me/spaces/{id}");
    let store = &platform.app.store;
    let seen = store.made_space(&id).unwrap().unwrap();
    let begin = Start::new(&catalogue(), &seen.build).unwrap();
    let bunker = json!({ "build": { "scene": "bunker", "modules": [] } });
    let newer: CreatorSpace = mirren.put(&own, started(bunker)).await.ok().json();

    let late = store.start_space(&id, &seen.account_id, &begin, 0).unwrap();
    assert_eq!(late, Err(SpaceRefusal::Changed));
    assert_eq!(only(&mut mirren).await, newer);
    let now = store.made_space(&id).unwrap().unwrap();
    assert_eq!(now.started.unwrap().build.scene, "bunker");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_start_and_a_save_at_the_same_time_leave_one_build() {
    let (platform, _node, mut mirren) = studio().await;
    let id = create(&mut mirren, draft()).await.space_id;
    let own = format!("/api/v1/me/spaces/{id}");
    let mut other_tab = mirren.clone();
    for turn in 0..30 {
        let scene = ["bunker", "cantina"][turn % 2];
        let build = json!({ "build": { "scene": scene, "modules": [] } });
        let start = format!("{own}/start");
        let (saved, begun) = tokio::join!(
            mirren.put(&own, started(build)),
            other_tab.post(&start, json!({})),
        );
        saved.ok();
        if !begun.status.is_success() {
            assert_eq!(begun.error(), refusal(409, "space_changed"));
        }
        let space = platform.app.store.made_space(&id).unwrap().unwrap();
        assert_eq!(space.build.scene, scene);
        assert_eq!(space.started.unwrap().build, space.build);
    }
}

/// Otherwise a visitor could be sent to a start of the Space that is about to close.
#[tokio::test]
async fn nobody_is_let_into_an_earlier_start() {
    let (platform, mut node, mut mirren) = studio().await;
    let space = create(&mut mirren, started(json!({}))).await;
    node.settle(&platform).await;
    let start = format!("/api/v1/me/spaces/{}/start", space.space_id);
    mirren.post(&start, json!({})).await.ok();
    let answer = visit(&platform, "lowlight", &space.space_id).await;
    assert_eq!(answer.error(), refusal(409, "space_waking"));
    node.settle(&platform).await;
    visit(&platform, "lowlight", &space.space_id).await.ok();
}

#[tokio::test]
async fn a_space_that_cannot_run_stops_and_says_why() {
    let (platform, mut node, mut mirren) = studio().await;
    let space = create(&mut mirren, started(json!({}))).await;
    let revision = node.ask(&platform).await.spaces[0].revision;
    node.running.clear();
    let id = space.space_id.clone();
    // A report about an earlier start says nothing about this one.
    let old = (revision - 1, "too old".to_owned());
    node.failed.insert(id.clone(), old);
    assert_eq!(node.ask(&platform).await.spaces.len(), 1);
    node.running.clear();
    let reason = "its scripts do not run:\nlounge.luau:3".to_owned();
    node.failed.insert(id.clone(), (revision, reason));
    assert!(node.ask(&platform).await.spaces.is_empty());
    let stopped = only(&mut mirren).await;
    assert_eq!(stopped.state, Lifecycle::Stopped);
    let problem = stopped.problem.clone().unwrap();
    assert!(problem.contains("lounge.luau:3") && !problem.contains('\n'));
    assert_eq!(what(&stopped)[0], "failed");

    let start = format!("/api/v1/me/spaces/{id}/start");
    let begun: CreatorSpace = mirren.post(&start, json!({})).await.ok().json();
    assert_eq!((begun.state, begun.problem), (Lifecycle::Starting, None));
}

#[tokio::test]
async fn a_creator_can_have_only_so_many_spaces_and_a_node_only_so_many_awake() {
    let (platform, mut node, mut mirren) = studio().await;
    let mut spaces = Vec::new();
    for _ in 0..2 {
        spaces.push(create(&mut mirren, started(json!({}))).await);
    }
    let full = mirren.post("/api/v1/me/spaces", started(json!({}))).await;
    assert_eq!(full.error(), refusal(409, "hosting_full"));
    // It was not half made either.
    assert_eq!(mine(&mut mirren).await.spaces.len(), 2);
    // One that is awake can start again.
    let path = |space: &CreatorSpace, what| format!("/api/v1/me/spaces/{}/{what}", space.space_id);
    mirren
        .post(&path(&spaces[0], "start"), json!({}))
        .await
        .ok();
    mirren.post(&path(&spaces[0], "stop"), json!({})).await.ok();
    create(&mut mirren, started(json!({}))).await;
    node.settle(&platform).await;
    assert_eq!(node.running.len(), 2);

    for _ in 3..MAX_SPACES {
        create(&mut mirren, draft()).await;
    }
    let answer = mirren.post("/api/v1/me/spaces", draft()).await;
    assert_eq!(answer.error(), refusal(409, "too_many_spaces"));
}

// ------------------------------------------------------ More than one node

#[tokio::test]
async fn a_full_node_leaves_a_new_space_to_the_next_one() {
    let (platform, mut first, mut mirren) = studio().await;
    let mut second = Node::with("node-2", "boot-1", catalogue());
    second.catalogue.max_spaces = 1;
    second.settle(&platform).await;
    let node_of = |space: &CreatorSpace| {
        let space = platform.app.store.made_space(&space.space_id);
        space.unwrap().unwrap().node_id
    };
    for _ in 0..2 {
        let space = create(&mut mirren, started(json!({}))).await;
        assert_eq!(node_of(&space), "node-1");
    }
    // One that is not started yet goes to where it can start.
    let waits = create(&mut mirren, draft()).await;
    assert_eq!(node_of(&waits), "node-2");
    let third = create(&mut mirren, started(json!({}))).await;
    assert_eq!(node_of(&third), "node-2");
    second.settle(&platform).await;
    first.settle(&platform).await;
    assert_eq!(second.runs(), [&*third.space_id].into());
    assert_eq!(first.running.len(), 2);

    let answer = mirren.post("/api/v1/me/spaces", started(json!({}))).await;
    assert_eq!(answer.error(), refusal(409, "hosting_full"));
    assert_eq!(mine(&mut mirren).await.spaces.len(), 4);
}

/// Which node has room can change after the look at it.
#[tokio::test(flavor = "multi_thread")]
async fn spaces_that_are_made_at_the_same_time_fill_every_node() {
    let (platform, _first, mirren) = studio().await;
    let mut second = Node::with("node-2", "boot-1", catalogue());
    second.settle(&platform).await;
    let mut tabs = tokio::task::JoinSet::new();
    for _ in 0..6 {
        let mut tab = mirren.clone();
        tabs.spawn(async move { tab.post("/api/v1/me/spaces", started(json!({}))).await });
    }
    let mut made = 0;
    for answer in tabs.join_all().await {
        if answer.status == StatusCode::CREATED {
            made += 1;
        } else {
            assert_eq!(answer.error(), refusal(409, "hosting_full"));
        }
    }
    assert_eq!(made, 4);
}

#[tokio::test]
async fn what_one_node_only_needs_does_not_hide_what_another_offers() {
    let (platform, _first, mut mirren) = studio().await;
    // On `node-1`, the cards are there only for the lounge.
    let mut offer = catalogue();
    offer.modules[1].offered = true;
    offer.modules[1].name = "Cards".into();
    Node::with("node-2", "boot-1", offer)
        .settle(&platform)
        .await;
    let ids = |offers: &Catalogue| -> Vec<String> {
        let modules = offers.modules.iter();
        modules.map(|module| module.id.to_string()).collect()
    };
    let path = "/api/v1/me/spaces/offers";
    let all: Catalogue = mirren.get(path).await.ok().json();
    assert_eq!(ids(&all), [LOUNGE, CARDS]);

    let build = json!({ "scene": "cantina", "modules": [{ "id": CARDS, "options": {} }] });
    let on_second = create(&mut mirren, draft_with(json!({ "build": build }))).await;
    let on_first = create(&mut mirren, draft()).await;
    let of = |space: &CreatorSpace| format!("{path}?space={}", space.space_id);
    let offers: Catalogue = mirren.get(&of(&on_second)).await.ok().json();
    assert_eq!(ids(&offers), [LOUNGE, CARDS]);
    // Its node would refuse the cards.
    let offers: Catalogue = mirren.get(&of(&on_first)).await.ok().json();
    assert_eq!(ids(&offers), [LOUNGE]);

    let own = format!("/api/v1/me/spaces/{}", on_second.space_id);
    let changed = draft_with(json!({ "name": "Renamed", "build": build }));
    let kept: CreatorSpace = mirren.put(&own, changed).await.ok().json();
    assert_eq!(json!(kept.build), build);
    let mut sorrel = creator(&platform, "sorrel").await;
    let answer = sorrel.get(&of(&on_second)).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
}

// ------------------------------------------- A node that comes back different

/// How the website says that Lowlight stands with a Space.
async fn stands(browser: &mut Browser, space_id: &str) -> EntryVerdict {
    let path = format!("/api/v1/spaces/{space_id}/galaxies");
    let reach: SpaceReach = browser.get(&path).await.ok().json();
    let mut galaxies = reach.galaxies.into_iter();
    galaxies
        .find(|reach| reach.galaxy_id == "lowlight")
        .unwrap()
        .support
}

/// `catalogue`, with a lounge that needs something else that no galaxy has.
fn other_lounge() -> Catalogue {
    let mut offer = catalogue();
    offer.modules[0].needs = names(&[CARDS, "sg.shared.capability.dice.v1"], &[]);
    offer.scenes[0].max_visitors = 7;
    offer
}

#[tokio::test]
async fn a_node_that_comes_back_with_other_modules_changes_who_can_enter() {
    let (platform, mut node, mut mirren) = studio().await;
    let build = json!({ "build": { "scene": "cantina", "modules": [{ "id": LOUNGE }] } });
    let id = create(&mut mirren, started(build.clone())).await.space_id;
    let asleep = create(&mut mirren, started(build)).await.space_id;
    node.settle(&platform).await;
    platform.advance(NOBODY_EXPECTED);
    node.running.get_mut(&asleep).unwrap().1 = SLEEP_AFTER;
    node.ask(&platform).await;
    assert_eq!(node.runs(), [&*id].into());
    visit_lounge(&platform, &id).await.ok();
    assert_eq!(stands(&mut mirren, &id).await, EntryVerdict::CanEnter);

    platform.advance(1);
    let mut node = Node::with("node-1", "boot-2", other_lounge());
    // The first thing it says is what it offers. It has not even been told what to run.
    let sync = node.message(platform.app.clock.now());
    let client = PlatformClient::new(&platform.public_url).unwrap();
    client
        .sync_spaces(&test_key("node-1"), &sync)
        .await
        .unwrap();
    for id in [&id, &asleep] {
        let EntryVerdict::Unsupported { galaxy, .. } = stands(&mut mirren, id).await else {
            panic!("the node will refuse Lowlight");
        };
        assert_eq!(galaxy.requirements, ["sg.shared.capability.dice.v1".into()]);
        assert_lacks_dice(&visit_lounge(&platform, id).await);
    }
    node.settle(&platform).await;
    assert_lacks_dice(&visit_lounge(&platform, &id).await);
    assert_eq!(room(&platform).await.2, 7);

    // And back again.
    platform.advance(1);
    Node::new("boot-3").settle(&platform).await;
    assert_eq!(stands(&mut mirren, &id).await, EntryVerdict::CanEnter);
    visit_lounge(&platform, &id).await.ok();
}

/// Somebody who could enter waits for the Space when its node starts again as another one.
#[tokio::test]
async fn whoever_waits_for_a_space_is_checked_against_what_then_runs() {
    let (platform, _old, mut mirren) = studio().await;
    let build = json!({ "build": { "scene": "cantina", "modules": [{ "id": LOUNGE }] } });
    let id = create(&mut mirren, started(build)).await.space_id;
    let restart = async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        platform.advance(1);
        let mut node = Node::with("node-1", "boot-2", other_lounge());
        node.settle(&platform).await;
    };
    let (answer, ()) = tokio::join!(visit_lounge(&platform, &id), restart);
    assert_lacks_dice(&answer);
}

// ------------------------------------------------------- Sleep and wake

#[tokio::test]
async fn an_unused_space_sleeps_and_the_next_visit_wakes_it() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    platform.advance(NOBODY_EXPECTED);
    node.idle(SLEEP_AFTER - 1);
    node.ask(&platform).await;
    assert_eq!(node.runs(), [&*id].into());
    node.idle(SLEEP_AFTER);
    node.ask(&platform).await;
    assert!(node.running.is_empty());
    assert_eq!(only(&mut mirren).await.state, Lifecycle::IdleSleeping);
    // Players see no difference.
    let rows = listed(&platform).await;
    assert!(matches!(
        rows[0].status,
        SpaceStatus::Open { visitors: 0, .. }
    ));

    // A galaxy that keeps its players out does not wake it either.
    let answer = visit(&platform, "tidewater", &id).await;
    assert_eq!(answer.error(), refusal(403, "space_not_approved"));
    assert!(node.ask(&platform).await.spaces.is_empty());

    let follow = async {
        loop {
            tokio::time::sleep(Duration::from_millis(50)).await;
            node.ask(&platform).await;
        }
    };
    let grant: VisitGrant = tokio::select! {
        answer = visit(&platform, "lowlight", &id) => answer.ok().json(),
        () = follow => unreachable!(),
    };
    assert_eq!(grant.space_id, id);
    assert_eq!(node.runs(), [&*id].into());
    let awake = only(&mut mirren).await;
    assert_eq!(awake.state, Lifecycle::Running);
    // It was never stopped, so it needs no new start.
    assert_eq!(what(&awake), ["started", "created"]);
}

#[tokio::test]
async fn a_space_does_not_sleep_while_someone_with_a_token_may_still_come() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    platform.advance(NOBODY_EXPECTED);
    node.ask(&platform).await;
    visit(&platform, "lowlight", &id).await.ok();
    node.idle(SLEEP_AFTER);
    node.ask(&platform).await;
    platform.advance(120);
    node.ask(&platform).await;
    assert_eq!(node.runs(), [&*id].into());
    platform.advance(NOBODY_EXPECTED);
    node.ask(&platform).await;
    assert!(node.running.is_empty());
}

#[tokio::test]
async fn a_sleeping_space_makes_room_for_another_and_waits_when_there_is_none() {
    let (platform, mut node, mut mirren) = studio().await;
    let first = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    platform.advance(NOBODY_EXPECTED);
    node.idle(SLEEP_AFTER);
    node.ask(&platform).await;
    for _ in 0..2 {
        create(&mut mirren, started(json!({}))).await;
    }
    node.settle(&platform).await;
    let answer = visit(&platform, "lowlight", &first).await;
    assert_eq!(answer.error(), refusal(409, "hosting_full"));
}

#[tokio::test]
async fn spaces_go_on_after_the_platform_or_the_node_starts_again() {
    let folder = support::TempDir::new();
    let open = || SqliteStore::open(&folder.path("platform.sqlite")).unwrap();
    let platform = start(open()).await;
    let mut node = Node::new("boot-1");
    node.settle(&platform).await;
    let mut mirren = creator(&platform, "mirren").await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    let wanted = node.settle(&platform).await;
    platform.stop().await;

    let platform = start(open()).await;
    node.idle(SLEEP_AFTER);
    assert_eq!(node.ask(&platform).await.spaces, wanted.spaces);
    visit(&platform, "lowlight", &id).await.ok();

    let mut node = Node::new("boot-2");
    platform.advance(1);
    assert_eq!(node.ask(&platform).await.spaces, wanted.spaces);
    // Until it says so, the new start of the node does not run the Space.
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(409, "space_waking"));
    node.ask(&platform).await;
    visit(&platform, "lowlight", &id).await.ok();
}

#[tokio::test]
async fn a_space_is_offline_while_its_node_is_silent() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    platform.advance(REACHABLE_SECS);
    assert_eq!(listed(&platform).await[0].status, SpaceStatus::Offline);
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(409, "space_not_open"));
    // Its creator can still stop it.
    let stop = format!("/api/v1/me/spaces/{id}/stop");
    mirren.post(&stop, json!({})).await.ok();
    assert!(node.ask(&platform).await.spaces.is_empty());
}

// -------------------------------------------------------- Who may enter

#[tokio::test]
async fn a_space_by_link_is_on_no_list_and_open_to_whoever_has_it() {
    let (platform, mut node, mut mirren) = studio().await;
    let by_link = json!({ "access": { "kind": "link" }, "listed": false });
    let space = create(&mut mirren, started(by_link)).await;
    node.settle(&platform).await;
    assert!(listed(&platform).await.is_empty());
    assert!(on_terminals(&platform, "lowlight").await.is_empty());
    let drawn = platform
        .browser()
        .get("/api/v1/spaces?on=terminal&galaxy=lowlight")
        .await;
    assert!(drawn.ok().json::<Vec<SpaceRow>>().is_empty());

    let link = EntryLink::parse(&space.link).unwrap();
    assert_eq!(EntryLink::parse(&space.launch_uri), Some(link.clone()));
    assert_eq!(link.platform, platform.public_url);
    let mut stranger = platform.browser();
    let path = format!("/api/v1/spaces/{}", link.space_id);
    let row: SpaceRow = stranger.get(&path).await.ok().json();
    assert_eq!(row.name, "The Quiet Table");
    let links: Value = stranger
        .get(&format!("{path}/entry-link"))
        .await
        .ok()
        .json();
    assert_eq!(links["launch_uri"], space.launch_uri);
    visit(&platform, "lowlight", &link.space_id).await.ok();
    // A galaxy can still decide about it.
    let spaces: Vec<OriginSpace> = as_galaxy(
        &platform,
        "lowlight",
        Method::GET,
        "/api/v1/origin/spaces",
        None,
    )
    .await
    .ok()
    .json();
    assert_eq!(spaces.len(), 1);
    assert!(spaces[0].allowed && !spaces[0].on_terminals);
}

#[tokio::test]
async fn a_space_for_a_guild_takes_its_members_only() {
    let (platform, mut node, mut mirren) = studio().await;
    let guild = json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" });
    mirren.post("/api/v1/communities", guild).await.ok();
    let access = json!({ "access": { "kind": "community", "slug": "the-long-table" } });
    let id = create(&mut mirren, started(access.clone())).await.space_id;
    node.settle(&platform).await;
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(403, "guild_members_only"));
    // Its chapter on Lowlight.
    let member = visit_from(&platform, "lowlight", Some("77"), &id).await;
    member.ok();

    // Someone else's guild cannot be used.
    let mut sorrel = creator(&platform, "sorrel").await;
    let answer = sorrel.post("/api/v1/me/spaces", draft_with(access)).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
}

#[tokio::test]
async fn a_galaxy_can_block_a_space_for_its_own_players() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    let entry = format!("/api/v1/origin/spaces/{id}/entry");
    let rule = |rule: &str| Some(json!({ "rule": rule }));
    let block = as_galaxy(&platform, "lowlight", Method::PUT, &entry, rule("block"));
    block.await.ok();
    let allow = as_galaxy(&platform, "tidewater", Method::PUT, &entry, rule("allow"));
    allow.await.ok();
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(403, "space_not_approved"));
    assert!(on_terminals(&platform, "lowlight").await.is_empty());
    visit(&platform, "tidewater", &id).await.ok();
}

// ------------------------------------------------------------- Takedown

#[tokio::test]
async fn the_operator_can_take_any_space_down_at_once() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    let takedown = format!("/api/v1/admin/spaces/{id}/takedown");
    let empty = Some(json!({ "reason": "" }));
    let answer = operate(&platform, Method::PUT, &takedown, empty).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
    let reason = Some(json!({ "reason": "It advertises credits." }));
    operate(&platform, Method::PUT, &takedown, reason)
        .await
        .ok();

    // Before its node has even asked.
    let answer = visit(&platform, "lowlight", &id).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
    assert!(listed(&platform).await.is_empty());
    assert!(on_terminals(&platform, "lowlight").await.is_empty());
    node.ask(&platform).await;
    assert!(node.running.is_empty());

    let own = format!("/api/v1/me/spaces/{id}");
    let down = only(&mut mirren).await;
    assert_eq!(down.state, Lifecycle::TakenDown);
    assert_eq!(
        down.takedown_reason.as_deref(),
        Some("It advertises credits.")
    );
    for answer in [
        mirren.put(&own, started(json!({}))).await,
        mirren.post(&format!("{own}/start"), json!({})).await,
        mirren.post(&format!("{own}/stop"), json!({})).await,
        mirren.delete(&own).await,
    ] {
        assert_eq!(answer.error(), refusal(403, "taken_down"));
    }

    operate(&platform, Method::DELETE, &takedown, None)
        .await
        .ok();
    let back = only(&mut mirren).await;
    assert_eq!(back.state, Lifecycle::Stopped);
    assert_eq!(what(&back)[..2], ["restored", "taken_down"]);
    let spaces: Vec<AdminSpace> = operate(&platform, Method::GET, "/api/v1/admin/spaces", None)
        .await
        .ok()
        .json();
    assert_eq!((&*spaces[0].owner, spaces.len()), ("mirren", 1));
    assert_eq!(spaces[0].space, back);
    mirren.post(&format!("{own}/start"), json!({})).await.ok();
    node.settle(&platform).await;
    visit(&platform, "lowlight", &id).await.ok();
}

#[tokio::test]
async fn a_takedown_stays_on_record_however_much_happens_after_it() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, draft()).await.space_id;
    let takedown = format!("/api/v1/admin/spaces/{id}/takedown");
    let reason = Some(json!({ "reason": "Spam." }));
    operate(&platform, Method::PUT, &takedown, reason)
        .await
        .ok();
    operate(&platform, Method::DELETE, &takedown, None)
        .await
        .ok();
    let own = format!("/api/v1/me/spaces/{id}");
    for _ in 0..60 {
        node.ask(&platform).await;
        mirren.put(&own, draft()).await.ok();
    }
    let space = only(&mut mirren).await;
    assert!(space.log.len() <= 60);
    let kept = space.log.iter().filter(|entry| entry.by == "operator");
    assert_eq!(kept.count(), 2);
}

// ------------------------------------------------------------- The node

#[tokio::test]
async fn only_the_nodes_own_fresh_reports_are_taken() {
    let (platform, mut node, _mirren) = studio().await;
    let client = PlatformClient::new(&platform.public_url).unwrap();
    let now = platform.app.clock.now();
    let send = |key: &'static str, sync: NodeSync| {
        let client = &client;
        async move {
            match client.sync_spaces(&test_key(key), &sync).await {
                Ok(_) => "taken".to_owned(),
                Err(ClientError::Refused { error, .. }) => error.code,
                Err(other) => panic!("{other}"),
            }
        }
    };
    let good = node.message(now);
    assert_eq!(send("node-2", good.clone()).await, "invalid_sync");
    let elsewhere = NodeSync {
        audience: "elsewhere.test".into(),
        ..good.clone()
    };
    assert_eq!(send("node-1", elsewhere).await, "invalid_sync");
    let another = NodeSync {
        node_id: "node-2".into(),
        ..good.clone()
    };
    assert_eq!(send("node-1", another).await, "invalid_sync");
    let late = NodeSync {
        sent_at_unix: now - 61,
        ..good.clone()
    };
    assert_eq!(send("node-1", late).await, "clock_skew");
    assert_eq!(send("node-1", good.clone()).await, "taken");
    assert_eq!(send("node-1", good).await, "stale_sync");
}

#[tokio::test]
async fn how_many_visitors_a_space_has_comes_from_its_node_alone() {
    let (platform, mut node, mut mirren) = studio().await;
    let id = create(&mut mirren, started(json!({}))).await.space_id;
    node.settle(&platform).await;
    let now = platform.app.clock.now();
    let heartbeat = NodeHeartbeat {
        node_id: "node-1".into(),
        audience: AUDIENCE.into(),
        boot_id: "boot".into(),
        seq: 1,
        sent_at_unix: now,
        spaces: vec![HostedSpace {
            space_id: id.clone(),
            scene_id: "classic/cantina".into(),
            visitors: 3,
            max_visitors: 40,
            galaxies: ["lowlight".to_owned()].into(),
            requirements: Default::default(),
            present: Default::default(),
        }],
    };
    platform.app.live.accept(heartbeat, now).unwrap();
    assert_eq!(only(&mut mirren).await.visitors, 3);
    let status = listed(&platform).await.remove(0).status;
    assert!(matches!(status, SpaceStatus::Open { visitors: 3, .. }));
    // A report does not change what the Space requires.
    let reach: SpaceReach = mirren
        .get(&format!("/api/v1/spaces/{id}/galaxies"))
        .await
        .ok()
        .json();
    assert!(!reach.requires.unwrap().asset_packs.is_empty());
}

// ------------------------------------------------------------- Accounts

#[tokio::test]
async fn spaces_are_in_the_export_and_go_with_the_account() {
    let (platform, mut node, mut mirren) = studio().await;
    let space = create(&mut mirren, started(json!({}))).await;
    node.settle(&platform).await;
    let entry = format!("/api/v1/origin/spaces/{}/entry", space.space_id);
    let rule = Some(json!({ "rule": "allow" }));
    as_galaxy(&platform, "tidewater", Method::PUT, &entry, rule)
        .await
        .ok();
    let export: Value = mirren.get("/api/v1/me/export").await.ok().json();
    let exported = export.to_string();
    assert!(exported.contains("The Quiet Table"), "{exported}");

    mirren.delete("/api/v1/me").await.ok();
    node.ask(&platform).await;
    assert!(node.running.is_empty());
    assert!(listed(&platform).await.is_empty());
    let answer = visit(&platform, "lowlight", &space.space_id).await;
    assert_eq!(answer.error(), refusal(404, "unknown_space"));
}

// ------------------------------------------------------------- The pages

#[tokio::test(flavor = "multi_thread")]
async fn a_creator_makes_and_runs_a_space_on_the_website() {
    let (platform, mut node, mut mirren) = studio().await;
    let guild = json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" });
    mirren.post("/api/v1/communities", guild).await.ok();
    let arguments = [&*cookies(&mirren)];
    let follow = async {
        loop {
            node.ask(&platform).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::select! {
        () = run_page(&platform, "make_a_room.mjs", &arguments) => {}
        () = follow => unreachable!(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_room_that_stopped_for_good_offers_nothing_that_cannot_work() {
    let (platform, mut node, mut mirren) = studio().await;
    create(&mut mirren, started(json!({}))).await;
    node.settle(&platform).await;
    let path = "/api/v1/admin/creators/mirren";
    operate(&platform, Method::DELETE, path, None).await.ok();
    run_page(&platform, "rooms_that_stopped.mjs", &[&cookies(&mirren)]).await;
}
