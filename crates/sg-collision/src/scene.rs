//! A whole scene: what is outdoors and the buildings in it, and how visitors move through both.
//!
//! Cell 0 is outdoors, and positions there are those of the map. The cells of the first building
//! follow from 1 on, then those of the next one. Positions in them are relative to their building,
//! as game clients report them.

use std::collections::BTreeMap;
use std::f64::consts::TAU;

use crate::ground::{middle, split, Curve, Part, Stretch};
use crate::runtime::{
    cell_contains_xz, find_earliest_portal_crossing, intersect_segments_2d,
    point_to_segment_dist_2d, sample_snapped_floor_y, segment_hits_wall, BARY_EPS, SEG_EPS,
    ZERO_DIST_EPS,
};
use crate::{
    Aabb, Area, BuildingLayout, CellMesh, CollisionError, CollisionWorld, FloorTriangle, Ground,
    MoveIntent, MoveState, MoveVerdict, RejectReason, SceneMetadata, SpawnPoint, Vec3, WallSegment,
    DEFAULT_SPEED_TOLERANCE,
};

/// How far from a door the client and the Shared Core may still disagree on whether somebody went
/// through it, in metres.
pub const DOOR_REACH: f32 = 0.35;

/// Doors and walls more than this above or below somebody are on another storey.
const STOREY: f64 = 2.5;
const BODY_HEIGHT: f64 = 1.8;
/// How far the reported height may be from the ground outdoors. Covers jumps, and grids that are
/// coarser than the terrain.
const HEIGHT_REACH: f32 = 2.0;
/// Nobody gets closer to a wall outdoors, so that rounding never puts anyone behind it.
const WALL_MARGIN: f64 = 0.03;
/// Solids that are no higher than this do not stop anyone.
const KERB: f64 = 0.3;
/// Along ground that is too steep to walk up, nobody gains more height than this for each metre.
const LEVEL: f64 = 0.01;
const MAX_DOORS: usize = 8;

type Point = (f64, f64);

/// Where something stands on the map.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Placement {
    pub position: Vec3,
    /// In radians. 0 looks along z, a quarter turn along x.
    pub yaw: f32,
}

impl Placement {
    pub const ORIGIN: Self = Self {
        position: Vec3::ZERO,
        yaw: 0.0,
    };

    fn turn(yaw: f64, (x, z): Point) -> Point {
        let (sin, cos) = yaw.sin_cos();
        (x * cos + z * sin, z * cos - x * sin)
    }

    fn map_point(&self, point: Point) -> Point {
        let (x, z) = Self::turn(self.yaw.into(), point);
        let Vec3 { x: x0, z: z0, .. } = self.position;
        (x + f64::from(x0), z + f64::from(z0))
    }

    fn local_point(&self, (x, z): Point) -> Point {
        let Vec3 { x: x0, z: z0, .. } = self.position;
        let from = (x - f64::from(x0), z - f64::from(z0));
        Self::turn(-f64::from(self.yaw), from)
    }

    /// The position on the map of a position relative to this.
    pub fn to_map(&self, position: Vec3) -> Vec3 {
        if *self == Self::ORIGIN {
            return position;
        }
        let (x, z) = self.map_point(flat(position));
        Vec3::new(x as f32, position.y + self.position.y, z as f32)
    }

    /// The opposite of [`to_map`](Self::to_map).
    pub fn from_map(&self, position: Vec3) -> Vec3 {
        if *self == Self::ORIGIN {
            return position;
        }
        let (x, z) = self.local_point(flat(position));
        Vec3::new(x as f32, position.y - self.position.y, z as f32)
    }
}

fn flat(position: Vec3) -> Point {
    (position.x.into(), position.z.into())
}

/// What is around the buildings.
#[derive(Debug, Clone, PartialEq)]
pub enum Outside {
    /// Nothing that anyone could go to. Buildings are closed.
    Closed,
    /// Empty space, in which visitors move freely between these corners.
    Open(Aabb),
    /// Empty space that ships fly through. It has no buildings, only solids.
    Space(Airspace),
    Ground(Ground),
}

/// Where ships can fly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Airspace {
    pub bounds: Bounds,
    /// How close the middle of a ship can get to anything solid, in metres.
    pub clearance: f32,
}

/// The edge of an [`Airspace`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bounds {
    Box(Aabb),
    Sphere { center: Vec3, radius: f32 },
}

impl Bounds {
    pub fn contains(&self, position: Vec3) -> bool {
        match self {
            Self::Box(corners) => in_box(corners, position),
            Self::Sphere { center, radius } => center.distance_3d(position) <= *radius,
        }
    }
}

/// The outline of a [`Solid`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Circle {
        radius: f32,
    },
    Box {
        width: f32,
        depth: f32,
    },
    /// A ball around the place of the solid, whose `height` does not matter.
    Sphere {
        radius: f32,
    },
}

/// Something outdoors that nobody walks through.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Solid {
    /// The middle of its base, or of all of it for a [`Shape::Sphere`].
    pub placement: Placement,
    pub shape: Shape,
    pub height: f32,
}

impl Solid {
    /// Whether it is in the way of somebody who is at a place on the map.
    fn holds(&self, at: Point, y: f64) -> bool {
        self.stops(&Leg {
            a: at,
            b: at,
            height: Curve::level(y),
        })
    }

    /// Whether somebody on this way runs into it, from any side.
    fn stops(&self, leg: &Leg) -> bool {
        self.is_hit(leg, 0.0, BODY_HEIGHT, -KERB)
    }

    /// Whether a ship on the straight way from `a` to `b` gets closer than `clearance` to it.
    fn is_struck(&self, a: Vec3, b: Vec3, clearance: f64) -> bool {
        let leg = Leg {
            a: flat(a),
            b: flat(b),
            height: Curve::straight(a.y.into(), b.y.into()),
        };
        self.is_hit(&leg, clearance, clearance, clearance)
    }

    /// Whether a way leads through it, with so much added to its sides, below and above it.
    fn is_hit(&self, leg: &Leg, around: f64, below: f64, above: f64) -> bool {
        let (a, b) = (
            self.placement.local_point(leg.a),
            self.placement.local_point(leg.b),
        );
        let beside = match self.shape {
            Shape::Sphere { radius } => {
                let base = f64::from(self.placement.position.y);
                let end = |(x, z): Point, t: f64| [x, leg.y(t) - base, z];
                return to_middle(end(a, 0.0), end(b, 1.0)) < f64::from(radius) + around;
            }
            Shape::Circle { radius } => within_circle(a, b, f64::from(radius) + around),
            Shape::Box { width, depth } => {
                let (w, d) = (f64::from(width) / 2.0, f64::from(depth) / 2.0);
                let (w, d) = (w + around, d + around);
                let sides = [
                    (w - a.0, w - b.0),
                    (w + a.0, w + b.0),
                    (d - a.1, d - b.1),
                    (d + a.1, d + b.1),
                ];
                sides.into_iter().try_fold(WHOLE, above_zero)
            }
        };
        let base = f64::from(self.placement.position.y);
        let top = base + f64::from(self.height);
        let beside = beside.into_iter();
        let mut hits =
            beside.flat_map(|part| between(&leg.height, part, base - below, top + above));
        hits.next().is_some()
    }

    /// Whether it is worth asking if it [stops](Self::stops) somebody on the way from `a` to `b`. No
    /// rounding may rule out one that does.
    fn is_near(&self, a: Point, b: Point) -> bool {
        const ROUNDING: f64 = 1e-3;
        let reach = match self.shape {
            Shape::Circle { radius } | Shape::Sphere { radius } => f64::from(radius),
            Shape::Box { width, depth } => f64::from(width).hypot(depth.into()) / 2.0,
        };
        point_to_segment_dist_2d(flat(self.placement.position), a, b) <= reach + ROUNDING
    }
}

/// A [`Solid`] that belongs to something in the scene, and moves with it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SolidThing {
    /// The cell it is in. It only stops visitors outdoors: floors inside end at what is in the way.
    pub cell_id: u32,
    pub solid: Solid,
}

