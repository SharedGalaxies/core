//! `examples/duel-arena` as a creator would run it: the shipped configuration and modules on a live
//! Shared Core, with one fighter who has a game client and one from a galaxy without a game, and a
//! spectator from a third galaxy. The Shared Core knows nothing of duels.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::entry::EntryMode;
use sg_adapter_common::installed::InstalledFiles;
use sg_adapter_restoration::dialect::ClientDialect;
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeCommand, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::hooks::{Answer, Verdict};
use sg_adapter_restoration::link::{EntryAdmission, Standing};
use sg_adapter_restoration::test_adapter::{Action, Subject, TestAdapter, TestAdapterConfig, View};
use sg_adapter_restoration::test_client::{
    ClientLogin, ClientWorld, InstalledClient, Place, RestorationTestClient, SimulatedClient,
};
use sg_adapter_swg_source::{SwgSourceDialect, SwgSourceTestClient};
use sg_cli::config::{ScriptConfig, ServerConfig, SharedCore};
use sg_cli::keys::{generate_keypair, parse_signing_key, GeneratedKeypair};
use sg_cli::{mint_adapter_token, mint_visit_token};
use sg_modules::{
    ASSETS_CLASSIC_BASE_V1, SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1,
};
use sg_proto::{CharacterShell, OriginRule, Posture, SuiButton, SuiResponse, WearableSlot};

const RESTORATION: &str = "restoration";
const CORE3: &str = "core3";
const SOURCE: &str = "source";
const RESTORATION_COMBAT: &str = "restoration.server.script.combat.v1";
const CORE3_COMBAT: &str = "core3.server.script.combat.v1";
const NATIVE: &str = "sg.server.script.native_duel.v1";
const LIGHTNING: &str = "sg.server.script.lightning_duel.v1";
const RELIC: &str = "sg.server.script.relic_duel.v1";
/// What the names of spaces begin with in which something is made to fail.
const FAULTY: &str = "faulty-";
/// All that scripts may log there.
const EXPECTED_FAULTS: [&str; 3] = [
    "it is malformed",
    "the package does too much at once",
    "the package already has 3 windows open",
];
const KEY: &str = "<BASE64_PUBLIC_KEY>";

const TERMINAL_NAME: &str = "Duel Terminal";
const TEMPLATES: [&str; 3] = [
    "object/tangible/furniture/all/shared_frn_all_data_terminal_free_s1.iff",
    "object/tangible/jedi/shared_jedi_holocron_dark.iff",
    "object/tangible/component/weapon/lightsaber/shared_lightsaber_module_force_crystal.iff",
];
const BOLT: &str = "clienteffect/trap_electric_01.cef";

/// Where the relic is, one burst after the other: the ring has its middle at 6 and a radius of 3.5.
const RELIC_X: [f32; 3] = [6.0, 3.55, 8.45];

const FOYER: u32 = 1;
const BAR: u32 = 2;
const FRAME: Duration = Duration::from_millis(2);
const SOON: Duration = Duration::from_secs(10);
const SPEED: f32 = 5.5;

// The example

fn example() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/duel-arena")
}

struct TempDir(PathBuf);

impl TempDir {
    /// A copy of the example, with other values for some of the options of its modules.
    fn with_example(options: &[(&str, Value)]) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let number = COUNTER.fetch_add(1, Ordering::Relaxed);
        let name = format!("sg-player-duel-{}-{number}", std::process::id());
        let dir = Self(std::env::temp_dir().join(name));
        copy(&example(), &dir.0);
        for (module, changed) in options {
            let path = dir.0.join("modules").join(module).join("options.json");
            let mut options: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            for (key, value) in changed.as_object().unwrap() {
                let option = options.get_mut(key);
                *option.unwrap_or_else(|| panic!("{module} has no option `{key}`")) = value.clone();
            }
            fs::write(&path, options.to_string()).unwrap();
        }
        dir
    }

    /// A configuration of the example, with a key in place of the placeholder.
    fn config(&self, file: &str, key: &GeneratedKeypair) -> ServerConfig {
        let path = self.0.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains(KEY));
        fs::write(&path, text.replace(KEY, &key.public_key)).unwrap();
        ServerConfig::from_file(&path).unwrap()
    }

    /// Replaces something that a file has in one place.
    fn patch(&self, file: &str, from: &str, to: &str) {
        let path = self.0.join(file);
        let text = fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches(from).count(), 1, "`{from}` in {file}");
        fs::write(&path, text.replace(from, to)).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let to = to.join(entry.file_name());
        match entry.file_type().unwrap().is_dir() {
            true => copy(&entry.path(), &to),
            false => drop(fs::copy(entry.path(), to).unwrap()),
        }
    }
}

// What scripts log

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Everything that scripts of this process print or fail with, and what the gateway warns of.
fn script_log() -> &'static Log {
    static LOG: OnceLock<Log> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = Log::default();
        let writer = log.clone();
        tracing_subscriber::fmt()
            .with_env_filter("sg_gateway::scripts=info,sg_script=info")
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .init();
        log
    })
}

/// The entries of the log that are about this space, or about any that is not meant to fail.
fn logged(faulty_space: Option<&str>) -> Vec<String> {
    let log = script_log().0.lock().unwrap().clone();
    let mut entries: Vec<String> = Vec::new();
    for line in String::from_utf8_lossy(&log).lines() {
        match entries.last_mut() {
            // Only the first line of an entry begins with the time.
            Some(entry) if !line.starts_with("20") => *entry += line,
            _ => entries.push(line.into()),
        }
    }
    entries.retain(|entry| match faulty_space {
        Some(space) => entry.contains(&format!("space_id=\"{space}\"")),
        None => !entry.contains(&format!("space_id=\"{FAULTY}")),
    });
    entries
}

fn assert_no_script_errors() {
    assert_eq!(logged(None), Vec::<String>::new());
}

// Who comes

fn bar(x: f32, z: f32) -> Place {
    Place::new(BAR, x, 0.0, z)
}

fn home_oid(character: &str) -> u64 {
    character.bytes().fold(44_000_000_000, |oid, byte| {
        oid * 7 % 90_000_000_007 + u64::from(byte)
    })
}

fn login_token(character: &str) -> Vec<u8> {
    format!("login-{character}").into_bytes()
}

fn shell(galaxy: &str, character: &str) -> CharacterShell {
    let worn = |path: &str| WearableSlot {
        asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
        template_path: path.into(),
        ..Default::default()
    };
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: character.to_uppercase(),
        species_template: SPECIES_HUMAN_MALE.into(),
        scale: 1.0,
        wearables: vec![worn(WEARABLE_SHIRT), worn(WEARABLE_BOOTS)],
        ..Default::default()
    }
}

async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    let limited = tokio::time::timeout(SOON, future).await;
    limited.unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// The game servers of both fighters: what their doubles were made to do, and their tables.
#[derive(Default)]
struct Servers {
    /// The character, the operation and the module that asked for it.
    done: Vec<(String, String, String)>,
    /// The `damage` and `action_left` of a hit of Restoration.
    hit: Value,
    /// What an operation answers, or a row of the table, instead of what is right.
    odd: BTreeMap<&'static str, Value>,
    /// The operation, or `table`, that Core3 does not answer for now.
    held: Option<&'static str>,
}

impl Servers {
    fn call(&mut self, character: &str, module: &str, operation: &str) -> Answer {
        let done = (character.into(), operation.into(), module.into());
        self.done.push(done);
        if let Some(odd) = self.odd.get(operation) {
            return Ok(odd.clone());
        }
        match operation {
            "combat.sheet" => Ok(json!({
                "health": 20_000, "max_health": 20_000, "action": 9_000, "max_action": 9_000,
            })),
            "ham.sheet" => Ok(json!({ "health": 1_000, "action": 800, "mind": 600 })),
            "combat.restore" | "ham.restore" => Ok(Value::Null),
            _ => Err(format!("there is no `{operation}`")),
        }
    }

