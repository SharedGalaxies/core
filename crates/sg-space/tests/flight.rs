//! Unit tests for `sg.shared.capability.flight.v1`: ships within a scene made for flight, and what
//! they fire.

use std::collections::BTreeSet;
use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2};
use std::time::{Duration, Instant};

use sg_modules::{
    GalaxySupport, SpaceRequirements, SYS_FLIGHT_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_proto::{
    CharacterShell, ClientSupport, EnterSpaceRequest, EnterSpaceResponse, ErrorCode,
    FlightCorrection, FlightFrame, FlightIntent, FlightPose, FlightState, ModuleFrame, MoveIntent,
    MoveRejection, Payload, Rotation, SceneFrame, ScenePerformance, ShipLook, ShotIntent,
    ShotShown, Transform, Vector3, VisitReady, VisitRole, VisitorTransform,
};
use sg_space::scene::{build, fixture};
use sg_space::{
    Delivery, HostError, Now, PackContents, Shot, SpaceConfig, SpaceEvent, SpaceManager,
    StubTokenIssuer, Subject, VisitTokenClaims, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
};

const UNIX_NOW: u64 = 1_800_000_000;
const SECTOR: &str = "sector";
/// The version of the pack that somebody has checked.
const CHECKED: &str = "sha256:checked";
/// What pilots need for the sector.
const PILOT: [&str; 4] = [SYS_SPATIAL_V1, SYS_WORLD_V1, SYS_SCENE_V1, SYS_FLIGHT_V1];
/// What is left without a ship.
const WATCHER: [&str; 3] = [SYS_SPATIAL_V1, SYS_WORLD_V1, SYS_SCENE_V1];

struct Core {
    manager: SpaceManager,
    now: Now,
}

fn sector() -> SpaceConfig {
    let sector = build(&fixture::sector(), &fixture::sector_files()).unwrap();
    let requires = sector.requires.iter().map(|id| id.as_str());
    let mut requirements = SpaceRequirements::new(requires, sector.asset_packs);
    requirements.spectators = Some(WATCHER.map(Into::into).into());
    SpaceConfig {
        space_id: SECTOR.into(),
        scene_id: sector.scene_id,
        scene: sector.scene,
        max_visitors: 16,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements,
        moderators: BTreeSet::new(),
    }
}

impl Core {
    fn new() -> Self {
        let issuer = StubTokenIssuer::from_seed([9; 32]);
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
        // Nobody would get to fly without what the scene is made of.
        let templates = [fixture::STATION, fixture::ASTEROID, fixture::BEACON];
        let contents = PackContents {
            hashes: [CHECKED.into()].into(),
            files: templates.map(Into::into).into(),
            ..PackContents::default()
        };
        manager.register_pack(fixture::PACK, contents);
        manager.host(sector()).unwrap();
        manager.observe(SECTOR).unwrap();
        let now = Now {
            instant: Instant::now(),
            unix: UNIX_NOW,
        };
        Self { manager, now }
    }

    fn enter(&mut self, galaxy: &str, supports: &[&str], defer_ready: bool) -> EnterSpaceResponse {
        let packs = ["sg.shared.assets.classic_base.v1", fixture::PACK];
        let support = GalaxySupport::new(supports.iter().copied(), packs);
        let token = StubTokenIssuer::from_seed([9; 32]).issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: "pilot".into(),
            space_id: SECTOR.into(),
            issued_at_unix: UNIX_NOW,
            expires_at_unix: UNIX_NOW + 300,
            ..Default::default()
        });
        let request = EnterSpaceRequest {
            space_id: SECTOR.into(),
            visit_token: token,
            character_shell: Some(CharacterShell {
                canonical_character_id: "pilot".into(),
                origin_galaxy_id: galaxy.into(),
                display_name: format!("Pilot of {galaxy}"),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(ClientSupport {
                capabilities: supports.iter().map(ToString::to_string).collect(),
                asset_packs: packs
                    .map(|pack| sg_proto::AssetPackClaim {
                        pack_id: pack.into(),
                        catalog_hash: CHECKED.into(),
                    })
                    .into(),
            }),
            defer_ready,
        };
        let entered = self
            .manager
            .enter_space(galaxy, &support, 10, request, self.now);
        match entered.into_iter().next().unwrap().payload {
            Payload::EnterSpaceResp(answer) => answer,
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    fn pilot(&mut self, galaxy: &str) -> u64 {
        let answer = self.enter(galaxy, &PILOT, false);
        assert_eq!(answer.rejection, None);
        assert_eq!(answer.flight_speed, 200.0);
        answer.visit_id
    }

    /// Lets time pass, and sends a frame then.
    fn send(
        &mut self,
        galaxy: &str,
        visit_id: u64,
        frame: FlightFrame,
    ) -> Result<Vec<Delivery>, ErrorCode> {
        self.now.instant += Duration::from_millis(500);
        self.manager.sweep_expired_preparations(self.now.instant);
        let sent = self
            .manager
            .module_frame(galaxy, visit_id, ModuleFrame::from(frame));
        sent.map_err(|error| error.code())
    }

    fn fly(&mut self, galaxy: &str, visit_id: u64, intent: FlightIntent) -> Vec<Delivery> {
        let sent = self.send(galaxy, visit_id, FlightFrame::FlightIntent(intent));
        sent.unwrap()
    }

    fn events(&mut self) -> Vec<SpaceEvent> {
        let events = self.manager.take_events().into_iter();
        let events = events.map(|(_, event)| event);
        events
            .filter(|event| event.name != SpaceEvent::VISITOR_ENTERED)
            .collect()
    }
}

/// Rolled a quarter turn to the left, with the nose to the east and a little up.
fn banked() -> Rotation {
    Rotation::from_angles(FRAC_PI_2, -0.3, FRAC_PI_2)
}

fn pose(x: f32, y: f32, z: f32) -> FlightPose {
    FlightPose {
        position: Some(Vector3::new(x, y, z)),
        rotation: Some(banked()),
        velocity: Some(Vector3::new(60.0, 10.0, 0.0)),
        throttle: 0.5,
    }
}

fn intent(client_seq: u64, pose: FlightPose) -> FlightIntent {
    FlightIntent {
        client_seq,
        pose: Some(pose),
        ..Default::default()
    }
}

fn xwing() -> ShipLook {
    ShipLook {
        template_path: fixture::XWING.into(),
        asset_pack_id: fixture::PACK.into(),
        name: "Red Five".into(),
    }
}

fn shot(shot_seq: u64) -> ShotIntent {
    ShotIntent {
        shot_seq,
        weapon: "blaster.light".into(),
        mount: 1,
        origin: Some(Vector3::new(3.0, 0.0, 5.0)),
        direction: Some(Vector3::new(0.0, 0.0, 2.0)),
        ..Default::default()
    }
}

fn flight_frames(deliveries: &[Delivery]) -> Vec<(&str, FlightFrame)> {
    let frames = deliveries.iter().filter_map(|delivery| {
        let Payload::ModuleFrame(frame) = &delivery.payload else {
            return None;
        };
        let frame = FlightFrame::decode(frame)?.unwrap();
        Some((delivery.origin_galaxy_id.as_str(), frame))
    });
    frames.collect()
}

#[track_caller]
fn correction(deliveries: &[Delivery]) -> FlightCorrection {
    match &flight_frames(deliveries)[..] {
        [(_, FlightFrame::FlightCorrection(correction))] => *correction,
        other => panic!("expected only a correction, got {other:?}"),
    }
}

#[test]
fn a_bank_reaches_other_pilots_as_it_is_and_everyone_else_as_a_direction() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let blue = core.pilot("beta");
    let watcher = core.enter("gamma", &WATCHER, false);
    assert_eq!(watcher.flight_speed, 0.0);
    core.events();

    let first = FlightIntent {
        ship: Some(xwing()),
        ..intent(1, pose(40.0, 80.0, -20.0))
    };
    let told = core.fly("alpha", red, first.clone());
    let state = FlightState {
        recipient_visit_ids: vec![blue],
        visit_id: red,
        pose: first.pose,
        ship: Some(xwing()),
        jumped: false,
    };
    let [("beta", FlightFrame::FlightState(shown))] = &flight_frames(&told)[..] else {
        panic!("{told:?}");
    };
    // Exact up to what normalizing changes in the last digit.
    let off = |a: Rotation, b: Rotation| (a.x - b.x).abs() + (a.y - b.y).abs() + (a.w - b.w).abs();
    let rotation = shown.pose.unwrap().rotation.unwrap();
    assert!(off(rotation, banked()) < 1e-6);
    let mut shown = shown.clone();
    shown.pose.as_mut().unwrap().rotation = Some(banked());
    assert_eq!(shown, state);
    let flat: Vec<&Delivery> = told
        .iter()
        .filter(|delivery| matches!(delivery.payload, Payload::VisitorTransform(_)))
        .collect();
    let [Delivery {
        origin_galaxy_id,
        payload: Payload::VisitorTransform(VisitorTransform { transform, .. }),
        ..
    }] = &flat[..]
    else {
        panic!("{told:?}");
    };
    assert_eq!(origin_galaxy_id, "gamma");
    let transform = transform.unwrap();
    assert_eq!((transform.x, transform.y, transform.z), (40.0, 80.0, -20.0));
    assert!((transform.yaw - FRAC_PI_2).abs() < 1e-5);

    // The look is only told again if it changes, and to those who come later.
    let again = FlightIntent {
        client_seq: 2,
        ..first
    };
    let told = core.fly("alpha", red, again);
    let [(_, FlightFrame::FlightState(shown))] = &flight_frames(&told)[..] else {
        panic!("{told:?}");
    };
    assert_eq!(shown.ship, None);

    let events = core.events();
    let names: Vec<&str> = events.iter().map(|event| event.name.as_str()).collect();
    assert_eq!(names, [SpaceEvent::VISITOR_FLEW; 2]);
    let speed = events[0].data["speed"].as_f64().unwrap();
    assert!((speed - 60.0_f64.hypot(10.0)).abs() < 1e-3);
    let presence = core.manager.flight(red).unwrap();
    assert_eq!(presence.ship, Some(xwing()));
    assert_eq!(core.manager.flight(watcher.visit_id), None);
}

#[test]
fn whoever_loads_later_gets_every_ship_as_it_is_and_is_seen_as_one() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let first = FlightIntent {
        ship: Some(xwing()),
        ..intent(1, pose(40.0, 80.0, -20.0))
    };
    core.fly("alpha", red, first);
    let blue = core.enter("beta", &PILOT, true).visit_id;
    // Nothing of this comes before it is loaded.
    let told = core.fly("alpha", red, intent(2, pose(50.0, 80.0, -20.0)));
    assert_eq!(flight_frames(&told), []);
    let ready = core
        .manager
        .visit_ready("beta", blue, VisitReady::default(), core.now)
        .unwrap();
    let frames = flight_frames(&ready);
    let [("beta", FlightFrame::FlightState(ship)), ("alpha", FlightFrame::FlightState(new))] =
        &frames[..]
    else {
        panic!("{frames:?}");
    };
    assert_eq!(
        (ship.visit_id, &ship.recipient_visit_ids[..]),
        (red, &[blue][..])
    );
    assert_eq!(ship.ship, Some(xwing()));
    assert_eq!(
        ship.pose.unwrap().position,
        Some(Vector3::new(50.0, 80.0, -20.0))
    );
    assert!(ship.jumped);
    assert_eq!(
        (new.visit_id, &new.recipient_visit_ids[..]),
        (blue, &[red][..])
    );
}

#[test]
fn a_ship_that_goes_too_fast_too_far_or_into_something_is_put_back_once() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    core.pilot("beta");
    core.fly("alpha", red, intent(1, pose(0.0, 0.0, 100.0)));
    let mut placement = 0;
    for (seq, to, reason) in [
        (2, pose(0.0, 700.0, 100.0), MoveRejection::TooFast),
        (3, pose(0.0, 0.0, 245.0), MoveRejection::Unspecified),
        (4, pose(0.0, 0.0, 440.0 + 5.0), MoveRejection::Blocked),
    ] {
        core.now.instant += Duration::from_secs(1);
        let sent = FlightIntent {
            placement,
            ..intent(seq, to)
        };
        let told = core.fly("alpha", red, sent.clone());
        if reason == MoveRejection::Unspecified {
            assert_eq!(flight_frames(&told).len(), 1, "it flew");
            continue;
        }
        let back = correction(&told);
        assert_eq!((back.client_seq, back.reason()), (seq, reason));
        placement += 1;
        assert_eq!(back.placement, placement);
        assert_ne!(back.pose.unwrap().position, to.position);
        // What was on its way before the ship was put back does not count, nor does it bring another
        // correction.
        assert_eq!(core.fly("alpha", red, sent), []);
    }
    let ahead = FlightIntent {
        placement: 99,
        ..intent(9, pose(0.0, 0.0, 245.0))
    };
    let refused = core.send("alpha", red, FlightFrame::FlightIntent(ahead));
    assert_eq!(refused, Err(ErrorCode::UnexpectedPayload));
}

