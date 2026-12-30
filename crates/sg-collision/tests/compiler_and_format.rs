use std::collections::BTreeMap;
use std::process::Command;

use sg_collision::iff::IffNode;
use sg_collision::{
    classic_cantina_collision, classic_cantina_iff_fixture, compile_pob_flr, CollisionError,
    CollisionWorld, CompileOptions, MoveIntent, MoveState, MoveVerdict, SceneMetadata, SpawnPoint,
    Vec3, SGCOL_MAGIC, SGCOL_VERSION,
};

#[test]
fn iff_fixture_parses_standard_pob_and_flr_chunks() {
    let fixture = classic_cantina_iff_fixture();

    // Verify POB starts with big-endian IFF FORM header and PRTO form type
    assert_eq!(&fixture.pob_bytes[0..4], b"FORM");
    let pob_body_size = u32::from_be_bytes(fixture.pob_bytes[4..8].try_into().unwrap()) as usize;
    assert_eq!(pob_body_size + 8, fixture.pob_bytes.len());
    assert_eq!(&fixture.pob_bytes[8..12], b"PRTO");

    let pob_tree = IffNode::parse(&fixture.pob_bytes).expect("POB IFF must parse cleanly");
    assert_eq!(pob_tree.encode(), fixture.pob_bytes);

    // Verify each FLR starts with big-endian IFF FORM header and FLOR form type
    assert!(fixture.flr_files.contains_key("foyer.flr"));
    assert!(fixture.flr_files.contains_key("cantina.flr"));
    for (name, bytes) in &fixture.flr_files {
        assert_eq!(&bytes[0..4], b"FORM", "{name} must start with FORM");
        let flr_body_size = u32::from_be_bytes(bytes[4..8].try_into().unwrap()) as usize;
        assert_eq!(flr_body_size + 8, bytes.len(), "{name} IFF size mismatch");
        assert_eq!(&bytes[8..12], b"FLOR", "{name} must have FLOR form type");
        let tree = IffNode::parse(bytes).expect("FLR IFF must parse cleanly");
        assert_eq!(tree.encode(), *bytes);
    }
}

#[test]
fn compiler_produces_deterministic_sgcol_bytes_and_expected_cantina_topology() {
    let fixture = classic_cantina_iff_fixture();
    let opts = CompileOptions {
        metadata: SceneMetadata {
            scene_id: "classic/tatooine_cantina_s01".to_string(),
            max_walk_speed: 2.5,
            max_run_speed: 6.0,
            step_height: 0.75,
        },
        spawns: Vec::new(),
    };

    let world_a = compile_pob_flr(&fixture.pob_bytes, &fixture.flr_files, opts.clone())
        .expect("compile A must succeed");
    let world_b = compile_pob_flr(&fixture.pob_bytes, &fixture.flr_files, opts)
        .expect("compile B must succeed");

    let bytes_a = world_a.to_bytes().expect("encode A");
    let bytes_b = world_b.to_bytes().expect("encode B");
    assert_eq!(bytes_a, bytes_b, "compiler output must be deterministic");

    // Verify compiled cantina topology
    assert_eq!(world_a.cells.len(), 2);
    let foyer = world_a.cell_by_name("foyer").expect("foyer cell missing");
    let cantina = world_a
        .cell_by_name("cantina")
        .expect("cantina cell missing");
    assert_ne!(foyer.cell_id, cantina.cell_id);
    assert!(!foyer.triangles.is_empty());
    assert!(!cantina.triangles.is_empty());
    assert!(!foyer.wall_segments.is_empty());
    assert!(!cantina.wall_segments.is_empty());
    assert_eq!(foyer.portals.len(), 1);
    assert_eq!(foyer.portals[0].target_cell_id, cantina.cell_id);
    assert_eq!(cantina.portals.len(), 1);
    assert_eq!(cantina.portals[0].target_cell_id, foyer.cell_id);
    assert!(
        foyer.portals[0].polygon.len() >= 4,
        "portal must preserve doorway polygon vertices"
    );
    assert!(world_a.default_spawn().is_some());
}

#[test]
fn sgcol_binary_and_json_round_trip() {
    let world = classic_cantina_collision();
    let bytes = world.to_bytes().expect("encode .sgcol");

    assert_eq!(&bytes[0..4], SGCOL_MAGIC);
    let version = u16::from_le_bytes(bytes[4..6].try_into().unwrap());
    assert_eq!(version, SGCOL_VERSION);

    let decoded = CollisionWorld::from_bytes(&bytes).expect("decode .sgcol");
    assert_eq!(decoded, world);

    let json = world.to_json_pretty().expect("encode JSON debug dump");
    let from_json = CollisionWorld::from_json(&json).expect("decode JSON debug dump");
    assert_eq!(from_json, world);
}

#[test]
fn sgcol_rejects_corrupted_header_version_checksum_and_truncation() {
    let world = classic_cantina_collision();
    let valid = world.to_bytes().expect("encode .sgcol");

    // Bad magic
    let mut bad_magic = valid.clone();
    bad_magic[0] = b'X';
    assert!(matches!(
        CollisionWorld::from_bytes(&bad_magic),
        Err(CollisionError::InvalidMagic)
    ));

    // Unsupported version
    let mut bad_version = valid.clone();
    bad_version[4..6].copy_from_slice(&99u16.to_le_bytes());
    assert!(matches!(
        CollisionWorld::from_bytes(&bad_version),
        Err(CollisionError::UnsupportedVersion(99))
    ));

    // Corrupted payload byte -> checksum mismatch
    let mut bad_payload = valid.clone();
    let last = bad_payload.len() - 1;
    bad_payload[last] ^= 0xFF;
    assert!(matches!(
        CollisionWorld::from_bytes(&bad_payload),
        Err(CollisionError::ChecksumMismatch { .. })
    ));

    // Corrupted stored CRC32 -> checksum mismatch
    let mut bad_crc = valid.clone();
    bad_crc[10] ^= 0x01;
    assert!(matches!(
        CollisionWorld::from_bytes(&bad_crc),
        Err(CollisionError::ChecksumMismatch { .. })
    ));

    // Truncated buffer
    let truncated = &valid[..valid.len() - 5];
    assert!(matches!(
        CollisionWorld::from_bytes(truncated),
        Err(CollisionError::TruncatedData(_))
    ));

    // Trailing garbage bytes
    let mut trailing = valid.clone();
    trailing.push(0xAA);
    assert!(matches!(
        CollisionWorld::from_bytes(&trailing),
        Err(CollisionError::TrailingBytes(1))
    ));
}

#[test]
fn compiler_errors_when_referenced_flr_file_is_missing() {
    let fixture = classic_cantina_iff_fixture();
    let empty_flrs = BTreeMap::new();
    let err = compile_pob_flr(&fixture.pob_bytes, &empty_flrs, CompileOptions::default())
        .expect_err("missing .flr should fail compilation");
    assert!(matches!(err, CollisionError::MissingFloorFile { .. }));
}

