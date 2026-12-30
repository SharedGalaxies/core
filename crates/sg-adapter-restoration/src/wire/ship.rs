//! Messages about ships in space.
//!
//! Clients and servers send the flight of a ship ten times a second, so its numbers are packed: a
//! rotation has 8 bits for each part, and a position 16 bits for each axis of a scene that reaches
//! 8000 m from its middle.

use sg_proto::{Rotation, Vector3};

use super::archive::{Archive, ArchiveReader, ArchiveWriter, Quat, Unicode, WireError};
use super::containers::{BitArray, DeltaMap, EmptyContainer};
use super::objects::{Private, Tano3, Tano6};

/// How far a [`PackedPosition`] reaches along each axis, in metres.
pub const SPACE_REACH: f32 = 8000.0;
/// The fastest [`PackedVelocity`], in metres per second.
pub const MAX_PACKED_SPEED: f32 = 512.0;
/// The length of the direction in a [`CreateProjectileMessage`].
const DIRECTION_LENGTH: f32 = 7800.0;
/// The chassis slot of a ship's first weapon, `ShipChassisSlotType::SCST_weapon_0`.
pub const FIRST_WEAPON_SLOT: i32 = 15;
/// `ShipChassisSlotType::SCST_num_types`, for a shot at no component.
pub const NO_COMPONENT: i8 = 115;

impl From<Rotation> for Quat {
    fn from(Rotation { x, y, z, w }: Rotation) -> Self {
        Self { x, y, z, w }
    }
}

impl From<Quat> for Rotation {
    fn from(Quat { x, y, z, w }: Quat) -> Self {
        Self { x, y, z, w }
    }
}

/// `PackedQuaternion`, archived as `w, x, y, z`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedRotation(pub [i8; 4]);

impl PackedRotation {
    pub fn pack(rotation: Rotation) -> Self {
        let Rotation { x, y, z, w } = rotation;
        Self([w, x, y, z].map(|part| (part.clamp(-1.0, 1.0) * 127.0) as i8))
    }

    /// The rotation with a length of 1. `None` if the client sent none.
    pub fn unpack(self) -> Option<Rotation> {
        let [w, x, y, z] = self.0.map(|part| f32::from(part) / 127.0);
        let length = (w * w + x * x + y * y + z * z).sqrt();
        (length > 0.5).then(|| Rotation {
            x: x / length,
            y: y / length,
            z: z / length,
            w: w / length,
        })
    }
}

/// `PackedPosition`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedPosition(pub [i16; 3]);

impl PackedPosition {
    pub fn pack(Vector3 { x, y, z }: Vector3) -> Self {
        let scale = 32767.0 / SPACE_REACH;
        Self([x, y, z].map(|axis| (axis.clamp(-SPACE_REACH, SPACE_REACH) * scale) as i16))
    }

    pub fn unpack(self) -> Vector3 {
        let [x, y, z] = self.0.map(|axis| f32::from(axis) * (SPACE_REACH / 32767.0));
        Vector3 { x, y, z }
    }
}

/// `PackedVelocity`: the speed, and a `PackedUnitVector` with 6 bits for each of x and y.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackedVelocity {
    pub speed: i16,
    pub direction: u16,
}

const SIGNS: [u16; 3] = [0x8000, 0x4000, 0x2000];
const COMPONENT_BITS: u16 = 6;
const COMPONENT_MASK: u16 = 0x3F;

impl PackedVelocity {
    pub fn pack(velocity: Vector3) -> Self {
        let speed = velocity.length();
        let scale = 32767.0 / MAX_PACKED_SPEED;
        let ahead = Vector3::new(0.0, 0.0, 1.0);
        let Vector3 { x, y, z } = velocity.normalized().unwrap_or(ahead);
        let mut direction = 0;
        for (part, sign) in [x, y, z].into_iter().zip(SIGNS) {
            if part < 0.0 {
                direction |= sign;
            }
        }
        let share = f32::from(COMPONENT_MASK - 1) / (x.abs() + y.abs() + z.abs());
        direction |= ((x.abs() * share) as u16) << COMPONENT_BITS;
        direction |= (y.abs() * share) as u16;
        Self {
            speed: (speed.min(MAX_PACKED_SPEED) * scale) as i16,
            direction,
        }
    }

    pub fn unpack(self) -> Vector3 {
        let speed = f32::from(self.speed) * (MAX_PACKED_SPEED / 32767.0);
        let x = (self.direction >> COMPONENT_BITS) & COMPONENT_MASK;
        let y = self.direction & COMPONENT_MASK;
        let [x, y] = [x, y].map(f32::from);
        let z = f32::from(COMPONENT_MASK) - x - y;
        let mut parts = [x, y, z];
        for (part, sign) in parts.iter_mut().zip(SIGNS) {
            if self.direction & sign != 0 {
                *part = -*part;
            }
        }
        let [x, y, z] = parts;
        let direction = Vector3::new(x, y, z).normalized().unwrap_or_default();
        let [x, y, z] = [direction.x, direction.y, direction.z].map(|part| part * speed);
        Vector3 { x, y, z }
    }
}

