//! The Platform's half of the authorization code grant with PKCE: with an Origin Galaxy, to learn
//! which characters are the player's, and with a provider such as Discord, to learn who they are. The
//! player signs in over there, and none of their credentials comes here.

use std::collections::BTreeSet;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::{header, redirect, RequestBuilder, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;
use sg_platform_api::{ConsentedCharacter, ConsentedCharacters};
use sha2::{Digest, Sha256};

use crate::config::{ExternalProvider, GalaxyConfig, OAuthConfig};
use crate::history::{self, MAX_RECORDS};
use crate::mail::EmailAddress;
use crate::store::{Asked, Identity, NewLink, NewShell, ProviderRef};
use crate::text::to_line;

const SCOPE: &str = "shells:read";
/// The kind of every provider in `[[sign_in]]`.
pub const EXTERNAL: &str = "external";
/// How long a player has to answer at the galaxy.
pub const ATTEMPT_SECS: u64 = 10 * 60;
/// How long one request to a galaxy may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ANSWER_BYTES: usize = 1024 * 1024;
/// Most characters that one game account can link.
pub const MAX_CHARACTERS: usize = 64;
const MAX_ID_BYTES: usize = 256;
const MAX_NAME_CHARS: usize = 64;

/// Why a link was not made. Nothing is linked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkFailure {
    NotSignedIn,
    /// The `state` is unknown, was used before or came too late.
    Expired,
    /// Another session started this link.
    OtherSession,
    Denied,
    /// The galaxy ended the grant for a reason that is not the player's.
    GalaxyRefused,
    /// The galaxy is closed or cannot be linked.
    GalaxyClosed,
    /// The galaxy did not answer in time, or not with an answer.
    GalaxyUnavailable,
    /// The answer breaks the contract, such as with a character of another galaxy.
    InvalidAnswer,
    /// The player ticked more than [`MAX_CHARACTERS`]. Leaving some out would look like the player
    /// had, and remove them here.
    TooManyCharacters,
    /// The player unlinked the galaxy or finished a later link while the galaxy was answering.
    Superseded,
    Internal,
}

impl LinkFailure {
    /// As in `/passport?link=<code>`.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotSignedIn => "not_signed_in",
            Self::Expired => "expired",
            Self::OtherSession => "other_session",
            Self::Denied => "denied",
            Self::GalaxyRefused => "galaxy_refused",
            Self::GalaxyClosed => "galaxy_closed",
            Self::GalaxyUnavailable => "galaxy_unavailable",
            Self::InvalidAnswer => "invalid_answer",
            Self::TooManyCharacters => "too_many_characters",
            Self::Superseded => "superseded",
            Self::Internal => "internal",
        }
    }
}

/// Where a galaxy sends the browser back to. It names the galaxy, so that a code from one is never
/// sent to another.
pub fn redirect_uri(public_url: &str, galaxy_id: &str) -> String {
    format!("{public_url}/link/{galaxy_id}/callback")
}

/// Where another provider sends the browser back to. It names the provider for the same reason.
pub fn sign_in_redirect_uri(public_url: &str, provider_id: &str) -> String {
    format!("{public_url}/sign-in/{provider_id}/callback")
}

/// The address at which the galaxy asks its player. It tells the galaxy nothing about them.
pub fn authorize_url(
    oauth: &OAuthConfig,
    redirect_uri: &str,
    state: &str,
    verifier: &str,
) -> Result<String, LinkFailure> {
    let (endpoint, client_id) = (&oauth.authorization_endpoint, &oauth.client_id);
    ask_at(endpoint, client_id, SCOPE, redirect_uri, state, verifier)
}

/// The same for another provider.
pub fn sign_in_url(
    provider: &ExternalProvider,
    redirect_uri: &str,
    state: &str,
    verifier: &str,
) -> Result<String, LinkFailure> {
    let (endpoint, client_id) = (&provider.authorization_endpoint, &provider.client_id);
    let scope = &provider.scope;
    ask_at(endpoint, client_id, scope, redirect_uri, state, verifier)
}

