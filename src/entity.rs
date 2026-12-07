//! Map entities: everything in a map that does something.
//!
//! A `.vmf` holds far more than geometry. Doors slide, lifts rise, buttons sink
//! under a hand, volumes fire when something enters them. All of that is here, so
//! that the geometry modules stay about geometry: [`crate::physics`] answers "what is
//! solid", and this answers "what wants to happen, and how far along is it".
//!
//! ## How movement reaches the player
//!
//! A door that moves is not a static brush. Its brushes are kept out of the
//! collision world and republished every tick as *dynamic* colliders
//! ([`Entities::publish`]), which the sweep already knows how to test. That is what
//! makes a closing door push the player instead of letting them walk through it, and
//! it costs nothing extra: the same Minkowski test covers a box that moved as covers
//! a box that stood still.
//!
//! ## Timing
//!
//! Everything advances on the simulation tick, so a door opens at the same rate on
//! every machine and replays identically. The game loop owns the clock and calls
//! [`Entities::tick`].

use std::collections::BTreeMap;

use crate::core::types::EntityId;
use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::collision::CollisionWorld;
use crate::physics::trace::{Contents, Hull, CONTENTS_MONSTER, CONTENTS_SOLID, CONTENTS_TRIGGER};
use crate::physics::vmf::{EntityKind, VmfFile};

/// Where an entity is in its own cycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Seated, waiting to be opened.
    Closed,
    /// Moving toward open.
    Opening,
    /// Fully open, counting down to closing.
    Open,
    /// Moving back to seated.
    Closing,
    /// A lift that cannot travel because there is nothing to travel to.
    Stuck,
}

impl State {
    /// Whether the entity is somewhere other than where it started.
    pub fn is_moving(self) -> bool {
        matches!(self, State::Opening | State::Closing)
    }

    pub fn is_open(self) -> bool {
        matches!(self, State::Open)
    }
}

/// One brush entity, with somewhere to be and a way of getting there.
#[derive(Clone, Debug)]
pub struct Entity {
    pub id: EntityId,
    pub classname: String,
    pub kind: EntityKind,
    /// Every key from the file, so a behaviour can read what it needs and a message
    /// about a map can quote the original value.
    pub keys: BTreeMap<String, String>,
    /// Model-space brushes, relative to `base`.
    brushes: Vec<Brush>,
    /// Where the map put it.
    base: Vec3,
    /// How far along its move is: 0 seated, 1 fully open.
    progress: f32,
    /// Which way it travels, and how far.
    direction: Vec3,
    distance: f32,
    /// World units per second.
    speed: f32,
    /// Seconds an open door stays open before closing.
    wait: f32,
    /// Seconds a button stays pressed.
    hold: f32,
    /// The `hold` the map asked for, restored every time the button is pressed
    /// anew, so a re-press gets a full hold instead of inheriting whatever was
    /// left of the last one.
    hold_time: f32,
    pub state: State,
    /// A `trigger_once` has already fired and will not fire again.
    fired: bool,
    /// What this entity told others to do, kept so `entity_list` can show it.
    pub connections: Vec<crate::physics::vmf::Connection>,
    /// Entities this one talks to, resolved when the map loads.
    targets: Vec<EntityId>,
    /// Whether it has moved since the map was built.
    dirty: bool,
}

impl Entity {
    /// Read an entity out of a parsed file, deciding how it should behave.
    pub fn from_file(source: &crate::physics::vmf::Entity, id: EntityId) -> Entity {
        let classname = source.classname.clone();
        let connections = source.connections.clone();
        // The file writes a brush entity's brushes around its own origin and says
        // where it is with `origin`, so the offset is baked in here. Doing it once at
        // load means everything after this is plain world space: `base` is where the
        // map put the entity, and movement is the only thing that ever changes.
        let brushes: Vec<Brush> = source
            .brushes
            .iter()
            .map(|brush| {
                let mut placed = brush.clone();
                placed.bounds = Aabb::new(
                    brush.bounds.mins + source.origin,
                    brush.bounds.maxs + source.origin,
                );
                placed.entity = Some(id.0);
                placed
            })
            .collect();
        let direction = travel_direction(&source.keys, &brushes, &classname);
        let distance = travel_distance(&source.keys, &brushes, &direction);
        let speed = number(&source.keys, "speed")
            .filter(|s| *s > 0.0)
            // Source's default is 100 units a second, which is roughly a normal
            // walking pace; a door that opens faster than that reads as instant.
            .unwrap_or(if matches!(source.kind, EntityKind::Button) {
                // A button has a long way and a short time, or it would crawl.
                400.0
            } else {
                100.0
            });
        let wait = number(&source.keys, "wait").unwrap_or(5.0).max(0.0);
        let hold = number(&source.keys, "holdtime").unwrap_or(0.2).max(0.0);
        Entity {
            id,
            classname,
            kind: source.kind,
            keys: source.keys.clone(),
            connections,
            brushes,
            base: source.origin,
            progress: 0.0,
            direction,
            distance,
            speed,
            wait,
            hold,
            hold_time: hold,
            state: State::Closed,
            fired: false,
            targets: Vec::new(),
            dirty: false,
        }
    }

    /// The brushes as they are right now, in world space.
    pub fn world_brushes(&self) -> Vec<Brush> {
        let offset = self.offset();
        self.brushes
            .iter()
            .map(|brush| {
                let mut moved = brush.clone();
                moved.bounds = Aabb::new(brush.bounds.mins + offset, brush.bounds.maxs + offset);
                moved
            })
            .collect()
    }

    /// The bounds of every brush taken together, in world space.
    pub fn bounds(&self) -> Aabb {
        let offset = self.offset();
        let mut out: Option<Aabb> = None;
        for brush in &self.brushes {
            let moved = Aabb::new(brush.bounds.mins + offset, brush.bounds.maxs + offset);
            out = Some(match out {
                Some(existing) => Aabb::new(
                    existing.mins.min(moved.mins),
                    existing.maxs.max(moved.maxs),
                ),
                None => moved,
            });
        }
        out.unwrap_or(Aabb::new(self.base, self.base))
    }

