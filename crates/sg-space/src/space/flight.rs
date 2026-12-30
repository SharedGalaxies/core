//! Visitors who fly, `sg.shared.capability.flight.v1`: where their ships are and how they are
//! turned, and what they fire. The space keeps ships within the speed and the edges of the scene,
//! and passes shots on once. It does not know of hits.

use serde_json::{Map, Value};
use sg_modules::SYS_FLIGHT_V1;
use sg_proto::{
    FlightCorrection, FlightFrame, FlightIntent, FlightPose, FlightState, Rotation, ShipLook,
    ShotIntent, ShotShown, Vector3,
};

use super::gameplay::{check_id, Subject};
use super::scene::{check_labels, check_path, json_object, refused, visitor_gone};
use super::*;

/// How far from the middle of a ship a shot can start, in metres, besides how far the ship flies in
/// [`SHOT_DELAY`].
const MUZZLE_REACH: f32 = 100.0;
/// How long a shot can have been on its way here since the ship was last heard of.
const SHOT_DELAY: f32 = 0.5;

/// How a visitor flies, apart from the position.
#[derive(Clone, Debug)]
pub(super) struct Flight {
    rotation: Rotation,
    velocity: Vector3,
    throttle: f32,
    ship: Option<ShipLook>,
    /// Counts the corrections. What the visitor did before the last one no longer matters.
    placement: u32,
    last_shot: u64,
}

impl Flight {
    pub fn starting(yaw: f32) -> Self {
        Self {
            rotation: Rotation::from_angles(yaw, 0.0, 0.0),
            velocity: Vector3::ZERO,
            throttle: 0.0,
            ship: None,
            placement: 0,
            last_shot: 0,
        }
    }
}

/// How a visitor's ship flies right now.
#[derive(Clone, Debug, PartialEq)]
pub struct FlightPresence {
    pub pose: FlightPose,
    /// Unknown until the visitor's galaxy has said it.
    pub ship: Option<ShipLook>,
}

/// A shot that scripts show, without who fires.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Shot {
    pub weapon: String,
    pub mount: u32,
    pub origin: Vector3,
    pub direction: Vector3,
}

/// The pose with an exact rotation, a velocity within `top_speed` and a throttle that exists. An error
/// if it is not a pose at all.
fn checked_pose(pose: &FlightPose, top_speed: f32) -> Result<FlightPose, ErrorResponse> {
    let position = pose.position.unwrap_or_default();
    let velocity = pose.velocity.unwrap_or_default();
    // The speed can be beyond an `f32` although each part of the velocity is not.
    let speed = velocity.length();
    let finite = position.is_finite() && speed.is_finite() && pose.throttle.is_finite();
    let rotation = pose.rotation.and_then(Rotation::normalized);
    let (true, Some(rotation)) = (finite, rotation) else {
        return Err(refused(
            "a pose needs finite numbers and a rotation of length 1",
        ));
    };
    // It only says where the ship is headed. How far it really gets is checked with its position.
    let velocity = match velocity.normalized() {
        Some(Vector3 { x, y, z }) if speed > top_speed => {
            Vector3::new(x * top_speed, y * top_speed, z * top_speed)
        }
        _ => velocity,
    };
    Ok(FlightPose {
        position: Some(position),
        rotation: Some(rotation),
        velocity: Some(velocity),
        throttle: pose.throttle.clamp(-1.0, 1.0),
    })
}

fn check_ship(ship: &ShipLook) -> Result<(), ErrorResponse> {
    if ship.template_path.is_empty() {
        return Err(refused("a ship needs a template"));
    }
    check_path("the template of the ship", &ship.template_path)?;
    check_path("the asset pack of the ship", &ship.asset_pack_id)?;
    check_labels(&ship.name, "")
}

/// The data of `visitor.fly` and `visitor.flew`.
fn flight_data(pose: &FlightPose) -> Value {
    let place = pose.flattened();
    let rotation = pose.rotation.unwrap_or(Rotation::NONE);
    let velocity = pose.velocity.unwrap_or_default();
    serde_json::json!({
        "x": place.x,
        "y": place.y,
        "z": place.z,
        "yaw": place.yaw,
        "qx": rotation.x,
        "qy": rotation.y,
        "qz": rotation.z,
        "qw": rotation.w,
        "vx": velocity.x,
        "vy": velocity.y,
        "vz": velocity.z,
        "speed": velocity.length(),
        "throttle": pose.throttle,
    })
}

fn collision_place(position: Vector3) -> Vec3 {
    Vec3::new(position.x, position.y, position.z)
}

