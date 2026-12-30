//! Compares the Rust definitions with the reference schema, `proto/sg_proto_v1.proto`, and
//! round-trips every payload.
//!
//! Each message is sampled with all of its fields set. Its Protobuf encoding then reveals the field
//! numbers and wire types, and its JSON encoding the field names, both in declaration order.

use std::collections::{BTreeMap, BTreeSet};

use prost::encoding::{decode_key, skip_field, DecodeContext, WireType};
use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor as SerdeVisitor};
use serde::Serialize;
use sg_proto::*;

const SCHEMA: &str = include_str!("../../../proto/sg_proto_v1.proto");

// ---------------------------------------------------------------------------------------------
// Reference schema

#[derive(Debug, PartialEq)]
struct Field {
    number: u32,
    name: String,
    wire_type: WireType,
}

#[derive(Default)]
struct Schema {
    messages: BTreeMap<String, Vec<Field>>,
    enums: BTreeMap<String, Vec<(String, i32)>>,
}

/// Parses the subset of proto3 the reference schema uses: one declaration per line, and no nested
/// messages.
fn schema() -> Schema {
    let lines: Vec<&str> = SCHEMA
        .lines()
        .map(|line| line.split("//").next().unwrap().trim())
        .collect();
    let enum_names: BTreeSet<&str> = lines
        .iter()
        .filter_map(|line| line.strip_prefix("enum ")?.strip_suffix(" {"))
        .collect();

    let mut schema = Schema::default();
    let mut current = String::new();
    for line in lines {
        let header = line.trim_end_matches('}').trim_end().trim_end_matches(" {");
        if let Some(name) = header.strip_prefix("message ") {
            current = name.to_owned();
            schema.messages.insert(current.clone(), Vec::new());
        } else if let Some(name) = header.strip_prefix("enum ") {
            current = name.to_owned();
            schema.enums.insert(current.clone(), Vec::new());
        } else if let Some((declaration, number)) = line
            .strip_suffix(';')
            .filter(|line| !line.starts_with("syntax"))
            .and_then(|line| line.split_once(" = "))
        {
            if let Some(values) = schema.enums.get_mut(&current) {
                values.push((declaration.to_owned(), number.parse().unwrap()));
            } else {
                let (kind, name) = declaration.rsplit_once(' ').unwrap();
                schema.messages.get_mut(&current).unwrap().push(Field {
                    number: number.parse().unwrap(),
                    name: name.to_owned(),
                    wire_type: wire_type(kind, &enum_names),
                });
            }
        }
    }
    schema
}

fn wire_type(kind: &str, enum_names: &BTreeSet<&str>) -> WireType {
    match kind.trim_start_matches("optional ") {
        "uint32" | "uint64" | "int32" | "bool" => WireType::Varint,
        "float" => WireType::ThirtyTwoBit,
        name if enum_names.contains(name) => WireType::Varint,
        // Strings, bytes, messages, maps and packed repeated scalars.
        _ => WireType::LengthDelimited,
    }
}

// ---------------------------------------------------------------------------------------------
// Rust definitions

fn fields_of<M: prost::Message + Serialize>(message: &M) -> Vec<Field> {
    let names = json_keys(&serde_json::to_string(message).unwrap());
    let wire = message.encode_to_vec();
    let mut keys = Vec::new();
    let mut remaining = wire.as_slice();
    while !remaining.is_empty() {
        let (number, wire_type) = decode_key(&mut remaining).unwrap();
        skip_field(wire_type, number, &mut remaining, DecodeContext::default()).unwrap();
        keys.push((number, wire_type));
    }
    // Elements of a repeated field are written one after another under the same key.
    keys.dedup();
    assert_eq!(
        keys.len(),
        names.len(),
        "sample must set every field: {message:?}"
    );
    names
        .into_iter()
        .zip(keys)
        .map(|(name, (number, wire_type))| Field {
            number,
            name,
            wire_type,
        })
        .collect()
}

