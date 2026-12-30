//! Visits and movement, driven through `SpaceManager` with a controlled clock.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sg_collision::{classic_cantina_collision, SceneCollision, SpawnPoint, Vec3, WallSegment};
use sg_modules::{
    AssetPackRequirement, GalaxySupport, SignedManifestRef, SpaceRequirements,
    ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    AssetPackClaim, CharacterShell, ClientSupport, EnterSpaceRequest, EnterSpaceResponse,
    ErrorCode, ErrorResponse, EventKind, LeaveReason, ModerationAction, ModerationCommand,
    ModuleFrame, ModuleStateSnapshot, MoveAck, MoveCorrection, MoveIntent, MoveRejection, Payload,
    Posture, PostureChange, SceneCellDescriptor, SceneEntity, SpaceNotification,
    StreamManifestDescriptor, SuiButton, SuiResponse, Transform, VisitReady, Visitor,
    VisitorJoined, VisitorLeft, VisitorTransform,
};
use sg_runner::{Catalog, CatalogSnapshot, CATALOG_SCHEMA_VERSION};
use sg_space::{
    CharacterRef, ClientProfile, Delivery, HostError, ModuleBudgets, ModuleContext,
    ModuleFrameOutcome, ModuleHandler, Now, SpaceConfig, SpaceManager, SpacePolicy,
    StubTokenIssuer, SuiPrompt, VisitTokenClaims, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
    MAX_OPTIONAL_PACKS, MAX_PUBLISHED_PACKS, MAX_TEMPLATE_PATH_BYTES,
};
use sha2::{Digest, Sha256};

const UNIX_NOW: u64 = 1_800_000_000;
const FOYER: u32 = 1;
const CANTINA: u32 = 2;
/// Metres covered per second at the cantina's fastest accepted pace.
const TOP_SPEED: f32 = 6.0 * sg_collision::DEFAULT_SPEED_TOLERANCE;

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([7; 32])
}

fn space(space_id: &str) -> SpaceConfig {
    SpaceConfig {
        space_id: space_id.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: classic_cantina_collision().into(),
        max_visitors: 10,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new([SYS_SPATIAL_V1], []),
        moderators: Default::default(),
    }
}

fn shell(galaxy: &str, character: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: format!("{character} of {galaxy}"),
        scale: 1.0,
        ..Default::default()
    }
}

fn request(galaxy: &str, character: &str, space_id: &str) -> EnterSpaceRequest {
    EnterSpaceRequest {
        space_id: space_id.into(),
        visit_token: issuer().issue(&VisitTokenClaims {
            origin_galaxy_id: galaxy.into(),
            canonical_character_id: character.into(),
            space_id: space_id.into(),
            issued_at_unix: UNIX_NOW,
            expires_at_unix: UNIX_NOW + 60,
            ..Default::default()
        }),
        character_shell: Some(shell(galaxy, character)),
        ..Default::default()
    }
}

/// The same from a client that can do this much, with only the asset packs that it streams.
fn request_with(
    galaxy: &str,
    character: &str,
    space_id: &str,
    capabilities: &[&str],
) -> EnterSpaceRequest {
    EnterSpaceRequest {
        client_support: Some(ClientSupport {
            capabilities: capabilities.iter().map(|id| (*id).into()).collect(),
            asset_packs: Vec::new(),
        }),
        ..request(galaxy, character, space_id)
    }
}

fn at(cell_id: u32, x: f32, z: f32) -> Transform {
    Transform {
        cell_id,
        x,
        y: 0.0,
        z,
        yaw: 0.0,
    }
}

fn spawn() -> Transform {
    at(FOYER, 0.0, -3.0)
}

fn to(galaxy: &str, visit_id: u64, payload: impl Into<Payload>) -> Delivery {
    Delivery {
        origin_galaxy_id: galaxy.into(),
        visit_id,
        payload: payload.into(),
    }
}

struct Core {
    manager: SpaceManager,
    now: Now,
}

impl Core {
    fn hosting(spaces: impl IntoIterator<Item = SpaceConfig>) -> Self {
        let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
        for space in spaces {
            manager.host(space).unwrap();
        }
        Self {
            manager,
            now: Now {
                instant: Instant::now(),
                unix: UNIX_NOW,
            },
        }
    }

    fn wait(&mut self, seconds: f32) {
        self.now.instant += Duration::from_secs_f32(seconds);
    }

    /// Requests entry, returning the answer and everything sent to others.
    fn request(
        &mut self,
        galaxy: &str,
        request: EnterSpaceRequest,
    ) -> (EnterSpaceResponse, Vec<Delivery>) {
        let supported = GalaxySupport::new([SYS_SPATIAL_V1], [""; 0]);
        let mut deliveries = self
            .manager
            .enter_space(galaxy, &supported, 41, request, self.now);
        let answer = deliveries.remove(0);
        assert_eq!(answer.origin_galaxy_id, galaxy);
        let Payload::EnterSpaceResp(response) = answer.payload else {
            panic!("the requester must be answered first, got {answer:?}");
        };
        assert_eq!(answer.visit_id, response.visit_id);
        assert_eq!(response.request_seq, 41);
        (response, deliveries)
    }

    /// Enters the space, which must succeed, and returns the visit id.
    fn enter(&mut self, galaxy: &str, character: &str, space_id: &str) -> u64 {
        let (response, _) = self.request(galaxy, request(galaxy, character, space_id));
        assert_eq!(response.rejection, None);
        response.visit_id
    }

    fn refusal(&mut self, galaxy: &str, request: EnterSpaceRequest) -> ErrorCode {
        let (response, others) = self.request(galaxy, request);
        assert_eq!(others, [], "nobody else hears about a refused entry");
        assert_eq!(response.visit_id, 0);
        assert_eq!(response.transform, None);
        assert_eq!(response.visitors, []);
        let rejection = response.rejection.expect("a rejection");
        assert_eq!(rejection.request_seq, 41);
        rejection.code()
    }

    fn step(&mut self, galaxy: &str, visit_id: u64, target: Transform) -> Vec<Delivery> {
        let intent = MoveIntent {
            client_seq: 5,
            target: Some(target),
            speed: 4.0,
        };
        self.manager
            .move_visitor(galaxy, visit_id, intent, self.now)
            .unwrap()
    }
}

fn acked(seq: u64, transform: Transform) -> MoveAck {
    MoveAck {
        seq,
        transform: Some(transform),
    }
}

fn moved(transform: Transform) -> VisitorTransform {
    VisitorTransform {
        transform: Some(transform),
        speed: 4.0,
        ack_seq: 5,
    }
}

fn corrected(transform: Transform, reason: MoveRejection) -> MoveCorrection {
    MoveCorrection {
        client_seq: 5,
        transform: Some(transform),
        reason: reason.into(),
        ack_seq: 5,
    }
}

fn left(space_id: &str, reason: LeaveReason) -> VisitorLeft {
    VisitorLeft {
        space_id: space_id.into(),
        reason: reason.into(),
    }
}

#[test]
fn entering_answers_with_who_is_present_and_announces_the_arrival() {
    let mut core = Core::hosting([space("cantina")]);

    let (first, others) = core.request("resto", request("resto", "han", "cantina"));
    assert_eq!(first.rejection, None);
    assert_ne!(first.visit_id, 0);
    assert_eq!(first.space_id, "cantina");
    assert_eq!(first.transform, Some(spawn()));
    assert_eq!(first.visitors, []);
    assert_eq!(others, []);

    let elsewhere = at(FOYER, 2.0, -3.0);
    core.step("resto", first.visit_id, elsewhere);
    let (second, others) = core.request("source", request("source", "greedo", "cantina"));

    let visitor = |visit_id, shell, transform| Visitor {
        visit_id,
        character_shell: Some(shell),
        transform: Some(transform),
        posture: Posture::Standing.into(),
        module_states: vec![],
    };
    assert_ne!(second.visit_id, first.visit_id);
    assert_eq!(
        second.visitors,
        [visitor(first.visit_id, shell("resto", "han"), elsewhere)]
    );
    let joined = VisitorJoined {
        space_id: "cantina".into(),
        visitor: Some(visitor(second.visit_id, shell("source", "greedo"), spawn())),
    };
    assert_eq!(others, [to("resto", second.visit_id, joined)]);
}

#[test]
fn an_adapter_hears_about_its_own_visitors_only_through_its_other_visits() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let target = at(FOYER, 1.0, -3.0);
    // Alone in the space, the acting adapter receives only the explicit MoveAck (no VisitorTransform).
    assert_eq!(
        core.step("resto", han, target),
        [to("resto", han, acked(5, target))]
    );

    let chewie = core.enter("resto", "chewie", "cantina");
    core.enter("source", "greedo", "cantina");
    core.enter("source", "bossk", "cantina");

    // MoveAck to the acting adapter, then VisitorTransform once per watching adapter.
    assert_eq!(
        core.step("resto", chewie, target),
        [
            to("resto", chewie, acked(5, target)),
            to("resto", chewie, moved(target)),
            to("source", chewie, moved(target))
        ]
    );
}

#[test]
fn entry_needs_a_token_for_this_character_and_a_hosted_space() {
    let mut core = Core::hosting([space("cantina"), space("starport")]);
    let valid = request("resto", "han", "cantina");

    let unknown = request("resto", "han", "nowhere");
    assert_eq!(core.refusal("resto", unknown), ErrorCode::UnknownSpace);

    let other_space = EnterSpaceRequest {
        space_id: "starport".into(),
        ..valid.clone()
    };
    let no_shell = EnterSpaceRequest {
        character_shell: None,
        ..valid.clone()
    };
    let other_character = EnterSpaceRequest {
        character_shell: Some(shell("resto", "luke")),
        ..valid.clone()
    };
    let false_origin = EnterSpaceRequest {
        character_shell: Some(shell("source", "han")),
        ..valid.clone()
    };
    for refused in [other_space, no_shell, other_character, false_origin] {
        assert_eq!(core.refusal("resto", refused), ErrorCode::InvalidVisitToken);
    }
    // Another Origin Galaxy cannot use the token.
    assert_eq!(
        core.refusal("source", valid.clone()),
        ErrorCode::InvalidVisitToken
    );

    core.now.unix += 60;
    assert_eq!(core.refusal("resto", valid), ErrorCode::InvalidVisitToken);
}

#[test]
fn a_full_space_admits_again_once_someone_leaves() {
    let mut core = Core::hosting([
        SpaceConfig {
            max_visitors: 1,
            ..space("booth")
        },
        space("cantina"),
    ]);
    let han = core.enter("resto", "han", "booth");

    let greedo = request("source", "greedo", "booth");
    assert_eq!(core.refusal("source", greedo), ErrorCode::SpaceFull);
    core.enter("source", "greedo", "cantina");

    core.manager.leave_space("resto", han).unwrap();
    core.enter("source", "greedo", "booth");
}

#[test]
fn shell_numbers_that_json_cannot_carry_are_replaced() {
    let mut core = Core::hosting([space("cantina")]);
    core.enter("resto", "han", "cantina");

    for scale in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
        let mut request = request("source", "greedo", "cantina");
        request.character_shell.as_mut().unwrap().scale = scale;
        let (_, others) = core.request("source", request);
        let Payload::VisitorJoined(joined) = &others[0].payload else {
            panic!("expected VisitorJoined, got {others:?}");
        };
        let shell = joined.visitor.as_ref().unwrap().character_shell.as_ref();
        assert_eq!(shell.unwrap().scale, 1.0, "{scale}");
    }
}

