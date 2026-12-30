//! Players who chose to be found by what they are interested in.

use axum::extract::State;
use axum::response::Response;
use serde::Deserialize;

use super::communities::{paged_json, parse_before, parse_limit};
use super::{Caller, Routes};
use crate::app::AppState;
use crate::error::{ApiError, Query};
use crate::feed::encode_cursor;
use crate::store::PeopleFilter;
use crate::tags;

pub(super) fn routes(routes: Routes) -> Routes {
    routes.get("/api/v1/people", Caller::Anyone, list_people)
}

#[derive(Deserialize)]
struct PeopleQuery {
    tag: Option<String>,
    galaxy: Option<String>,
    q: Option<String>,
    limit: Option<u32>,
    before: Option<String>,
}

/// By handle. The cursor is the last handle on the page, which everyone can read there, so it says
/// nothing about anyone who was left out.
async fn list_people(
    State(app): State<AppState>,
    Query(query): Query<PeopleQuery>,
) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)?;
    let after: Option<String> = parse_before("p", query.before.as_deref())?;
    let network_tags = app.db(|store| store.network_tags()).await?;
    let given = |text: Option<String>| text.filter(|text| !text.is_empty());
    let filter = PeopleFilter {
        tags: given(query.tag).map(|raw| tags::same_interest(&raw, &app.config, &network_tags)),
        galaxy: given(query.galaxy),
        q: given(query.q),
    };
    let (people, next) = app
        .db(move |store| store.public_people(&filter, limit, after.as_deref()))
        .await?;
    let next = next.map(|handle| encode_cursor("p", handle));
    Ok(paged_json(people, next))
}
