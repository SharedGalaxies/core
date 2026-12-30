//! One hosted Shared Space and the visits in it.

mod commit;
mod flight;
mod gameplay;
mod scene;

use std::collections::{BTreeMap, BTreeSet};
use std::f32::consts::TAU;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

use sg_assets::manifest::parse_ed25519_signature;
use sg_collision::{MoveState, MoveVerdict, Outside, Placement, SceneCollision, Vec3};
use sg_modules::{
    admit_lacking, Admission, AssetPackId, ClientSupport, EntryRejection, GalaxySupport,
    RequirementId, Role, SpaceRequirements, SYS_DOUBLE_HOOKS_V1, SYS_EVENTS_V1, SYS_FLIGHT_V1,
    SYS_SCENE_V1, SYS_WORLD_V1,
};
use sg_proto::{
    AssetPackClaim, CharacterShell, EmoteAction, EnterSpaceResponse, ErrorCode, ErrorResponse,
    LeaveReason, MissingSupport, ModerationAction, ModerationCommand, ModuleFrame,
    ModuleStateSnapshot, MoveAck, MoveCorrection, MoveIntent, MoveRejection, Payload, Posture,
    PostureChange, SceneCellDescriptor, SceneDescriptor, SceneEntity, SceneEntityShown, SceneFrame,
    SceneNotice, SpatialChat, StreamManifestDescriptor, SuiButton, SuiClose, SuiResponse,
    Transform, VisitReady, VisitRole, Visitor, VisitorJoined, VisitorKicked, VisitorLeft,
    VisitorTransform,
};
use sha2::{Digest, Sha256};

use crate::event::{place_data, posture_name, SpaceEvent};
use crate::manager::{Delivery, SpaceOccupancy};
use crate::module::{
    ensure_declared_module, insert_entity, notify_origin_checked, set_visitor_state_checked,
    spawn_entity_checked, ModuleBudgets, ModuleContext, ModuleHandler, Notices,
};
use crate::movement::{self, TravelTime};
use crate::presentation::{ClientKit, Firewall};
use crate::scene::Scene;
use crate::sui::{
    parse_sui_command, ActiveSui, CustomSuiEvent, DirectoryEntry, SuiCommand, SuiOutcome,
    SuiPrompt, SuiSessions,
};

/// Default radius (in metres) within which spatial chat, emotes and postures reach other visitors.
pub const DEFAULT_SPATIAL_CHAT_RANGE: f32 = 32.0;

/// Default maximum duration a deferred (`VisitPhase::Preparing`) visit may reserve capacity before
/// being silently expired.
pub const DEFAULT_PREPARE_TIMEOUT: Duration = Duration::from_secs(30);

pub use commit::{Committed, RunnerWindow};
use flight::Flight;
pub use flight::{FlightPresence, Shot};
use gameplay::Gameplay;
pub use gameplay::{AttributeChange, OriginAnswer, RuleSet, Subject};
pub(crate) use scene::check_labels;
pub(crate) use scene::check_use_range;
pub use scene::{EntityChange, MAX_USE_RANGE, USE_RANGE};

const SEARCH_MAX_INPUT_LENGTH: u32 = 64;

/// A character, identified across Origin Galaxies. A canonical character id alone is only unique
/// within its Origin Galaxy.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CharacterRef {
    pub origin_galaxy_id: String,
    pub canonical_character_id: String,
}

impl CharacterRef {
    pub fn new(
        origin_galaxy_id: impl Into<String>,
        canonical_character_id: impl Into<String>,
    ) -> Self {
        Self {
            origin_galaxy_id: origin_galaxy_id.into(),
            canonical_character_id: canonical_character_id.into(),
        }
    }
}

/// What an operator declares to host a Shared Space.
#[derive(Clone, Debug)]
pub struct SpaceConfig {
    pub space_id: String,
    /// The scene Origin Galaxies load for this space.
    pub scene_id: String,
    /// What it consists of. Visitors arrive at its default spawn point.
    pub scene: Scene,
    pub max_visitors: usize,
    /// Maximum 3D distance in metres at which spatial chat, emotes and postures are delivered.
    pub spatial_chat_range: f32,
    pub requirements: SpaceRequirements,
    /// Characters allowed to moderate this space, and only this space.
    pub moderators: BTreeSet<CharacterRef>,
}

impl SpaceConfig {
    /// Default maximum duration a deferred (`Preparing`) visit may hold reserved capacity.
    pub const DEFAULT_PREPARE_TIMEOUT: Duration = DEFAULT_PREPARE_TIMEOUT;

    /// Returns the default runtime [`SpacePolicy`] used when hosting a space with
    /// [`SpaceManager::host`](crate::SpaceManager::host).
    pub fn default_policy() -> SpacePolicy {
        SpacePolicy::default()
    }

    /// Validates stream manifest declarations on `requirements.asset_packs`:
    /// rejects duplicate pack ids and malformed `ed25519:<base64url>` signatures.
    pub fn validate_stream_manifests(&self) -> Result<(), HostError> {
        let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
        for pack in &self.requirements.asset_packs {
            let id = pack.id.as_str();
            if !seen_ids.insert(id) {
                return Err(HostError::InvalidStreamManifest {
                    space_id: self.space_id.clone(),
                    reason: format!("duplicate asset pack `{id}`"),
                });
            }
            if let Some(manifest) = &pack.stream_manifest {
                if parse_ed25519_signature(manifest.signature()).is_err() {
                    return Err(HostError::InvalidStreamManifest {
                        space_id: self.space_id.clone(),
                        reason: format!(
                            "stream manifest for `{id}` must have a valid `ed25519:<base64url>` signature"
                        ),
                    });
                }
            }
        }
        Ok(())
    }
}

/// Runtime lifecycle and resource limits applied to a hosted Shared Space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpacePolicy {
    /// Maximum duration a deferred (`Preparing`) visit may reserve capacity before being silently
    /// expired. Must be greater than zero.
    pub prepare_timeout: Duration,
    /// Aggregate budgets enforced on module visitor state and [`SceneEntity`] tables.
    pub module_budgets: ModuleBudgets,
}

impl Default for SpacePolicy {
    fn default() -> Self {
        Self {
            prepare_timeout: DEFAULT_PREPARE_TIMEOUT,
            module_budgets: ModuleBudgets::default(),
        }
    }
}

impl SpacePolicy {
    /// Overrides the maximum preparation duration for deferred visits.
    pub fn with_prepare_timeout(mut self, prepare_timeout: Duration) -> Self {
        self.prepare_timeout = prepare_timeout;
        self
    }

    /// Overrides the module state and entity resource budgets.
    pub fn with_module_budgets(mut self, module_budgets: ModuleBudgets) -> Self {
        self.module_budgets = module_budgets;
        self
    }
}

/// Why a [`SpaceConfig`] cannot be hosted.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostError {
    #[error("Shared Space `{0}` is already hosted")]
    DuplicateSpace(String),
    #[error("the scene of Shared Space `{0}` has no default spawn point on a walkable floor")]
    UnusableSpawn(String),
    #[error("the scene of Shared Space `{0}` has no positive maximum run speed")]
    InvalidSpeed(String),
    #[error("Shared Space `{0}` has no positive spatial chat range")]
    InvalidSpatialRange(String),
    #[error("Shared Space `{0}` has no positive prepare timeout")]
    InvalidPrepareTimeout(String),
    #[error("the collision artifact of Shared Space `{0}` could not be encoded")]
    InvalidCollision(String),
    #[error("Shared Space `{space_id}` does not require `{missing}`, which its scene needs")]
    UndeclaredNeed { space_id: String, missing: String },
    #[error("Shared Space `{space_id}` has invalid stream manifest configuration: {reason}")]
    InvalidStreamManifest { space_id: String, reason: String },
}

/// Lifecycle phase of a visit inside a Shared Space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VisitPhase {
    /// Reserved capacity and returned `EnterSpaceResponse`; not yet announced to peers.
    Preparing { entered_at: Instant },
    /// Announced to peers via `VisitorJoined` and participating in spatial simulation.
    Active,
}

/// The rules of one Shared Space. Methods that act for a visit take the Origin Galaxy asking, and
/// treat a visit that is not its own as unknown.
pub(crate) struct Space {
    config: SpaceConfig,
    policy: SpacePolicy,
    scene_descriptor: SceneDescriptor,
    spawn: MoveState,
    /// Latest monotonic instant observed by this space, used for lazy preparation sweeps.
    clock: Option<Instant>,
    /// Keyed by visit id, so in order of arrival.
    visits: BTreeMap<u64, Visit>,
    /// Generic module-owned scene entities present in this space.
    entities: BTreeMap<u64, SceneEntity>,
    /// How far away visitors can use an entity, for those with a range of their own.
    use_ranges: BTreeMap<u64, f32>,
    next_entity_id: u64,
    /// Optional server-side handlers registered for required modules.
    module_handlers: BTreeMap<String, Box<dyn ModuleHandler>>,
    notices: Notices,
    /// Characters muted in this space only.
    muted: BTreeSet<CharacterRef>,
    /// Characters banned from entering this space only.
    banned: BTreeSet<CharacterRef>,
    /// Visitors that missed a posture change because they were out of range or preparing, as
    /// pairs of the observer's visit id and the changed visitor's.
    missed_postures: BTreeSet<(u64, u64)>,
    /// What scripts arranged with the doubles of visitors, and what they show.
    gameplay: Gameplay,
    /// What everything goes through that clients are shown.
    firewall: Arc<Firewall>,
    /// Whether nobody is to hear of what happens, as it is about to be taken back.
    is_rehearsing: bool,
    /// What happened since it was last asked for, if anyone does.
    events: Option<Vec<SpaceEvent>>,
}

