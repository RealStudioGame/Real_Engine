//! Axis-aligned world brush.
//!
//! World geometry in this engine is a list of axis-aligned boxes, the same
//! building block Source uses for its BSP leaf brushes and `func_detail` volumes.
//! Keeping brushes as AABBs makes the swept-hull trace a closed-form interval
//! intersection instead of a triangle walk.

use crate::math::{Aabb, Vec3};
use crate::physics::trace::{blocks_player, Contents};

/// One outward-facing half-space plane of a convex Source BSP brush.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BrushPlane {
    pub normal: Vec3,
    pub dist: f32,
}

/// A solid volume in the world.
#[derive(Clone, Debug, PartialEq)]
pub struct Brush {
    /// Model-space bounds, axis aligned.
    pub bounds: Aabb,
    /// Surface contents, see `CONTENTS_*`.
    pub contents: Contents,
    /// Surface material index, used by the renderer.
    pub material: u16,
    /// Owning entity; `Some` for brush entities, `None` for worldspawn geometry.
    pub entity: Option<u16>,
    /// Surface light level, 0..1.
    pub light: f32,
    /// Exact convex collision planes for compiled Source BSP brushes. Empty for AABBs.
    pub collision_planes: Vec<BrushPlane>,
}

impl Brush {
    pub fn new(bounds: Aabb, contents: Contents) -> Self {
        Self {
            bounds,
            contents,
            material: 0,
            entity: None,
            light: 1.0,
            collision_planes: Vec::new(),
        }
    }

    pub fn solid(bounds: Aabb, material: u16) -> Self {
        Self::new(bounds, crate::physics::trace::CONTENTS_SOLID).with_material(material)
    }

    pub fn with_material(mut self, material: u16) -> Self {
        self.material = material;
        self
    }

    /// Attach the original convex planes from a compiled Source BSP brush.
    pub fn with_collision_planes(mut self, planes: Vec<BrushPlane>) -> Self {
        self.collision_planes = planes;
        self
    }

    pub fn with_entity(mut self, entity: u16) -> Self {
        self.entity = Some(entity);
        self
    }

    pub fn with_light(mut self, light: f32) -> Self {
        self.light = light.clamp(0.0, 1.0);
        self
    }

    #[inline]
    pub fn blocks_player(&self) -> bool {
        blocks_player(self.contents)
    }

    /// World bounds including any entity offset.
    #[inline]
    pub fn world_bounds(&self) -> Aabb {
        self.bounds
    }

    /// Distance from `p` to the box surface, 0 if inside. Used for trigger brushes.
    pub fn distance_to(&self, p: Vec3) -> f32 {
        let closest = self.bounds.closest_point(p);
        (p - closest).length()
    }
}

/// A brush that has been rotated about its own origin, as produced by
/// `func_rotating` in Source. Collision uses the AABB of the rotation, while the
/// renderer walks the original box so visuals stay accurate for small angles.
#[derive(Clone, Copy, Debug)]
pub struct TransformBrush {
    pub yaw: f32,
}

/// Broad-phase entry: a world-space AABB plus the index of the brush in the
/// collision world's brush list.
#[derive(Clone, Copy, Debug)]
pub struct BoundsEntry {
    pub bounds: Aabb,
    pub brush: u32,
}

/// Uniform grid over the world used to accelerate broad phase. Source uses BSP
/// vis trees for this; a flat grid behaves similarly for map-sized play spaces.
pub struct BroadPhase {
    cell_size: f32,
    origin: Vec3,
    dims: [usize; 3],
    cells: Vec<Vec<u32>>,
    brushes: Vec<Aabb>,
}

impl Default for BroadPhase {
    fn default() -> Self {
        Self {
            cell_size: 64.0,
            origin: Vec3::ZERO,
            dims: [1, 1, 1],
            cells: vec![Vec::new()],
            brushes: Vec::new(),
        }
    }
}

impl BroadPhase {
    pub fn build(brushes: &[Brush]) -> Self {
        let mut bp = Self {
            cell_size: 64.0,
            origin: Vec3::ZERO,
            dims: [1, 1, 1],
            cells: Vec::new(),
            brushes: Vec::with_capacity(brushes.len()),
        };
        bp.rebuild(brushes);
        bp
    }

