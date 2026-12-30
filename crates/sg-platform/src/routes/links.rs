//! Linking characters: with a code that the player enters in the game, or by consent on their
//! galaxy's website.

use axum::extract::{DefaultBodyLimit, State};
use axum::handler::Handler;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sg_platform_api::{ConsentedCharacter, LinkClaim, LinkClaimed, MAX_CLAIM_BYTES};

use super::sign_in::{finish_with_galaxy, too_often};
use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::{
    not_signed_in, random_id, random_token, session_hash, OriginGalaxy, Player, ShortCode,
    TokenHash,
};
use crate::config::GalaxyConfig;
use crate::error::{ApiError, Json, Path, Query};
use crate::oauth::{
    authorize_url, check_answer, check_characters, redirect_uri, LinkFailure, ATTEMPT_SECS,
};
use crate::store::{Asked, CodeState, KeepCodeOutcome, LinkAttempt, LinkCode, LinkOutcome};

/// How long a Link Code can be entered.
const CODE_SECS: u64 = 10 * 60;
/// What a Link Code begins with, so that people know it when they see it.
const CODE_PREFIX: &str = "SG";
/// Longest ID of a character that is counted. Longer ones are refused.
const MAX_ID_BYTES: usize = 256;

pub(super) fn routes(routes: Routes) -> Routes {
    routes
        .post("/api/v1/me/link-codes", Caller::Player, make_code)
        .get(
            "/api/v1/me/link-codes/{code_id}",
            Caller::Player,
            code_state,
        )
        .post(
            "/api/v1/origin/link-claim",
            Caller::OriginGalaxy,
            claim.layer(DefaultBodyLimit::max(MAX_CLAIM_BYTES)),
        )
        .post("/api/v1/me/links", Caller::Player, start)
        .delete("/api/v1/me/links/{galaxy_id}", Caller::Player, unlink)
        .delete(
            "/api/v1/me/characters/{shell_id}",
            Caller::Player,
            unlink_character,
        )
        .get("/link/{galaxy_id}/callback", Caller::Reader, callback)
}

fn known_galaxy<'a>(app: &'a App, galaxy_id: &str) -> Result<&'a GalaxyConfig, ApiError> {
    app.config.galaxy(galaxy_id).ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_galaxy",
            "There is no such galaxy.",
        )
    })
}

// ------------------------------------------------------------- In the game

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MakeCode {
    /// Without one, the code works in every galaxy.
    #[serde(default)]
    galaxy_id: Option<String>,
}

#[derive(Serialize)]
struct MadeCode {
    /// Shown this once.
    code: String,
    code_id: String,
    galaxy_id: Option<String>,
    expires_at_unix: u64,
}

async fn make_code(
    State(app): State<AppState>,
    player: Player,
    Json(MakeCode { galaxy_id }): Json<MakeCode>,
) -> Result<(StatusCode, axum::Json<MadeCode>), ApiError> {
    if let Some(galaxy_id) = &galaxy_id {
        if !known_galaxy(&app, galaxy_id)?.links_by_code() {
            return Err(no_codes());
        }
    }
    let now = app.clock.now();
    app.link_codes
        .attempt(player.account_id, now)
        .map_err(|wait| too_often("You asked for many codes.", wait))?;
    let expires_at_unix = now + CODE_SECS;
    loop {
        let code = ShortCode::generate();
        let code_id = random_id();
        let kept = LinkCode {
            code: code.hash(),
            code_id: code_id.clone(),
            session: player.session,
            galaxy_id: galaxy_id.clone(),
            expires_at_unix,
        };
        let kept = app
            .db(move |store| store.keep_link_code(&kept, now))
            .await?;
        match kept {
            KeepCodeOutcome::Kept => {
                let made = MadeCode {
                    code: format!("{CODE_PREFIX}-{}", code.grouped()),
                    code_id,
                    galaxy_id,
                    expires_at_unix,
                };
                return Ok((StatusCode::CREATED, axum::Json(made)));
            }
            KeepCodeOutcome::SignedOut => return Err(not_signed_in()),
            KeepCodeOutcome::Taken => {}
        }
    }
}

/// Tells the page that shows a code whether it was used, and for whom.
async fn code_state(
    State(app): State<AppState>,
    player: Player,
    Path(code_id): Path<String>,
) -> Result<axum::Json<serde_json::Value>, ApiError> {
    let now = app.clock.now();
    let state = app
        .db(move |store| store.link_code(&player.session, &code_id, now))
        .await?;
    match state.ok_or_else(ApiError::not_found)? {
        CodeState::Waiting => Ok(axum::Json(json!({ "used": false }))),
        CodeState::Used(name) => Ok(axum::Json(json!({ "used": true, "linked": name }))),
    }
}

