//! The order in which things happen while scripts decide, and the life of the scripts themselves.

use std::sync::Barrier;

use sg_collision::{classic_cantina_collision, CollisionWorld};
use sg_modules::{
    AssetPackRequirement, GalaxySupport, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_SCENE_V1,
    SYS_SPATIAL_V1,
};
use sg_proto::{
    AssetPackClaim, CharacterShell, ClientSupport, EnterSpaceRequest, LeaveSpace, MoveAck,
    MoveCorrection, MoveIntent, MoveRejection, SceneEntity, SceneEntityUsed, SceneFrame, Transform,
};
use sg_script::{Package, Value};
use sg_space::{
    SpaceConfig, StubTokenIssuer, VisitTokenClaims, VisitTokenVerifier, DEFAULT_SPATIAL_CHAT_RANGE,
};
use tokio::sync::Notify;

use super::*;
use crate::handler::Outbox;
use crate::queue::{queue, QueueReceiver};
use crate::server::{GatewayConfig, GatewayServer};

const GALAXY: &str = "restoration";
const CANTINA: &str = "cantina";
const MOVE: &str = "visitor.move";

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([42; 32])
}

fn hosting_cantina() -> SpaceGatewayHandler {
    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    let collision = classic_cantina_collision().to_bytes().unwrap();
    let cantina = SpaceConfig {
        space_id: CANTINA.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: CollisionWorld::from_bytes(&collision).unwrap().into(),
        max_visitors: 10,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1, SYS_SCENE_V1],
            [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
        ),
        moderators: Default::default(),
    };
    manager.host(cantina).unwrap();
    SpaceGatewayHandler::unauthenticated_for_tests(manager)
}

fn at(x: f32, y: f32, z: f32) -> Transform {
    Transform {
        cell_id: 1,
        x,
        y,
        z,
        yaw: 0.0,
    }
}

/// Han in a cantina with scripts.
struct Visit {
    handler: SpaceGatewayHandler,
    adapter: AdapterConnection,
    sent: QueueReceiver,
    visit_id: u64,
}

impl Visit {
    /// The scripts decide about moves when a test says so.
    fn begin() -> Self {
        let visit = Self::to(hosting_cantina());
        let scripts = Scripts::deciding(MOVE);
        let mut state = visit.handler.state();
        state.scripts.insert(CANTINA.to_owned(), scripts);
        drop(state);
        visit
    }

    fn to(handler: SpaceGatewayHandler) -> Self {
        let (outbound, sent) = queue(1024, 1024);
        let (optional, _optional_rx) = queue(64, 64);
        let support = GalaxySupport::new([SYS_SPATIAL_V1, SYS_SCENE_V1], [ASSETS_CLASSIC_BASE_V1]);
        let overflow = Arc::new(Notify::new());
        let outbox = Outbox {
            outbound,
            optional,
            overflow,
        };
        let adapter = AdapterConnection::new(1, GALAXY.into(), support, Vec::new(), outbox);
        handler.adapter_connected(&adapter).unwrap();
        handler.state().manager.observe(CANTINA).unwrap();
        let mut visit = Self {
            handler,
            adapter,
            sent,
            visit_id: 0,
        };
        visit.visit_id = visit.enters("han");
        visit
    }

    /// Another one enters, and gets this visit.
    fn enters(&mut self, character: &str) -> u64 {
        let now = Now::read().unix;
        let visit_token = issuer().issue(&VisitTokenClaims {
            origin_galaxy_id: GALAXY.into(),
            canonical_character_id: character.into(),
            space_id: CANTINA.into(),
            issued_at_unix: now,
            expires_at_unix: now + 300,
            ..Default::default()
        });
        let request = EnterSpaceRequest {
            space_id: CANTINA.into(),
            visit_token,
            character_shell: Some(CharacterShell {
                canonical_character_id: character.into(),
                origin_galaxy_id: GALAXY.into(),
                display_name: character.into(),
                species_template: "object/creature/player/shared_human_male.iff".into(),
                scale: 1.0,
                ..Default::default()
            }),
            client_support: Some(ClientSupport {
                capabilities: vec![SYS_SPATIAL_V1.into(), SYS_SCENE_V1.into()],
                asset_packs: vec![AssetPackClaim {
                    pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                    ..Default::default()
                }],
            }),
            ..Default::default()
        };
        let frame = Frame {
            seq: 1,
            visit_id: 0,
            payload: request.into(),
        };
        self.handler.frame_received(&self.adapter, frame).unwrap();
        let mut answers = self.answers().into_iter();
        let entered = answers.find_map(|answer| match answer {
            Payload::EnterSpaceResp(entered) => Some(entered),
            _ => None,
        });
        let entered = entered.expect("expected EnterSpaceResponse");
        assert_eq!(entered.rejection, None);
        entered.visit_id
    }