/// A part of somebody's way outdoors, on the map. It is straight as seen from above.
#[derive(Debug, Clone, Copy)]
struct Leg {
    a: Point,
    b: Point,
    /// From `a` to `b`.
    height: Curve,
}

impl Leg {
    fn at(&self, t: f64) -> Point {
        let (a, b) = (self.a, self.b);
        (a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1))
    }

    fn y(&self, t: f64) -> f64 {
        self.height.at(t)
    }

    /// A part of it, at a height that is given along the whole of it.
    fn part(&self, (first, last): Part, height: Curve) -> Self {
        let length = last - first;
        Self {
            a: self.at(first),
            b: self.at(last),
            height: Curve {
                bend: height.bend * length * length,
                rise: (2.0 * height.bend * first + height.rise) * length,
                start: height.at(first),
            },
        }
    }
}

const WHOLE: Part = (0.0, 1.0);

/// How close the straight way between two points gets to the origin.
fn to_middle(a: [f64; 3], b: [f64; 3]) -> f64 {
    let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let way = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let length = dot(way, way);
    let t = if length > 0.0 {
        (-dot(a, way) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let nearest = [a[0] + t * way[0], a[1] + t * way[1], a[2] + t * way[2]];
    dot(nearest, nearest).sqrt()
}

/// Where in a part of a way a height is between two others.
fn between(height: &Curve, part: Part, low: f64, high: f64) -> Vec<Part> {
    let ends = [low, high].map(|end| height.above(&Curve::level(end)).zeros());
    let mut parts = split(part, ends.into_iter().flatten());
    parts.retain(|part| (low..high).contains(&height.at(middle(*part))));
    parts
}

/// What is left of a part of a way where a number is above 0 that changes evenly along the way,
/// given at its start and end.
fn above_zero((first, last): Part, (start, end): (f64, f64)) -> Option<Part> {
    let part = match (start > 0.0, end > 0.0) {
        (true, true) => (first, last),
        (false, false) => return None,
        (true, false) => (first, last.min(start / (start - end))),
        (false, true) => (first.max(start / (start - end)), last),
    };
    (part.0 < part.1).then_some(part)
}

/// The part of the way from `a` to `b` within a circle around the origin.
fn within_circle(a: Point, b: Point, radius: f64) -> Option<Part> {
    let way = (b.0 - a.0, b.1 - a.1);
    let length = way.0.hypot(way.1);
    let from = a.0.hypot(a.1);
    let outside = (from - radius) * (from + radius);
    if length == 0.0 {
        return (outside < 0.0).then_some(WHOLE);
    }
    // Check exact tangency before normalizing `way`, so forward and backward agree identically.
    let cross = a.0 * way.1 - a.1 * way.0;
    let radius_scaled = radius * length;
    if cross.abs() >= radius_scaled {
        return None;
    }
    // In metres, since the square of a short way may be too small for a number.
    let ahead = (way.0 / length, way.1 / length);
    let nearest = -(a.0 * ahead.0 + a.1 * ahead.1);
    let beside = cross / length;
    let half = (radius - beside) * (radius + beside);
    let half = (half > 0.0).then(|| half.sqrt())?;
    // The edges are this far along, and their product is `outside`. That gives the one closer to `a`
    // more exactly than a difference.
    let far = nearest + half.copysign(nearest);
    let near = outside / far;
    let part = (
        (near.min(far) / length).max(0.0),
        (near.max(far) / length).min(1.0),
    );
    (part.0 < part.1).then_some(part)
}

/// A door between a building and the outside, on the map.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Door {
    /// The cell behind it, by its number in the building.
    cell: u32,
    portal: u32,
    a: Point,
    b: Point,
    y: f64,
}

impl Door {
    fn distance(&self, point: Point) -> f64 {
        point_to_segment_dist_2d(point, self.a, self.b)
    }

    fn is_beside(&self, y: f64) -> bool {
        (self.y - y).abs() <= STOREY
    }
}

/// A building in a scene.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedBuilding {
    pub id: String,
    pub placement: Placement,
    /// What its cell numbers in the scene are higher by than those in its own layout.
    pub first_cell: u32,
    /// The names of its cells by their number in its own layout. Numbers can be missing.
    pub cell_names: BTreeMap<u32, String>,
    /// The floors and walls, with the building's own cell numbers.
    pub mesh: CollisionWorld,
    doors: Vec<Door>,
    /// Outlines of the floors inside, on the map: two points and their height.
    walls: Vec<(Point, Point, f64)>,
    /// The corners of all that on the map.
    reach: Option<(Point, Point)>,
}

impl PlacedBuilding {
    pub fn new(
        id: impl Into<String>,
        placement: Placement,
        first_cell: u32,
        layout: BuildingLayout,
    ) -> Self {
        let names = (1..).zip(layout.cell_names).collect();
        Self::with_cells(id.into(), placement, first_cell, names, layout.mesh)
    }

    fn with_cells(
        id: String,
        placement: Placement,
        first_cell: u32,
        cell_names: BTreeMap<u32, String>,
        mesh: CollisionWorld,
    ) -> Self {
        let y0 = f64::from(placement.position.y);
        let inside = mesh.cells.iter().filter(|cell| cell.cell_id != 0);
        let mut doors = Vec::new();
        let mut walls = Vec::new();
        for cell in inside {
            let edges = cell.portals.iter();
            for edge in edges.filter(|edge| edge.target_cell_id == 0) {
                doors.push(Door {
                    cell: cell.cell_id,
                    portal: edge.portal_id,
                    a: placement.map_point(flat(edge.start)),
                    b: placement.map_point(flat(edge.end)),
                    y: y0 + f64::from(edge.start.y),
                });
            }
            for wall in &cell.wall_segments {
                let y = f64::from(wall.start.y.min(wall.end.y));
                let (a, b) = (flat(wall.start), flat(wall.end));
                walls.push((placement.map_point(a), placement.map_point(b), y0 + y));
            }
        }
        let porch = mesh.cell(0).into_iter();
        let porch = porch.flat_map(|cell| &cell.triangles);
        let porch = porch.flat_map(|t| [t.v0, t.v1, t.v2].map(|v| placement.map_point(flat(v))));
        let ends = doors.iter().flat_map(|door| [door.a, door.b]);
        let points = walls.iter().flat_map(|(a, b, _)| [*a, *b]);
        let reach = points.chain(ends).chain(porch).fold(None, |reach, p| {
            let (min, max) = reach.unwrap_or((p, p));
            Some((
                (min.0.min(p.0), min.1.min(p.1)),
                (max.0.max(p.0), max.1.max(p.1)),
            ))
        });
        Self {
            id,
            placement,
            first_cell,
            cell_names,
            mesh,
            doors,
            walls,
            reach,
        }
    }

    /// Whether anyone can get in or out.
    pub fn has_door(&self) -> bool {
        !self.doors.is_empty()
    }

