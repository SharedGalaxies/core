//! What a Shared Space shows and plays by itself, with `sg.shared.capability.scene.v1`, and the
//! events that others pass on to it.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sg_proto::{
    DisplayFrame, FlightFrame, GalaxyEvent, HookFrame, Rotation, SceneEntityMoved,
    SceneEntityRemoved, SceneEntityShown, SceneFrame, SceneNotice, ScenePerformance,
};

use super::gameplay::Subject;
use super::*;
use crate::event::SpaceEvent;
use crate::presentation::{ClientKit, Look};
use crate::scene::{Scene, SceneObject};

/// How far away from an entity a visitor can use it, in metres, unless it has a range of its own.
pub const USE_RANGE: f32 = 10.0;
/// The largest range that an entity can have of its own.
pub const MAX_USE_RANGE: f32 = 64.0;
/// What visitors read who are too far away.
const TOO_FAR: &str = "You are too far away to use that.";

/// What to change about an entity. `None` leaves something as it is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntityChange {
    pub template_path: Option<String>,
    pub asset_pack_id: Option<String>,
    pub name: Option<String>,
    pub use_label: Option<String>,
    /// How far away a visitor can use it, in metres.
    pub use_range: Option<f32>,
}

const MAX_NAME_CHARS: usize = 127;
const MAX_LABEL_CHARS: usize = 63;
const MAX_SPEECH_CHARS: usize = 512;
const MAX_NOTICE_CHARS: usize = 1024;
const MAX_PATH_BYTES: usize = 255;
/// Most text of the JSON that scripts and Origin Galaxies exchange at once.
pub(super) const MAX_JSON_BYTES: usize = 16 * 1024;
/// Fastest that an entity is shown to move, in metres per second.
const MAX_ENTITY_SPEED: f32 = 100.0;

pub(super) fn refused(message: impl Into<String>) -> ErrorResponse {
    ErrorResponse::new(ErrorCode::UnexpectedPayload, message)
}

/// The answer to scripts that want something of a visitor who has left. Its code tells it from what
/// they do wrong.
pub(super) fn visitor_gone() -> ErrorResponse {
    ErrorResponse::new(ErrorCode::UnknownVisit, "the visitor is gone")
}

pub(super) fn check_text(what: &str, text: &str, max_chars: usize) -> Result<(), ErrorResponse> {
    if text.chars().count() > max_chars {
        return Err(refused(format!(
            "{what} is longer than {max_chars} characters"
        )));
    }
    Ok(())
}

/// Checks what clients show above an entity and in its radial menu.
pub(crate) fn check_labels(name: &str, use_label: &str) -> Result<(), ErrorResponse> {
    check_text("the name", name, MAX_NAME_CHARS)?;
    check_text("the use label", use_label, MAX_LABEL_CHARS)
}

pub(crate) fn check_use_range(range: f32) -> Result<(), ErrorResponse> {
    if range > 0.0 && range <= MAX_USE_RANGE {
        return Ok(());
    }
    Err(refused(format!(
        "`use_range` is above 0 and at most {MAX_USE_RANGE} metres, not {range}"
    )))
}

/// Checks the path of a client file. What a client makes of an odd one is not known.
pub(super) fn check_path(what: &str, path: &str) -> Result<(), ErrorResponse> {
    let plain = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.');
    if path.len() > MAX_PATH_BYTES || !path.bytes().all(plain) || path.contains("..") {
        return Err(refused(format!("{what} `{path}` is not a path in a pack")));
    }
    Ok(())
}

/// The name of the event that scripts know something by that a galaxy calls `name`.
pub(super) fn check_galaxy_name(name: &str) -> Result<String, ErrorResponse> {
    let letter = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.');
    if !(1..=100).contains(&name.len()) || !name.bytes().all(letter) {
        return Err(refused(
            "what a galaxy passes on is named as in `badge.granted`",
        ));
    }
    Ok(format!("{}{name}", SpaceEvent::GALAXY_PREFIX))
}

