//! A database of an earlier version, brought up to date.

mod support;

use std::path::Path;

use reqwest::StatusCode;
use rusqlite::{params, Connection};
use serde_json::json;
use sg_modules::{
    GalaxySupport, ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_platform::app::App;
use sg_platform::auth::TokenHash;
use sg_platform::config::Config;
use sg_platform::reminders::InboxItem;
use sg_platform::store::{
    Asked, Choice, CreatorStore, LinkOutcome, LinkStore, NewLink, NewShell, SpaceStore, SqliteStore,
};
use sg_platform_api::{Listing, ListingDetail, Person, PublicPassport, Rule, Story, Target};
use sg_proto::CharacterShell;
use support::{refusal, Answer, Browser, TempDir, TestPlatform, START};

const HOUR: u64 = 60 * 60;
/// What this program brings every database to.
const CURRENT: u32 = 10;
/// 2100-12-31, which is after any day that this test can run on and the last one that version 4 can
/// show. The upgrade reads the real clock.
const SESSION: u64 = 4_133_894_400;

const MIGRATIONS: [&str; 9] = [
    include_str!("../migrations/0001_accounts.sql"),
    include_str!("../migrations/0002_directory.sql"),
    include_str!("../migrations/0003_spaces.sql"),
    include_str!("../migrations/0004_names_and_replay.sql"),
    include_str!("../migrations/0005_immutable_identities.sql"),
    include_str!("../migrations/0006_people_and_recovery.sql"),
    include_str!("../migrations/0007_requirements_and_policies.sql"),
    include_str!("../migrations/0008_creator_spaces.sql"),
    include_str!("../migrations/0009_unified_names.sql"),
];

const INTERIM_V4_MIGRATION: &str = include_str!("fixtures/0004_r3_b167b3c.sql");

fn migrate_to_interim_v4(db: &Connection) {
    db.pragma_update(None, "foreign_keys", true).unwrap();
    let applied: usize = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    for migration in &MIGRATIONS[applied..3] {
        db.execute_batch(migration).unwrap();
    }
    db.execute_batch(INTERIM_V4_MIGRATION).unwrap();
    db.pragma_update(None, "user_version", 4).unwrap();
}

/// Brings a database to `version` as the program of that time did, with foreign keys on.
fn migrate(db: &Connection, version: usize) {
    db.pragma_update(None, "foreign_keys", true).unwrap();
    let applied: usize = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    for migration in &MIGRATIONS[applied..version] {
        db.execute_batch(migration).unwrap();
    }
    db.pragma_update(None, "user_version", version).unwrap();
}

/// An account that is signed in with its ID as the session.
fn add_account(db: &Connection, account_id: &str, handle: &str) {
    db.execute(
        "INSERT INTO accounts (account_id, handle, display_name, created_at)
         VALUES (?1, ?2, ?2, ?3)",
        params![account_id, handle, START],
    )
    .unwrap();
    db.execute(
        "INSERT INTO sessions (token_hash, account_id, expires_at) VALUES (?1, ?2, ?3)",
        params![
            TokenHash::of(account_id).as_bytes(),
            account_id,
            2 * SESSION
        ],
    )
    .unwrap();
}

fn add_playgroup(db: &Connection, owner_id: &str, slug: &str, created_at: u64) {
    db.execute(
        "INSERT INTO listings (slug, owner_account_id, kind, name, created_at)
         VALUES (?1, ?2, 'playgroup', ?1, ?3)",
        params![slug, owner_id, created_at],
    )
    .unwrap();
    db.execute(
        "INSERT INTO playgroup_sessions (listing_slug, starts_at) VALUES (?1, ?2)",
        params![slug, SESSION],
    )
    .unwrap();
}

/// Follows a target and, where that is possible, sets a reminder of it.
fn subscribe(db: &Connection, account_id: &str, kind: &str, id: &str) {
    for table in ["follows", "reminders"] {
        if table == "reminders" && !["community", "space"].contains(&kind) {
            continue;
        }
        db.execute(
            &format!(
                "INSERT INTO {table} (account_id, target_kind, target_id) VALUES (?1, ?2, ?3)"
            ),
            [account_id, kind, id],
        )
        .unwrap();
    }
}

/// What version 3 left behind for `mirren`, who had a Playgroup, a notice and the schedule of the
/// cantina, and who deleted all of it. `brannoc` has the same and still does.
fn version_3(path: &Path) {
    let db = Connection::open(path).unwrap();
    migrate(&db, 3);
    for handle in ["mirren", "brannoc", "sorrel"] {
        add_account(&db, &format!("id-{handle}"), handle);
    }
    for (owner, playgroup, notice) in [
        ("brannoc", "clinic", "notice"),
        ("mirren", "old-clinic", "old-notice"),
    ] {
        add_playgroup(&db, &format!("id-{owner}"), playgroup, START);
        db.execute(
            "INSERT INTO listings (slug, owner_account_id, kind, name, expires_at, created_at)
             VALUES (?1, 'id-' || ?2, 'looking_for', ?1, ?3, ?4)",
            params![notice, owner, 2 * SESSION, START],
        )
        .unwrap();
        db.execute(
            "INSERT INTO notice_replies
                 (reply_id, listing_slug, listing_name, recipient_account_id, sender_account_id,
                  sender_handle, message, created_at)
             VALUES (?1, ?1, ?1, 'id-' || ?2, 'id-sorrel', 'sorrel', 'For ' || ?2, ?3)",
            params![notice, owner, START],
        )
        .unwrap();
        subscribe(&db, "id-sorrel", "community", playgroup);
    }
    // Without foreign keys, so that the reply stays behind as well.
    db.pragma_update(None, "foreign_keys", false).unwrap();
    db.execute_batch(
        "DELETE FROM listings WHERE owner_account_id = 'id-mirren';
         DELETE FROM sessions WHERE account_id = 'id-mirren';
         DELETE FROM accounts WHERE account_id = 'id-mirren';",
    )
    .unwrap();
}

async fn platform(path: &Path) -> TestPlatform {
    let cantina = |config: &mut Config| {
        let space = json!({
            "space_id": "cantina",
            "node_id": "node-1",
            "name": "Cantina",
            "scene_id": "classic/cantina_s01",
            "schedulers": ["mirren", "brannoc"],
            "opening": "scheduled",
            "access": { "kind": "public" },
        });
        config.spaces = vec![serde_json::from_value(space).unwrap()];
    };
    let live = |app: &mut App| app.spaces = app.live.clone();
    TestPlatform::start_with(SqliteStore::open(path).unwrap(), cantina, live).await
}

/// A browser with the session that [`add_account`] made.
fn signed_in(platform: &TestPlatform, account_id: &str) -> Browser {
    let mut browser = platform.browser();
    let cookies = &mut browser.cookies;
    cookies.insert("sg_session".into(), account_id.into());
    browser
}

async fn subscriptions(browser: &mut Browser) -> [Vec<Target>; 2] {
    let follows = browser.get("/api/v1/me/follows").await.ok().json();
    let reminders = browser.get("/api/v1/me/reminders").await.ok().json();
    [follows, reminders]
}

async fn add_date(browser: &mut Browser, hour: u64) -> Answer {
    let starts_at = START + hour * HOUR;
    let when = json!({ "starts_at_unix": starts_at, "ends_at_unix": starts_at + HOUR });
    browser.post("/api/v1/spaces/cantina/events", when).await
}

async fn community(owner: &mut Browser, slug: &str, kind: &str) -> Answer {
    let mut listing = json!({ "slug": slug, "name": "Another", "kind": kind });
    if kind == "playgroup" {
        listing["next_sessions"] = json!([SESSION]);
    }
    owner.post("/api/v1/communities", listing).await
}

#[tokio::test]
async fn nobody_inherits_from_names_that_an_earlier_version_gave_up() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    version_3(&path);
    let platform = platform(&path).await;

    // Somebody else takes all the names that Mirren had.
    let mut successor = platform.browser();
    successor.sign_up("mirren").await;
    for (slug, kind) in [("old-clinic", "playgroup"), ("old-notice", "looking_for")] {
        let answer = community(&mut successor, slug, kind).await;
        assert_eq!(answer.error(), refusal(409, "slug_taken"));
    }
    // Even if the slugs could be had, nothing hangs on them any more.
    let db = Connection::open(&path).unwrap();
    db.execute("DELETE FROM retired_slugs", []).unwrap();
    for (slug, kind) in [("old-clinic", "playgroup"), ("old-notice", "looking_for")] {
        community(&mut successor, slug, kind).await.ok();
    }
    let mut sorrel = signed_in(&platform, "id-sorrel");
    let clinic = vec![Target::Community("clinic".into())];
    assert_eq!(subscriptions(&mut sorrel).await, [clinic.clone(), clinic]);
    platform.advance(SESSION - START);
    assert_eq!(
        successor.get("/api/v1/me/inbox").await.status,
        StatusCode::UNAUTHORIZED
    );
    let mut brannoc = signed_in(&platform, "id-brannoc");
    let inbox: Vec<InboxItem> = brannoc.get("/api/v1/me/inbox").await.ok().json();
    assert!(
        matches!(&inbox[..], [InboxItem::Reply { message, .. }] if message == "For brannoc"),
        "{inbox:?}"
    );
    let inbox: Vec<InboxItem> = sorrel.get("/api/v1/me/inbox").await.ok().json();
    assert!(
        matches!(
            &inbox[..],
            [InboxItem::Reminder { target: Target::Community(slug), .. }] if slug == "clinic"
        ),
        "{inbox:?}"
    );
    let replies: Vec<String> = db
        .prepare("SELECT message FROM notice_replies")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(replies, ["For brannoc"]);
}

