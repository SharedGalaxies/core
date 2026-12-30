//! The two Spaces in `examples/unplanned-spaces`, as shipped and hosted by a real `shared-core` node,
//! with players from several galaxies.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::Method;
use serde_json::{json, Value};
use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::content_catalog::classic_templates::{SPECIES_HUMAN_FEMALE, WEARABLE_SHIRT};
use sg_adapter_common::entry::EntryMode;
use sg_adapter_common::installed::InstalledFiles;
use sg_adapter_restoration::edge::{
    AllowedCommand, EdgeAdapter, EdgeCommand, EdgeConfig, EdgeEvent,
};
use sg_adapter_restoration::hooks::{JsonObject, Verdict};
use sg_adapter_restoration::link::{EntryAdmission, Standing};
use sg_adapter_restoration::test_client::{
    ClientLogin, ClientWorld, InstalledClient, Place, RestorationTestClient, SimulatedClient,
};
use sg_adapter_swg_source::{SwgSourceEdgeAdapter, SwgSourceTestClient};
use sg_cli::config::{ServerConfig, SharedCore};
use sg_cli::keys::{encode_verifying_key, generate_keypair, parse_signing_key, GeneratedKeypair};
use sg_cli::mint_adapter_token;
use sg_modules::{
    AssetPackClaim, ClientSupport, ASSETS_CLASSIC_BASE_V1, SYS_DOUBLE_HOOKS_V1, SYS_EVENTS_V1,
    SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_platform::app::{App, Clock};
use sg_platform::config::{Config, GalaxyConfig, GalaxyStatus, NodeConfig, Secrets};
use sg_platform::mail::CapturedMail;
use sg_platform::store::SqliteStore;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::hosting::{CreatorSpace, Preview};
use sg_platform_api::{ClientError, DefaultPolicy, EntryVerdict, GalaxyPolicy, VisitRequest};
use sg_platform_demo::Person;
use sg_proto::{CharacterShell, OriginRule, Posture, SuiButton, WearableSlot};
use sg_space::scene::{check_installed_world, installed_world_pack};
use sg_space::{AdapterTokenClaims, AdapterTokenIssuer, StubTokenIssuer, VisitTokenClaims};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

const DIG: &str = "relic-survey";
const RESTORATION: &str = "restoration";
const SOURCE: &str = "swg-source";
const WORLD: &str = "example_field";
const SEED: [u8; 32] = [73; 32];
const SOON: Duration = Duration::from_secs(20);
const RUN: f32 = 5.5;
const STEP: Duration = Duration::from_millis(80);
/// The height of the ground at the dig.
const GROUND: f32 = 5.0;

// ------------------------------------------------------------ The node

/// What scripts logged, which is only ever an error, as none of the examples prints anything.
fn script_log() -> &'static Mutex<Vec<u8>> {
    static LOG: OnceLock<Mutex<Vec<u8>>> = OnceLock::new();
    LOG.get_or_init(|| {
        struct Log;
        impl Write for Log {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                lock(script_log()).extend(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        tracing_subscriber::fmt()
            .with_env_filter("sg_gateway::scripts=info")
            .with_ansi(false)
            .with_writer(|| Log)
            .init();
        Mutex::default()
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

const EXAMPLE: &str = "examples/unplanned-spaces";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        if entry.metadata().unwrap().is_dir() {
            copy(&entry.path(), &to);
        } else {
            fs::copy(entry.path(), to).unwrap();
        }
    }
}

/// Every file under a folder, by its path from there.
fn files_under(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    fn read(folder: &Path, prefix: &str, files: &mut BTreeMap<String, Vec<u8>>) {
        for entry in fs::read_dir(folder).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{prefix}{}", entry.file_name().to_str().unwrap());
            if entry.metadata().unwrap().is_dir() {
                read(&entry.path(), &format!("{name}/"), files);
            } else {
                files.insert(name, fs::read(entry.path()).unwrap());
            }
        }
    }
    let mut files = BTreeMap::new();
    read(folder, "", &mut files);
    files
}

/// A copy of the example and of the platform's kit, which goes with this value.
struct Example(PathBuf);

impl Example {
    fn copy() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(format!("unplanned-spaces-{}-{}", id.0, id.1));
        for folder in [EXAMPLE, "modules/kit"] {
            copy(&repository().join(folder), &path.join(folder));
        }
        Self(path)
    }

    fn root(&self) -> PathBuf {
        self.0.join(EXAMPLE)
    }

    fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.root().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    /// Changes some options of a module.
    fn set(&self, module: &str, options: Value) {
        let path = format!("modules/{module}/options.json");
        let text = fs::read_to_string(self.root().join(&path)).unwrap();
        let mut all: Value = serde_json::from_str(&text).unwrap();
        for (key, value) in options.as_object().unwrap() {
            assert!(all.get(key).is_some(), "{module} has no option {key}");
            all[key] = value.clone();
        }
        self.write(&path, all.to_string());
    }

    async fn start(&self) -> SharedCore {
        script_log();
        let config = fs::read_to_string(self.root().join("shared-core.toml")).unwrap();
        let key = encode_verifying_key(&StubTokenIssuer::from_seed(SEED).verifying_key());
        let config = config.replace("PUT YOUR PUBLIC KEY HERE", &key);
        let mut config = ServerConfig::from_toml_str(&config).unwrap();
        config.bind = "127.0.0.1:0".into();
        config.start_server(Some(&self.root())).await.unwrap()
    }
}

impl Drop for Example {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn assert_no_script_failed() {
    let log = String::from_utf8_lossy(&lock(script_log())).into_owned();
    assert_eq!(log, "", "scripts failed");
}

// ------------------------------------------------------------ The galaxies

fn unix_now() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.unwrap().as_secs()
}

/// Every object template that the example names anywhere, as a client of the classic game has them.
fn templates() -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (path, file) in files_under(&repository().join(EXAMPLE)) {
        if let Some(template) = path.strip_prefix("client/") {
            if template.starts_with("object/") {
                found.insert(template.to_owned());
            }
            continue;
        }
        let Ok(text) = String::from_utf8(file) else {
            continue;
        };
        let is_path = |letter: char| letter.is_ascii_alphanumeric() || "_/.".contains(letter);
        for word in text.split(|letter| !is_path(letter)) {
            if word.starts_with("object/") && word.ends_with(".iff") {
                found.insert(word.to_owned());
            }
        }
    }
    assert!(found.len() > 8, "{found:?}");
    found
}

/// What `shared-core scene client-files examples/unplanned-spaces/client` lists, and the templates.
fn installed() -> InstalledFiles {
    let client = files_under(&repository().join(EXAMPLE).join("client"));
    let world = check_installed_world(&client, WORLD).unwrap();
    InstalledFiles {
        worlds: [(installed_world_pack(WORLD).to_string(), world)].into(),
        templates: templates(),
    }
}

/// How a galaxy connects. It needs none of the modules that run on the Shared Core, only those of
/// its own that are bound to its server.
fn galaxy(core: &SharedCore, name: &str, own_modules: &[&str]) -> AdapterClientConfig {
    let token = AdapterTokenIssuer::from_seed(SEED).issue(&AdapterTokenClaims {
        origin_galaxy_id: name.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    });
    connection(core, name, own_modules, token)
}

fn connection(
    core: &SharedCore,
    name: &str,
    own_modules: &[&str],
    token: String,
) -> AdapterClientConfig {
    let url = format!("ws://{}", core.local_addr());
    AdapterClientConfig::new(url, name, "unplanned-spaces-test", token)
        .with_support([SYS_SPATIAL_V1].iter().chain(own_modules).copied())
        .with_handler(SYS_SCENE_V1)
        .with_handler(SYS_EVENTS_V1)
        .with_handler(SYS_WORLD_V1)
        .with_installed(installed())
}

fn admission(galaxy: &str, space: &str, character: &str) -> EntryAdmission {
    let visit_token = StubTokenIssuer::from_seed(SEED).issue(&VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: space.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    });
    EntryAdmission {
        canonical_character_id: character.into(),
        home_oid: home_oid(character),
        space_id: space.into(),
        visit_token,
        shell: CharacterShell {
            canonical_character_id: character.into(),
            origin_galaxy_id: galaxy.into(),
            display_name: character.to_uppercase(),
            species_template: SPECIES_HUMAN_FEMALE.into(),
            scale: 1.0,
            wearables: vec![WearableSlot {
                asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                template_path: WEARABLE_SHIRT.into(),
                customization_vars: BTreeMap::new(),
            }],
            ..Default::default()
        },
        mode: EntryMode::CharacterSelect,
        in_world: None,
        client: None,
        ship: None,
    }
}

fn home_oid(character: &str) -> u64 {
    character.bytes().fold(44_000_000_000, |oid, byte| {
        oid * 7 % 90_000_000_007 + u64::from(byte)
    })
}

fn login(server: std::net::SocketAddr, character: &str) -> ClientLogin {
    let login = ClientLogin::new(server, character.as_bytes(), home_oid(character));
    templates()
        .iter()
        .fold(login, |login, path| login.with_template(path))
}

// ------------------------------------------------------------ Players

enum Client {
    Restoration(RestorationTestClient),
    Source(SwgSourceTestClient),
}

#[derive(Clone, Debug)]
struct Window {
    id: i32,
    title: String,
    prompt: String,
    items: Vec<String>,
}

/// What a player has on the screen, however their galaxy brings it there.
#[derive(Clone, Debug, Default)]
struct Screen {
    windows: Vec<Window>,
    /// System messages.
    told: Vec<String>,
    /// What was said nearby.
    heard: Vec<String>,
    sounds: Vec<String>,
    effects: Vec<String>,
    animations: Vec<String>,
    /// The names of the things in the scene.
    things: Vec<String>,
}

struct Player {
    /// As others see it.
    name: String,
    client: Client,
}

fn screen_of(world: &ClientWorld) -> Screen {
    let windows = world.pages.iter().map(|(id, page)| Window {
        id: *id,
        title: page.title.clone(),
        prompt: page.prompt.clone(),
        items: page.items.clone(),
    });
    let things = world.objects.values().filter(|object| object.complete);
    Screen {
        windows: windows.collect(),
        told: world.system_messages.clone(),
        heard: world.chat.iter().map(|chat| chat.text.clone()).collect(),
        sounds: world.sounds.iter().map(|s| s.sound.clone()).collect(),
        effects: world.effects.iter().map(|e| e.effect.clone()).collect(),
        animations: world.animations.iter().map(|a| a.action.clone()).collect(),
        things: things.map(|object| object.name.clone()).collect(),
    }
}

async fn use_thing<D: InstalledClient>(client: &SimulatedClient<D>, name: &str) {
    let found = |world: &ClientWorld| world.thing(name).map(|(oid, _)| oid);
    let world = client
        .wait_until(&format!("{name} is there"), |world| found(world).is_some())
        .await;
    client.use_object(found(&world).unwrap()).await;
}

/// Does the same with the client of either galaxy.
macro_rules! with_client {
    ($player:expr, $client:ident => $body:expr) => {
        match &$player.client {
            Client::Restoration($client) => $body,
            Client::Source($client) => $body,
        }
    };
}

