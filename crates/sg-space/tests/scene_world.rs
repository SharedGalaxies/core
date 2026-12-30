//! Visits to a scene with a world of its own.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use sg_modules::{
    GalaxySupport, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1, SYS_SPATIAL_V1,
    SYS_WORLD_V1,
};
use sg_proto::{
    AssetPackClaim, CharacterShell, ClientSupport, EnterSpaceRequest, EnterSpaceResponse,
    ErrorCode, ErrorResponse, MissingSupport, MoveIntent, Payload, SceneEntity, SceneFrame,
    SpatialChat, Transform, VisitReady, VisitRole,
};
use sg_space::scene::fixture::{self, PACK, SPEEDER, STALL};
use sg_space::scene::{build, BuiltScene, SceneDescription};
use sg_space::{
    Delivery, EntityChange, HostError, Now, PackContents, SpaceConfig, SpaceManager,
    StubTokenIssuer, VisitTokenClaims, VisitTokenVerifier,
};

const VILLAGE: &str = "village";
const UNIX_NOW: u64 = 1_800_000_000;
/// The version of the village's asset pack that clients have.
const CHECKED: &str = "sha256:village";
const EVERYTHING: [&str; 3] = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_WORLD_V1];

fn config(built: BuiltScene) -> SpaceConfig {
    SpaceConfig {
        space_id: VILLAGE.into(),
        scene_id: built.scene_id,
        scene: built.scene,
        max_visitors: 8,
        spatial_chat_range: 12.0,
        requirements: SpaceRequirements {
            requires: built.requires,
            asset_packs: built.asset_packs,
            ..Default::default()
        },
        moderators: BTreeSet::new(),
    }
}

fn village(change: impl FnOnce(&mut SceneDescription)) -> SpaceConfig {
    let mut description = fixture::village();
    change(&mut description);
    config(build(&description, &fixture::village_files()).unwrap())
}

struct Core {
    manager: SpaceManager,
    now: Now,
}

impl Core {
    fn hosting(config: SpaceConfig) -> Self {
        let issuer = StubTokenIssuer::from_seed([9; 32]);
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer.verifying_key()]));
        let contents = PackContents {
            hashes: [CHECKED.into()].into(),
            files: [STALL.into(), SPEEDER.into()].into(),
            ..PackContents::default()
        };
        manager.register_pack(PACK, contents);
        manager.host(config).unwrap();
        let instant = Instant::now();
        let now = Now {
            instant,
            unix: UNIX_NOW,
        };
        Self { manager, now }
    }

    fn request(
        &mut self,
        galaxy: &str,
        character: &str,
        capabilities: &[&str],
        packs: &[&str],
    ) -> EnterSpaceResponse {
        let packs: Vec<_> = packs.iter().map(|pack| (*pack, CHECKED)).collect();
        self.request_with(galaxy, character, capabilities, &packs)
    }

    /// The same with the fingerprint of each pack.
    fn request_with(
        &mut self,
        galaxy: &str,
        character: &str,
        capabilities: &[&str],
        packs: &[(&str, &str)],
    ) -> EnterSpaceResponse {
        self.request_that(galaxy, character, capabilities, packs, false)
    }

    fn request_that(
        &mut self,
        galaxy: &str,
        character: &str,
        capabilities: &[&str],
        packs: &[(&str, &str)],
        defer_ready: bool,
    ) -> EnterSpaceResponse {
        let token = StubTokenIssuer::from_seed([9; 32]).issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: character.into(),
            space_id: VILLAGE.into(),
            issued_at_unix: UNIX_NOW,
            expires_at_unix: UNIX_NOW + 300,
            ..Default::default()
        });
        let claims = packs.iter().map(|(pack, hash)| AssetPackClaim {
            pack_id: (*pack).into(),
            catalog_hash: (*hash).into(),
        });
        let request = EnterSpaceRequest {
            space_id: VILLAGE.into(),
            visit_token: token,
            character_shell: Some(CharacterShell {
                canonical_character_id: character.into(),
                origin_galaxy_id: galaxy.into(),
                display_name: character.into(),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(ClientSupport {
                capabilities: capabilities.iter().map(|id| (*id).into()).collect(),
                asset_packs: claims.collect(),
            }),
            defer_ready,
            ..Default::default()
        };
        let support = GalaxySupport::new(EVERYTHING, [ASSETS_CLASSIC_BASE_V1, PACK]);
        let mut answers = self
            .manager
            .enter_space(galaxy, &support, 1, request, self.now);
        match answers.remove(0).payload {
            Payload::EnterSpaceResp(answer) => answer,
            other => panic!("expected an answer, got {other:?}"),
        }
    }

    fn enter(&mut self, galaxy: &str, character: &str) -> EnterSpaceResponse {
        let answer = self.request(
            galaxy,
            character,
            &EVERYTHING,
            &[ASSETS_CLASSIC_BASE_V1, PACK],
        );
        assert_eq!(answer.rejection, None);
        answer
    }

    /// Where a visitor is after asking to go to a place a second later.
    fn go(&mut self, galaxy: &str, visit: u64, to: Transform) -> Transform {
        self.now.instant += Duration::from_secs(1);
        let intent = MoveIntent {
            target: Some(to),
            ..Default::default()
        };
        let answers = self.manager.move_visitor(galaxy, visit, intent, self.now);
        match &answers.unwrap()[0].payload {
            Payload::MoveAck(ack) => ack.transform.unwrap(),
            Payload::MoveCorrection(correction) => correction.transform.unwrap(),
            other => panic!("expected an answer, got {other:?}"),
        }
    }
}