    /// The live table of the Core3 galaxy.
    fn row(&self, table: &str, row: &str) -> Answer {
        assert_eq!(table, "datatables/combat/combat_abilities.tab");
        if let Some(odd) = self.odd.get(row) {
            return Ok(odd.clone());
        }
        let (damage, pool, mind_cost, range) = match row {
            "mindblast" => (60, "mind", 100, 30),
            "saberslash" => (100, "health", 0, 30),
            "stab" => (100, "health", 0, 1),
            "deathblow" => (900, "health", 5_000, 30),
            _ => return Err(format!("{table} has no row `{row}`")),
        };
        Ok(json!({
            "damage": damage, "pool": pool, "health_cost": 0, "action_cost": 50,
            "mind_cost": mind_cost, "range": range, "speed": 0.2,
            "animation": "force_throw", "effect": "clienteffect/pl_force_throw.cef",
        }))
    }

    fn restored(&self, character: &str) -> usize {
        let done = self.done.iter();
        done.filter(|(who, operation, _)| who == character && operation.ends_with(".restore"))
            .count()
    }
}

/// What is different from the example as it is shipped.
#[derive(Default)]
struct Changes<'a> {
    /// More rules than those of the space.
    rules: &'a [&'a str],
    options: &'a [(&'a str, Value)],
    /// Files under `modules`, and what in them is replaced with what.
    patches: &'a [(&'a str, &'a str, &'a str)],
    /// A script of the space's own that decides `native_duel/hit`.
    house_script: Option<&'a str>,
    servers: Servers,
}

/// One of the spaces of `arena.toml` on a night when two galaxies fight and a third one watches.
struct Night {
    space: &'static str,
    key: GeneratedKeypair,
    edge: EdgeAdapter,
    /// The adapter of Greedo's galaxy.
    peer: TestAdapter,
    /// The adapter of the galaxy whose client cannot take part, and its visitor.
    source: EdgeAdapter,
    leia: SwgSourceTestClient,
    han: RestorationTestClient,
    /// What Han's galaxy was told to arrange with his double, and what it ran.
    han_rules: Vec<OriginRule>,
    allowed: Vec<String>,
    decided: Vec<Verdict>,
    servers: Servers,
    answered: BTreeSet<u64>,
    hook_id: u64,
    /// Challenges that were accepted.
    duels: usize,
    core: SharedCore,
    _dir: TempDir,
}

impl Night {
    /// Han, Greedo and Leia have entered, and nobody has done anything.
    async fn start(space: &'static str, options: &[(&str, Value)]) -> Self {
        let changes = Changes {
            options,
            ..Default::default()
        };
        Self::with(space, changes).await
    }

    async fn with(space: &'static str, changes: Changes<'_>) -> Self {
        script_log();
        let quick = json!({
            "countdown_seconds": 1, "invitation_seconds": 5, "leave_ring_seconds": 1,
        });
        let options: Vec<_> = [("duel_arena", quick)]
            .into_iter()
            .chain(changes.options.iter().cloned())
            .collect();
        let dir = TempDir::with_example(&options);
        for (file, from, to) in changes.patches {
            dir.patch(&format!("modules/{file}"), from, to);
        }
        if let Some(kind) = space.strip_prefix(FAULTY) {
            let shipped = format!("space_id = \"duel-{kind}\"");
            dir.patch("arena.toml", &shipped, &format!("space_id = \"{space}\""));
        }
        let key = generate_keypair();
        let mut config = dir.config("arena.toml", &key);
        config.bind = "127.0.0.1:0".into();
        for entry in &mut config.spaces {
            let rules = changes.rules.iter();
            entry.uses.extend(rules.map(|id| (*id).into()));
        }
        if let Some(script) = changes.house_script {
            let path = dir.0.join("scripts/tampering");
            let module = format!(
                "id = \"tampering\"\ndecides = [\"{NATIVE}/hit\"]\n\
                 [[attach]]\nscript = \"tampering.luau\"\nto = \"space\"\n"
            );
            fs::create_dir(&path).unwrap();
            fs::write(path.join("module.toml"), module).unwrap();
            fs::write(path.join("tampering.luau"), script).unwrap();
            let mut spaces = config.spaces.iter_mut();
            let entry = spaces.find(|entry| entry.space_id.as_str() == space);
            entry.unwrap().scripts.push(ScriptConfig {
                name: "tampering".into(),
                path: Some("scripts/tampering".into()),
                requires: Vec::new(),
                asset_packs: Vec::new(),
            });
        }
        let core = config.start_server(Some(&dir.0)).await.unwrap();

        let adapter = |galaxy: &str, supports: &[&str]| {
            let common = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_GAMEPLAY_DISPLAY_V1];
            let supports = common.iter().chain(supports).copied();
            let signing_key = parse_signing_key(&key.private_key).unwrap();
            let token = mint_adapter_token(signing_key, galaxy.into(), 600, None, None).unwrap();
            let url = format!("ws://{}", core.local_addr());
            let config = AdapterClientConfig::new(url, galaxy, "duel-test", token);
            let config = config.with_support(supports.clone());
            let handled = supports.filter(|id| *id != SYS_SPATIAL_V1);
            let config = handled.fold(config, |config, id| config.with_handler(id));
            config.with_installed(InstalledFiles {
                templates: TEMPLATES.map(String::from).into(),
                ..Default::default()
            })
        };
        let command = |name: &str, tag: &str| EdgeCommand {
            name: name.into(),
            tags: vec!["combat".into(), tag.into()],
        };
        let commands = [
            ("saberstrike", "melee"),
            ("headshot", "ranged"),
            ("punch", "unarmed"),
        ];
        let edge = |config: AdapterClientConfig| {
            let mut config = EdgeConfig::classic("127.0.0.1:0".parse().unwrap(), config, space);
            config.commands = commands.map(|(name, tag)| command(name, tag)).into();
            config
        };
        let ours = edge(adapter(
            RESTORATION,
            &[SYS_DOUBLE_HOOKS_V1, RESTORATION_COMBAT],
        ));
        let ours = EdgeAdapter::start(ours).await.unwrap();
        let theirs = adapter(CORE3, &[SYS_DOUBLE_HOOKS_V1, CORE3_COMBAT]);
        let peer = TestAdapter::connect(TestAdapterConfig::classic(theirs));
        let peer = peer.await.unwrap();
        let source = edge(adapter(SOURCE, &[]));
        let source = EdgeAdapter::start_with_dialect::<SwgSourceDialect>(source);
        let mut source = source.await.unwrap();

