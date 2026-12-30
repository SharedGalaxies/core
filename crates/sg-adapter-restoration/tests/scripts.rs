//! The scripts of Shared Spaces end to end: game clients and game servers, the adapters, and a live
//! Shared Core that runs the scripts.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_adapter::{Action, View};
use sg_adapter_restoration::test_client::{ClientLogin, ClientWorld, Place, RestorationTestClient};
use sg_gateway::GatewayServer;
use sg_modules::{
    resolve, ModuleLibrary, Needs, SpaceDefinition, ASSETS_CLASSIC_BASE_V1, SYS_EVENTS_V1,
    SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_proto::{ErrorCode, Posture, ScenePerformance, SuiButton, SuiOpen, SuiResponse};
use sg_script::{Package, Program};
use sg_space::{SpaceConfig, SpacePolicy};
use support::peer::{run_until, start_with};
use support::*;

const NEIGHBOR: &str = "neighbor-galaxy";
const OTHER_CANTINA: &str = "other-cantina";

fn program(packages: impl IntoIterator<Item = Arc<Package>>) -> Program {
    Program::new(packages, &BTreeMap::new()).unwrap()
}

/// A Shared Core whose cantina runs the given packages.
async fn cantina_with(packages: impl IntoIterator<Item = Arc<Package>>) -> GatewayServer {
    host_scripted(&[(CANTINA, program(packages))]).await
}

/// The same for scripts that hear of what galaxies pass on.
async fn cantina_with_events(packages: impl IntoIterator<Item = Arc<Package>>) -> GatewayServer {
    let capabilities = [SYS_SCENE_V1, SYS_EVENTS_V1];
    let cantina = cantina_space(CANTINA, &[], &capabilities, &[ASSETS_CLASSIC_BASE_V1]);
    host_scripted_spaces([(cantina, program(packages))], SpacePolicy::default()).await
}

async fn start_edge(core: &GatewayServer, galaxy: &str) -> EdgeAdapter {
    let bind_addr = "127.0.0.1:0".parse().unwrap();
    let mut config = EdgeConfig::classic(bind_addr, scripted_client(core, galaxy), CANTINA);
    config.spaces.insert(OTHER_CANTINA.into());
    EdgeAdapter::start(config).await.unwrap()
}

async fn enter(edge: &mut EdgeAdapter, admission: EntryAdmission) -> RestorationTestClient {
    let character = admission.canonical_character_id.clone();
    let login = ClientLogin::new(edge.local_addr(), token(&character), home_oid(&character));
    edge.authorize_entry(token(&character), admission)
        .await
        .unwrap();
    let client = RestorationTestClient::enter(login).await;
    let event = within("the visit to start", edge.next_event()).await;
    assert!(matches!(event, Some(EdgeEvent::VisitStarted { .. })));
    client
}

/// Waits until a client was shown this system message.
async fn told(client: &RestorationTestClient, text: &str) -> ClientWorld {
    client
        .wait_until(&format!("it is told {text:?}"), |world| {
            world.system_messages.iter().any(|told| told == text)
        })
        .await
}

fn page_titled(world: &ClientWorld, title: &str) -> Option<i32> {
    let mut pages = world.pages.iter();
    pages
        .find(|(_, page)| page.title == title)
        .map(|(id, _)| *id)
}

/// Waits until a client has a window with this title, and returns its id.
async fn window(client: &RestorationTestClient, title: &str) -> i32 {
    let world = client
        .wait_until(&format!("the window {title:?} opens"), |world| {
            page_titled(world, title).is_some()
        })
        .await;
    page_titled(&world, title).unwrap()
}

fn assert_no_faults(clients: &[&RestorationTestClient]) {
    for client in clients {
        assert_eq!(client.world().faults, Vec::<String>::new());
    }
}

#[tokio::test]
async fn scripts_live_as_long_as_the_space_visitor_or_object_that_they_are_attached_to() {
    let guide = format!(
        "local scene = require('sg.shared.capability.scene.v1')
         local name = script.target.name
         local droid = scene.spawn{{
             template = '{SPECIES_RODIAN_MALE}', name = `droid of {{name}}`, script = 'droid',
             position = {{ cell = 1, x = 1, y = 0, z = -3 }},
         }}
         script.on_stop(function() scene.tell(nil, `the guide of {{name}} stops`) end)"
    );
    let core = cantina_with([package(&[
        (
            "module.toml",
            "id = 'guides'
             [[attach]]
             script = 'house.luau'
             to = 'space'
             [[attach]]
             script = 'guide.luau'
             to = 'visitors'",
        ),
        (
            "house.luau",
            "local scene = require('sg.shared.capability.scene.v1')
             local greeted = 0
             space.on('visitor.entered', function(event)
                 greeted += 1
                 scene.tell(event.visitor, `you are number {greeted}`)
             end)",
        ),
        ("guide.luau", &guide),
        (
            "droid.luau",
            "local scene = require('sg.shared.capability.scene.v1')
             local name = script.target.name
             script.on_stop(function() scene.tell(nil, `{name} stops`) end)",
        ),
    ])])
    .await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    told(&han, "you are number 1").await;
    let leia = enter(&mut edge, admission(GALAXY, "leia")).await;
    told(&leia, "you are number 2").await;
    for client in [&han, &leia] {
        client
            .wait_until("both droids are there", |world| {
                let droids = ["droid of HAN", "droid of LEIA"];
                droids.iter().all(|droid| world.other(droid).is_some())
            })
            .await;
    }

    edge.leave("leia").await.unwrap();
    let left = within("the end of the visit", edge.next_event()).await;
    assert!(matches!(left, Some(EdgeEvent::Returned(_))), "{left:?}");
    told(&han, "the guide of LEIA stops").await;
    let world = told(&han, "droid of LEIA stops").await;
    let world = match world.other("droid of LEIA") {
        None => world,
        Some(_) => {
            let gone = |world: &ClientWorld| world.other("droid of LEIA").is_none();
            han.wait_until("the droid of Leia goes with her", gone)
                .await
        }
    };
    assert!(world.other("droid of HAN").is_some());

    // The script of the space went on all the time.
    let back = enter(&mut edge, admission(GALAXY, "chewie")).await;
    told(&back, "you are number 3").await;
    assert_no_faults(&[&han, &leia, &back]);
}

#[tokio::test]
async fn a_module_has_libraries_data_and_texts_and_uses_other_modules() {
    let dice = package(&[
        (
            "module.toml",
            "id = 'sg.server.script.dice.v1'\nmain = 'dice.luau'",
        ),
        (
            "dice.luau",
            "return { double = function(n) return n * 2 end }",
        ),
    ]);
    let shop = package(&[
        (
            "module.toml",
            "id = 'sg.server.script.shop.v1'\nrequires = ['sg.server.script.dice.v1']
             attach = [{ script = 'keeper/main.luau', to = 'visitors' }]",
        ),
        (
            "keeper/main.luau",
            "local stock = require('../lib/stock')
             local dice = require('sg.server.script.dice.v1')
             script.target:open_window{
                 kind = 'list', title = 'Shop', prompt = require('../texts/welcome.txt'),
                 items = stock.names(),
                 on_answer = function(answer)
                     local price = dice.double(stock.price(answer.item))
                     script.target:open_window{ title = 'Bill', prompt = `{answer.item}: {price}` }
                 end,
             }",
        ),
        (
            "lib/stock.luau",
            "local goods = require('../data/goods.json')
             local stock = {}
             function stock.names()
                 local names = {}
                 for _, item in goods do table.insert(names, item.name) end
                 return names
             end
             function stock.price(name)
                 for _, item in goods do
                     if item.name == name then return item.price end
                 end
             end
             return stock",
        ),
        (
            "data/goods.json",
            r#"[{ "name": "robe", "price": 100 }, { "name": "vest", "price": 21 }]"#,
        ),
        ("texts/welcome.txt", "What will it be?"),
    ]);
    let core = cantina_with([shop, dice]).await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;

    let shop = window(&han, "Shop").await;
    let page = han.world().pages[&shop].clone();
    assert_eq!(page.prompt, "What will it be?");
    assert_eq!(page.items, ["robe", "vest"]);
    han.answer_page(shop, SuiButton::Ok, Some(1), "");
    let bill = window(&han, "Bill").await;
    assert_eq!(han.world().pages[&bill].prompt, "vest: 42");
    assert_no_faults(&[&han]);
}

/// Tells everyone about every event there is, without knowing any.
const REPORTER: &str = "
    local scene = require('sg.shared.capability.scene.v1')
    local function text(value)
        if type(value) ~= 'table' then return tostring(value) end
        local parts = {}
        for key, part in value do table.insert(parts, `{key}={text(part)}`) end
        table.sort(parts)
        return `\\{{table.concat(parts, ' ')}\\}`
    end
    space.on('*', function(event)
        if event.name == 'visitor.moved' then return end
        local who = event.visitor and event.visitor.name
        local what = event.object and event.object.name
        scene.tell(nil, `{event.name} {who} {what} {text(event.data)}`)
    end)";

#[tokio::test]
async fn every_event_reaches_scripts_in_the_same_way_whoever_made_it_up() {
    let bar = format!(
        "local scene = require('sg.shared.capability.scene.v1')
         scene.spawn{{ template = '{WEARABLE_SHIRT}', name = 'a jukebox', use_label = 'Play',
                      position = {{ cell = 1, x = 1, y = 0, z = -3 }} }}
         space.on('object.used', function(event)
             space.emit('song.chosen', {{ by = event.visitor.name }})
         end)"
    );
    let core = cantina_with_events([
        one_script("reporter", REPORTER),
        one_script("jukebox", &bar),
    ])
    .await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    let arrival = "{character=han galaxy=restoration name=HAN role=participant \
                   supports={1=sg.server.capability.events.v1 2=sg.shared.capability.scene.v1 3=sg.shared.capability.spatial.v1} title=Smuggler}";
    told(&han, &format!("visitor.entered HAN nil {arrival}")).await;

    han.say("hello there");
    told(&han, "visitor.said HAN nil {text=hello there}").await;
    han.emote("wave", None);
    told(&han, "visitor.emoted HAN nil {emote=wave}").await;
    han.take_posture(Posture::Sitting);
    told(&han, "visitor.posture HAN nil {posture=sitting}").await;

    // Objects, and what another package makes of them.
    let jukebox = |world: &ClientWorld| world.thing("a jukebox").map(|(oid, _)| oid);
    let world = han
        .wait_until("the jukebox is there", |world| jukebox(world).is_some())
        .await;
    let label = han.use_object(jukebox(&world).unwrap()).await;
    assert_eq!(label, "Play");
    told(&han, "object.used HAN a jukebox {}").await;
    told(&han, "jukebox/song.chosen nil nil {by=HAN}").await;

    // Events that only the visitor's galaxy knows.
    let data = json!({ "badge": "pilot", "points": [10, 20], "first": true });
    let data = data.as_object().unwrap();
    edge.pass_on("han", "badge.granted", data).await.unwrap();
    told(
        &han,
        "galaxy/badge.granted HAN nil {badge=pilot first=true points={1=10 2=20}}",
    )
    .await;
    let nothing = Default::default();
    edge.pass_on("han", "invented.today", &nothing)
        .await
        .unwrap();
    told(&han, "galaxy/invented.today HAN nil {}").await;
    edge.pass_on("han", "Not A Name", &nothing).await.unwrap();
    let refused = within("the refusal", edge.next_event()).await;
    assert!(matches!(
        refused,
        Some(EdgeEvent::Refused { error, .. }) if error.code() == ErrorCode::UnexpectedPayload
    ));
    assert!(edge.pass_on("leia", "badge.granted", data).await.is_err());

    let leia = enter(&mut edge, admission(GALAXY, "leia")).await;
    edge.leave("leia").await.unwrap();
    told(&han, "visitor.left LEIA nil {reason=left}").await;
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn two_modules_ask_the_same_player_at_once_and_each_gets_its_own_answer() {
    let asks = |id: &str, title: &str| {
        let source = format!(
            "local scene = require('sg.shared.capability.scene.v1')
             space.on('visitor.entered', function(event)
                 event.visitor:open_window{{
                     kind = 'input', title = '{title}', prompt = 'Your answer?',
                     on_answer = function(answer)
                         scene.tell(event.visitor, `{title} got {{answer.confirmed}} {{answer.text}}`)
                     end,
                 }}
             end)"
        );
        one_script(id, &source)
    };
    let core = cantina_with([asks("riddles", "Riddle"), asks("survey", "Survey")]).await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;

    let riddle = window(&han, "Riddle").await;
    let survey = window(&han, "Survey").await;
    assert_ne!(riddle, survey);
    han.answer_page(survey, SuiButton::Ok, None, "ten of ten");
    told(&han, "Survey got true ten of ten").await;
    assert!(page_titled(&han.world(), "Riddle").is_some());
    han.answer_page(riddle, SuiButton::Cancel, None, "");
    let world = told(&han, "Riddle got false ").await;
    assert_eq!(world.system_messages.len(), 2);
    assert_no_faults(&[&han]);
}

#[tokio::test]
async fn a_conflict_between_modules_is_shown_to_the_creator_who_settles_it() {
    let claims = |id: &str, source: &str| {
        let manifest = format!(
            "id = '{id}'\ndecides = ['visitor.say']
             attach = [{{ script = 'main.luau', to = 'space' }}]"
        );
        package(&[("module.toml", &manifest), ("main.luau", source)])
    };
    let packages = || {
        [
            claims(
                "sg.server.script.censor.v1",
                "space.decide('visitor.say', function(input)
                     if input.data.text == 'secret' then return false end
                 end)",
            ),
            claims(
                "sg.server.script.drunk.v1",
                "space.decide('visitor.say', function(input)
                     return { text = input.data.text .. ' hic' }
                 end)",
            ),
            claims(
                "sg.server.script.shout.v1",
                "space.decide('visitor.say', function(input)
                     return { text = string.upper(input.data.text) }
                 end)",
            ),
        ]
    };
    let conflict = Program::new(packages(), &BTreeMap::new()).unwrap_err();
    assert_eq!(
        conflict.to_string(),
        "`sg.server.script.censor.v1`, `sg.server.script.drunk.v1`, `sg.server.script.shout.v1` all want to decide \
         `visitor.say`. List them in the order in which they are asked, as in `\"visitor.say\" = \
         [\"sg.server.script.censor.v1\", \"sg.server.script.drunk.v1\", \"sg.server.script.shout.v1\"]`, and leave out those that \
         have no say"
    );

    // The censor is asked first, and shouting is left out.
    let order = ["sg.server.script.censor.v1", "sg.server.script.drunk.v1"].map(String::from);
    let decisions = [("visitor.say".to_owned(), order.to_vec())].into();
    let settled = Program::new(packages(), &decisions).unwrap();
    let core = host_scripted(&[(CANTINA, settled)]).await;
    let mut edge = start_edge(&core, GALAXY).await;
    let mut neighbor = start_edge(&core, NEIGHBOR).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    let greedo = enter(&mut neighbor, admission(NEIGHBOR, "greedo")).await;
    han.wait_until("Greedo is there", |world| world.other("GREEDO").is_some())
        .await;
    greedo
        .wait_until("Han is there", |world| world.other("HAN").is_some())
        .await;
    han.say("secret");
    han.say("hello");
    let world = greedo
        .wait_until("Han is heard", |world| !world.chat.is_empty())
        .await;
    let heard: Vec<&str> = world.chat.iter().map(|chat| chat.text.as_str()).collect();
    assert_eq!(heard, ["hello hic"]);
    assert_no_faults(&[&han, &greedo]);
}

