//! A made-up scene with all its client files, for tests and trials.

use std::collections::BTreeMap;

use sg_collision::house_iff_fixture;
use sg_collision::iff::IffNode;

use super::{SceneDescription, ENVIRONMENT_COLUMNS};

/// The shared template of a house with two rooms.
pub const HUT: &str = "object/building/test/shared_hut.iff";
/// The shared template of a house with three rooms, based on another template.
pub const HALL: &str = "object/building/test/shared_hall.iff";
pub const STALL: &str = "object/tangible/test/shared_stall.iff";
pub const SPEEDER: &str = "object/static/test/shared_speeder.iff";
/// The asset pack of all of it.
pub const PACK: &str = "sg.shared.assets.test_village.v1";

type Files = BTreeMap<String, Vec<u8>>;

fn text(value: impl AsRef<[u8]>) -> Vec<u8> {
    [value.as_ref(), &[0]].concat()
}

fn numbers(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn file(kind: &[u8; 4], version: &[u8; 4], content: Vec<IffNode>) -> Vec<u8> {
    IffNode::form(*kind, vec![IffNode::form(*version, content)]).encode()
}

/// A terrain file for a square map, as complete as clients need it. It has no layers, so its ground
/// is level.
pub fn terrain(version: u32, map_width: f32, water: Option<f32>, flora: bool) -> Vec<u8> {
    const CHUNK_WIDTH: f32 = 8.0;
    let whole = |numbers: &[i32]| -> Vec<u8> {
        let bytes = numbers.iter().flat_map(|number| number.to_le_bytes());
        bytes.collect()
    };
    let group = |name: &[u8; 4], version: &[u8; 4], families: Vec<IffNode>| {
        IffNode::form(*name, vec![IffNode::form(*version, families)])
    };

    let mut data = text("terrain/test.trn");
    data.extend(numbers(&[map_width, CHUNK_WIDTH]));
    data.extend(whole(&[4, i32::from(water.is_some())]));
    data.extend(numbers(&[water.unwrap_or_default(), 2.0]));
    data.extend(text(""));
    data.extend(numbers(&[3600.0]));
    if version <= 13 {
        data.extend(text(""));
        for _ in 0..4 {
            data.extend(text(""));
            data.extend(numbers(&[1.0]));
        }
        data.extend(whole(&[0]));
        data.extend(text(""));
    }
    // Four kinds of plants: distances, tiles and a seed.
    for seed in 0..4 {
        data.extend(numbers(&[0.0, 64.0, 16.0, 2.0]));
        data.extend(whole(&[seed]));
    }
    if version >= 15 {
        data.push(1);
    }

    // The number of a family of plants, its name, colour, density, whether it floats, and one plant
    // with its weight, sway, alignment and scale.
    let family = [
        whole(&[1]),
        text("trees"),
        vec![0, 255, 0],
        numbers(&[1.0]),
        whole(&[0, 1]),
        text("appearance/tree.apt"),
        numbers(&[1.0]),
        whole(&[0]),
        numbers(&[0.0, 0.0]),
        whole(&[0, 0]),
        numbers(&[1.0, 1.0]),
    ];
    let family = flora.then(|| IffNode::chunk(*b"FFAM", family.concat()));
    let layers = vec![
        group(b"SGRP", b"0006", vec![]),
        group(b"FGRP", b"0008", family.into_iter().collect()),
        group(b"RGRP", b"0003", vec![]),
        group(b"EGRP", b"0002", vec![]),
        group(b"MGRP", b"0000", vec![]),
        IffNode::form(*b"LYRS", vec![]),
    ];

    // A bit for each chunk that is under water, and for each that is steep.
    let chunks = (map_width / CHUNK_WIDTH) as i32;
    let map = vec![0; (chunks / 8 * chunks) as usize];
    let size = [
        numbers(&[map_width, CHUNK_WIDTH]),
        whole(&[chunks / 8, chunks]),
    ];
    let baked = vec![
        IffNode::chunk(*b"DATA", size.concat()),
        IffNode::chunk(*b"WMAP", map.clone()),
        IffNode::chunk(*b"SMAP", map),
    ];

    let mut content = vec![
        IffNode::chunk(*b"DATA", data),
        group(b"TGEN", b"0000", layers),
        IffNode::form(*b"0001", baked),
    ];
    if version >= 15 {
        let packed = |[width, height, bits]: [i32; 3], bytes: &[u8]| {
            let chunks = vec![
                IffNode::chunk(*b"CNTL", whole(&[width, height, bits, 0])),
                IffNode::chunk(*b"DATA", bytes.into()),
            ];
            group(b"PIMP", b"0000", chunks)
        };
        content.push(packed([3, 3, 1], &[0; 2]));
        let resolution = IffNode::chunk(*b"CNTL", numbers(&[1.0]));
        let resolution = IffNode::form(*b"0000", vec![resolution]);
        content.push(IffNode::form(
            *b"PFPM",
            vec![packed([0, 0, 0], &[0]), resolution],
        ));
    }
    let version = format!("{version:04}").into_bytes();
    let version = version.try_into().expect("four digits");
    file(b"PTAT", &version, content)
}

/// An environment table with this many of the columns that clients read, and one empty row.
pub fn environment(columns: usize) -> Vec<u8> {
    let kinds = "sissffsffsiiffssssssssssf".chars();
    let kinds: Vec<String> = kinds.take(columns).map(String::from).collect();
    let mut row = Vec::new();
    for kind in &kinds {
        row.extend(if kind == "s" { vec![0] } else { vec![0; 4] });
    }
    let kinds: Vec<&str> = kinds.iter().map(String::as_str).collect();
    table(&kinds, 1, &row)
}

/// A table with a column for each of these types, that says to have this many rows.
pub fn table(kinds: &[impl AsRef<[u8]>], rows: i32, cells: &[u8]) -> Vec<u8> {
    let mut names = (kinds.len() as i32).to_le_bytes().to_vec();
    names.extend((0..kinds.len()).flat_map(|column| text(format!("column{column}"))));
    let types = kinds.iter().flat_map(|kind| text(kind));
    let chunks = vec![
        IffNode::chunk(*b"COLS", names),
        IffNode::chunk(*b"TYPE", types.collect()),
        IffNode::chunk(*b"ROWS", [&rows.to_le_bytes(), cells].concat()),
    ];
    file(b"DTII", b"0001", chunks)
}

/// A shared object template with a layout or based on another one.
pub fn template(layout: Option<&str>, base: Option<&str>) -> Vec<u8> {
    let mut content = Vec::new();
    if let Some(base) = base {
        content.push(IffNode::form(
            *b"DERV",
            vec![IffNode::chunk(*b"XXXX", text(base))],
        ));
    }
    if let Some(layout) = layout {
        let value = [text("portalLayoutFilename"), vec![1], text(layout)].concat();
        let parameters = vec![
            IffNode::chunk(*b"PCNT", 1i32.to_le_bytes().to_vec()),
            IffNode::chunk(*b"XXXX", value),
        ];
        content.push(IffNode::form(*b"0009", parameters));
    }
    IffNode::form(*b"SBOT", content).encode()
}

/// Something in a [`snapshot`], with what is in it.
pub struct SnapshotNode<'a> {
    pub id: i32,
    pub template: &'a str,
    /// For a cell.
    pub cell: i32,
    pub at: [f32; 3],
    /// In radians.
    pub yaw: f32,
    pub contents: Vec<SnapshotNode<'a>>,
}

