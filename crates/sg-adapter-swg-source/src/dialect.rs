//! SWG Source (`20100225-17:43`) client wire dialect.
//!
//! Compared to SWG Restoration (`4.1.0.0`), the SWG Source client differs in:
//! - [`NETWORK_VERSION_ID`] (`"20100225-17:43"`)
//! - A fifth permission, `isAdmin`, in [`SourceClientPermissionsMessage`]
//! - Compressed `i16`/`i8` [`SourceUpdateTransformMessage`] (`pos * 4`) and
//!   [`SourceUpdateTransformWithParentMessage`] (`pos * 8`), with yaw scaled by `16.0`,
//!   `look_at_yaw: i8`, and `use_look_at_yaw: u8`
//! - 4-field [`SourceCreo1`], 16-field [`SourceCreo4`], and 35-field [`SourceCreo6`] baseline
//!   packages with 6 core HAM attributes instead of Restoration's 13
//! - A 32-bit condition in everything tangible, ships ([`SourceShip3`]) included
//! - Its own `social_types` emote table ([`SWG_SOURCE_EMOTES`])

use std::f32::consts::{PI, TAU};

use sg_adapter_common::soe_udp::GameMessage;
use sg_adapter_restoration::dialect::{
    stance, CharacterSheet, ClientDialect, ClientPermissions, CreatureDetails, Gauges,
    ObjectTransform, SharedCreatureFields, SharedShipFields, SharedTangibleFields,
    CREATURE_HIT_POINTS, READY_MOOD, SLIDE_DAMPENER, WHOLE_COMPONENT,
};
use sg_adapter_restoration::wire::{
    BaselinesMessage, ClientPermissionsMessage, DeltaMap, DeltaVec, EmptyContainer, GameWire,
    ObjectShared, Package, Private, Tano6, UpdateTransformMessage,
    UpdateTransformWithParentMessage, WearableEntry, WireError,
};
use sg_adapter_restoration::{archive_struct, baseline_packages};

/// Protocol version sent by SWG Source clients in `ClientIdMsg`.
pub const NETWORK_VERSION_ID: &str = "20100225-17:43";

/// Number of core HAM attributes in SWG Source `CREO` baselines.
pub const NUMBER_OF_ATTRIBUTES: usize = 6;

/// Neutral attribute value for visitors in a Shared Space (no Origin combat stats).
const FULL_ATTRIBUTE: i32 = 100;

fn attributes_of(sheet: &CharacterSheet) -> Vec<i32> {
    let known = sheet.attributes.iter().copied();
    known
        .chain(std::iter::repeat(FULL_ATTRIBUTE))
        .take(NUMBER_OF_ATTRIBUTES)
        .collect()
}

/// Fixed-point position multiplier for world-space `UpdateTransformMessage` coordinates (`1/4 m`).
pub const WORLD_POSITION_SCALE: f32 = 4.0;

/// Fixed-point position multiplier for cell-local `UpdateTransformWithParentMessage` coordinates (`1/8 m`).
pub const CELL_POSITION_SCALE: f32 = 8.0;

/// Fixed-point yaw multiplier (`theta * 16`, radians -> `i8`).
pub const YAW_SCALE: f32 = 16.0;

/// Emote names of the SWG Source `20100225-17:43` client in `social_types` order (1-based).
pub const SWG_SOURCE_EMOTES: &str = include_str!("../data/social_types.txt");

/// Validates that a client's reported `NetworkVersionId` matches [`NETWORK_VERSION_ID`].
pub fn check_network_version(version: &str) -> Result<(), WireError> {
    if version == NETWORK_VERSION_ID {
        Ok(())
    } else {
        Err(WireError::VersionMismatch {
            expected: NETWORK_VERSION_ID,
            got: version.to_owned(),
        })
    }
}

