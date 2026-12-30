//! Visits and movement in a hosted Shared Space, end to end: synthetic Origin Adapters talk over
//! real WebSockets to a gateway backed by `SpaceManager` and compiled collision.

mod support;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sg_collision::{classic_cantina_collision, CollisionWorld};
use sg_gateway::{
    GatewayConfig, GatewayServer, HostingError, OccupancyReader, SpaceGatewayHandler,
};
use sg_modules::{
    AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_GAMEPLAY_DISPLAY_V1,
    SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    AdapterHello, AssetPackClaim, CharacterShell, ClientSupport, DisplayFrame, EnterSpaceRequest,
    EnterSpaceResponse, ErrorCode, ErrorResponse, EventKind, LeaveReason, LeaveSpace, ModuleFrame,
    MoveAck, MoveCorrection, MoveIntent, MoveRejection, Payload, Posture, SceneEntity, SgEnvelope,
    SpaceNotification, StateShown, StreamManifestDescriptor, SuiOpen, Transform, VisitReady,
    Visitor, VisitorJoined, VisitorLeft, VisitorTransform, WearableSlot, WireFormat,
};
use sg_script::{Limits, Package, Program};
use sg_space::{
    ModuleContext, ModuleFrameOutcome, ModuleHandler, Now, SpaceConfig, SpaceManager, SpacePolicy,
    StubTokenIssuer, Subject, VisitTokenClaims, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
};
use support::{hello, rejoin, start, TestAdapter};

const CANTINA: &str = "cantina";
const FOYER_CELL: u32 = 1;
const CANTINA_CELL: u32 = 2;
const RESTO: &str = "restoration";
const SOURCE: &str = "swg-source";

/// The two participants' wire formats, so that every fan-out crosses formats in both directions.
const MIXED_FORMATS: [(WireFormat, WireFormat); 2] = [
    (WireFormat::Protobuf, WireFormat::Json),
    (WireFormat::Json, WireFormat::Protobuf),
];

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([42; 32])
}

fn cantina() -> SpaceConfig {
    let sgcol = classic_cantina_collision().to_bytes().unwrap();
    SpaceConfig {
        space_id: CANTINA.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: CollisionWorld::from_bytes(&sgcol).unwrap().into(),
        max_visitors: 10,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1],
            [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
        ),
        moderators: Default::default(),
    }
}

async fn core_hosting(spaces: impl IntoIterator<Item = SpaceConfig>) -> GatewayServer {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    for space in spaces {
        manager.host(space).unwrap();
    }
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    start(GatewayConfig::new(handler)).await
}

fn unix_now() -> u64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    since_epoch.as_secs()
}

fn claims(galaxy: &str, character: &str, space_id: &str) -> VisitTokenClaims {
    VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: space_id.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    }
}

fn shell(galaxy: &str, character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: character.to_uppercase(),
        species_template: "object/creature/player/shared_human_male.iff".into(),
        scale: 1.05,
        customization_vars: [("/shared_owner/index_color_skin".into(), 7)].into(),
        wearables: vec![WearableSlot {
            asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
            template_path: "object/tangible/wearables/vest/shared_vest_s05.iff".into(),
            customization_vars: [("/private/index_color_1".into(), 3)].into(),
        }],
        title: "Smuggler".into(),
        biography: "Shot first.".into(),
    }
}

fn request(galaxy: &str, character: &str, space_id: &str) -> EnterSpaceRequest {
    EnterSpaceRequest {
        space_id: space_id.into(),
        visit_token: issuer().issue(&claims(galaxy, character, space_id)),
        character_shell: Some(shell(galaxy, character)),
        ..Default::default()
    }
}

fn at(cell_id: u32, x: f32, z: f32) -> Transform {
    Transform {
        cell_id,
        x,
        y: 0.0,
        z,
        yaw: 0.0,
    }
}

fn spawn() -> Transform {
    at(FOYER_CELL, 0.0, -3.0)
}

fn visitor(visit_id: u64, shell: CharacterShell, transform: Transform) -> Visitor {
    Visitor {
        visit_id,
        character_shell: Some(shell),
        transform: Some(transform),
        posture: Posture::Standing.into(),
        module_states: vec![],
    }
}

async fn ask_to_enter(adapter: &mut TestAdapter, request: EnterSpaceRequest) -> EnterSpaceResponse {
    let seq = adapter.send(0, request).await;
    let reply = adapter.receive().await;
    let Some(Payload::EnterSpaceResp(response)) = reply.payload else {
        panic!("expected EnterSpaceResponse, got {reply:?}");
    };
    assert_eq!(response.request_seq, seq);
    assert_eq!(reply.visit_id, response.visit_id);
    response
}

