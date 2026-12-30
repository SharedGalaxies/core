//! The contract of the Platform: what its HTTP API sends and receives, the records Origin Galaxies
//! and Shared Core nodes sign, and an HTTP client for both (feature `client`).
//!
//! Origin Adapters and Shared Core depend on this crate without linking the Platform's storage or
//! server. The Platform is optional: nothing here is needed for origin play or a running visit.

#[cfg(feature = "client")]
pub mod client;
#[cfg(feature = "client")]
mod entry_link;
pub mod hosting;
mod presence;
pub mod signed;
pub mod sui;
pub mod terminal;

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use sg_modules::{AssetPackId, ClientSupport, MissingSupport, RequirementId, SpaceRequirements};
use sg_proto::CharacterShell;

#[cfg(feature = "client")]
pub use entry_link::{EntryLink, LAUNCH_SCHEME};
pub use presence::PresenceKey;

/// A galaxy as pages draw it: a name, a colour and always the pennant shape.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Galaxy {
    pub galaxy_id: String,
    pub name: String,
    pub color: String,
    pub open: bool,
    /// Whether its players can link a character by entering a Link Code in the game.
    #[serde(default)]
    pub link_by_code: bool,
    /// Whether they can link characters on its website.
    #[serde(default)]
    pub link_by_website: bool,
    /// Whether they can sign in to the Platform with it.
    #[serde(default)]
    pub sign_in: bool,
}

/// `entertainers` for the whole network, or `lowlight/harbor-days` for one galaxy's own tag.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub id: String,
    pub label: String,
}

/// A person by their Passport. `handle` leads to one only if it is published.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersonRef {
    pub handle: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CommunityRef {
    pub slug: String,
    pub name: String,
}

/// Longest body of a request that the Platform reads.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// The same for a [`LinkClaim`], which can bring a character's whole signed history.
pub const MAX_CLAIM_BYTES: usize = 1024 * 1024;

// ---------------------------------------------------------------- Passport

/// What everyone sees. It has no field that hints at anything left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublicPassport {
    pub handle: String,
    pub display_name: String,
    /// The line above the name, such as "Entertainer".
    pub role: String,
    pub tagline: String,
    pub plays_as: Vec<String>,
    /// When they are around, in their own words.
    pub around: String,
    pub communities: Vec<CommunityRef>,
    pub characters: Vec<PublicCharacter>,
    /// A galaxy's own tag is here only while a character of that galaxy is.
    #[serde(default)]
    pub interests: Vec<Tag>,
    pub history: Vec<HistoryEntry>,
}

/// Someone who chose to be found, as `GET /api/v1/people` lists them. Like a [`PublicPassport`], it
/// has no field that hints at anything left out.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub person: PersonRef,
    /// Never empty.
    pub characters: Vec<PublicCharacter>,
    pub interests: Vec<Tag>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublicCharacter {
    pub shell_id: String,
    pub galaxy_id: String,
    pub name: String,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub entry_id: String,
    pub title: String,
    /// "2025", "2025-06" or "2025-06-14". Empty if undated.
    pub when: String,
    pub provenance: Provenance,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Provenance {
    /// Signed by an Origin Galaxy. The proof is at `/api/v1/attestations/{entry_id}`.
    Origin { galaxy_id: String },
    /// Recorded by the Platform from Shared Space events.
    SharedSpaces,
    /// The player's own words.
    SelfAuthored,
}

/// What the owner sees. Served only under `/api/v1/me`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnerPassport {
    /// Built by the same code as the public route, so the preview cannot drift from it.
    pub as_others_see_it: PublicPassport,
    pub published: bool,
    pub show_hosted: bool,
    /// Whether the owner agreed to be listed among people. Others see nothing of this choice while
    /// the Passport is not published or shows no character.
    #[serde(default)]
    pub discoverable: bool,
    /// Every interest the owner chose, also those that others do not see.
    #[serde(default)]
    pub interests: Vec<Tag>,
    pub characters: Vec<OwnedCharacter>,
    /// Characters that the owner unlinked. Nobody else sees them, and linking one again brings it
    /// back as it was.
    #[serde(default)]
    pub unlinked: Vec<OwnedCharacter>,
    /// The galaxies with linked characters.
    pub links: Vec<Link>,
    /// What happened to the links lately, the latest first.
    #[serde(default)]
    pub link_events: Vec<LinkEvent>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OwnedCharacter {
    pub character: PublicCharacter,
    pub public: bool,
    pub history: Vec<HistoryEntry>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub galaxy_id: String,
    /// When the first of its characters was linked.
    pub linked_at_unix: u64,
    /// When the galaxy last vouched for one of them.
    pub refreshed_at_unix: u64,
}

/// Something that happened to one of the owner's characters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkEvent {
    pub galaxy_id: String,
    pub name: String,
    /// `linked`, `unlinked`, `restored`, or `taken_over` by whoever proved that it is theirs now,
    /// which is all that is said about them.
    pub event: String,
    pub at_unix: u64,
}

