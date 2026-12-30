//! ADR-0009 at the edge of the Origin Galaxy: whatever players try during a visit, nothing but the
//! visit itself reaches the Shared Core or other players, and every character goes home exactly as
//! it was saved when it left.

#[rustfmt::skip]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use sg_adapter_common::entry::{CharacterLifecycleState, ExitReason, ReturnAction};
use sg_adapter_common::soe_udp::{swg_crc32_str, GameMessage};
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeEvent};
use sg_adapter_restoration::test_adapter::TestAdapter;
use sg_adapter_restoration::test_client::{ClientLogin, RestorationTestClient};
use sg_adapter_restoration::wire::{
    CommandQueueEnqueue, ControllerData, GameWire, ObjControllerMessage,
};
use sg_gateway::{
    AdapterConnection, Frame, GatewayConfig, GatewayHandler, GatewayServer, SpaceGatewayHandler,
};
use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_proto::{
    AdapterHello, ErrorResponse, EventKind, EventKinds, InvalidNotification, Payload,
    SpaceNotification,
};
use sg_space::{SpaceManager, VisitTokenVerifier};
use support::peer::{run_until, start_with, FRAME};
use support::*;
use tokio::sync::broadcast::error::RecvError;

// The Shared Core

/// A Shared Core that writes down what Origin Adapters send it. A visitor who says "tell <what>"
/// causes a notification.
struct Recorder {
    space: SpaceGatewayHandler,
    heard: Heard,
}

#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<(u64, Payload)>>>);

impl Heard {
    fn take(&self) -> Vec<(u64, Payload)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl GatewayHandler for Recorder {
    fn authenticate(&self, hello: &AdapterHello) -> Result<(), ErrorResponse> {
        self.space.authenticate(hello)
    }

    fn adapter_connected(&self, adapter: &AdapterConnection) -> Result<(), ErrorResponse> {
        self.space.adapter_connected(adapter)
    }

    fn frame_received(
        &self,
        adapter: &AdapterConnection,
        frame: Frame,
    ) -> Result<(), ErrorResponse> {
        let visit_id = frame.visit_id;
        self.heard
            .0
            .lock()
            .unwrap()
            .push((visit_id, frame.payload.clone()));
        if let Payload::SpatialChat(chat) = &frame.payload {
            if let Some(what) = chat.text.strip_prefix("tell ") {
                adapter.send(visit_id, about_han(what));
                return Ok(());
            }
        }
        self.space.frame_received(adapter, frame)
    }

    fn adapter_disconnected(&self, adapter: &AdapterConnection) {
        self.space.adapter_disconnected(adapter);
    }

    fn tick(&self) {
        self.space.tick();
    }
}

/// What the galaxy agreed to hear of.
fn event_kinds() -> EventKinds {
    let mut kinds = EventKinds::default();
    let finished = EventKind::new("round.finished").number("place", 1000);
    kinds.declare(SYS_SPATIAL_V1, [finished]).unwrap();
    kinds
}

/// A notification about Han with something wrong about it, or with the place that `what` says.
fn about_han(what: &str) -> SpaceNotification {
    let mut notification = SpaceNotification {
        space_id: CANTINA.into(),
        canonical_character_id: "han".into(),
        module_id: SYS_SPATIAL_V1.into(),
        name: "round.finished".into(),
        occurred_at_unix: 1_800_000_000,
        facts: [("place".into(), "1".into())].into(),
    };
    match what {
        "someone else" => notification.canonical_character_id = "chewie".into(),
        "elsewhere" => notification.space_id = "attic".into(),
        "too much" => {
            let facts = (0..100).map(|n| (format!("fact-{n}"), "1".into()));
            notification.facts = facts.collect();
        }
        "a gift" => {
            notification.name = "grant.credits".into();
            notification.facts = [("credits".into(), "5000".into())].into();
        }
        "a gift in disguise" => {
            notification.facts.insert("credits".into(), "5000".into());
        }
        place if place.parse::<u64>().is_ok() => {
            notification.facts.insert("place".into(), place.into());
        }
        name => notification.name = name.into(),
    }
    notification
}

async fn core() -> (GatewayServer, Heard) {
    let heard = Heard::default();
    let config = GatewayConfig::new(recorder(&heard));
    let core = GatewayServer::bind("127.0.0.1:0", config).await.unwrap();
    (core, heard)
}

fn recorder(heard: &Heard) -> Recorder {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager
        .host(cantina_space(CANTINA, &[], &[], &[ASSETS_CLASSIC_BASE_V1]))
        .unwrap();
    Recorder {
        space: SpaceGatewayHandler::unauthenticated_for_tests(manager),
        heard: heard.clone(),
    }
}

// The visits

/// How far visitors got before their visits ended.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    /// The Shared Core was asked, and nobody waited for its answer.
    Asked,
    /// Their clients still load.
    Arrived,
    Visiting,
}