    fn frame(&self, payload: impl Into<Payload>) -> Frame {
        Frame {
            seq: 2,
            visit_id: self.visit_id,
            payload: payload.into(),
        }
    }

    /// Sends something, and returns its id if it waits.
    fn does(&self, payload: impl Into<Payload>) -> Option<u64> {
        self.does_until(payload, far_off())
    }

    /// The same, but it does not wait past the deadline.
    fn does_until(&self, payload: impl Into<Payload>, deadline: Instant) -> Option<u64> {
        let frame = self.frame(payload);
        let mut state = self.handler.state();
        state.receive(&self.adapter, frame, deadline).unwrap()
    }

    fn moves(&self, client_seq: u64, target: Transform) -> u64 {
        let intent = intent(client_seq, target);
        self.does(intent).expect("scripts decide about moves")
    }

    fn beats(&self) -> Payload {
        self.beats_with(7)
    }

    fn beats_with(&self, nonce: u64) -> Payload {
        let heartbeat = Heartbeat {
            nonce,
            sent_at_ms: 7,
        };
        self.handler.heartbeat_received(&self.adapter, 0, heartbeat);
        heartbeat.into()
    }

    fn is_undecided(&self, id: u64) -> bool {
        self.handler.state().undecided.contains_key(&id)
    }

    fn decided(&self, id: u64, verdict: Verdict) {
        self.handler.state().decided(id, verdict);
    }

    /// Everything sent to the adapter since the last call.
    fn answers(&mut self) -> Vec<Payload> {
        std::iter::from_fn(|| self.sent.try_recv())
            .map(|sent| sent.payload)
            .collect()
    }

    /// Everything sent to the adapter from now on, up to this many payloads.
    fn wait_for_answers(&mut self, count: usize) -> Vec<Payload> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut answers = Vec::new();
        while answers.len() < count {
            assert!(Instant::now() < deadline, "only {answers:?}");
            std::thread::sleep(Duration::from_millis(1));
            answers.extend(self.answers());
        }
        answers
    }

    /// Puts a lamp into the cantina that visitors can use from its middle.
    fn lamp(&self) -> SceneFrame {
        let lamp = SceneEntity {
            module_id: "lamps".into(),
            template_path: "object/tangible/shared_lamp.iff".into(),
            transform: Some(at(0.0, 0.0, 8.0)),
            asset_pack_id: ASSETS_CLASSIC_BASE_V1.into(),
            use_label: "Light".into(),
            ..Default::default()
        };
        let shown = self.handler.state().manager.show_entity(CANTINA, lamp);
        let (entity_id, _) = shown.unwrap();
        SceneFrame::Used(SceneEntityUsed { entity_id })
    }

    /// The ids of what scripts are asked about.
    fn asked(&self) -> Vec<u64> {
        self.handler.state().scripts[CANTINA].queue.decisions()
    }

    /// The names of all events for scripts so far.
    fn events(&self) -> Vec<String> {
        let events = self.handler.state().scripts[CANTINA].queue.events();
        events.into_iter().map(|(name, _)| name).collect()
    }
}

/// A deadline that no test gets to, however slowly it runs.
fn far_off() -> Instant {
    Instant::now() + Duration::from_secs(3600)
}

fn intent(client_seq: u64, target: Transform) -> MoveIntent {
    MoveIntent {
        client_seq,
        target: Some(target),
        speed: 5.0,
    }
}

fn acknowledged(seq: u64, transform: Transform) -> Payload {
    MoveAck {
        seq,
        transform: Some(transform),
    }
    .into()
}