// ------------------------------------------------- Origin integration API

/// An Origin Galaxy's answer at its `characters_endpoint`: only the characters the player ticked.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsentedCharacters {
    /// Opaque and stable for this player at this client. Not an account name or station ID.
    pub subject: String,
    pub characters: Vec<ConsentedCharacter>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ConsentedCharacter {
    pub shell: CharacterShell,
    #[serde(default)]
    pub origin_guild_id: Option<String>,
    /// Signed [`HistoryAttestation`]s, `sgha1.<claims>.<signature>`.
    #[serde(default)]
    pub history: Vec<String>,
}

/// Body of `POST /api/v1/origin/link-claim`: somebody entered a Link Code in the game. The galaxy
/// answers for this character being the one they are playing.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkClaim {
    /// As it was typed. Case, spaces and hyphens do not matter.
    pub code: String,
    pub canonical_character_id: String,
    pub display_name: String,
    /// The template of their species, such as `object/creature/player/shared_twilek_female.iff`.
    #[serde(default, alias = "species", skip_serializing_if = "String::is_empty")]
    pub species_template: String,
    /// The line under the name, such as their profession.
    #[serde(
        default,
        alias = "profession",
        skip_serializing_if = "String::is_empty"
    )]
    pub title: String,
    /// Everything else about how they look, if the galaxy has it at hand. The fields above win.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<CharacterShell>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_guild_id: Option<String>,
    /// Signed [`HistoryAttestation`]s, `sgha1.<claims>.<signature>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<String>,
}

/// Leaves out the code, which is a credential until it is used.
impl fmt::Debug for LinkClaim {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkClaim").finish_non_exhaustive()
    }
}

/// Answer of `POST /api/v1/origin/link-claim`. It says nothing about the Platform Account.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LinkClaimed {
    pub canonical_character_id: String,
    /// What the game can tell the player.
    pub message: String,
}

/// One thing an Origin Galaxy vouches for about one of its characters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryAttestation {
    /// Unique within the galaxy. A higher `revision` of the same record replaces it.
    pub record_id: String,
    pub revision: u32,
    pub origin_galaxy_id: String,
    pub canonical_character_id: String,
    pub character_name: String,
    pub title: String,
    pub when: String,
    pub issued_at_unix: u64,
}

// ------------------------------------------------------------- Communities

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    pub slug: String,
    pub name: String,
    pub blurb: String,
    pub tags: Vec<Tag>,
    pub posted_by: PersonRef,
    pub detail: ListingDetail,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ListingDetail {
    Guild {
        chapters: Vec<Chapter>,
    },
    Discord {
        invite_url: String,
        members: Option<u32>,
        /// The galaxies that whoever posted it says it is about.
        #[serde(default)]
        galaxies: Vec<String>,
        /// The galaxies that say themselves that the invite leads to their community.
        confirmed_by: Vec<String>,
    },
    Playgroup {
        galaxies: Vec<String>,
        cadence: String,
        next_sessions: Vec<u64>,
    },
    /// No galaxies means any galaxy.
    LookingFor {
        galaxies: Vec<String>,
        expires_at_unix: u64,
    },
}

/// A chapter its Origin Galaxy has confirmed. `members` is the galaxy's own count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Chapter {
    pub galaxy_id: String,
    pub name: String,
    pub members: u32,
}

/// A guild member who chose to be listed, through a public Character Shell.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RosterEntry {
    pub person: PersonRef,
    pub character: PublicCharacter,
}