fn at(cell_id: u32, x: f32, y: f32, z: f32) -> Transform {
    Transform {
        cell_id,
        x,
        y,
        z,
        yaw: 0.0,
    }
}

fn recipients(deliveries: &[Delivery]) -> Vec<u64> {
    let chats = deliveries
        .iter()
        .filter_map(|delivery| match &delivery.payload {
            Payload::SpatialChat(chat) => Some(&chat.recipient_visit_ids),
            _ => None,
        });
    chats.flatten().copied().collect()
}

#[test]
fn visitors_learn_about_the_world_its_buildings_and_its_objects() {
    let mut core = Core::hosting(village(|_| ()));
    let han = core.enter("resto", "han");
    assert_eq!(han.transform, Some(at(0, 0.0, 5.0, 0.0)));
    let scene = han.scene_descriptor.unwrap();
    let world = scene.world.unwrap();
    assert_eq!(world.terrain_path, "terrain/test_village.trn");
    let cells = scene.cells.iter().map(|c| (c.cell_id, c.name.as_str()));
    let expected = [
        (1, "room1"),
        (2, "room2"),
        (3, "room1"),
        (4, "room2"),
        (5, "room3"),
    ];
    assert_eq!(cells.collect::<Vec<_>>(), expected);
    let buildings = scene.buildings.iter().map(|b| b.building_id.as_str());
    assert_eq!(buildings.collect::<Vec<_>>(), ["hut", "hall"]);
    let entities = han.entities.iter().map(|e| (e.entity_id, e.name.as_str()));
    assert_eq!(entities.collect::<Vec<_>>(), [(1, "A stall"), (2, "")]);
}

#[test]
fn a_client_without_the_world_is_refused_with_everything_it_lacks() {
    let mut core = Core::hosting(village(|_| ()));
    let refused = core.request(
        "resto",
        "han",
        &[SYS_SPATIAL_V1, SYS_SCENE_V1],
        &[ASSETS_CLASSIC_BASE_V1],
    );
    let rejection = refused.rejection.unwrap();
    assert_eq!(rejection.code(), ErrorCode::AdmissionRejected);
    let missing = rejection.missing_from_client.unwrap();
    assert_eq!(missing.requirements, [SYS_WORLD_V1]);
    assert_eq!(missing.asset_packs, [PACK]);
    assert_eq!(rejection.missing_from_galaxy, None);
    assert_eq!(refused.scene_descriptor, None);
}