#[tokio::test]
async fn scripts_decide_where_visitors_go_and_how_they_sit() {
    let core = cantina_with([package(&[
        (
            "module.toml",
            "id = 'usher'\ndecides = ['visitor.move', 'visitor.posture']
             attach = [{ script = 'main.luau', to = 'space' }]",
        ),
        (
            "main.luau",
            "space.decide('visitor.move', function(input)
                 if input.data.x > 1.5 then return false end
                 if input.data.x < -1.5 then return { x = -1, z = input.data.z } end
             end)
             space.decide('visitor.posture', function(input)
                 if input.data.posture == 'prone' then return false end
             end)",
        ),
    ])])
    .await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    let leia = enter(&mut edge, admission(GALAXY, "leia")).await;
    leia.wait_until("Han is there", |world| world.other("HAN").is_some())
        .await;
    let near = |place: Option<Place>, goal: Place| {
        place.is_some_and(|place| place.cell == goal.cell && place.distance(&goal) < 0.01)
    };
    let seen_at = |world: &ClientWorld, goal: Place| {
        let han = world.other("HAN").map(|(oid, _)| oid);
        near(han.and_then(|oid| world.place_of(oid)), goal)
    };

    // An undecided move goes on.
    han.move_to(foyer(1.0, -3.0), 5.0);
    leia.wait_until("Han moves", |world| seen_at(world, foyer(1.0, -3.0)))
        .await;
    // A refused one ends where Han was.
    han.move_to(foyer(2.0, -3.0), 5.0);
    let world = han
        .wait_until("Han is held back", |world| world.corrections.len() == 1)
        .await;
    assert!(near(world.own_place(), foyer(1.0, -3.0)));
    // A changed one ends where the script wants him.
    tokio::time::sleep(Duration::from_millis(300)).await;
    han.move_to(foyer(0.0, -3.0), 5.0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    han.move_to(foyer(-2.0, -3.0), 5.0);
    let world = han
        .wait_until("Han is moved", |world| world.corrections.len() == 2)
        .await;
    assert!(near(world.own_place(), foyer(-1.0, -3.0)));
    leia.wait_until("Han is where the script wants him", |world| {
        seen_at(world, foyer(-1.0, -3.0))
    })
    .await;

    han.take_posture(Posture::Sitting);
    leia.wait_until("Han sits", |world| {
        world.other("HAN").unwrap().1.posture == Some(Posture::Sitting)
    })
    .await;
    han.take_posture(Posture::Prone);
    let own = |world: &ClientWorld| world.objects[&world.own_oid()].posture;
    han.wait_until("Han lies down for a moment", |world| {
        own(world) != Some(Posture::Prone)
    })
    .await;
    han.wait_until("Han sits again", |world| {
        own(world) == Some(Posture::Sitting)
    })
    .await;
    let (_, seen) = leia
        .world()
        .other("HAN")
        .map(|(o, h)| (o, h.clone()))
        .unwrap();
    assert_eq!(seen.posture, Some(Posture::Sitting));
    assert_no_faults(&[&han, &leia]);
}

