//! SWG Restoration Origin Adapter.
//!
//! [`edge`] accepts Restoration `4.1.0.0` game clients over SOE UDP v2 and synthesizes the scene for
//! them, without a game server. It is the adapter for a lab, CI and demos. ADR-0014 proposes how live
//! servers connect.
//!
//! Supporting modules:
//! - [`wire`]: the `4.1.0.0` game message codec.
//! - [`dialect`]: the part of the codec that differs between client versions. The edge adapter and
//!   the simulated client are generic over it.
//! - [`hooks`]: what a Shared Space arranges with the doubles of visitors.
//! - [`link`]: one Shared Core connection with its entry lifecycle.
//! - [`movement`]: a visitor's moves reconciled with the Shared Core's corrections.
//! - [`presentation`]: a visitor's Character Shell reduced to what the local client can display.
//! - [`oid`]: local object ids for Shared Space visitors.
//! - [`session`]: the reliable channel of an SOE UDP v2 session.
//! - [`ship`]: the ships of visitors who fly.
//! - [`social`] and [`sui_page`]: emotes, postures and SUI windows as the client knows them.
//! - [`streaming`]: the asset packs that a visitor's client mounts before it arrives.
//! - [`test_adapter`]: a galaxy without a game, for tests of a Shared Core and of everything above
//!   that every adapter has in common.
//! - [`test_client`]: a simulated Restoration client for end-to-end tests.

pub mod dialect;
pub mod edge;
pub mod hooks;
pub mod link;
pub mod movement;
mod objects;
pub mod oid;
pub mod presentation;
pub mod session;
pub mod ship;
pub mod social;
pub mod streaming;
pub mod sui_page;
pub mod test_adapter;
pub mod test_client;
pub mod wire;
