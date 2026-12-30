//! Pilots of two galaxies in one piece of space, end to end: a game client behind an Edge adapter, a
//! galaxy without a game, a live Shared Core, and the scene and rules in `spaces/sector`.

#[rustfmt::skip]
#[allow(dead_code)]
#[path = "support/source_probe.rs"]
mod source_probe;
#[rustfmt::skip]
mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use serde_json::json;
use sg_adapter_common::soe_udp::swg_crc32_normalized;
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::link::{EntryAdmission, Standing};
use sg_adapter_restoration::ship::Ship;
use sg_adapter_restoration::test_adapter::{Action, ShownShip, Subject, TestAdapter, View};
use sg_adapter_restoration::test_client::{ClientLogin, ClientWorld, RestorationTestClient};
use sg_gateway::GatewayServer;
use sg_modules::{SYS_DOUBLE_HOOKS_V1, SYS_FLIGHT_V1, SYS_GAMEPLAY_DISPLAY_V1};
use sg_proto::{ErrorCode, FlightPose, Rotation, Vector3};
use sg_script::Package;
use sg_space::scene::fixture::XWING;
use sg_space::scene::At;
use support::peer::{start_with, FRAME};
use support::sector::{self, Sector, SECTOR};
use support::*;

const NEIGHBOR: &str = "neighbor-galaxy";
/// As fast as the scene lets ships fly, in metres per second.
const TOP_SPEED: f32 = 200.0;
const COMBAT: [&str; 1] = [SYS_GAMEPLAY_DISPLAY_V1];

/// Both galaxies, which run at the same time.
struct Sky {
    edge: EdgeAdapter,
    peer: TestAdapter,
}

impl Sky {
    /// The game client flies for Restoration, and the other pilots for the neighbor.
    async fn over(core: &GatewayServer, supports: &[&str]) -> Self {
        Self::of(
            sector::client(core, GALAXY, supports),
            sector::client(core, NEIGHBOR, supports),
        )
        .await
    }

    async fn of(
        at_edge: sg_adapter_common::client::AdapterClientConfig,
        at_peer: sg_adapter_common::client::AdapterClientConfig,
    ) -> Self {
        let bind_addr = "127.0.0.1:0".parse().unwrap();
        let edge = EdgeConfig::classic(bind_addr, at_edge, SECTOR);
        Self {
            edge: EdgeAdapter::start(edge).await.unwrap(),
            peer: start_with(at_peer).await,
        }
    }

    async fn at_edge(&mut self, character: &str) -> RestorationTestClient {
        self.at_edge_in(character, None).await
    }

    async fn at_edge_in(&mut self, character: &str, ship: Option<Ship>) -> RestorationTestClient {
        let admission = EntryAdmission {
            ship,
            ..admission_to(SECTOR, GALAXY, character)
        };
        let login = ClientLogin::new(
            self.edge.local_addr(),
            token(character),
            home_oid(character),
        );
        let entering = self.edge.authorize_entry(token(character), admission);
        entering.await.unwrap();
        let client = RestorationTestClient::enter(sector::login(login)).await;
        let event = within("the visit to start", self.edge.next_event()).await;
        assert!(matches!(event, Some(EdgeEvent::VisitStarted { .. })));
        client
    }

    async fn at_peer(&mut self, character: &str) -> Standing {
        self.at_peer_in(character, None).await
    }

    async fn at_peer_in(&mut self, character: &str, ship: Option<Ship>) -> Standing {
        let admission = EntryAdmission {
            ship,
            ..admission_to(SECTOR, NEIGHBOR, character)
        };
        self.peer.enter(&admission).await.unwrap();
        self.until("the pilot arrives", |sky| sky.has_arrived(character))
            .await;
        assert!(self.peer.ready(character).await);
        self.view(character).standing
    }

    fn has_arrived(&self, character: &str) -> bool {
        self.peer.is_there(character)
    }

    async fn turn(&mut self) {
        while let Some(Some(_)) = self.edge.next_event().now_or_never() {}
        self.peer.run(FRAME).await;
    }

    async fn until(&mut self, what: &str, condition: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !condition(self) {
            assert!(Instant::now() < deadline, "waited in vain until {what}");
            self.turn().await;
        }
    }

    async fn run_for(&mut self, time: Duration) {
        let end = Instant::now() + time;
        while Instant::now() < end {
            self.turn().await;
        }
    }

    fn view(&self, character: &str) -> View {
        self.peer.view(character)
    }