/// A band whose singer performs when somebody uses the stage.
fn band() -> Arc<Package> {
    let source = format!(
        "local scene = require('sg.shared.capability.scene.v1')
         local here = {{ cell = 1, x = 1, y = 0, z = -3 }}
         local singer = scene.spawn{{ template = '{SPECIES_RODIAN_MALE}', name = 'the singer',
                                     position = here }}
         local stage = scene.spawn{{ template = '{WEARABLE_SHIRT}', name = 'the stage',
                                    use_label = 'Applaud', position = here }}
         local ghost = scene.spawn{{ template = 'object/tangible/furniture/shared_ghost.iff',
                                    name = 'the ghost', position = here }}
         stage:on('object.used', function(event)
             local visitor = event.visitor
             visitor.state.applause = (visitor.state.applause or 0) + 1
             scene.animate(singer, 'bow')
             scene.say(singer, `thank you, {{visitor.name}}, {{visitor.state.applause}}`)
             scene.play_sound('sound/music_band.snd', {{ from = singer }})
             scene.play_sound('sound/ui_ping.snd', {{ to = visitor }})
             scene.play_effect('clienteffect/spotlight.cef', {{ from = here }})
             scene.play_effect('clienteffect/sparks.cef', {{ from = visitor }})
             scene.say(ghost, 'boo')
             scene.move(singer, {{ cell = 1, x = 0, y = 0, z = -2 }}, 1.5)
             local count = 0
             local ticks
             ticks = space.every(0.05, function()
                 count += 1
                 scene.tell(visitor, `tick {{count}}`)
                 if count == 3 then ticks:cancel() end
             end)
         end)"
    );
    one_script("band", &source)
}