#[test]
fn a_walk_crosses_the_portal_and_follows_the_floor() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");

    let doorway = at(FOYER, 0.0, -0.5);
    assert_eq!(
        core.step("resto", han, doorway),
        [
            to("resto", han, acked(5, doorway)),
            to("source", han, moved(doorway))
        ]
    );

    // The adapter may still name the old cell, and its height may be slightly off.
    core.wait(0.5);
    let reported = Transform {
        y: 0.2,
        yaw: 1.5,
        ..at(FOYER, 0.0, 1.0)
    };
    let actual = Transform {
        cell_id: CANTINA,
        y: 0.0,
        ..reported
    };
    assert_eq!(
        core.step("resto", han, reported),
        [
            to("resto", han, acked(5, actual)),
            to("source", han, moved(actual))
        ]
    );
}

#[test]
fn an_invalid_move_is_corrected_and_nobody_else_hears_of_it() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");
    core.enter("resto", "chewie", "cantina");
    let start = at(FOYER, 2.0, -1.0);
    core.step("resto", han, start);
    core.wait(1.0);

    for (target, reason) in [
        (at(FOYER, 2.0, 1.0), MoveRejection::Blocked),
        (at(CANTINA, 2.0, -2.0), MoveRejection::Blocked),
        (at(99, 2.0, -2.0), MoveRejection::Blocked),
        (at(FOYER, f32::NAN, -2.0), MoveRejection::Blocked),
        (
            Transform {
                y: 5.0,
                ..at(FOYER, 2.0, -2.0)
            },
            MoveRejection::OffFloor,
        ),
        (at(FOYER, 2.0, 40.0), MoveRejection::TooFast),
    ] {
        assert_eq!(
            core.step("resto", han, target),
            [to("resto", han, corrected(start, reason))],
            "{target:?}"
        );
    }

    let onward = at(FOYER, 1.0, -1.0);
    assert_eq!(
        core.step("resto", han, onward),
        [
            to("resto", han, acked(5, onward)),
            to("resto", han, moved(onward)),
            to("source", han, moved(onward))
        ],
        "corrections leave the visitor able to move"
    );
}

/// Paces back and forth across the middle of the foyer, one intent every `interval` seconds, and
/// returns the metres accepted. `x` is where the visitor stands.
fn pace(
    core: &mut Core,
    visit_id: u64,
    x: &mut f32,
    step: f32,
    interval: f32,
    steps: usize,
) -> f32 {
    let mut walked = 0.0;
    for _ in 0..steps {
        core.wait(interval);
        let target = at(FOYER, -x.signum() * step / 2.0, -3.0);
        let outcome = core.step("resto", visit_id, target);
        if outcome
            == [
                to("resto", visit_id, acked(5, target)),
                to("source", visit_id, moved(target)),
            ]
        {
            walked += (target.x - *x).abs();
            *x = target.x;
        }
    }
    walked
}

#[test]
fn intents_may_arrive_in_bursts_but_not_outrun_the_speed_cap() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");
    let mut x = -0.5;
    core.step("resto", han, at(FOYER, x, -3.0));
    core.wait(10.0);

    // Several intents delivered at the same instant after a network stall.
    assert_eq!(pace(&mut core, han, &mut x, 1.0, 0.0, 5), 5.0);

    // Waiting does not bank more than a second of movement.
    core.wait(60.0);
    let burst = pace(&mut core, han, &mut x, 1.0, 0.0, 100);
    assert!(burst <= TOP_SPEED, "{burst} m in no time");

    // Full running speed is sustained.
    let run = pace(&mut core, han, &mut x, 1.0, 1.0 / 6.0, 60);
    assert_eq!(run, 60.0);

    // Flooding small steps does not exceed the cap.
    pace(&mut core, han, &mut x, 0.5, 0.0, 100);
    let flood = pace(&mut core, han, &mut x, 0.5, 0.01, 1000);
    assert!(flood <= TOP_SPEED * 10.0 + 0.5, "{flood} m in 10 s");
    assert!(flood >= TOP_SPEED * 9.0, "{flood} m in 10 s");
}

#[test]
fn turning_in_place_is_always_allowed() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");
    // Uses up everything the visitor may move at this instant.
    let mut x = 0.0;
    pace(&mut core, han, &mut x, 1.0, 0.0, 100);
    pace(&mut core, han, &mut x, 0.01, 0.0, 1000);
    let Payload::MoveCorrection(MoveCorrection {
        transform: Some(here),
        ..
    }) = core
        .step("resto", han, at(FOYER, 0.0, -5.0))
        .remove(0)
        .payload
    else {
        panic!("expected a correction");
    };

    let turned = Transform { yaw: 2.0, ..here };
    assert_eq!(
        core.step("resto", han, turned),
        [
            to("resto", han, acked(5, turned)),
            to("source", han, moved(turned))
        ]
    );
}

#[test]
fn the_reported_speed_is_kept_within_what_the_scene_allows() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");

    for (reported, relayed) in [
        (3.0, 3.0),
        (-1.0, 0.0),
        (f32::NAN, 0.0),
        (f32::INFINITY, TOP_SPEED),
        (900.0, TOP_SPEED),
    ] {
        let intent = MoveIntent {
            client_seq: 1,
            target: Some(spawn()),
            speed: reported,
        };
        let deliveries = core
            .manager
            .move_visitor("resto", han, intent, core.now)
            .unwrap();
        let expected = VisitorTransform {
            transform: Some(spawn()),
            speed: relayed,
            ack_seq: 1,
        };
        assert_eq!(
            deliveries,
            [
                to("resto", han, acked(1, spawn())),
                to("source", han, expected)
            ],
            "{reported}"
        );
    }
}

#[test]
fn leaving_tells_the_others_and_ends_the_visit() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");

    assert_eq!(
        core.manager.leave_space("resto", han),
        Ok(vec![to("source", han, left("cantina", LeaveReason::Left))])
    );

    let again = core.manager.leave_space("resto", han).unwrap_err();
    assert_eq!(again.code(), ErrorCode::UnknownVisit);
    let step = at(FOYER, 1.0, -3.0);
    assert_eq!(
        core.step("source", greedo, step),
        [to("source", greedo, acked(5, step))]
    );
    let (returning, _) = core.request("resto", request("resto", "han", "cantina"));
    assert_ne!(returning.visit_id, han, "visit ids are never reused");
    assert_eq!(returning.visitors.len(), 1);
}

#[test]
fn an_adapter_can_only_act_for_its_own_visits() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");
    let intent = MoveIntent {
        target: Some(at(FOYER, 1.0, -3.0)),
        ..Default::default()
    };

    for (galaxy, visit_id) in [("source", han), ("resto", 0), ("resto", 999)] {
        let moving = core
            .manager
            .move_visitor(galaxy, visit_id, intent, core.now);
        assert_eq!(moving.unwrap_err().code(), ErrorCode::UnknownVisit);
        let leaving = core.manager.leave_space(galaxy, visit_id);
        assert_eq!(leaving.unwrap_err().code(), ErrorCode::UnknownVisit);
    }
    let (response, _) = core.request("late", request("late", "lando", "cantina"));
    assert_eq!(response.visitors.len(), 2);
    assert_eq!(response.visitors[0].transform, Some(spawn()));
}

#[test]
fn a_move_without_a_target_is_an_error() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");

    let result = core
        .manager
        .move_visitor("resto", han, MoveIntent::default(), core.now);

    assert_eq!(result.unwrap_err().code(), ErrorCode::UnexpectedPayload);
}

#[test]
fn a_lost_adapter_takes_all_its_visits_with_it() {
    let mut core = Core::hosting([
        SpaceConfig {
            max_visitors: 3,
            ..space("cantina")
        },
        space("starport"),
        space("empty"),
    ]);
    let han = core.enter("resto", "han", "cantina");
    let chewie = core.enter("resto", "chewie", "cantina");
    let luke = core.enter("resto", "luke", "starport");
    core.enter("source", "greedo", "cantina");
    core.enter("source", "bossk", "starport");

    let gone = |space_id| left(space_id, LeaveReason::AdapterDisconnected);
    assert_eq!(
        core.manager.adapter_disconnected("resto"),
        [
            to("source", han, gone("cantina")),
            to("source", chewie, gone("cantina")),
            to("source", luke, gone("starport")),
        ]
    );

    assert_eq!(core.manager.adapter_disconnected("resto"), []);
    let error = core.manager.leave_space("resto", luke).unwrap_err();
    assert_eq!(error.code(), ErrorCode::UnknownVisit);
    // Both of the cantina's freed places can be taken again.
    let (response, _) = core.request("resto", request("resto", "han", "cantina"));
    assert_eq!(response.visitors.len(), 1);
    core.enter("resto", "chewie", "cantina");
}

#[test]
fn spaces_do_not_hear_each_other() {
    let mut core = Core::hosting([space("cantina"), space("starport")]);
    let han = core.enter("resto", "han", "cantina");

    let (arrival, others) = core.request("source", request("source", "greedo", "starport"));

    assert_eq!(arrival.visitors, []);
    assert_eq!(others, []);
    let step = at(FOYER, 1.0, -3.0);
    assert_eq!(
        core.step("resto", han, step),
        [to("resto", han, acked(5, step))]
    );
    assert_eq!(core.manager.leave_space("resto", han), Ok(vec![]));
}

#[test]
fn a_space_that_could_not_work_is_not_hosted() {
    let mut core = Core::hosting([space("cantina")]);
    let host_with = |core: &mut Core, change: fn(&mut SceneCollision)| {
        let mut config = space("broken");
        change(&mut config.scene.collision);
        core.manager.host(config)
    };

    assert_eq!(
        core.manager.host(space("cantina")),
        Err(HostError::DuplicateSpace("cantina".into()))
    );
    let no_spawn = Err(HostError::UnusableSpawn("broken".into()));
    assert_eq!(host_with(&mut core, |world| world.spawns.clear()), no_spawn);
    assert_eq!(
        host_with(&mut core, |world| world.spawns[0].cell_id = 99),
        no_spawn
    );
    assert_eq!(
        host_with(&mut core, |world| world.spawns[0].pos.x = 50.0),
        no_spawn
    );
    let block_every_move = |scene: &mut SceneCollision| {
        let SpawnPoint { cell_id, pos, .. } = scene.spawns[0];
        let cells = &mut scene.buildings[0].mesh.cells;
        let cell = cells.iter_mut().find(|cell| cell.cell_id == cell_id);
        cell.unwrap().wall_segments.push(WallSegment {
            start: Vec3::new(pos.x - 0.5, pos.y, pos.z),
            end: Vec3::new(pos.x + 0.5, pos.y, pos.z),
        });
    };
    assert_eq!(host_with(&mut core, block_every_move), no_spawn);
    for speed in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        let mut config = space("broken");
        config.scene.collision.metadata.max_run_speed = speed;
        assert_eq!(
            core.manager.host(config),
            Err(HostError::InvalidSpeed("broken".into()))
        );
    }
}

