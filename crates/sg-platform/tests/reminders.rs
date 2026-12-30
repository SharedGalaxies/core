//! "Tell me" reminders across restarts and RFC 5545 `next.ics` exports.

mod support;

use std::collections::BTreeSet;
use std::path::Path;

use reqwest::header::HeaderMap;
use reqwest::Method;
use serde_json::json;
use sg_platform::app::App;
use sg_platform::config::Config;
use sg_platform::reminders::{InboxItem, REMINDER_LEAD_SECS};
use sg_platform::store::SqliteStore;
use sg_platform_api::{Target, NEXT_PAGE_HEADER};
use support::{header, refusal, Browser, TempDir, TestPlatform, ADMIN_TOKEN, START};

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

fn admin_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert("authorization", header(&format!("Bearer {ADMIN_TOKEN}")));
    headers
}

/// A Platform with the Saturday Cantina, whose dates Mirren adds.
async fn platform(store: SqliteStore) -> TestPlatform {
    let cantina = |config: &mut Config| {
        let space = json!({
            "space_id": "classic-cantina",
            "node_id": "node-1",
            "name": "Mirren's Saturday Cantina",
            "scene_id": "classic/cantina_s01",
            "schedulers": ["mirren"],
            "opening": "scheduled",
            "access": { "kind": "public" },
        });
        config.spaces = vec![serde_json::from_value(space).unwrap()];
    };
    let live = |app: &mut App| app.spaces = app.live.clone();
    TestPlatform::start_with(store, cantina, live).await
}

async fn add_date(scheduler: &mut Browser, starts_at: u64) {
    let when = json!({ "starts_at_unix": starts_at, "ends_at_unix": starts_at + 2 * HOUR });
    let events = "/api/v1/spaces/classic-cantina/events";
    scheduler.post(events, when).await.ok();
}

async fn playgroup(owner: &mut Browser, slug: &str, sessions: &[u64]) {
    let listing = json!({
        "slug": slug,
        "name": "Tuesday Armorsmiths",
        "kind": "playgroup",
        "galaxies": ["lowlight"],
        "cadence": "Tuesdays",
        "next_sessions": sessions,
    });
    owner.post("/api/v1/communities", listing).await.ok();
}

async fn remind(player: &mut Browser, target: Target) {
    let target = serde_json::to_value(target).unwrap();
    player.put("/api/v1/me/reminders", target).await.ok();
}

async fn inbox(player: &mut Browser) -> Vec<InboxItem> {
    player.get("/api/v1/me/inbox").await.ok().json()
}

