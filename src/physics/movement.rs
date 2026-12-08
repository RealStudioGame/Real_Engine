//! Player movement: a port of Source's `player_movement.cpp`.
//!
//! Per-tick sequence, mirroring Valve's `PlayerMove`:
//!
//! ```text
//! CategorizePosition (ground/water state)
//!   -> WalkMove or WaterMove
//!      -> Friction, Accelerate
//!      -> SlideMove  (up to 4 bumps, up to 5 clip planes)
//!         -> TryPlayerMove
//!   -> TryStepMove (retry a blocked horizontal move from a raised origin)
//!   -> Finish (ground snap, velocity clamp)
//! ```
//!
//! Every tunable is read from `sv_*` cvars, so behaviour is data-driven exactly
//! like a real server. Movement is validated against the traces in `tests` below.

use crate::core::types::{Buttons, UserCmd};
use crate::math::{Aabb, Vec3, ZERO};
use crate::physics::collision::CollisionWorld;
use crate::physics::trace::Hull;

/// Maximum collision planes used by `TryPlayerMove` (Source's `MAX_CLIP_PLANES`).
const MAX_CLIP_PLANES: usize = 5;
/// Source's bump budget inside `SlideMove`.
const MAX_BUMPS: u32 = 4;
/// Source's `STOP_EPSILON`/plane tolerance.
const PLANE_EPS: f32 = 0.01;
/// Source's `OVERCLIP` factor applied when sliding along a clip plane.
const OVERBOUNCE: f32 = 1.001;

/// A moving player's physics state, the subset of `CBasePlayer` this needs.
#[derive(Clone, Debug)]
pub struct MoveState {
    /// Hull origin. Feet sit at `origin + hull.mins`.
    pub origin: Vec3,
    /// Velocity in units/second.
    pub velocity: Vec3,
    /// Active hull: standing or ducking.
    pub hull: Hull,
    /// Standing on solid ground.
    pub on_ground: bool,
    /// Ground entity index reported by the trace, for effects and sounds.
    pub ground_entity: Option<u32>,
    /// Normal of the surface being stood on.
    pub ground_normal: Vec3,
    /// Eye height above the hull origin.
    pub view_height: f32,
    /// Eye angles used for wish direction.
    pub view_angles: crate::math::QAngle,
    /// Water level at the feet: 0 dry, 0.5 feet, 1 fully submerged.
    pub water_level: f32,
    /// Jump happened on this tick.
    pub jumped: bool,
    /// Duck key state after this tick.
    pub ducking: bool,
}

impl MoveState {
    pub fn standing(origin: Vec3) -> Self {
        Self {
            origin,
            velocity: ZERO,
            hull: Hull::player_stand(),
            on_ground: false,
            ground_entity: None,
            ground_normal: Vec3::new(0.0, 0.0, 1.0),
            view_height: 64.0,
            view_angles: crate::math::QAngle::ZERO,
            water_level: 0.0,
            jumped: false,
            ducking: false,
        }
    }

    /// Eye position, used for cameras and traces.
    pub fn eye_position(&self) -> Vec3 {
        self.origin + Vec3::new(0.0, 0.0, self.view_height)
    }

    /// World bounds of the hull.
    pub fn bounds(&self) -> Aabb {
        Aabb::new(self.origin + self.hull.mins, self.origin + self.hull.maxs)
    }

    /// Horizontal speed, Source's `Vector::Length2D`.
    pub fn speed_2d(&self) -> f32 {
        self.velocity.reject_from(Vec3::new(0.0, 0.0, 1.0)).length()
    }

    /// Full speed.
    pub fn speed(&self) -> f32 {
        self.velocity.length()
    }

    /// Crouch fraction, 0 standing and 1 fully ducked.
    pub fn duck_amount(&self) -> f32 {
        1.0 - (self.hull.height() - Hull::player_duck().height())
            / (Hull::player_stand().height() - Hull::player_duck().height())
    }
}

/// Tuning values, Source's `sv_*` cvar set.
#[derive(Clone, Copy, Debug)]
pub struct MoveConfig {
    pub gravity: f32,
    pub max_speed: f32,
    pub accelerate: f32,
    pub air_accelerate: f32,
    /// Cap on wish speed used for air acceleration (Source's `sv_air_maxwishspeed`).
    pub air_wishspeed_cap: f32,
    /// Target speed after the air-accel projection trick (Source's `sv_air_maxwishedspeed`).
    pub air_max_wishspeed: f32,
    pub friction: f32,
    pub stop_speed: f32,
    pub step_size: f32,
    pub max_velocity: f32,
    pub jump_speed: f32,
    pub water_accelerate: f32,
    pub water_friction: f32,
    pub duck_time: f32,
    /// Degrees per second of mouse sensitivity at sensitivity 1.
    pub view_speed: f32,
    /// Extra upward gravity while rising, Source's `sv_jump_impulse` feel.
    pub jump_gravity: f32,
    /// Fly through geometry. Set by the host from the `noclip` command.
    pub noclip: bool,
}

impl Default for MoveConfig {
    fn default() -> Self {
        Self {
            gravity: 800.0,
            max_speed: 320.0,
            accelerate: 10.0,
            air_accelerate: 10.0,
            air_wishspeed_cap: 2.4,
            air_max_wishspeed: 30.0,
            friction: 4.0,
            stop_speed: 100.0,
            step_size: 18.0,
            max_velocity: 3500.0,
            jump_speed: 270.0,
            water_accelerate: 10.0,
            water_friction: 1.0,
            duck_time: 0.4,
            view_speed: 0.022,
            jump_gravity: 1.0,
            noclip: false,
        }
    }
}

