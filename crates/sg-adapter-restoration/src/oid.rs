//! Local object ids for Shared Space visitors.
//!
//! The Restoration server and client reserve parts of the 64-bit id: bit 63 marks buildout objects,
//! bit 62 objects the client invented, and bits 54 to 61 hold the id of the cluster that created
//! the object. Ids from this module set the cluster id to 255 and leave bits 62 and 63 clear, so
//! they stay positive and cannot equal a persisted id unless a galaxy really runs as cluster 255.
//!
//! ```text
//! 63 62 | 61..54   | 53..50 | 49..8 | 7..0
//!  0  0 | 11111111 | kind   | slot  | part
//! ```

use std::collections::BTreeMap;

const CLUSTER: u64 = 0xFF << 54;
const CLUSTER_AND_FLAGS: u64 = !0 << 54;
const SLOT_MASK: u64 = (1 << 42) - 1;
/// Set in the slots that belong to a character rather than to a single visit.
const CHARACTER_SLOT: u64 = 1 << 41;

const CREATURE: u64 = 1;
const PLAYER: u64 = 2;
const WEARABLE: u64 = 3;
const BUILDING: u64 = 4;
const CELL: u64 = 5;
const PROP: u64 = 6;
const ENTITY: u64 = 7;
const SHIP: u64 = 8;

const fn compose(kind: u64, slot: u64, part: u8) -> u64 {
    CLUSTER | kind << 50 | (slot & SLOT_MASK) << 8 | part as u64
}

/// Whether `oid` belongs to a Shared Space rather than the Origin Galaxy.
pub fn is_ephemeral(oid: u64) -> bool {
    oid & CLUSTER_AND_FLAGS == CLUSTER
}

/// Whether `oid` is the ship of a visitor.
pub(crate) fn is_ship(oid: u64) -> bool {
    is_ephemeral(oid) && oid >> 50 & 0xF == SHIP
}

/// The building with the given number, from 1 on. A Shared Space with a single one has number 1.
pub const fn building(number: u32) -> u64 {
    compose(BUILDING, number as u64, 0)
}

/// The cell with the given number, which it has in the whole scene.
pub const fn cell(number: u32) -> u64 {
    compose(CELL, number as u64, 0)
}

/// A piece of scenery inside the building.
pub const fn prop(number: u32) -> u64 {
    compose(PROP, number as u64, 0)
}

/// An object that the scripts of a Shared Space show, by a number that the adapter gives it.
pub const fn entity(number: u64) -> u64 {
    compose(ENTITY, number, 0)
}

