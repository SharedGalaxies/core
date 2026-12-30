//! Visits from the first frame to the last, and in two Shared Spaces at once: a galaxy without a game,
//! an Edge adapter and a live Shared Core.

mod support;

use std::time::Duration;

use sg_adapter_common::entry::ExitReason;
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::test_adapter::{Action, TestAdapter, TestAdapterConfig, View};
use sg_adapter_restoration::test_client::{ClientLogin, ClientWorld, RestorationTestClient};
use sg_gateway::{GatewayConfig, GatewayServer};
use sg_modules::ASSETS_CLASSIC_BASE_V1;
use sg_proto::{ErrorCode, Posture};
use sg_space::{SpaceConfig, SpacePolicy};
use support::peer::{near, run_until, start as start_peer};
use support::witness::{News, Witness};
use support::*;

const NEIGHBOR: &str = "swg-source";
const MARKET: &str = "market";
const STEP: Duration = Duration::from_millis(100);

/// A cantina with room for `max_visitors`.
fn cantina_for(max_visitors: usize) -> SpaceConfig {
    SpaceConfig {
        max_visitors,
        ..cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1])
    }
}

/// Sends a character into its space and waits until its client can load it.
async fn arrive(peer: &mut TestAdapter, character: &str) -> u64 {
    peer.enter(&admission(NEIGHBOR, character)).await.unwrap();
    run_until(&mut [peer], "the visitor arrives", |[peer]| {
        peer.is_there(character)
    })
    .await;
    peer.view(character).visit_id
}

// The way in and out

#[tokio::test]
async fn visitors_that_leave_as_soon_as_they_are_ready_are_gone_for_everyone() {
    let core = start_core(&[]).await;
    let mut witness = Witness::join(&core).await;
    let mut peer = start_peer(&core, NEIGHBOR).await;
    for both_leave in [false, true] {
        let leia = peer.visit(admission(NEIGHBOR, "leia")).await;
        assert_eq!(witness.next().await, News::Joined(leia));
        let han = arrive(&mut peer, "han").await;
        // All at once.
        assert!(peer.ready("han").await);
        assert!(peer.leave("han"));
        if both_leave {
            assert!(peer.leave("leia"));
        }
        peer.run(Duration::from_millis(20)).await;

        // The Shared Core did announce Han.
        assert_eq!(witness.next().await, News::Joined(han));
        let mut left = vec![witness.next().await];
        if both_leave {
            left.push(witness.next().await);
            assert!(left.contains(&News::Left(leia)));
        } else {
            assert_eq!(peer.view("leia").others.len(), 1, "only the witness");
            assert!(peer.leave("leia"));
            peer.run(Duration::from_millis(20)).await;
            assert_eq!(witness.next().await, News::Left(leia));
        }
        assert!(left.contains(&News::Left(han)));
        assert_eq!(witness.news().await, []);
        assert_eq!(peer.active_entries(), 0);
    }
}

#[tokio::test]
async fn last_words_are_heard_before_the_speaker_goes() {
    let core = start_core(&[]).await;
    let mut witness = Witness::join(&core).await;
    let mut peer = start_peer(&core, NEIGHBOR).await;
    let han = peer.visit(admission(NEIGHBOR, "han")).await;
    assert_eq!(witness.next().await, News::Joined(han));
    peer.act("han", Action::Say("farewell".into()));
    peer.act("han", Action::Leave);
    peer.run(Duration::from_millis(20)).await;
    assert_eq!(witness.next().await, News::Said(han, "farewell".into()));
    assert_eq!(witness.next().await, News::Left(han));
}

#[tokio::test]
async fn whoever_leaves_makes_room_for_the_next_visitor_at_once() {
    let core = host([cantina_for(1)], |config| config).await;
    let mut peer = start_peer(&core, NEIGHBOR).await;
    for character in ["han", "leia", "leia", "han"] {
        // Nothing has been passed on since the visitor before left.
        peer.visit(admission(NEIGHBOR, character)).await;
        assert!(peer.leave(character));
    }
    assert_eq!(peer.take_refusals(), []);
    let returned = peer.returned();
    assert_eq!(returned.len(), 4);
    let left = returned.iter();
    assert!(left
        .map(|action| &action.reason)
        .all(|reason| *reason == ExitReason::LeaveSpace));
}