// ----------------------------------------------------------------- Holonet

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Story {
    pub story_id: String,
    /// `None` is the network itself.
    pub galaxy_id: Option<String>,
    pub section: Section,
    pub headline: String,
    pub summary: String,
    pub link: Option<String>,
    pub published_at_unix: u64,
    pub tags: Vec<Tag>,
    pub community: Option<CommunityRef>,
    /// Set for a Shared Space story, which can then be entered or set as a reminder.
    pub space_id: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    SharedSpace,
    GalaxyNews,
    Guild,
    PlayerCity,
}

/// Something to follow. `Space` and `Community` can also be a reminder.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Target {
    Tag(String),
    Galaxy(String),
    Community(String),
    Space(String),
}

// ----------------------------------------------------------- Shared Spaces

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpaceRow {
    pub space_id: String,
    pub name: String,
    pub blurb: String,
    pub scene_id: String,
    pub hosted_by: Option<CommunityRef>,
    pub access: Access,
    pub status: SpaceStatus,
    /// When the Space opened, while it is open. It stays the same until the Space has closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at_unix: Option<u64>,
    /// Whether the galaxy named in the query can enter. Absent without one, and for a Space that is
    /// unlisted or for one guild, unless that galaxy itself asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<EntryVerdict>,
    /// Whether a creator made it on the website. It has no dates then, so there is nothing to be
    /// reminded of.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub by_creator: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Access {
    Public,
    Guild { slug: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpaceStatus {
    /// Which galaxies are present, without a count for each: one visitor from a small galaxy is a
    /// person.
    Open {
        visitors: u32,
        max_visitors: u32,
        galaxies: BTreeSet<String>,
    },
    Scheduled {
        event_id: String,
        starts_at_unix: u64,
        ends_at_unix: u64,
    },
    Offline,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EntryVerdict {
    CanEnter,
    /// The galaxy has these asset packs, but the Space pins files that only a client can prove.
    DependsOnClient {
        asset_packs: Vec<AssetPackId>,
    },
    /// The galaxy does not support everything that the Space requires. `client` holds what each
    /// player's client would have to have as well.
    Unsupported {
        galaxy: MissingSupport,
        client: MissingSupport,
    },
    /// Its players enter to watch. To take part, the galaxy and each player's client would need this.
    SpectatorOnly {
        galaxy: MissingSupport,
        client: MissingSupport,
    },
    /// The galaxy does not let its players into this Shared Space.
    NotApproved,
    /// The Space has not run yet, so nobody knows what it requires.
    Unknown,
}

/// What a galaxy does with a Shared Space that it has no [`Rule`] for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultPolicy {
    /// Yes, unless the galaxy blocks the Space.
    DefaultAllow,
    /// No, unless the galaxy allows the Space.
    DefaultDeny,
}

/// The two choices that each galaxy makes on its own. Which Spaces the website lists is neither:
/// that is up to the Platform's operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GalaxyPolicy {
    /// Whether its players may enter.
    #[serde(default = "GalaxyPolicy::entry_default")]
    pub entry: DefaultPolicy,
    /// Whether its terminals show a Space that its players may enter.
    #[serde(default = "GalaxyPolicy::terminal_default")]
    pub terminal: DefaultPolicy,
}

impl GalaxyPolicy {
    fn entry_default() -> DefaultPolicy {
        DefaultPolicy::DefaultDeny
    }

    fn terminal_default() -> DefaultPolicy {
        DefaultPolicy::DefaultAllow
    }
}

impl Default for GalaxyPolicy {
    fn default() -> Self {
        Self {
            entry: Self::entry_default(),
            terminal: Self::terminal_default(),
        }
    }
}

/// What a galaxy decided about one Shared Space, whatever its [`DefaultPolicy`] is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rule {
    Allow,
    Block,
}

/// Body of `PUT /api/v1/origin/spaces/{space_id}/entry` and `.../terminal`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleChoice {
    pub rule: Rule,
}

/// What a Shared Space requires, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementNames {
    /// Capabilities and Script Modules.
    pub requirements: Vec<RequirementId>,
    pub asset_packs: Vec<AssetPackId>,
    /// Those that it uses for the visitors who have them, and needs of nobody.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<RequirementId>,
    /// What it takes instead of `requirements` to watch. Absent if the Space has no spectators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectators: Option<Vec<RequirementId>>,
}

