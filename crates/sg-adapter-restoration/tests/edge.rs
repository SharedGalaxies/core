//! The Edge adapter end to end: simulated Restoration clients, the edge adapter and a live Shared Core.

mod support;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use sg_adapter_common::client::ClientError;
use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::content_catalog::{classic_base_catalog, TemplateKind};
use sg_adapter_common::entry::{
    CharacterLifecycleState, EntryMode, ExitReason, ReturnAction, ReturnCheckpoint,
};
use sg_adapter_restoration::dialect::ClientPermissions;
use sg_adapter_restoration::edge::{
    EdgeAdapter, EdgeConfig, EdgeError, EdgeEvent, EdgeStats, RejectedMoves,
};
use sg_adapter_restoration::link::{
    AdmissionError, EntryAdmission, LinkError, LinkEvent, SharedCoreLink,
};
use sg_adapter_restoration::oid;
use sg_adapter_restoration::presentation::Presenter;
use sg_adapter_restoration::test_adapter::Action;
use sg_adapter_restoration::test_client::{
    ClientLogin, ClientWorld, Place, RestorationTestClient, WornItem,
};
use sg_adapter_restoration::wire::encode_customization;
use sg_assets::AssetManifest;
use sg_gateway::{GatewayConfig, GatewayServer};
use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_proto::{ErrorCode, ModerationAction, MoveIntent, Payload, Posture, SuiButton, Transform};
use sg_space::SpacePolicy;
use support::peer::start as start_peer;
use support::scripted::ScriptedCore;
use support::witness::{News, Witness};
use support::*;

const STEP: Duration = Duration::from_millis(100);

async fn start_edge(core: &GatewayServer) -> EdgeAdapter {
    start_edge_with(core, |config| config).await
}

async fn start_edge_with(
    core: &GatewayServer,
    adjust: impl FnOnce(EdgeConfig) -> EdgeConfig,
) -> EdgeAdapter {
    EdgeAdapter::start(adjust(edge_config(core))).await.unwrap()
}

fn edge_config(core: &GatewayServer) -> EdgeConfig {
    let bind_addr = "127.0.0.1:0".parse().unwrap();
    EdgeConfig::classic(bind_addr, core_client(core, GALAXY), CANTINA)
}

fn login(edge: &EdgeAdapter, character: &str) -> ClientLogin {
    ClientLogin::new(edge.local_addr(), token(character), home_oid(character))
}

async fn next_event(edge: &mut EdgeAdapter) -> EdgeEvent {
    within("an adapter event", edge.next_event()).await.unwrap()
}

async fn visit(edge: &mut EdgeAdapter, admission: EntryAdmission) -> (RestorationTestClient, u64) {
    let character = admission.canonical_character_id.clone();
    edge.authorize_entry(token(&character), admission)
        .await
        .unwrap();
    let client = RestorationTestClient::enter(login(edge, &character)).await;
    (client, started(edge, &character).await)
}

async fn started(edge: &mut EdgeAdapter, character: &str) -> u64 {
    let EdgeEvent::VisitStarted {
        canonical_character_id,
        visit_id,
        ..
    } = next_event(edge).await
    else {
        panic!("expected the visit to start");
    };
    assert_eq!(canonical_character_id, character);
    visit_id
}

async fn returned(edge: &mut EdgeAdapter) -> ReturnAction {
    match next_event(edge).await {
        EdgeEvent::Returned(action) => action,
        other => panic!("expected a return, got {other:?}"),
    }
}

/// Fails if a client received something a real one could not have processed.
fn assert_no_faults(clients: &[&RestorationTestClient]) {
    for client in clients {
        assert_eq!(client.world().faults, Vec::<String>::new());
    }
}

/// Waits until `client` could play on at home, and checks that it stands exactly where it left.
async fn home_at(
    client: &RestorationTestClient,
    character: &str,
    checkpoint: ReturnCheckpoint,
    cell: u32,
) -> ClientWorld {
    let world = client
        .wait_until("the home scene is playable", |world| {
            world.scenes_started == 2 && world.is_playable()
        })
        .await;
    let scene = world.scene.clone().unwrap();
    assert_eq!(scene.terrain, format!("terrain/{}.trn", checkpoint.scene));
    assert_eq!(scene.player_oid, home_oid(character));
    assert_eq!(scene.start_position, checkpoint.world_pos);
    assert_eq!(scene.start_yaw, checkpoint.yaw);
    let own = &world.objects[&home_oid(character)];
    assert_eq!(own.name, character.to_uppercase());
    assert_eq!(own.template_crc, client_crc(SPECIES_TWILEK_FEMALE));
    assert_eq!(own.container.unwrap_or(0), checkpoint.cell_id);
    let place = world.own_place().unwrap();
    assert_eq!((place.cell, place.position), (cell, checkpoint.pos));
    assert!((place.yaw - checkpoint.yaw).abs() < 1e-5);
    assert_eq!(
        world.outfit_of(world.own_oid()),
        [item(WEARABLE_SHIRT, 0), item(WEARABLE_BOOTS, 12)]
    );
    assert_eq!(
        world.foreign_objects(),
        0,
        "something of the Shared Space is left"
    );
    world
}

fn item(path: &str, color: i32) -> WornItem {
    WornItem {
        template_crc: client_crc(path),
        appearance: encode_customization(&worn(path, color).customization_vars),
    }
}

#[tokio::test]
async fn a_client_loads_the_cantina_and_sees_itself_dressed() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;

    let world = han.world().clone();
    let scene = world.scene.clone().unwrap();
    assert_eq!(scene.terrain, TERRAIN_TATOOINE);
    assert_eq!(scene.player_template, SPECIES_TWILEK_FEMALE);
    assert_eq!(scene.start_position, [0.0, 0.0, -3.0]);
    assert!(oid::is_ephemeral(world.own_oid()));
    assert_ne!(world.own_oid(), home_oid("han"));
    assert_eq!(world.own_place(), Some(foyer(0.0, -3.0)));

    let own = &world.objects[&world.own_oid()];
    assert!(own.complete);
    assert_eq!(own.name, "HAN");
    assert_eq!(own.scale, 0.93);
    assert_eq!(own.run_speed, 5.876);
    assert_eq!(world.permissions, Some(ClientPermissions::VISITOR));
    // The building whose interior the Shared Core's collision was made from.
    let building = "object/building/player/city/shared_cantina_tatooine.iff";
    let mut objects = world.objects.values();
    assert!(objects.any(|object| object.template_crc == client_crc(building)));
    assert_eq!(
        world.outfit_of(world.own_oid()),
        [item(WEARABLE_SHIRT, 0), item(WEARABLE_BOOTS, 12)]
    );
    assert_no_faults(&[&han]);
}

/// Enters with a client that keeps loading until told otherwise.
async fn start_loading(
    edge: &mut EdgeAdapter,
    admission: EntryAdmission,
) -> (RestorationTestClient, u64) {
    let character = admission.canonical_character_id.clone();
    edge.authorize_entry(token(&character), admission)
        .await
        .unwrap();
    let login = login(edge, &character).loading_slowly();
    let client = RestorationTestClient::connect(login).await.unwrap();
    client
        .wait_until("the scene arrives", |world| world.has_own_character())
        .await;
    (client, started(edge, &character).await)
}