/// Reads a JSON object from an Origin Adapter. Without any text it is empty.
pub(super) fn json_object(what: &str, json: &str) -> Result<Map<String, Value>, ErrorResponse> {
    if json.len() > MAX_JSON_BYTES {
        return Err(refused(format!(
            "{what} is more than {MAX_JSON_BYTES} bytes"
        )));
    }
    if json.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(json) {
        Ok(Value::Object(fields)) => Ok(fields),
        _ => Err(refused(format!("{what} is a JSON object"))),
    }
}

impl Space {
    /// Starts to collect events for [`Self::take_events`].
    pub fn observe(&mut self) {
        self.events.get_or_insert_with(Vec::new);
    }

    pub fn take_events(&mut self) -> Vec<SpaceEvent> {
        self.events.as_mut().map(std::mem::take).unwrap_or_default()
    }

    pub(super) fn record(&mut self, event: impl FnOnce() -> SpaceEvent) {
        if let Some(events) = &mut self.events {
            events.push(event());
        }
    }

    pub(super) fn record_entered(&mut self, visit_id: u64) {
        let Some(visit) = self.visits.get(&visit_id) else {
            return;
        };
        let data = serde_json::json!({
            "name": visit.shell.display_name,
            "galaxy": visit.origin_galaxy_id,
            "character": visit.shell.canonical_character_id,
            "title": visit.shell.title,
            "role": match visit.role {
                Role::Participant => "participant",
                Role::Spectator => "spectator",
            },
            "supports": strings_of(&visit.supports),
        });
        self.record(|| SpaceEvent::of_visitor(SpaceEvent::VISITOR_ENTERED, visit_id, data));
    }

    pub fn origin_of(&self, visit_id: u64) -> Option<&str> {
        let visit = self.visits.get(&visit_id)?;
        Some(&visit.origin_galaxy_id)
    }

    /// Whether this Origin Galaxy has a visitor here who is done loading.
    pub fn is_present(&self, origin_galaxy_id: &str, visit_id: u64) -> bool {
        let visit = self.visits.get(&visit_id);
        visit.is_some_and(|v| v.is_active() && v.origin_galaxy_id == origin_galaxy_id)
    }

    pub fn is_muted(&self, visit_id: u64) -> bool {
        let visit = self.visits.get(&visit_id);
        visit.is_some_and(|visit| self.muted.contains(&visit.character_ref()))
    }

    /// Where a visitor who is done loading is, and in which posture.
    pub fn presence(&self, visit_id: u64) -> Option<(Transform, Posture)> {
        let visit = self.visits.get(&visit_id).filter(|v| v.is_active())?;
        Some((movement::transform(&visit.state), visit.posture))
    }

    /// Tells a visitor to stay where it is instead of moving.
    pub fn refuse_move(
        &self,
        origin_galaxy_id: &str,
        visit_id: u64,
        intent: &MoveIntent,
    ) -> Vec<Delivery> {
        let Some((place, _)) = self.presence(visit_id) else {
            return Vec::new();
        };
        let correction = MoveCorrection {
            client_seq: intent.client_seq,
            transform: Some(place),
            reason: MoveRejection::Blocked.into(),
            ack_seq: intent.client_seq,
        };
        vec![Delivery::new(origin_galaxy_id, visit_id, correction)]
    }

    /// Tells a visitor which posture it really is in.
    pub fn refuse_posture(&self, origin_galaxy_id: &str, visit_id: u64) -> Vec<Delivery> {
        let Some((_, posture)) = self.presence(visit_id) else {
            return Vec::new();
        };
        let change = PostureChange {
            posture: posture.into(),
            recipient_visit_ids: vec![visit_id],
        };
        vec![Delivery::new(origin_galaxy_id, visit_id, change)]
    }

    fn check_scene(&self) -> Result<(), ErrorResponse> {
        self.check_used(SYS_SCENE_V1)
    }

