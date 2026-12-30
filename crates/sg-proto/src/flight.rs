//! Turning and moving in three dimensions, for `sg.shared.capability.flight.v1`.

use crate::{FlightPose, Rotation, Transform, Vector3};

/// How far the length of a [`Rotation`] may be from 1. Clients round each part to 8 bits.
const LENGTH_TOLERANCE: f32 = 0.05;

impl Vector3 {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    /// Infinite only if the length itself is beyond an `f32`.
    pub fn length(self) -> f32 {
        let [x, y, z] = [self.x, self.y, self.z].map(f64::from);
        (x * x + y * y + z * z).sqrt() as f32
    }

    /// The same direction with a length of 1. `None` if there is no direction in it.
    pub fn normalized(self) -> Option<Self> {
        let length = self.length();
        let has_direction = length.is_finite() && length > 1e-6;
        has_direction.then(|| Self::new(self.x / length, self.y / length, self.z / length))
    }
}

impl Rotation {
    /// Not turned at all. The default is no rotation.
    pub const NONE: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Turned first by `yaw`, then about its own axes by `pitch` and `roll`, in radians. As in the
    /// game's own tools, `yaw` turns to the right, `pitch` the nose down, and `roll` to the left.
    pub fn from_angles(yaw: f32, pitch: f32, roll: f32) -> Self {
        let about = |angle: f32| (angle / 2.0).sin_cos();
        let ((sy, cy), (sp, cp), (sr, cr)) = (about(yaw), about(pitch), about(roll));
        Self {
            x: cy * sp * cr + sy * cp * sr,
            y: sy * cp * cr - cy * sp * sr,
            z: cy * cp * sr - sy * sp * cr,
            w: cy * cp * cr + sy * sp * sr,
        }
    }

    /// The same rotation with a length of exactly 1. `None` if it is not one, or not even a number.
    pub fn normalized(self) -> Option<Self> {
        let Self { x, y, z, w } = self;
        let length = (x * x + y * y + z * z + w * w).sqrt();
        // Not a number is not within the tolerance either.
        let is_rotation = (length - 1.0).abs() <= LENGTH_TOLERANCE;
        is_rotation.then(|| Self {
            x: x / length,
            y: y / length,
            z: z / length,
            w: w / length,
        })
    }

    /// Where a direction of the ship points in the scene.
    pub fn turn(self, v: Vector3) -> Vector3 {
        let Self { x, y, z, w } = self;
        let cross = |a: Vector3, b: Vector3| {
            Vector3::new(
                a.y * b.z - a.z * b.y,
                a.z * b.x - a.x * b.z,
                a.x * b.y - a.y * b.x,
            )
        };
        let axis = Vector3::new(x, y, z);
        let once = cross(axis, v);
        let twice = cross(axis, once);
        Vector3::new(
            v.x + 2.0 * (w * once.x + twice.x),
            v.y + 2.0 * (w * once.y + twice.y),
            v.z + 2.0 * (w * once.z + twice.z),
        )
    }

    /// Where the nose points.
    pub fn ahead(self) -> Vector3 {
        self.turn(Vector3::new(0.0, 0.0, 1.0))
    }

    /// The direction on the map that the nose points in, for everyone who only knows that. 0 if it
    /// points straight up or down.
    pub fn yaw(self) -> f32 {
        let ahead = self.ahead();
        if ahead.x.hypot(ahead.z) < 1e-4 {
            return 0.0;
        }
        ahead.x.atan2(ahead.z)
    }
}

impl FlightPose {
    /// Standing still, turned only by a yaw.
    pub fn at_rest(position: Vector3, rotation: Rotation) -> Self {
        Self {
            position: Some(position),
            rotation: Some(rotation),
            velocity: Some(Vector3::ZERO),
            throttle: 0.0,
        }
    }

    /// All that somebody without `sg.shared.capability.flight.v1` can show of it.
    pub fn flattened(&self) -> Transform {
        let Vector3 { x, y, z } = self.position.unwrap_or_default();
        Transform {
            cell_id: 0,
            x,
            y,
            z,
            yaw: self.rotation.unwrap_or(Rotation::NONE).yaw(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_2, PI};

    use super::*;

    #[track_caller]
    fn assert_near(a: Vector3, b: [f32; 3]) {
        let off = Vector3::new(a.x - b[0], a.y - b[1], a.z - b[2]);
        assert!(off.length() < 1e-5, "{a:?} is not {b:?}");
    }

    #[test]
    fn angles_turn_a_ship_as_the_tools_of_the_game_do() {
        let up = Vector3::new(0.0, 1.0, 0.0);
        let right = Rotation::from_angles(FRAC_PI_2, 0.0, 0.0);
        assert_near(right.ahead(), [1.0, 0.0, 0.0]);
        let dive = Rotation::from_angles(0.0, FRAC_PI_2, 0.0);
        assert_near(dive.ahead(), [0.0, -1.0, 0.0]);
        assert_near(dive.turn(up), [0.0, 0.0, 1.0]);
        let banked = Rotation::from_angles(0.0, 0.0, FRAC_PI_2);
        assert_near(banked.ahead(), [0.0, 0.0, 1.0]);
        assert_near(banked.turn(up), [-1.0, 0.0, 0.0]);
        // The yaw comes first, and the others are about the axes of the ship.
        let all = Rotation::from_angles(FRAC_PI_2, FRAC_PI_2, FRAC_PI_2);
        assert_near(all.ahead(), [0.0, -1.0, 0.0]);
        assert_near(all.turn(up), [0.0, 0.0, 1.0]);
        assert_eq!(
            all.normalized().map(|r| (r.w - all.w).abs() < 1e-6),
            Some(true)
        );
    }

    #[test]
    fn only_a_length_near_one_makes_a_rotation() {
        let rounded = Rotation {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 126.0 / 127.0,
        };
        assert_eq!(rounded.normalized(), Some(Rotation::NONE));
        for w in [0.0, 0.5, 2.0, f32::NAN, f32::INFINITY] {
            assert_eq!(Rotation { w, ..rounded }.normalized(), None, "{w}");
        }
    }

    #[test]
    fn what_is_left_without_flight_is_a_yaw() {
        let yaw = 2.0;
        let rolled = Rotation::from_angles(yaw, 0.4, PI);
        assert!((rolled.yaw() - yaw).abs() < 1e-5);
        assert_eq!(Rotation::from_angles(1.0, -FRAC_PI_2, 0.0).yaw(), 0.0);
        let pose = FlightPose::at_rest(Vector3::new(1.0, -2.0, 3.0), rolled);
        let flat = pose.flattened();
        assert_eq!((flat.cell_id, flat.x, flat.y, flat.z), (0, 1.0, -2.0, 3.0));
    }
}
