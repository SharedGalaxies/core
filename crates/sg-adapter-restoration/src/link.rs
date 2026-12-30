//! One Shared Core connection together with the entry lifecycle of every character using it.
//!
//! Every adapter drives a [`SharedCoreLink`]. It guarantees that every character whose entry
//! began gets exactly one [`ReturnAction`], whatever ends the visit.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::time::Duration;

use sg_adapter_common::client::{ActiveVisit, AdapterClientConfig, ClientError, SgAdapterClient};
use sg_adapter_common::content_catalog::ContentCatalog;
use sg_adapter_common::entry::{
    CharacterLifecycleState, EntryController, EntryError, EntryMode, EntryPlan, EntryRequest,
    ExitReason, InWorldGuardState, ReturnAction,
};
use sg_assets::SignedAssetManifest;
use sg_modules::{AssetPackId, RequirementId};
use sg_proto::{
    AssetPackClaim, CharacterShell, ClientSupport, EnterSpaceRequest, EnterSpaceResponse,
    ErrorResponse, MissingSupport, Payload, SceneDescriptor, SceneEntity, SpaceNotification,
    StreamManifestDescriptor, Transform, VisitRole, Visitor,
};
use tokio::time::{timeout, Instant, Interval, MissedTickBehavior};

use crate::presentation::Presenter;
use crate::ship::Ship;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// Heartbeats a Shared Core may leave unanswered before it counts as lost.
const MISSED_HEARTBEATS: u32 = 3;
/// Maximum number of recent `LeaveSpace` sequence numbers retained to absorb expected
/// `UnknownVisit` replies to best-effort cleanup frames.
const MAX_IGNORED_LEAVE_SEQS: usize = 64;

/// The support of a game client that has everything `config` declares for its Origin Galaxy, in the
/// version of `catalog`.
///
/// A pack that `catalog` does not know is claimed without a hash, which a Shared Space that asks for
/// a certain version does not accept.
pub fn full_client_support(
    config: &AdapterClientConfig,
    catalog: &ContentCatalog,
) -> ClientSupport {
    let claim = |pack_id: String| {
        let world = config.installed.worlds.get(&pack_id).cloned();
        let hash = world.or_else(|| catalog.pack_hash(&pack_id.as_str().into()));
        AssetPackClaim {
            pack_id,
            catalog_hash: hash.unwrap_or_default(),
        }
    };
    let supports = config.supports.iter();
    ClientSupport {
        capabilities: supports
            .filter(|id| RequirementId::from(id.as_str()).needs_client())
            .cloned()
            .collect(),
        asset_packs: config.all_asset_packs().into_iter().map(claim).collect(),
    }
}

/// [`full_client_support`] of a client with what `installed` presents, for a galaxy that knows the
/// `manifests` of packs.
///
/// A Shared Space can pin the files of a pack instead of its templates, and only a manifest tells
/// what they are. That counts for the version that was installed alone: another one can have the
/// same templates, and the galaxy can know it before its clients have it.
pub(crate) fn installed_client_support<'a>(
    config: &AdapterClientConfig,
    installed: &Presenter,
    manifests: impl IntoIterator<Item = &'a SignedAssetManifest>,
) -> ClientSupport {
    let mut support = full_client_support(config, installed.catalog());
    for SignedAssetManifest { manifest, .. } in manifests {
        let pack = &manifest.asset_pack_id;
        let declared = config.asset_packs.iter().any(|id| id == pack.as_str());
        let files = manifest.files_hash();
        if declared && installed.installed_files(pack) == Some(files.as_str()) {
            support.asset_packs.push(AssetPackClaim {
                pack_id: pack.to_string(),
                catalog_hash: files,
            });
        }
    }
    support
}