#[tokio::test]
async fn nobody_schedules_after_an_upgrade_until_the_operator_says_so() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    version_3(&path);
    let first = platform(&path).await;
    // The account that still has its handle may be a successor too, for all the database knows.
    let refused = refusal(403, "not_a_scheduler");
    let mut brannoc = signed_in(&first, "id-brannoc");
    assert_eq!(add_date(&mut brannoc, 1).await.error(), refused);
    let mut successor = first.browser();
    successor.sign_up("mirren").await;
    assert_eq!(add_date(&mut successor, 3).await.error(), refused);

    // Starting again changes nothing about that.
    let cookies = successor.cookies.clone();
    first.stop().await;
    let second = platform(&path).await;
    let mut successor = second.browser();
    successor.cookies = cookies;
    assert_eq!(add_date(&mut successor, 3).await.error(), refused);

    let store = &second.app.store;
    let schedulers = second.app.config.schedulers();
    let waiting = store.reconcile_schedulers(&schedulers).unwrap();
    assert_eq!(waiting, ["brannoc", "mirren"]);
    let mut brannoc = signed_in(&second, "id-brannoc");
    for (handle, browser, hour) in [("mirren", &mut successor, 3), ("brannoc", &mut brannoc, 1)] {
        assert!(store.bind_scheduler(handle).unwrap());
        let answer = add_date(browser, hour).await;
        assert_eq!(answer.status, StatusCode::CREATED, "{}", answer.body);
    }
    assert!(store.reconcile_schedulers(&schedulers).unwrap().is_empty());

    // From here on the Platform knows who it was, and nobody follows them.
    for scheduler in [&mut successor, &mut brannoc] {
        scheduler.delete("/api/v1/me").await.ok();
    }
    for handle in ["mirren", "brannoc"] {
        let mut attacker = second.browser();
        attacker.sign_up(handle).await;
        assert_eq!(add_date(&mut attacker, 5).await.error(), refused);
        assert!(!store.bind_scheduler(handle).unwrap(), "{handle}");
    }
}

