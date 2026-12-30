//! Object baselines and deltas.
//!
//! A baseline package is the list of an object's synchronized fields that one audience may see:
//! 1 and 4 go to the owner only, 3 and 6 to every observer, 8 and 9 hold the owner's player data.
//! The client reads fields by position, so their order and number are part of the protocol.

use super::archive::{Archive, ArchiveReader, ArchiveWriter, Unicode, Vec3, WireError};
use super::containers::{
    BitArray, DeltaMap, DeltaVec, EmptyContainer, MatchMakingId, StringId, WearableEntry,
};

/// `Attributes::NumberOfAttributes`.
pub const NUMBER_OF_ATTRIBUTES: usize = 13;

/// The four-letter tag of an object's type.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ObjectType(pub u32);

impl ObjectType {
    pub const CREATURE: Self = Self(u32::from_be_bytes(*b"CREO"));
    pub const PLAYER: Self = Self(u32::from_be_bytes(*b"PLAY"));
    pub const TANGIBLE: Self = Self(u32::from_be_bytes(*b"TANO"));
    pub const WEAPON: Self = Self(u32::from_be_bytes(*b"WEAO"));
    pub const BUILDING: Self = Self(u32::from_be_bytes(*b"BUIO"));
    pub const SHIP: Self = Self(u32::from_be_bytes(*b"SHIP"));
    pub const CELL: Self = Self(u32::from_be_bytes(*b"SCLT"));
}

impl Archive for ObjectType {
    fn put(&self, writer: &mut ArchiveWriter) {
        self.0.put(writer);
    }

    fn get(reader: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        u32::get(reader).map(Self)
    }
}

archive_struct! {
    /// The full state of one package of an object.
    pub struct BaselinesMessage {
        pub oid: u64,
        pub object_type: ObjectType,
        pub package_id: u8,
        pub package: Vec<u8>,
    }

    /// Changes to one package of an object.
    pub struct DeltasMessage {
        pub oid: u64,
        pub object_type: ObjectType,
        pub package_id: u8,
        pub package: Vec<u8>,
    }
}

game_messages! {
    BaselinesMessage = "BaselinesMessage",
    DeltasMessage = "DeltasMessage",
}

/// The command of an `AutoDeltaVector` that sets an item.
const VECTOR_SET: u8 = 2;

impl BaselinesMessage {
    /// Whether this message holds package `P`.
    pub fn is<P: Package>(&self) -> bool {
        self.object_type == P::OBJECT_TYPE && self.package_id == P::PACKAGE_ID
    }

    /// Decodes the package. Fails unless it has exactly the fields of `P`.
    pub fn decode<P: Package>(&self) -> Result<P, WireError> {
        if !self.is::<P>() {
            return Err(WireError::Invalid("baseline package"));
        }
        let mut reader = ArchiveReader::new(&self.package);
        let got = u16::get(&mut reader)?;
        if got != P::FIELD_COUNT {
            return Err(WireError::FieldCount {
                what: P::NAME,
                expected: P::FIELD_COUNT,
                got,
            });
        }
        let package = P::get(&mut reader)?;
        reader.finish()?;
        Ok(package)
    }
}

impl DeltasMessage {
    /// Sets one plain field of a package.
    pub fn set<P: Package>(oid: u64, index: u16, value: &impl Archive) -> Self {
        let mut writer = ArchiveWriter::new();
        1_u16.put(&mut writer);
        index.put(&mut writer);
        value.put(&mut writer);
        Self {
            oid,
            object_type: P::OBJECT_TYPE,
            package_id: P::PACKAGE_ID,
            package: writer.into_bytes(),
        }
    }

    /// Sets one item of a field that is an `AutoDeltaVector`. `changes` is how many changes of the
    /// field the client was sent since the baseline, with this one. A client skips a change that it
    /// takes for an old one.
    pub fn set_item<P: Package>(
        oid: u64,
        field: u16,
        changes: u32,
        item: u16,
        value: &impl Archive,
    ) -> Self {
        let mut writer = ArchiveWriter::new();
        // One field with one command, which is to set an item.
        1_u16.put(&mut writer);
        field.put(&mut writer);
        1_u32.put(&mut writer);
        changes.put(&mut writer);
        VECTOR_SET.put(&mut writer);
        item.put(&mut writer);
        value.put(&mut writer);
        Self {
            oid,
            object_type: P::OBJECT_TYPE,
            package_id: P::PACKAGE_ID,
            package: writer.into_bytes(),
        }
    }

