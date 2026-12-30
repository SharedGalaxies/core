//! The in-game windows: what they say, and that nothing people write can break them.

use sg_modules::MissingSupport;
use sg_platform_api::sui::{
    clean, communities, community_tabs, holonet, listing_details, message, refusal, space_details,
    spaces, story_details, RowAction, Window, FIRST_WINDOW_ID, MAX_DETAIL_CHARS, MAX_ROWS,
    MAX_ROW_CHARS,
};
use sg_platform_api::{
    Access, Chapter, ClientError, CommunityRef, EntryVerdict, ErrorDetail, Galaxy, Listing,
    ListingDetail, PersonRef, Section, SpaceRow, SpaceStatus, Story, Tag,
};
use sg_proto::{SuiKind, SuiOpen};

const NOW: u64 = 1_800_000_000;
const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

fn tag(id: &str, label: &str) -> Tag {
    Tag {
        id: id.into(),
        label: label.into(),
    }
}

fn galaxies() -> Vec<Galaxy> {
    [("lowlight", "Lowlight"), ("emberwake", "Emberwake")]
        .map(|(galaxy_id, name)| Galaxy {
            galaxy_id: galaxy_id.into(),
            name: name.into(),
            color: "#f47fb0".into(),
            open: true,
            link_by_code: false,
            link_by_website: false,
            sign_in: false,
        })
        .into()
}

fn listing(slug: &str, name: &str, detail: ListingDetail) -> Listing {
    Listing {
        slug: slug.into(),
        name: name.into(),
        blurb: "Music and company.".into(),
        tags: Vec::new(),
        posted_by: PersonRef {
            handle: "mirren".into(),
            name: "Mirren".into(),
        },
        detail,
    }
}

fn guild(chapters: &[(&str, &str, u32)]) -> ListingDetail {
    let chapters = chapters.iter().map(|(galaxy_id, name, members)| Chapter {
        galaxy_id: (*galaxy_id).into(),
        name: (*name).into(),
        members: *members,
    });
    ListingDetail::Guild {
        chapters: chapters.collect(),
    }
}

fn story(story_id: &str, galaxy_id: Option<&str>, headline: &str) -> Story {
    Story {
        story_id: story_id.into(),
        galaxy_id: galaxy_id.map(str::to_owned),
        section: Section::GalaxyNews,
        headline: headline.into(),
        summary: "Droids can now be repaired.".into(),
        link: Some("https://emberwake.example/news/1".into()),
        published_at_unix: NOW - HOUR,
        tags: Vec::new(),
        community: None,
        space_id: None,
    }
}

fn space(space_id: &str, name: &str, status: SpaceStatus) -> SpaceRow {
    SpaceRow {
        space_id: space_id.into(),
        name: name.into(),
        blurb: "Live music.".into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        hosted_by: None,
        access: Access::Public,
        status,
        opened_at_unix: None,
        by_creator: false,
        entry: Some(EntryVerdict::CanEnter),
    }
}

fn open(visitors: u32) -> SpaceStatus {
    SpaceStatus::Open {
        visitors,
        max_visitors: 64,
        galaxies: ["lowlight".to_owned()].into(),
    }
}

fn scheduled(starts_at_unix: u64) -> SpaceStatus {
    SpaceStatus::Scheduled {
        event_id: "e1".into(),
        starts_at_unix,
        ends_at_unix: starts_at_unix + HOUR,
    }
}

/// Title, cancel button and OK button.
fn frame(open: &SuiOpen) -> [&str; 3] {
    [&open.title, &open.cancel_label, &open.ok_label]
}

#[track_caller]
fn assert_list(window: &Window) {
    assert_eq!(window.open.kind, i32::from(SuiKind::ListBox));
    assert_eq!(window.open.sui_id, FIRST_WINDOW_ID);
    assert_eq!(window.open.items.len(), window.rows.len());
}

#[test]
fn the_community_directory_starts_with_its_tabs() {
    let tabs = [tag("entertainers", "Entertainers"), tag("pvp", "PvP")];
    let window = community_tabs(&tabs);
    assert_list(&window);
    assert_eq!(
        frame(&window.open),
        ["Community directory", "Close", "Open"]
    );
    assert_eq!(window.open.items, ["Entertainers", "PvP"]);
    assert_eq!(
        window.rows,
        [
            RowAction::Tab("entertainers".into()),
            RowAction::Tab("pvp".into())
        ]
    );
}