/// The keys of a JSON object in the order they appear.
fn json_keys(json: &str) -> Vec<String> {
    struct Keys;
    impl<'de> SerdeVisitor<'de> for Keys {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut keys = Vec::new();
            while let Some((key, IgnoredAny)) = map.next_entry()? {
                keys.push(key);
            }
            Ok(keys)
        }
    }
    serde_json::Deserializer::from_str(json)
        .deserialize_map(Keys)
        .unwrap()
}

// ---------------------------------------------------------------------------------------------
// Samples

fn transform() -> Transform {
    Transform {
        cell_id: 3,
        x: 1.5,
        y: -0.1,
        z: 12.25,
        yaw: 3.1,
    }
}

fn wearable() -> WearableSlot {
    WearableSlot {
        asset_pack_id: "sg.shared.assets.classic_base.v1".into(),
        template_path: "object/tangible/wearables/vest/shared_vest_s01.iff".into(),
        customization_vars: [("/private/index_color_1".into(), 17)].into(),
    }
}

fn shell() -> CharacterShell {
    CharacterShell {
        canonical_character_id: "resto:ch_9a3f".into(),
        origin_galaxy_id: "restoration".into(),
        display_name: "Vessa Ka'lin".into(),
        species_template: "object/creature/player/shared_twilek_female.iff".into(),
        scale: 0.97,
        // `sui_id` checks that map keys are never mistaken for field names.
        customization_vars: [("sui_id".into(), -5)].into(),
        wearables: vec![wearable()],
        title: "Dancer".into(),
        biography: "Plays the \u{201c}Mos Eisley\u{201d} circuit.\n".into(),
    }
}

fn pack_claim() -> AssetPackClaim {
    AssetPackClaim {
        pack_id: "sg.shared.assets.classic_base.v1".into(),
        catalog_hash: "sha256:0123456789abcdef".into(),
    }
}

fn client_support() -> ClientSupport {
    ClientSupport {
        capabilities: vec!["sg.shared.capability.spatial.v1".into()],
        asset_packs: vec![pack_claim()],
    }
}

fn missing() -> MissingSupport {
    MissingSupport {
        requirements: vec![
            "sg.shared.capability.entertain.v1".into(),
            "sg.server.script.duels.v1".into(),
        ],
        asset_packs: vec!["sg.shared.assets.soe_nge_base.v1".into()],
    }
}

fn scene_cell() -> SceneCellDescriptor {
    SceneCellDescriptor {
        cell_id: 1,
        name: "foyer".into(),
    }
}

fn stream_manifest() -> StreamManifestDescriptor {
    StreamManifestDescriptor {
        pack_id: "sg.shared.assets.custom.v1".into(),
        manifest_url: "https://assets.example/custom.json".into(),
        signature: "c2lnbmF0dXJl".into(),
        origin_galaxy_id: "custom".into(),
        catalog_hash: "sha256:0123456789abcdef".into(),
    }
}

fn scene_descriptor() -> SceneDescriptor {
    SceneDescriptor {
        scene_id: "classic/tatooine_cantina_s01".into(),
        collision_sha256: "a".repeat(64),
        cells: vec![scene_cell()],
        stream_manifests: vec![stream_manifest()],
        world: Some(scene_world()),
        buildings: vec![scene_building()],
    }
}

fn scene_world() -> SceneWorld {
    SceneWorld {
        terrain_path: "terrain/tatooine.trn".into(),
        asset_pack_id: "sg.shared.assets.classic_base.v1".into(),
        terrain_sha256: "b".repeat(64),
        time_of_day_minutes: 720,
        day_length_seconds: 3600,
    }
}

fn scene_building() -> SceneBuilding {
    SceneBuilding {
        building_id: "cantina".into(),
        template_path: "object/building/tatooine/shared_cantina_tatooine.iff".into(),
        asset_pack_id: "sg.shared.assets.classic_base.v1".into(),
        transform: Some(transform()),
        first_cell: 1,
        cell_count: 14,
    }
}

fn module_state() -> ModuleStateSnapshot {
    ModuleStateSnapshot {
        module_id: "sg.shared.capability.entertain.v1".into(),
        payload: vec![1, 2, 3, 255],
    }
}

