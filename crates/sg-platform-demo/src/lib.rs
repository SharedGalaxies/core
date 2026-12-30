//! The whole network on loopback: four mock Origin Galaxies, the Platform and a Shared Core with the
//! classic cantina.
//!
//! The demo fills it with the invented content of the mock-ups, and the end-to-end test of the
//! milestone runs on it empty. Everything in it speaks over real sockets, as it would between real
//! machines, and nothing in it is fit for real players: anyone on this machine can sign in to a
//! mock galaxy as any of its players.

pub mod content;
pub mod crowd;
pub mod network;
pub mod person;

pub use network::Network;
pub use person::Person;
