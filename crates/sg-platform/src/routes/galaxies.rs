//! Which galaxies there are, and the keys their history verifies with.

use axum::extract::State;
use axum::Json;
use sg_platform_api::{Galaxy, GalaxyKeys};

use super::{Caller, Routes};
use crate::app::AppState;
use crate::config::GalaxyConfig;

pub(super) fn routes(routes: Routes) -> Routes {
    routes.get("/api/v1/galaxies", Caller::Anyone, list).get(
        "/api/v1/galaxies/keys",
        Caller::Anyone,
        keys,
    )
}

async fn list(State(app): State<AppState>) -> Json<Vec<Galaxy>> {
    let galaxies = app.config.galaxies.iter();
    Json(galaxies.map(GalaxyConfig::public).collect())
}

/// Current and retired keys of every galaxy, closed ones included: a copy of this checks an export
/// when both the galaxy and the Platform are gone.
async fn keys(State(app): State<AppState>) -> Json<Vec<GalaxyKeys>> {
    let galaxies = app.config.galaxies.iter();
    let keys = galaxies.map(|galaxy| GalaxyKeys {
        galaxy_id: galaxy.galaxy_id.clone(),
        history_public_keys: galaxy.history_public_keys.clone(),
    });
    Json(keys.collect())
}
