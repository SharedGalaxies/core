//! Interests on a Passport, and being found by them, which nobody is who has not asked for it.

mod support;

use reqwest::StatusCode;
use serde_json::{json, Value};
use sg_platform::store::{HiddenKind, SqliteStore};
use sg_platform_api::client::{PeopleQuery, PlatformClient};
use sg_platform_api::{OwnerPassport, Person, PublicPassport, Tag, NEXT_PAGE_HEADER};
use support::{refusal, Browser, TestPlatform};

const PASSPORT: &str = "/api/v1/me/passport";
const PEOPLE: &str = "/api/v1/people";

async fn edit(player: &mut Browser, edit: Value) -> OwnerPassport {
    player.patch(PASSPORT, edit).await.ok().json()
}

/// Somebody with a public Passport who wants to be found, by one character on Lowlight.
async fn findable(platform: &TestPlatform, handle: &str, interests: &[&str]) -> Browser {
    let mut player = platform.browser();
    player.sign_up(handle).await;
    let name = format!("{handle} of Lowlight");
    platform.link(&player, "lowlight", &format!("ll-{handle}"), &name);
    player.show(&name, true).await;
    let choice = json!({ "published": true, "discoverable": true, "interests": interests });
    edit(&mut player, choice).await;
    player
}

async fn people(platform: &TestPlatform, query: &str) -> Vec<Person> {
    let address = format!("{PEOPLE}{query}");
    platform.browser().get(&address).await.ok().json()
}

async fn handles(platform: &TestPlatform, query: &str) -> Vec<String> {
    let people = people(platform, query).await.into_iter();
    people.map(|found| found.person.handle).collect()
}

fn ids(tags: &[Tag]) -> Vec<&str> {
    tags.iter().map(|tag| tag.id.as_str()).collect()
}

#[tokio::test]
async fn nobody_is_found_who_has_not_asked_for_it() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    platform.link(&mirren, "lowlight", "501", "Mirren Vos");
    let own = edit(&mut mirren, json!({"interests": ["crafting"]})).await;
    assert!(!own.discoverable, "it is off until it is turned on");

    // Every one of the three has to be there: a public Passport, a character, and the choice.
    assert!(people(&platform, "").await.is_empty());
    mirren.publish().await;
    mirren.show("Mirren Vos", true).await;
    assert!(people(&platform, "").await.is_empty());
    edit(&mut mirren, json!({"discoverable": true})).await;
    assert_eq!(handles(&platform, "").await, ["mirren"]);

    mirren.show("Mirren Vos", false).await;
    assert!(people(&platform, "").await.is_empty());
    mirren.show("Mirren Vos", true).await;
    edit(&mut mirren, json!({"published": false})).await;
    assert!(people(&platform, "").await.is_empty());
    mirren.publish().await;
    assert_eq!(handles(&platform, "").await, ["mirren"]);

    // The operator can take someone out, and so can they.
    let store = &platform.app.store;
    let hide = |hidden| store.set_hidden(HiddenKind::Passport, "mirren", hidden);
    hide(true).unwrap();
    assert!(people(&platform, "").await.is_empty());
    hide(false).unwrap();
    edit(&mut mirren, json!({"discoverable": false})).await;
    assert!(people(&platform, "").await.is_empty());
    // Their Passport stays as public as it was, and does not say what they chose.
    let passport = platform.browser().get("/api/v1/passports/mirren").await;
    assert!(!passport.ok().body.contains("discoverable"));
}

