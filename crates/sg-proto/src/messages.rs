//! Message definitions, mirroring `proto/sg_proto_v1.proto` in order, name and field number. Field
//! semantics are documented there.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::json::{self, ProtoEnum};
use crate::PROTOCOL_VERSION;

/// The single frame type of the protocol.
#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(try_from = "JsonEnvelope")]
pub struct SgEnvelope {
    #[prost(uint32, tag = "1")]
    pub protocol_version: u32,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64")]
    pub seq: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64")]
    pub visit_id: u64,
    #[prost(
        oneof = "Payload",
        tags = "10, 11, 12, 13, 20, 21, 22, 23, 24, 25, 30, 31, 32, 33, 34, 35, 36, 40, 41, 42, 50, 51, 60, 99"
    )]
    #[serde(flatten)]
    pub payload: Option<Payload>,
}

impl SgEnvelope {
    /// Wraps a payload in an envelope of the current protocol version.
    pub fn new(seq: u64, visit_id: u64, payload: impl Into<Payload>) -> Self {
        Self {
            protocol_version: PROTOCOL_VERSION,
            seq,
            visit_id,
            payload: Some(payload.into()),
        }
    }
}

/// Reads an envelope from JSON. Flattening `Option<Payload>` directly would turn an invalid payload
/// into an absent one.
#[derive(Default, Deserialize)]
#[serde(default)]
struct JsonEnvelope {
    #[serde(alias = "protocolVersion")]
    protocol_version: u32,
    #[serde(with = "json::uint64")]
    seq: u64,
    #[serde(with = "json::uint64", alias = "visitId")]
    visit_id: u64,
    /// The payload, and any fields this schema does not know.
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

impl TryFrom<JsonEnvelope> for SgEnvelope {
    type Error = serde_json::Error;

    fn try_from(mut json: JsonEnvelope) -> Result<Self, Self::Error> {
        json.rest.retain(|field, _| is_payload_field(field));
        let payload = if json.rest.is_empty() {
            None
        } else {
            Some(Payload::deserialize(serde_json::Value::Object(json.rest))?)
        };
        Ok(Self {
            protocol_version: json.protocol_version,
            seq: json.seq,
            visit_id: json.visit_id,
            payload,
        })
    }
}

/// Whether a JSON envelope field names a [`Payload`], in either spelling that Protobuf-JSON allows.
fn is_payload_field(field: &str) -> bool {
    matches!(
        field,
        "adapter_hello"
            | "adapterHello"
            | "core_welcome"
            | "coreWelcome"
            | "heartbeat"
            | "error_response"
            | "errorResponse"
            | "enter_space"
            | "enterSpace"
            | "enter_space_resp"
            | "enterSpaceResp"
            | "leave_space"
            | "leaveSpace"
            | "visitor_joined"
            | "visitorJoined"
            | "visitor_left"
            | "visitorLeft"
            | "visit_ready"
            | "visitReady"
            | "move_intent"
            | "moveIntent"
            | "move_correction"
            | "moveCorrection"
            | "visitor_transform"
            | "visitorTransform"
            | "spatial_chat"
            | "spatialChat"
            | "emote_action"
            | "emoteAction"
            | "posture_change"
            | "postureChange"
            | "move_ack"
            | "moveAck"
            | "sui_open"
            | "suiOpen"
            | "sui_response"
            | "suiResponse"
            | "sui_close"
            | "suiClose"
            | "mod_command"
            | "modCommand"
            | "visitor_kicked"
            | "visitorKicked"
            | "space_notification"
            | "spaceNotification"
            | "module_frame"
            | "moduleFrame"
    )
}

#[derive(Clone, PartialEq, prost::Oneof, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Payload {
    #[prost(message, tag = "10")]
    #[serde(alias = "adapterHello")]
    AdapterHello(AdapterHello),
    #[prost(message, tag = "11")]
    #[serde(alias = "coreWelcome")]
    CoreWelcome(CoreWelcome),
    #[prost(message, tag = "12")]
    Heartbeat(Heartbeat),
    #[prost(message, tag = "13")]
    #[serde(alias = "errorResponse")]
    ErrorResponse(ErrorResponse),

    #[prost(message, tag = "20")]
    #[serde(alias = "enterSpace")]
    EnterSpace(EnterSpaceRequest),
    #[prost(message, tag = "21")]
    #[serde(alias = "enterSpaceResp")]
    EnterSpaceResp(EnterSpaceResponse),
    #[prost(message, tag = "22")]
    #[serde(alias = "leaveSpace")]
    LeaveSpace(LeaveSpace),
    #[prost(message, tag = "23")]
    #[serde(alias = "visitorJoined")]
    VisitorJoined(VisitorJoined),
    #[prost(message, tag = "24")]
    #[serde(alias = "visitorLeft")]
    VisitorLeft(VisitorLeft),
    #[prost(message, tag = "25")]
    #[serde(alias = "visitReady")]
    VisitReady(VisitReady),

    #[prost(message, tag = "30")]
    #[serde(alias = "moveIntent")]
    MoveIntent(MoveIntent),
    #[prost(message, tag = "31")]
    #[serde(alias = "moveCorrection")]
    MoveCorrection(MoveCorrection),
    #[prost(message, tag = "32")]
    #[serde(alias = "visitorTransform")]
    VisitorTransform(VisitorTransform),
    #[prost(message, tag = "33")]
    #[serde(alias = "spatialChat")]
    SpatialChat(SpatialChat),
    #[prost(message, tag = "34")]
    #[serde(alias = "emoteAction")]
    EmoteAction(EmoteAction),
    #[prost(message, tag = "35")]
    #[serde(alias = "postureChange")]
    PostureChange(PostureChange),
    #[prost(message, tag = "36")]
    #[serde(alias = "moveAck")]
    MoveAck(MoveAck),

    #[prost(message, tag = "40")]
    #[serde(alias = "suiOpen")]
    SuiOpen(SuiOpen),
    #[prost(message, tag = "41")]
    #[serde(alias = "suiResponse")]
    SuiResponse(SuiResponse),
    #[prost(message, tag = "42")]
    #[serde(alias = "suiClose")]
    SuiClose(SuiClose),

    #[prost(message, tag = "50")]
    #[serde(alias = "modCommand")]
    ModCommand(ModerationCommand),
    #[prost(message, tag = "51")]
    #[serde(alias = "visitorKicked")]
    VisitorKicked(VisitorKicked),

    #[prost(message, tag = "60")]
    #[serde(alias = "spaceNotification")]
    SpaceNotification(SpaceNotification),

    #[prost(message, tag = "99")]
    #[serde(alias = "moduleFrame")]
    ModuleFrame(ModuleFrame),
}

