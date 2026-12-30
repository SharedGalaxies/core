//! What Origin Runners change in a Shared Space, and what clients are not sent.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use sg_collision::classic_cantina_collision;
use sg_modules::{
    AssetPackRequirement, GalaxySupport, SignedManifestRef, SpaceRequirements,
    ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1, SYS_SUPPLEMENTAL_BUFFS_V1,
};
use sg_proto::{
    ActionShown, AssetPackClaim, CharacterShell, ClientSupport, DisplayFrame, EnterSpaceRequest,
    EnterSpaceResponse, Payload, Posture, PostureChange, SceneEntity, SceneFrame, ScenePerformance,
    StateShown, StreamManifestDescriptor, Transform, VisitReady, WearableSlot,
};
use sg_runner::{
    source, AgreedEffect, CatalogSnapshot, Effect, Gauge, Subject as Shadow, SymbolKind, SymbolRef,
    WindowStyle,
};
use sg_space::scene::catalogue::classic_files;
use sg_space::{
    AttributeChange, ClientProfile, Delivery, Now, PackContents, SpaceConfig, SpaceManager,
    StubTokenIssuer, Subject, SupplementalBuff, VisitTokenClaims, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};

const ARENA: &str = "arena";
const CAPABILITIES: [&str; 3] = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_GAMEPLAY_DISPLAY_V1];
const EMBER_WARD: u32 = 0x66C8_40F7;
const STEADY_HAND: u32 = 0x7A3B_19C4;
/// An effect that Core3's clients have, and one that only Restoration's have.
const NATIVE: &str = "clienteffect/steady_hand.cef";
const FOREIGN: &str = "clienteffect/quick_step.cef";

fn catalog(origin: &str) -> Arc<CatalogSnapshot> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../sg-runner/fixtures");
    let catalog = match origin {
        "restoration" => source::soe(origin, &root.join(origin)),
        _ => source::core3(origin, &root.join(origin)),
    };
    Arc::new(CatalogSnapshot::new(catalog.unwrap()).unwrap())
}

fn now() -> Now {
    Now {
        instant: Instant::now(),
        unix: 1_800_000_000,
    }
}

/// A space where the clients of `core3` are known to have what is in its Catalog and `pack_files`.
fn space(pack_files: &[&str]) -> SpaceManager {
    space_with(pack_files, [])
}

/// The same, which requires `packs`.
fn space_with(
    pack_files: &[&str],
    packs: impl IntoIterator<Item = AssetPackRequirement>,
) -> SpaceManager {
    let issuer = StubTokenIssuer::from_seed([7; 32]);
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
    let arena = SpaceConfig {
        space_id: ARENA.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: classic_cantina_collision().into(),
        max_visitors: 10,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new(CAPABILITIES, packs),
        moderators: Default::default(),
    };
    manager.host(arena).unwrap();
    let profile = ClientProfile {
        catalog: catalog("core3"),
        pack_files: pack_files.iter().map(ToString::to_string).collect(),
    };
    manager.pin_client("core3", profile);
    manager
}

fn enter(manager: &mut SpaceManager, galaxy: &str) -> (EnterSpaceResponse, Vec<Delivery>) {
    enter_with(manager, galaxy, &[], &[])
}

/// Lets someone in whose client also has `more` capabilities, as its galaxy has, and `packs` with their
/// fingerprints.
fn enter_with(
    manager: &mut SpaceManager,
    galaxy: &str,
    more: &[&str],
    packs: &[(&str, &str)],
) -> (EnterSpaceResponse, Vec<Delivery>) {
    let capabilities = CAPABILITIES.iter().chain(more).copied();
    let support = GalaxySupport::new(capabilities, [""; 0]);
    enter_from(manager, galaxy, &support, more, packs)
}

/// The same, from a galaxy with its own `support`.
fn enter_from(
    manager: &mut SpaceManager,
    galaxy: &str,
    support: &GalaxySupport,
    more: &[&str],
    packs: &[(&str, &str)],
) -> (EnterSpaceResponse, Vec<Delivery>) {
    let capabilities = CAPABILITIES.iter().chain(more).copied();
    let packs = packs.iter().map(|(pack, hash)| AssetPackClaim {
        pack_id: pack.to_string(),
        catalog_hash: hash.to_string(),
    });
    let character = format!("{galaxy} {:?}", manager.visit_ids(ARENA));
    let token = StubTokenIssuer::from_seed([7; 32]).issue(&VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.clone(),
        space_id: ARENA.into(),
        issued_at_unix: now().unix,
        expires_at_unix: now().unix + 60,
        ..Default::default()
    });
    let request = EnterSpaceRequest {
        space_id: ARENA.into(),
        visit_token: token,
        character_shell: Some(CharacterShell {
            canonical_character_id: character,
            origin_galaxy_id: galaxy.into(),
            display_name: galaxy.into(),
            scale: 1.0,
            ..Default::default()
        }),
        client_support: Some(ClientSupport {
            capabilities: capabilities.map(Into::into).collect(),
            asset_packs: packs.collect(),
        }),
        ..Default::default()
    };
    let mut sent = manager.enter_space(galaxy, support, 1, request, now());
    let Payload::EnterSpaceResp(answer) = sent.remove(0).payload else {
        panic!("the requester is answered first");
    };
    (answer, sent)
}

fn states(sent: &[Delivery]) -> Vec<(&str, StateShown)> {
    let states = sent.iter().filter_map(|delivery| match &delivery.payload {
        Payload::ModuleFrame(frame) => match DisplayFrame::decode(frame)?.unwrap() {
            DisplayFrame::StateShown(state) => Some((delivery.origin_galaxy_id.as_str(), state)),
            _ => None,
        },
        _ => None,
    });
    states.collect()
}

fn blocked(manager: &mut SpaceManager) -> Vec<String> {
    let blocked = manager.take_blocked().into_iter();
    blocked
        .map(|blocked| format!("{}: {}", blocked.origin_galaxy_id, blocked.what))
        .collect()
}

