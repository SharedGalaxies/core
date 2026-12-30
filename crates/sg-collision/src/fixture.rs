use std::collections::BTreeMap;

use crate::iff::IffNode;
use crate::{compile_pob_flr, CollisionWorld, CompileOptions, SceneMetadata, SpawnPoint, Vec3};

/// Raw IFF `.pob` and `.flr` buffers representing a deterministic interior scene fixture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IffFixture {
    pub pob_bytes: Vec<u8>,
    pub flr_files: BTreeMap<String, Vec<u8>>,
}

/// Builds a deterministic synthetic two-cell classic Tatooine cantina IFF fixture.
///
/// Layout (building-local meters, Y-up):
/// - Cell 0 (`r0`): exterior shell with no floor mesh (matches standard SWG `.pob` layout).
/// - Cell 1 (`foyer`, `foyer.flr`): `X in [-4, 4]`, `Z in [-6, 0]`, flat `Y = 0`.
///   - North doorway portal (`portal_id = 0`) at `Z = 0`, `X in [-1.5, 1.5]`, height `Y in [0, 3]`.
/// - Cell 2 (`cantina`, `cantina.flr`): `X in [-10, 10]`, `Z in [0, 16]`.
///   - Central bar counter obstacle omitted from floor mesh: `X in [-3, 3]`, `Z in [5, 9]`.
///   - East pillar obstacle omitted from floor mesh: `X in [5.5, 7.5]`, `Z in [10.5, 12.5]`.
///   - North entertainment stage ramp: `Z in [13, 14]` rises linearly from `Y = 0.0` to `Y = 0.5`.
///   - North entertainment stage deck: `Z in [14, 16]` flat at `Y = 0.5`.
pub fn classic_cantina_iff_fixture() -> IffFixture {
    let pob_bytes = build_cantina_pob();
    let mut flr_files = BTreeMap::new();
    flr_files.insert("foyer.flr".to_string(), build_foyer_flr());
    flr_files.insert("cantina.flr".to_string(), build_cantina_flr());
    IffFixture {
        pob_bytes,
        flr_files,
    }
}

/// Compiles the built-in classic Tatooine cantina IFF fixture into a ready-to-use `CollisionWorld`.
pub fn classic_cantina_collision() -> CollisionWorld {
    let fixture = classic_cantina_iff_fixture();
    let options = CompileOptions {
        metadata: SceneMetadata {
            scene_id: "classic/tatooine_cantina_s01".to_string(),
            max_walk_speed: 2.5,
            max_run_speed: 6.0,
            step_height: SceneMetadata::STEP_HEIGHT,
        },
        spawns: vec![
            SpawnPoint {
                name: "default".to_string(),
                cell_id: 1,
                pos: Vec3::new(0.0, 0.0, -3.0),
                yaw: 0.0,
            },
            SpawnPoint {
                name: "foyer_entry".to_string(),
                cell_id: 1,
                pos: Vec3::new(0.0, 0.0, -4.5),
                yaw: 0.0,
            },
            SpawnPoint {
                name: "cantina_center".to_string(),
                cell_id: 2,
                pos: Vec3::new(0.0, 0.0, 2.5),
                yaw: 0.0,
            },
        ],
    };

    compile_pob_flr(&fixture.pob_bytes, &fixture.flr_files, options)
        .expect("built-in classic cantina IFF fixture must compile cleanly")
}

