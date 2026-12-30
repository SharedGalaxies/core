//! A real Platform on port 0 with a clock the test sets, and a browser to use it with.

#![allow(dead_code)] // Each test binary uses its own part of this.

pub mod authenticator;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ed25519_dalek::SigningKey;
use reqwest::header::{HeaderMap, HeaderValue, COOKIE, ORIGIN, SET_COOKIE};
use reqwest::{redirect, Method, StatusCode};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use sg_mock_origin::{MockGalaxy, MockOrigin, AUTHORIZE_PATH, CHARACTERS_PATH, TOKEN_PATH};
use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_platform::app::{serve, App, AppState, Clock};
use sg_platform::auth::{random_token, TokenHash};
use sg_platform::config::{Config, GalaxyConfig, GalaxyStatus, NodeConfig, OAuthConfig, Secrets};
use sg_platform::fixtures::{Fixtures, GALAXIES};
use sg_platform::mail::CapturedMail;
use sg_platform::oauth::OriginClient;
use sg_platform::routes::{self, RouteInfo};
use sg_platform::store::{
    CreateOutcome, HeldSignUp, Identity, IdentityStore, LinkAttempt, LinkOutcome, NewAccount,
    NewLink, NewSession, NewShell, ProviderRef, SqliteStore,
};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::signed::encode_public_key;
use sg_platform_api::{HistoryKey, OwnerPassport};
use sg_proto::CharacterShell;
use sg_space::{AdapterTokenClaims, AdapterTokenIssuer};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

pub const START: u64 = 1_800_000_000;
pub const AUDIENCE: &str = "platform.test";
pub const ADMIN_TOKEN: &str = "test-admin-token";

/// A key that is the same in every test and different for every purpose.
pub fn test_key(purpose: &str) -> SigningKey {
    let mut seed = [0; 32];
    for (at, byte) in purpose.bytes().enumerate() {
        seed[at % 32] ^= byte.rotate_left(at as u32 / 32);
    }
    SigningKey::from_bytes(&seed)
}

pub fn adapter_key(galaxy_id: &str) -> SigningKey {
    test_key(&format!("adapter {galaxy_id}"))
}

pub fn history_key(galaxy_id: &str) -> SigningKey {
    test_key(&format!("history {galaxy_id}"))
}

/// The four galaxies of the mock-ups and one node. No galaxy can be linked yet.
pub fn config(public_url: &str) -> Config {
    let galaxies = GALAXIES.map(|(galaxy_id, name, color)| GalaxyConfig {
        galaxy_id: galaxy_id.into(),
        name: name.into(),
        color: color.into(),
        status: GalaxyStatus::Open,
        adapter_public_keys: vec![encode_public_key(&adapter_key(galaxy_id).verifying_key())],
        history_public_keys: vec![HistoryKey {
            key: encode_public_key(&history_key(galaxy_id).verifying_key()),
            retired: false,
        }],
        supports: [SYS_SPATIAL_V1.into()].into(),
        asset_packs: [ASSETS_CLASSIC_BASE_V1.into()].into(),
        policy: Default::default(),
        tag_aliases: BTreeMap::new(),
        link_codes: true,
        oauth: None,
    });
    Config {
        bind: "127.0.0.1:0".into(),
        allow_non_loopback_plaintext: false,
        allow_loopback_http_manifests: false,
        public_url: public_url.into(),
        database: "unused.sqlite".into(),
        audience: AUDIENCE.into(),
        visit_key_dir: "unused".into(),
        admin_token_file: None,
        sign_in: Vec::new(),
        email: None,
        galaxies: galaxies.into(),
        nodes: vec![NodeConfig {
            node_id: "node-1".into(),
            gateway_url: "ws://127.0.0.1:7700".into(),
            node_audience: "node-1".into(),
            public_keys: vec![encode_public_key(&test_key("node-1").verifying_key())],
        }],
        spaces: Vec::new(),
    }
}