fn ember_ward(target: u64, seconds: f32) -> Effect {
    Effect::BuffApplied {
        target: Shadow::Visitor(target),
        buff: catalog("restoration")
            .symbol(SymbolKind::Buffs, "ember_ward")
            .unwrap(),
        seconds,
    }
}

fn window(target: u64) -> Effect {
    Effect::WindowOpened {
        target: Shadow::Visitor(target),
        window: "vote".into(),
        style: WindowStyle::Message,
        title: "Election".into(),
        prompt: String::new(),
        items: Vec::new(),
        max_length: 0,
        ok: "OK".into(),
        cancel: String::new(),
    }
}

#[test]
fn whoever_shows_a_buff_clients_only_get_their_own() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    // Nobody has said what the clients of this galaxy have.
    enter(&mut manager, "source");
    let mut show = |crc: u32, icon: &str, effect: &str| {
        let state = StateShown {
            name: "shield".into(),
            active: true,
            label: "Shield".into(),
            effect: effect.into(),
            buff_crc: crc,
            buff_icon: icon.into(),
            ..Default::default()
        };
        let sent = manager.show_state(ARENA, Subject::Visit(luke), state, now());
        let sent = sent.unwrap();
        let seen: Vec<_> = states(&sent)
            .into_iter()
            .map(|(galaxy, state)| {
                assert_eq!(state.label, "Shield");
                let (crc, icon) = (state.buff_crc, state.buff_icon);
                (galaxy.to_owned(), crc, icon, state.effect)
            })
            .collect();
        (seen, blocked(&mut manager))
    };
    let of = |galaxy: &str, crc: u32, effect: &str| {
        (galaxy.to_owned(), crc, String::new(), effect.to_owned())
    };

    let (seen, blocked) = show(STEADY_HAND, "", NATIVE);
    let expected = [of("core3", STEADY_HAND, NATIVE), of("source", 0, "")];
    assert_eq!(seen, expected);
    let expected = [
        "source: the buff 0x7A3B19C4".to_owned(),
        format!("source: the effect `{NATIVE}`"),
    ];
    assert_eq!(blocked, expected);

    let icon = "buffs.ember_ward";
    let (seen, blocked) = show(EMBER_WARD, icon, FOREIGN);
    assert_eq!(seen, [of("core3", 0, ""), of("source", 0, "")]);
    assert_eq!(
        blocked,
        [
            "core3: the buff 0x66C840F7".to_owned(),
            format!("core3: the icon `{icon}`"),
            format!("core3: the effect `{FOREIGN}`"),
            "source: the buff 0x66C840F7".to_owned(),
            format!("source: the icon `{icon}`"),
            format!("source: the effect `{FOREIGN}`"),
        ]
    );
}

#[test]
fn an_effect_without_a_file_on_the_client_is_not_sent_unless_a_pack_has_it() {
    for (pack_files, is_sent) in [(&[][..], false), (&[FOREIGN], true)] {
        let mut manager = space(pack_files);
        let luke = enter(&mut manager, "core3").0.visit_id;
        let performance = |speech: &str| ScenePerformance {
            visit_id: luke,
            effect: FOREIGN.into(),
            animation: speech.into(),
            ..Default::default()
        };
        let sent = manager.perform(ARENA, performance(""), None).unwrap();
        assert_eq!(!sent.is_empty(), is_sent);
        // What else there is to it still comes.
        let sent = manager.perform(ARENA, performance("wave1"), None).unwrap();
        let Payload::ModuleFrame(frame) = &sent[0].payload else {
            panic!("a performance, not {sent:?}");
        };
        let Some(Ok(SceneFrame::Performance(shown))) = SceneFrame::decode(frame) else {
            panic!("a performance, not {frame:?}");
        };
        assert_eq!(shown.animation, "wave1");
        assert_eq!(!shown.effect.is_empty(), is_sent);
        let action = ActionShown {
            effect: FOREIGN.into(),
            ..Default::default()
        };
        let actor = Subject::Visit(luke);
        let sent = manager.show_action(ARENA, actor, None, action, None);
        assert_eq!(!sent.unwrap().is_empty(), is_sent);
        assert_eq!(blocked(&mut manager).len(), if is_sent { 0 } else { 3 });
    }
}

#[test]
fn an_object_of_no_pack_loses_a_template_that_the_client_lacks() {
    let mut manager = space(&[]);
    let foreign = "object/tangible/restoration/shared_flag.iff";
    let spawned = manager.spawn_scene_entity(ARENA, SYS_SCENE_V1, 0, foreign, None, Vec::new());
    spawned.unwrap();
    let galaxies = ["core3", "source"];
    for galaxy in galaxies {
        let (answer, _) = enter(&mut manager, galaxy);
        assert_eq!(answer.entities[0].template_path, "");
    }
    let expected = galaxies.map(|galaxy| format!("{galaxy}: the template `{foreign}`"));
    assert_eq!(blocked(&mut manager), expected);
}