    /// Where the entity is now, which is its origin plus how far it has travelled.
    pub fn origin(&self) -> Vec3 {
        self.base + self.offset()
    }

    /// How far it is from where the map put it.
    fn offset(&self) -> Vec3 {
        self.direction * (self.distance * self.progress)
    }

    /// Tell it to open.
    ///
    /// Opening something already open is harmless, and opening something closing
    /// reverses it, which is what a player standing in a doorway expects.
    ///
    /// Returns whether the press was *taken*. A button already on its way in, or
    /// held down, answers no: jabbing the use key again must not restart its
    /// travel or wind its hold clock back. A button on its way back out is free,
    /// and pressing it then starts the whole cycle over.
    pub fn use_now(&mut self) -> bool {
        match self.kind {
            EntityKind::Movable => match self.state {
                State::Closed | State::Closing | State::Stuck => {
                    self.state = State::Opening;
                    self.dirty = true;
                    true
                }
                // A door already moving needs nothing from a second press.
                State::Opening | State::Open => false,
            },
            EntityKind::Button => match self.state {
                // A button that is pressed stays pressed: a re-click while it is
                // travelling in or held down changes nothing, rather than
                // restarting the travel and leaving the hold countdown confused.
                State::Opening | State::Open => false,
                // Seated, reversing out, or grounded by a jam: this is a press.
                State::Closed | State::Closing | State::Stuck => {
                    self.hold = self.hold_time;
                    self.state = State::Opening;
                    self.dirty = true;
                    true
                }
            },
            // Firing at something that does not move is still meaningful: it lets a
            // trigger or a button drive a chain of plain entities.
            _ => false,
        }
    }

    /// Advance one tick.
    ///
    /// Returns `true` when something moved, so the caller knows the collision world
    /// has to hear about it.
    pub fn tick(&mut self, dt: f32) -> bool {
        let before = self.progress;
        match self.state {
            State::Opening => {
                if self.distance > 0.0 {
                    self.progress = (self.progress + self.speed * dt / self.distance).min(1.0);
                }
                if self.progress >= 1.0 {
                    self.state = State::Open;
                }
            }
            State::Open => {
                // A button measures its hold — the seconds it stays under a hand
                // before springing back — while everything else waits out the
                // open time a map gave it.
                let left = if self.kind == EntityKind::Button {
                    &mut self.hold
                } else {
                    &mut self.wait
                };
                *left -= dt;
                if *left <= 0.0 {
                    self.state = State::Closing;
                }
            }
            State::Closing => {
                self.progress = (self.progress - self.speed * dt / self.distance).max(0.0);
                if self.progress <= 0.0 {
                    self.state = State::Closed;
                }
            }
            // A button returns to where it started once it has been held long enough.
            State::Closed | State::Stuck => {}
        }
        let moved = (self.progress - before).abs() > 1e-6;
        self.dirty |= moved;
        moved
    }

    /// Whether this entity blocks the player, as opposed to noticing them.
    pub fn blocks_player(&self) -> bool {
        matches!(self.kind, EntityKind::Movable | EntityKind::Button)
    }

    /// Whether this entity reacts to being walked into.
    pub fn is_trigger(&self) -> bool {
        self.kind == EntityKind::Trigger
    }

    /// Whether the player is inside any of this entity's brushes.
    pub fn overlaps(&self, box_ref: &Aabb) -> bool {
        self.brushes
            .iter()
            .any(|brush| brush.bounds.translated(self.offset()).overlaps(box_ref))
    }

    /// The contents to give these brushes.
    ///
    /// A trigger's own texture says what it is painted with, not what it does, so
    /// the contents come from the classname instead. Getting this wrong is how a
    /// trigger ends up as an invisible wall.
    pub fn contents(&self) -> Contents {
        if self.is_trigger() {
            CONTENTS_TRIGGER
        } else if self.blocks_player() {
            CONTENTS_SOLID
        } else {
            CONTENTS_MONSTER
        }
    }

    /// A one-line description for the console.
    pub fn describe(&self) -> String {
        let moved = (self.progress * self.distance).abs() > 0.5;
        format!(
            "{} {} [{:?}]{}",
            self.id.0,
            self.classname,
            self.state,
            if moved {
                format!(" at {} of {}", (self.progress * self.distance).round(), self.distance)
            } else {
                String::new()
            }
        )
    }
}

/// The `connections` events that mean "this entity now wants something to happen".
///
/// A current map wires dozens of events an entity can respond to, and following the
/// ones this engine has no behaviour for would either do nothing or, worse, open a
/// door because a decal was switched off. Only these fire.
const ACTIVATES: [&str; 3] = ["OnTrigger", "OnPressed", "OnStartTouch"];

/// What a trigger did to the player.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TriggerEvent {
    /// Fire targets: a door opens, another trigger arms.
    Fired { trigger: EntityId },
    /// Move the player to a target's origin.
    Teleport { to: Vec3 },
    /// Damage per second.
    Hurt { per_second: f32 },
}

/// Everything in a map that does something.
#[derive(Clone, Debug, Default)]
pub struct Entities {
    entities: Vec<Entity>,
    /// Where the player was pushed out to, when a moving brush closed on them.
    ///
    /// The entity system notices, but the game loop owns the player, so the
    /// correction is handed over rather than applied here.
    escaped: Vec<(Vec3, Vec3)>,
    /// Counts for the console: what was built and what was skipped.
    pub notes: Vec<String>,
}

impl Entities {
    /// Build from a parsed file.
    ///
    /// The worldspawn entity is index 0 and is skipped: it has no behaviour, and its
    /// geometry is already in the collision world as static brushes.
    pub fn from_file(file: &VmfFile) -> Entities {
        let mut entities = Vec::new();
        for source in &file.entities {
            if source.kind == EntityKind::World {
                continue;
            }
            let id = EntityId(entities.len() as u16 + 1);
            entities.push(Entity::from_file(source, id));
        }
        let mut out = Entities {
            entities,
            escaped: Vec::new(),
            notes: Vec::new(),
        };
        out.resolve_targets();
        out.notes = out.describe_contents();
        out
    }