/// A visitor whom the space takes in.
pub(crate) struct Admitted {
    admission: Admission,
    pub(crate) kit: ClientKit,
    /// The optional asset packs that it is told of and can stream.
    pub(crate) offered: BTreeSet<String>,
    /// Whether its galaxy has `sg.server.capability.double_hooks.v1`.
    has_hooks: bool,
    start: MoveState,
}

/// One character's presence in a Shared Space.
pub(crate) struct Visit {
    pub(crate) origin_galaxy_id: String,
    pub(crate) shell: CharacterShell,
    role: Role,
    /// The optional modules that it brings.
    modules: BTreeSet<RequirementId>,
    /// What it lacks to be more than a spectator.
    missing: EntryRejection,
    /// Every Capability and Script Module that the space can use with it.
    supports: BTreeSet<RequirementId>,
    /// Whether its galaxy has `sg.server.capability.double_hooks.v1`, whatever its role lets it
    /// use.
    has_hooks: bool,
    /// What its client has to show things with.
    pub(crate) kit: ClientKit,
    /// The optional asset packs that it was told of and may have got since.
    offered: BTreeSet<String>,
    phase: VisitPhase,
    state: MoveState,
    /// Set for as long as the visit lasts, if the visitor flies.
    flight: Option<Flight>,
    posture: Posture,
    travel_time: TravelTime,
    suis: SuiSessions,
    pub(crate) module_states: BTreeMap<String, Vec<u8>>,
    /// The latest posture of each peer that has been synchronized to this observer.
    synced_postures: BTreeMap<u64, Posture>,
}

impl Visit {
    pub(crate) fn is_active(&self) -> bool {
        matches!(self.phase, VisitPhase::Active)
    }

    /// The visitor as others see them.
    fn visitor(&self, visit_id: u64) -> Visitor {
        Visitor {
            visit_id,
            character_shell: Some(self.shell.clone()),
            transform: Some(movement::transform(&self.state)),
            posture: self.posture.into(),
            module_states: self
                .module_states
                .iter()
                .map(|(module_id, payload)| ModuleStateSnapshot {
                    module_id: module_id.clone(),
                    payload: payload.clone(),
                })
                .collect(),
        }
    }

    fn supports(&self, id: &str) -> bool {
        self.supports.contains(&RequirementId::from(id))
    }

    /// Whether scripts decide about its commands. Nothing comes of those of any other.
    fn takes_commands(&self) -> bool {
        self.role == Role::Participant && self.supports(SYS_DOUBLE_HOOKS_V1)
    }

    fn character_ref(&self) -> CharacterRef {
        CharacterRef {
            origin_galaxy_id: self.origin_galaxy_id.clone(),
            canonical_character_id: self.shell.canonical_character_id.clone(),
        }
    }

    fn directory_entry(&self, visit_id: u64) -> DirectoryEntry {
        let display_name = if self.shell.display_name.trim().is_empty() {
            self.shell.canonical_character_id.clone()
        } else {
            self.shell.display_name.clone()
        };
        DirectoryEntry {
            visit_id,
            display_name,
            origin_galaxy_id: self.origin_galaxy_id.clone(),
            canonical_character_id: self.shell.canonical_character_id.clone(),
            title: self.shell.title.clone(),
            biography: self.shell.biography.clone(),
        }
    }
}

impl Space {
    pub fn new(
        config: SpaceConfig,
        policy: SpacePolicy,
        firewall: Arc<Firewall>,
    ) -> Result<Self, HostError> {
        let max_run_speed = config.scene.collision.metadata.max_run_speed;
        if !(max_run_speed.is_finite() && max_run_speed > 0.0) {
            return Err(HostError::InvalidSpeed(config.space_id));
        }
        if !(config.spatial_chat_range.is_finite() && config.spatial_chat_range > 0.0) {
            return Err(HostError::InvalidSpatialRange(config.space_id));
        }
        if policy.prepare_timeout.is_zero() {
            return Err(HostError::InvalidPrepareTimeout(config.space_id));
        }
        config.validate_stream_manifests()?;
        if let Some(missing) = undeclared_need(&config) {
            let space_id = config.space_id;
            return Err(HostError::UndeclaredNeed { space_id, missing });
        }
        let Some(spawn) = usable_spawn(&config.scene.collision) else {
            return Err(HostError::UnusableSpawn(config.space_id));
        };
        let collision_bytes = config
            .scene
            .collision
            .to_bytes()
            .map_err(|_| HostError::InvalidCollision(config.space_id.clone()))?;
        let scene_descriptor = build_scene_descriptor(&config, &collision_bytes);
        // The solids of the scene know them by the same numbers.
        let objects = config.scene.objects.iter().zip(1..);
        let entities = objects.map(|(object, entity_id)| {
            let entity = SceneEntity {
                entity_id,
                module_id: SYS_SCENE_V1.to_owned(),
                ..object.entity.clone()
            };
            (entity_id, entity)
        });
        let entities: BTreeMap<u64, SceneEntity> = entities.collect();
        let ranges = config.scene.objects.iter().zip(1..);
        let ranges = ranges.filter_map(|(object, entity_id)| Some((entity_id, object.use_range?)));
        let use_ranges = ranges.collect();
        Ok(Self {
            config,
            policy,
            scene_descriptor,
            spawn,
            clock: None,
            visits: BTreeMap::new(),
            next_entity_id: entities.len() as u64,
            entities,
            use_ranges,
            module_handlers: BTreeMap::new(),
            notices: Notices::default(),
            muted: BTreeSet::new(),
            banned: BTreeSet::new(),
            missed_postures: BTreeSet::new(),
            gameplay: Gameplay::default(),
            firewall,
            is_rehearsing: false,
            events: None,
        })
    }

    /// Silently removes any `Preparing` visits whose preparation deadline has elapsed, freeing
    /// their reserved capacity without emitting `VisitorLeft`.
    pub fn sweep_expired_preparations(&mut self, now: Instant) -> usize {
        self.clock = Some(self.clock.map_or(now, |prev| prev.max(now)));
        self.notices.clock(now);
        let timeout = self.policy.prepare_timeout;
        let expired: Vec<u64> = self
            .visits
            .iter()
            .filter_map(|(&visit_id, visit)| match visit.phase {
                VisitPhase::Preparing { entered_at }
                    if now.saturating_duration_since(entered_at) >= timeout =>
                {
                    Some(visit_id)
                }
                _ => None,
            })
            .collect();
        if !expired.is_empty() {
            for &visit_id in &expired {
                tracing::debug!(
                    space_id = self.config.space_id,
                    visit_id,
                    "preparing visit expired before VisitReady"
                );
            }
            let deliveries = self.end_visits(&expired, LeaveReason::Left);
            debug_assert!(
                deliveries.is_empty(),
                "nobody hears of a visit that expired while preparing"
            );
        }
        expired.len()
    }

    fn sweep_at_last_clock(&mut self) {
        if let Some(now) = self.clock {
            self.sweep_expired_preparations(now);
        }
    }

    pub fn has_visit(&self, visit_id: u64) -> bool {
        self.visits.contains_key(&visit_id)
    }

    pub fn occupancy(&self) -> SpaceOccupancy {
        let present = || self.visits.values().filter(|visit| visit.is_active());
        SpaceOccupancy {
            space_id: self.config.space_id.clone(),
            scene_id: self.config.scene_id.clone(),
            visitors: present().count(),
            max_visitors: self.config.max_visitors,
            galaxies: present()
                .map(|visit| visit.origin_galaxy_id.clone())
                .collect(),
            characters: present().map(Visit::character_ref).collect(),
            requirements: self.config.requirements.clone(),
        }
    }

    /// Registers a typed handler for a required module on this space.
    pub fn register_module_handler(
        &mut self,
        handler: Box<dyn ModuleHandler>,
    ) -> Result<(), ErrorResponse> {
        let module_id = handler.module_id().to_owned();
        ensure_declared_module(
            &self.config.space_id,
            &self.config.requirements.requires,
            &module_id,
        )?;
        self.notices.declare(&module_id, handler.event_kinds())?;
        self.module_handlers.insert(module_id, handler);
        Ok(())
    }

    pub fn set_visitor_module_state(
        &mut self,
        visit_id: u64,
        module_id: impl Into<String>,
        payload: Vec<u8>,
    ) -> Result<(), ErrorResponse> {
        self.sweep_at_last_clock();
        let module_id = module_id.into();
        set_visitor_state_checked(
            &self.config.space_id,
            &self.config.requirements.requires,
            self.policy.module_budgets,
            &mut self.visits,
            visit_id,
            &module_id,
            payload,
        )
    }

    pub fn clear_visitor_module_state(
        &mut self,
        visit_id: u64,
        module_id: &str,
    ) -> Result<(), ErrorResponse> {
        self.sweep_at_last_clock();
        let visit = self
            .visits
            .get_mut(&visit_id)
            .ok_or_else(|| unknown_visit(visit_id))?;
        visit.module_states.remove(module_id);
        Ok(())
    }

    pub fn notify_origin<K: AsRef<str>, V: AsRef<str>>(
        &mut self,
        visit_id: u64,
        module_id: &str,
        name: impl AsRef<str>,
        facts: impl IntoIterator<Item = (K, V)>,
    ) -> Result<Delivery, ErrorResponse> {
        self.sweep_at_last_clock();
        notify_origin_checked(
            &self.config.space_id,
            &self.config.requirements.requires,
            self.policy.module_budgets,
            &mut self.notices,
            &self.visits,
            visit_id,
            module_id,
            name.as_ref(),
            facts,
        )
    }

    pub fn spawn_entity(
        &mut self,
        module_id: impl Into<String>,
        owner_visit_id: u64,
        template_path: impl Into<String>,
        transform: Option<Transform>,
        state_payload: Vec<u8>,
    ) -> Result<SceneEntity, ErrorResponse> {
        self.sweep_at_last_clock();
        let module_id = module_id.into();
        let owner = (owner_visit_id != 0).then_some(owner_visit_id);
        spawn_entity_checked(
            &self.config.space_id,
            &self.config.requirements.requires,
            self.policy.module_budgets,
            &self.visits,
            &mut self.entities,
            &mut self.next_entity_id,
            &module_id,
            owner,
            template_path.into(),
            transform,
            state_payload,
        )
    }

