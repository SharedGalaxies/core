//! In-game windows drawn from the Platform's public data.
//!
//! Everything here is pure: no network and no clock. People and galaxies write most of the text, and
//! the client reads some characters as commands, so each piece of it is cleaned on its way in.

use serde::Deserialize;
use sg_modules::{AssetPackId, EntryRejection, MissingSupport, RequirementId};
use sg_proto::{SuiKind, SuiOpen};

use crate::{
    Access, ClientError, EntryVerdict, Galaxy, Listing, ListingDetail, Section, SpaceRow,
    SpaceStatus, Story, Tag,
};

/// Shared Core counts the windows of a visit from 1, and the client reads an ID as an `i32`. From
/// here on, IDs are the terminal's.
pub const FIRST_WINDOW_ID: u32 = 0x4000_0000;
/// Rows of one window, not counting `More...`.
pub const MAX_ROWS: usize = 20;
/// Longest name in a row or a title.
pub const MAX_ROW_CHARS: usize = 48;
/// Longest text of a window with details.
pub const MAX_DETAIL_CHARS: usize = 1000;
/// Longest text that people write into the bracketed part of a row.
const MAX_NOTE_CHARS: usize = 24;
/// Longest address that is shown. A cut one would lead nowhere, so a longer one is left out.
const MAX_LINK_CHARS: usize = 200;
/// Room for the requirements and asset packs that one window names. The sentences around them fit in
/// the rest of [`MAX_DETAIL_CHARS`].
const MAX_IDS_CHARS: usize = 720;
/// How many chapters or galaxies are named before the rest are counted.
const MAX_NAMED: usize = 6;

const MORE: &str = "More...";
const UNAVAILABLE: &str = "The network directory is not available right now.";

