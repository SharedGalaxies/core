//! What a scene needs to know from the files of the game client.

use sg_collision::iff::{IffNode, LeCursor};
use sg_collision::{CollisionError, Vec3};

use super::generator::{self, Paths, Poles};
use super::ClientFiles;

/// Columns of an environment table. Clients read them by position, and one that has fewer crashes
/// the oldest client.
pub const ENVIRONMENT_COLUMNS: usize = 25;

/// Terrain files of up to this version load in every client.
const NEWEST_COMMON_TERRAIN: u32 = 14;
/// The types that clients read these columns as: text (s), whole numbers (i) and others (f).
const ENVIRONMENT_TYPES: &[u8; ENVIRONMENT_COLUMNS] = b"sissffsffsiiffssssssssssf";
/// Clients have no room for longer texts in a table.
const MAX_CELL_BYTES: usize = 16 * 1024 - 2;
const TERRAIN_VERSIONS: std::ops::RangeInclusive<u32> = 13..=15;
const WRONG_SIZE: &str = "a map in the terrain has another size than it says";
/// How the DATA of a terrain ends: four kinds of plants, each with its least and greatest distance,
/// the size and border of its tiles, and a seed.
const FLORA_NUMBERS: usize = 4 * 5;
/// How often a template may build upon another one.
const MAX_TEMPLATE_DEPTH: usize = 16;
/// Most nodes that one layout file may have.
const MAX_NODES: usize = 100_000;

pub(super) type Read<T> = Result<T, String>;

pub(super) fn damaged(error: CollisionError) -> String {
    format!("the file is damaged: {error}")
}

/// The content of a form of one of the given kinds, with its version. Clients take the first thing
/// in it for the version.
fn versioned<'a>(root: &'a IffNode, kinds: &[&[u8; 4]]) -> Read<(u32, &'a [IffNode])> {
    let names: Vec<String> = kinds
        .iter()
        .map(|kind| sg_collision::iff::tag_str(kind))
        .collect();
    let wrong = || format!("the file is not a `{}` file", names.join("` or `"));
    let (kind, children) = root.as_form().ok_or_else(wrong)?;
    if !kinds.contains(&kind) {
        return Err(wrong());
    }
    let version = children.first().and_then(IffNode::as_form);
    let version = version.filter(|(tag, _)| tag.iter().all(u8::is_ascii_digit));
    let (tag, content) = version.ok_or("the file does not start with its version")?;
    let digits = tag.iter().map(|digit| u32::from(digit - b'0'));
    Ok((
        digits.fold(0, |version, digit| version * 10 + digit),
        content,
    ))
}

fn chunk<'a>(nodes: &'a [IffNode], name: &[u8; 4]) -> Option<LeCursor<'a>> {
    let mut chunks = nodes.iter().filter_map(IffNode::as_chunk);
    let (_, data) = chunks.find(|(tag, _)| *tag == name)?;
    Some(LeCursor::new(data))
}

/// Whether a chunk or form with this name is anywhere below.
fn contains(node: &IffNode, name: &[u8; 4]) -> bool {
    match node {
        IffNode::Chunk { tag, .. } => tag == name,
        IffNode::Form {
            form_type,
            children,
        } => form_type == name || children.iter().any(|child| contains(child, name)),
    }
}

/// The content of a form of a terrain, which clients expect at exactly this place.
pub(super) fn form_at<'a>(
    nodes: &'a [IffNode],
    place: usize,
    name: &[u8; 4],
) -> Read<&'a [IffNode]> {
    let form = nodes.get(place).and_then(IffNode::as_form);
    let form = form.filter(|(tag, _)| *tag == name);
    Ok(form.ok_or_else(|| incomplete(name))?.1)
}

/// The content of a chunk of a terrain, which clients expect at exactly this place.
pub(super) fn chunk_at<'a>(
    nodes: &'a [IffNode],
    place: usize,
    name: &[u8; 4],
) -> Read<LeCursor<'a>> {
    let chunk = nodes.get(place).and_then(IffNode::as_chunk);
    let chunk = chunk.filter(|(tag, _)| *tag == name);
    Ok(LeCursor::new(chunk.ok_or_else(|| incomplete(name))?.1))
}