pub struct TestPlatform {
    pub addr: SocketAddr,
    /// What the Platform's pages send as their `Origin`.
    pub public_url: String,
    pub app: AppState,
    /// What it sent.
    pub mail: CapturedMail,
    now: Arc<AtomicU64>,
    stop: Option<oneshot::Sender<()>>,
    server: Option<tokio::task::JoinHandle<()>>,
}

impl TestPlatform {
    /// An empty Platform whose Shared Spaces and guild chapters are the fixtures.
    pub async fn start() -> Self {
        Self::start_with(SqliteStore::in_memory().unwrap(), |_| {}, |_| {}).await
    }

    /// Lets a test change the configuration and the parts of the service before it starts.
    pub async fn start_with(
        store: SqliteStore,
        configure: impl FnOnce(&mut Config),
        assemble: impl FnOnce(&mut App),
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let mut config = config(&format!("http://{addr}"));
        configure(&mut config);
        config.check().unwrap();
        let now = Arc::new(AtomicU64::new(START));
        let clock = Clock::new({
            let now = now.clone();
            move || now.load(Ordering::SeqCst)
        });
        let public_url = config.public_url.clone();
        let secrets = Secrets::ephemeral(&config, ADMIN_TOKEN);
        let mut app = App::new(config, secrets, store, clock);
        let fixtures = Arc::new(Fixtures::new(START));
        app.spaces = fixtures.clone();
        app.chapters = fixtures;
        let mail = CapturedMail::default();
        app.mail = Some(Arc::new(mail.clone()));
        assemble(&mut app);
        let app = Arc::new(app);
        let (stop, stopped) = oneshot::channel::<()>();
        let served = serve(listener, app.clone(), async {
            let _ = stopped.await;
        });
        let server = tokio::spawn(async { served.await.unwrap() });
        Self {
            addr,
            public_url,
            app,
            mail,
            now,
            stop: Some(stop),
            server: Some(server),
        }
    }

    pub fn advance(&self, seconds: u64) {
        self.now.fetch_add(seconds, Ordering::SeqCst);
    }

    /// Stops serving and lets go of the store.
    pub async fn stop(mut self) {
        drop(self.stop.take());
        self.server.take().unwrap().await.unwrap();
    }

    pub fn routes(&self) -> Vec<RouteInfo> {
        routes::all(self.app.clone()).list().to_vec()
    }

    /// A browser that has never been here.
    pub fn browser(&self) -> Browser {
        Browser::new(self.addr, &self.public_url, self.mail.clone())
    }

    /// Links `galaxy_id` for a player who is signed in, as if it had answered with this one
    /// character, which starts hidden. The galaxy itself does not have to run.
    pub fn link(&self, player: &Browser, galaxy_id: &str, character_id: &str, name: &str) {
        self.link_member(player, galaxy_id, character_id, name, None);
    }

    /// The same with a character in the guild with this ID on `galaxy_id`.
    pub fn link_member(
        &self,
        player: &Browser,
        galaxy_id: &str,
        character_id: &str,
        name: &str,
        guild_id: Option<&str>,
    ) {
        let (store, now) = (&self.app.store, self.app.clock.now());
        let session = TokenHash::of(&player.cookies["sg_session"]);
        let attempt = LinkAttempt {
            state: TokenHash::of(&random_token()),
            session,
            galaxy_id: galaxy_id.into(),
            verifier: String::new(),
            started: store.next_number().unwrap(),
            expires_at_unix: now + 60,
        };
        store.start_link(&attempt, now).unwrap();
        let link = NewLink {
            subject: Some(format!("{character_id} on {galaxy_id}")),
            galaxy_id: galaxy_id.into(),
            proved_at: now,
            asked: None,
            characters: vec![NewShell {
                shell: CharacterShell {
                    canonical_character_id: character_id.into(),
                    origin_galaxy_id: galaxy_id.into(),
                    display_name: name.into(),
                    ..Default::default()
                },
                origin_guild_id: guild_id.map(str::to_owned),
                history: Vec::new(),
            }],
        };
        let outcome = store.save_link(&link, &session, now).unwrap();
        assert_eq!(outcome, LinkOutcome::Linked);
    }

