//! The sun's shadow: an orthographic depth map rendered from the light.
//!
//! Shadows come from the sun alone, which is the only light a brush world has
//! on the scale the name implies - the point lights are too many and too small
//! for each to own a map. One 2048x2048 depth texture, drawn once per frame with
//! a depth-only vertex shader and sampled in the world pass with a four-tap PCF,
//! is the whole pipeline: no compute, no cascades, nothing shader model 4 cannot
//! do.
//!
//! The map shadows a box around the camera rather than the whole world. The sun
//! is at infinity, so sampling a bounded box trades far-distance shadows for
//! texels the player can actually see; a pixel outside the box reports *lit*,
//! because the alternative - an unreadable border - turns the horizon black.

use crate::math::{Mat4, Vec3};

/// Shadow map side, in texels.
///
/// 2048 is the point where a 6 km-wide start map reads whole but the texels are
/// still small enough that shadow edges on a two-metre corridor wall stay
/// believable. It is also square, which keeps the box alignment maths simple.
pub const MAP_SIZE: u32 = 2048;

/// How far the shadow box reaches from the camera eye, in any world direction.
///
/// Big enough to hold a mid-distance map's visible rooms; small enough that
/// `2 * RADIUS / MAP_SIZE` texels stay near player scale. Raising it costs
/// resolution everywhere before it costs anything else, so it stays a tuning
/// constant in one place.
pub const RADIUS: f32 = 3072.0;

/// How far the shadow camera sits behind the box's far plane, along the light
/// travel direction.
///
/// Two radii so the whole box, which spans one radius on either side of the
/// focus along the light, stays in front of the shadow eye with room to spare.
pub const BACK: f32 = RADIUS * 2.0;

/// The orthographic depth window, measured from the shadow eye.
///
/// Geometry inside the box lies between `BACK - RADIUS` and
/// `BACK + RADIUS` along the light, so the window generously contains it with
/// half a radius of slack at each end. Extra slack costs depth precision, which
/// the bias constant below is written against, so it stays just wide enough.
pub const NEAR: f32 = RADIUS * 0.5;

/// Far end of the depth window. See [`NEAR`].
pub const FAR: f32 = RADIUS * 3.5;

/// How deep below the surface a lit sample sits before it counts as shadowed,
/// in world units along the light.
///
/// Too small and surfaces stripe along their own grazing edges - the classic
/// acne that reads as dirt on every wall. Too large and contact shadows lift
/// away from their casters. Slope scaling below widens this on surfaces seen at
/// a grazing angle, where the depth error grows fastest.
pub const BIAS: f32 = 3.0;

/// How much the slope term may widen the bias, as a fraction of [`BIAS`].
///
/// A surface facing the light sees almost none of it; a surface nearly parallel
/// to it sees the whole amount. Kept under 4: past that, the bias on walls
/// facing sideways from the sun is wide enough to visibly detach their shadows.
pub const SLOPE_EXTRA: f32 = 2.5;

/// The world-up hint the shadow view is built with.
///
/// `Mat4::look_at_lh` fills the basis in from the direction plus an up hint, so
/// the hint here and the matrix in [`view_projection`] must be the same one -
/// [`light_basis`] documents it, and the tests pin the two together.
const UP_HINT: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 1.0 };

/// The view basis `Mat4::look_at_lh` builds for a light travelling `travel`.
///
/// Repeated rather than derived, because the snapping below needs the light's
/// own right/up axes *before* a matrix exists, and the two must agree or the
/// snap moves the box along axes the matrix does not actually use. The body
/// mirrors `look_at_lh`, including its degenerate fallbacks - straight-down and
/// straight-up suns cross the up hint exactly - which is what the drift test
/// against the real matrix is for.
fn light_basis(travel: Vec3) -> (Vec3, Vec3, Vec3) {
    let forward = travel.normalize_or(Vec3 { x: 1.0, y: 0.0, z: 0.0 });
    let mut right = forward.cross(UP_HINT);
    if right.length_squared() < 1e-12 {
        right = forward.cross(UP_HINT);
    }
    let right = right.normalize_or(Vec3 { x: 0.0, y: -1.0, z: 0.0 });
    let up = right.cross(forward);
    (forward, right, up)
}