fn incomplete(name: &[u8; 4]) -> String {
    let name = sg_collision::iff::tag_str(name);
    format!("the terrain is incomplete: clients close without `{name}` in its place")
}

/// Passes over so many numbers of four bytes each.
pub(super) fn numbers(data: &mut LeCursor, count: usize) -> Read<()> {
    (0..count).try_for_each(|_| data.read_u32().map(drop).map_err(damaged))
}

/// Checks the maps of where a terrain is under water and where it is steep. Version 0000 has none.
fn check_baked_terrain(content: &[IffNode]) -> Read<()> {
    if form_at(content, 2, b"0000").is_ok() {
        return Ok(());
    }
    let baked = form_at(content, 2, b"0001")?;
    let mut size = chunk_at(baked, 0, b"DATA")?;
    let map_width = size.read_f32().map_err(damaged)?;
    let chunk_width = size.read_f32().map_err(damaged)?;
    let width = size.read_i32().map_err(damaged)?;
    let height = size.read_i32().map_err(damaged)?;
    if width < 0 || height < 0 {
        return Err(WRONG_SIZE.into());
    }
    // Clients divide the one by the other to find a place in the maps. In a terrain that was saved
    // before its maps were made, their size and both widths are 0.
    let is_length = |metres: f32| metres.is_finite() && metres > 0.0;
    if (width > 0 || height > 0) && !(is_length(map_width) && is_length(chunk_width)) {
        return Err("a map in the terrain is not divided into chunks".into());
    }
    let bytes = i64::from(width) * i64::from(height);
    for (place, name) in [(1, b"WMAP"), (2, b"SMAP")] {
        // Clients look up any place within the size.
        if (chunk_at(baked, place, name)?.remaining() as i64) < bytes {
            return Err(WRONG_SIZE.into());
        }
    }
    Ok(())
}

/// Checks a map of whole numbers with a few bits for each. Clients make room for as many bytes as
/// its size says, and fill it with all that there are.
fn check_packed_map(nodes: &[IffNode], place: usize) -> Read<()> {
    let map = form_at(form_at(nodes, place, b"PIMP")?, 0, b"0000")?;
    let mut size = chunk_at(map, 0, b"CNTL")?;
    // Width, height, and the bits for each number.
    let mut bits = Some(1_i32);
    for _ in 0..3 {
        let factor = size.read_i32().map_err(damaged)?;
        bits = bits.filter(|_| factor >= 0);
        bits = bits.and_then(|bits| bits.checked_mul(factor));
    }
    numbers(&mut size, 1)?;
    let bytes = bits.and_then(|bits| Some((bits.checked_add(7)? / 8).max(1) as usize));
    if bytes != Some(chunk_at(map, 1, b"DATA")?.remaining()) {
        return Err(WRONG_SIZE.into());
    }
    Ok(())
}

/// The parts of a terrain file that matter to a scene.
#[derive(Clone, Debug, PartialEq)]
pub struct Terrain {
    pub version: u32,
    /// The length of each side of the map in metres. The origin is in the middle.
    pub map_width: f32,
    /// The height of its water, if it has the same everywhere.
    pub water: Option<f32>,
    /// How many seconds a day lasts.
    pub day_length: u32,
    /// Whether clients scatter rocks and trees over it by themselves. Not all of them agree where.
    pub scatters_flora: bool,
    /// Whether it is the empty space around a planet, which ships fly through.
    pub is_space: bool,
    paths: Paths,
}

/// What the names of the worlds begin with that clients take for space.
const SPACE_PREFIX: &str = "space_";
/// How wide clients take space for whose file does not say.
const SPACE_WIDTH: f32 = 16_384.0;

