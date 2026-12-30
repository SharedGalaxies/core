//! Live TCP connections from a Shared Space to its Origin Runners.
//!
//! Each Shared Space with scripts owns a [`SpaceRunners`] on its script thread. Outgoing messages
//! are queued into a bounded per-Runner channel and flushed by a dedicated writer thread so slow
//! sockets never stall the script thread's decision loop. One reader thread per connected Runner
//! reads newline-delimited JSON frames and posts them to the space's [`JobQueue`]. All mutations
//! to [`RunnerSession`] stay single-threaded on the script thread.
//!
//! Transport assumption: `sg-runner` v1 over plain TCP assumes a trusted local/loopback link or
//! an externally authenticated/encrypted tunnel (such as mTLS or WireGuard). The v1 Handshake
//! verifies protocol version, space/origin identity, epoch, and pinned Catalog digest, not
//! transport authentication.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sg_runner::{
    CatalogSnapshot, Message, ProposedEffects, RunnerSession, SessionError, MAX_MESSAGE_BYTES,
};
use sg_script::HostError;

use crate::scripts::{Job, JobQueue, ScriptsError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const IO_SLICE: Duration = Duration::from_millis(100);
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const INITIAL_BACKOFF: Duration = Duration::from_millis(250);
const MAX_BACKOFF: Duration = Duration::from_secs(5);
/// Maximum encoded outbound frames buffered per Runner before disconnecting as slow/stalled.
const MAX_OUTBOUND_FRAMES: usize = 64;

/// A pinned Origin Galaxy Catalog and optional TCP address of its live Origin Runner.
///
/// For remote Runner deployments, terminate transport authentication and encryption (e.g. mTLS or
/// WireGuard) outside `sg-runner` v1 TCP; the v1 Handshake pins Catalog agreement only.
#[derive(Clone, Debug)]
pub struct RunnerEndpoint {
    pub catalog: Arc<CatalogSnapshot>,
    /// TCP `host:port` of a live Origin Runner, or `None` when pinning only client presentation.
    pub address: Option<String>,
    /// Extra asset-pack paths known to be present on every client of this Origin Galaxy.
    pub pack_files: BTreeSet<String>,
}

impl RunnerEndpoint {
    /// A live Origin Runner reachable over TCP with a pinned Catalog.
    pub fn live(catalog: Arc<CatalogSnapshot>, address: impl Into<String>) -> Self {
        Self {
            catalog,
            address: Some(address.into()),
            pack_files: BTreeSet::new(),
        }
    }

    /// A client-only Origin Catalog pinned without a live Origin Runner process.
    pub fn catalog_only(catalog: Arc<CatalogSnapshot>) -> Self {
        Self {
            catalog,
            address: None,
            pack_files: BTreeSet::new(),
        }
    }

    pub fn with_pack_files(mut self, files: BTreeSet<String>) -> Self {
        self.pack_files = files;
        self
    }
}

/// Coordinates clean shutdown across reconnectors and in-progress handshake sockets.
#[derive(Default)]
pub(crate) struct ShutdownSignal {
    state: Mutex<ShutdownState>,
    changed: Condvar,
}

#[derive(Default)]
struct ShutdownState {
    closed: bool,
    /// Sockets currently performing a handshake so `close()` interrupts them immediately.
    in_flight: Vec<(u64, TcpStream)>,
    next_token: u64,
}

impl ShutdownSignal {
    pub(crate) fn close(&self) {
        let sockets: Vec<TcpStream> = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            state.in_flight.drain(..).map(|(_, s)| s).collect()
        };
        for socket in sockets {
            let _ = socket.shutdown(Shutdown::Both);
        }
        self.changed.notify_all();
    }

    fn is_closed(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .closed
    }

    /// Registers a socket performing handshake I/O so shutdown interrupts it promptly.
    /// Returns `None` if shutdown has already begun (after shutting down `stream`).
    fn track_in_flight(&self, stream: &TcpStream) -> io::Result<Option<u64>> {
        let cloned = stream.try_clone()?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            drop(state);
            let _ = cloned.shutdown(Shutdown::Both);
            return Ok(None);
        }
        state.next_token += 1;
        let token = state.next_token;
        state.in_flight.push((token, cloned));
        Ok(Some(token))
    }

    fn untrack_in_flight(&self, token: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.in_flight.retain(|(id, _)| *id != token);
    }

    /// Waits for `duration`, returning `true` if shutdown was signalled.
    fn wait(&self, duration: Duration) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return true;
        }
        let deadline = Instant::now() + duration;
        while !state.closed {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, _) = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner);
            state = next;
        }
        state.closed
    }
}