macro_rules! payload_from_message {
    ($($variant:ident($message:ident)),* $(,)?) => {
        $(impl From<$message> for Payload {
            fn from(message: $message) -> Self {
                Self::$variant(message)
            }
        })*
    };
}

payload_from_message! {
    AdapterHello(AdapterHello),
    CoreWelcome(CoreWelcome),
    Heartbeat(Heartbeat),
    ErrorResponse(ErrorResponse),
    EnterSpace(EnterSpaceRequest),
    EnterSpaceResp(EnterSpaceResponse),
    LeaveSpace(LeaveSpace),
    VisitorJoined(VisitorJoined),
    VisitorLeft(VisitorLeft),
    VisitReady(VisitReady),
    MoveIntent(MoveIntent),
    MoveCorrection(MoveCorrection),
    VisitorTransform(VisitorTransform),
    SpatialChat(SpatialChat),
    EmoteAction(EmoteAction),
    PostureChange(PostureChange),
    MoveAck(MoveAck),
    SuiOpen(SuiOpen),
    SuiResponse(SuiResponse),
    SuiClose(SuiClose),
    ModCommand(ModerationCommand),
    VisitorKicked(VisitorKicked),
    SpaceNotification(SpaceNotification),
    ModuleFrame(ModuleFrame),
}

/// Declares a Protobuf enum together with its value names.
macro_rules! proto_enum {
    ($name:ident { $($variant:ident = $value:tt $text:literal),* $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, prost::Enumeration)]
        #[repr(i32)]
        pub enum $name {
            $($variant = $value,)*
        }

        impl ProtoEnum for $name {
            const NAMES: &'static [(Self, &'static str)] = &[$((Self::$variant, $text)),*];
        }

        impl $name {
            /// Every value with its name in the reference schema.
            pub const NAMES: &'static [(Self, &'static str)] = <Self as ProtoEnum>::NAMES;
        }
    };
}

// Connection

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct AdapterHello {
    #[prost(string, tag = "1")]
    #[serde(alias = "originGalaxyId")]
    pub origin_galaxy_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "adapterName")]
    pub adapter_name: String,
    #[prost(string, tag = "3")]
    #[serde(alias = "adapterVersion")]
    pub adapter_version: String,
    #[prost(string, repeated, tag = "4")]
    pub supports: Vec<String>,
    #[prost(string, repeated, tag = "5")]
    #[serde(alias = "assetPacks")]
    pub asset_packs: Vec<String>,
    #[prost(string, tag = "6")]
    #[serde(alias = "authToken")]
    pub auth_token: String,
    #[prost(message, repeated, tag = "7")]
    #[serde(alias = "publishedPacks")]
    pub published_packs: Vec<StreamManifestDescriptor>,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreWelcome {
    #[prost(string, tag = "1")]
    #[serde(alias = "coreVersion")]
    pub core_version: String,
    #[prost(uint32, tag = "2")]
    #[serde(alias = "heartbeatIntervalMs")]
    pub heartbeat_interval_ms: u32,
    #[prost(uint32, tag = "3")]
    #[serde(alias = "idleTimeoutMs")]
    pub idle_timeout_ms: u32,
    #[prost(uint32, tag = "4")]
    #[serde(alias = "maxFrameBytes")]
    pub max_frame_bytes: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct Heartbeat {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64")]
    pub nonce: u64,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "sentAtMs")]
    pub sent_at_ms: u64,
}

proto_enum!(ErrorCode {
    Unspecified = 0 "ERROR_CODE_UNSPECIFIED",
    ProtocolVersionMismatch = 1 "ERROR_CODE_PROTOCOL_VERSION_MISMATCH",
    MalformedFrame = 2 "ERROR_CODE_MALFORMED_FRAME",
    HelloRequired = 3 "ERROR_CODE_HELLO_REQUIRED",
    InvalidOriginGalaxyId = 4 "ERROR_CODE_INVALID_ORIGIN_GALAXY_ID",
    DuplicateOriginGalaxy = 5 "ERROR_CODE_DUPLICATE_ORIGIN_GALAXY",
    InvalidAdapterToken = 6 "ERROR_CODE_INVALID_ADAPTER_TOKEN",
    InvalidPublishedPack = 7 "ERROR_CODE_INVALID_PUBLISHED_PACK",
    UnexpectedPayload = 20 "ERROR_CODE_UNEXPECTED_PAYLOAD",
    NotAuthorized = 21 "ERROR_CODE_NOT_AUTHORIZED",
    UnknownSpace = 22 "ERROR_CODE_UNKNOWN_SPACE",
    UnknownVisit = 23 "ERROR_CODE_UNKNOWN_VISIT",
    InvalidVisitToken = 24 "ERROR_CODE_INVALID_VISIT_TOKEN",
    AdmissionRejected = 25 "ERROR_CODE_ADMISSION_REJECTED",
    SpaceFull = 26 "ERROR_CODE_SPACE_FULL",
    BannedFromSpace = 27 "ERROR_CODE_BANNED_FROM_SPACE",
    ModuleNotDeclared = 28 "ERROR_CODE_MODULE_NOT_DECLARED",
});

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ErrorResponse {
    #[prost(enumeration = "ErrorCode", tag = "1")]
    #[serde(
        serialize_with = "json::serialize_enum::<ErrorCode, _>",
        deserialize_with = "json::deserialize_enum::<ErrorCode, _>"
    )]
    pub code: i32,
    #[prost(string, tag = "2")]
    pub message: String,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "requestSeq")]
    pub request_seq: u64,
    #[prost(message, optional, tag = "6")]
    #[serde(alias = "missingFromGalaxy")]
    pub missing_from_galaxy: Option<MissingSupport>,
    #[prost(message, optional, tag = "7")]
    #[serde(alias = "missingFromClient")]
    pub missing_from_client: Option<MissingSupport>,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct MissingSupport {
    #[prost(string, repeated, tag = "1")]
    pub requirements: Vec<String>,
    #[prost(string, repeated, tag = "2")]
    #[serde(alias = "assetPacks")]
    pub asset_packs: Vec<String>,
}

impl ErrorResponse {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            ..Default::default()
        }
    }

    /// Names the frame that caused the error.
    pub fn in_reply_to(mut self, request_seq: u64) -> Self {
        self.request_seq = request_seq;
        self
    }
}

