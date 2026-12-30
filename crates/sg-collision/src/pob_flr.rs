use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use crate::iff::{tag_str, IffNode, LeCursor};
use crate::{
    Aabb, CellMesh, CollisionError, CollisionWorld, FloorTriangle, PortalEdge, SceneMetadata,
    SpawnPoint, Vec3, WallSegment,
};

/// SWG `FloorEdgeType` values stored per edge in `FLOR` `TRIS` records.
const FET_UNCROSSABLE: u8 = 0;
const FET_CROSSABLE: u8 = 1;

/// Minimum supported `TRIS` record stride in bytes (12-byte index-only triangle).
const MIN_TRIS_RECORD_STRIDE: usize = 12;
/// Native SWG `FLOR 0004` / `0005` / `0006` `FloorTri` record stride in bytes.
const FLOR_NATIVE_TRIS_STRIDE: usize = 60;
/// Vertex stride in bytes (`3 * f32`).
const VERTEX_STRIDE: usize = 12;
/// SWG `Transform` byte size (`3x4` matrix of `f32`).
const TRANSFORM_BYTES: usize = 48;

#[derive(Debug, Clone, Copy)]
struct ParsedFloorTriangle {
    tri: FloorTriangle,
    /// Per-edge `FloorEdgeType` (`1` = `FET_crossable`; any other value is blocking/uncrossable).
    edge_types: [u8; 3],
}

/// Options passed to `.pob`/`.flr` compilation.
#[derive(Debug, Clone, Default)]
pub struct CompileOptions {
    pub metadata: SceneMetadata,
    /// Where visitors arrive. Each must stand on the floor of its cell, off the edges that block
    /// movement across it. Without any, the world gets a default spawn inside the building. Only a
    /// spawn given here can be in cell 0, the ground around it.
    pub spawns: Vec<SpawnPoint>,
}

#[derive(Debug)]
struct ParsedPob {
    portals: Vec<Vec<Vec3>>,
    cells: Vec<ParsedPobCell>,
}

#[derive(Debug)]
struct ParsedPobCell {
    cell_id: u32,
    name: String,
    floor_file: String,
    portals: Vec<ParsedCellPortal>,
}

#[derive(Debug, Clone, Copy)]
struct ParsedCellPortal {
    disabled: bool,
    passable: bool,
    portal_id: u32,
    target_cell_id: u32,
}

/// Compiles raw SWG `.pob` and `.flr` IFF buffers into a deterministic `CollisionWorld`.
pub fn compile_pob_flr(
    pob_bytes: &[u8],
    flr_files: &BTreeMap<String, Vec<u8>>,
    options: CompileOptions,
) -> Result<CollisionWorld, CollisionError> {
    compile(&parse_pob(pob_bytes)?, flr_files, options, false)
}

/// A building's `.pob` compiled together with its way out.
#[derive(Debug, Clone, PartialEq)]
pub struct BuildingLayout {
    /// Has the porch, if any, as cell 0. Doors to the outside lead to cell 0 as well.
    pub mesh: CollisionWorld,
    /// The names of all cells inside, from cell 1 on, whether or not they have a floor.
    pub cell_names: Vec<String>,
}

/// Compiles a building that visitors can walk into and out of.
pub fn compile_building(
    pob_bytes: &[u8],
    flr_files: &BTreeMap<String, Vec<u8>>,
    metadata: SceneMetadata,
) -> Result<BuildingLayout, CollisionError> {
    let pob = parse_pob(pob_bytes)?;
    let options = CompileOptions {
        metadata,
        spawns: Vec::new(),
    };
    let mesh = compile(&pob, flr_files, options, true)?;
    let inside = pob.cells.into_iter().skip(1);
    Ok(BuildingLayout {
        mesh,
        cell_names: inside.map(|cell| cell.name).collect(),
    })
}

/// The floor files that a `.pob` needs, as it names them.
pub fn floor_files(pob_bytes: &[u8]) -> Result<Vec<String>, CollisionError> {
    let cells = parse_pob(pob_bytes)?.cells.into_iter();
    let files: BTreeSet<String> = cells.map(|cell| cell.floor_file).collect();
    Ok(files.into_iter().filter(|file| !file.is_empty()).collect())
}