    /// The ship of a pilot of the other galaxy, or how Greedo sees that of someone else.
    fn ship(&self, name: &str) -> Option<ShownShip> {
        let own = self.view(&name.to_lowercase());
        if own.is_there {
            return own.ship;
        }
        self.view("greedo").named(name)?.1.ship.clone()
    }

    /// Whom Greedo is shown under a name.
    fn subject(&self, name: &str) -> Option<Subject> {
        let greedo = self.view("greedo");
        let visit_id = match name.to_lowercase() == "greedo" {
            true => greedo.visit_id,
            false => greedo.named(name)?.0,
        };
        Some(Subject::Visitor(visit_id))
    }

    /// Has a pilot of the other galaxy fly on.
    fn fly(&mut self, character: &str, pose: FlightPose) {
        let placement = self.ship(character).expect("a ship to fly").placement;
        let flown = Action::Fly { placement, pose };
        self.peer.act(character, flown);
    }

    fn fire(&mut self, character: &str, weapon: &str, direction: Vector3) {
        let ship = self.ship(character).expect("a ship to fire from");
        let shot = Action::Fire {
            weapon: weapon.into(),
            mount: 0,
            origin: ship.pose.position.unwrap(),
            direction,
            target: None,
            data: Default::default(),
        };
        self.peer.act(character, shot);
    }

    /// The number that Greedo is shown of someone.
    fn gauge(&self, name: &str, gauge: &str) -> Option<f32> {
        let shown = self.view("greedo").attributes;
        Some(shown.get(&self.subject(name)?)?.get(gauge)?.0)
    }
}

fn pose(position: Vector3, rotation: Rotation, speed: f32) -> FlightPose {
    let Vector3 { x, y, z } = rotation.ahead();
    FlightPose {
        position: Some(position),
        rotation: Some(rotation),
        velocity: Some(Vector3::new(x * speed, y * speed, z * speed)),
        throttle: speed / TOP_SPEED,
    }
}

fn apart(a: Vector3, b: Vector3) -> f32 {
    Vector3::new(a.x - b.x, a.y - b.y, a.z - b.z).length()
}

/// Whether two rotations point every axis of a ship the same way, but for what the 8 bits of the game
/// lose.
fn same_way(a: Rotation, b: Rotation) -> bool {
    let axes = [
        Vector3::new(1.0, 0.0, 0.0),
        Vector3::new(0.0, 1.0, 0.0),
        Vector3::new(0.0, 0.0, 1.0),
    ];
    axes.iter()
        .all(|axis| apart(a.turn(*axis), b.turn(*axis)) < 0.03)
}

fn is_at(shown: &FlightPose, flown: &FlightPose) -> bool {
    let velocity = |pose: &FlightPose| pose.velocity.unwrap_or_default();
    apart(shown.position.unwrap(), flown.position.unwrap()) < 0.6
        && same_way(shown.rotation.unwrap(), flown.rotation.unwrap())
        // The game has 6 bits for each part of the direction.
        && apart(velocity(shown), velocity(flown)) < 0.1 * TOP_SPEED
}

/// Where the ship of the client's own pilot is.
fn own_pose(world: &ClientWorld) -> FlightPose {
    let (_, ship) = world.own_ship().expect("a ship of its own");
    ship.pose()
}

fn told(world: &ClientWorld, text: &str) -> bool {
    world.system_messages.iter().any(|told| told.contains(text))
}

fn toward(from: Vector3, to: Vector3) -> Vector3 {
    Vector3::new(to.x - from.x, to.y - from.y, to.z - from.z)
        .normalized()
        .unwrap()
}

/// Rules without the time that pilots get to look around.
fn quick_dogfight() -> Arc<Package> {
    sector::dogfight(json!({ "safe_seconds": 0, "respawn_seconds": 0.5, "shield_delay": 60 }))
}

/// Has both pilots in the sector, 400 m apart and facing each other.
async fn both_fly(core: &GatewayServer, supports: &[&str]) -> (Sky, RestorationTestClient) {
    let mut sky = Sky::over(core, supports).await;
    let han = sky.at_edge("han").await;
    han.wait_until("Han is put to his place", |world| {
        world.placements.len() == 1
    })
    .await;
    sky.at_peer("greedo").await;
    sky.until("everyone sees the other fly", |sky| {
        sky.ship("HAN").is_some()
            && sky.ship("greedo").is_some_and(|ship| ship.placement == 1)
            && han.world().others_ship("GREEDO").is_some()
    })
    .await;
    // What a client says of the time before it was put there does not count.
    let at = own_pose(&han.world());
    han.fly(at.position.unwrap(), at.rotation.unwrap(), Vector3::ZERO);
    let at = sky.ship("greedo").unwrap().pose;
    sky.fly("greedo", at);
    sky.until("both are where the sector put them", |sky| {
        let greedo = sky.ship("greedo").unwrap().pose;
        let world = han.world();
        let (_, seen) = world.others_ship("GREEDO").unwrap();
        is_at(&sky.ship("HAN").unwrap().pose, &own_pose(&world)) && is_at(&seen.pose(), &greedo)
    })
    .await;
    (sky, han)
}

