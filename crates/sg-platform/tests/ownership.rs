//! Whose a character is: unlinking, linking again and changing hands, by code and by consent.
//!
//! A character is known by its galaxy and its canonical ID, however it was linked.

mod support;

use serde_json::{json, Value};
use sg_mock_origin::MockOrigin;
use sg_platform::auth::{random_id, TokenHash};
use sg_platform::store::{
    AccountStore, Asked, Identity, IdentityStore, KeepCodeOutcome, LinkCode, LinkStore, NewLink,
    NewShell, ProviderRef, SqliteStore,
};
use sg_platform_api::{OwnerPassport, PublicPassport};
use sg_proto::CharacterShell;
use support::{consent, refusal, Browser, Galaxies, TestPlatform, DANCER, SHADE, VOS};

const LOWLIGHT: &str = "/api/v1/me/links/lowlight";

/// The two ways to prove that a character is one's own.
#[derive(Clone, Copy, Debug)]
enum Way {
    Code,
    Website,
}

const WAYS: [Way; 2] = [Way::Code, Way::Website];

struct World {
    galaxies: Galaxies,
    platform: TestPlatform,
}

impl World {
    async fn new() -> Self {
        let galaxies = Galaxies::start().await;
        let platform = galaxies.platform(SqliteStore::in_memory().unwrap()).await;
        Self { galaxies, platform }
    }

    fn lowlight(&self) -> &MockOrigin {
        &self.galaxies.lowlight
    }

    /// Somebody with a public Passport.
    async fn player(&self, handle: &str) -> Browser {
        let mut browser = self.platform.browser();
        browser.sign_up(handle).await;
        browser.publish().await;
        browser
    }

    /// Links the characters of `station-mirren`, a moment after everything before it.
    async fn link(&self, player: &mut Browser, way: Way, characters: &[&str]) {
        self.platform.advance(1);
        match way {
            Way::Code => {
                for id in characters {
                    player.link_in_game(self.lowlight(), id).await;
                }
            }
            Way::Website => {
                let ends_at = player.link("lowlight", "station-mirren", characters).await;
                assert_eq!(ends_at, "/passport");
            }
        }
    }

    async fn public(&self, handle: &str) -> PublicPassport {
        let path = format!("/api/v1/passports/{handle}");
        self.platform.browser().get(&path).await.ok().json()
    }
}

fn names(passport: &OwnerPassport) -> Vec<&str> {
    let characters = passport.characters.iter();
    characters.map(|own| &own.character.name[..]).collect()
}

fn events(passport: &OwnerPassport) -> Vec<(&str, &str)> {
    let events = passport.link_events.iter();
    events
        .map(|event| (&event.event[..], &event.name[..]))
        .collect()
}

#[tokio::test]
async fn one_character_is_unlinked_and_comes_back_as_it_was_either_way() {
    for first in WAYS {
        for second in WAYS {
            let world = World::new().await;
            let mut mirren = world.player("mirren").await;
            world.link(&mut mirren, first, &[VOS, SHADE]).await;
            mirren.show("Mirren Vos", true).await;
            mirren.show("Shade", true).await;
            let before = mirren.passport().await;
            let public = world.public("mirren").await;
            assert_eq!(public.characters.len(), 2);
            assert_eq!(public.history.len(), 2);

            world.platform.advance(1);
            mirren.unlink("Mirren Vos").await;
            let own = mirren.passport().await;
            assert_eq!(names(&own), ["Shade"]);
            assert_eq!(own.unlinked.len(), 1);
            assert_eq!(own.unlinked[0], before.characters[0], "nothing is lost");
            let without = world.public("mirren").await;
            assert_eq!(without.characters.len(), 1);
            assert_eq!(without.history.len(), 1);
            assert_eq!(without.history[0].title, "Ran the Kessel route");

            world.link(&mut mirren, second, &[VOS, SHADE]).await;
            let after = mirren.passport().await;
            assert_eq!(after.characters, before.characters, "{first:?} {second:?}");
            assert!(after.unlinked.is_empty());
            assert_eq!(events(&after)[0], ("restored", "Mirren Vos"));
            assert_eq!(world.public("mirren").await, public);
        }
    }
}