fn scene_entity() -> SceneEntity {
    SceneEntity {
        orientation: Some(rotation()),
        entity_id: 99,
        module_id: "sg.shared.capability.entertain.v1".into(),
        owner_visit_id: 42,
        template_path: "object/tangible/instrument/shared_bandfill.iff".into(),
        transform: Some(transform()),
        state_payload: vec![7, 8, 9],
        asset_pack_id: "sg.shared.assets.classic_base.v1".into(),
        name: "Bandfill".into(),
        use_label: "Play".into(),
    }
}

/// Calls `$visit` with the name and a fully populated value of every message that travels in a
/// module frame.
macro_rules! for_each_module_message {
    ($visit:ident) => {
        $visit!(SceneEntityShown {
            recipient_visit_ids: vec![1, u64::MAX],
            entity: Some(scene_entity()),
        });
        $visit!(SceneEntityMoved {
            recipient_visit_ids: vec![1, u64::MAX],
            entity_id: 99,
            transform: Some(transform()),
            speed: 1.5,
            orientation: Some(rotation()),
        });
        $visit!(SceneEntityRemoved {
            recipient_visit_ids: vec![1, u64::MAX],
            entity_id: 99,
        });
        $visit!(ScenePerformance {
            recipient_visit_ids: vec![1, u64::MAX],
            entity_id: 99,
            visit_id: 42,
            transform: Some(transform()),
            animation: "bow".into(),
            sound: "sound/music_cantina.snd".into(),
            effect: "clienteffect/lightning.cef".into(),
            speech: "Welcome!".into(),
        });
        $visit!(SceneNotice {
            recipient_visit_ids: vec![1, u64::MAX],
            text: "The doors close at midnight.".into(),
        });
        $visit!(SceneEntityUsed { entity_id: 99 });
        $visit!(GalaxyEvent {
            name: "badge.granted".into(),
            data_json: "{}".into(),
        });
        $visit!(OriginRules {
            recipient_visit_ids: vec![1, u64::MAX],
            rules: vec![origin_rule()],
        });
        $visit!(CommandIntent {
            hook_id: u64::MAX,
            command: "headshot1".into(),
            command_tags: vec!["ranged".into()],
            target_visit_id: 42,
            target_entity_id: 99,
            args_json: "{}".into(),
        });
        $visit!(OriginTrigger {
            hook_id: u64::MAX,
            name: "combat.damage".into(),
            data_json: r#"{"damage":300}"#.into(),
        });
        $visit!(HookVerdict {
            hook_id: u64::MAX,
            allowed: true,
            data_json: r#"{"damage":1}"#.into(),
        });
        $visit!(OriginCall {
            call_id: u64::MAX,
            module_id: "restoration.server.script.mechanics.v1".into(),
            operation: "command.run".into(),
            args_json: r#"{"command":"headshot1"}"#.into(),
            target_visit_id: 42,
            target_entity_id: 99,
        });
        $visit!(TableLookup {
            call_id: u64::MAX,
            module_id: "restoration.server.script.mechanics.v1".into(),
            table: "datatables/combat/combat_data.iff".into(),
            row: "headshot1".into(),
        });
        $visit!(OriginReply {
            call_id: u64::MAX,
            ok: true,
            error: "no such row".into(),
            data_json: r#"{"damage":300}"#.into(),
        });
        $visit!(AttributesShown {
            recipient_visit_ids: vec![1, u64::MAX],
            visit_id: 42,
            entity_id: 99,
            attributes: vec![display_attribute()],
        });
        $visit!(StateShown {
            recipient_visit_ids: vec![1, u64::MAX],
            visit_id: 42,
            entity_id: 99,
            name: "burning".into(),
            active: true,
            label: "Burning".into(),
            effect: "clienteffect/fire.cef".into(),
            seconds: 4.5,
            buff_crc: 0x7A3B_19C4,
            buff_icon: "command.fire".into(),
        });
        $visit!(FlyText {
            recipient_visit_ids: vec![1, u64::MAX],
            visit_id: 42,
            entity_id: 99,
            text: "-1".into(),
            color: 0xFF_0000,
        });
        $visit!(ActionShown {
            recipient_visit_ids: vec![1, u64::MAX],
            actor_visit_id: 42,
            actor_entity_id: 7,
            target_visit_id: 43,
            target_entity_id: 99,
            animation: "force_lightning_1".into(),
            reaction: "get_hit_light".into(),
            travel_effect: "clienteffect/bolt.cef".into(),
            effect: "clienteffect/lightning.cef".into(),
        });
        $visit!(FlightIntent {
            client_seq: (u32::MAX as u64) + 8,
            placement: 3,
            pose: Some(flight_pose()),
            ship: Some(ship_look()),
        });
        $visit!(FlightCorrection {
            client_seq: (u32::MAX as u64) + 8,
            placement: 3,
            pose: Some(flight_pose()),
            reason: MoveRejection::TooFast.into(),
        });
        $visit!(FlightState {
            recipient_visit_ids: vec![1, u64::MAX],
            visit_id: 42,
            pose: Some(flight_pose()),
            ship: Some(ship_look()),
            jumped: true,
        });
        $visit!(ShotIntent {
            shot_seq: u64::MAX,
            weapon: "blaster.light".into(),
            mount: 2,
            origin: Some(vector()),
            direction: Some(vector()),
            target_visit_id: 42,
            target_entity_id: 99,
            data_json: "{}".into(),
        });
        $visit!(ShotShown {
            recipient_visit_ids: vec![1, u64::MAX],
            visit_id: 42,
            entity_id: 99,
            weapon: "blaster.light".into(),
            mount: 2,
            origin: Some(vector()),
            direction: Some(vector()),
            target_visit_id: 43,
            target_entity_id: 98,
        });
    };
}