#[test]
fn cli_compiles_fixture_and_pob_flr_directory() {
    let bin = env!("CARGO_BIN_EXE_sg-collision-compile");
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let tmp_dir = std::env::temp_dir().join(format!("sg_collision_cli_test_{unique}"));
    std::fs::create_dir_all(&tmp_dir).unwrap();

    // 1. Compile built-in classic-cantina fixture via CLI
    let fixture_out = tmp_dir.join("cantina_fixture.sgcol");
    let status = Command::new(bin)
        .args([
            "--fixture",
            "classic-cantina",
            "--out",
            fixture_out.to_str().unwrap(),
        ])
        .status()
        .expect("run sg-collision-compile --fixture");
    assert!(status.success(), "CLI fixture compilation must succeed");

    let loaded_fixture =
        CollisionWorld::load_from_file(&fixture_out).expect("load CLI-generated fixture .sgcol");
    assert_eq!(loaded_fixture, classic_cantina_collision());

    // 2. Write real .pob and .flr files to disk and compile via --pob --flr --out
    let raw_dir = tmp_dir.join("raw_iff");
    std::fs::create_dir_all(&raw_dir).unwrap();
    let fixture = classic_cantina_iff_fixture();
    let pob_path = raw_dir.join("ply_tato_cantina_s01.pob");
    std::fs::write(&pob_path, &fixture.pob_bytes).unwrap();
    for (name, bytes) in &fixture.flr_files {
        std::fs::write(raw_dir.join(name), bytes).unwrap();
    }

    let disk_out = tmp_dir.join("cantina_from_disk.sgcol");
    let json_out = tmp_dir.join("cantina_from_disk.json");
    let status = Command::new(bin)
        .args([
            "--pob",
            pob_path.to_str().unwrap(),
            "--flr",
            raw_dir.to_str().unwrap(),
            "--scene-id",
            "classic/tatooine_cantina_s01",
            "--out",
            disk_out.to_str().unwrap(),
            "--dump-json",
            json_out.to_str().unwrap(),
        ])
        .status()
        .expect("run sg-collision-compile --pob --flr");
    assert!(status.success(), "CLI --pob --flr compilation must succeed");

    let loaded_disk = CollisionWorld::load_from_file(&disk_out).expect("load disk-compiled .sgcol");
    assert_eq!(loaded_disk.cells, loaded_fixture.cells);
    assert_eq!(
        loaded_disk.metadata.scene_id,
        "classic/tatooine_cantina_s01"
    );

    let json_text = std::fs::read_to_string(&json_out).expect("read JSON debug dump");
    let from_json = CollisionWorld::from_json(&json_text).expect("parse JSON debug dump");
    assert_eq!(from_json, loaded_disk);

    // 3. Choose where visitors arrive
    let compile_with_spawn = |spawn: &str| {
        Command::new(bin)
            .args(["--pob", pob_path.to_str().unwrap()])
            .args(["--flr", raw_dir.to_str().unwrap()])
            .args(["--out", disk_out.to_str().unwrap()])
            .args(["--spawn", spawn])
            .output()
            .expect("run sg-collision-compile --spawn")
            .status
            .success()
    };
    assert!(compile_with_spawn("2,0.5,0,2.5,-1.25"));
    let loaded_disk = CollisionWorld::load_from_file(&disk_out).expect("load .sgcol with a spawn");
    let spawn = loaded_disk.default_spawn().expect("a default spawn");
    assert_eq!((spawn.cell_id, spawn.yaw), (2, -1.25));
    assert_eq!((spawn.pos.x, spawn.pos.y, spawn.pos.z), (0.5, 0.0, 2.5));
    for wrong in [
        "2,0.5,0,2.5",
        "2,0.5,0,2.5,1,1",
        "2,NaN,0,2.5,1",
        "hall,0,0,0,0",
    ] {
        assert!(!compile_with_spawn(wrong), "{wrong}");
    }

    // A spawn where nobody can stand leaves no artifact behind.
    std::fs::remove_file(&disk_out).unwrap();
    for wrong in [
        "0,0,0,0,0",     // the ground around the building
        "9,0,0,-3,0",    // no such cell
        "1,50,0,-3,0",   // beside the floor
        "2,0,0,7,0",     // inside the bar counter
        "2,0.5,3,2.5,0", // above the floor
        "2,0.5,0,2.5,inf",
    ] {
        assert!(!compile_with_spawn(wrong), "{wrong}");
        assert!(!disk_out.exists(), "{wrong} wrote an artifact");
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

/// Options with one spawn.
fn spawn_in(cell_id: u32, x: f32, y: f32, z: f32) -> CompileOptions {
    CompileOptions {
        spawns: vec![SpawnPoint {
            name: "default".to_string(),
            cell_id,
            pos: Vec3::new(x, y, z),
            yaw: 0.0,
        }],
        ..CompileOptions::default()
    }
}

/// A `.pob` without portals whose cells, from cell 0 on, have the given floors.
fn pob_with_floors(floors: &[&str]) -> Vec<u8> {
    let cells = floors.iter().map(|floor| {
        let data = IffNode::chunk(*b"DATA", encode_cell_data_0005(0, floor, floor));
        IffNode::form(*b"CELL", vec![IffNode::form(*b"0005", vec![data])])
    });
    let body = vec![
        IffNode::form(*b"PRTS", vec![]),
        IffNode::form(*b"CELS", cells.collect()),
    ];
    IffNode::form(*b"PRTO", vec![IffNode::form(*b"0004", body)]).encode()
}

fn outside_and_inside_floors() -> BTreeMap<String, Vec<u8>> {
    BTreeMap::from([
        (
            "outside.flr".to_string(),
            make_rect_flr_12(-9.0, 9.0, -9.0, 0.0),
        ),
        (
            "inside.flr".to_string(),
            make_rect_flr_12(-2.0, 2.0, 0.0, 4.0),
        ),
    ])
}

#[test]
fn default_spawn_is_inside_even_if_the_ground_around_the_building_has_a_floor() {
    let pob = pob_with_floors(&["outside.flr", "inside.flr"]);
    let floors = outside_and_inside_floors();
    let world = compile_pob_flr(&pob, &floors, CompileOptions::default()).unwrap();

    assert!(world.cell(0).is_some(), "the ground outside stays walkable");
    let spawn = world.default_spawn().unwrap();
    assert_eq!(spawn.cell_id, 1);
    world.validate_spawn(spawn).unwrap();
}

#[test]
fn a_pob_with_a_floor_only_outside_gets_no_default_spawn() {
    let pob = pob_with_floors(&["outside.flr"]);
    let floors = outside_and_inside_floors();
    let error = compile_pob_flr(&pob, &floors, CompileOptions::default()).unwrap_err();
    assert!(
        matches!(error, CollisionError::InvalidSpawn { .. }),
        "{error:?}"
    );

    // Whoever builds an outdoor world says so.
    let world = compile_pob_flr(&pob, &floors, spawn_in(0, 1.0, 0.0, -4.0)).unwrap();
    assert_eq!(world.default_spawn().unwrap().cell_id, 0);
}

#[test]
fn compiler_rejects_spawns_where_nobody_can_stand() {
    let pob = pob_with_floors(&["outside.flr", "inside.flr"]);
    let floors = outside_and_inside_floors();
    for (cell_id, x, y, z) in [
        (2, 0.0, 0.0, 2.0),      // no such cell
        (1, 0.0, 0.0, -4.0),     // the floor there is that of cell 0
        (1, 0.0, 1.0, 2.0),      // above the floor
        (1, 0.0, -1.0, 2.0),     // below it
        (1, f32::NAN, 0.0, 2.0), // nowhere
    ] {
        let options = spawn_in(cell_id, x, y, z);
        let error = compile_pob_flr(&pob, &floors, options).unwrap_err();
        assert!(
            matches!(error, CollisionError::InvalidSpawn { .. }),
            "{cell_id},{x},{y},{z}: {error:?}"
        );
    }
    compile_pob_flr(&pob, &floors, spawn_in(1, 0.0, 0.05, 2.0)).expect("a spawn on the floor");
}

/// A `.flr` whose triangles have no neighbors, so that every edge blocks, even one that two of them
/// share.
fn flr_with_blocking_edges(verts: &[[f32; 3]], triangles: &[[u32; 3]]) -> Vec<u8> {
    let mut tris = (triangles.len() as u32).to_le_bytes().to_vec();
    for corners in triangles {
        tris.extend(corners.iter().flat_map(|corner| corner.to_le_bytes()));
        tris.extend([-1i32; 3].iter().flat_map(|none| none.to_le_bytes()));
    }
    let body = vec![
        IffNode::chunk(*b"VERT", encode_verts_raw(verts)),
        IffNode::chunk(*b"TRIS", tris),
    ];
    IffNode::form(*b"FLOR", vec![IffNode::form(*b"0006", body)]).encode()
}

/// In how many of eight directions a visitor can take a step of 10 cm from a spawn.
fn ways_to_step_away(world: &CollisionWorld, spawn: &SpawnPoint) -> usize {
    let start = MoveState {
        cell_id: spawn.cell_id,
        position: spawn.pos,
        yaw: spawn.yaw,
    };
    let steps = (0..8).map(|eighth| {
        let (sin, cos) = (eighth as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
        let intent = MoveIntent {
            cell_id: Some(spawn.cell_id),
            position: Vec3::new(
                spawn.pos.x + 0.1 * cos,
                spawn.pos.y,
                spawn.pos.z + 0.1 * sin,
            ),
            yaw: 0.0,
        };
        world.validate_move(&start, &intent, 0.1)
    });
    steps
        .filter(|verdict| matches!(verdict, MoveVerdict::Accepted { .. }))
        .count()
}

#[test]
fn compiler_rejects_spawns_on_an_edge_that_blocks_every_move() {
    // A square room with a blocking edge from (-2, -2) to (2, 2).
    let pob = pob_with_floors(&["room.flr"]);
    let verts = [
        [-2.0, 0.0, -2.0],
        [2.0, 0.0, -2.0],
        [2.0, 0.0, 2.0],
        [-2.0, 0.0, 2.0],
    ];
    let room = flr_with_blocking_edges(&verts, &[[0, 1, 2], [0, 2, 3]]);
    let floors = BTreeMap::from([("room.flr".to_string(), room)]);
    let world = compile_pob_flr(&pob, &floors, spawn_in(0, 1.0, 0.0, -1.0)).unwrap();
    assert_eq!(ways_to_step_away(&world, &world.spawns[0]), 8);

    // In the middle of the edge, further along it, and at its end.
    for (x, z) in [(0.0, 0.0), (1.25, 1.25), (-2.0, -2.0)] {
        let options = spawn_in(0, x, 0.0, z);
        assert_eq!(ways_to_step_away(&world, &options.spawns[0]), 0, "{x},{z}");
        let error = compile_pob_flr(&pob, &floors, options).unwrap_err();
        assert!(
            matches!(error, CollisionError::InvalidSpawn { .. }),
            "{x},{z}: {error:?}"
        );
    }

    // On the floor by rounding, but behind the outer wall: only steps along it are possible.
    let behind_the_wall = spawn_in(0, 0.0, 0.0, -2.00001);
    assert_eq!(ways_to_step_away(&world, &behind_the_wall.spawns[0]), 2);
    let error = compile_pob_flr(&pob, &floors, behind_the_wall).unwrap_err();
    assert!(
        matches!(error, CollisionError::InvalidSpawn { .. }),
        "{error:?}"
    );

    // Beside the edge, and on an outer wall, there is somewhere to go.
    for (x, z) in [(0.01, 0.0), (0.0, -2.0)] {
        let world = compile_pob_flr(&pob, &floors, spawn_in(0, x, 0.0, z)).unwrap();
        assert!(ways_to_step_away(&world, &world.spawns[0]) > 0, "{x},{z}");
    }
}

#[test]
fn default_spawn_is_not_on_an_edge_that_blocks_every_move() {
    // The middle of the first triangle, (0, 0), is below the blocking edge of a gallery.
    let verts = [
        [-3.0, 0.0, -3.0],
        [3.0, 0.0, -3.0],
        [0.0, 0.0, 6.0],
        [-1.0, 3.0, -1.0],
        [1.0, 3.0, -1.0],
        [1.0, 3.0, 1.0],
        [-1.0, 3.0, 1.0],
    ];
    let hall = flr_with_blocking_edges(&verts, &[[0, 1, 2], [3, 4, 5], [3, 5, 6]]);
    let pob = pob_with_floors(&["outside.flr", "hall.flr"]);
    let mut floors = outside_and_inside_floors();
    floors.insert("hall.flr".to_string(), hall);
    let world = compile_pob_flr(&pob, &floors, CompileOptions::default()).unwrap();

    let below_the_edge = &spawn_in(1, 0.0, 0.0, 0.0).spawns[0];
    assert_eq!(ways_to_step_away(&world, below_the_edge), 0);

    let spawn = world.default_spawn().unwrap();
    let on_the_gallery = Vec3::new(1.0 / 3.0, 3.0, -1.0 / 3.0);
    assert!(spawn.pos.distance_xz(on_the_gallery) < 1e-3, "{spawn:?}");
    assert_eq!((spawn.cell_id, spawn.pos.y), (1, 3.0));
    assert_eq!(ways_to_step_away(&world, spawn), 8);
}

#[test]
fn compiler_supports_swg_prto_0004_idtl_and_cell_data_with_minimal_flr_tris() {
    // Build a PRTO 0004 style POB using FORM IDTL -> FORM 0000 -> VERT for portals,
    // CELL 0005 DATA for names/floors, FORM PRTL -> FORM 0005 -> DATA for cell portals,
    // and minimal 12-byte TRIS records (auto-derived neighbors + geometric portal matching).
    let mut portal_verts = Vec::new();
    for [x, y, z] in [
        [-1.0f32, 0.0, 0.0],
        [1.0, 0.0, 0.0],
        [1.0, 2.5, 0.0],
        [-1.0, 2.5, 0.0],
    ] {
        portal_verts.extend_from_slice(&x.to_le_bytes());
        portal_verts.extend_from_slice(&y.to_le_bytes());
        portal_verts.extend_from_slice(&z.to_le_bytes());
    }
    let idtl = IffNode::form(
        *b"IDTL",
        vec![IffNode::form(
            *b"0000",
            vec![IffNode::chunk(*b"VERT", portal_verts)],
        )],
    );

    let make_cell_data = |name: &str, floor: &str| {
        let mut buf = Vec::new();
        buf.extend_from_slice(&1u32.to_le_bytes()); // num_portals
        buf.push(0u8); // can_see_parent
        buf.extend_from_slice(name.as_bytes());
        buf.push(0);
        buf.push(0); // empty appearance_name
        buf.push(1u8); // has_floor
        buf.extend_from_slice(floor.as_bytes());
        buf.push(0);
        buf
    };

    let make_prtl_form = |portal_id: u32, target_cell_id: u32| {
        let mut data = Vec::new();
        data.push(0u8); // disabled = false
        data.push(1u8); // passable = true
        data.extend_from_slice(&portal_id.to_le_bytes());
        data.push(1u8); // clockwise
        data.extend_from_slice(&target_cell_id.to_le_bytes());
        IffNode::form(
            *b"PRTL",
            vec![IffNode::form(
                *b"0005",
                vec![IffNode::chunk(*b"DATA", data)],
            )],
        )
    };

    let cell0 = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(
                    *b"DATA",
                    make_cell_data("room_a", "appearance/collision/room_a.flr"),
                ),
                make_prtl_form(0, 1),
            ],
        )],
    );
    let cell1 = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(
                    *b"DATA",
                    make_cell_data("room_b", "appearance/collision/room_b.flr"),
                ),
                make_prtl_form(0, 0),
            ],
        )],
    );

    let pob = IffNode::form(
        *b"PRTO",
        vec![IffNode::form(
            *b"0004",
            vec![
                IffNode::form(*b"PRTS", vec![idtl]),
                IffNode::form(*b"CELS", vec![cell0, cell1]),
            ],
        )],
    )
    .encode();

    let make_quad_flr = |z0: f32, z1: f32| {
        let verts = [
            [-1.0f32, 0.0, z0],
            [1.0, 0.0, z0],
            [1.0, 0.0, z1],
            [-1.0, 0.0, z1],
        ];
        let mut vert_buf = Vec::new();
        for [x, y, z] in verts {
            vert_buf.extend_from_slice(&x.to_le_bytes());
            vert_buf.extend_from_slice(&y.to_le_bytes());
            vert_buf.extend_from_slice(&z.to_le_bytes());
        }
        let mut tris_buf = Vec::new();
        tris_buf.extend_from_slice(&2u32.to_le_bytes());
        for idx in [0u32, 1, 2, 0, 2, 3] {
            tris_buf.extend_from_slice(&idx.to_le_bytes());
        }
        IffNode::form(
            *b"FLOR",
            vec![
                IffNode::chunk(*b"VERT", vert_buf),
                IffNode::chunk(*b"TRIS", tris_buf),
            ],
        )
        .encode()
    };

    let mut flrs = BTreeMap::new();
    flrs.insert("room_a.flr".to_string(), make_quad_flr(-4.0, 0.0));
    flrs.insert("room_b.flr".to_string(), make_quad_flr(0.0, 4.0));

    let world = compile_pob_flr(&pob, &flrs, CompileOptions::default())
        .expect("PRTO 0004 + minimal FLR must compile");
    assert_eq!(world.cells.len(), 2);
    let room_a = world.cell_by_name("room_a").unwrap();
    let room_b = world.cell_by_name("room_b").unwrap();
    // 4 outer edges minus 1 portal edge = 3 blocking walls per room
    assert_eq!(room_a.wall_segments.len(), 3);
    assert_eq!(room_b.wall_segments.len(), 3);
    assert_eq!(room_a.portals.len(), 1);
    assert_eq!(room_b.portals.len(), 1);
}