#[tokio::test]
async fn names_that_changed_hands_before_the_upgrade_bring_nothing_with_them() {
    // Straight from version 3, and by way of version 4, which took over what it found.
    for last_version in [3, 4] {
        let dir = TempDir::new();
        let path = dir.path("platform.sqlite");
        let db = Connection::open(&path).unwrap();
        migrate(&db, 3);
        for (account_id, handle) in [
            ("id-brannoc", "brannoc"),
            ("id-mirren", "mirren"),
            ("id-sorrel", "sorrel"),
        ] {
            add_account(&db, account_id, handle);
        }
        add_playgroup(&db, "id-brannoc", "library", START);
        add_playgroup(&db, "id-mirren", "clinic", START);
        for (kind, id) in [
            ("community", "library"),
            ("community", "clinic"),
            ("space", "cantina"),
            ("galaxy", "lowlight"),
        ] {
            subscribe(&db, "id-sorrel", kind, id);
        }
        db.execute(
            "INSERT INTO inbox_reminders
                 (item_id, account_id, target_kind, target_id, name, starts_at, created_at)
             VALUES ('old', 'id-sorrel', 'community', 'clinic', 'Clinic', ?1, ?1)",
            [START],
        )
        .unwrap();

        // Mirren leaves, and somebody else takes the handle and the slug.
        db.execute("DELETE FROM accounts WHERE account_id = 'id-mirren'", [])
            .unwrap();
        add_account(&db, "id-successor", "mirren");
        add_playgroup(&db, "id-successor", "clinic", START + 1);
        let still_there: u32 = db
            .query_row(
                "SELECT (SELECT count(*) FROM follows WHERE target_id = 'clinic')
                      + (SELECT count(*) FROM reminders WHERE target_id = 'clinic')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(still_there, 2);
        migrate(&db, last_version);
        drop(db);

        let platform = platform(&path).await;
        let mut successor = signed_in(&platform, "id-successor");
        assert_eq!(
            add_date(&mut successor, 1).await.error(),
            refusal(403, "not_a_scheduler")
        );
        let mut sorrel = signed_in(&platform, "id-sorrel");
        let library = Target::Community("library".into());
        let cantina = Target::Space("cantina".into());
        let lowlight = Target::Galaxy("lowlight".into());
        assert_eq!(
            subscriptions(&mut sorrel).await,
            [
                vec![library.clone(), cantina.clone(), lowlight],
                vec![library.clone(), cantina]
            ]
        );
        platform.advance(SESSION - START);
        let inbox: Vec<InboxItem> = sorrel.get("/api/v1/me/inbox").await.ok().json();
        assert!(
            matches!(&inbox[..], [InboxItem::Reminder { target, .. }] if *target == library),
            "{inbox:?}"
        );
        // Whoever follows the new one by choice does.
        let clinic = serde_json::to_value(Target::Community("clinic".into())).unwrap();
        sorrel.put("/api/v1/me/follows", clinic).await.ok();
        assert_eq!(subscriptions(&mut sorrel).await[0].len(), 4);
    }
}

#[tokio::test]
async fn a_database_of_version_4_keeps_what_it_holds() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 4);
    for handle in ["brannoc", "sorrel", "mirren"] {
        add_account(&db, &format!("id-{handle}"), handle);
    }
    add_playgroup(&db, "id-brannoc", "clinic", START);
    add_playgroup(&db, "id-mirren", "old-clinic", START);
    subscribe(&db, "id-sorrel", "community", "clinic");
    db.execute_batch(
        "INSERT INTO listings (slug, owner_account_id, kind, name, expires_at, created_at)
             VALUES ('notice', 'id-brannoc', 'looking_for', 'Notice', 9000000000, 1800000000);
         INSERT INTO notice_replies
                 (reply_id, listing_slug, listing_name, recipient_account_id, sender_account_id,
                  sender_handle, message, created_at)
             VALUES ('r', 'notice', 'Notice', 'id-brannoc', 'id-sorrel', 'sorrel', 'Hello',
                     1800000000);
         INSERT INTO stories
                 (story_id, galaxy_id, section, headline, community_slug, published_at)
             VALUES ('s', 'lowlight', 'galaxy_news', 'News', 'clinic', 1800000000);
         INSERT INTO story_tags (story_id, pos, tag_id, published_at, story_seq)
             SELECT story_id, 0, 'crafting', published_at, seq FROM stories;
         DELETE FROM accounts WHERE account_id = 'id-mirren';",
    )
    .unwrap();
    drop(db);

    let platform = platform(&path).await;
    let db = Connection::open(&path).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, CURRENT);
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());

    let mut sorrel = signed_in(&platform, "id-sorrel");
    let clinic = vec![Target::Community("clinic".into())];
    assert_eq!(subscriptions(&mut sorrel).await, [clinic.clone(), clinic]);
    let mut brannoc = signed_in(&platform, "id-brannoc");
    let inbox: Vec<InboxItem> = brannoc.get("/api/v1/me/inbox").await.ok().json();
    assert!(
        matches!(&inbox[..], [InboxItem::Reply { message, .. }] if message == "Hello"),
        "{inbox:?}"
    );
    let narrow = "/api/v1/holonet?tag=crafting&galaxy=lowlight&community=clinic";
    let stories: Vec<Story> = sorrel.get(narrow).await.ok().json();
    assert_eq!(stories.len(), 1);

    // What version 4 retired stays so.
    let mut successor = platform.browser();
    successor.sign_up("mirren").await;
    let answer = community(&mut successor, "old-clinic", "playgroup").await;
    assert_eq!(answer.error(), refusal(409, "slug_taken"));
    assert_eq!(
        add_date(&mut successor, 1).await.error(),
        refusal(403, "not_a_scheduler")
    );
}