struct RunnerLink {
    address: String,
    session: RunnerSession,
    conn_id: u64,
    stream: Option<TcpStream>,
    outbound: Option<SyncSender<Vec<u8>>>,
    reader: Option<JoinHandle<()>>,
    writer: Option<JoinHandle<()>>,
    reconnector: Option<JoinHandle<()>>,
    /// Set immediately by the script thread on local write/protocol failure.
    dead: bool,
    /// Shared with reader/writer threads so any I/O failure immediately invalidates queued frames
    /// and blocks authoritative commits before `Job::RunnerDisconnected` reaches the script loop.
    conn_failed: Arc<AtomicBool>,
}

impl RunnerLink {
    fn is_dead(&self) -> bool {
        self.dead || self.conn_failed.load(Ordering::Acquire)
    }

    fn close_transport(&mut self) {
        self.outbound.take();
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    fn join_io_threads(&mut self) {
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

/// All pinned Catalogs and live Origin Runner connections owned by one Shared Space's script thread.
pub(crate) struct SpaceRunners {
    space_id: String,
    catalogs: Vec<Arc<CatalogSnapshot>>,
    links: BTreeMap<String, RunnerLink>,
    queue: Arc<JobQueue>,
    shutdown: Arc<ShutdownSignal>,
    next_conn_id: u64,
}

impl SpaceRunners {
    pub fn with_catalogs(
        space_id: String,
        catalogs: Vec<Arc<CatalogSnapshot>>,
        queue: Arc<JobQueue>,
    ) -> Self {
        Self {
            space_id,
            catalogs,
            links: BTreeMap::new(),
            queue,
            shutdown: Arc::new(ShutdownSignal::default()),
            next_conn_id: 1,
        }
    }

    /// Connects and handshakes every live Origin Runner selected for this space.
    ///
    /// Uses the caller-provided `shutdown` signal so gateway/space teardown can interrupt an
    /// in-progress initial Handshake immediately. If any Runner fails to connect or refuses the
    /// pinned Catalog handshake, already-opened connections are shut down cleanly and an error is
    /// returned so the space does not start.
    pub fn connect(
        space_id: String,
        endpoints: &BTreeMap<String, RunnerEndpoint>,
        selected: Option<&BTreeSet<String>>,
        queue: Arc<JobQueue>,
        shutdown: Arc<ShutdownSignal>,
    ) -> Result<Self, ScriptsError> {
        let mut runners = Self {
            space_id,
            catalogs: Vec::new(),
            links: BTreeMap::new(),
            queue,
            shutdown,
            next_conn_id: 1,
        };
        for endpoint in endpoints.values() {
            runners.catalogs.push(endpoint.catalog.clone());
        }
        if let Some(selected) = selected {
            for origin in selected {
                match endpoints.get(origin) {
                    Some(endpoint) if endpoint.address.is_some() => {}
                    Some(_) => {
                        return Err(ScriptsError::Runner(format!(
                            "Origin Galaxy `{origin}` has no live Runner `address` configured"
                        )));
                    }
                    None => {
                        return Err(ScriptsError::Runner(format!(
                            "space selects unknown Origin Runner `{origin}`"
                        )));
                    }
                }
            }
        }

        for (origin, endpoint) in endpoints {
            let Some(address) = &endpoint.address else {
                continue;
            };
            if let Some(selected) = selected {
                if !selected.contains(origin) {
                    continue;
                }
            }
            if let Err(error) = runners.connect_one(origin, address, endpoint.catalog.clone()) {
                runners.shutdown();
                return Err(error);
            }
        }
        Ok(runners)
    }

    fn connect_one(
        &mut self,
        origin: &str,
        address: &str,
        catalog: Arc<CatalogSnapshot>,
    ) -> Result<(), ScriptsError> {
        let mut session = RunnerSession::new(&self.space_id, catalog);
        let handshake = session.take_outbox().into_iter().next().ok_or_else(|| {
            ScriptsError::Runner(format!("no Handshake generated for `{origin}`"))
        })?;
        let (stream, reader_buf, reply) = dial_and_handshake(address, &handshake, &self.shutdown)
            .map_err(|error| {
            ScriptsError::Runner(format!(
                "failed to connect to Origin Runner `{origin}` at `{address}`: {error}"
            ))
        })?;
        session.receive(reply).map_err(|error| {
            let _ = stream.shutdown(Shutdown::Both);
            ScriptsError::Runner(error.to_string())
        })?;
        session.catalog().map_err(|error| {
            let _ = stream.shutdown(Shutdown::Both);
            ScriptsError::Runner(error.to_string())
        })?;

        let conn_id = self.alloc_conn_id();
        let conn_failed = Arc::new(AtomicBool::new(false));
        let (outbound, writer) = spawn_writer(
            &self.space_id,
            origin,
            conn_id,
            stream.try_clone().map_err(|error| {
                let _ = stream.shutdown(Shutdown::Both);
                ScriptsError::Runner(format!(
                    "failed to clone Runner socket for `{origin}`: {error}"
                ))
            })?,
            self.queue.clone(),
            self.shutdown.clone(),
            conn_failed.clone(),
        )?;
        let reader = match spawn_reader(
            &self.space_id,
            origin,
            conn_id,
            reader_buf,
            self.queue.clone(),
            self.shutdown.clone(),
            conn_failed.clone(),
        ) {
            Ok(reader) => reader,
            Err(error) => {
                drop(outbound);
                let _ = stream.shutdown(Shutdown::Both);
                let _ = writer.join();
                return Err(error);
            }
        };

        let mut link = RunnerLink {
            address: address.to_owned(),
            session,
            conn_id,
            stream: Some(stream),
            outbound: Some(outbound),
            reader: Some(reader),
            writer: Some(writer),
            reconnector: None,
            dead: false,
            conn_failed,
        };
        if let Err(error) = flush_outbox(&mut link) {
            link.close_transport();
            link.join_io_threads();
            return Err(ScriptsError::Runner(format!(
                "failed to flush initial outbox for `{origin}`: {error}"
            )));
        }
        self.links.insert(origin.to_owned(), link);
        Ok(())
    }

    fn alloc_conn_id(&mut self) -> u64 {
        let id = self.next_conn_id;
        self.next_conn_id += 1;
        id
    }

    pub fn catalogs(&self) -> Vec<Arc<CatalogSnapshot>> {
        self.catalogs.clone()
    }

    pub fn runner_origins(&self) -> Vec<String> {
        self.links.keys().cloned().collect()
    }

    pub fn is_busy(&self, origin: &str) -> bool {
        self.links
            .get(origin)
            .is_some_and(|link| !link.is_dead() && link.session.is_busy())
    }

    /// Checks whether the connection to `origin` is currently healthy (not failed or resetting).
    /// Checked before authoritative space commits so a dropped link never commits a proposal whose
    /// `CommitDelta` cannot be delivered.
    pub fn ensure_live(&self, origin: &str) -> Result<(), HostError> {
        match self.links.get(origin) {
            Some(link) if !link.is_dead() => Ok(()),
            Some(_) => Err(HostError::Refused(format!(
                "Origin Runner `{origin}` connection failed"
            ))),
            None => Err(HostError::Refused(format!(
                "the space has no Origin Runner of `{origin}`"
            ))),
        }
    }

    #[cfg(test)]
    pub(crate) fn conn_failed_for_test(&self, origin: &str) -> Arc<AtomicBool> {
        self.links[origin].conn_failed.clone()
    }

    fn fail_link(&mut self, origin: &str, reason: String) {
        let Some(link) = self.links.get_mut(origin) else {
            return;
        };
        if link.dead {
            return;
        }
        link.dead = true;
        link.conn_failed.store(true, Ordering::Release);
        link.close_transport();
        let conn_id = link.conn_id;
        self.queue.push(Job::RunnerDisconnected {
            origin: origin.to_owned(),
            conn_id,
            reason,
        });
    }

    /// Runs an action on the [`RunnerSession`] of `origin` and queues its outbox without blocking.
    pub fn with_session<T>(
        &mut self,
        origin: &str,
        action: impl FnOnce(&mut RunnerSession) -> Result<T, SessionError>,
    ) -> Result<T, HostError> {
        let Some(link) = self.links.get_mut(origin) else {
            return Err(HostError::Refused(format!(
                "the space has no Origin Runner of `{origin}`"
            )));
        };
        if link.is_dead() {
            return Err(HostError::Refused(format!(
                "Origin Runner `{origin}` connection is resetting"
            )));
        }
        let result = action(&mut link.session);
        if let Err(io_err) = flush_outbox(link) {
            let reason = format!("write to Origin Runner `{origin}` failed: {io_err}");
            self.fail_link(origin, reason.clone());
            return Err(HostError::Refused(reason));
        }
        result.map_err(|error| HostError::Refused(error.to_string()))
    }

    /// Processes a message received from `origin`'s reader thread.
    ///
    /// Returns `Some(proposed)` when the script runtime should be notified (after dropping any
    /// borrow on [`SpaceRunners`]).
    pub fn on_message(
        &mut self,
        origin: &str,
        conn_id: u64,
        message: Message,
    ) -> Option<ProposedEffects> {
        let link = self.links.get_mut(origin)?;
        if link.conn_id != conn_id || link.is_dead() {
            return None;
        }
        let received = link.session.receive(message);
        let flush_err = flush_outbox(link).err();
        if let Some(io_err) = flush_err {
            let reason = format!("write to Origin Runner `{origin}` failed: {io_err}");
            tracing::warn!(space_id = self.space_id, origin, "{reason}");
            self.fail_link(origin, reason);
            return None;
        }
        match received {
            Ok(proposed) => proposed,
            Err(error) => {
                let reason = error.to_string();
                tracing::warn!(space_id = self.space_id, origin, "{reason}");
                self.fail_link(origin, reason);
                None
            }
        }
    }

    /// Handles a TCP disconnect or protocol reset for `origin`.
    ///
    /// Returns the lost `tx_id`s so the caller can fail their waiting script callbacks, and
    /// spawns a background reconnector thread.
    pub fn on_disconnected(&mut self, origin: &str, conn_id: u64, reason: &str) -> Vec<u64> {
        let Some(link) = self.links.get_mut(origin) else {
            return Vec::new();
        };
        if link.conn_id != conn_id {
            return Vec::new();
        }
        tracing::warn!(
            space_id = self.space_id,
            origin,
            "Origin Runner disconnected: {reason}"
        );
        link.dead = true;
        link.close_transport();
        link.join_io_threads();
        if let Some(reconnector) = link.reconnector.take() {
            let _ = reconnector.join();
        }
        let lost = link.session.reconnect();
        let handshake = link.session.take_outbox().into_iter().next();
        let new_conn_id = self.alloc_conn_id();
        let link = self.links.get_mut(origin).expect("checked above");
        link.conn_id = new_conn_id;
        // Keep `dead = true` while reconnecting so session calls fail fast until Handshake passes.

        if !self.shutdown.is_closed() {
            if let Some(handshake) = handshake {
                let address = link.address.clone();
                let space_id = self.space_id.clone();
                let origin_owned = origin.to_owned();
                let queue = self.queue.clone();
                let shutdown = self.shutdown.clone();
                match thread::Builder::new()
                    .name(format!("runner-reconn {space_id}/{origin_owned}"))
                    .spawn(move || {
                        reconnect_loop(
                            &space_id,
                            &origin_owned,
                            &address,
                            new_conn_id,
                            &handshake,
                            &queue,
                            &shutdown,
                        );
                    }) {
                    Ok(handle) => link.reconnector = Some(handle),
                    Err(error) => {
                        tracing::error!(
                            space_id = self.space_id,
                            origin,
                            %error,
                            "failed to spawn Origin Runner reconnector thread"
                        );
                    }
                }
            }
        }
        lost
    }

    /// Installs a reconnected TCP stream after the background reconnector completes Handshake I/O.
    ///
    /// Returns `true` when the Runner is ready and the caller should call `runtime.reconcile(origin)`.
    pub fn on_reconnected(
        &mut self,
        origin: &str,
        conn_id: u64,
        stream: TcpStream,
        reader_buf: BufReader<TcpStream>,
        reply: Message,
    ) -> bool {
        let Some(link) = self.links.get_mut(origin) else {
            let _ = stream.shutdown(Shutdown::Both);
            return false;
        };
        if link.conn_id != conn_id || self.shutdown.is_closed() {
            let _ = stream.shutdown(Shutdown::Both);
            return false;
        }
        if let Some(reconnector) = link.reconnector.take() {
            let _ = reconnector.join();
        }
        if let Err(error) = link.session.receive(reply) {
            let _ = stream.shutdown(Shutdown::Both);
            let reason = error.to_string();
            tracing::error!(
                space_id = self.space_id,
                origin,
                "Origin Runner reconnect Handshake refused: {reason}"
            );
            self.queue.push(Job::RunnerDisconnected {
                origin: origin.to_owned(),
                conn_id,
                reason,
            });
            return false;
        }
        let writer_stream = match stream.try_clone() {
            Ok(cloned) => cloned,
            Err(error) => {
                let _ = stream.shutdown(Shutdown::Both);
                let reason = format!("failed to clone reconnected socket: {error}");
                self.queue.push(Job::RunnerDisconnected {
                    origin: origin.to_owned(),
                    conn_id,
                    reason,
                });
                return false;
            }
        };
        let conn_failed = Arc::new(AtomicBool::new(false));
        let (outbound, writer) = match spawn_writer(
            &self.space_id,
            origin,
            conn_id,
            writer_stream,
            self.queue.clone(),
            self.shutdown.clone(),
            conn_failed.clone(),
        ) {
            Ok(pair) => pair,
            Err(error) => {
                let _ = stream.shutdown(Shutdown::Both);
                self.queue.push(Job::RunnerDisconnected {
                    origin: origin.to_owned(),
                    conn_id,
                    reason: error.to_string(),
                });
                return false;
            }
        };
        match spawn_reader(
            &self.space_id,
            origin,
            conn_id,
            reader_buf,
            self.queue.clone(),
            self.shutdown.clone(),
            conn_failed.clone(),
        ) {
            Ok(reader) => {
                link.stream = Some(stream);
                link.outbound = Some(outbound);
                link.reader = Some(reader);
                link.writer = Some(writer);
                link.conn_failed = conn_failed;
                link.dead = false;
                if let Err(error) = flush_outbox(link) {
                    let reason = format!("failed to flush after reconnect: {error}");
                    self.fail_link(origin, reason);
                    return false;
                }
                tracing::info!(
                    space_id = self.space_id,
                    origin,
                    "Origin Runner reconnected; reconciling shadows"
                );
                true
            }
            Err(error) => {
                drop(outbound);
                let _ = stream.shutdown(Shutdown::Both);
                let _ = writer.join();
                self.queue.push(Job::RunnerDisconnected {
                    origin: origin.to_owned(),
                    conn_id,
                    reason: error.to_string(),
                });
                false
            }
        }
    }

    /// Shuts down every Runner socket (including in-flight handshakes) and joins all I/O threads.
    pub fn shutdown(&mut self) {
        self.shutdown.close();
        for link in self.links.values_mut() {
            link.dead = true;
            link.close_transport();
        }
        for link in self.links.values_mut() {
            link.join_io_threads();
            if let Some(reconnector) = link.reconnector.take() {
                let _ = reconnector.join();
            }
        }
    }
}

impl Drop for SpaceRunners {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn encode_frame(message: &Message) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    if line.len() > MAX_MESSAGE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "a message has up to {MAX_MESSAGE_BYTES} bytes, not {}",
                line.len()
            ),
        ));
    }
    Ok(line)
}

