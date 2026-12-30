//! Directory domain types, URL/cursor helpers, Holonet feed assembly and lead story selection.

use std::cmp::Ordering;
use std::fmt;
use std::str::FromStr;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sg_platform_api::{
    Listing, Section, SpaceDirectory, SpaceRow, SpaceStatus, StoreError, Story, Tag, Target,
};

use crate::config::Config;
use crate::store::{HiddenKind, Store};
use crate::tags;
use crate::text::to_line;

/// Shared Space stories appear when the Space is open or starts within 24 hours.
pub const SHARED_SPACE_WINDOW_SECS: u64 = 24 * 60 * 60;

/// Notices (`LookingFor`) expire 30 days after creation.
pub const NOTICE_TTL_SECS: u64 = 30 * 24 * 60 * 60;

/// Maximum open `LookingFor` notices per account.
pub const MAX_OPEN_NOTICES: u32 = 10;

/// Maximum scheduled dates stored on a Playgroup.
pub const MAX_PLAYGROUP_SESSIONS: usize = 12;

pub const MAX_HEADLINE_CHARS: usize = 120;
pub const MAX_SUMMARY_CHARS: usize = 280;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListingKind {
    Guild,
    Discord,
    Playgroup,
    LookingFor,
}

impl ListingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Guild => "guild",
            Self::Discord => "discord",
            Self::Playgroup => "playgroup",
            Self::LookingFor => "looking_for",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "guild" => Some(Self::Guild),
            "discord" => Some(Self::Discord),
            "playgroup" => Some(Self::Playgroup),
            "looking_for" => Some(Self::LookingFor),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewListing {
    pub slug: String,
    pub explicit_slug: bool,
    pub owner_account_id: String,
    pub name: String,
    pub blurb: String,
    pub tags: Vec<Tag>,
    pub detail: NewListingDetail,
}

