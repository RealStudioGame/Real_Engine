//! The launcher: the window, the frame loop, and the world the player walks in.

mod client_link;
mod loader;
mod map_request;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use engine::core::cvar;
use engine::core::commands;
use engine::core::console::{Console, ConsoleAction};
use engine::core::launch;
use engine::core::types::{Buttons, UserCmd};

use engine::entity::{Entities, TriggerEvent};
use engine::loading::{LoadStage, MapLoader};
use engine::npc::{Npc, Npcs, WALK_SPEED};
use engine::weapon::{Shot, Trigger, Weapon, WeaponSpec};
use engine::math::{QAngle, Vec3};
use engine::physics::map::MapData;
use engine::physics::mapfile;
use engine::physics::movement::{player_move, MoveConfig, MoveState};
use engine::physics::trace::Hull;
use engine::physics::CollisionWorld;
use engine::platform::{CursorLock, TickClock, Window};
use engine::render::console_view::{
    draw_crosshair, draw_fps, draw_hud_line, draw_log, draw_status_row,
};
use engine::sandbox::{self, Request, SpawnKind};
use engine::render::hud::{draw_load_error, draw_loading, draw_nametags};
use engine::render::{
    build_map_mesh, Camera, ConsoleView, Light, Rect, Renderer, TextBatch, palette,
};

/// The tickrate the client simulates at, matching Source's 66.
const TICKRATE: f32 = 66.0;

/// Which half of the game is running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Menu,
    Loading,
    Playing,
}

const CONSOLE_LINES: usize = 14;
const CAMERA_EYE_HEIGHT: f32 = 64.0;
const MAX_HEALTH: f32 = 100.0;
/// Falling faster than this hurts, in units a second.
const FALL_SAFE_SPEED: f32 = 580.0;
/// Damage per unit of speed over [`FALL_SAFE_SPEED`]; a 1024 u/s fall kills.
const FALL_DAMAGE_PER_SPEED: f32 = 100.0 / 444.0;

const DEFAULT_SUN: engine::physics::map::SunSettings =
    engine::physics::map::SunSettings::new_const();

/// The map named by `+map name` on the command line, or the demo.
fn requested_map_name(startup_commands: &[String]) -> String {
    startup_commands
        .iter()
        .filter_map(|line| {
            let rest = line.strip_prefix("map ")?;
            Some(rest.trim().to_string())
        })
        .find(|name| !name.is_empty())
        .unwrap_or_else(|| "demo".to_string())
}

/// The address named by `+connect addr` on the command line, if any.
fn requested_connect(startup_commands: &[String]) -> Option<String> {
    startup_commands
        .iter()
        .filter_map(|line| {
            let rest = line.strip_prefix("connect ")?;
            Some(rest.trim().to_string())
        })
        .find(|addr| !addr.is_empty())
}

fn map_lights(map: &MapData) -> Vec<Light> {
    map.lights
        .iter()
        .map(|light| {
            Light::new(light.position, light.radius)
                .with_color(light.color)
                .with_intensity(light.intensity)
        })
        .collect()
}

struct World {
    name: String,
    map: MapData,
    loaded_from: String,
    collision: CollisionWorld,
    lights: Vec<Light>,
    entities: Entities,
    npcs: Npcs,
    weapon: Option<Weapon>,
    entities_from: String,
    used_last_tick: bool,
    health: f32,
    god: bool,
    noclip: bool,
    npc_colliders: Vec<engine::physics::brush::Brush>,
    npc_moved: Vec<(engine::core::types::EntityId, Vec3)>,
}

impl World {
    const OUT_OF_WORLD_MARGIN: f32 = 256.0;

    fn out_of_world(&self, origin: Vec3) -> bool {
        let lowest = self
            .map
            .brushes
            .iter()
            .map(|brush| brush.bounds.mins.z)
            .fold(f32::INFINITY, |lowest, z| lowest.min(z));
        lowest.is_finite() && origin.z < lowest - Self::OUT_OF_WORLD_MARGIN
    }

    /// Construct the world from map data that is already parsed. Used by
    /// [`Self::from_loader`] — the staged [`MapLoader`] owns the parsing — and
    /// mirrored by the same shape of input in test code.
    fn from_map(name: &str, map: MapData, loaded_from: String) -> World {
        let mut collision = CollisionWorld::new();
        collision.set_brushes(map.brushes.clone());
        let lights = map_lights(&map);
        let spawn = map.spawn;
        let (entities, npcs, entities_from) = load_entities(name);
        let mut world = World {
            name: name.to_string(),
            map,
            loaded_from,
            collision,
            lights,
            entities,
            npcs,
            weapon: Some(Weapon::new(WeaponSpec::PISTOL)),
            entities_from,
            used_last_tick: false,
            health: MAX_HEALTH,
            god: false,
            noclip: false,
            npc_colliders: Vec::new(),
            npc_moved: Vec::new(),
        };
        world.entities.publish(&mut world.collision, None);
        world.publish_npcs();
        world.npcs.wander(&world.collision);
        if !world.collision.spawn_has_ground(spawn, Hull::player_stand()) {
            commands::say_error(format!(
                "{}: the spawn at {spawn:?} has nothing under it, and the player will fall",
                name
            ));
        }
        world
    }