#[tokio::test]
async fn pilots_of_two_galaxies_see_each_other_bank_roll_and_climb() {
    let packages = vec![sector::package("scripts/sector")];
    let core = Sector {
        packages,
        ..Default::default()
    }
    .host()
    .await;
    let (mut sky, han) = both_fly(&core, &[]).await;
    let positions = [
        own_pose(&han.world()).position.unwrap(),
        sky.ship("greedo").unwrap().pose.position.unwrap(),
    ];
    assert!((apart(positions[0], positions[1]) - 400.0).abs() < 1.0);
    let greedos = sky.view("greedo").ship_placements;
    assert_eq!(
        greedos.len(),
        2,
        "the arrival, and where the sector wants it"
    );
    assert_eq!(greedos[0].top_speed, TOP_SPEED);

    // A climbing turn that ends upside down, 15 m every tenth of a second.
    let mut flown = [own_pose(&han.world()), sky.ship("greedo").unwrap().pose];
    for step in 1..=20 {
        let share = step as f32 / 20.0;
        for (index, last) in flown.iter_mut().enumerate() {
            let yaw = last.rotation.unwrap().yaw();
            let side = if index == 0 { 1.0 } else { -1.0 };
            let rotation = Rotation::from_angles(
                yaw + 0.05 * side,
                -0.6 * share,
                std::f32::consts::PI * share * side,
            );
            let ahead = rotation.ahead();
            let Vector3 { x, y, z } = last.position.unwrap();
            let next = Vector3::new(x + 15.0 * ahead.x, y + 15.0 * ahead.y, z + 15.0 * ahead.z);
            *last = pose(next, rotation, 150.0);
        }
        han.fly(
            flown[0].position.unwrap(),
            flown[0].rotation.unwrap(),
            flown[0].velocity.unwrap(),
        );
        sky.fly("greedo", flown[1]);
        sky.until("each sees how the other flies", |sky| {
            let world = han.world();
            let (_, greedo) = world.others_ship("GREEDO").unwrap();
            is_at(&sky.ship("HAN").unwrap().pose, &flown[0]) && is_at(&greedo.pose(), &flown[1])
        })
        .await;
        sky.run_for(Duration::from_millis(80)).await;
    }
    for pose in &flown {
        assert!(pose.position.unwrap().y > 60.0, "{pose:?}");
        let up = pose.rotation.unwrap().turn(Vector3::new(0.0, 1.0, 0.0));
        assert!(up.y < -0.7, "upside down, but {up:?}");
    }

    // What cannot be flown is taken back, and the ship can go on from there.
    let far = Vector3::new(0.0, 3000.0, 0.0);
    sky.fly("greedo", pose(far, Rotation::NONE, 0.0));
    sky.until("Greedo is put back", |sky| {
        sky.ship("greedo").unwrap().placement == 2
    })
    .await;
    let back = sky.ship("greedo").unwrap().pose;
    assert!(apart(back.position.unwrap(), flown[1].position.unwrap()) < 0.01);
    assert!(same_way(back.rotation.unwrap(), flown[1].rotation.unwrap()));
    assert_eq!(han.world().faults, [""; 0]);
}

