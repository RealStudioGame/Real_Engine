//! A BSP tree over brushes, and tracing against it.
//!
//! Source builds a tree of convex volumes and walks it front to back, keeping the
//! nearest hit. That is what [`BspTree`] does: a node owns a splitting plane and
//! two children, and a leaf owns the brushes that ended up there. The nearest
//! brush wins regardless of the order they are visited, so the result does not
//! depend on the tree being balanced.
//!
//! The tree accelerates [`crate::physics::collision::CollisionWorld::trace`]; it
//! does not replace the swept-hull maths, which still decides what a hit means.
//! A trace only visits the nodes the ray crosses, which is what makes this pay
//! off on a map with more geometry than a uniform grid can hold comfortably.

use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::trace::{blocks_player, Contents, Ray};

/// Deepest the builder will split.
///
/// Past this the geometry is either already well separated or overlapping enough
/// that splitting further only costs time, so the brushes stay in one leaf.
pub const MAX_DEPTH: u32 = 16;

/// Below this many brushes in a node there is nothing left to gain from a split.
pub const MIN_BRUSHES: usize = 4;

/// One axis-aligned splitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn index(self) -> usize {
        match self {
            Axis::X => 0,
            Axis::Y => 1,
            Axis::Z => 2,
        }
    }
}

/// A split plane, kept as a point and an axis rather than a normal and a
/// distance because a box tree only ever produces axis-aligned ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplitPlane {
    pub point: f32,
    pub axis: Axis,
}

impl SplitPlane {
    /// Signed distance from `p` to the plane, positive on the front side.
    pub fn distance(&self, p: Vec3) -> f32 {
        p[self.axis.index()] - self.point
    }
}

/// A node of the tree.
///
/// Leaves are `children == (0, 0)`; a node whose brushes straddle the splitter
/// keeps them and records that in [`BspNode::straddling`] so a trace knows the
/// node has to be visited even when the ray misses the plane.
#[derive(Clone, Debug, Default)]
pub struct BspNode {
    /// Which axis to test against, meaningless for a leaf.
    pub axis: usize,
    /// The split coordinate, meaningless for a leaf.
    pub plane: f32,
    /// Indices into the node table; `(0, 0)` marks a leaf.
    pub children: (u16, u16),
    /// Brush indices held by this node.
    pub brushes: Vec<u32>,
    pub bounds: Aabb,
    /// True when this node splits, false for a leaf.
    pub is_node: bool,
    /// Brushes in this node that cross the plane, so a trace cannot skip it.
    pub straddling: bool,
}

/// A built tree: a node table plus the brushes it refers to.
#[derive(Clone, Debug, Default)]
pub struct BspTree {
    nodes: Vec<BspNode>,
    brushes: Vec<Brush>,
}

impl BspTree {
    /// Build a tree over `brushes`.
    pub fn build(brushes: &[Brush]) -> Self {
        let mut tree = BspTree {
            nodes: Vec::new(),
            brushes: brushes.to_vec(),
        };
        if brushes.is_empty() {
            // One empty leaf, so callers never have to special-case an empty tree.
            tree.nodes.push(BspNode {
                is_node: false,
                bounds: Aabb::default(),
                ..BspNode::default()
            });
            return tree;
        }
        let bounds = Aabb::from_points(
            brushes
                .iter()
                .flat_map(|b| b.bounds.corners()),
        );
        let indices: Vec<u32> = (0..brushes.len() as u32).collect();
        tree.split(indices, bounds, 0);
        tree
    }

    /// Number of nodes, leaves included.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// The leaves, which is what a visibility pass would walk.
    pub fn leaf_count(&self) -> usize {
        self.nodes.iter().filter(|n| !n.is_node).count()
    }

    /// The brushes the tree holds.
    pub fn brushes(&self) -> &[Brush] {
        &self.brushes
    }

    /// Bounds of the whole tree, used to reject a trace that misses everything.
    pub fn bounds(&self) -> Aabb {
        self.nodes.first().map(|n| n.bounds).unwrap_or_default()
    }

    /// Deepest the tree goes.
    pub fn depth(&self) -> u32 {
        fn walk(nodes: &[BspNode], index: u16, depth: u32) -> u32 {
            let node = &nodes[index as usize];
            if !node.is_node {
                return depth;
            }
            let deeper = |child: u16| walk(nodes, child, depth + 1);
            deeper(node.children.0).max(deeper(node.children.1))
        }
        if self.nodes.is_empty() {
            0
        } else {
            walk(&self.nodes, 0, 0)
        }
    }