fn encode_verts_raw(verts: &[[f32; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(verts.len() * 12);
    for [x, y, z] in verts {
        out.extend_from_slice(&x.to_le_bytes());
        out.extend_from_slice(&y.to_le_bytes());
        out.extend_from_slice(&z.to_le_bytes());
    }
    out
}

fn encode_cell_data_0005(num_portals: u32, name: &str, floor: &str) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&num_portals.to_le_bytes());
    buf.push(0u8); // can_see_parent
    buf.extend_from_slice(name.as_bytes());
    buf.push(0);
    buf.push(0); // empty appearance
    buf.push(1u8); // has_floor
    buf.extend_from_slice(floor.as_bytes());
    buf.push(0);
    buf
}

fn encode_native_prtl_0005(
    disabled: bool,
    passable: bool,
    portal_id: i32,
    clockwise: bool,
    target_cell_id: i32,
    door_style: &str,
    has_door_hardpoint: bool,
) -> IffNode {
    let mut buf = Vec::new();
    buf.push(u8::from(disabled));
    buf.push(u8::from(passable));
    buf.extend_from_slice(&portal_id.to_le_bytes());
    buf.push(u8::from(clockwise));
    buf.extend_from_slice(&target_cell_id.to_le_bytes());
    buf.extend_from_slice(door_style.as_bytes());
    buf.push(0);
    buf.push(u8::from(has_door_hardpoint));
    // Standard 3x4 identity Transform (12 floats = 48 bytes)
    for f in [
        1.0f32, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
    ] {
        buf.extend_from_slice(&f.to_le_bytes());
    }
    IffNode::form(*b"PRTL", vec![IffNode::chunk(*b"0005", buf)])
}