fn origin_rule() -> OriginRule {
    OriginRule {
        commands: vec!["aim*".into()],
        command_tags: vec!["ranged".into()],
        block: true,
        suppress_fly_text: true,
        numbers: vec![rule_number()],
        notice: "No blasters!".into(),
        suppress: vec!["damage".into()],
    }
}

fn rule_number() -> RuleNumber {
    RuleNumber {
        name: "damage".into(),
        number: 0.5,
        replaces: true,
    }
}

fn display_attribute() -> DisplayAttribute {
    DisplayAttribute {
        name: "shield".into(),
        current: 40.0,
        maximum: 100.0,
        removed: true,
        label: "Shield".into(),
    }
}

fn vector() -> Vector3 {
    Vector3 {
        x: 1.5,
        y: -2.0,
        z: 0.25,
    }
}

fn rotation() -> Rotation {
    Rotation {
        x: 0.5,
        y: -0.5,
        z: 0.5,
        w: 0.5,
    }
}

fn flight_pose() -> FlightPose {
    FlightPose {
        position: Some(vector()),
        rotation: Some(rotation()),
        velocity: Some(vector()),
        throttle: 0.75,
    }
}

fn ship_look() -> ShipLook {
    ShipLook {
        template_path: "object/ship/player/shared_player_xwing.iff".into(),
        asset_pack_id: "sg.shared.assets.classic_base.v1".into(),
        name: "Red Five".into(),
    }
}

fn visitor() -> Visitor {
    Visitor {
        visit_id: u64::MAX,
        character_shell: Some(shell()),
        transform: Some(transform()),
        posture: Posture::Sitting.into(),
        module_states: vec![module_state()],
    }
}

fn error() -> ErrorResponse {
    ErrorResponse {
        code: ErrorCode::AdmissionRejected.into(),
        message: "missing support".into(),
        request_seq: 4,
        missing_from_galaxy: Some(missing()),
        missing_from_client: Some(missing()),
    }
}