/// The Origin Galaxy's permission for one character to enter one Shared Space.
/// Its [`fmt::Debug`] hides `visit_token`.
#[derive(Clone, PartialEq)]
pub struct EntryAdmission {
    pub canonical_character_id: String,
    /// The character's object id at home, which it gets back on return.
    pub home_oid: u64,
    pub space_id: String,
    /// The signed visit token. Opaque to the adapter: only the Shared Core can read and check it.
    pub visit_token: String,
    pub shell: CharacterShell,
    pub mode: EntryMode,
    /// Guards and return checkpoint. Required for [`EntryMode::InWorldAddon`].
    pub in_world: Option<InWorldGuardState>,
    /// What this character's client supports, if that differs from the adapter's configuration, as
    /// for a client that lacks the latest patch.
    pub client: Option<ClientSupport>,
    /// What the character flies where a Shared Space is made for it, or nothing in particular.
    pub ship: Option<Ship>,
}

impl fmt::Debug for EntryAdmission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EntryAdmission")
            .field("canonical_character_id", &self.canonical_character_id)
            .field("home_oid", &self.home_oid)
            .field("space_id", &self.space_id)
            .field("visit_token", &"..")
            .field("shell", &self.shell)
            .field("mode", &self.mode)
            .field("in_world", &self.in_world)
            .field("client", &self.client)
            .field("ship", &self.ship)
            .finish()
    }
}

/// Why the parts of an [`EntryAdmission`] do not belong together.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error(
        "the Character Shell is of `{character}` from `{galaxy}`, not of the admitted character"
    )]
    ShellMismatch { galaxy: String, character: String },
}

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error(transparent)]
    Entry(#[from] EntryError),
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    #[error("this adapter does not implement `{0}`, which it declares support for")]
    Unsupported(String),
    #[error("Shared Core is unavailable: {0}")]
    Unavailable(#[from] ClientError),
    #[error("Shared Core did not answer in time")]
    TimedOut,
    #[error("the Origin Galaxy switched Shared Spaces off")]
    SwitchedOff,
}

/// A character that the Shared Core let in.
#[derive(Clone, Debug, PartialEq)]
pub struct EnteredVisit {
    pub canonical_character_id: String,
    pub visit_id: u64,
    pub space_id: String,
    pub transform: Transform,
    /// Everyone else in the Shared Space.
    pub visitors: Vec<Visitor>,
    /// The asset packs the Shared Space admits.
    pub asset_packs: BTreeSet<AssetPackId>,
    /// Scene identity, collision digest, cells, and signed streaming manifests.
    pub scene_descriptor: Option<SceneDescriptor>,
    /// Whether the visitor is shown the objects of the scene. If not, there can be some all the same.
    pub shows_objects: bool,
    /// Active generic scene entities present in the space on entry, as far as the visitor is shown
    /// them.
    pub entities: Vec<SceneEntity>,
    /// Packs that Origin Galaxies publish so that others can see their characters as they are.
    pub optional_packs: Vec<StreamManifestDescriptor>,
    pub standing: Standing,
    /// Whether scripts decide about the visitor's commands. No command of any other goes ahead.
    pub takes_commands: bool,
    /// The fastest that the visitor's ship may fly, in metres per second. 0 for one who does not fly.
    pub flight_speed: f32,
}

/// How a visitor takes part in a Shared Space.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Standing {
    /// Whether it watches only, for lack of what follows. One who takes part can lack asset packs as well,
    /// and is not shown what is from these.
    pub is_spectator: bool,
    /// The optional modules that this visit has.
    pub active_modules: Vec<String>,
    pub missing_from_galaxy: Vec<String>,
    pub missing_from_client: Vec<String>,
}

impl Standing {
    fn of(response: &EnterSpaceResponse) -> Self {
        let names = |missing: &Option<MissingSupport>| {
            let missing = missing.iter();
            let names = missing.flat_map(|m| m.requirements.iter().chain(&m.asset_packs));
            names.cloned().collect()
        };
        Self {
            is_spectator: response.role() == VisitRole::Spectator,
            active_modules: response.active_modules.clone(),
            missing_from_galaxy: names(&response.missing_from_galaxy),
            missing_from_client: names(&response.missing_from_client),
        }
    }

