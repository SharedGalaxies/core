//! A mock Origin Galaxy: login, consent, token and character endpoints on loopback.
//!
//! It follows RFC 6749 (authorization code grant) and RFC 7636 (PKCE with `S256`), so it is also a
//! reference for what an Origin Galaxy implements:
//!
//! | Route | Does |
//! | --- | --- |
//! | `GET /oauth/authorize` | Shows who may sign in and which characters to share |
//! | `POST /oauth/authorize` | Takes the player's decision and sends the browser back |
//! | `POST /oauth/token` | Swaps a code for an access token, once |
//! | `GET /sg/v1/me/characters` | [`ConsentedCharacters`], and nothing the player did not tick |
//! | `GET /game/terminal` | Stands for the game: pick who you play and type a Link Code |
//! | `POST /game/terminal` | Sends the code and the character to the Platform with the adapter token |
//!
//! A galaxy needs only what the last two do to have its characters linked. [`provider`] has a mock of
//! a provider such as Discord.
//!
//! A real galaxy signs its player in where this one offers a choice of players. The password, if
//! there is one, stays there: nothing it sends to the Platform holds it.

pub mod provider;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::{to_bytes, Body};
use axum::extract::{Query, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{from_fn_with_state, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use rand::RngCore;
use serde_json::json;
use sg_platform_api::client::PlatformClient;
use sg_platform_api::signed::seal;
use sg_platform_api::{
    ClientError, ConsentedCharacter, ConsentedCharacters, HistoryAttestation, LinkClaim,
    LinkClaimed,
};
use sg_proto::CharacterShell;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub const AUTHORIZE_PATH: &str = "/oauth/authorize";
pub const TOKEN_PATH: &str = "/oauth/token";
pub const CHARACTERS_PATH: &str = "/sg/v1/me/characters";
pub const TERMINAL_PATH: &str = "/game/terminal";
pub const SCOPE: &str = "shells:read";

const TOKEN_LIFETIME: Duration = Duration::from_secs(60);
const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Maximum number of recent requests retained in memory by [`MockOrigin`].
pub const MAX_RECORDED_REQUESTS: usize = 256;
const REDACTED: &str = "[redacted]";

/// One galaxy with its players. Change it while it runs with [`MockOrigin::update`].
#[derive(Clone)]
pub struct MockGalaxy {
    pub galaxy_id: String,
    pub name: String,
    /// The one client this galaxy knows, which is the Platform.
    pub client_id: String,
    /// Where a browser may be sent back to, compared character by character.
    pub redirect_uris: Vec<String>,
    /// Signs what the galaxy vouches for.
    pub history_key: SigningKey,
    pub players: Vec<MockPlayer>,
    pub code_lifetime: Duration,
    /// How its Origin Adapter reaches the Platform. Without it, no Link Code can be entered.
    pub platform: Option<PlatformClient>,
}

#[derive(Clone)]
pub struct MockPlayer {
    /// The account name, which never leaves the galaxy.
    pub name: String,
    /// What the Platform gets instead.
    pub subject: String,
    pub characters: Vec<ConsentedCharacter>,
}

impl fmt::Debug for MockPlayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockPlayer")
            .field("name", &"..")
            .field("subject", &"..")
            .field("character_count", &self.characters.len())
            .finish()
    }
}

impl fmt::Debug for MockGalaxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockGalaxy")
            .field("galaxy_id", &self.galaxy_id)
            .field("name", &self.name)
            .field("client_id", &self.client_id)
            .field("redirect_uris", &self.redirect_uris)
            .field("history_key", &"..")
            .field("player_count", &self.players.len())
            .field("code_lifetime", &self.code_lifetime)
            .finish()
    }
}

impl MockGalaxy {
    pub fn new(galaxy_id: &str, name: &str, history_key: SigningKey) -> Self {
        Self {
            galaxy_id: galaxy_id.to_owned(),
            name: name.to_owned(),
            client_id: "shared-galaxies".to_owned(),
            redirect_uris: Vec::new(),
            history_key,
            players: Vec::new(),
            code_lifetime: Duration::from_secs(60),
            platform: None,
        }
    }