fn compile(
    pob: &ParsedPob,
    flr_files: &BTreeMap<String, Vec<u8>>,
    options: CompileOptions,
    with_outside: bool,
) -> Result<CollisionWorld, CollisionError> {
    // Determine which cells have floor geometry and will exist in the compiled world.
    let compiled_cell_ids: BTreeSet<u32> = pob
        .cells
        .iter()
        .filter(|c| !c.floor_file.is_empty())
        .map(|c| c.cell_id)
        .collect();

    if compiled_cell_ids.is_empty() {
        return Err(CollisionError::InvalidGeometry(
            "POB contains no interior cells with floor meshes".into(),
        ));
    }

    let mut cells = Vec::with_capacity(compiled_cell_ids.len());

    for cell in &pob.cells {
        if cell.floor_file.is_empty() {
            continue;
        }

        let flr_bytes = lookup_flr_bytes(flr_files, &cell.floor_file).ok_or_else(|| {
            CollisionError::MissingFloorFile {
                cell_name: cell.name.clone(),
                floor_file: cell.floor_file.clone(),
            }
        })?;

        let mut parsed_tris = parse_flr(flr_bytes)?;
        if parsed_tris.is_empty() {
            return Err(CollisionError::InvalidGeometry(format!(
                "cell '{}' has empty floor mesh",
                cell.name
            )));
        }

        // Build passable portal edges linking to other compiled cells.
        let mut portals = Vec::new();
        for link in &cell.portals {
            if link.disabled || !link.passable {
                continue;
            }
            let leads_out = with_outside && link.target_cell_id == 0;
            if !leads_out && !compiled_cell_ids.contains(&link.target_cell_id) {
                continue;
            }
            let polygon = pob
                .portals
                .get(link.portal_id as usize)
                .ok_or_else(|| {
                    CollisionError::InvalidGeometry(format!(
                        "cell '{}' references out-of-range portal_id {}",
                        cell.name, link.portal_id
                    ))
                })?
                .clone();

            let (start, end) = portal_floor_segment(&polygon)?;
            portals.push(PortalEdge {
                portal_id: link.portal_id,
                target_cell_id: link.target_cell_id,
                start,
                end,
                polygon,
            });
        }
        portals.sort_by_key(|p| (p.portal_id, p.target_cell_id));

        // Propagate uncrossable internal edge flags symmetrically across adjacent triangles:
        // if either side of a shared edge marks it non-crossable (edge_type != FET_CROSSABLE),
        // treat the shared edge as blocking from both directions.
        let mut uncrossable_internal = vec![[false; 3]; parsed_tris.len()];
        for ti in 0..parsed_tris.len() {
            for ei in 0..3 {
                let n = parsed_tris[ti].tri.neighbors[ei];
                if n >= 0 && parsed_tris[ti].edge_types[ei] != FET_CROSSABLE {
                    uncrossable_internal[ti][ei] = true;
                    let ni = n as usize;
                    if let Some(rev_ei) = parsed_tris[ni]
                        .tri
                        .neighbors
                        .iter()
                        .position(|&rev| rev == ti as i32)
                    {
                        uncrossable_internal[ni][rev_ei] = true;
                    }
                }
            }
        }

        // Extract blocking wall/obstacle boundary edges AND uncrossable interior edges,
        // excluding passable portal openings.
        let mut wall_segments = Vec::new();
        let mut emitted_walls: BTreeSet<([u32; 3], [u32; 3])> = BTreeSet::new();
        let mut triangles = Vec::with_capacity(parsed_tris.len());
        for (ti, parsed) in parsed_tris.iter_mut().enumerate() {
            let tri = &mut parsed.tri;
            let edges = tri.edges();
            for (edge_idx, (a, b)) in edges.into_iter().enumerate() {
                if tri.neighbors[edge_idx] >= 0 {
                    if uncrossable_internal[ti][edge_idx] {
                        tri.neighbors[edge_idx] = -1;
                        tri.portal_ids[edge_idx] = -1;
                        push_unique_wall_segment(
                            &mut wall_segments,
                            &mut emitted_walls,
                            a.normalize_zero(),
                            b.normalize_zero(),
                        );
                    }
                    continue;
                }
                let matched_portal =
                    find_matching_portal(tri.portal_ids[edge_idx], a, b, &cell.portals, &portals);
                if let Some(pid) = matched_portal {
                    tri.portal_ids[edge_idx] = pid as i32;
                } else {
                    tri.portal_ids[edge_idx] = -1;
                    push_unique_wall_segment(
                        &mut wall_segments,
                        &mut emitted_walls,
                        a.normalize_zero(),
                        b.normalize_zero(),
                    );
                }
            }
            triangles.push(*tri);
        }

        let bounds = Aabb::from_points(triangles.iter().flat_map(|t| [t.v0, t.v1, t.v2]))
            .ok_or_else(|| {
                CollisionError::InvalidGeometry(format!("cell '{}' has no vertices", cell.name))
            })?;

        cells.push(CellMesh {
            cell_id: cell.cell_id,
            name: cell.name.clone(),
            triangles,
            wall_segments,
            portals,
            bounds,
        });
    }

    let mut world = CollisionWorld {
        metadata: options.metadata,
        cells,
        spawns: options.spawns,
    };
    if world.spawns.is_empty() {
        world.spawns.push(default_spawn(&world)?);
    }
    for spawn in &world.spawns {
        world.validate_spawn(spawn)?;
    }
    Ok(world)
}