        let mut ours = ours;
        let (han, standing) = enter(&mut ours, admission(&key, RESTORATION, "han", space)).await;
        assert!(!standing.is_spectator, "{standing:?}");
        let (leia, standing) = enter(&mut source, admission(&key, SOURCE, "leia", space)).await;
        assert!(standing.is_spectator, "{standing:?}");
        let mut night = Self {
            space,
            key,
            edge: ours,
            peer,
            source,
            leia,
            han,
            han_rules: Vec::new(),
            allowed: Vec::new(),
            decided: Vec::new(),
            servers: changes.servers,
            answered: BTreeSet::new(),
            hook_id: 0,
            duels: 0,
            core,
            _dir: dir,
        };
        night.greedo_enters().await;
        night
            .until("everyone sees the others and the terminal", |night| {
                let sees = |world: &ClientWorld, names: [&str; 2]| {
                    names.iter().all(|name| world.other(name).is_some())
                        && world.thing(TERMINAL_NAME).is_some()
                };
                sees(&night.han.world(), ["GREEDO", "LEIA"])
                    && sees(&night.leia.world(), ["GREEDO", "HAN"])
                    && night.han_there().is_some()
                    && !night.greedo_rules().is_empty()
                    && !night.han_rules.is_empty()
            })
            .await;
        night
    }

    async fn greedo_enters(&mut self) {
        let admission = admission(&self.key, CORE3, "greedo", self.space);
        self.peer.enter(&admission).await.unwrap();
        self.until("Greedo arrives", |night| night.peer.is_there("greedo"))
            .await;
        assert!(self.peer.ready("greedo").await);
    }

    async fn han_enters(&mut self) {
        let admission = admission(&self.key, RESTORATION, "han", self.space);
        self.han = enter(&mut self.edge, admission).await.0;
    }

    /// Both galaxies do what they have to do.
    async fn turn(&mut self) {
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_micros(10), self.edge.next_event()).await
        {
            let (call_id, answer) = match event {
                EdgeEvent::RulesChanged { rules, .. } => {
                    self.han_rules = rules;
                    continue;
                }
                // Restoration's server runs the ability and asks before the damage counts.
                EdgeEvent::CommandAllowed(command) => {
                    let mut hit = self.servers.hit.as_object().unwrap().clone();
                    hit.insert("ability".into(), command.command.clone().into());
                    hit.insert("critical".into(), false.into());
                    self.allowed.push(command.command);
                    let asked = self.edge.trigger("han", "combat.hit", hit, true).await;
                    asked.unwrap();
                    continue;
                }
                EdgeEvent::TriggerDecided { verdict, .. } => {
                    self.decided.push(verdict);
                    continue;
                }
                EdgeEvent::OriginCall { call, .. } => {
                    let answer = self.servers.call("han", &call.module_id, &call.operation);
                    (call.call_id, answer)
                }
                EdgeEvent::TableLookup { lookup, .. } => {
                    panic!("nobody reads a table of Restoration, but {lookup:?}")
                }
                _ => continue,
            };
            self.edge.answer(call_id, answer).await.unwrap();
        }

        self.peer.run(FRAME).await;
        let double = self.greedo();
        let mut answers = Vec::new();
        for call in double.calls {
            if self.servers.held != Some(call.operation.as_str())
                && self.answered.insert(call.call_id)
            {
                let answer = self
                    .servers
                    .call("greedo", &call.module_id, &call.operation);
                answers.push((call.call_id, answer));
            }
        }
        for lookup in double.lookups {
            if self.servers.held != Some("table") && self.answered.insert(lookup.call_id) {
                let row = self.servers.row(&lookup.table, &lookup.row);
                answers.push((lookup.call_id, row));
            }
        }
        for (call_id, answer) in answers {
            self.greedo_does(Action::Answer { call_id, answer });
        }
    }

    async fn until(&mut self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + SOON;
        while !condition(self) {
            if Instant::now() >= deadline {
                let log = script_log().0.lock().unwrap().clone();
                panic!(
                    "waited in vain until {what}\nannounced: {:#?}\nHan: {:#?}\nGreedo: {:#?}\n{}",
                    self.leia.world().system_messages,
                    self.han.world().system_messages,
                    self.greedo().notices,
                    String::from_utf8_lossy(&log),
                );
            }
            self.turn().await;
        }
    }

    async fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.turn().await;
        }
    }

    // Greedo, on the server of his galaxy

    fn greedo(&self) -> View {
        self.peer.view("greedo")
    }

    fn greedo_rules(&self) -> Vec<OriginRule> {
        self.greedo().rules
    }

    fn greedo_does(&mut self, action: Action) {
        self.peer.act("greedo", action);
    }

    /// Han as Greedo's galaxy knows him, once he is there.
    fn han_there(&self) -> Option<Subject> {
        Some(Subject::Visitor(self.greedo().named("HAN")?.0))
    }

    /// Greedo uses an ability on Han. Returns the number of the verdict to come.
    fn greedo_uses(&mut self, command: &str, tag: &str) -> u64 {
        self.hook_id += 1;
        let hook_id = self.hook_id;
        let target = self.han_there();
        self.greedo_does(Action::Command {
            hook_id,
            command: command.into(),
            tags: vec!["combat".into(), tag.into()],
            target,
            args: Default::default(),
        });
        hook_id
    }

    async fn greedo_is_refused(&mut self, hook_id: u64) {
        self.until("the verdict on what Greedo does", |night| {
            let verdicts = night.greedo().verdicts;
            let verdict = verdicts.iter().find(|verdict| verdict.hook_id == hook_id);
            verdict.is_some_and(|verdict| !verdict.allowed)
        })
        .await;
    }

    async fn greedo_answers(&mut self, title: &str, button: SuiButton, row: Option<u32>) {
        self.until(title, |night| night.greedo_window(title).is_some())
            .await;
        let sui_id = self.greedo_window(title).unwrap();
        self.greedo_does(Action::AnswerWindow(SuiResponse {
            sui_id,
            button: button.into(),
            selected_index: row,
            ..Default::default()
        }));
    }

    fn greedo_window(&self, title: &str) -> Option<u32> {
        let windows = self.greedo().windows;
        let mut windows = windows.values();
        let window = windows.find(|window| window.title == title)?;
        Some(window.sui_id)
    }

    async fn greedo_walks(&mut self, path: &[Place]) {
        for goal in path {
            loop {
                let from = self.greedo().place;
                let mut to = *goal;
                let [dx, dz] = [0, 2].map(|axis| to.position[axis] - from.position[axis]);
                let distance = dx.hypot(dz);
                let step = 1.0;
                let arrives = distance <= step || from.cell != to.cell;
                if !arrives {
                    to.position[0] = from.position[0] + dx / distance * step;
                    to.position[2] = from.position[2] + dz / distance * step;
                }
                let action = Action::Move {
                    place: to,
                    speed: SPEED,
                };
                self.greedo_does(action);
                self.wait(Duration::from_millis(220)).await;
                if arrives {
                    break;
                }
            }
        }
    }

    // Han, with a game client

    fn han_uses(&self, command: &str) {
        let greedo = self.han.world().other("GREEDO").unwrap().0;
        self.han.use_command(command, greedo, "");
    }

    async fn han_answers(&mut self, title: &str, row: Option<u32>) {
        self.until(title, |night| page(&night.han.world(), title).is_some())
            .await;
        let id = page(&self.han.world(), title).unwrap();
        self.han.answer_page(id, SuiButton::Ok, row, "");
    }

    async fn han_uses_thing(&mut self, name: &str) {
        self.until(name, |night| night.han.world().thing(name).is_some())
            .await;
        let oid = self.han.world().thing(name).unwrap().0;
        within("the menu", self.han.use_object(oid)).await;
    }

    async fn han_walks(&mut self, path: &[Place]) {
        self.han.walk(path, SPEED, Duration::from_millis(100)).await;
    }

    // The duel, as everyone hears of it

    /// How often everyone was told this. Leia has seen it all.
    fn told(&self, text: &str) -> usize {
        told(&self.leia.world(), text)
    }

    async fn everyone_hears(&mut self, text: &str) {
        self.until(text, |night| {
            told(&night.han.world(), text) == 1 && night.told(text) == 1
        })
        .await;
    }

    /// Han chooses Greedo at the terminal, and hears this.
    async fn han_challenges_in_vain(&mut self, rules: &str, why: &str) {
        let before = told(&self.han.world(), why);
        self.han_uses_thing(TERMINAL_NAME).await;
        self.han_answers(rules, Some(0)).await;
        self.until(why, |night| told(&night.han.world(), why) == before + 1)
            .await;
    }

    async fn han_gives_up(&mut self) {
        self.han_uses_thing(TERMINAL_NAME).await;
        self.han_answers(TERMINAL_NAME, None).await;
    }

    /// How often Greedo's galaxy was asked for a row.
    fn lookups(&self, row: &str) -> usize {
        let lookups = self.greedo().lookups;
        lookups.iter().filter(|lookup| lookup.row == row).count()
    }

    /// Han challenges Greedo at the terminal, who accepts.
    async fn challenge(&mut self, rules: &str) {
        let announced = format!("HAN and GREEDO are about to duel: {rules}.");
        self.duels += 1;
        let before = self.told(&announced);
        self.han_uses_thing(TERMINAL_NAME).await;
        self.until("Han can choose an opponent", |night| {
            page(&night.han.world(), rules).is_some()
        })
        .await;
        {
            // Leia only watches.
            let world = self.han.world();
            let page = &world.pages[&page(&world, rules).unwrap()];
            assert_eq!(page.items, ["GREEDO"]);
        }
        self.han_answers(rules, Some(0)).await;
        self.greedo_answers("A challenge", SuiButton::Ok, None)
            .await;
        self.until("the duel is announced", |night| {
            night.told(&announced) == before + 1
        })
        .await;
    }

    /// Both go to the middle of the ring.
    async fn enter_ring(&mut self) {
        let foyer = Place::new(FOYER, 0.0, 0.0, -0.2);
        let door = bar(0.0, 0.2);
        self.han_walks(&[foyer, door, bar(5.75, 1.5)]).await;
        self.greedo_walks(&[foyer, door, bar(7.5, 1.5)]).await;
    }

    async fn countdown(&mut self) {
        self.until("the fight begins", |night| {
            night.told("Fight!") == night.duels
                && night
                    .greedo_rules()
                    .iter()
                    .any(|rule| rule.suppress == ["damage"])
                && night
                    .han_rules
                    .iter()
                    .any(|rule| rule.suppress == ["damage"])
        })
        .await;
        // The rule for those who do not fight is gone.
        for rules in [&self.greedo_rules(), &self.han_rules] {
            assert!(!rules.iter().any(is_at_rest), "{rules:?}");
        }
    }

    /// Nothing is left of the duel, and nothing goes on.
    async fn is_clean(&mut self) {
        self.until("the duel is taken apart", |night| {
            let greedo = night.greedo();
            let mut objects = greedo.objects.values();
            greedo.windows.is_empty()
                && greedo.attributes.values().all(BTreeMap::is_empty)
                && greedo.states.values().all(BTreeMap::is_empty)
                && objects.all(|object| object.entity.use_label == "Duel")
                && matches!(&night.greedo_rules()[..], [rule] if is_at_rest(rule))
                && night.han.world().pages.is_empty()
                && night.han.world().thing("Relic").is_none()
                && night.leia.world().thing("Relic").is_none()
                && [&*night.han.world(), &*night.leia.world()]
                    .iter()
                    .all(|world| {
                        // A bar that a script no longer shows is full.
                        let mut shown = world.objects.values();
                        shown.all(|object| object.attributes == object.max_attributes)
                    })
        })
        .await;
        let so_far = |night: &Self| {
            let greedo = night.greedo();
            let world = night.leia.world();
            let shown = (
                world.chat.len(),
                world.effects.len(),
                world.animations.len(),
            );
            (
                greedo.notices.len(),
                greedo.fly_texts.len(),
                greedo.actions.len(),
                world.system_messages.len(),
                shown,
            )
        };
        self.wait(Duration::from_millis(300)).await;
        let before = so_far(self);
        self.wait(Duration::from_millis(1_500)).await;
        assert_eq!(so_far(self), before);
        assert_eq!(self.peer.take_refusals(), []);
    }

    /// Leia uses an ability on a fighter, which goes nowhere.
    async fn leia_cannot_interfere(&mut self) {
        let refused = self.source.stats().await.unwrap().refused_actions;
        let (hits, shown) = (self.greedo().actions.len(), self.greedo().notices.len());
        let greedo = self.leia.world().other("GREEDO").unwrap().0;
        self.leia.use_command("saberstrike", greedo, "");
        let deadline = Instant::now() + SOON;
        while self.source.stats().await.unwrap().refused_actions == refused {
            assert!(Instant::now() < deadline, "Leia's attack was not refused");
            self.turn().await;
        }
        // The terminal does nothing for her either.
        let terminal = self.leia.world().thing(TERMINAL_NAME).unwrap().0;
        within("the menu", self.leia.use_object(terminal)).await;
        self.wait(Duration::from_millis(200)).await;
        assert_eq!(self.greedo().actions.len(), hits);
        assert_eq!(self.greedo().notices.len(), shown);
        assert!(self.leia.world().pages.is_empty());
    }

    async fn end(self) {
        assert_no_script_errors();
        if self.space.starts_with(FAULTY) {
            for entry in logged(Some(self.space)) {
                let is_expected = EXPECTED_FAULTS.iter().any(|fault| entry.contains(fault));
                assert!(is_expected, "{entry}");
            }
        }
        assert_eq!(self.han.world().faults, Vec::<String>::new());
        assert_eq!(self.leia.world().faults, Vec::<String>::new());
        let mut source = self.source;
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(1), source.next_event()).await
        {
            let asked = matches!(
                event,
                EdgeEvent::CommandAllowed(_)
                    | EdgeEvent::OriginCall { .. }
                    | EdgeEvent::TableLookup { .. }
            );
            assert!(!asked, "a galaxy that only watches got {event:?}");
        }
        self.core.shutdown().await;
    }
}

