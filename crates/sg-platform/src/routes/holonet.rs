//! The public news feed and guild news.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use sg_platform_api::{Section, StoreError, Story};

use super::communities::{invalid_cursor, paged_json, parse_limit};
use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::Player;
use crate::error::{ApiError, Json, Path, Query};
use crate::feed::{
    validate_https_url, FeedReader, GuildStoryOutcome, NewStory, StoryCursor, StoryFilter,
    MAX_HEADLINE_CHARS, MAX_SUMMARY_CHARS,
};
use crate::tags;
use crate::text::is_line;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .get("/api/v1/holonet", Caller::Anyone, public_feed)
        .post(
            "/api/v1/communities/{slug}/stories",
            Caller::Player,
            publish_guild_story,
        )
}

#[derive(Deserialize, Default)]
struct FeedQuery {
    tag: Option<String>,
    galaxy: Option<String>,
    community: Option<String>,
    limit: Option<u32>,
    before: Option<String>,
}

async fn public_feed(
    State(app): State<AppState>,
    Query(query): Query<FeedQuery>,
) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)?;
    let before = parse_story_before(query.before.as_deref())?;
    let (stories, next) = read_feed(&app, move |feed| {
        let network_tags = feed.store.network_tags()?;
        let tag = query.tag.filter(|tag| !tag.is_empty());
        let filter = StoryFilter {
            tag: tag.map(|raw| tags::resolve_filter(&raw, feed.config, &network_tags)),
            galaxy: query.galaxy.filter(|galaxy| !galaxy.is_empty()),
            community: query.community.filter(|slug| !slug.is_empty()),
        };
        feed.public(&filter, limit, before.as_ref())
    })
    .await?;
    Ok(paged_json(stories, next))
}

/// Runs `read` where it may block, on the feed as it is now.
pub(super) async fn read_feed<T: Send + 'static>(
    app: &App,
    read: impl FnOnce(FeedReader) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, ApiError> {
    let (config, spaces, now) = (app.config.clone(), app.spaces.clone(), app.clock.now());
    app.db(move |store| {
        read(FeedReader {
            store,
            spaces: &*spaces,
            config: &config,
            now,
        })
    })
    .await
}

/// What a galaxy or a guild's owner writes in a story, as it arrives.
pub(super) struct StoryDraft {
    pub(super) headline: String,
    pub(super) summary: String,
    pub(super) link: Option<String>,
    pub(super) tags: Vec<String>,
}

impl StoryDraft {
    /// Checks the text, and reads the tags as `galaxy_id` names them.
    pub(super) async fn check(
        self,
        app: &App,
        galaxy_id: String,
        section: Section,
        community_slug: Option<String>,
    ) -> Result<NewStory, ApiError> {
        if self.headline.is_empty() || !is_line(&self.headline, MAX_HEADLINE_CHARS) {
            return Err(ApiError::invalid(
                "The headline must be one line of up to 120 characters.",
            ));
        }
        if !is_line(&self.summary, MAX_SUMMARY_CHARS) {
            return Err(ApiError::invalid(
                "The summary must be one line of up to 280 characters.",
            ));
        }
        let link = self.link.as_deref().map(validate_https_url).transpose();
        let link = link.map_err(ApiError::invalid)?;
        let network_tags = app.db(|store| store.network_tags()).await?;
        let tags = tags::resolve_many(&self.tags, Some(&galaxy_id), &app.config, &network_tags)
            .map_err(tags::TagError::into_api_error)?;
        Ok(NewStory {
            galaxy_id,
            section,
            headline: self.headline,
            summary: self.summary,
            link,
            tags,
            community_slug,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GuildStoryBody {
    galaxy_id: String,
    headline: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

async fn publish_guild_story(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<GuildStoryBody>,
) -> Result<(StatusCode, axum::Json<Story>), ApiError> {
    if app.config.galaxy(&body.galaxy_id).is_none() {
        return Err(ApiError::invalid("Unknown galaxy."));
    }
    let draft = StoryDraft {
        headline: body.headline,
        summary: body.summary,
        link: body.link,
        tags: body.tags,
    };
    let guild = Some(slug.clone());
    let story = draft
        .check(&app, body.galaxy_id, Section::Guild, guild)
        .await?;
    let now = app.clock.now();
    match app
        .db(move |store| store.create_guild_story(&player.account_id, &slug, &story, now))
        .await?
    {
        GuildStoryOutcome::Created(story) => Ok((StatusCode::CREATED, axum::Json(story))),
        GuildStoryOutcome::NotFound => Err(ApiError::not_found()),
        GuildStoryOutcome::NotOwner => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            "Only the guild's owner can publish guild news.",
        )),
        GuildStoryOutcome::NotAGuild => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not_a_guild",
            "Only guilds can publish guild stories.",
        )),
        GuildStoryOutcome::NoConfirmedChapter => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "no_confirmed_chapter",
            "The guild has no confirmed chapter on that galaxy.",
        )),
    }
}

fn parse_story_before(before: Option<&str>) -> Result<Option<StoryCursor>, ApiError> {
    match before.filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(raw) => StoryCursor::decode(raw)
            .map(Some)
            .ok_or_else(invalid_cursor),
    }
}
