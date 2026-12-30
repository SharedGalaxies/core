//! Every hosted Shared Space, and what Origin Adapters can do in them.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use sg_modules::{AssetPackClaim, ClientSupport, GalaxySupport, SpaceRequirements};
use sg_proto::{
    ActionShown, CharacterShell, EmoteAction, EnterSpaceRequest, EnterSpaceResponse, ErrorCode,
    ErrorResponse, FlightPose, ModerationCommand, ModuleFrame, MoveIntent, OriginCall, Payload,
    Posture, PostureChange, Rotation, SceneEntity, ScenePerformance, SpatialChat, StateShown,
    StreamManifestDescriptor, SuiResponse, TableLookup, Transform, VisitReady,
};
use sg_runner::{AgreedEffect, Effect, Snapshot};

use crate::event::SpaceEvent;
use crate::module::ModuleHandler;
use crate::presentation::{Blocked, ClientProfile, Firewall, PackContents};
use crate::published::PublishedPacks;
use crate::scene::{Scene, SceneObject};
use crate::space::{
    unknown_visit, Admitted, AttributeChange, CharacterRef, Committed, EntityChange,
    FlightPresence, HostError, OriginAnswer, RuleSet, Shot, Space, SpaceConfig, SpacePolicy,
    Subject,
};
use crate::sui::{SuiOutcome, SuiPrompt};
use crate::token::VisitTokenVerifier;

/// A payload to send to the Origin Adapter of one Origin Galaxy.
#[derive(Clone, Debug, PartialEq)]
pub struct Delivery {
    pub origin_galaxy_id: String,
    /// The visit the payload is about, for the envelope.
    pub visit_id: u64,
    pub payload: Payload,
}

impl Delivery {
    pub(crate) fn new(origin_galaxy_id: &str, visit_id: u64, payload: impl Into<Payload>) -> Self {
        Self {
            origin_galaxy_id: origin_galaxy_id.to_owned(),
            visit_id,
            payload: payload.into(),
        }
    }
}

/// The present, on the monotonic clock that paces movement and the wall clock that expires tokens.
#[derive(Clone, Copy, Debug)]
pub struct Now {
    pub instant: Instant,
    /// Seconds since the Unix epoch.
    pub unix: u64,
}

impl Now {
    pub fn read() -> Self {
        Self {
            instant: Instant::now(),
            unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since_epoch| since_epoch.as_secs()),
        }
    }
}

/// How busy one hosted Shared Space is, without counting one galaxy's visitors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceOccupancy {
    pub space_id: String,
    pub scene_id: String,
    /// Visitors who are in the scene. One that is still loading is not among them, although it
    /// already holds a place.
    pub visitors: usize,
    pub max_visitors: usize,
    /// The Origin Galaxies the visitors come from.
    pub galaxies: BTreeSet<String>,
    /// Who the visitors are. This is for the node itself and must not leave it as it is.
    pub characters: BTreeSet<CharacterRef>,
    pub requirements: SpaceRequirements,
}

/// The Shared Spaces one Shared Core hosts.
///
/// Origin Adapters are identified by their Origin Galaxy, which has at most one connection. An
/// adapter can only act for visits it started; any other visit id is unknown to it.
pub struct SpaceManager {
    verifier: VisitTokenVerifier,
    spaces: BTreeMap<String, Space>,
    published: PublishedPacks,
    firewall: Arc<Firewall>,
    last_visit_id: u64,
}

impl SpaceManager {
    pub fn new(verifier: VisitTokenVerifier) -> Self {
        Self {
            verifier,
            spaces: BTreeMap::new(),
            published: PublishedPacks::default(),
            firewall: Arc::default(),
            last_visit_id: 0,
        }
    }

    /// Whether Origin Galaxies may publish asset packs at loopback `http://` addresses. For local
    /// development and tests.
    pub fn allow_loopback_http_packs(&mut self, allow: bool) {
        self.published.allow_loopback_http(allow);
    }

