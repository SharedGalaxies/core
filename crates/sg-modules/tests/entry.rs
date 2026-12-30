//! All-or-nothing entry from requirements and support (ADR-0008).

use sg_modules::{
    admit, admit_galaxy, check_entry, check_galaxy, AssetPackClaim, AssetPackId,
    AssetPackRequirement, ClientSupport, EntryRejection, GalaxySupport, MissingSupport, Name,
    Owner, RequirementId, Role, SignedManifestRef, SpaceRequirements, Where,
    ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_DOUBLE_HOOKS_V1, SYS_EVENTS_V1,
    SYS_FLIGHT_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};

const DANCE: &str = "sg.shared.capability.dance.v1";
const DUELS: &str = "sg.server.script.duels.v1";
const ARMOR: &str = "restoration.shared.assets.armor.v1";

fn cantina() -> SpaceRequirements {
    SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
    )
}

fn armor_manifest() -> SignedManifestRef {
    SignedManifestRef::new("https://assets.example/armor.json", "c2lnbmF0dXJl").unwrap()
}

fn missing(requirements: &[&str], asset_packs: &[&str]) -> MissingSupport {
    MissingSupport {
        requirements: requirements.iter().map(|id| (*id).into()).collect(),
        asset_packs: asset_packs.iter().map(|id| (*id).into()).collect(),
    }
}

fn refused(galaxy: MissingSupport, client: MissingSupport) -> Result<(), EntryRejection> {
    Err(EntryRejection { galaxy, client })
}

fn installed(ids: &[&str]) -> Vec<AssetPackClaim> {
    let claim = |id: &&str| AssetPackClaim::new(*id, None);
    ids.iter().map(claim).collect()
}

#[test]
fn a_galaxy_that_supports_everything_is_let_in_whatever_else_it_supports() {
    let exact = GalaxySupport::new([SYS_SPATIAL_V1], [ASSETS_CLASSIC_BASE_V1]);
    let more = GalaxySupport::new(
        [SYS_SPATIAL_V1, DANCE, DUELS],
        [ASSETS_CLASSIC_BASE_V1, ARMOR],
    );

    for galaxy in [exact, more] {
        assert_eq!(check_entry(&galaxy, None, &cantina()), Ok(()));
        assert_eq!(check_galaxy(&galaxy, &cantina()), Ok(()));
    }
}

#[test]
fn a_refusal_names_everything_that_each_side_lacks() {
    let mut space = cantina();
    space.requires.extend([DANCE.into(), DUELS.into()]);
    let galaxy = GalaxySupport::new([SYS_SPATIAL_V1], [ASSETS_CLASSIC_BASE_V1]);
    let client = ClientSupport::new([SYS_SPATIAL_V1], []);

    let refusal = check_entry(&galaxy, Some(&client), &space).unwrap_err();
    assert_eq!(refusal.galaxy, missing(&[DUELS, DANCE], &[]));
    assert_eq!(refusal.client, missing(&[DANCE], &[ASSETS_CLASSIC_BASE_V1]));
    assert_eq!(
        refusal.to_string(),
        "this Shared Space has requirements that are not supported: \
         the Origin Galaxy lacks sg.server.script.duels.v1, sg.shared.capability.dance.v1, \
         the player's client lacks sg.shared.capability.dance.v1, sg.shared.assets.classic_base.v1"
    );

    // Nobody can say anything about a client that is not known.
    assert_eq!(
        check_galaxy(&galaxy, &space),
        refused(missing(&[DUELS, DANCE], &[]), missing(&[], &[]))
    );
}

/// What a galaxy supports is good news for whoever browses, and no proof about the client that
/// stands at the door.
#[test]
fn a_client_that_is_not_declared_gets_no_capability_from_its_galaxy() {
    let galaxy = GalaxySupport::new(
        [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1, DANCE, DUELS],
        [ASSETS_CLASSIC_BASE_V1],
    );
    let base = || AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    let streamed = SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [
            base(),
            AssetPackRequirement::streamable(ARMOR, armor_manifest()),
        ],
    );
    let dancing = SpaceRequirements::new([DANCE], [base()]);
    for (space, lacks) in [
        (&streamed, missing(&[], &[ARMOR])),
        (&dancing, missing(&[DANCE], &[])),
    ] {
        assert_eq!(check_galaxy(&galaxy, space), Ok(()));
        let refusal = refused(missing(&[], &[]), lacks);
        assert_eq!(check_entry(&galaxy, None, space), refusal);
    }
    // Script Modules are up to the galaxy, and the base files are part of its client.
    let duels = SpaceRequirements::new([DUELS], [base()]);
    assert_eq!(check_entry(&galaxy, None, &duels), Ok(()));
}

