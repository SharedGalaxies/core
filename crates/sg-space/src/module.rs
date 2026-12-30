//! Server-side module handler trait, aggregate budgets, and module-scoped state/entity context.
//!
//! A module here is a Capability or Script Module that the Shared Space requires.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

use sg_modules::{RequirementId, SYS_SCENE_V1};
use sg_proto::{
    check_notification_id, ErrorCode, ErrorResponse, EventKind, EventKinds, InvalidNotification,
    ModuleFrame, SceneEntity, SpaceNotification, Transform,
};

use crate::manager::Delivery;
use crate::space::Visit;

/// Default maximum total [`SceneEntity`] instances allowed in one Shared Space.
pub const DEFAULT_MAX_ENTITIES_PER_SPACE: usize = 256;

/// Default maximum [`SceneEntity`] instances owned by one module in a Shared Space.
pub const DEFAULT_MAX_ENTITIES_PER_MODULE: usize = 64;

/// Default maximum byte length of a single `ModuleStateSnapshot.payload` or `SceneEntity`
/// (`template_path.len() + state_payload.len()`).
pub const DEFAULT_MAX_STATE_BYTES: usize = 8 * 1024;

/// Maximum allowed byte length of a `SceneEntity.template_path`.
pub const MAX_TEMPLATE_PATH_BYTES: usize = 256;

/// Default maximum aggregate `ModuleStateSnapshot.payload` bytes across all modules for one visitor.
pub const DEFAULT_MAX_VISITOR_MODULE_STATE_BYTES: usize = 32 * 1024;

/// Default maximum number of distinct module state snapshots stored per visitor.
pub const DEFAULT_MAX_VISITOR_MODULE_STATES: usize = 16;

/// Default maximum number of [`SpaceNotification`]s that one call of a [`ModuleHandler`] may cause.
pub const DEFAULT_MAX_NOTIFICATIONS_PER_CALL: usize = 64;

/// Default maximum total bytes of ids, names and facts in those.
pub const DEFAULT_MAX_NOTIFICATION_BYTES_PER_CALL: usize = 16 * 1024;

/// Default maximum number of [`SpaceNotification`]s from all modules of one Shared Space in a second.
pub const DEFAULT_MAX_NOTIFICATIONS_PER_SECOND: usize = 256;

/// Default maximum total bytes of ids, names and facts in those.
pub const DEFAULT_MAX_NOTIFICATION_BYTES_PER_SECOND: usize = 64 * 1024;

/// Resource limits enforced on module state snapshots, [`SceneEntity`] tables and
/// [`SpaceNotification`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModuleBudgets {
    pub max_entities_per_space: usize,
    pub max_entities_per_module: usize,
    pub max_state_bytes: usize,
    pub max_visitor_module_state_bytes: usize,
    pub max_visitor_module_states: usize,
    pub max_notifications_per_call: usize,
    pub max_notification_bytes_per_call: usize,
    pub max_notifications_per_second: usize,
    pub max_notification_bytes_per_second: usize,
}

impl Default for ModuleBudgets {
    fn default() -> Self {
        Self {
            max_entities_per_space: DEFAULT_MAX_ENTITIES_PER_SPACE,
            max_entities_per_module: DEFAULT_MAX_ENTITIES_PER_MODULE,
            max_state_bytes: DEFAULT_MAX_STATE_BYTES,
            max_visitor_module_state_bytes: DEFAULT_MAX_VISITOR_MODULE_STATE_BYTES,
            max_visitor_module_states: DEFAULT_MAX_VISITOR_MODULE_STATES,
            max_notifications_per_call: DEFAULT_MAX_NOTIFICATIONS_PER_CALL,
            max_notification_bytes_per_call: DEFAULT_MAX_NOTIFICATION_BYTES_PER_CALL,
            max_notifications_per_second: DEFAULT_MAX_NOTIFICATIONS_PER_SECOND,
            max_notification_bytes_per_second: DEFAULT_MAX_NOTIFICATION_BYTES_PER_SECOND,
        }
    }
}