#[test]
fn the_edge_of_the_sector_holds_in_every_direction() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let mut y = 0.0;
    let mut seq = 0;
    let back = loop {
        seq += 1;
        y -= 100.0;
        let told = core.fly("alpha", red, intent(seq, pose(0.0, y, 0.0)));
        if let [(_, FlightFrame::FlightCorrection(back))] = &flight_frames(&told)[..] {
            break *back;
        }
        assert!(y > -4000.0);
    };
    assert_eq!(back.reason(), MoveRejection::OffFloor);
    let edge = back.pose.unwrap().position;
    assert_eq!(edge, Some(Vector3::new(0.0, -3000.0, 0.0)));
}

#[test]
fn numbers_that_are_no_flight_are_refused() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let good = pose(1.0, 2.0, 3.0);
    let turned = |w: f32| Some(Rotation { w, ..banked() });
    let nowhere = Some(Vector3::new(f32::INFINITY, 0.0, 0.0));
    for bad in [
        FlightPose {
            rotation: None,
            ..good
        },
        FlightPose {
            rotation: turned(f32::NAN),
            ..good
        },
        FlightPose {
            rotation: turned(3.0),
            ..good
        },
        FlightPose {
            position: nowhere,
            ..good
        },
        FlightPose {
            velocity: nowhere,
            ..good
        },
        FlightPose {
            throttle: f32::NAN,
            ..good
        },
    ] {
        let sent = core.send("alpha", red, FlightFrame::FlightIntent(intent(1, bad)));
        assert_eq!(sent, Err(ErrorCode::UnexpectedPayload), "{bad:?}");
    }
    let odd = ShipLook {
        template_path: "../../x.iff".into(),
        ..xwing()
    };
    let odd = FlightIntent {
        ship: Some(odd),
        ..intent(1, good)
    };
    let sent = core.send("alpha", red, FlightFrame::FlightIntent(odd));
    assert_eq!(sent, Err(ErrorCode::UnexpectedPayload));

    // A boast is cut down, and rounding is made good.
    let rounded = Rotation {
        x: 0.0,
        y: 0.0,
        z: 90.0 / 127.0,
        w: 90.0 / 127.0,
    };
    let boast = FlightPose {
        rotation: Some(rounded),
        velocity: Some(Vector3::new(0.0, 0.0, 9000.0)),
        throttle: 7.0,
        ..good
    };
    core.fly("alpha", red, intent(1, boast));
    let now = core.manager.flight(red).unwrap().pose;
    assert!((now.rotation.unwrap().w - FRAC_1_SQRT_2).abs() < 1e-6);
    let speed = now.velocity.unwrap().length();
    assert!((200.0..230.5).contains(&speed), "{speed}");
    assert_eq!(now.throttle, 1.0);
}

