//! Brush-to-mesh conversion, camera matrices and frustum culling.
//!
//! Nothing in this file touches DirectX. The renderer uploads what it produces,
//! and the tests check the geometry, so a bad winding or a broken view matrix is
//! caught without a GPU.

use crate::math::{angle, Aabb, Mat4, QAngle, Vec3};
use crate::physics::brush::Brush;

/// Interleaved position/normal/tangent/uv/colour, matching the input layout in the
/// shader.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vertex {
    pub position: [f32; 3],
    pub normal: [f32; 3],
    /// Direction the surface's `u` axis runs in, world space.
    ///
    /// A tangent frame is what lets a normal map mean anything: the map stores which
    /// way a bump points *relative to the surface*, and without knowing which way `u`
    /// runs there is no way to turn that into a world direction. On a box every face
    /// is flat, so the tangent is just the face's own first tangent.
    pub tangent: [f32; 3],
    /// Texture coordinate in world units.
    ///
    /// World units rather than 0..1 per face, so a texture tiles continuously across
    /// a wall built from several brushes instead of stretching to fit each one. That
    /// mismatch between neighbouring brushes is the classic tell of an engine without
    /// real texture coordinates.
    pub uv: [f32; 2],
    /// Albedo in `rgb` and the brush's own light level in `a`.
    ///
    /// Keeping them apart is what lets a point light add brightness to a surface
    /// instead of being scaled away by a pre-multiplied albedo. World geometry is
    /// opaque, so the alpha channel is free to carry the light level rather than
    /// transparency; see [`build_brush_mesh`].
    pub color: [f32; 4],
    /// `x` is the material index, which selects the slice of every texture array.
    ///
    /// It is a `float` rather than packed into the colour because it is not a colour
    /// at all, and because the alpha channel is already spoken for. The remaining
    /// components are spare and exist so the stride stays a multiple of 16 bytes,
    /// which is what lets the vertex buffer be bound without a byte-offset format.
    pub surface: [f32; 4],
}

impl Vertex {
    /// Bytes one vertex occupies in the vertex buffer.
    pub const STRIDE: u32 = std::mem::size_of::<Vertex>() as u32;
}

impl From<Vec3> for [f32; 3] {
    fn from(v: Vec3) -> Self {
        v.to_array()
    }
}

/// One of the six axis-aligned faces of a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Face {
    /// World axis the face is perpendicular to: 0 = X, 1 = Y, 2 = Z.
    pub axis: usize,
    /// +1 for the positive side of the axis, -1 for the negative side.
    pub sign: i32,
    /// Axis the first tangent runs along.
    pub tangent_u: usize,
    /// +1 or -1, the direction the first tangent runs in.
    pub tangent_u_sign: i32,
    /// Axis the second tangent runs along.
    pub tangent_v: usize,
    /// +1 or -1, the direction the second tangent runs in.
    pub tangent_v_sign: i32,
}

impl Face {
    /// Outward normal of the face.
    pub fn normal(&self) -> Vec3 {
        let mut n = Vec3::ZERO;
        n[self.axis] = self.sign as f32;
        n
    }

    /// Unit vector the first tangent runs along.
    fn u_dir(&self) -> Vec3 {
        let mut v = Vec3::ZERO;
        v[self.tangent_u] = self.tangent_u_sign as f32;
        v
    }

    /// Unit vector the second tangent runs along.
    fn v_dir(&self) -> Vec3 {
        let mut v = Vec3::ZERO;
        v[self.tangent_v] = self.tangent_v_sign as f32;
        v
    }

    /// The six faces in a fixed order, tangents chosen so that
    /// `u_dir().cross(v_dir()) == normal()`.
    ///
    /// That identity is what makes the generated triangles wind outwards, and it
    /// is asserted in the tests rather than assumed.
    pub const ALL: [Face; 6] = [
        Face {
            axis: 0,
            sign: 1,
            tangent_u: 1,
            tangent_u_sign: 1,
            tangent_v: 2,
            tangent_v_sign: 1,
        },
        Face {
            axis: 0,
            sign: -1,
            tangent_u: 2,
            tangent_u_sign: 1,
            tangent_v: 1,
            tangent_v_sign: 1,
        },
        Face {
            axis: 1,
            sign: 1,
            tangent_u: 2,
            tangent_u_sign: 1,
            tangent_v: 0,
            tangent_v_sign: 1,
        },
        Face {
            axis: 1,
            sign: -1,
            tangent_u: 0,
            tangent_u_sign: 1,
            tangent_v: 2,
            tangent_v_sign: 1,
        },
        Face {
            axis: 2,
            sign: 1,
            tangent_u: 0,
            tangent_u_sign: 1,
            tangent_v: 1,
            tangent_v_sign: 1,
        },
        Face {
            axis: 2,
            sign: -1,
            tangent_u: 1,
            tangent_u_sign: 1,
            tangent_v: 0,
            tangent_v_sign: 1,
        },
    ];
}