#[tokio::test]
async fn people_are_found_by_interest_galaxy_and_name() {
    let platform = TestPlatform::start().await;
    let mut mirren = findable(&platform, "mirren", &["lowlight/harbor-days", "crafting"]).await;
    platform.link(&mirren, "tidewater", "tw-1", "Tide Dancer");
    mirren.show("Tide Dancer", true).await;
    findable(&platform, "sorrel", &["crafting"]).await;
    findable(&platform, "brannoc", &[]).await;

    let everyone = ["brannoc", "mirren", "sorrel"];
    for (query, expected) in [
        ("", &everyone[..]),
        ("?tag=&galaxy=&q=", &everyone),
        ("?tag=crafting", &["mirren", "sorrel"]),
        ("?tag=lowlight%2Fharbor-days", &["mirren"]),
        ("?tag=tidewater%2Fharbor-days", &[]),
        ("?tag=pvp", &[]),
        ("?galaxy=lowlight", &everyone),
        ("?galaxy=tidewater", &["mirren"]),
        ("?galaxy=emberwake", &[]),
        ("?q=SORR", &["sorrel"]),
        ("?q=tide%20dan", &["mirren"]),
        ("?q=100%25", &[]),
        ("?tag=crafting&galaxy=tidewater&q=mirren", &["mirren"]),
        ("?tag=crafting&galaxy=tidewater&q=sorrel", &[]),
    ] {
        assert_eq!(handles(&platform, query).await, expected, "{query}");
    }

    let found = people(&platform, "?q=mirren").await.remove(0);
    let names: Vec<_> = found.characters.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["mirren of Lowlight", "Tide Dancer"]);
    assert_eq!(ids(&found.interests), ["lowlight/harbor-days", "crafting"]);
    assert_eq!(found.interests[0].label, "Harbor days");

    let client = PlatformClient::new(&platform.public_url).unwrap();
    let query = PeopleQuery {
        tag: Some("lowlight/harbor-days".into()),
        ..Default::default()
    };
    assert_eq!(client.people(&query).await.unwrap().items, [found]);
}

#[tokio::test]
async fn a_hidden_character_is_not_found_and_not_hinted_at() {
    let platform = TestPlatform::start().await;
    let chosen = ["crafting"];
    let mut mirren = findable(&platform, "mirren", &chosen).await;
    let everywhere = [
        "",
        "?galaxy=tidewater",
        "?tag=tidewater%2Fdrum-circle",
        "?tag=crafting",
        "?q=shade",
        "?limit=1",
    ];
    let mut before = Vec::new();
    for query in everywhere {
        let mut answer = platform.browser().get(&format!("{PEOPLE}{query}")).await;
        answer.headers.remove("date");
        before.push(answer);
    }
    let passport = platform.browser().get("/api/v1/passports/mirren").await;

    platform.link(&mirren, "tidewater", "tw-9", "Shade");
    let interests = json!({"interests": ["tidewater/drum-circle", "crafting"]});
    let own = edit(&mut mirren, interests).await;
    // The owner sees what they chose, and that others do not.
    assert_eq!(ids(&own.interests), ["tidewater/drum-circle", "crafting"]);
    assert_eq!(ids(&own.as_others_see_it.interests), chosen);
    for (query, before) in everywhere.iter().zip(&before) {
        let mut answer = platform.browser().get(&format!("{PEOPLE}{query}")).await;
        answer.headers.remove("date");
        assert_eq!(answer, *before, "{query}");
    }
    let again = platform.browser().get("/api/v1/passports/mirren").await;
    assert_eq!(again.body, passport.body);

    mirren.show("Shade", true).await;
    assert_eq!(handles(&platform, everywhere[1]).await, ["mirren"]);
    assert_eq!(handles(&platform, everywhere[2]).await, ["mirren"]);
}

#[tokio::test]
async fn pages_go_by_handle_and_a_cursor_names_only_who_was_on_the_page() {
    let platform = TestPlatform::start().await;
    // These three would come first, in the middle and last, and are on no page.
    for handle in ["aaron", "mmm", "zed"] {
        let mut hidden = findable(&platform, handle, &["crafting"]).await;
        hidden.show(&format!("{handle} of Lowlight"), false).await;
    }
    for handle in ["sorrel", "brannoc", "mirren"] {
        findable(&platform, handle, &["crafting"]).await;
    }
    let mut query = "?tag=crafting&limit=1".to_owned();
    let mut found = Vec::new();
    loop {
        let answer = platform.browser().get(&format!("{PEOPLE}{query}")).await;
        let page: Vec<Person> = answer.clone().ok().json();
        assert_eq!(page.len(), 1);
        found.push(page[0].person.handle.clone());
        let Some(next) = answer.headers.get(NEXT_PAGE_HEADER) else {
            break;
        };
        let next = next.to_str().unwrap();
        assert_eq!(
            next,
            sg_platform::feed::encode_cursor("p", &found[found.len() - 1])
        );
        query = format!("?tag=crafting&limit=1&before={next}");
    }
    assert_eq!(found, ["brannoc", "mirren", "sorrel"]);

    let mut visitor = platform.browser();
    let roster_cursor = sg_platform::feed::encode_cursor("r", "mirren");
    for before in ["mirren", "!", &roster_cursor] {
        let answer = visitor.get(&format!("{PEOPLE}?before={before}")).await;
        assert_eq!(answer.error(), refusal(400, "invalid_cursor"), "{before}");
    }
    let none = visitor.get(&format!("{PEOPLE}?limit=0")).await;
    assert_eq!(none.error(), refusal(400, "invalid_request"));
}