#[test]
fn a_velocity_whose_speed_is_no_number_gets_nowhere() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let blue = core.pilot("beta");
    core.fly("alpha", red, intent(1, pose(1.0, 2.0, 3.0)));
    let before = core.manager.flight(red);
    // Each part is finite, and only the length is not.
    for part in [3e38, f32::MAX, -f32::MAX] {
        let boast = FlightPose {
            velocity: Some(Vector3::new(part, part, part)),
            ..pose(2.0, 2.0, 3.0)
        };
        let sent = core.send("alpha", red, FlightFrame::FlightIntent(intent(2, boast)));
        assert_eq!(sent, Err(ErrorCode::UnexpectedPayload));
        let asked = ModuleFrame::from(FlightFrame::FlightIntent(intent(2, boast)));
        assert_eq!(core.manager.hook_question("alpha", red, &asked), None);
        let placed = core.manager.place_flight(SECTOR, red, boast, core.now);
        assert_eq!(placed.unwrap_err().code(), ErrorCode::UnexpectedPayload);
    }
    assert_eq!(core.manager.flight(red), before);

    // The fastest that still has a speed is cut down in both ways, to what clocks allow besides.
    let fast = FlightPose {
        velocity: Some(Vector3::new(0.0, f32::MAX, 0.0)),
        ..pose(2.0, 2.0, 3.0)
    };
    let slowed = |core: &Core, who| {
        let speed = core.manager.flight(who).unwrap().pose.velocity.unwrap().y;
        (200.0..230.5).contains(&speed)
    };
    core.fly("alpha", red, intent(2, fast));
    assert!(slowed(&core, red));
    let placed = core.manager.place_flight(SECTOR, blue, fast, core.now);
    placed.unwrap();
    assert!(slowed(&core, blue));
}

