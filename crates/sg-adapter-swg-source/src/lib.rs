//! SWG Source (`20100225-17:43`) Origin Adapter.
//!
//! The UDP Edge adapter of `sg-adapter-restoration` for SWG Source clients:
//! - [`dialect`]: SWG Source `20100225-17:43` [`ClientDialect`](sg_adapter_restoration::dialect::ClientDialect),
//!   compressed `i16`/`i8` `UpdateTransform` messages (`pos * 4` / `pos * 8`, `yaw * 16`,
//!   `look_at_yaw: i8`, `use_look_at_yaw: u8`), and SWG Source `CREO1`/`CREO4`/`CREO6` baselines.
//! - [`adapter`]: [`SwgSourceEdgeAdapter`] wrapping `EdgeAdapter::start_with_dialect::<SwgSourceDialect>`
//!   with asset pack wearable filtering and ADR-0006 dual entry lifecycle support.
//! - [`test_client`]: [`SwgSourceTestClient`] (`SimulatedClient<SwgSourceDialect>`) for automated
//!   wire-level and cross-codebase testing.

pub mod adapter;
pub mod dialect;
pub mod test_client;

pub use adapter::{SwgSourceEdgeAdapter, SwgSourceEdgeConfig};
pub use dialect::{
    check_network_version, SourceBuildingShared, SourceClientPermissionsMessage, SourceCreo1,
    SourceCreo3, SourceCreo4, SourceCreo6, SourceShip3, SourceTano3, SourceUpdateTransformMessage,
    SourceUpdateTransformWithParentMessage, SourceWeaponShared, SwgSourceDialect,
    CELL_POSITION_SCALE, NETWORK_VERSION_ID, NUMBER_OF_ATTRIBUTES, SWG_SOURCE_EMOTES,
    WORLD_POSITION_SCALE, YAW_SCALE,
};
pub use sg_adapter_restoration::edge::{
    BuildingLayout, EdgeConfig, EdgeError, EdgeEvent, EdgeStats, RejectedMoves, SceneCell,
    SceneLayout,
};
pub use sg_adapter_restoration::link::{EntryAdmission, LinkError};
pub use sg_adapter_restoration::presentation::Presenter;
pub use sg_adapter_restoration::wire::{
    BaselinesMessage, CmdStartScene, GameWire, ObjectType, Package, Play3, Play6, Play8, Play9,
    WearableEntry, WireError,
};
pub use test_client::{
    ClientLogin, ClientObject, ClientScene, ClientWorld, Correction, HeardChat, InstalledClient,
    Place, SeenEmote, Sighting, SwgSourceTestClient, WornItem,
};
