//! The groups and layers from which clients make the ground of a terrain.
//!
//! Clients read each of them without checking that it is complete, and close or read on in
//! something else if it is not. What they read is written down here for every version they know.
//! When they make the ground, they also trust that whatever is active in a layer finds its family,
//! and that roads and rivers have their heights.

use std::collections::BTreeSet;

use sg_collision::iff::{tag_str, IffNode, LeCursor};
use sg_collision::CollisionError;

use super::formats::{chunk_at, damaged, form_at, numbers, text, Read};

/// The numbers and texts at the start of a chunk, in the order that clients read them:
///
/// - `n`: a number of four bytes
/// - `b`: a single byte
/// - `s`: a text
/// - `t`: a text that clients have room for 100 bytes for, with the 0 at its end
/// - `m`: likewise, but they add `.msh` to it
/// - `T`: a text that they have room for 1000 bytes for
/// - `[…]`: a number, and then as many of what is in the brackets
/// - `o`: a number, and `(…)`: later, as many of what is in the parentheses
/// - `0` to `5`: the number of a family in the group at that place in [`GROUPS`]
/// - `!`: nothing, but clients look for the plants of the family 0
/// - `x`: a number that keeps clients from looking for any family, unless it is 0
/// - `p`: two numbers, for a point of a path that has heights
/// - `w`: a number, for how wide a road or river is
/// - `c`: any other number that places something, or says how high it is
/// - `h`: a number, for how high a road is at a point of its path
/// - `f`: a number that has clients use these, unless it is 0
///
/// What follows is no problem, since clients pass over it. Spaces have no meaning.
type Fields = &'static str;

/// The families of a group, each of which starts with these fields.
struct Group {
    name: &'static [u8; 4],
    family: &'static [u8; 4],
    /// Whether the fields are in a chunk `DATA` in a form. Otherwise, a family is just a chunk.
    in_form: bool,
    /// Whether the settings of some noise follow.
    noise: bool,
    /// Whether clients only look for a family if it is not the last one that they looked for. They
    /// start with -1 for that, and go on without anything if this is the number of a family.
    skips_last: bool,
    /// By version. Clients do not know those that are `None`.
    versions: &'static [Option<Fields>],
}

/// In the order that clients look for them. They do without any of them. Families start with their
/// number.
const GROUPS: [Group; 6] = [
    // What the ground is made of.
    Group {
        name: b"SGRP",
        family: b"SFAM",
        in_form: false,
        noise: false,
        skips_last: true,
        versions: &[
            Some("0 [t]"),
            Some("0 t bbb [tn]"),
            Some("0 t bbb n [tn]"),
            Some("0 t bbb nn [tn]"),
            Some("0 t bbb nn [tn]"),
            Some("0 t bbb nnn [tn]"),
            Some("0 TT bbb nn [Tn]"),
        ],
    },
    // Rocks and trees.
    Group {
        name: b"FGRP",
        family: b"FFAM",
        in_form: false,
        noise: false,
        skips_last: true,
        versions: &[
            None,
            Some("1 t bbb [mn]"),
            Some("1 t bbb nnn [mn]"),
            Some("1 t bbb nnn [tn]"),
            Some("1 t bbb n [tn]"),
            Some("1 t bbb n [t nnnn]"),
            Some("1 t bbb nn [t nnnn]"),
            Some("1 t bbb nn [t nnnnn]"),
            Some("1 t bbb nn [t nnnnnnnn]"),
        ],
    },
    // Grass.
    Group {
        name: b"RGRP",
        family: b"RFAM",
        in_form: false,
        noise: false,
        skips_last: true,
        versions: &[
            Some("2 t bbb [t nnnn]"),
            Some("2 t bbb n [t nnnn]"),
            Some("2 t bbb n [t nnnnnnn]"),
            Some("2 t bbb n [t nnnnnnnnn]"),
            Some("2 t bbb n [t nnnnnnnnnnnn]"),
        ],
    },
    // Rows of the environment table.
    Group {
        name: b"EGRP",
        family: b"EFAM",
        in_form: true,
        noise: false,
        skips_last: true,
        versions: &[Some("3 s bbb n"), Some("3 s bbb n"), Some("3 s bbb n")],
    },
    // Noise that layers can share.
    Group {
        name: b"MGRP",
        family: b"MFAM",
        in_form: true,
        noise: true,
        skips_last: true,
        versions: &[Some("4 s")],
    },
    // Pictures. Clients know this group by the same name as the one before.
    Group {
        name: b"MGRP",
        family: b"MFAM",
        in_form: true,
        noise: false,
        skips_last: false,
        versions: &[Some("5 ss")],
    },
];