    /// Point every `target` and every `connections` line at the entities they name.
    ///
    /// Resolving once at load rather than searching by name each time a door opens
    /// means a trigger cannot start working halfway through the map because an
    /// entity was added.
    fn resolve_targets(&mut self) {
        let mut by_name: BTreeMap<String, Vec<EntityId>> = BTreeMap::new();
        for entity in &self.entities {
            // Source calls it `targetname`; `name` is the older spelling and shows up
            // in maps converted from Quake, so both are accepted.
            let name = entity
                .keys
                .get("targetname")
                .or_else(|| entity.keys.get("name"));
            if let Some(name) = name {
                by_name.entry(name.clone()).or_default().push(entity.id);
            }
        }
        // The name table is built first and the lookups happen after, so an entity
        // cannot be wired to itself through a borrow of the list it is in.
        let links: Vec<Vec<EntityId>> = self
            .entities
            .iter()
            .map(|entity| {
                let mut targets = Vec::new();
                let mut names: Vec<String> = Vec::new();
                for key in ["target", "killtarget"] {
                    if let Some(wanted) = entity.keys.get(key) {
                        names.push(wanted.clone());
                    }
                }
                // A modern editor wires everything through `connections`, and those
                // lines are the only targets most current maps have. Only the events
                // this engine acts on are followed, so a decal being switched off does
                // not count as a trigger having nothing to do.
                for connection in &entity.connections {
                    if !ACTIVATES.contains(&connection.event.as_str()) {
                        continue;
                    }
                    if let Some((name, _)) = connection.parts() {
                        names.push(name.to_string());
                    }
                }
                for name in names {
                    if let Some(found) = by_name.get(&name) {
                        targets.extend_from_slice(found);
                    }
                }
                targets
            })
            .collect();
        for (index, targets) in links.into_iter().enumerate() {
            self.entities[index].targets = targets;
        }
    }

