use crate::{
    CellMesh, CollisionError, CollisionWorld, MoveIntent, MoveState, MoveVerdict, PortalEdge,
    RejectReason, SpawnPoint, Vec3,
};

/// Default multiplier applied to `SceneMetadata::max_run_speed` to accommodate network jitter.
pub const DEFAULT_SPEED_TOLERANCE: f32 = 1.15;

/// How far above or below the floor a spawn may be, in meters.
const SPAWN_HEIGHT_TOLERANCE: f32 = 0.1;

/// The step that a visitor must be able to take from a spawn, in meters.
const SPAWN_STEP: f32 = 0.1;
const SPAWN_STEP_DIRECTIONS: u8 = 16;

pub(crate) const ZERO_DIST_EPS: f32 = 1e-5;
pub(crate) const BARY_EPS: f64 = 1e-5;
pub(crate) const SEG_EPS: f64 = 1e-6;
const WALL_TOUCH_EPS: f64 = 1e-5;
const MAX_PORTAL_HOPS: usize = 4;

impl CollisionWorld {
    /// Checks that a spawn stands on the floor of its cell, and that a visitor can move from there.
    ///
    /// Any cell will do, including cell 0, which is the ground around a building.
    pub fn validate_spawn(&self, spawn: &SpawnPoint) -> Result<(), CollisionError> {
        let invalid = |reason: String| CollisionError::InvalidSpawn {
            name: spawn.name.clone(),
            reason,
        };
        if !spawn.pos.is_finite() || !spawn.yaw.is_finite() {
            return Err(invalid("position and yaw must be finite".into()));
        }
        let cell = self
            .cell(spawn.cell_id)
            .ok_or_else(|| invalid(format!("no cell {} with a floor", spawn.cell_id)))?;
        let Vec3 { x, y, z } = spawn.pos;
        let floors = cell.triangles.iter();
        let nearest = floors
            .filter_map(|tri| tri.sample_y(x, z, BARY_EPS))
            .min_by(|a, b| (a - y).abs().total_cmp(&(b - y).abs()))
            .ok_or_else(|| {
                invalid(format!(
                    "cell {} has no floor at x={x}, z={z}",
                    spawn.cell_id
                ))
            })?;
        if (nearest - y).abs() > SPAWN_HEIGHT_TOLERANCE {
            return Err(invalid(format!(
                "y={y} is not on the floor of cell {}, which is at y={nearest} there",
                spawn.cell_id
            )));
        }
        if touches_interior_wall(cell, (x as f64, z as f64)) {
            return Err(invalid(format!(
                "x={x}, z={z} is on an edge of the floor of cell {} that blocks every move",
                spawn.cell_id
            )));
        }
        if !self.can_step_from(cell, Vec3::new(x, nearest, z)) {
            return Err(invalid(format!(
                "walls block the way from x={x}, z={z} in cell {}",
                spawn.cell_id
            )));
        }
        Ok(())
    }

    /// Whether a visitor can take a step from `pos` in two directions next to each other.
    ///
    /// Rounding can put a point on an outer wall just behind it, on the floor but shut in. One
    /// direction is not enough, because steps right along the wall are possible even there.
    fn can_step_from(&self, cell: &CellMesh, pos: Vec3) -> bool {
        let can_step = |direction: u8| {
            let turn = f32::from(direction) / f32::from(SPAWN_STEP_DIRECTIONS);
            let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
            let end = Vec3::new(pos.x + SPAWN_STEP * cos, pos.y, pos.z + SPAWN_STEP * sin);
            let step_height = self.metadata.step_height;
            self.sweep_cells(cell, pos, end, None).is_ok_and(|cell| {
                sample_snapped_floor_y(cell, end.x, end.z, pos.y, end.y, step_height).is_ok()
            })
        };
        (0..SPAWN_STEP_DIRECTIONS).any(|direction| can_step(direction) && can_step(direction + 1))
    }