#[test]
fn per_visit_capability_and_catalog_hash_admission_works_through_space_manager() {
    let manifest = SignedManifestRef::new(
        "https://assets.example/extra.json",
        "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    )
    .unwrap();
    let mut config = space("cantina");
    config.requirements = SpaceRequirements::new(
        [SYS_SPATIAL_V1, "sg.shared.capability.entertain.v1"],
        [
            AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)
                .with_catalog_hash("sha256:classic-v1"),
            AssetPackRequirement::streamable("sg.shared.assets.extra.v1", manifest),
        ],
    );
    let mut core = Core::hosting([config]);
    let adapter_ceiling = GalaxySupport::new(
        [
            SYS_SPATIAL_V1,
            "sg.shared.capability.entertain.v1",
            SYS_ASSETS_STREAM_V1,
        ],
        [ASSETS_CLASSIC_BASE_V1],
    );

    // Patched visitor with matching catalog hash and streaming capability is admitted.
    let mut patched = request("resto", "han", "cantina");
    patched.client_support = Some(ClientSupport {
        capabilities: vec![
            SYS_SPATIAL_V1.into(),
            "sg.shared.capability.entertain.v1".into(),
            SYS_ASSETS_STREAM_V1.into(),
        ],
        asset_packs: vec![AssetPackClaim {
            pack_id: ASSETS_CLASSIC_BASE_V1.into(),
            catalog_hash: "sha256:classic-v1".into(),
        }],
    });
    let deliveries = core
        .manager
        .enter_space("resto", &adapter_ceiling, 1, patched, core.now);
    let Payload::EnterSpaceResp(resp) = &deliveries[0].payload else {
        panic!("expected EnterSpaceResp");
    };
    assert_eq!(resp.rejection, None);

    // Unpatched visitor missing catalog hash match and sg.shared.capability.entertain.v1 is
    // rejected.
    let mut unpatched = request("resto", "chewie", "cantina");
    unpatched.client_support = Some(ClientSupport {
        capabilities: vec![SYS_SPATIAL_V1.into()],
        asset_packs: vec![AssetPackClaim {
            pack_id: ASSETS_CLASSIC_BASE_V1.into(),
            catalog_hash: "sha256:wrong".into(),
        }],
    });
    let deliveries = core
        .manager
        .enter_space("resto", &adapter_ceiling, 2, unpatched, core.now);
    let Payload::EnterSpaceResp(resp) = &deliveries[0].payload else {
        panic!("expected EnterSpaceResp");
    };
    let rejection = resp.rejection.as_ref().expect("should reject");
    assert_eq!(rejection.code(), ErrorCode::AdmissionRejected);
    assert_eq!(rejection.missing_from_galaxy, None);
    let missing = rejection.missing_from_client.as_ref().unwrap();
    assert_eq!(missing.requirements, ["sg.shared.capability.entertain.v1"]);
    assert_eq!(
        missing.asset_packs,
        [ASSETS_CLASSIC_BASE_V1, "sg.shared.assets.extra.v1"]
    );
}

/// An adapter that says nothing about a client does not lend it what the galaxy can do.
#[test]
fn a_client_without_declared_support_is_not_taken_for_its_galaxy() {
    let manifest = SignedManifestRef::new(
        "https://assets.example/extra.json",
        "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    )
    .unwrap();
    let mut streamed = space("streamed");
    streamed.requirements = SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::streamable(
            "sg.shared.assets.extra.v1",
            manifest,
        )],
    );
    let mut dancing = space("dancing");
    dancing.requirements =
        SpaceRequirements::new([SYS_SPATIAL_V1, "sg.shared.capability.dance.v1"], []);
    let mut core = Core::hosting([streamed, dancing, space("plain")]);
    let galaxy = GalaxySupport::new(
        [
            SYS_SPATIAL_V1,
            SYS_ASSETS_STREAM_V1,
            "sg.shared.capability.dance.v1",
        ],
        [ASSETS_CLASSIC_BASE_V1],
    );
    let mut enter = |space_id: &str, client: Option<&[&str]>| {
        let request = match client {
            None => request("resto", "han", space_id),
            Some(capabilities) => request_with("resto", "han", space_id, capabilities),
        };
        let mut deliveries = core
            .manager
            .enter_space("resto", &galaxy, 1, request, core.now);
        let Payload::EnterSpaceResp(answer) = deliveries.remove(0).payload else {
            panic!("expected EnterSpaceResp");
        };
        answer
    };

    for (space_id, requirements, asset_packs) in [
        ("streamed", &[][..], &["sg.shared.assets.extra.v1"][..]),
        ("dancing", &["sg.shared.capability.dance.v1"][..], &[][..]),
    ] {
        let answer = enter(space_id, None);
        assert_eq!(answer.visit_id, 0);
        let rejection = answer.rejection.expect("a rejection");
        assert_eq!(rejection.code(), ErrorCode::AdmissionRejected);
        assert_eq!(rejection.missing_from_galaxy, None);
        let missing = rejection.missing_from_client.unwrap();
        assert_eq!(missing.requirements, requirements);
        assert_eq!(missing.asset_packs, asset_packs);
    }
    // Every client can walk about, and one that says what more it can do gets in.
    assert_eq!(enter("plain", None).rejection, None);
    let streams = [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1];
    assert_eq!(enter("streamed", Some(&streams)).rejection, None);
    let dances = [SYS_SPATIAL_V1, "sg.shared.capability.dance.v1"];
    assert_eq!(enter("dancing", Some(&dances)).rejection, None);
}

#[test]
fn two_phase_defer_ready_reserves_capacity_and_announces_only_on_visit_ready() {
    let mut core = Core::hosting([SpaceConfig {
        max_visitors: 2,
        ..space("cantina")
    }]);
    let han = core.enter("resto", "han", "cantina");

    // Greedo enters with defer_ready = true: gets EnterSpaceResp with Han, does NOT broadcast VisitorJoined yet.
    let mut deferred = request("source", "greedo", "cantina");
    deferred.defer_ready = true;
    let (greedo_resp, others) = core.request("source", deferred);
    assert_eq!(greedo_resp.rejection, None);
    assert_eq!(greedo_resp.visitors.len(), 1);
    assert_eq!(greedo_resp.visitors[0].visit_id, han);
    assert_eq!(
        others,
        [],
        "peers must not hear VisitorJoined before VisitReady"
    );

    // Capacity is reserved: a third visitor is refused with SpaceFull.
    assert_eq!(
        core.refusal("third", request("third", "lando", "cantina")),
        ErrorCode::SpaceFull
    );

    // Moving before VisitReady is rejected.
    let early_move = core.manager.move_visitor(
        "source",
        greedo_resp.visit_id,
        MoveIntent {
            client_seq: 1,
            target: Some(at(FOYER, 1.0, -3.0)),
            speed: 4.0,
        },
        core.now,
    );
    assert_eq!(early_move.unwrap_err().code(), ErrorCode::UnexpectedPayload);

    // Sending VisitReady broadcasts VisitorJoined to Han's adapter.
    let ready_deliveries = core
        .manager
        .visit_ready(
            "source",
            greedo_resp.visit_id,
            VisitReady::default(),
            core.now,
        )
        .unwrap();
    assert_eq!(ready_deliveries.len(), 1);
    assert_eq!(ready_deliveries[0].origin_galaxy_id, "resto");
    assert_eq!(ready_deliveries[0].visit_id, greedo_resp.visit_id);
    assert!(matches!(
        ready_deliveries[0].payload,
        Payload::VisitorJoined(_)
    ));

    // Duplicate VisitReady is an idempotent no-op.
    assert_eq!(
        core.manager.visit_ready(
            "source",
            greedo_resp.visit_id,
            VisitReady::default(),
            core.now
        ),
        Ok(vec![])
    );

    // Now Greedo can move normally.
    let target = at(FOYER, 1.0, -3.0);
    assert_eq!(
        core.step("source", greedo_resp.visit_id, target),
        [
            to("source", greedo_resp.visit_id, acked(5, target)),
            to("resto", greedo_resp.visit_id, moved(target)),
        ]
    );
}

#[test]
fn pre_ready_leave_or_disconnect_frees_reservation_without_phantom_visitor_left() {
    let mut core = Core::hosting([SpaceConfig {
        max_visitors: 2,
        ..space("cantina")
    }]);
    core.enter("resto", "han", "cantina");

    // Case 1: explicit leave before VisitReady.
    let mut deferred = request("source", "greedo", "cantina");
    deferred.defer_ready = true;
    let (greedo, others) = core.request("source", deferred);
    assert!(others.is_empty());
    assert_eq!(
        core.manager.leave_space("source", greedo.visit_id),
        Ok(vec![]),
        "no VisitorLeft for a visit that was never announced"
    );

    // Reservation was freed so another deferred visit can enter.
    let mut deferred2 = request("source", "bossk", "cantina");
    deferred2.defer_ready = true;
    let (bossk, _) = core.request("source", deferred2);
    assert_eq!(bossk.rejection, None);

    // Case 2: adapter disconnect before VisitReady frees reservation without phantom VisitorLeft.
    assert_eq!(core.manager.adapter_disconnected("source"), vec![]);
    let lando = core.enter("third", "lando", "cantina");
    assert_ne!(lando, 0);
}

#[test]
fn enter_space_response_populates_scene_descriptor_digest_cells_and_manifests() {
    let manifest = SignedManifestRef::new(
        "https://assets.example/cantina-props.json",
        "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
    )
    .unwrap();
    let mut config = space("cantina");
    config.requirements = SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::streamable(
            "sg.shared.assets.cantina_props.v1",
            manifest,
        )],
    );
    let interior = classic_cantina_collision();
    let expected_bytes = interior.to_bytes().unwrap();
    let expected_cells: Vec<SceneCellDescriptor> = interior
        .cells
        .iter()
        .map(|cell| SceneCellDescriptor {
            cell_id: cell.cell_id,
            name: cell.name.clone(),
        })
        .collect();
    let mut core = Core::hosting([config]);
    let adapter = GalaxySupport::new([SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1], [""; 0]);
    let deliveries = core.manager.enter_space(
        "resto",
        &adapter,
        10,
        request_with(
            "resto",
            "han",
            "cantina",
            &[SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1],
        ),
        core.now,
    );
    let Payload::EnterSpaceResp(resp) = &deliveries[0].payload else {
        panic!("expected EnterSpaceResp");
    };
    let desc = resp
        .scene_descriptor
        .as_ref()
        .expect("scene_descriptor populated");
    assert_eq!(desc.scene_id, "classic/tatooine_cantina_s01");
    let expected_sha256: String = Sha256::digest(&expected_bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(desc.collision_sha256, expected_sha256);
    assert_eq!(desc.cells, expected_cells);
    assert_eq!(
        desc.stream_manifests,
        [StreamManifestDescriptor {
            pack_id: "sg.shared.assets.cantina_props.v1".into(),
            manifest_url: "https://assets.example/cantina-props.json".into(),
            signature: "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
            origin_galaxy_id: String::new(),
            catalog_hash: String::new(),
        }]
    );
}

struct EntertainHandler {
    ended_visits: Vec<u64>,
}

impl ModuleHandler for EntertainHandler {
    fn module_id(&self) -> &str {
        "sg.shared.capability.entertain.v1"
    }

