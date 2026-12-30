use sg_collision::{
    classic_cantina_collision, Aabb, CellMesh, CollisionError, CollisionWorld, FloorTriangle,
    MoveIntent, MoveState, MoveVerdict, RejectReason, SceneMetadata, SpawnPoint, Vec3, WallSegment,
};

fn foyer_id() -> u32 {
    classic_cantina_collision()
        .cell_by_name("foyer")
        .unwrap()
        .cell_id
}

fn cantina_id() -> u32 {
    classic_cantina_collision()
        .cell_by_name("cantina")
        .unwrap()
        .cell_id
}

#[test]
fn accepts_valid_in_cell_walk() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let current = MoveState {
        cell_id: foyer,
        position: Vec3::new(0.0, 0.0, -4.0),
        yaw: 0.0,
    };
    let intent = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(0.5, 0.0, -2.5),
        yaw: 0.25,
    };

    let verdict = world.validate_move(&current, &intent, 0.5);
    match verdict {
        MoveVerdict::Accepted {
            cell_id,
            position,
            yaw,
        } => {
            assert_eq!(cell_id, foyer);
            assert!((position.x - 0.5).abs() < 1e-4);
            assert!(position.y.abs() < 1e-4);
            assert!((position.z + 2.5).abs() < 1e-4);
            assert!((yaw - 0.25).abs() < 1e-5);
        }
        other => panic!("expected Accepted, got {other:?}"),
    }
}

#[test]
fn snaps_floor_height_on_ramp_and_stage_and_rejects_floating() {
    let world = classic_cantina_collision();
    let cantina = cantina_id();

    // Stand near foot of north stage ramp (Z = 12.8, Y = 0.0)
    let mut state = MoveState {
        cell_id: cantina,
        position: Vec3::new(0.0, 0.0, 12.8),
        yaw: 0.0,
    };

    // Walk halfway up ramp (Z = 13.5 -> true floor Y = 0.25) while sending client Y = 0.0
    let ramp_intent = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(0.0, 0.0, 13.5),
        yaw: 0.0,
    };
    match world.validate_move(&state, &ramp_intent, 0.5) {
        MoveVerdict::Accepted {
            cell_id, position, ..
        } => {
            assert_eq!(cell_id, cantina);
            assert!(
                (position.y - 0.25).abs() < 1e-3,
                "expected snapped ramp y=0.25, got {}",
                position.y
            );
            state.position = position;
        }
        other => panic!("expected ramp walk Accepted, got {other:?}"),
    }

    // Walk onto flat elevated stage (Z = 14.5 -> true floor Y = 0.5)
    let stage_intent = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(0.0, 0.25, 14.5),
        yaw: 0.0,
    };
    match world.validate_move(&state, &stage_intent, 0.5) {
        MoveVerdict::Accepted { position, .. } => {
            assert!(
                (position.y - 0.5).abs() < 1e-3,
                "expected snapped stage y=0.5, got {}",
                position.y
            );
            state.position = position;
        }
        other => panic!("expected stage walk Accepted, got {other:?}"),
    }

    // Reject vertical floating/fly-hack far above floor
    let float_intent = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(0.0, 4.0, 14.5),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&state, &float_intent, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::StepHeightExceeded,
            corrected_cell_id: cantina,
            corrected_position: state.position,
        }
    );
}