/// Passes over what clients read in a part of space. They read past the end of a shorter one.
fn check_space_part(name: &[u8; 4], content: &[IffNode], width: &mut f32) -> Read<()> {
    // Texts (s), single bytes (b) and numbers of four bytes.
    let parts: &[u8] = match name {
        b"INFO" => b"f",
        b"CLEA" => b"fff",
        b"AMBI" | b"FOG " => b"ffff",
        b"PARA" => b"bfffffffffff",
        b"ENVI" => b"s",
        b"STAR" => b"si",
        b"DUST" => b"if",
        b"SKYB" => b"bs",
        b"DIST" => b"sffffffb",
        b"PLAN" => b"sffffffffb",
        b"CELE" => b"sfsffff",
        // Clients skip what they do not know.
        _ => return Ok(()),
    };
    let mut data = chunk_at(content, 0, b"0000")?;
    if name == b"INFO" {
        *width = data.read_f32().map_err(damaged)?;
        return Ok(());
    }
    for part in parts {
        match part {
            b's' => text(&mut data).map(drop)?,
            b'b' => data.read_u8().map(drop).map_err(damaged)?,
            _ => numbers(&mut data, 1)?,
        }
    }
    Ok(())
}

impl Terrain {
    /// Reads the terrain of a world with this name, which has to be of the kind that clients expect
    /// from the name.
    pub fn read_as(world_name: &str, file: &[u8]) -> Read<Self> {
        let terrain = Self::read(file)?;
        if terrain.is_space == world_name.starts_with(SPACE_PREFIX) {
            return Ok(terrain);
        }
        Err(if terrain.is_space {
            "it is space, and clients only load that for a world whose name starts with `space_`"
        } else {
            "it has ground, and clients take a world whose name starts with `space_` for one that \
             is flown through in ships, where nobody can walk"
        }
        .into())
    }

    fn read_space(content: &[IffNode]) -> Read<Self> {
        let mut map_width = SPACE_WIDTH;
        for node in content {
            if let Some((name, content)) = node.as_form() {
                check_space_part(name, content, &mut map_width)?;
            }
        }
        if !map_width.is_finite() || map_width <= 0.0 {
            return Err("the terrain has no width".into());
        }
        Ok(Self {
            version: 0,
            map_width,
            water: None,
            day_length: 0,
            scatters_flora: false,
            is_space: true,
            paths: Paths::none(),
        })
    }

    pub fn read(file: &[u8]) -> Read<Self> {
        let root = IffNode::parse(file).map_err(damaged)?;
        if let Ok((version, content)) = versioned(&root, &[b"STAT"]) {
            return match version {
                0 => Self::read_space(content),
                _ => Err(format!(
                    "it is space of version {version:04}, which game clients cannot load"
                )),
            };
        }
        let (version, content) = versioned(&root, &[b"PTAT", b"MPTA"])?;
        if !TERRAIN_VERSIONS.contains(&version) {
            return Err(format!(
                "it is a terrain file of version {version:04}, which game clients cannot load"
            ));
        }
        let mut data = chunk_at(content, 0, b"DATA")?;
        text(&mut data)?;
        let map_width = data.read_f32().map_err(damaged)?;
        let chunk_width = data.read_f32().map_err(damaged)?;
        let tiles_per_chunk = data.read_i32().map_err(damaged)?;
        let has_water = data.read_i32().map_err(damaged)? != 0;
        let water = data.read_f32().map_err(damaged)?;
        let _water_shader_size = data.read_f32().map_err(damaged)?;
        text(&mut data)?;
        let day_length = data.read_f32().map_err(damaged)?;
        // Clients read all of the rest without checking that it is there. They ignore what follows
        // it, as in some files that they load.
        if version == 13 {
            text(&mut data)?;
            for _ in 0..4 {
                text(&mut data)?;
                numbers(&mut data, 1)?;
            }
            numbers(&mut data, 1)?;
            text(&mut data)?;
        }
        numbers(&mut data, FLORA_NUMBERS)?;
        if version >= 15 {
            data.read_u8().map_err(damaged)?;
        }
        let generator = form_at(content, 1, b"TGEN")?;
        let poles = Poles::new(chunk_width, tiles_per_chunk);
        let paths = generator::check(form_at(generator, 0, b"0000")?, poles)?;
        check_baked_terrain(content)?;
        if version >= 15 {
            check_packed_map(content, 3)?;
            let heights = form_at(content, 4, b"PFPM")?;
            check_packed_map(heights, 0)?;
            let resolution = form_at(heights, 1, b"0000")?;
            numbers(&mut chunk_at(resolution, 0, b"CNTL")?, 1)?;
        }
        if !map_width.is_finite() || map_width <= 0.0 {
            return Err("the terrain has no width".into());
        }
        // Clients divide the map by both.
        if !chunk_width.is_finite() || chunk_width <= 0.0 || tiles_per_chunk <= 0 {
            return Err("the terrain is not divided into tiles".into());
        }
        // Clients divide by it.
        if !(1.0..=u32::MAX as f32).contains(&day_length) {
            return Err("a day on the terrain has no length".into());
        }
        Ok(Self {
            version,
            map_width,
            water: (has_water && water.is_finite()).then_some(water),
            day_length: day_length as u32,
            scatters_flora: contains(&root, b"FFAM"),
            is_space: false,
            paths,
        })
    }

