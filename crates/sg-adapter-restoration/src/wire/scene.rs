//! Session, scene and transform messages.

use super::archive::{Quat, Unicode, Vec3};

archive_struct! {
    /// The client's first message: its login token and protocol version.
    pub struct ClientIdMsg {
        pub game_bits_to_clear: u32,
        pub token: Vec<u8>,
        pub version: String,
    }

    /// Accepts the client's login. SWG Source clients expect one more permission.
    pub struct ClientPermissionsMessage {
        pub can_login: bool,
        pub can_create_regular_character: bool,
        pub can_create_jedi_character: bool,
        pub can_skip_tutorial: bool,
    }

    pub struct SelectCharacter {
        pub character_oid: u64,
    }

    /// The client is leaving the game.
    pub struct LogoutMessage {}

    /// Unloads the client's scene and starts loading another.
    pub struct CmdStartScene {
        /// Keeps the client from loading the buildings of the real planet.
        pub disable_world_snapshot: bool,
        pub player_oid: u64,
        pub scene_name: String,
        pub start_position: Vec3,
        pub start_yaw: f32,
        pub player_template: String,
        pub time_seconds: i64,
        pub server_epoch: i32,
    }

    /// Sent by the server after the initial objects, and by the client once it has loaded.
    pub struct CmdSceneReady {}

    pub struct SceneCreateObjectByCrc {
        pub oid: u64,
        pub rotation: Quat,
        pub position: Vec3,
        pub template_crc: u32,
        pub hyperspace: bool,
    }

    pub struct SceneEndBaselines {
        pub oid: u64,
    }

    pub struct SceneDestroyObject {
        pub oid: u64,
        pub hyperspace: bool,
    }

    pub struct UpdateContainmentMessage {
        pub oid: u64,
        pub container: u64,
        /// The slot arrangement, or -1 for a container without slots.
        pub arrangement: i32,
    }

    /// Moves another object in the world, with full floating-point precision.
    pub struct UpdateTransformMessage {
        pub oid: u64,
        pub pos: Vec3,
        pub sequence: i32,
        pub speed: f32,
        pub yaw: f32,
        pub look_at_yaw: f32,
        pub use_look_at_yaw: i8,
    }

    /// Moves another object inside a cell.
    pub struct UpdateTransformWithParentMessage {
        pub cell_oid: u64,
        pub oid: u64,
        pub pos: Vec3,
        pub sequence: i32,
        pub speed: f32,
        pub yaw: f32,
        pub look_at_yaw: f32,
        pub use_look_at_yaw: i8,
    }

    /// Shows an error dialog. After a fatal one the client returns to the login screen.
    pub struct ErrorMessage {
        pub name: String,
        pub description: String,
        pub fatal: bool,
    }

    pub struct ChatSystemMessage {
        pub flags: u8,
        pub message: Unicode,
        pub out_of_band: Unicode,
    }

    /// Plays a sound.
    pub struct PlayMusicMessage {
        /// Path of a sound template.
        pub sound: String,
        /// The object it comes from, or 0.
        pub source: u64,
        pub play_type: u32,
        pub looped: bool,
    }

    /// Plays a client effect at an object.
    pub struct PlayClientEffectObjectMessage {
        /// Path of a client effect file.
        pub effect: String,
        pub hardpoint: String,
        pub oid: u64,
        pub label: String,
    }

    /// Plays a client effect at a place.
    pub struct PlayClientEffectLocMessage {
        /// Path of a client effect file.
        pub effect: String,
        /// The planet's name. Clients elsewhere ignore the message.
        pub planet: String,
        pub x: f32,
        pub y: f32,
        pub z: f32,
        /// The cell that the coordinates are relative to, or 0 for the world.
        pub cell: u64,
        pub terrain_delta: f32,
        pub label: String,
    }

    /// The player chose an item of an object's radial menu.
    pub struct ObjectMenuSelectMessage {
        pub target: u64,
        /// The [`item_type`](super::ObjectMenuItem::item_type).
        pub item_type: u16,
    }
}

game_messages! {
    ClientIdMsg = "ClientIdMsg",
    ClientPermissionsMessage = "ClientPermissionsMessage",
    SelectCharacter = "SelectCharacter",
    LogoutMessage = "LogoutMessage",
    CmdStartScene = "CmdStartScene",
    CmdSceneReady = "CmdSceneReady",
    SceneEndBaselines = "SceneEndBaselines",
    SceneDestroyObject = "SceneDestroyObject",
    UpdateContainmentMessage = "UpdateContainmentMessage",
    ErrorMessage = "ErrorMessage",
    ChatSystemMessage = "ChatSystemMessage",
    PlayMusicMessage = "PlayMusicMessage",
    PlayClientEffectObjectMessage = "PlayClientEffectObjectMessage",
    PlayClientEffectLocMessage = "PlayClientEffectLocMessage",
    ObjectMenuSelectMessage = "ObjectMenuSelectMessage::MESSAGE_TYPE",
}

/// Rotation and position are one `Transform` member.
impl super::GameWire for SceneCreateObjectByCrc {
    const NAME: &'static str = "SceneCreateObjectByCrc";
    const MEMBERS: u16 = Self::OWN_FIELDS - 1;
}

/// The transform messages archive each coordinate as its own member.
impl super::GameWire for UpdateTransformMessage {
    const NAME: &'static str = "UpdateTransformMessage";
    const MEMBERS: u16 = Self::OWN_FIELDS + 2;
}

impl super::GameWire for UpdateTransformWithParentMessage {
    const NAME: &'static str = "UpdateTransformWithParentMessage";
    const MEMBERS: u16 = Self::OWN_FIELDS + 2;
}