#[tokio::test]
async fn a_whole_galaxy_is_unlinked_and_no_other() {
    let world = World::new().await;
    let mut mirren = world.player("mirren").await;
    world.link(&mut mirren, Way::Code, &[VOS]).await;
    world.link(&mut mirren, Way::Website, &[SHADE]).await;
    mirren.link_in_game(&world.galaxies.tidewater, DANCER).await;
    let entry = json!({ "title": "Plays slitherhorn, badly" });
    mirren.post("/api/v1/me/history", entry).await.ok();
    for name in ["Mirren Vos", "Shade", "Mirren"] {
        mirren.show(name, true).await;
    }

    let mut other = world.player("sorrel").await;
    let answer = other.delete(LOWLIGHT).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));
    let shade = mirren.shell_id("Shade").await;
    let answer = other
        .delete(&format!("/api/v1/me/characters/{shade}"))
        .await;
    assert_eq!(answer.error(), refusal(404, "not_found"));

    mirren.delete(LOWLIGHT).await.ok();
    let own = mirren.passport().await;
    assert_eq!(names(&own), ["Mirren"]);
    assert_eq!(own.unlinked.len(), 2);
    assert_eq!(own.links.len(), 1);
    let public = world.public("mirren").await;
    let titles: Vec<&str> = public
        .history
        .iter()
        .map(|entry| &entry.title[..])
        .collect();
    assert_eq!(
        titles,
        [
            "Founding member, The Long Table",
            "Plays slitherhorn, badly"
        ]
    );
    // There is nothing left to unlink, and what is unlinked cannot be shown.
    let answer = mirren.delete(LOWLIGHT).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));
    let path = format!("/api/v1/me/characters/{shade}/visibility");
    let answer = mirren.put(&path, json!({ "public": true })).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));

    // The export still has everything, and says so.
    let export: Value = mirren.get("/api/v1/me/export").await.ok().json();
    let characters = export["characters"].as_array().unwrap();
    let unlinked = characters.iter().filter(|c| c["unlinked_at_unix"].is_u64());
    assert_eq!((characters.len(), unlinked.count()), (3, 2));
}

#[tokio::test]
async fn a_character_moves_to_whoever_proves_it_last_with_signed_records_only() {
    for first in WAYS {
        for second in WAYS {
            for is_unlinked in [false, true] {
                moves(first, second, is_unlinked).await;
            }
        }
    }
}

async fn moves(first: Way, second: Way, is_unlinked: bool) {
    let world = World::new().await;
    let mut mirren = world.player("mirren").await;
    world.link(&mut mirren, first, &[VOS, SHADE]).await;
    mirren.show("Mirren Vos", true).await;
    mirren.show("Shade", true).await;
    let bio = json!({ "tagline": "Entertainer first." });
    mirren.patch("/api/v1/me/passport", bio).await.ok();
    let entry = json!({ "title": "Plays slitherhorn, badly" });
    mirren.post("/api/v1/me/history", entry).await.ok();
    let before = mirren.passport().await;
    if is_unlinked {
        mirren.unlink("Mirren Vos").await;
    }

    let mut sorrel = world.player("sorrel").await;
    world.link(&mut sorrel, second, &[VOS]).await;
    let new = sorrel.passport().await;
    assert_eq!(names(&new), ["Mirren Vos"]);
    let vos = &new.characters[0];
    assert!(!vos.public, "hidden until the new owner shows it");
    let titles: Vec<&str> = vos.history.iter().map(|entry| &entry.title[..]).collect();
    assert_eq!(titles, ["Master Musician"], "what the galaxy signed");
    assert!(new.as_others_see_it.history.is_empty(), "and nothing else");
    assert_eq!(new.as_others_see_it.tagline, "");
    assert_eq!(events(&new), [("linked", "Mirren Vos")]);
    // No address that Mirren gave out leads to Sorrel.
    let old = &before.characters[0];
    assert_ne!(vos.character.shell_id, old.character.shell_id);
    assert_ne!(vos.history[0].entry_id, old.history[0].entry_id);

    // Mirren keeps everything else and hears of it, but not from whom.
    let own = mirren.passport().await;
    assert_eq!(names(&own), ["Shade"]);
    assert!(own.unlinked.is_empty());
    assert_eq!(events(&own)[0], ("taken_over", "Mirren Vos"));
    let public = world.public("mirren").await;
    assert_eq!(public.tagline, "Entertainer first.");
    let titles: Vec<&str> = public
        .history
        .iter()
        .map(|entry| &entry.title[..])
        .collect();
    assert_eq!(titles, ["Ran the Kessel route", "Plays slitherhorn, badly"]);
    let whole = mirren.get("/api/v1/me/export").await.ok().body;
    assert!(!whole.contains("sorrel"));
    let theirs = sorrel.get("/api/v1/me/export").await.ok().body;
    assert!(!theirs.contains("slitherhorn") && !theirs.contains("\"mirren\""));

    // Mirren cannot touch it any more, and gets it back only with a proof of their own.
    let path = format!("/api/v1/me/characters/{}", old.character.shell_id);
    let answer = mirren.delete(&path).await;
    assert_eq!(answer.error(), refusal(404, "not_found"));
    sorrel.show("Mirren Vos", true).await;
    world.link(&mut mirren, first, &[VOS, SHADE]).await;
    assert_eq!(names(&mirren.passport().await), ["Shade", "Mirren Vos"]);
    assert!(sorrel.passport().await.characters.is_empty());
    assert!(world.public("sorrel").await.characters.is_empty());
    let public = world.public("mirren").await;
    assert_eq!(public.characters.len(), 1, "it starts hidden once more");
}

