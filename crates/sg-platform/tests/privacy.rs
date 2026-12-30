//! Nobody but the owner can learn that a hidden Character Shell exists.
//!
//! Two Platforms start from the same database. On one, two players then link hidden characters with
//! history and a guild. Every public and origin route in the router has to answer both the same.

mod support;

use reqwest::header::HeaderMap;
use reqwest::Method;
use serde_json::{json, Value};
use sg_mock_origin::MockPlayer;
use sg_platform::routes::{Caller, RouteInfo};
use sg_platform::store::SqliteStore;
use sg_platform_api::{PublicPassport, NEXT_PAGE_HEADER};
use support::{
    refusal, Answer, Browser, Galaxies, TempDir, TestPlatform, DANCER, OTHER, SHADE, VOS,
};

struct Twins {
    galaxies: Galaxies,
    without: TestPlatform,
    with: TestPlatform,
    /// Something for every path parameter, IDs of hidden things among them.
    ids: Vec<String>,
    _directory: TempDir,
}

const LONG_TABLE: &str = "the-long-table";

/// Puts a player on the roster of The Long Table with one of their characters.
async fn join(browser: &mut Browser, character: &str) {
    let shell_id = browser.shell_id(character).await;
    let member = json!({ "shell_id": shell_id, "on_roster": true, "on_passport": true });
    let path = format!("/api/v1/me/memberships/{LONG_TABLE}");
    browser.put(&path, member).await.ok();
}

