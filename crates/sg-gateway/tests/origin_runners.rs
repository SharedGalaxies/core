//! End-to-end integration tests for live TCP Origin Runners wired into `SpaceGatewayHandler`.

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufReader;
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sg_collision::{classic_cantina_collision, CollisionWorld};
use sg_gateway::{GatewayConfig, GatewayServer, RunnerEndpoint, SpaceGatewayHandler};
use sg_modules::{
    AssetPackRequirement, SpaceRequirements, ASSETS_CLASSIC_BASE_V1, SYS_GAMEPLAY_DISPLAY_V1,
    SYS_SCENE_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    CharacterShell, DisplayFrame, EnterSpaceRequest, Payload, SceneFrame, SceneNotice, StateShown,
    SuiButton, SuiOpen, SuiResponse, WireFormat,
};
use sg_runner::{
    read_message, write_message, Buff, Call, Catalog, CatalogSnapshot, Command, Effect, Engine,
    Invoke, Message, ProposedEffects, ShadowPatch, SymbolKind, SymbolRef, WindowStyle, Worker,
};
use sg_script::{Limits, Package, Program};
use sg_space::{
    SpaceConfig, SpaceManager, StubTokenIssuer, VisitTokenClaims, VisitTokenVerifier,
    DEFAULT_SPATIAL_CHAT_RANGE,
};
use support::{hello, start, TestAdapter};

const ARENA: &str = "runner-arena";
const RESTO: &str = "restoration";
const CORE3: &str = "core3";

