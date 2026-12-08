//! People in the world, and what happens to them.
//!
//! An NPC is a box that walks. That sounds like a cheap thing to build, and it is - but
//! the three things that make it feel like a person rather than a crate are all here
//! rather than in the renderer: it stands on the floor instead of hovering, it notices
//! being hurt, and it stops moving when it is dead.
//!
//! Deliberately no pathfinding. A wander that avoids walls by trying directions and
//! keeping the one that moved furthest gets a person across a room without a node graph,
//! and a node graph is a large amount of code that a room with two doors does not need.
//!
//! [`Npcs`] is the collection the game keeps: it ticks them, answers "what did that shot
//! hit", and draws them.

use crate::core::types::EntityId;
use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::collision::CollisionWorld;
use crate::physics::trace::{Hull, CONTENTS_MONSTER, CONTENTS_SOLID};
use crate::physics::vmf::Entity;
use crate::render::geometry::{build_brush_mesh, Mesh};

/// How fast somebody walks, in units a second.
pub const WALK_SPEED: f32 = 90.0;

/// How fast somebody runs, when there is a reason to.
pub const RUN_SPEED: f32 = 190.0;

/// How close a wanderer tries to get to the point it picked.
pub const WANDER_RADIUS: f32 = 320.0;

/// How long a dead body is drawn before it is dropped.
pub const CORPSE_SECONDS: f32 = 30.0;

/// How much health somebody has.
pub const HEALTH: f32 = 100.0;

/// How far away a hostile person notices the player, in units.
pub const SIGHT_RANGE: f32 = 700.0;
/// How close a hostile person has to be to hit, in units along the floor.
pub const MELEE_RANGE: f32 = 52.0;
/// Damage a hostile person deals per second while in reach.
pub const MELEE_DPS: f32 = 15.0;

/// What somebody is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Standing about, looking for something to do.
    Idle,
    /// Walking towards a point they picked.
    Walking,
    /// Standing still because they have just been hurt.
    Alert,
    /// On the ground, and staying there.
    Dead,
}

/// A person.
#[derive(Clone, Debug)]
pub struct Npc {
    pub id: EntityId,
    /// Where their feet are.
    pub origin: Vec3,
    /// Which way they are facing, as a yaw in degrees.
    pub yaw: f32,
    pub health: f32,
    pub state: State,
    /// The point they are walking towards, while [`State::Walking`].
    pub goal: Option<Vec3>,
    /// How long they have been dead, for [`CORPSE_SECONDS`].
    pub dead_for: f32,
    /// Which side of an obstacle they committed to walking round.
    ///
    /// `0` means nothing chosen yet. Otherwise it is `-1` or `1`, and the walk steers to
    /// that side first. Without it somebody who meets a wall tries the near side, gets
    /// turned back by the geometry further along, and ends up oscillating in front of the
    /// obstacle for ever: the angles are re-chosen from scratch every tick, so the same
    /// losing side is picked again immediately. Remembering is what turns a local probe
    /// into an actual route round.
    detour: f32,
    /// How far through a stride they are, in `-1..1`.
    ///
    /// Driven by distance walked rather than by time, so a slow walk is a slow walk and
    /// not a fast walk at small scale.
    gait: f32,
    /// The classname they were placed as, kept for the console.
    pub kind: String,
    /// Whether they chase the player and hit them when close. Map-placed people
    /// stay peaceful; the `spawn` command makes hostile ones.
    pub hostile: bool,
}

impl Npc {
    /// A person standing at `origin`, facing `yaw`.
    pub fn new(id: EntityId, origin: Vec3, yaw: f32) -> Npc {
        Npc {
            id,
            origin,
            yaw,
            health: HEALTH,
            state: State::Idle,
            goal: None,
            dead_for: 0.0,
            detour: 0.0,
            gait: 0.0,
            kind: "npc_citizen".to_string(),
            hostile: false,
        }
    }

    /// The hull they occupy: a person is about 72 units tall and 32 wide.
    ///
    /// Axis aligned, like everything else in the physics here. A walking person is not a
    /// box, but a box that stops when it meets a wall is enough to stop them walking
    /// through one, which is the only thing the hull is really for.
    pub fn bounds(&self) -> Aabb {
        let (width, height) = (16.0f32, 72.0f32);
        Aabb::new(
            Vec3::new(self.origin.x - width, self.origin.y - width, self.origin.z),
            Vec3::new(
                self.origin.x + width,
                self.origin.y + width,
                self.origin.z + height,
            ),
        )
    }

    /// The hull as the physics uses it.
    pub fn hull(&self) -> Hull {
        Hull {
            mins: Vec3::new(-16.0, -16.0, 0.0),
            maxs: Vec3::new(16.0, 16.0, 72.0),
        }
    }

    /// Whether they are still going.
    pub fn alive(&self) -> bool {
        self.state != State::Dead
    }

    /// The brush that stands in for them, for collision and for drawing.
    pub fn brush(&self) -> Brush {
        let mut brush = Brush::new(
            self.bounds(),
            if self.alive() {
                CONTENTS_MONSTER
            } else {
                CONTENTS_SOLID
            },
        );
        // Stamped with their own id so a trace can say *which* person it hit. Without it a
        // shot reports a brush index and the caller has to guess who that was.
        brush.entity = Some(id16(self.id));
        brush
    }

    /// How a person is drawn, as a figure built out of boxes.
    ///
    /// Built from brushes so the whole thing goes through the same path as the world, and
    /// so it is lit by exactly the same code - a person who is brighter than the room
    /// they are standing in looks pasted on.
    ///
    /// The model is laid out facing `+X`, which is what [`Self::yaw`] means, with the
    /// shoulders across `Y`; the whole thing is then turned to the facing it was built
    /// for. Building it the other way round is the kind of mistake that survives a long
    /// time, because a symmetric box figure turns to face any direction equally wrong.
    pub fn mesh(&self) -> Mesh {
        let paint = |min: Vec3, max: Vec3, material: u16| {
            let mut brush = Brush::new(Aabb::new(min, max), CONTENTS_MONSTER);
            brush.material = material;
            brush.light = 1.0;
            brush.entity = Some(id16(self.id));
            brush
        };
        let mut mesh = Mesh::default();
        let base = self.origin;

        if self.state == State::Dead {
            self.dead_mesh(&paint, base, &mut mesh);
        } else {
            self.living_mesh(&paint, base, &mut mesh);
        }

        // Turned about the feet, so a person pivots where they stand instead of swinging
        // sideways as they turn.
        mesh.rotate_z_about(self.yaw.to_radians(), base);
        mesh
    }

