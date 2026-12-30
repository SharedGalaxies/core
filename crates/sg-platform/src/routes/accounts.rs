//! Creating an account, signing out, export and deletion. Signing in is in `sign_in`.

use axum::extract::State;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{AppendHeaders, IntoResponse};
use serde::{Deserialize, Serialize};
use sg_platform_api::ConsentedCharacters;

use super::sign_in::{usable, SignInFailure};
use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::{is_handle, random_token, Cookie, Player, TokenHash, SESSION_SECS};
use crate::error::{ApiError, Json};
use crate::history::{Export, ExportedCharacter};
use crate::oauth::check_answer;
use crate::store::{Asked, CreateOutcome, HeldSignUp, NewAccount, NewLink, NewSession};
use crate::text::is_line;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .post("/api/v1/accounts", Caller::Anyone, create)
        .delete("/api/v1/session", Caller::Player, sign_out)
        .get("/api/v1/me/export", Caller::Player, export)
        .delete("/api/v1/me", Caller::Player, delete)
}

/// Unknown fields are refused, so that a password sent by mistake is not taken for something the
/// Platform wants.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    /// Of the sign-up that the player was looking at.
    held_id: String,
    handle: String,
    #[serde(default)]
    display_name: Option<String>,
}

#[derive(Serialize)]
struct Created {
    handle: String,
}

/// Gives an account to somebody who has just proved who they are in this browser.
async fn create(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(new): Json<Create>,
) -> Result<impl IntoResponse, ApiError> {
    if !is_handle(&new.handle) {
        return Err(ApiError::invalid(
            "A handle has 3 to 24 characters: a-z, 0-9 and hyphens.",
        ));
    }
    let display_name = new.display_name.unwrap_or_else(|| new.handle.clone());
    if display_name.is_empty() || !is_line(&display_name, super::passport::MAX_NAME_CHARS) {
        return Err(ApiError::invalid(
            "The name must be one line of up to 40 characters.",
        ));
    }
    let not_proved = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "not_proved",
            "Choose how you want to sign in first.",
        )
    };
    let https = app.config.is_https();
    let browser = Cookie::SignIn.get(&headers, https).ok_or_else(not_proved)?;
    let browser = TokenHash::of(browser);
    let now = app.clock.now();
    let held = app
        .db(move |store| store.held_sign_up(&browser, now))
        .await?
        .ok_or_else(not_proved)?;
    // A sign-in in another tab takes the place of the one that this page shows.
    if held.held_id != new.held_id {
        return Err(ApiError::conflict(
            "other_sign_up",
            "You have signed in another way since this page was opened. Load it again to go on.",
        ));
    }
    // It may have closed since the proof, and nobody would get back in to the new account.
    if !usable(&app).contains(&held.identity.provider) {
        return Err(SignInFailure::Unavailable.into());
    }
    let link = held_characters(&app, &held);
    let account = NewAccount {
        handle: new.handle.clone(),
        display_name,
    };
    let (session, cookie) = new_session(&app, now);
    let created = app
        .db(move |store| store.create_account(&account, &browser, link.as_ref(), &session, now))
        .await?;
    match created {
        CreateOutcome::Created => {}
        CreateOutcome::HandleTaken => {
            return Err(ApiError::conflict("handle_taken", "This handle is taken."))
        }
        CreateOutcome::NothingProved => return Err(not_proved()),
        CreateOutcome::MethodInUse => {
            return Err(SignInFailure::MethodInUse.into());
        }
    }
    Ok((
        StatusCode::CREATED,
        AppendHeaders([
            (SET_COOKIE, cookie),
            (SET_COOKIE, Cookie::SignIn.set(https, None)),
        ]),
        axum::Json(Created { handle: new.handle }),
    ))
}

/// The characters that came with a sign-in by an Origin Galaxy.
fn held_characters(app: &App, held: &HeldSignUp) -> Option<NewLink> {
    let answer: ConsentedCharacters = serde_json::from_str(held.characters.as_deref()?).ok()?;
    let galaxy = app.config.galaxy(&held.identity.provider.id)?;
    // The account is new, so it has unlinked nothing.
    let asked = Asked {
        started: held.proof?,
        proof: held.proof?,
    };
    check_answer(galaxy, answer, asked, held.proved_at).ok()
}

/// A session for the store to open, and the cookie for whoever it is opened for.
pub(super) fn new_session(app: &App, now: u64) -> (NewSession, HeaderValue) {
    let token = random_token();
    let session = NewSession {
        token: TokenHash::of(&token),
        expires_at: now + SESSION_SECS,
    };
    let cookie = Cookie::Session.set(app.config.is_https(), Some(&token));
    (session, cookie)
}

async fn sign_out(
    State(app): State<AppState>,
    player: Player,
) -> Result<impl IntoResponse, ApiError> {
    app.db(move |store| store.close_session(&player.session))
        .await?;
    let cookie = Cookie::Session.set(app.config.is_https(), None);
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]))
}

async fn delete(
    State(app): State<AppState>,
    player: Player,
) -> Result<impl IntoResponse, ApiError> {
    let now = app.clock.now();
    app.db(move |store| store.delete_account(&player.account_id, now))
        .await?;
    let cookie = Cookie::Session.set(app.config.is_https(), None);
    Ok((StatusCode::NO_CONTENT, [(SET_COOKIE, cookie)]))
}

async fn export(
    State(app): State<AppState>,
    player: Player,
) -> Result<axum::Json<Export>, ApiError> {
    let exported_at_unix = app.clock.now();
    let live = app.live.clone();
    let account = app
        .db(move |store| store.own_export(&player.account_id, &live.names()?, exported_at_unix))
        .await?
        .ok_or_else(ApiError::not_found)?;
    let characters = account.shells.into_iter().map(|owned| ExportedCharacter {
        shell_id: owned.shell_id,
        public: owned.public,
        unlinked_at_unix: owned.unlinked_at,
        origin_guild_id: owned.origin_guild_id,
        shell: owned.shell,
    });
    Ok(axum::Json(Export {
        exported_at_unix,
        passport: account.passport,
        sign_in_methods: super::sign_in::exported(&app, account.sign_in_methods),
        link_events: account.link_events,
        characters: characters.collect(),
        attestations: account.proofs,
        directory: account.directory,
    }))
}