async fn enter(adapter: &mut TestAdapter, galaxy: &str, character: &str) -> EnterSpaceResponse {
    let response = ask_to_enter(adapter, request(galaxy, character, CANTINA)).await;
    assert_eq!(response.rejection, None);
    assert_ne!(response.visit_id, 0);
    response
}

async fn refusal(adapter: &mut TestAdapter, request: EnterSpaceRequest) -> ErrorResponse {
    let response = ask_to_enter(adapter, request).await;
    assert_eq!(response.visit_id, 0);
    assert_eq!(response.transform, None);
    assert_eq!(response.visitors, []);
    let rejection = response.rejection.expect("a rejection");
    assert_eq!(rejection.request_seq, response.request_seq);
    rejection
}

/// Two adapters with one visitor each in the same Shared Space, and nothing left to receive.
struct Pair {
    resto: TestAdapter,
    han: u64,
    source: TestAdapter,
    greedo: u64,
}

impl Pair {
    async fn meet(gateway: &GatewayServer, formats: (WireFormat, WireFormat)) -> Self {
        let mut resto = TestAdapter::join(gateway.local_addr(), formats.0, RESTO).await;
        let mut source = TestAdapter::join(gateway.local_addr(), formats.1, SOURCE).await;
        let han = enter(&mut resto, RESTO, "han").await.visit_id;
        let greedo = enter(&mut source, SOURCE, "greedo").await.visit_id;
        expect(&mut resto, greedo, |payload| {
            matches!(payload, Payload::VisitorJoined(_))
        })
        .await;
        Self {
            resto,
            han,
            source,
            greedo,
        }
    }

    /// Han asks to move.
    async fn move_han(&mut self, client_seq: u64, target: Transform) {
        let intent = MoveIntent {
            client_seq,
            target: Some(target),
            speed: 5.5,
        };
        self.resto.send(self.han, intent).await;
    }

    async fn expect_greedo_sees_han_at(&mut self, ack_seq: u64, transform: Transform) {
        let ack = self.resto.receive().await;
        assert_eq!(ack.visit_id, self.han);
        assert_eq!(
            ack.payload,
            Some(
                MoveAck {
                    seq: ack_seq,
                    transform: Some(transform),
                }
                .into()
            )
        );
        let seen = self.source.receive().await;
        assert_eq!(seen.visit_id, self.han);
        let moved = VisitorTransform {
            transform: Some(transform),
            speed: 5.5,
            ack_seq,
        };
        assert_eq!(seen.payload, Some(moved.into()));
    }

    /// A rejected move answers the mover and, as the echo proves, sends nothing to the other.
    async fn expect_only_han_is_corrected(
        &mut self,
        client_seq: u64,
        stays_at: Transform,
        reason: MoveRejection,
    ) {
        let reply = self.resto.receive().await;
        assert_eq!(reply.visit_id, self.han);
        let correction = MoveCorrection {
            client_seq,
            transform: Some(stays_at),
            reason: reason.into(),
            ack_seq: client_seq,
        };
        assert_eq!(reply.payload, Some(correction.into()));
        self.source.expect_heartbeat_echo().await;
    }
}

async fn expect(
    adapter: &mut TestAdapter,
    visit_id: u64,
    matches: impl Fn(&Payload) -> bool,
) -> SgEnvelope {
    let envelope = adapter.receive().await;
    assert_eq!(envelope.visit_id, visit_id, "{envelope:?}");
    assert!(
        envelope.payload.as_ref().is_some_and(matches),
        "{envelope:?}"
    );
    envelope
}

fn left(reason: LeaveReason) -> Option<Payload> {
    Some(
        VisitorLeft {
            space_id: CANTINA.into(),
            reason: reason.into(),
        }
        .into(),
    )
}

#[tokio::test]
async fn arrivals_get_a_snapshot_and_are_announced_across_wire_formats() {
    for (first, second) in MIXED_FORMATS {
        let gateway = core_hosting([cantina()]).await;
        let mut resto = TestAdapter::join(gateway.local_addr(), first, RESTO).await;
        let mut source = TestAdapter::join(gateway.local_addr(), second, SOURCE).await;

        let han = enter(&mut resto, RESTO, "han").await;
        assert_eq!(han.space_id, CANTINA);
        assert_eq!(han.transform, Some(spawn()));
        assert_eq!(han.visitors, []);

        // The snapshot shows where Han is now, not where he arrived.
        let moved_to = at(FOYER_CELL, 2.0, -4.0);
        let intent = MoveIntent {
            client_seq: 7,
            target: Some(moved_to),
            ..Default::default()
        };
        resto.send(han.visit_id, intent).await;
        let ack = resto.receive().await;
        assert_eq!(ack.visit_id, han.visit_id);
        assert_eq!(
            ack.payload,
            Some(
                MoveAck {
                    seq: 7,
                    transform: Some(moved_to),
                }
                .into()
            )
        );

        let greedo = enter(&mut source, SOURCE, "greedo").await;
        assert_ne!(greedo.visit_id, han.visit_id);
        assert_eq!(greedo.transform, Some(spawn()));
        assert_eq!(
            greedo.visitors,
            [visitor(han.visit_id, shell(RESTO, "han"), moved_to)]
        );

        let announced = resto.receive().await;
        assert_eq!(announced.visit_id, greedo.visit_id);
        let joined = VisitorJoined {
            space_id: CANTINA.into(),
            visitor: Some(visitor(greedo.visit_id, shell(SOURCE, "greedo"), spawn())),
        };
        assert_eq!(announced.payload, Some(joined.into()));
        source.expect_heartbeat_echo().await;
    }
}