#[test]
fn a_transaction_applies_whole_and_once() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let commit = |manager: &mut SpaceManager, tx_id, effects: &[Effect]| {
        let effects = effects.iter().cloned().map(AgreedEffect::from);
        let effects: Vec<_> = effects.collect();
        manager.commit(ARENA, "restoration", tx_id, &effects, now())
    };
    // The last one is refused: the space shows no such number, or nobody is there.
    let mana = Effect::AttributeChanged {
        target: Shadow::Visitor(luke),
        attribute: "mana".into(),
        amount: 1.0,
    };
    for wrong in [mana, window(99), ember_ward(99, 1.0)] {
        let effects = [ember_ward(luke, 6.0), window(luke), wrong];
        assert!(commit(&mut manager, 1, &effects).is_err());
    }
    let (leia, sent) = enter(&mut manager, "core3");
    assert_eq!(states(&sent), []);

    // The number of a transaction that failed is still free.
    let effects = [ember_ward(luke, 6.0), window(luke)];
    let done = commit(&mut manager, 1, &effects).unwrap();
    assert!(!done.is_repeat);
    let opened: Vec<u32> = done
        .deliveries
        .iter()
        .filter_map(|delivery| match &delivery.payload {
            Payload::SuiOpen(open) => Some(open.sui_id),
            _ => None,
        })
        .collect();
    // The windows that were taken back have left no trace.
    assert_eq!(opened, [1]);
    let shown = states(&done.deliveries);
    assert_eq!(shown[0].1.recipient_visit_ids, [luke, leia.visit_id]);

    for tx_id in [1, 0] {
        let again = commit(&mut manager, tx_id, &effects).unwrap();
        assert!(again.is_repeat && again.deliveries.is_empty());
        // Whoever lost the answer to the last one gets to know what came of it.
        let expected = if tx_id == 1 { &effects[..] } else { &[] };
        assert_eq!(again.applied, expected);
    }
    // Another Runner counts for itself.
    let effects = [Effect::AttributeChanged {
        target: Shadow::Visitor(luke),
        attribute: "mana".into(),
        amount: f32::NAN,
    }];
    let effects = effects.map(AgreedEffect::from);
    let other = manager.commit(ARENA, "core3", 1, &effects, now());
    assert!(other.is_err());
}

#[test]
fn a_buff_that_is_removed_ends_as_it_was_shown() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let applied = ember_ward(luke, 0.0);
    let buff = applied.symbol().unwrap().clone();
    let mut agreed = AgreedEffect::from(applied);
    let native = Effect::BuffApplied {
        target: Shadow::Visitor(luke),
        buff: catalog("core3")
            .symbol(SymbolKind::Buffs, "MEDIC_STEADY_HAND")
            .unwrap(),
        seconds: 0.0,
    };
    agreed.views = Some([(luke, Some(native.into()))].into());
    let removed = AgreedEffect::from(Effect::BuffRemoved {
        target: Shadow::Visitor(luke),
        buff,
    });
    for (tx_id, effect, is_active) in [(1, agreed, true), (2, removed, false)] {
        let done = manager.commit(ARENA, "restoration", tx_id, &[effect], now());
        let done = done.unwrap();
        let shown = states(&done.deliveries);
        let (_, state) = &shown[0];
        assert!(state.name.starts_with("runner/buff/"), "{}", state.name);
        assert_eq!((state.buff_crc, state.active), (STEADY_HAND, is_active));
    }
    assert_eq!(blocked(&mut manager), [""; 0]);
}

/// An asset pack with the shield of `restoration` in it.
const EMBERS: &str = "restoration.shared.assets.embers.v1";

fn embers() -> PackContents {
    let shield = SupplementalBuff {
        name: "ember_ward".into(),
        icon: "buffs.ember_ward".into(),
    };
    PackContents {
        hashes: ["second".into()].into(),
        files: [FOREIGN.into()].into(),
        buffs: [(EMBER_WARD, shield)].into(),
        ..PackContents::default()
    }
}

/// The CRC and the icon that each visitor is shown, and who is shown an effect.
type Seen = (BTreeSet<(u64, u32, String)>, BTreeSet<u64>);

fn seen(sent: &[Delivery]) -> Seen {
    let states = states(sent).into_iter().flat_map(|(_, state)| {
        let ids = state.recipient_visit_ids.clone();
        ids.into_iter()
            .map(move |id| (id, state.buff_crc, state.buff_icon.clone()))
    });
    let effects = sent.iter().filter_map(|delivery| match &delivery.payload {
        Payload::ModuleFrame(frame) => match SceneFrame::decode(frame)?.unwrap() {
            SceneFrame::Performance(shown) if !shown.effect.is_empty() => {
                Some(shown.recipient_visit_ids)
            }
            _ => None,
        },
        _ => None,
    });
    (states.collect(), effects.flatten().collect())
}

/// What a galaxy ships says nothing about what one of its players has added.
#[test]
fn clients_of_one_galaxy_are_each_shown_what_they_have() {
    let mut manager = space(&[]);
    manager.register_pack(EMBERS, embers());
    let buffs = [SYS_SUPPLEMENTAL_BUFFS_V1];
    let mut enter = |more: &[&str], packs: &[(&str, &str)]| {
        let (answer, _) = enter_with(&mut manager, "core3", more, packs);
        answer.visit_id
    };
    let plain = enter(&[], &[]);
    let full = enter(&buffs, &[(EMBERS, "second")]);
    // It can have new buffs, but none came with a pack.
    let without_pack = enter(&buffs, &[]);
    // It has the files, and cannot take in a buff.
    let files_only = enter(&[], &[(EMBERS, "second")]);
    // Nobody has checked these versions of the pack.
    let outdated = enter(&buffs, &[(EMBERS, "first")]);
    let unknown = enter(&buffs, &[(EMBERS, "")]);

    let shield = ember_ward(plain, 6.0);
    let played = Effect::EffectPlayed {
        target: Shadow::Visitor(plain),
        effect: FOREIGN.into(),
    };
    for (visit_id, buff, effect) in [
        (plain, false, false),
        (full, true, true),
        (without_pack, false, false),
        (files_only, false, true),
        (outdated, false, false),
        (unknown, false, false),
    ] {
        assert_eq!(manager.can_show(visit_id, &shield), buff, "{visit_id}");
        assert_eq!(manager.can_show(visit_id, &played), effect, "{visit_id}");
    }
    assert_eq!(manager.client_class(plain), manager.client_class(outdated));
    assert_ne!(manager.client_class(plain), manager.client_class(full));

    let effects = [shield, played].map(AgreedEffect::from);
    let done = manager.commit(ARENA, "restoration", 1, &effects, now());
    let (shown, played_to) = seen(&done.unwrap().deliveries);
    let others = [plain, without_pack, files_only, outdated, unknown];
    let expected = others.map(|id| (id, 0, String::new()));
    let expected = expected
        .into_iter()
        .chain([(full, EMBER_WARD, "buffs.ember_ward".into())]);
    assert_eq!(shown, expected.collect());
    assert_eq!(played_to, [full, files_only].into());
    // It is said who misses what.
    let blocked = manager.take_blocked();
    let of = |what: &str| -> BTreeSet<u64> {
        let blocked = blocked.iter().filter(|blocked| blocked.what == what);
        blocked.flat_map(|b| b.visit_ids.clone()).collect()
    };
    assert_eq!(of("the buff 0x66C840F7"), others.into());
    let expected = [plain, without_pack, outdated, unknown];
    assert_eq!(of(&format!("the effect `{FOREIGN}`")), expected.into());

    // Someone who comes later with everything sees the same as whoever was there.
    let (late, sent) = enter_with(&mut manager, "source", &buffs, &[(EMBERS, "second")]);
    let (shown, _) = seen(&sent);
    let expected = (late.visit_id, EMBER_WARD, "buffs.ember_ward".to_owned());
    assert_eq!(shown, [expected].into());
}