    /// Standing or walking: the upright figure.
    ///
    /// Limbs are separate boxes on purpose. Merging them into one trunk would give a
    /// cheaper mesh and a blob, and the seam between a limb and the body is what makes a
    /// figure read as a person at all.
    fn living_mesh(&self, paint: &dyn Fn(Vec3, Vec3, u16) -> Brush, base: Vec3, mesh: &mut Mesh) {
        // How far the legs are swinging. Idle gets none, which is what stops somebody
        // shuffling on the spot while they wait for something to do. A sine rather than a
        // ramp, because a stride is a swing forwards and back, not a sawtooth that snaps
        // from fully back to fully forward in a single tick.
        let stride = match self.state {
            State::Walking => (self.gait * std::f32::consts::TAU).sin(),
            _ => 0.0,
        };
        for side in [-1.0f32, 1.0] {
            let swing = stride * side;
            let hip = 40.0;
            // Thigh and shin, hinged at the knee: the shin trails the thigh by half as
            // much, so a stride bends the leg rather than sliding the whole limb.
            let knee = hip - 8.0 + swing * 4.0;
            let ankle = knee - 8.0 + swing * 2.0;
            let out = |x: f32, z: f32| base + Vec3::new(x, side * 5.0, z);
            mesh.append(&build_brush_mesh(&paint(
                out(-3.0, hip),
                out(3.0, knee),
                PANTS,
            )));
            mesh.append(&build_brush_mesh(&paint(
                out(-2.5, ankle),
                out(2.5, 2.0),
                PANTS,
            )));
            mesh.append(&build_brush_mesh(&paint(
                out(-4.0, 0.0),
                out(6.0, 3.0),
                SHOE,
            )));

            // Arms swing opposite the leg on the same side, which is what makes a walk
            // look like a walk rather than a puppet.
            let arm = -swing;
            let shoulder = 58.0;
            let elbow = shoulder - 9.0 + arm * 4.0;
            let hand = elbow - 8.0 + arm * 2.0;
            let arm_at = |x: f32, z: f32| base + Vec3::new(x, side * 11.0, z);
            mesh.append(&build_brush_mesh(&paint(
                arm_at(-3.0, shoulder),
                arm_at(3.0, elbow),
                SHIRT,
            )));
            mesh.append(&build_brush_mesh(&paint(
                arm_at(-2.5, hand),
                arm_at(2.5, elbow - 1.0),
                SHIRT,
            )));
            mesh.append(&build_brush_mesh(&paint(
                arm_at(-2.5, hand - 3.0),
                arm_at(2.5, hand - 1.0),
                SKIN,
            )));
        }

        // Hips, trunk, shoulders, neck, head, hair.
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-5.0, -9.0, 40.0),
            base + Vec3::new(5.0, 9.0, 48.0),
            PANTS,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-6.0, -10.0, 46.0),
            base + Vec3::new(4.0, 10.0, 60.0),
            SHIRT,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-2.0, -12.0, 57.0),
            base + Vec3::new(2.0, 12.0, 62.0),
            SHIRT,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-2.0, -3.0, 62.0),
            base + Vec3::new(2.0, 3.0, 66.0),
            SKIN,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-4.0, -6.0, 66.0),
            base + Vec3::new(4.0, 6.0, 78.0),
            SKIN,
        )));
        // The back and sides of the head only: hair that wraps round the whole box would
        // hide the face, which is the one thing that makes a figure somebody rather than
        // a post.
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-4.5, -6.5, 69.0),
            base + Vec3::new(4.5, 6.5, 79.0),
            HAIR,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-4.5, -6.5, 74.0),
            base + Vec3::new(2.5, 6.5, 79.0),
            HAIR,
        )));
    }

    /// Lying down.
    ///
    /// A body is not a standing figure tipped over: the shape has to change, because a
    /// tipped-over figure still has a head at seventy-eight units and reads as somebody
    /// who fell over rather than somebody who died.
    fn dead_mesh(&self, paint: &dyn Fn(Vec3, Vec3, u16) -> Brush, base: Vec3, mesh: &mut Mesh) {
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-52.0, -10.0, 0.0),
            base + Vec3::new(20.0, 10.0, 18.0),
            PANTS,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(-56.0, -8.0, 0.0),
            base + Vec3::new(-46.0, 8.0, 8.0),
            SHOE,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(14.0, -11.0, 0.0),
            base + Vec3::new(36.0, 11.0, 20.0),
            SHIRT,
        )));
        // One arm out from the body and one along it, because arms at the same angle as
        // the torso are what makes a corpse look like a dropped box.
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(22.0, 11.0, 2.0),
            base + Vec3::new(38.0, 24.0, 8.0),
            SHIRT,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(24.0, 20.0, 2.0),
            base + Vec3::new(32.0, 26.0, 8.0),
            SKIN,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(20.0, -14.0, 2.0),
            base + Vec3::new(36.0, -11.0, 8.0),
            SHIRT,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(36.0, 6.0, 6.0),
            base + Vec3::new(50.0, 18.0, 18.0),
            SKIN,
        )));
        mesh.append(&build_brush_mesh(&paint(
            base + Vec3::new(44.0, 7.0, 7.0),
            base + Vec3::new(56.0, 17.0, 19.0),
            HAIR,
        )));
    }

    /// Take `damage`, and say whether it was the shot that finished them.
    ///
    /// Damage never goes below zero and death is not repeatable: a body shot twice does
    /// not sink further.
    pub fn take_damage(&mut self, damage: f32) -> bool {
        if !self.alive() {
            return false;
        }
        self.health = (self.health - damage.max(0.0)).max(0.0);
        if self.health <= 0.0 {
            self.health = 0.0;
            self.state = State::Dead;
            self.goal = None;
            return true;
        }
        // Hurt but standing: stop wandering and look at whoever did it. The game sets the
        // facing from the shooter, because a person cannot see behind themselves. The
        // detour side goes with the goal: the walk is over, so the commitment is too.
        self.state = State::Alert;
        self.goal = None;
        self.detour = 0.0;
        false
    }

    /// Face `towards` from where they are standing.
    pub fn look_at(&mut self, towards: Vec3) {
        let delta = towards - self.origin;
        if delta.x.abs() < 1.0e-3 && delta.y.abs() < 1.0e-3 {
            return;
        }
        // Yaw 0 looks along +X, and it grows anticlockwise towards +Y.
        self.yaw = delta.y.atan2(delta.x).to_degrees();
    }

    /// One tick of being alive: walk towards the goal, or stand still.
    ///
    /// `out` collects the movements so the caller can publish the new positions and a test
    /// can see that somebody actually went somewhere.
    ///
    /// Walking is a probe rather than a sweep: try the place they would be in a moment's
    /// time, and if it is inside something, try the same step at wider angles until one of
    /// them is clear. A person walking into a wall then goes round it, and a person in a
    /// doorway does not oscillate, because each attempt is a position check rather than a
    /// fraction of a collision response.
    fn step(
        &mut self,
        world: &CollisionWorld,
        dt: f32,
        speed: f32,
        out: &mut Vec<(EntityId, Vec3)>,
    ) {
        if self.state == State::Dead {
            self.dead_for += dt;
            return;
        }
        if self.state == State::Alert {
            return;
        }

        let Some(goal) = self.goal else {
            return;
        };

        let to_goal = goal - self.origin;
        let distance = to_goal.length();
        if distance < 24.0 {
            self.goal = None;
            self.detour = 0.0;
            self.state = State::Idle;
            return;
        }
        let direction = to_goal / distance;
        let step = speed * dt;
        let hull = self.hull();
        let fits = |at: Vec3| {
            // Foot level is checked on its own: somebody standing on a ledge has space
            // above their feet and nothing below them, and testing the middle of the body
            // would call that a wall.
            //
            // Their own published body is ignored. It is in the world so the player
            // cannot walk through them, and without this the candidate position overlaps
            // where they are already standing, every direction reads as blocked, and
            // they take one step and then give up for good.
            !world.point_solid_ignoring(at + Vec3::new(0.0, 0.0, 36.0), hull, self.id)
                && !world.point_solid_ignoring(at, hull, self.id)
        };

        // Straight at the goal first. The detour side is deliberately *not* cleared here:
        // a clear single step along a wall does not mean they have got round it, and
        // forgetting the commitment on the first clear moment is what makes somebody turn
        // about half way along and pace. It is dropped when the walk ends instead.
        if fits(self.origin + direction * step) {
            self.advance_gait(step);
            self.origin += direction * step;
            self.look_at(self.origin + direction);
            out.push((self.id, direction * step));
            return;
        }

        // Blocked, so go round. The side they already committed to is tried first, and
        // only then the other one: re-deciding every tick is what makes somebody shuffle
        // in front of a wall instead of walking round it. A side is picked by whichever
        // one keeps them clear of the goal the longest, so the choice looks ahead rather
        // than guessing from the first step.
        const ANGLES: [f32; 10] = [
            -20.0, 20.0, -45.0, 45.0, -80.0, 80.0, -120.0, 120.0, -160.0, 160.0,
        ];
        let preferred = if self.detour == 0.0 { 0.0 } else { self.detour };
        // Reordered into a fixed array rather than a `Vec`: this runs for every person
        // blocked on every tick, and a heap allocation to sort ten floats is the kind of
        // cost that shows up as a frame-time spike in a crowded room.
        let mut ordered = [0.0f32; ANGLES.len()];
        let mut len = 0usize;
        if preferred == 0.0 {
            ordered[..ANGLES.len()].copy_from_slice(&ANGLES);
            len = ANGLES.len();
        } else {
            // Same side first, then the other, keeping each side's angles in order.
            for want in [preferred, -preferred] {
                for angle in ANGLES {
                    if angle.signum() == want {
                        ordered[len] = angle;
                        len += 1;
                    }
                }
            }
        }

        let mut chosen = None;
        for &turn in &ordered[..len] {
            let heading = rotate(direction, turn.to_radians());
            let target = self.origin + heading * step;
            if !fits(target) {
                continue;
            }
            chosen = Some((turn, heading, target));
            break;
        }
        let Some((turn, heading, target)) = chosen else {
            // Boxed in on every side: give up rather than push into a wall for ever.
            self.detour = 0.0;
            self.goal = None;
            self.state = State::Idle;
            return;
        };
        self.detour = turn.signum();
        self.advance_gait(step);
        self.origin = target;
        // Facing the way they actually went, not the way they meant to. Steering round a
        // corner and still looking at the wall is what a person never does, and it is
        // invisible in a test that only checks that they arrived.
        self.look_at(target + heading);
        out.push((self.id, heading * step));
    }

    /// Move the stride on by one step's worth of walking.
    ///
    /// A whole stride is every leg forward and back once, which is about forty units, so
    /// that a person covers ground at a believable rate for their height instead of
    /// moonwalking.
    fn advance_gait(&mut self, step: f32) {
        const STRIDE_UNITS: f32 = 40.0;
        // Wrapping rather than clamping: the gait is a phase, and clamping would stop the
        // legs swinging once somebody had walked far enough to fill it.
        self.gait = (self.gait + step / STRIDE_UNITS).rem_euclid(1.0);
    }

    /// Their collider, for publishing into the world.
    pub fn collider(&self) -> Brush {
        let mut brush = self.brush();
        brush.contents = CONTENTS_SOLID;
        brush
    }
}

