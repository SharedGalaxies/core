use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use sg_adapter_common::client::{AdapterClientConfig, ClientError, SgAdapterClient};
use sg_adapter_common::entry::{
    CharacterLifecycleState, EntryController, EntryMode, EntryRequest, ExitReason,
    InWorldGuardState, ReturnCheckpoint,
};
use sg_proto::{
    CharacterShell, CoreWelcome, EnterSpaceRequest, EnterSpaceResponse, ErrorCode, ErrorResponse,
    EventKind, EventKinds, Heartbeat, Payload, SgEnvelope, SpaceNotification, SpatialChat,
    Transform, VisitorKicked, WireFormat,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_tungstenite::accept_hdr_async;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::{self, Message};

async fn encode_ws(format: WireFormat, env: &SgEnvelope) -> Message {
    let bytes = format.encode(env).unwrap();
    match format {
        WireFormat::Protobuf => Message::Binary(bytes),
        WireFormat::Json => Message::Text(String::from_utf8(bytes).unwrap()),
    }
}

fn decode_ws(format: WireFormat, msg: Message) -> SgEnvelope {
    match (format, msg) {
        (WireFormat::Protobuf, Message::Binary(bytes)) => format.decode(&bytes).unwrap(),
        (WireFormat::Json, Message::Text(text)) => format.decode(text.as_bytes()).unwrap(),
        other => panic!("unexpected ws message for {format:?}: {other:?}"),
    }
}

async fn spawn_mock_core<F, Fut>(handler: F) -> SocketAddr
where
    F: FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>, WireFormat) -> Fut
        + Send
        + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let mut format = WireFormat::Protobuf;
        #[allow(clippy::result_large_err)]
        let ws = accept_hdr_async(tcp, |req: &Request, resp: Response| {
            let query = req.uri().query().unwrap_or_default();
            if query.split('&').any(|p| p == "format=json") {
                format = WireFormat::Json;
            }
            Ok(resp)
        })
        .await
        .unwrap();
        handler(ws, format).await;
    });
    addr
}