impl From<&SpaceRequirements> for RequirementNames {
    fn from(required: &SpaceRequirements) -> Self {
        Self {
            requirements: required.requires.iter().cloned().collect(),
            asset_packs: required
                .asset_packs
                .iter()
                .map(|pack| pack.id.clone())
                .collect(),
            optional: required.optional.keys().cloned().collect(),
            spectators: (required.spectators.as_ref())
                .map(|requires| requires.iter().cloned().collect()),
        }
    }
}

/// Answer of `GET /api/v1/spaces/{space_id}/galaxies`, for whoever makes the Space. A Space that is
/// unlisted or for one guild is unknown there to everyone but its schedulers, the operator, and members
/// of that guild whose galaxy confirmed it within the last hour.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SpaceReach {
    /// Absent until the Space has run once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<RequirementNames>,
    /// Every open galaxy.
    pub galaxies: Vec<GalaxyReach>,
}

/// How a Shared Space stands with one galaxy.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GalaxyReach {
    pub galaxy_id: String,
    /// Whether the galaxy lets its players in, apart from what it supports.
    pub allowed: bool,
    /// What the galaxy supports, apart from what it allows. Never [`EntryVerdict::NotApproved`].
    pub support: EntryVerdict,
}

/// One entry of `GET /api/v1/origin/spaces`: a Shared Space as the owner of a galaxy decides on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OriginSpace {
    pub space_id: String,
    pub name: String,
    /// Absent until the Space has run once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<RequirementNames>,
    /// Whether the galaxy lets its players in, by its rule or else by its policy.
    pub allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_rule: Option<Rule>,
    /// Whether the galaxy lets its terminals show it, by its rule or else by its policy. They never
    /// show one that its players may not enter.
    pub on_terminals: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_rule: Option<Rule>,
    /// What the galaxy supports, apart from what it allows. Never [`EntryVerdict::NotApproved`].
    pub support: EntryVerdict,
}

/// What a Shared Core node hosts right now. Signed as `sgnh1.<claims>.<signature>`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeHeartbeat {
    pub node_id: String,
    /// The Platform it is addressed to.
    pub audience: String,
    /// Random for each start of the node. `seq` rises within it.
    pub boot_id: String,
    pub seq: u64,
    pub sent_at_unix: u64,
    pub spaces: Vec<HostedSpace>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostedSpace {
    pub space_id: String,
    pub scene_id: String,
    pub visitors: u32,
    pub max_visitors: u32,
    pub galaxies: BTreeSet<String>,
    pub requirements: SpaceRequirements,
    /// The [`PresenceKey::mark`]s of the visitors, which tell the Platform whether a character that
    /// it already knows is in the room. A node without a [`PresenceKey`] leaves this out, and then no
    /// hosted night is counted.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub present: BTreeSet<String>,
}

/// Most [`PresenceKey::mark`]s that a heartbeat carries, so that it stays well within what the Platform
/// reads. A room whose marks do not fit is reported without any.
pub const MAX_PRESENCE_MARKS: usize = 1000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VisitRequest {
    pub canonical_character_id: String,
    /// The character's guild at home, for guild-only Spaces. The galaxy vouches for it.
    #[serde(default)]
    pub origin_guild_id: Option<String>,
    /// What this player's client supports. Without it, the client is one that knows
    /// `sg.shared.capability.spatial.v1` only, streams nothing and has its galaxy's files in no
    /// known version.
    #[serde(default)]
    pub client: Option<ClientSupport>,
}

/// Permission to enter once. Its `Debug` hides the token.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct VisitGrant {
    pub space_id: String,
    pub gateway_url: String,
    pub node_audience: String,
    pub visit_token: String,
    pub expires_at_unix: u64,
}

impl fmt::Debug for VisitGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VisitGrant")
            .field("space_id", &self.space_id)
            .field("gateway_url", &self.gateway_url)
            .field("node_audience", &self.node_audience)
            .field("visit_token", &"..")
            .field("expires_at_unix", &self.expires_at_unix)
            .finish()
    }
}

/// Body of `POST /api/v1/nodes/{node_id}/heartbeat`: a sealed [`NodeHeartbeat`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeartbeatReport {
    pub heartbeat: String,
}

// ----------------------------------------------------------------- Proofs

/// Answer of `GET /api/v1/attestations/{entry_id}`: what a galaxy signed, exactly as it signed it.
/// `claims` is a reading aid. Whoever checks the proof opens `signed` with a key of their own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AttestationProof {
    pub entry_id: String,
    /// `sgha1.<claims>.<signature>`
    pub signed: String,
    /// The key that signed it, in base64.
    pub public_key: String,
    pub claims: HistoryAttestation,
}