async fn twins() -> Twins {
    let galaxies = Galaxies::start().await;
    galaxies.lowlight.update(|galaxy| {
        let mut drummer = galaxy.character("ll-brannoc", "Brannoc Tal", "Drummer");
        drummer.origin_guild_id = Some("77".into());
        galaxy.players.push(MockPlayer {
            name: "station-brannoc".into(),
            subject: "brannoc's subject".into(),
            characters: vec![drummer],
        });
    });
    galaxies.tidewater.update(|galaxy| {
        let drummer = galaxy.character("tw-brannoc", "Night Drum", "");
        galaxy.players.push(MockPlayer {
            name: "tide-brannoc".into(),
            subject: "brannoc's subject".into(),
            characters: vec![drummer],
        });
    });
    let directory = TempDir::new();
    let (one, two) = (directory.path("one.sqlite"), directory.path("two.sqlite"));
    let platform = galaxies.platform(SqliteStore::open(&one).unwrap()).await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren.publish().await;
    mirren.link("lowlight", "station-mirren", &[VOS]).await;
    mirren.link("tidewater", "tide-mirren", &[DANCER]).await;
    mirren.show("Mirren Vos", true).await;
    mirren.show("Mirren", true).await;
    let own_words = json!({"title": "Plays slitherhorn, badly"});
    mirren.post("/api/v1/me/history", own_words).await.ok();
    // Sorrel's only character will be a hidden one.
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;
    sorrel.publish().await;
    let mut brannoc = platform.browser();
    brannoc.sign_up("brannoc").await;
    brannoc.publish().await;
    brannoc
        .link("lowlight", "station-brannoc", &["ll-brannoc"])
        .await;
    brannoc.show("Brannoc Tal", true).await;
    // All of them want to be found.
    for (player, interests) in [
        (&mut mirren, json!(["lowlight/harbor-days", "crafting"])),
        (&mut sorrel, json!(["crafting"])),
        (&mut brannoc, json!(["crafting", "pilots"])),
    ] {
        let choice = json!({ "discoverable": true, "interests": interests });
        player.patch("/api/v1/me/passport", choice).await.ok();
    }
    let guild = json!({ "slug": LONG_TABLE, "name": "The Long Table", "kind": "guild" });
    mirren.post("/api/v1/communities", guild).await.ok();
    let claim = json!({ "galaxy_id": "lowlight" });
    let chapters = format!("/api/v1/communities/{LONG_TABLE}/chapters");
    mirren.post(&chapters, claim).await.ok();
    let chapter = json!({ "origin_guild_id": "77", "members": 38 });
    platform
        .browser()
        .send_with(
            Method::PUT,
            &format!("/api/v1/origin/chapters/{LONG_TABLE}"),
            platform.adapter_headers("lowlight"),
            Some(chapter),
        )
        .await
        .ok();
    let sessions = (mirren.cookies, sorrel.cookies, brannoc.cookies);
    platform.stop().await;
    std::fs::copy(&one, &two).unwrap();

    let without = galaxies.platform(SqliteStore::open(&one).unwrap()).await;
    let with = galaxies.platform(SqliteStore::open(&two).unwrap()).await;
    galaxies.lowlight.update(|galaxy| {
        let mut other = galaxy.players[1].characters[0].clone();
        other.origin_guild_id = Some("77".into());
        other.history = vec![galaxy.attest(&other, "ll-r9", "A secret deed", "2020")];
        galaxy.players[1].characters[0] = other;
    });
    for (platform, ticked) in [(&without, &[VOS][..]), (&with, &[VOS, SHADE])] {
        let mut mirren = platform.browser();
        mirren.cookies = sessions.0.clone();
        mirren.link("lowlight", "station-mirren", ticked).await;
    }
    // Mirren showed a character more once and has unlinked it.
    let mut mirren = with.browser();
    mirren.cookies = sessions.0.clone();
    galaxies.tidewater.update(|galaxy| {
        let mut past = galaxy.character("tw-past", "A Past Life", "Pilot");
        past.history = vec![galaxy.attest(&past, "tw-r9", "Another secret deed", "2021")];
        galaxy.players[0].characters.push(past);
    });
    mirren.link_in_game(&galaxies.tidewater, "tw-past").await;
    mirren.show("A Past Life", true).await;
    mirren.unlink("A Past Life").await;
    let mut sorrel = with.browser();
    sorrel.cookies = sessions.1;
    sorrel.link("lowlight", "station-other", &[OTHER]).await;
    let hidden_interest = json!({"interests": ["lowlight/harbor-days", "crafting"]});
    sorrel
        .patch("/api/v1/me/passport", hidden_interest)
        .await
        .ok();
    // Brannoc shows a character of one galaxy and hides that they are on another.
    let mut brannoc = with.browser();
    brannoc.cookies = sessions.2.clone();
    brannoc
        .link("tidewater", "tide-brannoc", &["tw-brannoc"])
        .await;
    let interests = json!({"interests": ["crafting", "tidewater/drum-circle", "pilots"]});
    brannoc.patch("/api/v1/me/passport", interests).await.ok();
    // The hidden member comes before the others in every order there is.
    join(&mut sorrel, "Other").await;
    for platform in [&without, &with] {
        for (session, character) in [(&sessions.0, "Mirren Vos"), (&sessions.2, "Brannoc Tal")] {
            let mut member = platform.browser();
            member.cookies = session.clone();
            join(&mut member, character).await;
        }
    }

    let mut ids: Vec<String> = [
        "mirren",
        "sorrel",
        "brannoc",
        "nobody",
        "lowlight",
        "spaces",
        "communities",
        SHADE,
        OTHER,
        "tw-past",
        LONG_TABLE,
    ]
    .map(str::to_owned)
    .into();
    let mut mirren = with.browser();
    mirren.cookies = sessions.0;
    for browser in [&mut mirren, &mut sorrel] {
        let passport = browser.passport().await;
        assert!(passport
            .characters
            .iter()
            .any(|c| !c.public && !c.history.is_empty()));
        for character in passport.characters.into_iter().chain(passport.unlinked) {
            ids.push(character.character.shell_id);
            ids.extend(character.history.into_iter().map(|entry| entry.entry_id));
        }
    }
    Twins {
        galaxies,
        without,
        with,
        ids,
        _directory: directory,
    }
}

/// Every address of a route, with each ID in each place.
fn addresses(route: &RouteInfo, ids: &[String]) -> Vec<String> {
    if !route.path.contains('{') {
        return vec![route.path.to_owned()];
    }
    let fill = |id: &String| {
        let parts = route.path.split('/').map(|part| {
            if part.starts_with('{') {
                id.as_str()
            } else {
                part
            }
        });
        parts.collect::<Vec<_>>().join("/")
    };
    ids.iter().map(fill).collect()
}

