//! Holonet stories, guild publishing, personal feed union, lead-story order and Space stories.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::json;
use sg_platform::feed::PersonalFeed;
use sg_platform::store::SqliteStore;
use sg_platform_api::{
    Access, CommunityRef, Section, SpaceDirectory, SpaceRow, SpaceStatus, StoreError, Story,
    Target, NEXT_PAGE_HEADER,
};
use support::{header, refusal, TempDir, TestPlatform, ADMIN_TOKEN, START};

const HOUR: u64 = 60 * 60;

fn admin_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", header(&format!("Bearer {ADMIN_TOKEN}")));
    headers
}

#[derive(Clone, Default)]
struct MutableSpaces(Arc<Mutex<Vec<SpaceRow>>>);

impl MutableSpaces {
    fn new(rows: Vec<SpaceRow>) -> Self {
        Self(Arc::new(Mutex::new(rows)))
    }

    fn set(&self, rows: Vec<SpaceRow>) {
        *self.0.lock().unwrap() = rows;
    }
}

impl SpaceDirectory for MutableSpaces {
    fn rows(&self, _galaxy_id: Option<&str>, _now_unix: u64) -> Result<Vec<SpaceRow>, StoreError> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn terminal_rows(&self, galaxy_id: &str, now_unix: u64) -> Result<Vec<SpaceRow>, StoreError> {
        self.rows(Some(galaxy_id), now_unix)
    }

    fn terminal_preview(
        &self,
        galaxy_id: &str,
        now_unix: u64,
    ) -> Result<Vec<SpaceRow>, StoreError> {
        self.terminal_rows(galaxy_id, now_unix)
    }

    fn row(
        &self,
        space_id: &str,
        galaxy_id: Option<&str>,
        now_unix: u64,
    ) -> Result<Option<SpaceRow>, StoreError> {
        let mut rows = self.rows(galaxy_id, now_unix)?.into_iter();
        Ok(rows.find(|row| row.space_id == space_id))
    }

    fn next_date(&self, space_id: &str, now_unix: u64) -> Result<Option<u64>, StoreError> {
        let rows = self.0.lock().unwrap();
        Ok(rows
            .iter()
            .find(|r| r.space_id == space_id)
            .and_then(|r| match r.status {
                SpaceStatus::Scheduled { starts_at_unix, .. } if starts_at_unix > now_unix => {
                    Some(starts_at_unix)
                }
                _ => None,
            }))
    }

    fn nights_hosted(&self, _account_id: &str) -> Result<u32, StoreError> {
        Ok(0)
    }
}

fn space_row(space_id: &str, name: &str, status: SpaceStatus) -> SpaceRow {
    SpaceRow {
        space_id: space_id.into(),
        name: name.into(),
        blurb: format!("{name} blurb"),
        scene_id: "classic/cantina_s01".into(),
        hosted_by: None,
        access: Access::Public,
        opened_at_unix: matches!(status, SpaceStatus::Open { .. }).then_some(START),
        by_creator: false,
        status,
        entry: None,
    }
}

