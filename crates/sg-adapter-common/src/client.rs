//! Async `Shared Core` WebSocket client (`SgAdapterClient`) for Origin Adapters.
//!
//! Connects to a `Shared Core` gateway over `tokio-tungstenite` in either [`WireFormat::Protobuf`]
//! (binary WebSocket frames) or [`WireFormat::Json`] (`?format=json`, text WebSocket frames),
//! performs the authenticated `AdapterHello` -> `CoreWelcome` handshake, sends/receives
//! [`SgEnvelope`] frames, tracks active visits, and exposes a clean local Origin kill-switch
//! (`disconnect_all()`). Every write is bounded in time, so a `Shared Core` that stops reading
//! cannot hold up its Origin Adapter.
//!
//! `wss://` connections check the server's certificate against the Mozilla root certificates.
//! Plaintext `ws://` is for a `Shared Core` on the same host.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, Once, PoisonError};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use sg_modules::{ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1};
use sg_proto::{
    AdapterHello, AssetPackClaim, CoreWelcome, EnterSpaceRequest, ErrorResponse, EventKinds,
    Heartbeat, LeaveSpace, Payload, SgEnvelope, StreamManifestDescriptor, VisitReady, WireError,
    WireFormat, PROTOCOL_VERSION,
};
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::{timeout, timeout_at, Instant};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::Uri;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{connect_async_with_config, MaybeTlsStream, WebSocketStream};

use crate::entry::{EntryController, ReturnAction};
use crate::installed::InstalledFiles;

type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;
type WsSink = SplitSink<WsStream, Message>;
type WsSource = SplitStream<WsStream>;

/// The credential that proves which Origin Galaxy an adapter speaks for, as issued by
/// `shared-core mint-adapter-token`. It never appears in debug output.
#[derive(Clone, PartialEq, Eq)]
pub struct AdapterToken(String);

impl AdapterToken {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<T: Into<String>> From<T> for AdapterToken {
    fn from(token: T) -> Self {
        Self(token.into())
    }
}

impl fmt::Debug for AdapterToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AdapterToken(..)")
    }
}

/// Configuration for connecting an Origin Adapter to a `Shared Core`.
#[derive(Clone, Debug)]
pub struct AdapterClientConfig {
    /// WebSocket URL of the `Shared Core` gateway: `wss://`, or `ws://` on the same host (e.g.
    /// `"ws://127.0.0.1:9000"`).
    pub url: String,
    /// Permits plaintext `ws://` to other hosts. Whoever can read that traffic can take the adapter
    /// token and visit tokens from it, so set this only for a network that is otherwise protected.
    pub allow_non_loopback_plaintext: bool,
    /// Envelope wire encoding (`WireFormat::Protobuf` or `WireFormat::Json`).
    pub wire_format: WireFormat,
    /// Unique identifier for the Origin Galaxy (e.g. `"restoration"`, `"swg-source"`).
    pub origin_galaxy_id: String,
    /// Adapter token for `origin_galaxy_id`. The `Shared Core` checks it on every connection, so it
    /// must still be valid when the adapter reconnects.
    pub auth_token: AdapterToken,
    /// Human-readable adapter name reported in `AdapterHello`.
    pub adapter_name: String,
    /// Adapter version string reported in `AdapterHello`.
    pub adapter_version: String,
    /// The Capabilities and Script Modules that the Origin Galaxy supports (must include
    /// `"sg.shared.capability.spatial.v1"`). Each one needs a handler: see
    /// [`with_handler`](Self::with_handler).
    pub supports: Vec<String>,
    /// The Capabilities and Script Modules that this adapter implements.
    pub handled: BTreeSet<String>,
    /// Asset packs that the galaxy's own client files include (e.g.
    /// `["sg.shared.assets.classic_base.v1"]`).
    pub asset_packs: Vec<String>,
    /// What the galaxy has agreed to hear of in a `SpaceNotification`. The client drops every other
    /// one, so with none of them it hears of nothing.
    pub event_kinds: EventKinds,
    /// Signed asset packs that the galaxy publishes so that players of other galaxies can see its
    /// characters as they are. Each is named `<origin_galaxy_id>.shared.assets.<name>.v<N>`.
    pub published_packs: Vec<StreamManifestDescriptor>,
    /// What else those files include. Its worlds are declared like `asset_packs`.
    pub installed: Arc<InstalledFiles>,
    /// Timeout for the WebSocket upgrade and `AdapterHello` -> `CoreWelcome` handshake.
    pub handshake_timeout: Duration,
    /// How long one frame may take to be handed to the network. When it runs out, the connection
    /// counts as lost.
    pub send_timeout: Duration,
    /// How long [`SgAdapterClient::disconnect_all`] tries to close the connection cleanly.
    pub close_timeout: Duration,
}