#[tokio::test]
async fn entry_is_refused_without_a_valid_visit_token() {
    let starport = SpaceConfig {
        space_id: "starport".into(),
        ..cantina()
    };
    let gateway = core_hosting([cantina(), starport]).await;
    let mut witness = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "w").await;
    enter(&mut witness, "w", "witness").await;

    let with_token = |visit_token: String| EnterSpaceRequest {
        visit_token,
        ..request(RESTO, "han", CANTINA)
    };
    let valid = issuer().issue(&claims(RESTO, "han", CANTINA));
    let expired = VisitTokenClaims {
        issued_at_unix: unix_now() - 600,
        expires_at_unix: unix_now() - 300,
        ..claims(RESTO, "han", CANTINA)
    };
    let mut tampered = valid.clone().into_bytes();
    tampered[20] ^= 1;
    let refused = [
        ("missing", String::new()),
        ("malformed", "not-a-token".into()),
        ("tampered", String::from_utf8(tampered).unwrap()),
        ("expired", issuer().issue(&expired)),
        (
            "wrong space",
            issuer().issue(&claims(RESTO, "han", "starport")),
        ),
        (
            "wrong Origin Galaxy",
            issuer().issue(&claims(SOURCE, "han", CANTINA)),
        ),
        (
            "wrong character",
            issuer().issue(&claims(RESTO, "luke", CANTINA)),
        ),
        (
            "untrusted issuer",
            StubTokenIssuer::from_seed([1; 32]).issue(&claims(RESTO, "han", CANTINA)),
        ),
    ];

    for format in support::BOTH_FORMATS {
        let mut resto = rejoin(gateway.local_addr(), format, RESTO).await;
        for (case, token) in &refused {
            let rejection = refusal(&mut resto, with_token(token.clone())).await;
            assert_eq!(rejection.code(), ErrorCode::InvalidVisitToken, "{case}");
        }
        let nowhere = refusal(&mut resto, request(RESTO, "han", "nowhere")).await;
        assert_eq!(nowhere.code(), ErrorCode::UnknownSpace);

        // Nobody saw any of that, and the connection can still enter properly.
        witness.expect_heartbeat_echo().await;
        let entered = ask_to_enter(&mut resto, with_token(valid.clone())).await;
        assert_eq!(entered.rejection, None);
        expect(&mut witness, entered.visit_id, |payload| {
            matches!(payload, Payload::VisitorJoined(_))
        })
        .await;
        resto.vanish();
        expect(&mut witness, entered.visit_id, |payload| {
            matches!(payload, Payload::VisitorLeft(_))
        })
        .await;
    }
}

#[tokio::test]
async fn entry_is_refused_to_galaxies_without_support() {
    let mut themed = cantina();
    themed
        .requirements
        .requires
        .insert("sg.shared.capability.entertain.v1".into());
    themed
        .requirements
        .asset_packs
        .push(AssetPackRequirement::local("sg.shared.assets.lounge.v1"));
    let gateway = core_hosting([themed]).await;
    let mut resto = TestAdapter::join(gateway.local_addr(), WireFormat::Json, RESTO).await;

    let rejection = refusal(&mut resto, request(RESTO, "han", CANTINA)).await;

    assert_eq!(rejection.code(), ErrorCode::AdmissionRejected);
    let missing = rejection.missing_from_galaxy.unwrap();
    assert_eq!(missing.requirements, ["sg.shared.capability.entertain.v1"]);
    assert_eq!(missing.asset_packs, ["sg.shared.assets.lounge.v1"]);
    // A client that says nothing about itself has no more than its galaxy.
    assert_eq!(rejection.missing_from_client, Some(missing));
}

