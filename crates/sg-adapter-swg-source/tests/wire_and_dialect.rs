//! Wire-level and dialect verification for SWG Source (`20100225-17:43`) against Restoration (`4.1.0.0`).

use std::collections::BTreeSet;

use sg_adapter_common::content_catalog::classic_templates::*;
use sg_adapter_common::content_catalog::{classic_base_catalog, TemplateKind};
use sg_adapter_common::soe_udp::{swg_crc32, swg_crc32_normalized, swg_op};
use sg_adapter_restoration::dialect::{
    ClientDialect, ClientPermissions, CreatureDetails, ObjectTransform, Restoration,
    SharedCreatureFields, SharedShipFields, SharedTangibleFields, CREATURE_HIT_POINTS, READY_MOOD,
};
use sg_adapter_restoration::presentation::Presenter;
use sg_adapter_restoration::social::{emote_name, social_type};
use sg_adapter_restoration::wire::{
    BaselinesMessage, BuildingShared, BuildingSharedNp, CellShared, CellSharedNp, CmdStartScene,
    Creo1, Creo3, Creo4, Creo6, DeltaVec, GameWire, Package, Play3, Play6, Play8, Play9, Ship3,
    Tano3, Tano6, UpdateTransformMessage, UpdateTransformWithParentMessage, WearableEntry,
    WireError,
};
use sg_adapter_swg_source::{
    check_network_version, InstalledClient, SourceBuildingShared, SourceCreo1, SourceCreo3,
    SourceCreo4, SourceCreo6, SourceShip3, SourceTano3, SourceUpdateTransformMessage,
    SourceUpdateTransformWithParentMessage, SourceWeaponShared, SwgSourceDialect,
    CELL_POSITION_SCALE, NETWORK_VERSION_ID, NUMBER_OF_ATTRIBUTES, SWG_SOURCE_EMOTES,
    WORLD_POSITION_SCALE, YAW_SCALE,
};
use sg_modules::{AssetPackId, ASSETS_CLASSIC_BASE_V1};
use sg_proto::{CharacterShell, WearableSlot};

fn hex(text: &str) -> Vec<u8> {
    let digits: Vec<u32> = text.chars().filter_map(|c| c.to_digit(16)).collect();
    digits
        .chunks_exact(2)
        .map(|pair| (pair[0] << 4 | pair[1]) as u8)
        .collect()
}

#[test]
fn network_version_accepts_only_swg_source_20100225() {
    assert_eq!(SwgSourceDialect::NETWORK_VERSION_ID, "20100225-17:43");
    assert_eq!(check_network_version(NETWORK_VERSION_ID), Ok(()));
    for wrong in ["4.1.0.0", "20100225-17:44", "20050408-18:00", ""] {
        assert_eq!(
            check_network_version(wrong),
            Err(WireError::VersionMismatch {
                expected: "20100225-17:43",
                got: wrong.to_owned(),
            })
        );
    }
}

#[test]
fn start_scene_encodes_eight_fields_including_start_yaw_and_server_epoch() {
    let start = CmdStartScene {
        disable_world_snapshot: true,
        player_oid: 0x0102030405060708,
        scene_name: "terrain/tatooine.trn".into(),
        start_position: [0.0, 0.0, -3.0],
        start_yaw: 1.25,
        player_template: SPECIES_HUMAN_FEMALE.into(),
        time_seconds: 120,
        server_epoch: 1_700_000_000,
    };
    let wire = start.to_message();
    assert_eq!(wire.operand_count, 9, "1 CRC + 8 fields");
    assert_eq!(wire.cmd_crc, swg_op::CMD_START_SCENE);
    let decoded = CmdStartScene::from_message(&wire).unwrap();
    assert_eq!(decoded, start);
}

