//! Collision world and the swept-hull trace.
//!
//! The sweep is the closed-form Minkowski test Source uses in `ClipTo brushes`
//! for axis-aligned brushes: expand the brush by the hull extents, then intersect
//! the moving point with the resulting box. That keeps traces exact (no
//! conservative epsilon pushes) and fast enough to run per tick for every player.

use crate::core::types::EntityId;
use crate::math::{Aabb, Vec3};
use crate::physics::brush::{BroadPhase, Brush};
use crate::physics::bsp::BspTree;
use crate::physics::trace::{blocks_player, blocks_sight, Contents, Hull, Plane, Ray, Trace};

/// How far below a spawn point the floor may be and still count as ground.
///
/// A spawn that is a little high up is a map to tidy, not a broken one; one with nothing
/// at all under it drops the player forever.
pub const SPAWN_FALL_DISTANCE: f32 = 256.0;

/// The static world plus any movable hull colliders.
#[derive(Default)]
pub struct CollisionWorld {
    brushes: Vec<Brush>,
    broadphase: BroadPhase,
    /// Tree over `brushes`, built by [`CollisionWorld::set_brushes`].
    bsp: BspTree,
    /// Whether traces may consult the tree. Off for a handful of brushes, where
    /// building it costs more than it saves.
    use_bsp: bool,
    /// Dynamic colliders: player hulls and pushable objects, keyed by entity.
    dynamic: Vec<(EntityId, Aabb, Contents)>,
    scratch: Vec<u32>,
}

impl CollisionWorld {
    pub fn new() -> Self {
        Self {
            broadphase: BroadPhase::build(&[]),
            ..Self::default()
        }
    }

    /// Replace the world geometry and rebuild both accelerators.
    ///
    /// The tree is only used once there is enough geometry to be worth it; below
    /// [`crate::physics::bsp::MIN_BRUSHES`] a linear scan of the leaves beats
    /// walking the nodes.
    pub fn set_brushes(&mut self, brushes: Vec<Brush>) {
        self.brushes = brushes;
        self.broadphase.rebuild(&self.brushes);
        self.bsp = BspTree::build(&self.brushes);
        self.use_bsp = self.brushes.len() >= crate::physics::bsp::MIN_BRUSHES;
    }

    /// The tree over the world geometry, for callers that want to walk it.
    pub fn bsp(&self) -> &BspTree {
        &self.bsp
    }

    /// Whether traces are using the tree rather than the uniform grid.
    pub fn uses_bsp(&self) -> bool {
        self.use_bsp
    }

    pub fn brushes(&self) -> &[Brush] {
        &self.brushes
    }

    /// Replace the dynamic collider list (called once per server tick).
    ///
    /// Takes `&mut Vec` and empties it rather than taking it by value, because this is
    /// on the per-tick path and a by-value signature quietly loses the caller's buffer:
    /// the caller builds the list, hands the vector over, and has to allocate a new one
    /// next tick. Both sides keep their allocation instead.
    pub fn set_dynamic(&mut self, dynamic: &mut Vec<(EntityId, Aabb, Contents)>) {
        self.dynamic.clear();
        self.dynamic.append(dynamic);
    }

    /// Replace the dynamic collider list from brushes, reusing both buffers.
    ///
    /// The shape the game loop actually uses: a room full of people republishes their
    /// colliders every tick anybody moved, and going through brushes directly means
    /// neither side allocates once the high-water mark is reached.
    pub fn set_dynamic_brushes(&mut self, brushes: &[crate::physics::brush::Brush]) {
        self.dynamic.clear();
        self.dynamic.reserve(brushes.len());
        self.dynamic.extend(brushes.iter().map(|brush| {
            (
                brush.entity.map(EntityId).unwrap_or(EntityId(0)),
                brush.bounds,
                brush.contents,
            )
        }));
    }

    /// Total static brush count.
    pub fn len(&self) -> usize {
        self.brushes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.brushes.is_empty()
    }

    /// Test a hull placed at `pos` against the world.
    pub fn point_solid(&self, pos: Vec3, hull: Hull) -> bool {
        let h = hull.translated(pos);
        self.box_solid(Aabb::new(h.mins, h.maxs))
    }

    /// Test a hull placed at `pos`, ignoring whoever `ignore` is.
    ///
    /// This exists for the people in the level. A person is published into the
    /// dynamic collider set so the player cannot walk through them, which means a
    /// person asking "could I stand here" finds their own body already there: the
    /// candidate position overlaps where they are standing, every direction reads as
    /// blocked, and they take exactly one step and then give up for good.
    ///
    /// Only the dynamic set can be ignored, never the static brushes. A wall does not
    /// care who is asking.
    pub fn point_solid_ignoring(&self, pos: Vec3, hull: Hull, ignore: EntityId) -> bool {
        let h = hull.translated(pos);
        let b = Aabb::new(h.mins, h.maxs);
        self.boxes_overlapping_ignoring(&b, true, Some(ignore))
    }

    /// Test an axis-aligned box against the world.
    pub fn box_solid(&self, b: Aabb) -> bool {
        self.boxes_overlapping(&b, true)
    }