fn make_rect_flr_12(x0: f32, x1: f32, z0: f32, z1: f32) -> Vec<u8> {
    let verts = [[x0, 0.0, z0], [x1, 0.0, z0], [x1, 0.0, z1], [x0, 0.0, z1]];
    let mut tris = Vec::new();
    tris.extend_from_slice(&2u32.to_le_bytes());
    for idx in [0u32, 1, 2, 0, 2, 3] {
        tris.extend_from_slice(&idx.to_le_bytes());
    }
    IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", encode_verts_raw(&verts)),
                IffNode::chunk(*b"TRIS", tris),
            ],
        )],
    )
    .encode()
}

#[test]
fn compiler_decodes_native_swg_form_prtl_0005_and_enforces_disabled_and_passable_flags() {
    use sg_collision::RejectReason;

    // Hub room_a: X in [-2, 2], Z in [-2, 2]
    //   North edge Z = +2 -> portal 0 (enabled + passable) to room_open (Z in [2, 6])
    //   East edge  X = +2 -> portal 1 (disabled = true, passable = true) to room_disabled (X in [2, 6])
    //   West edge  X = -2 -> portal 2 (disabled = false, passable = false) to room_blocked (X in [-6, -2])
    let idtl_portal_0 = IffNode::form(
        *b"IDTL",
        vec![IffNode::form(
            *b"0000",
            vec![IffNode::chunk(
                *b"VERT",
                encode_verts_raw(&[
                    [-2.0, 0.0, 2.0],
                    [2.0, 0.0, 2.0],
                    [2.0, 3.0, 2.0],
                    [-2.0, 3.0, 2.0],
                ]),
            )],
        )],
    );
    // Portal 1 uses FORM PRTL -> Chunk 0000 geometry layout
    let form_portal_1 = IffNode::form(
        *b"PRTL",
        vec![IffNode::chunk(
            *b"0000",
            encode_verts_raw(&[
                [2.0, 0.0, -2.0],
                [2.0, 0.0, 2.0],
                [2.0, 3.0, 2.0],
                [2.0, 3.0, -2.0],
            ]),
        )],
    );
    // Portal 2 uses raw Chunk PRTL geometry layout
    let chunk_portal_2 = IffNode::chunk(
        *b"PRTL",
        encode_verts_raw(&[
            [-2.0, 0.0, -2.0],
            [-2.0, 0.0, 2.0],
            [-2.0, 3.0, 2.0],
            [-2.0, 3.0, -2.0],
        ]),
    );

    let cell_hub = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"DATA", encode_cell_data_0005(3, "hub", "hub.flr")),
                encode_native_prtl_0005(false, true, 0, true, 1, "door_cantina", true),
                encode_native_prtl_0005(true, true, 1, true, 2, "door_disabled", false),
                encode_native_prtl_0005(false, false, 2, false, 3, "door_locked", true),
            ],
        )],
    );
    let cell_open = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"DATA", encode_cell_data_0005(1, "room_open", "open.flr")),
                encode_native_prtl_0005(false, true, 0, false, 0, "door_cantina", true),
            ],
        )],
    );
    let cell_disabled = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(
                    *b"DATA",
                    encode_cell_data_0005(1, "room_disabled", "disabled.flr"),
                ),
                encode_native_prtl_0005(true, true, 1, false, 0, "door_disabled", false),
            ],
        )],
    );
    let cell_blocked = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(
                    *b"DATA",
                    encode_cell_data_0005(1, "room_blocked", "blocked.flr"),
                ),
                encode_native_prtl_0005(false, false, 2, true, 0, "door_locked", true),
            ],
        )],
    );

    let pob = IffNode::form(
        *b"PRTO",
        vec![IffNode::form(
            *b"0004",
            vec![
                IffNode::form(*b"PRTS", vec![idtl_portal_0, form_portal_1, chunk_portal_2]),
                IffNode::form(
                    *b"CELS",
                    vec![cell_hub, cell_open, cell_disabled, cell_blocked],
                ),
            ],
        )],
    )
    .encode();

    let mut flrs = BTreeMap::new();
    flrs.insert(
        "hub.flr".to_string(),
        make_rect_flr_12(-2.0, 2.0, -2.0, 2.0),
    );
    flrs.insert(
        "open.flr".to_string(),
        make_rect_flr_12(-2.0, 2.0, 2.0, 6.0),
    );
    flrs.insert(
        "disabled.flr".to_string(),
        make_rect_flr_12(2.0, 6.0, -2.0, 2.0),
    );
    flrs.insert(
        "blocked.flr".to_string(),
        make_rect_flr_12(-6.0, -2.0, -2.0, 2.0),
    );

    let world = compile_pob_flr(&pob, &flrs, CompileOptions::default())
        .expect("native FORM PRTL 0005 POB must compile");

    let hub = world.cell_by_name("hub").unwrap();
    let open = world.cell_by_name("room_open").unwrap();
    let disabled = world.cell_by_name("room_disabled").unwrap();
    let blocked = world.cell_by_name("room_blocked").unwrap();

    // Only portal 0 is enabled & passable; disabled (1) and unpassable (2) must stay sealed.
    assert_eq!(hub.portals.len(), 1);
    assert_eq!(hub.portals[0].portal_id, 0);
    assert_eq!(hub.portals[0].target_cell_id, open.cell_id);
    assert_eq!(hub.wall_segments.len(), 3);
    assert!(disabled.portals.is_empty());
    assert_eq!(disabled.wall_segments.len(), 4);
    assert!(blocked.portals.is_empty());
    assert_eq!(blocked.wall_segments.len(), 4);

    // Walking through enabled passable portal 0 succeeds and transitions to room_open.
    let center = MoveState {
        cell_id: hub.cell_id,
        position: Vec3::new(0.0, 0.0, 0.0),
        yaw: 0.0,
    };
    assert!(matches!(
        world.validate_move(
            &center,
            &MoveIntent {
                cell_id: None,
                position: Vec3::new(0.0, 0.0, 3.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Accepted { cell_id, .. } if cell_id == open.cell_id
    ));

    // Walking through disabled portal 1 is rejected as WallCollision.
    assert_eq!(
        world.validate_move(
            &center,
            &MoveIntent {
                cell_id: None,
                position: Vec3::new(3.0, 0.0, 0.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: hub.cell_id,
            corrected_position: center.position,
        }
    );

    // Walking through unpassable portal 2 is rejected as WallCollision.
    assert_eq!(
        world.validate_move(
            &center,
            &MoveIntent {
                cell_id: None,
                position: Vec3::new(-3.0, 0.0, 0.0),
                yaw: 0.0,
            },
            1.0,
        ),
        MoveVerdict::Rejected {
            reason: RejectReason::WallCollision,
            corrected_cell_id: hub.cell_id,
            corrected_position: center.position,
        }
    );
}

#[test]
fn compiler_decodes_legacy_form_prtl_0000_through_0004_numeric_chunks() {
    let portal_geo = IffNode::chunk(
        *b"PRTL",
        encode_verts_raw(&[
            [-1.0, 0.0, 0.0],
            [1.0, 0.0, 0.0],
            [1.0, 2.5, 0.0],
            [-1.0, 2.5, 0.0],
        ]),
    );
    let mut flrs = BTreeMap::new();
    flrs.insert("a.flr".to_string(), make_rect_flr_12(-1.0, 1.0, -2.0, 0.0));
    flrs.insert("b.flr".to_string(), make_rect_flr_12(-1.0, 1.0, 0.0, 2.0));

    let make_chunk = |ver: &[u8; 4], passable: bool, target: i32| -> IffNode {
        let mut buf = Vec::new();
        match ver {
            b"0000" | b"0001" => {
                buf.extend_from_slice(&0i32.to_le_bytes());
                buf.push(1u8);
                buf.extend_from_slice(&target.to_le_bytes());
                assert_eq!(
                    buf.len(),
                    9,
                    "native PRTL {} must be 9 bytes",
                    String::from_utf8_lossy(ver)
                );
            }
            b"0002" => {
                buf.push(u8::from(passable));
                buf.extend_from_slice(&0i32.to_le_bytes());
                buf.push(1u8);
                buf.extend_from_slice(&target.to_le_bytes());
                buf.extend_from_slice(b"style\0");
            }
            b"0003" => {
                buf.push(u8::from(passable));
                buf.extend_from_slice(&0i32.to_le_bytes());
                buf.push(1u8);
                buf.extend_from_slice(&target.to_le_bytes());
                buf.extend_from_slice(b"style\0");
                buf.extend_from_slice(&[0u8; 48]);
            }
            b"0004" => {
                buf.push(u8::from(passable));
                buf.extend_from_slice(&0i32.to_le_bytes());
                buf.push(1u8);
                buf.extend_from_slice(&target.to_le_bytes());
                buf.extend_from_slice(b"style\0");
                buf.push(1u8);
                buf.extend_from_slice(&[0u8; 48]);
            }
            _ => unreachable!(),
        }
        IffNode::form(*b"PRTL", vec![IffNode::chunk(*ver, buf)])
    };

    for ver in [b"0000", b"0001", b"0002", b"0003", b"0004"] {
        let pob = IffNode::form(
            *b"PRTO",
            vec![IffNode::form(
                *b"0004",
                vec![
                    IffNode::form(*b"PRTS", vec![portal_geo.clone()]),
                    IffNode::form(
                        *b"CELS",
                        vec![
                            IffNode::form(
                                *b"CELL",
                                vec![IffNode::form(
                                    *b"0005",
                                    vec![
                                        IffNode::chunk(
                                            *b"DATA",
                                            encode_cell_data_0005(1, "a", "a.flr"),
                                        ),
                                        make_chunk(ver, true, 1),
                                    ],
                                )],
                            ),
                            IffNode::form(
                                *b"CELL",
                                vec![IffNode::form(
                                    *b"0005",
                                    vec![
                                        IffNode::chunk(
                                            *b"DATA",
                                            encode_cell_data_0005(1, "b", "b.flr"),
                                        ),
                                        make_chunk(ver, true, 0),
                                    ],
                                )],
                            ),
                        ],
                    ),
                ],
            )],
        )
        .encode();

        let world = compile_pob_flr(&pob, &flrs, CompileOptions::default()).unwrap_or_else(|e| {
            panic!("PRTL version {} failed: {e}", String::from_utf8_lossy(ver))
        });
        assert_eq!(world.cell_by_name("a").unwrap().portals.len(), 1);
        assert_eq!(world.cell_by_name("a").unwrap().wall_segments.len(), 3);
        assert_eq!(world.cell_by_name("b").unwrap().portals.len(), 1);
        assert_eq!(world.cell_by_name("b").unwrap().wall_segments.len(), 3);
    }
}

#[test]
fn compiler_rejects_malformed_flr_huge_vertex_and_triangle_counts_without_oom() {
    let single_cell_pob = IffNode::form(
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
                            vec![IffNode::chunk(
                                *b"DATA",
                                encode_cell_data_0005(0, "bad", "bad.flr"),
                            )],
                        )],
                    )],
                ),
            ],
        )],
    )
    .encode();

    let valid_verts = encode_verts_raw(&[[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]]);
    let valid_tris = {
        let mut b = Vec::new();
        b.extend_from_slice(&1u32.to_le_bytes());
        for i in [0u32, 1, 2] {
            b.extend_from_slice(&i.to_le_bytes());
        }
        b
    };

    // 1. VERT with count = u32::MAX and 0 payload bytes
    let flr_huge_vert_empty = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", u32::MAX.to_le_bytes().to_vec()),
                IffNode::chunk(*b"TRIS", valid_tris.clone()),
            ],
        )],
    )
    .encode();

    // 2. VERT with count = u32::MAX and 12 payload bytes
    let mut huge_vert_12 = u32::MAX.to_le_bytes().to_vec();
    huge_vert_12.extend_from_slice(&[0u8; 12]);
    let flr_huge_vert_12 = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", huge_vert_12),
                IffNode::chunk(*b"TRIS", valid_tris),
            ],
        )],
    )
    .encode();

    // 3. TRIS with count = u32::MAX and 0 payload bytes (previously passed `0 % count == 0`!)
    let flr_huge_tris_empty = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", valid_verts.clone()),
                IffNode::chunk(*b"TRIS", u32::MAX.to_le_bytes().to_vec()),
            ],
        )],
    )
    .encode();

    // 4. TRIS with count = u32::MAX and 60 payload bytes
    let mut huge_tris_60 = u32::MAX.to_le_bytes().to_vec();
    huge_tris_60.extend_from_slice(&[0u8; 60]);
    let flr_huge_tris_60 = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", valid_verts.clone()),
                IffNode::chunk(*b"TRIS", huge_tris_60),
            ],
        )],
    )
    .encode();

    // 5. TRIS with count = 0 and non-zero trailing payload bytes
    let mut zero_tris_trailing = 0u32.to_le_bytes().to_vec();
    zero_tris_trailing.extend_from_slice(&[0u8; 12]);
    let flr_zero_tris_trailing = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", valid_verts),
                IffNode::chunk(*b"TRIS", zero_tris_trailing),
            ],
        )],
    )
    .encode();

    for (label, flr_bytes) in [
        ("huge VERT empty", flr_huge_vert_empty),
        ("huge VERT 12B", flr_huge_vert_12),
        ("huge TRIS empty", flr_huge_tris_empty),
        ("huge TRIS 60B", flr_huge_tris_60),
        ("zero TRIS trailing", flr_zero_tris_trailing),
    ] {
        let mut flrs = BTreeMap::new();
        flrs.insert("bad.flr".to_string(), flr_bytes);
        let err = compile_pob_flr(&single_cell_pob, &flrs, CompileOptions::default())
            .expect_err(&format!("{label} must return Err without panicking"));
        assert!(
            matches!(err, CollisionError::IffParse(_)),
            "{label}: expected IffParse, got {err:?}"
        );
    }
}