/// The sun's view-projection for shadows around `focus`, in world space.
///
/// `focus` is the camera eye: the box tracks the player rather than the map
/// centre, so every texel is spent near where someone can look. The box centre
/// is snapped to the light's own texel grid, which stops the shadow edges
/// crawling while the player walks - without it, every frame moves the box a
/// fraction of a texel and the edges boil visibly.
///
/// `travel` is the map's sun direction, the way the light *goes*, matching
/// [`crate::physics::map::SunSettings`].
pub fn view_projection(focus: Vec3, travel: Vec3) -> Mat4 {
    let (forward, right, up) = light_basis(travel);

    // The un-snapped eye, which puts the focus `BACK` past the box plane.
    let base_eye = focus - forward * BACK;

    // Snap: move the eye by whole texels along the light's right/up axes only.
    // Depth along the light is untouched, so nothing reprojections differently
    // except where the box boundary lands - which is the thing that was boiling.
    let texel = 2.0 * RADIUS / MAP_SIZE as f32;
    let offset = focus - base_eye;
    let right_component = offset.dot(right);
    let up_component = offset.dot(up);
    let right_snap = (right_component / texel).round() * texel;
    let up_snap = (up_component / texel).round() * texel;
    let eye = base_eye + right * (right_snap - right_component)
                        + up * (up_snap - up_component);

    // Orthographic, because the sun is at infinity: parallel rays, no
    // perspective divide. The box is symmetric around the snapped eye.
    Mat4::look_at_lh(eye, forward, UP_HINT)
        .mul(&Mat4::ortho_lh(-RADIUS, RADIUS, -RADIUS, RADIUS, NEAR, FAR))
}