#[test]
fn client_permissions_end_with_is_admin_only_on_swg_source() {
    let one = |field: usize| ClientPermissions {
        can_login: field == 0,
        can_create_regular_character: field == 1,
        can_create_jedi_character: field == 2,
        can_skip_tutorial: field == 3,
        is_admin: field == 4,
    };
    for field in 0..5 {
        let source = SwgSourceDialect::encode_permissions(&one(field));
        assert_eq!(source.cmd_crc, swg_crc32(b"ClientPermissionsMessage"));
        assert_eq!(source.operand_count, 6, "1 CRC + 5 fields");
        let expected: Vec<u8> = (0..5).map(|index| u8::from(index == field)).collect();
        assert_eq!(source.body, expected);
        assert_eq!(
            SwgSourceDialect::decode_permissions(&source),
            Ok(one(field))
        );

        let restoration = Restoration::encode_permissions(&one(field));
        assert_eq!(restoration.cmd_crc, source.cmd_crc);
        assert_eq!(restoration.operand_count, 5, "1 CRC + 4 fields");
        assert_eq!(restoration.body, expected[..4]);

        // Neither client accepts the other's layout.
        assert!(SwgSourceDialect::decode_permissions(&restoration).is_err());
        assert!(Restoration::decode_permissions(&source).is_err());
    }
}

#[test]
fn both_clients_have_the_classic_templates() {
    for path in [
        SPECIES_HUMAN_MALE,
        SPECIES_HUMAN_FEMALE,
        SPECIES_TWILEK_FEMALE,
        WEARABLE_SHIRT,
        WEARABLE_PANTS,
        WEARABLE_BOOTS,
        WEARABLE_JACKET,
        WEARABLE_ROBE,
    ] {
        // `template` panics if the client's own table lacks the path.
        let crc = swg_crc32_normalized(path);
        assert_eq!(SwgSourceDialect::template(path), crc, "{path}");
        assert_eq!(Restoration::template(path), crc, "{path}");
    }
}

#[test]
fn both_clients_read_the_name_and_looks_of_an_object() {
    fn check<D: ClientDialect>() {
        let lamp = SharedTangibleFields {
            name: "a lamp".into(),
            appearance: "\u{2}\u{1}\u{2}\u{3}\u{FF}\u{3}".into(),
        };
        let tangible = D::tangible_shared_baseline(7, &lamp);
        assert_eq!(D::read_tangible_shared(&tangible).unwrap(), lamp);
        let weapon = D::weapon_shared_baseline(7, &lamp);
        assert_eq!(D::read_weapon_shared(&weapon).unwrap(), lamp);
    }
    check::<Restoration>();
    check::<SwgSourceDialect>();
}

