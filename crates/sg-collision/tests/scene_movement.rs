//! Movement through whole scenes: outdoors, into buildings and out again.

use std::f32::consts::{FRAC_PI_2, PI};

use sg_collision::{
    classic_cantina_collision, compile_building, house_iff_fixture, Aabb, Airspace, Area, Bounds,
    BuildingLayout, Ground, GroundError, MoveIntent, MoveState, MoveVerdict, NoPlace, Outside,
    Placement, RejectReason, SceneCollision, SceneMetadata, Shape, Solid, SolidThing, Vec3,
};

const FLOOR: f32 = 0.3;

fn house(rooms: u32) -> BuildingLayout {
    let files = house_iff_fixture(rooms);
    compile_building(&files.pob_bytes, &files.flr_files, SceneMetadata::default()).unwrap()
}

fn at(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3::new(x, y, z)
}

fn placed(position: Vec3, yaw: f32) -> Placement {
    Placement { position, yaw }
}

fn field() -> Ground {
    let area = Area {
        min: [-100.0, -100.0],
        max: [100.0, 100.0],
    };
    Ground::flat(area, 0.0).unwrap()
}

/// Two houses on a field: `north` 10 m along z, and `east`, turned to face the west.
fn village(ground: Ground) -> SceneCollision {
    let buildings = [
        (
            "north".to_owned(),
            placed(at(0.0, 0.0, 10.0), 0.0),
            house(2),
        ),
        (
            "east".to_owned(),
            placed(at(30.0, 0.0, 0.0), FRAC_PI_2),
            house(3),
        ),
    ];
    let outside = Outside::Ground(ground);
    SceneCollision::new(SceneMetadata::default(), outside, buildings, vec![], vec![])
}

fn somebody(cell_id: u32, position: Vec3) -> MoveState {
    MoveState {
        cell_id,
        position,
        yaw: 0.0,
    }
}

fn intent(cell_id: impl Into<Option<u32>>, position: Vec3) -> MoveIntent {
    MoveIntent {
        cell_id: cell_id.into(),
        position,
        yaw: 0.0,
    }
}

/// Moves within a second, and stays put if that is not possible.
fn go(
    scene: &SceneCollision,
    state: &mut MoveState,
    cell_id: impl Into<Option<u32>>,
    position: Vec3,
) -> Result<(), RejectReason> {
    match scene.validate_move(state, &intent(cell_id, position), 1.0) {
        MoveVerdict::Accepted {
            cell_id,
            position,
            yaw,
        } => {
            *state = MoveState {
                cell_id,
                position,
                yaw,
            };
            Ok(())
        }
        MoveVerdict::Rejected {
            reason,
            corrected_cell_id,
            corrected_position,
        } => {
            assert_eq!(corrected_cell_id, state.cell_id);
            assert_eq!(corrected_position, state.position);
            Err(reason)
        }
    }
}

#[track_caller]
fn assert_near(actual: Vec3, expected: Vec3) {
    assert!(
        actual.distance_3d(expected) < 0.01,
        "{actual:?} is not {expected:?}"
    );
}

#[test]
fn a_visitor_walks_from_the_field_through_one_house_and_into_the_next() {
    let scene = village(field());
    let mut han = somebody(0, at(0.0, 0.0, 5.0));

    go(&scene, &mut han, 0, at(0.0, 0.3, 9.0)).expect("onto the porch");
    assert_eq!((han.cell_id, han.position.y), (0, FLOOR));
    // The client reports the new cell together with a position in the building.
    go(&scene, &mut han, 1, at(0.0, FLOOR, 1.0)).expect("through the front door");
    assert_eq!(han.cell_id, 1);
    go(&scene, &mut han, 1, at(0.0, FLOOR, 5.0)).unwrap();
    go(&scene, &mut han, 2, at(0.5, FLOOR, 8.0)).expect("into the back room");
    assert_eq!(han.cell_id, 2);
    go(&scene, &mut han, 1, at(0.0, FLOOR, 4.0)).unwrap();
    go(&scene, &mut han, 0, at(0.0, FLOOR, 8.0)).expect("out again, in the map's coordinates");
    assert_eq!(han.cell_id, 0);
    assert_near(han.position, at(0.0, FLOOR, 8.0));

    go(&scene, &mut han, 0, at(0.0, 0.0, 2.0)).unwrap();
    for x in [5.0, 10.0, 15.0, 20.0, 25.0, 29.0] {
        go(&scene, &mut han, 0, at(x, 0.0, 0.0)).unwrap();
    }
    // The cells of the second house follow on those of the first. Its z runs along the map's x.
    go(&scene, &mut han, 3, at(0.0, FLOOR, 1.0)).expect("into the house in the east");
    assert_eq!(han.cell_id, 3);
    assert_near(scene.on_map(3, han.position).unwrap(), at(31.0, FLOOR, 0.0));
    go(&scene, &mut han, 4, at(0.0, FLOOR, 7.0)).unwrap();
    go(&scene, &mut han, 5, at(0.0, FLOOR, 13.0)).unwrap();
    assert_eq!(scene.building_of(5).unwrap().id, "east");
}

#[test]
fn a_door_counts_even_if_the_client_reports_the_cell_too_early_or_too_late() {
    let scene = village(field());

    // Still in the old cell, with a position beyond the door.
    let mut han = somebody(0, at(0.0, FLOOR, 9.0));
    go(&scene, &mut han, 0, at(0.0, FLOOR, 11.0)).unwrap();
    assert_eq!(han.cell_id, 1);
    assert_near(han.position, at(0.0, FLOOR, 1.0));
    go(&scene, &mut han, 1, at(0.0, FLOOR, -1.0)).unwrap();
    assert_eq!(han.cell_id, 0);
    assert_near(han.position, at(0.0, FLOOR, 9.0));

    // Already in the new cell, right before the door.
    let mut han = somebody(0, at(0.0, FLOOR, 9.0));
    go(&scene, &mut han, 1, at(0.0, FLOOR, -0.2)).unwrap();
    assert_eq!(han.cell_id, 0);
    go(&scene, &mut han, 1, at(0.0, FLOOR, 0.1)).unwrap();
    assert_eq!(han.cell_id, 1);
    go(&scene, &mut han, 0, at(0.0, FLOOR, 10.05)).unwrap();
    go(&scene, &mut han, 0, at(0.0, FLOOR, 9.0)).unwrap();
    assert_eq!(han.cell_id, 0);

    // A cell that is nowhere near is a lie.
    let away = go(&scene, &mut han, 4, at(0.0, FLOOR, 3.0));
    assert!(away.is_err(), "{away:?}");
    let mut han = somebody(0, at(-3.0, 0.0, 9.0));
    let through_wall = go(&scene, &mut han, 1, at(-3.0, FLOOR, 1.0));
    assert!(through_wall.is_err(), "{through_wall:?}");
}

