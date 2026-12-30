//! `sg.shared.capability.flight.v1`, as scripts use it.

mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use sg_script::*;
use support::*;

/// Half the root of two, for quarter turns.
const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;

fn flying(x: f32, rotation: [f32; 4]) -> Flight {
    Flight {
        at: FlightPlace {
            place: Place {
                x,
                rotation: Some(rotation),
                ..Place::default()
            },
            velocity: [3.0, 0.0, 4.0],
            throttle: 0.5,
        },
        template: "object/ship/shared_x.iff".into(),
        ..Flight::default()
    }
}

#[test]
fn a_script_reads_how_a_ship_flies_and_puts_it_elsewhere() {
    let (runtime, host) = start(vec![single(
        "race",
        "local flight = require('sg.shared.capability.flight.v1')
         space.on('visitor.flew', function(event)
             local ship = event.visitor:flight()
             if not ship then print('on foot') return end
             print(ship.x, ship.speed, ship.vz, ship.throttle, ship.template, ship.qz == ship.qw)
             local x, y, z = flight.turn(ship, 0, 1, 0)
             print(x < -0.99, math.abs(y) < 0.01, math.abs(z) < 0.01)
             local back = flight.look(0, 0, -5)
             flight.place(event.visitor, {
                 x = 1, y = 2, z = 3, vz = -7, qx = back.qx, qy = back.qy, qz = back.qz, qw = back.qw,
             })
             flight.place(event.visitor, { x = 1, y = 2, z = 3, roll = math.pi, throttle = 1 })
             for _, wrong in {
                 { x = 1 }, { x = 1, y = 1, z = 1, qx = 1 }, { x = 1, y = 1, z = 0/0 },
                 { x = 1, y = 1, z = 1, vx = 1/0 },
                 { x = 1, y = 1, z = 1, qx = 1, qy = 1, qz = 1, qw = 1 },
             } do
                 print((pcall(flight.place, event.visitor, wrong)))
             end
         end)",
    )]);
    enter(&runtime, 1, "Ana");
    enter(&runtime, 2, "Bob");
    let rolled = flying(9.0, [0.0, 0.0, HALF, HALF]);
    host.flights.borrow_mut().insert(1, rolled);
    runtime.event(event("visitor.flew", Some(2), json!({})));
    assert_eq!(host.take_log(), ["race: on foot"]);
    runtime.event(event("visitor.flew", Some(1), json!({})));
    let log = host.take_log();
    assert_eq!(log[0], "race: 9 5 4 0.5 object/ship/shared_x.iff true");
    // Rolled to the left, so what was up for the ship is left in the scene.
    assert_eq!(log[1], "race: true true true");
    assert_eq!(log[2..], ["race: false"; 5]);
    let now = host.flights.borrow()[&1].at;
    assert_eq!(
        (now.place.y, now.velocity, now.throttle),
        (2.0, [0.0; 3], 1.0)
    );
    let [_, _, z, w] = now.place.rotation.unwrap();
    assert!(z.abs() > 0.999 && w.abs() < 1e-3, "upside down");
}

#[test]
fn objects_take_and_give_whole_rotations() {
    let (runtime, host) = start(vec![single(
        "rocks",
        "local scene = require('sg.shared.capability.scene.v1')
         local rock = scene.spawn{
             template = 'object/static/shared_rock.iff',
             position = { x = 1, y = 2, z = 3, yaw = 0.5 },
         }
         print(rock:position().qw)
         scene.move(rock, { x = 1, y = 2, z = 3, pitch = math.pi / 2 }, 5)
         local now = rock:position()
         print(string.format('%.3f %.3f %.3f', now.qx, now.qw, now.yaw))
         now.y = 9
         scene.move(rock, now)",
    )]);
    assert_eq!(host.take_log(), ["rocks: nil", "rocks: 0.707 0.707 0.000"]);
    let objects = host.objects.borrow();
    let (_, rock) = objects.values().next().unwrap();
    assert_eq!(rock.place.y, 9.0);
    assert!(rock.place.rotation.is_some());
    drop(objects);
    runtime.stop();
}