#[tokio::test]
async fn a_hit_counts_once_whichever_galaxy_the_pilots_are_from() {
    let packages = vec![sector::package("scripts/sector"), quick_dogfight()];
    let core = Sector {
        packages,
        ..Default::default()
    }
    .host()
    .await;
    let (mut sky, han) = both_fly(&core, &COMBAT).await;
    let shields = |sky: &Sky, who: &str| sky.gauge(who, "shield_front");
    sky.until("everyone has shields", |sky| {
        shields(sky, "HAN") == Some(60.0) && shields(sky, "greedo") == Some(60.0)
    })
    .await;
    let at = |sky: &Sky, who: &str| sky.ship(who).unwrap().pose.position.unwrap();
    let aim = toward(at(&sky, "HAN"), at(&sky, "greedo"));

    // The client's shot and that of the game server take the same way.
    han.fire(0, aim);
    sky.until("Greedo is hit", |sky| shields(sky, "greedo") == Some(40.0))
        .await;
    let back = Vector3::new(-aim.x, -aim.y, -aim.z);
    sky.fire("greedo", "wpn_generic", back);
    sky.until("Han is hit", |sky| shields(sky, "HAN") == Some(40.0))
        .await;
    // Nothing else comes of either.
    sky.run_for(Duration::from_millis(1500)).await;
    assert_eq!(shields(&sky, "HAN"), Some(40.0));
    assert_eq!(shields(&sky, "greedo"), Some(40.0));
    let hits = sky.view("greedo").fly_texts;
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert!(hits.iter().all(|(_, text, _)| text == "-20"));
    let shown = sky.view("greedo").shots;
    assert_eq!(shown.len(), 1, "a pilot sees only the shots of others");
    assert_eq!(shown[0].weapon, "wpn_generic");
    {
        let world = han.world();
        assert_eq!(world.shots.len(), 1);
        let (ship, seen) = world.others_ship("GREEDO").unwrap();
        assert_eq!(world.shots[0].ship, ship);
        assert_eq!(seen.gauges.shield_front, (40.0, 60.0));
        let (_, own) = world.own_ship().unwrap();
        assert_eq!(own.gauges.shield_front, (40.0, 60.0));
        assert_eq!(own.gauges.hull, (100.0, 100.0));
        assert_eq!(world.faults, [""; 0]);
    }

    // Whoever fires faster than the weapon is, or past the other, hits less.
    for _ in 0..3 {
        han.fire(0, aim);
    }
    sky.until("Greedo is hit", |sky| shields(sky, "greedo") == Some(20.0))
        .await;
    han.fire(0, Vector3::new(0.0, 1.0, 0.0));
    sky.run_for(Duration::from_millis(1300)).await;
    assert_eq!(shields(&sky, "greedo"), Some(20.0));

    // Six more hits are one too many. The ship is back soon, as good as new, and nobody is hurt.
    for _ in 0..6 {
        han.fire(0, aim);
        sky.run_for(Duration::from_millis(400)).await;
    }
    sky.until("Greedo starts again", |sky| {
        sky.ship("greedo").unwrap().placement == 2 && shields(sky, "greedo") == Some(60.0)
    })
    .await;
    assert_eq!(sky.gauge("greedo", "hull"), Some(100.0));
    assert!(told(&han.world(), "HAN shot down GREEDO."));
    let notices = sky.view("greedo").notices;
    let falls = notices.iter().filter(|text| text.contains("shot down"));
    assert_eq!(falls.count(), 1, "{notices:?}");
    let double = sky.view("greedo");
    assert_eq!(double.calls, [], "nothing is done to a character");
    assert_eq!(double.lookups, []);
}

#[tokio::test]
async fn a_script_swaps_the_rules_without_touching_the_module() {
    let packages = vec![
        sector::package("scripts/sector"),
        quick_dogfight(),
        sector::package("scripts/ion_tag"),
    ];
    let core = Sector {
        packages,
        ..Default::default()
    }
    .host()
    .await;
    let (mut sky, han) = both_fly(&core, &COMBAT).await;
    sky.until("Greedo has a ship", |sky| {
        sky.gauge("greedo", "hull") == Some(100.0)
    })
    .await;
    let from = own_pose(&han.world()).position.unwrap();
    let to = sky.ship("greedo").unwrap().pose.position.unwrap();
    han.fire(0, toward(from, to));
    sky.until("one hit is enough", |sky| {
        sky.gauge("greedo", "hull") == Some(0.0)
    })
    .await;
    assert_eq!(sky.gauge("greedo", "shield_front"), Some(60.0));
    sky.until("Greedo starts again", |sky| {
        sky.gauge("greedo", "hull") == Some(100.0)
    })
    .await;
    han.wait_until("Han reads of it", |world| {
        told(world, "HAN shot down GREEDO.")
    })
    .await;
}

