//! `ObjControllerMessage`: controller messages addressed to one object.

use sg_adapter_common::soe_udp::GameMessage;

use super::archive::{Archive, ArchiveReader, ArchiveWriter, Quat, Unicode, Vec3, WireError};
use super::GameWire;

/// Controller flags of a message from a client to the server: send, reliable, authoritative server.
pub const CLIENT_TO_SERVER: u32 = 0x23;
/// Controller flags of a message to the client that owns the object.
pub const SERVER_TO_CLIENT: u32 = 0x0B;

mod id {
    pub const DATA_TRANSFORM: u32 = 0x71;
    pub const DATA_TRANSFORM_WITH_PARENT: u32 = 0xF1;
    pub const ANIMATION_ACTION: u32 = 0xF2;
    pub const SPATIAL_CHAT_SEND: u32 = 0xF3;
    pub const SPATIAL_CHAT_RECEIVE: u32 = 0xF4;
    pub const COMMAND_QUEUE_ENQUEUE: u32 = 0x116;
    pub const COMMAND_QUEUE_REMOVE: u32 = 0x117;
    pub const SOCIAL_RECEIVE: u32 = 0x12E;
    pub const SOCIAL_SEND: u32 = 0x12F;
    pub const SET_POSTURE: u32 = 0x131;
    pub const TELEPORT_ACK: u32 = 0x13F;
    pub const OBJECT_MENU_REQUEST: u32 = 0x146;
    pub const OBJECT_MENU_RESPONSE: u32 = 0x147;
}

/// A movement update from the client that controls the object, or a teleport from the server.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DataTransform {
    pub sync_stamp: u32,
    pub sequence: i32,
    /// The cell that `position` is relative to, or `None` for the world.
    pub parent: Option<u64>,
    pub rotation: Quat,
    pub position: Vec3,
    pub speed: f32,
    pub look_at_yaw: f32,
    pub use_look_at_yaw: bool,
}

impl DataTransform {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.sync_stamp.put(writer);
        self.sequence.put(writer);
        if let Some(parent) = self.parent {
            parent.put(writer);
        }
        self.rotation.put(writer);
        self.position.put(writer);
        self.speed.put(writer);
        self.look_at_yaw.put(writer);
        self.use_look_at_yaw.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>, with_parent: bool) -> Result<Self, WireError> {
        Ok(Self {
            sync_stamp: Archive::get(reader)?,
            sequence: Archive::get(reader)?,
            parent: with_parent.then(|| u64::get(reader)).transpose()?,
            rotation: Archive::get(reader)?,
            position: Archive::get(reader)?,
            speed: Archive::get(reader)?,
            look_at_yaw: Archive::get(reader)?,
            use_look_at_yaw: Archive::get(reader)?,
        })
    }
}

archive_struct! {
    pub struct SpatialChatMessage {
        pub source: u64,
        pub target: u64,
        pub text: Unicode,
        pub flags: u32,
        pub volume: u16,
        pub chat_type: u16,
        pub mood: u16,
        /// Zero marks speech every species understands.
        pub language: u8,
        pub out_of_band: Unicode,
        pub source_name: Unicode,
    }

    /// An emote, identified by its row in the client's `social_types` table.
    pub struct SocialMessage {
        pub source: u64,
        pub target: u64,
        pub social_type: u32,
        /// Bit 0 allows the animation, bit 1 the chat text.
        pub flags: u8,
    }

    pub struct CommandQueueEnqueue {
        /// Zero for a command that bypasses the client's queue.
        pub sequence_id: u32,
        pub command: u32,
        pub target: u64,
        pub params: Unicode,
    }

    /// Lets the client drop a finished command from its queue.
    pub struct CommandQueueRemove {
        pub sequence_id: u32,
        pub wait_seconds: f32,
        pub status: u32,
        pub status_detail: u32,
    }

    /// The radial menu of an object: what the client offers by itself, or the server's answer.
    pub struct ObjectMenu {
        pub target: u64,
        /// The creature whose player opens the menu.
        pub requestor: u64,
        pub items: Vec<ObjectMenuItem>,
        /// The answer repeats that of the request.
        pub sequence: u8,
    }

    pub struct ObjectMenuItem {
        /// Counts from 1.
        pub id: u8,
        /// The item that this one is below, or 0.
        pub parent: u8,
        /// What choosing it means, as in [`ObjectMenuItem::USE`].
        pub item_type: u16,
        pub flags: u8,
        pub label: Unicode,
    }
}