impl AdapterClientConfig {
    /// Creates a config declaring `sg.shared.capability.spatial.v1` and
    /// `sg.shared.assets.classic_base.v1` over Protobuf.
    pub fn new(
        url: impl Into<String>,
        origin_galaxy_id: impl Into<String>,
        adapter_name: impl Into<String>,
        auth_token: impl Into<AdapterToken>,
    ) -> Self {
        Self {
            url: url.into(),
            allow_non_loopback_plaintext: false,
            wire_format: WireFormat::Protobuf,
            origin_galaxy_id: origin_galaxy_id.into(),
            auth_token: auth_token.into(),
            adapter_name: adapter_name.into(),
            adapter_version: env!("CARGO_PKG_VERSION").to_owned(),
            supports: vec![SYS_SPATIAL_V1.to_owned()],
            handled: BTreeSet::from([SYS_SPATIAL_V1.to_owned()]),
            asset_packs: vec![ASSETS_CLASSIC_BASE_V1.to_owned()],
            event_kinds: EventKinds::default(),
            published_packs: Vec::new(),
            installed: Arc::default(),
            handshake_timeout: Duration::from_secs(10),
            send_timeout: Duration::from_secs(2),
            close_timeout: Duration::from_secs(1),
        }
    }

    pub fn with_wire_format(mut self, wire_format: WireFormat) -> Self {
        self.wire_format = wire_format;
        self
    }

    /// See [`allow_non_loopback_plaintext`](Self::allow_non_loopback_plaintext).
    pub fn with_non_loopback_plaintext(mut self, allow: bool) -> Self {
        self.allow_non_loopback_plaintext = allow;
        self
    }

    pub fn with_adapter_version(mut self, version: impl Into<String>) -> Self {
        self.adapter_version = version.into();
        self
    }

    /// Says what the Origin Galaxy supports, in place of what was said before. What has a handler
    /// from [`with_handler`](Self::with_handler) stays, whichever of the two is called first.
    pub fn with_support<I, S>(mut self, supports: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.supports = supports.into_iter().map(Into::into).collect();
        // Everyone handles this one, so that says nothing of what the galaxy wants to declare.
        let handled = self.handled.iter().filter(|id| *id != SYS_SPATIAL_V1);
        for id in handled {
            if !self.supports.contains(id) {
                self.supports.push(id.clone());
            }
        }
        self
    }

    /// Declares support for a Capability or Script Module whose `ModuleFrame`s the user of the
    /// client handles.
    pub fn with_handler(mut self, id: impl Into<String>) -> Self {
        let id = id.into();
        if !self.supports.contains(&id) {
            self.supports.push(id.clone());
        }
        self.handled.insert(id);
        self
    }

    pub fn with_asset_packs<I, S>(mut self, packs: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.asset_packs = packs.into_iter().map(Into::into).collect();
        self
    }

    /// See [`event_kinds`](Self::event_kinds).
    pub fn with_event_kinds(mut self, event_kinds: EventKinds) -> Self {
        self.event_kinds = event_kinds;
        self
    }