#[tokio::test]
async fn whenever_and_however_a_visit_ends_everyone_is_returned_once_and_unchanged() {
    const VISITORS: [&str; 2] = ["han", "chewie"];
    let home = |peer: &TestAdapter| {
        let mut home: Vec<ReturnAction> = peer.returned().into_iter().cloned().collect();
        home.sort_by(|a, b| b.canonical_character_id.cmp(&a.canonical_character_id));
        home
    };
    for stage in [Stage::Asked, Stage::Arrived, Stage::Visiting] {
        for reason in [ExitReason::LeaveSpace, ExitReason::CoreDisconnected] {
            let case = format!("{stage:?}, {reason:?}");
            let (core, _) = core().await;
            let mut peer = start_with(core_client(&core, GALAXY)).await;
            for character in VISITORS {
                let admission = in_world_admission(GALAXY, character);
                peer.enter(&admission).await.unwrap();
            }
            if stage != Stage::Asked {
                run_until(&mut [&mut peer], "both arrive", |[peer]| {
                    VISITORS.iter().all(|character| peer.is_there(character))
                })
                .await;
            }
            if stage == Stage::Visiting {
                for character in VISITORS {
                    assert!(peer.ready(character).await, "{case}");
                }
            }

            let mut core = Some(core);
            if reason == ExitReason::LeaveSpace {
                for character in VISITORS {
                    assert!(peer.leave(character), "{case}");
                    assert!(!peer.leave(character), "{case}: nobody leaves twice");
                }
            } else {
                core.take().unwrap().shutdown().await;
            }
            run_until(&mut [&mut peer], "both are home", |[peer]| {
                peer.returned().len() == 2 && peer.active_entries() == 0
            })
            .await;
            // The answers to what was asked before come too late to change anything.
            peer.run(FRAME * 25).await;
            drop(core);
            peer.run(FRAME * 25).await;

            let home = home(&peer);
            assert_eq!(home.len(), 2, "{case}: nobody is returned twice");
            for (action, character) in home.iter().zip(VISITORS) {
                assert_eq!(action.canonical_character_id, character, "{case}");
                assert_eq!(action.reason, reason, "{case}");
                assert_eq!(action.restore_checkpoint, Some(checkpoint()), "{case}");
            }
        }
    }
}

// The edge

/// Messages of the game client that change a character at home, by name.
const CLIENT_MESSAGES: [&str; 26] = [
    "AbortTradeMessage",
    "AcceptAuctionMessage",
    "AcceptTransactionMessage",
    "AddItemMessage",
    "BeginTradeMessage",
    "BeginVerificationMessage",
    "BidAuctionMessage",
    "CancelLiveAuctionMessage",
    "ChatPersistentMessageToServer",
    "ConGenericMessage",
    "CreateAuctionMessage",
    "CreateImmediateAuctionMessage",
    "DeleteCharacterMessage",
    "DenyTradeMessage",
    "ExpertiseRequestMessage",
    "GiveMoneyMessage",
    "ObjectMenuSelectMessage::MESSAGE_TYPE",
    "RemoveItemMessage",
    "RequestGroundObjectPlacement",
    "RetrieveAuctionItemMessage",
    "SetFurnitureRotationDegree",
    "SetJediSlotInfo",
    "SkillRespecRequest",
    "TradeCompleteMessage",
    "VerifyTradeMessage",
    "AMessageNobodyHasHeardOf",
];

/// Commands that the client queues, and that a game server would carry out.
const CLIENT_COMMANDS: [&str; 26] = [
    "addfriend",
    "attack",
    "citywarp",
    "closecontainer",
    "createvendor",
    "deathblow",
    "giveitem",
    "groupinvite",
    "loot",
    "makecraftedprototype",
    "opencontainer",
    "permissionlistmodify",
    "purchaseticket",
    "putinbank",
    "repair",
    "requestcraftingsession",
    "requestwaypointatposition",
    "revivemember",
    "surrenderskill",
    "tip",
    "transferitemarmor",
    "transferitemmisc",
    "transferitemweapon",
    "transfermoney",
    "useobject",
    "acommandnobodyhasheardof",
];