/// A window and what each of its rows leads to.
#[derive(Clone, Debug, PartialEq)]
pub struct Window {
    pub open: SuiOpen,
    pub rows: Vec<RowAction>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowAction {
    Tab(String),
    Listing(String),
    Story(String),
    Space(String),
    More,
}

// ------------------------------------------------------------------- Lists

/// The first window of the Community directory.
pub fn community_tabs(tags: &[Tag]) -> Window {
    let rows = tags.iter().map(|tag| {
        let label = clean(&tag.label, MAX_ROW_CHARS);
        (label, RowAction::Tab(tag.id.clone()))
    });
    list(
        "Community directory",
        "Choose what you are looking for.",
        ["Close", "Open"],
        rows,
        false,
        "The Community directory is empty.",
    )
}

pub fn communities(tab: &Tag, galaxies: &[Galaxy], listings: &[Listing], more: bool) -> Window {
    let rows = listings.iter().map(|listing| {
        let note = match &listing.detail {
            ListingDetail::Guild { chapters } => {
                format!("Guild, {}", count(chapters.len(), "galaxy", "galaxies"))
            }
            ListingDetail::Discord { members, .. } => members.map_or_else(
                || "Discord".to_owned(),
                |members| format!("Discord, {}", count(members as usize, "member", "members")),
            ),
            ListingDetail::Playgroup {
                cadence,
                galaxies: on,
                ..
            } => {
                let cadence = clean(cadence, MAX_NOTE_CHARS);
                let detail = match &on[..] {
                    _ if !cadence.is_empty() => cadence,
                    [only] => galaxy_name(galaxies, only),
                    several => count(several.len(), "galaxy", "galaxies"),
                };
                format!("Playgroup, {detail}")
            }
            ListingDetail::LookingFor { galaxies: on, .. } => match &on[..] {
                [] => "Looking for, any galaxy".to_owned(),
                [only] => format!("Looking for, {}", galaxy_name(galaxies, only)),
                several => format!("Looking for, {} galaxies", several.len()),
            },
        };
        (
            row(&listing.name, &note),
            RowAction::Listing(listing.slug.clone()),
        )
    });
    let label = clean(&tab.label, MAX_NOTE_CHARS);
    list(
        &format!("Community directory: {label}"),
        "Communities from every galaxy on the network.",
        ["Close", "Inspect"],
        rows,
        more,
        "Nothing is listed here yet.",
    )
}

pub fn holonet(galaxies: &[Galaxy], stories: &[Story], more: bool) -> Window {
    let rows = stories.iter().map(|story| {
        (
            row(&story.headline, &source(galaxies, story)),
            RowAction::Story(story.story_id.clone()),
        )
    });
    list(
        "Holonet",
        "News from every galaxy on the network.",
        ["Close", "Read"],
        rows,
        more,
        "There is no news yet.",
    )
}

/// Shows only Spaces that the galaxy's players may be able to enter. Without a verdict, as for a
/// page that asks for no galaxy, it shows them all. Those that the galaxy lets its players into but
/// lacks something for are named, so that nobody has to wonder where they are.
pub fn spaces(rows: &[SpaceRow], now_unix: u64, more: bool) -> Window {
    let lacking = rows.iter().filter(|space| is_lacking(space));
    let lacking: Vec<_> = lacking
        .map(|space| clean(&space.name, MAX_ROW_CHARS))
        .collect();
    let left_out = match lacking.len() {
        0 => String::new(),
        all => {
            let mut names = lacking;
            names.truncate(MAX_NAMED);
            if all > MAX_NAMED {
                names.push(format!("{} more", all - MAX_NAMED));
            }
            let names = names.join(", ");
            format!("\n\nNot listed, because your galaxy lacks something they need: {names}")
        }
    };
    let rows = rows.iter().filter(|space| may_enter(space)).map(|space| {
        let note = match &space.status {
            SpaceStatus::Open { visitors, .. } => format!("{visitors} here"),
            SpaceStatus::Scheduled { starts_at_unix, .. } => until(*starts_at_unix, now_unix),
            SpaceStatus::Offline => "not open".to_owned(),
        };
        (
            row(&space.name, &note),
            RowAction::Space(space.space_id.clone()),
        )
    });
    list(
        "Shared Spaces terminal",
        &format!("Rooms where players of several galaxies meet.{left_out}"),
        ["Cancel", "Enter"],
        rows,
        more,
        &format!("No Shared Space is open to your galaxy.{left_out}"),
    )
}

/// Whether the asking galaxy's players can enter, as far as anyone but their client can say.
pub fn may_enter(space: &SpaceRow) -> bool {
    matches!(
        space.entry,
        None | Some(
            EntryVerdict::CanEnter
                | EntryVerdict::DependsOnClient { .. }
                | EntryVerdict::SpectatorOnly { .. }
                | EntryVerdict::Unknown
        )
    )
}

/// Whether the asking galaxy lets its players in, and they cannot enter because it lacks something.
pub(crate) fn is_lacking(space: &SpaceRow) -> bool {
    matches!(space.entry, Some(EntryVerdict::Unsupported { .. }))
}

// ----------------------------------------------------------------- Details

pub fn listing_details(listing: &Listing, galaxies: &[Galaxy], now_unix: u64) -> SuiOpen {
    let mut facts = Vec::new();
    match &listing.detail {
        ListingDetail::Guild { chapters } => {
            facts.push(format!(
                "Guild in {}",
                count(chapters.len(), "galaxy", "galaxies")
            ));
            facts.extend(chapters.iter().take(MAX_NAMED).map(|chapter| {
                format!(
                    "{}: {}, {}",
                    galaxy_name(galaxies, &chapter.galaxy_id),
                    clean(&chapter.name, MAX_ROW_CHARS),
                    count(chapter.members as usize, "member", "members")
                )
            }));
        }
        ListingDetail::Discord {
            invite_url,
            members,
            galaxies: on,
            confirmed_by,
        } => {
            facts.push(members.map_or_else(
                || "Discord".to_owned(),
                |members| format!("Discord, {}", count(members as usize, "member", "members")),
            ));
            // The client cannot open links, so the player types this one.
            facts.extend(link(invite_url).map(|link| format!("Invite: {link}")));
            if !on.is_empty() {
                facts.push(format!("Listed for {}", names(galaxies, on)));
            }
            if !confirmed_by.is_empty() {
                facts.push(format!("Confirmed by {}", names(galaxies, confirmed_by)));
            }
        }
        ListingDetail::Playgroup {
            galaxies: on,
            cadence,
            next_sessions,
        } => {
            facts.push(format!("Playgroup on {}", names(galaxies, on)));
            let cadence = clean(cadence, MAX_ROW_CHARS);
            if !cadence.is_empty() {
                facts.push(format!("Meets: {cadence}"));
            }
            let next = next_sessions.iter().filter(|at| **at > now_unix).min();
            facts.extend(next.map(|at| format!("Next session {}", until(*at, now_unix))));
        }
        ListingDetail::LookingFor { galaxies: on, .. } => {
            facts.push(format!("Looking for, on {}", names(galaxies, on)));
        }
    }
    facts.push(format!(
        "Posted by {}",
        clean(&listing.posted_by.name, MAX_ROW_CHARS)
    ));
    details(&listing.name, &listing.blurb, &facts)
}

pub fn story_details(story: &Story, galaxies: &[Galaxy]) -> SuiOpen {
    let section = match story.section {
        Section::SharedSpace => "Shared Spaces",
        Section::GalaxyNews => "Galaxy news",
        Section::Guild => "Guilds",
        Section::PlayerCity => "Player cities",
    };
    let mut facts = vec![format!("{section}, {}", source(galaxies, story))];
    if let Some(community) = &story.community {
        facts.push(format!("From {}", clean(&community.name, MAX_ROW_CHARS)));
    }
    let more = story.link.as_deref().and_then(link);
    facts.extend(more.map(|link| format!("More at {link}")));
    details(&story.headline, &story.summary, &facts)
}

pub fn space_details(space: &SpaceRow, now_unix: u64) -> SuiOpen {
    let mut facts = Vec::new();
    match &space.status {
        SpaceStatus::Open {
            visitors,
            max_visitors,
            ..
        } => facts.push(format!("Open now, {visitors} of {max_visitors} here")),
        SpaceStatus::Scheduled { starts_at_unix, .. } => facts.push(format!(
            "Not open yet. It opens {}.",
            until(*starts_at_unix, now_unix)
        )),
        SpaceStatus::Offline => facts.push("Not open, and no date is set.".to_owned()),
    }
    if let Some(host) = &space.hosted_by {
        facts.push(format!("Hosted by {}", clean(&host.name, MAX_ROW_CHARS)));
    }
    if matches!(space.access, Access::Guild { .. }) {
        facts.push("Only for members of the guild that holds it".to_owned());
    }
    if let Some(EntryVerdict::DependsOnClient { asset_packs }) = &space.entry {
        let packs = named(asset_packs.iter().map(AssetPackId::as_str), MAX_IDS_CHARS);
        facts.push(format!(
            "Install these as a mod if your client does not have the right version: {packs}"
        ));
    }
    if let Some(EntryVerdict::SpectatorOnly { galaxy, client }) = &space.entry {
        let missing = [galaxy, client].into_iter().find(|side| !side.is_empty());
        facts.push(format!(
            "You can come and watch. Taking part needs {}",
            missing.map_or_else(String::new, |side| all_of(side, MAX_IDS_CHARS))
        ));
    }
    details(&space.name, &space.blurb, &facts)
}

/// A window that only says something.
pub fn message(title: &str, text: &str) -> SuiOpen {
    window(
        SuiKind::MessageBox,
        clean(title, MAX_ROW_CHARS),
        clean(text, MAX_DETAIL_CHARS),
        ["", "OK"],
    )
}

/// Tells a player why the Platform gave no answer, or no visit token.
pub fn refusal(title: &str, error: &ClientError, now_unix: u64) -> SuiOpen {
    let ClientError::Refused { error, .. } = error else {
        return message(title, UNAVAILABLE);
    };
    let details = error.details.as_ref();
    let text = match error.code.as_str() {
        "unknown_space" => "This Shared Space is not on the network any more.".to_owned(),
        "space_not_approved" => {
            "Your galaxy does not let its players into this Shared Space.".to_owned()
        }
        "guild_members_only" => {
            "This Shared Space is only for members of the guild that holds it.".to_owned()
        }
        "space_full" => "This Shared Space is full right now. Try again in a while.".to_owned(),
        "space_waking" => {
            "This Shared Space is being made ready. Try again in a few seconds.".to_owned()
        }
        "hosting_full" => {
            "Too many Shared Spaces are open right now. Try again in a while.".to_owned()
        }
        "space_not_open" => details
            .and_then(|details| details["starts_at_unix"].as_u64())
            .map_or_else(
                || "This Shared Space is not open right now.".to_owned(),
                |at| {
                    let opens = until(at, now_unix);
                    format!("This Shared Space is not open right now. It opens {opens}.")
                },
            ),
        "requirements_missing" => {
            let rejection = details.and_then(|details| EntryRejection::deserialize(details).ok());
            lacking(&rejection.unwrap_or_default())
        }
        _ => UNAVAILABLE.to_owned(),
    };
    message(title, &text)
}

// ------------------------------------------------------------------- Parts

/// What is missing, and whether it is up to the player or their galaxy.
fn lacking(rejection: &EntryRejection) -> String {
    let EntryRejection { galaxy, client } = rejection;
    let lists = [
        !galaxy.is_empty(),
        !client.requirements.is_empty(),
        !client.asset_packs.is_empty(),
    ];
    let room = MAX_IDS_CHARS / lists.iter().filter(|list| **list).count().max(1);
    let mut text = Vec::new();
    if !galaxy.is_empty() {
        text.push(format!(
            "Your galaxy does not support what this Shared Space needs: {}.",
            all_of(galaxy, room)
        ));
    }
    if !client.requirements.is_empty() {
        let missing = named(client.requirements.iter().map(RequirementId::as_str), room);
        text.push(format!("Your game client is too old for {missing}."));
    }
    if !client.asset_packs.is_empty() {
        let missing = named(client.asset_packs.iter().map(AssetPackId::as_str), room);
        text.push(format!(
            "Your game client does not have these files, or not in the right version: {missing}. \
             Install them as a mod and restart the game before you enter."
        ));
    }
    if text.is_empty() {
        text.push("Your galaxy or your client lacks what this Shared Space needs.".to_owned());
    }
    text.join(" ")
}

fn all_of(missing: &MissingSupport, room: usize) -> String {
    let requirements = missing.requirements.iter().map(RequirementId::as_str);
    let asset_packs = missing.asset_packs.iter().map(AssetPackId::as_str);
    named(requirements.chain(asset_packs), room)
}

/// As many of the IDs as fit in `room` characters, and how many more there are. An ID ends in its
/// version, so none is ever cut.
fn named<'a>(ids: impl Iterator<Item = &'a str>, room: usize) -> String {
    let (mut names, mut left, mut more) = (Vec::new(), room, 0);
    for id in ids {
        let id = clean(id, usize::MAX);
        match left.checked_sub(id.chars().count() + ", ".len()) {
            Some(rest) => {
                left = rest;
                names.push(id);
            }
            None => more += 1,
        }
    }
    if more > 0 {
        names.push(if names.is_empty() {
            format!("{more} with a name too long to show")
        } else {
            format!("{more} more")
        });
    }
    names.join(", ")
}

