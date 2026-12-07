//! What the player is holding.
//!
//! Two weapons, because one does not show the shape of the problem: a knife has no
//! ammunition and no range, a pistol has both. Everything else - the rate of fire, the
//! spread, the recoil - is a number in one table rather than a branch in the code, so
//! adding a third weapon is a row and not a refactor.
//!
//! Firing is a hitscan from the eye along the view, decided by [`Weapon::try_fire`]: it
//! says *whether* the trigger can be pulled this tick, and leaves what it hit to the
//! caller, because only the caller knows whether there is anybody there.

use crate::core::types::Buttons;
use crate::math::{QAngle, Vec3};

/// Ticks a second, which is what every rate here is written in.
pub const TICKRATE: f32 = 66.0;

/// Seconds between shots, as a number of ticks.
///
/// Const so the weapon table can be written in seconds - which is the unit a weapon is
/// designed in - while the game still counts in ticks.
const fn ticks(seconds: f32) -> u32 {
    let raw = (seconds * TICKRATE + 0.5) as u32;
    if raw == 0 {
        1
    } else {
        raw
    }
}

/// One weapon's numbers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WeaponSpec {
    /// The name in the console and on the HUD.
    pub name: &'static str,
    /// Ticks between shots.
    pub interval: u32,
    /// How far a shot reaches, in units.
    pub range: f32,
    /// How much damage a hit does at point blank.
    pub damage: f32,
    /// How much of the damage is left at the far end of the range.
    ///
    /// A knife does not fall off, because it is not thrown. A pistol does, because a
    /// bullet does.
    pub falloff: f32,
    /// Clip size. Zero means it never runs out, which is how a knife is expressed.
    pub clip: u32,
    /// Rounds a full clip is worth. The knife has none, and never reloads.
    pub reserve: u32,
    /// How wide the shot can land, in units at the muzzle.
    ///
    /// Standing still is worth a much tighter group than moving, which is the whole
    /// difference between a weapon that feels good and one that does not.
    pub spread: f32,
    /// Extra spread while the player is moving.
    pub move_spread: f32,
    /// How far the view is kicked up per shot, in degrees.
    pub recoil: f32,
    /// Whether the shot is a swing rather than a bullet.
    pub melee: bool,
}

impl WeaponSpec {
    /// The knife: instant, silent, unlimited, and only useful next to somebody.
    pub const KNIFE: WeaponSpec = WeaponSpec {
        name: "knife",
        interval: ticks(0.45),
        range: 96.0,
        damage: 40.0,
        falloff: 0.0,
        clip: 0,
        reserve: 0,
        spread: 0.0,
        move_spread: 0.0,
        recoil: 0.0,
        melee: true,
    };

    /// The pistol: what a player starts a level with, so they can answer back.
    pub const PISTOL: WeaponSpec = WeaponSpec {
        name: "pistol",
        interval: ticks(0.15),
        range: 2048.0,
        damage: 22.0,
        falloff: 0.5,
        clip: 12,
        reserve: 96,
        spread: 1.2,
        move_spread: 6.0,
        recoil: 1.1,
        melee: false,
    };
}

/// Everything a weapon needs to know about the tick it is firing on.
#[derive(Clone, Copy, Debug)]
pub struct Trigger {
    /// The tick number, which is what the interval is counted in.
    pub tick: u32,
    /// Whether the fire button is held.
    pub held: bool,
    /// Whether it was pressed this tick, as opposed to still being down.
    pub pressed: bool,
    /// Whether the reload key was pressed this tick.
    pub reload: bool,
    /// How fast the player is moving, in units a second.
    pub speed: f32,
}

impl Trigger {
    /// The trigger for a tick, given the button states.
    pub fn new(
        tick: u32,
        fire: Buttons,
        previous_fire: Buttons,
        reload: bool,
        speed: f32,
    ) -> Trigger {
        let held = fire.is_set(Buttons::IN_ATTACK);
        let was = previous_fire.is_set(Buttons::IN_ATTACK);
        Trigger {
            tick,
            held,
            // Edge triggered, so holding the button does not fire faster than the interval
            // but also does not fire once and then stop.
            pressed: held && !was,
            reload,
            speed,
        }
    }
}