#[tokio::test]
async fn a_full_space_refuses_entry_until_a_visitor_leaves() {
    let gateway = core_hosting([SpaceConfig {
        max_visitors: 2,
        ..cantina()
    }])
    .await;
    let mut pair = Pair::meet(&gateway, MIXED_FORMATS[0]).await;
    let mut late = TestAdapter::join(gateway.local_addr(), WireFormat::Json, "late").await;

    let rejection = refusal(&mut late, request("late", "lando", CANTINA)).await;
    assert_eq!(rejection.code(), ErrorCode::SpaceFull);

    pair.source.send(pair.greedo, LeaveSpace {}).await;
    assert_eq!(pair.resto.receive().await.payload, left(LeaveReason::Left));
    let lando = enter(&mut late, "late", "lando").await;
    assert_eq!(lando.visitors.len(), 1);
}

#[tokio::test]
async fn a_walk_through_the_portal_is_seen_by_the_other_galaxy() {
    for formats in MIXED_FORMATS {
        let gateway = core_hosting([cantina()]).await;
        let mut pair = Pair::meet(&gateway, formats).await;

        for (seq, step) in [
            (1, at(FOYER_CELL, 0.0, -1.5)),
            (2, at(FOYER_CELL, 0.5, -0.5)),
            (3, at(CANTINA_CELL, 0.5, 1.0)),
        ] {
            pair.move_han(seq, step).await;
            pair.expect_greedo_sees_han_at(seq, step).await;
        }
        pair.resto.expect_heartbeat_echo().await;
    }
}

#[tokio::test]
async fn wall_clips_and_speed_hacks_are_corrected_and_never_shown_to_others() {
    for formats in MIXED_FORMATS {
        let gateway = core_hosting([cantina()]).await;
        let mut pair = Pair::meet(&gateway, formats).await;

        // Clear of walls, but further than anyone can run in the time visitors can bank.
        pair.move_han(1, at(CANTINA_CELL, 0.0, 4.5)).await;
        pair.expect_only_han_is_corrected(1, spawn(), MoveRejection::TooFast)
            .await;

        let beside_door = at(FOYER_CELL, 2.0, -1.0);
        pair.move_han(2, beside_door).await;
        pair.expect_greedo_sees_han_at(2, beside_door).await;

        pair.move_han(3, at(CANTINA_CELL, 2.0, 0.5)).await;
        pair.expect_only_han_is_corrected(3, beside_door, MoveRejection::Blocked)
            .await;

        let back = at(FOYER_CELL, 1.0, -1.0);
        pair.move_han(4, back).await;
        pair.expect_greedo_sees_han_at(4, back).await;
    }
}

#[tokio::test]
async fn leaving_ends_the_visit_for_everyone() {
    let gateway = core_hosting([cantina()]).await;
    let mut pair = Pair::meet(&gateway, MIXED_FORMATS[0]).await;

    pair.resto.send(pair.han, LeaveSpace {}).await;

    let departure = pair.source.receive().await;
    assert_eq!(departure.visit_id, pair.han);
    assert_eq!(departure.payload, left(LeaveReason::Left));

    // The visit is over, but the connection can start another.
    pair.move_han(1, spawn()).await;
    let error = pair.resto.receive_error().await;
    assert_eq!(error.code(), ErrorCode::UnknownVisit);
    let again = enter(&mut pair.resto, RESTO, "han").await;
    assert_ne!(again.visit_id, pair.han);
    assert_eq!(again.visitors.len(), 1);
}