#[tokio::test]
async fn a_script_forbids_some_weapons_and_leaves_the_rest() {
    let packages = vec![
        sector::package("scripts/sector"),
        quick_dogfight(),
        sector::package("scripts/lasers_only"),
        // The table of one galaxy is translated for all others: its own cannon is a weak one here.
        one_script_deciding(
            "house",
            "sg.server.script.dogfight.v1/hit",
            "space.decide('sg.server.script.dogfight.v1/hit', function(hit, next)
                 if hit.data.by.galaxy == 'neighbor-galaxy' then
                     return { damage = 1, pierces = false }
                 end
                 return next()
             end)",
        ),
    ];
    let core = Sector {
        packages,
        ..Default::default()
    }
    .host()
    .await;
    let (mut sky, _han) = both_fly(&core, &COMBAT).await;
    sky.until("Han has shields", |sky| {
        sky.gauge("HAN", "shield_front") == Some(60.0)
    })
    .await;
    let from = sky.ship("greedo").unwrap().pose.position.unwrap();
    let aim = toward(from, sky.ship("HAN").unwrap().pose.position.unwrap());
    sky.fire("greedo", "wpn_incom_proton_missile_s01", aim);
    sky.run_for(Duration::from_millis(2200)).await;
    assert_eq!(sky.gauge("HAN", "shield_front"), Some(60.0));
    sky.fire("greedo", "wpn_incom_blaster", aim);
    sky.until("a laser hits", |sky| {
        sky.gauge("HAN", "shield_front") == Some(59.0)
    })
    .await;
}

fn one_script_deciding(id: &str, question: &str, source: &str) -> Arc<Package> {
    let manifest = format!(
        "id = '{id}'\ndecides = ['{question}']\nattach = [{{ script = 'main.luau', to = 'space' }}]"
    );
    package(&[("module.toml", &manifest), ("main.luau", source)])
}

#[tokio::test]
async fn whoever_leaves_takes_the_ship_along_and_leaves_nothing_behind() {
    let packages = vec![sector::package("scripts/sector"), quick_dogfight()];
    let core = Sector {
        packages,
        ..Default::default()
    }
    .host()
    .await;
    let (mut sky, han) = both_fly(&core, &COMBAT).await;
    let from = own_pose(&han.world()).position.unwrap();
    let to = sky.ship("greedo").unwrap().pose.position.unwrap();
    han.fire(0, toward(from, to));
    sky.until("Greedo is hit", |sky| {
        sky.gauge("greedo", "shield_front") == Some(40.0)
    })
    .await;

    assert!(sky.peer.leave("greedo"));
    sky.until("Greedo's ship is gone", |_| {
        let world = han.world();
        let mut ships = world.objects.values().filter(|object| object.ship_id != 0);
        world.other("GREEDO").is_none() && ships.all(|ship| ship.gauges.shield_front.0 != 40.0)
    })
    .await;
    let returned = sky.peer.returned();
    assert_eq!(returned.last().unwrap().canonical_character_id, "greedo");

    // Another visit starts from nothing.
    sky.at_peer("greedo").await;
    sky.until("Greedo has a new ship", |sky| {
        sky.gauge("greedo", "shield_front") == Some(60.0)
            && sky.ship("HAN").is_some()
            && sky.ship("greedo").is_some_and(|ship| ship.placement == 1)
    })
    .await;

    // A client that vanishes is gone for everyone as well.
    han.disconnect();
    sky.until("Han is gone", |sky| sky.view("greedo").others.is_empty())
        .await;
}

/// Short enough for a test.
const COURSE: [(&str, [f32; 3]); 4] = [
    ("ring1", [0.0, 50.0, -100.0]),
    ("ring2", [150.0, 150.0, 0.0]),
    ("ring3", [0.0, 200.0, 100.0]),
    ("ring4", [-150.0, 100.0, 0.0]),
];