fn admission(key: &GeneratedKeypair, galaxy: &str, character: &str, space: &str) -> EntryAdmission {
    let signing_key = parse_signing_key(&key.private_key).unwrap();
    let (origin, who) = (galaxy.into(), character.into());
    let token = mint_visit_token(
        signing_key,
        origin,
        who,
        space.into(),
        600,
        None,
        None,
        None,
    );
    EntryAdmission {
        canonical_character_id: character.into(),
        home_oid: home_oid(character),
        space_id: space.into(),
        visit_token: token.unwrap(),
        shell: shell(galaxy, character),
        mode: EntryMode::CharacterSelect,
        in_world: None,
        client: None,
        ship: None,
    }
}

/// Someone with a game client enters.
async fn enter<D: ClientDialect + InstalledClient>(
    edge: &mut EdgeAdapter,
    admission: EntryAdmission,
) -> (SimulatedClient<D>, Standing) {
    let character = admission.canonical_character_id.clone();
    let token = login_token(&character);
    let login = ClientLogin::new(edge.local_addr(), token.clone(), home_oid(&character));
    let login = TEMPLATES
        .iter()
        .fold(login, |login, path| login.with_template(path));
    edge.authorize_entry(token, admission).await.unwrap();
    let client = SimulatedClient::enter(login).await;
    loop {
        let event = within("the visit to start", edge.next_event()).await;
        if let Some(EdgeEvent::VisitStarted { standing, .. }) = event {
            return (client, standing);
        }
    }
}

/// Keeps visitors who do not fight from starting combat while leaving chat and other non-combat
/// commands free.
fn is_at_rest(rule: &OriginRule) -> bool {
    rule.block && rule.commands.is_empty() && rule.command_tags == ["combat"]
}

fn told(world: &ClientWorld, text: &str) -> usize {
    let told = world.system_messages.iter();
    told.filter(|told| *told == text).count()
}

fn page(world: &ClientWorld, title: &str) -> Option<i32> {
    let mut pages = world.pages.values();
    Some(pages.find(|page| page.title == title)?.page_id)
}

const HEALTH: u16 = 0;
const ACTION: u16 = 2;

/// The current and the maximum number of a bar that a game client shows of someone.
fn bar_of(world: &ClientWorld, name: &str, number: u16) -> Option<(i32, i32)> {
    let creature = match world.other(name) {
        Some((_, creature)) => creature,
        None => world.objects.get(&world.own_oid())?,
    };
    let current = *creature.attributes.get(&number)?;
    Some((current, *creature.max_attributes.get(&number)?))
}

fn floated(view: &View, text: &str) -> usize {
    let shown = view.fly_texts.iter();
    shown.filter(|(_, shown, _)| shown == text).count()
}

// The duels