/// The middle of the first triangle inside the building where a visitor can stand and move away.
/// Cell 0 is the ground around it, where a Shared Space cannot put anyone.
fn default_spawn(world: &CollisionWorld) -> Result<SpawnPoint, CollisionError> {
    let interior = world.cells.iter().filter(|cell| cell.cell_id != 0);
    let mut middles = interior.flat_map(|cell| {
        cell.triangles.iter().map(|tri| SpawnPoint {
            name: "default".to_string(),
            cell_id: cell.cell_id,
            pos: Vec3::new(
                (tri.v0.x + tri.v1.x + tri.v2.x) / 3.0,
                (tri.v0.y + tri.v1.y + tri.v2.y) / 3.0,
                (tri.v0.z + tri.v1.z + tri.v2.z) / 3.0,
            )
            .normalize_zero(),
            yaw: 0.0,
        })
    });
    let spawn = middles.find(|spawn| world.validate_spawn(spawn).is_ok());
    spawn.ok_or_else(|| CollisionError::InvalidSpawn {
        name: "default".to_string(),
        reason: "no cell inside the building (other than cell 0, the ground around it) has a \
                 floor where a visitor can stand and move away"
            .to_string(),
    })
}

/// Loads a `.pob` file and all `.flr` files under `flr_dir` from disk and compiles them.
pub fn compile_pob_flr_from_dir(
    pob_path: impl AsRef<Path>,
    flr_dir: impl AsRef<Path>,
    options: CompileOptions,
) -> Result<CollisionWorld, CollisionError> {
    let pob_bytes = fs::read(pob_path.as_ref())?;
    let mut flr_files = BTreeMap::new();
    collect_flr_files(flr_dir.as_ref(), flr_dir.as_ref(), &mut flr_files)?;
    compile_pob_flr(&pob_bytes, &flr_files, options)
}

fn collect_flr_files(
    root: &Path,
    dir: &Path,
    out: &mut BTreeMap<String, Vec<u8>>,
) -> Result<(), CollisionError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_flr_files(root, &path, out)?;
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("flr"))
        {
            let bytes = fs::read(&path)?;
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.insert(rel, bytes);
        }
    }
    Ok(())
}

fn lookup_flr_bytes<'a>(
    flr_files: &'a BTreeMap<String, Vec<u8>>,
    floor_file: &str,
) -> Option<&'a [u8]> {
    if let Some(bytes) = flr_files.get(floor_file) {
        return Some(bytes.as_slice());
    }
    let normalized = floor_file.replace('\\', "/");
    if let Some(bytes) = flr_files.get(&normalized) {
        return Some(bytes.as_slice());
    }
    let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
    if let Some(bytes) = flr_files.get(basename) {
        return Some(bytes.as_slice());
    }
    flr_files.iter().find_map(|(k, v)| {
        let k_base = k.replace('\\', "/");
        let k_base = k_base.rsplit('/').next().unwrap_or(&k_base);
        if k_base.eq_ignore_ascii_case(basename) {
            Some(v.as_slice())
        } else {
            None
        }
    })
}

fn parse_pob(bytes: &[u8]) -> Result<ParsedPob, CollisionError> {
    let root = IffNode::parse(bytes)?;
    let (root_type, _) = root
        .as_form()
        .ok_or_else(|| CollisionError::IffParse("POB root must be a FORM".into()))?;
    if root_type != b"PRTO" {
        return Err(CollisionError::IffParse(format!(
            "expected FORM PRTO, found FORM {}",
            tag_str(root_type)
        )));
    }

    let body = root.unwrap_version_form();
    let (_, body_children) = body
        .as_form()
        .ok_or_else(|| CollisionError::IffParse("PRTO body must be a FORM".into()))?;

    // Parse portal geometry from FORM PRTS (or direct PRTL chunks/forms under PRTO body).
    let mut portals = Vec::new();
    if let Some(prts) = body.find_form(b"PRTS") {
        let (_, prts_children) = prts.unwrap_version_form().as_form().unwrap();
        for child in prts_children {
            portals.push(parse_pob_portal_geometry(child)?);
        }
    } else {
        for child in body_children {
            if matches!(child, IffNode::Chunk { tag, .. } if tag == b"PRTL")
                || matches!(child, IffNode::Form { form_type, .. } if form_type == b"PRTL" || form_type == b"IDTL")
            {
                portals.push(parse_pob_portal_geometry(child)?);
            }
        }
    }

    // Parse cell list from FORM CELS (or direct FORM CELL children under PRTO body).
    let mut cells = Vec::new();
    let cell_nodes: Vec<&IffNode> = if let Some(cels) = body.find_form(b"CELS") {
        let (_, cels_children) = cels.unwrap_version_form().as_form().unwrap();
        cels_children
            .iter()
            .filter(|n| matches!(n, IffNode::Form { form_type, .. } if form_type == b"CELL"))
            .collect()
    } else {
        body_children
            .iter()
            .filter(|n| matches!(n, IffNode::Form { form_type, .. } if form_type == b"CELL"))
            .collect()
    };

    for (idx, cell_node) in cell_nodes.into_iter().enumerate() {
        cells.push(parse_pob_cell(idx as u32, cell_node)?);
    }

    Ok(ParsedPob { portals, cells })
}

fn is_numeric_version_tag(tag: &[u8; 4]) -> bool {
    tag.iter().all(|b| b.is_ascii_digit())
}