    /// Whether clients can make the ground for a building at a place on the map.
    pub fn has_ground_for_building(&self, x: f32, z: f32) -> bool {
        self.paths.have_heights_around([x, z])
    }

    /// Whether every client can load a file of this version.
    pub fn is_common(&self) -> bool {
        // There is only one version of space.
        self.version <= NEWEST_COMMON_TERRAIN
    }
}

/// The name of the world in the path of its terrain file: `taanab` in `terrain/taanab.trn`.
pub fn world_name(terrain_path: &str) -> Option<&str> {
    let name = terrain_path
        .strip_prefix("terrain/")?
        .strip_suffix(".trn")?;
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_';
    (!name.is_empty() && name.bytes().all(plain)).then_some(name)
}

/// Where clients look for the sky, light and fog of a world.
pub fn environment_path(world_name: &str) -> String {
    format!("datatables/environment/{world_name}.iff")
}

/// Passes over a text that ends as it should, and returns its bytes.
pub(super) fn text(data: &mut LeCursor) -> Read<Vec<u8>> {
    let mut bytes = Vec::new();
    loop {
        match data.read_u8() {
            Ok(0) => return Ok(bytes),
            Ok(byte) => bytes.push(byte),
            Err(_) => return Err("the file is damaged: it ends within a text".into()),
        }
    }
}

/// What is in a text before and after the first of these bytes.
fn split_at_byte(text: &[u8], byte: u8) -> Option<(&[u8], &[u8])> {
    let place = text.iter().position(|b| *b == byte)?;
    Some((&text[..place], &text[place + 1..]))
}

/// What clients find between two delimiters of a column type: everything from the first `left` to
/// the last `right`, and nothing if one of them is missing.
fn delimited(described: &[u8], left: u8, right: u8) -> &[u8] {
    let end = described.iter().rposition(|byte| *byte == right);
    let (Some((before, rest)), Some(end)) = (split_at_byte(described, left), end) else {
        return b"";
    };
    // Clients take the rest if the last `right` comes before the first `left`.
    let length = end.checked_sub(before.len() + 1);
    length.map_or(rest, |length| &rest[..length])
}

/// The names in the list of a column type, `a=1,b=2`, with what stands for each. Clients read each
/// name up to the next `=`, and what follows up to the next comma.
fn listed(names: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut found = Vec::new();
    let mut rest = names;
    while let Some((name, after)) = split_at_byte(rest, b'=') {
        let (value, next) = split_at_byte(after, b',').unwrap_or((after, b""));
        found.push((name, value));
        rest = next;
    }
    found
}