// Visit lifecycle

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct AssetPackClaim {
    #[prost(string, tag = "1")]
    #[serde(alias = "packId")]
    pub pack_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "catalogHash")]
    pub catalog_hash: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientSupport {
    #[prost(string, repeated, tag = "1")]
    pub capabilities: Vec<String>,
    #[prost(message, repeated, tag = "2")]
    #[serde(alias = "assetPacks")]
    pub asset_packs: Vec<AssetPackClaim>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct EnterSpaceRequest {
    #[prost(string, tag = "1")]
    #[serde(alias = "spaceId")]
    pub space_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "visitToken")]
    pub visit_token: String,
    #[prost(message, optional, tag = "3")]
    #[serde(alias = "characterShell")]
    pub character_shell: Option<CharacterShell>,
    #[prost(bool, tag = "6")]
    #[serde(alias = "deferReady")]
    pub defer_ready: bool,
    #[prost(message, optional, tag = "7")]
    #[serde(alias = "clientSupport")]
    pub client_support: Option<ClientSupport>,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneCellDescriptor {
    #[prost(uint32, tag = "1")]
    #[serde(alias = "cellId")]
    pub cell_id: u32,
    #[prost(string, tag = "2")]
    pub name: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct StreamManifestDescriptor {
    #[prost(string, tag = "1")]
    #[serde(alias = "packId")]
    pub pack_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "manifestUrl")]
    pub manifest_url: String,
    #[prost(string, tag = "3")]
    pub signature: String,
    #[prost(string, tag = "4")]
    #[serde(default, alias = "originGalaxyId")]
    pub origin_galaxy_id: String,
    #[prost(string, tag = "5")]
    #[serde(default, alias = "catalogHash")]
    pub catalog_hash: String,
}

/// The world around the buildings of a scene, which clients load instead of one of their galaxy's.
#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneWorld {
    /// The terrain file, as in `terrain/tatooine.trn`.
    #[prost(string, tag = "1")]
    #[serde(alias = "terrainPath")]
    pub terrain_path: String,
    /// The asset pack with the terrain file and what belongs to it.
    #[prost(string, tag = "2")]
    #[serde(alias = "assetPackId")]
    pub asset_pack_id: String,
    /// Lowercase hex SHA-256 digest of the terrain file.
    #[prost(string, tag = "3")]
    #[serde(alias = "terrainSha256")]
    pub terrain_sha256: String,
    /// The time of day when a visitor arrives, in minutes after midnight.
    #[prost(uint32, tag = "4")]
    #[serde(alias = "timeOfDayMinutes")]
    pub time_of_day_minutes: u32,
    /// How many seconds a day lasts on this terrain.
    #[prost(uint32, tag = "5")]
    #[serde(alias = "dayLengthSeconds")]
    pub day_length_seconds: u32,
}

impl SceneWorld {
    /// The time as game servers tell it to clients, which count it in seconds since a sunrise. The sun
    /// rises at six.
    pub fn clock_seconds(&self) -> u32 {
        const DAY: u64 = 24 * 60;
        let since_sunrise = (u64::from(self.time_of_day_minutes) + DAY - 6 * 60) % DAY;
        // Less than the length of a day.
        (since_sunrise * u64::from(self.day_length_seconds) / DAY) as u32
    }
}

/// A building of a scene that has a [`SceneWorld`]. Its first cell has the number `first_cell` in
/// the scene and is cell 1 of the building itself. The others follow in order.
#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneBuilding {
    /// Names the building within the scene.
    #[prost(string, tag = "1")]
    #[serde(alias = "buildingId")]
    pub building_id: String,
    /// The shared object template.
    #[prost(string, tag = "2")]
    #[serde(alias = "templatePath")]
    pub template_path: String,
    #[prost(string, tag = "3")]
    #[serde(alias = "assetPackId")]
    pub asset_pack_id: String,
    /// Where it stands in the world.
    #[prost(message, optional, tag = "4")]
    pub transform: Option<Transform>,
    #[prost(uint32, tag = "5")]
    #[serde(alias = "firstCell")]
    pub first_cell: u32,
    #[prost(uint32, tag = "6")]
    #[serde(alias = "cellCount")]
    pub cell_count: u32,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneDescriptor {
    #[prost(string, tag = "1")]
    #[serde(alias = "sceneId")]
    pub scene_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "collisionSha256")]
    pub collision_sha256: String,
    #[prost(message, repeated, tag = "3")]
    pub cells: Vec<SceneCellDescriptor>,
    #[prost(message, repeated, tag = "4")]
    #[serde(alias = "streamManifests")]
    pub stream_manifests: Vec<StreamManifestDescriptor>,
    /// Requires `sg.shared.capability.world.v1`. Without it, the scene is the inside of a single
    /// building, which every Origin Galaxy puts where it likes.
    #[prost(message, optional, tag = "5")]
    pub world: Option<SceneWorld>,
    /// Only with a world.
    #[prost(message, repeated, tag = "6")]
    pub buildings: Vec<SceneBuilding>,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ModuleStateSnapshot {
    #[prost(string, tag = "1")]
    #[serde(alias = "moduleId")]
    pub module_id: String,
    #[prost(bytes = "vec", tag = "2")]
    #[serde(with = "json::base64")]
    pub payload: Vec<u8>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneEntity {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(string, tag = "2")]
    #[serde(alias = "moduleId")]
    pub module_id: String,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "ownerVisitId")]
    pub owner_visit_id: u64,
    #[prost(string, tag = "4")]
    #[serde(alias = "templatePath")]
    pub template_path: String,
    #[prost(message, optional, tag = "5")]
    pub transform: Option<Transform>,
    #[prost(bytes = "vec", tag = "6")]
    #[serde(with = "json::base64", alias = "statePayload")]
    pub state_payload: Vec<u8>,
    #[prost(string, tag = "7")]
    #[serde(alias = "assetPackId")]
    pub asset_pack_id: String,
    #[prost(string, tag = "8")]
    pub name: String,
    #[prost(string, tag = "9")]
    #[serde(alias = "useLabel")]
    pub use_label: String,
    #[prost(message, optional, tag = "10")]
    pub orientation: Option<Rotation>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct EnterSpaceResponse {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "requestSeq")]
    pub request_seq: u64,
    #[prost(string, tag = "2")]
    #[serde(alias = "spaceId")]
    pub space_id: String,
    #[prost(message, optional, tag = "3")]
    pub rejection: Option<ErrorResponse>,
    #[prost(uint64, tag = "4")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(message, optional, tag = "5")]
    pub transform: Option<Transform>,
    #[prost(message, repeated, tag = "6")]
    pub visitors: Vec<Visitor>,
    #[prost(string, repeated, tag = "7")]
    #[serde(alias = "assetPacks")]
    pub asset_packs: Vec<String>,
    #[prost(message, optional, tag = "8")]
    #[serde(alias = "sceneDescriptor")]
    pub scene_descriptor: Option<SceneDescriptor>,
    #[prost(message, repeated, tag = "9")]
    pub entities: Vec<SceneEntity>,
    #[prost(message, repeated, tag = "10")]
    #[serde(alias = "optionalPacks")]
    pub optional_packs: Vec<StreamManifestDescriptor>,
    #[prost(enumeration = "VisitRole", tag = "11")]
    #[serde(
        serialize_with = "json::serialize_enum::<VisitRole, _>",
        deserialize_with = "json::deserialize_enum::<VisitRole, _>"
    )]
    pub role: i32,
    #[prost(string, repeated, tag = "12")]
    #[serde(alias = "activeModules")]
    pub active_modules: Vec<String>,
    #[prost(message, optional, tag = "13")]
    #[serde(alias = "missingFromGalaxy")]
    pub missing_from_galaxy: Option<MissingSupport>,
    #[prost(message, optional, tag = "14")]
    #[serde(alias = "missingFromClient")]
    pub missing_from_client: Option<MissingSupport>,
    #[prost(bool, tag = "15")]
    #[serde(alias = "takesCommands")]
    pub takes_commands: bool,
    #[prost(float, tag = "16")]
    #[serde(alias = "flightSpeed")]
    pub flight_speed: f32,
    #[prost(bool, tag = "17")]
    #[serde(alias = "showsObjects")]
    pub shows_objects: bool,
}