#[test]
fn a_script_module_needs_the_support_of_the_galaxy_only() {
    let space = SpaceRequirements::new([DUELS], []);
    let client = ClientSupport::new([SYS_SPATIAL_V1], []);
    let with = GalaxySupport::new([SYS_SPATIAL_V1, DUELS], [""; 0]);
    let without = GalaxySupport::new([SYS_SPATIAL_V1], [""; 0]);

    assert_eq!(check_entry(&with, Some(&client), &space), Ok(()));
    assert_eq!(
        check_entry(&without, Some(&client), &space),
        refused(missing(&[DUELS], &[]), missing(&[], &[]))
    );
}

#[test]
fn another_version_does_not_satisfy_a_requirement() {
    let galaxy = GalaxySupport::new(
        ["sg.shared.capability.spatial.v2"],
        [ASSETS_CLASSIC_BASE_V1],
    );

    assert!(check_entry(&galaxy, None, &cantina()).is_err());
}

#[test]
fn every_space_requires_the_spatial_capability() {
    let without = GalaxySupport::new([DANCE], [""; 0]);
    let with = GalaxySupport::new([SYS_SPATIAL_V1], [""; 0]);

    for space in [
        SpaceRequirements::default(),
        SpaceRequirements::new([""; 0], []),
    ] {
        assert_eq!(
            check_entry(&without, None, &space),
            refused(missing(&[SYS_SPATIAL_V1], &[]), missing(&[], &[]))
        );
        assert_eq!(check_entry(&with, None, &space), Ok(()));
    }
}

#[test]
fn a_pack_that_nobody_has_installed_must_be_streamable_and_streamed_by_both() {
    let streamable = AssetPackRequirement::streamable(ARMOR, armor_manifest());
    let local = AssetPackRequirement::local(ARMOR);
    let streaming = [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1];
    let plain = [SYS_SPATIAL_V1];
    let answer = |galaxy: &[&str], client: Option<&[&str]>, pack: &AssetPackRequirement| {
        let galaxy = GalaxySupport::new(galaxy.iter().copied(), [""; 0]);
        let space = SpaceRequirements::new([SYS_SPATIAL_V1], [pack.clone()]);
        let Some(client) = client else {
            return check_galaxy(&galaxy, &space);
        };
        let client = ClientSupport::new(client.iter().copied(), []);
        check_entry(&galaxy, Some(&client), &space)
    };
    let nothing = || missing(&[], &[]);
    let armor = || missing(&[], &[ARMOR]);

    assert_eq!(answer(&streaming, None, &streamable), Ok(()));
    assert_eq!(answer(&streaming, Some(&streaming), &streamable), Ok(()));
    let client_lacks = refused(nothing(), armor());
    assert_eq!(answer(&streaming, Some(&plain), &streamable), client_lacks);
    let galaxy_lacks = refused(armor(), nothing());
    assert_eq!(answer(&plain, None, &streamable), galaxy_lacks);
    assert_eq!(answer(&plain, Some(&streaming), &streamable), galaxy_lacks);
    assert_eq!(answer(&streaming, None, &local), galaxy_lacks);
    let both_lack = refused(armor(), armor());
    assert_eq!(answer(&streaming, Some(&streaming), &local), both_lack);
}

#[test]
fn an_installed_pack_needs_no_streaming() {
    let galaxy = GalaxySupport::new([SYS_SPATIAL_V1], [ARMOR]);
    let armor = AssetPackRequirement::streamable(ARMOR, armor_manifest());
    let space = SpaceRequirements::new([SYS_SPATIAL_V1], [armor]);
    let with = ClientSupport::new([SYS_SPATIAL_V1], installed(&[ARMOR]));
    let without = ClientSupport::new([SYS_SPATIAL_V1], []);

    assert_eq!(check_entry(&galaxy, None, &space), Ok(()));
    assert_eq!(check_entry(&galaxy, Some(&with), &space), Ok(()));
    assert_eq!(
        check_entry(&galaxy, Some(&without), &space),
        refused(missing(&[], &[]), missing(&[], &[ARMOR]))
    );
}