#[test]
fn accepts_portal_crossing_foyer_to_cantina_and_back() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let cantina = cantina_id();

    let in_foyer = MoveState {
        cell_id: foyer,
        position: Vec3::new(0.0, 0.0, -0.75),
        yaw: 0.0,
    };

    // Crossing with cell_id: None resolves cell authoritatively to cantina
    let cross_into_cantina = MoveIntent {
        cell_id: None,
        position: Vec3::new(0.2, 0.0, 0.75),
        yaw: 0.1,
    };
    let in_cantina = match world.validate_move(&in_foyer, &cross_into_cantina, 0.5) {
        MoveVerdict::Accepted {
            cell_id,
            position,
            yaw,
        } => {
            assert_eq!(cell_id, cantina);
            assert!((position.x - 0.2).abs() < 1e-4);
            assert!((position.z - 0.75).abs() < 1e-4);
            MoveState {
                cell_id,
                position,
                yaw,
            }
        }
        other => panic!("expected portal crossing Accepted, got {other:?}"),
    };

    // Crossing when client still reports previous cell_id also transitions cleanly
    let cross_with_old_hint = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(-0.5, 0.0, 0.5),
        yaw: 0.0,
    };
    match world.validate_move(&in_foyer, &cross_with_old_hint, 0.5) {
        MoveVerdict::Accepted { cell_id, .. } => assert_eq!(cell_id, cantina),
        other => panic!("expected portal crossing with old hint Accepted, got {other:?}"),
    }

    // Reverse portal crossing: cantina -> foyer
    let cross_back = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(0.0, 0.0, -0.5),
        yaw: std::f32::consts::PI,
    };
    match world.validate_move(&in_cantina, &cross_back, 0.5) {
        MoveVerdict::Accepted {
            cell_id, position, ..
        } => {
            assert_eq!(cell_id, foyer);
            assert!((position.z + 0.5).abs() < 1e-4);
        }
        other => panic!("expected reverse portal crossing Accepted, got {other:?}"),
    }
}

#[test]
fn accepts_two_tick_portal_crossing_stopping_exactly_on_threshold() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let cantina = cantina_id();

    let start = MoveState {
        cell_id: foyer,
        position: Vec3::new(0.0, 0.0, -0.5),
        yaw: 0.0,
    };

    // Tick 1: stop right on Z = 0.0 doorway line
    let on_threshold = match world.validate_move(
        &start,
        &MoveIntent {
            cell_id: None,
            position: Vec3::new(0.0, 0.0, 0.0),
            yaw: 0.0,
        },
        0.5,
    ) {
        MoveVerdict::Accepted {
            cell_id,
            position,
            yaw,
        } => MoveState {
            cell_id,
            position,
            yaw,
        },
        other => panic!("expected threshold step Accepted, got {other:?}"),
    };

    // Tick 2: step forward from Z = 0.0 into cantina
    match world.validate_move(
        &on_threshold,
        &MoveIntent {
            cell_id: None,
            position: Vec3::new(0.0, 0.0, 0.5),
            yaw: 0.0,
        },
        0.5,
    ) {
        MoveVerdict::Accepted {
            cell_id, position, ..
        } => {
            assert_eq!(cell_id, cantina);
            assert!((position.z - 0.5).abs() < 1e-4);
        }
        other => panic!("expected step off threshold into cantina Accepted, got {other:?}"),
    }
}

#[test]
fn rejects_wall_clip_outer_wall_and_doorway_jamb() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let cantina = cantina_id();

    // 1. Try to walk through outer west wall of foyer (X = -4.0)
    let near_west = MoveState {
        cell_id: foyer,
        position: Vec3::new(-3.5, 0.0, -3.0),
        yaw: 0.0,
    };
    let through_west = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(-4.5, 0.0, -3.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&near_west, &through_west, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: foyer,
            corrected_position: near_west.position,
        }
    );

    // 2. Try to walk straight through north wall beside the doorway (X = 2.5, outside portal [-1.5, 1.5])
    let beside_door = MoveState {
        cell_id: foyer,
        position: Vec3::new(2.5, 0.0, -0.5),
        yaw: 0.0,
    };
    let through_north_wall = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(2.5, 0.0, 0.5),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&beside_door, &through_north_wall, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: foyer,
            corrected_position: beside_door.position,
        }
    );

    // 3. Try to clip diagonally across the doorway jamb (crosses Z=0 at X=1.75)
    let near_jamb = MoveState {
        cell_id: foyer,
        position: Vec3::new(1.0, 0.0, -0.5),
        yaw: 0.0,
    };
    let clip_jamb = MoveIntent {
        cell_id: None,
        position: Vec3::new(2.5, 0.0, 0.5),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&near_jamb, &clip_jamb, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: foyer,
            corrected_position: near_jamb.position,
        }
    );
}