#[test]
fn compressed_transforms_differ_explicitly_from_restoration_float_transforms() {
    let world_transform = ObjectTransform {
        oid: 9,
        cell_oid: None,
        position: [1.25, 2.0, -0.5],
        yaw: -0.5,
        speed: 5.0,
        sequence: 3,
    };

    let source_world = SwgSourceDialect::encode_transform(&world_transform);
    let resto_world = Restoration::encode_transform(&world_transform);

    // Same opcode CRC and operand count, completely different payload width (22 vs 37 bytes).
    assert_eq!(source_world.cmd_crc, swg_crc32(b"UpdateTransformMessage"));
    assert_eq!(source_world.cmd_crc, resto_world.cmd_crc);
    assert_eq!(source_world.operand_count, 10);
    assert_eq!(resto_world.operand_count, 10);
    assert_eq!(source_world.body.len(), 22);
    assert_eq!(resto_world.body.len(), 37);

    // Exact compressed bytes: oid=9, x=5 (1.25*4), y=8 (2.0*4), z=-2 (-0.5*4), seq=3, speed=5,
    // yaw=-8 (-0.5*16), look_at_yaw=0, use_look_at_yaw=0.
    assert_eq!(
        source_world.body,
        hex("0900000000000000 0500 0800 FEFF 03000000 05 F8 00 00")
    );
    let decoded_world = SwgSourceDialect::decode_transform(&source_world)
        .unwrap()
        .unwrap();
    assert_eq!(decoded_world, world_transform);

    // Cross-dialect decode must reject cleanly rather than misinterpreting bytes.
    assert_eq!(
        SourceUpdateTransformMessage::from_message(&resto_world),
        Err(WireError::TrailingBytes(15))
    );
    assert!(matches!(
        UpdateTransformMessage::from_message(&source_world),
        Err(WireError::Truncated { .. })
    ));

    // Cell-local transform uses pos * 8 (30 bytes vs Restoration's 45 bytes).
    let cell_transform = ObjectTransform {
        oid: 9,
        cell_oid: Some(4),
        position: [1.125, 0.5, -2.25],
        yaw: 0.75,
        speed: 6.0,
        sequence: 7,
    };
    let source_cell = SwgSourceDialect::encode_transform(&cell_transform);
    let resto_cell = Restoration::encode_transform(&cell_transform);
    assert_eq!(
        source_cell.cmd_crc,
        swg_crc32(b"UpdateTransformWithParentMessage")
    );
    assert_eq!(source_cell.cmd_crc, resto_cell.cmd_crc);
    assert_eq!(source_cell.operand_count, 11);
    assert_eq!(source_cell.body.len(), 30);
    assert_eq!(resto_cell.body.len(), 45);
    // cell_oid=4, oid=9, x=9 (1.125*8), y=4 (0.5*8), z=-18 (-2.25*8), seq=7, speed=6, yaw=12 (0.75*16),
    // look_at_yaw=0, use_look_at_yaw=0.
    assert_eq!(
        source_cell.body,
        hex("0400000000000000 0900000000000000 0900 0400 EEFF 07000000 06 0C 00 00")
    );
    let decoded_cell = SwgSourceDialect::decode_transform(&source_cell)
        .unwrap()
        .unwrap();
    assert_eq!(decoded_cell, cell_transform);
    assert_eq!(
        SourceUpdateTransformWithParentMessage::from_message(&resto_cell),
        Err(WireError::TrailingBytes(15))
    );
    assert!(matches!(
        UpdateTransformWithParentMessage::from_message(&source_cell),
        Err(WireError::Truncated { .. })
    ));

    // Verify scale constants and look_at_yaw/use_look_at_yaw round-trip.
    assert_eq!(WORLD_POSITION_SCALE, 4.0);
    assert_eq!(CELL_POSITION_SCALE, 8.0);
    assert_eq!(YAW_SCALE, 16.0);
    let explicit = SourceUpdateTransformMessage {
        oid: 42,
        pos_x: -16,
        pos_y: 4,
        pos_z: 20,
        sequence: 11,
        speed: 5,
        yaw: 16,
        look_at_yaw: -4,
        use_look_at_yaw: 1,
    };
    let wire = explicit.to_message();
    assert_eq!(
        SourceUpdateTransformMessage::from_message(&wire).unwrap(),
        explicit
    );
}