/// Two players of one galaxy can differ, and neither can exceed it.
#[test]
fn a_client_narrows_what_its_galaxy_supports_and_never_widens_it() {
    let space = SpaceRequirements::new(
        [DANCE],
        [
            AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1),
            AssetPackRequirement::streamable(ARMOR, armor_manifest()),
        ],
    );
    let patched = ClientSupport::new(
        [SYS_SPATIAL_V1, DANCE, SYS_ASSETS_STREAM_V1],
        installed(&[ASSETS_CLASSIC_BASE_V1]),
    );
    let unpatched = ClientSupport::new([SYS_SPATIAL_V1], installed(&[ASSETS_CLASSIC_BASE_V1]));
    let wide = GalaxySupport::new(
        [SYS_SPATIAL_V1, DANCE, SYS_ASSETS_STREAM_V1],
        [ASSETS_CLASSIC_BASE_V1],
    );
    let narrow = GalaxySupport::new([SYS_SPATIAL_V1], [ASSETS_CLASSIC_BASE_V1]);

    assert_eq!(check_entry(&wide, Some(&patched), &space), Ok(()));
    assert_eq!(
        check_entry(&wide, Some(&unpatched), &space),
        refused(missing(&[], &[]), missing(&[DANCE], &[ARMOR]))
    );
    assert_eq!(
        check_entry(&narrow, Some(&patched), &space),
        refused(missing(&[DANCE], &[ARMOR]), missing(&[], &[]))
    );
}

/// A client that says it has files its galaxy does not know cannot be shown them there.
#[test]
fn a_pack_that_only_the_client_has_is_missing_from_the_galaxy() {
    let pack = AssetPackRequirement::streamable(ARMOR, armor_manifest());
    let space = SpaceRequirements::new([SYS_SPATIAL_V1], [pack]);
    let galaxy = GalaxySupport::new([SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1], [""; 0]);
    let client = ClientSupport::new([SYS_SPATIAL_V1], installed(&[ARMOR]));

    assert_eq!(
        check_entry(&galaxy, Some(&client), &space),
        refused(missing(&[], &[ARMOR]), missing(&[], &[]))
    );
}

#[test]
fn a_pinned_pack_needs_a_client_with_exactly_those_files_or_streaming() {
    let galaxy = GalaxySupport::new(
        [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1],
        [ASSETS_CLASSIC_BASE_V1],
    );
    let client = |hash: &str| {
        let base = AssetPackClaim::new(ASSETS_CLASSIC_BASE_V1, Some(hash.into()));
        ClientSupport::new([SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1], [base])
    };
    let space = |pack: AssetPackRequirement| {
        SpaceRequirements::new(
            [SYS_SPATIAL_V1],
            [pack.with_catalog_hash("sha256:expected")],
        )
    };
    let installed = space(AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1));
    let client_lacks = refused(missing(&[], &[]), missing(&[], &[ASSETS_CLASSIC_BASE_V1]));

    assert_eq!(check_entry(&galaxy, None, &installed), client_lacks);
    assert_eq!(check_galaxy(&galaxy, &installed), client_lacks);
    let same = client("sha256:expected");
    assert_eq!(check_entry(&galaxy, Some(&same), &installed), Ok(()));
    let stale = client("sha256:stale");
    assert_eq!(check_entry(&galaxy, Some(&stale), &installed), client_lacks);

    let manifest = armor_manifest();
    let streamed = space(AssetPackRequirement::streamable(
        ASSETS_CLASSIC_BASE_V1,
        manifest,
    ));
    assert_eq!(check_entry(&galaxy, Some(&stale), &streamed), Ok(()));
}