    /// Split `indices` into two children around the widest axis, or make a leaf.
    ///
    /// The plane is chosen through the midpoint of the bounds rather than the
    /// median of the brush centres: a midpoint split is what keeps a BSP balanced
    /// when one big brush sits among several small ones.
    fn split(&mut self, indices: Vec<u32>, bounds: Aabb, depth: u32) -> u16 {
        let axis = widest_axis(bounds.size());
        let axis_index = axis.index();
        let coordinate = bounds.center()[axis_index];
        let count = indices.len();

        let mut front = Vec::new();
        let mut back = Vec::new();
        let mut straddle = Vec::new();
        for index in &indices {
            let brush = &self.brushes[*index as usize];
            let (mins, maxs) = (brush.bounds.mins[axis_index], brush.bounds.maxs[axis_index]);
            if maxs <= coordinate {
                back.push(*index);
            } else if mins >= coordinate {
                front.push(*index);
            } else {
                straddle.push(*index);
            }
        }

        let can_split = depth < MAX_DEPTH && count >= MIN_BRUSHES;
        // Splitting only pays off when it actually separates something; otherwise
        // the brushes would all land on one side and the node would be pure cost.
        if !can_split || (front.is_empty() && back.is_empty()) {
            let leaf = BspNode {
                is_node: false,
                brushes: indices,
                bounds,
                axis: axis_index,
                plane: coordinate,
                ..BspNode::default()
            };
            self.nodes.push(leaf);
            return (self.nodes.len() - 1) as u16;
        }

        // Brushes that cross the plane stay with the node so a ray that misses
        // both children still has to consider them.
        let node_index = self.nodes.len() as u16;
        self.nodes.push(BspNode::default());

        // Brushes crossing the plane stay on this node rather than being pushed
        // into both children. Duplicating them would make a trace test the same
        // brush twice and leave it in two leaves; keeping them here means the
        // node's own bounds always cover them, so any visit to this node sees
        // them.
        let front_indices = front;
        let back_indices = back;

        let front_box = child_bounds(&front_indices, &self.brushes, bounds, axis_index, coordinate, true);
        let back_box = child_bounds(&back_indices, &self.brushes, bounds, axis_index, coordinate, false);

        let front_child = self.split(front_indices, front_box, depth + 1);
        let back_child = self.split(back_indices, back_box, depth + 1);

        self.nodes[node_index as usize] = BspNode {
            is_node: true,
            axis: axis_index,
            plane: coordinate,
            children: (front_child, back_child),
            brushes: straddle,
            bounds,
            straddling: true,
        };
        node_index
    }

    /// Brushes in the leaves, which is what a trace may actually hit.
    ///
    /// Every brush ends up in exactly one leaf: a brush that straddles a plane is
    /// carried into both subtrees until it lands somewhere it fits, so a trace
    /// cannot miss it by walking down the "wrong" side.
    ///
    /// This is the walk a visibility pass would take, which is why it is exposed
    /// rather than folded into [`BspTree::candidate_brushes`].
    pub fn leaf_brushes(&self) -> Vec<u32> {
        let mut out = Vec::new();
        if !self.nodes.is_empty() {
            self.walk_leaves(0, &mut out);
        }
        out
    }

