//! Interest tags, listings, chapters, rosters, Discord invites, notices, pagination and hiding.

mod support;

use std::collections::BTreeMap;

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{json, Value};
use sg_platform::feed::ChapterClaim;
use sg_platform::reminders::InboxItem;
use sg_platform::store::SqliteStore;
use sg_platform_api::client::{ListingQuery, PlatformClient};
use sg_platform_api::{
    Chapter, ChapterDirectory, Listing, ListingDetail, PublicPassport, RosterEntry, Tag, Target,
    NEXT_PAGE_HEADER,
};
use support::{
    header, refusal, Browser, Galaxies, TempDir, TestPlatform, ADMIN_TOKEN, OTHER, SHADE, START,
    VOS,
};

const DAY: u64 = 24 * 60 * 60;

fn admin_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", header(&format!("Bearer {ADMIN_TOKEN}")));
    headers
}

#[tokio::test]
async fn six_network_tags_are_seeded_aliases_map_galaxy_tags_work_and_unknown_is_refused() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            config.galaxies[0].tag_aliases =
                BTreeMap::from([("musicians".into(), "entertainers".into())]);
        },
        |_| {},
    )
    .await;

    let client = PlatformClient::new(&platform.public_url).unwrap();
    let tags: Vec<Tag> = client.tags().await.unwrap();
    let ids: Vec<&str> = tags.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "entertainers",
            "crafting",
            "roleplay",
            "pvp",
            "city-building",
            "pilots"
        ]
    );

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;

    // Galaxy alias maps onto network tag; galaxy/tag works without permission.
    let created: Listing = mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "harbor-band",
                "name": "Harbor Band",
                "kind": "guild",
                "tags": ["lowlight/musicians", "lowlight/harbor-days"]
            }),
        )
        .await
        .ok()
        .json();
    assert_eq!(
        created.tags,
        vec![
            Tag {
                id: "entertainers".into(),
                label: "Entertainers".into(),
            },
            Tag {
                id: "lowlight/harbor-days".into(),
                label: "Harbor days".into(),
            }
        ]
    );

    // Filtering by alias or galaxy tag finds the listing.
    let by_alias = client
        .communities(&ListingQuery {
            tag: Some("lowlight/musicians".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_alias.items.len(), 1);
    assert_eq!(by_alias.items[0].slug, "harbor-band");

    let by_galaxy_tag = client
        .communities(&ListingQuery {
            tag: Some("lowlight/harbor-days".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(by_galaxy_tag.items.len(), 1);

    // Unknown network tag is refused with the known list.
    let refused = mirren
        .post(
            "/api/v1/communities",
            json!({
                "name": "Smugglers",
                "kind": "guild",
                "tags": ["smuggling"]
            }),
        )
        .await;
    assert_eq!(refused.error(), refusal(400, "unknown_tag"));
    let body: Value = refused.json();
    let msg = body["error"]["message"].as_str().unwrap();
    for expected in ids {
        assert!(msg.contains(expected), "missing {expected} in `{msg}`");
    }
    let known = body["error"]["details"]["known_tags"].as_array().unwrap();
    assert_eq!(known.len(), 6);

    // More than 5 tags is refused.
    let too_many = mirren
        .post(
            "/api/v1/communities",
            json!({
                "name": "Everything",
                "kind": "guild",
                "tags": [
                    "entertainers",
                    "crafting",
                    "roleplay",
                    "pvp",
                    "city-building",
                    "pilots"
                ]
            }),
        )
        .await;
    assert_eq!(too_many.error(), refusal(400, "invalid_request"));
}

#[tokio::test]
async fn all_four_listing_kinds_owner_only_crud_and_filtering() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;

    let guild: Listing = mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "the-long-table",
                "name": "The Long Table",
                "blurb": "Entertainers, and the people who keep them fed.",
                "tags": ["entertainers"],
                "kind": "guild"
            }),
        )
        .await
        .ok()
        .json();
    assert!(matches!(guild.detail, ListingDetail::Guild { .. }));

    let discord: Listing = mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "cantina-crawl-collective",
                "name": "Cantina Crawl Collective",
                "blurb": "A different cantina every week.",
                "tags": ["entertainers"],
                "kind": "discord",
                "invite_url": "https://discord.gg/example",
                "members": 1240
            }),
        )
        .await
        .ok()
        .json();
    assert_eq!(
        discord.detail,
        ListingDetail::Discord {
            invite_url: "https://discord.gg/example".into(),
            members: Some(1240),
            galaxies: Vec::new(),
            confirmed_by: Vec::new(),
        }
    );

    let playgroup: Listing = mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "tuesday-armorsmiths",
                "name": "Tuesday Armorsmiths",
                "blurb": "A weekly crafting clinic. Beginners welcome.",
                "tags": ["crafting"],
                "kind": "playgroup",
                "galaxies": ["northstar", "lowlight"],
                "cadence": "Tuesdays",
                "next_sessions": [START + 4 * DAY, START + 11 * DAY]
            }),
        )
        .await
        .ok()
        .json();
    assert!(matches!(playgroup.detail, ListingDetail::Playgroup { .. }));

    let notice: Listing = mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "drummer-needed",
                "name": "A drummer for Saturday sets",
                "tags": ["entertainers"],
                "kind": "looking_for",
                "galaxies": []
            }),
        )
        .await
        .ok()
        .json();
    assert_eq!(
        notice.detail,
        ListingDetail::LookingFor {
            galaxies: Vec::new(),
            expires_at_unix: START + 30 * DAY,
        }
    );

    // Non-owner cannot edit or remove any of them.
    for slug in [
        "the-long-table",
        "cantina-crawl-collective",
        "tuesday-armorsmiths",
        "drummer-needed",
    ] {
        let patch = sorrel
            .patch(
                &format!("/api/v1/communities/{slug}"),
                json!({ "name": "Hijacked" }),
            )
            .await;
        assert_eq!(patch.error(), refusal(403, "not_owner"), "{slug}");
        let del = sorrel.delete(&format!("/api/v1/communities/{slug}")).await;
        assert_eq!(del.error(), refusal(403, "not_owner"), "{slug}");
    }

    // Owner edits Discord and Playgroup.
    let edited: Listing = mirren
        .patch(
            "/api/v1/communities/cantina-crawl-collective",
            json!({
                "members": 1300,
                "invite_url": "https://discord.com/invite/crawl-2027"
            }),
        )
        .await
        .ok()
        .json();
    assert_eq!(
        edited.detail,
        ListingDetail::Discord {
            invite_url: "https://discord.com/invite/crawl-2027".into(),
            members: Some(1300),
            galaxies: Vec::new(),
            confirmed_by: Vec::new(),
        }
    );

    // Confirm Discord on tidewater, confirm guild chapter on lowlight.
    let mut origin = platform.browser();
    origin
        .send_with(
            Method::PUT,
            "/api/v1/origin/confirmations/cantina-crawl-collective",
            platform.adapter_headers("tidewater"),
            Some(json!({ "invite_url": "https://discord.com/invite/crawl-2027" })),
        )
        .await
        .ok();
    // Another galaxy cannot withdraw tidewater's confirmation.
    let wrong_del = origin
        .send_with(
            Method::DELETE,
            "/api/v1/origin/confirmations/cantina-crawl-collective",
            platform.adapter_headers("lowlight"),
            None,
        )
        .await;
    assert_eq!(wrong_del.error(), refusal(404, "not_found"));

    // Filtering by kind, tag, galaxy and text.
    let client = PlatformClient::new(&platform.public_url).unwrap();
    let only_crafting = client
        .communities(&ListingQuery {
            tag: Some("crafting".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(only_crafting.items.len(), 1);
    assert_eq!(only_crafting.items[0].slug, "tuesday-armorsmiths");

    let only_discord = client
        .communities(&ListingQuery {
            kind: Some("discord".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(only_discord.items.len(), 1);
    assert_eq!(
        only_discord.items[0].detail,
        ListingDetail::Discord {
            invite_url: "https://discord.com/invite/crawl-2027".into(),
            members: Some(1300),
            galaxies: Vec::new(),
            confirmed_by: vec!["tidewater".into()],
        }
    );

    // Tidewater matches the confirmed Discord and the any-galaxy LookingFor notice.
    let tidewater = client
        .communities(&ListingQuery {
            galaxy: Some("tidewater".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    let slugs: Vec<&str> = tidewater.items.iter().map(|l| l.slug.as_str()).collect();
    assert!(slugs.contains(&"cantina-crawl-collective"));
    assert!(slugs.contains(&"drummer-needed"));
    assert!(!slugs.contains(&"tuesday-armorsmiths"));
    assert!(!slugs.contains(&"the-long-table"));

    // Text filter (case-insensitive).
    let clinic = client
        .communities(&ListingQuery {
            q: Some("CLINIC".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(clinic.items.len(), 1);
    assert_eq!(clinic.items[0].slug, "tuesday-armorsmiths");

    // Tidewater withdraws its own confirmation.
    origin
        .send_with(
            Method::DELETE,
            "/api/v1/origin/confirmations/cantina-crawl-collective",
            platform.adapter_headers("tidewater"),
            None,
        )
        .await
        .ok();
    let after_withdraw = client.community("cantina-crawl-collective").await.unwrap();
    let ListingDetail::Discord { confirmed_by, .. } = after_withdraw.detail else {
        panic!("expected discord");
    };
    assert!(confirmed_by.is_empty());

    // Owner removes all four listings.
    for slug in [
        "the-long-table",
        "cantina-crawl-collective",
        "tuesday-armorsmiths",
        "drummer-needed",
    ] {
        mirren
            .delete(&format!("/api/v1/communities/{slug}"))
            .await
            .ok();
        let gone = platform
            .browser()
            .get(&format!("/api/v1/communities/{slug}"))
            .await;
        assert_eq!(gone.error(), refusal(404, "not_found"));
    }
}

#[tokio::test]
async fn the_long_table_reads_back_like_the_mockup_and_chapters_require_confirmation() {
    let dir = TempDir::new();
    let db_path = dir.path("long-table.sqlite");
    let platform =
        TestPlatform::start_with(SqliteStore::open(&db_path).unwrap(), |_| {}, |_| {}).await;
    let reader = SqliteStore::open(&db_path).unwrap();
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren
        .patch("/api/v1/me/passport", json!({ "display_name": "Mirren" }))
        .await
        .ok();

    mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "the-long-table",
                "name": "The Long Table",
                "blurb": "Entertainers, and the people who keep them fed.",
                "tags": ["entertainers"],
                "kind": "guild"
            }),
        )
        .await
        .ok();

    for galaxy_id in ["lowlight", "tidewater", "emberwake"] {
        mirren
            .post(
                "/api/v1/communities/the-long-table/chapters",
                json!({ "galaxy_id": galaxy_id }),
            )
            .await
            .ok();
    }

    // Unconfirmed chapters are invisible publicly and in galaxy/text queries.
    let mut visitor = platform.browser();
    let before: Listing = visitor
        .get("/api/v1/communities/the-long-table")
        .await
        .ok()
        .json();
    assert_eq!(before.detail, ListingDetail::Guild { chapters: vec![] });
    let lowlight_before: Vec<Listing> = visitor
        .get("/api/v1/communities?galaxy=lowlight")
        .await
        .ok()
        .json();
    assert!(lowlight_before.is_empty());
    assert!(!reader
        .is_chapter("the-long-table", "lowlight", "77")
        .unwrap());

    // Each galaxy sees only its own pending chapter claims.
    let lowlight_claims: Vec<ChapterClaim> = visitor
        .send_with(
            Method::GET,
            "/api/v1/origin/chapters",
            platform.adapter_headers("lowlight"),
            None,
        )
        .await
        .ok()
        .json();
    assert_eq!(lowlight_claims.len(), 1);
    assert_eq!(lowlight_claims[0].galaxy_id, "lowlight");

    let northstar_claims: Vec<ChapterClaim> = visitor
        .send_with(
            Method::GET,
            "/api/v1/origin/chapters",
            platform.adapter_headers("northstar"),
            None,
        )
        .await
        .ok()
        .json();
    assert!(northstar_claims.is_empty());

    // Northstar cannot confirm or withdraw another galaxy's chapter.
    let wrong_confirm = visitor
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("northstar"),
            Some(json!({ "origin_guild_id": "77", "members": 99 })),
        )
        .await;
    assert_eq!(wrong_confirm.error(), refusal(404, "not_found"));

    // Each galaxy confirms its chapter with its own guild ID and member count.
    for (galaxy_id, members) in [("lowlight", 38_u32), ("tidewater", 21), ("emberwake", 9)] {
        let confirmed: Chapter = visitor
            .send_with(
                Method::PUT,
                "/api/v1/origin/chapters/the-long-table",
                platform.adapter_headers(galaxy_id),
                Some(json!({ "origin_guild_id": "77", "members": members })),
            )
            .await
            .ok()
            .json();
        assert_eq!(
            confirmed,
            Chapter {
                galaxy_id: galaxy_id.into(),
                name: "The Long Table".into(),
                members,
            }
        );
    }

    // Reads back identically to the mock-up: Lowlight 38, Tidewater 21, Emberwake 9.
    let listing: Listing = visitor
        .get("/api/v1/communities/the-long-table")
        .await
        .ok()
        .json();
    assert_eq!(listing.name, "The Long Table");
    assert_eq!(listing.posted_by.handle, "mirren");
    assert_eq!(listing.posted_by.name, "Mirren");
    assert_eq!(
        listing.detail,
        ListingDetail::Guild {
            chapters: vec![
                Chapter {
                    galaxy_id: "lowlight".into(),
                    name: "The Long Table".into(),
                    members: 38,
                },
                Chapter {
                    galaxy_id: "tidewater".into(),
                    name: "The Long Table".into(),
                    members: 21,
                },
                Chapter {
                    galaxy_id: "emberwake".into(),
                    name: "The Long Table".into(),
                    members: 9,
                },
            ]
        }
    );

    // Galaxy updates its member count and withdraws its own chapter; other galaxies cannot.
    visitor
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("lowlight"),
            Some(json!({ "origin_guild_id": "77", "members": 41 })),
        )
        .await
        .ok();
    let wrong_withdraw = visitor
        .send_with(
            Method::DELETE,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("northstar"),
            None,
        )
        .await;
    assert_eq!(wrong_withdraw.error(), refusal(404, "not_found"));

    visitor
        .send_with(
            Method::DELETE,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("tidewater"),
            None,
        )
        .await
        .ok();
    let updated: Listing = visitor
        .get("/api/v1/communities/the-long-table")
        .await
        .ok()
        .json();
    assert_eq!(
        updated.detail,
        ListingDetail::Guild {
            chapters: vec![
                Chapter {
                    galaxy_id: "lowlight".into(),
                    name: "The Long Table".into(),
                    members: 41,
                },
                Chapter {
                    galaxy_id: "emberwake".into(),
                    name: "The Long Table".into(),
                    members: 9,
                },
            ]
        }
    );
    assert!(!reader
        .is_chapter("the-long-table", "tidewater", "77")
        .unwrap());
}

#[tokio::test]
async fn roster_needs_own_matching_shell_and_hiding_removes_from_roster_and_passport() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren.publish().await;
    mirren
        .link("lowlight", "station-mirren", &[VOS, SHADE])
        .await;
    let vos_id = mirren.shell_id("Mirren Vos").await;
    let shade_id = mirren.shell_id("Shade").await;

    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;
    sorrel.publish().await;
    sorrel.link("lowlight", "station-other", &[OTHER]).await;

    mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "the-long-table",
                "name": "The Long Table",
                "kind": "guild"
            }),
        )
        .await
        .ok();
    mirren
        .post(
            "/api/v1/communities/the-long-table/chapters",
            json!({ "galaxy_id": "lowlight" }),
        )
        .await
        .ok();

    // Before chapter confirmation, even a matching shell is refused.
    let unconfirmed = mirren
        .put(
            "/api/v1/me/memberships/the-long-table",
            json!({ "shell_id": vos_id, "on_roster": true, "on_passport": true }),
        )
        .await;
    assert_eq!(unconfirmed.error(), refusal(403, "not_a_guild_member"));

    // Confirm chapter on lowlight with guild ID "77".
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("lowlight"),
            Some(json!({ "origin_guild_id": "77", "members": 38 })),
        )
        .await
        .ok();

    // Roster requires a shell_id.
    let no_shell = mirren
        .put(
            "/api/v1/me/memberships/the-long-table",
            json!({ "on_roster": true, "on_passport": false }),
        )
        .await;
    assert_eq!(no_shell.error(), refusal(403, "not_a_guild_member"));

    // Shade has guild ID "guild-of-shade", not "77".
    let wrong_guild = mirren
        .put(
            "/api/v1/me/memberships/the-long-table",
            json!({ "shell_id": shade_id, "on_roster": true, "on_passport": true }),
        )
        .await;
    assert_eq!(wrong_guild.error(), refusal(403, "not_a_guild_member"));

    // Another player cannot use Mirren's shell.
    let stolen = sorrel
        .put(
            "/api/v1/me/memberships/the-long-table",
            json!({ "shell_id": vos_id, "on_roster": true, "on_passport": true }),
        )
        .await;
    assert_eq!(stolen.error(), refusal(404, "not_found"));

    // Mirren joins with her own matching shell while it is still hidden.
    mirren
        .put(
            "/api/v1/me/memberships/the-long-table",
            json!({ "shell_id": vos_id, "on_roster": true, "on_passport": true }),
        )
        .await
        .ok();

    let mut visitor = platform.browser();
    let roster_hidden: Vec<RosterEntry> = visitor
        .get("/api/v1/communities/the-long-table/roster")
        .await
        .ok()
        .json();
    assert!(roster_hidden.is_empty());
    let passport_hidden: PublicPassport = visitor.get("/api/v1/passports/mirren").await.ok().json();
    assert!(passport_hidden.communities.is_empty());

    // Show the shell -> appears on both roster and Passport.
    mirren.show("Mirren Vos", true).await;
    let roster_shown: Vec<RosterEntry> = visitor
        .get("/api/v1/communities/the-long-table/roster")
        .await
        .ok()
        .json();
    assert_eq!(roster_shown.len(), 1);
    assert_eq!(roster_shown[0].person.handle, "mirren");
    assert_eq!(roster_shown[0].character.shell_id, vos_id);
    let passport_shown: PublicPassport = visitor.get("/api/v1/passports/mirren").await.ok().json();
    assert_eq!(passport_shown.communities.len(), 1);
    assert_eq!(passport_shown.communities[0].slug, "the-long-table");

    // Hide the shell -> removed from BOTH roster and Passport in the same request, zero count left.
    mirren.show("Mirren Vos", false).await;
    let roster_after = visitor
        .get("/api/v1/communities/the-long-table/roster")
        .await
        .ok();
    assert_eq!(roster_after.body, "[]");
    let passport_after: PublicPassport = visitor.get("/api/v1/passports/mirren").await.ok().json();
    assert!(passport_after.communities.is_empty());
    assert!(passport_after.characters.is_empty());
    // Member count stays the galaxy's own 38, unaffected by hidden or shown shells.
    let listing: Listing = visitor
        .get("/api/v1/communities/the-long-table")
        .await
        .ok()
        .json();
    let ListingDetail::Guild { chapters } = listing.detail else {
        panic!("expected guild");
    };
    assert_eq!(chapters[0].members, 38);
}

#[tokio::test]
async fn hidden_shell_with_membership_changes_no_public_or_origin_response() {
    let galaxies = Galaxies::start().await;
    let dir = TempDir::new();
    let (one, two) = (dir.path("one.sqlite"), dir.path("two.sqlite"));
    let seed = galaxies.platform(SqliteStore::open(&one).unwrap()).await;

    let mut mirren = seed.browser();
    mirren.sign_up("mirren").await;
    mirren.publish().await;
    mirren
        .post(
            "/api/v1/communities",
            json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" }),
        )
        .await
        .ok();
    mirren
        .post(
            "/api/v1/communities/the-long-table/chapters",
            json!({ "galaxy_id": "lowlight" }),
        )
        .await
        .ok();
    seed.browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            seed.adapter_headers("lowlight"),
            Some(json!({ "origin_guild_id": "77", "members": 38 })),
        )
        .await
        .ok();
    let session = mirren.cookies;
    seed.stop().await;
    std::fs::copy(&one, &two).unwrap();

    let without = galaxies.platform(SqliteStore::open(&one).unwrap()).await;
    let with = galaxies.platform(SqliteStore::open(&two).unwrap()).await;

    // On `with`, Mirren links VOS (kept hidden) and adds a membership (roster + passport).
    let mut mirren_with = with.browser();
    mirren_with.cookies = session;
    mirren_with.link("lowlight", "station-mirren", &[VOS]).await;
    let vos_id = mirren_with.shell_id("Mirren Vos").await;
    mirren_with
        .put(
            "/api/v1/me/memberships/the-long-table",
            json!({ "shell_id": vos_id, "on_roster": true, "on_passport": true }),
        )
        .await
        .ok();

    for path in [
        "/api/v1/passports/mirren",
        "/api/v1/communities",
        "/api/v1/communities/the-long-table",
        "/api/v1/communities/the-long-table/roster",
        "/api/v1/holonet",
    ] {
        let mut a = without.browser().get(path).await;
        let mut b = with.browser().get(path).await;
        a.headers.remove("date");
        b.headers.remove("date");
        assert_eq!(a, b, "{path}");
    }
    let mut a = without
        .browser()
        .send_with(
            Method::GET,
            "/api/v1/origin/chapters",
            without.adapter_headers("lowlight"),
            None,
        )
        .await;
    let mut b = with
        .browser()
        .send_with(
            Method::GET,
            "/api/v1/origin/chapters",
            with.adapter_headers("lowlight"),
            None,
        )
        .await;
    a.headers.remove("date");
    b.headers.remove("date");
    assert_eq!(a, b);
}

