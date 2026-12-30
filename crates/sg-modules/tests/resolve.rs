//! Requirements worked out from what a Shared Space is made of.

use sg_modules::{
    check_galaxy, resolve, AssetPackRequirement, GalaxySupport, LibraryError, ModuleLibrary,
    Needer, Needs, Required, RequirementId, ResolveError, ResolveLimit, SignedManifestRef,
    SpaceDefinition, SpaceRequirements, SpaceScript, ASSETS_CLASSIC_BASE_V1,
    MAX_PROVENANCE_ENTRIES, MAX_RESOLVED_REQUIREMENTS, MAX_TRAVERSAL_STEPS, SYS_DOUBLE_HOOKS_V1,
    SYS_EVENTS_V1, SYS_FLIGHT_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SPATIAL_V1, SYS_WORLD_V1,
};

const CARDS: &str = "sg.server.script.table_cards.v1";
const TURNS: &str = "sg.server.script.turns.v1";
const TIMERS: &str = "sg.shared.capability.timers.v1";
const PROPS: &str = "sg.shared.capability.props.v1";
const CARD_ART: &str = "lowlight.shared.assets.cards.v1";

fn card_art() -> AssetPackRequirement {
    let manifest = SignedManifestRef::new("https://assets.example/cards.json", "sig").unwrap();
    AssetPackRequirement::streamable(CARD_ART, manifest)
}

/// Cards need turns, which need timers.
fn library() -> ModuleLibrary {
    let mut library = ModuleLibrary::default();
    library.add_asset_pack(card_art()).unwrap();
    let cards = Needs::new([TURNS, PROPS], [CARD_ART]);
    library.add_module(CARDS.into(), cards).unwrap();
    let turns = Needs::new([TIMERS], [""; 0]);
    library.add_module(TURNS.into(), turns).unwrap();
    library
}

fn cantina() -> SpaceDefinition {
    SpaceDefinition {
        scene: Needs::new([""; 0], [ASSETS_CLASSIC_BASE_V1]),
        ..Default::default()
    }
}

fn required(space: &SpaceDefinition, library: &ModuleLibrary) -> Vec<String> {
    let resolved = resolve(space, library).unwrap();
    let ids = resolved.requirements.requires.iter();
    ids.map(ToString::to_string).collect()
}

#[test]
fn requirements_follow_every_dependency() {
    let space = SpaceDefinition {
        uses: [CARDS.into()].into(),
        ..cantina()
    };

    let resolved = resolve(&space, &library()).unwrap();

    let ids = resolved.requirements.requires.iter();
    let ids: Vec<&str> = ids.map(|id| id.as_str()).collect();
    assert_eq!(ids, [CARDS, TURNS, PROPS, SYS_SPATIAL_V1, TIMERS]);
    assert_eq!(
        resolved.requirements.asset_packs,
        [
            card_art(),
            AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1),
        ]
    );
    let because = |what: Required| Vec::from_iter(resolved.needed_by[&what].clone());
    let requirement = |id: &str| because(Required::Requirement(id.into()));
    let pack = |id: &str| because(Required::AssetPack(id.into()));
    assert_eq!(requirement(SYS_SPATIAL_V1), [Needer::EverySpace]);
    assert_eq!(requirement(CARDS), [Needer::Space]);
    assert_eq!(requirement(TIMERS), [Needer::Module(TURNS.into())]);
    assert_eq!(pack(CARD_ART), [Needer::Module(CARDS.into())]);
    assert_eq!(pack(ASSETS_CLASSIC_BASE_V1), [Needer::Scene]);
}

#[test]
fn a_scripts_needs_are_required_and_the_script_is_not() {
    let greeter = SpaceScript {
        name: "greeter".into(),
        needs: Needs::new([TURNS], [""; 0]),
    };
    let space = SpaceDefinition {
        scripts: vec![greeter],
        ..cantina()
    };

    let resolved = resolve(&space, &library()).unwrap();

    assert_eq!(
        required(&space, &library()),
        [TURNS, SYS_SPATIAL_V1, TIMERS]
    );
    assert_eq!(
        resolved.needed_by[&Required::Requirement(TURNS.into())],
        [Needer::Script("greeter".into())].into()
    );
    let galaxy = GalaxySupport::new([SYS_SPATIAL_V1, TURNS, TIMERS], [ASSETS_CLASSIC_BASE_V1]);
    assert_eq!(check_galaxy(&galaxy, &resolved.requirements), Ok(()));
}

