//! The life of one Origin Adapter connection.

use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use sg_modules::GalaxySupport;
use sg_proto::{
    AdapterHello, CoreWelcome, ErrorCode, ErrorResponse, Payload, SgEnvelope, WireFormat,
    PROTOCOL_VERSION,
};
use tokio::net::TcpStream;
use tokio::sync::{watch, Notify};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse as HttpError, Request, Response,
};
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{accept_hdr_async_with_config, WebSocketStream};

use crate::handler::{AdapterConnection, Frame, GatewayHandler, Outbound, Outbox};
use crate::queue::{queue, QueueReceiver, QueueSender};
use crate::server::Shared;

/// How long a closing connection may take to flush its last frames and finish the close handshake.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);

/// Optional payloads that may wait for a slow Origin Adapter before more are left out.
const OPTIONAL_QUEUE_FRAMES: usize = 64;

/// Most frames that wait for an Origin Adapter, however few things they come from. One that more
/// would have to wait for is disconnected as too slow, even if they all come from one thing. Whoever
/// enters is shown at most 34 frames about each visitor and object, so there is room for the
/// snapshots of many visitors who enter an ordinary space at the same time.
const MAX_WAITING_FRAMES: usize = 1 << 16;

/// Why a connection ended.
#[derive(Debug)]
enum End {
    /// The Origin Adapter closed the connection, or the network did.
    PeerClosed,
    /// The Origin Adapter broke the protocol or was refused.
    Rejected(ErrorResponse),
    Idle,
    /// The Origin Adapter does not read fast enough to keep up.
    TooSlow,
    /// The gateway is shutting down.
    Stopped,
}

pub(crate) async fn serve(
    stream: TcpStream,
    peer: SocketAddr,
    shared: Arc<Shared>,
    mut stopped: watch::Receiver<()>,
) {
    let config = &shared.config;
    let upgrade = upgrade(stream, config.max_frame_bytes);
    let upgraded = tokio::select! {
        upgraded = timeout(config.handshake_timeout, upgrade) => upgraded,
        _ = stopped.changed() => return,
    };
    let (socket, format) = match upgraded {
        Ok(Ok(upgraded)) => upgraded,
        Ok(Err(error)) => return tracing::debug!(%peer, %error, "WebSocket upgrade failed"),
        Err(_) => return tracing::debug!(%peer, "WebSocket upgrade timed out"),
    };

    let (sink, stream) = socket.split();
    let mut writer = FrameWriter {
        sink,
        format,
        next_seq: 1,
    };
    let mut reader = FrameReader { stream, format };
    let room = config.outbound_queue_frames;
    let (sender, mut outbound) = queue(room, room.max(MAX_WAITING_FRAMES));

    let end = tokio::select! {
        end = run(&mut reader, &mut writer, sender, &mut outbound, &shared) => end,
        _ = stopped.changed() => End::Stopped,
    };
    // The Origin Adapter is already released here, so a peer that is slow to close holds up nothing.
    tracing::info!(%peer, ?end, "connection ended");
    let _ = timeout(CLOSE_TIMEOUT, close(end, reader, writer, outbound)).await;
}

/// Performs the WebSocket upgrade and picks the wire format from the request's query.
async fn upgrade(
    stream: TcpStream,
    max_frame_bytes: u32,
) -> Result<(WebSocketStream<TcpStream>, WireFormat), tungstenite::Error> {
    // Frames are small and latency-sensitive.
    stream.set_nodelay(true)?;

    let mut format = WireFormat::default();
    #[allow(clippy::result_large_err)] // The signature is tungstenite's.
    let negotiate = |request: &Request, response: Response| match requested_format(request) {
        Ok(requested) => {
            format = requested;
            Ok(response)
        }
        Err(message) => {
            let mut refusal = HttpError::new(Some(message));
            *refusal.status_mut() = StatusCode::BAD_REQUEST;
            Err(refusal)
        }
    };
    let limits = WebSocketConfig {
        max_message_size: Some(max_frame_bytes as usize),
        max_frame_size: Some(max_frame_bytes as usize),
        ..WebSocketConfig::default()
    };
    let socket = accept_hdr_async_with_config(stream, negotiate, Some(limits)).await?;
    Ok((socket, format))
}

