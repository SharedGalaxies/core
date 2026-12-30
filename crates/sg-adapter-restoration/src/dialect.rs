//! What differs between client versions.
//!
//! Restoration and SWG Source clients share the SOE session layer, scene setup, controller
//! messages, SUI pages and most baselines. [`ClientDialect`] collects the rest, so that the edge
//! adapter and the simulated client serve another client version by implementing this trait.

use sg_adapter_common::soe_udp::GameMessage;

use crate::social::RESTORATION_EMOTES;
use crate::wire::{
    BaselinesMessage, BuildingShared, ClientPermissionsMessage, Creo1, Creo3, Creo4, Creo6,
    DeltaMap, DeltaVec, GameWire, ObjectShared, Package, Ship3, Tano3, Tano6,
    UpdateTransformMessage, UpdateTransformWithParentMessage, WeaponShared, WearableEntry,
    WireError, NETWORK_VERSION_ID, NUMBER_OF_ATTRIBUTES,
};

/// Attribute values of a visitor, who has no combat stats in a Shared Space.
pub(crate) const FULL_ATTRIBUTE: i32 = 100;
/// Clients show the health bars of creatures that have hit points only.
pub const CREATURE_HIT_POINTS: i32 = 1000;

/// The transform of an object, as sent to clients that do not control it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ObjectTransform {
    pub oid: u64,
    /// The cell that `position` is relative to, or `None` for the world.
    pub cell_oid: Option<u64>,
    pub position: [f32; 3],
    pub yaw: f32,
    pub speed: f32,
    pub sequence: i32,
}

/// What a character has learned at home, for its own client's windows. Shared Spaces ignore it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CharacterSheet {
    pub level: i16,
    /// The profession, as in "entertainer_1a".
    pub skill_template: String,
    /// The skill whose title follows the name.
    pub title: String,
    /// Row of the client's role icon table.
    pub role_icon: i32,
    pub skills: Vec<String>,
    pub commands: Vec<String>,
    /// Health, constitution, action, stamina, mind and willpower. Empty for the neutral values.
    pub attributes: Vec<i32>,
}

/// The fields of a creature that travel in packages whose layout depends on the client version.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CreatureDetails {
    /// The outfit observers build. Every template must exist on the client.
    pub wearables: Vec<WearableEntry>,
    /// Sent to the creature's owner only, in metres per second.
    pub run_speed: f32,
    /// The animation mood observers see. Empty for the usual one, and [`READY_MOOD`] for a drawn weapon.
    pub mood: String,
    pub sheet: CharacterSheet,
    /// Object id of the weapon in hand, or 0.
    pub weapon: u64,
}

/// What a client may do after its login, as told by `ClientPermissionsMessage`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ClientPermissions {
    pub can_login: bool,
    pub can_create_regular_character: bool,
    pub can_create_jedi_character: bool,
    pub can_skip_tutorial: bool,
    /// Restoration clients have no such permission.
    pub is_admin: bool,
}

impl ClientPermissions {
    /// A visitor plays the character it has and nothing more.
    pub const VISITOR: Self = Self {
        can_login: true,
        can_create_regular_character: false,
        can_create_jedi_character: false,
        can_skip_tutorial: false,
        is_admin: false,
    };
}

/// The shared `CREO3` fields exchanged between adapter and dialect.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedCreatureFields {
    pub name: String,
    pub appearance: String,
    pub posture: u8,
    pub scale: f32,
}

/// The shared fields of tangible objects and weapons exchanged between adapter and dialect.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedTangibleFields {
    /// Empty for the name that the client's template has.
    pub name: String,
    pub appearance: String,
}

impl SharedTangibleFields {
    /// An item without a name of its own.
    pub fn plain(appearance: &str) -> Self {
        Self {
            name: String::new(),
            appearance: appearance.to_owned(),
        }
    }
}

/// The shared fields of a ship exchanged between adapter and dialect.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SharedShipFields {
    pub name: String,
    /// The CRC of the chassis name.
    pub chassis: u32,
    pub gauges: Gauges,
    /// The chassis slots that have a component.
    pub slots: Vec<i32>,
}