#[tokio::test]
async fn invite_url_accepts_only_valid_discord_forms() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;

    for (slug, ok) in [
        ("ok-gg", "https://discord.gg/abc123"),
        ("ok-com", "https://discord.com/invite/abc-123_XYZ"),
    ] {
        browser
            .post(
                "/api/v1/communities",
                json!({
                    "slug": slug,
                    "name": slug,
                    "kind": "discord",
                    "invite_url": ok
                }),
            )
            .await
            .ok();
    }

    for bad in [
        "http://discord.gg/abc123",
        "http://discord.com/invite/abc123",
        "https://user:pass@discord.gg/abc123",
        "https://user@discord.gg/abc123",
        "https://discord.gg:443/abc123",
        "https://discord.gg:8443/abc123",
        "https://discord.gg.example.org/abc123",
        "https://evil.discord.gg/abc123",
        "https://example.org/invite/abc123",
        "https://discord.com/abc123",
        "https://discord.gg/",
        "https://discord.com/invite/",
        "https://discord.gg/abc?x=1",
        "https://discord.gg/abc#frag",
    ] {
        let post = browser
            .post(
                "/api/v1/communities",
                json!({
                    "name": "Bad Discord",
                    "kind": "discord",
                    "invite_url": bad
                }),
            )
            .await;
        assert_eq!(post.error(), refusal(400, "invalid_request"), "POST {bad}");

        let patch = browser
            .patch("/api/v1/communities/ok-gg", json!({ "invite_url": bad }))
            .await;
        assert_eq!(
            patch.error(),
            refusal(400, "invalid_request"),
            "PATCH {bad}"
        );
    }
}

