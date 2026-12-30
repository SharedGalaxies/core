//! How far a visitor may move, and the translation between protocol and collision types.

use std::time::Instant;

use sg_collision::{MoveState, RejectReason, SceneMetadata, Vec3, DEFAULT_SPEED_TOLERANCE};
use sg_proto::{MoveRejection, Transform};

/// The most unused travel time a visitor can bank.
///
/// It lets intents that the network bunched together through, and bounds how far a visitor who
/// stood still can jump at once.
const MAX_BANKED_SECS: f32 = 1.0;

/// The time a visitor has available for moving.
///
/// Time accrues with the clock and is spent by covering distance at top speed, so the speed cap
/// holds on average however intents are spaced. Judging each intent by the time since the previous
/// one would instead reject honest visitors whose intents arrive together.
#[derive(Clone, Copy, Debug)]
pub(crate) struct TravelTime {
    banked_secs: f32,
    updated_at: Instant,
}

impl TravelTime {
    /// A new visitor starts with a full bank, so the first move does not depend on how soon it comes.
    pub fn new(now: Instant) -> Self {
        Self {
            banked_secs: MAX_BANKED_SECS,
            updated_at: now,
        }
    }

    /// Accrues the time that passed and returns the total available.
    pub fn accrue(&mut self, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.updated_at);
        self.updated_at = self.updated_at.max(now);
        self.banked_secs = (self.banked_secs + elapsed.as_secs_f32()).min(MAX_BANKED_SECS);
        self.banked_secs
    }

    pub fn spend(&mut self, metres: f32, top_speed: f32) {
        self.banked_secs = (self.banked_secs - metres / top_speed).max(0.0);
    }
}

/// The fastest pace the collision validator accepts, in metres per second.
pub(crate) fn top_speed(scene: &SceneMetadata) -> f32 {
    scene.max_run_speed * DEFAULT_SPEED_TOLERANCE
}

/// The speed to show others, given what the sender claims. It only drives animation, but must be a
/// number that JSON connections can be sent.
pub(crate) fn displayed_speed(claimed: f32, top_speed: f32) -> f32 {
    if claimed.is_nan() {
        0.0
    } else {
        claimed.clamp(0.0, top_speed)
    }
}

pub(crate) fn transform(state: &MoveState) -> Transform {
    Transform {
        cell_id: state.cell_id,
        x: state.position.x,
        y: state.position.y,
        z: state.position.z,
        yaw: state.yaw,
    }
}

pub(crate) fn collision_intent(target: &Transform) -> sg_collision::MoveIntent {
    sg_collision::MoveIntent {
        cell_id: Some(target.cell_id),
        position: Vec3::new(target.x, target.y, target.z),
        yaw: target.yaw,
    }
}

pub(crate) fn rejection(reason: RejectReason) -> MoveRejection {
    match reason {
        RejectReason::SpeedExceeded => MoveRejection::TooFast,
        RejectReason::OutOfFloor | RejectReason::StepHeightExceeded => MoveRejection::OffFloor,
        RejectReason::WallCollision
        | RejectReason::InvalidPortalTransition
        | RejectReason::UnknownCell
        | RejectReason::NonFiniteCoordinates
        | RejectReason::InvalidDeltaTime => MoveRejection::Blocked,
    }
}