/// What a client shows of the state of a ship: how much there is of each, and how much there can be.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Gauges {
    pub hull: (f32, f32),
    pub shield_front: (f32, f32),
    pub shield_back: (f32, f32),
}

impl Default for Gauges {
    fn default() -> Self {
        let full = (100.0, 100.0);
        Self {
            hull: full,
            shield_front: full,
            shield_back: full,
        }
    }
}

/// How quickly a ship glides back into the direction of its nose, as in the client's own test ship.
pub const SLIDE_DAMPENER: f32 = 1.85;
/// The state of a component that nothing has happened to.
pub const WHOLE_COMPONENT: f32 = 100.0;

/// The mood of somebody who stands with their weapon drawn, which clients show as being in combat.
pub const READY_MOOD: &str = "ready";

/// The observer fields that follow from a mood: whether to show combat, and the animation mood.
#[must_use]
pub fn stance(mood: &str) -> (bool, String) {
    if mood == READY_MOOD {
        (true, String::new())
    } else {
        (false, mood.to_owned())
    }
}

/// The version-specific part of the protocol.
pub trait ClientDialect: Send + Sync + 'static {
    /// The version the client must send in `ClientIdMsg`.
    const NETWORK_VERSION_ID: &'static str;
    /// Emote names in the order of the client's `social_types` table, one per line.
    const EMOTES: &'static str;

    /// Leaves out what this client version has no field for.
    fn encode_permissions(permissions: &ClientPermissions) -> GameMessage;

    /// Decodes a message made by [`encode_permissions`](Self::encode_permissions). Every byte must
    /// be accounted for.
    fn decode_permissions(message: &GameMessage) -> Result<ClientPermissions, WireError>;

    fn encode_transform(transform: &ObjectTransform) -> GameMessage;

    /// Decodes a message made by [`encode_transform`](Self::encode_transform), or returns `None`
    /// for any other message.
    fn decode_transform(message: &GameMessage) -> Result<Option<ObjectTransform>, WireError>;

    /// `CREO` packages 1 and 4, which only the creature's owner receives.
    fn owner_baselines(oid: u64, details: &CreatureDetails) -> Vec<BaselinesMessage>;

    /// `CREO` package 6, which everyone receives.
    fn observer_baseline(oid: u64, details: &CreatureDetails) -> BaselinesMessage;

    /// Reads a `CREO` package 1, 4 or 6 into `details`.
    fn read_creature_baseline(
        baseline: &BaselinesMessage,
        details: &mut CreatureDetails,
    ) -> Result<(), WireError>;

    /// The fields of `CREO` package 6 with the attributes of a creature, and with their maximums.
    /// Observers see them as bars.
    fn attribute_fields() -> Option<(u16, u16)>;

    /// `CREO` package 3 (creature shared state; differs in `Tano3::condition` width across forks).
    fn creature_shared_baseline(oid: u64, fields: &SharedCreatureFields) -> BaselinesMessage {
        Creo3 {
            base: Tano3 {
                base: ObjectShared {
                    name: fields.name.as_str().into(),
                    ..Default::default()
                },
                appearance_data: fields.appearance.clone(),
                max_hit_points: CREATURE_HIT_POINTS,
                visible: true,
                ..Default::default()
            },
            posture: fields.posture,
            scale: fields.scale,
            ..Default::default()
        }
        .baseline(oid)
    }

    /// Reads `CREO` package 3.
    fn read_creature_shared(
        baseline: &BaselinesMessage,
    ) -> Result<SharedCreatureFields, WireError> {
        let shared = baseline.decode::<Creo3>()?;
        Ok(SharedCreatureFields {
            name: shared.base.base.name.0,
            appearance: shared.base.appearance_data,
            posture: shared.posture,
            scale: shared.scale,
        })
    }

    /// `TANO` package 3 (tangible shared state).
    fn tangible_shared_baseline(oid: u64, fields: &SharedTangibleFields) -> BaselinesMessage {
        Tano3 {
            base: ObjectShared {
                name: fields.name.as_str().into(),
                ..Default::default()
            },
            appearance_data: fields.appearance.clone(),
            visible: true,
            ..Default::default()
        }
        .baseline(oid)
    }

    /// `WEAO` package 3 (weapon shared state).
    fn weapon_shared_baseline(oid: u64, fields: &SharedTangibleFields) -> BaselinesMessage {
        WeaponShared {
            base: Tano3 {
                base: ObjectShared {
                    name: fields.name.as_str().into(),
                    ..Default::default()
                },
                appearance_data: fields.appearance.clone(),
                visible: true,
                ..Default::default()
            },
            attack_speed: 1.0,
            max_range: 64.0,
            ..Default::default()
        }
        .baseline(oid)
    }

    /// Reads `TANO` package 3.
    fn read_tangible_shared(
        baseline: &BaselinesMessage,
    ) -> Result<SharedTangibleFields, WireError> {
        let shared = baseline.decode::<Tano3>()?;
        Ok(SharedTangibleFields {
            name: shared.base.name.0,
            appearance: shared.appearance_data,
        })
    }

    /// Reads `WEAO` package 3.
    fn read_weapon_shared(baseline: &BaselinesMessage) -> Result<SharedTangibleFields, WireError> {
        let shared = baseline.decode::<WeaponShared>()?.base;
        Ok(SharedTangibleFields {
            name: shared.base.name.0,
            appearance: shared.appearance_data,
        })
    }

    /// `SHIP` package 3 (ship shared state).
    fn ship_shared_baseline(oid: u64, fields: &SharedShipFields) -> BaselinesMessage {
        let each = |value: f32| DeltaMap(fields.slots.iter().map(|slot| (*slot, value)).collect());
        let gauges = fields.gauges;
        Ship3 {
            base: Tano3 {
                base: ObjectShared {
                    name: fields.name.as_str().into(),
                    ..Default::default()
                },
                visible: true,
                ..Default::default()
            },
            slide_dampener: SLIDE_DAMPENER,
            hull: gauges.hull.0,
            hull_max: gauges.hull.1,
            chassis: fields.chassis,
            components: each(WHOLE_COMPONENT),
            components_max: each(WHOLE_COMPONENT),
            shield_front_max: gauges.shield_front.1,
            shield_back_max: gauges.shield_back.1,
            ..Default::default()
        }
        .baseline(oid)
    }

    /// Reads `SHIP` package 3. How full the shields are is in another one.
    fn read_ship_shared(baseline: &BaselinesMessage) -> Result<SharedShipFields, WireError> {
        let shared = baseline.decode::<Ship3>()?;
        Ok(SharedShipFields {
            name: shared.base.base.name.0,
            chassis: shared.chassis,
            gauges: Gauges {
                hull: (shared.hull, shared.hull_max),
                shield_front: (0.0, shared.shield_front_max),
                shield_back: (0.0, shared.shield_back_max),
            },
            slots: shared.components.0.iter().map(|(slot, _)| *slot).collect(),
        })
    }

    /// `BUIO` package 3 (building shared state).
    fn building_shared_baseline(oid: u64) -> BaselinesMessage {
        BuildingShared {
            base: Tano3 {
                visible: true,
                ..Default::default()
            },
        }
        .baseline(oid)
    }

    /// Validates `BUIO` package 3.
    fn read_building_shared(baseline: &BaselinesMessage) -> Result<(), WireError> {
        baseline.decode::<BuildingShared>()?;
        Ok(())
    }
}