    pub fn with_player(mut self, name: &str, characters: Vec<ConsentedCharacter>) -> Self {
        self.players.push(MockPlayer {
            name: name.to_owned(),
            subject: random(),
            characters,
        });
        self
    }

    pub fn character(&self, character_id: &str, name: &str, title: &str) -> ConsentedCharacter {
        ConsentedCharacter {
            shell: CharacterShell {
                canonical_character_id: character_id.to_owned(),
                origin_galaxy_id: self.galaxy_id.clone(),
                display_name: name.to_owned(),
                species_template: "object/creature/player/human_female.iff".to_owned(),
                scale: 1.0,
                title: title.to_owned(),
                ..Default::default()
            },
            origin_guild_id: None,
            history: Vec::new(),
        }
    }

    /// Signs one thing about a character. `when` is a year, a month or a day.
    pub fn attest(
        &self,
        character: &ConsentedCharacter,
        record_id: &str,
        title: &str,
        when: &str,
    ) -> String {
        seal(
            &self.history_key,
            &HistoryAttestation {
                record_id: record_id.to_owned(),
                revision: 1,
                origin_galaxy_id: self.galaxy_id.clone(),
                canonical_character_id: character.shell.canonical_character_id.clone(),
                character_name: character.shell.display_name.clone(),
                title: title.to_owned(),
                when: when.to_owned(),
                issued_at_unix: 1_750_000_000,
            },
        )
    }
}

/// How a galaxy can fail its player and the Platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Accepts the request and never answers.
    Stall(Endpoint),
    /// Sends the caller elsewhere, credentials and all.
    Redirect(Endpoint),
    /// Sends the browser back with a code that was used before.
    RepeatCode,
    /// Answers with more characters than anyone has.
    Flood,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Endpoint {
    Token,
    Characters,
}

/// A request as the galaxy saw it, with sensitive headers, query values and bodies redacted.
/// Its [`fmt::Debug`] omits headers, query parameters and bodies so secrets never appear in logs.
#[derive(Clone)]
pub struct RecordedRequest {
    pub method: Method,
    /// Path and redacted query.
    pub uri: String,
    pub headers: HeaderMap,
    pub body: String,
}

impl fmt::Debug for RecordedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.uri.split('?').next().unwrap_or(&self.uri);
        f.debug_struct("RecordedRequest")
            .field("method", &self.method)
            .field("path", &path)
            .field("header_count", &self.headers.len())
            .field("body_bytes", &self.body.len())
            .finish()
    }
}

/// Non-secret summary of a verified PKCE token exchange.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedPkceExchange {
    /// The `S256` `code_challenge` that the presented `code_verifier` matched.
    pub code_challenge: String,
    /// Length in bytes of the verified `code_verifier` (always in `43..=128`).
    pub verifier_len: usize,
    /// SHA-256 digest of the issued bearer access token.
    pub access_token_sha256: [u8; 32],
}

/// Non-secret summary of a verified `Authorization: Bearer` request to `/sg/v1/me/characters`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedBearerAuth {
    /// SHA-256 digest of the verified bearer access token.
    pub access_token_sha256: [u8; 32],
}