#[test]
fn walls_stop_visitors_from_either_side_however_they_approach() {
    let scene = village(field());
    let mut han = somebody(0, at(-3.0, 0.0, 9.0));
    let into_wall = go(&scene, &mut han, 0, at(-3.0, 0.0, 11.0));
    assert_eq!(into_wall, Err(RejectReason::WallCollision));

    // In tiny steps, as far as they go.
    let mut z = 9.0;
    while z < 11.0 {
        if go(&scene, &mut han, 0, at(-3.0, 0.0, z)).is_err() {
            break;
        }
        z += 0.007;
    }
    assert!(han.position.z < 10.0, "{han:?}");
    go(&scene, &mut han, 0, at(-3.0, 0.0, 9.0)).expect("away from the wall");

    let mut leia = somebody(1, at(-3.0, FLOOR, 1.0));
    let out = go(&scene, &mut leia, 0, at(-3.0, 0.0, 9.0));
    assert_eq!(out, Err(RejectReason::WallCollision));
    let across = go(&scene, &mut leia, 2, at(-3.0, FLOOR, 7.0));
    assert_eq!(across, Err(RejectReason::WallCollision));
}

#[test]
fn nobody_outdoors_is_too_fast_or_beyond_the_edge_or_off_the_ground() {
    let mut ground = field();
    ground.area.max = [20.0, 20.0];
    let scene = village(ground);
    let mut han = somebody(0, at(18.0, 0.0, 0.0));
    let result = go(&scene, &mut han, 0, at(5.0, 0.0, 0.0));
    assert_eq!(result, Err(RejectReason::SpeedExceeded));
    let result = go(&scene, &mut han, 0, at(21.0, 0.0, 0.0));
    assert_eq!(result, Err(RejectReason::OutOfFloor));
    let result = go(&scene, &mut han, 0, at(18.0, 9.0, 1.0));
    assert_eq!(result, Err(RejectReason::StepHeightExceeded));
    let result = go(&scene, &mut han, 0, at(f32::NAN, 0.0, 1.0));
    assert_eq!(result, Err(RejectReason::NonFiniteCoordinates));
    let result = go(&scene, &mut han, 9, at(18.0, 0.0, 1.0));
    assert_eq!(result, Err(RejectReason::UnknownCell));
    go(&scene, &mut han, 0, at(18.0, 1.0, 1.0)).expect("a jump");
    assert_eq!(han.position.y, 0.0);

    // The way counts on the map, not between coordinates of different buildings.
    let mut leia = somebody(3, at(0.0, FLOOR, 1.0));
    let result = go(&scene, &mut leia, 0, at(0.0, FLOOR, 1.0));
    assert_eq!(result, Err(RejectReason::SpeedExceeded));
}

#[test]
fn the_ground_has_hills_water_and_places_that_nobody_can_walk_on() {
    // Rises along x: gently up to 10, then steeply. Lower than the water at negative x.
    let mut samples = String::from("# x z height blocked\n");
    for z in (0..=20).step_by(2) {
        for x in (-10..=20).step_by(2) {
            let height = if x <= 10 {
                x as f32 * 0.3
            } else {
                3.0 + (x - 10) as f32 * 2.0
            };
            let blocked = u8::from(z == 20 && x == 0);
            samples += &format!("{x} {z} {height} {blocked}\n");
        }
    }
    let mut ground = Ground::from_samples(&samples).unwrap();
    assert_eq!(ground.height(5.0, 3.0), Some(1.5));
    let read = Ground::from_bytes(&ground.to_bytes()).unwrap();
    assert_eq!(read, ground);
    ground.water = Some(-1.0);
    ground.max_slope = Some(1.0);
    let outside = Outside::Ground(ground);
    let scene = SceneCollision::new(SceneMetadata::default(), outside, [], vec![], vec![]);

    let mut han = somebody(0, at(6.0, 1.8, 4.0));
    go(&scene, &mut han, 0, at(9.0, 2.5, 4.0)).expect("uphill");
    assert_near(han.position, at(9.0, 2.7, 4.0));
    let steep = go(&scene, &mut han, 0, at(11.0, 4.0, 4.0));
    assert_eq!(steep, Err(RejectReason::StepHeightExceeded));

    let mut han = somebody(0, at(-3.0, -0.9, 4.0));
    go(&scene, &mut han, 0, at(-8.0, -1.0, 4.0)).expect("swims");
    assert_eq!(han.position.y, -1.0);
    go(&scene, &mut han, 0, at(-8.0, -2.4, 5.0)).expect("wades");
    assert_near(han.position, at(-8.0, -2.4, 5.0));

    let mut han = somebody(0, at(-3.0, -0.9, 19.0));
    let blocked = go(&scene, &mut han, 0, at(2.5, 0.9, 19.0));
    assert_eq!(blocked, Err(RejectReason::WallCollision));
    assert_eq!(scene.stand(0, at(0.0, 0.0, 19.0)), Err(NoPlace::Blocked));
}

#[test]
fn samples_must_form_a_grid() {
    let gap = Ground::from_samples("0 0 1\n2 0 1\n0 2 1\n2 2 1\n0 4 1\n");
    assert!(matches!(gap, Err(GroundError::NotAGrid(_))), "{gap:?}");
    let uneven = Ground::from_samples("0 0 1\n2 0 1\n5 0 1\n0 2 1\n2 2 1\n5 2 1\n");
    assert!(
        matches!(uneven, Err(GroundError::NotAGrid(_))),
        "{uneven:?}"
    );
    let twice = Ground::from_samples("0 0 1\n0 0 1\n0 2 1\n2 2 1\n");
    assert!(matches!(twice, Err(GroundError::NotAGrid(_))), "{twice:?}");
    let words = Ground::from_samples("0 0 1\nhigh\n");
    assert!(
        matches!(words, Err(GroundError::Line { line: 2, .. })),
        "{words:?}"
    );

    let mut file = field().to_bytes();
    assert_eq!(
        Ground::from_bytes(&file[..20]),
        Err(GroundError::Damaged("it is too short"))
    );
    *file.last_mut().unwrap() = 1;
    assert!(matches!(
        Ground::from_bytes(&file),
        Err(GroundError::Damaged(_))
    ));
    assert_eq!(Ground::from_bytes(b"SGCL"), Err(GroundError::NotGround));
}

#[test]
fn ground_is_neither_too_fine_nor_too_far_out() {
    let flat = |width: f32, depth: f32| {
        let area = Area {
            min: [0.0, 0.0],
            max: [width, depth],
        };
        Ground::flat(area, 0.0)
    };
    assert_eq!(flat(1e-10, 1e-10), Err(GroundError::TooFine(1e-10)));
    assert_eq!(flat(1e-10, 100.0), Err(GroundError::TooFine(1e-10)));
    assert_eq!(flat(100.0, 1e-10), Err(GroundError::TooFine(1e-10)));
    assert_eq!(flat(1.0, 1e38), Err(GroundError::TooLarge));
    assert_eq!(flat(1e38, 1e38), Err(GroundError::TooFar));
    let few = Ground::new([0.0, 0.0], 1e-10, 2, 2, vec![0.0; 4]);
    assert_eq!(few, Err(GroundError::TooFine(1e-10)));
    let fine = Ground::from_samples("0 0 1\n1e-10 0 1\n0 1e-10 1\n1e-10 1e-10 1\n");
    assert_eq!(fine, Err(GroundError::TooFine(1e-10)));
    // A grid far out has no room between the numbers for its samples.
    let far = Ground::new([1e12, 0.0], 1.0, 2, 2, vec![0.0; 4]);
    assert_eq!(far, Err(GroundError::TooFar));
    assert!(flat(0.5, 100.0).is_ok());
}