/// Builds a synthetic house with a porch, and `rooms` rooms behind each other.
///
/// Layout (relative to the building, in metres, all floors at 0.3):
/// - Porch, cell 0: `X in [-2, 2]`, `Z in [-2, 0]`.
/// - Front door, 2 wide, at `Z = 0`.
/// - Room `n`, cell `n`, named `room1` and so on: `X in [-4, 4]`, `Z in [6(n-1), 6n]`, with a door
///   of the same width to the next room.
///
/// Its files are `house.pob`, `house_porch.flr` and `house_room1.flr` and so on.
pub fn house_iff_fixture(rooms: u32) -> IffFixture {
    const FLOOR: f32 = 0.3;
    let door_z = |portal: u32| 6.0 * portal as f32;
    let doorway =
        move |a: Vec3, b: Vec3, z: f32| a.z == z && b.z == z && a.x.abs() == 1.0 && b.x == -a.x;
    let mut flr_files = BTreeMap::new();
    let porch = build_grid_flr(
        &[-2.0, -1.0, 1.0, 2.0],
        &[-2.0, 0.0],
        |_| FLOOR,
        |_, _| true,
        |a, b| if doorway(a, b, 0.0) { 0 } else { -1 },
    );
    flr_files.insert("house_porch.flr".to_owned(), porch);
    let quads = (0..rooms).map(|portal| {
        let corner = |x: f32, y: f32| Vec3::new(x, FLOOR + y, door_z(portal));
        let quad = [
            corner(-1.0, 0.0),
            corner(1.0, 0.0),
            corner(1.0, 3.0),
            corner(-1.0, 3.0),
        ];
        IffNode::chunk(*b"PRTL", encode_vertex_list(&quad))
    });
    let cell = |name: &str, floor: &str, portals: Vec<(u32, u32)>| {
        let mut data = (portals.len() as i32).to_le_bytes().to_vec();
        data.push(0);
        data.extend(format!("{name}\0\0").bytes());
        data.push(1);
        data.extend(format!("appearance/collision/{floor}\0").bytes());
        let portals = portals.into_iter().map(|(portal, target)| {
            IffNode::chunk(
                *b"PRTL",
                encode_cell_portal(false, true, portal, true, target),
            )
        });
        let content = [IffNode::chunk(*b"DATA", data)].into_iter().chain(portals);
        let content = IffNode::form(*b"0004", content.collect());
        IffNode::form(*b"CELL", vec![content])
    };
    let mut cells = vec![cell("r0", "house_porch.flr", vec![(0, 1)])];
    for room in 1..=rooms {
        let (front, back) = (door_z(room - 1), door_z(room));
        let last = room == rooms;
        // Floor files number the doors of their own cell.
        let floor = build_grid_flr(
            &[-4.0, -1.0, 1.0, 4.0],
            &[front, back],
            |_| FLOOR,
            |_, _| true,
            |a, b| match () {
                () if doorway(a, b, front) => 0,
                () if doorway(a, b, back) && !last => 1,
                () => -1,
            },
        );
        let file = format!("house_room{room}.flr");
        let mut portals = vec![(room - 1, room - 1)];
        if !last {
            portals.push((room, room + 1));
        }
        cells.push(cell(&format!("room{room}"), &file, portals));
        flr_files.insert(file, floor);
    }
    let mut header = rooms.to_le_bytes().to_vec();
    header.extend((rooms + 1).to_le_bytes());
    let content = vec![
        IffNode::chunk(*b"DATA", header),
        IffNode::form(*b"PRTS", quads.collect()),
        IffNode::form(*b"CELS", cells),
    ];
    let pob = IffNode::form(*b"PRTO", vec![IffNode::form(*b"0003", content)]);
    IffFixture {
        pob_bytes: pob.encode(),
        flr_files,
    }
}

fn build_cantina_pob() -> Vec<u8> {
    // Portal 0: doorway quad between foyer (cell 1) and cantina (cell 2) at Z = 0, X in [-1.5, 1.5]
    let portal_0_verts = [
        Vec3::new(-1.5, 0.0, 0.0),
        Vec3::new(1.5, 0.0, 0.0),
        Vec3::new(1.5, 3.0, 0.0),
        Vec3::new(-1.5, 3.0, 0.0),
    ];
    let prtl_0 = IffNode::chunk(*b"PRTL", encode_vertex_list(&portal_0_verts));

    let mut header_data = Vec::with_capacity(8);
    header_data.extend_from_slice(&1u32.to_le_bytes()); // num_portals
    header_data.extend_from_slice(&3u32.to_le_bytes()); // num_cells (r0, foyer, cantina)

    // Cell 0: exterior shell r0 (no floor mesh)
    let cell_r0 = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"NAME", b"r0\0".to_vec()),
                IffNode::chunk(*b"FLOR", b"\0".to_vec()),
            ],
        )],
    );

    // Cell 1: foyer -> portal 0 leads to cell 2 (cantina)
    let cell_foyer = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"NAME", b"foyer\0".to_vec()),
                IffNode::chunk(*b"FLOR", b"foyer.flr\0".to_vec()),
                IffNode::chunk(*b"PRTL", encode_cell_portal(false, true, 0, true, 2)),
            ],
        )],
    );

    // Cell 2: cantina -> portal 0 leads to cell 1 (foyer)
    let cell_cantina = IffNode::form(
        *b"CELL",
        vec![IffNode::form(
            *b"0005",
            vec![
                IffNode::chunk(*b"NAME", b"cantina\0".to_vec()),
                IffNode::chunk(*b"FLOR", b"cantina.flr\0".to_vec()),
                IffNode::chunk(*b"PRTL", encode_cell_portal(false, true, 0, false, 1)),
            ],
        )],
    );

    let root = IffNode::form(
        *b"PRTO",
        vec![IffNode::form(
            *b"0003",
            vec![
                IffNode::chunk(*b"DATA", header_data),
                IffNode::form(*b"PRTS", vec![prtl_0]),
                IffNode::form(*b"CELS", vec![cell_r0, cell_foyer, cell_cantina]),
            ],
        )],
    );

    root.encode()
}