#[tokio::test]
async fn others_see_a_visitor_once_its_client_reports_the_scene_as_loaded() {
    let core = start_core(&[]).await;
    let mut witness = Witness::join(&core).await;
    let mut edge = start_edge(&core).await;
    let (han, han_visit) = start_loading(&mut edge, in_world_admission(GALAXY, "han")).await;
    let (leia, leia_visit) = visit(&mut edge, admission(GALAXY, "leia")).await;

    // The server does not call the scene loaded before the client does, and the Shared Core keeps
    // Han to itself. Whatever a loading client sends is not passed on, or it would be refused.
    han.say("too early");
    han.move_to(foyer(0.0, -2.5), 5.5);
    han.wait_until("Leia appears", |world| world.other("LEIA").is_some())
        .await;
    assert_eq!(witness.news().await, [News::Joined(leia_visit)]);
    assert!(!han.world().ready);
    assert!(leia.world().other("HAN").is_none());

    // One report is enough. The answer comes with every one.
    han.finish_loading();
    han.finish_loading();
    han.wait_until("the server confirms", |world| world.is_playable())
        .await;
    assert_eq!(witness.next().await, News::Joined(han_visit));
    leia.wait_until("Han appears", |world| world.other("HAN").is_some())
        .await;
    han.say("just in time");
    let said = News::Said(han_visit, "just in time".into());
    assert_eq!(witness.next().await, said);
    assert_eq!(witness.news().await, []);

    // The way home works alike.
    edge.leave("han").await.unwrap();
    let action = returned(&mut edge).await;
    assert_eq!(action.reason, ExitReason::LeaveSpace);
    let at_home = |world: &ClientWorld| world.scenes_started == 2 && world.has_own_character();
    han.wait_until("the home scene arrives", at_home).await;
    assert!(!han.world().ready);
    han.finish_loading();
    home_at(&han, "han", checkpoint(), 0).await;
    assert_eq!(edge.stats().await.unwrap().homes_loaded, 1);
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn a_client_that_leaves_while_loading_was_never_there() {
    let core = start_core(&[]).await;
    let mut witness = Witness::join(&core).await;
    let mut edge = start_edge(&core).await;
    for depart in [
        RestorationTestClient::disconnect,
        RestorationTestClient::log_out,
    ] {
        let (han, _) = start_loading(&mut edge, in_world_admission(GALAXY, "han")).await;
        depart(&han);
        let action = returned(&mut edge).await;
        assert_eq!(action.reason, ExitReason::LeaveSpace);
        assert_eq!(action.restore_checkpoint, Some(checkpoint()));
        let state = edge.state("han").await.unwrap();
        assert_eq!(state, CharacterLifecycleState::AtOrigin);
    }
    // Leia comes after Han left, over the same connection.
    let (_leia, leia_visit) = visit(&mut edge, admission(GALAXY, "leia")).await;
    assert_eq!(witness.next().await, News::Joined(leia_visit));
    assert_eq!(witness.news().await, []);
    let stats = edge.stats().await.unwrap();
    assert_eq!(
        (stats.active_entries, stats.visitors, stats.visitor_ids),
        (1, 2, 2)
    );
}

#[tokio::test]
async fn a_client_that_loads_too_long_is_sent_home() {
    let policy = SpacePolicy::default().with_prepare_timeout(Duration::from_millis(50));
    let cantina = cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]);
    let core = host_with_policy([cantina], policy, |config| config).await;
    let mut witness = Witness::join(&core).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = start_loading(&mut edge, in_world_admission(GALAXY, "han")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    han.finish_loading();
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    assert_eq!(edge.stats().await.unwrap().active_entries, 0);
    let at_home = |world: &ClientWorld| world.scenes_started == 2 && world.has_own_character();
    han.wait_until("the home scene arrives", at_home).await;
    han.finish_loading();
    home_at(&han, "han", checkpoint(), 0).await;
    assert_eq!(witness.news().await, []);
}

#[tokio::test]
async fn a_client_with_another_version_of_the_content_is_refused() {
    let core = host([pinned_cantina()], |config| config).await;
    let mut witness = Witness::join(&core).await;
    let mut edge = start_edge(&core).await;

    let outdated = EntryAdmission {
        client: Some(unpatched()),
        ..in_world_admission(GALAXY, "han")
    };
    edge.authorize_entry(token("han"), outdated).await.unwrap();
    let han = RestorationTestClient::connect(login(&edge, "han"))
        .await
        .unwrap();
    let action = returned(&mut edge).await;
    let ExitReason::EntryRejected { reason } = action.reason else {
        panic!("expected a refusal, got {:?}", action.reason);
    };
    assert!(reason.contains(ASSETS_CLASSIC_BASE_V1), "{reason}");
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    let world = han
        .wait_until("Han is home", |world| world.is_playable())
        .await;
    assert_eq!(
        (world.scenes_started, world.own_oid()),
        (1, home_oid("han"))
    );
    assert_eq!(edge.stats().await.unwrap().active_entries, 0);

    // A patched client of the same galaxy gets in with what the adapter's own catalog hashes to.
    let (leia, leia_visit) = visit(&mut edge, admission(GALAXY, "leia")).await;
    assert_eq!(witness.next().await, News::Joined(leia_visit));
    assert_eq!(witness.news().await, []);
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn visitors_see_each_other_whoever_came_first() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;

    for (observer, name) in [(&han, "LEIA"), (&leia, "HAN")] {
        let world = observer
            .wait_until("the other appears", |world| world.other(name).is_some())
            .await;
        let (oid, seen) = world.other(name).unwrap();
        assert_eq!(seen.template_crc, client_crc(SPECIES_TWILEK_FEMALE));
        assert_eq!(seen.scale, 0.93);
        assert_eq!(
            seen.appearance,
            encode_customization(&shell(GALAXY, "x").customization_vars)
        );
        assert_eq!(seen.posture, Some(Posture::Standing));
        // The custom robe between them is gone, the boots after it are not.
        assert!(!seen.outfit_abandoned);
        assert_eq!(
            world.outfit_of(oid),
            [item(WEARABLE_SHIRT, 0), item(WEARABLE_BOOTS, 12)]
        );
    }
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn walking_crosses_the_portal_and_walls_push_back() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;

    han.walk(&through_the_portal(), 5.5, STEP).await;
    let near = |place: Option<Place>, goal: Place| {
        place.is_some_and(|place| place.cell == goal.cell && place.distance(&goal) < 0.01)
    };
    let world = leia
        .wait_until("Han is in the cantina", |world| {
            let han = world.other("HAN").map(|(oid, _)| oid);
            near(han.and_then(|oid| world.place_of(oid)), bar(0.0, 2.5))
        })
        .await;
    assert_eq!(world.other("HAN").unwrap().1.speed, 5.5);
    assert!(han.world().corrections.is_empty());

    // Through the wall beside the entrance.
    han.move_to(beyond_the_wall(), 5.5);
    let world = han
        .wait_until("the wall pushes back", |world| {
            !world.corrections.is_empty()
        })
        .await;
    assert_eq!(world.corrections.len(), 1);
    assert!(near(Some(world.corrections[0].place), bar(0.0, 2.5)));

    // The correction was acknowledged, so movement goes on.
    han.move_to(bar(0.5, 2.5), 5.5);
    leia.wait_until("Han moves again", |world| {
        let han = world.other("HAN").map(|(oid, _)| oid);
        near(han.and_then(|oid| world.place_of(oid)), bar(0.5, 2.5))
    })
    .await;
    assert_eq!(han.world().corrections.len(), 1);
    assert_eq!(
        edge.stats().await.unwrap().rejected_moves,
        RejectedMoves {
            blocked: 1,
            ..Default::default()
        }
    );
    // Nobody ever saw Han inside or behind the wall.
    for sighting in &leia.world().sightings {
        assert_ne!(sighting.place.position, beyond_the_wall().position);
    }
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn speech_emotes_and_postures_reach_the_others_and_the_speaker() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    let seen_by_han = han
        .wait_until("Leia appears", |world| world.other("LEIA").is_some())
        .await;

    han.say("I have a bad feeling about this. Ö");
    let leia_oid = seen_by_han.other("LEIA").unwrap().0;
    han.emote("bow", Some(leia_oid));
    han.take_posture(Posture::Sitting);
    for client in [&han, &leia] {
        let world = client
            .wait_until("everything arrives", |world| {
                let sitting = world
                    .objects
                    .values()
                    .any(|object| object.posture == Some(Posture::Sitting));
                !world.chat.is_empty() && !world.emotes.is_empty() && sitting
            })
            .await;
        let han_oid = seen_by_han.own_oid();
        assert_eq!(world.chat[0].source, han_oid);
        assert_eq!(world.chat[0].speaker, "HAN");
        assert_eq!(world.chat[0].text, "I have a bad feeling about this. Ö");
        assert_eq!(world.emotes[0].emote, "bow");
        assert_eq!(world.emotes[0].source, han_oid);
        assert_eq!(world.emotes[0].target, leia_oid);
        assert_eq!(world.objects[&han_oid].posture, Some(Posture::Sitting));
    }
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn sui_windows_open_answer_and_follow_up() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    let (_leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;

    han.say("/directory");
    let world = han
        .wait_until("the directory opens", |world| !world.pages.is_empty())
        .await;
    let page = world.pages.values().next().unwrap();
    assert_eq!(page.page_name, "Script.listBox");
    assert_eq!(page.items.len(), 2);
    let leia = page.items.iter().position(|item| item.contains("LEIA"));
    let first = page.page_id;
    han.answer_page(first, SuiButton::Ok, leia.map(|row| row as u32), "");
    let world = han
        .wait_until("the profile opens", |world| {
            world.pages.keys().any(|&page| page != first)
        })
        .await;
    let page = world.pages.values().next().unwrap();
    assert_eq!(page.page_name, "Script.messageBox");
    assert!(format!("{} {}", page.title, page.prompt).contains("LEIA"));
    // The command itself was not said aloud.
    assert_eq!(world.chat, []);
    assert_no_faults(&[&han]);
}

#[tokio::test]
async fn a_moderator_mutes_and_kicks_a_visitor_home() {
    let core = start_core(&[(GALAXY, "leia")]).await;
    let mut edge = start_edge(&core).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    let (han, han_visit) = visit(&mut edge, in_world_admission(GALAXY, "han")).await;
    let (greedo, _) = visit(&mut edge, admission(GALAXY, "greedo")).await;

    // Greedo is no moderator.
    edge.moderate("greedo", ModerationAction::Kick, han_visit, "")
        .await
        .unwrap();
    let EdgeEvent::Refused {
        canonical_character_id,
        error,
    } = next_event(&mut edge).await
    else {
        panic!("expected a refusal");
    };
    assert_eq!(canonical_character_id, "greedo");
    assert_eq!(error.code, i32::from(ErrorCode::NotAuthorized));

    edge.moderate("leia", ModerationAction::Mute, han_visit, "")
        .await
        .unwrap();
    han.say("silenced");
    greedo.say("audible");
    let world = leia
        .wait_until("Greedo speaks", |world| !world.chat.is_empty())
        .await;
    assert_eq!(world.chat.len(), 1);
    assert_eq!(world.chat[0].text, "audible");

    edge.moderate("leia", ModerationAction::Kick, han_visit, "shot first")
        .await
        .unwrap();
    let action = returned(&mut edge).await;
    assert_eq!(action.canonical_character_id, "han");
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    assert_eq!(
        action.reason,
        ExitReason::VisitorKicked {
            reason: "shot first".into(),
            banned_from_space: false,
        }
    );
    home_at(&han, "han", checkpoint(), 0).await;
    han.wait_until("Han is told why", |world| {
        world
            .system_messages
            .iter()
            .any(|m| m.contains("shot first"))
    })
    .await;
    for witness in [&leia, &greedo] {
        witness
            .wait_until("Han disappears", |world| world.other("HAN").is_none())
            .await;
    }
    assert_no_faults(&[&leia, &han, &greedo]);
}

#[tokio::test]
async fn in_world_entry_is_guarded_and_parks_the_character() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    for (in_combat, in_trade) in [(true, false), (false, true)] {
        let mut admission = in_world_admission(GALAXY, "han");
        let guard = admission.in_world.as_mut().unwrap();
        (guard.in_combat, guard.in_trade) = (in_combat, in_trade);
        let refused = edge.authorize_entry(token("han"), admission).await;
        assert!(matches!(refused, Err(EdgeError::Link(LinkError::Entry(_)))));
        assert_eq!(
            edge.state("han").await.unwrap(),
            CharacterLifecycleState::AtOrigin
        );
    }

    let plan = edge
        .authorize_entry(token("han"), in_world_admission(GALAXY, "han"))
        .await
        .unwrap();
    assert!(plan.despawn_home_body);
    assert_eq!(plan.saved_checkpoint, Some(checkpoint()));
    let again = edge
        .authorize_entry(token("other"), in_world_admission(GALAXY, "han"))
        .await;
    assert!(again.is_err(), "a character cannot enter twice");

    let han = RestorationTestClient::enter(login(&edge, "han")).await;
    let CharacterLifecycleState::Parked {
        visit_id: Some(_),
        checkpoint: saved,
        ..
    } = edge.state("han").await.unwrap()
    else {
        panic!("Han should be parked");
    };
    assert_eq!(saved, checkpoint());
    next_event(&mut edge).await;

    han.say("/leave");
    let action = returned(&mut edge).await;
    assert_eq!(action.reason, ExitReason::LeaveSpace);
    assert_eq!(action.mode, EntryMode::InWorldAddon);
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    home_at(&han, "han", checkpoint(), 0).await;
}