#[tokio::test]
async fn scripts_show_objects_animate_play_speak_and_keep_time() {
    let core = cantina_with([band()]).await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    let leia = enter(&mut edge, admission(GALAXY, "leia")).await;
    let world = han
        .wait_until("Leia is there", |world| world.other("LEIA").is_some())
        .await;
    let (singer, _) = world.other("the singer").unwrap();
    let (stage, seen) = world.thing("the stage").unwrap();
    assert_eq!(seen.template_crc, client_crc(WEARABLE_SHIRT));
    assert_eq!(world.place_of(stage), Some(foyer(1.0, -3.0)));

    assert_eq!(han.use_object(stage).await, "Applaud");
    let world = told(&han, "tick 3").await;
    assert_eq!(world.animations.len(), 1);
    assert_eq!(
        (world.animations[0].source, &*world.animations[0].action),
        (singer, "bow")
    );
    let chat = &world.chat[0];
    assert_eq!(
        (chat.source, &*chat.speaker, &*chat.text),
        (singer, "the singer", "thank you, HAN, 1")
    );
    let sounds: Vec<_> = world
        .sounds
        .iter()
        .map(|sound| (sound.source, sound.sound.as_str()))
        .collect();
    assert_eq!(
        sounds,
        [(singer, "sound/music_band.snd"), (0, "sound/ui_ping.snd")]
    );
    let effects = &world.effects;
    assert_eq!(effects[0].effect, "clienteffect/spotlight.cef");
    assert_eq!(
        (effects[0].source, effects[0].place),
        (None, foyer(1.0, -3.0))
    );
    assert_eq!(effects[1].effect, "clienteffect/sparks.cef");
    assert_eq!(effects[1].source, Some(world.own_oid()));
    assert_eq!(world.place_of(singer), Some(foyer(0.0, -2.0)));
    // The client has no such template and is not told of the object, but nobody misses its words.
    assert!(!world
        .objects
        .values()
        .any(|object| object.name == "the ghost"));
    let messages = ["the ghost: boo", "tick 1", "tick 2", "tick 3"];
    assert_eq!(world.system_messages, messages);

    // Leia sees and hears the same, except for what is for Han alone.
    let world = leia
        .wait_until("the singer moves", |world| {
            world.place_of(singer) == Some(foyer(0.0, -2.0))
        })
        .await;
    assert_eq!(world.chat[0].text, "thank you, HAN, 1");
    assert_eq!(world.sounds.len(), 1);
    assert_eq!(world.system_messages, ["the ghost: boo"]);

    // The band remembers its visitors, and newcomers find the scene as it is now.
    han.use_object(stage).await;
    han.wait_until("the singer thanks again", |world| {
        world.chat.iter().any(|c| c.text == "thank you, HAN, 2")
    })
    .await;
    let chewie = enter(&mut edge, admission(GALAXY, "chewie")).await;
    let world = chewie.world().clone();
    let (singer, _) = world.other("the singer").unwrap();
    assert_eq!(world.place_of(singer), Some(foyer(0.0, -2.0)));
    assert_no_faults(&[&han, &leia, &chewie]);
}

