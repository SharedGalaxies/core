//! The layers of ADR-0013 end to end: combat that Shared Spaces make up, first-party modules bound to
//! the live tables of their galaxies, community modules that bring them together, and who enters as
//! what. One galaxy has an Edge adapter with game clients, and the other speaks for itself.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use serde_json::{json, Value};
use sg_adapter_common::content_catalog::classic_base_catalog;
use sg_adapter_restoration::edge::{
    AllowedCommand, EdgeAdapter, EdgeCommand, EdgeConfig, EdgeEvent,
};
use sg_adapter_restoration::hooks::{Answer, Verdict};
use sg_adapter_restoration::link::{EntryAdmission, Standing};
use sg_adapter_restoration::test_adapter::{Action, Subject, TestAdapter, View};
use sg_adapter_restoration::test_client::{ClientLogin, ClientWorld, RestorationTestClient};
use sg_gateway::GatewayServer;
use sg_modules::{
    resolve, ModuleLibrary, Needs, SpaceDefinition, SpaceRequirements, SpaceScript,
    ASSETS_CLASSIC_BASE_V1, SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1,
};
use sg_proto::{AssetPackClaim, ClientSupport, CommandIntent, HookFrame};
use sg_script::{Limits, Package, Program};
use sg_space::{PackContents, SpaceConfig, SpacePolicy};
use support::peer::{start_with, FRAME};
use support::scripted::{Hooks, ScriptedCore};
use support::*;

const NEIGHBOR: &str = "neighbor-galaxy";
const RESTORATION_MODULE: &str = "restoration.server.script.mechanics.v1";
const NEIGHBOR_MODULE: &str = "neighbor-galaxy.server.script.mechanics.v1";
const BRIDGE: &str = "community.smith.server.script.bridge.v1";
/// Another Shared Space that the Edge adapter leads to.
const LOUNGE: &str = "lounge";
const LIGHTNING: &str = "clienteffect/pl_force_lightning.cef";

// What a Shared Space is made of

#[derive(Default)]
struct Night<'a> {
    modules: Vec<Arc<Package>>,
    /// The script of the space itself.
    script: Option<Arc<Package>>,
    uses: &'a [&'a str],
    uses_optional: &'a [&'a str],
    spectators: Option<&'a [&'a str]>,
    decisions: &'a [(&'a str, &'a [&'a str])],
    limits: Limits,
    /// The version of the classic base pack that has what is shown, if not every one does.
    version: Option<String>,
}

impl Night<'_> {
    fn requirements(&self) -> SpaceRequirements {
        let mut library = ModuleLibrary::default();
        for module in &self.modules {
            let (id, needs) = (module.id().into(), module.needs().clone());
            let added = match module.is_origin_bound() {
                true => library.add_module(id, needs),
                false => library.add_portable_module(id, needs),
            };
            added.unwrap();
        }
        let ids = |ids: &[&str]| ids.iter().map(|id| (*id).into()).collect();
        let scripts = self.script.iter().map(|script| SpaceScript {
            name: script.id().into(),
            needs: script.needs().clone(),
        });
        let definition = SpaceDefinition {
            scene: Needs::new([""; 0], [ASSETS_CLASSIC_BASE_V1]),
            uses: ids(self.uses),
            uses_optional: ids(self.uses_optional),
            scripts: scripts.collect(),
            spectators: self.spectators.map(ids),
        };
        resolve(&definition, &library).unwrap().requirements
    }

    async fn host(self) -> GatewayServer {
        let cantina = SpaceConfig {
            requirements: self.requirements(),
            ..cantina_space(CANTINA, &[], &[], &[])
        };
        let decisions = self.decisions.iter().map(|(question, order)| {
            let order = order.iter().map(|id| id.to_string()).collect();
            (question.to_string(), order)
        });
        let packages = self.modules.into_iter().chain(self.script);
        let program = Program::new(packages, &decisions.collect()).unwrap();
        let contents = PackContents {
            hashes: self.version.into_iter().collect(),
            ..classic_contents()
        };
        let policy = SpacePolicy::default();
        host_scripted_with(contents, [(cantina, program)], policy, self.limits).await
    }
}

fn module(id: &str, manifest: &str, files: &[(&str, &str)]) -> Arc<Package> {
    let manifest = format!("id = '{id}'\n{manifest}");
    let manifest = [("module.toml", manifest.as_str())];
    package(&[&manifest[..], files].concat())
}

const AT_THE_SPACE: &str = "attach = [{ script = 'main.luau', to = 'space' }]";

// The two galaxies

/// The game server of a galaxy, as far as its tables and what doubles do are concerned.
#[derive(Default)]
struct Server {
    /// Rows by table and name.
    tables: BTreeMap<(&'static str, &'static str), Value>,
    /// What doubles were made to do: the character, the operation, its arguments and the module.
    done: Vec<(String, String, Value, String)>,
    /// Leaves calls and lookups unanswered.
    is_silent: bool,
}

impl Server {
    fn call(&mut self, character: &str, module: &str, operation: &str, args: Value) -> Answer {
        self.done.push((
            character.into(),
            operation.into(),
            args.clone(),
            module.into(),
        ));
        match operation {
            "command.enqueue" => Ok(json!({ "queued": args["command"] })),
            "attribute.set" => Ok(Value::Null),
            _ => Err(format!("there is no `{operation}`")),
        }
    }

    fn row(&self, table: &str, row: &str) -> Answer {
        let found = self.tables.iter();
        let mut found = found.filter(|((t, r), _)| *t == table && *r == row);
        let found = found.next().map(|(_, row)| row.clone());
        found.ok_or_else(|| format!("{table} has no row `{row}`"))
    }

    fn did(&self, operation: &str) -> Vec<&Value> {
        let done = self.done.iter();
        done.filter(|(_, o, _, _)| o == operation)
            .map(|(_, _, args, _)| args)
            .collect()
    }
}

/// Both galaxies, which run at the same time.
struct Galaxies {
    edge: EdgeAdapter,
    edge_server: Server,
    allowed: Vec<AllowedCommand>,
    decided: Vec<Verdict>,
    peer: TestAdapter,
    peer_server: Server,
    answered: BTreeSet<u64>,
}

const COMMON: [&str; 3] = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_GAMEPLAY_DISPLAY_V1];

impl Galaxies {
    /// `at_edge` and `at_peer` are the names of the galaxies and what each supports besides
    /// [`COMMON`].
    async fn start(
        core: &GatewayServer,
        at_edge: (&str, &[&str]),
        at_peer: (&str, &[&str]),
    ) -> Self {
        let config = |(galaxy, supports): (&str, &[&str])| {
            let config =
                core_client(core, galaxy).with_support(COMMON.iter().chain(supports).copied());
            let handled = COMMON[1..].iter().chain(supports);
            handled.fold(config, |config, id| config.with_handler(*id))
        };
        let bind_addr = "127.0.0.1:0".parse().unwrap();
        let mut edge = EdgeConfig::classic(bind_addr, config(at_edge), CANTINA);
        edge.spaces.insert(LOUNGE.into());
        let command = |name: &str, tag: &str| EdgeCommand {
            name: name.into(),
            tags: vec![tag.into()],
        };
        edge.commands = vec![command("meleehit", "melee"), command("headshot", "ranged")];
        Self {
            edge: EdgeAdapter::start(edge).await.unwrap(),
            edge_server: Server::default(),
            allowed: Vec::new(),
            decided: Vec::new(),
            peer: start_with(config(at_peer)).await,
            peer_server: Server::default(),
            answered: BTreeSet::new(),
        }
    }

    /// Someone enters through the Edge adapter.
    async fn at_edge(&mut self, admission: EntryAdmission) -> (RestorationTestClient, Standing) {
        let character = admission.canonical_character_id.clone();
        let login = ClientLogin::new(
            self.edge.local_addr(),
            token(&character),
            home_oid(&character),
        );
        let entering = self.edge.authorize_entry(token(&character), admission);
        entering.await.unwrap();
        let client = RestorationTestClient::enter(login).await;
        let event = within("the visit to start", self.edge.next_event()).await;
        let Some(EdgeEvent::VisitStarted { standing, .. }) = event else {
            panic!("expected a visit, got {event:?}");
        };
        (client, standing)
    }

    /// Someone enters from the other galaxy.
    async fn at_peer(&mut self, admission: EntryAdmission) -> Standing {
        let character = admission.canonical_character_id.clone();
        self.peer.enter(&admission).await.unwrap();
        self.until("the player arrives", |both| both.peer.is_there(&character))
            .await;
        assert!(self.peer.ready(&character).await);
        self.view(&character).standing
    }