#[tokio::test]
async fn a_shared_core_crash_sends_everyone_home_and_leaks_nothing() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, in_world_admission(GALAXY, "han")).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    // One more is on the way in.
    edge.authorize_entry(token("chewie"), in_world_admission(GALAXY, "chewie"))
        .await
        .unwrap();

    drop(core);
    let mut home = Vec::new();
    for _ in 0..3 {
        let action = returned(&mut edge).await;
        assert_eq!(action.reason, ExitReason::CoreDisconnected);
        let expected = (action.canonical_character_id != "leia").then(checkpoint);
        assert_eq!(action.restore_checkpoint, expected);
        home.push(action.canonical_character_id);
    }
    home.sort();
    assert_eq!(home, ["chewie", "han", "leia"]);

    home_at(&han, "han", checkpoint(), 0).await;
    let world = leia
        .wait_until("Leia is back at character select", |world| {
            world.disconnected
        })
        .await;
    assert_eq!(world.errors.len(), 1);

    let stats = edge.stats().await.unwrap();
    assert_eq!(
        (stats.active_entries, stats.visitors, stats.visitor_ids),
        (0, 0, 0)
    );
    let refused = edge
        .authorize_entry(token("han"), in_world_admission(GALAXY, "han"))
        .await;
    assert!(matches!(
        refused,
        Err(EdgeError::Link(LinkError::Unavailable(_)))
    ));
    assert_eq!(
        edge.state("han").await.unwrap(),
        CharacterLifecycleState::AtOrigin
    );
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn the_next_visitor_enters_a_shared_core_that_has_restarted() {
    let script = ScriptedCore::default();
    let core = script.start().await;
    let address = core.local_addr();
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, in_world_admission(GALAXY, "han")).await;
    core.shutdown().await;
    let restart = async {
        loop {
            let config = GatewayConfig::new(script.clone());
            match GatewayServer::bind(address, config).await {
                Ok(core) => return core,
                Err(_) => tokio::time::sleep(Duration::from_millis(5)).await,
            }
        }
    };
    let _core = within("the restart", restart).await;
    let action = returned(&mut edge).await;
    assert_eq!(action.reason, ExitReason::CoreDisconnected);
    home_at(&han, "han", checkpoint(), 0).await;

    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    let stats = edge.stats().await.unwrap();
    assert_eq!(stats.active_entries, 1, "Leia alone is there: {stats:?}");
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn the_kill_switch_brings_everyone_home_until_switched_on() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, in_world_admission(GALAXY, "han")).await;
    edge.switch_off().await.unwrap();
    let action = returned(&mut edge).await;
    assert_eq!(action.reason, ExitReason::OriginKillSwitch);
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    home_at(&han, "han", checkpoint(), 0).await;

    let refused = edge
        .authorize_entry(token("leia"), admission(GALAXY, "leia"))
        .await;
    assert!(matches!(
        refused,
        Err(EdgeError::Link(LinkError::SwitchedOff))
    ));
    edge.switch_on().await.unwrap();
    visit(&mut edge, admission(GALAXY, "leia")).await;
}

#[tokio::test]
async fn a_client_that_disconnects_or_logs_out_leaves_the_space() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    for (name, log_out) in [("han", true), ("greedo", false)] {
        let (client, visit_id) = visit(&mut edge, in_world_admission(GALAXY, name)).await;
        if log_out {
            client.log_out();
        } else {
            client.disconnect();
        }
        let action = returned(&mut edge).await;
        assert_eq!(action.visit_id, Some(visit_id));
        assert_eq!(action.reason, ExitReason::LeaveSpace);
        assert_eq!(action.restore_checkpoint, Some(checkpoint()));
        leia.wait_until("the other is gone", |world| world.others().count() == 0)
            .await;
    }
    assert_no_faults(&[&leia]);
}

#[tokio::test]
async fn a_client_that_vanishes_times_out_and_goes_home() {
    let core = start_core(&[]).await;
    let mut edge = start_edge_with(&core, |config| EdgeConfig {
        idle_timeout: Duration::from_millis(300),
        ..config
    })
    .await;
    edge.authorize_entry(token("han"), in_world_admission(GALAXY, "han"))
        .await
        .unwrap();
    let han = RestorationTestClient::enter(login(&edge, "han")).await;
    next_event(&mut edge).await;
    drop(han);
    let action = returned(&mut edge).await;
    assert_eq!(action.reason, ExitReason::LeaveSpace);
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    assert_eq!(
        edge.stats().await.unwrap(),
        EdgeStats {
            visitors_created: 0,
            ..Default::default()
        }
    );
}