/// Commands that belong to a visit, from `docs/home-write-guards.md`.
const VISIT_COMMANDS: [&str; 6] = [
    "spatialchatinternal",
    "socialinternal",
    "stand",
    "kneel",
    "prone",
    "sitserver",
];

#[test]
fn no_notification_names_a_command_of_the_client() {
    for command in CLIENT_COMMANDS.into_iter().chain(VISIT_COMMANDS) {
        let refused = |name: &str, kind: EventKind, told: SpaceNotification| {
            let prohibited = Err(InvalidNotification::Prohibited(name.into()));
            let mut kinds = EventKinds::default();
            assert_eq!(kinds.declare(SYS_SPATIAL_V1, [kind]), prohibited);
            assert_eq!(told.check(), prohibited);
        };
        let round = || EventKind::new("round.finished");

        for event in [command.to_owned(), format!("{command}.finished")] {
            let mut told = about_han("1");
            told.name = event.clone();
            refused(&event, EventKind::new(event.as_str()), told);
        }
        let mut told = about_han("1");
        told.facts.insert(command.into(), "1".into());
        refused(command, round().number(command, 8), told);

        let mut told = about_han("1");
        told.facts.insert("ended_by".into(), command.into());
        refused(command, round().one_of("ended_by", ["time", command]), told);
    }
}

/// Controller messages, such as `CM_secureTrade` (0x115), that carry the like.
const CONTROLLER_MESSAGES: [u32; 6] = [0x106, 0x107, 0x115, 0x118, 0x146, 0xFFFF];

fn edge_config(core: &GatewayServer) -> EdgeConfig {
    let bind_addr = "127.0.0.1:0".parse().unwrap();
    let core = core_client(core, GALAXY).with_event_kinds(event_kinds());
    EdgeConfig::classic(bind_addr, core, CANTINA)
}

async fn edge_visit(edge: &mut EdgeAdapter, character: &str) -> RestorationTestClient {
    edge.authorize_entry(token(character), in_world_admission(GALAXY, character))
        .await
        .unwrap();
    let login = ClientLogin::new(edge.local_addr(), token(character), home_oid(character));
    let client = RestorationTestClient::enter(login).await;
    let event = within("the visit", edge.next_event()).await;
    assert!(matches!(event, Some(EdgeEvent::VisitStarted { .. })));
    client
}

/// Sends everything that has no place in a Shared Space, aimed at `other`. Returns how much that was.
fn try_everything(client: &RestorationTestClient, other: u64) -> u64 {
    let own = client.world().own_oid();
    let mut body = other.to_le_bytes().to_vec();
    body.extend(5000_u32.to_le_bytes());
    for name in CLIENT_MESSAGES {
        client.send(GameMessage::from_name(3, name, body.clone()));
    }
    for name in CLIENT_COMMANDS {
        let command = ControllerData::CommandQueueEnqueue(CommandQueueEnqueue {
            sequence_id: 0,
            command: swg_crc32_str(name),
            target: other,
            params: format!("{other} credits 5000").into(),
        });
        client.send(ObjControllerMessage::from_client(own, command).to_message());
    }
    for message in CONTROLLER_MESSAGES {
        let data = body.clone();
        let data = ControllerData::Other { message, data };
        client.send(ObjControllerMessage::from_client(own, data).to_message());
    }
    (CLIENT_MESSAGES.len() + CLIENT_COMMANDS.len() + CONTROLLER_MESSAGES.len()) as u64
}