fn issuer() -> StubTokenIssuer {
    StubTokenIssuer::from_seed([99; 32])
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn sample_catalog(origin: &str, variant: u32) -> Arc<CatalogSnapshot> {
    let mut cat = Catalog {
        origin_id: origin.into(),
        schema_version: sg_runner::CATALOG_SCHEMA_VERSION,
        ..Default::default()
    };
    if origin == RESTO {
        cat.buffs.insert(
            "ember_ward".into(),
            Buff {
                crc: 0x1111_2222 + variant,
                display_name: Some("Ember Ward".into()),
                ..Default::default()
            },
        );
        cat.commands.insert("ember_ward".into(), Command::default());
        cat.commands.insert("open_sui".into(), Command::default());
    } else {
        cat.buffs.insert(
            "MEDIC_STEADY_HAND".into(),
            Buff {
                crc: 0x3333_4444 + variant,
                display_name: Some("Steady Hand".into()),
                ..Default::default()
            },
        );
        cat.commands.insert("steady".into(), Command::default());
    }
    Arc::new(CatalogSnapshot::new(cat).unwrap())
}

fn arena_config() -> SpaceConfig {
    let sgcol = classic_cantina_collision().to_bytes().unwrap();
    SpaceConfig {
        space_id: ARENA.into(),
        scene_id: "classic/tatooine_cantina_s01".into(),
        scene: CollisionWorld::from_bytes(&sgcol).unwrap().into(),
        max_visitors: 10,
        spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
        requirements: SpaceRequirements::new(
            [SYS_SPATIAL_V1, SYS_GAMEPLAY_DISPLAY_V1, SYS_SCENE_V1],
            [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
        ),
        moderators: Default::default(),
    }
}

fn package(files: &[(&str, &str)]) -> Arc<Package> {
    let files = files
        .iter()
        .map(|(name, text)| ((*name).to_owned(), (*text).to_owned()));
    Arc::new(Package::from_files(files.collect()).unwrap())
}

fn claims(galaxy: &str, character: &str) -> VisitTokenClaims {
    VisitTokenClaims {
        origin_galaxy_id: galaxy.into(),
        canonical_character_id: character.into(),
        space_id: ARENA.into(),
        issued_at_unix: unix_now(),
        expires_at_unix: unix_now() + 300,
        ..Default::default()
    }
}

fn shell(galaxy: &str, character: &str, name: &str) -> CharacterShell {
    CharacterShell {
        canonical_character_id: character.into(),
        origin_galaxy_id: galaxy.into(),
        display_name: name.into(),
        species_template: "object/creature/player/shared_human_male.iff".into(),
        scale: 1.0,
        ..Default::default()
    }
}

struct MockEngine {
    origin: String,
    invokes: Arc<Mutex<Vec<String>>>,
    resyncs: Arc<Mutex<usize>>,
}

impl Engine for MockEngine {
    fn sync(&mut self, _patches: &[ShadowPatch]) {}

    fn resync(&mut self, _patches: &[ShadowPatch]) {
        *self.resyncs.lock().unwrap() += 1;
    }

    fn run(&mut self, invoke: &Invoke) -> ProposedEffects {
        let mut effects = Vec::new();
        match &invoke.call {
            Call::Command { command, .. } => {
                self.invokes.lock().unwrap().push(command.name.clone());
                if self.origin == RESTO && command.name == "ember_ward" {
                    effects.push(Effect::BuffApplied {
                        target: invoke.actor,
                        buff: SymbolRef {
                            origin: RESTO.into(),
                            kind: SymbolKind::Buffs,
                            name: "ember_ward".into(),
                            crc: 0x1111_2222,
                        },
                        seconds: 30.0,
                    });
                } else if self.origin == RESTO && command.name == "open_sui" {
                    effects.push(Effect::WindowOpened {
                        target: invoke.actor,
                        window: "choice-1".into(),
                        style: WindowStyle::List,
                        title: "Pick".into(),
                        prompt: "Choose one".into(),
                        items: vec!["Alpha".into(), "Beta".into()],
                        max_length: 0,
                        ok: "OK".into(),
                        cancel: "Cancel".into(),
                    });
                }
            }
            Call::SuiReply {
                window,
                confirmed,
                row,
                ..
            } => {
                self.invokes
                    .lock()
                    .unwrap()
                    .push(format!("sui:{window}:{confirmed}:{row:?}"));
                effects.push(Effect::Message {
                    target: invoke.actor,
                    text: format!("picked row {:?}", row),
                });
            }
            _ => {}
        }
        ProposedEffects {
            tx_id: invoke.tx_id,
            effects,
            ..ProposedEffects::default()
        }
    }

    fn commit(&mut self, _applied: &[Effect]) {}
    fn abort(&mut self) {}
}

struct MockRunner {
    addr: SocketAddr,
    invokes: Arc<Mutex<Vec<String>>>,
    resyncs: Arc<Mutex<usize>>,
    drop_next_invoke: Arc<Mutex<bool>>,
    stop: Arc<Mutex<bool>>,
}

impl MockRunner {
    fn spawn(catalog: Arc<CatalogSnapshot>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let invokes = Arc::new(Mutex::new(Vec::new()));
        let resyncs = Arc::new(Mutex::new(0usize));
        let drop_next_invoke = Arc::new(Mutex::new(false));
        let stop = Arc::new(Mutex::new(false));

        let invokes_bg = invokes.clone();
        let resyncs_bg = resyncs.clone();
        let drop_bg = drop_next_invoke.clone();
        let stop_bg = stop.clone();

        thread::spawn(move || {
            while !*stop_bg.lock().unwrap() {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let mut writer = stream.try_clone().unwrap();
                let mut reader = BufReader::new(stream);
                let mut worker = Worker::new(
                    MockEngine {
                        origin: catalog.origin_id.clone(),
                        invokes: invokes_bg.clone(),
                        resyncs: resyncs_bg.clone(),
                    },
                    catalog.clone(),
                    "test-rev",
                );
                while let Ok(Some(msg)) = read_message(&mut reader) {
                    let is_invoke = matches!(msg, Message::Invoke(_));
                    if is_invoke {
                        let mut flag = drop_bg.lock().unwrap();
                        if *flag {
                            *flag = false;
                            // Drop connection abruptly before answering to simulate a Runner crash.
                            break;
                        }
                    }
                    let (reply, status) = worker.handle(msg);
                    if let Some(reply) = reply {
                        if write_message(&mut writer, &reply).is_err() {
                            break;
                        }
                    }
                    if status.is_err() {
                        break;
                    }
                }
            }
        });

        Self {
            addr,
            invokes,
            resyncs,
            drop_next_invoke,
            stop,
        }
    }
}

impl Drop for MockRunner {
    fn drop(&mut self) {
        *self.stop.lock().unwrap() = true;
    }
}

fn adapter_hello(galaxy: &str) -> sg_proto::AdapterHello {
    let mut h = hello(galaxy);
    h.supports = vec![
        SYS_SPATIAL_V1.into(),
        SYS_GAMEPLAY_DISPLAY_V1.into(),
        SYS_SCENE_V1.into(),
    ];
    h
}

async fn wait_for_payload<F>(adapter: &mut TestAdapter, mut pred: F) -> Payload
where
    F: FnMut(&Payload) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "timed out waiting for expected gateway payload"
        );
        let env = tokio::time::timeout(left, adapter.receive())
            .await
            .expect("recv timed out");
        let payload = env.payload.unwrap();
        if pred(&payload) {
            return payload;
        }
    }
}

