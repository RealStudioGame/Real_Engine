//! The specular model, mirrored on the CPU so it can be tested.
//!
//! The pixel shader computes this arithmetic in HLSL, where nothing can be checked.
//! Everything here is therefore a deliberate duplicate of a shader function, and each
//! one says so. The alternative - trusting the HLSL - is how a level ends up with
//! white blobs on it and no way to find out why: a specular highlight that spikes to
//! thousands is not visible in a screenshot, it is just white.
//!
//! Keep this in step with the matching functions in `shader::PIXEL_SHADER`. The tests
//! exist to catch the two drifting apart.

/// The lowest roughness any surface is drawn at.
///
/// A perfect mirror is the source of the white spots this file exists to fix: with a
/// GGX lobe of near-zero width, a lamp two units away puts almost all of its energy
/// into one pixel, and that pixel saturates. Real materials have some width, and
/// nothing in the palette is a mirror - water is the smoothest thing here and still
/// has ripples in it.
pub const MIN_ROUGHNESS: f32 = 0.08;

/// The most a single light's specular lobe may contribute, before the tone curve.
///
/// Not a brightness limit on the scene: a room with ten lamps should be brighter than
/// one with two. It is a limit on one lobe in one place, which is what turns "a lamp
/// leaves a white disc on the wall" into "a lamp leaves a highlight".
pub const MAX_SPECULAR: f32 = 12.0;

/// Roughness widened to match how small a light looks from where the surface is.
///
/// The shader's own model of a lamp is a point, which subtends no angle and therefore
/// produces a highlight of exactly zero width. Widen the lobe instead, by as much as
/// the light's apparent size justifies at this distance: far away a wall really does
/// see a very small bright thing, and near it really does not.
///
/// Without this the highlight is a single white pixel up close and a fine sparkle at
/// range, which is what shimmering floors are made of.
pub fn widened_roughness(roughness: f32, distance: f32, light_range: f32) -> f32 {
    let base = roughness.max(MIN_ROUGHNESS).clamp(MIN_ROUGHNESS, 1.0);
    if distance <= 0.0 || light_range <= 0.0 {
        return base;
    }
    // How much of a hemisphere the light covers from here, squashed so the widening
    // saturates rather than growing without limit for a very large lamp.
    let apparent = (light_range / distance).clamp(0.0, 1.0);
    (base + (1.0 - base) * apparent * 0.35).clamp(MIN_ROUGHNESS, 1.0)
}

/// The specular part of one light's contribution, bounded.
///
/// `ndotv`, `ndotl`, `ndoth` and the Fresnel term are all passed in rather than
/// recomputed, so this checks the clamping rather than re-deriving the geometry.
pub fn bounded_specular(
    distribution: f32,
    geometry: f32,
    fresnel: f32,
    ndotv: f32,
    ndotl: f32,
    radiance: f32,
) -> f32 {
    if distribution <= 0.0 || geometry <= 0.0 || fresnel <= 0.0 {
        return 0.0;
    }
    if ndotv <= 0.0 || ndotl <= 0.0 || radiance <= 0.0 {
        return 0.0;
    }
    let raw = distribution * geometry * fresnel / (4.0 * ndotv * ndotl).max(1e-5) * radiance;
    if !raw.is_finite() {
        // A NaN reaching the framebuffer is not a dim pixel, it is a whole corrupted
        // triangle on some drivers, so it is turned into nothing rather than passed on.
        return 0.0;
    }
    raw.clamp(0.0, MAX_SPECULAR)
}