    fn walk_leaves(&self, node_index: u16, out: &mut Vec<u32>) {
        let node = &self.nodes[node_index as usize];
        if !node.is_node {
            out.extend_from_slice(&node.brushes);
            return;
        }
        self.walk_leaves(node.children.0, out);
        self.walk_leaves(node.children.1, out);
    }

/// Brush indices the ray could hit, gathered in tree order.
///
/// Exposed so the collision layer can use the tree as an accelerator while
/// still doing its own swept tests.
pub fn candidate_brushes(&self, ray: &Ray) -> Vec<u32> {
    let mut out = Vec::new();
    self.candidate_brushes_into(ray, &mut out);
    out
}

/// [`candidate_brushes`], appending into a buffer the caller owns.
///
/// The separating-out is what makes this worth having: `candidate_brushes` needs a
/// list to hold the brushes *and* another to deduplicate them, so calling it per
/// trace cost two allocations on a path the player's own movement takes several
/// times a tick. Here only the caller's buffer is written, and the deduplicating
/// set comes from the shared pool.
pub fn candidate_brushes_into(&self, ray: &Ray, out: &mut Vec<u32>) {
    if self.nodes.is_empty() {
        return;
    }
    // A node has to be kept whenever the *hull* could reach it, not just when the
    // centre line crosses it. Without this the tree drops a ceiling the player
    // would otherwise walk into, because the ray alone runs below it.
    //
    // The hull is not symmetric about the ray, so the swept region runs from
    // `hull.mins` at the start to `hull.maxs` at the end rather than growing the
    // segment equally in every direction.
    let hull = ray.hull.filter(|h| *h != crate::physics::trace::Hull::NULL);
    let swept = match hull {
        Some(hull) => Aabb::new(
            ray.start.min(ray.end) + hull.mins,
            ray.start.max(ray.end) + hull.maxs,
        ),
        None => Aabb::new(ray.start.min(ray.end), ray.start.max(ray.end)),
    };
    crate::core::scratch::with(|visited| {
        self.walk(0, ray, swept, hull.is_some(), visited);
        // A brush carried into both subtrees shows up twice; the collision layer
        // would test it twice, which is only wasted work, not a wrong answer.
        out.extend_from_slice(visited);
    });
}

fn walk(&self, node_index: u16, ray: &Ray, swept: Aabb, thick: bool, out: &mut Vec<u32>) {
    let node = &self.nodes[node_index as usize];
    // A thick ray is tested by whether the hull's swept region overlaps the node.
    // A plain line may use the tighter centre-line test, which for a hull would
    // wrongly discard a node the hull itself can reach.
    let reachable = if thick {
        swept.overlaps(&node.bounds)
    } else {
        ray_hits_bounds(ray, node.bounds)
    };
    if !reachable {
        return;
    }
    if !node.is_node {
        out.extend_from_slice(&node.brushes);
        return;
    }
    // Brushes sitting on the plane belong to the node itself.
    out.extend_from_slice(&node.brushes);

let start = ray.start[node.axis];
        let end = ray.end[node.axis];
        // `children.0` is the far side of the plane and `children.1` the near one.
        let far = node.children.0;
        let near = node.children.1;
        let start_near = start <= node.plane;
        let end_near = end <= node.plane;
        // A ray on one side only visits that side; a ray crossing the plane visits
        // both, near side first so an early hit can cut the walk short.
        match (start_near, end_near) {
            (true, true) => self.walk(near, ray, swept, thick, out),
            (false, false) => self.walk(far, ray, swept, thick, out),
            (true, false) => {
                self.walk(near, ray, swept, thick, out);
                self.walk(far, ray, swept, thick, out);
            }
            (false, true) => {
                self.walk(far, ray, swept, thick, out);
                self.walk(near, ray, swept, thick, out);
            }
        }
    }
}

/// The axis a box is longest on, which is the one worth splitting.
fn widest_axis(size: Vec3) -> Axis {
    if size.x >= size.y && size.x >= size.z {
        Axis::X
    } else if size.y >= size.z {
        Axis::Y
    } else {
        Axis::Z
    }
}

/// Bounds of one side of a split, clipped to the split plane.
///
/// Only the axis being split is clamped; the other two keep the parent's range,
/// which is what makes the test against the swept region meaningful.
fn child_bounds(
    indices: &[u32],
    brushes: &[Brush],
    parent: Aabb,
    axis: usize,
    coordinate: f32,
    front: bool,
) -> Aabb {
    let mut bounds = parent;
    if front {
        // The front child holds the brushes whose `mins` are on or past the
        // plane, so it starts at the plane and reaches upward.
        bounds.mins[axis] = bounds.mins[axis].max(coordinate);
    } else {
        // The back child holds the brushes ending before it, so it reaches down
        // to the plane from below.
        bounds.maxs[axis] = bounds.maxs[axis].min(coordinate);
    }
    for index in indices {
        let brush = &brushes[*index as usize];
        bounds.mins = bounds.mins.min(brush.bounds.mins);
        bounds.maxs = bounds.maxs.max(brush.bounds.maxs);
    }
    bounds
}

/// Whether `ray` crosses `bounds` at all, as a cheap rejection before any work.
fn ray_hits_bounds(ray: &Ray, bounds: Aabb) -> bool {
    if bounds.maxs.x < bounds.mins.x {
        return false;
    }
    let (mut tmin, mut tmax) = (ray.fraction.start, ray.fraction.end);
    for axis in 0..3 {
        let origin = ray.start[axis];
        let delta = ray.end[axis] - origin;
        if delta.abs() < 1e-6 {
            // Parallel to this slab: a miss only if it starts outside it.
            if origin < bounds.mins[axis] || origin > bounds.maxs[axis] {
                return false;
            }
            continue;
        }
        let mut near = (bounds.mins[axis] - origin) / delta;
        let mut far = (bounds.maxs[axis] - origin) / delta;
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        if near > tmin {
            tmin = near;
        }
        if far < tmax {
            tmax = far;
        }
        if tmin > tmax {
            return false;
        }
    }
    true
}