#[test]
fn compiler_preserves_flr_uncrossable_internal_edges_as_blocking_wall_segments() {
    // 2 triangles forming quad X in [-2, 2], Z in [-2, 2] split diagonally from (-2, -2) to (2, 2).
    // Shared diagonal edge (2->0 on tri 0, 0->1 on tri 1) marked edge_type = 0 (FET_uncrossable).
    let verts = [
        [-2.0f32, 0.0, -2.0], // 0
        [2.0, 0.0, -2.0],     // 1
        [2.0, 0.0, 2.0],      // 2
        [-2.0, 0.0, 2.0],     // 3
    ];
    let mut vert_buf = Vec::new();
    vert_buf.extend_from_slice(&(verts.len() as u32).to_le_bytes());
    vert_buf.extend_from_slice(&encode_verts_raw(&verts));

    let write_tri60 = |out: &mut Vec<u8>,
                       idx: i32,
                       corners: [i32; 3],
                       neighbors: [i32; 3],
                       edge_types: [u8; 3]| {
        for c in corners {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&idx.to_le_bytes());
        for n in neighbors {
            out.extend_from_slice(&n.to_le_bytes());
        }
        for nf in [0.0f32, 1.0, 0.0] {
            out.extend_from_slice(&nf.to_le_bytes());
        }
        out.extend_from_slice(&edge_types);
        out.push(0u8); // fallthrough
        out.extend_from_slice(&0i32.to_le_bytes()); // part_tag
        for p in [-1i32, -1, -1] {
            out.extend_from_slice(&p.to_le_bytes());
        }
    };

    let mut tris_buf = Vec::new();
    tris_buf.extend_from_slice(&2u32.to_le_bytes());
    // Tri 0: (0,1,2), shared edge 2 (2->0) has neighbor 1, marked uncrossable (0)
    write_tri60(&mut tris_buf, 0, [0, 1, 2], [-1, -1, 1], [0, 0, 0]);
    // Tri 1: (0,2,3), shared edge 0 (0->2) has neighbor 0, marked crossable (1) on one side —
    // compiler must still enforce symmetry and block both directions.
    write_tri60(&mut tris_buf, 1, [0, 2, 3], [0, -1, -1], [1, 0, 0]);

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
                            vec![IffNode::chunk(
                                *b"DATA",
                                encode_cell_data_0005(0, "room", "room.flr"),
                            )],
                        )],
                    )],
                ),
            ],
        )],
    )
    .encode();

    let mut flrs = BTreeMap::new();
    flrs.insert("room.flr".to_string(), flr);

    let world = compile_pob_flr(&pob, &flrs, spawn_in(0, 1.0, 0.0, -1.0)).unwrap();
    let room = world.cell_by_name("room").unwrap();
    // 4 outer edges + 1 deduplicated interior uncrossable diagonal = 5 wall segments.
    assert_eq!(room.wall_segments.len(), 5);
    assert_eq!(room.triangles[0].neighbors, [-1, -1, -1]);
    assert_eq!(room.triangles[1].neighbors, [-1, -1, -1]);
}

