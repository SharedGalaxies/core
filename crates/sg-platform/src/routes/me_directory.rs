//! A player's memberships, personal Holonet feed, follows, reminders and inbox.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use sg_platform_api::Target;

use super::communities::{paged_json, parse_before, parse_limit};
use super::holonet::read_feed;
use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::Player;
use crate::error::{ApiError, Json, Path, Query};
use crate::feed::{encode_cursor, MembershipOutcome, MembershipUpdate, PersonalCursor};
use crate::reminders::InboxKey;
use crate::tags;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .put(
            "/api/v1/me/memberships/{slug}",
            Caller::Player,
            set_membership,
        )
        .delete(
            "/api/v1/me/memberships/{slug}",
            Caller::Player,
            delete_membership,
        )
        .get("/api/v1/me/holonet", Caller::Player, personal_feed)
        .get("/api/v1/me/follows", Caller::Player, list_follows)
        .put("/api/v1/me/follows", Caller::Player, add_follow)
        .delete("/api/v1/me/follows", Caller::Player, remove_follow)
        .get("/api/v1/me/reminders", Caller::Player, list_reminders)
        .put("/api/v1/me/reminders", Caller::Player, add_reminder)
        .delete("/api/v1/me/reminders", Caller::Player, remove_reminder)
        .get("/api/v1/me/inbox", Caller::Player, get_inbox)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MembershipBody {
    #[serde(default)]
    shell_id: Option<String>,
    #[serde(default)]
    on_roster: bool,
    #[serde(default)]
    on_passport: bool,
}

async fn set_membership(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
    Json(body): Json<MembershipBody>,
) -> Result<StatusCode, ApiError> {
    let update = MembershipUpdate {
        shell_id: body.shell_id,
        on_roster: body.on_roster,
        on_passport: body.on_passport,
    };
    match app
        .db(move |store| store.set_membership(&player.account_id, &slug, &update))
        .await?
    {
        MembershipOutcome::Saved => Ok(StatusCode::NO_CONTENT),
        MembershipOutcome::ListingNotFound | MembershipOutcome::ShellNotFound => {
            Err(ApiError::not_found())
        }
        MembershipOutcome::NotAGuild => Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "not_a_guild",
            "Only guilds have a roster.",
        )),
        MembershipOutcome::NotAGuildMember => Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "not_a_guild_member",
            "That character does not belong to a confirmed chapter of this guild.",
        )),
    }
}

async fn delete_membership(
    player: Player,
    State(app): State<AppState>,
    Path(slug): Path<String>,
) -> Result<StatusCode, ApiError> {
    let removed = app
        .db(move |store| store.delete_membership(&player.account_id, &slug))
        .await?;
    if removed {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(Deserialize, Default)]
struct PageQuery {
    limit: Option<u32>,
    before: Option<String>,
}

async fn personal_feed(
    player: Player,
    State(app): State<AppState>,
    Query(query): Query<PageQuery>,
) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)?;
    let before: Option<PersonalCursor> = parse_before("p", query.before.as_deref())?;
    let (feed, next) = read_feed(&app, move |feed| {
        feed.personal(&player.account_id, limit, before.as_ref())
    })
    .await?;
    let next = next.map(|cursor| encode_cursor("p", cursor));
    Ok(paged_json(feed, next))
}

async fn list_follows(
    player: Player,
    State(app): State<AppState>,
) -> Result<axum::Json<Vec<Target>>, ApiError> {
    let follows = app
        .db(move |store| store.list_follows(&player.account_id))
        .await?;
    Ok(axum::Json(follows))
}

async fn add_follow(
    player: Player,
    State(app): State<AppState>,
    Json(target): Json<Target>,
) -> Result<StatusCode, ApiError> {
    let target = validate_target(&app, target).await?;
    let now = app.clock.now();
    app.db(move |store| store.add_follow(&player.account_id, &target, now))
        .await?
        .then_some(StatusCode::NO_CONTENT)
        .ok_or_else(ApiError::not_found)
}

#[derive(Deserialize, Default)]
struct TargetQuery {
    kind: Option<String>,
    id: Option<String>,
}