/// What the visitor is shown of a buff on themselves, in the next transaction.
fn shown_ward(manager: &mut SpaceManager, tx_id: u64, visit_id: u64) -> Seen {
    let shield = AgreedEffect::from(ember_ward(visit_id, 6.0));
    let done = manager.commit(ARENA, "restoration", tx_id, &[shield], now());
    seen(&done.unwrap().deliveries)
}

fn acquired(pack: &str, hash: &str) -> VisitReady {
    VisitReady {
        acquired_packs: vec![AssetPackClaim {
            pack_id: pack.into(),
            catalog_hash: hash.into(),
        }],
    }
}

#[test]
fn an_offered_pack_counts_once_the_client_is_reported_to_have_it() {
    let streams = &[SYS_ASSETS_STREAM_V1, SYS_SUPPLEMENTAL_BUFFS_V1][..];
    for (more, ready, is_shown) in [
        (streams, acquired(EMBERS, "second"), true),
        // It went without, as after a download that failed.
        (streams, VisitReady::default(), false),
        // It says that it cannot stream, so that it was offered nothing.
        (
            &[SYS_SUPPLEMENTAL_BUFFS_V1],
            acquired(EMBERS, "second"),
            false,
        ),
        // Nobody has checked these.
        (streams, acquired(EMBERS, "third"), false),
        (streams, acquired(EMBERS, ""), false),
        // It has not been told of this one.
        (
            streams,
            acquired("restoration.shared.assets.other.v1", "second"),
            false,
        ),
    ] {
        let mut manager = space(&[]);
        manager.register_pack(EMBERS, embers());
        manager.register_pack("restoration.shared.assets.other.v1", embers());
        let pack = StreamManifestDescriptor {
            pack_id: EMBERS.into(),
            manifest_url: "https://files.example/embers/manifest.json".into(),
            signature: format!("ed25519:{}", "A".repeat(86)),
            catalog_hash: "second".into(),
            ..Default::default()
        };
        manager.publish_packs("restoration", &[pack]).unwrap();
        let (answer, _) = enter_with(&mut manager, "core3", more, &[]);
        assert_eq!(answer.optional_packs.len(), 1);
        let luke = answer.visit_id;
        // To be offered it is not to have it, whatever its fingerprint.
        let withheld = [(luke, 0, String::new())];
        assert_eq!(shown_ward(&mut manager, 1, luke).0, withheld.clone().into());
        assert!(!manager.can_show(luke, &ember_ward(luke, 6.0)));

        let context = format!("{more:?} {ready:?}");
        manager.visit_ready("core3", luke, ready, now()).unwrap();
        manager.take_blocked();
        let expected = match is_shown {
            true => [(luke, EMBER_WARD, "buffs.ember_ward".to_owned())],
            false => withheld,
        };
        let (shown, _) = shown_ward(&mut manager, 2, luke);
        assert_eq!(shown, expected.into(), "{context}");
        assert_eq!(manager.take_blocked().is_empty(), is_shown, "{context}");
    }
}

/// A client cannot do more than its galaxy, so that it is shown nothing that the galaxy cannot pass on.
#[test]
fn a_galaxy_without_buffs_of_packs_keeps_its_clients_from_them() {
    for is_supported in [true, false] {
        let mut manager = space(&[]);
        manager.register_pack(EMBERS, embers());
        let mut supports = CAPABILITIES.to_vec();
        supports.extend(is_supported.then_some(SYS_SUPPLEMENTAL_BUFFS_V1));
        let support = GalaxySupport::new(supports, [""; 0]);
        let more = [SYS_SUPPLEMENTAL_BUFFS_V1];
        let (answer, _) = enter_from(
            &mut manager,
            "core3",
            &support,
            &more,
            &[(EMBERS, "second")],
        );
        let luke = answer.visit_id;
        assert_eq!(manager.can_show(luke, &ember_ward(luke, 6.0)), is_supported);
        let expected = match is_supported {
            true => (luke, EMBER_WARD, "buffs.ember_ward".to_owned()),
            false => (luke, 0, String::new()),
        };
        assert_eq!(shown_ward(&mut manager, 1, luke).0, [expected].into());
        // It still has the files.
        let played = Effect::EffectPlayed {
            target: Shadow::Visitor(luke),
            effect: FOREIGN.into(),
        };
        assert!(manager.can_show(luke, &played));
    }
}