    async fn turn(&mut self) {
        while let Some(Some(event)) = self.edge.next_event().now_or_never() {
            let (call_id, answer) = match event {
                EdgeEvent::CommandAllowed(command) => {
                    self.allowed.push(command);
                    continue;
                }
                EdgeEvent::TriggerDecided { verdict, .. } => {
                    self.decided.push(verdict);
                    continue;
                }
                EdgeEvent::OriginCall {
                    canonical_character_id,
                    call,
                } => {
                    let args = serde_json::from_str(&call.args_json).unwrap();
                    let (by, operation) = (&call.module_id, &call.operation);
                    let server = &mut self.edge_server;
                    let answer = server.call(&canonical_character_id, by, operation, args);
                    (call.call_id, answer)
                }
                EdgeEvent::TableLookup { lookup, .. } => {
                    let answer = self.edge_server.row(&lookup.table, &lookup.row);
                    (lookup.call_id, answer)
                }
                _ => continue,
            };
            if !self.edge_server.is_silent {
                self.edge.answer(call_id, answer).await.unwrap();
            }
        }

        self.peer.run(FRAME).await;
        for character in ["han", "greedo"] {
            let View { calls, lookups, .. } = self.view(character);
            let mut answers = Vec::new();
            for call in calls {
                if self.answered.insert(call.call_id) {
                    let args = serde_json::from_str(&call.args_json).unwrap();
                    let server = &mut self.peer_server;
                    let answer = server.call(character, &call.module_id, &call.operation, args);
                    answers.push((call.call_id, answer));
                }
            }
            for lookup in lookups {
                if self.answered.insert(lookup.call_id) {
                    let answer = self.peer_server.row(&lookup.table, &lookup.row);
                    answers.push((lookup.call_id, answer));
                }
            }
            if self.peer_server.is_silent {
                continue;
            }
            for (call_id, answer) in answers {
                self.peer.act(character, Action::Answer { call_id, answer });
            }
        }
    }

    /// Runs both galaxies until `condition` holds.
    async fn until(&mut self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition(self) {
            assert!(Instant::now() < deadline, "waited in vain until {what}");
            self.turn().await;
        }
    }

    async fn for_a_while(&mut self) {
        let end = Instant::now() + Duration::from_millis(300);
        while Instant::now() < end {
            self.turn().await;
        }
    }

    /// Runs both galaxies for longer than a command waits for a verdict.
    async fn past_the_timeout(&mut self) {
        let end = Instant::now() + EdgeConfig::DEFAULT_HOOK_TIMEOUT + Duration::from_millis(250);
        while Instant::now() < end {
            self.turn().await;
        }
    }

    /// Waits until the Edge adapter has refused this many actions of its clients, which takes much
    /// less time than it gives the Shared Core.
    async fn edge_refuses(&mut self, count: u64) {
        let begun = Instant::now();
        while self.edge.stats().await.unwrap().refused_actions < count {
            assert!(begun.elapsed() < EdgeConfig::DEFAULT_HOOK_TIMEOUT);
            self.turn().await;
        }
    }

    fn view(&self, character: &str) -> View {
        self.peer.view(character)
    }

    /// Someone in the space, once the other galaxy's players see them.
    async fn at(&mut self, name: &str) -> Subject {
        let find = |both: &Self| {
            let own = both.peer.visit_of(&name.to_lowercase());
            own.or_else(|| {
                let mut views = ["han", "greedo"].iter().map(|who| both.view(who));
                views.find_map(|view| Some(view.named(name)?.0))
            })
        };
        self.until("the other galaxy knows of someone", |both| {
            find(both).is_some()
        })
        .await;
        Subject::Visitor(find(self).unwrap())
    }

    /// Someone from the other galaxy uses a command. The answer comes as the verdict `hook_id`.
    fn command(
        &mut self,
        who: &str,
        hook_id: u64,
        command: &str,
        tag: &str,
        target: Option<Subject>,
    ) {
        let command = Action::Command {
            hook_id,
            command: command.into(),
            tags: vec![tag.into()],
            target,
            args: Default::default(),
        };
        self.peer.act(who, command);
    }

    fn trigger(&mut self, who: &str, hook_id: u64, name: &str, data: Value) {
        let Value::Object(data) = data else {
            panic!("the data of a trigger has names");
        };
        let name = name.into();
        let trigger = Action::Trigger {
            hook_id,
            name,
            data,
        };
        self.peer.act(who, trigger);
    }

    fn verdict(&self, who: &str, hook_id: u64) -> Option<Verdict> {
        let verdicts = self.view(who).verdicts;
        verdicts.into_iter().find(|v| v.hook_id == hook_id)
    }
}

/// The current and the maximum number of a bar that a game client shows of someone.
fn bar(world: &ClientWorld, oid: u64, number: u16) -> Option<(i32, i32)> {
    let creature = world.objects.get(&oid)?;
    let current = *creature.attributes.get(&number)?;
    Some((current, *creature.max_attributes.get(&number)?))
}

const HEALTH: u16 = 0;

fn heard(world: &ClientWorld, text: &str) -> bool {
    world.chat.iter().any(|chat| chat.text == text)
}

fn was_told(world: &ClientWorld, text: &str) -> bool {
    world.system_messages.iter().any(|told| told == text)
}

fn floated(view: &View, text: &str) -> bool {
    view.fly_texts.iter().any(|(_, shown, _)| shown == text)
}

const HOOKS: [&str; 1] = [SYS_DOUBLE_HOOKS_V1];

// Rules made up from scratch

#[tokio::test]
async fn a_space_makes_up_its_own_combat_for_two_galaxies_without_a_module_of_either() {
    let duel = module(
        "duel",
        &format!("decides = ['visitor.command']\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             hooks.add_rules{
                 { tags = { 'ranged' }, block = true, notice = 'No blasters here.' },
                 { commands = { '*' }, suppress = { 'damage' }, suppress_fly_text = true },
             }
             space.on('visitor.entered', function(event)
                 event.visitor.state.health = 10
                 display.set_attribute(event.visitor, 'health', 10, 10)
             end)
             space.decide('visitor.command', function(input)
                 local target = input.data.target and space.visitor(input.data.target)
                 if target and table.find(input.data.tags, 'melee') then
                     target.state.health -= 1
                     display.act{
                         actor = input.visitor, target = target, animation = 'force_lightning',
                         effect = 'clienteffect/pl_force_lightning.cef',
                     }
                     display.fly_text(target, '-1', { color = 0x66CCFF })
                     display.set_attribute(target, 'health', target.state.health)
                 end
                 return false
             end)",
        )],
    );
    let night = Night {
        script: Some(duel),
        ..Default::default()
    };
    let required = night.requirements();
    let ids: Vec<&str> = required.requires.iter().map(|id| id.as_str()).collect();
    let general = [SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SPATIAL_V1];
    assert_eq!(ids, general);
    assert!(required.optional.is_empty());

    let core = night.host().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let (han, standing) = both.at_edge(admission(GALAXY, "han")).await;
    assert!(standing.is_plain(), "{standing:?}");
    let standing = both.at_peer(admission(NEIGHBOR, "greedo")).await;
    assert!(standing.is_plain(), "{standing:?}");
    both.until("each shows the health of both", |both| {
        let world = han.world();
        let greedo = world.other("GREEDO").map(|(oid, _)| oid);
        let view = both.view("greedo");
        bar(&world, world.own_oid(), HEALTH) == Some((10, 10))
            && greedo.is_some_and(|oid| bar(&world, oid, HEALTH) == Some((10, 10)))
            && view.attributes.len() == 2
            && both.view("greedo").rules.len() == 2
    })
    .await;
    let (han_there, greedo_there) = (both.at("HAN").await, both.at("GREEDO").await);
    let greedo_here = han.world().other("GREEDO").unwrap().0;

    // Han strikes with a game client, and Greedo at a game server.
    han.use_command("meleehit", greedo_here, "");
    both.until("Greedo is hit", |both| {
        let world = han.world();
        let struck = |effect: &str, oid| {
            let effects = &world.effects;
            effects
                .iter()
                .any(|e| e.effect == effect && e.source == Some(oid))
        };
        struck(LIGHTNING, greedo_here)
            && heard(&world, "-1")
            && bar(&world, greedo_here, HEALTH) == Some((9, 10))
            && both.view("greedo").attributes[&greedo_there]["health"] == (9.0, 10.0)
    })
    .await;
    let view = both.view("greedo");
    assert_eq!(view.fly_texts, [(greedo_there, "-1".into(), 0x66_CCFF)]);
    let [struck] = &view.actions[..] else {
        panic!("one blow, not {:?}", view.actions);
    };
    let who = [struck.actor_visit_id, struck.target_visit_id].map(Subject::Visitor);
    assert_eq!(who, [han_there, greedo_there]);
    assert_eq!(struck.effect, LIGHTNING);

    both.command("greedo", 1, "saberslash", "melee", Some(han_there));
    both.until("Han is hit", |both| {
        let world = han.world();
        bar(&world, world.own_oid(), HEALTH) == Some((9, 10))
            && both.view("greedo").attributes[&han_there]["health"] == (9.0, 10.0)
            && both.verdict("greedo", 1).is_some()
    })
    .await;
    assert!(!both.verdict("greedo", 1).unwrap().allowed);

    // Neither galaxy asks anyone about a blaster.
    han.use_command("headshot", greedo_here, "");
    both.command("greedo", 2, "pointblank", "ranged", Some(han_there));
    both.until("Han is told of the rule", |_| {
        was_told(&han.world(), "No blasters here.")
    })
    .await;
    both.for_a_while().await;
    let double = both.view("greedo");
    assert_eq!(double.blocked, ["pointblank"]);
    assert_eq!(double.verdicts.len(), 1);
    // The galaxies did nothing of it themselves, and know not to show damage of their own.
    assert!(double.rules[1].suppress == ["damage"] && double.rules[1].suppress_fly_text);
    assert_eq!(both.allowed, []);
    let world = han.world();
    assert_eq!(bar(&world, greedo_here, HEALTH), Some((9, 10)));
    assert_eq!(world.faults, Vec::<String>::new());
}