#[tokio::test]
async fn reminder_fires_15_minutes_ahead_once_per_date_and_rolls_across_restart() {
    let dir = TempDir::new();
    let db_path = dir.path("reminders.sqlite");

    let first_session = START + 2 * HOUR;
    let second_session = START + 26 * HOUR;
    let first_space = START + 3 * HOUR;
    let second_space = START + 27 * HOUR;
    let restart = async |path: &Path| platform(SqliteStore::open(path).unwrap()).await;
    let platform = restart(&db_path).await;

    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    playgroup(
        &mut mirren,
        "tuesday-armorsmiths",
        &[first_session, second_session],
    )
    .await;
    add_date(&mut mirren, first_space).await;
    add_date(&mut mirren, second_space).await;

    // Tag and Galaxy targets cannot be reminders.
    for invalid in [
        json!({ "kind": "tag", "id": "crafting" }),
        json!({ "kind": "galaxy", "id": "lowlight" }),
    ] {
        let refused = mirren.put("/api/v1/me/reminders", invalid).await;
        assert_eq!(refused.error(), refusal(400, "invalid_reminder_target"));
    }

    // Set reminders for both the playgroup and the Shared Space.
    mirren
        .put(
            "/api/v1/me/reminders",
            json!({ "kind": "community", "id": "tuesday-armorsmiths" }),
        )
        .await
        .ok();
    mirren
        .put(
            "/api/v1/me/reminders",
            json!({ "kind": "space", "id": "classic-cantina" }),
        )
        .await
        .ok();
    let list: Vec<Target> = mirren.get("/api/v1/me/reminders").await.ok().json();
    assert_eq!(
        list,
        vec![
            Target::Community("tuesday-armorsmiths".into()),
            Target::Space("classic-cantina".into()),
        ]
    );

    // 15m 1s before first playgroup session: nothing due yet.
    let mut elapsed = (first_session - REMINDER_LEAD_SECS - 1) - START;
    platform.advance(elapsed);
    let inbox: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert!(inbox.is_empty());

    // Exactly 15m ahead: playgroup reminder falls due once.
    platform.advance(1);
    elapsed += 1;
    let inbox: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(inbox.len(), 1);
    match &inbox[0] {
        InboxItem::Reminder {
            target,
            starts_at_unix,
            ..
        } => {
            assert_eq!(*target, Target::Community("tuesday-armorsmiths".into()));
            assert_eq!(*starts_at_unix, first_session);
        }
        other => panic!("expected reminder, got {other:?}"),
    }

    // Checking again 5 minutes later does not duplicate it.
    platform.advance(5 * 60);
    elapsed += 5 * 60;
    let inbox_again: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(inbox_again, inbox);

    // Restart the Platform on the same SQLite database; still no duplicate for first_session.
    let cookies = mirren.cookies.clone();
    platform.stop().await;

    let platform = restart(&db_path).await;
    platform.advance(elapsed + 60);
    elapsed += 60;
    let mut mirren = platform.browser();
    mirren.cookies = cookies.clone();
    let after_restart: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(after_restart.len(), 1);

    // Advance to 15m before first Shared Space date -> Space reminder fires once.
    let step = (first_space - REMINDER_LEAD_SECS) - (START + elapsed);
    platform.advance(step);
    let with_space: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(with_space.len(), 2);
    assert!(with_space.iter().any(|item| matches!(
        item,
        InboxItem::Reminder { target, starts_at_unix, .. }
            if *target == Target::Space("classic-cantina".into())
                && *starts_at_unix == first_space
    )));

    // Restart again and advance past first dates to 15m before second playgroup date -> rolls on!
    platform.stop().await;
    let platform = restart(&db_path).await;
    let second_due = second_session - REMINDER_LEAD_SECS;
    platform.advance(second_due - START);
    let mut mirren = platform.browser();
    mirren.cookies = cookies;
    let rolled: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(rolled.len(), 3);
    assert!(rolled.iter().any(|item| matches!(
        item,
        InboxItem::Reminder { target, starts_at_unix, .. }
            if *target == Target::Community("tuesday-armorsmiths".into())
                && *starts_at_unix == second_session
    )));

    // Advance to second Space date - 15m -> rolls on too, once per date.
    platform.advance((second_space - REMINDER_LEAD_SECS) - second_due);
    let rolled_all: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(rolled_all.len(), 4);
    let rolled_repeat: Vec<InboxItem> = mirren.get("/api/v1/me/inbox").await.ok().json();
    assert_eq!(rolled_repeat.len(), 4);

    // Deleting a reminder removes it from the list.
    mirren
        .delete("/api/v1/me/reminders?kind=space&id=classic-cantina")
        .await
        .ok();
    let remaining: Vec<Target> = mirren.get("/api/v1/me/reminders").await.ok().json();
    assert_eq!(
        remaining,
        vec![Target::Community("tuesday-armorsmiths".into())]
    );
}

