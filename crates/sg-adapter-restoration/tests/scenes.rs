//! Scenes with a world of their own, end to end: game clients of two versions behind their
//! adapters, a galaxy without a game, and a live Shared Core that knows the shape of the scene.
//!
//! The galaxies know nothing of the scenes. Their adapters are told once what their clients have on
//! disk.

#[allow(dead_code)]
#[path = "support/source_probe.rs"]
mod source_probe;
mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::entry::ExitReason;
use sg_adapter_restoration::dialect::{ClientDialect, Restoration};
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_adapter::{Action, TestAdapter};
use sg_adapter_restoration::test_client::{
    ClientLogin, ClientWorld, InstalledClient, Place, SimulatedClient,
};
use sg_assets::{AssetManifest, ManifestFile, ManifestTemplate, ManifestTemplateKind};
use sg_gateway::GatewayServer;
use sg_modules::{AssetPackRequirement, ASSETS_CLASSIC_BASE_V1, SYS_WORLD_V1};
use sg_proto::{AssetPackClaim, ClientSupport};
use sg_script::{Package, Program};
use sg_space::scene::fixture::{self, HALL, HUT, SPEEDER, STALL};
use sg_space::scene::{
    terrain_hash, At, BuildingDescription, CellDescription, ObjectDescription, OpenDescription,
    SceneDescription,
};
use sg_space::{SpaceConfig, SpacePolicy};
use source_probe::SourceProbe;
use support::peer::{run_until, start_with};
use support::village::{client_files, field, porch, room, FLOOR, GROUND, TERRAIN, WORLD};
use support::*;

const SOURCE: &str = "swg-source";
const NEIGHBOR: &str = "neighbor-galaxy";
const VILLAGE: &str = "village";
const RUN: f32 = 5.5;

async fn core_with(
    change: impl FnOnce(&mut SceneDescription),
    script: Option<&str>,
) -> GatewayServer {
    let packages = script.map(|script| one_script("director", script));
    let program = Program::new(packages, &BTreeMap::new()).unwrap();
    let space = village::space(VILLAGE, change);
    host_scripted_spaces([(space, program)], SpacePolicy::default()).await
}

/// A Shared Core that says that the terrain of the village is in `pack`, and that every client with
/// the pack can enter.
async fn core_with_terrain_in(pack: &str) -> GatewayServer {
    let mut space = village::space(VILLAGE, |_| ());
    space.scene.world.as_mut().unwrap().asset_pack_id = pack.into();
    let packs = BTreeSet::from([ASSETS_CLASSIC_BASE_V1, pack]);
    let packs = packs.into_iter().map(AssetPackRequirement::local);
    space.requirements.asset_packs = packs.collect();
    let program = Program::new([], &BTreeMap::new()).unwrap();
    host_scripted_spaces([(space, program)], SpacePolicy::default()).await
}

async fn start_edge<D: ClientDialect>(core: &GatewayServer, galaxy: &str) -> EdgeAdapter {
    let bind = "127.0.0.1:0".parse().unwrap();
    let config = EdgeConfig::classic(bind, village::client(core, galaxy), VILLAGE);
    EdgeAdapter::start_with_dialect::<D>(config).await.unwrap()
}

/// A game client that has the files of the village.
fn login(edge: &EdgeAdapter, character: &str) -> ClientLogin {
    let login = ClientLogin::new(edge.local_addr(), token(character), home_oid(character));
    let templates = village::TEMPLATES.iter();
    templates.fold(login, |login, path| login.with_template(path))
}

async fn enter<D: InstalledClient>(
    edge: &mut EdgeAdapter,
    galaxy: &str,
    character: &str,
) -> SimulatedClient<D> {
    let admission = admission_to(VILLAGE, galaxy, character);
    edge.authorize_entry(token(character), admission)
        .await
        .unwrap();
    let client = SimulatedClient::enter(login(edge, character)).await;
    let event = within("the visit to start", edge.next_event()).await;
    assert!(matches!(event, Some(EdgeEvent::VisitStarted { .. })));
    client
}

