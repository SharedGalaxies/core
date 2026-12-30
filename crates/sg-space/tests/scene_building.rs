//! What a creator can describe, and what is refused before anyone loads it.

use std::collections::BTreeMap;

use serde_json::{json, Value};
use sg_collision::iff::IffNode;
use sg_collision::{
    house_iff_fixture, Bounds, Ground, MoveIntent, MoveState, MoveVerdict, Outside, RejectReason,
    Vec3,
};
use sg_modules::{
    ASSETS_CLASSIC_BASE_V1, SYS_FLIGHT_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};
use sg_space::scene::fixture::{self, SnapshotNode, HALL, HUT, PACK, SPEEDER, STALL};
use sg_space::scene::{
    build, check_environment, check_installed_world, terrain_hash, BrokenScene, BuiltScene,
    SceneDescription, Terrain,
};

type Files = BTreeMap<String, Vec<u8>>;

fn built(
    change: impl FnOnce(&mut SceneDescription, &mut Files),
) -> Result<BuiltScene, BrokenScene> {
    let (mut description, mut files) = (fixture::village(), fixture::village_files());
    change(&mut description, &mut files);
    build(&description, &files)
}

/// What is wrong with a changed village, in one text.
#[track_caller]
fn broken(change: impl FnOnce(&mut SceneDescription, &mut Files)) -> String {
    built(change).expect_err("it is broken").to_string()
}

fn part<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[test]
fn a_village_gets_its_ground_buildings_objects_and_requirements() {
    let village = built(|_, _| ()).unwrap();
    assert_eq!(village.warnings, []);
    let requires: Vec<&str> = village.requires.iter().map(|id| id.as_str()).collect();
    assert_eq!(requires, [SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1]);
    let packs = village.asset_packs.iter();
    let packs: Vec<&str> = packs.map(|pack| pack.id.as_str()).collect();
    // The looks of the visitors come from the classic one, whatever the scene is made of.
    assert_eq!(packs, [ASSETS_CLASSIC_BASE_V1, PACK]);

    let scene = &village.scene;
    let world = scene.world.as_ref().unwrap();
    assert_eq!(world.terrain_path, "terrain/test_village.trn");
    assert_eq!(world.time_of_day_minutes, 18 * 60 + 30);
    // Half a day and half an hour after sunrise, in days of an hour.
    assert_eq!(world.clock_seconds(), 1800 + 75);
    let buildings = scene.buildings.iter();
    let buildings = buildings.map(|b| (b.building_id.as_str(), b.first_cell, b.cell_count));
    assert_eq!(
        buildings.collect::<Vec<_>>(),
        [("hut", 1, 2), ("hall", 3, 3)]
    );
    // Without a height, it stands on the ground.
    assert_eq!(scene.buildings[0].transform.unwrap().y, 5.0);

    let [stall, speeder] = &scene.objects[..] else {
        panic!("{:?}", scene.objects);
    };
    let place = stall.entity.transform.unwrap();
    assert_eq!(
        (place.cell_id, place.x, place.y, place.z),
        (0, 12.0, 5.0, -6.0)
    );
    assert_eq!(place.yaw, std::f32::consts::PI);
    assert_eq!(stall.data["wares"], json!(["melons"]));
    // The second room of the hall, on its floor.
    let place = speeder.entity.transform.unwrap();
    assert_eq!((place.cell_id, place.y), (4, 0.3));
    let spawn = scene.collision.default_spawn().unwrap();
    assert_eq!((spawn.cell_id, spawn.pos), (0, Vec3::new(0.0, 5.0, 0.0)));
}

#[test]
fn a_scene_without_ground_is_open_space_or_only_interiors() {
    let open = built(|scene, _| {
        scene.ground = None;
        scene.open = part(json!({ "area": [-60, -60, 60, 60], "low": 0, "high": 50 }));
        let hut = scene.buildings.remove(0);
        scene.buildings = vec![hut];
        scene.buildings[0].at = part(json!([0, 20, 10]));
        scene.objects.clear();
        scene.spawns = part(json!([{ "at": [0, 20, 0] }]));
    });
    let open = open.unwrap();
    assert!(matches!(open.scene.collision.outside, Outside::Open(_)));
    assert!(!open.requires.iter().any(|id| id.as_str() == SYS_SCENE_V1));

    let interiors = built(|scene, _| {
        scene.ground = None;
        scene.buildings[0].at = part(json!([0, 0, 10]));
        scene.objects.remove(0);
        scene.spawns.remove(0);
    });
    let interiors = interiors.unwrap();
    assert_eq!(interiors.scene.collision.outside, Outside::Closed);
    assert_eq!(
        interiors.scene.collision.default_spawn().unwrap().cell_id,
        3
    );

    let floating = broken(|scene, _| {
        scene.ground = None;
        scene.open = part(json!({ "area": [-60, -60, 60, 60], "low": 0, "high": 50 }));
    });
    assert!(floating.contains("building `hut`: without ground, `at` needs all three coordinates"));
}

#[test]
fn heights_come_from_a_file_and_water_from_the_terrain() {
    let mut samples = String::new();
    for z in -40..=40 {
        for x in -40..=40 {
            samples += &format!("{} {} {}\n", x * 2, z * 2, if x < -20 { 1.0 } else { 5.0 });
        }
    }
    let ground = Ground::from_samples(&samples).unwrap().to_bytes();
    let change = |scene: &mut SceneDescription, files: &mut Files| {
        files.insert("village.sgground".into(), ground.clone());
        files.insert(
            "terrain/test_village.trn".into(),
            fixture::terrain(14, 2048.0, Some(3.0), false),
        );
        scene.ground = part(json!({
            "heights": "village.sgground", "area": [-70, -70, 70, 70], "max_slope": 45,
        }));
    };
    let village = built(change).unwrap();
    let Outside::Ground(ground) = &village.scene.collision.outside else {
        panic!("{:?}", village.scene.collision.outside);
    };
    assert_eq!(ground.height(-60.0, 0.0), Some(1.0));
    assert_eq!(ground.height(-75.0, 0.0), None, "beyond the area");
    assert_eq!(ground.water, Some(3.0));

    let problems = broken(|scene, files| {
        change(scene, files);
        scene.spawns = part(json!([{ "at": [0, 9, 0] }]));
        scene.ground.as_mut().unwrap().area = Some([-90.0, -70.0, 70.0, 70.0]);
    });
    assert!(problems.contains("the area goes beyond the heights, from -80, -80 to 80, 80"));
    let problems = broken(|scene, files| {
        change(scene, files);
        scene.spawns = part(json!([{ "at": [0, 9, 0] }]));
    });
    assert!(
        problems.contains("spawn `default`: nobody can stand there: the floor or ground there is at a height of 5.00"),
        "{problems}"
    );
}

#[test]
fn a_world_that_would_close_a_client_is_refused() {
    let missing = broken(|_, files| {
        files.remove("terrain/test_village.trn");
    });
    assert!(missing.contains("world: `terrain/test_village.trn` is not among the files"));
    assert!(missing.contains("A client without its terrain closes"));

    let table = "datatables/environment/test_village.iff";
    let no_sky = broken(|_, files| {
        files.remove(table);
    });
    assert!(no_sky.contains(&format!("`{table}` is not among the files")));
    // The table of the oldest client's own taanab is like this, and crashes it.
    let short = broken(|_, files| {
        files.insert(table.into(), fixture::environment(17));
    });
    assert!(
        short.contains("it has 17 columns where clients read 25, and crash"),
        "{short}"
    );

    for (terrain, message) in [
        (b"not a terrain".to_vec(), "the file is damaged"),
        (
            fixture::environment(25),
            "the file is not a `PTAT` or `MPTA` file",
        ),
        (
            fixture::terrain(12, 2048.0, None, false),
            "version 0012, which game clients cannot load",
        ),
        (
            fixture::terrain(14, 2048.0, None, true),
            "Remove its flora and add them as objects",
        ),
        (
            fixture::terrain(14, 100.0, None, false),
            "the area goes beyond the map, from -50, -50 to 50, 50",
        ),
    ] {
        let problems = broken(|_, files| {
            files.insert("terrain/test_village.trn".into(), terrain);
        });
        assert!(problems.contains(message), "{problems}");
    }

    let newer = built(|_, files| {
        let terrain = fixture::terrain(15, 2048.0, None, false);
        files.insert("terrain/test_village.trn".into(), terrain);
    });
    let warnings = newer.unwrap().warnings;
    assert!(
        warnings[0].message.contains("unknown to older clients"),
        "{warnings:?}"
    );

    let flown = broken(|scene, files| {
        scene.world.terrain = "terrain/space_village.trn".into();
        let terrain = files["terrain/test_village.trn"].clone();
        files.insert(scene.world.terrain.clone(), terrain);
        let environment = files[table].clone();
        files.insert(
            "datatables/environment/space_village.iff".into(),
            environment,
        );
    });
    assert!(flown.contains("flown through in ships"), "{flown}");
}

