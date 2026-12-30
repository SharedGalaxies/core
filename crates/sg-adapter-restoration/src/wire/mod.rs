//! The game message codec of SWG Restoration clients (`NetworkVersionId` `4.1.0.0`).
//!
//! Layouts follow the SOE `Archive` library: little-endian scalars, `u16`-prefixed narrow strings
//! and `u32`-prefixed UTF-16 strings. Every message implements [`GameWire`], which adds the operand
//! count and the message name CRC.

#[macro_use]
mod macros;

mod archive;
mod containers;
mod controller;
mod customization;
mod objects;
mod scene;
mod ship;
mod sui;

pub use archive::{Archive, ArchiveReader, ArchiveWriter, Quat, Unicode, Vec3, WireError};
pub use containers::{
    BitArray, DeltaMap, DeltaVec, EmptyContainer, MatchMakingId, StringId, WearableEntry,
};
pub use controller::{
    command, CommandQueueEnqueue, CommandQueueRemove, ControllerData, DataTransform,
    ObjControllerMessage, ObjectMenu, ObjectMenuItem, SocialMessage, SpatialChatMessage,
    CLIENT_TO_SERVER, SERVER_TO_CLIENT,
};
pub use customization::{decode_customization, encode_customization};
pub use objects::{
    creature_posture, BaselinesMessage, BuildingShared, BuildingSharedNp, CellShared, CellSharedNp,
    Creo1, Creo3, Creo4, Creo6, DeltasMessage, ObjectShared, ObjectSharedNp, ObjectType, Package,
    Play3, Play6, Play8, Play9, Private, Tano3, Tano6, WeaponShared, WeaponSharedNp,
    NUMBER_OF_ATTRIBUTES,
};
pub use scene::{
    ChatSystemMessage, ClientIdMsg, ClientPermissionsMessage, CmdSceneReady, CmdStartScene,
    ErrorMessage, LogoutMessage, ObjectMenuSelectMessage, PlayClientEffectLocMessage,
    PlayClientEffectObjectMessage, PlayMusicMessage, SceneCreateObjectByCrc, SceneDestroyObject,
    SceneEndBaselines, SelectCharacter, UpdateContainmentMessage, UpdateTransformMessage,
    UpdateTransformWithParentMessage,
};
pub use ship::{
    CreateProjectileMessage, PackedPosition, PackedRotation, PackedVelocity, Ship1, Ship3, Ship4,
    Ship6, ShipUpdateTransformMessage, FIRST_WEAPON_SLOT, MAX_PACKED_SPEED, MAX_SHIP_ID,
    NO_COMPONENT, SPACE_REACH,
};
pub use sui::{SuiCommand, SuiCreatePageMessage, SuiEventNotification, SuiForceClosePage};
pub(crate) use sui::{SuiStep, SUI_CLOSED_CANCEL, SUI_CLOSED_OK};

use sg_adapter_common::soe_udp::{swg_crc32, GameMessage};

/// The protocol version a Restoration client sends in [`ClientIdMsg`].
pub const NETWORK_VERSION_ID: &str = "4.1.0.0";

/// Refuses a client whose protocol version is not [`NETWORK_VERSION_ID`].
pub fn check_network_version(version: &str) -> Result<(), WireError> {
    expect_network_version(NETWORK_VERSION_ID, version)
}

pub(crate) fn expect_network_version(expected: &'static str, got: &str) -> Result<(), WireError> {
    if got == expected {
        Ok(())
    } else {
        Err(WireError::VersionMismatch {
            expected,
            got: got.to_owned(),
        })
    }
}

/// A top-level game message.
pub trait GameWire: Archive {
    /// The message name, whose CRC identifies the message on the wire.
    const NAME: &'static str;
    /// Serialized members, not counting the message name CRC.
    const MEMBERS: u16;
    const CRC: u32 = swg_crc32(Self::NAME.as_bytes());

    fn to_message(&self) -> GameMessage {
        let mut writer = ArchiveWriter::new();
        self.put(&mut writer);
        GameMessage::new(Self::MEMBERS + 1, Self::CRC, writer.into_bytes())
    }

    /// Decodes `message`, which must be of this type and carry nothing else.
    fn from_message(message: &GameMessage) -> Result<Self, WireError> {
        if message.cmd_crc != Self::CRC {
            return Err(WireError::UnexpectedMessage {
                expected: Self::NAME,
                got: message.cmd_crc,
            });
        }
        let mut reader = ArchiveReader::new(&message.body);
        let decoded = Self::get(&mut reader)?;
        reader.finish()?;
        Ok(decoded)
    }
}