#[derive(Clone, Debug, PartialEq)]
pub enum NewListingDetail {
    Guild,
    Discord {
        invite_url: String,
        members: Option<u32>,
        /// What the listing says it is about, which no galaxy has confirmed.
        galaxies: Vec<String>,
    },
    Playgroup {
        galaxies: Vec<String>,
        cadence: String,
        next_sessions: Vec<u64>,
    },
    LookingFor {
        galaxies: Vec<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListingEdit {
    pub name: Option<String>,
    pub blurb: Option<String>,
    pub tags: Option<Vec<Tag>>,
    pub invite_url: Option<String>,
    pub members: Option<Option<u32>>,
    pub galaxies: Option<Vec<String>>,
    pub cadence: Option<String>,
    pub next_sessions: Option<Vec<u64>>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ListingFilter {
    pub tag: Option<String>,
    pub galaxy: Option<String>,
    pub kind: Option<ListingKind>,
    pub q: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CreateListingOutcome {
    Created(Listing),
    SlugTaken,
    NoticesFull,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EditListingOutcome {
    Updated(Listing),
    NotFound,
    NotOwner,
    InvalidFieldForKind(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeleteOutcome {
    Deleted,
    NotFound,
    NotOwner,
}

/// A guild's chapter claim waiting for its Origin Galaxy to confirm. It names the guild alone: who
/// owns it on the Platform is not the galaxy's to know.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChapterClaim {
    pub slug: String,
    pub guild_name: String,
    pub chapter_name: String,
    pub galaxy_id: String,
    pub claimed_at_unix: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClaimChapterOutcome {
    Claimed(ChapterClaim),
    NotFound,
    NotOwner,
    NotAGuild,
    AlreadyExists,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ConfirmChapter {
    pub origin_guild_id: String,
    pub members: u32,
    pub name: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmDiscordOutcome {
    Confirmed,
    NotFound,
    NotADiscord,
    /// The listing has another invite than the one the galaxy reviewed.
    InviteChanged,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MembershipUpdate {
    pub shell_id: Option<String>,
    pub on_roster: bool,
    pub on_passport: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MembershipOutcome {
    Saved,
    ListingNotFound,
    ShellNotFound,
    NotAGuild,
    NotAGuildMember,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ReplyOutcome {
    Sent(String),
    NotFound,
    NotANotice,
    AlreadyReplied,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewStory {
    pub galaxy_id: String,
    pub section: Section,
    pub headline: String,
    pub summary: String,
    pub link: Option<String>,
    pub tags: Vec<Tag>,
    pub community_slug: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum OriginStoryOutcome {
    Created(Story),
    Updated(Story),
    NotOwner,
    CommunityNotFound,
    NoConfirmedChapter,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GuildStoryOutcome {
    Created(Story),
    NotFound,
    NotOwner,
    NotAGuild,
    NoConfirmedChapter,
}

/// A stored Holonet story together with its monotonic `seq` for cursor pagination.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredStoryRow {
    pub seq: i64,
    pub story: Story,
}

/// Where a stored story is in the feed: when it was published, then its `seq`.
pub type StoryKey = (u64, i64);

/// An empty field does not filter.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StoryFilter {
    pub tag: Option<String>,
    pub galaxy: Option<String>,
    pub community: Option<String>,
}

/// Answer of `GET /api/v1/me/holonet`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PersonalFeed {
    pub follows: Vec<Target>,
    pub lead: Option<Story>,
    pub stories: Vec<Story>,
}

/// One dynamic Shared Space story derived from [`SpaceRow`] at read time.
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceStory {
    pub space_id: String,
    pub story: Story,
    pub state: SpaceStoryState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceStoryState {
    Open { visitors: u32 },
    Scheduled { starts_at_unix: u64 },
}

impl SpaceStory {
    /// Its place among the Spaces that can lead a personal feed, lowest first, or `None` if it
    /// cannot: a followed one that is open, then a followed one that opens soon, then any open one.
    /// The busiest or the soonest wins.
    fn lead_rank(&self, follows: &[Target]) -> Option<(u8, u64, &str)> {
        let followed = follows
            .iter()
            .any(|target| matches!(target, Target::Space(id) if *id == self.space_id));
        let (step, order) = match (self.state, followed) {
            (SpaceStoryState::Open { visitors }, true) => (1, u64::from(u32::MAX - visitors)),
            (SpaceStoryState::Scheduled { starts_at_unix }, true) => (2, starts_at_unix),
            (SpaceStoryState::Open { visitors }, false) => (3, u64::from(u32::MAX - visitors)),
            (SpaceStoryState::Scheduled { .. }, false) => return None,
        };
        Some((step, order, &self.space_id))
    }

    fn entry(&self) -> FeedEntry {
        FeedEntry {
            cursor: StoryCursor {
                published_at_unix: self.story.published_at_unix,
                kind_rank: SPACE_RANK,
                seq: 0,
                story_id: self.story.story_id.clone(),
            },
            story: self.story.clone(),
        }
    }
}

/// An opaque cursor for a list in the order of `key`. `list` keeps those of different lists apart.
pub fn encode_cursor(list: &str, key: impl std::fmt::Display) -> String {
    URL_SAFE_NO_PAD.encode(format!("{list}:{key}"))
}

pub fn decode_cursor(list: &str, raw: &str) -> Option<String> {
    let text = String::from_utf8(URL_SAFE_NO_PAD.decode(raw).ok()?).ok()?;
    let key = text.strip_prefix(list)?.strip_prefix(':')?;
    Some(key.to_owned())
}

/// Total-order key for Holonet feed items (sorted descending).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StoryCursor {
    pub published_at_unix: u64,
    /// [`SPACE_RANK`] or [`STORED_RANK`].
    pub kind_rank: u8,
    pub seq: i64,
    pub story_id: String,
}

impl StoryCursor {
    pub fn encode(&self) -> String {
        encode_cursor("h", self)
    }

    pub fn decode(raw: &str) -> Option<Self> {
        decode_cursor("h", raw)?.parse().ok()
    }

    /// The key that every stored story after this cursor is before.
    fn before_stored(&self) -> StoryKey {
        let seq = match self.kind_rank.cmp(&STORED_RANK) {
            Ordering::Greater => i64::MAX,
            Ordering::Equal => self.seq,
            Ordering::Less => i64::MIN,
        };
        (self.published_at_unix, seq)
    }
}

impl fmt::Display for StoryCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}:{}:{}:{}",
            self.published_at_unix, self.kind_rank, self.seq, self.story_id
        )
    }
}

impl FromStr for StoryCursor {
    type Err = ();

    fn from_str(key: &str) -> Result<Self, ()> {
        let (published_at, rest) = key.split_once(':').ok_or(())?;
        let (kind_rank, rest) = rest.split_once(':').ok_or(())?;
        let (seq, story_id) = rest.split_once(':').ok_or(())?;
        // Nothing is published later than the storage can hold.
        let published_at: i64 = published_at.parse().map_err(|_| ())?;
        Ok(Self {
            published_at_unix: published_at.try_into().map_err(|_| ())?,
            kind_rank: kind_rank.parse().map_err(|_| ())?,
            seq: seq.parse().map_err(|_| ())?,
            story_id: story_id.to_owned(),
        })
    }
}

/// Where a page of a personal feed ended. It keeps the lead story that the first page chose, since
/// another one can come to lead while the player reads on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalCursor {
    pub lead: StoryCursor,
    pub last: StoryCursor,
}

impl fmt::Display for PersonalCursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let keys = [self.lead.to_string(), self.last.to_string()];
        write!(f, "{}", serde_json::json!(keys))
    }
}

impl FromStr for PersonalCursor {
    type Err = ();

    fn from_str(text: &str) -> Result<Self, ()> {
        let [lead, last]: [String; 2] = serde_json::from_str(text).map_err(|_| ())?;
        Ok(Self {
            lead: lead.parse()?,
            last: last.parse()?,
        })
    }
}

const SPACE_RANK: u8 = 2;
const STORED_RANK: u8 = 1;

/// Whether `slug` is a valid community slug (`3..=48` chars of `a-z`, `0-9`, `-`, bounded by
/// letters/digits).
pub fn is_slug(text: &str) -> bool {
    let bytes = text.as_bytes();
    (3..=48).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Derives a slug from a human title (`"The Long Table"` -> `"the-long-table"`).
pub fn slugify(name: &str) -> Option<String> {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !slug.is_empty() && !last_dash {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.len() < 3 {
        return None;
    }
    Some(slug)
}

/// Whether `id` is a valid origin story ID (`1..=64` ASCII alnum/`-`/`_`, not starting with
/// `space:`).
pub fn is_story_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with("space:")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Strictly validates a Discord invite URL: only `https://discord.gg/<code>` or
/// `https://discord.com/invite/<code>`, with no credentials, ports, query, fragment or lookalike
/// hosts.
pub fn validate_discord_invite(raw: &str) -> Result<String, &'static str> {
    const MSG: &str =
        "The invite URL must be `https://discord.gg/<code>` or `https://discord.com/invite/<code>`.";
    if raw.is_empty() || raw.trim() != raw || raw.chars().any(char::is_control) {
        return Err(MSG);
    }
    // Check raw scheme and authority directly so explicit default ports (`:443`) and trailing dots
    // cannot slip past URL normalization.
    let after_scheme = raw.strip_prefix("https://").ok_or(MSG)?;
    let (raw_authority, raw_path) = after_scheme.split_once('/').ok_or(MSG)?;
    if raw_authority.contains('@') || raw_authority.contains(':') || raw_authority.ends_with('.') {
        return Err(MSG);
    }
    let url = Url::parse(raw).map_err(|_| MSG)?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(MSG);
    }
    let host = url.host_str().ok_or(MSG)?;
    if !raw_authority.eq_ignore_ascii_case(host) {
        return Err(MSG);
    }
    let code = match host {
        "discord.gg" => {
            if raw_path.contains('/') {
                return Err(MSG);
            }
            raw_path
        }
        "discord.com" => {
            let code = raw_path.strip_prefix("invite/").ok_or(MSG)?;
            if code.contains('/') {
                return Err(MSG);
            }
            code
        }
        _ => return Err(MSG),
    };
    if !(1..=64).contains(&code.len())
        || !code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(MSG);
    }
    Ok(match host {
        "discord.gg" => format!("https://discord.gg/{code}"),
        "discord.com" => format!("https://discord.com/invite/{code}"),
        _ => unreachable!(),
    })
}

/// Validates a story link: must be `https://` with a host and no credentials or control characters.
pub fn validate_https_url(raw: &str) -> Result<String, &'static str> {
    const MSG: &str = "The link must be an `https://` address.";
    if raw.is_empty() || raw.len() > 2048 || raw.trim() != raw || raw.chars().any(char::is_control)
    {
        return Err(MSG);
    }
    let url = Url::parse(raw).map_err(|_| MSG)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(MSG);
    }
    Ok(raw.to_owned())
}

/// Puts Holonet feeds together from stored stories and the Shared Spaces at `now`.
pub struct FeedReader<'a> {
    pub store: &'a dyn Store,
    pub spaces: &'a dyn SpaceDirectory,
    pub config: &'a Config,
    pub now: u64,
}

impl FeedReader<'_> {
    /// One page of what `filter` lets through, and the cursor of the next one.
    pub fn public(
        &self,
        filter: &StoryFilter,
        limit: u32,
        before: Option<&StoryCursor>,
    ) -> Result<(Vec<Story>, Option<String>), StoreError> {
        let mut entries = self.stored(StoredFrom::Filter(filter), before, limit + 1)?;
        let derived = self.space_stories()?;
        entries.extend(space_entries(&derived, before, |story| {
            matches_filter(story, filter)
        }));
        let (stories, next) = first_page(entries, limit);
        Ok((stories, next.map(|last| last.encode())))
    }

