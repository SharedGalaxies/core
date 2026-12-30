//! The `4.1.0.0` game message codec, checked against hand-assembled bytes.

use sg_adapter_common::soe_udp::{swg_crc32, swg_op, GameMessage};
use sg_adapter_restoration::wire::*;

/// Hex to bytes, ignoring whitespace.
fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u32> = text.chars().filter_map(|c| c.to_digit(16)).collect();
    digits
        .chunks_exact(2)
        .map(|pair| (pair[0] << 4 | pair[1]) as u8)
        .collect()
}

#[track_caller]
fn assert_wire<M: GameWire + std::fmt::Debug + PartialEq>(message: &M, operands: u16, body: &str) {
    let encoded = message.to_message();
    assert_eq!(encoded.operand_count, operands, "operand count");
    assert_eq!(encoded.cmd_crc, swg_crc32(M::NAME.as_bytes()));
    assert_eq!(encoded.body, hex(body), "body of {}", M::NAME);
    assert_eq!(&M::from_message(&encoded).unwrap(), message);
}

#[test]
fn only_the_restoration_version_is_accepted() {
    assert_eq!(check_network_version("4.1.0.0"), Ok(()));
    for other in ["20100225-17:43", "4.1.0.1", ""] {
        assert_eq!(
            check_network_version(other),
            Err(WireError::VersionMismatch {
                expected: "4.1.0.0",
                got: other.into(),
            })
        );
    }
}

#[test]
fn client_id_carries_token_and_version() {
    let message = ClientIdMsg {
        game_bits_to_clear: 1,
        token: vec![0xAA, 0xBB],
        version: "4.1.0.0".into(),
    };
    assert_wire(&message, 4, "01000000 02000000 AABB 0700 342E312E302E30");
}

#[test]
fn client_permissions_are_four_booleans() {
    let message = ClientPermissionsMessage {
        can_login: true,
        can_create_regular_character: false,
        can_create_jedi_character: false,
        can_skip_tutorial: true,
    };
    assert_wire(&message, 5, "01 00 00 01");
    let mut longer = message.to_message();
    longer.body.push(0);
    assert_eq!(
        ClientPermissionsMessage::from_message(&longer),
        Err(WireError::TrailingBytes(1))
    );
}

#[test]
fn start_scene_has_eight_fields_with_yaw_and_epoch() {
    let message = CmdStartScene {
        disable_world_snapshot: true,
        player_oid: 0x0102030405060708,
        scene_name: "ab".into(),
        start_position: [1.0, 2.0, -3.0],
        start_yaw: 0.5,
        player_template: "x".into(),
        time_seconds: 10,
        server_epoch: 7,
    };
    assert_wire(
        &message,
        9,
        "01 0807060504030201 0200 6162 0000803F 00000040 000040C0 0000003F 0100 78
         0A00000000000000 07000000",
    );
    assert_eq!(message.to_message().cmd_crc, swg_op::CMD_START_SCENE);
}

#[test]
fn scene_objects_are_created_ended_contained_and_destroyed() {
    let create = SceneCreateObjectByCrc {
        oid: 1,
        rotation: Quat::from_yaw(0.0),
        position: [1.0, 0.0, 0.0],
        template_crc: 0xDEADBEEF,
        hyperspace: false,
    };
    assert_wire(
        &create,
        5,
        "0100000000000000 00000000 00000000 00000000 0000803F
         0000803F 00000000 00000000 EFBEADDE 00",
    );
    assert_wire(&SceneEndBaselines { oid: 2 }, 2, "0200000000000000");
    let contain = UpdateContainmentMessage {
        oid: 1,
        container: 2,
        arrangement: -1,
    };
    assert_wire(&contain, 4, "0100000000000000 0200000000000000 FFFFFFFF");
    let destroy = SceneDestroyObject {
        oid: 1,
        hyperspace: false,
    };
    assert_wire(&destroy, 3, "0100000000000000 00");
}

#[test]
fn transforms_are_full_floats() {
    let update = UpdateTransformMessage {
        oid: 9,
        pos: [1.0, 2.0, 0.5],
        sequence: 3,
        speed: 5.5,
        yaw: -0.5,
        look_at_yaw: 0.0,
        use_look_at_yaw: 1,
    };
    assert_wire(
        &update,
        10,
        "0900000000000000 0000803F 00000040 0000003F 03000000 0000B040 000000BF 00000000 01",
    );
    let inside = UpdateTransformWithParentMessage {
        cell_oid: 4,
        oid: 9,
        pos: [1.0, 2.0, 0.5],
        sequence: 3,
        speed: 5.5,
        yaw: -0.5,
        look_at_yaw: 0.0,
        use_look_at_yaw: 0,
    };
    assert_wire(
        &inside,
        11,
        "0400000000000000 0900000000000000 0000803F 00000040 0000003F 03000000 0000B040
         000000BF 00000000 00",
    );
}