#[tokio::test]
async fn notices_expire_after_30_days_limit_of_10_holds_and_replies_reach_only_author_once() {
    let platform = TestPlatform::start().await;
    let mut author = platform.browser();
    author.sign_up("mirren").await;
    let mut responder = platform.browser();
    responder.sign_up("sorrel").await;
    let mut bystander = platform.browser();
    bystander.sign_up("brannoc").await;

    let mut slugs = Vec::new();
    for i in 1..=10 {
        let notice: Listing = author
            .post(
                "/api/v1/communities",
                json!({
                    "slug": format!("notice-{i:02}"),
                    "name": format!("Looking for bandmate {i}"),
                    "kind": "looking_for"
                }),
            )
            .await
            .ok()
            .json();
        slugs.push(notice.slug);
    }

    // 11th open notice is refused.
    let overflow = author
        .post(
            "/api/v1/communities",
            json!({ "name": "Too many notices", "kind": "looking_for" }),
        )
        .await;
    assert_eq!(overflow.error(), refusal(409, "notices_full"));

    // Responder sends a reply -> reaches only the author's inbox, once.
    let reply_path = format!("/api/v1/communities/{}/replies", slugs[0]);
    responder
        .post(
            &reply_path,
            json!({ "message": "I play drums on Saturdays." }),
        )
        .await
        .ok();
    let duplicate = responder
        .post(&reply_path, json!({ "message": "Second ping" }))
        .await;
    assert_eq!(duplicate.error(), refusal(409, "already_replied"));

    let author_inbox: Vec<InboxItem> = author.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(author_inbox.len(), 1);
    match &author_inbox[0] {
        InboxItem::Reply {
            listing_slug,
            from_handle,
            message,
            ..
        } => {
            assert_eq!(listing_slug, &slugs[0]);
            assert_eq!(from_handle, "sorrel");
            assert_eq!(message, "I play drums on Saturdays.");
        }
        other => panic!("expected reply, got {other:?}"),
    }
    // Reading again does not duplicate.
    let author_inbox_again: Vec<InboxItem> = author.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(author_inbox_again, author_inbox);

    // Neither responder nor bystander received it.
    let responder_inbox: Vec<InboxItem> = responder.get("/api/v1/me/inbox").await.ok().json();
    assert!(responder_inbox.is_empty());
    let bystander_inbox: Vec<InboxItem> = bystander.get("/api/v1/me/inbox").await.ok().json();
    assert!(bystander_inbox.is_empty());

    // Just before 30 days: still open.
    platform.advance(30 * DAY - 1);
    author
        .get(&format!("/api/v1/communities/{}", slugs[0]))
        .await
        .ok();

    // At 30 days: expired and gone from public reads, replies refused, and quota opens up.
    // Sessions also expire after 30 days, so sign back in to check authenticated routes.
    platform.advance(1);
    author.sign_in("mirren").await;
    bystander.sign_in("brannoc").await;
    let gone = author
        .get(&format!("/api/v1/communities/{}", slugs[0]))
        .await;
    assert_eq!(gone.error(), refusal(404, "not_found"));
    let list: Vec<Listing> = author
        .get("/api/v1/communities?kind=looking_for")
        .await
        .ok()
        .json();
    assert!(list.is_empty());
    let late_reply = bystander
        .post(&reply_path, json!({ "message": "Still looking?" }))
        .await;
    assert_eq!(late_reply.error(), refusal(404, "not_found"));

    // Author can create a new notice once old ones expire.
    author
        .post(
            "/api/v1/communities",
            json!({ "name": "Fresh notice", "kind": "looking_for" }),
        )
        .await
        .ok();
}

