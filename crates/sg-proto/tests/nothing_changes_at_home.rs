//! No message can carry something of value or tell an Origin Galaxy to change what it saves
//! (ADR-0009).
//!
//! The inventory below names every field of the schema. A new one fails these tests until someone
//! has asked of it: does it hold an item, credits, experience or anything else that a galaxy counts,
//! or does an Origin Galaxy have to save something because of it? If so, it does not belong here.

use std::collections::BTreeMap;

use sg_proto::{Payload, SgEnvelope, SpaceNotification, WireFormat};

const SCHEMA: &str = include_str!("../../../proto/sg_proto_v1.proto");

/// Payloads that only a Shared Core sends, which are all that ever reaches an Origin Galaxy besides
/// `heartbeat` and what other visitors do.
const FROM_CORE: &str = "core_welcome error_response enter_space_resp visitor_joined visitor_left \
    move_correction visitor_transform move_ack sui_open sui_close visitor_kicked space_notification";
/// Payloads that only an Origin Adapter sends.
const FROM_ADAPTER: &str =
    "adapter_hello enter_space leave_space visit_ready move_intent sui_response mod_command";
/// Payloads that go both ways: in as what a visitor did, and out to those who perceive it.
const BOTH_WAYS: &str = "heartbeat spatial_chat emote_action posture_change module_frame";

/// Every message with its fields.
const INVENTORY: &[(&str, &str)] = &[
    (
        "AdapterHello",
        "origin_galaxy_id adapter_name adapter_version supports asset_packs auth_token published_packs",
    ),
    (
        "CoreWelcome",
        "core_version heartbeat_interval_ms idle_timeout_ms max_frame_bytes",
    ),
    (
        "Heartbeat",
        "nonce sent_at_ms",
    ),
    (
        "ErrorResponse",
        "code message request_seq missing_from_galaxy missing_from_client",
    ),
    (
        "MissingSupport",
        "requirements asset_packs",
    ),
    (
        "AssetPackClaim",
        "pack_id catalog_hash",
    ),
    (
        "ClientSupport",
        "capabilities asset_packs",
    ),
    (
        "EnterSpaceRequest",
        "space_id visit_token character_shell defer_ready client_support",
    ),
    (
        "SceneCellDescriptor",
        "cell_id name",
    ),
    (
        "StreamManifestDescriptor",
        "pack_id manifest_url signature origin_galaxy_id catalog_hash",
    ),
    (
        "SceneWorld",
        "terrain_path asset_pack_id terrain_sha256 time_of_day_minutes day_length_seconds",
    ),
    (
        "SceneBuilding",
        "building_id template_path asset_pack_id transform first_cell cell_count",
    ),
    (
        "SceneDescriptor",
        "scene_id collision_sha256 cells stream_manifests world buildings",
    ),
    (
        "ModuleStateSnapshot",
        "module_id payload",
    ),
    (
        "SceneEntity",
        "entity_id module_id owner_visit_id template_path transform state_payload asset_pack_id name use_label orientation",
    ),
    (
        "EnterSpaceResponse",
        "request_seq space_id rejection visit_id transform visitors asset_packs scene_descriptor entities optional_packs role active_modules missing_from_galaxy missing_from_client takes_commands flight_speed shows_objects",
    ),
    (
        "LeaveSpace",
        "",
    ),
    (
        "VisitReady",
        "acquired_packs",
    ),
    (
        "VisitorJoined",
        "space_id visitor",
    ),
    (
        "VisitorLeft",
        "space_id reason",
    ),
    (
        "Visitor",
        "visit_id character_shell transform posture module_states",
    ),
    (
        "CharacterShell",
        "canonical_character_id origin_galaxy_id display_name species_template scale customization_vars wearables title biography",
    ),
    (
        "WearableSlot",
        "asset_pack_id template_path customization_vars",
    ),
    (
        "Transform",
        "cell_id x y z yaw",
    ),
    (
        "MoveIntent",
        "client_seq target speed",
    ),
    (
        "MoveCorrection",
        "client_seq transform reason ack_seq",
    ),
    (
        "MoveAck",
        "seq transform",
    ),
    (
        "VisitorTransform",
        "transform speed ack_seq",
    ),
    (
        "SpatialChat",
        "text sender_origin_galaxy_id recipient_visit_ids",
    ),
    (
        "EmoteAction",
        "emote target_visit_id recipient_visit_ids",
    ),
    (
        "PostureChange",
        "posture recipient_visit_ids",
    ),
    (
        "SuiOpen",
        "sui_id kind title prompt items max_input_length ok_label cancel_label",
    ),
    (
        "SuiResponse",
        "sui_id button selected_index input_text",
    ),
    (
        "SuiClose",
        "sui_id",
    ),
    (
        "ModerationCommand",
        "action target_visit_id reason",
    ),
    (
        "VisitorKicked",
        "reason banned_from_space",
    ),
    (
        "SpaceNotification",
        "space_id canonical_character_id module_id name occurred_at_unix facts",
    ),
    (
        "ModuleFrame",
        "module_id message_type payload",
    ),
    (
        "SceneEntityShown",
        "recipient_visit_ids entity",
    ),
    (
        "SceneEntityMoved",
        "recipient_visit_ids entity_id transform speed orientation",
    ),
    (
        "SceneEntityRemoved",
        "recipient_visit_ids entity_id",
    ),
    (
        "ScenePerformance",
        "recipient_visit_ids entity_id visit_id transform animation sound effect speech",
    ),
    (
        "SceneNotice",
        "recipient_visit_ids text",
    ),
    (
        "SceneEntityUsed",
        "entity_id",
    ),
    (
        "GalaxyEvent",
        "name data_json",
    ),
    (
        "OriginRules",
        "recipient_visit_ids rules",
    ),
    (
        "OriginRule",
        "commands command_tags block suppress_fly_text numbers notice suppress",
    ),
    (
        "RuleNumber",
        "name number replaces",
    ),
    (
        "CommandIntent",
        "hook_id command command_tags target_visit_id target_entity_id args_json",
    ),
    (
        "OriginTrigger",
        "hook_id name data_json",
    ),
    (
        "HookVerdict",
        "hook_id allowed data_json",
    ),
    (
        "OriginCall",
        "call_id module_id operation args_json target_visit_id target_entity_id",
    ),
    (
        "TableLookup",
        "call_id module_id table row",
    ),
    (
        "OriginReply",
        "call_id ok error data_json",
    ),
    (
        "AttributesShown",
        "recipient_visit_ids visit_id entity_id attributes",
    ),
    (
        "DisplayAttribute",
        "name current maximum removed label",
    ),
    (
        "StateShown",
        "recipient_visit_ids visit_id entity_id name active label effect seconds buff_crc buff_icon",
    ),
    (
        "FlyText",
        "recipient_visit_ids visit_id entity_id text color",
    ),
    (
        "ActionShown",
        "recipient_visit_ids actor_visit_id actor_entity_id target_visit_id target_entity_id animation reaction travel_effect effect",
    ),
    (
        "Vector3",
        "x y z",
    ),
    (
        "Rotation",
        "x y z w",
    ),
    (
        "FlightPose",
        "position rotation velocity throttle",
    ),
    (
        "ShipLook",
        "template_path asset_pack_id name",
    ),
    (
        "FlightIntent",
        "client_seq placement pose ship",
    ),
    (
        "FlightCorrection",
        "client_seq placement pose reason",
    ),
    (
        "FlightState",
        "recipient_visit_ids visit_id pose ship jumped",
    ),
    (
        "ShotIntent",
        "shot_seq weapon mount origin direction target_visit_id target_entity_id data_json",
    ),
    (
        "ShotShown",
        "recipient_visit_ids visit_id entity_id weapon mount origin direction target_visit_id target_entity_id",
    ),
];