fn requested_format(request: &Request) -> Result<WireFormat, String> {
    let query = request.uri().query().unwrap_or_default();
    match query
        .split('&')
        .find_map(|parameter| parameter.strip_prefix("format="))
    {
        None | Some("protobuf") => Ok(WireFormat::Protobuf),
        Some("json") => Ok(WireFormat::Json),
        Some(other) => Err(format!(
            "unknown format `{other}`; use `protobuf` or `json`"
        )),
    }
}

/// Handshakes and then exchanges frames until the connection ends.
async fn run(
    reader: &mut FrameReader,
    writer: &mut FrameWriter,
    sender: QueueSender,
    outbound: &mut QueueReceiver,
    shared: &Shared,
) -> End {
    let config = &shared.config;
    let hello = match timeout(config.handshake_timeout, receive_hello(reader)).await {
        Ok(Ok(hello)) => hello,
        Ok(Err(end)) => return end,
        Err(_) => {
            return End::Rejected(ErrorResponse::new(
                ErrorCode::HelloRequired,
                "no AdapterHello arrived in time",
            ))
        }
    };
    let overflow = Arc::new(Notify::new());
    let (optional, mut optionals) = queue(OPTIONAL_QUEUE_FRAMES, OPTIONAL_QUEUE_FRAMES);
    let outbox = Outbox {
        outbound: sender,
        optional,
        overflow: overflow.clone(),
    };
    let session = match Session::open(hello, outbox, shared) {
        Ok(session) => session,
        Err(error) => return End::Rejected(error),
    };
    tracing::info!(adapter = ?session.adapter, "Origin Adapter connected");

    // Reading and writing progress independently, so an adapter that is slow to read is still heard.
    let write = async {
        let welcome = CoreWelcome {
            core_version: env!("CARGO_PKG_VERSION").into(),
            heartbeat_interval_ms: millis(config.heartbeat_interval),
            idle_timeout_ms: millis(config.idle_timeout),
            max_frame_bytes: config.max_frame_bytes,
        };
        let mut next = Some(Outbound {
            visit_id: 0,
            payload: welcome.into(),
        });
        while let Some(frame) = next {
            if writer.send(frame).await.is_err() {
                break;
            }
            next = tokio::select! {
                biased;
                frame = outbound.recv() => frame,
                Some(frame) = optionals.recv() => Some(frame),
            };
        }
        End::PeerClosed
    };
    let read = async {
        loop {
            match timeout(config.idle_timeout, reader.next()).await {
                Ok(Ok(envelope)) => session.dispatch(envelope),
                Ok(Err(end)) => return end,
                Err(_) => return End::Idle,
            }
        }
    };
    tokio::select! {
        end = read => end,
        end = write => end,
        _ = overflow.notified() => End::TooSlow,
    }
}

async fn receive_hello(reader: &mut FrameReader) -> Result<(u64, AdapterHello), End> {
    let envelope = reader.next().await?;
    match envelope.payload {
        Some(Payload::AdapterHello(hello)) => Ok((envelope.seq, hello)),
        _ => Err(End::Rejected(
            ErrorResponse::new(
                ErrorCode::HelloRequired,
                "the first frame must be an AdapterHello",
            )
            .in_reply_to(envelope.seq),
        )),
    }
}

/// Tells the peer why the connection ended, then waits for its side of the close handshake. Closing
/// the socket with unread input would discard frames the peer has not received yet.
async fn close(
    end: End,
    mut reader: FrameReader,
    mut writer: FrameWriter,
    mut outbound: QueueReceiver,
) {
    let (code, reason) = match &end {
        End::PeerClosed => (CloseCode::Normal, ""),
        End::Rejected(_) => (CloseCode::Policy, "protocol error"),
        End::Idle => (CloseCode::Policy, "idle timeout"),
        End::TooSlow => return,
        End::Stopped => (CloseCode::Away, "Shared Core is shutting down"),
    };
    while let Some(frame) = outbound.try_recv() {
        if writer.send(frame).await.is_err() {
            return;
        }
    }
    if let End::Rejected(error) = end {
        let last = Outbound {
            visit_id: 0,
            payload: error.into(),
        };
        if writer.send(last).await.is_err() {
            return;
        }
    }
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    if writer.sink.send(Message::Close(Some(frame))).await.is_ok() {
        while let Some(Ok(_)) = reader.stream.next().await {}
    }
}