#[tokio::test]
async fn an_adapter_cannot_act_for_another_galaxys_visitor() {
    let gateway = core_hosting([cantina()]).await;
    let mut pair = Pair::meet(&gateway, MIXED_FORMATS[0]).await;

    let hijack = MoveIntent {
        target: Some(at(FOYER_CELL, 1.0, -3.0)),
        ..Default::default()
    };
    let seq = pair.source.send(pair.han, hijack).await;
    let error = pair.source.receive_error().await;
    assert_eq!(error.code(), ErrorCode::UnknownVisit);
    assert_eq!(error.request_seq, seq);
    pair.source.send(pair.han, LeaveSpace {}).await;
    let error = pair.source.receive_error().await;
    assert_eq!(error.code(), ErrorCode::UnknownVisit);

    pair.resto.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn a_dropped_connection_ends_all_of_its_visits_at_once() {
    let gateway = core_hosting([SpaceConfig {
        max_visitors: 3,
        ..cantina()
    }])
    .await;
    let mut pair = Pair::meet(&gateway, MIXED_FORMATS[0]).await;
    let chewie = enter(&mut pair.resto, RESTO, "chewie").await.visit_id;
    expect(&mut pair.source, chewie, |payload| {
        matches!(payload, Payload::VisitorJoined(_))
    })
    .await;

    pair.resto.vanish();

    for gone in [pair.han, chewie] {
        let departure = pair.source.receive().await;
        assert_eq!(departure.visit_id, gone);
        assert_eq!(departure.payload, left(LeaveReason::AdapterDisconnected));
    }

    // Everything it held is free: the Origin Galaxy id, both places and the presence itself.
    let mut resto = rejoin(gateway.local_addr(), WireFormat::Json, RESTO).await;
    let han = enter(&mut resto, RESTO, "han").await;
    assert_eq!(
        han.visitors,
        [visitor(
            pair.greedo,
            shell(SOURCE, "greedo"),
            at(FOYER_CELL, 1.5, -3.0)
        )]
    );
    enter(&mut resto, RESTO, "chewie").await;
}

#[tokio::test]
async fn unsupported_payloads_are_refused_without_ending_the_visit() {
    let gateway = core_hosting([cantina()]).await;
    let mut pair = Pair::meet(&gateway, MIXED_FORMATS[0]).await;

    pair.resto.send(pair.han, SuiOpen::default()).await;

    let error = pair.resto.receive_error().await;
    assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
    let onward = at(FOYER_CELL, 1.0, -3.0);
    pair.move_han(1, onward).await;
    pair.expect_greedo_sees_han_at(1, onward).await;
}

#[tokio::test]
async fn deferred_visit_waits_for_visit_ready_across_wire_formats() {
    for (fmt_a, fmt_b) in MIXED_FORMATS {
        let gateway = core_hosting([cantina()]).await;
        let mut resto = TestAdapter::join(gateway.local_addr(), fmt_a, RESTO).await;
        let mut source = TestAdapter::join(gateway.local_addr(), fmt_b, SOURCE).await;

        let han = enter(&mut resto, RESTO, "han").await;
        assert!(han.scene_descriptor.is_some());

        let mut deferred = request(SOURCE, "greedo", CANTINA);
        deferred.defer_ready = true;
        let greedo = ask_to_enter(&mut source, deferred).await;
        assert_eq!(greedo.rejection, None);
        assert_eq!(greedo.visitors.len(), 1);
        assert!(greedo.scene_descriptor.is_some());

        // Han has NOT received VisitorJoined yet.
        resto.expect_heartbeat_echo().await;

        // Now source sends VisitReady -> Han receives VisitorJoined.
        source.send(greedo.visit_id, VisitReady::default()).await;
        expect(&mut resto, greedo.visit_id, |payload| {
            matches!(payload, Payload::VisitorJoined(_))
        })
        .await;
    }
}

#[tokio::test]
async fn expired_preparing_visit_is_swept_by_gateway_and_frees_capacity() {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager
        .host_with_policy(
            SpaceConfig {
                max_visitors: 2,
                ..cantina()
            },
            SpacePolicy::default().with_prepare_timeout(Duration::from_millis(80)),
        )
        .unwrap();
    let mut config = GatewayConfig::new(SpaceGatewayHandler::unauthenticated_for_tests(manager));
    config.heartbeat_interval = Duration::from_millis(100);
    let gateway = start(config).await;

    let mut resto = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, RESTO).await;
    let mut source = TestAdapter::join(gateway.local_addr(), WireFormat::Json, SOURCE).await;
    let _han = enter(&mut resto, RESTO, "han").await;

    let mut deferred = request(SOURCE, "greedo", CANTINA);
    deferred.defer_ready = true;
    let greedo = ask_to_enter(&mut source, deferred).await;
    assert_eq!(greedo.rejection, None);

    // Wait past the 80ms prepare_timeout and send a heartbeat to confirm proactive sweeping + zero VisitorLeft.
    tokio::time::sleep(Duration::from_millis(140)).await;
    resto.expect_heartbeat_echo().await;

    // Late VisitReady for expired Greedo is rejected with UnknownVisit.
    source.send(greedo.visit_id, VisitReady::default()).await;
    let err = source.receive_error().await;
    assert_eq!(err.code(), ErrorCode::UnknownVisit);

    // Capacity is free for Bossk to enter immediately.
    let bossk = enter(&mut source, SOURCE, "bossk").await;
    assert_eq!(bossk.rejection, None);
    expect(&mut resto, bossk.visit_id, |payload| {
        matches!(payload, Payload::VisitorJoined(_))
    })
    .await;
}