#[test]
fn what_a_visitor_does_happens_in_order_whatever_is_decided_first() {
    let mut han = Visit::begin();
    // Out of reach until Han has made his first move.
    let uses = han.lamp();

    let there = at(0.0, 0.0, -0.5);
    let back = at(0.0, 0.0, -3.0);
    let first = han.moves(1, there);
    han.does(uses.clone());
    let second = han.moves(2, back);
    let heartbeat = han.beats();
    han.does(uses);

    // The second move is decided first, as can happen if both take too long.
    han.decided(second, Verdict::Proceed);
    assert_eq!(han.answers(), []);
    assert_eq!(han.events(), [""; 0]);
    han.decided(first, Verdict::Proceed);
    let mut answers = han.answers();
    let too_far = answers.pop().unwrap();
    assert!(matches!(too_far, Payload::ModuleFrame(_)), "{too_far:?}");
    let expected = [acknowledged(1, there), acknowledged(2, back), heartbeat];
    assert_eq!(answers, expected);
    assert_eq!(
        han.events(),
        ["visitor.moved", "object.used", "visitor.moved"]
    );
}

#[test]
fn scripts_are_asked_only_after_all_that_happened_before() {
    let mut han = Visit::begin();
    let uses = han.lamp();
    let first = han.moves(1, at(0.0, 0.0, -0.5));
    han.does(uses);
    let second = han.moves(2, at(0.0, 0.0, -3.0));
    assert_eq!(han.asked(), [first]);
    han.decided(first, Verdict::Proceed);
    assert_eq!(han.events(), ["visitor.moved", "object.used"]);
    assert_eq!(han.asked(), [first, second]);
    han.answers();
    han.decided(second, Verdict::Proceed);
    assert_eq!(han.answers(), [acknowledged(2, at(0.0, 0.0, -3.0))]);
    assert!(han.handler.state().undecided.is_empty());
    assert!(han.handler.state().backlogs.is_empty());
}

#[test]
fn a_decision_can_depend_on_what_the_visitor_did_right_before() {
    let handler = hosting_cantina();
    let script = "
        space.on('object.used', function(event) event.visitor.state.has_light = true end)
        space.decide('visitor.move', function(input)
            if input.visitor.state.has_light then return false end
        end)";
    let program = programs(&[("a", script)]);
    handler
        .run_scripts(CANTINA, program, Limits::default())
        .unwrap();
    let mut han = Visit::to(handler);
    let uses = han.lamp();
    let there = at(0.0, 0.0, -0.5);
    {
        // Scripts cannot decide about the first move before all of this has arrived.
        let mut state = han.handler.state();
        for frame in [
            han.frame(intent(1, there)),
            han.frame(uses),
            han.frame(intent(2, at(0.0, 0.0, -3.0))),
        ] {
            let waits = state.receive(&han.adapter, frame, far_off()).unwrap();
            assert!(waits.is_some());
        }
    }
    let correction = MoveCorrection {
        client_seq: 2,
        transform: Some(there),
        reason: MoveRejection::Blocked.into(),
        ack_seq: 2,
    };
    let answers = [acknowledged(1, there), correction.into()];
    assert_eq!(han.wait_for_answers(2), answers);
}

#[test]
fn timers_that_are_always_due_do_not_hold_up_anything_else() {
    let handler = hosting_cantina();
    let busy = "local function again() space.after(0, again) end again()";
    let decider = "
        local moves = 0
        space.on('visitor.moved', function() moves += 1 end)
        space.decide('visitor.move', function() return { x = moves / 10 } end)";
    let busy = ["b", "c", "d", "e", "f", "g", "h", "i"].map(|id| (id, busy));
    let packages = [&[("a", decider)], &busy[..]].concat();
    // None of them is ever stopped for what it uses.
    let limits = Limits {
        cpu_burst: Duration::from_secs(3600),
        ..Limits::default()
    };
    handler
        .run_scripts(CANTINA, programs(&packages), limits)
        .unwrap();
    let mut han = Visit::to(handler);
    for seq in 0..20 {
        han.moves(seq + 1, at(5.0, 0.0, -3.0));
        let answers = han.wait_for_answers(1);
        let [Payload::MoveCorrection(MoveCorrection {
            transform: Some(place),
            ..
        })] = &answers[..]
        else {
            panic!("{answers:?}");
        };
        // The decision takes in the event of the move before.
        assert_eq!(place.x, seq as f32 / 10.0);
    }
    han.handler.stop();
}