    /// Reads the field, the change counter, the item and its value from a message that
    /// [`set_item`](Self::set_item) made.
    pub fn item_of<P: Package, T: Archive>(&self) -> Option<(u16, u32, u16, T)> {
        if self.object_type != P::OBJECT_TYPE || self.package_id != P::PACKAGE_ID {
            return None;
        }
        let mut reader = ArchiveReader::new(&self.package);
        let (count, field) = <(u16, u16)>::get(&mut reader).ok()?;
        let (commands, changes) = <(u32, u32)>::get(&mut reader).ok()?;
        let (command, item) = <(u8, u16)>::get(&mut reader).ok()?;
        let value = T::get(&mut reader).ok()?;
        let is_item = (count, commands, command) == (1, 1, VECTOR_SET) && reader.is_empty();
        is_item.then_some((field, changes, item, value))
    }

    /// Reads the new value if the message sets exactly field `index` of package `P`.
    pub fn value_of<P: Package, T: Archive>(&self, index: u16) -> Option<T> {
        if self.object_type != P::OBJECT_TYPE || self.package_id != P::PACKAGE_ID {
            return None;
        }
        let mut reader = ArchiveReader::new(&self.package);
        let (count, changed) = <(u16, u16)>::get(&mut reader).ok()?;
        let value = T::get(&mut reader).ok()?;
        (count == 1 && changed == index && reader.is_empty()).then_some(value)
    }
}

/// Sets the posture other clients see.
pub fn creature_posture(oid: u64, posture: u8) -> DeltasMessage {
    DeltasMessage::set::<Creo3>(oid, Creo3::POSTURE, &posture)
}

/// A baseline package with a fixed list of fields.
pub trait Package: Archive {
    const NAME: &'static str;
    const OBJECT_TYPE: ObjectType;
    const PACKAGE_ID: u8;
    const FIELD_COUNT: u16;

    fn baseline(&self, oid: u64) -> BaselinesMessage {
        let mut writer = ArchiveWriter::new();
        Self::FIELD_COUNT.put(&mut writer);
        self.put(&mut writer);
        BaselinesMessage {
            oid,
            object_type: Self::OBJECT_TYPE,
            package_id: Self::PACKAGE_ID,
            package: writer.into_bytes(),
        }
    }
}

archive_struct! {
    /// The first package 1 fields of every object: none.
    pub struct Private {}

    /// The shared fields of every object.
    pub struct ObjectShared {
        pub complexity: f32,
        pub name_id: StringId,
        pub name: Unicode,
        pub volume: i32,
    }

    /// The non-predicted shared fields of every object.
    pub struct ObjectSharedNp {
        pub auth_server_process_id: u32,
        pub description_id: StringId,
    }
}

impl Private {
    pub const SYNCED_FIELDS: u16 = Self::OWN_FIELDS;
}

impl ObjectShared {
    pub const SYNCED_FIELDS: u16 = Self::OWN_FIELDS;
}

impl ObjectSharedNp {
    pub const SYNCED_FIELDS: u16 = Self::OWN_FIELDS;
}

