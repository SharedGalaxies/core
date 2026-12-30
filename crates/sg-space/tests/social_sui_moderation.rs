//! Unit tests for spatial chat, emotes, postures, SUI, space-scoped moderation and `ModuleFrame`.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use sg_collision::classic_cantina_collision;
use sg_modules::{AssetPackRequirement, GalaxySupport, SpaceRequirements, SYS_SPATIAL_V1};
use sg_proto::{
    CharacterShell, ClientSupport, EmoteAction, EnterSpaceRequest, EnterSpaceResponse, ErrorCode,
    LeaveReason, ModerationAction, ModerationCommand, ModuleFrame, MoveIntent, Payload, Posture,
    PostureChange, SpatialChat, SuiButton, SuiClose, SuiKind, SuiOpen, SuiResponse, Transform,
    VisitorKicked, VisitorLeft,
};
use sg_space::{
    CharacterRef, CustomSuiEvent, Delivery, HostError, Now, SpaceConfig, SpaceManager,
    StubTokenIssuer, SuiPrompt, VisitTokenClaims, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
    MAX_ACTIVE_SUIS_PER_VISIT,
};

const UNIX_NOW: u64 = 1_800_000_000;
const FOYER: u32 = 1;
const CANTINA: u32 = 2;
const SYS_ENTERTAIN_V1: &str = "sg.shared.capability.entertain.v1";

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([9; 32])
}

fn space(space_id: &str) -> SpaceConfig {
    SpaceConfig {
        space_id: space_id.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: classic_cantina_collision().into(),
        max_visitors: 16,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new([SYS_SPATIAL_V1], []),
        moderators: BTreeSet::new(),
    }
}

fn shell(galaxy: &str, character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: format!("{character} of {galaxy}"),
        scale: 1.0,
        title: "Spacer".into(),
        biography: format!("Bio for {character}"),
        ..Default::default()
    }
}

fn request(galaxy: &str, character: &str, space_id: &str) -> EnterSpaceRequest {
    EnterSpaceRequest {
        space_id: space_id.into(),
        visit_token: issuer().issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: character.into(),
            space_id: space_id.into(),
            issued_at_unix: UNIX_NOW,
            expires_at_unix: UNIX_NOW + 300,
            ..Default::default()
        }),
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

fn to(galaxy: &str, visit_id: u64, payload: impl Into<Payload>) -> Delivery {
    Delivery {
        origin_galaxy_id: galaxy.into(),
        visit_id,
        payload: payload.into(),
    }
}

struct Core {
    manager: SpaceManager,
    now: Now,
}

impl Core {
    fn hosting(spaces: impl IntoIterator<Item = SpaceConfig>) -> Self {
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
        for config in spaces {
            manager.host(config).unwrap();
        }
        Self {
            manager,
            now: Now {
                instant: Instant::now(),
                unix: UNIX_NOW,
            },
        }
    }

    fn wait(&mut self, seconds: f32) {
        self.now.instant += Duration::from_secs_f32(seconds);
    }

    /// Enters with a client that can do all that its galaxy can.
    fn enter_with_caps(
        &mut self,
        galaxy: &str,
        character: &str,
        space_id: &str,
        caps: &[&str],
    ) -> EnterSpaceResponse {
        let support = GalaxySupport::new(caps.iter().copied(), [""; 0]);
        let mut deliveries = self.manager.enter_space(
            galaxy,
            &support,
            10,
            EnterSpaceRequest {
                client_support: Some(ClientSupport {
                    capabilities: caps.iter().map(|id| (*id).into()).collect(),
                    asset_packs: Vec::new(),
                }),
                ..request(galaxy, character, space_id)
            },
            self.now,
        );
        let answer = deliveries.remove(0);
        match answer.payload {
            Payload::EnterSpaceResp(resp) => resp,
            other => panic!("expected EnterSpaceResp, got {other:?}"),
        }
    }

    fn enter(&mut self, galaxy: &str, character: &str, space_id: &str) -> u64 {
        let resp = self.enter_with_caps(galaxy, character, space_id, &[SYS_SPATIAL_V1]);
        assert_eq!(resp.rejection, None);
        resp.visit_id
    }

    fn walk(&mut self, galaxy: &str, visit_id: u64, waypoints: &[Transform]) {
        for &target in waypoints {
            self.wait(2.0);
            let deliveries = self
                .manager
                .move_visitor(
                    galaxy,
                    visit_id,
                    MoveIntent {
                        client_seq: 1,
                        target: Some(target),
                        speed: 5.0,
                    },
                    self.now,
                )
                .unwrap();
            assert!(
                !deliveries
                    .iter()
                    .any(|d| matches!(d.payload, Payload::MoveCorrection(_))),
                "waypoint {target:?} was rejected: {deliveries:?}"
            );
        }
    }
}