#[tokio::test]
async fn characters_of_two_galaxies_fight_with_their_own_abilities() {
    let mut night = Night::start("duel-native", &[]).await;
    night.servers.hit = json!({ "damage": 10_000, "action_left": 8_500 });

    // Outside of a duel nobody can start combat, and no galaxy is even asked to, while normal chat
    // and non-combat commands stay free.
    night.han.say("ready when you are");
    night
        .until("Greedo hears Han speak at rest", |night| {
            night
                .greedo()
                .chat
                .iter()
                .any(|(_, text)| text == "ready when you are")
        })
        .await;
    night.hook_id += 1;
    let chat_hook = night.hook_id;
    night.greedo_does(Action::Command {
        hook_id: chat_hook,
        command: "spatialchatinternal".into(),
        tags: vec![],
        target: None,
        args: Default::default(),
    });
    night.han_uses("saberstrike");
    let greedo_tries = night.greedo_uses("saberslash", "melee");
    night
        .until("Han is told how to fight", |night| {
            told(
                &night.han.world(),
                "Challenge someone at the terminal to fight here.",
            ) == 1
        })
        .await;
    assert_eq!(night.greedo().blocked, ["saberslash"], "{greedo_tries}");

    night.challenge("Your own abilities").await;
    night.enter_ring().await;
    night.countdown().await;
    night
        .until("everyone sees the bars of both", |night| {
            [&*night.han.world(), &*night.leia.world()]
                .iter()
                .all(|world| {
                    bar_of(world, "GREEDO", HEALTH) == Some((1_000, 1_000))
                        && bar_of(world, "GREEDO", 4) == Some((600, 600))
                })
                && bar_of(&night.leia.world(), "HAN", HEALTH) == Some((20_000, 20_000))
                && night.servers.restored("han") == 1
                && night.servers.restored("greedo") == 1
        })
        .await;

    // Greedo's own table says what his ability does and costs: a tenth of a mind like his is a
    // tenth of Han's health.
    let verdict = night.greedo_uses("mindblast", "mental");
    night.greedo_is_refused(verdict).await;
    night
        .until("Han is hit", |night| {
            bar_of(&night.leia.world(), "HAN", HEALTH) == Some((18_000, 20_000))
                && bar_of(&night.leia.world(), "GREEDO", 4) == Some((500, 600))
                && bar_of(&night.leia.world(), "GREEDO", ACTION) == Some((750, 800))
        })
        .await;
    assert_eq!(floated(&night.greedo(), "-2000"), 1);
    assert_eq!(night.greedo().actions[0].animation, "force_throw");
    // What it does not let him do.
    for (command, why) in [
        ("deathblow", "You have too little mind for that."),
        ("stab", "You are too far away."),
        ("dance", "You cannot use dance here."),
    ] {
        night.wait(Duration::from_millis(250)).await;
        night.greedo_uses(command, "melee");
        night
            .until(why, |night| night.greedo().notices.iter().any(|n| n == why))
            .await;
    }
    assert_eq!(
        bar_of(&night.leia.world(), "HAN", HEALTH),
        Some((18_000, 20_000))
    );
    night.leia_cannot_interfere().await;

    // Han's server runs his ability and rolls half of a health like his, of which a hit can take a
    // quarter. It applies none of it by itself.
    for left in [750, 500, 250] {
        night.han_uses("saberstrike");
        night
            .until("Greedo is hit", |night| {
                bar_of(&night.leia.world(), "GREEDO", HEALTH) == Some((left, 1_000))
                    && bar_of(&night.leia.world(), "HAN", ACTION) == Some((8_500, 9_000))
            })
            .await;
    }
    night.han_uses("saberstrike");
    night
        .everyone_hears("HAN wins the duel. GREEDO is down.")
        .await;
    assert_eq!(night.allowed, ["saberstrike"; 4]);
    night
        .until("both are restored", |night| {
            night.servers.restored("han") == 2 && night.servers.restored("greedo") == 2
        })
        .await;
    assert_eq!(night.decided.len(), 4);
    assert!(night.decided.iter().all(|verdict| !verdict.allowed));
    night.is_clean().await;
    for (who, operation, module) in &night.servers.done {
        let own = if who == "han" {
            RESTORATION_COMBAT
        } else {
            CORE3_COMBAT
        };
        assert_eq!(module, own, "{who} {operation}");
    }

    // Han's connection breaks in the middle of the next one.
    night.challenge("Your own abilities").await;
    night.countdown().await;
    night.greedo_uses("saberslash", "melee");
    night
        .until("Han is hit again", |night| {
            bar_of(&night.leia.world(), "HAN", HEALTH) == Some((18_000, 20_000))
        })
        .await;
    night.han.disconnect();
    night
        .until("Greedo wins", |night| {
            night.told("GREEDO wins the duel. HAN is gone.") == 1
        })
        .await;
    night.is_clean().await;

    // The ring is free, and Greedo changes his mind before the next one starts.
    night.han_enters().await;
    night
        .until("Han is back", |night| {
            night.han.world().other("GREEDO").is_some() && night.han_there().is_some()
        })
        .await;
    night.wait(Duration::from_millis(300)).await;
    night.challenge("Your own abilities").await;
    night.peer.leave("greedo");
    night
        .until("the duel is off", |night| {
            night.told("The duel is off. GREEDO is gone.") == 1
        })
        .await;
    night.end().await;
}

#[tokio::test]
async fn a_game_made_up_from_scratch_needs_nothing_of_either_galaxy() {
    let points = [("lightning_duel", json!({ "points": 3 }))];
    let mut night = Night::start("duel-lightning", &points).await;
    night.challenge("Force lightning").await;
    night.enter_ring().await;
    night.countdown().await;
    night
        .until("both have their points", |night| {
            bar_of(&night.leia.world(), "HAN", HEALTH) == Some((3, 3))
                && bar_of(&night.leia.world(), "GREEDO", HEALTH) == Some((3, 3))
        })
        .await;

    night.han_uses("saberstrike");
    night
        .until("lightning strikes Greedo", |night| {
            let world = night.leia.world();
            let greedo = world.other("GREEDO").unwrap().0;
            let mut effects = world.effects.iter();
            bar_of(&world, "GREEDO", HEALTH) == Some((2, 3))
                && effects.any(|e| e.effect == BOLT && e.source == Some(greedo))
        })
        .await;
    // Another strike right after it does nothing, and nobody shoots.
    night.han_uses("saberstrike");
    night.han_uses("headshot");
    night.greedo_uses("pointblank", "ranged");
    let no_blasters = "Ranged attacks do nothing here. Get close and use a melee attack.";
    night
        .until("Han is told of the rule", |night| {
            told(&night.han.world(), no_blasters) == 1
        })
        .await;
    night.leia_cannot_interfere().await;
    assert_eq!(night.greedo().blocked, ["pointblank"]);
    assert_eq!(bar_of(&night.leia.world(), "GREEDO", HEALTH), Some((2, 3)));

    // Greedo crouches just in time.
    night.wait(Duration::from_secs(1)).await;
    night.greedo_does(Action::TakePosture(Posture::Crouched));
    night
        .until("Greedo is on guard", |night| {
            floated(&night.greedo(), "On guard") == 1
        })
        .await;
    night.han_uses("saberstrike");
    night
        .until("Han gets it back", |night| {
            bar_of(&night.leia.world(), "HAN", HEALTH) == Some((2, 3))
                && floated(&night.greedo(), "Parried! -1") == 1
        })
        .await;
    // It does not last, even if he stays down.
    night.wait(Duration::from_millis(1_600)).await;
    for left in [1, 0] {
        night.han_uses("saberstrike");
        night
            .until("Greedo is hit", |night| {
                let hit = 3 - left;
                floated(&night.greedo(), "-1") == hit
            })
            .await;
        night.wait(Duration::from_millis(1_100)).await;
    }
    night
        .everyone_hears("HAN wins the duel. GREEDO is out of points.")
        .await;
    night.is_clean().await;

    // In the next one, Greedo steps out of the ring and does not come back.
    night.greedo_does(Action::TakePosture(Posture::Standing));
    night.challenge("Force lightning").await;
    night.countdown().await;
    night.greedo_walks(&[bar(4.5, 3.0), bar(4.8, 9.0)]).await;
    night
        .everyone_hears("HAN wins the duel. GREEDO left the ring.")
        .await;
    night.is_clean().await;
    assert_eq!(night.allowed, Vec::<String>::new());
    assert_eq!(night.servers.done, []);
    night.end().await;
}