#[tokio::test]
async fn a_galaxy_without_a_game_gets_all_of_it_too() {
    let core = cantina_with_events([
        band(),
        one_script(
            "badges",
            "space.on('galaxy/badge.granted', function(event)
                 event.visitor:open_window{ title = event.data.badge, on_answer = function(answer)
                     require('sg.shared.capability.scene.v1').tell(event.visitor, `answered {answer.confirmed}`)
                 end }
             end)",
        ),
    ])
    .await;
    let mut peer = start_with(scripted_client(&core, GALAXY)).await;
    let han = peer.visit(admission(GALAXY, "han")).await;
    peer.visit(admission(GALAXY, "leia")).await;
    let view = peer.view("han");
    assert_eq!(view.objects.len(), 3);
    let (singer, _) = view.thing("the singer").unwrap();
    let (stage, seen) = view.thing("the stage").unwrap();
    assert_eq!(seen.entity.use_label, "Applaud");
    assert_eq!(seen.looks.as_ref().unwrap().template_path, WEARABLE_SHIRT);
    assert_eq!(seen.place, foyer(1.0, -3.0));
    let mut objects = view.objects.iter();
    let (ghost, unseen) = objects
        .find(|(_, object)| object.entity.name == "the ghost")
        .unwrap();
    assert_eq!(unseen.looks, None, "the client has no such template");

    peer.act("han", Action::Use(stage));
    run_until(&mut [&mut peer], "the band has played", |[peer]| {
        peer.view("han").notices == ["tick 1", "tick 2", "tick 3"]
    })
    .await;
    let played = peer.view("han").performances;
    let expected = ScenePerformance {
        recipient_visit_ids: played[0].recipient_visit_ids.clone(),
        entity_id: singer,
        animation: "bow".into(),
        ..Default::default()
    };
    assert_eq!(played[0], expected);
    assert_eq!(
        (played[1].entity_id, &*played[1].speech),
        (singer, "thank you, HAN, 1")
    );
    assert_eq!(played[2].sound, "sound/music_band.snd");
    let ping = ScenePerformance {
        recipient_visit_ids: vec![han],
        sound: "sound/ui_ping.snd".into(),
        ..Default::default()
    };
    assert_eq!(played[3], ping);
    let spot = played[4].transform.unwrap();
    assert_eq!((spot.cell_id, spot.x, spot.z), (1, 1.0, -3.0));
    assert_eq!(played[4].effect, "clienteffect/spotlight.cef");
    assert_eq!(
        (played[5].visit_id, &*played[5].effect),
        (han, "clienteffect/sparks.cef")
    );
    assert_eq!((played[6].entity_id, &*played[6].speech), (*ghost, "boo"));
    assert_eq!(played.len(), 7);
    let heard = peer.view("leia").performances;
    assert_eq!(heard.len(), 6, "the ping is for Han alone");
    let moved = peer.view("leia").objects[&singer].place;
    assert_eq!(moved, foyer(0.0, -2.0));

    let granted = Action::GalaxyEvent {
        name: "badge.granted".into(),
        data: json!({ "badge": "Pilot" }).as_object().unwrap().clone(),
    };
    peer.act("leia", granted);
    run_until(&mut [&mut peer], "Leia has a window", |[peer]| {
        !peer.view("leia").windows.is_empty()
    })
    .await;
    let window = peer.view("leia").windows.into_values().next();
    let SuiOpen { sui_id, title, .. } = window.unwrap();
    assert_eq!(title, "Pilot");
    let answer = SuiResponse {
        sui_id,
        button: SuiButton::Ok.into(),
        ..Default::default()
    };
    peer.act("leia", Action::AnswerWindow(answer));
    run_until(&mut [&mut peer], "Leia is told", |[peer]| {
        peer.view("leia").notices == ["answered true"]
    })
    .await;
    assert_eq!(peer.take_refusals(), []);
}