const LAYERS: &[u8; 4] = b"LYRS";
const LAYER: &[u8; 4] = b"LAYR";
/// By version.
const NOISE: [Fields; 2] = ["nnnnn nnnnn n", "nnnnn nnnnnnn n"];
/// What a layer and everything in it has in common, by version: whether it counts, and its name.
const HEADER: [Fields; 2] = ["n t bbb", "n t"];

/// What follows the header of something in a layer.
enum Content {
    /// A chunk `DATA`.
    Data(Fields),
    /// A chunk `PARM` in a form `DATA`.
    Parameters(Fields),
    /// The same after the settings of some noise.
    Noise(Fields),
    /// A chunk `DATA` in a form `DATA`.
    Path(Fields),
    /// The same after the heights between the points of the path, which clients do without.
    PathWithHeights(Fields),
}

/// What clients read in something that a layer consists of, by version. `None` if they do not know
/// it.
fn content_of(kind: &[u8; 4]) -> Option<&'static [Content]> {
    use Content::{Data, Noise, Parameters, Path, PathWithHeights};
    Some(match kind {
        // Where a layer is: in a circle, rectangle or polygon, or along a line.
        b"BCIR" => &[Data("nnn"), Data("nnnn"), Data("nnnnn")],
        b"BREC" => &[
            Data("nnnn"),
            Data("nnnnn"),
            Data("nnnnnn"),
            Data("nnnnnn nnnn s"),
            Data("nnnnnn nnnn s n"),
        ],
        b"BPOL" => &[
            // The corners take up the rest of the first five.
            Data(""),
            Data("n"),
            Data("nn"),
            Data("nn nn s"),
            Data("nn nnn s"),
            Data("[nn] nn nnn s"),
            Data("[nn] nn nnnn s"),
            Data("[nn] nn nnnn s"),
        ],
        b"BPLN" => &[
            Data("nnn"),
            Data("[nn] nnn"),
            Data("[nn] [n] nnnn"),
            Data("[nn] nnn"),
        ],
        // On which ground it is: by height, noise, picture, slope, direction and material.
        b"FHGT" => &[Data("nn"), Data("nnn"), Data("nnnn")],
        b"FFRA" => &[
            Data("nn nnn nn"),
            Data("nnn on [nnn] n (nn) n"),
            Data("nnnn on [nnn] n (nn) n"),
            Data("nnnnn on [nnn] n (nn) n"),
            Noise("nnnnn"),
            Parameters("4nnnnn"),
        ],
        b"FBIT" => &[Parameters("5nnnn"), Parameters("5nnnnn")],
        b"FSLP" => &[Data("nn"), Data("nnn"), Data("nnnn")],
        b"FDIR" => &[Data("nnnn")],
        b"FSHD" => &[Data("n")],
        // What it does there: to the environment, height, colour, material and plants.
        b"AENV" => &[Data("3nn")],
        b"AHTR" => &[Data("nn"), Data("nn"), Data("nn"), Noise("nnn"), Data("nn")],
        b"AHCN" => &[Data("nn")],
        b"AHFR" => &[
            Data("nnn nnn"),
            Data("nn on [nnn] n (nn) n"),
            Noise("nn"),
            Parameters("4nn"),
        ],
        b"ACCN" => &[Data("n bbb")],
        b"ACRH" => &[Data("nnn s")],
        b"ACRF" => &[Noise("n s"), Parameters("4n s")],
        b"ASCN" => &[Data("0"), Data("0nn")],
        b"ASRP" => &[Data("n0"), Data("n0nn")],
        b"AFCN" | b"AFSC" | b"AFSN" => {
            &[Data("!"), Data("1"), Data("1n"), Data("1nx"), Data("1nxnn")]
        }
        b"ARCN" | b"AFDN" | b"AFDF" => &[Data("2"), Data("2nx"), Data("2nxnn")],
        b"AEXC" => &[Data("")],
        b"APAS" => &[Data("bn")],
        // Water, rivers and roads. Clients pass over the heights of the first, and make do without
        // the family of any.
        b"ARIB" => &[
            PathWithHeights("[cc] wnn s"),
            PathWithHeights("[cc] wnnnn s"),
            PathWithHeights("[cc] wnnnn s n"),
            Path("[ccc] wnnn s n"),
            Path("[ccc] wnnc s n"),
            Path("[ccc] wnnc nnn s n"),
        ],
        b"ARIV" => &[
            PathWithHeights("pp wnnn"),
            PathWithHeights("pp wnnn cnn s"),
            PathWithHeights("pp wnnn cnncn s"),
            PathWithHeights("pp wnnnn cnncn s"),
            PathWithHeights("[p] wnnnn cnncn s"),
            PathWithHeights("[p] wnnnn cnnccn s"),
            PathWithHeights("[p] wnnnn cnnccn s n"),
        ],
        b"AROA" => &[
            Data(""),
            Data("ppw"),
            PathWithHeights("ppw"),
            PathWithHeights("ppw nnn"),
            PathWithHeights("[p] wnnn"),
            PathWithHeights("[p] wnnn nn"),
            PathWithHeights("[p] [h] wnnn nn f"),
        ],
        _ => return None,
    })
}