fn dial_and_handshake(
    address: &str,
    handshake: &Message,
    shutdown: &ShutdownSignal,
) -> io::Result<(TcpStream, BufReader<TcpStream>, Message)> {
    if shutdown.is_closed() {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "gateway shutting down",
        ));
    }
    let addrs: Vec<_> = address.to_socket_addrs()?.collect();
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("could not resolve Runner address `{address}`"),
        ));
    }
    let mut last_err = None;
    let mut connected = None;
    for addr in addrs {
        if shutdown.is_closed() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "gateway shutting down",
            ));
        }
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                connected = Some(stream);
                break;
            }
            Err(error) => last_err = Some(error),
        }
    }
    let mut stream = match connected {
        Some(stream) => stream,
        None => {
            return Err(last_err.unwrap_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotConnected,
                    format!("could not connect to Runner `{address}`"),
                )
            }));
        }
    };
    let _ = stream.set_nodelay(true);
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;

    let Some(token) = shutdown.track_in_flight(&stream)? else {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "gateway shutting down",
        ));
    };
    let result = (|| -> io::Result<(BufReader<TcpStream>, Message)> {
        let encoded = encode_frame(handshake)?;
        stream.write_all(&encoded)?;
        stream.flush()?;

        let reader_stream = stream.try_clone()?;
        let mut reader = BufReader::new(reader_stream);
        let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
        let reply = read_message_until(&mut reader, deadline, shutdown)?.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Runner closed before Handshake",
            )
        })?;
        // Clear short handshake read timeout before transferring BufReader to the reader thread.
        reader.get_ref().set_read_timeout(None)?;
        Ok((reader, reply))
    })();
    shutdown.untrack_in_flight(token);
    match result {
        Ok((reader, reply)) => Ok((stream, reader, reply)),
        Err(error) => {
            let _ = stream.shutdown(Shutdown::Both);
            Err(error)
        }
    }
}