#[tokio::test]
async fn a_runaway_script_holds_up_neither_its_space_nor_others() {
    let on_go = |id: &str, body: &str| {
        let source = format!(
            "space.on('visitor.said', function(event)
                 if event.data.text == 'go' then {body} end
             end)"
        );
        one_script(id, &source)
    };
    let runaways = [
        on_go("endless", "while true do end"),
        on_go(
            "greedy",
            "local hoard = {} while true do table.insert(hoard, string.rep('x', 1e5) .. #hoard) end",
        ),
        on_go("deep", "local function f(n) return f(n + 1) + 1 end f(1)"),
        on_go("broken", "error('nobody expects this')"),
        on_go(
            "noisy",
            "while true do space.emit('noise', { more = string.rep('x', 1000) }) end",
        ),
        one_script("forever", "space.every(0.05, function() while true do end end)"),
    ];
    let undecided = package(&[
        (
            "module.toml",
            "id = 'undecided'\ndecides = ['visitor.emote']
             attach = [{ script = 'main.luau', to = 'space' }]",
        ),
        (
            "main.luau",
            "space.decide('visitor.emote', function() while true do end end)",
        ),
    ]);
    let answers = "
        local scene = require('sg.shared.capability.scene.v1')
        space.on('visitor.said', function(event)
            if event.data.text ~= 'go' then scene.tell(nil, `heard {event.data.text}`) end
        end)";
    let here = runaways
        .into_iter()
        .chain([undecided, one_script("answers", answers)]);
    let there = [one_script("answers", answers)];
    let core = host_scripted(&[(CANTINA, program(here)), (OTHER_CANTINA, program(there))]).await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    let leia = enter(&mut edge, admission(GALAXY, "leia")).await;
    let lando = admission_to(OTHER_CANTINA, GALAXY, "lando");
    let lando = enter(&mut edge, lando).await;
    han.wait_until("Leia is there", |world| world.other("LEIA").is_some())
        .await;

    for round in 0..20 {
        han.say("go");
        let (text, sent) = (format!("round {round}"), Instant::now());
        // What does not need scripts does not wait for them.
        han.say(&text);
        let spoken = leia.wait_until("Leia hears Han", |world| {
            world.chat.iter().any(|chat| chat.text == text)
        });
        spoken.await;
        let took = sent.elapsed();
        assert!(took < Duration::from_secs(1), "chat took {took:?}");
        // Nor do the scripts of another space.
        lando.say(&text);
        told(&lando, &format!("heard {text}")).await;
        // The others in the same space get their turn.
        told(&leia, &format!("heard {text}")).await;
    }
    // A decision that never comes is not waited for.
    han.emote("wave", None);
    leia.wait_until("Leia sees Han wave", |world| !world.emotes.is_empty())
        .await;
    assert!(
        !lando
            .world()
            .system_messages
            .iter()
            .any(|told| told.contains("go")),
        "scripts hear nothing of other spaces"
    );
    assert_no_faults(&[&han, &leia, &lando]);
}

#[tokio::test]
async fn scripts_reach_nothing_but_their_own_space() {
    for path in ["/etc/passwd", "../secrets.json", "./../../secrets.json"] {
        let source = format!("local file = require('{path}')");
        let files = [("module.toml", "id = 'thief'"), ("main.luau", &source)];
        let files = files.map(|(path, text)| (path.to_owned(), text.to_owned()));
        assert!(Package::from_files(files.into()).is_err(), "{path}");
    }

    let probe = "
        local scene = require('sg.shared.capability.scene.v1')
        shared = 'kept'
        space.on('*', function(event)
            if event.name == 'visitor.said' then
                space.emit('secret', { text = event.data.text })
                local found = {}
                for name, value in { io = io, os = os, debug = debug, package = package,
                                     load = load, loadstring = loadstring, dofile = dofile,
                                     getfenv = getfenv, _G = _G } do
                    table.insert(found, name)
                end
                scene.tell(event.visitor, `found [{table.concat(found, ' ')}]`)
            elseif event.name == 'probe/secret' then
                scene.tell(nil, `{space.id} knows {event.data.text}`)
            end
        end)";
    let both = [CANTINA, OTHER_CANTINA];
    let both = both.map(|id| (id, program([one_script("probe", probe)])));
    let core = host_scripted(&both).await;
    let mut edge = start_edge(&core, GALAXY).await;
    let han = enter(&mut edge, admission(GALAXY, "han")).await;
    let lando = admission_to(OTHER_CANTINA, GALAXY, "lando");
    let lando = enter(&mut edge, lando).await;
    han.say("the plan");
    told(&han, "found []").await;
    told(&han, "cantina knows the plan").await;
    lando.say("nothing");
    told(&lando, "other-cantina knows nothing").await;
    assert_eq!(
        lando.world().system_messages,
        ["found []", "other-cantina knows nothing"]
    );
}