#[test]
fn a_space_without_modules_requires_only_what_every_space_does() {
    assert_eq!(required(&cantina(), &library()), [SYS_SPATIAL_V1]);
}

#[test]
fn modules_may_depend_on_each_other_in_a_circle() {
    let mut library = ModuleLibrary::default();
    for (id, other) in [
        ("sg.server.script.a.v1", "sg.server.script.b.v1"),
        ("sg.server.script.b.v1", "sg.server.script.a.v1"),
    ] {
        let needs = Needs::new([other], [""; 0]);
        library.add_module(id.into(), needs).unwrap();
    }
    let space = SpaceDefinition {
        uses: ["sg.server.script.a.v1".into()].into(),
        ..Default::default()
    };

    assert_eq!(
        required(&space, &library),
        [
            "sg.server.script.a.v1",
            "sg.server.script.b.v1",
            SYS_SPATIAL_V1
        ]
    );
}

#[test]
fn an_undefined_dependency_is_reported_with_what_needs_it() {
    let mut library = library();
    let broken = Needs::new(["sg.server.script.gone.v1"], [""; 0]);
    library
        .add_module("sg.server.script.broken.v1".into(), broken)
        .unwrap();
    let mut space = SpaceDefinition {
        uses: ["sg.server.script.broken.v1".into()].into(),
        ..cantina()
    };
    let refused = resolve(&space, &library).unwrap_err();
    assert_eq!(
        refused.to_string(),
        "`sg.server.script.broken.v1` needs the Script Module `sg.server.script.gone.v1`, which is not defined"
    );

    space.uses.clear();
    space.scene = Needs::new([""; 0], ["sg.shared.assets.gone.v1"]);
    assert_eq!(
        resolve(&space, &library),
        Err(ResolveError::UnknownAssetPack {
            id: "sg.shared.assets.gone.v1".into(),
            needed_by: Needer::Scene,
        })
    );
}

#[test]
fn a_library_defines_each_script_module_and_pack_once() {
    let mut library = library();
    let needs = Needs::default;

    assert_eq!(
        library.add_module(TIMERS.into(), needs()),
        Err(LibraryError::NotAScriptModule(TIMERS.into()))
    );
    assert_eq!(
        library.add_module(CARDS.into(), needs()),
        Err(LibraryError::DuplicateModule(CARDS.into()))
    );
    assert_eq!(
        library.add_asset_pack(card_art()),
        Err(LibraryError::DuplicateAssetPack(CARD_ART.into()))
    );
    let pinned = AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1).with_catalog_hash("hash");
    library.add_asset_pack(pinned.clone()).unwrap();
    assert_eq!(
        library.add_asset_pack(pinned),
        Err(LibraryError::DuplicateAssetPack(
            ASSETS_CLASSIC_BASE_V1.into()
        ))
    );
}

/// The one that every client has is known from the start, but whoever adds one like it has added it.
#[test]
fn the_classic_base_pack_is_added_once_whatever_it_is_like() {
    let plain = || AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1);
    let pinned = || plain().with_catalog_hash("hash");
    for (first, second) in [
        (plain(), pinned()),
        (pinned(), plain()),
        (plain(), plain()),
        (pinned(), pinned()),
    ] {
        let mut library = ModuleLibrary::default();
        library.add_asset_pack(first.clone()).unwrap();
        let id = ASSETS_CLASSIC_BASE_V1.into();
        assert_eq!(library.asset_pack(&id), Some(&first));
        assert_eq!(
            library.add_asset_pack(second),
            Err(LibraryError::DuplicateAssetPack(id.clone()))
        );
        assert_eq!(library.asset_pack(&id), Some(&first));
    }
}

