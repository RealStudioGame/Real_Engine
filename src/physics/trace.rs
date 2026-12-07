//! World collision primitives shared by client and server.
//!
//! This is the Rust counterpart of Source's `trace_t`, `CTraceFilter` and the
//! hull/solid pair from `clip.cpp`.

use crate::math::{Vec3, ZERO};
use std::ops::Range;

/// Surface behaviour flags stored on brushes. Bit values match Source's `CONTENTS_*`.
pub type Contents = u32;

/// Nothing inside, the default for an empty trace.
pub const CONTENTS_EMPTY: Contents = 0;

/// Solid for every object.
pub const CONTENTS_SOLID: Contents = 1 << 0;
/// Solid for players only.
pub const CONTENTS_PLAYERCLIP: Contents = 1 << 1;
/// Window: solid for bullets, not for movement.
pub const CONTENTS_WINDOW: Contents = 1 << 2;
/// Grate: not solid, but occludes like a surface.
pub const CONTENTS_GRATE: Contents = 1 << 3;
/// Debris, non-solid clutter.
pub const CONTENTS_DEBRIS: Contents = 1 << 4;
/// Trigger brush: touch-only.
pub const CONTENTS_TRIGGER: Contents = 1 << 5;
/// Damage volume (e.g. `trigger_hurt`).
pub const CONTENTS_LAVA: Contents = 1 << 6;
/// Move-blocking volume that still lets bullets through.
pub const CONTENTS_SLIME: Contents = 1 << 7;
/// Water: slows movement.
pub const CONTENTS_WATER: Contents = 1 << 8;
/// Flesh of a player or NPC.
pub const CONTENTS_MONSTER: Contents = 1 << 9;

/// True when the contents block a walking player.
#[inline]
pub fn blocks_player(c: Contents) -> bool {
    c & CONTENTS_SOLID != 0 || c & CONTENTS_PLAYERCLIP != 0 || c & CONTENTS_SLIME != 0
}

/// True when the contents stop a line of sight / bullet trace.
#[inline]
pub fn blocks_sight(c: Contents) -> bool {
    c & (CONTENTS_SOLID | CONTENTS_WINDOW | CONTENTS_GRATE | CONTENTS_MONSTER | CONTENTS_DEBRIS) != 0
}

/// The swept hull used for a trace, in local space. `mins` is usually zero or
/// positive, `maxs` negative, as in Source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hull {
    pub mins: Vec3,
    pub maxs: Vec3,
}

impl Default for Hull {
    fn default() -> Self {
        Self::NULL
    }
}

impl Hull {
    pub const NULL: Hull = Hull {
        mins: ZERO,
        maxs: ZERO,
    };

    pub const fn new(mins: Vec3, maxs: Vec3) -> Self {
        Self { mins, maxs }
    }

    /// Standard player hull: 32x32x72 units standing (Source's `VEC_HULL_MIN/MAX`).
    pub const fn player_stand() -> Self {
        Self {
            mins: Vec3::new(-16.0, -16.0, 0.0),
            maxs: Vec3::new(16.0, 16.0, 72.0),
        }
    }

    /// Ducking player hull.
    pub const fn player_duck() -> Self {
        Self {
            mins: Vec3::new(-16.0, -16.0, 0.0),
            maxs: Vec3::new(16.0, 16.0, 36.0),
        }
    }

    #[inline]
    pub fn height(&self) -> f32 {
        self.maxs.z - self.mins.z
    }

    #[inline]
    pub fn size_xy(&self) -> (f32, f32) {
        (
            self.maxs.x - self.mins.x,
            self.maxs.y - self.mins.y,
        )
    }

    /// Foot position of a hull whose origin is at `origin`.
    #[inline]
    pub fn feet(&self, origin: Vec3) -> Vec3 {
        origin - self.mins
    }

    /// Translate the hull so `origin` becomes the hull's origin point.
    #[inline]
    pub fn translated(&self, origin: Vec3) -> Hull {
        Self::new(self.mins + origin, self.maxs + origin)
    }
}

/// An infinite plane stored as `dot(normal, p) = dist`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    pub normal: Vec3,
    pub dist: f32,
}

impl Plane {
    /// Plane through `point` with `normal`, normalising the normal.
    pub fn from_point_normal(point: Vec3, normal: Vec3) -> Self {
        let n = normal.normalize_or(Vec3::new(0.0, 0.0, 1.0));
        Self {
            dist: n.dot(point),
            normal: n,
        }
    }

    #[inline]
    pub fn distance(&self, p: Vec3) -> f32 {
        self.normal.dot(p) - self.dist
    }

    #[inline]
    pub fn signed_distance(&self, p: Vec3) -> f32 {
        self.distance(p)
    }
}

/// Result of a trace, equivalent to Source's `CBaseTrace`.
#[derive(Clone, Copy, Debug)]
pub struct Trace {
    /// Fraction of the requested displacement travelled, 0..=1.
    pub fraction: f32,
    /// End position of the trace.
    pub endpos: Vec3,
    /// Surface normal at the impact.
    pub plane: Plane,
    /// Impact point.
    pub impact_point: Vec3,
    /// Entity hit, if any.
    pub entity: Option<crate::core::types::EntityId>,
    /// Brush contents at the impact.
    pub contents: Contents,
    /// Start position, kept for step-move logic.
    pub startpos: Vec3,
    /// True when the trace started inside solid.
    pub startsolid: bool,
    /// True when the whole sweep was blocked.
    pub allsolid: bool,
}