/// What clients make the ground with, besides the layers.
struct Setting {
    /// The numbers of the families in each of [`GROUPS`].
    families: [BTreeSet<i32>; GROUPS.len()],
    poles: Poles,
    /// What is active so far.
    stretches: Vec<Stretch>,
}

/// A place on the map: x and z.
type Place = [f32; 2];

fn square_between(a: Place, b: Place) -> f32 {
    (a[0] - b[0]) * (a[0] - b[0]) + (a[1] - b[1]) * (a[1] - b[1])
}

/// The places that clients make the ground at: a square grid from the middle of the map on.
#[derive(Clone, Copy)]
pub struct Poles {
    /// How far apart they are.
    apart: f32,
    /// Whether they are exactly on the grid. Otherwise, clients round where they are in each chunk.
    is_exact: bool,
}

impl Poles {
    /// Clients can tell so many of them apart in every direction.
    const MOST: f64 = (1 << 17) as f64;

    /// There are two along each side of a tile.
    pub fn new(chunk_width: f32, tiles_per_chunk: i32) -> Self {
        let apart = chunk_width / tiles_per_chunk as f32 * 0.5;
        // All that are less than `MOST` away are exact if so many digits are left for that.
        let has_room = apart.is_normal() && apart > 0.0 && apart.to_bits() & 0x1_FFFF == 0;
        let is_exact =
            f64::from(apart) * f64::from(tiles_per_chunk) * 2.0 == f64::from(chunk_width);
        Self {
            apart,
            is_exact: has_room && is_exact,
        }
    }
}

/// A part of a path between two of its points, and how wide the path is.
#[derive(Clone, Debug, PartialEq)]
struct Part {
    from: Place,
    to: Place,
    width: f32,
}

impl Part {
    /// The place at a share of the way, rounded as by clients.
    fn at(&self, share: f32) -> Place {
        [0, 1].map(|axis| (self.to[axis] - self.from[axis]) * share + self.from[axis])
    }