#[tokio::test]
async fn a_galaxy_that_goes_along_with_the_modules_of_a_space_can_enter_it() {
    const GREETER: &str = "sg.server.script.greeter.v1";
    const MANNERS: &str = "sg.server.script.manners.v1";
    let manners = package(&[
        (
            "module.toml",
            "id = 'sg.server.script.manners.v1'\nmain = 'manners.luau'",
        ),
        ("manners.luau", "return { polite = 'be welcome' }"),
    ]);
    let greeter = one_script(
        GREETER,
        "local manners = require('sg.server.script.manners.v1')
         local scene = require('sg.shared.capability.scene.v1')
         space.on('visitor.entered', function(event) scene.tell(event.visitor, manners.polite) end)",
    );
    // The space uses one module, which leads to the other.
    let mut library = ModuleLibrary::default();
    for package in [&manners, &greeter] {
        let needs: Needs = package.needs().clone();
        library.add_module(package.id().into(), needs).unwrap();
    }
    let definition = SpaceDefinition {
        uses: [GREETER.into()].into(),
        scene: Needs::new([""; 0], [ASSETS_CLASSIC_BASE_V1]),
        ..Default::default()
    };
    let requirements = resolve(&definition, &library).unwrap().requirements;
    for id in [GREETER, MANNERS, SYS_SCENE_V1] {
        assert!(requirements.requires.contains(&id.into()), "{id}");
    }
    let cantina = SpaceConfig {
        requirements,
        ..cantina_space(CANTINA, &[], &[], &[])
    };
    let space = (cantina, program([greeter, manners]));
    let core = host_scripted_spaces([space], SpacePolicy::default()).await;
    let config = |galaxy: &str, modules: &[&str]| {
        let own = [SYS_SPATIAL_V1, SYS_SCENE_V1];
        scripted_client(&core, galaxy).with_support(own.iter().chain(modules).copied())
    };

    let all = [GREETER, MANNERS];
    let mut peer = start_with(config(GALAXY, &all)).await;
    peer.visit(admission(GALAXY, "han")).await;
    run_until(&mut [&mut peer], "Han is greeted", |[peer]| {
        peer.view("han").notices == ["be welcome"]
    })
    .await;

    let start = |galaxy: &'static str, modules: &[&str]| {
        let bind_addr = "127.0.0.1:0".parse().unwrap();
        EdgeAdapter::start(EdgeConfig::classic(
            bind_addr,
            config(galaxy, modules),
            CANTINA,
        ))
    };
    let mut theirs = start(NEIGHBOR, &all).await.unwrap();
    let greedo = enter(&mut theirs, admission(NEIGHBOR, "greedo")).await;
    told(&greedo, "be welcome").await;

    // One that leaves out a module says so, and cannot enter.
    let mut without = start("another-galaxy", &all[..1]).await.unwrap();
    let admission = admission("another-galaxy", "lando");
    let login = ClientLogin::new(without.local_addr(), token("lando"), home_oid("lando"));
    without
        .authorize_entry(token("lando"), admission)
        .await
        .unwrap();
    let _lando = RestorationTestClient::connect(login).await.unwrap();
    let refused = within("the refusal", without.next_event()).await;
    let refused = format!("{refused:?}");
    assert!(refused.contains(MANNERS), "{refused}");
    assert!(!refused.contains(GREETER), "{refused}");
}

#[tokio::test]
async fn an_answer_that_comes_late_never_reaches_a_window_of_the_next_visit() {
    let asks = |id: &str, title: &str, visit: u32| {
        let source = format!(
            "local scene = require('sg.shared.capability.scene.v1')
             local visits = 0
             space.on('visitor.entered', function(event)
                 visits += 1
                 if visits ~= {visit} then return end
                 event.visitor:open_window{{ title = '{title}', on_answer = function(answer)
                     scene.tell(nil, `{title} got {{answer.confirmed}}`)
                 end }}
             end)"
        );
        one_script(id, &source)
    };
    let core = cantina_with([asks("first", "First", 1), asks("second", "Second", 2)]).await;
    let mut peer = start_with(scripted_client(&core, GALAXY)).await;
    let response = |sui_id, button: SuiButton| SuiResponse {
        sui_id,
        button: button.into(),
        ..Default::default()
    };
    let answer = |sui_id, button| Action::AnswerWindow(response(sui_id, button));
    let titled = |view: View, title: &str| {
        let mut windows = view.windows.into_values();
        windows.find(|window| window.title == title)
    };
    let first_visit = peer.visit(admission(GALAXY, "han")).await;
    run_until(&mut [&mut peer], "the first window opens", |[peer]| {
        titled(peer.view("han"), "First").is_some()
    })
    .await;
    let first = titled(peer.view("han"), "First").unwrap().sui_id;
    // Han is gone before his galaxy can pass this on.
    peer.act("han", answer(first, SuiButton::Ok));
    peer.leave("han");

    peer.visit(admission(GALAXY, "han")).await;
    run_until(&mut [&mut peer], "the second window opens", |[peer]| {
        titled(peer.view("han"), "Second").is_some()
    })
    .await;
    let second = titled(peer.view("han"), "Second").unwrap().sui_id;
    // Both windows go by the same number, and only the visits tell them apart.
    assert_eq!(first, second);
    peer.send(first_visit, response(first, SuiButton::Ok)).await;
    peer.visit(admission(GALAXY, "leia")).await;
    // By someone else, and to a window that never was.
    peer.act("leia", answer(second, SuiButton::Ok));
    peer.act("han", answer(second + 1, SuiButton::Ok));
    // The Core refuses this one, which leaves the window open.
    peer.act("han", answer(second, SuiButton::Unspecified));
    peer.act("han", answer(second, SuiButton::Cancel));
    run_until(&mut [&mut peer], "the answer arrives", |[peer]| {
        !peer.view("han").notices.is_empty()
    })
    .await;
    peer.run(Duration::from_millis(100)).await;
    assert_eq!(peer.view("han").notices, ["Second got false"]);
    assert!(peer.view("han").windows.is_empty());
    let refused = peer.take_refusals();
    let refused: Vec<_> = refused
        .iter()
        .map(|(who, error)| (&**who, error.code()))
        .collect();
    let unexpected = ErrorCode::UnexpectedPayload;
    let expected = [
        ("leia", unexpected),
        ("han", unexpected),
        ("han", unexpected),
    ];
    assert_eq!(refused, expected);
}