    /// Tells everyone who enters from now on where to get the asset packs that an Origin Galaxy
    /// publishes, until its adapter disconnects. If one of them cannot be used, it refuses them
    /// all, so that whoever runs the galaxy finds out.
    pub fn publish_packs(
        &mut self,
        origin_galaxy_id: &str,
        packs: &[StreamManifestDescriptor],
    ) -> Result<(), ErrorResponse> {
        self.published.set(origin_galaxy_id, packs)
    }

    /// Says what the clients of an Origin Galaxy can show without any asset pack. Until then, they are
    /// taken to have nothing but what is in their asset packs.
    pub fn pin_client(&mut self, origin_galaxy_id: &str, profile: ClientProfile) {
        self.firewall.pin(origin_galaxy_id, profile);
    }

    /// Says what is in an asset pack, so that visitors whose clients have it are shown that. It takes the
    /// place of what was known of the pack.
    pub fn register_pack(&mut self, pack_id: &str, contents: PackContents) {
        self.firewall.register(pack_id, contents);
    }

    /// What clients were not sent since the last time because they lack it. Only the latest are kept.
    pub fn take_blocked(&mut self) -> Vec<Blocked> {
        self.firewall.take_blocked()
    }

    /// Opens a Shared Space to visitors using [`SpacePolicy::default`].
    pub fn host(&mut self, config: SpaceConfig) -> Result<(), HostError> {
        self.host_with_policy(config, SpacePolicy::default())
    }

    /// Opens a Shared Space to visitors with explicit lifecycle and resource [`SpacePolicy`].
    pub fn host_with_policy(
        &mut self,
        config: SpaceConfig,
        policy: SpacePolicy,
    ) -> Result<(), HostError> {
        let space_id = config.space_id.clone();
        if self.spaces.contains_key(&space_id) {
            return Err(HostError::DuplicateSpace(space_id));
        }
        let space = Space::new(config, policy, self.firewall.clone())?;
        self.spaces.insert(space_id, space);
        Ok(())
    }

    /// Closes a Shared Space and tells everyone who is in it why. `None` if it is not hosted.
    pub fn unhost(&mut self, space_id: &str, reason: &str) -> Option<Vec<Delivery>> {
        let space = self.spaces.remove(space_id)?;
        Some(space.close(reason))
    }

    /// Everyone who is in a Shared Space or on the way in. `None` if it is not hosted.
    pub fn visit_ids(&self, space_id: &str) -> Option<Vec<u64>> {
        self.spaces.get(space_id).map(Space::visit_ids)
    }

    /// How busy each hosted Shared Space is, in order of their IDs.
    pub fn occupancy(&self) -> Vec<SpaceOccupancy> {
        self.spaces.values().map(Space::occupancy).collect()
    }

    /// Silently sweeps expired `Preparing` visits across all hosted Shared Spaces, freeing
    /// reserved capacity without emitting `VisitorLeft`. Returns the number of expired visits.
    pub fn sweep_expired_preparations(&mut self, now: Instant) -> usize {
        self.spaces
            .values_mut()
            .map(|space| space.sweep_expired_preparations(now))
            .sum()
    }

    /// Registers a typed [`ModuleHandler`] for a required module on `space_id`.
    pub fn register_module_handler(
        &mut self,
        space_id: &str,
        handler: Box<dyn ModuleHandler>,
    ) -> Result<(), ErrorResponse> {
        self.space_by_id(space_id)?.register_module_handler(handler)
    }

    /// Sets a visitor's persistent module state snapshot for a required module.
    pub fn set_visitor_module_state(
        &mut self,
        visit_id: u64,
        module_id: impl Into<String>,
        payload: Vec<u8>,
    ) -> Result<(), ErrorResponse> {
        self.space_of(visit_id)?
            .set_visitor_module_state(visit_id, module_id, payload)
    }

    /// Clears a visitor's persistent module state snapshot for `module_id`.
    pub fn clear_visitor_module_state(
        &mut self,
        visit_id: u64,
        module_id: &str,
    ) -> Result<(), ErrorResponse> {
        self.space_of(visit_id)?
            .clear_visitor_module_state(visit_id, module_id)
    }