    /// Build a world from a [`MapLoader`] that has finished parsing.
    fn from_loader(loader: &MapLoader) -> Option<World> {
        let map = loader.map_data()?.clone();
        let name = match loader.stage.clone() {
            LoadStage::Ready => loader
                .source
                .as_ref()
                .and_then(|s| s.path())
                .and_then(|p| p.file_stem())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "unknown".to_string()),
            _ => return None,
        };
        let loaded_from = loader
            .source
            .as_ref()
            .map(|s| s.describe())
            .unwrap_or_else(|| "unknown".to_string());
        Some(Self::from_map(&name, map, loaded_from))
    }

    fn empty() -> World {
        World {
            name: String::new(),
            map: MapData::empty(),
            loaded_from: "nowhere".to_string(),
            collision: CollisionWorld::new(),
            lights: Vec::new(),
            entities: Entities::default(),
            npcs: Npcs::default(),
            weapon: None,
            entities_from: String::new(),
            used_last_tick: false,
            health: MAX_HEALTH,
            god: false,
            noclip: false,
            npc_colliders: Vec::new(),
            npc_moved: Vec::new(),
        }
    }

    fn tick_weapon(
        &mut self,
        cmd: &UserCmd,
        state: &MoveState,
        angles: &QAngle,
        tick: u32,
        previous_attack: &mut Buttons,
    ) {
        let Some(mut weapon) = self.weapon.take() else {
            return;
        };
        let eye = state.origin + Vec3::new(0.0, 0.0, CAMERA_EYE_HEIGHT);
        let trigger = Trigger::new(
            tick,
            cmd.buttons,
            *previous_attack,
            cmd.is_set(Buttons::IN_RELOAD),
            state.speed(),
        );
        if let Some(shot) = weapon.try_fire(&trigger, eye, *angles) {
            let shot = self.fire(shot);
            let _ = shot;
            weapon.apply_recoil();
        }
        weapon.tick(trigger.held);
        self.weapon = Some(weapon);
    }

    fn weapon_status(&self) -> String {
        match &self.weapon {
            None => "bare hands".to_string(),
            Some(weapon) => {
                let (clip, reserve) = weapon.ammo();
                let ammo = if clip == 0 && reserve == 0 {
                    String::new()
                } else {
                    format!(" {clip}/{reserve}")
                };
                let reloading = match weapon.reloading() {
                    Some(ticks_left) => {
                        format!(" (reloading, {:.1}s)", ticks_left as f32 / 66.0)
                    }
                    None => String::new(),
                };
                format!("{}{ammo}{reloading}", weapon.name())
            }
        }
    }

    fn publish_npcs(&mut self) {
        self.npcs.colliders_into(&mut self.npc_colliders);
        self.collision.set_dynamic_brushes(&self.npc_colliders);
    }

    fn fire(&mut self, shot: Shot) -> Shot {
        let wall = self.collision.trace_line(
            shot.origin,
            shot.origin + shot.direction * shot.distance,
        );
        let wall_distance = if wall.hit() {
            (wall.endpos - shot.origin).length()
        } else {
            shot.distance
        };

        let victim = self.npcs.trace(
            shot.origin,
            shot.direction,
            shot.distance,
            Some(wall_distance),
        );
        let Some((id, distance)) = victim else {
            commands::say_ok(format!(
                "{} hit the wall at {wall_distance:.0}",
                shot.weapon
            ));
            return shot;
        };

        let damage = self
            .weapon
            .as_ref()
            .map(|weapon| weapon.damage_at(distance))
            .unwrap_or(shot.damage);
        if let Some(npc) = self.npcs.people.iter_mut().find(|npc| npc.id == id) {
            npc.look_at(shot.origin);
        }
        let killed = self.npcs.damage(id, damage);
        self.publish_npcs();
        if killed {
            commands::say_ok(format!("{}: killed somebody at {distance:.0}", shot.weapon));
        } else {
            commands::say_ok(format!("{}: hit somebody at {distance:.0}", shot.weapon));
        }
        shot
    }

    fn simulate(&mut self, state: &mut MoveState, cmd: &UserCmd, dt: f32, config: &MoveConfig) {
        let was_airborne = !state.on_ground;
        let fall_speed = -state.velocity.z;
        player_move(&self.collision, state, cmd, dt, config);
        if !self.noclip && was_airborne && state.on_ground && fall_speed > FALL_SAFE_SPEED {
            let damage = (fall_speed - FALL_SAFE_SPEED) * FALL_DAMAGE_PER_SPEED;
            commands::say_error(format!("hard landing: -{:.0}", damage));
            self.hurt_player(damage, state);
        }

        if self.out_of_world(state.origin) {
            let spawn = self.map.spawn;
            let (safe, _) = self.collision.find_safe_position(spawn, state.hull);
            state.origin = safe;
            state.velocity = Vec3::ZERO;
            commands::say_error("you fell out of the level; back at the start");
            return;
        }

        let moved = self.entities.tick(&mut self.collision, dt);
        let bitten = self.npcs.hunt(state.origin, dt);
        self.npcs
            .tick(&self.collision, dt, WALK_SPEED, &mut self.npc_moved);
        if !self.npc_moved.is_empty() {
            self.publish_npcs();
        }
        if bitten > 0.0 {
            self.hurt_player(bitten, state);
        }

        for event in self.entities.touch_player(state.origin, state.hull, dt) {
            match event {
                TriggerEvent::Teleport { to } => {
                    let (safe, _) = self.collision.find_safe_position(to, state.hull);
                    state.origin = safe;
                    state.velocity = Vec3::ZERO;
                }
                TriggerEvent::Hurt { per_second } => {
                    self.hurt_player(per_second * dt, state);
                }
                TriggerEvent::Fired { .. } => {}
            }
        }

        let used_now = cmd.is_set(Buttons::IN_USE);
        if used_now && !self.used_last_tick {
            let forward = forward_from(state.view_angles);
            self.entities.use_in_front(
                &self.collision,
                state.eye_position(),
                forward,
                96.0,
            );
        }
        self.used_last_tick = used_now;

        for (_, to) in self.entities.take_escapes() {
            state.origin = to;
        }
        let _ = moved;
    }

    /// Take health off the player. Does nothing in god mode; at zero the player
    /// dies and starts again at the spawn.
    fn hurt_player(&mut self, amount: f32, state: &mut MoveState) {
        if self.god || amount <= 0.0 {
            return;
        }
        self.health = (self.health - amount).max(0.0);
        if self.health <= 0.0 {
            self.respawn(state, "you died; back at the start");
        }
    }

    fn respawn(&mut self, state: &mut MoveState, message: &str) {
        let spawn = self.map.spawn;
        let (safe, _) = self.collision.find_safe_position(spawn, state.hull);
        state.origin = safe;
        state.velocity = Vec3::ZERO;
        self.health = MAX_HEALTH;
        commands::say_ok(message);
    }

    /// Apply one console request to the running game.
    fn handle_request(&mut self, request: Request, state: &mut MoveState, angles: &QAngle) {
        match request {
            Request::SpawnNpc { count } => {
                let forward = forward_from(*angles);
                let flat = Vec3::new(forward.x, forward.y, 0.0);
                let flat = if flat.length() > 1e-3 {
                    flat / flat.length()
                } else {
                    Vec3::new(1.0, 0.0, 0.0)
                };
                let right = Vec3::new(flat.y, -flat.x, 0.0);
                let yaw = (-flat.y).atan2(-flat.x).to_degrees();
                let hull = Npc::new(engine::core::types::EntityId(0), Vec3::ZERO, 0.0).hull();
                for index in 0..count {
                    let spread = index as f32 - (count as f32 - 1.0) * 0.5;
                    let wanted = state.origin + flat * 160.0 + right * (spread * 48.0);
                    let (at, _) = self.collision.find_safe_position(wanted, hull);
                    self.npcs.spawn_hostile(at, yaw);
                }
                self.publish_npcs();
                commands::say_ok(format!("spawned {count} hostile; {} standing", self.npcs.alive()));
            }
            Request::Give { weapon } => match WeaponSpec::by_name(&weapon) {
                Some(spec) => {
                    self.weapon = Some(Weapon::new(spec));
                    commands::say_ok(format!("you now hold the {}", spec.name));
                }
                None => {
                    let names: Vec<&str> = WeaponSpec::ALL.iter().map(|spec| spec.name).collect();
                    commands::say_error(format!(
                        "no weapon called \"{weapon}\"; try: {}",
                        names.join(", ")
                    ));
                }
            },
            Request::God(flag) => {
                self.god = flag.unwrap_or(!self.god);
                commands::say_ok(format!("god mode {}", if self.god { "on" } else { "off" }));
            }
            Request::Noclip(flag) => {
                self.noclip = flag.unwrap_or(!self.noclip);
                if !self.noclip {
                    state.velocity = Vec3::ZERO;
                    let (safe, _) = self.collision.find_safe_position(state.origin, state.hull);
                    state.origin = safe;
                }
                commands::say_ok(format!("noclip {}", if self.noclip { "on" } else { "off" }));
            }
            Request::Kill => self.respawn(state, "you killed yourself; back at the start"),
            Request::Heal(amount) => {
                self.health = (self.health + amount).min(MAX_HEALTH);
                commands::say_ok(format!("health {:.0}", self.health));
            }
            Request::Hurt(amount) => {
                if self.god {
                    commands::say_error("god mode is on; nothing happened");
                } else {
                    self.hurt_player(amount, state);
                    commands::say_ok(format!("health {:.0}", self.health));
                }
            }
        }
    }

    /// The vitals line the HUD shows: health, weapon, and any cheat that is on.
    fn vitals(&self) -> String {
        let mut line = format!("HP {}  {}", self.health.ceil() as i32, self.weapon_status());
        if self.god {
            line.push_str("  GOD");
        }
        if self.noclip {
            line.push_str("  NOCLIP");
        }
        line
    }

    fn summary(&self) -> String {
        let mut line = format!(
            "map {}: {} brushes, {} lights, from {}",
            self.name,
            self.map.brushes.len(),
            self.map.lights.len(),
            self.loaded_from
        );
        if self.map.sun.is_some() {
            line.push_str(&format!(
                ", {} people, sun from the map",
                self.npcs.people.len()
            ));
        } else if !self.npcs.people.is_empty() {
            line.push_str(&format!(", {} people", self.npcs.people.len()));
        }
        line
    }

    fn sun(&self, fallback: engine::physics::map::SunSettings) -> engine::physics::map::SunSettings {
        self.map.sun_or_default(fallback)
    }

    fn entity_summary(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.entities.is_empty() {
            if self.entities_from.is_empty() {
                lines.push("no entity file beside this map: nothing moves".to_string());
            }
            return lines;
        }
        let notes = self.entities.notes.join(", ");
        lines.push(format!(
            "{} entit{} from {}: {notes}",
            self.entities.len(),
            if self.entities.len() == 1 { "y" } else { "ies" },
            self.entities_from
        ));
        lines
    }

    fn mesh(&self) -> engine::render::Mesh {
        let mut mesh = build_map_mesh(&self.map);
        for person in self.npcs.meshes() {
            mesh.append(&person);
        }
        mesh
    }

    fn tree_summary(&self) -> String {
        format!(
            "collision tree: {} nodes, {} leaves, {}",
            self.collision.bsp().node_count(),
            self.collision.bsp().leaf_count(),
            if self.collision.uses_bsp() { "bsp" } else { "grid" }
        )
    }
}