    /// Whether the nearest place on this part to any pole is no higher in x or z than `lowest`, other
    /// than at a point of the path. Neither end is below `lowest`, but clients round the place. The
    /// further from the middle of the map, the more they do, and not the same for x and z.
    fn touches(&self, axis: usize, lowest: f32, poles: Poles) -> bool {
        let (from, to) = (self.from, self.to);
        let end = if from[axis] < to[axis] { from } else { to };
        let reach = f64::from(self.width).abs() / 2.0;
        let grid = poles.is_exact.then_some(f64::from(poles.apart));
        let grid = grid.filter(|apart| {
            let farthest = end.map(|place| f64::from(place).abs() + reach + apart * 4.0);
            farthest.iter().all(|far| *far < apart * Poles::MOST)
        });
        let Some(apart) = grid else {
            return self.can_touch(axis, lowest);
        };
        // The poles that this end is nearest to are along a line across the path. Rounding makes
        // less of a difference than the distance between two poles.
        let ahead = [0, 1].map(|axis| f64::from(to[axis]) - f64::from(from[axis]));
        let (long, short) = if ahead[0].abs() >= ahead[1].abs() {
            (0, 1)
        } else {
            (1, 0)
        };
        let [end_long, end_short] = [end[long], end[short]].map(f64::from);
        let lean = ahead[short] / ahead[long];
        let first = ((end_short - reach) / apart).floor() as i64;
        let last = ((end_short + reach) / apart).ceil() as i64;
        let mut near = (first..=last).flat_map(|row| {
            let row = row as f64 * apart;
            let column = ((end_long - (row - end_short) * lean) / apart).floor() as i64;
            (column - 1..=column + 2).map(move |column| {
                let mut pole = [0.0; 2];
                pole[long] = (column as f64 * apart) as f32;
                pole[short] = row as f32;
                pole
            })
        });
        near.any(|pole| self.touches_from(pole, axis, lowest))
    }

    /// The same for a single pole. This has to round everything just as clients do.
    fn touches_from(&self, pole: Place, axis: usize, lowest: f32) -> bool {
        let (from, to) = (self.from, self.to);
        let share = ((pole[0] - from[0]) * (to[0] - from[0])
            + (pole[1] - from[1]) * (to[1] - from[1]))
            / square_between(to, from);
        let place = self.at(share);
        let square = square_between(pole, place);
        let half = self.width * 0.5;
        (0.0..=1.0).contains(&share)
            && place[axis] <= lowest
            && square < half * half
            && square < square_between(pole, from)
            && square < square_between(pole, to)
    }

    /// Whether [`touches`](Self::touches) holds for a pole anywhere.
    fn can_touch(&self, axis: usize, lowest: f32) -> bool {
        let is_lowest = |share: u32| self.at(f32::from_bits(share))[axis] <= lowest;
        // The bits of a share are in the same order as the shares.
        let (start, end) = (0.0_f32.to_bits(), 1.0_f32.to_bits());
        let (point, mut last, mut beyond) = match self.from[axis] < self.to[axis] {
            true => (self.from, start, end),
            false => (self.to, end, start),
        };
        if !is_lowest(last) {
            return false;
        }
        let ends_at_point = self.at(f32::from_bits(last)) == point;
        while last.abs_diff(beyond) > 1 {
            let middle = (last + beyond) / 2;
            if is_lowest(middle) {
                last = middle;
            } else {
                beyond = middle;
            }
        }
        !ends_at_point || self.at(f32::from_bits(last)) != point
    }
}

/// The first and last of the places with heights along a part of a path.
struct Places {
    first: Place,
    last: Place,
}

impl Places {
    /// Which of x and z clients go by, as these places are further apart in it, and the lowest there.
    fn lowest(&self) -> (usize, f32) {
        let [x, z] = [0, 1].map(|axis| (self.first[axis] - self.last[axis]).abs());
        let axis = usize::from(x < z);
        (axis, self.first[axis].min(self.last[axis]))
    }

    /// Whether clients find a height everywhere between two points of a path.
    ///
    /// From the [lowest](Self::lowest) place on, they take the first that is not below where they
    /// look, and divide by how far that is from the one before. At the lowest and below, there is
    /// none before, and they divide 0 by 0. Beyond the highest, they take the height there.
    fn reach_along(&self, part: &Part, poles: Poles) -> bool {
        let (from, to) = (part.from, part.to);
        // They never look between two points at the same place.
        if from == to {
            return true;
        }
        let (axis, lowest) = self.lowest();
        let start = from[axis].min(to[axis]);
        // At a point itself, they take the height of that. A path that hardly goes along the axis
        // would be at the lowest for longer.
        let path = [0, 1].map(|axis| (from[axis] - to[axis]).abs());
        let is_past = lowest < start || (lowest == start && path[axis] >= path[1 - axis]);
        self.first != self.last && is_past && !part.touches(axis, lowest, poles)
    }
}