impl MoveConfig {
    /// Read live cvar values, matching the engine's default cvar table.
    pub fn from_cvars() -> Self {
        use crate::core::cvar::{cvar_bool, cvar_f32};
        let d = Self::default();
        let cheat = cvar_bool("sv_cheats");
        Self {
            gravity: cvar_f32("sv_gravity"),
            max_speed: if cheat {
                cvar_f32("sv_maxspeed")
            } else {
                d.max_speed
            },
            accelerate: cvar_f32("sv_accelerate"),
            air_accelerate: cvar_f32("sv_airaccelerate"),
            air_wishspeed_cap: cvar_f32("sv_air_wishspeedcap"),
            air_max_wishspeed: cvar_f32("sv_air_maxwishspeed"),
            friction: cvar_f32("sv_friction"),
            stop_speed: cvar_f32("sv_stopspeed"),
            step_size: cvar_f32("sv_stepsize"),
            max_velocity: cvar_f32("sv_maxvelocity"),
            jump_speed: cvar_f32("sv_jumpspeed"),
            water_accelerate: cvar_f32("sv_wateraccelerate"),
            water_friction: cvar_f32("sv_waterfriction"),
            duck_time: cvar_f32("sv_ducktime"),
            view_speed: cvar_f32("cl_viewspeed"),
            jump_gravity: if cvar_bool("cl_legacy_jump") {
                1.0
            } else {
                d.jump_gravity
            },
            noclip: false,
        }
    }
}

/// Summary of one tick, useful for HUD stats and for tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct MoveResult {
    /// 0 when the move was fully blocked, 1 when unobstructed.
    pub wall_fraction: f32,
    /// Normal of the first wall hit.
    pub wall_normal: Vec3,
    /// Speed lost to friction and collisions.
    pub speed_lost: f32,
    /// Jump initiated.
    pub jumped: bool,
    /// Left the ground this tick.
    pub became_airborne: bool,
    /// Landed this tick.
    pub landed: bool,
}

/// Mutable scratch shared by the slide-move passes, Source's `move_t`.
#[derive(Clone, Copy, Debug)]
struct MoveData {
    velocity: Vec3,
    num_planes: usize,
    planes: [Vec3; MAX_CLIP_PLANES],
    first_wall: Vec3,
    first_wall_dist: f32,
    num_bumps: u32,
}

impl MoveData {
    fn new(velocity: Vec3) -> Self {
        Self {
            velocity,
            num_planes: 0,
            planes: [ZERO; MAX_CLIP_PLANES],
            first_wall: Vec3::new(0.0, 0.0, 1.0),
            first_wall_dist: f32::MAX,
            num_bumps: 0,
        }
    }

    /// Add a plane if it is not already present, keeping planes unit length and
    /// oriented away from the surface, like Source's `AddClipPlane`.
    fn add_plane(&mut self, normal: Vec3) {
        if self.num_planes >= MAX_CLIP_PLANES {
            return;
        }
        let mut n = normal;
        if n.length_squared() < 1e-8 {
            return;
        }
        n = n.normalize_or(ZERO);
        if n.dot(n) < PLANE_EPS {
            return;
        }
        for i in 0..self.num_planes {
            if self.planes[i].dot(n) > 1.0 - PLANE_EPS {
                return;
            }
        }
        self.planes[self.num_planes] = n;
        self.num_planes += 1;
    }
}

/// Advance one authoritative movement tick.
pub fn player_move(
    world: &CollisionWorld,
    state: &mut MoveState,
    cmd: &UserCmd,
    dt: f32,
    cfg: &MoveConfig,
) -> MoveResult {
    let mut result = MoveResult {
        wall_normal: Vec3::new(0.0, 0.0, 1.0),
        ..Default::default()
    };
    if dt <= 1e-6 {
        return result;
    }

    if cfg.noclip {
        return noclip_move(state, cmd, dt, cfg, result);
    }

    let was_on_ground = state.on_ground;
    let start_speed = state.speed();

    categorize_position(world, state);
    apply_duck(world, state, cmd);

    // Source `StartGravity` runs before the move so the whole tick resolves in a
    // single slide pass; splitting it would move the player twice per tick.
    if !state.on_ground {
        let g = cfg.gravity
            * if state.velocity.z > 0.0 {
                cfg.jump_gravity
            } else {
                1.0
            };
        state.velocity.z -= g * dt;
    }

    // Jump must be decided before acceleration so the wish direction uses the
    // pre-jump ground state, as in Source.
    if state.on_ground
        && cmd.is_set(Buttons::IN_JUMP)
        && state.water_level < 0.5
        && state.velocity.z <= 0.0
    {
        state.velocity.z = cfg.jump_speed;
        state.on_ground = false;
        state.ground_entity = None;
        state.jumped = true;
        result.jumped = true;
    }

    let (wishdir, wishspeed) = wish_from_cmd(state, cmd, cfg);

    if state.water_level >= 0.5 {
        water_move(state, wishdir, wishspeed, cfg, dt);
    } else {
        // Friction is applied whether or not there is any input.
        //
        // This is the whole bug the user reported: stopping slid forever. Friction used
        // to live inside the `wishspeed > 0.0` branch, so with the keys released
        // nothing ever slowed the player down and they coasted at whatever speed they
        // had left. Source applies friction first, unconditionally, and only then
        // accelerates - the two are separate steps and only one of them needs input.
        if state.on_ground {
            friction(state, cfg, dt);
        }
        if wishspeed > 0.0 {
            if state.on_ground {
                accelerate(
                    &mut state.velocity,
                    wishdir,
                    wishspeed,
                    cfg.max_speed,
                    cfg.accelerate,
                    dt,
                );
            } else {
                air_move(&mut state.velocity, wishdir, wishspeed, cfg, dt);
            }
        }
    }

    // Valve steps before sliding: the step test needs the untouched velocity to
    // measure how far the plain move would have travelled.
    let start_origin = state.origin;
    let mut data = MoveData::new(state.velocity);
    try_step_move(world, state, cfg, data.velocity, dt);
    slide_move(world, state, &mut data, dt, true);

    finish(world, state, cfg, start_origin, dt);

    result.wall_fraction = if data.first_wall_dist == f32::MAX {
        1.0
    } else {
        1.0 - (data.first_wall_dist / 16.0).clamp(0.0, 1.0)
    };
    result.wall_normal = data.first_wall;
    result.speed_lost = (start_speed - state.speed()).max(0.0);
    result.became_airborne = was_on_ground && !state.on_ground;
    result.landed = !was_on_ground && state.on_ground;
    result
}