    /// One page of what the player follows, or of everything if that is nothing, and the cursor of
    /// the next one. The first page chooses the lead story: a Shared Space that
    /// [`SpaceStory::lead_rank`] admits, or else the newest story. It stays the lead of the pages
    /// after that one, for as long as it is news, and is among the stories of none.
    pub fn personal(
        &self,
        account_id: &str,
        limit: u32,
        before: Option<&PersonalCursor>,
    ) -> Result<(PersonalFeed, Option<PersonalCursor>), StoreError> {
        let follows = self.store.list_follows(account_id)?;
        let everything = StoryFilter::default();
        let stored_from = if follows.is_empty() {
            StoredFrom::Filter(&everything)
        } else {
            StoredFrom::Follows(&follows)
        };
        let derived = self.space_stories()?;
        let from = |before, limit| -> Result<Vec<FeedEntry>, StoreError> {
            let mut entries = self.stored(stored_from, before, limit)?;
            entries.extend(space_entries(&derived, before, |story| {
                follows.is_empty() || follows.iter().any(|target| follows_story(target, story))
            }));
            entries.sort_by(|a, b| b.cursor.cmp(&a.cursor));
            Ok(entries)
        };
        // One more for the lead, and one that says whether there is a next page.
        let mut entries = from(before.map(|before| &before.last), limit + 2)?;
        let (lead_key, lead) = match before {
            Some(PersonalCursor { lead, .. }) => {
                (Some(lead.clone()), self.find(lead, stored_from, &derived)?)
            }
            None => pick_lead(&derived, &follows)
                .map(SpaceStory::entry)
                .or_else(|| entries.first().cloned())
                .map(|entry| (entry.cursor, entry.story))
                .unzip(),
        };
        if let Some(lead) = &lead_key {
            entries.retain(|entry| entry.story.story_id != lead.story_id);
        }
        let (stories, last) = first_page(entries, limit);
        let next = lead_key
            .zip(last)
            .map(|(lead, last)| PersonalCursor { lead, last });
        let feed = PersonalFeed {
            follows,
            lead,
            stories,
        };
        Ok((feed, next))
    }