/// The scene is made of it, so that nobody gets in unaware that it is not there.
#[test]
fn a_client_without_a_template_of_the_scene_watches_or_is_refused_and_told_why() {
    for (has_spectators, version, is_listed) in [
        (true, CHECKED, true),
        (true, "sha256:older", true),
        (false, "sha256:older", true),
        (false, CHECKED, false),
    ] {
        let mut config = village(|_| ());
        if has_spectators {
            let watching = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_WORLD_V1];
            config.requirements.spectators = Some(watching.map(Into::into).into());
        }
        let mut core = Core::hosting(config);
        if !is_listed {
            // Nobody has seen the stall in there.
            let contents = PackContents {
                hashes: [CHECKED.into()].into(),
                files: [SPEEDER.into()].into(),
                ..PackContents::default()
            };
            core.manager.register_pack(PACK, contents);
        }
        let packs = [(ASSETS_CLASSIC_BASE_V1, ""), (PACK, version)];
        let answer = core.request_with("resto", "han", &EVERYTHING, &packs);
        let is_complete = version == CHECKED && is_listed;
        let named = |missing: Option<sg_proto::MissingSupport>| {
            missing.map_or(Vec::new(), |missing| missing.asset_packs)
        };
        match answer.rejection.clone() {
            Some(rejection) => {
                assert!(!is_complete && !has_spectators);
                assert_eq!(rejection.code(), ErrorCode::AdmissionRejected);
                assert_eq!(named(rejection.missing_from_client), [PACK]);
            }
            None => {
                assert!(is_complete || has_spectators);
                let is_spectator = answer.role() == sg_proto::VisitRole::Spectator;
                assert_eq!(is_spectator, !is_complete);
                let expected: &[&str] = if is_complete { &[] } else { &[PACK] };
                assert_eq!(named(answer.missing_from_client), expected);
            }
        }
    }
}

impl Core {
    /// Lets Han in with the checked version of the pack.
    fn enter_checked(&mut self, defer_ready: bool) -> u64 {
        let packs = [(ASSETS_CLASSIC_BASE_V1, ""), (PACK, CHECKED)];
        let answer = self.request_that("resto", "han", &EVERYTHING, &packs, defer_ready);
        assert_eq!(answer.rejection, None);
        assert_eq!(answer.role(), VisitRole::Participant);
        answer.visit_id
    }

    /// Han's client has loaded the scene, and got another version of the pack for it.
    fn ready_with(&mut self, visit: u64, version: &str) -> Result<Vec<Delivery>, ErrorResponse> {
        let ready = VisitReady {
            acquired_packs: vec![AssetPackClaim {
                pack_id: PACK.into(),
                catalog_hash: version.into(),
            }],
        };
        self.manager.visit_ready("resto", visit, ready, self.now)
    }
}

fn watched_village() -> SpaceConfig {
    let mut config = village(|_| ());
    let watching = [SYS_SPATIAL_V1, SYS_SCENE_V1, SYS_WORLD_V1];
    config.requirements.spectators = Some(watching.map(Into::into).into());
    config
}

fn notices(deliveries: &[Delivery]) -> Vec<(Vec<u64>, String)> {
    let notices = deliveries
        .iter()
        .filter_map(|delivery| match &delivery.payload {
            Payload::ModuleFrame(frame) => match SceneFrame::decode(frame)?.unwrap() {
                SceneFrame::Notice(notice) => Some((notice.recipient_visit_ids, notice.text)),
                _ => None,
            },
            _ => None,
        });
    notices.collect()
}

fn joined(deliveries: &[Delivery]) -> bool {
    let mut payloads = deliveries.iter().map(|delivery| &delivery.payload);
    payloads.any(|payload| matches!(payload, Payload::VisitorJoined(_)))
}

/// What a client gets on its way in takes the place of what it was let in with.
#[test]
fn a_client_that_gets_a_version_without_a_template_of_the_scene_watches_or_is_refused() {
    let mut core = Core::hosting(watched_village());
    core.enter("source", "leia");
    core.manager.observe(VILLAGE).unwrap();
    let han = core.enter_checked(true);
    let sent = core.ready_with(han, "sha256:older").unwrap();
    let [(to, text)] = notices(&sent).try_into().unwrap();
    assert_eq!(to, [han]);
    assert!(text.contains("spectator") && text.contains(PACK), "{text}");
    assert!(joined(&sent));
    // Scripts only ever hear of a spectator.
    let events = core.manager.take_events();
    let mut events = events.iter().map(|(_, event)| event);
    let entered = events.find(|event| event.visit_id == Some(han));
    assert_eq!(entered.unwrap().data["role"], "spectator");

    // Whoever has watched from the start has been told already.
    let packs = [(ASSETS_CLASSIC_BASE_V1, ""), (PACK, "sha256:older")];
    let luke = core.request_that("resto", "luke", &EVERYTHING, &packs, true);
    assert_eq!(luke.role(), VisitRole::Spectator);
    let sent = core.ready_with(luke.visit_id, "sha256:older").unwrap();
    assert_eq!(notices(&sent), []);
    assert!(joined(&sent));

    let mut core = Core::hosting(village(|_| ()));
    core.enter("source", "leia");
    let han = core.enter_checked(true);
    let refusal = core.ready_with(han, "sha256:older").unwrap_err();
    assert_eq!(refusal.code(), ErrorCode::AdmissionRejected);
    let missing = MissingSupport {
        asset_packs: vec![PACK.into()],
        ..Default::default()
    };
    assert_eq!(refusal.missing_from_client, Some(missing));
    // The visit is over.
    let gone = core.ready_with(han, CHECKED).unwrap_err();
    assert_eq!(gone.code(), ErrorCode::UnknownVisit);

    // The version that somebody has checked has everything.
    for config in [watched_village(), village(|_| ())] {
        let mut core = Core::hosting(config);
        core.enter("source", "leia");
        let han = core.enter_checked(true);
        let sent = core.ready_with(han, CHECKED).unwrap();
        assert_eq!(notices(&sent), []);
        assert!(joined(&sent));
    }
}