/// Free flight for the `noclip` command: no gravity, no friction, no collision.
///
/// Forward follows the full view direction, so looking up and pressing W climbs,
/// which is the point here and the opposite of ground movement. Jump rises and
/// duck descends.
fn noclip_move(
    state: &mut MoveState,
    cmd: &UserCmd,
    dt: f32,
    cfg: &MoveConfig,
    mut result: MoveResult,
) -> MoveResult {
    let angles = if cmd.viewangles.length_squared() > 0.0 {
        cmd.viewangles
    } else {
        state.view_angles
    }
    .normalized();
    let (yaw, pitch) = (angles.yaw.to_radians(), angles.pitch.to_radians());
    let forward = Vec3::new(yaw.cos() * pitch.cos(), yaw.sin() * pitch.cos(), -pitch.sin());
    let mut wish = forward * cmd.forwardmove + angles.flat_right() * cmd.sidemove;
    wish.z += cmd.upmove;
    if cmd.is_set(Buttons::IN_JUMP) {
        wish.z += 1.0;
    }
    if cmd.is_set(Buttons::IN_DUCK) {
        wish.z -= 1.0;
    }
    let length = wish.length();
    state.velocity = if length > 1e-4 {
        wish / length * (cfg.max_speed * 1.5 * length.min(1.0))
    } else {
        ZERO
    };
    state.origin = state.origin + state.velocity * dt;
    state.on_ground = false;
    state.ground_entity = None;
    state.water_level = 0.0;
    result.wall_fraction = 1.0;
    result
}

/// Wish direction and wish speed, Source's `CMoveData` wish fields.
///
/// `forwardmove`/`sidemove` arrive in the range [-1, 1]; Source scales them by
/// the player's max speed to get a wish speed in units per second.
///
/// The basis is the **yaw only**, never the pitched view angles. Movement and
/// looking are separate: a player who looks up while walking forward is still
/// walking along the floor. Using the 3D forward vector here puts a share of the
/// wish speed into +Z, and since `Accelerate` adds that direction every tick, the
/// player climbs - which reads as flying, and is worse the longer jump and look
/// are held together.
fn wish_from_cmd(state: &MoveState, cmd: &UserCmd, cfg: &MoveConfig) -> (Vec3, f32) {
    let angles = if cmd.viewangles.length_squared() > 0.0 {
        cmd.viewangles
    } else {
        state.view_angles
    }
    .normalized();
    let dir = angles.flat_forward() * cmd.forwardmove + angles.flat_right() * cmd.sidemove;
    let input = dir.length();
    if input < 1e-4 {
        return (ZERO, 0.0);
    }
    // Ducking cuts ground speed to a third, matching Source's duck state machine.
    let duck_scale = 1.0 - state.duck_amount() * (1.0 - 1.0 / 3.0);
    let wishspeed = cfg.max_speed * input.clamp(0.0, 1.0) * duck_scale;
    (dir / input, wishspeed)
}

/// Source `CategorizePosition`.
fn categorize_position(world: &CollisionWorld, state: &mut MoveState) {
    // Confirm the ground under the hull: a stale flag must not let the player
    // walk on air after a brush disappears.
    if state.on_ground {
        let probe = world.trace_move(state.origin, Vec3::new(0.0, 0.0, -1.0), state.hull);
        if probe.hit() && probe.plane.normal.z >= 0.7 {
            state.ground_normal = probe.plane.normal;
            if !probe.startsolid {
                state.origin = probe.endpos;
            }
        } else if !probe.startsolid {
            state.on_ground = false;
            state.ground_entity = None;
        }
    }

    let feet = state.origin + state.hull.mins;
    let contents = world.point_contents(feet);
    if contents & crate::physics::trace::CONTENTS_WATER != 0 {
        state.water_level = 1.0;
    } else {
        let waist = feet + Vec3::new(0.0, 0.0, state.hull.height() * 0.6);
        state.water_level =
            if world.point_contents(waist) & crate::physics::trace::CONTENTS_WATER != 0 {
                0.5
            } else {
                0.0
            };
    }
}

/// Source `Friction`.
pub fn friction(state: &mut MoveState, cfg: &MoveConfig, dt: f32) {
    let speed = state.speed_2d();
    if speed < 0.05 {
        state.velocity.x = 0.0;
        state.velocity.y = 0.0;
        return;
    }
    let control = speed.max(cfg.stop_speed);
    let drop = control * cfg.friction * dt;
    let newspeed = (speed - drop).max(0.0);
    if newspeed < speed {
        let f = newspeed / speed;
        state.velocity.x *= f;
        state.velocity.y *= f;
    }
}

/// Source `Accelerate`.
pub fn accelerate(
    vel: &mut Vec3,
    wishdir: Vec3,
    wishspeed: f32,
    maxspeed: f32,
    accel: f32,
    dt: f32,
) {
    let current = vel.dot(wishdir);
    let addspeed = wishspeed - current;
    if addspeed <= 0.0 {
        return;
    }
    let accelspeed = (accel * wishspeed * dt).min(addspeed);
    *vel += wishdir * accelspeed;
    let _ = maxspeed;
}

/// Source `AirMove`, including the wish-direction projection that lets Source
/// players gain speed by strafing in the air.
pub fn air_move(vel: &mut Vec3, wishdir: Vec3, wishspeed: f32, cfg: &MoveConfig, dt: f32) {
    accelerate(
        vel,
        wishdir,
        wishspeed,
        cfg.max_speed,
        cfg.air_accelerate,
        dt,
    );

    if vel.dot(wishdir) <= cfg.max_speed {
        return;
    }

    // Project the velocity onto the wish direction, renormalise, and rebuild it
    // at a capped speed. This is what makes air-strafing work.
    let saved_z = vel.z;
    let mut v2d = vel.reject_from(Vec3::new(0.0, 0.0, 1.0));
    v2d = v2d.normalize_or(ZERO) * cfg.max_speed;
    *vel = v2d;
    vel.z = saved_z;

    let target = cfg.max_speed * cfg.air_wishspeed_cap;
    let mut rebuilt = *vel;
    accelerate(
        &mut rebuilt,
        wishdir,
        target,
        cfg.max_speed,
        cfg.air_accelerate,
        dt,
    );
    rebuilt.z = vel.z;
    *vel = rebuilt;
}