    /// The story with this key, if it still is in the feed.
    fn find(
        &self,
        key: &StoryCursor,
        stored_from: StoredFrom,
        derived: &[SpaceStory],
    ) -> Result<Option<Story>, StoreError> {
        let is_it = |story: &Story| story.story_id == key.story_id;
        if key.kind_rank == SPACE_RANK {
            let mut spaces = derived.iter().map(|space| &space.story);
            return Ok(spaces.find(|story| is_it(story)).cloned());
        }
        let just_after = StoryCursor {
            seq: key.seq.saturating_add(1),
            ..key.clone()
        };
        let mut newest = self.stored(stored_from, Some(&just_after), 1)?;
        Ok(newest
            .pop()
            .map(|entry| entry.story)
            .filter(|story| is_it(story)))
    }

    fn stored(
        &self,
        from: StoredFrom,
        before: Option<&StoryCursor>,
        limit: u32,
    ) -> Result<Vec<FeedEntry>, StoreError> {
        let before = before.map(StoryCursor::before_stored);
        let rows = match from {
            StoredFrom::Filter(filter) => self.store.public_stories(filter, before, limit)?,
            StoredFrom::Follows(follows) => self.store.followed_stories(follows, before, limit)?,
        };
        let entries = rows
            .into_iter()
            .map(|StoredStoryRow { seq, story }| FeedEntry {
                cursor: StoryCursor {
                    published_at_unix: story.published_at_unix,
                    kind_rank: STORED_RANK,
                    seq,
                    story_id: story.story_id.clone(),
                },
                story,
            });
        Ok(entries.collect())
    }

