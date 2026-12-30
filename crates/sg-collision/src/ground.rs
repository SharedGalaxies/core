//! The ground outdoors, as a grid of heights.
//!
//! The heights of a terrain file follow from layers of noise that only a game engine evaluates. A
//! game client or server samples them once; [`Ground`] is what comes of that.

use crate::Vec3;

/// 4-byte file signature of `.sgground` files.
pub const SGGROUND_MAGIC: &[u8; 4] = b"SGGR";
/// Current format version of `.sgground` files.
pub const SGGROUND_VERSION: u16 = 1;

/// Most samples in one grid: 4 km by 4 km at 2 m.
const MAX_SAMPLES: u64 = 2001 * 2001;
/// Least metres between two samples. Positions far out on a map are hardly more exact than that.
const MIN_SPACING: f32 = 0.01;
/// How far from the middle of the map ground may be, in metres. Maps of the game reach 8 km.
const MAX_REACH: f32 = 100_000.0;
const HEADER_BYTES: usize = 4 + 2 + 4;
/// Origin, spacing, columns and rows.
const LAYOUT_BYTES: usize = 5 * 4;

/// Why a file or a list of samples is not a [`Ground`].
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum GroundError {
    #[error("not a ground file: it starts differently")]
    NotGround,
    #[error("ground files of version {0} are not supported, only {SGGROUND_VERSION}")]
    Version(u16),
    #[error("the ground file is damaged: {0}")]
    Damaged(&'static str),
    #[error("the ground needs at least 2 by 2 samples")]
    TooSmall,
    #[error("the ground has more than {MAX_SAMPLES} samples; use a wider spacing")]
    TooLarge,
    #[error(
        "the heights, corner and spacing of the ground must be finite, and the spacing positive"
    )]
    NotFinite,
    #[error("the samples are {0:e} m apart; they need at least {MIN_SPACING} m")]
    TooFine(f32),
    #[error("the ground reaches further than {MAX_REACH} m from the middle of the map")]
    TooFar,
    #[error("line {line}: expected `x z height`, with a 1 after it where nobody can walk, found `{found}`")]
    Line { line: usize, found: String },
    #[error("the samples do not form a grid with equal spacing: {0}")]
    NotAGrid(String),
}

/// A rectangle on the map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    /// The lowest x and z.
    pub min: [f32; 2],
    /// The highest x and z.
    pub max: [f32; 2],
}

impl Area {
    pub fn contains(&self, x: f32, z: f32) -> bool {
        (self.min[0]..=self.max[0]).contains(&x) && (self.min[1]..=self.max[1]).contains(&z)
    }

    pub fn contains_area(&self, other: &Area) -> bool {
        let [[x0, z0], [x1, z1]] = [other.min, other.max];
        self.contains(x0, z0) && self.contains(x1, z1)
    }
}

/// The heights of a rectangle of ground.
#[derive(Debug, Clone, PartialEq)]
pub struct Ground {
    min_x: f32,
    min_z: f32,
    spacing: f32,
    columns: u32,
    rows: u32,
    /// Row by row from the lowest z, each from the lowest x.
    heights: Vec<f32>,
    /// The squares between samples that nobody can walk on, row by row.
    blocked: Vec<bool>,
    /// Where visitors may go. Nothing beyond the samples counts.
    pub area: Area,
    /// The height of the water, where the ground is lower than that.
    pub water: Option<f32>,
    /// How steep the ground may be to walk up, as metres of height for each metre of way.
    pub max_slope: Option<f32>,
}

/// A part of a way, as how far along it the part starts and ends, from 0 to 1.
pub(crate) type Part = (f64, f64);

/// Shorter parts of a way do not count.
const SLIVER: f64 = 1e-9;

/// The parts that a part of a way has between these places on it, in any order.
pub(crate) fn split((first, last): Part, cuts: impl IntoIterator<Item = f64>) -> Vec<Part> {
    let within = cuts.into_iter().filter(|cut| first < *cut && *cut < last);
    let mut ends: Vec<f64> = within.chain([first, last]).collect();
    ends.sort_by(f64::total_cmp);
    let parts = ends.windows(2).map(|ends| (ends[0], ends[1]));
    parts.filter(|part| part.1 - part.0 > SLIVER).collect()
}