#[tokio::test]
async fn next_ics_is_valid_rfc_5545_icalendar() {
    let platform = TestPlatform::start().await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;

    let first = START + 4 * DAY;
    let second = START + 11 * DAY;
    mirren
        .post(
            "/api/v1/communities",
            json!({
                "slug": "tuesday-armorsmiths",
                "name": "Tuesday Armorsmiths, Clinic; Advanced\\Basics",
                "blurb": "Mirren’s weekly crafting clinic — bring schematics, samples; and notes\\diagrams so everything folds past seventy-five octets cleanly.",
                "kind": "playgroup",
                "galaxies": ["northstar", "lowlight"],
                "cadence": "Tuesdays",
                "next_sessions": [first, second]
            }),
        )
        .await
        .ok();

    let mut visitor = platform.browser();
    let answer = visitor
        .get("/api/v1/communities/tuesday-armorsmiths/next.ics")
        .await
        .ok();
    assert_eq!(
        answer.headers["content-type"],
        "text/calendar; charset=utf-8"
    );
    let ics = &answer.body;

    // Strict CRLF line endings only.
    assert!(ics.ends_with("\r\n"));
    let stripped = ics.replace("\r\n", "");
    assert!(!stripped.contains('\n'), "bare LF found");
    assert!(!stripped.contains('\r'), "bare CR found");

    // 75-octet folding limit on every physical line.
    for line in ics.split("\r\n") {
        assert!(
            line.len() <= 75,
            "physical line exceeded 75 octets ({}): {line}",
            line.len()
        );
    }

    // Unfold and verify escaped text, UTC timestamps and stable UID.
    let unfolded = ics.replace("\r\n ", "");
    assert!(unfolded.contains("BEGIN:VCALENDAR\r\n"));
    assert!(unfolded.contains("VERSION:2.0\r\n"));
    assert!(unfolded.contains("BEGIN:VEVENT\r\n"));
    assert!(unfolded.contains("END:VEVENT\r\n"));
    assert!(unfolded.contains("END:VCALENDAR\r\n"));
    assert!(unfolded.contains("SUMMARY:Tuesday Armorsmiths\\, Clinic\\; Advanced\\\\Basics\r\n"));
    assert!(unfolded.contains("samples\\; and notes\\\\diagrams"));
    assert!(unfolded.contains("DTSTART:20270119T080000Z\r\n"));
    assert!(unfolded.contains("DTEND:20270119T090000Z\r\n"));

    let uid1 = unfolded
        .split("\r\n")
        .find(|line| line.starts_with("UID:"))
        .unwrap()
        .to_owned();
    // Repeated reads return the exact same UID.
    let second_read = visitor
        .get("/api/v1/communities/tuesday-armorsmiths/next.ics")
        .await
        .ok();
    assert_eq!(second_read.body, *ics);

    // After the first session starts, next.ics advances to the second session with a new stable UID.
    platform.advance(4 * DAY);
    let next_answer = visitor
        .get("/api/v1/communities/tuesday-armorsmiths/next.ics")
        .await
        .ok();
    let unfolded2 = next_answer.body.replace("\r\n ", "");
    assert!(unfolded2.contains("DTSTART:20270126T080000Z\r\n"));
    let uid2 = unfolded2
        .split("\r\n")
        .find(|line| line.starts_with("UID:"))
        .unwrap();
    assert_ne!(uid2, uid1);

    // Hiding the listing makes next.ics return 404.
    platform
        .browser()
        .send_with(
            Method::POST,
            "/api/v1/admin/hidden",
            admin_headers(),
            Some(json!({ "kind": "listing", "id": "tuesday-armorsmiths", "hidden": true })),
        )
        .await
        .ok();
    assert_eq!(
        visitor
            .get("/api/v1/communities/tuesday-armorsmiths/next.ics")
            .await
            .error(),
        refusal(404, "not_found")
    );
}

#[tokio::test]
async fn a_reminder_nobody_was_there_for_is_delivered_once_after_the_start() {
    let platform = platform(SqliteStore::in_memory().unwrap()).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let (first, second, third) = (START + HOUR, START + DAY, START + 3 * DAY);
    playgroup(&mut mirren, "clinic", &[first, second, third]).await;
    add_date(&mut mirren, first).await;
    let clinic = Target::Community("clinic".into());
    let cantina = Target::Space("classic-cantina".into());
    for target in [&clinic, &cantina] {
        remind(&mut mirren, target.clone()).await;
    }

    // Nobody reads the inbox until two dates have started and the evening is over.
    platform.advance(second + 1 - START);
    let delivered = inbox(&mut mirren).await;
    let mut starts: Vec<(Target, u64)> = delivered
        .iter()
        .map(|item| match item {
            InboxItem::Reminder {
                target,
                starts_at_unix,
                ..
            } => (target.clone(), *starts_at_unix),
            other => panic!("expected a reminder, got {other:?}"),
        })
        .collect();
    starts.sort_by_key(|(target, starts_at)| (*starts_at, target == &cantina));
    let expected = [(clinic.clone(), first), (cantina, first), (clinic, second)];
    assert_eq!(starts, expected);

    assert_eq!(inbox(&mut mirren).await, delivered);
    platform.advance(HOUR);
    assert_eq!(inbox(&mut mirren).await, delivered);
}