#[tokio::test]
async fn a_parked_character_whose_client_never_comes_is_restored() {
    let core = start_core(&[]).await;
    let mut edge = start_edge_with(&core, |config| EdgeConfig {
        login_timeout: Duration::from_millis(100),
        ..config
    })
    .await;
    edge.authorize_entry(token("han"), in_world_admission(GALAXY, "han"))
        .await
        .unwrap();
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
}

#[tokio::test]
async fn a_refused_entry_restores_the_character() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let admission = EntryAdmission {
        visit_token: forged_token(GALAXY, "han"),
        ..in_world_admission(GALAXY, "han")
    };
    edge.authorize_entry(token("han"), admission).await.unwrap();
    let han = RestorationTestClient::connect(login(&edge, "han"))
        .await
        .unwrap();
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    let world = han
        .wait_until("Han is home", |world| world.is_playable())
        .await;
    assert_eq!(world.own_oid(), home_oid("han"));
    assert_eq!(world.own_place().unwrap().position, checkpoint().pos);
}

#[tokio::test]
async fn logins_need_the_right_version_token_and_character() {
    let core = start_core(&[]).await;
    let edge = start_edge(&core).await;
    edge.authorize_entry(token("han"), admission(GALAXY, "han"))
        .await
        .unwrap();
    let good = login(&edge, "han");
    let wrong = [
        ClientLogin {
            version: Some("20100225-17:43".into()),
            ..good.clone()
        },
        ClientLogin {
            token: b"guess".to_vec(),
            ..good.clone()
        },
        ClientLogin {
            character_oid: home_oid("leia"),
            ..good.clone()
        },
    ];
    for login in wrong {
        let client = RestorationTestClient::connect(login).await.unwrap();
        let world = client
            .wait_until("the client is turned away", |world| world.disconnected)
            .await;
        assert_eq!(world.errors.len(), 1);
        assert_eq!(world.scenes_started, 0);
    }
    // None of that used up the real login.
    RestorationTestClient::enter(good).await;
}

#[tokio::test]
async fn an_unresponsive_shared_core_counts_as_lost() {
    let core = start_core_with(&[], |mut config| {
        config.heartbeat_interval = Duration::from_millis(50);
        config
    })
    .await;
    // A network that swallows traffic without closing connections.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let upstream = core.local_addr();
    let forward = tokio::spawn(async move {
        let (mut inner, _) = listener.accept().await.unwrap();
        let mut outer = tokio::net::TcpStream::connect(upstream).await.unwrap();
        let window = Duration::from_millis(600);
        let copy = tokio::io::copy_bidirectional(&mut inner, &mut outer);
        let _ = tokio::time::timeout(window, copy).await;
        std::future::pending::<()>().await;
    });

    let mut edge = start_edge_with(&core, |mut config| {
        config.shared_core.url = url;
        config
    })
    .await;
    let (_han, _) = visit(&mut edge, in_world_admission(GALAXY, "han")).await;
    let action = returned(&mut edge).await;
    assert_eq!(action.reason, ExitReason::CoreDisconnected);
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    forward.abort();
}

#[tokio::test]
async fn shutting_down_returns_every_character() {
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, in_world_admission(GALAXY, "han")).await;
    let events = edge.shutdown().await;
    assert!(matches!(
        events.as_slice(),
        [EdgeEvent::Returned(ReturnAction { restore_checkpoint: Some(place), .. })]
            if *place == checkpoint()
    ));
    han.wait_until("the connection closes", |world| world.disconnected)
        .await;
    assert_eq!(han.world().scenes_started, 2);
}

#[tokio::test]
async fn a_character_parked_indoors_returns_to_its_cell() {
    assert_ne!(indoor_checkpoint().pos, indoor_checkpoint().world_pos);
    let core = start_core(&[]).await;
    let mut edge = start_edge(&core).await;
    let mut admission = in_world_admission(GALAXY, "han");
    admission.in_world.as_mut().unwrap().checkpoint = indoor_checkpoint();
    edge.authorize_entry(token("han"), admission).await.unwrap();
    let login = login(&edge, "han").with_snapshot_cell(HOME_CELL, HOME_CELL_NUMBER);
    let han = RestorationTestClient::enter(login).await;
    started(&mut edge, "han").await;

    edge.leave("han").await.unwrap();
    let action = returned(&mut edge).await;
    assert_eq!(action.restore_checkpoint, Some(indoor_checkpoint()));
    home_at(&han, "han", indoor_checkpoint(), HOME_CELL_NUMBER).await;
    within("the client's word that it has loaded", async {
        while edge.stats().await.unwrap().homes_loaded == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(edge.stats().await.unwrap().homes_loaded, 1);
    assert_no_faults(&[&han]);
}

#[tokio::test]
async fn a_shared_core_admits_only_adapters_with_a_token_for_their_galaxy() {
    let core = start_core(&[]).await;
    for token in ["".into(), "forged".into(), adapter_token("swg-source")] {
        let mut config = edge_config(&core);
        config.shared_core.auth_token = token;
        let Err(EdgeError::Link(LinkError::Unavailable(ClientError::HandshakeRejected(error)))) =
            EdgeAdapter::start(config).await
        else {
            panic!("the adapter was admitted");
        };
        assert_eq!(error.code, i32::from(ErrorCode::InvalidAdapterToken));
    }
    start_edge(&core).await;
}

#[tokio::test]
async fn capabilities_the_adapter_does_not_implement_cannot_be_declared() {
    let core = start_core(&[]).await;
    for register in [false, true] {
        let mut config = edge_config(&core);
        config.shared_core = if register {
            config
                .shared_core
                .with_handler("sg.shared.capability.entertain.v1")
        } else {
            let declared = [SYS_SPATIAL_V1, "sg.shared.capability.entertain.v1"];
            config.shared_core.with_support(declared)
        };
        let result = EdgeAdapter::start(config).await;
        assert!(matches!(
            result,
            Err(EdgeError::Link(LinkError::Unsupported(pack)))
                if pack == "sg.shared.capability.entertain.v1"
        ));
    }
}

#[tokio::test]
async fn an_admission_must_be_about_one_character() {
    let core = start_core(&[]).await;
    let edge = start_edge(&core).await;
    let good = in_world_admission(GALAXY, "han");
    let wrong = [
        EntryAdmission {
            shell: shell(GALAXY, "leia"),
            ..good.clone()
        },
        // Shell and token agree, so the Shared Core would let Leia in.
        EntryAdmission {
            canonical_character_id: "han".into(),
            ..in_world_admission(GALAXY, "leia")
        },
        in_world_admission("swg-source", "han"),
    ];
    for admission in wrong {
        let refused = edge.authorize_entry(token("han"), admission).await;
        assert!(matches!(
            refused,
            Err(EdgeError::Link(LinkError::Admission(
                AdmissionError::ShellMismatch { .. }
            )))
        ));
        assert_eq!(
            edge.state("han").await.unwrap(),
            CharacterLifecycleState::AtOrigin
        );
    }
    edge.authorize_entry(token("han"), good).await.unwrap();
}

#[tokio::test]
async fn a_visit_token_is_the_shared_cores_to_judge() {
    // Not a format this adapter has ever heard of.
    const OPAQUE: &str = "v4.public.eyJzdWIiOiJoYW4ifQ/+=\u{2603}";
    let script = ScriptedCore::default();
    let core = script.start().await;
    let mut edge = start_edge(&core).await;
    let with_token = |visit_token: String| EntryAdmission {
        visit_token,
        ..in_world_admission(GALAXY, "han")
    };
    visit(&mut edge, with_token(OPAQUE.into())).await;
    assert_eq!(script.visit_tokens(), [OPAQUE]);

    // This Shared Core takes only its own format, for the right character and space.
    let core = start_core(&[]).await;
    for visit_token in [
        OPAQUE.into(),
        admission(GALAXY, "leia").visit_token,
        admission_to("palace", GALAXY, "han").visit_token,
    ] {
        let mut edge = start_edge(&core).await;
        edge.authorize_entry(token("han"), with_token(visit_token))
            .await
            .unwrap();
        let _han = RestorationTestClient::connect(login(&edge, "han"))
            .await
            .unwrap();
        let action = returned(&mut edge).await;
        assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
        assert_eq!(action.restore_checkpoint, Some(checkpoint()));
        edge.shutdown().await;
        // The Shared Core notices that the galaxy may connect again.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn postures_reach_only_those_in_range_and_are_caught_up_on() {
    let mut cantina = cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]);
    cantina.spatial_chat_range = 4.0;
    let core = host([cantina], |config| config).await;
    let mut edge = start_edge(&core).await;
    let mut theirs = start_edge_with(&core, |mut config| {
        config.shared_core = core_client(&core, "swg-source");
        config
    })
    .await;
    // Two visitors share this adapter. Leia walks out of range of Greedo, Han stays beside him.
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    let (greedo, _) = visit(&mut theirs, admission("swg-source", "greedo")).await;
    leia.walk(&through_the_portal(), 5.5, STEP).await;
    greedo
        .wait_until("Leia is in the cantina", |world| {
            let leia = world.other("LEIA").map(|(oid, _)| oid);
            leia.and_then(|oid| world.place_of(oid)) == Some(bar(0.0, 2.5))
        })
        .await;

    let greedos = |world: &ClientWorld| world.other("GREEDO").and_then(|(_, o)| o.posture);
    greedo.take_posture(Posture::Sitting);
    han.wait_until("Han sees Greedo sit", |world| {
        greedos(world) == Some(Posture::Sitting)
    })
    .await;
    // Greedo's next move reaches Leia, so his posture would have done so before.
    greedo.move_to(foyer(0.5, -3.0), 5.5);
    let world = leia
        .wait_until("Leia sees Greedo move", |world| {
            let greedo = world.other("GREEDO").map(|(oid, _)| oid);
            greedo.and_then(|oid| world.place_of(oid)) == Some(foyer(0.5, -3.0))
        })
        .await;
    assert_eq!(greedos(&world), Some(Posture::Standing));

    leia.walk(&[bar(0.0, 0.2), foyer(0.0, -0.2)], 5.5, STEP)
        .await;
    leia.wait_until("Leia sees Greedo sit", |world| {
        greedos(world) == Some(Posture::Sitting)
    })
    .await;
    assert_no_faults(&[&han, &leia, &greedo]);
}

#[tokio::test]
async fn a_newcomer_sees_who_moved_or_left_while_the_core_had_dropped_everyone_else_here() {
    let cantina = cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]);
    let policy = SpacePolicy::default().with_prepare_timeout(Duration::from_millis(300));
    let core = host_with_policy([cantina], policy, |config| config).await;
    let mut theirs = start_peer(&core, "swg-source").await;
    theirs.visit(admission("swg-source", "biggs")).await;
    theirs.visit(admission("swg-source", "wedge")).await;

    // Han still loads as far as the adapter knows. The Shared Core gives up on him.
    let mut edge = start_edge(&core).await;
    edge.authorize_entry(token("han"), admission(GALAXY, "han"))
        .await
        .unwrap();
    let han = RestorationTestClient::connect(login(&edge, "han").loading_slowly())
        .await
        .unwrap();
    let before = han
        .wait_until("Han sees both", |world| world.others().count() == 2)
        .await;
    started(&mut edge, "han").await;
    let wedge = before.other("WEDGE").unwrap().0;
    tokio::time::sleep(Duration::from_millis(450)).await;

    theirs.leave("biggs");
    for z in [-2.0, -1.0, -0.2, 0.5, 1.5, 2.5] {
        let place = if z < 0.0 { foyer(0.0, z) } else { bar(0.0, z) };
        theirs.act("wedge", Action::Move { place, speed: 4.0 });
        theirs.run(Duration::from_millis(180)).await;
    }
    assert_eq!(theirs.view("wedge").corrections, []);

    let (leia, _) = visit(&mut edge, admission(GALAXY, "leia")).await;
    leia.wait_until("Leia sees the cantina as it is now", |world| {
        let gone = world.other("BIGGS").is_none();
        gone && world.place_of(wedge) == Some(bar(0.0, 2.5))
    })
    .await;
    assert_no_faults(&[&han, &leia]);
}