#[tokio::test]
async fn a_refresh_leaves_alone_what_its_game_account_does_not_know() {
    let world = World::new().await;
    let mut mirren = world.player("mirren").await;
    // Linked by code from another game account.
    mirren.link_in_game(world.lowlight(), support::OTHER).await;
    world.link(&mut mirren, Way::Website, &[VOS]).await;
    world.link(&mut mirren, Way::Website, &[SHADE]).await;
    let own = mirren.passport().await;
    assert_eq!(names(&own), ["Other", "Shade"]);
    assert_eq!(own.unlinked[0].character.name, "Mirren Vos");
}

#[tokio::test]
async fn memberships_wait_for_the_same_owner_and_do_not_move() {
    let world = World::new().await;
    let mut mirren = world.player("mirren").await;
    let mut guild = world.player("brannoc").await;
    let table = json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" });
    guild.post("/api/v1/communities", table).await.ok();
    let table = "/api/v1/communities/the-long-table";
    let chapter = json!({ "galaxy_id": "lowlight" });
    let path = format!("{table}/chapters");
    guild.post(&path, chapter).await.ok();
    let confirmed = json!({ "origin_guild_id": "77", "members": 38 });
    let headers = world.platform.adapter_headers("lowlight");
    let path = "/api/v1/origin/chapters/the-long-table";
    let mut galaxy = world.platform.browser();
    let confirm = galaxy.send_with(reqwest::Method::PUT, path, headers, Some(confirmed));
    confirm.await.ok();

    world.link(&mut mirren, Way::Code, &[VOS]).await;
    mirren.show("Mirren Vos", true).await;
    let shell_id = mirren.shell_id("Mirren Vos").await;
    let join = json!({ "shell_id": shell_id, "on_roster": true, "on_passport": true });
    let path = "/api/v1/me/memberships/the-long-table";
    mirren.put(path, join).await.ok();
    let sight = async || {
        let guild = world.platform.browser().get(table).await.ok().body;
        let roster = format!("{table}/roster");
        let roster = world.platform.browser().get(&roster).await.ok().body;
        let on_roster = roster.contains("Mirren Vos");
        assert!(
            guild.contains("\"members\":38"),
            "the chapter stays: {guild}"
        );
        (on_roster, world.public("mirren").await.communities.len())
    };
    assert_eq!(sight().await, (true, 1));
    mirren.unlink("Mirren Vos").await;
    assert_eq!(sight().await, (false, 0));
    world.link(&mut mirren, Way::Code, &[VOS]).await;
    assert_eq!(sight().await, (true, 1));

    let store = &world.platform.app.store;
    let earlier = store.next_number().unwrap();
    let mut sorrel = world.player("sorrel").await;
    world.link(&mut sorrel, Way::Code, &[VOS]).await;
    sorrel.show("Mirren Vos", true).await;
    assert_eq!(sight().await, (false, 0));
    assert!(world.public("sorrel").await.communities.is_empty());

    // Sorrel joins as well. A proof by Mirren from before that arrives now, and takes nothing away.
    let shell_id = sorrel.shell_id("Mirren Vos").await;
    let join = json!({ "shell_id": shell_id, "on_roster": true, "on_passport": true });
    sorrel.put(path, join).await.ok();
    let late = |proof: u64| NewLink {
        galaxy_id: "lowlight".into(),
        subject: Some("station-mirren".into()),
        characters: vec![NewShell {
            shell: CharacterShell {
                canonical_character_id: VOS.into(),
                origin_galaxy_id: "lowlight".into(),
                display_name: "Mirren Vos".into(),
                ..Default::default()
            },
            origin_guild_id: None,
            history: Vec::new(),
        }],
        proved_at: 0,
        asked: Some(Asked {
            started: proof,
            proof,
        }),
    };
    let session = TokenHash::of(&mirren.cookies["sg_session"]);
    store.save_link(&late(earlier), &session, 0).unwrap();
    assert!(mirren.passport().await.characters.is_empty());
    let public = world.public("sorrel").await;
    assert_eq!((public.characters.len(), public.communities.len()), (1, 1));
    assert_eq!(sight().await.0, true);
}