    /// Recompute the grid for a new set of brushes.
    pub fn rebuild(&mut self, brushes: &[Brush]) {
        self.brushes = brushes.iter().map(|b| b.bounds).collect();
        if self.brushes.is_empty() {
            self.cells = vec![Vec::new()];
            self.dims = [1, 1, 1];
            return;
        }

        let mut mins = self.brushes[0].mins;
        let mut maxs = self.brushes[0].maxs;
        for b in &self.brushes {
            mins = mins.min(b.mins);
            maxs = maxs.max(b.maxs);
        }
        // Pad so the outer shell always has room.
        mins -= Vec3::splat(self.cell_size);
        maxs += Vec3::splat(self.cell_size);
        self.origin = mins;

        let size = maxs - mins;
        for axis in 0..3 {
            let d = (size.to_array()[axis] / self.cell_size).ceil() as usize;
            self.dims[axis] = d.clamp(1, 256);
        }

        let total = self.dims[0] * self.dims[1] * self.dims[2];
        self.cells = vec![Vec::new(); total];

        for (i, b) in self.brushes.iter().enumerate() {
            let lo = self.cell_index(b.mins);
            let hi = self.cell_index(b.maxs);
            for z in lo[2]..=hi[2] {
                for y in lo[1]..=hi[1] {
                    for x in lo[0]..=hi[0] {
                        let ci = self.flat_index(x, y, z);
                        self.cells[ci].push(i as u32);
                    }
                }
            }
        }

        for cell in &mut self.cells {
            cell.sort_unstable();
            cell.dedup();
        }
    }

    fn cell_index(&self, p: Vec3) -> [usize; 3] {
        let d = p - self.origin;
        [
            ((d.x / self.cell_size).floor().max(0.0) as usize).min(self.dims[0] - 1),
            ((d.y / self.cell_size).floor().max(0.0) as usize).min(self.dims[1] - 1),
            ((d.z / self.cell_size).floor().max(0.0) as usize).min(self.dims[2] - 1),
        ]
    }

    fn flat_index(&self, x: usize, y: usize, z: usize) -> usize {
        (z * self.dims[1] + y) * self.dims[0] + x
    }

    /// Collect candidate brush indices overlapping `box`, appending unique ids.
    pub fn query(&self, box_ref: &Aabb, out: &mut Vec<u32>) {
        out.clear();
        if self.brushes.is_empty() {
            return;
        }
        let lo = self.cell_index(box_ref.mins);
        let hi = self.cell_index(box_ref.maxs);
        for z in lo[2]..=hi[2] {
            for y in lo[1]..=hi[1] {
                for x in lo[0]..=hi[0] {
                    let ci = self.flat_index(x, y, z);
                    out.extend_from_slice(&self.cells[ci]);
                }
            }
        }
        // A brush spanning several cells is inserted once per cell.
        out.sort_unstable();
        out.dedup();
    }

    /// Total occupied cells, for diagnostics.
    pub fn occupied_cells(&self) -> usize {
        self.cells.iter().filter(|c| !c.is_empty()).count()
    }

    /// Grid dimensions, for diagnostics.
    pub fn dims(&self) -> [usize; 3] {
        self.dims
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::vec3::Vec3;
    use crate::physics::trace::CONTENTS_SOLID;

    #[test]
    fn query_finds_overlapping_brush() {
        let brushes = vec![
            Brush::solid(Aabb::new(Vec3::ZERO, Vec3::new(32.0, 32.0, 32.0)), 0),
            Brush::solid(Aabb::new(Vec3::splat(1000.0), Vec3::splat(1032.0)), 1),
        ];
        let bp = BroadPhase::build(&brushes);
        let mut hits = Vec::new();
        bp.query(&Aabb::new(Vec3::splat(-8.0), Vec3::splat(8.0)), &mut hits);
        assert_eq!(hits, vec![0]);
    }

    #[test]
    fn query_dedupes_brushes_spanning_cells() {
        let brushes = vec![Brush::new(
            Aabb::new(Vec3::ZERO, Vec3::splat(256.0)),
            CONTENTS_SOLID,
        )];
        let bp = BroadPhase::build(&brushes);
        let mut hits = Vec::new();
        bp.query(
            &Aabb::new(Vec3::splat(-32.0), Vec3::splat(288.0)),
            &mut hits,
        );
        assert_eq!(hits, vec![0]);
    }

    #[test]
    fn empty_world_is_safe() {
        let bp = BroadPhase::build(&[]);
        let mut hits = Vec::new();
        bp.query(&Aabb::default(), &mut hits);
        assert!(hits.is_empty());
    }

    #[test]
    fn distance_to_returns_zero_inside() {
        let b = Brush::solid(Aabb::new(Vec3::ZERO, Vec3::splat(8.0)), 0);
        assert_eq!(b.distance_to(Vec3::splat(4.0)), 0.0);
        assert!((b.distance_to(Vec3::new(12.0, 4.0, 4.0)) - 4.0).abs() < 1e-5);
    }
}