impl ObjectMenuItem {
    /// `ITEM_USE`, which a double click chooses.
    pub const USE: u16 = 21;
    pub const ENABLED: u8 = 0b01;
    /// The client tells the server when the item is chosen.
    pub const SERVER_NOTIFY: u8 = 0b10;
}

impl SocialMessage {
    pub const ANIMATION_AND_TEXT: u8 = 0b11;
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControllerData {
    Transform(DataTransform),
    SpatialChatSend(SpatialChatMessage),
    SpatialChatReceive(SpatialChatMessage),
    SocialSend(SocialMessage),
    SocialReceive(SocialMessage),
    SetPosture {
        posture: u8,
        immediate: bool,
    },
    TeleportAck {
        sequence: i32,
    },
    CommandQueueEnqueue(CommandQueueEnqueue),
    CommandQueueRemove(CommandQueueRemove),
    /// The object plays an animation action, by its name.
    Animate(String),
    ObjectMenuRequest(ObjectMenu),
    ObjectMenuResponse(ObjectMenu),
    /// A controller message this codec does not interpret.
    Other {
        message: u32,
        data: Vec<u8>,
    },
}

impl ControllerData {
    fn id(&self) -> u32 {
        match self {
            Self::Transform(DataTransform { parent: None, .. }) => id::DATA_TRANSFORM,
            Self::Transform(_) => id::DATA_TRANSFORM_WITH_PARENT,
            Self::SpatialChatSend(_) => id::SPATIAL_CHAT_SEND,
            Self::SpatialChatReceive(_) => id::SPATIAL_CHAT_RECEIVE,
            Self::SocialSend(_) => id::SOCIAL_SEND,
            Self::SocialReceive(_) => id::SOCIAL_RECEIVE,
            Self::SetPosture { .. } => id::SET_POSTURE,
            Self::TeleportAck { .. } => id::TELEPORT_ACK,
            Self::CommandQueueEnqueue(_) => id::COMMAND_QUEUE_ENQUEUE,
            Self::CommandQueueRemove(_) => id::COMMAND_QUEUE_REMOVE,
            Self::Animate(_) => id::ANIMATION_ACTION,
            Self::ObjectMenuRequest(_) => id::OBJECT_MENU_REQUEST,
            Self::ObjectMenuResponse(_) => id::OBJECT_MENU_RESPONSE,
            Self::Other { message, .. } => *message,
        }
    }

    fn put(&self, writer: &mut ArchiveWriter) {
        match self {
            Self::Transform(transform) => transform.put(writer),
            Self::SpatialChatSend(chat) | Self::SpatialChatReceive(chat) => chat.put(writer),
            Self::SocialSend(social) | Self::SocialReceive(social) => social.put(writer),
            Self::SetPosture { posture, immediate } => {
                posture.put(writer);
                immediate.put(writer);
            }
            Self::TeleportAck { sequence } => sequence.put(writer),
            Self::CommandQueueEnqueue(command) => command.put(writer),
            Self::CommandQueueRemove(command) => command.put(writer),
            Self::Animate(action) => action.put(writer),
            Self::ObjectMenuRequest(menu) | Self::ObjectMenuResponse(menu) => menu.put(writer),
            Self::Other { data, .. } => writer.raw(data),
        }
    }