#[test]
fn a_published_pack_can_be_installed_as_a_mod_without_the_galaxy() {
    let space = |pack| SpaceRequirements::new([SYS_SPATIAL_V1], [pack]);
    let published = AssetPackRequirement::streamable(ARMOR, armor_manifest());
    let pinned = space(published.clone().with_catalog_hash("sha256:one"));
    let galaxy = GalaxySupport::new([SYS_SPATIAL_V1], [] as [&str; 0]);
    let with_mod = |hashes: &[&str]| {
        let claim = |hash: &&str| AssetPackClaim::new(ARMOR, Some((*hash).into()));
        ClientSupport::new([SYS_SPATIAL_V1], hashes.iter().map(claim))
    };
    let install = refused(missing(&[], &[]), missing(&[], &[ARMOR]));

    assert_eq!(
        check_entry(&galaxy, Some(&with_mod(&["sha256:one"])), &pinned),
        Ok(())
    );
    // A pack has two fingerprints, and a client with it claims both.
    let both = with_mod(&["sha256:two", "sha256:one"]);
    assert_eq!(check_entry(&galaxy, Some(&both), &pinned), Ok(()));

    // Without the right one, it is the player who has something to install.
    for client in [
        Some(with_mod(&[])),
        Some(with_mod(&["sha256:two"])),
        Some(ClientSupport::new([SYS_SPATIAL_V1], installed(&[ARMOR]))),
        None,
    ] {
        assert_eq!(check_entry(&galaxy, client.as_ref(), &pinned), install);
    }
    assert_eq!(check_galaxy(&galaxy, &pinned), install);

    // Nobody can tell whether a mod is the right one unless the pack is published and pinned.
    let unpinned = space(published);
    let unpublished = space(AssetPackRequirement::local(ARMOR).with_catalog_hash("sha256:one"));
    for space in [unpinned, unpublished] {
        assert_eq!(
            check_entry(&galaxy, Some(&with_mod(&["sha256:one"])), &space),
            refused(missing(&[], &[ARMOR]), missing(&[], &[]))
        );
    }
}

#[test]
fn a_requirement_is_a_versioned_capability_or_script_module() {
    for (id, is_capability, needs_client) in [
        ("sg.shared.capability.spatial.v1", true, true),
        ("sg.client.capability.assets_stream.v1", true, true),
        ("sg.server.capability.events.v4294967295", true, false),
        ("sg.server.script.kit.v1", false, false),
        ("space.server.script.house.v1", false, false),
        ("community.a-b_1.server.script.duels.v2", false, false),
        ("swg-source.server.script.space.combat.v12", false, false),
        ("restoration.shared.capability.mounts.v1", true, true),
    ] {
        let parsed = RequirementId::parse(id).unwrap();
        assert_eq!(parsed.as_str(), id);
        assert_eq!(parsed.is_capability(), is_capability, "{id}");
        assert_eq!(parsed.needs_client(), needs_client, "{id}");
    }
    for id in [
        "",
        "sg",
        "sg.shared",
        "sg.shared.capability",
        "sg.shared.capability.v1",
        "sg.shared.capability.spatial",
        "sg.shared.capability.spatial.1",
        "sg.shared.capability.spatial.v",
        "sg.shared.capability.spatial.v0",
        "sg.shared.capability.spatial.v01",
        "sg.shared.capability.spatial.v+1",
        "sg.shared.capability.spatial.v4294967296",
        "sg.shared.capability..v1",
        "sg.shared.capability.a..b.v1",
        "sg.shared.capability.Spatial.v1",
        "sg.shared.capability.spa tial.v1",
        "sg.shared.capability.spa-tial.v1",
        "sg.everywhere.capability.spatial.v1",
        // Script Modules run on the Shared Core alone.
        "sg.shared.script.kit.v1",
        "sg.client.script.kit.v1",
        "sg.server.gadget.kit.v1",
        ASSETS_CLASSIC_BASE_V1,
        // Nobody is called that.
        "server.server.script.kit.v1",
        "community.server.script.kit.v1",
        "community.shared.server.script.kit.v1",
        "Lowlight.server.script.kit.v1",
        "script.kit.v1",
        "sys.spatial.v1",
        "content.classic_base.v1",
        "core.spatial.v1",
    ] {
        assert!(RequirementId::parse(id).is_err(), "{id:?}");
    }
    let longest = format!("sg.server.script.{}.v1", "x".repeat(128 - 20));
    assert_eq!(longest.len(), 128);
    assert!(RequirementId::parse(&longest).is_ok());
    assert!(RequirementId::parse(&longest.replace(".v1", "x.v1")).is_err());
}

