//! What visitors can walk on and what stops them.
//!
//! Buildings are compiled from `.pob` and `.flr` files, one alone to a `.sgcol` file. A
//! [`SceneCollision`] puts any number of them on a [`Ground`], or into empty space. Ships fly
//! through an [`Airspace`] instead.

pub mod error;
pub mod fixture;
pub mod format;
pub mod ground;
pub mod iff;
pub mod pob_flr;
pub mod runtime;
pub mod scene;
pub mod types;

pub use error::CollisionError;
pub use fixture::{
    classic_cantina_collision, classic_cantina_iff_fixture, house_iff_fixture, IffFixture,
};
pub use format::{SGCOL_MAGIC, SGCOL_VERSION};
pub use ground::{Area, Ground, GroundError, SGGROUND_MAGIC, SGGROUND_VERSION};
pub use pob_flr::{
    compile_building, compile_pob_flr, compile_pob_flr_from_dir, floor_files, BuildingLayout,
    CompileOptions,
};
pub use runtime::DEFAULT_SPEED_TOLERANCE;
pub use scene::{
    Airspace, Bounds, NoPlace, Outside, PlacedBuilding, Placement, SceneCollision, Shape, Solid,
    SolidThing, DOOR_REACH,
};
pub use types::{
    Aabb, CellMesh, CollisionWorld, FloorTriangle, MoveIntent, MoveState, MoveVerdict, PortalEdge,
    RejectReason, SceneMetadata, SpawnPoint, Vec3, WallSegment,
};
