//! Signing in with any method, and attaching and removing methods.
//!
//! Every method runs the same way. A start remembers which browser asked, what has to come back and,
//! for a method to attach, whose session it was. A finish checks the provider's proof, and
//! [`complete`] decides from that alone what it is good for.

use axum::extract::State;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{AppendHeaders, IntoResponse, Redirect, Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sg_platform_api::ConsentedCharacters;

use super::links::OAuthAnswer;
use super::{Caller, Routes};
use crate::app::{App, AppState};
use crate::auth::{
    is_handle, not_signed_in, random_id, random_token, session_hash, Cookie, Player, ShortCode,
    TokenHash, SIGN_IN_SECS,
};
use crate::error::{ApiError, Json, Path, Query};
use crate::mail::{sign_in_mail, EmailAddress};
use crate::oauth::{
    authorize_url, check_answer, redirect_uri, sign_in_redirect_uri, sign_in_url, LinkFailure,
    EXTERNAL,
};
use crate::passkey::{self, Assertion, Registration};
use crate::store::{
    Asked, AttachOutcome, DetachOutcome, HeldSignUp, Identity, OwnIdentity, ProviderRef,
    SignInAttempt, SignInOutcome,
};

/// The other kinds of provider. The ID of an Origin Galaxy is its `galaxy_id`, that of passkeys the
/// site they are for, and there is one provider of email.
const ORIGIN: &str = "origin";
const PASSKEY: &str = "passkey";
const EMAIL: &str = "email";

pub(super) fn routes(routes: Routes) -> Routes {
    let own = "/api/v1/me/sign-in-methods";
    routes
        .get("/api/v1/sign-in", Caller::Anyone, offered)
        .post("/api/v1/sign-in", Caller::Anyone, start_anew)
        .post("/api/v1/sign-in/finish", Caller::Anyone, finish)
        .get("/api/v1/sign-in/held", Caller::Reader, held)
        .get("/sign-in/{provider_id}/callback", Caller::Reader, callback)
        .get(own, Caller::Player, own_methods)
        .post(own, Caller::Player, start_attaching)
        .delete(
            "/api/v1/me/sign-in-methods/{identity_id}",
            Caller::Player,
            detach,
        )
}

/// Why nobody was signed in and nothing was attached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInFailure {
    /// It took too long, was finished before, or was started in another browser.
    Expired,
    Denied,
    /// The provider ended it for a reason that is not the player's.
    Refused,
    /// The provider is not offered, or not any more.
    Unavailable,
    /// The provider did not answer in time, or not with an answer.
    NoAnswer,
    InvalidAnswer,
    TooManyCharacters,
    /// The session that a method was for has ended.
    SignedOut,
    /// The method belongs to another account. Which one is not said.
    MethodInUse,
    /// No account has this passkey.
    UnknownPasskey,
    Internal,
}

impl SignInFailure {
    pub const ALL: [Self; 11] = [
        Self::Expired,
        Self::Denied,
        Self::Refused,
        Self::Unavailable,
        Self::NoAnswer,
        Self::InvalidAnswer,
        Self::TooManyCharacters,
        Self::SignedOut,
        Self::MethodInUse,
        Self::UnknownPasskey,
        Self::Internal,
    ];

    /// As in `/passport?sign_in=<code>`.
    pub fn code(self) -> &'static str {
        match self {
            Self::Expired => "sign_in_expired",
            Self::Denied => "denied",
            Self::Refused => "refused",
            Self::Unavailable => "method_unavailable",
            Self::NoAnswer => "no_answer",
            Self::InvalidAnswer => "invalid_answer",
            Self::TooManyCharacters => "too_many_characters",
            Self::SignedOut => "not_signed_in",
            Self::MethodInUse => "method_in_use",
            Self::UnknownPasskey => "unknown_passkey",
            Self::Internal => "internal",
        }
    }
}