    /// See [`published_packs`](Self::published_packs).
    pub fn with_published_packs(
        mut self,
        packs: impl IntoIterator<Item = StreamManifestDescriptor>,
    ) -> Self {
        self.published_packs = packs.into_iter().collect();
        self
    }

    pub fn with_installed(mut self, files: InstalledFiles) -> Self {
        self.installed = Arc::new(files);
        self
    }

    /// Every asset pack that the galaxy's own client files include, with the worlds among them.
    pub fn all_asset_packs(&self) -> BTreeSet<String> {
        let worlds = self.installed.worlds.keys();
        self.asset_packs.iter().chain(worlds).cloned().collect()
    }

    pub fn with_handshake_timeout(mut self, handshake_timeout: Duration) -> Self {
        self.handshake_timeout = handshake_timeout;
        self
    }

    pub fn with_send_timeout(mut self, send_timeout: Duration) -> Self {
        self.send_timeout = send_timeout;
        self
    }

    pub fn with_close_timeout(mut self, close_timeout: Duration) -> Self {
        self.close_timeout = close_timeout;
        self
    }

    /// Checks that the adapter declares support only for what it implements. The `Shared Core`
    /// admits an adapter on the strength of what it declares.
    pub fn check_support(&self) -> Result<(), ClientError> {
        match self.supports.iter().find(|id| !self.handled.contains(*id)) {
            Some(id) => Err(ClientError::Unhandled(id.clone())),
            None => Ok(()),
        }
    }
}

/// An active visit currently tracked on this Origin Adapter connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveVisit {
    pub visit_id: u64,
    pub space_id: String,
}

/// Summary returned by [`SgAdapterClient::disconnect_all`] (the local Origin kill-switch).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DisconnectReport {
    /// Visits that were active when the kill-switch triggered and require local Origin cleanup.
    pub terminated_visits: Vec<ActiveVisit>,
    /// Whether a clean WebSocket close frame was successfully sent before shutting down.
    pub clean_close_sent: bool,
}