    /// The middles of its doors to the outside, and then the corners of its porch, on the map.
    pub fn entrances(&self) -> impl Iterator<Item = Vec3> + '_ {
        let doors = self.doors.iter().map(|Door { a, b, y, .. }| {
            let (x, z) = ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
            Vec3::new(x as f32, *y as f32, z as f32)
        });
        let porch = self.mesh.cell(0).into_iter();
        let porch = porch.flat_map(|cell| &cell.triangles);
        let porch = porch.flat_map(|t| [t.v0, t.v1, t.v2].map(|v| self.placement.to_map(v)));
        doors.chain(porch)
    }

    /// The rectangle on the map that its floors, walls and doors are in.
    pub fn footprint(&self) -> Option<Area> {
        let (min, max) = self.reach?;
        Some(Area {
            min: [min.0 as f32, min.1 as f32],
            max: [max.0 as f32, max.1 as f32],
        })
    }

    /// The number in the scene of the last cell.
    pub fn last_cell(&self) -> u32 {
        let last = self.cell_names.last_key_value();
        self.first_cell + last.map_or(0, |(cell, _)| *cell)
    }

    /// The number in the scene of the cell with this name.
    pub fn cell_named(&self, name: &str) -> Option<u32> {
        let mut cells = self.cell_names.iter();
        let (cell, _) = cells.find(|(_, known)| *known == name)?;
        Some(self.first_cell + cell)
    }

    /// Turns the doors to the outside into walls.
    fn close(&mut self) {
        for cell in &mut self.mesh.cells {
            let leads_out = |target: u32| target == 0 && cell.cell_id != 0;
            for edge in cell.portals.iter().filter(|e| leads_out(e.target_cell_id)) {
                cell.wall_segments.push(WallSegment {
                    start: edge.start,
                    end: edge.end,
                });
            }
            let inner = cell.cell_id;
            cell.portals.retain(|e| e.target_cell_id != 0 || inner == 0);
        }
        self.doors.clear();
    }

    fn is_near(&self, a: Point, b: Point) -> bool {
        self.reach.is_some_and(|(min, max)| {
            a.0.min(b.0) <= max.0 + 1.0
                && a.0.max(b.0) >= min.0 - 1.0
                && a.1.min(b.1) <= max.1 + 1.0
                && a.1.max(b.1) >= min.1 - 1.0
        })
    }

    fn door_near(&self, point: Point, y: f64) -> Option<&Door> {
        let doors = self.doors.iter().filter(|door| door.is_beside(y));
        let near = doors.map(|door| (door.distance(point), door));
        let nearest = near.min_by(|a, b| a.0.total_cmp(&b.0))?;
        (nearest.0 <= DOOR_REACH.into()).then_some(nearest.1)
    }

    /// The heights on the map of its porch at a place, worked out as along a [way](way_over).
    fn porches(&self, point: Point) -> impl Iterator<Item = f64> + '_ {
        let (x, z) = self.placement.local_point(point);
        let porch = self.mesh.cell(0).into_iter();
        let floors = porch.flat_map(|cell| &cell.triangles);
        let heights = floors.filter_map(move |floor| {
            let shares = floor.barycentric_xz(x as f32, z as f32)?;
            let (u, v, w) = shares;
            let is_over = u.min(v).min(w) >= -BARY_EPS;
            is_over.then(|| height_of(floor, shares))
        });
        heights.map(|height| height + f64::from(self.placement.position.y))
    }

    /// Whether somebody on this way outdoors gets into the rooms, other than onto the threshold of
    /// a door.
    fn is_entered(&self, leg: &Leg) -> bool {
        let (a, b) = (
            self.placement.local_point(leg.a),
            self.placement.local_point(leg.b),
        );
        let base = f64::from(self.placement.position.y);
        let inside = self.mesh.cells.iter().filter(|cell| cell.cell_id != 0);
        let mut floors = inside.flat_map(|cell| &cell.triangles);
        let on_threshold = |t: f64| {
            let (point, y) = (leg.at(t), leg.y(t));
            let mut doors = self.doors.iter().filter(|door| door.is_beside(y));
            doors.any(|door| door.distance(point) <= f64::from(DOOR_REACH) + 0.01)
        };
        floors.any(|floor| {
            let Some((part, floor)) = way_over(floor, a, b) else {
                return false;
            };
            let above = leg.height.above(&Curve::level(base)).above(&floor);
            let inside = between(&above, part, -BODY_HEIGHT, STOREY);
            let mut inside = inside.into_iter();
            inside.any(|(first, last)| !on_threshold(first) || !on_threshold(last))
        })
    }
}

/// How high the plane of a floor is where its corners have these shares.
fn height_of(floor: &FloorTriangle, (u, v, w): (f64, f64, f64)) -> f64 {
    u * f64::from(floor.v0.y) + v * f64::from(floor.v1.y) + w * f64::from(floor.v2.y)
}

/// How high the ground or the water is for somebody at a height.
fn earth_at(ground: &Ground, (x, z): Point, y: f64) -> Option<f64> {
    let place = Vec3::new(x as f32, y as f32, z as f32);
    ground.settle(place).map(f64::from)
}

/// Which of the porches at a place somebody is on who is at the height `y` there: the nearest one
/// that they can get onto, or none if the ground is no further away. Everything about porches has to
/// go by this, or somebody could be on one that their way was not checked on.
fn nearest_porch<P>(
    porches: impl Iterator<Item = P>,
    height: impl Fn(&P) -> f64,
    y: f64,
    earth: f64,
    highest: f64,
) -> Option<P> {
    let away = |porch: &P| (height(porch) - y).abs();
    let nearest = porches
        .filter(|porch| height(porch) <= highest)
        .min_by(|a, b| away(a).total_cmp(&away(b)))?;
    (away(&nearest) < (earth - y).abs()).then_some(nearest)
}

/// The part of the way from `a` to `b` over a floor, and how high the plane of that floor is along
/// the way.
fn way_over(floor: &FloorTriangle, a: Point, b: Point) -> Option<(Part, Curve)> {
    // A way along the line between two triangles is over both. The margin is that of places, so
    // whoever goes along the outer edge is over the same floors as at each place on the way.
    let shares = |at: Point| floor.barycentric_xz(at.0 as f32, at.1 as f32);
    let (at_a, at_b) = (shares(a)?, shares(b)?);
    let part = [(at_a.0, at_b.0), (at_a.1, at_b.1), (at_a.2, at_b.2)]
        .into_iter()
        .map(|(a, b)| (a + BARY_EPS, b + BARY_EPS))
        .try_fold(WHOLE, above_zero)?;
    let (start, end) = (height_of(floor, at_a), height_of(floor, at_b));
    Some((part, Curve::straight(start, end)))
}

/// Where in a scene somebody is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Region {
    Outside,
    /// The index of a building, and the cell by its number there.
    Inside(usize, u32),
}

impl Region {
    /// The building, or `None` outdoors.
    fn building(self) -> Option<usize> {
        match self {
            Self::Outside => None,
            Self::Inside(building, _) => Some(building),
        }
    }
}

/// Somebody on the way through a scene.
#[derive(Clone, Copy)]
struct Walker {
    region: Region,
    /// Relative to the building of the region, so that no rounding puts anyone behind a wall.
    at: Point,
    /// Likewise: the height of the last place that somebody certainly was at.
    y: f64,
    /// The door that the walker stands in, as building and portal.
    door: Option<(usize, u32)>,
}

/// Where a client says that somebody goes.
#[derive(Clone, Copy)]
struct Goal {
    region: Region,
    /// Relative to the building of the region.
    position: Vec3,
    yaw: f32,
    /// The length of the way.
    metres: f32,
    /// Where the way starts, on the map.
    start: Vec3,
}

/// What is next on somebody's way.
enum Next {
    /// The walker behind a door.
    Door(Walker),
    /// The goal. Outdoors, with the height of what one stands on there, or `None` where visitors may
    /// not go.
    Goal(Option<f32>),
}

/// Somebody who got to the region that their way ends in.
struct Arrival {
    walker: Walker,
    /// As in [`Next::Goal`]. The way was checked for this height, so nobody is put at another one.
    floor: Option<f32>,
}

/// Why nobody can be at a place.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum NoPlace {
    #[error("its coordinates are not finite numbers")]
    NotFinite,
    #[error("the scene has no cell {0}")]
    UnknownCell(u32),
    #[error("there is nothing outdoors in this scene, only the inside of buildings")]
    NoOutdoors,
    #[error("it is beyond the edge of the scene")]
    BeyondEdge,
    #[error("the cell has no floor there")]
    NoFloor,
    #[error("the floor or ground there is at a height of {0:.2}")]
    WrongHeight(f32),
    #[error("the ground there cannot be walked on")]
    Blocked,
    #[error("it is inside of something solid")]
    InsideSolid,
    #[error("it is within the walls of the building `{0}`, not in one of its cells")]
    InsideWalls(usize),
}

/// The collision of a whole scene.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneCollision {
    pub metadata: SceneMetadata,
    pub outside: Outside,
    pub buildings: Vec<PlacedBuilding>,
    /// What always stays where it is.
    pub solids: Vec<Solid>,
    /// What belongs to things in the scene, by the number of the thing.
    pub things: BTreeMap<u64, SolidThing>,
    pub spawns: Vec<SpawnPoint>,
}

