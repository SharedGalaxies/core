//! Tags, listings, chapters, rosters, replies and community calendar files.

use std::collections::BTreeSet;
use std::str::FromStr;

use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Deserializer, Serialize};
use sg_platform_api::{Listing, Tag, MAX_PAGE, NEXT_PAGE_HEADER};

use super::{Caller, Routes};
use crate::app::AppState;
use crate::auth::{random_id, Player};
use crate::calendar::{self, CalendarEvent};
use crate::config::Config;
use crate::error::{ApiError, Json, Path, Query};
use crate::feed::{
    decode_cursor, encode_cursor, is_slug, slugify, validate_discord_invite, ClaimChapterOutcome,
    CreateListingOutcome, DeleteOutcome, EditListingOutcome, ListingEdit, ListingFilter,
    ListingKind, NewListing, NewListingDetail, ReplyOutcome, MAX_PLAYGROUP_SESSIONS,
};
use crate::tags;
use crate::text::is_line;

const MAX_NAME_CHARS: usize = 80;
const MAX_BLURB_CHARS: usize = 280;
const MAX_CADENCE_CHARS: usize = 80;
const MAX_REPLY_CHARS: usize = 500;
const PLAYGROUP_DURATION_SECS: u64 = 60 * 60;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .get("/api/v1/tags", Caller::Anyone, list_tags)
        .get("/api/v1/communities", Caller::Anyone, list_communities)
        .post("/api/v1/communities", Caller::Player, create_community)
        .get("/api/v1/communities/{slug}", Caller::Anyone, get_community)
        .patch("/api/v1/communities/{slug}", Caller::Player, edit_community)
        .delete(
            "/api/v1/communities/{slug}",
            Caller::Player,
            delete_community,
        )
        .get(
            "/api/v1/communities/{slug}/roster",
            Caller::Anyone,
            get_roster,
        )
        .get(
            "/api/v1/communities/{slug}/next.ics",
            Caller::Anyone,
            next_ics,
        )
        .post(
            "/api/v1/communities/{slug}/chapters",
            Caller::Player,
            claim_chapter,
        )
        .post(
            "/api/v1/communities/{slug}/replies",
            Caller::Player,
            reply_to_notice,
        )
}

async fn list_tags(State(app): State<AppState>) -> Result<axum::Json<Vec<Tag>>, ApiError> {
    let tags = app.db(|store| store.network_tags()).await?;
    Ok(axum::Json(tags))
}

#[derive(Deserialize, Default)]
struct ListQuery {
    tag: Option<String>,
    galaxy: Option<String>,
    kind: Option<String>,
    q: Option<String>,
    limit: Option<u32>,
    before: Option<String>,
}

async fn list_communities(
    State(app): State<AppState>,
    Query(query): Query<ListQuery>,
) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)?;
    let before: Option<i64> = parse_before("s", query.before.as_deref())?;
    let kind = match query.kind.as_deref().filter(|k| !k.is_empty()) {
        Some(raw) => Some(ListingKind::parse(raw).ok_or_else(|| {
            ApiError::invalid("`kind` must be guild, discord, playgroup or looking_for.")
        })?),
        None => None,
    };
    let network_tags = app.db(|store| store.network_tags()).await?;
    let tag = query
        .tag
        .as_deref()
        .filter(|t| !t.is_empty())
        .map(|raw| tags::resolve_filter(raw, &app.config, &network_tags));
    let filter = ListingFilter {
        tag,
        galaxy: query.galaxy.filter(|g| !g.is_empty()),
        kind,
        q: query.q.filter(|q| !q.is_empty()),
    };
    let now = app.clock.now();
    let (items, next) = app
        .db(move |store| store.public_listings(&filter, limit, before, now))
        .await?;
    Ok(paged_json(items, next.map(|seq| encode_cursor("s", seq))))
}

#[derive(Deserialize)]
struct CreateBody {
    #[serde(default)]
    slug: Option<String>,
    name: String,
    #[serde(default)]
    blurb: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(flatten)]
    detail: CreateDetail,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum CreateDetail {
    Guild,
    Discord {
        invite_url: String,
        #[serde(default)]
        members: Option<u32>,
        #[serde(default)]
        galaxies: Vec<String>,
    },
    Playgroup {
        #[serde(default)]
        galaxies: Vec<String>,
        #[serde(default)]
        cadence: String,
        #[serde(default)]
        next_sessions: Vec<u64>,
    },
    LookingFor {
        #[serde(default)]
        galaxies: Vec<String>,
    },
}