/// Everyone's galaxy, one that only listens, and a game client behind an Edge adapter.
#[tokio::test]
async fn forty_eight_visitors_move_at_ten_hertz_without_a_drop() {
    const CROWD: usize = 48;
    const TICKS: usize = 50;
    /// Steps to the walls of the foyer.
    const FAR: usize = 20;
    let core = start_core(&[]).await;
    let connect = |galaxy| {
        let config = core_client(&core, galaxy);
        async move { SharedCoreLink::connect(config, &classic_base_catalog()).await }
    };
    let mut crowd = connect("swg-source").await.unwrap();
    let mut visits = Vec::new();
    for number in 0..CROWD {
        let character = format!("extra-{number}");
        crowd
            .begin_entry(&admission("swg-source", &character), false)
            .await
            .unwrap();
        crowd.request_entry(&character).await.unwrap();
        while visits.len() == number {
            let event = within("the entry", crowd.next_event()).await;
            if let LinkEvent::Entered(entered) = event {
                visits.push(entered.visit_id);
            }
        }
    }

    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    han.wait_until("Han sees everyone", |world| world.others().count() == CROWD)
        .await;

    let mut listener = connect("listener").await.unwrap();
    let greedo = admission("listener", "greedo");
    listener.begin_entry(&greedo, false).await.unwrap();
    listener.request_entry("greedo").await.unwrap();
    loop {
        match within("Greedo's entry", listener.next_event()).await {
            LinkEvent::Entered(_) => break,
            LinkEvent::Frame { .. } => {}
            other => panic!("Greedo does not arrive: {other:?}"),
        }
    }
    let listening = tokio::spawn(async move {
        let mut moves: BTreeMap<u64, Vec<(Instant, [f32; 3])>> = BTreeMap::new();
        let mut missing = CROWD * TICKS;
        while missing > 0 {
            match listener.next_event().await {
                LinkEvent::Frame {
                    visit_id,
                    payload: Payload::VisitorTransform(moved),
                } => {
                    let Transform { x, y, z, .. } = moved.transform.unwrap();
                    let moves = moves.entry(visit_id).or_default();
                    moves.push((Instant::now(), [x, y, z]));
                    missing -= 1;
                }
                event @ (LinkEvent::Returned(_) | LinkEvent::CoreLost(_)) => {
                    panic!("Greedo hears no more with {missing} moves missing: {event:?}")
                }
                _ => {}
            }
        }
        moves
    });

    // Everyone walks away from the arrival point and back, each in another direction.
    let place = |number: usize, tick: usize| -> [f32; 3] {
        let angle = number as f32 / CROWD as f32 * std::f32::consts::TAU;
        let distance = 0.1 * (tick % (2 * FAR)).min(2 * FAR - tick % (2 * FAR)) as f32;
        [distance * angle.cos(), 0.0, -3.0 + distance * angle.sin()]
    };
    let mut ticks = tokio::time::interval(STEP);
    for tick in 1..=TICKS {
        ticks.tick().await;
        for (number, &visit_id) in visits.iter().enumerate() {
            let [x, y, z] = place(number, tick);
            let target = Transform {
                cell_id: FOYER,
                x,
                y,
                z,
                yaw: 0.0,
            };
            let intent = MoveIntent {
                client_seq: tick as u64,
                target: Some(target),
                speed: 1.0,
            };
            crowd.send(visit_id, intent).await;
        }
        // Takes in the acknowledgements without waiting for more.
        while tokio::time::timeout(Duration::from_millis(1), crowd.next_event())
            .await
            .is_ok()
        {}
    }

    let moves = within("every move", listening).await.unwrap();
    let mut gaps = Vec::new();
    for (number, visit_id) in visits.iter().enumerate() {
        let moves = &moves[visit_id];
        let places: Vec<_> = moves.iter().map(|(_, place)| *place).collect();
        let expected: Vec<_> = (1..=TICKS).map(|tick| place(number, tick)).collect();
        assert_eq!(places, expected, "in order and complete");
        gaps.extend(moves.windows(2).map(|pair| pair[1].0 - pair[0].0));
    }
    gaps.sort_unstable();
    let [median, p95, longest] =
        [gaps.len() / 2, gaps.len() * 95 / 100, gaps.len() - 1].map(|rank| gaps[rank]);
    let steady = STEP * 8 / 10..=STEP * 12 / 10;
    assert!(steady.contains(&median), "median interval {median:?}");
    assert!(p95 < STEP * 2, "95th percentile of the interval {p95:?}");
    assert!(longest < STEP * 4, "someone stood still for {longest:?}");

    let world = han
        .wait_until("Han sees everyone where they stopped", |world| {
            (0..CROWD).all(|number| {
                let name = format!("EXTRA-{number}");
                let [x, _, z] = place(number, TICKS);
                let shown = world.other(&name).and_then(|(oid, _)| world.place_of(oid));
                shown.is_some_and(|shown| shown.distance(&foyer(x, z)) < 0.01)
            })
        })
        .await;
    assert!(!world.disconnected);
    assert_no_faults(&[&han]);
}