#[test]
fn an_environment_table_is_read_to_its_end_before_a_client_is_trusted_with_it() {
    let good = fixture::environment(25);
    assert_eq!(check_environment(&good), Ok(()));
    let kinds: Vec<String> = "sissffsffsiiffssssssssssf"
        .chars()
        .map(String::from)
        .collect();
    let kinds: Vec<&str> = kinds.iter().map(String::as_str).collect();
    let row = |kinds: &[&str]| -> Vec<u8> {
        let cell = |kind: &&str| vec![0; if *kind == "s" { 1 } else { 4 }];
        kinds.iter().flat_map(cell).collect()
    };
    let row = row(&kinds);
    let two = fixture::table(&kinds, 2, &[row.clone(), row.clone()].concat());
    assert_eq!(check_environment(&two), Ok(()));
    // Later clients can have columns of their own after those.
    let more = [&kinds[..], &["b", "v(a=1,b=2)[NONE]"]].concat();
    let more = fixture::table(&more, 1, &[&row[..], &[0; 8]].concat());
    assert_eq!(check_environment(&more), Ok(()));

    // Only the counts, as if the rest was cut off.
    let count = |name: &[u8; 4], count: i32| IffNode::chunk(*name, count.to_le_bytes().into());
    let table = |chunks: Vec<IffNode>| {
        let version = IffNode::form(*b"0001", chunks);
        IffNode::form(*b"DTII", vec![version]).encode()
    };
    let counts = table(vec![count(b"COLS", 25), count(b"ROWS", 1)]);
    assert_eq!(
        check_environment(&counts).unwrap_err(),
        "the table does not consist of COLS, TYPE and ROWS"
    );
    let empty = IffNode::chunk(*b"TYPE", vec![]);
    let headers = table(vec![count(b"COLS", 25), empty, count(b"ROWS", 1)]);
    let mut wrong_type = kinds.clone();
    wrong_type[4] = "s";
    let mut unknown_type = kinds.clone();
    unknown_type[1] = "x";
    let mut unknown_default = kinds.clone();
    unknown_default[1] = "e(a=1)[b]";
    for (table, message) in [
        (headers, "it ends within a text"),
        (fixture::table(&kinds, 1, &[]), "it ends within a text"),
        (
            fixture::table(&kinds, 1, &row[..row.len() - 1]),
            "the file is damaged",
        ),
        (fixture::table(&kinds, 2, &row), "it ends within a text"),
        (
            fixture::table(&kinds, i32::MAX, &row),
            "it ends within a text",
        ),
        (fixture::table(&kinds, 0, &[]), "it has no rows"),
        (fixture::table(&kinds, -1, &row), "it has no rows"),
        (
            fixture::table(&kinds, 1, &[&row[..], &[0]].concat()),
            "more content than its columns and rows",
        ),
        (
            fixture::table(&wrong_type, 1, &row),
            "its column 5 has the type `s` where clients read a number",
        ),
        (
            fixture::table(&unknown_type, 1, &row),
            "its column 2 has the type `x` where clients read a whole number",
        ),
        (
            fixture::table(&unknown_default, 1, &row),
            "its column 2 has the type `e(a=1)[b]`",
        ),
    ] {
        let error = check_environment(&table).unwrap_err();
        assert!(error.contains(message), "{message:?} is not in {error:?}");
        let path = "datatables/environment/test_village.iff";
        let problems = broken(|_, files| {
            files.insert(path.into(), table.clone());
        });
        assert!(problems.contains(message), "{problems}");
        let mut files = fixture::village_files();
        files.insert(path.into(), table);
        assert!(check_installed_world(&files, "test_village").is_err());
    }
}

/// Clients take the first thing in a file for its version, and the parts of a table in their order.
#[test]
fn a_file_with_something_that_clients_do_not_expect_is_refused() {
    let IffNode::Form { children, .. } = IffNode::parse(&fixture::environment(25)).unwrap() else {
        unreachable!();
    };
    let [IffNode::Form {
        children: parts, ..
    }] = &children[..]
    else {
        unreachable!();
    };
    let table = |children: Vec<IffNode>| IffNode::form(*b"DTII", children).encode();
    let with_parts = |version: &[u8; 4], parts: Vec<IffNode>| IffNode::form(*version, parts);
    let good = with_parts(b"0001", parts.clone());
    assert_eq!(check_environment(&table(vec![good.clone()])), Ok(()));

    let junk = IffNode::chunk(*b"JUNK", vec![1, 2, 3]);
    let other = IffNode::form(*b"JUNK", vec![]);
    for stray in [&junk, &other] {
        for children in [
            vec![stray.clone(), good.clone()],
            vec![good.clone(), stray.clone()],
        ] {
            assert!(check_environment(&table(children)).is_err());
        }
        for place in 0..=parts.len() {
            let mut parts = parts.clone();
            parts.insert(place, stray.clone());
            let error = check_environment(&table(vec![with_parts(b"0001", parts)]));
            assert!(error.is_err(), "{stray:?} at {place}");
        }
    }
    let mut swapped = parts.clone();
    swapped.swap(0, 1);
    assert!(check_environment(&table(vec![with_parts(b"0001", swapped)])).is_err());
    // Only these four digits are the version.
    for version in [b"+001", b"0002", b"000A"] {
        let versioned = with_parts(version, parts.clone());
        assert!(check_environment(&table(vec![versioned])).is_err());
    }
    let chunk = IffNode::chunk(*b"0001", vec![]);
    assert!(check_environment(&table(vec![chunk, good])).is_err());

    // The same goes for the terrain itself.
    let path = "terrain/test_village.trn";
    let terrain = fixture::village_files()[path].clone();
    let IffNode::Form {
        form_type,
        children,
    } = IffNode::parse(&terrain).unwrap()
    else {
        unreachable!();
    };
    for place in [0, 1] {
        let mut children = children.clone();
        if place == 0 {
            children.insert(0, junk.clone());
        } else if let IffNode::Form { children, .. } = &mut children[0] {
            children.insert(0, junk.clone());
        }
        let mut files = fixture::village_files();
        files.insert(path.into(), IffNode::form(form_type, children).encode());
        assert!(check_installed_world(&files, "test_village").is_err());
    }
}

/// Changes the parts of a terrain file, which are its DATA, TGEN and so on.
fn with_parts(terrain: &[u8], change: impl FnOnce(&mut Vec<IffNode>)) -> Vec<u8> {
    let mut root = IffNode::parse(terrain).unwrap();
    let IffNode::Form { children, .. } = &mut root else {
        unreachable!();
    };
    change(content_of(&mut children[0]));
    root.encode()
}

fn content_of(node: &mut IffNode) -> &mut Vec<IffNode> {
    match node {
        IffNode::Form { children, .. } => children,
        IffNode::Chunk { .. } => panic!("{node:?} is no form"),
    }
}

fn bytes_of(node: &mut IffNode) -> &mut Vec<u8> {
    match node {
        IffNode::Chunk { data, .. } => data,
        IffNode::Form { .. } => panic!("{node:?} is no chunk"),
    }
}

/// Why neither a scene nor a client's list of worlds can have this terrain.
#[track_caller]
fn refused_terrain(terrain: Vec<u8>) -> String {
    let path = "terrain/test_village.trn";
    let mut files = fixture::village_files();
    files.insert(path.into(), terrain.clone());
    let error = check_installed_world(&files, "test_village").expect_err("a client closes");
    let problems = broken(|_, files| {
        files.insert(path.into(), terrain);
    });
    assert!(problems.contains(&error), "{error:?} is not in {problems}");
    error
}

#[test]
fn a_terrain_is_read_as_far_as_clients_read_it() {
    for version in [13, 14, 15] {
        let whole = fixture::terrain(version, 2048.0, Some(3.0), false);
        let mut files = fixture::village_files();
        files.insert("terrain/test_village.trn".into(), whole.clone());
        let installed = check_installed_world(&files, "test_village");
        assert_eq!(installed, Ok(terrain_hash(&whole)), "version {version}");

        let IffNode::Form { mut children, .. } = IffNode::parse(&whole).unwrap() else {
            unreachable!();
        };
        let parts = content_of(&mut children[0]);
        let length = bytes_of(&mut parts[0]).len();
        for length in 0..length {
            refused_terrain(with_parts(&whole, |parts| {
                bytes_of(&mut parts[0]).truncate(length)
            }));
        }
        for place in 0..parts.len() {
            refused_terrain(with_parts(&whole, |parts| parts.truncate(place)));
            refused_terrain(with_parts(&whole, |parts| drop(parts.remove(place))));
            let junk = IffNode::form(*b"JUNK", vec![]);
            refused_terrain(with_parts(&whole, |parts| parts.insert(place, junk)));
        }
    }

    // Nothing at all after the length of a day.
    let village = fixture::terrain(14, 2048.0, None, false);
    let cut = with_parts(&village, |parts| {
        let data = bytes_of(&mut parts[0]);
        data.truncate(data.len() - 80);
        parts.truncate(1);
    });
    let error = refused_terrain(cut);
    assert!(error.contains("the file is damaged"), "{error}");
    let bare = refused_terrain(with_parts(&village, |parts| parts.truncate(1)));
    assert!(bare.contains("clients close without `TGEN`"), "{bare}");

    // Clients pass over more than they know, and need no map of the water and slopes.
    for good in [
        with_parts(&village, |parts| bytes_of(&mut parts[0]).push(1)),
        with_parts(&village, |parts| {
            parts.push(IffNode::form(*b"PIMP", vec![]))
        }),
        with_parts(&village, |parts| parts[2] = IffNode::form(*b"0000", vec![])),
    ] {
        built(|_, files| drop(files.insert("terrain/test_village.trn".into(), good))).unwrap();
    }
}

#[test]
fn the_maps_in_a_terrain_are_as_large_as_they_say() {
    let village = fixture::terrain(15, 2048.0, None, false);
    refused_terrain(with_parts(&village, |parts| {
        content_of(&mut parts[1]).clear()
    }));
    refused_terrain(with_parts(&village, |parts| {
        content_of(&mut parts[2]).clear()
    }));
    for map in [1, 2] {
        refused_terrain(with_parts(&village, |parts| {
            bytes_of(&mut content_of(&mut parts[2])[map]).truncate(8191);
        }));
    }
    let of_packed = |change: fn(&mut Vec<IffNode>)| {
        with_parts(&village, |parts| {
            change(content_of(&mut content_of(&mut parts[3])[0]));
        })
    };
    refused_terrain(of_packed(|map| bytes_of(&mut map[1]).truncate(1)));
    refused_terrain(of_packed(|map| bytes_of(&mut map[1]).push(0)));
    for size in [-3_i32, i32::MAX] {
        let mut map = of_packed(|_| ());
        map = with_parts(&map, |parts| {
            let map = content_of(&mut content_of(&mut parts[3])[0]);
            bytes_of(&mut map[0])[..4].copy_from_slice(&size.to_le_bytes());
        });
        refused_terrain(map);
    }
    refused_terrain(with_parts(&village, |parts| {
        drop(content_of(&mut parts[4]).pop())
    }));

    // The width of a chunk, and the number of tiles in it, follow the name and width of the map.
    for (offset, tiles) in [(4, 8.0_f32.to_le_bytes()), (8, 4_i32.to_le_bytes())] {
        let error = refused_terrain(with_parts(&village, |parts| {
            let data = bytes_of(&mut parts[0]);
            let name = data.iter().position(|byte| *byte == 0).unwrap() + 1;
            let there = &mut data[name + offset..][..4];
            assert_eq!(there, tiles);
            there.fill(0);
        }));
        assert!(error.contains("not divided into tiles"), "{error}");
    }
}

/// A terrain with these numbers in front of the maps of its water and slopes, which are this long.
fn with_baked_maps(widths: [f32; 2], size: [i32; 2], bytes: usize) -> Vec<u8> {
    let village = fixture::terrain(14, 2048.0, None, false);
    with_parts(&village, |parts| {
        let baked = content_of(&mut parts[2]);
        let widths = widths.iter().flat_map(|width| width.to_le_bytes());
        let size = size.iter().flat_map(|size| size.to_le_bytes());
        *bytes_of(&mut baked[0]) = widths.chain(size).collect();
        for map in [1, 2] {
            *bytes_of(&mut baked[map]) = vec![0; bytes];
        }
    })
}