archive_struct! {
    /// SWG Source `ClientPermissionsMessage`, which ends with `isAdmin`.
    pub struct SourceClientPermissionsMessage {
        pub can_login: bool,
        pub can_create_regular_character: bool,
        pub can_create_jedi_character: bool,
        pub can_skip_tutorial: bool,
        pub is_admin: bool,
    }

    /// SWG Source world-space `UpdateTransformMessage` with compressed `i16`/`i8` kinematics.
    pub struct SourceUpdateTransformMessage {
        pub oid: u64,
        pub pos_x: i16,
        pub pos_y: i16,
        pub pos_z: i16,
        pub sequence: i32,
        pub speed: i8,
        pub yaw: i8,
        pub look_at_yaw: i8,
        pub use_look_at_yaw: u8,
    }

    /// SWG Source cell-local `UpdateTransformWithParentMessage` with compressed `i16`/`i8` kinematics.
    pub struct SourceUpdateTransformWithParentMessage {
        pub cell_oid: u64,
        pub oid: u64,
        pub pos_x: i16,
        pub pos_y: i16,
        pub pos_z: i16,
        pub sequence: i32,
        pub speed: i8,
        pub yaw: i8,
        pub look_at_yaw: i8,
        pub use_look_at_yaw: u8,
    }
}

impl GameWire for SourceClientPermissionsMessage {
    const NAME: &'static str = ClientPermissionsMessage::NAME;
    const MEMBERS: u16 = Self::OWN_FIELDS;
}

impl GameWire for SourceUpdateTransformMessage {
    const NAME: &'static str = UpdateTransformMessage::NAME;
    const MEMBERS: u16 = Self::OWN_FIELDS;
}

impl GameWire for SourceUpdateTransformWithParentMessage {
    const NAME: &'static str = UpdateTransformWithParentMessage::NAME;
    const MEMBERS: u16 = Self::OWN_FIELDS;
}

impl SourceUpdateTransformMessage {
    /// Encodes a world-space [`ObjectTransform`] using SWG Source's `pos * 4` and `yaw * 16`
    /// fixed-point compression.
    pub fn from_transform(transform: &ObjectTransform) -> Self {
        Self {
            oid: transform.oid,
            pos_x: quantize_pos(transform.position[0], WORLD_POSITION_SCALE),
            pos_y: quantize_pos(transform.position[1], WORLD_POSITION_SCALE),
            pos_z: quantize_pos(transform.position[2], WORLD_POSITION_SCALE),
            sequence: transform.sequence,
            speed: quantize_speed(transform.speed),
            yaw: quantize_yaw(transform.yaw),
            look_at_yaw: 0,
            use_look_at_yaw: 0,
        }
    }

    /// Decodes back into an [`ObjectTransform`] with `cell_oid = None`.
    pub fn to_transform(&self) -> ObjectTransform {
        ObjectTransform {
            oid: self.oid,
            cell_oid: None,
            position: [
                f32::from(self.pos_x) / WORLD_POSITION_SCALE,
                f32::from(self.pos_y) / WORLD_POSITION_SCALE,
                f32::from(self.pos_z) / WORLD_POSITION_SCALE,
            ],
            yaw: f32::from(self.yaw) / YAW_SCALE,
            speed: f32::from(self.speed),
            sequence: self.sequence,
        }
    }
}

impl SourceUpdateTransformWithParentMessage {
    /// Encodes a cell-local [`ObjectTransform`] using SWG Source's `pos * 8` and `yaw * 16`
    /// fixed-point compression.
    pub fn from_transform(cell_oid: u64, transform: &ObjectTransform) -> Self {
        Self {
            cell_oid,
            oid: transform.oid,
            pos_x: quantize_pos(transform.position[0], CELL_POSITION_SCALE),
            pos_y: quantize_pos(transform.position[1], CELL_POSITION_SCALE),
            pos_z: quantize_pos(transform.position[2], CELL_POSITION_SCALE),
            sequence: transform.sequence,
            speed: quantize_speed(transform.speed),
            yaw: quantize_yaw(transform.yaw),
            look_at_yaw: 0,
            use_look_at_yaw: 0,
        }
    }

    /// Decodes back into an [`ObjectTransform`] with `cell_oid = Some(self.cell_oid)`.
    pub fn to_transform(&self) -> ObjectTransform {
        ObjectTransform {
            oid: self.oid,
            cell_oid: Some(self.cell_oid),
            position: [
                f32::from(self.pos_x) / CELL_POSITION_SCALE,
                f32::from(self.pos_y) / CELL_POSITION_SCALE,
                f32::from(self.pos_z) / CELL_POSITION_SCALE,
            ],
            yaw: f32::from(self.yaw) / YAW_SCALE,
            speed: f32::from(self.speed),
            sequence: self.sequence,
        }
    }
}