#[test]
fn a_heartbeat_waits_for_every_visitor_of_its_adapter() {
    let mut han = Visit::begin();
    let leia = han.enters("leia");
    han.answers();
    let of_han = han.moves(1, at(1.0, 0.0, -3.0));
    let frame = Frame {
        visit_id: leia,
        ..han.frame(intent(1, at(-1.0, 0.0, -3.0)))
    };
    let mut state = han.handler.state();
    let of_leia = state.receive(&han.adapter, frame, far_off()).unwrap();
    drop(state);
    let of_leia = of_leia.unwrap();
    let heartbeat = han.beats();
    han.decided(of_leia, Verdict::Proceed);
    assert!(!han.answers().contains(&heartbeat));
    han.decided(of_han, Verdict::Proceed);
    assert_eq!(han.answers().last(), Some(&heartbeat));
}

#[test]
fn a_flood_of_heartbeats_is_not_kept_waiting_and_loses_none() {
    let mut han = Visit::begin();
    let target = at(0.0, 0.0, -3.0);
    let first = han.moves(1, target);
    let second = han.moves(2, target);
    let most = MAX_ECHOES as u64;
    let mut expected = vec![acknowledged(1, target), acknowledged(2, target)];
    expected.extend((0..most).map(|nonce| han.beats_with(nonce)));
    assert_eq!(han.answers(), []);
    expected.push(han.beats_with(most));
    assert_eq!(han.answers(), expected);
    assert!(!han.is_undecided(first) && !han.is_undecided(second));
    let state = han.handler.state();
    assert!(state.backlogs.is_empty() && state.waiting.is_empty());
}

#[test]
fn what_waits_for_an_adapter_goes_with_it() {
    let mut han = Visit::begin();
    han.moves(1, at(1.0, 0.0, -3.0));
    han.moves(2, at(2.0, 0.0, -3.0));
    han.beats();
    han.handler.adapter_disconnected(&han.adapter);
    assert_eq!(han.answers(), []);
    let state = han.handler.state();
    assert!(state.backlogs.is_empty() && state.waiting.is_empty() && state.undecided.is_empty());
}

#[test]
fn a_heartbeat_waits_only_for_what_came_before_it() {
    let mut han = Visit::begin();
    let first = han.moves(1, at(1.0, 0.0, -3.0));
    let heartbeat = han.beats();
    han.moves(2, at(2.0, 0.0, -3.0));
    assert_eq!(han.answers(), []);
    han.decided(first, Verdict::Refuse);
    let correction = MoveCorrection {
        client_seq: 1,
        transform: Some(at(0.0, 0.0, -3.0)),
        reason: MoveRejection::Blocked.into(),
        ack_seq: 1,
    };
    assert_eq!(han.answers(), [correction.into(), heartbeat]);
}

#[test]
fn a_visitor_who_leaves_does_not_wait_and_does_nothing_more() {
    let mut han = Visit::begin();
    let moves = han.moves(1, at(1.0, 0.0, -3.0));
    let heartbeat = han.beats();
    han.does(LeaveSpace::default());
    assert_eq!(han.events(), ["visitor.left"]);
    assert_eq!(han.answers(), [heartbeat]);
    assert!(!han.is_undecided(moves));
    han.decided(moves, Verdict::Proceed);
    assert_eq!(han.answers(), []);
}

#[test]
fn scripts_are_not_waited_for_once_too_much_waits() {
    let mut han = Visit::begin();
    let target = at(0.0, 0.0, -3.0);
    let most = MAX_WAITING as u64;
    for seq in 1..=most {
        han.moves(seq, target);
    }
    assert_eq!(han.answers(), []);
    let last = han.moves(most + 1, target);
    let all: Vec<_> = (1..=most).map(|seq| acknowledged(seq, target)).collect();
    assert_eq!(han.answers(), all);
    han.decided(last, Verdict::Proceed);
    assert_eq!(han.answers(), [acknowledged(most + 1, target)]);
}

#[test]
fn a_decision_after_the_deadline_does_not_count() {
    let mut han = Visit::begin();
    let target = at(0.0, 0.0, -0.5);
    // Nothing else watches the time here.
    let deadline = Instant::now() + Duration::from_millis(200);
    let first = han.does_until(intent(1, target), deadline).unwrap();
    let second = han.does_until(intent(2, target), deadline).unwrap();
    let third = han.moves(3, target);
    assert_eq!(han.answers(), []);
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    han.decided(first, Verdict::Refuse);
    // Scripts are not asked any more about the second one, whose time is over as well.
    let late = [acknowledged(1, target), acknowledged(2, target)];
    assert_eq!(han.answers(), late);
    assert!(!han.is_undecided(second));
    assert_eq!(han.asked(), [first, third]);

    // Just as if the time was over on arrival.
    han.decided(third, Verdict::Proceed);
    han.answers();
    assert_eq!(han.does_until(intent(4, target), Instant::now()), None);
    assert_eq!(han.answers(), [acknowledged(4, target)]);
    assert_eq!(han.asked(), [first, third]);
}

