//! End-to-end WebSocket tests for spatial chat, emotes, postures, SUI dialogs, space-scoped
//! moderation and `ModuleFrame` routing across Protobuf and JSON Origin Adapters.

mod support;

use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};

use sg_collision::classic_cantina_collision;
use sg_gateway::{GatewayConfig, GatewayServer, SpaceGatewayHandler};
use sg_modules::{AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_proto::{
    AdapterHello, AssetPackClaim, CharacterShell, ClientSupport, EmoteAction, EnterSpaceRequest,
    EnterSpaceResponse, ErrorCode, LeaveReason, ModerationAction, ModerationCommand, ModuleFrame,
    MoveIntent, Payload, Posture, PostureChange, SpatialChat, SuiButton, SuiClose, SuiKind,
    SuiResponse, Transform, VisitorJoined, VisitorKicked, VisitorLeft, WireFormat,
};
use sg_space::{
    CharacterRef, SpaceConfig, SpaceManager, StubTokenIssuer, VisitTokenClaims, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};
use support::{start, TestAdapter};

const CANTINA: &str = "cantina";
const LOUNGE: &str = "lounge";
const RESTO: &str = "restoration";
const SOURCE: &str = "swg-source";
const SYS_ENTERTAIN_V1: &str = "sg.shared.capability.entertain.v1";

const MIXED_FORMATS: [(WireFormat, WireFormat); 2] = [
    (WireFormat::Protobuf, WireFormat::Json),
    (WireFormat::Json, WireFormat::Protobuf),
];

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([77; 32])
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn space_config(space_id: &str) -> SpaceConfig {
    SpaceConfig {
        space_id: space_id.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: classic_cantina_collision().into(),
        max_visitors: 16,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1],
            [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
        ),
        moderators: BTreeSet::new(),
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

fn enter_request(galaxy: &str, character: &str, space_id: &str) -> EnterSpaceRequest {
    let now = unix_now();
    let claims = VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: space_id.into(),
        issued_at_unix: now,
        expires_at_unix: now + 300,
        ..Default::default()
    };
    EnterSpaceRequest {
        space_id: space_id.into(),
        visit_token: issuer().issue(&claims),
        character_shell: Some(CharacterShell {
            canonical_character_id: character.into(),
            origin_galaxy_id: galaxy.into(),
            display_name: format!("{character}@{galaxy}"),
            species_template: "object/creature/player/shared_human_male.iff".into(),
            scale: 1.0,
            title: "Patron".into(),
            biography: format!("Visitor {character}"),
            ..Default::default()
        }),
        client_support: Some(ClientSupport {
            capabilities: vec![SYS_SPATIAL_V1.into(), SYS_ENTERTAIN_V1.into()],
            asset_packs: vec![AssetPackClaim {
                pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                catalog_hash: String::new(),
            }],
        }),
        ..Default::default()
    }
}

async fn enter(
    adapter: &mut TestAdapter,
    galaxy: &str,
    character: &str,
    space_id: &str,
) -> EnterSpaceResponse {
    let seq = adapter
        .send(0, enter_request(galaxy, character, space_id))
        .await;
    let reply = adapter.receive().await;
    let Some(Payload::EnterSpaceResp(resp)) = reply.payload else {
        panic!("expected EnterSpaceResp, got {reply:?}");
    };
    assert_eq!(resp.request_seq, seq);
    assert_eq!(resp.rejection, None);
    resp
}

async fn join_with_caps(
    gateway: &GatewayServer,
    format: WireFormat,
    galaxy: &str,
    caps: &[&str],
) -> TestAdapter {
    let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
    adapter
        .say_hello(AdapterHello {
            origin_galaxy_id: galaxy.into(),
            adapter_name: "synthetic".into(),
            adapter_version: "0.1.0".into(),
            supports: caps.iter().map(|s| (*s).to_owned()).collect(),
            asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
            ..Default::default()
        })
        .await;
    adapter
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

#[tokio::test]
async fn spatial_chat_emotes_and_postures_flow_across_wire_formats_with_range_filtering() {
    for (fmt_a, fmt_b) in MIXED_FORMATS {
        let mut cfg = space_config(CANTINA);
        cfg.spatial_chat_range = 4.0;
        let gateway = core_hosting([cfg]).await;

        let mut resto = TestAdapter::join(gateway.local_addr(), fmt_a, RESTO).await;
        let mut source = TestAdapter::join(gateway.local_addr(), fmt_b, SOURCE).await;

        let han = enter(&mut resto, RESTO, "han", CANTINA).await.visit_id;
        let greedo = enter(&mut source, SOURCE, "greedo", CANTINA).await.visit_id;
        let _ = resto.receive().await; // VisitorJoined(greedo)
        let bossk = enter(&mut source, SOURCE, "bossk", CANTINA).await.visit_id;
        let _ = resto.receive().await; // VisitorJoined(bossk)
        let _ = source.receive().await; // VisitorJoined(bossk) for greedo

        // Walk Bossk beyond 4.0m range (from (0,-3) -> (0,-0.5) -> (0,2.5) = 5.5m from spawn).
        for step in [at(1, 0.0, -0.5), at(2, 0.0, 2.5)] {
            source
                .send(
                    bossk,
                    MoveIntent {
                        client_seq: 1,
                        target: Some(step),
                        speed: 5.0,
                    },
                )
                .await;
            let _ = resto.receive().await; // VisitorTransform
            let _ = source.receive().await; // MoveAck (for bossk)
            let _ = source.receive().await; // VisitorTransform (for greedo)
        }

        // SpatialChat reaches only Greedo (in range), not Bossk (out of range).
        resto
            .send(
                han,
                SpatialChat {
                    text: "Going somewhere, Solo?".into(),
                    sender_origin_galaxy_id: "forged".into(),
                    recipient_visit_ids: vec![],
                },
            )
            .await;
        let chat_frame = source.receive().await;
        assert_eq!(chat_frame.visit_id, han);
        assert_eq!(
            chat_frame.payload,
            Some(
                SpatialChat {
                    text: "Going somewhere, Solo?".into(),
                    sender_origin_galaxy_id: RESTO.into(),
                    recipient_visit_ids: vec![greedo],
                }
                .into()
            )
        );
        resto.expect_heartbeat_echo().await;

        // EmoteAction also filters by range and keeps target_visit_id.
        resto
            .send(
                han,
                EmoteAction {
                    emote: "wave".into(),
                    target_visit_id: greedo,
                    recipient_visit_ids: vec![],
                },
            )
            .await;
        let emote_frame = source.receive().await;
        assert_eq!(emote_frame.visit_id, han);
        assert_eq!(
            emote_frame.payload,
            Some(
                EmoteAction {
                    emote: "wave".into(),
                    target_visit_id: greedo,
                    recipient_visit_ids: vec![greedo],
                }
                .into()
            )
        );

        // PostureChange broadcasts to peers and persists for future snapshots.
        resto
            .send(
                han,
                PostureChange {
                    posture: Posture::Sitting.into(),
                    ..Default::default()
                },
            )
            .await;
        let posture_frame = source.receive().await;
        assert_eq!(posture_frame.visit_id, han);
        assert_eq!(
            posture_frame.payload,
            Some(
                PostureChange {
                    posture: Posture::Sitting.into(),
                    recipient_visit_ids: vec![greedo],
                }
                .into()
            )
        );

        let mut third = TestAdapter::join(gateway.local_addr(), fmt_a, "third").await;
        let arrival = enter(&mut third, "third", "lando", CANTINA).await;
        let han_snap = arrival
            .visitors
            .iter()
            .find(|v| v.visit_id == han)
            .expect("han snapshot");
        assert_eq!(han_snap.posture(), Posture::Sitting);
    }
}

#[tokio::test]
async fn sui_directory_info_and_search_round_trip_over_websockets() {
    let gateway = core_hosting([space_config(CANTINA)]).await;
    let mut resto = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, RESTO).await;
    let mut source = TestAdapter::join(gateway.local_addr(), WireFormat::Json, SOURCE).await;

    let han = enter(&mut resto, RESTO, "han", CANTINA).await.visit_id;
    let greedo = enter(&mut source, SOURCE, "greedo", CANTINA).await.visit_id;
    let _ = resto.receive().await; // VisitorJoined(greedo)

    // `/who` opens the Space Directory ListBox privately for Han.
    resto
        .send(
            han,
            SpatialChat {
                text: "/who".into(),
                ..Default::default()
            },
        )
        .await;
    let dir_frame = resto.receive().await;
    assert_eq!(dir_frame.visit_id, han);
    let Some(Payload::SuiOpen(dir_sui)) = dir_frame.payload else {
        panic!("expected SuiOpen, got {:?}", dir_frame.payload);
    };
    assert_eq!(dir_sui.kind(), SuiKind::ListBox);
    assert_eq!(
        dir_sui.items,
        vec![
            format!("han@{RESTO} ({RESTO})"),
            format!("greedo@{SOURCE} ({SOURCE})")
        ]
    );
    // Greedo did NOT receive `/who` as spatial chat.
    source.expect_heartbeat_echo().await;

    // Han selects Greedo (index 1) -> receives SuiClose + VisitorInfo MessageBox.
    resto
        .send(
            han,
            SuiResponse {
                sui_id: dir_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: Some(1),
                input_text: String::new(),
            },
        )
        .await;
    let close_dir = resto.receive().await;
    assert_eq!(close_dir.visit_id, han);
    assert_eq!(
        close_dir.payload,
        Some(
            SuiClose {
                sui_id: dir_sui.sui_id
            }
            .into()
        )
    );
    let detail_frame = resto.receive().await;
    assert_eq!(detail_frame.visit_id, han);
    let Some(Payload::SuiOpen(detail_sui)) = detail_frame.payload else {
        panic!("expected detail SuiOpen, got {:?}", detail_frame.payload);
    };
    assert_eq!(detail_sui.kind(), SuiKind::MessageBox);
    assert!(detail_sui
        .prompt
        .contains(&format!("Origin Galaxy: {SOURCE}")));

    // Close detail box.
    resto
        .send(
            han,
            SuiResponse {
                sui_id: detail_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: String::new(),
            },
        )
        .await;
    let close_detail = resto.receive().await;
    assert_eq!(
        close_detail.payload,
        Some(
            SuiClose {
                sui_id: detail_sui.sui_id
            }
            .into()
        )
    );

    // Greedo triggers `/search` (InputBox) over JSON wire format, searches for "han".
    source
        .send(
            greedo,
            SpatialChat {
                text: "/search".into(),
                ..Default::default()
            },
        )
        .await;
    let search_frame = source.receive().await;
    assert_eq!(search_frame.visit_id, greedo);
    let Some(Payload::SuiOpen(search_sui)) = search_frame.payload else {
        panic!("expected InputBox SuiOpen");
    };
    assert_eq!(search_sui.kind(), SuiKind::InputBox);

    source
        .send(
            greedo,
            SuiResponse {
                sui_id: search_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: "han".into(),
            },
        )
        .await;
    let close_search = source.receive().await;
    assert_eq!(
        close_search.payload,
        Some(
            SuiClose {
                sui_id: search_sui.sui_id
            }
            .into()
        )
    );
    let results_frame = source.receive().await;
    let Some(Payload::SuiOpen(results_sui)) = results_frame.payload else {
        panic!("expected filtered ListBox");
    };
    assert_eq!(results_sui.kind(), SuiKind::ListBox);
    assert_eq!(results_sui.items, vec![format!("han@{RESTO} ({RESTO})")]);

    // Canceling closes cleanly.
    source
        .send(
            greedo,
            SuiResponse {
                sui_id: results_sui.sui_id,
                button: SuiButton::Cancel.into(),
                selected_index: None,
                input_text: String::new(),
            },
        )
        .await;
    assert_eq!(
        source.receive().await.payload,
        Some(
            SuiClose {
                sui_id: results_sui.sui_id
            }
            .into()
        )
    );

    // Stale SUI ID is rejected cleanly.
    source
        .send(
            greedo,
            SuiResponse {
                sui_id: results_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: String::new(),
            },
        )
        .await;
    assert_eq!(
        source.receive_error().await.code(),
        ErrorCode::UnexpectedPayload
    );
}

#[tokio::test]
async fn moderation_mute_kick_and_space_scoped_ban_end_to_end() {
    let mut cantina = space_config(CANTINA);
    cantina.moderators.insert(CharacterRef::new(RESTO, "mod_1"));
    let lounge = space_config(LOUNGE);
    let gateway = core_hosting([cantina, lounge]).await;

    let mut resto = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, RESTO).await;
    let mut source = TestAdapter::join(gateway.local_addr(), WireFormat::Json, SOURCE).await;

    let mod_v = enter(&mut resto, RESTO, "mod_1", CANTINA).await.visit_id;
    let greedo = enter(&mut source, SOURCE, "greedo", CANTINA).await.visit_id;
    assert!(matches!(
        resto.receive().await.payload,
        Some(Payload::VisitorJoined(VisitorJoined { .. }))
    ));

    // Non-moderator cannot moderate.
    source
        .send(
            greedo,
            ModerationCommand {
                action: ModerationAction::Kick.into(),
                target_visit_id: mod_v,
                reason: "mutiny".into(),
            },
        )
        .await;
    assert_eq!(
        source.receive_error().await.code(),
        ErrorCode::NotAuthorized
    );

    // MUTE suppresses Greedo's chat and emotes immediately.
    resto
        .send(
            mod_v,
            ModerationCommand {
                action: ModerationAction::Mute.into(),
                target_visit_id: greedo,
                reason: "spam".into(),
            },
        )
        .await;
    resto.expect_heartbeat_echo().await;

    source
        .send(
            greedo,
            SpatialChat {
                text: "suppressed".into(),
                ..Default::default()
            },
        )
        .await;
    source
        .send(
            greedo,
            EmoteAction {
                emote: "shrug".into(),
                ..Default::default()
            },
        )
        .await;
    source.expect_heartbeat_echo().await;
    resto.expect_heartbeat_echo().await;

    // UNMUTE restores speech.
    resto
        .send(
            mod_v,
            ModerationCommand {
                action: ModerationAction::Unmute.into(),
                target_visit_id: greedo,
                reason: "ok".into(),
            },
        )
        .await;
    resto.expect_heartbeat_echo().await;

    source
        .send(
            greedo,
            SpatialChat {
                text: "back".into(),
                ..Default::default()
            },
        )
        .await;
    let heard = resto.receive().await;
    assert_eq!(heard.visit_id, greedo);
    assert!(matches!(heard.payload, Some(Payload::SpatialChat(_))));

    // KICK removes Greedo and allows re-entry.
    resto
        .send(
            mod_v,
            ModerationCommand {
                action: ModerationAction::Kick.into(),
                target_visit_id: greedo,
                reason: "timeout".into(),
            },
        )
        .await;
    let kicked = source.receive().await;
    assert_eq!(kicked.visit_id, greedo);
    assert_eq!(
        kicked.payload,
        Some(
            VisitorKicked {
                reason: "timeout".into(),
                banned_from_space: false,
            }
            .into()
        )
    );
    let peer_left = resto.receive().await;
    assert_eq!(peer_left.visit_id, greedo);
    assert_eq!(
        peer_left.payload,
        Some(
            VisitorLeft {
                space_id: CANTINA.into(),
                reason: LeaveReason::Kicked.into(),
            }
            .into()
        )
    );

    // Greedo re-enters, then gets BAN_FROM_SPACE.
    let greedo2 = enter(&mut source, SOURCE, "greedo", CANTINA).await.visit_id;
    let _ = resto.receive().await; // VisitorJoined

    resto
        .send(
            mod_v,
            ModerationCommand {
                action: ModerationAction::BanFromSpace.into(),
                target_visit_id: greedo2,
                reason: "ban".into(),
            },
        )
        .await;
    let banned = source.receive().await;
    assert_eq!(banned.visit_id, greedo2);
    assert_eq!(
        banned.payload,
        Some(
            VisitorKicked {
                reason: "ban".into(),
                banned_from_space: true,
            }
            .into()
        )
    );
    let peer_left2 = resto.receive().await;
    assert_eq!(peer_left2.visit_id, greedo2);

    // Re-entering CANTINA is refused with BannedFromSpace.
    source
        .send(0, enter_request(SOURCE, "greedo", CANTINA))
        .await;
    let Some(Payload::EnterSpaceResp(refusal)) = source.receive().await.payload else {
        panic!("expected EnterSpaceResp refusal");
    };
    assert_eq!(
        refusal.rejection.as_ref().unwrap().code(),
        ErrorCode::BannedFromSpace
    );

    // Entering LOUNGE still succeeds for the same character!
    let lounge_resp = enter(&mut source, SOURCE, "greedo", LOUNGE).await;
    assert_ne!(lounge_resp.visit_id, 0);
}