#[test]
fn scripts_are_not_asked_about_a_pilot_who_is_still_loading() {
    let mut core = Core::new();
    let red = core.enter("alpha", &PILOT, true).visit_id;
    let early = FlightFrame::FlightIntent(intent(1, pose(5.0, 0.0, 0.0)));
    let early = ModuleFrame::from(early);
    assert_eq!(core.manager.hook_question("alpha", red, &early), None);
    assert_eq!(core.manager.refuse_hook("alpha", red, &early), Ok(vec![]));
    let fired = ModuleFrame::from(FlightFrame::ShotIntent(shot(1)));
    assert_eq!(core.manager.hook_question("alpha", red, &fired), None);
    let sent = core.manager.module_frame("alpha", red, early.clone());
    assert_eq!(sent.unwrap_err().code(), ErrorCode::UnexpectedPayload);

    // Nothing of that has put the ship anywhere, so the same flight counts once the pilot is there.
    core.manager
        .visit_ready("alpha", red, VisitReady::default(), core.now)
        .unwrap();
    let question = core.manager.hook_question("alpha", red, &early);
    assert_eq!(question.unwrap().name, SpaceEvent::VISITOR_FLY);
}

#[test]
fn a_shot_is_passed_on_once_and_only_for_the_pilot_who_fired() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let blue = core.pilot("beta");
    let watcher = core.enter("gamma", &WATCHER, false).visit_id;
    core.events();
    let aimed = ShotIntent {
        target_visit_id: blue,
        target_entity_id: 99,
        data_json: r#"{"ammo":"green"}"#.into(),
        ..shot(5)
    };
    let told = core.send("alpha", red, FlightFrame::ShotIntent(aimed.clone()));
    let expected = ShotShown {
        recipient_visit_ids: vec![blue],
        visit_id: red,
        entity_id: 0,
        weapon: "blaster.light".into(),
        mount: 1,
        origin: aimed.origin,
        direction: Some(Vector3::new(0.0, 0.0, 1.0)),
        target_visit_id: blue,
        target_entity_id: 0,
    };
    let told = told.unwrap();
    assert_eq!(
        flight_frames(&told),
        [("beta", FlightFrame::ShotShown(expected))]
    );
    let events = core.events();
    let [event] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(event.name, SpaceEvent::FLIGHT_FIRED);
    assert_eq!((event.visit_id, event.entity_id), (Some(red), None));
    assert_eq!(event.data["target"], blue.to_string());
    assert_eq!(event.data["data"]["ammo"], "green");
    assert_eq!(event.data["dz"], 1.0);

    // The same report again, an older one, and what the other galaxy saw of it.
    for seq in [5, 4] {
        let again = core.send("alpha", red, FlightFrame::ShotIntent(shot(seq)));
        assert_eq!(again, Ok(vec![]));
    }
    let observed = core.send("beta", red, FlightFrame::ShotIntent(shot(6)));
    assert_eq!(observed, Err(ErrorCode::UnknownVisit));
    // Whoever only watches fires nothing.
    let watching = core.send("gamma", watcher, FlightFrame::ShotIntent(shot(1)));
    assert!(watching.is_err());
    let far = ShotIntent {
        origin: Some(Vector3::new(0.0, 0.0, 900.0)),
        ..shot(6)
    };
    let aimless = ShotIntent {
        direction: Some(Vector3::ZERO),
        ..shot(6)
    };
    let unnamed = ShotIntent {
        weapon: "Blaster!".into(),
        ..shot(6)
    };
    for bad in [far, aimless, unnamed, shot(0)] {
        let sent = core.send("alpha", red, FlightFrame::ShotIntent(bad.clone()));
        assert_eq!(sent, Err(ErrorCode::UnexpectedPayload), "{bad:?}");
    }
    assert_eq!(core.events(), []);
}