/// How many notifications there were, and how large.
#[derive(Clone, Copy, Debug, Default)]
struct Sent {
    count: usize,
    bytes: usize,
}

impl Sent {
    fn add(&mut self, bytes: usize) {
        self.count += 1;
        self.bytes += bytes;
    }
}

/// What the modules of one Shared Space may tell Origin Galaxies, and how much they did lately.
#[derive(Debug, Default)]
pub(crate) struct Notices {
    kinds: EventKinds,
    second_began: Option<Instant>,
    this_second: Sent,
}

impl Notices {
    /// Sets the events of a module, in place of any it had.
    pub fn declare(&mut self, module_id: &str, kinds: Vec<EventKind>) -> Result<(), ErrorResponse> {
        self.kinds.declare(module_id, kinds).map_err(refused)
    }

    pub fn clock(&mut self, now: Instant) {
        let began = *self.second_began.get_or_insert(now);
        if now.saturating_duration_since(began) >= Duration::from_secs(1) {
            self.second_began = Some(now);
            self.this_second = Sent::default();
        }
    }
}

/// Outcome produced by a [`ModuleHandler`] for an inbound [`ModuleFrame`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModuleFrameOutcome {
    /// Module frames to broadcast to peer Origin Adapters in the same Shared Space.
    pub broadcast_frames: Vec<ModuleFrame>,
    /// Module frames to send back directly to the acting visitor's Origin Adapter.
    pub reply_frames: Vec<ModuleFrame>,
}

/// Module-scoped mutating view of a Shared Space's per-visitor module state and generic
/// [`SceneEntity`] table.
///
/// Every mutation is strictly scoped to the handler's own registered `module_id` and checked
/// against the modules that the space requires and [`ModuleBudgets`].
pub struct ModuleContext<'a> {
    space_id: &'a str,
    module_id: &'a str,
    declared_modules: &'a BTreeSet<RequirementId>,
    budgets: ModuleBudgets,
    visits: &'a mut BTreeMap<u64, Visit>,
    entities: &'a mut BTreeMap<u64, SceneEntity>,
    next_entity_id: &'a mut u64,
    notices: &'a mut Notices,
    /// What [`Self::notify_origin`] sends, if the handler succeeds.
    notifications: Vec<Delivery>,
    sent: Sent,
    /// Whether nothing that this handler tells is sent.
    silent: bool,
}