/// SWG Restoration `4.1.0.0`.
#[derive(Clone, Copy, Debug)]
pub struct Restoration;

impl ClientDialect for Restoration {
    const NETWORK_VERSION_ID: &'static str = NETWORK_VERSION_ID;
    const EMOTES: &'static str = RESTORATION_EMOTES;

    fn encode_permissions(permissions: &ClientPermissions) -> GameMessage {
        ClientPermissionsMessage {
            can_login: permissions.can_login,
            can_create_regular_character: permissions.can_create_regular_character,
            can_create_jedi_character: permissions.can_create_jedi_character,
            can_skip_tutorial: permissions.can_skip_tutorial,
        }
        .to_message()
    }

    fn decode_permissions(message: &GameMessage) -> Result<ClientPermissions, WireError> {
        let permissions = ClientPermissionsMessage::from_message(message)?;
        Ok(ClientPermissions {
            can_login: permissions.can_login,
            can_create_regular_character: permissions.can_create_regular_character,
            can_create_jedi_character: permissions.can_create_jedi_character,
            can_skip_tutorial: permissions.can_skip_tutorial,
            is_admin: false,
        })
    }

    fn encode_transform(transform: &ObjectTransform) -> GameMessage {
        let ObjectTransform {
            oid,
            position: pos,
            sequence,
            speed,
            yaw,
            ..
        } = *transform;
        match transform.cell_oid {
            Some(cell_oid) => UpdateTransformWithParentMessage {
                cell_oid,
                oid,
                pos,
                sequence,
                speed,
                yaw,
                look_at_yaw: 0.0,
                use_look_at_yaw: 0,
            }
            .to_message(),
            None => UpdateTransformMessage {
                oid,
                pos,
                sequence,
                speed,
                yaw,
                look_at_yaw: 0.0,
                use_look_at_yaw: 0,
            }
            .to_message(),
        }
    }