/// Errors produced by [`SgAdapterClient`].
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("no handler is registered for `{0}`, which the adapter declares support for")]
    Unhandled(String),

    #[error(
        "refusing to send tokens to `{0}` in plaintext: use a `wss://` URL, or set \
         `allow_non_loopback_plaintext` if the network is otherwise protected"
    )]
    PlaintextRefused(String),

    #[error("WebSocket transport error: {0}")]
    WebSocket(#[from] tungstenite::Error),

    #[error("wire codec error: {0}")]
    Wire(#[from] WireError),

    #[error("handshake timed out after {0:?}")]
    HandshakeTimeout(Duration),

    #[error("Shared Core did not take a frame within {0:?}")]
    SendTimeout(Duration),

    #[error("Shared Core rejected AdapterHello ({}): {}", .0.code, .0.message)]
    HandshakeRejected(ErrorResponse),

    #[error("unexpected handshake response from Shared Core: {0}")]
    UnexpectedHandshake(String),

    #[error("invalid CoreWelcome: {0}")]
    InvalidWelcome(String),

    #[error("protocol version mismatch: expected {expected}, got {actual}")]
    ProtocolVersionMismatch { expected: u32, actual: u32 },

    #[error("unexpected WebSocket message type for {0:?} wire format")]
    UnexpectedMessageType(WireFormat),

    #[error("frame size {actual} bytes exceeds CoreWelcome max_frame_bytes ({max})")]
    FrameTooLarge { actual: usize, max: u32 },

    #[error("Shared Core connection is closed")]
    Disconnected,
}

/// The sending half of a connection.
struct Writer {
    sink: AsyncMutex<Option<WsSink>>,
    connected: AtomicBool,
    send_timeout: Duration,
    /// Since when the network has not taken a frame. Outlives a `send` that its caller abandons, so
    /// that retrying does not put off the timeout.
    blocked_since: StdMutex<Option<Instant>>,
}

impl Writer {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    fn mark_disconnected(&self) {
        self.connected.store(false, Ordering::Release);
    }

    /// Hands one message to the network. A failure or a timeout ends the connection, because part
    /// of the message may be on its way.
    async fn send(&self, message: Message) -> Result<(), ClientError> {
        let send = async {
            let mut guard = self.sink.lock().await;
            let sink = guard.as_mut().ok_or(ClientError::Disconnected)?;
            Ok(sink.send(message).await?)
        };
        let blocked_since = *self
            .blocked_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert_with(Instant::now);
        let result = timeout_at(blocked_since + self.send_timeout, send)
            .await
            .unwrap_or(Err(ClientError::SendTimeout(self.send_timeout)));
        *self
            .blocked_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        if result.is_err() {
            self.mark_disconnected();
        }
        result
    }

    /// Closes the connection, and returns whether the close frame went out in time.
    async fn close(&self, close_timeout: Duration, reason: &'static str) -> bool {
        self.mark_disconnected();
        let mut sent = false;
        let close = async {
            let Some(mut sink) = self.sink.lock().await.take() else {
                return;
            };
            let frame = CloseFrame {
                code: CloseCode::Normal,
                reason: reason.into(),
            };
            sent = sink.send(Message::Close(Some(frame))).await.is_ok();
            let _ = sink.close().await;
        };
        let _ = timeout(close_timeout, close).await;
        sent
    }
}

/// Async multiplexed client connecting one Origin Adapter to a `Shared Core` gateway.
pub struct SgAdapterClient {
    origin_galaxy_id: String,
    wire_format: WireFormat,
    welcome: CoreWelcome,
    next_seq: AtomicU64,
    writer: Writer,
    close_timeout: Duration,
    event_kinds: EventKinds,
    reader: WsSource,
    active_visits: StdMutex<BTreeMap<u64, ActiveVisit>>,
}

impl SgAdapterClient {
    /// Connects to the `Shared Core` WebSocket endpoint, sends `AdapterHello`, and validates
    /// `CoreWelcome`.
    ///
    /// Fails without connecting if the config declares support for something nothing handles, or if
    /// its URL would send tokens to another host in plaintext.
    pub async fn connect(config: AdapterClientConfig) -> Result<Self, ClientError> {
        config.check_support()?;
        let handshake_timeout = config.handshake_timeout;
        timeout(handshake_timeout, Self::handshake(config))
            .await
            .map_err(|_| ClientError::HandshakeTimeout(handshake_timeout))?
    }

    async fn handshake(config: AdapterClientConfig) -> Result<Self, ClientError> {
        let request = build_gateway_url(&config.url, config.wire_format).into_client_request()?;
        if request.uri().scheme_str() == Some("wss") {
            install_crypto_provider();
        } else if !config.allow_non_loopback_plaintext && !is_loopback(request.uri()) {
            let host = request.uri().host().unwrap_or_default();
            return Err(ClientError::PlaintextRefused(host.to_owned()));
        }
        let disable_nagle = true;
        let (ws_stream, _response) =
            connect_async_with_config(request, None, disable_nagle).await?;
        let (mut sink, mut stream) = ws_stream.split();

        let asset_packs = config.all_asset_packs().into_iter().collect();
        let hello = SgEnvelope::new(
            1,
            0,
            AdapterHello {
                origin_galaxy_id: config.origin_galaxy_id.clone(),
                adapter_name: config.adapter_name,
                adapter_version: config.adapter_version,
                supports: config.supports,
                asset_packs,
                auth_token: config.auth_token.0,
                published_packs: config.published_packs,
            },
        );
        sink.send(encode_ws_envelope(config.wire_format, &hello, None)?)
            .await?;

        let welcome_envelope = read_ws_envelope(&mut stream, None, config.wire_format)
            .await?
            .ok_or_else(|| {
                ClientError::UnexpectedHandshake("connection closed before CoreWelcome".into())
            })?;

        let welcome = match welcome_envelope.payload {
            Some(Payload::CoreWelcome(welcome)) => {
                if welcome.max_frame_bytes == 0 {
                    return Err(ClientError::InvalidWelcome(
                        "max_frame_bytes must be greater than 0".into(),
                    ));
                }
                welcome
            }
            Some(Payload::ErrorResponse(error)) => {
                return Err(ClientError::HandshakeRejected(error));
            }
            other => {
                return Err(ClientError::UnexpectedHandshake(format!(
                    "expected CoreWelcome, got {other:?}"
                )));
            }
        };

        Ok(Self {
            origin_galaxy_id: config.origin_galaxy_id,
            wire_format: config.wire_format,
            welcome,
            next_seq: AtomicU64::new(2),
            writer: Writer {
                sink: AsyncMutex::new(Some(sink)),
                connected: AtomicBool::new(true),
                send_timeout: config.send_timeout,
                blocked_since: StdMutex::new(None),
            },
            close_timeout: config.close_timeout,
            event_kinds: config.event_kinds,
            reader: stream,
            active_visits: StdMutex::new(BTreeMap::new()),
        })
    }

    /// Returns the validated [`CoreWelcome`] negotiated during handshake.
    pub fn welcome(&self) -> &CoreWelcome {
        &self.welcome
    }

    /// Returns the [`WireFormat`] negotiated for this connection.
    pub fn wire_format(&self) -> WireFormat {
        self.wire_format
    }

    /// Returns the Origin Galaxy ID declared in `AdapterHello`.
    pub fn origin_galaxy_id(&self) -> &str {
        &self.origin_galaxy_id
    }

    /// Returns `true` if the upstream connection has not been closed or killed.
    pub fn is_connected(&self) -> bool {
        self.writer.is_connected()
    }

    /// Returns a snapshot of all currently tracked active visits.
    pub fn active_visits(&self) -> Vec<ActiveVisit> {
        self.active_visits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    /// Manually registers an active visit (useful if the caller parses `EnterSpaceResp` externally).
    pub fn register_visit(&self, visit_id: u64, space_id: impl Into<String>) {
        self.active_visits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(
                visit_id,
                ActiveVisit {
                    visit_id,
                    space_id: space_id.into(),
                },
            );
    }

    /// Removes a tracked visit by `visit_id`.
    pub fn remove_visit(&self, visit_id: u64) -> Option<ActiveVisit> {
        self.active_visits
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&visit_id)
    }

    /// Wraps `payload` in an [`SgEnvelope`] with the next monotonic sequence number and sends it.
    pub async fn send_payload(
        &self,
        visit_id: u64,
        payload: impl Into<Payload>,
    ) -> Result<u64, ClientError> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let envelope = SgEnvelope::new(seq, visit_id, payload);
        self.send_envelope(envelope).await?;
        Ok(seq)
    }

    /// Sends a pre-built [`SgEnvelope`] over the WebSocket connection.
    ///
    /// Takes at most the configured `send_timeout`, after which the connection is lost.
    pub async fn send_envelope(&self, envelope: SgEnvelope) -> Result<(), ClientError> {
        if !self.is_connected() {
            return Err(ClientError::Disconnected);
        }
        let message = encode_ws_envelope(
            self.wire_format,
            &envelope,
            Some(self.welcome.max_frame_bytes),
        )?;
        self.writer.send(message).await
    }

    /// Sends a connection-level `Heartbeat` frame.
    pub async fn send_heartbeat(&self, nonce: u64, sent_at_ms: u64) -> Result<u64, ClientError> {
        self.send_payload(0, Heartbeat { nonce, sent_at_ms }).await
    }

    /// Sends an `EnterSpaceRequest` frame and returns its assigned `seq`.
    pub async fn enter_space(&self, request: EnterSpaceRequest) -> Result<u64, ClientError> {
        self.send_payload(0, request).await
    }

    /// Sends a `VisitReady` frame for a deferred `visit_id`, transitioning it to active. Its client has got
    /// `acquired_packs` since it was let in, each with the fingerprint of all its files.
    pub async fn visit_ready(
        &self,
        visit_id: u64,
        acquired_packs: Vec<AssetPackClaim>,
    ) -> Result<u64, ClientError> {
        self.send_payload(visit_id, VisitReady { acquired_packs })
            .await
    }

    /// Sends a `LeaveSpace` frame for `visit_id` and removes `visit_id` from active visit tracking.
    pub async fn leave_space(&self, visit_id: u64) -> Result<u64, ClientError> {
        self.remove_visit(visit_id);
        self.send_payload(visit_id, LeaveSpace {}).await
    }

    /// Receives the next [`SgEnvelope`] from the `Shared Core`.
    ///
    /// Automatically replies to WebSocket pings, updates active visit tracking on accepted
    /// `EnterSpaceResp` and `VisitorKicked` frames, and returns `Ok(None)` when the upstream
    /// connection closes cleanly. A `SpaceNotification` that is not one of the configured
    /// [`event_kinds`](AdapterClientConfig::event_kinds) is dropped.
    pub async fn recv(&mut self) -> Result<Option<SgEnvelope>, ClientError> {
        if !self.is_connected() {
            return Ok(None);
        }
        loop {
            let read =
                read_ws_envelope(&mut self.reader, Some(&self.writer), self.wire_format).await;
            match read {
                Ok(Some(envelope)) if !self.may_pass(&envelope) => {}
                Ok(Some(envelope)) => {
                    self.observe_inbound(&envelope);
                    return Ok(Some(envelope));
                }
                Ok(None) => {
                    self.writer.mark_disconnected();
                    return Ok(None);
                }
                Err(err) => {
                    if matches!(err, ClientError::WebSocket(_)) {
                        self.writer.mark_disconnected();
                    }
                    return Err(err);
                }
            }
        }
    }

    fn may_pass(&self, envelope: &SgEnvelope) -> bool {
        let Some(Payload::SpaceNotification(notification)) = &envelope.payload else {
            return true;
        };
        let checked = self.event_kinds.check(notification);
        if let Err(error) = &checked {
            tracing::debug!(visit_id = envelope.visit_id, %error, "dropped a notification");
        }
        checked.is_ok()
    }

    fn observe_inbound(&self, envelope: &SgEnvelope) {
        match &envelope.payload {
            Some(Payload::EnterSpaceResp(resp))
                if resp.rejection.is_none() && resp.visit_id != 0 =>
            {
                self.register_visit(resp.visit_id, resp.space_id.clone());
            }
            Some(Payload::VisitorKicked(_)) if envelope.visit_id != 0 => {
                self.remove_visit(envelope.visit_id);
            }
            _ => {}
        }
    }

    /// Local Origin kill-switch: closes the upstream `Shared Core` WebSocket connection and drains
    /// all tracked active visits for immediate local cleanup.
    ///
    /// Takes at most the configured `close_timeout`, even if the `Shared Core` has stopped reading.
    pub async fn disconnect_all(&mut self) -> DisconnectReport {
        let clean_close_sent = self
            .writer
            .close(self.close_timeout, "origin kill-switch")
            .await;
        let terminated_visits = self.drain_active_visits();
        DisconnectReport {
            terminated_visits,
            clean_close_sent,
        }
    }

    /// Local Origin kill-switch integrated with [`EntryController`]: closes the upstream
    /// connection, drains tracked visits, and transitions every visiting/parked character back to
    /// its Origin Galaxy checkpoint.
    pub async fn disconnect_all_with_entry(
        &mut self,
        entry: &mut EntryController,
    ) -> (DisconnectReport, Vec<ReturnAction>) {
        let report = self.disconnect_all().await;
        let actions = entry.handle_origin_kill_switch();
        (report, actions)
    }

    /// Handles an unexpected `Shared Core` crash/disconnect: marks disconnected, drains active
    /// visits, and produces restore actions for every visiting/parked character in `entry`.
    pub fn handle_upstream_disconnect(
        &mut self,
        entry: &mut EntryController,
    ) -> (Vec<ActiveVisit>, Vec<ReturnAction>) {
        self.writer.mark_disconnected();
        let visits = self.drain_active_visits();
        let actions = entry.handle_core_disconnect();
        (visits, actions)
    }

    fn drain_active_visits(&self) -> Vec<ActiveVisit> {
        let mut guard = self
            .active_visits
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *guard).into_values().collect()
    }
}