    pub fn remove_entity(&mut self, entity_id: u64) -> Option<SceneEntity> {
        self.sweep_at_last_clock();
        let removed = self.entities.remove(&entity_id);
        self.settle_solids();
        removed
    }

    /// Puts what stops visitors to where its entities are now, and drops that of those which are
    /// gone, with what was shown of them. Follows every change of `entities`.
    fn settle_solids(&mut self) {
        self.gameplay.forget_entities(&self.entities);
        self.use_ranges
            .retain(|id, _| self.entities.contains_key(id));
        let collision = &mut self.config.scene.collision;
        collision
            .things
            .retain(|id, _| self.entities.contains_key(id));
        let ids: Vec<u64> = collision.things.keys().copied().collect();
        for id in ids {
            let place = self.entities[&id].transform.unwrap_or_default();
            let placement = Placement {
                position: Vec3::new(place.x, place.y, place.z),
                yaw: place.yaw,
            };
            collision.move_thing(id, place.cell_id, placement);
        }
    }

    /// Decides whether the space can take another visitor of this Origin Galaxy with this client, and
    /// as what.
    pub fn admit(
        &self,
        galaxy: &GalaxySupport,
        client: Option<&ClientSupport>,
        character: &CharacterRef,
    ) -> Result<Admitted, ErrorResponse> {
        let requirements = &self.config.requirements;
        let kit = ClientKit::new(galaxy, client, &requirements.asset_packs);
        let lacking = self.lacks_of_scene(&character.origin_galaxy_id, &kit);
        let admission =
            admit_lacking(galaxy, client, requirements, &lacking).map_err(missing_support)?;
        if self.banned.contains(character) {
            return Err(ErrorResponse::new(
                ErrorCode::BannedFromSpace,
                format!(
                    "character `{}` from Origin Galaxy `{}` is banned from Shared Space `{}`",
                    character.canonical_character_id,
                    character.origin_galaxy_id,
                    self.config.space_id
                ),
            ));
        }
        if self.visits.len() >= self.config.max_visitors {
            return Err(ErrorResponse::new(
                ErrorCode::SpaceFull,
                format!("Shared Space `{}` is full", self.config.space_id),
            ));
        }
        let Some(start) = self.free_start() else {
            return Err(ErrorResponse::new(
                ErrorCode::SpaceFull,
                format!(
                    "Shared Space `{}` has no clear place to arrive",
                    self.config.space_id
                ),
            ));
        };
        let has_hooks = (galaxy.supports).contains(&RequirementId::from(SYS_DOUBLE_HOOKS_V1));
        Ok(Admitted {
            admission,
            kit,
            offered: BTreeSet::new(),
            has_hooks,
            start,
        })
    }

    /// The required asset packs with something that the scene is made of and that a client lacks, even with
    /// all that it can stream.
    fn lacks_of_scene(&self, galaxy: &str, kit: &ClientKit) -> BTreeSet<AssetPackId> {
        let at_best = kit.at_best(&self.config.requirements.asset_packs);
        let objects = self.config.scene.objects.iter();
        let objects = objects.map(|object| &object.entity);
        // It keeps the version that it has unless it needs another one.
        let lacks = |entity: &&SceneEntity| !self.firewall.has_template(galaxy, kit, entity);
        self.lacking(galaxy, &at_best, objects.filter(lacks))
    }