    fn decode_transform(message: &GameMessage) -> Result<Option<ObjectTransform>, WireError> {
        if message.cmd_crc == UpdateTransformMessage::CRC {
            let update = UpdateTransformMessage::from_message(message)?;
            Ok(Some(ObjectTransform {
                oid: update.oid,
                cell_oid: None,
                position: update.pos,
                yaw: update.yaw,
                speed: update.speed,
                sequence: update.sequence,
            }))
        } else if message.cmd_crc == UpdateTransformWithParentMessage::CRC {
            let update = UpdateTransformWithParentMessage::from_message(message)?;
            Ok(Some(ObjectTransform {
                oid: update.oid,
                cell_oid: Some(update.cell_oid),
                position: update.pos,
                yaw: update.yaw,
                speed: update.speed,
                sequence: update.sequence,
            }))
        } else {
            Ok(None)
        }
    }

    fn owner_baselines(oid: u64, details: &CreatureDetails) -> Vec<BaselinesMessage> {
        let movement = Creo4 {
            accel_percent: 1.0,
            accel_scale: 1.0,
            attribute_bonus: DeltaVec(vec![0; NUMBER_OF_ATTRIBUTES]),
            attribute_wounds: DeltaVec(vec![0; NUMBER_OF_ATTRIBUTES]),
            movement_scale: 1.0,
            run_speed: details.run_speed,
            slope_mod_angle: 0.454,
            slope_mod_percent: 0.0125,
            turn_scale: 1.0,
            walk_speed: 1.549,
            water_mod_percent: 0.75,
            ..Default::default()
        };
        vec![Creo1::default().baseline(oid), movement.baseline(oid)]
    }

    fn observer_baseline(oid: u64, details: &CreatureDetails) -> BaselinesMessage {
        let attributes = || DeltaVec(vec![FULL_ATTRIBUTE; NUMBER_OF_ATTRIBUTES]);
        let (in_combat, animation_mood) = stance(&details.mood);
        Creo6 {
            base: Tano6 {
                in_combat,
                ..Default::default()
            },
            movement_percent: 1.0,
            level: 1,
            animation_mood,
            current_weapon: details.weapon,
            attributes: attributes(),
            max_attributes: attributes(),
            unmodified_max_attributes: attributes(),
            wearables: DeltaVec(details.wearables.clone()),
            cover_visibility: true,
            hologram_type: -1,
            visible_on_map_and_radar: true,
            ..Default::default()
        }
        .baseline(oid)
    }

    fn attribute_fields() -> Option<(u16, u16)> {
        let maximums = Creo6::index_of("max_attributes")?;
        Some((Creo6::index_of("attributes")?, maximums))
    }

    fn read_creature_baseline(
        baseline: &BaselinesMessage,
        details: &mut CreatureDetails,
    ) -> Result<(), WireError> {
        if baseline.is::<Creo6>() {
            let seen = baseline.decode::<Creo6>()?;
            details.wearables = seen.wearables.0;
            details.mood = if seen.base.in_combat && seen.animation_mood.is_empty() {
                READY_MOOD.to_owned()
            } else {
                seen.animation_mood
            };
            details.weapon = seen.current_weapon;
        } else if baseline.is::<Creo4>() {
            details.run_speed = baseline.decode::<Creo4>()?.run_speed;
        } else {
            baseline.decode::<Creo1>()?;
        }
        Ok(())
    }
}