#[test]
fn shots_are_shown_and_decided_about_like_everything_else() {
    let manifest = "id = 'turret'\ndecides = ['flight.fire']
        attach = [{ script = 'main.luau', to = 'space' }]";
    let script = "local flight = require('sg.shared.capability.flight.v1')
         space.decide('flight.fire', function(shot)
             if shot.data.weapon == 'nuke' then return false end
             return { weapon = 'pea' }
         end)
         space.on('flight.fired', function(event)
             flight.show_shot{
                 from = event.visitor, target = event.visitor, weapon = 'pea', y = 4, dz = 1,
             }
             print((pcall(flight.show_shot, { weapon = 'pea' })))
         end)";
    let turret = package(&[("module.toml", manifest), ("main.luau", script)]);
    let needs = turret.needs().clone();
    let (runtime, host) = start(vec![turret]);
    assert!(
        format!("{needs:?}").contains("sg.shared.capability.flight.v1"),
        "{needs:?}"
    );
    enter(&runtime, 1, "Ana");
    let ask =
        |weapon: &str| runtime.decide(event("flight.fire", Some(1), json!({ "weapon": weapon })));
    assert_eq!(ask("nuke"), Verdict::Refuse);
    let Verdict::Change(changes) = ask("cannon") else {
        panic!("the weapon changes");
    };
    assert_eq!(changes["weapon"], Value::Text("pea".into()));
    runtime.event(event("flight.fired", Some(1), json!({})));
    assert_eq!(host.take_log(), ["turret: false"]);
    let shots = host.shots.borrow();
    let [shot] = &shots[..] else {
        panic!("{shots:?}");
    };
    assert_eq!(shot.origin, [0.0, 4.0, 0.0]);
    assert_eq!(shot.direction, [0.0, 0.0, 1.0]);
    assert_eq!(shot.target, Some(Subject::Visitor(1)));
}

#[test]
fn only_a_direction_of_finite_numbers_can_be_turned() {
    let (_runtime, host) = start(vec![single(
        "turns",
        "local flight = require('sg.shared.capability.flight.v1')
         local level = { x = 0, y = 0, z = 0 }
         local rolled = { x = 0, y = 0, z = 0, roll = math.pi / 4 }
         print(flight.turn(level, 0, 0, 1))
         for _, wrong in { { 1/0, 0, 0 }, { 0, -1/0, 0 }, { 0, 0, 0/0 }, { 1e300, 0, 0 } } do
             print(pcall(flight.turn, level, unpack(wrong)))
         end
         -- Each part is a number, but not what comes of them.
         print((pcall(flight.turn, rolled, 3e38, 3e38, 0)))",
    )]);
    let log = host.take_log();
    assert_eq!(log[0], "turns: 0 0 1");
    for refused in &log[1..5] {
        assert!(refused.starts_with("turns: false"), "{refused}");
        assert!(refused.contains("finite numbers"), "{refused}");
    }
    assert_eq!(log[5..], ["turns: false"]);
}

// What comes with `spaces/sector`

fn sector(path: &str) -> PathBuf {
    let sector = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../spaces/sector");
    sector.join(path)
}

fn shipped(path: &str) -> Arc<Package> {
    Arc::new(Package::load(&sector(path)).unwrap())
}

/// The dogfight without the time that pilots get to look around.
fn dogfight() -> Arc<Package> {
    let files = [
        "module.toml",
        "dogfight.luau",
        "options.json",
        "weapons.json",
    ];
    let mut files: BTreeMap<String, String> = files
        .map(|file| {
            let path = sector("modules/dogfight").join(file);
            (file.to_owned(), std::fs::read_to_string(path).unwrap())
        })
        .into();
    let options = files.get_mut("options.json").unwrap();
    let mut chosen: serde_json::Value = serde_json::from_str(options).unwrap();
    chosen["safe_seconds"] = json!(0);
    *options = chosen.to_string();
    Arc::new(Package::from_files(files).unwrap())
}

/// Has Ana and Bob in a fight, near enough to hit each other at once.
fn fight(program: Program, limits: Limits) -> (Runtime, Rc<Recorder>) {
    let (runtime, host) = start_with(program, limits);
    for (id, name) in [(1, "Ana"), (2, "Bob")] {
        let ship = flying(id as f32, [0.0, 0.0, 0.0, 1.0]);
        host.flights.borrow_mut().insert(id, ship);
        enter(&runtime, id, name);
    }
    (runtime, host)
}

fn fires(runtime: &Runtime, who: u64, weapon: &str, mount: u32) {
    let shot = json!({
        "weapon": weapon, "mount": mount, "x": who, "y": 0, "z": 0, "dx": 1, "dy": 0, "dz": 0,
    });
    runtime.event(event("flight.fired", Some(who), shot));
}

