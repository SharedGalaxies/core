//! A mock provider that says who somebody is, in the way of Discord or Google: an authorization code
//! grant with PKCE and, if it has one, a client secret.

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Form, Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::{
    escape, page, param, random, send_back, token_error, wait_until_stopped, Params,
    AUTHORIZE_PATH, TOKEN_PATH,
};

pub const IDENTITY_PATH: &str = "/me";

/// One provider with its accounts. One named `Discord` wants the `User-Agent` that Discord does. Change it while it runs with [`MockProvider::update`].
#[derive(Clone)]
pub struct ProviderSetup {
    pub name: String,
    pub client_id: String,
    /// The token endpoint wants it if there is one.
    pub client_secret: Option<String>,
    pub redirect_uris: Vec<String>,
    pub accounts: Vec<MockAccount>,
}

/// Somebody with an account there.
#[derive(Clone)]
pub struct MockAccount {
    /// Never changes.
    pub id: String,
    pub name: String,
    pub email: String,
    pub is_email_verified: bool,
}

impl ProviderSetup {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            client_id: "shared-galaxies".to_owned(),
            client_secret: None,
            redirect_uris: Vec::new(),
            accounts: Vec::new(),
        }
    }

    pub fn with_account(mut self, id: &str, name: &str) -> Self {
        self.accounts.push(MockAccount {
            id: id.to_owned(),
            name: name.to_owned(),
            email: format!("{name}@example.org"),
            is_email_verified: true,
        });
        self
    }
}

struct Pending {
    redirect_uri: String,
    state: String,
    challenge: String,
}

struct Code {
    account_id: String,
    redirect_uri: String,
    challenge: String,
}

struct Inner {
    setup: ProviderSetup,
    pending: BTreeMap<String, Pending>,
    codes: BTreeMap<String, Code>,
    /// Which account each access token is for.
    tokens: BTreeMap<String, String>,
}

type Shared = Arc<Mutex<Inner>>;

fn lock(shared: &Shared) -> MutexGuard<'_, Inner> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A running mock provider on loopback. It stops when dropped.
pub struct MockProvider {
    addr: SocketAddr,
    shared: Shared,
    stop: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl MockProvider {
    pub async fn start(setup: ProviderSetup) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Mutex::new(Inner {
            setup,
            pending: BTreeMap::new(),
            codes: BTreeMap::new(),
            tokens: BTreeMap::new(),
        }));
        let router = Router::new()
            .route(AUTHORIZE_PATH, get(authorize).post(decide))
            .route(TOKEN_PATH, post(token))
            .route(IDENTITY_PATH, get(identity))
            .with_state(shared.clone());
        let (stop, stopped) = watch::channel(false);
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

    pub async fn stop(self) {
        let _ = self.stop.send(true);
        let _ = self.server.await;
    }

    pub fn endpoint(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    pub fn update(&self, change: impl FnOnce(&mut ProviderSetup)) {
        change(&mut lock(&self.shared).setup);
    }
}

async fn authorize(State(shared): State<Shared>, Query(params): Query<Params>) -> Response {
    let mut state = lock(&shared);
    let redirect_uri = param(&params, "redirect_uri");
    let is_known = param(&params, "client_id") == state.setup.client_id
        && state
            .setup
            .redirect_uris
            .iter()
            .any(|uri| uri == redirect_uri);
    if !is_known {
        let text = "<p>This link does not come from a service that is known here.</p>";
        return page(StatusCode::BAD_REQUEST, "Unknown client", text);
    }
    let challenge = param(&params, "code_challenge");
    if param(&params, "response_type") != "code"
        || param(&params, "code_challenge_method") != "S256"
        || challenge.len() != 43
    {
        let error = ("error", "invalid_request");
        return send_back(redirect_uri, param(&params, "state"), error);
    }
    let request = random();
    let mut form = format!(
        "<p>Shared Galaxies asks who you are.</p><form method=\"post\">\
         <input type=\"hidden\" name=\"request\" value=\"{request}\">"
    );
    for account in &state.setup.accounts {
        form.push_str(&format!(
            "<p><button name=\"account\" value=\"{}\">Continue as {}</button></p>",
            escape(&account.id),
            escape(&account.name),
        ));
    }
    form.push_str("<p><button name=\"account\" value=\"\">Cancel</button></p></form>");
    let title = format!("Sign in with {}", escape(&state.setup.name));
    let pending = Pending {
        redirect_uri: redirect_uri.to_owned(),
        state: param(&params, "state").to_owned(),
        challenge: challenge.to_owned(),
    };
    state.pending.insert(request, pending);
    page(StatusCode::OK, &title, &form)
}

async fn decide(State(shared): State<Shared>, Form(params): Form<Params>) -> Response {
    let mut state = lock(&shared);
    let Some(pending) = state.pending.remove(param(&params, "request")) else {
        let text = "<p>Start again from Shared Galaxies.</p>";
        return page(StatusCode::BAD_REQUEST, "This page is out of date", text);
    };
    let account_id = param(&params, "account").to_owned();
    if !state.setup.accounts.iter().any(|a| a.id == account_id) {
        let denied = ("error", "access_denied");
        return send_back(&pending.redirect_uri, &pending.state, denied);
    }
    let code = random();
    let answer = send_back(&pending.redirect_uri, &pending.state, ("code", &code));
    let code_for = Code {
        account_id,
        redirect_uri: pending.redirect_uri,
        challenge: pending.challenge,
    };
    state.codes.insert(code, code_for);
    answer
}

/// <https://docs.discord.com/developers/reference#user-agent>
fn is_welcome(setup: &ProviderSetup, headers: &HeaderMap) -> bool {
    let agent = headers.get(header::USER_AGENT);
    let agent = agent.and_then(|agent| agent.to_str().ok());
    setup.name != "Discord"
        || agent.is_some_and(|agent| {
            let about = agent.strip_prefix("DiscordBot (");
            let about = about.and_then(|about| about.split_once(')'));
            let about = about.and_then(|(about, _)| about.split_once(", "));
            about.is_some_and(|(url, version)| url.starts_with("http") && !version.is_empty())
        })
}

async fn token(
    State(shared): State<Shared>,
    headers: HeaderMap,
    Form(params): Form<Params>,
) -> Response {
    let mut state = lock(&shared);
    if !is_welcome(&state.setup, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let secret = params.get("client_secret");
    if param(&params, "client_id") != state.setup.client_id
        || secret != state.setup.client_secret.as_ref()
    {
        return token_error("invalid_client");
    }
    let Some(code) = state.codes.remove(param(&params, "code")) else {
        return token_error("invalid_grant");
    };
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(param(&params, "code_verifier")));
    if param(&params, "grant_type") != "authorization_code"
        || param(&params, "redirect_uri") != code.redirect_uri
        || challenge != code.challenge
    {
        return token_error("invalid_grant");
    }
    let access_token = random();
    state.tokens.insert(access_token.clone(), code.account_id);
    Json(json!({ "access_token": access_token, "token_type": "Bearer" })).into_response()
}

/// Has the fields of both Discord and Google.
async fn identity(State(shared): State<Shared>, headers: HeaderMap) -> Response {
    let state = lock(&shared);
    if !is_welcome(&state.setup, &headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let account = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "))
        .and_then(|token| state.tokens.get(token))
        .and_then(|id| state.setup.accounts.iter().find(|a| a.id == *id));
    let Some(account) = account else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    Json(json!({
        "id": account.id,
        "sub": account.id,
        "username": account.name,
        "email": account.email,
        "verified": account.is_email_verified,
        "email_verified": account.is_email_verified,
    }))
    .into_response()
}