#[test]
fn whichever_timeout_comes_first_lets_all_go_on_that_are_late() {
    let mut han = Visit::begin();
    let target = at(0.0, 0.0, -0.5);
    let deadline = Instant::now() + Duration::from_millis(200);
    let first = han.does_until(intent(1, target), deadline).unwrap();
    let second = han.does_until(intent(2, target), deadline).unwrap();
    let third = han.moves(3, target);
    let heartbeat = han.beats();
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    // Scripts have been asked about the first one, and its own timeout is still to come.
    assert_eq!(han.asked(), [first]);
    assert!(!han.handler.state().awaits_decision(second));
    let late = [acknowledged(1, target), acknowledged(2, target)];
    assert_eq!(han.answers(), late);
    assert!(!han.is_undecided(first) && !han.is_undecided(second));
    assert_eq!(han.asked(), [first, third]);

    // The timeout and the decision of the first one change nothing any more.
    assert!(!han.handler.state().awaits_decision(first));
    han.decided(first, Verdict::Refuse);
    assert_eq!(han.answers(), []);
    han.decided(third, Verdict::Proceed);
    assert_eq!(han.answers(), [acknowledged(3, target), heartbeat]);
}

#[test]
fn scripts_do_not_begin_to_decide_after_the_deadline() {
    let mut han = Visit::begin();
    let target = at(0.0, 0.0, -0.5);
    let deadline = Instant::now() + Duration::from_millis(200);
    let moves = han.does_until(intent(1, target), deadline).unwrap();
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    // This is what they look at first. The visitor does not wait for the timeout then.
    assert!(!han.handler.state().awaits_decision(moves));
    assert_eq!(han.answers(), [acknowledged(1, target)]);
}

#[tokio::test]
async fn the_time_for_a_decision_runs_from_the_arrival() {
    let mut han = Visit::begin();
    let target = at(0.0, 0.0, -0.5);
    let arrives = |han: &Visit, seq| {
        let frame = han.frame(intent(seq, target));
        han.handler.frame_received(&han.adapter, frame).unwrap();
        // The runtime is too busy to start with the timeout.
        std::thread::sleep(DECISION_TIME);
    };
    arrives(&han, 1);
    let [id] = han.asked()[..] else {
        panic!("scripts are asked once");
    };
    han.decided(id, Verdict::Refuse);
    assert_eq!(han.answers(), [acknowledged(1, target)]);

    arrives(&han, 2);
    let begun = Instant::now();
    let mut answers = han.answers();
    while answers.is_empty() {
        assert!(begun.elapsed() < DECISION_TIME / 2, "the time began anew");
        tokio::time::sleep(Duration::from_millis(1)).await;
        answers = han.answers();
    }
    assert_eq!(answers, [acknowledged(2, target)]);
}

#[test]
fn a_move_that_scripts_change_gets_a_single_answer_with_the_place_on_the_floor() {
    let mut han = Visit::begin();
    let change = |x: f64, y: f64| {
        let fields = [("x", x), ("y", y)];
        let fields = fields.map(|(name, value)| (name.to_owned(), Value::Number(value)));
        Verdict::Change(fields.into())
    };
    // The script wants a place slightly above the floor.
    let moves = han.moves(1, at(1.0, 0.0, -3.0));
    han.decided(moves, change(-1.0, 0.2));
    let correction = MoveCorrection {
        client_seq: 1,
        transform: Some(at(-1.0, 0.0, -3.0)),
        reason: MoveRejection::Blocked.into(),
        ack_seq: 1,
    };
    assert_eq!(han.answers(), [correction.into()]);

    // On the floor, this is just where the visitor wanted to go.
    let moves = han.moves(2, at(1.0, 0.0, -3.0));
    han.decided(moves, change(1.0, 0.2));
    assert_eq!(han.answers(), [acknowledged(2, at(1.0, 0.0, -3.0))]);
}