    /// Checks that the space uses a Capability with at least some of its visitors.
    pub(super) fn check_used(&self, id: &str) -> Result<(), ErrorResponse> {
        let requirements = &self.config.requirements;
        let wanted = RequirementId::from(id);
        if requirements
            .optional
            .values()
            .any(|takes| takes.contains(&wanted))
        {
            return Ok(());
        }
        ensure_declared_module(&self.config.space_id, &requirements.requires, id)
    }

    /// Whether a visitor is shown the objects of the scene, on entry and whenever they change. In a
    /// space without `sg.shared.capability.scene.v1` they are up to the modules that put them
    /// there.
    pub(super) fn shows_objects_to(&self, visit: &Visit) -> bool {
        visit.supports(SYS_SCENE_V1) || self.check_used(SYS_SCENE_V1).is_err()
    }

    /// Whether a visitor has a visitor or entity on the screen, wherever it is.
    pub(super) fn shows_to(&self, subject: Subject, visit: &Visit) -> bool {
        matches!(subject, Subject::Visit(_)) || self.shows_objects_to(visit)
    }

    pub(super) fn not_supported(&self, visit_id: u64, id: &str) -> ErrorResponse {
        ErrorResponse::new(
            ErrorCode::ModuleNotDeclared,
            format!("visit {visit_id} takes part in this Shared Space without `{id}`"),
        )
    }

    fn check_place(&self, place: &Transform) -> Result<(), ErrorResponse> {
        let numbers = [place.x, place.y, place.z, place.yaw];
        if !numbers.iter().all(|number| number.is_finite()) {
            return Err(refused("a place needs finite coordinates"));
        }
        let collision = &self.config.scene.collision;
        let checked = collision.check(place.cell_id, position(place));
        checked.map_err(|error| refused(format!("nothing can be at that place: {error}")))
    }

    /// The exact orientation of an entity, for which the space has to use
    /// `sg.shared.capability.flight.v1`.
    fn check_orientation(
        &self,
        orientation: Option<Rotation>,
    ) -> Result<Option<Rotation>, ErrorResponse> {
        let Some(orientation) = orientation else {
            return Ok(None);
        };
        self.check_used(SYS_FLIGHT_V1)?;
        let exact = orientation.normalized();
        exact
            .map(Some)
            .ok_or_else(|| refused("a rotation has a length of 1"))
    }

    /// Where a place is on the map, so that distances work between buildings.
    fn on_map(&self, place: &Transform) -> Vec3 {
        let on_map = &self.config.scene.collision;
        let on_map = on_map.on_map(place.cell_id, position(place));
        on_map.unwrap_or(position(place))
    }

    /// Metres between two places. `None` if one of them is not in the scene.
    pub fn distance_between(&self, from: &Transform, to: &Transform) -> Option<f32> {
        let scene = &self.config.scene.collision;
        let on_map = |place: &Transform| scene.on_map(place.cell_id, position(place));
        Some(on_map(from)?.distance_3d(on_map(to)?))
    }

    pub(super) fn distance(&self, place: &Transform, visit: &Visit) -> f32 {
        let visitor = movement::transform(&visit.state);
        self.on_map(place).distance_3d(self.on_map(&visitor))
    }

    fn check_look(&self, entity: &SceneEntity) -> Result<(), ErrorResponse> {
        check_path("the template", &entity.template_path)?;
        check_labels(&entity.name, &entity.use_label)?;
        let packs = &self.config.requirements.asset_packs;
        let pack = &entity.asset_pack_id;
        if !packs.iter().any(|known| known.id.as_str() == pack) {
            return Err(refused(format!(
                "the space does not use the asset pack `{pack}`"
            )));
        }
        Ok(())
    }

    /// The objects that the scene started with, by the ids of their entities.
    pub fn scene_objects(&self) -> impl Iterator<Item = (u64, &SceneObject)> {
        (1..).zip(&self.config.scene.objects)
    }

    /// The scene as it began, with everything solid where it is now.
    pub fn scene(&self) -> &Scene {
        &self.config.scene
    }

    /// Where visitors arrive.
    pub fn spawn(&self) -> Transform {
        movement::transform(&self.spawn)
    }