#[test]
fn solids_stop_visitors_next_to_them_but_not_above() {
    let tree = Solid {
        placement: placed(at(0.0, 0.0, 0.0), 0.0),
        shape: Shape::Circle { radius: 1.0 },
        height: 6.0,
    };
    let bar = Solid {
        placement: placed(at(10.0, 0.0, 0.0), FRAC_PI_2),
        shape: Shape::Box {
            width: 8.0,
            depth: 0.5,
        },
        height: 1.2,
    };
    let mut scene = village(field());
    scene.solids = vec![tree, bar];
    let blocked = Err(RejectReason::WallCollision);
    let mut han = somebody(0, at(-3.0, 0.0, 0.0));
    assert_eq!(go(&scene, &mut han, 0, at(3.0, 0.0, 0.0)), blocked);
    go(&scene, &mut han, 0, at(-3.0, 0.0, 1.5)).unwrap();
    go(&scene, &mut han, 0, at(3.0, 0.0, 1.5)).expect("around the tree");
    // The width of the turned bar is along z.
    let mut han = somebody(0, at(8.0, 0.0, 3.0));
    assert_eq!(go(&scene, &mut han, 0, at(12.0, 0.0, 3.0)), blocked);
    let mut han = somebody(0, at(8.0, 0.0, 5.0));
    go(&scene, &mut han, 0, at(12.0, 0.0, 5.0)).unwrap();
    assert_eq!(scene.stand(0, at(0.5, 0.0, 0.0)), Err(NoPlace::InsideSolid));
    let mut stuck = somebody(0, at(0.5, 0.0, 0.0));
    go(&scene, &mut stuck, 0, at(3.0, 0.0, 0.0)).expect("gets out");
}

/// A house in empty space, 10 m up, that is turned around: its door faces along z.
fn station() -> SceneCollision {
    let bounds = Aabb {
        min: at(-50.0, -10.0, -50.0),
        max: at(50.0, 40.0, 50.0),
    };
    let station = [(
        "station".to_owned(),
        placed(at(0.0, 10.0, 10.0), PI),
        house(1),
    )];
    let outside = Outside::Open(bounds);
    SceneCollision::new(SceneMetadata::default(), outside, station, vec![], vec![])
}

#[test]
fn empty_space_has_no_ground_but_edges_and_buildings() {
    let scene = station();
    let mut han = somebody(0, at(0.0, 2.0, 20.0));
    go(&scene, &mut han, 0, at(0.0, 7.0, 17.0)).expect("floats up");
    assert_eq!(han.position.y, 7.0);
    let straight_up = go(&scene, &mut han, 0, at(0.0, 20.0, 17.0));
    assert_eq!(straight_up, Err(RejectReason::SpeedExceeded));
    go(&scene, &mut han, 0, at(0.0, 10.0, 13.0)).unwrap();
    go(&scene, &mut han, 1, at(0.0, FLOOR, 1.0)).expect("goes in");
    assert_eq!(han.cell_id, 1);
    go(&scene, &mut han, 0, at(0.0, 10.0 + FLOOR, 12.0)).expect("goes out");
    let mut han = somebody(0, at(0.0, 39.0, 0.0));
    let beyond = go(&scene, &mut han, 0, at(0.0, 41.0, 0.0));
    assert_eq!(beyond, Err(RejectReason::OutOfFloor));
}

#[test]
fn heights_count_on_the_way_through_a_door_into_empty_space() {
    let scene = station();
    let inside = somebody(1, at(0.0, FLOOR, 1.0));
    let mut han = inside;
    let far_up = go(&scene, &mut han, 0, at(0.0, 39.0, 12.0));
    assert_eq!(far_up, Err(RejectReason::SpeedExceeded));
    let up = somebody(0, at(0.0, 39.0, 12.0));
    let metres = scene.distance(&inside, &up);
    assert!((28.0..29.5).contains(&metres), "{metres}");
    assert_eq!(scene.distance(&up, &inside), metres);
    let mut leia = up;
    let far_down = go(&scene, &mut leia, 1, at(0.0, FLOOR, 1.0));
    assert_eq!(far_down, Err(RejectReason::SpeedExceeded));
    // Within a building, only the way along the floor counts, as in every other scene.
    let across = somebody(1, at(3.0, FLOOR + 0.5, 1.0));
    assert_eq!(scene.distance(&inside, &across), 3.0);
}

#[test]
fn a_cell_that_somebody_left_does_not_hide_how_far_they_went() {
    let scene = station();
    let inside = somebody(1, at(0.0, FLOOR, 1.0));
    for out_of_date in [Some(1), None] {
        // 3 m along the floor, but 29 m up once out of the door.
        let mut han = inside;
        let far_up = go(&scene, &mut han, out_of_date, at(0.0, 29.0, -2.0));
        assert_eq!(far_up, Err(RejectReason::SpeedExceeded));
        let far_down = go(&scene, &mut han, out_of_date, at(0.0, -15.0, -2.0));
        assert_eq!(far_down, Err(RejectReason::SpeedExceeded));
        go(&scene, &mut han, out_of_date, at(0.0, 2.0, -2.0)).expect("a little up");
        assert_eq!(han.cell_id, 0);
        assert_near(han.position, at(0.0, 12.0, 12.0));
        assert!(scene.distance(&inside, &han) > 3.4);
    }
}

#[test]
fn solids_and_rooms_stop_visitors_from_above_and_below() {
    let mut scene = station();
    scene.solids = vec![
        Solid {
            placement: placed(at(20.0, 0.0, 20.0), 0.0),
            shape: Shape::Box {
                width: 2.0,
                depth: 2.0,
            },
            height: 2.0,
        },
        Solid {
            placement: placed(at(-20.0, 0.0, 20.0), 0.0),
            shape: Shape::Circle { radius: 1.0 },
            height: 2.0,
        },
    ];
    let blocked = Err(RejectReason::WallCollision);
    for x in [20.0, -20.0] {
        let mut han = somebody(0, at(x, 3.0, 20.0));
        assert_eq!(go(&scene, &mut han, 0, at(x, -2.5, 20.0)), blocked);
        // Neither straight through, nor diagonally with both ends beside it.
        assert_eq!(go(&scene, &mut han, 0, at(x + 0.5, 0.0, 20.0)), blocked);
        let mut leia = somebody(0, at(x - 2.0, 3.0, 20.0));
        assert_eq!(go(&scene, &mut leia, 0, at(x + 2.0, -2.0, 20.0)), blocked);
        go(&scene, &mut han, 0, at(x, 2.0, 20.0)).expect("lands on it");
        assert_eq!(han.position.y, 2.0);
        let mut below = somebody(0, at(x, -4.0, 20.0));
        assert_eq!(go(&scene, &mut below, 0, at(x, 2.5, 20.0)), blocked);
        go(&scene, &mut below, 0, at(x, -2.0, 20.0)).expect("stays under it");
        let mut beside = somebody(0, at(x + 1.5, 3.0, 20.0));
        go(&scene, &mut beside, 0, at(x + 1.5, -2.5, 20.0)).expect("falls past it");
    }
    // The rooms of the station are behind its door, not under its roof.
    let mut han = somebody(0, at(0.0, 14.0, 7.0));
    assert_eq!(go(&scene, &mut han, 0, at(0.0, 10.5, 7.0)), blocked);
    assert_eq!(go(&scene, &mut han, 0, at(0.0, 8.0, 7.0)), blocked);
}