fn find_numeric_version_chunk(node: &IffNode) -> Option<(&[u8; 4], &[u8])> {
    let (_, children) = node.as_form()?;
    children.iter().find_map(|c| match c {
        IffNode::Chunk { tag, data } if is_numeric_version_tag(tag) => Some((tag, data.as_slice())),
        _ => None,
    })
}

fn parse_pob_portal_geometry(node: &IffNode) -> Result<Vec<Vec3>, CollisionError> {
    match node {
        IffNode::Chunk { tag, data } if tag == b"PRTL" || is_numeric_version_tag(tag) => {
            parse_vertex_list(data)
        }
        IffNode::Form { form_type, .. } if form_type == b"IDTL" || form_type == b"PRTL" => {
            let inner = node.unwrap_version_form();
            if let Some(vert_data) = inner.find_chunk(b"VERT") {
                parse_vertex_list(vert_data)
            } else if let Some(data) = inner.find_chunk(b"DATA") {
                parse_vertex_list(data)
            } else if let Some(data) = inner.find_chunk(b"PRTL") {
                parse_vertex_list(data)
            } else if let Some((_, data)) = find_numeric_version_chunk(inner) {
                parse_vertex_list(data)
            } else {
                Err(CollisionError::IffParse(format!(
                    "portal FORM {} missing VERT/DATA/PRTL/version chunk",
                    tag_str(form_type)
                )))
            }
        }
        other => Err(CollisionError::IffParse(format!(
            "unexpected node inside PRTS: {other:?}"
        ))),
    }
}

fn parse_pob_cell(cell_id: u32, cell_node: &IffNode) -> Result<ParsedPobCell, CollisionError> {
    let inner = cell_node.unwrap_version_form();
    let (inner_type, children) = inner
        .as_form()
        .ok_or_else(|| CollisionError::IffParse("CELL must be a FORM".into()))?;

    let mut name = String::new();
    let mut floor_file = String::new();
    let mut portals = Vec::new();

    if let Some(name_bytes) = inner.find_chunk(b"NAME") {
        let mut cur = LeCursor::new(name_bytes);
        name = cur.read_cstring()?;
    }
    if let Some(flor_bytes) = inner.find_chunk(b"FLOR") {
        let mut cur = LeCursor::new(flor_bytes);
        floor_file = cur.read_cstring()?;
    }

    // Parse standard SWG CELL DATA chunk (or direct numeric version chunk if unwrapped).
    if name.is_empty() || floor_file.is_empty() {
        let data_source = inner
            .find_chunk(b"DATA")
            .map(|bytes| (inner_type, bytes))
            .or_else(|| find_numeric_version_chunk(inner));

        if let Some((cell_ver, data_bytes)) = data_source {
            let mut cur = LeCursor::new(data_bytes);
            let _num_portals = cur.read_i32()?;
            let _can_see_parent = cur.read_u8()?;
            match cell_ver {
                // SWG CELL 0001: no cell name, no floor field.
                b"0001" => {
                    if cur.remaining() > 0 {
                        let _appearance = cur.read_cstring()?;
                    }
                }
                // SWG CELL 0002 / 0003: appearance + optional floor, no explicit cell name.
                b"0002" | b"0003" => {
                    if cur.remaining() > 0 {
                        let _appearance = cur.read_cstring()?;
                    }
                    if floor_file.is_empty() && cur.remaining() > 0 {
                        let has_floor = cur.read_u8()?;
                        if has_floor != 0 && cur.remaining() > 0 {
                            floor_file = cur.read_cstring()?;
                        }
                    }
                }
                // SWG CELL 0004 / 0005 (and unversioned CELL DATA): name + appearance + optional floor.
                _ => {
                    let parsed_name = cur.read_cstring()?;
                    if name.is_empty() {
                        name = parsed_name;
                    }
                    if cur.remaining() > 0 {
                        let _appearance = cur.read_cstring()?;
                    }
                    if floor_file.is_empty() && cur.remaining() > 0 {
                        let has_floor = cur.read_u8()?;
                        if has_floor != 0 && cur.remaining() > 0 {
                            floor_file = cur.read_cstring()?;
                        }
                    }
                }
            }
        }
    }

    if name.is_empty() {
        name = format!("cell_{cell_id}");
    }

    for child in children {
        match child {
            IffNode::Chunk { tag, data } if tag == b"PRTL" => {
                portals.push(parse_cell_portal_payload(data)?);
            }
            IffNode::Form { form_type, .. } if form_type == b"PRTL" => {
                portals.push(parse_cell_portal_form(child)?);
            }
            _ => {}
        }
    }

    Ok(ParsedPobCell {
        cell_id,
        name,
        floor_file,
        portals,
    })
}

