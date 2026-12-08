//! Post-pass bloom over the finished LDR frame.
//!
//! The world pass tone-maps and gammas straight into the back buffer, so the
//! bloom that follows works on the picture the player would see, not on an HDR
//! intermediate: a bright lamp is already an LDR white spot, and bloom is the
//! bit of that spot the eye smears sideways. Less correct than a proper HDR
//! chain, and a great deal smaller.
//!
//! The pipeline is the classic separation, spelled for shader model 4: copy the
//! finished frame, throw away what is under the threshold, blur what is left
//! with a separable two-pass Gaussian, and add it back over the scene. No
//! compute, no mipmap generation, four draws and a copy.

/// Luminance a pixel must exceed to enter the bloom.
///
/// The frame is tone-mapped LDR, so nothing exceeds 1.0; a threshold near the
/// top end means only genuinely bright pixels - lamps, sun highlights - smear,
/// while the mid-tones of a lit wall stay crisply where the pixel shader left
/// them. Below this and every room glows faintly, above and the sun needs help.
pub const THRESHOLD: f32 = 0.72;

/// How strongly the blurred copy is added back over the scene.
///
/// Under 0.5 reads as a faint haze around lights rather than as light bleeding,
/// which is the honest description of what a post-pass over LDR can do.
/// Composite is additive, so this is the ceiling of the effect's strength.
pub const INTENSITY: f32 = 0.60;

/// Gaussian tap weights, centre first.
///
/// Symmetric: a tap at `+offset` is the same weight as at `−offset`, so five
/// numbers cover nine samples - the centre plus four pairs. The sum is 1, which
/// matters more than the exact distribution: a blur that does not conserve
/// energy either dims its picture or blows it out, and either shows up as the
/// bloom breathing in and out through the blur passes.
///
/// Mirrored into the shader by `shader_defines`, so a retune here retunes the
/// GPU in the same commit.
pub const TAP_WEIGHTS: [f32; 5] = [0.227_027, 0.194_595, 0.121_622, 0.054_054, 0.016_216];

/// The tap offsets, in texels, matching [`TAP_WEIGHTS`] position for position.
///
/// Integers every other: the blur walks outward one texel per arm, and a wider
/// kernel costs proportionally more bandwidth per pixel of the half-resolution
/// pass than two extra ping-pong iterations return in softness.
pub const TAP_OFFSETS: [f32; 5] = [0.0, 1.0, 2.0, 3.0, 4.0];

/// How many blur runs the pixel data takes.
///
/// Two horizontal and two vertical runs through the ping-pong pair. One run is
/// visibly boxy on the brightest sources; a third iteration is invisible at
/// this map's contrast and doubles the most expensive part of the effect.
pub const BLUR_ITERATIONS: usize = 2;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_blur_conserves_its_energy() {
        // Centre plus both of each paired tap, summed over the whole kernel.
        let sum = TAP_WEIGHTS[0] + TAP_WEIGHTS[1..].iter().sum::<f32>() * 2.0;
        assert!(
            (sum - 1.0).abs() < 1e-4,
            "weights sum to {sum}, and a blur that loses or invents energy breathes"
        );
    }

    #[test]
    fn the_kernel_falls_off_from_the_centre() {
        for pair in TAP_WEIGHTS.windows(2) {
            assert!(
                pair[0] >= pair[1],
                "weights must not rise outward: {TAP_WEIGHTS:?}"
            );
        }
        assert!(
            TAP_WEIGHTS.iter().all(|w| *w > 0.0),
            "a zero-weight tap is dead code"
        );
        assert_eq!(TAP_WEIGHTS.len(), TAP_OFFSETS.len());
        // Offsets walk strictly outward, so a mix-up with the weights would
        // cross-apply the near taps' heavy weights to far pixels.
        for pair in TAP_OFFSETS.windows(2) {
            assert!(pair[0] < pair[1], "offsets must rise: {TAP_OFFSETS:?}");
        }
        assert_eq!(TAP_OFFSETS[0], 0.0, "the centre tap has no offset");
    }

    #[test]
    fn the_threshold_leaves_headroom_for_lamps_only() {
        assert!(THRESHOLD > 0.4, "below this the whole scene blooms");
        assert!(THRESHOLD < 1.0, "above this nothing blooms");
        assert!(
            (0.0..=2.0).contains(&INTENSITY),
            "an additive pass must stay bounded"
        );
    }

    #[test]
    fn the_blur_runs_twice_through_the_ping_pong() {
        // An odd number of runs would end with the blurred picture in the wrong
        // half of the ping-pong pair, and the composite would read the unblurred
        // bright-pass instead.
        assert_eq!(BLUR_ITERATIONS, 2);
    }
}