// One galaxy and its live mechanics

/// What Restoration publishes: its weapons as the live server has them, and its own commands.
fn restoration_arena() -> Arc<Package> {
    module(
        RESTORATION_MODULE,
        &format!("origin_bound = true\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             space.on('visitor.command', function(event)
                 local visitor, target = event.visitor, space.visitor(event.data.target)
                 local weapons = 'datatables/weapon/weapons.tab'
                 hooks.table(visitor, weapons, 'rifle_e11', function(row, failed)
                     if failed then return print(failed) end
                     hooks.call(visitor, 'command.enqueue', {
                         command = event.data.command, target = target, damage = row.damage,
                     }, function(done)
                         space.emit('fired', { by = visitor, at = target, damage = row.damage,
                                               queued = done.queued })
                     end)
                 end)
             end)",
        )],
    )
}

fn arena<'a>(spectators: Option<&'a [&'a str]>) -> Night<'a> {
    let house = module(
        "house",
        &format!("decides = ['galaxy/combat.hit', 'galaxy/player.died']\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local display = require('sg.shared.capability.gameplay_display.v1')
             space.on('restoration.server.script.mechanics.v1/fired', function(event)
                 display.fly_text(event.data.at, `{event.data.queued} for {event.data.damage}`)
             end)
             space.decide('galaxy/combat.hit', function(input)
                 return { damage = input.data.damage / 2, weapon = input.data.weapon }
             end)
             space.decide('galaxy/player.died', function() return false end)",
        )],
    );
    Night {
        modules: vec![restoration_arena()],
        script: Some(house),
        uses: &[RESTORATION_MODULE],
        spectators,
        ..Default::default()
    }
}

#[tokio::test]
async fn an_arena_runs_on_the_live_tables_and_triggers_of_one_galaxy_and_refuses_others() {
    let core = arena(None).host().await;
    let supports = [SYS_DOUBLE_HOOKS_V1, RESTORATION_MODULE];
    let mut both = Galaxies::start(&core, (NEIGHBOR, &HOOKS), (GALAXY, &supports)).await;
    let rifle = ("datatables/weapon/weapons.tab", "rifle_e11");
    let tables = &mut both.peer_server.tables;
    tables.insert(rifle, json!({ "name": "rifle_e11", "damage": 120 }));
    both.at_peer(admission(GALAXY, "han")).await;
    both.at_peer(admission(GALAXY, "chewie")).await;
    let chewie = both.at("CHEWIE").await;

    both.command("han", 1, "headshot", "ranged", Some(chewie));
    both.until("Han fires", |both| {
        floated(&both.view("chewie"), "headshot for 120")
    })
    .await;
    assert!(both.verdict("han", 1).unwrap().allowed);
    let queued = both.peer_server.did("command.enqueue");
    assert_eq!(queued, [&json!({ "command": "headshot", "damage": 120 })]);
    let call = both.view("han").calls.remove(0);
    assert_eq!(Subject::Visitor(call.target_visit_id), chewie);
    assert_eq!(call.module_id, RESTORATION_MODULE);

    // The galaxy changes its table, and nothing else.
    let tables = &mut both.peer_server.tables;
    tables.insert(rifle, json!({ "name": "rifle_e11", "damage": 95 }));
    both.command("han", 2, "headshot", "ranged", Some(chewie));
    both.until("the new damage counts", |both| {
        floated(&both.view("chewie"), "headshot for 95")
    })
    .await;

    // The galaxy's own code asks before it goes on, and the space has the last word.
    both.trigger(
        "chewie",
        3,
        "combat.hit",
        json!({ "damage": 80, "weapon": "e11" }),
    );
    both.trigger("chewie", 4, "player.died", json!({}));
    both.until("the triggers are decided", |both| {
        both.verdict("chewie", 3).is_some() && both.verdict("chewie", 4).is_some()
    })
    .await;
    let hit = both.verdict("chewie", 3).unwrap();
    assert!(hit.allowed);
    assert_eq!(Value::Object(hit.data)["damage"], json!(40));
    assert!(!both.verdict("chewie", 4).unwrap().allowed);

    // Greedo's galaxy has everything but the module, and is told exactly that.
    let login = ClientLogin::new(both.edge.local_addr(), token("greedo"), home_oid("greedo"));
    let entering = both
        .edge
        .authorize_entry(token("greedo"), admission(NEIGHBOR, "greedo"));
    entering.await.unwrap();
    let _greedo = RestorationTestClient::connect(login).await.unwrap();
    let refused = within("the refusal", both.edge.next_event()).await;
    let refused = format!("{refused:?}");
    assert!(refused.contains(RESTORATION_MODULE), "{refused}");
    for supported in COMMON.iter().chain(&HOOKS) {
        assert!(!refused.contains(supported), "{refused}");
    }
}

#[tokio::test]
async fn a_visitor_without_the_module_of_an_arena_watches_if_the_space_has_spectators() {
    let core = arena(Some(&[SYS_GAMEPLAY_DISPLAY_V1])).host().await;
    let supports = [SYS_DOUBLE_HOOKS_V1, RESTORATION_MODULE];
    let mut both = Galaxies::start(&core, (NEIGHBOR, &HOOKS), (GALAXY, &supports)).await;
    let rifle = ("datatables/weapon/weapons.tab", "rifle_e11");
    let tables = &mut both.peer_server.tables;
    tables.insert(rifle, json!({ "damage": 120 }));
    let (greedo, standing) = both.at_edge(admission(NEIGHBOR, "greedo")).await;
    assert_eq!(
        standing,
        Standing {
            is_spectator: true,
            missing_from_galaxy: vec![RESTORATION_MODULE.into()],
            ..Default::default()
        }
    );
    let explained = standing.explained().unwrap();
    assert!(explained.contains(RESTORATION_MODULE), "{explained}");
    let han = both.at_peer(admission(GALAXY, "han")).await;
    assert!(!han.is_spectator);
    both.until("Greedo knows, and sees Han", |_| {
        let world = greedo.world();
        was_told(&world, &explained) && world.other("HAN").is_some()
    })
    .await;

    // Greedo sees the fight, and has no part in it.
    let (han, greedo_there) = (
        greedo.world().other("HAN").unwrap().0,
        both.at("GREEDO").await,
    );
    let refused = both.edge.stats().await.unwrap().refused_actions;
    greedo.use_command("headshot", han, "");
    both.edge_refuses(refused + 1).await;
    both.command("han", 1, "headshot", "ranged", Some(greedo_there));
    both.until("Greedo sees the shot", |_| {
        heard(&greedo.world(), "headshot for 120")
    })
    .await;
    // Longer than a command waits for a verdict.
    both.past_the_timeout().await;
    assert_eq!(both.allowed, []);
    assert_eq!(both.edge_server.done, []);
    assert_eq!(both.peer_server.done.len(), 1);
}