/// Ground whose heights are those of `heights` along x, 1 m apart, and the same along z.
fn slope(heights: &[f32], max_slope: f32) -> SceneCollision {
    let rows = 4;
    let all: Vec<f32> = (0..rows).flat_map(|_| heights).copied().collect();
    let mut ground = Ground::new([0.0, 0.0], 1.0, heights.len() as u32, rows, all).unwrap();
    ground.max_slope = Some(max_slope);
    let outside = Outside::Ground(ground);
    SceneCollision::new(SceneMetadata::default(), outside, [], vec![], vec![])
}

#[test]
fn a_slope_counts_all_the_way_and_not_only_where_somebody_stops() {
    let too_steep = Err(RejectReason::StepHeightExceeded);
    let step = slope(&[0.0, 0.0, 4.0, 4.0], 1.0);
    let mut han = somebody(0, at(0.5, 0.0, 1.5));
    assert_eq!(go(&step, &mut han, 0, at(2.5, 4.0, 1.5)), too_steep);
    let mut han = somebody(0, at(0.5, 0.0, 0.2));
    assert_eq!(go(&step, &mut han, 0, at(2.5, 4.0, 2.7)), too_steep);
    let mut han = somebody(0, at(2.5, 4.0, 1.5));
    go(&step, &mut han, 0, at(0.5, 0.0, 1.5)).expect("down again");
    // A ridge is as high on the other side as on this one.
    let ridge = slope(&[0.0, 0.0, 1.9, 0.0, 0.0], 1.0);
    let mut han = somebody(0, at(0.5, 0.0, 1.5));
    assert_eq!(go(&ridge, &mut han, 0, at(3.5, 0.0, 1.5)), too_steep);
    let gentle = slope(&[0.0, 0.0, 0.9, 1.8], 1.0);
    let mut han = somebody(0, at(0.5, 0.0, 1.5));
    go(&gentle, &mut han, 0, at(2.5, 1.35, 1.5)).expect("not too steep");
}

#[test]
fn steep_ground_counts_from_where_it_comes_out_of_a_porch() {
    // Its surface is that of the porch, 0.3, at x = 1.15.
    let heights = vec![-10.0, 6.0, -10.0, 6.0];
    let mut ground = Ground::new([-4.0, -4.0], 8.0, 2, 2, heights).unwrap();
    ground.max_slope = Some(1.0);
    let house = ("house".to_owned(), placed(Vec3::ZERO, 0.0), house(1));
    let outside = Outside::Ground(ground);
    let scene = SceneCollision::new(SceneMetadata::default(), outside, [house], vec![], vec![]);
    let mut han = somebody(0, at(0.0, FLOOR, -1.0));
    let up = go(&scene, &mut han, 0, at(1.28, 0.56, -1.0));
    assert_eq!(up, Err(RejectReason::StepHeightExceeded));
    go(&scene, &mut han, 0, at(1.1, FLOOR, -1.0)).expect("on the porch");
    assert_near(han.position, at(1.1, FLOOR, -1.0));
}

/// Two houses that face each other, so that the porch of `upper` is over that of the other one. Both
/// reach from -2 to 0 along z.
fn facing(ground: f32, upper: BuildingLayout) -> SceneCollision {
    let area = Area {
        min: [-100.0, -100.0],
        max: [100.0, 100.0],
    };
    let buildings = [
        ("lower".to_owned(), placed(Vec3::ZERO, 0.0), house(1)),
        ("upper".to_owned(), placed(at(0.0, 1.0, -2.0), PI), upper),
    ];
    let outside = Outside::Ground(Ground::flat(area, ground).unwrap());
    SceneCollision::new(SceneMetadata::default(), outside, buildings, vec![], vec![])
}

#[test]
fn a_solid_counts_wherever_somebody_changes_from_one_porch_to_another() {
    let blocked = Err(RejectReason::WallCollision);
    let mut scene = facing(0.0, house(1));
    let (low, high) = (at(0.75, 0.3, -1.5), at(0.75, 1.3, -0.5));
    let walk = |scene: &SceneCollision, from: Vec3, to: Vec3| {
        let mut han = somebody(0, from);
        go(scene, &mut han, 0, to).map(|()| assert_near(han.position, to))
    };
    assert_eq!(walk(&scene, low, high), Ok(()));
    scene.solids = vec![pillar(at(0.75, 0.3, -1.075), 0.05, 0.8)];
    assert_eq!(walk(&scene, low, high), blocked);

    // Halfway up, at -1, the upper porch becomes the nearer one.
    for step in (0..=32).filter(|step| !(14..=18).contains(step)) {
        let z = -1.4 + 0.025 * step as f32;
        let (on_lower, on_upper) = (z < -1.0, z > -1.0);
        for (from, to) in [(low, high), (high, low)] {
            scene.solids = vec![pillar(at(0.75, 0.3, z), 0.05, 0.8)];
            let expected = if on_lower { blocked } else { Ok(()) };
            assert_eq!(
                walk(&scene, from, to),
                expected,
                "below the upper one at {z}"
            );
            scene.solids = vec![pillar(at(0.75, 2.2, z), 0.05, 1.0)];
            let expected = if on_upper { blocked } else { Ok(()) };
            assert_eq!(
                walk(&scene, from, to),
                expected,
                "above the lower one at {z}"
            );
        }
    }
}

/// The porches reach up to 2 along x, and places a little further out still count as on them.
#[test]
fn a_solid_counts_along_the_very_edge_of_two_porches() {
    let mut scene = facing(0.0, house(1));
    let walk = |scene: &SceneCollision, x: f32| {
        let mut han = somebody(0, at(x, 0.3, -1.5));
        let to = at(x, 1.3, -0.5);
        go(scene, &mut han, 0, to).map(|()| assert_near(han.position, to))
    };
    for x in [2.0, 2.000_002, 2.000_005, 2.000_008] {
        scene.solids.clear();
        assert_eq!(walk(&scene, x), Ok(()), "at {x}");
        // On the lower porch, just before the upper one becomes the nearer one.
        scene.solids = vec![pillar(at(x, 0.3, -1.075), 0.05, 0.5)];
        let blocked = Err(RejectReason::WallCollision);
        assert_eq!(walk(&scene, x), blocked, "at {x}");
        // Below the upper one, just after that.
        scene.solids = vec![pillar(at(x, 0.3, -0.925), 0.05, 0.5)];
        assert_eq!(walk(&scene, x), Ok(()), "at {x}");
    }
}