#[tokio::test]
async fn a_race_takes_flight_and_nothing_of_combat() {
    let rings = sector::package("modules/rings");
    let sector = Sector {
        packages: vec![rings],
        change: Some(|scene| {
            for (name, at) in COURSE {
                let mut objects = scene.objects.iter_mut();
                let ring = objects.find(|object| object.id.as_deref() == Some(name));
                ring.unwrap().at = At::Exactly(at);
            }
        }),
        ..Default::default()
    };
    let needs = format!("{:?}", sector.space().requirements);
    assert!(needs.contains(SYS_FLIGHT_V1), "{needs}");
    assert!(!needs.contains(SYS_DOUBLE_HOOKS_V1), "{needs}");
    assert!(!needs.contains(SYS_GAMEPLAY_DISPLAY_V1), "{needs}");
    let core = sector.host().await;
    let mut sky = Sky::over(&core, &[]).await;
    sky.at_peer("greedo").await;
    // The first two are far enough for a test.
    let mut at = Vector3::new(0.0, 0.0, -300.0);
    let mut clock = tokio::time::interval(Duration::from_millis(100));
    for (index, (_, [x, y, z])) in COURSE.into_iter().enumerate() {
        let ring = Vector3::new(x, y, z);
        while apart(at, ring) > 20.0 {
            clock.tick().await;
            let to = toward(at, ring);
            at = Vector3::new(at.x + 19.0 * to.x, at.y + 19.0 * to.y, at.z + 19.0 * to.z);
            let yaw = to.x.atan2(to.z);
            let bank = Rotation::from_angles(yaw, -to.y.asin(), 0.5);
            sky.fly("greedo", pose(at, bank, 190.0));
            sky.turn().await;
        }
        let passed = match index {
            3 => "GREEDO finished in".to_owned(),
            _ => format!("{} of 4", index + 1),
        };
        sky.until("the ring counts", |sky| {
            let notices = sky.view("greedo").notices;
            notices.iter().any(|text| text.starts_with(&passed))
        })
        .await;
    }
    assert_eq!(
        sky.view("greedo").ship_placements.len(),
        1,
        "no corrections"
    );
}

#[tokio::test]
async fn a_galaxy_without_flight_is_told_so_or_watches() {
    let packages = || vec![sector::package("scripts/sector")];
    let core = Sector {
        packages: packages(),
        ..Default::default()
    }
    .host()
    .await;
    let walkers = |core: &GatewayServer| {
        let mut config = sector::client(core, NEIGHBOR, &[]);
        config.supports.retain(|id| id != SYS_FLIGHT_V1);
        config
    };
    let mut sky = Sky::of(sector::client(&core, GALAXY, &[]), walkers(&core)).await;
    sky.peer
        .enter(&admission_to(SECTOR, NEIGHBOR, "greedo"))
        .await
        .unwrap();
    sky.until("Greedo is back home", |sky| !sky.peer.returned().is_empty())
        .await;
    let refusals = sky.peer.take_refusals();
    let [(_, error)] = &refusals[..] else {
        panic!("{refusals:?}");
    };
    assert_eq!(error.code(), ErrorCode::AdmissionRejected);
    assert!(error.message.contains(SYS_FLIGHT_V1), "{}", error.message);
    drop(sky);
    drop(core);

    let core = Sector {
        packages: packages(),
        spectators: Some(&[]),
        ..Default::default()
    }
    .host()
    .await;
    let mut sky = Sky::of(sector::client(&core, GALAXY, &[]), walkers(&core)).await;
    let standing = sky.at_peer("greedo").await;
    assert!(standing.is_spectator);
    assert_eq!(standing.missing_from_galaxy, [SYS_FLIGHT_V1]);
    assert_eq!(sky.ship("greedo"), None);
    let han = sky.at_edge("han").await;
    han.wait_until("Han is put to his place", |world| {
        world.placements.len() == 1
    })
    .await;
    let start = own_pose(&han.world()).position.unwrap();
    han.fly(start, Rotation::NONE, Vector3::ZERO);
    let near = |sky: &Sky| {
        let greedo = sky.view("greedo");
        let [x, y, z] = greedo.named("HAN")?.1.place.position;
        Some(apart(Vector3::new(x, y, z), start) < 1.0)
    };
    sky.until("Greedo sees where Han is", |sky| near(sky) == Some(true))
        .await;
    assert_eq!(
        sky.ship("HAN"),
        None,
        "a client without flight knows no ships"
    );
}