/// A running mock galaxy. It stops when dropped.
pub struct MockOrigin {
    addr: SocketAddr,
    shared: Arc<Shared>,
    stop: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl MockOrigin {
    /// Serves `galaxy` on a free loopback port.
    pub async fn start(galaxy: MockGalaxy) -> io::Result<Self> {
        Self::start_on((Ipv4Addr::LOCALHOST, 0).into(), galaxy).await
    }

    /// Refuses every address beyond loopback, because anyone there could sign in as any player.
    pub async fn start_on(addr: SocketAddr, galaxy: MockGalaxy) -> io::Result<Self> {
        if !addr.ip().is_loopback() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "a mock Origin Galaxy serves loopback only",
            ));
        }
        let listener = TcpListener::bind(addr).await?;
        let addr = listener.local_addr()?;
        let (stop, stopped) = watch::channel(false);
        let shared = Arc::new(Shared {
            state: Mutex::new(Inner {
                galaxy,
                fault: None,
                consents: BTreeMap::new(),
                codes: BTreeMap::new(),
                last_used_code: String::new(),
                tokens: BTreeMap::new(),
                requests: VecDeque::new(),
                pkce_exchanges: VecDeque::new(),
                bearer_auths: VecDeque::new(),
                all_verifiers_unreserved: true,
            }),
            stopped: stopped.clone(),
        });
        let router = Router::new()
            .route(AUTHORIZE_PATH, get(authorize).post(decide))
            .route(TOKEN_PATH, post(token))
            .route(CHARACTERS_PATH, get(characters))
            .route(TERMINAL_PATH, get(terminal).post(enter_code))
            .layer(from_fn_with_state(shared.clone(), record))
            .with_state(shared.clone());
        let server = tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(wait_until_stopped(stopped))
                .await;
            debug_assert!(served.is_ok());
        });
        Ok(Self {
            addr,
            shared,
            stop,
            server,
        })
    }

    /// Closes the galaxy for good, as if its operator had pulled the plug.
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.server.await;
    }

    pub fn endpoint(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    pub fn update(&self, change: impl FnOnce(&mut MockGalaxy)) {
        change(&mut self.shared.lock().galaxy);
    }

    /// Does what the game does when somebody who plays this character enters a Link Code.
    pub async fn enter_code(
        &self,
        character_id: &str,
        code: &str,
    ) -> Result<LinkClaimed, ClientError> {
        claim(&self.shared, character_id, code).await
    }

    pub fn set_fault(&self, fault: Option<Fault>) {
        self.shared.lock().fault = fault;
    }

    /// The most recent requests the galaxy was asked (redacted and bounded to
    /// [`MAX_RECORDED_REQUESTS`]).
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.shared.lock().requests.iter().cloned().collect()
    }

    /// Non-secret summaries of the most recent verified PKCE token exchanges (bounded to
    /// [`MAX_RECORDED_REQUESTS`]).
    pub fn verified_pkce_exchanges(&self) -> Vec<VerifiedPkceExchange> {
        self.shared.lock().pkce_exchanges.iter().cloned().collect()
    }

    /// Non-secret summaries of the most recent verified bearer requests to
    /// `/sg/v1/me/characters` (bounded to [`MAX_RECORDED_REQUESTS`]).
    pub fn verified_bearer_auths(&self) -> Vec<VerifiedBearerAuth> {
        self.shared.lock().bearer_auths.iter().cloned().collect()
    }

    /// Checks whether `text` contains any verified PKCE `code_verifier` or issued bearer
    /// `access_token` without retaining or returning raw secrets.
    pub fn find_verified_secret(&self, text: &str) -> Option<&'static str> {
        let state = self.shared.lock();
        if state.pkce_exchanges.is_empty() {
            return None;
        }
        let mut verifier_lengths = BTreeSet::new();
        let mut challenges = BTreeSet::new();
        let mut token_digests = BTreeSet::new();
        for exchange in &state.pkce_exchanges {
            verifier_lengths.insert(exchange.verifier_len);
            challenges.insert(exchange.code_challenge.as_str());
            token_digests.insert(exchange.access_token_sha256);
        }
        let bytes = text.as_bytes();
        // Access tokens are 32 random bytes encoded with URL_SAFE_NO_PAD (43 ASCII bytes).
        const TOKEN_LEN: usize = 43;
        for run in bytes.split(|&b| !is_base64url(b)) {
            if run.len() < TOKEN_LEN {
                continue;
            }
            for window in run.windows(TOKEN_LEN) {
                let digest: [u8; 32] = Sha256::digest(window).into();
                if token_digests.contains(&digest) {
                    return Some("access_token");
                }
            }
        }
        let verifier_runs: Vec<&[u8]> = if state.all_verifiers_unreserved {
            bytes.split(|&b| !is_rfc7636_unreserved(b)).collect()
        } else {
            vec![bytes]
        };
        for &len in &verifier_lengths {
            for &run in &verifier_runs {
                if run.len() < len {
                    continue;
                }
                for window in run.windows(len) {
                    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(window));
                    if challenges.contains(challenge.as_str()) {
                        return Some("code_verifier");
                    }
                }
            }
        }
        None
    }
}