#[tokio::test]
async fn paging_through_communities_while_new_items_arrive_neither_skips_nor_repeats() {
    let platform = TestPlatform::start().await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;

    for i in 1..=5 {
        browser
            .post(
                "/api/v1/communities",
                json!({
                    "slug": format!("guild-{i}"),
                    "name": format!("Guild {i}"),
                    "kind": "guild"
                }),
            )
            .await
            .ok();
    }

    let mut visitor = platform.browser();
    let page1 = visitor.get("/api/v1/communities?limit=2").await.ok();
    let cursor1 = page1.headers[NEXT_PAGE_HEADER].to_str().unwrap().to_owned();
    let items1: Vec<Listing> = page1.json();
    let slugs1: Vec<&str> = items1.iter().map(|l| l.slug.as_str()).collect();
    assert_eq!(slugs1, ["guild-5", "guild-4"]);

    // New items arrive while the visitor is paging.
    for i in 6..=7 {
        browser
            .post(
                "/api/v1/communities",
                json!({
                    "slug": format!("guild-{i}"),
                    "name": format!("Guild {i}"),
                    "kind": "guild"
                }),
            )
            .await
            .ok();
    }

    let page2 = visitor
        .get(&format!("/api/v1/communities?limit=2&before={cursor1}"))
        .await
        .ok();
    let cursor2 = page2.headers[NEXT_PAGE_HEADER].to_str().unwrap().to_owned();
    let items2: Vec<Listing> = page2.json();
    let slugs2: Vec<&str> = items2.iter().map(|l| l.slug.as_str()).collect();
    assert_eq!(slugs2, ["guild-3", "guild-2"]);

    let page3 = visitor
        .get(&format!("/api/v1/communities?limit=2&before={cursor2}"))
        .await
        .ok();
    assert!(!page3.headers.contains_key(NEXT_PAGE_HEADER));
    let items3: Vec<Listing> = page3.json();
    let slugs3: Vec<&str> = items3.iter().map(|l| l.slug.as_str()).collect();
    assert_eq!(slugs3, ["guild-1"]);
}