    fn on_frame(
        &mut self,
        ctx: &mut ModuleContext<'_>,
        visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<ModuleFrameOutcome, ErrorResponse> {
        ctx.set_visitor_state(visit_id, frame.payload.clone())?;
        let existing_id = ctx
            .entities()
            .find(|entity| entity.owner_visit_id == visit_id)
            .map(|entity| entity.entity_id);
        if let Some(entity_id) = existing_id {
            ctx.upsert_entity(SceneEntity {
                entity_id,
                module_id: ctx.module_id().to_owned(),
                owner_visit_id: visit_id,
                template_path: "object/tangible/instrument/shared_kloo_horn.iff".into(),
                transform: Some(at(FOYER, 1.0, -3.0)),
                state_payload: frame.payload.clone(),
                ..Default::default()
            })?;
        } else {
            ctx.spawn_entity(
                Some(visit_id),
                "object/tangible/instrument/shared_kloo_horn.iff",
                Some(at(FOYER, 1.0, -3.0)),
                frame.payload.clone(),
            )?;
        }
        let outbound = ctx.emit_frame(frame.message_type, frame.payload)?;
        Ok(ModuleFrameOutcome {
            broadcast_frames: vec![outbound],
            reply_frames: vec![],
        })
    }

    fn on_visit_ended(&mut self, _ctx: &mut ModuleContext<'_>, visit_id: u64) {
        self.ended_visits.push(visit_id);
    }
}

#[test]
fn module_handler_persists_visitor_module_states_and_scene_entities_for_late_joiners() {
    let mut config = space("cantina");
    config
        .requirements
        .requires
        .insert("sg.shared.capability.entertain.v1".into());
    let mut core = Core::hosting([config]);
    // The clients of every galaxy come with what is on the stage.
    let ships = Catalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        ..Catalog::default()
    };
    for galaxy in ["resto", "source", "third"] {
        let catalog = Catalog {
            origin_id: galaxy.into(),
            ..ships.clone()
        };
        let files = [
            "object/tangible/furniture/all/shared_frn_all_stage.iff",
            "object/tangible/instrument/shared_kloo_horn.iff",
        ];
        let profile = ClientProfile {
            catalog: Arc::new(CatalogSnapshot::new(catalog).unwrap()),
            pack_files: files.map(Into::into).into(),
        };
        core.manager.pin_client(galaxy, profile);
    }
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(EntertainHandler {
                ended_visits: Vec::new(),
            }),
        )
        .unwrap();

    // Space-owned static prop persists across visits.
    let stage_prop = core
        .manager
        .spawn_scene_entity(
            "cantina",
            "sg.shared.capability.entertain.v1",
            0,
            "object/tangible/furniture/all/shared_frn_all_stage.iff",
            Some(at(CANTINA, 0.0, 2.0)),
            b"stage-v1".to_vec(),
        )
        .unwrap();

    let adapter = GalaxySupport::new(
        [SYS_SPATIAL_V1, "sg.shared.capability.entertain.v1"],
        [""; 0],
    );
    let enter_with = |core: &mut Core, galaxy: &str, ch: &str| -> EnterSpaceResponse {
        let deliveries = core.manager.enter_space(
            galaxy,
            &adapter,
            7,
            request_with(
                galaxy,
                ch,
                "cantina",
                &[SYS_SPATIAL_V1, "sg.shared.capability.entertain.v1"],
            ),
            core.now,
        );
        let Payload::EnterSpaceResp(resp) = deliveries[0].payload.clone() else {
            panic!("expected EnterSpaceResp");
        };
        resp
    };

    let figrin = enter_with(&mut core, "resto", "figrin").visit_id;
    let performance = ModuleFrame {
        module_id: "sg.shared.capability.entertain.v1".into(),
        message_type: 1,
        payload: b"song:cantina_band".to_vec(),
    };
    core.manager
        .module_frame("resto", figrin, performance)
        .unwrap();

    // Late joiner receives Figrin's active module_states AND both the stage prop and Figrin's instrument entity.
    let late = enter_with(&mut core, "source", "greedo");
    assert_eq!(late.visitors.len(), 1);
    assert_eq!(
        late.visitors[0].module_states,
        [ModuleStateSnapshot {
            module_id: "sg.shared.capability.entertain.v1".into(),
            payload: b"song:cantina_band".to_vec(),
        }]
    );
    assert_eq!(late.entities.len(), 2);
    assert_eq!(late.entities[0], stage_prop);
    assert_eq!(
        late.entities[1],
        SceneEntity {
            entity_id: 2,
            module_id: "sg.shared.capability.entertain.v1".into(),
            owner_visit_id: figrin,
            template_path: "object/tangible/instrument/shared_kloo_horn.iff".into(),
            transform: Some(at(FOYER, 1.0, -3.0)),
            state_payload: b"song:cantina_band".to_vec(),
            ..Default::default()
        }
    );

    // When Figrin leaves, visitor-owned entities are cleaned up while space-owned props remain.
    core.manager.leave_space("resto", figrin).unwrap();
    let after = enter_with(&mut core, "third", "lando");
    assert_eq!(after.entities, [stage_prop]);
}

#[test]
fn preparing_visit_expires_silently_frees_capacity_and_rejects_late_visit_ready() {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    // Zero prepare timeout is rejected when hosting.
    assert_eq!(
        manager.host_with_policy(
            space("invalid"),
            SpacePolicy::default().with_prepare_timeout(Duration::ZERO),
        ),
        Err(HostError::InvalidPrepareTimeout("invalid".into()))
    );

    let cfg = SpaceConfig {
        max_visitors: 2,
        ..space("cantina")
    };
    manager
        .host_with_policy(
            cfg,
            SpacePolicy::default().with_prepare_timeout(Duration::from_secs(15)),
        )
        .unwrap();
    let mut core = Core {
        manager,
        now: Now {
            instant: Instant::now(),
            unix: UNIX_NOW,
        },
    };

    let _han = core.enter("resto", "han", "cantina");
    let mut deferred = request("source", "greedo", "cantina");
    deferred.defer_ready = true;
    let (greedo, others) = core.request("source", deferred);
    assert_eq!(greedo.rejection, None);
    assert!(others.is_empty());

    // While within the deadline, capacity is held.
    core.wait(14.0);
    assert_eq!(
        core.refusal("third", request("third", "lando", "cantina")),
        ErrorCode::SpaceFull
    );

    // Once the deadline elapses, proactive sweep removes Greedo silently (0 VisitorLeft).
    core.wait(1.0);
    assert_eq!(core.manager.sweep_expired_preparations(core.now.instant), 1);

    // Late VisitReady for the expired visit is rejected cleanly.
    let late = core
        .manager
        .visit_ready("source", greedo.visit_id, VisitReady::default(), core.now)
        .unwrap_err();
    assert_eq!(late.code(), ErrorCode::UnknownVisit);

    // Freed capacity immediately admits Lando, and another expired preparing visit is also swept
    // lazily on enter_space without needing an explicit proactive sweep call.
    let mut deferred2 = request("source", "bossk", "cantina");
    deferred2.defer_ready = true;
    let (bossk, _) = core.request("source", deferred2);
    assert_eq!(bossk.rejection, None);

    core.wait(16.0);
    let (lando, lando_others) = core.request("third", request("third", "lando", "cantina"));
    assert_eq!(lando.rejection, None);
    // Only Han hears VisitorJoined for Lando; zero VisitorLeft for expired Bossk.
    assert!(lando_others
        .iter()
        .all(|d| matches!(d.payload, Payload::VisitorJoined(_))));
    assert!(!lando_others
        .iter()
        .any(|d| matches!(d.payload, Payload::VisitorLeft(_))));
}

#[test]
fn sui_response_is_rejected_while_visit_is_preparing() {
    let mut core = Core::hosting([space("cantina")]);
    let mut deferred = request("resto", "han", "cantina");
    deferred.defer_ready = true;
    let (han, _) = core.request("resto", deferred);
    assert_eq!(han.rejection, None);

    // Even if a host opened a SUI while preparing, SuiResponse is rejected until VisitReady.
    let (sui_id, _) = core
        .manager
        .open_sui(
            "resto",
            han.visit_id,
            SuiPrompt::MessageBox {
                title: "Welcome".into(),
                prompt: "Loading...".into(),
                ok_label: "OK".into(),
                cancel_label: String::new(),
            },
        )
        .unwrap();
    let response = SuiResponse {
        sui_id,
        button: SuiButton::Ok.into(),
        selected_index: None,
        input_text: String::new(),
    };
    let err = core
        .manager
        .sui_response("resto", han.visit_id, response.clone())
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);

    // After VisitReady, the SUI response succeeds normally.
    core.manager
        .visit_ready("resto", han.visit_id, VisitReady::default(), core.now)
        .unwrap();
    let outcome = core
        .manager
        .sui_response("resto", han.visit_id, response)
        .unwrap();
    assert!(outcome.custom_event.is_some());
}

#[test]
fn visit_ready_refreshes_peer_postures_changed_during_preparation() {
    let mut core = Core::hosting([space("cantina")]);
    let bob = core.enter("resto", "bob", "cantina");

    // Alice enters with defer_ready = true while Bob is Standing.
    let mut deferred = request("source", "alice", "cantina");
    deferred.defer_ready = true;
    let (alice_resp, _) = core.request("source", deferred);
    assert_eq!(alice_resp.visitors.len(), 1);
    assert_eq!(alice_resp.visitors[0].posture(), Posture::Standing);

    // While Alice is still Preparing, Bob sits down.
    let during_prep = core
        .manager
        .posture_change(
            "resto",
            bob,
            PostureChange {
                posture: Posture::Sitting.into(),
                recipient_visit_ids: vec![],
            },
        )
        .unwrap();
    assert!(
        during_prep.is_empty(),
        "preparing visitor must not receive live posture updates before VisitReady"
    );

    // When Alice sends VisitReady, Bob receives VisitorJoined AND Alice receives Bob's updated
    // Sitting posture.
    let ready_deliveries = core
        .manager
        .visit_ready(
            "source",
            alice_resp.visit_id,
            VisitReady::default(),
            core.now,
        )
        .unwrap();
    assert_eq!(ready_deliveries.len(), 2, "{ready_deliveries:?}");
    assert_eq!(ready_deliveries[0].origin_galaxy_id, "resto");
    assert!(matches!(
        ready_deliveries[0].payload,
        Payload::VisitorJoined(_)
    ));
    assert_eq!(
        ready_deliveries[1],
        to(
            "source",
            bob,
            PostureChange {
                posture: Posture::Sitting.into(),
                recipient_visit_ids: vec![alice_resp.visit_id],
            }
        )
    );
}

#[test]
fn move_ack_and_correction_preserve_full_64_bit_sequences_above_u32_max() {
    let mut core = Core::hosting([space("cantina")]);
    let han = core.enter("resto", "han", "cantina");
    core.enter("source", "greedo", "cantina");

    let high_seq = (u32::MAX as u64) + 42;
    let target = at(FOYER, 1.0, -3.0);
    let accepted = core
        .manager
        .move_visitor(
            "resto",
            han,
            MoveIntent {
                client_seq: high_seq,
                target: Some(target),
                speed: 4.0,
            },
            core.now,
        )
        .unwrap();
    assert_eq!(
        accepted,
        [
            to("resto", han, acked(high_seq, target)),
            to(
                "source",
                han,
                VisitorTransform {
                    transform: Some(target),
                    speed: 4.0,
                    ack_seq: high_seq,
                }
            )
        ]
    );

    let rejected_seq = (u32::MAX as u64) + 99;
    let rejected = core
        .manager
        .move_visitor(
            "resto",
            han,
            MoveIntent {
                client_seq: rejected_seq,
                target: Some(at(99, 1.0, -3.0)),
                speed: 4.0,
            },
            core.now,
        )
        .unwrap();
    assert_eq!(
        rejected,
        [to(
            "resto",
            han,
            MoveCorrection {
                client_seq: rejected_seq,
                transform: Some(target),
                reason: MoveRejection::Blocked.into(),
                ack_seq: rejected_seq,
            }
        )]
    );
}

struct MisbehavingHandler {
    module_id: String,
    mode: MisbehaviorMode,
}

enum MisbehaviorMode {
    EmitForeignFrame(String),
    RemoveEntity(u64),
    SpawnForOwner(Option<u64>),
    WriteState(Vec<u8>),
    SpawnWithState(Vec<u8>),
    SpawnWithTemplate(String, Vec<u8>),
    Upsert(SceneEntity),
}

impl ModuleHandler for MisbehavingHandler {
    fn module_id(&self) -> &str {
        &self.module_id
    }