#[tokio::test]
async fn a_closed_galaxy_can_be_unlinked_and_keeps_its_records() {
    let dir = support::TempDir::new();
    let path = dir.path("platform.sqlite");
    let galaxies = Galaxies::start().await;
    let platform = galaxies.platform(SqliteStore::open(&path).unwrap()).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    mirren.link_in_game(&galaxies.lowlight, VOS).await;
    platform.stop().await;
    galaxies.lowlight.stop().await;

    let platform = TestPlatform::start_with(
        SqliteStore::open(&path).unwrap(),
        |config| {
            let lowlight = config.galaxies.iter_mut();
            let mut lowlight = lowlight.filter(|galaxy| galaxy.galaxy_id == "lowlight");
            lowlight.next().unwrap().status = sg_platform::config::GalaxyStatus::Closed;
        },
        |_| {},
    )
    .await;
    let mut mirren = platform.browser();
    mirren.sign_in("mirren").await;
    assert_eq!(names(&mirren.passport().await), ["Mirren Vos"]);
    mirren.delete(LOWLIGHT).await.ok();
    let own = mirren.passport().await;
    assert!(own.characters.is_empty() && own.links.is_empty());
    assert_eq!(own.unlinked[0].history.len(), 1);
    let answer = mirren
        .post("/api/v1/me/links", json!({ "galaxy_id": "lowlight" }))
        .await;
    assert_eq!(answer.error(), refusal(409, "galaxy_closed"));
}

/// Whoever is asked last, the character ends up on one Passport.
#[tokio::test(flavor = "multi_thread")]
async fn a_race_for_a_character_has_one_winner() {
    let world = World::new().await;
    let mut mirren = world.player("mirren").await;
    let mut sorrel = world.player("sorrel").await;
    for round in 0..10 {
        let mut tries = Vec::new();
        for player in [&mut mirren, &mut sorrel] {
            let code = player.link_code(None).await;
            let url = player.start_link("lowlight").await;
            let back = consent(&url, "station-mirren", &[VOS], "allow").await;
            let mut tab = player.clone();
            tries.push(tokio::spawn(async move {
                tab.follow(&back).await;
            }));
            let client = sg_platform_api::client::PlatformClient::new(&world.platform.public_url);
            let token = world.platform.adapter_token("lowlight");
            let client = client.unwrap().with_adapter_token("lowlight", token);
            let claim = json!({
                "code": code, "canonical_character_id": VOS, "display_name": "Mirren Vos",
            });
            let claim = serde_json::from_value(claim).unwrap();
            tries.push(tokio::spawn(async move {
                client.claim_link(&claim).await.unwrap();
            }));
        }
        for one in tries {
            one.await.unwrap();
        }
        let (one, other) = (mirren.passport().await, sorrel.passport().await);
        let holders = [&one, &other].map(|own| names(own).len());
        assert_eq!(holders.iter().sum::<usize>(), 1);
        let winner = if holders[0] == 1 { &one } else { &other };
        let loser = if holders[0] == 1 { &other } else { &one };
        assert_ne!(events(winner)[0].0, "taken_over");
        assert!(events(loser)
            .first()
            .is_none_or(|event| event.0 == "taken_over"));
        // A claim in the game is limited by character.
        if round % 8 == 7 {
            world.platform.advance(10 * 60);
        }
    }
}

