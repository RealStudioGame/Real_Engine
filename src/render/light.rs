//! Point lights.
//!
//! A light is a position, a colour, a radius and an intensity. There is no
//! shadow pass yet, so every light reaches every surface it touches; what this
//! gives over the single hard-coded key light is a scene that can actually be lit
//! from where the lamps are.
//!
//! The set is packed into a fixed-size pair of `float4` arrays rather than being
//! uploaded per light, because a cbuffer cannot be indexed by anything but a
//! constant. [`MAX_LIGHTS`] is therefore part of the shader contract and the
//! byte size of [`crate::render::shader::GLOBALS_SIZE`]. The shader itself only
//! shades the lamps a screen region assigns - see
//! [`crate::render::lightgrid`] for how the assignment is packed.

use crate::math::Vec3;

/// Lights the shader can hold at once.
///
/// 64 rather than 8: a brush world carries every lamp the mapper placed, and the
/// old ceiling meant a busy map quietly half of its lamps off. 64 keeps the whole
/// cbuffer at `128 + 64 * 32` bytes, still far under the 64 KiB constant-buffer
/// limit, and lets the grid pick which subset each screen region actually needs -
/// see [`crate::render::lightgrid`].
pub const MAX_LIGHTS: usize = 64;

/// One point light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    pub position: Vec3,
    /// Colour the light casts, usually white.
    pub color: Vec3,
    /// Distance at which the light has faded out completely.
    pub radius: f32,
    /// Brightness at the centre.
    pub intensity: f32,
}

impl Default for Light {
    fn default() -> Self {
        Light {
            position: Vec3::ZERO,
            color: Vec3::ONE,
            radius: 512.0,
            intensity: 1.0,
        }
    }
}

impl Light {
    /// A white light at `position` with the given `radius`.
    pub fn new(position: Vec3, radius: f32) -> Self {
        Light {
            position,
            radius,
            ..Light::default()
        }
    }

    /// Set the colour cast by the light.
    pub fn with_color(mut self, color: Vec3) -> Self {
        self.color = color;
        self
    }

    /// Set the brightness at the centre.
    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    /// How much this light reaches `point`, from 0 to 1.
    ///
    /// Quadratic falloff, so a light dims gradually instead of holding flat and
    /// then dropping off a cliff. A light with no radius, or an unparseable one,
    /// reaches nothing rather than dividing by zero.
    ///
    /// This mirrors `attenuate` in the pixel shader; the two have to agree or a
    /// light will look different depending on which one asked.
    pub fn attenuation(&self, point: Vec3) -> f32 {
        if !self.radius.is_finite() || self.radius <= 0.0 {
            return 0.0;
        }
        let distance = self.position.distance(point);
        if !distance.is_finite() || distance >= self.radius {
            return 0.0;
        }
        let ratio = distance / self.radius;
        // (1 - t^2)^2 leaves the curve continuous at the edge, which a plain
        // 1 - t^2 does not: its slope is still finite as the light cuts out.
        let remaining = 1.0 - ratio * ratio;
        remaining * remaining
    }

    /// Brightness of this light at `point`, colour included.
    ///
    /// `normal` is the surface normal at `point`; the light only contributes to
    /// the side it is on, which is what keeps an unlit room dark.
    pub fn contribution(&self, point: Vec3, normal: Vec3) -> Vec3 {
        let attenuation = self.attenuation(point);
        if attenuation <= 0.0 {
            return Vec3::ZERO;
        }
        let lambert = normal
            .normalize_or_zero()
            .dot(self.position - point)
            .max(0.0);
        self.color * (attenuation * lambert * self.intensity)
    }
}

/// Lights packed for the shader's cbuffer.
///
/// Holds `position.xyz` with `radius` in `w`, and `color.rgb` with `intensity` in
/// the second array's `w`. Both are zero-filled past `count`, so an unused slot
/// contributes nothing even if the shader looped over all of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightSet {
    pub position_radius: [[f32; 4]; MAX_LIGHTS],
    pub color_intensity: [[f32; 4]; MAX_LIGHTS],
    /// How many slots are actually in use.
    pub count: usize,
}

impl Default for LightSet {
    // Spelled out rather than derived: a `[[f32; 4]; MAX_LIGHTS]` only carries a
    // derived `Default` up to 32 elements, and the limit grew past that.
    fn default() -> Self {
        LightSet {
            position_radius: [[0.0; 4]; MAX_LIGHTS],
            color_intensity: [[0.0; 4]; MAX_LIGHTS],
            count: 0,
        }
    }
}

impl LightSet {
    /// An empty set, which still costs a full upload because the layout is fixed.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Pack `lights`, keeping at most [`MAX_LIGHTS`].
    ///
    /// Silently dropping the overflow is deliberate: a map with more lamps than
    /// the shader can hold should still render, just without its last lamps,
    /// rather than fail to load. Slots are left zeroed.
    pub fn from_lights(lights: &[Light]) -> Self {
        Self::from_lights_with_slots(lights).0
    }

