//! What visitors are about to do, as questions that scripts can decide.

use std::collections::BTreeMap;

use sg_proto::{
    FlightFrame, HookFrame, ModuleFrame, MoveIntent, Payload, Rotation, Transform, Vector3,
};
use sg_script::Value;
use sg_space::{place_data, posture_from_name, posture_name, SpaceEvent};

const SAY: &str = "visitor.say";
const EMOTE: &str = "visitor.emote";
const POSTURE: &str = "visitor.posture";
const MOVE: &str = "visitor.move";

/// Every question that the Shared Core asks, besides those that Origin Galaxies ask. Each has the
/// data of the event that follows.
const ALL: [&str; 7] = [
    SAY,
    EMOTE,
    POSTURE,
    MOVE,
    SpaceEvent::VISITOR_COMMAND,
    SpaceEvent::VISITOR_FLY,
    SpaceEvent::FLIGHT_FIRE,
];

/// Whether a question can come up that a package claims.
pub(crate) fn is_asked(question: &str) -> bool {
    ALL.contains(&question) || question.starts_with(SpaceEvent::GALAXY_PREFIX)
}

/// The question that a visitor's frame raises by itself. What a galaxy asks with
/// `sg.server.capability.double_hooks.v1` or `sg.shared.capability.flight.v1` takes the space to
/// read.
pub(crate) fn question_of(visit_id: u64, payload: &Payload) -> Option<SpaceEvent> {
    let (name, data) = match payload {
        Payload::SpatialChat(chat) => (SAY, serde_json::json!({ "text": chat.text })),
        Payload::EmoteAction(emote) => {
            let mut data = serde_json::json!({ "emote": emote.emote });
            if emote.target_visit_id != 0 {
                data["target"] = emote.target_visit_id.to_string().into();
            }
            (EMOTE, data)
        }
        Payload::PostureChange(change) => {
            let posture = change.posture.try_into().ok()?;
            let posture = posture_name(posture);
            (POSTURE, serde_json::json!({ "posture": posture }))
        }
        Payload::MoveIntent(intent) => (MOVE, place_data(intent.target.as_ref()?, intent.speed)),
        _ => return None,
    };
    let serde_json::Value::Object(data) = data else {
        return None;
    };
    Some(SpaceEvent {
        name: name.to_owned(),
        visit_id: Some(visit_id),
        entity_id: None,
        data,
    })
}

/// Changes a frame as scripts decided. Fields that it does not have, or that do not fit, stay as they
/// are.
pub(crate) fn change(payload: &mut Payload, changes: &BTreeMap<String, Value>) {
    let text = |field: &str| match changes.get(field) {
        Some(Value::Text(text)) => Some(text.clone()),
        _ => None,
    };
    match payload {
        Payload::SpatialChat(chat) => {
            if let Some(text) = text("text") {
                chat.text = text;
            }
        }
        Payload::EmoteAction(emote) => {
            if let Some(name) = text("emote") {
                emote.emote = name;
            }
        }
        Payload::PostureChange(change) => {
            if let Some(posture) = text("posture").and_then(|name| posture_from_name(&name)) {
                change.posture = posture.into();
            }
        }
        Payload::MoveIntent(MoveIntent {
            target: Some(target),
            ..
        }) => change_place(target, changes),
        Payload::ModuleFrame(frame) => {
            change_hook(frame, changes);
            change_flight(frame, changes);
        }
        _ => {}
    }
}

fn change_hook(frame: &mut ModuleFrame, changes: &BTreeMap<String, Value>) {
    let changed = match HookFrame::decode(frame) {
        Some(Ok(HookFrame::CommandIntent(mut intent))) => {
            if let Some(Value::Text(command)) = changes.get("command") {
                intent.command = command.to_lowercase();
            }
            let args = changes.get("args").filter(|v| matches!(v, Value::Map(_)));
            if let Some(Ok(args)) = args.map(Value::to_json) {
                intent.args_json = args.to_string();
            }
            HookFrame::CommandIntent(intent)
        }
        Some(Ok(HookFrame::OriginTrigger(mut trigger))) => {
            let mut data: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(&trigger.data_json).unwrap_or_default();
            for (field, value) in changes {
                if let Ok(value) = value.to_json() {
                    data.insert(field.clone(), value);
                }
            }
            trigger.data_json = serde_json::Value::Object(data).to_string();
            HookFrame::OriginTrigger(trigger)
        }
        _ => return,
    };
    *frame = changed.into();
}

fn change_flight(frame: &mut ModuleFrame, changes: &BTreeMap<String, Value>) {
    let set = |numbers: &mut [(&str, &mut f32)]| {
        for (field, number) in numbers {
            if let Some(Value::Number(changed)) = changes.get(*field) {
                **number = *changed as f32;
            }
        }
    };
    let vector = |vector: &mut Option<Vector3>, [x, y, z]: [&str; 3]| {
        let vector = vector.get_or_insert_default();
        set(&mut [(x, &mut vector.x), (y, &mut vector.y), (z, &mut vector.z)]);
    };
    let changed = match FlightFrame::decode(frame) {
        Some(Ok(FlightFrame::FlightIntent(mut intent))) => {
            let pose = intent.pose.get_or_insert_default();
            vector(&mut pose.position, ["x", "y", "z"]);
            vector(&mut pose.velocity, ["vx", "vy", "vz"]);
            let rotation = pose.rotation.get_or_insert(Rotation::NONE);
            set(&mut [
                ("qx", &mut rotation.x),
                ("qy", &mut rotation.y),
                ("qz", &mut rotation.z),
                ("qw", &mut rotation.w),
                ("throttle", &mut pose.throttle),
            ]);
            FlightFrame::FlightIntent(intent)
        }
        Some(Ok(FlightFrame::ShotIntent(mut shot))) => {
            if let Some(Value::Text(weapon)) = changes.get("weapon") {
                shot.weapon.clone_from(weapon);
            }
            vector(&mut shot.origin, ["x", "y", "z"]);
            vector(&mut shot.direction, ["dx", "dy", "dz"]);
            let data = changes.get("data").filter(|v| matches!(v, Value::Map(_)));
            if let Some(Ok(data)) = data.map(Value::to_json) {
                shot.data_json = data.to_string();
            }
            FlightFrame::ShotIntent(shot)
        }
        _ => return,
    };
    *frame = changed.into();
}

fn change_place(place: &mut Transform, changes: &BTreeMap<String, Value>) {
    let number = |field: &str| match changes.get(field) {
        Some(Value::Number(number)) => Some(*number),
        _ => None,
    };
    if let Some(cell) = number("cell") {
        // Out of range becomes a cell that no scene has.
        place.cell_id = cell as u32;
    }
    for (field, coordinate) in [
        ("x", &mut place.x),
        ("y", &mut place.y),
        ("z", &mut place.z),
        ("yaw", &mut place.yaw),
    ] {
        if let Some(number) = number(field) {
            *coordinate = number as f32;
        }
    }
}