fn parse_cell_portal_form(node: &IffNode) -> Result<ParsedCellPortal, CollisionError> {
    let inner = node.unwrap_version_form();
    let (inner_type, inner_children) = inner
        .as_form()
        .ok_or_else(|| CollisionError::IffParse("PRTL must be a FORM".into()))?;

    // Native SWG layout (PortalPropertyTemplate.cpp): FORM PRTL -> Chunk 0000..0005
    for child in inner_children {
        if let IffNode::Chunk { tag, data } = child {
            if is_numeric_version_tag(tag) {
                return parse_versioned_cell_portal(tag, data);
            }
        }
    }

    // Wrapped/synthetic layout: FORM PRTL -> [FORM 0000..0005 ->] Chunk DATA | PRTL
    if let Some(data) = inner
        .find_chunk(b"DATA")
        .or_else(|| inner.find_chunk(b"PRTL"))
    {
        if is_numeric_version_tag(inner_type) {
            return parse_versioned_cell_portal(inner_type, data);
        }
        return parse_cell_portal_payload(data);
    }

    Err(CollisionError::IffParse(format!(
        "FORM PRTL (inner '{}') missing supported portal payload chunk (0000..0005, DATA, or PRTL)",
        tag_str(inner_type)
    )))
}

fn read_nonneg_index(cur: &mut LeCursor<'_>, label: &str) -> Result<u32, CollisionError> {
    let raw = cur.read_i32()?;
    u32::try_from(raw)
        .map_err(|_| CollisionError::InvalidGeometry(format!("negative {label} {raw}")))
}

fn skip_optional_transform(cur: &mut LeCursor<'_>) -> Result<(), CollisionError> {
    if cur.remaining() == 0 {
        return Ok(());
    }
    if cur.remaining() < TRANSFORM_BYTES {
        return Err(CollisionError::IffParse(format!(
            "truncated door hardpoint transform: expected {TRANSFORM_BYTES} bytes, got {}",
            cur.remaining()
        )));
    }
    for _ in 0..12 {
        let _ = cur.read_f32()?;
    }
    Ok(())
}

/// Decodes SWG `PortalPropertyTemplateCellPortal` chunks (`0000`–`0005`).
fn parse_versioned_cell_portal(
    version: &[u8; 4],
    data: &[u8],
) -> Result<ParsedCellPortal, CollisionError> {
    let mut cur = LeCursor::new(data);
    let (disabled, passable) = match version {
        // 0000 / 0001: id (i32), clockwise (u8), targetCell (i32) — 9-byte native layout
        b"0000" | b"0001" => (false, true),
        // 0002..=0004: passable (u8), id (i32), clockwise (u8), targetCell (i32), ...
        b"0002" | b"0003" | b"0004" => (false, cur.read_u8()? != 0),
        // 0005: disabled (u8), passable (u8), id (i32), clockwise (u8), targetCell (i32), ...
        b"0005" => (cur.read_u8()? != 0, cur.read_u8()? != 0),
        other => {
            return Err(CollisionError::IffParse(format!(
                "unsupported PRTL version chunk '{}'",
                tag_str(other)
            )));
        }
    };

    let portal_id = read_nonneg_index(&mut cur, "portal_id")?;
    let _clockwise = cur.read_u8()?;
    let target_cell_id = read_nonneg_index(&mut cur, "target_cell_id")?;

    // Optional trailing metadata per version:
    // 0002: doorStyle (cstring)
    // 0003: doorStyle (cstring), doorHardpoint (Transform, 48 bytes)
    // 0004 / 0005: doorStyle (cstring), hasDoorHardpoint (u8), doorHardpoint (Transform, 48 bytes)
    if matches!(version, b"0002" | b"0003" | b"0004" | b"0005") && cur.remaining() > 0 {
        let _door_style = cur.read_cstring()?;
    }
    if matches!(version, b"0004" | b"0005") && cur.remaining() > 0 {
        let _has_door_hardpoint = cur.read_u8()?;
    }
    if matches!(version, b"0003" | b"0004" | b"0005") {
        skip_optional_transform(&mut cur)?;
    }

    Ok(ParsedCellPortal {
        disabled,
        passable,
        portal_id,
        target_cell_id,
    })
}

fn parse_cell_portal_payload(data: &[u8]) -> Result<ParsedCellPortal, CollisionError> {
    let mut cur = LeCursor::new(data);
    match data.len() {
        8 => {
            let portal_id = read_nonneg_index(&mut cur, "portal_id")?;
            let target_cell_id = read_nonneg_index(&mut cur, "target_cell_id")?;
            Ok(ParsedCellPortal {
                disabled: false,
                passable: true,
                portal_id,
                target_cell_id,
            })
        }
        9 => parse_versioned_cell_portal(b"0001", data),
        10 => parse_versioned_cell_portal(b"0002", data),
        len if len >= 11 => parse_versioned_cell_portal(b"0005", data),
        len => Err(CollisionError::IffParse(format!(
            "unsupported CELL PRTL chunk length {len}"
        ))),
    }
}