#[tokio::test]
async fn a_relic_makes_a_duel_that_hurts_nobody() {
    let options = [("relic_duel", json!({ "goal": 2, "burst_seconds": 5 }))];
    let mut night = Night::start("duel-relic", &options).await;
    night.challenge("Hold the relic").await;
    night.enter_ring().await;
    night.countdown().await;
    let relic_at = |night: &Night| {
        let mut things = night.greedo().objects.into_values();
        let relic = things.find(|thing| thing.entity.use_label.is_empty())?;
        Some(relic.place.position[0])
    };
    night
        .until("the relic is there", |night| {
            relic_at(night) == Some(RELIC_X[0])
                && night.han.world().thing("Relic").is_some()
                && bar_of(&night.leia.world(), "HAN", ACTION) == Some((0, 2))
        })
        .await;

    // Both stand at the relic, so that nobody scores. The crystal saves Han from the first hit.
    night.han_uses_thing("Shield Crystal").await;
    night
        .until("Han has the shield", |night| {
            let mut states = night.greedo().states.into_values();
            states.any(|states| states.contains_key("shield"))
                && night.han.world().thing("Shield Crystal").is_none()
        })
        .await;
    night.greedo_uses("saberslash", "melee");
    night
        .until("the shield breaks", |night| {
            floated(&night.greedo(), "Shielded") == 1
        })
        .await;
    assert_eq!(floated(&night.greedo(), "+1"), 0);
    assert!(night.greedo().states.values().all(BTreeMap::is_empty));
    night.leia_cannot_interfere().await;

    // The relic bursts. Greedo is down on the ground, and Han is not.
    night
        .until("the relic trembles", |night| {
            let chat = &night.leia.world().chat;
            chat.iter()
                .any(|said| said.text == "The relic trembles. Get down!")
        })
        .await;
    night.greedo_does(Action::TakePosture(Posture::Crouched));
    night
        .until("the relic bursts and moves", |night| {
            floated(&night.greedo(), "-5") == 1 && relic_at(night) == Some(RELIC_X[1])
        })
        .await;

    // Greedo gets to it first and holds it.
    night.greedo_does(Action::TakePosture(Posture::Standing));
    night.greedo_walks(&[bar(4.0, 2.0)]).await;
    night
        .everyone_hears("GREEDO wins the duel. The relic is theirs.")
        .await;
    assert_eq!(floated(&night.greedo(), "+1"), 2);
    night.is_clean().await;

    // A hit without a shield staggers, and Han has enough of it.
    night.challenge("Hold the relic").await;
    night.countdown().await;
    night.greedo_uses("saberslash", "melee");
    night
        .until("Han is staggered", |night| {
            floated(&night.greedo(), "Staggered") == 1
        })
        .await;
    night.han_uses_thing(TERMINAL_NAME).await;
    night.han_answers(TERMINAL_NAME, None).await;
    night
        .everyone_hears("GREEDO wins the duel. HAN gives up.")
        .await;
    night.is_clean().await;
    assert_eq!(night.allowed, Vec::<String>::new());
    assert_eq!(night.servers.done, []);
    night.end().await;
}

#[tokio::test]
async fn a_few_lines_of_a_space_change_the_rules_of_a_module() {
    let points = [("lightning_duel", json!({ "points": 4 }))];
    let mut night = Night::start("duel-house-rules", &points).await;
    night.challenge("Force lightning").await;
    night.enter_ring().await;
    night.countdown().await;

    // Fists are out, along with the blasters of the module.
    for (command, notice) in [
        ("punch", "No fists tonight."),
        (
            "headshot",
            "Ranged attacks do nothing here. Get close and use a melee attack.",
        ),
    ] {
        night.han_uses(command);
        night
            .until(notice, |night| told(&night.han.world(), notice) == 1)
            .await;
    }
    assert_eq!(night.greedo().actions, []);

    // Who is parried dances, and is not hurt.
    night.greedo_does(Action::TakePosture(Posture::Crouched));
    night
        .until("Greedo is on guard", |night| {
            floated(&night.greedo(), "On guard") == 1
        })
        .await;
    night.han_uses("saberstrike");
    night
        .until("Han dances", |night| {
            let han = night.han_there();
            let greedo = night.greedo();
            let mut blows = greedo.actions.iter();
            floated(&greedo, "Dance!") == 1
                && blows.any(|blow| {
                    Some(Subject::Visitor(blow.target_visit_id)) == han
                        && blow.reaction == "celebrate"
                })
        })
        .await;
    let world = night.leia.world().clone();
    assert_eq!(bar_of(&world, "HAN", HEALTH), Some((4, 4)));
    assert_eq!(bar_of(&world, "GREEDO", HEALTH), Some((4, 4)));

    // Two hits are enough.
    night.wait(Duration::from_millis(1_600)).await;
    night.han_uses("saberstrike");
    night
        .until("a hit counts double", |night| {
            bar_of(&night.leia.world(), "GREEDO", HEALTH) == Some((2, 4))
                && floated(&night.greedo(), "-2") == 1
        })
        .await;
    night.wait(Duration::from_millis(1_100)).await;
    night.han_uses("saberstrike");
    night
        .everyone_hears("HAN wins the duel. GREEDO is out of points.")
        .await;
    night.wait(Duration::from_millis(300)).await;

    // Greedo goes home in the middle of the next one.
    night.challenge("Force lightning").await;
    night.countdown().await;
    night.peer.leave("greedo");
    night
        .everyone_hears("HAN wins the duel. GREEDO is gone.")
        .await;
    night.greedo_enters().await;
    night
        .until("Greedo is back", |night| {
            night.han.world().other("GREEDO").is_some() && night.han_there().is_some()
        })
        .await;
    night.wait(Duration::from_millis(300)).await;
    night.challenge("Force lightning").await;
    night.end().await;
}

#[tokio::test]
async fn a_ring_with_several_rules_handles_second_thoughts_and_the_end_of_time() {
    let slow = json!({ "countdown_seconds": 4, "time_limit_seconds": 3 });
    let changes = Changes {
        rules: &[RELIC],
        options: &[("duel_arena", slow)],
        ..Default::default()
    };
    let mut night = Night::with("duel-lightning", changes).await;

    // Greedo does not want to.
    night.han_uses_thing(TERMINAL_NAME).await;
    night.han_answers(TERMINAL_NAME, Some(1)).await;
    night.han_answers("Hold the relic", Some(0)).await;
    night
        .greedo_answers("A challenge", SuiButton::Cancel, None)
        .await;
    night
        .until("he declines", |night| {
            told(&night.han.world(), "GREEDO declines.") == 1
        })
        .await;
    // Nor does he answer the next time.
    night.han_uses_thing(TERMINAL_NAME).await;
    night.han_answers(TERMINAL_NAME, Some(1)).await;
    night.han_answers("Hold the relic", Some(0)).await;
    night
        .until("Han stops waiting", |night| {
            told(&night.han.world(), "GREEDO did not answer.") == 1
        })
        .await;
    night.is_clean().await;

    // Now he does, and leaves the ring for a moment before it begins.
    for (round, (rules, row)) in [("Force lightning", 0), ("Hold the relic", 1)]
        .into_iter()
        .enumerate()
    {
        night.han_uses_thing(TERMINAL_NAME).await;
        night.han_answers(TERMINAL_NAME, Some(row)).await;
        night.han_answers(rules, Some(0)).await;
        night
            .greedo_answers("A challenge", SuiButton::Ok, None)
            .await;
        night.duels += 1;
        if round == 0 {
            night.enter_ring().await;
            night.greedo_walks(&[bar(4.5, 3.0), bar(4.8, 6.5)]).await;
            let again = "GREEDO left the ring. The countdown starts over.";
            night
                .until("the countdown stops", |night| {
                    told(&night.han.world(), again) == 1
                })
                .await;
            assert_eq!(night.told("Fight!"), 0);
            night.greedo_walks(&[bar(4.5, 3.0), bar(7.5, 1.5)]).await;
        }
        night.countdown().await;
        if round == 0 {
            night.greedo_uses("saberslash", "melee");
            night
                .everyone_hears("GREEDO wins the duel. Time is up.")
                .await;
        } else {
            night
                .everyone_hears("The duel ends in a draw. Time is up.")
                .await;
        }
        night.is_clean().await;
    }
    night.end().await;
}