/// Rotate a direction anticlockwise about Z, in radians.
fn rotate(direction: Vec3, radians: f32) -> Vec3 {
    let (sin, cos) = radians.sin_cos();
    Vec3::new(
        direction.x * cos - direction.y * sin,
        direction.x * sin + direction.y * cos,
        direction.z,
    )
}

/// The low 16 bits of an entity id, which is what a brush carries.
fn id16(id: EntityId) -> u16 {
    id.0
}

/// Materials a person is made of, by name rather than by index.
///
/// A figure built from whatever indices happened to be free reads as a pile of grey boxes
/// and loses the one thing that makes it somebody: skin against clothes against hair.
const SKIN: u16 = 2; // plaster
const SHIRT: u16 = 10; // denim
const PANTS: u16 = 16; // wood_dark
const SHOE: u16 = 7; // black
const HAIR: u16 = 13; // rust

/// Everybody in the level.
#[derive(Clone, Debug, Default)]
pub struct Npcs {
    pub people: Vec<Npc>,
    next_id: u16,
}

impl Npcs {
    /// Read the people out of a parsed map.
    ///
    /// `info_npc`-class entities are the ones this engine has behaviour for. Anything
    /// else in the file is left to [`crate::entity::Entities`], so a map that has never
    /// heard of NPCs still loads.
    pub fn from_file(entities: &[Entity]) -> Npcs {
        let mut npcs = Npcs::default();
        for entity in entities {
            if !is_npc(&entity.classname) {
                continue;
            }
            let mut npc = Npc::new(EntityId(npcs.next_id), entity.origin, 0.0);
            npc.kind = entity.classname.clone();
            npcs.next_id += 1;
            npcs.people.push(npc);
        }
        npcs
    }