#[tokio::test]
async fn a_hidden_guild_is_gone_from_every_read_and_confirms_no_chapter() {
    let dir = TempDir::new();
    let db_path = dir.path("reader.sqlite");
    let store = SqliteStore::open(&db_path).unwrap();
    let reader = std::sync::Arc::new(SqliteStore::open(&db_path).unwrap());
    let platform = TestPlatform::start_with(
        store,
        |_| {},
        |app| {
            app.chapters = reader.clone();
        },
    )
    .await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "the-long-table",
                "name": "The Long Table",
                "tags": ["entertainers"],
                "kind": "guild"
            }),
        )
        .await
        .ok();
    mirren
        .post(
            "/api/v1/communities/the-long-table/chapters",
            json!({ "galaxy_id": "lowlight" }),
        )
        .await
        .ok();
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("lowlight"),
            Some(json!({ "origin_guild_id": "77", "members": 38 })),
        )
        .await
        .ok();

    assert!(reader
        .is_chapter("the-long-table", "lowlight", "77")
        .unwrap());
    let mut visitor = platform.browser();
    let tagged = visitor
        .get("/api/v1/communities?tag=entertainers")
        .await
        .ok();
    assert_eq!(tagged.json::<Vec<Listing>>().len(), 1);

    // Operator hides the listing -> absent from every read and trait method.
    platform
        .browser()
        .send_with(
            Method::POST,
            "/api/v1/admin/hidden",
            admin_headers(),
            Some(json!({ "kind": "listing", "id": "the-long-table", "hidden": true })),
        )
        .await
        .ok();

    assert!(!reader
        .is_chapter("the-long-table", "lowlight", "77")
        .unwrap());
    assert_eq!(
        visitor
            .get("/api/v1/communities/the-long-table")
            .await
            .error(),
        refusal(404, "not_found")
    );
    assert_eq!(
        visitor
            .get("/api/v1/communities/the-long-table/roster")
            .await
            .error(),
        refusal(404, "not_found")
    );
    let list: Vec<Listing> = visitor.get("/api/v1/communities").await.ok().json();
    assert!(list.is_empty());

    // Unhiding restores it.
    platform
        .browser()
        .send_with(
            Method::POST,
            "/api/v1/admin/hidden",
            admin_headers(),
            Some(json!({ "kind": "listing", "id": "the-long-table", "hidden": false })),
        )
        .await
        .ok();
    assert!(reader
        .is_chapter("the-long-table", "lowlight", "77")
        .unwrap());
    assert_eq!(
        visitor
            .get("/api/v1/communities/the-long-table")
            .await
            .status,
        StatusCode::OK
    );
}