#[test]
fn a_name_says_who_publishes_it_and_who_needs_it() {
    let name = Name::parse("community.ornj.shared.assets.world.glade.v3").unwrap();
    assert_eq!(name.owner, Owner::Community("ornj"));
    assert_eq!(name.owner.to_string(), "community.ornj");
    assert_eq!((name.place, name.kind), (Where::Shared, "assets"));
    assert_eq!((name.name, name.version), ("world.glade", 3));
    for (id, owner) in [
        (ASSETS_CLASSIC_BASE_V1, Owner::Platform),
        ("space.shared.assets.field.v1", Owner::Space),
        ("lowlight.shared.assets.hats.v1", Owner::Galaxy("lowlight")),
    ] {
        assert_eq!(Name::parse(id).unwrap().owner, owner);
    }
    let publisher = |id: &str| {
        let pack = AssetPackId::parse(id).unwrap();
        pack.publisher().map(str::to_owned)
    };
    let by_both = [
        "ornj.shared.assets.x.v1",
        "community.ornj.shared.assets.x.v1",
    ];
    assert!(by_both
        .map(publisher)
        .iter()
        .all(|id| *id == Some("ornj".into())));
    assert_eq!(publisher(ASSETS_CLASSIC_BASE_V1), None);
    for wrong in [
        SYS_SPATIAL_V1,
        "wardrobe",
        "assets.classic_base.v1",
        // The galaxy and the client both have to know a pack.
        "sg.server.assets.foo.v1",
        "sg.client.assets.foo.v1",
    ] {
        assert!(AssetPackId::parse(wrong).is_err(), "{wrong}");
    }
}

#[test]
fn names_from_before_have_one_current_name_or_none() {
    for (old, current) in [
        ("core.spatial.v1", SYS_SPATIAL_V1),
        ("cap.assets.stream.v1", SYS_ASSETS_STREAM_V1),
        ("cap.mail.v12", "sg.shared.capability.mail.v12"),
        ("sys.spatial.v1", SYS_SPATIAL_V1),
        ("sys.scene.v1", SYS_SCENE_V1),
        ("sys.world.v1", SYS_WORLD_V1),
        ("sys.flight.v1", SYS_FLIGHT_V1),
        ("sys.gameplay_display.v1", SYS_GAMEPLAY_DISPLAY_V1),
        ("sys.assets.stream.v1", SYS_ASSETS_STREAM_V1),
        ("sys.events.v1", SYS_EVENTS_V1),
        ("sys.double_hooks.v1", SYS_DOUBLE_HOOKS_V1),
        ("script.sabacc.v1", "sg.server.script.sabacc.v1"),
        ("script.cantina_kit.v1", "sg.server.script.kit.v1"),
        (
            "script.galaxy.swg-source.combat.moves.v2",
            "swg-source.server.script.combat.moves.v2",
        ),
        (
            "script.community.sg.duel_arena.v1",
            "sg.server.script.duel_arena.v1",
        ),
        (
            "script.community.ornj.bridge.v1",
            "community.ornj.server.script.bridge.v1",
        ),
    ] {
        assert_eq!(RequirementId::parse_legacy(old), Ok(current.into()));
        let refusal = RequirementId::parse(old).unwrap_err().to_string();
        assert!(refusal.contains(current), "{refusal}");
    }
    for id in [
        "cap.foo-bar.v1",
        "cap.mail",
        "cap.mail.v0",
        "sys.v1",
        "script.galaxy.restoration.v1",
        "script.galaxy.server.combat.v1",
        "script.community.ornj.v1",
        "nonsense",
        SYS_SPATIAL_V1,
        "sg.server.script.kit.v1",
    ] {
        assert!(RequirementId::parse_legacy(id).is_err(), "{id:?}");
    }
    for (old, current) in [
        ("content.classic_base.v1", ASSETS_CLASSIC_BASE_V1),
        ("assets.classic_base.v1", ASSETS_CLASSIC_BASE_V1),
        (ASSETS_CLASSIC_BASE_V1, ASSETS_CLASSIC_BASE_V1),
        (
            "assets.world_tatooine.v1",
            "sg.shared.assets.world.tatooine.v1",
        ),
        ("assets.lowlight.hats.v2", "lowlight.shared.assets.hats.v2"),
        ("wardrobe", "wardrobe"),
        ("assets.uncatalogued", "assets.uncatalogued"),
    ] {
        assert_eq!(AssetPackId::from_legacy(old), current.into());
    }
}