fn is_near(place: Place, goal: Place) -> bool {
    let close = |axis: usize| (place.position[axis] - goal.position[axis]).abs() < 0.15;
    place.cell == goal.cell && (0..3).all(close)
}

/// Whether the client shows `name` at a place.
fn shows(world: &ClientWorld, name: &str, goal: Place) -> bool {
    let other = world.other(name).and_then(|(oid, _)| world.place_of(oid));
    other.is_some_and(|place| is_near(place, goal))
}

/// Walks in small steps, as clients do. A step into another cell is a short one.
async fn walk<D: InstalledClient>(client: &SimulatedClient<D>, path: &[Place]) {
    for goal in path {
        let from = client.world().own_place().unwrap();
        if from.cell == goal.cell {
            let interval = Duration::from_millis(50);
            client.walk(&[*goal], RUN, interval).await;
        } else {
            tokio::time::sleep(Duration::from_millis(400)).await;
            client.move_to(*goal, RUN);
        }
    }
}

fn assert_no_faults(world: &ClientWorld) {
    assert_eq!(world.faults, Vec::<String>::new());
    assert_eq!(world.errors, Vec::<String>::new());
}

/// Checks that a client loaded the village as it is described, and arrived there so far beside the
/// spawn point.
fn assert_village<D: InstalledClient>(world: &ClientWorld, beside: f32) {
    let scene = world.scene.as_ref().unwrap();
    assert_eq!(scene.terrain, TERRAIN);
    assert_eq!(scene.start_position, [beside, GROUND, 0.0]);
    // 18:30 is half a day and half an hour after sunrise, in a world whose days last an hour.
    assert_eq!(scene.time_seconds, 1875);
    let place_of = |template: &str| {
        let crc = sg_assets::swg_crc32_normalized(template);
        let mut objects = world.objects.iter();
        let (oid, _) = objects.find(|(_, object)| object.template_crc == crc)?;
        world.place_of(*oid)
    };
    assert_eq!(place_of(HUT), Some(Place::new(0, 0.0, GROUND, 10.0)));
    let hall = place_of(HALL).unwrap();
    assert_eq!(hall.position, [30.0, GROUND, 0.0]);
    assert!((hall.yaw - std::f32::consts::FRAC_PI_2).abs() < 0.01);
    let cells = world.objects.values();
    let mut cells: Vec<u32> = cells.filter_map(|object| object.cell_number).collect();
    cells.sort_unstable();
    assert_eq!(cells, [1, 1, 2, 2, 3], "of both houses");
    assert!(is_near(place_of(STALL).unwrap(), field(12.0, -6.0)));
    assert!(is_near(place_of(SPEEDER).unwrap(), room(4, 2.0, 9.0)));
}