#[test]
fn a_tab_lists_every_kind_of_community() {
    let on = |galaxies: &[&str]| galaxies.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    let looking = |galaxies: &[&str]| ListingDetail::LookingFor {
        galaxies: on(galaxies),
        expires_at_unix: NOW + DAY,
    };
    let discord = |members| ListingDetail::Discord {
        invite_url: "https://discord.gg/abc".into(),
        members,
        galaxies: Vec::new(),
        confirmed_by: Vec::new(),
    };
    let playgroup = |cadence: &str| ListingDetail::Playgroup {
        galaxies: on(&["lowlight"]),
        cadence: cadence.into(),
        next_sessions: Vec::new(),
    };
    let three = guild(&[
        ("lowlight", "Table", 31),
        ("tidewater", "Table", 12),
        ("emberwake", "Table", 9),
    ]);
    let listings = [
        listing("the-long-table", "The Long Table", three),
        listing("solo", "Solo", guild(&[("lowlight", "Solo", 1)])),
        listing("players", "Players", discord(Some(420))),
        listing("quiet", "Quiet", discord(None)),
        listing("jam", "Jam", playgroup("Saturdays")),
        listing("ad-hoc", "Ad hoc", playgroup("")),
        listing("drummer", "Drummer wanted", looking(&[])),
        listing("dancer", "Dancer wanted", looking(&["lowlight"])),
    ];
    let window = communities(
        &tag("entertainers", "Entertainers"),
        &galaxies(),
        &listings,
        false,
    );
    assert_list(&window);
    let title = "Community directory: Entertainers";
    assert_eq!(frame(&window.open), [title, "Close", "Inspect"]);
    assert_eq!(
        window.open.items,
        [
            "The Long Table  [Guild, 3 galaxies]",
            "Solo  [Guild, 1 galaxy]",
            "Players  [Discord, 420 members]",
            "Quiet  [Discord]",
            "Jam  [Playgroup, Saturdays]",
            "Ad hoc  [Playgroup, Lowlight]",
            "Drummer wanted  [Looking for, any galaxy]",
            "Dancer wanted  [Looking for, Lowlight]",
        ]
    );
    assert_eq!(window.rows[0], RowAction::Listing("the-long-table".into()));
}

#[test]
fn the_holonet_names_the_source_of_each_story() {
    let stories = [
        story("s1", Some("emberwake"), "New droid crafting rules"),
        story("s2", None, "Saturday at the cantina"),
        story("s3", Some("farlight"), "From afar"),
    ];
    let window = holonet(&galaxies(), &stories, false);
    assert_list(&window);
    assert_eq!(frame(&window.open), ["Holonet", "Close", "Read"]);
    assert_eq!(
        window.open.items,
        [
            "New droid crafting rules  [Emberwake]",
            "Saturday at the cantina  [Network]",
            "From afar  [farlight]",
        ]
    );
    assert_eq!(window.rows[1], RowAction::Story("s2".into()));
}