/// A shot that was actually taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// Which weapon fired, by name, for the console.
    pub weapon: &'static str,
    /// Where the shot started.
    pub origin: Vec3,
    /// Which way it went, after spread.
    pub direction: Vec3,
    /// How far it reached before it stopped.
    pub distance: f32,
    /// What it hit: an entity id, or `None` for the world.
    pub hit: Option<u16>,
    /// How much damage it did, before anybody's armour.
    pub damage: f32,
}

/// What the player is holding, and what is left of it.
#[derive(Clone, Debug)]
pub struct Weapon {
    spec: WeaponSpec,
    /// Ticks left before the next shot is allowed.
    cooldown: u32,
    /// Rounds in the clip.
    clip: u32,
    /// Rounds carried outside the clip.
    reserve: u32,
    /// Whether a reload is running, and how many ticks are left of it.
    reloading: Option<u32>,
    /// Shots taken in the current pull of the trigger, which is what makes a burst spread.
    burst: u32,
    /// The current aim, which recoil adds to and the view then follows.
    pub punch: f32,
}

impl Weapon {
    /// A weapon with a full clip.
    pub fn new(spec: WeaponSpec) -> Weapon {
        Weapon {
            clip: spec.clip,
            reserve: spec.reserve,
            spec,
            cooldown: 0,
            reloading: None,
            burst: 0,
            punch: 0.0,
        }
    }

    /// The numbers behind it.
    pub fn spec(&self) -> &WeaponSpec {
        &self.spec
    }

    /// Its name, for the HUD.
    pub fn name(&self) -> &'static str {
        self.spec.name
    }

    /// Rounds in the clip, and rounds in reserve.
    pub fn ammo(&self) -> (u32, u32) {
        (self.clip, self.reserve)
    }

    /// Whether the trigger can be pulled this tick.
    ///
    /// Separate from [`Self::try_fire`] so the caller can ask "may I?" - to draw the
    /// crosshair differently, say - without spending a round to find out.
    pub fn can_fire(&self, trigger: &Trigger) -> bool {
        if self.cooldown > 0 || self.reloading.is_some() {
            return false;
        }
        // A knife is always ready; a gun with an empty clip is not.
        self.clip > 0 || self.spec.melee || trigger.reload
    }

    /// Pull the trigger if it will go.
    ///
    /// Returns the shot and the direction it went, with spread folded in. The spread is
    /// a deterministic fan rather than a random one: a test has to be able to say that a
    /// standing shot lands within the group it promises, and a random number makes that
    /// a statement about luck instead.
    pub fn try_fire(&mut self, trigger: &Trigger, eye: Vec3, angles: QAngle) -> Option<Shot> {
        if !trigger.held && !trigger.pressed {
            return None;
        }
        if trigger.reload {
            self.try_reload();
        }
if !self.can_fire(trigger) {
            return None;
        }

        self.cooldown = self.spec.interval;
        if !self.spec.melee {
            self.clip = self.clip.saturating_sub(1);
        }
        let running = (trigger.speed / 320.0).min(1.0);
        let spread = self.spec.spread + self.spec.move_spread * running;
        // How far across the group this shot falls: how long ago the last one was, plus how
        // far the player is from standing still. The first shot of a pull is where you
        // aimed - but only if you are holding still, which is the whole reason for the
        // movement term rather than widening the group instead of moving it.
        let across = (self.burst as f32).min(4.0) + running;
        self.burst += 1;
        let direction = spread_direction(angles, spread, across);

        Some(Shot {
            weapon: self.spec.name,
            origin: eye,
            direction,
            distance: self.spec.range,
            hit: None,
            // Full damage: falloff needs the distance the shot actually travelled, which
            // only the caller knows once it has traced it.
            damage: self.spec.damage,
        })
    }

    /// Start a reload, if there is anything to reload and it is not already running.
    pub fn try_reload(&mut self) -> bool {
        if self.spec.melee || self.reloading.is_some() || self.clip >= self.spec.clip {
            return false;
        }
        if self.reserve == 0 {
            return false;
        }
        // A reload is a wait, not an instant: it is why the player cannot shoot through it.
        self.reloading = Some(ticks(RELOAD_SECONDS));
        true
    }

    /// Damage at a distance, falling off towards the far end of the range.
    pub fn damage_at(&self, distance: f32) -> f32 {
        if self.spec.range <= 0.0 {
            return self.spec.damage;
        }
        let fraction = (distance / self.spec.range).clamp(0.0, 1.0);
        self.spec.damage * (1.0 - self.spec.falloff * fraction)
    }

    /// One tick of not doing anything in particular.
    ///
    /// `held` is whether the fire button is down: letting go of it ends the burst, so the
    /// next shot is the accurate first one again. Without that, a player who taps the
    /// trigger once per second would fire every shot from the outside of the group.
    pub fn tick(&mut self, held: bool) {
        self.cooldown = self.cooldown.saturating_sub(1);
        if !held {
            self.burst = 0;
        }
        // Recoil recovers, so a burst does not leave the player looking at the ceiling.
        self.punch = (self.punch - RECOVERY_PER_TICK).max(0.0);
        if let Some(remaining) = self.reloading {
            let left = remaining.saturating_sub(1);
            if left == 0 {
                self.reloading = None;
                // The clip is filled from the reserve, in one go: the wait has already been
                // paid and taking it round by round would only be a way to lose rounds.
                let wanted = self.spec.clip - self.clip;
                let taken = wanted.min(self.reserve);
                self.clip += taken;
                self.reserve -= taken;
            } else {
                self.reloading = Some(left);
            }
        }
    }

    /// Whether a reload is running, and how much of it is left.
    pub fn reloading(&self) -> Option<u32> {
        self.reloading
    }

    /// Apply the recoil of a shot that was taken.
    pub fn apply_recoil(&mut self) -> f32 {
        self.punch = (self.punch + self.spec.recoil).min(MAX_PUNCH);
        self.spec.recoil
    }
}