    fn on_frame(
        &mut self,
        ctx: &mut ModuleContext<'_>,
        visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<ModuleFrameOutcome, ErrorResponse> {
        match &self.mode {
            MisbehaviorMode::EmitForeignFrame(foreign) => Ok(ModuleFrameOutcome {
                broadcast_frames: vec![ModuleFrame {
                    module_id: foreign.clone(),
                    message_type: frame.message_type,
                    payload: frame.payload,
                }],
                reply_frames: vec![],
            }),
            MisbehaviorMode::RemoveEntity(id) => {
                ctx.remove_entity(*id)?;
                Ok(ModuleFrameOutcome::default())
            }
            MisbehaviorMode::SpawnForOwner(owner) => {
                ctx.spawn_entity(*owner, "p.iff", None, vec![1])?;
                Ok(ModuleFrameOutcome::default())
            }
            MisbehaviorMode::WriteState(bytes) => {
                ctx.set_visitor_state(visit_id, bytes.clone())?;
                Ok(ModuleFrameOutcome::default())
            }
            MisbehaviorMode::SpawnWithState(bytes) => {
                ctx.spawn_entity(None, "p.iff", None, bytes.clone())?;
                Ok(ModuleFrameOutcome::default())
            }
            MisbehaviorMode::SpawnWithTemplate(path, bytes) => {
                ctx.spawn_entity(None, path.clone(), None, bytes.clone())?;
                Ok(ModuleFrameOutcome::default())
            }
            MisbehaviorMode::Upsert(entity) => {
                ctx.upsert_entity(entity.clone())?;
                Ok(ModuleFrameOutcome::default())
            }
        }
    }
}

#[test]
fn module_boundary_isolation_owner_validation_and_aggregate_budgets_are_enforced() {
    let mut cfg = space("cantina");
    cfg.requirements
        .requires
        .insert("sg.shared.capability.mod_a.v1".into());
    cfg.requirements
        .requires
        .insert("sg.shared.capability.mod_b.v1".into());
    cfg.requirements
        .requires
        .insert("sg.shared.capability.mod_c.v1".into());

    let budgets = ModuleBudgets {
        max_entities_per_space: 3,
        max_entities_per_module: 2,
        max_state_bytes: 16,
        max_visitor_module_state_bytes: 24,
        max_visitor_module_states: 2,
        ..ModuleBudgets::default()
    };
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager
        .host_with_policy(cfg, SpacePolicy::default().with_module_budgets(budgets))
        .unwrap();
    let mut core = Core {
        manager,
        now: Now {
            instant: Instant::now(),
            unix: UNIX_NOW,
        },
    };

    let adapter = GalaxySupport::new(
        [
            SYS_SPATIAL_V1,
            "sg.shared.capability.mod_a.v1",
            "sg.shared.capability.mod_b.v1",
            "sg.shared.capability.mod_c.v1",
        ],
        [""; 0],
    );
    let deliveries = core.manager.enter_space(
        "resto",
        &adapter,
        1,
        request_with(
            "resto",
            "han",
            "cantina",
            &[
                SYS_SPATIAL_V1,
                "sg.shared.capability.mod_a.v1",
                "sg.shared.capability.mod_b.v1",
                "sg.shared.capability.mod_c.v1",
            ],
        ),
        core.now,
    );
    let Payload::EnterSpaceResp(resp) = &deliveries[0].payload else {
        panic!("expected EnterSpaceResp");
    };
    let han = resp.visit_id;

    // Seed module B's entity and visitor state.
    let mod_b_entity = core
        .manager
        .spawn_scene_entity(
            "cantina",
            "sg.shared.capability.mod_b.v1",
            0,
            "b.iff",
            None,
            b"b-prop".to_vec(),
        )
        .unwrap();
    core.manager
        .set_visitor_module_state(
            han,
            "sg.shared.capability.mod_b.v1",
            b"1234567890123456".to_vec(),
        )
        .unwrap();

    // (a) Handler A cannot emit a frame for module B or an undeclared module.
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::EmitForeignFrame("sg.shared.capability.mod_b.v1".into()),
            }),
        )
        .unwrap();
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![1],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::ModuleNotDeclared);

    // Handler A cannot remove an entity owned by module B.
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::RemoveEntity(mod_b_entity.entity_id),
            }),
        )
        .unwrap();
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::NotAuthorized);

    // (b) Invalid/orphaned owner_visit_id is rejected and does NOT insert an entity.
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::SpawnForOwner(Some(999_999)),
            }),
        )
        .unwrap();
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnknownVisit);

    // Preparing visit cannot own an entity either.
    let mut prep_req = request("source", "greedo", "cantina");
    prep_req.defer_ready = true;
    let prep_deliv = core
        .manager
        .enter_space("source", &adapter, 2, prep_req, core.now);
    let Payload::EnterSpaceResp(prep_resp) = &prep_deliv[0].payload else {
        panic!("expected EnterSpaceResp");
    };
    let err = core
        .manager
        .spawn_scene_entity(
            "cantina",
            "sg.shared.capability.mod_a.v1",
            prep_resp.visit_id,
            "object/tangible/prop.iff",
            None,
            vec![1],
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);

    // (c) Single snapshot / entity state byte limit (16 bytes) rejects 17-byte payloads.
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::WriteState(vec![0u8; 17]),
            }),
        )
        .unwrap();
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);

    // Visitor total module state byte budget (24 bytes; mod_b already uses 16 bytes -> 9 bytes exceeds).
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::WriteState(vec![0u8; 9]),
            }),
        )
        .unwrap();
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);

    // 8 bytes fits within total budget (16 + 8 = 24), then a 3rd distinct module exceeds entry limit (2).
    core.manager
        .set_visitor_module_state(han, "sg.shared.capability.mod_a.v1", vec![1u8; 8])
        .unwrap();
    let err = core
        .manager
        .set_visitor_module_state(han, "sg.shared.capability.mod_c.v1", vec![])
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);

    // Entity state byte limit rejects 17-byte entity state.
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::SpawnWithState(vec![0u8; 17]),
            }),
        )
        .unwrap();
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);

    // Per-module entity budget (2) and per-space entity budget (3; mod_b already owns 1).
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::SpawnWithState(vec![1]),
            }),
        )
        .unwrap();
    for _ in 0..2 {
        core.manager
            .module_frame(
                "resto",
                han,
                ModuleFrame {
                    module_id: "sg.shared.capability.mod_a.v1".into(),
                    message_type: 1,
                    payload: vec![],
                },
            )
            .unwrap();
    }
    // 3rd entity for mod_a (and 4th in space) fails cleanly.
    let err = core
        .manager
        .module_frame(
            "resto",
            han,
            ModuleFrame {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                message_type: 1,
                payload: vec![],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);
    // Space budget (3) also blocks mod_c from spawning even though mod_c owns 0 entities.
    let err = core
        .manager
        .spawn_scene_entity(
            "cantina",
            "sg.shared.capability.mod_c.v1",
            0,
            "p.iff",
            None,
            vec![1],
        )
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::UnexpectedPayload);
}

#[test]
fn entity_id_bounds_and_template_path_budgets_are_enforced() {
    let mut cfg = space("cantina");
    cfg.requirements
        .requires
        .insert("sg.shared.capability.mod_a.v1".into());
    cfg.requirements
        .requires
        .insert("sg.shared.capability.mod_b.v1".into());
    let budgets = ModuleBudgets {
        max_state_bytes: 32,
        ..ModuleBudgets::default()
    };
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager
        .host_with_policy(cfg, SpacePolicy::default().with_module_budgets(budgets))
        .unwrap();
    let mut core = Core {
        manager,
        now: Now {
            instant: Instant::now(),
            unix: UNIX_NOW,
        },
    };

    let adapter = GalaxySupport::new(
        [
            SYS_SPATIAL_V1,
            "sg.shared.capability.mod_a.v1",
            "sg.shared.capability.mod_b.v1",
        ],
        [""; 0],
    );
    let deliveries = core.manager.enter_space(
        "resto",
        &adapter,
        1,
        request_with(
            "resto",
            "han",
            "cantina",
            &[
                SYS_SPATIAL_V1,
                "sg.shared.capability.mod_a.v1",
                "sg.shared.capability.mod_b.v1",
            ],
        ),
        core.now,
    );
    let Payload::EnterSpaceResp(resp) = &deliveries[0].payload else {
        panic!("expected EnterSpaceResp");
    };
    let han = resp.visit_id;

    let frame = || ModuleFrame {
        module_id: "sg.shared.capability.mod_a.v1".into(),
        message_type: 1,
        payload: vec![],
    };

    // (a) Explicit entity_id 0 and u64::MAX are rejected cleanly.
    for invalid_id in [0u64, u64::MAX] {
        core.manager
            .register_module_handler(
                "cantina",
                Box::new(MisbehavingHandler {
                    module_id: "sg.shared.capability.mod_a.v1".into(),
                    mode: MisbehaviorMode::Upsert(SceneEntity {
                        entity_id: invalid_id,
                        module_id: "sg.shared.capability.mod_a.v1".into(),
                        owner_visit_id: 0,
                        template_path: "p.iff".into(),
                        transform: None,
                        state_payload: vec![1],
                        ..Default::default()
                    }),
                }),
            )
            .unwrap();
        let err = core
            .manager
            .module_frame("resto", han, frame())
            .unwrap_err();
        assert_eq!(err.code(), ErrorCode::UnexpectedPayload, "id={invalid_id}");
    }

    // Explicit high ID u64::MAX - 1 succeeds for mod_a without poisoning spawn_entity for mod_b.
    core.manager
        .register_module_handler(
            "cantina",
            Box::new(MisbehavingHandler {
                module_id: "sg.shared.capability.mod_a.v1".into(),
                mode: MisbehaviorMode::Upsert(SceneEntity {
                    entity_id: u64::MAX - 1,
                    module_id: "sg.shared.capability.mod_a.v1".into(),
                    owner_visit_id: 0,
                    template_path: "p.iff".into(),
                    transform: None,
                    state_payload: vec![1],
                    ..Default::default()
                }),
            }),
        )
        .unwrap();
    core.manager.module_frame("resto", han, frame()).unwrap();

    let mod_b = core
        .manager
        .spawn_scene_entity(
            "cantina",
            "sg.shared.capability.mod_b.v1",
            0,
            "b.iff",
            None,
            vec![2],
        )
        .unwrap();
    assert_eq!(mod_b.entity_id, 1);

    // (b) Empty template_path, template_path > MAX_TEMPLATE_PATH_BYTES, and
    // template_path.len() + state_payload.len() > max_state_bytes are rejected on both spawn and upsert.
    let bad_templates = [
        (String::new(), vec![1]),
        ("   ".into(), vec![1]),
        ("x".repeat(MAX_TEMPLATE_PATH_BYTES + 1), vec![]),
        // 28 bytes template_path + 5 bytes state = 33 > 32
        ("object/tangible/prop_abc.iff".into(), vec![0u8; 5]),
    ];
    for (path, payload) in bad_templates {
        let err = core
            .manager
            .spawn_scene_entity(
                "cantina",
                "sg.shared.capability.mod_b.v1",
                0,
                path.clone(),
                None,
                payload.clone(),
            )
            .unwrap_err();
        assert_eq!(
            err.code(),
            ErrorCode::UnexpectedPayload,
            "spawn path={path:?}"
        );

        core.manager
            .register_module_handler(
                "cantina",
                Box::new(MisbehavingHandler {
                    module_id: "sg.shared.capability.mod_a.v1".into(),
                    mode: MisbehaviorMode::SpawnWithTemplate(path.clone(), payload.clone()),
                }),
            )
            .unwrap();
        let err = core
            .manager
            .module_frame("resto", han, frame())
            .unwrap_err();
        assert_eq!(
            err.code(),
            ErrorCode::UnexpectedPayload,
            "handler spawn path={path:?}"
        );

        core.manager
            .register_module_handler(
                "cantina",
                Box::new(MisbehavingHandler {
                    module_id: "sg.shared.capability.mod_a.v1".into(),
                    mode: MisbehaviorMode::Upsert(SceneEntity {
                        entity_id: 42,
                        module_id: "sg.shared.capability.mod_a.v1".into(),
                        owner_visit_id: 0,
                        template_path: path.clone(),
                        transform: None,
                        state_payload: payload,
                        ..Default::default()
                    }),
                }),
            )
            .unwrap();
        let err = core
            .manager
            .module_frame("resto", han, frame())
            .unwrap_err();
        assert_eq!(
            err.code(),
            ErrorCode::UnexpectedPayload,
            "upsert path={path:?}"
        );
    }
}

