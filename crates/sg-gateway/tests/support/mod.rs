//! A synthetic Origin Adapter that talks to a gateway over a real WebSocket.
#![allow(dead_code)] // Each test binary uses a different subset.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use sg_gateway::{GatewayConfig, GatewayServer};
use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_proto::{
    AdapterHello, CoreWelcome, ErrorCode, ErrorResponse, Heartbeat, Payload, SgEnvelope, WireFormat,
};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub const BOTH_FORMATS: [WireFormat; 2] = [WireFormat::Protobuf, WireFormat::Json];

/// Long enough that only a hung gateway reaches it.
const PATIENCE: Duration = Duration::from_secs(10);

pub async fn within<T>(what: &str, future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(PATIENCE, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

pub async fn start(config: GatewayConfig) -> GatewayServer {
    GatewayServer::bind("127.0.0.1:0", config).await.unwrap()
}

pub fn hello(origin_galaxy_id: &str) -> AdapterHello {
    AdapterHello {
        origin_galaxy_id: origin_galaxy_id.into(),
        adapter_name: "synthetic".into(),
        adapter_version: "0.0.0".into(),
        supports: vec![SYS_SPATIAL_V1.into()],
        asset_packs: vec![ASSETS_CLASSIC_BASE_V1.into()],
        ..Default::default()
    }
}

pub struct TestAdapter {
    pub socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    format: WireFormat,
    next_seq: u64,
}

impl TestAdapter {
    /// Opens a WebSocket without saying hello.
    pub async fn open(gateway: SocketAddr, format: WireFormat) -> Self {
        let query = match format {
            WireFormat::Protobuf => "",
            WireFormat::Json => "?format=json",
        };
        let (socket, _) = within(
            "WebSocket upgrade",
            tokio_tungstenite::connect_async(format!("ws://{gateway}/{query}")),
        )
        .await
        .unwrap();
        Self {
            socket,
            format,
            next_seq: 1,
        }
    }

    /// Opens a WebSocket and completes the handshake.
    pub async fn join(gateway: SocketAddr, format: WireFormat, origin_galaxy_id: &str) -> Self {
        let mut adapter = Self::open(gateway, format).await;
        adapter.say_hello(hello(origin_galaxy_id)).await;
        adapter
    }

    pub async fn say_hello(&mut self, hello: AdapterHello) -> CoreWelcome {
        self.send(0, hello).await;
        match self.receive().await.payload {
            Some(Payload::CoreWelcome(welcome)) => welcome,
            other => panic!("expected CoreWelcome, got {other:?}"),
        }
    }

    /// Sends a payload and returns the sequence number it carried.
    pub async fn send(&mut self, visit_id: u64, payload: impl Into<Payload>) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.send_envelope(&SgEnvelope::new(seq, visit_id, payload))
            .await;
        seq
    }

    pub async fn send_envelope(&mut self, envelope: &SgEnvelope) {
        let frame = self.format.encode(envelope).unwrap();
        self.send_raw(match self.format {
            WireFormat::Protobuf => Message::Binary(frame),
            WireFormat::Json => Message::Text(String::from_utf8(frame).unwrap()),
        })
        .await;
    }

    pub async fn send_raw(&mut self, message: Message) {
        within("send", self.socket.send(message)).await.unwrap();
    }

    pub async fn receive(&mut self) -> SgEnvelope {
        let message = within("a frame", self.socket.next())
            .await
            .expect("connection closed")
            .unwrap();
        let frame = match (self.format, message) {
            (WireFormat::Protobuf, Message::Binary(frame)) => frame,
            (WireFormat::Json, Message::Text(frame)) => frame.into_bytes(),
            (format, other) => panic!("unexpected message on a {format:?} connection: {other:?}"),
        };
        self.format.decode(&frame).unwrap()
    }

    pub async fn receive_error(&mut self) -> ErrorResponse {
        match self.receive().await.payload {
            Some(Payload::ErrorResponse(error)) => error,
            other => panic!("expected ErrorResponse, got {other:?}"),
        }
    }

    /// Asserts that the gateway closes the connection without sending anything else.
    pub async fn expect_close(&mut self, code: CloseCode) {
        match within("a close frame", self.socket.next()).await {
            Some(Ok(Message::Close(Some(frame)))) => assert_eq!(frame.code, code),
            other => panic!("expected the connection to close, got {other:?}"),
        }
        match within("the end of the stream", self.socket.next()).await {
            None | Some(Err(tungstenite::Error::ConnectionClosed)) => {}
            other => panic!("expected the end of the stream, got {other:?}"),
        }
    }

    pub async fn expect_rejection(&mut self, code: ErrorCode) -> ErrorResponse {
        let error = self.receive_error().await;
        assert_eq!(error.code(), code, "{error:?}");
        self.expect_close(CloseCode::Policy).await;
        error
    }

    pub async fn expect_heartbeat_echo(&mut self) {
        let heartbeat = Heartbeat {
            nonce: 0xfeed_beef_dead_cafe,
            sent_at_ms: 1_700_000_000_123,
        };
        self.send(0, heartbeat).await;
        assert_eq!(
            self.receive().await.payload,
            Some(Payload::Heartbeat(heartbeat))
        );
    }

    /// Drops the TCP connection without a WebSocket close handshake.
    pub fn vanish(self) {
        drop(self.socket);
    }
}

/// Joins as soon as the gateway has released an earlier connection for the same Origin Galaxy.
pub async fn rejoin(
    gateway: SocketAddr,
    format: WireFormat,
    origin_galaxy_id: &str,
) -> TestAdapter {
    within("the Origin Galaxy to be released", async {
        loop {
            let mut adapter = TestAdapter::open(gateway, format).await;
            adapter.send(0, hello(origin_galaxy_id)).await;
            match adapter.receive().await.payload {
                Some(Payload::CoreWelcome(_)) => return adapter,
                Some(Payload::ErrorResponse(error))
                    if error.code() == ErrorCode::DuplicateOriginGalaxy =>
                {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                other => panic!("unexpected handshake reply {other:?}"),
            }
        }
    })
    .await
}
