//! The Platform: Passports, Communities, the Holonet and the list of Shared Spaces.
//!
//! It is optional. Origin Galaxies stay the login authorities for their games, and origin play and
//! running visits continue without it.

pub mod app;
pub mod auth;
pub mod config;
pub mod error;
pub mod fixtures;
pub mod history;
pub mod mail;
pub mod oauth;
pub mod passkey;
pub mod routes;
pub mod store;
pub mod text;
pub mod throttle;

pub mod calendar;
pub mod compat;
pub mod feed;
pub mod hosting;
pub mod live;
pub mod reminders;
pub mod tags;
pub mod visit;