#[tokio::test]
async fn visitors_of_every_kind_walk_over_the_ground_and_through_both_houses() {
    let core = core_with(|_| (), None).await;
    let mut resto = start_edge::<Restoration>(&core, GALAXY).await;
    let mut source = start_edge::<SourceProbe>(&core, SOURCE).await;
    let mut peer = start_with(village::client(&core, NEIGHBOR)).await;
    let han = enter::<Restoration>(&mut resto, GALAXY, "han").await;
    let leia = enter::<SourceProbe>(&mut source, SOURCE, "leia").await;
    peer.visit(admission_to(VILLAGE, NEIGHBOR, "greedo")).await;
    for client in [&*han.world(), &*leia.world()] {
        assert_no_faults(client);
    }
    assert_village::<Restoration>(&han.world(), 0.0);
    assert_village::<SourceProbe>(&leia.world(), 1.5);

    // The other galaxy is told of the same world.
    let greedo = peer.view("greedo");
    assert!(is_near(greedo.place, field(-1.5, 0.0)));
    let world = greedo.world.unwrap();
    assert_eq!(world.terrain, TERRAIN);
    assert_eq!(world.clock_seconds, 1875);
    let shown: Vec<&str> = world.buildings.iter().map(|b| b.path.as_str()).collect();
    assert_eq!(shown, [HUT, HALL]);

    // Han goes through the hut, and Leia to the hall. Everybody sees both all the way.
    let mut goals = Vec::new();
    for (place, seen) in [
        (porch(), porch()),
        (room(1, 0.0, 1.0), room(1, 0.0, 1.0)),
        (room(1, 0.0, 5.0), room(1, 0.0, 5.0)),
        (room(2, 0.0, 7.0), room(2, 0.0, 7.0)),
        (room(1, 0.0, 5.0), room(1, 0.0, 5.0)),
        (room(1, 0.0, 1.0), room(1, 0.0, 1.0)),
        (porch(), porch()),
        (field(0.0, 4.0), field(0.0, 4.0)),
    ] {
        walk(&han, &[place]).await;
        goals.push(seen);
        leia.wait_until("she sees Han go on", |world| shows(world, "HAN", seen))
            .await;
        run_until(&mut [&mut peer], "Greedo sees Han go on", |[peer]| {
            let greedo = peer.view("greedo");
            let han = greedo.named("HAN").map(|(_, other)| other.place);
            han.is_some_and(|place| is_near(place, seen))
        })
        .await;
    }
    let hall = [
        field(27.0, 0.0),
        Place::new(0, 29.0, GROUND + FLOOR, 0.0),
        room(3, 0.0, 1.0),
        room(3, 0.0, 5.0),
        room(4, 0.0, 7.0),
        room(4, 0.0, 11.0),
        room(5, 0.0, 13.0),
    ];
    walk(&leia, &hall).await;
    han.wait_until("he sees Leia in the last room", |world| {
        shows(world, "LEIA", room(5, 0.0, 13.0))
    })
    .await;

    let act = |peer: &mut TestAdapter, place: Place| {
        peer.act("greedo", Action::Move { place, speed: RUN });
    };
    act(&mut peer, field(0.0, 4.0));
    peer.run(Duration::from_millis(800)).await;
    act(&mut peer, porch());
    peer.run(Duration::from_millis(500)).await;
    act(&mut peer, room(1, 0.0, 1.0));
    peer.run(Duration::from_millis(100)).await;
    assert_eq!(peer.view("greedo").corrections, []);
    han.wait_until("he sees Greedo in the hut", |world| {
        shows(world, "GREEDO", room(1, 0.0, 1.0))
    })
    .await;

    for world in [han.world(), leia.world()] {
        assert_eq!(world.corrections, [], "every step was a valid one");
        assert_no_faults(&world);
    }
}

#[tokio::test]
async fn nobody_gets_through_the_things_outdoors_or_off_the_map() {
    let core = core_with(|_| (), None).await;
    let mut edge = start_edge::<Restoration>(&core, GALAXY).await;
    let mut peer = start_with(village::client(&core, NEIGHBOR)).await;
    let han = enter::<Restoration>(&mut edge, GALAXY, "han").await;
    peer.visit(admission_to(VILLAGE, NEIGHBOR, "greedo")).await;

    /// Takes a step that has to fail, and returns to where Han was.
    async fn refused(han: &SimulatedClient<Restoration>, step: Place) {
        let (before, corrections) = {
            let world = han.world();
            (world.own_place().unwrap(), world.corrections.len())
        };
        tokio::time::sleep(Duration::from_millis(400)).await;
        han.move_to(step, RUN);
        let world = han
            .wait_until("the step is taken back", |world| {
                world.corrections.len() > corrections
            })
            .await;
        assert!(is_near(world.own_place().unwrap(), before), "{step:?}");
    }
    // Too far for the time.
    refused(&han, field(0.0, -60.0)).await;
    // Beside the door, through the front wall of the hut.
    walk(&han, &[field(-3.0, 9.0)]).await;
    refused(&han, field(-3.0, 11.0)).await;
    refused(&han, room(1, -3.0, 1.0)).await;
    // Into the stall, which is three metres wide and two deep. It stands at (12, -6).
    walk(&han, &[field(0.0, 0.0), field(12.0, -4.0)]).await;
    refused(&han, field(12.0, -6.0)).await;
    refused(&han, field(12.0, -7.5)).await;
    // Above the ground.
    refused(&han, Place::new(0, 12.0, GROUND + 8.0, -4.0)).await;
    assert_eq!(edge.stats().await.unwrap().rejected_moves.too_fast, 1);
    assert_no_faults(&han.world());

    let moved = Action::Move {
        place: field(0.0, 50.0),
        speed: RUN,
    };
    peer.act("greedo", moved);
    run_until(&mut [&mut peer], "Greedo is back", |[peer]| {
        !peer.view("greedo").corrections.is_empty()
    })
    .await;
    assert_eq!(peer.view("greedo").place, field(1.5, 0.0));
}

