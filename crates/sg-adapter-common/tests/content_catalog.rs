use std::collections::{BTreeMap, BTreeSet};

use sg_adapter_common::content_catalog::{
    classic_base_catalog, classic_templates, ContentCatalog, TemplateKind, WearableDropReason,
};
use sg_adapter_common::soe_udp::swg_crc32_normalized;
use sg_modules::{AssetPackId, ASSETS_CLASSIC_BASE_V1};
use sg_proto::{CharacterShell, WearableSlot};

fn classic_allowed() -> BTreeSet<AssetPackId> {
    BTreeSet::from([AssetPackId::from(ASSETS_CLASSIC_BASE_V1)])
}

fn slot(pack: &str, path: &str) -> WearableSlot {
    WearableSlot {
        asset_pack_id: pack.to_owned(),
        template_path: path.to_owned(),
        customization_vars: BTreeMap::from([("/private/index_color_1".to_owned(), 12)]),
    }
}

#[test]
fn classic_base_catalog_contains_species_wearables_and_tatooine_cantina() {
    let catalog = classic_base_catalog();
    let allowed = classic_allowed();

    // All required classic species
    for species in [
        classic_templates::SPECIES_HUMAN_MALE,
        classic_templates::SPECIES_HUMAN_FEMALE,
        classic_templates::SPECIES_TWILEK_MALE,
        classic_templates::SPECIES_TWILEK_FEMALE,
        classic_templates::SPECIES_ZABRAK_MALE,
        classic_templates::SPECIES_RODIAN_MALE,
        classic_templates::SPECIES_WOOKIEE_MALE,
        classic_templates::SPECIES_BOTHAN_FEMALE,
    ] {
        let crc = catalog
            .resolve_species(species, &allowed)
            .unwrap_or_else(|| panic!("missing species {species}"));
        assert_eq!(crc, swg_crc32_normalized(species));
        assert_eq!(catalog.canonical_path_for_crc(crc), Some(species));
    }

    // All required classic wearables
    for wearable in [
        classic_templates::WEARABLE_SHIRT,
        classic_templates::WEARABLE_PANTS,
        classic_templates::WEARABLE_BOOTS,
        classic_templates::WEARABLE_JACKET,
        classic_templates::WEARABLE_ROBE,
    ] {
        let crc = catalog
            .local_crc_for_path(wearable)
            .unwrap_or_else(|| panic!("missing wearable {wearable}"));
        assert_eq!(catalog.canonical_path_for_crc(crc), Some(wearable));
    }

    // Classic Tatooine cantina templates
    for cantina_tpl in [
        classic_templates::TERRAIN_TATOOINE,
        classic_templates::BUILDING_TATOOINE_CANTINA,
        classic_templates::CELL_GENERIC,
        classic_templates::POB_TATOOINE_CANTINA,
    ] {
        let crc = catalog
            .local_crc_for_path(cantina_tpl)
            .unwrap_or_else(|| panic!("missing cantina template {cantina_tpl}"));
        assert_eq!(catalog.canonical_path_for_crc(crc), Some(cantina_tpl));
    }
}