/// The list of templates is the same for a version with other effects and other buffs.
#[test]
fn a_fingerprint_of_templates_tells_of_templates_alone() {
    const FLAG: &str = "object/tangible/embers/shared_flag.iff";
    const UNLISTED: &str = "object/tangible/embers/shared_torch.iff";
    let contents = PackContents {
        template_hashes: ["templates".into()].into(),
        templates: [FLAG.into()].into(),
        ..embers()
    };
    for (hash, has_files, has_templates) in [
        ("second", true, true),
        ("templates", false, true),
        ("first", false, false),
        ("", false, false),
    ] {
        let mut manager = space(&[]);
        manager.register_pack(EMBERS, contents.clone());
        for template in [FLAG, UNLISTED] {
            let spawned =
                manager.spawn_scene_entity(ARENA, SYS_SCENE_V1, 0, template, None, Vec::new());
            spawned.unwrap();
        }
        let more = [SYS_SUPPLEMENTAL_BUFFS_V1];
        let (answer, _) = enter_with(&mut manager, "core3", &more, &[(EMBERS, hash)]);
        let luke = answer.visit_id;
        let shield = ember_ward(luke, 6.0);
        assert_eq!(manager.can_show(luke, &shield), has_files, "{hash}");
        let shown: Vec<_> = answer.entities.iter().map(|e| &*e.template_path).collect();
        let flag = if has_templates { FLAG } else { "" };
        assert_eq!(shown, [flag, ""], "{hash}");
        // Whoever runs the space can read what is missing.
        let missing = blocked(&mut manager);
        let torch = format!("core3: the template `{UNLISTED}`");
        assert_eq!(missing.last(), Some(&torch), "{hash}");
        assert_eq!(missing.len(), if has_templates { 1 } else { 2 }, "{hash}");
    }
}

/// Nobody gets in without a pack that the space requires, and still not everything is in there.
#[test]
fn an_object_of_a_required_pack_needs_a_template_that_somebody_has_seen_in_it() {
    const FLAG: &str = "object/tangible/embers/shared_flag.iff";
    let signature = format!("ed25519:{}", "A".repeat(86));
    let url = "https://files.example/embers/manifest.json";
    let manifest = SignedManifestRef::new(url, &signature).unwrap();
    let streams = [SYS_ASSETS_STREAM_V1];
    let claimed = [(EMBERS, "first")];
    for (listed, more, packs, is_shown) in [
        // It streams what the manifest with this signature lists.
        (Some(FLAG), &streams[..], &[][..], true),
        (Some("object/other.iff"), &streams, &[], false),
        (None, &streams, &[], false),
        // It has some version of it.
        (Some(FLAG), &[], &claimed, false),
    ] {
        let pack = AssetPackRequirement::streamable(EMBERS, manifest.clone());
        let mut manager = space_with(&[], [pack]);
        if let Some(listed) = listed {
            let contents = PackContents {
                hashes: [signature.clone(), "second".into()].into(),
                files: [listed.into()].into(),
                ..PackContents::default()
            };
            manager.register_pack(EMBERS, contents);
        }
        let flag = SceneEntity {
            module_id: "arena".into(),
            template_path: FLAG.into(),
            asset_pack_id: EMBERS.into(),
            transform: Some(Transform {
                cell_id: 1,
                ..Transform::default()
            }),
            ..SceneEntity::default()
        };
        manager.show_entity(ARENA, flag).unwrap();
        let mut supports = CAPABILITIES.to_vec();
        supports.extend(streams);
        let support = GalaxySupport::new(supports, [EMBERS]);
        let (answer, _) = enter_from(&mut manager, "core3", &support, more, packs);
        let shown = &answer.entities[0].template_path;
        assert_eq!(!shown.is_empty(), is_shown, "{listed:?} {packs:?}");
        let missing = blocked(&mut manager);
        if is_shown {
            assert_eq!(missing, [""; 0]);
            assert_eq!(answer.missing_from_client, None);
            continue;
        }
        let expected = format!("core3: the template `{FLAG}` of `{EMBERS}`");
        assert_eq!(missing, [expected]);
        // So can whoever enters.
        assert_eq!(answer.missing_from_client.unwrap().asset_packs, [EMBERS]);
        // Once it is known to have the version that somebody has checked, it is shown the object as well.
        let ready = acquired(EMBERS, "second");
        let sent = manager.visit_ready("core3", answer.visit_id, ready, now());
        assert_eq!(sent.unwrap().len(), usize::from(listed == Some(FLAG)));
    }
}

/// A pack that is mounted over another version leaves nothing of that.
#[test]
fn a_client_that_gets_another_version_of_a_pack_no_longer_has_the_old_one() {
    const FLAG: &str = "object/tangible/embers/shared_flag.iff";
    let signature = format!("ed25519:{}", "A".repeat(86));
    let url = "https://files.example/embers/manifest.json";
    let manifest = SignedManifestRef::new(url, &signature).unwrap();
    let more = [SYS_ASSETS_STREAM_V1, SYS_SUPPLEMENTAL_BUFFS_V1];
    let can_show = |manager: &SpaceManager, luke: u64| {
        let played = Effect::EffectPlayed {
            target: Shadow::Visitor(luke),
            effect: FOREIGN.into(),
        };
        [ember_ward(luke, 6.0), played].map(|effect| manager.can_show(luke, &effect))
    };
    let old = PackContents {
        files: [FOREIGN.into(), FLAG.into()].into(),
        ..embers()
    };

    let pack = AssetPackRequirement::streamable(EMBERS, manifest.clone());
    let mut manager = space_with(&[], [pack]);
    manager.register_pack(EMBERS, old.clone());
    let flag = SceneEntity {
        module_id: "arena".into(),
        template_path: FLAG.into(),
        asset_pack_id: EMBERS.into(),
        transform: Some(Transform {
            cell_id: 1,
            ..Transform::default()
        }),
        ..SceneEntity::default()
    };
    manager.show_entity(ARENA, flag).unwrap();
    let supports = CAPABILITIES.into_iter().chain(more);
    let support = GalaxySupport::new(supports, [EMBERS]);
    let packs = [(EMBERS, "second")];
    let (answer, _) = enter_from(&mut manager, "core3", &support, &more, &packs);
    let luke = answer.visit_id;
    assert_eq!(answer.entities[0].template_path, FLAG);
    assert_eq!(can_show(&manager, luke), [true, true]);

    let mut ready = acquired(EMBERS, "third");
    let sent = manager.visit_ready("core3", luke, ready.clone(), now());
    assert_eq!(can_show(&manager, luke), [false, false]);
    // The object goes as well.
    let shown = |sent: Vec<Delivery>| -> Vec<String> {
        let shown = sent.iter().filter_map(|delivery| match &delivery.payload {
            Payload::ModuleFrame(frame) => match SceneFrame::decode(frame)?.unwrap() {
                SceneFrame::Shown(shown) => Some(shown.entity?.template_path),
                _ => None,
            },
            _ => None,
        });
        shown.collect()
    };
    assert_eq!(shown(sent.unwrap()), [""]);
    // All fingerprints that are told at once are of one version.
    let claims = acquired(EMBERS, "second").acquired_packs;
    ready.acquired_packs.extend(claims);
    let sent = manager.visit_ready("core3", luke, ready, now());
    assert_eq!(shown(sent.unwrap()), [FLAG]);
    assert_eq!(can_show(&manager, luke), [true, true]);

    // The same if the space streams another version than the one that the client comes with.
    let pack = AssetPackRequirement::streamable(EMBERS, manifest).with_catalog_hash("third");
    let mut manager = space_with(&[], [pack]);
    manager.register_pack(EMBERS, old);
    let (answer, _) = enter_from(&mut manager, "core3", &support, &more, &packs);
    assert_eq!(answer.rejection, None);
    assert_eq!(can_show(&manager, answer.visit_id), [false, false]);
}