#[tokio::test]
async fn module_frame_routes_declared_modules_and_rejects_undeclared_over_websockets() {
    for (fmt_a, fmt_b) in MIXED_FORMATS {
        let mut cantina = space_config(CANTINA);
        cantina
            .requirements
            .requires
            .insert(SYS_ENTERTAIN_V1.into());
        let gateway = core_hosting([cantina]).await;

        let caps = &[SYS_SPATIAL_V1, SYS_ENTERTAIN_V1];
        let mut resto = join_with_caps(&gateway, fmt_a, RESTO, caps).await;
        let mut source = join_with_caps(&gateway, fmt_b, SOURCE, caps).await;

        let han = enter(&mut resto, RESTO, "han", CANTINA).await.visit_id;
        let _greedo = enter(&mut source, SOURCE, "greedo", CANTINA).await.visit_id;
        let _ = resto.receive().await; // VisitorJoined

        // Declared module routes intact across Protobuf <-> JSON.
        let frame = ModuleFrame {
            module_id: SYS_ENTERTAIN_V1.into(),
            message_type: 42,
            payload: vec![0xde, 0xad, 0xbe, 0xef],
        };
        resto.send(han, frame.clone()).await;
        let delivered = source.receive().await;
        assert_eq!(delivered.visit_id, han);
        assert_eq!(delivered.payload, Some(frame.into()));

        // Undeclared module is rejected with ModuleNotDeclared and not broadcast.
        let seq = resto
            .send(
                han,
                ModuleFrame {
                    module_id: "sg.shared.capability.mail.v1".into(),
                    message_type: 1,
                    payload: vec![1, 2],
                },
            )
            .await;
        let err = resto.receive_error().await;
        assert_eq!(err.code(), ErrorCode::ModuleNotDeclared);
        assert_eq!(err.request_seq, seq);
        source.expect_heartbeat_echo().await;
    }
}
