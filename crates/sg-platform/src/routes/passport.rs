//! The Passport, as everyone and as its owner sees it.

use axum::extract::State;
use axum::http::StatusCode;
use serde::Deserialize;
use sg_platform_api::{AttestationProof, HistoryEntry, OwnerPassport, Provenance, PublicPassport};

use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::Player;
use crate::error::{ApiError, Json, Path};
use crate::store::{EditProfileOutcome, ProfileEdit};
use crate::tags::{self, TagError};
use crate::text::{is_date, is_line};

pub(super) const MAX_NAME_CHARS: usize = 40;
const MAX_ROLE_CHARS: usize = 40;
const MAX_TAGLINE_CHARS: usize = 120;
const MAX_PLAYS_AS: usize = 6;
const MAX_PLAYS_AS_CHARS: usize = 30;
const MAX_AROUND_CHARS: usize = 80;
const MAX_ENTRY_CHARS: usize = 80;

pub(super) fn routes(routes: Routes) -> Routes {
    let visibility = "/api/v1/me/characters/{shell_id}/visibility";
    routes
        .get("/api/v1/passports/{handle}", Caller::Anyone, public)
        .get("/api/v1/attestations/{id}", Caller::Anyone, attestation)
        .get("/api/v1/me/passport", Caller::Player, own)
        .patch("/api/v1/me/passport", Caller::Player, edit)
        .put(visibility, Caller::Player, set_visibility)
        .post("/api/v1/me/history", Caller::Player, add_entry)
        .delete(
            "/api/v1/me/history/{entry_id}",
            Caller::Player,
            remove_entry,
        )
}

async fn public(
    State(app): State<AppState>,
    Path(handle): Path<String>,
) -> Result<axum::Json<PublicPassport>, ApiError> {
    app.db(move |store| store.public_passport(&handle))
        .await?
        .map(axum::Json)
        .ok_or_else(ApiError::not_found)
}

async fn attestation(
    State(app): State<AppState>,
    Path(entry_id): Path<String>,
) -> Result<axum::Json<AttestationProof>, ApiError> {
    app.db(move |store| store.public_proof(&entry_id))
        .await?
        .map(axum::Json)
        .ok_or_else(ApiError::not_found)
}

async fn own_passport(app: &App, player: Player) -> Result<axum::Json<OwnerPassport>, ApiError> {
    app.db(move |store| store.own_passport(&player.account_id))
        .await?
        .map(axum::Json)
        .ok_or_else(ApiError::not_found)
}

async fn own(
    State(app): State<AppState>,
    player: Player,
) -> Result<axum::Json<OwnerPassport>, ApiError> {
    own_passport(&app, player).await
}

async fn edit(
    State(app): State<AppState>,
    player: Player,
    Json(mut edit): Json<ProfileEdit>,
) -> Result<axum::Json<OwnerPassport>, ApiError> {
    check(&edit)?;
    if let Some(interests) = &mut edit.interests {
        let network_tags = app.db(|store| store.network_tags()).await?;
        let known = tags::resolve_interests(interests, &app.config, &network_tags)
            .map_err(TagError::into_api_error)?;
        *interests = known.into_iter().map(|tag| tag.id).collect();
    }
    let account_id = player.account_id.clone();
    match app
        .db(move |store| store.edit_profile(&account_id, &edit))
        .await?
    {
        EditProfileOutcome::Saved => own_passport(&app, player).await,
        EditProfileOutcome::GalaxyNotLinked(galaxy_id) => Err(ApiError::conflict(
            "galaxy_not_linked",
            &format!("Link `{galaxy_id}` to your Passport before you use its tags."),
        )),
    }
}

fn check(edit: &ProfileEdit) -> Result<(), ApiError> {
    let fits = |text: &Option<String>, max| text.as_deref().is_none_or(|text| is_line(text, max));
    if edit.display_name.as_deref() == Some("") || !fits(&edit.display_name, MAX_NAME_CHARS) {
        return Err(ApiError::invalid(
            "The name must be one line of up to 40 characters.",
        ));
    }
    if !fits(&edit.role, MAX_ROLE_CHARS) {
        return Err(ApiError::invalid(
            "The role must be one line of up to 40 characters.",
        ));
    }
    if !fits(&edit.tagline, MAX_TAGLINE_CHARS) {
        return Err(ApiError::invalid(
            "The tagline must be one line of up to 120 characters.",
        ));
    }
    if !fits(&edit.around, MAX_AROUND_CHARS) {
        return Err(ApiError::invalid(
            "When you are around must be one line of up to 80 characters.",
        ));
    }
    let plays_as = edit.plays_as.as_deref().unwrap_or_default();
    if plays_as.len() > MAX_PLAYS_AS
        || plays_as
            .iter()
            .any(|entry| entry.is_empty() || !is_line(entry, MAX_PLAYS_AS_CHARS))
    {
        return Err(ApiError::invalid(
            "What you play as can have 6 entries of up to 30 characters.",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Visibility {
    public: bool,
}

/// Shows or hides one character. There is no way to do it for all at once.
async fn set_visibility(
    State(app): State<AppState>,
    player: Player,
    Path(shell_id): Path<String>,
    Json(Visibility { public }): Json<Visibility>,
) -> Result<StatusCode, ApiError> {
    let known = app
        .db(move |store| store.set_character_public(&player.account_id, &shell_id, public))
        .await?;
    if known {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewEntry {
    title: String,
    #[serde(default)]
    when: String,
}

async fn add_entry(
    State(app): State<AppState>,
    player: Player,
    Json(NewEntry { title, when }): Json<NewEntry>,
) -> Result<(StatusCode, axum::Json<HistoryEntry>), ApiError> {
    if title.is_empty() || !is_line(&title, MAX_ENTRY_CHARS) {
        return Err(ApiError::invalid(
            "An entry must be one line of up to 80 characters.",
        ));
    }
    if !is_date(&when) {
        return Err(ApiError::invalid(
            "The date must be a year, a month or a day, such as 2025, 2025-06 or 2025-06-14.",
        ));
    }
    let entry_id = app
        .db({
            let (title, when) = (title.clone(), when.clone());
            move |store| store.add_self_history(&player.account_id, &title, &when)
        })
        .await?
        .ok_or_else(|| {
            ApiError::conflict("history_full", "You can have 20 entries of your own.")
        })?;
    let entry = HistoryEntry {
        entry_id,
        title,
        when,
        provenance: Provenance::SelfAuthored,
    };
    Ok((StatusCode::CREATED, axum::Json(entry)))
}

async fn remove_entry(
    State(app): State<AppState>,
    player: Player,
    Path(entry_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let known = app
        .db(move |store| store.remove_self_history(&player.account_id, &entry_id))
        .await?;
    if known {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ApiError::not_found())
    }
}