async fn list_community(owner: &mut Browser, body: Value) -> Listing {
    owner.post("/api/v1/communities", body).await.ok().json()
}

#[tokio::test]
async fn a_slug_that_was_deleted_never_becomes_somebody_elses() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;
    let mut brannoc = platform.browser();
    brannoc.sign_up("brannoc").await;

    let clinic = |owner_words: &str| {
        json!({
            "slug": "tuesday-clinic",
            "name": "Tuesday Clinic",
            "blurb": owner_words,
            "kind": "playgroup",
            "galaxies": ["lowlight"],
            "next_sessions": [START + DAY]
        })
    };
    let notice = json!({ "slug": "drummer", "name": "Drummer wanted", "kind": "looking_for" });
    list_community(&mut mirren, clinic("Mirren's")).await;
    list_community(&mut mirren, notice.clone()).await;
    let target = json!({ "kind": "community", "id": "tuesday-clinic" });
    sorrel.put("/api/v1/me/follows", target.clone()).await.ok();
    sorrel.put("/api/v1/me/reminders", target).await.ok();
    let private = json!({ "message": "Only for Mirren." });
    let reply = "/api/v1/communities/drummer/replies";
    sorrel.post(reply, private.clone()).await.ok();

    // One goes by itself, the other with its owner's account.
    mirren
        .delete("/api/v1/communities/tuesday-clinic")
        .await
        .ok();
    mirren.delete("/api/v1/me").await.ok();

    for taken in [clinic("Brannoc's"), notice] {
        let answer = brannoc.post("/api/v1/communities", taken.clone()).await;
        assert_eq!(answer.error(), refusal(409, "slug_taken"));
        // Under the same name, the community gets a slug of its own.
        let mut unnamed = taken.clone();
        unnamed.as_object_mut().unwrap().remove("slug");
        let listing = list_community(&mut brannoc, unnamed).await;
        assert_ne!(listing.slug, taken["slug"]);
    }
    // Brannoc's group is another one, though it has the name and the date of the old one.
    let late = sorrel.post(reply, private).await;
    assert_eq!(late.error(), refusal(404, "not_found"));
    for list in ["follows", "reminders"] {
        let kept = sorrel.get(&format!("/api/v1/me/{list}")).await.ok();
        assert_eq!(kept.body, "[]", "{list}");
    }
    platform.advance(DAY);
    for player in [&mut brannoc, &mut sorrel] {
        assert_eq!(player.get("/api/v1/me/inbox").await.ok().body, "[]");
    }
}

#[tokio::test]
async fn another_invite_loses_the_confirmations_of_the_old_one() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let invite = "https://discord.gg/abc123";
    let discord = json!({
        "slug": "crafters", "name": "Crafters", "kind": "discord", "invite_url": invite
    });
    list_community(&mut mirren, discord).await;
    for galaxy_id in ["lowlight", "tidewater"] {
        let path = "/api/v1/origin/confirmations/crafters";
        let headers = platform.adapter_headers(galaxy_id);
        let reviewed = Some(json!({ "invite_url": invite }));
        platform
            .browser()
            .send_with(Method::PUT, path, headers, reviewed)
            .await
            .ok();
    }
    let confirmed = async || {
        let answer = platform.browser().get("/api/v1/communities/crafters").await;
        let listing: Listing = answer.ok().json();
        let ListingDetail::Discord { confirmed_by, .. } = listing.detail else {
            panic!("expected a Discord listing");
        };
        confirmed_by
    };
    assert_eq!(confirmed().await, ["lowlight", "tidewater"]);

    // Other edits, and the same invite again, leave them alone.
    let path = "/api/v1/communities/crafters";
    for same in [
        json!({ "blurb": "All trades." }),
        json!({ "invite_url": invite }),
    ] {
        mirren.patch(path, same).await.ok();
        assert_eq!(confirmed().await, ["lowlight", "tidewater"]);
    }
    let other = json!({ "invite_url": "https://discord.gg/elsewhere" });
    let edited: Listing = mirren.patch(path, other).await.ok().json();
    assert!(
        matches!(&edited.detail, ListingDetail::Discord { confirmed_by, .. } if confirmed_by.is_empty())
    );
    assert!(confirmed().await.is_empty());
}

