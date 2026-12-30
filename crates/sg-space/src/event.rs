//! What happens in a Shared Space, for whoever wants to react to it.

use serde_json::{Map, Value};
use sg_proto::{Posture, Transform};

/// Something that happened in a Shared Space.
///
/// Events have a name and data, so that new ones need nothing from those who pass them on:
///
/// | Name | Data |
/// | --- | --- |
/// | `visitor.entered` | `name`, `galaxy`, `character`, `title`, `role`, `supports` |
/// | `visitor.left` | `reason`: `left`, `kicked` or `disconnected` |
/// | `visitor.moved` | `cell`, `x`, `y`, `z`, `yaw`, `speed` |
/// | `visitor.said` | `text` |
/// | `visitor.emoted` | `emote`, and the visit `target`, if there is one, as text |
/// | `visitor.posture` | `posture`, as in `sitting` |
/// | `visitor.command` | `command`, `tags`, `args`, and the visit `target`, if there is one, as text |
/// | `visitor.flew` | `x`, `y`, `z`, `yaw`, the rotation `qx`, `qy`, `qz`, `qw`, the velocity `vx`, `vy`, `vz`, `speed`, `throttle` |
/// | `flight.fired` | `shot`, `weapon`, `mount`, from `x`, `y`, `z` along `dx`, `dy`, `dz`, `data`, and the visit `target`, if there is one, as text |
/// | `object.used` | |
/// | `galaxy/<name>` | what the visitor's Origin Galaxy passes on |
#[derive(Clone, Debug, PartialEq)]
pub struct SpaceEvent {
    pub name: String,
    /// The visitor that it is about, or who did it.
    pub visit_id: Option<u64>,
    /// The scene entity that it is about.
    pub entity_id: Option<u64>,
    pub data: Map<String, Value>,
}

impl SpaceEvent {
    pub const VISITOR_ENTERED: &'static str = "visitor.entered";
    pub const VISITOR_LEFT: &'static str = "visitor.left";
    pub const VISITOR_MOVED: &'static str = "visitor.moved";
    pub const VISITOR_SAID: &'static str = "visitor.said";
    pub const VISITOR_EMOTED: &'static str = "visitor.emoted";
    pub const VISITOR_POSTURE: &'static str = "visitor.posture";
    pub const VISITOR_COMMAND: &'static str = "visitor.command";
    /// A flying visitor moved or turned.
    pub const VISITOR_FLEW: &'static str = "visitor.flew";
    /// The question before [`Self::VISITOR_FLEW`].
    pub const VISITOR_FLY: &'static str = "visitor.fly";
    pub const FLIGHT_FIRED: &'static str = "flight.fired";
    /// The question before [`Self::FLIGHT_FIRED`].
    pub const FLIGHT_FIRE: &'static str = "flight.fire";
    pub const OBJECT_USED: &'static str = "object.used";
    /// Beginning of the names of all events that Origin Galaxies pass on.
    pub const GALAXY_PREFIX: &'static str = "galaxy/";

    /// Something that a visitor did. `data` is a JSON object.
    pub(crate) fn of_visitor(name: impl Into<String>, visit_id: u64, data: Value) -> Self {
        Self {
            name: name.into(),
            visit_id: Some(visit_id),
            entity_id: None,
            data: match data {
                Value::Object(fields) => fields,
                _ => Map::new(),
            },
        }
    }
}

/// The name of a posture in events, as in `sitting`.
pub fn posture_name(posture: Posture) -> &'static str {
    match posture {
        Posture::Unspecified | Posture::Standing => "standing",
        Posture::Crouched => "crouched",
        Posture::Prone => "prone",
        Posture::Sitting => "sitting",
        Posture::LyingDown => "lying_down",
    }
}

/// The name of a posture as Origin Runners know it, which is that of the engines of the game. An engine
/// refuses a snapshot with any other.
pub(crate) fn engine_posture_name(posture: Posture) -> &'static str {
    match posture {
        Posture::Unspecified | Posture::Standing => "upright",
        Posture::Crouched => "crouched",
        Posture::Prone => "prone",
        Posture::Sitting => "sitting",
        Posture::LyingDown => "lyingDown",
    }
}

/// The posture with a name from [`posture_name`].
pub fn posture_from_name(name: &str) -> Option<Posture> {
    let all = Posture::NAMES.iter().map(|(posture, _)| *posture);
    all.filter(|posture| *posture != Posture::Unspecified)
        .find(|posture| posture_name(*posture) == name)
}

/// A place as it is in events.
pub fn place_data(place: &Transform, speed: f32) -> Value {
    serde_json::json!({
        "cell": place.cell_id,
        "x": place.x,
        "y": place.y,
        "z": place.z,
        "yaw": place.yaw,
        "speed": speed,
    })
}