fn parse_flr(bytes: &[u8]) -> Result<Vec<ParsedFloorTriangle>, CollisionError> {
    let root = IffNode::parse(bytes)?;
    let (root_type, _) = root
        .as_form()
        .ok_or_else(|| CollisionError::IffParse("FLR root must be a FORM".into()))?;
    if root_type != b"FLOR" {
        return Err(CollisionError::IffParse(format!(
            "expected FORM FLOR, found FORM {}",
            tag_str(root_type)
        )));
    }

    let body = root.unwrap_version_form();
    let (body_type, _) = body
        .as_form()
        .ok_or_else(|| CollisionError::IffParse("FLOR body must be a FORM".into()))?;
    let flor_version = is_numeric_version_tag(body_type).then_some(body_type);

    let vert_data = body
        .find_chunk(b"VERT")
        .ok_or_else(|| CollisionError::IffParse("FLOR missing VERT chunk".into()))?;
    let tris_data = body
        .find_chunk(b"TRIS")
        .ok_or_else(|| CollisionError::IffParse("FLOR missing TRIS chunk".into()))?;

    let verts = parse_vertex_list(vert_data)?;
    parse_flr_tris(flor_version, tris_data, &verts)
}

fn parse_vertex_list(data: &[u8]) -> Result<Vec<Vec3>, CollisionError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }

    // Count-prefixed VERT: 4 + count * 12 bytes (note (len - 4) % 12 == 0 is disjoint from len % 12 == 0).
    let (count, payload) = if data.len() >= 4 && (data.len() - 4) % VERTEX_STRIDE == 0 {
        let count = u32::from_le_bytes(data[0..4].try_into().unwrap()) as usize;
        let remaining = data.len() - 4;
        let max_count = remaining / VERTEX_STRIDE;
        if count > max_count || count.checked_mul(VERTEX_STRIDE) != Some(remaining) {
            return Err(CollisionError::IffParse(format!(
                "VERT count {count} does not match remaining {remaining} bytes (max {max_count} vertices)"
            )));
        }
        (count, &data[4..])
    } else if data.len() % VERTEX_STRIDE == 0 {
        (data.len() / VERTEX_STRIDE, data)
    } else {
        return Err(CollisionError::IffParse(format!(
            "invalid VERT chunk byte length {}",
            data.len()
        )));
    };

    let mut cur = LeCursor::new(payload);
    let mut verts = Vec::with_capacity(count);
    for _ in 0..count {
        let v = Vec3::new(cur.read_f32()?, cur.read_f32()?, cur.read_f32()?).normalize_zero();
        if !v.is_finite() {
            return Err(CollisionError::InvalidGeometry(
                "non-finite vertex in VERT chunk".into(),
            ));
        }
        verts.push(v);
    }
    Ok(verts)
}