#[tokio::test]
async fn galaxies_publish_correct_and_withdraw_only_their_own_stories() {
    let spaces = MutableSpaces::default();
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            config.galaxies[2].tag_aliases =
                BTreeMap::from([("tinkerers".into(), "crafting".into())]);
        },
        |app| {
            app.spaces = Arc::new(spaces.clone());
        },
    )
    .await;

    let mut caller = platform.browser();
    let created = caller
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/droid-rules",
            platform.adapter_headers("emberwake"),
            Some(json!({
                "section": "galaxy_news",
                "headline": "New crafting rules for droid engineers go live this weekend",
                "summary": "Check the terminal for schematics.",
                "link": "https://emberwake.example/news/droid-rules",
                "tags": ["tinkerers", "emberwake/droids"]
            })),
        )
        .await;
    assert_eq!(created.status, StatusCode::CREATED);
    let story: Story = created.json();
    assert_eq!(story.story_id, "droid-rules");
    assert_eq!(story.galaxy_id.as_deref(), Some("emberwake"));
    assert_eq!(story.section, Section::GalaxyNews);
    assert_eq!(story.tags.len(), 2);
    assert_eq!(story.tags[0].id, "crafting");
    assert_eq!(story.tags[1].id, "emberwake/droids");

    // Another galaxy cannot overwrite or withdraw emberwake's story.
    let hijack = caller
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/droid-rules",
            platform.adapter_headers("lowlight"),
            Some(json!({
                "section": "galaxy_news",
                "headline": "Not yours"
            })),
        )
        .await;
    assert_eq!(hijack.error(), refusal(403, "not_owner"));

    let wrong_delete = caller
        .send_with(
            Method::DELETE,
            "/api/v1/origin/stories/droid-rules",
            platform.adapter_headers("lowlight"),
            None,
        )
        .await;
    assert_eq!(wrong_delete.error(), refusal(403, "not_owner"));

    // Invalid link and SharedSpace section are refused.
    let bad_link = caller
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/bad-link",
            platform.adapter_headers("emberwake"),
            Some(json!({
                "section": "galaxy_news",
                "headline": "Plain http link",
                "link": "http://emberwake.example/news"
            })),
        )
        .await;
    assert_eq!(bad_link.error(), refusal(400, "invalid_request"));

    let bad_section = caller
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/bad-sec",
            platform.adapter_headers("emberwake"),
            Some(json!({
                "section": "shared_space",
                "headline": "Cannot publish space stories"
            })),
        )
        .await;
    assert_eq!(bad_section.error(), refusal(400, "invalid_section"));

    // Emberwake corrects its own story (200 OK, original published_at preserved).
    platform.advance(60);
    let corrected = caller
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/droid-rules",
            platform.adapter_headers("emberwake"),
            Some(json!({
                "section": "galaxy_news",
                "headline": "Updated droid crafting rules go live Saturday",
                "tags": ["crafting"]
            })),
        )
        .await;
    assert_eq!(corrected.status, StatusCode::OK);
    let updated: Story = corrected.json();
    assert_eq!(
        updated.headline,
        "Updated droid crafting rules go live Saturday"
    );
    assert_eq!(updated.published_at_unix, START);

    // Emberwake withdraws its own story.
    caller
        .send_with(
            Method::DELETE,
            "/api/v1/origin/stories/droid-rules",
            platform.adapter_headers("emberwake"),
            None,
        )
        .await
        .ok();
    let feed: Vec<Story> = platform.browser().get("/api/v1/holonet").await.ok().json();
    assert!(feed.is_empty());
}

#[tokio::test]
async fn guild_owner_publishes_only_for_galaxy_with_confirmed_chapter() {
    let spaces = MutableSpaces::default();
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |_| {},
        |app| {
            app.spaces = Arc::new(spaces.clone());
        },
    )
    .await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;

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
            json!({ "galaxy_id": "tidewater" }),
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

    // Unconfirmed chapter on tidewater -> refused.
    let unconfirmed = mirren
        .post(
            "/api/v1/communities/the-long-table/stories",
            json!({
                "galaxy_id": "tidewater",
                "headline": "Too early"
            }),
        )
        .await;
    assert_eq!(unconfirmed.error(), refusal(403, "no_confirmed_chapter"));

    // Confirm tidewater chapter only.
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("tidewater"),
            Some(json!({ "origin_guild_id": "77", "members": 21 })),
        )
        .await
        .ok();

    // Non-owner cannot publish even for confirmed chapter.
    let not_owner = sorrel
        .post(
            "/api/v1/communities/the-long-table/stories",
            json!({
                "galaxy_id": "tidewater",
                "headline": "Not my guild"
            }),
        )
        .await;
    assert_eq!(not_owner.error(), refusal(403, "not_owner"));

    // Owner still cannot publish for unconfirmed lowlight or unclaimed emberwake.
    for galaxy_id in ["lowlight", "emberwake"] {
        let refused = mirren
            .post(
                "/api/v1/communities/the-long-table/stories",
                json!({
                    "galaxy_id": galaxy_id,
                    "headline": "No chapter here"
                }),
            )
            .await;
        assert_eq!(
            refused.error(),
            refusal(403, "no_confirmed_chapter"),
            "{galaxy_id}"
        );
    }

    // Owner publishes for confirmed tidewater chapter.
    let published: Story = mirren
        .post(
            "/api/v1/communities/the-long-table/stories",
            json!({
                "galaxy_id": "tidewater",
                "headline": "The Long Table's Tidewater chapter takes the weekend battlefield",
                "tags": ["pvp"]
            }),
        )
        .await
        .ok()
        .json();
    assert_eq!(published.section, Section::Guild);
    assert_eq!(published.galaxy_id.as_deref(), Some("tidewater"));
    assert_eq!(
        published.community,
        Some(CommunityRef {
            slug: "the-long-table".into(),
            name: "The Long Table".into(),
        })
    );
}