#[tokio::test]
async fn a_space_without_content_to_show_anyone_with_sends_visitors_home() {
    let bare = cantina_space(CANTINA, &[], &[], &[]);
    let core = host([bare], |config| config).await;
    let mut edge = start_edge(&core).await;
    edge.authorize_entry(token("han"), in_world_admission(GALAXY, "han"))
        .await
        .unwrap();
    let _han = RestorationTestClient::connect(login(&edge, "han"))
        .await
        .unwrap();
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    assert_eq!(edge.stats().await.unwrap().visitors, 0);
}

#[tokio::test]
async fn each_space_shows_only_the_packs_it_admits() {
    const PALACE: &str = "palace";
    const NEIGHBOR: &str = "swg-source";
    const PACKS: [&str; 2] = [ASSETS_CLASSIC_BASE_V1, CUSTOM_PACK];
    let spaces = [
        cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]),
        cantina_space(PALACE, &[], &[], &PACKS),
    ];
    let core = host(spaces, |config| config).await;

    // Both galaxies' clients do have the robe, and nothing tells their adapters that the cantina
    // does not admit it except the Shared Core.
    let mut catalog = classic_base_catalog();
    catalog.register(CUSTOM_PACK, CUSTOM_ROBE, TemplateKind::Wearable);
    let packs = catalog.pack_ids();
    let presenter = Presenter::new(catalog, packs, SPECIES_HUMAN_MALE).unwrap();
    let config = |galaxy| {
        let mut config = edge_config(&core);
        config.shared_core = core_client(&core, galaxy).with_asset_packs(PACKS);
        config.presenter = presenter.clone();
        config.spaces.insert(PALACE.into());
        config
    };
    let mut edge = EdgeAdapter::start(config(GALAXY)).await.unwrap();
    let mut theirs = EdgeAdapter::start(config(NEIGHBOR)).await.unwrap();

    let mut robe = item(WEARABLE_SHIRT, 5);
    robe.template_crc = sg_adapter_common::soe_udp::swg_crc32_normalized(CUSTOM_ROBE);
    let (shirt, boots) = (item(WEARABLE_SHIRT, 0), item(WEARABLE_BOOTS, 12));
    for (space, observer, other, expected) in [
        (CANTINA, "han", "leia", vec![shirt.clone(), boots.clone()]),
        (PALACE, "jabba", "bib", vec![shirt, robe, boots]),
    ] {
        let mut clients = Vec::new();
        for (edge, galaxy, character) in [
            (&mut edge, GALAXY, observer),
            (&mut theirs, NEIGHBOR, other),
        ] {
            let admission = admission_to(space, galaxy, character);
            edge.authorize_entry(token(character), admission)
                .await
                .unwrap();
            let login = login(edge, character).with_template(CUSTOM_ROBE);
            clients.push(RestorationTestClient::enter(login).await);
            started(edge, character).await;
        }
        let name = other.to_uppercase();
        let world = clients[0]
            .wait_until("the other appears", |world| world.other(&name).is_some())
            .await;
        let (oid, _) = world.other(&name).unwrap();
        assert_eq!(world.outfit_of(oid), expected, "{other} seen in {space}");
        assert_eq!(
            world.outfit_of(world.own_oid()),
            expected,
            "{observer} in {space}"
        );
        assert_no_faults(&[&clients[0], &clients[1]]);
    }

    let nowhere = admission_to("nowhere", GALAXY, "lando");
    let refused = edge.authorize_entry(token("lando"), nowhere).await;
    assert!(matches!(refused, Err(EdgeError::UnknownSpace(space)) if space == "nowhere"));
}

/// A visitor of a Shared Core that answers moves as `script` says.
async fn scripted_visit(
    script: &ScriptedCore,
) -> (GatewayServer, EdgeAdapter, RestorationTestClient) {
    let core = script.start().await;
    let mut edge = start_edge(&core).await;
    let (han, _) = visit(&mut edge, admission(GALAXY, "han")).await;
    (core, edge, han)
}

#[tokio::test]
async fn a_stale_correction_does_not_undo_a_newer_accepted_move() {
    let script = ScriptedCore::default();
    // The first of two moves is rejected, but the answer comes after both were sent.
    script.after(2, &[1], scripted::ARRIVAL);
    let (_core, edge, han) = scripted_visit(&script).await;
    han.move_to(foyer(9.0, -3.0), 5.5);
    han.move_to(foyer(0.5, -3.0), 5.5);
    script.wait_for_moves(2).await;
    within("the correction", async {
        while edge.stats().await.unwrap().rejected_moves.blocked == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await;

    // The second move stands, and movement goes on from it.
    han.move_to(foyer(1.0, -3.0), 5.5);
    script.wait_for_moves(3).await;
    han.move_to(foyer(1.5, -3.0), 5.5);
    script.wait_for_moves(4).await;
    assert_eq!(script.targets(), [9.0, 0.5, 1.0, 1.5]);
    let world = han.world().clone();
    assert_eq!(world.corrections, []);
    assert_eq!(world.own_place(), Some(foyer(1.5, -3.0)));
}

#[tokio::test]
async fn when_every_move_is_rejected_the_last_correction_applies_once() {
    let script = ScriptedCore::default();
    script.after(3, &[1, 2, 3], scripted::ARRIVAL);
    let (_core, _edge, han) = scripted_visit(&script).await;
    for x in [7.0, 8.0, 9.0] {
        han.move_to(foyer(x, -3.0), 5.5);
    }
    let world = han
        .wait_until("the client is moved back", |world| {
            !world.corrections.is_empty()
        })
        .await;
    assert_eq!(world.own_place(), Some(foyer(0.0, -3.0)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    han.move_to(foyer(0.5, -3.0), 5.5);
    script.wait_for_moves(4).await;
    assert_eq!(script.targets(), [7.0, 8.0, 9.0, 0.5]);
    assert_eq!(han.world().corrections.len(), 1);
}

#[tokio::test]
async fn loading_client_sending_keepalives_times_out_at_local_prepare_deadline() {
    // Shared Core has the default 30 s prepare_timeout and capacity for 1 visitor; EdgeAdapter
    // enforces a short local prepare_timeout (150 ms) while idle_timeout stays long (30 s).
    let mut cantina = cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]);
    cantina.max_visitors = 1;
    let core = host([cantina], |config| config).await;
    let mut edge = start_edge_with(&core, |config| EdgeConfig {
        prepare_timeout: Duration::from_millis(150),
        idle_timeout: Duration::from_secs(30),
        ..config
    })
    .await;

    // In-world visitor stays connected and responsive (never drops UDP), but never sends CmdSceneReady.
    let (han, _) = start_loading(&mut edge, in_world_admission(GALAXY, "han")).await;
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));

    // Edge sent LeaveSpace to Shared Core (freeing capacity) and cleared all visit tracking.
    let stats = edge.stats().await.unwrap();
    assert_eq!(
        (stats.active_entries, stats.visitors, stats.visitor_ids),
        (0, 0, 0)
    );
    assert_eq!(
        edge.state("han").await.unwrap(),
        CharacterLifecycleState::AtOrigin
    );

    // Client receives its home scene cleanly.
    let at_home = |world: &ClientWorld| world.scenes_started == 2 && world.has_own_character();
    han.wait_until("the home scene arrives", at_home).await;
    han.finish_loading();
    home_at(&han, "han", checkpoint(), 0).await;

    // CharacterSelect visitor exceeding prepare_timeout is refused and disconnected cleanly.
    let (leia, _) = start_loading(&mut edge, admission(GALAXY, "leia")).await;
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, None);
    leia.wait_until("Leia disconnects", |world| world.disconnected)
        .await;

    // Because Edge sent LeaveSpace, Core capacity (max_visitors = 1) is free for a new visitor.
    let (_chewie, _) = visit(&mut edge, admission(GALAXY, "chewie")).await;
    assert_no_faults(&[&han, &leia]);
}