/// Lists hold one string per row, so the right-hand column becomes a bracket.
fn row(name: &str, note: &str) -> String {
    format!("{}  [{note}]", clean(name, MAX_ROW_CHARS))
}

fn list(
    title: &str,
    prompt: &str,
    buttons: [&str; 2],
    rows: impl Iterator<Item = (String, RowAction)>,
    more: bool,
    empty: &str,
) -> Window {
    let mut rows = rows.peekable();
    if rows.peek().is_none() && !more {
        return Window {
            open: message(title, empty),
            rows: Vec::new(),
        };
    }
    let (mut items, mut actions): (Vec<String>, Vec<RowAction>) =
        rows.by_ref().take(MAX_ROWS).unzip();
    if more || rows.next().is_some() {
        items.push(MORE.to_owned());
        actions.push(RowAction::More);
    }
    Window {
        open: SuiOpen {
            items,
            ..window(
                SuiKind::ListBox,
                title.to_owned(),
                prompt.to_owned(),
                buttons,
            )
        },
        rows: actions,
    }
}

/// The facts are always there in full. What people wrote gets the room that is left.
fn details(title: &str, text: &str, facts: &[String]) -> SuiOpen {
    let facts = cut(&facts.join("\n"), MAX_DETAIL_CHARS);
    let room = MAX_DETAIL_CHARS.saturating_sub(facts.chars().count() + 2);
    let text = clean(text, room);
    let prompt = if text.is_empty() {
        facts
    } else {
        format!("{text}\n\n{facts}")
    };
    let title = clean(title, MAX_ROW_CHARS);
    window(SuiKind::MessageBox, title, prompt, ["", "Back"])
}