#[test]
fn spatial_chat_filters_by_range_groups_recipients_and_sets_origin_attribution() {
    let mut cfg = space("cantina");
    cfg.spatial_chat_range = 5.0;
    let mut core = Core::hosting([cfg]);

    let han = core.enter("resto", "han", "cantina");
    let chewie = core.enter("resto", "chewie", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");
    let bossk = core.enter("source", "bossk", "cantina");

    // Walk Bossk far into the cantina (from (0,-3) to (0,10): 13m away > 5.0m range).
    core.walk(
        "source",
        bossk,
        &[
            at(FOYER, 0.0, -0.5),
            at(CANTINA, 0.0, 2.5),
            at(CANTINA, 4.0, 4.5),
            at(CANTINA, 4.0, 10.0),
        ],
    );
    // Keep Greedo close (2.5m from spawn at (0,-3) -> (0,-0.5)).
    core.walk("source", greedo, &[at(FOYER, 0.0, -0.5)]);

    // Adapter tries to spoof sender_origin_galaxy_id and recipient_visit_ids; core overwrites both.
    let deliveries = core
        .manager
        .spatial_chat(
            "resto",
            han,
            SpatialChat {
                text: "Never tell me the odds.".into(),
                sender_origin_galaxy_id: "spoofed".into(),
                recipient_visit_ids: vec![999],
            },
        )
        .unwrap();

    assert_eq!(
        deliveries,
        [
            to(
                "resto",
                han,
                SpatialChat {
                    text: "Never tell me the odds.".into(),
                    sender_origin_galaxy_id: "resto".into(),
                    recipient_visit_ids: vec![chewie],
                }
            ),
            to(
                "source",
                han,
                SpatialChat {
                    text: "Never tell me the odds.".into(),
                    sender_origin_galaxy_id: "resto".into(),
                    recipient_visit_ids: vec![greedo],
                }
            ),
        ]
    );

    // Ownership check: another Origin Galaxy cannot speak for Han.
    let err = core
        .manager
        .spatial_chat(
            "source",
            han,
            SpatialChat {
                text: "hijack".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnknownVisit);
}

#[test]
fn emotes_filter_by_range_and_preserve_in_space_targets() {
    let mut cfg = space("cantina");
    cfg.spatial_chat_range = 4.0;
    let mut core = Core::hosting([cfg, space("starport")]);

    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");
    let bossk = core.enter("source", "bossk", "cantina");
    let lando_elsewhere = core.enter("source", "lando", "starport");

    // Move Bossk out of 4m range.
    core.walk(
        "source",
        bossk,
        &[at(FOYER, 0.0, -0.5), at(CANTINA, 0.0, 2.5)],
    );

    let deliveries = core
        .manager
        .emote_action(
            "resto",
            han,
            EmoteAction {
                emote: "wave".into(),
                target_visit_id: greedo,
                recipient_visit_ids: vec![],
            },
        )
        .unwrap();
    assert_eq!(
        deliveries,
        [to(
            "source",
            han,
            EmoteAction {
                emote: "wave".into(),
                target_visit_id: greedo,
                recipient_visit_ids: vec![greedo],
            }
        )]
    );

    // Cross-space target_visit_id is cleared to 0.
    let deliveries = core
        .manager
        .emote_action(
            "resto",
            han,
            EmoteAction {
                emote: "nod".into(),
                target_visit_id: lando_elsewhere,
                recipient_visit_ids: vec![],
            },
        )
        .unwrap();
    assert_eq!(
        deliveries,
        [to(
            "source",
            han,
            EmoteAction {
                emote: "nod".into(),
                target_visit_id: 0,
                recipient_visit_ids: vec![greedo],
            }
        )]
    );

    // Blank emote is rejected.
    let err = core
        .manager
        .emote_action(
            "resto",
            han,
            EmoteAction {
                emote: "   ".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);
}

#[test]
fn posture_change_updates_authoritative_state_and_shows_it_to_peers() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");

    let deliveries = core
        .manager
        .posture_change(
            "resto",
            han,
            PostureChange {
                posture: Posture::Sitting.into(),
                // Ignored, like on every frame from an Origin Adapter.
                recipient_visit_ids: vec![999],
            },
        )
        .unwrap();
    assert_eq!(
        deliveries,
        [to(
            "source",
            han,
            PostureChange {
                posture: Posture::Sitting.into(),
                recipient_visit_ids: vec![greedo],
            }
        )]
    );

    // A new arrival sees Han's updated authoritative posture in the snapshot.
    let arrival = core.enter_with_caps("late", "lando", "cantina", &[SYS_SPATIAL_V1]);
    let han_snapshot = arrival
        .visitors
        .iter()
        .find(|v| v.visit_id == han)
        .expect("han in snapshot");
    assert_eq!(han_snapshot.posture(), Posture::Sitting);

    // Unspecified posture is rejected.
    let err = core
        .manager
        .posture_change(
            "resto",
            han,
            PostureChange {
                posture: Posture::Unspecified.into(),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);
}

#[test]
fn built_in_directory_info_and_search_suis_round_trip_cleanly() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");

    // 1. `/directory` via spatial chat opens a ListBox privately to Han (not broadcast).
    let open_dir = core
        .manager
        .spatial_chat(
            "resto",
            han,
            SpatialChat {
                text: "/directory".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(open_dir.len(), 1);
    assert_eq!(open_dir[0].origin_galaxy_id, "resto");
    assert_eq!(open_dir[0].visit_id, han);
    let Payload::SuiOpen(list_sui) = &open_dir[0].payload else {
        panic!("expected SuiOpen, got {:?}", open_dir[0].payload);
    };
    assert_eq!(list_sui.kind(), SuiKind::ListBox);
    assert_eq!(
        list_sui.items,
        vec!["han of resto (resto)", "greedo of source (source)"]
    );

    // Selecting Greedo (index 1) closes the list box and opens a MessageBox with visitor details.
    let inspect = core
        .manager
        .sui_response(
            "resto",
            han,
            SuiResponse {
                sui_id: list_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: Some(1),
                input_text: String::new(),
            },
        )
        .unwrap()
        .deliveries;
    assert_eq!(inspect.len(), 2);
    assert_eq!(
        inspect[0],
        to(
            "resto",
            han,
            SuiClose {
                sui_id: list_sui.sui_id
            }
        )
    );
    let Payload::SuiOpen(info_sui) = &inspect[1].payload else {
        panic!("expected follow-up SuiOpen, got {:?}", inspect[1].payload);
    };
    assert_eq!(info_sui.kind(), SuiKind::MessageBox);
    assert!(info_sui.prompt.contains("greedo of source"));
    assert!(info_sui.prompt.contains("Origin Galaxy: source"));

    // Replying to an already-closed SUI ID is rejected.
    let stale = core
        .manager
        .sui_response(
            "resto",
            han,
            SuiResponse {
                sui_id: list_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: String::new(),
            },
        )
        .unwrap_err();
    assert_eq!(stale.code(), ErrorCode::UnexpectedPayload);

    // Another visitor cannot respond to Han's active SUI ID.
    let wrong_owner = core
        .manager
        .sui_response(
            "source",
            greedo,
            SuiResponse {
                sui_id: info_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: String::new(),
            },
        )
        .unwrap_err();
    assert_eq!(wrong_owner.code(), ErrorCode::UnexpectedPayload);

    // Closing Han's VisitorInfo MessageBox emits SuiClose.
    let closed = core
        .manager
        .sui_response(
            "resto",
            han,
            SuiResponse {
                sui_id: info_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: String::new(),
            },
        )
        .unwrap()
        .deliveries;
    assert_eq!(
        closed,
        [to(
            "resto",
            han,
            SuiClose {
                sui_id: info_sui.sui_id
            }
        )]
    );

    // 2. `/search` opens an InputBox, filters visitors on submit, and rejects over-length input.
    let open_search = core
        .manager
        .spatial_chat(
            "resto",
            han,
            SpatialChat {
                text: "/search".into(),
                ..Default::default()
            },
        )
        .unwrap();
    let Payload::SuiOpen(search_sui) = &open_search[0].payload else {
        panic!("expected InputBox SuiOpen");
    };
    assert_eq!(search_sui.kind(), SuiKind::InputBox);

    let too_long = core
        .manager
        .sui_response(
            "resto",
            han,
            SuiResponse {
                sui_id: search_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: "x".repeat(search_sui.max_input_length as usize + 1),
            },
        )
        .unwrap_err();
    assert_eq!(too_long.code(), ErrorCode::UnexpectedPayload);

    let search_res = core
        .manager
        .sui_response(
            "resto",
            han,
            SuiResponse {
                sui_id: search_sui.sui_id,
                button: SuiButton::Ok.into(),
                selected_index: None,
                input_text: "source".into(),
            },
        )
        .unwrap()
        .deliveries;
    assert_eq!(search_res.len(), 2);
    assert_eq!(
        search_res[0],
        to(
            "resto",
            han,
            SuiClose {
                sui_id: search_sui.sui_id
            }
        )
    );
    let Payload::SuiOpen(filtered) = &search_res[1].payload else {
        panic!("expected filtered ListBox");
    };
    assert_eq!(filtered.kind(), SuiKind::ListBox);
    assert_eq!(filtered.items, vec!["greedo of source (source)"]);

    // 3. `/info` opens a Space Info MessageBox, and generic open_sui/close_sui work too.
    let info = core.manager.open_space_info_sui("source", greedo).unwrap();
    let Payload::SuiOpen(space_info) = &info[0].payload else {
        panic!("expected SpaceInfo MessageBox");
    };
    assert_eq!(space_info.kind(), SuiKind::MessageBox);
    assert!(space_info.prompt.contains("classic/tatooine_cantina_s01"));

    let (custom_id, opened) = core
        .manager
        .open_sui(
            "source",
            greedo,
            SuiPrompt::MessageBox {
                title: "Notice".into(),
                prompt: "Hello!".into(),
                ok_label: "OK".into(),
                cancel_label: String::new(),
            },
        )
        .unwrap();
    assert_eq!(
        opened,
        [to(
            "source",
            greedo,
            SuiOpen {
                sui_id: custom_id,
                kind: SuiKind::MessageBox.into(),
                title: "Notice".into(),
                prompt: "Hello!".into(),
                items: vec![],
                max_input_length: 0,
                ok_label: "OK".into(),
                cancel_label: String::new(),
            }
        )]
    );
    assert_eq!(
        core.manager.close_sui("source", greedo, custom_id).unwrap(),
        [to("source", greedo, SuiClose { sui_id: custom_id })]
    );
}

#[test]
fn posture_changes_reach_only_visitors_in_range() {
    let mut cfg = space("cantina");
    cfg.spatial_chat_range = 4.0;
    let mut core = Core::hosting([cfg]);
    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");
    let bossk = core.enter("far", "bossk", "cantina");
    core.walk("far", bossk, &[at(FOYER, 0.0, -0.5), at(CANTINA, 0.0, 2.5)]);
    let sitting = posture(Posture::Sitting, &[]);

    let from_han = core
        .manager
        .posture_change("resto", han, sitting.clone())
        .unwrap();
    let from_bossk = core.manager.posture_change("far", bossk, sitting).unwrap();

    assert_eq!(
        from_han,
        [to("source", han, posture(Posture::Sitting, &[greedo]))]
    );
    assert_eq!(from_bossk, []);
}

fn posture(posture: Posture, recipients: &[u64]) -> PostureChange {
    PostureChange {
        posture: posture.into(),
        recipient_visit_ids: recipients.into(),
    }
}

#[test]
fn visitors_that_come_into_range_learn_the_postures_they_missed() {
    let mut cfg = space("cantina");
    cfg.spatial_chat_range = 4.0;
    let mut core = Core::hosting([cfg]);
    let han = core.enter("resto", "han", "cantina");
    let chewie = core.enter("resto", "chewie", "cantina");
    let bossk = core.enter("source", "bossk", "cantina");
    let take = |core: &mut Core, galaxy: &str, visit_id, taken| {
        let change = posture(taken, &[]);
        core.manager
            .posture_change(galaxy, visit_id, change)
            .unwrap()
    };
    // Moves Bossk and returns the postures that are told on the way.
    let go = |core: &mut Core, target: Transform| -> Vec<Delivery> {
        core.wait(2.0);
        let intent = MoveIntent {
            client_seq: 1,
            target: Some(target),
            speed: 5.0,
        };
        let moved = core
            .manager
            .move_visitor("source", bossk, intent, core.now)
            .unwrap();
        assert!(matches!(moved[0].payload, Payload::MoveAck(_)), "{moved:?}");
        assert!(
            matches!(moved[1].payload, Payload::VisitorTransform(_)),
            "{moved:?}"
        );
        moved
            .into_iter()
            .filter(|delivery| matches!(delivery.payload, Payload::PostureChange(_)))
            .collect()
    };
    let (threshold, away) = (at(CANTINA, 0.0, 0.2), at(CANTINA, 0.0, 2.5));

    // Everyone in range knows everything, so leaving and coming back is not worth a word.
    let told = take(&mut core, "resto", han, Posture::Crouched);
    assert_eq!(
        told,
        [
            to("resto", han, posture(Posture::Crouched, &[chewie])),
            to("source", han, posture(Posture::Crouched, &[bossk])),
        ]
    );
    for target in [at(FOYER, 0.0, -0.5), threshold, away, threshold, away] {
        assert_eq!(go(&mut core, target), []);
    }

    // Both sides change while apart. Each then learns the latest posture of the other, once.
    take(&mut core, "resto", han, Posture::Prone);
    let told = take(&mut core, "resto", han, Posture::Sitting);
    assert_eq!(
        told,
        [to("resto", han, posture(Posture::Sitting, &[chewie]))]
    );
    assert_eq!(take(&mut core, "source", bossk, Posture::Crouched), []);
    assert_eq!(
        go(&mut core, threshold),
        [
            to("resto", bossk, posture(Posture::Crouched, &[han, chewie])),
            to("source", han, posture(Posture::Sitting, &[bossk])),
        ]
    );
    assert_eq!(go(&mut core, at(FOYER, 0.0, -0.5)), []);

    // The default posture is news too, to someone who saw another one before.
    go(&mut core, threshold);
    go(&mut core, away);
    take(&mut core, "resto", han, Posture::Standing);
    assert_eq!(
        go(&mut core, threshold),
        [to("source", han, posture(Posture::Standing, &[bossk]))]
    );

    // Nobody is told about a visitor that has left.
    go(&mut core, away);
    take(&mut core, "resto", han, Posture::Sitting);
    core.manager.leave_space("resto", han).unwrap();
    assert_eq!(go(&mut core, threshold), []);
}

#[test]
fn an_admitted_visitor_is_told_which_asset_packs_the_space_admits() {
    let mut cfg = space("cantina");
    let modules = [
        "sg.shared.assets.classic_base.v1",
        "sg.shared.assets.armor.v1",
    ];
    cfg.requirements =
        SpaceRequirements::new([SYS_SPATIAL_V1], modules.map(AssetPackRequirement::local));
    let mut core = Core::hosting([cfg]);
    let mut enter = |installed: &[&str]| {
        let adapter = GalaxySupport::new([SYS_SPATIAL_V1], installed.iter().copied());
        let request = request("resto", "han", "cantina");
        let answer = core
            .manager
            .enter_space("resto", &adapter, 1, request, core.now);
        match &answer[0].payload {
            Payload::EnterSpaceResp(response) => response.clone(),
            other => panic!("expected EnterSpaceResp, got {other:?}"),
        }
    };
    // The space decides, not what else the adapter has.
    let admitted = enter(&[modules[0], modules[1], "sg.shared.assets.robes.v1"]);
    assert_eq!(admitted.rejection, None);
    assert_eq!(admitted.asset_packs, modules);

    let refused = enter(&modules[..1]);
    assert!(refused.rejection.is_some());
    assert_eq!(refused.asset_packs, [""; 0]);
}

fn notice(title: &str) -> SuiPrompt {
    SuiPrompt::MessageBox {
        title: title.into(),
        prompt: String::new(),
        ok_label: "OK".into(),
        cancel_label: String::new(),
    }
}

/// The ids of the windows that deliveries withdraw and open, in that order.
fn sui_changes(deliveries: &[Delivery]) -> (Vec<u32>, Vec<u32>) {
    let (mut closed, mut opened) = (Vec::new(), Vec::new());
    for delivery in deliveries {
        match &delivery.payload {
            Payload::SuiClose(close) => {
                assert!(opened.is_empty(), "withdraw before opening: {deliveries:?}");
                closed.push(close.sui_id);
            }
            Payload::SuiOpen(open) => opened.push(open.sui_id),
            other => panic!("expected a SUI payload, got {other:?}"),
        }
    }
    (closed, opened)
}

#[test]
fn a_built_in_dialog_replaces_the_one_already_open() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");
    let (custom, _) = core.manager.open_sui("resto", han, notice("Kept")).unwrap();
    let greedos = core.manager.open_directory_sui("source", greedo).unwrap();
    let (_, greedos) = sui_changes(&greedos);

    let mut previous = vec![];
    for command in ["/directory", "/info", "/search"].iter().cycle().take(30) {
        let chat = SpatialChat {
            text: (*command).into(),
            ..Default::default()
        };
        let deliveries = core.manager.spatial_chat("resto", han, chat).unwrap();
        let (closed, opened) = sui_changes(&deliveries);
        assert_eq!(closed, previous, "{command}");
        assert_eq!(opened.len(), 1, "{command}");
        previous = opened;
    }

    // Neither the host's window nor another visitor's dialog was touched.
    assert!(core.manager.close_sui("resto", han, custom).is_ok());
    assert!(core.manager.close_sui("source", greedo, greedos[0]).is_ok());
}

#[test]
fn a_window_that_no_message_to_a_game_server_can_hold_is_refused_before_it_opens() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let list = |row: &str| SuiPrompt::ListBox {
        title: "Rows".into(),
        prompt: String::new(),
        items: vec![row.to_owned(); 256],
        ok_label: "OK".into(),
        cancel_label: "Cancel".into(),
    };
    // Each row is short enough. As JSON, quotes take up twice as much, and other characters more.
    for row in ["x".repeat(256), "\"".repeat(128), "\u{1}".repeat(64)] {
        for _ in 0..=MAX_ACTIVE_SUIS_PER_VISIT {
            let refused = core.manager.open_window("cantina", han, list(&row));
            assert_eq!(refused.unwrap_err().code(), ErrorCode::UnexpectedPayload);
        }
    }
    // None of them counts as open.
    for _ in 0..MAX_ACTIVE_SUIS_PER_VISIT {
        let opened = core
            .manager
            .open_window("cantina", han, list(&"x".repeat(200)));
        assert!(opened.is_ok());
    }
}

#[test]
fn a_visit_has_a_bounded_number_of_open_windows() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let (_, directory) = sui_changes(&core.manager.open_directory_sui("resto", han).unwrap());
    let mut custom = Vec::new();
    for _ in 1..MAX_ACTIVE_SUIS_PER_VISIT {
        let (sui_id, _) = core
            .manager
            .open_sui("resto", han, notice("Notice"))
            .unwrap();
        custom.push(sui_id);
    }

    let refused = core
        .manager
        .open_sui("resto", han, notice("One more"))
        .unwrap_err();
    assert_eq!(refused.code(), ErrorCode::UnexpectedPayload);
    // Replacing a built-in dialog needs no extra room.
    let (closed, info) = sui_changes(&core.manager.open_space_info_sui("resto", han).unwrap());
    assert_eq!(closed, directory);

    // With only host windows open, there is nothing a built-in dialog may replace.
    core.manager.close_sui("resto", han, info[0]).unwrap();
    core.manager.open_sui("resto", han, notice("Last")).unwrap();
    assert!(core.manager.open_directory_sui("resto", han).is_err());
    core.manager.close_sui("resto", han, custom[0]).unwrap();
    assert!(core.manager.open_directory_sui("resto", han).is_ok());
}

#[test]
fn answers_to_custom_windows_are_returned_to_the_host() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let list = SuiPrompt::ListBox {
        title: "Jukebox".into(),
        prompt: "Pick a song".into(),
        items: vec!["Lapti Nek".into(), "Jedi Rocks".into()],
        ok_label: "Play".into(),
        cancel_label: "Close".into(),
    };
    let input = SuiPrompt::InputBox {
        title: "Request".into(),
        prompt: "Name a song".into(),
        max_input_length: 20,
        ok_label: "Ask".into(),
        cancel_label: "Close".into(),
    };

    for (prompt, button, selected_row, input_text) in [
        (list.clone(), SuiButton::Ok, Some(1), ""),
        (list, SuiButton::Cancel, None, ""),
        (input, SuiButton::Ok, None, "Mad About Me"),
    ] {
        let (sui_id, _) = core.manager.open_sui("resto", han, prompt).unwrap();
        let answer = SuiResponse {
            sui_id,
            button: button.into(),
            selected_index: selected_row,
            input_text: input_text.into(),
        };

        let outcome = core
            .manager
            .sui_response("resto", han, answer.clone())
            .unwrap();

        assert_eq!(outcome.deliveries, [to("resto", han, SuiClose { sui_id })]);
        assert_eq!(
            outcome.custom_event,
            Some(CustomSuiEvent {
                visit_id: han,
                sui_id,
                button,
                selected_row,
                input_text: input_text.into(),
                runner_window: None,
            })
        );
        // A window is answered once.
        assert!(core.manager.sui_response("resto", han, answer).is_err());
    }

    // Built-in dialogs are the Shared Core's own business.
    let (_, info) = sui_changes(&core.manager.open_space_info_sui("resto", han).unwrap());
    let answer = SuiResponse {
        sui_id: info[0],
        button: SuiButton::Ok.into(),
        ..Default::default()
    };
    let outcome = core.manager.sui_response("resto", han, answer).unwrap();
    assert_eq!(outcome.custom_event, None);
}

