//! An established connection: heartbeats, malformed frames, timeouts and shutdown.

mod support;

use std::time::Duration;

use sg_gateway::GatewayConfig;
use sg_proto::{
    ErrorCode, Heartbeat, Payload, SgEnvelope, SpaceNotification, SpatialChat, VisitorKicked,
    WireFormat,
};
use support::{rejoin, start, within, TestAdapter, BOTH_FORMATS};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn heartbeats_are_echoed_under_an_increasing_sequence() {
    let gateway = start(GatewayConfig::default()).await;

    for format in BOTH_FORMATS {
        let mut adapter =
            TestAdapter::join(gateway.local_addr(), format, &format!("{format:?}")).await;

        // The welcome was frame 1.
        for expected_seq in 2..=4 {
            let heartbeat = Heartbeat {
                nonce: u64::MAX - expected_seq,
                sent_at_ms: 1_700_000_000_000,
            };
            adapter.send(0, heartbeat).await;

            assert_eq!(
                adapter.receive().await,
                SgEnvelope::new(expected_seq, 0, heartbeat)
            );
        }
    }
}

#[tokio::test]
async fn malformed_frames_are_reported_and_end_only_that_connection() {
    let gateway = start(GatewayConfig::default()).await;
    let mut bystander =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "swg-source").await;

    let cases = [
        (WireFormat::Protobuf, Message::Binary(vec![0xff; 16])),
        // A heartbeat cut off in the middle.
        (
            WireFormat::Protobuf,
            Message::Binary(vec![0x08, 0x01, 0x62, 0x05, 0x08]),
        ),
        (WireFormat::Protobuf, Message::Text("{}".into())),
        (WireFormat::Json, Message::Text("not json".into())),
        (
            WireFormat::Json,
            Message::Text(r#"{"protocol_version":1,"heartbeat":{"nonce":[]}}"#.into()),
        ),
        (WireFormat::Json, Message::Binary(vec![0x08, 0x01])),
    ];
    for (format, malformed) in cases {
        // Joining again also proves the previous connection released the Origin Galaxy.
        let mut adapter = rejoin(gateway.local_addr(), format, "restoration").await;

        adapter.send_raw(malformed).await;

        adapter.expect_rejection(ErrorCode::MalformedFrame).await;
    }

    bystander.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn malformed_frames_before_hello_are_reported() {
    let gateway = start(GatewayConfig::default()).await;
    let mut adapter = TestAdapter::open(gateway.local_addr(), WireFormat::Json).await;

    adapter.send_raw(Message::Text("[1,2".into())).await;

    adapter.expect_rejection(ErrorCode::MalformedFrame).await;
}

#[tokio::test]
async fn frames_are_accepted_up_to_the_size_limit() {
    let gateway = start(GatewayConfig {
        max_frame_bytes: 1024,
        ..GatewayConfig::default()
    })
    .await;
    let mut adapter =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;
    let chat_frame = |size: usize| {
        let frame_with_text = |length| {
            let chat = SpatialChat {
                text: "x".repeat(length),
                ..Default::default()
            };
            WireFormat::Protobuf
                .encode(&SgEnvelope::new(2, 7, chat))
                .unwrap()
        };
        let overhead = frame_with_text(size - 100).len() - (size - 100);
        let frame = frame_with_text(size - overhead);
        assert_eq!(frame.len(), size);
        Message::Binary(frame)
    };

    adapter.send_raw(chat_frame(1024)).await;
    let answer = adapter.receive_error().await;
    assert_eq!(answer.code(), ErrorCode::UnknownSpace);

    adapter.send_raw(chat_frame(1025)).await;
    adapter.expect_rejection(ErrorCode::MalformedFrame).await;
}

#[tokio::test]
async fn a_protocol_version_change_mid_connection_is_rejected() {
    let gateway = start(GatewayConfig::default()).await;
    let mut adapter =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;

    adapter
        .send_envelope(&SgEnvelope {
            protocol_version: 2,
            ..SgEnvelope::new(2, 0, Heartbeat::default())
        })
        .await;

    adapter
        .expect_rejection(ErrorCode::ProtocolVersionMismatch)
        .await;
}

#[tokio::test]
async fn payloads_an_adapter_may_not_send_are_refused_without_closing() {
    let gateway = start(GatewayConfig::default()).await;

    for format in BOTH_FORMATS {
        let mut adapter =
            TestAdapter::join(gateway.local_addr(), format, &format!("{format:?}")).await;
        // An Origin Adapter cannot send notifications, so no galaxy can make another believe one.
        let core_only: [Payload; 2] = [
            VisitorKicked::default().into(),
            SpaceNotification::default().into(),
        ];
        for payload in core_only.into_iter().map(Some).chain([None]) {
            adapter
                .send_envelope(&SgEnvelope {
                    protocol_version: 1,
                    seq: 77,
                    visit_id: 5,
                    payload,
                })
                .await;

            let error = adapter.receive_error().await;
            assert_eq!(error.code(), ErrorCode::UnexpectedPayload);
            assert_eq!(error.request_seq, 77);
        }
        adapter.expect_heartbeat_echo().await;
    }
}

#[tokio::test]
async fn a_silent_connection_is_dropped_and_a_heartbeating_one_is_kept() {
    let gateway = start(GatewayConfig {
        idle_timeout: Duration::from_millis(400),
        ..GatewayConfig::default()
    })
    .await;
    let mut silent =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;
    let mut lively =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "swg-source").await;

    for _ in 0..8 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        lively.expect_heartbeat_echo().await;
    }

    silent.expect_close(CloseCode::Policy).await;
}

#[tokio::test]
async fn shutdown_closes_every_connection_and_frees_the_port() {
    let gateway = start(GatewayConfig::default()).await;
    let addr = gateway.local_addr();
    let mut joined = TestAdapter::join(addr, WireFormat::Protobuf, "restoration").await;
    let mut undecided = TestAdapter::open(addr, WireFormat::Json).await;

    let (_, _, ()) = tokio::join!(
        joined.expect_close(CloseCode::Away),
        undecided.expect_close(CloseCode::Away),
        within("shutdown", gateway.shutdown()),
    );

    assert!(tokio_tungstenite::connect_async(format!("ws://{addr}/"))
        .await
        .is_err());
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_unresponsive_adapter() {
    let gateway = start(GatewayConfig::default()).await;
    let _unresponsive =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;

    within("shutdown", gateway.shutdown()).await;
}