    /// The required asset packs of those entities whose templates a client lacks.
    fn lacking<'a>(
        &self,
        galaxy: &str,
        kit: &ClientKit,
        entities: impl Iterator<Item = &'a SceneEntity>,
    ) -> BTreeSet<AssetPackId> {
        let required = self.asset_packs();
        let lacking = entities.filter(|entity| {
            !entity.template_path.is_empty()
                && required.contains(&entity.asset_pack_id)
                && !self.firewall.has_template(galaxy, kit, entity)
        });
        lacking
            .map(|entity| AssetPackId::from(entity.asset_pack_id.as_str()))
            .collect()
    }

    /// Places a new visitor at the spawn point, answers the request, and announces the arrival
    /// unless `defer_ready` holds the visit in `Preparing` until `VisitReady` arrives.
    pub fn enter(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        request_seq: u64,
        shell: CharacterShell,
        admitted: Admitted,
        defer_ready: bool,
        now: Instant,
    ) -> Vec<Delivery> {
        self.clock = Some(self.clock.map_or(now, |prev| prev.max(now)));
        let mut synced_postures = BTreeMap::new();
        let already_present = self
            .visits
            .iter()
            .filter(|(_, visit)| visit.is_active())
            .map(|(peer_id, visit)| {
                synced_postures.insert(*peer_id, visit.posture);
                visit.visitor(*peer_id)
            })
            .collect();
        let phase = if defer_ready {
            VisitPhase::Preparing { entered_at: now }
        } else {
            VisitPhase::Active
        };
        let Admitted {
            admission,
            kit,
            offered,
            has_hooks,
            start,
        } = admitted;
        let supports = supported(&self.config.requirements, &admission);
        let Admission {
            role,
            modules,
            missing,
        } = admission;
        let mut disclosed = missing.clone();
        let flies = self.is_for_flight() && supports.contains(&RequirementId::from(SYS_FLIGHT_V1));
        let active_modules = strings_of(&modules);
        let visit = Visit {
            origin_galaxy_id: origin_galaxy_id.to_owned(),
            shell,
            role,
            modules,
            missing,
            supports,
            has_hooks,
            kit,
            offered,
            phase,
            state: start,
            flight: flies.then(|| Flight::starting(start.yaw)),
            posture: Posture::Standing,
            travel_time: TravelTime::new(now),
            suis: SuiSessions::default(),
            module_states: BTreeMap::new(),
            synced_postures,
        };
        let takes_commands = visit.takes_commands();
        let shows_objects = self.shows_objects_to(&visit);
        let entities = match shows_objects {
            true => self.entities.values().cloned().collect(),
            false => Vec::new(),
        };
        if shows_objects {
            // It is told of everything that it is not shown now, also of what scripts have added and
            // what it has yet to stream.
            for pack in self.lacking(origin_galaxy_id, &visit.kit, self.entities.values()) {
                if !disclosed.client.asset_packs.contains(&pack) {
                    disclosed.client.asset_packs.push(pack);
                }
            }
        }
        let (missing_from_galaxy, missing_from_client) = named(&disclosed);
        let flight_speed = match visit.is_flying() {
            true => self.config.scene.collision.metadata.max_run_speed,
            false => 0.0,
        };
        let joined = (!defer_ready).then(|| VisitorJoined {
            space_id: self.config.space_id.clone(),
            visitor: Some(visit.visitor(visit_id)),
        });
        if !defer_ready {
            for other in self.visits.values_mut() {
                other.synced_postures.insert(visit_id, Posture::Standing);
            }
        }
        self.visits.insert(visit_id, visit);

        let answer = EnterSpaceResponse {
            request_seq,
            space_id: self.config.space_id.clone(),
            rejection: None,
            visit_id,
            transform: Some(movement::transform(&start)),
            visitors: already_present,
            asset_packs: self.asset_packs(),
            scene_descriptor: Some(self.scene_descriptor.clone()),
            entities,
            optional_packs: Vec::new(),
            role: match role {
                Role::Participant => VisitRole::Participant.into(),
                Role::Spectator => VisitRole::Spectator.into(),
            },
            active_modules,
            missing_from_galaxy,
            missing_from_client,
            takes_commands,
            flight_speed,
            shows_objects,
        };
        let mut deliveries = self.deliver([(origin_galaxy_id, vec![visit_id])].into(), |_| {
            answer.clone()
        });
        deliveries.extend(self.tell_rules());
        if let Some(joined) = joined {
            deliveries.extend(self.broadcast(visit_id, joined));
            deliveries.extend(self.catch_up_on_flight(visit_id));
            deliveries.extend(self.catch_up_on_gameplay(visit_id, now));
            self.record_entered(visit_id);
        }
        deliveries
    }

    /// Where the next visitor starts: at the spawn point, or on the nearest free spot around it that
    /// they can walk to and from. Once all of those are taken, it is the spawn point again, or a
    /// clear spot if a solid has moved onto the spawn point. Returns `None` if no valid starting
    /// position exists.
    fn free_start(&self) -> Option<MoveState> {
        let is_free = |at: &MoveState| {
            self.visits.values().all(|visit| {
                let (other, here) = (visit.state.position, at.position);
                let apart = (other.x - here.x).hypot(other.z - here.z);
                visit.state.cell_id != at.cell_id || apart >= ELBOW_ROOM
            })
        };
        // Scripts line ships up, which need far more room.
        if self.is_for_flight() {
            return Some(self.spawn);
        }
        let collision = &self.config.scene.collision;
        let spawn_clear = collision
            .stand(self.spawn.cell_id, self.spawn.position)
            .ok()
            .map(|position| MoveState {
                position,
                ..self.spawn
            });
        if let Some(clear) = spawn_clear.filter(is_free) {
            return Some(clear);
        }
        let spots = spots_around(collision, &self.spawn, spawn_clear.is_some());
        if let Some(spot) = spots.iter().copied().find(is_free) {
            return Some(spot);
        }
        spawn_clear.or_else(|| spots.first().copied())
    }

    /// Completes the second phase of a deferred visit, transitioning it to `Active`, announcing
    /// `VisitorJoined` to peers, and refreshing any nearby peer postures that changed while the
    /// visitor was preparing. For a visit that is already active, only what its client has got since is
    /// new.
    ///
    /// Whoever lacks something that the scene is made of by now goes on [as a spectator or not at
    /// all](Self::go_without), whether it lacked some of that before or not.
    pub fn visit_ready(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        ready: VisitReady,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_expired_preparations(now);
        let was_active = own_visit(&mut self.visits, origin_galaxy_id, visit_id)?.is_active();
        let mut deliveries = self.acquire(visit_id, &ready.acquired_packs);
        let lacks = self.lacks_now(visit_id);
        if !lacks.is_empty() {
            deliveries.extend(self.go_without(visit_id, lacks)?);
        }
        if was_active {
            return Ok(deliveries);
        }
        let visit = own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        visit.phase = VisitPhase::Active;
        visit.travel_time = TravelTime::new(now);
        let own_posture = visit.posture;
        let joined = VisitorJoined {
            space_id: self.config.space_id.clone(),
            visitor: Some(visit.visitor(visit_id)),
        };
        for (&other_id, other) in &mut self.visits {
            if other_id != visit_id {
                other.synced_postures.insert(visit_id, own_posture);
            }
        }
        deliveries.extend(self.broadcast(visit_id, joined));
        deliveries.extend(self.catch_up_on_flight(visit_id));
        deliveries.extend(self.catch_up_on_gameplay(visit_id, now));
        self.record_entered(visit_id);

        // Emit PostureChange updates to the newly active visitor for nearby peers whose posture
        // changed while this visitor was preparing.
        let nearby_peers: BTreeMap<u64, Posture> = self
            .nearby_recipients(visit_id)
            .into_values()
            .flatten()
            .map(|peer_id| (peer_id, self.visits[&peer_id].posture))
            .collect();
        for (peer_id, peer_posture) in nearby_peers {
            let synced = self
                .visits
                .get(&visit_id)
                .and_then(|v| v.synced_postures.get(&peer_id).copied());
            if synced != Some(peer_posture) {
                deliveries.push(Delivery::new(
                    origin_galaxy_id,
                    peer_id,
                    PostureChange {
                        posture: peer_posture.into(),
                        recipient_visit_ids: vec![visit_id],
                    },
                ));
            }
            if let Some(visit) = self.visits.get_mut(&visit_id) {
                visit.synced_postures.insert(peer_id, peer_posture);
            }
            self.missed_postures.remove(&(visit_id, peer_id));
        }

        Ok(deliveries)
    }

    /// The required asset packs with something that the scene is made of and that the client of a visit
    /// lacks with what it has by now.
    fn lacks_now(&self, visit_id: u64) -> BTreeSet<AssetPackId> {
        let visit = &self.visits[&visit_id];
        let objects = self.config.scene.objects.iter();
        let objects = objects.map(|object| &object.entity);
        self.lacking(&visit.origin_galaxy_id, &visit.kit, objects)
    }

    /// Deals with a visitor whose client turns out to lack some of what the scene shows from the packs
    /// `lacks`, as [`Self::admit`] does with one who comes without. If it can, it watches from now on, and
    /// is told so. Otherwise the visit is over: it is refused if it was still preparing. One who has taken
    /// part has to leave, as scripts cannot be told that a visitor has another role.
    fn go_without(
        &mut self,
        visit_id: u64,
        lacks: BTreeSet<AssetPackId>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let spectators = self.config.requirements.spectators.as_ref();
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return Err(unknown_visit(visit_id));
        };
        let known = visit.missing.client.asset_packs.len();
        for pack in lacks {
            if !visit.missing.client.asset_packs.contains(&pack) {
                visit.missing.client.asset_packs.push(pack);
            }
        }
        if visit.role == Role::Spectator && visit.missing.client.asset_packs.len() == known {
            // It has been told on entry.
            return Ok(Vec::new());
        }
        let origin = visit.origin_galaxy_id.clone();
        let was_active = visit.is_active();
        if visit.role == Role::Participant {
            let watching = spectators.filter(|takes| {
                // Its client has been told whether it flies, and has to hear that it only watches.
                let has = |id: &str| takes.contains(&RequirementId::from(id));
                let is_told = has(SYS_SCENE_V1) && (!visit.is_flying() || has(SYS_FLIGHT_V1));
                !was_active && is_told && takes.is_subset(&visit.supports)
            });
            let Some(watching) = watching else {
                let refusal = missing_support(visit.missing.clone());
                if !was_active {
                    self.end_visits(&[visit_id], LeaveReason::Left);
                    return Err(refusal);
                }
                let kicked = VisitorKicked {
                    reason: refusal.message,
                    banned_from_space: false,
                };
                let mut deliveries = vec![Delivery::new(&origin, visit_id, kicked)];
                deliveries.extend(self.end_visits(&[visit_id], LeaveReason::Kicked));
                return Ok(deliveries);
            };
            visit.role = Role::Spectator;
            visit.modules.clear();
            visit.supports = watching.clone();
        }
        let text = standing(visit).trim_start().to_owned();
        let mut deliveries = self.tell_rules();
        let only = [(origin.as_str(), vec![visit_id])].into();
        deliveries.extend(self.deliver(only, |recipient_visit_ids| {
            SceneFrame::Notice(SceneNotice {
                recipient_visit_ids,
                text: text.clone(),
            })
        }));
        Ok(deliveries)
    }

    /// Takes in the asset packs that a visitor's client has got, of those that it was offered or that the
    /// space requires. Each takes the place of the version that it had. Shows it the objects whose templates
    /// it lacked until now, and no longer those whose templates went with the old version.
    fn acquire(&mut self, visit_id: u64, acquired: &[AssetPackClaim]) -> Vec<Delivery> {
        let required = self.asset_packs();
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return Vec::new();
        };
        let before = visit.kit.clone();
        // A pack can come with several fingerprints of its files, and all are of the same version.
        let mut got: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for AssetPackClaim {
            pack_id,
            catalog_hash,
        } in acquired
        {
            let is_known = visit.offered.contains(pack_id) || required.contains(pack_id);
            if !is_known || catalog_hash.is_empty() {
                tracing::warn!(
                    visit_id,
                    pack_id,
                    "ignored an asset pack that nobody offered"
                );
                continue;
            }
            got.entry(pack_id).or_default().push(catalog_hash);
        }
        for (pack_id, hashes) in got {
            visit.kit.acquire(pack_id, hashes);
        }
        let visit = &self.visits[&visit_id];
        if visit.kit == before || !self.shows_objects_to(visit) {
            return Vec::new();
        }
        let galaxy = visit.origin_galaxy_id.as_str();
        let has = |kit, entity| self.firewall.has_template(galaxy, kit, entity);
        let entities = self.entities.values();
        let changed = entities.filter(|entity| has(&visit.kit, entity) != has(&before, entity));
        let shown = changed.flat_map(|entity| {
            self.deliver([(galaxy, vec![visit_id])].into(), |recipient_visit_ids| {
                SceneFrame::Shown(SceneEntityShown {
                    recipient_visit_ids,
                    entity: Some(entity.clone()),
                })
            })
        });
        shown.collect()
    }

    /// The Origin Galaxies with a visitor here, whether in the scene or still loading.
    pub fn visiting_galaxies(&self) -> BTreeSet<String> {
        let galaxies = self.visits.values().map(|visit| &visit.origin_galaxy_id);
        galaxies.cloned().collect()
    }

    pub fn asset_packs(&self) -> Vec<String> {
        let packs = &self.config.requirements.asset_packs;
        packs.iter().map(|pack| pack.id.to_string()).collect()
    }

    /// Moves a visitor, acknowledges the accepted sequence to the sender, and shows it to the
    /// others, or corrects the sender. Whoever comes into range of each other by it learns the
    /// postures it missed.
    ///
    /// `asked` is where the sender wanted to go if `intent` leads elsewhere. The sender is then
    /// corrected unless they end up there all the same.
    pub fn move_visitor(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        intent: MoveIntent,
        asked: Option<Transform>,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_expired_preparations(now);
        let collision = &self.config.scene.collision;
        let top_speed = movement::top_speed(&collision.metadata);
        let visit = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        if visit.is_flying() {
            let message = "the visitor flies, so a FlightIntent moves it";
            return Err(ErrorResponse::new(ErrorCode::UnexpectedPayload, message));
        }
        let target = intent.target.ok_or_else(|| {
            ErrorResponse::new(ErrorCode::UnexpectedPayload, "a MoveIntent needs a target")
        })?;
        let ack_seq = intent.client_seq;

        let verdict = collision.validate_move(
            &visit.state,
            &movement::collision_intent(&target),
            visit.travel_time.accrue(now),
        );
        match verdict {
            MoveVerdict::Accepted {
                cell_id,
                position,
                yaw,
            } => {
                let state = MoveState {
                    cell_id,
                    position,
                    yaw,
                };
                let metres = collision.distance(&visit.state, &state);
                visit.travel_time.spend(metres, top_speed);
                visit.state = state;
                let transform = movement::transform(&visit.state);
                let answer: Payload = match asked {
                    Some(asked) if asked != transform => MoveCorrection {
                        client_seq: intent.client_seq,
                        transform: Some(transform),
                        reason: MoveRejection::Blocked.into(),
                        ack_seq,
                    }
                    .into(),
                    _ => MoveAck {
                        seq: ack_seq,
                        transform: Some(transform),
                    }
                    .into(),
                };
                let moved = VisitorTransform {
                    transform: Some(transform),
                    speed: movement::displayed_speed(intent.speed, top_speed),
                    ack_seq,
                };
                let mut deliveries = vec![Delivery::new(origin_galaxy_id, visit_id, answer)];
                deliveries.extend(self.broadcast(visit_id, moved));
                deliveries.extend(self.catch_up_on_postures(visit_id));
                self.record(|| {
                    let data = place_data(&transform, moved.speed);
                    SpaceEvent::of_visitor(SpaceEvent::VISITOR_MOVED, visit_id, data)
                });
                Ok(deliveries)
            }
            MoveVerdict::Rejected { reason, .. } => {
                tracing::debug!(origin_galaxy_id, visit_id, ?reason, "move rejected");
                let correction = MoveCorrection {
                    client_seq: intent.client_seq,
                    transform: Some(movement::transform(&visit.state)),
                    reason: movement::rejection(reason).into(),
                    ack_seq,
                };
                Ok(vec![Delivery::new(origin_galaxy_id, visit_id, correction)])
            }
        }
    }

    /// Delivers spatial chat to nearby visitors, or opens a built-in SUI for slash triggers.
    pub fn spatial_chat(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        chat: SpatialChat,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let sender_ref = {
            let visit = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
            visit.character_ref()
        };

        if let Some(command) = parse_sui_command(&chat.text) {
            return match command {
                SuiCommand::Directory => self.open_directory_sui(origin_galaxy_id, visit_id),
                SuiCommand::SpaceInfo => self.open_space_info_sui(origin_galaxy_id, visit_id),
                SuiCommand::Search => self.open_search_sui(origin_galaxy_id, visit_id),
            };
        }

        if self.muted.contains(&sender_ref) {
            tracing::debug!(
                space_id = self.config.space_id,
                origin_galaxy_id,
                visit_id,
                "suppressed spatial chat from muted visitor"
            );
            return Ok(Vec::new());
        }

        if chat.text.is_empty() {
            return Ok(Vec::new());
        }

        let deliveries = self.send_nearby(visit_id, |recipient_visit_ids| SpatialChat {
            text: chat.text.clone(),
            sender_origin_galaxy_id: origin_galaxy_id.to_owned(),
            recipient_visit_ids,
        });
        self.record(|| {
            let data = serde_json::json!({ "text": chat.text });
            SpaceEvent::of_visitor(SpaceEvent::VISITOR_SAID, visit_id, data)
        });
        Ok(deliveries)
    }

    /// Delivers an emote action to nearby visitors unless the sender is muted.
    pub fn emote_action(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        emote: EmoteAction,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let sender_ref = {
            let visit = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
            visit.character_ref()
        };

        if emote.emote.trim().is_empty() {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                "an EmoteAction must name an emote",
            ));
        }

        if self.muted.contains(&sender_ref) {
            tracing::debug!(
                space_id = self.config.space_id,
                origin_galaxy_id,
                visit_id,
                "suppressed emote from muted visitor"
            );
            return Ok(Vec::new());
        }

        // Prevent cross-space visit ID references if the target is not an active visitor here.
        let target_visit_id = if emote.target_visit_id != 0
            && self
                .visits
                .get(&emote.target_visit_id)
                .is_some_and(Visit::is_active)
        {
            emote.target_visit_id
        } else {
            0
        };

        let deliveries = self.send_nearby(visit_id, |recipient_visit_ids| EmoteAction {
            emote: emote.emote.clone(),
            target_visit_id,
            recipient_visit_ids,
        });
        self.record(|| {
            let mut data = serde_json::json!({ "emote": emote.emote });
            if target_visit_id != 0 {
                data["target"] = target_visit_id.to_string().into();
            }
            SpaceEvent::of_visitor(SpaceEvent::VISITOR_EMOTED, visit_id, data)
        });
        Ok(deliveries)
    }

    /// Updates a visitor's authoritative posture and shows it to nearby visitors.
    pub fn posture_change(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        change: PostureChange,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let posture = match Posture::try_from(change.posture) {
            Ok(Posture::Unspecified) | Err(_) => {
                return Err(ErrorResponse::new(
                    ErrorCode::UnexpectedPayload,
                    "a PostureChange must specify a valid posture",
                ))
            }
            Ok(posture) => posture,
        };
        let visit = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        visit.posture = posture;
        let nearby: BTreeSet<u64> = self
            .nearby_recipients(visit_id)
            .into_values()
            .flatten()
            .collect();
        for &observer in &nearby {
            if let Some(visit) = self.visits.get_mut(&observer) {
                visit.synced_postures.insert(visit_id, posture);
            }
            self.missed_postures.remove(&(observer, visit_id));
        }
        let missed: Vec<(u64, u64)> = self
            .visits
            .keys()
            .copied()
            .filter(|observer| *observer != visit_id && !nearby.contains(observer))
            .map(|observer| (observer, visit_id))
            .collect();
        self.missed_postures.extend(missed);
        self.record(|| {
            let data = serde_json::json!({ "posture": posture_name(posture) });
            SpaceEvent::of_visitor(SpaceEvent::VISITOR_POSTURE, visit_id, data)
        });
        Ok(
            self.send_nearby(visit_id, |recipient_visit_ids| PostureChange {
                posture: posture.into(),
                recipient_visit_ids,
            }),
        )
    }

    /// Tells a visitor that moved, and the visitors now in range of it, the postures they missed of
    /// each other.
    fn catch_up_on_postures(&mut self, moved_id: u64) -> Vec<Delivery> {
        let Some((moved_origin, moved_posture)) = self
            .visits
            .get(&moved_id)
            .map(|v| (v.origin_galaxy_id.clone(), v.posture))
        else {
            return Vec::new();
        };
        if self.missed_postures.is_empty() {
            return Vec::new();
        }
        let mut deliveries = Vec::new();
        let mut told = Vec::new();
        let nearby_by_galaxy: Vec<(String, Vec<u64>)> = self
            .nearby_recipients(moved_id)
            .into_iter()
            .map(|(galaxy, ids)| (galaxy.to_owned(), ids))
            .collect();
        for (galaxy, nearby) in nearby_by_galaxy {
            let mut recipient_visit_ids = Vec::new();
            for &observer in &nearby {
                if self.missed_postures.contains(&(observer, moved_id)) {
                    told.push((observer, moved_id));
                    if self.visits[&observer]
                        .synced_postures
                        .get(&moved_id)
                        .copied()
                        != Some(moved_posture)
                    {
                        recipient_visit_ids.push(observer);
                    }
                }
            }
            if !recipient_visit_ids.is_empty() {
                let change = PostureChange {
                    posture: moved_posture.into(),
                    recipient_visit_ids,
                };
                deliveries.push(Delivery::new(&galaxy, moved_id, change));
            }
            for subject in nearby {
                if self.missed_postures.contains(&(moved_id, subject)) {
                    told.push((moved_id, subject));
                    let subject_posture = self.visits[&subject].posture;
                    if self.visits[&moved_id]
                        .synced_postures
                        .get(&subject)
                        .copied()
                        != Some(subject_posture)
                    {
                        let change = PostureChange {
                            posture: subject_posture.into(),
                            recipient_visit_ids: vec![moved_id],
                        };
                        deliveries.push(Delivery::new(&moved_origin, subject, change));
                    }
                }
            }
        }
        for (observer, subject) in told {
            self.missed_postures.remove(&(observer, subject));
            if let Some(subject_posture) = self.visits.get(&subject).map(|v| v.posture) {
                if let Some(obs) = self.visits.get_mut(&observer) {
                    obs.synced_postures.insert(subject, subject_posture);
                }
            }
        }
        deliveries
    }

    /// Opens a generic SUI dialog for a visitor and returns its `sui_id` and `SuiOpen` delivery.
    pub fn open_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        prompt: SuiPrompt,
    ) -> Result<(u32, Vec<Delivery>), ErrorResponse> {
        self.sweep_at_last_clock();
        let visit = own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        let open = visit.suis.open_custom(prompt)?;
        Ok((
            open.sui_id,
            vec![Delivery::new(origin_galaxy_id, visit_id, open)],
        ))
    }

    /// Opens a built-in SUI dialog for a visitor, withdrawing the one it replaces.
    fn open_built_in_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        prompt: SuiPrompt,
        state: ActiveSui,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let visit = own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        let (replaced, open) = visit.suis.open_built_in(prompt, state)?;
        let mut deliveries = Vec::new();
        if let Some(close) = replaced {
            deliveries.push(Delivery::new(origin_galaxy_id, visit_id, close));
        }
        deliveries.push(Delivery::new(origin_galaxy_id, visit_id, open));
        Ok(deliveries)
    }

    /// Closes an active SUI window for a visitor.
    pub fn close_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        sui_id: u32,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let visit = own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        let close = visit.suis.close(visit_id, sui_id)?;
        Ok(vec![Delivery::new(origin_galaxy_id, visit_id, close)])
    }

    /// Opens the built-in Space Directory list box listing present visitors and their Origin Galaxies.
    pub fn open_directory_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let entries: Vec<DirectoryEntry> = self
            .visits
            .iter()
            .filter(|(_, visit)| visit.is_active())
            .map(|(id, visit)| visit.directory_entry(*id))
            .collect();
        self.open_directory_list(origin_galaxy_id, visit_id, entries, None)
    }

    /// Opens the built-in Space Info / Welcome message box.
    pub fn open_space_info_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let requires: Vec<String> = self
            .config
            .requirements
            .requires
            .iter()
            .map(ToString::to_string)
            .collect();
        let asset_packs = self.asset_packs();
        let standing = self
            .visits
            .get(&visit_id)
            .map_or_else(String::new, standing);
        let active_visitors = self
            .visits
            .values()
            .filter(|visit| visit.is_active())
            .count();
        let prompt = SuiPrompt::MessageBox {
            title: format!("Welcome to {}", self.config.space_id),
            prompt: format!(
                "Scene: {}\nVisitors: {}/{}\nRequires: {}\nAsset packs: {}",
                self.config.scene_id,
                active_visitors,
                self.config.max_visitors,
                if requires.is_empty() {
                    "none".to_owned()
                } else {
                    requires.join(", ")
                },
                if asset_packs.is_empty() {
                    "none".to_owned()
                } else {
                    asset_packs.join(", ")
                },
            ) + &standing,
            ok_label: "OK".to_owned(),
            cancel_label: String::new(),
        };
        self.open_built_in_sui(origin_galaxy_id, visit_id, prompt, ActiveSui::SpaceInfo)
    }

    /// Opens the built-in Visitor Search input box.
    pub fn open_search_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let prompt = SuiPrompt::InputBox {
            title: format!("Search Visitors: {}", self.config.space_id),
            prompt: "Enter a visitor name or Origin Galaxy to filter:".to_owned(),
            max_input_length: SEARCH_MAX_INPUT_LENGTH,
            ok_label: "Search".to_owned(),
            cancel_label: "Cancel".to_owned(),
        };
        self.open_built_in_sui(
            origin_galaxy_id,
            visit_id,
            prompt,
            ActiveSui::DirectorySearch {
                max_input_length: SEARCH_MAX_INPUT_LENGTH,
            },
        )
    }

    /// Processes a visitor's response to an active SUI window.
    pub fn sui_response(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        response: SuiResponse,
    ) -> Result<SuiOutcome, ErrorResponse> {
        self.sweep_at_last_clock();
        let (active, button) = {
            let visit = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
            visit.suis.take_response(visit_id, &response)?
        };
        let mut deliveries = vec![Delivery::new(
            origin_galaxy_id,
            visit_id,
            SuiClose {
                sui_id: response.sui_id,
            },
        )];

        if let ActiveSui::Custom { runner_window, .. } = active {
            return Ok(SuiOutcome {
                deliveries,
                custom_event: Some(CustomSuiEvent {
                    visit_id,
                    sui_id: response.sui_id,
                    button,
                    selected_row: response.selected_index,
                    input_text: response.input_text,
                    runner_window,
                }),
            });
        }
        if button == SuiButton::Ok {
            deliveries.extend(self.follow_built_in_sui(
                origin_galaxy_id,
                visit_id,
                active,
                &response,
            )?);
        }
        Ok(SuiOutcome {
            deliveries,
            custom_event: None,
        })
    }

    /// Opens whatever dialog comes after a built-in one the visitor confirmed.
    fn follow_built_in_sui(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        confirmed: ActiveSui,
        response: &SuiResponse,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        match confirmed {
            ActiveSui::Custom { .. } | ActiveSui::SpaceInfo | ActiveSui::VisitorInfo => {
                Ok(Vec::new())
            }
            ActiveSui::DirectoryList { entries } => {
                let selected = response
                    .selected_index
                    .and_then(|index| entries.get(index as usize));
                let Some(entry) = selected else {
                    return Ok(Vec::new());
                };
                let detail = self.build_visitor_info_prompt(entry);
                self.open_built_in_sui(origin_galaxy_id, visit_id, detail, ActiveSui::VisitorInfo)
            }
            ActiveSui::DirectorySearch { .. } => {
                let query = response.input_text.trim();
                let matches: Vec<DirectoryEntry> = self
                    .visits
                    .iter()
                    .filter(|(_, visit)| visit.is_active())
                    .map(|(id, visit)| visit.directory_entry(*id))
                    .filter(|entry| entry.matches_query(query))
                    .collect();
                if matches.is_empty() {
                    let prompt = SuiPrompt::MessageBox {
                        title: format!("Search Results: {}", self.config.space_id),
                        prompt: format!("No visitors matched `{query}`."),
                        ok_label: "OK".to_owned(),
                        cancel_label: String::new(),
                    };
                    self.open_built_in_sui(
                        origin_galaxy_id,
                        visit_id,
                        prompt,
                        ActiveSui::VisitorInfo,
                    )
                } else {
                    self.open_directory_list(origin_galaxy_id, visit_id, matches, Some(query))
                }
            }
        }
    }

    fn open_directory_list(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        entries: Vec<DirectoryEntry>,
        query: Option<&str>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let items: Vec<String> = entries.iter().map(DirectoryEntry::label).collect();
        let prompt_text = match query {
            Some(q) if !q.is_empty() => format!(
                "{} visitor(s) matching `{q}`. Select a visitor for details.",
                entries.len()
            ),
            _ => format!(
                "{} visitor(s) present. Select a visitor for details.",
                entries.len()
            ),
        };
        let prompt = SuiPrompt::ListBox {
            title: format!("Space Directory: {}", self.config.space_id),
            prompt: prompt_text,
            items,
            ok_label: "Inspect".to_owned(),
            cancel_label: "Close".to_owned(),
        };
        self.open_built_in_sui(
            origin_galaxy_id,
            visit_id,
            prompt,
            ActiveSui::DirectoryList { entries },
        )
    }

    fn build_visitor_info_prompt(&self, entry: &DirectoryEntry) -> SuiPrompt {
        let mut lines = vec![
            format!("Name: {}", entry.display_name),
            format!("Origin Galaxy: {}", entry.origin_galaxy_id),
            format!("Character: {}", entry.canonical_character_id),
        ];
        if !entry.title.trim().is_empty() {
            lines.push(format!("Title: {}", entry.title));
        }
        if !entry.biography.trim().is_empty() {
            lines.push(format!("Bio: {}", entry.biography));
        }
        if let Some(live) = self.visits.get(&entry.visit_id) {
            lines.push(format!("Cell: {}", live.state.cell_id));
            lines.push(format!("Posture: {:?}", live.posture));
        } else {
            lines.push("Status: departed".to_owned());
        }
        SuiPrompt::MessageBox {
            title: format!("Visitor Info: {}", entry.display_name),
            prompt: lines.join("\n"),
            ok_label: "Close".to_owned(),
            cancel_label: String::new(),
        }
    }

    /// Executes a space-scoped moderation command on behalf of a configured moderator.
    pub fn moderate(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        command: ModerationCommand,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        let actor_ref = {
            let actor = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
            actor.character_ref()
        };
        if !self.config.moderators.contains(&actor_ref) {
            return Err(ErrorResponse::new(
                ErrorCode::NotAuthorized,
                format!(
                    "character `{}` from `{}` is not a moderator of Shared Space `{}`",
                    actor_ref.canonical_character_id,
                    actor_ref.origin_galaxy_id,
                    self.config.space_id
                ),
            ));
        }

        let action = match ModerationAction::try_from(command.action) {
            Ok(ModerationAction::Unspecified) | Err(_) => {
                return Err(ErrorResponse::new(
                    ErrorCode::UnexpectedPayload,
                    "a ModerationCommand must specify a valid action",
                ))
            }
            Ok(action) => action,
        };

        let Some(target_visit) = self.visits.get(&command.target_visit_id) else {
            return Err(ErrorResponse::new(
                ErrorCode::UnknownVisit,
                format!(
                    "target visit {} is not present in Shared Space `{}`",
                    command.target_visit_id, self.config.space_id
                ),
            ));
        };
        let target_ref = target_visit.character_ref();

        match action {
            ModerationAction::Mute => {
                self.muted.insert(target_ref.clone());
                tracing::info!(
                    space_id = self.config.space_id,
                    moderator = %actor_ref.canonical_character_id,
                    target = %target_ref.canonical_character_id,
                    target_origin = %target_ref.origin_galaxy_id,
                    "visitor muted in Shared Space"
                );
                Ok(Vec::new())
            }
            ModerationAction::Unmute => {
                self.muted.remove(&target_ref);
                tracing::info!(
                    space_id = self.config.space_id,
                    moderator = %actor_ref.canonical_character_id,
                    target = %target_ref.canonical_character_id,
                    target_origin = %target_ref.origin_galaxy_id,
                    "visitor unmuted in Shared Space"
                );
                Ok(Vec::new())
            }
            ModerationAction::Kick => Ok(self.kick_character(&target_ref, command.reason, false)),
            ModerationAction::BanFromSpace => {
                self.banned.insert(target_ref.clone());
                Ok(self.kick_character(&target_ref, command.reason, true))
            }
            ModerationAction::Unspecified => unreachable!("filtered above"),
        }
    }

    fn kick_character(
        &mut self,
        target: &CharacterRef,
        reason: String,
        banned_from_space: bool,
    ) -> Vec<Delivery> {
        let kicked_visits: Vec<(u64, String)> = self
            .visits
            .iter()
            .filter(|(_, visit)| visit.character_ref() == *target)
            .map(|(visit_id, visit)| (*visit_id, visit.origin_galaxy_id.clone()))
            .collect();
        let kicked_ids: Vec<u64> = kicked_visits.iter().map(|(id, _)| *id).collect();
        let kicked_payload = VisitorKicked {
            reason,
            banned_from_space,
        };
        let mut deliveries: Vec<Delivery> = kicked_visits
            .into_iter()
            .map(|(visit_id, origin)| Delivery::new(&origin, visit_id, kicked_payload.clone()))
            .collect();
        deliveries.extend(self.end_visits(&kicked_ids, LeaveReason::Kicked));
        deliveries
    }

    /// Routes a `ModuleFrame` for a required module through its registered
    /// [`ModuleHandler`], or falls back to default passthrough peer broadcast.
    pub fn module_frame(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        active_own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        if let Some(handled) = self.core_frame(visit_id, &frame) {
            return handled;
        }
        ensure_declared_module(
            &self.config.space_id,
            &self.config.requirements.requires,
            &frame.module_id,
        )?;
        if !self.visits[&visit_id].supports(&frame.module_id) {
            return Err(self.not_supported(visit_id, &frame.module_id));
        }
        let handler_module_id = frame.module_id.clone();
        if let Some(handler) = self.module_handlers.get_mut(&handler_module_id) {
            let mut ctx = ModuleContext::new(
                &self.config.space_id,
                &handler_module_id,
                &self.config.requirements.requires,
                self.policy.module_budgets,
                &mut self.visits,
                &mut self.entities,
                &mut self.next_entity_id,
                &mut self.notices,
            );
            let outcome = handler.on_frame(&mut ctx, visit_id, frame);
            let notifications = ctx.into_notifications();
            self.settle_solids();
            let outcome = outcome?;
            for emitted in outcome
                .reply_frames
                .iter()
                .chain(outcome.broadcast_frames.iter())
            {
                if emitted.module_id != handler_module_id {
                    return Err(ErrorResponse::new(
                        ErrorCode::ModuleNotDeclared,
                        format!(
                            "module handler `{handler_module_id}` cannot emit frame for module `{}`",
                            emitted.module_id
                        ),
                    ));
                }
            }
            let mut deliveries = Vec::new();
            for reply in outcome.reply_frames {
                deliveries.push(Delivery::new(origin_galaxy_id, visit_id, reply));
            }
            for broadcast in outcome.broadcast_frames {
                deliveries.extend(self.broadcast_frame(visit_id, broadcast));
            }
            deliveries.extend(notifications);
            return Ok(deliveries);
        }
        Ok(self.broadcast_frame(visit_id, frame))
    }

    pub fn leave(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.sweep_at_last_clock();
        own_visit(&mut self.visits, origin_galaxy_id, visit_id)?;
        Ok(self.end_visits(&[visit_id], LeaveReason::Left))
    }

    /// Ends every visit, for good. Each Origin Adapter hears of its own visitors as of any that a
    /// moderator removes.
    pub fn close(self, reason: &str) -> Vec<Delivery> {
        let kicked = VisitorKicked {
            reason: reason.to_owned(),
            banned_from_space: false,
        };
        let visits = self.visits.into_iter();
        visits
            .map(|(visit_id, visit)| {
                Delivery::new(&visit.origin_galaxy_id, visit_id, kicked.clone())
            })
            .collect()
    }

    /// Everyone who is here or on the way in.
    pub fn visit_ids(&self) -> Vec<u64> {
        self.visits.keys().copied().collect()
    }

    /// Ends every visit of an Origin Adapter whose connection is gone.
    pub fn adapter_disconnected(&mut self, origin_galaxy_id: &str) -> Vec<Delivery> {
        self.sweep_at_last_clock();
        let visit_ids: Vec<u64> = self
            .visits
            .iter()
            .filter(|(_, visit)| visit.origin_galaxy_id == origin_galaxy_id)
            .map(|(visit_id, _)| *visit_id)
            .collect();
        self.end_visits(&visit_ids, LeaveReason::AdapterDisconnected)
    }

    /// Ends visits together, frees any visitor-owned entities, notifies module handlers, and tells
    /// everyone who remains about any visit that had reached `Active`.
    fn end_visits(&mut self, visit_ids: &[u64], reason: LeaveReason) -> Vec<Delivery> {
        let mut active_ended = Vec::new();
        let mut notifications = Vec::new();
        for visit_id in visit_ids {
            if let Some(visit) = self.visits.remove(visit_id) {
                if visit.is_active() {
                    active_ended.push(*visit_id);
                }
            }
            tracing::info!(
                space_id = self.config.space_id,
                visit_id,
                ?reason,
                "visit ended"
            );
        }
        self.gameplay.forget_visits(visit_ids);
        self.entities.retain(|_, entity| {
            entity.owner_visit_id == 0 || !visit_ids.contains(&entity.owner_visit_id)
        });
        if !self.module_handlers.is_empty() && !visit_ids.is_empty() {
            for (module_id, handler) in &mut self.module_handlers {
                let mut ctx = ModuleContext::new(
                    &self.config.space_id,
                    module_id,
                    &self.config.requirements.requires,
                    self.policy.module_budgets,
                    &mut self.visits,
                    &mut self.entities,
                    &mut self.next_entity_id,
                    &mut self.notices,
                );
                for &visit_id in visit_ids {
                    // Nobody knew of a visit that never became active, so nobody hears of its end.
                    ctx.begin_call(!active_ended.contains(&visit_id));
                    handler.on_visit_ended(&mut ctx, visit_id);
                }
                notifications.extend(ctx.into_notifications());
            }
        }
        self.settle_solids();
        self.missed_postures.retain(|(observer, subject)| {
            !visit_ids.contains(observer) && !visit_ids.contains(subject)
        });
        for remaining in self.visits.values_mut() {
            for visit_id in visit_ids {
                remaining.synced_postures.remove(visit_id);
            }
        }
        for &visit_id in &active_ended {
            let reason = match reason {
                LeaveReason::Kicked => "kicked",
                LeaveReason::AdapterDisconnected => "disconnected",
                _ => "left",
            };
            let data = serde_json::json!({ "reason": reason });
            self.record(|| SpaceEvent::of_visitor(SpaceEvent::VISITOR_LEFT, visit_id, data));
        }
        let left = VisitorLeft {
            space_id: self.config.space_id.clone(),
            reason: reason.into(),
        };
        active_ended
            .iter()
            .flat_map(|visit_id| self.broadcast(*visit_id, left.clone()))
            .chain(notifications)
            .collect()
    }

    /// Tells visitors within spatial chat range something about the sender. Each Origin Adapter gets
    /// it once, made from the ids of its visits that are in range.
    fn send_nearby<P: Into<Payload>>(
        &self,
        sender_visit_id: u64,
        payload_for: impl Fn(Vec<u64>) -> P,
    ) -> Vec<Delivery> {
        self.nearby_recipients(sender_visit_id)
            .into_iter()
            .map(|(galaxy, recipients)| {
                Delivery::new(galaxy, sender_visit_id, payload_for(recipients))
            })
            .collect()
    }

    /// Groups other visitors within spatial chat range by their receiving Origin Galaxy.
    fn nearby_recipients(&self, sender_visit_id: u64) -> BTreeMap<&str, Vec<u64>> {
        let Some(sender) = self.visits.get(&sender_visit_id) else {
            return BTreeMap::new();
        };
        let map = |visit: &Visit| {
            let MoveState {
                cell_id, position, ..
            } = visit.state;
            let on_map = self.config.scene.collision.on_map(cell_id, position);
            on_map.unwrap_or(position)
        };
        let origin_pos = map(sender);
        let range = self.config.spatial_chat_range;
        let mut by_galaxy: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
        for (&other_id, other) in &self.visits {
            if other_id == sender_visit_id || !other.is_active() {
                continue;
            }
            if origin_pos.distance_3d(map(other)) <= range {
                by_galaxy
                    .entry(other.origin_galaxy_id.as_str())
                    .or_default()
                    .push(other_id);
            }
        }
        by_galaxy
    }

    /// Tells everyone else in the space something about a visitor. An Origin Adapter gets it once,
    /// and only if one of its other visitors is here to notice.
    fn broadcast(&self, about: u64, payload: impl Into<Payload>) -> Vec<Delivery> {
        self.broadcast_to(about, payload.into(), |_| true)
    }

    /// Passes a module's frame on to those who have the module.
    fn broadcast_frame(&self, about: u64, frame: ModuleFrame) -> Vec<Delivery> {
        let module_id = frame.module_id.clone();
        self.broadcast_to(about, frame.into(), |visit| visit.supports(&module_id))
    }

    fn broadcast_to(
        &self,
        about: u64,
        payload: Payload,
        wanted: impl Fn(&Visit) -> bool,
    ) -> Vec<Delivery> {
        let audience: BTreeSet<&str> = self
            .visits
            .iter()
            .filter(|(visit_id, visit)| **visit_id != about && wanted(visit))
            .map(|(_, visit)| visit.origin_galaxy_id.as_str())
            .collect();
        audience
            .into_iter()
            .map(|origin_galaxy_id| Delivery::new(origin_galaxy_id, about, payload.clone()))
            .collect()
    }
}