#[tokio::test]
async fn rejected_visit_ready_sends_leave_space_clears_client_tracking_and_returns_home() {
    use sg_adapter_restoration::link::{LinkEvent, SharedCoreLink};

    // (a) Legacy/mixed Core: accepts EnterSpace (ignoring defer_ready) and rejects VisitReady
    // with UnexpectedPayload.
    let legacy = ScriptedCore::default();
    legacy.reject_visit_ready();
    let core = legacy.start().await;

    // Verify directly on SharedCoreLink that LeaveSpace is sent and SgAdapterClient visit tracking
    // is cleared on rejected VisitReady.
    let mut link =
        SharedCoreLink::connect(core_client(&core, "link-check"), &classic_base_catalog())
            .await
            .unwrap();
    link.begin_entry(&in_world_admission("link-check", "han"), true)
        .await
        .unwrap();
    link.request_entry("han").await.unwrap();
    let LinkEvent::Entered(entered) = within("entered", link.next_event()).await else {
        panic!("expected Entered");
    };
    assert_eq!(link.active_client_visits().len(), 1);
    link.visit_ready(entered.visit_id, Vec::new())
        .await
        .unwrap();
    let LinkEvent::Returned(action) = within("returned", link.next_event()).await else {
        panic!("expected Returned");
    };
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    assert!(
        link.active_client_visits().is_empty(),
        "SgAdapterClient must not leak active_visits after rejected VisitReady"
    );
    // next_event() returns Returned immediately without awaiting LeaveSpace backpressure;
    // the caller flushes queued LeaveSpace frames after delivering the return action.
    link.flush_leaving().await;
    legacy.wait_for_leaves(1).await;
    assert_eq!(legacy.leaves(), [entered.visit_id]);

    // Verify end-to-end through EdgeAdapter against the same legacy Core.
    let mut edge = start_edge(&core).await;
    let (han, han_visit) = start_loading(&mut edge, in_world_admission(GALAXY, "han")).await;
    han.finish_loading();
    let action = returned(&mut edge).await;
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    legacy.wait_for_leaves(2).await;
    assert_eq!(legacy.leaves()[1], han_visit);
    let stats = edge.stats().await.unwrap();
    assert_eq!(
        (stats.active_entries, stats.visitors, stats.visitor_ids),
        (0, 0, 0)
    );
    let at_home = |world: &ClientWorld| world.scenes_started == 2 && world.has_own_character();
    han.wait_until("the home scene arrives", at_home).await;
    han.finish_loading();
    home_at(&han, "han", checkpoint(), 0).await;

    // Re-authorizing the same character immediately after return is never clobbered by a stale return.
    edge.authorize_entry(token("han"), in_world_admission(GALAXY, "han"))
        .await
        .unwrap();
    assert_eq!(edge.stats().await.unwrap().active_entries, 1);

    // (b) Current Core with expired preparation (UnknownVisit on VisitReady): LeaveSpace is sent
    // best-effort, SgAdapterClient active_visits is cleared, and no spurious ErrorResponse leaks.
    let policy = SpacePolicy::default().with_prepare_timeout(Duration::from_millis(50));
    let cantina = cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]);
    let expiring_core = host_with_policy([cantina], policy, |config| config).await;
    let mut link = SharedCoreLink::connect(
        core_client(&expiring_core, "expiry-check"),
        &classic_base_catalog(),
    )
    .await
    .unwrap();
    link.begin_entry(&in_world_admission("expiry-check", "leia"), true)
        .await
        .unwrap();
    link.request_entry("leia").await.unwrap();
    let LinkEvent::Entered(entered) = within("entered", link.next_event()).await else {
        panic!("expected Entered");
    };
    assert_eq!(link.active_client_visits().len(), 1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    link.visit_ready(entered.visit_id, Vec::new())
        .await
        .unwrap();
    let LinkEvent::Returned(action) = within("returned", link.next_event()).await else {
        panic!("expected Returned");
    };
    assert!(matches!(action.reason, ExitReason::EntryRejected { .. }));
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    assert!(
        link.active_client_visits().is_empty(),
        "SgAdapterClient must clear visit tracking after expired-preparation VisitReady rejection"
    );
    // Flush the queued LeaveSpace first so the fence strictly follows its UnknownVisit reply.
    link.flush_leaving().await;
    let fence = link.fence().await;
    let event = within("fence", link.next_event()).await;
    assert_eq!(event, LinkEvent::FenceReturned(fence));
    assert_no_faults(&[&han]);
}

#[tokio::test]
async fn only_a_client_with_the_mod_is_sent_what_another_galaxys_characters_wear() {
    const NEIGHBOR: &str = "resto";
    let mounted = format!("shared/{NEIGHBOR}/{CUSTOM_ROBE}");
    let manifest = AssetManifest {
        schema_version: sg_assets::MANIFEST_SCHEMA_VERSION,
        asset_pack_id: CUSTOM_PACK.into(),
        origin_galaxy_id: NEIGHBOR.into(),
        namespace_prefix: format!("shared/{NEIGHBOR}/"),
        issued_at_unix: 1_766_500_000,
        expires_at_unix: None,
        bundles: Vec::new(),
        files: Vec::new(),
        templates: vec![sg_assets::ManifestTemplate {
            canonical_path: CUSTOM_ROBE.into(),
            mounted_crc: sg_assets::swg_crc32_normalized(&mounted),
            root_file: mounted.clone(),
            mounted_path: mounted.clone(),
            kind: sg_assets::ManifestTemplateKind::Wearable,
        }],
        key_id: None,
    };
    let published = sg_proto::StreamManifestDescriptor {
        pack_id: CUSTOM_PACK.into(),
        manifest_url: "https://resto.example/robes/manifest.json".into(),
        signature: format!("ed25519:{}", "A".repeat(86)),
        ..Default::default()
    };
    let core = start_core(&[]).await;
    let mut edge = start_edge_with(&core, |config| EdgeConfig {
        mods: vec![sg_assets::SignedAssetManifest {
            manifest: manifest.clone(),
            signature: published.signature.clone(),
        }],
        ..config
    })
    .await;
    let publisher = core_client(&core, NEIGHBOR).with_published_packs([published.clone()]);
    let bind_addr = "127.0.0.1:0".parse().unwrap();
    let theirs = EdgeConfig::classic(bind_addr, publisher, CANTINA);
    let mut theirs = EdgeAdapter::start(theirs).await.unwrap();

    // Han installed the mod, and Leia another one.
    let classic = sg_adapter_restoration::link::full_client_support(
        &core_client(&core, GALAXY),
        &classic_base_catalog(),
    );
    let mut modded = classic.clone();
    modded.asset_packs.push(sg_proto::AssetPackClaim {
        pack_id: CUSTOM_PACK.into(),
        catalog_hash: manifest.files_hash(),
    });
    // Hers is from another publisher, or an older version. The templates are the same.
    let mut similar = classic;
    similar.asset_packs.push(sg_proto::AssetPackClaim {
        pack_id: CUSTOM_PACK.into(),
        catalog_hash: manifest.catalog_hash().unwrap(),
    });
    let mut clients = Vec::new();
    for (character, client) in [("han", modded), ("leia", similar)] {
        let admission = EntryAdmission {
            client: Some(client),
            ..admission(GALAXY, character)
        };
        edge.authorize_entry(token(character), admission)
            .await
            .unwrap();
        let mut login = login(&edge, character);
        if character == "han" {
            login = login.with_template(&mounted);
        }
        clients.push(RestorationTestClient::enter(login).await);
        started(&mut edge, character).await;
    }

    // Someone from the other galaxy arrives while both are there.
    let (_bib, _) = visit(&mut theirs, admission(NEIGHBOR, "bib")).await;
    let mut robe = item(WEARABLE_SHIRT, 5);
    robe.template_crc = sg_assets::swg_crc32_normalized(&mounted);
    let (shirt, boots) = (item(WEARABLE_SHIRT, 0), item(WEARABLE_BOOTS, 12));
    let expected = [vec![shirt.clone(), robe, boots.clone()], vec![shirt, boots]];
    for (client, expected) in clients.iter().zip(expected) {
        let world = client
            .wait_until("the other appears", |world| world.other("BIB").is_some())
            .await;
        let (oid, seen) = world.other("BIB").unwrap();
        assert!(!seen.outfit_abandoned);
        assert_eq!(world.outfit_of(oid), expected);
    }
    assert_no_faults(&[&clients[0], &clients[1]]);
}