/// Leaves only the hut, at a place that is high above everything.
fn station(scene: &mut SceneDescription) {
    scene.ground = None;
    scene.buildings.truncate(1);
    scene.buildings[0].at = serde_json::from_str("[0, 50, 10]").unwrap();
    scene.objects.clear();
    let spawn = r#"[{ "at": [0, 3], "building": "hut", "cell": 1 }]"#;
    scene.spawns = serde_json::from_str(spawn).unwrap();
}

#[tokio::test]
async fn a_scene_without_any_ground_ends_at_its_door() {
    let core = core_with(station, None).await;
    let mut edge = start_edge::<Restoration>(&core, GALAXY).await;
    let mut peer = start_with(village::client(&core, NEIGHBOR)).await;
    let han = enter::<Restoration>(&mut edge, GALAXY, "han").await;
    let start = han.world().scene.clone().unwrap().start_position;
    assert_eq!(start, [0.0, 50.0 + FLOOR, 13.0], "where the hut is");
    assert_eq!(han.world().own_place(), Some(room(1, 0.0, 3.0)));
    peer.visit(admission_to(VILLAGE, NEIGHBOR, "greedo")).await;
    assert_eq!(peer.view("greedo").place, room(1, 1.5, 3.0));

    walk(&han, &[room(1, 0.0, 5.0), room(2, 0.0, 7.0)]).await;
    walk(&han, &[room(1, 0.0, 5.0), room(1, 0.0, 0.5)]).await;
    assert_eq!(han.world().corrections, []);
    tokio::time::sleep(Duration::from_millis(400)).await;
    han.move_to(Place::new(0, 0.0, 50.0 + FLOOR, 9.0), RUN);
    let world = han
        .wait_until("he is back inside", |world| !world.corrections.is_empty())
        .await;
    assert!(is_near(world.own_place().unwrap(), room(1, 0.0, 0.5)));
    assert_no_faults(&world);
}