/// A part of a path along which clients look for heights.
#[derive(Clone, Debug, PartialEq)]
struct Stretch {
    part: Part,
    /// Where the heights start, as in [`Places::lowest`].
    axis: usize,
    lowest: f32,
}

/// The active roads and rivers of a terrain that have heights between their points.
#[derive(Clone, Debug, PartialEq)]
pub struct Paths {
    stretches: Vec<Stretch>,
    /// How far apart the poles of the ground are.
    apart: f32,
}

impl Paths {
    pub fn none() -> Self {
        Self {
            stretches: Vec::new(),
            apart: 1.0,
        }
    }

    /// Whether clients find all heights that they look for to put a building at a place.
    ///
    /// For that, they make a small piece of ground with a pole at the building, wherever the grid is.
    /// The poles around it count as well, since filters go by how steep it is between them. Clients
    /// start a few poles further down and go on from there, which rounds the place of the building.
    pub fn have_heights_around(&self, building: Place) -> bool {
        // Game servers start at the building, clients 2 poles before it, and 3 for old terrains.
        let mut poles = [0_u8, 2, 3].into_iter().flat_map(|before| {
            let place = move |start: f32, pole: u8| {
                start - f32::from(before) * self.apart + f32::from(pole) * self.apart
            };
            let count = 2 + 2 * before;
            let columns = (0..count).map(move |column| place(building[0], column));
            columns.flat_map(move |x| (0..count).map(move |row| [x, place(building[1], row)]))
        });
        poles.all(|pole| {
            let mut stretches = self.stretches.iter();
            !stretches.any(|Stretch { part, axis, lowest }| part.touches_from(pole, *axis, *lowest))
        })
    }
}

/// What clients keep of the fields that they read.
#[derive(Default)]
struct Found {
    /// The last number that an `o` stands for.
    later: i32,
    /// Each with the place of its group in [`GROUPS`].
    families: Vec<(usize, i32)>,
    /// The points of a path, how wide it is, and the heights of those points that have one.
    points: Vec<Place>,
    width: f32,
    heights: Vec<f32>,
    has_fixed_heights: bool,
    /// Whether any place, width or height is not a number, other than `heights`.
    is_nowhere: bool,
    /// The places with heights between every two points in turn.
    between: Vec<Option<Places>>,
}

impl Found {
    /// Checks what clients take for granted once they make the ground with it.
    fn check_use(&self, setting: &mut Setting) -> Read<()> {
        let families = &setting.families;
        let mut used = self.families.iter();
        if let Some((group, family)) = used.find(|(group, id)| !families[*group].contains(id)) {
            let group = tag_str(GROUPS[*group].name);
            return Err(format!(
                "the terrain is incomplete: clients close without the family {family} in `{group}`"
            ));
        }
        let mut used = self.families.iter();
        if let Some((group, _)) = used.find(|(group, id)| *id == -1 && GROUPS[*group].skips_last) {
            let group = tag_str(GROUPS[*group].name);
            return Err(format!(
                "the terrain uses the family -1 in `{group}`, and clients never look for that one"
            ));
        }
        let is_number = |height: &f32| height.is_finite();
        if self.is_nowhere || (self.has_fixed_heights && !self.heights.iter().all(is_number)) {
            return Err(
                "the terrain has a road, river or water with a place, width or height that is not a \
                 number"
                    .into(),
            );
        }
        if self.has_fixed_heights && self.heights.len() != self.points.len() {
            return Err(format!(
                "the terrain has a road with {} points and {} heights, and clients close without \
                 one for each",
                self.points.len(),
                self.heights.len()
            ));
        }
        // Without any of these, clients take 0. Otherwise, they look for one at every point, the
        // last of all at the last, and between the points.
        let parts = self.points.windows(2).enumerate();
        let stretches = parts.map(|(part, ends)| {
            let places = self.between.get(part)?.as_ref()?;
            let part = Part {
                from: ends[0],
                to: ends[1],
                width: self.width,
            };
            let (axis, lowest) = places.lowest();
            let reach = places.reach_along(&part, setting.poles);
            reach.then_some(Stretch { part, axis, lowest })
        });
        let stretches: Option<Vec<Stretch>> = stretches.collect();
        let stretches = stretches.filter(|_| self.points.len() != 1);
        if !self.between.is_empty() {
            setting.stretches.extend(stretches.ok_or(
                "the terrain has a road or river without the heights that clients look for between \
                 its points",
            )?);
        }
        Ok(())
    }
}