struct Shared {
    state: Mutex<Inner>,
    stopped: watch::Receiver<bool>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct Inner {
    galaxy: MockGalaxy,
    fault: Option<Fault>,
    /// Consent pages that have been shown and not answered.
    consents: BTreeMap<String, Consent>,
    codes: BTreeMap<String, Code>,
    last_used_code: String,
    tokens: BTreeMap<String, Token>,
    requests: VecDeque<RecordedRequest>,
    pkce_exchanges: VecDeque<VerifiedPkceExchange>,
    bearer_auths: VecDeque<VerifiedBearerAuth>,
    all_verifiers_unreserved: bool,
}

fn push_bounded<T>(queue: &mut VecDeque<T>, value: T) {
    if queue.len() >= MAX_RECORDED_REQUESTS {
        queue.pop_front();
    }
    queue.push_back(value);
}

fn is_base64url(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

fn is_rfc7636_unreserved(byte: u8) -> bool {
    is_base64url(byte) || matches!(byte, b'.' | b'~')
}

/// An authorization request that was found valid. The page refers to it by a random ID, so the
/// form can neither change it nor be sent by another site.
struct Consent {
    redirect_uri: String,
    state: String,
    challenge: String,
}

struct Code {
    grant: Grant,
    redirect_uri: String,
    challenge: String,
    expires: Instant,
    /// The token it was swapped for.
    spent_on: Option<String>,
}

#[derive(Clone)]
struct Grant {
    player: String,
    character_ids: BTreeSet<String>,
}

struct Token {
    grant: Grant,
    expires: Instant,
}

/// 256 random bits.
fn random() -> String {
    let mut bytes = [0; 32];
    OsRng.fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

async fn wait_until_stopped(mut stopped: watch::Receiver<bool>) {
    // An error means that the MockOrigin was dropped.
    let _ = stopped.wait_for(|stopped| *stopped).await;
}

async fn record(State(shared): State<Arc<Shared>>, request: Request, next: Next) -> Response {
    let (parts, body) = request.into_parts();
    let Ok(body) = to_bytes(body, MAX_REQUEST_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let recorded = RecordedRequest {
        method: parts.method.clone(),
        uri: redact_uri(&parts.uri.to_string()),
        headers: redact_headers(&parts.headers),
        body: redact_body(&parts.headers, &body),
    };
    {
        let mut state = shared.lock();
        push_bounded(&mut state.requests, recorded);
    }
    let mut response = next.run(Request::from_parts(parts, Body::from(body))).await;
    let no_store = header::HeaderValue::from_static("no-store");
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, no_store);
    response
}

fn is_sensitive_header(name: &HeaderName) -> bool {
    let lower = name.as_str();
    matches!(
        lower,
        "cookie" | "set-cookie" | "authorization" | "proxy-authorization" | "referer"
    ) || lower.contains("cookie")
        || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("auth")
        || lower.contains("api-key")
}

fn redact_headers(headers: &HeaderMap) -> HeaderMap {
    let mut redacted = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let safe_value = if name == header::AUTHORIZATION || name == header::PROXY_AUTHORIZATION {
            let is_bearer = value
                .to_str()
                .ok()
                .is_some_and(|v| v.len() >= 7 && v[..7].eq_ignore_ascii_case("bearer "));
            if is_bearer {
                HeaderValue::from_static("Bearer [redacted]")
            } else {
                HeaderValue::from_static(REDACTED)
            }
        } else if is_sensitive_header(name) {
            HeaderValue::from_static(REDACTED)
        } else {
            value.clone()
        };
        redacted.append(name.clone(), safe_value);
    }
    redacted
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                decoded.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                    decoded.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
                decoded.push(b'%');
                i += 1;
            }
            byte => {
                decoded.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn is_sensitive_param(name: &str) -> bool {
    let lower = percent_decode(name).to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "code"
            | "state"
            | "code_verifier"
            | "code_challenge"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "token"
            | "client_secret"
            | "secret"
            | "password"
            | "session"
            | "key"
            | "request"
            | "player"
            | "character"
            | "character_id"
            | "canonical_character_id"
            | "cookie"
            | "authorization"
            | "link_code"
    ) || lower.contains("secret")
        || lower.contains("token")
        || lower.contains("password")
        || lower.contains("cookie")
        || lower.contains("verifier")
}

fn redact_pairs(encoded: &str) -> String {
    encoded
        .split('&')
        .map(|pair| match pair.split_once('=') {
            Some((name, _)) if is_sensitive_param(name) => format!("{name}={REDACTED}"),
            Some((name, value)) => format!("{name}={value}"),
            None => pair.to_owned(),
        })
        .collect::<Vec<_>>()
        .join("&")
}

fn redact_uri(uri: &str) -> String {
    match uri.split_once('?') {
        Some((path, query)) => format!("{path}?{}", redact_pairs(query)),
        None => uri.to_owned(),
    }
}

fn redact_body(headers: &HeaderMap, body: &[u8]) -> String {
    if body.is_empty() {
        return String::new();
    }
    let is_form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|ct| {
            ct.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if is_form {
        redact_pairs(&String::from_utf8_lossy(body))
    } else {
        REDACTED.to_owned()
    }
}

async fn fail_as_told(shared: &Shared, endpoint: Endpoint) -> Option<Response> {
    let fault = shared.lock().fault;
    match fault {
        Some(Fault::Stall(at)) if at == endpoint => {
            wait_until_stopped(shared.stopped.clone()).await;
            Some(StatusCode::SERVICE_UNAVAILABLE.into_response())
        }
        Some(Fault::Redirect(at)) if at == endpoint => {
            Some(Redirect::temporary("/elsewhere").into_response())
        }
        _ => None,
    }
}

// ----------------------------------------------------- Authorization endpoint

type Params = BTreeMap<String, String>;

fn param<'a>(params: &'a Params, name: &str) -> &'a str {
    params.get(name).map_or("", String::as_str)
}

async fn authorize(State(shared): State<Arc<Shared>>, Query(params): Query<Params>) -> Response {
    let mut state = shared.lock();
    let redirect_uri = param(&params, "redirect_uri");
    // Until both are known to belong together, the browser must not be sent anywhere.
    if param(&params, "client_id") != state.galaxy.client_id
        || !state
            .galaxy
            .redirect_uris
            .iter()
            .any(|uri| uri == redirect_uri)
    {
        return page(
            StatusCode::BAD_REQUEST,
            "Unknown client",
            "<p>This link does not come from a service this galaxy knows.</p>",
        );
    }
    let challenge = param(&params, "code_challenge");
    let error = if param(&params, "response_type") != "code" {
        Some("unsupported_response_type")
    } else if param(&params, "scope") != SCOPE {
        Some("invalid_scope")
    } else if param(&params, "code_challenge_method") != "S256" || challenge.len() != 43 {
        Some("invalid_request")
    } else {
        None
    };
    if let Some(error) = error {
        return send_back(redirect_uri, param(&params, "state"), ("error", error));
    }
    let request = random();
    let form = consent_form(&state.galaxy, &request);
    state.consents.insert(
        request,
        Consent {
            redirect_uri: redirect_uri.to_owned(),
            state: param(&params, "state").to_owned(),
            challenge: challenge.to_owned(),
        },
    );
    let title = format!("Share characters from {}", escape(&state.galaxy.name));
    page(StatusCode::OK, &title, &form)
}

fn consent_form(galaxy: &MockGalaxy, request: &str) -> String {
    let mut form = format!(
        "<p>Shared Galaxies asks which of your characters it may show. You decide there who sees \
         them.</p><form method=\"post\"><input type=\"hidden\" name=\"request\" value=\"{request}\">"
    );
    for player in &galaxy.players {
        let name = escape(&player.name);
        form.push_str(&format!(
            "<fieldset><legend><label><input type=\"radio\" name=\"player\" value=\"{name}\" \
             required> Sign in as {name}</label></legend>"
        ));
        for character in &player.characters {
            form.push_str(&format!(
                "<p><label><input type=\"checkbox\" name=\"character\" value=\"{}\"> {}</label></p>",
                escape(&character.shell.canonical_character_id),
                escape(&character.shell.display_name),
            ));
        }
        form.push_str("</fieldset>");
    }
    form.push_str(
        "<p><button name=\"decision\" value=\"allow\">Allow</button> \
         <button name=\"decision\" value=\"deny\" formnovalidate>Deny</button></p></form>",
    );
    form
}

async fn decide(
    State(shared): State<Arc<Shared>>,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    let values = |name: &str| {
        let name = name.to_owned();
        fields
            .iter()
            .filter(move |(field, _)| *field == name)
            .map(|(_, value)| value.clone())
    };
    let value = |name: &str| values(name).next().unwrap_or_default();
    let mut state = shared.lock();
    let Some(consent) = state.consents.remove(&value("request")) else {
        return page(
            StatusCode::BAD_REQUEST,
            "This page is out of date",
            "<p>Start again from Shared Galaxies.</p>",
        );
    };
    let denied = ("error", "access_denied");
    if value("decision") != "allow" {
        return send_back(&consent.redirect_uri, &consent.state, denied);
    }
    let chosen = value("player");
    let Some(player) = state.galaxy.players.iter().find(|p| p.name == chosen) else {
        return send_back(&consent.redirect_uri, &consent.state, denied);
    };
    // Only what is both ticked and the player's own.
    let ticked: BTreeSet<String> = values("character").collect();
    let character_ids = player
        .characters
        .iter()
        .map(|character| character.shell.canonical_character_id.clone())
        .filter(|id| ticked.contains(id))
        .collect();
    let code = if state.fault == Some(Fault::RepeatCode) {
        state.last_used_code.clone()
    } else {
        let code = random();
        let expires = Instant::now() + state.galaxy.code_lifetime;
        state.codes.insert(
            code.clone(),
            Code {
                grant: Grant {
                    player: chosen,
                    character_ids,
                },
                redirect_uri: consent.redirect_uri.clone(),
                challenge: consent.challenge,
                expires,
                spent_on: None,
            },
        );
        code
    };
    send_back(&consent.redirect_uri, &consent.state, ("code", &code))
}

fn send_back(redirect_uri: &str, state: &str, (name, value): (&str, &str)) -> Response {
    let separator = if redirect_uri.contains('?') { '&' } else { '?' };
    let state = percent_encode(state);
    Redirect::to(&format!(
        "{redirect_uri}{separator}{name}={value}&state={state}"
    ))
    .into_response()
}

fn percent_encode(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(byte).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}

fn page(status: StatusCode, title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>{title}</title>\
         <meta name=\"viewport\" content=\"width=device-width\"><h1>{title}</h1>{body}</html>"
    );
    let framing = (header::CONTENT_SECURITY_POLICY, "frame-ancestors 'none'");
    (status, [framing], Html(html)).into_response()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

// ------------------------------------------------------------- Token endpoint

async fn token(State(shared): State<Arc<Shared>>, Form(params): Form<Params>) -> Response {
    if let Some(failure) = fail_as_told(&shared, Endpoint::Token).await {
        return failure;
    }
    let mut state = shared.lock();
    if param(&params, "client_id") != state.galaxy.client_id {
        return token_error("invalid_client");
    }
    if param(&params, "grant_type") != "authorization_code" {
        return token_error("unsupported_grant_type");
    }
    let code = param(&params, "code");
    let Some(known) = state.codes.get_mut(code) else {
        return token_error("invalid_grant");
    };
    let access_token = random();
    // A code that comes twice has leaked, so what the first one got is void too.
    if let Some(leaked) = known.spent_on.replace(access_token.clone()) {
        state.tokens.remove(&leaked);
        return token_error("invalid_grant");
    }
    let verifier = param(&params, "code_verifier");
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier));
    if Instant::now() >= known.expires
        || param(&params, "redirect_uri") != known.redirect_uri
        || !(43..=128).contains(&verifier.len())
        || challenge != known.challenge
    {
        return token_error("invalid_grant");
    }
    let grant = known.grant.clone();
    let access_token_sha256: [u8; 32] = Sha256::digest(&access_token).into();
    if !verifier.bytes().all(is_rfc7636_unreserved) {
        state.all_verifiers_unreserved = false;
    }
    push_bounded(
        &mut state.pkce_exchanges,
        VerifiedPkceExchange {
            code_challenge: challenge,
            verifier_len: verifier.len(),
            access_token_sha256,
        },
    );
    state.last_used_code = code.to_owned();
    state.tokens.insert(
        access_token.clone(),
        Token {
            grant,
            expires: Instant::now() + TOKEN_LIFETIME,
        },
    );
    Json(json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": TOKEN_LIFETIME.as_secs(),
        "scope": SCOPE,
    }))
    .into_response()
}