#[tokio::test]
async fn an_empty_interim_v4_database_upgrades_cleanly() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate_to_interim_v4(&db);
    drop(db);

    let platform = platform(&path).await;
    let db = Connection::open(&path).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, CURRENT);
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    drop(db);

    // Any existing interim-v4 database upgrading to v5 follows the same conservative policy as a
    // direct v3 upgrade: configured schedulers require explicit `bind-scheduler` after registering.
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    assert_eq!(
        add_date(&mut mirren, 1).await.error(),
        refusal(403, "not_a_scheduler")
    );
    assert!(SqliteStore::open(&path)
        .unwrap()
        .bind_scheduler("mirren")
        .unwrap());
    add_date(&mut mirren, 1).await.ok();
}

#[tokio::test]
async fn a_deleted_v3_scheduler_with_only_hidden_passport_through_interim_v4_requires_binding() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 3);

    add_account(&db, "id-mirren", "mirren");
    db.execute(
        "INSERT INTO hidden_items (kind, id) VALUES ('passport', 'mirren')",
        [],
    )
    .unwrap();
    db.execute("DELETE FROM accounts WHERE account_id = 'id-mirren'", [])
        .unwrap();

    // Upgrade to interim Round 3 v4 and simulate starting with no configured schedulers (which
    // cleared `unreconciled_names` while leaving only the hidden Passport record behind).
    migrate_to_interim_v4(&db);
    db.execute("DELETE FROM unreconciled_names", []).unwrap();
    drop(db);

    // Upgrading to v5 with `mirren` configured as a scheduler must require explicit binding.
    let platform = platform(&path).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    assert_eq!(
        add_date(&mut mirren, 1).await.error(),
        refusal(403, "not_a_scheduler")
    );
    assert!(SqliteStore::open(&path)
        .unwrap()
        .bind_scheduler("mirren")
        .unwrap());
    add_date(&mut mirren, 1).await.ok();
}

#[tokio::test]
async fn a_populated_v3_database_upgraded_through_interim_v4_enforces_v5_safeguards() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 3);

    add_account(&db, "id-mirren", "mirren");
    add_account(&db, "id-sorrel", "sorrel");
    add_playgroup(&db, "id-sorrel", "library", START);
    add_playgroup(&db, "id-mirren", "clinic", START);
    subscribe(&db, "id-sorrel", "community", "library");
    subscribe(&db, "id-sorrel", "community", "clinic");
    subscribe(&db, "id-sorrel", "space", "cantina");

    // Pre-migration v3 reuse: delete scheduler & community, then re-register both before v4.
    db.execute("DELETE FROM listings WHERE slug = 'clinic'", [])
        .unwrap();
    db.execute("DELETE FROM accounts WHERE account_id = 'id-mirren'", [])
        .unwrap();
    add_account(&db, "id-successor", "mirren");
    add_playgroup(&db, "id-successor", "clinic", START + HOUR);

    // Upgrade to the interim Round 3 v4 schema and simulate a prior Round 3 startup that cleared
    // `unreconciled_names` while leaving `scheduler_bindings` auto-populated.
    migrate_to_interim_v4(&db);
    db.execute("DELETE FROM unreconciled_names", []).unwrap();
    drop(db);

    let platform = platform(&path).await;
    let db = Connection::open(&path).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, CURRENT);
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    drop(db);

    // The replacement scheduler from v3 must NOT retain scheduling authority after upgrading to v5.
    let mut successor = signed_in(&platform, "id-successor");
    assert_eq!(
        add_date(&mut successor, 1).await.error(),
        refusal(403, "not_a_scheduler")
    );

    // Ambiguous pre-upgrade follows/reminders on `clinic` are purged; unreplaced `library` and
    // space `cantina` survive.
    let mut sorrel = signed_in(&platform, "id-sorrel");
    let library = Target::Community("library".into());
    let cantina = Target::Space("cantina".into());
    assert_eq!(
        subscriptions(&mut sorrel).await,
        [
            vec![library.clone(), cantina.clone()],
            vec![library, cantina]
        ]
    );
}