    pub fn adapter_token(&self, galaxy_id: &str) -> String {
        AdapterTokenIssuer::new(adapter_key(galaxy_id)).issue(&AdapterTokenClaims {
            origin_galaxy_id: galaxy_id.into(),
            issued_at_unix: START,
            expires_at_unix: START + 100 * 24 * 60 * 60,
            node_audience: Some(AUDIENCE.into()),
        })
    }

    /// Headers with which an Origin Adapter speaks for its galaxy.
    pub fn adapter_headers(&self, galaxy_id: &str) -> HeaderMap {
        let token = self.adapter_token(galaxy_id);
        let mut headers = HeaderMap::new();
        headers.insert("authorization", header(&format!("Bearer {token}")));
        headers.insert("sg-origin-galaxy", header(galaxy_id));
        headers
    }
}

/// An account in a store that nothing serves. Returns its session.
pub fn add_account(store: &SqliteStore, handle: &str) -> TokenHash {
    let held = HeldSignUp {
        held_id: String::new(),
        identity: Identity {
            provider: ProviderRef {
                kind: "email".into(),
                id: String::new(),
            },
            subject: format!("{handle}@example.org"),
            label: String::new(),
            verified_email: None,
            credential: String::new(),
        },
        characters: None,
        proof: None,
        proved_at: 0,
    };
    let new = NewAccount {
        handle: handle.into(),
        display_name: handle.into(),
    };
    let session = NewSession {
        token: TokenHash::of(handle),
        expires_at: u64::from(u32::MAX),
    };
    let browser = TokenHash::of("browser");
    store.hold_sign_up(&browser, &held, 1, 0).unwrap();
    let created = store.create_account(&new, &browser, None, &session, 0);
    assert_eq!(created.unwrap(), CreateOutcome::Created);
    session.token
}

pub fn header(text: &str) -> HeaderValue {
    HeaderValue::from_str(text).unwrap()
}

/// Keeps cookies and names its origin like a browser, and follows no redirect by itself.
#[derive(Clone)]
pub struct Browser {
    http: reqwest::Client,
    base: String,
    /// `None` leaves the header out.
    pub origin: Option<String>,
    pub cookies: BTreeMap<String, String>,
    /// The mailboxes of everyone who uses it.
    mail: CapturedMail,
}

impl Browser {
    pub fn new(addr: SocketAddr, public_url: &str, mail: CapturedMail) -> Self {
        let http = reqwest::Client::builder()
            .redirect(redirect::Policy::none())
            .no_proxy()
            .build()
            .unwrap();
        Self {
            http,
            base: format!("http://{addr}"),
            origin: Some(public_url.to_owned()),
            cookies: BTreeMap::new(),
            mail,
        }
    }

    pub async fn get(&mut self, path: &str) -> Answer {
        self.send(Method::GET, path, None).await
    }

    pub async fn post(&mut self, path: &str, body: Value) -> Answer {
        self.send(Method::POST, path, Some(body)).await
    }

    pub async fn put(&mut self, path: &str, body: Value) -> Answer {
        self.send(Method::PUT, path, Some(body)).await
    }

    pub async fn patch(&mut self, path: &str, body: Value) -> Answer {
        self.send(Method::PATCH, path, Some(body)).await
    }

    pub async fn delete(&mut self, path: &str) -> Answer {
        self.send(Method::DELETE, path, None).await
    }

    pub async fn send(&mut self, method: Method, path: &str, body: Option<Value>) -> Answer {
        self.send_with(method, path, HeaderMap::new(), body).await
    }