fn parse_flr_tris(
    flor_version: Option<&[u8; 4]>,
    data: &[u8],
    verts: &[Vec3],
) -> Result<Vec<ParsedFloorTriangle>, CollisionError> {
    let mut cur = LeCursor::new(data);
    let (num_tris, stride) = match flor_version {
        // Native SWG FLOR 0004 and FLOR 0005 both encode unprefixed 60-byte FloorTri records.
        Some(ver @ (b"0004" | b"0005")) => {
            let stride = FLOR_NATIVE_TRIS_STRIDE;
            let remaining = cur.remaining();
            if remaining == 0 {
                return Ok(Vec::new());
            }
            if remaining % stride != 0 {
                return Err(CollisionError::IffParse(format!(
                    "FLOR {} TRIS payload ({remaining} bytes) is not divisible by {stride}-byte records",
                    tag_str(ver)
                )));
            }
            let num_tris = remaining / stride;
            if num_tris.checked_mul(stride) != Some(remaining) {
                return Err(CollisionError::IffParse(format!(
                    "TRIS byte length overflow for count {num_tris} and stride {stride}"
                )));
            }
            (num_tris, stride)
        }
        // SWG FLOR 0006 and synthetic unversioned/counted forms prefix TRIS with a u32 count.
        _ => {
            if data.len() < 4 {
                return Err(CollisionError::IffParse("TRIS chunk truncated".into()));
            }
            let num_tris = cur.read_u32()? as usize;
            let remaining = cur.remaining();
            if num_tris == 0 {
                if remaining != 0 {
                    return Err(CollisionError::IffParse(format!(
                        "TRIS count is 0 but {remaining} trailing bytes remain"
                    )));
                }
                return Ok(Vec::new());
            }

            // Validate record count against remaining bytes before any allocation to prevent OOM.
            let max_tris = remaining / MIN_TRIS_RECORD_STRIDE;
            if num_tris > max_tris {
                return Err(CollisionError::IffParse(format!(
                    "TRIS count {num_tris} exceeds maximum {max_tris} records for {remaining} payload bytes"
                )));
            }
            if remaining % num_tris != 0 {
                return Err(CollisionError::IffParse(format!(
                    "TRIS payload ({remaining} bytes) is not divisible by triangle count {num_tris}"
                )));
            }
            let stride = remaining / num_tris;
            if !matches!(stride, 12 | 24 | 36 | 48 | 60) {
                return Err(CollisionError::IffParse(format!(
                    "unsupported TRIS record stride {stride} bytes"
                )));
            }
            if num_tris > remaining / stride || num_tris.checked_mul(stride) != Some(remaining) {
                return Err(CollisionError::IffParse(format!(
                    "TRIS byte length overflow for count {num_tris} and stride {stride}"
                )));
            }
            (num_tris, stride)
        }
    };

    let mut raw_corners: Vec<[usize; 3]> = Vec::with_capacity(num_tris);
    let mut triangles = Vec::with_capacity(num_tris);
    let mut need_auto_neighbors = false;

    for _ in 0..num_tris {
        let (c0, c1, c2, neighbors, edge_types, portal_ids) = match stride {
            // Standard SWG FLOR 0005/0006 FloorTri record (60 bytes)
            // and SWG FLOR 0004 FloorTri record without explicit portal_ids (48 bytes)
            60 | 48 => {
                let c0 = cur.read_i32()?;
                let c1 = cur.read_i32()?;
                let c2 = cur.read_i32()?;
                let _index = cur.read_i32()?;
                let n0 = cur.read_i32()?;
                let n1 = cur.read_i32()?;
                let n2 = cur.read_i32()?;
                let _nx = cur.read_f32()?;
                let _ny = cur.read_f32()?;
                let _nz = cur.read_f32()?;
                let e0 = cur.read_u8()?;
                let e1 = cur.read_u8()?;
                let e2 = cur.read_u8()?;
                let _fallthrough = cur.read_u8()?;
                let _part_tag = cur.read_i32()?;
                let portal_ids = if stride == 60 {
                    [cur.read_i32()?, cur.read_i32()?, cur.read_i32()?]
                } else {
                    [-1, -1, -1]
                };
                (c0, c1, c2, [n0, n1, n2], [e0, e1, e2], portal_ids)
            }
            // Compact record with neighbors + portal IDs (36 bytes)
            36 => {
                let c0 = cur.read_u32()? as i32;
                let c1 = cur.read_u32()? as i32;
                let c2 = cur.read_u32()? as i32;
                let n0 = cur.read_i32()?;
                let n1 = cur.read_i32()?;
                let n2 = cur.read_i32()?;
                let p0 = cur.read_i32()?;
                let p1 = cur.read_i32()?;
                let p2 = cur.read_i32()?;
                let neighbors = [n0, n1, n2];
                let edge_types = default_edge_types(neighbors);
                (c0, c1, c2, neighbors, edge_types, [p0, p1, p2])
            }
            // Compact record with neighbors only (24 bytes)
            24 => {
                let c0 = cur.read_u32()? as i32;
                let c1 = cur.read_u32()? as i32;
                let c2 = cur.read_u32()? as i32;
                let n0 = cur.read_i32()?;
                let n1 = cur.read_i32()?;
                let n2 = cur.read_i32()?;
                let neighbors = [n0, n1, n2];
                let edge_types = default_edge_types(neighbors);
                (c0, c1, c2, neighbors, edge_types, [-1, -1, -1])
            }
            // Minimal triangle indices only (12 bytes) -> auto-compute adjacency
            12 => {
                need_auto_neighbors = true;
                let c0 = cur.read_u32()? as i32;
                let c1 = cur.read_u32()? as i32;
                let c2 = cur.read_u32()? as i32;
                (c0, c1, c2, [-1, -1, -1], [FET_UNCROSSABLE; 3], [-1, -1, -1])
            }
            _ => unreachable!("stride already validated before allocation"),
        };

        let i0 = validate_vert_idx(c0, verts.len())?;
        let i1 = validate_vert_idx(c1, verts.len())?;
        let i2 = validate_vert_idx(c2, verts.len())?;

        for n in neighbors {
            if n >= num_tris as i32 || n < -1 {
                return Err(CollisionError::InvalidGeometry(format!(
                    "triangle neighbor index {n} out of range (num_tris={num_tris})"
                )));
            }
        }

        raw_corners.push([i0, i1, i2]);
        triangles.push(ParsedFloorTriangle {
            tri: FloorTriangle {
                v0: verts[i0],
                v1: verts[i1],
                v2: verts[i2],
                neighbors,
                portal_ids,
            },
            edge_types,
        });
    }

    if need_auto_neighbors {
        compute_shared_edge_neighbors(&raw_corners, &mut triangles);
    }

    Ok(triangles)
}

fn default_edge_types(neighbors: [i32; 3]) -> [u8; 3] {
    [
        if neighbors[0] >= 0 {
            FET_CROSSABLE
        } else {
            FET_UNCROSSABLE
        },
        if neighbors[1] >= 0 {
            FET_CROSSABLE
        } else {
            FET_UNCROSSABLE
        },
        if neighbors[2] >= 0 {
            FET_CROSSABLE
        } else {
            FET_UNCROSSABLE
        },
    ]
}