/// The upper porch is a height that no `f32` stands for, and the highest that one can get onto.
#[test]
fn a_solid_counts_on_a_porch_that_is_just_within_reach() {
    // The further from the middle of the map, the less exact places are.
    let moved = [
        Vec3::ZERO,
        at(0.0, 256.0, 0.0),
        at(0.0, -256.0, 0.0),
        at(0.0, 6000.0, 0.0),
        at(-7000.0, 256.0, 7000.0),
    ];
    for by in moved {
        let there = |x: f32, y: f32, z: f32| at(x + by.x, y + by.y, z + by.z);
        let area = Area {
            min: [by.x - 100.0, by.z - 100.0],
            max: [by.x + 100.0, by.z + 100.0],
        };
        let buildings = [
            ("lower".to_owned(), placed(by, 0.0), house(1)),
            (
                "upper".to_owned(),
                placed(there(0.0, 1.0, -2.0), PI),
                house(1),
            ),
        ];
        let outside = Outside::Ground(Ground::flat(area, by.y).unwrap());
        let limits = SceneMetadata::default();
        let mut scene = SceneCollision::new(limits, outside, buildings, vec![], vec![]);
        let (low, high) = (there(0.75, 0.3, -1.125), there(0.75, 1.3, -0.875));
        let walk = |scene: &SceneCollision| {
            let mut han = somebody(0, low);
            go(scene, &mut han, 0, high).map(|()| assert_near(han.position, high))
        };
        assert_eq!(walk(&scene), Ok(()), "{by:?}");
        scene.solids = vec![pillar(there(0.75, 2.2, -0.9375), 0.03, 1.0)];
        assert_eq!(walk(&scene), Err(RejectReason::WallCollision), "{by:?}");
        // Below the upper one, where only somebody on the lower one would run into it.
        scene.solids = vec![pillar(there(0.75, 0.3, -0.9375), 0.03, 0.5)];
        assert_eq!(walk(&scene), Ok(()), "{by:?}");
    }
}

/// A house that stands so high that its porch and the ground are equally near to where somebody goes,
/// up to how that is rounded.
#[test]
fn a_solid_counts_where_somebody_is_put_who_leaves_a_house() {
    let area = Area {
        min: [-100.0, -100.0],
        max: [100.0, 100.0],
    };
    let house = (
        "house".to_owned(),
        placed(at(0.0, 10.0, 0.0), 0.0),
        house(1),
    );
    let outside = Outside::Ground(Ground::flat(area, 9.8).unwrap());
    let limits = SceneMetadata::default();
    let mut scene = SceneCollision::new(limits, outside, [house], vec![], vec![]);
    let walk = |scene: &SceneCollision, from: Vec3, to: Vec3| {
        let mut han = somebody(1, from);
        go(scene, &mut han, 1, to).map(|()| (han.cell_id, han.position))
    };
    let (from, to) = (at(0.0, FLOOR, 1.0), at(0.0, 0.05, -1.0));
    let (cell, position) = walk(&scene, from, to).unwrap();
    assert_eq!(cell, 0);
    assert_near(position, at(0.0, 10.0 + FLOOR, -1.0));
    // At the head of somebody on the porch, and above that of somebody on the ground.
    scene.solids = vec![pillar(at(0.0, 11.8, -1.0), 0.1, 1.0)];
    let blocked = Err(RejectReason::WallCollision);
    assert_eq!(walk(&scene, from, to), blocked);

    // In the door itself, where they only come through.
    scene.solids = vec![pillar(at(0.0, 10.0, 0.0), 0.1, 1.0)];
    assert_eq!(walk(&scene, from, to), blocked);
    // Whoever stands in something already can still leave.
    assert!(walk(&scene, at(0.0, FLOOR, 0.05), to).is_ok());

    // Nobody is ever put where they would run into something, whichever way that is rounded.
    for step in -40..=40 {
        let y = f32::from_bits((0.05_f32.to_bits() as i32 + step) as u32);
        for radius in [1e-4, 1e-3, 0.1] {
            let to = at(0.0, y, -1.0);
            scene.solids.clear();
            let (_, position) = walk(&scene, from, to).unwrap();
            scene.solids = vec![pillar(at(0.0, position.y + 1.5, -1.0), radius, 1.0)];
            assert_eq!(walk(&scene, from, to), blocked, "at {y} and {radius}");
        }
    }
}

#[test]
fn a_solid_counts_where_two_porches_cross() {
    // The upper porch goes down from 1.3 at -2 to -0.1 at 0, through the lower one at -0.57.
    let mut upper = house(1);
    let porch = upper.mesh.cells.iter_mut().find(|cell| cell.cell_id == 0);
    for floor in &mut porch.unwrap().triangles {
        for corner in [&mut floor.v0, &mut floor.v1, &mut floor.v2] {
            corner.y = FLOOR + 0.7 * corner.z;
        }
    }
    let mut scene = facing(-5.0, upper);
    // Below both, one is on the lower of them.
    let walk = |scene: &SceneCollision| {
        let mut han = somebody(0, at(0.75, FLOOR, -1.9));
        go(scene, &mut han, 0, at(0.75, -0.5, -0.1))
    };
    assert_eq!(walk(&scene), Ok(()));
    for step in 0..=32 {
        let z = -1.75 + 0.05 * step as f32;
        let floor = FLOOR.min(1.3 - 0.7 * (z + 2.0));
        scene.solids = vec![pillar(at(0.75, floor - 0.5, z), 0.01, 0.9)];
        assert_eq!(walk(&scene), Err(RejectReason::WallCollision), "at {z}");
        scene.solids = vec![pillar(at(0.75, floor - 0.5, z), 0.01, 0.7)];
        assert_eq!(walk(&scene), Ok(()), "low enough at {z}");
    }
}

#[test]
fn a_blocked_square_counts_however_short_the_way_across_it() {
    let mut samples = String::new();
    for z in 0..=20 {
        for x in 0..=20 {
            samples += &format!("{x} {z} 0 {}\n", u8::from((x, z) == (10, 10)));
        }
    }
    let outside = Outside::Ground(Ground::from_samples(&samples).unwrap());
    let scene = SceneCollision::new(SceneMetadata::default(), outside, [], vec![], vec![]);
    // Cuts 5 cm off a corner of the blocked squares, which reach from 9 to 11.
    let mut han = somebody(0, at(8.0, 0.0, 10.05));
    let corner = go(&scene, &mut han, 0, at(10.05, 0.0, 8.0));
    assert_eq!(corner, Err(RejectReason::WallCollision));
    let onto_edge = go(&scene, &mut han, 0, at(9.0, 0.0, 10.05));
    assert_eq!(onto_edge, Err(RejectReason::WallCollision));
    go(&scene, &mut han, 0, at(9.95, 0.0, 8.0)).expect("past the corner");
}

/// Whoever starts in something solid can leave it, so nobody may get into it by the smallest step.
#[test]
fn a_solid_counts_however_short_the_step_into_it() {
    let mut scene = village(field());
    let blocked = Err(RejectReason::WallCollision);
    let edge = 1.0_f32;
    // The middle of the pillar, and a step over its edge.
    for (middle, from, to) in [
        (0.0, 1.0000002, 0.9999998),
        (0.0, -1.0000002, -0.9999998),
        (0.0, edge, edge.next_down()),
        (1.0, -1e-7, 1e-7),
        (1.0, -1e-12, 1e-12),
        (1.0, 0.0, 1e-12),
    ] {
        for turned in [false, true] {
            let place = |along: f32| match turned {
                false => at(along, 0.0, 0.0),
                true => at(0.0, 0.0, along),
            };
            scene.solids = vec![pillar(place(middle), 1.0, 2.0)];
            let start = place(from);
            let mut han = somebody(0, start);
            let step = go(&scene, &mut han, 0, place(to));
            assert_eq!(step, blocked, "from {from} to {to}");
            assert_eq!(han.position, start);
            assert_eq!(go(&scene, &mut han, 0, place(middle)), blocked);
            // Along the edge, and away from it.
            let away = middle + (from - middle) * 1.5;
            go(&scene, &mut han, 0, place(away)).expect("nothing is in the way");
        }
    }
}