/// Whether a pilot is up, and may fire something.
fn may_fire(runtime: &Runtime, who: u64, weapon: &str) -> bool {
    let shot = json!({ "weapon": weapon, "mount": 9 });
    runtime.decide(event("flight.fire", Some(who), shot)) != Verdict::Refuse
}

fn wait(runtime: &Runtime, seconds: f32) {
    runtime.run_timers(Instant::now() + Duration::from_secs_f32(seconds));
}

#[test]
fn rules_that_forbid_a_weapon_hold_under_rules_that_change_all_weapons() {
    let weapon = "sg.server.script.dogfight.v1/weapon".to_owned();
    for order in [["ion_tag", "lasers_only"], ["lasers_only", "ion_tag"]] {
        let packages = vec![
            dogfight(),
            shipped("scripts/ion_tag"),
            shipped("scripts/lasers_only"),
        ];
        let order = order.map(String::from).to_vec();
        let decisions = [(weapon.clone(), order.clone())].into();
        let program = Program::new(packages, &decisions).unwrap();
        let (runtime, host) = fight(program, Limits::default());
        assert!(may_fire(&runtime, 1, "wpn_blaster"));
        if order[0] == "ion_tag" {
            // The other way round, a missile is an ion cannon by the time that it could be forbidden.
            assert!(!may_fire(&runtime, 1, "wpn_missile"));
            fires(&runtime, 1, "wpn_missile", 0);
            wait(&runtime, 0.2);
            assert!(may_fire(&runtime, 2, "wpn_blaster"), "nothing hit Bob");
        }
        fires(&runtime, 1, "wpn_blaster", 0);
        wait(&runtime, 0.2);
        assert!(!may_fire(&runtime, 2, "wpn_blaster"), "one hit is enough");
        assert_eq!(host.take_log(), [""; 0], "{order:?}");
    }
}

#[test]
fn whoever_is_shot_down_starts_again_even_if_nothing_can_be_shown_of_it() {
    // Enough for the gauges of both pilots as they arrive, and for nothing after that.
    let limits = Limits {
        effects_burst: 6.0,
        effects_per_second: 1e-6,
        ..Limits::default()
    };
    let packages = vec![dogfight(), shipped("scripts/ion_tag")];
    let (runtime, host) = fight(program(packages), limits);
    assert_eq!(host.shown.borrow().len(), 6);
    for _ in 0..2 {
        fires(&runtime, 1, "wpn_blaster", 0);
        wait(&runtime, 0.2);
        assert!(!may_fire(&runtime, 2, "wpn_blaster"), "Bob is down");
        wait(&runtime, 6.0);
        assert!(may_fire(&runtime, 2, "wpn_blaster"), "Bob is back");
    }
    assert_eq!(host.told.borrow().len(), 0);
}

/// Sends Bob down, and returns where Ana is and where he starts again.
fn new_start(ana: [f32; 3], solid: bool) -> (Place, Place) {
    new_start_in(ana, solid, (-4000.0, 4000.0), None)
}