    /// As [`Self::from_lights`], but also reports where every input went.
    ///
    /// The returned vector is indexed by the caller's light list and holds the
    /// cbuffer slot each light was packed into, or [`None`] for a light that was
    /// dropped - broken position, or packed past the limit. The screen-space light
    /// grid (`crate::render::lightgrid`) needs this to write slot *numbers*, not
    /// light indices, into its cells: the shader indexes the packed arrays, so a
    /// grid cell that named the input index instead would point at the wrong lamp
    /// whenever a broken lamp had already been skipped.
    pub fn from_lights_with_slots(lights: &[Light]) -> (Self, Vec<Option<usize>>) {
        let mut set = LightSet::empty();
        // One answer per input, `None` until a light is actually packed in.
        let mut slots = vec![None; lights.len()];
        for (index, light) in lights.iter().enumerate() {
            // The buffer is full: everything after this is unpacked exactly like a
            // broken light would have been.
            if set.count == MAX_LIGHTS {
                break;
            }
            if !light.position.is_finite() {
                // Checked before the slot is claimed, so a broken light does not
                // punch a zero-filled hole in the middle of the packed array.
                continue;
            }
            let slot = set.count;
            let radius = if light.radius.is_finite() {
                light.radius.max(0.0)
            } else {
                0.0
            };
            let intensity = if light.intensity.is_finite() {
                light.intensity.max(0.0)
            } else {
                0.0
            };
            set.position_radius[slot] =
                [light.position.x, light.position.y, light.position.z, radius];
            let color = if light.color.is_finite() {
                light.color
            } else {
                Vec3::ZERO
            };
            set.color_intensity[slot] = [color.x, color.y, color.z, intensity];
            slots[index] = Some(slot);
            set.count += 1;
        }
        (set, slots)
    }