#[tokio::test]
async fn a_reminder_is_not_about_dates_before_it_was_set() {
    let platform = platform(SqliteStore::in_memory().unwrap()).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    playgroup(&mut mirren, "clinic", &[START - DAY, START + 5 * 60]).await;
    remind(&mut mirren, Target::Community("clinic".into())).await;
    let delivered = inbox(&mut mirren).await;
    assert!(
        matches!(
            &delivered[..],
            [InboxItem::Reminder { starts_at_unix, .. }] if *starts_at_unix == START + 5 * 60
        ),
        "{delivered:?}"
    );
}

fn starts(items: &[InboxItem]) -> Vec<u64> {
    let reminders = items.iter().filter_map(|item| match item {
        InboxItem::Reminder { starts_at_unix, .. } => Some(*starts_at_unix),
        InboxItem::Reply { .. } => None,
    });
    reminders.collect()
}

#[tokio::test]
async fn another_schedule_does_not_take_back_a_reminder_that_was_due() {
    let platform = platform(SqliteStore::in_memory().unwrap()).await;
    let (mut mirren, mut sorrel) = (platform.browser(), platform.browser());
    mirren.sign_up("mirren").await;
    sorrel.sign_up("sorrel").await;
    let (first, later, next_week) = (START + HOUR, START + DAY, START + 7 * DAY);
    playgroup(&mut mirren, "clinic", &[first, later]).await;
    remind(&mut sorrel, Target::Community("clinic".into())).await;

    // The reminder falls due, and nobody looks before Mirren sets the dates of next week.
    platform.advance(HOUR - REMINDER_LEAD_SECS);
    let edit = json!({ "name": "Wednesday Armorsmiths", "next_sessions": [next_week] });
    let clinic = "/api/v1/communities/clinic";
    mirren.patch(clinic, edit.clone()).await.ok();
    let delivered = inbox(&mut sorrel).await;
    assert_eq!(starts(&delivered), [first]);
    // It is about the date as it was announced.
    let InboxItem::Reminder { name, .. } = &delivered[0] else {
        panic!("expected a reminder, got {delivered:?}");
    };
    assert_eq!(name, "Tuesday Armorsmiths");

    // The date that was not due yet is gone, and nothing comes twice.
    mirren.patch(clinic, edit).await.ok();
    platform.advance(2 * DAY);
    assert_eq!(inbox(&mut sorrel).await, delivered);
    platform.advance(5 * DAY);
    assert_eq!(starts(&inbox(&mut sorrel).await), [next_week, first]);
    assert!(inbox(&mut mirren).await.is_empty());
}