/// FNV-1a, whose result is the same in every build and process.
fn fnv1a(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The objects that stand for one visitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisitorOids {
    slot: u64,
}

impl VisitorOids {
    pub fn creature(self) -> u64 {
        compose(CREATURE, self.slot, 0)
    }

    /// The ship that the creature flies.
    pub fn ship(self) -> u64 {
        compose(SHIP, self.slot, 0)
    }

    /// The player object inside the creature.
    pub fn player(self) -> u64 {
        compose(PLAYER, self.slot, 0)
    }

    pub fn wearable(self, index: u8) -> u64 {
        compose(WEARABLE, self.slot, index)
    }
}

/// Assigns ids to visits. A slot is not reused for somebody else, so a late message about a
/// departed visitor cannot reach another one.
#[derive(Debug, Default)]
pub struct OidAllocator {
    last_slot: u64,
    by_visit: BTreeMap<u64, VisitorOids>,
    by_creature: BTreeMap<u64, u64>,
}

impl OidAllocator {
    pub fn new() -> Self {
        Self::default()
    }

    /// The ids of `visit_id`, assigned on first use.
    pub fn assign(&mut self, visit_id: u64) -> VisitorOids {
        if let Some(oids) = self.by_visit.get(&visit_id) {
            return *oids;
        }
        let oids = self.reserve();
        self.by_visit.insert(visit_id, oids);
        self.by_creature.insert(oids.creature(), visit_id);
        oids
    }

    /// The ids of `visit_id`, the same at every visit of `character`.
    ///
    /// A client files the toolbar, keymap and window layout of its own character under the
    /// character's object id, so a new id would greet a returning player with an empty toolbar.
    pub fn assign_character(&mut self, visit_id: u64, character: &str) -> VisitorOids {
        if let Some(oids) = self.by_visit.get(&visit_id) {
            return *oids;
        }
        let oids = VisitorOids {
            slot: CHARACTER_SLOT | fnv1a(character) & (CHARACTER_SLOT - 1),
        };
        if self.by_creature.contains_key(&oids.creature()) {
            return self.assign(visit_id);
        }
        self.by_visit.insert(visit_id, oids);
        self.by_creature.insert(oids.creature(), visit_id);
        oids
    }

    /// Fresh ids for objects that belong to no visit.
    pub fn reserve(&mut self) -> VisitorOids {
        self.last_slot += 1;
        VisitorOids {
            slot: self.last_slot,
        }
    }

    pub fn get(&self, visit_id: u64) -> Option<VisitorOids> {
        self.by_visit.get(&visit_id).copied()
    }

    /// The visit whose creature has id `oid`.
    pub fn visit_of(&self, oid: u64) -> Option<u64> {
        self.by_creature.get(&oid).copied()
    }

    /// Whether `oid` is the ship of someone who holds ids.
    pub(crate) fn has_ship(&self, oid: u64) -> bool {
        let creature = VisitorOids {
            slot: oid >> 8 & SLOT_MASK,
        };
        is_ship(oid) && self.by_creature.contains_key(&creature.creature())
    }

    pub fn release(&mut self, visit_id: u64) -> Option<VisitorOids> {
        let oids = self.by_visit.remove(&visit_id)?;
        self.by_creature.remove(&oids.creature());
        Some(oids)
    }

    /// Visits that currently hold ids.
    pub fn len(&self) -> usize {
        self.by_visit.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_visit.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_avoid_the_reserved_bits_and_each_other() {
        let mut allocator = OidAllocator::new();
        let first = allocator.assign(1);
        let huge = allocator.assign(u64::MAX);
        let mut ids = vec![
            building(1),
            building(2),
            cell(1),
            cell(2),
            prop(1),
            entity(1),
        ];
        for oids in [first, huge] {
            ids.extend([oids.creature(), oids.player(), oids.ship()]);
            ids.extend([oids.wearable(0), oids.wearable(255)]);
        }
        for &id in &ids {
            assert!(is_ephemeral(id));
            assert!(i64::try_from(id).is_ok());
            assert_eq!(id >> 62, 0, "buildout and client-only bits");
        }
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count);

        for persisted in [1, 44_005_123_456, 1 << 54, 1 << 63 | 5, CLUSTER | 1 << 62] {
            assert!(!is_ephemeral(persisted));
        }
    }

    #[test]
    fn a_visit_keeps_its_ids_until_released_and_slots_are_not_reused() {
        let mut allocator = OidAllocator::new();
        let first = allocator.assign(7);
        assert_eq!(allocator.assign(7), first);
        assert_eq!(allocator.visit_of(first.creature()), Some(7));
        assert_eq!(allocator.release(7), Some(first));
        assert_eq!(allocator.visit_of(first.creature()), None);
        assert!(allocator.is_empty());
        assert_ne!(allocator.assign(7), first);

        let reserved = allocator.reserve();
        assert_eq!(allocator.visit_of(reserved.creature()), None);
        assert_ne!(allocator.assign(8), reserved);
        assert_eq!(allocator.len(), 2);
    }

    #[test]
    fn a_character_has_the_same_ids_at_every_visit() {
        let mut allocator = OidAllocator::new();
        let first = allocator.assign_character(1, "source:kaelen");
        assert_eq!(allocator.assign_character(1, "source:kaelen"), first);
        assert_ne!(allocator.assign_character(2, "source:rennick"), first);
        assert_ne!(
            allocator.assign_character(3, "source:kaelen"),
            first,
            "still in use"
        );
        assert!(is_ephemeral(first.creature()));

        allocator.release(1);
        assert_eq!(allocator.assign_character(4, "source:kaelen"), first);
        assert_eq!(
            OidAllocator::new().assign_character(9, "source:kaelen"),
            first
        );
    }
}