/// Finds a visit on behalf of the Origin Galaxy that started it.
fn own_visit<'a>(
    visits: &'a mut BTreeMap<u64, Visit>,
    origin_galaxy_id: &str,
    visit_id: u64,
) -> Result<&'a mut Visit, ErrorResponse> {
    visits
        .get_mut(&visit_id)
        .filter(|visit| visit.origin_galaxy_id == origin_galaxy_id)
        .ok_or_else(|| unknown_visit(visit_id))
}

/// Finds an active (post-`VisitReady`) visit on behalf of the Origin Galaxy that started it.
fn active_own_visit<'a>(
    visits: &'a mut BTreeMap<u64, Visit>,
    origin_galaxy_id: &str,
    visit_id: u64,
) -> Result<&'a mut Visit, ErrorResponse> {
    let visit = own_visit(visits, origin_galaxy_id, visit_id)?;
    if !visit.is_active() {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!("visit {visit_id} is still preparing; send VisitReady before acting"),
        ));
    }
    Ok(visit)
}

/// What the scene needs of visitors although the space does not say so.
fn undeclared_need(config: &SpaceConfig) -> Option<String> {
    let Scene {
        collision,
        world,
        buildings,
        objects,
    } = &config.scene;
    let is_for_flight = matches!(collision.outside, Outside::Space(_));
    let needs = [
        (world.is_some(), SYS_WORLD_V1),
        (!objects.is_empty(), SYS_SCENE_V1),
        (is_for_flight, SYS_FLIGHT_V1),
    ];
    let declared = &config.requirements;
    let mut needs = needs.into_iter().filter(|(needed, _)| *needed);
    if let Some((_, id)) =
        needs.find(|(_, id)| !declared.requires.contains(&RequirementId::from(*id)))
    {
        return Some(id.to_owned());
    }
    let packs = world.iter().map(|world| &world.asset_pack_id);
    let packs = packs.chain(buildings.iter().map(|building| &building.asset_pack_id));
    let mut packs = packs.chain(objects.iter().map(|object| &object.entity.asset_pack_id));
    let known = |id: &&String| {
        declared
            .asset_packs
            .iter()
            .any(|pack| pack.id.as_str() == *id)
    };
    packs.find(|id| !known(id)).cloned()
}