#[test]
fn filter_wearables_drops_unknown_item_without_stripping_subsequent_wearables() {
    // Reproduces the exact CreatureObject.cpp:1326 hazard: an unknown wearable sits BETWEEN
    // valid shirt and valid pants/boots. Dropping it before wire encoding ensures the client
    // equips the entire valid outfit instead of aborting the loop on the unknown CRC.
    let catalog = classic_base_catalog();
    let allowed = classic_allowed();

    let shell = CharacterShell {
        canonical_character_id: "resto:ch_42".into(),
        origin_galaxy_id: "restoration".into(),
        display_name: "ornj".into(),
        species_template: classic_templates::SPECIES_HUMAN_MALE.into(),
        scale: 1.0,
        wearables: vec![
            slot(ASSETS_CLASSIC_BASE_V1, classic_templates::WEARABLE_SHIRT),
            slot(
                ASSETS_CLASSIC_BASE_V1,
                "object/tangible/wearables/armor/shared_custom_fork_helmet.iff",
            ),
            slot(ASSETS_CLASSIC_BASE_V1, classic_templates::WEARABLE_PANTS),
            slot(
                "sg.shared.assets.restoration_custom.v1",
                "object/tangible/wearables/cape/shared_resto_cape.iff",
            ),
            slot(ASSETS_CLASSIC_BASE_V1, classic_templates::WEARABLE_BOOTS),
            // Smuggled non-wearable path must also be dropped.
            slot(
                ASSETS_CLASSIC_BASE_V1,
                classic_templates::SPECIES_HUMAN_MALE,
            ),
        ],
        ..Default::default()
    };

    let filtered = catalog.filter_wearables(&shell, &allowed);
    assert_eq!(filtered.resolved.len(), 3);
    assert_eq!(
        filtered.resolved[0].slot.template_path,
        classic_templates::WEARABLE_SHIRT
    );
    assert_eq!(
        filtered.resolved[1].slot.template_path,
        classic_templates::WEARABLE_PANTS
    );
    assert_eq!(
        filtered.resolved[2].slot.template_path,
        classic_templates::WEARABLE_BOOTS
    );
    // Every resolved CRC must be present in the local catalog and preserve customization vars.
    for resolved in &filtered.resolved {
        assert!(catalog.entry_for_crc(resolved.local_crc).is_some());
        assert_eq!(resolved.substituted_from, None);
        assert_eq!(
            resolved
                .slot
                .customization_vars
                .get("/private/index_color_1"),
            Some(&12)
        );
    }

    assert_eq!(filtered.dropped.len(), 3);
    assert_eq!(
        filtered.dropped[0].reason,
        WearableDropReason::UnknownTemplate
    );
    assert_eq!(
        filtered.dropped[1].reason,
        WearableDropReason::PackNotAllowed
    );
    assert_eq!(filtered.dropped[2].reason, WearableDropReason::NotAWearable);

    // sanitize_shell returns a clean CharacterShell containing only safe wearables.
    let (sanitized, _) = catalog.sanitize_shell(&shell, &allowed);
    assert_eq!(sanitized.wearables.len(), 3);
}

#[test]
fn filter_wearables_supports_safe_fallback_substitution_and_fork_crc_remapping() {
    let mut catalog = classic_base_catalog();
    let allowed = classic_allowed();

    // Suppose a fork maps classic jacket to a custom local CRC and substitutes custom robes
    // onto the classic base robe.
    let custom_jacket_crc = 0x7788_99AAu32;
    catalog.register_with_crc(
        ASSETS_CLASSIC_BASE_V1,
        classic_templates::WEARABLE_JACKET,
        custom_jacket_crc,
        TemplateKind::Wearable,
    );
    catalog.register_wearable_prefix_fallback(
        "object/tangible/wearables/robe/",
        ASSETS_CLASSIC_BASE_V1,
        classic_templates::WEARABLE_ROBE,
    );

    let shell = CharacterShell {
        wearables: vec![
            slot(ASSETS_CLASSIC_BASE_V1, classic_templates::WEARABLE_JACKET),
            slot(
                "sg.shared.assets.restoration_custom.v1",
                "object/tangible/wearables/robe/shared_jedi_elder_custom.iff",
            ),
        ],
        ..Default::default()
    };

    let filtered = catalog.filter_wearables(&shell, &allowed);
    assert!(filtered.dropped.is_empty());
    assert_eq!(filtered.resolved.len(), 2);

    assert_eq!(filtered.resolved[0].local_crc, custom_jacket_crc);
    assert_eq!(filtered.resolved[0].substituted_from, None);

    assert_eq!(
        filtered.resolved[1].slot.template_path,
        classic_templates::WEARABLE_ROBE
    );
    assert_eq!(
        filtered.resolved[1].local_crc,
        swg_crc32_normalized(classic_templates::WEARABLE_ROBE)
    );
    assert_eq!(
        filtered.resolved[1].substituted_from.as_deref(),
        Some("object/tangible/wearables/robe/shared_jedi_elder_custom.iff")
    );
    // Foreign customization vars are cleared on substitution.
    assert!(filtered.resolved[1].slot.customization_vars.is_empty());
}

