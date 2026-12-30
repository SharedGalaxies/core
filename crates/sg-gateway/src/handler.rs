//! The seam between the gateway and the Shared Spaces behind it.

use std::fmt;
use std::sync::Arc;

use sg_modules::GalaxySupport;
use sg_proto::{
    AdapterHello, ErrorCode, ErrorResponse, Heartbeat, Payload, StreamManifestDescriptor,
};
use tokio::sync::Notify;

use crate::queue::{Full, QueueSender};

/// Reacts to what connected Origin Adapters do.
///
/// Calls for one connection are sequential: `authenticate`, `adapter_connected`, then any number of
/// `frame_received`, then exactly one `adapter_disconnected`. Calls for different connections run
/// concurrently. Handlers run on the connection's own task, so they must not block; replies and
/// broadcasts are queued with [`AdapterConnection::send`], which never waits.
pub trait GatewayHandler: Send + Sync + 'static {
    /// Decides whether the sender of a hello speaks for the Origin Galaxy it names. Called before the
    /// Origin Galaxy's id is reserved for the connection, so a refused peer never holds it. An error
    /// refuses the connection, and no other method is then called for it.
    ///
    /// The default trusts every peer, which only suits handlers that no untrusted peer can reach.
    fn authenticate(&self, hello: &AdapterHello) -> Result<(), ErrorResponse> {
        let _ = hello;
        Ok(())
    }

    /// An Origin Adapter completed a valid hello. Returning an error refuses the connection, and no
    /// other method is then called for it.
    fn adapter_connected(&self, adapter: &AdapterConnection) -> Result<(), ErrorResponse> {
        let _ = adapter;
        Ok(())
    }

    /// An Origin Adapter sent a visit, movement, social, SUI, moderation or module payload.
    ///
    /// An error is sent back to the adapter, tied to this frame, and leaves the connection open. To
    /// refuse an `EnterSpaceRequest`, send an `EnterSpaceResponse` with its `rejection` set instead.
    fn frame_received(
        &self,
        adapter: &AdapterConnection,
        frame: Frame,
    ) -> Result<(), ErrorResponse>;

    /// An Origin Adapter sent a heartbeat, which has to go back behind the answers to all of its earlier
    /// frames. The default returns it at once, which suits handlers that never put an answer off.
    fn heartbeat_received(&self, adapter: &AdapterConnection, visit_id: u64, heartbeat: Heartbeat) {
        adapter.send(visit_id, heartbeat);
    }

    /// The connection ended, for whatever reason. The Origin Galaxy cannot connect again until this
    /// returns.
    fn adapter_disconnected(&self, adapter: &AdapterConnection) {
        let _ = adapter;
    }

    /// Periodic maintenance hook driven by the gateway accept loop and inbound heartbeats (e.g.
    /// sweeping expired preparing visits). Must not block.
    fn tick(&self) {}

    /// The gateway has stopped, and all connections have ended. Returns once everything that the
    /// handler runs in the background is over. This may block.
    fn stop(&self) {}
}

/// A payload received from an Origin Adapter.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// The sequence number the adapter gave this frame, for correlating a reply.
    pub seq: u64,
    pub visit_id: u64,
    pub payload: Payload,
}

/// The connection of one Origin Adapter. Clones refer to the same connection and may be kept for
/// sending from elsewhere.
#[derive(Clone)]
pub struct AdapterConnection {
    inner: Arc<Inner>,
}

struct Inner {
    id: u64,
    origin_galaxy_id: String,
    support: GalaxySupport,
    published_packs: Vec<StreamManifestDescriptor>,
    outbox: Outbox,
}

/// The queues to one Origin Adapter. What is in `optional` is only written while `outbound` is
/// empty, and takes none of its room.
pub(crate) struct Outbox {
    pub outbound: QueueSender,
    pub optional: QueueSender,
    /// Told when `outbound` has no room.
    pub overflow: Arc<Notify>,
}

/// A payload waiting to be written to an Origin Adapter.
pub(crate) struct Outbound {
    pub visit_id: u64,
    pub payload: Payload,
}

impl AdapterConnection {
    pub(crate) fn new(
        id: u64,
        origin_galaxy_id: String,
        support: GalaxySupport,
        published_packs: Vec<StreamManifestDescriptor>,
        outbox: Outbox,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                id,
                origin_galaxy_id,
                support,
                published_packs,
                outbox,
            }),
        }
    }

    /// Unique for the lifetime of the gateway. An Origin Galaxy that reconnects gets a new one.
    pub fn id(&self) -> u64 {
        self.inner.id
    }

    pub fn origin_galaxy_id(&self) -> &str {
        &self.inner.origin_galaxy_id
    }

    /// What the Origin Galaxy supports, for `sg_modules::check_entry`.
    pub fn support(&self) -> &GalaxySupport {
        &self.inner.support
    }

    /// The asset packs that the Origin Galaxy says it publishes, unchecked.
    pub fn published_packs(&self) -> &[StreamManifestDescriptor] {
        &self.inner.published_packs
    }

    /// Queues a payload for the Origin Adapter.
    ///
    /// Payloads for a connection that has ended are discarded. An adapter that falls so far behind
    /// that its queue fills up is disconnected, so it cannot hold up a Shared Space or miss frames
    /// unnoticed.
    pub fn send(&self, visit_id: u64, payload: impl Into<Payload>) {
        let payload = payload.into();
        self.send_batch(vec![Outbound { visit_id, payload }]);
    }

    /// Queues all payloads that one thing brings about. Together they take as much room as a single
    /// one from [`send`](Self::send), since an adapter is not slow because there is much to tell it
    /// at once. Only the number of frames that wait in all has a limit, which they count towards.
    pub(crate) fn send_batch(&self, batch: Vec<Outbound>) {
        let outbox = &self.inner.outbox;
        if let Err(Full) = outbox.outbound.send(batch) {
            outbox.overflow.notify_one();
        }
    }

    /// Queues a payload that the Origin Adapter can do without.
    ///
    /// It waits in a short queue of its own until nothing from [`send`](Self::send) does, and is
    /// left out if that queue is full. So these never cost an adapter its connection, and can arrive
    /// after payloads that were sent later.
    pub fn send_optional(&self, visit_id: u64, payload: impl Into<Payload>) {
        let payload = payload.into();
        let batch = vec![Outbound { visit_id, payload }];
        if self.inner.outbox.optional.send(batch).is_err() {
            tracing::debug!(adapter = ?self, visit_id, "left out an optional payload");
        }
    }
}

impl fmt::Debug for AdapterConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AdapterConnection")
            .field("id", &self.inner.id)
            .field("origin_galaxy_id", &self.inner.origin_galaxy_id)
            .finish_non_exhaustive()
    }
}

/// The handler of a gateway with no Shared Spaces behind it.
pub(crate) struct NoSpaces;

impl GatewayHandler for NoSpaces {
    fn frame_received(&self, _: &AdapterConnection, _: Frame) -> Result<(), ErrorResponse> {
        Err(ErrorResponse::new(
            ErrorCode::UnknownSpace,
            "this Shared Core hosts no Shared Spaces",
        ))
    }
}