/// Whoever flies without the scene sees the shot, and nothing of the object that it is aimed at.
#[test]
fn a_shot_at_an_object_names_it_only_to_those_who_are_shown_it() {
    const BEACON: u64 = 3;
    let mut config = sector();
    let without_scene = [SYS_SPATIAL_V1, SYS_WORLD_V1, SYS_FLIGHT_V1];
    config.requirements.spectators = Some(without_scene.map(Into::into).into());
    let mut core = Core::new();
    core.manager.unhost(SECTOR, "");
    core.manager.host(config).unwrap();
    let red = core.pilot("alpha");
    let blue = core.pilot("beta");
    let watcher = core.enter("gamma", &without_scene, false);
    assert_eq!(watcher.role(), VisitRole::Spectator);
    assert!(watcher.flight_speed > 0.0 && !watcher.shows_objects);
    let watcher = watcher.visit_id;

    let told = |deliveries: &[Delivery]| -> Vec<(Vec<u64>, u64, u64)> {
        let frames = flight_frames(deliveries).into_iter();
        let shots = frames.map(|(_, frame)| match frame {
            FlightFrame::ShotShown(shot) => {
                assert_eq!((shot.visit_id, shot.mount), (red, 1));
                assert!(shot.origin.is_some() && shot.direction.is_some());
                let target = (shot.target_visit_id, shot.target_entity_id);
                (shot.recipient_visit_ids, target.0, target.1)
            }
            other => panic!("{other:?}"),
        });
        shots.collect()
    };
    let aimed = |shot_seq, target_visit_id, target_entity_id| {
        FlightFrame::ShotIntent(ShotIntent {
            target_visit_id,
            target_entity_id,
            ..shot(shot_seq)
        })
    };
    let fired = core.send("alpha", red, aimed(1, 0, BEACON)).unwrap();
    assert_eq!(
        told(&fired),
        [(vec![blue], 0, BEACON), (vec![watcher], 0, 0)]
    );
    // Everyone has the visitors.
    let fired = core.send("alpha", red, aimed(2, blue, 0)).unwrap();
    assert_eq!(
        told(&fired),
        [(vec![blue], blue, 0), (vec![watcher], blue, 0)]
    );

    let mut scripted = |target, audience: Option<&[u64]>| {
        let shot = Shot {
            weapon: "turret".into(),
            mount: 1,
            direction: Vector3::new(0.0, 3.0, 0.0),
            ..Default::default()
        };
        let shooter = Subject::Visit(red);
        let shown = core
            .manager
            .show_shot(SECTOR, shooter, Some(target), shot, audience);
        told(&shown.unwrap())
    };
    let beacon = Subject::Entity(BEACON);
    assert_eq!(
        scripted(beacon, None),
        [
            (vec![red], 0, BEACON),
            (vec![blue], 0, BEACON),
            (vec![watcher], 0, 0)
        ]
    );
    assert_eq!(scripted(beacon, Some(&[watcher])), [(vec![watcher], 0, 0)]);
    assert_eq!(
        scripted(Subject::Visit(blue), Some(&[watcher])),
        [(vec![watcher], blue, 0)]
    );
}