/// The names from before ADR-0013 began with words that a galaxy can be called today.
#[test]
fn a_galaxy_called_like_an_old_name_keeps_the_names_of_what_it_publishes() {
    for galaxy in ["core", "sys", "cap", "script", "assets", "content"] {
        for rest in [
            "server.script.duel.v1",
            "shared.capability.mounts.v1",
            "server.capability.events.v1",
        ] {
            let id = format!("{galaxy}.{rest}");
            assert_eq!(RequirementId::parse(&id), Ok(id.as_str().into()));
            assert!(RequirementId::parse_legacy(&id).is_err(), "{id}");
        }
        let pack = format!("{galaxy}.shared.assets.hats.v1");
        assert_eq!(AssetPackId::from_legacy(&pack), pack.as_str().into());
        // One that is wrong is not taken for an old name either.
        let wrong = format!("{galaxy}.shared.script.duel.v1");
        let refusal = RequirementId::parse(&wrong).unwrap_err().to_string();
        assert!(refusal.contains("is not a requirement"), "{refusal}");
        let wrong = format!("{galaxy}.server.assets.hats.v1");
        let refusal = AssetPackId::parse(&wrong).unwrap_err().to_string();
        assert!(refusal.contains("is not an asset pack"), "{refusal}");
    }
    let old = RequirementId::parse_legacy("script.galaxy.core.duel.v1");
    assert_eq!(old, Ok("core.server.script.duel.v1".into()));
}

/// What runs on servers alone has nothing to do with a player's client, while the rest takes both.
#[test]
fn a_client_answers_only_for_what_it_has_a_part_in() {
    let server = [SYS_EVENTS_V1, SYS_DOUBLE_HOOKS_V1, MECHANICS];
    let both = [SYS_SCENE_V1, SYS_ASSETS_STREAM_V1];
    let space = SpaceRequirements::new(server.into_iter().chain(both), []);
    let everything = [&[SYS_SPATIAL_V1][..], &server, &both].concat();
    let galaxy = |lacks: &str| {
        let supports = everything.iter().copied().filter(|id| *id != lacks);
        GalaxySupport::new(supports, [""; 0])
    };
    let client = |supports: &[&str]| ClientSupport::new(supports.iter().copied(), []);
    let able = client(&[SYS_SPATIAL_V1, both[0], both[1]]);
    assert_eq!(check_entry(&galaxy(""), Some(&able), &space), Ok(()));
    assert_eq!(check_galaxy(&galaxy(""), &space), Ok(()));

    let refusal = check_entry(&galaxy(""), Some(&client(&[])), &space).unwrap_err();
    assert_eq!(refusal.galaxy, missing(&[], &[]));
    let lacks = missing(&[SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1, SYS_SCENE_V1], &[]);
    assert_eq!(refusal.client, lacks);

    // Nothing makes up for a galaxy that lacks one, wherever it runs.
    for lacks in &everything {
        let everybody = client(&everything);
        for refusal in [
            check_entry(&galaxy(lacks), Some(&everybody), &space),
            check_galaxy(&galaxy(lacks), &space),
        ] {
            assert_eq!(refusal.unwrap_err().galaxy, missing(&[lacks], &[]));
        }
    }
}

const MECHANICS: &str = "restoration.server.script.mechanics.v1";

#[test]
fn a_visitor_brings_the_optional_modules_that_it_has_everything_for() {
    let space = SpaceRequirements {
        optional: [
            (
                MECHANICS.into(),
                [MECHANICS.into(), SYS_DOUBLE_HOOKS_V1.into()].into(),
            ),
            (SYS_EVENTS_V1.into(), [SYS_EVENTS_V1.into()].into()),
        ]
        .into(),
        ..SpaceRequirements::new([SYS_SPATIAL_V1], [])
    };
    let modules = |supports: &[&str], capabilities: &[&str]| {
        let galaxy = GalaxySupport::new(supports.iter().copied(), [""; 0]);
        let client = ClientSupport::new(capabilities.iter().copied(), []);
        let admission = admit(&galaxy, Some(&client), &space).unwrap();
        assert_eq!(admission.role, Role::Participant);
        assert!(admission.missing.is_empty());
        let modules = admission.modules.iter().map(ToString::to_string);
        modules.collect::<Vec<_>>()
    };
    let all = [SYS_SPATIAL_V1, SYS_DOUBLE_HOOKS_V1, MECHANICS];
    assert_eq!(modules(&all, &all[..2]), [MECHANICS]);
    // Neither runs on the client.
    assert_eq!(modules(&all, &all[..1]), [MECHANICS]);
    assert!(modules(&all[..2], &all[..2]).is_empty());
}