#[test]
fn compiler_decodes_native_unprefixed_flor_0004_and_0005_tris_starting_at_vertex_zero() {
    let verts = [
        [-2.0f32, 0.0, -2.0], // 0
        [2.0, 0.0, -2.0],     // 1
        [2.0, 0.0, 2.0],      // 2
        [-2.0, 0.0, 2.0],     // 3
    ];
    let raw_verts = encode_verts_raw(&verts);

    let write_tri48 = |out: &mut Vec<u8>,
                       idx: i32,
                       corners: [i32; 3],
                       neighbors: [i32; 3],
                       edge_types: [u8; 3]| {
        for c in corners {
            out.extend_from_slice(&c.to_le_bytes());
        }
        out.extend_from_slice(&idx.to_le_bytes());
        for n in neighbors {
            out.extend_from_slice(&n.to_le_bytes());
        }
        for nf in [0.0f32, 1.0, 0.0] {
            out.extend_from_slice(&nf.to_le_bytes());
        }
        out.extend_from_slice(&edge_types);
        out.push(0u8); // fallthrough
        out.extend_from_slice(&0i32.to_le_bytes()); // part_tag
    };

    let write_tri60 = |out: &mut Vec<u8>,
                       idx: i32,
                       corners: [i32; 3],
                       neighbors: [i32; 3],
                       edge_types: [u8; 3],
                       portal_ids: [i32; 3]| {
        write_tri48(out, idx, corners, neighbors, edge_types);
        for p in portal_ids {
            out.extend_from_slice(&p.to_le_bytes());
        }
    };

    let single_cell_pob = IffNode::form(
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
                            vec![IffNode::chunk(
                                *b"DATA",
                                encode_cell_data_0005(0, "room", "room.flr"),
                            )],
                        )],
                    )],
                ),
            ],
        )],
    )
    .encode();

    let build_flor = |ver: [u8; 4], tris: Vec<u8>| {
        IffNode::form(
            *b"FLOR",
            vec![IffNode::form(
                ver,
                vec![
                    IffNode::chunk(*b"VERT", raw_verts.clone()),
                    IffNode::chunk(*b"TRIS", tris),
                ],
            )],
        )
        .encode()
    };

    // Native FLOR 0004 and FLOR 0005 both use unprefixed 60-byte FloorTri records
    // starting at vertex index 0 (verified against FloorMesh.cpp / FloorTri.cpp).
    let mut tris_blocked = Vec::new();
    write_tri60(
        &mut tris_blocked,
        0,
        [0, 1, 2],
        [-1, -1, 1],
        [0, 0, 0],
        [-1, -1, -1],
    );
    write_tri60(
        &mut tris_blocked,
        1,
        [0, 2, 3],
        [0, -1, -1],
        [1, 0, 0],
        [-1, -1, -1],
    );
    assert_eq!(tris_blocked.len(), 120);
    assert_eq!(&tris_blocked[0..4], &0i32.to_le_bytes());

    let mut tris_open = Vec::new();
    write_tri60(
        &mut tris_open,
        0,
        [0, 1, 2],
        [-1, -1, 1],
        [0, 0, 1],
        [-1, -1, -1],
    );
    write_tri60(
        &mut tris_open,
        1,
        [0, 2, 3],
        [0, -1, -1],
        [1, 0, 0],
        [-1, -1, -1],
    );

    for (label, ver) in [("FLOR 0004", *b"0004"), ("FLOR 0005", *b"0005")] {
        let mut flrs = BTreeMap::new();
        flrs.insert(
            "room.flr".to_string(),
            build_flor(ver, tris_blocked.clone()),
        );
        let world = compile_pob_flr(&single_cell_pob, &flrs, spawn_in(0, 1.0, 0.0, -1.0))
            .unwrap_or_else(|e| panic!("{label} blocked must compile cleanly: {e}"));
        let room = world.cell_by_name("room").unwrap();
        assert_eq!(room.triangles.len(), 2, "{label} blocked: triangle count");
        assert_eq!(
            room.wall_segments.len(),
            5,
            "{label} blocked: 4 outer walls + 1 uncrossable diagonal"
        );
        assert_eq!(room.triangles[0].neighbors, [-1, -1, -1], "{label} blocked");
        assert_eq!(room.triangles[1].neighbors, [-1, -1, -1], "{label} blocked");

        let mut flrs = BTreeMap::new();
        flrs.insert("room.flr".to_string(), build_flor(ver, tris_open.clone()));
        let world = compile_pob_flr(&single_cell_pob, &flrs, spawn_in(0, 0.0, 0.0, 0.0))
            .unwrap_or_else(|e| panic!("{label} open must compile cleanly: {e}"));
        let room = world.cell_by_name("room").unwrap();
        assert_eq!(room.triangles.len(), 2, "{label} open: triangle count");
        assert_eq!(
            room.wall_segments.len(),
            4,
            "{label} open: 4 outer walls only"
        );
        assert_eq!(room.triangles[0].neighbors, [-1, -1, 1], "{label} open");
        assert_eq!(room.triangles[1].neighbors, [0, -1, -1], "{label} open");
    }

    // Truncated / wrong-stride TRIS payloads must fail cleanly with IffParse for both 0004 and 0005.
    for (label, ver, bad_len) in [
        ("FLOR 0004 wrong stride 48B", *b"0004", 48usize),
        ("FLOR 0004 truncated 59B", *b"0004", 59usize),
        ("FLOR 0004 counted 64B", *b"0004", 64usize),
        ("FLOR 0005 wrong stride 48B", *b"0005", 48usize),
        ("FLOR 0005 truncated 59B", *b"0005", 59usize),
        ("FLOR 0005 counted 64B", *b"0005", 64usize),
    ] {
        let mut flrs = BTreeMap::new();
        flrs.insert("room.flr".to_string(), build_flor(ver, vec![0u8; bad_len]));
        let err = compile_pob_flr(&single_cell_pob, &flrs, CompileOptions::default())
            .expect_err(&format!("{label} must fail cleanly"));
        assert!(
            matches!(err, CollisionError::IffParse(_)),
            "{label}: expected IffParse, got {err:?}"
        );
    }
}

