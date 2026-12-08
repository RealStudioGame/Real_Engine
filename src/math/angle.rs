use super::{clamp, rad2deg, vec3::Vec3, Mat4, Quat, DEG2RAD};

/// Euler angles in Source's order: (pitch, yaw, roll) in degrees.
/// Source uses a Z-up world, so pitch rotates around Y and yaw around Z.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QAngle {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl QAngle {
    pub const ZERO: QAngle = QAngle::new(0.0, 0.0, 0.0);

    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }

    pub const fn from_vec(v: Vec3) -> Self {
        Self::new(v.x, v.y, v.z)
    }

    #[inline]
    pub fn to_vec(self) -> Vec3 {
        Vec3::new(self.pitch, self.yaw, self.roll)
    }

    /// Normalize each component into [0, 360) and clamp pitch to [-89, 89] like Source.
    pub fn normalized(self) -> Self {
        Self {
            pitch: clamp(norm180(self.pitch), -89.0, 89.0),
            yaw: norm360(self.yaw),
            roll: norm360(self.roll),
        }
    }

    pub fn forward(self) -> Vec3 {
        basis(self).0
    }

    pub fn right(self) -> Vec3 {
        basis(self).1
    }

    pub fn up(self) -> Vec3 {
        basis(self).2
    }

    /// Flat 2D forward in the XY plane, used for wish directions.
    pub fn flat_forward(self) -> Vec3 {
        let yaw = self.yaw * DEG2RAD;
        Vec3::new(yaw.cos(), yaw.sin(), 0.0)
    }

    pub fn flat_right(self) -> Vec3 {
        // The same sign as [`Self::right`] at pitch and roll zero. Getting this
        // backwards would not fail loudly: it would silently swap strafing, so the
        // two are pinned together by a test below.
        let yaw = self.yaw * DEG2RAD;
        Vec3::new(yaw.sin(), -yaw.cos(), 0.0)
    }

    /// Yaw-only version, Source's `QAngle::NormalizeYaw` / `EyeAngles().y`.
    pub fn flat(self) -> Self {
        Self::new(0.0, self.yaw, 0.0)
    }

    pub fn to_quat(self) -> Quat {
        let n = self.normalized();
        let (sp, cp) = (n.pitch * DEG2RAD).sin_cos();
        let (sy, cy) = (n.yaw * DEG2RAD).sin_cos();
        let (sr, cr) = (n.roll * DEG2RAD).sin_cos();
        Quat::new(
            sr * cp * cy - cr * sp * sy,
            -cr * sp * cy - sr * cp * sy,
            cr * cp * sy + sr * sp * cy,
            cr * cp * cy - sr * sp * sy,
        )
    }

    pub fn to_mat4(self) -> Mat4 {
        let (f, r, u) = basis(self);
        Mat4::from_basis(r, u, f, Vec3::ZERO)
    }

    /// Interpolate along the shortest path, matching Source's angle lerp.
    pub fn lerp(self, o: Self, t: f32) -> Self {
        Self {
            pitch: self.pitch + super::angle_diff(self.pitch, o.pitch) * t,
            yaw: self.yaw + super::angle_diff(self.yaw, o.yaw) * t,
            roll: self.roll + super::angle_diff(self.roll, o.roll) * t,
        }
    }

    pub fn length(self) -> f32 {
        self.to_vec().length()
    }

    pub fn length_squared(self) -> f32 {
        self.to_vec().length_squared()
    }

    /// Decompose a direction vector into angles. Assumes no roll.
    pub fn from_forward(fwd: Vec3) -> Self {
        let f = fwd.normalize_or(Vec3::new(1.0, 0.0, 0.0));
        let yaw = rad2deg(f.y.atan2(f.x));
        let pitch = rad2deg((f.z).clamp(-1.0, 1.0).asin());
        Self::new(-pitch, yaw, 0.0)
    }
}

#[inline]
fn norm360(v: f32) -> f32 {
    v - 360.0 * (v / 360.0).floor()
}

/// Wrap into [-180, 180).
#[inline]
fn norm180(v: f32) -> f32 {
    let mut d = v % 360.0;
    if d >= 180.0 {
        d -= 360.0;
    }
    if d < -180.0 {
        d += 360.0;
    }
    d
}