/// Gives rustls its cryptography, unless the process has already chosen another provider.
fn install_crypto_provider() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Whether a URL names this host as `localhost` or by a loopback address.
fn is_loopback(uri: &Uri) -> bool {
    let host = uri.host().unwrap_or_default();
    if let Some(ipv6) = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')) {
        return ipv6.parse().is_ok_and(|ip: Ipv6Addr| ip.is_loopback());
    }
    host.eq_ignore_ascii_case("localhost")
        || host.parse().is_ok_and(|ip: Ipv4Addr| ip.is_loopback())
}

fn build_gateway_url(base_url: &str, wire_format: WireFormat) -> String {
    match wire_format {
        WireFormat::Protobuf => base_url.to_owned(),
        WireFormat::Json => {
            if base_url.contains("format=json") {
                base_url.to_owned()
            } else if base_url.contains('?') {
                format!("{base_url}&format=json")
            } else {
                format!("{base_url}?format=json")
            }
        }
    }
}

fn encode_ws_envelope(
    wire_format: WireFormat,
    envelope: &SgEnvelope,
    max_frame_bytes: Option<u32>,
) -> Result<Message, ClientError> {
    let encoded = wire_format.encode(envelope)?;
    if let Some(max) = max_frame_bytes {
        if encoded.len() > max as usize {
            return Err(ClientError::FrameTooLarge {
                actual: encoded.len(),
                max,
            });
        }
    }
    Ok(match wire_format {
        WireFormat::Protobuf => Message::Binary(encoded),
        WireFormat::Json => Message::Text(
            String::from_utf8(encoded).expect("serde_json always produces valid UTF-8"),
        ),
    })
}