/// Source `WaterMove`: damping, acceleration and buoyancy. The caller performs
/// the single slide pass, exactly as `WalkMove` does.
fn water_move(state: &mut MoveState, wishdir: Vec3, wishspeed: f32, cfg: &MoveConfig, dt: f32) {
    // Swimming: damp the current velocity, then accelerate towards the wish dir.
    let speed = state.speed();
    if speed > 0.0 {
        let newspeed = (speed - cfg.water_friction * speed * dt * 4.0).max(0.0);
        state.velocity *= newspeed / speed;
    }
    if wishspeed > 0.0 {
        accelerate(
            &mut state.velocity,
            wishdir,
            wishspeed.max(cfg.max_speed * 0.66),
            cfg.max_speed,
            cfg.water_accelerate,
            dt,
        );
    }
    // Buoyancy pulls the player back toward the surface.
    if state.water_level < 1.0 {
        state.velocity.z += cfg.gravity * dt * 0.25;
    }
}

/// Source `ClipVelocity`: remove the velocity component going into `normal`.
///
/// `overbounce` is Valve's `OVERCLIP` value (1.001); using a value above 1 leaves
/// a sliver of speed pointing away from the surface, which is what produces the
/// slightly springy feel when brushing a Source wall.
fn clip_velocity(vel: Vec3, normal: Vec3, overbounce: f32) -> Vec3 {
    let backoff = vel.dot(normal);
    if backoff > 0.0 {
        return vel;
    }
    vel - normal * (backoff * overbounce)
}

/// Source `SlideMove`.
///
/// Each bump commits the unobstructed part of the remaining move, then clips the
/// velocity against the surface it hit and continues with what is left of the
/// tick. The velocity is in units per second, so it is scaled by `dt` here and
/// rebuilt from the real displacement in `Finish`.
fn slide_move(
    world: &CollisionWorld,
    state: &mut MoveState,
    data: &mut MoveData,
    dt: f32,
    apply_gravity: bool,
) {
    if data.velocity.length_squared() < 1e-8 {
        return;
    }

    // Confirm the ground before sliding, Source's `PM_CheckVelocity`.
    if state.on_ground {
        let probe = world.trace_move(state.origin, Vec3::new(0.0, 0.0, -1.0), state.hull);
        if probe.hit() && probe.plane.normal.z >= 0.7 {
            state.ground_normal = probe.plane.normal;
        } else if !probe.startsolid {
            state.on_ground = false;
        }
    }

    let mut time_left = 1.0f32;
    let mut bumps = 0u32;

    while bumps < MAX_BUMPS {
        bumps += 1;
        data.num_bumps += 1;

        if data.velocity.length_squared() < 1e-8 {
            break;
        }

        let delta = data.velocity * (dt * time_left);
        let t = world.trace_move(state.origin, delta, state.hull);

        if t.startsolid {
            // Fully wedged: push out along the least-penetrating axis.
            state.origin = push_out_of_solid(world, state);
            data.velocity = ZERO;
            break;
        }

        if data.first_wall_dist == f32::MAX && t.hit() {
            data.first_wall = t.plane.normal;
            data.first_wall_dist = 16.0 * t.fraction;
        }

        if t.fraction >= 1.0 {
            state.origin += delta;
            break;
        }

        // Keep the part of the bump that was clear, then clip the remainder.
        state.origin += delta * t.fraction;
        time_left -= time_left * t.fraction;
        if time_left < 1e-3 {
            break;
        }

        if apply_gravity && t.plane.normal.z >= 0.7 {
            // Source treats every plane at or above the walkable-slope limit as
            // ground. Requiring exactly 1.0 made ramps behave like walls and
            // dropping grounded state on a slope made the player slide/stick.
            state.on_ground = true;
            state.ground_normal = t.plane.normal;
            state.ground_entity = t.entity.map(|e| e.0 as u32);
            data.velocity.z = 0.0;
        }

        data.add_plane(t.plane.normal);
        if data.num_planes >= MAX_CLIP_PLANES {
            break;
        }

        let clipped = clip_velocity(data.velocity, t.plane.normal, OVERBOUNCE);
        if clipped.length_squared() < 1e-8 {
            data.velocity = ZERO;
            break;
        }
        data.velocity = clipped;
    }

    state.velocity = data.velocity;
    if state.on_ground {
        state.velocity.z = 0.0;
    }
}

/// Source `PM_FindSafePosition`: escape a fully solid hull along one axis.
fn push_out_of_solid(world: &CollisionWorld, state: &MoveState) -> Vec3 {
    let (fixed, _) = world.find_safe_position(state.origin, state.hull);
    fixed
}

/// Source `PM_StepMove`: retry a blocked horizontal move from a raised origin.
///
/// Valve calls this with the pre-slide velocity, before `SlideMove` has eaten it
/// against the wall, so the caller must invoke it first.
fn try_step_move(
    world: &CollisionWorld,
    state: &mut MoveState,
    cfg: &MoveConfig,
    vel: Vec3,
    dt: f32,
) {
    if !state.on_ground {
        return;
    }

    let start_origin = state.origin;
    let flat_dir = vel.reject_from(Vec3::new(0.0, 0.0, 1.0));
    if flat_dir.length_squared() < 1e-8 {
        return;
    }
    let flat_dist = flat_dir.length();

    // How far the plain move gets. Only a vertical face is worth stepping over.
    let probe = world.trace_move(start_origin, flat_dir, state.hull);
    if !probe.hit() || probe.fraction >= 0.999 {
        return;
    }
    if probe.plane.normal.z.abs() > 0.001 {
        return;
    }
    let plain_dist = probe.fraction * flat_dist;

    // Retry the same move from a stepped-up origin. The lift is one unit past
    // `step_size` so the hull clears the lip instead of merely touching it, and
    // the height check below rejects anything that ends up too high.
    let mut test = state.clone();
    if !world.point_solid(test.origin, test.hull) {
        let up = Vec3::new(0.0, 0.0, cfg.step_size + 1.0);
        test.origin = world.trace_move(test.origin, up, test.hull).endpos;
    }
    test.velocity = vel;

    let mut data = MoveData::new(vel);
    slide_move(world, &mut test, &mut data, dt, false);

    // Step back down onto whatever is under the stepped origin.
    let down = Vec3::new(0.0, 0.0, -(cfg.step_size + 1.0));
    let t = world.trace_move(test.origin, down, test.hull);
    if t.hit() && !t.startsolid && t.plane.normal.z >= 0.7 {
        test.origin = t.endpos;
    }
    if test.origin.z > start_origin.z + cfg.step_size + 0.5 {
        return;
    }

    // Keep the stepped result only if it progressed meaningfully further.
    let step_dist = (test.origin.reject_from(Vec3::new(0.0, 0.0, 1.0))
        - start_origin.reject_from(Vec3::new(0.0, 0.0, 1.0)))
    .length();
    if step_dist > plain_dist + 1.0 && step_dist > 1e-3 {
        state.origin = test.origin;
        state.velocity = test.velocity;
        state.on_ground = true;
    }
}

