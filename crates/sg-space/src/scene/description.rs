//! A scene as its creator writes it down, usually in a `scene.toml`.

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Map, Value};

/// A scene. Lengths are in metres, and angles in degrees: 0 looks north, along z, and 90 east.
///
/// Paths of client files are those that game clients use, as in `terrain/taanab.trn`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneDescription {
    /// Names the scene.
    pub scene: String,
    /// Folders with client files besides the one that the description is in, relative to that.
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// The asset pack of every building and object that does not name one.
    pub pack: Option<String>,
    pub world: WorldDescription,
    /// Without `ground`, `open` and `flight`, visitors stay within the buildings.
    pub ground: Option<GroundDescription>,
    pub open: Option<OpenDescription>,
    /// Makes it a scene that visitors fly through in ships, with neither ground nor buildings.
    pub flight: Option<FlightDescription>,
    #[serde(default)]
    pub movement: MovementDescription,
    #[serde(default, rename = "building")]
    pub buildings: Vec<BuildingDescription>,
    #[serde(default, rename = "object")]
    pub objects: Vec<ObjectDescription>,
    #[serde(default, rename = "solid")]
    pub solids: Vec<SolidDescription>,
    /// Visitors arrive at the one called `default`, or else at the first.
    #[serde(default, rename = "spawn")]
    pub spawns: Vec<SpawnDescription>,
    #[serde(default, rename = "include")]
    pub includes: Vec<IncludeDescription>,
}

/// What clients load around the buildings.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldDescription {
    pub terrain: String,
    /// The asset pack with the terrain. Without one, clients must have exactly this terrain
    /// installed already.
    pub pack: Option<String>,
    /// The time of day when a visitor arrives, as in `18:30`.
    #[serde(default = "noon")]
    pub time: String,
}

fn noon() -> String {
    "12:00".into()
}

/// The ground outdoors. It needs either `heights` or `flat`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroundDescription {
    /// A `.sgground` file, relative to the description.
    pub heights: Option<String>,
    /// The height of ground that is the same everywhere.
    pub flat: Option<f32>,
    /// Where visitors can go: the lowest x and z, and the highest x and z.
    pub area: Option<[f32; 4]>,
    /// The height of the water. Without it, that of the terrain.
    pub water: Option<f32>,
    /// The steepest ground that one can walk up, in degrees.
    pub max_slope: Option<f32>,
}

/// Empty space that visitors move through in every direction.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenDescription {
    /// The lowest x and z, and the highest x and z.
    pub area: [f32; 4],
    pub low: f32,
    pub high: f32,
}

/// Space that ships fly through. It ends either at a `radius` or at an `area` with `low` and
/// `high`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlightDescription {
    /// The fastest that any ship flies, in metres per second.
    pub speed: f32,
    pub radius: Option<f32>,
    /// The middle of what `radius` is about.
    #[serde(default)]
    pub center: [f32; 3],
    /// The lowest x and z, and the highest x and z.
    pub area: Option<[f32; 4]>,
    pub low: Option<f32>,
    pub high: Option<f32>,
    /// How close the middle of a ship gets to anything solid.
    #[serde(default = "ship_clearance")]
    pub clearance: f32,
}

fn ship_clearance() -> f32 {
    10.0
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MovementDescription {
    /// The fastest that anyone runs, in metres per second.
    pub run_speed: f32,
    /// The highest step that one can take.
    pub step_height: f32,
}

impl Default for MovementDescription {
    fn default() -> Self {
        let limits = sg_collision::SceneMetadata::default();
        Self {
            run_speed: limits.max_run_speed,
            step_height: limits.step_height,
        }
    }
}

/// Where something is: `[x, y, z]`, or `[x, z]` on the ground or floor there. Relative to the
/// building for something in a cell.
#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum At {
    Exactly([f32; 3]),
    OnFloor([f32; 2]),
}

/// A cell by its number in the building, from 1 on, or by its name.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum CellDescription {
    Number(u32),
    Name(String),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuildingDescription {
    pub id: String,
    pub template: String,
    pub pack: Option<String>,
    /// The `.pob` file, if not the one that the template names.
    pub layout: Option<String>,
    pub at: At,
    #[serde(default)]
    pub yaw: f32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectDescription {
    /// Lets scripts find it.
    pub id: Option<String>,
    pub template: String,
    pub pack: Option<String>,
    #[serde(default)]
    pub name: String,
    /// What the radial menu calls using it. Without one, nobody can.
    #[serde(default)]
    pub use_label: String,
    /// How far away a visitor can use it, in metres, if not [`USE_RANGE`](crate::USE_RANGE).
    pub use_range: Option<f32>,
    pub at: At,
    /// Without one, it is outdoors.
    pub building: Option<String>,
    pub cell: Option<CellDescription>,
    #[serde(default)]
    pub yaw: f32,
    /// How far the nose is down. Only in a scene with `flight`, as is `roll`.
    #[serde(default)]
    pub pitch: f32,
    /// How far it leans to the left.
    #[serde(default)]
    pub roll: f32,
    /// Makes it stop visitors outdoors.
    pub solid: Option<ShapeDescription>,
    /// Scripts that run for this object.
    #[serde(default)]
    pub scripts: Vec<AttachedScript>,
    /// Anything that scripts should know about it.
    #[serde(default)]
    pub data: Map<String, Value>,
}

/// A script of a script package of the Shared Space, attached to something in the scene.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AttachedScript {
    pub package: String,
    pub script: String,
    #[serde(default)]
    pub args: Map<String, Value>,
}

/// Either a `radius` or a `size` of width and depth, with a `height`, or only a `sphere`.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShapeDescription {
    pub radius: Option<f32>,
    pub size: Option<[f32; 2]>,
    /// The radius of a ball around the place, for scenes with `flight`.
    pub sphere: Option<f32>,
    #[serde(default)]
    pub height: f32,
}

/// Something outdoors that nobody walks through, such as a rock that is part of the terrain.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SolidDescription {
    pub at: At,
    pub radius: Option<f32>,
    pub size: Option<[f32; 2]>,
    pub sphere: Option<f32>,
    #[serde(default)]
    pub height: f32,
    #[serde(default)]
    pub yaw: f32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpawnDescription {
    #[serde(default = "default_name")]
    pub name: String,
    pub at: At,
    pub building: Option<String>,
    pub cell: Option<CellDescription>,
    #[serde(default)]
    pub yaw: f32,
}

fn default_name() -> String {
    "default".into()
}

/// Buildings and objects from a file of the game's own tools.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IncludeDescription {
    /// A world snapshot, `.ws`, or an interior layout, `.ilf`.
    pub file: String,
    /// The asset pack of everything in it, if not that of the scene.
    pub pack: Option<String>,
    /// The building that an interior layout is for.
    pub building: Option<String>,
    /// The part of a world snapshot to take: the lowest x and z, and the highest x and z.
    pub area: Option<[f32; 4]>,
}