#[test]
fn rejects_bar_and_pillar_obstacle_clips_and_tunneling() {
    let world = classic_cantina_collision();
    let cantina = cantina_id();

    // 1. Walk into the central bar counter (X in [-3, 3], Z in [5, 9])
    let front_of_bar = MoveState {
        cell_id: cantina,
        position: Vec3::new(0.0, 0.0, 4.5),
        yaw: 0.0,
    };
    let into_bar = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(0.0, 0.0, 5.5),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&front_of_bar, &into_bar, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: cantina,
            corrected_position: front_of_bar.position,
        }
    );

    // 2. Attempt to tunnel completely through the 2m pillar (X in [5.5, 7.5], Z in [10.5, 12.5]) in one tick
    let west_of_pillar = MoveState {
        cell_id: cantina,
        position: Vec3::new(5.0, 0.0, 11.5),
        yaw: 0.0,
    };
    let east_of_pillar = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(8.0, 0.0, 11.5),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&west_of_pillar, &east_of_pillar, 1.0),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: cantina,
            corrected_position: west_of_pillar.position,
        }
    );

    // 3. Walking cleanly around the west side of the bar succeeds
    let side_of_bar = MoveState {
        cell_id: cantina,
        position: Vec3::new(-4.5, 0.0, 4.0),
        yaw: 0.0,
    };
    let past_bar = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-4.5, 0.0, 9.5),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(&side_of_bar, &past_bar, 1.0),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == cantina
    ));
}

#[test]
fn rejects_speed_hack_teleport_and_zero_dt_translation() {
    let world = classic_cantina_collision();
    let cantina = cantina_id();
    let start = MoveState {
        cell_id: cantina,
        position: Vec3::new(-8.0, 0.0, 2.0),
        yaw: 0.0,
    };

    // Moving 12m in 0.5s = 24 m/s >> max_run_speed (6.0 * 1.15 = 6.9 m/s)
    let speed_hack = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(4.0, 0.0, 2.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&start, &speed_hack, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::SpeedExceeded,
            corrected_cell_id: cantina,
            corrected_position: start.position,
        }
    );

    // Non-zero displacement with dt = 0.0
    let zero_dt_move = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-7.5, 0.0, 2.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&start, &zero_dt_move, 0.0),
        MoveVerdict::Rejected {
            reason: RejectReason::SpeedExceeded,
            corrected_cell_id: cantina,
            corrected_position: start.position,
        }
    );
}

#[test]
fn rejects_non_finite_coordinates_invalid_dt_and_spoofed_cell() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let cantina = cantina_id();
    let start = MoveState {
        cell_id: foyer,
        position: Vec3::new(0.0, 0.0, -3.0),
        yaw: 0.0,
    };

    for bad_intent in [
        MoveIntent {
            cell_id: Some(foyer),
            position: Vec3::new(f32::NAN, 0.0, -3.0),
            yaw: 0.0,
        },
        MoveIntent {
            cell_id: Some(foyer),
            position: Vec3::new(0.0, f32::INFINITY, -3.0),
            yaw: 0.0,
        },
        MoveIntent {
            cell_id: Some(foyer),
            position: Vec3::new(0.0, 0.0, -3.0),
            yaw: f32::NEG_INFINITY,
        },
    ] {
        assert_eq!(
            world.validate_move(&start, &bad_intent, 0.5),
            MoveVerdict::Rejected {
                reason: RejectReason::NonFiniteCoordinates,
                corrected_cell_id: foyer,
                corrected_position: start.position,
            }
        );
    }

    // Negative dt rejected
    assert_eq!(
        world.validate_move(
            &start,
            &MoveIntent {
                cell_id: Some(foyer),
                position: start.position,
                yaw: 0.5,
            },
            -0.1,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::InvalidDeltaTime,
            corrected_cell_id: foyer,
            corrected_position: start.position,
        }
    );

    // Spoofing cell_id = cantina while staying inside foyer without crossing portal
    assert_eq!(
        world.validate_move(
            &start,
            &MoveIntent {
                cell_id: Some(cantina),
                position: Vec3::new(0.0, 0.0, -2.5),
                yaw: 0.0,
            },
            0.5,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::InvalidPortalTransition,
            corrected_cell_id: foyer,
            corrected_position: start.position,
        }
    );

    // Unknown cell ID
    assert_eq!(
        world.validate_move(
            &start,
            &MoveIntent {
                cell_id: Some(999),
                position: Vec3::new(0.0, 0.0, -2.5),
                yaw: 0.0,
            },
            0.5,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::UnknownCell,
            corrected_cell_id: foyer,
            corrected_position: start.position,
        }
    );
}