async fn read_ws_envelope(
    stream: &mut WsSource,
    writer: Option<&Writer>,
    wire_format: WireFormat,
) -> Result<Option<SgEnvelope>, ClientError> {
    loop {
        match stream.next().await {
            None => return Ok(None),
            Some(Ok(Message::Close(_))) => return Ok(None),
            Some(Ok(Message::Pong(_))) => continue,
            Some(Ok(Message::Ping(payload))) => {
                if let Some(writer) = writer {
                    writer.send(Message::Pong(payload)).await?;
                }
                continue;
            }
            Some(Ok(Message::Frame(_))) => continue,
            Some(Ok(message)) => {
                let bytes = match (wire_format, &message) {
                    (WireFormat::Protobuf, Message::Binary(data)) => data.as_slice(),
                    (WireFormat::Json, Message::Text(text)) => text.as_bytes(),
                    _ => return Err(ClientError::UnexpectedMessageType(wire_format)),
                };
                let envelope = wire_format.decode(bytes)?;
                if envelope.protocol_version != PROTOCOL_VERSION {
                    return Err(ClientError::ProtocolVersionMismatch {
                        expected: PROTOCOL_VERSION,
                        actual: envelope.protocol_version,
                    });
                }
                return Ok(Some(envelope));
            }
            Some(Err(err)) => return Err(ClientError::WebSocket(err)),
        }
    }
}