    /// Whether there is nothing to say but that the visitor takes part.
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }

    /// Tells a spectator what it is, and why. Tells one who takes part what its client is not shown
    /// everything of.
    pub fn explained(&self) -> Option<String> {
        let lacks = |who: &str, missing: &[String]| {
            (!missing.is_empty()).then(|| format!("{who} lacks {}", missing.join(", ")))
        };
        let reasons = [
            lacks("your galaxy", &self.missing_from_galaxy),
            lacks("your client", &self.missing_from_client),
        ];
        let reasons: Vec<String> = reasons.into_iter().flatten().collect();
        let reasons = reasons.join(" and ");
        if self.is_spectator {
            return Some(format!("You are a spectator here: {reasons}."));
        }
        let is_affected = !reasons.is_empty();
        is_affected.then(|| format!("You may not be shown everything here: {reasons}."))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum LinkEvent {
    Entered(EnteredVisit),
    /// A character must go home: it was refused entry, took too long to load, or was kicked.
    Returned(ReturnAction),
    /// The Shared Core is gone, and with it every visit.
    CoreLost(Vec<ReturnAction>),
    /// Any other frame. `visit_id` is the visitor it is about.
    Frame {
        visit_id: u64,
        payload: Payload,
    },
    /// The Shared Core has handled every frame sent before [`SharedCoreLink::fence`] returned this
    /// number, and all it had to say about them arrived in earlier events.
    FenceReturned(u64),
}

pub struct SharedCoreLink {
    config: AdapterClientConfig,
    /// What visitors' clients support unless their admission says otherwise.
    default_client: ClientSupport,
    client: Option<SgAdapterClient>,
    entry: EntryController,
    /// Characters whose entry began but was not yet requested from the Shared Core.
    admitted: BTreeMap<String, EnterSpaceRequest>,
    /// Requests awaiting an answer, by sequence number. `None` marks a character that went home in
    /// the meantime.
    requested: BTreeMap<u64, Option<String>>,
    /// The number of the `VisitReady` frame of each visit that had one.
    readied: BTreeMap<u64, u64>,
    /// Visits to end. Sent by [`flush_leaving`](Self::flush_leaving) and
    /// [`next_event`](Self::next_event) so that callers need not wait.
    leaving: Vec<u64>,
    /// Sequence numbers of recently sent `LeaveSpace` frames whose `ErrorResponse` (e.g.
    /// `UnknownVisit` after an already-expired preparation) should be absorbed quietly.
    ignored_leave_seqs: VecDeque<u64>,
    /// Most recent `EnterSpaceResponse.rejection` error details paired with the character ID.
    entry_rejection: Option<(String, ErrorResponse)>,
    heartbeat: Interval,
    heartbeats_sent: u64,
    /// Numbers of the heartbeats sent as fences.
    fences: BTreeSet<u64>,
    heard_at: Instant,
    switched_off: bool,
}

impl SharedCoreLink {
    /// Connects to the Shared Core. `catalog` is what the galaxy's own clients have.
    pub async fn connect(
        config: AdapterClientConfig,
        catalog: &ContentCatalog,
    ) -> Result<Self, LinkError> {
        let client = open(&config).await?;
        Ok(Self {
            heartbeat: heartbeat(&client),
            default_client: full_client_support(&config, catalog),
            config,
            client: Some(client),
            entry: EntryController::new(),
            admitted: BTreeMap::new(),
            requested: BTreeMap::new(),
            readied: BTreeMap::new(),
            leaving: Vec::new(),
            ignored_leave_seqs: VecDeque::new(),
            entry_rejection: None,
            heartbeats_sent: 0,
            fences: BTreeSet::new(),
            heard_at: Instant::now(),
            switched_off: false,
        })
    }

    /// Changes what a client supports whose admission does not say. It is
    /// [`full_client_support`] otherwise.
    pub fn with_default_client(mut self, client: ClientSupport) -> Self {
        self.default_client = client;
        self
    }

    /// What a client supports whose admission does not say.
    pub fn default_client(&self) -> &ClientSupport {
        &self.default_client
    }

    pub fn origin_galaxy_id(&self) -> &str {
        &self.config.origin_galaxy_id
    }

    pub fn is_connected(&self) -> bool {
        self.client.as_ref().is_some_and(|c| c.is_connected())
    }

    pub fn state(&self, canonical_character_id: &str) -> CharacterLifecycleState {
        self.entry.state(canonical_character_id)
    }

    pub fn visit_of(&self, canonical_character_id: &str) -> Option<u64> {
        self.entry.visit_for_character(canonical_character_id)
    }

    pub fn character_of(&self, visit_id: u64) -> Option<&str> {
        self.entry.character_for_visit(visit_id)
    }

    /// Characters that have begun entering and not yet returned.
    pub fn active_count(&self) -> usize {
        self.entry.active_count()
    }

    /// Takes the structured Shared Core `ErrorResponse` from the most recent rejected
    /// `EnterSpaceResponse`, if any.
    pub fn take_entry_rejection(&mut self) -> Option<(String, ErrorResponse)> {
        self.entry_rejection.take()
    }

    /// Visits currently tracked by the underlying [`SgAdapterClient`].
    pub fn active_client_visits(&self) -> Vec<ActiveVisit> {
        self.client
            .as_ref()
            .map_or_else(Vec::new, SgAdapterClient::active_visits)
    }

    /// Checks the admission and the entry guards, and saves the return checkpoint.
    ///
    /// Reconnects to the Shared Core first if necessary, so that no character is parked while there
    /// is nowhere to go.
    ///
    /// With `defer_ready`, the Shared Core announces the visitor to others only after
    /// [`visit_ready`](Self::visit_ready), and lets it do nothing before.
    pub async fn begin_entry(
        &mut self,
        admission: &EntryAdmission,
        defer_ready: bool,
    ) -> Result<EntryPlan, LinkError> {
        if self.switched_off {
            return Err(LinkError::SwitchedOff);
        }
        check_admission(self.origin_galaxy_id(), admission)?;
        if self.client.is_none() {
            let client = open(&self.config).await?;
            self.heartbeat = heartbeat(&client);
            self.heard_at = Instant::now();
            self.client = Some(client);
        }
        let plan = self.entry.begin_entry(EntryRequest {
            canonical_character_id: admission.canonical_character_id.clone(),
            space_id: admission.space_id.clone(),
            mode: admission.mode,
            in_world: admission.in_world.clone(),
        })?;
        let client = admission.client.as_ref().unwrap_or(&self.default_client);
        let client = client.clone();
        self.admitted.insert(
            admission.canonical_character_id.clone(),
            EnterSpaceRequest {
                space_id: admission.space_id.clone(),
                visit_token: admission.visit_token.clone(),
                character_shell: Some(admission.shell.clone()),
                defer_ready,
                client_support: Some(client),
            },
        );
        Ok(plan)
    }

    /// Asks the Shared Core to let in a character whose entry has begun. The answer is an event.
    pub async fn request_entry(&mut self, canonical_character_id: &str) -> Result<(), LinkError> {
        let request = self
            .admitted
            .remove(canonical_character_id)
            .ok_or_else(|| EntryError::UnknownCharacter(canonical_character_id.to_owned()))?;
        let client = self.client.as_ref().ok_or(ClientError::Disconnected)?;
        let seq = client.enter_space(request).await?;
        self.requested
            .insert(seq, Some(canonical_character_id.to_owned()));
        Ok(())
    }

    /// Tells the Shared Core that the client of a deferred visit has loaded the Shared Space, and which
    /// asset packs it has got for that, each with the fingerprint of all its files.
    ///
    /// Returns an error if the frame cannot be sent so the caller can run its normal cleanup path.
    /// If the Shared Core rejects `VisitReady` asynchronously (expired preparation or a legacy
    /// Core that does not recognize `VisitReady`), [`next_event`](Self::next_event) routes the
    /// visit through [`end`](Self::end) — sending a best-effort `LeaveSpace`, clearing client
    /// visit tracking, and yielding [`LinkEvent::Returned`].
    pub async fn visit_ready(
        &mut self,
        visit_id: u64,
        acquired_packs: Vec<AssetPackClaim>,
    ) -> Result<(), LinkError> {
        let client = self.client.as_ref().ok_or(ClientError::Disconnected)?;
        let seq = client.visit_ready(visit_id, acquired_packs).await?;
        self.readied.insert(visit_id, seq);
        Ok(())
    }

    /// Sends any queued `LeaveSpace` frames immediately, clearing client visit tracking.
    pub async fn flush_leaving(&mut self) {
        let Some(client) = &self.client else {
            self.leaving.clear();
            return;
        };
        while let Some(&visit_id) = self.leaving.last() {
            match client.leave_space(visit_id).await {
                Ok(seq) => {
                    if self.ignored_leave_seqs.len() >= MAX_IGNORED_LEAVE_SEQS {
                        self.ignored_leave_seqs.pop_front();
                    }
                    self.ignored_leave_seqs.push_back(seq);
                }
                Err(error) => tracing::warn!(visit_id, %error, "LeaveSpace not sent"),
            }
            self.leaving.pop();
        }
    }

    /// Ends a character's visit or pending entry from the Origin Galaxy's side.
    pub fn end(
        &mut self,
        canonical_character_id: &str,
        reason: ExitReason,
    ) -> Result<ReturnAction, LinkError> {
        let action = self
            .entry
            .complete_exit_by_character(canonical_character_id, reason)?;
        self.admitted.remove(canonical_character_id);
        for character in self.requested.values_mut() {
            if character.as_deref() == Some(canonical_character_id) {
                *character = None;
            }
        }
        if let Some(visit_id) = action.visit_id {
            self.readied.remove(&visit_id);
            if let Some(client) = &self.client {
                client.remove_visit(visit_id);
            }
            self.leaving.push(visit_id);
        }
        Ok(action)
    }

    /// Sends a frame on behalf of a visitor. A failure shows up as [`LinkEvent::CoreLost`].
    ///
    /// Returns the number of the frame, which an [`ErrorResponse`] about it names, if it was sent.
    pub async fn send(&mut self, visit_id: u64, payload: impl Into<Payload>) -> Option<u64> {
        let sent = self.client.as_ref()?.send_payload(visit_id, payload).await;
        sent.inspect_err(|error| tracing::warn!(visit_id, %error, "frame to Shared Core not sent"))
            .ok()
    }

    /// Sends a fence behind all frames sent so far and returns its number. It comes back as
    /// [`LinkEvent::FenceReturned`], unless the Shared Core is lost first.
    pub async fn fence(&mut self) -> u64 {
        self.heartbeats_sent += 1;
        let number = self.heartbeats_sent;
        self.fences.insert(number);
        // The Shared Core answers heartbeats in order with everything else.
        if let Some(client) = &self.client {
            if let Err(error) = client.send_heartbeat(number, 0).await {
                tracing::warn!(%error, "fence not sent");
            }
        }
        number
    }

    /// Cuts the connection and sends everyone home. New entries are refused until
    /// [`switch_on`](Self::switch_on).
    pub async fn switch_off(&mut self) -> Vec<ReturnAction> {
        self.switched_off = true;
        self.forget_requests();
        match self.client.take() {
            Some(mut client) => client.disconnect_all_with_entry(&mut self.entry).await.1,
            None => self.entry.handle_origin_kill_switch(),
        }
    }

    pub fn switch_on(&mut self) {
        self.switched_off = false;
    }

    /// Waits for the next event. Waits forever while disconnected.
    ///
    /// Dropping the future loses no event: any event produced by [`interpret`](Self::interpret) is
    /// returned immediately with no intervening `.await`, and any queued `LeaveSpace` frames flush
    /// on the next [`flush_leaving`](Self::flush_leaving) or [`next_event`](Self::next_event) poll.
    pub async fn next_event(&mut self) -> LinkEvent {
        loop {
            if self.client.is_none() {
                return std::future::pending().await;
            }
            self.flush_leaving().await;
            let client = self.client.as_mut().expect("checked above");

            let received = tokio::select! {
                biased;
                received = client.recv() => received,
                _ = self.heartbeat.tick() => {
                    let allowed = self.heartbeat.period() * MISSED_HEARTBEATS;
                    if self.heard_at.elapsed() > allowed {
                        tracing::warn!("Shared Core stopped answering heartbeats");
                        return self.core_lost();
                    }
                    self.heartbeats_sent += 1;
                    if let Err(error) = client.send_heartbeat(self.heartbeats_sent, 0).await {
                        tracing::warn!(%error, "heartbeat not sent");
                    }
                    continue;
                }
            };
            self.heard_at = Instant::now();
            match received {
                Ok(Some(envelope)) => {
                    let Some(payload) = envelope.payload else {
                        continue;
                    };
                    if let Some(event) = self.interpret(envelope.visit_id, payload) {
                        return event;
                    }
                }
                Ok(None) => return self.core_lost(),
                Err(error) if self.is_connected() => {
                    tracing::warn!(%error, "ignoring undecodable frame from Shared Core");
                }
                Err(error) => {
                    tracing::warn!(%error, "Shared Core connection failed");
                    return self.core_lost();
                }
            }
        }
    }

    fn interpret(&mut self, visit_id: u64, payload: Payload) -> Option<LinkEvent> {
        match payload {
            Payload::Heartbeat(heartbeat) => self
                .fences
                .remove(&heartbeat.nonce)
                .then_some(LinkEvent::FenceReturned(heartbeat.nonce)),
            Payload::EnterSpaceResp(response) => self.answered(response),
            Payload::ErrorResponse(error) => {
                if let Some(pos) = self
                    .ignored_leave_seqs
                    .iter()
                    .position(|&seq| seq == error.request_seq)
                {
                    self.ignored_leave_seqs.remove(pos);
                    return None;
                }
                let Some(late) = self.visit_readied_by(error.request_seq) else {
                    let payload = error.into();
                    return Some(LinkEvent::Frame { visit_id, payload });
                };
                self.readied.remove(&late);
                let Some(character) = self.entry.character_for_visit(late).map(str::to_owned)
                else {
                    if let Some(client) = &self.client {
                        client.remove_visit(late);
                    }
                    self.leaving.push(late);
                    return None;
                };
                let reason = ExitReason::EntryRejected {
                    reason: error.message,
                };
                let action = self.end(&character, reason).ok()?;
                Some(LinkEvent::Returned(action))
            }
            Payload::VisitorKicked(kicked) => {
                self.readied.remove(&visit_id);
                match self.entry.handle_visitor_kicked(visit_id, &kicked) {
                    Ok(action) => Some(LinkEvent::Returned(action)),
                    // The character left just before.
                    Err(_) => None,
                }
            }
            Payload::SpaceNotification(notification)
                if !self.is_about_visit(visit_id, &notification) =>
            {
                tracing::debug!(visit_id, "ignoring a notification that is about no visit");
                None
            }
            payload => Some(LinkEvent::Frame { visit_id, payload }),
        }
    }

    /// Whether a notification is about a visit that goes on.
    fn is_about_visit(&self, visit_id: u64, notification: &SpaceNotification) -> bool {
        let character = &notification.canonical_character_id;
        self.character_of(visit_id) == Some(character)
            && self.entry.destination(character) == Some(&notification.space_id)
    }

    /// The visit whose `VisitReady` frame had the number `seq`.
    fn visit_readied_by(&self, seq: u64) -> Option<u64> {
        let mut readied = self.readied.iter();
        readied
            .find(|(_, &sent)| sent == seq)
            .map(|(&visit, _)| visit)
    }

    fn answered(&mut self, response: EnterSpaceResponse) -> Option<LinkEvent> {
        let character = self.requested.remove(&response.request_seq).flatten();
        let Some(character) = character else {
            if response.rejection.is_none() {
                self.leaving.push(response.visit_id);
            }
            return None;
        };
        let requested = self.entry.destination(&character);
        let refusal = match (&response.rejection, response.transform) {
            (Some(rejection), _) => {
                self.entry_rejection = Some((character.clone(), rejection.clone()));
                rejection.message.clone()
            }
            (None, None) => "the Shared Core did not say where the visitor stands".into(),
            (None, Some(_)) if requested != Some(&response.space_id) => {
                "the Shared Core let the visitor into another Shared Space".into()
            }
            (None, Some(transform)) => {
                match self.entry.confirm_visit(&character, response.visit_id) {
                    Ok(()) => {
                        let standing = Standing::of(&response);
                        return Some(LinkEvent::Entered(EnteredVisit {
                            canonical_character_id: character,
                            visit_id: response.visit_id,
                            space_id: response.space_id,
                            transform,
                            visitors: response.visitors,
                            asset_packs: response.asset_packs.into_iter().map(Into::into).collect(),
                            scene_descriptor: response.scene_descriptor,
                            // An older Shared Core does not say, but whoever gets some is shown them.
                            shows_objects: response.shows_objects || !response.entities.is_empty(),
                            entities: response.entities,
                            optional_packs: response.optional_packs,
                            takes_commands: response.takes_commands && !standing.is_spectator,
                            flight_speed: response.flight_speed,
                            standing,
                        }));
                    }
                    Err(error) => error.to_string(),
                }
            }
        };
        if response.rejection.is_none() {
            self.leaving.push(response.visit_id);
        }
        let action = self.entry.handle_entry_rejected(&character, refusal).ok()?;
        Some(LinkEvent::Returned(action))
    }

    fn core_lost(&mut self) -> LinkEvent {
        self.forget_requests();
        let actions = match self.client.take() {
            Some(mut client) => client.handle_upstream_disconnect(&mut self.entry).1,
            None => self.entry.handle_core_disconnect(),
        };
        LinkEvent::CoreLost(actions)
    }

    fn forget_requests(&mut self) {
        self.admitted.clear();
        self.requested.clear();
        self.readied.clear();
        self.leaving.clear();
        self.ignored_leave_seqs.clear();
        self.entry_rejection = None;
        self.fences.clear();
    }
}

/// Checks that an adapter declares support only for the capabilities that it implements.
///
/// Script Modules run on the Shared Core and ask nothing of an adapter but those capabilities.
/// Whether the galaxy goes along with one is for whoever configures the adapter to say, so each that
/// is declared counts as handled.
pub fn require_supported(
    config: &mut AdapterClientConfig,
    supported: &[&str],
) -> Result<(), LinkError> {
    for id in &config.supports {
        if RequirementId::parse(id).is_ok_and(|id| !id.is_capability()) {
            config.handled.insert(id.clone());
        } else if !supported.contains(&id.as_str()) {
            return Err(LinkError::Unsupported(id.clone()));
        }
    }
    Ok(())
}

/// Checks that the Character Shell is the admitted character's own.
///
/// The Shared Core checks the visit token against the shell and the space, but cannot know which
/// character the Origin Galaxy meant.
fn check_admission(
    origin_galaxy_id: &str,
    admission: &EntryAdmission,
) -> Result<(), AdmissionError> {
    let admitted = (origin_galaxy_id, admission.canonical_character_id.as_str());
    let shell = &admission.shell;
    if (&*shell.origin_galaxy_id, &*shell.canonical_character_id) != admitted {
        return Err(AdmissionError::ShellMismatch {
            galaxy: shell.origin_galaxy_id.clone(),
            character: shell.canonical_character_id.clone(),
        });
    }
    Ok(())
}

async fn open(config: &AdapterClientConfig) -> Result<SgAdapterClient, LinkError> {
    timeout(CONNECT_TIMEOUT, SgAdapterClient::connect(config.clone()))
        .await
        .map_err(|_| LinkError::TimedOut)?
        .map_err(LinkError::Unavailable)
}

fn heartbeat(client: &SgAdapterClient) -> Interval {
    let millis = client.welcome().heartbeat_interval_ms.max(1);
    let mut heartbeat = tokio::time::interval(Duration::from_millis(millis.into()));
    heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
    heartbeat
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_must_be_the_admitted_characters_and_the_token_is_not_read() {
        let mut admission = EntryAdmission {
            canonical_character_id: "han".into(),
            home_oid: 1,
            space_id: "cantina".into(),
            visit_token: String::new(),
            shell: CharacterShell {
                origin_galaxy_id: "restoration".into(),
                canonical_character_id: "han".into(),
                ..Default::default()
            },
            mode: EntryMode::CharacterSelect,
            in_world: None,
            client: None,
            ship: None,
        };
        for token in [
            "",
            "sgvt1.!!.x",
            "v4.public.eyJzdWIiOiJsZWlhIn0",
            "\u{1F511}",
        ] {
            admission.visit_token = token.into();
            assert_eq!(check_admission("restoration", &admission), Ok(()));
        }
        for (galaxy, character) in [("restoration", "leia"), ("swg-source", "han"), ("", "")] {
            admission.shell.origin_galaxy_id = galaxy.into();
            admission.shell.canonical_character_id = character.into();
            let expected = AdmissionError::ShellMismatch {
                galaxy: galaxy.into(),
                character: character.into(),
            };
            assert_eq!(check_admission("restoration", &admission), Err(expected));
        }
    }

    #[test]
    fn whoever_lacks_something_is_told_whether_it_takes_part_or_not() {
        let lacks = |is_spectator, packs: &[&str]| {
            let standing = Standing {
                is_spectator,
                missing_from_client: packs.iter().map(ToString::to_string).collect(),
                ..Standing::default()
            };
            standing.explained()
        };
        assert_eq!(lacks(false, &[]), None);
        let pack = "sg.shared.assets.festival.v1";
        assert_eq!(
            lacks(false, &[pack]).unwrap(),
            format!("You may not be shown everything here: your client lacks {pack}.")
        );
        assert_eq!(
            lacks(true, &[pack]).unwrap(),
            format!("You are a spectator here: your client lacks {pack}.")
        );
    }

    #[test]
    fn a_client_is_said_to_support_only_what_it_has_a_part_in() {
        use sg_modules::{
            SYS_ASSETS_STREAM_V1, SYS_DOUBLE_HOOKS_V1, SYS_EVENTS_V1, SYS_SPATIAL_V1,
        };

        let config = AdapterClientConfig::new("ws://127.0.0.1:1", "restoration", "a", "tok")
            .with_support([
                SYS_SPATIAL_V1,
                SYS_EVENTS_V1,
                SYS_DOUBLE_HOOKS_V1,
                SYS_ASSETS_STREAM_V1,
                "restoration.server.script.mechanics.v1",
            ]);
        let support = full_client_support(&config, &ContentCatalog::default());
        assert_eq!(support.capabilities, [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1]);
    }

    #[test]
    fn require_supported_allows_what_is_implemented_and_rejects_the_rest() {
        use sg_modules::{SYS_ASSETS_STREAM_V1, SYS_SPATIAL_V1};

        let mut spatial_only =
            AdapterClientConfig::new("ws://127.0.0.1:1", "restoration", "a", "tok");
        assert!(require_supported(&mut spatial_only, &[SYS_SPATIAL_V1]).is_ok());

        let mut streaming = spatial_only
            .clone()
            .with_support([SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1]);
        assert!(matches!(
            require_supported(&mut streaming, &[SYS_SPATIAL_V1]),
            Err(LinkError::Unsupported(ref cap)) if cap == SYS_ASSETS_STREAM_V1
        ));
        let both = [SYS_SPATIAL_V1, SYS_ASSETS_STREAM_V1];
        assert!(require_supported(&mut streaming, &both).is_ok());

        let mut scripted = spatial_only.with_support([SYS_SPATIAL_V1, "sg.server.script.dance.v1"]);
        assert!(scripted.check_support().is_err());
        assert!(require_supported(&mut scripted, &[SYS_SPATIAL_V1]).is_ok());
        assert!(scripted.check_support().is_ok());

        for unknown in [
            "sg.shared.capability.mail.v1",
            "sg.server.script.dance",
            "dance",
        ] {
            let mut unknown_too = streaming.clone().with_support([SYS_SPATIAL_V1, unknown]);
            assert!(matches!(
                require_supported(&mut unknown_too, &both),
                Err(LinkError::Unsupported(ref cap)) if cap == unknown
            ));
        }
    }

    #[test]
    fn entry_admission_debug_redacts_visit_token() {
        let secret = "sgvt2.ENTRY_ADMISSION_VISIT_SECRET";
        let admission = EntryAdmission {
            canonical_character_id: "han".into(),
            home_oid: 42,
            space_id: "cantina".into(),
            visit_token: secret.into(),
            shell: CharacterShell {
                origin_galaxy_id: "restoration".into(),
                canonical_character_id: "han".into(),
                ..Default::default()
            },
            mode: EntryMode::CharacterSelect,
            in_world: None,
            client: None,
            ship: None,
        };
        let debug = format!("{admission:?}");
        assert!(!debug.contains(secret), "visit_token leaked: {debug}");
        assert!(debug.contains("visit_token: \"..\""), "{debug}");
    }
}