/// A connected Origin Adapter. However the connection ends, dropping this tells the handler and then
/// releases the Origin Galaxy's id.
struct Session<'a> {
    adapter: AdapterConnection,
    handler: &'a dyn GatewayHandler,
    _claim: GalaxyClaim<'a>,
}

impl<'a> Session<'a> {
    fn open(
        (seq, hello): (u64, AdapterHello),
        outbox: Outbox,
        shared: &'a Shared,
    ) -> Result<Self, ErrorResponse> {
        let handler = shared.config.handler.as_ref();
        if hello.origin_galaxy_id.trim().is_empty() {
            return Err(ErrorResponse::new(
                ErrorCode::InvalidOriginGalaxyId,
                "origin_galaxy_id must not be blank",
            )
            .in_reply_to(seq));
        }
        // An unauthenticated peer must not hold an Origin Galaxy's id, or learn whether it is in use.
        handler
            .authenticate(&hello)
            .map_err(|error| error.in_reply_to(seq))?;
        let origin_galaxy_id = hello.origin_galaxy_id;
        let claim = GalaxyClaim::new(&origin_galaxy_id, shared).ok_or_else(|| {
            ErrorResponse::new(
                ErrorCode::DuplicateOriginGalaxy,
                format!("Origin Galaxy `{origin_galaxy_id}` is already connected"),
            )
            .in_reply_to(seq)
        })?;
        let adapter = AdapterConnection::new(
            shared.next_connection_id.fetch_add(1, Ordering::Relaxed),
            origin_galaxy_id,
            GalaxySupport::new(hello.supports, hello.asset_packs),
            hello.published_packs,
            outbox,
        );
        handler
            .adapter_connected(&adapter)
            .map_err(|error| error.in_reply_to(seq))?;
        Ok(Self {
            adapter,
            handler,
            _claim: claim,
        })
    }

    fn dispatch(&self, envelope: SgEnvelope) {
        let SgEnvelope {
            seq,
            visit_id,
            payload,
            ..
        } = envelope;
        let result = match payload {
            Some(Payload::Heartbeat(heartbeat)) => {
                self.handler.tick();
                self.handler
                    .heartbeat_received(&self.adapter, visit_id, heartbeat);
                Ok(())
            }
            Some(payload) if is_for_handler(&payload) => self.handler.frame_received(
                &self.adapter,
                Frame {
                    seq,
                    visit_id,
                    payload,
                },
            ),
            Some(_) => Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                "an Origin Adapter may not send this payload now",
            )),
            None => Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                "the payload is missing or unknown to this Shared Core",
            )),
        };
        if let Err(error) = result {
            self.adapter.send(visit_id, error.in_reply_to(seq));
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        self.handler.adapter_disconnected(&self.adapter);
    }
}

fn is_for_handler(payload: &Payload) -> bool {
    match payload {
        Payload::EnterSpace(_)
        | Payload::LeaveSpace(_)
        | Payload::VisitReady(_)
        | Payload::MoveIntent(_)
        | Payload::SpatialChat(_)
        | Payload::EmoteAction(_)
        | Payload::PostureChange(_)
        | Payload::SuiResponse(_)
        | Payload::ModCommand(_)
        | Payload::ModuleFrame(_) => true,
        // Connection management, and payloads only a Shared Core sends.
        Payload::AdapterHello(_)
        | Payload::CoreWelcome(_)
        | Payload::Heartbeat(_)
        | Payload::ErrorResponse(_)
        | Payload::EnterSpaceResp(_)
        | Payload::VisitorJoined(_)
        | Payload::VisitorLeft(_)
        | Payload::MoveCorrection(_)
        | Payload::VisitorTransform(_)
        | Payload::MoveAck(_)
        | Payload::SuiOpen(_)
        | Payload::SuiClose(_)
        | Payload::VisitorKicked(_)
        | Payload::SpaceNotification(_) => false,
    }
}