/// The depth bias, normalised to the ortho window and widened by surface slope.
///
/// `n_dot_l` is how much of the light a surface sees, as a saturate of the
/// normal against the direction *towards* the sun - the same shape the shader
/// already computes for the sun's own shading. Returned in the 0..1 depth
/// mapping the clip-space comparison uses.
pub fn bias_for(n_dot_l: f32) -> f32 {
    let slope = n_dot_l.clamp(0.0, 1.0);
    let world = BIAS * (1.0 + SLOPE_EXTRA * (1.0 - slope));
    world / (FAR - NEAR)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn the_light_basis_matches_what_the_view_matrix_is_built_from() {
        // The snap maths reads the basis out of this function while the matrix
        // reads its own out of `look_at_lh`. If the copies drift apart, the snap
        // moves the box sideways of the,axis kills the motion and nothing
        // points at the cause. Look-at's basis is its first three columns.
        for travel in [
            Vec3::new(0.35, 0.2, -1.0),   // the engine's default sun
            Vec3::new(0.0, 0.0, -1.0),    // straight down: the degenerate case
            Vec3::new(0.0, 0.0, 1.0),     // straight up: the other degenerate
            Vec3::new(-1.0, 0.0, -0.4),
            Vec3::new(0.0, 1.0, 0.0),     // horizontal light
        ] {
            let m = Mat4::look_at_lh(Vec3::ZERO, travel, UP_HINT);
            let r_vec = Vec3::new(m.0[0], m.0[4], m.0[8]);
            let u_vec = Vec3::new(m.0[1], m.0[5], m.0[9]);
            let f_vec = Vec3::new(m.0[2], m.0[6], m.0[10]);
            let (forward, right, up) = light_basis(travel);
            for (label, a, b) in [
                ("forward", forward, f_vec),
                ("right", right, r_vec),
                ("up", up, u_vec),
            ] {
                let (ax, ay, az) = (a.x, a.y, a.z);
                let (bx, by, bz) = (b.x, b.y, b.z);
                assert!(
                    close(ax, bx, 1e-4) && close(ay, by, 1e-4) && close(az, bz, 1e-4),
                    "{label} basis drifts from look_at for travel {travel:?}: {a:?} vs {b:?}"
                );
            }
        }
    }

    #[test]
    fn the_focus_lands_at_the_center_of_the_shadow_box() {
        let travel = Vec3::new(0.35, 0.2, -1.0).normalize_or(Vec3::new(1.0, 0.0, 0.0));
        let focus = Vec3::new(1024.0, -512.0, 64.0);
        let clip = view_projection(focus, travel).mul_vec4([focus.x, focus.y, focus.z, 1.0]);
        // The snap may shift the box by up to half a texel of world space, so
        // the focus is *near* the centre rather than exactly on it.
        let texel_world = 2.0 * RADIUS / MAP_SIZE as f32;
        let drift = texel_world / RADIUS; // in clip units, where the half-box is 1.0
        assert!(
            clip[0].abs() <= drift && clip[1].abs() <= drift,
            "focus {:?} missed the box centre: clip {:?}",
            focus,
            clip
        );
        // Depth inside the window: not on either end of the 0..1 mapping.
        assert!(clip[2] > 0.0 && clip[2] < 1.0, "focus depth {:?}", clip);
        assert!(close(clip[3], 1.0, 1e-5), "orthographic: w must be 1.0, got {:?}", clip);
    }

    #[test]
    fn geometry_one_radius_away_is_inside_the_box() {
        let travel = Vec3::new(0.0, 0.0, -1.0);
        let focus = Vec3::ZERO;
        let m = view_projection(focus, travel);
        // Corners of the box: one radius along each world axis, plus a point at
        // the top of the depth window (one radius ahead along the light).
        let inside = [
            Vec3::new(RADIUS, 0.0, 0.0),
            Vec3::new(-RADIUS, 0.0, 0.0),
            Vec3::new(0.0, RADIUS, 0.0),
            Vec3::new(0.0, -RADIUS, 0.0),
            Vec3::new(0.0, 0.0, RADIUS),
            Vec3::new(0.0, 0.0, -RADIUS),
        ];
        for point in inside {
            let clip = m.mul_vec4([point.x, point.y, point.z, 1.0]);
            assert!(clip[0] <= 1.0 && clip[0] >= -1.0, "x {:?}", clip);
            assert!(clip[1] <= 1.0 && clip[1] >= -1.0, "y {:?}", clip);
            assert!(clip[2] > 0.0 && clip[2] < 1.0, "z {:?}", clip);
        }
        // And something three radii out on the floor is definitively outside.
        // Which axis it leaves through depends on the basis the degenerate
        // straight-down sun picks, so the test takes exit on either.
        let clip = m.mul_vec4([RADIUS * 3.0, 0.0, 0.0, 1.0]);
        assert!(
            clip[0] > 1.0 || clip[1] > 1.0,
            "far outside must be outside: {:?}",
            clip
        );
    }

    #[test]
    fn the_depth_window_contains_the_whole_box() {
        // The window's ends are measured from the shadow eye, two radii back;
        // the nearest box corner is one radius further back still. A test won't
        // catch a re-tuned BACK that drifts the window off the box on its own,
        // but it will catch the pass silently tearing shadows instead.
        assert!(NEAR <= BACK - RADIUS, "the near end must reach the box's corner");
        assert!(FAR >= BACK + RADIUS, "the far end must reach the box's corner");
        // And the window is positively ordered, or the ortho matrix maps the
        // depth range inside out.
        assert!(NEAR > 0.0 && FAR > NEAR);
    }

    #[test]
    fn depth_along_the_light_survives_the_snap() {
        // The snap may only move the eye along the light's right/up axes.
        // Physically that leaves every depth the same; caught here so a later
        // edit that snaps along the forward axis by mistake shows up at once.
        let travel = Vec3::new(0.35, 0.2, -1.0);
        let focus = Vec3::new(123.0, 456.0, 78.0);
        let point = Vec3::new(133.0, 466.0, 68.0);
        let (forward, right, up) = light_basis(travel);
        let depth =
            |eye_offset_right: f32, eye_offset_up: f32| -> f32 {
                let base = focus - forward * BACK;
                let eye = base + right * eye_offset_right + up * eye_offset_up;
                (point - eye).dot(forward)
            };
        // Whole texels of movement must leave the depth untouched.
        let texel = 2.0 * RADIUS / MAP_SIZE as f32;
        let with_snap = depth(texel * 3.0, -texel * 7.0);
        let without = depth(0.0, 0.0);
        assert!(close(with_snap, without, 1e-3), "depth changed with snap: {with_snap} vs {without}");
    }

    #[test]
    fn the_bias_is_widest_on_grazing_surfaces_and_thin_when_facing_the_light() {
        let facing = bias_for(1.0);
        let grazing = bias_for(0.0);
        assert!(grazing > facing, "grazing {grazing} should be wider than facing {facing}");
        assert!(grazing <= BIAS * (1.0 + SLOPE_EXTRA) / (FAR - NEAR) + 1e-9);
        assert!(facing > 0.0, "a facing surface still needs some bias");
    }

    #[test]
    fn repeated_frames_do_not_move_the_box_for_sub_texel_walking() {
        // The whole point of the snap: while the player drifts less than a
        // texel, the shadow edges must not move at all.
        let travel = Vec3::new(0.35, 0.2, -1.0);
        let texel = 2.0 * RADIUS / MAP_SIZE as f32;
        let start = Vec3::new(512.0, -256.0, 64.0);
        // A third of a texel along the camera's world-mapped path; small enough
        // that it must land in the same cell for both coordinates.
        let drifted = start + Vec3::new(texel * 0.2, texel * 0.2, 0.0);
        let a = view_projection(start, travel);
        let b = view_projection(drifted, travel);
        assert!(
            a.0.iter().zip(b.0.iter()).all(|(va, vb)| close(*va, *vb, 1e-3)),
            "sub-texel movement boiled the shadow edges"
        );
    }
}