    pub async fn send_with(
        &mut self,
        method: Method,
        path: &str,
        mut headers: HeaderMap,
        body: Option<Value>,
    ) -> Answer {
        if let Some(origin) = self.origin.as_deref().filter(|_| method != Method::GET) {
            headers.insert(ORIGIN, header(origin));
        }
        if !self.cookies.is_empty() {
            let cookies: Vec<String> = self
                .cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect();
            headers.insert(COOKIE, header(&cookies.join("; ")));
        }
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .headers(headers);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        for cookie in headers.get_all(SET_COOKIE) {
            let cookie = cookie.to_str().unwrap();
            let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
            if cookie.contains("Max-Age=0") {
                self.cookies.remove(name);
            } else {
                self.cookies.insert(name.to_owned(), value.to_owned());
            }
        }
        Answer {
            status,
            headers,
            body: response.text().await.unwrap(),
        }
    }

    /// Creates an account whose first method is `<handle>@example.org`, and is signed in.
    pub async fn sign_up(&mut self, handle: &str) {
        assert_eq!(self.prove_email(handle).await, "choose_handle");
        let answer = self.choose_handle(handle).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    }

    /// Finishes the sign-up that this browser holds now, if there is one.
    pub async fn choose_handle(&mut self, handle: &str) -> Answer {
        let held = self.get("/api/v1/sign-in/held").await;
        let held_id = match held.status {
            StatusCode::OK => held.json::<Value>()["held_id"].clone(),
            _ => json!(""),
        };
        let new = json!({ "held_id": held_id, "handle": handle });
        self.post("/api/v1/accounts", new).await
    }

    /// Signs in to an account that [`Self::sign_up`] made.
    pub async fn sign_in(&mut self, handle: &str) {
        assert_eq!(self.prove_email(handle).await, "signed_in");
    }

    /// Goes through a sign-in with `<name>@example.org` and returns what comes of it.
    pub async fn prove_email(&mut self, name: &str) -> String {
        let code = self.ask_for_mail("/api/v1/sign-in", name).await;
        let answer = self.finish_email(&code).await.ok();
        answer.json::<Value>()["outcome"].as_str().unwrap().into()
    }

    /// Has a code sent to `<name>@example.org` and returns it.
    pub async fn ask_for_mail(&mut self, path: &str, name: &str) -> String {
        let address = format!("{name}@example.org");
        let start = json!({ "method": "email", "address": address });
        self.post(path, start).await.ok();
        self.mail.latest_code(&address).unwrap()
    }