#[tokio::test]
async fn no_galaxy_asks_about_what_spectators_do_and_what_no_script_decides_about() {
    let no = |hook_id| Verdict {
        hook_id,
        allowed: false,
        data: Default::default(),
    };
    // The arena of another galaxy.
    let core = arena(Some(&[SYS_GAMEPLAY_DISPLAY_V1])).host().await;
    let supports = [SYS_DOUBLE_HOOKS_V1, RESTORATION_MODULE];
    let mut both = Galaxies::start(&core, (GALAXY, &supports), (NEIGHBOR, &HOOKS)).await;
    let standing = both.at_peer(admission(NEIGHBOR, "greedo")).await;
    assert!(standing.is_spectator);
    both.until("Greedo's galaxy has the rule", |both| {
        !both.view("greedo").rules.is_empty()
    })
    .await;
    let rules = both.view("greedo").rules;
    assert!(rules.len() == 1 && rules[0].block && rules[0].commands.is_empty());
    both.trigger("greedo", 1, "combat.hit", json!({}));
    both.trigger("greedo", 0, "combat.hit", json!({}));
    both.turn().await;
    let double = both.view("greedo");
    assert_eq!(double.verdicts, [no(1)]);

    // A space without hooks, where the double is just there.
    let cantina = cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]);
    let core = host([cantina], |config| config).await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let (han, _) = both.at_edge(admission(GALAXY, "han")).await;
    both.at_peer(admission(NEIGHBOR, "greedo")).await;
    let refused = both.edge.stats().await.unwrap().refused_actions;
    han.use_command("meleehit", 0, "");
    both.edge_refuses(refused + 1).await;
    both.command("greedo", 1, "slash", "melee", None);
    both.trigger("greedo", 2, "combat.hit", json!({}));
    both.turn().await;
    let double = both.view("greedo");
    assert_eq!(double.verdicts, [no(1), no(2)]);
    both.past_the_timeout().await;
    assert_eq!(both.allowed, []);
    assert_eq!(both.peer.take_refusals(), []);
}

/// Both galaxies with one visitor each, at a Shared Core that does with
/// their doubles as `hooks` says.
async fn scripted_galaxies(
    hooks: Hooks,
) -> (ScriptedCore, GatewayServer, Galaxies, RestorationTestClient) {
    let script = ScriptedCore::with_hooks(hooks);
    let core = script.start().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let (han, _) = both.at_edge(admission(GALAXY, "han")).await;
    both.at_peer(admission(NEIGHBOR, "greedo")).await;
    (script, core, both, han)
}

#[tokio::test]
async fn nothing_goes_ahead_that_the_shared_core_was_not_or_would_not_be_asked_about() {
    for hooks in [Hooks::Unused, Hooks::Refused] {
        let (script, _core, mut both, han) = scripted_galaxies(hooks).await;
        let refused = both.edge.stats().await.unwrap().refused_actions;
        han.use_command("meleehit", 0, "");
        both.edge_refuses(refused + 1).await;
        let data = Default::default();
        let hook_id = both.edge.trigger("han", "combat.hit", data, true).await;
        let hook_id = hook_id.unwrap();
        both.command("greedo", 1, "slash", "melee", None);
        both.trigger("greedo", 2, "combat.hit", json!({}));
        both.until("all are refused", |both| {
            !both.decided.is_empty() && both.verdict("greedo", 2).is_some()
        })
        .await;
        both.past_the_timeout().await;

        assert_eq!(both.allowed, [], "{hooks:?}");
        let no = |hook_id| Verdict {
            hook_id,
            allowed: false,
            data: Default::default(),
        };
        assert_eq!(both.decided, [no(hook_id)], "{hooks:?}");
        let verdicts = both.view("greedo").verdicts;
        assert_eq!(verdicts, [no(1), no(2)], "{hooks:?}");
        let asked = if hooks == Hooks::Unused { 0 } else { 4 };
        assert_eq!(script.asked().len(), asked, "{hooks:?}");
    }
}

#[tokio::test]
async fn commands_and_triggers_while_loading_are_refused_at_once() {
    let script = ScriptedCore::with_hooks(Hooks::Silent);
    let core = script.start().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let greedo = admission(NEIGHBOR, "greedo");
    both.peer.enter(&greedo).await.unwrap();
    both.until("Greedo loads", |both| both.peer.is_there("greedo"))
        .await;
    both.command("greedo", 1, "slash", "melee", None);
    both.trigger("greedo", 2, "combat.hit", json!({}));
    both.turn().await;
    let no = |hook_id| Verdict {
        hook_id,
        allowed: false,
        data: Default::default(),
    };
    assert_eq!(both.view("greedo").verdicts, [no(1), no(2)]);

    // Once he is done, the Shared Core is asked, and about nothing from before.
    assert!(both.peer.ready("greedo").await);
    both.command("greedo", 3, "slash", "melee", None);
    both.turn().await;
    script.wait_for_asked(1).await;
    let asked = script.asked();
    assert!(
        matches!(&asked[..], [(_, HookFrame::CommandIntent(intent))] if intent.hook_id == 3),
        "{asked:?}"
    );
    assert_eq!(both.view("greedo").verdicts.len(), 2);
}

/// An adapter may ask all the same, as the Edge adapter does for triggers.
#[tokio::test]
async fn the_shared_core_refuses_commands_and_triggers_of_visitors_who_are_loading() {
    let house = module(
        "house",
        &format!("decides = ['visitor.command', 'galaxy/combat.hit']\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "require('sg.server.capability.double_hooks.v1').add_rules({})
             space.decide('visitor.command', function() return true end)
             space.decide('galaxy/combat.hit', function() return true end)",
        )],
    );
    let night = Night {
        script: Some(house),
        ..Default::default()
    };
    let core = night.host().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;

    let entering = both
        .edge
        .authorize_entry(token("han"), admission(GALAXY, "han"));
    entering.await.unwrap();
    let login = ClientLogin::new(both.edge.local_addr(), token("han"), home_oid("han"));
    let han = RestorationTestClient::connect(login.loading_slowly()).await;
    let han = han.unwrap();
    let event = within("Han's visit", both.edge.next_event()).await;
    assert!(matches!(event, Some(EdgeEvent::VisitStarted { .. })));
    han.wait_until("the scene arrives", |world| world.has_own_character())
        .await;
    han.use_command("headshot", 0, "");
    let begun = Instant::now();
    let trigger = both
        .edge
        .trigger("han", "combat.hit", Default::default(), true);
    let early = trigger.await.unwrap();
    both.until("the trigger is decided", |both| !both.decided.is_empty())
        .await;
    assert!(begun.elapsed() < EdgeConfig::DEFAULT_HOOK_TIMEOUT);
    let no = Verdict {
        hook_id: early,
        allowed: false,
        data: Default::default(),
    };
    assert_eq!(both.decided, [no]);

    let greedo = admission(NEIGHBOR, "greedo");
    both.peer.enter(&greedo).await.unwrap();
    both.until("Greedo loads", |both| both.peer.is_there("greedo"))
        .await;
    let intent = CommandIntent {
        hook_id: 1,
        command: "slash".into(),
        ..Default::default()
    };
    let visit_id = both.view("greedo").visit_id;
    both.peer
        .send(visit_id, HookFrame::CommandIntent(intent))
        .await;
    let mut refused = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    while refused.is_empty() {
        assert!(Instant::now() < deadline, "Greedo's command is not refused");
        both.turn().await;
        refused = both.peer.take_refusals();
    }
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0].0, "greedo");

    // Nothing but the loading was in the way.
    han.finish_loading();
    han.wait_until("Han is there", |world| world.is_playable())
        .await;
    assert!(both.peer.ready("greedo").await);
    han.use_command("headshot", 0, "");
    let trigger = both
        .edge
        .trigger("han", "combat.hit", Default::default(), true);
    let late = trigger.await.unwrap();
    both.command("greedo", 2, "slash", "melee", None);
    both.until("all are allowed", |both| {
        both.decided.len() == 2 && !both.allowed.is_empty() && both.verdict("greedo", 2).is_some()
    })
    .await;
    assert_eq!(
        (both.decided[1].hook_id, both.decided[1].allowed),
        (late, true)
    );
    assert_eq!(both.allowed.len(), 1, "{:?}", both.allowed);
    assert!(both.verdict("greedo", 2).unwrap().allowed);
}

#[tokio::test]
async fn a_verdict_decides_a_trigger_of_its_own_visit_and_only_in_time() {
    let (script, _core, mut both, _han) = scripted_galaxies(Hooks::Silent).await;
    // The last to enter, so verdicts go to the Edge adapter.
    let (_leia, _) = both.at_edge(admission(GALAXY, "leia")).await;
    let first = both
        .edge
        .trigger("han", "combat.hit", Default::default(), true);
    let first = first.await.unwrap();
    let other = both
        .edge
        .trigger("leia", "combat.hit", Default::default(), true);
    let other = other.await.unwrap();
    script.wait_for_asked(2).await;
    let asked = script.asked();
    let (han, leia) = (asked[0].0, asked[1].0);
    script.decide(leia, first);
    script.decide(leia, other);
    both.until("Leia's is decided", |both| !both.decided.is_empty())
        .await;
    assert_eq!(both.decided[0].hook_id, other);
    script.decide(han, first);
    both.until("Han's is decided", |both| both.decided.len() == 2)
        .await;
    assert_eq!(both.decided[1].hook_id, first);

    // Nobody waits for ever.
    let late = both
        .edge
        .trigger("han", "combat.hit", Default::default(), true);
    let late = late.await.unwrap();
    script.wait_for_asked(3).await;
    both.past_the_timeout().await;
    script.decide(han, late);
    both.for_a_while().await;
    assert_eq!(both.decided.len(), 2);
}