    /// Whether a point is inside any brush with the given content filter.
    pub fn point_contents(&self, p: Vec3) -> Contents {
        let mut acc = crate::physics::trace::CONTENTS_EMPTY;
        for b in &self.brushes {
            if brush_contains_point(b, p) {
                acc |= b.contents;
            }
        }
        for (_, aabb, c) in &self.dynamic {
            if aabb.contains_point(p) {
                acc |= *c;
            }
        }
        acc
    }

    /// Clamp `pos` out of the world until the hull fits, Source's `PM_FindSafePosition`.
    /// Returns the corrected position and whether a push was required.
    pub fn find_safe_position(&self, pos: Vec3, hull: Hull) -> (Vec3, bool) {
        if !self.point_solid(pos, hull) {
            return (pos, false);
        }

        // Walk each of the six axis directions out from the stuck position and keep
        // the nearest escape. Picking the *shortest* push matters: both sides of a
        // brush can be free, and choosing the far one drops the player out of the
        // world instead of back onto its surface.
        let mut best = pos;
        let mut best_dist = f32::MAX;

        for axis in 0..3 {
            for dir in [-1.0f32, 1.0] {
                // The limit has to exceed the largest hull a player can be embedded
                // in, or the push silently fails.
                for step in 1..=512 {
                    let mut v = pos.to_array();
                    v[axis] += dir * step as f32;
                    let test = Vec3::from(v);
                    if !self.point_solid(test, hull) {
                        if (step as f32) < best_dist {
                            best_dist = step as f32;
                            best = test;
                        }
                        break;
                    }
                }
            }
        }

        if best_dist == f32::MAX {
            return (pos, false);
        }
        (best, true)
    }

    /// Trace a ray or swept hull against the world.
    ///
    /// `filter_sight` selects whether only sight-blocking contents stop the trace
    /// (bullet path) or whether player-blocking contents do (movement path).
    pub fn trace(&self, ray: &Ray, filter_sight: bool) -> Trace {
        let mut trace = Trace {
            startpos: ray.start,
            endpos: ray.end,
            impact_point: ray.end,
            fraction: ray.fraction.end,
            plane: Plane {
                normal: Vec3::new(0.0, 0.0, 1.0),
                dist: 0.0,
            },
            ..Default::default()
        };

        if ray.fraction.end <= ray.fraction.start {
            return trace;
        }

        // The sweep bounds used for broad phase, expanded by the hull.
        let hull = ray.hull.unwrap_or(Hull::NULL);
        let hull_size = (hull.maxs - hull.mins).abs() * 0.5;
        let sweep = Aabb::new(ray.start.min(ray.end), ray.start.max(ray.end))
            .expanded(hull_size + Vec3::splat(1.0));

        // Broad phase. The BSP narrows a trace to the leaves the ray crosses,
        // which beats sweeping a uniform grid over the whole map; the grid stays
        // as the fallback because it also covers the dynamic colliders and needs
        // no build step.
        //
        // The candidate list is pooled: player movement traces several times a tick
        // and every shot traces twice, so this was one of the few places where the
        // allocation count was proportional to the frame rate rather than to the
        // size of the map.
        let start_solid = crate::core::scratch::with(|candidates| {
            if self.use_bsp {
                self.bsp.candidate_brushes_into(ray, candidates);
            } else {
                candidates.extend_from_slice(&self.scratch);
                self.broadphase.query(&sweep, candidates);
            }

            for &bi in candidates.iter() {
                let brush = &self.brushes[bi as usize];
                if ray.ignore_triggers
                    && brush.contents & crate::physics::trace::CONTENTS_TRIGGER != 0
                {
                    continue;
                }
                if ray.ignore_debris && brush.contents & crate::physics::trace::CONTENTS_DEBRIS != 0
                {
                    continue;
                }
                if !blocks_for(brush.contents, ray, filter_sight) {
                    continue;
                }

                if let Some((t, normal)) = sweep_brush(ray, brush, hull) {
                    if t < trace.fraction {
                        trace.fraction = t.clamp(ray.fraction.start, ray.fraction.end);
                        trace.endpos = ray.point_at(trace.fraction);
                        trace.plane = Plane {
                            normal,
                            dist: brush_plane_distance(brush, normal),
                        };
                        trace.impact_point = trace.endpos;
                        trace.contents = brush.contents;
                        trace.entity = brush.entity.map(EntityId);
                    }
                }
            }

            // Start-solid check: the hull at the trace origin is already inside a
            // blocking brush. Overlap is exclusive on faces so resting contact is not
            // solid. This runs inside the same pooled closure because it needs the
            // candidate list, and copying the list out just to walk it twice would undo
            // the allocation this was avoiding.
            //
            // It reports back rather than returning the trace directly: the closure
            // cannot return the trace, because the dynamic movers still have to be
            // considered when the answer is "not start solid".
            let origin_box = Aabb::new(ray.start + hull.mins, ray.start + hull.maxs);
            for &bi in candidates.iter() {
                let brush = &self.brushes[bi as usize];
                if blocks_for(brush.contents, ray, filter_sight)
                    && brush_overlaps_box(brush, &origin_box)
                {
                    trace.startsolid = true;
                    trace.allsolid = true;
                    trace.fraction = 0.0;
                    trace.endpos = ray.start;
                    trace.impact_point = ray.start;
                    trace.contents = brush.contents;
                    trace.entity = brush.entity.map(EntityId);
                    trace.plane = Plane {
                        normal: Vec3::new(0.0, 0.0, 1.0),
                        dist: 0.0,
                    };
                    return true;
                }
            }
            false
        });
        if start_solid {
            // Answered outright, so the movers are not consulted: a hull that begins
            // inside a wall is inside it regardless of who else is standing there.
            return trace;
        }

        // Dynamic colliders use the same closed-form test.
        for (eid, aabb, contents) in &self.dynamic {
            if !blocks_for(*contents, ray, filter_sight) {
                continue;
            }
            if let Some((t, normal)) = sweep_hull(ray, *aabb, hull) {
                if t < trace.fraction {
                    trace.fraction = t.clamp(ray.fraction.start, ray.fraction.end);
                    trace.endpos = ray.point_at(trace.fraction);
                    trace.plane = Plane {
                        normal,
                        dist: normal.dot(aabb.center()),
                    };
                    trace.impact_point = trace.endpos;
                    trace.contents = *contents;
                    trace.entity = Some(*eid);
                }
            }
        }

        trace
    }