fn build_scene_descriptor(config: &SpaceConfig, collision_bytes: &[u8]) -> SceneDescriptor {
    let scene = &config.scene;
    let cells = scene.collision.buildings.iter().flat_map(|building| {
        // A single interior may have its porch as cell 0. Otherwise that is the world.
        let porch = building.mesh.cell(0).filter(|_| scene.world.is_none());
        let porch = porch.map(|cell| (0, cell.name.clone()));
        let cells = building.cell_names.iter();
        let cells = cells.map(|(cell, name)| (building.first_cell + cell, name.clone()));
        porch.into_iter().chain(cells)
    });
    let cells = cells.map(|(cell_id, name)| SceneCellDescriptor { cell_id, name });
    let stream_manifests = config
        .requirements
        .asset_packs
        .iter()
        .filter_map(|pack| {
            pack.stream_manifest
                .as_ref()
                .map(|manifest| StreamManifestDescriptor {
                    pack_id: pack.id.to_string(),
                    manifest_url: manifest.url().to_owned(),
                    signature: manifest.signature().to_owned(),
                    origin_galaxy_id: manifest.origin_galaxy_id().unwrap_or_default().to_owned(),
                    catalog_hash: pack.catalog_hash.clone().unwrap_or_default(),
                })
        })
        .collect();
    SceneDescriptor {
        scene_id: config.scene_id.clone(),
        collision_sha256: sha256_hex(collision_bytes),
        cells: cells.collect(),
        stream_manifests,
        world: scene.world.clone(),
        buildings: scene.buildings.clone(),
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub(crate) fn unknown_visit(visit_id: u64) -> ErrorResponse {
    ErrorResponse::new(
        ErrorCode::UnknownVisit,
        format!("visit {visit_id} is not a current visit of this Origin Galaxy"),
    )
}

/// How a visitor takes part, for them to read. Empty for a participant without optional modules.
fn standing(visit: &Visit) -> String {
    let mut text = String::new();
    if visit.role == Role::Spectator {
        let _ = write!(
            &mut text,
            "\nYou are a spectator. To take part, your Origin Galaxy lacks {} and your client lacks {}",
            visit.missing.galaxy, visit.missing.client
        );
    }
    if !visit.modules.is_empty() {
        let _ = write!(
            &mut text,
            "\nYour modules: {}",
            strings_of(&visit.modules).join(", ")
        );
    }
    text
}

fn strings_of(ids: &BTreeSet<RequirementId>) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

fn missing_support(rejection: EntryRejection) -> ErrorResponse {
    let (missing_from_galaxy, missing_from_client) = named(&rejection);
    ErrorResponse {
        missing_from_galaxy,
        missing_from_client,
        ..ErrorResponse::new(ErrorCode::AdmissionRejected, rejection.to_string())
    }
}

/// What the galaxy and the client lack, as messages have it.
fn named(rejection: &EntryRejection) -> (Option<MissingSupport>, Option<MissingSupport>) {
    let named = |missing: &sg_modules::MissingSupport| {
        (!missing.is_empty()).then(|| MissingSupport {
            requirements: strings(&missing.requirements),
            asset_packs: strings(&missing.asset_packs),
        })
    };
    (named(&rejection.galaxy), named(&rejection.client))
}

/// Everything that the space can use with a visitor who was admitted so.
fn supported(space: &SpaceRequirements, admission: &Admission) -> BTreeSet<RequirementId> {
    match admission.role {
        Role::Participant => {
            // A portable module is not among what it takes itself.
            let active = admission.modules.iter();
            let takes = active.clone();
            let takes = takes.flat_map(|id| space.optional.get(id).into_iter().flatten());
            let all = space.requires.iter().chain(active).chain(takes);
            all.cloned().collect()
        }
        Role::Spectator => space.spectators.clone().unwrap_or_default(),
    }
}

fn strings(ids: &[impl ToString]) -> Vec<String> {
    ids.iter().map(ToString::to_string).collect()
}

/// How far apart two visitors have to be for neither to stand in the other, in metres.
const ELBOW_ROOM: f32 = 1.2;

/// The places around a spawn point where visitors can stand, nearest first and those beside it before
/// those in front and behind. Everyone there faces as at the spawn point.
fn spots_around(
    collision: &SceneCollision,
    spawn: &MoveState,
    origin_clear: bool,
) -> Vec<MoveState> {
    const RINGS: u8 = 3;
    const BETWEEN_RINGS: f32 = 1.5;
    /// How much further it is to the next wall at least.
    const TO_WALL: f32 = 0.4;
    /// Long enough to walk to any of them.
    const SECONDS: f32 = 10.0;
    let walk = |from: &MoveState, to: MoveState| {
        let intent = movement::collision_intent(&movement::transform(&to));
        match collision.validate_move(from, &intent, SECONDS) {
            MoveVerdict::Accepted {
                cell_id,
                position,
                yaw,
            } => Some(MoveState {
                cell_id,
                position,
                yaw,
            }),
            MoveVerdict::Rejected { .. } => None,
        }
    };
    let stand = |at: MoveState| {
        collision
            .stand(at.cell_id, at.position)
            .ok()
            .map(|position| MoveState { position, ..at })
    };
    let to_millimetres = |metres: f32| (metres * 1000.0).round() / 1000.0;
    let mut spots = Vec::new();
    for ring in 1..=RINGS {
        let (metres, count) = (f32::from(ring) * BETWEEN_RINGS, 6 * ring);
        // From straight ahead to the right and on around.
        let turns = (0..count).map(|index| (f32::from(index) + 0.5) / f32::from(count) * TAU);
        let mut turns: Vec<f32> = turns.collect();
        let ahead_or_behind = |turn: &f32| to_millimetres(turn.cos().abs());
        turns.sort_by(|a, b| ahead_or_behind(a).total_cmp(&ahead_or_behind(b)));
        spots.extend(turns.into_iter().filter_map(|turn| {
            let (sin, cos) = (spawn.yaw + turn).sin_cos();
            let there = |metres: f32| {
                let mut there = *spawn;
                there.position.x += to_millimetres(sin * metres);
                there.position.z += to_millimetres(cos * metres);
                there
            };
            let spot = walk(spawn, there(metres))?;
            let spot = stand(spot)?;
            if spot.cell_id != spawn.cell_id {
                return None;
            }
            if origin_clear {
                let beyond = walk(spawn, there(metres + TO_WALL))?;
                stand(beyond)?;
                walk(&spot, *spawn)?;
            } else {
                let beyond = walk(&spot, there(metres + TO_WALL))?;
                stand(beyond)?;
            }
            Some(spot)
        }));
    }
    spots
}

/// The default spawn point, snapped to the floor, if a visitor could stand there and move away.
fn usable_spawn(collision: &SceneCollision) -> Option<MoveState> {
    let spawn = collision.default_spawn()?;
    collision.validate_spawn(spawn).ok()?;
    let state = MoveState {
        cell_id: spawn.cell_id,
        position: spawn.pos,
        yaw: spawn.yaw,
    };
    let stand_still = movement::collision_intent(&movement::transform(&state));
    match collision.validate_move(&state, &stand_still, 0.0) {
        MoveVerdict::Accepted {
            cell_id,
            position,
            yaw,
        } => Some(MoveState {
            cell_id,
            position,
            yaw,
        }),
        MoveVerdict::Rejected { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sg_collision::classic_cantina_collision;
    use sg_modules::{
        AssetPackRequirement, SignedManifestRef, ASSETS_CLASSIC_BASE_V1, SYS_SPATIAL_V1,
    };

    const VALID_ED25519_SIG: &str =
        "ed25519:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn base_config(asset_packs: Vec<AssetPackRequirement>) -> SpaceConfig {
        SpaceConfig {
            space_id: "cantina".into(),
            scene_id: "classic/tatooine_cantina_s01".into(),
            scene: classic_cantina_collision().into(),
            max_visitors: 16,
            spatial_chat_range: DEFAULT_SPATIAL_CHAT_RANGE,
            requirements: SpaceRequirements::new([SYS_SPATIAL_V1], asset_packs),
            moderators: BTreeSet::new(),
        }
    }

    #[test]
    fn space_new_validates_stream_manifest_uniqueness_and_ed25519_signature() {
        let valid_ref = SignedManifestRef::new(
            "https://cdn.lowlight.example/festival.json",
            VALID_ED25519_SIG,
        )
        .unwrap();
        let ok = Space::new(
            base_config(vec![
                AssetPackRequirement::local(ASSETS_CLASSIC_BASE_V1),
                AssetPackRequirement::streamable(
                    "lowlight.shared.assets.festival_wear.v1",
                    valid_ref.clone(),
                ),
            ]),
            SpacePolicy::default(),
            Default::default(),
        );
        assert!(ok.is_ok());

        // Duplicate module_id rejected.
        let dup = Space::new(
            base_config(vec![
                AssetPackRequirement::streamable(
                    "lowlight.shared.assets.festival_wear.v1",
                    valid_ref.clone(),
                ),
                AssetPackRequirement::streamable(
                    "lowlight.shared.assets.festival_wear.v1",
                    valid_ref,
                ),
            ]),
            SpacePolicy::default(),
            Default::default(),
        );
        assert!(matches!(
            dup,
            Err(HostError::InvalidStreamManifest { ref space_id, ref reason })
                if space_id == "cantina" && reason.contains("duplicate")
        ));

        // Malformed signatures rejected.
        for bad_sig in ["sig123", "ed25519:short", "ed25519:not+base64url/ok=="] {
            let bad_ref =
                SignedManifestRef::new("https://cdn.lowlight.example/festival.json", bad_sig)
                    .unwrap();
            let err = Space::new(
                base_config(vec![AssetPackRequirement::streamable(
                    "lowlight.shared.assets.festival_wear.v1",
                    bad_ref,
                )]),
                SpacePolicy::default(),
                Default::default(),
            );
            assert!(
                matches!(err, Err(HostError::InvalidStreamManifest { .. })),
                "expected InvalidStreamManifest for signature `{bad_sig}`"
            );
        }
    }
}