fn build_foyer_flr() -> Vec<u8> {
    let xs = [-4.0f32, -1.5, 1.5, 4.0];
    let zs = [-6.0f32, 0.0];
    build_grid_flr(
        &xs,
        &zs,
        |_z| 0.0,
        |_col, _row| true,
        |a, b| {
            // North doorway edge at Z = 0, X in [-1.5, 1.5]
            if (a.z - 0.0).abs() < 1e-4
                && (b.z - 0.0).abs() < 1e-4
                && ((a.x - -1.5).abs() < 1e-4 && (b.x - 1.5).abs() < 1e-4
                    || (a.x - 1.5).abs() < 1e-4 && (b.x - -1.5).abs() < 1e-4)
            {
                0
            } else {
                -1
            }
        },
    )
}

fn build_cantina_flr() -> Vec<u8> {
    let xs = [-10.0f32, -3.0, -1.5, 1.5, 3.0, 5.5, 7.5, 10.0];
    let zs = [0.0f32, 5.0, 9.0, 10.5, 12.5, 13.0, 14.0, 16.0];

    build_grid_flr(
        &xs,
        &zs,
        |z| if z >= 14.0 { 0.5 } else { 0.0 },
        |col, row| {
            // Omit central bar counter: X in [-3.0, 3.0] (cols 1..=3), Z in [5.0, 9.0] (row 1)
            let is_bar = (1..=3).contains(&col) && row == 1;
            // Omit east pillar: X in [5.5, 7.5] (col 5), Z in [10.5, 12.5] (row 3)
            let is_pillar = col == 5 && row == 3;
            !is_bar && !is_pillar
        },
        |a, b| {
            // South doorway edge at Z = 0, X in [-1.5, 1.5]
            if (a.z - 0.0).abs() < 1e-4
                && (b.z - 0.0).abs() < 1e-4
                && ((a.x - -1.5).abs() < 1e-4 && (b.x - 1.5).abs() < 1e-4
                    || (a.x - 1.5).abs() < 1e-4 && (b.x - -1.5).abs() < 1e-4)
            {
                0
            } else {
                -1
            }
        },
    )
}