/// What one version of the classic base pack adds is not on every client.
#[test]
fn only_the_base_of_the_classic_pack_goes_without_its_version() {
    let base = classic_files().first().unwrap();
    const ADDED: &str = "clienteffect/added_later.cef";
    for (hashes, claimed, has_added) in [
        // Whoever runs the space says that all clients have it.
        (&[][..], "", true),
        (&["second"], "", false),
        (&["second"], "first", false),
        (&["second"], "second", true),
    ] {
        let mut manager = space(&[]);
        let contents = PackContents {
            hashes: hashes.iter().map(ToString::to_string).collect(),
            files: [ADDED.into()].into(),
            ..PackContents::default()
        };
        manager.register_pack(ASSETS_CLASSIC_BASE_V1, contents);
        let packs = [(ASSETS_CLASSIC_BASE_V1, claimed)];
        let luke = enter_with(&mut manager, "core3", &[], &packs).0.visit_id;
        for (effect, is_shown) in [(*base, true), (ADDED, has_added)] {
            let played = Effect::EffectPlayed {
                target: Shadow::Visitor(luke),
                effect: effect.into(),
            };
            let context = format!("{effect} {hashes:?} {claimed}");
            assert_eq!(manager.can_show(luke, &played), is_shown, "{context}");
        }
    }
}

#[test]
fn a_template_of_another_pack_does_not_do_for_the_one_that_an_object_names() {
    const FLAG: &str = "object/tangible/embers/shared_flag.iff";
    const OTHER: &str = "restoration.shared.assets.other.v1";
    for (listed_in, by_templates, is_shown) in [
        (EMBERS, false, true),
        (EMBERS, true, true),
        (OTHER, false, false),
        (OTHER, true, false),
    ] {
        let packs = [EMBERS, OTHER].map(AssetPackRequirement::local);
        // Nor does it do that the galaxy has a file by that name.
        let mut manager = space_with(&[FLAG], packs);
        let listed: BTreeSet<String> = [FLAG.into()].into();
        let hashes: BTreeSet<String> = ["second".into()].into();
        let contents = match by_templates {
            true => PackContents {
                template_hashes: hashes,
                templates: listed,
                ..PackContents::default()
            },
            false => PackContents {
                hashes,
                files: listed,
                ..PackContents::default()
            },
        };
        manager.register_pack(listed_in, contents);
        let flag = SceneEntity {
            module_id: "arena".into(),
            template_path: FLAG.into(),
            asset_pack_id: EMBERS.into(),
            transform: Some(Transform {
                cell_id: 1,
                ..Transform::default()
            }),
            ..SceneEntity::default()
        };
        manager.show_entity(ARENA, flag).unwrap();
        let support = GalaxySupport::new(CAPABILITIES, [EMBERS, OTHER]);
        let packs = [(EMBERS, "second"), (OTHER, "second")];
        let (answer, _) = enter_from(&mut manager, "core3", &support, &[], &packs);
        let shown = &answer.entities[0].template_path;
        assert_eq!(!shown.is_empty(), is_shown, "{listed_in} {by_templates}");
        let missing = answer
            .missing_from_client
            .map(|missing| missing.asset_packs);
        let expected = (!is_shown).then(|| vec![EMBERS.to_owned()]);
        assert_eq!(missing, expected);
    }
}

#[test]
fn a_buff_that_is_hidden_from_now_on_ends_for_those_who_saw_it() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let leia = enter(&mut manager, "core3").0.visit_id;
    let symbol = catalog("core3")
        .symbol(SymbolKind::Buffs, "MEDIC_STEADY_HAND")
        .unwrap();
    let native = Arc::new(Effect::BuffApplied {
        target: Shadow::Visitor(luke),
        buff: symbol,
        seconds: 0.0,
    });
    let mut tx_id = 0;
    let mut show = |manager: &mut SpaceManager, views: [Option<Arc<Effect>>; 2]| {
        tx_id += 1;
        let mut agreed = AgreedEffect::from(ember_ward(luke, 0.0));
        agreed.views = Some([luke, leia].into_iter().zip(views).collect());
        let done = manager.commit(ARENA, "restoration", tx_id, &[agreed], now());
        let states = states(&done.unwrap().deliveries)
            .into_iter()
            .map(|(_, state)| (state.recipient_visit_ids, state.active, state.buff_crc))
            .collect::<Vec<_>>();
        states
    };
    let both = [Some(native.clone()), Some(native.clone())];
    let one = [None, Some(native)];
    let sent = show(&mut manager, both.clone());
    assert_eq!(sent, [(vec![luke, leia], true, STEADY_HAND)]);
    let sent = show(&mut manager, one.clone());
    let expected = [
        (vec![luke], false, STEADY_HAND),
        (vec![leia], true, STEADY_HAND),
    ];
    assert_eq!(sent, expected);
    // Whoever saw nothing is not told that it is over once more.
    assert_eq!(show(&mut manager, one), expected[1..]);
    assert_eq!(
        show(&mut manager, [None, None]),
        [(vec![leia], false, STEADY_HAND)]
    );
    assert_eq!(show(&mut manager, [None, None]), []);
    // It is as new for whoever sees it again.
    assert_eq!(
        show(&mut manager, both),
        [(vec![luke, leia], true, STEADY_HAND)]
    );
}

