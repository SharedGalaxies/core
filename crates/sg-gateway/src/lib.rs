//! WebSocket ingress gateway speaking `sg-proto v1` for Shared Core.
//!
//! [`GatewayServer`] owns everything about a connection: the WebSocket upgrade, Protobuf or JSON
//! framing, the `AdapterHello` handshake, heartbeats, timeouts and teardown. What happens inside a
//! Shared Space is decided by a [`GatewayHandler`], which sees only typed payloads and the
//! [`AdapterConnection`] they came from. [`SpaceGatewayHandler`] is the one that hosts Shared Spaces
//! and runs their scripts.

mod connection;
mod handler;
mod questions;
mod queue;
mod runners;
mod scripts;
mod server;
mod spaces;
pub mod trial;

pub use handler::{AdapterConnection, Frame, GatewayHandler};
pub use runners::RunnerEndpoint;
pub use scripts::ScriptsError;
pub use server::{GatewayConfig, GatewayServer};
pub use spaces::{HostControl, HostingError, OccupancyReader, SpaceGatewayHandler};