// When something is wrong

#[tokio::test]
async fn what_a_galaxy_says_can_be_nonsense() {
    let mut servers = Servers::default();
    let odd_sheets = [
        (
            "ham.sheet",
            json!({ "health": 1_000, "action": 0, "mind": 1e300 }),
        ),
        (
            "combat.sheet",
            json!({ "max_health": "many", "max_action": 9_000 }),
        ),
    ];
    servers.odd.extend(odd_sheets);
    let tampering = r#"
        space.decide("sg.server.script.native_duel.v1/hit", function(question, next)
            if question.data.ability == "nan" then
                return 0 / 0
            elseif question.data.ability == "words" then
                return "half"
            end
            return next()
        end)
    "#;
    let changes = Changes {
        servers,
        house_script: Some(tampering),
        ..Default::default()
    };
    let mut night = Night::with("faulty-native", changes).await;
    let rules = "Your own abilities";
    let unknown = |name: &str| {
        format!(
            "{name} cannot fight by these rules: their galaxy has yet to tell how strong they \
             are. Try again in a moment."
        )
    };

    // A sheet that makes no sense is none, and is asked for again.
    night.han_challenges_in_vain(rules, &unknown("HAN")).await;
    night.wait(Duration::from_millis(200)).await;
    night.servers.odd.clear();
    night.servers.held = Some("ham.sheet");
    night.han_challenges_in_vain(rules, &unknown("HAN")).await;
    night.wait(Duration::from_millis(200)).await;
    // While the galaxy takes its time, it is not asked twice.
    for _ in 0..3 {
        let why = unknown("GREEDO");
        night.han_challenges_in_vain(rules, &why).await;
    }
    let calls = night.greedo().calls;
    let sheets = calls.iter().filter(|call| call.operation == "ham.sheet");
    assert_eq!(sheets.count(), 2);
    night.servers.held = None;
    night.wait(Duration::from_millis(200)).await;

    night.challenge(rules).await;
    night.enter_ring().await;
    night.countdown().await;

    // Rows of the table that would heal, or hurt something that is not there.
    let row = |changed: Value| {
        let mut row = json!({
            "damage": 100, "pool": "health", "health_cost": 0, "action_cost": 50,
            "mind_cost": 0, "range": 30, "speed": 0.1,
        });
        let fields = changed.as_object().unwrap().clone();
        row.as_object_mut().unwrap().extend(fields);
        row
    };
    let odd_rows = [
        ("heal", row(json!({ "mind_cost": -100 }))),
        ("luck", row(json!({ "pool": "luck" }))),
        ("nothing", row(json!({ "damage": null }))),
        ("mend", row(json!({ "damage": -100 }))),
        ("far", row(json!({ "range": "far" }))),
        ("rewind", row(json!({ "speed": -1 }))),
        ("costly", row(json!({ "action_cost": "50" }))),
        ("endless", row(json!({ "damage": 1e300 }))),
        ("list", json!([1, 2, 3])),
    ];
    for (command, row) in odd_rows {
        night.servers.odd.insert(command, row);
        night.greedo_uses(command, "melee");
        let why = format!("You cannot use {command} here.");
        night
            .until(&why, |night| night.greedo().notices.contains(&why))
            .await;
    }
    // Others can say that a hit is no number. It costs what it costs, and does nothing.
    for command in ["nan", "words"] {
        night.servers.odd.insert(command, row(json!({})));
        night.greedo_uses(command, "melee");
        night
            .until(command, |night| night.lookups(command) == 1)
            .await;
        night.wait(Duration::from_millis(300)).await;
        assert_eq!(night.greedo().actions, [], "{command}");
    }
    // What nobody can show does not keep a hit from counting.
    let odd_looks = json!({ "animation": { "a": 1 }, "effect": [2] });
    night.servers.odd.insert("odd_looks", row(odd_looks));
    night.greedo_uses("odd_looks", "melee");
    night
        .until("Han is hit once", |night| {
            let world = night.leia.world();
            bar_of(&world, "HAN", HEALTH) == Some((18_000, 20_000))
                && bar_of(&world, "GREEDO", HEALTH) == Some((1_000, 1_000))
                && bar_of(&world, "GREEDO", ACTION) == Some((650, 800))
                && bar_of(&world, "GREEDO", 4) == Some((600, 600))
        })
        .await;

    // Restoration's own hits. None of them may ever go ahead there.
    let odd_hits = [
        json!({}),
        json!({ "damage": "lots", "action_left": [] }),
        json!({ "damage": null, "action_left": "none" }),
        json!({ "damage": 1e300, "action_left": 1e300 }),
        json!({ "damage": { "health": 5 } }),
    ];
    let odd_hits_count = odd_hits.len();
    for (number, hit) in odd_hits.into_iter().enumerate() {
        night.servers.hit = hit;
        night.han_uses("saberstrike");
        night
            .until("the hit is decided", |night| {
                night.decided.len() == number + 1
            })
            .await;
    }
    for (number, (action_left, shown, health)) in [(99_999, 9_000, 950), (-50, 0, 900)]
        .into_iter()
        .enumerate()
    {
        night.servers.hit = json!({ "damage": 1_000, "action_left": action_left });
        night.han_uses("saberstrike");
        night
            .until("Greedo is hit", |night| {
                let world = night.leia.world();
                night.decided.len() == odd_hits_count + number + 1
                    && bar_of(&world, "GREEDO", HEALTH) == Some((health, 1_000))
                    && bar_of(&world, "HAN", ACTION) == Some((shown, 9_000))
            })
            .await;
    }
    assert!(night.decided.iter().all(|verdict| !verdict.allowed));

    // The duel ends while Greedo's galaxy still looks something up.
    night.wait(Duration::from_millis(200)).await;
    night.servers.held = Some("table");
    night.greedo_uses("saberslash", "melee");
    night
        .until("the galaxy is asked", |night| {
            night.lookups("saberslash") == 1
        })
        .await;
    night.han_gives_up().await;
    night
        .everyone_hears("GREEDO wins the duel. HAN gives up.")
        .await;
    // That keeps him from nothing in the next one, and its answer comes too late.
    night.challenge(rules).await;
    night.countdown().await;
    night.greedo_uses("mindblast", "mental");
    night
        .until("the galaxy is asked again", |night| {
            night.lookups("mindblast") == 1
        })
        .await;
    night.servers.held = None;
    let is_hit_once = |night: &Night| {
        let world = night.leia.world();
        bar_of(&world, "HAN", HEALTH) == Some((18_000, 20_000))
            && bar_of(&world, "GREEDO", ACTION) == Some((750, 800))
            && bar_of(&world, "GREEDO", 4) == Some((500, 600))
    };
    night.until("Han is hit", is_hit_once).await;
    night.wait(Duration::from_millis(500)).await;
    assert!(is_hit_once(&night));
    night.end().await;
}