fn program(script: &str) -> Program {
    programs(&[("b", script)])
}

/// Packages with these ids and scripts, of which `a` decides about moves.
fn programs(packages: &[(&str, &str)]) -> Program {
    let packages = packages.iter().map(|(id, script)| {
        let decides = if *id == "a" { "'visitor.move'" } else { "" };
        let manifest = format!(
            "id = '{id}'\ndecides = [{decides}]
             attach = [{{ script = 'main.luau', to = 'space' }}]"
        );
        let files = [("module.toml", &*manifest), ("main.luau", script)];
        let files = files.map(|(path, text)| (path.to_owned(), text.to_owned()));
        Arc::new(Package::from_files(files.into()).unwrap())
    });
    Program::new(packages, &Default::default()).unwrap()
}

/// Whether a thread for scripts is left. Each refers to the state, and nothing else does so weakly.
fn runs_scripts(state: &Arc<Mutex<State>>) -> bool {
    Arc::weak_count(state) > 0
}

const TICKING: &str = "space.every(0.05, function() space.emit('tick') end)";

#[test]
fn of_several_attempts_to_run_the_scripts_of_a_space_one_succeeds() {
    let handler = hosting_cantina();
    // None of them is over before all have begun.
    let slow = "local begun = space.time() while space.time() - begun < 0.03 do end ";
    let program = program(&format!("{slow}{TICKING}"));
    let all_ready = Barrier::new(8);
    let started = std::thread::scope(|scope| {
        let attempts = [(); 8].map(|()| {
            scope.spawn(|| {
                all_ready.wait();
                handler.run_scripts(CANTINA, program.clone(), Limits::default())
            })
        });
        attempts.map(|attempt| attempt.join().unwrap())
    });
    for result in &started {
        assert!(
            matches!(result, Ok(()) | Err(ScriptsError::AlreadyRunning(_))),
            "{result:?}"
        );
    }
    assert_eq!(started.iter().filter(|result| result.is_ok()).count(), 1);
    assert_eq!(handler.state().scripts.len(), 1);
    assert!(runs_scripts(&handler.state));
    handler.stop();
    assert!(!runs_scripts(&handler.state));
}

#[test]
fn scripts_that_do_not_start_leave_their_place_to_others() {
    let handler = hosting_cantina();
    let run = |script: &str| handler.run_scripts(CANTINA, program(script), Limits::default());
    let failed = run("error('no luck today')");
    assert!(matches!(failed, Err(ScriptsError::Start(_))), "{failed:?}");
    assert!(!runs_scripts(&handler.state));
    run(TICKING).unwrap();
    handler.stop();
    let late = run(TICKING);
    assert!(matches!(late, Err(ScriptsError::Ended)), "{late:?}");
}

#[test]
fn a_failed_start_takes_up_no_room_in_the_scene() {
    let handler = hosting_cantina();
    // As many objects as a package can have.
    let fill = "
        local scene = require('sg.shared.capability.scene.v1')
        for _ = 1, 64 do
            scene.spawn{
                template = 'object/tangible/shared_lamp.iff',
                position = { cell = 1, x = 0, y = 0, z = -3 },
            }
        end ";
    let run = |script: &str| handler.run_scripts(CANTINA, program(script), Limits::default());
    for _ in 0..2 {
        let failed = run(&format!("{fill} error('no luck today')"));
        assert!(matches!(failed, Err(ScriptsError::Start(_))), "{failed:?}");
    }
    run(fill).unwrap();
    handler.stop();
}

#[tokio::test]
async fn scripts_end_with_the_gateway_even_if_someone_still_looks_at_it() {
    for shut_down in [true, false] {
        let handler = hosting_cantina();
        let reader = handler.occupancy_reader();
        handler
            .run_scripts(CANTINA, program(TICKING), Limits::default())
            .unwrap();
        let config = GatewayConfig::new(handler);
        let gateway = GatewayServer::bind("127.0.0.1:0", config).await.unwrap();
        assert!(runs_scripts(&reader.state));
        if shut_down {
            gateway.shutdown().await;
            assert!(!runs_scripts(&reader.state));
        } else {
            drop(gateway);
            let deadline = Instant::now() + Duration::from_secs(10);
            while runs_scripts(&reader.state) {
                assert!(Instant::now() < deadline, "the scripts still run");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
        assert_eq!(reader.read().len(), 1);
    }
}