fn token_error(error: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response()
}

// -------------------------------------------------------- Characters endpoint

async fn characters(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Some(failure) = fail_as_told(&shared, Endpoint::Characters).await {
        return failure;
    }
    let mut state = shared.lock();
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    let granted = bearer
        .and_then(|token| state.tokens.get(token))
        .filter(|token| Instant::now() < token.expires)
        .and_then(|token| {
            let player = &token.grant.player;
            let player = state.galaxy.players.iter().find(|p| p.name == *player)?;
            Some((player, &token.grant.character_ids))
        });
    let Some((player, character_ids)) = granted else {
        let challenge = (header::WWW_AUTHENTICATE, "Bearer error=\"invalid_token\"");
        return (StatusCode::UNAUTHORIZED, [challenge]).into_response();
    };
    let mut answer = ConsentedCharacters {
        subject: player.subject.clone(),
        characters: player
            .characters
            .iter()
            .filter(|character| character_ids.contains(&character.shell.canonical_character_id))
            .cloned()
            .collect(),
    };
    if state.fault == Some(Fault::Flood) {
        for character in &mut answer.characters {
            character.shell.biography = "x".repeat(2 * 1024 * 1024);
        }
    }
    if let Some(token) = bearer {
        let access_token_sha256: [u8; 32] = Sha256::digest(token).into();
        push_bounded(
            &mut state.bearer_auths,
            VerifiedBearerAuth {
                access_token_sha256,
            },
        );
    }
    Json(answer).into_response()
}