    /// Put a hostile person at `origin`, facing `yaw`, and return their id.
    pub fn spawn_hostile(&mut self, origin: Vec3, yaw: f32) -> EntityId {
        let id = EntityId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        let mut npc = Npc::new(id, origin, yaw);
        npc.hostile = true;
        self.people.push(npc);
        id
    }

    /// Send every living hostile person within [`SIGHT_RANGE`] after `target`, and
    /// return the damage they deal to it over `dt` seconds.
    ///
    /// Only the horizontal distance counts for sight, so somebody on a ledge is still
    /// noticed. A hit needs both [`MELEE_RANGE`] along the floor and to be within 64
    /// units in height, so nobody punches through a ceiling.
    pub fn hunt(&mut self, target: Vec3, dt: f32) -> f32 {
        let mut damage = 0.0;
        for npc in self.people.iter_mut() {
            if !npc.hostile || !npc.alive() {
                continue;
            }
            let flat = Vec3::new(target.x - npc.origin.x, target.y - npc.origin.y, 0.0);
            let distance = flat.length();
            if distance < SIGHT_RANGE && npc.state != State::Alert {
                npc.goal = Some(Vec3::new(target.x, target.y, npc.origin.z));
                npc.state = State::Walking;
            }
            if distance <= MELEE_RANGE && (target.z - npc.origin.z).abs() <= 64.0 {
                damage += MELEE_DPS * dt;
            }
        }
        damage
    }

    /// How many of them are still standing.
    pub fn alive(&self) -> usize {
        self.people.iter().filter(|npc| npc.alive()).count()
    }

    /// Give each idle person something to do.
    ///
    /// Separate from [`Self::tick`] so a test can place them without also moving them.
    pub fn wander(&mut self, world: &CollisionWorld) {
        for npc in self
            .people
            .iter_mut()
            .filter(|npc| npc.state == State::Idle)
        {
            let Some(goal) = pick_goal(world, npc.origin) else {
                continue;
            };
            npc.goal = Some(goal);
            // A new errand is a new walk: the side committed to while getting to the last
            // goal says nothing about this one.
            npc.detour = 0.0;
            npc.state = State::Walking;
        }
    }

    /// One tick of everybody.
    ///
    /// The movements are appended to `moved`, which the caller reuses: this runs once
    /// a tick, and handing back a fresh `Vec` each time made a room full of people pay
    /// an allocation per frame for a list that is almost always a handful of entries.
    /// The buffer is cleared here rather than by the caller so a forgotten clear
    /// cannot make a later tick report a movement twice.
    pub fn tick(
        &mut self,
        world: &CollisionWorld,
        dt: f32,
        speed: f32,
        moved: &mut Vec<(EntityId, Vec3)>,
    ) {
        moved.clear();
        for npc in self.people.iter_mut() {
            npc.step(world, dt, speed, moved);
        }
        // Bodies are cleaned up here rather than by the caller: a corpse is something the
        // world has to forget, and leaving it to whoever ticked last is how a long session
        // ends up with a room full of corpses it never drops.
        self.forget_old_bodies();
    }

    /// [`Self::tick`] into a fresh vector, for a caller that wants the movements back
    /// rather than supplying somewhere to put them.
    pub fn tick_collecting(
        &mut self,
        world: &CollisionWorld,
        dt: f32,
        speed: f32,
    ) -> Vec<(EntityId, Vec3)> {
        let mut moved = Vec::new();
        self.tick(world, dt, speed, &mut moved);
        moved
    }

    /// The first living person a shot from `origin` along `direction` reaches, within
    /// `range`.
    ///
    /// Chosen over tracing the collision world because a person is a mover, not part of
    /// the static tree, and the trace would report a brush with no way to say whose it was.
    /// The returned distance is along the ray.
    pub fn trace(
        &self,
        origin: Vec3,
        direction: Vec3,
        range: f32,
        wall: Option<f32>,
    ) -> Option<(EntityId, f32)> {
        let direction = direction.normalize_or(Vec3::new(1.0, 0.0, 0.0));
        let limit = match wall {
            // The wall was hit first, so whatever is behind it is not what the shot hit.
            Some(distance) => range.min(distance),
            None => range,
        };
        let mut best: Option<(EntityId, f32)> = None;
        for npc in self.people.iter().filter(|npc| npc.alive()) {
            let Some(distance) = ray_hits_bounds(origin, direction, &npc.bounds(), limit) else {
                continue;
            };
            if best.is_none_or(|(_, nearest)| distance < nearest) {
                best = Some((npc.id, distance));
            }
        }
        best
    }

    /// Hurt whoever a shot reached, and whether that killed them.
    pub fn damage(&mut self, id: EntityId, amount: f32) -> bool {
        match self.people.iter_mut().find(|npc| npc.id == id) {
            Some(npc) => npc.take_damage(amount),
            None => false,
        }
    }

    /// Drop the bodies that have been lying there long enough.
    pub fn forget_old_bodies(&mut self) {
        self.people
            .retain(|npc| npc.alive() || npc.dead_for < CORPSE_SECONDS);
    }

    /// Every living person, as brushes, for publishing into the collision world.
    pub fn colliders(&self) -> Vec<Brush> {
        let mut out = Vec::new();
        self.colliders_into(&mut out);
        out
    }

    /// [`Self::colliders`] into a buffer the caller owns.
    ///
    /// This is the per-tick path: the caller republishes the dynamic colliders every
    /// time anybody moves, so building a fresh vector here allocated once per person
    /// per tick in exchange for a list that is the same length as last tick.
    pub fn colliders_into(&self, out: &mut Vec<Brush>) {
        out.clear();
        out.extend(
            self.people
                .iter()
                .filter(|npc| npc.alive())
                .map(|npc| npc.collider()),
        );
    }