/// Calls `$visit` with the name and a fully populated value of every payload message.
macro_rules! for_each_payload {
    ($visit:ident) => {
        $visit!(AdapterHello {
            origin_galaxy_id: "restoration".into(),
            adapter_name: "edge".into(),
            adapter_version: "0.1.0".into(),
            supports: vec!["sg.shared.capability.spatial.v1".into()],
            asset_packs: vec!["sg.shared.assets.classic_base.v1".into()],
            auth_token: "token".into(),
            published_packs: vec![stream_manifest()],
        });
        $visit!(CoreWelcome {
            core_version: "0.1.0".into(),
            heartbeat_interval_ms: 10_000,
            idle_timeout_ms: 30_000,
            max_frame_bytes: 65_536,
        });
        $visit!(Heartbeat {
            nonce: 1,
            sent_at_ms: 2,
        });
        $visit!(ErrorResponse { ..error() });
        $visit!(EnterSpaceRequest {
            space_id: "cantina".into(),
            visit_token: "token".into(),
            character_shell: Some(shell()),
            defer_ready: true,
            client_support: Some(client_support()),
        });
        $visit!(EnterSpaceResponse {
            request_seq: 2,
            space_id: "cantina".into(),
            rejection: Some(error()),
            visit_id: 9,
            transform: Some(transform()),
            visitors: vec![visitor()],
            asset_packs: vec!["sg.shared.assets.classic_base.v1".into()],
            scene_descriptor: Some(scene_descriptor()),
            entities: vec![scene_entity()],
            optional_packs: vec![stream_manifest()],
            role: VisitRole::Spectator.into(),
            active_modules: vec!["restoration.server.script.mechanics.v1".into()],
            missing_from_galaxy: Some(missing()),
            missing_from_client: Some(missing()),
            takes_commands: true,
            flight_speed: 200.0,
            shows_objects: true,
        });
        $visit!(LeaveSpace {});
        $visit!(VisitorJoined {
            space_id: "cantina".into(),
            visitor: Some(visitor()),
        });
        $visit!(VisitorLeft {
            space_id: "cantina".into(),
            reason: LeaveReason::Kicked.into(),
        });
        $visit!(VisitReady {
            acquired_packs: vec![AssetPackClaim {
                pack_id: "restoration.shared.assets.wardrobe.v1".into(),
                catalog_hash: "sha256:cd".into(),
            }],
        });
        $visit!(MoveIntent {
            client_seq: (u32::MAX as u64) + 8,
            target: Some(transform()),
            speed: 5.4,
        });
        $visit!(MoveCorrection {
            client_seq: (u32::MAX as u64) + 8,
            transform: Some(transform()),
            reason: MoveRejection::Blocked.into(),
            ack_seq: (u32::MAX as u64) + 8,
        });
        $visit!(VisitorTransform {
            transform: Some(transform()),
            speed: 5.4,
            ack_seq: (u32::MAX as u64) + 8,
        });
        $visit!(SpatialChat {
            text: "hello there".into(),
            sender_origin_galaxy_id: "restoration".into(),
            recipient_visit_ids: vec![1, u64::MAX],
        });
        $visit!(EmoteAction {
            emote: "wave".into(),
            target_visit_id: 3,
            recipient_visit_ids: vec![1, 2],
        });
        $visit!(PostureChange {
            posture: Posture::Prone.into(),
            recipient_visit_ids: vec![1, u64::MAX],
        });
        $visit!(MoveAck {
            seq: (u32::MAX as u64) + 8,
            transform: Some(transform()),
        });
        $visit!(SuiOpen {
            sui_id: 1,
            kind: SuiKind::ListBox.into(),
            title: "Directory".into(),
            prompt: "Who is here".into(),
            items: vec!["Vessa".into(), "".into()],
            max_input_length: 64,
            ok_label: "OK".into(),
            cancel_label: "Close".into(),
        });
        $visit!(SuiResponse {
            sui_id: 1,
            button: SuiButton::Ok.into(),
            selected_index: Some(0),
            input_text: "text".into(),
        });
        $visit!(SuiClose { sui_id: 1 });
        $visit!(ModerationCommand {
            action: ModerationAction::BanFromSpace.into(),
            target_visit_id: 3,
            reason: "spam".into(),
        });
        $visit!(VisitorKicked {
            reason: "spam".into(),
            banned_from_space: true,
        });
        $visit!(SpaceNotification {
            space_id: "cantina".into(),
            canonical_character_id: "resto:ch_9a3f".into(),
            module_id: "sg.server.script.duels.v1".into(),
            name: "round.finished".into(),
            occurred_at_unix: 1_800_000_000,
            facts: [("final_score".into(), "3:2".into())].into(),
        });
        $visit!(ModuleFrame {
            module_id: "sg.shared.capability.entertain.v1".into(),
            message_type: 7,
            payload: vec![0, 255, 128, 10],
        });
    };
}