#[tokio::test]
async fn a_galaxy_does_not_learn_who_claims_a_chapter() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren-handle").await;
    let edit = json!({ "display_name": "Mirren Shown", "published": true });
    mirren.patch("/api/v1/me/passport", edit).await.ok();
    let guild = json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" });
    list_community(&mut mirren, guild).await;
    let claim = json!({ "galaxy_id": "lowlight" });
    let chapters = "/api/v1/communities/the-long-table/chapters";
    mirren.post(chapters, claim).await.ok();

    let headers = platform.adapter_headers("lowlight");
    let pending = platform
        .browser()
        .send_with(Method::GET, "/api/v1/origin/chapters", headers, None)
        .await
        .ok();
    let claims: Vec<serde_json::Map<String, Value>> = pending.json();
    let fields: Vec<&str> = claims[0].keys().map(String::as_str).collect();
    assert_eq!(
        fields,
        [
            "chapter_name",
            "claimed_at_unix",
            "galaxy_id",
            "guild_name",
            "slug"
        ]
    );
    for private in ["mirren-handle", "Mirren Shown"] {
        assert!(!pending.body.contains(private), "{}", pending.body);
    }
}

#[tokio::test]
async fn sessions_are_dates_that_a_calendar_can_show() {
    const IN_2101: u64 = 4_133_980_800; // 2101-01-01T00:00:00Z
    const LAST: u64 = 253_402_300_799; // 9999-12-31T23:59:59Z
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let clinic = |sessions: &[u64]| {
        json!({
            "slug": "clinic",
            "name": "Clinic",
            "kind": "playgroup",
            "galaxies": ["lowlight"],
            "next_sessions": sessions,
        })
    };
    list_community(&mut mirren, clinic(&[0, IN_2101, LAST])).await;
    let path = "/api/v1/communities/clinic";
    for extreme in [LAST + 1, 10_000_000_000_000, i64::MAX as u64, u64::MAX] {
        let sessions = [START + DAY, extreme];
        let mut created = clinic(&sessions);
        created["slug"] = json!("another");
        let answer = mirren.post("/api/v1/communities", created).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{extreme}");
        let edited = json!({ "next_sessions": sessions });
        let answer = mirren.patch(path, edited).await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"), "{extreme}");
    }
    let listed = platform.browser().get("/api/v1/communities").await.ok();
    assert_eq!(listed.json::<Vec<Listing>>().len(), 1);
    let calendar = platform.browser().get(&format!("{path}/next.ics")).await;
    assert!(calendar.ok().body.contains("DTSTART:21010101T000000Z\r\n"));
    platform.advance(IN_2101 - START);
    let calendar = platform.browser().get(&format!("{path}/next.ics")).await;
    let calendar = calendar.ok().body;
    assert!(
        calendar.contains("DTSTART:99991231T235959Z\r\n"),
        "{calendar}"
    );
    // No later second can be written, and an end must be later than the start.
    assert!(!calendar.contains("DTEND"), "{calendar}");
}

#[tokio::test]
async fn a_galaxy_confirms_only_the_invite_it_reviewed() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let (reviewed, other) = ("https://discord.gg/reviewed", "https://discord.gg/other");
    let discord = json!({
        "slug": "crafters", "name": "Crafters", "kind": "discord", "invite_url": reviewed
    });
    list_community(&mut mirren, discord).await;
    let confirm = async |body: Option<Value>| {
        let path = "/api/v1/origin/confirmations/crafters";
        let headers = platform.adapter_headers("lowlight");
        let mut galaxy = platform.browser();
        galaxy.send_with(Method::PUT, path, headers, body).await
    };
    let confirmed_by = async || {
        let answer = platform.browser().get("/api/v1/communities/crafters").await;
        let listing: Listing = answer.ok().json();
        let ListingDetail::Discord { confirmed_by, .. } = listing.detail else {
            panic!("expected a Discord listing");
        };
        confirmed_by
    };

    // The owner puts another server in the place of the one that the galaxy looked at.
    let community = "/api/v1/communities/crafters";
    let edit = json!({ "invite_url": other });
    mirren.patch(community, edit).await.ok();
    let late = confirm(Some(json!({ "invite_url": reviewed }))).await;
    assert_eq!(late.error(), refusal(409, "invite_changed"));
    assert!(confirmed_by().await.is_empty());

    // A galaxy has to say what it reviewed.
    for unclear in [
        None,
        Some(json!({})),
        Some(json!({ "invite_url": "crafters" })),
    ] {
        assert_eq!(confirm(unclear).await.status, StatusCode::BAD_REQUEST);
    }
    assert!(confirmed_by().await.is_empty());
    confirm(Some(json!({ "invite_url": other }))).await.ok();
    assert_eq!(confirmed_by().await, ["lowlight"]);

    mirren.delete(community).await.ok();
    let gone = confirm(Some(json!({ "invite_url": other }))).await;
    assert_eq!(gone.error(), refusal(404, "not_found"));
}

#[tokio::test]
async fn only_a_community_that_is_there_can_be_followed() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    for slug in ["there", "hidden", "deleted"] {
        let guild = json!({ "slug": slug, "name": slug, "kind": "guild" });
        list_community(&mut mirren, guild).await;
    }
    let notice = json!({ "slug": "expired", "name": "Drummer wanted", "kind": "looking_for" });
    list_community(&mut mirren, notice).await;
    let hide = json!({ "kind": "listing", "id": "hidden", "hidden": true });
    let mut operator = platform.browser();
    let hidden = operator.send_with(
        Method::POST,
        "/api/v1/admin/hidden",
        admin_headers(),
        Some(hide),
    );
    hidden.await.ok();
    mirren.delete("/api/v1/communities/deleted").await.ok();
    platform.advance(30 * DAY);
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;

    // The store decides this as it writes, whatever its caller has seen before.
    let store = &platform.app.store;
    sorrel
        .patch("/api/v1/me/passport", json!({ "published": true }))
        .await
        .ok();
    let account_id = store.public_profile("sorrel").unwrap().unwrap().account_id;
    let now = platform.app.clock.now();
    for slug in ["hidden", "deleted", "expired", "never"] {
        let target = json!({ "kind": "community", "id": slug });
        for list in ["follows", "reminders"] {
            let answer = sorrel
                .put(&format!("/api/v1/me/{list}"), target.clone())
                .await;
            assert_eq!(answer.error(), refusal(404, "not_found"), "{list} {slug}");
        }
        let target = Target::Community(slug.into());
        assert!(!store.add_follow(&account_id, &target, now).unwrap());
        assert!(!store.add_reminder(&account_id, &target, now).unwrap());
    }
    let there = Target::Community("there".into());
    for _ in 0..2 {
        assert!(store.add_follow(&account_id, &there, now).unwrap());
        assert!(store.add_reminder(&account_id, &there, now).unwrap());
    }
    assert_eq!(store.list_follows(&account_id).unwrap(), [there.clone()]);
    assert_eq!(store.list_reminders(&account_id).unwrap(), [there]);
}

