//! Safe canonical template path <-> local CRC mapping and wearable filtering.
//!
//! Prevents the SWG client outfit-stripping abort bug (`CreatureObject.cpp:1326-1335`), where a
//! single unrecognized wearable template CRC causes the client's appearance loop to return early
//! and leave that item and every subsequent worn item unequipped.

use std::collections::{BTreeMap, BTreeSet};

use sg_modules::{AssetPackId, ASSETS_CLASSIC_BASE_V1};
use sg_proto::{CharacterShell, WearableSlot};

use crate::crypto::sha256_hex;
use crate::soe_udp::swg_crc32_normalized;

/// Standard canonical template paths in `sg.shared.assets.classic_base.v1`.
pub mod classic_templates {
    // Classic SWG player species templates
    pub const SPECIES_HUMAN_MALE: &str = "object/creature/player/shared_human_male.iff";
    pub const SPECIES_HUMAN_FEMALE: &str = "object/creature/player/shared_human_female.iff";
    pub const SPECIES_TWILEK_MALE: &str = "object/creature/player/shared_twilek_male.iff";
    pub const SPECIES_TWILEK_FEMALE: &str = "object/creature/player/shared_twilek_female.iff";
    pub const SPECIES_ZABRAK_MALE: &str = "object/creature/player/shared_zabrak_male.iff";
    pub const SPECIES_RODIAN_MALE: &str = "object/creature/player/shared_rodian_male.iff";
    pub const SPECIES_WOOKIEE_MALE: &str = "object/creature/player/shared_wookiee_male.iff";
    pub const SPECIES_BOTHAN_FEMALE: &str = "object/creature/player/shared_bothan_female.iff";

    // Classic SWG wearable templates that both SWG Restoration and SWG Source ship
    pub const WEARABLE_SHIRT: &str = "object/tangible/wearables/shirt/shared_shirt_s03.iff";
    pub const WEARABLE_PANTS: &str = "object/tangible/wearables/pants/shared_pants_s01.iff";
    pub const WEARABLE_BOOTS: &str = "object/tangible/wearables/boots/shared_boots_s05.iff";
    pub const WEARABLE_JACKET: &str = "object/tangible/wearables/jacket/shared_jacket_s02.iff";
    pub const WEARABLE_ROBE: &str = "object/tangible/wearables/robe/shared_robe_s01.iff";

    // Classic Tatooine cantina templates
    pub const TERRAIN_TATOOINE: &str = "terrain/tatooine.trn";
    /// The player-city cantina, whose interior is `POB_TATOOINE_CANTINA`. The Mos Eisley building in
    /// `object/building/tatooine/` has another one.
    pub const BUILDING_TATOOINE_CANTINA: &str =
        "object/building/player/city/shared_cantina_tatooine.iff";
    pub const CELL_GENERIC: &str = "object/cell/shared_cell.iff";
    pub const POB_TATOOINE_CANTINA: &str = "appearance/ply_tato_cantina_s01.pob";
}

/// Classification of a template entry inside a [`ContentCatalog`].
///
/// The names are part of [`ContentCatalog::pack_hash`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TemplateKind {
    Species,
    Wearable,
    Terrain,
    Building,
    Cell,
    Other,
}

impl TemplateKind {
    fn name(self) -> &'static str {
        match self {
            Self::Species => "species",
            Self::Wearable => "wearable",
            Self::Terrain => "terrain",
            Self::Building => "building",
            Self::Cell => "cell",
            Self::Other => "other",
        }
    }
}

/// One registered canonical template path and its local Origin Galaxy CRC.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateEntry {
    pub asset_pack_id: AssetPackId,
    pub canonical_path: String,
    pub local_crc: u32,
    pub kind: TemplateKind,
}

/// A wearable slot that passed [`ContentCatalog::filter_wearables`] and is safe to encode on wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedWearable {
    /// Original or substituted canonical slot.
    pub slot: WearableSlot,
    /// Local Origin Galaxy template CRC guaranteed to exist in the client's template table.
    pub local_crc: u32,
    /// If substituted from an unknown/unadmitted wearable, holds the original template path.
    pub substituted_from: Option<String>,
}

/// Why an incoming wearable slot was omitted before wire encoding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WearableDropReason {
    /// The wearable's asset pack is not in the space's allowed packs set.
    PackNotAllowed,
    /// The template path is unknown in the Origin Adapter's local catalog.
    UnknownTemplate,
    /// The template path exists in the catalog, but is not a wearable template.
    NotAWearable,
}