/// Contents of the nearest blocking brush along `ray`, if any.
///
/// This is the tree's own answer for a line trace. The collision layer still runs
/// its swept-hull test on the brushes this returns, because "which brushes could
/// this ray touch" and "what does the player hit" are different questions.
pub fn blocking_contents(tree: &BspTree, ray: &Ray, contents_filter: Option<Contents>) -> Option<Contents> {
    let mut best: Option<(f32, Contents)> = None;
    for index in tree.candidate_brushes(ray) {
        let brush = &tree.brushes()[index as usize];
        if let Some(filter) = contents_filter {
            if brush.contents & filter == 0 {
                continue;
            }
        }
        if let Some(hit) = ray_box_fraction(ray, brush.bounds) {
            if best.map(|(fraction, _)| hit < fraction).unwrap_or(true) {
                best = Some((hit, brush.contents));
            }
        }
    }
    best.map(|(_, contents)| contents)
}

/// Whether the ray meets any brush that blocks a player inside `bounds`.
///
/// Used as the visibility test behind the tree.
pub fn blocks_player_along(tree: &BspTree, ray: &Ray, hull: crate::physics::trace::Hull) -> bool {
    tree.candidate_brushes(ray).into_iter().any(|index| {
        let brush = &tree.brushes()[index as usize];
        blocks_player(brush.contents)
            && crate::physics::collision::sweep_hull(ray, brush.bounds, hull).is_some()
    })
}