    /// What this map asked for, for the console.
    fn describe_contents(&self) -> Vec<String> {
        let mut notes = Vec::new();
        let mut movers = 0usize;
        let mut triggers = 0usize;
        let mut dangling = 0usize;
        for entity in &self.entities {
            if entity.blocks_player() {
                movers += 1;
            }
            if entity.is_trigger() {
                triggers += 1;
                if entity.targets.is_empty() && !entity.classname.contains("teleport") {
                    dangling += 1;
                }
            }
        }
        if movers > 0 {
            notes.push(format!("{movers} moving entity(ies)"));
        }
        if triggers > 0 {
            notes.push(format!("{triggers} trigger(s)"));
        }
        if dangling > 0 {
            // Worth saying: a trigger with nothing to fire is the commonest reason a
            // map appears to do nothing, and it is invisible from the outside. The
            // wording says the target was not found rather than that the map is wrong,
            // because most of these are real map features this engine does not have
            // yet - a decal being switched off, a sound being played.
            notes.push(format!(
                "{dangling} trigger(s) ask for something this engine does not do yet"
            ));
        }
        notes
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entities.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entity> {
        self.entities.iter()
    }

    pub fn get(&self, id: EntityId) -> Option<&Entity> {
        self.entities.get(id.0 as usize - 1)
    }

    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut Entity> {
        self.entities.get_mut(id.0 as usize - 1)
    }

    /// Advance every entity one tick, then tell the collision world what moved.
    pub fn tick(&mut self, world: &mut CollisionWorld, dt: f32) -> bool {
        // The hold countdown has already happened inside the button: the seconds
        // it spends pressed are the `Open` state itself, so by the time it closes
        // the wait is spent and `Closing` is free to run as its own animation.
        let mut moved = false;
        for entity in &mut self.entities {
            moved |= entity.tick(dt);
        }
        if moved {
            let mut colliders = self.colliders();
            world.set_dynamic(&mut colliders);
        }
        moved
    }

    /// The colliders the moving entities are, right now.
    pub fn colliders(&self) -> Vec<(EntityId, Aabb, Contents)> {
self.entities
            .iter()
            // A door with no brushes has nothing to collide with, and a zero-sized
            // box would be a hairline obstacle in the middle of the level.
            .filter(|entity| entity.blocks_player() && !entity.brushes.is_empty())
            .map(|entity| {
                let mut bounds = entity.bounds();
                // A zero-thickness button still has to be hit by a trace, so it keeps
                // a sliver of thickness rather than becoming invisible.
                for axis in 0..3 {
                    let (min, max) = (bounds.mins.to_array()[axis], bounds.maxs.to_array()[axis]);
                    if max - min < 1.0 {
                        let mid = (min + max) * 0.5;
                        let mut lo = bounds.mins.to_array();
                        let mut hi = bounds.maxs.to_array();
                        lo[axis] = mid - 0.5;
                        hi[axis] = mid + 0.5;
                        bounds = Aabb::new(Vec3::from(lo), Vec3::from(hi));
                    }
                }
                (entity.id, bounds, entity.contents())
            })
            .collect()
    }

    /// Hand the moving brushes to the collision world, and free the player if one of
    /// them just closed on them.
    ///
    /// A player caught in a closing door is pushed out along the shortest escape,
    /// which is what Source's `PM_PushFailed` does. Without this the player ends up
    /// inside a solid and slides along walls until the frame ends.
    pub fn publish(&mut self, world: &mut CollisionWorld, player: Option<(Vec3, Hull)>) {
        let mut colliders = self.colliders();
            world.set_dynamic(&mut colliders);
        let Some((origin, hull)) = player else {
            return;
        };
        if !world.point_solid(origin, hull) {
            return;
        }
        let (fixed, pushed) = world.find_safe_position(origin, hull);
        if pushed {
            self.escaped.push((origin, fixed));
        }
    }

    /// Where the player was pushed to, if they were caught by a moving brush.
    ///
    /// Taken by the game loop so it can move the player there: the entity system
    /// does not own the player.
    pub fn take_escapes(&mut self) -> Vec<(Vec3, Vec3)> {
        std::mem::take(&mut self.escaped)
    }

    /// Fire everything one entity names.
    pub fn fire(&mut self, source: EntityId) {
        let targets = match self.entities.get(source.0 as usize - 1) {
            Some(entity) => entity.targets.clone(),
            None => return,
        };
        for target in targets {
            if target == source {
                continue;
            }
            if let Some(entity) = self.entities.get_mut(target.0 as usize - 1) {
                entity.use_now();
            }
        }
    }

    /// What every trigger under the player does this tick.
    pub fn touch_player(&mut self, origin: Vec3, hull: Hull, dt: f32) -> Vec<TriggerEvent> {
        let player = Aabb::new(origin + hull.mins, origin + hull.maxs);
        let mut events = Vec::new();
        for index in 0..self.entities.len() {
            if !self.entities[index].is_trigger() {
                continue;
            }
            if self.entities[index].fired {
                continue;
            }
            if !self.entities[index].overlaps(&player) {
                continue;
            }
            let classname = self.entities[index].classname.clone();
            let id = self.entities[index].id;
            let targets = self.entities[index].targets.clone();
            match classname.as_str() {
                "trigger_hurt" => {
                    let per_second = number(&self.entities[index].keys, "damage")
                        .filter(|d| *d > 0.0)
                        .unwrap_or(10.0);
                    events.push(TriggerEvent::Hurt { per_second });
                }
                "trigger_teleport" => {
                    let to = targets
                        .first()
                        .and_then(|target| self.destination(*target))
                        .or_else(|| {
                            // Some maps put the landing spot in keys instead of
                            // pointing at an entity.
                            number3(&self.entities[index].keys, "dest").or_else(|| {
                                number3(&self.entities[index].keys, "origin")
                            })
                        });
                    let Some(to) = to else {
                        continue;
                    };
                    events.push(TriggerEvent::Teleport { to });
                }
                // `trigger_multiple` fires every time; the others latch.
                name => {
                    if name != "trigger_multiple" {
                        self.entities[index].fired = true;
                    }
                    events.push(TriggerEvent::Fired { trigger: id });
                    for target in targets {
                        if target == id {
                            continue;
                        }
                        if let Some(entity) = self.entities.get_mut(target.0 as usize - 1) {
                            entity.use_now();
                        }
                    }
                }
            }
        }
        let _ = dt;
        events
    }

    /// Where a target entity wants the player to arrive.
    fn destination(&self, id: EntityId) -> Option<Vec3> {
        self.entities
            .get(id.0 as usize - 1)
            .map(|entity| entity.base)
    }

    /// Press whatever is in front of the player.
    ///
    /// Source traces from the eye along the view to find the button, so looking at a
    /// button is how you use it. The trace stops at anything that blocks sight, so a
    /// button behind a wall is not pressed.
    pub fn use_in_front(
        &mut self,
        world: &CollisionWorld,
        eye: Vec3,
        forward: Vec3,
        reach: f32,
    ) -> Option<EntityId> {
        let end = eye + forward * reach;
        let trace = world.trace_line(eye, end);
        let id = trace.entity?;
        // The trace reports the entity whose brush it hit. A button found this way is
        // pressed; anything else is just a wall. A button that is already pressed
        // refuses the press, so its targets are not fired again either.
        let pressed = match self.entities.get_mut(id.0 as usize - 1) {
            Some(entity) if entity.kind == EntityKind::Button => entity.use_now(),
            _ => false,
        };
        if pressed {
            self.fire(id);
            Some(id)
        } else {
            None
        }
    }

    /// A line per entity, for `entity_list`.
    pub fn listing(&self) -> Vec<String> {
        self.entities.iter().map(|entity| entity.describe()).collect()
    }
}

/// Which way an entity travels.
///
/// Source writes the direction as a `mangle` yaw, or the older single-value `angle`.
/// The default is yaw 0, which this engine defines as `+X`.
fn travel_direction(keys: &BTreeMap<String, String>, brushes: &[Brush], classname: &str) -> Vec3 {
    let yaw = keys
        .get("mangle")
        .and_then(|raw| {
            let numbers: Vec<f32> = raw
                .split_whitespace()
                .filter_map(|word| word.parse::<f32>().ok())
                .collect();
            // `mangle` is pitch yaw roll.
            numbers.get(1).copied()
        })
        .or_else(|| keys.get("angle").and_then(|raw| raw.trim().parse::<f32>().ok()))
        .unwrap_or(0.0);
    let direction = Vec3::new(yaw.to_radians().cos(), yaw.to_radians().sin(), 0.0);
    // A lift with no direction at all is nearly always meant to rise, and a map that
    // says nothing about direction is far likelier to want a lift than a door.
    if classname == "func_plat" && !keys.contains_key("mangle") && !keys.contains_key("angle") {
        return Vec3::new(0.0, 0.0, 1.0);
    }
    let _ = brushes;
    direction
}

/// How far an entity travels.
///
/// An explicit `distance` wins. Otherwise the brush is measured along the direction:
/// a door is as thick as it is deep, so its own extent is the travel.
fn travel_distance(keys: &BTreeMap<String, String>, brushes: &[Brush], direction: &Vec3) -> f32 {
    if let Some(distance) = number(keys, "distance") {
        if distance > 0.0 {
            return distance;
        }
    }
    if brushes.is_empty() {
        return 0.0;
    }
    let mut mins = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
    let mut maxs = Vec3::new(-f32::MAX, -f32::MAX, -f32::MAX);
    for brush in brushes {
        mins = mins.min(brush.bounds.mins);
        maxs = maxs.max(brush.bounds.maxs);
    }
    let size = maxs - mins;
    // The projected size is the travel only if the brush is longer than it is thick,
    // which is what a door is. A flat button has none, so the thinnest axis is used.
    let along = size.x * direction.x.abs() + size.y * direction.y.abs() + size.z * direction.z.abs();
    if along > 1.0 {
        return along;
    }
    let mut axes = size.to_array();
    axes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    axes[0]
}

/// A key read as a number, ignoring anything unparseable.
fn number(keys: &BTreeMap<String, String>, key: &str) -> Option<f32> {
    keys.get(key)
        .and_then(|raw| raw.split_whitespace().next())
        .and_then(|word| word.parse::<f32>().ok())
}

/// Three numbers out of `"x y z"`.
fn number3(keys: &BTreeMap<String, String>, key: &str) -> Option<Vec3> {
    let raw = keys.get(key)?;
    let numbers: Vec<f32> = raw
        .split_whitespace()
        .filter_map(|word| word.parse::<f32>().ok())
        .collect();
    if numbers.len() < 3 {
        return None;
    }
Some(Vec3::new(numbers[0], numbers[1], numbers[2]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::trace::{Ray, CONTENTS_TRIGGER};
    use crate::physics::vmf::Entity as FileEntity;

    /// Six planes that enclose `mins..maxs`, in the notation a `.vmf` uses.
    ///
    /// A plane is a normal and an offset, and the brush is on the negative side of
    /// every one of them: `( 1 0 0 8 )` means "x at most 8", so a wall at x = 8 and
    /// its opposite `( -1 0 0 0 )` means "x at least 0".
    fn box_brush(mins: [f32; 3], maxs: [f32; 3], texture: &str) -> String {
        let planes = [
            (1.0, 0.0, 0.0, maxs[0]),
            (-1.0, 0.0, 0.0, -mins[0]),
            (0.0, 1.0, 0.0, maxs[1]),
            (0.0, -1.0, 0.0, -mins[1]),
            (0.0, 0.0, 1.0, maxs[2]),
            (0.0, 0.0, -1.0, -mins[2]),
        ];
        let mut out = String::from("    brushDef\n    {\n");
        for (a, b, c, d) in planes {
            out.push_str(&format!(
                "        ( {a} {b} {c} {d} ) ( 0 -1 0 ) ( 0 0 -1 ) \"{texture}\" [ 0 0 0 ] 0 0 0 1 1\n"
            ));
        }
        out.push_str("    }\n");
        out
    }

    /// A map with a floor under everything, which is what makes a trace meaningful.
    fn with_floor(body: &str) -> String {
        format!(
            "{{\n    \"classname\" \"worldspawn\"\n{}}}\n{body}",
            box_brush([-512.0, -512.0, -64.0], [512.0, 512.0, 0.0], "concrete/floor")
        )
    }

    /// A shut door across the origin: 8 thick, 128 wide, 128 tall, sliding along +X.
    fn door(keys: &str) -> String {
        format!(
            "{{\n    \"classname\" \"func_door\"\n    \"targetname\" \"door1\"\n{keys}{}}}\n",
            box_brush([0.0, -64.0, 0.0], [8.0, 64.0, 128.0], "metal/door001")
        )
    }

    fn entities_from(text: &str) -> Entities {
        let file = crate::physics::vmf::parse(text).expect("the map should parse");
        Entities::from_file(&file)
    }

    /// A collision world holding only the floor, so tests do not need the map's own
    /// geometry to test entity behaviour.
    fn floor_world() -> CollisionWorld {
        let file = crate::physics::vmf::parse(&with_floor("")).expect("the floor should parse");
        let (brushes, _, _) = crate::physics::vmf::to_map_data(&file);
        let mut world = CollisionWorld::new();
        world.set_brushes(brushes);
        world
    }

fn loaded(text: &str) -> (Entities, CollisionWorld) {
        let mut entities = entities_from(text);
        let mut world = floor_world();
        entities.publish(&mut world, None);
        (entities, world)
    }

    /// Walk the simulation forward for `seconds` at the simulation tick.
    fn run(entities: &mut Entities, world: &mut CollisionWorld, seconds: f32) {
        for _ in 0..(seconds * 66.0) as u32 {
            entities.tick(world, 1.0 / 66.0);
        }
    }

    #[test]
    fn a_door_opens_when_it_is_told_to_and_slides_along_its_own_direction() {
        let (mut entities, mut world) = loaded(&door("    \"distance\" \"128\"\n    \"speed\" \"200\"\n"));
        entities
            .get_mut(EntityId(1))
            .expect("the door exists")
            .use_now();
        assert_eq!(entities.get(EntityId(1)).expect("the door").state, State::Opening);

        run(&mut entities, &mut world, 0.2);
        let door = entities.get(EntityId(1)).expect("the door");
        // 200 units a second for a fifth of a second.
        assert!(
            (door.bounds().mins.x - 40.0).abs() < 2.0,
            "expected to have moved about 40 units, {:?}",
            door.bounds()
        );
    }

    #[test]
    fn a_door_opens_all_the_way_and_then_closes_again() {
        let (mut entities, mut world) = loaded(&door("    \"distance\" \"128\"\n    \"speed\" \"200\"\n    \"wait\" \"1\"\n"));
        let seated = entities.get(EntityId(1)).expect("the door").bounds().mins.x;
        entities.get_mut(EntityId(1)).expect("the door").use_now();
        run(&mut entities, &mut world, 0.7);
        assert!(entities.get(EntityId(1)).expect("the door").state.is_open());

        run(&mut entities, &mut world, 3.0);
        let door = entities.get(EntityId(1)).expect("the door");
        assert_eq!(door.state, State::Closed, "a door should close again");
        assert!(
            (door.bounds().mins.x - seated).abs() < 0.5,
            "and end up back where it started, {:?}",
            door.bounds()
        );
    }

    #[test]
    fn a_doors_brushes_are_not_part_of_the_static_world() {
        // A door left in the static tree stands where it used to be, leaving an
        // invisible wall in the doorway.
        let file = crate::physics::vmf::parse(&door("")).expect("the map should parse");
        let (brushes, _, _) = crate::physics::vmf::to_map_data(&file);
        assert!(
            brushes.is_empty(),
            "the door's {} brush(es) leaked into the static world",
            brushes.len()
        );
    }

#[test]
    fn a_door_is_solid_wherever_it_has_got_to() {
        // The door slides along `+Y`, out of a path that runs along `+X`. That is
        // what a door in a wall does, and it makes "open" testable: the doorway is
        // clear because the brush moved somewhere else, not because it stopped
        // existing.
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"func_door\"\n    \"mangle\" \"0 90 0 0\"\n    \"distance\" \"192\"\n    \"speed\" \"400\"\n{}}}",
            box_brush([-64.0, 0.0, 0.0], [64.0, 8.0, 128.0], "metal/door001")
        ));
        let (mut entities, mut world) = loaded(&text);
        let across = Vec3::new(-256.0, 4.0, 64.0);
        let through = Vec3::new(512.0, 0.0, 0.0);

        let shut = world.trace_move(across, through, Hull::player_stand());
        assert!(shut.hit(), "a shut door should block the player");

        entities.get_mut(EntityId(1)).expect("the door").use_now();
        run(&mut entities, &mut world, 1.0);
        let open = world.trace_move(across, through, Hull::player_stand());
        assert!(
            !open.hit(),
            "an open door should be out of the way, hit at {:?}",
            open.endpos
        );
    }

    #[test]
    fn a_trigger_is_never_solid_however_it_is_painted() {
        // A trigger textured like concrete still has to be walk-through, or it is a
        // wall with no visible purpose.
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_once\"\n    \"target\" \"nothing_here\"\n{}}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let file = crate::physics::vmf::parse(&text).expect("the map should parse");
        let (brushes, _, _) = crate::physics::vmf::to_map_data(&file);
        let triggers: Vec<_> = brushes
            .iter()
            .filter(|b| b.contents & CONTENTS_TRIGGER != 0)
            .collect();
        assert_eq!(triggers.len(), 1, "the trigger should be in the world");

        let entities = Entities::from_file(&file);
        let found = entities.iter().find(|e| e.is_trigger()).expect("a trigger");
        assert_eq!(found.contents(), CONTENTS_TRIGGER);

        // And the player walks straight through it.
        let mut world = CollisionWorld::new();
        world.set_brushes(brushes);
        let walk = world.trace_move(
            Vec3::new(-64.0, 0.0, 0.0),
            Vec3::new(128.0, 0.0, 0.0),
            Hull::player_stand(),
        );
        assert!(!walk.hit(), "a trigger stopped the player at {:?}", walk.endpos);
    }

    #[test]
    fn walking_into_a_trigger_opens_the_door_it_names() {
        let text = with_floor(&format!(
            "{}\n{{\n    \"classname\" \"trigger_once\"\n    \"target\" \"door1\"\n{}}}",
            door("    \"distance\" \"128\"\n    \"speed\" \"200\"\n"),
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (mut entities, _) = loaded(&text);
        // Standing on the floor, inside the trigger brush.
        let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TriggerEvent::Fired { .. })),
            "walking into the trigger should fire it, got {events:?}"
        );
        assert_eq!(
            entities.get(EntityId(1)).expect("the door").state,
            State::Opening,
            "and the door it names should be opening"
        );

        // Walking in again does nothing: `trigger_once` latched.
        let again = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert!(again.is_empty(), "a trigger_once fired twice: {again:?}");
    }