#[test]
fn rejects_out_of_floor_destination() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    // Suppose a corrupted or externally-placed state starts outside the foyer wall
    // and tries to step to another out-of-floor point without crossing a wall.
    let outside = MoveState {
        cell_id: foyer,
        position: Vec3::new(-50.0, 0.0, -50.0),
        yaw: 0.0,
    };
    let still_outside = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(-49.5, 0.0, -50.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&outside, &still_outside, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::OutOfFloor,
            corrected_cell_id: foyer,
            corrected_position: outside.position,
        }
    );
}

#[test]
fn accepts_zero_distance_turn_in_place() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let start = MoveState {
        cell_id: foyer,
        position: Vec3::new(0.0, 0.0, -3.0),
        yaw: 0.0,
    };
    let turn = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(0.0, 0.0, -3.0),
        yaw: 1.57,
    };

    // Works with normal dt AND dt == 0.0
    for dt in [0.1, 0.0] {
        assert_eq!(
            world.validate_move(&start, &turn, dt),
            MoveVerdict::Accepted {
                cell_id: foyer,
                position: Vec3::new(0.0, 0.0, -3.0),
                yaw: 1.57,
            }
        );
    }
}

#[test]
fn handles_boundary_and_corner_sliding_cleanly() {
    let world = classic_cantina_collision();
    let cantina = cantina_id();

    // 1. Sliding directly along the west wall of the bar (X = -3.0) without entering bar
    let along_bar_start = MoveState {
        cell_id: cantina,
        position: Vec3::new(-3.0, 0.0, 4.5),
        yaw: 0.0,
    };
    let along_bar_end = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-3.0, 0.0, 6.0),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(&along_bar_start, &along_bar_end, 0.5),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == cantina
    ));

    // 2. Grazing the exterior corner vertex (-3.0, 5.0) while remaining entirely on walkable floor
    let graze_start = MoveState {
        cell_id: cantina,
        position: Vec3::new(-3.2, 0.0, 5.2),
        yaw: 0.0,
    };
    let graze_end = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-2.8, 0.0, 4.8),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(&graze_start, &graze_end, 0.5),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == cantina
    ));

    // 3. Cutting diagonally THROUGH the corner of the bar (both endpoints walkable, midpoint inside bar!)
    let cut_start = MoveState {
        cell_id: cantina,
        position: Vec3::new(-3.1, 0.0, 5.3),
        yaw: 0.0,
    };
    let cut_end = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-2.7, 0.0, 4.9),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&cut_start, &cut_end, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: cantina,
            corrected_position: cut_start.position,
        }
    );

    // 4. Starting on an outer wall and stepping inward into the room is allowed
    let on_outer_wall = MoveState {
        cell_id: cantina,
        position: Vec3::new(-10.0, 0.0, 2.0),
        yaw: 0.0,
    };
    let step_inward = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-9.0, 0.0, 2.0),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(&on_outer_wall, &step_inward, 0.5),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == cantina
    ));

    // 5. Starting on an outer wall and stepping outward is rejected as WallCollision
    let step_outward = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(-10.5, 0.0, 2.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&on_outer_wall, &step_outward, 0.5),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: cantina,
            corrected_position: on_outer_wall.position,
        }
    );
}

