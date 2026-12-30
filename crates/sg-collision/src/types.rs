use serde::{Deserialize, Serialize};

/// Right-handed Y-up 3D vector in building-local meters.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    #[inline]
    pub fn distance_xz(self, other: Self) -> f32 {
        let dx = (other.x - self.x) as f64;
        let dz = (other.z - self.z) as f64;
        dx.hypot(dz) as f32
    }

    #[inline]
    pub fn distance_3d(self, other: Self) -> f32 {
        let dx = (other.x - self.x) as f64;
        let dy = (other.y - self.y) as f64;
        let dz = (other.z - self.z) as f64;
        (dx * dx + dy * dy + dz * dz).sqrt() as f32
    }

    #[inline]
    pub fn normalize_zero(self) -> Self {
        Self {
            x: if self.x == 0.0 { 0.0 } else { self.x },
            y: if self.y == 0.0 { 0.0 } else { self.y },
            z: if self.z == 0.0 { 0.0 } else { self.z },
        }
    }
}

/// Axis-aligned bounding box for a cell mesh.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Aabb {
    pub min: Vec3,
    pub max: Vec3,
}

impl Aabb {
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Self> {
        let mut iter = points.into_iter();
        let first = iter.next()?;
        let mut min = first;
        let mut max = first;
        for p in iter {
            min.x = min.x.min(p.x);
            min.y = min.y.min(p.y);
            min.z = min.z.min(p.z);
            max.x = max.x.max(p.x);
            max.y = max.y.max(p.y);
            max.z = max.z.max(p.z);
        }
        Some(Self {
            min: min.normalize_zero(),
            max: max.normalize_zero(),
        })
    }

    #[inline]
    pub fn contains_xz(&self, x: f32, z: f32, margin: f32) -> bool {
        x >= self.min.x - margin
            && x <= self.max.x + margin
            && z >= self.min.z - margin
            && z <= self.max.z + margin
    }
}

/// Walkable floor triangle with per-edge adjacency and optional portal linkage.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FloorTriangle {
    pub v0: Vec3,
    pub v1: Vec3,
    pub v2: Vec3,
    /// Neighbor triangle index per edge `(v0->v1, v1->v2, v2->v0)`, or `-1` if boundary.
    pub neighbors: [i32; 3],
    /// Portal ID per edge, or `-1` if not a portal edge.
    pub portal_ids: [i32; 3],
}

impl FloorTriangle {
    /// Returns the three directed edges `(v0->v1, v1->v2, v2->v0)`.
    #[inline]
    pub fn edges(&self) -> [(Vec3, Vec3); 3] {
        [(self.v0, self.v1), (self.v1, self.v2), (self.v2, self.v0)]
    }

    /// Computes barycentric coordinates `(u, v, w)` in the XZ plane for `(x, z)`.
    /// Returns `None` if the triangle is degenerate in XZ.
    pub fn barycentric_xz(&self, x: f32, z: f32) -> Option<(f64, f64, f64)> {
        let (x, z) = (x as f64, z as f64);
        let (x0, z0) = (self.v0.x as f64, self.v0.z as f64);
        let (x1, z1) = (self.v1.x as f64, self.v1.z as f64);
        let (x2, z2) = (self.v2.x as f64, self.v2.z as f64);
        let denom = (z1 - z2) * (x0 - x2) + (x2 - x1) * (z0 - z2);
        if denom.abs() < 1e-10 {
            return None;
        }
        let u = ((z1 - z2) * (x - x2) + (x2 - x1) * (z - z2)) / denom;
        let v = ((z2 - z0) * (x - x2) + (x0 - x2) * (z - z2)) / denom;
        let w = 1.0 - u - v;
        Some((u, v, w))
    }