/// Checks what is in the version of a `TGEN`, in a terrain with these poles, and returns its paths.
pub fn check(generator: &[IffNode], poles: Poles) -> Read<Paths> {
    let mut rest = generator;
    // Clients pass over a group that is not the next thing in the file.
    let mut next = |name: &[u8; 4]| {
        let (first, after) = rest.split_first()?;
        let (_, content) = first.as_form().filter(|(kind, _)| *kind == name)?;
        rest = after;
        Some(content)
    };
    let mut setting = Setting {
        families: Default::default(),
        poles,
        stretches: Vec::new(),
    };
    for (group, families) in GROUPS.iter().zip(&mut setting.families) {
        if let Some(content) = next(group.name) {
            let checked = check_group(group, content);
            *families = checked.map_err(|error| within(group.name, &error))?;
        }
    }
    for layer in next(LAYERS).unwrap_or_default() {
        check_layer(layer, true, &mut setting).map_err(|error| within(LAYERS, &error))?;
    }
    // Clients never get to what follows something that they do not expect.
    let is_known = |name: &[u8; 4]| name == LAYERS || GROUPS.iter().any(|group| group.name == name);
    let mut missed = rest.iter().filter_map(IffNode::as_form);
    if let Some((name, _)) = missed.find(|(name, _)| is_known(name)) {
        let name = tag_str(name);
        return Err(format!(
            "clients never get to `{name}` in the terrain, since they do not expect what is before it"
        ));
    }
    Ok(Paths {
        stretches: setting.stretches,
        apart: poles.apart,
    })
}

/// Adds where in the terrain something is wrong.
fn within(place: &[u8; 4], error: &str) -> String {
    format!("{error} (in `{}`)", tag_str(place))
}

fn unknown_version(name: &[u8; 4]) -> String {
    let name = tag_str(name);
    format!("the terrain has a version of `{name}` that clients do not know")
}

/// Something with a version of its own: the number of that, and what is in it.
fn versioned<'a>(name: &[u8; 4], content: &'a [IffNode]) -> Read<(usize, &'a [IffNode])> {
    let version = content.first().and_then(IffNode::as_form);
    let known = version.and_then(|(version, content)| {
        let digits = std::str::from_utf8(version).ok()?;
        let digits = digits.bytes().all(|b| b.is_ascii_digit()).then_some(digits);
        Some((digits?.parse().ok()?, content))
    });
    known.ok_or_else(|| unknown_version(name))
}

/// Checks a group, and returns the numbers of its families.
fn check_group(group: &Group, content: &[IffNode]) -> Read<BTreeSet<i32>> {
    let (version, families) = versioned(group.name, content)?;
    let fields = group.versions.get(version).copied().flatten();
    let fields = fields.ok_or_else(|| unknown_version(group.name))?;
    let mut numbers = BTreeSet::new();
    for place in 0..families.len() {
        let found = if group.in_form {
            let family = form_at(families, place, group.family)?;
            let checked = check_chunk(family, 0, b"DATA", fields).and_then(|found| {
                if group.noise {
                    check_noise(family, 1)?;
                }
                Ok(found)
            });
            checked.map_err(|error| within(group.family, &error))?
        } else {
            check_fields(chunk_at(families, place, group.family)?, fields)?
        };
        numbers.extend(found.families.into_iter().map(|(_, number)| number));
    }
    // Older layers bring their own noise, and clients use a family for it that has the same.
    if group.noise && numbers.contains(&-1) {
        return Err(
            "the terrain has noise in the family -1, and clients never look for that".into(),
        );
    }
    Ok(numbers)
}

/// The settings of some noise.
fn check_noise(nodes: &[IffNode], place: usize) -> Read<()> {
    let (version, content) = versioned(b"MFRC", form_at(nodes, place, b"MFRC")?)?;
    let fields = NOISE.get(version).ok_or_else(|| unknown_version(b"MFRC"))?;
    check_chunk(content, 0, b"DATA", fields).map(drop)
}