    #[test]
    fn a_trigger_that_fires_repeatedly_keeps_firing() {
        let text = with_floor(&format!(
            "{}\n{{\n    \"classname\" \"trigger_multiple\"\n    \"target\" \"door1\"\n{}}}",
            door("    \"distance\" \"128\"\n"),
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (mut entities, _) = loaded(&text);
        for round in 0..3 {
            let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, TriggerEvent::Fired { .. })),
                "round {round} should have fired, got {events:?}"
            );
        }
    }

    #[test]
    fn a_damage_trigger_reports_a_rate_and_not_a_one_off_hit() {
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_hurt\"\n    \"damage\" \"35\"\n{}}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (mut entities, _) = loaded(&text);
        let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert_eq!(
            events,
            vec![TriggerEvent::Hurt { per_second: 35.0 }],
            "got {events:?}"
        );
    }

    #[test]
    fn a_teleport_sends_the_player_where_it_points() {
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_teleport\"\n    \"target\" \"landing\"\n{}}}\n\
             {{\n    \"classname\" \"trigger_teleport\"\n    \"targetname\" \"landing\"\n    \"origin\" \"0 0 128\"\n}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
let (mut entities, _) = loaded(&text);
        let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert_eq!(
            events,
            vec![TriggerEvent::Teleport {
                to: Vec3::new(0.0, 0.0, 128.0)
            }],
            "got {events:?}"
        );
    }

    #[test]
    fn a_teleport_can_name_its_destination_in_a_key() {
        // Some maps put the landing spot in keys rather than in another entity.
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_teleport\"\n    \"dest\" \"256 0 32\"\n{}}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (mut entities, _) = loaded(&text);
        let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert_eq!(
            events,
            vec![TriggerEvent::Teleport {
                to: Vec3::new(256.0, 0.0, 32.0)
            }],
            "got {events:?}"
        );
    }

    #[test]
    fn a_teleport_with_nowhere_to_go_is_silent() {
        // A teleport that cannot work should not fire a zero-length move, which
        // would drop the player at their own feet.
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_teleport\"\n{}}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (mut entities, _) = loaded(&text);
        let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert!(events.is_empty(), "got {events:?}");
    }

    #[test]
    fn looking_at_a_button_presses_it_and_opens_its_door() {
        let text = with_floor(&format!(
            "{}\n{{\n    \"classname\" \"func_button\"\n    \"target\" \"door1\"\n{}}}",
            door("    \"distance\" \"128\"\n"),
            box_brush([64.0, -16.0, 32.0], [80.0, 16.0, 48.0], "metal/button001")
        ));
let file = crate::physics::vmf::parse(&text).expect("the map should parse");
        let (brushes, _, _) = crate::physics::vmf::to_map_data(&file);
        let mut world = CollisionWorld::new();
        world.set_brushes(brushes);
        let mut entities = Entities::from_file(&file);
        entities.publish(&mut world, None);
        // The button is a dynamic collider, not static geometry: a button that is
        // never pressed has to be solid all the same.
        assert!(
            world
                .trace_line(Vec3::new(0.0, 0.0, 40.0), Vec3::new(128.0, 0.0, 40.0))
                .hit(),
            "an unpressed button should block a sight trace"
        );

let pressed = entities.use_in_front(
            &world,
            // Standing clear of the door, looking past it at the button on the far
            // wall. An eye inside the door would find the door first, which is
            // correct: only a button answers `use`.
            Vec3::new(16.0, 0.0, 40.0),
            Vec3::new(1.0, 0.0, 0.0),
            96.0,
        );
        assert_eq!(pressed, Some(EntityId(2)), "the button should be pressed");
        assert_eq!(
            entities.get(EntityId(1)).expect("the door").state,
            State::Opening
        );
    }

    #[test]
    fn looking_at_nothing_presses_nothing() {
        let (mut entities, world) = loaded(&door(""));
        let pressed = entities.use_in_front(
            &world,
            Vec3::new(0.0, 0.0, 64.0),
            Vec3::new(0.0, 1.0, 0.0),
            96.0,
        );
        assert_eq!(pressed, None);
    }

    #[test]
    fn looking_past_a_door_does_not_press_the_door() {
        // Only a button answers `use`; a door needs a button or a trigger.
        let (mut entities, world) = loaded(&door("    \"distance\" \"128\"\n"));
        let pressed = entities.use_in_front(
            &world,
            Vec3::new(-64.0, 0.0, 64.0),
            Vec3::new(1.0, 0.0, 0.0),
            96.0,
        );
        assert_eq!(pressed, None);
        assert_eq!(entities.get(EntityId(1)).expect("the door").state, State::Closed);
    }