    /// Returns interpolated floor height `y` if `(x, z)` lies within this triangle in XZ.
    pub fn sample_y(&self, x: f32, z: f32, bary_eps: f64) -> Option<f32> {
        let (u, v, w) = self.barycentric_xz(x, z)?;
        if u >= -bary_eps && v >= -bary_eps && w >= -bary_eps {
            let uc = u.clamp(0.0, 1.0);
            let vc = v.clamp(0.0, 1.0);
            let wc = w.clamp(0.0, 1.0);
            let sum = uc + vc + wc;
            let y = (uc * self.v0.y as f64 + vc * self.v1.y as f64 + wc * self.v2.y as f64) / sum;
            let y = y as f32;
            Some(if y == 0.0 { 0.0 } else { y })
        } else {
            None
        }
    }
}

/// Blocking wall or interior obstacle boundary segment.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WallSegment {
    pub start: Vec3,
    pub end: Vec3,
}

/// Passable portal doorway linking this cell to an adjacent cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortalEdge {
    pub portal_id: u32,
    pub target_cell_id: u32,
    pub start: Vec3,
    pub end: Vec3,
    pub polygon: Vec<Vec3>,
}

/// Compiled walkable and blocking collision geometry for a named interior cell.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CellMesh {
    pub cell_id: u32,
    pub name: String,
    pub triangles: Vec<FloorTriangle>,
    pub wall_segments: Vec<WallSegment>,
    pub portals: Vec<PortalEdge>,
    pub bounds: Aabb,
}

/// Named entry/spawn transform within a compiled scene.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SpawnPoint {
    pub name: String,
    pub cell_id: u32,
    pub pos: Vec3,
    pub yaw: f32,
}

/// Scene-wide physical movement limits and identity metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SceneMetadata {
    pub scene_id: String,
    pub max_walk_speed: f32,
    pub max_run_speed: f32,
    /// The highest step that one move can take, up or down.
    pub step_height: f32,
}

impl SceneMetadata {
    /// Enough for the stairs of the classic buildings: a client that reports a move twice a second
    /// gets up a whole flight between two reports, 0.77 m from the pit of the Mos Eisley cantina to
    /// its stage.
    pub const STEP_HEIGHT: f32 = 1.0;
}

impl Default for SceneMetadata {
    fn default() -> Self {
        Self {
            scene_id: "unnamed".to_string(),
            max_walk_speed: 2.5,
            max_run_speed: 6.0,
            step_height: Self::STEP_HEIGHT,
        }
    }
}

/// Compiled neutral collision world loaded by Shared Core from a `.sgcol` artifact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollisionWorld {
    pub metadata: SceneMetadata,
    pub cells: Vec<CellMesh>,
    pub spawns: Vec<SpawnPoint>,
}

impl CollisionWorld {
    pub fn cell(&self, cell_id: u32) -> Option<&CellMesh> {
        self.cells.iter().find(|c| c.cell_id == cell_id)
    }

    pub fn cell_by_name(&self, name: &str) -> Option<&CellMesh> {
        self.cells.iter().find(|c| c.name == name)
    }

    pub fn spawn(&self, name: &str) -> Option<&SpawnPoint> {
        self.spawns.iter().find(|s| s.name == name)
    }

    pub fn default_spawn(&self) -> Option<&SpawnPoint> {
        self.spawn("default").or_else(|| self.spawns.first())
    }
}

/// Current authoritative visitor transform before applying a movement intent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MoveState {
    pub cell_id: u32,
    pub position: Vec3,
    pub yaw: f32,
}

/// Candidate movement update submitted by an Origin Adapter.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MoveIntent {
    /// Optional client-reported cell ID; the validator resolves portals authoritatively.
    pub cell_id: Option<u32>,
    pub position: Vec3,
    pub yaw: f32,
}

/// Reason a candidate movement update was rejected by authoritative collision validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    NonFiniteCoordinates,
    InvalidDeltaTime,
    UnknownCell,
    SpeedExceeded,
    WallCollision,
    OutOfFloor,
    StepHeightExceeded,
    InvalidPortalTransition,
}

/// Authoritative verdict returned by `CollisionWorld::validate_move`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum MoveVerdict {
    Accepted {
        cell_id: u32,
        position: Vec3,
        yaw: f32,
    },
    Rejected {
        reason: RejectReason,
        corrected_cell_id: u32,
        corrected_position: Vec3,
    },
}
