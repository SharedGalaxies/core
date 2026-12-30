//! SWG Source Origin Adapter on the UDP Edge adapter of `sg-adapter-restoration`.
//!
//! [`SwgSourceEdgeAdapter`] terminates SOE UDP v2 sessions from SWG Source (`20100225-17:43`)
//! clients at the Origin Galaxy edge, enforces asset pack wearable filtering via
//! `sg-adapter-common::ContentCatalog` (wrapped in [`Presenter`]), supports both
//! `EntryMode::CharacterSelect` and `EntryMode::InWorldAddon`, and multiplexes all visits over one
//! `sg-proto v1` WebSocket link to a Rust `Shared Core`.

use std::collections::BTreeSet;
use std::net::SocketAddr;

use sg_adapter_common::client::AdapterClientConfig;
use sg_adapter_common::content_catalog::ContentCatalog;
use sg_adapter_common::entry::{CharacterLifecycleState, EntryPlan};
use sg_adapter_restoration::edge::{EdgeAdapter, EdgeConfig, EdgeError, EdgeEvent, EdgeStats};
use sg_adapter_restoration::link::EntryAdmission;
use sg_adapter_restoration::presentation::{Presenter, UnknownFallbackSpecies};
use sg_modules::AssetPackId;
use sg_proto::{ModerationAction, SpaceNotification};
use tokio::sync::broadcast;

use crate::dialect::SwgSourceDialect;

/// Configuration for [`SwgSourceEdgeAdapter`].
pub type SwgSourceEdgeConfig = EdgeConfig;

/// A running SWG Source (`20100225-17:43`) UDP Edge Origin Adapter.
pub struct SwgSourceEdgeAdapter {
    inner: EdgeAdapter,
}

impl SwgSourceEdgeAdapter {
    /// Connects to the Shared Core and starts serving SWG Source (`20100225-17:43`) clients.
    pub async fn start(config: SwgSourceEdgeConfig) -> Result<Self, EdgeError> {
        let inner = EdgeAdapter::start_with_dialect::<SwgSourceDialect>(config).await?;
        Ok(Self { inner })
    }

    /// Starts an SWG Source Origin Adapter configured for the classic Tatooine cantina hosted as
    /// `space_id` and `sg.shared.assets.classic_base.v1` wearable catalog filtering.
    pub async fn start_classic(
        bind_addr: SocketAddr,
        shared_core: AdapterClientConfig,
        space_id: impl Into<String>,
    ) -> Result<Self, EdgeError> {
        Self::start(EdgeConfig::classic(bind_addr, shared_core, space_id)).await
    }

    /// Builds a [`Presenter`] backed by an explicit [`ContentCatalog`] and admitted asset pack
    /// set so every incoming wearable is validated before encoding `SourceCreo6`.
    pub fn presenter_for_catalog(
        catalog: ContentCatalog,
        admitted_packs: BTreeSet<AssetPackId>,
        fallback_species: impl Into<String>,
    ) -> Result<Presenter, UnknownFallbackSpecies> {
        Presenter::new(catalog, admitted_packs, fallback_species)
    }

    /// The UDP address SWG Source clients connect to.
    pub fn local_addr(&self) -> SocketAddr {
        self.inner.local_addr()
    }

    /// Authorizes an Origin character to enter a Shared Space under either
    /// `EntryMode::CharacterSelect` or `EntryMode::InWorldAddon`.
    pub async fn authorize_entry(
        &self,
        login_token: Vec<u8>,
        admission: EntryAdmission,
    ) -> Result<EntryPlan, EdgeError> {
        self.inner.authorize_entry(login_token, admission).await
    }

    /// Brings a visiting character home cleanly.
    pub async fn leave(&self, canonical_character_id: &str) -> Result<(), EdgeError> {
        self.inner.leave(canonical_character_id).await
    }

    /// Sends a space-scoped moderation command on behalf of a moderator visiting from this galaxy.
    pub async fn moderate(
        &self,
        moderator_character_id: &str,
        action: ModerationAction,
        target_visit_id: u64,
        reason: &str,
    ) -> Result<(), EdgeError> {
        self.inner
            .moderate(moderator_character_id, action, target_visit_id, reason)
            .await
    }

    /// Passes something that happened to a visitor in this galaxy on to the Shared Space. See
    /// [`EdgeAdapter::pass_on`].
    pub async fn pass_on(
        &self,
        canonical_character_id: &str,
        name: &str,
        data: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<(), EdgeError> {
        self.inner.pass_on(canonical_character_id, name, data).await
    }

    /// Returns the Origin-side lifecycle state (`AtOrigin`, `VisitingFromCharacterSelect`, or
    /// `Parked`) for `canonical_character_id`.
    pub async fn state(
        &self,
        canonical_character_id: &str,
    ) -> Result<CharacterLifecycleState, EdgeError> {
        self.inner.state(canonical_character_id).await
    }

    /// Returns live session, entry, visitor, and wire-byte counters for monitoring and leak checks.
    pub async fn stats(&self) -> Result<EdgeStats, EdgeError> {
        self.inner.stats().await
    }

    /// Origin kill-switch: returns every active/parked visitor home and blocks new entries until
    /// [`switch_on`](Self::switch_on).
    pub async fn switch_off(&self) -> Result<(), EdgeError> {
        self.inner.switch_off().await
    }

    /// Re-enables Shared Space entries after [`switch_off`](Self::switch_off).
    pub async fn switch_on(&self) -> Result<(), EdgeError> {
        self.inner.switch_on().await
    }

    /// Waits for the next [`EdgeEvent`], or `None` once the adapter has stopped.
    pub async fn next_event(&mut self) -> Option<EdgeEvent> {
        self.inner.next_event().await
    }

    /// Listens to what happens to this galaxy's visitors in their Shared Spaces, from now on. See
    /// [`EdgeAdapter::notifications`].
    pub fn notifications(&self) -> broadcast::Receiver<SpaceNotification> {
        self.inner.notifications()
    }

    /// Brings every visitor home, flushes client messages, and shuts the adapter down cleanly.
    pub async fn shutdown(self) -> Vec<EdgeEvent> {
        self.inner.shutdown().await
    }

    /// Borrows the underlying [`EdgeAdapter`].
    pub fn as_inner(&self) -> &EdgeAdapter {
        &self.inner
    }

    /// Unwraps the underlying [`EdgeAdapter`].
    pub fn into_inner(self) -> EdgeAdapter {
        self.inner
    }
}