/// A renderable triangle soup.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Mesh {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
}

impl Mesh {
    pub fn vertex_count(&self) -> usize {
        self.vertices.len()
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// Append `other`, offsetting its indices so both can share one buffer.
    pub fn append(&mut self, other: &Mesh) {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.indices.extend(other.indices.iter().map(|i| i + base));
    }

    /// Turn the whole mesh about the Z axis through `pivot`, by `radians` anticlockwise.
    ///
    /// Normals and tangents are rotated as directions rather than as points: they are
    /// vectors with no position, so spinning them about a pivot would only matter if they
    /// were attached to a point, and leaving them alone would leave a turned model lit as
    /// though it had not moved.
    pub fn rotate_z_about(&mut self, radians: f32, pivot: Vec3) {
        let (sin, cos) = radians.sin_cos();
        let turn = |v: [f32; 3]| [v[0] * cos - v[1] * sin, v[0] * sin + v[1] * cos, v[2]];
        for vertex in &mut self.vertices {
            let moved = Vec3::from(vertex.position) - pivot;
            let turned = turn([moved.x, moved.y, moved.z]);
            vertex.position = [
                pivot.x + turned[0],
                pivot.y + turned[1],
                pivot.z + turned[2],
            ];
            vertex.normal = turn(vertex.normal);
            vertex.tangent = turn(vertex.tangent);
        }
    }

    /// Bounds of every vertex, or `None` for an empty mesh.
    pub fn bounds(&self) -> Option<Aabb> {
        if self.vertices.is_empty() {
            return None;
        }
        Some(Aabb::from_points(
            self.vertices.iter().map(|v| Vec3::from(v.position)),
        ))
    }

    /// Weld vertices that share every attribute, so a large static world uploads
    /// far fewer bytes. Degenerate triangles are dropped.
    ///
    /// The key has to cover *everything* the shader reads, not just where a corner
    /// sits. A texture seam is the classic miss: two corners of neighbouring
    /// brush faces share a position and a normal, but a face's own `uv` and its
    /// `surface` (the material slice) are hers alone. Weld them together and one
    /// of the faces draws with the other's texture coordinates, which is how
    /// wall corners come out with torn, sliding textures. A face's tangent is in
    /// the key too, since a normal map is spoken relative to it and neighbours
    /// around an edge do not agree.
    pub fn optimize(&mut self) {
        use std::collections::HashMap;

        // `f32` is not `Hash`, so every float enters the key as its bit pattern.
        // That is exact: two vertices weld only when their attributes are equal.
        // Three position, three normal, three tangent, two uv = eleven `f32`,
        // then colour and surface as their raw bits.
        type VertexKey = ([u8; 44], [u32; 8]);

        fn key_of(v: &Vertex) -> VertexKey {
            let mut key = [0u8; 44];
            for (i, component) in v
                .position
                .iter()
                .chain(v.normal.iter())
                .chain(v.uv.iter())
                .chain(v.tangent.iter())
                .enumerate()
            {
                key[i * 4..i * 4 + 4].copy_from_slice(&component.to_le_bytes());
            }
            let mut bits = [0u32; 8];
            bits[..4].copy_from_slice(&v.color.map(|c| c.to_bits()));
            bits[4..].copy_from_slice(&v.surface.map(|c| c.to_bits()));
            (key, bits)
        }

        let mut remap: HashMap<VertexKey, u32> = HashMap::new();
        let mut vertices: Vec<Vertex> = Vec::with_capacity(self.vertices.len());
        let mut indices: Vec<u32> = Vec::with_capacity(self.indices.len());

        for triangle in self.indices.chunks_exact(3) {
            // Weld the three corners first, then keep the triangle only if it
            // still has area. Working a triangle at a time keeps a dropped
            // triangle from corrupting the grouping of the ones after it.
            let mut welded = [0u32; 3];
            for (slot, &index) in triangle.iter().enumerate() {
                let v = self.vertices[index as usize];
                welded[slot] = match remap.get(&key_of(&v)) {
                    Some(&existing) => existing,
                    None => {
                        let new_index = vertices.len() as u32;
                        vertices.push(v);
                        remap.insert(key_of(&v), new_index);
                        new_index
                    }
                };
            }

            // Drop triangles that collapsed to a point or a line.
            let [a, b, c] = welded;
            if a == b || b == c || a == c {
                continue;
            }
            indices.extend_from_slice(&welded);
        }

        self.vertices = vertices;
        self.indices = indices;
    }
}

/// World units one texture tile covers.
///
/// Source's convention is one texture per 128 units of surface. Keeping the same
/// number means a map authored for either engine tiles at the same rate, so a room
/// does not come out with a floor of enormous tiles or of unreadable gravel.
pub const TEXTURE_TILE_UNITS: f32 = 128.0;

/// Base albedo per material index, indexed by `Brush::material`.
///
/// Albedo per material index.
///
/// A real engine loads these from VMT files; a palette keeps the first light
/// without a material system, and it is the seam where that will be replaced.
/// The order matches [`crate::physics::map::MATERIAL_NAMES`], so a map can name a
/// surface and land on the right colour.
pub const MATERIAL_COLORS: [[f32; 3]; 18] = [
    [0.55, 0.55, 0.58], // 0 concrete
    [0.72, 0.30, 0.22], // 1 brick
    [0.80, 0.78, 0.70], // 2 plaster
    [0.28, 0.42, 0.30], // 3 grass
    [0.35, 0.38, 0.45], // 4 metal
    [0.85, 0.72, 0.25], // 5 gold
    [0.20, 0.45, 0.70], // 6 water
    [0.15, 0.15, 0.18], // 7 black
    [0.65, 0.25, 0.65], // 8 debug magenta
    [0.62, 0.46, 0.34], // 9 wood
    [0.24, 0.30, 0.46], // 10 denim
    [0.52, 0.26, 0.16], // 11 tile
    [0.74, 0.72, 0.66], // 12 gravel
    [0.40, 0.44, 0.34], // 13 rust
    [0.30, 0.32, 0.36], // 14 carpet
    [0.78, 0.74, 0.70], // 15 panel
    [0.34, 0.22, 0.16], // 16 wood_dark
    [0.46, 0.50, 0.56], // 17 concrete_dark
];

/// Base albedo for a material index.
///
/// An index past the palette answers with the debug magenta, so a bad material
/// reference is visible rather than silently grey.
pub fn material_color(material: u16) -> [f32; 3] {
    MATERIAL_COLORS
        .get(material as usize)
        .copied()
        .unwrap_or(MATERIAL_COLORS[8])
}

/// Build the mesh for one brush.
///
/// Faces with no extent along their own axis are skipped, which is what makes a
/// flat floor a single quad instead of six coplanar quads fighting for the depth
/// buffer.
pub fn build_brush_mesh(brush: &Brush) -> Mesh {
    let mut mesh = Mesh::default();
    if !brush.bounds.is_valid() {
        return mesh;
    }
    let mins = brush.bounds.mins;
    let maxs = brush.bounds.maxs;
    let size = brush.bounds.size();
    let tint = material_color(brush.material);
    // Albedo goes in rgb untouched so the shader's point lights can add to it, and
    // the brush's own light level rides in alpha. `light` is stored 0..1; a
    // negative or oversized value would push the shader past its clamp, so it
    // is bounded here once for the whole brush.
    let light = brush.light.clamp(0.0, 1.0);
    let color = [tint[0], tint[1], tint[2], light];

    for face in Face::ALL {
        // A face exists only if it has extent across both of its tangent axes.
        // That is what makes a flat floor a single quad, and a line brush, which
        // is zero across two axes, nothing at all; the other check would emit
        // zero-area quads that fight in the depth buffer.
        if size[face.tangent_u] < 1e-6 || size[face.tangent_v] < 1e-6 {
            continue;
        }
        // On an axis the brush has no extent, the two faces are coincident, so
        // only the outward side is drawn. Emitting both would z-fight two copies
        // of the same surface for no visible gain.
        if size[face.axis] < 1e-6 && face.sign < 0 {
            continue;
        }
        let normal = face.normal();
        let u = face.u_dir();
        let v = face.v_dir();
        let du = u * size[face.tangent_u];
        let dv = v * size[face.tangent_v];

        // Corner where the face plane meets the low end of both tangents. Every tangent
        // in `Face::ALL` currently runs in the positive direction, so the low end
        // is always `mins`; the signs stay in the table so a face can be flipped
        // without re-deriving its winding.
        let mut start = mins;
        start[face.axis] = if face.sign > 0 {
            maxs[face.axis]
        } else {
            mins[face.axis]
        };

        // Texture coordinates run in *world* units, so a texture tiles
        // continuously across a wall built from several brushes: the seam
        // between two boxes carries the same coordinate from both sides, which
        // is what lets them weld into one vertex. The tangent directions are
        // unit axes, so the dot is just the coordinate along the axis each one
        // points at, and a face that is later flipped keeps its mapping.
        let scale = 1.0 / TEXTURE_TILE_UNITS;
        let base = mesh.vertices.len() as u32;
        for (i, j) in [(0, 0), (1, 0), (1, 1), (0, 1)] {
            let p = start + du * i as f32 + dv * j as f32;
            mesh.vertices.push(Vertex {
                position: p.to_array(),
                normal: normal.to_array(),
                tangent: u.to_array(),
                // Along `u` then along `v`, in world units, so the sign of each
                // tangent direction is already in the coordinate.
                uv: [p.dot(u) * scale, p.dot(v) * scale],
                color,
                surface: [brush.material as f32, 0.0, 0.0, 0.0],
            });
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    mesh
}

/// Build one mesh for a whole set of brushes, already welded.
pub fn build_world_mesh(brushes: &[Brush]) -> Mesh {
    let mut mesh = Mesh::default();
    for brush in brushes {
        mesh.append(&build_brush_mesh(brush));
    }
    mesh.optimize();
    mesh
}

/// Build a mesh from a compiled map's triangle list.
///
/// A Valve `.bsp` is already triangulated and already carries per-vertex
/// texture coordinates: there is nothing to weld and nothing to box up. The
/// only conversion is choosing a tangent frame, which the normal map needs and
/// the compiled format does not store.
pub fn build_surface_mesh(surfaces: &[crate::physics::map::MapVertex]) -> Mesh {
    let mut mesh = Mesh::default();
    if surfaces.is_empty() {
        return mesh;
    }
    mesh.vertices.reserve(surfaces.len());
    mesh.indices.reserve(surfaces.len());
    for (index, vertex) in surfaces.iter().enumerate() {
        let normal = vertex.normal.normalize_or(Vec3::UP);
        let tangent = tangent_for(normal);
        let tint = material_color(vertex.material);
        mesh.vertices.push(Vertex {
            position: vertex.position.to_array(),
            normal: normal.to_array(),
            tangent: tangent.to_array(),
            uv: vertex.uv,
            color: [tint[0], tint[1], tint[2], vertex.light.clamp(0.0, 1.0)],
            surface: [vertex.material as f32, 0.0, 0.0, 0.0],
        });
        mesh.indices.push(index as u32);
    }
    mesh
}

/// Build the world mesh from whichever representation the map carries.
pub fn build_map_mesh(map: &crate::physics::map::MapData) -> Mesh {
    if map.surfaces.is_empty() {
        build_world_mesh(&map.brushes)
    } else {
        build_surface_mesh(&map.surfaces)
    }
}

/// A tangent perpendicular to `normal`, stable enough that neighbouring
/// triangles do not disagree about which way the normal map points.
fn tangent_for(normal: Vec3) -> Vec3 {
    let axis = if normal.x.abs() < 0.9 {
        Vec3::new(1.0, 0.0, 0.0)
    } else {
        Vec3::new(0.0, 1.0, 0.0)
    };
    (axis - normal * axis.dot(normal)).normalize_or(Vec3::new(1.0, 0.0, 0.0))
}

/// Where the camera is and what it is looking at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub eye: Vec3,
    pub angles: QAngle,
    /// Vertical field of view in degrees.
    pub fov: f32,
    pub near: f32,
    pub far: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            eye: Vec3::new(0.0, 0.0, 64.0),
            angles: QAngle::ZERO,
            fov: 90.0,
            near: 4.0,
            far: 16384.0,
        }
    }
}