#[tokio::test]
async fn no_command_goes_ahead_at_someone_who_is_not_in_the_same_space() {
    let script = ScriptedCore::with_hooks(Hooks::Silent);
    let core = script.start().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let (han, _) = both.at_edge(admission(GALAXY, "han")).await;
    let elsewhere = |character: &str| admission_to(LOUNGE, GALAXY, character);
    let (leia, _) = both.at_edge(elsewhere("leia")).await;
    let (chewie, _) = both.at_edge(admission(GALAXY, "chewie")).await;
    let (lando, _) = both.at_edge(admission(GALAXY, "lando")).await;
    let [leia, chewie, lando] = [&leia, &chewie, &lando].map(|client| client.world().own_oid());
    // Who is targeted, and whether it is decided in time.
    let targets = [
        (leia, true),
        (leia, false),
        (chewie, true),
        (chewie, false),
        (lando, true),
        (lando, false),
    ];
    for (target, _) in targets {
        han.use_command("meleehit", target, "");
    }
    script.wait_for_asked(targets.len()).await;
    let asked = script.asked().into_iter().map(|(visit_id, frame)| {
        let HookFrame::CommandIntent(intent) = frame else {
            panic!("expected a command, got {frame:?}");
        };
        (visit_id, intent)
    });
    let asked: Vec<_> = asked.collect();
    let aimed: Vec<_> = asked.iter().map(|(_, i)| i.target_visit_id).collect();
    // Han's client knows of Leia, but the two are not in the same space.
    assert_eq!(aimed[..2], [0, 0]);
    assert!(aimed[2] != 0 && aimed[2] == aimed[3], "{aimed:?}");
    assert!(aimed[4] != 0 && aimed[4] == aimed[5], "{aimed:?}");

    // Chewie goes to the other space while the commands wait.
    both.edge.leave("chewie").await.unwrap();
    while script.leaves().is_empty() {
        both.turn().await;
    }
    assert_eq!(both.allowed, []);
    for ((visit_id, intent), (_, in_time)) in asked.iter().zip(targets) {
        if in_time {
            script.decide(*visit_id, intent.hook_id);
        }
    }
    both.until("three are decided", |both| both.allowed.len() == 3)
        .await;
    let (_chewie, _) = both.at_edge(elsewhere("chewie")).await;
    both.until("all have gone ahead", |both| {
        both.allowed.len() == targets.len()
    })
    .await;
    let went: Vec<_> = both.allowed.iter().map(|c| c.target_visit_id).collect();
    assert_eq!(went, [0, 0, aimed[4], 0, 0, aimed[4]]);
    assert!(both.allowed.iter().all(|c| c.target_entity_id == 0));
}

/// The admission of someone whose client lacks the scene, and who can only watch for that.
fn watching(galaxy: &str, character: &str) -> EntryAdmission {
    EntryAdmission {
        client: Some(ClientSupport {
            capabilities: vec![SYS_SPATIAL_V1.into(), SYS_GAMEPLAY_DISPLAY_V1.into()],
            asset_packs: vec![AssetPackClaim {
                pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                ..Default::default()
            }],
        }),
        ..admission(galaxy, character)
    }
}

fn there(world: &ClientWorld, name: &str) -> Option<u64> {
    world.thing(name).map(|(oid, _)| oid)
}

#[tokio::test]
async fn a_spectator_without_the_scene_sees_no_objects_and_takes_none_from_others() {
    only_some_see_the_objects(watching, true).await;
}

/// The Shared Core tells it of the objects, but not which templates they have.
#[tokio::test]
async fn a_client_without_the_templates_sees_no_objects_and_takes_none_from_others() {
    let outdated = |galaxy: &str, character: &str| {
        let mut entry = watching(galaxy, character);
        let client = entry.client.as_mut().unwrap();
        client.capabilities.push(SYS_SCENE_V1.into());
        client.asset_packs = unpatched().asset_packs;
        entry
    };
    only_some_see_the_objects(outdated, false).await;
}

/// `watching` lets in someone who is to see no objects, among others who do.
async fn only_some_see_the_objects(
    watching: impl Fn(&str, &str) -> EntryAdmission,
    is_spectator: bool,
) {
    let house = module(
        "house",
        AT_THE_SPACE,
        &[(
            "main.luau",
            "local scene = require('sg.shared.capability.scene.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             local function put(name, x)
                 return scene.spawn{
                     template = 'object/tangible/wearables/shirt/shared_shirt_s03.iff', name = name,
                     use_label = 'Look', position = { cell = 1, x = x, y = 0, z = -3 },
                 }
             end
             local lamp = put('a lamp', 1)
             local orders = {}
             function orders.add() put('a chair', 2) end
             function orders.move() scene.move(lamp, { cell = 1, x = 0, y = 0, z = -4 }) end
             function orders.remove() scene.remove(lamp) end
             space.on('visitor.said', function(event)
                 local order = orders[event.data.text]
                 if not order then return end
                 order()
                 for _, visitor in space.visitors() do
                     display.fly_text(visitor, `done: {event.data.text}`)
                 end
             end)",
        )],
    );
    let night = Night {
        script: Some(house),
        spectators: Some(&[SYS_GAMEPLAY_DISPLAY_V1]),
        version: classic_base_catalog().pack_hash(&ASSETS_CLASSIC_BASE_V1.into()),
        ..Default::default()
    };
    let core = night.host().await;
    let mut both = Galaxies::start(&core, (GALAXY, &[]), (NEIGHBOR, &[])).await;
    // At each adapter someone who sees the objects comes between two who do not.
    let (leia, standing) = both.at_edge(watching(GALAXY, "leia")).await;
    assert_eq!(standing.is_spectator, is_spectator);
    // Whoever is not shown everything is told why, also if it takes part.
    let explained = standing.explained().unwrap();
    both.until("Leia knows", |_| was_told(&leia.world(), &explained))
        .await;
    let (han, standing) = both.at_edge(admission(GALAXY, "han")).await;
    assert!(!standing.is_spectator);
    both.until("Han sees the lamp", |_| {
        there(&han.world(), "a lamp").is_some()
    })
    .await;
    let lamp = there(&han.world(), "a lamp");
    let (lando, _) = both.at_edge(watching(GALAXY, "lando")).await;
    for (character, watches) in [("jabba", true), ("greedo", false), ("boba", true)] {
        let entry = match watches {
            true => watching(NEIGHBOR, character),
            false => admission(NEIGHBOR, character),
        };
        let standing = both.at_peer(entry).await;
        assert_eq!(standing.is_spectator, watches && is_spectator);
        assert_eq!(standing.explained().is_some(), watches, "{character}");
    }
    // Who of the other galaxy sees an object, by its entity id. `None` if nobody does.
    let staged = |both: &Galaxies, name: &str| {
        let views = ["greedo", "jabba", "boba"].map(|character| both.view(character));
        let known = views.iter().find_map(|view| Some(view.thing(name)?.0))?;
        Some((known, views.map(|view| view.thing(name).is_some())))
    };
    let only_greedo = [true, false, false];
    let staged_lamp = staged(&both, "a lamp").unwrap();
    assert_eq!(staged_lamp.1, only_greedo);
    assert_eq!(there(&han.world(), "a lamp"), lamp);

    for order in ["add", "move", "remove"] {
        han.say(order);
        // Speech arrives before the script has done anything about it.
        let done = format!("done: {order}");
        both.until(&done, |both| {
            let clients = [&leia, &han, &lando];
            clients.iter().all(|client| heard(&client.world(), &done))
                && ["jabba", "greedo", "boba"]
                    .iter()
                    .all(|character| floated(&both.view(character), &done))
        })
        .await;
        assert_eq!(staged(&both, "a chair").unwrap().1, only_greedo);
        assert!(there(&han.world(), "a chair").is_some());
        let is_left = order != "remove";
        assert_eq!(staged(&both, "a lamp"), is_left.then_some(staged_lamp));
        assert_eq!(there(&han.world(), "a lamp"), lamp.filter(|_| is_left));
    }
    for client in [&leia, &lando] {
        let world = client.world();
        assert_eq!(there(&world, "a lamp").or(there(&world, "a chair")), None);
    }
    for client in [&leia, &han, &lando] {
        assert_eq!(client.world().faults, Vec::<String>::new());
    }
}