/// Generates a crack-free, T-junction-free SWG `FORM FLOR` (version `0006`) mesh from a structured grid.
fn build_grid_flr<Fy, Fw, Fp>(
    xs: &[f32],
    zs: &[f32],
    height_at_z: Fy,
    is_walkable: Fw,
    portal_id_for_edge: Fp,
) -> Vec<u8>
where
    Fy: Fn(f32) -> f32,
    Fw: Fn(usize, usize) -> bool,
    Fp: Fn(Vec3, Vec3) -> i32,
{
    let nx = xs.len();
    let nz = zs.len();

    let mut verts = Vec::with_capacity(nx * nz);
    for &z in zs {
        let y = height_at_z(z);
        for &x in xs {
            verts.push(Vec3::new(x, y, z).normalize_zero());
        }
    }

    let vid = |col: usize, row: usize| row * nx + col;

    let mut tris: Vec<[usize; 3]> = Vec::new();
    for row in 0..(nz - 1) {
        for col in 0..(nx - 1) {
            if !is_walkable(col, row) {
                continue;
            }
            let bl = vid(col, row);
            let br = vid(col + 1, row);
            let tr = vid(col + 1, row + 1);
            let tl = vid(col, row + 1);
            tris.push([bl, br, tr]);
            tris.push([bl, tr, tl]);
        }
    }

    // Compute exact triangle-to-triangle edge adjacency.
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

    // Encode SWG FLOR 0006 TRIS chunk (u32 count + 60-byte FloorTri records).
    let mut tris_buf = Vec::with_capacity(4 + tris.len() * 60);
    tris_buf.extend_from_slice(&(tris.len() as u32).to_le_bytes());

    for (ti, c) in tris.iter().enumerate() {
        let v0 = verts[c[0]];
        let v1 = verts[c[1]];
        let v2 = verts[c[2]];
        let normal = compute_normal(v0, v1, v2);
        let n = neighbors[ti];
        let edges = [(v0, v1), (v1, v2), (v2, v0)];
        let mut portal_ids = [-1i32; 3];
        let mut edge_types = [0u8; 3];
        for ei in 0..3 {
            if n[ei] >= 0 {
                edge_types[ei] = 1; // internal crossable
            } else {
                let pid = portal_id_for_edge(edges[ei].0, edges[ei].1);
                portal_ids[ei] = pid;
                edge_types[ei] = if pid >= 0 { 1 } else { 0 };
            }
        }

        tris_buf.extend_from_slice(&(c[0] as i32).to_le_bytes());
        tris_buf.extend_from_slice(&(c[1] as i32).to_le_bytes());
        tris_buf.extend_from_slice(&(c[2] as i32).to_le_bytes());
        tris_buf.extend_from_slice(&(ti as i32).to_le_bytes());
        for ni in n {
            tris_buf.extend_from_slice(&ni.to_le_bytes());
        }
        tris_buf.extend_from_slice(&normal.x.to_le_bytes());
        tris_buf.extend_from_slice(&normal.y.to_le_bytes());
        tris_buf.extend_from_slice(&normal.z.to_le_bytes());
        tris_buf.extend_from_slice(&edge_types);
        tris_buf.push(0u8); // fallthrough
        tris_buf.extend_from_slice(&0i32.to_le_bytes()); // part_tag
        for pi in portal_ids {
            tris_buf.extend_from_slice(&pi.to_le_bytes());
        }
    }

    let root = IffNode::form(
        *b"FLOR",
        vec![IffNode::form(
            *b"0006",
            vec![
                IffNode::chunk(*b"VERT", encode_vertex_list(&verts)),
                IffNode::chunk(*b"TRIS", tris_buf),
            ],
        )],
    );

    root.encode()
}

fn encode_vertex_list(verts: &[Vec3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + verts.len() * 12);
    out.extend_from_slice(&(verts.len() as u32).to_le_bytes());
    for &v in verts {
        let v = v.normalize_zero();
        out.extend_from_slice(&v.x.to_le_bytes());
        out.extend_from_slice(&v.y.to_le_bytes());
        out.extend_from_slice(&v.z.to_le_bytes());
    }
    out
}

fn encode_cell_portal(
    disabled: bool,
    passable: bool,
    portal_id: u32,
    clockwise: bool,
    target_cell_id: u32,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(11);
    out.push(u8::from(disabled));
    out.push(u8::from(passable));
    out.extend_from_slice(&portal_id.to_le_bytes());
    out.push(u8::from(clockwise));
    out.extend_from_slice(&target_cell_id.to_le_bytes());
    out
}

fn compute_normal(v0: Vec3, v1: Vec3, v2: Vec3) -> Vec3 {
    let ux = (v1.x - v0.x) as f64;
    let uy = (v1.y - v0.y) as f64;
    let uz = (v1.z - v0.z) as f64;
    let vx = (v2.x - v0.x) as f64;
    let vy = (v2.y - v0.y) as f64;
    let vz = (v2.z - v0.z) as f64;
    let mut nx = uy * vz - uz * vy;
    let mut ny = uz * vx - ux * vz;
    let mut nz = ux * vy - uy * vx;
    // Ensure upward-pointing normal (+Y)
    if ny < 0.0 {
        nx = -nx;
        ny = -ny;
        nz = -nz;
    }
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len > 1e-10 {
        Vec3::new((nx / len) as f32, (ny / len) as f32, (nz / len) as f32).normalize_zero()
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    }
}