impl Player {
    fn new(character: &str, client: Client) -> Self {
        let name = character.to_uppercase();
        Self { name, client }
    }

    fn screen(&self) -> Screen {
        with_client!(self, client => screen_of(&client.world()))
    }

    async fn use_object(&self, name: &str) {
        with_client!(self, client => use_thing(client, name).await);
    }

    /// Chooses a row, or closes the window with its other button.
    fn answer(&self, window: &Window, row: Option<usize>) {
        let row = row.map(|row| u32::try_from(row).unwrap());
        let button = row.map_or(SuiButton::Cancel, |_| SuiButton::Ok);
        with_client!(self, client => client.answer_page(window.id, button, row, ""));
    }

    fn pick(&self, window: &Window, choice: &str) {
        let row = window.items.iter().position(|item| item == choice);
        assert!(row.is_some(), "no `{choice}` in {window:?}");
        self.answer(window, row);
    }

    /// Types into a window that asks for text.
    fn write(&self, window: &Window, text: &str) {
        with_client!(self, client => client.answer_page(window.id, SuiButton::Ok, None, text));
    }

    /// Uses something and picks from the menu that it opens.
    async fn choose(&self, thing: &str, choice: &str) {
        self.use_object(thing).await;
        let menu = self.window(thing).await;
        self.pick(&menu, choice);
    }

    /// Waits for a window whose title begins like this.
    async fn window(&self, title: &str) -> Window {
        let what = format!("{} has the window {title:?}", self.name);
        until(&what, async || self.find_window(title)).await
    }

    fn find_window(&self, title: &str) -> Option<Window> {
        let mut windows = self.screen().windows.into_iter();
        windows.find(|window| window.title.starts_with(title))
    }

    async fn hears(&self, text: &str) -> String {
        until(&format!("{} hears {text:?}", self.name), async || {
            let mut heard = self.screen().heard.into_iter();
            heard.find(|heard| heard.contains(text))
        })
        .await
    }

    async fn is_told(&self, text: &str) -> String {
        until(&format!("{} is told {text:?}", self.name), async || {
            let mut told = self.screen().told.into_iter();
            told.find(|told| told.contains(text))
        })
        .await
    }

    async fn hears_after(&self, seen: usize, text: &str) -> String {
        until(&format!("{} hears {text:?}", self.name), async || {
            let mut heard = self.screen().heard.into_iter().skip(seen);
            heard.find(|heard| heard.contains(text))
        })
        .await
    }

    /// What the player is told from now on that contains `text`.
    async fn is_told_after(&self, seen: usize, text: &str) -> String {
        until(&format!("{} is told {text:?}", self.name), async || {
            let mut told = self.screen().told.into_iter().skip(seen);
            told.find(|told| told.contains(text))
        })
        .await
    }

    /// Walks along a path, and arrives.
    async fn walk(&self, path: &[Place]) {
        let goal = path.last().unwrap();
        let place = with_client!(self, client => {
            client.walk(path, RUN, STEP).await;
            // A step that the Shared Core refuses comes back as a correction.
            tokio::time::sleep(Duration::from_millis(100)).await;
            client.world().own_place().unwrap()
        });
        let off = place.distance(goal);
        assert!(off < 0.5, "{} is at {place:?}, not {goal:?}", self.name);
    }

    fn sit(&self) {
        with_client!(self, client => client.take_posture(Posture::Sitting));
    }

    fn stand(&self) {
        with_client!(self, client => client.take_posture(Posture::Standing));
    }

    /// Where the player stands.
    fn place(&self) -> Place {
        with_client!(self, client => client.world().own_place().unwrap())
    }

    /// Where something is that the player sees.
    async fn place_of(&self, name: &str) -> Place {
        until(&format!("{} sees {name:?}", self.name), async || {
            with_client!(self, client => {
                let world = client.world();
                world.thing(name).and_then(|(oid, _)| world.place_of(oid))
            })
        })
        .await
    }

    /// The connection is lost without a word.
    fn vanish(&self) {
        with_client!(self, client => client.disconnect());
    }

    fn assert_no_faults(&self) {
        let faults = with_client!(self, client => client.world().faults.clone());
        assert_eq!(faults, Vec::<String>::new(), "{}", self.name);
    }
}