#[test]
fn a_space_that_would_take_too_much_to_resolve_is_refused() {
    let ids = |count: usize| {
        (0..count).map(|n| RequirementId::from(format!("sg.shared.capability.n{n}.v1")))
    };
    let script = |name: String, count: usize| SpaceScript {
        name,
        needs: Needs::new(ids(count), [""; 0]),
    };
    let scripts = |scripts: Vec<SpaceScript>| SpaceDefinition {
        scripts,
        ..Default::default()
    };
    let refusal = |space: &SpaceDefinition, library: &ModuleLibrary| {
        let ResolveError::TooLarge { limit } = resolve(space, library).unwrap_err() else {
            panic!("refused for another reason");
        };
        limit
    };
    let library = ModuleLibrary::default();

    // `sg.shared.capability.spatial.v1` takes one place.
    let most = scripts(vec![script("all".into(), MAX_RESOLVED_REQUIREMENTS - 1)]);
    let resolved = resolve(&most, &library).unwrap();
    assert_eq!(
        resolved.requirements.requires.len(),
        MAX_RESOLVED_REQUIREMENTS
    );
    let more = scripts(vec![script("all".into(), MAX_RESOLVED_REQUIREMENTS)]);
    assert_eq!(refusal(&more, &library), ResolveLimit::Requirements);
    assert_eq!(
        resolve(&more, &library).unwrap_err().to_string(),
        "the Shared Space is too large: it takes more than 1024 requirements and asset packs"
    );

    // Few requirements, and many scripts that each need all of them.
    let each = 512;
    let count = MAX_PROVENANCE_ENTRIES / each + 1;
    let crowd = (0..count).map(|n| script(format!("script {n}"), each));
    assert_eq!(
        refusal(&scripts(crowd.collect()), &library),
        ResolveLimit::Provenance
    );

    // The same reason over and over adds nothing, and still takes time.
    let count = MAX_TRAVERSAL_STEPS / each + 1;
    let echo = scripts(vec![script("echo".into(), each); count]);
    assert_eq!(refusal(&echo, &library), ResolveLimit::Steps);
    let idle = scripts(vec![SpaceScript::default(); MAX_TRAVERSAL_STEPS + 1]);
    assert_eq!(refusal(&idle, &library), ResolveLimit::Steps);

    // A chain of modules has no end that anybody would wait for.
    let mut library = ModuleLibrary::default();
    let link = |n: usize| RequirementId::from(format!("sg.server.script.n{n}.v1"));
    for n in 0..2 * MAX_RESOLVED_REQUIREMENTS {
        let needs = Needs::new([link(n + 1)], [""; 0]);
        library.add_module(link(n), needs).unwrap();
    }
    let chain = SpaceDefinition {
        uses: [link(0)].into(),
        ..Default::default()
    };
    assert_eq!(refusal(&chain, &library), ResolveLimit::Requirements);
}

#[test]
fn an_asset_pack_named_like_a_requirement_counts_as_well() {
    const NAME: &str = "sg.shared.capability.n0.v1";
    let mut library = ModuleLibrary::default();
    let pack = AssetPackRequirement::local(NAME);
    library.add_asset_pack(pack.clone()).unwrap();
    // With `sg.shared.capability.spatial.v1` and the pack, two more than `count`.
    let space = |count: usize| SpaceDefinition {
        scene: Needs::new([""; 0], [NAME]),
        uses: (0..count)
            .map(|n| format!("sg.shared.capability.n{n}.v1").into())
            .collect(),
        ..Default::default()
    };

    let resolved = resolve(&space(MAX_RESOLVED_REQUIREMENTS - 2), &library).unwrap();
    assert_eq!(resolved.requirements.asset_packs, [pack]);
    assert_eq!(resolved.needed_by.len(), MAX_RESOLVED_REQUIREMENTS);
    let because = |what: Required| resolved.needed_by[&what].clone();
    assert_eq!(
        because(Required::Requirement(NAME.into())),
        [Needer::Space].into()
    );
    assert_eq!(
        because(Required::AssetPack(NAME.into())),
        [Needer::Scene].into()
    );

    assert_eq!(
        resolve(&space(MAX_RESOLVED_REQUIREMENTS - 1), &library),
        Err(ResolveError::TooLarge {
            limit: ResolveLimit::Requirements
        })
    );
}

const MECHANICS: &str = "restoration.server.script.mechanics.v1";
const KIT: &str = "restoration.server.script.kit.v1";
const BRIDGE: &str = "community.ornj.server.script.bridge.v1";