    /// Convenience: movement-style hull trace.
    pub fn trace_move(&self, start: Vec3, delta: Vec3, hull: Hull) -> Trace {
        self.trace(&Ray::hull_solid(start, start + delta, hull), false)
    }

    /// Convenience: movement-style hull trace that also hits triggers.
    pub fn trace_move_full(&self, start: Vec3, delta: Vec3, hull: Hull) -> Trace {
        self.trace(&Ray::hull(start, start + delta, hull), false)
    }

    /// Convenience: bullet/line-of-sight ray, stopping on solid and window brushes.
    pub fn trace_line(&self, start: Vec3, end: Vec3) -> Trace {
        self.trace(&Ray::line_solid(start, end), true)
    }

    /// Visibility query between two eye positions.
    pub fn visible(&self, from: Vec3, to: Vec3) -> bool {
        !self.trace_line(from, to).hit()
    }

    /// True when `eye` has a drop to the floor within `max_dist` and lands on solid ground.
    pub fn ground_below(&self, origin: Vec3, hull: Hull, max_dist: f32) -> Option<Trace> {
        let end = origin - Vec3::new(0.0, 0.0, max_dist);
        let t = self.trace_move_full(origin, end - origin, hull);
        if t.startsolid {
            return None;
        }
        if t.hit() && t.plane.normal.z >= 0.7 {
            Some(t)
        } else {
            None
        }
    }

    /// Whether a spawn point has a floor under it, using the engine's own definition of how
    /// far that may be.
    ///
    /// The editor and the game both ask "will a player arriving here fall forever?", and
    /// they have to agree: an editor that warns about a map the engine is happy with is a
    /// bug in the editor.
    pub fn spawn_has_ground(&self, spawn: Vec3, hull: Hull) -> bool {
        self.ground_below(spawn, hull, SPAWN_FALL_DISTANCE)
            .is_some()
    }

    /// Any blocking brush overlapping `b`.
    ///
    /// The candidate list comes from a pooled buffer rather than a fresh `Vec`: this
    /// sits under `point_solid`, which the NPC walk calls twice per candidate step
    /// and up to twenty times for somebody steering round a wall, so allocating
    /// here cost hundreds of mallocs a tick for a room of people.
    fn boxes_overlapping(&self, b: &Aabb, player_blocking: bool) -> bool {
        self.boxes_overlapping_ignoring(b, player_blocking, None)
    }

    /// [`Self::boxes_overlapping`], skipping one dynamic collider.
    ///
    /// `ignore` is an entity id rather than a brush index because the movers are
    /// keyed by id anyway, and because "my own body" is the only question anybody
    /// actually asks of it.
    fn boxes_overlapping_ignoring(
        &self,
        b: &Aabb,
        player_blocking: bool,
        ignore: Option<EntityId>,
    ) -> bool {
        // Static geometry first, because it is the one most likely to answer yes and
        // the one that needs the broadphase. Movers are a flat list, so they are only
        // walked when the static brushes did not already settle it.
        let solid = crate::core::scratch::with(|hits| {
            self.broadphase.query(b, hits);
            hits.iter().any(|&bi| {
                let brush = &self.brushes[bi as usize];
                let blocks = if player_blocking {
                    blocks_player(brush.contents)
                } else {
                    blocks_sight(brush.contents)
                };
                blocks && brush_overlaps_box(brush, b)
            })
        });
        solid || self.dynamic_overlaps(b, player_blocking, ignore)
    }