/// What a galaxy counts or keeps, and the ways to hand it over. None may be a word of a name in the
/// schema.
const VALUE_WORDS: &[&str] = &[
    "amount",
    "auction",
    "award",
    "balance",
    "bank",
    "bounty",
    "buy",
    "cash",
    "coin",
    "container",
    "cost",
    "craft",
    "credit",
    "credits",
    "currency",
    "deposit",
    "earn",
    "experience",
    "gift",
    "give",
    "grant",
    "inventory",
    "item",
    "items",
    "loot",
    "mail",
    "money",
    "objvar",
    "pay",
    "payment",
    "payout",
    "persist",
    "price",
    "prize",
    "quantity",
    "quest",
    "refund",
    "reward",
    "rewards",
    "save",
    "sell",
    "skill",
    "stack",
    "store",
    "tip",
    "trade",
    "transfer",
    "value",
    "wallet",
    "withdraw",
    "write",
    "xp",
];
/// The rows of a list box.
const ROWS_OF_TEXT: (&str, &str) = ("SuiOpen", "items");

/// The fields of each message, parsed as in `schema_parity`.
fn schema() -> BTreeMap<&'static str, Vec<&'static str>> {
    let mut messages = BTreeMap::new();
    let mut current = None;
    for line in SCHEMA.lines() {
        let line = line.split("//").next().unwrap().trim();
        if let Some(header) = line.strip_prefix("message ") {
            let name = header.split(' ').next().unwrap();
            messages.insert(name, Vec::new());
            current = Some(name);
        } else if line.starts_with("enum ") || line.starts_with("syntax") {
            current = None;
        } else if let (Some(message), Some((declaration, _))) = (current, line.split_once(" = ")) {
            let field = declaration.rsplit(' ').next().unwrap();
            messages.get_mut(message).unwrap().push(field);
        }
    }
    messages
}