/// One building without surroundings.
impl From<CollisionWorld> for SceneCollision {
    fn from(mesh: CollisionWorld) -> Self {
        let inside = mesh.cells.iter().filter(|cell| cell.cell_id != 0);
        let names = inside.map(|cell| (cell.cell_id, cell.name.clone()));
        let (id, names) = (String::new(), names.collect());
        let building = PlacedBuilding::with_cells(id, Placement::ORIGIN, 0, names, mesh.clone());
        Self {
            metadata: mesh.metadata,
            outside: Outside::Closed,
            buildings: vec![building],
            solids: Vec::new(),
            things: BTreeMap::new(),
            spawns: mesh.spawns,
        }
    }
}

impl SceneCollision {
    /// Numbers the cells of the buildings, each given with its id and place. The limits of
    /// `metadata` replace those that the buildings were compiled with.
    pub fn new(
        metadata: SceneMetadata,
        outside: Outside,
        buildings: impl IntoIterator<Item = (String, Placement, BuildingLayout)>,
        solids: Vec<Solid>,
        spawns: Vec<SpawnPoint>,
    ) -> Self {
        let mut first_cell = 0;
        let mut placed = Vec::new();
        for (id, placement, layout) in buildings {
            let mut building = PlacedBuilding::new(id, placement, first_cell, layout);
            building.mesh.metadata = metadata.clone();
            first_cell = building.last_cell();
            if outside == Outside::Closed {
                building.close();
            }
            placed.push(building);
        }
        Self {
            metadata,
            outside,
            buildings: placed,
            solids,
            things: BTreeMap::new(),
            spawns,
        }
    }

    /// Moves the solid of a thing, if it has one, to where the thing is now.
    pub fn move_thing(&mut self, id: u64, cell_id: u32, placement: Placement) {
        if let Some(thing) = self.things.get_mut(&id) {
            thing.cell_id = cell_id;
            thing.solid.placement = placement;
        }
    }

    /// Every solid outdoors.
    fn solids_outdoors(&self) -> impl Iterator<Item = &Solid> {
        let things = self.things.values().filter(|thing| thing.cell_id == 0);
        self.solids.iter().chain(things.map(|thing| &thing.solid))
    }

    pub fn building(&self, id: &str) -> Option<&PlacedBuilding> {
        self.buildings.iter().find(|building| building.id == id)
    }

    /// The building with this cell.
    pub fn building_of(&self, cell_id: u32) -> Option<&PlacedBuilding> {
        let building = self.region(cell_id)?.building()?;
        Some(&self.buildings[building])
    }

    /// Whether this is a single building from a `.sgcol` file, which stands nowhere.
    pub fn is_single_interior(&self) -> bool {
        let single = |b: &PlacedBuilding| b.id.is_empty() && b.placement == Placement::ORIGIN;
        self.outside == Outside::Closed && matches!(&self.buildings[..], [b] if single(b))
    }

    pub fn default_spawn(&self) -> Option<&SpawnPoint> {
        let named = self.spawns.iter().find(|spawn| spawn.name == "default");
        named.or_else(|| self.spawns.first())
    }

    /// Checks that a spawn stands on a floor or outdoors, and that a visitor can move from there.
    pub fn validate_spawn(&self, spawn: &SpawnPoint) -> Result<(), CollisionError> {
        let invalid = |reason: String| CollisionError::InvalidSpawn {
            name: spawn.name.clone(),
            reason,
        };
        if !spawn.pos.is_finite() || !spawn.yaw.is_finite() {
            return Err(invalid("position and yaw must be finite".into()));
        }
        let region = self
            .region(spawn.cell_id)
            .ok_or_else(|| invalid(format!("no cell {} in the scene", spawn.cell_id)))?;
        match region {
            Region::Inside(building, cell) => {
                let local = SpawnPoint {
                    cell_id: cell,
                    ..spawn.clone()
                };
                self.buildings[building].mesh.validate_spawn(&local)
            }
            Region::Outside => {
                self.stand(0, spawn.pos)
                    .map_err(|error| invalid(error.to_string()))?;
                Ok(())
            }
        }
    }

    fn region(&self, cell_id: u32) -> Option<Region> {
        if cell_id == 0 {
            if self.outside != Outside::Closed {
                return Some(Region::Outside);
            }
            if !self.is_single_interior() {
                return None;
            }
            let porch = self.buildings[0].mesh.cell(0);
            return porch.map(|_| Region::Inside(0, 0));
        }
        let index = self.buildings.iter().position(|building| {
            (building.first_cell + 1..=building.last_cell()).contains(&cell_id)
        })?;
        let building = &self.buildings[index];
        let cell = cell_id - building.first_cell;
        let exists = building.cell_names.contains_key(&cell);
        exists.then_some(Region::Inside(index, cell))
    }

    fn cell_id(&self, region: Region) -> u32 {
        match region {
            Region::Outside => 0,
            Region::Inside(building, cell) => self.buildings[building].first_cell + cell,
        }
    }

    fn placement(&self, region: Region) -> Placement {
        let building = region.building().map(|index| &self.buildings[index]);
        building.map_or(Placement::ORIGIN, |building| building.placement)
    }

    /// Where a position in a cell is on the map.
    pub fn on_map(&self, cell_id: u32, position: Vec3) -> Option<Vec3> {
        Some(self.placement(self.region(cell_id)?).to_map(position))
    }

    /// Checks a place for something that need not stand on a floor.
    pub fn check(&self, cell_id: u32, position: Vec3) -> Result<(), NoPlace> {
        if !position.is_finite() {
            return Err(NoPlace::NotFinite);
        }
        let region = self.region(cell_id).ok_or(match cell_id {
            0 => NoPlace::NoOutdoors,
            _ => NoPlace::UnknownCell(cell_id),
        })?;
        let inside = match (&self.outside, region) {
            (Outside::Ground(ground), Region::Outside) => {
                ground.area.contains(position.x, position.z)
            }
            (Outside::Open(bounds), Region::Outside) => in_box(bounds, position),
            (Outside::Space(space), Region::Outside) => space.bounds.contains(position),
            _ => true,
        };
        inside.then_some(()).ok_or(NoPlace::BeyondEdge)
    }

    /// The height of the lowest floor at a place in a cell.
    pub fn floor(&self, cell_id: u32, x: f32, z: f32) -> Option<f32> {
        let Region::Inside(building, cell) = self.region(cell_id)? else {
            return None;
        };
        let floors = self.buildings[building].mesh.cell(cell)?.triangles.iter();
        let heights = floors.filter_map(|tri| tri.sample_y(x, z, BARY_EPS));
        heights.min_by(f32::total_cmp)
    }