    fn get(message: u32, reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok(match message {
            id::DATA_TRANSFORM => Self::Transform(DataTransform::get(reader, false)?),
            id::DATA_TRANSFORM_WITH_PARENT => Self::Transform(DataTransform::get(reader, true)?),
            id::SPATIAL_CHAT_SEND => Self::SpatialChatSend(Archive::get(reader)?),
            id::SPATIAL_CHAT_RECEIVE => Self::SpatialChatReceive(Archive::get(reader)?),
            id::SOCIAL_SEND => Self::SocialSend(Archive::get(reader)?),
            id::SOCIAL_RECEIVE => Self::SocialReceive(Archive::get(reader)?),
            id::SET_POSTURE => Self::SetPosture {
                posture: Archive::get(reader)?,
                immediate: Archive::get(reader)?,
            },
            id::TELEPORT_ACK => Self::TeleportAck {
                sequence: Archive::get(reader)?,
            },
            id::COMMAND_QUEUE_ENQUEUE => Self::CommandQueueEnqueue(Archive::get(reader)?),
            id::COMMAND_QUEUE_REMOVE => Self::CommandQueueRemove(Archive::get(reader)?),
            id::ANIMATION_ACTION => Self::Animate(Archive::get(reader)?),
            id::OBJECT_MENU_REQUEST => Self::ObjectMenuRequest(Archive::get(reader)?),
            id::OBJECT_MENU_RESPONSE => Self::ObjectMenuResponse(Archive::get(reader)?),
            _ => Self::Other {
                message,
                data: reader.rest().to_vec(),
            },
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ObjControllerMessage {
    pub flags: u32,
    /// The object whose controller receives the message.
    pub oid: u64,
    pub value: f32,
    pub data: ControllerData,
}

impl ObjControllerMessage {
    pub fn from_client(oid: u64, data: ControllerData) -> Self {
        Self {
            flags: CLIENT_TO_SERVER,
            oid,
            value: 0.0,
            data,
        }
    }

    pub fn to_client(oid: u64, data: ControllerData) -> Self {
        Self {
            flags: SERVER_TO_CLIENT,
            oid,
            value: 0.0,
            data,
        }
    }
}

impl Archive for ObjControllerMessage {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.flags.put(writer);
        self.data.id().put(writer);
        self.oid.put(writer);
        self.value.put(writer);
        self.data.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let flags = Archive::get(reader)?;
        let message = Archive::get(reader)?;
        Ok(Self {
            flags,
            oid: Archive::get(reader)?,
            value: Archive::get(reader)?,
            data: ControllerData::get(message, reader)?,
        })
    }
}

/// The controller data follows the four members and is not counted.
impl GameWire for ObjControllerMessage {
    const NAME: &'static str = "ObjControllerMessage";
    const MEMBERS: u16 = 4;
}

impl From<ObjControllerMessage> for GameMessage {
    fn from(message: ObjControllerMessage) -> Self {
        message.to_message()
    }
}

/// Commands the client puts in its command queue for speech, emotes and postures.
pub mod command {
    use sg_adapter_common::soe_udp::swg_crc32;

    use super::{CommandQueueEnqueue, Unicode};

    // Command hashes are taken over the lower-case name.
    pub const SPATIAL_CHAT: u32 = swg_crc32(b"spatialchatinternal");
    pub const SOCIAL: u32 = swg_crc32(b"socialinternal");
    pub const STAND: u32 = swg_crc32(b"stand");
    pub const KNEEL: u32 = swg_crc32(b"kneel");
    pub const PRONE: u32 = swg_crc32(b"prone");
    pub const SIT: u32 = swg_crc32(b"sitserver");

    pub fn spatial_chat(text: &str) -> CommandQueueEnqueue {
        // Target, chat type, mood, flags and language precede the text.
        enqueue(SPATIAL_CHAT, format!("0 0 0 0 0 {text}"))
    }

    pub fn social(target: u64, social_type: u32) -> CommandQueueEnqueue {
        enqueue(SOCIAL, format!("{target} {social_type} 1 1"))
    }

    pub fn posture(command: u32) -> CommandQueueEnqueue {
        enqueue(command, String::new())
    }

    fn enqueue(command: u32, params: String) -> CommandQueueEnqueue {
        CommandQueueEnqueue {
            command,
            params: Unicode(params),
            ..Default::default()
        }
    }

    /// The text of a [`SPATIAL_CHAT`] command.
    pub fn spatial_chat_text(params: &str) -> Option<&str> {
        params.splitn(6, ' ').nth(5)
    }

    /// The target and social type of a [`SOCIAL`] command.
    pub fn social_target_and_type(params: &str) -> Option<(u64, u32)> {
        let mut params = params.split(' ');
        Some((params.next()?.parse().ok()?, params.next()?.parse().ok()?))
    }
}
