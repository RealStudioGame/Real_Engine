use super::vec3::Vec3;

/// Column-major 4x4 matrix stored as four Vec4 columns, laid out for direct
/// upload to a D3D11 constant buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4(pub [f32; 16]);

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    pub const IDENTITY: Mat4 = Mat4([
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
    ]);

    pub const ZERO: Mat4 = Mat4([0.0; 16]);

    #[inline]
    pub const fn from_cols(x: [f32; 4], y: [f32; 4], z: [f32; 4], w: [f32; 4]) -> Self {
        Mat4([
            x[0], y[0], z[0], w[0], //
            x[1], y[1], z[1], w[1], //
            x[2], y[2], z[2], w[2], //
            x[3], y[3], z[3], w[3],
        ])
    }

    #[inline]
    pub const fn cols(&self) -> ([f32; 4], [f32; 4], [f32; 4], [f32; 4]) {
        (
            [self.0[0], self.0[4], self.0[8], self.0[12]],
            [self.0[1], self.0[5], self.0[9], self.0[13]],
            [self.0[2], self.0[6], self.0[10], self.0[14]],
            [self.0[3], self.0[7], self.0[11], self.0[15]],
        )
    }

    /// Row vector multiply: `v * m`, the convention used by Source's matrices.
    #[inline]
    pub fn mul_vec4(&self, v: [f32; 4]) -> [f32; 4] {
        let m = &self.0;
        [
            v[0] * m[0] + v[1] * m[4] + v[2] * m[8] + v[3] * m[12],
            v[0] * m[1] + v[1] * m[5] + v[2] * m[9] + v[3] * m[13],
            v[0] * m[2] + v[1] * m[6] + v[2] * m[10] + v[3] * m[14],
            v[0] * m[3] + v[1] * m[7] + v[2] * m[11] + v[3] * m[15],
        ]
    }

    #[inline]
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        let r = self.mul_vec4([p.x, p.y, p.z, 1.0]);
        Vec3::new(r[0], r[1], r[2])
    }

    #[inline]
    pub fn transform_dir(&self, v: Vec3) -> Vec3 {
        let r = self.mul_vec4([v.x, v.y, v.z, 0.0]);
        Vec3::new(r[0], r[1], r[2])
    }

    /// `self * rhs`, both treated as row-vector matrices.
    pub fn mul(&self, rhs: &Mat4) -> Mat4 {
        let mut out = [0.0f32; 16];
        let (a, b) = (self.0, rhs.0);
        for r in 0..4 {
            for c in 0..4 {
                out[r * 4 + c] = a[r * 4] * b[c]
                    + a[r * 4 + 1] * b[4 + c]
                    + a[r * 4 + 2] * b[8 + c]
                    + a[r * 4 + 3] * b[12 + c];
            }
        }
        Mat4(out)
    }

    /// Build a rotation+translation matrix from basis vectors and origin.
    ///
    /// The basis vectors occupy the first three columns and the origin the last,
    /// which is the layout `mul_vec4` reads: `result[j] = p.x * m[j] + p.y *
    /// m[4 + j] + p.z * m[8 + j] + m[12 + j]`.
    pub fn from_basis(right: Vec3, up: Vec3, forward: Vec3, origin: Vec3) -> Mat4 {
        Mat4([
            right.x, up.x, forward.x, 0.0, //
            right.y, up.y, forward.y, 0.0, //
            right.z, up.z, forward.z, 0.0, //
            origin.x, origin.y, origin.z, 1.0,
        ])
    }

    /// Source `MatrixTranslation`.
    pub fn translation(t: Vec3) -> Mat4 {
        let mut m = Mat4::IDENTITY;
        m.0[12] = t.x;
        m.0[13] = t.y;
        m.0[14] = t.z;
        m
    }

    /// Source `MatrixScaling`.
    pub fn scaling(s: Vec3) -> Mat4 {
        Mat4::from_cols(
            [s.x, 0.0, 0.0, 0.0],
            [0.0, s.y, 0.0, 0.0],
            [0.0, 0.0, s.z, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        )
    }

    /// Rotation about the X axis (roll), radians.
    pub fn rotation_x(rad: f32) -> Mat4 {
        let (s, c) = rad.sin_cos();
        Mat4::from_cols(
            [1.0, 0.0, 0.0, 0.0],
            [0.0, c, s, 0.0],
            [0.0, -s, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        )
    }

    /// Rotation about the Y axis (yaw), radians. Yaw 0 faces +X, matching Source.
    pub fn rotation_y(rad: f32) -> Mat4 {
        let (s, c) = rad.sin_cos();
        Mat4::from_cols(
            [c, 0.0, -s, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [s, 0.0, c, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        )
    }

    /// Rotation about the Z axis (pitch in Source's Z-up world), radians.
    pub fn rotation_z(rad: f32) -> Mat4 {
        let (s, c) = rad.sin_cos();
        Mat4::from_cols(
            [c, s, 0.0, 0.0],
            [-s, c, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        )
    }

    /// General inverse. Falls back to identity for singular matrices.
    pub fn inverse(&self) -> Mat4 {
        let m = &self.0;
        let mut inv = [0.0f32; 16];

        inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15]
            + m[9] * m[7] * m[14]
            + m[13] * m[6] * m[11]
            - m[13] * m[7] * m[10];
        inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15]
            - m[8] * m[7] * m[14]
            - m[12] * m[6] * m[11]
            + m[12] * m[7] * m[10];
        inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15]
            + m[8] * m[7] * m[13]
            + m[12] * m[5] * m[11]
            - m[12] * m[7] * m[9];
        inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14]
            - m[8] * m[6] * m[13]
            - m[12] * m[5] * m[10]
            + m[12] * m[6] * m[9];
        inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15]
            - m[9] * m[3] * m[14]
            - m[13] * m[2] * m[11]
            + m[13] * m[3] * m[10];
        inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15]
            + m[8] * m[3] * m[14]
            + m[12] * m[2] * m[11]
            - m[12] * m[3] * m[10];
        inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15]
            - m[8] * m[3] * m[13]
            - m[12] * m[1] * m[11]
            + m[12] * m[3] * m[9];
        inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14]
            + m[8] * m[2] * m[13]
            + m[12] * m[1] * m[10]
            - m[12] * m[2] * m[9];
        inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15]
            + m[5] * m[3] * m[14]
            + m[13] * m[2] * m[7]
            - m[13] * m[3] * m[6];
        inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15]
            - m[4] * m[3] * m[14]
            - m[12] * m[2] * m[7]
            + m[12] * m[3] * m[6];
        inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15]
            + m[4] * m[3] * m[13]
            + m[12] * m[1] * m[7]
            - m[12] * m[3] * m[5];
        inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14]
            - m[4] * m[2] * m[13]
            - m[12] * m[1] * m[6]
            + m[12] * m[2] * m[5];
        inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11]
            - m[5] * m[3] * m[10]
            - m[9] * m[2] * m[7]
            + m[9] * m[3] * m[6];
        inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11]
            + m[4] * m[3] * m[10]
            + m[8] * m[2] * m[7]
            - m[8] * m[3] * m[6];
        inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11]
            - m[4] * m[3] * m[9]
            - m[8] * m[1] * m[7]
            + m[8] * m[3] * m[5];
        inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10]
            + m[4] * m[2] * m[9]
            + m[8] * m[1] * m[6]
            - m[8] * m[2] * m[5];

        let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
        if det.abs() < 1e-12 {
            return Mat4::IDENTITY;
        }
        let inv_det = 1.0 / det;
        for v in inv.iter_mut() {
            *v *= inv_det;
        }
        Mat4(inv)
    }

    /// Source `MatrixLookAtLH`: builds a view matrix from eye/forward/up.
    ///
    /// Left-handed world means `right = forward x up`, and with Z up and +X
    /// forward the right axis is -Y.
    pub fn look_at_lh(eye: Vec3, forward: Vec3, up: Vec3) -> Mat4 {
        let f = forward.normalize_or(Vec3::new(1.0, 0.0, 0.0));
        let mut r = f.cross(up);
        if r.length_squared() < 1e-12 {
            // Forward is parallel to up, so pick any perpendicular world axis.
            r = f.cross(Vec3::new(0.0, 0.0, 1.0));
        }
        let r = r.normalize_or(Vec3::new(0.0, -1.0, 0.0));
        let u = r.cross(f);
        // The basis vectors are the first three columns and the eye offset the
        // last, matching the layout `mul_vec4` reads. Building the array literally
        // keeps that placement obvious; `from_cols` would transpose the basis and
        // drop the translation into the unused `w` row.
        Mat4([
            r.x,
            u.x,
            f.x,
            0.0, //
            r.y,
            u.y,
            f.y,
            0.0, //
            r.z,
            u.z,
            f.z,
            0.0, //
            -eye.dot(r),
            -eye.dot(u),
            -eye.dot(f),
            1.0,
        ])
    }

    /// Left-handed perspective projection with D3D's [0,1] depth range.
    pub fn perspective_lh(fov_y_deg: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
        let f = 1.0 / (fov_y_deg.to_radians() * 0.5).tan();
        let h = f / aspect.max(1e-6);
        Mat4([
            h,
            0.0,
            0.0,
            0.0, //
            0.0,
            f,
            0.0,
            0.0, //
            0.0,
            0.0,
            far / (far - near),
            1.0, //
            0.0,
            0.0,
            -far * near / (far - near),
            0.0,
        ])
    }

    /// Left-handed orthographic projection with D3D's [0,1] depth range.
    pub fn ortho_lh(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Mat4 {
        Mat4([
            2.0 / (right - left),
            0.0,
            0.0,
            0.0,
            0.0,
            2.0 / (top - bottom),
            0.0,
            0.0,
            0.0,
            0.0,
            1.0 / (far - near),
            0.0,
            -(right + left) / (right - left),
            -(top + bottom) / (top - bottom),
            near / (near - far),
            1.0,
        ])
    }
}

