//! What a galaxy supports, which Shared Spaces it lets its players into and which ones its terminals
//! show.

use axum::extract::State;
use axum::http::StatusCode;
use sg_modules::GalaxySupport;
use sg_platform_api::{GalaxyPolicy, OriginSpace, Rule, RuleChoice};

use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::OriginGalaxy;
use crate::error::{ApiError, Json, Path};
use crate::store::Choice;
use crate::visit::unknown_space;

pub(super) fn routes(routes: Routes) -> Routes {
    const POLICY: &str = "/api/v1/origin/policy";
    const ENTRY: &str = "/api/v1/origin/spaces/{space_id}/entry";
    const TERMINAL: &str = "/api/v1/origin/spaces/{space_id}/terminal";
    routes
        .put("/api/v1/origin/support", Caller::OriginGalaxy, set_support)
        .get(POLICY, Caller::OriginGalaxy, policy)
        .put(POLICY, Caller::OriginGalaxy, set_policy)
        .get("/api/v1/origin/spaces", Caller::OriginGalaxy, spaces)
        .put(ENTRY, Caller::OriginGalaxy, set_entry)
        .delete(ENTRY, Caller::OriginGalaxy, clear_entry)
        .put(TERMINAL, Caller::OriginGalaxy, set_terminal)
        .delete(TERMINAL, Caller::OriginGalaxy, clear_terminal)
}

async fn set_support(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Json(support): Json<GalaxySupport>,
) -> Result<StatusCode, ApiError> {
    let (live, now) = (app.live.clone(), app.clock.now());
    app.db(move |store| {
        store.set_support(&galaxy_id, &support)?;
        live.warn_of_gaps(&galaxy_id, |_| true, now);
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn policy(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
) -> Result<axum::Json<GalaxyPolicy>, ApiError> {
    let configured = app.config.galaxy(&galaxy_id).map(|galaxy| galaxy.policy);
    let chosen = app.db(move |store| store.policy(&galaxy_id)).await?;
    Ok(axum::Json(chosen.or(configured).unwrap_or_default()))
}

/// Like a rule, this decides about new visit tokens at once. Players who are inside stay until the
/// galaxy disconnects its adapter.
async fn set_policy(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Json(policy): Json<GalaxyPolicy>,
) -> Result<StatusCode, ApiError> {
    let (live, now) = (app.live.clone(), app.clock.now());
    app.db(move |store| {
        store.set_policy(&galaxy_id, policy)?;
        live.warn_of_gaps(&galaxy_id, |_| true, now);
        Ok(())
    })
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Every Shared Space, with what is missing on this galaxy before its players can enter.
async fn spaces(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
) -> Result<axum::Json<Vec<OriginSpace>>, ApiError> {
    let (live, now) = (app.live.clone(), app.clock.now());
    let spaces = app.db(move |_| live.origin_spaces(&galaxy_id, now)).await?;
    Ok(axum::Json(spaces))
}

async fn set_entry(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Path(space_id): Path<String>,
    Json(choice): Json<RuleChoice>,
) -> Result<StatusCode, ApiError> {
    set_rule(&app, galaxy_id, Choice::Entry, space_id, Some(choice.rule)).await
}

async fn clear_entry(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Path(space_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_rule(&app, galaxy_id, Choice::Entry, space_id, None).await
}

async fn set_terminal(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Path(space_id): Path<String>,
    Json(choice): Json<RuleChoice>,
) -> Result<StatusCode, ApiError> {
    let rule = Some(choice.rule);
    set_rule(&app, galaxy_id, Choice::Terminal, space_id, rule).await
}

async fn clear_terminal(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Path(space_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    set_rule(&app, galaxy_id, Choice::Terminal, space_id, None).await
}

/// Without a rule, the galaxy's policy decides again.
async fn set_rule(
    app: &App,
    galaxy_id: String,
    choice: Choice,
    space_id: String,
    rule: Option<Rule>,
) -> Result<StatusCode, ApiError> {
    let (live, now) = (app.live.clone(), app.clock.now());
    let is_known = app
        .db(move |store| {
            if live.find(&space_id)?.is_none() {
                return Ok(false);
            }
            store.set_rule(&galaxy_id, choice, &space_id, rule)?;
            live.warn_of_gaps(&galaxy_id, |id| id == space_id, now);
            Ok(true)
        })
        .await?;
    if !is_known {
        return Err(unknown_space());
    }
    Ok(StatusCode::NO_CONTENT)
}