pub(crate) fn middle((first, last): Part) -> f64 {
    (first + last) / 2.0
}

/// A height that changes along a way: `bend * t * t + rise * t + start` at `t`.
///
/// Over a square whose corners are not in one plane, a straight way goes along a parabola.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Curve {
    pub bend: f64,
    pub rise: f64,
    pub start: f64,
}

impl Curve {
    pub fn level(height: f64) -> Self {
        Self::straight(height, height)
    }

    /// From one height at 0 to another one at 1.
    pub fn straight(from: f64, to: f64) -> Self {
        Self {
            bend: 0.0,
            rise: to - from,
            start: from,
        }
    }

    pub fn at(&self, t: f64) -> f64 {
        (self.bend * t + self.rise) * t + self.start
    }

    /// How far it is above another one.
    pub fn above(&self, other: &Self) -> Self {
        Self {
            bend: self.bend - other.bend,
            rise: self.rise - other.rise,
            start: self.start - other.start,
        }
    }

    /// Where it is 0. Any that are missing are not finite numbers.
    pub fn zeros(&self) -> impl Iterator<Item = f64> {
        let Self { bend, rise, start } = *self;
        let root = (rise * rise - 4.0 * bend * start).sqrt();
        // Adds numbers of the same sign, so that hardly any bend is no problem.
        let sum = -(rise + root.copysign(rise)) / 2.0;
        let zeros = [sum / bend, start / sum].into_iter();
        zeros.filter(|zero| zero.is_finite())
    }

    /// Its highest or lowest place, if it has one.
    pub fn turn(&self) -> impl Iterator<Item = f64> {
        let slope = Self {
            bend: 0.0,
            rise: 2.0 * self.bend,
            start: self.rise,
        };
        slope.zeros()
    }
}

/// A part of a straight way that lies in one square, and in which the ground only rises or only
/// falls, and is either only above or only below the water.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Stretch {
    pub part: Part,
    pub blocked: bool,
    /// The height of the ground along the whole way. It holds for this part.
    pub ground: Curve,
    /// Whether the ground is below the water.
    pub submerged: bool,
    /// Between them, the ground is nowhere steeper than at the steeper one.
    pub ends: [StretchEnd; 2],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StretchEnd {
    /// How steep the ground is in its steepest direction, as metres of height for each metre.
    pub steepness: f64,
    /// The same in the direction of the way. Negative downhill.
    pub climb: f64,
}

/// The height in a square with these [corners](Ground::corners), at a place in it from 0 to 1.
fn height_in([near, right, far, across]: [f64; 4], u: f64, v: f64) -> f64 {
    (near * (1.0 - u) + right * u) * (1.0 - v) + (far * (1.0 - u) + across * u) * v
}

impl Ground {
    pub fn new(
        [min_x, min_z]: [f32; 2],
        spacing: f32,
        columns: u32,
        rows: u32,
        heights: Vec<f32>,
    ) -> Result<Self, GroundError> {
        if columns < 2 || rows < 2 {
            return Err(GroundError::TooSmall);
        }
        let samples = u64::from(columns) * u64::from(rows);
        if samples > MAX_SAMPLES {
            return Err(GroundError::TooLarge);
        }
        if heights.len() as u64 != samples {
            return Err(GroundError::Damaged("it has another number of heights"));
        }
        let numbers = [min_x, min_z, spacing];
        if !numbers.iter().chain(&heights).all(|n| n.is_finite()) || spacing <= 0.0 {
            return Err(GroundError::NotFinite);
        }
        if spacing < MIN_SPACING {
            return Err(GroundError::TooFine(spacing));
        }
        let width = (columns - 1) as f32 * spacing;
        let depth = (rows - 1) as f32 * spacing;
        let area = Area {
            min: [min_x, min_z],
            max: [min_x + width, min_z + depth],
        };
        let corners = area.min.iter().chain(&area.max);
        if corners.into_iter().any(|corner| corner.abs() > MAX_REACH) {
            return Err(GroundError::TooFar);
        }
        Ok(Self {
            min_x,
            min_z,
            spacing,
            columns,
            rows,
            heights,
            area,
            blocked: vec![false; (columns as usize - 1) * (rows as usize - 1)],
            water: None,
            max_slope: None,
        })
    }