/// The whole number that a text starts with, as clients read it: decimal, hexadecimal after `0x`
/// or octal after `0`. It is 0 if there is none. `None` if it is too large.
fn leading_number(text: &[u8]) -> Option<i64> {
    let is_space = |byte: &u8| b" \t\n\r\x0b\x0c".contains(byte);
    let start = text.iter().position(|byte| !is_space(byte));
    let text = &text[start.unwrap_or(text.len())..];
    let (sign, text) = match text {
        [b'-', text @ ..] => (-1, text),
        [b'+', text @ ..] => (1, text),
        _ => (1, text),
    };
    let (radix, text) = match text {
        [b'0', b'x' | b'X', digits @ ..] if digits.first().is_some_and(u8::is_ascii_hexdigit) => {
            (16, digits)
        }
        [b'0', ..] => (8, text),
        _ => (10, text),
    };
    let digits = text
        .iter()
        .map_while(|digit| char::from(*digit).to_digit(radix));
    let number = digits.fold(Some(0_i64), |number, digit| {
        number?.checked_mul(radix.into())?.checked_add(digit.into())
    });
    Some(sign * number?)
}

/// What the cells of a table column hold: `s`, `i` or `f`. `None` for a type that clients do not
/// know, and then read wrongly. They compare the bytes of a text, whatever letters those stand for.
fn cell_type(described: &[u8]) -> Option<u8> {
    // The bits of a cell that a name can stand for, counted from 1.
    const BITS: std::ops::RangeInclusive<i64> = 1..=32;
    match described.first()?.to_ascii_lowercase() {
        b's' | b'p' => Some(b's'),
        b'f' => Some(b'f'),
        b'i' | b'b' | b'h' => Some(b'i'),
        // One of a list of names, or several. The default has to be on that list.
        kind @ (b'e' | b'v') => {
            let default = delimited(described, b'[', b']');
            let names = listed(delimited(described, b'(', b')'));
            let is_bit = |value| leading_number(value).is_some_and(|bit| BITS.contains(&bit));
            let known = names.iter().any(|(name, _)| *name == default);
            let known = match kind {
                b'v' => {
                    (known || default == b"NONE") && names.iter().all(|(_, value)| is_bit(value))
                }
                _ => known,
            };
            known.then_some(b'i')
        }
        _ => None,
    }
}

/// Checks that every client can read an environment table: all of it, since clients trust its
/// counts and types.
pub fn check_environment(file: &[u8]) -> Read<()> {
    let root = IffNode::parse(file).map_err(damaged)?;
    let (version, content) = versioned(&root, &[b"DTII"])?;
    if version > 1 {
        return Err(format!(
            "it is a table of version {version:04}, which game clients cannot load"
        ));
    }
    // Clients read the parts in this order, and know no others.
    let parts: Vec<_> = content.iter().map(IffNode::as_chunk).collect();
    let [Some((b"COLS", columns)), Some((b"TYPE", types)), Some((b"ROWS", rows))] = parts[..]
    else {
        return Err("the table does not consist of COLS, TYPE and ROWS".into());
    };
    if root
        .as_form()
        .is_some_and(|(_, versions)| versions.len() > 1)
    {
        return Err("there is something behind the table".into());
    }
    let (mut columns, mut types) = (LeCursor::new(columns), LeCursor::new(types));
    let mut rows = LeCursor::new(rows);

    let count = columns.read_i32().map_err(damaged)?;
    let count = match usize::try_from(count) {
        Ok(count) if count >= ENVIRONMENT_COLUMNS => count,
        _ => {
            return Err(format!(
                "it has {count} columns where clients read {ENVIRONMENT_COLUMNS}, and crash. \
                 Bring one with all columns, like those of other worlds"
            ))
        }
    };
    for _ in 0..count {
        text(&mut columns)?;
    }
    let mut kinds = Vec::new();
    for column in 0..count {
        let (described, kind) = if version == 0 {
            let number = types.read_i32().map_err(damaged)?;
            let kind = usize::try_from(number).ok();
            let kind = kind.and_then(|kind| b"ifs".get(kind).copied());
            (number.to_string(), kind)
        } else {
            let described = text(&mut types)?;
            let kind = cell_type(&described);
            (String::from_utf8_lossy(&described).into_owned(), kind)
        };
        let wanted = ENVIRONMENT_TYPES.get(column);
        match kind {
            Some(kind) if wanted.is_none_or(|wanted| *wanted == kind) => kinds.push(kind),
            _ => {
                let what = match wanted {
                    Some(b's') => "text",
                    Some(b'i') => "a whole number",
                    Some(_) => "a number",
                    None => "something they know",
                };
                let column = column + 1;
                return Err(format!(
                    "its column {column} has the type `{described}` where clients read {what}, \
                     and crash"
                ));
            }
        }
    }
    let count = rows.read_i32().map_err(damaged)?;
    if count < 1 {
        return Err("it has no rows, so the world has no sky".into());
    }
    for _ in 0..count {
        for kind in &kinds {
            if *kind == b's' {
                if text(&mut rows)?.len() > MAX_CELL_BYTES {
                    return Err("it has a text that is too long for clients".into());
                }
            } else {
                rows.read_u32().map_err(damaged)?;
            }
        }
    }
    if [columns, types, rows]
        .iter()
        .any(|part| part.remaining() > 0)
    {
        return Err("it has more content than its columns and rows".into());
    }
    Ok(())
}