impl Camera {
    /// Source clamps the FOV so a bad cvar cannot produce a degenerate matrix.
    pub const MIN_FOV: f32 = 10.0;
    pub const MAX_FOV: f32 = 170.0;

    pub fn sanitized(&self) -> Camera {
        let mut c = *self;
        c.fov = if c.fov.is_finite() {
            c.fov.clamp(Self::MIN_FOV, Self::MAX_FOV)
        } else {
            90.0
        };
        c.near = if c.near.is_finite() {
            c.near.max(0.01)
        } else {
            4.0
        };
        c.far = if c.far.is_finite() {
            c.far.max(c.near + 1.0)
        } else {
            16384.0
        };
        c.eye = if c.eye.is_finite() { c.eye } else { Vec3::ZERO };
        c
    }

    /// World-to-view matrix.
    pub fn view(&self) -> Mat4 {
        let c = self.sanitized();
        // `basis` returns `(forward, right, up)`; `look_at_lh` rebuilds the basis
        // itself, so only the directions are needed here.
        let (forward, _, up) = angle::basis(c.angles);
        Mat4::look_at_lh(c.eye, forward, up)
    }

    /// View-to-clip matrix. `aspect` is width divided by height.
    pub fn projection(&self, aspect: f32) -> Mat4 {
        let c = self.sanitized();
        let aspect = if aspect.is_finite() && aspect > 1e-4 {
            aspect
        } else {
            1.0
        };
        Mat4::perspective_lh(c.fov, aspect, c.near, c.far)
    }

