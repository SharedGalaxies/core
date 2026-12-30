//! The in-game windows, for pages that show them.

use axum::extract::State;
use serde::Deserialize;
use sg_platform_api::sui::{self, MAX_ROWS};
use sg_platform_api::terminal::Surface;
use sg_proto::SuiOpen;

use super::holonet::read_feed;
use super::spaces::{rows, ListedOn};
use super::{Caller, Routes};
use crate::app::AppState;
use crate::error::{ApiError, Path, Query};
use crate::feed::{FeedReader, ListingFilter, StoryFilter};
use crate::tags;

pub(super) fn routes(routes: Routes) -> Routes {
    routes.get("/api/v1/terminal/{surface}", Caller::Anyone, window)
}

#[derive(Deserialize)]
struct Place {
    /// Whose players stand at the terminal.
    galaxy: Option<String>,
    /// The open tab of the Community directory. Without one, its list of tabs is shown.
    tag: Option<String>,
}

/// The first window of a surface, exactly as an Origin Adapter would show it.
async fn window(
    State(app): State<AppState>,
    Path(surface): Path<Surface>,
    Query(place): Query<Place>,
) -> Result<axum::Json<SuiOpen>, ApiError> {
    let now = app.clock.now();
    let galaxies: Vec<_> = app.config.galaxies.iter().map(|g| g.public()).collect();
    // One more than fits says whether there are more.
    let limit = MAX_ROWS as u32 + 1;
    let window = match (surface, place.tag) {
        (Surface::Communities, tag) => {
            let tabs = app.db(|store| store.network_tags()).await?;
            let Some(tag) = tag else {
                return Ok(axum::Json(sui::community_tabs(&tabs).open));
            };
            // A galaxy's own tag has no tab in the list, but it is one to stand on.
            let tab = tags::resolve_one(&tag, None, &app.config, &tabs)
                .map_err(|_| ApiError::not_found())?;
            let filter = ListingFilter {
                tag: Some(tab.id.clone()),
                ..ListingFilter::default()
            };
            let (listings, _) = app
                .db(move |store| store.public_listings(&filter, limit, None, now))
                .await?;
            sui::communities(&tab, &galaxies, &listings, false)
        }
        (Surface::Holonet, _) => {
            let everything = StoryFilter::default();
            let read = move |feed: FeedReader| feed.public(&everything, limit, None);
            let (stories, _) = read_feed(&app, read).await?;
            sui::holonet(&galaxies, &stories, false)
        }
        (Surface::Spaces, _) => {
            // Without a galaxy this is a picture of a terminal, with the Spaces of the website.
            let on = match place.galaxy {
                Some(_) => ListedOn::Terminal,
                None => ListedOn::Website,
            };
            let spaces = rows(&app, on, place.galaxy).await?;
            sui::spaces(&spaces, now, false)
        }
    };
    Ok(axum::Json(window.open))
}