/// Scripts already count on them to take part.
#[test]
fn a_participant_whose_client_loses_a_template_of_the_scene_has_to_leave() {
    for config in [watched_village(), village(|_| ())] {
        let mut core = Core::hosting(config);
        let leia = core.enter("source", "leia").visit_id;
        let han = core.enter_checked(false);
        assert_eq!(core.ready_with(han, CHECKED).unwrap(), []);
        let sent = core.ready_with(han, "sha256:older").unwrap();
        let kicked = sent.iter().find_map(|delivery| match &delivery.payload {
            Payload::VisitorKicked(kicked) => Some((delivery.visit_id, kicked)),
            _ => None,
        });
        let (visit, kicked) = kicked.unwrap();
        assert_eq!(visit, han);
        assert!(kicked.reason.contains(PACK) && !kicked.banned_from_space);
        let mut others = sent.iter().map(|delivery| &delivery.payload);
        assert!(others.any(|payload| matches!(payload, Payload::VisitorLeft(_))));
        assert_eq!(core.manager.presence(han), None);
        assert!(core.manager.presence(leia).is_some());
    }
}

/// It has to have everything, and not only as much of each pack as before.
#[test]
fn a_participant_whose_client_lacks_even_more_of_the_same_pack_has_to_leave() {
    let mut core = Core::hosting(watched_village());
    let han = core.enter_checked(false);
    // By now, somebody has seen that this version comes without the stall.
    let contents = PackContents {
        hashes: [CHECKED.into()].into(),
        files: [SPEEDER.into()].into(),
        ..PackContents::default()
    };
    core.manager.register_pack(PACK, contents);
    // This one has no speeder either, so that the same pack is missing as before.
    let sent = core.ready_with(han, "sha256:older").unwrap();
    let is_kicked = |delivery: &Delivery| matches!(&delivery.payload, Payload::VisitorKicked(_));
    assert!(sent.iter().any(is_kicked), "{sent:?}");
    assert_eq!(core.manager.presence(han), None);
}

#[test]
fn distances_count_across_walls_and_buildings() {
    let mut core = Core::hosting(village(|_| ()));
    let han = core.enter("resto", "han").visit_id;
    let leia = core.enter("source", "leia").visit_id;
    // Han goes into the hut. In its own coordinates, he is where Leia is on the map.
    core.go("resto", han, at(0, 0.0, 5.0, 5.0));
    core.go("resto", han, at(0, 0.0, 5.3, 9.0));
    let inside = core.go("resto", han, at(1, 0.0, 0.3, 4.0));
    assert_eq!(inside, at(1, 0.0, 0.3, 4.0));
    let chat = SpatialChat {
        text: "Anyone here?".into(),
        ..Default::default()
    };
    let heard = core.manager.spatial_chat("resto", han, chat.clone());
    assert!(recipients(&heard.unwrap()).is_empty(), "14 m away");
    core.go("source", leia, at(0, 0.0, 5.0, 4.0));
    let heard = core.manager.spatial_chat("resto", han, chat);
    assert_eq!(recipients(&heard.unwrap()), [leia]);
    // Through the wall of the hut.
    let outside = core.go("resto", han, at(0, 5.0, 5.0, 12.0));
    assert_eq!(outside, inside);
}