#[tokio::test]
async fn client_handshake_visit_tracking_and_kill_switch_protobuf() {
    let clean_close_seen = Arc::new(AtomicBool::new(false));
    let clean_close_seen_server = clean_close_seen.clone();
    let (done_tx, done_rx) = oneshot::channel();

    let addr = spawn_mock_core(move |mut ws, format| async move {
        assert_eq!(format, WireFormat::Protobuf);

        // 1. Expect AdapterHello
        let hello = decode_ws(format, ws.next().await.unwrap().unwrap());
        assert_eq!(hello.seq, 1);
        assert_eq!(hello.visit_id, 0);
        let Some(Payload::AdapterHello(h)) = hello.payload else {
            panic!("expected AdapterHello");
        };
        assert_eq!(h.origin_galaxy_id, "restoration");
        assert_eq!(h.adapter_name, "resto-edge");
        assert_eq!(h.auth_token, "adapter-token");

        // 2. Send CoreWelcome
        let welcome = SgEnvelope::new(
            1,
            0,
            CoreWelcome {
                core_version: "0.1.0-test".into(),
                heartbeat_interval_ms: 5_000,
                idle_timeout_ms: 15_000,
                max_frame_bytes: 64 * 1024,
            },
        );
        ws.send(encode_ws(format, &welcome).await).await.unwrap();

        // 3. Echo Heartbeat
        let hb = decode_ws(format, ws.next().await.unwrap().unwrap());
        let Some(Payload::Heartbeat(ping)) = hb.payload else {
            panic!("expected Heartbeat");
        };
        ws.send(encode_ws(format, &SgEnvelope::new(2, 0, ping)).await)
            .await
            .unwrap();

        // 4. Accept EnterSpaceRequest -> mint visit_id 77
        let enter = decode_ws(format, ws.next().await.unwrap().unwrap());
        let Some(Payload::EnterSpace(req)) = enter.payload else {
            panic!("expected EnterSpaceRequest");
        };
        assert_eq!(req.space_id, "cantina-mos-eisley");
        let resp = SgEnvelope::new(
            3,
            0,
            EnterSpaceResponse {
                request_seq: enter.seq,
                space_id: req.space_id,
                rejection: None,
                visit_id: 77,
                transform: Some(Transform {
                    cell_id: 1,
                    x: 1.0,
                    y: 0.0,
                    z: 2.0,
                    yaw: 0.0,
                }),
                visitors: vec![],
                asset_packs: vec!["sg.shared.assets.classic_base.v1".into()],
                ..Default::default()
            },
        );
        ws.send(encode_ws(format, &resp).await).await.unwrap();

        // 5. Expect SpatialChat for visit 77
        let chat = decode_ws(format, ws.next().await.unwrap().unwrap());
        assert_eq!(chat.visit_id, 77);
        let Some(Payload::SpatialChat(c)) = chat.payload else {
            panic!("expected SpatialChat");
        };
        assert_eq!(c.text, "Hello cantina!");

        // 6. Expect clean WebSocket Close from Origin kill-switch
        while let Some(Ok(frame)) = ws.next().await {
            if let Message::Close(Some(cf)) = frame {
                if cf.reason == "origin kill-switch" {
                    clean_close_seen_server.store(true, Ordering::Release);
                }
                break;
            }
        }
        let _ = done_tx.send(());
    })
    .await;

    let mut client = SgAdapterClient::connect(AdapterClientConfig::new(
        format!("ws://{addr}"),
        "restoration",
        "resto-edge",
        "adapter-token",
    ))
    .await
    .unwrap();

    assert!(client.is_connected());
    assert_eq!(client.welcome().core_version, "0.1.0-test");
    assert_eq!(client.wire_format(), WireFormat::Protobuf);

    // Heartbeat round-trip
    client.send_heartbeat(99, 123_456).await.unwrap();
    let hb_reply = client.recv().await.unwrap().unwrap();
    assert_eq!(
        hb_reply.payload,
        Some(Payload::Heartbeat(Heartbeat {
            nonce: 99,
            sent_at_ms: 123_456,
        }))
    );

    // Park character with EntryController and enter Shared Space
    let mut entry = EntryController::new();
    let cp = ReturnCheckpoint::indoor(
        "tatooine",
        10,
        [1.0, 2.0, 3.0],
        [3480.25, 6.75, -4790.5],
        0.25,
    );
    entry
        .begin_entry(EntryRequest {
            canonical_character_id: "resto:ch_77".into(),
            space_id: "cantina-mos-eisley".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp.clone(),
            }),
        })
        .unwrap();

    client
        .enter_space(EnterSpaceRequest {
            space_id: "cantina-mos-eisley".into(),
            visit_token: "stub-token".into(),
            character_shell: Some(CharacterShell {
                canonical_character_id: "resto:ch_77".into(),
                origin_galaxy_id: "restoration".into(),
                display_name: "ornj".into(),
                ..Default::default()
            }),
            ..Default::default()
        })
        .await
        .unwrap();

    let enter_resp = client.recv().await.unwrap().unwrap();
    let Some(Payload::EnterSpaceResp(resp)) = enter_resp.payload else {
        panic!("expected EnterSpaceResp");
    };
    assert_eq!(resp.visit_id, 77);
    entry.confirm_visit("resto:ch_77", resp.visit_id).unwrap();

    // Active visit is tracked automatically by SgAdapterClient.
    let active = client.active_visits();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].visit_id, 77);
    assert_eq!(active[0].space_id, "cantina-mos-eisley");

    // Send spatial chat
    client
        .send_payload(
            77,
            SpatialChat {
                text: "Hello cantina!".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Trigger local Origin kill-switch -> clean close + full EntryController restore!
    let (report, restore_actions) = client.disconnect_all_with_entry(&mut entry).await;
    assert!(report.clean_close_sent);
    assert_eq!(report.terminated_visits.len(), 1);
    assert_eq!(report.terminated_visits[0].visit_id, 77);
    assert!(!client.is_connected());
    assert!(client.active_visits().is_empty());

    assert_eq!(restore_actions.len(), 1);
    assert_eq!(restore_actions[0].reason, ExitReason::OriginKillSwitch);
    assert_eq!(restore_actions[0].restore_checkpoint, Some(cp));
    assert_eq!(
        entry.state("resto:ch_77"),
        CharacterLifecycleState::AtOrigin
    );

    // Subsequent sends must fail cleanly with Disconnected.
    assert!(matches!(
        client.send_heartbeat(100, 0).await,
        Err(ClientError::Disconnected)
    ));

    tokio::time::timeout(Duration::from_secs(2), done_rx)
        .await
        .unwrap()
        .unwrap();
    assert!(clean_close_seen.load(Ordering::Acquire));
}

#[tokio::test]
async fn client_json_mode_handles_kick_and_core_crash_recovery() {
    let addr = spawn_mock_core(move |mut ws, format| async move {
        assert_eq!(format, WireFormat::Json);

        let _hello = decode_ws(format, ws.next().await.unwrap().unwrap());
        let welcome = SgEnvelope::new(
            1,
            0,
            CoreWelcome {
                core_version: "0.1.0-json".into(),
                heartbeat_interval_ms: 5_000,
                idle_timeout_ms: 15_000,
                max_frame_bytes: 512,
            },
        );
        ws.send(encode_ws(format, &welcome).await).await.unwrap();

        // Admit two visits (201 and 202)
        for visit_id in [201u64, 202u64] {
            let enter = decode_ws(format, ws.next().await.unwrap().unwrap());
            let resp = SgEnvelope::new(
                visit_id,
                0,
                EnterSpaceResponse {
                    request_seq: enter.seq,
                    space_id: "cantina".into(),
                    rejection: None,
                    visit_id,
                    ..Default::default()
                },
            );
            ws.send(encode_ws(format, &resp).await).await.unwrap();
        }

        // Kick visit 201
        let kick = SgEnvelope::new(
            300,
            201,
            VisitorKicked {
                reason: "rule violation".into(),
                banned_from_space: false,
            },
        );
        ws.send(encode_ws(format, &kick).await).await.unwrap();

        // Simulate abrupt Shared Core crash while visit 202 is still active!
        drop(ws);
    })
    .await;

    let mut client = SgAdapterClient::connect(
        AdapterClientConfig::new(
            format!("ws://{addr}/gateway"),
            "swg-source",
            "source-edge",
            "adapter-token",
        )
        .with_wire_format(WireFormat::Json),
    )
    .await
    .unwrap();
    assert_eq!(client.wire_format(), WireFormat::Json);

    // Oversized frame exceeding max_frame_bytes (512) is rejected before sending.
    let err = client
        .send_payload(
            0,
            SpatialChat {
                text: "x".repeat(600),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ClientError::FrameTooLarge { max: 512, .. }));

    let mut entry = EntryController::new();
    let cp_202 = ReturnCheckpoint::indoor(
        "tatooine",
        5,
        [10.0, 0.0, 20.0],
        [3480.25, 6.75, -4790.5],
        3.14,
    );

    entry
        .begin_entry(EntryRequest {
            canonical_character_id: "src:201".into(),
            space_id: "cantina".into(),
            mode: EntryMode::CharacterSelect,
            in_world: None,
        })
        .unwrap();
    entry
        .begin_entry(EntryRequest {
            canonical_character_id: "src:202".into(),
            space_id: "cantina".into(),
            mode: EntryMode::InWorldAddon,
            in_world: Some(InWorldGuardState {
                in_combat: false,
                in_trade: false,
                checkpoint: cp_202.clone(),
            }),
        })
        .unwrap();

    for id in ["src:201", "src:202"] {
        client
            .enter_space(EnterSpaceRequest {
                space_id: "cantina".into(),
                visit_token: "tok".into(),
                character_shell: Some(CharacterShell {
                    canonical_character_id: id.into(),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        let resp = client.recv().await.unwrap().unwrap();
        let Some(Payload::EnterSpaceResp(r)) = resp.payload else {
            panic!("expected EnterSpaceResp");
        };
        entry.confirm_visit(id, r.visit_id).unwrap();
    }
    assert_eq!(client.active_visits().len(), 2);

    // Receive VisitorKicked for 201 -> automatically removed from active_visits.
    let kick_env = client.recv().await.unwrap().unwrap();
    assert_eq!(kick_env.visit_id, 201);
    let Some(Payload::VisitorKicked(kicked)) = kick_env.payload else {
        panic!("expected VisitorKicked");
    };
    assert_eq!(client.active_visits().len(), 1);
    assert_eq!(client.active_visits()[0].visit_id, 202);
    let kick_action = entry.handle_visitor_kicked(201, &kicked).unwrap();
    assert_eq!(kick_action.restore_checkpoint, None);

    // Next recv observes abrupt Shared Core disconnect (either Ok(None) or WebSocket error).
    let next = client.recv().await;
    assert!(matches!(next, Ok(None) | Err(ClientError::WebSocket(_))));

    let (orphaned_visits, restore_actions) = client.handle_upstream_disconnect(&mut entry);
    assert_eq!(orphaned_visits.len(), 1);
    assert_eq!(orphaned_visits[0].visit_id, 202);
    assert_eq!(restore_actions.len(), 1);
    assert_eq!(restore_actions[0].reason, ExitReason::CoreDisconnected);
    assert_eq!(restore_actions[0].restore_checkpoint, Some(cp_202));
    assert_eq!(entry.active_count(), 0);
}

#[tokio::test]
async fn client_surfaces_handshake_rejection_from_shared_core() {
    let addr = spawn_mock_core(move |mut ws, format| async move {
        let hello = decode_ws(format, ws.next().await.unwrap().unwrap());
        let err = SgEnvelope::new(
            1,
            0,
            ErrorResponse::new(
                ErrorCode::DuplicateOriginGalaxy,
                "Origin Galaxy `restoration` is already connected",
            )
            .in_reply_to(hello.seq),
        );
        ws.send(encode_ws(format, &err).await).await.unwrap();
    })
    .await;

    let result = SgAdapterClient::connect(AdapterClientConfig::new(
        format!("ws://{addr}"),
        "restoration",
        "resto-dup",
        "adapter-token",
    ))
    .await;

    match result {
        Err(ClientError::HandshakeRejected(err)) => {
            assert_eq!(err.code, ErrorCode::DuplicateOriginGalaxy as i32);
            assert!(err.message.contains("already connected"));
        }
        Ok(_) => panic!("expected HandshakeRejected, got Ok"),
        Err(other) => panic!("expected HandshakeRejected, got {other:?}"),
    }
}

/// A Shared Core that completes the handshake and never reads again.
async fn spawn_stalled_core() -> SocketAddr {
    spawn_mock_core(move |mut ws, format| async move {
        let _hello = ws.next().await;
        let welcome = SgEnvelope::new(
            1,
            0,
            CoreWelcome {
                core_version: "0.1.0-stalled".into(),
                heartbeat_interval_ms: 5_000,
                idle_timeout_ms: 15_000,
                max_frame_bytes: u32::MAX,
            },
        );
        ws.send(encode_ws(format, &welcome).await).await.unwrap();
        std::future::pending::<()>().await;
        drop(ws);
    })
    .await
}

/// More than the socket buffers of both ends hold.
fn huge_frame() -> SpatialChat {
    SpatialChat {
        text: "x".repeat(64 * 1024 * 1024),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_stalled_core_fails_sends_in_bounded_time() {
    let send_timeout = Duration::from_millis(200);
    let addr = spawn_stalled_core().await;
    let config = AdapterClientConfig::new(format!("ws://{addr}"), "restoration", "resto", "token")
        .with_send_timeout(send_timeout);
    let mut client = SgAdapterClient::connect(config).await.unwrap();
    client.register_visit(77, "cantina");

    let start = Instant::now();
    let result = client.send_payload(77, huge_frame()).await;
    assert!(matches!(result, Err(ClientError::SendTimeout(limit)) if limit == send_timeout));
    assert!(start.elapsed() < Duration::from_secs(2));

    // The connection counts as lost at once, for senders and for the receiver.
    let start = Instant::now();
    assert!(!client.is_connected());
    assert!(matches!(
        client.send_heartbeat(1, 0).await,
        Err(ClientError::Disconnected)
    ));
    assert_eq!(client.recv().await.unwrap(), None);
    let report = client.disconnect_all().await;
    assert_eq!(report.terminated_visits.len(), 1);
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn a_send_that_is_abandoned_and_retried_still_times_out() {
    let send_timeout = Duration::from_millis(200);
    let addr = spawn_stalled_core().await;
    let config = AdapterClientConfig::new(format!("ws://{addr}"), "restoration", "resto", "token")
        .with_send_timeout(send_timeout);
    let client = SgAdapterClient::connect(config).await.unwrap();

    // An event loop drops the pending send every time something else happens.
    let mut payload = huge_frame();
    let start = Instant::now();
    let failure = loop {
        assert!(start.elapsed() < Duration::from_secs(5), "never times out");
        let send = client.send_payload(0, std::mem::take(&mut payload));
        if let Ok(result) = tokio::time::timeout(Duration::from_millis(20), send).await {
            break result.unwrap_err();
        }
    };
    assert!(matches!(failure, ClientError::SendTimeout(_)), "{failure}");
}

#[tokio::test]
async fn the_kill_switch_does_not_wait_for_a_stalled_core() {
    let addr = spawn_stalled_core().await;
    let config = AdapterClientConfig::new(format!("ws://{addr}"), "restoration", "resto", "token")
        .with_send_timeout(Duration::from_secs(60))
        .with_close_timeout(Duration::from_millis(200));
    let mut client = SgAdapterClient::connect(config).await.unwrap();
    client.register_visit(77, "cantina");
    // Fills the socket buffers. The connection still counts as healthy.
    let send = client.send_payload(77, huge_frame());
    let blocked = tokio::time::timeout(Duration::from_millis(100), send).await;
    assert!(blocked.is_err());
    assert!(client.is_connected());

    let start = Instant::now();
    let report = client.disconnect_all().await;
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(!report.clean_close_sent);
    assert_eq!(report.terminated_visits.len(), 1);
    assert!(!client.is_connected());
}

#[tokio::test]
async fn only_capabilities_with_a_handler_may_be_declared() {
    use sg_modules::{SYS_EVENTS_V1, SYS_SPATIAL_V1};

    // Nothing listens here, so getting that far would be another error.
    let config = || AdapterClientConfig::new("ws://127.0.0.1:1", "restoration", "resto", "token");
    for declared in [
        vec![
            "sg.shared.capability.spatial.v1",
            "sg.shared.capability.entertain.v1",
        ],
        vec!["sg.shared.capability.entertain.v1"],
    ] {
        let result = SgAdapterClient::connect(config().with_support(declared)).await;
        let Err(ClientError::Unhandled(capability)) = result else {
            panic!("a capability without a handler was accepted");
        };
        assert_eq!(capability, "sg.shared.capability.entertain.v1");
    }

    let handled = config().with_handler("sg.shared.capability.entertain.v1");
    assert_eq!(
        handled.supports,
        [
            "sg.shared.capability.spatial.v1",
            "sg.shared.capability.entertain.v1"
        ]
    );
    assert!(handled.check_support().is_ok());
    assert!(config().check_support().is_ok());

    // Neither order loses a handler, and what had none is replaced.
    let support = [SYS_SPATIAL_V1, "restoration.server.script.combat.v1"];
    let first = config()
        .with_support(["restoration.server.script.dance.v1"])
        .with_handler(SYS_EVENTS_V1)
        .with_handler(SYS_SPATIAL_V1)
        .with_support(support);
    let last = config().with_support(support).with_handler(SYS_EVENTS_V1);
    assert_eq!(first.supports, [&support[..], &[SYS_EVENTS_V1]].concat());
    assert_eq!(first.supports, last.supports);
    assert_eq!(first.handled, last.handled);
    let twice = config().with_handler(SYS_EVENTS_V1);
    let twice = twice.with_support([SYS_EVENTS_V1, SYS_SPATIAL_V1]);
    assert_eq!(twice.supports, [SYS_EVENTS_V1, SYS_SPATIAL_V1]);
}

#[test]
fn the_adapter_token_stays_out_of_debug_output() {
    let config = AdapterClientConfig::new("ws://core", "restoration", "resto", "s3cret-token");
    assert!(!format!("{config:?}").contains("s3cret"));
    assert_eq!(config.auth_token.as_str(), "s3cret-token");
}

#[tokio::test]
async fn tokens_do_not_leave_the_host_in_plaintext() {
    let config = |url: &str| AdapterClientConfig::new(url, "restoration", "resto", "token");
    for (url, host) in [
        ("ws://example.com:9000", "example.com"),
        ("ws://10.0.0.5:7700", "10.0.0.5"),
        ("ws://0.0.0.0:7700", "0.0.0.0"),
        ("ws://[2001:db8::1]:7700", "[2001:db8::1]"),
        ("ws://127.0.0.1.example.com", "127.0.0.1.example.com"),
        ("ws://localhost@example.com", "example.com"),
    ] {
        // Without a name to look up or a peer to wait for, the refusal is immediate.
        let connect = SgAdapterClient::connect(config(url).with_handshake_timeout(Duration::ZERO));
        match connect.await.err() {
            Some(ClientError::PlaintextRefused(refused)) => assert_eq!(refused, host),
            other => panic!("{url}: {other:?}"),
        }
    }
    // Nothing listens on port 1, but these are allowed to find out.
    let remote = config("ws://0.0.0.0:1").with_non_loopback_plaintext(true);
    let local = ["ws://127.0.0.1:1", "ws://[::1]:1", "ws://LocalHost:1"].map(config);
    for config in local.into_iter().chain([remote]) {
        let url = config.url.clone();
        let error = SgAdapterClient::connect(config).await.err();
        assert!(
            matches!(error, Some(ClientError::WebSocket(_))),
            "{url}: {error:?}"
        );
    }
}

#[tokio::test]
async fn a_wss_url_is_dialed_with_tls() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("wss://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut record = [0; 2];
        tcp.read_exact(&mut record).await.unwrap();
        record
    });
    let config = AdapterClientConfig::new(url, "restoration", "resto", "token");
    let error = SgAdapterClient::connect(config).await.err();
    // The server hangs up, which is not a refusal to speak TLS.
    assert!(
        matches!(&error, Some(ClientError::WebSocket(e)) if !matches!(e, tungstenite::Error::Url(_))),
        "{error:?}"
    );
    const TLS_HANDSHAKE: [u8; 2] = [0x16, 0x03];
    assert_eq!(server.await.unwrap(), TLS_HANDSHAKE);
}

#[tokio::test]
async fn only_notifications_that_the_galaxy_agreed_to_come_out_of_the_client() {
    fn told(name: &str, facts: &[(&str, &str)]) -> Payload {
        let facts = facts.iter().map(|&(name, fact)| (name.into(), fact.into()));
        Payload::SpaceNotification(SpaceNotification {
            space_id: "arena".into(),
            canonical_character_id: "han".into(),
            module_id: "sg.server.script.duels.v1".into(),
            name: name.into(),
            occurred_at_unix: 5,
            facts: facts.collect(),
        })
    }

    for format in [WireFormat::Protobuf, WireFormat::Json] {
        for agreed in [true, false] {
            let addr = spawn_mock_core(move |mut ws, format| async move {
                decode_ws(format, ws.next().await.unwrap().unwrap());
                let sent = [
                    Payload::CoreWelcome(CoreWelcome {
                        max_frame_bytes: 64 * 1024,
                        ..Default::default()
                    }),
                    told("grant.credits", &[("credits", "5000")]),
                    told("round.finished", &[("credits", "5000")]),
                    told("round.finished", &[("place", "1"), ("credits", "5000")]),
                    told("round.finished", &[("place", "grant.credits")]),
                    told("round.finished", &[("place", "1"), ("coin", "5000")]),
                    told(
                        "round.finished",
                        &[("place", "1"), ("command", "player.kill")],
                    ),
                    told("round.finished", &[("place", "player.kill")]),
                    told("round.finished", &[("place", "9")]),
                    told("round.finished", &[]),
                    told("round.started", &[("place", "1")]),
                    told("round.finished", &[("place", "1")]),
                    Payload::Heartbeat(Heartbeat::default()),
                ];
                for (seq, payload) in (1..).zip(sent) {
                    let envelope = SgEnvelope::new(seq, 0, payload);
                    ws.send(encode_ws(format, &envelope).await).await.unwrap();
                }
                while let Some(Ok(_)) = ws.next().await {}
            })
            .await;

            let mut kinds = EventKinds::default();
            if agreed {
                let finished = EventKind::new("round.finished").number("place", 8);
                kinds
                    .declare("sg.server.script.duels.v1", [finished])
                    .unwrap();
            }
            let config = AdapterClientConfig::new(
                format!("ws://{addr}/v1/adapter"),
                "home",
                "edge",
                "token",
            )
            .with_wire_format(format)
            .with_event_kinds(kinds);
            let mut client = SgAdapterClient::connect(config).await.unwrap();
            if agreed {
                let heard = client.recv().await.unwrap().unwrap().payload.unwrap();
                assert_eq!(
                    heard,
                    told("round.finished", &[("place", "1")]),
                    "{format:?}"
                );
            }
            let last = client.recv().await.unwrap().unwrap().payload.unwrap();
            assert!(
                matches!(last, Payload::Heartbeat(_)),
                "{format:?}: {last:?}"
            );
        }
    }
}