/// Visitors of the cantina and the galaxies they come from, as `occupancy()` reports them.
fn present(core: &Core) -> (usize, Vec<String>) {
    let occupancy = core.manager.occupancy();
    let cantina = occupancy
        .iter()
        .find(|space| space.space_id == "cantina")
        .unwrap();
    assert_eq!(cantina.characters.len(), cantina.visitors);
    (cantina.visitors, cantina.galaxies.iter().cloned().collect())
}

#[test]
fn occupancy_describes_every_hosted_space() {
    let mut core = Core::hosting([
        SpaceConfig {
            max_visitors: 4,
            ..space("starport")
        },
        space("cantina"),
    ]);
    core.enter("resto", "han", "cantina");
    core.enter("resto", "leia", "cantina");
    core.enter("source", "greedo", "cantina");

    let occupancy = core.manager.occupancy();

    let ids: Vec<&str> = occupancy.iter().map(|s| s.space_id.as_str()).collect();
    assert_eq!(ids, ["cantina", "starport"]);
    let [cantina, starport] = &occupancy[..] else {
        panic!("two Spaces are hosted");
    };
    assert_eq!(cantina.scene_id, "classic/tatooine_cantina_s01");
    assert_eq!((cantina.visitors, cantina.max_visitors), (3, 10));
    assert_eq!(cantina.requirements, space("cantina").requirements);
    assert_eq!(
        present(&core),
        (3, vec!["resto".to_owned(), "source".to_owned()])
    );
    let characters = [("resto", "han"), ("resto", "leia"), ("source", "greedo")];
    let characters = characters.map(|(galaxy, id)| CharacterRef::new(galaxy, id));
    assert_eq!(cantina.characters, characters.into());
    assert!(starport.characters.is_empty());
    assert_eq!((starport.visitors, starport.max_visitors), (0, 4));
    assert!(starport.galaxies.is_empty());
}

#[test]
fn occupancy_counts_a_visitor_from_when_it_is_ready_until_it_leaves() {
    let mut core = Core::hosting([space("cantina")]);
    let mut deferred = request("source", "greedo", "cantina");
    deferred.defer_ready = true;
    let (greedo, _) = core.request("source", deferred);
    assert_eq!(present(&core), (0, vec![]), "still preparing");

    core.manager
        .visit_ready("source", greedo.visit_id, VisitReady::default(), core.now)
        .unwrap();
    assert_eq!(present(&core), (1, vec!["source".to_owned()]));

    core.manager.leave_space("source", greedo.visit_id).unwrap();
    assert_eq!(present(&core), (0, vec![]));

    core.enter("resto", "han", "cantina");
    core.manager.adapter_disconnected("resto");
    assert_eq!(present(&core), (0, vec![]));
}

#[test]
fn occupancy_never_counts_a_visit_that_expired_while_preparing() {
    let mut core = Core::hosting([space("cantina")]);
    core.enter("resto", "han", "cantina");
    let mut deferred = request("source", "greedo", "cantina");
    deferred.defer_ready = true;
    core.request("source", deferred);

    core.wait(3600.0);
    assert_eq!(
        present(&core),
        (1, vec!["resto".to_owned()]),
        "not swept yet"
    );
    assert_eq!(core.manager.sweep_expired_preparations(core.now.instant), 1);
    assert_eq!(present(&core), (1, vec!["resto".to_owned()]));
}

#[test]
fn occupancy_drops_a_kicked_visitor_at_once() {
    let mut core = Core::hosting([SpaceConfig {
        moderators: [CharacterRef::new("resto", "han")].into(),
        ..space("cantina")
    }]);
    let han = core.enter("resto", "han", "cantina");
    let greedo = core.enter("source", "greedo", "cantina");
    assert_eq!(present(&core).0, 2);

    let kick = ModerationCommand {
        action: ModerationAction::Kick.into(),
        target_visit_id: greedo,
        reason: "shot first".into(),
    };
    core.manager.moderate("resto", han, kick).unwrap();

    assert_eq!(present(&core), (1, vec!["resto".to_owned()]));
}

const DUELS: &str = "sg.server.script.duels.v1";

/// Tells the galaxies of the visitors that a frame names, one byte each, that something finished.
/// Fails when one of them is 0.
#[derive(Default)]
struct TellingHandler {
    told: BTreeSet<u64>,
    /// The visits that this handler was told are over.
    ended: Arc<Mutex<Vec<u64>>>,
}

impl ModuleHandler for TellingHandler {
    fn module_id(&self) -> &str {
        DUELS
    }

    fn event_kinds(&self) -> Vec<EventKind> {
        vec![
            EventKind::new("round.finished").number("place", 10),
            EventKind::new("round.left"),
            EventKind::new("round.abandoned"),
        ]
    }