#[tokio::test]
async fn others_see_the_ship_of_a_galaxy_or_one_that_everybody_has() {
    const OWN: &str = "object/ship/player/shared_player_hutt_medium.iff";
    let packages = vec![sector::package("scripts/sector")];
    let core = Sector {
        packages,
        ..Default::default()
    }
    .host()
    .await;
    let mut sky = Sky::over(&core, &[]).await;
    let mut ship = Ship::default();
    ship.look.name = "Falcon".into();
    sky.at_peer("greedo").await;
    let han = sky.at_edge_in("han", Some(ship.clone())).await;
    han.wait_until("Han is put to his place", |world| {
        world.placements.len() == 1
    })
    .await;
    let at = own_pose(&han.world());
    han.fly(at.position.unwrap(), at.rotation.unwrap(), Vector3::ZERO);
    let looks = |sky: &Sky| sky.ship("HAN").map(|ship| ship.looks);
    sky.until("Greedo knows the ship", |sky| {
        looks(sky).is_some_and(|looks| looks.name == "Falcon")
    })
    .await;
    assert_eq!(looks(&sky).unwrap().template_path, XWING);
    han.disconnect();
    sky.until("Han is gone", |sky| sky.view("greedo").others.is_empty())
        .await;

    // A client that lacks the ship of its own galaxy does not get in, rather than fly nothing.
    let refused = EntryAdmission {
        ship: Some(Ship::with_template(OWN)),
        ..admission_to(SECTOR, GALAXY, "lando")
    };
    let entering = sky.edge.authorize_entry(token("lando"), refused);
    entering.await.unwrap();
    let login = ClientLogin::new(sky.edge.local_addr(), token("lando"), home_oid("lando"));
    let client = tokio::spawn(RestorationTestClient::enter(sector::login(login)));
    loop {
        let event = within("Lando to be refused", sky.edge.next_event()).await;
        let shown = format!("{:?}", event.expect("the adapter goes on"));
        if shown.contains("lando") {
            assert!(shown.contains(OWN), "{shown}");
            break;
        }
    }
    client.abort();
}

/// Tells everyone what the Shared Core knows of a ship that flies, and does `first` with the first
/// flight of each pilot.
fn gate(first: &str) -> Arc<Package> {
    let source = format!(
        "local flight = require('sg.shared.capability.flight.v1')
         local scene = require('sg.shared.capability.scene.v1')
         space.decide('visitor.fly', function(asked)
             local pilot = asked.visitor
             if pilot.state.has_flown then return nil end
             pilot.state.has_flown = true
             {first}
         end)
         space.on('visitor.flew', function(event)
             local ship = event.visitor:flight()
             scene.tell(nil, `{{event.visitor.name}} flies {{ship.ship_name}} {{ship.template}}`)
         end)"
    );
    one_script_deciding("gate", "visitor.fly", &source)
}

#[tokio::test]
async fn a_ship_is_known_even_if_the_first_flight_that_tells_of_it_is_lost() {
    const UNKNOWN: &str = "object/ship/player/shared_player_hutt_medium.iff";
    let named = |mut ship: Ship, name: &str| {
        ship.look.name = name.into();
        Some(ship)
    };
    for (first, is_refused) in [
        // Put back.
        ("return false", false),
        // By the time that the flight counts, the ship was put somewhere, so it is from before that.
        (
            "flight.place(pilot, { x = 0, y = 40, z = -300 }) return nil",
            false,
        ),
        // Refused without a correction.
        ("return nil", true),
    ] {
        let core = Sector {
            packages: vec![gate(first)],
            ..Default::default()
        }
        .host()
        .await;
        let mut sky = Sky::over(&core, &[]).await;
        let falcon = named(Ship::default(), "Falcon");
        let han = sky.at_edge_in("han", falcon).await;
        // The Shared Core and the others get to know the ship that the client flies instead.
        let slug = named(Ship::with_template(UNKNOWN), "Slug");
        sky.at_peer_in("greedo", slug).await;
        sky.until("everyone sees the other", |sky| {
            sky.ship("HAN").is_some() && han.world().others_ship("GREEDO").is_some()
        })
        .await;

        let level = |position| pose(position, Rotation::NONE, 0.0);
        let mut at = own_pose(&han.world()).position.unwrap();
        if is_refused {
            let boast = FlightPose {
                velocity: Some(Vector3::new(3e38, 3e38, 3e38)),
                ..level(at)
            };
            sky.fly("greedo", boast);
            sky.run_for(Duration::from_millis(100)).await;
            let refusals = sky.peer.take_refusals();
            assert_eq!(refusals.len(), 1, "{refusals:?}");
            assert_eq!(refusals[0].1.code(), ErrorCode::UnexpectedPayload);
        } else {
            han.fly(at, Rotation::NONE, Vector3::ZERO);
            sky.fly("greedo", level(at));
            sky.until("both are put somewhere", |sky| {
                han.world().placements.len() == 1 && sky.ship("greedo").unwrap().placement == 1
            })
            .await;
            assert_eq!(sky.ship("HAN").unwrap().looks.name, "", "not yet");
            at = own_pose(&han.world()).position.unwrap();
        }
        han.fly(at, Rotation::NONE, Vector3::ZERO);
        sky.fly("greedo", level(at));
        sky.until("everyone knows the ships", |sky| {
            let world = han.world();
            let greedo = world.others_ship("GREEDO");
            sky.ship("HAN").unwrap().looks.name == "Falcon"
                && greedo.is_some_and(|(_, ship)| ship.name == "Slug")
                && told(&world, &format!("HAN flies Falcon {XWING}"))
                && told(&world, &format!("GREEDO flies Slug {XWING}"))
        })
        .await;
        assert_eq!(han.world().faults, [""; 0]);
    }
}