/// A pack with the robe, whose catalog hash is the same for every publisher and texture.
fn signed_by(publisher: &str, texture: &[u8]) -> sg_assets::SignedAssetManifest {
    let base_url = "https://files.example/blobs";
    let config = sg_assets::BundleBuildConfig::new(CUSTOM_PACK, publisher, base_url, 1_766_500_000);
    let mut builder = sg_assets::BundleBuilder::new(config).unwrap();
    let wearable = sg_assets::ManifestTemplateKind::Wearable;
    let template = b"FORM\0\0\0\x04SHOT".to_vec();
    builder
        .add_template(CUSTOM_ROBE, wearable, template)
        .unwrap()
        .add_file("texture/robe.dds", texture.to_vec())
        .unwrap();
    let signer = sg_assets::ManifestSigner::from_seed([7; 32]);
    builder.build(&signer).unwrap().signed_manifest
}

/// The admission of a player whose client has the pack of `signed`, by the claims that `mod verify`
/// prints.
fn with_files(
    core: &GatewayServer,
    galaxy: &str,
    character: &str,
    signed: &sg_assets::SignedAssetManifest,
) -> EntryAdmission {
    let mut client = sg_adapter_restoration::link::full_client_support(
        &core_client(core, galaxy),
        &classic_base_catalog(),
    );
    let hashes = [
        signed.manifest.catalog_hash().unwrap(),
        signed.manifest.files_hash(),
    ];
    let claims = hashes.map(|catalog_hash| sg_proto::AssetPackClaim {
        pack_id: CUSTOM_PACK.into(),
        catalog_hash,
    });
    client.asset_packs.extend(claims);
    EntryAdmission {
        client: Some(client),
        ..admission(galaxy, character)
    }
}

/// The cantina, which requires the pack of `signed` in the version with `pinned`, if that is given.
fn cantina_with(signed: &sg_assets::SignedAssetManifest, pinned: &str) -> sg_space::SpaceConfig {
    let url = "https://files.example/robes/manifest.json";
    let announced = sg_modules::SignedManifestRef::new(url, &signed.signature).unwrap();
    let robes = sg_modules::AssetPackRequirement::streamable(CUSTOM_PACK, announced)
        .with_catalog_hash(pinned);
    let classic = sg_modules::AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    sg_space::SpaceConfig {
        requirements: sg_modules::SpaceRequirements::new([SYS_SPATIAL_V1], [classic, robes]),
        ..cantina_space(CANTINA, &[], &[], &[])
    }
}

/// The space sends home a player whose client has the wrong files.
async fn is_refused(edge: &mut EdgeAdapter, admission: EntryAdmission) {
    let character = admission.canonical_character_id.clone();
    edge.authorize_entry(token(&character), admission)
        .await
        .unwrap();
    let client = RestorationTestClient::connect(login(edge, &character)).await;
    let _client = client.unwrap();
    let reason = returned(edge).await.reason;
    assert!(
        matches!(&reason, ExitReason::EntryRejected { reason } if reason.contains(CUSTOM_PACK)),
        "{character}: {reason:?}"
    );
}

/// The catalog hash that the space pins is the same for all of these packs.
#[tokio::test]
async fn a_client_enters_only_with_the_required_mod_that_the_space_announces() {
    const PUBLISHER: &str = "lowlight";
    const NEIGHBOR: &str = "resto";
    let current = signed_by(PUBLISHER, b"current");
    let older = signed_by(PUBLISHER, b"older");
    let rival = signed_by("masquerade", b"current");
    let catalog_hash = current.manifest.catalog_hash().unwrap();

    for other in [&older, &rival] {
        assert_eq!(other.manifest.catalog_hash().unwrap(), catalog_hash);
    }
    let space = cantina_with(&current, &catalog_hash);
    let core = host([space], |config| config).await;

    let all = vec![older.clone(), rival.clone(), current.clone()];
    let mut edge = start_edge_with(&core, |config| EdgeConfig {
        mods: all,
        ..config
    })
    .await;
    for (character, other) in [("leia", &older), ("lando", &rival)] {
        is_refused(&mut edge, with_files(&core, GALAXY, character, other)).await;
    }
    let (_han, _) = visit(&mut edge, with_files(&core, GALAXY, "han", &current)).await;

    // An adapter that only knows the older version cannot let anyone in.
    let mut outdated = start_edge_with(&core, |config| EdgeConfig {
        shared_core: core_client(&core, NEIGHBOR),
        mods: vec![older.clone()],
        ..config
    })
    .await;
    for (character, signed) in [("luke", &older), ("wedge", &current)] {
        let admission = with_files(&core, NEIGHBOR, character, signed);
        is_refused(&mut outdated, admission).await;
    }
}

/// An edge of `galaxy`, whose own clients have the pack of `installed`, that knows `manifests`.
async fn start_edge_with_own(
    core: &GatewayServer,
    galaxy: &str,
    installed: &sg_assets::SignedAssetManifest,
    manifests: Vec<sg_assets::SignedAssetManifest>,
) -> EdgeAdapter {
    let shared_core = core_client(core, galaxy);
    start_edge_with(core, |config| EdgeConfig {
        shared_core: shared_core.with_asset_packs([ASSETS_CLASSIC_BASE_V1, CUSTOM_PACK]),
        presenter: config
            .presenter
            .with_installed(&installed.manifest)
            .unwrap(),
        mods: manifests,
        ..config
    })
    .await
}

/// A space that pins no hash still announces who signed which version of the galaxy's own pack.
#[tokio::test]
async fn an_unpinned_space_does_not_take_older_files_of_a_galaxys_own_pack() {
    let current = signed_by("lowlight", b"current");
    let older = signed_by("lowlight", b"older");
    let core = host([cantina_with(&current, "")], |config| config).await;
    let known = vec![older.clone(), current.clone()];
    let mut edge = start_edge_with_own(&core, GALAXY, &current, known).await;
    is_refused(&mut edge, with_files(&core, GALAXY, "leia", &older)).await;
    let (_han, _) = visit(&mut edge, with_files(&core, GALAXY, "han", &current)).await;

    // An adapter without the announced manifest cannot tell whose files are right.
    let unknown = vec![older.clone()];
    let mut edge = start_edge_with_own(&core, "resto", &current, unknown).await;
    for (character, signed) in [("luke", &older), ("wedge", &current)] {
        is_refused(&mut edge, with_files(&core, "resto", character, signed)).await;
    }
    // Nothing is known about the files of a client that nobody describes.
    let (_biggs, _) = visit(&mut edge, admission("resto", "biggs")).await;
}

/// An admission that leaves out the client is for one with the files that the galaxy installed, by
/// either hash that a space can pin.
#[tokio::test]
async fn a_player_whose_client_nobody_describes_has_the_files_that_the_galaxy_installed() {
    const NEIGHBOR: &str = "resto";
    let current = signed_by("lowlight", b"current");
    let older = signed_by("lowlight", b"older");
    let catalog_hash = current.manifest.catalog_hash().unwrap();
    assert_eq!(older.manifest.catalog_hash().unwrap(), catalog_hash);
    let files_hash = current.manifest.files_hash();
    for pinned in ["", &catalog_hash, &files_hash] {
        let core = host([cantina_with(&current, pinned)], |config| config).await;
        let known = vec![older.clone(), current.clone()];
        let mut updated = start_edge_with_own(&core, GALAXY, &current, known.clone()).await;
        let (_han, _) = visit(&mut updated, admission(GALAXY, "han")).await;

        // This galaxy knows the new version before its clients have it.
        let mut outdated = start_edge_with_own(&core, NEIGHBOR, &older, known).await;
        is_refused(&mut outdated, admission(NEIGHBOR, "luke")).await;
    }
}

/// The adapter tells the Shared Core which files such a client has, and has to go by the same
/// itself: it does not know the announced version, whose templates are those of its own.
#[tokio::test]
async fn a_player_whose_client_nobody_describes_is_treated_like_one_with_the_installed_files() {
    let current = signed_by("lowlight", b"current");
    let older = signed_by("lowlight", b"older");
    let catalog_hash = current.manifest.catalog_hash().unwrap();
    assert_eq!(older.manifest.catalog_hash().unwrap(), catalog_hash);
    for pinned in ["", &catalog_hash] {
        let core = host([cantina_with(&current, pinned)], |config| config).await;
        let mut edge = start_edge_with_own(&core, GALAXY, &older, vec![older.clone()]).await;
        is_refused(&mut edge, with_files(&core, GALAXY, "leia", &older)).await;
        is_refused(&mut edge, admission(GALAXY, "han")).await;
    }
}