/// `buttons` are cancel and OK. An empty label hides its button.
fn window(kind: SuiKind, title: String, prompt: String, buttons: [&str; 2]) -> SuiOpen {
    SuiOpen {
        sui_id: FIRST_WINDOW_ID,
        kind: kind.into(),
        title,
        prompt,
        items: Vec::new(),
        max_input_length: 0,
        ok_label: buttons[1].to_owned(),
        cancel_label: buttons[0].to_owned(),
    }
}

fn source(galaxies: &[Galaxy], story: &Story) -> String {
    story.galaxy_id.as_deref().map_or_else(
        || "Network".to_owned(),
        |galaxy_id| galaxy_name(galaxies, galaxy_id),
    )
}

/// A galaxy that is not on the list goes by its ID.
fn galaxy_name(galaxies: &[Galaxy], galaxy_id: &str) -> String {
    let known = galaxies.iter().find(|galaxy| galaxy.galaxy_id == galaxy_id);
    clean(
        known.map_or(galaxy_id, |galaxy| &galaxy.name),
        MAX_NOTE_CHARS,
    )
}

/// No galaxies means any galaxy.
fn names(galaxies: &[Galaxy], galaxy_ids: &[String]) -> String {
    if galaxy_ids.is_empty() {
        return "any galaxy".to_owned();
    }
    let mut names: Vec<String> = galaxy_ids
        .iter()
        .take(MAX_NAMED)
        .map(|galaxy_id| galaxy_name(galaxies, galaxy_id))
        .collect();
    if galaxy_ids.len() > MAX_NAMED {
        names.push(format!("{} more", galaxy_ids.len() - MAX_NAMED));
    }
    names.join(", ")
}