/// Until the Shared Core answers, nobody can tell it which visit to end. The place is taken until then,
/// and not for longer.
#[tokio::test]
async fn an_entry_that_is_called_off_gives_its_place_back_once_it_is_answered() {
    let core = host([cantina_for(1)], |config| config).await;
    let mut peer = start_peer(&core, NEIGHBOR).await;
    peer.enter(&admission(NEIGHBOR, "han")).await.unwrap();
    assert!(peer.leave("han"));
    peer.enter(&admission(NEIGHBOR, "leia")).await.unwrap();
    run_until(&mut [&mut peer], "Leia is refused", |[peer]| {
        peer.returned().len() == 2
    })
    .await;
    let refused = peer.take_refusals();
    assert!(
        matches!(&refused[..], [(who, error)] if who == "leia" && error.code() == ErrorCode::SpaceFull),
        "{refused:?}"
    );

    peer.visit(admission(NEIGHBOR, "leia")).await;
    assert_eq!(peer.active_entries(), 1);
    assert_eq!(peer.view("han"), View::default(), "Han never arrived");
}

#[tokio::test]
async fn visitors_whose_clients_never_finish_loading_are_brought_home_and_can_come_back() {
    // Either side may be the first to lose patience.
    for core_waits in [Duration::from_millis(400), Duration::from_secs(30)] {
        let policy = SpacePolicy::default().with_prepare_timeout(core_waits);
        // Room for the witness and Han, unless his first visit is still there.
        let core = host_with_policy([cantina_for(2)], policy, |config| config).await;
        let mut witness = Witness::join(&core).await;
        let mut peer = TestAdapter::connect(TestAdapterConfig {
            prepare_timeout: Duration::from_millis(600),
            ..TestAdapterConfig::classic(core_client(&core, NEIGHBOR))
        })
        .await
        .unwrap();

        arrive(&mut peer, "han").await;
        run_until(&mut [&mut peer], "Han is home", |[peer]| {
            !peer.returned().is_empty()
        })
        .await;
        let reason = peer.returned()[0].reason.clone();
        assert!(matches!(reason, ExitReason::EntryRejected { .. }));

        let again = peer.visit(admission(NEIGHBOR, "han")).await;
        assert_eq!(witness.next().await, News::Joined(again));
        // Those who did finish may stay.
        peer.run(Duration::from_millis(700)).await;
        assert!(peer.is_there("han"));
        assert_eq!(peer.returned().len(), 1);
        assert_eq!(witness.news().await, []);
    }
}