impl Visit {
    pub(super) fn is_flying(&self) -> bool {
        self.flight.is_some()
    }

    fn pose(&self) -> Option<FlightPose> {
        let flight = self.flight.as_ref()?;
        let Vec3 { x, y, z } = self.state.position;
        Some(FlightPose {
            position: Some(Vector3::new(x, y, z)),
            rotation: Some(flight.rotation),
            velocity: Some(flight.velocity),
            throttle: flight.throttle,
        })
    }

    /// Takes over a pose that has been checked, at the place where the scene has it.
    fn take_pose(&mut self, pose: &FlightPose, position: Vec3) {
        let Some(flight) = &mut self.flight else {
            return;
        };
        flight.rotation = pose.rotation.unwrap_or(Rotation::NONE);
        flight.velocity = pose.velocity.unwrap_or_default();
        flight.throttle = pose.throttle;
        self.state = MoveState {
            cell_id: 0,
            position,
            yaw: flight.rotation.yaw(),
        };
    }

    /// Tells the visitor's galaxy where the ship is, whatever it said before.
    fn correct_flight(
        &mut self,
        visit_id: u64,
        client_seq: u64,
        reason: MoveRejection,
    ) -> Option<Delivery> {
        let pose = self.pose()?;
        let flight = self.flight.as_mut()?;
        flight.placement = flight.placement.wrapping_add(1).max(1);
        let correction = FlightFrame::FlightCorrection(FlightCorrection {
            client_seq,
            placement: flight.placement,
            pose: Some(pose),
            reason: reason.into(),
        });
        Some(Delivery::new(&self.origin_galaxy_id, visit_id, correction))
    }
}

impl Space {
    /// Whether visitors with `sg.shared.capability.flight.v1` fly here.
    pub(super) fn is_for_flight(&self) -> bool {
        matches!(self.config.scene.collision.outside, Outside::Space(_))
    }

    /// How far away someone sees what is shown at a place, in metres. Among ships, a room's worth of
    /// distance is nothing, and whoever sees all of them sees that as well.
    pub(super) fn sight(&self) -> f32 {
        match self.is_for_flight() {
            true => f32::INFINITY,
            false => self.config.spatial_chat_range,
        }
    }

    /// The fastest that a ship gets anywhere, in metres per second.
    pub(super) fn top_speed(&self) -> f32 {
        movement::top_speed(&self.config.scene.collision.metadata)
    }

    /// How a visitor who is done loading flies. `None` for one who does not.
    pub fn flight(&self, visit_id: u64) -> Option<FlightPresence> {
        let visit = self.visits.get(&visit_id).filter(|v| v.is_active())?;
        Some(FlightPresence {
            pose: visit.pose()?,
            ship: visit.flight.as_ref()?.ship.clone(),
        })
    }

    pub(super) fn flight_frame(
        &mut self,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        match FlightFrame::decode(frame) {
            Some(Ok(FlightFrame::FlightIntent(intent))) => self.fly(visit_id, intent, false),
            Some(Ok(FlightFrame::ShotIntent(shot))) => self.fire(visit_id, shot),
            Some(Ok(_)) => Err(refused(
                "an Origin Adapter may not send this flight message",
            )),
            _ => Err(refused("the message about flight is malformed")),
        }
    }

    /// Carries out a flight that scripts changed, and puts the visitor's ship to where they want it.
    /// `None` for a frame that is no flight.
    pub fn redirect_flight(
        &mut self,
        origin_galaxy_id: &str,
        visit_id: u64,
        frame: &ModuleFrame,
    ) -> Option<Result<Vec<Delivery>, ErrorResponse>> {
        let Some(Ok(FlightFrame::FlightIntent(intent))) = FlightFrame::decode(frame) else {
            return None;
        };
        let own = active_own_visit(&mut self.visits, origin_galaxy_id, visit_id).map(drop);
        Some(own.and_then(|()| self.fly(visit_id, intent, true)))
    }

    /// The visit, if it is done loading and flies, and `placement` is not from before it was last put
    /// somewhere.
    fn flying(&self, visit_id: u64, placement: u32) -> Result<Option<&Visit>, ErrorResponse> {
        self.check_used(SYS_FLIGHT_V1)?;
        let visit = &self.visits[&visit_id];
        let Some(flight) = &visit.flight else {
            return Err(self.not_supported(visit_id, SYS_FLIGHT_V1));
        };
        if placement > flight.placement {
            return Err(refused("the `placement` is from no FlightCorrection"));
        }
        let is_current = visit.is_active() && placement == flight.placement;
        Ok(is_current.then_some(visit))
    }