fn vec3_bits(v: Vec3) -> [u32; 3] {
    let v = v.normalize_zero();
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

fn push_unique_wall_segment(
    wall_segments: &mut Vec<WallSegment>,
    emitted: &mut BTreeSet<([u32; 3], [u32; 3])>,
    start: Vec3,
    end: Vec3,
) {
    let a = vec3_bits(start);
    let b = vec3_bits(end);
    let key = if a <= b { (a, b) } else { (b, a) };
    if emitted.insert(key) {
        wall_segments.push(WallSegment { start, end });
    }
}

fn validate_vert_idx(idx: i32, vert_len: usize) -> Result<usize, CollisionError> {
    if idx < 0 || (idx as usize) >= vert_len {
        return Err(CollisionError::InvalidGeometry(format!(
            "vertex index {idx} out of bounds (vert count = {vert_len})"
        )));
    }
    Ok(idx as usize)
}

fn compute_shared_edge_neighbors(corners: &[[usize; 3]], triangles: &mut [ParsedFloorTriangle]) {
    let mut edge_owner: BTreeMap<(usize, usize), (usize, usize)> = BTreeMap::new();
    for (ti, c) in corners.iter().enumerate() {
        let edges = [(c[0], c[1]), (c[1], c[2]), (c[2], c[0])];
        for (ei, (a, b)) in edges.into_iter().enumerate() {
            let key = if a < b { (a, b) } else { (b, a) };
            if let Some(&(other_ti, other_ei)) = edge_owner.get(&key) {
                triangles[ti].tri.neighbors[ei] = other_ti as i32;
                triangles[ti].edge_types[ei] = FET_CROSSABLE;
                triangles[other_ti].tri.neighbors[other_ei] = ti as i32;
                triangles[other_ti].edge_types[other_ei] = FET_CROSSABLE;
            } else {
                edge_owner.insert(key, (ti, ei));
            }
        }
    }
}

/// Extracts the floor-level horizontal doorway segment `(start, end)` from a 3D portal polygon.
fn portal_floor_segment(polygon: &[Vec3]) -> Result<(Vec3, Vec3), CollisionError> {
    if polygon.len() < 2 {
        return Err(CollisionError::InvalidGeometry(
            "portal polygon must contain at least 2 vertices".into(),
        ));
    }
    let min_y = polygon.iter().map(|v| v.y).fold(f32::INFINITY, f32::min);

    let floor_verts: Vec<Vec3> = polygon
        .iter()
        .copied()
        .filter(|v| (v.y - min_y).abs() <= 0.1)
        .collect();
    let candidates = if floor_verts.len() >= 2 {
        floor_verts.as_slice()
    } else {
        polygon
    };

    let mut best_pair = (candidates[0], candidates[1]);
    let mut best_dist_sq = -1.0f64;
    for i in 0..candidates.len() {
        for j in (i + 1)..candidates.len() {
            let dx = (candidates[j].x - candidates[i].x) as f64;
            let dz = (candidates[j].z - candidates[i].z) as f64;
            let d2 = dx * dx + dz * dz;
            if d2 > best_dist_sq {
                best_dist_sq = d2;
                best_pair = (candidates[i], candidates[j]);
            }
        }
    }

    Ok((
        Vec3::new(best_pair.0.x, min_y, best_pair.0.z).normalize_zero(),
        Vec3::new(best_pair.1.x, min_y, best_pair.1.z).normalize_zero(),
    ))
}

fn find_matching_portal(
    explicit_portal_id: i32,
    a: Vec3,
    b: Vec3,
    cell_portals: &[ParsedCellPortal],
    compiled_portals: &[PortalEdge],
) -> Option<u32> {
    if explicit_portal_id >= 0 {
        let idx = explicit_portal_id as usize;
        // Native SWG .flr triangles store cell-local portal indices into the cell's
        // original POB portal list (before filtering disabled/exterior portals and sorting).
        if let Some(link) = cell_portals.get(idx) {
            if link.disabled || !link.passable {
                return None;
            }
            return compiled_portals
                .iter()
                .find(|p| p.portal_id == link.portal_id)
                .map(|p| p.portal_id);
        }
        // Fallback for synthetic fixtures that encode a building-wide portal ID directly.
        let pid = explicit_portal_id as u32;
        if compiled_portals.iter().any(|p| p.portal_id == pid) {
            return Some(pid);
        }
    }

    // Geometric fallback for untagged edges lying cleanly on a passable portal's floor segment.
    for portal in compiled_portals {
        if point_on_segment_xz(a, portal.start, portal.end, 0.02)
            && point_on_segment_xz(b, portal.start, portal.end, 0.02)
        {
            return Some(portal.portal_id);
        }
    }
    None
}

fn point_on_segment_xz(p: Vec3, a: Vec3, b: Vec3, tol: f64) -> bool {
    let (px, pz) = (p.x as f64, p.z as f64);
    let (ax, az) = (a.x as f64, a.z as f64);
    let (bx, bz) = (b.x as f64, b.z as f64);
    let abx = bx - ax;
    let abz = bz - az;
    let len_sq = abx * abx + abz * abz;
    if len_sq < 1e-12 {
        return (px - ax).hypot(pz - az) <= tol;
    }
    let t = ((px - ax) * abx + (pz - az) * abz) / len_sq;
    if t < -tol || t > 1.0 + tol {
        return false;
    }
    let tc = t.clamp(0.0, 1.0);
    let cx = ax + tc * abx;
    let cz = az + tc * abz;
    (px - cx).hypot(pz - cz) <= tol
}