fn link(url: &str) -> Option<String> {
    let url = clean(url, usize::MAX);
    (!url.is_empty() && url.chars().count() <= MAX_LINK_CHARS).then_some(url)
}

fn count(number: usize, one: &str, many: &str) -> String {
    format!("{number} {}", if number == 1 { one } else { many })
}

/// `in 2d 4h`, in the two largest units that say something.
fn until(at_unix: u64, now_unix: u64) -> String {
    let minutes = at_unix.saturating_sub(now_unix).div_ceil(60);
    let (days, hours, minutes) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    let parts = match (days, hours, minutes) {
        (0, 0, 0) => return "now".to_owned(),
        (0, 0, minutes) => [(minutes, "m"), (0, "")],
        (0, hours, minutes) => [(hours, "h"), (minutes, "m")],
        (days, hours, _) => [(days, "d"), (hours, "h")],
    };
    let parts = parts.iter().filter(|(number, _)| *number > 0);
    let parts: Vec<String> = parts
        .map(|(number, unit)| format!("{number}{unit}"))
        .collect();
    format!("in {}", parts.join(" "))
}

/// Text that people wrote, as one plain line of at most `max` characters.
///
/// The client reads `\#rrggbb` as a colour and a leading `@` as a string-table reference, and its
/// fonts lack typographic punctuation.
pub fn clean(text: &str, max: usize) -> String {
    let mut plain = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => {}
            _ if character.is_whitespace() => plain.push(' '),
            _ if character.is_control() || is_invisible(character) => {}
            '\u{2018}'..='\u{201b}' | '\u{2032}' | '\u{2039}' | '\u{203a}' => plain.push('\''),
            '\u{201c}'..='\u{201f}' | '\u{2033}' | '\u{ab}' | '\u{bb}' => plain.push('"'),
            '\u{2010}'..='\u{2015}' | '\u{2212}' => plain.push('-'),
            '\u{2026}' => plain.push_str("..."),
            _ => plain.push(character),
        }
    }
    let words: Vec<&str> = plain.split(' ').filter(|word| !word.is_empty()).collect();
    let line = words.join(" ");
    cut(line.trim_start_matches(['@', ' ']), max)
}

/// Characters that show nothing, or that reorder the text around them.
fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{ad}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e0fff}'
    )
}

/// The dots that mark a cut are part of `max`.
fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max.saturating_sub(3)).collect();
    let dots = &"..."[..max.min(3)];
    format!("{}{dots}", kept.trim_end())
}