async fn refused(edge: &EdgeAdapter, count: u64) {
    within("the adapter to refuse everything", async {
        while edge.stats().await.unwrap().refused_actions < count {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(edge.stats().await.unwrap().refused_actions, count);
}

async fn returned(edge: &mut EdgeAdapter) -> ReturnAction {
    match within("the return", edge.next_event()).await {
        Some(EdgeEvent::Returned(action)) => action,
        other => panic!("expected a return, got {other:?}"),
    }
}

#[tokio::test]
async fn nothing_a_game_client_does_at_the_edge_goes_further_unless_it_is_part_of_a_visit() {
    let (core, heard) = core().await;
    let mut edge = EdgeAdapter::start(edge_config(&core)).await.unwrap();
    let han = edge_visit(&mut edge, "han").await;
    let chewie = edge_visit(&mut edge, "chewie").await;
    let sees = |name: &'static str| {
        move |world: &sg_adapter_restoration::test_client::ClientWorld| world.other(name).is_some()
    };
    han.wait_until("Chewie appears", sees("CHEWIE")).await;
    chewie.wait_until("Han appears", sees("HAN")).await;
    let chewie_there = han.world().other("CHEWIE").unwrap().0;
    let han_there = chewie.world().other("HAN").unwrap().0;
    tokio::time::sleep(Duration::from_millis(100)).await;
    heard.take();
    let before = (han.world().objects.clone(), chewie.world().objects.clone());

    let tried = try_everything(&han, chewie_there) + try_everything(&chewie, han_there);
    refused(&edge, tried).await;
    assert_eq!(heard.take(), [], "the Shared Core hears of none of it");
    let after = (han.world().objects.clone(), chewie.world().objects.clone());
    assert_eq!(before, after, "neither client was shown anything of it");
    assert_eq!(han.world().faults, Vec::<String>::new());

    // Both visits go on, and end as they would have.
    han.say("worth a try");
    chewie
        .wait_until("Chewie hears Han", |world| !world.chat.is_empty())
        .await;
    for character in ["han", "chewie"] {
        edge.leave(character).await.unwrap();
        let action = returned(&mut edge).await;
        assert_eq!(action.canonical_character_id, character);
        assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    }
}

#[tokio::test]
async fn a_client_in_the_middle_of_a_trade_goes_home_once_however_it_ends() {
    for end in ["log out", "vanish", "switch off", "core gone", "shut down"] {
        let (core, _) = core().await;
        let mut edge = EdgeAdapter::start(edge_config(&core)).await.unwrap();
        let han = edge_visit(&mut edge, "han").await;
        let tried = try_everything(&han, home_oid("chewie"));
        refused(&edge, tried).await;

        let expected = match end {
            "log out" => {
                han.log_out();
                ExitReason::LeaveSpace
            }
            "vanish" => {
                han.disconnect();
                ExitReason::LeaveSpace
            }
            "switch off" => {
                edge.switch_off().await.unwrap();
                ExitReason::OriginKillSwitch
            }
            "core gone" => {
                core.shutdown().await;
                ExitReason::CoreDisconnected
            }
            _ => {
                let events = edge.shutdown().await;
                let [EdgeEvent::Returned(action)] = events.as_slice() else {
                    panic!("expected one return, got {events:?}");
                };
                assert_eq!(action.restore_checkpoint, Some(checkpoint()));
                continue;
            }
        };
        let action = returned(&mut edge).await;
        assert_eq!(action.reason, expected, "{end}");
        assert_eq!(action.restore_checkpoint, Some(checkpoint()), "{end}");
        let state = edge.state("han").await.unwrap();
        assert_eq!(state, CharacterLifecycleState::AtOrigin, "{end}");
        assert_eq!(edge.shutdown().await, [], "{end}: only one return");
    }
}

#[tokio::test]
async fn whoever_listens_at_the_edge_hears_of_what_happened_and_nobody_has_to() {
    let (core, _) = core().await;
    let mut edge = EdgeAdapter::start(edge_config(&core)).await.unwrap();
    let han = edge_visit(&mut edge, "han").await;
    han.say("tell 1");
    han.say("still here");
    han.wait_until("Han speaks", |world| world.chat.len() == 2)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut listener = edge.notifications();
    let mut slow = edge.notifications();
    for wrong in [
        "someone else",
        "elsewhere",
        "too much",
        "a gift",
        "a gift in disguise",
        "1001",
        "round.started",
        "Not A Name",
    ] {
        han.say(&format!("tell {wrong}"));
    }
    han.say("tell 2");
    let heard = within("a notification", listener.recv()).await;
    assert_eq!(heard.unwrap(), about_han("2"));

    // One who does not keep up misses the oldest, and holds up nobody.
    drop(listener);
    for number in 0..600 {
        han.say(&format!("tell {number}"));
    }
    let mut last = edge.notifications();
    within("the last notification", async {
        // It may miss some as well, and the last one is always kept.
        loop {
            match last.recv().await {
                Ok(told) if told.facts["place"] == "599" => break,
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => panic!("the adapter stopped"),
            }
        }
    })
    .await;
    let missed = slow.recv().await.unwrap_err();
    assert!(matches!(missed, RecvError::Lagged(_)));

    edge.leave("han").await.unwrap();
    let action = returned(&mut edge).await;
    assert_eq!(action.restore_checkpoint, Some(checkpoint()));
    edge.shutdown().await;
    within("the end", async { while last.recv().await.is_ok() {} }).await;
}
