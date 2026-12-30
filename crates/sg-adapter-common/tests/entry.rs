use sg_adapter_common::entry::{
    CharacterLifecycleState, EntryController, EntryError, EntryMode, EntryRequest, ExitReason,
    InWorldGuardState, ReturnCheckpoint,
};
use sg_proto::VisitorKicked;

fn sample_checkpoint() -> ReturnCheckpoint {
    ReturnCheckpoint::indoor("tatooine", 4200017, [12.5, 0.25, -8.75], [3480.25, 6.75, -4790.5], 1.5707)
}

#[test]
fn character_select_entry_does_not_park_home_body() {
    let mut controller = EntryController::new();

    let plan = controller
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_select".into(),
            space_id: "cantina-mos-eisley".into(),
            mode: EntryMode::CharacterSelect,
            in_world: None,
        })
        .unwrap();

    assert_eq!(plan.mode, EntryMode::CharacterSelect);
    assert!(!plan.despawn_home_body);
    assert_eq!(plan.saved_checkpoint, None);
    assert_eq!(
        controller.state("resto:ch_select"),
        CharacterLifecycleState::VisitingFromCharacterSelect {
            space_id: "cantina-mos-eisley".into(),
            visit_id: None,
        }
    );

    controller.confirm_visit("resto:ch_select", 101).unwrap();
    assert_eq!(controller.character_for_visit(101), Some("resto:ch_select"));
    assert_eq!(controller.visit_for_character("resto:ch_select"), Some(101));

    let action = controller.handle_leave_space(101).unwrap();
    assert_eq!(action.canonical_character_id, "resto:ch_select");
    assert_eq!(action.mode, EntryMode::CharacterSelect);
    assert_eq!(action.reason, ExitReason::LeaveSpace);
    assert_eq!(action.restore_checkpoint, None);
    assert_eq!(
        controller.state("resto:ch_select"),
        CharacterLifecycleState::AtOrigin
    );
    assert_eq!(controller.active_count(), 0);
}

#[test]
fn in_world_entry_blocks_combat_and_trade_without_parking() {
    let mut controller = EntryController::new();

    // Missing in-world guard state is rejected.
    let err = controller
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_1".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: None,
        })
        .unwrap_err();
    assert_eq!(err, EntryError::MissingInWorldState);
    assert_eq!(controller.state("resto:ch_1"), CharacterLifecycleState::AtOrigin);

    // Combat guard blocks entry.
    let err = controller
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_1".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: true,
                in_trade: false,
                checkpoint: sample_checkpoint(),
            }),
        })
        .unwrap_err();
    assert_eq!(err, EntryError::BlockedByCombat("resto:ch_1".into()));
    assert_eq!(controller.state("resto:ch_1"), CharacterLifecycleState::AtOrigin);
    assert_eq!(controller.checkpoint("resto:ch_1"), None);

    // Trade guard blocks entry.
    let err = controller
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_1".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: true,
                checkpoint: sample_checkpoint(),
            }),
        })
        .unwrap_err();
    assert_eq!(err, EntryError::BlockedByTrade("resto:ch_1".into()));
    assert_eq!(controller.state("resto:ch_1"), CharacterLifecycleState::AtOrigin);
}

#[test]
fn in_world_entry_parks_and_restores_exact_checkpoint_on_leave_and_kick() {
    let mut controller = EntryController::new();
    let cp = sample_checkpoint();

    // 1. LeaveSpace restores exact checkpoint.
    let plan = controller
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_walk".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp.clone(),
            }),
        })
        .unwrap();
    assert!(plan.despawn_home_body);
    assert_eq!(plan.saved_checkpoint.as_ref(), Some(&cp));
    assert_eq!(
        controller.state("resto:ch_walk"),
        CharacterLifecycleState::Parked {
            space_id: "cantina".into(),
            visit_id: None,
            checkpoint: cp.clone(),
        }
    );

    // Duplicate entry while already parked is rejected.
    assert_eq!(
        controller.begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_walk".into(),
            space_id: "cantina".into(),
            mode: EntryMode::CharacterSelect,
            in_world: None,
        }),
        Err(EntryError::AlreadyInSharedSpace("resto:ch_walk".into()))
    );

    controller.confirm_visit("resto:ch_walk", 500).unwrap();
    let leave_action = controller.handle_leave_space(500).unwrap();
    assert_eq!(leave_action.reason, ExitReason::LeaveSpace);
    assert_eq!(leave_action.restore_checkpoint, Some(cp.clone()));
    assert_eq!(controller.state("resto:ch_walk"), CharacterLifecycleState::AtOrigin);

    // 2. VisitorKicked restores exact checkpoint and preserves ban flag.
    controller
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_kick".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp.clone(),
            }),
        })
        .unwrap();
    controller.confirm_visit("resto:ch_kick", 501).unwrap();

    let kicked = VisitorKicked {
        reason: "disruptive spam".into(),
        banned_from_space: true,
    };
    let kick_action = controller.handle_visitor_kicked(501, &kicked).unwrap();
    assert_eq!(
        kick_action.reason,
        ExitReason::VisitorKicked {
            reason: "disruptive spam".into(),
            banned_from_space: true,
        }
    );
    assert_eq!(kick_action.restore_checkpoint, Some(cp));
    assert_eq!(controller.state("resto:ch_kick"), CharacterLifecycleState::AtOrigin);
    assert_eq!(controller.character_for_visit(501), None);
}