impl From<LinkFailure> for SignInFailure {
    fn from(failure: LinkFailure) -> Self {
        match failure {
            LinkFailure::Expired | LinkFailure::OtherSession | LinkFailure::Superseded => {
                Self::Expired
            }
            LinkFailure::NotSignedIn => Self::SignedOut,
            LinkFailure::Denied => Self::Denied,
            LinkFailure::GalaxyRefused => Self::Refused,
            LinkFailure::GalaxyClosed => Self::Unavailable,
            LinkFailure::GalaxyUnavailable => Self::NoAnswer,
            LinkFailure::InvalidAnswer => Self::InvalidAnswer,
            LinkFailure::TooManyCharacters => Self::TooManyCharacters,
            LinkFailure::Internal => Self::Internal,
        }
    }
}

impl From<SignInFailure> for ApiError {
    fn from(failure: SignInFailure) -> Self {
        let (status, message) = match failure {
            SignInFailure::Expired => (
                StatusCode::BAD_REQUEST,
                "That is not right, or it is too old. It has to be finished within ten minutes, in \
                 the browser where you started.",
            ),
            SignInFailure::Unavailable => {
                (StatusCode::CONFLICT, "This way to sign in is not offered here.")
            }
            SignInFailure::InvalidAnswer => {
                (StatusCode::BAD_REQUEST, "That could not be verified. Try again.")
            }
            SignInFailure::SignedOut => return not_signed_in(),
            SignInFailure::MethodInUse => (
                StatusCode::CONFLICT,
                "This already belongs to a Platform Account. Remove it there first, or use another \
                 one.",
            ),
            SignInFailure::UnknownPasskey => (
                StatusCode::UNAUTHORIZED,
                "Nobody signs in with this passkey any more. Use another way, or create an account.",
            ),
            SignInFailure::Denied
            | SignInFailure::Refused
            | SignInFailure::NoAnswer
            | SignInFailure::TooManyCharacters
            | SignInFailure::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Something went wrong. Nothing was changed.",
            ),
        };
        Self::new(status, failure.code(), message)
    }
}

fn internal(_: ApiError) -> SignInFailure {
    SignInFailure::Internal
}

// ------------------------------------------------------------------ Offered

/// A provider of `external` or `origin` identities.
#[derive(Serialize)]
struct Named {
    id: String,
    name: String,
}

#[derive(Serialize)]
struct Offered {
    providers: Vec<Named>,
    galaxies: Vec<Named>,
    passkeys: bool,
    email: bool,
}

async fn offered(State(app): State<AppState>) -> axum::Json<Offered> {
    let providers = app.config.sign_in.iter();
    let providers = providers.filter_map(|provider| provider.provider().ok());
    let galaxies = app.config.galaxies.iter();
    let galaxies = galaxies.filter(|galaxy| galaxy.login().is_some_and(|oauth| oauth.sign_in));
    axum::Json(Offered {
        providers: providers
            .map(|provider| Named {
                id: provider.id,
                name: provider.name,
            })
            .collect(),
        galaxies: galaxies
            .map(|galaxy| Named {
                id: galaxy.galaxy_id.clone(),
                name: galaxy.name.clone(),
            })
            .collect(),
        passkeys: app.passkeys.is_some(),
        email: app.mail.is_some(),
    })
}

/// Every provider that would let somebody in now.
pub(super) fn usable(app: &App) -> Vec<ProviderRef> {
    let of = |kind: &str, id: &str| ProviderRef {
        kind: kind.to_owned(),
        id: id.to_owned(),
    };
    let external = app.config.sign_in.iter();
    let external = external.map(|provider| of(EXTERNAL, &provider.id));
    let galaxies = app.config.galaxies.iter();
    let galaxies = galaxies.filter(|galaxy| galaxy.login().is_some_and(|oauth| oauth.sign_in));
    let galaxies = galaxies.map(|galaxy| of(ORIGIN, &galaxy.galaxy_id));
    let passkeys = app.passkeys.iter().map(|site| of(PASSKEY, &site.id));
    let email = app.mail.iter().map(|_| of(EMAIL, ""));
    external
        .chain(galaxies)
        .chain(passkeys)
        .chain(email)
        .collect()
}