#[tokio::test]
async fn an_occupancy_reader_follows_the_running_gateway() {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(cantina()).unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    let reader = handler.occupancy_reader();
    let gateway = start(GatewayConfig::new(handler)).await;
    let present = |reader: &OccupancyReader| {
        let occupancy = reader.read();
        assert_eq!(occupancy.len(), 1);
        assert_eq!(occupancy[0].space_id, CANTINA);
        let galaxies: Vec<String> = occupancy[0].galaxies.iter().cloned().collect();
        (occupancy[0].visitors, galaxies)
    };
    assert_eq!(present(&reader), (0, vec![]));

    let mut pair = Pair::meet(&gateway, MIXED_FORMATS[0]).await;
    let both = (2, vec![RESTO.to_owned(), SOURCE.to_owned()]);
    assert_eq!(present(&reader), both);
    assert_eq!(present(&reader.clone()), both);

    pair.resto.send(pair.han, LeaveSpace {}).await;
    let departure = pair.source.receive().await;
    assert_eq!(departure.payload, left(LeaveReason::Left));
    assert_eq!(present(&reader), (1, vec![SOURCE.to_owned()]));

    // Outlives the server, which had ended every visit.
    gateway.shutdown().await;
    assert_eq!(present(&reader), (0, vec![]));
}

/// Tells the Origin Galaxy of whoever sends a frame as many things as `message_type` says.
struct TellingHandler;

impl ModuleHandler for TellingHandler {
    fn module_id(&self) -> &str {
        SYS_SPATIAL_V1
    }

    fn event_kinds(&self) -> Vec<EventKind> {
        vec![EventKind::new("round.finished").number("round", 1000)]
    }