/// A first-party module that is bound to its galaxy, a portable one, and a bridge that uses the
/// first for those who have it.
fn combat_library() -> ModuleLibrary {
    let mut library = ModuleLibrary::default();
    let hooks = Needs::new([SYS_DOUBLE_HOOKS_V1], [""; 0]);
    library.add_module(MECHANICS.into(), hooks).unwrap();
    let kit = Needs::new([SYS_GAMEPLAY_DISPLAY_V1], [""; 0]);
    library.add_portable_module(KIT.into(), kit).unwrap();
    let bridge = Needs {
        optional: [MECHANICS.into()].into(),
        ..Needs::new([KIT], [""; 0])
    };
    library.add_portable_module(BRIDGE.into(), bridge).unwrap();
    library
}

#[test]
fn a_portable_module_requires_what_it_uses_and_not_itself() {
    let space = SpaceDefinition {
        uses: [KIT.into()].into(),
        ..Default::default()
    };
    let resolved = resolve(&space, &combat_library()).unwrap();
    let requires = SpaceRequirements::new([SYS_GAMEPLAY_DISPLAY_V1], []);
    assert_eq!(resolved.requirements, requires);
    assert_eq!(resolved.modules, [KIT.into()].into());
}

#[test]
fn an_optional_module_is_required_of_nobody_and_says_what_it_takes() {
    let space = SpaceDefinition {
        uses: [BRIDGE.into()].into(),
        spectators: Some([SYS_EVENTS_V1.into()].into()),
        ..Default::default()
    };
    let resolved = resolve(&space, &combat_library()).unwrap();
    let requirements = resolved.requirements;
    let takes = [MECHANICS.into(), SYS_DOUBLE_HOOKS_V1.into()].into();
    let expected = SpaceRequirements {
        optional: [(MECHANICS.into(), takes)].into(),
        spectators: Some([SYS_SPATIAL_V1.into(), SYS_EVENTS_V1.into()].into()),
        ..SpaceRequirements::new([SYS_GAMEPLAY_DISPLAY_V1], [])
    };
    assert_eq!(requirements, expected);
    assert_eq!(
        resolved.modules,
        [BRIDGE.into(), KIT.into(), MECHANICS.into()].into()
    );
    let for_some = [(MECHANICS.into(), [MECHANICS.into()].into())].into();
    assert_eq!(resolved.optional_modules, for_some);

    // Something else that cannot do without the module makes it a requirement.
    let strict = SpaceDefinition {
        uses: [BRIDGE.into(), MECHANICS.into()].into(),
        ..space
    };
    let requirements = resolve(&strict, &combat_library()).unwrap().requirements;
    assert!(requirements.requires.contains(&MECHANICS.into()));
    assert!(requirements.optional.is_empty());
}

/// A creator can pick a module as optional that the space cannot do without.
#[test]
fn what_only_optional_modules_load_is_for_those_who_have_one_of_them() {
    const TARGETS: &str = "community.ornj.server.script.targets.v1";
    let mut library = combat_library();
    let targets = Needs::new([TIMERS], [""; 0]);
    library
        .add_portable_module(TARGETS.into(), targets)
        .unwrap();
    for id in [
        "community.ornj.server.script.duels.v1",
        "community.ornj.server.script.hunts.v1",
    ] {
        let needs = Needs::new([TARGETS, KIT], [""; 0]);
        library.add_portable_module(id.into(), needs).unwrap();
    }
    let [duels, hunts] = ["duels", "hunts"].map(|name| {
        let id = format!("community.ornj.server.script.{name}.v1");
        RequirementId::parse(&id).unwrap()
    });
    let space = SpaceDefinition {
        uses: [KIT.into()].into(),
        uses_optional: [duels.clone(), hunts.clone()].into(),
        ..Default::default()
    };

    let resolved = resolve(&space, &library).unwrap();

    let both = [duels.clone(), hunts.clone()].into();
    let expected = [
        (duels.clone(), [duels].into()),
        (hunts.clone(), [hunts].into()),
        (TARGETS.into(), both),
    ];
    assert_eq!(resolved.optional_modules, expected.into());
    assert!(resolved.modules.contains(&KIT.into()) && resolved.modules.len() == 4);
}

