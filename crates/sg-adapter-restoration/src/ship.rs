//! The ships of visitors who fly, `sg.shared.capability.flight.v1`.

use std::collections::BTreeMap;

use sg_adapter_common::soe_udp::swg_crc32_normalized;
use sg_modules::ASSETS_CLASSIC_BASE_V1;
use sg_proto::ShipLook;

use crate::wire::{FIRST_WEAPON_SLOT, MAX_SHIP_ID};

/// A ship that every classic client has.
const XWING: &str = "object/ship/player/shared_player_xwing.iff";

/// A ship as its own galaxy knows it. A Shared Space gets its looks and the names of its weapons, and
/// nothing about how strong they are: that is up to the rules of the space.
#[derive(Clone, Debug, PartialEq)]
pub struct Ship {
    pub look: ShipLook,
    /// The component name of the weapon in each mount from the first on, as in the client's
    /// `ship_components` table.
    pub weapons: Vec<String>,
}

impl Default for Ship {
    /// An X-wing with one plain weapon.
    fn default() -> Self {
        Self {
            look: ShipLook {
                template_path: XWING.into(),
                asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                name: String::new(),
            },
            weapons: vec!["wpn_generic".into()],
        }
    }
}

impl Ship {
    pub fn with_template(template: &str) -> Self {
        let mut ship = Self::default();
        ship.look.template_path = template.into();
        ship
    }

    /// The name of the weapon in a mount.
    pub(crate) fn weapon(&self, mount: u32) -> String {
        let known = self.weapons.get(mount as usize).cloned();
        known.unwrap_or_else(|| format!("weapon_{mount}"))
    }

    /// The CRC of the component in each chassis slot. Without an engine and the rest, a client does not
    /// let its pilot fly or fire.
    pub(crate) fn components(&self) -> Vec<(i32, u32)> {
        let basics = ["rct_generic", "eng_generic", "shd_generic"];
        let basics = (0..).zip(basics).chain([(6, "cap_generic")]);
        let weapons = (FIRST_WEAPON_SLOT..).zip(self.weapons.iter().map(String::as_str));
        basics
            .chain(weapons)
            .map(|(slot, name)| (slot, swg_crc32_normalized(name)))
            .collect()
    }
}

/// The CRC of the chassis that a ship template belongs to: `shared_player_xwing.iff` is of the chassis
/// `player_xwing`.
pub(crate) fn chassis(template: &str) -> u32 {
    let file = template.rsplit('/').next().unwrap_or_default();
    let name = file.strip_suffix(".iff").unwrap_or(file);
    swg_crc32_normalized(name.strip_prefix("shared_").unwrap_or(name))
}

/// The short numbers by which messages about flight name ships, by object id.
#[derive(Debug, Default)]
pub(crate) struct ShipIds {
    last: u16,
    taken: BTreeMap<u64, u16>,
}

impl ShipIds {
    /// The number of a ship, which gets one if it has none. `None` if there are too many ships.
    pub fn assign(&mut self, oid: u64) -> Option<u16> {
        if let Some(id) = self.taken.get(&oid) {
            return Some(*id);
        }
        // As long as possible, a number is not used again, in case of a late message.
        let after = (1..=MAX_SHIP_ID).map(|step| (self.last + step - 1) % MAX_SHIP_ID + 1);
        let mut free = after.filter(|id| !self.taken.values().any(|taken| taken == id));
        let id = free.next()?;
        self.last = id;
        self.taken.insert(oid, id);
        Some(id)
    }

    pub fn get(&self, oid: u64) -> Option<u16> {
        self.taken.get(&oid).copied()
    }

    pub fn release(&mut self, oid: u64) {
        self.taken.remove(&oid);
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.taken.len()
    }

    pub fn retain(&mut self, mut keep: impl FnMut(u64) -> bool) {
        self.taken.retain(|oid, _| keep(*oid));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ship_keeps_its_number_and_others_get_it_only_when_none_is_left() {
        let mut ids = ShipIds::default();
        assert_eq!(ids.assign(10), Some(1));
        assert_eq!(ids.assign(11), Some(2));
        assert_eq!(ids.assign(10), Some(1));
        ids.release(10);
        assert_eq!(ids.assign(12), Some(3));
        for oid in 13..10 + u64::from(MAX_SHIP_ID) {
            assert!(ids
                .assign(oid)
                .is_some_and(|id| (4..=MAX_SHIP_ID).contains(&id)));
        }
        assert_eq!(ids.assign(1), Some(1), "the only one that is free");
        assert_eq!(ids.assign(2), None);
        ids.retain(|oid| oid == 11);
        assert_eq!((ids.get(11), ids.get(12)), (Some(2), None));
    }

    #[test]
    fn a_chassis_is_named_like_its_template() {
        assert_eq!(chassis(XWING), swg_crc32_normalized("player_xwing"));
        let streamed = "shared/other/object/ship/player/shared_player_xwing.iff";
        assert_eq!(chassis(streamed), chassis(XWING));
    }
}