#[test]
fn swg_source_baseline_packages_have_exact_field_counts_and_wire_layout() {
    let counts = [
        ("CREO1 (Source)", SourceCreo1::FIELD_COUNT, 4),
        ("CREO3 (Source)", SourceCreo3::FIELD_COUNT, 19),
        ("CREO4 (Source)", SourceCreo4::FIELD_COUNT, 16),
        ("CREO6 (Source)", SourceCreo6::FIELD_COUNT, 35),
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

    // Explicitly contrast divergent package counts against Restoration.
    assert_eq!(Creo1::FIELD_COUNT, 3);
    assert_eq!(SourceCreo1::FIELD_COUNT, 4);
    assert_eq!(Creo4::FIELD_COUNT, 16);
    assert_eq!(SourceCreo4::FIELD_COUNT, 16);
    assert_eq!(Creo6::FIELD_COUNT, 40);
    assert_eq!(SourceCreo6::FIELD_COUNT, 35);

    fn round_trip<P: Package + Default + PartialEq + std::fmt::Debug>() {
        let baseline = P::default().baseline(7);
        let wired = BaselinesMessage::from_message(&baseline.to_message()).unwrap();
        assert_eq!(wired.decode::<P>().unwrap(), P::default());
    }
    round_trip::<SourceCreo1>();
    round_trip::<SourceCreo3>();
    round_trip::<SourceTano3>();
    round_trip::<SourceWeaponShared>();
    round_trip::<SourceBuildingShared>();
    round_trip::<SourceCreo4>();
    round_trip::<SourceCreo6>();

    // Restoration's Creo3 uses 64-bit m_condition, whereas SWG Source uses 32-bit int.
    let resto_creo3 = Creo3::default().baseline(0x42);
    let source_creo3 = SourceCreo3::default().baseline(0x42);
    assert_eq!(resto_creo3.package.len(), source_creo3.package.len() + 4);
    assert!(SwgSourceDialect::read_creature_shared(&resto_creo3).is_err());
    // Ships differ by no more than that, and what changes about them is told by index.
    assert_eq!(SourceShip3::FIELD_COUNT, Ship3::FIELD_COUNT);
    for field in ["hull", "hull_max", "shield_front_max", "shield_back_max"] {
        assert_eq!(SourceShip3::index_of(field), Ship3::index_of(field));
    }
    let fields = SharedShipFields {
        name: "Falcon".into(),
        chassis: 7,
        slots: vec![0, 12],
        ..Default::default()
    };
    let ship = SwgSourceDialect::ship_shared_baseline(0x42, &fields);
    let seen = SwgSourceDialect::read_ship_shared(&ship).unwrap();
    assert_eq!(
        (seen.name, seen.chassis, seen.slots),
        ("Falcon".into(), 7, vec![0, 12])
    );
    assert_eq!(seen.gauges.hull, fields.gauges.hull);
    assert!(ship.decode::<Ship3>().is_err());
    round_trip::<Play3>();
    round_trip::<Play6>();
    round_trip::<Play8>();
    round_trip::<Play9>();

    // Cross-dialect CREO6 mismatch must fail with exact FieldCount error.
    let resto_creo6 = Creo6::default().baseline(1);
    assert_eq!(
        resto_creo6.decode::<SourceCreo6>(),
        Err(WireError::FieldCount {
            what: "SourceCreo6",
            expected: 35,
            got: 40,
        })
    );
    let source_creo6 = SourceCreo6::default().baseline(1);
    assert_eq!(
        source_creo6.decode::<Creo6>(),
        Err(WireError::FieldCount {
            what: "Creo6",
            expected: 40,
            got: 35,
        })
    );
}

#[test]
fn swg_source_dialect_baselines_populate_six_attributes_and_round_trip_wearables() {
    let details = CreatureDetails {
        wearables: vec![
            WearableEntry {
                appearance: String::new(),
                arrangement: 0,
                oid: 0x101,
                template_crc: swg_crc32_normalized(WEARABLE_SHIRT),
                weapon: None,
            },
            WearableEntry {
                appearance: String::new(),
                arrangement: 0,
                oid: 0x102,
                template_crc: swg_crc32_normalized(WEARABLE_BOOTS),
                weapon: None,
            },
        ],
        run_speed: 6.0,
        mood: "npc_sitting_chair".into(),
        weapon: 0,
        ..Default::default()
    };

    let owner = SwgSourceDialect::owner_baselines(0x99, &details);
    assert_eq!(owner.len(), 2);
    let creo1 = owner[0].decode::<SourceCreo1>().unwrap();
    assert_eq!(
        creo1.unmodified_max_attributes,
        DeltaVec(vec![100; NUMBER_OF_ATTRIBUTES])
    );
    let creo4 = owner[1].decode::<SourceCreo4>().unwrap();
    assert_eq!(creo4.run_speed, 6.0);
    assert_eq!(creo4.movement_percent, 1.0);
    assert_eq!(
        creo4.attribute_bonus,
        DeltaVec(vec![0; NUMBER_OF_ATTRIBUTES])
    );

    let observer = SwgSourceDialect::observer_baseline(0x99, &details);
    let creo6 = observer.decode::<SourceCreo6>().unwrap();
    assert_eq!(creo6.attributes, DeltaVec(vec![100; NUMBER_OF_ATTRIBUTES]));
    assert_eq!(
        creo6.max_attributes,
        DeltaVec(vec![100; NUMBER_OF_ATTRIBUTES])
    );
    assert_eq!(creo6.wearables.0, details.wearables);
    assert_eq!(creo6.animation_mood, details.mood);
    assert!(creo6.cover_visibility);
    assert!(creo6.visible_on_map_and_radar);

    let mut read_back = CreatureDetails::default();
    for baseline in owner.iter().chain(std::iter::once(&observer)) {
        SwgSourceDialect::read_creature_baseline(baseline, &mut read_back).unwrap();
    }
    assert_eq!(read_back, details);

    // Ready mood sets `in_combat` with an empty `animation_mood` and round-trips back to READY_MOOD.
    let armed = CreatureDetails {
        mood: READY_MOOD.into(),
        weapon: 0x303,
        ..Default::default()
    };
    let armed_obs = SwgSourceDialect::observer_baseline(0x99, &armed);
    let armed_creo6 = armed_obs.decode::<SourceCreo6>().unwrap();
    assert!(armed_creo6.base.in_combat);
    assert_eq!(armed_creo6.animation_mood, "");
    assert_eq!(armed_creo6.current_weapon, 0x303);
    let mut armed_back = CreatureDetails::default();
    SwgSourceDialect::read_creature_baseline(&armed_obs, &mut armed_back).unwrap();
    assert_eq!(armed_back.mood, READY_MOOD);
    assert_eq!(armed_back.weapon, 0x303);

    // Creature shared baseline populates non-zero max_hit_points so clients draw health bars.
    let shared_msg = SwgSourceDialect::creature_shared_baseline(
        0x99,
        &SharedCreatureFields {
            name: "Han".into(),
            appearance: String::new(),
            posture: 0,
            scale: 1.0,
        },
    );
    let shared_creo3 = shared_msg.decode::<SourceCreo3>().unwrap();
    assert_eq!(shared_creo3.base.max_hit_points, CREATURE_HIT_POINTS);

    // Reject an unrelated baseline package (e.g. Creo3 passed into dialect reader).
    let wrong = Creo3::default().baseline(0x99);
    assert!(SwgSourceDialect::read_creature_baseline(&wrong, &mut read_back).is_err());
}

#[test]
fn swg_source_emote_table_resolves_standard_socials() {
    for (emote, expected) in [
        ("bow", 44),
        ("dance", 86),
        ("uncle", 357),
        ("up", 358),
        ("wave", 363),
    ] {
        assert_eq!(social_type(SWG_SOURCE_EMOTES, emote), Some(expected));
        assert_eq!(emote_name(SWG_SOURCE_EMOTES, expected), Some(emote));
    }
    assert_eq!(social_type(SWG_SOURCE_EMOTES, "undead_claw"), None);
    assert_eq!(social_type(SWG_SOURCE_EMOTES, "undead_crouch"), None);
    assert_eq!(social_type(SWG_SOURCE_EMOTES, "nonexistent_emote"), None);
}

#[test]
fn wearable_filtering_omits_restoration_exclusive_items_without_stripping_classic_outfit() {
    let resto_exclusive = "object/tangible/wearables/robe/shared_robe_restoration_beskar.iff";
    let mut catalog = classic_base_catalog();
    // Register a fork-local wearable in a non-admitted pack to prove both pack & unknown checks.
    catalog.register(
        "source.shared.assets.exclusive.v1",
        "object/tangible/wearables/jacket/shared_jacket_source_custom.iff",
        TemplateKind::Wearable,
    );
    let admitted: BTreeSet<AssetPackId> = [AssetPackId::from(ASSETS_CLASSIC_BASE_V1)].into();
    let presenter = Presenter::new(catalog, admitted, SPECIES_HUMAN_MALE).unwrap();

    let shell = CharacterShell {
        display_name: "Han".into(),
        species_template: SPECIES_TWILEK_FEMALE.into(),
        scale: 0.94,
        wearables: vec![
            WearableSlot {
                asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                template_path: WEARABLE_SHIRT.into(),
                customization_vars: [("/private/index_color_1".into(), 1)].into(),
            },
            WearableSlot {
                asset_pack_id: "resto.shared.assets.mandalorian.v1".into(),
                template_path: resto_exclusive.into(),
                customization_vars: Default::default(),
            },
            WearableSlot {
                asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                template_path: WEARABLE_BOOTS.into(),
                customization_vars: [("/private/index_color_1".into(), 9)].into(),
            },
        ],
        ..Default::default()
    };

    let presented = presenter.present(&shell);
    let paths: Vec<&str> = presented
        .wearables
        .iter()
        .map(|w| w.template_path.as_str())
        .collect();
    assert_eq!(paths, [WEARABLE_SHIRT, WEARABLE_BOOTS]);
    assert_eq!(presented.dropped.len(), 1);
    assert_eq!(presented.dropped[0].template_path, resto_exclusive);
}