#[test]
fn yaw_survives_the_quaternion() {
    for yaw in [-3.0_f32, -1.5, 0.0, 0.7, 3.1] {
        assert!((Quat::from_yaw(yaw).yaw() - yaw).abs() < 1e-5);
    }
}

#[test]
fn data_transform_uses_0x71_in_the_world_and_0xf1_in_a_cell() {
    let mut transform = DataTransform {
        sync_stamp: 1,
        sequence: 2,
        parent: None,
        rotation: Quat::from_yaw(0.0),
        position: [1.0, 0.0, 0.0],
        speed: 1.0,
        look_at_yaw: 0.0,
        use_look_at_yaw: false,
    };
    let tail =
        "00000000 00000000 00000000 0000803F 0000803F 00000000 00000000 0000803F 00000000 00";
    assert_wire(
        &ObjControllerMessage::from_client(5, ControllerData::Transform(transform)),
        5,
        &format!("23000000 71000000 0500000000000000 00000000 01000000 02000000 {tail}"),
    );
    transform.parent = Some(6);
    assert_wire(
        &ObjControllerMessage::to_client(5, ControllerData::Transform(transform)),
        5,
        &format!(
            "0B000000 F1000000 0500000000000000 00000000 01000000 02000000 0600000000000000 {tail}"
        ),
    );
}

#[test]
fn speech_emotes_and_postures_are_controller_messages() {
    let chat = SpatialChatMessage {
        source: 1,
        target: 0,
        text: "hi".into(),
        flags: 0,
        volume: 100,
        chat_type: 0,
        mood: 0,
        language: 0,
        out_of_band: "".into(),
        source_name: "Ö".into(),
    };
    assert_wire(
        &ObjControllerMessage::to_client(2, ControllerData::SpatialChatReceive(chat)),
        5,
        "0B000000 F4000000 0200000000000000 00000000
         0100000000000000 0000000000000000 02000000 68006900 00000000 6400 0000 0000 00
         00000000 01000000 D600",
    );
    let emote = SocialMessage {
        source: 1,
        target: 3,
        social_type: 365,
        flags: SocialMessage::ANIMATION_AND_TEXT,
    };
    assert_wire(
        &ObjControllerMessage::to_client(2, ControllerData::SocialReceive(emote)),
        5,
        "0B000000 2E010000 0200000000000000 00000000 0100000000000000 0300000000000000
         6D010000 03",
    );
    let sit = ControllerData::SetPosture {
        posture: 8,
        immediate: true,
    };
    assert_wire(
        &ObjControllerMessage::to_client(2, sit),
        5,
        "0B000000 31010000 0200000000000000 00000000 08 01",
    );
}

#[test]
fn client_commands_carry_their_text_parameters() {
    let say = command::spatial_chat("hello  there");
    assert_eq!(say.params.0, "0 0 0 0 0 hello  there");
    assert_eq!(
        command::spatial_chat_text(&say.params.0),
        Some("hello  there")
    );
    let wave = command::social(77, 365);
    assert_eq!(wave.params.0, "77 365 1 1");
    assert_eq!(
        command::social_target_and_type(&wave.params.0),
        Some((77, 365))
    );
    assert_eq!(command::social_target_and_type("wave"), None);
}

#[test]
fn unknown_controller_messages_are_kept() {
    let message = ObjControllerMessage::from_client(
        1,
        ControllerData::Other {
            message: 0x999,
            data: vec![1, 2, 3],
        },
    );
    assert_wire(
        &message,
        5,
        "23000000 99090000 0100000000000000 00000000 010203",
    );
}

#[test]
fn sui_pages_open_answer_and_close() {
    let page = SuiCreatePageMessage {
        page_id: 5,
        page_name: "p".into(),
        commands: vec![SuiCommand::set_property("w", "Text", "a")],
        associated_object: 0,
        associated_location: [0.0; 3],
        max_range: 0.0,
    };
    assert_wire(
        &page,
        2,
        "05000000 0100 70 01000000 03 01000000 01000000 6100 02000000 0100 77 0400 54657874
         0000000000000000 000000000000000000000000 00000000",
    );
    let answer = SuiEventNotification {
        page_id: 5,
        event_index: 1,
        properties: DeltaVec(vec!["2".into()]),
    };
    assert_wire(
        &answer,
        4,
        "05000000 01000000 01000000 00000000 01000000 3200",
    );
    assert_wire(&SuiForceClosePage { page_id: 5 }, 2, "05000000");
}