#[tokio::test]
async fn interests_are_known_tags_of_the_network_and_of_linked_galaxies() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            let aliases = &mut config.galaxies[0].tag_aliases;
            aliases.insert("musicians".into(), "entertainers".into());
        },
        |_| {},
    )
    .await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    edit(&mut mirren, json!({"interests": ["crafting"]})).await;
    let six: Vec<String> = (0..6).map(|n| format!("lowlight/tag-{n}")).collect();
    for (interests, refused) in [
        (json!(["bounty-hunting"]), refusal(400, "unknown_tag")),
        (json!(["nowhere/crafting"]), refusal(400, "invalid_request")),
        (json!(["lowlight/Harbor"]), refusal(400, "invalid_request")),
        (json!(six), refusal(400, "invalid_request")),
        (
            json!(["pvp", "lowlight/harbor-days"]),
            refusal(409, "galaxy_not_linked"),
        ),
    ] {
        let both = json!({"interests": interests, "role": "Smuggler"});
        let answer = mirren.patch(PASSPORT, both).await;
        assert_eq!(answer.error(), refused, "{interests}");
    }
    let own = mirren.passport().await;
    assert_eq!(ids(&own.interests), ["crafting"], "all or nothing");
    assert_eq!(own.as_others_see_it.role, "");

    // A galaxy's name for a network tag means that tag, and stays the galaxy's.
    platform.link(&mirren, "lowlight", "501", "Mirren Vos");
    let interests = json!(["lowlight/musicians", "entertainers", "lowlight/harbor-days"]);
    let own = edit(&mut mirren, json!({ "interests": interests })).await;
    assert_eq!(
        ids(&own.interests),
        ["lowlight/musicians", "entertainers", "lowlight/harbor-days"]
    );
    // An edit of something else leaves them, and an empty list takes them away.
    let own = edit(&mut mirren, json!({"role": "Entertainer"})).await;
    assert_eq!(own.interests.len(), 3);
    assert!(edit(&mut mirren, json!({"interests": []}))
        .await
        .interests
        .is_empty());
}