fn is_notice_matching(pred: impl Fn(&str) -> bool) -> impl FnMut(&Payload) -> bool {
    move |p: &Payload| match p {
        Payload::ModuleFrame(frame) => matches!(
            SceneFrame::decode(frame),
            Some(Ok(SceneFrame::Notice(SceneNotice { text, .. }))) if pred(&text)
        ),
        _ => false,
    }
}

#[tokio::test]
async fn gateway_wires_live_runners_transforms_sui_and_reconnect() {
    let resto_cat = sample_catalog(RESTO, 0);
    let core3_cat = sample_catalog(CORE3, 0);
    let resto_runner = MockRunner::spawn(resto_cat.clone());
    let core3_runner = MockRunner::spawn(core3_cat.clone());

    let script = package(&[
        (
            "module.toml",
            "id = 'community.test.server.script.arena.v1'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             restoration = ['buffs.ember_ward', 'commands.ember_ward', 'commands.open_sui']
             core3 = ['buffs.MEDIC_STEADY_HAND']",
        ),
        (
            "main.luau",
            "local scene = require('sg.shared.capability.scene.v1')
             local r = catalog.origin('restoration')
             local c = catalog.origin('core3')
             space.transform('presentation', { from = 'restoration', to = 'core3' }, function(effect)
                 if effect.kind == 'buff_applied' and effect.buff == r.buffs.ember_ward then
                     effect.buff = c.buffs.MEDIC_STEADY_HAND
                 end
             end)
             space.on('visitor.said', function(event)
                 if event.data.text == '!ward' then
                     space.invoke('restoration', {
                         actor = event.visitor,
                         kind = 'command',
                         command = r.commands.ember_ward,
                         args = '',
                     }, function(fx, err)
                         if fx then fx:commit() else scene.tell(event.visitor, 'err:' .. tostring(err)) end
                     end)
                 elseif event.data.text == '!sui' then
                     space.invoke('restoration', {
                         actor = event.visitor,
                         kind = 'command',
                         command = r.commands.open_sui,
                         args = '',
                     }, function(fx)
                         if fx then fx:commit() end
                     end)
                 end
             end)
             space.on('visitor.sui_reply', function(event)
                 if event.data.origin == 'restoration' then
                     space.invoke('restoration', {
                         actor = event.visitor,
                         kind = 'sui_reply',
                         window = event.data.window,
                         confirmed = event.data.confirmed,
                         row = event.data.row,
                         text = event.data.text or '',
                     }, function(fx)
                         if fx then fx:commit() end
                     end)
                 end
             end)
             space.on('runner.reconciled', function(event)
                 scene.tell(nil, 'reconciled:' .. event.data.origin)
             end)",
        ),
    ]);

    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(arena_config()).unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    handler.add_runner(RunnerEndpoint::live(
        resto_cat.clone(),
        resto_runner.addr.to_string(),
    ));
    handler.add_runner(RunnerEndpoint::live(
        core3_cat.clone(),
        core3_runner.addr.to_string(),
    ));
    let program = Program::new(vec![script], &BTreeMap::new()).unwrap();
    handler
        .run_scripts(ARENA, program, Limits::default())
        .unwrap();

    let server: GatewayServer = start(GatewayConfig::new(handler)).await;
    let mut resto = TestAdapter::open(server.local_addr(), WireFormat::Protobuf).await;
    resto.say_hello(adapter_hello(RESTO)).await;
    let mut core3 = TestAdapter::open(server.local_addr(), WireFormat::Json).await;
    core3.say_hello(adapter_hello(CORE3)).await;

    let enter = |galaxy: &str, ch: &str, name: &str| EnterSpaceRequest {
        visit_token: issuer().issue(&claims(galaxy, ch)),
        space_id: ARENA.into(),
        character_shell: Some(shell(galaxy, ch, name)),
        defer_ready: false,
        client_support: Some(sg_proto::ClientSupport {
            capabilities: vec![
                SYS_SPATIAL_V1.into(),
                SYS_GAMEPLAY_DISPLAY_V1.into(),
                SYS_SCENE_V1.into(),
            ],
            asset_packs: vec![sg_proto::AssetPackClaim {
                pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                catalog_hash: String::new(),
            }],
        }),
        ..Default::default()
    };
    resto.send(0, enter(RESTO, "han", "Han")).await;
    let Payload::EnterSpaceResp(resp) =
        wait_for_payload(&mut resto, |p| matches!(p, Payload::EnterSpaceResp(_))).await
    else {
        unreachable!();
    };
    assert!(resp.rejection.is_none(), "Han enter rejected: {resp:?}");
    let han = resp.visit_id;
    core3.send(0, enter(CORE3, "luke", "Luke")).await;
    let Payload::EnterSpaceResp(resp) =
        wait_for_payload(&mut core3, |p| matches!(p, Payload::EnterSpaceResp(_))).await
    else {
        unreachable!();
    };
    assert!(resp.rejection.is_none(), "Luke enter rejected: {resp:?}");
    let _luke = resp.visit_id;

    // 1. Live Runner invoke + cross-galaxy Presentation Transform (ember_ward -> MEDIC_STEADY_HAND)
    resto
        .send(
            han,
            sg_proto::SpatialChat {
                text: "!ward".into(),
                ..Default::default()
            },
        )
        .await;

    let resto_crc = resto_cat.buffs["ember_ward"].crc;
    let core3_crc = core3_cat.buffs["MEDIC_STEADY_HAND"].crc;

    let is_state = |expected_crc: u32| {
        move |p: &Payload| match p {
            Payload::ModuleFrame(frame) => matches!(
                DisplayFrame::decode(frame),
                Some(Ok(DisplayFrame::StateShown(StateShown { buff_crc, .. }))) if buff_crc == expected_crc
            ),
            _ => false,
        }
    };
    wait_for_payload(&mut resto, is_state(resto_crc)).await;
    wait_for_payload(&mut core3, is_state(core3_crc)).await;

    // 2. Live Runner SUI WindowOpened -> SuiResponse -> visitor.sui_reply -> Runner SuiReply -> Notice
    resto
        .send(
            han,
            sg_proto::SpatialChat {
                text: "!sui".into(),
                ..Default::default()
            },
        )
        .await;
    let Payload::SuiOpen(SuiOpen { sui_id, items, .. }) =
        wait_for_payload(&mut resto, |p| matches!(p, Payload::SuiOpen(_))).await
    else {
        unreachable!();
    };
    assert_eq!(items, vec!["Alpha", "Beta"]);
    resto
        .send(
            han,
            SuiResponse {
                sui_id,
                button: SuiButton::Ok as i32,
                selected_index: Some(1),
                input_text: String::new(),
            },
        )
        .await;
    wait_for_payload(
        &mut resto,
        is_notice_matching(|t| t.contains("picked row Some(1)")),
    )
    .await;

    // 3. Runner disconnects mid-Invoke -> script callback receives error -> auto-reconnects & reconciles!
    *resto_runner.drop_next_invoke.lock().unwrap() = true;
    resto
        .send(
            han,
            sg_proto::SpatialChat {
                text: "!ward".into(),
                ..Default::default()
            },
        )
        .await;
    wait_for_payload(&mut resto, is_notice_matching(|t| t.starts_with("err:"))).await;
    wait_for_payload(
        &mut resto,
        is_notice_matching(|t| t == "reconciled:restoration"),
    )
    .await;

    // Subsequent invoke after reconnect succeeds cleanly, which also confirms the Runner
    // processed the preceding `SyncShadow(resync: true)`.
    resto
        .send(
            han,
            sg_proto::SpatialChat {
                text: "!ward".into(),
                ..Default::default()
            },
        )
        .await;
    wait_for_payload(&mut resto, is_state(resto_crc)).await;
    assert!(*resto_runner.resyncs.lock().unwrap() >= 1);
    assert_eq!(
        resto_runner.invokes.lock().unwrap().len(),
        4,
        "expected ember_ward, open_sui, sui_reply, ember_ward"
    );

    server.shutdown().await;
}