impl<'a> ModuleContext<'a> {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        space_id: &'a str,
        module_id: &'a str,
        declared_modules: &'a BTreeSet<RequirementId>,
        budgets: ModuleBudgets,
        visits: &'a mut BTreeMap<u64, Visit>,
        entities: &'a mut BTreeMap<u64, SceneEntity>,
        next_entity_id: &'a mut u64,
        notices: &'a mut Notices,
    ) -> Self {
        Self {
            space_id,
            module_id,
            declared_modules,
            budgets,
            visits,
            entities,
            next_entity_id,
            notices,
            notifications: Vec::new(),
            sent: Sent::default(),
            silent: false,
        }
    }

    /// Starts another call of the handler, with a budget of its own for notifications. The one for
    /// each second goes on. If `silent`, what the handler tells is checked but left out.
    pub(crate) fn begin_call(&mut self, silent: bool) {
        self.sent = Sent::default();
        self.silent = silent;
    }

    pub(crate) fn into_notifications(self) -> Vec<Delivery> {
        self.notifications
    }

    pub fn space_id(&self) -> &str {
        self.space_id
    }

    /// The id of the module that this context is strictly scoped to.
    pub fn module_id(&self) -> &str {
        self.module_id
    }

    /// Sets or updates a visitor's persistent state snapshot for this handler's own `module_id`.
    pub fn set_visitor_state(
        &mut self,
        visit_id: u64,
        payload: Vec<u8>,
    ) -> Result<(), ErrorResponse> {
        set_visitor_state_checked(
            self.space_id,
            self.declared_modules,
            self.budgets,
            self.visits,
            visit_id,
            self.module_id,
            payload,
        )
    }

    /// Clears a visitor's persistent state snapshot for this handler's own `module_id`.
    pub fn clear_visitor_state(&mut self, visit_id: u64) -> Result<bool, ErrorResponse> {
        ensure_declared_module(self.space_id, self.declared_modules, self.module_id)?;
        let Some(visit) = self.visits.get_mut(&visit_id) else {
            return Ok(false);
        };
        Ok(visit.module_states.remove(self.module_id).is_some())
    }

    /// Reads a visitor's current persistent state snapshot for this handler's own `module_id`.
    pub fn visitor_state(&self, visit_id: u64) -> Option<&[u8]> {
        self.visits
            .get(&visit_id)?
            .module_states
            .get(self.module_id)
            .map(Vec::as_slice)
    }

    /// Builds an outbound [`ModuleFrame`] stamped with this handler's registered `module_id`.
    pub fn emit_frame(
        &self,
        message_type: u32,
        payload: Vec<u8>,
    ) -> Result<ModuleFrame, ErrorResponse> {
        ensure_declared_module(self.space_id, self.declared_modules, self.module_id)?;
        Ok(ModuleFrame {
            module_id: self.module_id.to_owned(),
            message_type,
            payload,
        })
    }

    /// Tells the Origin Galaxy of an active visitor, and nobody else, something that happened to
    /// that visitor. It has to be one of the handler's [`event_kinds`](ModuleHandler::event_kinds),
    /// with exactly the facts declared there.
    ///
    /// The galaxy decides alone what follows from it, if anything, and may not even listen. Nothing
    /// comes back, and one that cannot keep up misses some. It is sent if the handler succeeds.
    ///
    /// An error can also mean that there were too many, by [`ModuleBudgets`]. Nobody depends on a
    /// notification, so that alone is no reason for the handler to fail.
    pub fn notify_origin<K: AsRef<str>, V: AsRef<str>>(
        &mut self,
        visit_id: u64,
        name: impl AsRef<str>,
        facts: impl IntoIterator<Item = (K, V)>,
    ) -> Result<(), ErrorResponse> {
        let (delivery, bytes) = notification_checked(
            self.space_id,
            self.declared_modules,
            self.budgets,
            self.notices,
            self.sent,
            self.visits,
            visit_id,
            self.module_id,
            name.as_ref(),
            facts,
        )?;
        if !self.silent {
            self.sent.add(bytes);
            self.notices.this_second.add(bytes);
            self.notifications.push(delivery);
        }
        Ok(())
    }

    /// Allocates and inserts a new [`SceneEntity`] stamped with this handler's `module_id`.
    ///
    /// Pass `None` for space-owned entities, or `Some(visit_id)` for an existing active visitor.
    pub fn spawn_entity(
        &mut self,
        owner_visit_id: Option<u64>,
        template_path: impl Into<String>,
        transform: Option<Transform>,
        state_payload: Vec<u8>,
    ) -> Result<SceneEntity, ErrorResponse> {
        spawn_entity_checked(
            self.space_id,
            self.declared_modules,
            self.budgets,
            self.visits,
            self.entities,
            self.next_entity_id,
            self.module_id,
            owner_visit_id,
            template_path.into(),
            transform,
            state_payload,
        )
    }

    /// Inserts or replaces a [`SceneEntity`] owned by this handler's `module_id`.
    pub fn upsert_entity(&mut self, mut entity: SceneEntity) -> Result<SceneEntity, ErrorResponse> {
        ensure_declared_module(self.space_id, self.declared_modules, self.module_id)?;
        if !entity.module_id.is_empty() && entity.module_id != self.module_id {
            return Err(ErrorResponse::new(
                ErrorCode::ModuleNotDeclared,
                format!(
                    "module handler `{}` cannot upsert entity for module `{}`",
                    self.module_id, entity.module_id
                ),
            ));
        }
        if entity.entity_id == 0 || entity.entity_id == u64::MAX {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                "SceneEntity.entity_id must be in 1..u64::MAX",
            ));
        }
        let replacing_own = match self.entities.get(&entity.entity_id) {
            Some(existing) if existing.module_id != self.module_id => {
                return Err(ErrorResponse::new(
                    ErrorCode::NotAuthorized,
                    format!(
                        "module handler `{}` cannot overwrite entity {} owned by `{}`",
                        self.module_id, entity.entity_id, existing.module_id
                    ),
                ));
            }
            Some(_) => true,
            None => false,
        };
        let owner = (entity.owner_visit_id != 0).then_some(entity.owner_visit_id);
        validate_owner_visit(self.space_id, self.visits, owner)?;
        validate_entity_payload(
            self.budgets,
            &entity.template_path,
            entity.state_payload.len(),
        )?;
        if !replacing_own {
            check_entity_budgets(self.budgets, self.entities, self.module_id)?;
        }
        entity.module_id = self.module_id.to_owned();
        self.entities.insert(entity.entity_id, entity.clone());
        Ok(entity)
    }

    /// Removes a [`SceneEntity`] owned by this handler's `module_id`.
    pub fn remove_entity(&mut self, entity_id: u64) -> Result<Option<SceneEntity>, ErrorResponse> {
        ensure_declared_module(self.space_id, self.declared_modules, self.module_id)?;
        if let Some(existing) = self.entities.get(&entity_id) {
            if existing.module_id != self.module_id {
                return Err(ErrorResponse::new(
                    ErrorCode::NotAuthorized,
                    format!(
                        "module handler `{}` cannot remove entity {entity_id} owned by `{}`",
                        self.module_id, existing.module_id
                    ),
                ));
            }
        }
        Ok(self.entities.remove(&entity_id))
    }

    /// Lists all active [`SceneEntity`] instances owned by this handler's `module_id`.
    pub fn entities(&self) -> impl Iterator<Item = &SceneEntity> {
        let module_id = self.module_id;
        self.entities
            .values()
            .filter(move |entity| entity.module_id == module_id)
    }
}