/// The slugs that the directory finds.
async fn found(platform: &TestPlatform, query: &str) -> Vec<String> {
    let address = format!("/api/v1/communities{query}");
    let listings: Vec<Listing> = platform.browser().get(&address).await.ok().json();
    listings.into_iter().map(|listing| listing.slug).collect()
}

#[tokio::test]
async fn a_galaxys_own_tag_filters_the_directory_and_its_window_in_game() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    for (slug, tags) in [
        ("harbor-fair", json!(["lowlight/harbor-days", "crafting"])),
        ("tide-fair", json!(["tidewater/harbor-days"])),
        ("makers", json!(["crafting"])),
    ] {
        let guild = json!({ "slug": slug, "name": slug, "kind": "guild", "tags": tags });
        list_community(&mut mirren, guild).await;
    }
    // As a page encodes it, and as people write it.
    for tag in ["lowlight%2Fharbor-days", "lowlight/harbor-days"] {
        assert_eq!(
            found(&platform, &format!("?tag={tag}")).await,
            ["harbor-fair"]
        );
    }
    assert_eq!(
        found(&platform, "?tag=crafting").await,
        ["makers", "harbor-fair"]
    );
    assert_eq!(
        found(&platform, "?tag=tidewater%2Fharbor-days").await,
        ["tide-fair"]
    );
    assert!(found(&platform, "?tag=lowlight%2Fregatta").await.is_empty());

    // The tag that a listing shows is the one that finds it.
    let shown = platform
        .browser()
        .get("/api/v1/communities/harbor-fair")
        .await;
    let shown: Listing = shown.ok().json();
    let query = [("tag", shown.tags[0].id.as_str())];
    let url = reqwest::Url::parse_with_params("http://x/", query).unwrap();
    let query = format!("?{}", url.query().unwrap());
    assert_eq!(found(&platform, &query).await, ["harbor-fair"]);

    // The page shows the in-game window of the same tag beside the list.
    let window = async |tag: &str| {
        let address = format!("/api/v1/terminal/communities?tag={tag}");
        platform.browser().get(&address).await
    };
    let of_galaxy = window("lowlight%2Fharbor-days").await.ok();
    assert!(of_galaxy.body.contains("harbor-fair"), "{}", of_galaxy.body);
    assert!(!of_galaxy.body.contains("tide-fair") && !of_galaxy.body.contains("makers"));
    for unknown in ["gambling", "nowhere%2Fharbor-days", "lowlight%2F"] {
        let answer = window(unknown).await;
        assert_eq!(answer.error(), refusal(404, "not_found"), "{unknown}");
    }
}

#[tokio::test]
async fn a_discord_names_its_galaxies_and_only_a_galaxy_confirms_it() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let invite = "https://discord.gg/crafters";
    let discord = |galaxies: Value| {
        json!({
            "slug": "crafters", "name": "Crafters", "kind": "discord", "invite_url": invite,
            "galaxies": galaxies,
        })
    };
    let answer = mirren
        .post("/api/v1/communities", discord(json!(["nowhere"])))
        .await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
    let galaxies = json!(["lowlight", "tidewater", "lowlight"]);
    list_community(&mut mirren, discord(galaxies)).await;
    let detail = async || {
        let answer = platform.browser().get("/api/v1/communities/crafters").await;
        let listing: Listing = answer.ok().json();
        let ListingDetail::Discord {
            galaxies,
            confirmed_by,
            ..
        } = listing.detail
        else {
            panic!("expected a Discord listing");
        };
        (galaxies, confirmed_by)
    };
    let of = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
    assert_eq!(detail().await, (of(&["lowlight", "tidewater"]), of(&[])));

    // Found on the galaxies it names, and on one that confirms it without being named.
    let confirm = json!({ "invite_url": invite });
    let headers = platform.adapter_headers("emberwake");
    let path = "/api/v1/origin/confirmations/crafters";
    let mut origin = platform.browser();
    let answer = origin.send_with(Method::PUT, path, headers, Some(confirm));
    answer.await.ok();
    for galaxy in ["lowlight", "tidewater", "emberwake"] {
        let query = format!("?galaxy={galaxy}");
        assert_eq!(found(&platform, &query).await, ["crafters"], "{galaxy}");
    }
    assert!(found(&platform, "?galaxy=northstar").await.is_empty());
    let on = found(&platform, "?galaxy=lowlight&kind=discord").await;
    assert_eq!(on, ["crafters"]);

    // Naming other galaxies is no confirmation and withdraws none. Another invite does.
    let path = "/api/v1/communities/crafters";
    let edit = json!({ "galaxies": ["northstar"] });
    mirren.patch(path, edit).await.ok();
    assert_eq!(detail().await, (of(&["northstar"]), of(&["emberwake"])));
    assert!(found(&platform, "?galaxy=lowlight").await.is_empty());
    let edit = json!({ "invite_url": "https://discord.gg/elsewhere" });
    mirren.patch(path, edit).await.ok();
    assert_eq!(detail().await, (of(&["northstar"]), of(&[])));

    let guild = json!({ "slug": "a-guild", "name": "A guild", "kind": "guild" });
    list_community(&mut mirren, guild).await;
    let edit = json!({ "galaxies": ["northstar"] });
    let answer = mirren.patch("/api/v1/communities/a-guild", edit).await;
    assert_eq!(answer.error(), refusal(400, "invalid_request"));
}