fn ask_at(
    endpoint: &str,
    client_id: &str,
    scope: &str,
    redirect_uri: &str,
    state: &str,
    verifier: &str,
) -> Result<String, LinkFailure> {
    let mut url = Url::parse(endpoint).map_err(|_| LinkFailure::GalaxyClosed)?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", scope)
        .append_pair("state", state)
        .append_pair(
            "code_challenge",
            &URL_SAFE_NO_PAD.encode(Sha256::digest(verifier)),
        )
        .append_pair("code_challenge_method", "S256");
    Ok(url.into())
}

/// Talks to the token endpoints of galaxies and other providers, and to where each says whose token
/// it is.
/// It follows no redirects and uses no proxy, so codes and tokens reach only the address the operator
/// admitted.
#[derive(Clone)]
pub struct OriginClient {
    http: reqwest::Client,
}

/// Has no `Debug`, and no field for a refresh token, which is ignored.
#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    token_type: String,
}

impl OriginClient {
    /// # Panics
    ///
    /// Panics if the TLS library cannot start, without which nothing can be linked.
    pub fn new(timeout: Duration) -> Self {
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .timeout(timeout)
            .user_agent(concat!("SharedGalaxies/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("the TLS library starts");
        Self { http }
    }

    /// Swaps a code for the characters the player ticked. The access token ends here.
    pub async fn consented_characters(
        &self,
        oauth: &OAuthConfig,
        redirect_uri: &str,
        code: &str,
        verifier: &str,
    ) -> Result<ConsentedCharacters, LinkFailure> {
        let grant = [
            ("grant_type", "authorization_code"),
            ("client_id", &oauth.client_id),
            ("redirect_uri", redirect_uri),
            ("code", code),
            ("code_verifier", verifier),
        ];
        let characters = self.http.get(&oauth.characters_endpoint);
        let swap = self.http.post(&oauth.token_endpoint).form(&grant);
        self.redeem(swap, characters).await
    }

    /// Swaps a code for who the player is at a provider. The access token ends here.
    pub async fn identity(
        &self,
        provider: &ExternalProvider,
        client_secret: Option<&str>,
        redirect_uri: &str,
        code: &str,
        verifier: &str,
    ) -> Result<Identity, LinkFailure> {
        let mut grant = vec![
            ("grant_type", "authorization_code"),
            ("client_id", &provider.client_id),
            ("redirect_uri", redirect_uri),
            ("code", code),
            ("code_verifier", verifier),
        ];
        grant.extend(client_secret.map(|secret| ("client_secret", secret)));
        let mut swap = self.http.post(&provider.token_endpoint).form(&grant);
        let mut person = self.http.get(&provider.identity_endpoint);
        // Discord may block whoever does not say this in its own format.
        if provider.id == "discord" {
            let site = Url::parse(redirect_uri).map_err(|_| LinkFailure::Internal)?;
            let site = site.origin().ascii_serialization();
            let agent = format!("DiscordBot ({site}, {})", env!("CARGO_PKG_VERSION"));
            swap = swap.header(header::USER_AGENT, &agent);
            person = person.header(header::USER_AGENT, &agent);
        }
        let person: Value = self.redeem(swap, person).await?;
        read_identity(provider, &person).ok_or(LinkFailure::InvalidAnswer)
    }

    /// Swaps a code for a token and uses it for one request.
    async fn redeem<T: DeserializeOwned>(
        &self,
        swap: RequestBuilder,
        request: RequestBuilder,
    ) -> Result<T, LinkFailure> {
        let token: TokenAnswer = ask(swap).await?;
        if !token.token_type.eq_ignore_ascii_case("bearer") {
            return Err(LinkFailure::InvalidAnswer);
        }
        ask(request.bearer_auth(&token.access_token)).await
    }
}

/// Finds the person in what a provider says about them. Only the ID has to be there.
fn read_identity(provider: &ExternalProvider, person: &Value) -> Option<Identity> {
    let subject = match person.get(&provider.subject_field)? {
        Value::String(id) => id.clone(),
        Value::Number(id) if id.is_u64() => id.to_string(),
        _ => return None,
    };
    let text = |field: &str| person.get(field).and_then(Value::as_str);
    let is_verified = person.get(&provider.email_verified_field) == Some(&Value::Bool(true));
    let verified_email = text(&provider.email_field)
        .filter(|_| is_verified)
        .and_then(EmailAddress::parse);
    let label = text(&provider.label_field).unwrap_or_default();
    (1..=MAX_ID_BYTES)
        .contains(&subject.len())
        .then(|| Identity {
            provider: ProviderRef {
                kind: EXTERNAL.to_owned(),
                id: provider.id.clone(),
            },
            subject,
            label: to_line(label, MAX_NAME_CHARS),
            verified_email: verified_email.map(|address| address.as_str().to_owned()),
            credential: String::new(),
        })
}

async fn ask<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, LinkFailure> {
    let unavailable = |_| LinkFailure::GalaxyUnavailable;
    let request = request.header(header::ACCEPT, "application/json");
    let mut response = request.send().await.map_err(unavailable)?;
    match response.status() {
        StatusCode::OK => {}
        status if status.is_client_error() => return Err(LinkFailure::GalaxyRefused),
        _ => return Err(LinkFailure::GalaxyUnavailable),
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(unavailable)? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(LinkFailure::InvalidAnswer);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| LinkFailure::InvalidAnswer)
}

/// Checks a galaxy's answer before any of it is stored. A character of another galaxy, or one
/// without an ID, spoils the whole answer. A record that does not verify is only left out.
/// The galaxy was asked at `proved_at`.
pub fn check_answer(
    galaxy: &GalaxyConfig,
    answer: ConsentedCharacters,
    asked: Asked,
    proved_at: u64,
) -> Result<NewLink, LinkFailure> {
    if !is_id(&answer.subject) {
        return Err(LinkFailure::InvalidAnswer);
    }
    let mut link = check_characters(galaxy, answer.characters, proved_at)?;
    link.subject = Some(answer.subject);
    link.asked = Some(asked);
    Ok(link)
}

fn is_id(id: &str) -> bool {
    (1..=MAX_ID_BYTES).contains(&id.len())
}

/// The same for characters that no game account comes with.
pub fn check_characters(
    galaxy: &GalaxyConfig,
    answer: Vec<ConsentedCharacter>,
    proved_at: u64,
) -> Result<NewLink, LinkFailure> {
    if answer.len() > MAX_CHARACTERS {
        return Err(LinkFailure::TooManyCharacters);
    }
    let keys = galaxy.current_history_keys();
    let mut seen = BTreeSet::new();
    let mut characters = Vec::new();
    let mut skipped = 0;
    for character in answer {
        let mut shell = character.shell;
        if shell.origin_galaxy_id != galaxy.galaxy_id
            || !is_id(&shell.canonical_character_id)
            || !seen.insert(shell.canonical_character_id.clone())
        {
            return Err(LinkFailure::InvalidAnswer);
        }
        shell.display_name = to_line(&shell.display_name, MAX_NAME_CHARS);
        shell.title = to_line(&shell.title, MAX_NAME_CHARS);
        let mut history = Vec::new();
        for signed in character.history.iter().take(MAX_RECORDS) {
            match history::accept(signed, &keys, &shell) {
                Some(attestation) => history.push(attestation),
                None => skipped += 1,
            }
        }
        characters.push(NewShell {
            shell,
            origin_guild_id: character.origin_guild_id.filter(|id| is_id(id)),
            history,
        });
    }
    if skipped > 0 {
        tracing::warn!(
            galaxy = galaxy.galaxy_id,
            skipped,
            "history records did not verify"
        );
    }
    Ok(NewLink {
        galaxy_id: galaxy.galaxy_id.clone(),
        subject: None,
        characters,
        proved_at,
        asked: None,
    })
}