impl Archive for PackedRotation {
    fn put(&self, writer: &mut ArchiveWriter) {
        for part in self.0 {
            part.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let mut parts = [0; 4];
        for part in &mut parts {
            *part = i8::get(reader)?;
        }
        Ok(Self(parts))
    }
}

impl Archive for PackedPosition {
    fn put(&self, writer: &mut ArchiveWriter) {
        for axis in self.0 {
            axis.put(writer);
        }
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        let mut axes = [0; 3];
        for axis in &mut axes {
            *axis = i16::get(reader)?;
        }
        Ok(Self(axes))
    }
}

impl Archive for PackedVelocity {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.speed.put(writer);
        self.direction.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        Ok(Self {
            speed: i16::get(reader)?,
            direction: u16::get(reader)?,
        })
    }
}

archive_struct! {
    /// The flight of a ship. A client sends its own, and gets those of others.
    pub struct ShipUpdateTransformMessage {
        /// The [`Ship6::ship_id`], or 0 for the client's own ship.
        pub ship_id: u16,
        pub rotation: PackedRotation,
        pub position: PackedPosition,
        pub velocity: PackedVelocity,
        /// How fast the ship turns, as part of a quarter turn per second.
        pub yaw_rate: i8,
        pub pitch_rate: i8,
        pub roll_rate: i8,
        /// Milliseconds on the clock of the server.
        pub sync_stamp: u32,
    }

    /// A shot. A client sends its own, and gets those of others.
    pub struct CreateProjectileMessage {
        /// As in [`ShipUpdateTransformMessage::ship_id`].
        pub ship_id: u16,
        pub weapon_index: i8,
        pub projectile_index: i8,
        /// The chassis slot of the targeted component, or [`NO_COMPONENT`].
        pub targeted_component: i8,
        pub start: PackedPosition,
        /// Only the direction counts.
        pub direction: PackedPosition,
        pub sync_stamp: u32,
    }
}

game_messages! {
    CreateProjectileMessage = "CreateProjectileMessage",
}

/// Rotation and position are one `PackedTransform` member.
impl super::GameWire for ShipUpdateTransformMessage {
    const NAME: &'static str = "ShipUpdateTransformMessage";
    const MEMBERS: u16 = Self::OWN_FIELDS - 1;
}

impl CreateProjectileMessage {
    /// The direction as the message has it.
    pub fn pack_direction(Vector3 { x, y, z }: Vector3) -> PackedPosition {
        let [x, y, z] = [x, y, z].map(|part| part * DIRECTION_LENGTH);
        PackedPosition::pack(Vector3 { x, y, z })
    }
}

baseline_packages! {
    /// `SHIP` 1: what the pilot knows of the ship's components.
    Ship1(SHIP, 1) extends Private {
        bank_balance: i32,
        cash_balance: i32,
        efficiency_general: DeltaMap<i32, f32>,
        efficiency_energy: DeltaMap<i32, f32>,
        energy_maintenance: DeltaMap<i32, f32>,
        mass: DeltaMap<i32, f32>,
        names: DeltaMap<i32, Unicode>,
        creators: DeltaMap<i32, u64>,
        weapon_damage_max: DeltaMap<i32, f32>,
        weapon_damage_min: DeltaMap<i32, f32>,
        weapon_effect_on_shields: DeltaMap<i32, f32>,
        weapon_effect_on_armor: DeltaMap<i32, f32>,
        weapon_energy_per_shot: DeltaMap<i32, f32>,
        weapon_refire_rate: DeltaMap<i32, f32>,
        weapon_ammo: DeltaMap<i32, i32>,
        weapon_ammo_max: DeltaMap<i32, i32>,
        weapon_ammo_type: DeltaMap<i32, u32>,
        chassis_mass_max: f32,
        shield_recharge: f32,
        capacitor_max: f32,
        capacitor_recharge: f32,
        engine_acceleration: f32,
        engine_deceleration: f32,
        engine_pitch_acceleration: f32,
        engine_yaw_acceleration: f32,
        engine_roll_acceleration: f32,
        engine_pitch_rate: f32,
        engine_yaw_rate: f32,
        engine_roll_rate: f32,
        engine_speed: f32,
        reactor_generation: f32,
        booster_max: f32,
        booster_recharge: f32,
        booster_consumption: f32,
        booster_acceleration: f32,
        booster_speed: f32,
        droid_command_speed: f32,
        droid_control_device: u64,
        cargo_max: i32,
        cargo: i32,
        cargo_contents: DeltaMap<u64, i32>,
    }

    /// `SHIP` 3.
    Ship3(SHIP, 3) extends Tano3 {
        slide_dampener: f32,
        hull: f32,
        hull_max: f32,
        /// The CRC of the chassis name, as in "player_xwing".
        chassis: u32,
        armor_max: DeltaMap<i32, f32>,
        armor: DeltaMap<i32, f32>,
        components: DeltaMap<i32, f32>,
        components_max: DeltaMap<i32, f32>,
        component_flags: DeltaMap<i32, i32>,
        shield_front_max: f32,
        shield_back_max: f32,
    }

    /// `SHIP` 4: what the pilot knows of the ship's state.
    Ship4(SHIP, 4) extends Private {
        chassis_mass: f32,
        chassis_speed_modifier: f32,
        capacitor: f32,
        booster: f32,
        weapon_refire_efficiency: DeltaMap<i32, f32>,
        cargo_resources: EmptyContainer,
    }

    /// `SHIP` 6: everything observers see of a ship besides its name and hull.
    Ship6(SHIP, 6) extends Tano6 {
        /// By which the messages about flight name the ship. From 1 to [`MAX_SHIP_ID`].
        ship_id: u16,
        acceleration: f32,
        deceleration: f32,
        pitch_acceleration: f32,
        yaw_acceleration: f32,
        roll_acceleration: f32,
        pitch_rate: f32,
        yaw_rate: f32,
        roll_rate: f32,
        speed: f32,
        pilot_target: u64,
        pilot_target_slot: i32,
        targetable_slots: BitArray,
        /// The CRC of the name of the component in each chassis slot.
        component_names: DeltaMap<i32, u32>,
        wing_name: String,
        type_name: String,
        difficulty: String,
        faction: String,
        shield_front: f32,
        shield_back: f32,
        guild_id: i32,
    }
}

