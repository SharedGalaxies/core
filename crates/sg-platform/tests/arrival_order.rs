//! Galaxies answer in any order, and who has which character in the end does not depend on it.

mod support;

use std::collections::BTreeMap;

use rusqlite::ffi;
use sg_platform::auth::{random_id, TokenHash};
use sg_platform::store::{
    AccountStore, Asked, Identity, IdentityStore, LinkCode, LinkStore, NewLink, NewShell,
    ProviderRef, SqliteStore,
};
use sg_proto::CharacterShell;

/// Something that Mirren or Sorrel does, with the number that it has.
#[derive(Clone, Copy, Debug)]
struct Step {
    what: What,
    /// When it was started. Everything counts from this for the one who unlinks.
    started: u64,
    number: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    /// Mirren's game account says on the galaxy's website which characters it shares.
    Website(&'static [&'static str]),
    /// Mirren signs in with the galaxy as the same game account, which adds some.
    SignIn(&'static [&'static str]),
    /// Another game account of Mirren's says on the website which characters it shares.
    Other(&'static [&'static str]),
    /// Mirren enters a code on one in the game.
    Code(&'static str),
    /// Sorrel proves one.
    Sorrel(&'static str),
    /// Mirren unlinks the galaxy or one character, which has no answer to wait for.
    UnlinkAll,
    Unlink(&'static str),
}

/// What Mirren had before.
#[derive(Clone, Copy, Debug)]
enum Before {
    /// X, which was public and is unlinked.
    Unlinked,
    /// X by code and public, so its game account is not known, and Y by the website.
    ByCode,
    /// X and Y by the website, both public.
    ByWebsite,
}

/// The characters of each of the two, whether they are linked, and whether they are to be shown.
type Outcome = [Vec<(String, bool, bool)>; 2];

fn what_comes_of(store: &SqliteStore, before: Before, steps: &[Step]) -> Outcome {
    const NOW: u64 = 100;
    // One database serves all, with new players and a galaxy of their own each time.
    let base = store.next_number().unwrap();
    let galaxy_id = format!("galaxy-{base}");
    let sessions =
        ["mirren", "sorrel"].map(|name| support::add_account(store, &format!("{name}-{base}")));
    let [mirren, sorrel] = sessions;
    let account = |session: &TokenHash| {
        let account = store.session(session, NOW).unwrap().unwrap();
        account.account_id
    };
    let link = |subject: Option<&str>, step: Step, ids: &[&str]| NewLink {
        galaxy_id: galaxy_id.clone(),
        subject: subject.map(str::to_owned),
        characters: ids
            .iter()
            .map(|id| NewShell {
                shell: CharacterShell {
                    canonical_character_id: (*id).into(),
                    origin_galaxy_id: galaxy_id.clone(),
                    display_name: (*id).into(),
                    ..Default::default()
                },
                origin_guild_id: None,
                history: Vec::new(),
            })
            .collect(),
        proved_at: NOW,
        asked: Some(Asked {
            started: base + step.started,
            proof: base + step.number,
        }),
    };
    let shell_id = |name: &str| {
        let own = store.own_characters(&account(&mirren)).unwrap();
        let own = own.into_iter().find(|own| own.character.name == name);
        own.map(|own| own.character.shell_id)
    };
    let game_account = Some("station-mirren");
    let act = |step: Step| match step.what {
        What::Website(ids) => {
            let link = link(game_account, step, ids);
            store.save_link(&link, &mirren, NOW).unwrap();
        }
        What::Other(ids) => {
            let link = link(Some("station-other"), step, ids);
            store.save_link(&link, &mirren, NOW).unwrap();
        }
        What::SignIn(ids) => {
            let identity = Identity {
                provider: ProviderRef {
                    kind: "origin".into(),
                    id: galaxy_id.clone(),
                },
                subject: "station-mirren".into(),
                label: String::new(),
                verified_email: None,
                credential: String::new(),
            };
            let link = link(game_account, step, ids);
            store
                .attach_identity(&mirren, &identity, Some(&link), NOW)
                .unwrap();
        }
        What::Code(id) => {
            let code = LinkCode {
                code: TokenHash::of(&random_id()),
                code_id: random_id(),
                session: mirren,
                galaxy_id: None,
                expires_at_unix: 1_000,
            };
            store.keep_link_code(&code, NOW).unwrap();
            let link = link(None, step, &[id]);
            assert!(store.claim_link(&code.code, &link, NOW).unwrap());
        }
        What::Sorrel(id) => {
            let link = link(Some("station-sorrel"), step, &[id]);
            store.save_link(&link, &sorrel, NOW).unwrap();
        }
        What::UnlinkAll | What::Unlink(_) => {
            while store.next_number().unwrap() < base + step.number - 1 {}
            let account = account(&mirren);
            if let What::Unlink(name) = step.what {
                if let Some(shell_id) = shell_id(name) {
                    store.unlink_character(&account, &shell_id, NOW).unwrap();
                }
            } else {
                store.unlink_galaxy(&account, &galaxy_id, NOW).unwrap();
            }
        }
    };
    let at_first = |number: u64, what: What| {
        act(Step {
            what,
            started: number,
            number,
        });
    };
    let show = |name: &str| {
        let shell_id = shell_id(name).unwrap();
        let shown = store.set_character_public(&account(&mirren), &shell_id, true);
        assert!(shown.unwrap());
    };
    match before {
        Before::Unlinked => {
            at_first(1, What::Website(&["x"]));
            show("x");
            at_first(2, What::Website(&[]));
        }
        Before::ByCode => {
            at_first(1, What::Website(&["y"]));
            at_first(2, What::Code("x"));
            show("x");
        }
        Before::ByWebsite => {
            at_first(1, What::Website(&["x", "y"]));
            show("x");
            show("y");
        }
    }
    for step in steps {
        act(*step);
    }
    sessions.map(|session| {
        let own = store.own_passport(&account(&session)).unwrap().unwrap();
        let shells = store
            .own_export(&account(&session), &BTreeMap::new(), NOW)
            .unwrap()
            .unwrap()
            .shells;
        let mut all: Vec<_> = shells
            .into_iter()
            .map(|owned| {
                let name = owned.shell.display_name;
                let is_linked = own.characters.iter().any(|own| own.character.name == name);
                (name, is_linked, owned.public)
            })
            .collect();
        all.sort();
        all
    })
}

/// Every order of so many steps.
fn orders_of(steps: usize) -> Vec<Vec<usize>> {
    let Some(last) = steps.checked_sub(1) else {
        return vec![Vec::new()];
    };
    let shorter = orders_of(last);
    let places = shorter.iter().flat_map(|order| {
        (0..steps).map(|place| {
            let mut order = order.clone();
            order.insert(place, last);
            order
        })
    });
    places.collect()
}

/// Answers arrive in any order, and what comes of them does not depend on it.
#[test]
fn the_order_of_arrival_decides_nothing() {
    use What::{Code, Other, SignIn, Sorrel, Unlink, UnlinkAll, Website};
    /// Before every step and before every unlink.
    const EARLY: u64 = 10;
    let kinds: [(What, bool); 14] = [
        (Website(&[]), false),
        (Website(&[]), true),
        (Website(&["x"]), false),
        (Website(&["x"]), true),
        (SignIn(&["x"]), false),
        (SignIn(&["x"]), true),
        (SignIn(&["y"]), false),
        (Other(&["x"]), true),
        (Other(&[]), false),
        (Code("x"), false),
        (Sorrel("x"), false),
        (UnlinkAll, false),
        (Unlink("x"), false),
        (Unlink("y"), false),
    ];
    const STEPS: usize = 3;
    let orders = orders_of(STEPS);
    let check = |store: &SqliteStore, before: Before, combination: usize| {
        let steps: [Step; STEPS] = std::array::from_fn(|place| {
            let (what, is_early) = kinds[combination / kinds.len().pow(place as u32) % kinds.len()];
            let number = 11 + place as u64;
            let started = if is_early { EARLY } else { number };
            Step {
                what,
                started,
                number,
            }
        });
        let is_unlink = |place: usize| matches!(steps[place].what, UnlinkAll | Unlink(_));
        // By which answers had arrived at each unlink. Unlinking one character calls off what is
        // under way for the others too, so there it matters whether an answer was in time.
        let mut outcomes: BTreeMap<Vec<Vec<usize>>, (Outcome, &[usize])> = BTreeMap::new();
        for order in &orders {
            let mut in_time = Vec::new();
            let mut is_possible = true;
            for (arrival, &place) in order.iter().enumerate() {
                if is_unlink(place) {
                    let mut arrived = order[..arrival].to_vec();
                    arrived.sort_unstable();
                    // Nothing arrives before it was asked.
                    is_possible &= arrived.iter().all(|earlier| *earlier < place);
                    in_time.push(arrived);
                }
            }
            if !is_possible {
                continue;
            }
            let ordered: Vec<Step> = order.iter().map(|&place| steps[place]).collect();
            let outcome = what_comes_of(store, before, &ordered);
            let known = outcomes.entry(in_time).or_insert((outcome.clone(), order));
            assert_eq!(
                outcome, known.0,
                "{before:?} {steps:?} in the order {order:?} and {:?}",
                known.1
            );
        }
        let mut all = outcomes.values().map(|(outcome, _)| outcome);
        let first = all.next().unwrap();
        for other in all {
            let names = |outcome: &Outcome| {
                let names = |own: &Vec<(String, bool, bool)>| {
                    own.iter().map(|own| own.0.clone()).collect::<Vec<_>>()
                };
                [names(&outcome[0]), names(&outcome[1])]
            };
            assert_eq!(names(other), names(first), "{before:?} {steps:?}");
            if !steps.iter().any(|step| matches!(step.what, Unlink(_))) {
                assert_eq!(other, first, "{before:?} {steps:?}");
            }
        }
    };
    // SQLite counts its memory under a lock that all databases of a process share, which would make
    // the threads below wait for each other.
    //
    // SAFETY: SQLite has to be configured before its first use, and this is the only test here.
    let configured = unsafe { ffi::sqlite3_config(ffi::SQLITE_CONFIG_MEMSTATUS, 0) };
    assert_eq!(configured, ffi::SQLITE_OK);
    /// Of the combinations, each with a database of its own.
    const PARTS: usize = 3;
    std::thread::scope(|scope| {
        for before in [Before::Unlinked, Before::ByCode, Before::ByWebsite] {
            for part in 0..PARTS {
                let check = &check;
                scope.spawn(move || {
                    let store = SqliteStore::in_memory().unwrap();
                    let combinations = 0..kinds.len().pow(STEPS as u32);
                    let mine = combinations.skip(part).step_by(PARTS);
                    mine.for_each(|combination| check(&store, before, combination));
                });
            }
        }
    });
    a_character_that_was_left_out_later_stays_unlinked();
}

/// What one player did, in orders in which a choice to leave a character out must hold.
fn a_character_that_was_left_out_later_stays_unlinked() {
    use What::{Code, Other, SignIn, Unlink, UnlinkAll, Website};
    let store = SqliteStore::in_memory().unwrap();
    let step = |what, started, number| Step {
        what,
        started,
        number,
    };
    // A sign-in from before an unlink asks the galaxy only after the website was used.
    let unlink = step(Unlink("y"), 12, 12);
    let left_out = step(Website(&[]), 13, 14);
    let slow = step(SignIn(&["x"]), 11, 15);
    // An answer that says whose X is, a code for X, and then a refresh without X.
    let named = step(Website(&["x"]), 11, 11);
    let code = step(Code("x"), 12, 12);
    let refresh = step(Website(&[]), 13, 13);
    // An answer from before an unlink links nothing, and still tells what is not to be shared.
    let unlink_all = step(UnlinkAll, 11, 11);
    let late_refresh = step(Website(&[]), 10, 13);
    // X moves to another game account, whose answer from before an unlink links nothing.
    let without_x = step(Website(&["y"]), 11, 11);
    let moved = step(Other(&["x"]), 10, 13);
    for (before, steps) in [
        (Before::ByWebsite, [without_x, unlink, moved]),
        (Before::ByWebsite, [unlink, moved, without_x]),
        (Before::ByWebsite, [unlink_all, code, late_refresh]),
        (Before::ByWebsite, [unlink_all, late_refresh, code]),
        (Before::ByWebsite, [unlink, left_out, slow]),
        (Before::ByWebsite, [unlink, slow, left_out]),
        (Before::ByCode, [named, code, refresh]),
        (Before::ByCode, [code, named, refresh]),
        (Before::ByCode, [code, refresh, named]),
    ] {
        let [mirren, _] = what_comes_of(&store, before, &steps);
        let x = ("x".to_owned(), false, true);
        assert!(mirren.contains(&x), "{steps:?}: {mirren:?}");
    }
}