#[tokio::test]
async fn a_shot_comes_from_a_weapon_that_the_ship_which_fires_has() {
    let script = one_script(
        "turret",
        "local flight = require('sg.shared.capability.flight.v1')
         local scene = require('sg.shared.capability.scene.v1')
         local turret = scene.spawn{
             template = 'object/ship/player/shared_player_xwing.iff',
             asset_pack = 'sg.shared.assets.classic_base.v1', name = 'Turret', position = { x = 0, y = 90, z = 0 },
         }
         space.on('flight.fired', function(event)
             if event.visitor.name == 'HAN' then
                 flight.show_shot{ from = turret, weapon = 'turret', mount = 1, y = 90, dy = 1 }
                 local own = event.visitor
                 flight.show_shot{ from = own, to = own, weapon = 'own', mount = 4, dx = 1 }
             end
             for _, unarmed in space.visitors() do
                 if unarmed.name == 'WEDGE' then
                     flight.show_shot{ from = unarmed, weapon = 'none', dz = -1 }
                 end
             end
         end)",
    );
    let core = Sector {
        packages: vec![script],
        ..Default::default()
    }
    .host()
    .await;
    let mut sky = Sky::over(&core, &[]).await;
    let armed = |weapons: &[&str]| {
        let weapons = weapons.iter().map(ToString::to_string).collect();
        Some(Ship {
            weapons,
            ..Ship::default()
        })
    };
    let han = armed(&["wpn_first", "wpn_second"]);
    let han = sky.at_edge_in("han", han).await;
    let luke = sky.at_edge_in("luke", armed(&["wpn_lone"])).await;
    let wedge = sky.at_edge_in("wedge", armed(&[])).await;
    sky.at_peer("greedo").await;
    let clients = [("HAN", &han), ("LUKE", &luke), ("WEDGE", &wedge)];
    sky.until("everyone sees every ship", |_| {
        clients.iter().all(|(own, client)| {
            let world = client.world();
            let mut others = ["HAN", "LUKE", "WEDGE", "GREEDO"].into_iter();
            others.all(|name| name == *own || world.others_ship(name).is_some())
                && world.thing("Turret").is_some()
        })
    })
    .await;

    let north = Vector3::new(0.0, 0.0, 1.0);
    // By the name of the ship that fired, or nothing for the client's own.
    let seen = |client: &RestorationTestClient| {
        let world = client.world();
        let names = ["HAN", "LUKE", "WEDGE", "GREEDO"];
        let shots = world.shots.iter().map(|shot| {
            let flown = names.into_iter().find(|name| {
                let ship = world.others_ship(name);
                ship.is_some_and(|(oid, _)| oid == shot.ship)
            });
            let turret = world.thing("Turret").unwrap().0;
            let from = flown.or((shot.ship == turret).then_some("Turret"));
            (from.unwrap_or_default(), shot.weapon)
        });
        shots.collect::<Vec<_>>()
    };
    let crc = swg_crc32_normalized;
    // Whatever weapons the ship of the one who looks has.
    han.fire(1, north);
    let of_han = [("HAN", crc("wpn_second")), ("Turret", crc("wpn_generic"))];
    sky.until("the others see Han fire, and the turret", |_| {
        seen(&luke) == of_han && seen(&wedge) == of_han
    })
    .await;
    let own = [("Turret", crc("wpn_generic")), ("", crc("wpn_first"))];
    sky.until("Han sees the turret and what scripts show", |_| {
        seen(&han) == own
    })
    .await;
    luke.fire(0, north);
    sky.fire("greedo", "wpn_of_theirs", north);
    sky.until("Wedge sees Luke and Greedo fire", |_| {
        let mut later = seen(&wedge).split_off(2);
        later.sort_unstable();
        later == [("GREEDO", crc("wpn_generic")), ("LUKE", crc("wpn_lone"))]
    })
    .await;
    sky.run_for(Duration::from_millis(200)).await;
    for (name, client) in clients {
        let shots = seen(client);
        assert!(shots.iter().all(|(from, _)| *from != "WEDGE"), "{shots:?}");
        assert_eq!(client.world().faults, [""; 0], "{name}");
    }
}