/// Reads a single newline-delimited Runner JSON message within an absolute wall-clock `deadline`,
/// returning promptly on `shutdown` even if the peer drips bytes slowly.
fn read_message_until(
    reader: &mut BufReader<TcpStream>,
    deadline: Instant,
    shutdown: &ShutdownSignal,
) -> io::Result<Option<Message>> {
    let mut line = Vec::new();
    loop {
        if shutdown.is_closed() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "gateway shutting down",
            ));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Origin Runner Handshake timed out",
            ));
        }
        reader
            .get_ref()
            .set_read_timeout(Some(left.min(IO_SLICE)))?;
        match reader.fill_buf() {
            Ok(&[]) => {
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Origin Runner closed mid-message",
                    ))
                };
            }
            Ok(buf) => {
                if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                    let take = pos + 1;
                    if line.len().saturating_add(take) > MAX_MESSAGE_BYTES {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "a message has up to {MAX_MESSAGE_BYTES} bytes before line break"
                            ),
                        ));
                    }
                    line.extend_from_slice(&buf[..take]);
                    reader.consume(take);
                    let message = serde_json::from_slice(&line)
                        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
                    return Ok(Some(message));
                }
                let len = buf.len();
                if line.len().saturating_add(len) > MAX_MESSAGE_BYTES {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("a message has up to {MAX_MESSAGE_BYTES} bytes before line break"),
                    ));
                }
                line.extend_from_slice(buf);
                reader.consume(len);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Reads one newline-delimited JSON frame from a live connection, returning `(message, raw_bytes)`.