    /// Everybody, for drawing: the living and the bodies.
    pub fn meshes(&self) -> Vec<Mesh> {
        self.people.iter().map(|npc| npc.mesh()).collect()
    }

    /// One line per person, for `npc_list`.
    pub fn describe(&self) -> Vec<String> {
        self.people
            .iter()
            .map(|npc| {
                format!(
                    "{} {} at {:?} facing {:.0}, health {:.0}",
                    npc.id.0, npc.kind, npc.origin, npc.yaw, npc.health
                )
            })
            .collect()
    }
}

/// Whether a classname is somebody this engine can walk.
pub fn is_npc(classname: &str) -> bool {
    matches!(
        classname,
        "npc_citizen" | "npc_man" | "npc_woman" | "info_npc"
    ) || classname.starts_with("npc_")
}

/// Pick somewhere to walk to: a reachable spot on the floor nearby.
fn pick_goal(world: &CollisionWorld, from: Vec3) -> Option<Vec3> {
    // Walk outwards in rings rather than picking uniformly in a disc, so the steps are
    // short enough that nobody tries to cross a room in one stride.
    for (ring, count) in [(0.5f32, 4usize), (1.0, 6)] {
        let distance = WANDER_RADIUS * ring;
        for step in 0..count {
            // A fixed pattern rather than a random one: a random goal in a test makes the
            // test depend on a seed, and a person who walks the same way twice looks
            // deliberate, which for a person standing in a room is fine.
            let angle = (step as f32 / count as f32) * std::f32::consts::TAU + ring;
            // The goal is at the person's own height: their feet are where they stand, and
            // a point below that is inside the floor they are standing on.
            let target = from + Vec3::new(angle.cos() * distance, angle.sin() * distance, 0.0);
            if !world.point_solid(target, Hull::player_stand())
                && world.spawn_has_ground(target, Hull::player_stand())
            {
                return Some(target);
            }
        }
    }
    None
}

