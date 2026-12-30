//! The SWG Source `20100225-17:43` client dialect, as far as the scorecard needs it to measure what
//! moving the edge adapter to that client takes.

use sg_adapter_common::soe_udp::GameMessage;
use sg_adapter_restoration::baseline_packages;
use sg_adapter_restoration::dialect::{
    ClientDialect, ClientPermissions, CreatureDetails, ObjectTransform, Restoration,
};
use sg_adapter_restoration::social::RESTORATION_EMOTES;
use sg_adapter_restoration::test_client::InstalledClient;
use sg_adapter_restoration::wire::*;

/// This file, for counting what a port has to supply.
pub const SOURCE: &str = include_str!("source_probe.rs");

pub struct SourceProbe;

baseline_packages! {
    SourceCreo1(CREATURE, 1) extends Private {
        bank_balance: i32,
        cash_balance: i32,
        unmodified_max_attributes: DeltaVec<i32>,
        skills: DeltaVec<String>,
    }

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

/// Positions in quarters of a metre in the world and eighths in a cell, yaw in sixteenths.
fn steps(in_cell: bool) -> f32 {
    if in_cell {
        8.0
    } else {
        4.0
    }
}

struct Compressed(ObjectTransform);

impl Archive for Compressed {
    fn put(&self, writer: &mut ArchiveWriter) {
        let Self(moved) = self;
        if let Some(cell) = moved.cell_oid {
            cell.put(writer);
        }
        moved.oid.put(writer);
        for axis in moved.position {
            ((axis * steps(moved.cell_oid.is_some())).round() as i16).put(writer);
        }
        moved.sequence.put(writer);
        (moved.speed.round() as i8).put(writer);
        ((moved.yaw * 16.0).round() as i8).put(writer);
        0_i8.put(writer);
        false.put(writer);
    }

    fn get(_: &mut ArchiveReader<'_>) -> Result<Self, WireError> {
        unreachable!("read with `read_transform`, which knows whether there is a cell")
    }
}

fn read_transform(body: &[u8], in_cell: bool) -> Result<ObjectTransform, WireError> {
    let mut reader = ArchiveReader::new(body);
    let cell_oid = in_cell.then(|| u64::get(&mut reader)).transpose()?;
    let oid = u64::get(&mut reader)?;
    let mut position = [0.0; 3];
    for axis in &mut position {
        *axis = f32::from(i16::get(&mut reader)?) / steps(in_cell);
    }
    let moved = ObjectTransform {
        oid,
        cell_oid,
        position,
        sequence: Archive::get(&mut reader)?,
        speed: f32::from(i8::get(&mut reader)?),
        yaw: f32::from(i8::get(&mut reader)?) / 16.0,
    };
    <(i8, bool)>::get(&mut reader)?;
    reader.finish()?;
    Ok(moved)
}

impl ClientDialect for SourceProbe {
    const NETWORK_VERSION_ID: &'static str = "20100225-17:43";
    const EMOTES: &'static str = RESTORATION_EMOTES;

    fn attribute_fields() -> Option<(u16, u16)> {
        let maximums = SourceCreo6::index_of("max_attributes")?;
        Some((SourceCreo6::index_of("attributes")?, maximums))
    }

    fn encode_permissions(allowed: &ClientPermissions) -> GameMessage {
        let mut message = Restoration::encode_permissions(allowed);
        message.operand_count += 1;
        message.body.push(allowed.is_admin.into());
        message
    }

    fn decode_permissions(message: &GameMessage) -> Result<ClientPermissions, WireError> {
        let mut shared = message.clone();
        let is_admin = shared.body.pop() == Some(1);
        let allowed = Restoration::decode_permissions(&shared)?;
        Ok(ClientPermissions {
            is_admin,
            ..allowed
        })
    }

    fn encode_transform(moved: &ObjectTransform) -> GameMessage {
        let mut writer = ArchiveWriter::new();
        Compressed(*moved).put(&mut writer);
        let (operands, crc) = match moved.cell_oid {
            Some(_) => (11, UpdateTransformWithParentMessage::CRC),
            None => (10, UpdateTransformMessage::CRC),
        };
        GameMessage::new(operands, crc, writer.into_bytes())
    }

    fn decode_transform(message: &GameMessage) -> Result<Option<ObjectTransform>, WireError> {
        match message.cmd_crc {
            UpdateTransformMessage::CRC => read_transform(&message.body, false).map(Some),
            UpdateTransformWithParentMessage::CRC => read_transform(&message.body, true).map(Some),
            _ => Ok(None),
        }
    }

    fn owner_baselines(oid: u64, details: &CreatureDetails) -> Vec<BaselinesMessage> {
        let movement = SourceCreo4 {
            accel_percent: 1.0,
            accel_scale: 1.0,
            movement_percent: 1.0,
            movement_scale: 1.0,
            run_speed: details.run_speed,
            slope_mod_angle: 1.0,
            slope_mod_percent: 1.0,
            turn_scale: 1.0,
            walk_speed: 1.5,
            water_mod_percent: 1.0,
            ..Default::default()
        };
        vec![SourceCreo1::default().baseline(oid), movement.baseline(oid)]
    }

    fn observer_baseline(oid: u64, details: &CreatureDetails) -> BaselinesMessage {
        SourceCreo6 {
            level: 1,
            attributes: DeltaVec(vec![100; 6]),
            max_attributes: DeltaVec(vec![100; 6]),
            wearables: DeltaVec(details.wearables.clone()),
            visible_on_map_and_radar: true,
            ..Default::default()
        }
        .baseline(oid)
    }

    fn read_creature_baseline(
        baseline: &BaselinesMessage,
        details: &mut CreatureDetails,
    ) -> Result<(), WireError> {
        match baseline.package_id {
            1 => drop(baseline.decode::<SourceCreo1>()?),
            4 => details.run_speed = baseline.decode::<SourceCreo4>()?.run_speed,
            _ => details.wearables = baseline.decode::<SourceCreo6>()?.wearables.0,
        }
        Ok(())
    }
}

impl InstalledClient for SourceProbe {
    const TEMPLATES: &'static [(u32, &'static str)] = Restoration::TEMPLATES;
}