    fn on_frame(
        &mut self,
        ctx: &mut ModuleContext<'_>,
        _visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<ModuleFrameOutcome, ErrorResponse> {
        for visit_id in frame.payload {
            ctx.notify_origin(visit_id.into(), "round.finished", [("place", "1")])?;
            self.told.insert(visit_id.into());
        }
        Ok(ModuleFrameOutcome::default())
    }

    fn on_visit_ended(&mut self, ctx: &mut ModuleContext<'_>, visit_id: u64) {
        ctx.notify_origin(visit_id, "round.left", [("", ""); 0])
            .expect_err("the visit is over");
        self.ended.lock().unwrap().push(visit_id);
        self.told.remove(&visit_id);
        for other in &self.told {
            // Beyond a budget, the rest is left out.
            let _ = ctx.notify_origin(*other, "round.abandoned", [("", ""); 0]);
        }
    }
}

fn notification(character: &str, name: &str, facts: &[(&str, &str)]) -> SpaceNotification {
    SpaceNotification {
        space_id: "cantina".into(),
        canonical_character_id: character.into(),
        module_id: DUELS.into(),
        name: name.into(),
        occurred_at_unix: 0,
        facts: facts
            .iter()
            .map(|(name, text)| ((*name).into(), (*text).into()))
            .collect(),
    }
}

/// A space that requires [`DUELS`], with Han and Chewie of one galaxy and Greedo of another.
fn duels() -> (Core, [u64; 3]) {
    duels_with(ModuleBudgets::default(), TellingHandler::default())
}

fn duels_with(budgets: ModuleBudgets, handler: TellingHandler) -> (Core, [u64; 3]) {
    let mut config = space("cantina");
    config.requirements.requires.insert(DUELS.into());
    let mut core = Core::hosting([]);
    core.manager
        .host_with_policy(config, SpacePolicy::default().with_module_budgets(budgets))
        .unwrap();
    core.manager
        .register_module_handler("cantina", Box::new(handler))
        .unwrap();
    let adapter = GalaxySupport::new([SYS_SPATIAL_V1, DUELS], [""; 0]);
    let visits =
        [("resto", "han"), ("resto", "chewie"), ("source", "greedo")].map(|(galaxy, character)| {
            let request = request_with(galaxy, character, "cantina", &[SYS_SPATIAL_V1, DUELS]);
            let deliveries = core
                .manager
                .enter_space(galaxy, &adapter, 7, request, core.now);
            assert_ne!(deliveries[0].visit_id, 0, "{:?}", deliveries[0].payload);
            deliveries[0].visit_id
        });
    (core, visits)
}

fn tell(core: &mut Core, visits: &[u64]) -> Result<Vec<Delivery>, ErrorResponse> {
    tell_from(core, "resto", visits)
}

fn tell_from(
    core: &mut Core,
    galaxy: &str,
    visits: &[u64],
) -> Result<Vec<Delivery>, ErrorResponse> {
    let frame = ModuleFrame {
        module_id: DUELS.into(),
        message_type: 1,
        payload: visits.iter().map(|id| u8::try_from(*id).unwrap()).collect(),
    };
    core.manager.module_frame(galaxy, visits[0], frame)
}

#[test]
fn a_module_tells_each_visitors_own_galaxy_and_nobody_else() {
    let (mut core, [han, chewie, greedo]) = duels();
    let finished = |character| notification(character, "round.finished", &[("place", "1")]);

    assert_eq!(
        tell(&mut core, &[han]).unwrap(),
        [to("resto", han, finished("han"))]
    );
    assert_eq!(
        tell(&mut core, &[han, chewie, greedo]).unwrap(),
        [
            to("resto", han, finished("han")),
            to("resto", chewie, finished("chewie")),
            to("source", greedo, finished("greedo")),
        ]
    );
    // A module that fails has told nobody anything.
    let error = tell(&mut core, &[han, 0]).unwrap_err();
    assert_eq!(error.code(), ErrorCode::UnknownVisit);

    // Whoever stays can be told that somebody left. The one who left cannot be told anything.
    let deliveries = core.manager.leave_space("resto", han).unwrap();
    let left = left("cantina", LeaveReason::Left);
    let abandoned = |character| notification(character, "round.abandoned", &[]);
    assert_eq!(
        deliveries,
        [
            to("resto", han, left.clone()),
            to("source", han, left),
            to("resto", chewie, abandoned("chewie")),
            to("source", greedo, abandoned("greedo")),
        ]
    );
}

fn published(id: &str) -> StreamManifestDescriptor {
    StreamManifestDescriptor {
        pack_id: id.into(),
        manifest_url: format!("https://files.example/{id}/manifest.json"),
        signature: format!("ed25519:{}", "A".repeat(86)),
        ..Default::default()
    }
}

/// The optional packs that a visitor who enters now is told of.
fn optional_packs(
    core: &mut Core,
    galaxy: &str,
    support: &GalaxySupport,
    character: &str,
) -> Vec<String> {
    let deliveries = core.manager.enter_space(
        galaxy,
        support,
        1,
        request(galaxy, character, "cantina"),
        core.now,
    );
    match &deliveries[0].payload {
        Payload::EnterSpaceResp(answer) if answer.rejection.is_none() => {
            let packs = answer.optional_packs.iter();
            packs.map(|pack| pack.pack_id.clone()).collect()
        }
        other => panic!("expected to enter, got {other:?}"),
    }
}

#[test]
fn whoever_enters_is_told_what_the_connected_galaxies_publish() {
    let mut cantina = space("cantina");
    let required = AssetPackRequirement::local("alpha.shared.assets.festival.v1");
    cantina.requirements.asset_packs = vec![required];
    let mut core = Core::hosting([cantina]);
    let festival = "alpha.shared.assets.festival.v1";
    let all = GalaxySupport::new([SYS_SPATIAL_V1], [festival]);
    for galaxy in ["alpha", "beta", "gamma"] {
        let mut packs = vec![published(&format!("{galaxy}.shared.assets.wardrobe.v1"))];
        if galaxy == "alpha" {
            packs.push(published(festival));
        }
        core.manager.publish_packs(galaxy, &packs).unwrap();
    }

    // The space requires the festival pack, so it is not optional. The visitor's own galaxy is
    // here now, so its pack comes first.
    assert_eq!(
        optional_packs(&mut core, "gamma", &all, "one"),
        [
            "gamma.shared.assets.wardrobe.v1",
            "alpha.shared.assets.wardrobe.v1",
            "beta.shared.assets.wardrobe.v1"
        ]
    );

    // A galaxy that is gone, or publishes something else now, is not offered as it was.
    core.manager.adapter_disconnected("alpha");
    let renewed = [published("beta.shared.assets.wardrobe.v2")];
    core.manager.publish_packs("beta", &renewed).unwrap();
    assert_eq!(
        optional_packs(&mut core, "delta", &all, "two"),
        [
            "gamma.shared.assets.wardrobe.v1",
            "beta.shared.assets.wardrobe.v2"
        ]
    );
}

#[test]
fn only_a_short_notice_of_a_required_module_about_an_active_visitor_is_sent() {
    let (mut core, [han, ..]) = duels();
    let before = present(&core);

    let sent = core
        .manager
        .notify_origin(han, DUELS, "round.finished", [("place", "1")]);
    assert_eq!(
        sent.unwrap(),
        to(
            "resto",
            han,
            notification("han", "round.finished", &[("place", "1")])
        )
    );
    assert_eq!(present(&core), before);

    let mut refused = |visit_id, module_id, name: &str, facts: Vec<(String, String)>| {
        core.manager
            .notify_origin(visit_id, module_id, name, facts)
            .unwrap_err()
            .code()
    };
    let none = Vec::<(String, String)>::new;
    assert_eq!(
        refused(
            han,
            "sg.shared.capability.other.v1",
            "round.finished",
            none()
        ),
        ErrorCode::ModuleNotDeclared
    );
    assert_eq!(
        refused(999, DUELS, "round.finished", none()),
        ErrorCode::UnknownVisit
    );
    assert_eq!(
        refused(han, DUELS, "Round finished!", none()),
        ErrorCode::UnexpectedPayload
    );
    assert_eq!(
        refused(
            han,
            DUELS,
            "round.finished",
            vec![("note".into(), "x".repeat(257))]
        ),
        ErrorCode::UnexpectedPayload
    );

    // A visitor whose client is still loading is not there yet.
    let adapter = GalaxySupport::new([SYS_SPATIAL_V1, DUELS], [""; 0]);
    let mut lando = request_with("third", "lando", "cantina", &[SYS_SPATIAL_V1, DUELS]);
    lando.defer_ready = true;
    let deliveries = core
        .manager
        .enter_space("third", &adapter, 7, lando, core.now);
    let lando = deliveries[0].visit_id;
    let error = core
        .manager
        .notify_origin(lando, DUELS, "round.finished", none())
        .unwrap_err();
    assert_eq!(error.code(), ErrorCode::UnknownVisit);
}

#[test]
fn a_module_can_only_tell_what_it_declared_and_never_of_value() {
    let (mut core, [han, ..]) = duels();
    let mut refused = |name: &str, facts: &[(&str, &str)]| {
        let told = core
            .manager
            .notify_origin(han, DUELS, name, facts.iter().copied());
        let error = told.unwrap_err();
        assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
        error.message
    };
    let message = refused("grant.credits", &[("credits", "5000")]);
    assert!(message.contains("something of value"), "{message}");
    let message = refused("round.finished", &[("credits", "5000")]);
    assert!(message.contains("`credits` is not as"), "{message}");
    let message = refused("round.started", &[]);
    assert!(message.contains("declares no event"), "{message}");
    let message = refused("round.finished", &[]);
    assert!(message.contains("`place` is missing"), "{message}");
    refused("round.finished", &[("place", "11")]);
    refused("round.finished", &[("place", "1"), ("place", "1")]);

    // Nor can it declare anything like that.
    struct Generous(EventKind);
    impl ModuleHandler for Generous {
        fn module_id(&self) -> &str {
            DUELS
        }
        fn event_kinds(&self) -> Vec<EventKind> {
            vec![self.0.clone()]
        }
        fn on_frame(
            &mut self,
            _: &mut ModuleContext<'_>,
            _: u64,
            _: ModuleFrame,
        ) -> Result<ModuleFrameOutcome, ErrorResponse> {
            unreachable!("never registered")
        }
    }
    for kind in [
        EventKind::new("grant.credits").number("credits", 5000),
        EventKind::new("round.finished").number("credits", 5000),
        EventKind::new("round.finished").number("coin", 5000),
        EventKind::new("round.finished").one_of("command", ["player.kill"]),
        EventKind::new("round.finished").one_of("then", ["player.kill"]),
        EventKind::new("player.kill"),
    ] {
        let error = core
            .manager
            .register_module_handler("cantina", Box::new(Generous(kind)))
            .unwrap_err();
        assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
    }
    // The handler from before is still there.
    assert_eq!(tell(&mut core, &[han]).unwrap().len(), 1);
}

#[test]
fn facts_are_only_taken_until_one_is_wrong() {
    let (mut core, [han, ..]) = duels();
    for (fact, text, expected) in [
        ("unknown", "1".to_owned(), 1),
        ("place", "x".repeat(1 << 20), 1),
        ("place", "1".to_owned(), 2),
    ] {
        let mut taken = 0;
        let endless = std::iter::from_fn(|| {
            taken += 1;
            Some((fact, text.as_str()))
        });
        let told = core
            .manager
            .notify_origin(han, DUELS, "round.finished", endless);
        assert_eq!(told.unwrap_err().code(), ErrorCode::UnexpectedPayload);
        assert_eq!(taken, expected, "{fact}");
    }
}

#[test]
fn notifications_have_a_budget_for_each_call_and_each_second() {
    let (mut core, [han, chewie, _]) = duels();
    let tell_many = |core: &mut Core, count: usize| tell(core, &vec![han; count]);
    let used_up = |told: Result<Vec<Delivery>, ErrorResponse>| {
        let error = told.unwrap_err();
        assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
        assert_eq!(error.message, "the budget for notifications is used up");
    };

    // What a failed call used up counts too, or a module could go on for ever.
    used_up(tell_many(&mut core, 65));
    for _ in 0..3 {
        assert_eq!(tell_many(&mut core, 64).unwrap().len(), 64);
    }
    used_up(tell_many(&mut core, 1));
    used_up(
        core.manager
            .notify_origin(chewie, DUELS, "round.finished", [("place", "1")])
            .map(|told| vec![told]),
    );
    core.wait(0.5);
    core.manager.sweep_expired_preparations(core.now.instant);
    used_up(tell_many(&mut core, 1));
    core.wait(0.5);
    core.manager.sweep_expired_preparations(core.now.instant);
    assert_eq!(tell_many(&mut core, 64).unwrap().len(), 64);

    // The same by size. One is this large:
    let bytes = ["cantina", "han", DUELS, "round.finished", "place", "1"].concat();
    let bytes = bytes.len();
    let by_call = ModuleBudgets {
        max_notification_bytes_per_call: 2 * bytes,
        ..ModuleBudgets::default()
    };
    let (mut core, _) = duels_with(by_call, TellingHandler::default());
    for _ in 0..3 {
        assert_eq!(tell_many(&mut core, 2).unwrap().len(), 2);
        used_up(tell_many(&mut core, 3));
    }
    let by_second = ModuleBudgets {
        max_notification_bytes_per_second: 3 * bytes,
        ..ModuleBudgets::default()
    };
    let (mut core, _) = duels_with(by_second, TellingHandler::default());
    assert_eq!(tell_many(&mut core, 2).unwrap().len(), 2);
    assert_eq!(tell_many(&mut core, 1).unwrap().len(), 1);
    used_up(tell_many(&mut core, 1));
}

#[test]
fn each_visit_that_ends_with_others_has_a_budget_of_its_own() {
    let bytes = ["cantina", "greedo", DUELS, "round.abandoned"].concat();
    let one_a_call = [
        ModuleBudgets {
            max_notifications_per_call: 1,
            ..ModuleBudgets::default()
        },
        ModuleBudgets {
            // Room for the one that says that a round is finished, which is larger.
            max_notification_bytes_per_call: 2 * bytes.len() - 1,
            ..ModuleBudgets::default()
        },
    ];
    for budgets in one_a_call {
        // Greedo is told once by the frame, and then for each of the two that left.
        for (per_second, expected) in [(200, 2), (3, 2), (2, 1), (1, 0)] {
            let budgets = ModuleBudgets {
                max_notifications_per_second: per_second,
                ..budgets
            };
            let (mut core, [han, chewie, greedo]) = duels_with(budgets, TellingHandler::default());
            assert_eq!(tell_from(&mut core, "source", &[greedo]).unwrap().len(), 1);

            let left = left("cantina", LeaveReason::AdapterDisconnected);
            let abandoned = to(
                "source",
                greedo,
                notification("greedo", "round.abandoned", &[]),
            );
            let mut deliveries = vec![to("source", han, left.clone()), to("source", chewie, left)];
            deliveries.extend(vec![abandoned; expected]);
            assert_eq!(
                core.manager.adapter_disconnected("resto"),
                deliveries,
                "{budgets:?}"
            );
        }
    }
}

#[test]
fn nobody_is_told_of_the_end_of_a_visit_that_never_began() {
    let ended = Arc::<Mutex<Vec<u64>>>::default();
    let handler = TellingHandler {
        ended: ended.clone(),
        ..Default::default()
    };
    let (mut core, visits) = duels_with(ModuleBudgets::default(), handler);
    let [han, chewie, greedo] = visits;
    // From now on, all three hear of whoever leaves.
    tell(&mut core, &visits).unwrap();

    let adapter = GalaxySupport::new([SYS_SPATIAL_V1, DUELS], [""; 0]);
    let prepare = |core: &mut Core, galaxy: &str| {
        let mut lando = request_with(galaxy, "lando", "cantina", &[SYS_SPATIAL_V1, DUELS]);
        lando.defer_ready = true;
        let deliveries = core
            .manager
            .enter_space(galaxy, &adapter, 7, lando, core.now);
        assert_ne!(deliveries[0].visit_id, 0);
        deliveries[0].visit_id
    };
    let cleaned_up = || std::mem::take(&mut *ended.lock().unwrap());

    let lando = prepare(&mut core, "third");
    assert_eq!(core.manager.leave_space("third", lando).unwrap(), []);
    assert_eq!(cleaned_up(), [lando]);

    let lando = prepare(&mut core, "third");
    assert_eq!(core.manager.adapter_disconnected("third"), []);
    assert_eq!(cleaned_up(), [lando]);

    let lando = prepare(&mut core, "third");
    core.wait(3600.0);
    core.manager.sweep_expired_preparations(core.now.instant);
    assert_eq!(cleaned_up(), [lando]);

    // Greedo was there and Lando was not, although both end at once.
    let lando = prepare(&mut core, "source");
    let left = left("cantina", LeaveReason::AdapterDisconnected);
    let abandoned = |character| notification(character, "round.abandoned", &[]);
    assert_eq!(
        core.manager.adapter_disconnected("source"),
        [
            to("resto", greedo, left),
            to("resto", han, abandoned("han")),
            to("resto", chewie, abandoned("chewie")),
        ]
    );
    assert_eq!(cleaned_up(), [greedo, lando]);
}

/// The functions that anyone can call in every `impl` of `type_name` in a source file that rustfmt
/// has formatted: the `pub` ones, and all of a trait's.
fn functions_of(type_name: &str, source: &str) -> Vec<String> {
    let mut functions = Vec::new();
    let mut lines = source.lines();
    while let Some(line) = lines.next() {
        let code = line.trim_start();
        let indent = &line[..line.len() - code.len()];
        let code = code.strip_prefix("unsafe ").unwrap_or(code);
        if !(code.starts_with("impl ") || code.starts_with("impl<")) {
            continue;
        }
        let mut header = code.to_owned();
        while !header.contains('{') {
            header.push(' ');
            header.push_str(lines.next().expect("an impl has a body").trim());
        }
        let (header, body) = header.split_once('{').unwrap();
        let (is_trait, implementor) = implementor(header);
        let closed = format!("{indent}}}");
        let member = format!("{indent}    ");
        if body.trim_end().ends_with('}') {
            assert_eq!(
                body.trim(),
                "}",
                "rustfmt leaves only an empty body in the line"
            );
            continue;
        }
        for line in lines.by_ref().take_while(|line| *line != closed) {
            let Some(code) = line.strip_prefix(&member) else {
                continue;
            };
            let public = code.strip_prefix("pub ");
            let Some(code) = public.or(is_trait.then_some(code)) else {
                continue;
            };
            let qualifiers = ["const ", "async ", "unsafe ", "extern \"C\" "];
            let code = qualifiers.iter().fold(code, |code, qualifier| {
                code.strip_prefix(qualifier).unwrap_or(code)
            });
            if let Some(name) = code
                .strip_prefix("fn ")
                .filter(|_| implementor == type_name)
            {
                functions.push(name.split(['(', '<']).next().unwrap().to_owned());
            }
        }
    }
    functions
}

/// Whether the header of an `impl` is for a trait, and the name of the type it is for.
fn implementor(header: &str) -> (bool, &str) {
    // Without what is in angle brackets, `impl<'a> From<A> for path::To<'a> where ..` is
    // `impl From for path::To where ..`.
    let mut depth = 0;
    let mut parts = Vec::new();
    let mut start = 0;
    for (at, c) in header.char_indices() {
        // The arrow of a function type closes nothing.
        let arrow = c == '>' && header[..at].ends_with('-');
        match c {
            '<' => {
                if depth == 0 {
                    parts.extend(header[start..at].split_whitespace());
                }
                depth += 1;
            }
            '>' if !arrow => {
                depth -= 1;
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.extend(header[start..].split_whitespace());
    let end = parts.iter().position(|part| *part == "where");
    let parts = &parts[..end.unwrap_or(parts.len())];
    let of_trait = parts.iter().position(|part| *part == "for");
    let path = parts[of_trait.unwrap_or(0) + 1];
    (of_trait.is_some(), path.rsplit("::").next().unwrap())
}

#[test]
fn every_impl_of_a_type_is_searched_for_functions() {
    let source = r#"
/// impl<'a> Context<'a> {
impl<'a> Context<'a> {
    pub(crate) fn new() -> Self {
        fn inner() {}
    }

    pub fn first(&self) {}

    fn private(&self) {}
}

impl Handler for Other {
    fn on_frame(&mut self, ctx: &mut Context<'_>) {
        if true {
        }
    }
}

impl Context<'_> {
    pub fn second<T>(&self) {}
    pub async fn third(&self) {}
    pub const unsafe fn fourth() {}
}

impl From<Context<'_>> for Other {
    fn from(context: Context<'_>) -> Self {}
}

impl<F: Fn(u8) -> u8, T> crate::Give<T, F> for super::Context<'_>
where
    T: Into<String>,
{
    fn fifth(
        &mut self,
    ) {
    }
}

impl Marker for Context<'_> {}

mod more {
    impl super::Context<'_> {
        pub fn sixth(&self) {}
    }
}
"#;
    assert_eq!(
        functions_of("Context", source),
        ["first", "second", "third", "fourth", "fifth", "sixth"]
    );
    assert_eq!(functions_of("Other", source), ["on_frame", "from"]);
    assert_eq!(functions_of("Nothing", source), [""; 0]);

    // One that is added to the real thing does not go unnoticed.
    let module = include_str!("../src/module.rs");
    let added = "\nimpl ModuleContext<'_> {\n    pub fn grant_item(&mut self) {}\n}\n";
    let functions = functions_of("ModuleContext", &format!("{module}{added}"));
    assert_eq!(functions.last().unwrap(), "grant_item");
    assert_eq!(
        functions.len(),
        functions_of("ModuleContext", module).len() + 1
    );
}

fn rust_files(folder: &Path) -> Vec<String> {
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            sources.push(std::fs::read_to_string(path).unwrap());
        }
    }
    sources
}