proto_enum!(VisitRole {
    Unspecified = 0 "VISIT_ROLE_UNSPECIFIED",
    Participant = 1 "VISIT_ROLE_PARTICIPANT",
    Spectator = 2 "VISIT_ROLE_SPECTATOR",
});

#[derive(Clone, Copy, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
pub struct LeaveSpace {}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct VisitReady {
    /// The asset packs that the client has got since it was let in, each with the fingerprint of all its
    /// files.
    #[prost(message, repeated, tag = "1")]
    #[serde(alias = "acquiredPacks")]
    pub acquired_packs: Vec<AssetPackClaim>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct VisitorJoined {
    #[prost(string, tag = "1")]
    #[serde(alias = "spaceId")]
    pub space_id: String,
    #[prost(message, optional, tag = "2")]
    pub visitor: Option<Visitor>,
}

proto_enum!(LeaveReason {
    Unspecified = 0 "LEAVE_REASON_UNSPECIFIED",
    Left = 1 "LEAVE_REASON_LEFT",
    Kicked = 2 "LEAVE_REASON_KICKED",
    AdapterDisconnected = 3 "LEAVE_REASON_ADAPTER_DISCONNECTED",
});

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct VisitorLeft {
    #[prost(string, tag = "1")]
    #[serde(alias = "spaceId")]
    pub space_id: String,
    #[prost(enumeration = "LeaveReason", tag = "2")]
    #[serde(
        serialize_with = "json::serialize_enum::<LeaveReason, _>",
        deserialize_with = "json::deserialize_enum::<LeaveReason, _>"
    )]
    pub reason: i32,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct Visitor {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(message, optional, tag = "2")]
    #[serde(alias = "characterShell")]
    pub character_shell: Option<CharacterShell>,
    #[prost(message, optional, tag = "3")]
    pub transform: Option<Transform>,
    #[prost(enumeration = "Posture", tag = "4")]
    #[serde(
        serialize_with = "json::serialize_enum::<Posture, _>",
        deserialize_with = "json::deserialize_enum::<Posture, _>"
    )]
    pub posture: i32,
    #[prost(message, repeated, tag = "5")]
    #[serde(alias = "moduleStates")]
    pub module_states: Vec<ModuleStateSnapshot>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct CharacterShell {
    #[prost(string, tag = "1")]
    #[serde(alias = "canonicalCharacterId")]
    pub canonical_character_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "originGalaxyId")]
    pub origin_galaxy_id: String,
    #[prost(string, tag = "3")]
    #[serde(alias = "displayName")]
    pub display_name: String,
    #[prost(string, tag = "4")]
    #[serde(alias = "speciesTemplate")]
    pub species_template: String,
    #[prost(float, tag = "5")]
    pub scale: f32,
    #[prost(btree_map = "string, int32", tag = "6")]
    #[serde(alias = "customizationVars")]
    pub customization_vars: BTreeMap<String, i32>,
    #[prost(message, repeated, tag = "7")]
    pub wearables: Vec<WearableSlot>,
    #[prost(string, tag = "8")]
    pub title: String,
    #[prost(string, tag = "9")]
    pub biography: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct WearableSlot {
    #[prost(string, tag = "1")]
    #[serde(alias = "assetPackId")]
    pub asset_pack_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "templatePath")]
    pub template_path: String,
    #[prost(btree_map = "string, int32", tag = "3")]
    #[serde(alias = "customizationVars")]
    pub customization_vars: BTreeMap<String, i32>,
}

// Movement and social presence

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    #[prost(uint32, tag = "1")]
    #[serde(alias = "cellId")]
    pub cell_id: u32,
    #[prost(float, tag = "2")]
    pub x: f32,
    #[prost(float, tag = "3")]
    pub y: f32,
    #[prost(float, tag = "4")]
    pub z: f32,
    #[prost(float, tag = "5")]
    pub yaw: f32,
}

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct MoveIntent {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "clientSeq")]
    pub client_seq: u64,
    #[prost(message, optional, tag = "2")]
    pub target: Option<Transform>,
    #[prost(float, tag = "3")]
    pub speed: f32,
}

proto_enum!(MoveRejection {
    Unspecified = 0 "MOVE_REJECTION_UNSPECIFIED",
    Blocked = 1 "MOVE_REJECTION_BLOCKED",
    OffFloor = 2 "MOVE_REJECTION_OFF_FLOOR",
    TooFast = 3 "MOVE_REJECTION_TOO_FAST",
});

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct MoveCorrection {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "clientSeq")]
    pub client_seq: u64,
    #[prost(message, optional, tag = "2")]
    pub transform: Option<Transform>,
    #[prost(enumeration = "MoveRejection", tag = "3")]
    #[serde(
        serialize_with = "json::serialize_enum::<MoveRejection, _>",
        deserialize_with = "json::deserialize_enum::<MoveRejection, _>"
    )]
    pub reason: i32,
    #[prost(uint64, tag = "4")]
    #[serde(with = "json::uint64", alias = "ackSeq")]
    pub ack_seq: u64,
}

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct MoveAck {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64")]
    pub seq: u64,
    #[prost(message, optional, tag = "2")]
    pub transform: Option<Transform>,
}

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct VisitorTransform {
    #[prost(message, optional, tag = "1")]
    pub transform: Option<Transform>,
    #[prost(float, tag = "2")]
    pub speed: f32,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "ackSeq")]
    pub ack_seq: u64,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SpatialChat {
    #[prost(string, tag = "1")]
    pub text: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "senderOriginGalaxyId")]
    pub sender_origin_galaxy_id: String,
    #[prost(uint64, repeated, tag = "3")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct EmoteAction {
    #[prost(string, tag = "1")]
    pub emote: String,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(uint64, repeated, tag = "3")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
}