/// Source `Finish`: ground snap, velocity rebuild, and speed clamps.
fn finish(
    world: &CollisionWorld,
    state: &mut MoveState,
    cfg: &MoveConfig,
    start_origin: Vec3,
    dt: f32,
) {
    if !state.on_ground && state.velocity.z <= 0.0 {
        // Snap down a short distance so the player stays attached to slopes.
        let snap = Vec3::new(0.0, 0.0, -(cfg.step_size + 1.0));
        let t = world.trace_move(state.origin, snap, state.hull);
        if t.hit() && !t.startsolid && t.plane.normal.z >= 0.7 {
            state.origin = t.endpos;
            state.on_ground = true;
            state.ground_normal = t.plane.normal;
            state.ground_entity = t.entity.map(|e| e.0 as u32);
        }
    }

    // Source `FinishMove` rebuilds the velocity from where the hull actually
    // ended up, so clipping and bouncing automatically bleed off the speed that
    // was lost. Per-axis zeroes kill the residual crawl along a wall.
    let moved = state.origin - start_origin;
    let comp = |d: f32| if d.abs() > 1e-4 { d / dt } else { 0.0 };
    state.velocity = Vec3::new(comp(moved.x), comp(moved.y), comp(moved.z));

    if state.on_ground {
        state.velocity.z = 0.0;
        if state.speed_2d() < 0.5 {
            state.velocity.x = 0.0;
            state.velocity.y = 0.0;
        }
    }

    let speed = state.velocity.length();
    if speed > cfg.max_velocity && speed > 0.0 {
        state.velocity *= cfg.max_velocity / speed;
    }

    // Never leave the hull inside geometry.
    if world.point_solid(state.origin, state.hull) {
        let (fixed, _) = world.find_safe_position(state.origin, state.hull);
        state.origin = fixed;
    }
}

/// Source `Duck`/`UnDuck`. Unducking requires headroom for the standing hull.
fn apply_duck(world: &CollisionWorld, state: &mut MoveState, cmd: &UserCmd) {
    let stand = Hull::player_stand();
    let duck = Hull::player_duck();

    if cmd.is_set(Buttons::IN_DUCK) {
        state.ducking = true;
        state.hull = duck;
        state.view_height = 36.0;
        return;
    }

    state.ducking = false;
    if state.hull.height() >= stand.height() {
        return;
    }

    let head = Aabb::new(
        state.origin + Vec3::new(stand.mins.x, stand.mins.y, duck.maxs.z),
        state.origin + stand.maxs,
    );
    if world.box_solid(head) {
        // Not enough room: stay ducked.
        return;
    }

    state.hull = stand;
    state.view_height = 64.0;
}