#[tokio::test]
async fn coalesced_duplicate_handshake_triggers_protocol_reset() {
    use std::io::{Read, Write};

    let resto_cat = sample_catalog(RESTO, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(Mutex::new(0usize));
    let accepted_bg = accepted.clone();
    let first_closed_by_gateway = Arc::new(Mutex::new(false));
    let first_closed_bg = first_closed_by_gateway.clone();
    let cat_bg = resto_cat.clone();

    thread::spawn(move || {
        // First connection sends two coalesced Handshake lines in one TCP write, then keeps the
        // socket open until the gateway closes it due to the protocol violation.
        if let Ok((stream, _)) = listener.accept() {
            *accepted_bg.lock().unwrap() += 1;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            if let Ok(Some(Message::Handshake(h))) = read_message(&mut reader) {
                let mut reply = h;
                reply.catalog_digest = cat_bg.digest().to_owned();
                let mut line = serde_json::to_vec(&Message::Handshake(reply)).unwrap();
                line.push(b'\n');
                let mut doubled = line.clone();
                doubled.extend_from_slice(&line);
                let _ = writer.write_all(&doubled);
                let _ = writer.flush();
                let mut buf = [0u8; 64];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => {
                            *first_closed_bg.lock().unwrap() = true;
                            break;
                        }
                        Ok(_) => {}
                    }
                }
            }
        }
        // Second connection (after protocol error reset) answers cleanly so reconnect succeeds.
        if let Ok((stream, _)) = listener.accept() {
            *accepted_bg.lock().unwrap() += 1;
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            if let Ok(Some(Message::Handshake(h))) = read_message(&mut reader) {
                let mut reply = h;
                reply.catalog_digest = cat_bg.digest().to_owned();
                let _ = write_message(&mut writer, &Message::Handshake(reply));
                while let Ok(Some(_)) = read_message(&mut reader) {}
            }
        }
    });

    let script = package(&[
        (
            "module.toml",
            "id = 'community.test.server.script.coalesced.v1'
             attach = [{ script = 'main.luau', to = 'space' }]",
        ),
        ("main.luau", ""),
    ]);

    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(arena_config()).unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    handler.add_runner(RunnerEndpoint::live(resto_cat, addr.to_string()));
    let program = Program::new(vec![script], &BTreeMap::new()).unwrap();
    handler
        .run_scripts(ARENA, program, Limits::default())
        .unwrap();
    let server: GatewayServer = start(GatewayConfig::new(handler)).await;

    // Wait for the gateway itself to close the first connection on the coalesced second Handshake
    // and reconnect.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while (*accepted.lock().unwrap() < 2 || !*first_closed_by_gateway.lock().unwrap())
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        *first_closed_by_gateway.lock().unwrap(),
        "gateway did not close first connection after coalesced duplicate Handshake"
    );
    assert!(
        *accepted.lock().unwrap() >= 2,
        "coalesced duplicate Handshake did not trigger reconnect"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn gateway_shutdown_interrupts_stalled_reconnect_handshake_promptly() {
    use std::io::Write;

    let resto_cat = sample_catalog(RESTO, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stalled = Arc::new(Mutex::new(false));
    let stalled_bg = stalled.clone();
    let cat_bg = resto_cat.clone();

    thread::spawn(move || {
        // First connection succeeds Handshake, then closes immediately to trigger reconnect.
        if let Ok((stream, _)) = listener.accept() {
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            if let Ok(Some(Message::Handshake(h))) = read_message(&mut reader) {
                let mut reply = h;
                reply.catalog_digest = cat_bg.digest().to_owned();
                let _ = write_message(&mut writer, &Message::Handshake(reply));
            }
        }
        // Second connection accepts TCP, sends 1 partial byte, and stalls forever.
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.write_all(b"{");
            let _ = stream.flush();
            *stalled_bg.lock().unwrap() = true;
            thread::sleep(Duration::from_secs(10));
        }
    });

    let script = package(&[
        (
            "module.toml",
            "id = 'community.test.server.script.stall.v1'
             attach = [{ script = 'main.luau', to = 'space' }]",
        ),
        ("main.luau", ""),
    ]);

    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(arena_config()).unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    handler.add_runner(RunnerEndpoint::live(resto_cat, addr.to_string()));
    let program = Program::new(vec![script], &BTreeMap::new()).unwrap();
    handler
        .run_scripts(ARENA, program, Limits::default())
        .unwrap();
    let server: GatewayServer = start(GatewayConfig::new(handler)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !*stalled.lock().unwrap() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        *stalled.lock().unwrap(),
        "reconnector did not reach stalled peer"
    );

    let t0 = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "shutdown stalled for {:?} waiting on fragmented reconnect handshake",
        t0.elapsed()
    );
}