    /// Where exactly a visitor stands who is put at a place.
    pub fn stand(&self, cell_id: u32, position: Vec3) -> Result<Vec3, NoPlace> {
        self.check(cell_id, position)?;
        let Vec3 { x, y, z } = position;
        let step = self.metadata.step_height;
        let region = self.region(cell_id).ok_or(NoPlace::UnknownCell(cell_id))?;
        if let Region::Inside(building, cell) = region {
            let floors = self.buildings[building].mesh.cell(cell);
            let floors = floors.into_iter().flat_map(|cell| &cell.triangles);
            let heights = floors.filter_map(|tri| tri.sample_y(x, z, BARY_EPS));
            let nearest = heights.min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs()));
            let floor = nearest.ok_or(NoPlace::NoFloor)?;
            let on_it = (floor - y).abs() <= step;
            let there = Vec3::new(x, floor, z).normalize_zero();
            return on_it.then_some(there).ok_or(NoPlace::WrongHeight(floor));
        }
        if let Outside::Space(space) = &self.outside {
            return match self.is_clear(space, position, position) {
                true => Ok(position.normalize_zero()),
                false => Err(NoPlace::InsideSolid),
            };
        }
        let point = flat(position);
        let y = match &self.outside {
            Outside::Ground(ground) => {
                let surface = self.floor_outdoors(position, f64::INFINITY);
                let surface = surface.ok_or(NoPlace::BeyondEdge)?;
                if (surface - y).abs() > step {
                    return Err(NoPlace::WrongHeight(surface));
                }
                if ground.is_blocked(x, z) {
                    return Err(NoPlace::Blocked);
                }
                surface
            }
            _ => y,
        };
        if (self.solids_outdoors()).any(|solid| solid.holds(point, y.into())) {
            return Err(NoPlace::InsideSolid);
        }
        for (index, building) in self.buildings.iter().enumerate() {
            let local = building.placement.from_map(Vec3::new(x, y, z));
            let mut cells = building.mesh.cells.iter().filter(|cell| cell.cell_id != 0);
            let within = cells.any(|cell| {
                let mut floors = cell.triangles.iter();
                floors.any(|tri| {
                    let floor = tri.sample_y(local.x, local.z, BARY_EPS);
                    floor.is_some_and(|floor| (floor - local.y).abs() <= STOREY as f32)
                })
            });
            if within {
                return Err(NoPlace::InsideWalls(index));
            }
        }
        Ok(Vec3::new(x, y, z).normalize_zero())
    }

    /// How far someone went between two accepted moves, in metres. In empty space, heights count as
    /// well.
    pub fn distance(&self, from: &MoveState, to: &MoveState) -> f32 {
        let building = |state: &MoveState| self.region(state.cell_id).and_then(Region::building);
        let within = building(from).is_some() && building(from) == building(to);
        if within {
            return from.position.distance_xz(to.position);
        }
        let on_map = |state: &MoveState| {
            let place = self.on_map(state.cell_id, state.position);
            place.unwrap_or(state.position)
        };
        let (a, b) = (on_map(from), on_map(to));
        match self.outside {
            Outside::Open(_) | Outside::Space(_) => a.distance_3d(b),
            _ => a.distance_xz(b),
        }
    }

    /// Authoritatively validates a movement intent over `dt_secs`.
    ///
    /// The position of an intent is relative to the building of the cell it names, or to that of the
    /// current cell if it names none. Without surroundings, this is
    /// [`CollisionWorld::validate_move`] of the building.
    pub fn validate_move(
        &self,
        current: &MoveState,
        intent: &MoveIntent,
        dt_secs: f32,
    ) -> MoveVerdict {
        let verdict = match &self.outside {
            Outside::Closed => self.move_within_building(current, intent, dt_secs),
            Outside::Space(space) => self.fly(space, current, intent, dt_secs),
            _ => self.move_anywhere(current, intent, dt_secs),
        };
        verdict.unwrap_or_else(|reason| {
            let spawn = self.default_spawn();
            let (corrected_cell_id, corrected_position) = match spawn {
                Some(spawn) if !current.position.is_finite() => (spawn.cell_id, spawn.pos),
                _ => (current.cell_id, current.position),
            };
            MoveVerdict::Rejected {
                reason,
                corrected_cell_id,
                corrected_position,
            }
        })
    }

    fn move_within_building(
        &self,
        current: &MoveState,
        intent: &MoveIntent,
        dt_secs: f32,
    ) -> Result<MoveVerdict, RejectReason> {
        let region = self.region(current.cell_id);
        let Some(Region::Inside(index, cell)) = region else {
            return Err(RejectReason::UnknownCell);
        };
        let building = &self.buildings[index];
        let hint = match intent.cell_id.map(|hint| self.region(hint)) {
            Some(Some(Region::Inside(there, cell))) if there == index => Some(cell),
            Some(Some(_)) => return Err(RejectReason::InvalidPortalTransition),
            Some(None) => return Err(RejectReason::UnknownCell),
            None => None,
        };
        let from = MoveState {
            cell_id: cell,
            ..*current
        };
        let to = MoveIntent {
            cell_id: hint,
            ..*intent
        };
        match building.mesh.validate_move(&from, &to, dt_secs) {
            MoveVerdict::Accepted {
                cell_id,
                position,
                yaw,
            } => Ok(MoveVerdict::Accepted {
                cell_id: building.first_cell + cell_id,
                position,
                yaw,
            }),
            MoveVerdict::Rejected { reason, .. } => Err(reason),
        }
    }

    /// Whether a ship touches nothing solid on the straight way between two places.
    fn is_clear(&self, space: &Airspace, from: Vec3, to: Vec3) -> bool {
        let clearance = f64::from(space.clearance);
        let mut solids = self.solids_outdoors();
        !solids.any(|solid| solid.is_struck(from, to, clearance))
    }

    /// Moves in every direction, with nothing below that one could stand on.
    fn fly(
        &self,
        space: &Airspace,
        current: &MoveState,
        intent: &MoveIntent,
        dt_secs: f32,
    ) -> Result<MoveVerdict, RejectReason> {
        let (from, to) = (current.position, intent.position);
        if !from.is_finite() || !to.is_finite() || !intent.yaw.is_finite() {
            return Err(RejectReason::NonFiniteCoordinates);
        }
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return Err(RejectReason::InvalidDeltaTime);
        }
        if intent.cell_id.unwrap_or(0) != 0 {
            return Err(RejectReason::UnknownCell);
        }
        let metres = f64::from(from.distance_3d(to));
        let reach = self.metadata.max_run_speed * DEFAULT_SPEED_TOLERANCE * dt_secs;
        if metres > f64::from(ZERO_DIST_EPS) && metres > f64::from(reach) {
            return Err(RejectReason::SpeedExceeded);
        }
        if !space.bounds.contains(to) {
            return Err(RejectReason::OutOfFloor);
        }
        let clearance = f64::from(space.clearance);
        // Whoever something solid was moved onto can get out of it. Nobody else gets into anything.
        let blocked = self.solids_outdoors().any(|solid| {
            !solid.is_struck(from, from, clearance)
                && (solid.is_struck(from, to, clearance) || solid.is_struck(to, to, clearance))
        });
        if blocked {
            return Err(RejectReason::WallCollision);
        }
        Ok(MoveVerdict::Accepted {
            cell_id: 0,
            position: to.normalize_zero(),
            yaw: intent.yaw,
        })
    }

    fn move_anywhere(
        &self,
        current: &MoveState,
        intent: &MoveIntent,
        dt_secs: f32,
    ) -> Result<MoveVerdict, RejectReason> {
        let finite = [current.yaw, intent.yaw].iter().all(|yaw| yaw.is_finite());
        if !finite || !current.position.is_finite() || !intent.position.is_finite() {
            return Err(RejectReason::NonFiniteCoordinates);
        }
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return Err(RejectReason::InvalidDeltaTime);
        }
        let known = |cell_id| self.region(cell_id).ok_or(RejectReason::UnknownCell);
        let from = known(current.cell_id)?;
        let said = known(intent.cell_id.unwrap_or(current.cell_id))?;
        let there = MoveState {
            cell_id: self.cell_id(said),
            position: intent.position,
            yaw: intent.yaw,
        };
        let goal = Goal {
            region: said,
            position: intent.position,
            yaw: intent.yaw,
            metres: self.distance(current, &there),
            start: self.placement(from).to_map(current.position),
        };
        let reach = self.metadata.max_run_speed * DEFAULT_SPEED_TOLERANCE * dt_secs;
        let too_far = |metres: f32| metres > ZERO_DIST_EPS && metres > reach;
        if too_far(goal.metres) {
            return Err(RejectReason::SpeedExceeded);
        }
        // The way can end in another region than the client says, where it counts for more.
        let settle = |arrival: &Arrival| {
            let there = self.settle(arrival, &goal)?;
            if too_far(self.distance(current, &there)) {
                return Err(RejectReason::SpeedExceeded);
            }
            let MoveState {
                cell_id,
                position,
                yaw,
            } = there;
            Ok(MoveVerdict::Accepted {
                cell_id,
                position,
                yaw,
            })
        };

        let walker = Walker {
            region: from,
            at: flat(current.position),
            y: current.position.y.into(),
            door: None,
        };
        // Whoever stands in a door is on the side that the client says, unless they go further in.
        // In front of it, they still have to get there, past whatever is in the way.
        if said.building() != from.building() {
            let door = self.door_between(from, said, walker.at, walker.y);
            let door = door.filter(|(index, door)| match said {
                Region::Outside => !self.goes_in(*index, door, &walker, &goal),
                Region::Inside(..) => self.is_behind(*index, door, &walker),
            });
            if let Some((index, door)) = door {
                let region = match said {
                    Region::Outside => Region::Outside,
                    Region::Inside(..) => Region::Inside(index, door.cell),
                };
                let base = self.placement(region);
                let on_map = self.placement(from).map_point(walker.at);
                let through = Walker {
                    region,
                    at: base.local_point(on_map),
                    y: door.y - f64::from(base.position.y),
                    door: Some((index, door.portal)),
                };
                let arrived = self.walk(through, &goal);
                let settled = arrived.and_then(|arrival| settle(&arrival));
                if settled.is_ok() {
                    return settled;
                }
            }
        }

        let arrived = self.walk(self.over_threshold(walker, &goal), &goal)?;
        let at_door = || {
            let (at, y) = (flat(goal.position), goal.position.y);
            self.door_between(said, arrived.walker.region, at, y.into())
        };
        if said != arrived.walker.region && said != from && at_door().is_none() {
            return Err(RejectReason::InvalidPortalTransition);
        }
        settle(&arrived)
    }

    /// The door from one region to the other that somebody in the first one is at.
    fn door_between(&self, from: Region, to: Region, at: Point, y: f64) -> Option<(usize, &Door)> {
        let index = match (from.building(), to.building()) {
            (Some(index), None) | (None, Some(index)) => index,
            _ => return None,
        };
        let base = self.placement(from);
        let y = y + f64::from(base.position.y);
        let door = self.buildings[index].door_near(base.map_point(at), y)?;
        Some((index, door))
    }

    /// Whether somebody at a door of a building is in it, or already in the room behind it.
    fn is_behind(&self, index: usize, door: &Door, walker: &Walker) -> bool {
        let building = &self.buildings[index];
        let on_map = self.placement(walker.region).map_point(walker.at);
        let (x, z) = building.placement.local_point(on_map);
        let room = building.mesh.cell(door.cell);
        room.is_some_and(|room| cell_contains_xz(room, x as f32, z as f32))
    }

    /// Whether somebody at a door of a building goes further into its rooms.
    fn goes_in(&self, index: usize, door: &Door, walker: &Walker, goal: &Goal) -> bool {
        let start = self.placement(walker.region).map_point(walker.at);
        let end = flat(self.goal_in(Region::Outside, goal));
        let building = &self.buildings[index];
        let (x, z) = building.placement.local_point(end);
        let mut inside = building.mesh.cells.iter().filter(|cell| cell.cell_id != 0);
        door.distance(end) > door.distance(start) + 1e-3
            && inside.any(|cell| cell_contains_xz(cell, x as f32, z as f32))
    }

    /// Puts somebody inside who counts as outdoors, but goes further in from the inner side of a
    /// threshold.
    fn over_threshold(&self, walker: Walker, goal: &Goal) -> Walker {
        if walker.region != Region::Outside {
            return walker;
        }
        let near = self.buildings.iter().enumerate();
        let near = near.filter(|(_, building)| building.is_near(walker.at, walker.at));
        for (index, building) in near {
            let Some(door) = building.door_near(walker.at, walker.y) else {
                continue;
            };
            if self.is_behind(index, door, &walker) && self.goes_in(index, door, &walker, goal) {
                return Walker {
                    region: Region::Inside(index, door.cell),
                    at: building.placement.local_point(walker.at),
                    y: door.y - f64::from(building.placement.position.y),
                    door: Some((index, door.portal)),
                };
            }
        }
        walker
    }

    /// The goal relative to the building of a region, exactly where somebody is put who gets there in
    /// that region.
    fn goal_in(&self, region: Region, goal: &Goal) -> Vec3 {
        if region.building() == goal.region.building() {
            return goal.position;
        }
        let on_map = self.placement(goal.region).to_map(goal.position);
        self.placement(region).from_map(on_map)
    }

    /// Follows the straight way to `goal` through doors, up to the region that it ends in.
    fn walk(&self, mut walker: Walker, goal: &Goal) -> Result<Arrival, RejectReason> {
        for _ in 0..=MAX_DOORS {
            let next = match walker.region {
                Region::Outside => self.cross_outdoors(&walker, goal)?,
                Region::Inside(index, cell) => self.cross_cell(&walker, index, cell, goal)?,
            };
            match next {
                Next::Door(next) => walker = next,
                Next::Goal(floor) => return Ok(Arrival { walker, floor }),
            }
        }
        Err(RejectReason::InvalidPortalTransition)
    }

    /// Goes outdoors up to the first door on the way, or to the goal if there is none.
    fn cross_outdoors(&self, walker: &Walker, goal: &Goal) -> Result<Next, RejectReason> {
        let there = self.goal_in(Region::Outside, goal);
        let whole = Leg {
            a: walker.at,
            b: flat(there),
            height: Curve::straight(walker.y, there.y.into()),
        };
        let highest = self.highest(walker, there, goal.metres);
        let (a, b) = (whole.a, whole.b);
        let length = (b.0 - a.0).hypot(b.1 - a.1);
        let near = || {
            let buildings = self.buildings.iter().enumerate();
            buildings.filter(|(_, building)| building.is_near(a, b))
        };

        let mut first: Option<(f64, usize, &Door)> = None;
        for (index, building) in near() {
            for door in &building.doors {
                if walker.door == Some((index, door.portal)) {
                    continue;
                }
                let Some(t) = crossing(a, b, door.a, door.b) else {
                    continue;
                };
                if !door.is_beside(self.height_on(&whole, t, highest)) {
                    continue;
                }
                // Not when coming from the inside, or when stopping on the threshold.
                let before = building.placement.local_point(whole.at(t - 0.01 / length));
                let from_inside = building
                    .mesh
                    .cell(door.cell)
                    .is_some_and(|cell| cell_contains_xz(cell, before.0 as f32, before.1 as f32));
                let stops = t >= 1.0 - SEG_EPS && goal.region.building() != Some(index);
                if !from_inside && !stops && first.is_none_or(|(best, ..)| t < best) {
                    first = Some((t, index, door));
                }
            }
        }
        let floor = match first {
            Some(_) => None,
            None => self.floor_outdoors(there, highest),
        };
        let end = first.map_or(1.0, |(t, ..)| t);
        let end_y = match floor {
            Some(floor) => floor.into(),
            None => self.height_on(&whole, end, highest),
        };
        let way = Leg {
            b: if first.is_some() { whole.at(end) } else { b },
            height: Curve::straight(walker.y, end_y),
            ..whole
        };

        for (_, building) in near() {
            let mut walls = building.walls.iter();
            let stopped = walls.any(|(c, d, floor)| {
                wall_stops(way.a, way.b, *c, *d, first.is_some()) && {
                    let there = crossing(way.a, way.b, *c, *d).unwrap_or(1.0);
                    let y = self.height_on(&way, there, highest);
                    *floor < y + BODY_HEIGHT && *floor + STOREY > y
                }
            });
            if stopped {
                return Err(RejectReason::WallCollision);
            }
        }
        if let Outside::Ground(ground) = &self.outside {
            self.cross_ground(ground, &way, highest)?;
        }
        let mut legs = self.legs(&way, highest);
        // What one stands on can change at the goal itself, as at the edge of a porch.
        legs.extend(floor.map(|floor| Leg {
            a: b,
            b,
            height: Curve::level(floor.into()),
        }));
        // Whoever is inside of something already, as it was put there, can get out. In a door that they
        // only come through, they are not.
        let (from, from_y) = (flat(goal.start), goal.start.y.into());
        let solids = self.solids_outdoors();
        let mut solids =
            solids.filter(|solid| solid.is_near(way.a, way.b) && !solid.holds(from, from_y));
        let start = way.part((0.0, 0.0), way.height);
        let mut rooms = near().filter(|(_, building)| !building.is_entered(&start));
        if solids.any(|solid| legs.iter().any(|leg| solid.stops(leg)))
            || rooms.any(|(_, building)| legs.iter().any(|leg| building.is_entered(leg)))
        {
            return Err(RejectReason::WallCollision);
        }
        Ok(match first {
            Some((_, index, door)) => Next::Door(Walker {
                region: Region::Inside(index, door.cell),
                at: self.buildings[index].placement.local_point(way.b),
                y: door.y - f64::from(self.buildings[index].placement.position.y),
                door: Some((index, door.portal)),
            }),
            None => Next::Goal(floor),
        })
    }

    /// The highest porch that somebody outdoors can get onto on a way of so many metres.
    fn highest(&self, walker: &Walker, there: Vec3, metres: f32) -> f64 {
        // One that is exactly as high counts, however that is rounded. Positions and the length of
        // the way are the less exact the further they are from the middle of the map.
        const ROUNDING: f64 = 4.0 * f32::EPSILON as f64;
        let highest = walker.y + f64::from(self.metadata.step_height) + f64::from(metres);
        let (from, to) = (walker.at, flat(there));
        let far = [highest, walker.y, from.0, from.1, to.0, to.1];
        let far = far.into_iter().map(f64::abs).fold(0.0, f64::max);
        highest + (far * ROUNDING).max(1e-6)
    }

    /// How high somebody is put who says to be at a position outdoors, if they can get onto porches
    /// up to `highest`. `None` where visitors may not go.
    fn floor_outdoors(&self, position: Vec3, highest: f64) -> Option<f32> {
        let Outside::Ground(ground) = &self.outside else {
            return Some(position.y);
        };
        let footing = self.footing(ground, flat(position), position.y.into(), highest);
        footing.map(|height| height as f32)
    }

    /// How high somebody is on a way outdoors: on what one stands on there, or, in empty space and
    /// in water, on the straight line.
    fn height_on(&self, way: &Leg, t: f64, highest: f64) -> f64 {
        let y = way.y(t);
        let Outside::Ground(ground) = &self.outside else {
            return y;
        };
        self.footing(ground, way.at(t), y, highest).unwrap_or(y)
    }

    /// The porches that a way goes over: where, and how high they are along the way.
    fn porches(&self, way: &Leg) -> Vec<(Part, Curve)> {
        let near = self.buildings.iter().filter(|b| b.is_near(way.a, way.b));
        let porches = near.flat_map(|building| {
            let porch = building.mesh.cell(0).into_iter();
            let floors = porch.flat_map(|cell| &cell.triangles);
            let place = |point| building.placement.local_point(point);
            let (a, b) = (place(way.a), place(way.b));
            let below = Curve::level(-f64::from(building.placement.position.y));
            floors.filter_map(move |floor| {
                let (part, height) = way_over(floor, a, b)?;
                Some((part, height.above(&below)))
            })
        });
        porches.collect()
    }

    /// The parts of a way over the ground, each with the porch that one is on all through it, or
    /// `None` on the ground.
    fn stretches(&self, ground: &Ground, way: &Leg, highest: f64) -> Vec<(Stretch, Option<Curve>)> {
        let porches = self.porches(way);
        // Where one gets from being nearer to one height to being nearer to another.
        let nearer = |one: &Curve, other: &Curve| {
            let halfway = one.above(&way.height).above(&way.height.above(other));
            one.above(other).zeros().chain(halfway.zeros())
        };
        let mut between_porches = Vec::new();
        for (index, (part, porch)) in porches.iter().enumerate() {
            for (other_part, other) in &porches[index + 1..] {
                if part.0 < other_part.1 && other_part.0 < part.1 {
                    between_porches.extend(nearer(porch, other));
                }
            }
        }
        let limit = Curve::level(highest);
        let water = ground.water.map(|water| Curve::level(water.into()));
        let stretches = ground.stretches(way.a, way.b, |earth| {
            let mut cuts = between_porches.clone();
            for ((first, last), porch) in &porches {
                cuts.extend([*first, *last]);
                cuts.extend(porch.above(&limit).zeros());
                for other in [Some(*earth), water].into_iter().flatten() {
                    cuts.extend(nearer(porch, &other));
                }
            }
            cuts
        });
        let on_porch = |stretch: Stretch| {
            let t = middle(stretch.part);
            (stretch, self.porch_at(ground, way, &porches, t, highest))
        };
        stretches.into_iter().map(on_porch).collect()
    }

    /// The porch that somebody on a way is on there, chosen as by [`footing`](Self::footing). It is
    /// one of those that the way is divided at, so that no rounding puts anyone on another one.
    fn porch_at(
        &self,
        ground: &Ground,
        way: &Leg,
        porches: &[(Part, Curve)],
        t: f64,
        highest: f64,
    ) -> Option<Curve> {
        let y = way.y(t);
        let earth = earth_at(ground, way.at(t), y)?;
        let here = porches.iter().filter(|(part, _)| part.0 < t && t < part.1);
        let here = here.map(|(_, porch)| *porch);
        nearest_porch(here, |porch| porch.at(t), y, earth, highest)
    }

    /// A way outdoors in parts, each at the height of what one stands on or swims in there.
    fn legs(&self, way: &Leg, highest: f64) -> Vec<Leg> {
        let Outside::Ground(ground) = &self.outside else {
            return vec![*way];
        };
        let mut legs = Vec::new();
        let mut reached = 0.0;
        for (stretch, porch) in self.stretches(ground, way, highest) {
            // Beyond the samples, nobody knows the ground.
            for gap in split((reached, stretch.part.0), []) {
                legs.push(way.part(gap, way.height));
            }
            reached = stretch.part.1;
            if let Some(porch) = porch {
                legs.push(way.part(stretch.part, porch));
                continue;
            }
            let Some(water) = ground.water.filter(|_| stretch.submerged) else {
                legs.push(way.part(stretch.part, stretch.ground));
                continue;
            };
            // Under water, one goes straight on, unless the ground or the surface is in the way.
            let surface = Curve::level(water.into());
            let bottom = way.height.above(&stretch.ground);
            let top = way.height.above(&surface);
            for part in split(stretch.part, bottom.zeros().chain(top.zeros())) {
                let t = middle(part);
                let height = if bottom.at(t) < 0.0 {
                    stretch.ground
                } else if top.at(t) > 0.0 {
                    surface
                } else {
                    way.height
                };
                legs.push(way.part(part, height));
            }
        }
        for gap in split((reached, 1.0), []) {
            legs.push(way.part(gap, way.height));
        }
        legs
    }

    /// Checks every square of the ground on a way.
    fn cross_ground(&self, ground: &Ground, way: &Leg, highest: f64) -> Result<(), RejectReason> {
        let limit = ground.max_slope.map_or(f64::INFINITY, f64::from) + 1e-6;
        // Whoever starts on ground that nobody can walk on can leave it.
        let mut free = !ground.blocks(way.a.0, way.a.1);
        for (stretch, porch) in self.stretches(ground, way, highest) {
            if stretch.blocked && free {
                return Err(RejectReason::WallCollision);
            }
            free |= !stretch.blocked;
            if !stretch.submerged
                && stretch.ends.iter().any(|end| end.steepness > limit)
                && stretch.ends.iter().any(|end| end.climb > LEVEL)
                && porch.is_none()
            {
                return Err(RejectReason::StepHeightExceeded);
            }
        }
        if free && ground.blocks(way.b.0, way.b.1) {
            return Err(RejectReason::WallCollision);
        }
        Ok(())
    }

    /// Goes through a cell up to the first door on the way, or to the goal if there is none.
    fn cross_cell(
        &self,
        walker: &Walker,
        index: usize,
        cell: u32,
        goal: &Goal,
    ) -> Result<Next, RejectReason> {
        let building = &self.buildings[index];
        let unknown = RejectReason::UnknownCell;
        let mesh: &CellMesh = building.mesh.cell(cell).ok_or(unknown)?;
        let (a, b) = (walker.at, flat(self.goal_in(walker.region, goal)));
        // From within a door to the outside, only going out leads out, whatever the client says.
        const IN_DOOR: f64 = 1e-3;
        let in_door = mesh.portals.iter().any(|door| {
            let distance = point_to_segment_dist_2d(a, flat(door.start), flat(door.end));
            door.target_cell_id == 0 && distance <= IN_DOOR
        });
        let hint = match goal.region {
            Region::Outside => (!in_door).then_some(0),
            Region::Inside(there, cell) => (there == index).then_some(cell),
        };
        let came_through = walker.door.filter(|(at, _)| *at == index);
        let came_through = came_through.map(|(_, portal)| portal);
        let Some((t, door)) = find_earliest_portal_crossing(mesh, a, b, came_through, hint) else {
            let stopped = segment_hits_wall(mesh, a, b);
            return if stopped {
                Err(RejectReason::WallCollision)
            } else {
                Ok(Next::Goal(None))
            };
        };
        let until = (a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1));
        if t > SEG_EPS && segment_hits_wall(mesh, a, until) {
            return Err(RejectReason::WallCollision);
        }
        let door_id = Some((index, door.portal_id));
        Ok(Next::Door(match door.target_cell_id {
            0 => Walker {
                region: Region::Outside,
                at: building.placement.map_point(until),
                y: f64::from(door.start.y) + f64::from(building.placement.position.y),
                door: door_id,
            },
            next => Walker {
                region: Region::Inside(index, next),
                at: until,
                y: walker.y,
                door: door_id,
            },
        }))
    }

    /// Puts someone who got to the region of the goal on the floor there.
    fn settle(&self, arrival: &Arrival, goal: &Goal) -> Result<MoveState, RejectReason> {
        let Arrival { walker, floor } = arrival;
        let position = self.goal_in(walker.region, goal);
        let yaw = if walker.region.building() == goal.region.building() {
            goal.yaw
        } else {
            let (said, base) = (self.placement(goal.region), self.placement(walker.region));
            turned(goal.yaw + said.yaw - base.yaw)
        };
        let from = walker.y as f32;
        let y = match (walker.region, &self.outside) {
            (Region::Inside(index, cell), _) => {
                let mesh = self.buildings[index].mesh.cell(cell);
                let mesh = mesh.ok_or(RejectReason::UnknownCell)?;
                let step = self.metadata.step_height;
                sample_snapped_floor_y(mesh, position.x, position.z, from, position.y, step)?
            }
            (Region::Outside, Outside::Closed | Outside::Space(_)) => {
                return Err(RejectReason::UnknownCell)
            }
            (Region::Outside, Outside::Open(bounds)) => {
                if !in_box(bounds, position) {
                    return Err(RejectReason::OutOfFloor);
                }
                position.y
            }
            (Region::Outside, Outside::Ground(_)) => {
                let floor = floor.ok_or(RejectReason::OutOfFloor)?;
                if (floor - position.y).abs() > HEIGHT_REACH {
                    return Err(RejectReason::StepHeightExceeded);
                }
                floor
            }
        };
        Ok(MoveState {
            cell_id: self.cell_id(walker.region),
            position: Vec3::new(position.x, y, position.z).normalize_zero(),
            yaw,
        })
    }

    /// How high somebody stands who says to be at a place outdoors: on the porch or the ground,
    /// whichever is nearer. `None` where visitors may not go.
    fn footing(&self, ground: &Ground, point: Point, y: f64, highest: f64) -> Option<f64> {
        let earth = earth_at(ground, point, y)?;
        let near = self.buildings.iter().filter(|b| b.is_near(point, point));
        let porches = near.flat_map(|building| building.porches(point));
        let porch = nearest_porch(porches, |porch| *porch, y, earth, highest);
        Some(porch.unwrap_or(earth))
    }

    /// Bytes that differ between any two scenes that visitors move through differently. For
    /// [a single interior](Self::is_single_interior), those of its `.sgcol` file.
    pub fn to_bytes(&self) -> Result<Vec<u8>, CollisionError> {
        if self.is_single_interior() {
            let mut mesh = self.buildings[0].mesh.clone();
            mesh.metadata = self.metadata.clone();
            mesh.spawns = self.spawns.clone();
            return mesh.to_bytes();
        }
        let mut bytes = b"scene 1\n".to_vec();
        let numbers = |bytes: &mut Vec<u8>, numbers: &[f32]| {
            bytes.extend(numbers.iter().flat_map(|number| number.to_le_bytes()));
        };
        match &self.outside {
            Outside::Closed => bytes.push(0),
            Outside::Open(Aabb { min, max }) => {
                bytes.push(1);
                numbers(&mut bytes, &[min.x, min.y, min.z, max.x, max.y, max.z]);
            }
            Outside::Space(Airspace { bounds, clearance }) => {
                bytes.push(3);
                numbers(&mut bytes, &[*clearance]);
                match bounds {
                    Bounds::Box(Aabb { min, max }) => {
                        bytes.push(0);
                        numbers(&mut bytes, &[min.x, min.y, min.z, max.x, max.y, max.z]);
                    }
                    Bounds::Sphere { center, radius } => {
                        bytes.push(1);
                        numbers(&mut bytes, &[center.x, center.y, center.z, *radius]);
                    }
                }
            }
            Outside::Ground(ground) => {
                bytes.push(2);
                let samples = ground.to_bytes();
                bytes.extend((samples.len() as u64).to_le_bytes());
                bytes.extend(samples);
                let Ground { area, .. } = ground;
                numbers(&mut bytes, &area.min);
                numbers(&mut bytes, &area.max);
                for limit in [ground.water, ground.max_slope] {
                    bytes.push(limit.is_some().into());
                    numbers(&mut bytes, &[limit.unwrap_or_default()]);
                }
            }
        }
        let place = |bytes: &mut Vec<u8>, at: &Placement| {
            let Placement { position, yaw } = at;
            numbers(bytes, &[position.x, position.y, position.z, *yaw]);
        };
        let solids: Vec<&Solid> = self.solids_outdoors().collect();
        bytes.extend((solids.len() as u64).to_le_bytes());
        for solid in solids {
            place(&mut bytes, &solid.placement);
            let shape = match solid.shape {
                Shape::Circle { radius } => [0.0, radius, radius, solid.height],
                Shape::Box { width, depth } => [1.0, width, depth, solid.height],
                Shape::Sphere { radius } => [2.0, radius, radius, 0.0],
            };
            numbers(&mut bytes, &shape);
        }
        // Every building, and the spawns and limits of the scene in a file of its own.
        let own = CollisionWorld {
            metadata: self.metadata.clone(),
            cells: Vec::new(),
            spawns: self.spawns.clone(),
        };
        let meshes = self.buildings.iter().map(|building| &building.mesh);
        for mesh in meshes.chain([&own]) {
            let file = mesh.to_bytes()?;
            bytes.extend((file.len() as u64).to_le_bytes());
            bytes.extend(file);
        }
        for building in &self.buildings {
            place(&mut bytes, &building.placement);
        }
        Ok(bytes)
    }
}