    /// Puts an entity into the scene and shows it to every visitor. Its `entity_id` is chosen here.
    pub fn show_entity(
        &mut self,
        mut entity: SceneEntity,
        use_range: Option<f32>,
    ) -> Result<(u64, Vec<Delivery>), ErrorResponse> {
        self.check_scene()?;
        self.check_look(&entity)?;
        use_range.map_or(Ok(()), check_use_range)?;
        self.check_place(&entity.transform.unwrap_or_default())?;
        entity.orientation = self.check_orientation(entity.orientation)?;
        entity.entity_id = insert_entity(
            &self.config.space_id,
            self.policy.module_budgets,
            &self.visits,
            &mut self.entities,
            &mut self.next_entity_id,
            entity.clone(),
        )?
        .entity_id;
        self.use_ranges
            .extend(use_range.map(|range| (entity.entity_id, range)));
        Ok((entity.entity_id, self.tell_shown(&entity)))
    }

    fn tell_shown(&self, entity: &SceneEntity) -> Vec<Delivery> {
        self.tell_loaded(|recipient_visit_ids| {
            SceneFrame::Shown(SceneEntityShown {
                recipient_visit_ids,
                entity: Some(entity.clone()),
            })
        })
    }

    /// The entity with this id, if `owner` put it into the scene or it is part of the scene, which
    /// belongs to everyone who has a say in the space.
    fn own_entity(&mut self, owner: &str, id: u64) -> Result<&mut SceneEntity, ErrorResponse> {
        self.entities
            .get_mut(&id)
            .filter(|entity| entity.module_id == owner || entity.module_id == SYS_SCENE_V1)
            .ok_or_else(|| refused(format!("`{owner}` has no entity {id}")))
    }

    /// Changes how an entity looks or what it is called. It keeps its id and its place, and stops
    /// visitors as before.
    pub fn change_entity(
        &mut self,
        owner: &str,
        entity_id: u64,
        change: EntityChange,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        let mut entity = self.own_entity(owner, entity_id)?.clone();
        let EntityChange {
            template_path,
            asset_pack_id,
            name,
            use_label,
            use_range,
        } = change;
        use_range.map_or(Ok(()), check_use_range)?;
        for (field, value) in [
            (&mut entity.template_path, template_path),
            (&mut entity.asset_pack_id, asset_pack_id),
            (&mut entity.name, name),
            (&mut entity.use_label, use_label),
        ] {
            if let Some(value) = value {
                *field = value;
            }
        }
        self.check_look(&entity)?;
        let deliveries = self.tell_shown(&entity);
        self.entities.insert(entity_id, entity);
        if let Some(range) = use_range {
            self.use_ranges.insert(entity_id, range);
        }
        self.settle_solids();
        Ok(deliveries)
    }

    /// Puts an entity elsewhere, turned by more than the yaw if there is an `orientation`. If it is solid, it stops visitors at its new place from now on,
    /// although at a `speed` above 0 clients show it on the way there.
    pub fn move_entity(
        &mut self,
        owner: &str,
        entity_id: u64,
        transform: Transform,
        orientation: Option<Rotation>,
        speed: f32,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_place(&transform)?;
        let orientation = self.check_orientation(orientation)?;
        let fastest = if self.is_for_flight() {
            // Whatever ships can do.
            self.top_speed().max(MAX_ENTITY_SPEED)
        } else {
            MAX_ENTITY_SPEED
        };
        if !(0.0..=fastest).contains(&speed) {
            return Err(refused(format!(
                "a speed is between 0 and {fastest} metres per second"
            )));
        }
        let entity = self.own_entity(owner, entity_id)?;
        entity.transform = Some(transform);
        entity.orientation = orientation;
        self.settle_solids();
        Ok(self.tell_loaded(|recipient_visit_ids| {
            SceneFrame::Moved(SceneEntityMoved {
                recipient_visit_ids,
                entity_id,
                transform: Some(transform),
                speed,
                orientation,
            })
        }))
    }