baseline_packages! {
    /// SWG Source `CREO` 1 (4 fields): includes `unmodified_max_attributes` in owner private state.
    SourceCreo1(CREATURE, 1) extends Private {
        bank_balance: i32,
        cash_balance: i32,
        unmodified_max_attributes: DeltaVec<i32>,
        skills: DeltaVec<String>,
    }

    /// SWG Source `CREO` 4 (16 fields): owner movement parameters and skills (`movement_percent`
    /// lives here rather than in `CREO` 6, and `attribute_wounds` is absent).
    SourceCreo4(CREATURE, 4) extends Private {
        accel_percent: f32,
        accel_scale: f32,
        attribute_bonus: DeltaVec<i32>,
        skill_mods: DeltaMap<String, (i32, i32)>,
        movement_percent: f32,
        movement_scale: f32,
        performance_listen_target: u64,
        run_speed: f32,
        slope_mod_angle: f32,
        slope_mod_percent: f32,
        turn_scale: f32,
        walk_speed: f32,
        water_mod_percent: f32,
        group_mission_critical_objects: DeltaVec<(u64, u64)>,
        commands: DeltaMap<String, i32>,
        total_level_xp: i32,
    }

    /// SWG Source `TANO` 3 (13 fields): `m_condition` is 32-bit `int` (not Restoration's `int64`).
    SourceTano3(TANGIBLE, 3) extends ObjectShared {
        pvp_faction: u32,
        pvp_type: i32,
        appearance_data: String,
        components: DeltaVec<i32>,
        condition: i32,
        count: i32,
        damage_taken: i32,
        max_hit_points: i32,
        visible: bool,
    }

    /// SWG Source `WEAO` 3 extending `SourceTano3` (`i32` condition).
    SourceWeaponShared(WEAPON, 3) extends SourceTano3 {
        attack_speed: f32,
        accuracy: i32,
        min_range: f32,
        max_range: f32,
        damage_type: i32,
        elemental_type: i32,
        elemental_value: i32,
    }

    /// SWG Source `CREO` 3 (19 fields) extending `SourceTano3` (`i32` condition).
    SourceCreo3(CREATURE, 3) extends SourceTano3 {
        posture: u8,
        rank: u8,
        master: u64,
        scale: f32,
        shock_wounds: i32,
        states: u64,
    }

    /// SWG Source `BUIO` 3 (13 fields) extending `SourceTano3` (`i32` condition).
    SourceBuildingShared(BUILDING, 3) extends SourceTano3 {}

    /// SWG Source `SHIP` 3 (24 fields) extending `SourceTano3` (`i32` condition). Its own fields are
    /// those of Restoration, so changes to them have the same index.
    SourceShip3(SHIP, 3) extends SourceTano3 {
        slide_dampener: f32,
        hull: f32,
        hull_max: f32,
        chassis: u32,
        armor_max: DeltaMap<i32, f32>,
        armor: DeltaMap<i32, f32>,
        components: DeltaMap<i32, f32>,
        components_max: DeltaMap<i32, f32>,
        component_flags: DeltaMap<i32, i32>,
        shield_front_max: f32,
        shield_back_max: f32,
    }

    /// SWG Source `CREO` 6 (35 fields): observer creature baseline with filtered wearables.
    SourceCreo6(CREATURE, 6) extends Tano6 {
        level: i16,
        level_health_granted: i32,
        animating_skill_data: String,
        animation_mood: String,
        current_weapon: u64,
        group: u64,
        group_inviter: ((u64, String), u64),
        guild_id: i32,
        look_at_target: u64,
        intended_target: u64,
        mood: u8,
        performance_start_time: i32,
        performance_type: i32,
        attributes: DeltaVec<i32>,
        max_attributes: DeltaVec<i32>,
        wearables: DeltaVec<WearableEntry>,
        alternate_appearance: String,
        cover_visibility: bool,
        buffs: EmptyContainer,
        client_uses_animation_locomotion: bool,
        difficulty: u8,
        hologram_type: i32,
        visible_on_map_and_radar: bool,
        is_beast: bool,
        force_show_ham: bool,
        appearance_wearables: DeltaVec<WearableEntry>,
        decoy_origin: u64,
    }
}