#[test]
fn fallback_to_disallowed_pack_is_not_used() {
    let mut catalog = classic_base_catalog();
    let extra_mod = AssetPackId::from("sg.shared.assets.extra.v1");
    catalog.register(
        extra_mod.clone(),
        "object/tangible/wearables/shirt/shared_extra_shirt.iff",
        TemplateKind::Wearable,
    );
    catalog.register_wearable_fallback(
        "object/tangible/wearables/shirt/shared_unknown_shirt.iff",
        extra_mod,
        "object/tangible/wearables/shirt/shared_extra_shirt.iff",
    );

    let shell = CharacterShell {
        wearables: vec![slot(
            ASSETS_CLASSIC_BASE_V1,
            "object/tangible/wearables/shirt/shared_unknown_shirt.iff",
        )],
        ..Default::default()
    };

    // Only classic_base is allowed, so fallback pointing to sg.shared.assets.extra.v1 must not be
    // emitted.
    let filtered = catalog.filter_wearables(&shell, &classic_allowed());
    assert!(filtered.resolved.is_empty());
    assert_eq!(filtered.dropped.len(), 1);
}

/// The canonical paths other galaxies use for the same content, and the CRC-32 a client computes for
/// each when it builds its template table.
#[test]
fn classic_templates_are_retail_ones() {
    let catalog = classic_base_catalog();
    for (path, crc) in [
        (
            "object/tangible/wearables/shirt/shared_shirt_s03.iff",
            0x7CD9_24F2,
        ),
        (
            "object/tangible/wearables/pants/shared_pants_s01.iff",
            0x2B7E_916A,
        ),
        (
            "object/tangible/wearables/boots/shared_boots_s05.iff",
            0xC357_CC35,
        ),
        (
            "object/tangible/wearables/jacket/shared_jacket_s02.iff",
            0x4CC6_4E08,
        ),
        (
            "object/tangible/wearables/robe/shared_robe_s01.iff",
            0x766A_BB5A,
        ),
        (
            "object/building/player/city/shared_cantina_tatooine.iff",
            0xE2A7_C8E0,
        ),
    ] {
        assert_eq!(catalog.local_crc_for_path(path), Some(crc), "{path}");
    }
    assert!(catalog
        .local_crc_for_path("appearance/ply_tato_cantina_s01.pob")
        .is_some());
    for missing in [
        "object/tangible/wearables/shirt/shared_shirt_s01.iff",
        "object/tangible/wearables/boots/shared_boots_s01.iff",
        "object/tangible/wearables/jacket/shared_jacket_s01.iff",
    ] {
        assert_eq!(catalog.local_crc_for_path(missing), None, "{missing}");
    }
}

#[test]
fn pack_hashes_identify_what_a_catalog_holds_of_a_pack() {
    let classic = AssetPackId::from(ASSETS_CLASSIC_BASE_V1);
    let custom = AssetPackId::from("resto.shared.assets.custom.v1");
    let base = classic_base_catalog();
    let hash = base.pack_hash(&classic).unwrap();
    let hex = hash.strip_prefix("sha256:").unwrap();
    assert!(hex.len() == 64 && hex.bytes().all(|digit| digit.is_ascii_hexdigit()));
    // Shared Spaces pin this value, so a change of the format must be deliberate.
    assert_eq!(
        hash,
        "sha256:6eb60be5dbf2dd944e56fa56bca264585e78c8260aa5e71c534eafb97c185d18"
    );
    assert_eq!(base.pack_hash(&custom), None);

    // Neither the order of registration, nor local CRCs, nor other packs matter.
    let mut paths = [
        (classic_templates::WEARABLE_SHIRT, TemplateKind::Wearable),
        (classic_templates::SPECIES_HUMAN_MALE, TemplateKind::Species),
    ];
    let catalog = |paths: &[(&str, TemplateKind)], crc: u32| {
        let mut catalog = ContentCatalog::new();
        for (index, (path, kind)) in paths.iter().enumerate() {
            catalog.register_with_crc(ASSETS_CLASSIC_BASE_V1, path, crc + index as u32, *kind);
        }
        catalog
    };
    let ours = catalog(&paths, 1);
    paths.reverse();
    let mut theirs = catalog(&paths, 100);
    theirs.register(custom.clone(), "object/custom.iff", TemplateKind::Other);
    assert_eq!(ours.pack_hash(&classic), theirs.pack_hash(&classic));
    assert_ne!(theirs.pack_hash(&custom), theirs.pack_hash(&classic));

    // A missing template or another kind does.
    assert_ne!(
        ours.pack_hash(&classic),
        catalog(&paths[..1], 1).pack_hash(&classic)
    );
    paths[0].1 = TemplateKind::Other;
    assert_ne!(
        ours.pack_hash(&classic),
        catalog(&paths, 1).pack_hash(&classic)
    );
}