/// Typed server-side handler for a required module in a Shared Space.
///
/// Declared modules without a registered handler use default passthrough broadcast.
pub trait ModuleHandler: Send + Sync {
    /// The id of the module this handler owns (e.g. `"sg.shared.capability.entertain.v1"`).
    fn module_id(&self) -> &str;

    /// Everything that [`ModuleContext::notify_origin`] may tell an Origin Galaxy for this module.
    /// Asked for once, when the handler is registered. Galaxies review these, and hear of nothing
    /// else.
    fn event_kinds(&self) -> Vec<EventKind> {
        Vec::new()
    }

    /// Handles an inbound `ModuleFrame` from `visit_id`, optionally mutating persistent visitor
    /// module state or space [`SceneEntity`] instances via `ctx`.
    fn on_frame(
        &mut self,
        ctx: &mut ModuleContext<'_>,
        visit_id: u64,
        frame: ModuleFrame,
    ) -> Result<ModuleFrameOutcome, ErrorResponse>;

    /// Called when a visit ends (leave, kick, or adapter disconnect).
    ///
    /// It is too late to tell the visitor's Origin Galaxy anything. Those of other visitors can
    /// still be told. If the visitor never finished loading, nobody knew that it was there, and
    /// whatever this tells them is left out.
    fn on_visit_ended(&mut self, ctx: &mut ModuleContext<'_>, visit_id: u64) {
        let _ = (ctx, visit_id);
    }
}