    fn fly(
        &mut self,
        visit_id: u64,
        intent: FlightIntent,
        redirected: bool,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        if self.flying(visit_id, intent.placement)?.is_none() {
            return Ok(Vec::new());
        }
        let now = self.clock.unwrap_or_else(Instant::now);
        let top_speed = self.top_speed();
        let pose = intent
            .pose
            .ok_or_else(|| refused("a FlightIntent needs a pose"))?;
        let pose = checked_pose(&pose, top_speed)?;
        intent.ship.as_ref().map_or(Ok(()), check_ship)?;

        let collision = &self.config.scene.collision;
        let visit = self.visits.get_mut(&visit_id);
        let visit = visit.ok_or_else(|| unknown_visit(visit_id))?;
        let target = sg_collision::MoveIntent {
            cell_id: Some(0),
            position: collision_place(pose.position.unwrap_or_default()),
            yaw: 0.0,
        };
        let budget = visit.travel_time.accrue(now);
        let position = match collision.validate_move(&visit.state, &target, budget) {
            MoveVerdict::Accepted { position, .. } => position,
            MoveVerdict::Rejected { reason, .. } => {
                tracing::debug!(visit_id, ?reason, "flight rejected");
                let reason = movement::rejection(reason);
                let correction = visit.correct_flight(visit_id, intent.client_seq, reason);
                return Ok(correction.into_iter().collect());
            }
        };
        let metres = visit.state.position.distance_3d(position);
        visit.travel_time.spend(metres, top_speed);
        visit.take_pose(&pose, position);
        let flight = visit.flight.as_mut();
        let changed = intent.ship.filter(|ship| {
            let known = flight.as_ref().and_then(|flight| flight.ship.as_ref());
            known != Some(ship)
        });
        if let (Some(flight), Some(ship)) = (flight, &changed) {
            flight.ship = Some(ship.clone());
        }
        let mut deliveries = Vec::new();
        if redirected {
            let reason = MoveRejection::Blocked;
            deliveries.extend(visit.correct_flight(visit_id, intent.client_seq, reason));
        }
        deliveries.extend(self.tell_flight(visit_id, changed, false));
        deliveries.extend(self.catch_up_on_postures(visit_id));
        self.record(|| {
            SpaceEvent::of_visitor(SpaceEvent::VISITOR_FLEW, visit_id, flight_data(&pose))
        });
        Ok(deliveries)
    }

    /// Shows a flying visitor to the others: as a ship to those who fly, and to the rest as someone who
    /// is there.
    fn tell_flight(&self, visit_id: u64, ship: Option<ShipLook>, jumped: bool) -> Vec<Delivery> {
        let Some(pose) = self.visits.get(&visit_id).and_then(Visit::pose) else {
            return Vec::new();
        };
        let ships =
            self.recipients(|id, visit| *id != visit_id && visit.is_active() && visit.is_flying());
        let mut deliveries = Vec::new();
        for (galaxy, recipient_visit_ids) in ships {
            let state = FlightFrame::FlightState(FlightState {
                recipient_visit_ids,
                visit_id,
                pose: Some(pose),
                ship: ship.clone(),
                jumped,
            });
            deliveries.push(Delivery::new(galaxy, visit_id, state));
        }
        let shown = VisitorTransform {
            transform: Some(pose.flattened()),
            speed: pose.velocity.unwrap_or_default().length(),
            ack_seq: 0,
        };
        deliveries.extend(self.broadcast_to(visit_id, shown.into(), |visit| !visit.is_flying()));
        deliveries
    }

    /// Shows a visitor who has just loaded the ships of the others, and the others that the visitor
    /// flies.
    pub(super) fn catch_up_on_flight(&self, visit_id: u64) -> Vec<Delivery> {
        let newcomer = &self.visits[&visit_id];
        if !newcomer.is_flying() {
            return Vec::new();
        }
        let others = self
            .visits
            .iter()
            .filter(|(id, visit)| **id != visit_id && visit.is_active() && visit.is_flying());
        let states = others.map(|(id, visit)| {
            let state = FlightFrame::FlightState(FlightState {
                recipient_visit_ids: vec![visit_id],
                visit_id: *id,
                pose: visit.pose(),
                ship: visit.flight.as_ref().and_then(|flight| flight.ship.clone()),
                jumped: true,
            });
            Delivery::new(&newcomer.origin_galaxy_id, *id, state)
        });
        let mut deliveries: Vec<Delivery> = states.collect();
        deliveries.extend(self.tell_flight(visit_id, None, true));
        deliveries
    }