impl std::ops::Mul for Mat4 {
    type Output = Mat4;
    #[inline]
    fn mul(self, rhs: Mat4) -> Mat4 {
        Mat4::mul(&self, &rhs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::vec3::Vec3;

    #[test]
    fn translation_moves_point() {
        let m = Mat4::translation(Vec3::new(10.0, 0.0, 5.0));
        let p = m.transform_point(Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(p, Vec3::new(11.0, 2.0, 8.0));
    }

    #[test]
    fn inverse_roundtrip() {
        let m = Mat4::translation(Vec3::new(3.0, -4.0, 5.0))
            .mul(&Mat4::rotation_y(0.7))
            .mul(&Mat4::rotation_z(0.3));
        let inv = m.inverse();
        let p = Vec3::new(12.0, 5.0, -7.0);
        let q = m.transform_point(p);
        let r = inv.transform_point(q);
        assert!((r - p).length() < 1e-3, "{r} != {p}");
    }

    #[test]
    fn perspective_projects_forward_to_near() {
        let proj = Mat4::perspective_lh(90.0, 1.0, 1.0, 100.0);
        let clip = proj.mul_vec4([0.0, 0.0, 1.0, 1.0]);
        let w = clip[3];
        assert!((w - 1.0).abs() < 1e-5);
        let ndc_z = clip[2] / w;
        assert!((ndc_z - 0.0).abs() < 1e-4, "ndc_z={ndc_z}");
    }

    #[test]
    fn view_matrix_faces_forward() {
        let eye = Vec3::new(0.0, 0.0, 100.0);
        let view = Mat4::look_at_lh(eye, Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 1.0));
        // View space is Z-forward with the origin at the eye, so a point 10 units
        // ahead maps to (0, 0, 10) no matter how high the eye itself sits.
        let seen = view.transform_point(eye + Vec3::new(10.0, 0.0, 0.0));
        assert!(seen.x.abs() < 1e-4, "{seen}");
        assert!(seen.y.abs() < 1e-4, "{seen}");
        assert!((seen.z - 10.0).abs() < 1e-4, "{seen}");
    }

    #[test]
    fn look_at_lh_puts_right_on_negative_y() {
        let view = Mat4::look_at_lh(
            Vec3::ZERO,
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
        );
        // World +Y is the player's left in a Z-up left-handed world, so it lands
        // on the negative view X axis.
        let seen = view.transform_point(Vec3::new(0.0, 8.0, 0.0));
        assert!((seen.x + 8.0).abs() < 1e-4, "{seen}");
        assert!(seen.y.abs() < 1e-4 && seen.z.abs() < 1e-4, "{seen}");
    }

    #[test]
    fn look_at_lh_translates_an_off_axis_eye() {
        // An eye on an axis has a zero component in every basis vector, which
        // hides a misplaced translation. This one does not.
        let eye = Vec3::new(10.0, 20.0, 30.0);
        let forward = Vec3::new(0.5, -0.3, -0.2).normalize_or(Vec3::new(1.0, 0.0, 0.0));
        let view = Mat4::look_at_lh(eye, forward, Vec3::new(0.0, 0.0, 1.0));
        let seen = view.transform_point(eye);
        assert!(
            seen.length() < 1e-3,
            "eye should map to the origin, got {seen}"
        );
    }

    #[test]
    fn from_basis_keeps_the_origin() {
        let m = Mat4::from_basis(
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, 1.0),
            Vec3::new(4.0, -5.0, 6.0),
        );
        assert_eq!(m.transform_point(Vec3::ZERO), Vec3::new(4.0, -5.0, 6.0));
    }
}