/// One galaxy in the answer of `GET /api/v1/galaxies/keys`, closed ones included. A saved copy is
/// the trust file of `sg-platform verify`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GalaxyKeys {
    pub galaxy_id: String,
    pub history_public_keys: Vec<HistoryKey>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryKey {
    /// An Ed25519 public key in base64.
    pub key: String,
    /// A retired key verifies what the Platform already holds. Nothing new is accepted with it.
    #[serde(default)]
    pub retired: bool,
}

// -------------------------------------------------------- Lists and errors

/// Longest list the Platform returns at once.
pub const MAX_PAGE: u32 = 50;

/// Response header of a list that has more: the value for `before` in the next request.
pub const NEXT_PAGE_HEADER: &str = "sg-next-before";

#[derive(Clone, Debug, PartialEq)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Set if there is more.
    pub next: Option<String>,
}

/// Body of every error the Platform answers with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: ErrorDetail,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorDetail {
    /// Stable, for programs.
    pub code: String,
    /// For people. May change.
    pub message: String,
    /// What a program needs beyond the code, such as the missing requirements.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl fmt::Display for ErrorDetail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "`{}`: {}", self.code, self.message)?;
        let is_empty = |details: &serde_json::Value| match details {
            serde_json::Value::Null => true,
            serde_json::Value::String(text) => text.is_empty(),
            serde_json::Value::Array(list) => list.is_empty(),
            serde_json::Value::Object(fields) => fields.is_empty(),
            _ => false,
        };
        match self.details.as_ref().filter(|details| !is_empty(details)) {
            Some(details) => write!(f, " ({details})"),
            None => Ok(()),
        }
    }
}

/// Why a call to the Platform brought no answer. Holds no credential.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum ClientError {
    #[error("the Platform URL must be `https://`, or `http://` on this host, without a path")]
    InvalidUrl,
    #[error("the Platform cannot be reached")]
    Unreachable,
    #[error("the Platform refused with {status} {error}")]
    Refused { status: u16, error: ErrorDetail },
    #[error("the Platform's answer cannot be read")]
    Unreadable,
}

// ------------------------------------------- What the surfaces ask of each other

/// Storage failed. The text is for the operator's log and never leaves the Platform.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("storage failed: {0}")]
pub struct StoreError(pub String);

/// Shared Spaces as the other surfaces see them.
pub trait SpaceDirectory: Send + Sync {
    /// The Spaces that the website lists. Like every read that is not for a galaxy itself, it says
    /// nothing about the way into one that is not open to everyone.
    fn rows(&self, galaxy_id: Option<&str>, now_unix: u64) -> Result<Vec<SpaceRow>, StoreError>;
    /// The Spaces that the galaxy lets its terminals show, listed on the website or not. Only the
    /// galaxy itself may see them all.
    fn terminal_rows(&self, galaxy_id: &str, now_unix: u64) -> Result<Vec<SpaceRow>, StoreError>;
    /// Those of the [`terminal_rows`](Self::terminal_rows) that everyone may see.
    fn terminal_preview(&self, galaxy_id: &str, now_unix: u64)
        -> Result<Vec<SpaceRow>, StoreError>;
    /// One Space, listed anywhere or not.
    fn row(
        &self,
        space_id: &str,
        galaxy_id: Option<&str>,
        now_unix: u64,
    ) -> Result<Option<SpaceRow>, StoreError>;
    fn next_date(&self, space_id: &str, now_unix: u64) -> Result<Option<u64>, StoreError>;
    fn nights_hosted(&self, account_id: &str) -> Result<u32, StoreError>;
}

/// Public listings and stories, newest first, for the in-game windows.
pub trait DirectoryReader: Send + Sync {
    fn listings(&self, tag: Option<&str>, limit: u32) -> Result<Vec<Listing>, StoreError>;
    fn stories(&self, limit: u32, now_unix: u64) -> Result<Vec<Story>, StoreError>;
}

pub trait ChapterDirectory: Send + Sync {
    /// Whether this guild is a confirmed chapter of `slug` on `galaxy_id`.
    fn is_chapter(
        &self,
        slug: &str,
        galaxy_id: &str,
        origin_guild_id: &str,
    ) -> Result<bool, StoreError>;
}