#[tokio::test]
async fn gateway_shutdown_interrupts_initial_dynamic_host_handshake() {
    use std::io::Write;

    let resto_cat = sample_catalog(RESTO, 0);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stalled = Arc::new(Mutex::new(false));
    let stalled_bg = stalled.clone();

    thread::spawn(move || {
        // Accept TCP, drip 1 byte, and stall forever during the initial Handshake.
        if let Ok((mut stream, _)) = listener.accept() {
            let _ = stream.write_all(b"{");
            let _ = stream.flush();
            *stalled_bg.lock().unwrap() = true;
            thread::sleep(Duration::from_secs(10));
        }
    });

    let manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    handler.add_runner(RunnerEndpoint::live(resto_cat, addr.to_string()));
    let control = handler.host_control();
    let server: GatewayServer = start(GatewayConfig::new(handler)).await;

    let script = package(&[
        (
            "module.toml",
            "id = 'community.test.server.script.dynstall.v1'
             attach = [{ script = 'main.luau', to = 'space' }]",
        ),
        ("main.luau", ""),
    ]);
    let program = Program::new(vec![script], &BTreeMap::new()).unwrap();
    let host_thread = thread::spawn(move || {
        control.host(
            arena_config(),
            sg_space::SpacePolicy::default(),
            program,
            Limits::default(),
        )
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !*stalled.lock().unwrap() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        *stalled.lock().unwrap(),
        "dynamic host did not reach stalled initial handshake"
    );

    let t0 = std::time::Instant::now();
    server.shutdown().await;
    let host_res = host_thread.join().unwrap();
    assert!(
        host_res.is_err(),
        "expected interrupted dynamic host to fail"
    );
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "shutdown stalled for {:?} waiting on initial dynamic host handshake",
        t0.elapsed()
    );
}

