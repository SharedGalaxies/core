//! Scenes: worlds that a creator describes as data, checked before anyone loads them.
//!
//! A [`SceneDescription`] names a terrain, the shape of the ground, and the buildings and objects
//! on it, by the files that the game's own tools make. [`build`] checks all of it against those
//! files and turns it into a [`Scene`] that a Shared Space can host, or says everything that is
//! wrong with it.

mod build;
pub mod catalogue;
mod description;
pub mod fixture;
mod formats;
mod generator;

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{Map, Value};
use sg_collision::{CollisionWorld, SceneCollision};
use sg_modules::{AssetPackId, AssetPackRequirement, INSTALLED_WORLD_PREFIX};
use sg_proto::{SceneBuilding, SceneEntity, SceneWorld};
use sha2::{Digest, Sha256};

pub use build::{build, BuiltScene, MAX_BUILDINGS, MAX_SCENE_OBJECTS};
pub use description::{
    At, AttachedScript, BuildingDescription, CellDescription, FlightDescription, GroundDescription,
    IncludeDescription, MovementDescription, ObjectDescription, OpenDescription, SceneDescription,
    ShapeDescription, SolidDescription, SpawnDescription, WorldDescription,
};
pub use formats::{check_environment, environment_path, world_name, Terrain, ENVIRONMENT_COLUMNS};

/// The files that game clients load, by their path there.
pub trait ClientFiles {
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

impl ClientFiles for BTreeMap<String, Vec<u8>> {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        self.get(path).cloned()
    }
}

/// What a Shared Space consists of before anyone is there.
#[derive(Clone, Debug)]
pub struct Scene {
    pub collision: SceneCollision,
    /// The terrain that clients load. Without one, the scene is a single interior, which every
    /// Origin Galaxy has a building for.
    pub world: Option<SceneWorld>,
    /// As clients are told about them, in the order of their cells.
    pub buildings: Vec<SceneBuilding>,
    /// The [things](SceneCollision::things) of `collision` are those of them that are solid, by
    /// their place in this list from 1 on.
    pub objects: Vec<SceneObject>,
}

/// An object that is part of a scene from the start.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneObject {
    /// What scripts find it by.
    pub id: Option<String>,
    /// Without `entity_id` and `module_id`, which the Shared Space sets.
    pub entity: SceneEntity,
    /// How far away a visitor can use it, in metres, if not [`USE_RANGE`](crate::USE_RANGE).
    pub use_range: Option<f32>,
    pub scripts: Vec<AttachedScript>,
    pub data: Map<String, Value>,
}

/// The interior of a single building.
impl From<CollisionWorld> for Scene {
    fn from(interior: CollisionWorld) -> Self {
        Self {
            collision: interior.into(),
            world: None,
            buildings: Vec::new(),
            objects: Vec::new(),
        }
    }
}

/// Something wrong with a scene, and where.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    /// The part of the description, as in "building `hall`".
    pub part: String,
    pub message: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.part, self.message)
    }
}

/// Why a scene cannot be used. Names every problem at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrokenScene {
    pub scene: String,
    pub problems: Vec<Problem>,
}

impl fmt::Display for BrokenScene {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the scene `{}` cannot be used", self.scene)?;
        for problem in &self.problems {
            write!(f, "\n  - {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for BrokenScene {}

/// The asset pack that stands for a world which clients have installed with the game.
pub fn installed_world_pack(world_name: &str) -> AssetPackId {
    format!("{INSTALLED_WORLD_PREFIX}{world_name}.v1")
        .as_str()
        .into()
}

/// The fingerprint of a terrain file. Two galaxies often ship different files of the same name.
pub fn terrain_hash(file: &[u8]) -> String {
    format!("sha256:{}", hex_sha256(file))
}

/// Whether a client with these files can safely load a world, and under which fingerprint it then
/// has the pack of [`installed_world_pack`]. The error says what keeps it from loading.
pub fn check_installed_world(files: &dyn ClientFiles, world_name: &str) -> Result<String, String> {
    let path = format!("terrain/{world_name}.trn");
    let terrain = files.read(&path).ok_or("there is no such terrain")?;
    if Terrain::read_as(world_name, &terrain)?.is_space {
        // Its sky is part of the terrain.
        return Ok(terrain_hash(&terrain));
    }
    let path = environment_path(world_name);
    let environment = files.read(&path);
    let environment = environment.ok_or_else(|| format!("`{path}` is missing"))?;
    check_environment(&environment).map_err(|error| format!("`{path}`: {error}"))?;
    Ok(terrain_hash(&terrain))
}

/// The requirement that a client has exactly this terrain installed.
fn installed_world(world_name: &str, terrain: &[u8]) -> AssetPackRequirement {
    let pack = AssetPackRequirement::local(installed_world_pack(world_name));
    pack.with_catalog_hash(terrain_hash(terrain))
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}