#[test]
fn kill_switch_and_core_disconnect_restore_all_active_characters() {
    let mut controller = EntryController::new();
    let cp_a = ReturnCheckpoint::outdoor("naboo", [-4856.0, 6.0, 4162.0], 0.5);
    let cp_b = ReturnCheckpoint::indoor("corellia", 99, [3.0, 1.0, 4.0], [3480.25, 6.75, -4790.5], -2.1);

    // Mix of CharacterSelect, confirmed Parked, and unconfirmed Parked.
    controller
        .begin_entry(EntryRequest {
            canonical_character_id: "src:ch_1".into(),
            space_id: "cantina".into(),
            mode: EntryMode::CharacterSelect,
            in_world: None,
        })
        .unwrap();
    controller.confirm_visit("src:ch_1", 10).unwrap();

    controller
        .begin_entry(EntryRequest {
            canonical_character_id: "src:ch_2".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp_a.clone(),
            }),
        })
        .unwrap();
    controller.confirm_visit("src:ch_2", 11).unwrap();

    controller
        .begin_entry(EntryRequest {
            canonical_character_id: "src:ch_3".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp_b.clone(),
            }),
        })
        .unwrap();

    // Origin kill-switch clears every character and returns exact checkpoints.
    let kill_actions = controller.handle_origin_kill_switch();
    assert_eq!(kill_actions.len(), 3);
    assert_eq!(controller.active_count(), 0);
    assert_eq!(controller.character_for_visit(10), None);
    assert_eq!(controller.character_for_visit(11), None);

    let a1 = kill_actions
        .iter()
        .find(|a| a.canonical_character_id == "src:ch_1")
        .unwrap();
    assert_eq!(a1.reason, ExitReason::OriginKillSwitch);
    assert_eq!(a1.restore_checkpoint, None);

    let a2 = kill_actions
        .iter()
        .find(|a| a.canonical_character_id == "src:ch_2")
        .unwrap();
    assert_eq!(a2.reason, ExitReason::OriginKillSwitch);
    assert_eq!(a2.restore_checkpoint, Some(cp_a.clone()));

    let a3 = kill_actions
        .iter()
        .find(|a| a.canonical_character_id == "src:ch_3")
        .unwrap();
    assert_eq!(a3.reason, ExitReason::OriginKillSwitch);
    assert_eq!(a3.visit_id, None);
    assert_eq!(a3.restore_checkpoint, Some(cp_b));

    // Re-park one character and verify Shared Core crash/disconnect restores it cleanly.
    controller
        .begin_entry(EntryRequest {
            canonical_character_id: "src:ch_2".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp_a.clone(),
            }),
        })
        .unwrap();
    controller.confirm_visit("src:ch_2", 22).unwrap();

    let crash_actions = controller.handle_core_disconnect();
    assert_eq!(crash_actions.len(), 1);
    assert_eq!(crash_actions[0].reason, ExitReason::CoreDisconnected);
    assert_eq!(crash_actions[0].restore_checkpoint, Some(cp_a));
    assert_eq!(controller.state("src:ch_2"), CharacterLifecycleState::AtOrigin);
}

#[test]
fn an_indoor_checkpoint_keeps_the_place_in_the_cell_and_in_the_world() {
    let (local, world) = ([1.0, 2.0, 3.0], [-4856.0, 8.0, 4162.0]);
    let indoor = ReturnCheckpoint::indoor("naboo", 99, local, world, 0.5);
    assert_eq!((indoor.cell_id, indoor.pos, indoor.world_pos), (99, local, world));
    let outdoor = ReturnCheckpoint::outdoor("naboo", world, 0.5);
    assert_eq!((outdoor.cell_id, outdoor.pos, outdoor.world_pos), (0, world, world));
}
