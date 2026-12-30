//! The `GatewayHandler` seam, exercised by a miniature Shared Space that only knows its module
//! requirements and echoes chat to every connected Origin Adapter.

mod support;

use std::sync::Mutex;

use sg_gateway::{AdapterConnection, Frame, GatewayConfig, GatewayHandler};
use sg_modules::{
    check_entry, AssetPackRequirement, ClientSupport, SignedManifestRef, SpaceRequirements,
    ASSETS_CLASSIC_BASE_V1, SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1,
};
use sg_proto::{
    AdapterHello, EnterSpaceRequest, EnterSpaceResponse, ErrorCode, ErrorResponse, MissingSupport,
    ModuleFrame, Payload, SpatialChat, WireFormat,
};
use support::{hello, rejoin, start, within, TestAdapter, BOTH_FORMATS};
use tokio::sync::mpsc;

const CUSTOM_PACK: &str = "restoration.shared.assets.armor.v1";

#[derive(Debug, PartialEq)]
enum Event {
    Connected(String),
    Chat(String),
    Disconnected(String),
}

struct MiniSpace {
    requirements: SpaceRequirements,
    adapters: Mutex<Vec<AdapterConnection>>,
    events: mpsc::UnboundedSender<Event>,
}

impl GatewayHandler for MiniSpace {
    fn adapter_connected(&self, adapter: &AdapterConnection) -> Result<(), ErrorResponse> {
        if adapter.origin_galaxy_id() == "blocked" {
            return Err(ErrorResponse::new(ErrorCode::NotAuthorized, "blocked"));
        }
        self.adapters.lock().unwrap().push(adapter.clone());
        self.record(Event::Connected(adapter.origin_galaxy_id().into()));
        Ok(())
    }

    fn frame_received(
        &self,
        adapter: &AdapterConnection,
        frame: Frame,
    ) -> Result<(), ErrorResponse> {
        match frame.payload {
            Payload::EnterSpace(request) => {
                let mut response = EnterSpaceResponse {
                    request_seq: frame.seq,
                    space_id: request.space_id,
                    ..Default::default()
                };
                // Its clients can do all that the galaxy can.
                let galaxy = adapter.support();
                let client = ClientSupport {
                    capabilities: galaxy.supports.clone(),
                    ..ClientSupport::undeclared(galaxy)
                };
                match check_entry(galaxy, Some(&client), &self.requirements) {
                    Ok(()) => response.visit_id = 1000 + adapter.id(),
                    Err(rejection) => {
                        response.rejection = Some(ErrorResponse {
                            missing_from_galaxy: Some(MissingSupport {
                                requirements: strings(&rejection.galaxy.requirements),
                                asset_packs: strings(&rejection.galaxy.asset_packs),
                            }),
                            ..ErrorResponse::new(
                                ErrorCode::AdmissionRejected,
                                rejection.to_string(),
                            )
                        });
                    }
                }
                adapter.send(response.visit_id, response);
                Ok(())
            }
            Payload::SpatialChat(chat) => {
                self.record(Event::Chat(chat.text.clone()));
                if chat.text == "panic" {
                    panic!("deliberate panic in a handler");
                }
                if chat.text == "burst" {
                    burst(adapter, frame.visit_id);
                    return Ok(());
                }
                for peer in self.adapters.lock().unwrap().iter() {
                    peer.send(frame.visit_id, chat.clone());
                }
                Ok(())
            }
            _ => Err(ErrorResponse::new(
                ErrorCode::ModuleNotDeclared,
                "not supported here",
            )),
        }
    }

    fn adapter_disconnected(&self, adapter: &AdapterConnection) {
        self.adapters
            .lock()
            .unwrap()
            .retain(|other| other.id() != adapter.id());
        self.record(Event::Disconnected(adapter.origin_galaxy_id().into()));
    }
}

/// Far more optional payloads than fit anywhere, before and after as many others as a queue of 8 has
/// room for. The connection's writer cannot run in between.
fn burst(adapter: &AdapterConnection, visit_id: u64) {
    let optional = |number: usize| chat(&format!("optional {number}"));
    for number in 0..500 {
        adapter.send_optional(visit_id, optional(number));
    }
    for number in 0..8 {
        adapter.send(visit_id, chat(&format!("required {number}")));
    }
    for number in 500..1000 {
        adapter.send_optional(visit_id, optional(number));
    }
}