proto_enum!(Posture {
    Unspecified = 0 "POSTURE_UNSPECIFIED",
    Standing = 1 "POSTURE_STANDING",
    Crouched = 2 "POSTURE_CROUCHED",
    Prone = 3 "POSTURE_PRONE",
    Sitting = 4 "POSTURE_SITTING",
    LyingDown = 5 "POSTURE_LYING_DOWN",
});

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct PostureChange {
    #[prost(enumeration = "Posture", tag = "1")]
    #[serde(
        serialize_with = "json::serialize_enum::<Posture, _>",
        deserialize_with = "json::deserialize_enum::<Posture, _>"
    )]
    pub posture: i32,
    #[prost(uint64, repeated, tag = "2")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
}

// Server-Driven UI

proto_enum!(SuiKind {
    Unspecified = 0 "SUI_KIND_UNSPECIFIED",
    MessageBox = 1 "SUI_KIND_MESSAGE_BOX",
    ListBox = 2 "SUI_KIND_LIST_BOX",
    InputBox = 3 "SUI_KIND_INPUT_BOX",
});

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SuiOpen {
    #[prost(uint32, tag = "1")]
    #[serde(alias = "suiId")]
    pub sui_id: u32,
    #[prost(enumeration = "SuiKind", tag = "2")]
    #[serde(
        serialize_with = "json::serialize_enum::<SuiKind, _>",
        deserialize_with = "json::deserialize_enum::<SuiKind, _>"
    )]
    pub kind: i32,
    #[prost(string, tag = "3")]
    pub title: String,
    #[prost(string, tag = "4")]
    pub prompt: String,
    #[prost(string, repeated, tag = "5")]
    pub items: Vec<String>,
    #[prost(uint32, tag = "6")]
    #[serde(alias = "maxInputLength")]
    pub max_input_length: u32,
    #[prost(string, tag = "7")]
    #[serde(alias = "okLabel")]
    pub ok_label: String,
    #[prost(string, tag = "8")]
    #[serde(alias = "cancelLabel")]
    pub cancel_label: String,
}

proto_enum!(SuiButton {
    Unspecified = 0 "SUI_BUTTON_UNSPECIFIED",
    Ok = 1 "SUI_BUTTON_OK",
    Cancel = 2 "SUI_BUTTON_CANCEL",
});

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SuiResponse {
    #[prost(uint32, tag = "1")]
    #[serde(alias = "suiId")]
    pub sui_id: u32,
    #[prost(enumeration = "SuiButton", tag = "2")]
    #[serde(
        serialize_with = "json::serialize_enum::<SuiButton, _>",
        deserialize_with = "json::deserialize_enum::<SuiButton, _>"
    )]
    pub button: i32,
    #[prost(uint32, optional, tag = "3")]
    #[serde(alias = "selectedIndex")]
    pub selected_index: Option<u32>,
    #[prost(string, tag = "4")]
    #[serde(alias = "inputText")]
    pub input_text: String,
}

#[derive(Clone, Copy, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SuiClose {
    #[prost(uint32, tag = "1")]
    #[serde(alias = "suiId")]
    pub sui_id: u32,
}

// Moderation

proto_enum!(ModerationAction {
    Unspecified = 0 "MODERATION_ACTION_UNSPECIFIED",
    Mute = 1 "MODERATION_ACTION_MUTE",
    Unmute = 2 "MODERATION_ACTION_UNMUTE",
    Kick = 3 "MODERATION_ACTION_KICK",
    BanFromSpace = 4 "MODERATION_ACTION_BAN_FROM_SPACE",
});

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ModerationCommand {
    #[prost(enumeration = "ModerationAction", tag = "1")]
    #[serde(
        serialize_with = "json::serialize_enum::<ModerationAction, _>",
        deserialize_with = "json::deserialize_enum::<ModerationAction, _>"
    )]
    pub action: i32,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(string, tag = "3")]
    pub reason: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct VisitorKicked {
    #[prost(string, tag = "1")]
    pub reason: String,
    #[prost(bool, tag = "2")]
    #[serde(alias = "bannedFromSpace")]
    pub banned_from_space: bool,
}

// Facts for the Origin Galaxy

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceNotification {
    #[prost(string, tag = "1")]
    #[serde(alias = "spaceId")]
    pub space_id: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "canonicalCharacterId")]
    pub canonical_character_id: String,
    #[prost(string, tag = "3")]
    #[serde(alias = "moduleId")]
    pub module_id: String,
    #[prost(string, tag = "4")]
    pub name: String,
    #[prost(uint64, tag = "5")]
    #[serde(with = "json::uint64", alias = "occurredAtUnix")]
    pub occurred_at_unix: u64,
    #[prost(btree_map = "string, string", tag = "6")]
    pub facts: BTreeMap<String, String>,
}

// Extension hook for Capabilities and Script Modules

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ModuleFrame {
    #[prost(string, tag = "1")]
    #[serde(alias = "moduleId")]
    pub module_id: String,
    #[prost(uint32, tag = "2")]
    #[serde(alias = "messageType")]
    pub message_type: u32,
    #[prost(bytes = "vec", tag = "3")]
    #[serde(with = "json::base64")]
    pub payload: Vec<u8>,
}

// ---------------------------------------------------------------------------------------------
// `sg.shared.capability.scene.v1`