/// Exclusive use of an Origin Galaxy id.
struct GalaxyClaim<'a> {
    origin_galaxy_id: String,
    shared: &'a Shared,
}

impl<'a> GalaxyClaim<'a> {
    fn new(origin_galaxy_id: &str, shared: &'a Shared) -> Option<Self> {
        let claimed = shared
            .connected_galaxies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(origin_galaxy_id.to_owned());
        claimed.then(|| Self {
            origin_galaxy_id: origin_galaxy_id.to_owned(),
            shared,
        })
    }
}

impl Drop for GalaxyClaim<'_> {
    fn drop(&mut self) {
        self.shared
            .connected_galaxies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.origin_galaxy_id);
    }
}

struct FrameWriter {
    sink: SplitSink<WebSocketStream<TcpStream>, Message>,
    format: WireFormat,
    next_seq: u64,
}

impl FrameWriter {
    async fn send(&mut self, frame: Outbound) -> Result<(), tungstenite::Error> {
        let envelope = SgEnvelope::new(self.next_seq, frame.visit_id, frame.payload);
        let encoded = match self.format.encode(&envelope) {
            Ok(encoded) => encoded,
            Err(error) => {
                tracing::error!(%error, "dropped a frame that could not be encoded");
                return Ok(());
            }
        };
        self.next_seq += 1;
        let message = match self.format {
            WireFormat::Protobuf => Message::Binary(encoded),
            WireFormat::Json => Message::Text(String::from_utf8(encoded).map_err(|_| {
                tungstenite::Error::Utf8 // serde_json only writes UTF-8.
            })?),
        };
        self.sink.send(message).await
    }
}

struct FrameReader {
    stream: SplitStream<WebSocketStream<TcpStream>>,
    format: WireFormat,
}

impl FrameReader {
    /// Reads the next envelope of the supported protocol version.
    async fn next(&mut self) -> Result<SgEnvelope, End> {
        let malformed =
            |detail: String| End::Rejected(ErrorResponse::new(ErrorCode::MalformedFrame, detail));
        let message = loop {
            match self.stream.next().await {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) | None => return Err(End::PeerClosed),
                Some(Ok(message)) => break message,
                Some(Err(
                    error @ (tungstenite::Error::Capacity(_)
                    | tungstenite::Error::Protocol(_)
                    | tungstenite::Error::Utf8),
                )) => return Err(malformed(error.to_string())),
                Some(Err(_)) => return Err(End::PeerClosed),
            }
        };
        let frame = match (self.format, &message) {
            (WireFormat::Protobuf, Message::Binary(frame)) => frame.as_slice(),
            (WireFormat::Json, Message::Text(frame)) => frame.as_bytes(),
            (WireFormat::Protobuf, _) => {
                return Err(malformed(
                    "expected a binary message holding Protobuf".into(),
                ))
            }
            (WireFormat::Json, _) => {
                return Err(malformed("expected a text message holding JSON".into()))
            }
        };
        let envelope = self
            .format
            .decode(frame)
            .map_err(|error| malformed(error.to_string()))?;
        if envelope.protocol_version != PROTOCOL_VERSION {
            return Err(End::Rejected(
                ErrorResponse::new(
                    ErrorCode::ProtocolVersionMismatch,
                    format!(
                        "this Shared Core speaks protocol version {PROTOCOL_VERSION}, not {}",
                        envelope.protocol_version
                    ),
                )
                .in_reply_to(envelope.seq),
            ));
        }
        Ok(envelope)
    }
}

fn millis(duration: Duration) -> u32 {
    duration.as_millis().try_into().unwrap_or(u32::MAX)
}