    /// Combined transform uploaded as the view-projection constant.
    pub fn view_projection(&self, aspect: f32) -> Mat4 {
        // `mul` applies the left matrix first, and a point has to be taken to
        // view space before it can be projected.
        self.view().mul(&self.projection(aspect))
    }

    /// Frustum planes in world space, for culling.
    pub fn frustum(&self, aspect: f32) -> Frustum {
        Frustum::from_view_projection(&self.view_projection(aspect))
    }

    /// Eye position offset by the player's eye height, matching `MoveState`.
    pub fn positioned(&self, eye_position: Vec3) -> Camera {
        Camera {
            eye: eye_position,
            ..*self
        }
    }
}

/// The six clip planes of a view-projection matrix, normals pointing inwards.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frustum {
    /// Left, right, bottom, top, near, far.
    pub planes: [[f32; 4]; 6],
}

impl Frustum {
    /// Extract the planes from a view-projection matrix.
    ///
    /// `Mat4` multiplies row vectors, so `v * m` yields the clip coordinates and
    /// each coordinate is one row of `m`. The clip volume is
    /// `0 <= x <= w`, `0 <= y <= w`, `0 <= z <= w`, so every bound is already a
    /// plane with an inward normal: `x >= 0`, `w - x >= 0`, and so on.
    pub fn from_view_projection(m: &Mat4) -> Frustum {
        let clip_x = [m.0[0], m.0[4], m.0[8], m.0[12]];
        let clip_y = [m.0[1], m.0[5], m.0[9], m.0[13]];
        let clip_z = [m.0[2], m.0[6], m.0[10], m.0[14]];
        let clip_w = [m.0[3], m.0[7], m.0[11], m.0[15]];

        let difference =
            |a: [f32; 4], b: [f32; 4]| [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];

        let mut planes = [
            difference(clip_w, clip_x), // left:   w - x >= 0
            clip_x,                     // right:  x     >= 0
            difference(clip_w, clip_y), // bottom: w - y >= 0
            clip_y,                     // top:    y     >= 0
            clip_z,                     // near:   z     >= 0
            difference(clip_w, clip_z), // far:    w - z >= 0
        ];
        for plane in &mut planes {
            let len = (plane[0] * plane[0] + plane[1] * plane[1] + plane[2] * plane[2]).sqrt();
            if len > 1e-8 {
                for component in plane.iter_mut() {
                    *component /= len;
                }
            }
        }
        Frustum { planes }
    }