/// All that a module of a Shared Space can do, wherever in the crate it is written. Each function
/// keeps to the space, except `notify_origin`, which only tells.
#[test]
fn a_module_can_ask_nothing_of_an_origin_galaxy() {
    let sources = rust_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"));
    let functions = sources
        .iter()
        .flat_map(|source| functions_of("ModuleContext", source));
    assert_eq!(
        functions.collect::<Vec<_>>(),
        [
            "space_id",
            "module_id",
            "set_visitor_state",
            "clear_visitor_state",
            "visitor_state",
            "emit_frame",
            "notify_origin",
            "spawn_entity",
            "upsert_entity",
            "remove_entity",
            "entities",
        ]
    );
}

/// All that the host of a Shared Space can do. `call_origin` and `look_up` ask a galaxy about the
/// unsaved double of a visitor, `add_rules` arranges what that double does, `place_flight` puts a ship
/// somewhere in the space, and `show_*` only shows.
#[test]
fn a_host_can_do_nothing_with_what_a_character_owns() {
    let functions = functions_of("SpaceManager", include_str!("../src/manager.rs"));
    let expected = [
        "new",
        "allow_loopback_http_packs",
        "publish_packs",
        // What clients can show, and what they were not sent.
        "pin_client",
        "register_pack",
        "take_blocked",
        "host",
        "host_with_policy",
        "unhost",
        "visit_ids",
        "occupancy",
        "sweep_expired_preparations",
        "register_module_handler",
        "set_visitor_module_state",
        "clear_visitor_module_state",
        "notify_origin",
        "spawn_scene_entity",
        "remove_scene_entity",
        "enter_space",
        "visit_ready",
        "move_visitor",
        "redirect_visitor",
        "spatial_chat",
        "emote_action",
        "posture_change",
        "open_sui",
        "close_sui",
        "open_directory_sui",
        "open_space_info_sui",
        "open_search_sui",
        "sui_response",
        "moderate",
        "module_frame",
        "observe",
        "take_events",
        "take_answers",
        "hook_question",
        "refuse_hook",
        "add_rules",
        "remove_rules",
        "call_origin",
        "look_up",
        "forget_call",
        "awaits_call",
        "show_attributes",
        "show_state",
        // Changes what this space shows, and nothing that a Runner or a galaxy keeps.
        "commit",
        "commit_prepared",
        "prepare",
        "unpresented",
        "present",
        "lasting",
        // Only what the space was told and shows to everyone.
        "snapshot",
        "client_class",
        "can_show",
        "show_fly_text",
        "show_action",
        "space_with",
        "is_muted",
        "presence",
        "flight",
        "redirect_flight",
        "place_flight",
        "show_shot",
        "distance",
        "refuse_move",
        "refuse_posture",
        "open_window",
        "close_window",
        "show_entity",
        "show_entity_within",
        "move_entity",
        "change_entity",
        "scene_objects",
        "scene",
        "spawn",
        "hide_entity",
        "perform",
        "notice",
        "leave_space",
        "adapter_disconnected",
    ];
    assert_eq!(functions, expected);
}

#[test]
fn a_galaxy_can_only_publish_signed_packs_of_its_own() {
    let mut core = Core::hosting([space("cantina")]);
    let good = || published("alpha.shared.assets.wardrobe.v1");
    let with = |change: &dyn Fn(&mut StreamManifestDescriptor)| {
        let mut pack = good();
        change(&mut pack);
        vec![pack]
    };
    let too_many =
        (0..=MAX_PUBLISHED_PACKS).map(|n| published(&format!("alpha.shared.assets.p{n}.v1")));
    let refused = [
        with(&|pack| pack.pack_id = "beta.shared.assets.wardrobe.v1".into()),
        with(&|pack| pack.pack_id = "sg.shared.assets.classic_base.v1".into()),
        with(&|pack| pack.origin_galaxy_id = "beta".into()),
        with(&|pack| pack.manifest_url = "http://files.example/manifest.json".into()),
        with(&|pack| pack.manifest_url = "http://127.0.0.1:8780/manifest.json".into()),
        with(&|pack| pack.signature = "ed25519:short".into()),
        with(&|pack| pack.catalog_hash = "x".repeat(2000)),
        vec![good(), good()],
        too_many.collect(),
    ];
    for packs in refused {
        let error = core.manager.publish_packs("alpha", &packs).unwrap_err();
        assert_eq!(error.code(), ErrorCode::InvalidPublishedPack, "{packs:?}");
    }
    core.manager.allow_loopback_http_packs(true);
    let local = with(&|pack| pack.manifest_url = "http://127.0.0.1:8780/manifest.json".into());
    core.manager.publish_packs("alpha", &local).unwrap();
}

#[test]
fn a_visitor_is_told_of_the_packs_of_those_present_first_and_of_no_more_than_fit() {
    let mut core = Core::hosting([space("cantina")]);
    for galaxy in ["a", "b", "c", "z"] {
        let packs: Vec<_> = (0..MAX_PUBLISHED_PACKS)
            .map(|n| published(&format!("{galaxy}.shared.assets.p{n}.v1")))
            .collect();
        core.manager.publish_packs(galaxy, &packs).unwrap();
    }
    let support = GalaxySupport::new([SYS_SPATIAL_V1], [""; 0]);
    optional_packs(&mut core, "z", &support, "first");
    let told = optional_packs(&mut core, "visitor", &support, "second");
    assert_eq!(told.len(), MAX_OPTIONAL_PACKS);
    let of_z = |id: &String| id.starts_with("z.shared.assets.");
    assert!(told[..MAX_PUBLISHED_PACKS].iter().all(of_z), "{told:?}");
}

/// Where everyone arrives who enters one after the other and stays there.
fn arrivals(config: SpaceConfig, count: usize) -> Vec<Transform> {
    let mut core = Core::hosting([config]);
    let mut arrive = |index: usize| {
        let request = request("lowlight", &format!("visitor-{index}"), "cantina");
        core.request("lowlight", request).0.transform.unwrap()
    };
    (0..count).map(&mut arrive).collect()
}

#[test]
fn visitors_arrive_beside_each_other_and_not_in_each_other() {
    let arrived = arrivals(space("cantina"), 10);
    assert_eq!(arrived[0], spawn());
    // To the right of whoever faces the hall, and then to the left.
    let beside = [1.5, -1.5].map(|x| at(FOYER, x, -3.0));
    assert_eq!(arrived[1..3], beside);

    let world = SceneCollision::from(classic_cantina_collision());
    for (index, here) in arrived.iter().enumerate() {
        assert_eq!((here.cell_id, here.yaw), (FOYER, spawn().yaw));
        assert_eq!(world.floor(FOYER, here.x, here.z), Some(here.y));
        for other in &arrived[..index] {
            let apart = (here.x - other.x).hypot(here.z - other.z);
            assert!(apart >= 1.2, "{here:?} and {other:?}");
        }
    }
}

#[test]
fn a_spot_is_free_again_once_its_visitor_walks_away() {
    let mut core = Core::hosting([space("cantina")]);
    let first = core.enter("lowlight", "first", "cantina");
    core.wait(1.0);
    core.step("lowlight", first, at(FOYER, 0.0, -5.0));
    let (second, _) = core.request("emberwake", request("emberwake", "second", "cantina"));
    assert_eq!(second.transform, Some(spawn()));
}

#[test]
fn nobody_arrives_behind_a_wall() {
    let mut cantina = classic_cantina_collision();
    // Walls on both sides of the spawn point, half a metre away.
    let foyer = cantina.cells.iter_mut().find(|cell| cell.cell_id == FOYER);
    let sides = [-0.5, 0.5].map(|x| WallSegment {
        start: Vec3::new(x, 0.0, -6.0),
        end: Vec3::new(x, 0.0, 0.0),
    });
    foyer.unwrap().wall_segments.extend(sides);
    let config = SpaceConfig {
        scene: cantina.into(),
        ..space("cantina")
    };
    let arrived = arrivals(config, 10);
    assert!(arrived.iter().all(|it| it.x.abs() < 0.5), "{arrived:?}");
    // There is no room for so many in there.
    assert_eq!(arrived[9], spawn());
}