pub(crate) fn ensure_declared_module(
    space_id: &str,
    declared_modules: &BTreeSet<RequirementId>,
    module_id: &str,
) -> Result<(), ErrorResponse> {
    if !declared_modules.contains(&RequirementId::from(module_id)) {
        return Err(ErrorResponse::new(
            ErrorCode::ModuleNotDeclared,
            format!("Shared Space `{space_id}` does not require `{module_id}`"),
        ));
    }
    Ok(())
}

fn validate_state_payload_len(
    budgets: ModuleBudgets,
    len: usize,
    kind: &str,
) -> Result<(), ErrorResponse> {
    if len > budgets.max_state_bytes {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!(
                "{kind} payload size {len} exceeds limit of {} bytes",
                budgets.max_state_bytes
            ),
        ));
    }
    Ok(())
}

fn validate_entity_payload(
    budgets: ModuleBudgets,
    template_path: &str,
    state_len: usize,
) -> Result<(), ErrorResponse> {
    if template_path.trim().is_empty() {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            "SceneEntity.template_path must not be empty",
        ));
    }
    if template_path.len() > MAX_TEMPLATE_PATH_BYTES {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!(
                "SceneEntity.template_path length {} exceeds limit of {MAX_TEMPLATE_PATH_BYTES} bytes",
                template_path.len()
            ),
        ));
    }
    let total_bytes = template_path.len().saturating_add(state_len);
    validate_state_payload_len(budgets, total_bytes, "SceneEntity")
}

fn allocate_entity_id(
    entities: &BTreeMap<u64, SceneEntity>,
    next_entity_id: &mut u64,
) -> Result<u64, ErrorResponse> {
    let mut candidate = *next_entity_id;
    let max_probes = entities.len().saturating_add(1);
    for _ in 0..max_probes {
        let Some(next) = candidate.checked_add(1).filter(|&id| id != u64::MAX) else {
            return Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                "SceneEntity id space exhausted",
            ));
        };
        if !entities.contains_key(&next) {
            *next_entity_id = next;
            return Ok(next);
        }
        candidate = next;
    }
    Err(ErrorResponse::new(
        ErrorCode::UnexpectedPayload,
        "SceneEntity id space exhausted",
    ))
}

fn validate_owner_visit(
    space_id: &str,
    visits: &BTreeMap<u64, Visit>,
    owner_visit_id: Option<u64>,
) -> Result<u64, ErrorResponse> {
    match owner_visit_id {
        None => Ok(0),
        Some(0) => Err(ErrorResponse::new(
            ErrorCode::UnknownVisit,
            "owner_visit_id must name an active visit (use None for space-owned entities)",
        )),
        Some(owner_id) => match visits.get(&owner_id) {
            Some(visit) if visit.is_active() => Ok(owner_id),
            Some(_) => Err(ErrorResponse::new(
                ErrorCode::UnexpectedPayload,
                format!("owner visit {owner_id} is still preparing and cannot own entities yet"),
            )),
            None => Err(ErrorResponse::new(
                ErrorCode::UnknownVisit,
                format!("owner visit {owner_id} is not present in Shared Space `{space_id}`"),
            )),
        },
    }
}

fn check_entity_budgets(
    budgets: ModuleBudgets,
    entities: &BTreeMap<u64, SceneEntity>,
    module_id: &str,
) -> Result<(), ErrorResponse> {
    // What the scene started with has a limit of its own.
    let added = entities.values().filter(|e| e.module_id != SYS_SCENE_V1);
    if added.count() >= budgets.max_entities_per_space {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!(
                "space entity budget of {} reached",
                budgets.max_entities_per_space
            ),
        ));
    }
    let module_count = entities
        .values()
        .filter(|entity| entity.module_id == module_id)
        .count();
    if module_count >= budgets.max_entities_per_module {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!(
                "module `{module_id}` entity budget of {} reached",
                budgets.max_entities_per_module
            ),
        ));
    }
    Ok(())
}

