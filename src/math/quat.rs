use super::vec3::Vec3;

/// Quaternion (x, y, z, w).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Quat = Quat::new(0.0, 0.0, 0.0, 1.0);

    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    #[inline]
    pub fn length_squared(self) -> f32 {
        self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w
    }

    #[inline]
    pub fn length(self) -> f32 {
        self.length_squared().sqrt()
    }

    #[inline]
    pub fn normalize_or_identity(self) -> Self {
        let l = self.length();
        if l > f32::EPSILON {
            Self::new(self.x / l, self.y / l, self.z / l, self.w / l)
        } else {
            Self::IDENTITY
        }
    }

    pub fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    /// Component-wise difference, used by tests and debug tooling.
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z, self.w - o.w)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z, self.w + o.w)
    }

    pub fn mul_quat(self, o: Self) -> Self {
        Self::new(
            self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
            self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
        )
    }

    #[inline]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        // v + 2 * cross(q.xyz, cross(q.xyz, v) + q.w * v)
        let qv = Vec3::new(self.x, self.y, self.z);
        let t = qv.cross(v) * 2.0;
        v + t * self.w + qv.cross(t)
    }

    pub fn from_axis_angle(axis: Vec3, radians: f32) -> Self {
        let a = axis.normalize_or(Vec3::new(0.0, 0.0, 1.0));
        let (s, c) = (radians * 0.5).sin_cos();
        Self::new(a.x * s, a.y * s, a.z * s, c)
    }

    pub fn slerp(self, o: Self, t: f32) -> Self {
        let a = self.normalize_or_identity();
        let mut b = o.normalize_or_identity();
        let mut cosom = a.x * b.x + a.y * b.y + a.z * b.z + a.w * b.w;
        if cosom < 0.0 {
            cosom = -cosom;
            b = Quat::new(-b.x, -b.y, -b.z, -b.w);
        }
        let (c0, c1) = if cosom > 0.9995 {
            // Nearly parallel: fall back to linear blend.
            (1.0 - t, t)
        } else {
            let omega = cosom.clamp(-1.0, 1.0).acos();
            let sinom = omega.sin();
            (((1.0 - t) * omega).sin() / sinom, (t * omega).sin() / sinom)
        };
        Quat::new(
            a.x * c0 + b.x * c1,
            a.y * c0 + b.y * c1,
            a.z * c0 + b.z * c1,
            a.w * c0 + b.w * c1,
        )
        .normalize_or_identity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotate_90_degrees_about_z() {
        let q = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), std::f32::consts::FRAC_PI_2);
        let v = q.rotate(Vec3::new(1.0, 0.0, 0.0));
        assert!((v - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-5, "{v}");
    }

    #[test]
    fn identity_leaves_vector() {
        let v = Vec3::new(3.0, -2.0, 7.0);
        assert_eq!(Quat::IDENTITY.rotate(v), v);
    }

    #[test]
    fn slerp_endpoints() {
        let a = Quat::IDENTITY;
        let b = Quat::from_axis_angle(Vec3::new(0.0, 0.0, 1.0), 1.0);
        assert!(a.slerp(b, 0.0).sub(a).length() < 1e-5);
        assert!(a.slerp(b, 1.0).sub(b).length() < 1e-4);
    }
}