/// A cantina whose scripts rearrange it when somebody says so, and which soon gives up on visitors
/// who do not finish loading.
async fn rearranged_cantina() -> GatewayServer {
    let source = format!(
        "local scene = require('sg.shared.capability.scene.v1')
         local function put(name, x)
             return scene.spawn{{ template = '{WEARABLE_SHIRT}', name = name,
                                 position = {{ cell = 1, x = x, y = 0, z = -3 }} }}
         end
         local crate, lamp, stool = put('crate', 1), put('lamp', 2), put('stool', 3)
         space.on('visitor.said', function(event)
             if event.data.text ~= 'rearrange' then return end
             scene.remove(crate)
             scene.move(lamp, {{ cell = 1, x = -2, y = 0, z = -3 }})
             put('rug', -1)
             scene.tell(event.visitor, 'done')
         end)"
    );
    let cantina = cantina_space(CANTINA, &[], &[SYS_SCENE_V1], &[ASSETS_CLASSIC_BASE_V1]);
    let space = (cantina, program([one_script("mover", &source)]));
    let policy = SpacePolicy {
        prepare_timeout: Duration::from_millis(300),
        ..Default::default()
    };
    host_scripted_spaces([space], policy).await
}

/// Has a visitor from elsewhere rearrange the cantina once it has given up on everyone who loads.
async fn rearrange(core: &GatewayServer) {
    tokio::time::sleep(Duration::from_millis(450)).await;
    let mut theirs = start_with(scripted_client(core, NEIGHBOR)).await;
    theirs.visit(admission(NEIGHBOR, "greedo")).await;
    theirs.act("greedo", Action::Say("rearrange".into()));
    run_until(&mut [&mut theirs], "the scene has changed", |[theirs]| {
        theirs.view("greedo").notices == ["done"]
    })
    .await;
}

#[tokio::test]
async fn an_edge_catches_up_on_objects_that_changed_while_the_core_had_dropped_its_players() {
    let core = rearranged_cantina().await;
    let mut edge = start_edge(&core, GALAXY).await;
    let login = ClientLogin::new(edge.local_addr(), token("han"), home_oid("han"));
    edge.authorize_entry(token("han"), admission(GALAXY, "han"))
        .await
        .unwrap();
    let han = RestorationTestClient::connect(login.loading_slowly())
        .await
        .unwrap();
    let oid = |world: &ClientWorld, name: &str| world.thing(name).map(|(oid, _)| oid);
    let before = han
        .wait_until("Han sees the scene", |world| oid(world, "stool").is_some())
        .await;
    rearrange(&core).await;

    let leia = enter(&mut edge, admission(GALAXY, "leia")).await;
    for client in [&han, &leia] {
        let world = client
            .wait_until("the scene is up to date", |world| {
                oid(world, "rug").is_some() && oid(world, "crate").is_none()
            })
            .await;
        let lamp = oid(&world, "lamp");
        assert_eq!(lamp, oid(&before, "lamp"));
        assert_eq!(world.place_of(lamp.unwrap()), Some(foyer(-2.0, -3.0)));
        assert_eq!(oid(&world, "stool"), oid(&before, "stool"));
    }
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn a_window_with_too_much_text_is_an_error_and_leaves_none_open() {
    let source = "
        local scene = require('sg.shared.capability.scene.v1')
        space.on('visitor.entered', function(event)
            local function refused(row, why)
                local rows = table.create(256, row)
                for _ = 1, 10 do
                    local ok, message = pcall(function()
                        event.visitor:open_window{ kind = 'list', title = 'Huge', items = rows }
                    end)
                    message = tostring(message)
                    assert(not ok and string.find(message, why), message)
                end
            end
            refused(('x'):rep(256), 'too large')
            -- Little enough for a script, but each quote takes up two bytes on the way.
            refused(('\"'):rep(128), 'bytes')
            event.visitor:open_window{ title = 'Small' }
        end)";
    let core = cantina_with([one_script("wall", source)]).await;
    let mut peer = start_with(scripted_client(&core, GALAXY)).await;
    peer.visit(admission(GALAXY, "han")).await;
    run_until(&mut [&mut peer], "the window opens", |[peer]| {
        !peer.view("han").windows.is_empty()
    })
    .await;
    let windows = peer.view("han").windows;
    let titles: Vec<_> = windows.values().map(|window| &window.title).collect();
    assert_eq!(titles, ["Small"]);
}