async fn remove_follow(
    player: Player,
    State(app): State<AppState>,
    Query(query): Query<TargetQuery>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let target = parse_delete_target(query, &body)?;
    let target = normalize_tag_target(&app, target).await?;
    app.db(move |store| store.remove_follow(&player.account_id, &target))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_reminders(
    player: Player,
    State(app): State<AppState>,
) -> Result<axum::Json<Vec<Target>>, ApiError> {
    let reminders = app
        .db(move |store| store.list_reminders(&player.account_id))
        .await?;
    Ok(axum::Json(reminders))
}

async fn add_reminder(
    player: Player,
    State(app): State<AppState>,
    Json(target): Json<Target>,
) -> Result<StatusCode, ApiError> {
    if !matches!(target, Target::Community(_) | Target::Space(_)) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_reminder_target",
            "Reminders can only be set for a Shared Space or a community.",
        ));
    }
    let target = validate_target(&app, target).await?;
    let now = app.clock.now();
    app.db(move |store| store.add_reminder(&player.account_id, &target, now))
        .await?
        .then_some(StatusCode::NO_CONTENT)
        .ok_or_else(ApiError::not_found)
}

async fn remove_reminder(
    player: Player,
    State(app): State<AppState>,
    Query(query): Query<TargetQuery>,
    body: Bytes,
) -> Result<StatusCode, ApiError> {
    let target = parse_delete_target(query, &body)?;
    if !matches!(target, Target::Community(_) | Target::Space(_)) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_reminder_target",
            "Reminders can only be set for a Shared Space or a community.",
        ));
    }
    app.db(move |store| store.remove_reminder(&player.account_id, &target))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_inbox(
    player: Player,
    State(app): State<AppState>,
    Query(query): Query<PageQuery>,
) -> Result<Response, ApiError> {
    let limit = parse_limit(query.limit)?;
    let before: Option<InboxKey> = parse_before("i", query.before.as_deref())?;
    let now = app.clock.now();
    let live = app.live.clone();
    let (items, next) = app
        .db(move |store| {
            let space_names = live.names()?;
            store.inbox(&player.account_id, &space_names, before, limit, now)
        })
        .await?;
    Ok(paged_json(items, next.map(|key| encode_cursor("i", key))))
}

/// Checks a target against the configuration. Whether a community is there is for the store to say
/// as it writes, since it can go at any moment.
async fn validate_target(app: &App, target: Target) -> Result<Target, ApiError> {
    match target {
        Target::Tag(raw) => {
            let network_tags = app.db(|store| store.network_tags()).await?;
            let tag = tags::resolve_one(&raw, None, &app.config, &network_tags)
                .map_err(|err| err.into_api_error())?;
            Ok(Target::Tag(tag.id))
        }
        Target::Galaxy(id) => {
            if app.config.galaxy(&id).is_none() {
                return Err(ApiError::not_found());
            }
            Ok(Target::Galaxy(id))
        }
        Target::Community(slug) => Ok(Target::Community(slug)),
        Target::Space(space_id) => {
            let in_config = app.config.spaces.iter().any(|s| s.space_id == space_id);
            if !in_config {
                let now = app.clock.now();
                let spaces = app.spaces.clone();
                let lookup = space_id.clone();
                let in_directory = app
                    .db(move |_| Ok(spaces.row(&lookup, None, now)?.is_some()))
                    .await?;
                if !in_directory {
                    return Err(ApiError::not_found());
                }
            }
            Ok(Target::Space(space_id))
        }
    }
}

async fn normalize_tag_target(app: &App, target: Target) -> Result<Target, ApiError> {
    match target {
        Target::Tag(raw) => {
            let network_tags = app.db(|store| store.network_tags()).await?;
            Ok(Target::Tag(tags::resolve_filter(
                &raw,
                &app.config,
                &network_tags,
            )))
        }
        other => Ok(other),
    }
}

fn parse_delete_target(query: TargetQuery, body: &Bytes) -> Result<Target, ApiError> {
    if let (Some(kind), Some(id)) = (query.kind, query.id) {
        return match kind.as_str() {
            "tag" => Ok(Target::Tag(id)),
            "galaxy" => Ok(Target::Galaxy(id)),
            "community" => Ok(Target::Community(id)),
            "space" => Ok(Target::Space(id)),
            _ => Err(ApiError::invalid("Unknown target kind.")),
        };
    }
    if !body.is_empty() {
        return serde_json::from_slice(body)
            .map_err(|_| ApiError::invalid("The request body is not what this expects."));
    }
    Err(ApiError::invalid(
        "Specify a target in the body or with `kind` and `id`.",
    ))
}