fn refused(error: InvalidNotification) -> ErrorResponse {
    ErrorResponse::new(ErrorCode::UnexpectedPayload, error.to_string())
}

fn too_many_notifications() -> ErrorResponse {
    ErrorResponse::new(
        ErrorCode::UnexpectedPayload,
        "the budget for notifications is used up",
    )
}

/// Makes a notification and says how large it is. Copies nothing before it is known to be allowed,
/// and takes no more from `facts` than one more than the event has. `sent` is what the same call
/// caused so far.
#[allow(clippy::too_many_arguments)]
fn notification_checked<K: AsRef<str>, V: AsRef<str>>(
    space_id: &str,
    declared_modules: &BTreeSet<RequirementId>,
    budgets: ModuleBudgets,
    notices: &Notices,
    sent: Sent,
    visits: &BTreeMap<u64, Visit>,
    visit_id: u64,
    module_id: &str,
    name: &str,
    facts: impl IntoIterator<Item = (K, V)>,
) -> Result<(Delivery, usize), ErrorResponse> {
    ensure_declared_module(space_id, declared_modules, module_id)?;
    let visit = visits
        .get(&visit_id)
        .filter(|visit| visit.is_active())
        .ok_or_else(|| crate::space::unknown_visit(visit_id))?;
    let character = &visit.shell.canonical_character_id;
    let kind = notices.kinds.find(module_id, name).map_err(refused)?;
    check_notification_id("space_id", space_id).map_err(refused)?;
    check_notification_id("canonical_character_id", character).map_err(refused)?;

    let lately = notices.this_second;
    if sent.count >= budgets.max_notifications_per_call
        || lately.count >= budgets.max_notifications_per_second
    {
        return Err(too_many_notifications());
    }
    let room = usize::min(
        budgets
            .max_notification_bytes_per_call
            .saturating_sub(sent.bytes),
        budgets
            .max_notification_bytes_per_second
            .saturating_sub(lately.bytes),
    );
    let mut bytes = space_id.len() + character.len() + module_id.len() + name.len();
    let mut checked = BTreeMap::new();
    for (fact, text) in facts {
        let (fact, text) = (fact.as_ref(), text.as_ref());
        kind.check_fact(fact, text).map_err(refused)?;
        if checked.contains_key(fact) {
            return Err(refused(InvalidNotification::Fact(fact.to_owned())));
        }
        bytes += fact.len() + text.len();
        if bytes > room {
            return Err(too_many_notifications());
        }
        checked.insert(fact.to_owned(), text.to_owned());
    }
    kind.check_complete(&checked).map_err(refused)?;
    if bytes > room {
        return Err(too_many_notifications());
    }
    let notification = SpaceNotification {
        space_id: space_id.to_owned(),
        canonical_character_id: character.clone(),
        module_id: module_id.to_owned(),
        name: name.to_owned(),
        // Whoever has a clock and sends it fills this in.
        occurred_at_unix: 0,
        facts: checked,
    };
    debug_assert_eq!(notices.kinds.check(&notification), Ok(()));
    let delivery = Delivery::new(&visit.origin_galaxy_id, visit_id, notification);
    Ok((delivery, bytes))
}

/// Makes a notification on behalf of a module outside of any call of its handler.
#[allow(clippy::too_many_arguments)]
pub(crate) fn notify_origin_checked<K: AsRef<str>, V: AsRef<str>>(
    space_id: &str,
    declared_modules: &BTreeSet<RequirementId>,
    budgets: ModuleBudgets,
    notices: &mut Notices,
    visits: &BTreeMap<u64, Visit>,
    visit_id: u64,
    module_id: &str,
    name: &str,
    facts: impl IntoIterator<Item = (K, V)>,
) -> Result<Delivery, ErrorResponse> {
    let (delivery, bytes) = notification_checked(
        space_id,
        declared_modules,
        budgets,
        notices,
        Sent::default(),
        visits,
        visit_id,
        module_id,
        name,
        facts,
    )?;
    notices.this_second.add(bytes);
    Ok(delivery)
}