    /// Slots past `count` are all zero, so the shader can read them safely.
    pub fn unused_slots_are_zero(&self) -> bool {
        self.position_radius[self.count..]
            .iter()
            .chain(self.color_intensity[self.count..].iter())
            .all(|slot| slot.iter().all(|v| *v == 0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_light_is_brightest_at_its_centre() {
        let light = Light::new(Vec3::ZERO, 512.0);
        let at_centre = light.attenuation(Vec3::ZERO);
        let near = light.attenuation(Vec3::new(128.0, 0.0, 0.0));
        let far = light.attenuation(Vec3::new(400.0, 0.0, 0.0));
        assert!(at_centre > near, "{at_centre} should beat {near}");
        assert!(near > far, "{near} should beat {far}");
        assert_eq!(at_centre, 1.0, "the centre should be full strength");
    }

    #[test]
    fn a_light_stops_exactly_at_its_radius() {
        let light = Light::new(Vec3::ZERO, 512.0);
        assert!(light.attenuation(Vec3::new(511.0, 0.0, 0.0)) > 0.0);
        assert_eq!(light.attenuation(Vec3::new(512.0, 0.0, 0.0)), 0.0);
        assert_eq!(light.attenuation(Vec3::new(900.0, 0.0, 0.0)), 0.0);
    }

    #[test]
    fn a_larger_light_reaches_further() {
        let near = Light::new(Vec3::ZERO, 128.0);
        let far = Light::new(Vec3::ZERO, 1024.0);
        let point = Vec3::new(300.0, 0.0, 0.0);
        assert_eq!(near.attenuation(point), 0.0);
        assert!(far.attenuation(point) > 0.0);
    }

    #[test]
    fn a_light_with_no_radius_reaches_nothing_rather_than_dividing_by_zero() {
        for radius in [0.0, -5.0, f32::NAN, f32::INFINITY] {
            let light = Light::new(Vec3::ZERO, radius);
            assert_eq!(
                light.attenuation(Vec3::new(10.0, 0.0, 0.0)),
                0.0,
                "radius {radius}"
            );
        }
    }

    #[test]
    fn a_light_behind_a_surface_does_not_reach_it() {
        let light = Light::new(Vec3::new(0.0, 0.0, 100.0), 512.0);
        let floor_normal = Vec3::UP;
        let lit = light.contribution(Vec3::ZERO, floor_normal);
        assert!(
            lit.z > 0.0,
            "a light above a floor should light it: {lit:?}"
        );

        // The same light under the floor must not, or interiors would glow.
        let below = light.contribution(Vec3::ZERO, Vec3::DOWN);
        assert_eq!(
            below,
            Vec3::ZERO,
            "light leaked through the floor: {below:?}"
        );
    }

    #[test]
    fn intensity_and_colour_scale_the_contribution() {
        let light = Light::new(Vec3::new(0.0, 0.0, 64.0), 512.0);
        let base = light.contribution(Vec3::ZERO, Vec3::UP);
        let brighter = Light::new(Vec3::new(0.0, 0.0, 64.0), 512.0)
            .with_intensity(2.0)
            .contribution(Vec3::ZERO, Vec3::UP);
        assert!(
            (brighter.x - base.x * 2.0).abs() < 1e-5,
            "{brighter:?} vs {base:?}"
        );

        let red = Light::new(Vec3::new(0.0, 0.0, 64.0), 512.0)
            .with_color(Vec3::new(1.0, 0.0, 0.0))
            .contribution(Vec3::ZERO, Vec3::UP);
        assert!(red.x > 0.0 && red.y == 0.0 && red.z == 0.0, "{red:?}");
    }

    #[test]
    fn a_surface_facing_away_from_every_light_stays_dark() {
        let light = Light::new(Vec3::ZERO, 512.0);
        assert_eq!(light.contribution(Vec3::ZERO, Vec3::DOWN), Vec3::ZERO);
    }

    #[test]
    fn packing_keeps_position_radius_and_colour_together() {
        let light = Light::new(Vec3::new(1.0, 2.0, 3.0), 256.0)
            .with_color(Vec3::new(0.1, 0.2, 0.3))
            .with_intensity(0.75);
        let set = LightSet::from_lights(&[light]);
        assert_eq!(set.count, 1);
        assert_eq!(set.position_radius[0], [1.0, 2.0, 3.0, 256.0]);
        assert_eq!(set.color_intensity[0], [0.1, 0.2, 0.3, 0.75]);
    }

    #[test]
    fn an_empty_set_is_uploaded_but_reaches_nothing() {
        let set = LightSet::empty();
        assert_eq!(set.count, 0);
        assert!(set.unused_slots_are_zero());
    }

    #[test]
    fn packing_more_lights_than_the_shader_holds_keeps_the_first_ones() {
        let lights: Vec<Light> = (0..MAX_LIGHTS + 5)
            .map(|i| Light::new(Vec3::new(i as f32 * 10.0, 0.0, 0.0), 128.0))
            .collect();
        let (set, slots) = LightSet::from_lights_with_slots(&lights);
        assert_eq!(set.count, MAX_LIGHTS, "the shader cannot hold more");
        // The lamps past the limit were dropped, so the last kept slot holds the
        // lamp `MAX_LIGHTS - 1` steps along the row.
        let expected = (MAX_LIGHTS - 1) as f32 * 10.0;
        assert_eq!(set.position_radius[MAX_LIGHTS - 1][0], expected);
        assert!(
            set.unused_slots_are_zero(),
            "the dropped slot must stay zeroed"
        );
        // The overflow reports itself, slot by slot, so the light grid can name
        // packed slots rather than input positions.
        assert_eq!(slots.len(), MAX_LIGHTS + 5);
        assert!(slots[..MAX_LIGHTS].iter().all(|slot| slot.is_some()));
        assert!(slots[MAX_LIGHTS..].iter().all(|slot| slot.is_none()));
    }

    #[test]
    fn a_broken_light_takes_no_slot_so_the_mapping_stays_dense() {
        // The healthy light must not be orphaned by the NaN in front of it: a hole
        // in the mapping makes the grid name a slot that holds nothing.
        let lights = vec![
            Light::new(Vec3::new(f32::NAN, 0.0, 0.0), 128.0),
            Light::new(Vec3::new(1.0, 2.0, 3.0), 128.0),
        ];
        let (set, slots) = LightSet::from_lights_with_slots(&lights);
        assert_eq!(set.count, 1, "the broken light should not take a slot");
        assert_eq!(set.position_radius[0][0], 1.0);
        assert_eq!(slots[0], None, "the broken light maps to nothing");
        assert_eq!(slots[1], Some(0), "the healthy light takes slot 0");
    }

    #[test]
    fn a_light_in_a_nonsense_place_is_dropped_rather_than_packed() {
        let lights = vec![
            Light::new(Vec3::new(f32::NAN, 0.0, 0.0), 128.0),
            Light::new(Vec3::new(1.0, 2.0, 3.0), 128.0),
        ];
        let (set, slots) = LightSet::from_lights_with_slots(&lights);
        assert_eq!(set.count, 1, "the broken light should not take a slot");
        assert_eq!(set.position_radius[0][0], 1.0);
        assert_eq!(slots[0], None);
    }

    #[test]
    fn broken_light_numbers_are_flattened_instead_of_poisoning_the_shader() {
        let light = Light {
            position: Vec3::ZERO,
            color: Vec3::ZERO,
            radius: f32::NAN,
            intensity: f32::NEG_INFINITY,
        };
        let set = LightSet::from_lights(&[light]);
        assert_eq!(set.position_radius[0][3], 0.0, "radius");
        assert_eq!(set.color_intensity[0][3], 0.0, "intensity");
        assert!(set.position_radius[0].iter().all(|v| v.is_finite()));
    }

    #[test]
    fn a_negative_radius_is_clamped_rather_than_lighting_everything() {
        let set = LightSet::from_lights(&[Light::new(Vec3::ZERO, -100.0)]);
        assert_eq!(set.position_radius[0][3], 0.0);
    }

    #[test]
    fn the_packed_arrays_are_the_size_the_shader_expects() {
        // Two float4 per light; the cbuffer layout depends on this being exact.
        assert_eq!(
            std::mem::size_of::<[f32; 4]>() * MAX_LIGHTS * 2,
            MAX_LIGHTS * 32
        );
        let set = LightSet::empty();
        assert_eq!(set.position_radius.len(), MAX_LIGHTS);
        assert_eq!(set.color_intensity.len(), MAX_LIGHTS);
    }
}