proto_enum!(SceneMessage {
    Unspecified = 0 "SCENE_MESSAGE_UNSPECIFIED",
    EntityShown = 1 "SCENE_MESSAGE_ENTITY_SHOWN",
    EntityMoved = 2 "SCENE_MESSAGE_ENTITY_MOVED",
    EntityRemoved = 3 "SCENE_MESSAGE_ENTITY_REMOVED",
    Performance = 4 "SCENE_MESSAGE_PERFORMANCE",
    Notice = 5 "SCENE_MESSAGE_NOTICE",
    EntityUsed = 6 "SCENE_MESSAGE_ENTITY_USED",
});

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneEntityShown {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(message, optional, tag = "2")]
    pub entity: Option<SceneEntity>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneEntityMoved {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(message, optional, tag = "3")]
    pub transform: Option<Transform>,
    #[prost(float, tag = "4")]
    pub speed: f32,
    #[prost(message, optional, tag = "5")]
    pub orientation: Option<Rotation>,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneEntityRemoved {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ScenePerformance {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(message, optional, tag = "4")]
    pub transform: Option<Transform>,
    #[prost(string, tag = "5")]
    pub animation: String,
    #[prost(string, tag = "6")]
    pub sound: String,
    #[prost(string, tag = "7")]
    pub effect: String,
    #[prost(string, tag = "8")]
    pub speech: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneNotice {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(string, tag = "2")]
    pub text: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct SceneEntityUsed {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
}

/// A [`ModuleFrame`] of `sg.shared.capability.scene.v1`, decoded.
#[derive(Clone, Debug, PartialEq)]
pub enum SceneFrame {
    Shown(SceneEntityShown),
    Moved(SceneEntityMoved),
    Removed(SceneEntityRemoved),
    Performance(ScenePerformance),
    Notice(SceneNotice),
    Used(SceneEntityUsed),
}

impl SceneFrame {
    pub const MODULE_ID: &'static str = "sg.shared.capability.scene.v1";

    /// Decodes a frame. `None` for one of another module, or a message this version does not know.
    pub fn decode(frame: &ModuleFrame) -> Option<Result<Self, prost::DecodeError>> {
        use prost::Message;
        if frame.module_id != Self::MODULE_ID {
            return None;
        }
        let kind = i32::try_from(frame.message_type).ok()?;
        let payload = frame.payload.as_slice();
        Some(match SceneMessage::try_from(kind).ok()? {
            SceneMessage::Unspecified => return None,
            SceneMessage::EntityShown => SceneEntityShown::decode(payload).map(Self::Shown),
            SceneMessage::EntityMoved => SceneEntityMoved::decode(payload).map(Self::Moved),
            SceneMessage::EntityRemoved => SceneEntityRemoved::decode(payload).map(Self::Removed),
            SceneMessage::Performance => ScenePerformance::decode(payload).map(Self::Performance),
            SceneMessage::Notice => SceneNotice::decode(payload).map(Self::Notice),
            SceneMessage::EntityUsed => SceneEntityUsed::decode(payload).map(Self::Used),
        })
    }

    /// The visits that a frame from the Shared Core is for.
    pub fn recipients(&self) -> &[u64] {
        match self {
            Self::Shown(shown) => &shown.recipient_visit_ids,
            Self::Moved(moved) => &moved.recipient_visit_ids,
            Self::Removed(removed) => &removed.recipient_visit_ids,
            Self::Performance(performance) => &performance.recipient_visit_ids,
            Self::Notice(notice) => &notice.recipient_visit_ids,
            Self::Used(_) => &[],
        }
    }
}

impl From<SceneFrame> for ModuleFrame {
    fn from(frame: SceneFrame) -> Self {
        use prost::Message;
        let (message, payload) = match frame {
            SceneFrame::Shown(shown) => (SceneMessage::EntityShown, shown.encode_to_vec()),
            SceneFrame::Moved(moved) => (SceneMessage::EntityMoved, moved.encode_to_vec()),
            SceneFrame::Removed(removed) => (SceneMessage::EntityRemoved, removed.encode_to_vec()),
            SceneFrame::Performance(performance) => {
                (SceneMessage::Performance, performance.encode_to_vec())
            }
            SceneFrame::Notice(notice) => (SceneMessage::Notice, notice.encode_to_vec()),
            SceneFrame::Used(used) => (SceneMessage::EntityUsed, used.encode_to_vec()),
        };
        Self {
            module_id: SceneFrame::MODULE_ID.into(),
            message_type: message as u32,
            payload,
        }
    }
}

impl From<SceneFrame> for Payload {
    fn from(frame: SceneFrame) -> Self {
        Self::ModuleFrame(frame.into())
    }
}

// ---------------------------------------------------------------------------------------------
// `sg.server.capability.events.v1`

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct GalaxyEvent {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "dataJson")]
    pub data_json: String,
}

impl GalaxyEvent {
    pub const MODULE_ID: &'static str = "sg.server.capability.events.v1";
    pub const MESSAGE_TYPE: u32 = 1;

    /// Decodes a frame. `None` for one of another module, or a message this version does not know.
    pub fn decode_frame(frame: &ModuleFrame) -> Option<Result<Self, prost::DecodeError>> {
        let known = frame.module_id == Self::MODULE_ID && frame.message_type == Self::MESSAGE_TYPE;
        known.then(|| prost::Message::decode(frame.payload.as_slice()))
    }
}

impl From<GalaxyEvent> for Payload {
    fn from(event: GalaxyEvent) -> Self {
        Self::ModuleFrame(ModuleFrame {
            module_id: GalaxyEvent::MODULE_ID.into(),
            message_type: GalaxyEvent::MESSAGE_TYPE,
            payload: prost::Message::encode_to_vec(&event),
        })
    }
}

