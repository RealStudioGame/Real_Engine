//! Keyboard and mouse state, and the translation into a `UserCmd`.
//!
//! The state machine lives here, away from Win32, so the binding table and the
//! sensitivity/pitch rules can be tested without opening a window.

use crate::core::types::{Buttons, UserCmd};
use crate::math::QAngle;

/// Degrees the view turns per pixel of mouse movement.
///
/// The cursor lock reports pixels rather than device counts, so this is a
/// pixel-based value.
///
/// Source's 0.022 is degrees per mouse *count*; a count is a fraction of a
/// pixel, so the same feel needs rather more degrees per pixel than per count.
/// At 0.05, turning 180 degrees takes about two screen widths of mouse travel,
/// which is what a Source player expects.
pub const DEFAULT_SENSITIVITY: f32 = 0.05;

/// Pitch stops just short of straight up/down so the view never flips over.
pub const MAX_PITCH: f32 = 89.0;

/// Keys and mouse buttons the engine reacts to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    W,
    A,
    S,
    D,
    Space,
    ShiftLeft,
    CtrlLeft,
    AltLeft,
    E,
    F,
    R,
    Q,
    Tab,
    Escape,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
    Mouse0,
    Mouse1,
    Mouse2,
}

impl Key {
    /// Every key, used to size the state table and to release everything.
    pub const ALL: [Key; 33] = [
        Key::W,
        Key::A,
        Key::S,
        Key::D,
        Key::Space,
        Key::ShiftLeft,
        Key::CtrlLeft,
        Key::AltLeft,
        Key::E,
        Key::F,
        Key::R,
        Key::Q,
        Key::Tab,
        Key::Escape,
        Key::ArrowUp,
        Key::ArrowDown,
        Key::ArrowLeft,
        Key::ArrowRight,
        Key::F1,
        Key::F2,
        Key::F3,
        Key::F4,
        Key::F5,
        Key::F6,
        Key::F7,
        Key::F8,
        Key::F9,
        Key::F10,
        Key::F11,
        Key::F12,
        Key::Mouse0,
        Key::Mouse1,
        Key::Mouse2,
    ];

    /// Map a Win32 virtual-key code onto a `Key`.
    ///
    /// Returns `None` for keys the engine has no binding for, which is how the
    /// window procedure drops uninteresting traffic.
    pub fn from_vk(vk: u16) -> Option<Key> {
        Some(match vk {
            0x41 => Key::A, // 'A'
            0x44 => Key::D, // 'D'
            0x45 => Key::E, // 'E'
            0x46 => Key::F, // 'F'
            0x51 => Key::Q, // 'Q'
            0x52 => Key::R, // 'R'
            0x53 => Key::S, // 'S'
            0x57 => Key::W, // 'W'
            0x09 => Key::Tab,
            0x1B => Key::Escape,
            0x20 => Key::Space,
            0x10 => Key::ShiftLeft,
            0x11 => Key::CtrlLeft,
            0x12 => Key::AltLeft,
            0x25 => Key::ArrowUp,
            0x26 => Key::ArrowDown,
            0x27 => Key::ArrowRight,
            0x28 => Key::ArrowLeft,
            0x70 => Key::F1,
            0x71 => Key::F2,
            0x72 => Key::F3,
            0x73 => Key::F4,
            0x74 => Key::F5,
            0x75 => Key::F6,
            0x76 => Key::F7,
            0x77 => Key::F8,
            0x78 => Key::F9,
            0x79 => Key::F10,
            0x7A => Key::F11,
            0x7B => Key::F12,
            _ => return None,
        })
    }

    /// Map one of the three standard mouse buttons.
    pub fn from_mouse_button(index: u32) -> Option<Key> {
        Some(match index {
            0 => Key::Mouse0,
            1 => Key::Mouse1,
            2 => Key::Mouse2,
            _ => return None,
        })
    }

    const fn slot(self) -> usize {
        self as usize
    }
}