impl MiniSpace {
    fn record(&self, event: Event) {
        let _ = self.events.send(event);
    }
}

fn strings(ids: &[impl ToString]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

fn cantina() -> SpaceRequirements {
    SpaceRequirements::new(
        [SYS_SPATIAL_V1],
        [AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1)],
    )
}

fn mini_space(requirements: SpaceRequirements) -> (GatewayConfig, mpsc::UnboundedReceiver<Event>) {
    let (events, recorded) = mpsc::unbounded_channel();
    let config = GatewayConfig::new(MiniSpace {
        requirements,
        adapters: Mutex::default(),
        events,
    });
    (config, recorded)
}

async fn next(events: &mut mpsc::UnboundedReceiver<Event>) -> Event {
    within("an event", events.recv()).await.unwrap()
}

fn chat(text: &str) -> SpatialChat {
    SpatialChat {
        text: text.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn payloads_reach_the_handler_and_replies_cross_wire_formats() {
    let (config, _events) = mini_space(cantina());
    let gateway = start(config).await;
    let mut restoration =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;
    let mut swg_source =
        TestAdapter::join(gateway.local_addr(), WireFormat::Json, "swg-source").await;

    restoration.send(7, chat("hello there")).await;

    for adapter in [&mut restoration, &mut swg_source] {
        let received = adapter.receive().await;
        assert_eq!(received.visit_id, 7);
        assert_eq!(received.payload, Some(chat("hello there").into()));
    }
}

#[tokio::test]
async fn a_handler_error_answers_the_frame_and_keeps_the_connection() {
    let (config, _events) = mini_space(cantina());
    let gateway = start(config).await;
    let mut adapter =
        TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;

    let seq = adapter.send(7, ModuleFrame::default()).await;

    let reply = adapter.receive().await;
    assert_eq!(reply.visit_id, 7);
    assert_eq!(
        reply.payload,
        Some(
            ErrorResponse::new(ErrorCode::ModuleNotDeclared, "not supported here")
                .in_reply_to(seq)
                .into()
        )
    );
    adapter.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn a_handler_can_refuse_an_origin_galaxy() {
    let (config, mut events) = mini_space(cantina());
    let gateway = start(config).await;
    let mut blocked = TestAdapter::open(gateway.local_addr(), WireFormat::Protobuf).await;

    blocked.send(0, hello("blocked")).await;

    blocked.expect_rejection(ErrorCode::NotAuthorized).await;
    gateway.shutdown().await;
    assert_eq!(events.recv().await, None, "no lifecycle events expected");
}

#[tokio::test]
async fn every_way_of_ending_a_connection_disconnects_the_adapter_exactly_once() {
    let (config, mut events) = mini_space(cantina());
    let gateway = start(config).await;
    let connected = || Event::Connected("restoration".into());
    let disconnected = || Event::Disconnected("restoration".into());

    for ending in ["vanish", "close", "malformed", "handler panic", "shutdown"] {
        let mut adapter = rejoin(gateway.local_addr(), WireFormat::Protobuf, "restoration").await;
        assert_eq!(next(&mut events).await, connected(), "{ending}");
        match ending {
            "vanish" => adapter.vanish(),
            "close" => adapter.socket.close(None).await.unwrap(),
            "malformed" => {
                adapter
                    .send_raw(tokio_tungstenite::tungstenite::Message::Text("?".into()))
                    .await
            }
            "handler panic" => {
                adapter.send(7, chat("panic")).await;
                assert_eq!(next(&mut events).await, Event::Chat("panic".into()));
            }
            _ => {
                gateway.shutdown().await;
                assert_eq!(next(&mut events).await, disconnected(), "{ending}");
                assert_eq!(events.recv().await, None, "nothing follows shutdown");
                return;
            }
        }
        assert_eq!(next(&mut events).await, disconnected(), "{ending}");
    }
}

#[tokio::test]
async fn an_adapter_that_stops_reading_is_disconnected_without_holding_up_others() {
    let (config, mut events) = mini_space(cantina());
    let gateway = start(GatewayConfig {
        outbound_queue_frames: 8,
        ..config
    })
    .await;
    let _stalled = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "stalled").await;
    let mut lively = TestAdapter::join(gateway.local_addr(), WireFormat::Protobuf, "lively").await;
    // Large enough to fill the stalled connection's socket buffers quickly.
    let big = chat(&"x".repeat(200_000));

    within("the stalled adapter to be dropped", async {
        loop {
            lively.send(7, big.clone()).await;
            assert_eq!(lively.receive().await.payload, Some(big.clone().into()));
            while let Ok(event) = events.try_recv() {
                if event == Event::Disconnected("stalled".into()) {
                    return;
                }
            }
        }
    })
    .await;

    lively.expect_heartbeat_echo().await;
}

#[tokio::test]
async fn optional_payloads_never_take_the_room_or_the_turn_of_others() {
    let (config, _events) = mini_space(cantina());
    let gateway = start(GatewayConfig {
        outbound_queue_frames: 8,
        ..config
    })
    .await;
    for format in BOTH_FORMATS {
        let galaxy = format!("resto-{format:?}");
        let mut adapter = TestAdapter::join(gateway.local_addr(), format, &galaxy).await;
        for _ in 0..3 {
            adapter.send(7, chat("burst")).await;
            let mut texts = Vec::new();
            // The queue for optional payloads holds 64, and the first are kept.
            while texts.len() < 8 + 64 {
                match adapter.receive().await.payload {
                    Some(Payload::SpatialChat(chat)) => texts.push(chat.text),
                    other => panic!("expected chat, got {other:?}"),
                }
            }
            let required = (0..8).map(|n| format!("required {n}"));
            let optional = (0..64).map(|n| format!("optional {n}"));
            assert_eq!(texts, required.chain(optional).collect::<Vec<_>>());
            adapter.expect_heartbeat_echo().await;
        }
    }
}

#[tokio::test]
async fn entry_is_admitted_or_refused_by_the_support_declared_in_hello() {
    let mut requirements = cantina();
    requirements
        .asset_packs
        .push(AssetPackRequirement::streamable(
            CUSTOM_PACK,
            SignedManifestRef::new(
                "https://assets.example/armor.json",
                "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            )
            .unwrap(),
        ));
    let (config, _events) = mini_space(requirements);
    let gateway = start(config).await;

    let classic = hello("classic");
    let streaming = AdapterHello {
        supports: vec![SYS_SPATIAL_V1.into(), SYS_ASSETS_STREAM_V1.into()],
        ..hello("streaming")
    };
    let native = AdapterHello {
        asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into(), CUSTOM_PACK.into()],
        ..hello("native")
    };
    let bare = AdapterHello {
        supports: vec![],
        ..hello("bare")
    };
    // (hello, missing requirements, missing asset packs)
    let cases: [(AdapterHello, &[&str], &[&str]); 4] = [
        (classic, &[], &[CUSTOM_PACK]),
        (streaming, &[], &[]),
        (native, &[], &[]),
        (bare, &[SYS_SPATIAL_V1], &[CUSTOM_PACK]),
    ];

    for format in BOTH_FORMATS {
        for (hello, missing_requirements, missing_packs) in cases.clone() {
            let galaxy = format!("{}-{format:?}", hello.origin_galaxy_id);
            let mut adapter = TestAdapter::open(gateway.local_addr(), format).await;
            adapter
                .say_hello(AdapterHello {
                    origin_galaxy_id: galaxy.clone(),
                    ..hello
                })
                .await;

            let request = EnterSpaceRequest {
                space_id: "cantina".into(),
                ..Default::default()
            };
            let seq = adapter.send(0, request).await;

            let Some(Payload::EnterSpaceResp(response)) = adapter.receive().await.payload else {
                panic!("{galaxy}: expected EnterSpaceResponse");
            };
            assert_eq!(response.request_seq, seq);
            if missing_requirements.is_empty() && missing_packs.is_empty() {
                assert_eq!(response.rejection, None, "{galaxy}");
                assert_ne!(response.visit_id, 0, "{galaxy}");
            } else {
                let rejection = response.rejection.expect(&galaxy);
                assert_eq!(rejection.code(), ErrorCode::AdmissionRejected, "{galaxy}");
                let missing = rejection.missing_from_galaxy.expect(&galaxy);
                assert_eq!(missing.requirements, missing_requirements);
                assert_eq!(missing.asset_packs, missing_packs);
                assert_eq!(rejection.missing_from_client, None, "{galaxy}");
                assert_eq!(response.visit_id, 0, "{galaxy}");
            }
        }
    }
}