    pub fn hide_entity(
        &mut self,
        owner: &str,
        entity_id: u64,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.own_entity(owner, entity_id)?;
        self.entities.remove(&entity_id);
        self.settle_solids();
        Ok(self.tell_loaded(|recipient_visit_ids| {
            SceneFrame::Removed(SceneEntityRemoved {
                recipient_visit_ids,
                entity_id,
            })
        }))
    }

    /// Shows a performance to `audience`, or to everyone within spatial chat range of it. One that
    /// has no place reaches everyone.
    pub fn perform(
        &self,
        mut performance: ScenePerformance,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_scene()?;
        check_path("the sound", &performance.sound)?;
        check_path("the effect", &performance.effect)?;
        check_path("the animation", &performance.animation)?;
        check_text("the speech", &performance.speech, MAX_SPEECH_CHARS)?;
        if performance.entity_id == 0 && !performance.speech.is_empty() {
            return Err(refused("only entities can be made to speak"));
        }
        let actor = match (performance.entity_id, performance.visit_id) {
            (0, 0) => None,
            (0, id) => Some(Subject::Visit(id)),
            (id, _) => Some(Subject::Entity(id)),
        };
        if actor.is_none() && !performance.animation.is_empty() {
            return Err(refused("an animation needs someone who performs it"));
        }
        if actor.is_none() && performance.transform.is_none() && !performance.effect.is_empty() {
            return Err(refused("an effect needs a place"));
        }
        if let Some(place) = &performance.transform {
            self.check_place(place)?;
        }
        let place = match actor {
            Some(actor) => {
                performance.transform = None;
                Some(self.place_of(actor)?)
            }
            None => performance.transform,
        };
        let range = self.sight();
        let recipients = self.present(audience, |visit| {
            visit.supports(SYS_SCENE_V1)
                && (audience.is_some()
                    || place.is_none_or(|place| self.distance(&place, visit) <= range))
        });
        Ok(self.deliver(recipients, |recipient_visit_ids| {
            SceneFrame::Performance(ScenePerformance {
                recipient_visit_ids,
                ..performance.clone()
            })
        }))
    }

    /// Shows a text that nobody says to `audience`, or to everyone.
    pub fn notice(
        &self,
        text: &str,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_scene()?;
        check_text("the notice", text, MAX_NOTICE_CHARS)?;
        let recipients = self.present(audience, |visit| visit.supports(SYS_SCENE_V1));
        Ok(self.deliver(recipients, |recipient_visit_ids| {
            SceneFrame::Notice(SceneNotice {
                recipient_visit_ids,
                text: text.to_owned(),
            })
        }))
    }

    /// Handles a frame that the Shared Core itself understands. `None` if it is for a module.
    pub(super) fn core_frame(
        &mut self,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Option<Result<Vec<Delivery>, ErrorResponse>> {
        let nothing = |handled: Result<(), ErrorResponse>| handled.map(|()| Vec::new());
        match frame.module_id.as_str() {
            SceneFrame::MODULE_ID => Some(self.scene_frame(visit_id, frame)),
            GalaxyEvent::MODULE_ID => Some(nothing(self.galaxy_event(visit_id, frame))),
            HookFrame::MODULE_ID => Some(self.hook_frame(visit_id, frame)),
            FlightFrame::MODULE_ID => Some(self.flight_frame(visit_id, frame)),
            DisplayFrame::MODULE_ID => Some(Err(refused("only the Shared Core shows gameplay"))),
            _ => None,
        }
    }

    fn scene_frame(
        &mut self,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_SCENE_V1)?;
        let Some(Ok(SceneFrame::Used(used))) = SceneFrame::decode(frame) else {
            return Err(refused("an Origin Adapter may not send this scene message"));
        };
        // Clients offer the use to whoever only watches as well. It does nothing for them.
        let visit = self.visits.get(&visit_id).filter(|visit| visit.is_active());
        if visit.is_some_and(|visit| visit.role == Role::Spectator) {
            return Ok(Vec::new());
        }
        self.check_takes_part(visit_id, SYS_SCENE_V1)?;
        let entity = self.entities.get(&used.entity_id);
        let Some(entity) = entity.filter(|entity| !entity.use_label.is_empty()) else {
            // It can have been removed while the visitor chose it.
            return Ok(Vec::new());
        };
        let place = entity.transform.unwrap_or_default();
        let range = self.use_ranges.get(&used.entity_id);
        let range = range.copied().unwrap_or(USE_RANGE);
        if self.distance(&place, &self.visits[&visit_id]) > range {
            return self.notice(TOO_FAR, Some(&[visit_id]));
        }
        self.record(|| SpaceEvent {
            entity_id: Some(used.entity_id),
            ..SpaceEvent::of_visitor(SpaceEvent::OBJECT_USED, visit_id, Value::Null)
        });
        Ok(Vec::new())
    }