#[test]
fn compiler_resolves_cell_local_flr_portal_index_to_building_portal_id() {
    let make_portal_poly =
        |z: f32| encode_verts_raw(&[[-1.0, 0.0, z], [1.0, 0.0, z], [1.0, 3.0, z], [-1.0, 3.0, z]]);
    let mut prts_children = Vec::new();
    // Building portals 0..=4 are unused/disabled; building portal 5 sits at z = 2.03
    // (3 cm beyond the floor edge at z = 2.0, outside the 2 cm geometric fallback).
    for i in 0..5 {
        prts_children.push(IffNode::chunk(*b"PRTL", make_portal_poly(-10.0 - i as f32)));
    }
    prts_children.push(IffNode::chunk(*b"PRTL", make_portal_poly(2.03)));

    let make_prtl_0005 =
        |disabled: bool, passable: bool, building_portal_id: i32, target_cell: i32| {
            let mut buf = Vec::new();
            buf.push(u8::from(disabled));
            buf.push(u8::from(passable));
            buf.extend_from_slice(&building_portal_id.to_le_bytes());
            buf.push(1u8); // clockwise
            buf.extend_from_slice(&target_cell.to_le_bytes());
            buf.push(0u8); // empty doorStyle
            buf.push(0u8); // hasDoorHardpoint = false
            IffNode::form(*b"PRTL", vec![IffNode::chunk(*b"0005", buf)])
        };

    // Cell 0 ("foyer") lists disabled portal 2 at cell-local index 0, and passable building
    // portal 5 (-> cell 1) at cell-local index 1.
    let cell0 = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"DATA", encode_cell_data_0005(2, "foyer", "foyer.flr")),
                make_prtl_0005(true, false, 2, 1), // cell-local 0 (disabled)
                make_prtl_0005(false, true, 5, 1), // cell-local 1 -> building portal 5
            ],
        )],
    );
    // Cell 1 ("cantina") lists passable building portal 5 (-> cell 0) at cell-local index 0.
    let cell1 = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"DATA", encode_cell_data_0005(1, "cantina", "cantina.flr")),
                make_prtl_0005(false, true, 5, 0), // cell-local 0 -> building portal 5
            ],
        )],
    );

    let pob = IffNode::form(
        *b"PRTO",
        vec![IffNode::form(
            *b"0004",
            vec![
                IffNode::form(*b"PRTS", prts_children),
                IffNode::form(*b"CELS", vec![cell0, cell1]),
            ],
        )],
    )
    .encode();

    let encode_floor_60 = |verts: &[[f32; 3]], tris: &[([i32; 3], [i32; 3], [u8; 3], [i32; 3])]| {
        let mut tbytes = Vec::new();
        for (idx, (c, n, e, p)) in tris.iter().enumerate() {
            for v in c {
                tbytes.extend_from_slice(&v.to_le_bytes());
            }
            tbytes.extend_from_slice(&(idx as i32).to_le_bytes());
            for nb in n {
                tbytes.extend_from_slice(&nb.to_le_bytes());
            }
            for nf in [0.0f32, 1.0, 0.0] {
                tbytes.extend_from_slice(&nf.to_le_bytes());
            }
            tbytes.extend_from_slice(e);
            tbytes.push(0u8);
            tbytes.extend_from_slice(&0i32.to_le_bytes());
            for pid in p {
                tbytes.extend_from_slice(&pid.to_le_bytes());
            }
        }
        IffNode::form(
            *b"FLOR",
            vec![IffNode::form(
                *b"0005",
                vec![
                    IffNode::chunk(*b"VERT", encode_verts_raw(verts)),
                    IffNode::chunk(*b"TRIS", tbytes),
                ],
            )],
        )
        .encode()
    };

    // Foyer floor sits in z in [0, 2.0]; edge (1->2) at z = 2.0 references cell-local index 1
    // (building portal 5 at z = 2.03, 3 cm away -> beyond geometric fallback), while edge (0->1)
    // references cell-local index 0 (disabled portal 2 -> must stay a wall).
    let foyer_flr = encode_floor_60(
        &[
            [-1.0, 0.0, 0.0], // 0
            [1.0, 0.0, 0.0],  // 1
            [1.0, 0.0, 2.0],  // 2
            [-1.0, 0.0, 2.0], // 3
        ],
        &[
            ([0, 1, 2], [-1, -1, 1], [0, 0, 1], [0, -1, -1]),
            ([0, 2, 3], [0, -1, -1], [1, 0, 0], [-1, 1, -1]),
        ],
    );
    // Cantina floor sits in z in [2.06, 4.0]; edge (0->1) at z = 2.06 references cell-local
    // index 0 (building portal 5 at z = 2.03, 3 cm away).
    let cantina_flr = encode_floor_60(
        &[
            [-1.0, 0.0, 2.06], // 0
            [1.0, 0.0, 2.06],  // 1
            [1.0, 0.0, 4.0],   // 2
            [-1.0, 0.0, 4.0],  // 3
        ],
        &[
            ([0, 1, 2], [-1, -1, 1], [0, 0, 1], [0, -1, -1]),
            ([0, 2, 3], [0, -1, -1], [1, 0, 0], [-1, -1, -1]),
        ],
    );

    let mut flrs = BTreeMap::new();
    flrs.insert("foyer.flr".to_string(), foyer_flr);
    flrs.insert("cantina.flr".to_string(), cantina_flr);

    let world = compile_pob_flr(&pob, &flrs, CompileOptions::default()).unwrap();
    let foyer = world.cell_by_name("foyer").unwrap();
    let cantina = world.cell_by_name("cantina").unwrap();

    // Foyer edge (2->3) resolved cell-local index 1 -> building portal 5 (not turned into a wall).
    // Foyer edge (0->1) referenced disabled cell-local index 0 -> turned into a wall (-1).
    assert_eq!(foyer.triangles[0].portal_ids, [-1, -1, -1]);
    assert_eq!(foyer.triangles[1].portal_ids, [-1, 5, -1]);
    assert_eq!(
        foyer.wall_segments.len(),
        3,
        "only the 3 non-portal boundary edges should be walls"
    );

    // Cantina edge (0->1) resolved cell-local index 0 -> building portal 5.
    assert_eq!(cantina.triangles[0].portal_ids, [5, -1, -1]);
    assert_eq!(cantina.wall_segments.len(), 3);
}