// ------------------------------------------------------------------ The game

async fn terminal(State(shared): State<Arc<Shared>>) -> Response {
    let state = shared.lock();
    let mut form =
        "<p>This stands for a terminal in the game. Choose who you play and type the code \
                    from your Passport.</p><form method=\"post\"><p><label>You play \
                    <select name=\"character\">"
            .to_owned();
    for player in &state.galaxy.players {
        for character in &player.characters {
            form.push_str(&format!(
                "<option value=\"{}\">{} ({})</option>",
                escape(&character.shell.canonical_character_id),
                escape(&character.shell.display_name),
                escape(&player.name),
            ));
        }
    }
    form.push_str(
        "</select></label></p><p><label>Code <input name=\"link_code\" autocomplete=\"off\" \
         placeholder=\"SG-XXXX-XXXX\" required></label></p><p><button>Link</button></p></form>",
    );
    let title = format!("A terminal in {}", escape(&state.galaxy.name));
    page(StatusCode::OK, &title, &form)
}

async fn enter_code(State(shared): State<Arc<Shared>>, Form(params): Form<Params>) -> Response {
    let (character_id, code) = (param(&params, "character"), param(&params, "link_code"));
    let said = match claim(&shared, character_id, code).await {
        Ok(claimed) => claimed.message,
        Err(ClientError::Refused { error, .. }) => error.message,
        Err(_) => "Shared Galaxies does not answer. Try again later.".to_owned(),
    };
    let body = format!(
        "<p>{}</p><p><a href=\"{TERMINAL_PATH}\">Back</a></p>",
        escape(&said)
    );
    page(StatusCode::OK, "The terminal says", &body)
}