#[test]
fn the_terminal_lists_the_spaces_a_galaxy_may_enter() {
    let with = |entry: Option<EntryVerdict>, row: SpaceRow| SpaceRow { entry, ..row };
    let pinned = EntryVerdict::DependsOnClient {
        asset_packs: vec!["sg.shared.assets.classic_base.v1".into()],
    };
    let lacking = EntryVerdict::Unsupported {
        galaxy: MissingSupport {
            requirements: vec![],
            asset_packs: vec!["sg.shared.assets.stage.v1".into()],
        },
        client: MissingSupport::default(),
    };
    let rows = [
        space("cantina", "Mirren\u{2019}s Saturday Cantina", open(18)),
        with(
            Some(pinned),
            space("market", "Market Hall", scheduled(NOW + 2 * DAY + 4 * HOUR)),
        ),
        with(Some(lacking), space("runway", "Runway", open(3))),
        with(
            Some(EntryVerdict::NotApproved),
            space("den", "Den", open(3)),
        ),
        space("dark", "Dark Hall", SpaceStatus::Offline),
    ];
    let window = spaces(&rows, NOW, false);
    assert_list(&window);
    let title = "Shared Spaces terminal";
    assert_eq!(frame(&window.open), [title, "Cancel", "Enter"]);
    assert_eq!(
        window.open.items,
        [
            "Mirren's Saturday Cantina  [18 here]",
            "Market Hall  [in 2d 4h]",
            "Dark Hall  [not open]",
        ]
    );
    assert_eq!(
        window.rows,
        ["cantina", "market", "dark"].map(|id| RowAction::Space(id.into()))
    );
    // One that the galaxy lacks something for is named, and one that it keeps closed is not.
    let left_out = "\n\nNot listed, because your galaxy lacks something they need: Runway";
    let prompt = "Rooms where players of several galaxies meet.";
    assert_eq!(window.open.prompt, format!("{prompt}{left_out}"));
    let nothing = spaces(&rows[2..4], NOW, false);
    let prompt = "No Shared Space is open to your galaxy.";
    assert_eq!(
        nothing.open.prompt,
        format!("{prompt} {}", left_out.trim_start())
    );
    assert_eq!(nothing.rows, []);
    let all = spaces(&vec![rows[2].clone(); 8], NOW, false);
    assert!(all.open.prompt.ends_with("Runway, Runway, 2 more"));
}

#[test]
fn times_are_told_in_two_units() {
    for (seconds, told) in [
        (0, "now"),
        (1, "in 1m"),
        (59 * 60, "in 59m"),
        (HOUR, "in 1h"),
        (4 * HOUR + 20 * 60, "in 4h 20m"),
        (DAY, "in 1d"),
        (DAY + 59 * 60, "in 1d"),
        (3 * DAY + 5 * HOUR, "in 3d 5h"),
    ] {
        let rows = [space("s", "S", scheduled(NOW + seconds))];
        let window = spaces(&rows, NOW, false);
        assert_eq!(window.open.items, [format!("S  [{told}]")]);
    }
}

#[test]
fn a_window_has_20_rows_and_then_more() {
    let stories = |count: usize| -> Vec<Story> {
        let story = |at: usize| story(&format!("s{at}"), None, &format!("Story {at}"));
        (0..count).map(story).collect()
    };
    let full = holonet(&[], &stories(MAX_ROWS), false);
    assert_eq!(full.open.items.len(), 20);
    assert_eq!(full.rows[19], RowAction::Story("s19".into()));

    for window in [
        holonet(&[], &stories(MAX_ROWS), true),
        holonet(&[], &stories(MAX_ROWS + 1), false),
    ] {
        assert_list(&window);
        assert_eq!(window.open.items.len(), 21);
        assert_eq!(window.open.items[20], "More...");
        assert_eq!(window.rows[20], RowAction::More);
    }
}

#[test]
fn an_empty_list_says_so() {
    let tab = tag("pvp", "PvP");
    for (window, title) in [
        (community_tabs(&[]), "Community directory"),
        (
            communities(&tab, &[], &[], false),
            "Community directory: PvP",
        ),
        (holonet(&[], &[], false), "Holonet"),
        (spaces(&[], NOW, false), "Shared Spaces terminal"),
    ] {
        assert_eq!(window.open.kind, i32::from(SuiKind::MessageBox));
        assert_eq!(frame(&window.open), [title, "", "OK"]);
        assert!(!window.open.prompt.is_empty());
        assert!(window.open.items.is_empty() && window.rows.is_empty());
    }
}