    /// Tells the Origin Galaxy of an active visitor something that happened to it, as
    /// [`ModuleContext::notify_origin`](crate::ModuleContext::notify_origin) does, on behalf of a
    /// required module. The event has to be among the
    /// [`event_kinds`](ModuleHandler::event_kinds) of the module's handler.
    ///
    /// The caller fills in `occurred_at_unix` when it sends the notification.
    pub fn notify_origin<K: AsRef<str>, V: AsRef<str>>(
        &mut self,
        visit_id: u64,
        module_id: &str,
        name: impl AsRef<str>,
        facts: impl IntoIterator<Item = (K, V)>,
    ) -> Result<Delivery, ErrorResponse> {
        self.space_of(visit_id)?
            .notify_origin(visit_id, module_id, name, facts)
    }

    /// Spawns a generic [`SceneEntity`] inside `space_id`.
    pub fn spawn_scene_entity(
        &mut self,
        space_id: &str,
        module_id: impl Into<String>,
        owner_visit_id: u64,
        template_path: impl Into<String>,
        transform: Option<Transform>,
        state_payload: Vec<u8>,
    ) -> Result<SceneEntity, ErrorResponse> {
        self.space_by_id(space_id)?.spawn_entity(
            module_id,
            owner_visit_id,
            template_path,
            transform,
            state_payload,
        )
    }

    /// Removes a generic [`SceneEntity`] from `space_id`.
    pub fn remove_scene_entity(
        &mut self,
        space_id: &str,
        entity_id: u64,
    ) -> Result<Option<SceneEntity>, ErrorResponse> {
        Ok(self.space_by_id(space_id)?.remove_entity(entity_id))
    }

    /// Starts a visit, or refuses it. The first delivery always answers the request.
    pub fn enter_space(
        &mut self,
        origin_galaxy_id: &str,
        galaxy: &GalaxySupport,
        request_seq: u64,
        request: EnterSpaceRequest,
        now: Now,
    ) -> Vec<Delivery> {
        let space_id = request.space_id.clone();
        let defer_ready = request.defer_ready;
        match self.admit(origin_galaxy_id, galaxy, request, now) {
            Ok((visit_id, shell, mut admitted)) => {
                let space = self
                    .spaces
                    .get_mut(&space_id)
                    .expect("a character is only admitted to a hosted space");

                tracing::info!(
                    origin_galaxy_id,
                    space_id,
                    visit_id,
                    defer_ready,
                    "visit started"
                );
                let mut present = space.visiting_galaxies();
                present.insert(origin_galaxy_id.to_owned());
                let optional = self.published.optional_for(&present, &space.asset_packs());
                if admitted.kit.streams() {
                    let offered = optional.iter().map(|pack| pack.pack_id.clone());
                    admitted.offered = offered.collect();
                }
                let mut deliveries = space.enter(
                    origin_galaxy_id,
                    visit_id,
                    request_seq,
                    shell,
                    admitted,
                    defer_ready,
                    now.instant,
                );
                if let Some(Payload::EnterSpaceResp(answer)) =
                    deliveries.first_mut().map(|answer| &mut answer.payload)
                {
                    answer.optional_packs = optional;
                }
                deliveries
            }
            Err(rejection) => {
                let reason = &rejection.message;
                tracing::info!(origin_galaxy_id, space_id, reason, "entry refused");
                let refusal = EnterSpaceResponse {
                    request_seq,
                    space_id,
                    rejection: Some(rejection.in_reply_to(request_seq)),
                    ..Default::default()
                };
                vec![Delivery::new(origin_galaxy_id, 0, refusal)]
            }
        }
    }

    /// Marks a deferred (`Preparing`) visit as ready, announcing `VisitorJoined` to peers. From then on, the
    /// client is shown what is in the packs that `ready` says it has got.
    pub fn visit_ready(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        ready: VisitReady,
        now: Now,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .visit_ready(origin_galaxy_id, visit_id, ready, now.instant)
    }