fn in_box(bounds: &Aabb, position: Vec3) -> bool {
    bounds.contains_xz(position.x, position.z, 0.0)
        && (bounds.min.y..=bounds.max.y).contains(&position.y)
}

/// The same direction as an angle from half a turn to the left to half a turn to the right.
fn turned(yaw: f32) -> f32 {
    let yaw = f64::from(yaw);
    (yaw - TAU * (yaw / TAU).round()) as f32
}

/// How far along the way from `a` to `b` it meets the segment from `c` to `d`, from 0 to 1.
fn crossing(a: Point, b: Point, c: Point, d: Point) -> Option<f64> {
    let (t, u) = intersect_segments_2d(a, b, c, d)?;
    let along = -SEG_EPS..=1.0 + SEG_EPS;
    (along.contains(&t) && along.contains(&u)).then_some(t.clamp(0.0, 1.0))
}

/// Whether a wall is in the way from `a` to `b`, or too close to its end. An end that is in a door
/// may be close to the wall beside it.
fn wall_stops(a: Point, b: Point, c: Point, d: Point, ends_in_door: bool) -> bool {
    let (before, after) = (
        point_to_segment_dist_2d(a, c, d),
        point_to_segment_dist_2d(b, c, d),
    );
    if ends_in_door {
        let t = crossing(a, b, c, d);
        return t.is_some_and(|t| t < 1.0 - 1e-3) && before > 1e-6;
    }
    // Coming out of a door, one starts close to the wall beside it.
    if before < WALL_MARGIN {
        return after < before;
    }
    after < WALL_MARGIN || crossing(a, b, c, d).is_some()
}