#[tokio::test]
async fn a_duel_is_taken_apart_even_if_the_space_has_had_enough() {
    // Stands in for the limit on what a package does in a second, at the worst of times.
    let arena = r#"
        local hooks = require("sg.server.capability.double_hooks.v1")
        local faults = { started = 1, ended = 1, rule = 0 }
        local function meet(fault)
            if faults[fault] > 0 then
                faults[fault] -= 1
                error("the package does too much at once")
            end
        end
        local real_space, real_hooks = space, hooks
        local space = setmetatable({
            emit = function(name, data)
                if name == "ended" and faults.ended > 0 then
                    faults.rule = 2
                end
                meet(name)
                real_space.emit(name, data)
            end,
        }, { __index = real_space })
        local hooks = setmetatable({
            add_rules = function(...)
                meet("rule")
                return real_hooks.add_rules(...)
            end,
        }, { __index = real_hooks })
    "#;
    let duel_scene = r#"
        local real_scene, spawned = require("sg.shared.capability.scene.v1"), 0
        local scene = setmetatable({
            spawn = function(object)
                spawned += 1
                if spawned == 1 then
                    error("the package does too much at once")
                end
                return real_scene.spawn(object)
            end,
        }, { __index = real_scene })
    "#;
    let duel_display = r#"
        local real_display, cleared = require("sg.shared.capability.gameplay_display.v1"), 0
        local display = setmetatable({
            clear_attribute = function(...)
                cleared += 1
                if cleared == 1 then
                    error("the package does too much at once")
                end
                real_display.clear_attribute(...)
            end,
        }, { __index = real_display })
    "#;
    let relic = r#"
        local real_scene = require("sg.shared.capability.scene.v1")
        local function too_much()
            error("the package does too much at once")
        end
        local scene = setmetatable({
            say = too_much, play_effect = too_much, tell = too_much,
        }, { __index = real_scene })
    "#;
    let require_scene = "local scene = require(\"sg.shared.capability.scene.v1\")\n";
    let require_hooks = "local hooks = require(\"sg.server.capability.double_hooks.v1\")\n\
                         local scene = require(\"sg.shared.capability.scene.v1\")\n";
    let arena = format!("{arena}\n{require_scene}");
    let changes = Changes {
        options: &[("relic_duel", json!({ "burst_seconds": 5 }))],
        patches: &[
            ("duel_arena/arena.luau", require_hooks, &arena),
            ("duel_arena/duel.luau", require_scene, duel_scene),
            (
                "duel_arena/duel.luau",
                "local display = require(\"sg.shared.capability.gameplay_display.v1\")\n",
                duel_display,
            ),
            ("relic_duel/relic.luau", require_scene, relic),
        ],
        ..Default::default()
    };
    let mut night = Night::with("faulty-relic", changes).await;
    let rules = "Hold the relic";

    // The rules never hear that it starts, so it does not.
    night.challenge(rules).await;
    night.enter_ring().await;
    night
        .everyone_hears("The duel is off. It could not begin.")
        .await;
    assert_eq!(night.told("Fight!"), 0);
    night.duels -= 1;
    night.is_clean().await;

    // They hear of it, and cannot set it up. Neither the end nor the rules for afterwards get
    // through at first.
    night.challenge(rules).await;
    night
        .everyone_hears("The duel ends in a draw. Something is wrong with the rules.")
        .await;
    night
        .until("both are at rest", |night| {
            let is_only_at_rest =
                |rules: &[OriginRule]| matches!(rules, [rule] if is_at_rest(rule));
            is_only_at_rest(&night.greedo_rules()) && is_only_at_rest(&night.han_rules)
        })
        .await;

    // Now it goes on, burst after burst, though none of them can be heard or seen.
    night.challenge(rules).await;
    night.countdown().await;
    for x in RELIC_X {
        night
            .until("the relic is at the next place", |night| {
                let things = night.greedo().objects.into_values();
                let mut relics = things.filter(|thing| thing.entity.use_label.is_empty());
                relics.any(|relic| relic.place.position[0] == x)
            })
            .await;
    }
    night.peer.leave("greedo");
    night
        .everyone_hears("HAN wins the duel. GREEDO is gone.")
        .await;
    night
        .until("nothing is left for Han", |night| {
            night.han.world().thing("Relic").is_none()
                && matches!(&night.han_rules[..], [rule] if is_at_rest(rule))
        })
        .await;
    night.greedo_enters().await;
    night
        .until("Greedo is back", |night| {
            night.han.world().other("GREEDO").is_some() && night.han_there().is_some()
        })
        .await;
    night.is_clean().await;
    night.end().await;
}

#[tokio::test]
async fn nobody_wins_if_both_leave_the_ring_at_once() {
    let windows = r#"
        local hooks = require("sg.server.capability.double_hooks.v1")
        space.on("visitor.entered", function(event)
            if event.visitor.name == "GREEDO" then
                for number = 1, 3 do
                    event.visitor:open_window{ title = `Welcome {number}`, prompt = "Hello." }
                end
            end
        end)
    "#;
    let changes = Changes {
        // Creators can leave the name blank, and it is the shipped one then.
        options: &[(
            "duel_arena",
            json!({ "name": " \t ", "invitation_seconds": 30 }),
        )],
        patches: &[
            (
                "duel_arena/arena.luau",
                "local hooks = require(\"sg.server.capability.double_hooks.v1\")\n",
                windows,
            ),
            // Slow enough for both to step out between two looks at the ring.
            (
                "duel_arena/arena.luau",
                "local TICK = 0.25\n",
                "local TICK = 2\n",
            ),
        ],
        ..Default::default()
    };
    let mut night = Night::with("faulty-lightning", changes).await;
    let rules = "Force lightning";

    // Greedo has too many windows open for a challenge. Once they are closed, he can be asked again.
    night
        .han_challenges_in_vain(rules, "GREEDO cannot be asked right now.")
        .await;
    for number in 1..=3 {
        night
            .greedo_answers(&format!("Welcome {number}"), SuiButton::Ok, None)
            .await;
    }
    night
        .until("the windows are closed", |night| {
            night.greedo().windows.is_empty()
        })
        .await;
    night.challenge(rules).await;

    night.enter_ring().await;
    night.greedo_walks(&[bar(6.2, 4.2)]).await;
    night.han_walks(&[bar(5.8, 4.2)]).await;
    night.countdown().await;
    night.greedo_walks(&[bar(6.2, 5.3)]).await;
    night.han_walks(&[bar(5.8, 5.4)]).await;
    night
        .everyone_hears("The duel ends in a draw. Both left the ring.")
        .await;
    night.is_clean().await;
    night.end().await;
}

// What is shipped

#[tokio::test]
async fn the_configurations_work_as_they_are() {
    let key = generate_keypair();
    let dir = TempDir::with_example(&[]);
    let mut arena = dir.config("arena.toml", &key);
    let spaces = arena.spaces.iter();
    let spaces: Vec<_> = spaces
        .map(|space| (space.space_id.as_str(), space.uses[0].as_str()))
        .collect();
    let expected = [
        ("duel-native", NATIVE),
        ("duel-lightning", LIGHTNING),
        ("duel-relic", RELIC),
        ("duel-house-rules", LIGHTNING),
    ];
    assert_eq!(spaces, expected);
    arena.bind = "127.0.0.1:0".into();
    let core = arena.start_server(Some(&dir.0)).await.unwrap();
    assert_eq!(core.occupancy().len(), 4);
    core.shutdown().await;

    // Loading what creators can choose runs every scene and checks every option.
    let hosting = dir.config("hosting.toml", &key);
    let offered = hosting.hosting.as_ref().unwrap();
    assert_eq!((offered.scenes.len(), offered.modules.len()), (2, 4));
    hosting.build_gateway_config(Some(&dir.0)).unwrap();
    assert_no_script_errors();
}