/// An answer without the time it was given.
fn undated(mut answer: Answer) -> Answer {
    answer.headers.remove("date");
    answer
}

#[tokio::test]
async fn hidden_characters_change_no_public_answer_and_none_to_a_galaxy() {
    let twins = twins().await;
    let routes = twins.with.routes();
    let watched: Vec<&RouteInfo> = routes
        .iter()
        .filter(|route| route.caller != Caller::Player)
        .collect();
    let reads = |route: &&&RouteInfo| route.method == Method::GET;
    assert!(watched.iter().filter(reads).count() >= 20);

    let bodies = [
        json!({}),
        json!({"canonical_character_id": SHADE, "origin_guild_id": "guild-of-shade"}),
    ];
    let mut found = 0;
    for route in watched {
        let galaxies: &[Option<&str>] = match route.caller {
            Caller::OriginGalaxy => &[Some("lowlight"), Some("tidewater"), Some("northstar")],
            _ => &[None],
        };
        let (queries, bodies): (&[&str], Vec<Option<Value>>) = if route.method == Method::GET {
            let queries = &[
                "",
                "?galaxy=lowlight",
                "?q=shade",
                "?kind=guild&limit=1",
                "?limit=1",
                "?galaxy=tidewater",
                "?tag=crafting&limit=1",
                "?tag=lowlight%2Fharbor-days",
                "?tag=tidewater%2Fdrum-circle",
                "?q=drum",
            ];
            (queries, vec![None])
        } else {
            (&[""], bodies.iter().cloned().map(Some).collect())
        };
        for address in addresses(route, &twins.ids) {
            for (query, body) in queries
                .iter()
                .flat_map(|query| bodies.iter().map(move |body| (query, body)))
            {
                for galaxy_id in galaxies {
                    let ask = async |platform: &TestPlatform| {
                        let headers = galaxy_id
                            .map_or_else(HeaderMap::new, |id| platform.adapter_headers(id));
                        let address = format!("{address}{query}");
                        let mut browser = platform.browser();
                        let method = route.method.clone();
                        undated(
                            browser
                                .send_with(method, &address, headers, body.clone())
                                .await,
                        )
                    };
                    let (without, with) = (ask(&twins.without).await, ask(&twins.with).await);
                    assert_eq!(without, with, "{} {address}{query}", route.method);
                    found += u32::from(with.status.is_success());
                }
            }
        }
    }
    // The comparison is worth something only if there was something to see.
    assert!(found > 10, "{found}");
}

#[tokio::test]
async fn a_hidden_member_leaves_no_trace_in_the_pages_of_a_roster() {
    let twins = twins().await;
    let roster = format!("/api/v1/communities/{LONG_TABLE}/roster?limit=1");
    let mut address = roster.clone();
    let mut names = Vec::new();
    loop {
        let without = undated(twins.without.browser().get(&address).await);
        let with = undated(twins.with.browser().get(&address).await);
        assert_eq!(without, with, "{address}");
        let page: Vec<Value> = with.json();
        assert_eq!(page.len(), 1);
        names.push(page[0]["person"]["handle"].as_str().unwrap().to_owned());
        let Some(next) = with.headers.get(NEXT_PAGE_HEADER) else {
            break;
        };
        address = format!("{roster}&before={}", next.to_str().unwrap());
    }
    assert_eq!(names, ["brannoc", "mirren"]);
}

