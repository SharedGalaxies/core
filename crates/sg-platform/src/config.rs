//! `platform.toml`: which galaxies, nodes and Shared Spaces the operator has admitted, and the
//! secrets that lie beside it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ed25519_dalek::{SigningKey, VerifyingKey};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sg_modules::{is_galaxy_id, AssetPackId, GalaxySupport, RequirementId};
use sg_platform_api::signed::{encode_public_key, parse_public_key, parse_signing_key};
use sg_platform_api::{Access, Galaxy, GalaxyPolicy, HistoryKey, PresenceKey};
use sg_space::AdapterTokenVerifier;

use crate::auth::{is_handle, random_bytes, random_token, TokenHash};
use crate::mail::EmailAddress;
use crate::tags;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub bind: String,
    /// Allows a `bind` address beyond loopback. Set this only when a TLS terminator is the one thing
    /// that can reach it: the Platform itself speaks plaintext HTTP.
    #[serde(default)]
    pub allow_non_loopback_plaintext: bool,
    /// Allows `http://127.0.0.1`, `http://[::1]`, and `http://localhost` stream manifest URLs in
    /// node heartbeats for local development and CI tests. Remote URLs remain strictly `https://`.
    #[serde(default)]
    pub allow_loopback_http_manifests: bool,
    /// Where browsers reach the Platform, such as `https://app.sharedgalaxies.org`.
    pub public_url: String,
    pub database: PathBuf,
    /// What adapter tokens and heartbeats must be addressed to.
    pub audience: String,
    /// One Ed25519 signing key per galaxy, `<galaxy_id>.key`, and the secret that each node shares
    /// with this Platform, `presence/<node_id>.key`.
    pub visit_key_dir: PathBuf,
    /// Without one, nobody can act as the Platform's operator over HTTP.
    #[serde(default)]
    pub admin_token_file: Option<PathBuf>,
    /// Providers that players can sign in with. Passkeys need no entry, and a galaxy says it with
    /// [`OAuthConfig::sign_in`].
    #[serde(default)]
    pub sign_in: Vec<SignInConfig>,
    /// Without it, nobody can sign in by email.
    #[serde(default)]
    pub email: Option<EmailConfig>,
    #[serde(default)]
    pub galaxies: Vec<GalaxyConfig>,
    #[serde(default)]
    pub nodes: Vec<NodeConfig>,
    #[serde(default)]
    pub spaces: Vec<SpaceConfig>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalaxyConfig {
    pub galaxy_id: String,
    pub name: String,
    /// `#rrggbb`
    pub color: String,
    pub status: GalaxyStatus,
    /// Verify its adapter tokens.
    #[serde(default)]
    pub adapter_public_keys: Vec<String>,
    /// Verify its History Attestations.
    #[serde(default)]
    pub history_public_keys: Vec<HistoryKey>,
    /// The Capabilities and Script Modules that it supports, until its adapter says otherwise.
    #[serde(default)]
    pub supports: BTreeSet<RequirementId>,
    /// The asset packs in its players' client files, until its adapter says otherwise.
    #[serde(default)]
    pub asset_packs: BTreeSet<AssetPackId>,
    /// What it does with a Shared Space that it has no rule for, until it chooses otherwise.
    #[serde(default)]
    pub policy: GalaxyPolicy,
    /// The galaxy's own tag names and the network tags they stand for.
    #[serde(default)]
    pub tag_aliases: BTreeMap<String, String>,
    /// Whether its game has a place to enter a Link Code.
    #[serde(default = "yes")]
    pub link_codes: bool,
    /// Without it, characters of this galaxy are linked in the game only.
    #[serde(default)]
    pub oauth: Option<OAuthConfig>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GalaxyStatus {
    Open,
    /// Its adapter tokens are refused and its links stop refreshing. What it vouched for stays.
    Closed,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OAuthConfig {
    pub client_id: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub characters_endpoint: String,
    /// Whether players can also sign in to the Platform with this galaxy. Whoever runs the galaxy
    /// can then sign in as each player who chose to.
    #[serde(default)]
    pub sign_in: bool,
}

/// A provider that speaks OAuth 2 and says who a player is. For `discord` and `google`, everything
/// but the client is known.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SignInConfig {
    /// Part of the callback's address and of every stored identity. It can never change.
    pub id: String,
    pub client_id: String,
    /// Left out for a provider that lets public clients in.
    pub client_secret_file: Option<PathBuf>,
    pub name: Option<String>,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    /// Answers with JSON about whoever the access token is for.
    pub identity_endpoint: Option<String>,
    pub scope: Option<String>,
    /// The field with the provider's own ID for the player, which must never change.
    pub subject_field: Option<String>,
    /// The field that the player recognises the account by.
    pub label_field: Option<String>,
    pub email_field: Option<String>,
    pub email_verified_field: Option<String>,
}

/// A [`SignInConfig`] with everything filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct ExternalProvider {
    pub id: String,
    pub name: String,
    pub client_id: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub identity_endpoint: String,
    pub scope: String,
    pub subject_field: String,
    pub label_field: String,
    pub email_field: String,
    pub email_verified_field: String,
}