#[test]
fn a_commit_does_what_was_prepared_or_nothing() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let set = |manager: &mut SpaceManager, current| {
        let health = AttributeChange {
            name: "health".into(),
            shown: Some((current, Some(100.0))),
            label: None,
        };
        let shown = manager.show_attributes(ARENA, Subject::Visit(luke), vec![health]);
        shown.unwrap();
    };
    set(&mut manager, 95.0);
    let heal = Effect::AttributeChanged {
        target: Shadow::Visitor(luke),
        attribute: "health".into(),
        amount: 30.0,
    };
    let effects = [ember_ward(luke, 0.0), heal, window(luke)].map(AgreedEffect::from);
    let prepared = manager.prepare(ARENA, "restoration", 1, &effects, now());
    let prepared = prepared.unwrap();
    set(&mut manager, 50.0);
    let before = manager.snapshot(luke);
    let commit = |manager: &mut SpaceManager, prepared: &[Effect]| {
        manager.commit_prepared(ARENA, "restoration", 1, &effects, prepared, now())
    };
    let refused = commit(&mut manager, &prepared).unwrap_err();
    assert!(refused.message.contains("has changed"), "{refused:?}");
    assert_eq!(manager.snapshot(luke), before);
    assert_eq!(manager.lasting(ARENA, now()), []);

    // The transaction is still to be had.
    let prepared = manager.prepare(ARENA, "restoration", 1, &effects, now());
    let prepared = prepared.unwrap();
    let done = commit(&mut manager, &prepared).unwrap();
    assert!(!done.is_repeat);
    assert_eq!(done.applied, prepared);
    assert!(commit(&mut manager, &prepared).unwrap().is_repeat);
}

/// Engines compare these with the names of their own postures, and refuse any other.
#[test]
fn a_snapshot_names_postures_as_engines_do() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    for (posture, expected) in [
        (Posture::Standing, "upright"),
        (Posture::Crouched, "crouched"),
        (Posture::Prone, "prone"),
        (Posture::Sitting, "sitting"),
        (Posture::LyingDown, "lyingDown"),
        (Posture::Standing, "upright"),
    ] {
        let change = PostureChange {
            posture: posture.into(),
            ..Default::default()
        };
        manager.posture_change("core3", luke, change).unwrap();
        let snapshot = manager.snapshot(luke).unwrap();
        assert_eq!(snapshot.posture.as_deref(), Some(expected));
    }
}

#[test]
fn a_commit_says_what_each_effect_really_did() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let health = AttributeChange {
        name: "health".into(),
        shown: Some((95.0, Some(100.0))),
        label: None,
    };
    let shown = manager.show_attributes(ARENA, Subject::Visit(luke), vec![health]);
    shown.unwrap();
    let changed = |amount| Effect::AttributeChanged {
        target: Shadow::Visitor(luke),
        attribute: "health".into(),
        amount,
    };
    let current = |manager: &SpaceManager| {
        let snapshot = manager.snapshot(luke).unwrap();
        snapshot.attributes["health"].current
    };
    let asked = [changed(30.0), changed(-20.0), changed(-1000.0)];
    let applied = [changed(5.0), changed(-20.0), changed(-80.0)];
    let agreed = asked.map(AgreedEffect::from);

    // To try it leaves no trace.
    let prepared = manager.prepare(ARENA, "restoration", 1, &agreed, now());
    assert_eq!(prepared.unwrap(), applied);
    assert_eq!(current(&manager), 95.0);
    let done = manager.commit(ARENA, "restoration", 1, &agreed, now());
    let done = done.unwrap();
    assert!(!done.is_repeat);
    assert_eq!(done.applied, applied);
    assert_eq!(current(&manager), 0.0);
}

#[test]
fn to_prepare_a_commit_shows_nobody_anything() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let effects = [ember_ward(luke, 0.0), window(luke)].map(AgreedEffect::from);
    let prepared = manager.prepare(ARENA, "restoration", 1, &effects, now());
    assert_eq!(prepared.unwrap().len(), 2);
    assert_eq!(manager.lasting(ARENA, now()), []);
    // Nor does it say that something was withheld.
    assert_eq!(manager.take_blocked(), []);
    let refused = [ember_ward(luke, 0.0), window(99)].map(AgreedEffect::from);
    assert!(manager
        .prepare(ARENA, "restoration", 1, &refused, now())
        .is_err());
    let done = manager.commit(ARENA, "restoration", 1, &effects, now());
    assert!(!done.unwrap().is_repeat);
    assert_eq!(manager.lasting(ARENA, now()).len(), 1);
}