#[tokio::test]
async fn personal_feed_unions_follows_without_duplicates_and_falls_back_to_public() {
    let spaces = MutableSpaces::default();
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |_| {},
        |app| {
            app.spaces = Arc::new(spaces.clone());
        },
    )
    .await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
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
            json!({ "galaxy_id": "tidewater" }),
        )
        .await
        .ok();
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/chapters/the-long-table",
            platform.adapter_headers("tidewater"),
            Some(json!({ "origin_guild_id": "77", "members": 21 })),
        )
        .await
        .ok();

    let mut origin = platform.browser();
    // Story 1: Emberwake + crafting.
    origin
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/s1",
            platform.adapter_headers("emberwake"),
            Some(json!({
                "section": "galaxy_news",
                "headline": "Droid crafting rules",
                "tags": ["crafting"]
            })),
        )
        .await
        .ok();
    platform.advance(10);
    // Story 2: Tidewater + guild the-long-table + crafting (matches ALL three follows!).
    origin
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/s2",
            platform.adapter_headers("tidewater"),
            Some(json!({
                "section": "guild",
                "headline": "Long Table crafting night",
                "community": "the-long-table",
                "tags": ["crafting"]
            })),
        )
        .await
        .ok();
    platform.advance(10);
    // Story 3: Lowlight + player_city (unrelated to follows).
    origin
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/s3",
            platform.adapter_headers("lowlight"),
            Some(json!({
                "section": "player_city",
                "headline": "Harbor elects a new mayor"
            })),
        )
        .await
        .ok();

    // With nothing followed, personal feed falls back to the public feed (all 3 stories).
    let fallback: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert!(fallback.follows.is_empty());
    assert_eq!(fallback.lead.as_ref().unwrap().story_id, "s3");
    let fallback_ids: Vec<&str> = fallback
        .stories
        .iter()
        .map(|s| s.story_id.as_str())
        .collect();
    assert_eq!(fallback_ids, ["s2", "s1"]);

    // Follow tag crafting, galaxy tidewater, and community the-long-table.
    for target in [
        Target::Tag("crafting".into()),
        Target::Galaxy("tidewater".into()),
        Target::Community("the-long-table".into()),
    ] {
        mirren
            .put("/api/v1/me/follows", serde_json::to_value(target).unwrap())
            .await
            .ok();
    }
    let followed: Vec<Target> = mirren.get("/api/v1/me/follows").await.ok().json();
    assert_eq!(followed.len(), 3);

    let personal: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert_eq!(personal.lead.as_ref().unwrap().story_id, "s2");
    let rest_ids: Vec<&str> = personal
        .stories
        .iter()
        .map(|s| s.story_id.as_str())
        .collect();
    // s2 appeared once (as lead), s1 once (in stories), s3 excluded.
    assert_eq!(rest_ids, ["s1"]);

    // Unfollow everything (test both query and JSON body forms) -> falls back again.
    mirren
        .delete("/api/v1/me/follows?kind=tag&id=crafting")
        .await
        .ok();
    mirren
        .send(
            Method::DELETE,
            "/api/v1/me/follows",
            Some(json!({ "kind": "galaxy", "id": "tidewater" })),
        )
        .await
        .ok();
    mirren
        .delete("/api/v1/me/follows?kind=community&id=the-long-table")
        .await
        .ok();
    let again: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert_eq!(again.lead.as_ref().unwrap().story_id, "s3");
    assert_eq!(again.stories.len(), 2);
}