#[tokio::test]
async fn a_version_5_database_keeps_everybody_unlisted_and_gains_the_new_tables() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 5);
    for handle in ["mirren", "sorrel"] {
        add_account(&db, &format!("id-{handle}"), handle);
    }
    db.execute_batch(
        "UPDATE accounts SET published = 1, show_hosted = 1, role = 'Entertainer'
             WHERE handle = 'mirren';
         INSERT INTO links VALUES ('l', 'id-mirren', 'lowlight', 'subject', 0, 0);
         INSERT INTO shells VALUES (1, 's', 'l', 'lowlight', '501', 'Vos', '', NULL, '{}', 1);
         INSERT INTO listings (slug, owner_account_id, kind, name, invite_url, created_at)
             VALUES ('crawl', 'id-sorrel', 'discord', 'Crawl', 'https://discord.gg/abc',
                     1800000000);
         INSERT INTO discord_confirmations (listing_slug, galaxy_id, confirmed_at)
             VALUES ('crawl', 'tidewater', 1800000000);
         INSERT INTO space_events VALUES ('e', 'cantina', 'id-mirren', 1000, 2000, 1);",
    )
    .unwrap();
    drop(db);

    let platform = platform(&path).await;
    let db = Connection::open(&path).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, CURRENT);
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    drop(db);

    // A Passport that was public before is not on a list that did not exist then.
    let mut visitor = platform.browser();
    let people = async |visitor: &mut Browser| -> Vec<Person> {
        visitor.get("/api/v1/people").await.ok().json()
    };
    assert!(people(&mut visitor).await.is_empty());
    let public = visitor.get("/api/v1/passports/mirren").await.ok();
    let public: PublicPassport = public.json();
    assert_eq!(public.role, "Entertainer");
    assert_eq!(public.characters.len(), 1);
    assert_eq!(public.history[0].title, "1 Shared Space event hosted");
    let crawl = visitor.get("/api/v1/communities/crawl").await.ok();
    let crawl: Listing = crawl.json();
    let expected = ListingDetail::Discord {
        invite_url: "https://discord.gg/abc".into(),
        members: None,
        galaxies: Vec::new(),
        confirmed_by: vec!["tidewater".into()],
    };
    assert_eq!(crawl.detail, expected);

    let mut mirren = signed_in(&platform, "id-mirren");
    let choice = json!({"discoverable": true, "interests": ["lowlight/harbor-days"]});
    mirren.patch("/api/v1/me/passport", choice).await.ok();
    let found = people(&mut visitor).await;
    assert_eq!(found[0].interests[0].id, "lowlight/harbor-days");
}