#[tokio::test]
async fn an_export_has_what_is_due_and_what_is_pending_before_anyone_looks() {
    let platform = platform(SqliteStore::in_memory().unwrap()).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let first = START + HOUR;
    playgroup(&mut mirren, "clinic", &[first]).await;
    add_date(&mut mirren, first).await;
    remind(&mut mirren, Target::Community("clinic".into())).await;
    remind(&mut mirren, Target::Space("classic-cantina".into())).await;
    let guild = json!({ "slug": "the-long-table", "name": "The Long Table", "kind": "guild" });
    mirren.post("/api/v1/communities", guild).await.ok();
    let claim = json!({ "galaxy_id": "lowlight", "name": "The Low Table" });
    let chapters = "/api/v1/communities/the-long-table/chapters";
    mirren.post(chapters, claim).await.ok();

    platform.advance(HOUR);
    let mut export = async || {
        let export: serde_json::Value = mirren.get("/api/v1/me/export").await.ok().json();
        export["directory"].clone()
    };
    let exported = export().await;
    let items: Vec<InboxItem> = serde_json::from_value(exported["inbox"].clone()).unwrap();
    assert_eq!(starts(&items), [first, first]);
    assert_eq!(
        exported["chapter_claims"],
        json!([{
            "slug": "the-long-table",
            "guild_name": "The Long Table",
            "chapter_name": "The Low Table",
            "galaxy_id": "lowlight",
            "claimed_at_unix": START,
        }])
    );
    assert_eq!(export().await["inbox"], exported["inbox"]);
    // Confirmed, it is a chapter in the listing and no claim any more.
    let path = "/api/v1/origin/chapters/the-long-table";
    let headers = platform.adapter_headers("lowlight");
    let body = json!({ "origin_guild_id": "77", "members": 38 });
    let mut galaxy = platform.browser();
    let confirm = galaxy.send_with(Method::PUT, path, headers, Some(body));
    confirm.await.ok();
    assert_eq!(export().await["chapter_claims"], json!([]));
    assert_eq!(inbox(&mut mirren).await, items);
}

#[tokio::test]
async fn the_inbox_comes_in_pages() {
    let platform = platform(SqliteStore::in_memory().unwrap()).await;
    let mut mirren = platform.browser();
    mirren.sign_up("mirren").await;
    let sessions: Vec<u64> = (1..=6).map(|hours| START + hours * HOUR).collect();
    playgroup(&mut mirren, "clinic", &sessions).await;
    remind(&mut mirren, Target::Community("clinic".into())).await;
    platform.advance(3 * HOUR);
    assert_eq!(inbox(&mut mirren).await.len(), 3);
    // Replies and reminders of one second.
    let notice = json!({ "slug": "drummer", "name": "Drummer wanted", "kind": "looking_for" });
    mirren.post("/api/v1/communities", notice).await.ok();
    for number in 0..48 {
        let mut sender = platform.browser();
        sender.sign_up(&format!("sender-{number}")).await;
        let replies = "/api/v1/communities/drummer/replies";
        let reply = json!({ "message": format!("Reply {number}") });
        sender.post(replies, reply).await.ok();
        platform.advance(u64::from(number % 5 == 0));
    }
    platform.advance(3 * HOUR);

    for (limit, size) in [
        ("", 50),
        ("&limit=1", 1),
        ("&limit=7", 7),
        ("&limit=500", 50),
    ] {
        let mut found: Vec<InboxItem> = Vec::new();
        let mut before = String::new();
        loop {
            let path = format!("/api/v1/me/inbox?before={before}{limit}");
            let answer = mirren.get(&path).await.ok();
            let page: Vec<InboxItem> = answer.json();
            found.extend(page.iter().cloned());
            let Some(next) = answer.headers.get(NEXT_PAGE_HEADER) else {
                assert!(page.len() <= size);
                break;
            };
            assert_eq!(page.len(), size);
            before = next.to_str().unwrap().to_owned();
        }
        assert_eq!(found.len(), 54, "{limit}");
        let id = |item: &InboxItem| match item {
            InboxItem::Reply { item_id, .. } | InboxItem::Reminder { item_id, .. } => {
                item_id.clone()
            }
        };
        let once: BTreeSet<String> = found.iter().map(id).collect();
        assert_eq!(once.len(), 54, "{limit}");
        let stamps: Vec<u64> = found
            .iter()
            .map(|item| match item {
                InboxItem::Reply {
                    created_at_unix, ..
                }
                | InboxItem::Reminder {
                    created_at_unix, ..
                } => *created_at_unix,
            })
            .collect();
        assert!(stamps.is_sorted_by(|a, b| a >= b));
        assert_eq!(starts(&found).len(), 6);
    }
    for (query, code) in [
        ("limit=0", "invalid_request"),
        ("before=nonsense", "invalid_cursor"),
    ] {
        let answer = mirren.get(&format!("/api/v1/me/inbox?{query}")).await;
        assert_eq!(answer.error(), refusal(400, code), "{query}");
    }
}