/// How long a reload takes, in seconds.
pub const RELOAD_SECONDS: f32 = 1.1;

/// How much recoil recovers in a tick.
pub const RECOVERY_PER_TICK: f32 = 0.06;

/// The most the view can be pushed up, in degrees.
pub const MAX_PUNCH: f32 = 6.0;

/// A direction `spread` units wide, picked without a random number.
///
/// The shot walks across a fan: the first shot of a pull goes where you are aiming and
/// each one after it steps sideways and up. That is not how a real weapon behaves, but it
/// is how a weapon behaves *repeatably*, which is what makes the spread something a test
/// can hold it to.
fn spread_direction(angles: QAngle, spread: f32, index: f32) -> Vec3 {
    let forward = angles.forward();
    let right = angles.right();
    let up = angles.up();
    let offset = if spread <= 0.0 {
        Vec3::ZERO
    } else {
        // A spread of `s` is a group `s` units wide at the muzzle, so half a group either
        // side of the centre.
        let across = (index / 2.0).min(2.0) * spread * 0.5;
        right * across + up * (index * spread * 0.35)
    };
    (forward + offset).normalize_or(forward)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn idle_trigger(tick: u32) -> Trigger {
        Trigger {
            tick,
            held: false,
            pressed: false,
            reload: false,
            speed: 0.0,
        }
    }

    fn pulling(tick: u32, speed: f32) -> Trigger {
        Trigger {
            tick,
            held: true,
            pressed: true,
            reload: false,
            speed,
        }
    }

    #[test]
    fn a_new_weapon_is_loaded_and_ready() {
        let knife = Weapon::new(WeaponSpec::KNIFE);
        assert_eq!(knife.name(), "knife");
        assert!(knife.can_fire(&idle_trigger(0)), "a knife is always ready");

        let pistol = Weapon::new(WeaponSpec::PISTOL);
        assert_eq!(pistol.ammo(), (12, 96));
        assert!(pistol.can_fire(&idle_trigger(0)));
    }

    #[test]
    fn a_pistol_fires_as_often_as_its_interval_allows() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        let eye = Vec3::ZERO;
        let angles = QAngle::ZERO;

        let first = pistol.try_fire(&pulling(0, 0.0), eye, angles).expect("the first shot");
        assert_eq!(pistol.ammo().0, 11, "and it used a round");
        assert!(pistol.try_fire(&pulling(1, 0.0), eye, angles).is_none(), "not again yet");

        // Walk forward to just before the interval, then one tick past it.
        for tick in 1..WeaponSpec::PISTOL.interval {
            pistol.tick(true);
            assert!(
                pistol.try_fire(&pulling(tick, 0.0), eye, angles).is_none(),
                "fired early at tick {tick}"
            );
        }
        pistol.tick(true);
        assert!(
            pistol.try_fire(&pulling(WeaponSpec::PISTOL.interval, 0.0), eye, angles).is_some(),
            "and it should fire once the interval has passed"
        );
        assert_eq!(first.damage, WeaponSpec::PISTOL.damage, "point blank is full damage");
    }

    #[test]
    fn a_knife_is_slower_than_it_looks_and_never_runs_out() {
        let mut knife = Weapon::new(WeaponSpec::KNIFE);
        let eye = Vec3::ZERO;
        let angles = QAngle::ZERO;
        for tick in 0..10_000 {
            knife.tick(tick % 2 == 0);
            if knife.can_fire(&pulling(tick, 0.0)) {
                assert!(
                    knife.try_fire(&pulling(tick, 0.0), eye, angles).is_some(),
                    "a knife must never be out of anything"
                );
            }
        }
        assert_eq!(knife.ammo(), (0, 0), "and it carries no ammunition at all");
    }

    #[test]
    fn a_knife_only_hits_next_to_somebody() {
        let knife = Weapon::new(WeaponSpec::KNIFE);
        assert_eq!(knife.spec.range, 96.0);
        // And it does not lose damage with distance, because it is not thrown.
        assert_eq!(knife.damage_at(0.0), knife.damage_at(knife.spec.range));
    }

    #[test]
    fn a_pistol_loses_damage_with_distance() {
        let pistol = Weapon::new(WeaponSpec::PISTOL);
        let near = pistol.damage_at(0.0);
        let far = pistol.damage_at(pistol.spec.range);
        assert!(near > far, "{near} against {far}");
        assert!(
            (far - pistol.spec.damage * (1.0 - pistol.spec.falloff)).abs() < 0.01,
            "and it loses exactly the falloff it promises"
        );
    }

    #[test]
    fn moving_widens_the_group() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        let eye = Vec3::ZERO;
        let angles = QAngle::ZERO;

        let still = pistol.try_fire(&pulling(0, 0.0), eye, angles).expect("a shot");
        // Straight ahead: no spread at all while standing still on the first pull.
        assert!(
            still.direction.distance(angles.forward()) < 0.01,
            "a standing shot goes where you point: {:?}",
            still.direction
        );

        let mut running = Weapon::new(WeaponSpec::PISTOL);
        let moved = running
            .try_fire(&pulling(0, 320.0), eye, angles)
            .expect("a shot");
        assert!(
            moved.direction.distance(angles.forward()) > still.direction.distance(angles.forward()),
            "running must not shoot where you are looking: {:?}",
            moved.direction
        );
    }

    #[test]
    fn the_group_widens_across_a_burst() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        let eye = Vec3::ZERO;
        let angles = QAngle::ZERO;
        let first = pistol.try_fire(&pulling(0, 0.0), eye, angles).expect("shot one");
        for _ in 0..WeaponSpec::PISTOL.interval {
            pistol.tick(true);
        }
        let second = pistol.try_fire(&pulling(1, 0.0), eye, angles).expect("shot two");
        assert!(
            second.direction.distance(first.direction) > 0.01,
            "the second shot of a pull should not land on the first"
        );
    }

    #[test]
    fn an_empty_pistol_has_to_be_reloaded() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        let eye = Vec3::ZERO;
        let angles = QAngle::ZERO;
        let mut shots = 0;
        for tick in 0..10_000 {
            pistol.tick(true);
            if pistol.try_fire(&pulling(tick, 0.0), eye, angles).is_some() {
                shots += 1;
            }
            if shots == 12 {
                break;
            }
        }
        assert_eq!(shots, 12, "a clip holds twelve");
        assert_eq!(pistol.ammo(), (0, 96));
        assert!(!pistol.can_fire(&pulling(0, 0.0)), "and it is empty");

        // Reloading is a wait, and the gun cannot fire through it.
        assert!(pistol.try_reload());
        assert!(pistol.reloading().is_some());
        assert!(!pistol.try_fire(&pulling(0, 0.0), eye, angles).is_some());
        for _ in 0..=ticks(RELOAD_SECONDS) {
            pistol.tick(true);
        }
        assert_eq!(pistol.ammo(), (12, 84), "and the reserve paid for it");
        assert!(pistol.try_fire(&pulling(0, 0.0), eye, angles).is_some());
    }

    #[test]
    fn a_reload_with_nothing_left_to_load_does_not_start() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        pistol.reserve = 0;
        assert!(!pistol.try_reload(), "there is nothing to load");
        assert!(pistol.reloading().is_none());

        // And a full clip does not reload either: that is the classic wasted reload.
        let mut full = Weapon::new(WeaponSpec::PISTOL);
        assert!(!full.try_reload());
    }

    #[test]
    fn a_knife_never_reloads() {
        let mut knife = Weapon::new(WeaponSpec::KNIFE);
        assert!(!knife.try_reload());
    }

    #[test]
    fn recoil_pushes_the_view_up_and_then_settles() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        assert_eq!(pistol.punch, 0.0);
        for _ in 0..4 {
            pistol.apply_recoil();
            pistol.tick(true);
        }
        assert!(pistol.punch > 0.0, "a burst should leave the view up somewhere");

        // Left alone, it comes back down.
        for _ in 0..200 {
            pistol.tick(false);
        }
        assert_eq!(pistol.punch, 0.0, "and settle again: {}", pistol.punch);
    }

    #[test]
    fn recoil_is_capped() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        for _ in 0..1_000 {
            pistol.apply_recoil();
        }
        assert!(pistol.punch <= MAX_PUNCH, "{}", pistol.punch);
    }

    #[test]
    fn holding_the_button_does_not_fire_faster_than_the_interval() {
        let mut pistol = Weapon::new(WeaponSpec::PISTOL);
        let eye = Vec3::ZERO;
        let angles = QAngle::ZERO;
        let mut shots = 0;
        for tick in 0..200 {
            pistol.tick(true);
            // `pressed` false, `held` true: the button is still down.
            let held = Trigger {
                tick,
                held: true,
                pressed: false,
                reload: false,
                speed: 0.0,
            };
            if pistol.try_fire(&held, eye, angles).is_some() {
                shots += 1;
            }
        }
        // 200 ticks at one shot every ten is about twenty, and never more than one per tick.
        assert!(
            (2..=30).contains(&shots),
            "{shots} shots in 200 ticks is not a rate the interval allows"
        );
    }

    #[test]
    fn a_trigger_is_edge_triggered() {
        let down = Buttons(Buttons::IN_ATTACK);
        let up = Buttons::default();
        let pressed = Trigger::new(1, down, up, false, 0.0);
        assert!(pressed.held && pressed.pressed);
        let still_down = Trigger::new(2, down, down, false, 0.0);
        assert!(still_down.held && !still_down.pressed, "held, but not newly pressed");
        let released = Trigger::new(3, up, down, false, 0.0);
        assert!(!released.held);
    }

#[test]
    fn a_melee_weapon_and_a_gun_are_told_apart_by_their_numbers() {
        // Compared through the running weapon rather than through the table, so a change
        // to the numbers themselves cannot leave a tautology behind.
        let knife = Weapon::new(WeaponSpec::KNIFE);
        let pistol = Weapon::new(WeaponSpec::PISTOL);
        assert!(knife.spec().melee);
        assert!(!pistol.spec().melee);
        assert_eq!(knife.ammo(), (0, 0), "a knife has no clip to be empty");
        assert!(pistol.ammo().0 > 0, "a pistol has one");
        // And the pistol is the one that has to be aimed.
        assert!(
            pistol.spec().range > knife.spec().range * 10.0,
            "{} against {}",
            pistol.spec().range,
            knife.spec().range
        );
    }
}