#[test]
fn packages_have_the_restoration_field_counts() {
    let counts = [
        ("CREO1", Creo1::FIELD_COUNT, 3),
        ("CREO3", Creo3::FIELD_COUNT, 19),
        ("CREO4", Creo4::FIELD_COUNT, 16),
        ("CREO6", Creo6::FIELD_COUNT, 40),
        ("PLAY3", Play3::FIELD_COUNT, 20),
        ("PLAY6", Play6::FIELD_COUNT, 17),
        ("PLAY8", Play8::FIELD_COUNT, 9),
        ("PLAY9", Play9::FIELD_COUNT, 30),
        ("TANO3", Tano3::FIELD_COUNT, 13),
        ("TANO6", Tano6::FIELD_COUNT, 8),
        ("BUIO3", BuildingShared::FIELD_COUNT, 13),
        ("BUIO6", BuildingSharedNp::FIELD_COUNT, 8),
        ("SCLT3", CellShared::FIELD_COUNT, 6),
        ("SCLT6", CellSharedNp::FIELD_COUNT, 4),
    ];
    for (name, got, expected) in counts {
        assert_eq!(got, expected, "{name}");
    }
}

#[test]
fn a_baseline_is_tagged_and_counted() {
    let package = Creo1 {
        bank_balance: 1,
        cash_balance: 2,
        skills: DeltaVec(vec!["ab".into()]),
        ..Default::default()
    };
    assert_wire(
        &package.baseline(7),
        5,
        "0700000000000000 4F455243 01 16000000
         0300 01000000 02000000 01000000 00000000 0200 6162",
    );
}

#[test]
fn creo6_places_wearables_after_the_attributes() {
    let wearable = WearableEntry {
        appearance: String::new(),
        arrangement: 0,
        oid: 0x11,
        template_crc: 0x22334455,
        weapon: None,
    };
    let package = Creo6 {
        wearables: DeltaVec(vec![wearable]),
        pt_team: 0x66,
        ..Default::default()
    };
    let baseline = package.baseline(1);
    assert_eq!(baseline.decode::<Creo6>().unwrap(), package);

    // Inherited fields 0-7, then 8-24 up to the unmodified maximum attributes.
    let before = 2
        + (4 + 2 + 4 + 2)
        + (1 + 8 + 4 + 8 + 8 + 8)
        + (4 + 2 + 4 + 2 + 2 + 8 + 8 + (8 + 2 + 8) + 4 + 8 + 8 + 1 + 4 + 4 + 8 + 8 + 8);
    let entry = hex("01000000 00000000 0000 00000000 1100000000000000 55443322 00");
    assert_eq!(baseline.package[before..before + entry.len()], entry);
    assert_eq!(
        baseline.package[baseline.package.len() - 4..],
        hex("66000000")
    );

    // A weapon wearable carries its WEAO 3 and WEAO 6 baselines inline.
    let weapon = WearableEntry {
        appearance: String::new(),
        arrangement: 4,
        oid: 0x22,
        template_crc: 0x66778899,
        weapon: Some(Box::new([
            WeaponShared::default().baseline(0x22),
            WeaponSharedNp {
                weapon_type: 2,
                ..Default::default()
            }
            .baseline(0x22),
        ])),
    };
    let with_weapon = Creo6 {
        wearables: DeltaVec(vec![weapon]),
        current_weapon: 0x22,
        ..Default::default()
    };
    assert_eq!(
        with_weapon.baseline(1).decode::<Creo6>().unwrap(),
        with_weapon
    );
}

#[test]
fn a_package_with_another_field_count_is_refused() {
    let mut baseline = Creo6::default().baseline(1);
    baseline.package[0] = 35;
    assert_eq!(
        baseline.decode::<Creo6>(),
        Err(WireError::FieldCount {
            what: "Creo6",
            expected: 40,
            got: 35,
        })
    );
    assert!(Creo3::default().baseline(1).decode::<Creo6>().is_err());
}

#[test]
fn every_package_round_trips() {
    fn check<P: Package + Default + PartialEq + std::fmt::Debug>() {
        let baseline = P::default().baseline(3);
        let wired = BaselinesMessage::from_message(&baseline.to_message()).unwrap();
        assert_eq!(wired.decode::<P>().unwrap(), P::default());
    }
    check::<Creo1>();
    check::<Creo3>();
    check::<Creo4>();
    check::<Creo6>();
    check::<Play3>();
    check::<Play6>();
    check::<Play8>();
    check::<Play9>();
    check::<Tano3>();
    check::<Tano6>();
    check::<WeaponShared>();
    check::<WeaponSharedNp>();
    check::<BuildingShared>();
    check::<BuildingSharedNp>();
    check::<CellShared>();
    check::<CellSharedNp>();
}

#[test]
fn a_posture_delta_sets_creo3_field_13() {
    let delta = creature_posture(2, 8);
    assert_wire(
        &delta,
        5,
        "0200000000000000 4F455243 03 05000000 0100 0D00 08",
    );
    assert_eq!(delta.value_of::<Creo3, u8>(Creo3::POSTURE), Some(8));
    assert_eq!(delta.value_of::<Creo6, u8>(Creo3::POSTURE), None);
}