    /// Puts a visitor's ship somewhere, as scripts want it.
    pub fn place_flight(
        &mut self,
        visit_id: u64,
        pose: FlightPose,
        now: Instant,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_FLIGHT_V1)?;
        let pose = checked_pose(&pose, self.top_speed())?;
        let position = collision_place(pose.position.unwrap_or_default());
        let placed = self.config.scene.collision.stand(0, position);
        let position = placed.map_err(|e| refused(format!("no ship can be there: {e}")))?;
        let visit = self.visits.get_mut(&visit_id).filter(|v| v.is_active());
        let visit = visit.ok_or_else(visitor_gone)?;
        if !visit.is_flying() {
            return Err(self.not_supported(visit_id, SYS_FLIGHT_V1));
        }
        visit.take_pose(&pose, position);
        visit.travel_time = TravelTime::new(now);
        let correction = visit.correct_flight(visit_id, 0, MoveRejection::Unspecified);
        let mut deliveries: Vec<Delivery> = correction.into_iter().collect();
        deliveries.extend(self.tell_flight(visit_id, None, true));
        deliveries.extend(self.catch_up_on_postures(visit_id));
        Ok(deliveries)
    }

    /// The question that a frame about flight raises. `None` for one that comes to nothing anyway.
    pub(super) fn flight_question(&self, visit_id: u64, frame: FlightFrame) -> Option<SpaceEvent> {
        match frame {
            FlightFrame::FlightIntent(intent) => {
                self.flying(visit_id, intent.placement).ok()??;
                let pose = checked_pose(&intent.pose?, self.top_speed()).ok()?;
                let data = flight_data(&pose);
                let question = SpaceEvent::VISITOR_FLY;
                Some(SpaceEvent::of_visitor(question, visit_id, data))
            }
            FlightFrame::ShotIntent(shot) => {
                let (event, _) = self.checked_shot(visit_id, &shot).ok()??;
                Some(SpaceEvent {
                    name: SpaceEvent::FLIGHT_FIRE.to_owned(),
                    ..event
                })
            }
            _ => None,
        }
    }

    /// Answers a flight that scripts said no to. Nobody hears of a shot, which its own pilot may have
    /// seen already.
    pub(super) fn refuse_flight(&mut self, visit_id: u64, frame: FlightFrame) -> Vec<Delivery> {
        let refused = match frame {
            FlightFrame::FlightIntent(intent)
                if matches!(self.flying(visit_id, intent.placement), Ok(Some(_))) =>
            {
                let visit = self.visits.get_mut(&visit_id);
                let reason = MoveRejection::Blocked;
                visit.and_then(|visit| visit.correct_flight(visit_id, intent.client_seq, reason))
            }
            FlightFrame::ShotIntent(shot) => {
                self.count_shot(visit_id, shot.shot_seq);
                None
            }
            _ => None,
        };
        refused.into_iter().collect()
    }

    fn count_shot(&mut self, visit_id: u64, shot_seq: u64) {
        let visit = self.visits.get_mut(&visit_id);
        if let Some(flight) = visit.and_then(|visit| visit.flight.as_mut()) {
            flight.last_shot = flight.last_shot.max(shot_seq);
        }
    }

    /// The event of a shot and how others see it. `None` for one that has been reported already.
    fn checked_shot(
        &self,
        visit_id: u64,
        shot: &ShotIntent,
    ) -> Result<Option<(SpaceEvent, ShotShown)>, ErrorResponse> {
        let visit = self.check_takes_part(visit_id, SYS_FLIGHT_V1)?;
        let (Some(flight), Some(pose)) = (&visit.flight, visit.pose()) else {
            return Err(self.not_supported(visit_id, SYS_FLIGHT_V1));
        };
        if shot.shot_seq == 0 {
            return Err(refused("a ShotIntent needs a `shot_seq`"));
        }
        if shot.shot_seq <= flight.last_shot {
            return Ok(None);
        }
        check_id("the weapon", &shot.weapon)?;
        let extra = json_object("the data of a shot", &shot.data_json)?;
        let origin = shot.origin.filter(|origin| origin.is_finite());
        let direction = shot.direction.and_then(Vector3::normalized);
        let (Some(origin), Some(direction)) = (origin, direction) else {
            return Err(refused("a shot needs an `origin` and a `direction`"));
        };
        let ship = collision_place(pose.position.unwrap_or_default());
        let reach = MUZZLE_REACH + SHOT_DELAY * self.top_speed();
        if ship.distance_3d(collision_place(origin)) > reach {
            return Err(refused("the shot starts too far from the ship"));
        }
        // A target that is not here is none.
        let target = Some(shot.target_visit_id).filter(|id| self.presence(*id).is_some());
        let entity = Some(shot.target_entity_id).filter(|id| self.entities.contains_key(id));

        let mut data = Map::new();
        data.insert("shot".into(), shot.shot_seq.to_string().into());
        data.insert("weapon".into(), shot.weapon.clone().into());
        data.insert("mount".into(), shot.mount.into());
        for (axis, at, to) in [
            ("x", origin.x, direction.x),
            ("y", origin.y, direction.y),
            ("z", origin.z, direction.z),
        ] {
            data.insert(axis.into(), at.into());
            data.insert(format!("d{axis}"), to.into());
        }
        data.insert("data".into(), Value::Object(extra));
        if let Some(target) = target {
            data.insert("target".into(), target.to_string().into());
        }
        let event = SpaceEvent {
            entity_id: entity,
            ..SpaceEvent::of_visitor(SpaceEvent::FLIGHT_FIRED, visit_id, Value::Object(data))
        };
        let shown = ShotShown {
            recipient_visit_ids: Vec::new(),
            visit_id,
            entity_id: 0,
            weapon: shot.weapon.clone(),
            mount: shot.mount,
            origin: Some(origin),
            direction: Some(direction),
            target_visit_id: target.unwrap_or(0),
            target_entity_id: entity.unwrap_or(0),
        };
        Ok(Some((event, shown)))
    }

    fn fire(&mut self, visit_id: u64, shot: ShotIntent) -> Result<Vec<Delivery>, ErrorResponse> {
        let Some((event, shown)) = self.checked_shot(visit_id, &shot)? else {
            return Ok(Vec::new());
        };
        self.count_shot(visit_id, shot.shot_seq);
        self.record(|| event);
        let recipients = self.present(None, Visit::is_flying);
        Ok(self.tell_shot(recipients, visit_id, &shown))
    }

    /// Shows a shot that scripts make up to `audience`, or to everyone who flies.
    pub fn show_shot(
        &self,
        shooter: Subject,
        target: Option<Subject>,
        shot: Shot,
        audience: Option<&[u64]>,
    ) -> Result<Vec<Delivery>, ErrorResponse> {
        self.check_used(SYS_FLIGHT_V1)?;
        check_id("the weapon", &shot.weapon)?;
        let Some(direction) = shot.direction.normalized() else {
            return Err(refused("a shot needs a direction"));
        };
        if !shot.origin.is_finite() {
            return Err(refused("a shot starts at finite coordinates"));
        }
        self.place_of(shooter)?;
        target.map_or(Ok(()), |target| self.place_of(target).map(drop))?;
        let (visit_id, entity_id) = Subject::ids(Some(shooter));
        let (target_visit_id, target_entity_id) = Subject::ids(target);
        let shown = ShotShown {
            recipient_visit_ids: Vec::new(),
            visit_id,
            entity_id,
            weapon: shot.weapon,
            mount: shot.mount,
            origin: Some(shot.origin),
            direction: Some(direction),
            target_visit_id,
            target_entity_id,
        };
        let has_shooter = |visit: &Visit| visit.is_flying() && self.shows_to(shooter, visit);
        let recipients = self.present(audience, has_shooter);
        Ok(self.tell_shot(recipients, 0, &shown))
    }

    /// Tells everyone but `shooter`, whose own client shows the shot already. Whoever is not shown the
    /// object that it is aimed at sees a shot at nothing in particular.
    fn tell_shot(
        &self,
        recipients: BTreeMap<&str, Vec<u64>>,
        shooter: u64,
        shot: &ShotShown,
    ) -> Vec<Delivery> {
        let has_target =
            |id: &u64| shot.target_entity_id == 0 || self.shows_objects_to(&self.visits[id]);
        let tell = |to_those_with_target: bool, target_entity_id: u64| {
            let mut recipients = recipients.clone();
            recipients.retain(|_, visits| {
                visits.retain(|id| *id != shooter && has_target(id) == to_those_with_target);
                !visits.is_empty()
            });
            self.deliver(recipients, |recipient_visit_ids| {
                FlightFrame::ShotShown(ShotShown {
                    recipient_visit_ids,
                    target_entity_id,
                    ..shot.clone()
                })
            })
        };
        let mut deliveries = tell(true, shot.target_entity_id);
        deliveries.extend(tell(false, 0));
        deliveries
    }
}