/// Grazing the edge of a round solid gives the same verdict either way along the line.
#[test]
fn a_step_that_only_grazes_a_round_solid_is_the_same_both_ways() {
    let mut scene = village(field());
    scene.solids = vec![pillar(at(0.0, 0.0, 0.0), 1.25, 2.0)];
    let a = at(-0.125, 0.0, 2.25);
    let b = at(2.125, 0.0, -0.75);
    let mut forward = somebody(0, a);
    let mut backward = somebody(0, b);
    assert_eq!(go(&scene, &mut forward, 0, b), Ok(()));
    assert_eq!(go(&scene, &mut backward, 0, a), Ok(()));
}

/// How far along a step somebody gets over the edge of something matters as much on one that hardly
/// goes anywhere, since they can rise or fall on it by any height.
#[test]
fn a_solid_only_counts_where_a_step_is_above_it_however_short_that_is() {
    let bounds = Aabb {
        min: at(-10.0, -10.0, -10.0),
        max: at(10.0, 10.0, 10.0),
    };
    let outside = Outside::Open(bounds);
    let solids = vec![pillar(at(1.0, 0.0, 0.0), 1.0, 2.0)];
    let scene = SceneCollision::new(SceneMetadata::default(), outside, [], solids, vec![]);
    let blocked = Err(RejectReason::WallCollision);
    for short in [1e-3, 1e-7, 1e-12] {
        // Halfway, they get over the edge of the pillar.
        for (from, to, expected) in [
            (1.0, 3.0, Ok(())),
            (0.5, 1.5, blocked),
            (3.0, 1.0, blocked),
            // Its top is at 2 m, and 0.3 m of that do not stop anyone.
            (0.0, 3.5, Ok(())),
            (0.0, 3.3, blocked),
        ] {
            let mut han = somebody(0, at(-short, from, 0.0));
            let step = go(&scene, &mut han, 0, at(short, to, 0.0));
            assert_eq!(step, expected, "{short} m, from {from} to {to}");
        }
        // On the way out, they are over it for the first half.
        for (from, to, expected) in [(3.0, 1.0, Ok(())), (3.0, 0.0, blocked)] {
            let mut han = somebody(0, at(short, from, 0.0));
            let step = go(&scene, &mut han, 0, at(-short, to, 0.0));
            assert_eq!(step, expected, "{short} m, from {from} to {to}");
        }
    }
}

#[test]
fn solids_on_a_hill_stop_visitors_who_start_below_them() {
    let mut scene = slope(&[0.0, 0.9, 1.8, 2.7, 3.6, 4.5, 4.5], 1.0);
    scene.solids = vec![Solid {
        placement: placed(at(4.5, 4.05, 1.5), 0.0),
        shape: Shape::Circle { radius: 0.4 },
        height: 2.0,
    }];
    let mut han = somebody(0, at(0.5, 0.45, 1.5));
    let up = go(&scene, &mut han, 0, at(5.5, 4.5, 1.5));
    assert_eq!(up, Err(RejectReason::WallCollision));
}

/// One square of ground, 4 m wide, with two opposite corners 8 m up. The way between the other two,
/// which are at 0, goes over a summit of 4 m in the middle.
fn saddle(water: Option<f32>, max_slope: Option<f32>) -> SceneCollision {
    let heights = vec![0.0, 8.0, 8.0, 0.0];
    let mut ground = Ground::new([0.0, 0.0], 4.0, 2, 2, heights).unwrap();
    ground.water = water;
    ground.max_slope = max_slope;
    let outside = Outside::Ground(ground);
    SceneCollision::new(SceneMetadata::default(), outside, [], vec![], vec![])
}

fn pillar(place: Vec3, radius: f32, height: f32) -> Solid {
    Solid {
        placement: placed(place, 0.0),
        shape: Shape::Circle { radius },
        height,
    }
}

#[test]
fn a_summit_between_two_places_under_water_is_as_steep_as_it_is() {
    let too_steep = Err(RejectReason::StepHeightExceeded);
    let scene = saddle(Some(1.0), Some(1.0));
    let mut han = somebody(0, at(0.0, 1.0, 0.0));
    assert_eq!(go(&scene, &mut han, 0, at(4.0, 1.0, 4.0)), too_steep);
    assert_eq!(go(&scene, &mut han, 0, at(2.0, 4.0, 2.0)), too_steep);
    let mut leia = somebody(0, at(3.9, 1.0, 3.9));
    assert_eq!(go(&scene, &mut leia, 0, at(0.1, 1.0, 0.1)), too_steep);
    // It is no obstacle to those who swim over it, come down from it, or can climb it.
    go(&scene, &mut han, 0, at(0.2, 1.0, 0.2)).expect("swims");
    let mut down = somebody(0, at(2.0, 4.0, 2.0));
    go(&scene, &mut down, 0, at(4.0, 1.0, 4.0)).expect("down again");
    let deep = saddle(Some(5.0), Some(1.0));
    let mut swimmer = somebody(0, at(0.0, 5.0, 0.0));
    go(&deep, &mut swimmer, 0, at(4.0, 5.0, 4.0)).expect("over the summit");
    let climbable = saddle(Some(1.0), Some(3.0));
    let mut climber = somebody(0, at(0.0, 1.0, 0.0));
    go(&climbable, &mut climber, 0, at(4.0, 1.0, 4.0)).expect("not too steep");
}

#[test]
fn solids_on_a_summit_stop_visitors_who_start_and_end_below_them() {
    let blocked = Err(RejectReason::WallCollision);
    for water in [Some(1.0), None] {
        let foot = water.unwrap_or(0.0);
        let mut scene = saddle(water, None);
        let over = |scene: &SceneCollision| {
            let mut han = somebody(0, at(0.0, foot, 0.0));
            go(scene, &mut han, 0, at(4.0, foot, 4.0))
        };
        assert_eq!(over(&scene), Ok(()));
        scene.solids = vec![pillar(at(2.0, 4.0, 2.0), 0.5, 2.0)];
        assert_eq!(over(&scene), blocked);
        // On the way up the ground is above the straight line to the summit: 3 m where that is at 2.
        scene.solids = vec![pillar(at(1.0, 4.6, 1.0), 0.1, 2.0)];
        assert_eq!(over(&scene), blocked, "at the height of the head");
        scene.solids = vec![pillar(at(1.0, 0.0, 1.0), 0.1, 2.9)];
        assert_eq!(over(&scene), Ok(()), "buried");
        scene.solids = vec![pillar(at(2.0, 6.0, 2.0), 0.5, 2.0)];
        assert_eq!(over(&scene), Ok(()), "overhead");
    }

    // Somebody who swims is on the water, and not on the ground below it.
    let mut scene = saddle(Some(5.0), None);
    scene.solids = vec![pillar(at(2.0, 4.0, 2.0), 0.5, 0.5)];
    let mut han = somebody(0, at(0.0, 5.0, 0.0));
    go(&scene, &mut han, 0, at(4.0, 5.0, 4.0)).expect("over it");
    let mut diver = somebody(0, at(0.0, 0.5, 0.0));
    assert_eq!(go(&scene, &mut diver, 0, at(4.0, 0.5, 4.0)), blocked);
}