#[test]
fn a_portable_module_that_something_requires_is_not_optional() {
    let by_scene = SpaceDefinition {
        scene: Needs::new([KIT], [""; 0]),
        uses_optional: [KIT.into()].into(),
        ..Default::default()
    };
    let by_space = SpaceDefinition {
        uses: [KIT.into()].into(),
        uses_optional: [KIT.into()].into(),
        ..Default::default()
    };
    // The kit comes with the bridge.
    let by_module = SpaceDefinition {
        uses: [BRIDGE.into(), MECHANICS.into()].into(),
        uses_optional: [KIT.into()].into(),
        ..Default::default()
    };
    for space in [by_scene, by_space, by_module] {
        let resolved = resolve(&space, &combat_library()).unwrap();
        assert!(resolved.modules.contains(&KIT.into()));
        assert_eq!(resolved.requirements.optional, [].into());
    }

    let alone = SpaceDefinition {
        uses_optional: [KIT.into()].into(),
        ..Default::default()
    };
    let requirements = resolve(&alone, &combat_library()).unwrap().requirements;
    assert!(requirements.optional.contains_key(&KIT.into()));
}

#[test]
fn whoever_only_watches_a_flight_need_not_fly() {
    let watched_with = |ids: &[&str]| {
        let space = SpaceDefinition {
            scene: Needs::new([SYS_FLIGHT_V1, SYS_WORLD_V1], [""; 0]),
            spectators: Some(ids.iter().map(|id| (*id).into()).collect()),
            ..Default::default()
        };
        let resolved = resolve(&space, &ModuleLibrary::default()).unwrap();
        assert!(resolved
            .requirements
            .requires
            .contains(&SYS_FLIGHT_V1.into()));
        resolved.requirements.spectators.unwrap()
    };
    let watchers = [SYS_SPATIAL_V1, SYS_WORLD_V1].map(RequirementId::from);
    assert_eq!(watched_with(&[]), watchers.into());
    assert!(watched_with(&[SYS_FLIGHT_V1]).contains(&SYS_FLIGHT_V1.into()));
}

#[test]
fn what_spectators_need_is_followed_to_the_end_and_not_loaded() {
    let mut library = combat_library();
    library.add_asset_pack(card_art()).unwrap();
    let cards = Needs::new([KIT, MECHANICS], [CARD_ART]);
    library.add_module(CARDS.into(), cards).unwrap();
    let watched_with = |ids: &[&str]| SpaceDefinition {
        spectators: Some(ids.iter().map(|id| (*id).into()).collect()),
        ..cantina()
    };
    let resolved = resolve(&watched_with(&[CARDS]), &library).unwrap();
    // The portable module needs no support, and what it uses does.
    let expected = [
        CARDS,
        MECHANICS,
        SYS_DOUBLE_HOOKS_V1,
        SYS_GAMEPLAY_DISPLAY_V1,
        SYS_SPATIAL_V1,
    ];
    let expected = expected.map(RequirementId::from).into();
    assert_eq!(resolved.requirements.spectators, Some(expected));
    let without = resolve(&cantina(), &library).unwrap();
    assert_eq!(resolved.modules, without.modules);
    assert_eq!(resolved.needed_by, without.needed_by);
    let packs = &resolved.requirements.asset_packs;
    assert_eq!(*packs, without.requirements.asset_packs);

    let unknown = resolve(&watched_with(&["sg.server.script.gone.v1"]), &library);
    let expected = ResolveError::UnknownModule {
        id: "sg.server.script.gone.v1".into(),
        needed_by: Needer::Space,
    };
    assert_eq!(unknown, Err(expected));

    // `sg.shared.capability.spatial.v1` counts as well.
    let many = |count: usize| SpaceDefinition {
        spectators: Some(
            (0..count)
                .map(|n| format!("sg.shared.capability.n{n}.v1").into())
                .collect(),
        ),
        ..Default::default()
    };
    assert!(resolve(&many(MAX_RESOLVED_REQUIREMENTS - 1), &library).is_ok());
    assert_eq!(
        resolve(&many(MAX_RESOLVED_REQUIREMENTS), &library),
        Err(ResolveError::TooLarge {
            limit: ResolveLimit::Requirements
        })
    );
}