fn payloads() -> Vec<Payload> {
    let mut payloads = Vec::new();
    macro_rules! collect {
        ($name:ident $body:tt) => {
            payloads.push(Payload::from($name $body))
        };
    }
    for_each_payload!(collect);
    payloads
}

/// Renames every field the way other Protobuf libraries print it, leaving map keys alone.
fn to_lower_camel_case(value: serde_json::Value, parent: &str) -> serde_json::Value {
    use serde_json::Value;
    match value {
        Value::Object(object) => object
            .into_iter()
            .map(|(key, value)| {
                let value = to_lower_camel_case(value, &key);
                if ["customization_vars", "facts"].contains(&parent) {
                    return (key, value);
                }
                let mut words = key.split('_');
                let mut camel = words.next().unwrap().to_owned();
                for word in words {
                    camel.push_str(&word[..1].to_uppercase());
                    camel.push_str(&word[1..]);
                }
                (camel, value)
            })
            .collect(),
        Value::Array(items) => items
            .into_iter()
            .map(|item| to_lower_camel_case(item, parent))
            .collect(),
        other => other,
    }
}

// ---------------------------------------------------------------------------------------------
// Tests

#[test]
fn every_message_matches_the_reference_schema() {
    let mut expected = schema().messages;
    expected.remove("SgEnvelope").unwrap();

    let mut actual = BTreeMap::new();
    macro_rules! describe {
        ($name:ident $body:tt) => {
            actual.insert(stringify!($name).to_owned(), fields_of(&$name $body))
        };
    }
    for_each_payload!(describe);
    for_each_module_message!(describe);
    describe!(MissingSupport { ..missing() });
    describe!(AssetPackClaim { ..pack_claim() });
    describe!(ClientSupport { ..client_support() });
    describe!(SceneCellDescriptor { ..scene_cell() });
    describe!(SceneWorld { ..scene_world() });
    describe!(SceneBuilding { ..scene_building() });
    describe!(StreamManifestDescriptor {
        ..stream_manifest()
    });
    describe!(SceneDescriptor {
        ..scene_descriptor()
    });
    describe!(ModuleStateSnapshot { ..module_state() });
    describe!(SceneEntity { ..scene_entity() });
    describe!(Visitor { ..visitor() });
    describe!(CharacterShell { ..shell() });
    describe!(WearableSlot { ..wearable() });
    describe!(Transform { ..transform() });
    describe!(OriginRule { ..origin_rule() });
    describe!(RuleNumber { ..rule_number() });
    describe!(DisplayAttribute {
        ..display_attribute()
    });
    describe!(Vector3 { ..vector() });
    describe!(Rotation { ..rotation() });
    describe!(FlightPose { ..flight_pose() });
    describe!(ShipLook { ..ship_look() });

    assert_eq!(actual, expected);
}

#[test]
fn the_envelope_matches_the_reference_schema() {
    let expected = schema().messages.remove("SgEnvelope").unwrap();

    let mut actual: Vec<Field> = Vec::new();
    for payload in payloads() {
        for field in fields_of(&SgEnvelope::new(1, 1, payload)) {
            if !actual.contains(&field) {
                actual.push(field);
            }
        }
    }

    assert_eq!(actual, expected);
}

#[test]
fn every_enum_matches_the_reference_schema() {
    let mut actual = BTreeMap::new();
    macro_rules! describe {
        ($($name:ident),*) => {
            $(actual.insert(
                stringify!($name).to_owned(),
                $name::NAMES
                    .iter()
                    .map(|(value, name)| (name.to_string(), *value as i32))
                    .collect::<Vec<_>>(),
            );)*
        };
    }
    describe!(
        ErrorCode,
        LeaveReason,
        MoveRejection,
        Posture,
        SuiKind,
        SuiButton,
        ModerationAction,
        VisitRole,
        SceneMessage,
        HookMessage,
        DisplayMessage,
        FlightMessage
    );

    assert_eq!(actual, schema().enums);
}