/// Lowlight calls the network's `entertainers` its musicians. Only somebody who plays there can say
/// so, and somebody who hides that they do must not be given away by it.
#[tokio::test]
async fn an_interest_by_a_galaxys_own_name_is_hidden_with_the_characters_there() {
    let platform = TestPlatform::start_with(
        SqliteStore::in_memory().unwrap(),
        |config| {
            for (galaxy, alias) in [(0, "musicians"), (1, "bands")] {
                let aliases = &mut config.galaxies[galaxy].tag_aliases;
                aliases.insert(alias.into(), "entertainers".into());
            }
        },
        |_| {},
    )
    .await;
    let interests = json!({"interests": ["lowlight/musicians", "crafting"]});
    // Sorrel plays nowhere else, and is on no list whatever the interest.
    let mut sorrel = platform.browser();
    sorrel.sign_up("sorrel").await;
    platform.link(&sorrel, "lowlight", "502", "Hidden Tane");
    edit(
        &mut sorrel,
        json!({"published": true, "discoverable": true}),
    )
    .await;
    edit(&mut sorrel, interests.clone()).await;
    // Mirren is on it for another galaxy.
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    platform.link(&mirren, "lowlight", "501", "Hidden Vos");
    platform.link(&mirren, "tidewater", "tw-1", "Tide Dancer");
    mirren.show("Tide Dancer", true).await;
    let choice = json!({"published": true, "discoverable": true, "interests": ["crafting"]});
    edit(&mut mirren, choice).await;

    const SAME: [&str; 3] = ["entertainers", "lowlight/musicians", "tidewater/bands"];
    let public = async || {
        let mut visitor = platform.browser();
        let mut answers = Vec::new();
        for query in ["", "?tag=crafting", "?galaxy=lowlight", "?galaxy=tidewater"] {
            answers.push(visitor.get(&format!("{PEOPLE}{query}")).await.ok().body);
        }
        for tag in SAME {
            let found = visitor.get(&format!("{PEOPLE}?tag={tag}")).await.ok().body;
            assert_eq!(found, "[]", "{tag}");
        }
        answers.push(visitor.get("/api/v1/passports/mirren").await.ok().body);
        answers
    };
    let before = public().await;
    assert!(before[0].contains("mirren") && !before[0].contains("sorrel"));
    let own = edit(&mut mirren, interests).await;
    assert_eq!(ids(&own.interests), ["lowlight/musicians", "crafting"]);
    assert_eq!(ids(&own.as_others_see_it.interests), ["crafting"]);
    assert_eq!(public().await, before, "nobody else can tell");

    // Once the character is shown, any of the names finds the player.
    mirren.show("Hidden Vos", true).await;
    for tag in SAME {
        assert_eq!(handles(&platform, &format!("?tag={tag}")).await, ["mirren"]);
    }
    mirren.show("Hidden Vos", false).await;
    assert_eq!(public().await, before);
    // The network's own name for it says nothing about any galaxy.
    edit(&mut mirren, json!({"interests": ["entertainers"]})).await;
    assert_eq!(handles(&platform, "?tag=entertainers").await, ["mirren"]);
}

#[tokio::test]
async fn unlinking_a_galaxy_takes_its_interests_along() {
    let platform = TestPlatform::start().await;
    let interests = ["lowlight/harbor-days", "crafting"];
    let mut mirren = findable(&platform, "mirren", &interests).await;
    platform.link(&mirren, "tidewater", "tw-1", "Tide Dancer");
    let more = json!({"interests": ["lowlight/harbor-days", "tidewater/regatta", "crafting"]});
    let own = edit(&mut mirren, more).await;
    assert_eq!(own.links.len(), 2);
    let answer = mirren.delete("/api/v1/me/links/lowlight").await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    let own = mirren.passport().await;
    assert_eq!(ids(&own.interests), ["tidewater/regatta", "crafting"]);
    assert!(
        people(&platform, "").await.is_empty(),
        "no character is left"
    );
}

#[tokio::test]
async fn the_export_holds_every_interest_and_the_choice_to_be_found() {
    let platform = TestPlatform::start().await;
    let mut mirren = findable(&platform, "mirren", &["crafting"]).await;
    platform.link(&mirren, "tidewater", "tw-9", "Shade");
    let interests = json!({"interests": ["tidewater/drum-circle", "crafting"]});
    edit(&mut mirren, interests).await;
    let export: Value = mirren.get("/api/v1/me/export").await.ok().json();
    let passport: OwnerPassport = serde_json::from_value(export["passport"].clone()).unwrap();
    assert!(passport.discoverable);
    assert_eq!(
        ids(&passport.interests),
        ["tidewater/drum-circle", "crafting"]
    );
    let public: PublicPassport = platform
        .browser()
        .get("/api/v1/passports/mirren")
        .await
        .ok()
        .json();
    assert_eq!(passport.as_others_see_it, public);

    assert_eq!(
        mirren.delete("/api/v1/me").await.status,
        StatusCode::NO_CONTENT
    );
    assert!(people(&platform, "").await.is_empty());
    // Whoever has the handle next starts without any of it.
    mirren.sign_up("mirren").await;
    let own = mirren.passport().await;
    assert!(own.interests.is_empty() && !own.discoverable);
}