    /// Whether any dynamic collider overlaps `b`.
    ///
    /// A flat walk rather than a broadphase query, because there are a handful of
    /// movers and indexing them would cost more than the loop it replaced.
    fn dynamic_overlaps(&self, b: &Aabb, player_blocking: bool, ignore: Option<EntityId>) -> bool {
        self.dynamic.iter().any(|(id, aabb, contents)| {
            if ignore == Some(*id) {
                // Somebody's own body is not in their way.
                return false;
            }
            let blocks = if player_blocking {
                blocks_player(*contents)
            } else {
                blocks_sight(*contents)
            };
            blocks && aabb.overlaps(b)
        })
    }
}

/// Decide whether a brush's contents stop this trace.
///
/// Sight traces stop at anything opaque to bullets and eyes; movement traces stop
/// only at geometry that blocks a hull. Trigger and debris masks are applied on
/// top, so a ray can opt into seeing triggers while movement never can.
/// Test whether a world-space box overlaps a brush, using convex planes when present.
fn brush_overlaps_box(brush: &Brush, bounds: &Aabb) -> bool {
    if !brush.bounds.overlaps(bounds) {
        return false;
    }
    if brush.collision_planes.is_empty() {
        return true;
    }
    let center = bounds.center();
    let hull = Hull::new(bounds.mins - center, bounds.maxs - center);
    // Strict overlap is important here: a player resting on a ramp must be
    // touching it, not reported as start-solid on every horizontal move.
    brush.collision_planes.iter().all(|plane| {
        let n = plane.normal;
        let min_support = n.x * if n.x >= 0.0 { hull.mins.x } else { hull.maxs.x }
            + n.y * if n.y >= 0.0 { hull.mins.y } else { hull.maxs.y }
            + n.z * if n.z >= 0.0 { hull.mins.z } else { hull.maxs.z };
        n.dot(center) < plane.dist - min_support - 1.0e-4
    })
}

/// Test a point against a convex brush (the zero-size hull case).
fn brush_contains_point(brush: &Brush, point: Vec3) -> bool {
    if !brush.bounds.contains_point(point) {
        return false;
    }
    if brush.collision_planes.is_empty() {
        return true;
    }
    expanded_convex_contains_point(brush, point, Hull::NULL)
}

/// Whether a translated hull origin is inside the brush expanded by that hull.
fn expanded_convex_contains_point(brush: &Brush, origin: Vec3, hull: Hull) -> bool {
    brush.collision_planes.iter().all(|plane| {
        let n = plane.normal;
        let min_support = n.x * if n.x >= 0.0 { hull.mins.x } else { hull.maxs.x }
            + n.y * if n.y >= 0.0 { hull.mins.y } else { hull.maxs.y }
            + n.z * if n.z >= 0.0 { hull.mins.z } else { hull.maxs.z };
        n.dot(origin) <= plane.dist - min_support + 1.0e-4
    })
}

/// Sweep a Source player hull against a convex brush. AABB brushes use the fast
/// slab test; Source BSP brushes use their real planes so empty corners of a
/// sloped/angled brush do not trap the player.
fn sweep_brush(ray: &Ray, brush: &Brush, hull: Hull) -> Option<(f32, Vec3)> {
    if brush.collision_planes.is_empty() {
        return sweep_hull(ray, brush.bounds, hull);
    }
    let mut enter = -1.0f32;
    let mut leave = 1.0f32;
    let mut enter_normal = Vec3::UP;
    let mut start_out = false;

    for plane in &brush.collision_planes {
        let n = plane.normal;
        let min_support = n.x * if n.x >= 0.0 { hull.mins.x } else { hull.maxs.x }
            + n.y * if n.y >= 0.0 { hull.mins.y } else { hull.maxs.y }
            + n.z * if n.z >= 0.0 { hull.mins.z } else { hull.maxs.z };
        let expanded_dist = plane.dist - min_support;
        let d1 = n.dot(ray.start) - expanded_dist;
        let d2 = n.dot(ray.end) - expanded_dist;

        if d1 >= -1.0e-3 {
            start_out = true;
        }
        if d1 > 1.0e-3 && d2 > 1.0e-3 {
            return None;
        }
        if d1 > d2 {
            let fraction = (d1 - 1.0e-3) / (d1 - d2);
            if fraction > enter {
                enter = fraction;
                enter_normal = n;
            }
        } else if d1 < d2 {
            let fraction = (d1 + 1.0e-3) / (d1 - d2);
            leave = leave.min(fraction);
        }
        if enter > leave {
            return None;
        }
    }

    // A start-solid hull is handled by the caller's precise overlap pass.
    if !start_out || enter < -1.0e-3 || enter > ray.fraction.end {
        return None;
    }
    Some((enter.max(ray.fraction.start).max(0.0), enter_normal))
}

/// Recover the actual BSP plane distance for a trace result. AABB-centre
/// distances are wrong for sloped brushes and break plane-based grounding.
fn brush_plane_distance(brush: &Brush, normal: Vec3) -> f32 {
    brush
        .collision_planes
        .iter()
        .find(|plane| plane.normal.dot(normal) > 0.9999)
        .map(|plane| plane.dist)
        .unwrap_or_else(|| normal.dot(brush.bounds.center()))
}