#[test]
fn objects_of_the_scene_can_be_moved_changed_and_removed_by_anyone_with_a_say() {
    let mut core = Core::hosting(village(|_| ()));
    let han = core.enter("resto", "han").visit_id;
    let ids: Vec<_> = core.manager.scene_objects(VILLAGE);
    let ids = ids.into_iter().map(|(id, object)| (id, object.id.unwrap()));
    let ids: Vec<(u64, String)> = ids.collect();
    assert_eq!(ids, [(1, "stall".to_owned()), (2, "speeder".to_owned())]);

    let change = EntityChange {
        template_path: Some(SPEEDER.into()),
        name: Some("Sold".into()),
        use_label: Some(String::new()),
        ..Default::default()
    };
    let told = core.manager.change_entity(VILLAGE, "traders", 1, change);
    let [told] = &told.unwrap()[..] else {
        panic!("one adapter is there");
    };
    let Payload::ModuleFrame(frame) = &told.payload else {
        panic!("{told:?}");
    };
    let Some(Ok(SceneFrame::Shown(shown))) = SceneFrame::decode(frame) else {
        panic!("{frame:?}");
    };
    assert_eq!(shown.recipient_visit_ids, [han]);
    let entity = shown.entity.unwrap();
    assert_eq!((entity.entity_id, entity.name.as_str()), (1, "Sold"));
    let place = entity.transform;

    // Into the hut, and nowhere that does not exist.
    let into_hut = at(2, 1.0, 0.3, 8.0);
    let mut go = |to| {
        core.manager
            .move_entity(VILLAGE, "traders", 2, to, None, 0.0)
    };
    go(into_hut).unwrap();
    for nowhere in [
        at(6, 0.0, 0.0, 0.0),
        at(0, 101.0, 5.0, 0.0),
        at(0, f32::NAN, 0.0, 0.0),
    ] {
        let refused = go(nowhere).unwrap_err();
        assert!(refused.message.contains("place"), "{refused:?}");
    }
    // Whoever comes later sees it as it is now.
    let late = core.enter("source", "leia").entities;
    let late: Vec<_> = late
        .iter()
        .map(|e| (e.template_path.as_str(), e.transform))
        .collect();
    assert_eq!(late, [(SPEEDER, place), (SPEEDER, Some(into_hut))]);
    core.manager.hide_entity(VILLAGE, "traders", 1).unwrap();
    assert_eq!(core.enter("emu", "lando").entities.len(), 1);

    // What one owner adds stays out of the reach of others.
    let lamp = SceneEntity {
        module_id: "traders".into(),
        template_path: STALL.into(),
        asset_pack_id: PACK.into(),
        transform: Some(at(0, 1.0, 5.0, 1.0)),
        ..Default::default()
    };
    let (lamp, _) = core.manager.show_entity(VILLAGE, lamp).unwrap();
    let change = EntityChange::default();
    assert!(core
        .manager
        .change_entity(VILLAGE, "thieves", lamp, change)
        .is_err());
    assert!(core.manager.hide_entity(VILLAGE, "thieves", lamp).is_err());
}

#[test]
fn solid_objects_stop_visitors_where_they_are_now() {
    let mut core = Core::hosting(village(|_| ()));
    let han = core.enter("resto", "han").visit_id;
    // The stall is 3 m by 2 m, and stands at 12, -6.
    for x in [4.0, 8.0] {
        core.go("resto", han, at(0, x, 5.0, 0.0));
    }
    let west = core.go("resto", han, at(0, 9.0, 5.0, -6.0));
    let east = at(0, 15.0, 5.0, -6.0);
    assert_eq!(core.go("resto", han, east), west, "the stall is in the way");

    let put = |core: &mut Core, place| {
        let moved = core
            .manager
            .move_entity(VILLAGE, "traders", 1, place, None, 0.0);
        moved.unwrap();
    };
    // Turned by a quarter, it is 2 m wide.
    let turned = Transform {
        yaw: std::f32::consts::FRAC_PI_2,
        ..at(0, 12.0, 5.0, -12.0)
    };
    put(&mut core, turned);
    assert_eq!(core.go("resto", han, east), east);
    let south = core.go("resto", han, at(0, 15.0, 5.0, -12.0));
    let beyond = at(0, 9.0, 5.0, -12.0);
    assert_eq!(core.go("resto", han, beyond), south);
    let beside = at(0, 13.2, 5.0, -12.0);
    assert_eq!(core.go("resto", han, beside), beside);

    // It looks different, but is as large as before.
    let change = EntityChange {
        template_path: Some(SPEEDER.into()),
        ..Default::default()
    };
    let changed = core.manager.change_entity(VILLAGE, "traders", 1, change);
    changed.unwrap();
    assert_eq!(core.go("resto", han, beyond), beside);

    // In a house it is in nobody's way outdoors, until it is back.
    put(&mut core, at(1, 0.0, 0.3, 3.0));
    assert_eq!(core.go("resto", han, beyond), beyond);
    put(&mut core, at(0, 12.0, 5.0, -12.0));
    assert_eq!(core.go("resto", han, south), beyond);

    core.manager.hide_entity(VILLAGE, "traders", 1).unwrap();
    assert_eq!(core.go("resto", han, south), south);
}