async fn create_community(
    player: Player,
    State(app): State<AppState>,
    Json(body): Json<CreateBody>,
) -> Result<(StatusCode, axum::Json<Listing>), ApiError> {
    if body.name.is_empty() || !is_line(&body.name, MAX_NAME_CHARS) {
        return Err(ApiError::invalid(
            "The name must be one line of up to 80 characters.",
        ));
    }
    if !is_line(&body.blurb, MAX_BLURB_CHARS) {
        return Err(ApiError::invalid(
            "The blurb must be one line of up to 280 characters.",
        ));
    }
    let (slug, explicit_slug) = match body.slug {
        Some(slug) => {
            if !is_slug(&slug) {
                return Err(ApiError::invalid(
                    "A slug has 3 to 48 characters: a-z, 0-9 and hyphens.",
                ));
            }
            (slug, true)
        }
        None => (
            slugify(&body.name).unwrap_or_else(|| format!("c-{}", random_id().to_lowercase())),
            false,
        ),
    };
    let network_tags = app.db(|store| store.network_tags()).await?;
    let tags = tags::resolve_many(&body.tags, None, &app.config, &network_tags)
        .map_err(|err| err.into_api_error())?;

    let detail = match body.detail {
        CreateDetail::Guild => NewListingDetail::Guild,
        CreateDetail::Discord {
            invite_url,
            members,
            galaxies,
        } => NewListingDetail::Discord {
            invite_url: validate_discord_invite(&invite_url).map_err(ApiError::invalid)?,
            members,
            galaxies: validate_galaxies(&galaxies, &app.config)?,
        },
        CreateDetail::Playgroup {
            galaxies,
            cadence,
            next_sessions,
        } => {
            if !is_line(&cadence, MAX_CADENCE_CHARS) {
                return Err(ApiError::invalid(
                    "The cadence must be one line of up to 80 characters.",
                ));
            }
            let galaxies = validate_galaxies(&galaxies, &app.config)?;
            let next_sessions = validate_sessions(&next_sessions)?;
            NewListingDetail::Playgroup {
                galaxies,
                cadence,
                next_sessions,
            }
        }
        CreateDetail::LookingFor { galaxies } => NewListingDetail::LookingFor {
            galaxies: validate_galaxies(&galaxies, &app.config)?,
        },
    };

    let new = NewListing {
        slug,
        explicit_slug,
        owner_account_id: player.account_id,
        name: body.name,
        blurb: body.blurb,
        tags,
        detail,
    };
    let now = app.clock.now();
    match app.db(move |store| store.create_listing(&new, now)).await? {
        CreateListingOutcome::Created(listing) => Ok((StatusCode::CREATED, axum::Json(listing))),
        CreateListingOutcome::SlugTaken => Err(ApiError::conflict(
            "slug_taken",
            "This slug is or was that of another community.",
        )),
        CreateListingOutcome::NoticesFull => Err(ApiError::conflict(
            "notices_full",
            "You can have at most 10 open notices.",
        )),
    }
}