/// SWG Source `20100225-17:43` [`ClientDialect`] for the UDP Edge Origin Adapter.
#[derive(Clone, Copy, Debug)]
pub struct SwgSourceDialect;

impl ClientDialect for SwgSourceDialect {
    const NETWORK_VERSION_ID: &'static str = NETWORK_VERSION_ID;
    const EMOTES: &'static str = SWG_SOURCE_EMOTES;

    fn encode_permissions(permissions: &ClientPermissions) -> GameMessage {
        SourceClientPermissionsMessage {
            can_login: permissions.can_login,
            can_create_regular_character: permissions.can_create_regular_character,
            can_create_jedi_character: permissions.can_create_jedi_character,
            can_skip_tutorial: permissions.can_skip_tutorial,
            is_admin: permissions.is_admin,
        }
        .to_message()
    }

    fn decode_permissions(message: &GameMessage) -> Result<ClientPermissions, WireError> {
        let permissions = SourceClientPermissionsMessage::from_message(message)?;
        Ok(ClientPermissions {
            can_login: permissions.can_login,
            can_create_regular_character: permissions.can_create_regular_character,
            can_create_jedi_character: permissions.can_create_jedi_character,
            can_skip_tutorial: permissions.can_skip_tutorial,
            is_admin: permissions.is_admin,
        })
    }

    fn encode_transform(transform: &ObjectTransform) -> GameMessage {
        match transform.cell_oid {
            Some(cell_oid) => {
                SourceUpdateTransformWithParentMessage::from_transform(cell_oid, transform)
                    .to_message()
            }
            None => SourceUpdateTransformMessage::from_transform(transform).to_message(),
        }
    }

    fn decode_transform(message: &GameMessage) -> Result<Option<ObjectTransform>, WireError> {
        if message.cmd_crc == SourceUpdateTransformMessage::CRC {
            Ok(Some(
                SourceUpdateTransformMessage::from_message(message)?.to_transform(),
            ))
        } else if message.cmd_crc == SourceUpdateTransformWithParentMessage::CRC {
            Ok(Some(
                SourceUpdateTransformWithParentMessage::from_message(message)?.to_transform(),
            ))
        } else {
            Ok(None)
        }
    }

    fn owner_baselines(oid: u64, details: &CreatureDetails) -> Vec<BaselinesMessage> {
        let private = SourceCreo1 {
            unmodified_max_attributes: DeltaVec(attributes_of(&details.sheet)),
            skills: DeltaVec(details.sheet.skills.clone()),
            ..Default::default()
        };
        let movement = SourceCreo4 {
            accel_percent: 1.0,
            accel_scale: 1.0,
            attribute_bonus: DeltaVec(vec![0; NUMBER_OF_ATTRIBUTES]),
            movement_percent: 1.0,
            movement_scale: 1.0,
            run_speed: details.run_speed,
            slope_mod_angle: 0.454,
            slope_mod_percent: 1.0,
            turn_scale: 1.0,
            walk_speed: 1.549,
            water_mod_percent: 0.75,
            commands: DeltaMap(
                details
                    .sheet
                    .commands
                    .iter()
                    .map(|name| (name.clone(), 1))
                    .collect(),
            ),
            ..Default::default()
        };
        vec![private.baseline(oid), movement.baseline(oid)]
    }

    fn observer_baseline(oid: u64, details: &CreatureDetails) -> BaselinesMessage {
        let attributes = || DeltaVec(attributes_of(&details.sheet));
        let (in_combat, animation_mood) = stance(&details.mood);
        SourceCreo6 {
            base: Tano6 {
                in_combat,
                ..Default::default()
            },
            level: details.sheet.level.max(1),
            animation_mood,
            current_weapon: details.weapon,
            attributes: attributes(),
            max_attributes: attributes(),
            wearables: DeltaVec(details.wearables.clone()),
            cover_visibility: true,
            hologram_type: -1,
            visible_on_map_and_radar: true,
            ..Default::default()
        }
        .baseline(oid)
    }