#[test]
fn sounds_and_effects_name_their_file_and_where_they_are() {
    let music = PlayMusicMessage {
        sound: "a.snd".into(),
        source: 2,
        play_type: 0,
        looped: false,
    };
    assert_wire(&music, 5, "0500 612E736E64 0200000000000000 00000000 00");
    let at_object = PlayClientEffectObjectMessage {
        effect: "b.cef".into(),
        hardpoint: String::new(),
        oid: 2,
        label: String::new(),
    };
    assert_wire(&at_object, 5, "0500 622E636566 0000 0200000000000000 0000");
    let at_place = PlayClientEffectLocMessage {
        effect: "b.cef".into(),
        planet: "tat".into(),
        x: 1.0,
        y: 2.0,
        z: -0.5,
        cell: 3,
        terrain_delta: 0.0,
        label: String::new(),
    };
    assert_wire(
        &at_place,
        9,
        "0500 622E636566 0300 746174 0000803F 00000040 000000BF 0300000000000000 00000000 0000",
    );
}

#[test]
fn an_object_is_used_from_its_radial_menu() {
    let menu = ObjectMenu {
        target: 7,
        requestor: 2,
        items: vec![ObjectMenuItem {
            id: 1,
            parent: 0,
            item_type: ObjectMenuItem::USE,
            flags: ObjectMenuItem::ENABLED | ObjectMenuItem::SERVER_NOTIFY,
            label: "Go".into(),
        }],
        sequence: 9,
    };
    let body = "0700000000000000 0200000000000000 01000000 01 00 1500 03 02000000 4700 6F00 09";
    assert_wire(
        &ObjControllerMessage::from_client(2, ControllerData::ObjectMenuRequest(menu.clone())),
        5,
        &format!("23000000 46010000 0200000000000000 00000000 {body}"),
    );
    assert_wire(
        &ObjControllerMessage::to_client(2, ControllerData::ObjectMenuResponse(menu)),
        5,
        &format!("0B000000 47010000 0200000000000000 00000000 {body}"),
    );
    let chosen = ObjectMenuSelectMessage {
        target: 7,
        item_type: ObjectMenuItem::USE,
    };
    assert_wire(&chosen, 3, "0700000000000000 1500");
    assert_wire(
        &ObjControllerMessage::to_client(7, ControllerData::Animate("bow".into())),
        5,
        "0B000000 F2000000 0700000000000000 00000000 0300 626F77",
    );
}

#[test]
fn damaged_messages_are_refused() {
    let good = SceneEndBaselines { oid: 2 }.to_message();
    let with_body = |body: &[u8]| GameMessage::new(2, good.cmd_crc, body.to_vec());
    assert_eq!(
        SceneEndBaselines::from_message(&with_body(&good.body[..7])),
        Err(WireError::Truncated { missing: 1 })
    );
    let longer = [good.body.as_slice(), &[0]].concat();
    assert_eq!(
        SceneEndBaselines::from_message(&with_body(&longer)),
        Err(WireError::TrailingBytes(1))
    );
    assert!(SelectCharacter::from_message(&good).is_err());
    // A huge declared size must not allocate.
    let token = GameMessage::new(4, ClientIdMsg::CRC, hex("00000000 FFFFFFFF"));
    assert!(ClientIdMsg::from_message(&token).is_err());
}

#[test]
fn customization_matches_the_client_format() {
    let vars = [
        ("/private/index_color_1".to_owned(), 0),
        ("/shared_owner/blend_fat".to_owned(), 255),
        ("/shared_owner/index_color_skin".to_owned(), 300),
        ("/unknown/variable".to_owned(), 1),
    ]
    .into();
    let text = encode_customization(&vars);
    // Version 2, which every galaxy's client reads. Three variables: 2 is 0, 5 is 255 and 20 is
    // 300, whose id carries the flag for a two-byte value.
    let expected = "\u{2}\u{3}\u{2}\u{FF}\u{1}\u{5}\u{FF}\u{2}\u{94}\u{2C}\u{1}\u{FF}\u{3}";
    assert_eq!(text, expected);
    let mut known = vars;
    known.remove("/unknown/variable");
    assert_eq!(decode_customization(&text).unwrap(), known);
    assert_eq!(encode_customization(&Default::default()), "");

    // Restoration's added ids need version 3: id, size and value.
    let horns = [("/shared_owner/blend_hornpos".to_owned(), 7)].into();
    let text = encode_customization(&horns);
    assert!(text.starts_with("\u{3}\u{1}") && text.ends_with("\u{1}\u{7}\u{FF}\u{3}"));
    assert_eq!(decode_customization(&text).unwrap(), horns);
    assert!(decode_customization("\u{3}\u{1}").is_err());
}