#[tokio::test]
async fn lead_story_order_covers_all_four_steps() {
    let spaces = MutableSpaces::new(vec![
        space_row(
            "space-open-followed",
            "Followed Open Cantina",
            SpaceStatus::Open {
                visitors: 4,
                max_visitors: 64,
                galaxies: BTreeSet::from(["lowlight".into()]),
            },
        ),
        space_row(
            "space-sched-followed",
            "Followed Tonight Hall",
            SpaceStatus::Scheduled {
                event_id: "ev-tonight".into(),
                starts_at_unix: START + 2 * HOUR,
                ends_at_unix: START + 5 * HOUR,
            },
        ),
        space_row(
            "space-open-other",
            "Unfollowed Busy Cantina",
            SpaceStatus::Open {
                visitors: 30,
                max_visitors: 64,
                galaxies: BTreeSet::from(["emberwake".into()]),
            },
        ),
        space_row(
            "space-far-followed",
            "Followed Next Week",
            SpaceStatus::Scheduled {
                event_id: "ev-far".into(),
                starts_at_unix: START + 48 * HOUR,
                ends_at_unix: START + 51 * HOUR,
            },
        ),
    ]);

    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |_| {},
        |app| {
            app.spaces = Arc::new(spaces.clone());
        },
    )
    .await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/news-1",
            platform.adapter_headers("emberwake"),
            Some(json!({ "section": "galaxy_news", "headline": "Older news" })),
        )
        .await
        .ok();
    platform.advance(10);
    platform
        .browser()
        .send_with(
            Method::PUT,
            "/api/v1/origin/stories/news-2",
            platform.adapter_headers("emberwake"),
            Some(json!({ "section": "galaxy_news", "headline": "Newest news" })),
        )
        .await
        .ok();

    for target in [
        Target::Space("space-open-followed".into()),
        Target::Space("space-sched-followed".into()),
        Target::Space("space-far-followed".into()),
        Target::Galaxy("emberwake".into()),
    ] {
        mirren
            .put("/api/v1/me/follows", serde_json::to_value(target).unwrap())
            .await
            .ok();
    }

    // Step 1: followed open Space wins.
    let feed1: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert_eq!(
        feed1.lead.unwrap().space_id.as_deref(),
        Some("space-open-followed")
    );

    // Step 2: close followed open Space -> followed Space opening within 24h beats unfollowed open Space.
    spaces.set(vec![
        space_row(
            "space-sched-followed",
            "Followed Tonight Hall",
            SpaceStatus::Scheduled {
                event_id: "ev-tonight".into(),
                starts_at_unix: START + 2 * HOUR,
                ends_at_unix: START + 5 * HOUR,
            },
        ),
        space_row(
            "space-open-other",
            "Unfollowed Busy Cantina",
            SpaceStatus::Open {
                visitors: 30,
                max_visitors: 64,
                galaxies: BTreeSet::from(["emberwake".into()]),
            },
        ),
        space_row(
            "space-far-followed",
            "Followed Next Week",
            SpaceStatus::Scheduled {
                event_id: "ev-far".into(),
                starts_at_unix: START + 48 * HOUR,
                ends_at_unix: START + 51 * HOUR,
            },
        ),
    ]);
    let feed2: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert_eq!(
        feed2.lead.unwrap().space_id.as_deref(),
        Some("space-sched-followed")
    );

    // Step 3: remove followed tonight Space -> unfollowed open Space beats newest story and far-future followed Space.
    spaces.set(vec![
        space_row(
            "space-open-other",
            "Unfollowed Busy Cantina",
            SpaceStatus::Open {
                visitors: 30,
                max_visitors: 64,
                galaxies: BTreeSet::from(["emberwake".into()]),
            },
        ),
        space_row(
            "space-far-followed",
            "Followed Next Week",
            SpaceStatus::Scheduled {
                event_id: "ev-far".into(),
                starts_at_unix: START + 48 * HOUR,
                ends_at_unix: START + 51 * HOUR,
            },
        ),
    ]);
    let feed3: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert_eq!(
        feed3.lead.unwrap().space_id.as_deref(),
        Some("space-open-other")
    );

    // Step 4: no open Spaces and no followed Space within 24h -> newest story leads.
    spaces.set(vec![space_row(
        "space-far-followed",
        "Followed Next Week",
        SpaceStatus::Scheduled {
            event_id: "ev-far".into(),
            starts_at_unix: START + 48 * HOUR,
            ends_at_unix: START + 51 * HOUR,
        },
    )]);
    let feed4: PersonalFeed = mirren.get("/api/v1/me/holonet").await.ok().json();
    assert_eq!(feed4.lead.unwrap().story_id, "news-2");
    let remaining: Vec<&str> = feed4.stories.iter().map(|s| s.story_id.as_str()).collect();
    assert_eq!(remaining, ["news-1"]);
}