#[test]
fn something_in_front_of_a_door_stops_those_who_say_that_they_are_inside() {
    let mut scene = village(field());
    let before = somebody(0, at(0.0, FLOOR, 9.7));
    for cell in [0, 1] {
        let inside = |cell: u32, z: f32| at(0.0, FLOOR, if cell == 0 { 10.0 + z } else { z });
        scene.solids.clear();
        let mut han = before;
        go(&scene, &mut han, cell, inside(cell, 1.0)).expect("the door is open");
        assert_eq!(han.cell_id, 1);
        // A barrier of 10 cm between Leia and the door.
        scene.solids = vec![Solid {
            placement: placed(at(0.0, 0.0, 9.85), 0.0),
            shape: Shape::Box {
                width: 4.0,
                depth: 0.1,
            },
            height: 2.0,
        }];
        for z in [0.05, 0.3, 1.0] {
            let mut leia = before;
            let through = go(&scene, &mut leia, cell, inside(cell, z));
            assert_eq!(through, Err(RejectReason::WallCollision), "{cell} {z}");
        }
    }
}

#[test]
fn nobody_on_a_threshold_gets_out_by_going_in() {
    let scene = village(field());
    let on_threshold = somebody(1, at(0.0, FLOOR, 0.0));
    for (x, deeper) in [(0.0, 0.01), (0.0, 0.2), (0.0, 0.3), (0.5, 0.2)] {
        let mut han = on_threshold;
        go(&scene, &mut han, 0, at(x, FLOOR, 10.0 + deeper)).unwrap();
        assert_eq!(han.cell_id, 1, "{han:?}");
        assert_near(han.position, at(x, FLOOR, deeper));
    }
    for deeper in [0.5, 1.0, 4.0] {
        let mut han = on_threshold;
        let lie = go(&scene, &mut han, 0, at(0.0, FLOOR, 10.0 + deeper));
        assert_eq!(lie, Err(RejectReason::InvalidPortalTransition));
    }
    for cell in [0, 1] {
        let mut han = on_threshold;
        let out = at(0.0, FLOOR, if cell == 0 { 9.5 } else { -0.5 });
        go(&scene, &mut han, cell, out).expect("out");
        assert_eq!(han.cell_id, 0);
    }
}

#[test]
fn nobody_who_goes_further_into_a_house_is_outdoors_whatever_the_client_says() {
    let scene = village(field());
    let in_doorway = somebody(1, at(0.0, FLOOR, 0.1));
    // The house is 10 m along z.
    for deeper in [0.2, 0.3] {
        let mut han = in_doorway;
        go(&scene, &mut han, 0, at(0.0, FLOOR, 10.0 + deeper)).unwrap();
        assert_eq!(han.cell_id, 1, "{han:?}");
        assert_near(han.position, at(0.0, FLOOR, deeper));
    }
    for deeper in [0.5, 1.0, 4.0] {
        let mut han = in_doorway;
        let lie = go(&scene, &mut han, 0, at(0.0, FLOOR, 10.0 + deeper));
        assert_eq!(lie, Err(RejectReason::InvalidPortalTransition));
    }

    // On the threshold, both sides are fine, but the way from there is what it is.
    let mut han = in_doorway;
    go(&scene, &mut han, 0, at(0.0, FLOOR, 10.1)).unwrap();
    assert_eq!(han.cell_id, 0);
    go(&scene, &mut han, 0, at(0.0, FLOOR, 12.0)).unwrap();
    assert_eq!(han.cell_id, 1);
    assert_near(han.position, at(0.0, FLOOR, 2.0));
}

#[test]
fn without_surroundings_buildings_are_closed() {
    let buildings = [
        ("a".to_owned(), placed(at(0.0, 0.0, 0.0), 0.0), house(2)),
        ("b".to_owned(), placed(at(50.0, 0.0, 0.0), 0.0), house(1)),
    ];
    let limits = SceneMetadata::default();
    let scene = SceneCollision::new(limits, Outside::Closed, buildings, vec![], vec![]);
    let mut han = somebody(3, at(0.0, FLOOR, 1.0));
    go(&scene, &mut han, 3, at(0.0, FLOOR, 2.0)).unwrap();
    assert_eq!(han.cell_id, 3);
    let out = go(&scene, &mut han, None, at(0.0, FLOOR, -1.0));
    assert_eq!(out, Err(RejectReason::WallCollision));
    let elsewhere = go(&scene, &mut han, 1, at(0.0, FLOOR, 2.0));
    assert_eq!(elsewhere, Err(RejectReason::InvalidPortalTransition));
    assert_eq!(scene.check(0, at(0.0, 0.0, 0.0)), Err(NoPlace::NoOutdoors));
}

#[test]
fn the_limits_of_a_scene_hold_in_buildings_that_were_compiled_with_others() {
    let limits = SceneMetadata {
        max_run_speed: 1.0,
        ..SceneMetadata::default()
    };
    for outside in [Outside::Closed, Outside::Ground(field())] {
        let buildings = [("a".to_owned(), Placement::ORIGIN, house(1))];
        let scene = SceneCollision::new(limits.clone(), outside, buildings, vec![], vec![]);
        let mut han = somebody(1, at(0.0, FLOOR, 1.0));
        let result = go(&scene, &mut han, 1, at(0.0, FLOOR, 4.0));
        assert_eq!(result, Err(RejectReason::SpeedExceeded));
        go(&scene, &mut han, 1, at(0.0, FLOOR, 2.0)).unwrap();
    }
}

#[test]
fn cells_with_high_numbers_take_no_room_for_those_that_are_missing() {
    let mut cantina = classic_cantina_collision();
    let last = cantina.cells.len() - 1;
    let number = cantina.cells[last].cell_id;
    for cell in &mut cantina.cells {
        for portal in &mut cell.portals {
            if portal.target_cell_id == number {
                portal.target_cell_id = u32::MAX;
            }
        }
    }
    cantina.cells[last].cell_id = u32::MAX;
    cantina.cells[0].cell_id = 100_000_000;
    let scene = SceneCollision::from(cantina.clone());
    let building = &scene.buildings[0];
    assert_eq!(building.cell_names.len(), cantina.cells.len());
    assert_eq!(building.last_cell(), u32::MAX);
    let name = &cantina.cells[0].name;
    assert_eq!(building.cell_named(name), Some(100_000_000));
    assert!(scene.building_of(100_000_000).is_some());
    assert!(scene.building_of(100_000_001).is_none());
}

#[test]
fn a_solid_of_a_thing_goes_where_the_thing_goes() {
    let crate_at = |x: f32| Solid {
        placement: placed(at(x, 0.0, 0.0), 0.0),
        shape: Shape::Circle { radius: 1.0 },
        height: 2.0,
    };
    let mut scene = village(field());
    let empty = scene.to_bytes().unwrap();
    let thing = SolidThing {
        cell_id: 0,
        solid: crate_at(0.0),
    };
    scene.things.insert(7, thing);
    assert_ne!(scene.to_bytes().unwrap(), empty);
    let passes = |scene: &SceneCollision, x: f32| {
        let mut han = somebody(0, at(x, 0.0, -2.0));
        go(scene, &mut han, 0, at(x, 0.0, 2.0)).is_ok()
    };
    assert!(!passes(&scene, 0.0) && passes(&scene, 5.0));
    scene.move_thing(7, 0, crate_at(5.0).placement);
    assert!(passes(&scene, 0.0) && !passes(&scene, 5.0));
    // Positions in a cell say nothing about the map.
    scene.move_thing(7, 1, crate_at(5.0).placement);
    assert!(passes(&scene, 0.0) && passes(&scene, 5.0));
    scene.move_thing(8, 0, crate_at(5.0).placement);
    assert!(passes(&scene, 5.0));
}