/// Asks again and again until there is an answer.
async fn until<T>(what: &str, mut ask: impl AsyncFnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + SOON;
    loop {
        if let Some(answer) = ask().await {
            return answer;
        }
        if Instant::now() >= deadline {
            let log = String::from_utf8_lossy(&lock(script_log())).into_owned();
            panic!("waited in vain until {what}. Scripts logged: {log:?}");
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ------------------------------------------------------------ Game servers

/// What the game server of a galaxy has seen of its players' visits, and what it answers scripts.
#[derive(Default)]
struct ServerLog {
    standings: BTreeMap<String, Standing>,
    /// The rules that hold for each character's double.
    rules: BTreeMap<String, Vec<OriginRule>>,
    /// The commands that the server ran on doubles.
    commands: Vec<AllowedCommand>,
    verdicts: BTreeMap<u64, Verdict>,
    /// The operations that scripts asked for, with who asked.
    calls: Vec<(String, String, JsonObject)>,
    /// The table and row of every lookup, with who asked.
    lookups: Vec<(String, String, String)>,
    refused: Vec<String>,
    /// The server's table of fish as it is right now, which it can change at any time.
    fish: BTreeMap<String, Value>,
    /// Whether the server leaves scripts without an answer.
    silent: bool,
}

enum Ask {
    Enter(EntryAdmission, oneshot::Sender<()>),
    Trigger {
        character: String,
        name: String,
        data: Value,
        waits: bool,
        done: oneshot::Sender<u64>,
    },
    PassOn {
        character: String,
        name: String,
        data: Value,
    },
}

fn object(value: Value) -> JsonObject {
    value.as_object().unwrap().clone()
}

/// The game server of a galaxy with its Origin Adapter. It runs the commands that come through for
/// doubles, and answers what scripts ask of it.
struct GameServer {
    galaxy: &'static str,
    clients: SocketAddr,
    asks: mpsc::UnboundedSender<Ask>,
    log: Arc<Mutex<ServerLog>>,
    running: JoinHandle<()>,
}

impl GameServer {
    async fn start(galaxy: &'static str, config: EdgeConfig) -> Self {
        let mut edge = match galaxy {
            SOURCE => SwgSourceEdgeAdapter::start(config)
                .await
                .unwrap()
                .into_inner(),
            _ => EdgeAdapter::start(config).await.unwrap(),
        };
        let clients = edge.local_addr();
        let log = Arc::new(Mutex::new(ServerLog::default()));
        let (asks, mut asked) = mpsc::unbounded_channel();
        let seen = log.clone();
        let running = tokio::spawn(async move {
            loop {
                tokio::select! {
                    event = edge.next_event() => match event {
                        Some(event) => Self::handle(&edge, &seen, event).await,
                        None => break,
                    },
                    ask = asked.recv() => match ask {
                        Some(ask) => Self::serve(&edge, ask).await,
                        None => break,
                    },
                }
            }
        });
        Self {
            galaxy,
            clients,
            asks,
            log,
            running,
        }
    }

    async fn handle(edge: &EdgeAdapter, log: &Mutex<ServerLog>, event: EdgeEvent) {
        let answer = match event {
            EdgeEvent::VisitStarted {
                canonical_character_id,
                standing,
                ..
            } => {
                lock(log).standings.insert(canonical_character_id, standing);
                None
            }
            EdgeEvent::RulesChanged {
                canonical_character_id,
                rules,
            } => {
                lock(log).rules.insert(canonical_character_id, rules);
                None
            }
            EdgeEvent::CommandAllowed(command) => {
                lock(log).commands.push(command);
                None
            }
            EdgeEvent::TriggerDecided { verdict, .. } => {
                lock(log).verdicts.insert(verdict.hook_id, verdict);
                None
            }
            EdgeEvent::OriginCall { call, .. } => {
                let args = serde_json::from_str(&call.args_json).unwrap_or_default();
                let mut log = lock(log);
                let known = call.operation == "fishing.release";
                log.calls.push((call.module_id, call.operation, args));
                let answer = match known {
                    true => Ok(json!({ "released": true })),
                    false => Err("the server has no such operation".to_owned()),
                };
                (!log.silent).then_some((call.call_id, answer))
            }
            EdgeEvent::TableLookup { lookup, .. } => {
                let mut log = lock(log);
                let row = log.fish.get(&lookup.row).cloned();
                let is_fish = lookup.table == "datatables/fishing/fish.tab";
                log.lookups
                    .push((lookup.module_id, lookup.table, lookup.row));
                let answer = match row {
                    Some(row) if is_fish => Ok(row),
                    _ => Err("no such row".to_owned()),
                };
                (!log.silent).then_some((lookup.call_id, answer))
            }
            EdgeEvent::Refused { error, .. } => {
                lock(log).refused.push(format!("{error:?}"));
                None
            }
            EdgeEvent::Returned(_) => None,
        };
        if let Some((call_id, answer)) = answer {
            edge.answer(call_id, answer).await.unwrap();
        }
    }

    async fn serve(edge: &EdgeAdapter, ask: Ask) {
        match ask {
            Ask::Enter(admission, done) => {
                let character = admission.canonical_character_id.clone();
                let token = character.into_bytes();
                edge.authorize_entry(token, admission).await.unwrap();
                let _ = done.send(());
            }
            Ask::Trigger {
                character,
                name,
                data,
                waits,
                done,
            } => {
                let hook = edge.trigger(&character, &name, object(data), waits).await;
                let _ = done.send(hook.unwrap());
            }
            Ask::PassOn {
                character,
                name,
                data,
            } => edge
                .pass_on(&character, &name, &object(data))
                .await
                .unwrap(),
        }
    }

    fn log(&self) -> MutexGuard<'_, ServerLog> {
        lock(&self.log)
    }

    /// A player of this galaxy enters. Returns how the Shared Space takes them.
    async fn enter(&self, space: &str, character: &str) -> (Player, Standing) {
        let admission = admission(self.galaxy, space, character);
        self.admit(admission).await
    }

    async fn admit(&self, admission: EntryAdmission) -> (Player, Standing) {
        let character = &admission.canonical_character_id.clone();
        self.log().standings.remove(character);
        let (done, authorized) = oneshot::channel();
        self.asks.send(Ask::Enter(admission, done)).ok().unwrap();
        authorized.await.unwrap();
        let login = login(self.clients, character);
        let client = match self.galaxy {
            SOURCE => Client::Source(SwgSourceTestClient::enter(login).await),
            _ => Client::Restoration(RestorationTestClient::enter(login).await),
        };
        let what = format!("{character} is in");
        let standing = until(&what, async || self.log().standings.get(character).cloned());
        (Player::new(character, client), standing.await)
    }

    /// The server's own code is about to do something with a double, and waits to hear whether it may.
    async fn may(&self, character: &str, name: &str, data: Value) -> Verdict {
        let hook = self.trigger(character, name, data, true).await;
        until(&format!("the Shared Space decides {name}"), async || {
            self.log().verdicts.remove(&hook)
        })
        .await
    }

    /// The server's own code did something with a double.
    async fn did(&self, character: &str, name: &str, data: Value) {
        self.trigger(character, name, data, false).await;
    }

    async fn trigger(&self, character: &str, name: &str, data: Value, waits: bool) -> u64 {
        let (done, hook) = oneshot::channel();
        let (character, name) = (character.to_owned(), name.to_owned());
        let ask = Ask::Trigger {
            character,
            name,
            data,
            waits,
            done,
        };
        self.asks.send(ask).ok().unwrap();
        hook.await.unwrap()
    }

    /// Tells the Shared Space of something about a character at home.
    fn pass_on(&self, character: &str, name: &str, data: Value) {
        let (character, name) = (character.to_owned(), name.to_owned());
        let ask = Ask::PassOn {
            character,
            name,
            data,
        };
        self.asks.send(ask).ok().unwrap();
    }

    /// The next command that the server runs on a double from now on.
    async fn runs(&self, seen: usize) -> AllowedCommand {
        until(&format!("{} runs a command", self.galaxy), async || {
            self.log().commands.get(seen).cloned()
        })
        .await
    }

    /// The server is gone, with its Origin Adapter and everyone on it.
    async fn crash(self) {
        self.running.abort();
        let _ = self.running.await;
    }
}

// ------------------------------------------------------------ The dig

const HEAP: [f32; 2] = [-24.0, 4.0];
const TRENCHES: [(&str, [f32; 2]); 3] = [
    ("North trench", [-14.0, 6.0]),
    ("West trench", [-20.0, -8.0]),
    ("South trench", [-8.0, -18.0]),
];
/// The layers of a trench from the top, and the tool that each takes.
const STRATA: [(&str, &str); 4] = [
    ("drift sand", "shovel"),
    ("packed gravel", "pick"),
    ("ash and charcoal", "trowel"),
    ("the floor of an old room", "brush"),
];

fn outdoors(at: [f32; 2]) -> Place {
    Place::new(0, at[0], GROUND, at[1])
}

/// Within reach of what is there.
fn beside(at: [f32; 2]) -> Place {
    outdoors([at[0] + 2.0, at[1]])
}

fn quick_dig(example: &Example) {
    let options = json!({ "dig_seconds": 0.2, "relics": 1, "rest_seconds": 2 });
    example.set("relic_survey", options);
}

/// Reads the scanner at a trench: the layer in which it has something, from 1, if it has.
async fn scan(player: &Player, trench: usize) -> Option<usize> {
    let (name, at) = TRENCHES[trench];
    player.walk(&[beside(at)]).await;
    read_scanner(player, name).await
}

/// Reads the scanner at a trench that the player is beside.
async fn read_scanner(player: &Player, name: &str) -> Option<usize> {
    let seen = player.screen().told.len();
    player.choose(name, "Scan the trench").await;
    let reading = player.is_told_after(seen, "The scanner shows").await;
    let layer = reading.split_once("in layer ").map(|(_, rest)| {
        let digit = rest.chars().next().unwrap();
        digit.to_digit(10).unwrap() as usize
    });
    assert_eq!(
        layer.is_none(),
        reading.contains("shows nothing"),
        "{reading}"
    );
    layer
}

/// Sets to work on a layer of a trench with a tool, and waits until the work has begun. The player is
/// beside the trench. Returns how much the player had heard before.
async fn set_to_work(player: &Player, trench: &str, layer: &str, tool: &str) -> usize {
    let choice = format!("Use the {tool}");
    let begun = format!(
        "{} sets to work on the {layer} with the {tool}.",
        player.name
    );
    let heard = player.screen().heard.len();
    let mut told = player.screen().told.len();
    player.choose(trench, &choice).await;
    until("the work begins", async || {
        let screen = player.screen();
        if screen.heard.iter().skip(heard).any(|line| *line == begun) {
            return Some(());
        }
        // The trench may not know yet that the player sat down.
        let sit = |line: &String| line.starts_with("Sit down by the trench");
        if screen.told.iter().skip(told).any(sit) {
            told = screen.told.len();
            player.choose(trench, &choice).await;
        }
        None
    })
    .await;
    heard
}

/// What a trench says comes of the work that began after the player had heard so much.
async fn outcome(player: &Player, heard: usize) -> String {
    let outcomes = [
        "clears the",
        "lifts a piece",
        "gets nowhere",
        "The wall slumps",
    ];
    until("the work is done", async || {
        let heard = player.screen().heard.into_iter().skip(heard);
        let mut results = heard.filter(|line| outcomes.iter().any(|end| line.contains(end)));
        results.next()
    })
    .await
}

/// A dig as its players know it.
struct Dig {
    /// From which layer on somebody has to brace the wall.
    brace_from: usize,
    /// How many layers of each trench are gone.
    cleared: [usize; 3],
}

impl Dig {
    fn new(brace_from: usize) -> Self {
        let cleared = [0; 3];
        Self {
            brace_from,
            cleared,
        }
    }

    /// Works on the next layer of a trench with a tool, and returns what the trench says comes of it.
    /// The player is beside the trench.
    async fn work(&self, player: &Player, trench: usize, tool: &str) -> String {
        let (layer, _) = STRATA[self.cleared[trench]];
        let heard = set_to_work(player, TRENCHES[trench].0, layer, tool).await;
        outcome(player, heard).await
    }

    /// Has somebody brace the wall of a trench.
    async fn brace(&self, bracer: &Player, trench: usize) {
        let (name, at) = TRENCHES[trench];
        bracer.walk(&[outdoors([at[0], at[1] + 2.0])]).await;
        let seen = bracer.screen().heard.len();
        bracer.choose(name, "Brace the wall").await;
        let braced = format!("{} braces the wall of the", bracer.name);
        bracer.hears_after(seen, &braced).await;
    }

    /// Digs a trench down to a layer in which something lies, and lifts that. The other player braces
    /// the wall where it is deep. With `mistakes`, the digger makes every mistake there is on the way.
    async fn lift(
        &mut self,
        digger: &Player,
        bracer: &Player,
        trench: usize,
        layer: usize,
        mistakes: bool,
    ) {
        let (name, at) = TRENCHES[trench];
        digger.walk(&[beside(at)]).await;
        let mut braced = false;
        while self.cleared[trench] < layer {
            let (stratum, tool) = STRATA[self.cleared[trench]];
            let choice = format!("Use the {tool}");
            if self.cleared[trench] + 1 >= self.brace_from && !braced {
                if mistakes {
                    digger.choose(name, &choice).await;
                    digger.is_told("The wall would come down on you.").await;
                }
                self.brace(bracer, trench).await;
                braced = true;
                if mistakes {
                    bracer.choose(name, &choice).await;
                    bracer
                        .is_told("You cannot dig while you brace the wall.")
                        .await;
                }
            }
            let found = self.cleared[trench] + 1 == layer;
            if tool == "brush" {
                if mistakes {
                    digger.choose(name, &choice).await;
                    let sit = format!("Sit down by the trench to work on {stratum}.");
                    digger.is_told(&sit).await;
                }
                digger.sit();
            }
            if found && mistakes {
                let wrong = if tool == "shovel" { "pick" } else { "shovel" };
                let cracks = format!(
                    "The {wrong} gets nowhere in the {stratum}, and something under it cracks."
                );
                assert_eq!(self.work(digger, trench, wrong).await, cracks);
            }
            let result = self.work(digger, trench, tool).await;
            self.cleared[trench] += 1;
            let expected = if found {
                format!(
                    "{} lifts a piece of something out of the {stratum}!",
                    digger.name
                )
            } else {
                format!("{} clears the {stratum}. Nothing lies in it.", digger.name)
            };
            assert_eq!(result, expected);
            if tool == "brush" {
                digger.stand();
            }
        }
        // Nobody digs on with a find in their hands, if there is anything left to dig.
        let seen = digger.screen().told.len();
        digger.choose(name, "Use the shovel").await;
        let refusal = match layer == STRATA.len() {
            true => "This trench is down to bedrock.",
            false => "Your hands are full.",
        };
        digger.is_told_after(seen, refusal).await;
        if braced && mistakes {
            // Whoever walks off lets go of the wall as well.
            let seen = bracer.screen().heard.len();
            bracer.walk(&[outdoors([at[0], at[1] + 9.0])]).await;
            let gone = format!("{} walks away from the wall.", bracer.name);
            bracer.hears_after(seen, &gone).await;
        } else if braced {
            let seen = bracer.screen().heard.len();
            bracer.choose(name, "Let go of the wall").await;
            let gone = format!("{} lets go of the wall.", bracer.name);
            bracer.hears_after(seen, &gone).await;
        }
    }
}

/// The game server of a galaxy that needs nothing but the dig's scene.
async fn dig_server(core: &SharedCore, galaxy_id: &'static str) -> GameServer {
    survey_server(core, galaxy_id, DIG).await
}

/// The game server of a galaxy whose players go to a Space with a survey.
async fn survey_server(core: &SharedCore, galaxy_id: &'static str, space: &str) -> GameServer {
    let bind = "127.0.0.1:0".parse().unwrap();
    let config = EdgeConfig::classic(bind, galaxy(core, galaxy_id, &[]), space);
    GameServer::start(galaxy_id, config).await
}

/// Where the sorting table in the field lab is within reach from outdoors.
const AT_THE_LAB: [f32; 2] = [0.0, 4.0];

/// Lays out what the player carries. Returns which piece of how many it is.
async fn lay_out(player: &Player) -> (usize, usize) {
    player.walk(&[outdoors(AT_THE_LAB)]).await;
    lay_out_here(player).await
}

/// Lays out what the player carries on a sorting table within reach.
async fn lay_out_here(player: &Player) -> (usize, usize) {
    let seen = player.screen().heard.len();
    player.use_object("Sorting table").await;
    let line = format!("{} lays out piece ", player.name);
    let line = player.hears_after(seen, &line).await;
    let (_, rest) = line.split_once("lays out piece ").unwrap();
    let mut numbers = rest.split(' ').filter_map(|word| word.parse().ok());
    (numbers.next().unwrap(), numbers.next().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_relic_is_dug_up_sorted_and_catalogued_by_two_galaxies() {
    let example = Example::copy();
    quick_dig(&example);
    let core = example.start().await;
    let restoration = dig_server(&core, RESTORATION).await;
    let source = dig_server(&core, SOURCE).await;
    let (han, _) = restoration.enter(DIG, "han").await;
    let (leia, _) = source.enter(DIG, "leia").await;
    for player in [&han, &leia] {
        player.is_told("Welcome to the dig").await;
        player.is_told("relics lie in pieces").await;
        player.use_object("Survey beacon").await;
        let handbook = player.window("Field handbook").await;
        assert!(handbook.prompt.contains("packed gravel: the pick"));
        player.answer(&handbook, None);
    }

    // Each of them digs and each of them braces, turn by turn, until every piece is on the table.
    let mut dig = Dig::new(3);
    let mut readings = Vec::new();
    for trench in 0..TRENCHES.len() {
        readings.push(scan(&han, trench).await);
    }
    let teams = [(&han, &leia), (&leia, &han)];
    let (mut laid, mut pieces) = (0, usize::MAX);
    for (trench, reading) in readings.into_iter().enumerate() {
        let mut reading = reading;
        while let Some(layer) = reading {
            let (digger, bracer) = teams[laid % 2];
            dig.lift(digger, bracer, trench, layer, laid == 0).await;
            (laid, pieces) = lay_out(digger).await;
            reading = match laid == pieces {
                true => None,
                false => scan(teams[laid % 2].0, trench).await,
            };
        }
    }
    assert_eq!(laid, pieces, "pieces are left in the ground");
    let (finder, other) = teams[(laid - 1) % 2];

    // Whoever laid out the last piece is asked for the label, and the other one can look on.
    let entry = finder.window("Catalogue entry").await;
    assert!(entry.prompt.contains("is on the table"), "{entry:?}");
    other.walk(&[outdoors(AT_THE_LAB)]).await;
    other.use_object("Sorting table").await;
    let catalogue = other.window("Survey site").await;
    let sorted = format!("{pieces} of {pieces} pieces sorted.");
    assert!(catalogue.prompt.contains(&sorted), "{catalogue:?}");
    other.answer(&catalogue, None);
    // The module tidies the label, and the Space's own script numbers it.
    finder.write(&entry, "  the   grinning\tone ");
    let news = "The catalogue has a new entry by";
    for player in [&han, &leia] {
        let told = player.is_told(news).await;
        let expected = format!("{news} {}: Lot 1: the grinning one.", finder.name);
        assert_eq!(told, expected);
        let thanks = player.is_told("The site office thanks").await;
        assert!(
            thanks.ends_with(&format!(": {} (1).", finder.name)),
            "{thanks}"
        );
    }
    let restored = finder.hears("Restored: \"Lot 1: the grinning one\"").await;
    let by = format!(", chipped. Catalogued by {}.", finder.name);
    assert!(restored.ends_with(&by), "{restored}");
    let shown = until("the relic is on show", async || {
        let mut things = finder.screen().things.into_iter();
        things.find(|name| name.starts_with("Lot 1: the grinning one ("))
    })
    .await;
    let screen = finder.screen();
    for (seen, expected) in [
        (&screen.sounds, "sound/ui_quest_complete.snd"),
        (&screen.sounds, "sound/item_surveypad_lp.snd"),
        (&screen.effects, "clienteffect/level_granted.cef"),
        (&screen.effects, "clienteffect/survey_sample_mineral.cef"),
        (&screen.animations, "manipulate_low"),
        (&screen.animations, "celebrate"),
        (&screen.animations, "search"),
    ] {
        assert!(
            seen.iter().any(|one| one == expected),
            "{expected}: {seen:?}"
        );
    }

    // The next survey begins by itself, with the trenches as they were and the plinth empty.
    until("the plinth is empty", async || {
        let things = finder.screen().things;
        (!things.contains(&shown)).then_some(())
    })
    .await;
    finder.walk(&[beside(TRENCHES[0].1)]).await;
    finder.use_object(TRENCHES[0].0).await;
    let menu = finder.window(TRENCHES[0].0).await;
    assert!(
        menu.prompt.starts_with("Layer 1 of 4: drift sand."),
        "{menu:?}"
    );
    han.assert_no_faults();
    leia.assert_no_faults();
    assert_no_script_failed();
}

/// What a player is told who takes a find from the spoil heap.
const TAKEN: &str = "Take it to the sorting table.";

/// Searches the spoil heap until something is in it, and takes that.
async fn search_the_heap(player: &Player) {
    player.walk(&[beside(HEAP)]).await;
    until("a find is on the spoil heap", async || {
        (search(player).await == TAKEN).then_some(())
    })
    .await;
}

/// Searches a spoil heap within reach once. Returns what the player is told of it.
async fn search(player: &Player) -> String {
    let seen = player.screen().told.len();
    player.use_object("Spoil heap").await;
    let answers = [TAKEN, "Nothing but sand.", "Your hands are full."];
    until("the heap is searched", async || {
        let mut told = player.screen().told.into_iter().skip(seen);
        told.find(|told| answers.contains(&told.as_str()))
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dig_goes_on_when_a_galaxy_crashes_and_players_vanish() {
    let example = Example::copy();
    let options = json!({
        "dig_seconds": 1.5, "relics": 1, "brace_from_layer": 2, "label_seconds": 2,
    });
    example.set("relic_survey", options);
    let core = example.start().await;
    let restoration = dig_server(&core, RESTORATION).await;
    let source = dig_server(&core, SOURCE).await;
    let (han, _) = restoration.enter(DIG, "han").await;
    let (chewie, _) = restoration.enter(DIG, "chewie").await;
    let (leia, _) = source.enter(DIG, "leia").await;

    let mut dig = Dig::new(2);
    let mut readings = Vec::new();
    for trench in 0..TRENCHES.len() {
        readings.push(scan(&han, trench).await);
    }
    let first = readings.iter().position(Option::is_some).unwrap();
    let (name, at) = TRENCHES[first];
    han.walk(&[beside(at)]).await;
    let cleared = format!("HAN clears the {}. Nothing lies in it.", STRATA[0].0);
    assert_eq!(dig.work(&han, first, STRATA[0].1).await, cleared);
    dig.cleared[first] = 1;

    // Leia braces the wall, and her whole galaxy is gone while Han digs under it.
    dig.brace(&leia, first).await;
    let seen = han.screen().heard.len();
    han.choose(name, &format!("Use the {}", STRATA[1].1)).await;
    han.hears_after(seen, "HAN sets to work on the packed gravel")
        .await;
    drop(leia);
    source.crash().await;
    let slumped =
        "LEIA is gone. The wall slumps, and HAN scrambles out. The packed gravel is as it was.";
    han.hears_after(seen, slumped).await;

    // Chewie takes her place, and Han vanishes with the find in his hands.
    dig.lift(&han, &chewie, first, readings[first].unwrap(), false)
        .await;
    han.vanish();
    search_the_heap(&chewie).await;
    let (mut laid, pieces) = lay_out(&chewie).await;
    assert_eq!(laid, 1);

    // SWG Source is back, and Leia begins anew. The rest comes up with her help.
    let source = dig_server(&core, SOURCE).await;
    let (leia, _) = source.enter(DIG, "leia").await;
    leia.is_told("Welcome to the dig, LEIA.").await;
    for trench in first..TRENCHES.len() {
        while laid < pieces {
            let Some(layer) = scan(&chewie, trench).await else {
                break;
            };
            dig.lift(&chewie, &leia, trench, layer, false).await;
            (laid, _) = lay_out(&chewie).await;
        }
    }
    assert_eq!(laid, pieces, "pieces are left in the ground");

    // Chewie is asked for the label and vanishes too. The relic is catalogued under its own name.
    chewie.window("Catalogue entry").await;
    chewie.vanish();
    let news = leia.is_told("The catalogue has a new entry by").await;
    let by_nobody = "The catalogue has a new entry by somebody who has left: Lot 1: A ";
    assert!(news.starts_with(by_nobody), "{news}");
    leia.is_told("The site office thanks its cataloguers: somebody who has left (1).")
        .await;
    until("the relic is on show", async || {
        let mut things = leia.screen().things.into_iter();
        things.find(|name| name.starts_with("Lot 1: A "))
    })
    .await;
    leia.assert_no_faults();
    assert_no_script_failed();
}

// ------------------------------------------------------------ A survey that brings its own camp

const FIELD: &str = "bare-field";
/// What the survey calls the trenches that it brings itself.
const OWN_TRENCHES: [&str; 3] = ["First trench", "Second trench", "Third trench"];

/// Adds a Space to the example with a survey on a field that has nothing in it. Visitors arrive in the
/// middle of the `area` that they can go to.
fn bare_field(example: &Example, area: [i32; 4]) {
    let scene = format!(
        "scene = \"unplanned/bare_field\"\nfiles = [\"../../client\"]\n\
         pack = \"sg.shared.assets.classic_base.v1\"\n\n[world]\nterrain = \"terrain/example_field.trn\"\n\n\
         [ground]\nflat = {GROUND}\narea = {area:?}\n\n[[spawn]]\nat = [0, 0]\n"
    );
    example.write("scenes/bare_field/scene.toml", scene);
    let config = fs::read_to_string(example.root().join("shared-core.toml")).unwrap();
    let space = format!(
        "\n[[spaces]]\nspace_id = \"{FIELD}\"\nscene_path = \"scenes/bare_field/scene.toml\"\n\
         uses = [\"{SURVEY}\"]\n"
    );
    example.write("shared-core.toml", config + &space);
}

/// How many pieces the catalogue at a sorting table within reach has as sorted.
async fn sorted(player: &Player) -> usize {
    player.use_object("Sorting table").await;
    let catalogue = player.window("Survey site").await;
    player.answer(&catalogue, None);
    let lines = catalogue.prompt.lines();
    let counts = lines.map(|line| {
        let (_, count) = line.split_once(": ").expect(line);
        count
            .split(' ')
            .next()
            .unwrap()
            .parse::<usize>()
            .expect(line)
    });
    counts.sum()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_piece_is_lost_to_whoever_digs_in_two_trenches_or_with_full_hands() {
    let example = Example::copy();
    // Every trench has a piece in it, and nobody has to brace a wall.
    let options = json!({ "dig_seconds": 1.5, "relics": 3, "brace_from_layer": 5 });
    example.set("relic_survey", options);
    bare_field(&example, [-60, -60, 60, 60]);
    let core = example.start().await;
    let restoration = survey_server(&core, RESTORATION, FIELD).await;

    // The survey sets up camp around whoever arrives first, with trenches of its own.
    let (han, _) = restoration.enter(FIELD, "han").await;
    han.hears("A new survey of Survey site: 3 relics in 7 pieces under 3 trenches.")
        .await;
    let (chewie, _) = restoration.enter(FIELD, "chewie").await;
    let (first, second) = (OWN_TRENCHES[0], OWN_TRENCHES[1]);
    let (a, b) = (han.place_of(first).await, han.place_of(second).await);
    assert!(a.distance(&b) < 6.0, "{a:?} {b:?}");
    // Within reach of both trenches, of the spoil heap and of the sorting table.
    let [ax, _, az] = a.position;
    let [bx, _, bz] = b.position;
    let between = outdoors([(ax + bx) / 2.0, (az + bz) / 2.0 + 2.0]);
    for player in [&han, &chewie] {
        player.walk(&[between]).await;
    }

    // Han clears both trenches down to where something lies.
    let mut finds = Vec::new();
    for trench in [first, second] {
        let layer = read_scanner(&han, trench).await.unwrap();
        for (stratum, tool) in &STRATA[..layer - 1] {
            let heard = set_to_work(&han, trench, stratum, tool).await;
            let cleared = format!("HAN clears the {stratum}. Nothing lies in it.");
            assert_eq!(outcome(&han, heard).await, cleared);
        }
        finds.push(STRATA[layer - 1]);
    }
    let ((stratum, tool), (other_stratum, other_tool)) = (finds[0], finds[1]);
    let other_choice = format!("Use the {other_tool}");

    // Nobody works in two trenches at once, so nobody lifts two pieces at once.
    if tool == "brush" {
        han.sit();
    }
    let heard = set_to_work(&han, first, stratum, tool).await;
    let seen = han.screen().told.len();
    han.choose(second, &other_choice).await;
    han.is_told_after(seen, "You are at work in another trench already.")
        .await;
    let lifted = format!("HAN lifts a piece of something out of the {stratum}!");
    assert_eq!(outcome(&han, heard).await, lifted);
    han.is_told_after(seen, "You hold a piece of a relic.")
        .await;
    // Once that work is done, it is only his full hands that keep him from the other trench.
    han.stand();
    let seen = han.screen().told.len();
    han.choose(second, &other_choice).await;
    han.is_told_after(seen, "Your hands are full.").await;

    // Han vanishes with his find, which is on the spoil heap then. Chewie takes it from there while
    // he digs up the other one, and that one goes on the heap in turn.
    han.vanish();
    chewie.hears("HAN left a find behind.").await;
    if other_tool == "brush" {
        chewie.sit();
    }
    let heard = set_to_work(&chewie, second, other_stratum, other_tool).await;
    assert_eq!(search(&chewie).await, TAKEN);
    let lifted = format!("CHEWIE lifts a piece of something out of the {other_stratum}!");
    assert_eq!(outcome(&chewie, heard).await, lifted);
    let on_the_heap = "CHEWIE has no hand free for another find. It is on the spoil heap.";
    chewie.hears_after(heard, on_the_heap).await;
    chewie
        .is_told("Your hands are full, so the piece goes on the spoil heap.")
        .await;
    chewie.stand();
    assert_eq!(search(&chewie).await, "Your hands are full.");

    // Both pieces get to the sorting table.
    lay_out_here(&chewie).await;
    assert_eq!(search(&chewie).await, TAKEN);
    lay_out_here(&chewie).await;
    assert_eq!(sorted(&chewie).await, 2);
    assert_eq!(search(&chewie).await, "Nothing but sand.");
    chewie.assert_no_faults();
    assert_no_script_failed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_survey_sets_up_camp_where_there_is_no_room_for_all_of_it() {
    let example = Example::copy();
    example.set("relic_survey", json!({ "dig_seconds": 0.2, "relics": 3 }));
    // A yard that ends 4 m south of where visitors arrive. The trenches belong 5 m south of there.
    bare_field(&example, [-4, -4, 4, 6]);
    let core = example.start().await;
    let restoration = survey_server(&core, RESTORATION, FIELD).await;
    let (han, _) = restoration.enter(FIELD, "han").await;
    han.hears("A new survey of Survey site: 3 relics in 7 pieces under 3 trenches.")
        .await;

    // What has no room where it belongs stands where Han arrived, and works like any other.
    let here = han.place();
    for trench in OWN_TRENCHES {
        let at = han.place_of(trench).await;
        assert!(at.distance(&here) < 0.5, "{trench} is at {at:?}");
    }
    assert!(han.place_of("Plinth").await.distance(&here) > 4.0);
    let (stratum, tool) = STRATA[0];
    let heard = set_to_work(&han, OWN_TRENCHES[0], stratum, tool).await;
    let cleared = format!("HAN clears the {stratum}. Nothing lies in it.");
    assert_eq!(outcome(&han, heard).await, cleared);

    // The camp is set up once, whoever else arrives.
    let (chewie, _) = restoration.enter(FIELD, "chewie").await;
    chewie.is_told("Survey site: relics lie in pieces").await;
    chewie.place_of(OWN_TRENCHES[2]).await;
    let camp = ["Sorting table", "Spoil heap", "Plinth"];
    for player in [&han, &chewie] {
        let things = player.screen().things;
        for part in OWN_TRENCHES.iter().chain(&camp) {
            let count = things.iter().filter(|thing| thing == part).count();
            assert_eq!(count, 1, "{part}: {things:?}");
        }
    }
    han.assert_no_faults();
    chewie.assert_no_faults();
    assert_no_script_failed();
}

// ------------------------------------------------------------ The derby

const DERBY: &str = "angling-derby";
const TIDEWATER: &str = "tidewater";
const ANGLING: &str = "restoration.server.script.angling.v1";
const FISH_TABLE: &str = "datatables/fishing/fish.tab";
/// The height of the water in the pond.
const WATER: f32 = 4.0;
/// On the shore, within a cast of the shallows.
const SHORE: [f32; 2] = [-2.0, 13.0];

/// A galaxy as the derby meets it: whether it plays doubles, and which modules it brings.
fn derby_galaxy(core: &SharedCore, name: &str, doubles: bool, modules: &[&str]) -> EdgeConfig {
    pond_galaxy(galaxy(core, name, modules), doubles)
}

fn pond_galaxy(mut shared: AdapterClientConfig, doubles: bool) -> EdgeConfig {
    if doubles {
        shared = shared.with_handler(SYS_DOUBLE_HOOKS_V1);
    }
    let bind = "127.0.0.1:0".parse().unwrap();
    let mut config = EdgeConfig::classic(bind, shared, DERBY);
    let command = |name: &str, tag: &str| EdgeCommand {
        name: name.into(),
        tags: vec![tag.into()],
    };
    if doubles {
        config.commands = vec![command("fish", "fishing"), command("attack", "combat")];
    }
    config
}

/// Restoration's game server, which has fishing of its own and brings its module for it.
async fn restoration_server(core: &SharedCore) -> GameServer {
    let config = derby_galaxy(core, RESTORATION, true, &[ANGLING]);
    let server = GameServer::start(RESTORATION, config).await;
    stock(&server);
    server
}

/// Fills the table of fish of a game server.
fn stock(server: &GameServer) {
    server.log().fish = [
        (
            "bluefish",
            json!({ "name": "bluefish", "kilos_per_metre": 6.0, "rarity": "common" }),
        ),
        (
            "minnow",
            json!({ "name": "minnow", "kilos_per_metre": 1.0, "rarity": "common" }),
        ),
        (
            "krayt_eel",
            json!({ "name": "krayt eel", "kilos_per_metre": 4.0, "rarity": "rare" }),
        ),
    ]
    .map(|(key, row)| (key.to_owned(), row))
    .into();
}

struct Derby {
    restoration: GameServer,
    source: GameServer,
    tidewater: GameServer,
}

impl Derby {
    async fn start(core: &SharedCore) -> Self {
        let source = derby_galaxy(core, SOURCE, true, &[]);
        let tidewater = derby_galaxy(core, TIDEWATER, false, &[]);
        Self {
            restoration: restoration_server(core).await,
            source: GameServer::start(SOURCE, source).await,
            tidewater: GameServer::start(TIDEWATER, tidewater).await,
        }
    }
}

fn quick_derby(example: &Example) {
    let options = json!({ "gather_seconds": 1, "heat_seconds": 600, "bite_seconds": 0.3 });
    example.set("angling_derby", options);
    quiet_for(example, 4);
}

/// Sets how long the warden's bell gives the fish a rest, in seconds.
fn quiet_for(example: &Example, seconds: u32) {
    let rules = fs::read_to_string(example.root().join("scripts/warden/rules.json")).unwrap();
    assert!(rules.contains("\"quiet_seconds\": 20"));
    let quiet = format!("\"quiet_seconds\": {seconds}");
    let rules = rules.replace("\"quiet_seconds\": 20", &quiet);
    example.write("scripts/warden/rules.json", rules);
}

/// What SWG Source calls a module for fishing of its own. The id of the galaxy has a hyphen.
const SOURCE_ANGLING: &str = "swg-source.server.script.angling.v1";

/// Gives SWG Source fishing of its own at the pond: a module that says what its server lands, as the
/// server weighs it.
fn source_angling(example: &Example) {
    let manifest = format!(
        "id = \"{SOURCE_ANGLING}\"\norigin_bound = true\n\n\
         [[attach]]\nscript = \"angling.luau\"\nto = \"space\"\n"
    );
    let script = "space.on(\"galaxy/fishing.landed\", function(event)\n\
        \tlocal fish = event.data\n\
        \tspace.emit(\"catch\", { visitor = event.visitor, fish = fish.fish, kilos = fish.kilos })\n\
        end)\n";
    example.write("modules/source_angling/module.toml", manifest);
    example.write("modules/source_angling/angling.luau", script);
    let config = fs::read_to_string(example.root().join("shared-core.toml")).unwrap();
    let optional = format!("uses_optional = [\"{ANGLING}\", ");
    assert!(config.contains(&optional));
    let with_source = format!("uses_optional = [\"{SOURCE_ANGLING}\", \"{ANGLING}\", ");
    let module =
        format!("\n[[modules]]\nid = \"{SOURCE_ANGLING}\"\npath = \"modules/source_angling\"\n");
    let config = config.replace(&optional, &with_source) + &module;
    example.write("shared-core.toml", config);
}

impl Player {
    /// Uses a command of the player's galaxy.
    fn command(&self, command: &str) {
        with_client!(self, client => client.use_command(command, 0, ""));
    }

    fn say(&self, text: &str) {
        with_client!(self, client => client.say(text));
    }

    /// Enters the derby at the scales, which are within reach.
    async fn enter_the_derby(&self) {
        self.enter_derby("Pond derby").await;
    }

    async fn enter_derby(&self, name: &str) {
        self.use_object("Weigh-in scales").await;
        let menu = self.window(name).await;
        self.pick(&menu, "Enter the derby");
    }
}

impl Player {
    /// Casts a rod from the rack and reels in what bites. Returns the news of it.
    async fn reels_in(&self, zone: &str) -> String {
        let seen = self.screen().told.len();
        self.say("cast");
        let cast = format!("You cast into the {zone}.");
        self.is_told_after(seen, &cast).await;
        let bite = self.window("A bite!").await;
        self.confirm(&bite);
        let landed = format!("Pond derby: {} lands a ", self.name);
        self.is_told_after(seen, &landed).await
    }

    /// Closes a window with its first button.
    fn confirm(&self, window: &Window) {
        with_client!(self, client => client.answer_page(window.id, SuiButton::Ok, None, ""));
    }
}

impl GameServer {
    /// A player casts with the galaxy's own command, and the server runs it on the double. Returns
    /// what it runs it with.
    async fn casts(&self, player: &Player) -> JsonObject {
        let seen = self.log().commands.len();
        player.command("fish");
        let cast = self.runs(seen).await;
        assert_eq!(cast.command, "fish");
        cast.args
    }

    /// The server lets a fish bite and lands it for the double, as its own fishing does.
    async fn lands(&self, character: &str, fish: &str, metres: f64) {
        let fish = json!({ "fish": fish, "metres": metres });
        let bite = self.may(character, "fishing.bite", fish.clone()).await;
        assert!(bite.allowed, "{bite:?}");
        assert_eq!(Value::Object(bite.data), fish);
        self.did(character, "fishing.landed", fish).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_derby_counts_what_each_galaxy_lands_by_the_ponds_own_measure() {
    let example = Example::copy();
    quick_derby(&example);
    let core = example.start().await;
    let derby = Derby::start(&core).await;
    let restoration = &derby.restoration;

    // Restoration brings its own fishing, SWG Source plays doubles without it, and Tidewater plays
    // none, so its player watches.
    let (han, hans) = restoration.enter(DERBY, "han").await;
    let (leia, leias) = derby.source.enter(DERBY, "leia").await;
    let (tarn, tarns) = derby.tidewater.enter(DERBY, "tarn").await;
    assert!(!hans.is_spectator && hans.active_modules.contains(&ANGLING.to_owned()));
    assert!(!leias.is_spectator && !leias.active_modules.contains(&ANGLING.to_owned()));
    assert!(tarns.is_spectator, "{tarns:?}");
    assert_eq!(tarns.missing_from_galaxy, [SYS_DOUBLE_HOOKS_V1]);
    han.is_told("Restoration fishes here by its own rules")
        .await;
    leia.is_told("The warden nods. No weapons").await;
    tarn.is_told("The warden waves you to the bench.").await;
    tarn.is_told("Pond derby: you can watch from the shore.")
        .await;

    // The warden's rule is with both galaxies that play doubles, and the rule of Restoration's module
    // with Restoration alone.
    let rules_of = |server: &GameServer, character: &str| {
        let rules = server.log().rules.get(character).cloned();
        rules.map(|rules| {
            let numbers = rules.iter().flat_map(|rule| rule.numbers.iter());
            let numbers: Vec<String> = numbers.map(|number| number.name.clone()).collect();
            let blocked = rules.iter().filter(|rule| rule.block);
            let blocked: Vec<String> = blocked.flat_map(|rule| rule.command_tags.clone()).collect();
            (blocked, numbers)
        })
    };
    let combat = vec!["combat".to_owned()];
    let rod = vec!["fishing_rod_quality".to_owned()];
    until("the rules are with the galaxies", async || {
        let hans = rules_of(restoration, "han")?;
        let leias = rules_of(&derby.source, "leia")?;
        (hans == (combat.clone(), rod.clone()) && leias == (combat.clone(), vec![])).then_some(())
    })
    .await;
    assert_eq!(rules_of(&derby.tidewater, "tarn"), None);
    for player in [&han, &leia] {
        player.command("attack");
        player
            .is_told("Blasters scare the fish. Not at this pond.")
            .await;
    }

    // What Restoration knows of Han at home is news here.
    restoration.pass_on("han", "angler.title", json!({ "title": "Master Angler" }));
    for player in [&han, &leia, &tarn] {
        player
            .is_told("The warden nods at HAN, Master Angler of Restoration.")
            .await;
    }

    han.enter_the_derby().await;
    leia.enter_the_derby().await;
    for player in [&han, &leia, &tarn] {
        player
            .is_told("Pond derby: LEIA of swg-source enters the derby.")
            .await;
        player
            .is_told("Pond derby: A heat begins for HAN and LEIA.")
            .await;
    }

    // Han fishes as Restoration does. Its module asks where he stands, and the warden answers for it
    // with what the derby knows of this pond.
    han.command("fish");
    han.is_told("You are too far from the water to cast.").await;
    han.walk(&[outdoors(SHORE)]).await;
    let cast = restoration.casts(&han).await;
    // The zone is the module's, and the bait is the warden's.
    assert_eq!(
        cast,
        object(json!({ "zone": "shallows", "bait": "pond grub" }))
    );
    han.command("fish");
    han.is_told("Your line is out already.").await;
    restoration.lands("han", "bluefish", 0.5).await;
    for player in [&han, &leia, &tarn] {
        let landed = "Pond derby: HAN lands a bluefish of 3.0 kg. Total: 3.0 kg.";
        player.is_told(landed).await;
    }
    han.is_told("You let the bluefish go.").await;

    // The server changes its table while the Space runs, and the next fish is weighed by it.
    let heavier = json!({ "name": "bluefish", "kilos_per_metre": 10.0, "rarity": "common" });
    restoration.log().fish.insert("bluefish".into(), heavier);
    restoration.casts(&han).await;
    restoration.lands("han", "bluefish", 0.5).await;
    han.is_told("HAN lands a bluefish of 5.0 kg. Total: 8.0 kg.")
        .await;

    // The pond has its own measure, which neither module knows of.
    restoration.casts(&han).await;
    restoration.lands("han", "minnow", 0.4).await;
    han.is_told("HAN lands a minnow of 0.4 kg, which goes back in and counts for nothing.")
        .await;
    restoration.casts(&han).await;
    restoration.lands("han", "krayt_eel", 1.5).await;
    han.is_told("HAN lands a krayt eel of 6.0 kg, which counts 12.0 kg here. Total: 20.0 kg.")
        .await;

    // A fish that the server's table does not have is nobody's catch.
    restoration.casts(&han).await;
    restoration.lands("han", "sand_shark", 3.0).await;
    han.is_told("Nobody can say what your sand_shark weighs: no such row.")
        .await;
    // It goes back into the water like any other, so that nothing stays on the double.
    han.is_told("You let the sand_shark go.").await;
    // Nothing bites on a line that is not out.
    let fish = json!({ "fish": "bluefish", "metres": 2.0 });
    let bite = restoration.may("han", "fishing.bite", fish.clone()).await;
    assert!(!bite.allowed, "{bite:?}");

    // Leia's galaxy brought no fishing, so she takes a rod from the rack and casts it with a word.
    leia.walk(&[outdoors([-2.0, 18.0])]).await;
    leia.use_object("Rod rack").await;
    leia.is_told("You take a rod.").await;
    let landed = leia.reels_in("shallows").await;
    let shallows = ["mudskipper", "reedfin"];
    assert!(
        shallows.iter().any(|fish| landed.contains(fish)),
        "{landed}"
    );
    // Out by the buoy, she swims, and the fish are those of the deeps.
    leia.walk(&[Place::new(0, 12.0, WATER, 15.0)]).await;
    let landed = leia.reels_in("deeps").await;
    let deeps = ["glass eel", "whiskered grouper"];
    assert!(deeps.iter().any(|fish| landed.contains(fish)), "{landed}");

    // Whoever rings the warden's bell gives the fish a rest from both kinds of line. Tarn only
    // watches, so the bell does not ring for him.
    tarn.walk(&[outdoors([-9.0, 11.0])]).await;
    tarn.use_object("Warden's bell").await;
    leia.walk(&[outdoors([-2.0, 18.0])]).await;
    restoration.casts(&han).await;
    leia.use_object("Warden's bell").await;
    let rung = "LEIA rings the warden's bell. Nothing bites for 4 seconds.";
    for player in [&han, &leia, &tarn] {
        player.is_told(rung).await;
    }
    let fish = json!({ "fish": "bluefish", "metres": 1.0 });
    let bite = restoration.may("han", "fishing.bite", fish).await;
    assert!(!bite.allowed, "{bite:?}");
    leia.say("cast");
    leia.is_told("Nothing bites.").await;
    assert!(!tarn
        .screen()
        .told
        .iter()
        .any(|told| told.contains("TARN rings")));
    tokio::time::sleep(Duration::from_secs(4)).await;
    restoration.lands("han", "bluefish", 1.0).await;
    han.is_told("HAN lands a bluefish of 10.0 kg. Total: 30.0 kg.")
        .await;
    // A fish that is let go is nobody's catch either.
    let seen = leia.screen().told.len();
    leia.say("cast");
    let bite = leia.window("A bite!").await;
    leia.answer(&bite, None);
    leia.is_told_after(seen, "It got away.").await;

    // The scales show how the heat stands, and only to those who fish.
    han.walk(&[outdoors([-4.0, 9.0])]).await;
    han.use_object("Weigh-in scales").await;
    let standings = han.window("Pond derby").await;
    let first = standings.prompt.lines().next().unwrap();
    assert_eq!(first, "1. HAN, 30.0 kg, best: krayt eel, 12.0 kg");
    let second = standings.prompt.lines().nth(1).unwrap();
    assert!(second.starts_with("2. LEIA, "), "{standings:?}");
    assert_eq!(standings.items, ["Leave the derby", "Read the rules"]);
    han.answer(&standings, None);
    tarn.use_object("Weigh-in scales").await;

    // The heat ends when too few are left to fish it.
    leia.walk(&[outdoors([-4.0, 11.0])]).await;
    leia.use_object("Weigh-in scales").await;
    let menu = leia.window("Pond derby").await;
    leia.pick(&menu, "Leave the derby");
    for player in [&han, &leia, &tarn] {
        player.is_told("Pond derby: LEIA is out of the heat.").await;
        let over = "Pond derby: Too few are left to fish. HAN wins the heat with 30.0 kg.";
        player.is_told(over).await;
        player
            .is_told("The warden chalks HAN of restoration on the board.")
            .await;
    }
    restoration.casts(&han).await;
    restoration.lands("han", "bluefish", 1.0).await;
    han.is_told("A fine bluefish, but you are in no heat.")
        .await;

    // What the players were shown of it all. An Edge adapter shows a number as a line of text.
    let shown = han.screen();
    for line in [
        "Catch in kg: 0/500",
        "Catch in kg: 30/500",
        "Line in the water",
    ] {
        assert!(shown.told.iter().any(|told| told == line), "{line}");
    }
    for floating in ["krayt eel!", "+12.0 kg"] {
        assert!(
            shown.heard.iter().any(|heard| heard == floating),
            "{floating}"
        );
    }
    for (seen, expected) in [
        (&shown.animations, "fishing_cast"),
        (&shown.animations, "celebrate"),
        (&shown.effects, "clienteffect/fishing_splash.cef"),
        (&shown.sounds, "sound/item_bell_ring.snd"),
        (&shown.sounds, "sound/item_fishing_cast.snd"),
    ] {
        assert!(
            seen.iter().any(|one| one == expected),
            "{expected}: {seen:?}"
        );
    }
    // Restoration's own fishing is nobody else's business, and nobody who watches gets a window.
    let restorations =
        |told: &String| told.contains("Restoration fishes") || told.contains("/fish");
    assert!(!leia.screen().told.iter().any(restorations));
    assert!(!tarn.screen().told.iter().any(restorations));
    assert_eq!(tarn.screen().windows.len(), 0);
    let asked: BTreeSet<_> = restoration.log().lookups.iter().cloned().collect();
    let by_module = |row: &str| (ANGLING.to_owned(), FISH_TABLE.to_owned(), row.to_owned());
    let rows = ["bluefish", "krayt_eel", "minnow", "sand_shark"];
    assert_eq!(asked, rows.into_iter().map(by_module).collect());
    for server in [restoration, &derby.source, &derby.tidewater] {
        let log = server.log();
        // Not even the bell and the scales that Tarn tried, which do nothing for who only watches.
        assert!(log.refused.is_empty(), "{:?}", log.refused);
        let ran_only_casts = log.commands.iter().all(|ran| ran.command == "fish");
        assert!(ran_only_casts, "{:?}", log.commands);
        assert_eq!(log.commands.is_empty(), server.galaxy != RESTORATION);
    }
    for player in [&han, &leia, &tarn] {
        player.assert_no_faults();
    }
    assert_no_script_failed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_heat_goes_on_when_an_angler_vanishes_and_a_galaxy_falls_silent_or_crashes() {
    let example = Example::copy();
    let options = json!({ "gather_seconds": 5, "heat_seconds": 600, "bite_seconds": 0.3 });
    example.set("angling_derby", options);
    let core = example.start().await;
    let restoration = restoration_server(&core).await;
    let source = GameServer::start(SOURCE, derby_galaxy(&core, SOURCE, true, &[])).await;
    let (han, _) = restoration.enter(DERBY, "han").await;
    let (leia, _) = source.enter(DERBY, "leia").await;
    let (wedge, _) = source.enter(DERBY, "wedge").await;
    for player in [&han, &leia, &wedge] {
        player.enter_the_derby().await;
    }
    let begun = wedge.is_told("Pond derby: A heat begins for").await;
    assert!(begun.contains("HAN, LEIA and WEDGE"), "{begun}");

    // Leia vanishes with a fish on her line. The heat goes on without her.
    leia.walk(&[outdoors([-2.0, 18.0])]).await;
    leia.use_object("Rod rack").await;
    leia.is_told("You take a rod.").await;
    leia.say("cast");
    leia.window("A bite!").await;
    leia.vanish();
    for player in [&han, &wedge] {
        player.is_told("Pond derby: LEIA is out of the heat.").await;
    }

    // Wedge lands one out in the deeps, where every fish is a keeper.
    wedge.walk(&[outdoors([-2.0, 18.0])]).await;
    wedge.use_object("Rod rack").await;
    wedge.is_told("You take a rod.").await;
    wedge.walk(&[Place::new(0, 12.0, WATER, 15.0)]).await;
    let landed = wedge.reels_in("deeps").await;
    let total = landed.rsplit_once("Total: ").expect(&landed).1;
    let total = total.trim_end_matches('.').to_owned();

    // Restoration's server lands a fish and then leaves the module without its table. The module
    // says so after a while, and the next fish is weighed as ever.
    han.walk(&[outdoors(SHORE)]).await;
    restoration.casts(&han).await;
    restoration.log().silent = true;
    restoration.lands("han", "bluefish", 0.5).await;
    let unweighed = han
        .is_told("Nobody can say what your bluefish weighs: ")
        .await;
    assert!(!unweighed.contains("no such row"), "{unweighed}");
    // The module asks the server to take the fish off the double all the same.
    until("the bluefish is to go back", async || {
        let log = restoration.log();
        let mut calls = log.calls.iter();
        let released = calls.any(|(module, operation, args)| {
            module == ANGLING && operation == "fishing.release" && args["fish"] == "bluefish"
        });
        released.then_some(())
    })
    .await;
    restoration.log().silent = false;
    restoration.casts(&han).await;
    restoration.lands("han", "bluefish", 0.5).await;
    wedge
        .is_told("Pond derby: HAN lands a bluefish of 3.0 kg. Total: 3.0 kg.")
        .await;

    // The server crashes while Han's line is out. Whoever is gone forfeits, so the heat is Wedge's.
    restoration.casts(&han).await;
    restoration.crash().await;
    drop(han);
    wedge.is_told("Pond derby: HAN is out of the heat.").await;
    let over = format!("Pond derby: Too few are left to fish. WEDGE wins the heat with {total}.");
    wedge.is_told(&over).await;
    wedge
        .is_told("The warden chalks WEDGE of swg-source on the board.")
        .await;

    // Restoration is back. Han starts anew, with no line out and nothing to his name.
    let restoration = restoration_server(&core).await;
    let (han, hans) = restoration.enter(DERBY, "han").await;
    assert!(
        hans.active_modules.contains(&ANGLING.to_owned()),
        "{hans:?}"
    );
    han.is_told("Restoration fishes here by its own rules")
        .await;
    let seen = wedge.screen().told.len();
    han.enter_the_derby().await;
    wedge
        .is_told_after(seen, "Pond derby: A heat begins for WEDGE and HAN.")
        .await;
    han.walk(&[outdoors(SHORE)]).await;
    restoration.casts(&han).await;
    restoration.lands("han", "bluefish", 1.0).await;
    wedge
        .is_told_after(
            seen,
            "Pond derby: HAN lands a bluefish of 6.0 kg. Total: 6.0 kg.",
        )
        .await;

    assert!(
        source.log().refused.is_empty(),
        "{:?}",
        source.log().refused
    );
    assert!(restoration.log().refused.is_empty());
    han.assert_no_faults();
    wedge.assert_no_faults();
    assert_no_script_failed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_derby_hears_a_galaxy_with_a_hyphen_and_asks_about_a_bite_when_it_is_due() {
    let example = Example::copy();
    source_angling(&example);
    let options = json!({ "gather_seconds": 1, "heat_seconds": 600, "bite_seconds": 2 });
    example.set("angling_derby", options);
    quiet_for(&example, 3);
    let core = example.start().await;
    let config = derby_galaxy(&core, SOURCE, true, &[SOURCE_ANGLING]);
    let source = GameServer::start(SOURCE, config).await;
    let (leia, leias) = source.enter(DERBY, "leia").await;
    let (wedge, _) = source.enter(DERBY, "wedge").await;
    let modules = &leias.active_modules;
    assert!(modules.contains(&SOURCE_ANGLING.to_owned()), "{leias:?}");
    leia.enter_the_derby().await;
    wedge.enter_the_derby().await;
    wedge
        .is_told("Pond derby: A heat begins for LEIA and WEDGE.")
        .await;

    // SWG Source lands a fish its own way, and its module says so under the name of the galaxy.
    let fish = json!({ "fish": "glowfish", "kilos": 2.5 });
    source.did("leia", "fishing.landed", fish).await;
    for player in [&leia, &wedge] {
        let landed = "Pond derby: LEIA lands a glowfish of 2.5 kg. Total: 2.5 kg.";
        player.is_told(landed).await;
    }

    // Wedge rings the bell with his line out already. The fish have their rest by the time one would
    // bite, so none does.
    wedge.walk(&[outdoors(SHORE)]).await;
    wedge.use_object("Rod rack").await;
    wedge.is_told("You take a rod.").await;
    let seen = wedge.screen().told.len();
    wedge.say("cast");
    wedge
        .is_told_after(seen, "You cast into the shallows.")
        .await;
    wedge.use_object("Warden's bell").await;
    let rung = "WEDGE rings the warden's bell. Nothing bites for 3 seconds.";
    wedge.is_told_after(seen, rung).await;
    wedge.is_told_after(seen, "Nothing bites.").await;
    assert!(wedge.find_window("A bite!").is_none());

    // A line that goes out during the rest gets its bite once the rest is over.
    let seen = wedge.screen().told.len();
    wedge.say("cast");
    wedge
        .is_told_after(seen, "You cast into the shallows.")
        .await;
    let bite = wedge.window("A bite!").await;
    wedge.confirm(&bite);
    wedge
        .is_told_after(seen, "Pond derby: WEDGE lands a ")
        .await;

    assert!(
        source.log().refused.is_empty(),
        "{:?}",
        source.log().refused
    );
    leia.assert_no_faults();
    wedge.assert_no_faults();
    assert_no_script_failed();
}

// ------------------------------------------------------------ Creators

const AUDIENCE: &str = "platform.test";
const NODE: &str = "node-1";
const OPERATOR: &str = "operator";
const SURVEY: &str = "sg.server.script.relic_survey.v1";
const ANGLERS: &str = "sg.server.script.angling_derby.v1";
const GALAXIES: [&str; 3] = [RESTORATION, SOURCE, TIDEWATER];

/// The Platform, with the three galaxies as their owners registered them, and one node.
struct Platform {
    app: Arc<App>,
    url: String,
    mail: CapturedMail,
    adapter_key: GeneratedKeypair,
    node_key: GeneratedKeypair,
}

impl Platform {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (adapter_key, node_key) = (generate_keypair(), generate_keypair());
        let scenes = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_WORLD_V1, SYS_EVENTS_V1];
        let world = installed_world_pack(WORLD).to_string();
        let galaxy = |galaxy_id: &str, more: &[&str]| GalaxyConfig {
            galaxy_id: galaxy_id.into(),
            name: galaxy_id.into(),
            color: "#4a90d9".into(),
            status: GalaxyStatus::Open,
            adapter_public_keys: vec![adapter_key.public_key.clone()],
            history_public_keys: Vec::new(),
            supports: scenes.iter().chain(more).map(|id| (*id).into()).collect(),
            asset_packs: [ASSETS_CLASSIC_BASE_V1.into(), world.as_str().into()].into(),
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
                galaxy(RESTORATION, &[SYS_DOUBLE_HOOKS_V1, ANGLING]),
                galaxy(SOURCE, &[SYS_DOUBLE_HOOKS_V1]),
                galaxy(TIDEWATER, &[]),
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

    /// What a node of this Platform has in its `shared-core.toml` before it adds the example's
    /// `hosting.toml`, which is all that it hosts.
    fn node_config(&self, example: &Example) -> String {
        example.write("node.key", &self.node_key.private_key);
        let adapters = GALAXIES.map(|galaxy| {
            let key = &self.adapter_key.public_key;
            format!("{galaxy} = [\"{key}\"]\n")
        });
        let visits = GALAXIES.map(|galaxy| {
            let key = self.app.secrets.visit_key(galaxy).unwrap();
            let key = encode_verifying_key(&key.verifying_key());
            format!("{galaxy} = [\"{key}\"]\n")
        });
        let hosting = fs::read_to_string(example.root().join("hosting.toml")).unwrap();
        format!(
            "bind = \"127.0.0.1:0\"\nnode_audience = \"{NODE}\"\n\
             [scoped_issuer_public_keys]\n{}[visit_issuers]\n{}\
             [platform]\nurl = \"{}\"\naudience = \"{AUDIENCE}\"\nnode_id = \"{NODE}\"\n\
             node_key_file = \"node.key\"\n\n{hosting}",
            adapters.concat(),
            visits.concat(),
            self.url,
        )
    }

    fn adapter_token(&self, galaxy: &str, audience: &str) -> String {
        let key = parse_signing_key(&self.adapter_key.private_key).unwrap();
        mint_adapter_token(key, galaxy.into(), 3600, None, Some(audience.into())).unwrap()
    }

    /// A creator who is invited and signed in, once the node offers something.
    async fn creator(&self, handle: &str) -> Creator {
        let mut person = Person::new(&self.url).unwrap();
        person.sign_up(&self.mail, handle, handle).await.unwrap();
        let cookie = person.cookies().unwrap();
        let invite = reqwest::Client::new()
            .put(format!("{}/api/v1/admin/creators/{handle}", self.url))
            .bearer_auth(OPERATOR)
            .json(&json!({}));
        invite.send().await.unwrap().error_for_status().unwrap();
        let creator = Creator {
            url: self.url.clone(),
            cookie,
            offers: OnceLock::new(),
        };
        let offers = until("the node offers its scenes", async || {
            let (status, offers) = creator.ask(Method::GET, "/offers", None).await;
            (status == 200).then_some(offers)
        });
        creator.offers.set(offers.await).unwrap();
        creator
    }

    /// A game server of one of the galaxies, whose players can go to these Spaces.
    async fn game_server(
        &self,
        core: &SharedCore,
        galaxy: &'static str,
        spaces: &[&String],
    ) -> GameServer {
        let modules: &[&str] = if galaxy == RESTORATION {
            &[ANGLING]
        } else {
            &[]
        };
        let token = self.adapter_token(galaxy, NODE);
        let shared = connection(core, galaxy, modules, token);
        let mut config = pond_galaxy(shared, galaxy != TIDEWATER);
        config.spaces = spaces.iter().map(|space| (*space).clone()).collect();
        let server = GameServer::start(galaxy, config).await;
        stock(&server);
        server
    }

    /// A galaxy asks for a visit token for one of its players. Returns it, or why there is none.
    async fn visit_token(
        &self,
        galaxy: &str,
        space: &str,
        character: &str,
    ) -> Result<String, String> {
        let world = installed().worlds.pop_first().unwrap();
        let files = [
            AssetPackClaim::new(ASSETS_CLASSIC_BASE_V1, None),
            AssetPackClaim::new(world.0.as_str(), Some(world.1)),
        ];
        // A client shows whatever its galaxy's adapter can show it.
        let doubles = (galaxy != TIDEWATER).then_some(SYS_DOUBLE_HOOKS_V1);
        let supports = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_WORLD_V1];
        let supports = supports.into_iter().chain(doubles);
        let request = VisitRequest {
            canonical_character_id: character.into(),
            origin_guild_id: None,
            client: Some(ClientSupport::new(supports, files)),
        };
        let token = self.adapter_token(galaxy, AUDIENCE);
        let client = PlatformClient::new(&self.url).unwrap();
        let client = client.with_adapter_token(galaxy, token);
        match client.visit_token(space, &request).await {
            Ok(grant) => Ok(grant.visit_token),
            Err(ClientError::Refused { error, .. }) => Err(error.code),
            Err(other) => panic!("{other}"),
        }
    }

    /// A player asks their galaxy to go to a Space, and the galaxy gets a visit token for them.
    async fn enter(&self, server: &GameServer, space: &str, character: &str) -> (Player, Standing) {
        let token = self.visit_token(server.galaxy, space, character).await;
        let mut admission = admission(server.galaxy, space, character);
        admission.visit_token = token.unwrap_or_else(|refused| panic!("{character}: {refused}"));
        server.admit(admission).await
    }
}

/// Somebody's browser on the website.
struct Creator {
    url: String,
    cookie: String,
    offers: OnceLock<Value>,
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

    /// What the website says of a Space before it is made: what each galaxy's players could do.
    async fn preview(&self, build: &Value) -> BTreeMap<String, EntryVerdict> {
        let body = json!({ "build": build });
        let (status, preview) = self.ask(Method::POST, "/preview", Some(body)).await;
        assert_eq!(status, 200, "{preview}");
        let preview: Preview = serde_json::from_value(preview).unwrap();
        let galaxies = preview.reach.galaxies.into_iter();
        galaxies
            .map(|galaxy| (galaxy.galaxy_id, galaxy.support))
            .collect()
    }

    fn draft(name: &str, build: &Value) -> Value {
        json!({
            "name": name,
            "build": build,
            "access": { "kind": "public" },
            "listed": true,
            "start": true,
        })
    }

    /// Makes a Space and starts it. Returns its id.
    async fn open(&self, name: &str, build: &Value) -> String {
        let draft = Self::draft(name, build);
        let (status, answer) = self.ask(Method::POST, "", Some(draft)).await;
        assert_eq!(status, 201, "{answer}");
        let space: CreatorSpace = serde_json::from_value(answer).unwrap();
        space.space_id
    }
}

/// `examples/unplanned-spaces/hosting.toml` works as it is: a creator makes both Spaces on the website
/// with options of their own, and one node runs them side by side.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_creator_opens_both_spaces_on_a_node_that_offers_them() {
    script_log();
    let example = Example::copy();
    let platform = Platform::start().await;
    // What `shared-core serve` makes of the file before it lets anybody in.
    let config = ServerConfig::from_toml_str(&platform.node_config(&example)).unwrap();
    config.build_gateway_config(Some(&example.root())).unwrap();
    let core = config.start_server(Some(&example.root())).await.unwrap();
    let mirren = platform.creator("mirren").await;
    let offered = |kind: &str| {
        let offers = mirren.offers.get().unwrap()[kind]
            .as_array()
            .unwrap()
            .iter();
        let ids = offers.map(|offer| offer["id"].as_str().unwrap().to_owned());
        ids.collect::<Vec<_>>()
    };
    assert_eq!(offered("scenes"), ["dig_site", "derby_pond"]);
    assert_eq!(offered("modules"), [SURVEY, ANGLERS, ANGLING]);
    // The website suggests the fishing of one galaxy for its own players alone.
    let suggested = mirren.offers.get().unwrap()["modules"].as_array().unwrap();
    let suggested = suggested.iter().filter(|module| module["optional"] == true);
    let suggested: Vec<_> = suggested.map(|module| &module["id"]).collect();
    assert_eq!(suggested, [ANGLING]);

    let survey = json!({ "site_name": "Kessel Dig", "relics": 1 });
    let dig = json!({ "scene": "dig_site", "modules": [{ "id": SURVEY, "options": survey }] });
    let derby = json!({
        "derby_name": "Mirren's Derby", "gather_seconds": 1, "heat_seconds": 5, "bite_seconds": 1,
    });
    let modules = json!([
        { "id": ANGLERS, "options": derby },
        { "id": ANGLING, "optional": true },
    ]);
    let pond = json!({ "scene": "derby_pond", "modules": modules });

    // The website says who could come before she makes anything. Every galaxy has the files of the
    // field, as far as it knows, and each player's client has to show that it has them.
    let world = installed_world_pack(WORLD).to_string();
    let with_the_field = EntryVerdict::DependsOnClient {
        asset_packs: vec![world.as_str().into()],
    };
    let reach = mirren.preview(&dig).await;
    for galaxy in GALAXIES {
        assert_eq!(reach[galaxy], with_the_field, "{galaxy}");
    }
    // Nor does the pond turn a galaxy away: not for lack of Restoration's fishing, and not for lack
    // of doubles, without which its players watch.
    let reach = mirren.preview(&pond).await;
    for galaxy in GALAXIES {
        assert_eq!(reach[galaxy], with_the_field, "{galaxy}");
    }

    // What does not fit an option is refused.
    for seconds in [1.0, 5.5] {
        let mut hasty = pond.clone();
        hasty["modules"][0]["options"]["heat_seconds"] = json!(seconds);
        let draft = Creator::draft("Hasty Pond", &hasty);
        let (status, _) = mirren.ask(Method::POST, "", Some(draft)).await;
        assert!((400..500).contains(&status), "{status}");
    }

    let dig = mirren.open("Kessel Dig", &dig).await;
    let pond = mirren.open("Mirren's Pond", &pond).await;
    let spaces = [&dig, &pond];
    let restoration = platform.game_server(&core, RESTORATION, &spaces).await;
    let source = platform.game_server(&core, SOURCE, &spaces).await;
    let tidewater = platform.game_server(&core, TIDEWATER, &spaces).await;

    // The dig has her name for it, and one relic in a survey instead of two.
    let (han, _) = platform.enter(&restoration, &dig, "han").await;
    let (leia, _) = platform.enter(&source, &dig, "leia").await;
    let (tarn, tarns) = platform.enter(&tidewater, &dig, "tarn").await;
    assert!(!tarns.is_spectator, "{tarns:?}");
    for player in [&han, &leia, &tarn] {
        let welcome = format!("Welcome to the dig, {}.", player.name);
        player.is_told(&welcome).await;
        player.is_told("Kessel Dig: relics lie in pieces").await;
    }
    tarn.walk(&[outdoors(AT_THE_LAB)]).await;
    tarn.use_object("Sorting table").await;
    let catalogue = tarn.window("Kessel Dig").await;
    assert_eq!(catalogue.prompt.lines().count(), 1, "{catalogue:?}");

    // At the pond, Chewie fishes as Restoration does, Wedge takes a rod from the rack, and Lando of
    // Tidewater watches.
    let (chewie, chewies) = platform.enter(&restoration, &pond, "chewie").await;
    let (wedge, wedges) = platform.enter(&source, &pond, "wedge").await;
    let (lando, landos) = platform.enter(&tidewater, &pond, "lando").await;
    assert!(!chewies.is_spectator && chewies.active_modules.contains(&ANGLING.to_owned()));
    assert!(!wedges.is_spectator && !wedges.active_modules.contains(&ANGLING.to_owned()));
    assert!(landos.is_spectator, "{landos:?}");
    assert_eq!(landos.missing_from_galaxy, [SYS_DOUBLE_HOOKS_V1]);
    assert_eq!(core.occupancy().len(), 2);
    chewie
        .is_told("Restoration fishes here by its own rules")
        .await;
    lando.is_told("The warden waves you to the bench.").await;
    lando
        .is_told("Mirren's Derby: you can watch from the shore.")
        .await;
    for player in [&chewie, &wedge] {
        player
            .is_told("Mirren's Derby: step up to the scales")
            .await;
    }
    // What a galaxy tells of its players is heard here as well.
    restoration.pass_on(
        "chewie",
        "angler.title",
        json!({ "title": "Master Angler" }),
    );
    lando
        .is_told("The warden nods at CHEWIE, Master Angler of Restoration.")
        .await;
    wedge.walk(&[outdoors(SHORE)]).await;
    wedge.use_object("Rod rack").await;
    wedge.is_told("You take a rod.").await;

    wedge.enter_derby("Mirren's Derby").await;
    wedge
        .is_told("A heat begins once somebody else enters.")
        .await;
    chewie.enter_derby("Mirren's Derby").await;
    chewie.walk(&[outdoors(SHORE)]).await;
    let begun = "Mirren's Derby: A heat begins for WEDGE and CHEWIE. You have 5 seconds.";
    wedge.is_told(begun).await;

    // The warden is asked about a fish of Restoration's before its module is. A heat is as short as
    // she made it, and the next one begins by itself.
    let landed = until("Chewie lands a fish in a heat", async || {
        let seen = chewie.screen().told.len();
        let cast = restoration.casts(&chewie).await;
        assert_eq!(
            cast,
            object(json!({ "zone": "shallows", "bait": "pond grub" }))
        );
        restoration.lands("chewie", "bluefish", 0.5).await;
        let news = until("the fish is landed", async || {
            let mut told = chewie.screen().told.into_iter().skip(seen);
            told.find(|told| told.contains("CHEWIE lands a ") || told.contains("in no heat"))
        });
        Some(news.await).filter(|news| news.contains("CHEWIE lands a "))
    })
    .await;
    let total = landed.rsplit_once("Total: ").expect(&landed).1;
    let over = format!("Mirren's Derby: Time is up. CHEWIE wins the heat with {total}");
    for player in [&chewie, &wedge, &lando] {
        player.is_told(&over).await;
    }
    until("the next heat begins", async || {
        let told = wedge.screen().told;
        (told.iter().filter(|told| *told == begun).count() > 1).then_some(())
    })
    .await;

    for server in [&restoration, &source, &tidewater] {
        assert!(
            server.log().refused.is_empty(),
            "{:?}",
            server.log().refused
        );
    }
    for player in [&han, &leia, &tarn, &chewie, &wedge, &lando] {
        player.assert_no_faults();
    }
    assert_no_script_failed();
}