#[tokio::test]
async fn shared_space_stories_come_from_space_directory_and_cancelled_event_disappears() {
    let spaces = MutableSpaces::new(vec![
        space_row(
            "tonight-cantina",
            "Tonight's Cantina",
            SpaceStatus::Scheduled {
                event_id: "ev-1".into(),
                starts_at_unix: START + 4 * HOUR,
                ends_at_unix: START + 7 * HOUR,
            },
        ),
        space_row(
            "next-week-hall",
            "Next Week Hall",
            SpaceStatus::Scheduled {
                event_id: "ev-2".into(),
                starts_at_unix: START + 48 * HOUR,
                ends_at_unix: START + 51 * HOUR,
            },
        ),
        space_row("offline-hall", "Offline Hall", SpaceStatus::Offline),
    ]);

    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |_| {},
        |app| {
            app.spaces = Arc::new(spaces.clone());
        },
    )
    .await;

    let mut visitor = platform.browser();
    let feed: Vec<Story> = visitor.get("/api/v1/holonet").await.ok().json();
    assert_eq!(feed.len(), 1);
    assert_eq!(feed[0].section, Section::SharedSpace);
    assert_eq!(feed[0].space_id.as_deref(), Some("tonight-cantina"));
    assert_eq!(feed[0].galaxy_id, None);

    // Cancel the event -> immediately gone on the next read.
    spaces.set(vec![space_row(
        "tonight-cantina",
        "Tonight's Cantina",
        SpaceStatus::Offline,
    )]);
    let after_cancel: Vec<Story> = visitor.get("/api/v1/holonet").await.ok().json();
    assert!(after_cancel.is_empty());
}

#[tokio::test]
async fn holonet_pagination_with_concurrent_inserts_and_hidden_stories() {
    let dir = TempDir::new();
    let db_path = dir.path("holonet.sqlite");
    let spaces = MutableSpaces::default();
    let platform = TestPlatform::start_with(
        SqliteStore::open(&db_path).unwrap(),
        |_| {},
        |app| {
            app.spaces = Arc::new(spaces.clone());
        },
    )
    .await;

    let mut origin = platform.browser();
    for i in 1..=5 {
        origin
            .send_with(
                Method::PUT,
                &format!("/api/v1/origin/stories/story-{i}"),
                platform.adapter_headers("lowlight"),
                Some(json!({
                    "section": "galaxy_news",
                    "headline": format!("Story {i}")
                })),
            )
            .await
            .ok();
    }

    // All 5 stories share the same timestamp; cursor pagination must still neither skip nor repeat.
    let mut visitor = platform.browser();
    let page1 = visitor.get("/api/v1/holonet?limit=2").await.ok();
    let cursor1 = page1.headers[NEXT_PAGE_HEADER].to_str().unwrap().to_owned();
    let ids1: Vec<String> = page1
        .json::<Vec<Story>>()
        .into_iter()
        .map(|s| s.story_id)
        .collect();
    assert_eq!(ids1, ["story-5", "story-4"]);

    // New stories arrive concurrently while paging.
    for i in 6..=7 {
        origin
            .send_with(
                Method::PUT,
                &format!("/api/v1/origin/stories/story-{i}"),
                platform.adapter_headers("lowlight"),
                Some(json!({
                    "section": "galaxy_news",
                    "headline": format!("Story {i}")
                })),
            )
            .await
            .ok();
    }

    let page2 = visitor
        .get(&format!("/api/v1/holonet?limit=2&before={cursor1}"))
        .await
        .ok();
    let cursor2 = page2.headers[NEXT_PAGE_HEADER].to_str().unwrap().to_owned();
    let ids2: Vec<String> = page2
        .json::<Vec<Story>>()
        .into_iter()
        .map(|s| s.story_id)
        .collect();
    assert_eq!(ids2, ["story-3", "story-2"]);

    let page3 = visitor
        .get(&format!("/api/v1/holonet?limit=2&before={cursor2}"))
        .await
        .ok();
    assert!(!page3.headers.contains_key(NEXT_PAGE_HEADER));
    let ids3: Vec<String> = page3
        .json::<Vec<Story>>()
        .into_iter()
        .map(|s| s.story_id)
        .collect();
    assert_eq!(ids3, ["story-1"]);

    // Hiding a story removes it.
    platform
        .browser()
        .send_with(
            Method::POST,
            "/api/v1/admin/hidden",
            admin_headers(),
            Some(json!({ "kind": "story", "id": "story-7", "hidden": true })),
        )
        .await
        .ok();
    let public: Vec<Story> = visitor.get("/api/v1/holonet").await.ok().json();
    assert!(!public.iter().any(|s| s.story_id == "story-7"));
    assert_eq!(public.len(), 6);
}