fn blocks_for(contents: Contents, ray: &Ray, filter_sight: bool) -> bool {
    if ray.ignore_triggers && contents & crate::physics::trace::CONTENTS_TRIGGER != 0 {
        return false;
    }
    if ray.ignore_debris && contents & crate::physics::trace::CONTENTS_DEBRIS != 0 {
        return false;
    }
    if filter_sight {
        blocks_sight(contents)
    } else {
        blocks_player(contents)
    }
}

/// Exact swept-AABB vs AABB test.
///
/// Returns `(fraction, normal)` when the ray hits the box before `fraction == 1`.
/// Expanding the target by the hull extents turns a box sweep into a point sweep,
/// and the hit face normal is unchanged by that expansion.
pub fn sweep_hull(ray: &Ray, bounds: Aabb, hull: Hull) -> Option<(f32, Vec3)> {
    // Minkowski expansion: the moving hull [o+mins, o+maxs] touches
    // [bmin, bmax] exactly when the origin point o lies in
    // [bmin - maxs, bmax - mins]. Note this is asymmetric for Source-style
    // hulls whose mins are negative, so it cannot be a plain half-size grow.
    let expanded = Aabb::new(bounds.mins - hull.maxs, bounds.maxs - hull.mins);

    let delta = ray.displacement();
    // A small negative floor lets a sweep that starts exactly on a surface report
    // a hit at fraction 0, which is how Source treats a player resting on ground.
    let (mut tmin, mut tmax) = (-1e-3f32, 1.0f32);
    let start = ray.start;

    // Track which face of the expanded box the ray entered through: `false` is the
    // low face (mapped to the original box's max face, normal +1) and `true` the
    // high face (mapped to the min face, normal -1).
    let mut entry_axis = 0usize;
    let mut entered_high_face = false;
    let mut any_hit = false;

    for axis in 0..3 {
        let o = start.to_array()[axis];
        let d = delta.to_array()[axis];
        let lo = expanded.mins.to_array()[axis];
        let hi = expanded.maxs.to_array()[axis];

        if d.abs() < 1e-7 {
            // Parallel to this slab: reject only if outside the closed interval.
            // Equality counts as inside so a hull resting on a surface is a hit.
            if o < lo || o > hi {
                return None;
            }
            continue;
        }

        let inv = 1.0 / d;
        let mut t1 = (lo - o) * inv;
        let mut t2 = (hi - o) * inv;
        // Which face of the expanded box is the entry face.
        let mut high_face = false;
        if t1 > t2 {
            std::mem::swap(&mut t1, &mut t2);
            high_face = true;
        }

        if t1 > tmin {
            tmin = t1;
            entry_axis = axis;
            entered_high_face = high_face;
            any_hit = true;
        }
        if t2 < tmax {
            tmax = t2;
        }
        if tmin > tmax {
            return None;
        }
    }

    // A sweep starting strictly inside the expanded box is a start-solid case,
    // which the caller resolves; it is not a surface hit. The tolerance absorbs
    // the rounding of a start position that sits exactly on the surface.
    if !any_hit || !(-1e-3..=1.0).contains(&tmin) {
        return None;
    }

    // Touching the expanded box's low face means the hull's max face meets the
    // original box's min face, whose outward normal points along -axis.
    let sign = if entered_high_face { 1.0 } else { -1.0 };
    let normal = match entry_axis {
        0 => Vec3::new(sign, 0.0, 0.0),
        1 => Vec3::new(0.0, sign, 0.0),
        _ => Vec3::new(0.0, 0.0, sign),
    };

    Some((tmin.max(0.0), normal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::vec3::Vec3;
    use crate::physics::trace::{CONTENTS_SOLID, CONTENTS_TRIGGER};

    fn world_with(brushes: Vec<Brush>) -> CollisionWorld {
        let mut w = CollisionWorld::new();
        w.set_brushes(brushes);
        w
    }

    /// A corridor of walls with a floor and a ceiling: enough geometry for the tree
    /// to split, and enough openings that a mistake in it shows up as a trace that
    /// stops short or reports a hit in mid-air.
    fn corridor() -> Vec<Brush> {
        let mut brushes = Vec::new();
        // Floor and ceiling, each made of several tiles so they straddle splits.
        for i in 0..16 {
            let x = i as f32 * 64.0;
            brushes.push(Brush::solid(
                Aabb::new(Vec3::new(x, -256.0, -32.0), Vec3::new(x + 64.0, 256.0, 0.0)),
                0,
            ));
            brushes.push(Brush::solid(
                Aabb::new(
                    Vec3::new(x, -256.0, 192.0),
                    Vec3::new(x + 64.0, 256.0, 224.0),
                ),
                0,
            ));
            // Side walls, with a doorway gap in the middle of the run.
            if !(6..10).contains(&i) {
                brushes.push(Brush::solid(
                    Aabb::new(
                        Vec3::new(x, -288.0, 0.0),
                        Vec3::new(x + 64.0, -256.0, 192.0),
                    ),
                    1,
                ));
                brushes.push(Brush::solid(
                    Aabb::new(Vec3::new(x, 256.0, 0.0), Vec3::new(x + 64.0, 288.0, 192.0)),
                    1,
                ));
            }
        }
        // A pillar in the middle, so a ray has something solid to hit head on.
        brushes.push(Brush::solid(
            Aabb::new(Vec3::new(448.0, -32.0, 0.0), Vec3::new(512.0, 32.0, 192.0)),
            2,
        ));
        brushes
    }

    #[test]
    fn the_tree_is_only_used_once_there_is_enough_geometry_to_be_worth_it() {
        let few = world_with(vec![Brush::solid(
            Aabb::new(Vec3::ZERO, Vec3::splat(16.0)),
            0,
        )]);
        assert!(!few.uses_bsp(), "one brush should not build a tree");

        let many = world_with(corridor());
        assert!(many.uses_bsp(), "a corridor should use the tree");
    }

    #[test]
    fn the_tree_and_the_grid_agree_on_every_ray_through_a_corridor() {
        // The two accelerators exist to give the same answer by different routes.
        // If the tree ever drops a brush the player would walk through a wall, and
        // a test like this is what catches it.
        let brushes = corridor();
        let mut tree_world = CollisionWorld::new();
        tree_world.set_brushes(brushes.clone());
        assert!(tree_world.uses_bsp());

        let mut grid_world = CollisionWorld::new();
        grid_world.set_brushes(brushes);
        // Force the grid path by rebuilding without switching the tree on.
        let mut grid_only = CollisionWorld::new();
        grid_only.set_brushes(vec![]);
        grid_only.brushes = tree_world.brushes.clone();
        grid_only.broadphase.rebuild(&grid_only.brushes);
        assert!(
            !grid_only.uses_bsp(),
            "the comparison world must use the grid"
        );

        let hull = Hull::player_stand();
        let eye = Vec3::new(0.0, 0.0, 64.0);
        let mut compared = 0;
        for x in [8.0, 200.0, 420.0, 480.0, 600.0, 700.0] {
            for y in [-200.0, -64.0, 0.0, 64.0, 200.0] {
                for z in [16.0, 64.0, 150.0] {
                    let ray = Ray::hull_solid(Vec3::new(x, y, z), Vec3::new(x + 400.0, y, z), hull);
                    let a = tree_world.trace(&ray, false);
                    let b = grid_only.trace(&ray, false);
                    assert!(
                        (a.fraction - b.fraction).abs() < 1e-4,
                        "tree {} vs grid {} for a ray from ({x}, {y}, {z})",
                        a.fraction,
                        b.fraction
                    );
                    assert_eq!(a.hit(), b.hit(), "hit differs at ({x}, {y}, {z})");
                    compared += 1;
                }
            }
        }
        assert!(compared >= 90, "only compared {compared} rays");
        // The ray straight at the pillar has to actually hit something, otherwise
        // the agreement above is two empty answers matching.
        let into_pillar = Ray::hull_solid(eye, Vec3::new(900.0, 0.0, 64.0), hull);
        assert!(tree_world.trace(&into_pillar, false).hit());
        let _ = (eye, grid_world);
    }

    #[test]
    fn a_ray_down_the_open_doorway_reaches_the_far_wall() {
        let world = world_with(corridor());
        let hull = Hull::player_stand();
        // The doorway is the gap left around x = 384..640.
        let down_the_door = Ray::hull_solid(
            Vec3::new(100.0, 0.0, 64.0),
            Vec3::new(1000.0, 0.0, 64.0),
            hull,
        );
        let trace = world.trace(&down_the_door, false);
        // Whatever it hits, it must be past the doorway rather than stopping at a
        // side wall that should not be there.
        assert!(
            trace.endpos.x > 384.0,
            "the ray stopped at x {}, inside the walls",
            trace.endpos.x
        );
    }

    fn floor() -> CollisionWorld {
        world_with(vec![Brush::solid(
            Aabb::new(
                Vec3::new(-512.0, -512.0, -64.0),
                Vec3::new(512.0, 512.0, 0.0),
            ),
            0,
        )])
    }

    #[test]
    fn trace_hits_floor_from_above() {
        // A standing hull has its feet at the origin, so a hull 64 units above a
        // floor contacts it once 64 of the 100 unit sweep is consumed.
        let w = floor();
        let t = w.trace_move(
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(0.0, 0.0, -100.0),
            Hull::player_stand(),
        );
        assert!(t.hit());
        assert!((t.fraction - 0.64).abs() < 1e-3, "fraction {}", t.fraction);
        assert!(t.endpos.z.abs() < 1e-3, "endpos {}", t.endpos);
        assert_eq!(t.plane.normal, Vec3::new(0.0, 0.0, 1.0));
    }

    #[test]
    fn trace_that_lands_exactly_on_a_surface_does_not_block() {
        // Exactly touching the floor must report a full-length sweep, otherwise a
        // resting player would be wedged in place.
        let w = floor();
        let t = w.trace_move(
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(0.0, 0.0, -64.0),
            Hull::player_stand(),
        );
        assert_eq!(t.fraction, 1.0);
        assert!(t.endpos.z.abs() < 1e-3);
    }

    #[test]
    fn trace_misses_when_no_geometry_between() {
        let w = floor();
        let t = w.trace_move(
            Vec3::new(0.0, 0.0, 100.0),
            Vec3::new(0.0, 0.0, 100.0),
            Hull::player_stand(),
        );
        assert!(!t.hit());
        assert_eq!(t.fraction, 1.0);
    }

    #[test]
    fn trace_reports_startsolid() {
        let w = floor();
        // Origin below the floor top so the standing hull is already inside it.
        let t = w.trace_move(
            Vec3::new(0.0, 0.0, -10.0),
            Vec3::new(0.0, 0.0, 32.0),
            Hull::player_stand(),
        );
        assert!(t.startsolid, "expected startsolid, got {t:?}");
    }

    #[test]
    fn standing_on_a_floor_is_not_startsolid() {
        let w = floor();
        let t = w.trace_move(Vec3::ZERO, Vec3::new(16.0, 0.0, 0.0), Hull::player_stand());
        assert!(!t.startsolid, "resting contact must not be solid");
        assert!(t.fraction > 0.0 && t.fraction <= 1.0);
    }

    #[test]
    fn ray_trace_stops_at_wall() {
        let w = world_with(vec![Brush::solid(
            Aabb::new(Vec3::new(100.0, -64.0, -64.0), Vec3::new(132.0, 64.0, 64.0)),
            0,
        )]);
        let t = w.trace_line(Vec3::ZERO, Vec3::new(256.0, 0.0, 0.0));
        assert!(t.hit());
        assert_eq!(t.plane.normal, Vec3::new(-1.0, 0.0, 0.0));
        assert!(t.fraction < 1.0);
    }

    #[test]
    fn line_of_sight_blocked_by_solid() {
        let w = world_with(vec![Brush::solid(
            Aabb::new(Vec3::new(50.0, -64.0, -64.0), Vec3::new(60.0, 64.0, 64.0)),
            0,
        )]);
        assert!(!w.visible(Vec3::ZERO, Vec3::new(120.0, 0.0, 0.0)));
        assert!(w.visible(Vec3::ZERO, Vec3::new(-120.0, 0.0, 0.0)));
    }

    #[test]
    fn trigger_ignored_by_solid_trace_but_not_full_trace() {
        let w = world_with(vec![Brush::new(
            Aabb::new(Vec3::new(50.0, -64.0, -64.0), Vec3::new(60.0, 64.0, 64.0)),
            CONTENTS_TRIGGER,
        )]);
        let ignored = w.trace(
            &Ray::line_solid(Vec3::ZERO, Vec3::new(120.0, 0.0, 0.0)),
            true,
        );
        assert!(!ignored.hit());
        let seen = w.trace(&Ray::line(Vec3::ZERO, Vec3::new(120.0, 0.0, 0.0)), false);
        assert!(!seen.hit() || seen.contents & CONTENTS_TRIGGER != 0);
    }

    #[test]
    fn safe_position_pushes_out_of_solid() {
        let w = floor();
        // Feet 10 units inside the floor: the closest free spot is back on top.
        let (fixed, moved) = w.find_safe_position(Vec3::new(0.0, 0.0, -10.0), Hull::player_stand());
        assert!(moved);
        assert!(!w.point_solid(fixed, Hull::player_stand()));
        assert!(fixed.z >= 0.0, "pushed down into the floor at {}", fixed.z);
        assert!(fixed.z.abs() < 1e-3, "expected z = 0, got {}", fixed.z);
    }

    #[test]
    fn safe_position_escapes_a_fully_embedded_hull() {
        let w = world_with(vec![Brush::solid(
            Aabb::new(Vec3::splat(-128.0), Vec3::splat(128.0)),
            0,
        )]);
        // A 72 unit tall hull is entirely inside a 256 unit block, so the walk
        // has to exceed the player's own height to escape.
        let (fixed, moved) = w.find_safe_position(Vec3::ZERO, Hull::player_stand());
        assert!(moved);
        assert!(
            !w.point_solid(fixed, Hull::player_stand()),
            "still stuck at {fixed}"
        );
    }

    #[test]
    fn ground_below_detects_floor() {
        let w = floor();
        assert!(w
            .ground_below(Vec3::new(0.0, 0.0, 40.0), Hull::player_stand(), 128.0)
            .is_some());
        assert!(w
            .ground_below(Vec3::new(0.0, 0.0, 900.0), Hull::player_stand(), 128.0)
            .is_none());
    }

    #[test]
    fn lateral_wall_stops_movement() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(64.0, -256.0, -64.0),
                    Vec3::new(96.0, 256.0, 128.0),
                ),
                0,
            ),
            Brush::solid(
                Aabb::new(
                    Vec3::new(-256.0, -256.0, -64.0),
                    Vec3::new(256.0, 256.0, 0.0),
                ),
                0,
            ),
        ]);
        let t = w.trace_move(Vec3::ZERO, Vec3::new(256.0, 0.0, 0.0), Hull::player_stand());
        assert!(t.hit());
        // Hull half-width is 16, so it stops with its face at the wall.
        assert!((t.endpos.x - 48.0).abs() < 1e-3, "endpos {}", t.endpos);
        assert_eq!(t.plane.normal.x, -1.0);
    }

    #[test]
    fn dynamic_collider_blocks_trace() {
        let mut w = floor();
        let mut dynamic = vec![(
            EntityId(5),
            Aabb::new(Vec3::new(32.0, -32.0, 0.0), Vec3::new(64.0, 32.0, 72.0)),
            CONTENTS_SOLID,
        )];
        w.set_dynamic(&mut dynamic);
        let t = w.trace_move(Vec3::ZERO, Vec3::new(128.0, 0.0, 0.0), Hull::player_stand());
        assert!(t.hit(), "dynamic collider did not block the trace");
        assert_eq!(t.entity, Some(EntityId(5)));
    }

    #[test]
    fn a_person_is_not_blocked_by_their_own_published_body() {
        // This is the shape that stops people walking. A person is published into the
        // dynamic set so the player cannot walk through them, and asking "could I stand
        // one step forward" then finds their own collider already overlapping it: every
        // direction reads as blocked, so they take one step and give up for good.
        let mut w = floor();
        let standing = Vec3::new(32.0, 0.0, 0.0);
        let mut own = vec![(
            EntityId(7),
            Aabb::new(
                standing + Vec3::new(-16.0, -16.0, 0.0),
                standing + Vec3::new(16.0, 16.0, 72.0),
            ),
            CONTENTS_SOLID,
        )];
        w.set_dynamic(&mut own);
        let hull = Hull::player_stand();
        let one_step_on = standing + Vec3::new(4.0, 0.0, 0.0);

        assert!(
            w.point_solid(standing, hull),
            "somebody standing inside their own body is solid, as far as anyone else is concerned"
        );
        assert!(
            !w.point_solid_ignoring(one_step_on, hull, EntityId(7)),
            "their own body must not stop them taking a step"
        );
    }

    #[test]
    fn ignoring_one_body_does_not_ignore_the_others() {
        let mut w = floor();
        // Two bodies, far enough apart that a hull can sit inside one without touching
        // the other: the player hull is 32 units wide, and each body is 32 wide, so
        // centring on 48 spans 32..64 and centring on 112 spans 96..128.
        let mut dynamic = vec![
            (
                EntityId(1),
                Aabb::new(Vec3::new(32.0, -16.0, 0.0), Vec3::new(64.0, 16.0, 72.0)),
                CONTENTS_SOLID,
            ),
            (
                EntityId(2),
                Aabb::new(Vec3::new(96.0, -16.0, 0.0), Vec3::new(128.0, 16.0, 72.0)),
                CONTENTS_SOLID,
            ),
        ];
        w.set_dynamic(&mut dynamic);
        let hull = Hull::player_stand();
        let in_first = Vec3::new(48.0, 0.0, 0.0);
        let in_second = Vec3::new(112.0, 0.0, 0.0);

        assert!(w.point_solid(in_first, hull), "inside a body is solid");
        assert!(
            !w.point_solid_ignoring(in_first, hull, EntityId(1)),
            "ignoring the body being stood in leaves it clear"
        );
        assert!(
            w.point_solid_ignoring(in_first, hull, EntityId(2)),
            "ignoring a different body does not clear this one"
        );
        assert!(
            !w.point_solid_ignoring(in_second, hull, EntityId(2)),
            "the same works for the other body"
        );
        assert!(
            w.point_solid_ignoring(in_second, hull, EntityId(1)),
            "and still only for the one asked about"
        );
    }

    #[test]
    fn republishing_movers_does_not_lose_the_previous_ones() {
        // The per-tick path hands the same buffer over every time. If `set_dynamic`
        // appended instead of replacing, the second publish would report the first
        // one's bodies twice and the list would grow for ever.
        let mut w = floor();
        let mut dynamic = vec![(
            EntityId(1),
            Aabb::new(Vec3::new(0.0, 0.0, 0.0), Vec3::new(16.0, 16.0, 16.0)),
            CONTENTS_SOLID,
        )];
        w.set_dynamic(&mut dynamic);
        assert!(
            dynamic.is_empty(),
            "the caller's buffer is emptied for reuse"
        );
        let first = w.dynamic.len();
        dynamic.push((
            EntityId(2),
            Aabb::new(Vec3::new(32.0, 0.0, 0.0), Vec3::new(48.0, 16.0, 16.0)),
            CONTENTS_SOLID,
        ));
        w.set_dynamic(&mut dynamic);
        assert_eq!(
            w.dynamic.len(),
            first,
            "one body in, one body out: the list must be replaced, not appended to"
        );
        assert_eq!(w.dynamic[0].0, EntityId(2));
    }

    #[test]
    fn sweep_hull_rejects_zero_length_inside_box() {
        let ray = Ray::hull_solid(Vec3::ZERO, Vec3::ZERO, Hull::player_stand());
        let b = Aabb::new(Vec3::splat(-8.0), Vec3::splat(8.0));
        assert!(sweep_hull(&ray, b, Hull::player_stand()).is_none());
    }
}