fn words(list: &'static str) -> Vec<&'static str> {
    list.split_whitespace().collect()
}

/// The words of `snake_case` and `CamelCase` names.
fn words_of(name: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    for c in name.chars() {
        if c == '_' || c.is_ascii_uppercase() {
            words.push(String::new());
        }
        if c != '_' {
            words.last_mut().unwrap().push(c.to_ascii_lowercase());
        }
    }
    words
}

#[test]
fn every_field_is_known_to_carry_nothing_of_value() {
    let mut actual = schema();
    let payloads = actual.remove("SgEnvelope").unwrap().split_off(3);
    let expected: BTreeMap<_, _> = INVENTORY
        .iter()
        .map(|(message, fields)| (*message, words(fields)))
        .collect();
    assert_eq!(actual, expected);

    let mut known = [FROM_CORE, FROM_ADAPTER, BOTH_WAYS].map(words).concat();
    known.sort_unstable();
    let mut payloads = payloads;
    payloads.sort_unstable();
    assert_eq!(payloads, known);
}

#[test]
fn no_name_in_the_schema_is_about_value() {
    for (message, fields) in schema() {
        for name in [message].into_iter().chain(fields) {
            if (message, name) == ROWS_OF_TEXT {
                continue;
            }
            for word in words_of(name) {
                assert!(!VALUE_WORDS.contains(&word.as_str()), "{message}.{name}");
            }
        }
    }
}

#[test]
fn an_unknown_transfer_is_no_payload_in_either_format() {
    let json = [
        r#""trade":{"items":[7],"credits":500}"#,
        r#""grant_item":{"template":"object/tangible/loot/coin.iff"}"#,
        r#""home_write":{"objvar":"rank","value":3}"#,
        r#""inventoryTransfer":{}"#,
    ];
    for unknown in json {
        let frame = format!(r#"{{"protocol_version":1,"seq":"1","visit_id":"4",{unknown}}}"#);
        let envelope = WireFormat::Json.decode(frame.as_bytes()).unwrap();
        assert_eq!((envelope.visit_id, envelope.payload), (4, None), "{frame}");
    }
    // Every number that no payload has, with one byte length and an empty message.
    let known: Vec<u32> = SCHEMA
        .split("oneof payload {")
        .nth(1)
        .unwrap()
        .split('}')
        .next()
        .unwrap()
        .lines()
        .filter_map(|line| {
            line.trim()
                .strip_suffix(';')?
                .split_once(" = ")?
                .1
                .parse()
                .ok()
        })
        .collect();
    for number in (4..200).filter(|number| !known.contains(number)) {
        let mut frame = vec![0x08, 1, 0x18, 4];
        prost::encoding::encode_key(
            number,
            prost::encoding::WireType::LengthDelimited,
            &mut frame,
        );
        frame.push(0);
        let envelope = WireFormat::Protobuf.decode(&frame).unwrap();
        assert_eq!((envelope.visit_id, envelope.payload), (4, None), "{number}");
    }
}

/// Whatever else a peer puts into a known message is gone once it is decoded, so nothing passes it on.
#[test]
fn value_added_to_a_known_message_does_not_survive_decoding() {
    for (payload, extra) in [
        (r#""spatial_chat":{"text":"here""#, r#""credits":500"#),
        (r#""emote_action":{"emote":"wave""#, r#""give_item":7"#),
        (
            r#""space_notification":{"name":"round.finished""#,
            r#""reward":{"xp":10}"#,
        ),
    ] {
        let frame =
            format!(r#"{{"protocol_version":1,"seq":"1","visit_id":"4",{payload},{extra}}}}}"#);
        let decoded = WireFormat::Json.decode(frame.as_bytes()).unwrap();
        assert!(decoded.payload.is_some(), "{frame}");
        let passed_on = WireFormat::Json.encode(&decoded).unwrap();
        let passed_on = String::from_utf8(passed_on).unwrap();
        let name = extra.split('"').nth(1).unwrap();
        assert!(!passed_on.contains(name), "{passed_on}");
    }
}

/// A fact is text. Nothing can be nested in one, not even in JSON.
#[test]
fn a_notification_holds_only_text() {
    let decode = |facts: &str| {
        let frame = format!(r#"{{"space_notification":{{"name":"n","facts":{facts}}}}}"#);
        WireFormat::Json.decode(frame.as_bytes())
    };
    let expected = SpaceNotification {
        name: "n".into(),
        facts: [("place".into(), "1".into())].into(),
        ..Default::default()
    };
    let plain: SgEnvelope = decode(r#"{"place":"1"}"#).unwrap();
    assert_eq!(plain.payload, Some(Payload::SpaceNotification(expected)));
    for structured in [
        r#"{"place":{"item":7}}"#,
        r#"{"place":[7]}"#,
        r#"{"place":7}"#,
    ] {
        assert!(decode(structured).is_err(), "{structured}");
    }
}