    /// Decides whether a character may enter. Returns a new visit id and the shell to show there.
    fn admit(
        &mut self,
        origin_galaxy_id: &str,
        galaxy: &GalaxySupport,
        request: EnterSpaceRequest,
        now: Now,
    ) -> Result<(u64, CharacterShell, Admitted), ErrorResponse> {
        let space_id = request.space_id;
        let space = self.spaces.get_mut(&space_id).ok_or_else(|| {
            ErrorResponse::new(
                ErrorCode::UnknownSpace,
                format!("Shared Space `{space_id}` is not hosted here"),
            )
        })?;
        space.sweep_expired_preparations(now.instant);

        let claims = self
            .verifier
            .verify(&request.visit_token, origin_galaxy_id, &space_id, now.unix)
            .map_err(|error| ErrorResponse::new(ErrorCode::InvalidVisitToken, error.to_string()))?;
        // The shell is what others see, so it must be the character the token vouches for.
        let mut shell = request.character_shell.unwrap_or_default();
        if shell.canonical_character_id != claims.canonical_character_id
            || shell.origin_galaxy_id != claims.origin_galaxy_id
        {
            return Err(ErrorResponse::new(
                ErrorCode::InvalidVisitToken,
                "the visit token and the Character Shell name different characters",
            ));
        }
        // Unset, or a number that JSON connections cannot be sent.
        if !(shell.scale.is_finite() && shell.scale > 0.0) {
            shell.scale = 1.0;
        }

        let client = request.client_support.map(|client| {
            let claims = client.asset_packs.into_iter();
            let claims =
                claims.map(|claim| AssetPackClaim::new(claim.pack_id, Some(claim.catalog_hash)));
            ClientSupport::new(client.capabilities, claims)
        });

        let character = CharacterRef::new(&shell.origin_galaxy_id, &shell.canonical_character_id);
        // No galaxy has the first-party module of another, whatever its adapter says.
        let mut galaxy = galaxy.clone();
        galaxy
            .supports
            .retain(|id| id.can_be_supported_by(origin_galaxy_id));
        let admitted = space.admit(&galaxy, client.as_ref(), &character)?;
        self.last_visit_id += 1;
        Ok((self.last_visit_id, shell, admitted))
    }

    /// Moves a visitor and shows it to the others, or corrects the sender.
    pub fn move_visitor(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        intent: MoveIntent,
        now: Now,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .move_visitor(origin_galaxy_id, visit_id, intent, None, now.instant)
    }

    /// Moves a visitor who `asked` to go elsewhere. The sender gets one answer: a correction, or an
    /// acknowledgement if the visitor ends up at the place asked for.
    pub fn redirect_visitor(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        asked: Transform,
        intent: MoveIntent,
        now: Now,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_of(visit_id)?;
        space.move_visitor(origin_galaxy_id, visit_id, intent, Some(asked), now.instant)
    }

    /// Delivers spatial chat to nearby visitors (or opens a built-in SUI on slash triggers).
    pub fn spatial_chat(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        chat: SpatialChat,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .spatial_chat(origin_galaxy_id, visit_id, chat)
    }

    /// Delivers an emote action to nearby visitors unless muted.
    pub fn emote_action(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        emote: EmoteAction,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .emote_action(origin_galaxy_id, visit_id, emote)
    }

    /// Updates a visitor's authoritative posture and shows it to nearby visitors.
    pub fn posture_change(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        change: PostureChange,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .posture_change(origin_galaxy_id, visit_id, change)
    }