/// The heights along a path: a single list, or one for each part of it. Clients read as many as
/// there are. This returns the places of each list, or `None` if it has none or not all are numbers.
fn check_heights(name: &[u8; 4], content: &[IffNode]) -> Read<Vec<Option<Places>>> {
    let ends = |mut heights: LeCursor| {
        let place = || -> Result<[f32; 3], CollisionError> {
            Ok([
                heights.read_f32()?,
                heights.read_f32()?,
                heights.read_f32()?,
            ])
        };
        let places: Vec<[f32; 3]> = std::iter::repeat_with(place)
            .map_while(Result::ok)
            .collect();
        let is_finite = places
            .as_flattened()
            .iter()
            .all(|number| number.is_finite());
        let ([x0, _, z0], [x1, _, z1]) = (*places.first()?, *places.last()?);
        is_finite.then_some(Places {
            first: [x0, z0],
            last: [x1, z1],
        })
    };
    if let Ok(heights) = chunk_at(content, 0, b"0000") {
        return Ok(vec![ends(heights)]);
    }
    let (1, parts) = versioned(name, content)? else {
        return Err(unknown_version(name));
    };
    let heights = (0..parts.len()).map(|place| chunk_at(parts, place, b"SGMT").map(ends));
    heights.collect()
}

/// A layer, or anything that is in one. Clients pass over all that is in one that is not active.
fn check_layer(node: &IffNode, is_active: bool, setting: &mut Setting) -> Read<()> {
    let (_, content) = node
        .as_form()
        .filter(|(kind, _)| *kind == LAYER)
        .ok_or("the terrain has something else in the place of a layer")?;
    let (version, parts) = versioned(LAYER, content)?;
    let settings = match version {
        // These have their settings, and what is in them, one level further down.
        0 => {
            let is_active = check_header(parts)? && is_active;
            for place in 1..parts.len() {
                check_action(form_at(parts, place, b"ACTN")?, is_active, setting)?;
            }
            return Ok(());
        }
        1 => "nn",
        2 => "nnn",
        3 => "nnn s",
        4 => "nnnn s",
        _ => return Err(unknown_version(LAYER)),
    };
    let is_active = check_header(parts)? && is_active;
    check_chunk(parts, 1, b"ADTA", settings)?;
    let mut items = parts[2..].iter();
    items.try_for_each(|item| check_item(item, is_active, setting))
}

fn check_action(content: &[IffNode], is_active: bool, setting: &mut Setting) -> Read<()> {
    let (version, parts) = versioned(b"ACTN", content)?;
    let settings = [None, Some("n"), Some("nn")];
    let settings = settings.get(version);
    let settings = settings.ok_or_else(|| unknown_version(b"ACTN"))?;
    let is_active = check_header(parts)? && is_active;
    if let Some(settings) = settings {
        check_chunk(parts, 1, b"ADTA", settings)?;
    }
    let mut items = parts[1 + usize::from(settings.is_some())..].iter();
    items.try_for_each(|item| check_item(item, is_active, setting))
}

/// Something that a layer consists of, which can be another layer.
fn check_item(node: &IffNode, is_active: bool, setting: &mut Setting) -> Read<()> {
    let kind = node.as_form().filter(|(kind, _)| *kind != LAYER);
    let Some((kind, content)) = kind else {
        return check_layer(node, is_active, setting);
    };
    // After something that clients once knew, they lose count of what is in the layer.
    let versions = content_of(kind).ok_or_else(|| {
        let kind = tag_str(kind);
        format!("the terrain has a `{kind}` in a layer, which clients do not know")
    })?;
    let checked = versioned(kind, content).and_then(|(version, parts)| {
        let content = versions.get(version);
        let content = content.ok_or_else(|| unknown_version(kind))?;
        let is_active = check_header(parts)? && is_active;
        let found = check_content(parts, content)?;
        match is_active {
            true => found.check_use(setting),
            false => Ok(()),
        }
    });
    checked.map_err(|error| within(kind, &error))
}

