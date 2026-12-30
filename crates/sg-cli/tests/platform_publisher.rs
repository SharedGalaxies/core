//! What a Shared Core node tells the Platform, and what visitors notice of it: nothing.

use std::fs;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use sg_cli::config::{ServerConfig, SharedCore};
use sg_cli::keys::{encode_verifying_key, generate_keypair, parse_signing_key, GeneratedKeypair};
use sg_cli::platform::{Cadence, PlatformConfig, Publisher, Reporter};
use sg_cli::{generate_admission_id, mint_adapter_token, mint_visit_token};
use sg_collision::classic_cantina_collision;
use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
use sg_modules::{AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_platform::app::{App, Clock};
use sg_platform::config::{
    Config, GalaxyConfig, GalaxyStatus, NodeConfig, Opening, Secrets, SpaceConfig as ListedSpace,
};
use sg_platform::store::{Choice, SqliteStore};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::signed::open;
use sg_platform_api::{
    Access, HeartbeatReport, NodeHeartbeat, PresenceKey, Rule, SpaceStatus, VisitRequest,
    MAX_REQUEST_BYTES,
};
use sg_proto::{
    AdapterHello, CharacterShell, EnterSpaceRequest, EnterSpaceResponse, ErrorCode, LeaveSpace,
    MoveIntent, Payload, SgEnvelope, SpatialChat, Transform, WireFormat,
};
use sg_space::{
    AdapterTokenVerifier, SpaceConfig, SpaceManager, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const AUDIENCE: &str = "platform.test";
const NODE: &str = "node-1";
const CANTINA: &str = "cantina";
const LOUNGE: &str = "lounge";
const LOWLIGHT: &str = "lowlight";
const TIDEWATER: &str = "tidewater";
const SOON: Duration = Duration::from_secs(5);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("sg-cli-publisher-{}-{id}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ------------------------------------------------------------ A Platform that listens

/// Takes heartbeats as the Platform does and answers with whatever status it is told to.
struct Ear {
    url: String,
    heard: Arc<Heard>,
}

struct Heard {
    node_key: GeneratedKeypair,
    status: AtomicU16,
    reports: Mutex<Vec<(Instant, NodeHeartbeat)>>,
}

impl Ear {
    async fn start() -> Self {
        let heard = Arc::new(Heard {
            node_key: generate_keypair(),
            status: AtomicU16::new(204),
            reports: Mutex::default(),
        });
        let router = Router::new()
            .route("/api/v1/nodes/{node_id}/heartbeat", post(hear))
            .with_state(heard.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        Self { url, heard }
    }

    fn answer(&self, status: u16) {
        self.heard.status.store(status, Ordering::Relaxed);
    }

    fn reports(&self) -> Vec<(Instant, NodeHeartbeat)> {
        self.heard.reports.lock().unwrap().clone()
    }

    /// Waits for the `count`th report.
    async fn report(&self, count: usize) -> NodeHeartbeat {
        let deadline = Instant::now() + SOON;
        loop {
            if let Some((_, report)) = self.reports().get(count - 1) {
                return report.clone();
            }
            assert!(Instant::now() < deadline, "no report {count}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

async fn hear(
    State(heard): State<Arc<Heard>>,
    UrlPath(node_id): UrlPath<String>,
    Json(report): Json<HeartbeatReport>,
) -> StatusCode {
    let key = parse_signing_key(&heard.node_key.private_key).unwrap();
    let opened = open::<NodeHeartbeat>(&report.heartbeat, &[key.verifying_key()]).unwrap();
    assert_eq!(node_id, NODE);
    let mut reports = heard.reports.lock().unwrap();
    reports.push((Instant::now(), opened.record));
    StatusCode::from_u16(heard.status.load(Ordering::Relaxed)).unwrap()
}

// ------------------------------------------------------------ Adapters

struct Adapter {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    galaxy: String,
    next_seq: u64,
}

impl Adapter {
    async fn connect(node: SocketAddr, galaxy: &str, auth_token: String) -> Self {
        let (adapter, reply) = Self::say_hello(node, galaxy, auth_token).await;
        assert!(matches!(reply, Payload::CoreWelcome(_)), "{reply:?}");
        adapter
    }

    async fn say_hello(node: SocketAddr, galaxy: &str, auth_token: String) -> (Self, Payload) {
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{node}/"))
            .await
            .unwrap();
        let mut adapter = Self {
            socket,
            galaxy: galaxy.into(),
            next_seq: 1,
        };
        let hello = AdapterHello {
            origin_galaxy_id: galaxy.into(),
            adapter_name: "publisher-test".into(),
            adapter_version: "0.1.0".into(),
            supports: vec![SYS_SPATIAL_V1.into()],
            asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
            auth_token,
            ..Default::default()
        };
        adapter.send(0, hello).await;
        let reply = adapter.receive().await;
        (adapter, reply)
    }

    async fn send(&mut self, visit_id: u64, payload: impl Into<Payload>) {
        let envelope = SgEnvelope::new(self.next_seq, visit_id, payload);
        self.next_seq += 1;
        let bytes = WireFormat::Protobuf.encode(&envelope).unwrap();
        self.socket.send(Message::Binary(bytes)).await.unwrap();
    }

    async fn receive(&mut self) -> Payload {
        let message = tokio::time::timeout(SOON, self.socket.next()).await;
        let message = message.expect("nothing arrives").unwrap().unwrap();
        let envelope = WireFormat::Protobuf.decode(&message.into_data()).unwrap();
        envelope.payload.unwrap()
    }

    /// Receives until a payload fits.
    async fn receive_until(&mut self, fits: impl Fn(&Payload) -> bool) {
        while !fits(&self.receive().await) {}
    }

    async fn ask_to_enter(
        &mut self,
        space_id: &str,
        character: &str,
        token: &str,
    ) -> EnterSpaceResponse {
        let shell = CharacterShell {
            canonical_character_id: character.into(),
            origin_galaxy_id: self.galaxy.clone(),
            display_name: character.into(),
            species_template: "object/creature/player/shared_human_male.iff".into(),
            scale: 1.0,
            ..Default::default()
        };
        let request = EnterSpaceRequest {
            space_id: space_id.into(),
            visit_token: token.into(),
            character_shell: Some(shell),
            ..Default::default()
        };
        self.send(0, request).await;
        loop {
            if let Payload::EnterSpaceResp(answer) = self.receive().await {
                return answer;
            }
        }
    }

    async fn enter(&mut self, space_id: &str, character: &str, token: &str) -> u64 {
        let answer = self.ask_to_enter(space_id, character, token).await;
        assert_eq!(answer.rejection, None);
        answer.visit_id
    }

    #[track_caller]
    fn expect_invalid_token(answer: EnterSpaceResponse) {
        let rejection = answer.rejection.expect("the token was accepted");
        assert_eq!(rejection.code(), ErrorCode::InvalidVisitToken);
    }
}

fn adapter_token(issuer: &GeneratedKeypair, galaxy: &str, audience: Option<&str>) -> String {
    let key = parse_signing_key(&issuer.private_key).unwrap();
    mint_adapter_token(key, galaxy.into(), 300, None, audience.map(Into::into)).unwrap()
}

fn visit_token(
    issuer: &GeneratedKeypair,
    galaxy: &str,
    character: &str,
    audience: Option<&str>,
) -> String {
    mint_visit_token(
        parse_signing_key(&issuer.private_key).unwrap(),
        galaxy.into(),
        character.into(),
        CANTINA.into(),
        300,
        None,
        audience.map(Into::into),
        Some(generate_admission_id()),
    )
    .unwrap()
}

// ------------------------------------------------------------ When a node reports

/// A cantina for three whose node reports with its own timing.
struct Node {
    gateway: GatewayServer,
    publisher: Publisher,
    issuer: GeneratedKeypair,
    _dir: TempDir,
}

impl Node {
    async fn start(ear: &Ear, cadence: Cadence) -> Self {
        Self::start_with(ear, cadence, Some(presence_key())).await
    }

    async fn start_with(ear: &Ear, cadence: Cadence, presence: Option<PresenceKey>) -> Self {
        let issuer = generate_keypair();
        let trusted = parse_signing_key(&issuer.private_key).unwrap();
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([trusted.verifying_key()]));
        let cantina = SpaceConfig {
            space_id: CANTINA.into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            scene: classic_cantina_collision().into(),
            max_visitors: 3,
            spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
            requirements: requirements(),
            moderators: Default::default(),
        };
        manager.host(cantina).unwrap();
        let adapters = AdapterTokenVerifier::new([trusted.verifying_key()]);
        let handler = SpaceGatewayHandler::authenticated(manager, adapters);

        let dir = TempDir::new();
        let config = PlatformConfig {
            url: ear.url.clone(),
            audience: AUDIENCE.into(),
            node_id: NODE.into(),
            node_key_file: "node.key".into(),
            presence_key_file: presence.is_some().then(|| "presence.key".into()),
        };
        if let Some(key) = presence {
            fs::write(dir.path().join("presence.key"), key.encode() + "\n").unwrap();
        }
        let node_key = &ear.heard.node_key.private_key;
        fs::write(dir.path().join("node.key"), node_key).unwrap();
        let occupancy = handler.occupancy_reader();
        let reporter = Reporter::new(&config, Some(dir.path()), occupancy, cadence).unwrap();
        let gateway = GatewayServer::bind("127.0.0.1:0", GatewayConfig::new(handler));
        Self {
            gateway: gateway.await.unwrap(),
            publisher: reporter.start(),
            issuer,
            _dir: dir,
        }
    }

    async fn adapter(&self) -> Adapter {
        let auth = adapter_token(&self.issuer, LOWLIGHT, None);
        Adapter::connect(self.gateway.local_addr(), LOWLIGHT, auth).await
    }

    async fn enter(&self, adapter: &mut Adapter, character: &str) -> u64 {
        let token = visit_token(&self.issuer, LOWLIGHT, character, None);
        adapter.enter(CANTINA, character, &token).await
    }
}

fn presence_key() -> PresenceKey {
    PresenceKey::from_bytes([42; 32])
}

fn requirements() -> SpaceRequirements {
    SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
    )
}

/// Looks often, and otherwise reports only when something happens.
fn only_edges() -> Cadence {
    Cadence {
        interval: Duration::from_secs(3600),
        watch: Duration::from_millis(5),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_node_reports_at_once_and_then_on_the_beat() {
    assert_eq!(Cadence::default().interval, Duration::from_secs(15));
    let ear = Ear::start().await;
    let interval = Duration::from_millis(200);
    let cadence = Cadence {
        interval,
        ..Default::default()
    };
    let started = Instant::now();
    let node = Node::start(&ear, cadence).await;
    ear.report(4).await;

    let reports = ear.reports();
    assert!(reports[0].0 - started < interval * 10);
    let first = &reports[0].1;
    assert_eq!((&*first.node_id, &*first.audience), (NODE, AUDIENCE));
    let [cantina] = &first.spaces[..] else {
        panic!("{first:?}");
    };
    assert_eq!(cantina.space_id, CANTINA);
    assert_eq!(cantina.scene_id, "classic/tatooine_cantina_s01");
    assert_eq!((cantina.visitors, cantina.max_visitors), (0, 3));
    assert_eq!(cantina.requirements, requirements());
    for (report, seq) in reports.iter().zip(1..) {
        assert_eq!((&report.1.boot_id, report.1.seq), (&first.boot_id, seq));
    }
    // Three intervals passed, less what the first report took to arrive.
    assert!(reports[3].0 - reports[0].0 > interval * 2);
    node.publisher.shutdown().await;

    let again = Node::start(&ear, only_edges()).await;
    let count = ear.reports().len();
    assert_ne!(ear.report(count + 1).await.boot_id, first.boot_id);
    drop(again);
}

#[tokio::test]
async fn a_room_that_empties_or_fills_is_reported_at_once() {
    let ear = Ear::start().await;
    let node = Node::start(&ear, only_edges()).await;
    ear.report(1).await;
    let mut adapter = node.adapter().await;

    node.enter(&mut adapter, "han").await;
    let report = ear.report(2).await;
    assert_eq!(report.spaces[0].visitors, 1);
    assert_eq!(report.spaces[0].galaxies, [LOWLIGHT.to_owned()].into());

    // One more visitor is news for the next beat only.
    let luke = node.enter(&mut adapter, "luke").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(ear.reports().len(), 2);

    let leia = node.enter(&mut adapter, "leia").await;
    assert_eq!(ear.report(3).await.spaces[0].visitors, 3);
    adapter.send(leia, LeaveSpace {}).await;
    assert_eq!(ear.report(4).await.spaces[0].visitors, 2);
    adapter.send(luke, LeaveSpace {}).await;
    drop(adapter);
    let mut last = ear.report(5).await;
    if last.spaces[0].visitors > 0 {
        last = ear.report(6).await;
    }
    assert_eq!(last.spaces[0].visitors, 0);
    assert!(last.spaces[0].galaxies.is_empty());
}

#[tokio::test]
async fn a_report_marks_who_is_there_without_naming_them() {
    const CHARACTERS: [&str; 3] = ["han", "luke", "leia"];
    let ear = Ear::start().await;
    let cadence = Cadence {
        interval: Duration::from_millis(50),
        ..only_edges()
    };
    let node = Node::start(&ear, cadence).await;
    assert!(ear.report(1).await.spaces[0].present.is_empty());
    let mut adapter = node.adapter().await;
    for character in CHARACTERS {
        node.enter(&mut adapter, character).await;
    }
    let entered = ear.reports().len();
    let (one, next) = (ear.report(entered + 2).await, ear.report(entered + 3).await);
    for report in [&one, &next] {
        let marks = CHARACTERS.map(|character| {
            presence_key().mark(&report.boot_id, report.seq, CANTINA, LOWLIGHT, character)
        });
        assert_eq!(report.spaces[0].present, marks.into());
        // Whoever reads a report has all of this but the key.
        let guesses = CHARACTERS.map(|character| {
            let guess = PresenceKey::from_bytes([0; 32]);
            guess.mark(&report.boot_id, report.seq, CANTINA, LOWLIGHT, character)
        });
        assert!(report.spaces[0].present.is_disjoint(&guesses.into()));
        let text = serde_json::to_string(report).unwrap();
        for character in CHARACTERS {
            assert!(!text.contains(&format!("\"{character}\"")), "{text}");
        }
    }
    // Nobody can be followed from one report to the next.
    assert!(one.spaces[0].present.is_disjoint(&next.spaces[0].present));
}

#[tokio::test]
async fn a_node_without_a_presence_key_says_how_many_are_there_and_not_who() {
    let ear = Ear::start().await;
    let cadence = Cadence {
        interval: Duration::from_millis(50),
        ..only_edges()
    };
    let node = Node::start_with(&ear, cadence, None).await;
    let mut adapter = node.adapter().await;
    node.enter(&mut adapter, "han").await;
    let entered = ear.reports().len();
    let report = ear.report(entered + 2).await;
    assert_eq!(report.spaces[0].visitors, 1);
    assert!(report.spaces[0].present.is_empty());
}

#[tokio::test]
async fn a_stopping_node_says_that_it_hosts_nothing() {
    let ear = Ear::start().await;
    let node = Node::start(&ear, only_edges()).await;
    let first = ear.report(1).await;
    node.publisher.shutdown().await;
    let (_, last) = ear.reports().pop().unwrap();
    assert_eq!(last.boot_id, first.boot_id);
    assert!(last.seq > first.seq);
    assert!(last.spaces.is_empty());
    assert_eq!(ear.reports().len(), 2);
}

#[tokio::test]
async fn a_platform_that_refuses_is_asked_less_and_less_until_it_agrees() {
    let ear = Ear::start().await;
    ear.answer(500);
    let step = Duration::from_millis(100);
    let cadence = Cadence {
        interval: Duration::from_secs(3600),
        first_retry: step,
        longest_retry: step * 3,
        ..Default::default()
    };
    let node = Node::start(&ear, cadence).await;
    ear.report(5).await;
    let reports = ear.reports();
    let waited = |at: usize| reports[at].0 - reports[at - 1].0;
    for (at, steps) in [(1, 1), (2, 2), (3, 3), (4, 3)] {
        // A little less, because a report is timed on arrival.
        assert!(waited(at) > step * steps - step / 2, "{:?}", waited(at));
    }
    assert!(waited(4) < step * 30);

    ear.answer(204);
    let count = ear.reports().len();
    ear.report(count + 1).await;
    let count = ear.reports().len();
    tokio::time::sleep(step * 5).await;
    assert_eq!(ear.reports().len(), count);
    for ((_, report), seq) in ear.reports().iter().zip(1..) {
        assert_eq!(report.seq, seq);
    }
    drop(node);
}

// ------------------------------------------------------------ `shared-core` configuration

/// The configuration of a node with a cantina and a lounge, with `tables` added.
fn node_config(adapter_key: &GeneratedKeypair, audience: Option<&str>, tables: &str) -> String {
    let audience = audience.map_or_else(String::new, |name| format!("node_audience = \"{name}\""));
    let spaces = [CANTINA, LOUNGE].map(|space_id| {
        format!(
            r#"
            [[spaces]]
            space_id = "{space_id}"
            builtin_fixture = "classic-cantina"
            "#
        )
    });
    format!(
        r#"
        bind = "127.0.0.1:0"
        {audience}
        [scoped_issuer_public_keys]
        {LOWLIGHT} = ["{key}"]
        {TIDEWATER} = ["{key}"]
        {tables}
        {}
        "#,
        spaces.concat(),
        key = adapter_key.public_key,
    )
}

/// The `[platform]` table for a Platform at `url`, whose key file it writes to `dir`.
fn platform_table(dir: &TempDir, url: &str, node_key: &GeneratedKeypair) -> String {
    fs::write(dir.path().join("node.key"), &node_key.private_key).unwrap();
    fs::write(dir.path().join("presence.key"), presence_key().encode()).unwrap();
    format!(
        r#"
        [platform]
        url = "{url}"
        audience = "{AUDIENCE}"
        node_id = "{NODE}"
        node_key_file = "node.key"
        presence_key_file = "presence.key"
        "#
    )
}

async fn start(config: &str, dir: &TempDir) -> SharedCore {
    let config = ServerConfig::from_toml_str(config).unwrap();
    config.start_server(Some(dir.path())).await.unwrap()
}

#[tokio::test]
async fn a_platform_table_that_cannot_work_is_refused() {
    let dir = TempDir::new();
    let key = generate_keypair();
    let table = platform_table(&dir, "http://127.0.0.1:9", &key);
    let attempt = async |audience: Option<&str>, table: &str| {
        let config = ServerConfig::from_toml_str(&node_config(&key, audience, table))?;
        config.start_server(Some(dir.path())).await.map(drop)
    };
    attempt(Some(NODE), &table).await.unwrap();

    fs::write(dir.path().join("bad.key"), "not a key").unwrap();
    for (audience, table, expected) in [
        (None, table.clone(), "node_audience"),
        (Some(" "), table.clone(), "node_audience"),
        (Some(NODE), table.replace("http:", "ftp:"), "platform.url"),
        (
            Some(NODE),
            table.replace("http://127.0.0.1:9", "http://platform.example"),
            "platform.url",
        ),
        (Some(NODE), table.replace(AUDIENCE, ""), "platform.audience"),
        (Some(NODE), table.replace(NODE, ""), "platform.node_id"),
        (
            Some(NODE),
            table.replace("node.key", "missing.key"),
            "missing.key",
        ),
        (
            Some(NODE),
            table.replace("node.key", "bad.key"),
            "base64 Ed25519",
        ),
        (
            Some(NODE),
            table.replace("presence.key", "missing.key"),
            "`platform.presence_key_file`",
        ),
        (
            Some(NODE),
            table.replace("presence.key", "bad.key"),
            "`sg-platform init`",
        ),
        (
            Some(NODE),
            table.replace("node_id", "nodeid"),
            "unknown field `nodeid`",
        ),
    ] {
        let refused = attempt(audience, &table).await.expect_err(expected);
        let refused = format!("{refused:#}");
        assert!(refused.contains(expected), "{refused}");
        assert!(!refused.contains("not a key") && !refused.contains(&key.private_key));
    }
}

/// The resolver takes all of these requirements, and the Platform would never read a report of them.
/// A room that is empty does not hide that it is too much when it is full.
#[tokio::test]
async fn a_node_whose_reports_could_get_too_long_does_not_start() {
    let dir = TempDir::new();
    let key = generate_keypair();
    let platform = platform_table(&dir, "http://127.0.0.1:9", &key);
    let start = async |capabilities: usize, max_visitors: usize, platform: &str| {
        let uses: Vec<String> = (0..capabilities)
            .map(|n| format!("\"sg.shared.capability.n{n:0>39}.v1\""))
            .collect();
        assert!(uses.iter().all(|id| id.len() == 64 + 2));
        let tables = format!(
            r#"
            [[spaces]]
            space_id = "museum"
            builtin_fixture = "classic-cantina"
            max_visitors = {max_visitors}
            uses = [{}]
            {platform}
            "#,
            uses.join(", ")
        );
        let config = ServerConfig::from_toml_str(&node_config(&key, Some(NODE), &tables))?;
        config.start_server(Some(dir.path())).await.map(drop)
    };

    let refused = start(1000, 64, &platform).await.unwrap_err();
    let refused = format!("{refused:#}");
    assert!(refused.contains("too long"), "{refused}");
    assert!(refused.contains(&MAX_REQUEST_BYTES.to_string()));
    // Without a Platform there is nobody to report to.
    start(1000, 64, "").await.unwrap();

    start(500, 64, &platform).await.unwrap();
    start(500, 1000, &platform).await.unwrap_err();
    // Without a presence key a report has no marks.
    let unmarked = platform.replace("presence_key_file = \"presence.key\"", "");
    start(500, 1000, &unmarked).await.unwrap();
}

#[tokio::test]
async fn visit_issuers_separate_the_keys() {
    let dir = TempDir::new();
    let (adapters, visits) = (generate_keypair(), generate_keypair());
    let issuers = format!(
        "[visit_issuers]\n{LOWLIGHT} = [\"{}\"]\n{TIDEWATER} = []",
        visits.public_key
    );
    let core = start(&node_config(&adapters, None, &issuers), &dir).await;
    let node = core.local_addr();

    let forged = adapter_token(&visits, LOWLIGHT, None);
    let (_, reply) = Adapter::say_hello(node, LOWLIGHT, forged).await;
    let Payload::ErrorResponse(refusal) = reply else {
        panic!("a visit key opened a connection: {reply:?}");
    };
    assert_eq!(refusal.code(), ErrorCode::InvalidAdapterToken);

    let auth = adapter_token(&adapters, LOWLIGHT, None);
    let mut lowlight = Adapter::connect(node, LOWLIGHT, auth).await;
    let forged = visit_token(&adapters, LOWLIGHT, "han", None);
    let answer = lowlight.ask_to_enter(CANTINA, "han", &forged).await;
    Adapter::expect_invalid_token(answer);
    let token = visit_token(&visits, LOWLIGHT, "han", None);
    lowlight.enter(CANTINA, "han", &token).await;

    // Each key speaks for its own galaxy.
    let auth = adapter_token(&adapters, TIDEWATER, None);
    let mut tidewater = Adapter::connect(node, TIDEWATER, auth).await;
    let foreign = visit_token(&visits, TIDEWATER, "bria", None);
    let answer = tidewater.ask_to_enter(CANTINA, "bria", &foreign).await;
    Adapter::expect_invalid_token(answer);
    core.shutdown().await;
}

#[tokio::test]
async fn without_visit_issuers_one_key_does_both() {
    let dir = TempDir::new();
    let key = generate_keypair();
    let core = start(&node_config(&key, None, ""), &dir).await;
    let auth = adapter_token(&key, LOWLIGHT, None);
    let mut adapter = Adapter::connect(core.local_addr(), LOWLIGHT, auth).await;
    let token = visit_token(&key, LOWLIGHT, "han", None);
    adapter.enter(CANTINA, "han", &token).await;
    core.shutdown().await;
}

#[test]
fn visit_issuers_that_let_nobody_in_are_refused() {
    let key = generate_keypair();
    for (table, expected) in [
        ("[visit_issuers]", "nobody could enter"),
        ("[visit_issuers]\nlowlight = []", "nobody could enter"),
        (
            "[visit_issuers]\nlowlight = [\"?\"]",
            "visit_issuers.lowlight[0]",
        ),
        ("[visit_issuers]\n\"\" = [\"?\"]", "empty origin galaxy id"),
    ] {
        let config = ServerConfig::from_toml_str(&node_config(&key, None, table)).unwrap();
        let refused = config.build_gateway_config(None).err().expect(expected);
        assert!(format!("{refused:#}").contains(expected), "{refused:#}");
    }
}

#[tokio::test]
async fn scoped_adapter_keys_reject_cross_galaxy_auth_and_disallow_global_issuers_with_platform() {
    let dir = TempDir::new();
    let lowlight_key = generate_keypair();
    let tidewater_key = generate_keypair();
    let visit_key = generate_keypair();
    let platform = platform_table(&dir, "http://127.0.0.1:9", &generate_keypair());

    // Unscoped `issuer_public_keys` must be rejected whenever `[visit_issuers]` or `[platform]` is set.
    for (label, extra) in [
        (
            "visit_issuers",
            format!(
                "[visit_issuers]\n{LOWLIGHT} = [\"{}\"]",
                visit_key.public_key
            ),
        ),
        ("platform", platform.clone()),
    ] {
        let raw = format!(
            r#"
            bind = "127.0.0.1:0"
            node_audience = "{NODE}"
            issuer_public_keys = ["{}"]
            {extra}
            [[spaces]]
            space_id = "{CANTINA}"
            builtin_fixture = "classic-cantina"
            "#,
            lowlight_key.public_key
        );
        let err = ServerConfig::from_toml_str(&raw)
            .unwrap()
            .build_gateway_config(Some(dir.path()))
            .err()
            .expect(label);
        let msg = format!("{err:#}");
        assert!(
            msg.contains("scoped_issuer_public_keys"),
            "{label}: unexpected error: {msg}"
        );
    }

    // Origin A's scoped adapter key cannot authenticate as Origin B (and vice versa).
    let scoped_toml = format!(
        r#"
        bind = "127.0.0.1:0"
        node_audience = "{NODE}"
        [scoped_issuer_public_keys]
        {LOWLIGHT} = ["{}"]
        {TIDEWATER} = ["{}"]
        [visit_issuers]
        {LOWLIGHT} = ["{}"]
        {TIDEWATER} = ["{}"]
        [[spaces]]
        space_id = "{CANTINA}"
        builtin_fixture = "classic-cantina"
        "#,
        lowlight_key.public_key,
        tidewater_key.public_key,
        visit_key.public_key,
        visit_key.public_key,
    );
    let core = start(&scoped_toml, &dir).await;
    let node = core.local_addr();

    // Legitimate origin-scoped connections succeed.
    let _lowlight = Adapter::connect(
        node,
        LOWLIGHT,
        adapter_token(&lowlight_key, LOWLIGHT, Some(NODE)),
    )
    .await;
    let _tidewater = Adapter::connect(
        node,
        TIDEWATER,
        adapter_token(&tidewater_key, TIDEWATER, Some(NODE)),
    )
    .await;

    // Cross-galaxy impersonation: Lowlight's key minting a token for Tidewater is refused.
    let cross_a_as_b = adapter_token(&lowlight_key, TIDEWATER, Some(NODE));
    let (_, reply) = Adapter::say_hello(node, TIDEWATER, cross_a_as_b).await;
    let Payload::ErrorResponse(refusal) = reply else {
        panic!("Lowlight's scoped key authenticated as Tidewater: {reply:?}");
    };
    assert_eq!(refusal.code(), ErrorCode::InvalidAdapterToken);

    // Reverse direction: Tidewater's key minting a token for Lowlight is also refused.
    let cross_b_as_a = adapter_token(&tidewater_key, LOWLIGHT, Some(NODE));
    let (_, reply) = Adapter::say_hello(node, LOWLIGHT, cross_b_as_a).await;
    let Payload::ErrorResponse(refusal) = reply else {
        panic!("Tidewater's scoped key authenticated as Lowlight: {reply:?}");
    };
    assert_eq!(refusal.code(), ErrorCode::InvalidAdapterToken);

    core.shutdown().await;
}

// ------------------------------------------------------------ What visitors notice

/// Two galaxies meet, walk and talk on a node whose Platform is at `url`. The node then stops.
async fn visits_go_on(url: &str) {
    let dir = TempDir::new();
    let key = generate_keypair();
    let table = platform_table(&dir, url, &generate_keypair());
    let core = start(&node_config(&key, Some(NODE), &table), &dir).await;
    // The first report is under way or has failed by now.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let began = Instant::now();
    let mut adapters = Vec::new();
    for (galaxy, character) in [(LOWLIGHT, "han"), (TIDEWATER, "bria")] {
        let auth = adapter_token(&key, galaxy, Some(NODE));
        let mut adapter = Adapter::connect(core.local_addr(), galaxy, auth).await;
        let token = visit_token(&key, galaxy, character, Some(NODE));
        let visit = adapter.enter(CANTINA, character, &token).await;
        adapters.push((adapter, visit));
    }
    let (mut bria, _) = adapters.pop().unwrap();
    let (mut han, visit) = adapters.pop().unwrap();
    for step in 1..=10 {
        let target = Transform {
            cell_id: 1,
            z: -3.0 + 0.05 * step as f32,
            ..Default::default()
        };
        let intent = MoveIntent {
            client_seq: step,
            target: Some(target),
            speed: 1.0,
        };
        han.send(visit, intent).await;
        bria.receive_until(
            |p| matches!(p, Payload::VisitorTransform(seen) if seen.ack_seq == step),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let chat = SpatialChat {
        text: "Quiet night.".into(),
        ..Default::default()
    };
    han.send(visit, chat).await;
    bria.receive_until(|p| matches!(p, Payload::SpatialChat(said) if said.text == "Quiet night."))
        .await;
    assert!(began.elapsed() < Duration::from_secs(3));

    let stopping = Instant::now();
    core.shutdown().await;
    assert!(stopping.elapsed() < Cadence::default().farewell + Duration::from_secs(2));
}

#[tokio::test]
async fn a_platform_that_never_replies_changes_nothing_for_visitors() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let held = Arc::new(Mutex::new(Vec::new()));
    let connections = held.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            connections.lock().unwrap().push(stream);
        }
    });
    visits_go_on(&url).await;
    // The report at the start, and the last one.
    assert!(held.lock().unwrap().len() >= 2);
}

#[tokio::test]
async fn a_platform_that_answers_with_errors_changes_nothing_for_visitors() {
    let router = Router::new().fallback(async || (StatusCode::INTERNAL_SERVER_ERROR, "<html>"));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    visits_go_on(&url).await;
}

#[tokio::test]
async fn a_platform_that_is_down_changes_nothing_for_visitors() {
    // Nothing listens on the discard port.
    visits_go_on("http://127.0.0.1:9").await;
}

// ------------------------------------------------------------ With the real Platform

/// A Platform that lists both rooms of `node-1` and that Lowlight has approved.
struct Platform {
    app: Arc<App>,
    url: String,
    adapter_key: GeneratedKeypair,
    node_key: GeneratedKeypair,
}

impl Platform {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (adapter_key, node_key) = (generate_keypair(), generate_keypair());
        let galaxy = |galaxy_id: &str| GalaxyConfig {
            galaxy_id: galaxy_id.into(),
            name: galaxy_id.into(),
            color: "#f47fb0".into(),
            status: GalaxyStatus::Open,
            adapter_public_keys: vec![adapter_key.public_key.clone()],
            history_public_keys: Vec::new(),
            supports: [SYS_SPATIAL_V1.into()].into(),
            asset_packs: [ASSETS_CLASSIC_BASE_V1.into()].into(),
            policy: Default::default(),
            tag_aliases: Default::default(),
            link_codes: true,
            oauth: None,
        };
        let space = |space_id: &str| ListedSpace {
            space_id: space_id.into(),
            node_id: NODE.into(),
            name: space_id.into(),
            blurb: String::new(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            hosted_by: None,
            schedulers: Vec::new(),
            opening: Opening::Always,
            access: Access::Public,
            listed: true,
            tags: Vec::new(),
        };
        let config = Config {
            bind: "127.0.0.1:0".into(),
            allow_non_loopback_plaintext: false,
            allow_loopback_http_manifests: false,
            public_url: url.clone(),
            database: "unused".into(),
            audience: AUDIENCE.into(),
            visit_key_dir: "unused".into(),
            admin_token_file: None,
            sign_in: Vec::new(),
            email: None,
            galaxies: vec![galaxy(LOWLIGHT)],
            nodes: vec![NodeConfig {
                node_id: NODE.into(),
                gateway_url: "ws://127.0.0.1:7700".into(),
                node_audience: NODE.into(),
                public_keys: vec![node_key.public_key.clone()],
            }],
            spaces: vec![space(CANTINA), space(LOUNGE)],
        };
        config.check().unwrap();
        let secrets = Secrets::ephemeral(&config, "unused");
        let store = SqliteStore::in_memory().unwrap();
        let app = Arc::new(App::new(config, secrets, store, Clock::system()));
        app.store
            .set_rule(LOWLIGHT, Choice::Entry, CANTINA, Some(Rule::Allow))
            .unwrap();
        let served = sg_platform::app::serve(listener, app.clone(), std::future::pending());
        tokio::spawn(served);
        Self {
            app,
            url,
            adapter_key,
            node_key,
        }
    }

    /// The table with which a node admits visitors with this Platform's tokens alone. Lowlight's key
    /// is trusted for Tidewater too, so that only the galaxy in a token can keep it out.
    fn visit_issuers(&self) -> String {
        let key = self.app.secrets.visit_key(LOWLIGHT).unwrap();
        let key = encode_verifying_key(&key.verifying_key());
        format!("[visit_issuers]\n{LOWLIGHT} = [\"{key}\"]\n{TIDEWATER} = [\"{key}\"]\n")
    }

    /// The configuration of the node this Platform lists.
    fn core_config(&self, dir: &TempDir) -> String {
        let platform = platform_table(dir, &self.url, &self.node_key);
        let tables = self.visit_issuers() + &platform;
        node_config(&self.adapter_key, Some(NODE), &tables)
    }

    fn client(&self) -> PlatformClient {
        let token = adapter_token(&self.adapter_key, LOWLIGHT, Some(AUDIENCE));
        let client = PlatformClient::new(&self.url).unwrap();
        client.with_adapter_token(LOWLIGHT, token)
    }

    async fn status(&self) -> SpaceStatus {
        let row = self.client().space(CANTINA).await.unwrap();
        row.status
    }

    async fn until_status(&self, what: &str, fits: impl Fn(&SpaceStatus) -> bool) {
        let deadline = Instant::now() + SOON;
        while !fits(&self.status().await) {
            assert!(Instant::now() < deadline, "the cantina is never {what}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn token(&self, character: &str) -> String {
        let request = VisitRequest {
            canonical_character_id: character.into(),
            origin_guild_id: None,
            client: None,
        };
        let grant = self.client().visit_token(CANTINA, &request).await.unwrap();
        grant.visit_token
    }
}

#[tokio::test]
async fn a_node_is_listed_and_admits_a_visitor_once_with_the_platforms_token() {
    let platform = Platform::start().await;
    assert_eq!(platform.status().await, SpaceStatus::Offline);
    let dir = TempDir::new();
    let core = start(&platform.core_config(&dir), &dir).await;
    platform
        .until_status("open", |status| {
            matches!(status, SpaceStatus::Open { visitors: 0, .. })
        })
        .await;

    let auth = |galaxy| adapter_token(&platform.adapter_key, galaxy, Some(NODE));
    let node = core.local_addr();
    let mut lowlight = Adapter::connect(node, LOWLIGHT, auth(LOWLIGHT)).await;
    let mut tidewater = Adapter::connect(node, TIDEWATER, auth(TIDEWATER)).await;

    // A token that turns up for another character is spent.
    let token = platform.token("han").await;
    for character in ["luke", "han"] {
        let answer = lowlight.ask_to_enter(CANTINA, character, &token).await;
        Adapter::expect_invalid_token(answer);
    }

    let token = platform.token("han").await;
    let answer = lowlight.ask_to_enter(LOUNGE, "han", &token).await;
    Adapter::expect_invalid_token(answer);
    let answer = tidewater.ask_to_enter(CANTINA, "han", &token).await;
    Adapter::expect_invalid_token(answer);
    let issuers = platform.visit_issuers();
    let elsewhere = node_config(&platform.adapter_key, Some("node-2"), &issuers);
    let elsewhere = start(&elsewhere, &dir).await;
    let other_auth = adapter_token(&platform.adapter_key, LOWLIGHT, Some("node-2"));
    let mut other = Adapter::connect(elsewhere.local_addr(), LOWLIGHT, other_auth).await;
    let answer = other.ask_to_enter(CANTINA, "han", &token).await;
    Adapter::expect_invalid_token(answer);
    elsewhere.shutdown().await;

    // Where it does not count, it is not spent either.
    let visit = lowlight.enter(CANTINA, "han", &token).await;
    platform
        .until_status("visited", |status| {
            matches!(status, SpaceStatus::Open { visitors: 1, .. })
        })
        .await;
    lowlight.send(visit, LeaveSpace {}).await;
    let replayed = lowlight.ask_to_enter(CANTINA, "han", &token).await;
    Adapter::expect_invalid_token(replayed);
    let again = platform.token("han").await;
    lowlight.enter(CANTINA, "han", &again).await;

    core.shutdown().await;
    assert_eq!(platform.status().await, SpaceStatus::Offline);
}

#[cfg(unix)]
#[tokio::test]
async fn the_binary_says_goodbye_when_it_is_terminated() {
    let platform = Platform::start().await;
    let dir = TempDir::new();
    let config = dir.path().join("shared-core.toml");
    fs::write(&config, platform.core_config(&dir)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_shared-core"))
        .args(["serve", "--config", config.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    assert!(lines.any(|line| line.unwrap().starts_with("listening=")));
    platform
        .until_status("open", |status| matches!(status, SpaceStatus::Open { .. }))
        .await;

    let pid = child.id().to_string();
    let told = Command::new("kill").args(["-TERM", &pid]).status();
    assert!(told.unwrap().success());
    let exit = tokio::task::spawn_blocking(move || child.wait().unwrap());
    let exit = exit.await.unwrap();
    assert!(exit.success(), "{exit}");
    assert_eq!(platform.status().await, SpaceStatus::Offline);
}