fn read_message_sized(reader: &mut BufReader<TcpStream>) -> io::Result<Option<(Message, usize)>> {
    let mut line = Vec::new();
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Origin Runner closed mid-message",
                ))
            };
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if line.len().saturating_add(take) > MAX_MESSAGE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a message has up to {MAX_MESSAGE_BYTES} bytes before line break"),
                ));
            }
            line.extend_from_slice(&buf[..take]);
            reader.consume(take);
            let bytes = line.len();
            let message = serde_json::from_slice(&line)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            return Ok(Some((message, bytes)));
        }
        let len = buf.len();
        if line.len().saturating_add(len) > MAX_MESSAGE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("a message has up to {MAX_MESSAGE_BYTES} bytes before line break"),
            ));
        }
        line.extend_from_slice(buf);
        reader.consume(len);
    }
}

fn flush_outbox(link: &mut RunnerLink) -> io::Result<()> {
    let outbox = link.session.take_outbox();
    if outbox.is_empty() {
        return Ok(());
    }
    let Some(outbound) = link.outbound.as_ref() else {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "Runner TCP connection is not open",
        ));
    };
    for message in outbox {
        let encoded = encode_frame(&message)?;
        match outbound.try_send(encoded) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "Runner outbound write queue is full",
                ));
            }
            Err(TrySendError::Disconnected(_)) => {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "Runner writer thread closed",
                ));
            }
        }
    }
    Ok(())
}