async fn get_community(
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Result<axum::Json<Listing>, ApiError> {
    let now = app.clock.now();
    app.db(move |store| store.public_listing(&slug, now))
        .await?
        .map(axum::Json)
        .ok_or_else(ApiError::not_found)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct EditBody {
    name: Option<String>,
    blurb: Option<String>,
    tags: Option<Vec<String>>,
    invite_url: Option<String>,
    #[serde(deserialize_with = "deserialize_double_option")]
    members: Option<Option<u32>>,
    galaxies: Option<Vec<String>>,
    cadence: Option<String>,
    next_sessions: Option<Vec<u64>>,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

async fn edit_community(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<EditBody>,
) -> Result<axum::Json<Listing>, ApiError> {
    if let Some(name) = &body.name {
        if name.is_empty() || !is_line(name, MAX_NAME_CHARS) {
            return Err(ApiError::invalid(
                "The name must be one line of up to 80 characters.",
            ));
        }
    }
    if let Some(blurb) = &body.blurb {
        if !is_line(blurb, MAX_BLURB_CHARS) {
            return Err(ApiError::invalid(
                "The blurb must be one line of up to 280 characters.",
            ));
        }
    }
    if let Some(cadence) = &body.cadence {
        if !is_line(cadence, MAX_CADENCE_CHARS) {
            return Err(ApiError::invalid(
                "The cadence must be one line of up to 80 characters.",
            ));
        }
    }
    let invite_url = body
        .invite_url
        .as_deref()
        .map(validate_discord_invite)
        .transpose()
        .map_err(ApiError::invalid)?;
    let galaxies = body
        .galaxies
        .as_deref()
        .map(|g| validate_galaxies(g, &app.config))
        .transpose()?;
    let next_sessions = body
        .next_sessions
        .as_deref()
        .map(validate_sessions)
        .transpose()?;
    let tags = match body.tags {
        Some(raw) => {
            let network_tags = app.db(|store| store.network_tags()).await?;
            Some(
                tags::resolve_many(&raw, None, &app.config, &network_tags)
                    .map_err(|err| err.into_api_error())?,
            )
        }
        None => None,
    };

    let edit = ListingEdit {
        name: body.name,
        blurb: body.blurb,
        tags,
        invite_url,
        members: body.members,
        galaxies,
        cadence: body.cadence,
        next_sessions,
    };
    let now = app.clock.now();
    match app
        .db(move |store| store.edit_listing(&player.account_id, &slug, &edit, now))
        .await?
    {
        EditListingOutcome::Updated(listing) => Ok(axum::Json(listing)),
        EditListingOutcome::NotFound => Err(ApiError::not_found()),
        EditListingOutcome::NotOwner => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            "Only the owner can edit this listing.",
        )),
        EditListingOutcome::InvalidFieldForKind(message) => Err(ApiError::invalid(message)),
    }
}

async fn delete_community(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    match app
        .db(move |store| store.delete_listing(&player.account_id, &slug))
        .await?
    {
        DeleteOutcome::Deleted => Ok(StatusCode::NO_CONTENT),
        DeleteOutcome::NotFound => Err(ApiError::not_found()),
        DeleteOutcome::NotOwner => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            "Only the owner can remove this listing.",
        )),
    }
}

#[derive(Deserialize, Default)]
struct PageQuery {
    limit: Option<u32>,
    before: Option<String>,
}

async fn get_roster(
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Query(query): Query<PageQuery>,
) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)?;
    let after: Option<String> = parse_before("r", query.before.as_deref())?;
    let Some((entries, next)) = app
        .db(move |store| store.public_roster(&slug, limit, after.as_deref()))
        .await?
    else {
        return Err(ApiError::not_found());
    };
    let next = next.map(|handle| encode_cursor("r", handle));
    Ok(paged_json(entries, next))
}