/// Publishes a numbered story of a galaxy.
async fn publish(platform: &TestPlatform, galaxy_id: &str, number: u32, tags: &[&str]) {
    let story = json!({
        "section": "galaxy_news",
        "headline": format!("Story {number}"),
        "tags": tags,
    });
    let path = format!("/api/v1/origin/stories/story-{number:03}");
    let headers = platform.adapter_headers(galaxy_id);
    platform
        .browser()
        .send_with(Method::PUT, &path, headers, Some(story))
        .await
        .ok();
}

#[tokio::test]
async fn every_way_to_read_the_feed_pages_through_many_stories() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |_| {},
        |app| app.spaces = Arc::new(MutableSpaces::default()),
    )
    .await;
    let id = |number: u32| format!("story-{number:03}");
    let (mut everything, mut crafting, mut tidewater) = (Vec::new(), Vec::new(), Vec::new());
    for number in 0..150 {
        // Several stories share each second, and the tags and galaxies overlap.
        platform.advance(u64::from(number % 4 == 0));
        let galaxy_id = if number % 3 == 0 {
            "tidewater"
        } else {
            "lowlight"
        };
        let tags: &[&str] = if number % 5 == 0 {
            &["pvp", "crafting"]
        } else {
            &["pilots"]
        };
        publish(&platform, galaxy_id, number, tags).await;
        everything.insert(0, id(number));
        if number % 5 == 0 {
            crafting.insert(0, id(number));
        }
        if number % 3 == 0 {
            tidewater.insert(0, id(number));
        }
    }
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    for target in [
        Target::Tag("crafting".into()),
        Target::Tag("pvp".into()),
        Target::Galaxy("tidewater".into()),
    ] {
        let target = serde_json::to_value(target).unwrap();
        mirren.put("/api/v1/me/follows", target).await.ok();
    }

    for (query, expected) in [
        ("", &everything),
        ("&tag=crafting", &crafting),
        ("&galaxy=tidewater", &tidewater),
    ] {
        let mut found = Vec::new();
        let mut before = String::new();
        loop {
            let address = format!("/api/v1/holonet?limit=7{query}{before}");
            let answer = platform.browser().get(&address).await.ok();
            let page: Vec<Story> = answer.json();
            assert!(page.len() <= 7);
            for story in &page {
                assert_eq!(
                    story.tags.len(),
                    if crafting.contains(&story.story_id) {
                        2
                    } else {
                        1
                    }
                );
            }
            found.extend(page.into_iter().map(|story| story.story_id));
            let Some(next) = answer.headers.get(NEXT_PAGE_HEADER) else {
                break;
            };
            before = format!("&before={}", next.to_str().unwrap());
        }
        assert_eq!(&found, expected, "{query}");
    }

    let mut followed: Vec<String> = everything
        .iter()
        .filter(|id| crafting.contains(id) || tidewater.contains(id))
        .cloned()
        .collect();
    let newest = followed.remove(0);
    let mut found = Vec::new();
    let mut before = String::new();
    loop {
        let address = format!("/api/v1/me/holonet?limit=7{before}");
        let answer = mirren.get(&address).await.ok();
        let feed: PersonalFeed = answer.json();
        assert_eq!(feed.lead.unwrap().story_id, newest);
        assert!(feed.stories.len() <= 7);
        found.extend(feed.stories.into_iter().map(|story| story.story_id));
        let Some(next) = answer.headers.get(NEXT_PAGE_HEADER) else {
            break;
        };
        before = format!("&before={}", next.to_str().unwrap());
    }
    assert_eq!(found, followed);
}