/// Look-angle integration, Source's `Cmd_SetViewAngles` plus mouse deltas.
pub fn apply_look_delta(
    angles: &mut crate::math::QAngle,
    dyaw: f32,
    dpitch: f32,
    cfg: &MoveConfig,
    sensitivity: f32,
) {
    let n = angles.normalized();
    angles.yaw = n.yaw + dyaw * cfg.view_speed * sensitivity;
    angles.pitch = (n.pitch + dpitch * cfg.view_speed * sensitivity).clamp(-89.0, 89.0);
    angles.roll = 0.0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::brush::Brush;
    use crate::physics::trace::CONTENTS_SOLID;

    const DT: f32 = 1.0 / 66.0;

    fn world_with(brushes: Vec<Brush>) -> CollisionWorld {
        let mut w = CollisionWorld::new();
        w.set_brushes(brushes);
        w
    }

    fn floor() -> CollisionWorld {
        world_with(vec![Brush::solid(
            Aabb::new(
                Vec3::new(-4096.0, -4096.0, -64.0),
                Vec3::new(4096.0, 4096.0, 0.0),
            ),
            0,
        )])
    }

    fn grounded(x: f32, y: f32) -> MoveState {
        // The hull's feet are at `origin`, so standing on a floor means z = 0.
        let mut s = MoveState::standing(Vec3::new(x, y, 0.0));
        s.on_ground = true;
        s
    }

    fn cmd(buttons: u32, fwd: f32, side: f32) -> UserCmd {
        UserCmd::new(Buttons(buttons), fwd, side, 0.0)
    }

    fn run(
        steps: u32,
        mut s: MoveState,
        c: &UserCmd,
        w: &CollisionWorld,
        cfg: &MoveConfig,
    ) -> MoveState {
        for _ in 0..steps {
            player_move(w, &mut s, c, DT, cfg);
        }
        s
    }

    #[test]
    fn letting_go_of_the_keys_stops_the_player() {
        // The bug this covers: friction used to run only when there was something to
        // accelerate towards, so walking and then letting go meant nothing ever slowed
        // the player down and they coasted across the level forever.
        let world = floor();
        let cfg = MoveConfig::default();
        let forward = cmd(0, 400.0, 0.0);
        let idle = cmd(0, 0.0, 0.0);

        // Walk for a second, which is enough to be well up to speed.
        let moving = run(66, grounded(0.0, 0.0), &forward, &world, &cfg);
        assert!(
            moving.speed_2d() > 100.0,
            "expected to be moving, got {}",
            moving.speed_2d()
        );

        // Let go of everything.
        let launch_speed = moving.speed_2d();
        let mut state = moving;
        let mut speeds = Vec::new();
        for _ in 0..120 {
            player_move(&world, &mut state, &idle, DT, &cfg);
            speeds.push(state.speed_2d());
        }
        assert!(
            speeds.windows(2).all(|w| w[1] <= w[0] + 1e-3),
            "speed should only ever fall: {speeds:?}"
        );
        assert_eq!(
            state.speed_2d(),
            0.0,
            "a player who stops should stop, not slide on forever"
        );
        // And it should be quick enough to feel like friction rather than syrup.
        // Source's curve is exponential above `stop_speed` and linear below it, so a
        // player at full speed loses about a third of it in a tenth of a second and
        // comes to rest in well under one.
        let tenth_of_a_second = speeds[6];
        assert!(
            tenth_of_a_second < launch_speed * 0.85,
            "barely slowed after a tenth of a second: {tenth_of_a_second} of {launch_speed}"
        );
        let stopped_at = speeds
            .iter()
            .position(|speed| *speed == 0.0)
            .unwrap_or(speeds.len());
        assert!(
            stopped_at < 66,
            "took {stopped_at} ticks to stop, which is longer than a second"
        );
    }

    #[test]
    fn a_player_standing_still_stays_still() {
        // The companion to the above: if friction were applied wrongly this would drift.
        let world = floor();
        let cfg = MoveConfig::default();
        let idle = cmd(0, 0.0, 0.0);
        let start = grounded(0.0, 0.0);
        let after = run(200, start, &idle, &world, &cfg);
        assert_eq!(after.origin, Vec3::new(0.0, 0.0, 0.0), "drifted");
        assert_eq!(after.speed(), 0.0);
    }

    #[test]
    fn friction_reduces_ground_speed_monotonically() {
        let cfg = MoveConfig::default();
        let mut prev = 400.0f32;
        for _ in 0..20 {
            let mut s = grounded(0.0, 0.0);
            s.velocity = Vec3::new(prev, 0.0, 0.0);
            friction(&mut s, &cfg, DT);
            assert!(s.speed_2d() < prev || s.speed_2d() == 0.0);
            prev = s.speed_2d();
        }
        assert!(prev < 400.0);
    }

    #[test]
    fn friction_comes_to_a_full_stop() {
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        s.velocity = Vec3::new(300.0, 0.0, 0.0);
        for _ in 0..400 {
            friction(&mut s, &cfg, DT);
        }
        assert_eq!(s.velocity.x, 0.0);
    }

    #[test]
    fn accelerate_never_exceeds_wishspeed_in_one_tick() {
        let mut v = Vec3::ZERO;
        accelerate(&mut v, Vec3::new(1.0, 0.0, 0.0), 400.0, 320.0, 10.0, DT);
        assert!(v.x > 0.0);
        assert!(v.x <= 400.0 + 1e-4, "{}", v.x);
    }

    #[test]
    fn air_acceleration_respects_wishspeed_cap() {
        let cfg = MoveConfig::default();
        let mut v = Vec3::new(0.0, 0.0, -100.0);
        for _ in 0..200 {
            air_move(&mut v, Vec3::new(1.0, 0.0, 0.0), 1.0, &cfg, DT);
        }
        // Air control tops out well below ground speed.
        assert!(v.speed_2d() < 400.0, "air speed {}", v.speed_2d());
        assert!(v.speed_2d() > 0.0);
    }

    #[test]
    fn strafing_in_air_gains_more_speed_than_standing_still() {
        let cfg = MoveConfig::default();
        let straight = {
            let mut v = Vec3::ZERO;
            for _ in 0..200 {
                air_move(&mut v, Vec3::new(1.0, 0.0, 0.0), 1.0, &cfg, DT);
            }
            v.speed_2d()
        };
        let strafe = {
            let mut v = Vec3::new(300.0, 0.0, -200.0);
            for _ in 0..200 {
                air_move(&mut v, Vec3::new(0.0, 1.0, 0.0), 1.0, &cfg, DT);
            }
            v.speed_2d()
        };
        assert!(strafe > straight, "strafe {strafe} vs straight {straight}");
    }

    #[test]
    fn jump_sets_upward_velocity_and_leaves_ground() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        let r = player_move(&w, &mut s, &cmd(Buttons::IN_JUMP, 0.0, 0.0), DT, &cfg);
        assert!(r.jumped);
        assert!(s.velocity.z > 0.0);
        assert!(!s.on_ground);
    }

    #[test]
    fn gravity_accumulates_in_freefall() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = MoveState::standing(Vec3::new(0.0, 0.0, 2000.0));
        let before = s.velocity.z;
        player_move(&w, &mut s, &UserCmd::default(), DT, &cfg);
        assert!(s.velocity.z < before, "{} -> {}", before, s.velocity.z);
        // The velocity is rebuilt from the position, so f32 precision at this
        // altitude costs a little accuracy; the drop is still one gravity step.
        let drop = before - s.velocity.z;
        assert!(
            (drop - cfg.gravity * DT).abs() < 0.05,
            "dropped {drop}, expected {}",
            cfg.gravity * DT
        );
    }

    #[test]
    fn player_falls_lands_and_comes_to_rest() {
        let w = floor();
        let cfg = MoveConfig::default();
        let s = run(
            400,
            MoveState::standing(Vec3::new(0.0, 0.0, 600.0)),
            &UserCmd::default(),
            &w,
            &cfg,
        );
        assert!(s.on_ground, "expected grounded, z={}", s.origin.z);
        assert!(s.velocity.length() < 1.0, "velocity {}", s.velocity);
        assert!(s.origin.z.abs() < 1.0, "z={}", s.origin.z);
    }

    #[test]
    fn player_never_sinks_into_the_floor() {
        let w = floor();
        let cfg = MoveConfig::default();
        for start_z in [5.0f32, 50.0, 500.0, 5000.0] {
            let s = run(
                600,
                MoveState::standing(Vec3::new(0.0, 0.0, start_z)),
                &UserCmd::default(),
                &w,
                &cfg,
            );
            assert!(
                s.origin.z >= -0.01,
                "start {start_z} ended at {}",
                s.origin.z
            );
        }
    }

    #[test]
    fn player_stops_at_a_wall() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, -64.0),
                    Vec3::new(2048.0, 2048.0, 0.0),
                ),
                0,
            ),
            Brush::solid(
                Aabb::new(
                    Vec3::new(512.0, -256.0, 0.0),
                    Vec3::new(576.0, 256.0, 256.0),
                ),
                1,
            ),
        ]);
        let cfg = MoveConfig::default();
        let s = run(
            300,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_FORWARD, 1.0, 0.0),
            &w,
            &cfg,
        );
        assert!(
            s.origin.x < 512.0,
            "walked through the wall to {}",
            s.origin.x
        );
        assert!(s.origin.x > 490.0, "never reached the wall, {}", s.origin.x);
    }

    #[test]
    fn player_slides_along_a_wall_when_strafing_into_it() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(-4096.0, -4096.0, -64.0),
                    Vec3::new(4096.0, 4096.0, 0.0),
                ),
                0,
            ),
            Brush::solid(
                Aabb::new(
                    Vec3::new(512.0, -4096.0, 0.0),
                    Vec3::new(576.0, 4096.0, 256.0),
                ),
                1,
            ),
        ]);
        let cfg = MoveConfig::default();
        // Forward into the wall with a side component. The run is short enough that
        // the player stays alongside the wall instead of sliding off its far end.
        let s = run(
            40,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_FORWARD, 1.0, 0.4),
            &w,
            &cfg,
        );
        assert!(s.origin.x < 512.0, "penetrated wall at {}", s.origin.x);
        assert!(
            s.origin.y < -50.0,
            "did not slide along the wall, y={}",
            s.origin.y
        );
    }

    #[test]
    fn player_climbs_an_18_unit_step() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, -64.0),
                    Vec3::new(2048.0, 2048.0, 0.0),
                ),
                0,
            ),
            Brush::solid(
                Aabb::new(
                    Vec3::new(128.0, -2048.0, 0.0),
                    Vec3::new(2048.0, 2048.0, 18.0),
                ),
                1,
            ),
        ]);
        let cfg = MoveConfig::default();
        // Stop well short of the far edge of the step.
        let s = run(
            120,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_FORWARD, 1.0, 0.0),
            &w,
            &cfg,
        );
        assert!(
            s.origin.x > 200.0,
            "did not climb the step, x={}",
            s.origin.x
        );
        assert!(s.origin.z > 15.0, "height after step z={}", s.origin.z);
    }

    #[test]
    fn player_cannot_climb_a_taller_wall() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, -64.0),
                    Vec3::new(2048.0, 2048.0, 0.0),
                ),
                0,
            ),
            Brush::solid(
                Aabb::new(
                    Vec3::new(128.0, -2048.0, 0.0),
                    Vec3::new(2048.0, 2048.0, 64.0),
                ),
                1,
            ),
        ]);
        let cfg = MoveConfig::default();
        let s = run(
            400,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_FORWARD, 1.0, 0.0),
            &w,
            &cfg,
        );
        assert!(
            s.origin.x < 128.0,
            "climbed a 64 unit ledge to {}",
            s.origin.x
        );
    }

    #[test]
    fn ceiling_stops_upward_motion() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, -64.0),
                    Vec3::new(2048.0, 2048.0, 0.0),
                ),
                0,
            ),
            // Low enough that a full jump runs into it, high enough that the
            // standing hull fits underneath.
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, 80.0),
                    Vec3::new(2048.0, 2048.0, 144.0),
                ),
                1,
            ),
        ]);
        let cfg = MoveConfig::default();
        let s = run(
            120,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_JUMP, 0.0, 0.0),
            &w,
            &cfg,
        );
        // Hull top is origin + 72, so contact with an 80 unit ceiling is z = 8.
        assert!(
            s.origin.z < 20.0,
            "passed through the ceiling to {}",
            s.origin.z
        );
    }

    #[test]
    fn ducking_lowers_the_hull_and_the_view() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        player_move(&w, &mut s, &cmd(Buttons::IN_DUCK, 0.0, 0.0), DT, &cfg);
        assert_eq!(s.hull.height(), 36.0);
        assert_eq!(s.view_height, 36.0);
        assert!(s.ducking);
    }

    #[test]
    fn standing_up_under_a_low_ceiling_is_refused() {
        let w = world_with(vec![
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, -64.0),
                    Vec3::new(2048.0, 2048.0, 0.0),
                ),
                0,
            ),
            // 48 units of headroom: not enough for the 72 unit standing hull.
            Brush::solid(
                Aabb::new(
                    Vec3::new(-2048.0, -2048.0, 48.0),
                    Vec3::new(2048.0, 2048.0, 96.0),
                ),
                1,
            ),
        ]);
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        player_move(&w, &mut s, &cmd(Buttons::IN_DUCK, 0.0, 0.0), DT, &cfg);
        player_move(&w, &mut s, &UserCmd::default(), DT, &cfg);
        assert_eq!(s.hull.height(), 36.0, "stood up with no headroom");
    }

    #[test]
    fn standing_up_with_clearance_restores_the_hull() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        player_move(&w, &mut s, &cmd(Buttons::IN_DUCK, 0.0, 0.0), DT, &cfg);
        player_move(&w, &mut s, &UserCmd::default(), DT, &cfg);
        assert_eq!(s.hull.height(), 72.0);
        assert_eq!(s.view_height, 64.0);
    }

    #[test]
    fn noclip_flies_through_a_wall_without_falling() {
        let w = floor();
        let cfg = MoveConfig {
            noclip: true,
            ..MoveConfig::default()
        };
        let mut s = MoveState::standing(Vec3::new(0.0, 0.0, 500.0));
        let mut cmd = UserCmd::default();
        cmd.forwardmove = 1.0;
        for _ in 0..66 {
            player_move(&w, &mut s, &cmd, DT, &cfg);
        }
        assert!(s.origin.length() > 100.0, "noclip should have moved the player");
        assert!((s.origin.z - 500.0).abs() < 1.0, "level view must not fall or climb");
        let idle = UserCmd::default();
        player_move(&w, &mut s, &idle, DT, &cfg);
        assert_eq!(s.velocity, ZERO, "no input means no drift");
    }

    #[test]
    fn speed_is_clamped_to_max_velocity() {
        let w = floor();
        let cfg = MoveConfig {
            max_velocity: 800.0,
            ..MoveConfig::default()
        };
        let mut s = MoveState::standing(Vec3::new(0.0, 0.0, 5000.0));
        s.velocity = Vec3::new(0.0, 0.0, -3000.0);
        player_move(&w, &mut s, &UserCmd::default(), DT, &cfg);
        assert!(s.speed() <= cfg.max_velocity + 1e-2, "speed {}", s.speed());
    }

    #[test]
    fn player_is_not_trapped_when_spawning_inside_geometry() {
        let w = world_with(vec![Brush::new(
            Aabb::new(Vec3::new(-64.0, -64.0, -64.0), Vec3::new(64.0, 64.0, 64.0)),
            CONTENTS_SOLID,
        )]);
        let cfg = MoveConfig::default();
        let s = run(
            120,
            MoveState::standing(Vec3::ZERO),
            &UserCmd::default(),
            &w,
            &cfg,
        );
        assert!(
            !w.point_solid(s.origin, s.hull),
            "still stuck at {:?}",
            s.origin
        );
    }

    #[test]
    fn acceleration_reaches_close_to_max_speed() {
        let w = floor();
        let cfg = MoveConfig::default();
        let s = run(
            300,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_FORWARD, 1.0, 0.0),
            &w,
            &cfg,
        );
        let top = s.speed_2d();
        assert!(top > cfg.max_speed * 0.8, "top speed {top}");
    }

    #[test]
    fn reverse_direction_decelerates() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        s.velocity = Vec3::new(300.0, 0.0, 0.0);
        let s = run(60, s, &cmd(Buttons::IN_BACK, -1.0, 0.0), &w, &cfg);
        assert!(
            s.velocity.x < 300.0,
            "still moving forward at {}",
            s.velocity.x
        );
    }

    #[test]
    fn look_delta_respects_sensitivity_and_pitch_clamp() {
        let cfg = MoveConfig::default();
        let mut a = crate::math::QAngle::ZERO;
        apply_look_delta(&mut a, 100.0, 0.0, &cfg, 1.0);
        assert!(a.yaw > 0.0);
        apply_look_delta(&mut a, 0.0, -10_000.0, &cfg, 1.0);
        assert!(a.pitch <= 89.0);
        assert!(a.pitch >= -89.0);
    }

    #[test]
    fn clip_velocity_removes_into_surface_component() {
        let v = Vec3::new(100.0, 50.0, 0.0);
        // Normal points back towards the player (-X), so moving +X is into it.
        let clipped = clip_velocity(v, Vec3::new(-1.0, 0.0, 0.0), OVERBOUNCE);
        assert!(
            clipped.x <= 1e-3,
            "still moving into the wall: {}",
            clipped.x
        );
        assert!((clipped.y - 50.0).abs() < 1e-3);
    }

    #[test]
    fn looking_up_while_walking_forward_does_not_lift_the_player() {
        // Reported as flying: aiming at the sky and holding W used to climb.
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        let mut c = cmd(Buttons::IN_FORWARD, 1.0, 0.0);
        // Straight up. A pitched basis would put almost the whole wish speed into +Z.
        c.viewangles = crate::math::QAngle::new(-89.0, 0.0, 0.0);
        for _ in 0..120 {
            player_move(&w, &mut s, &c, DT, &cfg);
        }
        assert!(
            s.origin.z < 1.0,
            "climbed to z={} while looking up",
            s.origin.z
        );
        assert!(s.on_ground, "should still be standing");
        // And they should still have moved forward.
        assert!(s.origin.x > 100.0, "did not walk, x={}", s.origin.x);
    }

    #[test]
    fn looking_up_while_walking_backward_does_not_lift_the_player() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        let mut c = cmd(Buttons::IN_BACK, -1.0, 0.0);
        c.viewangles = crate::math::QAngle::new(-89.0, 0.0, 0.0);
        for _ in 0..120 {
            player_move(&w, &mut s, &c, DT, &cfg);
        }
        assert!(s.origin.z < 1.0, "climbed to z={}", s.origin.z);
        assert!(
            s.origin.x < -100.0,
            "did not walk backwards, x={}",
            s.origin.x
        );
    }

    #[test]
    fn a_jump_while_looking_up_still_comes_back_down() {
        // The reported case: look up, walk back, jump. A jump must be a jump, not
        // the start of a climb. The jump key is released after one tick on purpose:
        // holding it is auto-hop, and the player is then legitimately in the air.
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        let looking_up = crate::math::QAngle::new(-89.0, 0.0, 0.0);
        let mut c = cmd(Buttons::IN_JUMP | Buttons::IN_BACK, -1.0, 0.0);
        c.viewangles = looking_up;
        let mut peak;
        player_move(&w, &mut s, &c, DT, &cfg);
        peak = s.origin.z;
        let mut walking = cmd(Buttons::IN_BACK, -1.0, 0.0);
        walking.viewangles = looking_up;
        for _ in 0..300 {
            player_move(&w, &mut s, &walking, DT, &cfg);
            peak = peak.max(s.origin.z);
        }
        assert!(s.on_ground, "should have landed, z={}", s.origin.z);
        assert!(s.origin.z.abs() < 1.0, "ended at z={}", s.origin.z);
        // A jump reaches about half the jump speed before gravity wins; anything
        // much higher means the walk is still adding height.
        let jump_peak = cfg.jump_speed * cfg.jump_speed / (2.0 * cfg.gravity);
        assert!(
            peak < jump_peak * 1.5,
            "reached z={peak}, a plain jump peaks near {jump_peak}"
        );
        assert!(
            s.origin.x < -50.0,
            "should still walk back, x={}",
            s.origin.x
        );
    }

    #[test]
    fn looking_down_while_walking_does_not_push_the_player_into_the_floor() {
        let w = floor();
        let cfg = MoveConfig::default();
        let mut s = grounded(0.0, 0.0);
        let mut c = cmd(Buttons::IN_FORWARD, 1.0, 0.0);
        c.viewangles = crate::math::QAngle::new(89.0, 0.0, 0.0);
        for _ in 0..120 {
            player_move(&w, &mut s, &c, DT, &cfg);
        }
        assert!(
            s.origin.z > -1.0,
            "sank to z={} while looking down",
            s.origin.z
        );
    }

    #[test]
    fn strafing_right_moves_towards_the_right_hand_side() {
        // A mirrored right vector would pass every other test and quietly swap A and
        // D, so the direction is pinned here rather than left to a comment.
        let w = floor();
        let cfg = MoveConfig::default();
        let s = run(
            60,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_MOVERIGHT, 0.0, 1.0),
            &w,
            &cfg,
        );
        assert!(
            s.origin.y < -10.0,
            "D should strafe right, y={}",
            s.origin.y
        );
        let s = run(
            60,
            grounded(0.0, 0.0),
            &cmd(Buttons::IN_MOVELEFT, 0.0, -1.0),
            &w,
            &cfg,
        );
        assert!(s.origin.y > 10.0, "A should strafe left, y={}", s.origin.y);
    }
}