/// A proof that was on its way for long does not undo what happened since, all within one second.
#[test]
fn an_older_proof_never_wins() {
    const NOW: u64 = 100;
    let store = SqliteStore::in_memory().unwrap();
    let [mirren, sorrel] = ["mirren", "sorrel"].map(|handle| support::add_account(&store, handle));
    let claim = |session: &TokenHash, proof: u64| {
        let link = NewLink {
            galaxy_id: "lowlight".into(),
            subject: None,
            characters: vec![NewShell {
                shell: CharacterShell {
                    canonical_character_id: VOS.into(),
                    origin_galaxy_id: "lowlight".into(),
                    display_name: format!("Vos by {proof}"),
                    ..Default::default()
                },
                origin_guild_id: None,
                history: Vec::new(),
            }],
            proved_at: NOW,
            asked: Some(Asked {
                started: proof,
                proof,
            }),
        };
        let code = TokenHash::of(&format!("{proof} {:?}", session.as_bytes()));
        let kept = LinkCode {
            code,
            code_id: random_id(),
            session: *session,
            galaxy_id: None,
            expires_at_unix: 1_000,
        };
        assert_eq!(
            store.keep_link_code(&kept, NOW).unwrap(),
            KeepCodeOutcome::Kept
        );
        assert!(store.claim_link(&code, &link, NOW).unwrap());
    };
    let owner = || {
        let of = |session: &TokenHash| {
            let account = store.session(session, NOW).unwrap().unwrap();
            let own = store.own_passport(&account.account_id);
            own.unwrap().unwrap().characters.pop()
        };
        [of(&mirren), of(&sorrel)].map(|own| own.map(|own| own.character.name))
    };
    let vos = |proof: u64| Some(format!("Vos by {proof}"));
    let next = || store.next_number().unwrap();

    let (first, second, third) = (next(), next(), next());
    claim(&mirren, first);
    claim(&sorrel, third);
    assert_eq!(owner(), [None, vos(third)]);
    claim(&mirren, second);
    assert_eq!(owner(), [None, vos(third)], "older than Sorrel's proof");

    let (early, late) = (next(), next());
    claim(&sorrel, late);
    claim(&sorrel, early);
    assert_eq!(owner(), [None, vos(late)], "older news about the same");

    let (before, other) = (next(), next());
    let account = store.session(&sorrel, NOW).unwrap().unwrap().account_id;
    assert!(store.unlink_galaxy(&account, "lowlight", NOW).unwrap());
    claim(&sorrel, before);
    assert_eq!(owner(), [None, None], "older than the unlink");
    claim(&mirren, other);
    assert_eq!(
        owner(),
        [vos(other), None],
        "later than Sorrel's proof, and Sorrel's unlink is about Sorrel's links"
    );
    // The whole galaxy was unlinked, so this holds for what was unlinked before that as well.
    let late = next();
    claim(&sorrel, late);
    assert!(store.unlink_galaxy(&account, "lowlight", NOW).unwrap());
    let under_way = next();
    assert!(!store.unlink_galaxy(&account, "lowlight", NOW).unwrap());
    claim(&sorrel, under_way);
    assert_eq!(owner(), [None, None], "older than the second unlink");
    let after = next();
    claim(&mirren, after);
    assert_eq!(owner(), [vos(after), None]);
}

/// The Platform does not keep what a game account shared for ever, but its effect stays.
#[test]
fn what_was_left_out_long_ago_stays_unlinked() {
    const HOURS: u64 = 60 * 60;
    let store = SqliteStore::in_memory().unwrap();
    let mirren = support::add_account(&store, "mirren");
    let next = || store.next_number().unwrap();
    let share = |ids: &[&str], started: u64, now: u64| {
        let characters = ids.iter().map(|id| NewShell {
            shell: CharacterShell {
                canonical_character_id: (*id).into(),
                origin_galaxy_id: "lowlight".into(),
                display_name: (*id).into(),
                ..Default::default()
            },
            origin_guild_id: None,
            history: Vec::new(),
        });
        let link = NewLink {
            galaxy_id: "lowlight".into(),
            subject: Some("station-mirren".into()),
            characters: characters.collect(),
            proved_at: now,
            asked: Some(Asked {
                started,
                proof: next(),
            }),
        };
        store.save_link(&link, &mirren, now).unwrap();
    };
    let account = store.session(&mirren, 0).unwrap().unwrap().account_id;
    let linked = || {
        let own = store.own_passport(&account).unwrap().unwrap().characters;
        own.into_iter().map(|own| own.character).collect::<Vec<_>>()
    };

    share(&[VOS, SHADE], next(), 0);
    share(&[SHADE], next(), 0);
    let under_way = next();
    let shade = linked().pop().unwrap();
    assert!(store
        .unlink_character(&account, &shade.shell_id, 0)
        .unwrap());
    for hours in [0, 2, 4] {
        share(&[VOS, SHADE], under_way, hours * HOURS);
        assert!(linked().is_empty(), "after {hours} hours");
    }
}

