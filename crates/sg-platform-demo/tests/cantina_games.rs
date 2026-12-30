//! The example Space in `examples/cantina-games`, as shipped and hosted by a real `shared-core` node,
//! with players from three galaxies: through an Edge adapter of SWG Restoration, one of SWG Source, and
//! an adapter that sends no game message.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::content_catalog::classic_templates::{SPECIES_HUMAN_FEMALE, WEARABLE_SHIRT};
use sg_adapter_common::entry::EntryMode;
use sg_adapter_common::installed::InstalledFiles;
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_adapter::{
    Action, RunningAdapter, TestAdapter, TestAdapterConfig,
};
use sg_adapter_restoration::test_client::{
    ClientLogin, ClientWorld, Place, RestorationTestClient, SimulatedClient,
};
use sg_adapter_swg_source::{SwgSourceEdgeAdapter, SwgSourceTestClient};
use sg_cli::config::{ServerConfig, SharedCore};
use sg_cli::keys::encode_verifying_key;
use sg_modules::{
    ASSETS_CLASSIC_BASE_V1, SYS_EVENTS_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_proto::{CharacterShell, SuiButton, SuiResponse, WearableSlot};
use sg_space::scene::fixture::{village_files, HALL, HUT, SPEEDER, STALL};
use sg_space::scene::{check_installed_world, installed_world_pack};
use sg_space::{AdapterTokenClaims, AdapterTokenIssuer, StubTokenIssuer, VisitTokenClaims};

const SPACE: &str = "cantina-games";
const RESTORATION: &str = "restoration";
const SOURCE: &str = "swg-source";
const PEER: &str = "peer-galaxy";
const MODULES: [&str; 3] = [
    "sg.server.script.kit.v1",
    "sg.server.script.sabacc.v1",
    "sg.server.script.crossed_signals.v1",
];
const SEED: [u8; 32] = [61; 32];
const SOON: Duration = Duration::from_secs(20);
const RUN: f32 = 5.5;
const STEP: Duration = Duration::from_millis(80);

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

const EXAMPLE: &str = "examples/cantina-games";

/// A copy of the example and of the platform's kit, which goes with this value.
struct Example(PathBuf);

impl Example {
    fn copy() -> Self {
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
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = (std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = std::env::temp_dir().join(format!("cantina-games-{}-{}", id.0, id.1));
        let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        for folder in [EXAMPLE, "modules/kit"] {
            copy(&repository.join(folder), &path.join(folder));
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

/// The templates that the games use, which any classic client has.
fn furniture() -> BTreeSet<String> {
    let table = "object/tangible/gambling/table/shared_table_base.iff";
    let jukebox = "object/tangible/terminal/shared_terminal_jukebox.iff";
    let instruments = ["kloo_horn", "mandoviol", "slitherhorn", "nalargon"];
    let instruments =
        instruments.map(|name| format!("object/tangible/instrument/shared_{name}.iff"));
    let village = [HUT, HALL, STALL, SPEEDER];
    let others = [table, jukebox].into_iter().chain(village);
    others.map(String::from).chain(instruments).collect()
}

fn galaxy(core: &SharedCore, name: &str) -> AdapterClientConfig {
    let token = AdapterTokenIssuer::from_seed(SEED).issue(&AdapterTokenClaims {
        origin_galaxy_id: name.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    });
    let world = check_installed_world(&village_files(), "test_village").unwrap();
    let installed = InstalledFiles {
        worlds: [(installed_world_pack("test_village").to_string(), world)].into(),
        templates: furniture(),
    };
    let url = format!("ws://{}", core.local_addr());
    AdapterClientConfig::new(url, name, "cantina-games-test", token)
        .with_support([SYS_SPATIAL_V1].iter().chain(&MODULES).copied())
        .with_handler(SYS_SCENE_V1)
        .with_handler(SYS_EVENTS_V1)
        .with_handler(SYS_WORLD_V1)
        .with_installed(installed)
}

fn admission(galaxy: &str, character: &str) -> EntryAdmission {
    let visit_token = StubTokenIssuer::from_seed(SEED).issue(&VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: SPACE.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    });
    EntryAdmission {
        canonical_character_id: character.into(),
        home_oid: home_oid(character),
        space_id: SPACE.into(),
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

struct Galaxies {
    restoration: EdgeAdapter,
    source: SwgSourceEdgeAdapter,
    /// A galaxy without a game, until it crashes.
    peer: Option<RunningAdapter>,
}

fn login(server: std::net::SocketAddr, character: &str) -> ClientLogin {
    let login = ClientLogin::new(server, character.as_bytes(), home_oid(character));
    furniture()
        .iter()
        .fold(login, |login, path| login.with_template(path))
}

impl Galaxies {
    async fn start(core: &SharedCore) -> Self {
        let bind = "127.0.0.1:0".parse().unwrap();
        let config = |name| EdgeConfig::classic(bind, galaxy(core, name), SPACE);
        let peer = TestAdapter::connect(TestAdapterConfig::classic(galaxy(core, PEER)));
        Self {
            restoration: EdgeAdapter::start(config(RESTORATION)).await.unwrap(),
            source: SwgSourceEdgeAdapter::start(config(SOURCE)).await.unwrap(),
            peer: Some(RunningAdapter::start(peer.await.unwrap())),
        }
    }

    async fn enter_restoration(&mut self, character: &str) -> Player {
        let edge = &mut self.restoration;
        let admission = admission(RESTORATION, character);
        edge.authorize_entry(character.into(), admission)
            .await
            .unwrap();
        let client = RestorationTestClient::enter(login(edge.local_addr(), character)).await;
        while !matches!(
            edge.next_event().await.unwrap(),
            EdgeEvent::VisitStarted { .. }
        ) {}
        Player::new(character, Client::Restoration(client))
    }

    async fn enter_source(&mut self, character: &str) -> Player {
        let edge = &mut self.source;
        let admission = admission(SOURCE, character);
        edge.authorize_entry(character.into(), admission)
            .await
            .unwrap();
        let client = SwgSourceTestClient::enter(login(edge.local_addr(), character)).await;
        while !matches!(
            edge.next_event().await.unwrap(),
            EdgeEvent::VisitStarted { .. }
        ) {}
        Player::new(character, Client::Source(client))
    }

    async fn enter_peer(&self, character: &str) -> Player {
        let peer = self.peer.as_ref().unwrap();
        peer.visit(&admission(PEER, character)).await;
        Player::new(character, Client::Peer(peer.clone(), character.into()))
    }

    /// The galaxy without a game crashes. It takes along everyone there whose [`Player`] is dropped.
    fn crash_peer(&mut self) {
        self.peer = None;
    }

    /// One player from each galaxy.
    async fn enter_all(&mut self) -> [Player; 3] {
        let han = self.enter_restoration("han").await;
        let leia = self.enter_source("leia").await;
        let chewie = self.enter_peer("chewie").await;
        [han, leia, chewie]
    }
}

// ------------------------------------------------------------ Players

enum Client {
    Restoration(RestorationTestClient),
    Source(SwgSourceTestClient),
    Peer(RunningAdapter, String),
}

#[derive(Clone, Debug)]
struct Window {
    id: i64,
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
}

struct Player {
    /// As others see it.
    name: String,
    client: Client,
}

fn screen_of(world: &ClientWorld) -> Screen {
    let windows = world.pages.iter().map(|(id, page)| Window {
        id: i64::from(*id),
        title: page.title.clone(),
        prompt: page.prompt.clone(),
        items: page.items.clone(),
    });
    Screen {
        windows: windows.collect(),
        told: world.system_messages.clone(),
        heard: world.chat.iter().map(|chat| chat.text.clone()).collect(),
        sounds: world.sounds.iter().map(|s| s.sound.clone()).collect(),
    }
}

async fn use_thing<D>(client: &SimulatedClient<D>, name: &str)
where
    D: sg_adapter_restoration::test_client::InstalledClient,
{
    let found = |world: &ClientWorld| world.thing(name).map(|(oid, _)| oid);
    let world = client
        .wait_until(&format!("{name} is there"), |world| found(world).is_some())
        .await;
    client.use_object(found(&world).unwrap()).await;
}

fn answer_page<D>(client: &SimulatedClient<D>, window: &Window, row: Option<u32>)
where
    D: sg_adapter_restoration::test_client::InstalledClient,
{
    let button = row.map_or(SuiButton::Cancel, |_| SuiButton::Ok);
    client.answer_page(window.id as i32, button, row, "");
}

impl Player {
    fn new(character: &str, client: Client) -> Self {
        let name = character.to_uppercase();
        Self { name, client }
    }

    async fn screen(&self) -> Screen {
        match &self.client {
            Client::Restoration(client) => screen_of(&client.world()),
            Client::Source(client) => screen_of(&client.world()),
            Client::Peer(peer, character) => {
                let view = peer.view(character).await;
                let windows = view.windows.into_values().map(|window| Window {
                    id: window.sui_id.into(),
                    title: window.title,
                    prompt: window.prompt,
                    items: window.items,
                });
                let said = view.chat.into_iter().map(|(_, text)| text);
                // An object that speaks.
                let performed = view.performances.iter();
                let spoken = performed.map(|played| played.speech.clone());
                let spoken = spoken.filter(|speech| !speech.is_empty());
                let sounds = view.performances.iter().map(|played| played.sound.clone());
                Screen {
                    windows: windows.collect(),
                    told: view.notices,
                    heard: said.chain(spoken).collect(),
                    sounds: sounds.filter(|sound| !sound.is_empty()).collect(),
                }
            }
        }
    }

    async fn use_object(&self, name: &str) {
        match &self.client {
            Client::Restoration(client) => use_thing(client, name).await,
            Client::Source(client) => use_thing(client, name).await,
            Client::Peer(peer, character) => {
                let look = |peer: &TestAdapter| Some(peer.view(character).thing(name)?.0);
                let object = peer.until(&format!("{name} to be there"), look).await;
                peer.act(character, Action::Use(object)).await;
            }
        }
    }

    /// Chooses a row, or closes the window with its other button.
    async fn answer(&self, window: &Window, row: Option<usize>) {
        let row = row.map(|row| u32::try_from(row).unwrap());
        match &self.client {
            Client::Restoration(client) => answer_page(client, window, row),
            Client::Source(client) => answer_page(client, window, row),
            Client::Peer(peer, character) => {
                let button = row.map_or(SuiButton::Cancel, |_| SuiButton::Ok);
                let answer = SuiResponse {
                    sui_id: u32::try_from(window.id).unwrap(),
                    button: button.into(),
                    selected_index: row,
                    ..Default::default()
                };
                peer.act(character, Action::AnswerWindow(answer)).await;
            }
        }
    }

    async fn pick(&self, window: &Window, choice: &str) {
        let row = window.items.iter().position(|item| item == choice);
        assert!(row.is_some(), "no `{choice}` in {window:?}");
        self.answer(window, row).await;
    }

    /// Waits for a window whose title begins like this.
    async fn window(&self, title: &str) -> Window {
        let what = format!("{} has the window {title:?}", self.name);
        until(&what, async || self.find_window(title).await).await
    }

    async fn find_window(&self, title: &str) -> Option<Window> {
        let mut windows = self.screen().await.windows.into_iter();
        windows.find(|window| window.title.starts_with(title))
    }

    async fn has_heard(&self, text: &str) -> bool {
        let heard = self.screen().await.heard;
        heard.iter().any(|heard| heard.contains(text))
    }

    async fn hears(&self, text: &str) -> String {
        until(&format!("{} hears {text:?}", self.name), async || {
            let mut heard = self.screen().await.heard.into_iter();
            heard.find(|heard| heard.contains(text))
        })
        .await
    }

    async fn is_told(&self, text: &str) -> String {
        until(&format!("{} is told {text:?}", self.name), async || {
            let mut told = self.screen().await.told.into_iter();
            told.find(|told| told.contains(text))
        })
        .await
    }

    async fn sit_down(&self, table: &str) {
        self.use_object(table).await;
        let menu = self.window(table).await;
        self.pick(&menu, "Sit down").await;
    }

    async fn tune_in(&self) {
        self.use_object("Battered jukebox").await;
        let menu = self.window("Crossed Signals").await;
        self.pick(&menu, "Listen for a signal").await;
    }

    /// Plays an instrument, which rests for a moment after each note.
    async fn play(&self, instrument: &str) {
        tokio::time::sleep(Duration::from_millis(350)).await;
        self.use_object(instrument).await;
    }

    /// Walks from the entrance to where every instrument is within reach.
    async fn walk_to_the_band(&self) {
        let path = [
            Place::new(1, 0.0, 0.0, -0.2),
            Place::new(2, 0.0, 0.0, 0.2),
            Place::new(2, 0.0, 0.0, 1.0),
        ];
        match &self.client {
            Client::Restoration(client) => client.walk(&path, RUN, STEP).await,
            Client::Source(client) => client.walk(&path, RUN, STEP).await,
            Client::Peer(peer, character) => {
                let mut from = Place::new(1, 0.0, 0.0, -3.0);
                for goal in path {
                    let steps = (from.distance(&goal) / (RUN * STEP.as_secs_f32())).ceil();
                    for step in 1..=steps as u32 {
                        let part = step as f32 / steps;
                        let cell = if part < 1.0 { from.cell } else { goal.cell };
                        let place = Place {
                            cell,
                            position: [0, 1, 2].map(|axis| {
                                let start = from.position[axis];
                                start + (goal.position[axis] - start) * part
                            }),
                            yaw: 0.0,
                        };
                        peer.act(character, Action::Move { place, speed: RUN })
                            .await;
                        tokio::time::sleep(STEP).await;
                    }
                    from = goal;
                }
            }
        }
    }

    fn assert_no_faults(&self) {
        let faults = match &self.client {
            Client::Restoration(client) => client.world().faults.clone(),
            Client::Source(client) => client.world().faults.clone(),
            Client::Peer(..) => return,
        };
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
        assert!(Instant::now() < deadline, "waited in vain until {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ------------------------------------------------------------ Sabacc

const TABLE: &str = "Sabacc table";
const TURN: &str = "Sabacc: ";

/// The value of a hand as the rules have it, where the lower one wins, and what it is called.
fn judge(cards: &str) -> ((bool, i32, bool, i32, i32), String) {
    let cards: Vec<&str> = cards.split(", ").collect();
    let values = cards.iter().map(|card| match *card {
        "Sylop" => 0,
        card => card.split(' ').next().unwrap().parse::<i32>().unwrap(),
    });
    let values: Vec<i32> = values.collect();
    let (sum, high) = (values.iter().sum::<i32>(), *values.iter().max().unwrap());
    let pure = cards == ["Sylop", "Sylop"];
    let name = match sum {
        _ if pure => "a pure sabacc".to_owned(),
        0 => "sabacc".to_owned(),
        sum => format!("{sum:+}"),
    };
    let rank = (!pure, sum.abs(), sum < 0, -(cards.len() as i32), -high);
    (rank, name)
}

/// The line about who won since `from`, if there is one.
fn result_since(heard: &[String], from: usize) -> Option<usize> {
    let is_result = |line: &String| {
        let mut words = line.split(' ');
        words.any(|word| word == "wins" || word == "win") && line.contains("chip")
    };
    let found = heard[from..].iter().position(is_result);
    found.map(|at| from + at)
}

/// Checks a hand that went to the showdown by the rules. Returns its winners.
fn check_showdown(heard: &[String]) -> Vec<String> {
    let begun = heard.iter().rposition(|line| line.contains("A new hand"));
    let heard = &heard[begun.unwrap()..];
    let mut hands = BTreeMap::new();
    for line in heard {
        if let Some((name, shown)) = line.split_once(" shows ") {
            let (cards, called) = shown.split_once(": ").unwrap();
            let (rank, name_of_hand) = judge(cards);
            assert_eq!(called, format!("{name_of_hand}."), "{line}");
            hands.insert(name.to_owned(), rank);
        }
    }
    assert!(hands.len() > 1, "{heard:?}");
    let best = hands.values().min().unwrap();
    let winners = hands.iter().filter(|(_, rank)| *rank == best);
    let winners: Vec<String> = winners.map(|(name, _)| name.clone()).collect();
    let result = &heard[result_since(heard, 0).unwrap()];
    for name in hands.keys() {
        assert_eq!(result.contains(name), winners.contains(name), "{result}");
    }
    winners
}

/// Plays a hand to the showdown: the first bet is raised, and everyone else goes along.
async fn play_a_hand(players: &[&Player]) {
    let from = players[0].screen().await.heard.len();
    let (mut drew, mut raised) = (0, 0);
    until("the hand is over", async || {
        for (at, player) in players.iter().enumerate() {
            let Some(window) = player.find_window(TURN).await else {
                continue;
            };
            // Nobody else can see the cards, nor has a turn.
            let hand = window.prompt.lines().next().unwrap();
            for (other, watcher) in players.iter().enumerate() {
                let told = watcher.screen().await.told;
                let theirs = told.iter().rfind(|told| told.starts_with("Your hand: "));
                if other != at {
                    let told = theirs.is_some_and(|theirs| theirs.starts_with(hand));
                    assert!(!told, "{} knows of {hand}", watcher.name);
                }
            }
            let has = |choice: &str| window.items.iter().any(|item| item == choice);
            let choice = if has("Stand") {
                drew += 1;
                match drew % 3 {
                    0 => window.items[2].as_str(),
                    1 => "Draw a card",
                    _ => "Stand",
                }
            } else if raised == 0 && has("Raise by 5") {
                raised += 1;
                "Raise by 5"
            } else {
                window.items[0].as_str()
            };
            assert!(choice != "Throw in your hand");
            player.pick(&window, choice).await;
        }
        let heard = players[0].screen().await.heard;
        result_since(&heard, from).map(|_| ())
    })
    .await;
    assert_eq!(raised, 1);
}

/// How many chips a player has after so many hands in this visit.
async fn chips(player: &Player, hands: usize) -> u32 {
    let what = format!("{} is told of chips after {hands} hands", player.name);
    let line = until(&what, async || {
        let told = player.screen().await.told.into_iter();
        told.filter(|line| line.starts_with("You have "))
            .nth(hands - 1)
    })
    .await;
    line.split(' ').nth(2).unwrap().parse().unwrap()
}

// ------------------------------------------------------------ Crossed Signals

const INFORMER: &str = "You are the INFORMER.";

/// What each player knows, the tune that the crew works out of it, and who the informer is.
async fn compare_notes(players: &[&Player], notes: usize) -> (Vec<String>, Option<usize>) {
    let mut tune = vec![None; notes];
    let mut informer = None;
    let mut told = None;
    for (at, player) in players.iter().enumerate() {
        let part = until("everyone has a part", async || {
            let window = player.find_window("Crossed Signals").await?;
            let is_part = window.prompt.contains("Your part") || window.prompt.contains(INFORMER);
            is_part.then_some(window)
        })
        .await;
        if part.prompt.contains(INFORMER) {
            assert_eq!(informer.replace(at), None, "two informers");
            let (_, rest) = part.prompt.split_once("The tune is: ").unwrap();
            told = Some(rest.trim_end_matches('.').to_owned());
            continue;
        }
        let mut known = 0;
        for line in part.prompt.lines() {
            let Some((place, name)) = line
                .strip_prefix("Note ")
                .and_then(|line| line.split_once(" is the "))
            else {
                continue;
            };
            let place: usize = place.parse().unwrap();
            let name = name.trim_end_matches('.').to_owned();
            assert_eq!(tune[place - 1].replace(name), None);
            known += 1;
        }
        assert!(known < notes, "{} needs nobody else", player.name);
    }
    let tune: Vec<String> = tune.into_iter().map(Option::unwrap).collect();
    if let Some(told) = told {
        assert_eq!(told, tune.join(", "));
    }
    (tune, informer)
}

/// Has the crew play the tune, taking turns.
async fn play_tune(crew: &[&Player], tune: &[String], notes: usize) {
    for (at, name) in tune.iter().take(notes).enumerate() {
        let player = crew[at % crew.len()];
        player.play(name).await;
        if at + 1 < tune.len() {
            let fits = format!("{} plays note {} of {}.", player.name, at + 1, tune.len());
            let seen = until(&fits, async || {
                let heard = crew[0].screen().await.heard;
                // An earlier attempt may have had the same note.
                let last = heard.iter().rfind(|line| line.contains(" note"));
                last.is_some_and(|line| line.contains(&fits)).then_some(())
            });
            seen.await;
        }
    }
}

// ------------------------------------------------------------ The tests

fn quick(example: &Example) {
    example.set("sabacc", json!({ "deal_seconds": 1 }));
    example.set("crossed_signals", json!({ "gather_seconds": 1 }));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn players_from_three_galaxies_play_both_games_at_once() {
    let example = Example::copy();
    quick(&example);
    let core = example.start().await;
    let mut galaxies = Galaxies::start(&core).await;
    let players = galaxies.enter_all().await;
    let players: Vec<&Player> = players.iter().collect();
    for player in &players {
        player.is_told(&format!("Welcome, {}.", player.name)).await;
        player.is_told("There is a sabacc table here.").await;
        player.is_told("The jukebox here picks up").await;
        player.sit_down(TABLE).await;
        player.is_told("The house lends you 100 chips.").await;
    }
    // Lots of time passes until the next hand, so that there is only one here.
    for player in &players {
        player.tune_in().await;
    }

    let cards = async {
        play_a_hand(&players).await;
        for player in &players {
            player.hears(" shows ").await;
        }
        let mut total = 0;
        for player in &players {
            total += chips(player, 1).await;
        }
        // What cannot be shared stays for the next hand.
        assert!((299..=300).contains(&total), "{total}");
        let winners = check_showdown(&players[0].screen().await.heard);
        for player in &players {
            let won = winners.contains(&player.name);
            let expected = 90 + if won { 30 / winners.len() as u32 } else { 0 };
            assert_eq!(chips(player, 1).await, expected, "{}", player.name);
        }
        // Everyone gets up, so that no other hand begins.
        for player in &players {
            player.use_object(TABLE).await;
            let menu = player.window(TABLE).await;
            player.pick(&menu, "Leave the table").await;
            player.is_told("You leave the sabacc table.").await;
        }
    };
    let signals = async {
        let (tune, informer) = compare_notes(&players, 5).await;
        let informer = informer.expect("one of three is an informer");
        let crew: Vec<&Player> = (0..3)
            .filter(|at| *at != informer)
            .map(|at| players[at])
            .collect();
        futures(players.iter().map(|player| player.walk_to_the_band())).await;

        // The informer ruins the first attempt.
        play_tune(&crew, &tune, 2).await;
        let wrong = if tune[2] == "nalargon" {
            "slitherhorn"
        } else {
            "nalargon"
        };
        players[informer].play(wrong).await;
        let ruined = format!("{} hits a wrong note.", players[informer].name);
        crew[0].hears(&ruined).await;
        // Nobody plays two notes in a row.
        crew[0].play(&tune[0]).await;
        crew[0].play(&tune[1]).await;
        crew[0]
            .is_told("Somebody else has to play the next note.")
            .await;
        let rest: Vec<&Player> = crew.iter().rev().copied().collect();
        for (at, name) in tune.iter().enumerate().skip(1) {
            rest[(at - 1) % 2].play(name).await;
            let next = if at == 4 {
                "plays the last note".to_owned()
            } else {
                format!("plays note {} of 5", at + 1)
            };
            until(&next, async || {
                let heard = crew[0].screen().await.heard;
                let after = heard.iter().position(|line| line.contains(&ruined))?;
                let mut heard = heard[after..].iter();
                heard.any(|line| line.contains(&next)).then_some(())
            })
            .await;
        }
        for player in &players {
            let ballot = player.window("Who is the informer?").await;
            assert_eq!(ballot.items.len(), 2, "nobody suspects themselves");
            assert!(!ballot.items.contains(&player.name));
            let name = &players[informer].name;
            let suspect = if *name == player.name {
                crew[0].name.clone()
            } else {
                name.clone()
            };
            player.pick(&ballot, &suspect).await;
        }
        let reveal = format!(
            "{} was the informer, and was found out.",
            players[informer].name
        );
        crew[0].hears(&reveal).await;
        let points = crew[0].hears("Points: ").await;
        assert!(points.contains(&format!("{} 3", crew[0].name)), "{points}");
        assert!(points.contains(&format!("{} 3", crew[1].name)), "{points}");
        let none = format!("{} 0", players[informer].name);
        assert!(points.contains(&none), "{points}");
        for player in &players {
            player.is_told("somebody got the message").await;
        }
    };
    tokio::join!(cards, signals);

    for player in &players {
        let sounds = player.screen().await.sounds;
        let shuffle = "sound/item_sabaac_card_shuffle.snd";
        assert!(sounds.iter().any(|sound| sound == shuffle), "{sounds:?}");
        let horn = "sound/pmusic_song1_";
        assert!(sounds.iter().any(|sound| sound.starts_with(horn)));
        player.assert_no_faults();
    }
    assert_no_script_failed();
}

/// Waits for all of them at once.
async fn futures<F: std::future::Future<Output = ()>>(all: impl Iterator<Item = F>) {
    let mut all: Vec<_> = all.map(Box::pin).collect();
    std::future::poll_fn(|context| {
        all.retain_mut(|one| one.as_mut().poll(context).is_pending());
        if all.is_empty() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_hand_goes_on_when_players_vanish_and_the_last_one_wins() {
    let example = Example::copy();
    quick(&example);
    let core = example.start().await;
    let mut galaxies = Galaxies::start(&core).await;
    let [han, leia, chewie] = galaxies.enter_all().await;
    for player in [&han, &leia, &chewie] {
        player.sit_down(TABLE).await;
    }
    let order = han.hears("A new hand for ").await;
    assert!(order.contains("The table stakes are 15 chips."), "{order}");

    // Everyone stands until it is Chewie's turn, whose galaxy then crashes.
    until("it is Chewie's turn", async || {
        for player in [&han, &leia] {
            if let Some(window) = player.find_window(TURN).await {
                player.answer(&window, Some(0)).await;
            }
        }
        chewie.find_window(TURN).await
    })
    .await;
    drop(chewie);
    galaxies.crash_peer();
    han.hears("CHEWIE leaves the table. 5 chips of theirs stay on the table.")
        .await;

    // The others can go on at once. One more leaves, without a word, while it is his turn.
    until("it is Leia's turn", async || {
        if let Some(window) = han.find_window(TURN).await {
            han.answer(&window, Some(0)).await;
        }
        leia.find_window(TURN).await
    })
    .await;
    galaxies.source.leave("leia").await.unwrap();
    han.hears("LEIA leaves the table.").await;
    han.hears("HAN wins 15 chips.").await;
    han.is_told("You have 110 chips.").await;
    han.hears("The table waits for more players.").await;
    // Nothing is left on the screen, and nothing comes later.
    until("Han has no turn", async || {
        han.find_window(TURN).await.is_none().then_some(())
    })
    .await;

    // Whoever comes back begins anew, and the table still works.
    let leia = galaxies.enter_source("leia").await;
    leia.sit_down(TABLE).await;
    leia.is_told("The house lends you 100 chips.").await;
    leia.hears("LEIA sits down with 100 chips.").await;
    play_a_hand(&[&han, &leia]).await;
    let total = chips(&han, 2).await + chips(&leia, 1).await;
    assert!((209..=210).contains(&total), "{total}");
    check_showdown(&leia.screen().await.heard);
    han.assert_no_faults();
    leia.assert_no_faults();
    assert_no_script_failed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_table_does_not_wait_for_somebody_who_is_away() {
    let example = Example::copy();
    let options = json!({ "deal_seconds": 1, "turn_seconds": 1, "rounds": 1.9 });
    example.set("sabacc", options);
    let core = example.start().await;
    let mut galaxies = Galaxies::start(&core).await;
    let han = galaxies.enter_restoration("han").await;
    let leia = galaxies.enter_source("leia").await;
    han.sit_down(TABLE).await;
    leia.sit_down(TABLE).await;

    // Han plays, and Leia never answers.
    let turn = until("Leia has a turn", async || {
        if let Some(window) = han.find_window(TURN).await {
            han.answer(&window, Some(0)).await;
        }
        leia.find_window(TURN).await
    })
    .await;
    assert_eq!(turn.title, "Sabacc: round 1 of 1");
    leia.hears("LEIA stands.").await;
    until("the hand is over", async || {
        if let Some(window) = han.find_window(TURN).await {
            han.answer(&window, Some(0)).await;
        }
        let heard = han.screen().await.heard;
        result_since(&heard, 0)
    })
    .await;
    leia.is_told("You seem to be away").await;
    han.hears("The table waits for more players.").await;
    let left = leia.screen().await.windows;
    assert!(left.is_empty(), "{left:?}");
    assert_no_script_failed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_tune_can_still_be_played_when_somebody_leaves_with_a_part_of_it() {
    let example = Example::copy();
    quick(&example);
    example.set("crossed_signals", json!({ "informer": false, "notes": 4 }));
    let core = example.start().await;
    let mut galaxies = Galaxies::start(&core).await;
    let [han, leia, chewie] = galaxies.enter_all().await;
    for player in [&han, &leia, &chewie] {
        player.tune_in().await;
    }
    let everyone = [&han, &leia, &chewie];
    let (tune, informer) = compare_notes(&everyone, 4).await;
    assert_eq!(informer, None);
    tokio::join!(han.walk_to_the_band(), leia.walk_to_the_band());

    drop(chewie);
    galaxies.crash_peer();
    han.hears("CHEWIE is gone. Somebody else has their part")
        .await;
    // Between them, the others know everything.
    let same = until("the part is handed on", async || {
        let mut known = BTreeSet::new();
        for player in [&han, &leia] {
            let window = player.find_window("Crossed Signals").await?;
            let lines = window.prompt.lines().map(str::to_owned);
            known.extend(lines.filter(|line| line.starts_with("Note ")));
        }
        (known.len() == tune.len()).then_some(known)
    })
    .await;
    for (at, name) in tune.iter().enumerate() {
        assert!(same.contains(&format!("Note {} is the {name}.", at + 1)));
    }
    play_tune(&[&leia, &han], &tune, 4).await;
    han.hears("the message goes out").await;
    let points = han.hears("Points: ").await;
    assert!(
        points.contains("HAN 2") && points.contains("LEIA 2"),
        "{points}"
    );

    // Another tune, which ends when only one is left.
    for player in [&han, &leia] {
        let again = until("they can play again", async || {
            let window = player.find_window("Crossed Signals").await?;
            window
                .items
                .contains(&"Play again".to_owned())
                .then_some(window)
        })
        .await;
        player.pick(&again, "Play again").await;
    }
    compare_notes(&[&han, &leia], 4).await;
    galaxies.source.leave("leia").await.unwrap();
    han.hears("LEIA is gone, and too few are left to play.")
        .await;
    until("Han's part is closed", async || {
        let window = han.find_window("Crossed Signals").await?;
        window
            .items
            .contains(&"Play again".to_owned())
            .then_some(())
    })
    .await;
    assert!(!han.has_heard("Points: HAN 4").await);
    han.assert_no_faults();
    assert_no_script_failed();
}

const VILLAGE: &str = r#"
scene = "test/village"
files = ["client"]
pack = "sg.shared.assets.classic_base.v1"

[world]
terrain = "terrain/test_village.trn"

[ground]
flat = 5
area = [-100, -100, 100, 100]

[[object]]
id = "sabacc_table"
template = "object/tangible/test/shared_stall.iff"
name = "A stump"
at = [3, 0]

[[object]]
template = "object/tangible/test/shared_stall.iff"
name = "A crate"
use_label = "Play sabacc"
at = [-3, 0]

[[object.scripts]]
package = "sg.server.script.sabacc.v1"
script = "table"

[[spawn]]
at = [0, 0]
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scene_can_bring_its_own_tables_and_take_them_away() {
    let example = Example::copy();
    example.set("sabacc", json!({ "deal_seconds": 3 }));
    example.write("village/scene.toml", VILLAGE);
    for (path, file) in village_files() {
        example.write(&format!("village/client/{path}"), file);
    }
    example.write(
        "scripts/doorman/main.luau",
        "local scene = require('sg.shared.capability.scene.v1')
         space.on('visitor.said', function(event)
             scene.remove(scene.find('sabacc_table'))
         end)",
    );
    let config = fs::read_to_string(example.root().join("shared-core.toml")).unwrap();
    let fixture = "builtin_fixture = \"classic-cantina\"";
    assert!(config.contains(fixture));
    let config = config.replace(fixture, "scene_path = \"village/scene.toml\"");
    let both = r#"uses = ["sg.server.script.sabacc.v1", "sg.server.script.crossed_signals.v1"]"#;
    assert!(config.contains(both));
    let config = config.replace(both, r#"uses = ["sg.server.script.sabacc.v1"]"#);
    let table = "object/tangible/gambling/table/shared_table_base.iff";
    assert!(config.contains(table));
    example.write("shared-core.toml", config.replace(table, STALL));
    let core = example.start().await;
    let bind = "127.0.0.1:0".parse().unwrap();
    let config = EdgeConfig::classic(bind, galaxy(&core, RESTORATION), SPACE);
    let mut edge = EdgeAdapter::start(config).await.unwrap();
    let mut players = Vec::new();
    for character in ["bria", "han", "leia", "lando"] {
        let admission = admission(RESTORATION, character);
        edge.authorize_entry(character.into(), admission)
            .await
            .unwrap();
        let client = RestorationTestClient::enter(login(edge.local_addr(), character)).await;
        edge.next_event().await;
        players.push(Player::new(character, Client::Restoration(client)));
    }
    let [bria, han, leia, lando] = &players[..] else {
        unreachable!();
    };
    bria.sit_down("A stump").await;
    han.sit_down("A stump").await;
    leia.sit_down("A stump").await;
    lando.sit_down("A crate").await;
    // Nobody sits at two tables.
    lando.is_told("The cards are dealt once").await;
    lando.sit_down("A stump").await;
    lando.is_told("You already sit at a table.").await;

    han.hears("A new hand for ").await;
    // What somebody who is gone has paid does not keep the others from getting theirs back.
    edge.leave("bria").await.unwrap();
    han.hears("BRIA leaves the table.").await;
    until("somebody has a turn", async || {
        let turns = (han.find_window(TURN).await, leia.find_window(TURN).await);
        (turns.0.is_some() || turns.1.is_some()).then_some(())
    })
    .await;
    let Client::Restoration(client) = &lando.client else {
        unreachable!();
    };
    client.say("Closing time.");
    for player in [han, leia] {
        player.is_told("Everyone has back what they paid").await;
        until("the turn is over", async || {
            player.find_window(TURN).await.is_none().then_some(())
        })
        .await;
        player.sit_down("A crate").await;
        player
            .hears(&format!("{} sits down with 100 chips.", player.name))
            .await;
    }
    until("the hand at the crate begins", async || {
        let heard = lando.screen().await.heard;
        let hands = heard.iter().filter(|line| line.contains("A new hand"));
        (hands.count() == 2).then_some(())
    })
    .await;
    play_a_hand(&[han, leia, lando]).await;
    let total = chips(han, 1).await + chips(leia, 1).await + chips(lando, 1).await;
    assert!((299..=300).contains(&total), "{total}");
    assert_no_script_failed();
}

/// The games are made of general tools alone, so nothing that runs or carries Shared Spaces knows of
/// them.
#[test]
fn nothing_below_the_scripts_knows_of_games() {
    fn check(path: &Path, seen: &mut usize) {
        if path.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                check(&entry.unwrap().path(), seen);
            }
            return;
        }
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        *seen += 1;
        for (line, text) in text.lines().enumerate() {
            let words = text
                .split(|letter: char| !letter.is_ascii_alphabetic())
                .map(str::to_ascii_lowercase);
            for word in words {
                let of_games = [
                    "sabacc", "sylop", "informer", "gambling", "poker", "chips", "ante", "jukebox",
                ];
                assert!(
                    !of_games.contains(&word.as_str()),
                    "{}:{}: {text}",
                    path.display(),
                    line + 1
                );
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut seen = 0;
    check(&root.join("proto"), &mut seen);
    for name in [
        "sg-space",
        "sg-proto",
        "sg-gateway",
        "sg-script",
        "sg-modules",
        "sg-adapter-common",
        "sg-adapter-restoration",
        "sg-adapter-swg-source",
    ] {
        check(&root.join("crates").join(name).join("src"), &mut seen);
    }
    assert!(seen > 50, "only {seen} files");
}