fn no_codes() -> ApiError {
    ApiError::conflict(
        "no_link_codes",
        "This galaxy does not take link codes in the game.",
    )
}

/// The galaxy answers for whoever entered the code being signed in to it as this character. What it
/// hears back is the same whether the character is new, comes back or changes accounts, and it learns
/// nothing about the account.
async fn claim(
    State(app): State<AppState>,
    OriginGalaxy(galaxy_id): OriginGalaxy,
    Json(claim): Json<LinkClaim>,
) -> Result<axum::Json<LinkClaimed>, ApiError> {
    let galaxy = known_galaxy(&app, &galaxy_id)?;
    if !galaxy.links_by_code() {
        return Err(no_codes());
    }
    let invalid = || ApiError::invalid("This does not describe one character of this galaxy.");
    let character_id = claim.canonical_character_id.clone();
    if !(1..=MAX_ID_BYTES).contains(&character_id.len()) {
        return Err(invalid());
    }
    let now = app.clock.now();
    let too_often = |wait| too_often("That was tried too often.", wait);
    app.claims
        .attempt((galaxy_id.clone(), character_id.clone()), now)
        .map_err(too_often)?;
    app.galaxy_claims
        .attempt(galaxy_id, now)
        .map_err(too_often)?;
    let code = ShortCode::parse(&claim.code, CODE_PREFIX);
    let character = describe(galaxy, claim).ok_or_else(invalid)?;
    let link = check_characters(galaxy, vec![character], now).map_err(|_| invalid())?;
    if link.characters[0].shell.display_name.is_empty() {
        return Err(invalid());
    }
    let is_linked = match code.map(|code| code.hash()) {
        Some(code) => {
            app.db(move |store| store.claim_link(&code, &link, now))
                .await?
        }
        None => false,
    };
    if !is_linked {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_code",
            "This code is not right, was used or is too old. Get a new one on your Passport.",
        ));
    }
    Ok(axum::Json(LinkClaimed {
        canonical_character_id: character_id,
        message: "This character is linked to your Passport. One that is new there stays hidden \
                  until you show it. One that comes back is as you left it."
            .to_owned(),
    }))
}

/// Puts a claim together, or returns `None` if its parts are about different characters.
fn describe(galaxy: &GalaxyConfig, claim: LinkClaim) -> Option<ConsentedCharacter> {
    let mut shell = claim.shell.unwrap_or_else(|| sg_proto::CharacterShell {
        scale: 1.0,
        ..Default::default()
    });
    let fits = |stated: &str, known: &str| stated.is_empty() || stated == known;
    if !fits(&shell.origin_galaxy_id, &galaxy.galaxy_id)
        || !fits(&shell.canonical_character_id, &claim.canonical_character_id)
    {
        return None;
    }
    shell.origin_galaxy_id = galaxy.galaxy_id.clone();
    shell.canonical_character_id = claim.canonical_character_id;
    shell.display_name = claim.display_name;
    if !claim.species_template.is_empty() {
        shell.species_template = claim.species_template;
    }
    if !claim.title.is_empty() {
        shell.title = claim.title;
    }
    Some(ConsentedCharacter {
        shell,
        origin_guild_id: claim.origin_guild_id,
        history: claim.history,
    })
}

// ---------------------------------------------------- On the galaxy's website

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    galaxy_id: String,
}

#[derive(Serialize)]
struct Started {
    /// Where the player's browser goes next.
    authorize_url: String,
}

/// Starts a link, or the refresh of one, which runs the same way.
async fn start(
    State(app): State<AppState>,
    player: Player,
    Json(Start { galaxy_id }): Json<Start>,
) -> Result<(StatusCode, axum::Json<Started>), ApiError> {
    let galaxy = known_galaxy(&app, &galaxy_id)?;
    let closed = || {
        ApiError::conflict(
            "galaxy_closed",
            "This galaxy cannot be linked on its website.",
        )
    };
    let oauth = galaxy.login().ok_or_else(closed)?;
    let (state, verifier) = (random_token(), random_token());
    let redirect_uri = redirect_uri(&app.config.public_url, &galaxy_id);
    let authorize_url =
        authorize_url(oauth, &redirect_uri, &state, &verifier).map_err(|_| closed())?;
    let now = app.clock.now();
    let started = app.db(|store| store.next_number()).await?;
    let attempt = LinkAttempt {
        state: TokenHash::of(&state),
        session: player.session,
        galaxy_id,
        verifier,
        started,
        expires_at_unix: now + ATTEMPT_SECS,
    };
    app.db(move |store| store.start_link(&attempt, now)).await?;
    Ok((StatusCode::CREATED, axum::Json(Started { authorize_url })))
}

/// What an authorization server adds to the address it sends the browser back to.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct OAuthAnswer {
    pub state: String,
    code: Option<String>,
    error: Option<String>,
}