/// A space where a lamp goes with the first participant who leaves, and a chair comes with the next.
async fn changing_house() -> GatewayServer {
    let house = module(
        "house",
        AT_THE_SPACE,
        &[(
            "main.luau",
            "require('sg.server.capability.double_hooks.v1')
             local scene = require('sg.shared.capability.scene.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             local function put(name, x)
                 return scene.spawn{
                     template = 'object/tangible/wearables/shirt/shared_shirt_s03.iff', name = name,
                     use_label = 'Look', position = { cell = 1, x = x, y = 0, z = -3 },
                 }
             end
             local lamp = put('a lamp', 1)
             space.on('visitor.left', function(event)
                 if not lamp or event.visitor.role ~= 'participant' then return end
                 scene.remove(lamp)
                 lamp = nil
                 for _, visitor in space.visitors() do
                     display.fly_text(visitor, 'the lamp is gone')
                 end
             end)
             space.on('visitor.entered', function(event)
                 if not lamp and event.visitor.role == 'participant' then put('a chair', 2) end
             end)",
        )],
    );
    let night = Night {
        script: Some(house),
        spectators: Some(&[SYS_GAMEPLAY_DISPLAY_V1]),
        ..Default::default()
    };
    night.host().await
}

/// The Shared Core tells the adapter of nothing that happens to objects while only a spectator without
/// the scene is there. So what was known of them before does not count for whoever comes next.
#[tokio::test]
async fn an_edge_shows_no_object_that_went_while_only_a_spectator_was_there() {
    let core = changing_house().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let (han, _) = both.at_edge(admission(GALAXY, "han")).await;
    both.until("Han sees the lamp", |_| {
        there(&han.world(), "a lamp").is_some()
    })
    .await;
    let lamp = there(&han.world(), "a lamp").unwrap();
    let (leia, standing) = both.at_edge(watching(GALAXY, "leia")).await;
    assert!(standing.is_spectator);
    both.edge.leave("han").await.unwrap();
    both.until("the lamp is gone", |_| {
        heard(&leia.world(), "the lamp is gone")
    })
    .await;

    let (lando, standing) = both.at_edge(admission(GALAXY, "lando")).await;
    assert!(!standing.is_spectator);
    both.until("Lando sees the chair", |_| {
        there(&lando.world(), "a chair").is_some()
    })
    .await;
    let chair = there(&lando.world(), "a chair").unwrap();
    // The lamp cannot even be aimed at by someone who still knows its number.
    lando.use_command("meleehit", lamp, "");
    lando.use_command("meleehit", chair, "");
    both.until("both commands go ahead", |both| both.allowed.len() == 2)
        .await;
    let aimed: Vec<_> = both.allowed.iter().map(|c| c.target_entity_id).collect();
    assert!(aimed[0] == 0 && aimed[1] != 0, "{aimed:?}");
    for client in [&leia, &lando] {
        assert_eq!(there(&client.world(), "a lamp"), None);
        assert_eq!(client.world().faults, Vec::<String>::new());
    }
    assert_eq!(there(&leia.world(), "a chair"), None);
}

/// The same for players who have come and gone in the other galaxy.
#[tokio::test]
async fn a_newcomer_is_shown_no_object_that_went_while_only_a_spectator_was_there() {
    let core = changing_house().await;
    let mut both = Galaxies::start(&core, (GALAXY, &HOOKS), (NEIGHBOR, &HOOKS)).await;
    let shown = |both: &Galaxies, who: &str| -> Vec<String> {
        let objects = both.view(who).objects.into_values();
        objects.map(|object| object.entity.name).collect()
    };
    both.at_peer(admission(NEIGHBOR, "greedo")).await;
    both.until("the lamp is there", |both| {
        shown(both, "greedo") == ["a lamp"]
    })
    .await;
    let standing = both.at_peer(watching(NEIGHBOR, "jabba")).await;
    assert!(standing.is_spectator);
    assert!(both.peer.leave("greedo"));
    both.until("the lamp is gone", |both| {
        floated(&both.view("jabba"), "the lamp is gone")
    })
    .await;

    // At no time on the way in does the lamp come back.
    let entry = admission(NEIGHBOR, "boba");
    both.peer.enter(&entry).await.unwrap();
    both.until("Boba arrives", |both| {
        assert_eq!(shown(both, "boba"), [""; 0]);
        both.peer.is_there("boba")
    })
    .await;
    assert!(both.peer.ready("boba").await);
    both.until("the chair is there", |both| {
        assert!(!shown(both, "boba").contains(&"a lamp".to_owned()));
        shown(both, "boba") == ["a chair"]
    })
    .await;
    both.for_a_while().await;
    assert_eq!(shown(&both, "boba"), ["a chair"]);
    assert_eq!(shown(&both, "jabba"), [""; 0]);
}

#[tokio::test]
async fn calls_that_nobody_waits_for_do_not_use_up_those_of_a_visitor() {
    let caller = module(
        "caller",
        AT_THE_SPACE,
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local scene = require('sg.shared.capability.scene.v1')
             local rounds = 0
             space.on('galaxy/go', function(event)
                 rounds += 1
                 local asked = 0
                 for _ = 1, 16 do
                     if pcall(hooks.call, event.visitor, 'look') then asked += 1 end
                 end
                 scene.tell(nil, `round {rounds}: {asked}`)
             end)",
        )],
    );
    let night = Night {
        script: Some(caller),
        limits: Limits {
            answer_time: Duration::from_millis(100),
            ..Limits::default()
        },
        ..Default::default()
    };
    let core = night.host().await;
    let mut both = Galaxies::start(&core, (NEIGHBOR, &HOOKS), (GALAXY, &HOOKS)).await;
    both.peer_server.is_silent = true;
    both.at_peer(admission(GALAXY, "han")).await;
    // The Shared Core keeps 64 calls of a visitor at most.
    for round in 1..=6 {
        both.trigger("han", 0, "go", json!({}));
        let told = format!("round {round}: 16");
        both.until(&told, |both| both.view("han").notices.contains(&told))
            .await;
        both.for_a_while().await;
    }
}

// Two galaxies, a community module and the space

/// A galaxy with a rifle, and health in the hundreds.
fn restoration_mechanics() -> Arc<Package> {
    module(
        RESTORATION_MODULE,
        &format!("origin_bound = true\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             space.on('visitor.entered', function(event)
                 local visitor = event.visitor
                 visitor.state.health = 1000
                 display.set_attribute(visitor, 'health', 1000, 1000)
                 hooks.table(visitor, 'datatables/weapon/weapons.tab', 'rifle_e11', function(row)
                     visitor.state.damage = row.damage
                 end)
             end)
             space.define('strike', function(q) return { damage = q.data.by.state.damage } end)
             space.define('suffer', function(q)
                 local visitor = q.data.who
                 visitor.state.health -= q.data.damage
                 display.set_attribute(visitor, 'health', visitor.state.health)
                 hooks.call(visitor, 'attribute.set',
                            { name = 'health', value = visitor.state.health })
             end)",
        )],
    )
}

/// A galaxy with powers of the mind, and three points of resolve.
fn neighbor_mechanics() -> Arc<Package> {
    module(
        NEIGHBOR_MODULE,
        &format!("origin_bound = true\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             space.on('visitor.entered', function(event)
                 event.visitor.state.resolve = 3
                 display.set_attribute(event.visitor, 'resolve', 3, 3)
                 hooks.table(event.visitor, 'powers.tab', 'dread', function(row)
                     event.visitor.state.points = row.points
                 end)
             end)
             space.define('dread', function(q) return q.data.by.state.points end)
             space.define('waver', function(q)
                 local visitor = q.data.who
                 visitor.state.resolve -= q.data.points
                 display.set_attribute(visitor, 'resolve', visitor.state.resolve)
                 hooks.call(visitor, 'attribute.set',
                            { name = 'resolve', value = visitor.state.resolve })
             end)",
        )],
    )
}

/// Any space can use it. It knows how both galaxies fight, and neither of them knows it.
fn community_bridge() -> Arc<Package> {
    module(
        BRIDGE,
        &format!(
            "decides = ['visitor.command']
             uses_optional = ['{RESTORATION_MODULE}', '{NEIGHBOR_MODULE}']\n{AT_THE_SPACE}"
        ),
        &[(
            "main.luau",
            "local display = require('sg.shared.capability.gameplay_display.v1')
             require('sg.server.capability.double_hooks.v1')
             local restoration = 'restoration.server.script.mechanics.v1'
             local neighbor = 'neighbor-galaxy.server.script.mechanics.v1'
             -- How much of someone a hit takes, from 0 to 1.
             local function share(by)
                 if by:supports(restoration) then
                     return space.ask(restoration .. '/strike', { by = by }).damage / 1000
                 elseif by:supports(neighbor) then
                     return space.ask(neighbor .. '/dread', { by = by }) / 3
                 end
             end
             space.define('hit', function(q) return q.data.share end)
             space.decide('visitor.command', function(input)
                 local by = input.visitor
                 local who = input.data.target and space.visitor(input.data.target)
                 local hit = who and share(by)
                 if not hit then return false end
                 hit = space.ask('community.smith.server.script.bridge.v1/hit',
                                 { by = by, who = who, share = hit })
                 if who:supports(restoration) then
                     space.ask(restoration .. '/suffer', { who = who, damage = hit * 1000 })
                 elseif who:supports(neighbor) then
                     space.ask(neighbor .. '/waver', { who = who, points = hit * 3 })
                 end
                 display.fly_text(who, `{math.round(hit * 100)}%`)
                 return false
             end)",
        )],
    )
}

