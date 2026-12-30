//! Opening a connection: format negotiation, `AdapterHello` and `CoreWelcome`.

mod support;

use std::time::Duration;

use sg_gateway::{GatewayConfig, GatewayServer};
use sg_proto::{AdapterHello, ErrorCode, Heartbeat, SgEnvelope, WireFormat};
use support::{hello, rejoin, start, TestAdapter, BOTH_FORMATS};
use tokio_tungstenite::tungstenite::{self, Message};

#[tokio::test]
async fn hello_is_answered_with_a_welcome_describing_the_connection_limits() {
    let gateway = start(GatewayConfig {
        heartbeat_interval: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(20),
        max_frame_bytes: 4096,
        ..GatewayConfig::default()
    })
    .await;

    for format in BOTH_FORMATS {
        let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;

        let welcome = adapter.say_hello(hello(&format!("{format:?}"))).await;

        assert_eq!(welcome.heartbeat_interval_ms, 5_000);
        assert_eq!(welcome.idle_timeout_ms, 20_000);
        assert_eq!(welcome.max_frame_bytes, 4096);
        assert!(!welcome.core_version.is_empty());
    }
}

#[tokio::test]
async fn json_mode_can_be_driven_by_hand_written_frames() {
    let gateway = start(GatewayConfig::default()).await;
    let mut adapter = TestAdapter::open(gateway.local_addr(), WireFormat::Json).await;

    adapter
        .send_raw(Message::Text(
            r#"{"protocolVersion":1,"adapterHello":{"originGalaxyId":"restoration"}}"#.into(),
        ))
        .await;

    let welcome = adapter.receive().await;
    assert_eq!((welcome.protocol_version, welcome.seq), (1, 1));
    adapter.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn adapters_in_different_formats_share_one_gateway() {
    let gateway = start(GatewayConfig::default()).await;
    let mut restoration =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;
    let mut swg_source =
        TestAdapter::join(gateway.local_addr(), WireFormat::Json, "swg-source").await;

    restoration.expect_heartbeat_echo().await;
    swg_source.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn an_unknown_format_is_refused_during_the_upgrade() {
    let gateway = start(GatewayConfig::default()).await;

    let url = format!("ws://{}/?format=xml", gateway.local_addr());
    let refused = tokio_tungstenite::connect_async(url).await;

    match refused {
        Err(tungstenite::Error::Http(response)) => assert_eq!(response.status(), 400),
        other => panic!("expected an HTTP error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_different_protocol_version_is_rejected() {
    let gateway = start(GatewayConfig::default()).await;

    for format in BOTH_FORMATS {
        for protocol_version in [0, 2] {
            let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
            adapter
                .send_envelope(&SgEnvelope {
                    protocol_version,
                    ..SgEnvelope::new(41, 0, hello("restoration"))
                })
                .await;

            let error = adapter
                .expect_rejection(ErrorCode::ProtocolVersionMismatch)
                .await;

            assert_eq!(error.request_seq, 41);
        }
        // The rejected hello did not claim the Origin Galaxy.
        rejoin(gateway.local_addr(), format, "restoration").await;
    }
}

#[tokio::test]
async fn a_blank_origin_galaxy_id_is_rejected() {
    let gateway = start(GatewayConfig::default()).await;

    for format in BOTH_FORMATS {
        for blank in ["", "  \t"] {
            let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
            adapter.send(0, hello(blank)).await;
            adapter
                .expect_rejection(ErrorCode::InvalidOriginGalaxyId)
                .await;
        }
    }
}

#[tokio::test]
async fn a_second_connection_for_a_connected_origin_galaxy_is_rejected() {
    let gateway = start(GatewayConfig::default()).await;
    let mut first =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;

    let mut second = TestAdapter::open(gateway.local_addr(), WireFormat::Json).await;
    second.send(0, hello("restoration")).await;
    second
        .expect_rejection(ErrorCode::DuplicateOriginGalaxy)
        .await;

    first.expect_heartbeat_echo().await;
    first.vanish();
    rejoin(gateway.local_addr(), WireFormat::Json, "restoration").await;
}

#[tokio::test]
async fn any_frame_before_hello_is_rejected() {
    let gateway = start(GatewayConfig::default()).await;

    for format in BOTH_FORMATS {
        let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
        adapter.send(0, Heartbeat::default()).await;
        adapter.expect_rejection(ErrorCode::HelloRequired).await;
    }
}

#[tokio::test]
async fn a_connection_that_never_says_hello_is_dropped() {
    let gateway = start(GatewayConfig {
        handshake_timeout: Duration::from_millis(50),
        ..GatewayConfig::default()
    })
    .await;

    let mut adapter = TestAdapter::open(gateway.local_addr(), WireFormat::Protobuf).await;

    adapter.expect_rejection(ErrorCode::HelloRequired).await;
}

#[tokio::test]
async fn a_non_loopback_address_is_refused_unless_tls_is_terminated_elsewhere() {
    for addr in ["0.0.0.0:0", "[::]:0"] {
        let refused = match GatewayServer::bind(addr, GatewayConfig::default()).await {
            Err(error) => error,
            Ok(gateway) => panic!("bound {}", gateway.local_addr()),
        };
        assert_eq!(refused.kind(), std::io::ErrorKind::InvalidInput);
        assert!(refused.to_string().contains("TLS is required"), "{refused}");
    }

    let behind_tls = GatewayConfig {
        allow_non_loopback_plaintext: true,
        ..GatewayConfig::default()
    };
    let gateway = GatewayServer::bind("0.0.0.0:0", behind_tls).await.unwrap();
    assert!(gateway.local_addr().ip().is_unspecified());
}

#[tokio::test]
async fn a_repeated_hello_does_not_end_the_connection() {
    let gateway = start(GatewayConfig::default()).await;
    let mut adapter =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;

    let seq = adapter.send(0, AdapterHello::default()).await;

    let error = adapter.receive_error().await;
    assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
    assert_eq!(error.request_seq, seq);
    adapter.expect_heartbeat_echo().await;
}