#[test]
    fn a_closing_door_pushes_the_player_clear_instead_of_trapping_them() {
        // The wait is short so the door shuts again on its own, which is what a map
        // with no button on it does.
        let (mut entities, mut world) = loaded(&door(
            "    \"distance\" \"128\"\n    \"speed\" \"400\"\n    \"wait\" \"0.5\"\n",
        ));
        let standing = Vec3::new(4.0, 0.0, 0.0);
        entities.get_mut(EntityId(1)).expect("the door").use_now();
        // Long enough to open, wait, and shut again.
        run(&mut entities, &mut world, 2.0);
        assert_eq!(
            entities.get(EntityId(1)).expect("the door").state,
            State::Closed,
            "the door should have shut again"
        );
        entities.publish(&mut world, Some((standing, Hull::player_stand())));

        let escapes = entities.take_escapes();
        assert_eq!(escapes.len(), 1, "the player should have been pushed clear");
        let (_, to) = escapes[0];
        assert!(
            !world.point_solid(to, Hull::player_stand()),
            "still inside a brush at {to}"
        );
    }

#[test]
    fn a_lift_with_no_direction_goes_up() {
        // A map that says nothing about direction almost always means a lift, and
        // sliding off sideways is never what was meant.
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"func_plat\"\n    \"targetname\" \"lift\"\n    \"speed\" \"100\"\n{}}}",
            box_brush([-64.0, -64.0, 0.0], [64.0, 64.0, 16.0], "metal/plat001")
        ));
        let (mut entities, mut world) = loaded(&text);
        let seated = entities.get(EntityId(1)).expect("the lift").bounds().mins.z;
        entities.get_mut(EntityId(1)).expect("the lift").use_now();
        run(&mut entities, &mut world, 2.0);
        let lift = entities.get(EntityId(1)).expect("the lift");
        assert!(lift.state.is_open(), "the lift should have arrived");
        assert!(
            lift.bounds().mins.z > seated + 8.0,
            "the lift should have risen from {seated}, {:?}",
            lift.bounds()
        );
    }

    #[test]
    fn a_door_follows_the_yaw_it_is_given() {
        // Yaw 90 is `+Y` in this engine, so a door facing that way slides sideways.
let text = format!(
            "{{\n    \"classname\" \"func_door\"\n    \"mangle\" \"0 90 0 0\"\n    \"distance\" \"64\"\n    \"speed\" \"200\"\n{}}}",
            box_brush([-4.0, 0.0, 0.0], [4.0, 8.0, 128.0], "metal/door001")
        );
        let (mut entities, mut world) = loaded(&text);
        entities.get_mut(EntityId(1)).expect("the door").use_now();
        run(&mut entities, &mut world, 0.5);
        let bounds = entities.get(EntityId(1)).expect("the door").bounds();
        assert!(
            bounds.mins.y > 20.0,
            "expected the door to slide along +Y, {bounds:?}"
        );
        assert!(bounds.mins.x < 0.0, "and not along X, {bounds:?}");
    }

    #[test]
    fn a_trigger_pointing_at_nothing_is_reported() {
        // The commonest reason a map appears to do nothing, and invisible from the
        // outside, so the loader says so rather than leaving the player guessing.
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_once\"\n    \"target\" \"door_that_is_not_here\"\n{}}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let entities = entities_from(&text);
        assert!(
            entities
                .notes
                .iter()
                .any(|note| note.contains("does not do yet")),
            "expected a note about the missing target, got {:?}",
            entities.notes
        );
    }

    #[test]
    fn a_map_with_nothing_in_it_is_reported_as_empty_rather_than_wrong() {
        let entities = entities_from(&with_floor(""));
        assert!(entities.is_empty());
        assert!(entities.listing().is_empty());
        assert!(entities.colliders().is_empty());
        assert!(
            !entities
                .notes
                .iter()
                .any(|note| note.contains("target")),
            "an empty map has no dangling targets: {:?}",
            entities.notes
        );
    }

    #[test]
    fn a_door_with_no_brushes_is_not_a_wall_in_the_middle_of_the_level() {
        // A door entity with no geometry is a map mistake, and it must not turn into
        // a point-sized obstacle where the player walks.
        let text = with_floor("{\n    \"classname\" \"func_door\"\n    \"origin\" \"64 64 64\"\n}\n");
let (entities, world) = loaded(&text);
        assert_eq!(entities.len(), 1);
        assert!(
            entities.colliders().is_empty(),
            "a door with no brush should not be solid"
        );
        let walk = world.trace_move(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(256.0, 0.0, 0.0),
            Hull::player_stand(),
        );
        assert!(!walk.hit(), "something invisible stopped the player");
    }

    #[test]
    fn the_world_entity_never_becomes_something_that_moves() {
        let mut file = crate::physics::vmf::parse(&door("")).expect("the map should parse");
let world_entity = FileEntity {
            classname: "worldspawn".to_string(),
            kind: EntityKind::World,
            ..FileEntity::default()
        };
        file.entities.insert(0, world_entity);
        let entities = Entities::from_file(&file);
        assert!(
            !entities.iter().any(|e| e.kind == EntityKind::World),
            "worldspawn should not become an entity"
        );
        assert_eq!(entities.len(), 1);
        // The door keeps the id it would have had on its own.
        assert_eq!(entities.get(EntityId(1)).expect("the door").classname, "func_door");
    }

    #[test]
    fn a_sight_trace_passes_through_a_trigger() {
        let text = with_floor(&format!(
            "{{\n    \"classname\" \"trigger_once\"\n    \"target\" \"nothing\"\n{}}}",
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 64.0], "concrete/floor")
        ));
        let file = crate::physics::vmf::parse(&text).expect("the map should parse");
        let (brushes, _, _) = crate::physics::vmf::to_map_data(&file);
        let mut world = CollisionWorld::new();
        world.set_brushes(brushes);
        let hit = world.trace(
            &Ray::line_solid(Vec3::new(0.0, 0.0, 32.0), Vec3::new(0.0, 0.0, 32.0) + Vec3::new(0.0, 128.0, 0.0)),
            true,
        );
        assert!(!hit.hit(), "a trigger stopped a sight trace");
    }