/// Declares the enum of the messages that one module sends in a [`ModuleFrame`].
macro_rules! module_frames {
    ($(#[$doc:meta])* $frame:ident of $module:literal, $messages:ident { $($variant:ident),* $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq)]
        pub enum $frame {
            $($variant($variant),)*
        }

        impl $frame {
            pub const MODULE_ID: &'static str = $module;

            /// Decodes a frame. `None` for one of another module, or a message this version does
            /// not know.
            pub fn decode(frame: &ModuleFrame) -> Option<Result<Self, prost::DecodeError>> {
                if frame.module_id != Self::MODULE_ID {
                    return None;
                }
                let kind = i32::try_from(frame.message_type).ok()?;
                let payload = frame.payload.as_slice();
                Some(match $messages::try_from(kind).ok()? {
                    $messages::Unspecified => return None,
                    $($messages::$variant => {
                        <$variant as prost::Message>::decode(payload).map(Self::$variant)
                    })*
                })
            }
        }

        impl From<$frame> for ModuleFrame {
            fn from(frame: $frame) -> Self {
                let (message, payload) = match frame {
                    $($frame::$variant(message) => {
                        ($messages::$variant, prost::Message::encode_to_vec(&message))
                    })*
                };
                Self {
                    module_id: $frame::MODULE_ID.into(),
                    message_type: message as u32,
                    payload,
                }
            }
        }

        impl From<$frame> for Payload {
            fn from(frame: $frame) -> Self {
                Self::ModuleFrame(frame.into())
            }
        }
    };
}

// ---------------------------------------------------------------------------------------------
// `sg.server.capability.double_hooks.v1`

proto_enum!(HookMessage {
    Unspecified = 0 "HOOK_MESSAGE_UNSPECIFIED",
    OriginRules = 1 "HOOK_MESSAGE_ORIGIN_RULES",
    CommandIntent = 2 "HOOK_MESSAGE_COMMAND_INTENT",
    OriginTrigger = 3 "HOOK_MESSAGE_ORIGIN_TRIGGER",
    HookVerdict = 4 "HOOK_MESSAGE_HOOK_VERDICT",
    OriginCall = 5 "HOOK_MESSAGE_ORIGIN_CALL",
    TableLookup = 6 "HOOK_MESSAGE_TABLE_LOOKUP",
    OriginReply = 7 "HOOK_MESSAGE_ORIGIN_REPLY",
});

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginRules {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(message, repeated, tag = "2")]
    pub rules: Vec<OriginRule>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginRule {
    #[prost(string, repeated, tag = "1")]
    pub commands: Vec<String>,
    #[prost(string, repeated, tag = "2")]
    #[serde(alias = "commandTags")]
    pub command_tags: Vec<String>,
    #[prost(bool, tag = "3")]
    pub block: bool,
    #[prost(bool, tag = "5")]
    #[serde(alias = "suppressFlyText")]
    pub suppress_fly_text: bool,
    #[prost(message, repeated, tag = "6")]
    pub numbers: Vec<RuleNumber>,
    #[prost(string, tag = "7")]
    pub notice: String,
    #[prost(string, repeated, tag = "8")]
    pub suppress: Vec<String>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct RuleNumber {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(float, tag = "2")]
    pub number: f32,
    #[prost(bool, tag = "3")]
    pub replaces: bool,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandIntent {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "hookId")]
    pub hook_id: u64,
    #[prost(string, tag = "2")]
    pub command: String,
    #[prost(string, repeated, tag = "3")]
    #[serde(alias = "commandTags")]
    pub command_tags: Vec<String>,
    #[prost(uint64, tag = "4")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(uint64, tag = "5")]
    #[serde(with = "json::uint64", alias = "targetEntityId")]
    pub target_entity_id: u64,
    #[prost(string, tag = "6")]
    #[serde(alias = "argsJson")]
    pub args_json: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginTrigger {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "hookId")]
    pub hook_id: u64,
    #[prost(string, tag = "2")]
    pub name: String,
    #[prost(string, tag = "3")]
    #[serde(alias = "dataJson")]
    pub data_json: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct HookVerdict {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "hookId")]
    pub hook_id: u64,
    #[prost(bool, tag = "2")]
    pub allowed: bool,
    #[prost(string, tag = "3")]
    #[serde(alias = "dataJson")]
    pub data_json: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginCall {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "callId")]
    pub call_id: u64,
    #[prost(string, tag = "2")]
    #[serde(alias = "moduleId")]
    pub module_id: String,
    #[prost(string, tag = "3")]
    pub operation: String,
    #[prost(string, tag = "4")]
    #[serde(alias = "argsJson")]
    pub args_json: String,
    #[prost(uint64, tag = "5")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(uint64, tag = "6")]
    #[serde(with = "json::uint64", alias = "targetEntityId")]
    pub target_entity_id: u64,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct TableLookup {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "callId")]
    pub call_id: u64,
    #[prost(string, tag = "2")]
    #[serde(alias = "moduleId")]
    pub module_id: String,
    #[prost(string, tag = "3")]
    pub table: String,
    #[prost(string, tag = "4")]
    pub row: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginReply {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "callId")]
    pub call_id: u64,
    #[prost(bool, tag = "2")]
    pub ok: bool,
    #[prost(string, tag = "3")]
    pub error: String,
    #[prost(string, tag = "4")]
    #[serde(alias = "dataJson")]
    pub data_json: String,
}

module_frames!(
    /// A [`ModuleFrame`] of `sg.server.capability.double_hooks.v1`, decoded.
    HookFrame of "sg.server.capability.double_hooks.v1", HookMessage {
        OriginRules,
        CommandIntent,
        OriginTrigger,
        HookVerdict,
        OriginCall,
        TableLookup,
        OriginReply,
    }
);

// ---------------------------------------------------------------------------------------------
// `sg.shared.capability.gameplay_display.v1`

proto_enum!(DisplayMessage {
    Unspecified = 0 "DISPLAY_MESSAGE_UNSPECIFIED",
    AttributesShown = 1 "DISPLAY_MESSAGE_ATTRIBUTES_SHOWN",
    StateShown = 2 "DISPLAY_MESSAGE_STATE_SHOWN",
    FlyText = 3 "DISPLAY_MESSAGE_FLY_TEXT",
    ActionShown = 4 "DISPLAY_MESSAGE_ACTION_SHOWN",
});

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct AttributesShown {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(message, repeated, tag = "4")]
    pub attributes: Vec<DisplayAttribute>,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayAttribute {
    #[prost(string, tag = "1")]
    pub name: String,
    #[prost(float, tag = "2")]
    pub current: f32,
    #[prost(float, tag = "3")]
    pub maximum: f32,
    #[prost(bool, tag = "4")]
    pub removed: bool,
    #[prost(string, tag = "5")]
    pub label: String,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct StateShown {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(string, tag = "4")]
    pub name: String,
    #[prost(bool, tag = "5")]
    pub active: bool,
    #[prost(string, tag = "6")]
    pub label: String,
    #[prost(string, tag = "7")]
    pub effect: String,
    #[prost(float, tag = "8")]
    pub seconds: f32,
    #[prost(uint32, tag = "9")]
    #[serde(alias = "buffCrc")]
    pub buff_crc: u32,
    #[prost(string, tag = "10")]
    #[serde(alias = "buffIcon")]
    pub buff_icon: String,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct FlyText {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(string, tag = "4")]
    pub text: String,
    #[prost(uint32, tag = "5")]
    pub color: u32,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ActionShown {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "actorVisitId")]
    pub actor_visit_id: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "actorEntityId")]
    pub actor_entity_id: u64,
    #[prost(uint64, tag = "4")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(uint64, tag = "5")]
    #[serde(with = "json::uint64", alias = "targetEntityId")]
    pub target_entity_id: u64,
    #[prost(string, tag = "6")]
    pub animation: String,
    #[prost(string, tag = "7")]
    pub reaction: String,
    #[prost(string, tag = "8")]
    #[serde(alias = "travelEffect")]
    pub travel_effect: String,
    #[prost(string, tag = "9")]
    pub effect: String,
}

module_frames!(
    /// A [`ModuleFrame`] of `sg.shared.capability.gameplay_display.v1`, decoded.
    DisplayFrame of "sg.shared.capability.gameplay_display.v1", DisplayMessage {
        AttributesShown,
        StateShown,
        FlyText,
        ActionShown,
    }
);