baseline_packages! {
    /// `TANO` 3: name, appearance and condition.
    Tano3(TANGIBLE, 3) extends ObjectShared {
        pvp_faction: u32,
        pvp_type: i32,
        /// Customization, as written by [`encode_customization`](super::encode_customization).
        appearance_data: String,
        components: DeltaVec<i32>,
        condition: i64,
        count: i32,
        damage_taken: i32,
        max_hit_points: i32,
        visible: bool,
    }

    /// `TANO` 6.
    Tano6(TANGIBLE, 6) extends ObjectSharedNp {
        in_combat: bool,
        passive_reveal: DeltaVec<u64>,
        map_color_override: u32,
        access_list: DeltaVec<u64>,
        guild_access_list: DeltaVec<i32>,
        effects: EmptyContainer,
    }

    /// `WEAO` 3.
    WeaponShared(WEAPON, 3) extends Tano3 {
        attack_speed: f32,
        accuracy: i32,
        min_range: f32,
        max_range: f32,
        damage_type: i32,
        elemental_type: i32,
        elemental_value: i32,
    }

    /// `WEAO` 6.
    WeaponSharedNp(WEAPON, 6) extends Tano6 {
        weapon_type: i32,
    }

    /// `CREO` 1.
    Creo1(CREATURE, 1) extends Private {
        bank_balance: i32,
        cash_balance: i32,
        skills: DeltaVec<String>,
    }

    /// `CREO` 3.
    Creo3(CREATURE, 3) extends Tano3 {
        posture: u8,
        rank: u8,
        master: u64,
        scale: f32,
        shock_wounds: i32,
        states: u64,
    }

    /// `CREO` 4: movement parameters and skills.
    Creo4(CREATURE, 4) extends Private {
        accel_percent: f32,
        accel_scale: f32,
        attribute_bonus: DeltaVec<i32>,
        attribute_wounds: DeltaVec<i32>,
        skill_mods: DeltaMap<String, (i32, i32)>,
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

    /// `CREO` 6: everything observers see of a creature besides its name and scale.
    Creo6(CREATURE, 6) extends Tano6 {
        movement_percent: f32,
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
        unmodified_max_attributes: DeltaVec<i32>,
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
        defender_defense_mods: (f32, f32),
        defender_defense_bonus_penalty_mods: f32,
        pt_team: i32,
    }

    /// `PLAY` 3.
    Play3(PLAYER, 3) extends ObjectShared {
        count: i32,
        character_profile: MatchMakingId,
        personal_profile: MatchMakingId,
        skill_title: String,
        born_date: i32,
        played_time: u32,
        role_icon: i32,
        skill_template: String,
        current_gcw_points: i32,
        current_pvp_kills: i32,
        lifetime_gcw_points: i64,
        lifetime_pvp_kills: i32,
        collections: BitArray,
        collections2: BitArray,
        show_backpack: bool,
        show_helmet: bool,
    }

    /// `PLAY` 6.
    Play6(PLAYER, 6) extends ObjectSharedNp {
        privileged_title: i8,
        gcw_rank: i32,
        gcw_rank_progress: f32,
        max_gcw_imperial_rank: i32,
        max_gcw_rebel_rank: i32,
        gcw_rating_calc_time: i32,
        citizenship_city: String,
        citizenship_type: i8,
        city_gcw_defender_region: (String, (bool, bool)),
        guild_gcw_defender_region: (String, (bool, bool)),
        squelched_by_id: u64,
        squelched_by_name: String,
        squelch_expire_time: i32,
        environment_flags: i32,
        default_attack_override: String,
    }

    /// `PLAY` 8.
    Play8(PLAYER, 8) extends Private {
        experience: DeltaMap<String, i32>,
        waypoints: EmptyContainer,
        force_power: i32,
        max_force_power: i32,
        completed_quests: BitArray,
        active_quests: BitArray,
        current_quest: u32,
        quests: EmptyContainer,
        working_skill: String,
    }

    /// `PLAY` 9.
    Play9(PLAYER, 9) extends Private {
        crafting_level: i32,
        crafting_stage: i32,
        crafting_station: u64,
        draft_schematics: EmptyContainer,
        crafting_component_bio_link: u64,
        experiment_points: i32,
        experience_modified: i32,
        friends: DeltaVec<String>,
        ignored: DeltaVec<String>,
        spoken_language: i32,
        food: i32,
        max_food: i32,
        drink: i32,
        max_drink: i32,
        meds: i32,
        max_meds: i32,
        group_waypoints: EmptyContainer,
        player_hate_list: DeltaVec<u64>,
        kill_meter: i32,
        lots_over_limit_spam: i32,
        pet: u64,
        pet_commands: DeltaVec<String>,
        pet_toggled_commands: DeltaVec<String>,
        guild_rank: BitArray,
        citizen_rank: BitArray,
        galactic_reserve_deposit: i8,
        pgc_rating_count: i64,
        pgc_rating_total: i64,
        pgc_last_rating_time: i32,
        jedi_state: i32,
    }

    /// `BUIO` 3.
    BuildingShared(BUILDING, 3) extends Tano3 {}

    /// `BUIO` 6.
    BuildingSharedNp(BUILDING, 6) extends Tano6 {}

    /// `SCLT` 3.
    CellShared(CELL, 3) extends ObjectShared {
        is_public: bool,
        cell_number: i32,
    }

    /// `SCLT` 6.
    CellSharedNp(CELL, 6) extends ObjectSharedNp {
        label: Unicode,
        label_offset: Vec3,
    }
}

impl Creo3 {
    /// Index of `posture`, for deltas.
    pub const POSTURE: u16 = Tano3::SYNCED_FIELDS;
}