impl Default for Trace {
    fn default() -> Self {
        Self {
            fraction: 1.0,
            endpos: ZERO,
            plane: Plane {
                normal: Vec3::new(0.0, 0.0, 1.0),
                dist: 0.0,
            },
            impact_point: ZERO,
            entity: None,
            contents: CONTENTS_EMPTY,
            startpos: ZERO,
            startsolid: false,
            allsolid: false,
        }
    }
}

impl Trace {
    /// A trace that travelled the full sweep with no hit.
    pub fn miss(start: Vec3, end: Vec3) -> Self {
        Self {
            fraction: 1.0,
            endpos: end,
            impact_point: end,
            startpos: start,
            ..Default::default()
        }
    }

    /// Displacement actually travelled.
    #[inline]
    pub fn displacement(&self) -> Vec3 {
        self.endpos - self.startpos
    }

    /// Did the trace hit something solid?
    #[inline]
    pub fn hit(&self) -> bool {
        self.fraction < 1.0 || self.startsolid
    }

    /// True when the impact was a floor within `angle_tolerance` degrees of horizontal.
    pub fn is_ground(&self, angle_tolerance: f32) -> bool {
        self.plane.normal.z >= angle_tolerance
    }
}

/// Ray/hull input parameters, the equivalent of Source's `Ray_t`.
///
/// The sweep is given as start/end world positions. Traces return a fraction of
/// the segment travelled, exactly like Source, which keeps `ClipMoveTo` /
/// `PM_SlideMove` code portable between the two.
#[derive(Clone, Debug)]
pub struct Ray {
    pub start: Vec3,
    pub end: Vec3,
    /// Optional hull; when set this is a swept-box trace rather than a ray.
    pub hull: Option<Hull>,
    /// Skip brushes whose contents are triggers.
    pub ignore_triggers: bool,
    /// Skip brushes whose contents are debris.
    pub ignore_debris: bool,
    /// Restrict the sweep to this fraction window of the segment.
    pub fraction: Range<f32>,
}

impl Ray {
    pub fn line(start: Vec3, end: Vec3) -> Self {
        Self {
            start,
            end,
            hull: None,
            ignore_triggers: false,
            ignore_debris: false,
            fraction: 0.0..1.0,
        }
    }

    /// Line trace that ignores non-solid volumes (bullets/line of sight).
    pub fn line_solid(start: Vec3, end: Vec3) -> Self {
        let mut r = Self::line(start, end);
        r.ignore_triggers = true;
        r.ignore_debris = true;
        r
    }

    pub fn hull(start: Vec3, end: Vec3, hull: Hull) -> Self {
        Self {
            start,
            end,
            hull: Some(hull),
            ignore_triggers: false,
            ignore_debris: false,
            fraction: 0.0..1.0,
        }
    }

    /// Hull trace that ignores triggers and debris.
    pub fn hull_solid(start: Vec3, end: Vec3, hull: Hull) -> Self {
        let mut r = Self::hull(start, end, hull);
        r.ignore_triggers = true;
        r.ignore_debris = true;
        r
    }

    /// Full displacement the sweep wants to travel.
    #[inline]
    pub fn displacement(&self) -> Vec3 {
        self.end - self.start
    }

    /// Length of the requested sweep.
    #[inline]
    pub fn length(&self) -> f32 {
        self.displacement().length()
    }

    /// Unit direction, `ZERO` for a zero-length sweep.
    #[inline]
    pub fn direction(&self) -> Vec3 {
        self.displacement().normalize_or_zero()
    }

    /// World position at fraction `t` along the sweep.
    #[inline]
    pub fn point_at(&self, t: f32) -> Vec3 {
        self.start + self.displacement() * t
    }

    /// Shorten the ray so it can never travel past `t` of the original segment.
    pub fn with_max_fraction(&self, t: f32) -> Self {
        let mut r = self.clone();
        r.fraction = 0.0..t.clamp(0.0, self.fraction.end);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hull_translation_moves_extents() {
        let h = Hull::player_stand().translated(Vec3::new(10.0, 0.0, 0.0));
        assert_eq!(h.mins.x, -6.0);
        assert_eq!(h.maxs.x, 26.0);
    }

    #[test]
    fn player_hull_dimensions() {
        let h = Hull::player_stand();
        assert_eq!(h.height(), 72.0);
        assert_eq!(h.size_xy(), (32.0, 32.0));
    }

    #[test]
    fn contents_classification() {
        assert!(blocks_player(CONTENTS_SOLID));
        assert!(blocks_player(CONTENTS_PLAYERCLIP));
        assert!(!blocks_player(CONTENTS_TRIGGER));
        assert!(blocks_sight(CONTENTS_WINDOW));
        assert!(!blocks_sight(CONTENTS_TRIGGER));
    }

    #[test]
    fn trace_default_is_a_miss() {
        let t = Trace::miss(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0));
        assert!(!t.hit());
        assert_eq!(t.displacement(), Vec3::new(10.0, 0.0, 0.0));
    }

    #[test]
    fn plane_distance_sign() {
        let p = Plane::from_point_normal(Vec3::new(0.0, 0.0, 5.0), Vec3::new(0.0, 0.0, 1.0));
        assert!((p.distance(Vec3::new(0.0, 0.0, 8.0)) - 3.0).abs() < 1e-5);
        assert!((p.distance(Vec3::new(0.0, 0.0, 2.0)) + 3.0).abs() < 1e-5);
    }
}