/// A world snapshot file.
pub fn snapshot(nodes: &[SnapshotNode]) -> Vec<u8> {
    fn collect<'a>(nodes: &[SnapshotNode<'a>], templates: &mut Vec<&'a str>) {
        for node in nodes {
            if !templates.contains(&node.template) {
                templates.push(node.template);
            }
            collect(&node.contents, templates);
        }
    }
    fn encode(node: &SnapshotNode, within: i32, templates: &[&str]) -> IffNode {
        let template = templates.iter().position(|known| *known == node.template);
        let head = [
            node.id,
            within,
            template.unwrap_or_default() as i32,
            node.cell,
        ];
        let mut data: Vec<u8> = head.iter().flat_map(|n| n.to_le_bytes()).collect();
        let (sin, cos) = (node.yaw / 2.0).sin_cos();
        data.extend(numbers(&[cos, 0.0, sin, 0.0]));
        data.extend(numbers(&node.at));
        data.extend(numbers(&[64.0]));
        data.extend(0u32.to_le_bytes());
        let mut content = vec![IffNode::chunk(*b"DATA", data)];
        let contents = node.contents.iter();
        content.extend(contents.map(|child| encode(child, node.id, templates)));
        IffNode::form(*b"NODE", vec![IffNode::form(*b"0000", content)])
    }
    let mut templates = Vec::new();
    collect(nodes, &mut templates);
    let nodes = nodes.iter().map(|node| encode(node, 0, &templates));
    let mut names = (templates.len() as i32).to_le_bytes().to_vec();
    names.extend(templates.iter().flat_map(|name| text(name)));
    let nodes = IffNode::form(*b"NODS", nodes.collect());
    file(
        b"WSNP",
        b"0001",
        vec![nodes, IffNode::chunk(*b"OTNL", names)],
    )
}

/// An interior layout file, of a template, cell, position and yaw in radians each.
pub fn interior(objects: &[(&str, &str, [f32; 3], f32)]) -> Vec<u8> {
    let nodes = objects.iter().map(|(template, cell, [x, y, z], yaw)| {
        let (sin, cos) = yaw.sin_cos();
        let mut data = [text(template), text(cell)].concat();
        data.extend(numbers(&[
            cos, 0.0, sin, *x, 0.0, 1.0, 0.0, *y, -sin, 0.0, cos, *z,
        ]));
        IffNode::chunk(*b"NODE", data)
    });
    file(b"INLY", b"0000", nodes.collect())
}

