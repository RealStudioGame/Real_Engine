use std::ops::{
    Add, AddAssign, Div, DivAssign, Mul, MulAssign, Neg, Sub, SubAssign,
};

/// 3-component float vector. Used for positions, velocities and normals.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

pub const fn vec3(x: f32, y: f32, z: f32) -> Vec3 {
    Vec3 { x, y, z }
}

pub const ZERO: Vec3 = Vec3::ZERO;
pub const ONE: Vec3 = Vec3::ONE;
pub const UP: Vec3 = Vec3::UP;
pub const DOWN: Vec3 = Vec3::DOWN;
pub const FORWARD: Vec3 = Vec3::FORWARD;
pub const RIGHT: Vec3 = Vec3::RIGHT;
pub const LEFT: Vec3 = Vec3::LEFT;

impl Vec3 {
    pub const ZERO: Vec3 = Vec3::new(0.0, 0.0, 0.0);
    pub const ONE: Vec3 = Vec3::new(1.0, 1.0, 1.0);
    pub const UP: Vec3 = Vec3::new(0.0, 0.0, 1.0);
    pub const DOWN: Vec3 = Vec3::new(0.0, 0.0, -1.0);
    /// Forward in a Source-style world: yaw 0 looks along +X.
    pub const FORWARD: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    pub const RIGHT: Vec3 = Vec3::new(0.0, -1.0, 0.0);
    pub const LEFT: Vec3 = Vec3::new(0.0, 1.0, 0.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub const fn splat(v: f32) -> Self {
        Self {
            x: v,
            y: v,
            z: v,
        }
    }

    pub const fn from(v: [f32; 3]) -> Self {
        Self {
            x: v[0],
            y: v[1],
            z: v[2],
        }
    }

    #[inline]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    pub fn cross(self, o: Self) -> Self {
        Self {
            x: self.y * o.z - self.z * o.y,
            y: self.z * o.x - self.x * o.z,
            z: self.x * o.y - self.y * o.x,
        }
    }

    #[inline]
    pub fn length_squared(self) -> f32 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f32 {
        self.length_squared().sqrt()
    }

    /// Horizontal length, Source's `Vector::Length2D`.
    #[inline]
    pub fn length_2d(self) -> f32 {
        self.x.hypot(self.y)
    }

    #[inline]
    pub fn length_squared_2d(self) -> f32 {
        self.x * self.x + self.y * self.y
    }

    /// Horizontal speed when treated as a velocity.
    #[inline]
    pub fn speed_2d(self) -> f32 {
        self.length_2d()
    }

    #[inline]
    pub fn distance(self, o: Self) -> f32 {
        (self - o).length()
    }