    fn attribute_fields() -> Option<(u16, u16)> {
        let maximums = SourceCreo6::index_of("max_attributes")?;
        Some((SourceCreo6::index_of("attributes")?, maximums))
    }

    fn read_creature_baseline(
        baseline: &BaselinesMessage,
        details: &mut CreatureDetails,
    ) -> Result<(), WireError> {
        if baseline.is::<SourceCreo6>() {
            let seen = baseline.decode::<SourceCreo6>()?;
            details.wearables = seen.wearables.0;
            details.mood = if seen.base.in_combat && seen.animation_mood.is_empty() {
                READY_MOOD.to_owned()
            } else {
                seen.animation_mood
            };
            details.weapon = seen.current_weapon;
        } else if baseline.is::<SourceCreo4>() {
            details.run_speed = baseline.decode::<SourceCreo4>()?.run_speed;
        } else if baseline.is::<SourceCreo1>() {
            baseline.decode::<SourceCreo1>()?;
        } else {
            return Err(WireError::Invalid("baseline package"));
        }
        Ok(())
    }

    fn creature_shared_baseline(oid: u64, fields: &SharedCreatureFields) -> BaselinesMessage {
        SourceCreo3 {
            base: SourceTano3 {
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

    fn read_creature_shared(
        baseline: &BaselinesMessage,
    ) -> Result<SharedCreatureFields, WireError> {
        let shared = baseline.decode::<SourceCreo3>()?;
        Ok(SharedCreatureFields {
            name: shared.base.base.name.0,
            appearance: shared.base.appearance_data,
            posture: shared.posture,
            scale: shared.scale,
        })
    }

    fn tangible_shared_baseline(oid: u64, fields: &SharedTangibleFields) -> BaselinesMessage {
        SourceTano3 {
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

    fn weapon_shared_baseline(oid: u64, fields: &SharedTangibleFields) -> BaselinesMessage {
        SourceWeaponShared {
            base: SourceTano3 {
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

    fn read_tangible_shared(
        baseline: &BaselinesMessage,
    ) -> Result<SharedTangibleFields, WireError> {
        let shared = baseline.decode::<SourceTano3>()?;
        Ok(SharedTangibleFields {
            name: shared.base.name.0,
            appearance: shared.appearance_data,
        })
    }

    fn read_weapon_shared(baseline: &BaselinesMessage) -> Result<SharedTangibleFields, WireError> {
        let shared = baseline.decode::<SourceWeaponShared>()?.base;
        Ok(SharedTangibleFields {
            name: shared.base.name.0,
            appearance: shared.appearance_data,
        })
    }

    fn ship_shared_baseline(oid: u64, fields: &SharedShipFields) -> BaselinesMessage {
        let each = |value: f32| DeltaMap(fields.slots.iter().map(|slot| (*slot, value)).collect());
        let gauges = fields.gauges;
        SourceShip3 {
            base: SourceTano3 {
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

    fn read_ship_shared(baseline: &BaselinesMessage) -> Result<SharedShipFields, WireError> {
        let shared = baseline.decode::<SourceShip3>()?;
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

    fn building_shared_baseline(oid: u64) -> BaselinesMessage {
        SourceBuildingShared {
            base: SourceTano3 {
                visible: true,
                ..Default::default()
            },
        }
        .baseline(oid)
    }

    fn read_building_shared(baseline: &BaselinesMessage) -> Result<(), WireError> {
        baseline.decode::<SourceBuildingShared>()?;
        Ok(())
    }
}

fn quantize_pos(meters: f32, scale: f32) -> i16 {
    if !meters.is_finite() {
        return 0;
    }
    (meters * scale)
        .round()
        .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
}

fn quantize_speed(speed: f32) -> i8 {
    if !speed.is_finite() {
        return 0;
    }
    speed.round().clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8
}

fn quantize_yaw(yaw: f32) -> i8 {
    if !yaw.is_finite() {
        return 0;
    }
    let mut wrapped = yaw % TAU;
    if wrapped > PI {
        wrapped -= TAU;
    } else if wrapped < -PI {
        wrapped += TAU;
    }
    (wrapped * YAW_SCALE)
        .round()
        .clamp(f32::from(i8::MIN), f32::from(i8::MAX)) as i8
}