/// Where a ray first enters a box, if it does within `limit`.
///
/// Slab test, with the near plane of each axis kept separately: the usual formulation
/// swaps the near and far values as it goes, and a ray starting inside the box comes out
/// with a negative distance unless that is handled.
fn ray_hits_bounds(origin: Vec3, direction: Vec3, bounds: &Aabb, limit: f32) -> Option<f32> {
    let mut near = 0.0f32;
    let mut far = limit;
    for axis in 0..3 {
        let start = match axis {
            0 => origin.x,
            1 => origin.y,
            _ => origin.z,
        };
        let step = match axis {
            0 => direction.x,
            1 => direction.y,
            _ => direction.z,
        };
        let (min, max) = match axis {
            0 => (bounds.mins.x, bounds.maxs.x),
            1 => (bounds.mins.y, bounds.maxs.y),
            _ => (bounds.mins.z, bounds.maxs.z),
        };
        if step.abs() < 1.0e-6 {
            // Parallel to this slab: a miss unless it is already between the planes.
            if start < min || start > max {
                return None;
            }
            continue;
        }
        let inverse = 1.0 / step;
        let mut enter = (min - start) * inverse;
        let mut leave = (max - start) * inverse;
        if enter > leave {
            std::mem::swap(&mut enter, &mut leave);
        }
        near = near.max(enter);
        far = far.min(leave);
        if near > far {
            return None;
        }
    }
    Some(near)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::vmf::EntityKind;
    use std::collections::BTreeMap;

    /// An entity with just a classname and an origin, which is all a person needs.
    fn placed(classname: &str, origin: &str) -> Entity {
        let mut keys = BTreeMap::new();
        keys.insert("classname".to_string(), classname.to_string());
        keys.insert("origin".to_string(), origin.to_string());
        // Parsed here rather than through the map parser: the point of the test is the
        // people, and an entity that arrived from a file would already have been through
        // every parser there is.
        let numbers: Vec<f32> = origin
            .split_whitespace()
            .map(|part| part.parse().unwrap_or(0.0))
            .collect();
        Entity {
            classname: classname.to_string(),
            keys,
            brushes: Vec::new(),
            origin: Vec3::new(numbers[0], numbers[1], *numbers.get(2).unwrap_or(&0.0)),
            connections: Vec::new(),
            kind: EntityKind::Other,
        }
    }

    fn standing_people(count: usize) -> Npcs {
        let mut npcs = Npcs::default();
        for index in 0..count {
            let mut npc = Npc::new(
                EntityId(index as u16),
                Vec3::new(index as f32 * 64.0, 0.0, 1.0),
                0.0,
            );
            npc.goal = Some(npc.origin + Vec3::new(200.0, 0.0, 0.0));
            npc.state = State::Walking;
            npcs.people.push(npc);
        }
        npcs.next_id = count as u16;
        npcs
    }

    fn room() -> CollisionWorld {
        let mut world = CollisionWorld::new();
        let mut floor = Brush::new(
            Aabb::new(
                Vec3::new(-1024.0, -1024.0, -64.0),
                Vec3::new(1024.0, 1024.0, 0.0),
            ),
            CONTENTS_SOLID,
        );
        floor.entity = None;
        world.set_brushes(vec![floor]);
        world
    }

    #[test]
    fn hostile_people_chase_and_hurt_but_peaceful_ones_do_not() {
        let mut npcs = Npcs::default();
        let hostile = npcs.spawn_hostile(Vec3::new(0.0, 0.0, 0.0), 0.0);
        npcs.people.push(Npc::new(EntityId(900), Vec3::new(10.0, 0.0, 0.0), 0.0));
        let target = Vec3::new(30.0, 0.0, 0.0);
        let damage = npcs.hunt(target, 1.0);
        assert!((damage - MELEE_DPS).abs() < 1e-3, "only the hostile one hits: {damage}");
        let far = Vec3::new(500.0, 0.0, 0.0);
        assert_eq!(npcs.hunt(far, 1.0), 0.0, "out of reach means no damage");
        let chaser = npcs.people.iter().find(|n| n.id == hostile).unwrap();
        assert_eq!(chaser.state, State::Walking, "but they come for the player");
        assert!(npcs.people.iter().filter(|n| !n.hostile).all(|n| n.goal.is_none()));
    }

    #[test]
    fn a_person_starts_healthy_and_alive() {
        let npc = Npc::new(EntityId(0), Vec3::new(0.0, 0.0, 1.0), 90.0);
        assert!(npc.alive());
        assert_eq!(npc.state, State::Idle);
        assert_eq!(npc.health, HEALTH);
        assert_eq!(npc.kind, "npc_citizen");
    }

    #[test]
    fn a_person_walks_towards_their_goal_and_then_stops() {
        let world = room();
        let mut npcs = standing_people(1);
        let start = npcs.people[0].origin;

        // Run until they arrive rather than for a fixed number of ticks: the distance
        // they have to cover is a constant, and a fixed count would be one edit away from
        // being a test that fails for the right reason and then gets "fixed" wrongly.
        let mut ticks = 0;
        while npcs.people[0].state == State::Walking && ticks < 2000 {
            npcs.tick(&world, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
            ticks += 1;
        }
        let end = npcs.people[0].origin;
        assert!(
            end.x > start.x + 100.0,
            "they walked from {start:?} to {end:?}"
        );
        assert_eq!(npcs.people[0].state, State::Idle, "and then stopped");

        // Standing still afterwards, because a goal that has been reached is not a new one.
        let settled = npcs.people[0].origin;
        for _ in 0..60 {
            npcs.tick(&world, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        }
        assert!(npcs.people[0].origin.distance(settled) < 1.0);
    }

    #[test]
    fn a_person_walks_at_the_speed_they_are_given() {
        let world = room();
        let mut npcs = standing_people(1);
        npcs.tick(&world, 0.5, WALK_SPEED, &mut Vec::new());
        let walked = npcs.people[0].origin.x;
        // One tick of half a second at 90 units a second, give or take the sweep.
        assert!(
            (walked - WALK_SPEED * 0.5).abs() < 1.0,
            "walked {walked} in half a second"
        );
    }

    #[test]
    fn a_person_cannot_walk_through_a_wall() {
        let blocked = wall_across_the_room();
        let mut npcs = standing_people(1);
        npcs.people[0].origin = Vec3::new(0.0, 0.0, 1.0);
        npcs.people[0].goal = Some(Vec3::new(400.0, 0.0, 1.0));
        npcs.people[0].state = State::Walking;

        for _ in 0..600 {
            npcs.tick(&blocked, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        }
        // Blocked at the wall, minus half their width - which is as close as a box
        // can get to a wall without being inside it.
        assert!(
            npcs.people[0].origin.x <= 48.5,
            "they are at {:?}, which is past the wall at x=64",
            npcs.people[0].origin
        );
        assert!(npcs.people[0].alive(), "and they are still alive");
    }

    #[test]
    fn a_person_who_walks_around_a_corner_turns_to_face_the_way_they_went() {
        // Steering round a wall turns the step as well as the position, and the person has
        // to end up facing the way they actually moved. Facing the way they *meant* to go
        // means walking along a wall while staring into it, which reads as a bug even
        // though every position is correct - and a test that only checks positions cannot
        // see it at all.
        //
        // The wall here stops short of -Y so there is a way round. The other fixture's wall
        // spans the whole room, which is right for "cannot walk through" and useless here.
        let mut brushes = Vec::new();
        let mut floor = Brush::new(
            Aabb::new(
                Vec3::new(-1024.0, -1024.0, -64.0),
                Vec3::new(1024.0, 1024.0, 0.0),
            ),
            CONTENTS_SOLID,
        );
        floor.entity = None;
        brushes.push(floor);
        let mut wall = Brush::new(
            Aabb::new(
                Vec3::new(64.0, -256.0, 0.0),
                Vec3::new(128.0, 1024.0, 256.0),
            ),
            CONTENTS_SOLID,
        );
        wall.entity = None;
        brushes.push(wall);
        let mut world = CollisionWorld::new();
        world.set_brushes(brushes);

        let mut npcs = standing_people(1);
        npcs.people[0].origin = Vec3::new(0.0, 0.0, 1.0);
        npcs.people[0].goal = Some(Vec3::new(400.0, 0.0, 1.0));
        npcs.people[0].state = State::Walking;

        // Their facing is checked against the step they actually took, on every tick where
        // they moved. That is the property; the position alone would pass even when they
        // are sidestepping along a wall while staring into it.
        let mut facing_the_wall_while_moving = 0;
        let mut facing_the_way_they_moved = 0;
        let mut detoured = false;
        for _ in 0..2000 {
            let moved = npcs.tick_collecting(&world, 1.0 / 66.0, WALK_SPEED);
            let Some((_, step)) = moved.first() else {
                continue;
            };
            if npcs.people[0].detour != 0.0 {
                detoured = true;
            }
            let heading = crate::math::QAngle::new(0.0, npcs.people[0].yaw, 0.0).forward();
            let step_flat = Vec3::new(step.x, step.y, 0.0);
            if step_flat.length() < 1e-3 {
                continue;
            }
            if heading.dot(step_flat) > 0.99 {
                facing_the_way_they_moved += 1;
            } else {
                facing_the_wall_while_moving += 1;
            }
        }

        assert!(
            detoured,
            "they never had to go round anything, so this proved nothing"
        );
        assert_eq!(
            facing_the_wall_while_moving, 0,
            "they moved {facing_the_wall_while_moving} ticks without facing the step they took"
        );
        assert!(
            facing_the_way_they_moved > 100,
            "only {facing_the_way_they_moved} ticks moved"
        );
        let npc = &npcs.people[0];
        assert_eq!(npc.state, State::Idle, "and they should have arrived");
        assert!(
            (npc.origin - Vec3::new(400.0, 0.0, 1.0)).length() < 24.0,
            "they should have reached the goal: {:?}",
            npc.origin
        );
    }

    #[test]
    fn a_person_who_cannot_get_past_a_wall_keeps_going_one_way() {
        // The failure this pins down is not a wrong position, it is no progress at all.
        // Re-deciding which side to take every tick picks the same losing side again, so
        // somebody walks on the spot against a wall for ever while every intermediate
        // position looks individually fine.
        //
        // A wall across the whole room cannot be got past, and the right answer is to walk
        // along it consistently rather than to pace back and forth in front of it.
        let blocked = wall_across_the_room();
        let mut npcs = standing_people(1);
        let start = Vec3::new(0.0, 0.0, 1.0);
        npcs.people[0].origin = start;
        npcs.people[0].goal = Some(Vec3::new(400.0, 0.0, 1.0));
        npcs.people[0].state = State::Walking;

        let mut gone = false;
        let mut furthest = 0.0f32;
        for _ in 0..600 {
            npcs.tick(&blocked, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
            // Sliding along a wall wobbles a little as each candidate angle is tried in
            // turn, so progress is measured by how far they get from where they set off,
            // not by whether any single tick went the right way.
            let travelled = (npcs.people[0].origin - start).length();
            gone |= travelled > 96.0;
            if gone {
                assert!(
                    travelled > 96.0,
                    "they turned back and came to within {travelled} of where they started"
                );
            }
            furthest = furthest.max(travelled);
        }

        assert!(
            gone,
            "they never got clear of the wall, so they never set off along it"
        );
        assert!(
            furthest > 400.0,
            "they only got {furthest} units along the wall before giving up"
        );
    }

    #[test]
    fn damage_takes_health_and_kills_at_zero() {
        let mut npc = Npc::new(EntityId(0), Vec3::ZERO, 0.0);
        assert!(!npc.take_damage(30.0), "30 is not fatal");
        assert!((npc.health - 70.0).abs() < 0.01);
        assert_eq!(npc.state, State::Alert, "hurt, but standing");

        assert!(npc.take_damage(70.0), "the rest is");
        assert_eq!(npc.health, 0.0);
        assert_eq!(npc.state, State::Dead);
        assert!(!npc.alive());
    }

    #[test]
    fn a_person_turns_to_face_the_way_they_are_going() {
        // The figure is modelled facing `+X` and then turned, so a model built the other
        // way round would pass every positioning test and still face ninety degrees out.
        // What catches that is where the *head* ends up relative to the feet, which the
        // bounds cannot say because a body is the same length whichever way round it is.
        let ends = |yaw: f32| {
            let mut npc = Npc::new(EntityId(0), Vec3::ZERO, yaw);
            npc.take_damage(HEALTH);
            let mesh = npc.mesh();
            let along = |material: u16| {
                mesh.vertices
                    .iter()
                    .filter(|v| v.surface[0] as u16 == material)
                    .map(|v| v.position[0])
                    .fold(None, |best: Option<f32>, x| {
                        Some(best.map_or(x, |b| b.max(x)))
                    })
                    .expect("every part of a body is drawn")
            };
            (along(SHOE), along(HAIR))
        };
        let (feet, head) = ends(0.0);
        assert!(
            head > feet,
            "at yaw zero the head is down the `+X` end: {feet} then {head}"
        );
        let (feet, head) = ends(180.0);
        assert!(
            head < feet,
            "and at yaw 180 the other way: {feet} then {head}"
        );

        // Turning must not move them: the mesh is turned about the feet, so a person pivots
        // where they stand rather than sliding sideways as they turn. The centre of the
        // mesh does travel round the pivot as they turn, so what has to hold is that it
        // stays the same distance out from the feet and at the same height. A pivot
        // anywhere else swings it out.
        let centroid = |mesh: &Mesh| {
            let mut sum = Vec3::ZERO;
            for vertex in &mesh.vertices {
                sum += Vec3::from(vertex.position);
            }
            sum / mesh.vertices.len() as f32
        };
        let here = Vec3::new(100.0, 200.0, 1.0);
        let mut npc = Npc::new(EntityId(0), here, 0.0);
        npc.take_damage(HEALTH);
        let before = centroid(&npc.mesh());
        npc.yaw = 37.0;
        let after = centroid(&npc.mesh());
        assert!(
            ((after - here).length() - (before - here).length()).abs() < 1e-3,
            "turning swung them out from where they stand: {after:?} against {before:?}"
        );
        assert!(
            (after.z - before.z).abs() < 1e-3,
            "and lifted them: {after:?} against {before:?}"
        );

        // And they stay flat on the floor, which is the other half of standing still.
        let drawn = npc.mesh().bounds().expect("a body is drawn");
        assert!(
            (drawn.mins.z - here.z).abs() < 1e-4 && (drawn.size().z - 20.0).abs() < 1e-4,
            "and left the floor: {drawn:?}"
        );
    }

    #[test]
    fn walking_legs_swing_and_waiting_ones_do_not() {
        let world = room();
        let mut npcs = standing_people(1);
        let standing = npcs.people[0].mesh();

        npcs.people[0].goal = Some(npcs.people[0].origin + Vec3::new(200.0, 0.0, 0.0));
        npcs.people[0].state = State::Walking;
        npcs.tick(&world, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        let first_step = npcs.people[0].mesh();
        npcs.tick(&world, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        let second_step = npcs.people[0].mesh();

        assert_ne!(standing, first_step, "a stride moves the legs");
        assert_ne!(
            first_step, second_step,
            "and keeps moving them, so it is a walk and not a kick"
        );

        // Idle has no stride at all. Somebody standing about should not shuffle, and the
        // test for that is that two ticks with nothing to do leave them in the same shape.
        let mut idle = Npc::new(EntityId(1), Vec3::ZERO, 0.0);
        assert_eq!(idle.mesh(), {
            idle.gait = 0.5;
            idle.mesh()
        });
    }

    #[test]
    fn a_body_cannot_be_killed_twice() {
        let mut npc = Npc::new(EntityId(0), Vec3::ZERO, 0.0);
        npc.take_damage(HEALTH);
        assert!(!npc.take_damage(HEALTH), "the second shot found nobody");
        assert_eq!(npc.health, 0.0);
    }

    #[test]
    fn a_dead_person_lies_down_and_stops_being_a_target() {
        let mut npc = Npc::new(EntityId(0), Vec3::ZERO, 0.0);
        let standing = npc.mesh().bounds().expect("a person is drawn");
        npc.take_damage(HEALTH);
        let lying = npc.mesh().bounds().expect("a body is drawn");
        assert!(
            lying.size().z < standing.size().z / 3.0 && lying.size().x > standing.size().x * 2.0,
            "a body should be low and long, not a person stood on their side: {lying:?} against {standing:?}"
        );

        let world = room();
        let mut npcs = Npcs {
            people: vec![npc],
            next_id: 1,
        };
        let before = npcs.people[0].origin;
        for _ in 0..120 {
            npcs.tick(&world, 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        }
        assert_eq!(npcs.people[0].origin, before, "the dead do not wander");
        assert!(
            npcs.trace(
                Vec3::new(0.0, -200.0, 36.0),
                Vec3::new(0.0, 1.0, 0.0),
                500.0,
                None
            )
            .is_none(),
            "and cannot be shot again"
        );
    }

    #[test]
    fn bodies_are_droped_after_a_while() {
        let mut npcs = standing_people(1);
        npcs.people[0].take_damage(HEALTH);
        assert_eq!(npcs.alive(), 0);
        npcs.tick(&room(), 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        assert_eq!(npcs.people.len(), 1, "a body stays for a while");

        for _ in 0..(CORPSE_SECONDS * 66.0) as usize + 10 {
            npcs.tick(&room(), 1.0 / 66.0, WALK_SPEED, &mut Vec::new());
        }
        assert!(npcs.people.is_empty(), "and is eventually dropped");
    }

    #[test]
    fn a_shot_reaches_the_nearest_person() {
        let mut npcs = standing_people(2);
        // One at 100 units and one at 300, both on the ray.
        npcs.people[0].origin = Vec3::new(100.0, 0.0, 1.0);
        npcs.people[1].origin = Vec3::new(300.0, 0.0, 1.0);
        let hit = npcs.trace(
            Vec3::new(0.0, 0.0, 36.0),
            Vec3::new(1.0, 0.0, 0.0),
            500.0,
            None,
        );
        assert_eq!(hit.map(|(id, _)| id), Some(EntityId(0)));

        // Behind a wall, nobody is hit at all.
        assert_eq!(
            npcs.trace(
                Vec3::new(0.0, 0.0, 36.0),
                Vec3::new(1.0, 0.0, 0.0),
                500.0,
                Some(50.0)
            ),
            None
        );
        // Out of range.
        assert_eq!(
            npcs.trace(
                Vec3::new(0.0, 0.0, 36.0),
                Vec3::new(1.0, 0.0, 0.0),
                50.0,
                None
            ),
            None
        );
    }

    #[test]
    fn a_shat_above_somebody_misses_them() {
        let mut npcs = standing_people(1);
        npcs.people[0].origin = Vec3::new(100.0, 0.0, 1.0);
        // Well over their head: a person is 72 units tall.
        assert_eq!(
            npcs.trace(
                Vec3::new(0.0, 0.0, 400.0),
                Vec3::new(1.0, 0.0, 0.0),
                500.0,
                None
            ),
            None
        );
    }

    #[test]
    fn a_ray_from_inside_a_person_reports_no_distance() {
        // Inside the box the near distance is zero, which is a hit at the muzzle.
        let bounds = Aabb::new(Vec3::new(-10.0, -10.0, 0.0), Vec3::new(10.0, 10.0, 72.0));
        assert_eq!(
            ray_hits_bounds(Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0), &bounds, 100.0),
            Some(0.0)
        );
        assert_eq!(
            ray_hits_bounds(
                Vec3::new(0.0, 0.0, 36.0),
                Vec3::new(1.0, 0.0, 0.0),
                &Aabb::new(Vec3::new(50.0, -10.0, 0.0), Vec3::new(70.0, 10.0, 72.0)),
                100.0
            ),
            Some(50.0)
        );
    }

    #[test]
    fn people_are_read_out_of_the_map() {
        let entities = vec![
            placed("npc_citizen", "0 0 0"),
            placed("npc_citizen", "64 0 0"),
            placed("func_door", "128 0 0"),
            placed("info_player_start", "0 0 32"),
        ];
        let npcs = Npcs::from_file(&entities);
        assert_eq!(npcs.people.len(), 2, "only the two people");
        assert!(is_npc("npc_citizen"));
        assert!(is_npc("npc_man"));
        assert!(!is_npc("func_door"));
        assert!(!is_npc("info_player_start"));
    }

    #[test]
    fn an_idle_room_of_people_sends_them_off_in_different_directions() {
        let world = room();
        let entities: Vec<Entity> = (0..6)
            .map(|index| placed("npc_citizen", &format!("{} 0 1", index * 64)))
            .collect();
        let mut npcs = Npcs::from_file(&entities);
        npcs.wander(&world);
        let goals: Vec<Vec3> = npcs.people.iter().filter_map(|npc| npc.goal).collect();
        assert_eq!(goals.len(), 6, "everybody has somewhere to go: {goals:?}");
        let first = goals[0];
        assert!(
            goals.iter().any(|goal| goal.distance(first) > 1.0),
            "and they are not all going to the same place: {goals:?}"
        );
    }

    #[test]
    fn looking_at_something_sets_the_yaw() {
        let mut npc = Npc::new(EntityId(0), Vec3::ZERO, 0.0);
        npc.look_at(Vec3::new(100.0, 0.0, 0.0));
        assert!(npc.yaw.abs() < 0.01, "+X is yaw zero, got {}", npc.yaw);
        npc.look_at(Vec3::new(0.0, 100.0, 0.0));
        assert!((npc.yaw - 90.0).abs() < 0.01, "+Y is 90, got {}", npc.yaw);
        // Standing on top of it: no direction, so the facing is left alone.
        npc.look_at(Vec3::ZERO);
        assert!((npc.yaw - 90.0).abs() < 0.01);
    }

    #[test]
    fn colliders_carry_the_own_entity_id() {
        let npc = Npc::new(EntityId(7), Vec3::ZERO, 0.0);
        assert_eq!(npc.collider().entity, Some(7));
    }

    /// A copy of the room with a wall across it.
    /// A copy of the room with a wall across it, blocking the way along +X.
    fn wall_across_the_room() -> CollisionWorld {
        let mut brushes = Vec::new();
        let mut floor = Brush::new(
            Aabb::new(
                Vec3::new(-1024.0, -1024.0, -64.0),
                Vec3::new(1024.0, 1024.0, 0.0),
            ),
            CONTENTS_SOLID,
        );
        floor.entity = None;
        brushes.push(floor);
        let mut wall = Brush::new(
            Aabb::new(
                Vec3::new(64.0, -1024.0, 0.0),
                Vec3::new(128.0, 1024.0, 256.0),
            ),
            CONTENTS_SOLID,
        );
        wall.entity = None;
        brushes.push(wall);
        let mut out = CollisionWorld::new();
        out.set_brushes(brushes);
        out
    }

    #[test]
    fn the_test_room_really_has_a_wall() {
        // The test above is only worth anything if the helper does what it says.
        let world = wall_across_the_room();
        assert!(
            world.point_solid(Vec3::new(96.0, 0.0, 36.0), Hull::player_stand()),
            "the wall should be solid"
        );
        assert!(
            !world.point_solid(Vec3::new(0.0, 0.0, 36.0), Hull::player_stand()),
            "and the space in front of it should not be"
        );
    }
}
