//! Listening, configuration and shutdown.

use std::collections::HashSet;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::net::{lookup_host, TcpListener, ToSocketAddrs};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::connection;
use crate::handler::{GatewayHandler, NoSpaces};

#[derive(Clone)]
pub struct GatewayConfig {
    /// Receives everything that is not connection management.
    pub handler: Arc<dyn GatewayHandler>,
    /// Heartbeat interval requested from Origin Adapters. Keep it well below `idle_timeout`.
    pub heartbeat_interval: Duration,
    /// How long a connection may go without sending an envelope before it is dropped. WebSocket pings
    /// do not count.
    pub idle_timeout: Duration,
    /// How long a new connection may take over each of the WebSocket upgrade and `AdapterHello`.
    pub handshake_timeout: Duration,
    /// Largest accepted inbound message.
    pub max_frame_bytes: u32,
    /// How much may wait for a slow Origin Adapter before it is disconnected: single frames, or all
    /// the frames that one thing brings about. So whoever enters a busy Shared Space is shown all
    /// of it, however much that is.
    pub outbound_queue_frames: usize,
    /// Allows listening beyond loopback. The gateway speaks plaintext WebSocket, so set this only
    /// when an external TLS terminator is the one thing that can reach the address.
    pub allow_non_loopback_plaintext: bool,
}

impl GatewayConfig {
    pub fn new(handler: impl GatewayHandler) -> Self {
        Self {
            handler: Arc::new(handler),
            heartbeat_interval: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            handshake_timeout: Duration::from_secs(10),
            max_frame_bytes: 256 * 1024,
            outbound_queue_frames: 1024,
            allow_non_loopback_plaintext: false,
        }
    }
}

/// A gateway with no Shared Spaces behind it.
impl Default for GatewayConfig {
    fn default() -> Self {
        Self::new(NoSpaces)
    }
}

/// State shared by every connection.
pub(crate) struct Shared {
    pub config: GatewayConfig,
    pub connected_galaxies: Mutex<HashSet<String>>,
    pub next_connection_id: AtomicU64,
}

/// A running gateway. Dropping it stops the gateway without waiting for connections to close.
pub struct GatewayServer {
    local_addr: SocketAddr,
    stop: watch::Sender<()>,
    accept_loop: JoinHandle<()>,
}

impl GatewayServer {
    /// Starts accepting Origin Adapters. Bind to port 0 for an ephemeral port.
    ///
    /// Fails with [`io::ErrorKind::InvalidInput`] if `addr` resolves to anything but loopback and
    /// [`GatewayConfig::allow_non_loopback_plaintext`] is not set.
    pub async fn bind(addr: impl ToSocketAddrs, config: GatewayConfig) -> io::Result<Self> {
        let addrs: Vec<SocketAddr> = lookup_host(addr).await?.collect();
        let exposed = addrs.iter().find(|addr| !addr.ip().is_loopback());
        if let (Some(exposed), false) = (exposed, config.allow_non_loopback_plaintext) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to serve plaintext WebSocket on non-loopback address {exposed}: TLS \
                     is required outside loopback. Bind to loopback, or set \
                     `allow_non_loopback_plaintext` if an external TLS terminator fronts this address"
                ),
            ));
        }
        let listener = TcpListener::bind(addrs.as_slice()).await?;
        let local_addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            config,
            connected_galaxies: Mutex::default(),
            next_connection_id: AtomicU64::new(1),
        });
        // Nothing is ever sent: dropping the sender is the stop signal.
        let (stop, stopped) = watch::channel(());
        let accept_loop = tokio::spawn(accept(listener, shared, stopped));
        tracing::info!(%local_addr, "gateway listening");
        Ok(Self {
            local_addr,
            stop,
            accept_loop,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Stops accepting, closes every connection and waits until all of them have been cleaned up, and
    /// the handler has stopped.
    pub async fn shutdown(self) {
        drop(self.stop);
        if let Err(error) = self.accept_loop.await {
            tracing::error!(%error, "gateway accept loop failed");
        }
    }
}

async fn accept(listener: TcpListener, shared: Arc<Shared>, mut stopped: watch::Receiver<()>) {
    let mut connections = JoinSet::new();
    let sweep_period = (shared.config.heartbeat_interval / 2)
        .clamp(Duration::from_millis(50), Duration::from_secs(1));
    let mut sweep_tick = tokio::time::interval(sweep_period);
    sweep_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = stopped.changed() => break,
            _ = sweep_tick.tick() => shared.config.handler.tick(),
            Some(finished) = connections.join_next() => log_panic(finished),
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    let shared = shared.clone();
                    let stopped = stopped.clone();
                    connections.spawn(connection::serve(stream, peer, shared, stopped));
                }
                Err(error) => {
                    // Typically out of file descriptors; retrying at once would spin.
                    tracing::warn!(%error, "could not accept a connection");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
        }
    }
    drop(listener);
    while let Some(finished) = connections.join_next().await {
        log_panic(finished);
    }
    log_panic(tokio::task::spawn_blocking(move || shared.config.handler.stop()).await);
}

fn log_panic(finished: Result<(), tokio::task::JoinError>) {
    if let Err(error) = finished {
        tracing::error!(%error, "a task of the gateway failed");
    }
}