#[tokio::test]
async fn a_personal_feed_shows_each_open_room_once_while_visitors_come_and_go() {
    let spaces = MutableSpaces::default();
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |_| {},
        |app| app.spaces = Arc::new(spaces.clone()),
    )
    .await;
    let busiest = |busiest: u32| {
        let rooms = (1..=22).map(|number| {
            let status = SpaceStatus::Open {
                visitors: if number == busiest { 50 } else { 2 },
                max_visitors: 64,
                galaxies: BTreeSet::new(),
            };
            space_row(&format!("room-{number:02}"), "Room", status)
        });
        spaces.set(rooms.collect());
    };
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;

    // The lead moves to a room of the first page, and to the one that is left for the second.
    for (first_lead, second_lead) in [(1, 22), (22, 1), (2, 1), (1, 2)] {
        busiest(first_lead);
        let answer = mirren.get("/api/v1/me/holonet?limit=20").await.ok();
        let first: PersonalFeed = answer.json();
        assert_eq!(first.stories.len(), 20);
        let next = answer.headers[NEXT_PAGE_HEADER].to_str().unwrap();
        busiest(second_lead);
        let address = format!("/api/v1/me/holonet?limit=20&before={next}");
        let answer = mirren.get(&address).await.ok();
        assert!(!answer.headers.contains_key(NEXT_PAGE_HEADER));
        let second: PersonalFeed = answer.json();
        assert_eq!(first.lead, second.lead);

        let lead = first.lead.unwrap();
        assert_eq!(lead.space_id, Some(format!("room-{first_lead:02}")));
        let mut rooms: Vec<String> = [lead]
            .into_iter()
            .chain(first.stories)
            .chain(second.stories)
            .map(|story| story.space_id.unwrap())
            .collect();
        rooms.sort();
        let all: Vec<String> = (1..=22).map(|number| format!("room-{number:02}")).collect();
        assert_eq!(rooms, all, "{first_lead}, then {second_lead}");
    }

    // A cursor of the public feed says nothing about a lead.
    let answer = mirren.get("/api/v1/holonet?limit=20").await.ok();
    let public = answer.headers[NEXT_PAGE_HEADER].to_str().unwrap();
    let address = format!("/api/v1/me/holonet?before={public}");
    assert_eq!(
        mirren.get(&address).await.error(),
        refusal(400, "invalid_cursor")
    );
}

#[tokio::test]
async fn a_story_is_dated_by_the_platform() {
    let platform = TestPlatform::start().await;
    for published_at in [0, START, u64::MAX] {
        let story = json!({
            "section": "galaxy_news", "headline": "x", "published_at_unix": published_at
        });
        let headers = platform.adapter_headers("lowlight");
        let answer = platform
            .browser()
            .send_with(
                Method::PUT,
                "/api/v1/origin/stories/x",
                headers,
                Some(story),
            )
            .await;
        assert_eq!(answer.error(), refusal(400, "invalid_request"));
    }
    publish(&platform, "lowlight", 1, &[]).await;
    let feed: Vec<Story> = platform.browser().get("/api/v1/holonet").await.ok().json();
    let story = feed.iter().find(|story| story.story_id == "story-001");
    assert_eq!(story.unwrap().published_at_unix, START);
}