// -------------------------------------------------------------------- Start

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case", deny_unknown_fields)]
enum Start {
    External {
        provider_id: String,
    },
    Origin {
        galaxy_id: String,
    },
    /// One that the player has already.
    Passkey {},
    NewPasskey {},
    Email {
        address: String,
    },
}

/// What the page does next.
#[derive(Serialize)]
#[serde(tag = "next", rename_all = "snake_case")]
enum Started {
    /// Leave for the provider.
    Redirect { authorize_url: String },
    /// Ask the browser for a passkey.
    Passkey {
        challenge: String,
        site_id: String,
        algorithms: [i64; 3],
        /// For a new passkey, which says it whenever it is used.
        user_id: String,
        /// Those that the account has already.
        known: Vec<String>,
    },
    /// Ask the player for the code in their mail.
    Code,
}

type StartAnswer = (
    StatusCode,
    AppendHeaders<[(axum::http::HeaderName, axum::http::HeaderValue); 1]>,
    axum::Json<Started>,
);

async fn start_anew(
    State(app): State<AppState>,
    Json(start): Json<Start>,
) -> Result<StartAnswer, ApiError> {
    begin(&app, None, start).await
}

async fn start_attaching(
    State(app): State<AppState>,
    player: Player,
    Json(start): Json<Start>,
) -> Result<StartAnswer, ApiError> {
    if matches!(start, Start::Passkey {}) {
        return Err(ApiError::invalid("A passkey that exists cannot be added."));
    }
    begin(&app, Some(player), start).await
}

async fn begin(app: &App, player: Option<Player>, start: Start) -> Result<StartAnswer, ApiError> {
    let unavailable = || ApiError::from(SignInFailure::Unavailable);
    let browser = random_token();
    let token = random_token();
    let now = app.clock.now();
    let mut mail = None;
    let (kind, id, state, payload, started) = match start {
        Start::External { provider_id } => {
            let provider = app.config.sign_in_provider(&provider_id);
            let provider = provider.ok_or_else(unavailable)?;
            let back = sign_in_redirect_uri(&app.config.public_url, &provider_id);
            let verifier = random_token();
            let authorize_url =
                sign_in_url(&provider, &back, &token, &verifier).map_err(|_| unavailable())?;
            let started = Started::Redirect { authorize_url };
            (
                EXTERNAL,
                provider_id,
                TokenHash::of(&token),
                verifier,
                started,
            )
        }
        Start::Origin { galaxy_id } => {
            let galaxy = app.config.galaxy(&galaxy_id);
            let oauth = galaxy.and_then(|galaxy| galaxy.login());
            let oauth = oauth.filter(|oauth| oauth.sign_in);
            let oauth = oauth.ok_or_else(unavailable)?;
            let back = redirect_uri(&app.config.public_url, &galaxy_id);
            let verifier = random_token();
            let authorize_url =
                authorize_url(oauth, &back, &token, &verifier).map_err(|_| unavailable())?;
            let started = Started::Redirect { authorize_url };
            (ORIGIN, galaxy_id, TokenHash::of(&token), verifier, started)
        }
        start @ (Start::Passkey {} | Start::NewPasskey {}) => {
            let site = app.passkeys.as_ref().ok_or_else(unavailable)?;
            let is_new = matches!(start, Start::NewPasskey {});
            let own = match &player {
                Some(player) => {
                    let account_id = player.account_id.clone();
                    app.db(move |store| store.own_identities(&account_id))
                        .await?
                }
                None => Vec::new(),
            };
            let own = own.into_iter();
            let own = own.filter(|own| own.provider.kind == PASSKEY && own.provider.id == site.id);
            let user_id = random_token();
            let started = Started::Passkey {
                challenge: token.clone(),
                site_id: site.id.clone(),
                algorithms: passkey::ALGORITHMS,
                user_id: user_id.clone(),
                known: own.map(|own| own.subject).collect(),
            };
            let payload = if is_new { user_id } else { String::new() };
            let state = TokenHash::of(&token);
            (PASSKEY, site.id.clone(), state, payload, started)
        }
        Start::Email { address } => {
            let sender = app.mail.clone().ok_or_else(unavailable)?;
            let address = EmailAddress::parse(&address).ok_or_else(|| {
                ApiError::invalid("That is not an email address we can write to.")
            })?;
            app.mails
                .attempt(address.clone(), now)
                .map_err(|wait| too_often("We just wrote to this address.", wait))?;
            let code = ShortCode::generate();
            let public_url = &app.config.public_url;
            let text = sign_in_mail(address.clone(), public_url, &code, SIGN_IN_SECS / 60);
            mail = Some((sender, text));
            let state = code.hash_for(&browser);
            let address = address.as_str().to_owned();
            (EMAIL, String::new(), state, address, Started::Code)
        }
    };
    let attempt = SignInAttempt {
        browser: TokenHash::of(&browser),
        state,
        session: player.map(|player| player.session),
        provider: ProviderRef {
            kind: kind.to_owned(),
            id,
        },
        payload,
        started: app.db(|store| store.next_number()).await?,
        expires_at_unix: now + SIGN_IN_SECS,
    };
    app.db(move |store| store.start_sign_in(&attempt, now))
        .await?;
    if let Some((sender, mail)) = mail {
        let sent = tokio::task::spawn_blocking(move || sender.send(&mail)).await;
        if !matches!(sent, Ok(Ok(()))) {
            tracing::error!("a sign-in mail could not be sent");
            return Err(ApiError::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "mail_failed",
                "We could not send the mail. Try again later, or use another way.",
            ));
        }
    }
    let cookie = Cookie::SignIn.set(app.config.is_https(), Some(&browser));
    Ok((
        StatusCode::CREATED,
        AppendHeaders([(SET_COOKIE, cookie)]),
        axum::Json(started),
    ))
}

