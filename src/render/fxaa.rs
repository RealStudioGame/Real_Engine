//! Screen-space anti-aliasing over the finished frame.
//!
//! The engine has no MSAA: the swap chain is single-sampled, and geometry edges
//! shimmer as a result. FXAA reads the tone-mapped, bloomed picture and smooths
//! only what needs smoothing - the runs of adjacent pixels whose luminance form
//! an edge - leaving flat walls and interfaces bit-for-bit untouched. It is a
//! cheap heuristic rather than a supersampling, which is also its honest
//! description: softening a one-pixel staircase, not reconstructing geometry.
//!
//! Shader model 4 rules out `Gather` (it needs ps_4_1), so the detector reads
//! four diagonal taps individually. The algorithm is the console cut of FXAA
//! 3.11: detect, orient, walk along the edge, blend. The constants are
//! mirrored into the shader by `shader_defines`, so a retune here retunes the
//! GPU in the same commit.

/// How far the sample walk may reach along an edge, in texels.
///
/// The walk tightens itself against the local contrast, so most edges blend
/// across one or two texels and never touch this ceiling; it exists for the
/// rare long diagonal where the raw gradient would otherwise step many texels
/// at once and smear a whole region rather than its edge.
pub const SPAN_MAX: f32 = 8.0;

/// The walk-reduction term, relative to the neighbourhood's mean luma.
///
/// Flat neighbourhoods produce near-zero gradients; dividing by a near-zero
/// denominator would let the walk run to [`SPAN_MAX`] and blend across half a
/// wall. This term - a quarter of the mean luma, scaled down - keeps the walk
/// proportionate to how much contrast there actually is to hide.
pub const REDUCE_MUL: f32 = 0.125;

/// The floor on the walk-reduction term, in absolute luma.
///
/// Where the neighbourhood is both tiny in contrast and nearly black, the
/// relative term collapses and the walk overshoots again; this absolute value
/// holds the denominator up. Tied to [`REDUCE_MUL`] by being its log-shadow:
/// half as strong, plus a stop darker, with the same shape of effect.
pub const REDUCE_MIN: f32 = 0.007_812_5;

/// The absolute contrast floor under which a pixel is left alone.
///
/// Whatever sits below this range is either flat or indistinguishable from
/// flat at normal viewing distance; detecting an edge there would smoke
/// texture detail for nothing.
pub const EDGE_ABS: f32 = 0.031_25;

/// The relative contrast threshold above [`EDGE_ABS`], scaled by the
/// neighbourhood's peak luma.
///
/// Bright areas get a wider definition of "flat" - their detail is compressed
/// by tone mapping anyway - while dark areas rely on the absolute floor. Both
/// thresholds come as a pair; the shader takes whichever is wider.
pub const EDGE_REL: f32 = 0.125;

/// The shader's early-out, expressed the way it is on the GPU.
///
/// The pixel shader owns this decision; the helper exists so a test can pin
/// the rationale - total flatness and darkness both fall through, real edges
/// do not - against a change in either constant.
pub fn below_threshold(range: f32, luma_max: f32) -> bool {
    range < f32::max(EDGE_ABS, EDGE_REL * luma_max)
}

/// The shader's blend check: the wider four-tap blend is only trusted when it
/// stays inside the neighbourhood's luma range.
///
/// A blend that invents a luma the original five taps never saw is smearing,
/// not smoothing, and the sharper two-tap blend is used instead. Mirrored into
/// the shader for the same reason as [`below_threshold`]: the rationale is
/// testable, the constants are not allowed to drift out from under it.
pub fn blend_disagrees(luma_b: f32, luma_min: f32, luma_max: f32) -> bool {
    luma_b < luma_min || luma_b > luma_max
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flat_and_dark_neighbourhoods_skip_the_work() {
        // A wall lit uniformly: whatever tiny sensor noise the frame holds,
        // the effect has nothing real to smooth and must not touch detail.
        assert!(below_threshold(0.001, 0.4));
        // A dark, genuinely hard edge is still caught, but by the absolute
        // floor - at lumaMax 0.1 the relative term is 0.0125, well under the
        // floor, so the edge range of 0.04 survives only because the floor
        // holds the bar down.
        assert!(!below_threshold(0.04, 0.1));
        assert!(!below_threshold(0.3, 0.9));
    }

    #[test]
    fn the_absolute_floor_only_rules_the_dark_end() {
        // At ordinary brightness the relative threshold is the wider one;
        // crossover happens where the two are equal.
        assert!(EDGE_REL * 1.0 > EDGE_ABS);
        assert!(EDGE_REL * 0.1 < EDGE_ABS);
        // And both stay inside luma space, where they are meaning a range.
        assert!(EDGE_ABS > 0.0 && EDGE_REL > 0.0 && EDGE_REL < 1.0);
    }

    #[test]
    fn the_walk_is_bounded_where_contrast_runs_out() {
        // Reduction keeps shrinking the walk on flat areas; the floor must
        // sit below the relative term's typical value, or it would dominate
        // everywhere and dull real edges.
        assert!(REDUCE_MIN < REDUCE_MUL);
        // And the ceiling is greater than a single texel, or the walk never
        // reaches across the staircase it exists to soften.
        assert!(SPAN_MAX >= 2.0);
    }

    #[test]
    fn a_blend_inventing_luma_is_rejected() {
        // The smoother blend agreed with its neighbourhood: keep it.
        assert!(!blend_disagrees(0.5, 0.4, 0.6));
        // It fell out of either end - the two-tap blend is the honest one.
        assert!(blend_disagrees(0.3, 0.4, 0.6));
        assert!(blend_disagrees(0.7, 0.4, 0.6));
        // And the check is inclusive at the ends: reaching the neighbourhood's
        // own bounds is agreement, not invention.
        assert!(!blend_disagrees(0.4, 0.4, 0.6));
        assert!(!blend_disagrees(0.6, 0.4, 0.6));
    }
}
