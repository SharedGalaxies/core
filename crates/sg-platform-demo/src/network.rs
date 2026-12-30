//! The parts of the network and how they know of each other.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use ed25519_dalek::SigningKey;
use reqwest::Method;
use serde_json::{json, Value};
use sg_adapter_common::client::AdapterClientConfig;
use sg_cli::config::{ServerConfig, SharedCore};
use sg_cli::keys::{encode_signing_key, encode_verifying_key, generate_keypair, parse_signing_key};
use sg_cli::mint_adapter_token;
use sg_mock_origin::provider::{MockProvider, ProviderSetup, IDENTITY_PATH};
use sg_mock_origin::{
    MockGalaxy, MockOrigin, AUTHORIZE_PATH, CHARACTERS_PATH, TERMINAL_PATH, TOKEN_PATH,
};
use sg_modules::{AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_platform::app::{serve, App, AppState, Clock};
use sg_platform::auth::{random_id, random_token};
use sg_platform::config::{
    Config, GalaxyConfig, GalaxyStatus, NodeConfig, OAuthConfig, Opening, Secrets, SignInConfig,
    SpaceConfig,
};
use sg_platform::fixtures::{EMBERWAKE_WARDROBE, GALAXIES};
use sg_platform::mail::CapturedMail;
use sg_platform::store::{SpaceStore, SqliteStore};
use sg_platform_api::client::PlatformClient;
use sg_platform_api::{
    Access, ConsentedCharacter, GalaxyKeys, GalaxyPolicy, HistoryKey, SpaceStatus,
};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// With this audience, every page of the web app carries the "Demo data" tag. It must be the
/// constant of the same name in the Platform's `routes/web.rs`, which a test checks.
pub const AUDIENCE: &str = "demo.localhost";
pub const NODE: &str = "demo-node";
pub const CANTINA: &str = "classic-cantina";
pub const MARKET: &str = "crafters-market";
pub const MUSTER: &str = "long-table-muster";
pub const FASHION: &str = "emberwake-fashion";
pub const LONG_TABLE: &str = "the-long-table";
/// The Long Table's guild ID on each of its galaxies.
pub const GUILD_ID: &str = "77";

/// Mirren's game accounts, which nobody but the mock galaxies knows.
pub const MIRREN_ON_LOWLIGHT: &str = "station-mirren";
pub const MIRREN_ON_TIDEWATER: &str = "tide-mirren";
pub const SORREL_ON_TIDEWATER: &str = "tide-sorrel";
/// An account on every galaxy that nobody has linked, for whoever tries the demo.
pub const GUEST: &str = "guest";

pub const VOS: &str = "ll-mirren-vos";
pub const SHADE: &str = "ll-shade";
pub const DANCER: &str = "tw-mirren";
pub const SORREL: &str = "tw-sorrel";

/// Mirren's account at the mock Discord. Nobody has used the others there and at the mock Google.
pub const MIRREN_ON_DISCORD: &str = "1001";
/// The galaxies that people can sign in with.
const SIGN_IN_GALAXIES: [&str; 2] = ["lowlight", "emberwake"];
/// The one galaxy without a website of its own: its characters are linked in the game.
pub const CODE_ONLY: &str = "northstar";

/// How long the parts of the network get to notice each other.
const SOON: Duration = Duration::from_secs(20);
/// How long adapter tokens last. A demo that runs for longer has to be started again.
const TOKEN_SECS: u64 = 30 * 24 * 60 * 60;

/// A directory that is gone with this value.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let path = std::env::temp_dir().join(format!("sg-platform-demo-{}", random_id()));
        // It holds keys and a database that are nobody else's business on this machine.
        let mut options = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut options, 0o700);
        options
            .create(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        Ok(Self(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Server {
    stop: oneshot::Sender<()>,
    task: JoinHandle<std::io::Result<()>>,
}

impl Server {
    async fn stop(self) -> Result<()> {
        let _ = self.stop.send(());
        Ok(self.task.await??)
    }
}

pub struct Network {
    /// Where the web app and the API are.
    pub url: String,
    pub app: AppState,
    /// Every mock Origin Galaxy that still runs.
    pub galaxies: BTreeMap<String, MockOrigin>,
    /// The mock Discord and Google.
    providers: Vec<MockProvider>,
    /// What the Platform sent. It never leaves this process.
    pub mail: CapturedMail,
    /// What a verifier trusts, from the galaxies' own hands and not from the Platform.
    pub trusted_keys: Vec<GalaxyKeys>,
    platform: Option<Server>,
    core: Option<SharedCore>,
    core_url: String,
    adapter_keys: BTreeMap<String, SigningKey>,
    dir: TempDir,
}

impl Network {
    /// Starts everything, with the web app on `bind`. The cantina is on the list and open to every
    /// galaxy, and there is no other content yet.
    pub async fn start(bind: SocketAddr) -> Result<Self> {
        ensure!(
            bind.ip().is_loopback(),
            "the demo serves this machine only, so {bind} will not do"
        );
        let dir = TempDir::new()?;
        let node_key = new_key()?;

        let listener = TcpListener::bind(bind)
            .await
            .with_context(|| format!("cannot serve the web app on {bind}"))?;
        let local_addr = listener.local_addr()?;
        // Browsers take passkeys for a name and not for an address. The mock galaxies and providers
        // are at 127.0.0.1, so that a browser, which ignores ports, never sends them the Platform's
        // cookies.
        let url = format!("http://localhost:{}", local_addr.port());

        let mut origins = BTreeMap::new();
        let mut adapter_keys = BTreeMap::new();
        let mut trusted_keys = Vec::new();
        let mut galaxies = Vec::new();
        for (galaxy_id, name, color) in GALAXIES {
            let adapter_key = new_key()?;
            let history_key = new_key()?;
            let keys = vec![HistoryKey {
                key: encode_verifying_key(&history_key.verifying_key()),
                retired: false,
            }];
            trusted_keys.push(GalaxyKeys {
                galaxy_id: galaxy_id.into(),
                history_public_keys: keys.clone(),
            });
            let mut mock = people(MockGalaxy::new(galaxy_id, name, history_key));
            mock.redirect_uris = vec![format!("{url}/link/{galaxy_id}/callback")];
            let origin = MockOrigin::start(mock).await?;
            galaxies.push(GalaxyConfig {
                galaxy_id: galaxy_id.into(),
                name: name.into(),
                color: color.into(),
                status: GalaxyStatus::Open,
                adapter_public_keys: vec![encode_verifying_key(&adapter_key.verifying_key())],
                history_public_keys: keys,
                supports: [SYS_SPATIAL_V1.into()].into(),
                asset_packs: asset_packs_of(galaxy_id),
                policy: GalaxyPolicy::default(),
                tag_aliases: BTreeMap::new(),
                link_codes: true,
                oauth: (galaxy_id != CODE_ONLY).then(|| OAuthConfig {
                    client_id: "shared-galaxies".into(),
                    authorization_endpoint: origin.endpoint(AUTHORIZE_PATH),
                    token_endpoint: origin.endpoint(TOKEN_PATH),
                    characters_endpoint: origin.endpoint(CHARACTERS_PATH),
                    sign_in: SIGN_IN_GALAXIES.contains(&galaxy_id),
                }),
            });
            adapter_keys.insert(galaxy_id.to_owned(), adapter_key);
            origins.insert(galaxy_id.to_owned(), origin);
        }

        let mut providers = Vec::new();
        let mut sign_in = Vec::new();
        let mut client_secrets = Vec::new();
        for (id, name, first) in [
            ("discord", "Discord", Some((MIRREN_ON_DISCORD, "Mirren"))),
            ("google", "Google", None),
        ] {
            let secret = random_token();
            let mut setup = ProviderSetup::new(name);
            for (account, name) in first.into_iter().chain([("2001", GUEST), ("2002", "pike")]) {
                setup = setup.with_account(account, name);
            }
            setup.client_secret = Some(secret.clone());
            setup.redirect_uris = vec![format!("{url}/sign-in/{id}/callback")];
            let client_id = setup.client_id.clone();
            let provider = MockProvider::start(setup).await?;
            sign_in.push(SignInConfig {
                id: id.into(),
                client_id,
                authorization_endpoint: Some(provider.endpoint(AUTHORIZE_PATH)),
                token_endpoint: Some(provider.endpoint(TOKEN_PATH)),
                identity_endpoint: Some(provider.endpoint(IDENTITY_PATH)),
                ..SignInConfig::default()
            });
            client_secrets.push((id, secret));
            providers.push(provider);
        }

        let mut config = Config {
            bind: bind.to_string(),
            allow_non_loopback_plaintext: false,
            allow_loopback_http_manifests: false,
            public_url: url.clone(),
            database: dir.0.join("platform.sqlite"),
            audience: AUDIENCE.into(),
            visit_key_dir: dir.0.join("visit-keys"),
            admin_token_file: None,
            sign_in,
            email: None,
            galaxies,
            nodes: vec![NodeConfig {
                node_id: NODE.into(),
                gateway_url: String::new(),
                node_audience: NODE.into(),
                public_keys: vec![encode_verifying_key(&node_key.verifying_key())],
            }],
            spaces: rooms(),
        };
        // The node has to know the Platform's visit keys, and the Platform the node's address. The
        // keys do not depend on the address, so the node goes first. Its first report waits in the
        // listener's queue until the Platform serves.
        let mut secrets = Secrets::ephemeral(&config, &random_token());
        for (id, secret) in &client_secrets {
            secrets.set_client_secret(id, secret);
        }
        let core = start_core(&url, &secrets, &adapter_keys, &node_key, &dir.0).await?;
        let core_url = format!("ws://{}", core.local_addr());
        config.nodes[0].gateway_url = core_url.clone();
        config.check()?;

        let store = SqliteStore::open(&config.database)?;
        let required = required_last_time();
        let required: Vec<_> = required.iter().map(|(id, needs)| (*id, needs)).collect();
        store.keep_requirements(&required)?;
        let mail = CapturedMail::default();
        let mut app = App::new(config, secrets, store, Clock::system());
        app.mail = Some(Arc::new(mail.clone()));
        let app = Arc::new(app);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(serve(listener, app.clone(), async {
            // Dropping the sender stops it as well.
            let _ = stopped.await;
        }));
        let network = Self {
            url,
            app,
            galaxies: origins,
            providers,
            mail,
            trusted_keys,
            platform: Some(Server { stop, task }),
            core: Some(core),
            core_url,
            adapter_keys,
            dir,
        };
        for (galaxy_id, ..) in GALAXIES {
            network.approve(galaxy_id, CANTINA).await?;
            let platform = network.directory(galaxy_id)?;
            network.galaxies[galaxy_id].update(|mock| mock.platform = Some(platform));
        }
        Ok(network)
    }

    /// The page that stands for a terminal in the game of a galaxy, where Link Codes are typed.
    pub fn terminal(&self, galaxy_id: &str) -> String {
        self.galaxies[galaxy_id].endpoint(TERMINAL_PATH)
    }

    /// Lets the galaxy's players enter a Shared Space.
    pub async fn approve(&self, galaxy_id: &str, space_id: &str) -> Result<()> {
        let path = format!("/api/v1/origin/spaces/{space_id}/entry");
        self.act_for(galaxy_id, Method::PUT, &path, json!({"rule": "allow"}))
            .await
    }

    /// Does what only the galaxy itself may do.
    pub async fn act_for(
        &self,
        galaxy_id: &str,
        method: Method,
        path: &str,
        body: Value,
    ) -> Result<()> {
        let mut request = reqwest::Client::builder()
            .no_proxy()
            .build()?
            .request(method, format!("{}{path}", self.url))
            .bearer_auth(self.adapter_token(galaxy_id, AUDIENCE)?)
            .header("sg-origin-galaxy", galaxy_id);
        if !body.is_null() {
            request = request.json(&body);
        }
        let answer = request.send().await?;
        let status = answer.status();
        ensure!(
            status.is_success(),
            "{path} for {galaxy_id}: {status} {}",
            answer.text().await?
        );
        Ok(())
    }

    /// The galaxy's own access to the Platform, as its Origin Adapter has it.
    pub fn directory(&self, galaxy_id: &str) -> Result<PlatformClient> {
        let token = self.adapter_token(galaxy_id, AUDIENCE)?;
        Ok(PlatformClient::new(&self.url)?.with_adapter_token(galaxy_id, token))
    }

    /// How the galaxy's Origin Adapter reaches the Shared Core.
    pub fn shared_core(&self, galaxy_id: &str, adapter: &str) -> Result<AdapterClientConfig> {
        let token = self.adapter_token(galaxy_id, NODE)?;
        let url = &self.core_url;
        Ok(AdapterClientConfig::new(url, galaxy_id, adapter, token))
    }

    fn adapter_token(&self, galaxy_id: &str, audience: &str) -> Result<String> {
        let key = self
            .adapter_keys
            .get(galaxy_id)
            .with_context(|| format!("no adapter key for `{galaxy_id}`"))?
            .clone();
        mint_adapter_token(
            key,
            galaxy_id.into(),
            TOKEN_SECS,
            None,
            Some(audience.into()),
        )
    }

    /// Asks the public API about the cantina until it `fits`.
    pub async fn cantina_until(
        &self,
        what: &str,
        fits: impl Fn(&SpaceStatus) -> bool,
    ) -> Result<SpaceStatus> {
        let client = PlatformClient::new(&self.url)?;
        let deadline = Instant::now() + SOON;
        loop {
            let status = client.space(CANTINA).await?.status;
            if fits(&status) {
                return Ok(status);
            }
            if Instant::now() > deadline {
                bail!("the cantina is not {what}, but {status:?}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Stops one mock Origin Galaxy.
    pub async fn stop_galaxy(&mut self, galaxy_id: &str) {
        if let Some(origin) = self.galaxies.remove(galaxy_id) {
            origin.stop().await;
        }
    }

    /// Stops the Shared Core, which tells the Platform so.
    pub async fn stop_core(&mut self) {
        if let Some(core) = self.core.take() {
            core.shutdown().await;
        }
    }

    /// Stops the Platform and nothing else.
    pub async fn stop_platform(&mut self) -> Result<()> {
        match self.platform.take() {
            Some(server) => server.stop().await,
            None => Ok(()),
        }
    }

    /// Stops everything and removes what it kept on disk.
    pub async fn stop(mut self) -> Result<()> {
        // The node says goodbye to the Platform, so the Platform goes after it.
        self.stop_core().await;
        let stopped = self.stop_platform().await;
        for origin in self.galaxies.into_values() {
            origin.stop().await;
        }
        for provider in self.providers {
            provider.stop().await;
        }
        stopped
    }

    /// Where the database and the keys are for as long as this runs.
    pub fn directory_on_disk(&self) -> &Path {
        &self.dir.0
    }
}

fn new_key() -> Result<SigningKey> {
    parse_signing_key(&generate_keypair().private_key)
}

fn asset_packs_of(galaxy_id: &str) -> BTreeSet<sg_modules::AssetPackId> {
    let mut packs = BTreeSet::from([ASSETS_CLASSIC_BASE_V1.into()]);
    if galaxy_id == "emberwake" {
        packs.insert(EMBERWAKE_WARDROBE.into());
    }
    packs
}

async fn start_core(
    platform_url: &str,
    secrets: &Secrets,
    adapter_keys: &BTreeMap<String, SigningKey>,
    node_key: &SigningKey,
    dir: &Path,
) -> Result<SharedCore> {
    let presence_key = secrets.presence_key(NODE).context("no presence key")?;
    for (name, key) in [
        ("node.key", encode_signing_key(node_key)),
        ("presence.key", presence_key.encode()),
    ] {
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
            .write(true)
            .create_new(true)
            .open(dir.join(name))?
            .write_all(key.as_bytes())?;
    }
    let mut scoped_adapters = String::new();
    let mut visit_issuers = String::new();
    for (galaxy_id, ..) in GALAXIES {
        let adapter = adapter_keys
            .get(galaxy_id)
            .with_context(|| format!("no adapter key for `{galaxy_id}`"))?;
        let adapter = encode_verifying_key(&adapter.verifying_key());
        scoped_adapters.push_str(&format!("{galaxy_id} = [\"{adapter}\"]\n"));
        let key = secrets.visit_key(galaxy_id).context("no visit key")?;
        let key = encode_verifying_key(&key.verifying_key());
        visit_issuers.push_str(&format!("{galaxy_id} = [\"{key}\"]\n"));
    }
    let config = format!(
        r#"
        bind = "127.0.0.1:0"
        node_audience = "{NODE}"
        [scoped_issuer_public_keys]
        {scoped_adapters}
        [visit_issuers]
        {visit_issuers}
        [platform]
        url = "{platform_url}"
        audience = "{AUDIENCE}"
        node_id = "{NODE}"
        node_key_file = "node.key"
        presence_key_file = "presence.key"
        [[spaces]]
        space_id = "{CANTINA}"
        builtin_fixture = "classic-cantina"
        "#
    );
    ServerConfig::from_toml_str(&config)?
        .start_server(Some(dir))
        .await
        .context("cannot start the Shared Core")
}

/// The four Shared Spaces of the mock-up. Only the cantina is hosted by the demo's node.
fn rooms() -> Vec<SpaceConfig> {
    let room = |space_id: &str, name: &str, blurb: &str, scene_id: &str| SpaceConfig {
        space_id: space_id.into(),
        node_id: NODE.into(),
        name: name.into(),
        blurb: blurb.into(),
        scene_id: scene_id.into(),
        hosted_by: None,
        schedulers: vec!["mirren".into()],
        opening: Opening::Scheduled,
        access: Access::Public,
        listed: true,
        tags: Vec::new(),
    };
    vec![
        SpaceConfig {
            opening: Opening::Always,
            hosted_by: Some(LONG_TABLE.into()),
            tags: vec!["entertainers".into()],
            ..room(
                CANTINA,
                "Mirren’s Saturday Cantina",
                "A full band in a classic cantina.",
                "classic/tatooine_cantina_s01",
            )
        },
        SpaceConfig {
            tags: vec!["crafting".into()],
            ..room(
                MARKET,
                "Crafters’ Market Hall",
                "Armorsmiths, weaponsmiths and tailors showing their work. Nothing changes hands here.",
                "classic/market_hall_s01",
            )
        },
        SpaceConfig {
            hosted_by: Some(LONG_TABLE.into()),
            access: Access::Guild {
                slug: LONG_TABLE.into(),
            },
            ..room(
                MUSTER,
                "The Long Table muster",
                "All three chapters in one room.",
                "classic/guild_hall_s01",
            )
        },
        SpaceConfig {
            ..room(
                FASHION,
                "Emberwake Fashion Night",
                "A runway for what Emberwake’s tailors made this season.",
                "emberwake/runway_s01",
            )
        },
    ]
}

/// What the rooms that are closed required when they last ran, before the demo began.
fn required_last_time() -> [(&'static str, SpaceRequirements); 3] {
    let needs = |packs: &[&str]| {
        let packs = packs.iter().map(|id| AssetPackRequirement::local(*id));
        SpaceRequirements::new([SYS_SPATIAL_V1], packs)
    };
    [
        (MARKET, needs(&[ASSETS_CLASSIC_BASE_V1])),
        (MUSTER, needs(&[ASSETS_CLASSIC_BASE_V1])),
        (
            FASHION,
            needs(&[ASSETS_CLASSIC_BASE_V1, EMBERWAKE_WARDROBE]),
        ),
    ]
}

/// Who plays on a galaxy.
fn people(galaxy: MockGalaxy) -> MockGalaxy {
    let with = |id: &str, name: &str, title: &str, guild: bool, history: &[(&str, &str)]| {
        let mut character = galaxy.character(id, name, title);
        character.origin_guild_id = guild.then(|| GUILD_ID.to_owned());
        character.history = history
            .iter()
            .enumerate()
            .map(|(at, (what, when))| galaxy.attest(&character, &format!("{id}-{at}"), what, when))
            .collect();
        character
    };
    let guest = |name: &str, title: &str, other: &str, past: &[(&str, &str)]| {
        let id = |suffix: &str| format!("{}-guest-{suffix}", galaxy.galaxy_id);
        vec![
            with(&id("1"), name, title, false, past),
            with(&id("2"), other, "", false, &[]),
        ]
    };
    let players: Vec<(&str, Vec<ConsentedCharacter>)> = match galaxy.galaxy_id.as_str() {
        "lowlight" => vec![
            (
                MIRREN_ON_LOWLIGHT,
                vec![
                    with(
                        VOS,
                        "Mirren Vos",
                        "Master Musician",
                        true,
                        &[("Master Musician", "2025")],
                    ),
                    with(
                        SHADE,
                        "Shade",
                        "Smuggler",
                        false,
                        &[("Outran a customs patrol", "2024")],
                    ),
                ],
            ),
            (
                GUEST,
                guest(
                    "Tamsin Roe",
                    "Weaponsmith",
                    "Old Pike",
                    &[("Master Weaponsmith", "2025")],
                ),
            ),
        ],
        "tidewater" => vec![
            (
                MIRREN_ON_TIDEWATER,
                vec![with(
                    DANCER,
                    "Mirren",
                    "Dancer",
                    true,
                    &[("Founding member, The Long Table", "2026")],
                )],
            ),
            (
                SORREL_ON_TIDEWATER,
                vec![with(SORREL, "Sorrel Tane", "Image Designer", true, &[])],
            ),
            (
                GUEST,
                guest(
                    "Tamsin",
                    "Ranger",
                    "Pike",
                    &[("Mapped the dune sea", "2026")],
                ),
            ),
        ],
        "emberwake" => vec![(
            GUEST,
            guest(
                "Tam Ember",
                "Tailor",
                "Cinder",
                &[("First prize, spring runway", "2026-04")],
            ),
        )],
        _ => vec![(
            GUEST,
            guest(
                "Tamsin North",
                "Armorsmith",
                "Frost",
                &[("Master Armorsmith", "2024")],
            ),
        )],
    };
    players
        .into_iter()
        .fold(galaxy.clone(), |galaxy, (name, characters)| {
            galaxy.with_player(name, characters)
        })
}

/// The keys a verifier trusts, as the file that `sg-platform verify --trust` reads.
pub fn trust_file(keys: &[GalaxyKeys]) -> String {
    json!(keys).to_string()
}