pub(super) fn too_often(what: &str, wait: u64) -> ApiError {
    ApiError::new(
        StatusCode::TOO_MANY_REQUESTS,
        "too_many_attempts",
        &format!("{what} Wait a few minutes, and try again."),
    )
    .with_details(json!({ "retry_after_secs": wait }))
}

// ------------------------------------------------------------------- Finish

/// What an Origin Galaxy said when it was asked, with the number and the time of that.
struct GalaxyAnswer {
    characters: ConsentedCharacters,
    asked: Asked,
    asked_at: u64,
}

/// What a provider proved, and is good for.
struct Proof {
    identity: Identity,
    /// The stored credential that it was checked with.
    checked_with: Option<String>,
    /// A new passkey proves only that somebody can make one, so it never signs anybody in.
    is_new: bool,
    answer: Option<GalaxyAnswer>,
}

impl Proof {
    fn of(identity: Identity) -> Self {
        Self {
            identity,
            checked_with: None,
            is_new: false,
            answer: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    SignedIn,
    /// The player is known to the provider and not here yet.
    ChooseHandle,
    Attached,
}

/// What came of a sign-in, with the cookies it sets.
struct Completed {
    outcome: Outcome,
    cookies: Vec<axum::http::HeaderValue>,
}

impl Completed {
    fn with(self, answer: impl IntoResponse) -> Response {
        let cookies = self.cookies.into_iter();
        let cookies: Vec<_> = cookies.map(|cookie| (SET_COOKIE, cookie)).collect();
        (AppendHeaders(cookies), answer).into_response()
    }
}

async fn take_attempt(
    app: &App,
    headers: &HeaderMap,
    state: impl FnOnce(&str) -> TokenHash,
) -> Result<SignInAttempt, SignInFailure> {
    let browser = Cookie::SignIn.get(headers, app.config.is_https());
    let browser = browser.ok_or(SignInFailure::Expired)?;
    let (browser, state) = (TokenHash::of(browser), state(browser));
    let now = app.clock.now();
    app.db(move |store| store.take_sign_in(&browser, &state, now))
        .await
        .map_err(internal)?
        .ok_or(SignInFailure::Expired)
}

/// Signs the player in, attaches the method, or keeps the proof until the player has a handle. Which
/// one was settled when the attempt began, except that nobody knows before the proof whether there
/// is an account.
async fn complete(
    app: &App,
    headers: &HeaderMap,
    attempt: &SignInAttempt,
    proof: Proof,
) -> Result<Completed, SignInFailure> {
    let https = app.config.is_https();
    let now = app.clock.now();
    let Proof {
        identity,
        checked_with,
        is_new,
        answer,
    } = proof;
    // The operator may have stopped offering it since the attempt began.
    if !usable(app).contains(&identity.provider) {
        return Err(SignInFailure::Unavailable);
    }
    // Checked now, so that an answer which breaks the contract signs nobody in.
    let characters = answer
        .as_ref()
        .map(|answer| serde_json::to_string(&answer.characters))
        .transpose()
        .map_err(|_| SignInFailure::Internal)?;
    let proof = answer.as_ref().map(|answer| answer.asked.proof);
    let proved_at = answer.as_ref().map_or(now, |answer| answer.asked_at);
    let link = match answer {
        Some(answer) => {
            let galaxy = app.config.galaxy(&identity.provider.id);
            let galaxy = galaxy.ok_or(SignInFailure::Unavailable)?;
            Some(check_answer(
                galaxy,
                answer.characters,
                answer.asked,
                proved_at,
            )?)
        }
        None => None,
    };
    let done = Cookie::SignIn.set(https, None);

    if let Some(session) = attempt.session {
        if session_hash(headers, https) != Some(session) {
            return Err(SignInFailure::SignedOut);
        }
        let attached = app
            .db(move |store| store.attach_identity(&session, &identity, link.as_ref(), now))
            .await
            .map_err(internal)?;
        return match attached {
            AttachOutcome::Attached => Ok(Completed {
                outcome: Outcome::Attached,
                cookies: vec![done],
            }),
            AttachOutcome::SignedOut => Err(SignInFailure::SignedOut),
            AttachOutcome::InUse => Err(SignInFailure::MethodInUse),
        };
    }

    if !is_new {
        let (session, cookie) = super::accounts::new_session(app, now);
        let identity = identity.clone();
        let is_check = checked_with.is_some();
        let signed_in = app
            .db(move |store| {
                store.sign_in(
                    &identity,
                    checked_with.as_deref(),
                    link.as_ref(),
                    &session,
                    now,
                )
            })
            .await
            .map_err(internal)?;
        match signed_in {
            SignInOutcome::SignedIn => {
                return Ok(Completed {
                    outcome: Outcome::SignedIn,
                    cookies: vec![cookie, done],
                })
            }
            SignInOutcome::Unknown if is_check => return Err(SignInFailure::UnknownPasskey),
            SignInOutcome::Unknown => {}
            SignInOutcome::Stale => return Err(SignInFailure::Expired),
        }
    }

    // From here on the cookie stands for the proof, so it is a new one.
    let browser = random_token();
    let hash = TokenHash::of(&browser);
    let held = HeldSignUp {
        held_id: random_id(),
        identity,
        characters,
        proof,
        proved_at,
    };
    app.db(move |store| store.hold_sign_up(&hash, &held, now + SIGN_IN_SECS, now))
        .await
        .map_err(internal)?;
    Ok(Completed {
        outcome: Outcome::ChooseHandle,
        cookies: vec![Cookie::SignIn.set(https, Some(&browser))],
    })
}

#[derive(Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum Finish {
    Passkey(Assertion),
    NewPasskey(Registration),
    Email { code: String },
}

#[derive(Serialize)]
struct Finished {
    outcome: Outcome,
}

async fn finish(
    State(app): State<AppState>,
    headers: HeaderMap,
    Json(finish): Json<Finish>,
) -> Result<Response, ApiError> {
    let (attempt, proof) = match finish {
        Finish::Email { code } => by_email(&app, &headers, &code).await?,
        Finish::Passkey(answer) => by_passkey(&app, &headers, answer).await?,
        Finish::NewPasskey(answer) => by_new_passkey(&app, &headers, answer).await?,
    };
    let completed = complete(&app, &headers, &attempt, proof).await?;
    let outcome = completed.outcome;
    Ok(completed.with(axum::Json(Finished { outcome })))
}

async fn by_email(
    app: &App,
    headers: &HeaderMap,
    code: &str,
) -> Result<(SignInAttempt, Proof), SignInFailure> {
    let code = ShortCode::parse(code, "").ok_or(SignInFailure::Expired)?;
    let attempt = take_attempt(app, headers, |browser| code.hash_for(browser)).await?;
    if attempt.provider.kind != EMAIL {
        return Err(SignInFailure::Expired);
    }
    let address = attempt.payload.clone();
    let identity = Identity {
        provider: attempt.provider.clone(),
        subject: address.clone(),
        label: address.clone(),
        verified_email: Some(address),
        credential: String::new(),
    };
    Ok((attempt, Proof::of(identity)))
}

async fn passkey_attempt(
    app: &App,
    headers: &HeaderMap,
    client_data: &str,
    is_new: bool,
) -> Result<(SignInAttempt, String), SignInFailure> {
    let challenge = passkey::challenge_of(client_data).map_err(|_| SignInFailure::InvalidAnswer)?;
    let attempt = take_attempt(app, headers, |_| TokenHash::of(&challenge)).await?;
    if attempt.provider.kind != PASSKEY || attempt.payload.is_empty() == is_new {
        return Err(SignInFailure::Expired);
    }
    Ok((attempt, challenge))
}

async fn by_passkey(
    app: &App,
    headers: &HeaderMap,
    answer: Assertion,
) -> Result<(SignInAttempt, Proof), SignInFailure> {
    let site = app.passkeys.as_ref().ok_or(SignInFailure::Unavailable)?;
    let (attempt, challenge) = passkey_attempt(app, headers, &answer.client_data, false).await?;
    let (provider, subject) = (attempt.provider.clone(), answer.credential_id.clone());
    let stored = app
        .db(move |store| store.credential(&provider, &subject))
        .await
        .map_err(internal)?
        .ok_or(SignInFailure::UnknownPasskey)?;
    let credential = passkey::verify(&answer, site, &challenge, &stored)
        .map_err(|_| SignInFailure::InvalidAnswer)?;
    let identity = Identity {
        credential,
        ..passkey_identity(&attempt, answer.credential_id)
    };
    let proof = Proof {
        checked_with: Some(stored),
        ..Proof::of(identity)
    };
    Ok((attempt, proof))
}

async fn by_new_passkey(
    app: &App,
    headers: &HeaderMap,
    answer: Registration,
) -> Result<(SignInAttempt, Proof), SignInFailure> {
    let site = app.passkeys.as_ref().ok_or(SignInFailure::Unavailable)?;
    let (attempt, challenge) = passkey_attempt(app, headers, &answer.client_data, true).await?;
    let (id, credential) = passkey::register(&answer, site, &challenge, &attempt.payload)
        .map_err(|_| SignInFailure::InvalidAnswer)?;
    let identity = Identity {
        credential,
        ..passkey_identity(&attempt, id)
    };
    let proof = Proof {
        is_new: true,
        ..Proof::of(identity)
    };
    Ok((attempt, proof))
}

fn passkey_identity(attempt: &SignInAttempt, subject: String) -> Identity {
    Identity {
        provider: attempt.provider.clone(),
        subject,
        label: String::new(),
        verified_email: None,
        credential: String::new(),
    }
}

/// Where a provider sends the browser back to. The answer is a page either way, since a person is
/// looking at it.
async fn callback(
    State(app): State<AppState>,
    headers: HeaderMap,
    Path(provider_id): Path<String>,
    query: Result<Query<OAuthAnswer>, ApiError>,
) -> Response {
    let answer = query.map(|Query(answer)| answer).unwrap_or_default();
    let state = TokenHash::of(&answer.state);
    let attempt = take_attempt(&app, &headers, |_| state).await;
    let completed = async {
        let attempt = attempt?;
        if attempt.provider.kind != EXTERNAL || attempt.provider.id != provider_id {
            return Err(SignInFailure::Expired);
        }
        let code = answer.code()?;
        let provider = app.config.sign_in_provider(&provider_id);
        let provider = provider.ok_or(SignInFailure::Unavailable)?;
        let back = sign_in_redirect_uri(&app.config.public_url, &provider_id);
        let secret = app.secrets.client_secret(&provider_id);
        let origins = &app.origins;
        let identity = origins
            .identity(&provider, secret, &back, &code, &attempt.payload)
            .await?;
        complete(&app, &headers, &attempt, Proof::of(identity)).await
    };
    arrive(completed.await, &provider_id)
}

/// Finishes a sign-in with an Origin Galaxy, which answers at the address that it links characters
/// at. `None` if this browser is not waiting for that.
pub(super) async fn finish_with_galaxy(
    app: &App,
    headers: &HeaderMap,
    galaxy_id: &str,
    answer: &OAuthAnswer,
) -> Option<Response> {
    Cookie::SignIn.get(headers, app.config.is_https())?;
    let state = TokenHash::of(&answer.state);
    let attempt = take_attempt(app, headers, |_| state).await;
    let completed = async {
        let attempt = attempt?;
        if attempt.provider.kind != ORIGIN || attempt.provider.id != galaxy_id {
            return Err(SignInFailure::Expired);
        }
        let code = answer.code()?;
        let galaxy = app.config.galaxy(galaxy_id);
        let galaxy = galaxy.ok_or(SignInFailure::Unavailable)?;
        let oauth = galaxy.login().filter(|oauth| oauth.sign_in);
        let oauth = oauth.ok_or(SignInFailure::Unavailable)?;
        let back = redirect_uri(&app.config.public_url, galaxy_id);
        let asked_at = app.clock.now();
        let asked = Asked {
            started: attempt.started,
            proof: app
                .db(|store| store.next_number())
                .await
                .map_err(internal)?,
        };
        let origins = &app.origins;
        let answer = origins
            .consented_characters(oauth, &back, &code, &attempt.payload)
            .await?;
        let identity = Identity {
            provider: attempt.provider.clone(),
            subject: answer.subject.clone(),
            // The galaxy shows no name of the game account, and nobody should.
            label: String::new(),
            verified_email: None,
            credential: String::new(),
        };
        let proof = Proof {
            answer: Some(GalaxyAnswer {
                characters: answer,
                asked,
                asked_at,
            }),
            ..Proof::of(identity)
        };
        complete(app, headers, &attempt, proof).await
    };
    Some(arrive(completed.await, galaxy_id))
}

fn arrive(completed: Result<Completed, SignInFailure>, provider_id: &str) -> Response {
    match completed {
        Ok(completed) => {
            let page = match completed.outcome {
                Outcome::SignedIn => "/passport",
                Outcome::ChooseHandle => "/passport?sign_in=new",
                Outcome::Attached => "/passport?sign_in=attached",
            };
            completed.with(Redirect::to(page))
        }
        Err(failure) => {
            tracing::info!(
                provider = provider_id,
                failure = failure.code(),
                "not signed in"
            );
            Redirect::to(&format!("/passport?sign_in={}", failure.code())).into_response()
        }
    }
}

// --------------------------------------------------------------------- Held

/// Somebody who has yet to choose a handle, as the page greets them.
#[derive(Serialize)]
struct Held {
    held_id: String,
    kind: String,
    provider: String,
    label: String,
    /// Names of the characters that come along.
    characters: Vec<String>,
    /// Empty if nothing fits.
    suggested_handle: String,
}

async fn held(
    State(app): State<AppState>,
    headers: HeaderMap,
) -> Result<axum::Json<Held>, ApiError> {
    let browser = Cookie::SignIn.get(&headers, app.config.is_https());
    let browser = TokenHash::of(browser.ok_or_else(ApiError::not_found)?);
    let now = app.clock.now();
    let held = app
        .db(move |store| store.held_sign_up(&browser, now))
        .await?
        .ok_or_else(ApiError::not_found)?;
    let answer: Option<ConsentedCharacters> = held
        .characters
        .as_deref()
        .and_then(|answer| serde_json::from_str(answer).ok());
    let characters: Vec<String> = answer
        .into_iter()
        .flat_map(|answer| answer.characters)
        .map(|character| character.shell.display_name)
        .collect();
    let identity = held.identity;
    // An address says more about somebody than they may want in public.
    let is_address = identity.label.contains('@');
    let name = characters
        .first()
        .or(Some(&identity.label).filter(|_| !is_address));
    let suggested_handle = name.map(|name| to_handle(name)).unwrap_or_default();
    Ok(axum::Json(Held {
        held_id: held.held_id,
        provider: provider_name(&app, &identity.provider),
        kind: identity.provider.kind,
        label: identity.label,
        characters,
        suggested_handle,
    }))
}

/// The handle closest to a name, or nothing.
fn to_handle(name: &str) -> String {
    let words = name.to_lowercase();
    let words = words.split(|c: char| !c.is_ascii_alphanumeric());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    let mut handle = words.join("-");
    handle.truncate(24);
    let handle = handle.trim_end_matches('-').to_owned();
    if is_handle(&handle) {
        handle
    } else {
        String::new()
    }
}

/// What the provider is called, also if it is not offered any more.
fn provider_name(app: &App, provider: &ProviderRef) -> String {
    let known = match provider.kind.as_str() {
        EXTERNAL => app.config.sign_in_provider(&provider.id).map(|p| p.name),
        ORIGIN => app.config.galaxy(&provider.id).map(|g| g.name.clone()),
        PASSKEY => Some("Passkey".to_owned()),
        EMAIL => Some("Email".to_owned()),
        _ => None,
    };
    known.unwrap_or_else(|| provider.id.clone())
}

// ------------------------------------------------------------- Own methods

/// One of the owner's methods.
#[derive(Serialize)]
struct OwnMethod {
    identity_id: String,
    kind: String,
    provider_id: String,
    provider: String,
    label: String,
    created_at_unix: u64,
    last_used_at_unix: u64,
    /// Whether it lets the player in now.
    works: bool,
    /// Whether another one would remain that does.
    removable: bool,
}

/// The owner's methods for their page and their export.
fn describe(app: &App, identities: Vec<OwnIdentity>) -> Vec<OwnMethod> {
    let usable = usable(app);
    let works: Vec<bool> = identities
        .iter()
        .map(|own| usable.contains(&own.provider))
        .collect();
    let working = works.iter().filter(|works| **works).count();
    let identities = identities.into_iter().zip(works);
    identities
        .map(|(own, works)| OwnMethod {
            identity_id: own.identity_id,
            provider: provider_name(app, &own.provider),
            kind: own.provider.kind,
            provider_id: own.provider.id,
            label: own.label,
            created_at_unix: own.created_at,
            last_used_at_unix: own.last_used_at,
            works,
            removable: working > usize::from(works),
        })
        .collect()
}

pub(super) fn exported(app: &App, identities: Vec<OwnIdentity>) -> serde_json::Value {
    json!(describe(app, identities))
}

async fn own_methods(
    State(app): State<AppState>,
    player: Player,
) -> Result<axum::Json<Vec<OwnMethod>>, ApiError> {
    let identities = app
        .db(move |store| store.own_identities(&player.account_id))
        .await?;
    Ok(axum::Json(describe(&app, identities)))
}

async fn detach(
    State(app): State<AppState>,
    player: Player,
    Path(identity_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let usable = usable(&app);
    let now = app.clock.now();
    let detached = app
        .db(move |store| store.detach_identity(&player.session, &identity_id, &usable, now))
        .await?;
    match detached {
        DetachOutcome::Detached => Ok(StatusCode::NO_CONTENT),
        DetachOutcome::SignedOut => Err(not_signed_in()),
        DetachOutcome::Unknown => Err(ApiError::not_found()),
        DetachOutcome::LastOne => Err(ApiError::conflict(
            "last_sign_in_method",
            "Nothing else would let you in. Add another way to sign in first.",
        )),
    }
}