/// Build the world basis for a set of angles in a Z-up world.
///
/// Yaw turns around +Z (yaw 0 faces +X), pitch tilts up/down (positive looks down,
/// matching Source), and roll spins the pair around the forward axis. The frame is
/// orthonormal with `up == right x forward`.
pub fn basis(a: QAngle) -> (Vec3, Vec3, Vec3) {
    let n = a.normalized();
    let (sp, cp) = (n.pitch * DEG2RAD).sin_cos();
    let (sy, cy) = (n.yaw * DEG2RAD).sin_cos();

    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    // Right stays horizontal under pitch, matching the look angles of a player.
    let r0 = Vec3::new(sy, -cy, 0.0);
    let u0 = r0.cross(forward);

    let (sr, cr) = (n.roll * DEG2RAD).sin_cos();
    let right = r0 * cr - u0 * sr;
    let up = u0 * cr + r0 * sr;

    (forward, right, up)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_yaw_faces_positive_x() {
        assert_eq!(QAngle::ZERO.forward(), Vec3::new(1.0, 0.0, 0.0));
    }

    #[test]
    fn yaw_90_faces_positive_y() {
        let f = QAngle::new(0.0, 90.0, 0.0).forward();
        assert!((f - Vec3::new(0.0, 1.0, 0.0)).length() < 1e-5);
    }

    #[test]
    fn basis_is_orthonormal() {
        let (f, r, u) = basis(QAngle::new(23.0, 71.0, -14.0));
        assert!((f.length() - 1.0).abs() < 1e-4);
        assert!((r.length() - 1.0).abs() < 1e-4);
        assert!((u.length() - 1.0).abs() < 1e-4);
        assert!(f.dot(r).abs() < 1e-4);
        assert!(f.dot(u).abs() < 1e-4);
        assert!(r.dot(u).abs() < 1e-4);
        // Up is the right vector crossed with forward.
        assert!((r.cross(f) - u).length() < 1e-4);
    }

    #[test]
    fn pitch_tilts_forward_without_rolling_right() {
        let (_, r, _) = basis(QAngle::new(-30.0, 45.0, 0.0));
        assert!(
            (r - Vec3::new(supercos_45(), -supercos_45(), 0.0)).length() < 1e-4,
            "{r}"
        );
        let (f, _, _) = basis(QAngle::new(-30.0, 0.0, 0.0));
        assert!(f.z > 0.0, "negative pitch should look up, got {f}");
    }

    fn supercos_45() -> f32 {
        (45.0f32.to_radians()).cos()
    }

    #[test]
    fn the_flat_vectors_agree_with_the_basis_at_zero_pitch() {
        // Movement uses the flat pair so that looking up cannot aim the walk. That
        // only works if the flat pair is the basis with the pitch taken out, and not
        // its mirror: a mirrored right vector swaps strafing without any error.
        for yaw in [0.0f32, 45.0, 90.0, 137.0, -80.0] {
            let angles = QAngle::new(0.0, yaw, 0.0);
            let (forward, right, _) = basis(angles);
            assert!(
                (angles.flat_forward() - forward).length() < 1e-5,
                "yaw {yaw}: flat_forward {} vs forward {forward}",
                angles.flat_forward()
            );
            assert!(
                (angles.flat_right() - right).length() < 1e-5,
                "yaw {yaw}: flat_right {} vs right {right}",
                angles.flat_right()
            );
        }
    }

    #[test]
    fn the_flat_vectors_have_no_height() {
        let looking_up = QAngle::new(-80.0, 30.0, 0.0);
        assert!(
            looking_up.forward().z.abs() > 0.9,
            "the 3D forward should tilt up"
        );
        assert_eq!(looking_up.flat_forward().z, 0.0);
        assert_eq!(looking_up.flat_right().z, 0.0);
    }

    #[test]
    fn forward_angles_roundtrip() {
        let a = QAngle::new(-31.0, 118.0, 0.0);
        let b = QAngle::from_forward(a.forward());
        assert!((a.forward() - b.forward()).length() < 1e-3);
    }

    #[test]
    fn normalized_wraps_yaw() {
        assert!((QAngle::new(0.0, 370.0, 0.0).normalized().yaw - 10.0).abs() < 1e-3);
        assert!((QAngle::new(0.0, -10.0, 0.0).normalized().yaw - 350.0).abs() < 1e-3);
    }
}
