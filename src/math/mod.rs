// Real Engine math library.
// Conventions follow Source engine: Z-up, left-handed, angles are (pitch, yaw, roll) in degrees.

pub mod aabb;
pub mod angle;
pub mod mat4;
pub mod quat;
pub mod vec3;

pub use aabb::Aabb;
pub use angle::QAngle;
pub use mat4::Mat4;
pub use quat::Quat;
pub use vec3::{Vec3, DOWN, FORWARD, LEFT, ONE, RIGHT, UP, ZERO};

pub const PI: f32 = std::f32::consts::PI;
pub const DEG2RAD: f32 = PI / 180.0;
pub const RAD2DEG: f32 = 180.0 / PI;

#[inline]
pub fn deg2rad(deg: f32) -> f32 {
    deg * DEG2RAD
}

#[inline]
pub fn rad2deg(rad: f32) -> f32 {
    rad * RAD2DEG
}

/// Clamp `v` into [lo, hi].
#[inline]
pub fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// Linear interpolation, `t` is not clamped.
#[inline]
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Shortest-path angular difference in degrees, result in (-180, 180].
#[inline]
pub fn angle_diff(a: f32, b: f32) -> f32 {
    let mut d = (b - a) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    }
    if d <= -180.0 {
        d += 360.0;
    }
    d
}

/// Frame-rate independent exponential smoothing factor.
#[inline]
pub fn lerp_factor(target_rate: f32, dt: f32) -> f32 {
    if target_rate <= 0.0 {
        return 1.0;
    }
    1.0 - (-target_rate * dt).exp()
}