fn spawn_writer(
    space_id: &str,
    origin: &str,
    conn_id: u64,
    mut stream: TcpStream,
    queue: Arc<JobQueue>,
    shutdown: Arc<ShutdownSignal>,
    conn_failed: Arc<AtomicBool>,
) -> Result<(SyncSender<Vec<u8>>, JoinHandle<()>), ScriptsError> {
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(MAX_OUTBOUND_FRAMES);
    let origin_owned = origin.to_owned();
    let handle = thread::Builder::new()
        .name(format!("runner-tx {space_id}/{origin}"))
        .spawn(move || {
            let _ = stream.set_write_timeout(Some(WRITE_TIMEOUT));
            while let Ok(bytes) = rx.recv() {
                if let Err(error) = stream.write_all(&bytes).and_then(|()| stream.flush()) {
                    conn_failed.store(true, Ordering::Release);
                    let _ = stream.shutdown(Shutdown::Both);
                    if !shutdown.is_closed() {
                        queue.push(Job::RunnerDisconnected {
                            origin: origin_owned,
                            conn_id,
                            reason: format!("write error: {error}"),
                        });
                    }
                    break;
                }
            }
        })
        .map_err(ScriptsError::Thread)?;
    Ok((tx, handle))
}

fn spawn_reader(
    space_id: &str,
    origin: &str,
    conn_id: u64,
    mut reader: BufReader<TcpStream>,
    queue: Arc<JobQueue>,
    shutdown: Arc<ShutdownSignal>,
    conn_failed: Arc<AtomicBool>,
) -> Result<JoinHandle<()>, ScriptsError> {
    let origin_owned = origin.to_owned();
    thread::Builder::new()
        .name(format!("runner-rx {space_id}/{origin}"))
        .spawn(move || loop {
            match read_message_sized(&mut reader) {
                Ok(Some((message, bytes))) => {
                    if !queue.push(Job::RunnerMessage {
                        origin: origin_owned.clone(),
                        conn_id,
                        message,
                        bytes,
                    }) {
                        conn_failed.store(true, Ordering::Release);
                        let _ = reader.get_ref().shutdown(Shutdown::Both);
                        if !shutdown.is_closed() {
                            queue.push(Job::RunnerDisconnected {
                                origin: origin_owned,
                                conn_id,
                                reason: "Runner inbound queue overflow".to_owned(),
                            });
                        }
                        break;
                    }
                }
                Ok(None) => {
                    conn_failed.store(true, Ordering::Release);
                    if !shutdown.is_closed() {
                        queue.push(Job::RunnerDisconnected {
                            origin: origin_owned,
                            conn_id,
                            reason: "connection closed by Origin Runner".to_owned(),
                        });
                    }
                    break;
                }
                Err(error) => {
                    conn_failed.store(true, Ordering::Release);
                    if !shutdown.is_closed() {
                        queue.push(Job::RunnerDisconnected {
                            origin: origin_owned,
                            conn_id,
                            reason: format!("read error: {error}"),
                        });
                    }
                    break;
                }
            }
        })
        .map_err(ScriptsError::Thread)
}

fn reconnect_loop(
    space_id: &str,
    origin: &str,
    address: &str,
    conn_id: u64,
    handshake: &Message,
    queue: &JobQueue,
    shutdown: &ShutdownSignal,
) {
    let mut backoff = INITIAL_BACKOFF;
    loop {
        if shutdown.wait(backoff) {
            return;
        }
        match dial_and_handshake(address, handshake, shutdown) {
            Ok((stream, reader, reply)) => {
                if shutdown.is_closed() {
                    let _ = stream.shutdown(Shutdown::Both);
                    return;
                }
                let _ = queue.push(Job::RunnerReconnected {
                    origin: origin.to_owned(),
                    conn_id,
                    stream,
                    reader,
                    reply,
                });
                return;
            }
            Err(error) => {
                if shutdown.is_closed() {
                    return;
                }
                tracing::debug!(
                    space_id,
                    origin,
                    address,
                    %error,
                    "Origin Runner reconnect attempt failed; retrying"
                );
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }
        }
    }
}