/// Sends Bob down in a sector with the given vertical bounds, optionally moving Bob before defeat,
/// and returns where Ana is and where Bob starts again.
fn new_start_in(
    ana: [f32; 3],
    solid: bool,
    height: (f32, f32),
    bob_before_defeat: Option<[f32; 3]>,
) -> (Place, Place) {
    let host = Rc::new(Recorder::default());
    host.scene.set(SceneInfo {
        kind: SceneKind::Space,
        area: Some(([-4000.0, -4000.0], [4000.0, 4000.0])),
        height: Some(height),
        ..SceneInfo::default()
    });
    let mut packages = vec![dogfight(), shipped("scripts/ion_tag")];
    if solid {
        let manifest = "id = 'house'
            decides = ['sg.server.script.dogfight.v1/return']
            attach = [{ script = 'main.luau', to = 'space' }]";
        let script = "space.decide('sg.server.script.dogfight.v1/return', function()
                 return { x = 0 / 0, y = 0, z = 0 }
             end)";
        packages.push(package(&[("module.toml", manifest), ("main.luau", script)]));
    }
    let program = program(packages);
    let runtime = Runtime::start(program, host.clone(), Limits::default(), "s").unwrap();
    let [x, y, z] = ana;
    for (id, name, place) in [
        (
            1,
            "Ana",
            Place {
                x,
                y,
                z,
                ..Place::default()
            },
        ),
        (
            2,
            "Bob",
            Place {
                x: x + 1.0,
                y,
                z,
                ..Place::default()
            },
        ),
    ] {
        let mut ship = flying(0.0, [0.0, 0.0, 0.0, 1.0]);
        ship.at.place = place;
        ship.at.velocity = [0.0; 3];
        host.flights.borrow_mut().insert(id, ship);
        enter(&runtime, id, name);
        runtime.event(event("visitor.flew", Some(id), json!({})));
    }
    let (shot_x, shot_y, shot_z) = if let Some([bx, by, bz]) = bob_before_defeat {
        host.flights.borrow_mut().get_mut(&2).unwrap().at.place = Place {
            x: bx,
            y: by,
            z: bz,
            ..Place::default()
        };
        runtime.event(event("visitor.flew", Some(2), json!({})));
        (bx - 1.0, by, bz)
    } else {
        (x, y, z)
    };
    let shot = json!({
        "weapon": "wpn_blaster", "mount": 0, "x": shot_x, "y": shot_y, "z": shot_z, "dx": 1, "dy": 0, "dz": 0,
    });
    runtime.event(event("flight.fired", Some(1), shot));
    wait(&runtime, 0.2);
    assert!(!may_fire(&runtime, 2, "wpn_blaster"), "Bob is down");
    wait(&runtime, 6.0);
    assert!(may_fire(&runtime, 2, "wpn_blaster"), "Bob is back");
    let flights = host.flights.borrow();
    (flights[&1].at.place, flights[&2].at.place)
}

#[test]
fn whoever_is_shot_down_starts_again_away_from_who_did_it() {
    // Wherever Ana is, Bob arrived a metre from her.
    for ana in [[0.0; 3], [-200.0, 0.0, 0.0], [600.0, 300.0, -500.0]] {
        let (ana, bob) = new_start(ana, false);
        let apart = [bob.x - ana.x, bob.y - ana.y, bob.z - ana.z];
        let apart = apart.iter().map(|it| it * it).sum::<f32>().sqrt();
        assert!(apart > 790.0, "{ana:?} and {bob:?}");
        // On the way around the middle, which is ahead.
        assert!((bob.x.hypot(bob.z) - 800.0).abs() < 0.1, "{bob:?}");
        let (sin, cos) = bob.yaw.sin_cos();
        assert!((bob.x + 800.0 * sin).abs() < 0.1 && (bob.z + 800.0 * cos).abs() < 0.1);
    }
}

#[test]
fn whoever_cannot_start_where_the_rules_say_starts_where_they_arrived() {
    let (ana, bob) = new_start_in(
        [-200.0, 0.0, 0.0],
        true,
        (-4000.0, 4000.0),
        Some([500.0, 120.0, -300.0]),
    );
    assert_eq!((bob.x, bob.y, bob.z), (ana.x + 1.0, ana.y, ana.z));
}

#[test]
fn a_wide_thin_sector_still_spreads_restarts_horizontally() {
    let (ana, bob) = new_start_in([-200.0, 0.0, 0.0], false, (-50.0, 50.0), None);
    assert!(
        (bob.x.hypot(bob.z) - 800.0).abs() < 0.1,
        "thin vertical bounds must not collapse the horizontal restart ring: {ana:?} -> {bob:?}"
    );
}

#[test]
fn a_hit_is_only_heard_in_the_ship_that_is_hit() {
    let (runtime, host) = fight(program(vec![dogfight()]), Limits::default());
    enter(&runtime, 3, "Cid");
    // The shields take three of them, and the hull the fourth.
    for mount in 0..4 {
        fires(&runtime, 1, "wpn_blaster", mount);
        wait(&runtime, 0.2);
    }
    let performances = host.performances.borrow();
    let shown = performances.iter().map(|it| {
        assert_eq!(it.performer, Performer::Visitor(2));
        let what = if it.effect.is_empty() {
            &it.sound
        } else {
            &it.effect
        };
        (what.as_str(), it.audience.clone())
    });
    let shown: Vec<_> = shown.collect();
    let shield = [
        ("clienteffect/combat_ship_hit_shield.cef", Some(vec![1, 3])),
        ("sound/cbt_hit_shield_xwing.snd", Some(vec![2])),
    ];
    let hull = [
        ("clienteffect/combat_ship_hit_chassis.cef", Some(vec![1, 3])),
        ("sound/shp_hit_chassis.snd", Some(vec![2])),
    ];
    assert_eq!(shown[..2], shield);
    assert_eq!(shown[shown.len() - 2..], hull);
}