    /// Level ground.
    pub fn flat(area: Area, height: f32) -> Result<Self, GroundError> {
        let Area { min, max } = area;
        let (width, depth) = (max[0] - min[0], max[1] - min[1]);
        if !(width > 0.0 && depth > 0.0 && width.is_finite() && depth.is_finite()) {
            return Err(GroundError::TooSmall);
        }
        // One square per side would need equal sides.
        let spacing = width.min(depth);
        if spacing < MIN_SPACING {
            return Err(GroundError::TooFine(spacing));
        }
        let samples = |length: f32| (f64::from(length) / f64::from(spacing)).ceil() + 1.0;
        let (columns, rows) = (samples(width), samples(depth));
        if columns * rows > MAX_SAMPLES as f64 {
            return Err(GroundError::TooLarge);
        }
        let heights = vec![height; (columns * rows) as usize];
        let ground = Self::new(min, spacing, columns as u32, rows as u32, heights)?;
        Ok(Self { area, ..ground })
    }

    /// Reads samples of a regular grid in any order, one `x z height` per line. A fourth column
    /// that is not 0 marks ground that nobody can walk on. `#` starts a comment.
    pub fn from_samples(text: &str) -> Result<Self, GroundError> {
        let mut samples = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let content = line.split('#').next().unwrap_or_default();
            let fields = content.split(|c: char| c.is_whitespace() || c == ',');
            let fields: Vec<&str> = fields.filter(|field| !field.is_empty()).collect();
            if fields.is_empty() {
                continue;
            }
            let numbers: Option<Vec<f64>> = fields.iter().map(|f| f.parse().ok()).collect();
            let numbers = numbers.filter(|n| n.iter().all(|n: &f64| n.is_finite()));
            match numbers.as_deref() {
                Some([x, z, height]) => samples.push((*x, *z, *height, false)),
                Some([x, z, height, blocked]) => samples.push((*x, *z, *height, *blocked != 0.0)),
                _ => {
                    return Err(GroundError::Line {
                        line: index + 1,
                        found: line.chars().take(80).collect(),
                    })
                }
            }
            if samples.len() as u64 > MAX_SAMPLES {
                return Err(GroundError::TooLarge);
            }
        }
        samples.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.total_cmp(&b.0)));
        let Some(&(min_x, min_z, ..)) = samples.first() else {
            return Err(GroundError::TooSmall);
        };
        let columns = samples
            .iter()
            .take_while(|sample| sample.1 == min_z)
            .count();
        if columns < 2 || samples.len() < 2 * columns {
            return Err(GroundError::TooSmall);
        }
        let spacing = samples[1].0 - min_x;
        let rows = samples.len().div_ceil(columns);
        if spacing <= 0.0 {
            let place = format!("two samples are at {min_x} {min_z}");
            return Err(GroundError::NotAGrid(place));
        }
        for index in 0..rows * columns {
            let x = min_x + spacing * (index % columns) as f64;
            let z = min_z + spacing * (index / columns) as f64;
            let near = |a: f64, b: f64| (a - b).abs() < spacing * 0.01;
            let there = samples.get(index);
            if !there.is_some_and(|sample| near(sample.0, x) && near(sample.1, z)) {
                let place = format!("there is no sample at {x} {z}, or more than one before it");
                return Err(GroundError::NotAGrid(place));
            }
        }
        let heights = samples.iter().map(|sample| sample.2 as f32).collect();
        let corner = [min_x as f32, min_z as f32];
        let mut ground = Self::new(corner, spacing as f32, columns as u32, rows as u32, heights)?;
        // A square is as walkable as the worst of its corners.
        for (index, _) in samples.iter().enumerate().filter(|(_, s)| s.3) {
            let (column, row) = (index % columns, index / columns);
            for row in row.saturating_sub(1)..=row.min(rows - 2) {
                for column in column.saturating_sub(1)..=column.min(columns - 2) {
                    ground.blocked[row * (columns - 1) + column] = true;
                }
            }
        }
        Ok(ground)
    }

    pub fn spacing(&self) -> f32 {
        self.spacing
    }

    /// The square at a place, and the place within that square from 0 to 1.
    fn square(&self, x: f64, z: f64) -> Option<(usize, usize, f64, f64)> {
        let column = (x - f64::from(self.min_x)) / f64::from(self.spacing);
        let row = (z - f64::from(self.min_z)) / f64::from(self.spacing);
        let (columns, rows) = (f64::from(self.columns - 1), f64::from(self.rows - 1));
        if !((0.0..=columns).contains(&column) && (0.0..=rows).contains(&row)) {
            return None;
        }
        let (c, r) = (
            column.floor().min(columns - 1.0),
            row.floor().min(rows - 1.0),
        );
        Some((c as usize, r as usize, column - c, row - r))
    }

    /// The heights at the corners of a square: at its lowest x and z, then along x, then along z.
    fn corners(&self, column: usize, row: usize) -> [f64; 4] {
        let at = |column: usize, row: usize| {
            f64::from(self.heights[row * self.columns as usize + column])
        };
        [
            at(column, row),
            at(column + 1, row),
            at(column, row + 1),
            at(column + 1, row + 1),
        ]
    }

    /// The height at a place. `None` outside of the rectangle.
    fn sample(&self, x: f64, z: f64) -> Option<f64> {
        let (column, row, u, v) = self.square(x, z)?;
        Some(height_in(self.corners(column, row), u, v))
    }

    /// The height of the ground. `None` where visitors may not go.
    pub fn height(&self, x: f32, z: f32) -> Option<f32> {
        if !self.area.contains(x, z) {
            return None;
        }
        Some(self.sample(x.into(), z.into())? as f32)
    }

    pub fn is_blocked(&self, x: f32, z: f32) -> bool {
        self.blocks(x.into(), z.into())
    }

    pub(crate) fn blocks(&self, x: f64, z: f64) -> bool {
        self.square(x, z).is_some_and(|(column, row, ..)| {
            self.blocked[row * (self.columns as usize - 1) + column]
        })
    }

    /// The parts of the straight way between two places that are a [`Stretch`] each, in order. No
    /// part goes on beyond one of the `cuts`, which can depend on the height of the ground along
    /// the way. Leaves out what is beyond the samples.
    pub(crate) fn stretches(
        &self,
        a: (f64, f64),
        b: (f64, f64),
        cuts: impl Fn(&Curve) -> Vec<f64>,
    ) -> Vec<Stretch> {
        let spacing = f64::from(self.spacing);
        let way = (b.0 - a.0, b.1 - a.1);
        let length = way.0.hypot(way.1);
        if length < 1e-9 {
            return Vec::new();
        }
        let mut lines_crossed = Vec::new();
        for (from, way, corner, count) in [
            (a.0, way.0, self.min_x, self.columns),
            (a.1, way.1, self.min_z, self.rows),
        ] {
            let from = (from - f64::from(corner)) / spacing;
            let way = way / spacing;
            let (low, high) = (from.min(from + way), from.max(from + way));
            let lines = low.ceil().max(0.0)..=high.floor().min(f64::from(count - 1));
            if way.abs() > 1e-12 && lines.start() <= lines.end() {
                let lines = *lines.start() as u32..=*lines.end() as u32;
                lines_crossed.extend(lines.map(|line| (f64::from(line) - from) / way));
            }
        }
        let in_square = |part: Part| {
            let t = middle(part);
            let (x, z) = (a.0 + t * way.0, a.1 + t * way.1);
            let (column, row, ..) = self.square(x, z)?;
            let [near, right, far, across] = self.corners(column, row);
            // Along the way, the place in the square is from `u` and `v` on by `du` and `dv`.
            let u = (a.0 - f64::from(self.min_x)) / spacing - column as f64;
            let v = (a.1 - f64::from(self.min_z)) / spacing - row as f64;
            let (du, dv) = (way.0 / spacing, way.1 / spacing);
            let (along_x, along_z) = (right - near, far - near);
            let twist = across - right - far + near;
            let ground = Curve {
                bend: twist * du * dv,
                rise: along_x * du + along_z * dv + twist * (u * dv + v * du),
                start: height_in([near, right, far, across], u, v),
            };
            let end = move |t: f64| {
                let along_x = (along_x + twist * (v + t * dv)) / spacing;
                let along_z = (along_z + twist * (u + t * du)) / spacing;
                StretchEnd {
                    steepness: along_x.hypot(along_z),
                    climb: (along_x * way.0 + along_z * way.1) / length,
                }
            };
            let water = self.water.map(f64::from);
            let shore = water.map(|water| ground.above(&Curve::level(water)).zeros());
            let shore = shore.into_iter().flatten();
            let cuts = ground.turn().chain(shore).chain(cuts(&ground));
            let blocked = self.blocked[row * (self.columns as usize - 1) + column];
            let stretch = move |part: Part| Stretch {
                part,
                blocked,
                ground,
                submerged: water.is_some_and(|water| ground.at(middle(part)) < water),
                ends: [end(part.0), end(part.1)],
            };
            Some(split(part, cuts).into_iter().map(stretch))
        };
        let squares = split((0.0, 1.0), lines_crossed);
        let squares = squares.into_iter().filter_map(in_square);
        squares.flatten().collect()
    }

    /// Where someone who wants to be at `place` is: on the ground, or in the water above it.
    pub(crate) fn settle(&self, place: Vec3) -> Option<f32> {
        let ground = self.height(place.x, place.z)?;
        let water = self.water.filter(|water| *water > ground);
        Some(water.map_or(ground, |water| place.y.clamp(ground, water)))
    }

    /// The content of a `.sgground` file: the samples without `area`, `water` and `max_slope`.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut layout = Vec::with_capacity(LAYOUT_BYTES + self.heights.len() * 5);
        for number in [self.min_x, self.min_z, self.spacing] {
            layout.extend(number.to_le_bytes());
        }
        layout.extend(self.columns.to_le_bytes());
        layout.extend(self.rows.to_le_bytes());
        layout.extend(self.heights.iter().flat_map(|height| height.to_le_bytes()));
        layout.extend(self.blocked.iter().map(|blocked| u8::from(*blocked)));
        let mut file = SGGROUND_MAGIC.to_vec();
        file.extend(SGGROUND_VERSION.to_le_bytes());
        file.extend(crc32fast::hash(&layout).to_le_bytes());
        file.extend(layout);
        file
    }

    pub fn from_bytes(file: &[u8]) -> Result<Self, GroundError> {
        if !file.starts_with(SGGROUND_MAGIC) {
            return Err(GroundError::NotGround);
        }
        if file.len() < HEADER_BYTES + LAYOUT_BYTES {
            return Err(GroundError::Damaged("it is too short"));
        }
        let version = u16::from_le_bytes([file[4], file[5]]);
        if version != SGGROUND_VERSION {
            return Err(GroundError::Version(version));
        }
        let word = |at: usize| [file[at], file[at + 1], file[at + 2], file[at + 3]];
        let layout = &file[HEADER_BYTES..];
        if u32::from_le_bytes(word(6)) != crc32fast::hash(layout) {
            return Err(GroundError::Damaged("its checksum is wrong"));
        }
        let number = |index: usize| word(HEADER_BYTES + index * 4);
        let columns = u32::from_le_bytes(number(3));
        let rows = u32::from_le_bytes(number(4));
        if columns < 2 || rows < 2 {
            return Err(GroundError::TooSmall);
        }
        let samples = u64::from(columns) * u64::from(rows);
        if samples > MAX_SAMPLES {
            return Err(GroundError::TooLarge);
        }
        let samples = samples as usize;
        let squares = (columns as usize - 1) * (rows as usize - 1);
        let content = &layout[LAYOUT_BYTES..];
        if content.len() != samples * 4 + squares {
            return Err(GroundError::Damaged("it has another length than it says"));
        }
        let (heights, blocked) = content.split_at(samples * 4);
        let heights = heights.chunks_exact(4);
        let heights = heights.map(|h| f32::from_le_bytes([h[0], h[1], h[2], h[3]]));
        let corner = [f32::from_le_bytes(number(0)), f32::from_le_bytes(number(1))];
        let spacing = f32::from_le_bytes(number(2));
        let mut ground = Self::new(corner, spacing, columns, rows, heights.collect())?;
        ground.blocked = blocked.iter().map(|square| *square != 0).collect();
        Ok(ground)
    }
}