pub(crate) fn set_visitor_state_checked(
    space_id: &str,
    declared_modules: &BTreeSet<RequirementId>,
    budgets: ModuleBudgets,
    visits: &mut BTreeMap<u64, Visit>,
    visit_id: u64,
    module_id: &str,
    payload: Vec<u8>,
) -> Result<(), ErrorResponse> {
    ensure_declared_module(space_id, declared_modules, module_id)?;
    validate_state_payload_len(budgets, payload.len(), "ModuleStateSnapshot")?;
    let visit = visits
        .get_mut(&visit_id)
        .ok_or_else(|| crate::space::unknown_visit(visit_id))?;
    if !visit.is_active() {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!("visit {visit_id} is still preparing; send VisitReady before setting state"),
        ));
    }
    let replacing = visit.module_states.contains_key(module_id);
    if !replacing && visit.module_states.len() >= budgets.max_visitor_module_states {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!(
                "visitor module state entry budget of {} reached",
                budgets.max_visitor_module_states
            ),
        ));
    }
    let existing_len = visit.module_states.get(module_id).map_or(0, Vec::len);
    let current_total: usize = visit.module_states.values().map(Vec::len).sum();
    let new_total = current_total - existing_len + payload.len();
    if new_total > budgets.max_visitor_module_state_bytes {
        return Err(ErrorResponse::new(
            ErrorCode::UnexpectedPayload,
            format!(
                "visitor total module state bytes {new_total} exceeds limit of {} bytes",
                budgets.max_visitor_module_state_bytes
            ),
        ));
    }
    visit.module_states.insert(module_id.to_owned(), payload);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_entity_checked(
    space_id: &str,
    declared_modules: &BTreeSet<RequirementId>,
    budgets: ModuleBudgets,
    visits: &BTreeMap<u64, Visit>,
    entities: &mut BTreeMap<u64, SceneEntity>,
    next_entity_id: &mut u64,
    module_id: &str,
    owner_visit_id: Option<u64>,
    template_path: String,
    transform: Option<Transform>,
    state_payload: Vec<u8>,
) -> Result<SceneEntity, ErrorResponse> {
    ensure_declared_module(space_id, declared_modules, module_id)?;
    let entity = SceneEntity {
        module_id: module_id.to_owned(),
        owner_visit_id: validate_owner_visit(space_id, visits, owner_visit_id)?,
        template_path,
        transform,
        state_payload,
        ..Default::default()
    };
    insert_entity(space_id, budgets, visits, entities, next_entity_id, entity)
}