#[test]
fn what_a_scene_starts_with_leaves_room_for_scripts() {
    let mut core = Core::hosting(village(|scene| {
        let mut stall = scene.objects[0].clone();
        stall.id = None;
        stall.solid = None;
        scene.objects = vec![stall; 300];
    }));
    let lamp = SceneEntity {
        module_id: "traders".into(),
        template_path: STALL.into(),
        asset_pack_id: PACK.into(),
        transform: Some(at(0, 1.0, 5.0, 1.0)),
        ..Default::default()
    };
    core.manager.show_entity(VILLAGE, lamp).unwrap();
    assert_eq!(core.enter("resto", "han").entities.len(), 301);
}

#[test]
fn a_space_has_to_require_what_its_scene_needs() {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([]));
    let undeclared = |missing: &str| {
        Err(HostError::UndeclaredNeed {
            space_id: VILLAGE.into(),
            missing: missing.into(),
        })
    };
    let mut config = village(|_| ());
    config.requirements.asset_packs.clear();
    assert_eq!(manager.host(config), undeclared(PACK));
    let mut config = village(|_| ());
    config.requirements.requires = [SYS_SPATIAL_V1.into()].into();
    assert_eq!(manager.host(config), undeclared(SYS_WORLD_V1));
}

#[test]
fn arrivals_avoid_a_solid_moved_over_the_spawn_point() {
    let mut config = village(|_| ());
    config.max_visitors = 50;
    let mut core = Core::hosting(config);
    // Move the 3 m by 2 m solid stall onto (0.5, 5, 0), covering both spawn (0, 0) and (1.5, 0).
    let stall_at = at(0, 0.5, 5.0, 0.0);
    core.manager
        .move_entity(VILLAGE, "traders", 1, stall_at, None, 0.0)
        .unwrap();
    let inside_stall = |pos: &Transform| pos.x > -1.0 && pos.x < 2.0 && pos.z > -1.0 && pos.z < 1.0;

    // Even the first visitor must not land inside the moved solid, nor subsequent or fallback arrivals.
    let mut seen = Vec::new();
    for index in 0..40 {
        let arrival = core.enter("resto", &format!("visitor-{index}"));
        let pos = arrival.transform.expect("arrival transform");
        assert!(
            !inside_stall(&pos),
            "visitor {index} landed inside the moved stall at {pos:?}"
        );
        // The visitor can take a small step away from where they landed (not stuck inside a solid).
        let probe = at(0, pos.x, pos.y, pos.z + 0.1 * pos.z.signum().max(1.0));
        assert_eq!(
            core.go("resto", arrival.visit_id, probe).z,
            probe.z,
            "visitor {index} could not step away from {pos:?}"
        );
        seen.push(pos);
    }
    assert!(seen.iter().all(|pos| pos.cell_id == 0));
}

#[test]
fn admission_is_refused_when_a_large_solid_covers_every_arrival_spot() {
    let config = village(|scene| {
        scene.objects[0].solid.as_mut().unwrap().size = Some([10.0, 10.0]);
    });
    let mut core = Core::hosting(config);
    // Moving the 10 m by 10 m solid onto (0, 5, 0) covers spawn and all 36 ring spots (radius 4.5 m).
    core.manager
        .move_entity(VILLAGE, "traders", 1, at(0, 0.0, 5.0, 0.0), None, 0.0)
        .unwrap();

    let reply = core.request("resto", "han", &EVERYTHING, &[ASSETS_CLASSIC_BASE_V1, PACK]);
    let rejection = reply
        .rejection
        .expect("admission must be rejected when every arrival spot is covered");
    assert_eq!(rejection.code, ErrorCode::SpaceFull as i32);
    assert!(rejection.message.contains("no clear place to arrive"));

    // Once the large solid moves away, admission succeeds again.
    core.manager
        .move_entity(VILLAGE, "traders", 1, at(0, 20.0, 5.0, 0.0), None, 0.0)
        .unwrap();
    let arrived = core.enter("resto", "han");
    assert_eq!(arrived.transform, Some(at(0, 0.0, 5.0, 0.0)));
}