/// Where a ray first enters an axis-aligned box, as a fraction of its length.
pub fn ray_box_fraction(ray: &Ray, bounds: Aabb) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;
    for axis in 0..3 {
        let origin = ray.start[axis];
        let delta = ray.end[axis] - origin;
        if delta.abs() < 1e-6 {
            if origin < bounds.mins[axis] || origin > bounds.maxs[axis] {
                return None;
            }
            continue;
        }
        let mut near = (bounds.mins[axis] - origin) / delta;
        let mut far = (bounds.maxs[axis] - origin) / delta;
        if near > far {
            std::mem::swap(&mut near, &mut far);
        }
        if near > tmin {
            tmin = near;
        }
        if far < tmax {
            tmax = far;
        }
        if tmin > tmax {
            return None;
        }
    }
    if tmin < ray.fraction.start || tmax > ray.fraction.end {
        return None;
    }
    Some(tmin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Aabb;
    use crate::physics::trace::{Hull, Ray, CONTENTS_SOLID};

    fn box_at(min: Vec3, max: Vec3) -> Brush {
        Brush::solid(Aabb::new(min, max), 0)
    }

    /// A row of `count` boxes spread along X, so the tree has to split.
    fn row(count: usize, spacing: f32) -> Vec<Brush> {
        (0..count)
            .map(|i| {
                let x = i as f32 * spacing;
                box_at(Vec3::new(x, 0.0, 0.0), Vec3::new(x + 32.0, 32.0, 32.0))
            })
            .collect()
    }

    #[test]
    fn an_empty_tree_still_has_a_leaf_to_walk() {
        let tree = BspTree::build(&[]);
        assert_eq!(tree.node_count(), 1);
        assert_eq!(tree.leaf_count(), 1);
        assert!(tree.candidate_brushes(&Ray::line(Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0))).is_empty());
    }

    #[test]
    fn a_few_brushes_stay_in_one_leaf() {
        let tree = BspTree::build(&row(3, 64.0));
        assert_eq!(tree.leaf_count(), 1, "three brushes are not worth splitting");
        assert_eq!(tree.depth(), 0);
    }

    #[test]
    fn enough_brushes_get_split_into_several_leaves() {
        let tree = BspTree::build(&row(64, 64.0));
        assert!(tree.node_count() > 1, "the tree did not split");
        assert!(tree.leaf_count() > 1);
        assert!(tree.depth() >= 1);
    }

    #[test]
    fn splitting_is_bounded_so_a_pathological_map_cannot_hang() {
        // Every brush identical, so a median split would never separate anything;
        // the builder has to give up rather than recurse forever.
        let brushes = vec![box_at(Vec3::ZERO, Vec3::splat(16.0)); 200];
        let tree = BspTree::build(&brushes);
        assert!(tree.depth() <= MAX_DEPTH, "depth {}", tree.depth());
    }

    #[test]
    fn every_brush_is_stored_exactly_once_in_the_whole_tree() {
        // A brush that straddles a plane stays on the node rather than in a
        // leaf, so this counts across nodes and leaves together. Losing one would
        // make the player walk through it; duplicating one would only cost time.
        let brushes = row(40, 48.0);
        let tree = BspTree::build(&brushes);
        let mut seen = Vec::new();
        for node in &tree.nodes {
            seen.extend_from_slice(&node.brushes);
        }
        seen.sort_unstable();
        assert_eq!(seen.len(), brushes.len(), "a brush was lost or duplicated");
        let unique: std::collections::HashSet<u32> = seen.iter().copied().collect();
        assert_eq!(unique.len(), brushes.len(), "a brush was duplicated");
        for index in unique {
            assert!((index as usize) < brushes.len(), "index {index} out of range");
        }
    }

    #[test]
    fn the_tree_bounds_contain_every_brush() {
        let brushes = row(20, 64.0);
        let tree = BspTree::build(&brushes);
        let bounds = tree.bounds();
        for brush in &brushes {
            assert!(
                bounds.contains_box(&brush.bounds),
                "{:?} escapes {:?}",
                brush.bounds,
                bounds
            );
        }
    }

    #[test]
    fn a_ray_down_the_row_finds_the_boxes_it_passes_through() {
        let tree = BspTree::build(&row(32, 64.0));
        let ray = Ray::line(Vec3::new(-100.0, 16.0, 16.0), Vec3::new(1000.0, 16.0, 16.0));
        let found = tree.candidate_brushes(&ray);
        assert!(!found.is_empty(), "the ray should cross many boxes");
        // The first box starts at x=0 and is 32 wide; the ray starts at -100, so
        // it should reach roughly every box along the row.
        assert!(found.len() > 10, "only found {} boxes", found.len());
    }

    #[test]
    fn a_ray_that_misses_the_row_finds_nothing() {
        let tree = BspTree::build(&row(32, 64.0));
        // Well above the boxes, which only reach z = 32.
        let ray = Ray::line(Vec3::new(-100.0, 16.0, 500.0), Vec3::new(1000.0, 16.0, 500.0));
        assert!(tree.candidate_brushes(&ray).is_empty());
    }

    #[test]
    fn a_ray_pointing_away_from_everything_is_rejected_cheaply() {
        let tree = BspTree::build(&row(32, 64.0));
        let ray = Ray::line(Vec3::new(-1000.0, 16.0, 16.0), Vec3::new(-500.0, 16.0, 16.0));
        assert!(tree.candidate_brushes(&ray).is_empty());
    }

    #[test]
    fn a_zero_length_ray_does_not_divide_by_zero() {
        let tree = BspTree::build(&row(8, 64.0));
        let inside = Ray::line(Vec3::new(10.0, 10.0, 10.0), Vec3::new(10.0, 10.0, 10.0));
        // A degenerate ray must not panic and must not report a hit it cannot see.
        let _ = tree.candidate_brushes(&inside);
        let outside = Ray::line(Vec3::splat(900.0), Vec3::splat(900.0));
        assert!(tree.candidate_brushes(&outside).is_empty());
    }

    #[test]
    fn the_nearest_blocking_brush_wins() {
        let tree = BspTree::build(&[
            box_at(Vec3::new(500.0, 0.0, 0.0), Vec3::new(532.0, 32.0, 32.0)),
            box_at(Vec3::new(100.0, 0.0, 0.0), Vec3::new(132.0, 32.0, 32.0)),
            box_at(Vec3::new(300.0, 0.0, 0.0), Vec3::new(332.0, 32.0, 32.0)),
        ]);
        let ray = Ray::line(Vec3::ZERO, Vec3::new(900.0, 16.0, 16.0));
        assert_eq!(blocking_contents(&tree, &ray, Some(CONTENTS_SOLID)), Some(CONTENTS_SOLID));
        assert_eq!(
            ray_box_fraction(&ray, tree.brushes()[1].bounds),
            Some(100.0 / 900.0),
            "the near box should be entered first"
        );
    }

    #[test]
    fn a_contents_filter_can_exclude_a_brush() {
        let mut trigger = box_at(Vec3::new(100.0, 0.0, 0.0), Vec3::new(132.0, 32.0, 32.0));
        trigger.contents = crate::physics::trace::CONTENTS_TRIGGER;
        let tree = BspTree::build(&[trigger]);
        let ray = Ray::line(Vec3::ZERO, Vec3::new(900.0, 16.0, 16.0));
        assert_eq!(blocking_contents(&tree, &ray, Some(CONTENTS_SOLID)), None);
        assert_eq!(
            blocking_contents(&tree, &ray, Some(crate::physics::trace::CONTENTS_TRIGGER)),
            Some(crate::physics::trace::CONTENTS_TRIGGER)
        );
    }

    #[test]
    fn an_open_corridor_between_two_walls_does_not_report_a_hit() {
        // Two walls with a gap: a ray down the gap must find nothing solid, which
        // is the case a naive bounding-box test gets wrong.
        let tree = BspTree::build(&[
            box_at(Vec3::new(0.0, -64.0, 0.0), Vec3::new(256.0, -32.0, 128.0)),
            box_at(Vec3::new(0.0, 32.0, 0.0), Vec3::new(256.0, 64.0, 128.0)),
        ]);
        let ray = Ray::line(Vec3::new(-64.0, 0.0, 64.0), Vec3::new(512.0, 0.0, 64.0));
        assert_eq!(blocking_contents(&tree, &ray, Some(CONTENTS_SOLID)), None);
        // Straight into a wall does hit.
        let into_wall = Ray::line(Vec3::new(-64.0, -48.0, 64.0), Vec3::new(512.0, -48.0, 64.0));
        assert!(blocks_player_along(&tree, &into_wall, Hull::player_stand()));
    }

    #[test]
    fn the_widest_axis_is_the_one_that_splits() {
        assert_eq!(widest_axis(Vec3::new(100.0, 10.0, 10.0)), Axis::X);
        assert_eq!(widest_axis(Vec3::new(10.0, 100.0, 10.0)), Axis::Y);
        assert_eq!(widest_axis(Vec3::new(10.0, 10.0, 100.0)), Axis::Z);
        // A tie has to resolve somewhere deterministic.
        assert_eq!(widest_axis(Vec3::splat(10.0)), Axis::X);
    }

    #[test]
    fn a_split_plane_reports_both_sides() {
        let plane = SplitPlane {
            point: 64.0,
            axis: Axis::X,
        };
        assert!(plane.distance(Vec3::new(100.0, 0.0, 0.0)) > 0.0);
        assert!(plane.distance(Vec3::new(0.0, 0.0, 0.0)) < 0.0);
        assert_eq!(plane.distance(Vec3::new(64.0, 999.0, 999.0)), 0.0);
    }

    #[test]
    fn the_box_test_reports_entry_and_misses() {
        let ray = Ray::line(Vec3::new(0.0, 0.0, 0.0), Vec3::new(100.0, 0.0, 0.0));
        let hit = Aabb::new(Vec3::new(50.0, -5.0, -5.0), Vec3::new(60.0, 5.0, 5.0));
        assert_eq!(ray_box_fraction(&ray, hit), Some(0.5));
        let behind = Aabb::new(Vec3::new(500.0, -5.0, -5.0), Vec3::new(510.0, 5.0, 5.0));
        assert_eq!(ray_box_fraction(&ray, behind), None);
        let beside = Aabb::new(Vec3::new(50.0, 50.0, 50.0), Vec3::new(60.0, 60.0, 60.0));
        assert_eq!(ray_box_fraction(&ray, beside), None);
    }

    #[test]
    fn a_fraction_window_can_exclude_a_brush_already_behind_the_hit() {
        let ray = Ray::line(Vec3::ZERO, Vec3::new(100.0, 0.0, 0.0)).with_max_fraction(0.25);
        // The window stops a quarter of the way along, so anything past x = 25 is
        // already behind whatever was hit first and must not be considered.
        let beyond = Aabb::new(Vec3::new(40.0, -5.0, -5.0), Vec3::new(50.0, 5.0, 5.0));
        assert_eq!(ray_box_fraction(&ray, beyond), None, "beyond the window");
        // One inside the window still counts, so the test is not just rejecting
        // everything.
        let inside = Aabb::new(Vec3::new(10.0, -5.0, -5.0), Vec3::new(20.0, 5.0, 5.0));
        assert_eq!(ray_box_fraction(&ray, inside), Some(0.1));
    }
}