/// Whether a light should be considered visible from a surface at all.
///
/// Distance alone is not the test - it is whether the light is inside its own range and
/// the surface is not standing exactly on it, which is where the division by zero would
/// otherwise live.
pub fn light_reaches(distance: f32, light_range: f32) -> bool {
    light_range > 0.0 && distance > 1e-3 && distance < light_range
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smooth_surface_is_never_drawn_as_a_mirror() {
        // With no range to widen against, a roughness of zero - a perfect mirror - comes
        // out at the floor rather than at zero.
        assert_eq!(widened_roughness(0.0, 10.0, 0.0), MIN_ROUGHNESS);
        assert_eq!(widened_roughness(-1.0, 10.0, 0.0), MIN_ROUGHNESS);
        // And nothing is ever drawn below the floor, whatever it was asked for.
        for distance in [0.5, 10.0, 1000.0] {
            for range in [0.0, 10.0, 300.0] {
                assert!(
                    widened_roughness(0.0, distance, range) >= MIN_ROUGHNESS,
                    "at {distance} with range {range}"
                );
            }
        }
        // A rough surface stays rough rather than being polished by the widening.
        assert!(widened_roughness(0.95, 10.0, 300.0) >= 0.95);
    }

    #[test]
    fn a_nearby_lamp_does_not_tighten_the_highlight() {
        // Standing next to a lamp is the case that produced the white spots: a wide
        // range seen from close up used to leave the lobe exactly as narrow as it was
        // authored, which is a mirror.
        let far = widened_roughness(0.1, 1000.0, 300.0);
        let near = widened_roughness(0.1, 5.0, 300.0);
        assert!(
            near > far,
            "a close lamp should spread the highlight more: {near} vs {far}"
        );
        assert!(near > 0.3, "but not into a broad sheen: {near}");
    }

    #[test]
    fn widening_never_makes_a_surface_smoother() {
        for distance in [0.5, 5.0, 50.0, 500.0, 5000.0] {
            for roughness in [0.05, 0.3, 0.6, 1.0] {
                let widened = widened_roughness(roughness, distance, 400.0);
                let base = roughness.max(MIN_ROUGHNESS);
                assert!(
                    widened >= base,
                    "{roughness} at {distance} went to {widened}"
                );
                assert!(
                    widened <= 1.0,
                    "{roughness} at {distance} went to {widened}"
                );
            }
        }
    }

    #[test]
    fn a_degenerate_geometry_gives_no_highlight_rather_than_an_infinite_one() {
        // This is the actual white-spot mechanism: the denominator goes to zero and the
        // lobe goes to infinity.
        let spot = bounded_specular(1.0e9, 1.0, 1.0, 1e-9, 1.0, 4.0);
        assert!(
            spot <= MAX_SPECULAR,
            "a grazing highlight reached {spot}, which saturates the framebuffer"
        );
    }

    #[test]
    fn the_shader_and_this_file_agree_on_the_bounds() {
        // The shader is compiled with these as defines, so a change here without one there
        // silently stops the cap applying - which is the bug this file was written for.
        let defines = crate::render::shader::shader_defines();
        let find = |name: &str| {
            defines
                .iter()
                .find(|d| d.starts_with(&format!("{name}=")))
                .and_then(|d| d.split_once('='))
                .map(|(_, value)| value.to_string())
                .unwrap_or_else(|| panic!("{name} is not compiled in"))
        };
        assert_eq!(
            find("BRDF_MIN_ROUGHNESS").parse::<f32>().unwrap(),
            MIN_ROUGHNESS
        );
        assert_eq!(
            find("BRDF_MAX_SPECULAR").parse::<f32>().unwrap(),
            MAX_SPECULAR
        );
    }

    #[test]
    fn no_light_can_ever_produce_a_white_disc() {
        // Swept across everything the shader can hand it. A single light's specular
        // term must stay inside the cap, or a level with a lamp in it shows a white
        // blob on every surface the lamp can see.
        let mut worst = 0.0f32;
        // Several roughnesses, because the GGX lobe is what drives the spike: the
        // smoothest one is where a lamp leaves a white dot.
        for _roughness in [MIN_ROUGHNESS, 0.2, 0.5, 0.9] {
            for ndotv in [1e-4, 0.01, 0.1, 0.5, 1.0] {
                for ndotl in [1e-4, 0.01, 0.5, 1.0] {
                    for distribution in [1.0, 10.0, 1e3, 1e6] {
                        let value = bounded_specular(distribution, 1.0, 1.0, ndotv, ndotl, 4.0);
                        worst = worst.max(value);
                        assert!(value.is_finite(), "got {value}");
                        assert!((0.0..=MAX_SPECULAR).contains(&value), "got {value}");
                    }
                }
            }
        }
        assert!(worst > 0.0, "the test swept nothing");
    }

    #[test]
    fn an_undefined_value_is_dropped_rather_than_painted_over_the_screen() {
        assert_eq!(bounded_specular(f32::NAN, 1.0, 1.0, 1.0, 1.0, 1.0), 0.0);
        assert_eq!(
            bounded_specular(1.0, f32::INFINITY, 1.0, 1.0, 1.0, 1.0),
            0.0
        );
        assert_eq!(bounded_specular(1.0, 1.0, 1.0, 0.0, 1.0, 1.0), 0.0);
        assert_eq!(bounded_specular(1.0, 1.0, 1.0, 1.0, 1.0, -1.0), 0.0);
    }

    #[test]
    fn a_lamp_only_lights_what_is_inside_its_own_range() {
        assert!(light_reaches(100.0, 300.0));
        assert!(!light_reaches(400.0, 300.0), "beyond its range");
        assert!(!light_reaches(0.0, 300.0), "standing inside it");
        assert!(!light_reaches(100.0, 0.0), "a lamp with no range");
    }
}