    /// Opens a generic SUI window for a visitor and returns its `sui_id` and delivery. The visitor's
    /// answer comes back from [`Self::sui_response`]. Refused while the visitor has
    /// [`MAX_ACTIVE_SUIS_PER_VISIT`](crate::MAX_ACTIVE_SUIS_PER_VISIT) windows open.
    pub fn open_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        prompt: SuiPrompt,
    ) -> Result<(u32, Vec<Delivery>), ErrorResponse> {
        self.space_of(visit_id)?
            .open_sui(origin_galaxy_id, visit_id, prompt)
    }

    /// Withdraws an active SUI window for a visitor.
    pub fn close_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        sui_id: u32,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .close_sui(origin_galaxy_id, visit_id, sui_id)
    }

    /// Opens the built-in Space Directory SUI listing present visitors and their Origin Galaxies.
    pub fn open_directory_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .open_directory_sui(origin_galaxy_id, visit_id)
    }

    /// Opens the built-in Space Info / Welcome SUI dialog.
    pub fn open_space_info_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .open_space_info_sui(origin_galaxy_id, visit_id)
    }

    /// Opens the built-in Visitor Search SUI input prompt.
    pub fn open_search_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .open_search_sui(origin_galaxy_id, visit_id)
    }

    /// Handles a visitor's response to an active SUI window. An answer to a window opened with
    /// [`Self::open_sui`] is returned for the host to act on.
    pub fn sui_response(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        response: SuiResponse,
    ) -> Result<SuiOutcome, ErrorResponse> {
        self.space_of(visit_id)?
            .sui_response(origin_galaxy_id, visit_id, response)
    }

    /// Executes a space-scoped moderation command.
    pub fn moderate(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        command: ModerationCommand,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .moderate(origin_galaxy_id, visit_id, command)
    }

    /// Routes a `ModuleFrame` for a module that the visitor's space requires.
    pub fn module_frame(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .module_frame(origin_galaxy_id, visit_id, frame)
    }

    /// Starts to collect the events of a Shared Space for [`Self::take_events`].
    pub fn observe(&mut self, space_id: &str) -> Result<(), ErrorResponse> {
        self.space_by_id(space_id)?.observe();
        Ok(())
    }

    /// What happened in the observed Shared Spaces since the last call, with the ID of each space.
    pub fn take_events(&mut self) -> Vec<(String, SpaceEvent)> {
        let mut all = Vec::new();
        for (id, space) in &mut self.spaces {
            all.extend(space.take_events().into_iter().map(|e| (id.clone(), e)));
        }
        all
    }

    /// What Origin Galaxies answered to [`Self::call_origin`] and [`Self::look_up`] since the last call,
    /// with the ID of each space.
    pub fn take_answers(&mut self) -> Vec<(String, OriginAnswer)> {
        let mut all = Vec::new();
        for (id, space) in &mut self.spaces {
            let answers = space.take_answers().into_iter();
            all.extend(answers.map(|answer| (id.clone(), answer)));
        }
        all
    }

    /// The question that a frame of `sg.server.capability.double_hooks.v1` asks about its visitor.
    /// `None` if it asks none, or one that the space settles by itself, or if the visit is not this
    /// Origin Galaxy's.
    pub fn hook_question(
        &self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Option<SpaceEvent> {
        let mut spaces = self.spaces.values();
        let space = spaces.find(|space| space.has_visit(visit_id))?;
        space.hook_question(origin_galaxy_id, visit_id, frame)
    }

    /// Answers a question of `sg.server.capability.double_hooks.v1` that is not to go ahead.
    pub fn refuse_hook(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_of(visit_id)?;
        Ok(space.refuse_hook(origin_galaxy_id, visit_id, frame))
    }

    /// Has the galaxies of visitors apply rules to what the unsaved doubles do, until
    /// [`Self::remove_rules`].
    pub fn add_rules(
        &mut self,
        space_id: &str,
        rules: RuleSet,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        self.space_by_id(space_id)?.add_rules(rules)
    }

    pub fn remove_rules(
        &mut self,
        space_id: &str,
        id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        Ok(self.space_by_id(space_id)?.remove_rules(id))
    }

    /// Asks a visitor's galaxy to do something with the unsaved double. Its ids are filled in here.
    pub fn call_origin(
        &mut self,
        space_id: &str,
        visit_id: u64,
        call: OriginCall,
        target: Option<Subject>,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.call_origin(visit_id, call, target)
    }

    /// Reads a row of a table that a visitor's galaxy runs with.
    pub fn look_up(
        &mut self,
        space_id: &str,
        visit_id: u64,
        lookup: TableLookup,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        self.space_by_id(space_id)?.look_up(visit_id, lookup)
    }

    /// Waits no longer for the answer to a call.
    pub fn forget_call(&mut self, space_id: &str, call_id: u64) -> Result<(), ErrorResponse> {
        self.space_by_id(space_id)?.forget_call(call_id);
        Ok(())
    }

    /// Whether somebody still waits for the answer to a call.
    pub fn awaits_call(&self, space_id: &str, call_id: u64) -> bool {
        let space = self.spaces.get(space_id);
        space.is_some_and(|space| space.awaits_call(call_id))
    }

    /// Shows numbers of a visitor or entity, for as long as it is there.
    pub fn show_attributes(
        &mut self,
        space_id: &str,
        subject: Subject,
        changes: Vec<AttributeChange>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.show_attributes(subject, changes)
    }

    /// Shows that a visitor or entity is in some state, or is no longer.
    pub fn show_state(
        &mut self,
        space_id: &str,
        subject: Subject,
        state: StateShown,
        now: Now,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.show_state(subject, state, now.instant)
    }

    /// Applies what the Runner of `runner_origin` proposed in a transaction, all of it or none, and
    /// at most once.
    pub fn commit(
        &mut self,
        space_id: &str,
        runner_origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
        now: Now,
    ) -> Result<Committed, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.commit(runner_origin, tx_id, effects, None, now.instant)
    }

    /// Does as [`Self::commit`], but only if what applies is exactly what [`Self::prepare`] returned. With
    /// an error, nothing has changed.
    pub fn commit_prepared(
        &mut self,
        space_id: &str,
        runner_origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
        prepared: &[Effect],
        now: Now,
    ) -> Result<Committed, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.commit(runner_origin, tx_id, effects, Some(prepared), now.instant)
    }

    /// What [`Self::commit`] would apply, or why it would not. Nothing comes of it, and nobody hears of it.
    pub fn prepare(
        &mut self,
        space_id: &str,
        runner_origin: &str,
        tx_id: u64,
        effects: &[AgreedEffect],
        now: Now,
    ) -> Result<Vec<Effect>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.prepare(runner_origin, tx_id, effects, now.instant)
    }

    /// The buffs that visitors were shown in a way of their own and that nobody has decided on for this
    /// one, who came later, each with the Origin Galaxy of its Runner and for as long as it still lasts.
    pub fn unpresented(&self, visit_id: u64, now: Now) -> Vec<(String, Effect)> {
        let mut spaces = self.spaces.values();
        let space = spaces.find(|space| space.has_visit(visit_id));
        space.map_or_else(Vec::new, |space| space.unpresented(visit_id, now.instant))
    }

    /// Shows a visitor one of the buffs of [`Self::unpresented`] as `view`, or nothing of it.
    pub fn present(
        &mut self,
        visit_id: u64,
        effect: &Effect,
        view: Option<&Effect>,
        now: Now,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?
            .present_buff(visit_id, effect, view, now.instant)
    }

    /// The buffs of Origin Runners in a space, each with the Origin Galaxy of its Runner and for as long
    /// as it still lasts.
    pub fn lasting(&self, space_id: &str, now: Now) -> Vec<(String, Effect)> {
        let space = self.spaces.get(space_id);
        space.map_or_else(Vec::new, |space| space.lasting(now.instant))
    }

    /// What is known of a visitor's character, for an Origin Runner to begin its shadow with.
    pub fn snapshot(&self, visit_id: u64) -> Option<Snapshot> {
        let mut spaces = self.spaces.values();
        spaces.find_map(|space| space.snapshot(visit_id))
    }

    /// What tells a visitor's client apart from others of its galaxy, in what it can be shown. Those with
    /// the same can show the same.
    pub fn client_class(&self, visit_id: u64) -> Vec<String> {
        let kit = self.spaces.values().find_map(|space| space.kit(visit_id));
        kit.map_or_else(Vec::new, |(_, kit)| self.firewall.class(kit))
    }

    /// Whether a visitor's client is known to have what it takes to show an effect as it is.
    pub fn can_show(&self, visit_id: u64, effect: &Effect) -> bool {
        let kit = self.spaces.values().find_map(|space| space.kit(visit_id));
        kit.is_some_and(|(galaxy, kit)| self.firewall.can_show(galaxy, kit, effect))
    }

    /// Lets text float up from a visitor or entity.
    pub fn show_fly_text(
        &mut self,
        space_id: &str,
        subject: Subject,
        text: &str,
        color: u32,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.show_fly_text(subject, text, color, audience)
    }

    /// Shows something that one does, perhaps to another. Nothing follows from it.
    pub fn show_action(
        &mut self,
        space_id: &str,
        actor: Subject,
        target: Option<Subject>,
        action: ActionShown,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.show_action(actor, target, action, audience)
    }

    /// The Shared Space of a visitor who is done loading, if the visit is this Origin Galaxy's.
    pub fn space_with(&self, origin_galaxy_id: &str, visit_id: u64) -> Option<&str> {
        let mut spaces = self.spaces.iter();
        let found = spaces.find(|(_, space)| space.is_present(origin_galaxy_id, visit_id));
        found.map(|(id, _)| id.as_str())
    }

    /// Whether a visitor is muted in its Shared Space.
    pub fn is_muted(&self, visit_id: u64) -> bool {
        self.spaces.values().any(|space| space.is_muted(visit_id))
    }

    /// Where a visitor who is done loading is, and in which posture.
    pub fn presence(&self, visit_id: u64) -> Option<(Transform, Posture)> {
        let mut spaces = self.spaces.values();
        spaces.find_map(|space| space.presence(visit_id))
    }

    /// How a visitor who is done loading flies. `None` for one who does not.
    pub fn flight(&self, visit_id: u64) -> Option<FlightPresence> {
        let mut spaces = self.spaces.values();
        spaces.find_map(|space| space.flight(visit_id))
    }

    /// Carries out a `FlightIntent` that leads elsewhere than its sender asked, who is told so. `None`
    /// for a frame that is no such intent.
    pub fn redirect_flight(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: &ModuleFrame,
        now: Now,
    ) -> Option<Result<Vec<Delivery>, ErrorResponse>> {
        self.sweep_expired_preparations(now.instant);
        let space = self.space_of(visit_id).ok()?;
        space.redirect_flight(origin_galaxy_id, visit_id, frame)
    }

    /// Puts the ship of a visitor of any Origin Galaxy in `space_id` somewhere.
    pub fn place_flight(
        &mut self,
        space_id: &str,
        visit_id: u64,
        pose: FlightPose,
        now: Now,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.place_flight(visit_id, pose, now.instant)
    }

    /// Shows a shot that nobody reported. Nothing follows from it.
    pub fn show_shot(
        &mut self,
        space_id: &str,
        shooter: Subject,
        target: Option<Subject>,
        shot: Shot,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        space.show_shot(shooter, target, shot, audience)
    }

    /// Metres between two places in a Shared Space. `None` if one of them is not in its scene.
    pub fn distance(&self, space_id: &str, from: &Transform, to: &Transform) -> Option<f32> {
        self.spaces.get(space_id)?.distance_between(from, to)
    }

    /// Answers a `MoveIntent` that is not carried out.
    pub fn refuse_move(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        intent: &MoveIntent,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_of(visit_id)?;
        Ok(space.refuse_move(origin_galaxy_id, visit_id, intent))
    }

    /// Answers a `PostureChange` that is not carried out.
    pub fn refuse_posture(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_of(visit_id)?;
        Ok(space.refuse_posture(origin_galaxy_id, visit_id))
    }

    /// Opens a window as [`Self::open_sui`] does, for a visitor of any Origin Galaxy in `space_id`.
    pub fn open_window(
        &mut self,
        space_id: &str,
        visit_id: u64,
        prompt: SuiPrompt,
    ) -> Result<(u32, Vec<Delivery>), ErrorResponse> {
        prompt.check_size()?;
        let space = self.space_by_id(space_id)?;
        let origin = space.origin_of(visit_id).map(str::to_owned);
        let origin = origin.ok_or_else(|| unknown_visit(visit_id))?;
        space.open_sui(&origin, visit_id, prompt)
    }

    /// Withdraws a window that [`Self::open_window`] opened.
    pub fn close_window(
        &mut self,
        space_id: &str,
        visit_id: u64,
        sui_id: u32,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let space = self.space_by_id(space_id)?;
        let origin = space.origin_of(visit_id).map(str::to_owned);
        let origin = origin.ok_or_else(|| unknown_visit(visit_id))?;
        space.close_sui(&origin, visit_id, sui_id)
    }

    /// Puts an entity into the scene of a Shared Space that requires
    /// `sg.shared.capability.scene.v1`, and shows it to the visitors. Its `module_id` says who it
    /// belongs to. Returns its id.
    pub fn show_entity(
        &mut self,
        space_id: &str,
        entity: SceneEntity,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        self.show_entity_within(space_id, entity, None)
    }

    /// As [`Self::show_entity`], for one that visitors can use from `use_range` metres away instead of
    /// [`USE_RANGE`](crate::USE_RANGE).
    pub fn show_entity_within(
        &mut self,
        space_id: &str,
        entity: SceneEntity,
        use_range: Option<f32>,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        self.space_by_id(space_id)?.show_entity(entity, use_range)
    }

    /// Moves an entity that belongs to `owner`, at `speed` metres per second or at once if that is 0.
    pub fn move_entity(
        &mut self,
        space_id: &str,
        owner: &str,
        entity_id: u64,
        transform: Transform,
        orientation: Option<Rotation>,
        speed: f32,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_by_id(space_id)?
            .move_entity(owner, entity_id, transform, orientation, speed)
    }

    /// Changes the look or the names of an entity that belongs to `owner`.
    pub fn change_entity(
        &mut self,
        space_id: &str,
        owner: &str,
        entity_id: u64,
        change: EntityChange,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_by_id(space_id)?
            .change_entity(owner, entity_id, change)
    }

    /// The objects that the scene of a Shared Space started with, by the ids of their entities.
    /// They belong to every owner.
    pub fn scene_objects(&self, space_id: &str) -> Vec<(u64, SceneObject)> {
        let space = self.spaces.get(space_id).into_iter();
        let objects = space.flat_map(Space::scene_objects);
        objects.map(|(id, object)| (id, object.clone())).collect()
    }

    /// The scene that a space began with, with everything solid where it is now.
    pub fn scene(&self, space_id: &str) -> Option<&Scene> {
        self.spaces.get(space_id).map(Space::scene)
    }

    /// Where visitors of a space arrive.
    pub fn spawn(&self, space_id: &str) -> Option<Transform> {
        self.spaces.get(space_id).map(Space::spawn)
    }

    /// Takes an entity that belongs to `owner` out of the scene.
    pub fn hide_entity(
        &mut self,
        space_id: &str,
        owner: &str,
        entity_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_by_id(space_id)?.hide_entity(owner, entity_id)
    }

    /// Shows a performance to the visitors of `audience`, or to everyone near it.
    pub fn perform(
        &mut self,
        space_id: &str,
        performance: ScenePerformance,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_by_id(space_id)?.perform(performance, audience)
    }

    /// Shows a text that nobody says to the visitors of `audience`, or to everyone.
    pub fn notice(
        &mut self,
        space_id: &str,
        text: &str,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_by_id(space_id)?.notice(text, audience)
    }

    /// Ends a visit at its Origin Adapter's request.
    pub fn leave_space(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.space_of(visit_id)?.leave(origin_galaxy_id, visit_id)
    }

    /// Ends every visit of an Origin Adapter whose connection is gone.
    pub fn adapter_disconnected(&mut self, origin_galaxy_id: &str) -> Vec<Delivery> {
        self.published.clear(origin_galaxy_id);
        self.spaces
            .values_mut()
            .flat_map(|space| space.adapter_disconnected(origin_galaxy_id))
            .collect()
    }

    fn space_of(&mut self, visit_id: u64) -> Result<&mut Space, ErrorResponse> {
        self.spaces
            .values_mut()
            .find(|space| space.has_visit(visit_id))
            .ok_or_else(|| unknown_visit(visit_id))
    }

    fn space_by_id(&mut self, space_id: &str) -> Result<&mut Space, ErrorResponse> {
        self.spaces.get_mut(space_id).ok_or_else(|| {
            ErrorResponse::new(
                ErrorCode::UnknownSpace,
                format!("Shared Space `{space_id}` is not hosted here"),
            )
        })
    }
}