/// Characters, what is known about them and where they are members stay, and so do sessions, with
/// which somebody who had only a sign-in key attaches another method.
#[tokio::test]
async fn a_version_9_database_keeps_characters_and_sessions_and_drops_keys() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 9);
    for handle in ["mirren", "sorrel"] {
        add_account(&db, &format!("id-{handle}"), handle);
    }
    db.execute_batch(
        "UPDATE accounts SET published = 1;
         INSERT INTO sign_in_keys (secret_hash, account_id, created_at) VALUES (x'01', 'id-mirren', 0);
         INSERT INTO links VALUES ('l', 'id-mirren', 'lowlight', 'subject', 100, 200);
         INSERT INTO shells VALUES (1, 's-1', 'l', 'lowlight', '501', 'Vos', 'Singer', '77', '{}', 1);
         INSERT INTO shells VALUES (2, 's-2', 'l', 'lowlight', '502', 'Shade', '', NULL, '{}', 0);
         INSERT INTO attestations (seq, entry_id, shell_id, galaxy_id, record_id, revision, title,
                                   occurred, signed, public_key)
             VALUES (1, 'e-1', 's-1', 'lowlight', 'r-1', 1, 'Won the race', '2025', 'x', 'y');
         INSERT INTO listings (slug, owner_account_id, kind, name, created_at)
             VALUES ('table', 'id-sorrel', 'guild', 'The Table', 1800000000);
         INSERT INTO memberships (account_id, listing_slug, shell_id, on_roster, on_passport)
             VALUES ('id-mirren', 'table', 's-1', 1, 1);",
    )
    .unwrap();
    drop(db);

    let platform = platform(&path).await;
    let public = platform.browser().get("/api/v1/passports/mirren").await;
    let public: PublicPassport = public.ok().json();
    assert_eq!(public.characters.len(), 1);
    assert_eq!(public.characters[0].shell_id, "s-1");
    assert_eq!(public.history[0].entry_id, "e-1");
    let mut mirren = signed_in(&platform, "id-mirren");
    let own = mirren.passport().await;
    assert_eq!(own.characters.len(), 2);
    assert_eq!(own.links[0].linked_at_unix, 100);
    assert_eq!(own.links[0].refreshed_at_unix, 200);

    let db = Connection::open(&path).unwrap();
    let count = |sql: &str| -> u32 { db.query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(
        count("SELECT count(*) FROM memberships WHERE shell_id = 's-1'"),
        1
    );
    let old = "SELECT count(*) FROM sqlite_master
               WHERE name IN ('sign_in_keys', 'recovery_codes', 'links')";
    assert_eq!(count(old), 0);
    assert!(!db
        .prepare("PRAGMA foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
    drop(db);

    // Mirren goes back to the galaxy's website and leaves out Shade.
    let store = SqliteStore::open(&path).unwrap();
    let number = store.next_number().unwrap();
    let vos = CharacterShell {
        canonical_character_id: "501".into(),
        origin_galaxy_id: "lowlight".into(),
        display_name: "Vos".into(),
        ..Default::default()
    };
    let link = NewLink {
        galaxy_id: "lowlight".into(),
        subject: Some("subject".into()),
        characters: vec![NewShell {
            shell: vos,
            origin_guild_id: None,
            history: Vec::new(),
        }],
        proved_at: START,
        asked: Some(Asked {
            started: number,
            proof: number,
        }),
    };
    let session = TokenHash::of("id-mirren");
    let linked = store.save_link(&link, &session, START).unwrap();
    assert_eq!(linked, LinkOutcome::Linked);
    let own = mirren.passport().await;
    assert_eq!(own.characters.len(), 1);
    assert_eq!(own.characters[0].character.shell_id, "s-1");
    assert!(own.characters[0].public);
    assert_eq!(own.unlinked[0].character.shell_id, "s-2");

    let methods = "/api/v1/me/sign-in-methods";
    let code = mirren.ask_for_mail(methods, "mirren").await;
    mirren.finish_email(&code).await.ok();
    platform.browser().sign_in("mirren").await;
}

#[test]
fn what_galaxies_declared_and_approved_stays_under_its_new_names() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 6);
    let declaration = json!({
        "capabilities": ["core.spatial.v1", "cap.assets.stream.v1", "nonsense"],
        "local_content_modules": ["content.classic_base.v1", "wardrobe"],
    });
    db.execute(
        "INSERT INTO galaxy_declarations (galaxy_id, declaration) VALUES ('lowlight', ?1)",
        [declaration.to_string()],
    )
    .unwrap();
    db.execute_batch(
        "INSERT INTO galaxy_declarations (galaxy_id, declaration)
         VALUES ('tidewater', '{\"capabilities\": [], \"local_content_modules\": []}');
         INSERT INTO space_approvals (galaxy_id, space_id) VALUES ('lowlight', 'cantina');",
    )
    .unwrap();
    drop(db);

    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(
        store.support("lowlight").unwrap(),
        Some(GalaxySupport::new(
            [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1],
            [ASSETS_CLASSIC_BASE_V1, "wardrobe"],
        ))
    );
    let nothing = Some(GalaxySupport::default());
    assert_eq!(store.support("tidewater").unwrap(), nothing);
    assert_eq!(store.support("emberwake").unwrap(), None);
    // An approval is an exception to the default that every galaxy had, and still has.
    assert_eq!(
        store.rules("lowlight", Choice::Entry).unwrap(),
        [("cantina".to_owned(), Rule::Allow)].into()
    );
    assert!(store
        .rules("lowlight", Choice::Terminal)
        .unwrap()
        .is_empty());
    assert_eq!(store.policy("lowlight").unwrap(), None);
}

/// The names of today of what galaxies called `core` or `script` publish look like older ones.
#[test]
fn what_a_galaxy_called_core_publishes_is_renamed_once() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 6);
    let declaration = json!({
        "capabilities": [
            "core.spatial.v1",
            "script.galaxy.core.duel.v1",
            "script.galaxy.script.duel.v1",
        ],
        "local_content_modules": ["assets.content.hats.v1"],
    });
    db.execute(
        "INSERT INTO galaxy_declarations (galaxy_id, declaration) VALUES ('core', ?1)",
        [declaration.to_string()],
    )
    .unwrap();
    // Migration 9 goes over what migration 7 wrote, and then once more over what it wrote itself.
    let expected = Some(GalaxySupport::new(
        [
            SYS_SPATIAL_V1,
            "core.server.script.duel.v1",
            "script.server.script.duel.v1",
        ],
        ["content.shared.assets.hats.v1"],
    ));
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.support("core").unwrap(), expected);
    let renamed: String = db
        .query_row("SELECT support FROM galaxy_support", [], |row| row.get(0))
        .unwrap();
    let path = dir.path("again.sqlite");
    let db = Connection::open(&path).unwrap();
    migrate(&db, 8);
    let insert = "INSERT INTO galaxy_support VALUES ('core', ?1)";
    db.execute(insert, [renamed]).unwrap();
    let store = SqliteStore::open(&path).unwrap();
    assert_eq!(store.support("core").unwrap(), expected);
}