/// Checks the header of something, and returns whether it is active.
fn check_header(parts: &[IffNode]) -> Read<bool> {
    let (version, header) = versioned(b"IHDR", form_at(parts, 0, b"IHDR")?)?;
    let fields = HEADER.get(version);
    let fields = fields.ok_or_else(|| unknown_version(b"IHDR"))?;
    check_chunk(header, 0, b"DATA", fields)?;
    Ok(chunk_at(header, 0, b"DATA")?.read_i32().map_err(damaged)? != 0)
}

/// What follows the header.
fn check_content(parts: &[IffNode], content: &Content) -> Read<Found> {
    let form = || form_at(parts, 1, b"DATA");
    match content {
        Content::Data(fields) => check_chunk(parts, 1, b"DATA", fields),
        Content::Parameters(fields) => check_chunk(form()?, 0, b"PARM", fields),
        Content::Noise(fields) => {
            let form = form()?;
            check_noise(form, 0)?;
            check_chunk(form, 1, b"PARM", fields)
        }
        Content::Path(fields) => check_chunk(form()?, 0, b"DATA", fields),
        Content::PathWithHeights(fields) => {
            let form = form()?;
            let heights = form.first().and_then(IffNode::as_form);
            let heights = heights.filter(|(name, _)| [b"HDTA", b"ROAD"].contains(name));
            let place = usize::from(heights.is_some());
            let between = heights.map(|(name, heights)| check_heights(name, heights));
            Ok(Found {
                between: between.transpose()?.unwrap_or_default(),
                ..check_chunk(form, place, b"DATA", fields)?
            })
        }
    }
}

fn check_chunk(nodes: &[IffNode], place: usize, name: &[u8; 4], fields: Fields) -> Read<Found> {
    check_fields(chunk_at(nodes, place, name)?, fields)
}

fn check_fields(mut data: LeCursor, fields: Fields) -> Read<Found> {
    let mut found = Found::default();
    read_fields(&mut data, fields, &mut found)?;
    Ok(found)
}

/// Passes over these fields, and adds what clients keep of them.
fn read_fields(data: &mut LeCursor, fields: &str, found: &mut Found) -> Read<()> {
    let mut rest = fields;
    while let Some(field) = rest.chars().next() {
        rest = &rest[1..];
        match field {
            ' ' => {}
            'n' => numbers(data, 1)?,
            'b' => drop(data.read_u8().map_err(damaged)?),
            'o' => found.later = data.read_i32().map_err(damaged)?,
            '0'..='5' => {
                let group = usize::from(field as u8 - b'0');
                let family = data.read_i32().map_err(damaged)?;
                found.families.push((group, family));
            }
            '!' => found.families.push((1, 0)),
            'x' => {
                if data.read_i32().map_err(damaged)? != 0 {
                    found.families.clear();
                }
            }
            'p' => {
                let point = [placed(data, found)?, placed(data, found)?];
                found.points.push(point);
            }
            'w' => found.width = placed(data, found)?,
            'c' => drop(placed(data, found)?),
            'h' => found.heights.push(data.read_f32().map_err(damaged)?),
            'f' => found.has_fixed_heights = data.read_i32().map_err(damaged)? != 0,
            's' => drop(text(data)?),
            't' => short_text(data, 100)?,
            'm' => short_text(data, 100 - ".msh".len())?,
            'T' => short_text(data, 1000)?,
            '[' | '(' => {
                let end = if field == '[' { ']' } else { ')' };
                let (repeated, after) = rest.split_once(end).expect("the brackets are closed");
                rest = after;
                let count = match field {
                    '[' => data.read_i32().map_err(damaged)?,
                    _ => found.later,
                };
                // Clients take a number below 0 for none.
                for _ in 0..count {
                    read_fields(data, repeated, found)?;
                }
            }
            _ => unreachable!("no field is written as `{field}`"),
        }
    }
    Ok(())
}

/// A number that places something, which has to be one if clients use it.
fn placed(data: &mut LeCursor, found: &mut Found) -> Read<f32> {
    let number = data.read_f32().map_err(damaged)?;
    found.is_nowhere |= !number.is_finite();
    Ok(number)
}

/// Passes over a text that clients have room for so many bytes for. Any more than that would end up
/// in something else.
fn short_text(data: &mut LeCursor, room: usize) -> Read<()> {
    if text(data)?.len() >= room {
        return Err("the terrain has a name that is too long for clients".into());
    }
    Ok(())
}