    #[inline]
    pub fn distance_squared(self, o: Self) -> f32 {
        (self - o).length_squared()
    }

    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        let l = self.length();
        if l > f32::EPSILON {
            self / l
        } else {
            ZERO
        }
    }

    #[inline]
    pub fn normalize_or(self, fallback: Self) -> Self {
        let l = self.length();
        if l > f32::EPSILON {
            self / l
        } else {
            fallback
        }
    }

    #[inline]
    pub fn abs(self) -> Self {
        Self::new(self.x.abs(), self.y.abs(), self.z.abs())
    }

    #[inline]
    pub fn min(self, o: Self) -> Self {
        Self::new(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }

    #[inline]
    pub fn max(self, o: Self) -> Self {
        Self::new(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }

    #[inline]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }

    /// Clamp vector length to `max`.
    #[inline]
    pub fn clamp_length(self, max: f32) -> Self {
        let l = self.length();
        if l > max && l > f32::EPSILON {
            self * (max / l)
        } else {
            self
        }
    }

    /// Snap to the hull grid; used by Source's `CHull::SnapPosition`.
    #[inline]
    pub fn snap_to_grid(self, grid: f32) -> Self {
        Self::new(
            (self.x / grid).round() * grid,
            (self.y / grid).round() * grid,
            (self.z / grid).round() * grid,
        )
    }

    /// True when all components are finite.
    #[inline]
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    pub fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    /// Component of `self` along `dir`, where `dir` must be unit length.
    #[inline]
    pub fn scale_along(self, dir: Self) -> f32 {
        self.dot(dir)
    }

    /// Remove the component of `self` parallel to `dir` (unit length).
    #[inline]
    pub fn reject_from(self, dir: Self) -> Self {
        self - dir * self.dot(dir)
    }
}

impl From<[f32; 3]> for Vec3 {
    fn from(v: [f32; 3]) -> Self {
        Self::from(v)
    }
}

impl From<(f32, f32, f32)> for Vec3 {
    fn from(v: (f32, f32, f32)) -> Self {
        Self::new(v.0, v.1, v.2)
    }
}

impl Add for Vec3 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl AddAssign for Vec3 {
    #[inline]
    fn add_assign(&mut self, o: Self) {
        *self = *self + o;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl SubAssign for Vec3 {
    #[inline]
    fn sub_assign(&mut self, o: Self) {
        *self = *self - o;
    }
}

impl Mul<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn mul(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}

impl MulAssign<f32> for Vec3 {
    #[inline]
    fn mul_assign(&mut self, s: f32) {
        self.x *= s;
        self.y *= s;
        self.z *= s;
    }
}

impl DivAssign<f32> for Vec3 {
    #[inline]
    fn div_assign(&mut self, s: f32) {
        self.x /= s;
        self.y /= s;
        self.z /= s;
    }
}

impl Mul<Vec3> for f32 {
    type Output = Vec3;
    #[inline]
    fn mul(self, v: Vec3) -> Vec3 {
        v * self
    }
}

impl Div<f32> for Vec3 {
    type Output = Self;
    #[inline]
    fn div(self, s: f32) -> Self {
        Self::new(self.x / s, self.y / s, self.z / s)
    }
}

impl Neg for Vec3 {
    type Output = Self;
    #[inline]
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

impl std::fmt::Display for Vec3 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:.2} {:.2} {:.2}", self.x, self.y, self.z)
    }
}

/// Component access by axis index, with `0 = X`, `1 = Y`, `2 = Z`.
///
/// Axis-indexed code appears wherever a loop runs over world axes, such as face
/// construction and per-axis sweeps, and named access there would need a match
/// that this already expresses.
impl std::ops::Index<usize> for Vec3 {
    type Output = f32;

    #[inline]
    fn index(&self, index: usize) -> &f32 {
        match index {
            0 => &self.x,
            1 => &self.y,
            2 => &self.z,
            _ => panic!("Vec3 axis {index} is out of range, expected 0..3"),
        }
    }
}

impl std::ops::IndexMut<usize> for Vec3 {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut f32 {
        match index {
            0 => &mut self.x,
            1 => &mut self.y,
            2 => &mut self.z,
            _ => panic!("Vec3 axis {index} is out of range, expected 0..3"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_and_normalize() {
        let v = Vec3::new(3.0, 4.0, 0.0);
        assert_eq!(v.length(), 5.0);
        assert_eq!(v.normalize_or_zero(), Vec3::new(0.6, 0.8, 0.0));
    }

    #[test]
    fn zero_vector_normalize_is_zero() {
        assert_eq!(ZERO.normalize_or(ZERO), ZERO);
    }

    #[test]
    fn cross_is_orthogonal() {
        let a = Vec3::new(1.0, 0.0, 0.0);
        let b = Vec3::new(0.0, 1.0, 0.0);
        let c = a.cross(b);
        assert_eq!(c, Vec3::new(0.0, 0.0, 1.0));
        assert_eq!(a.dot(c), 0.0);
    }

    #[test]
    fn clamp_length_limits_speed() {
        let v = Vec3::new(0.0, 0.0, 100.0);
        assert_eq!(v.clamp_length(50.0).length(), 50.0);
    }

    #[test]
    fn snap_to_grid() {
        let v = Vec3::new(0.3, 1.4, -0.2);
        assert_eq!(v.snap_to_grid(0.1), Vec3::new(0.3, 1.4, -0.2));
    }
}