#[test]
fn whoever_cannot_take_part_watches_if_the_space_has_spectators() {
    let strict = SpaceRequirements::new([MECHANICS], []);
    let lenient = SpaceRequirements {
        spectators: Some([SYS_SPATIAL_V1.into(), SYS_SCENE_V1.into()].into()),
        ..strict.clone()
    };
    let admitted = |supports: &[&str], space| {
        let galaxy = GalaxySupport::new(supports.iter().copied(), [""; 0]);
        let client = ClientSupport::new(supports.iter().copied(), []);
        admit(&galaxy, Some(&client), space)
    };
    let watches = [SYS_SPATIAL_V1, SYS_SCENE_V1];
    let refusal = admitted(&watches, &strict).unwrap_err();
    assert_eq!(refusal.galaxy.requirements, [MECHANICS.into()]);
    let admission = admitted(&watches, &lenient).unwrap();
    assert_eq!(admission.role, Role::Spectator);
    assert_eq!(admission.missing, refusal);
    // Without what a spectator needs, it is refused, and told what a participant lacks.
    assert_eq!(admitted(&watches[..1], &lenient), Err(refusal));
    let fights = [SYS_SPATIAL_V1, MECHANICS];
    let admission = admitted(&fights, &lenient).unwrap();
    assert_eq!(admission.role, Role::Participant);
}

#[test]
fn a_galaxy_whose_players_need_only_a_pack_to_watch_learns_which() {
    let pinned = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1).with_catalog_hash("sha256:1");
    let space = SpaceRequirements {
        spectators: Some([SYS_SCENE_V1.into()].into()),
        ..SpaceRequirements::new([MECHANICS], [pinned])
    };
    let galaxy =
        |supports: &[&str]| GalaxySupport::new(supports.iter().copied(), [ASSETS_CLASSIC_BASE_V1]);
    let watches = galaxy(&[SYS_SPATIAL_V1, SYS_SCENE_V1]);
    let refusal = admit_galaxy(&watches, &space).unwrap_err();
    assert_eq!(refusal.galaxy, missing(&[], &[]));
    assert_eq!(refusal.client, missing(&[], &[ASSETS_CLASSIC_BASE_V1]));
    // One that lacks more to watch is told what a participant lacks, as is one with a known client.
    let refusal = admit_galaxy(&galaxy(&[SYS_SPATIAL_V1]), &space).unwrap_err();
    assert_eq!(refusal.galaxy, missing(&[MECHANICS], &[]));
    let client = ClientSupport::new([SYS_SPATIAL_V1, SYS_SCENE_V1], []);
    let refusal = admit(&watches, Some(&client), &space).unwrap_err();
    assert_eq!(refusal.galaxy, missing(&[MECHANICS], &[]));
}

#[test]
fn only_its_publisher_can_support_a_first_party_module() {
    let id = |id: &str| RequirementId::parse(id).unwrap();
    assert_eq!(id(MECHANICS).publisher(), Some("restoration"));
    let hyphen = id("swg-source.server.script.combat.moves.v2");
    assert_eq!(hyphen.publisher(), Some("swg-source"));
    assert!(hyphen.is_first_party());
    assert!(hyphen.can_be_supported_by("swg-source"));
    assert!(!hyphen.can_be_supported_by("restoration"));
    for anyones in [
        "community.ornj.server.script.bridge.v1",
        "sg.server.script.sabacc.v1",
        "space.server.script.house.v1",
        SYS_SCENE_V1,
    ] {
        let anyones = id(anyones);
        assert_eq!(anyones.publisher(), None);
        assert!(!anyones.is_first_party());
        assert!(anyones.can_be_supported_by("restoration"));
    }
}