#[tokio::test]
async fn a_hidden_character_leaves_no_trace_in_the_pages_of_people() {
    let twins = twins().await;
    for (filter, expected) in [
        ("", &["brannoc", "mirren"][..]),
        ("&tag=crafting", &["brannoc", "mirren"]),
        ("&galaxy=lowlight", &["brannoc", "mirren"]),
        ("&galaxy=tidewater", &["mirren"]),
        ("&tag=lowlight%2Fharbor-days", &["mirren"]),
        ("&tag=tidewater%2Fdrum-circle", &[]),
        ("&q=drum", &[]),
    ] {
        let first = format!("/api/v1/people?limit=1{filter}");
        let mut address = first.clone();
        let mut found = Vec::new();
        loop {
            let without = undated(twins.without.browser().get(&address).await);
            let with = undated(twins.with.browser().get(&address).await);
            assert_eq!(without, with, "{address}");
            let page: Vec<Value> = with.json();
            found.extend(page.iter().map(|one| one["person"]["handle"].clone()));
            let Some(next) = with.headers.get(NEXT_PAGE_HEADER) else {
                break;
            };
            address = format!("{first}&before={}", next.to_str().unwrap());
        }
        assert_eq!(found, expected, "{filter}");
    }
}

#[tokio::test]
async fn the_comparison_would_notice_a_character_that_is_not_hidden() {
    let twins = twins().await;
    let mut visitor = twins.with.browser();
    let before = undated(visitor.get("/api/v1/passports/mirren").await);
    let store = &twins.with.app.store;
    let account = store.public_profile("mirren").unwrap().unwrap().account_id;
    let hidden = store.own_characters(&account).unwrap();
    let hidden = hidden.iter().find(|character| !character.public).unwrap();
    let shell_id = &hidden.character.shell_id;
    assert!(store
        .set_character_public(&account, shell_id, true)
        .unwrap());
    let after = undated(visitor.get("/api/v1/passports/mirren").await);
    assert_ne!(before, after);
    drop(twins.galaxies);
}

#[tokio::test]
async fn hidden_unpublished_and_never_existing_proofs_look_the_same() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    browser.link("lowlight", "station-mirren", &[VOS]).await;
    let entry_id = browser.passport().await.characters[0].history[0]
        .entry_id
        .clone();
    let proof = format!("/api/v1/attestations/{entry_id}");
    let mut visitor = platform.browser();
    let nothing = undated(visitor.get("/api/v1/attestations/nothing").await);
    assert_eq!(nothing.error(), refusal(404, "not_found"));

    assert_eq!(undated(visitor.get(&proof).await), nothing);
    browser.publish().await;
    assert_eq!(undated(visitor.get(&proof).await), nothing);
    browser.show("Mirren Vos", true).await;
    visitor.get(&proof).await.ok();
    let unpublish = json!({"published": false});
    browser.patch("/api/v1/me/passport", unpublish).await.ok();
    assert_eq!(undated(visitor.get(&proof).await), nothing);
    browser.publish().await;
    browser.show("Mirren Vos", false).await;
    assert_eq!(undated(visitor.get(&proof).await), nothing);
}

#[tokio::test]
async fn being_signed_in_changes_nothing_on_a_public_page() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    browser.publish().await;
    browser
        .link("lowlight", "station-mirren", &[VOS, SHADE])
        .await;
    browser.show("Mirren Vos", true).await;
    let own = undated(browser.get("/api/v1/passports/mirren").await);
    let public = undated(platform.browser().get("/api/v1/passports/mirren").await);
    assert_eq!(own, public);
    let preview = browser.passport().await.as_others_see_it;
    assert_eq!(public.json::<PublicPassport>(), preview);
}

#[tokio::test]
async fn nobody_can_touch_another_players_character() {
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
    let mut browser = platform.browser();
    browser.sign_up("mirren").await;
    browser.link("lowlight", "station-mirren", &[SHADE]).await;
    let shell_id = browser.shell_id("Shade").await;
    let mut other = platform.browser();
    other.sign_up("sorrel").await;
    let show = json!({"public": true});
    let theirs = format!("/api/v1/me/characters/{shell_id}/visibility");
    let nobodys = "/api/v1/me/characters/nothing/visibility";
    let refused = undated(other.put(&theirs, show.clone()).await);
    assert_eq!(refused, undated(other.put(nobodys, show).await));
    assert_eq!(refused.error(), refusal(404, "not_found"));
    assert!(!browser.passport().await.characters[0].public);
}