    /// Authoritatively validates a movement intent from `current` over `dt_secs`.
    ///
    /// Enforces finite coordinates, speed limits, 2D wall/obstacle sweep rejection,
    /// walkable floor-triangle containment, `step_height` limits with floor-height snapping,
    /// and valid portal transitions across adjacent cells.
    pub fn validate_move(
        &self,
        current: &MoveState,
        intent: &MoveIntent,
        dt_secs: f32,
    ) -> MoveVerdict {
        let reject = |reason: RejectReason| -> MoveVerdict {
            let (corrected_cell_id, corrected_position) = if current.position.is_finite() {
                (current.cell_id, current.position)
            } else if let Some(spawn) = self.default_spawn() {
                (spawn.cell_id, spawn.pos)
            } else {
                (current.cell_id, Vec3::ZERO)
            };
            MoveVerdict::Rejected {
                reason,
                corrected_cell_id,
                corrected_position,
            }
        };

        // 1. Finite coordinate and yaw checks
        if !current.position.is_finite()
            || !current.yaw.is_finite()
            || !intent.position.is_finite()
            || !intent.yaw.is_finite()
        {
            return reject(RejectReason::NonFiniteCoordinates);
        }

        // 2. Delta time sanity
        if !dt_secs.is_finite() || dt_secs < 0.0 {
            return reject(RejectReason::InvalidDeltaTime);
        }

        // 3. Verify cells exist
        let Some(start_cell) = self.cell(current.cell_id) else {
            return reject(RejectReason::UnknownCell);
        };
        if let Some(hint_cell_id) = intent.cell_id {
            if self.cell(hint_cell_id).is_none() {
                return reject(RejectReason::UnknownCell);
            }
        }

        let dist_xz = current.position.distance_xz(intent.position);

        // 4. Zero-distance turn-in-place (allowed even when dt_secs == 0.0)
        if dist_xz <= ZERO_DIST_EPS {
            let target_cell = match intent.cell_id {
                Some(hint) if hint != current.cell_id => {
                    let on_portal = start_cell.portals.iter().any(|p| {
                        p.target_cell_id == hint
                            && point_on_segment_2d(
                                (current.position.x as f64, current.position.z as f64),
                                (p.start.x as f64, p.start.z as f64),
                                (p.end.x as f64, p.end.z as f64),
                                1e-3,
                            )
                    });
                    if !on_portal {
                        return reject(RejectReason::InvalidPortalTransition);
                    }
                    match self.cell(hint) {
                        Some(c) => c,
                        None => return reject(RejectReason::UnknownCell),
                    }
                }
                _ => start_cell,
            };

            return match sample_snapped_floor_y(
                target_cell,
                current.position.x,
                current.position.z,
                current.position.y,
                intent.position.y,
                self.metadata.step_height,
            ) {
                Ok(snapped_y) => MoveVerdict::Accepted {
                    cell_id: target_cell.cell_id,
                    position: Vec3::new(current.position.x, snapped_y, current.position.z)
                        .normalize_zero(),
                    yaw: intent.yaw,
                },
                Err(reason) => reject(reason),
            };
        }

        // 5. Speed-cap validation
        if dt_secs <= 0.0 {
            return reject(RejectReason::SpeedExceeded);
        }
        let max_allowed_speed = self.metadata.max_run_speed * DEFAULT_SPEED_TOLERANCE;
        let speed = dist_xz / dt_secs;
        if !speed.is_finite() || speed > max_allowed_speed {
            return reject(RejectReason::SpeedExceeded);
        }

        // 6. Sweep 2D segment across portals and wall segments
        let final_cell = match self.sweep_cells(
            start_cell,
            current.position,
            intent.position,
            intent.cell_id,
        ) {
            Ok(cell) => cell,
            Err(reason) => return reject(reason),
        };

        // 7. Reject spoofed cell_id hints that neither match the starting cell nor resolved cell
        if let Some(hint) = intent.cell_id {
            if hint != final_cell.cell_id && hint != current.cell_id {
                return reject(RejectReason::InvalidPortalTransition);
            }
        }

        // 8. Destination floor containment & height snapping within step_height
        match sample_snapped_floor_y(
            final_cell,
            intent.position.x,
            intent.position.z,
            current.position.y,
            intent.position.y,
            self.metadata.step_height,
        ) {
            Ok(snapped_y) => MoveVerdict::Accepted {
                cell_id: final_cell.cell_id,
                position: Vec3::new(intent.position.x, snapped_y, intent.position.z)
                    .normalize_zero(),
                yaw: intent.yaw,
            },
            Err(reason) => reject(reason),
        }
    }