#[test]
fn a_shot_or_a_new_start_that_other_rules_break_takes_nothing_else_with_it() {
    let manifest = "id = 'house'
        decides = [
            'sg.server.script.dogfight.v1/hit', 'sg.server.script.dogfight.v1/return', 'sg.server.script.dogfight.v1/ship',
        ]
        attach = [{ script = 'main.luau', to = 'space' }]";
    let script = "local launched = 0
         space.decide('sg.server.script.dogfight.v1/hit', function(hit)
             if hit.data.weapon == 'wpn_jam' then error('jammed') end
             return { damage = 1000, pierces = true }
         end)
         space.decide('sg.server.script.dogfight.v1/return', function() return { x = 1 } end)
         space.decide('sg.server.script.dogfight.v1/ship', function()
             launched += 1
             if launched > 2 then error('no more ships') end
         end)";
    let house = package(&[("module.toml", manifest), ("main.luau", script)]);
    let (runtime, host) = fight(program(vec![dogfight(), house]), Limits::default());
    fires(&runtime, 1, "wpn_jam", 0);
    fires(&runtime, 1, "wpn_blaster", 1);
    wait(&runtime, 0.2);
    assert!(!may_fire(&runtime, 2, "wpn_blaster"), "the second shot hit");
    let log = host.take_log();
    assert_eq!(log.len(), 1, "{log:?}");
    assert!(log[0].contains("jammed"), "{log:?}");
    assert_eq!(host.told.borrow()[0].1, "Ana shot down Bob.");

    host.shown.take();
    wait(&runtime, 6.0);
    assert!(may_fire(&runtime, 2, "wpn_blaster"), "Bob is back");
    let shown = host.shown.borrow();
    assert!(shown[0].contains("hull Some((100.0"), "{shown:?}");
    let log = host.take_log();
    assert_eq!(log.len(), 2, "the place and the ship: {log:?}");
}

fn enter_to_watch(runtime: &Runtime, visit_id: u64) {
    let watcher = VisitorInfo {
        is_spectator: true,
        ..visitor(visit_id, "Watcher")
    };
    runtime.visitor_entered(watcher, Value::Nil);
}

#[test]
fn whoever_flies_along_to_watch_takes_no_place_from_a_pilot() {
    let (runtime, host) = start(vec![shipped("scripts/sector")]);
    let start = flying(7.0, [0.0, 0.0, 0.0, 1.0]);
    for id in 1..=9 {
        host.flights.borrow_mut().insert(id, start.clone());
    }
    for id in 1..=8 {
        enter_to_watch(&runtime, id);
        assert_eq!(host.flights.borrow()[&id], start);
    }
    enter(&runtime, 9, "Ana");
    let placed = host.flights.borrow()[&9].at.place;
    // The first of the places.
    assert!((placed.x + 200.0).abs() < 0.01, "{placed:?}");
    assert_eq!(host.take_log(), [""; 0]);
}

#[test]
fn whoever_flies_along_to_watch_wins_no_race() {
    let host = Rc::new(Recorder::default());
    let ring = |id: u64, x: f32| Placed {
        id,
        key: Some(format!("ring{id}")),
        name: String::new(),
        template: String::new(),
        use_range: None,
        place: Place {
            x,
            ..Place::default()
        },
        data: Value::Nil,
        scripts: Vec::new(),
    };
    *host.placed.borrow_mut() = vec![ring(1, 100.0), ring(2, 300.0)];
    let race = program(vec![shipped("modules/rings")]);
    let runtime = Runtime::start(race, host.clone(), Limits::default(), "race").unwrap();
    enter_to_watch(&runtime, 1);
    enter(&runtime, 2, "Ana");
    let flies = |who| {
        for x in [0, 100, 200, 300] {
            let at = json!({ "x": x, "y": 0, "z": 0 });
            runtime.event(event("visitor.flew", Some(who), at));
        }
    };
    flies(1);
    assert_eq!(host.told.take(), []);
    flies(2);
    let told = host.told.take();
    assert_eq!(told[0], (Some(vec![2]), "1 of 2".into()));
    assert!(told[1].1.starts_with("Ana finished in "), "{told:?}");
    assert_eq!(told.len(), 2);
}