#[test]
fn gateway_refuses_space_startup_when_runner_catalog_digest_mismatches() {
    let resto_cat = sample_catalog(RESTO, 0);
    let wrong_cat = sample_catalog(RESTO, 1);
    let runner = MockRunner::spawn(wrong_cat);

    let script = package(&[
        (
            "module.toml",
            "id = 'community.test.server.script.mismatch.v1'
             attach = [{ script = 'main.luau', to = 'space' }]",
        ),
        ("main.luau", ""),
    ]);

    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(arena_config()).unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    handler.add_runner(RunnerEndpoint::live(resto_cat, runner.addr.to_string()));
    let program = Program::new(vec![script], &BTreeMap::new()).unwrap();
    let err = handler
        .run_scripts_with_runners(
            ARENA,
            program,
            Limits::default(),
            Some(BTreeSet::from([RESTO.to_owned()])),
        )
        .unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("catalog_digest") || msg.contains("closed before Handshake"),
        "unexpected error: {msg}"
    );
}

#[tokio::test]
#[ignore = "needs live Restoration + Core3 Origin Runners"]
async fn gateway_live_dual_runners_tcp() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let resto_dump = std::fs::read(var("SG_LIVE_RESTORATION_CATALOG")).unwrap();
    let core3_dump = std::fs::read(var("SG_LIVE_CORE3_CATALOG")).unwrap();
    let resto_cat = Arc::new(CatalogSnapshot::from_dump(&resto_dump).unwrap());
    let core3_cat = Arc::new(CatalogSnapshot::from_dump(&core3_dump).unwrap());
    let resto_id = resto_cat.origin_id.clone();
    let core3_id = core3_cat.origin_id.clone();

    let script = package(&[
        (
            "module.toml",
            "id = 'community.test.server.script.live_gateway.v1'
             attach = [{ script = 'main.luau', to = 'space' }]
             [catalog]
             swg-restoration = ['buffs.dessert_luilris_mushroom_pie', 'buffs.adrenalBoost']
             core3 = ['buffs.FOOD_DISH_TRAVEL_BISCUITS', 'commands.attack']",
        ),
        (
            "main.luau",
            r#"
            local resto_id, core3_id = 'swg-restoration', 'core3'
            local resto = catalog.origin(resto_id)
            local c3 = catalog.origin(core3_id)
            local display = require('sg.shared.capability.gameplay_display.v1')
            local scene = require('sg.shared.capability.scene.v1')

            local han, luke
            space.transform('effects', { from = resto_id }, function(effect)
                if effect.kind == 'buff_applied' and effect.buff == resto.buffs.dessert_luilris_mushroom_pie then
                    effect.seconds *= 2
                end
            end)
            space.transform('effects', { from = core3_id }, function(effect)
                if effect.kind == 'attribute_changed' then
                    if effect.attribute ~= 'health'
                        and effect.attribute ~= 'action'
                        and effect.attribute ~= 'mind' then
                        return false
                    end
                    if effect.amount < 0 then
                        effect.amount = math.ceil(effect.amount / 2)
                    end
                end
            end)
            space.transform('projection', { from = resto_id, to = core3_id }, function(effect)
                if effect.kind == 'buff_applied' and effect.buff == resto.buffs.dessert_luilris_mushroom_pie then
                    effect.buff = c3.buffs.FOOD_DISH_TRAVEL_BISCUITS
                elseif (effect.kind == 'buff_applied' or effect.kind == 'buff_removed')
                    and effect.buff == resto.buffs.adrenalBoost then
                    return false
                end
            end)
            space.transform('presentation', { from = resto_id, to = core3_id }, function(effect)
                if effect.kind == 'buff_applied' and effect.buff == resto.buffs.dessert_luilris_mushroom_pie then
                    effect.buff = c3.buffs.FOOD_DISH_TRAVEL_BISCUITS
                end
            end)

            space.on('visitor.entered', function(event)
                display.set_attribute(event.visitor, 'health', 1000, 1000)
                display.set_attribute(event.visitor, 'action', 1000, 1000)
                display.set_attribute(event.visitor, 'mind', 1000, 1000)
                if event.visitor.galaxy == resto_id then
                    han = event.visitor
                else
                    luke = event.visitor
                end
            end)

            space.on('visitor.said', function(event)
                if event.data.text == 'sg pie' then
                    space.invoke(resto_id, {
                        actor = han,
                        kind = 'custom',
                        name = 'script_call',
                        data = {
                            class = 'library.buff',
                            method = 'applyBuff',
                            signature = 'OOs',
                            args = { luke, han, 'dessert_luilris_mushroom_pie' },
                            returns = 'Z',
                            static = true,
                        },
                    }, function(fx, err)
                        if fx then fx:commit() else scene.tell(event.visitor, 'err:' .. tostring(err)) end
                    end)
                elseif event.data.text == 'sg adrenal' then
                    space.invoke(resto_id, {
                        actor = han,
                        kind = 'custom',
                        name = 'script_call',
                        data = {
                            class = 'library.buff',
                            method = 'applyBuff',
                            signature = 'OOs',
                            args = { han, han, 'adrenalBoost' },
                            returns = 'Z',
                            static = true,
                        },
                    }, function(fx, err)
                        if fx then fx:commit() else scene.tell(event.visitor, 'err:' .. tostring(err)) end
                    end)
                elseif event.data.text == 'sg attack' then
                    space.invoke(core3_id, {
                        actor = luke,
                        kind = 'command',
                        command = c3.commands.attack,
                        target = han,
                        args = '',
                    }, function(fx, err)
                        if fx then fx:commit() else scene.tell(event.visitor, 'err:' .. tostring(err)) end
                    end)
                end
            end)
            "#,
        ),
    ]);

    let mut manager = SpaceManager::new(VisitTokenVerifier::new([issuer().verifying_key()]));
    manager.host(arena_config()).unwrap();
    let handler = SpaceGatewayHandler::unauthenticated_for_tests(manager);
    handler.add_runner(RunnerEndpoint::live(
        resto_cat.clone(),
        var("SG_LIVE_RESTORATION_ADDR"),
    ));
    handler.add_runner(RunnerEndpoint::live(
        core3_cat.clone(),
        var("SG_LIVE_CORE3_ADDR"),
    ));
    let program = Program::new(vec![script], &BTreeMap::new()).unwrap();
    handler
        .run_scripts(ARENA, program, Limits::default())
        .unwrap();

    let server: GatewayServer = start(GatewayConfig::new(handler)).await;
    let mut resto = TestAdapter::open(server.local_addr(), WireFormat::Protobuf).await;
    resto.say_hello(adapter_hello(&resto_id)).await;
    let mut core3 = TestAdapter::open(server.local_addr(), WireFormat::Json).await;
    core3.say_hello(adapter_hello(&core3_id)).await;

    let enter = |galaxy: &str, ch: &str, name: &str| EnterSpaceRequest {
        visit_token: issuer().issue(&claims(galaxy, ch)),
        space_id: ARENA.into(),
        character_shell: Some(shell(galaxy, ch, name)),
        defer_ready: false,
        client_support: Some(sg_proto::ClientSupport {
            capabilities: vec![
                SYS_SPATIAL_V1.into(),
                SYS_GAMEPLAY_DISPLAY_V1.into(),
                SYS_SCENE_V1.into(),
            ],
            asset_packs: vec![sg_proto::AssetPackClaim {
                pack_id: ASSETS_CLASSIC_BASE_V1.into(),
                catalog_hash: String::new(),
            }],
        }),
        ..Default::default()
    };

    resto
        .send(0, Payload::EnterSpace(enter(&resto_id, "r-han", "Han")))
        .await;
    let han_id =
        match wait_for_payload(&mut resto, |p| matches!(p, Payload::EnterSpaceResp(_))).await {
            Payload::EnterSpaceResp(resp) => resp.visit_id,
            _ => unreachable!(),
        };
    core3
        .send(0, Payload::EnterSpace(enter(&core3_id, "c-luke", "Luke")))
        .await;
    let luke_id =
        match wait_for_payload(&mut core3, |p| matches!(p, Payload::EnterSpaceResp(_))).await {
            Payload::EnterSpaceResp(resp) => resp.visit_id,
            _ => unreachable!(),
        };

    // 1. Live Restoration Runner buff -> Luau 2x duration + presentation translation to Core3!
    let resto_pie_crc = resto_cat.buffs["dessert_luilris_mushroom_pie"].crc;
    let core3_biscuits_crc = core3_cat.buffs["FOOD_DISH_TRAVEL_BISCUITS"].crc;
    resto
        .send(
            han_id,
            Payload::SpatialChat(sg_proto::SpatialChat {
                text: "sg pie".into(),
                ..Default::default()
            }),
        )
        .await;
    let _ = wait_for_payload(&mut resto, |p| {
        matches!(
            p,
            Payload::ModuleFrame(frame)
                if matches!(
                    DisplayFrame::decode(frame),
                    Some(Ok(DisplayFrame::StateShown(StateShown { buff_crc, seconds, .. })))
                        if buff_crc == resto_pie_crc && (seconds - 1800.0).abs() < 5.0
                )
        )
    })
    .await;
    let _ = wait_for_payload(&mut core3, |p| {
        matches!(
            p,
            Payload::ModuleFrame(frame)
                if matches!(
                    DisplayFrame::decode(frame),
                    Some(Ok(DisplayFrame::StateShown(StateShown { buff_crc, seconds, .. })))
                        if buff_crc == core3_biscuits_crc && (seconds - 1800.0).abs() < 5.0
                )
        )
    })
    .await;
    eprintln!(
        "gateway-live buff: Restoration received {resto_pie_crc:#010x} (1800s), Core3 received translated {core3_biscuits_crc:#010x} (1800s)"
    );

    // 2. Live Core3 Runner attack -> Luau 50% damage -> live AttributesShown over WebSocket!
    // (Unarmed Core3 attacks roll SWG hit chance and target Health/Action/Mind pools.)
    let mut damaged = None;
    for _attempt in 0..10 {
        core3
            .send(
                luke_id,
                Payload::SpatialChat(sg_proto::SpatialChat {
                    text: "sg attack".into(),
                    ..Default::default()
                }),
            )
            .await;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(600);
        while tokio::time::Instant::now() < deadline {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let Ok(env) = tokio::time::timeout(left, resto.receive()).await else {
                break;
            };
            if let Some(Payload::ModuleFrame(frame)) = env.payload {
                if let Some(Ok(DisplayFrame::AttributesShown(shown))) = DisplayFrame::decode(&frame)
                {
                    if shown.visit_id == han_id {
                        if let Some(attr) = shown
                            .attributes
                            .iter()
                            .find(|a| a.current < 1000.0 && a.maximum == 1000.0)
                        {
                            damaged = Some((attr.name.clone(), attr.current));
                            break;
                        }
                    }
                }
            }
        }
        if damaged.is_some() {
            break;
        }
    }
    let (pool, hp_after) = damaged.expect("Core3 attack did not damage Restoration Han");
    eprintln!(
        "gateway-live combat: Core3 attack damaged Restoration Han {pool} 1000 -> {hp_after}"
    );

    // 3. Live Restoration-only buff -> native on Restoration, capability-firewalled on Core3 (crc=0)!
    let resto_adrenal_crc = resto_cat.buffs["adrenalBoost"].crc;
    resto
        .send(
            han_id,
            Payload::SpatialChat(sg_proto::SpatialChat {
                text: "sg adrenal".into(),
                ..Default::default()
            }),
        )
        .await;
    let _ = wait_for_payload(&mut resto, |p| {
        matches!(
            p,
            Payload::ModuleFrame(frame)
                if matches!(
                    DisplayFrame::decode(frame),
                    Some(Ok(DisplayFrame::StateShown(StateShown { buff_crc, .. })))
                        if buff_crc == resto_adrenal_crc
                )
        )
    })
    .await;
    let _ = wait_for_payload(&mut core3, |p| {
        matches!(
            p,
            Payload::ModuleFrame(frame)
                if matches!(
                    DisplayFrame::decode(frame),
                    Some(Ok(DisplayFrame::StateShown(StateShown { buff_crc, label, .. })))
                        if buff_crc == 0 && label.contains("adrenal")
                )
        )
    })
    .await;
    eprintln!(
        "gateway-live firewall: Restoration received adrenalBoost {resto_adrenal_crc:#010x}; Core3 received scrubbed buff_crc=0 (zero unknown CRCs)"
    );

    drop(resto);
    drop(core3);
    let t0 = std::time::Instant::now();
    server.shutdown().await;
    assert!(
        t0.elapsed() < Duration::from_secs(2),
        "gateway shutdown took {:?}",
        t0.elapsed()
    );
    eprintln!("GATEWAY LIVE DUAL-RUNNER PROOF OK");
}