#[test]
    fn a_trigger_wired_through_connections_opens_its_door() {
        // A current editor writes `connections` instead of `target`, so a map that has
        // only this form must still work: following only the older key left every
        // trigger in a modern map pointing at nothing.
        let text = with_floor(&format!(
            "{}\n{{\n    \"classname\" \"trigger_once\"\n    connections\n    {{\n        \"OnTrigger\" \"door1Activate0-1\"\n    }}\n{}}}",
            door("    \"distance\" \"128\"\n    \"speed\" \"200\"\n"),
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (mut entities, _) = loaded(&text);
        assert!(
            !entities
                .notes
                .iter()
                .any(|note| note.contains("does not do yet")),
            "the connection should have resolved: {:?}",
            entities.notes
        );
        let events = entities.touch_player(Vec3::ZERO, Hull::player_stand(), 1.0 / 66.0);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, TriggerEvent::Fired { .. })),
            "got {events:?}"
        );
        assert_eq!(
            entities.get(EntityId(1)).expect("the door").state,
            State::Opening
        );
    }

    #[test]
    fn a_connection_this_engine_has_no_behaviour_for_does_not_count_as_a_target() {
        // A real map wires dozens of events per entity. Following "switch a decal off"
        // as if it were "open the door" would be worse than ignoring it.
        let text = with_floor(&format!(
            "{}\n{{\n    \"classname\" \"trigger_once\"\n    connections\n    {{\n        \"OnTrigger\" \"door1DisableDraw0-1\"\n        \"OnTimer\" \"door1Open0-1\"\n    }}\n{}}}",
            door("    \"distance\" \"128\"\n"),
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let (entities, _) = loaded(&text);
        assert!(
            entities
                .notes
                .iter()
                .any(|note| note.contains("does not do yet")),
            "an input this engine cannot send is not a target: {:?}",
            entities.notes
        );
    }

    #[test]
    fn an_entity_keeps_what_its_connections_asked_for() {
        let text = with_floor(
            "{\n    \"classname\" \"trigger_once\"\n    connections\n    {\n        \"OnTrigger\" \"door1Activate0-1\"\n    }\n}\n",
        );
        let entities = entities_from(&text);
        let trigger = entities.get(EntityId(1)).expect("the trigger");
        assert_eq!(trigger.connections.len(), 1);
        assert_eq!(trigger.connections[0].event, "OnTrigger");
        assert_eq!(trigger.connections[0].call, "door1Activate0-1");
        assert_eq!(
            trigger.connections[0].parts(),
            Some(("door1", "Activate")),
            "the name, the input and the parameters are written as one run"
        );
    }

    #[test]
    fn a_connection_without_an_input_is_not_acted_on() {
        let text = with_floor(
            "{\n    \"classname\" \"trigger_once\"\n    connections\n    {\n        \"OnTrigger\" \"door1\"\n    }\n}\n",
        );
        let entities = entities_from(&text);
        let trigger = entities.get(EntityId(1)).expect("the trigger");
        assert_eq!(trigger.connections[0].parts(), None);
    }

    #[test]
    fn entities_report_themselves_in_a_list_a_player_can_read() {
        let text = with_floor(&format!(
            "{}\n{{\n    \"classname\" \"trigger_once\"\n{}}}",
            door("    \"distance\" \"128\"\n"),
            box_brush([-32.0, -32.0, 0.0], [32.0, 32.0, 8.0], "concrete/floor")
        ));
        let entities = entities_from(&text);
        let listing = entities.listing();
        assert_eq!(listing.len(), 2, "{listing:?}");
        assert!(listing[0].contains("func_door"), "{listing:?}");
        assert!(listing[0].contains("Closed"), "{listing:?}");
    }
}