/// Version 6 took any text for a Capability. What the program could not read back must not get into
/// the new table, where it would close the galaxy's whole support.
#[tokio::test]
async fn declared_names_are_upgraded_as_the_program_reads_them() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    version_3(&path);
    let db = Connection::open(&path).unwrap();
    migrate(&db, 6);
    let declare = |galaxy_id: &str, declaration: &str| {
        db.execute(
            "INSERT INTO galaxy_declarations (galaxy_id, declaration) VALUES (?1, ?2)",
            [galaxy_id, declaration],
        )
        .unwrap();
    };
    let declaration = json!({
        "capabilities": [
            "core.spatial.v1",
            "cap.mail.v12",
            "cap.foo-bar.v1",
            "cap.Mail.v1",
            "cap.mail.v0",
            "cap.mail",
        ],
        "local_content_modules": ["content.classic_base.v1"],
    });
    declare("lowlight", &declaration.to_string());
    let only_invalid = json!({"capabilities": ["cap.foo-bar.v1"]});
    declare("tidewater", &only_invalid.to_string());
    declare("emberwake", "not a declaration");
    db.execute_batch(
        "INSERT INTO space_approvals (galaxy_id, space_id) VALUES ('lowlight', 'cantina');",
    )
    .unwrap();
    drop(db);

    let kept = GalaxySupport::new(
        [SYS_SPATIAL_V1, "sg.shared.capability.mail.v12"],
        [ASSETS_CLASSIC_BASE_V1],
    );
    // The second time there is nothing left to upgrade.
    for _ in 0..2 {
        let store = SqliteStore::open(&path).unwrap();
        let lowlight = store.policy_snapshot("lowlight").unwrap();
        assert_eq!(lowlight.support.as_ref(), Some(&kept));
        assert_eq!(
            lowlight.entry_rules,
            [("cantina".to_owned(), Rule::Allow)].into()
        );
        let nothing = Some(GalaxySupport::default());
        assert_eq!(store.support("tidewater").unwrap(), nothing);
        assert_eq!(store.support("emberwake").unwrap(), None);
    }
    let db = Connection::open(&path).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!(version, CURRENT);
    let left: u32 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'galaxy_declarations'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
    drop(db);

    // The Platform works with all of it.
    let platform = platform(&path).await;
    for galaxy in ["lowlight", "tidewater", "emberwake"] {
        let rows = format!("/api/v1/spaces?galaxy={galaxy}");
        platform.browser().get(&rows).await.ok();
    }
}

/// The program refuses the database, says what is in the way, and leaves everything as it was.
fn assert_not_upgraded(path: &Path, says: &[&str]) {
    let read = |db: &Connection| -> Vec<String> {
        let query = "SELECT support FROM galaxy_support UNION ALL
                     SELECT requirements FROM space_requirements UNION ALL
                     SELECT build FROM creator_spaces UNION ALL
                     SELECT started_build FROM creator_spaces WHERE started_build IS NOT NULL";
        let mut query = db.prepare(query).unwrap();
        let rows = query.query_map([], |row| row.get(0)).unwrap();
        rows.collect::<Result<_, _>>().unwrap()
    };
    let before = read(&Connection::open(path).unwrap());
    let Err(error) = SqliteStore::open(path) else {
        panic!("the program took a database that it cannot read back");
    };
    let error = error.to_string();
    for part in says {
        assert!(error.contains(part), "no `{part}` in: {error}");
    }
    let db = Connection::open(path).unwrap();
    let version: u32 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .unwrap();
    assert_eq!((version, read(&db)), (8, before));
}

/// A database of version 8 with the account of a creator.
fn version_8(path: &Path) -> Connection {
    let db = Connection::open(path).unwrap();
    migrate(&db, 8);
    add_account(&db, "id-mirren", "mirren");
    // Version 7 moved these with the program's help.
    db.execute_batch("DROP TABLE galaxy_declarations").unwrap();
    db
}

fn add_made_space(db: &Connection, build: &serde_json::Value, started: &serde_json::Value) {
    db.execute(
        "INSERT INTO creator_spaces (space_id, account_id, node_id, name, blurb, build, scene_id,
             max_visitors, access, listed, started_build, started_scene_id, started_max_visitors)
         VALUES ('duels', 'id-mirren', 'node-1', 'Duels', '', ?1, 'cantina', 8, 'public', 1, ?2,
             'cantina', 8)",
        [build.to_string(), started.to_string()],
    )
    .unwrap();
}

/// A name of 128 bytes was valid, and is longer under ADR-0013.
#[test]
fn a_name_that_is_too_long_today_stops_the_upgrade_before_anything_changes() {
    let long = format!("script.{}.v1", "a".repeat(118));
    assert_eq!(long.len(), 128);
    let short = json!({ "scene": "cantina", "modules": [{ "id": "script.sabacc.v1" }] });
    let build = json!({ "scene": "cantina", "modules": [{ "id": long }] });
    let long_pack = format!("content.{}.v1", "a".repeat(117));
    type Fill = Box<dyn Fn(&Connection)>;
    let cases: [(&str, &str, &str, Fill); 5] = [
        ("creator_spaces", "`build`", &long, {
            let (build, short) = (build.clone(), short.clone());
            Box::new(move |db| add_made_space(db, &build, &short))
        }),
        ("creator_spaces", "`started_build`", &long, {
            Box::new(move |db| add_made_space(db, &short, &build))
        }),
        ("space_requirements", "`duels`", &long, {
            let requires = json!({ "requires": ["sys.spatial.v1", long] });
            Box::new(move |db| {
                let insert = "INSERT INTO space_requirements VALUES ('duels', ?1)";
                db.execute(insert, [requires.to_string()]).unwrap();
            })
        }),
        ("galaxy_support", "`lowlight`", &long, {
            let support = json!({ "supports": [long] });
            Box::new(move |db| add_support(db, &support))
        }),
        ("galaxy_support", "`lowlight`", &long_pack, {
            let support = json!({ "supports": [], "asset_packs": [long_pack] });
            Box::new(move |db| add_support(db, &support))
        }),
    ];
    for (table, which, id, fill) in cases {
        let dir = TempDir::new();
        let path = dir.path("platform.sqlite");
        // Another record that is fine, and that must not be renamed without the first.
        let db = version_8(&path);
        db.execute(
            "INSERT INTO galaxy_support VALUES ('emberwake', '{\"supports\":[\"sys.scene.v1\"]}')",
            [],
        )
        .unwrap();
        fill(&db);
        drop(db);
        assert_not_upgraded(&path, &[&format!("`{table}`"), which, &format!("`{id}`")]);
    }
}