#[test]
fn what_the_core_says_about_flight_cannot_be_said_to_it() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    for frame in [
        FlightFrame::FlightCorrection(FlightCorrection::default()),
        FlightFrame::FlightState(FlightState::default()),
        FlightFrame::ShotShown(ShotShown::default()),
    ] {
        let sent = core.send("alpha", red, frame);
        assert_eq!(sent, Err(ErrorCode::UnexpectedPayload));
    }
    let on_foot = MoveIntent {
        target: Some(Transform::default()),
        ..Default::default()
    };
    assert!(core
        .manager
        .move_visitor("alpha", red, on_foot, core.now)
        .is_err());
}

#[test]
fn scripts_put_ships_anywhere_that_has_room() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let blue = core.pilot("beta");
    let there = pose(-1000.0, 200.0, 900.0);
    let told = core.manager.place_flight(SECTOR, red, there, core.now);
    let told = told.unwrap();
    let frames = flight_frames(&told);
    let [("alpha", FlightFrame::FlightCorrection(own)), ("beta", FlightFrame::FlightState(seen))] =
        &frames[..]
    else {
        panic!("{frames:?}");
    };
    assert_eq!((own.client_seq, own.placement), (0, 1));
    assert_eq!(own.reason(), MoveRejection::Unspecified);
    assert_eq!(own.pose.unwrap().position, there.position);
    assert!(seen.jumped);
    // What the ship did before it was put there is over.
    assert_eq!(core.fly("alpha", red, intent(1, pose(1.0, 0.0, 0.0))), []);
    let onwards = FlightIntent {
        placement: 1,
        ..intent(2, pose(-990.0, 200.0, 900.0))
    };
    assert_eq!(flight_frames(&core.fly("alpha", red, onwards)).len(), 1);

    let in_rock = pose(0.0, 0.0, 480.0);
    assert!(core
        .manager
        .place_flight(SECTOR, blue, in_rock, core.now)
        .is_err());
    let outside = pose(0.0, 0.0, 3001.0);
    assert!(core
        .manager
        .place_flight(SECTOR, blue, outside, core.now)
        .is_err());
    let watcher = core.enter("gamma", &WATCHER, false).visit_id;
    assert!(core
        .manager
        .place_flight(SECTOR, watcher, there, core.now)
        .is_err());
}