async fn next_ics(
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let now = app.clock.now();
    let slug_lookup = slug.clone();
    let Some((name, description, starts_at_unix)) = app
        .db(move |store| store.community_next_session(&slug_lookup, now))
        .await?
    else {
        return Err(ApiError::not_found());
    };
    let event = CalendarEvent {
        uid: format!("community-{slug}-{starts_at_unix}@{}", app.config.audience),
        summary: name,
        description,
        starts_at_unix,
        ends_at_unix: starts_at_unix
            .saturating_add(PLAYGROUP_DURATION_SECS)
            .min(calendar::LAST_SHOWABLE),
        dtstamp_unix: starts_at_unix,
        url: Some(format!("{}/communities/{slug}", app.config.public_url)),
    };
    Ok(calendar::ics_response(calendar::render_ics(&event)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimChapterBody {
    galaxy_id: String,
    #[serde(default)]
    name: Option<String>,
}

async fn claim_chapter(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<ClaimChapterBody>,
) -> Result<impl IntoResponse, ApiError> {
    if app.config.galaxy(&body.galaxy_id).is_none() {
        return Err(ApiError::invalid("Unknown galaxy."));
    }
    if let Some(name) = &body.name {
        if name.is_empty() || !is_line(name, MAX_NAME_CHARS) {
            return Err(ApiError::invalid(
                "The chapter name must be one line of up to 80 characters.",
            ));
        }
    }
    let now = app.clock.now();
    match app
        .db(move |store| {
            store.claim_chapter(
                &player.account_id,
                &slug,
                &body.galaxy_id,
                body.name.as_deref(),
                now,
            )
        })
        .await?
    {
        ClaimChapterOutcome::Claimed(claim) => Ok((StatusCode::CREATED, axum::Json(claim))),
        ClaimChapterOutcome::NotFound => Err(ApiError::not_found()),
        ClaimChapterOutcome::NotOwner => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_owner",
            "Only the guild's owner can claim a chapter.",
        )),
        ClaimChapterOutcome::NotAGuild => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not_a_guild",
            "Only guilds have chapters.",
        )),
        ClaimChapterOutcome::AlreadyExists => Err(ApiError::conflict(
            "chapter_exists",
            "This guild already has a chapter on that galaxy.",
        )),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplyBody {
    message: String,
}

#[derive(Serialize)]
struct ReplyCreated {
    reply_id: String,
}

async fn reply_to_notice(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(ReplyBody { message }): Json<ReplyBody>,
) -> Result<(StatusCode, axum::Json<ReplyCreated>), ApiError> {
    if message.is_empty() || !is_line(&message, MAX_REPLY_CHARS) {
        return Err(ApiError::invalid(
            "A reply must be one line of up to 500 characters.",
        ));
    }
    let now = app.clock.now();
    match app
        .db(move |store| store.add_reply(&player.account_id, &player.handle, &slug, &message, now))
        .await?
    {
        ReplyOutcome::Sent(reply_id) => {
            Ok((StatusCode::CREATED, axum::Json(ReplyCreated { reply_id })))
        }
        ReplyOutcome::NotFound => Err(ApiError::not_found()),
        ReplyOutcome::NotANotice => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not_a_notice",
            "Only Looking for notices take replies.",
        )),
        ReplyOutcome::AlreadyReplied => Err(ApiError::conflict(
            "already_replied",
            "You already sent a reply to this notice.",
        )),
    }
}

fn validate_galaxies(galaxies: &[String], config: &Config) -> Result<Vec<String>, ApiError> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(galaxies.len());
    for id in galaxies {
        if config.galaxy(id).is_none() {
            return Err(ApiError::invalid(&format!("Unknown galaxy `{id}`.")));
        }
        if seen.insert(id.clone()) {
            out.push(id.clone());
        }
    }
    Ok(out)
}

fn validate_sessions(sessions: &[u64]) -> Result<Vec<u64>, ApiError> {
    if sessions.len() > MAX_PLAYGROUP_SESSIONS {
        return Err(ApiError::invalid("At most 12 dates can be listed."));
    }
    if !sessions.iter().copied().all(calendar::is_showable) {
        return Err(ApiError::invalid(calendar::NOT_SHOWABLE));
    }
    let set: BTreeSet<u64> = sessions.iter().copied().collect();
    Ok(set.into_iter().collect())
}

pub(super) fn parse_limit(limit: Option<u32>) -> Result<u32, ApiError> {
    match limit {
        None => Ok(MAX_PAGE),
        Some(0) => Err(ApiError::invalid("`limit` must be at least 1.")),
        Some(n) => Ok(n.min(MAX_PAGE)),
    }
}

/// Reads the cursor of a `list` that [`encode_cursor`] made. An empty one is none.
pub(super) fn parse_before<T: FromStr>(
    list: &str,
    before: Option<&str>,
) -> Result<Option<T>, ApiError> {
    let Some(raw) = before.filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let key = decode_cursor(list, raw).and_then(|key| key.parse().ok());
    key.map(Some).ok_or_else(invalid_cursor)
}

pub(super) fn invalid_cursor() -> ApiError {
    ApiError::new(
        StatusCode::BAD_REQUEST,
        "invalid_cursor",
        "The page cursor is not valid.",
    )
}

pub(super) fn paged_json<T: Serialize>(items: T, next: Option<String>) -> Response {
    let mut headers = HeaderMap::new();
    if let Some(cursor) = next {
        if let Ok(value) = HeaderValue::from_str(&cursor) {
            headers.insert(NEXT_PAGE_HEADER, value);
        }
    }
    (headers, axum::Json(items)).into_response()
}