/// Held keys, mouse look angles, and the resulting command stream.
#[derive(Clone, Debug)]
pub struct InputState {
    down: [bool; Key::ALL.len()],
    view_angles: QAngle,
    sensitivity: f32,
    max_pitch: f32,
    /// Degrees per second applied by keyboard look, for the no-mouse fallback.
    keyboard_look_speed: f32,
}

impl Default for InputState {
    fn default() -> Self {
        Self {
            down: [false; Key::ALL.len()],
            view_angles: QAngle::ZERO,
            sensitivity: DEFAULT_SENSITIVITY,
            max_pitch: MAX_PITCH,
            keyboard_look_speed: 180.0,
        }
    }
}

impl InputState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Degrees of rotation per mouse count.
    pub fn sensitivity(&self) -> f32 {
        self.sensitivity
    }

    pub fn set_sensitivity(&mut self, sensitivity: f32) {
        if sensitivity.is_finite() && sensitivity > 0.0 {
            self.sensitivity = sensitivity;
        }
    }

    pub fn set_max_pitch(&mut self, max_pitch: f32) {
        self.max_pitch = max_pitch.clamp(0.0, 89.9);
    }

    /// Degrees per second for keyboard look.
    pub fn set_keyboard_look_speed(&mut self, speed: f32) {
        if speed.is_finite() && speed >= 0.0 {
            self.keyboard_look_speed = speed;
        }
    }

    #[inline]
    pub fn is_down(&self, key: Key) -> bool {
        self.down[key.slot()]
    }

    pub fn set_key(&mut self, key: Key, down: bool) {
        self.down[key.slot()] = down;
    }

    /// Release every key. Called on focus loss so keys held while alt-tabbing do
    /// not stay stuck down.
    pub fn release_all(&mut self) {
        self.down = [false; Key::ALL.len()];
    }

    #[inline]
    pub fn view_angles(&self) -> QAngle {
        self.view_angles
    }

    pub fn set_view_angles(&mut self, angles: QAngle) {
        self.view_angles = self.clamp_angles(angles);
    }

    /// Apply a raw mouse delta in pixels.
    ///
    /// The signs here follow the engine's own basis rather than intuition, and getting
    /// them wrong turns the view the opposite way in both axes:
    ///
    /// * `basis` puts **right at -Y** (Source's X-forward, Y-left convention), so
    ///   increasing yaw turns *left*. Mouse right must therefore *decrease* yaw.
    /// * positive pitch looks **down**, because `forward.z = -sin(pitch)`. Mouse down
    ///   must therefore *increase* pitch.
    ///
    /// [`turn_matches_the_basis`] is the test that pins this down: it compares the
    /// movement against the angle's own right and up vectors instead of a magic
    /// number, which is how both axes were once inverted at the same time.
    pub fn add_mouse_delta(&mut self, dx: f32, dy: f32) {
        if !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let angles = QAngle::new(
            self.view_angles.pitch + dy * self.sensitivity,
            self.view_angles.yaw - dx * self.sensitivity,
            0.0,
        );
        self.view_angles = self.clamp_angles(angles);
    }

    /// Turn with the arrow keys, for players without a mouse.
    ///
    /// The signs match [`InputState::add_mouse_delta`]: left is a positive yaw
    /// change and up is a negative pitch change, because that is which way the
    /// basis turns. The two input paths disagreeing here would be invisible in a
    /// test that only checked magnitudes.
    pub fn keyboard_look(&self, dt: f32) -> QAngle {
        let (mut turn_yaw, mut turn_pitch) = (0.0f32, 0.0f32);
        if self.is_down(Key::ArrowLeft) {
            turn_yaw += 1.0;
        }
        if self.is_down(Key::ArrowRight) {
            turn_yaw -= 1.0;
        }
        if self.is_down(Key::ArrowDown) {
            turn_pitch += 1.0;
        }
        if self.is_down(Key::ArrowUp) {
            turn_pitch -= 1.0;
        }
        if !dt.is_finite() || dt <= 0.0 || (turn_yaw == 0.0 && turn_pitch == 0.0) {
            return self.view_angles;
        }
        let step = self.keyboard_look_speed * dt;
        self.clamp_angles(QAngle::new(
            self.view_angles.pitch + turn_pitch * step,
            self.view_angles.yaw + turn_yaw * step,
            0.0,
        ))
    }

    /// Clamp pitch and wrap yaw into `(-180, 180]`.
    fn clamp_angles(&self, mut angles: QAngle) -> QAngle {
        angles.pitch = angles.pitch.clamp(-self.max_pitch, self.max_pitch);
        angles.roll = 0.0;
        if !angles.yaw.is_finite() {
            angles.yaw = 0.0;
        }
        if !angles.pitch.is_finite() {
            angles.pitch = 0.0;
        }
        // Wrap into (-180, 180] without relying on float remainder.
        angles.yaw = angles.yaw.rem_euclid(360.0);
        if angles.yaw > 180.0 {
            angles.yaw -= 360.0;
        }
        angles
    }

    /// Snapshot the current state as a command for one simulation tick.
    ///
    /// `forwardmove` and `sidemove` are in `[-1, 1]`; the movement code scales
    /// them by `max_speed`, which keeps the wish direction independent of the
    /// player's current speed.
    pub fn build_cmd(&self, sequence: u32) -> UserCmd {
        let mut buttons = Buttons::default();
        let mut bind = |key: Key, bit: u32| {
            if self.is_down(key) {
                buttons.set(bit);
            }
        };
        bind(Key::Mouse0, Buttons::IN_ATTACK);
        bind(Key::Mouse1, Buttons::IN_ATTACK2);
        bind(Key::Space, Buttons::IN_JUMP);
        bind(Key::ShiftLeft, Buttons::IN_DUCK);
        bind(Key::AltLeft, Buttons::IN_SPEED);
        bind(Key::E, Buttons::IN_USE);
        bind(Key::R, Buttons::IN_RELOAD);

        let forward = self.is_down(Key::W) as i32 - self.is_down(Key::S) as i32;
        let side = self.is_down(Key::D) as i32 - self.is_down(Key::A) as i32;

        UserCmd {
            buttons,
            forwardmove: forward as f32,
            sidemove: side as f32,
            upmove: 0.0,
            viewangles: self.view_angles,
            sequence,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(keys: &[Key]) -> InputState {
        let mut s = InputState::new();
        for k in keys {
            s.set_key(*k, true);
        }
        s
    }

    #[test]
    fn released_keys_are_not_down() {
        let s = InputState::new();
        assert!(!s.is_down(Key::W));
        assert!(!s.is_down(Key::Mouse0));
    }

    #[test]
    fn set_key_round_trips() {
        let mut s = InputState::new();
        s.set_key(Key::Space, true);
        assert!(s.is_down(Key::Space));
        s.set_key(Key::Space, false);
        assert!(!s.is_down(Key::Space));
    }

    #[test]
    fn wasd_maps_to_movement_axes() {
        let cmd = held(&[Key::W]).build_cmd(1);
        assert_eq!(cmd.forwardmove, 1.0);
        assert_eq!(cmd.sidemove, 0.0);

        let cmd = held(&[Key::S]).build_cmd(1);
        assert_eq!(cmd.forwardmove, -1.0);

        let cmd = held(&[Key::D]).build_cmd(1);
        assert_eq!(cmd.sidemove, 1.0);

        let cmd = held(&[Key::A]).build_cmd(1);
        assert_eq!(cmd.sidemove, -1.0);
    }

    #[test]
    fn opposite_keys_cancel_out() {
        let cmd = held(&[Key::W, Key::S, Key::A, Key::D]).build_cmd(1);
        assert_eq!(cmd.forwardmove, 0.0);
        assert_eq!(cmd.sidemove, 0.0);
    }

    #[test]
    fn diagonal_keeps_both_axes() {
        let cmd = held(&[Key::W, Key::D]).build_cmd(1);
        assert_eq!(cmd.forwardmove, 1.0);
        assert_eq!(cmd.sidemove, 1.0);
        // The wish direction is normalized later, so the diagonal is not faster.
        let dir = cmd.wish_dir(QAngle::ZERO.forward(), QAngle::ZERO.right());
        assert!((dir.length() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn action_keys_map_to_buttons() {
        let cmd = held(&[
            Key::Space,
            Key::ShiftLeft,
            Key::E,
            Key::R,
            Key::Mouse0,
            Key::Mouse1,
            Key::AltLeft,
        ])
        .build_cmd(7);
        assert!(cmd.is_set(Buttons::IN_JUMP));
        assert!(cmd.is_set(Buttons::IN_DUCK));
        assert!(cmd.is_set(Buttons::IN_USE));
        assert!(cmd.is_set(Buttons::IN_RELOAD));
        assert!(cmd.is_set(Buttons::IN_ATTACK));
        assert!(cmd.is_set(Buttons::IN_ATTACK2));
        assert!(cmd.is_set(Buttons::IN_SPEED));
        assert_eq!(cmd.sequence, 7);
    }

    #[test]
    fn no_keys_produces_an_empty_command() {
        let cmd = InputState::new().build_cmd(0);
        assert_eq!(cmd.buttons, Buttons::default());
        assert_eq!(cmd.forwardmove, 0.0);
        assert_eq!(cmd.sidemove, 0.0);
    }

    #[test]
    fn mouse_delta_turns_right_and_up() {
        // A positive x delta turns right, which *lowers* yaw in this basis, and a
        // negative y delta looks up, which also lowers pitch. The magnitude comes
        // from the default so retuning sensitivity does not break this.
        let mut s = InputState::new();
        s.add_mouse_delta(10.0, 0.0);
        assert!(
            (s.view_angles().yaw + 10.0 * DEFAULT_SENSITIVITY).abs() < 1e-4,
            "{}",
            s.view_angles().yaw
        );
        s.add_mouse_delta(0.0, -10.0);
        assert!(
            (s.view_angles().pitch + 10.0 * DEFAULT_SENSITIVITY).abs() < 1e-4,
            "{}",
            s.view_angles().pitch
        );
    }

    #[test]
    fn turning_mouse_right_moves_the_view_towards_the_engines_right() {
        // The property that matters: the view ends up pointing towards the
        // angle's own `right` vector. Comparing against a number instead would
        // pass even with both axes inverted, which is exactly what happened.
        let mut s = InputState::new();
        let before = s.view_angles();
        s.add_mouse_delta(100.0, 0.0);
        let after = s.view_angles();
        let turned = after.forward().dot(before.right());
        assert!(
            turned > 0.0,
            "mouse right should turn towards right, forward dot right = {turned}"
        );
    }

    #[test]
    fn turning_the_mouse_down_moves_the_view_towards_the_engines_down() {
        let mut s = InputState::new();
        let before = s.view_angles();
        s.add_mouse_delta(0.0, 100.0);
        let after = s.view_angles();
        // Down is negative `up`: positive pitch looks down in this engine.
        let turned = after.forward().dot(before.up());
        assert!(
            turned < 0.0,
            "mouse down should look down, forward dot up = {turned}"
        );
    }

    #[test]
    fn the_mouse_and_the_arrow_keys_agree_about_which_way_is_right() {
        // Two input paths for the same action that disagree is the worst kind of
        // bug, because each one looks right on its own.
        let mut with_mouse = InputState::new();
        with_mouse.add_mouse_delta(100.0, 0.0);

        let mut with_arrows = InputState::new();
        with_arrows.set_key(Key::ArrowRight, true);
        let arrow_angles = with_arrows.keyboard_look(0.1);

        // Both should have rotated the same way, so compare the direction each
        // turned rather than the magnitudes.
        let zero = QAngle::ZERO;
        let mouse_dir = with_mouse
            .view_angles()
            .forward()
            .dot(zero.right())
            .signum();
        let arrow_dir = arrow_angles.forward().dot(zero.right()).signum();
        assert_eq!(
            mouse_dir, arrow_dir,
            "mouse right ({mouse_dir}) and ArrowRight ({arrow_dir}) turned opposite ways"
        );

        // And the opposite pair must oppose them, or "left" means two things.
        let mut with_mouse = InputState::new();
        with_mouse.add_mouse_delta(-100.0, 0.0);
        let mut with_arrows = InputState::new();
        with_arrows.set_key(Key::ArrowLeft, true);
        let arrow_angles = with_arrows.keyboard_look(0.1);
        assert_eq!(
            with_mouse
                .view_angles()
                .forward()
                .dot(zero.right())
                .signum(),
            arrow_angles.forward().dot(zero.right()).signum(),
            "mouse left and ArrowLeft disagreed"
        );
    }

    #[test]
    fn arrow_left_turns_towards_left_and_arrow_up_looks_up() {
        let mut left = InputState::new();
        left.set_key(Key::ArrowLeft, true);
        let angles = left.keyboard_look(0.1);
        // Left is -right.
        assert!(
            angles.forward().dot(QAngle::ZERO.right()) < 0.0,
            "ArrowLeft turned right instead: {:?}",
            angles
        );

        let mut up = InputState::new();
        up.set_key(Key::ArrowUp, true);
        let angles = up.keyboard_look(0.1);
        assert!(
            angles.forward().dot(QAngle::ZERO.up()) > 0.0,
            "ArrowUp looked down instead: {:?}",
            angles
        );
    }

    #[test]
    fn the_view_still_stops_short_of_straight_up_or_down() {
        // The inversion fix must not have broken the clamp that stops the view
        // rolling over the poles.
        let mut s = InputState::new();
        for _ in 0..500 {
            s.add_mouse_delta(0.0, 100.0);
        }
        assert!(s.view_angles().pitch <= MAX_PITCH, "{:?}", s.view_angles());
        assert!(s.view_angles().pitch >= -MAX_PITCH, "{:?}", s.view_angles());
    }

    #[test]
    fn a_large_turn_wraps_the_yaw_instead_of_growing_without_limit() {
        let mut s = InputState::new();
        for _ in 0..1000 {
            s.add_mouse_delta(200.0, 0.0);
        }
        let yaw = s.view_angles().yaw;
        assert!(yaw > -180.0 && yaw <= 180.0, "yaw ran away: {yaw}");
    }

    #[test]
    fn sensitivity_scales_the_turn() {
        let mut s = InputState::new();
        s.set_sensitivity(0.05);
        s.add_mouse_delta(4.0, 0.0);
        assert!((s.view_angles().yaw + 0.2).abs() < 1e-4);
    }

    #[test]
    fn zero_or_negative_sensitivity_is_ignored() {
        let mut s = InputState::new();
        s.set_sensitivity(0.0);
        s.set_sensitivity(-1.0);
        assert_eq!(s.sensitivity(), DEFAULT_SENSITIVITY);
    }

    #[test]
    fn pitch_is_clamped_short_of_vertical() {
        let mut s = InputState::new();
        // A huge downward report drives pitch to the stop, and a huge upward one
        // to the other stop: neither may pass through the pole.
        s.add_mouse_delta(0.0, 100_000.0);
        assert_eq!(s.view_angles().pitch, MAX_PITCH);
        s.add_mouse_delta(0.0, -200_000.0);
        assert_eq!(s.view_angles().pitch, -MAX_PITCH);
    }

    #[test]
    fn yaw_wraps_into_a_single_turn() {
        let mut s = InputState::new();
        s.add_mouse_delta(100_000.0, 0.0);
        let yaw = s.view_angles().yaw;
        assert!((-180.0..=180.0).contains(&yaw), "yaw={yaw}");
        // Spinning far past a full turn must not lose precision.
        s.add_mouse_delta(-100_000.0, 0.0);
        assert!(
            s.view_angles().yaw.abs() < 1.0,
            "yaw={}",
            s.view_angles().yaw
        );
    }

    #[test]
    fn roll_is_always_zero() {
        let mut s = InputState::new();
        s.set_view_angles(QAngle::new(10.0, 20.0, 45.0));
        assert_eq!(s.view_angles().roll, 0.0);
    }

    #[test]
    fn keyboard_look_turns_over_time() {
        let mut s = held(&[Key::ArrowDown]);
        s.set_keyboard_look_speed(45.0);
        // The result is not stored, so a second call starts from the same
        // angles: the caller owns the aim, `keyboard_look` only proposes one.
        // ArrowDown looks down, and down is a positive pitch.
        let angles = s.keyboard_look(1.0);
        assert!((angles.pitch - 45.0).abs() < 1e-3, "pitch={}", angles.pitch);
        s.set_keyboard_look_speed(60.0);
        let angles = s.keyboard_look(0.5);
        assert!((angles.pitch - 30.0).abs() < 1e-3, "pitch={}", angles.pitch);
    }

    #[test]
    fn keyboard_look_accumulates_from_the_stored_angles() {
        // What the game loop does: take the proposal, store it, ask again.
        let mut s = held(&[Key::ArrowDown]);
        s.set_keyboard_look_speed(30.0);
        s.set_view_angles(s.keyboard_look(1.0));
        assert!((s.view_angles().pitch - 30.0).abs() < 1e-3);
        s.set_view_angles(s.keyboard_look(1.0));
        assert!(
            (s.view_angles().pitch - 60.0).abs() < 1e-3,
            "{}",
            s.view_angles().pitch
        );
        // The next step would pass MAX_PITCH, and the clamp still applies.
        s.set_view_angles(s.keyboard_look(1.0));
        assert_eq!(s.view_angles().pitch, MAX_PITCH);
    }

    #[test]
    fn keyboard_look_yaw_turns_left_and_right() {
        let mut s = held(&[Key::ArrowRight]);
        s.set_keyboard_look_speed(60.0);
        s.set_view_angles(s.keyboard_look(0.5));
        // Turning right is a negative yaw change in this basis.
        assert!(
            (s.view_angles().yaw + 30.0).abs() < 1e-3,
            "yaw={}",
            s.view_angles().yaw
        );
        // Turning the other way from there cancels out.
        s.set_key(Key::ArrowRight, false);
        s.set_key(Key::ArrowLeft, true);
        s.set_view_angles(s.keyboard_look(0.5));
        assert!(
            s.view_angles().yaw.abs() < 1e-3,
            "yaw={}",
            s.view_angles().yaw
        );
    }

    #[test]
    fn keyboard_look_is_still_pitch_clamped() {
        let mut s = held(&[Key::ArrowDown]);
        s.set_keyboard_look_speed(360.0);
        assert_eq!(s.keyboard_look(1.0).pitch, MAX_PITCH);
    }

    #[test]
    fn keyboard_look_ignores_bad_dt() {
        let s = held(&[Key::ArrowDown]);
        assert_eq!(s.keyboard_look(0.0), QAngle::ZERO);
        assert_eq!(s.keyboard_look(f32::NAN), QAngle::ZERO);
        // The stored angles are untouched, so the caller decides what to keep.
        assert_eq!(s.view_angles(), QAngle::ZERO);
    }

    #[test]
    fn mouse_deltas_turn_the_view() {
        // The path the camera actually uses: a raw report folds into the stored
        // angles, and the game loop reads them back out unchanged.
        let mut s = InputState::new();
        s.set_sensitivity(0.05);
        assert_eq!(s.view_angles().yaw, 0.0);

        // 100 pixels at 0.05 degrees per pixel is 5 degrees, and turning right
        // decreases yaw.
        s.add_mouse_delta(100.0, 0.0);
        assert!(
            (s.view_angles().yaw + 5.0).abs() < 1e-3,
            "{}",
            s.view_angles().yaw
        );

        // Turning back the other way cancels out.
        s.add_mouse_delta(-200.0, 0.0);
        assert!(
            (s.view_angles().yaw - 5.0).abs() < 1e-3,
            "{}",
            s.view_angles().yaw
        );

        // A downward report is a positive pitch, because down is positive here.
        s.add_mouse_delta(0.0, -100.0);
        assert!(s.view_angles().pitch < 0.0, "{}", s.view_angles().pitch);
    }

    #[test]
    fn keyboard_look_reads_the_angles_the_mouse_wrote() {
        // Turning with the arrow keys continues from wherever the mouse left the
        // view, which is what makes the two controls compose.
        let mut s = InputState::new();
        s.set_sensitivity(0.05);
        s.add_mouse_delta(100.0, 0.0);
        s.set_key(Key::ArrowRight, true);
        s.set_keyboard_look_speed(90.0);
        let angles = s.keyboard_look(1.0);
        // The mouse left yaw at -5, then the key took it another 90 the same way.
        assert!((angles.yaw + 95.0).abs() < 1e-3, "{}", angles.yaw);
    }

    #[test]
    fn a_shipped_game_hides_the_caret_from_nothing() {
        // Nothing here should depend on a window existing; these are the only
        // entry points the camera reads.
        let mut s = InputState::new();
        s.set_sensitivity(0.022);
        s.add_mouse_delta(1.0, 0.0);
        assert!(
            s.view_angles().yaw < 0.0,
            "one pixel right turns right, so yaw falls"
        );
        assert!(
            s.view_angles().yaw > -0.05,
            "one pixel must not swing the view"
        );
    }

    #[test]
    fn a_pure_diagonal_report_turns_both_axes_once() {
        let mut s = InputState::new();
        s.set_sensitivity(0.05);
        // Right and up: right falls on yaw, up falls on pitch.
        s.add_mouse_delta(100.0, -100.0);
        let a = s.view_angles();
        assert!((a.yaw + 5.0).abs() < 1e-3, "yaw {}", a.yaw);
        assert!((a.pitch + 5.0).abs() < 1e-3, "pitch {}", a.pitch);
    }

    #[test]
    fn release_all_drops_stuck_keys() {
        let mut s = held(&[Key::W, Key::Space, Key::Mouse0]);
        s.release_all();
        assert_eq!(s.build_cmd(0).forwardmove, 0.0);
        assert!(!s.build_cmd(0).is_set(Buttons::IN_JUMP));
        assert!(!s.build_cmd(0).is_set(Buttons::IN_ATTACK));
    }

    #[test]
    fn vk_codes_map_to_the_expected_keys() {
        assert_eq!(Key::from_vk(0x57), Some(Key::W));
        assert_eq!(Key::from_vk(0x20), Some(Key::Space));
        assert_eq!(Key::from_vk(0x70), Some(Key::F1));
        assert_eq!(Key::from_vk(0x7B), Some(Key::F12));
        assert_eq!(Key::from_vk(0x0D), None, "enter has no binding");
    }

    #[test]
    fn mouse_buttons_map_to_the_three_bindings() {
        assert_eq!(Key::from_mouse_button(0), Some(Key::Mouse0));
        assert_eq!(Key::from_mouse_button(1), Some(Key::Mouse1));
        assert_eq!(Key::from_mouse_button(2), Some(Key::Mouse2));
        assert_eq!(Key::from_mouse_button(3), None);
    }

    #[test]
    fn every_key_maps_to_a_distinct_slot() {
        let mut slots: Vec<usize> = Key::ALL.iter().map(|k| k.slot()).collect();
        slots.sort_unstable();
        slots.dedup();
        assert_eq!(slots.len(), Key::ALL.len());
    }
}