/// The `.pob` file that a shared object template names, itself or through the ones it is based on.
pub fn layout_of_template(files: &dyn ClientFiles, template: &str) -> Read<Option<String>> {
    let mut path = template.to_owned();
    for _ in 0..MAX_TEMPLATE_DEPTH {
        let Some(file) = files.read(&path) else {
            return Err(format!("the template `{path}` is not among the files"));
        };
        let root = IffNode::parse(&file).map_err(damaged)?;
        if let Some(layout) = parameter(&root, "portalLayoutFilename") {
            return Ok(Some(layout).filter(|layout| !layout.is_empty()));
        }
        match base_template(&root) {
            Some(base) => path = base,
            None => return Ok(None),
        }
    }
    Err("its templates are based on each other in a circle".into())
}

/// The value of a text parameter of an object template. Each is a chunk of its name, a 1 for a
/// single value, and the value.
fn parameter(node: &IffNode, name: &str) -> Option<String> {
    if let IffNode::Chunk { data, .. } = node {
        let value = data.strip_prefix(name.as_bytes())?.strip_prefix(&[0, 1])?;
        return LeCursor::new(value).read_cstring().ok();
    }
    let (_, children) = node.as_form()?;
    children.iter().find_map(|child| parameter(child, name))
}

fn base_template(node: &IffNode) -> Option<String> {
    let (_, children) = node.as_form()?;
    if let Some(derived) = node.find_form(b"DERV") {
        let (_, content) = derived.as_form()?;
        let (_, base) = content.iter().find_map(IffNode::as_chunk)?;
        return LeCursor::new(base).read_cstring().ok();
    }
    children.iter().find_map(base_template)
}

/// Something in a world snapshot or an interior layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: i64,
    pub template: String,
    pub cell: NodeCell,
    /// Relative to the building if in a cell, and otherwise on the map.
    pub position: Vec3,
    /// In radians.
    pub yaw: f32,
    /// Whether it is tilted as well, which objects of a scene cannot be.
    pub tilted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NodeCell {
    Outdoors,
    /// In a building of the same file, by its id and the number of the cell.
    Of(i64, u32),
    /// By the name of the cell, in a file that is about a single building.
    Named(String),
}

/// Reads a `.ws` world snapshot. Cells are left out; what they contain names them.
pub fn read_snapshot(file: &[u8]) -> Read<Vec<Node>> {
    let root = IffNode::parse(file).map_err(damaged)?;
    let (_, content) = versioned(&root, &[b"WSNP"])?;
    let mut names = chunk(content, b"OTNL").ok_or("the snapshot names no templates")?;
    let count = names.read_i32().map_err(damaged)?;
    if !(0..=MAX_NODES as i32).contains(&count) {
        return Err(format!(
            "the snapshot says that it names {count} templates, and only 0 to {MAX_NODES} are \
             possible"
        ));
    }
    let mut templates = Vec::new();
    for _ in 0..count {
        let name = String::from_utf8(text(&mut names)?);
        templates.push(name.map_err(|_| "the snapshot names a template in unknown letters")?);
    }
    let mut found = Vec::new();
    let forms = content.iter().filter_map(IffNode::as_form);
    for (_, nodes) in forms.filter(|(tag, _)| *tag == b"NODS") {
        for node in nodes {
            read_node(node, &templates, NodeCell::Outdoors, &mut found)?;
        }
    }
    Ok(found)
}