#[tokio::test]
async fn visitors_float_through_open_space_and_into_what_is_there() {
    let open = |scene: &mut SceneDescription| {
        station(scene);
        scene.open = Some(OpenDescription {
            area: [-40.0, -40.0, 40.0, 40.0],
            low: 30.0,
            high: 60.0,
        });
        scene.spawns = serde_json::from_str(r#"[{ "at": [0, 48, 6] }]"#).unwrap();
    };
    let core = core_with(open, None).await;
    let mut edge = start_edge::<Restoration>(&core, GALAXY).await;
    let han = enter::<Restoration>(&mut edge, GALAXY, "han").await;
    let up = Place::new(0, 0.0, 50.0 + FLOOR, 7.0);
    walk(&han, &[Place::new(0, 0.0, 49.0, 6.0)]).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    walk(&han, &[up, Place::new(0, 0.0, 50.0 + FLOOR, 9.0)]).await;
    walk(&han, &[room(1, 0.0, 1.0), room(1, 0.0, 4.0)]).await;
    walk(&han, &[room(1, 0.0, 1.0)]).await;
    walk(&han, &[Place::new(0, 0.0, 50.0 + FLOOR, 9.0)]).await;
    assert_eq!(han.world().corrections, []);
    assert_no_faults(&han.world());
}

/// Does what visitors say.
const DIRECTOR: &str = "
    local scene = require('sg.shared.capability.scene.v1')
    local lamp = nil
    local orders = {}
    function orders.add()
        lamp = scene.spawn{
            template = 'object/tangible/test/shared_stall.iff', name = 'a lamp',
            position = { cell = 0, x = 3, y = 5, z = 3 },
        }
    end
    function orders.indoors()
        scene.move(lamp, { cell = 2, x = 1, y = 0.3, z = 9 })
    end
    function orders.change()
        scene.change(lamp, { name = 'a bright lamp', use_label = 'Dim' })
        local stall = scene.find('stall')
        scene.tell(nil, `{stall.name} sells {stall.data.wares[1]}`)
        scene.change(stall, { name = 'A closed stall', use_label = '' })
        scene.move(stall, { cell = 0, x = 14, y = 5, z = -6 })
    end
    function orders.remove()
        scene.remove(lamp)
        scene.remove(scene.find('speeder'))
    end
    space.on('visitor.said', function(event)
        local order = orders[event.data.text]
        if order then order() end
    end)";

#[tokio::test]
async fn scripts_add_move_change_and_remove_objects_and_late_visitors_see_the_result() {
    let core = core_with(|_| (), Some(DIRECTOR)).await;
    let mut edge = start_edge::<Restoration>(&core, GALAXY).await;
    let mut source = start_edge::<SourceProbe>(&core, SOURCE).await;
    let mut peer = start_with(village::client(&core, NEIGHBOR)).await;
    let han = enter::<Restoration>(&mut edge, GALAXY, "han").await;
    peer.visit(admission_to(VILLAGE, NEIGHBOR, "greedo")).await;
    let thing_at = |world: &ClientWorld, name: &str| {
        let (oid, _) = world.thing(name)?;
        world.place_of(oid)
    };
    let everyone_sees = async |peer: &mut TestAdapter, name: &str, goal: Place| {
        let what = format!("{name} is at {goal:?}");
        han.wait_until(&what, |world| {
            thing_at(world, name).is_some_and(|place| is_near(place, goal))
        })
        .await;
        run_until(&mut [&mut *peer], &what, |[peer]| {
            let greedo = peer.view("greedo");
            let place = greedo.thing(name).map(|(_, object)| object.place);
            place.is_some_and(|place| (place.cell, place.position) == (goal.cell, goal.position))
        })
        .await;
    };

    han.say("add");
    everyone_sees(&mut peer, "a lamp", field(3.0, 3.0)).await;
    han.say("indoors");
    everyone_sees(&mut peer, "a lamp", room(2, 1.0, 9.0)).await;
    han.say("change");
    everyone_sees(&mut peer, "a bright lamp", room(2, 1.0, 9.0)).await;
    everyone_sees(&mut peer, "A closed stall", field(14.0, -6.0)).await;
    han.wait_until("the stall has what it is described with", |world| {
        let told = "A stall sells melons";
        world.system_messages.iter().any(|text| text == told)
    })
    .await;
    assert!(han.world().thing("a lamp").is_none());
    let objects = peer.view("greedo").objects.len();
    assert_eq!(objects, 3, "stall, speeder and lamp");

    // Someone who comes now sees all of it as it is now.
    let leia = enter::<SourceProbe>(&mut source, SOURCE, "leia").await;
    let world = leia
        .wait_until("she sees the lamp", |world| {
            world.thing("a bright lamp").is_some()
        })
        .await;
    let lamp = thing_at(&world, "a bright lamp").unwrap();
    assert!(is_near(lamp, room(2, 1.0, 9.0)));
    let stall = thing_at(&world, "A closed stall").unwrap();
    assert!(is_near(stall, field(14.0, -6.0)));
    let (oid, _) = world.thing("a bright lamp").unwrap();
    drop(world);
    assert_eq!(leia.use_object(oid).await, "Dim");

    han.say("remove");
    let speeder = sg_assets::swg_crc32_normalized(SPEEDER);
    let gone = |world: &ClientWorld| {
        let mut objects = world.objects.values();
        world.thing("a bright lamp").is_none()
            && !objects.any(|object| object.template_crc == speeder)
    };
    han.wait_until("both are gone", gone).await;
    leia.wait_until("both are gone", gone).await;
    run_until(&mut [&mut peer], "both are gone", |[peer]| {
        peer.view("greedo").objects.len() == 1
    })
    .await;
    let luke = enter::<Restoration>(&mut edge, GALAXY, "luke").await;
    luke.wait_until("the stall is there", |world| {
        world.thing("A closed stall").is_some()
    })
    .await;
    assert!(gone(&luke.world()));
    for world in [han.world(), luke.world()] {
        assert_no_faults(&world);
    }
    assert_no_faults(&leia.world());
}

/// Tries to enter through an edge adapter, and returns why that failed. The client was not told of
/// any scene.
async fn turned_away(core: &GatewayServer, change: impl FnOnce(&mut EdgeConfig)) -> String {
    turned_away_with(core, change, None).await
}

/// The same for a client that says what it has.
async fn turned_away_with(
    core: &GatewayServer,
    change: impl FnOnce(&mut EdgeConfig),
    client: Option<ClientSupport>,
) -> String {
    let bind = "127.0.0.1:0".parse().unwrap();
    let mut config = EdgeConfig::classic(bind, village::client(core, GALAXY), VILLAGE);
    change(&mut config);
    let mut edge = EdgeAdapter::start(config).await.unwrap();
    let admission = EntryAdmission {
        client,
        ..admission_to(VILLAGE, GALAXY, "han")
    };
    edge.authorize_entry(token("han"), admission).await.unwrap();
    let client = SimulatedClient::<Restoration>::connect(login(&edge, "han"))
        .await
        .unwrap();
    let reason = loop {
        match within("the refusal", edge.next_event()).await.unwrap() {
            EdgeEvent::Returned(action) => match action.reason {
                ExitReason::EntryRejected { reason } => break reason,
                other => panic!("{other:?}"),
            },
            EdgeEvent::Refused { .. } => {}
            started => panic!("{started:?}"),
        }
    };
    let loaded = client.world().scene.as_ref().map(|s| s.terrain.clone());
    assert_ne!(loaded.as_deref(), Some(TERRAIN));
    reason
}

#[tokio::test]
async fn a_client_that_cannot_show_the_scene_never_starts_to_load_it() {
    let core = core_with(|_| (), None).await;
    // It has no such world, or another one by that name.
    let other_world = |change: fn(&mut BTreeMap<String, String>)| {
        move |config: &mut EdgeConfig| {
            let mut files = client_files();
            change(&mut files.worlds);
            config.shared_core = config.shared_core.clone().with_installed(files);
        }
    };
    let missing = turned_away(&core, other_world(BTreeMap::clear)).await;
    assert!(missing.contains(WORLD), "{missing}");
    let changed = other_world(|worlds| {
        worlds.insert(WORLD.into(), "sha256:another".into());
    });
    let changed = turned_away(&core, changed).await;
    assert!(changed.contains(WORLD), "{changed}");

    // It lacks one of the houses.
    for house in [HUT, HALL] {
        let homeless = turned_away(&core, |config| {
            let mut files = client_files();
            files.templates.remove(house);
            config.shared_core = config.shared_core.clone().with_installed(files);
        })
        .await;
        let expected = format!(
            "the game client does not have the building `{house}` of `{ASSETS_CLASSIC_BASE_V1}`"
        );
        assert_eq!(homeless, expected);
    }

    // Its adapter knows scenes only that are the inside of a building.
    let simple = turned_away(&core, |config| {
        config.shared_core = core_client(&core, GALAXY).with_installed(client_files());
    })
    .await;
    assert!(simple.contains(SYS_WORLD_V1), "{simple}");
}

/// Clients that load a terrain which they lack crash.
#[tokio::test]
async fn a_terrain_that_a_pack_is_not_known_to_have_reaches_no_client() {
    for pack in [ASSETS_CLASSIC_BASE_V1, "lowlight.shared.assets.glade.v1"] {
        let core = core_with_terrain_in(pack).await;
        let expected = format!("the game client does not have the terrain `{TERRAIN}` of `{pack}`");
        let claims = [ASSETS_CLASSIC_BASE_V1, pack];
        let at_the_edge = turned_away(&core, |config| {
            config.shared_core = config.shared_core.clone().with_asset_packs(claims);
        })
        .await;
        assert_eq!(at_the_edge, expected);
    }
}

/// The manifest of a pack with the world of the village, as a galaxy has it that made the pack.
fn world_pack(pack: &str) -> AssetManifest {
    let files = fixture::village_files();
    let environment = "datatables/environment/test_village.iff";
    let listed = [
        (environment, ManifestTemplateKind::Other),
        (TERRAIN, ManifestTemplateKind::Terrain),
    ];
    let mounted = |path: &str| format!("shared/lowlight/{path}");
    let file = |(path, _): &(&str, _)| ManifestFile {
        path: mounted(path),
        bundle_id: String::new(),
        size_bytes: files[*path].len() as u64,
        sha256: terrain_hash(&files[*path]).replace("sha256:", ""),
        deps: Vec::new(),
    };
    let template = |(path, kind): &(&str, _)| ManifestTemplate {
        canonical_path: (*path).into(),
        mounted_path: mounted(path),
        mounted_crc: sg_assets::swg_crc32_normalized(&mounted(path)),
        kind: *kind,
        root_file: mounted(path),
    };
    AssetManifest {
        schema_version: sg_assets::MANIFEST_SCHEMA_VERSION,
        asset_pack_id: pack.into(),
        origin_galaxy_id: "lowlight".into(),
        namespace_prefix: "shared/lowlight/".into(),
        issued_at_unix: 1_766_500_000,
        expires_at_unix: None,
        bundles: Vec::new(),
        files: listed.iter().map(file).collect(),
        templates: listed.iter().map(template).collect(),
        key_id: None,
    }
}

const GLADE: &str = "lowlight.shared.assets.glade.v1";

/// The configuration of an adapter whose clients can have the pack.
fn client_with_glade(core: &GatewayServer) -> AdapterClientConfig {
    village::client(core, GALAXY).with_asset_packs([ASSETS_CLASSIC_BASE_V1, GLADE])
}

/// A game client that says that it has the pack in this version.
fn claiming(config: &AdapterClientConfig, hash: &str) -> Option<ClientSupport> {
    let claim = |pack: &str, hash: &str| AssetPackClaim {
        pack_id: pack.into(),
        catalog_hash: hash.into(),
    };
    Some(ClientSupport {
        capabilities: config.supports.iter().cloned().collect(),
        asset_packs: vec![claim(ASSETS_CLASSIC_BASE_V1, ""), claim(GLADE, hash)],
    })
}

/// The Shared Core does not say which version of the pack it needs, so only the adapter can tell
/// that a client has another one.
#[tokio::test]
async fn a_client_with_another_version_of_a_pack_is_not_told_of_its_terrain() {
    let core = core_with_terrain_in(GLADE).await;
    let manifest = world_pack(GLADE);
    let shared_core = client_with_glade(&core);
    let install = |config: &mut EdgeConfig| {
        config.shared_core = shared_core.clone();
        config.presenter = config.presenter.with_installed(&manifest).unwrap();
    };
    for hash in ["sha256:stale", ""] {
        let reason = turned_away_with(&core, install, claiming(&shared_core, hash)).await;
        let expected =
            format!("the game client does not have the terrain `{TERRAIN}` of `{GLADE}`");
        assert_eq!(reason, expected, "claims {hash:?}");
    }

    let bind = "127.0.0.1:0".parse().unwrap();
    let mut config = EdgeConfig::classic(bind, shared_core.clone(), VILLAGE);
    install(&mut config);
    let edge = EdgeAdapter::start(config).await.unwrap();
    let admission = EntryAdmission {
        client: claiming(&shared_core, &manifest.catalog_hash().unwrap()),
        ..admission_to(VILLAGE, GALAXY, "han")
    };
    edge.authorize_entry(token("han"), admission).await.unwrap();
    let han = SimulatedClient::<Restoration>::enter(login(&edge, "han")).await;
    assert_eq!(han.world().scene.as_ref().unwrap().terrain, TERRAIN);
}

/// Adds so many stalls to a room, and renames another when somebody says so.
fn stalls(count: usize) -> Arc<Package> {
    let source = format!(
        "local scene = require('sg.shared.capability.scene.v1')
        for i = 1, {count} do
            scene.spawn{{
                template = '{STALL}', name = `extra {{i}}`,
                position = {{ cell = 1, x = 1, y = 0.3, z = 3 }},
            }}
        end
        local first = scene.find('first')
        space.on('visitor.said', function(event)
            scene.change(first, {{ name = event.data.text }})
        end)"
    );
    one_script(&format!("stalls{count}"), &source)
}

/// The most cells and objects that a scene can have, and more objects from scripts.
fn town() -> SpaceConfig {
    const ROOMS: usize = 50;
    const HOUSES: usize = 20;
    let mut files = fixture::village_files();
    let house = sg_collision::house_iff_fixture(ROOMS as u32);
    files.insert("appearance/hut.pob".into(), house.pob_bytes);
    for (floor, file) in house.flr_files {
        files.insert(format!("appearance/collision/{floor}"), file);
    }
    let change = |scene: &mut SceneDescription| {
        scene.ground.as_mut().unwrap().area = Some([-150.0, -100.0, 150.0, 400.0]);
        scene.spawns.truncate(1);
        let house = scene.buildings[0].clone();
        let houses = (0..HOUSES).map(|number| BuildingDescription {
            id: format!("house{number}"),
            at: At::OnFloor([10.0 * number as f32 - 95.0, 10.0]),
            ..house.clone()
        });
        scene.buildings = houses.collect();
        let stall = scene.objects[0].clone();
        let stalls = (0..500).map(|number| {
            let room = number % ROOMS;
            ObjectDescription {
                id: Some(if number == 0 {
                    "first".into()
                } else {
                    format!("stall{number}")
                }),
                building: Some(format!("house{}", number / ROOMS)),
                cell: Some(CellDescription::Number(room as u32 + 1)),
                at: At::OnFloor([1.0, 6.0 * room as f32 + 3.0]),
                solid: None,
                ..stall.clone()
            }
        });
        scene.objects = stalls.collect();
    };
    village::space_of(VILLAGE, &files, change)
}

#[tokio::test]
async fn the_largest_scene_reaches_someone_who_comes_late_while_it_changes() {
    let program = Program::new([50, 49, 41].map(stalls), &BTreeMap::new()).unwrap();
    let core = host_scripted_spaces([(town(), program)], SpacePolicy::default()).await;
    let mut edge = start_edge::<Restoration>(&core, GALAXY).await;
    let han = enter::<Restoration>(&mut edge, GALAXY, "han").await;

    // There is news for as long as Leia's client is told of the scene.
    let admission = admission_to(VILLAGE, GALAXY, "leia");
    let admitted = edge.authorize_entry(token("leia"), admission).await;
    admitted.unwrap();
    let news = async {
        for number in 0.. {
            han.say(&format!("news {number}"));
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let leia = tokio::select! {
        leia = SimulatedClient::<Restoration>::enter(login(&edge, "leia")) => leia,
        () = news => unreachable!(),
    };
    han.say("the last news");
    let stall = sg_assets::swg_crc32_normalized(STALL);
    for client in [&leia, &han] {
        let what = "all of the scene as it is now";
        let up_to_date = |world: &ClientWorld| world.thing("the last news").is_some();
        let world = client.wait_until(what, up_to_date).await;
        assert_no_faults(&world);
        assert!(!world.disconnected);
        let objects = || world.objects.values();
        let cells = objects().filter(|object| object.cell_number.is_some());
        assert_eq!(cells.count(), 1_000);
        let stalls = objects().filter(|object| object.template_crc == stall);
        assert_eq!(stalls.count(), 500 + 140);
    }
}