/// Nobody but the galaxy knows who plays which character, so it says that and passes the code on.
async fn claim(
    shared: &Shared,
    character_id: &str,
    code: &str,
) -> Result<LinkClaimed, ClientError> {
    let (platform, character) = {
        let state = shared.lock();
        let players = state.galaxy.players.iter();
        let character = players
            .flat_map(|player| &player.characters)
            .find(|character| character.shell.canonical_character_id == character_id)
            .cloned();
        (state.galaxy.platform.clone(), character)
    };
    let (platform, character) = platform.zip(character).ok_or(ClientError::Unreachable)?;
    let shell = character.shell;
    platform
        .claim_link(&LinkClaim {
            code: code.to_owned(),
            canonical_character_id: shell.canonical_character_id.clone(),
            display_name: shell.display_name.clone(),
            species_template: shell.species_template.clone(),
            title: shell.title.clone(),
            origin_guild_id: character.origin_guild_id,
            history: character.history,
            shell: Some(shell),
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_redacts_recorded_requests_players_and_keys() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("sg_session=COOKIE_SECRET"),
        );
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer TOKEN_SECRET"),
        );
        let req = RecordedRequest {
            method: Method::POST,
            uri: "/oauth/authorize?code=CODE_SECRET&state=STATE_SECRET".into(),
            headers,
            body: "code_verifier=VERIFIER_SECRET".into(),
        };
        let req_debug = format!("{req:?}");
        for secret in [
            "COOKIE_SECRET",
            "TOKEN_SECRET",
            "CODE_SECRET",
            "STATE_SECRET",
            "VERIFIER_SECRET",
        ] {
            assert!(!req_debug.contains(secret), "leaked {secret}: {req_debug}");
        }
        assert!(req_debug.contains("/oauth/authorize"), "{req_debug}");

        let galaxy = MockGalaxy::new("lowlight", "Lowlight", SigningKey::from_bytes(&[9; 32]))
            .with_player("station-account-secret", Vec::new());
        let subject = galaxy.players[0].subject.clone();
        let player_debug = format!("{:?}", galaxy.players[0]);
        assert!(!player_debug.contains("station-account-secret"));
        assert!(!player_debug.contains(&subject));

        let galaxy_debug = format!("{galaxy:?}");
        assert!(!galaxy_debug.contains("station-account-secret"));
        assert!(!galaxy_debug.contains(&subject));
    }

    #[test]
    fn redaction_handles_referer_character_ids_and_percent_encoded_names() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::REFERER,
            HeaderValue::from_static(
                "https://platform.example.org/link/lowlight/callback?code=C1&state=S1",
            ),
        );
        let redacted_headers = redact_headers(&headers);
        assert_eq!(redacted_headers[header::REFERER], REDACTED);

        let redacted_form = redact_pairs(
            "decision=allow&character=501&%63haracter=502&character%5Fid=503\
             &code%5fverifier=V1&%43ode%5FChallenge=C2&%ZZ=keep",
        );
        assert_eq!(
            redacted_form,
            "decision=allow&character=[redacted]&%63haracter=[redacted]&character%5Fid=[redacted]\
             &code%5fverifier=[redacted]&%43ode%5FChallenge=[redacted]&%ZZ=keep"
        );
    }
}