    /// The Shared Spaces that are open or start within 24 hours, as stories.
    fn space_stories(&self) -> Result<Vec<SpaceStory>, StoreError> {
        let rows = self.spaces.rows(None, self.now)?;
        let newsworthy: Vec<(&SpaceRow, SpaceStory)> = rows
            .iter()
            .filter_map(|row| Some((row, space_story(row, self.now)?)))
            .collect();
        if newsworthy.is_empty() {
            return Ok(Vec::new());
        }
        let stories = newsworthy.iter().map(|(_, story)| &*story.story.story_id);
        let hidden_stories = self.store.hidden(HiddenKind::Story, &stories.collect())?;
        let events = newsworthy.iter().filter_map(|(row, _)| event_id(row));
        let hidden_events = self.store.hidden(HiddenKind::Event, &events.collect())?;
        let hosts = newsworthy
            .iter()
            .filter_map(|(row, _)| row.hosted_by.as_ref());
        let host_tags = self
            .store
            .community_tags(&hosts.map(|host| host.slug.as_str()).collect())?;
        let network_tags = self.store.network_tags()?;
        Ok(newsworthy
            .into_iter()
            .filter(|(row, story)| {
                !hidden_stories.contains(&story.story.story_id)
                    && event_id(row).is_none_or(|id| !hidden_events.contains(id))
            })
            .map(|(row, mut story)| {
                story.story.tags = self.configured_tags(&row.space_id, &network_tags);
                if story.story.tags.is_empty() {
                    let host = row.hosted_by.as_ref();
                    story.story.tags = host
                        .and_then(|host| host_tags.get(&host.slug))
                        .cloned()
                        .unwrap_or_default();
                }
                story
            })
            .collect())
    }

    fn configured_tags(&self, space_id: &str, network_tags: &[Tag]) -> Vec<Tag> {
        let mut spaces = self.config.spaces.iter();
        let space = spaces.find(|space| space.space_id == space_id);
        // `Config::check` has refused the ones that do not resolve.
        space
            .and_then(|space| tags::resolve_many(&space.tags, None, self.config, network_tags).ok())
            .unwrap_or_default()
    }
}