/// The client files of [`village`], and of nothing else.
pub fn village_files() -> Files {
    let mut files = Files::new();
    let mut add = |path: &str, file: Vec<u8>| files.insert(path.to_owned(), file);
    add("terrain/test_village.trn", terrain(14, 2048.0, None, false));
    let environment = environment(ENVIRONMENT_COLUMNS);
    add("datatables/environment/test_village.iff", environment);
    add(HUT, template(Some("appearance/hut.pob"), None));
    add(
        HALL,
        template(None, Some("object/building/base/shared_hall_base.iff")),
    );
    let base = template(Some("appearance/hall.pob"), None);
    add("object/building/base/shared_hall_base.iff", base);
    add(STALL, template(None, None));
    add(SPEEDER, template(None, None));
    for (name, rooms) in [("hut", 2), ("hall", 3)] {
        let house = house_iff_fixture(rooms);
        add(&format!("appearance/{name}.pob"), house.pob_bytes);
        // The files of the longer house start with those of the shorter one.
        for (floor, file) in house.flr_files {
            if rooms == 3 {
                add(&format!("appearance/collision/{floor}"), file);
            }
        }
    }
    files
}

/// Two houses and a stall on a field that no galaxy ships.
///
/// The hut stands 10 m north of the spawn and faces it. The hall stands 30 m east of the spawn and
/// faces west. A stall is in the open between them, and a speeder in the second room of the hall.
/// The houses are those of [`house_iff_fixture`], so their cells are 1 and 2, and 3 to 5.
pub fn village() -> SceneDescription {
    let description = serde_json::json!({
        "scene": "test/village",
        "pack": PACK,
        "world": { "terrain": "terrain/test_village.trn", "pack": PACK, "time": "18:30" },
        "ground": { "flat": 5.0, "area": [-100, -100, 100, 100] },
        "building": [
            { "id": "hut", "template": HUT, "at": [0, 10] },
            { "id": "hall", "template": HALL, "at": [30, 5, 0], "yaw": 90 },
        ],
        "object": [
            {
                "id": "stall", "template": STALL, "name": "A stall", "use_label": "Browse",
                "at": [12, -6], "yaw": 180, "solid": { "size": [3, 2], "height": 2.5 },
                "data": { "wares": ["melons"] },
            },
            {
                "id": "speeder", "template": SPEEDER, "at": [2, 9],
                "building": "hall", "cell": "room2",
            },
        ],
        "spawn": [
            { "at": [0, 0] },
            { "name": "hall", "at": [0, 3], "building": "hall", "cell": 1 },
        ],
    });
    serde_json::from_value(description).expect("the description is complete")
}

/// Space for a world whose name starts with `space_`, without anything to see in it.
pub fn space_terrain(map_width: f32) -> Vec<u8> {
    let part =
        |name: &[u8; 4], data: Vec<u8>| IffNode::form(*name, vec![IffNode::chunk(*b"0000", data)]);
    file(
        b"STAT",
        b"0000",
        vec![
            part(b"INFO", numbers(&[map_width])),
            part(b"CLEA", numbers(&[0.0; 3])),
            part(b"AMBI", numbers(&[1.0, 0.2, 0.2, 0.3])),
        ],
    )
}

pub const XWING: &str = "object/ship/player/shared_player_xwing.iff";
pub const ASTEROID: &str = "object/static/space/asteroid/shared_asteroid_test.iff";
pub const STATION: &str = "object/ship/shared_spacestation_test.iff";
pub const BEACON: &str = "object/tangible/space/shared_beacon_test.iff";

pub fn sector_files() -> Files {
    let mut files = Files::new();
    files.insert(
        "terrain/space_test_sector.trn".into(),
        space_terrain(16_384.0),
    );
    for name in [XWING, ASTEROID, STATION, BEACON] {
        files.insert(name.into(), template(None, None));
    }
    files
}

/// Space within 3 km around a station that no galaxy ships, where ships fly at up to 200 m/s.
///
/// The station is 400 m long along z, 1 km east of the middle. An asteroid 100 m across is 500 m
/// north of the middle, and a tilted beacon 300 m above it. Pilots arrive in the middle, or at `red`
/// and `blue`, which are 600 m apart and face each other.
pub fn sector() -> SceneDescription {
    let description = serde_json::json!({
        "scene": "test/sector",
        "pack": PACK,
        "world": { "terrain": "terrain/space_test_sector.trn", "pack": PACK },
        "flight": { "speed": 200, "radius": 3000, "clearance": 10 },
        "object": [
            {
                "id": "station", "template": STATION, "name": "Waypoint Station",
                "at": [1000, -50, 0], "solid": { "size": [100, 400], "height": 100 },
            },
            {
                "id": "asteroid", "template": ASTEROID, "at": [0, 0, 500],
                "solid": { "sphere": 50 },
            },
            {
                "id": "beacon", "template": BEACON, "name": "Beacon", "at": [0, 300, 0],
                "yaw": 90, "pitch": 30, "roll": 45,
            },
        ],
        "spawn": [
            { "at": [0, 0, 0] },
            { "name": "red", "at": [-300, 100, 0], "yaw": 90 },
            { "name": "blue", "at": [300, 100, 0], "yaw": -90 },
        ],
    });
    serde_json::from_value(description).expect("the description is complete")
}