#[test]
fn a_single_interior_behaves_and_hashes_as_before() {
    let cantina = classic_cantina_collision();
    let scene = SceneCollision::from(cantina.clone());
    assert_eq!(scene.to_bytes().unwrap(), cantina.to_bytes().unwrap());
    let state = somebody(1, at(0.0, 0.0, -1.0));
    for to in [at(0.0, 0.0, 2.0), at(3.9, 0.0, -1.0), at(9.0, 0.0, 1.0)] {
        for cell in [None, Some(1), Some(2), Some(7)] {
            let to = intent(cell, to);
            let expected = cantina.validate_move(&state, &to, 1.0);
            assert_eq!(scene.validate_move(&state, &to, 1.0), expected);
        }
    }
    assert_ne!(
        village(field()).to_bytes().unwrap(),
        scene.to_bytes().unwrap()
    );
}

#[test]
fn a_place_to_stand_is_on_the_floor_and_says_where_that_is() {
    let scene = village(field());
    assert_eq!(scene.stand(0, at(5.0, 0.5, 5.0)), Ok(at(5.0, 0.0, 5.0)));
    assert_eq!(
        scene.stand(0, at(5.0, 7.0, 5.0)),
        Err(NoPlace::WrongHeight(0.0))
    );
    assert_eq!(scene.stand(2, at(0.0, 0.0, 7.0)), Ok(at(0.0, FLOOR, 7.0)));
    assert_eq!(scene.stand(2, at(0.0, 0.0, 1.0)), Err(NoPlace::NoFloor));
    assert_eq!(
        scene.stand(0, at(0.0, 0.0, 12.0)),
        Err(NoPlace::InsideWalls(0))
    );
    assert_eq!(scene.stand(8, Vec3::ZERO), Err(NoPlace::UnknownCell(8)));
    assert_eq!(
        scene.check(0, at(500.0, 0.0, 0.0)),
        Err(NoPlace::BeyondEdge)
    );
}

/// Empty space around an asteroid 20 m across, a hull 40 m long and a buoy.
fn sector(bounds: Bounds) -> SceneCollision {
    let solid = |position, shape, height| Solid {
        placement: placed(position, 0.0),
        shape,
        height,
    };
    let solids = vec![
        solid(at(0.0, 0.0, 100.0), Shape::Sphere { radius: 10.0 }, 0.0),
        solid(
            at(200.0, -5.0, 0.0),
            Shape::Box {
                width: 10.0,
                depth: 40.0,
            },
            10.0,
        ),
    ];
    let outside = Outside::Space(Airspace {
        bounds,
        clearance: 5.0,
    });
    let speeds = SceneMetadata {
        max_run_speed: 200.0,
        ..SceneMetadata::default()
    };
    SceneCollision::new(speeds, outside, vec![], solids, vec![])
}

fn sphere() -> Bounds {
    Bounds::Sphere {
        center: at(0.0, 0.0, 0.0),
        radius: 1000.0,
    }
}

#[test]
fn ships_fly_in_every_direction_within_the_edge_of_space() {
    let scene = sector(sphere());
    let mut han = somebody(0, at(0.0, 0.0, 0.0));
    for to in [
        at(0.0, 150.0, 0.0),
        at(0.0, -40.0, 0.0),
        at(-90.0, -80.0, -70.0),
    ] {
        go(&scene, &mut han, 0, to).unwrap();
        assert_eq!(han.position, to, "nothing pulls a ship anywhere");
    }
    let too_far = go(&scene, &mut han, 0, at(-90.0, -80.0, -370.0));
    assert_eq!(too_far, Err(RejectReason::SpeedExceeded));
    let nowhere = go(&scene, &mut han, 0, at(f32::NAN, 0.0, 0.0));
    assert_eq!(nowhere, Err(RejectReason::NonFiniteCoordinates));
    let indoors = go(&scene, &mut han, 1, at(-90.0, -80.0, -71.0));
    assert_eq!(indoors, Err(RejectReason::UnknownCell));

    let mut han = somebody(0, at(0.0, 950.0, 0.0));
    let out = go(&scene, &mut han, 0, at(0.0, 1001.0, 0.0));
    assert_eq!(out, Err(RejectReason::OutOfFloor));
    let corner = at(700.0, 700.0, 700.0);
    assert!(!sphere().contains(corner));
    let cube = Bounds::Box(Aabb {
        min: at(-1000.0, -1000.0, -1000.0),
        max: at(1000.0, 1000.0, 1000.0),
    });
    assert!(cube.contains(corner));
    assert_ne!(
        sector(cube).to_bytes().unwrap(),
        sector(sphere()).to_bytes().unwrap()
    );
}

#[test]
fn ships_fly_around_what_is_solid_and_not_through_it() {
    let scene = sector(sphere());
    let mut han = somebody(0, at(0.0, 0.0, 20.0));
    let through = go(&scene, &mut han, 0, at(0.0, 0.0, 180.0));
    assert_eq!(through, Err(RejectReason::WallCollision));
    let into = go(&scene, &mut han, 0, at(0.0, 0.0, 86.0));
    assert_eq!(into, Err(RejectReason::WallCollision), "closer than 5 m");
    go(&scene, &mut han, 0, at(0.0, 0.0, 84.0)).unwrap();
    go(&scene, &mut han, 0, at(0.0, 20.0, 84.0)).unwrap();
    go(&scene, &mut han, 0, at(0.0, 20.0, 180.0)).expect("over it");

    let mut han = somebody(0, at(200.0, 0.0, -60.0));
    let hull = go(&scene, &mut han, 0, at(200.0, 0.0, 60.0));
    assert_eq!(hull, Err(RejectReason::WallCollision));
    go(&scene, &mut han, 0, at(200.0, -12.0, -60.0)).unwrap();
    go(&scene, &mut han, 0, at(200.0, -12.0, 60.0)).expect("under it");
    let below = go(&scene, &mut han, 0, at(200.0, -9.0, 0.0));
    assert_eq!(below, Err(RejectReason::WallCollision));

    // An asteroid that was moved onto a ship lets it out again.
    let mut han = somebody(0, at(0.0, 0.0, 95.0));
    go(&scene, &mut han, 0, at(0.0, 0.0, 80.0)).unwrap();
    assert_eq!(
        go(&scene, &mut han, 0, at(0.0, 0.0, 95.0)),
        Err(RejectReason::WallCollision)
    );
}

#[test]
fn ships_are_placed_where_there_is_room() {
    let scene = sector(sphere());
    let adrift = at(3.0, -700.0, 12.0);
    assert_eq!(scene.stand(0, adrift), Ok(adrift));
    assert_eq!(
        scene.stand(0, at(0.0, 0.0, 88.0)),
        Err(NoPlace::InsideSolid)
    );
    assert!(scene.stand(0, at(0.0, 0.0, 1001.0)).is_err());
}