#[test]
fn details_hold_what_the_list_had_no_room_for() {
    let galaxies = galaxies();
    let chapters = guild(&[("lowlight", "The Long Table", 31), ("tidewater", "Tide", 1)]);
    let details = listing_details(&listing("g", "The Long Table", chapters), &galaxies, NOW);
    assert_eq!(details.kind, i32::from(SuiKind::MessageBox));
    assert_eq!(frame(&details), ["The Long Table", "", "Back"]);
    assert_eq!(
        details.prompt,
        "Music and company.\n\nGuild in 2 galaxies\nLowlight: The Long Table, 31 members\n\
         tidewater: Tide, 1 member\nPosted by Mirren"
    );

    let discord = ListingDetail::Discord {
        invite_url: "https://discord.gg/abc".into(),
        members: Some(420),
        galaxies: vec!["tidewater".into(), "lowlight".into()],
        confirmed_by: vec!["lowlight".into()],
    };
    let details = listing_details(&listing("d", "Players", discord), &galaxies, NOW);
    // What the lister says and what a galaxy confirms stay apart.
    assert!(details.prompt.contains(
        "Discord, 420 members\nInvite: https://discord.gg/abc\nListed for tidewater, Lowlight\n\
         Confirmed by Lowlight"
    ));

    let playgroup = ListingDetail::Playgroup {
        galaxies: Vec::new(),
        cadence: "Saturdays".into(),
        next_sessions: vec![NOW - DAY, NOW + 2 * DAY, NOW + DAY],
    };
    let details = listing_details(&listing("p", "Jam", playgroup), &galaxies, NOW);
    assert!(details
        .prompt
        .contains("Playgroup on any galaxy\nMeets: Saturdays\nNext session in 1d"));

    let news = story("s1", Some("emberwake"), "New droid crafting rules");
    let details = story_details(&news, &galaxies);
    assert_eq!(
        details.prompt,
        "Droids can now be repaired.\n\nGalaxy news, Emberwake\n\
         More at https://emberwake.example/news/1"
    );

    let muster = SpaceRow {
        hosted_by: Some(CommunityRef {
            slug: "the-long-table".into(),
            name: "The Long Table".into(),
        }),
        access: Access::Guild {
            slug: "the-long-table".into(),
        },
        ..space("m", "Muster", scheduled(NOW + 2 * DAY + 4 * HOUR))
    };
    let details = space_details(&muster, NOW);
    assert_eq!(
        details.prompt,
        "Live music.\n\nNot open yet. It opens in 2d 4h.\nHosted by The Long Table\n\
         Only for members of the guild that holds it"
    );
}

#[test]
fn refusals_say_what_a_player_can_do_about_them() {
    let refused = |code: &str, details| ClientError::Refused {
        status: 409,
        error: ErrorDetail {
            code: code.into(),
            message: "for programmers".into(),
            details,
        },
    };
    let unavailable = "The network directory is not available right now.";
    let opens = serde_json::json!({ "starts_at_unix": NOW + HOUR });
    let missing = serde_json::json!({
        "galaxy": {"requirements": ["sg.server.script.dance.v1"], "asset_packs": ["sg.shared.assets.stage.v1"]},
        "client": {"requirements": [], "asset_packs": []},
    });
    let missing_from_client = serde_json::json!({
        "galaxy": {"requirements": [], "asset_packs": []},
        "client": {"requirements": ["sg.shared.capability.mail.v1"], "asset_packs": ["sg.shared.assets.stage.v1"]},
    });
    for (error, said) in [
        (ClientError::Unreachable, unavailable),
        (ClientError::Unreadable, unavailable),
        (refused("invalid_adapter_token", None), unavailable),
        (refused("not_built", None), unavailable),
        (refused("space_full", None), "full right now"),
        (refused("space_not_open", None), "is not open right now."),
        (refused("space_not_open", Some(opens)), "It opens in 1h."),
        (refused("guild_members_only", None), "only for members"),
        (
            refused("space_not_approved", None),
            "Your galaxy does not let",
        ),
        (
            refused("unknown_space", None),
            "not on the network any more",
        ),
        (
            refused("requirements_missing", Some(missing)),
            "Your galaxy does not support what this Shared Space needs: sg.server.script.dance.v1, \
             sg.shared.assets.stage.v1.",
        ),
        (
            refused("requirements_missing", Some(missing_from_client)),
            "Your game client is too old for sg.shared.capability.mail.v1. Your game client does not have these \
             files, or not in the right version: sg.shared.assets.stage.v1. Install them as a mod and \
             restart the game before you enter.",
        ),
        (refused("requirements_missing", None), "needs."),
    ] {
        let window = refusal("Shared Spaces terminal", &error, NOW);
        assert!(window.prompt.contains(said), "{error:?}: {}", window.prompt);
        assert!(!window.prompt.contains("for programmers"));
    }
}