#[test]
fn a_buff_can_be_called_whatever_its_galaxy_likes() {
    let long = "festival_lantern_keeper_blessing_".repeat(8);
    let mut names = vec![
        long.clone(),
        format!("{long}2"),
        "lantern_echo_1|lantern_glow_1".into(),
        "Lantern Keeper's Ward (2)".into(),
        "ÄÖ ☼\n\0".into(),
        String::new(),
    ];
    // All those of a real Catalog, if there is one.
    if let Some(path) = std::env::var_os("SG_CATALOG_DUMP") {
        let dump = CatalogSnapshot::from_dump(&std::fs::read(path).unwrap()).unwrap();
        names.extend(dump.buffs.keys().cloned());
        eprintln!("{} buffs", names.len());
    }
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let mut known = BTreeSet::new();
    let mut tx_id = 0;
    for name in names {
        let buff = SymbolRef {
            origin: "restoration".into(),
            kind: SymbolKind::Buffs,
            name: name.clone(),
            crc: 7,
        };
        let target = Shadow::Visitor(luke);
        let applied = Effect::BuffApplied {
            target,
            buff: buff.clone(),
            seconds: 0.0,
        };
        for (effect, is_active) in [
            (applied, true),
            (Effect::BuffRemoved { target, buff }, false),
        ] {
            tx_id += 1;
            let effects = [AgreedEffect::from(effect)];
            let done = manager.commit(ARENA, "restoration", tx_id, &effects, now());
            let done = done.unwrap_or_else(|error| panic!("{name:?}: {error:?}"));
            let shown = states(&done.deliveries);
            let [(_, state)] = &shown[..] else {
                panic!("one state for {name:?}, not {shown:?}");
            };
            assert_eq!(state.active, is_active);
            assert!(state.label.chars().count() <= 127 && !state.label.contains('\n'));
            let is_new = known.insert(state.name.clone());
            assert_eq!(is_new, is_active, "{name:?}");
        }
        assert_eq!(manager.lasting(ARENA, now()), []);
    }
}

#[test]
fn a_visitor_who_comes_later_waits_for_somebody_to_say_how_they_see_a_buff() {
    let mut manager = space(&[]);
    let luke = enter(&mut manager, "core3").0.visit_id;
    let applied = ember_ward(luke, 60.0);
    let mut agreed = AgreedEffect::from(applied.clone());
    agreed.views = Some([(luke, None)].into());
    let begun = now();
    let done = manager.commit(ARENA, "restoration", 1, &[agreed], begun);
    assert_eq!(states(&done.unwrap().deliveries), []);
    let (leia, sent) = enter(&mut manager, "core3");
    assert_eq!(states(&sent), []);
    let leia = leia.visit_id;

    let later = Now {
        instant: begun.instant + std::time::Duration::from_secs(20),
        ..begun
    };
    assert_eq!(manager.unpresented(luke, later), []);
    let left = ember_ward(luke, 40.0);
    let expected = [("restoration".to_owned(), left)];
    assert_eq!(manager.unpresented(leia, later), expected);
    assert_eq!(manager.lasting(ARENA, later), expected);
    let native = Effect::BuffApplied {
        target: Shadow::Visitor(luke),
        buff: catalog("core3")
            .symbol(SymbolKind::Buffs, "MEDIC_STEADY_HAND")
            .unwrap(),
        seconds: 40.0,
    };
    let sent = manager.present(leia, &applied, Some(&native), later);
    let sent = sent.unwrap();
    let shown = states(&sent);
    let (_, state) = &shown[0];
    assert_eq!(
        (
            &state.recipient_visit_ids[..],
            state.buff_crc,
            state.seconds
        ),
        (&[leia][..], STEADY_HAND, 40.0)
    );
    assert_eq!(manager.unpresented(leia, later), []);
    // It is over for everyone at the same time.
    let after = Now {
        instant: begun.instant + std::time::Duration::from_secs(61),
        ..begun
    };
    assert_eq!(manager.lasting(ARENA, after), []);
    assert!(manager.present(leia, &applied, None, after).is_err());
}

#[test]
fn a_snapshot_has_what_the_space_knows_of_a_character() {
    let mut manager = space(&[]);
    let character = "luke";
    let token = StubTokenIssuer::from_seed([7; 32]).issue(&VisitTokenClaims {
        origin_galaxy_id: "core3".into(),
        canonical_character_id: character.into(),
        space_id: ARENA.into(),
        issued_at_unix: now().unix,
        expires_at_unix: now().unix + 60,
        ..Default::default()
    });
    let request = EnterSpaceRequest {
        space_id: ARENA.into(),
        visit_token: token,
        character_shell: Some(CharacterShell {
            canonical_character_id: character.into(),
            origin_galaxy_id: "core3".into(),
            species_template: "object/creature/player/shared_test.iff".into(),
            wearables: vec![WearableSlot {
                asset_pack_id: EMBERS.into(),
                template_path: "object/tangible/wearables/shared_test_robe.iff".into(),
                customization_vars: [("/private/index_color_1".into(), 4)].into(),
            }],
            ..Default::default()
        }),
        client_support: Some(ClientSupport {
            capabilities: CAPABILITIES.map(Into::into).into(),
            asset_packs: Vec::new(),
        }),
        ..Default::default()
    };
    let support = GalaxySupport::new(CAPABILITIES, [""; 0]);
    let sent = manager.enter_space("core3", &support, 1, request, now());
    let Payload::EnterSpaceResp(answer) = &sent[0].payload else {
        panic!("the requester is answered first");
    };
    let luke = answer.visit_id;
    let health = AttributeChange {
        name: "health".into(),
        shown: Some((70.0, Some(100.0))),
        label: None,
    };
    let shown = manager.show_attributes(ARENA, Subject::Visit(luke), vec![health]);
    shown.unwrap();
    let snapshot = manager.snapshot(luke).unwrap();
    assert_eq!(
        snapshot.template.as_deref(),
        Some("object/creature/player/shared_test.iff")
    );
    let health = Gauge {
        current: 70.0,
        maximum: 100.0,
    };
    assert_eq!(snapshot.attributes, [("health".into(), health)].into());
    assert_eq!(snapshot.posture.as_deref(), Some("upright"));
    let [robe] = &snapshot.equipment[..] else {
        panic!("one thing is worn, not {:?}", snapshot.equipment);
    };
    assert_eq!(
        robe.template,
        "object/tangible/wearables/shared_test_robe.iff"
    );
    assert_eq!(robe.native["asset_pack_id"], EMBERS);
    assert_eq!(
        robe.native["customization_vars"]["/private/index_color_1"],
        4
    );
    assert_eq!(manager.snapshot(luke + 1), None);
}