fn add_support(db: &Connection, support: &serde_json::Value) {
    let insert = "INSERT INTO galaxy_support VALUES ('lowlight', ?1)";
    db.execute(insert, [support.to_string()]).unwrap();
}

/// `script.kit.v1` and `script.cantina_kit.v1` were two modules, and have one name today.
#[test]
fn two_names_that_are_one_today_stop_the_upgrade_and_neither_is_lost() {
    let kits = ["script.kit.v1", "script.cantina_kit.v1"];
    let says = [
        "`script.kit.v1`",
        "`script.cantina_kit.v1`",
        "`sg.server.script.kit.v1`",
    ];
    let requirements = [
        json!({ "requires": [], "optional": { kits[0]: ["sys.scene.v1"], kits[1]: [] } }),
        json!({ "requires": kits }),
        json!({ "requires": [], "optional": { "script.duel.v1": kits } }),
        json!({ "requires": [], "spectators": kits }),
        json!({
            "requires": [],
            "asset_packs": [{ "id": "assets.hats.v1" }, { "id": "content.hats.v1" }],
        }),
    ];
    for requirements in requirements {
        let dir = TempDir::new();
        let path = dir.path("platform.sqlite");
        let db = version_8(&path);
        let insert = "INSERT INTO space_requirements VALUES ('duels', ?1)";
        db.execute(insert, [requirements.to_string()]).unwrap();
        drop(db);
        let packs = ["`assets.hats.v1`", "`content.hats.v1`"];
        let says = match requirements.get("asset_packs") {
            Some(_) => &packs[..],
            None => &says[..],
        };
        let what = [&["`space_requirements`", "`duels`"], says].concat();
        assert_not_upgraded(&path, &what);
    }

    let picks = json!({ "scene": "cantina", "modules": [{ "id": kits[0] }, { "id": kits[1] }] });
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = version_8(&path);
    add_made_space(&db, &picks, &picks);
    drop(db);
    assert_not_upgraded(
        &path,
        &[&["`creator_spaces`", "`duels`"], &says[..]].concat(),
    );
}

/// A creator's Space, a galaxy's support and what a Space required were written with the names from
/// before ADR-0013, which the program does not read any more.
#[test]
fn what_was_required_supported_and_picked_goes_by_its_new_name() {
    let dir = TempDir::new();
    let path = dir.path("platform.sqlite");
    let db = version_8(&path);
    let support = json!({
        "supports": ["sys.spatial.v1", "sys.assets.stream.v1", "script.galaxy.lowlight.duels.v1"],
        "asset_packs": ["assets.classic_base.v1", "assets.world_tatooine.v1", "wardrobe"],
    });
    let requirements = json!({
        "requires": ["sys.spatial.v1", "script.sabacc.v1"],
        "asset_packs": [{ "id": "assets.lowlight.hats.v1", "catalog_hash": "sha256:one" }],
        "optional": { "sys.events.v1": ["sys.events.v1"] },
        "spectators": ["sys.scene.v1"],
    });
    let build = |title: &str| {
        json!({
            "scene": "cantina",
            "modules": [{ "id": "script.community.sg.duel_arena.v1", "options": { "title": title } }],
        })
    };
    // A creator can write what looks like a name.
    let (draft, started) = (build("sys.scene.v1"), build("Night of duels"));
    add_support(&db, &support);
    db.execute(
        "INSERT INTO space_requirements VALUES ('duels', ?1)",
        [requirements.to_string()],
    )
    .unwrap();
    add_made_space(&db, &draft, &started);
    drop(db);

    // The second time there is nothing left to rename.
    for _ in 0..2 {
        let store = SqliteStore::open(&path).unwrap();
        assert_eq!(
            store.support("lowlight").unwrap(),
            Some(GalaxySupport::new(
                [
                    SYS_SPATIAL_V1,
                    SYS_ASSETS_STREAM_V1,
                    "lowlight.server.script.duels.v1"
                ],
                [
                    ASSETS_CLASSIC_BASE_V1,
                    "sg.shared.assets.world.tatooine.v1",
                    "wardrobe"
                ],
            ))
        );
        let space = store.made_space("duels").unwrap().unwrap();
        let module = &space.build.modules[0];
        assert_eq!(module.id.as_str(), "sg.server.script.duel_arena.v1");
        assert_eq!(module.options["title"], json!("sys.scene.v1"));
    }
    let db = Connection::open(&path).unwrap();
    let kept = |query: &str| -> serde_json::Value {
        let json: String = db.query_row(query, [], |row| row.get(0)).unwrap();
        serde_json::from_str(&json).unwrap()
    };
    assert_eq!(
        kept("SELECT requirements FROM space_requirements"),
        json!({
            "requires": [SYS_SPATIAL_V1, "sg.server.script.sabacc.v1"],
            "asset_packs": [{ "id": "lowlight.shared.assets.hats.v1", "catalog_hash": "sha256:one" }],
            "optional": { "sg.server.capability.events.v1": ["sg.server.capability.events.v1"] },
            "spectators": [SYS_SCENE_V1],
        })
    );
    let started = kept("SELECT started_build FROM creator_spaces");
    assert_eq!(
        started["modules"][0]["id"],
        "sg.server.script.duel_arena.v1"
    );
}