#[test]
fn scripts_can_refuse_or_change_a_flight_and_the_pilot_is_told() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    core.pilot("beta");
    let asked = ModuleFrame::from(FlightFrame::FlightIntent(intent(1, pose(5.0, 0.0, 0.0))));
    let question = core.manager.hook_question("alpha", red, &asked).unwrap();
    assert_eq!(question.name, SpaceEvent::VISITOR_FLY);
    assert_eq!(question.data["x"], 5.0);
    assert_eq!(core.manager.hook_question("beta", red, &asked), None);
    let told = core.manager.refuse_hook("alpha", red, &asked).unwrap();
    let back = correction(&told);
    assert_eq!((back.client_seq, back.placement), (1, 1));
    assert_eq!(back.pose.unwrap().position, Some(Vector3::ZERO));
    // By now it is from before the correction.
    assert_eq!(core.manager.hook_question("alpha", red, &asked), None);
    assert_eq!(core.manager.refuse_hook("alpha", red, &asked), Ok(vec![]));

    let changed = FlightFrame::FlightIntent(FlightIntent {
        placement: 1,
        ..intent(2, pose(0.0, 9.0, 0.0))
    });
    let changed = ModuleFrame::from(changed);
    let told = core
        .manager
        .redirect_flight("alpha", red, &changed, core.now);
    let told = told.unwrap().unwrap();
    let frames = flight_frames(&told);
    let [("alpha", FlightFrame::FlightCorrection(own)), ("beta", FlightFrame::FlightState(_))] =
        &frames[..]
    else {
        panic!("{frames:?}");
    };
    assert_eq!(own.placement, 2);
    assert_eq!(
        own.pose.unwrap().position,
        Some(Vector3::new(0.0, 9.0, 0.0))
    );

    // A shot that is refused was fired all the same, and is not asked about again.
    let fired = ModuleFrame::from(FlightFrame::ShotIntent(shot(1)));
    let question = core.manager.hook_question("alpha", red, &fired).unwrap();
    assert_eq!(question.name, SpaceEvent::FLIGHT_FIRE);
    assert_eq!(core.manager.refuse_hook("alpha", red, &fired), Ok(vec![]));
    assert_eq!(core.manager.hook_question("alpha", red, &fired), None);
}

