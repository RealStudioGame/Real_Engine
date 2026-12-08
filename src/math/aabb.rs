use super::vec3::Vec3;

/// Axis-aligned bounding box. Source calls this `CBaseTrace`-friendly `mins`/`maxs`
/// pair; here it is a value type with the usual helpers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    pub mins: Vec3,
    pub maxs: Vec3,
}

impl Default for Aabb {
    fn default() -> Self {
        Self::new(Vec3::ZERO, Vec3::ZERO)
    }
}

impl Aabb {
    pub const fn new(mins: Vec3, maxs: Vec3) -> Self {
        Self { mins, maxs }
    }

    /// Box centred on `center` with full size `size`.
    pub fn from_center_size(center: Vec3, size: Vec3) -> Self {
        let half = size * 0.5;
        Self::new(center - half, center + half)
    }

    /// Smallest box containing all points.
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Self {
        let mut it = points.into_iter();
        let first = match it.next() {
            Some(p) => p,
            None => return Self::default(),
        };
        let mut mins = first;
        let mut maxs = first;
        for p in it {
            mins = mins.min(p);
            maxs = maxs.max(p);
        }
        Self::new(mins, maxs)
    }

    #[inline]
    pub fn center(&self) -> Vec3 {
        (self.mins + self.maxs) * 0.5
    }

    #[inline]
    pub fn size(&self) -> Vec3 {
        self.maxs - self.mins
    }

    #[inline]
    pub fn half_size(&self) -> Vec3 {
        self.size() * 0.5
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        self.maxs.x >= self.mins.x && self.maxs.y >= self.mins.y && self.maxs.z >= self.mins.z
    }

    /// Grow the box by `amount` on every side.
    #[inline]
    pub fn expanded(&self, amount: Vec3) -> Self {
        Self::new(self.mins - amount, self.maxs + amount)
    }

    /// Grow uniformly on each axis (Source's `Expand`).
    #[inline]
    pub fn expand_uniform(&self, amount: f32) -> Self {
        Self::new(
            self.mins - Vec3::splat(amount),
            self.maxs + Vec3::splat(amount),
        )
    }

    /// Expand by a symmetric hull extents pair.
    #[inline]
    pub fn expand_by_hull(&self, hull_min: Vec3, hull_max: Vec3) -> Self {
        Self::new(
            self.mins - hull_max.abs(),
            self.maxs + hull_max.abs().max(hull_min.abs()),
        )
    }

    #[inline]
    pub fn contains_point(&self, p: Vec3) -> bool {
        p.x >= self.mins.x
            && p.x <= self.maxs.x
            && p.y >= self.mins.y
            && p.y <= self.maxs.y
            && p.z >= self.mins.z
            && p.z <= self.maxs.z
    }

    #[inline]
    pub fn contains_box(&self, o: &Aabb) -> bool {
        self.contains_point(o.mins) && self.contains_point(o.maxs)
    }

    /// Share volume. Touching faces do not count, which is what collision needs:
    /// a hull resting exactly on a floor is not inside it.
    pub fn overlaps(&self, o: &Aabb) -> bool {
        self.mins.x < o.maxs.x
            && self.maxs.x > o.mins.x
            && self.mins.y < o.maxs.y
            && self.maxs.y > o.mins.y
            && self.mins.z < o.maxs.z
            && self.maxs.z > o.mins.z
    }

    /// Inclusive overlap, used for touch tests where resting contact counts.
    pub fn overlaps_inclusive(&self, o: &Aabb) -> bool {
        self.mins.x <= o.maxs.x
            && self.maxs.x >= o.mins.x
            && self.mins.y <= o.maxs.y
            && self.maxs.y >= o.mins.y
            && self.mins.z <= o.maxs.z
            && self.maxs.z >= o.mins.z
    }

    /// Closest point inside the box to `p`.
    #[inline]
    pub fn closest_point(&self, p: Vec3) -> Vec3 {
        p.clamp(self.mins, self.maxs)
    }

    /// Approximate bounding sphere, useful for culling.
    #[inline]
    pub fn bounding_radius(&self) -> f32 {
        self.half_size().length()
    }

    /// The 8 corners.
    pub fn corners(&self) -> [Vec3; 8] {
        [
            Vec3::new(self.mins.x, self.mins.y, self.mins.z),
            Vec3::new(self.maxs.x, self.mins.y, self.mins.z),
            Vec3::new(self.mins.x, self.maxs.y, self.mins.z),
            Vec3::new(self.maxs.x, self.maxs.y, self.mins.z),
            Vec3::new(self.mins.x, self.mins.y, self.maxs.z),
            Vec3::new(self.maxs.x, self.mins.y, self.maxs.z),
            Vec3::new(self.mins.x, self.maxs.y, self.maxs.z),
            Vec3::new(self.maxs.x, self.maxs.y, self.maxs.z),
        ]
    }

    /// Translate in place, Source's `Translate`.
    #[inline]
    pub fn translated(&self, delta: Vec3) -> Self {
        Self::new(self.mins + delta, self.maxs + delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contains_point_boundaries() {
        let b = Aabb::new(Vec3::new(-1.0, -1.0, -1.0), Vec3::new(1.0, 1.0, 1.0));
        assert!(b.contains_point(Vec3::ZERO));
        assert!(b.contains_point(Vec3::new(1.0, 1.0, 1.0)));
        assert!(!b.contains_point(Vec3::new(1.1, 0.0, 0.0)));
    }

    #[test]
    fn from_points_is_tight() {
        let b = Aabb::from_points([
            Vec3::new(1.0, 5.0, -2.0),
            Vec3::new(-4.0, 2.0, 7.0),
            Vec3::new(0.0, -1.0, 3.0),
        ]);
        assert_eq!(b.mins, Vec3::new(-4.0, -1.0, -2.0));
        assert_eq!(b.maxs, Vec3::new(1.0, 5.0, 7.0));
    }

    #[test]
    fn closest_point_clamps() {
        let b = Aabb::new(Vec3::ZERO, Vec3::new(2.0, 2.0, 2.0));
        assert_eq!(
            b.closest_point(Vec3::new(5.0, -5.0, 1.0)),
            Vec3::new(2.0, 0.0, 1.0)
        );
    }

    #[test]
    fn overlaps_touching_boxes() {
        // Boxes that merely touch faces do not share volume, so `overlaps` is false.
        let a = Aabb::new(Vec3::ZERO, Vec3::splat(1.0));
        let b = Aabb::new(Vec3::splat(1.0), Vec3::splat(2.0));
        assert!(!a.overlaps(&b));
        assert!(a.overlaps_inclusive(&b));
    }
}