#[test]
fn rejects_wall_clip_before_or_after_portal_in_single_step() {
    let world = classic_cantina_collision();
    let foyer = foyer_id();
    let cantina = cantina_id();

    // 1. Behind the bar in cantina attempting to tunnel through the bar AND portal into foyer
    let behind_bar = MoveState {
        cell_id: cantina,
        position: Vec3::new(0.0, 0.0, 10.0),
        yaw: 0.0,
    };
    let into_foyer = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(0.0, 0.0, -1.0),
        yaw: 0.0,
    };
    // Large dt so speed check passes and wall sweep is exercised
    assert_eq!(
        world.validate_move(&behind_bar, &into_foyer, 5.0),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: cantina,
            corrected_position: behind_bar.position,
        }
    );

    // 2. From cantina through portal AND straight through foyer's south wall
    let near_door = MoveState {
        cell_id: cantina,
        position: Vec3::new(0.0, 0.0, 1.0),
        yaw: 0.0,
    };
    let past_foyer_south = MoveIntent {
        cell_id: Some(foyer),
        position: Vec3::new(0.0, 0.0, -7.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&near_door, &past_foyer_south, 5.0),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: cantina,
            corrected_position: near_door.position,
        }
    );
}

#[test]
fn rejects_floor_step_exceeding_step_height() {
    let mut world = classic_cantina_collision();
    // Lower step_height to 0.2m so stepping directly onto the 0.5m stage deck exceeds step_height
    world.metadata.step_height = 0.2;
    let cantina = cantina_id();

    let before_ramp = MoveState {
        cell_id: cantina,
        position: Vec3::new(0.0, 0.0, 12.9),
        yaw: 0.0,
    };
    let jump_onto_stage = MoveIntent {
        cell_id: Some(cantina),
        position: Vec3::new(0.0, 0.5, 14.2),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(&before_ramp, &jump_onto_stage, 1.0),
        MoveVerdict::Rejected {
            reason: RejectReason::StepHeightExceeded,
            corrected_cell_id: cantina,
            corrected_position: before_ramp.position,
        }
    );
}

/// The stairs of the real cantina rise from -0.25 in the pit to 0.52 on the stage.
#[test]
fn a_visitor_climbs_the_real_stairs_of_the_classic_cantina_between_two_reports() {
    const RISE: f32 = 0.77;
    let mut world = classic_cantina_collision();
    let cantina = cantina_id();
    let hall = world.cells.iter_mut().find(|cell| cell.cell_id == cantina);
    for triangle in &mut hall.unwrap().triangles {
        for corner in [&mut triangle.v0, &mut triangle.v1, &mut triangle.v2] {
            corner.y *= RISE / 0.5;
        }
    }
    let at = |y, z| MoveState {
        cell_id: cantina,
        position: Vec3::new(0.0, y, z),
        yaw: 0.0,
    };
    let (foot, top) = (at(0.0, 12.9), at(RISE, 14.1));
    for (from, to) in [(foot, top), (top, foot)] {
        let intent = MoveIntent {
            cell_id: Some(cantina),
            position: to.position,
            yaw: 0.0,
        };
        let verdict = world.validate_move(&from, &intent, 0.5);
        let MoveVerdict::Accepted { position, .. } = verdict else {
            panic!("{from:?} to {to:?}: {verdict:?}");
        };
        assert!((position.y - to.position.y).abs() < 1e-3, "{position:?}");
    }
}