impl DisplayFrame {
    /// The visits that a frame is for.
    pub fn recipients(&self) -> &[u64] {
        match self {
            Self::AttributesShown(shown) => &shown.recipient_visit_ids,
            Self::StateShown(shown) => &shown.recipient_visit_ids,
            Self::FlyText(text) => &text.recipient_visit_ids,
            Self::ActionShown(shown) => &shown.recipient_visit_ids,
        }
    }
}

impl OriginRule {
    /// Whether the rule holds for a command, by its name in lowercase and its kinds.
    pub fn covers(&self, command: &str, tags: &[String]) -> bool {
        let is_named = |name: &String| match name.strip_suffix('*') {
            Some(start) => command.starts_with(start),
            None => name == command,
        };
        let everything = self.commands.is_empty() && self.command_tags.is_empty();
        everything
            || self.commands.iter().any(is_named)
            || self.command_tags.iter().any(|tag| tags.contains(tag))
    }
}

// ---------------------------------------------------------------------------------------------
// `sg.shared.capability.flight.v1`

proto_enum!(FlightMessage {
    Unspecified = 0 "FLIGHT_MESSAGE_UNSPECIFIED",
    FlightIntent = 1 "FLIGHT_MESSAGE_FLIGHT_INTENT",
    FlightCorrection = 2 "FLIGHT_MESSAGE_FLIGHT_CORRECTION",
    FlightState = 3 "FLIGHT_MESSAGE_FLIGHT_STATE",
    ShotIntent = 4 "FLIGHT_MESSAGE_SHOT_INTENT",
    ShotShown = 5 "FLIGHT_MESSAGE_SHOT_SHOWN",
});

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct Vector3 {
    #[prost(float, tag = "1")]
    pub x: f32,
    #[prost(float, tag = "2")]
    pub y: f32,
    #[prost(float, tag = "3")]
    pub z: f32,
}

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct Rotation {
    #[prost(float, tag = "1")]
    pub x: f32,
    #[prost(float, tag = "2")]
    pub y: f32,
    #[prost(float, tag = "3")]
    pub z: f32,
    #[prost(float, tag = "4")]
    pub w: f32,
}

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct FlightPose {
    #[prost(message, optional, tag = "1")]
    pub position: Option<Vector3>,
    #[prost(message, optional, tag = "2")]
    pub rotation: Option<Rotation>,
    #[prost(message, optional, tag = "3")]
    pub velocity: Option<Vector3>,
    #[prost(float, tag = "4")]
    pub throttle: f32,
}

#[derive(Clone, PartialEq, Eq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ShipLook {
    #[prost(string, tag = "1")]
    #[serde(alias = "templatePath")]
    pub template_path: String,
    #[prost(string, tag = "2")]
    #[serde(alias = "assetPackId")]
    pub asset_pack_id: String,
    #[prost(string, tag = "3")]
    pub name: String,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct FlightIntent {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "clientSeq")]
    pub client_seq: u64,
    #[prost(uint32, tag = "2")]
    pub placement: u32,
    #[prost(message, optional, tag = "3")]
    pub pose: Option<FlightPose>,
    #[prost(message, optional, tag = "4")]
    pub ship: Option<ShipLook>,
}

#[derive(Clone, Copy, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct FlightCorrection {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "clientSeq")]
    pub client_seq: u64,
    #[prost(uint32, tag = "2")]
    pub placement: u32,
    #[prost(message, optional, tag = "3")]
    pub pose: Option<FlightPose>,
    #[prost(enumeration = "MoveRejection", tag = "4")]
    #[serde(
        serialize_with = "json::serialize_enum::<MoveRejection, _>",
        deserialize_with = "json::deserialize_enum::<MoveRejection, _>"
    )]
    pub reason: i32,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct FlightState {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(message, optional, tag = "3")]
    pub pose: Option<FlightPose>,
    #[prost(message, optional, tag = "4")]
    pub ship: Option<ShipLook>,
    #[prost(bool, tag = "5")]
    pub jumped: bool,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotIntent {
    #[prost(uint64, tag = "1")]
    #[serde(with = "json::uint64", alias = "shotSeq")]
    pub shot_seq: u64,
    #[prost(string, tag = "2")]
    pub weapon: String,
    #[prost(uint32, tag = "3")]
    pub mount: u32,
    #[prost(message, optional, tag = "4")]
    pub origin: Option<Vector3>,
    #[prost(message, optional, tag = "5")]
    pub direction: Option<Vector3>,
    #[prost(uint64, tag = "6")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(uint64, tag = "7")]
    #[serde(with = "json::uint64", alias = "targetEntityId")]
    pub target_entity_id: u64,
    #[prost(string, tag = "8")]
    #[serde(alias = "dataJson")]
    pub data_json: String,
}

#[derive(Clone, PartialEq, prost::Message, Serialize, Deserialize)]
#[serde(default)]
pub struct ShotShown {
    #[prost(uint64, repeated, tag = "1")]
    #[serde(with = "json::repeated_uint64", alias = "recipientVisitIds")]
    pub recipient_visit_ids: Vec<u64>,
    #[prost(uint64, tag = "2")]
    #[serde(with = "json::uint64", alias = "visitId")]
    pub visit_id: u64,
    #[prost(uint64, tag = "3")]
    #[serde(with = "json::uint64", alias = "entityId")]
    pub entity_id: u64,
    #[prost(string, tag = "4")]
    pub weapon: String,
    #[prost(uint32, tag = "5")]
    pub mount: u32,
    #[prost(message, optional, tag = "6")]
    pub origin: Option<Vector3>,
    #[prost(message, optional, tag = "7")]
    pub direction: Option<Vector3>,
    #[prost(uint64, tag = "8")]
    #[serde(with = "json::uint64", alias = "targetVisitId")]
    pub target_visit_id: u64,
    #[prost(uint64, tag = "9")]
    #[serde(with = "json::uint64", alias = "targetEntityId")]
    pub target_entity_id: u64,
}

module_frames!(
    /// A [`ModuleFrame`] of `sg.shared.capability.flight.v1`, decoded.
    FlightFrame of "sg.shared.capability.flight.v1", FlightMessage {
        FlightIntent,
        FlightCorrection,
        FlightState,
        ShotIntent,
        ShotShown,
    }
);

impl FlightFrame {
    /// The visits that a frame about somebody else is for.
    pub fn recipients(&self) -> &[u64] {
        match self {
            Self::FlightState(state) => &state.recipient_visit_ids,
            Self::ShotShown(shot) => &shot.recipient_visit_ids,
            Self::FlightIntent(_) | Self::FlightCorrection(_) | Self::ShotIntent(_) => &[],
        }
    }
}