/// A character that only a code has named stays when a game account leaves it out, and what the
/// galaxy says about it later does not change that, however long it takes.
#[test]
fn what_is_told_later_does_not_change_an_earlier_choice() {
    let hour = 60 * 60;
    for later in [1, hour - 1, hour, 2 * hour] {
        let store = SqliteStore::in_memory().unwrap();
        let mirren = support::add_account(&store, "mirren");
        let account = store.session(&mirren, 0).unwrap().unwrap().account_id;
        let next = || store.next_number().unwrap();
        let link = |subject: Option<&str>, ids: &[&str], started: u64| NewLink {
            galaxy_id: "lowlight".into(),
            subject: subject.map(str::to_owned),
            characters: ids
                .iter()
                .map(|id| NewShell {
                    shell: CharacterShell {
                        canonical_character_id: (*id).into(),
                        origin_galaxy_id: "lowlight".into(),
                        display_name: (*id).into(),
                        ..Default::default()
                    },
                    origin_guild_id: None,
                    history: Vec::new(),
                })
                .collect(),
            proved_at: 0,
            asked: Some(Asked {
                started,
                proof: next(),
            }),
        };
        let linked = || {
            let own = store.own_passport(&account).unwrap().unwrap().characters;
            own.into_iter().map(|own| own.character).collect::<Vec<_>>()
        };

        let by_code = link(None, &[VOS], next());
        store.save_link(&by_code, &mirren, 0).unwrap();
        let on_the_website = link(Some("station-mirren"), &[SHADE], next());
        store.save_link(&on_the_website, &mirren, 0).unwrap();
        let under_way = next();
        let shade = linked().pop().unwrap();
        assert!(store
            .unlink_character(&account, &shade.shell_id, 0)
            .unwrap());
        // As a sign-in, which leaves nothing out.
        let identity = Identity {
            provider: ProviderRef {
                kind: "origin".into(),
                id: "lowlight".into(),
            },
            subject: "station-mirren".into(),
            label: String::new(),
            verified_email: None,
            credential: String::new(),
        };
        let answer = link(Some("station-mirren"), &[VOS], under_way);
        store
            .attach_identity(&mirren, &identity, Some(&answer), later)
            .unwrap();
        let names: Vec<_> = linked().into_iter().map(|own| own.name).collect();
        assert_eq!(names, [VOS], "after {later} seconds");
    }
}

/// Two sessions happen to get the same code.
#[test]
fn a_code_never_takes_the_place_of_somebody_elses() {
    const NOW: u64 = 100;
    let store = SqliteStore::in_memory().unwrap();
    let [mirren, sorrel] = ["mirren", "sorrel"].map(|handle| support::add_account(&store, handle));
    let keep = |session: TokenHash, code_id: &str| {
        let code = LinkCode {
            code: TokenHash::of("the same"),
            code_id: code_id.into(),
            session,
            galaxy_id: None,
            expires_at_unix: 1_000,
        };
        store.keep_link_code(&code, NOW).unwrap()
    };
    assert_eq!(keep(mirren, "one"), KeepCodeOutcome::Kept);
    assert_eq!(keep(sorrel, "two"), KeepCodeOutcome::Taken);
    assert!(store.link_code(&mirren, "one", NOW).unwrap().is_some());
    assert!(store.link_code(&sorrel, "two", NOW).unwrap().is_none());
    assert_eq!(keep(mirren, "three"), KeepCodeOutcome::Kept, "its own");
}