impl OAuthAnswer {
    pub fn code(&self) -> Result<String, LinkFailure> {
        match (self.error.as_deref(), &self.code) {
            (Some("access_denied"), _) => Err(LinkFailure::Denied),
            (None, Some(code)) => Ok(code.clone()),
            _ => Err(LinkFailure::GalaxyRefused),
        }
    }
}

/// Where the galaxy sends the browser back to, from linking and from signing in. The answer is a page
/// either way, since a person is looking at it.
async fn callback(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(galaxy_id): Path<String>,
    query: Result<Query<OAuthAnswer>, ApiError>,
) -> Response {
    let answer = query.map(|Query(answer)| answer).unwrap_or_default();
    // The attempt is spent before anything else is looked at, so there is no second try with it.
    let state = TokenHash::of(&answer.state);
    let attempt = app.db(move |store| store.take_link_attempt(&state)).await;
    if matches!(attempt, Ok(None)) {
        if let Some(arrived) = finish_with_galaxy(&app, &headers, &galaxy_id, &answer).await {
            return arrived;
        }
    }
    let linked = match attempt {
        Ok(attempt) => finish(&app, &headers, &galaxy_id, &answer, attempt).await,
        Err(_) => Err(LinkFailure::Internal),
    };
    match linked {
        Ok(()) => Redirect::to("/passport"),
        Err(failure) => {
            tracing::info!(
                galaxy = galaxy_id,
                failure = failure.code(),
                "link not made"
            );
            Redirect::to(&format!("/passport?link={}", failure.code()))
        }
    }
    .into_response()
}

async fn finish(
    app: &App,
    headers: &HeaderMap,
    galaxy_id: &str,
    answer: &OAuthAnswer,
    attempt: Option<LinkAttempt>,
) -> Result<(), LinkFailure> {
    let internal = |_| LinkFailure::Internal;
    let now = app.clock.now();
    let session = session_hash(headers, app.config.is_https()).ok_or(LinkFailure::NotSignedIn)?;
    app.db(move |store| store.session(&session, now))
        .await
        .map_err(internal)?
        .ok_or(LinkFailure::NotSignedIn)?;
    let attempt = attempt
        .filter(|attempt| attempt.galaxy_id == galaxy_id && now < attempt.expires_at_unix)
        .ok_or(LinkFailure::Expired)?;
    if attempt.session != session {
        return Err(LinkFailure::OtherSession);
    }
    let code = answer.code()?;
    let galaxy = app
        .config
        .galaxy(galaxy_id)
        .ok_or(LinkFailure::GalaxyClosed)?;
    let oauth = galaxy.login().ok_or(LinkFailure::GalaxyClosed)?;
    let redirect_uri = redirect_uri(&app.config.public_url, galaxy_id);
    let asked = Asked {
        started: attempt.started,
        proof: app
            .db(|store| store.next_number())
            .await
            .map_err(internal)?,
    };
    let answer = app
        .origins
        .consented_characters(oauth, &redirect_uri, &code, &attempt.verifier)
        .await?;
    // What was so when the galaxy was asked may not be so any more.
    let link = check_answer(galaxy, answer, asked, now)?;
    let now = app.clock.now();
    match app
        .db(move |store| store.save_link(&link, &session, now))
        .await
        .map_err(internal)?
    {
        LinkOutcome::Linked => Ok(()),
        LinkOutcome::SignedOut => Err(LinkFailure::NotSignedIn),
        LinkOutcome::Superseded => Err(LinkFailure::Superseded),
    }
}

// ---------------------------------------------------------------- Unlinking

/// Works for a galaxy that is closed or does not answer as well, since nobody has to ask it.
async fn unlink(
    State(app): State<AppState>,
    player: Player,
    Path(galaxy_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    if app.config.galaxy(&galaxy_id).is_none() {
        let account_id = player.account_id.clone();
        let own = app.db(move |store| store.own_characters(&account_id));
        let own = own.await?;
        if !own.iter().any(|own| own.character.galaxy_id == galaxy_id) {
            return Err(ApiError::not_found());
        }
    }
    let now = app.clock.now();
    let known = app
        .db(move |store| store.unlink_galaxy(&player.account_id, &galaxy_id, now))
        .await?;
    known
        .then_some(StatusCode::NO_CONTENT)
        .ok_or_else(ApiError::not_found)
}

async fn unlink_character(
    State(app): State<AppState>,
    player: Player,
    Path(shell_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let now = app.clock.now();
    let known = app
        .db(move |store| store.unlink_character(&player.account_id, &shell_id, now))
        .await?;
    known
        .then_some(StatusCode::NO_CONTENT)
        .ok_or_else(ApiError::not_found)
}