/// Two versions of a requirement or an asset pack differ in the end of their IDs only.
#[test]
fn what_is_missing_is_named_with_its_version() {
    let id = |kind: &str, name: &str, length: usize| {
        let fill = "x".repeat(length - format!("{kind}.{name}.v12").len());
        format!("{kind}.{name}{fill}.v12")
    };
    let refused = |requirements: &[String], asset_packs: &[String]| {
        let missing = serde_json::json!({
            "requirements": requirements,
            "asset_packs": asset_packs,
        });
        let error = ClientError::Refused {
            status: 409,
            error: ErrorDetail {
                code: "requirements_missing".into(),
                message: String::new(),
                details: Some(serde_json::json!({ "galaxy": missing, "client": missing })),
            },
        };
        refusal("Shared Spaces terminal", &error, NOW)
    };
    let needs = |asset_packs: &[String]| {
        let asset_packs = asset_packs.iter().map(|id| id.as_str().into()).collect();
        let space = SpaceRow {
            entry: Some(EntryVerdict::DependsOnClient { asset_packs }),
            ..space("hall", "Hall", open(1))
        };
        space_details(&space, NOW)
    };

    let (requirement, pack) = (
        id("sg.shared.capability", "a", 64),
        id("sg.shared.assets", "a", 64),
    );
    let window = refused(
        std::slice::from_ref(&requirement),
        std::slice::from_ref(&pack),
    );
    assert_clean(&window);
    assert_eq!(
        window.prompt,
        format!(
            "Your galaxy does not support what this Shared Space needs: {requirement}, {pack}. \
             Your game client is too old for {requirement}. Your game client does not have these \
             files, or not in the right version: {pack}. Install them as a mod and restart the \
             game before you enter."
        )
    );
    let window = needs(std::slice::from_ref(&pack));
    assert_clean(&window);
    let said =
        format!("\nInstall these as a mod if your client does not have the right version: {pack}");
    assert!(window.prompt.ends_with(&said), "{}", window.prompt);

    // Of more than a window holds, some are named in full and the others counted.
    let many = |kind: &str| -> Vec<String> {
        (0..400).map(|n| id(kind, &format!("n{n}_"), 128)).collect()
    };
    let (requirements, packs) = (many("sg.shared.capability"), many("sg.shared.assets"));
    for window in [refused(&requirements, &packs), needs(&packs)] {
        assert_clean(&window);
        assert!(window.prompt.contains(" more"), "{}", window.prompt);
        assert!(!window.prompt.contains("..."), "{}", window.prompt);
        let words = window.prompt.split([' ', ',', '\n']);
        let mut ids = words.filter(|word| word.contains("xxx")).peekable();
        assert!(ids.peek().is_some());
        for id in ids {
            let id = id.trim_end_matches('.').to_owned();
            assert!(requirements.contains(&id) || packs.contains(&id), "{id}");
        }
    }

    // Nothing limits the ID of an asset pack.
    let endless = needs(&[id("sg.shared.assets", "a", 2000)]);
    assert_clean(&endless);
    assert!(endless.prompt.ends_with("1 with a name too long to show"));
}

// ------------------------------------------------ What people may write

/// Everything that could change how a client shows it, and far too long.
fn nasty() -> String {
    let long = "x".repeat(500);
    format!("@\u{200b}@\\#ff0000\u{201c}Mirren\u{2019}s\u{201d}\r\n\tnight\u{202e} \u{2014} {long}")
}

const CLEANED: &str = "#ff0000\"Mirren's\" night - xxx";

#[track_caller]
fn assert_clean(open: &SuiOpen) {
    let line_breaks_are_ours = open.prompt.replace('\n', "");
    let texts = [&open.title, &line_breaks_are_ours]
        .into_iter()
        .chain(&open.items);
    for text in texts {
        assert!(!text.starts_with('@'), "{text}");
        assert!(!text.contains('\\'), "{text}");
        assert!(text.bytes().all(|b| (b' '..=b'~').contains(&b)), "{text}");
    }
    assert!(open.title.chars().count() <= MAX_ROW_CHARS);
    assert!(open.prompt.chars().count() <= MAX_DETAIL_CHARS);
    for item in &open.items {
        assert!(item.chars().count() <= 90, "{item}");
    }
}