#[tokio::test]
async fn visits_of_a_shared_core_that_restarted_are_not_taken_for_earlier_ones() {
    let core = start_core(&[]).await;
    let address = core.local_addr();
    let mut peer = start_peer(&core, NEIGHBOR).await;
    // Of the two names, that of the earlier visitor comes later in the alphabet.
    let earlier = peer.visit(admission(NEIGHBOR, "wedge")).await;
    core.shutdown().await;
    run_until(&mut [&mut peer], "Wedge is home", |[peer]| {
        !peer.returned().is_empty()
    })
    .await;
    let restart = async {
        loop {
            let handler = handler([cantina_for(50)], SpacePolicy::default());
            match GatewayServer::bind(address, GatewayConfig::new(handler)).await {
                Ok(core) => return core,
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    let _core = within("the restart", restart).await;

    let han = peer.visit(admission(NEIGHBOR, "han")).await;
    assert_eq!(han, earlier, "the Shared Core counts from the start again");
    let leia = peer.visit(admission(NEIGHBOR, "leia")).await;
    peer.act("leia", Action::Say("hello".into()));
    run_until(&mut [&mut peer], "Han hears Leia", |[peer]| {
        peer.view("han").chat == [(leia, "hello".to_owned())]
    })
    .await;
    assert!(peer.view("han").named("LEIA").is_some());
    let wedge = peer.view("wedge");
    assert!(
        wedge.chat.is_empty() && wedge.others.is_empty(),
        "{wedge:?}"
    );
}

// Two Shared Spaces at once

async fn enter_edge(
    edge: &mut EdgeAdapter,
    space_id: &str,
    character: &str,
) -> (RestorationTestClient, u64) {
    let admission: EntryAdmission = admission_to(space_id, GALAXY, character);
    let entering = edge.authorize_entry(token(character), admission);
    entering.await.unwrap();
    let login = ClientLogin::new(edge.local_addr(), token(character), home_oid(character));
    let client = RestorationTestClient::enter(login).await;
    match within("the visit", edge.next_event()).await {
        Some(EdgeEvent::VisitStarted { visit_id, .. }) => (client, visit_id),
        other => panic!("{character} does not arrive: {other:?}"),
    }
}

/// The names of everybody else that a game client shows.
fn others_at_edge(world: &ClientWorld) -> Vec<String> {
    let names = world
        .others()
        .map(|(_, other)| other.character_name().to_owned());
    let mut names: Vec<String> = names.collect();
    names.sort();
    names
}

fn others_of(view: &View) -> Vec<String> {
    let names = view.others.values();
    let mut names: Vec<String> = names.map(|o| o.looks.display_name.clone()).collect();
    names.sort();
    names
}

fn said_at_edge(world: &ClientWorld) -> Vec<&str> {
    world.chat.iter().map(|chat| &*chat.text).collect()
}

fn said(view: &View) -> Vec<&str> {
    view.chat.iter().map(|(_, text)| &**text).collect()
}

/// Two galaxies with one connection each have a visitor in either of two spaces, which are the same
/// room, so that nothing but the space keeps them apart.
#[tokio::test]
async fn players_of_one_galaxy_visit_two_spaces_at_once_over_one_connection() {
    let spaces = [CANTINA, MARKET].map(|id| cantina_space(id, &[], &[], &[ASSETS_CLASSIC_BASE_V1]));
    let core = host(spaces, |config| config).await;
    let bind_addr = "127.0.0.1:0".parse().unwrap();
    let mut config = EdgeConfig::classic(bind_addr, core_client(&core, GALAXY), CANTINA);
    config.spaces.insert(MARKET.into());
    let mut edge = EdgeAdapter::start(config).await.unwrap();
    let mut peer = start_peer(&core, NEIGHBOR).await;

    peer.visit(admission_to(CANTINA, NEIGHBOR, "greedo")).await;
    peer.visit(admission_to(MARKET, NEIGHBOR, "lobot")).await;
    let (han, han_visit) = enter_edge(&mut edge, CANTINA, "han").await;
    let (leia, leia_visit) = enter_edge(&mut edge, MARKET, "leia").await;

    // Each sees the one other visitor in the same space.
    run_until(&mut [&mut peer], "the players arrive", |[peer]| {
        ["greedo", "lobot"].map(|character| others_of(&peer.view(character))) == [["HAN"], ["LEIA"]]
    })
    .await;
    for (client, other) in [(&han, "GREEDO"), (&leia, "LOBOT")] {
        client
            .wait_until("the other visitor", |world| {
                others_at_edge(world) == [other]
            })
            .await;
    }

    // Speech and postures stay in the space, and so do emotes, even at someone in the other one.
    peer.act("greedo", Action::Say("greedo in the cantina".into()));
    peer.act("lobot", Action::Say("lobot in the market".into()));
    han.say("han in the cantina");
    leia.say("leia in the market");
    let oid_of = |client: &RestorationTestClient, name| client.world().other(name).unwrap().0;
    han.emote("bow", Some(oid_of(&leia, "LOBOT")));
    leia.emote("bow", Some(oid_of(&han, "GREEDO")));
    for (character, target) in [("greedo", leia_visit), ("lobot", han_visit)] {
        let emote = Action::Emote {
            emote: "wave".into(),
            target: Some(target),
        };
        peer.act(character, emote);
    }
    peer.act("greedo", Action::TakePosture(Posture::Sitting));
    leia.take_posture(Posture::Crouched);
    run_until(&mut [&mut peer], "both hear their space", |[peer]| {
        let (greedo, lobot) = (peer.view("greedo"), peer.view("lobot"));
        let leia = lobot.others.get(&leia_visit);
        !greedo.emotes.is_empty()
            && !lobot.emotes.is_empty()
            && leia.is_some_and(|leia| leia.posture == Posture::Crouched)
    })
    .await;
    let postures = |world: &ClientWorld| {
        let others = world.others();
        others.map(|(_, other)| other.posture).collect::<Vec<_>>()
    };
    let (sitting, standing) = (Some(Posture::Sitting), Some(Posture::Standing));
    let world = han.wait_until("Greedo waves and sits", |world| {
        world.emotes.len() == 2 && postures(world) == [sitting] && world.chat.len() == 2
    });
    world.await;
    let world = leia.wait_until("Lobot waves", |world| {
        world.emotes.len() == 2 && world.chat.len() == 2
    });
    let world = world.await;
    assert_eq!(postures(&world), [standing]);
    let greedos = peer.view("greedo").others[&han_visit].posture;
    assert_eq!(greedos, Posture::Standing);

    // So does what a space lists of its visitors.
    han.say("/directory");
    leia.say("/directory");
    for (client, present, absent) in [
        (&han, ["HAN", "GREEDO"], ["LEIA", "LOBOT"]),
        (&leia, ["LEIA", "LOBOT"], ["HAN", "GREEDO"]),
    ] {
        let world = client
            .wait_until("the directory", |world| !world.pages.is_empty())
            .await;
        let listed = world.pages.values().next().unwrap().items.join("\n");
        assert!(present.iter().all(|name| listed.contains(name)), "{listed}");
        assert!(!absent.iter().any(|name| listed.contains(name)), "{listed}");
    }

    // Two walk about, and are followed in their own space only.
    let leias_place = peer.view("lobot").others[&leia_visit].place;
    let greedos_place = |world: &ClientWorld| {
        let (oid, _) = world.other("GREEDO").unwrap();
        world.place_of(oid).unwrap()
    };
    let greedo_stood = greedos_place(&han.world());
    han.walk(&through_the_portal(), 5.5, STEP).await;
    let aside = foyer(0.5, -3.0);
    let step = Action::Move {
        place: aside,
        speed: 5.0,
    };
    peer.act("lobot", step);
    run_until(&mut [&mut peer], "Han is at the bar", |[peer]| {
        let view = peer.view("greedo");
        near(view.others[&han_visit].place, bar(0.0, 2.5))
    })
    .await;
    leia.wait_until("Lobot steps aside", |world| {
        let lobot = world
            .other("LOBOT")
            .and_then(|(oid, _)| world.place_of(oid));
        lobot.is_some_and(|place| near(place, aside))
    })
    .await;
    let lobots = peer.view("lobot");
    assert_eq!(lobots.others[&leia_visit].place, leias_place);
    assert_eq!(greedos_place(&han.world()), greedo_stood);
    assert_eq!(peer.view("lobot").corrections, []);

    // Somebody comes and somebody goes, each in one space.
    peer.visit(admission_to(MARKET, NEIGHBOR, "dengar")).await;
    peer.act("greedo", Action::Leave);
    run_until(&mut [&mut peer], "Greedo is gone", |[peer]| {
        !peer.is_there("greedo") && others_of(&peer.view("lobot")) == ["DENGAR", "LEIA"]
    })
    .await;
    leia.wait_until("Dengar arrives", |world| {
        others_at_edge(world) == ["DENGAR", "LOBOT"]
    })
    .await;
    han.wait_until("Greedo is gone", |world| others_at_edge(world).is_empty())
        .await;
    assert!(peer.is_there("lobot"));
    assert_eq!(others_of(&peer.view("dengar")), ["LEIA", "LOBOT"]);

    // Whatever crossed over would have arrived before this.
    peer.act("lobot", Action::Say("lobot is still here".into()));
    han.say("han is alone");
    han.wait_until("Han hears himself", |world| world.chat.len() == 3)
        .await;
    run_until(&mut [&mut peer], "Dengar hears Lobot", |[peer]| {
        !peer.view("dengar").chat.is_empty()
    })
    .await;
    leia.wait_until("Leia hears Lobot", |world| world.chat.len() == 3)
        .await;
    let sorted = |mut texts: Vec<&str>| {
        texts.sort();
        texts.join("; ")
    };
    let cantina = "greedo in the cantina; han in the cantina";
    let market = "leia in the market; lobot in the market";
    assert_eq!(said(&peer.view("greedo")), ["han in the cantina"]);
    let lobots = peer.view("lobot");
    assert_eq!(said(&lobots), ["leia in the market"]);
    assert_eq!(said(&peer.view("dengar")), ["lobot is still here"]);
    let hans = han.world().clone();
    assert_eq!(sorted(said_at_edge(&hans)[..2].to_vec()), cantina);
    assert_eq!(said_at_edge(&hans)[2..], ["han is alone"]);
    let leias = leia.world().clone();
    assert_eq!(sorted(said_at_edge(&leias)[..2].to_vec()), market);
    assert_eq!(said_at_edge(&leias)[2..], ["lobot is still here"]);
    // Nobody is told that an emote was meant for someone in the other space.
    let bow = |who| [(who, None, "bow".to_owned())];
    assert_eq!(peer.view("greedo").emotes, bow(han_visit));
    assert_eq!(lobots.emotes, bow(leia_visit));
    for world in [&hans, &leias] {
        let emotes = world.emotes.iter();
        let mut emotes: Vec<_> = emotes.map(|shown| (&*shown.emote, shown.target)).collect();
        emotes.sort();
        assert_eq!(emotes, [("bow", 0), ("wave", 0)]);
        assert_eq!(world.faults, Vec::<String>::new());
    }
    assert_eq!(peer.take_refusals(), []);
}