/// Builds a single-cell `CollisionWorld` from a 60-byte `FLOR 0006` grid over
/// `X in [-4, 0, 4]`, `Z in [-4, 0, 4]` where `z0_edge_types` controls the `FloorEdgeType`
/// on the west half (`X in [-4, 0]`) and east half (`X in [0, 4]`) of the shared `Z = 0` seam.
fn build_railing_world(west_edge_type: u8, east_edge_type: u8) -> sg_collision::CollisionWorld {
    use sg_collision::iff::IffNode;
    use sg_collision::{compile_pob_flr, CompileOptions, SpawnPoint};
    use std::collections::BTreeMap;

    let xs = [-4.0f32, 0.0, 4.0];
    let zs = [-4.0f32, 0.0, 4.0];
    let nx = xs.len();
    let nz = zs.len();

    let mut verts = Vec::new();
    for &z in &zs {
        for &x in &xs {
            verts.push(Vec3::new(x, 0.0, z));
        }
    }
    let vid = |col: usize, row: usize| row * nx + col;

    let mut tris: Vec<[usize; 3]> = Vec::new();
    for row in 0..(nz - 1) {
        for col in 0..(nx - 1) {
            let bl = vid(col, row);
            let br = vid(col + 1, row);
            let tr = vid(col + 1, row + 1);
            let tl = vid(col, row + 1);
            tris.push([bl, br, tr]);
            tris.push([bl, tr, tl]);
        }
    }

    let mut neighbors = vec![[-1i32; 3]; tris.len()];
    let mut edge_map: BTreeMap<(usize, usize), (usize, usize)> = BTreeMap::new();
    for (ti, c) in tris.iter().enumerate() {
        let edges = [(c[0], c[1]), (c[1], c[2]), (c[2], c[0])];
        for (ei, (a, b)) in edges.into_iter().enumerate() {
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&(other_ti, other_ei)) = edge_map.get(&key) {
                neighbors[ti][ei] = other_ti as i32;
                neighbors[other_ti][other_ei] = ti as i32;
            } else {
                edge_map.insert(key, (ti, ei));
            }
        }
    }

    let mut vert_buf = Vec::new();
    vert_buf.extend_from_slice(&(verts.len() as u32).to_le_bytes());
    for v in &verts {
        vert_buf.extend_from_slice(&v.x.to_le_bytes());
        vert_buf.extend_from_slice(&v.y.to_le_bytes());
        vert_buf.extend_from_slice(&v.z.to_le_bytes());
    }

    let mut tris_buf = Vec::new();
    tris_buf.extend_from_slice(&(tris.len() as u32).to_le_bytes());
    for (ti, c) in tris.iter().enumerate() {
        let n = neighbors[ti];
        let edges = [
            (verts[c[0]], verts[c[1]]),
            (verts[c[1]], verts[c[2]]),
            (verts[c[2]], verts[c[0]]),
        ];
        let mut edge_types = [0u8; 3];
        for ei in 0..3 {
            if n[ei] < 0 {
                edge_types[ei] = 0;
            } else {
                let (a, b) = edges[ei];
                let on_z0 = a.z.abs() < 1e-4 && b.z.abs() < 1e-4;
                if on_z0 {
                    let mid_x = 0.5 * (a.x + b.x);
                    edge_types[ei] = if mid_x < 0.0 {
                        west_edge_type
                    } else {
                        east_edge_type
                    };
                } else {
                    edge_types[ei] = 1;
                }
            }
        }

        for ci in *c {
            tris_buf.extend_from_slice(&(ci as i32).to_le_bytes());
        }
        tris_buf.extend_from_slice(&(ti as i32).to_le_bytes());
        for ni in n {
            tris_buf.extend_from_slice(&ni.to_le_bytes());
        }
        for nf in [0.0f32, 1.0, 0.0] {
            tris_buf.extend_from_slice(&nf.to_le_bytes());
        }
        tris_buf.extend_from_slice(&edge_types);
        tris_buf.push(0u8);
        tris_buf.extend_from_slice(&0i32.to_le_bytes());
        for p in [-1i32, -1, -1] {
            tris_buf.extend_from_slice(&p.to_le_bytes());
        }
    }

    let flr = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", vert_buf),
                IffNode::chunk(*b"TRIS", tris_buf),
            ],
        )],
    )
    .encode();

    let mut cell_data = Vec::new();
    cell_data.extend_from_slice(&0u32.to_le_bytes());
    cell_data.push(0u8);
    cell_data.extend_from_slice(b"railing_room\0");
    cell_data.push(0u8);
    cell_data.push(1u8);
    cell_data.extend_from_slice(b"railing.flr\0");

    let pob = IffNode::form(
        *b"PRTO",
        vec![IffNode::form(
            *b"0004",
            vec![
                IffNode::form(*b"PRTS", vec![]),
                IffNode::form(
                    *b"CELS",
                    vec![IffNode::form(
                        *b"CELL",
                        vec![IffNode::form(
                            *b"0005",
                            vec![IffNode::chunk(*b"DATA", cell_data)],
                        )],
                    )],
                ),
            ],
        )],
    )
    .encode();

    let mut flrs = BTreeMap::new();
    flrs.insert("railing.flr".to_string(), flr);
    // The room is cell 0, which gets no spawn by default.
    let options = CompileOptions {
        spawns: vec![SpawnPoint {
            name: "default".to_string(),
            cell_id: 0,
            pos: Vec3::new(-2.0, 0.0, -2.0),
            yaw: 0.0,
        }],
        ..CompileOptions::default()
    };
    compile_pob_flr(&pob, &flrs, options).expect("railing world must compile")
}