#[test]
fn clients_can_find_every_chunk_in_the_maps_of_a_terrain() {
    let path = "terrain/test_village.trn";
    // Many terrains of the game were saved before their maps were made.
    for good in [
        with_baked_maps([2048.0, 8.0], [32, 256], 8192),
        with_baked_maps([0.0, 0.0], [0, 0], 0),
    ] {
        let mut files = fixture::village_files();
        files.insert(path.into(), good.clone());
        let installed = check_installed_world(&files, "test_village");
        assert_eq!(installed, Ok(terrain_hash(&good)));
        built(|_, files| drop(files.insert(path.into(), good))).unwrap();
    }
    for size in [[-32, 256], [32, -256], [-32, -256], [-1, 0], [0, i32::MIN]] {
        let error = refused_terrain(with_baked_maps([2048.0, 8.0], size, 8192));
        assert!(error.contains("another size"), "{size:?}: {error}");
    }
    let lengths = [0.0, -0.0, -8.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
    for length in lengths {
        for widths in [[2048.0, length], [length, 8.0]] {
            let error = refused_terrain(with_baked_maps(widths, [32, 256], 8192));
            assert!(
                error.contains("not divided into chunks"),
                "{widths:?}: {error}"
            );
        }
    }
}

fn form(name: &[u8; 4], content: Vec<IffNode>) -> IffNode {
    IffNode::form(*name, content)
}

/// A chunk of whole numbers, and of the bytes after them.
fn data(name: &[u8; 4], numbers: &[i32], rest: &[u8]) -> IffNode {
    let numbers = numbers.iter().flat_map(|number| number.to_le_bytes());
    IffNode::chunk(*name, numbers.chain(rest.iter().copied()).collect())
}

fn header(name: &str) -> IffNode {
    header_of(name, true)
}

fn header_of(name: &str, is_active: bool) -> IffNode {
    let name = [name.as_bytes(), &[0]].concat();
    let data = data(b"DATA", &[is_active.into()], &name);
    form(b"IHDR", vec![form(b"0001", vec![data])])
}

/// The settings of some noise.
fn noise() -> IffNode {
    form(
        b"MFRC",
        vec![form(b"0001", vec![data(b"DATA", &[1; 13], &[])])],
    )
}

/// A layer with these things in it.
fn layer(items: Vec<IffNode>) -> IffNode {
    let settings = data(b"ADTA", &[0, 0, 1], b"notes\0");
    let content = [vec![header("layer"), settings], items].concat();
    form(b"LAYR", vec![form(b"0003", content)])
}

/// Something in a layer: what comes after its header.
fn item(kind: &[u8; 4], version: &[u8; 4], content: IffNode) -> IffNode {
    form(kind, vec![form(version, vec![header("item"), content])])
}

fn floats(numbers: &[f32]) -> Vec<u8> {
    numbers.iter().flat_map(|n| n.to_le_bytes()).collect()
}

/// The places with heights between each two points of a path in turn: x, height and z.
fn heights_between(parts: &[&[[f32; 3]]]) -> IffNode {
    let parts = parts.iter().map(|part| {
        let places: Vec<u8> = part.iter().flat_map(|place| floats(place)).collect();
        IffNode::chunk(*b"SGMT", places)
    });
    form(b"HDTA", vec![form(b"0001", parts.collect())])
}

/// A road through these points, and how high it is at each if it says so itself.
fn road(
    between: Option<IffNode>,
    points: &[[f32; 2]],
    heights: &[f32],
    has_fixed_heights: bool,
) -> IffNode {
    wide_road(0.0, between, points, heights, has_fixed_heights)
}

/// The same with a width.
fn wide_road(
    width: f32,
    between: Option<IffNode>,
    points: &[[f32; 2]],
    heights: &[f32],
    has_fixed_heights: bool,
) -> IffNode {
    let count = |number: usize| (number as i32).to_le_bytes();
    let fields = [
        &count(points.len())[..],
        &floats(points.as_flattened()),
        &count(heights.len()),
        &floats(heights),
        &width.to_le_bytes(),
        // Its material and edges.
        &[0; 5 * 4],
        &i32::from(has_fixed_heights).to_le_bytes(),
    ];
    let fields = data(b"DATA", &[], &fields.concat());
    let content = between.into_iter().chain([fields]).collect();
    item(b"AROA", b"0006", form(b"DATA", content))
}

/// The village on a terrain whose groups and layers are these.
fn with_generator(groups: Vec<IffNode>) -> Vec<u8> {
    let village = fixture::terrain(14, 2048.0, None, false);
    with_parts(&village, |parts| {
        *content_of(&mut content_of(&mut parts[1])[0]) = groups;
    })
}

/// A family of each group, and a layer with much of what there is, in the way that the terrains of
/// the game have them.
fn full_generator() -> Vec<IffNode> {
    let group = |name, version, family| form(name, vec![form(version, vec![family])]);
    let family =
        |name, fields: IffNode, more: Vec<IffNode>| form(name, [vec![fields], more].concat());
    let shaders = [
        &b"sand\0surface\0rgb"[..],
        &[0; 8],
        &1_i32.to_le_bytes(),
        b"sand_a\0",
        &[0; 4],
    ];
    let heights = heights_between(&[&[[0.0, 1.0, 0.0], [8.0, 2.0, 0.0]]]);
    let road = road(Some(heights), &[[0.0, 0.0], [8.0, 0.0]], &[1.0, 2.0], true);
    let nested = layer(vec![
        item(b"FSLP", b"0002", data(b"DATA", &[0; 4], &[])),
        item(b"AEXC", b"0000", data(b"DATA", &[], &[])),
        item(b"APAS", b"0000", data(b"DATA", &[], &[0; 5])),
        item(
            b"AHTR",
            b"0003",
            form(b"DATA", vec![noise(), data(b"PARM", &[0; 3], &[])]),
        ),
    ]);
    let layers = layer(vec![
        item(b"BCIR", b"0002", data(b"DATA", &[0; 5], &[])),
        item(
            b"BPOL",
            b"0007",
            data(b"DATA", &[1, 0, 0, 0, 0, 0, 0, 0, 0], &[0]),
        ),
        item(
            b"AHFR",
            b"0003",
            form(b"DATA", vec![data(b"PARM", &[1, 0, 0], &[])]),
        ),
        road,
        // With two octaves, whose numbers come after the seed.
        item(
            b"FFRA",
            b"0001",
            data(b"DATA", &[0, 0, 0, 2, 0, 1, 0, 0, 0, 7, 0, 0, 0, 0, 1], &[]),
        ),
        nested,
    ]);
    vec![
        group(b"SGRP", b"0006", data(b"SFAM", &[1], &shaders.concat())),
        group(
            b"FGRP",
            b"0004",
            data(b"FFAM", &[1], b"rocks\0rgb\0\0\0\0\0\0\0\0"),
        ),
        group(
            b"RGRP",
            b"0004",
            data(b"RFAM", &[1], b"grass\0rgb\0\0\0\0\0\0\0\0"),
        ),
        group(
            b"EGRP",
            b"0002",
            family(b"EFAM", data(b"DATA", &[1], b"fog\0rgb\0\0\0\0"), vec![]),
        ),
        group(
            b"MGRP",
            b"0000",
            family(b"MFAM", data(b"DATA", &[1], b"hills\0"), vec![noise()]),
        ),
        // The pictures.
        group(
            b"MGRP",
            b"0000",
            family(
                b"MFAM",
                data(b"DATA", &[1], b"map\0terrain/map.tga\0"),
                vec![],
            ),
        ),
        form(b"LYRS", vec![layers]),
    ]
}

/// The generator with something put in the place of what is there, by the way to it.
fn with_changed(place: &[usize], change: impl FnOnce(&mut Vec<IffNode>, usize)) -> Vec<u8> {
    let mut groups = full_generator();
    let (last, way) = place.split_last().unwrap();
    let within = way
        .iter()
        .fold(&mut groups, |nodes, place| content_of(&mut nodes[*place]));
    change(within, *last);
    with_generator(groups)
}

/// The way to every node below these, and to themselves.
fn places(nodes: &[IffNode], way: &[usize], found: &mut Vec<Vec<usize>>) {
    for (place, node) in nodes.iter().enumerate() {
        let way = [way, &[place]].concat();
        if let IffNode::Form { children, .. } = node {
            places(children, &way, found);
        }
        found.push(way);
    }
}

/// Checks that both a scene and a client's list of worlds can have this terrain.
#[track_caller]
fn accepted(terrain: Vec<u8>) {
    let path = "terrain/test_village.trn";
    let mut files = fixture::village_files();
    files.insert(path.into(), terrain.clone());
    let installed = check_installed_world(&files, "test_village");
    assert_eq!(installed, Ok(terrain_hash(&terrain)));
    built(|description, files| {
        // Terrains that clients have already may scatter plants.
        description.world.pack = None;
        files.insert(path.into(), terrain);
    })
    .unwrap();
}

#[test]
fn a_terrain_has_groups_and_layers_that_clients_can_read() {
    accepted(with_generator(full_generator()));
    // Clients do without any of the groups if nothing needs one, and pass over what is behind all
    // that they know.
    accepted(with_generator(vec![]));
    accepted(with_generator(vec![form(b"LYRS", vec![layer(vec![])])]));
    accepted(with_generator(vec![form(
        b"MGRP",
        vec![form(b"0000", vec![])],
    )]));
    let stray = [full_generator(), vec![data(b"JUNK", &[1], &[])]].concat();
    accepted(with_generator(stray));

    let mut all = Vec::new();
    places(&full_generator(), &[], &mut all);
    let node_at = |place: &[usize]| {
        let mut nodes = full_generator();
        let (last, way) = place.split_last().unwrap();
        for place in way {
            nodes = content_of(&mut nodes[*place]).clone();
        }
        nodes[*last].clone()
    };
    let (mut chunks, mut versions) = (0, 0);
    for place in &all {
        match node_at(place) {
            // All that is in a chunk is read.
            IffNode::Chunk { tag, data } => {
                chunks += 1;
                for length in 0..data.len() {
                    refused_terrain(with_changed(place, |nodes, last| {
                        bytes_of(&mut nodes[last]).truncate(length);
                    }));
                }
                refused_terrain(with_changed(place, |nodes, last| {
                    nodes[last] = form(&tag, vec![]);
                }));
            }
            // Whatever has a version, has one that clients know.
            IffNode::Form { form_type, .. } if form_type[0].is_ascii_digit() => {
                versions += 1;
                for version in [b"0099", b"+001", b"JUNK"] {
                    let error = refused_terrain(with_changed(place, |nodes, last| {
                        let content = content_of(&mut nodes[last]).clone();
                        nodes[last] = form(version, content);
                    }));
                    assert!(error.contains("version"), "{place:?}: {error}");
                }
                refused_terrain(with_changed(place, |nodes, last| drop(nodes.remove(last))));
            }
            IffNode::Form { .. } => {}
        }
    }
    assert!(chunks > 20 && versions > 20, "{chunks}, {versions}");
}

#[test]
fn a_family_or_layer_without_its_data_is_refused() {
    let without_data = "clients close without `DATA`";
    let versions = [
        (b"EGRP", b"0002", form(b"EFAM", vec![])),
        (b"MGRP", b"0000", form(b"MFAM", vec![])),
    ];
    for (group, version, family) in versions {
        let group = form(group, vec![form(version, vec![family])]);
        let error = refused_terrain(with_generator(vec![group]));
        assert!(error.contains(without_data), "{error}");
    }
    // A family of noise without the noise, and pictures without the name of a file.
    let named = |name: &[u8]| form(b"MFAM", vec![data(b"DATA", &[1], name)]);
    let noise_only = |family| form(b"MGRP", vec![form(b"0000", vec![family])]);
    let error = refused_terrain(with_generator(vec![noise_only(named(b"hills\0"))]));
    assert!(error.contains("clients close without `MFRC`"), "{error}");
    let no_noise = form(b"MGRP", vec![form(b"0000", vec![])]);
    let picture = noise_only(named(b"map\0"));
    refused_terrain(with_generator(vec![no_noise.clone(), picture]));

    let chunks = [
        (b"SGRP", b"0006", b"SFAM"),
        (b"FGRP", b"0008", b"FFAM"),
        (b"RGRP", b"0004", b"RFAM"),
    ];
    for (group, version, family) in chunks {
        for wrong in [
            data(family, &[], &[]),
            data(b"JUNK", &[], &[]),
            form(family, vec![]),
        ] {
            let group = form(group, vec![form(version, vec![wrong])]);
            refused_terrain(with_generator(vec![group]));
        }
    }
    // Clients never knew the oldest version of this one.
    let plants = form(b"FGRP", vec![form(b"0000", vec![])]);
    refused_terrain(with_generator(vec![plants]));

    // Clients look for pictures by the name of the noise, and never find the layers behind this.
    let pictures = form(b"BGRP", vec![form(b"0000", vec![])]);
    let layers = form(b"LYRS", vec![]);
    let error = refused_terrain(with_generator(vec![pictures, layers.clone()]));
    assert!(error.contains("never get to `LYRS`"), "{error}");
    let shaders = form(b"SGRP", vec![form(b"0006", vec![])]);
    refused_terrain(with_generator(vec![layers, shaders]));

    let circle = |numbers| item(b"BCIR", b"0002", data(b"DATA", numbers, &[]));
    let layers = |items| with_generator(vec![form(b"LYRS", items)]);
    let empty = item(b"AEXC", b"0000", form(b"DATA", vec![]));
    for (items, message) in [
        (vec![form(b"LAYR", vec![form(b"0003", vec![])])], "`IHDR`"),
        (vec![circle(&[0; 5])], "in the place of a layer"),
        (vec![layer(vec![circle(&[0; 4])])], "damaged"),
        (vec![layer(vec![empty])], without_data),
        // Clients once had these, and lose count of what is in the layer after one.
        (vec![layer(vec![form(b"AHSM", vec![])])], "do not know"),
        (
            vec![layer(vec![data(b"JUNK", &[], &[])])],
            "in the place of a layer",
        ),
    ] {
        let error = refused_terrain(layers(items));
        assert!(error.contains(message), "{message} is not in {error}");
    }
}

/// The groups with a family 1 in each, and a layer with something in it.
fn with_item(item: IffNode) -> Vec<u8> {
    let mut groups = full_generator();
    groups[6] = form(b"LYRS", vec![layer(vec![item])]);
    with_generator(groups)
}

#[test]
fn a_family_that_clients_look_for_is_in_its_group() {
    let in_data = |kind, version, numbers: &[i32]| item(kind, version, data(b"DATA", numbers, &[]));
    let in_form = |kind, version, numbers: &[i32], rest: &[u8]| {
        let content = form(b"DATA", vec![data(b"PARM", numbers, rest)]);
        item(kind, version, content)
    };
    type Using<'a> = &'a dyn Fn(i32) -> IffNode;
    let users: [(&str, Using); 17] = [
        ("MGRP", &|id| in_form(b"AHFR", b"0003", &[id, 0, 0], &[])),
        ("MGRP", &|id| in_form(b"ACRF", b"0001", &[id, 0], b"ramp\0")),
        ("MGRP", &|id| {
            in_form(b"FFRA", b"0005", &[id, 0, 0, 0, 0, 0], &[])
        }),
        ("MGRP", &|id| {
            in_form(b"FBIT", b"0000", &[id, 0, 0, 0, 0], &[])
        }),
        ("MGRP", &|id| {
            in_form(b"FBIT", b"0001", &[id, 0, 0, 0, 0, 0], &[])
        }),
        ("EGRP", &|id| in_data(b"AENV", b"0000", &[id, 0, 0])),
        ("SGRP", &|id| in_data(b"ASCN", b"0000", &[id])),
        ("SGRP", &|id| in_data(b"ASCN", b"0001", &[id, 1, 0])),
        ("SGRP", &|id| in_data(b"ASRP", b"0000", &[1, id])),
        ("SGRP", &|id| in_data(b"ASRP", b"0001", &[1, id, 1, 0])),
        ("FGRP", &|id| in_data(b"AFCN", b"0001", &[id])),
        ("FGRP", &|id| in_data(b"AFSC", b"0002", &[id, 0])),
        ("FGRP", &|id| in_data(b"AFSN", b"0003", &[id, 0, 0])),
        ("FGRP", &|id| in_data(b"AFSC", b"0004", &[id, 0, 0, 1, 0])),
        ("RGRP", &|id| in_data(b"ARCN", b"0000", &[id])),
        ("RGRP", &|id| in_data(b"AFDN", b"0001", &[id, 0, 0])),
        ("RGRP", &|id| in_data(b"AFDF", b"0002", &[id, 0, 0, 1, 0])),
    ];
    for (group, using) in users {
        accepted(with_item(using(1)));
        for missing in [0, 7, -1] {
            let error = refused_terrain(with_item(using(missing)));
            let message = format!("without the family {missing} in `{group}`");
            assert!(error.contains(&message), "{message} is not in {error}");
        }
        // Clients start with -1 as the last family that they looked for, and never look for that
        // one. They do not remember any pictures.
        let mut groups = full_generator();
        let is_picture =
            matches!(&using(1), IffNode::Form { form_type, .. } if form_type == b"FBIT");
        let places: &[usize] = match (group, is_picture) {
            ("MGRP", false) => &[4],
            ("MGRP", true) => &[5],
            _ => &[0, 1, 2, 3],
        };
        for place in places {
            let family = &mut content_of(&mut content_of(&mut groups[*place])[0])[0];
            let numbered = match family {
                IffNode::Form { children, .. } => &mut children[0],
                chunk => chunk,
            };
            bytes_of(numbered)[..4].copy_from_slice(&(-1_i32).to_le_bytes());
        }
        groups[6] = form(b"LYRS", vec![layer(vec![using(-1)])]);
        if is_picture {
            accepted(with_generator(groups));
        } else {
            let error = refused_terrain(with_generator(groups));
            // Noise is refused whether anything uses it or not.
            let message = match group {
                "MGRP" => "noise in the family -1, and clients never look".into(),
                _ => format!("the family -1 in `{group}`, and clients never look"),
            };
            assert!(error.contains(&message), "{message} is not in {error}");
        }
        // Nor is there any if the group is not.
        let layers = form(b"LYRS", vec![layer(vec![using(1)])]);
        refused_terrain(with_generator(vec![layers]));
    }

    // Noise and pictures have families of their own.
    let mut groups = full_generator();
    groups[5] = form(b"MGRP", vec![form(b"0000", vec![])]);
    groups[6] = form(
        b"LYRS",
        vec![layer(vec![in_form(
            b"FBIT",
            b"0001",
            &[1, 0, 0, 0, 0, 0],
            &[],
        )])],
    );
    refused_terrain(with_generator(groups));

    // The oldest version of this names no family, and clients look for the first.
    refused_terrain(with_item(in_data(b"AFCN", b"0000", &[])));
    // These only take plants away, compare materials, or do without a material.
    accepted(with_item(in_data(b"AFSC", b"0004", &[7, 0, 1, 0, 0])));
    accepted(with_item(in_data(b"AFDN", b"0002", &[7, 0, 1, 0, 0])));
    accepted(with_item(in_data(b"FSHD", b"0000", &[7])));
    accepted(with_item(in_data(b"ASRP", b"0000", &[7, 1])));
    // Older versions bring their own noise.
    accepted(with_item(own_noise(b"AHFR", b"0002", &[0, 0], &[])));
}

/// Something in a layer that brings its own noise.
fn own_noise(kind: &[u8; 4], version: &[u8; 4], numbers: &[i32], rest: &[u8]) -> IffNode {
    let content = vec![noise(), data(b"PARM", numbers, rest)];
    item(kind, version, form(b"DATA", content))
}

/// Clients use a family of the group for noise that a layer brings, if one has the same.
#[test]
fn noise_that_a_layer_brings_is_never_that_of_a_family_that_clients_do_not_look_for() {
    let family = |id, noise| form(b"MFAM", vec![data(b"DATA", &[id], b"hills\0"), noise]);
    let with = |families: Vec<IffNode>, item: IffNode| {
        let mut groups = full_generator();
        groups[4] = form(b"MGRP", vec![form(b"0000", families)]);
        groups[6] = form(b"LYRS", vec![layer(vec![item])]);
        with_generator(groups)
    };
    for item in [
        own_noise(b"AHFR", b"0002", &[0, 0], &[]),
        own_noise(b"FFRA", b"0004", &[0; 5], &[]),
        own_noise(b"ACRF", b"0000", &[0], b"ramp\0"),
    ] {
        accepted(with(vec![], item.clone()));
        accepted(with(vec![family(1, noise())], item.clone()));
        accepted(with(vec![family(-2, noise())], item.clone()));
        for families in [
            vec![family(-1, noise())],
            vec![family(1, noise()), family(-1, noise())],
        ] {
            let error = refused_terrain(with(families, item.clone()));
            assert!(error.contains("noise in the family -1"), "{error}");
        }
    }
}

/// Clients read what is not active, but make nothing with it.
#[test]
fn what_is_not_active_in_a_terrain_needs_no_family_or_heights() {
    let inactive = |mut node: IffNode| {
        content_of(&mut content_of(&mut node)[0])[0] = header_of("off", false);
        node
    };
    let noise = data(b"PARM", &[7, 0, 0], &[]);
    let no_family = item(b"AHFR", b"0003", form(b"DATA", vec![noise]));
    let points = [[0.0, 0.0], [8.0, 0.0]];
    let no_heights = road(Some(heights_between(&[&[]])), &points, &[], true);
    for wrong in [no_family, no_heights] {
        refused_terrain(with_item(wrong.clone()));
        refused_terrain(with_item(layer(vec![wrong.clone()])));
        accepted(with_item(inactive(wrong.clone())));
        accepted(with_item(inactive(layer(vec![wrong.clone()]))));
        accepted(with_item(inactive(layer(vec![layer(vec![wrong.clone()])]))));

        // The oldest layers have another one in between.
        let oldest = |layer_on, action_on| {
            let action = vec![header_of("action", action_on), wrong.clone()];
            let action = form(b"ACTN", vec![form(b"0000", action)]);
            let content = vec![header_of("layer", layer_on), action];
            with_item(form(b"LAYR", vec![form(b"0000", content)]))
        };
        refused_terrain(oldest(true, true));
        accepted(oldest(false, true));
        accepted(oldest(true, false));
    }
}

fn wide_river(width: f32, between: Option<IffNode>, points: &[[f32; 2]]) -> IffNode {
    let fields = [
        &(points.len() as i32).to_le_bytes()[..],
        &floats(points.as_flattened()),
        &width.to_le_bytes(),
        &[0; 10 * 4 + 1 + 4],
    ];
    let fields = data(b"DATA", &[], &fields.concat());
    let content = between.into_iter().chain([fields]).collect();
    item(b"ARIV", b"0006", form(b"DATA", content))
}

#[test]
fn roads_and_rivers_have_the_heights_that_clients_look_for() {
    let points = [[0.0, 0.0], [8.0, 0.0], [8.0, 8.0]];
    let first = [[0.0, 1.0, 0.0], [4.0, 1.0, 0.0], [8.0, 2.0, 0.0]];
    let second = [[8.0, 2.0, 0.0], [8.0, 3.0, 8.0]];
    let river = |between, points: &[[f32; 2]]| wide_river(0.0, between, points);
    let either = |between: Option<IffNode>, points: &[[f32; 2]]| {
        let road = road(between.clone(), points, &[], false);
        [road, river(between, points)].map(with_item)
    };

    let same = [[8.0, 0.0], [8.0, 0.0]];
    let good: [(Option<&[&[[f32; 3]]]>, &[[f32; 2]]); 7] = [
        (Some(&[&first]), &points[..2]),
        (Some(&[&first, &second]), &points),
        // Clients never look at any more.
        (Some(&[&first, &second, &[]]), &points),
        // Without any heights, they take 0.
        (None, &points),
        (Some(&[]), &points),
        (Some(&[&first]), &[]),
        // Nothing is between two points at the same place.
        (Some(&[&second[..1]]), &same),
    ];
    for (between, points) in good {
        either(between.map(heights_between), points)
            .into_iter()
            .for_each(accepted);
    }
    let bad: [(&[&[[f32; 3]]], &[[f32; 2]]); 8] = [
        (&[&[]], &points[..2]),
        (&[&first[..1]], &points[..2]),
        (&[&[first[0], first[0]]], &points[..2]),
        (&[&first], &points),
        (&[&first, &[]], &points),
        (&[&[], &second], &points),
        (&[&first], &points[..1]),
        (&[&[]], &same),
    ];
    for (between, points) in bad {
        for terrain in either(Some(heights_between(between)), points) {
            let error = refused_terrain(terrain);
            assert!(error.contains("without the heights"), "{error}");
        }
    }

    // Clients divide by 0 where a part of a path is at the lowest x or z with a height, or below. The
    // road is given by its ends, and the heights by the ends that they have.
    let short = |from: [f32; 2], to: [f32; 2], places: &[[f32; 2]]| {
        let heights: Vec<[f32; 3]> = places.iter().map(|[x, z]| [*x, 1.0, *z]).collect();
        either(Some(heights_between(&[&heights])), &[from, to])
    };
    // From x and z to those of a road along x or z, on either side of the middle of the map.
    let turned: [fn([f32; 2]) -> [f32; 2]; 4] = [
        |[x, z]| [x, z],
        |[x, z]| [z, x],
        |[x, z]| [x - 4000.0, z],
        |[x, z]| [z, x - 4000.0],
    ];
    let (low, middle, high) = ([0.0, 0.0], [4.0, 0.0], [8.0, 0.0]);
    let below = [-1.0, 0.0];
    for turn in turned {
        for (from, to, places, is_good) in [
            (high, low, &[high, middle][..], false),
            (high, low, &[middle, high], false),
            (low, high, &[middle, high], false),
            (low, high, &[high, middle], false),
            (high, low, &[high, [7.0, 0.0], [0.5, 0.0]], false),
            (low, high, &[low, middle, low], false),
            (low, high, &[middle, middle], false),
            // Across the road, and with a road that hardly goes the way that the heights go.
            (low, high, &[low, [0.0, 8.0]], false),
            (low, [0.001, 8.0], &[low, high], false),
            (high, low, &[high, low], true),
            (high, low, &[high, middle, low], true),
            (low, high, &[high, low], true),
            // Past the highest one, clients take the height there.
            (low, high, &[low, middle], true),
            (high, low, &[middle, low], true),
            (low, high, &[below, middle], true),
            (low, [8.0, 8.0], &[low, [8.0, 8.0]], true),
            ([8.0, 3.0], low, &[[8.0, 3.0], low], true),
        ] {
            let places: Vec<[f32; 2]> = places.iter().copied().map(turn).collect();
            for terrain in short(turn(from), turn(to), &places) {
                if is_good {
                    accepted(terrain);
                } else {
                    let error = refused_terrain(terrain);
                    assert!(error.contains("without the heights"), "{error}");
                }
            }
        }
    }
    // Nor can they make ground of what is not a number.
    for (place, number) in [(0, f32::NAN), (4, f32::NAN), (7, f32::INFINITY)] {
        let mut heights = first;
        heights.as_flattened_mut()[place] = number;
        for terrain in either(Some(heights_between(&[&heights])), &points[..2]) {
            refused_terrain(terrain);
        }
    }

    // Older ones have a single list, and always two points.
    let oldest = |heights: &[[f32; 3]]| {
        let list = data(b"0000", &[], &floats(heights.as_flattened()));
        let fields = floats(&[0.0, 0.0, 8.0, 0.0, 4.0]);
        let content = vec![form(b"ROAD", vec![list]), data(b"DATA", &[], &fields)];
        with_item(item(b"AROA", b"0002", form(b"DATA", content)))
    };
    accepted(oldest(&first));
    refused_terrain(oldest(&[]));
    refused_terrain(oldest(&first[..1]));
    refused_terrain(oldest(&first[1..]));

    // Clients pass over the heights of still water.
    let water = [
        &2_i32.to_le_bytes()[..],
        &floats(&[0.0, 0.0, 8.0, 0.0]),
        &[0; 3 * 4 + 1],
    ];
    let water = data(b"DATA", &[], &water.concat());
    let content = form(b"DATA", vec![heights_between(&[&[]]), water]);
    accepted(with_item(item(b"ARIB", b"0000", content)));
}

#[test]
fn a_road_with_heights_of_its_own_has_one_for_each_point() {
    let points = [[0.0, 0.0], [8.0, 0.0]];
    let between = || heights_between(&[&[[0.0, 1.0, 0.0], [8.0, 2.0, 0.0]]]);
    for between in [None, Some(between())] {
        let road =
            |heights: &[f32], fixed| with_item(road(between.clone(), &points, heights, fixed));
        accepted(road(&[1.0, 2.0], true));
        for heights in [&[][..], &[1.0], &[1.0, 2.0, 3.0]] {
            let error = refused_terrain(road(heights, true));
            assert!(error.contains("without one for each"), "{error}");
            // Clients pass over them.
            accepted(road(heights, false));
        }
    }
}

/// Whether clients divide 0 by 0 for a pole that a road through two points is near to, one metre from
/// the next. They look for the nearest place on the road, and then for that among the places with
/// heights, which are given from the lowest on.
fn is_rounded_to_the_lowest(width: f32, places: [[f32; 2]; 2], [from, to]: [[f32; 2]; 2]) -> bool {
    let square = |a: [f32; 2], b: [f32; 2]| {
        let [x, z] = [a[0] - b[0], a[1] - b[1]];
        x * x + z * z
    };
    let apart = [0, 1].map(|axis| (places[1][axis] - places[0][axis]).abs());
    let axis = usize::from(apart[0] < apart[1]);
    let poles = |axis: usize| {
        let (low, high) = (from[axis].min(to[axis]), from[axis].max(to[axis]));
        ((low - width) as i32..=(high + width) as i32).map(|pole| pole as f32)
    };
    poles(0).any(|x| {
        poles(1).any(|z| {
            let pole = [x, z];
            let ahead = [to[0] - from[0], to[1] - from[1]];
            let share = ((x - from[0]) * ahead[0] + (z - from[1]) * ahead[1]) / square(to, from);
            let place = [ahead[0] * share + from[0], ahead[1] * share + from[1]];
            let ends = square(pole, from).min(square(pole, to));
            let nearest = ends.min((width * 0.5) * (width * 0.5));
            (0.0..=1.0).contains(&share)
                && square(pole, place) < nearest
                && place[axis] <= places[0][axis]
        })
    })
}

/// Clients look for a height at the nearest place on a road to each pole of the ground, and round
/// that. If it ends up at the lowest place with a height, but not at the end of the road, they
/// divide 0 by 0.
#[test]
fn no_place_on_a_road_is_rounded_to_the_lowest_one_with_a_height() {
    let wide = |width: f32, places: [[f32; 2]; 2], points: [[f32; 2]; 2]| {
        let heights = || heights_between(&[&places.map(|[x, z]| [x, 1.0, z])]);
        [
            wide_road(width, Some(heights()), &points, &[], false),
            wide_road(width, Some(heights()), &points, &[1.0, 2.0], true),
            wide_river(width, Some(heights()), &points),
        ]
    };
    let off = 2.0_f32.powi(-12);
    let diagonal = [[6000.0, -off], [6008.0, 8.0 - off]];
    for item in wide(12.0, diagonal, diagonal) {
        let error = refused_terrain(with_item(item));
        assert!(error.contains("without the heights"), "{error}");
    }

    // The same at other angles, either way along, on all sides of the middle of the map, and with
    // ends that are more or less far from a pole.
    let (mut good, mut bad) = (0, 0);
    let turned: [fn([f32; 2]) -> [f32; 2]; 4] = [
        |[x, z]| [x, z],
        |[x, z]| [z, x],
        |[x, z]| [-x, z],
        |[x, z]| [z, -x],
    ];
    for (across, down) in [
        (8.0, 8.0),
        (8.0, -8.0),
        (16.0, 8.0),
        (23.0, 7.0),
        (9.0, -2.5),
    ] {
        for shift in [0.0, 1.0, -1.0, 1.5, -3.0, 16.0, 1024.0, 1536.0] {
            for start in [6000.0, 6003.0, 1000.0, 4095.0] {
                for turn in turned {
                    let low = [start, shift * off];
                    let points = [low, [low[0] + across, low[1] + down]].map(turn);
                    for points in [points, [points[1], points[0]]] {
                        let apart = [0, 1].map(|axis| (points[1][axis] - points[0][axis]).abs());
                        let axis = usize::from(apart[0] < apart[1]);
                        let mut places = points;
                        places.sort_by(|a, b| a[axis].total_cmp(&b[axis]));
                        for width in [0.5, 12.0] {
                            let is_bad = is_rounded_to_the_lowest(width, places, points);
                            for item in wide(width, places, points) {
                                let read = Terrain::read(&with_item(item));
                                assert_eq!(read.is_err(), is_bad, "{width} m, {points:?}");
                            }
                            *(if is_bad { &mut bad } else { &mut good }) += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(good > 100 && bad > 100, "{good}, {bad}");

    let good = |item: IffNode| accepted(with_item(item));
    // With heights from further down on, nothing is at the lowest place.
    let further = [[5999.0, -1.0 - off], diagonal[1]];
    wide(12.0, further, diagonal).into_iter().for_each(good);
    // No pole is near such roads.
    let between_poles = [[6000.25, -off], [6008.25, 8.0 - off]];
    let thin = off / 2.0;
    for (width, points) in [(0.5, between_poles), (thin, diagonal), (0.0, diagonal)] {
        wide(width, points, points).into_iter().for_each(good);
    }
    // Places that need no rounding are at the end of the road, or past it.
    let even = [[6000.0, 0.0], [6008.0, 8.0]];
    let odd = [[-4438.0, 1876.0], [-4368.0, 1896.0]];
    for points in [even, odd, [even[1], even[0]], [odd[1], odd[0]]] {
        wide(12.0, points, points).into_iter().for_each(good);
    }

    // If the poles themselves are rounded, a road counts as near to one of them.
    let with_tiles = |tiles: i32, item: IffNode| {
        let mut terrain = with_item(item);
        // After the name, the width of the map and that of a chunk.
        let name = b"terrain/test.trn\0";
        let start = terrain.windows(name.len()).position(|at| at == name);
        let start = start.unwrap() + name.len() + 8;
        assert_eq!(terrain[start..start + 4], 4_i32.to_le_bytes());
        terrain[start..start + 4].copy_from_slice(&tiles.to_le_bytes());
        terrain
    };
    for item in wide(0.5, between_poles, between_poles) {
        accepted(with_tiles(8, item.clone()));
        refused_terrain(with_tiles(3, item));
    }
    let level = [[6000.25, 1.0], [6008.25, 1.0]];
    for item in wide(12.0, level, level) {
        accepted(with_tiles(3, item));
    }
}

/// Clients also look for the height at each building itself, and at some poles around it that are
/// just as far from the grid.
#[test]
fn no_building_is_where_a_road_is_rounded_to_the_lowest_place_with_a_height() {
    let village_at = |item: &IffNode, place: [f32; 2]| {
        let mut terrain = with_item(item.clone());
        // After the name comes the width of the map.
        let name = b"terrain/test.trn\0";
        let start = terrain.windows(name.len()).position(|at| at == name);
        let start = start.unwrap() + name.len();
        terrain[start..start + 4].copy_from_slice(&16_384_f32.to_le_bytes());
        built(|description, files| {
            description.world.pack = None;
            files.insert("terrain/test_village.trn".into(), terrain);
            // Just the hut, on ground around the road.
            let [x, z] = place;
            description.ground = part(json!({ "flat": 5, "area": [5900, -100, 6100, 100] }));
            description.buildings.truncate(1);
            description.buildings[0].at = part(json!([x, z]));
            description.objects.clear();
            description.spawns = part(json!([{ "at": [5950, -50] }]));
        })
    };
    let off = 2.0_f32.powi(-12);
    let points = [[6000.25, -off], [6008.25, 8.0 - off]];
    let places = points.map(|[x, z]| [x, 1.0, z]);
    let between = || Some(heights_between(&[&places]));
    let items = [
        wide_road(0.5, between(), &points, &[], false),
        wide_road(0.5, between(), &points, &[1.0, 2.0], true),
        wide_river(0.5, between(), &points),
    ];
    for item in items {
        let refused = |place: [f32; 2]| {
            let built = village_at(&item, place).map(drop);
            let error = built.expect_err("clients divide 0 by 0").to_string();
            assert!(error.contains("building `hut`"), "{error}");
            assert!(error.contains("a road or river"), "{error}");
        };
        // No pole of the ground is near this road, but this building is, or a pole next to it.
        refused([6000.25, 0.0]);
        for (x, z) in [(1.0, 0.0), (0.0, -1.0), (-2.0, 1.0), (2.0, 2.0)] {
            refused([6000.25 + x, z]);
        }
        // Clients round this one to the same place, since they go there from two poles further down.
        refused([6000.25, 1e-9]);
        for place in [
            [6050.0, 10.0],
            // On the grid, and as far from it on the road.
            [6000.0, 0.0],
            [6004.25, 4.0],
            [6000.25, 20.0],
            [6020.25, 0.0],
        ] {
            if let Err(error) = village_at(&item, place) {
                panic!("{place:?}: {error}");
            }
        }
        // Clients make nothing with what is not active.
        let mut idle = item.clone();
        content_of(&mut content_of(&mut idle)[0])[0] = header_of("off", false);
        village_at(&idle, [6000.25, 0.0]).unwrap();
    }
}

#[test]
fn roads_and_rivers_are_at_places_and_heights_that_are_numbers() {
    let points = [[0.0, 0.0], [8.0, 0.0]];
    let refused = |item: IffNode| {
        let error = refused_terrain(with_item(item.clone()));
        assert!(error.contains("not a number"), "{error}");
        // Clients make nothing with what is not active.
        let mut item = item;
        content_of(&mut content_of(&mut item)[0])[0] = header_of("off", false);
        accepted(with_item(item));
    };
    let between = || heights_between(&[&[[0.0, 1.0, 0.0], [8.0, 2.0, 0.0]]]);
    for wrong in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for between in [None, Some(between())] {
            let road = |points: &[[f32; 2]], heights: &[f32], fixed| {
                wide_road(8.0, between.clone(), points, heights, fixed)
            };
            for heights in [[wrong, 2.0], [1.0, wrong]] {
                refused(road(&points, &heights, true));
                // Clients pass over these.
                accepted(with_item(road(&points, &heights, false)));
            }
            for place in 0..4 {
                let mut points = points;
                points.as_flattened_mut()[place] = wrong;
                refused(road(&points, &[1.0, 2.0], true));
                refused(wide_river(8.0, between.clone(), &points));
            }
            refused(wide_road(wrong, between.clone(), &points, &[], false));
            refused(wide_river(wrong, between.clone(), &points));
        }

        // How deep a river and its water are, and how wide that is.
        for place in [5, 8, 9] {
            let mut fields = [0.0; 11];
            fields[place] = wrong;
            let fields = [
                &2_i32.to_le_bytes()[..],
                &floats(points.as_flattened()),
                &floats(&fields),
                &[0; 1 + 4],
            ];
            let fields = data(b"DATA", &[], &fields.concat());
            refused(item(b"ARIV", b"0006", form(b"DATA", vec![fields])));
        }

        // Still water: x, z and height of two points, its width, and that of its ends.
        for place in [0, 1, 2, 5, 6, 9] {
            let mut fields = [0.0; 13];
            fields[place] = wrong;
            let fields = [&2_i32.to_le_bytes()[..], &floats(&fields), &[0; 1 + 4]];
            let fields = data(b"DATA", &[], &fields.concat());
            refused(item(b"ARIB", b"0005", form(b"DATA", vec![fields])));
        }
    }
}

#[test]
fn names_in_a_terrain_fit_where_clients_put_them() {
    let shaders = |version, name: usize| {
        let mut family = [&vec![b'x'; name][..], b"\0"].concat();
        if version == b"0006" {
            family.push(0);
        }
        family.extend([0; 3 + 8 + 4]);
        let family = data(b"SFAM", &[1], &family);
        let mut groups = full_generator();
        groups[0] = form(b"SGRP", vec![form(version, vec![family])]);
        with_generator(groups)
    };
    for (version, longest) in [(b"0004", 99), (b"0006", 999)] {
        let mut files = fixture::village_files();
        let path = "terrain/test_village.trn";
        files.insert(path.into(), shaders(version, longest));
        check_installed_world(&files, "test_village").unwrap();
        let error = refused_terrain(shaders(version, longest + 1));
        assert!(error.contains("too long for clients"), "{error}");
    }
    let mut long = layer(vec![]);
    content_of(&mut content_of(&mut long)[0])[0] = header(&"x".repeat(100));
    refused_terrain(with_generator(vec![form(b"LYRS", vec![long])]));
}

/// Clients compare the names in a column type byte by byte.
#[test]
fn letters_of_an_old_alphabet_in_a_column_type_are_not_all_the_same() {
    let mut kinds: Vec<Vec<u8>> = "sissffsffsiiffssssssssssf"
        .bytes()
        .map(|kind| vec![kind])
        .collect();
    let row: Vec<u8> = kinds
        .iter()
        .flat_map(|kind| vec![0; if kind == b"s" { 1 } else { 4 }])
        .collect();
    for (kind, known) in [
        (&b"e(\xE9=1)[\xE8]"[..], false),
        (b"e(\xE9=1)[\xE9]", true),
        (b"e(\xE9=1)[\xEF\xBF\xBD]", false),
        (b"v(\xE9=1)[\xE8]", false),
        (b"v(\xE9=1)[\xE9]", true),
    ] {
        kinds[1] = kind.to_vec();
        let table = fixture::table(&kinds, 1, &row);
        assert_eq!(check_environment(&table).is_ok(), known, "{kind:?}");
        let path = "datatables/environment/test_village.iff";
        let village = built(|_, files| drop(files.insert(path.into(), table)));
        assert_eq!(village.is_ok(), known, "{kind:?}");
    }
}

#[test]
fn a_column_has_a_type_that_clients_know() {
    let first = "sissffsffsiiffssssssssssf".chars().map(String::from);
    let first: Vec<String> = first.collect();
    let row: Vec<u8> = first
        .iter()
        .flat_map(|kind| vec![0; if kind == "s" { 1 } else { 4 }])
        .collect();
    let with = |kind: &str| {
        let kinds: Vec<&str> = first.iter().map(String::as_str).chain([kind]).collect();
        check_environment(&fixture::table(&kinds, 1, &[&row[..], &[0; 4]].concat()))
    };
    for known in [
        "i",
        "I[5]",
        "b[1]",
        "h",
        "e(a=0,b=-7)[b]",
        "e(a=1,b=99)[a]",
        "v(a=1,b=32)[NONE]",
        "v(a=1,b=32)[b]",
        "v(a=0x20,b= 010)[a]",
        "v()[NONE]",
    ] {
        assert_eq!(with(known), Ok(()), "{known}");
    }
    for unknown in [
        "",
        "c",
        "x",
        "e(a=1)[b]",
        "e(a=1)",
        "e(a=1, b=2)[b]",
        "v(a=33)[NONE]",
        "v(a=0)[NONE]",
        "v(a=-1)[NONE]",
        "v(a=)[NONE]",
        "v(a=b)[NONE]",
        "v(a=4294967297)[NONE]",
        "v(a=1,b=33)[a]",
        "v(a=0x21)[a]",
        "v(a=1)[b]",
        "v(a=1)",
    ] {
        let error = with(unknown).unwrap_err();
        assert!(error.contains("its column 26 has the type"), "{error}");
    }
}

#[test]
fn a_pack_that_says_nothing_about_terrains_is_not_the_pack_of_a_world() {
    for pack in [
        ASSETS_CLASSIC_BASE_V1,
        "sg.shared.assets.world.test_village.v1",
    ] {
        let problems = broken(|scene, _| scene.world.pack = Some(pack.into()));
        let expected = format!("world: `{pack}` does not say which terrain a client has");
        assert!(problems.contains(&expected), "{problems}");
        assert!(problems.contains("leave out `pack`"), "{problems}");
    }
}

#[test]
fn everything_in_a_building_is_on_the_map_as_well() {
    let interiors = |change: fn(&mut SceneDescription)| {
        built(|scene, _| {
            scene.ground = None;
            scene.buildings.remove(0);
            scene.objects.remove(0);
            scene.spawns.remove(0);
            change(scene);
        })
    };
    interiors(|_| ()).unwrap();
    let problems = interiors(|scene| scene.buildings[0].at = part(json!([1500, 5, 0])));
    let problems = problems.expect_err("the map ends at 1024").to_string();
    let edges = "the map, from -1024, -1024 to 1024, 1024";
    for expected in [
        format!("building `hall`: it reaches beyond {edges}"),
        format!("spawn `hall`: it is at 1503.0, -0.0, beyond {edges}"),
        format!("object `speeder`: it is at 1509.0, -2.0, beyond {edges}"),
    ] {
        assert!(
            problems.contains(&expected),
            "{expected} is not in {problems}"
        );
    }
    // Its place is on the map, but the rooms behind its door are not.
    let problems = interiors(|scene| scene.buildings[0].at = part(json!([1020, 5, 0])));
    let problems = problems.unwrap_err().to_string();
    assert!(problems.contains("building `hall`: it reaches beyond"));
}

#[test]
fn includes_that_say_impossible_numbers_are_refused() {
    let include = |file: &str, content: Vec<u8>| {
        let building = file.ends_with(".ilf").then_some("hall");
        broken(|scene, files| {
            files.insert(file.into(), content);
            scene.includes = part(json!([{ "file": file, "building": building }]));
        })
    };
    let snapshot = |count: i32, names: &[u8]| {
        let names = [&count.to_le_bytes(), names].concat();
        let content = vec![
            IffNode::form(*b"NODS", vec![]),
            IffNode::chunk(*b"OTNL", names),
        ];
        IffNode::form(*b"WSNP", vec![IffNode::form(*b"0001", content)]).encode()
    };
    for (count, names, message) in [
        (-1, &b""[..], "it names -1 templates"),
        (i32::MIN, b"", "it names -2147483648 templates"),
        (100_001, b"", "it names 100001 templates"),
        (2, b"object/a.iff\0", "it ends within a text"),
        (1, b"object/a.iff", "it ends within a text"),
    ] {
        let problems = include("snapshot/town.ws", snapshot(count, names));
        assert!(problems.contains(message), "{problems}");
    }
    let seat = (STALL, "room3", [1.0, 0.3, 15.0], 1.0);
    let problems = include(
        "interiorlayout/hall.ilf",
        fixture::interior(&vec![seat; 100_001]),
    );
    assert!(
        problems.contains("the layout has 100001 objects, and at most 100000 are possible"),
        "{problems}"
    );
}

#[test]
fn closed_interiors_have_the_limits_of_their_scene() {
    let slow = built(|scene, _| {
        scene.ground = None;
        scene.objects.clear();
        scene.buildings[0].at = part(json!([0, 0, 10]));
        scene.spawns.remove(0);
        scene.movement.run_speed = 1.0;
    });
    let scene = slow.unwrap().scene.collision;
    assert_eq!(scene.outside, Outside::Closed);
    let from = MoveState {
        cell_id: 3,
        position: Vec3::new(0.0, 0.3, 1.0),
        yaw: 0.0,
    };
    let go = |z: f32| {
        let intent = MoveIntent {
            cell_id: Some(3),
            position: Vec3::new(0.0, 0.3, z),
            yaw: 0.0,
        };
        scene.validate_move(&from, &intent, 1.0)
    };
    assert!(matches!(
        go(4.0),
        MoveVerdict::Rejected {
            reason: RejectReason::SpeedExceeded,
            ..
        }
    ));
    assert!(matches!(go(2.0), MoveVerdict::Accepted { .. }));
}

#[test]
fn a_world_that_clients_have_installed_is_required_in_exactly_this_version() {
    let installed = built(|scene, files| {
        scene.world.pack = None;
        let terrain = fixture::terrain(14, 2048.0, None, true);
        files.insert("terrain/test_village.trn".into(), terrain);
    });
    let installed = installed.unwrap();
    assert!(installed.warnings[0]
        .message
        .contains("Prefer a terrain without them"));
    let world = installed.scene.world.as_ref().unwrap();
    assert_eq!(
        world.asset_pack_id,
        "sg.shared.assets.world.test_village.v1"
    );
    let pack = installed
        .asset_packs
        .iter()
        .find(|p| p.id.as_str() == world.asset_pack_id);
    let hash = terrain_hash(&fixture::terrain(14, 2048.0, None, true));
    assert_eq!(pack.unwrap().catalog_hash.as_ref(), Some(&hash));
    assert_eq!(hash, format!("sha256:{}", world.terrain_sha256));

    // A client can claim it under the same fingerprint, unless loading it would crash.
    let mut files = fixture::village_files();
    let terrain = files["terrain/test_village.trn"].clone();
    let claimed = check_installed_world(&files, "test_village");
    assert_eq!(claimed, Ok(terrain_hash(&terrain)));
    let table = "datatables/environment/test_village.iff";
    files.insert(table.into(), fixture::environment(17));
    let error = check_installed_world(&files, "test_village").unwrap_err();
    assert!(error.contains("17 columns"), "{error}");
    files.remove(table);
    assert!(check_installed_world(&files, "test_village").is_err());
    assert!(check_installed_world(&files, "elsewhere").is_err());
}

#[test]
fn every_problem_of_a_scene_is_named_at_once() {
    let problems = broken(|scene, files| {
        scene.world.time = "25:00".into();
        scene.buildings[0].id = "hall".into();
        scene.buildings[1].template = "object/tangible/shared_x.iff".into();
        files.remove("appearance/hut.pob");
        scene.objects[0].solid = part(json!({ "height": 2 }));
        scene.objects[0].pack = Some("melons".into());
        scene.spawns.clear();
        scene.movement.run_speed = 0.0;
    });
    for expected in [
        "`time` is a time of day",
        "building `hall`: another building has the same `id`",
        "`object/tangible/shared_x.iff` is not a shared template",
        "its layout `appearance/hut.pob` is not among the files",
        "object `stall`: something solid has a `height` and either",
        "object `stall`: `melons` is not an asset pack",
        "`run_speed` is between 0 and 30, not 0",
    ] {
        assert!(
            problems.contains(expected),
            "{expected:?} is not in {problems}"
        );
    }
}

#[test]
fn things_that_nobody_could_reach_or_see_are_refused() {
    for (change, message) in [
        (
            json!({ "object": { "building": "barn", "cell": 1 } }),
            "there is no building `barn`",
        ),
        (
            json!({ "object": { "building": "hut", "cell": "room9" } }),
            "the building `hut` has no cell `room9`. It has 2: room1, room2",
        ),
        (
            json!({ "object": { "building": "hut" } }),
            "something inside needs both its `building` and its `cell`",
        ),
        (
            json!({ "object": { "at": [500, 0] } }),
            "it is beyond the edge of the scene",
        ),
        (
            json!({ "object": { "template": "object/building/x/shared_y.iff" } }),
            "objects have templates from",
        ),
        (
            json!({ "spawn": { "at": [0, 12] } }),
            "it is within the walls of the building",
        ),
        (
            json!({ "spawn": { "at": [12, -6] } }),
            "it is inside of something solid",
        ),
        (
            json!({ "spawn": { "at": [0, 30], "building": "hut", "cell": 1 } }),
            "the cell has no floor there",
        ),
        (
            json!({ "building": { "at": [0, 15, 10] } }),
            "its entrance is 10.3 m above the ground",
        ),
    ] {
        let problems = broken(|scene, _| {
            let merge = |kind: &str, base: Value| -> Value {
                let mut base = base;
                if let Some(Value::Object(changes)) = change.get(kind) {
                    base.as_object_mut().unwrap().extend(changes.clone());
                }
                base
            };
            let object = json!({ "template": STALL, "at": [5, 5] });
            scene.objects.push(part(merge("object", object)));
            scene.spawns[0] = part(merge("spawn", json!({ "at": [0, 0] })));
            let hut = json!({ "id": "hut", "template": HUT, "at": [0, 10] });
            scene.buildings[0] = part(merge("building", hut));
        });
        assert!(
            problems.contains(message),
            "{message:?} is not in {problems}"
        );
    }
}

#[test]
fn a_building_without_a_way_in_can_only_be_entered_by_script() {
    let sealed = built(|_, files| {
        // As a layout whose floors leave the front door out.
        let house = house_iff_fixture(2);
        let pob = house.pob_bytes;
        // The front door of the first room becomes impassable: disabled, passable, portal 0.
        let door = [0u8, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0];
        let at = pob
            .windows(door.len())
            .position(|bytes| bytes == door)
            .unwrap();
        let mut sealed = pob.clone();
        sealed[at + 1] = 0;
        files.insert("appearance/hut.pob".into(), sealed);
    });
    let warnings = sealed.unwrap().warnings;
    assert!(
        warnings[0].message.contains("no door to the outside"),
        "{warnings:?}"
    );
}

#[test]
fn snapshots_and_interior_layouts_of_the_game_can_be_included() {
    let village = built(|scene, files| {
        let within = |id, at| SnapshotNode {
            id,
            template: SPEEDER,
            cell: 0,
            at,
            yaw: 0.0,
            contents: vec![],
        };
        let cell = SnapshotNode {
            id: 11,
            template: "object/cell/shared_cell.iff",
            cell: 2,
            at: [0.0; 3],
            yaw: 0.0,
            contents: vec![within(12, [1.0, 0.3, 8.0])],
        };
        let hut = SnapshotNode {
            id: 10,
            template: HUT,
            cell: 0,
            at: [-30.0, 5.0, 0.0],
            yaw: 0.5,
            contents: vec![cell],
        };
        let far = SnapshotNode {
            template: HALL,
            contents: vec![],
            ..within(13, [900.0, 5.0, 900.0])
        };
        let nodes = [hut, within(14, [-20.0, 5.0, 5.0]), far];
        files.insert("snapshot/old_town.ws".into(), fixture::snapshot(&nodes));
        let seats = [(STALL, "room3", [1.0, 0.3, 15.0], 1.0)];
        let file = "interiorlayout/hall.ilf";
        files.insert(file.into(), fixture::interior(&seats));
        scene.includes = part(json!([
            { "file": "snapshot/old_town.ws", "area": [-90, -90, 90, 90] },
            { "file": file, "building": "hall" },
        ]));
    });
    let scene = village.unwrap().scene;
    let hut = &scene.buildings[2];
    let place = hut.transform.unwrap();
    assert_eq!(
        (hut.building_id.as_str(), hut.first_cell),
        ("building_10", 6)
    );
    assert!((place.yaw - 0.5).abs() < 1e-5);
    let objects = scene.objects[2..].iter();
    let objects = objects.map(|object| {
        let place = object.entity.transform.unwrap();
        (object.entity.template_path.as_str(), place.cell_id, place.x)
    });
    let expected = [(SPEEDER, 7, 1.0), (SPEEDER, 0, -20.0), (STALL, 5, 1.0)];
    assert_eq!(objects.collect::<Vec<_>>(), expected);
    let yaw = scene.objects[4].entity.transform.unwrap().yaw;
    assert!((yaw - 1.0).abs() < 1e-5, "{yaw}");
}

#[test]
fn a_scene_has_limits() {
    let problems = broken(|scene, _| {
        let hut = scene.buildings[0].clone();
        scene.buildings.extend((0..20).map(|n| {
            let mut hut = hut.clone();
            hut.id = format!("hut{n}");
            hut
        }));
        let stall = scene.objects[0].clone();
        scene.objects = vec![stall; 501];
    });
    assert!(problems.contains("it has 22 buildings, and at most 20 are possible"));
    assert!(problems.contains("it has 501 objects, and at most 500 are possible"));
}

fn sector(
    change: impl FnOnce(&mut SceneDescription, &mut Files),
) -> Result<BuiltScene, BrokenScene> {
    let (mut description, mut files) = (fixture::sector(), fixture::sector_files());
    change(&mut description, &mut files);
    build(&description, &files)
}

#[track_caller]
fn broken_sector(change: impl FnOnce(&mut SceneDescription, &mut Files)) -> String {
    sector(change).expect_err("it is broken").to_string()
}

#[test]
fn a_sector_is_flown_through_and_needs_neither_ground_nor_a_sky_table() {
    let sector = sector(|_, _| ()).unwrap();
    assert_eq!(sector.warnings, []);
    let requires: Vec<&str> = sector.requires.iter().map(|id| id.as_str()).collect();
    assert_eq!(
        requires,
        [SYS_FLIGHT_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1]
    );
    let scene = &sector.scene;
    let Outside::Space(space) = &scene.collision.outside else {
        panic!("{:?}", scene.collision.outside);
    };
    let Bounds::Sphere { center, radius } = space.bounds else {
        panic!("{:?}", space.bounds);
    };
    assert_eq!((center, radius), (Vec3::new(0.0, 0.0, 0.0), 3000.0));
    assert_eq!(scene.collision.metadata.max_run_speed, 200.0);
    let [_, asteroid, beacon] = &scene.objects[..] else {
        panic!("{:?}", scene.objects);
    };
    assert_eq!(asteroid.entity.transform.unwrap().z, 500.0);
    let turned = beacon.entity.orientation.unwrap();
    assert!((turned.yaw() - beacon.entity.transform.unwrap().yaw).abs() < 1e-5);
    assert!((turned.ahead().y + 0.5).abs() < 1e-5, "30 degrees down");
    // Pilots start in mid-space.
    assert_eq!(scene.collision.spawns[1].pos, Vec3::new(-300.0, 100.0, 0.0));
}

#[test]
fn space_and_ground_do_not_mix() {
    let on_foot = broken_sector(|scene, _| {
        scene.flight = None;
        scene.objects.clear();
        scene.open = part(json!({ "area": [-60, -60, 60, 60], "low": 0, "high": 50 }));
    });
    assert!(on_foot.contains("Describe the `flight`"), "{on_foot}");
    let over_land = broken(|scene, _| {
        scene.ground = None;
        scene.flight = part(json!({ "speed": 50, "radius": 100 }));
    });
    assert!(over_land.contains("starts with `space_`"), "{over_land}");
    assert!(over_land.contains("no buildings"), "{over_land}");
    let both = broken_sector(|scene, _| {
        scene.ground = part(json!({ "flat": 0, "area": [-10, -10, 10, 10] }));
    });
    assert!(both.contains("neither `ground`"), "{both}");
    let land = fixture::terrain(14, 2048.0, None, false);
    let wrong = broken_sector(|_, files| {
        files.insert("terrain/space_test_sector.trn".into(), land.clone());
    });
    assert!(wrong.contains("it has ground"), "{wrong}");
    let tilted = broken(|scene, _| scene.objects[0].roll = 10.0);
    assert!(tilted.contains("`pitch` or `roll`"), "{tilted}");
    let ball = broken(|scene, _| {
        scene.objects[0].solid = part(json!({ "sphere": 3 }));
    });
    assert!(ball.contains("`sphere`"), "{ball}");
}

#[test]
fn space_ends_where_clients_can_still_tell_a_place() {
    for flight in [
        json!({ "speed": 100 }),
        json!({ "speed": 100, "radius": 0 }),
        json!({ "speed": 100, "radius": 8001 }),
        json!({ "speed": 100, "radius": 1000, "center": [7500, 0, 0] }),
        json!({ "speed": 100, "radius": 100, "low": -10 }),
        json!({ "speed": 100, "area": [-10, -10, 10, 10], "low": 10, "high": -10 }),
        json!({ "speed": 100, "area": [-10, -10, 10, 10] }),
        json!({ "speed": 0, "radius": 100 }),
        json!({ "speed": 1001, "radius": 100 }),
        json!({ "speed": 100, "radius": 100, "clearance": -1 }),
    ] {
        let problems = broken_sector(|scene, _| {
            scene.objects.clear();
            scene.spawns.truncate(1);
            scene.flight = part(flight.clone());
        });
        assert!(problems.contains("flight"), "{flight}: {problems}");
    }
    let boxed = sector(|scene, _| {
        scene.flight = part(json!({
            "speed": 100, "area": [-2000, -2000, 2000, 2000], "low": -500, "high": 500,
        }));
    });
    let boxed = boxed.unwrap().scene.collision;
    assert!(matches!(boxed.outside, Outside::Space(space)
        if matches!(space.bounds, Bounds::Box(_)) && space.clearance == 10.0));
    let inside = broken_sector(|scene, _| scene.spawns[0].at = part(json!([0, 0, 445])));
    assert!(inside.contains("spawn `default`"), "{inside}");
}

#[test]
fn damaged_space_is_found_before_a_client_loads_it() {
    let installed = |file: Vec<u8>| {
        let files = Files::from([("terrain/space_x.trn".to_owned(), file)]);
        check_installed_world(&files, "space_x")
    };
    let good = fixture::space_terrain(8192.0);
    assert_eq!(installed(good.clone()), Ok(terrain_hash(&good)));
    let IffNode::Form { children, .. } = IffNode::parse(&good).unwrap() else {
        unreachable!();
    };
    let IffNode::Form {
        children: parts, ..
    } = &children[0]
    else {
        unreachable!();
    };
    let with = |version: &[u8; 4], extra: IffNode| {
        let parts = parts.iter().cloned().chain([extra]).collect();
        let version = IffNode::form(*version, parts);
        installed(IffNode::form(*b"STAT", vec![version]).encode())
    };
    let piece = |name: &[u8; 4], data: &[u8]| {
        IffNode::form(*name, vec![IffNode::chunk(*b"0000", data.to_vec())])
    };
    assert!(with(b"0000", piece(b"SKYB", b"\x01sky\0")).is_ok());
    assert!(with(b"0000", piece(b"????", b"")).is_ok());
    // The text does not end.
    assert!(with(b"0000", piece(b"SKYB", b"\x01sky")).is_err());
    assert!(with(b"0000", piece(b"STAR", b"ramp\0\x01")).is_err());
    assert!(with(b"0000", IffNode::form(*b"DUST", vec![])).is_err());
    assert!(with(b"0001", piece(b"SKYB", b"\x01sky\0")).is_err());
}