#[test]
fn objects_of_a_sector_turn_in_every_direction_and_can_be_shown_to_fire() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    core.enter("gamma", &WATCHER, false);
    let place = Transform {
        x: 100.0,
        y: 40.0,
        ..Default::default()
    };
    let rounded = Rotation {
        w: banked().w * 1.01,
        ..banked()
    };
    let mut turn = |to| {
        let moved = core
            .manager
            .move_entity(SECTOR, "x", 3, place, Some(to), 180.0);
        moved.map(|told| match &told[0].payload {
            Payload::ModuleFrame(frame) => match SceneFrame::decode(frame).unwrap().unwrap() {
                SceneFrame::Moved(moved) => moved.orientation.unwrap(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
    };
    let told = turn(rounded).unwrap();
    let length = told.x.hypot(told.y).hypot(told.z.hypot(told.w));
    assert!((length - 1.0).abs() < 1e-6);
    assert!(turn(Rotation::default()).is_err());

    let from_beacon = Shot {
        weapon: "turret".into(),
        direction: Vector3::new(0.0, 3.0, 0.0),
        ..Default::default()
    };
    let mut show = |who, shot: Shot| {
        let target = Some(Subject::Visit(red));
        core.manager.show_shot(SECTOR, who, target, shot, None)
    };
    let told = show(Subject::Entity(3), from_beacon.clone()).unwrap();
    let frames = flight_frames(&told);
    let [("alpha", FlightFrame::ShotShown(shown))] = &frames[..] else {
        panic!("{frames:?}");
    };
    assert_eq!((shown.visit_id, shown.entity_id), (0, 3));
    assert_eq!(
        (shown.target_visit_id, shown.recipient_visit_ids[0]),
        (red, red)
    );
    assert!(show(Subject::Entity(77), from_beacon).is_err());
}

#[test]
fn an_effect_is_seen_as_far_as_ships_are() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let blast = ScenePerformance {
        transform: Some(Transform {
            x: 1500.0,
            ..Default::default()
        }),
        effect: "clienteffect/combat_ship_hit_death.cef".into(),
        ..Default::default()
    };
    let told = core.manager.perform(SECTOR, blast, None).unwrap();
    let Payload::ModuleFrame(frame) = &told[0].payload else {
        panic!("{told:?}");
    };
    let Some(Ok(SceneFrame::Performance(shown))) = SceneFrame::decode(frame) else {
        panic!("{frame:?}");
    };
    assert_eq!(shown.recipient_visit_ids, [red]);
}

#[test]
fn a_galaxy_without_flight_is_told_so_unless_it_may_watch() {
    let mut config = sector();
    config.requirements.spectators = None;
    let mut core = Core::new();
    core.manager.unhost(SECTOR, "");
    core.manager.host(config).unwrap();
    let refused = core.enter("gamma", &WATCHER, false).rejection.unwrap();
    assert_eq!(refused.code(), ErrorCode::AdmissionRejected);
    let missing = refused.missing_from_galaxy.unwrap();
    assert_eq!(missing.requirements, [SYS_FLIGHT_V1]);

    let mut undeclared = sector();
    let flight = SYS_FLIGHT_V1.into();
    undeclared.space_id = "other".into();
    undeclared.requirements.requires.remove(&flight);
    let error = core.manager.host(undeclared).unwrap_err();
    assert!(matches!(error, HostError::UndeclaredNeed { missing, .. } if missing == SYS_FLIGHT_V1));
}

#[test]
fn nothing_is_left_of_a_pilot_who_is_gone() {
    let mut core = Core::new();
    let red = core.pilot("alpha");
    let blue = core.pilot("beta");
    core.fly("alpha", red, intent(1, pose(9.0, 9.0, 9.0)));
    core.manager.adapter_disconnected("alpha");
    assert_eq!(core.manager.flight(red), None);
    let told = core.fly("beta", blue, intent(1, pose(9.0, 0.0, 0.0)));
    assert_eq!(told, []);
    let again = core.pilot("alpha");
    let start = core.manager.flight(again).unwrap();
    assert_eq!(start.pose.position, Some(Vector3::ZERO));
    assert_eq!(start.ship, None);
}