#[test]
fn rejects_direct_and_split_multi_step_crossing_of_uncrossable_flr_edges() {
    // Full-width interior barrier along Z = 0: west half uses edge_type = 0 (FET_uncrossable),
    // east half uses edge_type = 2 (FET_wall_base).
    let world = build_railing_world(0, 2);
    let room_id = world.cell_by_name("railing_room").unwrap().cell_id;

    // 1. Direct single-step crossing across edge_type = 0 segment
    let south_west = MoveState {
        cell_id: room_id,
        position: Vec3::new(-2.0, 0.0, -1.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(
            &south_west,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(-2.0, 0.0, 1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: south_west.position,
        }
    );

    // 2. Direct single-step crossing across edge_type = 2 (FET_wall_base) segment
    let south_east = MoveState {
        cell_id: room_id,
        position: Vec3::new(2.0, 0.0, -1.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(
            &south_east,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(2.0, 0.0, 1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: south_east.position,
        }
    );

    // 3. Direct single-step crossing right through the shared vertex seam (0, 0) between the two segments
    let south_center = MoveState {
        cell_id: room_id,
        position: Vec3::new(0.0, 0.0, -1.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(
            &south_center,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(0.0, 0.0, 1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: south_center.position,
        }
    );

    // 4. Split multi-step crossing attempting to stop directly ON the uncrossable edge (Z = 0.0)
    assert_eq!(
        world.validate_move(
            &south_west,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(-2.0, 0.0, 0.0),
                yaw: 0.0,
            },
            0.5,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: south_west.position,
        }
    );

    // 5. Split multi-step crossing stopping very close to the edge (-2e-5m), then stepping across
    let near_edge = match world.validate_move(
        &south_west,
        &MoveIntent {
            cell_id: Some(room_id),
            position: Vec3::new(-2.0, 0.0, -2e-5),
            yaw: 0.0,
        },
        0.5,
    ) {
        MoveVerdict::Accepted {
            cell_id,
            position,
            yaw,
        } => MoveState {
            cell_id,
            position,
            yaw,
        },
        other => {
            panic!("approaching close to railing without touching must be Accepted, got {other:?}")
        }
    };

    assert_eq!(
        world.validate_move(
            &near_edge,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(-2.0, 0.0, 2.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: near_edge.position,
        }
    );

    // 6. Artificially starting directly on an interior uncrossable edge cannot step across either
    let on_edge = MoveState {
        cell_id: room_id,
        position: Vec3::new(-2.0, 0.0, 0.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(
            &on_edge,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(-2.0, 0.0, 0.5),
                yaw: 0.0,
            },
            0.5,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: on_edge.position,
        }
    );

    // 7. Walking across normal passable (edge_type = 1) adjacent triangles on both sides succeeds
    assert!(matches!(
        world.validate_move(
            &south_west,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(2.0, 0.0, -1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == room_id
    ));
    let north_west = MoveState {
        cell_id: room_id,
        position: Vec3::new(-2.0, 0.0, 1.0),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(
            &north_west,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(2.0, 0.0, 1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == room_id
    ));
}

#[test]
fn allows_walking_through_passable_adjacent_triangles_beside_partial_uncrossable_flr_edge() {
    // West half of Z = 0 is uncrossable (0), east half is passable (1).
    let world = build_railing_world(0, 1);
    let room_id = world.cell_by_name("railing_room").unwrap().cell_id;

    // Crossing the uncrossable west half is rejected.
    let west = MoveState {
        cell_id: room_id,
        position: Vec3::new(-2.0, 0.0, -1.0),
        yaw: 0.0,
    };
    assert_eq!(
        world.validate_move(
            &west,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(-2.0, 0.0, 1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: room_id,
            corrected_position: west.position,
        }
    );

    // Crossing the passable east half (edge_type = 1) between adjacent floor triangles succeeds.
    let east = MoveState {
        cell_id: room_id,
        position: Vec3::new(2.0, 0.0, -1.0),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(
            &east,
            &MoveIntent {
                cell_id: Some(room_id),
                position: Vec3::new(2.0, 0.0, 1.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Accepted { cell_id, position, .. }
            if cell_id == room_id && (position.z - 1.0).abs() < 1e-4
    ));
}

#[test]
fn validate_spawn_probes_step_out_from_snapped_floor_height() {
    let lower = FloorTriangle {
        v0: Vec3::new(0.0, 0.0, 0.0),
        v1: Vec3::new(-0.5, 0.0, 0.0),
        v2: Vec3::new(0.0, 0.0, -0.5),
        neighbors: [-1, -1, -1],
        portal_ids: [-1, -1, -1],
    };
    let upper = FloorTriangle {
        v0: Vec3::new(0.0, 0.8, 0.0),
        v1: Vec3::new(0.5, 0.8, 0.0),
        v2: Vec3::new(0.0, 0.8, 0.5),
        neighbors: [-1, -1, -1],
        portal_ids: [-1, -1, -1],
    };
    let walls: Vec<WallSegment> = lower
        .edges()
        .into_iter()
        .chain(upper.edges())
        .map(|(start, end)| WallSegment { start, end })
        .collect();
    let points = [lower.v0, lower.v1, lower.v2, upper.v0, upper.v1, upper.v2];
    let world = CollisionWorld {
        metadata: SceneMetadata {
            step_height: 0.75,
            ..SceneMetadata::default()
        },
        cells: vec![CellMesh {
            cell_id: 1,
            name: "split_ledge".into(),
            triangles: vec![lower, upper],
            wall_segments: walls,
            portals: Vec::new(),
            bounds: Aabb::from_points(points).unwrap(),
        }],
        spawns: Vec::new(),
    };
    let spawn = SpawnPoint {
        name: "default".into(),
        cell_id: 1,
        pos: Vec3::new(0.000004, 0.09, 0.000004),
        yaw: 0.0,
    };

    // Once snapped to Y=0 on the lower triangle, the upper ledge at Y=0.8 exceeds step_height=0.75
    // and the lower triangle sits behind blocking walls, so no step from the snapped point succeeds.
    let err = world
        .validate_spawn(&spawn)
        .expect_err("spawn whose snapped floor cannot step out must be rejected");
    assert!(
        matches!(err, CollisionError::InvalidSpawn { .. }),
        "{err:?}"
    );

    // Confirm a snapped visitor placed there truly cannot step northeast onto the upper ledge.
    let snapped = MoveState {
        cell_id: 1,
        position: Vec3::new(0.000004, 0.0, 0.000004),
        yaw: 0.0,
    };
    let step_ne = MoveIntent {
        cell_id: Some(1),
        position: Vec3::new(0.1, 0.8, 0.1),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(&snapped, &step_ne, 1.0),
        MoveVerdict::Rejected { .. }
    ));
}