    fn sweep_cells<'a>(
        &'a self,
        start_cell: &'a CellMesh,
        start: Vec3,
        end: Vec3,
        intent_cell_hint: Option<u32>,
    ) -> Result<&'a CellMesh, RejectReason> {
        let mut cur_cell = start_cell;
        let mut cur_a = (start.x as f64, start.z as f64);
        let end_b = (end.x as f64, end.z as f64);
        let mut last_portal_id: Option<u32> = None;

        for _ in 0..=MAX_PORTAL_HOPS {
            let best_portal = find_earliest_portal_crossing(
                cur_cell,
                cur_a,
                end_b,
                last_portal_id,
                intent_cell_hint,
            );

            if let Some((t_hit, portal)) = best_portal {
                let hit_pt = (
                    cur_a.0 + t_hit * (end_b.0 - cur_a.0),
                    cur_a.1 + t_hit * (end_b.1 - cur_a.1),
                );

                // Ensure the portion of travel inside cur_cell before reaching the portal hits no wall.
                if t_hit > SEG_EPS && segment_hits_wall(cur_cell, cur_a, hit_pt) {
                    return Err(RejectReason::WallCollision);
                }

                let next_cell = self
                    .cell(portal.target_cell_id)
                    .ok_or(RejectReason::UnknownCell)?;

                cur_cell = next_cell;
                cur_a = hit_pt;
                last_portal_id = Some(portal.portal_id);

                if t_hit >= 1.0 - SEG_EPS {
                    return Ok(cur_cell);
                }
            } else {
                if segment_hits_wall(cur_cell, cur_a, end_b) {
                    return Err(RejectReason::WallCollision);
                }
                return Ok(cur_cell);
            }
        }

        Err(RejectReason::InvalidPortalTransition)
    }
}