fn read_node(
    node: &IffNode,
    templates: &[String],
    within: NodeCell,
    found: &mut Vec<Node>,
) -> Read<()> {
    let Some((b"NODE", _)) = node.as_form() else {
        return Ok(());
    };
    let (_, content) = versioned(node, &[b"NODE"])?;
    let mut data = chunk(content, b"DATA").ok_or("a node of the snapshot is empty")?;
    let mut fields = || -> Result<_, CollisionError> {
        let id = data.read_i32()?;
        let _container = data.read_i32()?;
        let template = data.read_i32()?;
        let cell = data.read_i32()?;
        let turn = [
            data.read_f32()?,
            data.read_f32()?,
            data.read_f32()?,
            data.read_f32()?,
        ];
        let position = Vec3::new(data.read_f32()?, data.read_f32()?, data.read_f32()?);
        Ok((id, template, cell, turn, position))
    };
    let (id, template, cell, [w, x, y, z], position) = fields().map_err(damaged)?;
    let template = usize::try_from(template).ok();
    let template = template.and_then(|index| templates.get(index));
    let template = template.ok_or("the snapshot uses a template that it does not name")?;
    let id = i64::from(id);

    let contents = content.iter().filter(|child| child.as_form().is_some());
    if template.starts_with("object/cell/") {
        let inside = match (&within, u32::try_from(cell)) {
            (NodeCell::Of(building, _), Ok(cell)) => NodeCell::Of(*building, cell),
            _ => return Err("the snapshot has a cell outside of a building".into()),
        };
        for child in contents {
            read_node(child, templates, inside.clone(), found)?;
        }
        return Ok(());
    }
    if found.len() >= MAX_NODES {
        return Err(format!("the snapshot has more than {MAX_NODES} objects"));
    }
    found.push(Node {
        id,
        template: template.clone(),
        cell: within,
        position,
        yaw: 2.0 * y.atan2(w),
        tilted: x.abs() > 0.01 || z.abs() > 0.01,
    });
    for child in contents {
        read_node(child, templates, NodeCell::Of(id, 0), found)?;
    }
    Ok(())
}

/// Reads an `.ilf` interior layout.
pub fn read_interior(file: &[u8]) -> Read<Vec<Node>> {
    let root = IffNode::parse(file).map_err(damaged)?;
    let (_, content) = versioned(&root, &[b"INLY"])?;
    let nodes = content.iter().filter_map(IffNode::as_chunk);
    let nodes: Vec<_> = nodes.filter(|(tag, _)| *tag == b"NODE").collect();
    if nodes.len() > MAX_NODES {
        return Err(format!(
            "the layout has {} objects, and at most {MAX_NODES} are possible",
            nodes.len()
        ));
    }
    let read = |(index, data): (usize, &[u8])| -> Result<Node, CollisionError> {
        let mut data = LeCursor::new(data);
        let template = data.read_cstring()?;
        let cell = NodeCell::Named(data.read_cstring()?);
        let mut rows = [[0.0; 4]; 3];
        for number in rows.iter_mut().flatten() {
            *number = data.read_f32()?;
        }
        let [[_, _, zx, x], [_, up, _, y], [_, _, zz, z]] = rows;
        Ok(Node {
            id: index as i64,
            template,
            cell,
            position: Vec3::new(x, y, z),
            yaw: zx.atan2(zz),
            tilted: up < 0.999,
        })
    };
    let nodes = nodes
        .into_iter()
        .enumerate()
        .map(|(index, (_, data))| read((index, data)));
    nodes.collect::<Result<_, _>>().map_err(damaged)
}