/// Which stored stories a feed takes.
#[derive(Clone, Copy)]
enum StoredFrom<'a> {
    Filter(&'a StoryFilter),
    Follows(&'a [Target]),
}

/// A Shared Space as a story, without its tags, if it is open or starts within 24 hours.
fn space_story(row: &SpaceRow, now: u64) -> Option<SpaceStory> {
    let (occasion, headline, published_at_unix, state) = match &row.status {
        SpaceStatus::Open { visitors, .. } => (
            "open",
            format!("{} is open now", row.name),
            row.opened_at_unix.unwrap_or(now),
            SpaceStoryState::Open {
                visitors: *visitors,
            },
        ),
        SpaceStatus::Scheduled {
            event_id,
            starts_at_unix,
            ..
        } if *starts_at_unix > now
            && *starts_at_unix <= now.saturating_add(SHARED_SPACE_WINDOW_SECS) =>
        {
            (
                event_id.as_str(),
                format!("{} opens soon", row.name),
                starts_at_unix.saturating_sub(SHARED_SPACE_WINDOW_SECS),
                SpaceStoryState::Scheduled {
                    starts_at_unix: *starts_at_unix,
                },
            )
        }
        SpaceStatus::Scheduled { .. } | SpaceStatus::Offline => return None,
    };
    Some(SpaceStory {
        space_id: row.space_id.clone(),
        story: Story {
            story_id: format!("space:{}:{occasion}", row.space_id),
            galaxy_id: None,
            section: Section::SharedSpace,
            headline: to_line(&headline, MAX_HEADLINE_CHARS),
            summary: to_line(&row.blurb, MAX_SUMMARY_CHARS),
            link: None,
            published_at_unix,
            tags: Vec::new(),
            community: row.hosted_by.clone(),
            space_id: Some(row.space_id.clone()),
        },
        state,
    })
}

fn event_id(row: &SpaceRow) -> Option<&str> {
    match &row.status {
        SpaceStatus::Scheduled { event_id, .. } => Some(event_id),
        SpaceStatus::Open { .. } | SpaceStatus::Offline => None,
    }
}

fn pick_lead<'a>(spaces: &'a [SpaceStory], follows: &[Target]) -> Option<&'a SpaceStory> {
    let ranked = spaces
        .iter()
        .filter_map(|space| Some((space.lead_rank(follows)?, space)));
    ranked.min_by_key(|(rank, _)| *rank).map(|(_, space)| space)
}

#[derive(Clone, Debug)]
struct FeedEntry {
    cursor: StoryCursor,
    story: Story,
}

fn space_entries(
    spaces: &[SpaceStory],
    before: Option<&StoryCursor>,
    fits: impl Fn(&Story) -> bool,
) -> Vec<FeedEntry> {
    let fitting = spaces.iter().filter(|space| fits(&space.story));
    fitting
        .map(SpaceStory::entry)
        .filter(|entry| before.is_none_or(|before| entry.cursor < *before))
        .collect()
}

fn matches_filter(story: &Story, filter: &StoryFilter) -> bool {
    let StoryFilter {
        tag,
        galaxy,
        community,
    } = filter;
    let slug = story.community.as_ref().map(|community| &community.slug);
    tag.as_ref()
        .is_none_or(|id| story.tags.iter().any(|tag| tag.id == *id))
        && (galaxy.is_none() || *galaxy == story.galaxy_id)
        && (community.is_none() || community.as_ref() == slug)
}

fn follows_story(target: &Target, story: &Story) -> bool {
    match target {
        Target::Tag(id) => story.tags.iter().any(|tag| tag.id == *id),
        Target::Galaxy(id) => story.galaxy_id.as_ref() == Some(id),
        Target::Community(slug) => story.community.as_ref().is_some_and(|c| c.slug == *slug),
        Target::Space(id) => story.space_id.as_ref() == Some(id),
    }
}