    fn on_frame(
        &mut self,
        ctx: &mut ModuleContext<'_>,
        visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<ModuleFrameOutcome, ErrorResponse> {
        for number in 1..=frame.message_type {
            ctx.notify_origin(visit_id, "round.finished", [("round", number.to_string())])?;
        }
        Ok(ModuleFrameOutcome::default())
    }
}

/// A gateway with room for so many outbound frames per adapter, whose cantina has a
/// [`TellingHandler`].
async fn telling_cantina(outbound_queue_frames: usize) -> GatewayServer {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(cantina()).unwrap();
    manager
        .register_module_handler(CANTINA, Box::new(TellingHandler))
        .unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    start(GatewayConfig {
        outbound_queue_frames,
        ..GatewayConfig::new(handler)
    })
    .await
}

fn tell(times: u32) -> ModuleFrame {
    ModuleFrame {
        module_id: SYS_SPATIAL_V1.into(),
        message_type: times,
        payload: vec![],
    }
}

fn told(envelope: SgEnvelope, visit_id: u64) -> SpaceNotification {
    assert_eq!(envelope.visit_id, visit_id);
    match envelope.payload {
        Some(Payload::SpaceNotification(notification)) => notification,
        other => panic!("expected a notification, got {other:?}"),
    }
}

fn published(galaxy: &str, name: &str) -> StreamManifestDescriptor {
    StreamManifestDescriptor {
        pack_id: format!("{galaxy}.shared.assets.{name}.v1"),
        manifest_url: format!("https://{galaxy}.example/{name}/manifest.json"),
        signature: format!("ed25519:{}", "A".repeat(86)),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_notification_reaches_only_the_visitors_own_galaxy() {
    for formats in MIXED_FORMATS {
        let gateway = telling_cantina(64).await;
        let mut pair = Pair::meet(&gateway, formats).await;

        let before = unix_now();
        pair.resto.send(pair.han, tell(1)).await;
        let notification = told(pair.resto.receive().await, pair.han);
        assert!((before..=unix_now()).contains(&notification.occurred_at_unix));
        assert_eq!(
            notification,
            SpaceNotification {
                space_id: CANTINA.into(),
                canonical_character_id: "han".into(),
                module_id: SYS_SPATIAL_V1.into(),
                name: "round.finished".into(),
                occurred_at_unix: notification.occurred_at_unix,
                facts: [("round".into(), "1".into())].into(),
            }
        );
        pair.source.expect_heartbeat_echo().await;

        // Sent back, it is refused, and the visit goes on.
        pair.resto.send(pair.han, notification).await;
        let error = pair.resto.receive_error().await;
        assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
        pair.source.expect_heartbeat_echo().await;
        pair.move_han(1, at(FOYER_CELL, 0.5, -3.0)).await;
        pair.expect_greedo_sees_han_at(1, at(FOYER_CELL, 0.5, -3.0))
            .await;
    }
}

#[tokio::test]
async fn a_visitor_learns_where_other_galaxies_publish_their_characters_files() {
    for (visitor_format, publisher_format) in MIXED_FORMATS {
        let gateway = core_hosting([cantina()]).await;
        let wardrobe = published(SOURCE, "wardrobe");
        let mut publisher = TestAdapter::open(gateway.local_addr(), publisher_format).await;
        publisher
            .say_hello(sg_proto::AdapterHello {
                published_packs: vec![wardrobe.clone()],
                ..hello(SOURCE)
            })
            .await;

        // Nobody has to have them: a galaxy that knows nothing of them is let in all the same.
        let mut adapter = TestAdapter::join(gateway.local_addr(), visitor_format, RESTO).await;
        let entered = enter(&mut adapter, RESTO, "ornj").await;
        assert_eq!(entered.asset_packs, [ASSETS_CLASSIC_BASE_V1]);
        assert_eq!(
            entered.optional_packs,
            [StreamManifestDescriptor {
                origin_galaxy_id: SOURCE.into(),
                ..wardrobe
            }]
        );
    }
}

#[tokio::test]
async fn a_burst_of_notifications_costs_no_adapter_its_connection() {
    let gateway = telling_cantina(8).await;
    let mut resto = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, RESTO).await;
    let han = enter(&mut resto, RESTO, "han").await.visit_id;

    // Several times what the adapter's queue holds, together with frames that must arrive.
    resto.send(han, tell(64)).await;
    for seq in 1..=5 {
        let intent = MoveIntent {
            client_seq: seq,
            target: Some(at(FOYER_CELL, 0.0, -3.0)),
            ..Default::default()
        };
        resto.send(han, intent).await;
    }
    let (mut rounds, mut acks) = (Vec::new(), Vec::new());
    while rounds.len() < 64 || acks.len() < 5 {
        let envelope = resto.receive().await;
        match envelope.payload {
            Some(Payload::MoveAck(ack)) => acks.push(ack.seq),
            _ => rounds.push(told(envelope, han).facts["round"].clone()),
        }
    }
    let in_order: Vec<_> = (1..=64).map(|n| n.to_string()).collect();
    assert_eq!(rounds, in_order);
    assert_eq!(acks, [1, 2, 3, 4, 5]);

    // A module that wants more in one go is refused, and nothing of it is sent.
    resto.send(han, tell(1000)).await;
    let error = resto.receive_error().await;
    assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
    resto.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn an_adapter_that_publishes_a_pack_nobody_could_use_is_told_so() {
    let gateway = core_hosting([cantina()]).await;
    let mut adapter = TestAdapter::open(gateway.local_addr(), WireFormat::Json).await;
    let unusable = sg_proto::AdapterHello {
        published_packs: vec![published(RESTO, "wardrobe")],
        ..hello(SOURCE)
    };
    adapter.send(0, unusable).await;
    let error = adapter.receive_error().await;
    assert_eq!(error.code(), ErrorCode::InvalidPublishedPack);
    assert!(
        error.message.contains("swg-source.shared.assets."),
        "{}",
        error.message
    );

    // Its galaxy can connect as soon as that is put right.
    rejoin(gateway.local_addr(), WireFormat::Json, SOURCE).await;
}

// ---------------------------------------------------------------------------------------------
// Snapshots that are longer than the queue

/// 40 objects in 32 states each are more frames than a queue has places. Whoever enters is shown
/// all of them, and what changes later after that. The others from the same galaxy notice nothing.
#[tokio::test]
async fn whoever_enters_a_busy_space_is_shown_all_of_it_in_order() {
    const OBJECTS: u64 = 40;
    const STATES: usize = 32;
    let uses = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_GAMEPLAY_DISPLAY_V1];
    for (format, outbound_queue_frames) in [
        (WireFormat::Protobuf, 1024),
        (WireFormat::Json, 1024),
        (WireFormat::Protobuf, 8),
    ] {
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
        let mut config = cantina();
        config.requirements.requires = uses.map(Into::into).into();
        manager.host(config).unwrap();
        let mut expected = Vec::new();
        for _ in 0..OBJECTS {
            let target = SceneEntity {
                module_id: "house".into(),
                template_path: "object/tangible/shared_target.iff".into(),
                transform: Some(spawn()),
                asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                ..Default::default()
            };
            let (entity_id, _) = manager.show_entity(CANTINA, target).unwrap();
            for number in 0..STATES {
                let state = StateShown {
                    name: format!("state{number:02}"),
                    active: true,
                    ..Default::default()
                };
                let target = Subject::Entity(entity_id);
                let shown = manager.show_state(CANTINA, target, state.clone(), Now::read());
                shown.unwrap();
                expected.push((entity_id, state.name));
            }
        }
        assert!(expected.len() > 1100);
        let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
        let script = "local display = require('sg.shared.capability.gameplay_display.v1')
             space.on('visitor.entered', function(event)
                 for number = 1, 3 do display.set_state(event.visitor, 'late' .. number) end
             end)";
        let running = handler.run_scripts(CANTINA, house(script), Limits::default());
        running.unwrap();
        let gateway = start(GatewayConfig {
            outbound_queue_frames,
            ..GatewayConfig::new(handler)
        })
        .await;

        let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
        let supports = uses.map(String::from).to_vec();
        adapter
            .say_hello(AdapterHello {
                supports: supports.clone(),
                ..hello(RESTO)
            })
            .await;
        let mut present = Vec::new();
        for character in ["leia", "han"] {
            let entering = EnterSpaceRequest {
                client_support: Some(ClientSupport {
                    capabilities: supports.clone(),
                    asset_packs: vec![AssetPackClaim {
                        pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                        ..Default::default()
                    }],
                }),
                ..request(RESTO, character, CANTINA)
            };
            let entered = ask_to_enter(&mut adapter, entering).await;
            assert_eq!(entered.rejection, None);
            assert_eq!(entered.entities.len(), OBJECTS as usize);
            let visit_id = entered.visit_id;
            let mut seen = Vec::new();
            while seen.len() < expected.len() + 3 {
                let envelope = adapter.receive().await;
                let Some(Payload::ModuleFrame(frame)) = &envelope.payload else {
                    // Leia hears that Han is there.
                    assert!(matches!(envelope.payload, Some(Payload::VisitorJoined(_))));
                    continue;
                };
                if let Some(Ok(DisplayFrame::StateShown(shown))) = DisplayFrame::decode(frame) {
                    // The two are also shown each other's own states.
                    let own = shown.visit_id == visit_id || shown.entity_id != 0;
                    if own && shown.recipient_visit_ids.contains(&visit_id) {
                        seen.push((shown.entity_id, shown.name));
                    }
                }
            }
            let late = seen.split_off(expected.len());
            assert_eq!(seen, expected);
            assert_eq!(late, [1, 2, 3].map(|number| (0, format!("late{number}"))));
            present.push(visit_id);
        }

        // Nobody was sent home for it.
        for visit_id in present {
            let undeclared = ModuleFrame {
                module_id: "sg.shared.capability.vehicle.v1".into(),
                ..tell(0)
            };
            adapter.send(visit_id, undeclared).await;
            loop {
                let envelope = adapter.receive().await;
                if let Some(Payload::ErrorResponse(error)) = envelope.payload {
                    assert_eq!(envelope.visit_id, visit_id);
                    assert_eq!(error.code(), ErrorCode::ModuleNotDeclared);
                    break;
                }
            }
        }
        adapter.expect_heartbeat_echo().await;
    }
}

// ---------------------------------------------------------------------------------------------
// Hosting while the gateway runs

/// A package that runs a script for the whole space.
fn house(script: &str) -> Program {
    let manifest = "id = \"house\"\n[[attach]]\nscript = \"main.luau\"\nto = \"space\"\n";
    let files = [("module.toml", manifest), ("main.luau", script)];
    let files = files.map(|(name, text)| (name.to_owned(), text.to_owned()));
    let package = Package::from_files(files.into()).unwrap();
    Program::new([Arc::new(package)], &Default::default()).unwrap()
}

#[tokio::test]
async fn a_space_opens_and_closes_while_the_gateway_runs() {
    let manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    let control = handler.host_control();
    let gateway = start(GatewayConfig::new(handler)).await;
    let mut adapter = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, RESTO).await;
    let unknown = refusal(&mut adapter, request(RESTO, "han", CANTINA)).await;
    assert_eq!(unknown.code(), ErrorCode::UnknownSpace);
    assert!(!control.unhost(CANTINA, "It never opened."));

    let host = |script: &str| {
        let (control, program) = (control.clone(), house(script));
        tokio::task::spawn_blocking(move || {
            control.host(
                cantina(),
                SpacePolicy::default(),
                program,
                Limits::default(),
            )
        })
    };
    let failed = host("error('no luck today')").await.unwrap();
    assert!(matches!(failed, Err(HostingError::Scripts(_))));
    // What did not start is not there either.
    let unknown = refusal(&mut adapter, request(RESTO, "han", CANTINA)).await;
    assert_eq!(unknown.code(), ErrorCode::UnknownSpace);

    // Twice, because nothing of the first time may be left.
    for _ in 0..2 {
        host("local quiet = true").await.unwrap().unwrap();
        assert!(host("local quiet = true").await.unwrap().is_err());
        assert!(control.is_empty(CANTINA));
        let han = enter(&mut adapter, RESTO, "han").await.visit_id;
        assert!(!control.is_empty(CANTINA));
        let closing = control.clone();
        let closed = tokio::task::spawn_blocking(move || closing.unhost(CANTINA, "Closing time."));
        assert!(closed.await.unwrap());
        let told = loop {
            let envelope = adapter.receive().await;
            if let Some(Payload::VisitorKicked(kicked)) = envelope.payload {
                break (envelope.visit_id, kicked);
            }
        };
        assert_eq!(told.0, han);
        assert_eq!(told.1.reason, "Closing time.");
        assert!(!told.1.banned_from_space);
        assert!(!control.is_empty(CANTINA));
    }
    gateway.shutdown().await;
    assert!(!control.unhost(CANTINA, "Too late."));
}