fn load_entities(name: &str) -> (Entities, Npcs, String) {
    let Some(path) = mapfile::text_source(name) else {
        return (Entities::default(), Npcs::default(), String::new());
    };
    let is_vmf = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("vmf"));
    if !is_vmf {
        return (Entities::default(), Npcs::default(), String::new());
    }
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            commands::say_error(format!("{}: {error}", path.display()));
            return (Entities::default(), Npcs::default(), String::new());
        }
    };
    let file = match engine::physics::vmf::parse(&text) {
        Ok(file) => file,
        Err(error) => {
            commands::say_error(format!("{}: {error}", path.display()));
            return (Entities::default(), Npcs::default(), String::new());
        }
    };
    let entities = Entities::from_file(&file);
    let npcs = Npcs::from_file(&file.entities);
    let from = path.display().to_string();
    (entities, npcs, from)
}

fn forward_from(angles: QAngle) -> Vec3 {
    let (yaw, pitch) = (angles.yaw.to_radians(), angles.pitch.to_radians());
    let flat = pitch.cos();
    Vec3::new(yaw.cos() * flat, yaw.sin() * flat, -pitch.sin())
}

trait Context<T> {
    fn context(self, what: &str) -> Result<T, String>;
}

impl<T, E: std::fmt::Display> Context<T> for Result<T, E> {
    fn context(self, what: &str) -> Result<T, String> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

static QUIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn request_quit() {
    QUIT.store(true, std::sync::atomic::Ordering::SeqCst);
}

pub fn take_quit() -> bool {
    QUIT.swap(false, std::sync::atomic::Ordering::SeqCst)
}

fn register_launcher_commands() {
    cvar::register_command(
        "map",
        "Loads a map by name, e.g. map test_hall. With no name it lists what was found.",
        cvar::CVarFlags::NONE,
        |_, args| {
            let name = args.trim();
            if name.is_empty() {
                let available = mapfile::available();
                say_and_print(format!("{} map(s) found:", available.len()));
                for (name, format) in &available {
                    say_and_print(format!("  {name} ({format})"));
                }
                say_and_print("looked in:");
                for directory in mapfile::searched_directories() {
                    say_and_print(format!("  {directory}"));
                }
                return;
            }
            map_request::request(name);
        },
    );

    cvar::register_command(
        "spawn",
        "Spawns hostile people in front of you: spawn npc [count]",
        cvar::CVarFlags::NONE,
        |_, args| match sandbox::parse_spawn(args) {
            Ok(SpawnKind::Npc(count)) => sandbox::push(Request::SpawnNpc { count }),
            Err(error) => commands::say_error(error),
        },
    );

    cvar::register_command(
        "give",
        "Swaps your weapon: give knife, pistol, revolver, smg or rifle",
        cvar::CVarFlags::NONE,
        |_, args| {
            let name = args.trim();
            if name.is_empty() {
                let names: Vec<&str> = WeaponSpec::ALL.iter().map(|spec| spec.name).collect();
                commands::say_ok(format!("weapons: {}", names.join(", ")));
            } else {
                sandbox::push(Request::Give { weapon: name.to_string() });
            }
        },
    );

    cvar::register_command(
        "god",
        "Makes you invulnerable: god, god on or god off",
        cvar::CVarFlags::NONE,
        |_, args| match sandbox::parse_toggle(args) {
            Ok(flag) => sandbox::push(Request::God(flag)),
            Err(error) => commands::say_error(error),
        },
    );

    cvar::register_command(
        "noclip",
        "Flies through walls: noclip, noclip on or noclip off. Space rises, Ctrl descends",
        cvar::CVarFlags::NONE,
        |_, args| match sandbox::parse_toggle(args) {
            Ok(flag) => sandbox::push(Request::Noclip(flag)),
            Err(error) => commands::say_error(error),
        },
    );

    cvar::register_command(
        "kill",
        "Kills you, which sends you back to the spawn",
        cvar::CVarFlags::NONE,
        |_, _| sandbox::push(Request::Kill),
    );

    cvar::register_command(
        "heal",
        "Restores health: heal [amount], 100 by default",
        cvar::CVarFlags::NONE,
        |_, args| match sandbox::parse_amount(args, 100.0) {
            Ok(amount) => sandbox::push(Request::Heal(amount)),
            Err(error) => commands::say_error(error),
        },
    );

    cvar::register_command(
        "hurt",
        "Damages you: hurt [amount], 25 by default",
        cvar::CVarFlags::NONE,
        |_, args| match sandbox::parse_amount(args, 25.0) {
            Ok(amount) => sandbox::push(Request::Hurt(amount)),
            Err(error) => commands::say_error(error),
        },
    );

    cvar::register_command(
        "quit",
        "Leaves the game.",
        cvar::CVarFlags::NONE,
        |_, _| {
            commands::say_ok("leaving");
            request_quit();
        },
    );

    cvar::register_command(
        "map_compile",
        "Compiles a .map into a .bsp beside it.",
        cvar::CVarFlags::NONE,
        |_, args| {
            let name = args.trim();
            if name.is_empty() {
                commands::say_error("map_compile needs a name");
                return;
            }
            match engine::physics::mapfile::compile(name) {
                Ok(path) => commands::say_ok(format!("wrote {}", path.display())),
                Err(error) => commands::say_error(format!("map_compile: {error}")),
            }
        },
    );

    cvar::register_command(
        "entity_list",
        "Lists the entities in the loaded map.",
        cvar::CVarFlags::NONE,
        |_, args| {
            let Some(map) = map_request::loaded() else {
                commands::say_error("entity_list: no map is loaded");
                return;
            };
            let (entities, npcs, from) = load_entities(&map);
            if entities.is_empty() && npcs.people.is_empty() {
                let line = if from.is_empty() {
                    format!("{map}: no entity file beside this map, so nothing moves")
                } else {
                    format!("{from}: no entities in this file")
                };
                say_and_print(line);
                return;
            }
            if !from.is_empty() {
                say_and_print(format!(
                    "{from}: {} entit{}, {} people",
                    entities.len(),
                    if entities.len() == 1 { "y" } else { "ies" },
                    npcs.people.len()
                ));
            }
            let wanted: Option<u16> = args.trim().parse::<u16>().ok();
            for line in entities.listing() {
                let id = line
                    .split_whitespace()
                    .next()
                    .and_then(|word| word.parse::<u16>().ok());
                if wanted.is_some() && id != wanted {
                    continue;
                }
                say_and_print(line);
            }
            for line in npcs.describe() {
                say_and_print(line);
            }
            for note in &entities.notes {
                say_and_print(format!("  {note}"));
            }
        },
    );

    cvar::register_command(
        "map_current",
        "Names the map that is loaded.",
        cvar::CVarFlags::NONE,
        |_, _| match map_request::loaded() {
            Some(name) => commands::say_ok(name),
            None => commands::say_ok("none"),
        },
    );
}

fn say_and_print(text: impl Into<String>) {
    let text = text.into();
    commands::say_ok(text.clone());
    eprintln!("{text}");
}

/// Load an optional subsystem DLL and hand back the module.
///
/// A missing file is reported by [`loader::discover_modules`] already, so this
/// stays quiet in that case and only speaks up when a file exists but cannot be
/// loaded or has no interface symbol.
fn load_subsystem(file: &str, version_symbol: &str) -> Option<loader::Module> {
    let path = loader::find_module(file)?;
    match loader::load_module(&path.to_string_lossy(), version_symbol) {
        Ok(module) => Some(module),
        Err(error) => {
            println!("{file}: {error}");
            None
        }
    }
}

/// Read a UTF-8 string a module wrote into a caller-owned buffer.
///
/// Every text export has the same `(out, capacity) -> length` shape, so one
/// helper covers the backend name, adapter name and error text.
fn module_text(module: &loader::Module, symbol: &str) -> String {
    let mut out = [0u8; 256];
    // SAFETY: the symbol is exported with the `(u8*, u32) -> u32` signature the
    // launcher declares, and `out` is a writable 256-byte buffer.
    let written = unsafe {
        match loader::resolve::<unsafe extern "C" fn(*mut u8, u32) -> u32>(module, symbol) {
            Ok(read) => read(out.as_mut_ptr(), out.len() as u32),
            Err(_) => return String::new(),
        }
    };
    let length = (written as usize).min(out.len());
    String::from_utf8_lossy(&out[..length]).into_owned()
}

fn call_i32(module: &loader::Module, symbol: &str) -> Result<i32, String> {
    // SAFETY: the symbol in each module named `*_self_test` is `extern "C" fn() -> i32`.
    let function = unsafe { loader::resolve::<unsafe extern "C" fn() -> i32>(module, symbol) }?;
    // SAFETY: resolved above as a function of exactly this signature.
    Ok(unsafe { function() })
}

fn call_f32(module: &loader::Module, symbol: &str) -> Result<f32, String> {
    // SAFETY: the callers name `physics_last_resting_height`, which is `fn() -> f32`.
    let function = unsafe { loader::resolve::<unsafe extern "C" fn() -> f32>(module, symbol) }?;
    // SAFETY: resolved above as a function of exactly this signature.
    Ok(unsafe { function() })
}

fn call_u32(module: &loader::Module, symbol: &str) -> Result<u32, String> {
    // SAFETY: the callers name unsigned integer accessors such as `render_feature_level`.
    let function = unsafe { loader::resolve::<unsafe extern "C" fn() -> u32>(module, symbol) }?;
    // SAFETY: resolved above as a function of exactly this signature.
    Ok(unsafe { function() })
}

/// Run the physics module's falling-box check and report what it measured.
///
/// This is what makes the Jolt link real: the DLL creating a world and stepping
/// a body proves the native library is present, in the right bitness, and
/// solving. A broken build is a console line here instead of a crash later.
fn report_physics() {
    let Some(module) = load_subsystem("physics.dll", "physics_interface_version") else {
        return;
    };
    let backend = module_text(&module, "physics_backend_name");
    match call_i32(&module, "physics_self_test") {
        Ok(0) => {
            let height = call_f32(&module, "physics_last_resting_height").unwrap_or(f32::NAN);
            println!("physics.dll: {backend}, self-test ok (box rested at y = {height:.3})");
        }
        Ok(code) => {
            let reason = module_text(&module, "physics_last_error");
            println!("physics.dll: {backend}, self-test failed ({code}): {reason}");
        }
        Err(error) => println!("physics.dll: {error}"),
    }
}

/// Create a D3D11 device through the render module and name the adapter.
///
/// The engine's own renderer still draws the game; this call proves the separate
/// backend is loadable and that the machine has a usable device.
fn report_render() {
    let Some(module) = load_subsystem("render.dll", "render_interface_version") else {
        return;
    };
    let backend = module_text(&module, "render_backend_name");
    match call_i32(&module, "render_self_test") {
        Ok(0) => {
            let adapter = module_text(&module, "render_adapter_name");
            let level = call_u32(&module, "render_feature_level").unwrap_or(0);
            let warp = call_u32(&module, "render_uses_warp").unwrap_or(0) != 0;
            let mode = if warp { "WARP" } else { "hardware" };
            println!(
                "render.dll: {backend} on {adapter} ({mode}), feature level {}.{}",
                level >> 12,
                (level >> 8) & 0xf
            );
        }
        Ok(code) => {
            let reason = module_text(&module, "render_last_error");
            println!("render.dll: {backend}, self-test failed ({code}): {reason}");
        }
        Err(error) => println!("render.dll: {error}"),
    }
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let options = launch::parse(&args);
    launch::set_level(options.dev_level);
    // Pick the mod directory before anything looks for a map or a material. The
    // modules share this engine, so one call here covers the whole process.
    engine::core::gameinfo::set_active_game(options.game.clone());

    let console = Arc::new(Mutex::new(Console::new()));
    commands::attach(console.clone());
    commands::register_builtins();
    if options.dev_level.allows_cheats() {
        launch::mark_dev_session();
        launch::enable_cheats();
    }
    {
        let mut c = console.lock().unwrap();
        let banner = format!(
            "Real Engine {} - Z up, left handed",
            cvar::cvar_string("engine_version").unwrap_or_default()
        );
        eprintln!("{banner}");
        c.echo(banner);
        c.echo("Press ` for the console, ESC for the menu, F11 for fullscreen, F2 to quit");
        if options.dev_level.allows_cheats() {
            c.echo(format!("-dev session ({:?}), sv_cheats on", options.dev_level));
        }
        for flag in &options.unknown {
            c.error(format!("Unknown option \"{flag}\""));
        }
        if !options.name.is_empty() {
            c.echo(format!("name: {}", options.name));
        }
    }

    let mut window = Window::new("Real Engine", options.width, options.height)
        .context("creating the window")?;
    // `-fullscreen` used to be parsed and then never applied: the game opened
    // windowed no matter what the command line said. It is a borderless mode,
    // not an exclusive one, so the swap chain never has to be recreated.
    if options.fullscreen {
        window.set_fullscreen(true);
    }
    let (mut width, mut height) = window.client_size();
    let mut renderer = Renderer::new(window.hwnd(), width, height)
        .context("creating the D3D11 renderer")?;

    for report in loader::discover_modules() {
        println!("{report}");
    }
    client_link::register_commands();
    register_launcher_commands();

    if let Some(path) = loader::find_module("client.dll") {
        match loader::load_module(&path.to_string_lossy(), "client_interface_version") {
            Ok(module) => match unsafe {
                loader::resolve::<unsafe extern "C" fn() -> f32>(&module, "client_tickrate")
            } {
                Ok(tickrate) => println!("client.dll tickrate: {}", unsafe { tickrate() }),
                Err(error) => println!("client.dll: {error}"),
            },
            Err(error) => println!("client.dll: {error}"),
        }
    }

    // The two subsystem DLLs report themselves with a real self test rather than
    // a version string: physics drops a box onto a floor through Jolt, and render
    // creates a D3D11 device. Both are optional, so a failure is printed and the
    // engine's built-in solver and renderer carry on.
    report_physics();
    report_render();

    let maps = mapfile::available();
    if maps.is_empty() {
        eprintln!(
            "no maps found in {}",
            mapfile::searched_directories().join(", ")
        );
    }
    let mut map_buffer = Vec::new();
    for (name, _) in &maps {
        map_buffer.extend_from_slice(name.as_bytes());
        map_buffer.push(0);
    }
    let map_count = maps.len() as u32;
    client_link::menu_open_main();
    client_link::menu_set_maps(&map_buffer, map_count);

    let requested = requested_map_name(&options.startup_commands);
    if requested != "demo" {
        for index in 0..client_link::menu_map_count() {
            let mut out = [0u8; 256];
            let written = client_link::menu_map_name(index, &mut out);
            if written == 0 {
                continue;
            }
            let name = std::str::from_utf8(&out[..written as usize]).unwrap_or("");
            if name == requested && client_link::menu_choose_map(index) != 0 {
                console.lock().unwrap().echo(format!(
                    "+map {requested}: chosen in the menu, press Play to load it"
                ));
                break;
            }
        }
    }

    let mut world = World::empty();
    renderer
        .upload_mesh(&world.mesh())
        .context("uploading the empty world mesh")?;
    renderer.set_sun(DEFAULT_SUN);
    map_request::set_loaded("menu");

    let mut phase = Phase::Menu;
    let mut state = MoveState::standing(world.map.spawn);

    // The staged loader. Its job is to show the download and parsing of a map
    // while the client and the renderer keep drawing; when it is ready the
    // world is swapped in and the game leaves the menu.
    let mut map_loader: Option<MapLoader> = None;
    let mut current_map_name = String::new();

    // `+connect` on the command line connects immediately with the chosen name.
    // Parsing it here rather than through the console keeps the `+cmd` ordering
    // out of the network's way: the client has to be connecting before the
    // first map is loaded, or the loading screen never sees the download.
    if let Some(addr) = requested_connect(&options.startup_commands) {
        client_link::connect_with_name(&addr, &options.name);
    }

    let mut config = MoveConfig::default();
    let mut clock = TickClock::new(TICKRATE);
    let mut sequence = 0u32;
    let mut previous = Instant::now();
    let view = ConsoleView::default();
    let mut batch = TextBatch::default();
    let mut blink = 0.0f32;
    let mut fps = 0.0f32;
    let mut fps_frames = 0u32;
    let mut fps_elapsed = 0.0f32;
    let mut lock: Option<CursorLock> = None;
    let mut weather = engine::render::Weather::default();
    let mut level_time = 0.0f32;
    let mut rain_volume = 0.0f32;
    // Kept across frames: a weapon counts its fire interval in ticks and tells a
    // fresh click from a held button by the previous tick's buttons. Both used to
    // be declared inside the frame loop and so were reset on every frame.
    let mut weapon_tick: u32 = 0;
    let mut previous_attack = Buttons::default();

    let mut audio = engine::platform::SoundSystem::open();
    if audio.is_none() {
        eprintln!("no audio device: running silently");
    }
    let mut sounds = engine::platform::SoundLibrary::new();
    if let Some(device) = audio.as_mut() {
        if let Some(rain) = sounds.get(engine::platform::SoundId::Rain) {
            device.play(rain, 0.0);
        }
    }

    window.wait_message();

    for command in &options.startup_commands {
        if command.trim_start().starts_with("map ") {
            continue;
        }
        if command.trim_start().starts_with("connect ") {
            // Handled above, with the name. Running it here would connect a
            // second client with no name.
            continue;
        }
        commands::run_line(command);
    }

    let autoexec = {
        let mut sys = cvar::cvars().lock().unwrap();
        engine::core::cfg::run_autoexec_in(&mut sys)
    };
    match autoexec {
        Some(outcome) if outcome.ran > 0 => console
            .lock()
            .unwrap()
            .echo(format!("autoexec.cfg: ran {} line(s)", outcome.ran)),
        Some(_) => {}
        None => {}
    }

    loop {
        // Do not drain the event snapshot here: resize/focus events raised by
        // SetWindowPos during a fullscreen transition must survive until the
        // normal event handling near the end of this frame.
        if window.events().quit || take_quit() {
            break;
        }

        // ---------- stage the map loader ----------
        //
        // Two things can start a load. A `map` console command asks for one by
        // name, and a `net_map` state of `Ready` means the client has finished
        // downloading the server's map and it is now on disk. Both go through
        // the same [`MapLoader`], so the loading screen looks the same.
        let start_load = map_loader.is_none() && phase != Phase::Playing && {
            if let Some(name) = map_request::take() {
                current_map_name = name.clone();
                let mut loader = MapLoader::new();
                loader.begin(&name);
                map_loader = Some(loader);
                true
            } else if client_link::map_state() == client_link::MAP_READY {
                let name = client_link::map_state_name();
                if !name.is_empty() {
                    current_map_name = name.clone();
                    let mut loader = MapLoader::new();
                    loader.begin(&name);
                    map_loader = Some(loader);
                    true
                } else {
                    false
                }
            } else {
                false
            }
        };
        let _ = start_load;

        if let Some(loader) = map_loader.as_mut() {
            if phase == Phase::Menu {
                phase = Phase::Loading;
                client_link::menu_close();
            }
            loader.step(&mut renderer);
            if loader.is_ready() {
                if let Some(loaded) = World::from_loader(loader) {
                    match renderer.upload_mesh(&loaded.mesh()) {
                        Ok(()) => {
                            let spawn = loaded.map.spawn;
                            let summary = loaded.summary();
                            let tree = loaded.tree_summary();
                            map_request::set_loaded(&loaded.name.clone());
                            renderer.set_sun(loaded.sun(DEFAULT_SUN));
                            world = loaded;
                            state = MoveState::standing(spawn);
                            phase = Phase::Playing;
                            level_time = 0.0;
                            console.lock().unwrap().echo(summary);
                            console.lock().unwrap().echo(tree);
                            for line in world.entity_summary() {
                                console.lock().unwrap().echo(line);
                            }
                        }
                        Err(error) => {
                            commands::say_error(format!("map {current_map_name}: {error}"));
                        }
                    }
                }
                map_loader = None;
            }
        }

        let now = Instant::now();
        let raw_elapsed = (now - previous).as_secs_f32();
        previous = now;

        let settings = commands::settings();
        window.set_sensitivity(settings.sensitivity / 100.0);
        config.gravity = settings.gravity;
        config.max_speed = settings.max_speed;
        config.noclip = world.noclip && phase == Phase::Playing;
        let dt = (1.0 / TICKRATE) * settings.timescale;
        let ticks = clock.advance(raw_elapsed * settings.timescale);

        let pressed = window.take_typed_keys();
        let mut submit: Option<String> = None;
        let mut menu_command = client_link::MENU_NONE;
        {
            let mut c = console.lock().unwrap();
            let mut quit = false;
            for key in &pressed {
                let was_open = c.is_open();
                let action = c.handle_key(key.as_console_key(), cvar::matching_names);
                match action {
                    ConsoleAction::Submit => {
                        // Enter has already cleared the input row, so the line comes
                        // from the console's own hand-off and not from `take_input`.
                        // Keep reading the remaining keys of this frame instead of
                        // dropping them.
                        if let Some(line) = c.take_submitted() {
                            if submit.is_none() {
                                submit = Some(line);
                            }
                        }
                    }
                    ConsoleAction::Toggle => {
                        // Escape with the console open only closes the console.
                        if key.virtual_key == 0x1b && was_open {
                            continue;
                        }
                        if key.virtual_key != 0x1b {
                            if c.is_open() && client_link::menu_is_open() {
                                client_link::menu_close();
                            }
                            continue;
                        }
                        if c.is_open() {
                            c.toggle();
                        }
                        if !client_link::menu_is_open() {
                            if phase == Phase::Playing {
                                client_link::menu_open_pause();
                            } else {
                                client_link::menu_open_main();
                            }
                        } else {
                            match client_link::menu_screen() {
                                client_link::SCREEN_MAPS | client_link::SCREEN_SETTINGS => {
                                    let _ = client_link::menu_back();
                                }
                                client_link::SCREEN_PAUSE | client_link::SCREEN_MAIN => {
                                    client_link::menu_close()
                                }
                                _ => client_link::menu_close(),
                            }
                        }
                    }
                    ConsoleAction::Ignored | ConsoleAction::Redraw => {}
                }
                if key.virtual_key == 0x71 {
                    quit = true;
                }
            }
            if quit {
                break;
            }
            let screen = Rect::new(0, 0, width, height);
            c.set_wrapped_width(view.input_columns(screen));
            c.set_visible_lines(CONSOLE_LINES);
        }
        if let Some(line) = submit {
            commands::run_line(&line);
        }

        let console_open = console.lock().unwrap().is_open();
        let paused = phase != Phase::Playing || console_open || client_link::menu_is_open();

        if client_link::menu_is_open() && !console_open {
            let mut sys = cvar::cvars().lock().unwrap();
            for key in &pressed {
                let outcome = client_link::menu_key(key.virtual_key, &mut sys);
                if outcome != client_link::MENU_NONE {
                    menu_command = outcome;
                }
            }
        }

        match menu_command {
            client_link::MENU_RESUME => client_link::menu_close(),
            client_link::MENU_QUIT => break,
            client_link::MENU_OPEN_CONSOLE => {
                client_link::menu_close();
                console.lock().unwrap().toggle();
            }
            client_link::MENU_PLAY => {
                let mut chosen = [0u8; 256];
                let written = client_link::menu_chosen_map(&mut chosen);
                if written == 0 {
                    commands::say_error("no map chosen: pick one from the Maps page");
                } else {
                    let name =
                        std::str::from_utf8(&chosen[..written as usize]).unwrap_or("");
                    let mut loader = MapLoader::new();
                    loader.begin(name);
                    current_map_name = name.to_string();
                    map_loader = Some(loader);
                    phase = Phase::Loading;
                    client_link::menu_close();
                }
            }
            client_link::MENU_CHOSE_MAP => {
                let mut chosen = [0u8; 256];
                let written = client_link::menu_chosen_map(&mut chosen);
                if written > 0 {
                    console.lock().unwrap().echo(format!(
                        "map chosen: {}",
                        std::str::from_utf8(&chosen[..written as usize]).unwrap_or("?")
                    ));
                }
            }
            _ => {}
        }

        let want_grab = settings.grab_cursor && !paused;
        if want_grab && lock.is_none() {
            lock = CursorLock::acquire(window.hwnd());
        } else if !want_grab {
            if let Some(mut held) = lock.take() {
                held.release();
            }
        }
        if let Some(active) = lock.as_mut() {
            let (dx, dy) = active.poll();
            if dx != 0 || dy != 0 {
                window.add_mouse_delta(dx as f32, dy as f32);
            }
        }

        let input = window.pump();
        let angles = input.keyboard_look(if paused { 0.0 } else { dt });
        if settings.show_input && clock.frames().is_multiple_of(30) {
            eprintln!(
                "frame {} locked={} angles={angles:?} sens={:.4} deg/px",
                clock.frames(),
                lock.is_some(),
                settings.sensitivity / 100.0,
            );
        }

        if phase == Phase::Playing {
            for request in sandbox::drain() {
                world.handle_request(request, &mut state, &angles);
            }
        } else if !sandbox::drain().is_empty() {
            commands::say_error("load a map first; these commands need a running game");
        }

        if !paused {
            for _ in 0..ticks {
                sequence = sequence.wrapping_add(1);
                let cmd = input.build_cmd(sequence);
                client_link::frame(&cmd.as_floats(), dt);
                world.simulate(&mut state, &cmd, dt, &config);
                world.tick_weapon(
                    &cmd,
                    &state,
                    &angles,
                    weapon_tick,
                    &mut previous_attack,
                );
                weapon_tick = weapon_tick.wrapping_add(1);
                previous_attack = cmd.buttons;
            }
        }

        let events = window.take_events();
        if events.quit {
            break;
        }
        if events.toggle_fullscreen {
            window.toggle_fullscreen();
            let (w, h) = window.client_size();
            renderer
                .resize(w, h)
                .context("resizing the swap chain for fullscreen")?;
            // The local dimensions also drive HUD placement and overlay clips;
            // updating only the renderer leaves those at the old window size.
            width = w;
            height = h;
        }
        if events.deactivated {
            if let Some(mut held) = lock.take() {
                held.release();
            }
        }
        if events.resized {
            let (w, h) = window.client_size();
            renderer.resize(w, h).context("resizing the swap chain")?;
            if let Some(held) = lock.as_mut() {
                held.recentre();
            }
            width = w;
            height = h;
        }

        let camera = Camera {
            eye: state.origin + Vec3::new(0.0, 0.0, CAMERA_EYE_HEIGHT),
            angles,
            fov: settings.fov,
            ..Camera::default()
        };

        let active_lights: &[Light] = if settings.lights { &world.lights } else { &[] };
        weather.rain = settings.rain;
        weather.exposure = settings.exposure;
        weather.textures = settings.textures;
        weather.time = level_time;
        weather.sun = world.sun(DEFAULT_SUN);
        level_time += dt;

        if let (Some(device), true) = (audio.as_mut(), clock.frames().is_multiple_of(8)) {
            let open = state.on_ground || settings.rain < 0.05;
            let volume = engine::platform::SoundLibrary::rain_volume(settings.rain)
                * settings.volume
                * if open { 1.0 } else { 0.25 };
            if (volume - rain_volume).abs() > 0.02 {
                rain_volume = volume;
                let bed = sounds.rain_at(settings.rain).clone();
                device.play(&bed, volume);
            }
        }
        renderer
            .render(&camera, active_lights, weather)
            .context("drawing a frame")?;

        batch.clear();
        let screen = Rect::new(0, 0, width, height);
        if phase == Phase::Playing && !paused {
            draw_crosshair(&mut batch, screen, palette::TEXT);
        }
        if phase == Phase::Playing
            && !console_open
            && !client_link::menu_is_open()
            && settings.show_fps
        {
            let stats = renderer.stats();
            let people = world.npcs.people.len();
            let standing = world.npcs.alive();
            draw_fps(
                &mut batch,
                screen,
                fps,
                &format!("{} tris", stats.triangles),
            );
            draw_status_row(
                &mut batch,
                screen,
                1,
                &format!("{standing}/{people} standing"),
                palette::TEXT,
            );
        }
        if phase == Phase::Playing && !console_open && !client_link::menu_is_open() {
            let colour = if world.health < 30.0 {
                palette::ERROR
            } else {
                palette::TEXT
            };
            draw_hud_line(&mut batch, screen, 0, 2, &world.vitals(), colour);
        }
        {
            let c = console.lock().unwrap();
            if c.is_open() {
                view.draw(&mut batch, &c, screen, c.cursor(), blink >= 0.5);
            } else if launch::level().shows_console_log() {
                draw_log(&mut batch, &c, screen);
            }
            if settings.draw_console && !c.is_open() && !client_link::menu_is_open() {
                view.draw_hint(&mut batch, screen, "` console");
            }
        }
        if client_link::menu_is_open() {
            let sys = cvar::cvars().lock().unwrap();
            client_link::menu_draw(&sys, level_time, width, height, &mut batch);
        } else if !console_open && settings.draw_console && phase != Phase::Loading {
            client_link::menu_draw_hint(width, height, &mut batch);
        }

        // The loading screen is drawn over everything else, because the whole
        // point is to hide the world while it changes. Two screens, actually:
        // one while the client is downloading the server's map, one while the
        // loader is parsing and uploading it.
        if phase == Phase::Loading {
            if let Some(loader) = &map_loader {
                draw_loading(&mut batch, screen, &current_map_name, &loader.stage);
                if loader.is_failed() {
                    draw_load_error(
                        &mut batch,
                        screen,
                        &current_map_name,
                        &loader.stage.label(),
                    );
                }
            } else if client_link::map_state() == client_link::MAP_DOWNLOADING {
                let progress = client_link::map_state_progress() as f32 / 100.0;
                let stage = LoadStage::Parsing(client_link::map_state_name());
                // Approximate: the loader is not running, so we cannot show a
                // per-stage bar; a single Parsing stage is honest about that.
                draw_loading(&mut batch, screen, &current_map_name, &stage);
                let _ = progress;
            } else if client_link::map_state() == client_link::MAP_FAILED {
                // The download came apart - bad chunks, a hash that would not
                // verify. The name slot carries the reason; the same error
                // screen a local failed load shows makes it readable.
                draw_load_error(
                    &mut batch,
                    screen,
                    &current_map_name,
                    &client_link::map_state_name(),
                );
            }
        }

        // Nametags over other players. Only in Playing, because in the menu the
        // client is not connected and there is nobody to tag.
        if phase == Phase::Playing {
            let my_id = client_link::player_id();
            let mut tags: Vec<(String, Vec3)> = Vec::new();
            for slot in 0..engine::core::types::PlayerId::MAX_PLAYERS as u32 {
                if slot == my_id {
                    continue;
                }
                if let (Some(name), Some(origin)) =
                    (client_link::player_name(slot), client_link::player_origin(slot))
                {
                    tags.push((name, origin));
                }
            }
            draw_nametags(&mut batch, &camera, &tags, screen);
        }

        renderer
            .draw_overlay(&batch)
            .context("drawing the overlay")?;
        renderer.present(settings.max_fps);

        blink = (blink + raw_elapsed * 2.0).fract();

        fps_frames += 1;
        fps_elapsed += raw_elapsed;
        if fps_elapsed >= 0.5 {
            fps = fps_frames as f32 / fps_elapsed;
            fps_frames = 0;
            fps_elapsed = 0.0;
        }
    }

    if let Some(mut held) = lock.take() {
        held.release();
    }
    commands::detach();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::physics::mapfile;

    #[test]
    fn a_quit_request_is_seen_once_and_then_cleared() {
        assert!(!take_quit(), "nothing should be pending before a quit");
        request_quit();
        assert!(take_quit(), "the loop should see the quit");
        assert!(!take_quit(), "and only once");
    }

    #[test]
    fn the_compile_command_writes_a_bsp_next_to_the_map() {
        let path = mapfile::compile("test_lab").expect("test_lab should compile");
        assert_eq!(
            path.extension().and_then(|e| e.to_str()),
            Some("bsp"),
            "should have written a .bsp, got {path:?}"
        );
        assert!(path.exists(), "{} was not written", path.display());
        let bytes = std::fs::read(&path).expect("should be readable");
        let decoded = engine::physics::bspfile::read(&bytes).expect("should parse");
        assert!(!decoded.brushes.is_empty(), "the compiled map lost its geometry");
        assert!(!decoded.lights.is_empty(), "the compiled map lost its lights");
    }

    #[test]
    fn compiling_a_map_that_is_not_there_says_so() {
        let error = mapfile::compile("no_such_map_at_all").expect_err("there is no such map");
        assert!(error.contains("no_such_map_at_all"), "unhelpful: {error}");
    }

    #[test]
    fn the_lab_and_the_hall_both_load_through_the_shared_loader() {
        for name in ["test_lab", "test_hall"] {
            let (loaded, source) = mapfile::load(name);
            assert!(
                matches!(source, mapfile::Source::Text(_) | mapfile::Source::Binary(_)),
                "{name} should be on disk, got {source:?}"
            );
            assert!(!loaded.brushes.is_empty(), "{name} loaded no geometry");
        }
    }

    #[test]
    fn requested_connect_finds_the_address() {
        let cmds = vec!["connect 127.0.0.1:27015".to_string()];
        assert_eq!(requested_connect(&cmds), Some("127.0.0.1:27015".to_string()));
        assert_eq!(requested_connect(&[]), None);
    }

    #[test]
    fn requested_connect_ignores_empty_address() {
        let cmds = vec!["connect   ".to_string()];
        assert_eq!(requested_connect(&cmds), None);
    }
}