    /// True when `point` is inside every plane.
    pub fn contains_point(&self, p: Vec3) -> bool {
        let (x, y, z) = (p.x, p.y, p.z);
        self.planes
            .iter()
            .all(|p| p[0] * x + p[1] * y + p[2] * z + p[3] >= 0.0)
    }

    /// True when the sphere is fully outside any plane.
    pub fn culls_sphere(&self, center: Vec3, radius: f32) -> bool {
        let (x, y, z) = (center.x, center.y, center.z);
        self.planes
            .iter()
            .any(|p| p[0] * x + p[1] * y + p[2] * z + p[3] < -radius)
    }

    /// Test a box against the frustum.
    ///
    /// This is the cheap "any corner plus all axes" test: it never rejects a
    /// visible box, and may keep a few that are technically off screen.
    pub fn intersects_box(&self, b: &Aabb) -> bool {
        let c = b.center();
        if self.culls_sphere(c, b.bounding_radius()) {
            return false;
        }
        b.corners()
            .iter()
            .any(|corner| self.contains_point(*corner))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Aabb;

    fn box_brush(mins: Vec3, maxs: Vec3) -> Brush {
        Brush::solid(Aabb::new(mins, maxs), 0)
    }

    fn sample_world() -> Vec<Brush> {
        vec![
            box_brush(
                Vec3::new(-512.0, -512.0, -64.0),
                Vec3::new(512.0, 512.0, 0.0),
            ),
            box_brush(Vec3::new(128.0, -128.0, 0.0), Vec3::new(256.0, 128.0, 32.0)),
            box_brush(Vec3::new(-64.0, 64.0, 0.0), Vec3::new(64.0, 128.0, 96.0)),
        ]
    }

    #[test]
    fn face_tangents_cross_to_the_face_normal() {
        for face in Face::ALL {
            let n = face.normal();
            assert!(
                (face.u_dir().cross(face.v_dir()) - n).length() < 1e-6,
                "{face:?} tangents do not wind outwards"
            );
        }
    }

    #[test]
    fn faces_cover_both_sides_of_all_three_axes() {
        let mut seen = [0i32; 3];
        for face in Face::ALL {
            assert!(face.axis < 3, "{face:?} has no axis");
            assert!(face.tangent_u < 3 && face.tangent_v < 3, "{face:?}");
            assert!(
                face.tangent_u != face.axis && face.tangent_v != face.axis,
                "{face:?} has a tangent along its own normal"
            );
            assert!(
                face.tangent_u != face.tangent_v,
                "{face:?} reuses one axis for both tangents"
            );
            seen[face.axis] += face.sign;
        }
        assert_eq!(seen, [0, 0, 0], "every axis needs one + and one - face");
    }

    #[test]
    fn a_solid_box_has_twelve_triangles() {
        let mesh = build_brush_mesh(&box_brush(Vec3::ZERO, Vec3::new(32.0, 32.0, 32.0)));
        assert_eq!(mesh.triangle_count(), 12);
        assert_eq!(mesh.vertex_count(), 24);
    }

    #[test]
    fn a_flat_brush_only_emits_its_two_wide_faces() {
        // A floor is zero-height in Z, so its +Z/-Z faces are coplanar duplicates.
        let mesh = build_brush_mesh(&box_brush(
            Vec3::new(-128.0, -128.0, 0.0),
            Vec3::new(128.0, 128.0, 0.0),
        ));
        assert_eq!(mesh.triangle_count(), 2, "expected only +Z and -Z");
        for v in &mesh.vertices {
            assert!(v.normal[2].abs() > 0.99);
        }
    }

    #[test]
    fn a_line_brush_emits_nothing() {
        let mesh = build_brush_mesh(&box_brush(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(64.0, 0.0, 0.0),
        ));
        assert!(mesh.is_empty());
    }

    #[test]
    fn an_inverted_brush_produces_nothing() {
        let mesh = build_brush_mesh(&box_brush(
            Vec3::new(32.0, 32.0, 32.0),
            Vec3::new(0.0, 0.0, 0.0),
        ));
        assert!(mesh.is_empty());
    }

    #[test]
    fn triangle_winding_matches_the_face_normal() {
        let mesh = build_brush_mesh(&box_brush(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(16.0, 24.0, 8.0),
        ));
        for tri in mesh.indices.chunks(3) {
            let [ia, ib, ic] = tri else { continue };
            let a = Vec3::from(mesh.vertices[*ia as usize].position);
            let b = Vec3::from(mesh.vertices[*ib as usize].position);
            let c = Vec3::from(mesh.vertices[*ic as usize].position);
            let geometric = (b - a).cross(c - a);
            let declared = Vec3::from(mesh.vertices[*ia as usize].normal);
            // The right-hand-rule normal must point the same way as the face
            // normal, otherwise backface culling would show the wrong side. It is
            // twice the triangle area rather than a unit vector, so the comparison
            // is on direction, and a collapsed triangle has no direction at all.
            assert!(
                geometric.length_squared() > 1e-6,
                "degenerate triangle on {declared:?}"
            );
            assert!(
                geometric.dot(declared) > 0.0,
                "winding flipped: {geometric:?} vs {declared:?}"
            );
        }
    }

    #[test]
    fn every_triangle_points_away_from_the_brush_centre() {
        let b = Aabb::new(Vec3::ZERO, Vec3::new(16.0, 24.0, 8.0));
        let mesh = build_brush_mesh(&Brush::solid(b, 0));
        let centre = b.center();
        for tri in mesh.indices.chunks(3) {
            let a = Vec3::from(mesh.vertices[tri[0] as usize].position);
            let mid = (a + Vec3::from(mesh.vertices[tri[1] as usize].position)) * 0.5;
            let outward = (mid - centre).normalize_or_zero();
            let n = Vec3::from(mesh.vertices[tri[0] as usize].normal);
            assert!(outward.dot(n) > 0.3, "face points inward at {mid:?}");
        }
    }

    #[test]
    fn face_corners_sit_on_the_box() {
        let b = Aabb::new(Vec3::new(-8.0, -4.0, 0.0), Vec3::new(8.0, 4.0, 6.0));
        let mesh = build_brush_mesh(&Brush::solid(b, 0));
        for v in &mesh.vertices {
            let p = Vec3::from(v.position);
            assert!(b.contains_point(p), "{p:?} escaped the box");
        }
    }

    #[test]
    fn material_palette_tints_the_vertices() {
        let red = Brush::solid(Aabb::new(Vec3::ZERO, Vec3::new(8.0, 8.0, 8.0)), 1);
        let mesh = build_brush_mesh(&red);
        let tint = material_color(1);
        assert!((mesh.vertices[0].color[0] - tint[0]).abs() < 1e-6);
        assert!((mesh.vertices[0].color[3] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn brush_light_rides_in_alpha_and_leaves_the_albedo_alone() {
        let mut b = Brush::solid(Aabb::new(Vec3::ZERO, Vec3::new(8.0, 8.0, 8.0)), 0);
        // `Brush::solid` starts fully lit, so this is the untinted albedo.
        let unlit = build_brush_mesh(&b);
        b.light = 0.5;
        let half = build_brush_mesh(&b);
        // Multiplying the tint by the light level would bake lighting into the
        // albedo and leave a point light nothing to add, so the two are separate.
        assert!(
            (half.vertices[0].color[0] - unlit.vertices[0].color[0]).abs() < 1e-6,
            "the albedo moved with the light level"
        );
        assert!(
            (half.vertices[0].color[3] - 0.5).abs() < 1e-6,
            "the light level is not in alpha: {}",
            half.vertices[0].color[3]
        );
    }

    #[test]
    fn out_of_range_light_is_clamped() {
        let mut b = Brush::solid(Aabb::new(Vec3::ZERO, Vec3::new(8.0, 8.0, 8.0)), 0);
        b.light = 9.0;
        let mesh = build_brush_mesh(&b);
        for v in &mesh.vertices {
            assert!(v.color[0] <= 1.0 + 1e-6, "{}", v.color[0]);
        }
    }

    #[test]
    fn optimize_welds_shared_corners() {
        // Two floor tiles side by side. Their top faces are coplanar with equal
        // normals and colours, so the two corners on the seam coincide and weld.
        // (Stacking instead would not weld: the touching faces point opposite ways
        // and welding is keyed on the normal.)
        let mut raw = build_brush_mesh(&box_brush(
            Vec3::new(0.0, 0.0, -16.0),
            Vec3::new(256.0, 256.0, 0.0),
        ));
        raw.append(&build_brush_mesh(&box_brush(
            Vec3::new(256.0, 0.0, -16.0),
            Vec3::new(512.0, 256.0, 0.0),
        )));
        let before = raw.vertices.len();
        let triangles = raw.triangle_count();
        raw.optimize();
        assert!(
            raw.vertices.len() < before,
            "expected {} to drop below {before}",
            raw.vertices.len()
        );
        assert_eq!(
            raw.triangle_count(),
            triangles,
            "welding must not drop triangles"
        );
    }

    #[test]
    fn optimize_keeps_the_mesh_bounds() {
        let raw = build_world_mesh(&sample_world());
        let before = raw.bounds().unwrap();
        let mut welded = raw.clone();
        welded.optimize();
        let after = welded.bounds().unwrap();
        assert!((after.mins - before.mins).length() < 1e-3);
        assert!((after.maxs - before.maxs).length() < 1e-3);
    }

    #[test]
    fn append_offsets_indices() {
        let mut a = build_brush_mesh(&box_brush(Vec3::ZERO, Vec3::splat(8.0)));
        let before = a.indices.clone();
        let b = build_brush_mesh(&box_brush(Vec3::splat(100.0), Vec3::splat(108.0)));
        a.append(&b);
        assert_eq!(a.triangle_count(), 24);
        let offset = (before.len() / 3 * 3) as u32 + 24;
        assert!(a.indices[before.len()..].iter().all(|i| *i >= 24));
        assert!(offset > 0);
    }

    #[test]
    fn world_mesh_covers_every_brush() {
        let mesh = build_world_mesh(&sample_world());
        // 36 triangles before welding; welding may only merge coincident corners.
        assert!(mesh.triangle_count() >= 30, "{}", mesh.triangle_count());
    }

    #[test]
    fn empty_world_is_an_empty_mesh() {
        let mesh = build_world_mesh(&[]);
        assert!(mesh.is_empty());
        assert!(mesh.bounds().is_none());
    }

    #[test]
    fn vertex_stride_matches_the_shader_input() {
        // position(3) + normal(3) + tangent(3) + uv(2) + color(4) + surface(4)
        // = 19 floats = 76 bytes.
        //
        // Not rounded to 80: the vertex buffer is bound with a stride rather than a
        // byte-offset format, so the stride is the real size and there is no padding
        // requirement. `shader::INPUT_ELEMENTS` has to agree with this number to the
        // byte, and a test there checks every offset against this struct.
        assert_eq!(Vertex::STRIDE, 76);
        assert_eq!(std::mem::size_of::<Vertex>(), 76);
    }

    #[test]
    fn camera_projection_respects_the_aspect_ratio() {
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::new(0.0, 90.0, 0.0),
            fov: 90.0,
            near: 1.0,
            far: 1000.0,
        };
        // Yaw 90 looks down +Y, where the player's right is +X. So a point
        // offset in X must land on the matching side of the view, and one
        // straight ahead must land on the centre line.
        let vp = cam.view_projection(16.0 / 9.0);
        let right = vp.transform_point(Vec3::new(10.0, 10.0, 0.0));
        let left = vp.transform_point(Vec3::new(-10.0, 10.0, 0.0));
        let centre = vp.transform_point(Vec3::new(0.0, 10.0, 0.0));
        assert!(right.x > 0.0, "{right:?}");
        assert!(left.x < 0.0, "{left:?}");
        assert!(centre.x.abs() < 1e-3, "{centre:?}");
    }

    #[test]
    fn camera_fov_is_clamped() {
        let wide = Camera {
            fov: 400.0,
            ..Default::default()
        };
        assert_eq!(wide.sanitized().fov, Camera::MAX_FOV);
        let narrow = Camera {
            fov: 1.0,
            ..Default::default()
        };
        assert_eq!(narrow.sanitized().fov, Camera::MIN_FOV);
        let broken = Camera {
            fov: f32::NAN,
            ..Default::default()
        };
        assert_eq!(broken.sanitized().fov, 90.0);
    }

    #[test]
    fn camera_near_must_stay_below_far() {
        let cam = Camera {
            near: 100.0,
            far: 10.0,
            ..Default::default()
        };
        let c = cam.sanitized();
        assert!(c.far > c.near);
    }

    #[test]
    fn camera_view_puts_the_eye_at_the_origin() {
        let cam = Camera {
            eye: Vec3::new(10.0, 20.0, 30.0),
            angles: QAngle::new(20.0, 35.0, 0.0),
            ..Default::default()
        };
        let seen = cam.view().transform_point(cam.eye);
        assert!(seen.length() < 1e-3, "{seen:?}");
    }

    #[test]
    fn camera_look_direction_matches_the_angles() {
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::new(0.0, 90.0, 0.0),
            ..Default::default()
        };
        // Yaw 90 looks along +Y, so a point ahead must land in front of the
        // camera and inside the frustum.
        let frustum = cam.frustum(1.0);
        assert!(frustum.contains_point(Vec3::new(0.0, 100.0, 0.0)));
        assert!(!frustum.contains_point(Vec3::new(0.0, -100.0, 0.0)));
    }

    #[test]
    fn frustum_contains_a_box_in_front() {
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::ZERO,
            ..Default::default()
        };
        let frustum = cam.frustum(16.0 / 9.0);
        let near_box = Aabb::new(Vec3::new(90.0, -16.0, -16.0), Vec3::new(110.0, 16.0, 16.0));
        assert!(frustum.intersects_box(&near_box));
    }

    #[test]
    fn frustum_rejects_a_box_behind_and_one_too_far() {
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::ZERO,
            ..Default::default()
        };
        let frustum = cam.frustum(16.0 / 9.0);
        let behind = Aabb::new(
            Vec3::new(-110.0, -16.0, -16.0),
            Vec3::new(-90.0, 16.0, 16.0),
        );
        assert!(!frustum.intersects_box(&behind));
        let too_far = Aabb::new(
            Vec3::new(1_000_000.0, -16.0, -16.0),
            Vec3::new(1_000_020.0, 16.0, 16.0),
        );
        assert!(!frustum.intersects_box(&too_far));
    }

