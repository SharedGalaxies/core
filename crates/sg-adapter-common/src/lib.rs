//! Shared foundation crate for Origin Adapters.
//!
//! Provides the common building blocks shared by SWG Restoration, SWG Source, and future Origin
//! Adapters:
//! - [`badge`]: The name above a visitor's head, with a colored `[Galaxy]` badge below it.
//! - [`soe_udp`]: Byte-exact SOE `UdpLibrary` v2 framing, seeded CRC32, chained XOR, zlib+flag,
//!   Channel-1 reliable/fragmented/multi/group packets, and SWG IEEE 802.3 opcode CRC32 envelopes.
//! - [`content_catalog`]: Canonical template path <-> local CRC mapping and strict wearable
//!   filtering preventing `CreatureObject.cpp:1326` outfit-stripping aborts.
//! - [`installed`]: The worlds and object templates that a galaxy's client files include.
//! - [`entry`]: ADR-0006 Dual-Entry Lifecycle Controller (`CharacterSelect` + `InWorldAddon`).
//! - [`client`]: Async `SgAdapterClient` over `tokio-tungstenite` with visit tracking and Origin
//!   kill-switch (`disconnect_all()`).

pub mod badge;
pub mod client;
pub mod content_catalog;
pub mod crypto;
pub mod entry;
pub mod installed;
pub mod soe_udp;