#[test]
fn every_payload_round_trips_identically_in_both_formats() {
    for payload in payloads() {
        let envelope = SgEnvelope::new(u64::MAX, 1 << 60, payload);

        for format in [WireFormat::Protobuf, WireFormat::Json] {
            let encoded = format.encode(&envelope).unwrap();
            assert_eq!(format.decode(&encoded).unwrap(), envelope, "{format:?}");
        }
    }
}

#[test]
fn every_payload_is_readable_from_lower_camel_case_json() {
    for payload in payloads() {
        let envelope = SgEnvelope::new(5, 6, payload);
        let json = serde_json::to_value(&envelope).unwrap();

        let camel = to_lower_camel_case(json, "").to_string();

        assert_eq!(
            WireFormat::Json.decode(camel.as_bytes()).unwrap(),
            envelope,
            "{camel}"
        );
    }
}

#[test]
fn module_messages_travel_in_frames_of_their_module() {
    macro_rules! scene {
        ($($variant:ident($message:expr)),* $(,)?) => {
            [$(SceneFrame::$variant($message)),*]
        };
    }
    let frames = scene![
        Shown(SceneEntityShown {
            entity: Some(scene_entity()),
            ..Default::default()
        }),
        Moved(SceneEntityMoved {
            entity_id: 3,
            ..Default::default()
        }),
        Removed(SceneEntityRemoved {
            recipient_visit_ids: vec![7],
            entity_id: 3,
        }),
        Performance(ScenePerformance {
            speech: "hi".into(),
            ..Default::default()
        }),
        Notice(SceneNotice::default()),
        Used(SceneEntityUsed { entity_id: 3 }),
    ];
    for frame in frames {
        let encoded = ModuleFrame::from(frame.clone());
        assert_eq!(SceneFrame::decode(&encoded), Some(Ok(frame)));
        assert_eq!(GalaxyEvent::decode_frame(&encoded), None);
    }
    let unknown = ModuleFrame {
        module_id: SceneFrame::MODULE_ID.into(),
        message_type: 99,
        ..Default::default()
    };
    assert_eq!(SceneFrame::decode(&unknown), None);

    let event = GalaxyEvent {
        name: "badge.granted".into(),
        data_json: r#"{"badge":"explorer"}"#.into(),
    };
    let Payload::ModuleFrame(encoded) = Payload::from(event.clone()) else {
        panic!("expected a module frame");
    };
    assert_eq!(GalaxyEvent::decode_frame(&encoded), Some(Ok(event)));
    assert_eq!(SceneFrame::decode(&encoded), None);

    let call = HookFrame::OriginCall(OriginCall {
        call_id: 7,
        operation: "command.run".into(),
        ..Default::default()
    });
    let encoded = ModuleFrame::from(call.clone());
    assert_eq!(HookFrame::decode(&encoded), Some(Ok(call)));
    assert_eq!(DisplayFrame::decode(&encoded), None);
    let text = DisplayFrame::FlyText(FlyText {
        recipient_visit_ids: vec![1],
        text: "-1".into(),
        ..Default::default()
    });
    assert_eq!(text.recipients(), [1]);
    let encoded = ModuleFrame::from(text.clone());
    assert_eq!(DisplayFrame::decode(&encoded), Some(Ok(text)));
    assert_eq!(HookFrame::decode(&encoded), None);

    let state = FlightFrame::FlightState(FlightState {
        recipient_visit_ids: vec![1],
        visit_id: 7,
        pose: Some(flight_pose()),
        ..Default::default()
    });
    assert_eq!(state.recipients(), [1]);
    let encoded = ModuleFrame::from(state.clone());
    assert_eq!(FlightFrame::decode(&encoded), Some(Ok(state)));
    assert_eq!(DisplayFrame::decode(&encoded), None);
}