    fn galaxy_event(&mut self, visit_id: u64, frame: &ModuleFrame) -> Result<(), ErrorResponse> {
        self.check_takes_part(visit_id, SYS_EVENTS_V1)?;
        let event = match GalaxyEvent::decode_frame(frame) {
            Some(Ok(event)) => event,
            _ => return Err(refused("the GalaxyEvent is malformed")),
        };
        let name = check_galaxy_name(&event.name)?;
        let data = json_object("the data of a GalaxyEvent", &event.data_json)?;
        self.record(|| SpaceEvent::of_visitor(name, visit_id, Value::Object(data)));
        Ok(())
    }

    /// Those of `audience` who are done loading, or everyone who is, by Origin Galaxy.
    pub(super) fn present(
        &self,
        audience: Option<&[u64]>,
        wanted: impl Fn(&Visit) -> bool,
    ) -> BTreeMap<&str, Vec<u64>> {
        let invited = |id: &u64| audience.is_none_or(|audience| audience.contains(id));
        self.recipients(|id, visit| visit.is_active() && invited(id) && wanted(visit))
    }

    pub(super) fn recipients(
        &self,
        wanted: impl Fn(&u64, &Visit) -> bool,
    ) -> BTreeMap<&str, Vec<u64>> {
        let mut by_galaxy: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
        for (id, visit) in self.visits.iter().filter(|(id, visit)| wanted(id, visit)) {
            let galaxy = visit.origin_galaxy_id.as_str();
            by_galaxy.entry(galaxy).or_default().push(*id);
        }
        by_galaxy
    }

    /// Tells every visitor of a change of the scene. Those who still load already got it as it was.
    fn tell_loaded(&self, frame: impl Fn(Vec<u64>) -> SceneFrame) -> Vec<Delivery> {
        self.deliver(
            self.recipients(|_, visit| visit.supports(SYS_SCENE_V1)),
            frame,
        )
    }

    /// Sends something to look at or listen to. It goes through the
    /// [firewall](crate::presentation::Firewall), whoever wants it shown. Clients of one galaxy that
    /// have the same get the same message.
    pub(super) fn deliver<P: Look>(
        &self,
        recipients: BTreeMap<&str, Vec<u64>>,
        frame: impl Fn(Vec<u64>) -> P,
    ) -> Vec<Delivery> {
        if self.is_rehearsing {
            return Vec::new();
        }
        let mut deliveries = Vec::new();
        for (galaxy, visits) in recipients {
            let mut by_kit: BTreeMap<&ClientKit, Vec<u64>> = BTreeMap::new();
            for id in visits {
                by_kit.entry(&self.visits[&id].kit).or_default().push(id);
            }
            deliveries.extend(by_kit.into_iter().filter_map(|(kit, visits)| {
                let about = visits[0];
                let frame = frame(visits.clone());
                let frame = self.firewall.screen(galaxy, kit, &visits, frame)?;
                Some(Delivery::new(galaxy, about, frame))
            }));
        }
        deliveries
    }
}

fn position(place: &Transform) -> Vec3 {
    Vec3::new(place.x, place.y, place.z)
}