/// Adds an entity under a new id, within the budgets of its `module_id`.
pub(crate) fn insert_entity(
    space_id: &str,
    budgets: ModuleBudgets,
    visits: &BTreeMap<u64, Visit>,
    entities: &mut BTreeMap<u64, SceneEntity>,
    next_entity_id: &mut u64,
    entity: SceneEntity,
) -> Result<SceneEntity, ErrorResponse> {
    validate_entity_payload(budgets, &entity.template_path, entity.state_payload.len())?;
    let owner = (entity.owner_visit_id != 0).then_some(entity.owner_visit_id);
    validate_owner_visit(space_id, visits, owner)?;
    check_entity_budgets(budgets, entities, &entity.module_id)?;
    let entity = SceneEntity {
        entity_id: allocate_entity_id(entities, next_entity_id)?,
        ..entity
    };
    let replaced = entities.insert(entity.entity_id, entity.clone());
    debug_assert!(
        replaced.is_none(),
        "allocate_entity_id must only return vacant ids"
    );
    Ok(entity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(ids: &[&str]) -> BTreeSet<RequirementId> {
        ids.iter().copied().map(RequirementId::from).collect()
    }

    #[test]
    fn spawn_entity_near_u64_max_never_panics_wraps_or_overwrites_other_module() {
        let modules = declared(&[
            "sg.shared.capability.mod_a.v1",
            "sg.shared.capability.mod_b.v1",
        ]);
        let visits = BTreeMap::new();
        let mut entities = BTreeMap::new();
        // Module B already owns an entity at u64::MAX - 1.
        let mod_b = SceneEntity {
            entity_id: u64::MAX - 1,
            module_id: "sg.shared.capability.mod_b.v1".into(),
            owner_visit_id: 0,
            template_path: "object/tangible/mod_b.iff".into(),
            transform: None,
            state_payload: b"b".to_vec(),
            ..Default::default()
        };
        entities.insert(mod_b.entity_id, mod_b.clone());

        let mut next_entity_id = u64::MAX - 3;
        // First spawn allocates u64::MAX - 2.
        let spawned = spawn_entity_checked(
            "cantina",
            &modules,
            ModuleBudgets::default(),
            &visits,
            &mut entities,
            &mut next_entity_id,
            "sg.shared.capability.mod_a.v1",
            None,
            "object/tangible/mod_a.iff".into(),
            None,
            b"a".to_vec(),
        )
        .unwrap();
        assert_eq!(spawned.entity_id, u64::MAX - 2);

        // Next spawn skips u64::MAX - 1 (owned by mod_b), hits u64::MAX, and fails closed without
        // panicking, wrapping, or overwriting mod_b's entity.
        let err = spawn_entity_checked(
            "cantina",
            &modules,
            ModuleBudgets::default(),
            &visits,
            &mut entities,
            &mut next_entity_id,
            "sg.shared.capability.mod_a.v1",
            None,
            "object/tangible/mod_a.iff".into(),
            None,
            b"a2".to_vec(),
        )
        .unwrap_err();
        assert_eq!(err.code(), ErrorCode::UnexpectedPayload);
        assert_eq!(entities.get(&(u64::MAX - 1)), Some(&mod_b));
        assert!(!entities.contains_key(&0));
        assert!(!entities.contains_key(&u64::MAX));
    }

    #[test]
    fn spawn_entity_skips_explicitly_upserted_ids_owned_by_another_module() {
        let modules = declared(&[
            "sg.shared.capability.mod_a.v1",
            "sg.shared.capability.mod_b.v1",
        ]);
        let mut visits = BTreeMap::new();
        let mut entities = BTreeMap::new();
        let mut next_entity_id = 0;
        let mut notices = Notices::default();

        {
            let mut ctx_b = ModuleContext::new(
                "cantina",
                "sg.shared.capability.mod_b.v1",
                &modules,
                ModuleBudgets::default(),
                &mut visits,
                &mut entities,
                &mut next_entity_id,
                &mut notices,
            );
            ctx_b
                .upsert_entity(SceneEntity {
                    entity_id: 1,
                    module_id: "sg.shared.capability.mod_b.v1".into(),
                    owner_visit_id: 0,
                    template_path: "object/tangible/mod_b.iff".into(),
                    transform: None,
                    state_payload: b"b1".to_vec(),
                    ..Default::default()
                })
                .unwrap();
        }

        let spawned = spawn_entity_checked(
            "cantina",
            &modules,
            ModuleBudgets::default(),
            &visits,
            &mut entities,
            &mut next_entity_id,
            "sg.shared.capability.mod_a.v1",
            None,
            "object/tangible/mod_a.iff".into(),
            None,
            b"a1".to_vec(),
        )
        .unwrap();
        assert_eq!(spawned.entity_id, 2);
        assert_eq!(entities[&1].module_id, "sg.shared.capability.mod_b.v1");
        assert_eq!(entities[&2].module_id, "sg.shared.capability.mod_a.v1");
    }
}