#[test]
fn moderation_is_moderator_only_and_keyed_by_origin_and_character() {
    let mut cantina = space("cantina");
    cantina
        .moderators
        .insert(CharacterRef::new("resto", "mod_1"));
    let mut core = Core::hosting([cantina, space("starport")]);

    let moderator = core.enter("resto", "mod_1", "cantina");
    // Same canonical_character_id on a DIFFERENT Origin Galaxy must NOT have moderator rights!
    let impostor = core.enter("source", "mod_1", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");

    // Non-moderator rejected.
    let err = core
        .manager
        .moderate(
            "source",
            greedo,
            ModerationCommand {
                action: ModerationAction::Mute.into(),
                target_visit_id: moderator,
                reason: "nope".into(),
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotAuthorized);

    // Same character ID from different galaxy rejected.
    let err = core
        .manager
        .moderate(
            "source",
            impostor,
            ModerationCommand {
                action: ModerationAction::Mute.into(),
                target_visit_id: greedo,
                reason: "impostor".into(),
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotAuthorized);

    // Moderator in cantina cannot moderate a visit in starport.
    let starport_visitor = core.enter("source", "lando", "starport");
    let err = core
        .manager
        .moderate(
            "resto",
            moderator,
            ModerationCommand {
                action: ModerationAction::Kick.into(),
                target_visit_id: starport_visitor,
                reason: "wrong space".into(),
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnknownVisit);
}

#[test]
fn mute_unmute_kick_and_space_scoped_ban_enforce_boundaries() {
    let mut cantina = space("cantina");
    cantina
        .moderators
        .insert(CharacterRef::new("resto", "mod_1"));
    let mut core = Core::hosting([cantina, space("starport")]);

    let mod_v = core.enter("resto", "mod_1", "cantina");
    let greedo_1 = core.enter("source", "greedo", "cantina");
    let greedo_2 = core.enter("source", "greedo", "cantina");
    let bystander = core.enter("resto", "han", "cantina");
    // Same character ID on another Origin Galaxy in the SAME space.
    let resto_greedo = core.enter("resto", "greedo", "cantina");

    // 1. MUTE silences BOTH visits of (source, greedo) for chat & emotes, but NOT (resto, greedo).
    let mute_deliveries = core
        .manager
        .moderate(
            "resto",
            mod_v,
            ModerationCommand {
                action: ModerationAction::Mute.into(),
                target_visit_id: greedo_1,
                reason: "spam".into(),
            },
        )
        .unwrap();
    assert_eq!(mute_deliveries, []);

    for muted_visit in [greedo_1, greedo_2] {
        assert_eq!(
            core.manager
                .spatial_chat(
                    "source",
                    muted_visit,
                    SpatialChat {
                        text: "buy credits".into(),
                        ..Default::default()
                    }
                )
                .unwrap(),
            []
        );
        assert_eq!(
            core.manager
                .emote_action(
                    "source",
                    muted_visit,
                    EmoteAction {
                        emote: "taunt".into(),
                        ..Default::default()
                    }
                )
                .unwrap(),
            []
        );
    }

    // (resto, greedo) is a different CharacterRef and is NOT muted.
    let unmuted_other = core
        .manager
        .spatial_chat(
            "resto",
            resto_greedo,
            SpatialChat {
                text: "I am the other greedo".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!unmuted_other.is_empty());

    // UNMUTE restores chat immediately.
    core.manager
        .moderate(
            "resto",
            mod_v,
            ModerationCommand {
                action: ModerationAction::Unmute.into(),
                target_visit_id: greedo_1,
                reason: "behave".into(),
            },
        )
        .unwrap();
    let after_unmute = core
        .manager
        .spatial_chat(
            "source",
            greedo_2,
            SpatialChat {
                text: "sorry".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!after_unmute.is_empty());

    // 2. KICK removes all active visits of (source, greedo) and notifies peers, allowing re-entry.
    let kick_deliveries = core
        .manager
        .moderate(
            "resto",
            mod_v,
            ModerationCommand {
                action: ModerationAction::Kick.into(),
                target_visit_id: greedo_1,
                reason: "cool off".into(),
            },
        )
        .unwrap();
    assert_eq!(
        kick_deliveries,
        [
            to(
                "source",
                greedo_1,
                VisitorKicked {
                    reason: "cool off".into(),
                    banned_from_space: false,
                }
            ),
            to(
                "source",
                greedo_2,
                VisitorKicked {
                    reason: "cool off".into(),
                    banned_from_space: false,
                }
            ),
            to(
                "resto",
                greedo_1,
                VisitorLeft {
                    space_id: "cantina".into(),
                    reason: LeaveReason::Kicked.into(),
                }
            ),
            to(
                "resto",
                greedo_2,
                VisitorLeft {
                    space_id: "cantina".into(),
                    reason: LeaveReason::Kicked.into(),
                }
            ),
        ]
    );
    // Kicked visits are gone.
    assert_eq!(
        core.manager
            .leave_space("source", greedo_1)
            .unwrap_err()
            .code(),
        ErrorCode::UnknownVisit
    );
    assert_eq!(
        core.manager
            .leave_space("source", greedo_2)
            .unwrap_err()
            .code(),
        ErrorCode::UnknownVisit
    );

    // Greedo can re-enter after a kick.
    let greedo_re = core.enter("source", "greedo", "cantina");
    let greedo_re_2 = core.enter("source", "greedo", "cantina");
    let _ = bystander;

    // 3. BAN_FROM_SPACE kicks ALL active visits of (source, greedo) with banned_from_space = true.
    let ban_deliveries = core
        .manager
        .moderate(
            "resto",
            mod_v,
            ModerationCommand {
                action: ModerationAction::BanFromSpace.into(),
                target_visit_id: greedo_re,
                reason: "griefing".into(),
            },
        )
        .unwrap();
    assert_eq!(
        ban_deliveries,
        [
            to(
                "source",
                greedo_re,
                VisitorKicked {
                    reason: "griefing".into(),
                    banned_from_space: true,
                }
            ),
            to(
                "source",
                greedo_re_2,
                VisitorKicked {
                    reason: "griefing".into(),
                    banned_from_space: true,
                }
            ),
            to(
                "resto",
                greedo_re,
                VisitorLeft {
                    space_id: "cantina".into(),
                    reason: LeaveReason::Kicked.into(),
                }
            ),
            to(
                "resto",
                greedo_re_2,
                VisitorLeft {
                    space_id: "cantina".into(),
                    reason: LeaveReason::Kicked.into(),
                }
            ),
        ]
    );

    // Future entry into cantina is refused with BannedFromSpace.
    let refused = core.enter_with_caps("source", "greedo", "cantina", &[SYS_SPATIAL_V1]);
    assert_eq!(
        refused.rejection.as_ref().unwrap().code(),
        ErrorCode::BannedFromSpace
    );

    // Same character CAN still enter starport!
    let starport_visit = core.enter("source", "greedo", "starport");
    assert_ne!(starport_visit, 0);

    // Different Origin Galaxy with the SAME canonical_character_id CAN still enter cantina!
    let resto_greedo_2 = core.enter("resto", "greedo", "cantina");
    assert_ne!(resto_greedo_2, 0);
}

#[test]
fn module_frames_are_routed_only_for_required_modules() {
    let mut cantina = space("cantina");
    cantina
        .requirements
        .requires
        .insert(SYS_ENTERTAIN_V1.into());
    let mut core = Core::hosting([cantina]);

    let caps = &[SYS_SPATIAL_V1, SYS_ENTERTAIN_V1];
    let han = core
        .enter_with_caps("resto", "han", "cantina", caps)
        .visit_id;
    core.enter_with_caps("source", "greedo", "cantina", caps);

    let frame = ModuleFrame {
        module_id: SYS_ENTERTAIN_V1.into(),
        message_type: 7,
        payload: vec![1, 2, 3, 4],
    };
    let deliveries = core
        .manager
        .module_frame("resto", han, frame.clone())
        .unwrap();
    assert_eq!(deliveries, [to("source", han, frame)]);

    // A module that the space does not require is rejected cleanly.
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mail.v1".into(),
                message_type: 1,
                payload: vec![9],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ModuleNotDeclared);
}

#[test]
fn hosting_rejects_invalid_spatial_chat_range() {
    let mut core = Core::hosting([]);
    for range in [0.0, -5.0, f32::NAN, f32::INFINITY] {
        let mut cfg = space("broken");
        cfg.spatial_chat_range = range;
        assert_eq!(
            core.manager.host(cfg),
            Err(HostError::InvalidSpatialRange("broken".into()))
        );
    }
}