#[test]
fn text_becomes_one_plain_line() {
    assert!(clean(&nasty(), 48).starts_with(CLEANED));
    assert_eq!(clean(&nasty(), 48).chars().count(), 48);
    assert!(clean(&nasty(), 48).ends_with("..."));
    for (text, cleaned) in [
        ("", ""),
        ("  two \u{a0}\u{2028} words\n", "two words"),
        ("@ @cmd:key", "cmd:key"),
        ("\\@cmd", "cmd"),
        ("a\\#ff0000b", "a#ff0000b"),
        ("mail@home", "mail@home"),
        ("\u{ab}wait\u{bb}\u{2026}", "\"wait\"..."),
        ("bell\u{7}\u{0}", "bell"),
        ("caf\u{e9}", "caf\u{e9}"),
    ] {
        assert_eq!(clean(text, 48), cleaned, "{text:?}");
    }
    assert_eq!(clean("12345678", 8), "12345678");
    assert_eq!(clean("123456789", 8), "12345...");
    // Cut between characters, not bytes.
    assert_eq!(clean(&"\u{e9}".repeat(9), 8), "\u{e9}".repeat(5) + "...");
    assert_eq!(clean("long", 2), "..");
    assert_eq!(clean("long", 0), "");
}

#[test]
fn no_field_that_people_write_reaches_a_window_uncleaned() {
    let nasty = nasty();
    let galaxies = vec![Galaxy {
        galaxy_id: "lowlight".into(),
        name: nasty.clone(),
        color: "#f47fb0".into(),
        open: true,
        link_by_code: false,
        link_by_website: false,
        sign_in: false,
    }];
    let tab = tag("x", &nasty);
    assert_clean(&community_tabs(std::slice::from_ref(&tab)).open);

    let many = vec!["lowlight".to_owned(); 40];
    let chapters: Vec<_> = (0..40).map(|_| ("lowlight", &*nasty, 7)).collect();
    let details = [
        guild(&chapters),
        ListingDetail::Discord {
            invite_url: nasty.clone(),
            members: Some(u32::MAX),
            galaxies: many.clone(),
            confirmed_by: many.clone(),
        },
        ListingDetail::Playgroup {
            galaxies: many.clone(),
            cadence: nasty.clone(),
            next_sessions: vec![NOW + DAY],
        },
        ListingDetail::LookingFor {
            galaxies: many,
            expires_at_unix: NOW,
        },
    ];
    let listings = details.map(|detail| Listing {
        blurb: nasty.clone(),
        posted_by: PersonRef {
            handle: "x".into(),
            name: nasty.clone(),
        },
        ..listing("x", &nasty, detail)
    });
    let list = communities(&tab, &galaxies, &listings, false).open;
    assert_clean(&list);
    assert!(list.items[0].starts_with(CLEANED));
    for listing in &listings {
        let details = listing_details(listing, &galaxies, NOW);
        assert_clean(&details);
        assert!(details.prompt.starts_with(CLEANED));
        // Who posted it comes last, and is still there.
        assert!(details.prompt.contains("\nPosted by #ff0000"));
        // An address that was cut would lead somewhere else.
        assert!(!details.prompt.contains("Invite:"));
    }

    let community = CommunityRef {
        slug: "x".into(),
        name: nasty.clone(),
    };
    let story = Story {
        summary: nasty.repeat(3),
        link: Some(nasty.clone()),
        community: Some(community.clone()),
        ..story("x", Some("lowlight"), &nasty)
    };
    assert_clean(&holonet(&galaxies, std::slice::from_ref(&story), false).open);
    let details = story_details(&story, &galaxies);
    assert_clean(&details);
    assert!(details.prompt.contains("\nFrom #ff0000"));

    let space = SpaceRow {
        blurb: nasty.repeat(3),
        hosted_by: Some(community),
        ..space("x", &nasty, open(1))
    };
    assert_clean(&spaces(std::slice::from_ref(&space), NOW, false).open);
    let details = space_details(&space, NOW);
    assert_clean(&details);
    assert!(details.prompt.contains("\nHosted by #ff0000"));

    assert_clean(&message(&nasty, &nasty.repeat(3)));
}
