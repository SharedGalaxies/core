//! Shared Spaces that creators make on the Platform's website, hosted by a real node, and what twenty
//! of them cost.

use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use reqwest::Method;
use serde_json::{json, Value};
use sg_cli::config::{ServerConfig, SharedCore};
use sg_cli::keys::{encode_verifying_key, generate_keypair, parse_signing_key, GeneratedKeypair};
use sg_cli::mint_adapter_token;
use sg_modules::{
    AssetPackClaim, ClientSupport, ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_platform::app::{App, Clock};
use sg_platform::config::{Config, GalaxyConfig, GalaxyStatus, NodeConfig, Secrets};
use sg_platform::mail::CapturedMail;
use sg_platform::store::SqliteStore;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::hosting::{
    CreatorSpace, HostingState, Lifecycle, MySpaces, NodeSync, Preview, SpaceReport,
};
use sg_platform_api::{
    ClientError, DefaultPolicy, EntryVerdict, GalaxyPolicy, SpaceStatus, VisitRequest,
};
use sg_proto::{
    AdapterHello, CharacterShell, EnterSpaceRequest, EnterSpaceResponse, LeaveSpace, MoveIntent,
    Payload, SceneEntityUsed, SceneFrame, SgEnvelope, SpatialChat, Transform, WireFormat,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const AUDIENCE: &str = "platform.test";
const NODE: &str = "node-1";
const LOWLIGHT: &str = "lowlight";
const TIDEWATER: &str = "tidewater";
const LOUNGE: &str = "sg.server.script.lounge.v1";
const SHOUTING: &str = "sg.server.script.shouting.v1";
const OPERATOR: &str = "operator";
const SOON: Duration = Duration::from_secs(10);

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("sg-cli-creators-{}-{id}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Asks again and again until there is an answer.
async fn until<T, F: Future<Output = Option<T>>>(what: &str, mut ask: impl FnMut() -> F) -> T {
    let deadline = Instant::now() + SOON;
    loop {
        if let Some(answer) = ask().await {
            return answer;
        }
        assert!(Instant::now() < deadline, "never {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// ------------------------------------------------------------ The Platform

struct Platform {
    app: Arc<App>,
    url: String,
    mail: CapturedMail,
    adapter_key: GeneratedKeypair,
    node_key: GeneratedKeypair,
}

impl Platform {
    /// Lowlight has the lounge and lets its players into everything. Tidewater lacks it.
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (adapter_key, node_key) = (generate_keypair(), generate_keypair());
        let galaxy = |galaxy_id: &str, supports: &[&str]| GalaxyConfig {
            galaxy_id: galaxy_id.into(),
            name: galaxy_id.into(),
            color: "#f47fb0".into(),
            status: GalaxyStatus::Open,
            adapter_public_keys: vec![adapter_key.public_key.clone()],
            history_public_keys: Vec::new(),
            supports: supports.iter().map(|id| (*id).into()).collect(),
            asset_packs: [ASSETS_CLASSIC_BASE_V1.into()].into(),
            policy: GalaxyPolicy {
                entry: DefaultPolicy::DefaultAllow,
                terminal: DefaultPolicy::DefaultAllow,
            },
            tag_aliases: Default::default(),
            link_codes: true,
            oauth: None,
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
            galaxies: vec![
                galaxy(LOWLIGHT, &SUPPORTS),
                galaxy(TIDEWATER, &[SYS_SPATIAL_V1]),
            ],
            nodes: vec![NodeConfig {
                node_id: NODE.into(),
                gateway_url: "ws://127.0.0.1:7700".into(),
                node_audience: NODE.into(),
                public_keys: vec![node_key.public_key.clone()],
            }],
            spaces: Vec::new(),
        };
        config.check().unwrap();
        let secrets = Secrets::ephemeral(&config, OPERATOR);
        let store = SqliteStore::in_memory().unwrap();
        let mail = CapturedMail::default();
        let mut app = App::new(config, secrets, store, Clock::system());
        app.mail = Some(Arc::new(mail.clone()));
        let app = Arc::new(app);
        let served = sg_platform::app::serve(listener, app.clone(), std::future::pending());
        tokio::spawn(served);
        Self {
            app,
            url,
            mail,
            adapter_key,
            node_key,
        }
    }

    /// The configuration of a node that hosts nothing but what creators make.
    fn node_config(&self, dir: &TempDir, max_spaces: u32, sleep_after_secs: u64) -> String {
        dir.write("node.key", &self.node_key.private_key);
        dir.write(
            "lounge/module.toml",
            &format!(
                "id = \"{LOUNGE}\"\ndecides = [\"visitor.say\"]\n\
                 [[attach]]\nscript = \"house.luau\"\nto = \"space\"\n"
            ),
        );
        dir.write(
            "lounge/options.json",
            r#"{ "greeting": "Good evening.", "broken": false }"#,
        );
        dir.write(
            "lounge/house.luau",
            r#"
            local scene = require("sg.shared.capability.scene.v1")
            local options = require("./options.json")
            if options.broken then
                error("the jukebox is out of order")
            end
            local minutes = 0
            space.every(5, function()
                minutes += 1
            end)
            space.on("visitor.entered", function(event)
                scene.tell(event.visitor, options.greeting)
            end)
            space.decide("visitor.say", function(input, next)
                return { text = input.data.text .. " (in the lounge)" }
            end)
            "#,
        );
        dir.write(
            "shouting/module.toml",
            &format!(
                "id = \"{SHOUTING}\"\ndecides = [\"visitor.say\"]\n\
                 [[attach]]\nscript = \"main.luau\"\nto = \"space\"\n"
            ),
        );
        dir.write(
            "shouting/main.luau",
            r#"
            space.decide("visitor.say", function(input, next)
                return { text = string.upper(input.data.text) }
            end)
            "#,
        );
        let issuer = |galaxy: &str| {
            let key = self.app.secrets.visit_key(galaxy).unwrap();
            let key = encode_verifying_key(&key.verifying_key());
            format!("{galaxy} = [\"{key}\"]\n")
        };
        format!(
            r#"
            bind = "127.0.0.1:0"
            node_audience = "{NODE}"
            [scoped_issuer_public_keys]
            {LOWLIGHT} = ["{key}"]
            {TIDEWATER} = ["{key}"]
            [visit_issuers]
            {}{}
            [platform]
            url = "{url}"
            audience = "{AUDIENCE}"
            node_id = "{NODE}"
            node_key_file = "node.key"
            [[modules]]
            id = "{LOUNGE}"
            path = "lounge"
            [[modules]]
            id = "{SHOUTING}"
            path = "shouting"
            [hosting]
            max_spaces = {max_spaces}
            sleep_after_secs = {sleep_after_secs}
            [[hosting.scenes]]
            id = "cantina"
            name = "Cantina"
            builtin_fixture = "classic-cantina"
            [[hosting.modules]]
            id = "{SHOUTING}"
            name = "Shouting"
            [[hosting.modules]]
            id = "{LOUNGE}"
            name = "Lounge"
            [[hosting.modules.options]]
            key = "greeting"
            label = "Greeting"
            kind = "text"
            max_chars = 80
            [[hosting.modules.options]]
            key = "broken"
            label = "Broken"
            kind = "flag"
            "#,
            issuer(LOWLIGHT),
            issuer(TIDEWATER),
            key = self.adapter_key.public_key,
            url = self.url,
        )
    }

    async fn operate(&self, method: Method, path: &str, body: Value) {
        let request = reqwest::Client::new()
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(OPERATOR);
        let answer = request.json(&body).send().await.unwrap();
        assert!(answer.status().is_success(), "{answer:?}");
    }

    /// A creator who is invited and signed in, once a node offers something.
    async fn creator(&self, handle: &str) -> Creator {
        // Proves an address first. Every step keeps its result in the last cookie.
        let step = async |cookie: String, path: &str, body: Value| {
            let request = reqwest::Client::new()
                .post(format!("{}{path}", self.url))
                .header("origin", &self.url)
                .header("cookie", cookie);
            let answer = request.json(&body).send().await.unwrap();
            let answer = answer.error_for_status().unwrap();
            let cookie = answer.headers()["set-cookie"].to_str().unwrap();
            cookie.split(';').next().unwrap().to_owned()
        };
        let address = format!("{handle}@example.org");
        let start = json!({ "method": "email", "address": address });
        let cookie = step(String::new(), "/api/v1/sign-in", start).await;
        let code = self.mail.latest_code(&address).unwrap();
        let finish = json!({ "method": "email", "code": code });
        let cookie = step(cookie, "/api/v1/sign-in/finish", finish).await;
        let held = reqwest::Client::new().get(format!("{}/api/v1/sign-in/held", self.url));
        let held = held.header("cookie", &cookie).send().await.unwrap();
        let held: Value = held.json().await.unwrap();
        let new = json!({ "held_id": held["held_id"], "handle": handle });
        let cookie = step(cookie, "/api/v1/accounts", new).await;
        let path = format!("/api/v1/admin/creators/{handle}");
        self.operate(Method::PUT, &path, json!({})).await;
        let creator = Creator {
            url: self.url.clone(),
            cookie,
        };
        until("offered anything", async || {
            let (status, _) = creator.ask(Method::GET, "/offers", None).await;
            (status == 200).then_some(())
        })
        .await;
        creator
    }

    fn client(&self, galaxy: &str) -> PlatformClient {
        let key = parse_signing_key(&self.adapter_key.private_key).unwrap();
        let token = mint_adapter_token(key, galaxy.into(), 3600, None, Some(AUDIENCE.into()));
        let client = PlatformClient::new(&self.url).unwrap();
        client.with_adapter_token(galaxy, token.unwrap())
    }

    async fn visit_token(&self, space_id: &str, character: &str) -> Result<String, String> {
        let request = VisitRequest {
            canonical_character_id: character.into(),
            origin_guild_id: None,
            client: Some(client_support()),
        };
        let client = self.client(LOWLIGHT);
        match client.visit_token(space_id, &request).await {
            Ok(grant) => Ok(grant.visit_token),
            Err(ClientError::Refused { error, .. }) => Err(error.code),
            Err(other) => panic!("{other}"),
        }
    }
}

/// What `examples/cantina-games` offers creators, after the platform's kit, which both games use.
const EXAMPLES: [&str; 3] = [
    "sg.server.script.kit.v1",
    "sg.server.script.sabacc.v1",
    "sg.server.script.crossed_signals.v1",
];
const SUPPORTS: [&str; 7] = [
    SYS_SPATIAL_V1,
    SYS_SCENE_V1,
    LOUNGE,
    SHOUTING,
    EXAMPLES[0],
    EXAMPLES[1],
    EXAMPLES[2],
];

fn client_support() -> ClientSupport {
    let files = AssetPackClaim::new(ASSETS_CLASSIC_BASE_V1, None);
    ClientSupport::new([SYS_SPATIAL_V1, SYS_SCENE_V1], [files])
}

/// Somebody's browser on the website.
struct Creator {
    url: String,
    cookie: String,
}

impl Creator {
    async fn ask(&self, method: Method, path: &str, body: Option<Value>) -> (u16, Value) {
        let request = reqwest::Client::new()
            .request(method, format!("{}/api/v1/me/spaces{path}", self.url))
            .header("origin", &self.url)
            .header("cookie", &self.cookie);
        let request = match body {
            Some(body) => request.json(&body),
            None => request,
        };
        let answer = request.send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn create(&self, name: &str, modules: Value) -> CreatorSpace {
        let draft = draft(name, modules);
        let (status, answer) = self.ask(Method::POST, "", Some(draft)).await;
        assert_eq!(status, 201, "{answer}");
        serde_json::from_value(answer).unwrap()
    }

    async fn spaces(&self) -> Vec<CreatorSpace> {
        let (_, answer) = self.ask(Method::GET, "", None).await;
        let mine: MySpaces = serde_json::from_value(answer).unwrap();
        mine.spaces
    }

    async fn space(&self, space_id: &str) -> CreatorSpace {
        let mut spaces = self.spaces().await.into_iter();
        spaces.find(|space| space.space_id == space_id).unwrap()
    }

    async fn until(&self, space_id: &str, state: Lifecycle) -> CreatorSpace {
        until(&format!("{state:?}"), async || {
            let space = self.space(space_id).await;
            (space.state == state).then_some(space)
        })
        .await
    }
}

fn draft(name: &str, modules: Value) -> Value {
    json!({
        "name": name,
        "build": { "scene": "cantina", "modules": modules },
        "access": { "kind": "public" },
        "listed": true,
        "start": true,
    })
}

fn lounge(options: Value) -> Value {
    json!([{ "id": LOUNGE, "options": options }])
}

// ------------------------------------------------------------ A galaxy

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

struct Adapter {
    sink: SplitSink<Socket, Message>,
    stream: SplitStream<Socket>,
    next_seq: u64,
}

impl Adapter {
    async fn connect(platform: &Platform, node: SocketAddr) -> Self {
        let (socket, _) = tokio_tungstenite::connect_async(format!("ws://{node}/"))
            .await
            .unwrap();
        let (sink, stream) = socket.split();
        let mut adapter = Self {
            sink,
            stream,
            next_seq: 1,
        };
        let key = parse_signing_key(&platform.adapter_key.private_key).unwrap();
        let auth_token = mint_adapter_token(key, LOWLIGHT.into(), 3600, None, Some(NODE.into()));
        let hello = AdapterHello {
            origin_galaxy_id: LOWLIGHT.into(),
            adapter_name: "creators-test".into(),
            adapter_version: "0.1.0".into(),
            supports: SUPPORTS.map(Into::into).into(),
            asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
            auth_token: auth_token.unwrap(),
            ..Default::default()
        };
        adapter.send(0, hello).await;
        let welcome = adapter.receive().await;
        assert!(matches!(welcome.payload, Some(Payload::CoreWelcome(_))));
        adapter
    }

    async fn send(&mut self, visit_id: u64, payload: impl Into<Payload>) {
        let envelope = SgEnvelope::new(self.next_seq, visit_id, payload);
        self.next_seq += 1;
        let bytes = WireFormat::Protobuf.encode(&envelope).unwrap();
        self.sink.send(Message::Binary(bytes)).await.unwrap();
    }

    async fn receive(&mut self) -> SgEnvelope {
        let message = tokio::time::timeout(SOON, self.stream.next()).await;
        let message = message.expect("nothing arrives").unwrap().unwrap();
        WireFormat::Protobuf.decode(&message.into_data()).unwrap()
    }

    /// The next payload that `pick` takes something from.
    async fn next<T>(&mut self, pick: impl Fn(&Payload) -> Option<T>) -> T {
        loop {
            if let Some(found) = self.receive().await.payload.as_ref().and_then(&pick) {
                return found;
            }
        }
    }

    async fn enter(&mut self, space_id: &str, character: &str, token: &str) -> u64 {
        self.arrive(space_id, character, token).await.visit_id
    }

    /// Enters, and returns what is there.
    async fn arrive(&mut self, space_id: &str, character: &str, token: &str) -> EnterSpaceResponse {
        let request = EnterSpaceRequest {
            space_id: space_id.into(),
            visit_token: token.into(),
            character_shell: Some(CharacterShell {
                canonical_character_id: character.into(),
                origin_galaxy_id: LOWLIGHT.into(),
                display_name: character.into(),
                species_template: "object/creature/player/shared_human_male.iff".into(),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(sg_proto::ClientSupport {
                capabilities: vec![SYS_SPATIAL_V1.into(), SYS_SCENE_V1.into()],
                asset_packs: vec![sg_proto::AssetPackClaim {
                    pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                    catalog_hash: String::new(),
                }],
            }),
            ..Default::default()
        };
        self.send(0, request).await;
        let answer = self.next(|payload| match payload {
            Payload::EnterSpaceResp(answer) => Some(answer.clone()),
            _ => None,
        });
        let answer = answer.await;
        assert_eq!(answer.rejection, None);
        answer
    }

    /// The next system message.
    async fn told(&mut self) -> String {
        self.next(|payload| match payload {
            Payload::ModuleFrame(frame) => match SceneFrame::decode(frame)?.unwrap() {
                SceneFrame::Notice(notice) => Some(notice.text),
                _ => None,
            },
            _ => None,
        })
        .await
    }

    /// What the others hear when this visitor says `text`.
    async fn say(&mut self, visit_id: u64, text: &str) -> String {
        let text = text.to_owned();
        let chat = SpatialChat {
            text,
            ..Default::default()
        };
        self.send(visit_id, chat).await;
        self.next(|payload| match payload {
            Payload::SpatialChat(said) => Some(said.text.clone()),
            _ => None,
        })
        .await
    }

    async fn removed(&mut self) -> String {
        self.next(|payload| match payload {
            Payload::VisitorKicked(kicked) => Some(kicked.reason.clone()),
            _ => None,
        })
        .await
    }
}

async fn node(platform: &Platform, dir: &TempDir, max_spaces: u32) -> SharedCore {
    let config = platform.node_config(dir, max_spaces, 600);
    let config = ServerConfig::from_toml_str(&config).unwrap();
    config.start_server(Some(dir.path())).await.unwrap()
}

// ------------------------------------------------------------ One Space's life

#[tokio::test(flavor = "multi_thread")]
async fn a_creator_makes_changes_and_loses_a_space_while_the_node_runs() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    let core = node(&platform, &dir, 4).await;
    let mirren = platform.creator("mirren").await;

    let build = &draft("", lounge(json!({})))["build"];
    let body = json!({ "build": build });
    let (_, preview) = mirren.ask(Method::POST, "/preview", Some(body)).await;
    let preview: Preview = serde_json::from_value(preview).unwrap();
    let [lowlight, tidewater] = &preview.reach.galaxies[..] else {
        panic!("{preview:?}");
    };
    assert_eq!(lowlight.support, EntryVerdict::CanEnter);
    let EntryVerdict::Unsupported { galaxy, .. } = &tidewater.support else {
        panic!("{tidewater:?}");
    };
    // Portable script modules run on Shared Core; galaxies only need their transitive capabilities.
    assert!(!galaxy.requirements.contains(&LOUNGE.into()));
    assert!(galaxy.requirements.contains(&SYS_SCENE_V1.into()));

    let begun = Instant::now();
    let space = mirren
        .create("Back Room", lounge(json!({ "greeting": "Mind the step." })))
        .await;
    let id = space.space_id;
    let token = platform.visit_token(&id, "han").await.unwrap();
    assert!(begun.elapsed() < Duration::from_secs(5));
    // The node requires what the preview said.
    let hosted = core.occupancy();
    assert_eq!(hosted.len(), 1);
    let enforced = sg_platform_api::RequirementNames::from(&hosted[0].requirements);
    assert_eq!(Some(enforced), preview.reach.requires);

    let mut galaxy = Adapter::connect(&platform, core.local_addr()).await;
    let visit = galaxy.enter(&id, "han", &token).await;
    assert_eq!(galaxy.told().await, "Mind the step.");
    // Only others hear what someone says.
    let token = platform.visit_token(&id, "bria").await.unwrap();
    galaxy.enter(&id, "bria", &token).await;
    assert_eq!(galaxy.say(visit, "Hello").await, "Hello (in the lounge)");

    // With two modules that decide what is said, the one that was picked first does.
    let picks = json!([{ "id": SHOUTING }, { "id": LOUNGE }]);
    let path = format!("/{id}");
    let changed = draft("Back Room", picks);
    let (status, _) = mirren.ask(Method::PUT, &path, Some(changed)).await;
    assert_eq!(status, 200);
    assert!(galaxy.removed().await.contains("starting again"));
    let token = platform.visit_token(&id, "han").await.unwrap();
    let visit = galaxy.enter(&id, "han", &token).await;
    assert_eq!(galaxy.told().await, "Good evening.");
    let token = platform.visit_token(&id, "bria").await.unwrap();
    galaxy.enter(&id, "bria", &token).await;
    assert_eq!(galaxy.say(visit, "Hello").await, "HELLO");

    let takedown = format!("/api/v1/admin/spaces/{id}/takedown");
    let reason = json!({ "reason": "Spam." });
    platform.operate(Method::PUT, &takedown, reason).await;
    let refused = platform.visit_token(&id, "han").await;
    assert_eq!(refused, Err("unknown_space".to_owned()));
    galaxy.removed().await;
    assert!(core.occupancy().is_empty());
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sleeping_space_is_gone_from_the_node_until_someone_visits_it() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    let core = node(&platform, &dir, 4).await;
    let mirren = platform.creator("mirren").await;
    let id = mirren.create("Back Room", lounge(json!({}))).await.space_id;
    mirren.until(&id, Lifecycle::Running).await;

    // As if nobody had been there for long enough.
    let report = SpaceReport {
        space_id: id.clone(),
        revision: 1,
        state: HostingState::Running { idle_secs: 600 },
    };
    let sync = NodeSync {
        node_id: NODE.into(),
        audience: AUDIENCE.into(),
        boot_id: "unused".into(),
        seq: 0,
        sent_at_unix: 0,
        catalogue: None,
        spaces: vec![report],
    };
    let hosts = &platform.app.live.hosts;
    let catalogue = hosts.catalogue(NODE, platform.app.clock.now());
    let store = &platform.app.store;
    let asleep = store.settle_spaces(&sync, catalogue.as_ref(), &|_| false, 0);
    assert!(asleep.unwrap().is_empty());
    until("asleep", async || core.occupancy().is_empty().then_some(())).await;
    let row = platform.client(LOWLIGHT).space(&id).await.unwrap();
    assert!(matches!(row.status, SpaceStatus::Open { visitors: 0, .. }));

    let token = platform.visit_token(&id, "han").await.unwrap();
    let mut galaxy = Adapter::connect(&platform, core.local_addr()).await;
    galaxy.enter(&id, "han", &token).await;
    assert_eq!(galaxy.told().await, "Good evening.");
    core.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_space_whose_scripts_fail_stops_and_shows_its_creator_why() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    let core = node(&platform, &dir, 4).await;
    let mirren = platform.creator("mirren").await;
    let broken = lounge(json!({ "broken": true }));
    let id = mirren.create("Back Room", broken).await.space_id;
    let stopped = mirren.until(&id, Lifecycle::Stopped).await;
    let problem = stopped.problem.unwrap();
    assert!(problem.contains("the jukebox is out of order"), "{problem}");
    assert!(core.occupancy().is_empty());

    let path = format!("/{id}");
    let mended = draft("Back Room", lounge(json!({})));
    let (status, _) = mirren.ask(Method::PUT, &path, Some(mended)).await;
    assert_eq!(status, 200);
    mirren.until(&id, Lifecycle::Running).await;
    let (status, _) = mirren.ask(Method::POST, &format!("/{id}/stop"), None).await;
    assert_eq!(status, 200);
    until("closed", async || core.occupancy().is_empty().then_some(())).await;
    core.shutdown().await;
}

/// The operator changes what a module needs, and starts the node again.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_starts_again_with_other_needs_is_what_the_platform_goes_by() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    let config = platform.node_config(&dir, 4, 600);
    let start = async |config: &str| {
        let config = ServerConfig::from_toml_str(config).unwrap();
        config.start_server(Some(dir.path())).await.unwrap()
    };
    let core = start(&config).await;
    let mirren = platform.creator("mirren").await;
    let id = mirren.create("Back Room", lounge(json!({}))).await.space_id;
    platform.visit_token(&id, "han").await.unwrap();
    core.shutdown().await;

    let needs = format!("id = \"{LOUNGE}\"\n            path = \"lounge\"\n");
    assert!(config.contains(&needs));
    let more = format!("{needs}            requires = [\"sg.shared.capability.dice.v1\"]\n");
    // A report of this start has to be younger than the last one of the other.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let core = start(&config.replace(&needs, &more)).await;
    let hosted = until("hosted again", async || core.occupancy().pop()).await;
    let enforced = sg_platform_api::RequirementNames::from(&hosted.requirements);
    assert!(enforced
        .requirements
        .contains(&"sg.shared.capability.dice.v1".into()));
    let known = platform.app.live.find(&id).unwrap().unwrap();
    let now = platform.app.clock.now();
    let reach = platform.app.live.reach(&known, now).unwrap();
    assert_eq!(reach.requires, Some(enforced));
    let body = json!({ "build": draft("", lounge(json!({})))["build"], "space_id": id });
    let (_, preview) = mirren.ask(Method::POST, "/preview", Some(body)).await;
    let preview: Preview = serde_json::from_value(preview).unwrap();
    assert_eq!(preview.reach, reach);
    // The gateway would refuse them, so they get no token.
    let refused = platform.visit_token(&id, "han").await;
    assert_eq!(refused, Err("requirements_missing".to_owned()));
    core.shutdown().await;
}

/// Two scripts of the scene want to decide what is said, and the scene leaves one of them out.
#[tokio::test(flavor = "multi_thread")]
async fn a_script_that_the_scene_leaves_out_has_no_say_in_a_creators_space() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    for name in ["first", "second"] {
        dir.write(
            &format!("{name}/module.toml"),
            &format!(
                "id = \"{name}\"\ndecides = [\"visitor.say\"]\n\
                 [[attach]]\nscript = \"main.luau\"\nto = \"space\"\n"
            ),
        );
        dir.write(
            &format!("{name}/main.luau"),
            &format!(
                r#"
                space.decide("visitor.say", function(input, next)
                    local said = next()
                    return {{ text = (said and said.text or input.data.text) .. " {name}" }}
                end)
                "#
            ),
        );
    }
    let scene = r#"builtin_fixture = "classic-cantina""#;
    let config = platform.node_config(&dir, 4, 600);
    assert!(config.contains(scene));
    let config = config.replace(
        scene,
        &format!(
            r#"{scene}
            decisions = {{ "visitor.say" = ["first"] }}
            [[hosting.scenes.scripts]]
            name = "first"
            path = "first"
            [[hosting.scenes.scripts]]
            name = "second"
            path = "second""#
        ),
    );
    let config = ServerConfig::from_toml_str(&config).unwrap();
    let core = config.start_server(Some(dir.path())).await.unwrap();
    let mirren = platform.creator("mirren").await;
    let mut galaxy = Adapter::connect(&platform, core.local_addr()).await;
    for (modules, heard) in [
        (json!([]), "Hello first"),
        // What a creator picks is asked after what the scene lists.
        (json!([{ "id": SHOUTING }]), "HELLO first"),
    ] {
        let id = mirren.create("Back Room", modules).await.space_id;
        let token = platform.visit_token(&id, "han").await.unwrap();
        let visit = galaxy.enter(&id, "han", &token).await;
        let token = platform.visit_token(&id, "bria").await.unwrap();
        galaxy.enter(&id, "bria", &token).await;
        assert_eq!(galaxy.say(visit, "Hello").await, heard);
        let stopped = mirren.ask(Method::POST, &format!("/{id}/stop"), None).await;
        assert_eq!(stopped.0, 200);
        galaxy.removed().await;
    }
    core.shutdown().await;
}

/// `examples/cantina-games/hosting.toml` works as it is, and its options do what they say.
#[tokio::test(flavor = "multi_thread")]
async fn a_creator_opens_a_cantina_with_the_example_games() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cantina-games");
    let config = platform.node_config(&dir, 4, 600);
    let (config, _) = config.split_once("[[modules]]").unwrap();
    let hosting = fs::read_to_string(examples.join("hosting.toml")).unwrap();
    let from = format!("path = \"{}/", examples.display());
    let hosting = hosting.replace("path = \"", &from);
    let config = ServerConfig::from_toml_str(&format!("{config}\n{hosting}")).unwrap();
    let core = config.start_server(Some(dir.path())).await.unwrap();

    let mirren = platform.creator("mirren").await;
    let games = |ante: u32| {
        let options = json!({ "table_name": "The Long Game", "ante": ante });
        json!([
            { "id": EXAMPLES[1], "options": options },
            { "id": EXAMPLES[2], "options": { "notes": 3, "informer": false } },
        ])
    };
    let too_much = draft("Back Room", games(5000));
    let (status, _) = mirren.ask(Method::POST, "", Some(too_much)).await;
    assert!((400..500).contains(&status), "{status}");

    let id = mirren.create("Back Room", games(7)).await.space_id;
    let token = platform.visit_token(&id, "han").await.unwrap();
    let mut galaxy = Adapter::connect(&platform, core.local_addr()).await;
    let arrived = galaxy.arrive(&id, "han", &token).await;
    let mut entities = arrived.entities.iter();
    let table = entities.find(|entity| entity.name == "The Long Game");
    let entity_id = table.unwrap().entity_id;
    let using = SceneFrame::Used(SceneEntityUsed { entity_id });
    galaxy.send(arrived.visit_id, using).await;
    let menu = galaxy.next(|payload| match payload {
        Payload::SuiOpen(window) => Some(window.clone()),
        _ => None,
    });
    let menu = menu.await;
    assert_eq!(menu.title, "The Long Game");
    assert!(menu.prompt.contains("The ante is 7 chips."), "{menu:?}");
    core.shutdown().await;
}

// ------------------------------------------------------------ `[hosting]`

/// A node says what is wrong when it starts, and not when a creator picks it.
#[tokio::test]
async fn hosting_that_cannot_work_is_refused_at_the_start() {
    let platform = Platform::start().await;
    for (change, to, expected) in [
        ("[[hosting.scenes]]", "[[hosting.sceness]]", "sceness"),
        (
            "\"classic-cantina\"",
            "\"palace\"",
            "unknown `builtin_fixture`",
        ),
        (
            "\"classic-cantina\"",
            "\"classic-cantina\"\nscene = { asset_packs = [\"content.hats.v1\"] }",
            "`content.hats.v1` is an old name: it is `sg.shared.assets.hats.v1` now",
        ),
        ("max_spaces = 4", "max_spaces = 0", "must not be 0"),
        (
            "\"classic-cantina\"",
            "\"classic-cantina\"\nspatial_chat_range = 0.0",
            "the scene `cantina` of `[hosting]` cannot run",
        ),
        (
            "key = \"greeting\"",
            "key = \"farewell\"",
            "has no `farewell`",
        ),
        ("max_chars = 80", "max_chars = 3", "does not fit"),
        (
            "kind = \"flag\"",
            "kind = \"number\"",
            "needs `min` and `max`",
        ),
        ("kind = \"flag\"", "kind = \"choice\"", "does not fit"),
        (
            "kind = \"flag\"",
            "kind = \"number\"\nmin = 0\nmax = 9\nstep = 0",
            "`step` is a number above 0",
        ),
        (
            "kind = \"flag\"",
            "kind = \"number\"\nmin = 0\nmax = 9\nstep = inf",
            "`step` is a number above 0",
        ),
        (
            "id = \"sg.server.script.lounge.v1\"\n            name",
            "id = \"sg.server.script.bar.v1\"\n            name",
            "is not one of the `[[modules]]`",
        ),
    ] {
        let dir = TempDir::new();
        let config = platform.node_config(&dir, 4, 600);
        assert!(config.contains(change), "{change}");
        let config = ServerConfig::from_toml_str(&config.replace(change, to));
        let refused = match config {
            Ok(config) => config.start_server(Some(dir.path())).await.err(),
            Err(error) => Some(error),
        };
        let refused = format!("{:#}", refused.expect(expected));
        assert!(refused.contains(expected), "{expected:?} not in {refused}");
    }
}

// ------------------------------------------------------------ What twenty Spaces cost

const SPACES: usize = 20;
const GUESTS: usize = 5;
/// How often each visitor takes a step.
const STEP: Duration = Duration::from_millis(250);

/// `shared-core` in a process of its own.
struct Process {
    child: Child,
    node: SocketAddr,
}

impl Process {
    fn start(config: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_shared-core"))
            .args(["serve", "--config", config.to_str().unwrap()])
            .env("RUST_LOG", "warn")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let node = lines.find_map(|line| {
            let line = line.unwrap();
            let address = line.strip_prefix("listening=")?;
            address
                .trim_start_matches("ws://")
                .trim_end_matches('/')
                .parse()
                .ok()
        });
        Self {
            child,
            node: node.unwrap(),
        }
    }

    fn ps(&self, field: &str) -> String {
        let pid = self.child.id().to_string();
        let output = Command::new("ps").args(["-o", field, "-p", &pid]).output();
        let output = String::from_utf8(output.unwrap().stdout).unwrap();
        output.trim().to_owned()
    }

    fn rss_mib(&self) -> f64 {
        self.ps("rss=").parse::<f64>().unwrap() / 1024.0
    }

    /// CPU time so far, which `ps` gives as `[[days-]hours:]minutes:seconds`.
    fn cpu_secs(&self) -> f64 {
        let time = self.ps("time=").replace('-', ":");
        let parts = time.split(':').rev().zip([1.0, 60.0, 3600.0, 86400.0]);
        parts
            .map(|(part, unit)| part.parse::<f64>().unwrap() * unit)
            .sum()
    }

    fn threads(&self) -> usize {
        let pid = self.child.id().to_string();
        let flag = if cfg!(target_os = "macos") {
            "-M"
        } else {
            "-T"
        };
        let output = Command::new("ps").args([flag, "-p", &pid]).output();
        let output = String::from_utf8(output.unwrap().stdout).unwrap();
        output.lines().count() - 1
    }

    async fn measure(&self, what: &str, over: Duration, report: &mut String) {
        let (cpu, begun) = (self.cpu_secs(), Instant::now());
        tokio::time::sleep(over).await;
        let cpu = (self.cpu_secs() - cpu) / begun.elapsed().as_secs_f64() * 100.0;
        let (rss, threads) = (self.rss_mib(), self.threads());
        let line = format!("| {what} | {rss:.1} | {threads} | {cpu:.2} |");
        println!("{line}");
        writeln!(report, "{line}").unwrap();
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Everyone who is in a Space of `adapter` walks up and down until told otherwise, and now and then
/// says something.
async fn walk(adapter: &mut Adapter, visits: &[u64], over: Duration) {
    let mut ticks = tokio::time::interval(STEP);
    let begun = Instant::now();
    let mut step = 0;
    let mut seen = 0_u64;
    while begun.elapsed() < over {
        tokio::select! {
            _ = ticks.tick() => {
                step += 1;
                for (at, visit) in visits.iter().enumerate() {
                    let target = Transform {
                        cell_id: 1,
                        x: 0.3 * (at % GUESTS) as f32,
                        z: -3.0 + 0.2 * f64::from(step % 10 - 5).abs() as f32,
                        ..Default::default()
                    };
                    let intent = MoveIntent { client_seq: adapter.next_seq, target: Some(target), speed: 1.0 };
                    adapter.send(*visit, intent).await;
                    if (step as usize + at) % 40 == 0 {
                        let chat = SpatialChat { text: "Another round.".into(), ..Default::default() };
                        adapter.send(*visit, chat).await;
                    }
                }
            }
            message = adapter.stream.next() => {
                message.unwrap().unwrap();
                seen += 1;
            }
        }
    }
    println!("  {seen} messages came back in {:?}", begun.elapsed());
}

async fn fill(platform: &Platform, adapter: &mut Adapter, spaces: &[String]) -> Vec<u64> {
    let mut visits = Vec::new();
    for (at, space_id) in spaces.iter().enumerate() {
        for guest in 0..GUESTS {
            let character = format!("guest-{at}-{guest}");
            let token = platform.visit_token(space_id, &character).await.unwrap();
            visits.push(adapter.enter(space_id, &character, &token).await);
        }
    }
    visits
}

async fn leave(adapter: &mut Adapter, visits: &[u64]) {
    for visit in visits {
        adapter.send(*visit, LeaveSpace {}).await;
    }
}

/// Prints how much memory and CPU `shared-core` takes for twenty Spaces with scripts, awake and
/// asleep. It takes about seven minutes, and its numbers mean something only in a release build:
///
/// `cargo test --release -p sg-cli --test creator_spaces -- --ignored --nocapture`
#[tokio::test(flavor = "multi_thread")]
#[ignore = "measures for minutes"]
async fn what_twenty_spaces_cost() {
    let (platform, dir) = (Platform::start().await, TempDir::new());
    let config = platform.node_config(&dir, SPACES as u32, 5);
    dir.write("shared-core.toml", &config);
    let core = Process::start(&dir.path().join("shared-core.toml"));
    let creators = [
        platform.creator("mirren").await,
        platform.creator("sorrel").await,
    ];
    let mut report = String::from(
        "| State | RSS (MiB) | Threads | CPU (% of one core) |\n| --- | --- | --- | --- |\n",
    );
    let window = Duration::from_secs(20);
    core.measure("Nothing hosted", window, &mut report).await;

    let mut spaces = Vec::new();
    let mut starts = Vec::new();
    for at in 0..SPACES {
        let creator = &creators[at % 2];
        let begun = Instant::now();
        let name = format!("Room {at}");
        let id = creator.create(&name, lounge(json!({}))).await.space_id;
        creator.until(&id, Lifecycle::Running).await;
        starts.push(begun.elapsed());
        spaces.push(id);
    }
    core.measure("20 awake, empty", window, &mut report).await;

    let mut adapter = Adapter::connect(&platform, core.node).await;
    let visits = fill(&platform, &mut adapter, &spaces).await;
    tokio::join!(
        walk(&mut adapter, &visits, window + Duration::from_secs(2)),
        core.measure(
            "20 awake, 100 visitors who walk and talk",
            window,
            &mut report
        ),
    );

    // All but five Spaces empty and go to sleep, once nobody is expected with a token any more.
    let (stay, go) = visits.split_at(5 * GUESTS);
    leave(&mut adapter, go).await;
    let asleep = async || {
        let mut asleep = 0;
        for creator in &creators {
            let spaces = creator.spaces().await;
            let sleeps = |space: &&CreatorSpace| space.state == Lifecycle::IdleSleeping;
            asleep += spaces.iter().filter(sleeps).count();
        }
        asleep
    };
    while asleep().await < 15 {
        walk(&mut adapter, stay, Duration::from_secs(10)).await;
    }
    tokio::join!(
        walk(&mut adapter, stay, window + Duration::from_secs(2)),
        core.measure("5 awake with 25 visitors, 15 asleep", window, &mut report),
    );
    leave(&mut adapter, stay).await;
    while asleep().await < SPACES {
        walk(&mut adapter, &[], Duration::from_secs(5)).await;
    }
    core.measure("20 asleep", window, &mut report).await;

    let mut wakes = Vec::new();
    for id in &spaces {
        let begun = Instant::now();
        platform.visit_token(id, "early-bird").await.unwrap();
        wakes.push(begun.elapsed());
    }
    core.measure("20 woken by a visit", window, &mut report)
        .await;

    // Whatever a start left behind would add up.
    for (rounds, starts) in [(10, 200), (20, 600), (20, 1000)] {
        for _ in 0..rounds {
            for (at, id) in spaces.iter().enumerate() {
                let path = format!("/{id}/start");
                let (status, _) = creators[at % 2].ask(Method::POST, &path, None).await;
                assert_eq!(status, 200);
            }
            for (at, id) in spaces.iter().enumerate() {
                creators[at % 2].until(id, Lifecycle::Running).await;
            }
        }
        let what = format!("20 awake, after {starts} more starts");
        core.measure(&what, window, &mut report).await;
    }

    let spread = |times: &mut Vec<Duration>| {
        times.sort_unstable();
        let ms = |at: usize| times[at].as_millis();
        format!(
            "median {} ms, longest {} ms",
            ms(times.len() / 2),
            ms(times.len() - 1)
        )
    };
    println!("\n{report}");
    println!("From create to running: {}", spread(&mut starts));
    println!(
        "From asking for a token to a woken Space: {}",
        spread(&mut wakes)
    );
}
