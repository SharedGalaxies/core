//! What an Origin Galaxy confirms and publishes in the directory.

use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use sg_platform_api::{Chapter, Section, Story};

use super::holonet::StoryDraft;
use super::{Caller, Routes};
use crate::app::AppState;
use crate::auth::OriginGalaxy;
use crate::error::{ApiError, Json, Path};
use crate::feed::{
    is_story_id, validate_discord_invite, ChapterClaim, ConfirmChapter, ConfirmDiscordOutcome,
    DeleteOutcome, OriginStoryOutcome,
};
use crate::text::is_line;

const MAX_GUILD_ID_CHARS: usize = 128;
const MAX_CHAPTER_NAME_CHARS: usize = 80;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .get(
            "/api/v1/origin/chapters",
            Caller::OriginGalaxy,
            list_pending_chapters,
        )
        .put(
            "/api/v1/origin/chapters/{slug}",
            Caller::OriginGalaxy,
            confirm_chapter,
        )
        .delete(
            "/api/v1/origin/chapters/{slug}",
            Caller::OriginGalaxy,
            withdraw_chapter,
        )
        .put(
            "/api/v1/origin/confirmations/{slug}",
            Caller::OriginGalaxy,
            confirm_discord,
        )
        .delete(
            "/api/v1/origin/confirmations/{slug}",
            Caller::OriginGalaxy,
            withdraw_discord,
        )
        .put(
            "/api/v1/origin/stories/{story_id}",
            Caller::OriginGalaxy,
            publish_story,
        )
        .delete(
            "/api/v1/origin/stories/{story_id}",
            Caller::OriginGalaxy,
            withdraw_story,
        )
}

async fn list_pending_chapters(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
) -> Result<axum::Json<Vec<ChapterClaim>>, ApiError> {
    let claims = app
        .db(move |store| store.pending_chapters(&galaxy_id))
        .await?;
    Ok(axum::Json(claims))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmChapterBody {
    origin_guild_id: String,
    members: u32,
    #[serde(default)]
    name: Option<String>,
}

async fn confirm_chapter(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<ConfirmChapterBody>,
) -> Result<axum::Json<Chapter>, ApiError> {
    if body.origin_guild_id.is_empty() || !is_line(&body.origin_guild_id, MAX_GUILD_ID_CHARS) {
        return Err(ApiError::invalid(
            "The guild ID must be one line of up to 128 characters.",
        ));
    }
    if let Some(name) = &body.name {
        if name.is_empty() || !is_line(name, MAX_CHAPTER_NAME_CHARS) {
            return Err(ApiError::invalid(
                "The chapter name must be one line of up to 80 characters.",
            ));
        }
    }
    let confirm = ConfirmChapter {
        origin_guild_id: body.origin_guild_id,
        members: body.members,
        name: body.name,
    };
    let now = app.clock.now();
    app.db(move |store| store.confirm_chapter(&galaxy_id, &slug, &confirm, now))
        .await?
        .map(axum::Json)
        .ok_or_else(ApiError::not_found)
}

async fn withdraw_chapter(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    let removed = app
        .db(move |store| store.withdraw_chapter(&galaxy_id, &slug))
        .await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmDiscordBody {
    /// The invite that the galaxy reviewed.
    invite_url: String,
}

async fn confirm_discord(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<ConfirmDiscordBody>,
) -> Result<StatusCode, ApiError> {
    let invite_url = validate_discord_invite(&body.invite_url).map_err(ApiError::invalid)?;
    let now = app.clock.now();
    match app
        .db(move |store| store.confirm_discord(&galaxy_id, &slug, &invite_url, now))
        .await?
    {
        ConfirmDiscordOutcome::Confirmed => Ok(StatusCode::NO_CONTENT),
        ConfirmDiscordOutcome::NotFound => Err(ApiError::not_found()),
        ConfirmDiscordOutcome::NotADiscord => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not_a_discord",
            "Only Discord listings can be confirmed here.",
        )),
        ConfirmDiscordOutcome::InviteChanged => Err(ApiError::conflict(
            "invite_changed",
            "This listing has another invite now. Review that one before you confirm it.",
        )),
    }
}

async fn withdraw_discord(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    let removed = app
        .db(move |store| store.withdraw_discord_confirmation(&galaxy_id, &slug))
        .await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OriginStoryBody {
    section: Section,
    headline: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    community: Option<String>,
}

async fn publish_story(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
    Path(story_id): Path<String>,
    Json(body): Json<OriginStoryBody>,
) -> Result<(StatusCode, axum::Json<Story>), ApiError> {
    if !is_story_id(&story_id) {
        return Err(ApiError::invalid(
            "A story ID has 1 to 64 characters: A-Z, a-z, 0-9, hyphens and underscores.",
        ));
    }
    if body.section == Section::SharedSpace {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_section",
            "Shared Space stories are generated from live Spaces and cannot be published directly.",
        ));
    }
    let draft = StoryDraft {
        headline: body.headline,
        summary: body.summary,
        link: body.link,
        tags: body.tags,
    };
    let story = draft
        .check(&app, galaxy_id.clone(), body.section, body.community)
        .await?;
    let now = app.clock.now();
    match app
        .db(move |store| store.upsert_origin_story(&galaxy_id, &story_id, &story, now))
        .await?
    {
        OriginStoryOutcome::Created(story) => Ok((StatusCode::CREATED, axum::Json(story))),
        OriginStoryOutcome::Updated(story) => Ok((StatusCode::OK, axum::Json(story))),
        OriginStoryOutcome::NotOwner => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            "This story belongs to another galaxy.",
        )),
        OriginStoryOutcome::CommunityNotFound => Err(ApiError::not_found()),
        OriginStoryOutcome::NoConfirmedChapter => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "no_confirmed_chapter",
            "Guild stories require a guild with a confirmed chapter on this galaxy.",
        )),
    }
}

async fn withdraw_story(
    OriginGalaxy(galaxy_id): OriginGalaxy,
    State(app): State<AppState>,
    Path(story_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    match app
        .db(move |store| store.delete_origin_story(&galaxy_id, &story_id))
        .await?
    {
        DeleteOutcome::Deleted => Ok(StatusCode::NO_CONTENT),
        DeleteOutcome::NotFound => Err(ApiError::not_found()),
        DeleteOutcome::NotOwner => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            "This story belongs to another galaxy.",
        )),
    }
}