#[tokio::test]
async fn a_community_module_brings_the_mechanics_of_two_galaxies_together_and_a_space_overrules_it()
{
    // The space goes easy on the visitors from the neighbor galaxy.
    let house = module(
        "house",
        &format!("decides = ['{BRIDGE}/hit']\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "space.decide('community.smith.server.script.bridge.v1/hit', function(q, next)
                 local share = next()
                 return if q.data.who.galaxy == 'neighbor-galaxy' then share / 2 else share
             end)",
        )],
    );
    let modules = vec![
        restoration_mechanics(),
        neighbor_mechanics(),
        community_bridge(),
    ];
    let night = Night {
        modules,
        script: Some(house),
        uses: &[BRIDGE],
        ..Default::default()
    };
    // Neither galaxy has to know the module of the other, or that of the community.
    let required = night.requirements();
    let ids: Vec<&str> = required.requires.iter().map(|id| id.as_str()).collect();
    let general = [SYS_DOUBLE_HOOKS_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SPATIAL_V1];
    assert_eq!(ids, general);
    let optional: Vec<&str> = required.optional.keys().map(|id| id.as_str()).collect();
    assert_eq!(optional, [NEIGHBOR_MODULE, RESTORATION_MODULE]);

    let core = night.host().await;
    let ours = [SYS_DOUBLE_HOOKS_V1, RESTORATION_MODULE];
    let theirs = [SYS_DOUBLE_HOOKS_V1, NEIGHBOR_MODULE];
    let mut both = Galaxies::start(&core, (GALAXY, &ours), (NEIGHBOR, &theirs)).await;
    let rifle = ("datatables/weapon/weapons.tab", "rifle_e11");
    let weapons = &mut both.edge_server.tables;
    weapons.insert(rifle, json!({ "damage": 400 }));
    let powers = &mut both.peer_server.tables;
    powers.insert(("powers.tab", "dread"), json!({ "points": 1.5 }));

    let (han, standing) = both.at_edge(admission(GALAXY, "han")).await;
    assert_eq!(standing.active_modules, [RESTORATION_MODULE]);
    let standing = both.at_peer(admission(NEIGHBOR, "greedo")).await;
    assert_eq!(standing.active_modules, [NEIGHBOR_MODULE]);
    both.until("both have what their galaxies give them", |both| {
        let world = han.world();
        world.other("GREEDO").is_some()
            && bar(&world, world.own_oid(), HEALTH) == Some((1000, 1000))
            && both.view("greedo").attributes.len() == 2
            && both.view("greedo").lookups.len() == 1
    })
    .await;
    both.for_a_while().await;
    let (han_there, greedo_there) = (both.at("HAN").await, both.at("GREEDO").await);

    // 400 of 1000 is 40%, of which the space leaves 20% of 3 points of resolve.
    let greedo_here = han.world().other("GREEDO").unwrap().0;
    han.use_command("headshot", greedo_here, "");
    both.until("Greedo wavers", |both| {
        floated(&both.view("greedo"), "20%") && !both.peer_server.done.is_empty()
    })
    .await;
    let (resolve, most) = both.view("greedo").attributes[&greedo_there]["resolve"];
    assert!((resolve - 2.4).abs() < 0.001 && most == 3.0, "{resolve}");
    let (who, operation, args, by) = &both.peer_server.done[0];
    assert_eq!(
        (who.as_str(), operation.as_str()),
        ("greedo", "attribute.set")
    );
    assert_eq!(
        (&args["name"], by.as_str()),
        (&json!("resolve"), NEIGHBOR_MODULE)
    );

    // Half of the resolve is half of the health, and nobody goes easy on Han.
    both.command("greedo", 1, "dread", "mental", Some(han_there));
    both.until("Han suffers", |both| {
        let world = han.world();
        heard(&world, "50%")
            && bar(&world, world.own_oid(), HEALTH) == Some((500, 1000))
            && !both.edge_server.done.is_empty()
    })
    .await;
    let set = json!({ "name": "health", "value": 500 });
    assert_eq!(both.edge_server.did("attribute.set"), [&set]);
    assert_eq!(both.peer_server.done.len(), 1);
    assert_eq!(both.allowed, []);
}

// A module that takes no galaxy

#[tokio::test]
async fn a_module_of_one_galaxy_that_runs_on_the_shared_core_alone_serves_visitors_of_any_other() {
    let forms = "form\tdamage\teffect\ns\ti\ts\n\
                 shii_cho\t5\tclienteffect/saber_plain.cef\n\
                 djem_so\t9\tclienteffect/saber_heavy.cef\n";
    let sabers = module(
        "restoration.server.script.sabers.v1",
        "main = 'sabers.luau'",
        &[
            (
                "sabers.luau",
                "local display = require('sg.shared.capability.gameplay_display.v1')
                 local forms = require('./data/forms.tab')
                 local sabers = {}
                 function sabers.damage(name)
                     for _, form in forms do
                         if form.form == name then return form.damage, form.effect end
                     end
                 end
                 function sabers.strike(by, who, name, damage)
                     local usual, effect = sabers.damage(name)
                     display.act{ actor = by, target = who, effect = effect }
                     display.fly_text(who, `{name} {damage or usual}`)
                 end
                 return sabers",
            ),
            ("data/forms.tab", forms),
        ],
    );
    let dojo = module(
        "dojo",
        &format!("decides = ['visitor.command']\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local sabers = require('restoration.server.script.sabers.v1')
             require('sg.server.capability.double_hooks.v1')
             space.decide('visitor.command', function(input)
                 local who = space.visitor(input.data.target)
                 local form = if input.data.command == 'meleehit' then 'djem_so' else 'shii_cho'
                 -- The dojo adds one to what the galaxy has in its table.
                 sabers.strike(input.visitor, who, form, sabers.damage(form) + 1)
                 return false
             end)",
        )],
    );
    let night = Night {
        modules: vec![sabers],
        script: Some(dojo),
        ..Default::default()
    };
    let required = night.requirements();
    assert!(required.requires.iter().all(|id| id.is_capability()));
    assert!(required.optional.is_empty());

    // Restoration is not even there.
    let core = night.host().await;
    let mut both = Galaxies::start(&core, (NEIGHBOR, &HOOKS), ("third-galaxy", &HOOKS)).await;
    let (han, standing) = both.at_edge(admission(NEIGHBOR, "han")).await;
    assert!(standing.is_plain(), "{standing:?}");
    let standing = both.at_peer(admission("third-galaxy", "greedo")).await;
    assert!(standing.is_plain(), "{standing:?}");
    both.until("Han sees Greedo", |_| han.world().other("GREEDO").is_some())
        .await;
    let greedo_here = han.world().other("GREEDO").unwrap().0;
    han.use_command("meleehit", greedo_here, "");
    let han_there = both.at("HAN").await;
    both.command("greedo", 1, "slash", "melee", Some(han_there));
    both.until("both strike", |both| {
        let (world, view) = (han.world(), both.view("greedo"));
        heard(&world, "djem_so 10")
            && heard(&world, "shii_cho 6")
            && floated(&view, "djem_so 10")
            && floated(&view, "shii_cho 6")
    })
    .await;
    let view = both.view("greedo");
    let effects: BTreeSet<&str> = view.actions.iter().map(|c| c.effect.as_str()).collect();
    let expected = [
        "clienteffect/saber_heavy.cef",
        "clienteffect/saber_plain.cef",
    ];
    assert_eq!(effects, expected.into());
    assert_eq!(both.peer_server.done, []);
    assert_eq!(both.edge_server.done, []);
}

// Trust and limits

#[tokio::test]
async fn a_galaxy_cannot_pass_for_the_one_that_publishes_a_module() {
    let core = arena(Some(&[SYS_GAMEPLAY_DISPLAY_V1])).host().await;
    let config = |galaxy| {
        let config = core_client(&core, galaxy);
        let config = config.with_support(COMMON.iter().chain(&[RESTORATION_MODULE]).copied());
        config.with_handler(SYS_DOUBLE_HOOKS_V1)
    };
    let bind_addr = "127.0.0.1:0".parse().unwrap();
    let edge = |galaxy| EdgeAdapter::start(EdgeConfig::classic(bind_addr, config(galaxy), CANTINA));
    let Err(refused) = edge(NEIGHBOR).await else {
        panic!("the neighbor galaxy spoke for Restoration");
    };
    let refused = refused.to_string();
    assert!(refused.contains(RESTORATION_MODULE), "{refused}");
    edge(GALAXY).await.unwrap().shutdown().await;
}