/// The highest id that the game's servers give a ship.
pub const MAX_SHIP_ID: u16 = 4095;

#[cfg(test)]
mod tests {
    use std::f32::consts::PI;

    use super::super::{GameWire, Package};
    use super::*;

    fn apart(a: Vector3, b: Vector3) -> f32 {
        Vector3::new(a.x - b.x, a.y - b.y, a.z - b.z).length()
    }

    #[test]
    fn a_flight_is_as_long_as_the_game_has_it_and_loses_little() {
        let rotation = Rotation::from_angles(2.0, -0.7, 1.3);
        let position = Vector3::new(-7999.0, 1234.5, 0.25);
        let velocity = Vector3::new(-30.0, 40.0, -120.0);
        let sent = ShipUpdateTransformMessage {
            ship_id: 0x0102,
            rotation: PackedRotation::pack(rotation),
            position: PackedPosition::pack(position),
            velocity: PackedVelocity::pack(velocity),
            yaw_rate: 1,
            pitch_rate: -2,
            roll_rate: 3,
            sync_stamp: 0x0A0B_0C0D,
        };
        let message = sent.to_message();
        assert_eq!(message.body.len(), 23);
        assert_eq!(message.body[..2], [2, 1]);
        // One of them carries the CRC.
        assert_eq!(message.operand_count, 8);
        assert_eq!(
            ShipUpdateTransformMessage::from_message(&message),
            Ok(sent.clone())
        );

        let turned = sent.rotation.unpack().unwrap();
        for axis in [Vector3::new(0.0, 0.0, 1.0), Vector3::new(0.0, 1.0, 0.0)] {
            assert!(apart(turned.turn(axis), rotation.turn(axis)) < 0.03);
        }
        assert!(apart(sent.position.unpack(), position) < 0.45);
        assert!(
            apart(sent.velocity.unpack(), velocity) < 6.0,
            "{:?}",
            sent.velocity.unpack()
        );
    }

    #[test]
    fn packed_numbers_are_those_of_the_game() {
        // x and y each take 6 bits after three for the signs, and z is what is left of 63.
        let packed = PackedVelocity::pack(Vector3::new(0.0, 0.0, -256.0));
        assert_eq!((packed.speed, packed.direction), (16383, 0x2000));
        assert_eq!(PackedVelocity::pack(Vector3::ZERO).direction, 0);
        assert_eq!(PackedVelocity::pack(Vector3::ZERO).unpack().length(), 0.0);
        let upside_down = Rotation::from_angles(0.0, 0.0, PI);
        assert_eq!(PackedRotation::pack(upside_down).0, [0, 0, 0, 127]);
        assert_eq!(PackedRotation::pack(Rotation::NONE).0, [127, 0, 0, 0]);
        assert_eq!(PackedRotation([0; 4]).unpack(), None);
        let far = Vector3::new(9000.0, -8000.0, 4000.0);
        // The factor is not exact in 32 bits, which the game does not make up for either.
        assert_eq!(PackedPosition::pack(far).0, [32766, -32766, 16383]);
    }

    #[test]
    fn baselines_have_as_many_fields_as_the_game() {
        assert_eq!(Ship1::SYNCED_FIELDS, 41);
        assert_eq!(Ship3::SYNCED_FIELDS, 13 + 11);
        assert_eq!(Ship4::SYNCED_FIELDS, 6);
        assert_eq!(Ship6::SYNCED_FIELDS, 8 + 21);
        let ship = Ship6 {
            ship_id: 7,
            component_names: DeltaMap(vec![(FIRST_WEAPON_SLOT, 5)]),
            ..Default::default()
        };
        assert_eq!(ship.baseline(1).decode::<Ship6>(), Ok(ship));
    }
}