/// Audit entry describing a wearable dropped by [`ContentCatalog::filter_wearables`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DroppedWearable {
    pub asset_pack_id: String,
    pub template_path: String,
    pub reason: WearableDropReason,
}

/// Output of [`ContentCatalog::filter_wearables`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilteredWearables {
    /// Wearables safe to send to the Origin Galaxy client (never contains an unknown CRC).
    pub resolved: Vec<ResolvedWearable>,
    /// Wearables dropped because they were unrecognized or outside allowed asset packs.
    pub dropped: Vec<DroppedWearable>,
}

/// Normalizes a canonical SWG template path (lowercased ASCII, `/` separators).
pub fn normalize_template_path(path: &str) -> String {
    path.trim()
        .chars()
        .map(|c| match c {
            '\\' => '/',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

/// Bidirectional catalog mapping canonical asset pack template paths <-> local template CRCs,
/// with strict wearable filtering and optional safe fallback substitutions.
#[derive(Clone, Debug, Default)]
pub struct ContentCatalog {
    /// Primary index keyed by `(asset_pack_id, normalized_canonical_path)`.
    by_pack_and_path: BTreeMap<(AssetPackId, String), TemplateEntry>,
    /// Path lookup keyed by `normalized_canonical_path`.
    by_path: BTreeMap<String, TemplateEntry>,
    /// Reverse lookup keyed by `local_crc`.
    by_crc: BTreeMap<u32, TemplateEntry>,
    /// Exact canonical-path wearable substitutions: `unknown_path -> (target_pack, target_path)`.
    exact_wearable_fallbacks: BTreeMap<String, (AssetPackId, String)>,
    /// Prefix-based wearable substitutions (longest prefix wins): `prefix -> (target_pack, target_path)`.
    prefix_wearable_fallbacks: Vec<(String, AssetPackId, String)>,
}

impl ContentCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a canonical template path using SWG's standard normalized CRC32.
    pub fn register(
        &mut self,
        asset_pack_id: impl Into<AssetPackId>,
        canonical_path: &str,
        kind: TemplateKind,
    ) -> u32 {
        let crc = swg_crc32_normalized(canonical_path);
        self.register_with_crc(asset_pack_id, canonical_path, crc, kind);
        crc
    }

    /// Registers a canonical template path with an explicit fork-specific local template CRC.
    pub fn register_with_crc(
        &mut self,
        asset_pack_id: impl Into<AssetPackId>,
        canonical_path: &str,
        local_crc: u32,
        kind: TemplateKind,
    ) {
        let pack_id = asset_pack_id.into();
        let normalized = normalize_template_path(canonical_path);
        let entry = TemplateEntry {
            asset_pack_id: pack_id.clone(),
            canonical_path: normalized.clone(),
            local_crc,
            kind,
        };
        self.by_pack_and_path
            .insert((pack_id, normalized.clone()), entry.clone());
        self.by_path.insert(normalized, entry.clone());
        self.by_crc.insert(local_crc, entry);
    }

    /// Registers an exact fallback wearable mapping from an unknown/foreign canonical path to a
    /// known local wearable template.
    pub fn register_wearable_fallback(
        &mut self,
        unknown_path: &str,
        fallback_pack_id: impl Into<AssetPackId>,
        fallback_path: &str,
    ) {
        self.exact_wearable_fallbacks.insert(
            normalize_template_path(unknown_path),
            (
                fallback_pack_id.into(),
                normalize_template_path(fallback_path),
            ),
        );
    }

    /// Registers a prefix-based fallback wearable mapping (e.g.
    /// `"object/tangible/wearables/shirt/"` -> classic base shirt).
    pub fn register_wearable_prefix_fallback(
        &mut self,
        path_prefix: &str,
        fallback_pack_id: impl Into<AssetPackId>,
        fallback_path: &str,
    ) {
        let prefix = normalize_template_path(path_prefix);
        let target = (
            fallback_pack_id.into(),
            normalize_template_path(fallback_path),
        );
        self.prefix_wearable_fallbacks
            .retain(|(existing, _, _)| existing != &prefix);
        self.prefix_wearable_fallbacks
            .push((prefix, target.0, target.1));
        // Longest prefix first so more specific prefixes always win.
        self.prefix_wearable_fallbacks
            .sort_by(|a, b| b.0.len().cmp(&a.0.len()));
    }

    /// Looks up the local template CRC for a canonical path (normalized).
    pub fn local_crc_for_path(&self, canonical_path: &str) -> Option<u32> {
        let normalized = normalize_template_path(canonical_path);
        self.by_path.get(&normalized).map(|entry| entry.local_crc)
    }

    /// Looks up the canonical template path for a local Origin Galaxy CRC.
    pub fn canonical_path_for_crc(&self, local_crc: u32) -> Option<&str> {
        self.by_crc
            .get(&local_crc)
            .map(|entry| entry.canonical_path.as_str())
    }

    /// Looks up the full [`TemplateEntry`] for a local Origin Galaxy CRC.
    pub fn entry_for_crc(&self, local_crc: u32) -> Option<&TemplateEntry> {
        self.by_crc.get(&local_crc)
    }

    /// Looks up a template entry scoped to a specific asset pack.
    pub fn entry_for_pack_path(
        &self,
        pack_id: &AssetPackId,
        canonical_path: &str,
    ) -> Option<&TemplateEntry> {
        let normalized = normalize_template_path(canonical_path);
        self.by_pack_and_path.get(&(pack_id.clone(), normalized))
    }

    /// Returns all asset pack IDs present in this catalog.
    pub fn pack_ids(&self) -> BTreeSet<AssetPackId> {
        self.by_pack_and_path
            .keys()
            .map(|(pack_id, _)| pack_id.clone())
            .collect()
    }

    /// Fingerprint of what this catalog holds of an asset pack, as `sha256:<hex>`, or `None` if
    /// it holds nothing of it.
    ///
    /// It covers the pack id and the canonical path and kind of every template, in path order.
    /// Local CRCs are left out: they differ between Origin Galaxies that hold the same pack, which
    /// must all match the one `catalog_hash` of a Shared Space.
    pub fn pack_hash(&self, pack_id: &AssetPackId) -> Option<String> {
        let first = (pack_id.clone(), String::new());
        let mut entries = self
            .by_pack_and_path
            .range(first..)
            .take_while(|((pack, _), _)| pack == pack_id)
            .peekable();
        entries.peek()?;
        let mut listing = format!("sg-content-catalog.v1\n{}\n", pack_id.as_str());
        for ((_, path), entry) in entries {
            listing.extend([entry.kind.name(), " ", path, "\n"]);
        }
        Some(format!("sha256:{}", sha256_hex(listing.as_bytes())))
    }

    /// Resolves a species template path to its local CRC if it belongs to an allowed asset pack.
    pub fn resolve_species(
        &self,
        species_template: &str,
        allowed_packs: &BTreeSet<AssetPackId>,
    ) -> Option<u32> {
        let normalized = normalize_template_path(species_template);
        let entry = self.by_path.get(&normalized)?;
        if entry.kind == TemplateKind::Species && allowed_packs.contains(&entry.asset_pack_id) {
            Some(entry.local_crc)
        } else {
            None
        }
    }

    /// Resolves a species template path, falling back to `fallback_species_path` if the requested
    /// species is missing or outside `allowed_packs`.
    pub fn resolve_species_or_fallback(
        &self,
        species_template: &str,
        allowed_packs: &BTreeSet<AssetPackId>,
        fallback_species_path: &str,
    ) -> Option<u32> {
        self.resolve_species(species_template, allowed_packs)
            .or_else(|| self.resolve_species(fallback_species_path, allowed_packs))
    }

    /// Strictly filters a [`CharacterShell`]'s wearables against `allowed_packs` and this
    /// catalog BEFORE wire encoding.
    ///
    /// Every wearable whose asset pack is unadmitted or whose template path is unrecognized is
    /// either substituted via an explicitly registered allowed fallback or omitted cleanly so the
    /// client's `CreatureObject.cpp:1326` wearable loop never aborts and strips the outfit.
    pub fn filter_wearables(
        &self,
        shell: &CharacterShell,
        allowed_packs: &BTreeSet<AssetPackId>,
    ) -> FilteredWearables {
        let mut result = FilteredWearables::default();

        for slot in &shell.wearables {
            let pack_id = AssetPackId::from(slot.asset_pack_id.as_str());
            let normalized = normalize_template_path(&slot.template_path);

            let drop_reason = if !allowed_packs.contains(&pack_id) {
                Some(WearableDropReason::PackNotAllowed)
            } else {
                match self
                    .by_pack_and_path
                    .get(&(pack_id.clone(), normalized.clone()))
                {
                    Some(entry) if entry.kind == TemplateKind::Wearable => {
                        result.resolved.push(ResolvedWearable {
                            slot: WearableSlot {
                                asset_pack_id: entry.asset_pack_id.as_str().to_owned(),
                                template_path: entry.canonical_path.clone(),
                                customization_vars: slot.customization_vars.clone(),
                            },
                            local_crc: entry.local_crc,
                            substituted_from: None,
                        });
                        None
                    }
                    Some(_) => Some(WearableDropReason::NotAWearable),
                    None => Some(WearableDropReason::UnknownTemplate),
                }
            };

            if let Some(reason) = drop_reason {
                if let Some(fallback_entry) =
                    self.resolve_wearable_fallback(&normalized, allowed_packs)
                {
                    // Clear foreign customization variables on substitution because palette/var
                    // definitions may not match the fallback template.
                    result.resolved.push(ResolvedWearable {
                        slot: WearableSlot {
                            asset_pack_id: fallback_entry.asset_pack_id.as_str().to_owned(),
                            template_path: fallback_entry.canonical_path.clone(),
                            customization_vars: BTreeMap::new(),
                        },
                        local_crc: fallback_entry.local_crc,
                        substituted_from: Some(slot.template_path.clone()),
                    });
                } else {
                    result.dropped.push(DroppedWearable {
                        asset_pack_id: slot.asset_pack_id.clone(),
                        template_path: slot.template_path.clone(),
                        reason,
                    });
                }
            }
        }

        result
    }

    /// Returns a sanitized clone of `shell` containing only safe wearables from `filter_wearables`.
    pub fn sanitize_shell(
        &self,
        shell: &CharacterShell,
        allowed_packs: &BTreeSet<AssetPackId>,
    ) -> (CharacterShell, FilteredWearables) {
        let filtered = self.filter_wearables(shell, allowed_packs);
        let mut sanitized = shell.clone();
        sanitized.wearables = filtered
            .resolved
            .iter()
            .map(|item| item.slot.clone())
            .collect();
        (sanitized, filtered)
    }

    fn resolve_wearable_fallback(
        &self,
        normalized_unknown_path: &str,
        allowed_packs: &BTreeSet<AssetPackId>,
    ) -> Option<&TemplateEntry> {
        let candidate = self
            .exact_wearable_fallbacks
            .get(normalized_unknown_path)
            .map(|(m, p)| (m, p.as_str()))
            .or_else(|| {
                self.prefix_wearable_fallbacks
                    .iter()
                    .find(|(prefix, _, _)| normalized_unknown_path.starts_with(prefix.as_str()))
                    .map(|(_, m, p)| (m, p.as_str()))
            })?;

        if !allowed_packs.contains(candidate.0) {
            return None;
        }
        let entry = self
            .by_pack_and_path
            .get(&(candidate.0.clone(), candidate.1.to_owned()))?;
        (entry.kind == TemplateKind::Wearable).then_some(entry)
    }
}

/// Builds the default `sg.shared.assets.classic_base.v1` catalog shared across SWG lineages.
///
/// Includes classic player species (`human_male`, `human_female`, `twilek_male`, `twilek_female`,
/// `zabrak_male`, `rodian_male`, `wookiee_male`, `bothan_female`), classic wearables (shirt,
/// pants, boots, jacket, robe), and classic Tatooine cantina templates.
pub fn classic_base_catalog() -> ContentCatalog {
    use classic_templates::*;

    let mut catalog = ContentCatalog::new();
    let pack = AssetPackId::from(ASSETS_CLASSIC_BASE_V1);

    // Classic player species
    for path in [
        SPECIES_HUMAN_MALE,
        SPECIES_HUMAN_FEMALE,
        SPECIES_TWILEK_MALE,
        SPECIES_TWILEK_FEMALE,
        SPECIES_ZABRAK_MALE,
        SPECIES_RODIAN_MALE,
        SPECIES_WOOKIEE_MALE,
        SPECIES_BOTHAN_FEMALE,
    ] {
        catalog.register(pack.clone(), path, TemplateKind::Species);
    }

    // Classic wearables
    for path in [
        WEARABLE_SHIRT,
        WEARABLE_PANTS,
        WEARABLE_BOOTS,
        WEARABLE_JACKET,
        WEARABLE_ROBE,
    ] {
        catalog.register(pack.clone(), path, TemplateKind::Wearable);
    }

    // Classic Tatooine cantina terrain, building, cell, and portal layout
    catalog.register(pack.clone(), TERRAIN_TATOOINE, TemplateKind::Terrain);
    catalog.register(
        pack.clone(),
        BUILDING_TATOOINE_CANTINA,
        TemplateKind::Building,
    );
    catalog.register(pack.clone(), CELL_GENERIC, TemplateKind::Cell);
    catalog.register(pack, POB_TATOOINE_CANTINA, TemplateKind::Other);

    catalog
}