/// The newest `limit` of `entries`, and the cursor of the last one if there are more.
fn first_page(mut entries: Vec<FeedEntry>, limit: u32) -> (Vec<Story>, Option<StoryCursor>) {
    let limit = limit as usize;
    entries.sort_by(|a, b| b.cursor.cmp(&a.cursor));
    let has_more = entries.len() > limit;
    entries.truncate(limit);
    let last = entries.last().filter(|_| has_more);
    let next = last.map(|entry| entry.cursor.clone());
    (entries.into_iter().map(|entry| entry.story).collect(), next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_invite_validation_accepts_only_the_two_forms() {
        for ok in [
            "https://discord.gg/abc123",
            "https://discord.gg/A_b-9",
            "https://discord.com/invite/abc123",
            "https://discord.com/invite/cantina-crawl_2027",
        ] {
            assert_eq!(validate_discord_invite(ok).as_deref(), Ok(ok), "{ok}");
        }
        for bad in [
            "http://discord.gg/abc",
            "http://discord.com/invite/abc",
            "https://user:pass@discord.gg/abc",
            "https://user@discord.gg/abc",
            "https://discord.gg:443/abc",
            "https://discord.gg:8443/abc",
            "https://discord.com:443/invite/abc",
            "https://discord.gg.example.org/abc",
            "https://evil.discord.gg/abc",
            "https://discord.gg./abc",
            "https://discordapp.com/invite/abc",
            "https://discord.com/abc",
            "https://discord.gg/",
            "https://discord.com/invite/",
            "https://discord.gg/abc/def",
            "https://discord.gg/abc?x=1",
            "https://discord.gg/abc#frag",
            "https://discord.gg/abc%20def",
            "javascript:alert(1)",
        ] {
            assert!(validate_discord_invite(bad).is_err(), "should fail: {bad}");
        }
    }

    #[test]
    fn story_link_requires_https_without_credentials() {
        assert!(validate_https_url("https://lowlight.example/news/1").is_ok());
        assert!(validate_https_url("http://lowlight.example/news/1").is_err());
        assert!(validate_https_url("javascript:alert(1)").is_err());
        assert!(validate_https_url("https://user:pass@lowlight.example/news").is_err());
    }

    #[test]
    fn a_shared_space_leads_by_what_the_player_follows() {
        let space = |id: &str, state| SpaceStory {
            space_id: id.into(),
            story: Story {
                story_id: format!("space:{id}"),
                galaxy_id: None,
                section: Section::SharedSpace,
                headline: id.into(),
                summary: String::new(),
                link: None,
                published_at_unix: 1000,
                tags: Vec::new(),
                community: None,
                space_id: Some(id.into()),
            },
            state,
        };
        let open = |id, visitors| space(id, SpaceStoryState::Open { visitors });
        let soon = |id, starts_at_unix| space(id, SpaceStoryState::Scheduled { starts_at_unix });
        let spaces = [
            open("busy", 20),
            open("quiet", 5),
            open("quieter", 4),
            soon("later", 9000),
            soon("sooner", 5000),
        ];
        let lead = |spaces: &[SpaceStory], follows: &[&str]| {
            let follows: Vec<Target> = follows
                .iter()
                .map(|id| Target::Space((*id).into()))
                .collect();
            pick_lead(spaces, &follows).map(|space| space.space_id.clone())
        };
        // A followed one that is open, before any that opens soon, and before a busier one.
        let followed = ["sooner", "quieter", "quiet"];
        assert_eq!(lead(&spaces, &followed).as_deref(), Some("quiet"));
        // A followed one that opens soon, before others that are open.
        assert_eq!(
            lead(&spaces, &["later", "sooner"]).as_deref(),
            Some("sooner")
        );
        // Any that is open.
        assert_eq!(lead(&spaces, &[]).as_deref(), Some("busy"));
        assert_eq!(lead(&spaces[3..], &[]), None);
    }

    #[test]
    fn a_cursor_reads_back_and_belongs_to_one_list() {
        let cursor = StoryCursor {
            published_at_unix: 1_800_000_000,
            kind_rank: SPACE_RANK,
            seq: 0,
            story_id: "space:cantina:open".into(),
        };
        assert_eq!(StoryCursor::decode(&cursor.encode()), Some(cursor.clone()));
        let personal = PersonalCursor {
            lead: StoryCursor {
                story_id: "space:an \"odd\", room:open".into(),
                ..cursor.clone()
            },
            last: cursor,
        };
        assert_eq!(personal.to_string().parse(), Ok(personal));
        assert_eq!(StoryCursor::decode(&encode_cursor("s", 7)), None);
        for published_at in [u64::MAX, i64::MAX as u64 + 1] {
            let raw = encode_cursor("h", format!("{published_at}:1:1:x"));
            assert_eq!(StoryCursor::decode(&raw), None);
        }
    }
}