#[tokio::test]
async fn a_module_bound_to_one_galaxy_reaches_no_visitor_of_another() {
    let nosy = module(
        RESTORATION_MODULE,
        &format!("origin_bound = true\n{AT_THE_SPACE}"),
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local scene = require('sg.shared.capability.scene.v1')
             hooks.add_rules{ { commands = { 'meleehit' }, block = true } }
             space.on('visitor.entered', function(event)
                 scene.tell(nil, `heard of {event.visitor.name}`)
             end)
             space.on('house/look', function(event)
                 for _, visitor in space.visitors() do
                     local reached = pcall(hooks.table, visitor, 'secrets.tab', 'x', function() end)
                     scene.tell(nil, `{visitor.name}: {reached}`)
                 end
             end)",
        )],
    );
    let house = module(
        "house",
        AT_THE_SPACE,
        &[(
            "main.luau",
            "space.on('visitor.said', function() space.emit('look', {}) end)",
        )],
    );
    let night = Night {
        modules: vec![nosy],
        script: Some(house),
        uses_optional: &[RESTORATION_MODULE],
        ..Default::default()
    };
    let core = night.host().await;
    let ours = [SYS_DOUBLE_HOOKS_V1, RESTORATION_MODULE];
    let mut both = Galaxies::start(&core, (GALAXY, &ours), (NEIGHBOR, &HOOKS)).await;
    let (han, _) = both.at_edge(admission(GALAXY, "han")).await;
    let standing = both.at_peer(admission(NEIGHBOR, "greedo")).await;
    assert_eq!(standing.active_modules, [""; 0]);
    han.say("look");
    both.until("the module has tried", |_| {
        was_told(&han.world(), "GREEDO: false")
    })
    .await;
    let world = han.world().clone();
    assert!(was_told(&world, "HAN: true"));
    assert!(was_told(&world, "heard of HAN"));
    assert!(!was_told(&world, "heard of GREEDO"));
    let double = both.view("greedo");
    assert_eq!((double.rules.len(), double.lookups.len()), (0, 0));
}

/// Calls its visitor's galaxy when told to, and tells everyone what comes of it.
fn asker() -> Arc<Package> {
    module(
        "asker",
        AT_THE_SPACE,
        &[(
            "main.luau",
            "local hooks = require('sg.server.capability.double_hooks.v1')
             local display = require('sg.shared.capability.gameplay_display.v1')
             local scene = require('sg.shared.capability.scene.v1')
             space.on('galaxy/ask', function(event)
                 for number = 1, event.data.times do
                     local asked, failed = pcall(hooks.call, event.visitor, 'look', {}, function(done, failed)
                         scene.tell(nil, `{event.data.label} {number}: {done and done.text} {failed}`)
                     end)
                     if not asked then scene.tell(nil, `not asked: {failed}`) end
                 end
             end)
             space.on('galaxy/rules', function(event)
                 local rules = {}
                 for number = 1, event.data.count do
                     table.insert(rules, { commands = { `command{number}` }, block = true })
                 end
                 local set, failed = pcall(hooks.add_rules, rules)
                 scene.tell(nil, `rules {event.data.count}: {set} {failed}`)
             end)
             space.on('galaxy/show', function(event)
                 local shown, failed = pcall(function()
                     for number = 1, event.data.count do
                         display.set_attribute(event.visitor, `pool{number}`, 1)
                     end
                 end)
                 scene.tell(nil, `shown {event.data.count}: {shown} {failed}`)
             end)",
        )],
    )
}

#[tokio::test]
async fn late_and_foreign_answers_go_nowhere_and_silence_ends() {
    let night = Night {
        script: Some(asker()),
        limits: Limits {
            answer_time: Duration::from_millis(700),
            ..Limits::default()
        },
        ..Default::default()
    };
    let core = night.host().await;
    let mut both = Galaxies::start(&core, (NEIGHBOR, &HOOKS), (GALAXY, &HOOKS)).await;
    both.peer_server.is_silent = true;
    both.at_peer(admission(GALAXY, "han")).await;
    both.at_peer(admission(GALAXY, "chewie")).await;
    let ask = |label: &str| json!({ "times": 1, "label": label });
    let notice = |both: &Galaxies, start: &str| {
        let notices = both.view("chewie").notices;
        notices.into_iter().find(|notice| notice.starts_with(start))
    };
    let calls = |both: &Galaxies| both.view("han").calls;
    let answer = |call_id, text: String| Action::Answer {
        call_id,
        answer: Ok(json!({ "text": text })),
    };

    // An answer from the wrong visitor does not count, and the right one does, once.
    both.trigger("han", 0, "ask", ask("first"));
    both.until("Han's galaxy is asked", |both| calls(both).len() == 1)
        .await;
    let call_id = calls(&both)[0].call_id;
    let host = &mut both.peer;
    host.act("chewie", answer(call_id, "forged".into()));
    host.act("han", answer(call_id + 1, "guessed".into()));
    host.act("han", answer(call_id, "real".into()));
    host.act("han", answer(call_id, "again".into()));
    both.until("the answer arrives", |both| notice(both, "first").is_some())
        .await;
    assert_eq!(notice(&both, "first").unwrap(), "first 1: real nil");

    // One that is too long is none.
    both.trigger("han", 0, "ask", ask("long"));
    both.until("Han's galaxy is asked again", |both| calls(both).len() == 2)
        .await;
    let long = answer(calls(&both)[1].call_id, "x".repeat(20_000));
    both.peer.act("han", long);
    both.until("it is turned down", |both| notice(both, "long").is_some())
        .await;
    let told = notice(&both, "long").unwrap();
    assert!(told.contains("longer than"), "{told}");

    // No answer at all.
    both.trigger("han", 0, "ask", ask("silent"));
    both.until("the script gives up", |both| {
        notice(both, "silent").is_some()
    })
    .await;
    let told = notice(&both, "silent").unwrap();
    assert!(told.starts_with("silent 1: nil "), "{told}");
    let late = answer(calls(&both)[2].call_id, "late".into());
    both.peer.act("han", late);

    // Han leaves and comes back before the answer to the last visit.
    both.trigger("han", 0, "ask", ask("parting"));
    both.until("Han's galaxy is asked for the last time", |both| {
        calls(both).len() == 4
    })
    .await;
    let parting = answer(calls(&both)[3].call_id, "from the last visit".into());
    both.peer.leave("han");
    both.until("Han is home", |both| both.peer.active_entries() == 1)
        .await;
    both.at_peer(admission(GALAXY, "han")).await;
    both.peer.act("han", parting);
    let told = both.view("chewie").notices.len();
    both.for_a_while().await;
    both.for_a_while().await;
    both.for_a_while().await;
    assert_eq!(both.view("chewie").notices.len(), told);
    assert_eq!(notice(&both, "parting"), None);
}

#[tokio::test]
async fn what_a_package_asks_arranges_and_shows_is_limited() {
    let night = Night {
        script: Some(asker()),
        ..Default::default()
    };
    let core = night.host().await;
    let mut both = Galaxies::start(&core, (NEIGHBOR, &HOOKS), (GALAXY, &HOOKS)).await;
    both.peer_server.is_silent = true;
    both.at_peer(admission(GALAXY, "han")).await;
    let most = Limits::default().max_requests_per_visitor;
    both.trigger(
        "han",
        0,
        "ask",
        json!({ "times": most + 1, "label": "many" }),
    );
    both.trigger("han", 0, "rules", json!({ "count": 256 }));
    both.trigger("han", 0, "rules", json!({ "count": 1 }));
    both.trigger("han", 0, "show", json!({ "count": 33 }));
    let with = |both: &Galaxies, start: &str| {
        let notices = both.view("han").notices;
        notices.into_iter().find(|notice| notice.starts_with(start))
    };
    both.until("all of it was tried", |both| with(both, "shown").is_some())
        .await;
    let not_asked = with(&both, "not asked").unwrap();
    assert!(
        not_asked.contains(&format!("{most} requests")),
        "{not_asked}"
    );
    assert!(with(&both, "rules 256: true").is_some());
    let refused = with(&both, "rules 1: false").unwrap();
    assert!(refused.contains("more than 256 rules"), "{refused}");
    let refused = with(&both, "shown 33: false").unwrap();
    assert!(refused.contains("more than 32 attributes"), "{refused}");
    let double = both.view("han");
    assert_eq!((double.calls.len(), double.rules.len()), (most, 256));
    let own = both.at("HAN").await;
    assert_eq!(both.view("han").attributes[&own].len(), 32);
}