pub(crate) fn find_earliest_portal_crossing<'a>(
    cell: &'a CellMesh,
    a: (f64, f64),
    b: (f64, f64),
    skip_portal_id: Option<u32>,
    intent_cell_hint: Option<u32>,
) -> Option<(f64, &'a PortalEdge)> {
    let dir = (b.0 - a.0, b.1 - a.1);
    let seg_len = dir.0.hypot(dir.1);
    if seg_len < 1e-9 {
        return None;
    }

    let mut best: Option<(f64, &'a PortalEdge)> = None;

    for portal in &cell.portals {
        if skip_portal_id == Some(portal.portal_id) {
            continue;
        }
        let p0 = (portal.start.x as f64, portal.start.z as f64);
        let p1 = (portal.end.x as f64, portal.end.z as f64);

        let Some((t, u)) = intersect_segments_2d(a, b, p0, p1) else {
            continue;
        };
        if !(-SEG_EPS..=1.0 + SEG_EPS).contains(&t) || !(-SEG_EPS..=1.0 + SEG_EPS).contains(&u) {
            continue;
        }
        let t_clamped = t.clamp(0.0, 1.0);

        let should_cross = if t_clamped > SEG_EPS && t_clamped < 1.0 - SEG_EPS {
            // Strictly crosses through the portal doorway segment.
            true
        } else if t_clamped <= SEG_EPS {
            // Starting right on the portal line: cross if stepping out of the current cell
            // or if the client explicitly requested the adjacent cell.
            let step_t = (1e-3 / seg_len).min(0.5);
            let probe = (a.0 + step_t * dir.0, a.1 + step_t * dir.1);
            !cell_contains_xz(cell, probe.0 as f32, probe.1 as f32)
                || intent_cell_hint == Some(portal.target_cell_id)
        } else {
            // Destination lands right on the portal threshold: stay in current cell unless hinted.
            intent_cell_hint == Some(portal.target_cell_id)
        };

        if should_cross {
            if best.is_none_or(|(best_t, _)| t_clamped < best_t) {
                best = Some((t_clamped, portal));
            }
        }
    }

    best
}

pub(crate) fn segment_hits_wall(cell: &CellMesh, a: (f64, f64), b: (f64, f64)) -> bool {
    let dir = (b.0 - a.0, b.1 - a.1);
    let seg_len = dir.0.hypot(dir.1);
    if seg_len < 1e-9 {
        return false;
    }
    let dt_probe = (1e-3 / seg_len).min(0.25);

    // Prevent split multi-step crossing across an interior uncrossable FLR edge
    // (where walkable floor exists on both sides) by rejecting any move that lands on
    // or starts on an interior blocking wall.
    if touches_interior_wall(cell, a) || touches_interior_wall(cell, b) {
        return true;
    }

    for wall in &cell.wall_segments {
        let w0 = (wall.start.x as f64, wall.start.z as f64);
        let w1 = (wall.end.x as f64, wall.end.z as f64);
        let w_dir = (w1.0 - w0.0, w1.1 - w0.1);
        let w_len = w_dir.0.hypot(w_dir.1);
        if w_len < 1e-9 {
            continue;
        }

        let side_a = cross2d(w_dir, (a.0 - w0.0, a.1 - w0.1)) / w_len;
        let side_b = cross2d(w_dir, (b.0 - w0.0, b.1 - w0.1)) / w_len;
        let strictly_opposite_sides =
            (side_a > 0.0 && side_b < 0.0) || (side_a < 0.0 && side_b > 0.0);

        let Some((t, u)) = intersect_segments_2d(a, b, w0, w1) else {
            // Collinear trajectory sweeping directly over an interior wall segment.
            if (point_to_segment_dist_2d(w0, a, b) <= WALL_TOUCH_EPS
                || point_to_segment_dist_2d(w1, a, b) <= WALL_TOUCH_EPS)
                && wall_is_interior(cell, w0, w1)
            {
                return true;
            }
            continue;
        };
        if !(-SEG_EPS..=1.0 + SEG_EPS).contains(&t) || !(-SEG_EPS..=1.0 + SEG_EPS).contains(&u) {
            continue;
        }

        // Exact signed-side crossing of a wall segment's interior is always a collision,
        // even when `a` or `b` lies within floating-point epsilon of the wall line.
        if strictly_opposite_sides && u > SEG_EPS && u < 1.0 - SEG_EPS {
            return true;
        }

        // Strict interior crossing fallback (covers numerical boundary cases).
        if t > SEG_EPS && t < 1.0 - SEG_EPS && u > SEG_EPS && u < 1.0 - SEG_EPS {
            return true;
        }

        // Endpoint/vertex contact while traversing across or past a wall vertex:
        // Reject when both sides of the trajectory are blocked (e.g. seam between two chained
        // interior uncrossable edges or an interior edge anchored to an outer wall), while
        // continuing to allow grazing convex exterior corners.
        let t_clamped = t.clamp(0.0, 1.0);
        if (strictly_opposite_sides || (t_clamped > SEG_EPS && t_clamped < 1.0 - SEG_EPS))
            && (u <= SEG_EPS || u >= 1.0 - SEG_EPS)
        {
            let vertex = if u <= 0.5 { w0 } else { w1 };
            if vertex_blocks_trajectory(cell, a, b, vertex) {
                return true;
            }
        }

        // Endpoint/boundary touch (corner sliding or starting/ending on an outer wall):
        // Verify the trajectory remains on walkable triangles immediately before & after contact.
        if t_clamped > SEG_EPS {
            let tb = (t_clamped - dt_probe).max(0.0);
            let pb = (a.0 + tb * dir.0, a.1 + tb * dir.1);
            if !cell_contains_xz(cell, pb.0 as f32, pb.1 as f32) {
                return true;
            }
        }
        if t_clamped < 1.0 - SEG_EPS {
            let ta = (t_clamped + dt_probe).min(1.0);
            let pa = (a.0 + ta * dir.0, a.1 + ta * dir.1);
            if !cell_contains_xz(cell, pa.0 as f32, pa.1 as f32) {
                return true;
            }
        }
        if t_clamped >= 1.0 - SEG_EPS && !cell_contains_xz(cell, b.0 as f32, b.1 as f32) {
            return true;
        }
    }

    false
}

/// Returns `true` if `p` is on an interior blocking wall, where no move may start or end.
fn touches_interior_wall(cell: &CellMesh, p: (f64, f64)) -> bool {
    cell.wall_segments.iter().any(|wall| {
        let w0 = (wall.start.x as f64, wall.start.z as f64);
        let w1 = (wall.end.x as f64, wall.end.z as f64);
        point_to_segment_dist_2d(p, w0, w1) <= WALL_TOUCH_EPS && wall_is_interior(cell, w0, w1)
    })
}

/// Returns `true` if walkable floor triangles exist on both sides of the wall segment,
/// indicating an interior uncrossable FLR edge (railing, counter, drop-off) rather than
/// an exterior room/obstacle boundary.
fn wall_is_interior(cell: &CellMesh, w0: (f64, f64), w1: (f64, f64)) -> bool {
    let dx = w1.0 - w0.0;
    let dz = w1.1 - w0.1;
    let len = dx.hypot(dz);
    if len < 1e-9 {
        return false;
    }
    let mid = ((w0.0 + w1.0) * 0.5, (w0.1 + w1.1) * 0.5);
    let nx = -dz / len;
    let nz = dx / len;
    let probe = 1e-3_f64.min(len * 0.1);
    let p_pos = (mid.0 + nx * probe, mid.1 + nz * probe);
    let p_neg = (mid.0 - nx * probe, mid.1 - nz * probe);
    cell_contains_xz(cell, p_pos.0 as f32, p_pos.1 as f32)
        && cell_contains_xz(cell, p_neg.0 as f32, p_neg.1 as f32)
}

/// Returns `true` if a trajectory `a -> b` passing through wall vertex `vertex` is blocked on
/// both its left and right sides (either by incident wall segments or non-walkable void).
fn vertex_blocks_trajectory(
    cell: &CellMesh,
    a: (f64, f64),
    b: (f64, f64),
    vertex: (f64, f64),
) -> bool {
    let d = (b.0 - a.0, b.1 - a.1);
    let d_len = d.0.hypot(d.1);
    if d_len < 1e-9 {
        return false;
    }

    let mut pos_blocked = false;
    let mut neg_blocked = false;
    const VERTEX_MATCH_EPS: f64 = 1e-4;

    for wall in &cell.wall_segments {
        let ws = (wall.start.x as f64, wall.start.z as f64);
        let we = (wall.end.x as f64, wall.end.z as f64);
        let far = if (ws.0 - vertex.0).hypot(ws.1 - vertex.1) <= VERTEX_MATCH_EPS {
            we
        } else if (we.0 - vertex.0).hypot(we.1 - vertex.1) <= VERTEX_MATCH_EPS {
            ws
        } else {
            continue;
        };
        let v = (far.0 - vertex.0, far.1 - vertex.1);
        let v_len = v.0.hypot(v.1);
        if v_len < 1e-9 {
            continue;
        }
        let sin_angle = cross2d(d, v) / (d_len * v_len);
        if sin_angle > 1e-5 {
            pos_blocked = true;
        } else if sin_angle < -1e-5 {
            neg_blocked = true;
        }
        if pos_blocked && neg_blocked {
            return true;
        }
    }

    // Normal vector `n_pos` has `cross2d(d, n_pos) = +d_len > 0`, matching `sin_angle > 0`.
    let n_pos = (-d.1 / d_len, d.0 / d_len);
    let probe = 1e-3;
    if !pos_blocked
        && !cell_contains_xz(
            cell,
            (vertex.0 + n_pos.0 * probe) as f32,
            (vertex.1 + n_pos.1 * probe) as f32,
        )
    {
        pos_blocked = true;
    }
    if !neg_blocked
        && !cell_contains_xz(
            cell,
            (vertex.0 - n_pos.0 * probe) as f32,
            (vertex.1 - n_pos.1 * probe) as f32,
        )
    {
        neg_blocked = true;
    }

    pos_blocked && neg_blocked
}

pub(crate) fn point_to_segment_dist_2d(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
    let ab = (b.0 - a.0, b.1 - a.1);
    let len_sq = ab.0 * ab.0 + ab.1 * ab.1;
    // However short the segment is, both of its ends count.
    if len_sq == 0.0 {
        return (p.0 - a.0).hypot(p.1 - a.1);
    }
    let t = (((p.0 - a.0) * ab.0 + (p.1 - a.1) * ab.1) / len_sq).clamp(0.0, 1.0);
    let cx = a.0 + t * ab.0;
    let cz = a.1 + t * ab.1;
    (p.0 - cx).hypot(p.1 - cz)
}

pub(crate) fn cell_contains_xz(cell: &CellMesh, x: f32, z: f32) -> bool {
    if !cell.bounds.contains_xz(x, z, 1e-3) {
        return false;
    }
    cell.triangles
        .iter()
        .any(|tri| tri.sample_y(x, z, BARY_EPS).is_some())
}

pub(crate) fn sample_snapped_floor_y(
    cell: &CellMesh,
    x: f32,
    z: f32,
    current_y: f32,
    intent_y: f32,
    step_height: f32,
) -> Result<f32, RejectReason> {
    if !cell.bounds.contains_xz(x, z, 1e-3) {
        return Err(RejectReason::OutOfFloor);
    }

    let mut best_y: Option<f32> = None;
    let mut best_delta = f32::INFINITY;

    for tri in &cell.triangles {
        if let Some(y) = tri.sample_y(x, z, BARY_EPS) {
            let delta = (y - current_y).abs();
            if delta < best_delta {
                best_delta = delta;
                best_y = Some(y);
            }
        }
    }

    let Some(floor_y) = best_y else {
        return Err(RejectReason::OutOfFloor);
    };

    if (floor_y - current_y).abs() > step_height + 1e-4
        || (intent_y - floor_y).abs() > step_height + 1e-4
    {
        return Err(RejectReason::StepHeightExceeded);
    }

    Ok(floor_y)
}

#[inline]
fn cross2d(a: (f64, f64), b: (f64, f64)) -> f64 {
    a.0 * b.1 - a.1 * b.0
}

/// Returns parametric `(t, u)` for the intersection of lines `(a0->a1)` and `(b0->b1)`,
/// or `None` if parallel/collinear.
pub(crate) fn intersect_segments_2d(
    a0: (f64, f64),
    a1: (f64, f64),
    b0: (f64, f64),
    b1: (f64, f64),
) -> Option<(f64, f64)> {
    let r = (a1.0 - a0.0, a1.1 - a0.1);
    let s = (b1.0 - b0.0, b1.1 - b0.1);
    let denom = cross2d(r, s);
    if denom.abs() < 1e-12 {
        return None;
    }
    let diff = (b0.0 - a0.0, b0.1 - a0.1);
    let t = cross2d(diff, s) / denom;
    let u = cross2d(diff, r) / denom;
    Some((t, u))
}

fn point_on_segment_2d(p: (f64, f64), a: (f64, f64), b: (f64, f64), tol: f64) -> bool {
    let ab = (b.0 - a.0, b.1 - a.1);
    let len_sq = ab.0 * ab.0 + ab.1 * ab.1;
    if len_sq < 1e-12 {
        return (p.0 - a.0).hypot(p.1 - a.1) <= tol;
    }
    let t = ((p.0 - a.0) * ab.0 + (p.1 - a.1) * ab.1) / len_sq;
    if t < -tol || t > 1.0 + tol {
        return false;
    }
    let tc = t.clamp(0.0, 1.0);
    let cx = a.0 + tc * ab.0;
    let cz = a.1 + tc * ab.1;
    (p.0 - cx).hypot(p.1 - cz) <= tol
}