    pub async fn finish_email(&mut self, code: &str) -> Answer {
        let finish = json!({ "method": "email", "code": code });
        self.post("/api/v1/sign-in/finish", finish).await
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Answer {
    #[track_caller]
    pub fn json<T: DeserializeOwned>(&self) -> T {
        serde_json::from_str(&self.body).unwrap_or_else(|error| panic!("{error}: {}", self.body))
    }

    /// The error code, with the status it came with.
    #[track_caller]
    pub fn error(&self) -> (u16, String) {
        let body: sg_platform_api::ErrorBody = self.json();
        (self.status.as_u16(), body.error.code)
    }

    #[track_caller]
    pub fn ok(self) -> Self {
        assert!(self.status.is_success(), "{} {}", self.status, self.body);
        self
    }
}

pub fn refusal(status: u16, code: &str) -> (u16, String) {
    (status, code.to_owned())
}

/// A directory that is gone with the test.
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new() -> Self {
        let name = sg_platform::auth::random_id();
        let path = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Mirren's game accounts on two galaxies, and somebody else's.
pub struct Galaxies {
    pub lowlight: MockOrigin,
    pub tidewater: MockOrigin,
}

pub const VOS: &str = "ll-mirren-vos";
pub const SHADE: &str = "ll-shade";
pub const OTHER: &str = "ll-other";
pub const DANCER: &str = "tw-mirren";

impl Galaxies {
    pub async fn start() -> Self {
        let lowlight = MockGalaxy::new("lowlight", "Lowlight", history_key("lowlight"));
        let mut vos = lowlight.character(VOS, "Mirren Vos", "Master Musician");
        vos.origin_guild_id = Some("77".into());
        vos.history
            .push(lowlight.attest(&vos, "ll-r1", "Master Musician", "2025"));
        let mut shade = lowlight.character(SHADE, "Shade", "Smuggler");
        shade.origin_guild_id = Some("guild-of-shade".into());
        shade
            .history
            .push(lowlight.attest(&shade, "ll-r2", "Ran the Kessel route", "2024"));
        let other = lowlight.character(OTHER, "Other", "");
        let lowlight = lowlight
            .with_player("station-mirren", vec![vos, shade])
            .with_player("station-other", vec![other]);

        let tidewater = MockGalaxy::new("tidewater", "Tidewater", history_key("tidewater"));
        let mut dancer = tidewater.character(DANCER, "Mirren", "Dancer");
        dancer.history.push(tidewater.attest(
            &dancer,
            "tw-r1",
            "Founding member, The Long Table",
            "2026",
        ));
        let tidewater = tidewater.with_player("tide-mirren", vec![dancer]);
        Self {
            lowlight: MockOrigin::start(lowlight).await.unwrap(),
            tidewater: MockOrigin::start(tidewater).await.unwrap(),
        }
    }

    /// Tells the Platform where to find these galaxies.
    pub fn configure(&self, config: &mut Config) {
        for (galaxy_id, origin) in [("lowlight", &self.lowlight), ("tidewater", &self.tidewater)] {
            let galaxy = config
                .galaxies
                .iter_mut()
                .find(|galaxy| galaxy.galaxy_id == galaxy_id)
                .unwrap();
            galaxy.oauth = Some(OAuthConfig {
                client_id: "shared-galaxies".into(),
                authorization_endpoint: origin.endpoint(AUTHORIZE_PATH),
                token_endpoint: origin.endpoint(TOKEN_PATH),
                characters_endpoint: origin.endpoint(CHARACTERS_PATH),
                sign_in: true,
            });
        }
    }

    /// Tells these galaxies where to find the Platform.
    pub fn admit(&self, platform: &TestPlatform) {
        for (galaxy_id, origin) in [("lowlight", &self.lowlight), ("tidewater", &self.tidewater)] {
            let uri = format!("{}/link/{galaxy_id}/callback", platform.public_url);
            let token = platform.adapter_token(galaxy_id);
            let client = PlatformClient::new(&format!("http://{}", platform.addr)).unwrap();
            origin.update(|galaxy| {
                galaxy.redirect_uris.push(uri);
                galaxy.platform = Some(client.with_adapter_token(galaxy_id, token));
            });
        }
    }

    /// A Platform that these galaxies know, over `store`.
    pub async fn platform(&self, store: SqliteStore) -> TestPlatform {
        let configure = |config: &mut Config| self.configure(config);
        let hurry = |app: &mut App| {
            app.origins = OriginClient::new(std::time::Duration::from_millis(500));
        };
        let platform = TestPlatform::start_with(store, configure, hurry).await;
        self.admit(&platform);
        platform
    }
}

impl Browser {
    /// Asks the Platform to link a galaxy and returns the galaxy's address.
    pub async fn start_link(&mut self, galaxy_id: &str) -> String {
        let answer = self
            .post("/api/v1/me/links", json!({ "galaxy_id": galaxy_id }))
            .await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
        answer.json::<Value>()["authorize_url"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// Runs a link from start to end and returns where the player ends up.
    pub async fn link(&mut self, galaxy_id: &str, player: &str, characters: &[&str]) -> String {
        let authorize_url = self.start_link(galaxy_id).await;
        let callback = consent(&authorize_url, player, characters, "allow").await;
        self.follow(&callback).await
    }

    /// Asks for a Link Code, for one galaxy or for any.
    pub async fn link_code(&mut self, galaxy_id: Option<&str>) -> String {
        let body = json!({ "galaxy_id": galaxy_id });
        let answer = self.post("/api/v1/me/link-codes", body).await.ok();
        answer.json::<Value>()["code"].as_str().unwrap().to_owned()
    }

    /// Links the character that is played in `origin` with a code.
    pub async fn link_in_game(&mut self, origin: &MockOrigin, character_id: &str) {
        let code = self.link_code(None).await;
        origin.enter_code(character_id, &code).await.unwrap();
    }

    pub async fn unlink(&mut self, name: &str) {
        let shell_id = self.shell_id(name).await;
        let path = format!("/api/v1/me/characters/{shell_id}");
        self.delete(&path).await.ok();
    }

    /// Opens a callback address and returns where it leads.
    pub async fn follow(&mut self, callback: &str) -> String {
        let answer = self.get(callback).await;
        assert_eq!(answer.status, StatusCode::SEE_OTHER, "{}", answer.body);
        answer.headers["location"].to_str().unwrap().to_owned()
    }

    pub async fn passport(&mut self) -> OwnerPassport {
        self.get("/api/v1/me/passport").await.ok().json()
    }

    /// The Platform's ID for one of the player's characters.
    pub async fn shell_id(&mut self, name: &str) -> String {
        let passport = self.passport().await;
        let mut characters = passport.characters.into_iter().map(|c| c.character);
        characters.find(|c| c.name == name).unwrap().shell_id
    }

    pub async fn show(&mut self, name: &str, public: bool) {
        let shell_id = self.shell_id(name).await;
        self.put(
            &format!("/api/v1/me/characters/{shell_id}/visibility"),
            json!({ "public": public }),
        )
        .await
        .ok();
    }

    pub async fn publish(&mut self) {
        self.patch("/api/v1/me/passport", json!({ "published": true }))
            .await
            .ok();
    }
}

/// Answers a galaxy's consent page and returns path and query of the address it leads back to.
pub async fn consent(
    authorize_url: &str,
    player: &str,
    characters: &[&str],
    decision: &str,
) -> String {
    let http = reqwest::Client::builder()
        .redirect(redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let page = http.get(authorize_url).send().await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    let page = page.text().await.unwrap();
    let request = page.split_once("name=\"request\" value=\"").unwrap().1;
    let request = request.split_once('"').unwrap().0;
    let mut form = vec![
        ("request", request),
        ("player", player),
        ("decision", decision),
    ];
    form.extend(characters.iter().map(|id| ("character", *id)));
    let form_url = authorize_url.split('?').next().unwrap();
    let response = http.post(form_url).form(&form).send().await.unwrap();
    let location = reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
    format!("{}?{}", location.path(), location.query().unwrap())
}

/// Runs a script of `tests/` that uses a page of the Platform in Node.js, and is skipped without it.
pub async fn run_page(platform: &TestPlatform, script: &str, arguments: &[&str]) {
    let is_there = std::process::Command::new("node").arg("--version").output();
    if !is_there.is_ok_and(|version| version.status.success()) {
        eprintln!("skipped: there is no `node` to run the page with");
        return;
    }
    // Node.js takes the scripts for modules only if a `package.json` says so.
    let folder = TempDir::new();
    let web = Path::new(env!("CARGO_MANIFEST_DIR")).join("web");
    for file in std::fs::read_dir(web).unwrap() {
        let file = file.unwrap();
        let name = file.file_name().into_string().unwrap();
        if name.ends_with(".js") || name.ends_with(".html") {
            std::fs::copy(file.path(), folder.path(&name)).unwrap();
        }
    }
    std::fs::write(folder.path("package.json"), r#"{ "type": "module" }"#).unwrap();
    let tests = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let run = tokio::process::Command::new("node")
        .arg(tests.join(script))
        .arg(folder.path(""))
        .arg(&platform.public_url)
        .args(arguments)
        .env("TZ", "UTC")
        .output()
        .await
        .unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// The `Cookie` header of a browser.
pub fn cookies(browser: &Browser) -> String {
    let cookies = browser.cookies.iter();
    let cookies: Vec<String> = cookies
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    cookies.join("; ")
}