/// ID, name, the three endpoints, scope, and the fields for ID, label, email and whether that is
/// verified.
const KNOWN_PROVIDERS: [[&str; 10]; 2] = [
    [
        "discord",
        "Discord",
        "https://discord.com/oauth2/authorize",
        "https://discord.com/api/oauth2/token",
        "https://discord.com/api/users/@me",
        "identify",
        "id",
        "username",
        "email",
        "verified",
    ],
    [
        "google",
        "Google",
        "https://accounts.google.com/o/oauth2/v2/auth",
        "https://oauth2.googleapis.com/token",
        "https://openidconnect.googleapis.com/v1/userinfo",
        "openid email",
        "sub",
        "email",
        "email",
        "email_verified",
    ],
];

impl SignInConfig {
    /// Fills in what is known about the provider.
    pub fn provider(&self) -> Result<ExternalProvider> {
        ensure!(
            (1..=32).contains(&self.id.len())
                && self
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
            "`id` may hold only `a-z`, `0-9` and `-`"
        );
        ensure!(!self.client_id.is_empty(), "`client_id` must not be empty");
        let known = KNOWN_PROVIDERS.iter().find(|known| known[0] == self.id);
        let field = |what: &str, own: &Option<String>, at: Option<usize>| -> Result<String> {
            let known = known.and_then(|known| Some(known[at?].to_owned()));
            let value = own.clone().or(known);
            value.with_context(|| format!("`{what}` is missing"))
        };
        let endpoint = |what: &str, own: &Option<String>, at: usize| -> Result<String> {
            let url = field(what, own, Some(at))?;
            secure_url(&url, "https").with_context(|| format!("`{what}`"))?;
            Ok(url)
        };
        Ok(ExternalProvider {
            id: self.id.clone(),
            name: field("name", &self.name, Some(1))?,
            client_id: self.client_id.clone(),
            authorization_endpoint: endpoint(
                "authorization_endpoint",
                &self.authorization_endpoint,
                2,
            )?,
            token_endpoint: endpoint("token_endpoint", &self.token_endpoint, 3)?,
            identity_endpoint: endpoint("identity_endpoint", &self.identity_endpoint, 4)?,
            scope: field("scope", &self.scope, Some(5))?,
            subject_field: field("subject_field", &self.subject_field, Some(6))?,
            label_field: field("label_field", &self.label_field, Some(7))?,
            // An address is nice to have, and nothing depends on it.
            email_field: field("email_field", &self.email_field, Some(8)).unwrap_or_default(),
            email_verified_field: field(
                "email_verified_field",
                &self.email_verified_field,
                Some(9),
            )
            .unwrap_or_default(),
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EmailConfig {
    /// `no-reply@example.org` or `Shared Galaxies <no-reply@example.org>`
    pub from: String,
    /// A program that takes a mail on standard input and its recipient as an argument.
    #[serde(default = "sendmail")]
    pub sendmail: PathBuf,
}

fn sendmail() -> PathBuf {
    "/usr/sbin/sendmail".into()
}

impl EmailConfig {
    /// Refuses a program that is not there. Players would count on a way in that lets nobody in.
    pub fn check_program(&self) -> Result<()> {
        let path = self.sendmail.display();
        let file = fs::metadata(&self.sendmail)
            .with_context(|| format!("`email.sendmail`: cannot find {path}"))?;
        #[cfg(unix)]
        let can_run = rustix::fs::access(&self.sendmail, rustix::fs::Access::EXEC_OK).is_ok();
        #[cfg(not(unix))]
        let can_run = true;
        ensure!(
            file.is_file() && can_run,
            "`email.sendmail`: {path} is not a program that this user can run"
        );
        Ok(())
    }

    fn check(&self) -> Result<()> {
        let address = match self.from.split_once('<') {
            Some((_, address)) => address.strip_suffix('>').unwrap_or_default(),
            None => &self.from,
        };
        ensure!(
            EmailAddress::parse(address).is_some()
                && self.from.is_ascii()
                && !self.from.contains(|c: char| c.is_ascii_control()),
            "`from` must be an address, or a name and `<address>`"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    pub node_id: String,
    pub gateway_url: String,
    /// Equals `node_audience` in that node's `shared-core.toml`.
    pub node_audience: String,
    /// Verify its heartbeats.
    pub public_keys: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpaceConfig {
    pub space_id: String,
    pub node_id: String,
    pub name: String,
    #[serde(default)]
    pub blurb: String,
    pub scene_id: String,
    /// A community slug.
    #[serde(default)]
    pub hosted_by: Option<String>,
    /// Handles that may add dates. Each means the first account that registered it. If that is
    /// deleted, nobody who registers the handle again may add any. After an upgrade from a version
    /// that kept no track of this, each needs `sg-platform bind-scheduler` once.
    #[serde(default)]
    pub schedulers: Vec<String>,
    pub opening: Opening,
    pub access: Access,
    /// Whether the website lists it. Terminals follow each galaxy's own choice instead.
    #[serde(default = "yes")]
    pub listed: bool,
    /// Up to 5, each a network tag or `<galaxy_id>/<tag>`.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl SpaceConfig {
    /// Whether everyone may know what it requires and which galaxies let their players in. Of a
    /// Space that is unlisted or for one guild, only its schedulers, that guild, the operator and
    /// each galaxy for itself may.
    pub fn is_public(&self) -> bool {
        self.listed && self.access == Access::Public
    }
}

fn yes() -> bool {
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Opening {
    /// Open whenever its node hosts it.
    Always,
    /// Open during its dates.
    Scheduled,
}

impl Config {
    /// Reads and checks a file. Relative paths in it start at the file's directory.
    pub fn from_file(path: &Path) -> Result<Self> {
        let raw =
            fs::read_to_string(path).with_context(|| format!("cannot read {}", path.display()))?;
        let mut config: Self =
            toml::from_str(&raw).with_context(|| format!("cannot parse {}", path.display()))?;
        // A program without a directory in its name would be looked for elsewhere.
        let path =
            std::path::absolute(path).with_context(|| format!("cannot find {}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new("/"));
        config.database = base.join(&config.database);
        config.visit_key_dir = base.join(&config.visit_key_dir);
        config.admin_token_file = config.admin_token_file.map(|file| base.join(file));
        for provider in &mut config.sign_in {
            let secret = provider.client_secret_file.take();
            provider.client_secret_file = secret.map(|file| base.join(file));
        }
        if let Some(email) = &mut config.email {
            email.sendmail = base.join(&email.sendmail);
        }
        config
            .check()
            .with_context(|| format!("{} is not usable", path.display()))?;
        Ok(config)
    }

    /// Refuses a configuration that would be unsafe or cannot work.
    pub fn check(&self) -> Result<()> {
        let bind: SocketAddr = self.bind.parse().context("`bind` must be `<ip>:<port>`")?;
        ensure!(
            bind.ip().is_loopback() || self.allow_non_loopback_plaintext,
            "`bind` is beyond loopback, where sessions would travel in plaintext. Put a TLS \
             terminator in front and set `allow_non_loopback_plaintext = true`."
        );
        let public_url = secure_url(&self.public_url, "https").context("`public_url`")?;
        ensure!(
            public_url.origin().ascii_serialization() == self.public_url,
            "`public_url` must be written as browsers do: `{}`",
            public_url.origin().ascii_serialization()
        );
        // An empty audience would switch the check of adapter tokens off.
        ensure!(!self.audience.is_empty(), "`audience` must not be empty");

        unique("id", self.sign_in.iter().map(|provider| &provider.id))?;
        for provider in &self.sign_in {
            provider
                .provider()
                .with_context(|| format!("sign-in provider `{}`", provider.id))?;
        }
        if let Some(email) = &self.email {
            email.check().context("`[email]`")?;
        }

        unique("galaxy_id", self.galaxies.iter().map(|g| &g.galaxy_id))?;
        for galaxy in &self.galaxies {
            galaxy
                .check()
                .with_context(|| format!("galaxy `{}`", galaxy.galaxy_id))?;
        }
        unique_ignore_ascii_case("node_id", self.nodes.iter().map(|n| &n.node_id))?;
        for node in &self.nodes {
            node.check()
                .with_context(|| format!("node `{}`", node.node_id))?;
        }
        unique("space_id", self.spaces.iter().map(|s| &s.space_id))?;
        for space in &self.spaces {
            ensure!(
                self.nodes.iter().any(|node| node.node_id == space.node_id),
                "Shared Space `{}` is on node `{}`, which is not listed",
                space.space_id,
                space.node_id
            );
            if let Some(handle) = space.schedulers.iter().find(|handle| !is_handle(handle)) {
                bail!(
                    "Shared Space `{}`: `{handle}` is not a handle",
                    space.space_id
                );
            }
            if let Err(error) = tags::resolve_many(&space.tags, None, self, &tags::network_tags()) {
                bail!(
                    "Shared Space `{}`: {}",
                    space.space_id,
                    error.into_api_error().detail.message
                );
            }
        }
        Ok(())
    }

    /// Every handle that may add dates to some Shared Space.
    pub fn schedulers(&self) -> BTreeSet<&str> {
        let handles = self.spaces.iter().flat_map(|space| &space.schedulers);
        handles.map(String::as_str).collect()
    }

    pub fn galaxy(&self, galaxy_id: &str) -> Option<&GalaxyConfig> {
        self.galaxies.iter().find(|g| g.galaxy_id == galaxy_id)
    }

    /// The provider with this ID, if players can sign in with it.
    pub fn sign_in_provider(&self, id: &str) -> Option<ExternalProvider> {
        let provider = self.sign_in.iter().find(|provider| provider.id == id)?;
        provider.provider().ok()
    }

    /// Whether browsers reach the Platform over TLS, which everything but loopback must.
    pub fn is_https(&self) -> bool {
        self.public_url.starts_with("https:")
    }

    /// Trusts each open galaxy's keys for tokens addressed to this Platform.
    pub fn adapter_token_verifier(&self) -> AdapterTokenVerifier {
        let mut verifier = AdapterTokenVerifier::empty().with_node_audience(&self.audience);
        for galaxy in self.galaxies.iter().filter(|galaxy| galaxy.is_open()) {
            for key in &galaxy.adapter_public_keys {
                if let Some(key) = parse_public_key(key) {
                    verifier.allow_issuer_for_origin(key, &galaxy.galaxy_id);
                }
            }
        }
        verifier
    }
}

impl GalaxyConfig {
    fn check(&self) -> Result<()> {
        // The ID is part of the callback's path and of a key file's name.
        ensure!(
            self.galaxy_id.len() <= 64 && is_galaxy_id(&self.galaxy_id),
            "`galaxy_id` may hold only `a-z`, `0-9`, `-` and `_`, and cannot be `sg`, `space`, \
             `community`, `client`, `server` or `shared`"
        );
        ensure!(
            self.color.len() == 7
                && self.color.starts_with('#')
                && self.color[1..].bytes().all(|b| b.is_ascii_hexdigit()),
            "`color` must be `#rrggbb`"
        );
        check_keys("adapter_public_keys", self.adapter_public_keys.iter())?;
        check_keys(
            "history_public_keys",
            self.history_public_keys.iter().map(|key| &key.key),
        )?;
        for pack in &self.asset_packs {
            AssetPackId::parse(pack.as_str())?;
        }
        if let Some(oauth) = &self.oauth {
            ensure!(!oauth.client_id.is_empty(), "`client_id` must not be empty");
            for (name, url) in [
                ("authorization_endpoint", &oauth.authorization_endpoint),
                ("token_endpoint", &oauth.token_endpoint),
                ("characters_endpoint", &oauth.characters_endpoint),
            ] {
                secure_url(url, "https").with_context(|| format!("`{name}`"))?;
            }
        }
        Ok(())
    }

    pub fn is_open(&self) -> bool {
        self.status == GalaxyStatus::Open
    }

    pub fn public(&self) -> Galaxy {
        Galaxy {
            galaxy_id: self.galaxy_id.clone(),
            name: self.name.clone(),
            color: self.color.clone(),
            open: self.is_open(),
            link_by_code: self.links_by_code(),
            link_by_website: self.login().is_some(),
            sign_in: self.login().is_some_and(|oauth| oauth.sign_in),
        }
    }

    /// Whether characters can be linked from inside the game now.
    pub fn links_by_code(&self) -> bool {
        self.is_open() && self.link_codes && !self.adapter_public_keys.is_empty()
    }

    /// Where the galaxy's website asks its players, while it is open.
    pub fn login(&self) -> Option<&OAuthConfig> {
        self.oauth.as_ref().filter(|_| self.is_open())
    }

    /// The keys that new History Attestations may be signed with.
    pub fn current_history_keys(&self) -> Vec<VerifyingKey> {
        self.history_public_keys
            .iter()
            .filter(|key| !key.retired)
            .filter_map(|key| parse_public_key(&key.key))
            .collect()
    }

    /// What the galaxy supports until its adapter says otherwise.
    pub fn support(&self) -> GalaxySupport {
        GalaxySupport {
            supports: self.supports.clone(),
            asset_packs: self.asset_packs.clone(),
        }
    }
}

impl NodeConfig {
    fn check(&self) -> Result<()> {
        // The ID is a key file's name.
        ensure!(
            self.node_id.len() <= 64
                && !self.node_id.starts_with('.')
                && self
                    .node_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "`node_id` may hold only letters, digits, `-`, `_` and `.`, and not start with `.`"
        );
        secure_url(&self.gateway_url, "wss").context("`gateway_url`")?;
        ensure!(
            !self.node_audience.is_empty(),
            "`node_audience` must not be empty"
        );
        check_keys("public_keys", self.public_keys.iter())
    }
}

fn unique<'a>(what: &str, ids: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        ensure!(!id.is_empty(), "a `{what}` is empty");
        ensure!(seen.insert(id), "`{what}` `{id}` is listed twice");
    }
    Ok(())
}

/// Like [`unique`], except that IDs which differ only in ASCII case also collide — for IDs that
/// name files, where a case-insensitive filesystem would map them to the same path.
fn unique_ignore_ascii_case<'a>(what: &str, ids: impl Iterator<Item = &'a String>) -> Result<()> {
    let mut seen = BTreeMap::new();
    for id in ids {
        ensure!(!id.is_empty(), "a `{what}` is empty");
        if let Some(other) = seen.insert(id.to_ascii_lowercase(), id.as_str()) {
            ensure!(other != id, "`{what}` `{id}` is listed twice");
            bail!("`{what}` `{id}` and `{other}` differ only in case");
        }
    }
    Ok(())
}

fn check_keys<'a>(what: &str, keys: impl Iterator<Item = &'a String>) -> Result<()> {
    for key in keys {
        ensure!(
            parse_public_key(key).is_some(),
            "`{what}`: `{key}` is not an Ed25519 public key in base64"
        );
    }
    Ok(())
}

/// Accepts `scheme`, which is one with TLS, and its plaintext form on this host only.
fn secure_url(text: &str, scheme: &str) -> Result<Url> {
    let url = Url::parse(text).with_context(|| format!("`{text}` is not a URL"))?;
    let plaintext = scheme.strip_suffix('s').unwrap_or(scheme);
    ensure!(
        url.scheme() == scheme
            || url.scheme() == plaintext && sg_platform_api::client::is_loopback(&url),
        "`{text}` must be `{scheme}://`, except on this host"
    );
    ensure!(
        url.username().is_empty() && url.password().is_none() && url.fragment().is_none(),
        "`{text}` must not hold credentials or a fragment"
    );
    Ok(url)
}

/// What the Platform signs and checks with. Nothing of it shows in `Debug`.
pub struct Secrets {
    visit_keys: BTreeMap<String, SigningKey>,
    /// By node ID.
    presence_keys: BTreeMap<String, PresenceKey>,
    admin_token: Option<TokenHash>,
    /// By the provider's ID.
    client_secrets: BTreeMap<String, String>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secrets(..)")
    }
}

impl Secrets {
    /// Reads the files the configuration names. A missing one, or one that others can read, is
    /// refused. Only a node's presence key can be missing: then its hosted nights do not count.
    pub fn load(config: &Config) -> Result<Self> {
        let mut visit_keys = BTreeMap::new();
        for galaxy in config.galaxies.iter().filter(|galaxy| galaxy.is_open()) {
            let path = visit_key_path(config, &galaxy.galaxy_id);
            let text = read_private(&path)?;
            let key = parse_signing_key(&text)
                .with_context(|| format!("{} holds no Ed25519 key", path.display()))?;
            visit_keys.insert(galaxy.galaxy_id.clone(), key);
        }
        let mut presence_keys = BTreeMap::new();
        for node in &config.nodes {
            let path = presence_key_path(config, &node.node_id);
            if !path.exists() {
                tracing::warn!(
                    node_id = node.node_id,
                    "no nights count on this node without a presence key, which `sg-platform init` \
                     creates"
                );
                continue;
            }
            let key = PresenceKey::parse(&read_private(&path)?)
                .with_context(|| format!("{} holds no presence key", path.display()))?;
            presence_keys.insert(node.node_id.clone(), key);
        }
        let admin_token = match &config.admin_token_file {
            Some(path) => {
                let token = read_private(path)?;
                ensure!(
                    token.trim().len() >= 32,
                    "{} is too short to be safe",
                    path.display()
                );
                Some(TokenHash::of(token.trim()))
            }
            None => None,
        };
        let mut client_secrets = BTreeMap::new();
        for provider in &config.sign_in {
            if let Some(path) = &provider.client_secret_file {
                let secret = read_private(path)?.trim().to_owned();
                ensure!(!secret.is_empty(), "{} is empty", path.display());
                client_secrets.insert(provider.id.clone(), secret);
            }
        }
        Ok(Self {
            visit_keys,
            presence_keys,
            admin_token,
            client_secrets,
        })
    }

    /// Fresh keys that live as long as this value, for tests and demos.
    pub fn ephemeral(config: &Config, admin_token: &str) -> Self {
        Self {
            visit_keys: config
                .galaxies
                .iter()
                .filter(|galaxy| galaxy.is_open())
                .map(|galaxy| (galaxy.galaxy_id.clone(), new_key()))
                .collect(),
            presence_keys: config
                .nodes
                .iter()
                .map(|node| (node.node_id.clone(), new_presence_key()))
                .collect(),
            admin_token: Some(TokenHash::of(admin_token)),
            client_secrets: BTreeMap::new(),
        }
    }

    /// What this Platform proves itself with at a sign-in provider.
    pub fn client_secret(&self, provider_id: &str) -> Option<&str> {
        self.client_secrets.get(provider_id).map(String::as_str)
    }

    pub fn set_client_secret(&mut self, provider_id: &str, secret: &str) {
        self.client_secrets
            .insert(provider_id.to_owned(), secret.to_owned());
    }

    /// The key that signs visit tokens for one galaxy. A closed galaxy has none.
    pub fn visit_key(&self, galaxy_id: &str) -> Option<&SigningKey> {
        self.visit_keys.get(galaxy_id)
    }

    /// The secret that this node marks its visitors with.
    pub fn presence_key(&self, node_id: &str) -> Option<&PresenceKey> {
        self.presence_keys.get(node_id)
    }

    pub fn is_admin_token(&self, token: &str) -> bool {
        self.admin_token == Some(TokenHash::of(token))
    }
}

/// Creates the missing files of [`Secrets::load`] and returns the `[visit_issuers]` block for each
/// node's `shared-core.toml`.
pub fn init(config: &Config) -> Result<String> {
    fs::create_dir_all(&config.visit_key_dir)
        .with_context(|| format!("cannot create {}", config.visit_key_dir.display()))?;
    for galaxy in config.galaxies.iter().filter(|galaxy| galaxy.is_open()) {
        let path = visit_key_path(config, &galaxy.galaxy_id);
        create_private(&path, || STANDARD.encode(new_key().as_bytes()))?;
    }
    for node in &config.nodes {
        let path = presence_key_path(config, &node.node_id);
        let directory = path.parent().expect("it is in a directory of its own");
        fs::create_dir_all(directory)
            .with_context(|| format!("cannot create {}", directory.display()))?;
        create_private(&path, || new_presence_key().encode())?;
    }
    if let Some(path) = &config.admin_token_file {
        create_private(path, random_token)?;
    }
    let secrets = Secrets::load(config)?;
    let mut block = String::from("[visit_issuers]\n");
    for (galaxy_id, key) in &secrets.visit_keys {
        let key = encode_public_key(&key.verifying_key());
        block.push_str(&format!("{galaxy_id} = [\"{key}\"]\n"));
    }
    Ok(block)
}

fn new_key() -> SigningKey {
    SigningKey::generate(&mut rand::rngs::OsRng)
}

fn new_presence_key() -> PresenceKey {
    PresenceKey::from_bytes(random_bytes())
}

/// In a directory of its own, since a node can have the ID of a galaxy.
fn presence_key_path(config: &Config, node_id: &str) -> PathBuf {
    let directory = config.visit_key_dir.join("presence");
    directory.join(format!("{node_id}.key"))
}

fn visit_key_path(config: &Config, galaxy_id: &str) -> PathBuf {
    config.visit_key_dir.join(format!("{galaxy_id}.key"))
}

/// Options for a file only this user can read.
pub(crate) fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

fn create_private(path: &Path, content: impl FnOnce() -> String) -> Result<()> {
    match private_file().write(true).create_new(true).open(path) {
        Ok(mut file) => writeln!(file, "{}", content())
            .and_then(|()| file.sync_all())
            .with_context(|| format!("cannot write {}", path.display())),
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error).with_context(|| format!("cannot create {}", path.display())),
    }
}

fn read_private(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| {
        format!(
            "cannot read {}. `sg-platform init` creates it, unless it is a sign-in provider's secret.",
            path.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = file.metadata()?.permissions().mode();
        ensure!(
            mode & 0o077 == 0,
            "{} can be read by others. Run `chmod 600` on it.",
            path.display()
        );
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(node_id: &str) -> NodeConfig {
        NodeConfig {
            node_id: node_id.into(),
            gateway_url: "wss://node.example.org/ws".into(),
            node_audience: "https://node.example.org".into(),
            public_keys: Vec::new(),
        }
    }

    fn config_with_nodes(nodes: Vec<NodeConfig>) -> Config {
        Config {
            bind: "127.0.0.1:7800".into(),
            allow_non_loopback_plaintext: false,
            allow_loopback_http_manifests: false,
            public_url: "https://platform.example.org".into(),
            database: PathBuf::from("platform.sqlite"),
            audience: "https://platform.example.org".into(),
            visit_key_dir: PathBuf::from("visit-keys"),
            admin_token_file: None,
            sign_in: Vec::new(),
            email: None,
            galaxies: Vec::new(),
            nodes,
            spaces: Vec::new(),
        }
    }

    #[test]
    fn an_asset_pack_of_a_galaxy_goes_by_its_current_name() {
        let check = |pack: &str| {
            let galaxy = format!(
                "galaxy_id = \"lowlight\"\nname = \"Lowlight\"\ncolor = \"#aabbcc\"\n\
                 status = \"open\"\nasset_packs = [\"{pack}\"]"
            );
            let galaxy = toml::from_str::<GalaxyConfig>(&galaxy).unwrap();
            let checked = galaxy.check();
            checked.map_err(|error| error.to_string())
        };
        assert_eq!(check("sg.shared.assets.classic_base.v1"), Ok(()));
        let old = check("content.classic_base.v1").unwrap_err();
        assert!(
            old.contains("it is `sg.shared.assets.classic_base.v1` now"),
            "{old}"
        );
        for wrong in ["wardrobe", "sg.server.assets.foo.v1"] {
            let error = check(wrong).unwrap_err();
            assert!(error.contains("is not an asset pack"), "{error}");
        }
    }

    #[test]
    fn a_provider_needs_only_what_is_not_known_about_it() {
        let read = |text: &str| toml::from_str::<SignInConfig>(text).unwrap().provider();
        let google = read("id = \"google\"\nclient_id = \"client\"").unwrap();
        assert_eq!(google.name, "Google");
        assert_eq!(google.subject_field, "sub");
        let github = "id = \"github\"\nclient_id = \"client\"\nname = \"GitHub\"\n\
            authorization_endpoint = \"https://github.com/login/oauth/authorize\"\n\
            token_endpoint = \"https://github.com/login/oauth/access_token\"\n\
            identity_endpoint = \"https://api.github.com/user\"\nscope = \"read:user\"\n\
            subject_field = \"id\"\nlabel_field = \"login\"";
        assert_eq!(read(github).unwrap().label_field, "login");
        for (text, missing) in [
            (
                github.replace("subject_field", "email_field"),
                "subject_field",
            ),
            (
                github.replace("https://api", "http://api"),
                "identity_endpoint",
            ),
            (github.replace("\"github\"", "\"../x\""), "`id`"),
            ("id = \"google\"".into(), "client_id"),
        ] {
            let error = format!("{:#}", read(&text).unwrap_err());
            assert!(error.contains(missing), "{error}");
        }
    }

    #[test]
    fn a_sender_is_an_address_with_or_without_a_name() {
        let check = |from: &str| {
            let email = EmailConfig {
                from: from.into(),
                sendmail: sendmail(),
            };
            email.check().is_ok()
        };
        assert!(check("no-reply@example.org"));
        assert!(check("Shared Galaxies <no-reply@example.org>"));
        assert!(!check("Shared Galaxies"));
        assert!(!check("x <no-reply@example.org>\nBcc: y@example.org"));
        assert!(!check("x\n<no-reply@example.org>"));
    }

    #[test]
    fn case_insensitive_duplicate_node_ids_are_refused() {
        let error = config_with_nodes(vec![node("Node-1"), node("node-1")])
            .check()
            .unwrap_err()
            .to_string();
        assert!(error.contains("`node_id`"), "{error}");
        assert!(error.contains("differ only in case"), "{error}");

        let exact = config_with_nodes(vec![node("node-1"), node("node-1")])
            .check()
            .unwrap_err()
            .to_string();
        assert!(exact.contains("listed twice"), "{exact}");

        assert!(config_with_nodes(vec![node("Node-1"), node("node-2")])
            .check()
            .is_ok());
    }
}