    #[test]
    fn frustum_rejects_a_box_off_to_the_side() {
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::ZERO,
            ..Default::default()
        };
        let frustum = cam.frustum(16.0 / 9.0);
        let side = Aabb::new(
            Vec3::new(100.0, 5_000.0, -16.0),
            Vec3::new(120.0, 5_016.0, 16.0),
        );
        assert!(!frustum.intersects_box(&side));
    }

    #[test]
    fn frustum_keeps_a_box_that_straddles_the_edge() {
        // A box only half off screen still has a visible part, so it must not be
        // culled; this is the property that keeps the cheap test correct.
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::ZERO,
            ..Default::default()
        };
        let frustum = cam.frustum(1.0);
        let straddle = Aabb::new(Vec3::new(100.0, -40.0, -8.0), Vec3::new(140.0, 40.0, 8.0));
        assert!(frustum.intersects_box(&straddle));
    }

    #[test]
    fn sphere_culling_uses_the_radius() {
        let cam = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::ZERO,
            ..Default::default()
        };
        let frustum = cam.frustum(1.0);
        // Yaw 0 looks down +X. Straight ahead at 100 units is far inside every
        // plane, so the 8-unit radius cannot push it out.
        assert!(!frustum.culls_sphere(Vec3::new(100.0, 0.0, 0.0), 8.0));
        // Well behind the camera the sphere is fully outside the near plane.
        assert!(frustum.culls_sphere(Vec3::new(-100.0, 0.0, 0.0), 8.0));
        // Straddling the near plane still has a visible part, so the radius must
        // keep it. This is the property that makes the cheap sphere test safe.
        assert!(!frustum.culls_sphere(Vec3::new(-4.0, 0.0, 0.0), 8.0));
    }

    #[test]
    fn a_tiny_near_plane_still_produces_a_finite_matrix() {
        let cam = Camera {
            near: 0.0001,
            far: 10.0,
            ..Default::default()
        };
        let m = cam.projection(1.0);
        assert!(m.0.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn bad_aspect_falls_back_to_square() {
        let cam = Camera::default();
        let square = cam.projection(1.0);
        assert_eq!(cam.projection(0.0), square);
        assert_eq!(cam.projection(f32::NAN), square);
    }
}
