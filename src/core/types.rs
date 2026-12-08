//! Small shared value types: handles, tick counters, and command buffers.

/// Server tick counter. Source's `tickcount` lives in the server DLL.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TickCount(pub u32);

impl TickCount {
    #[inline]
    pub fn value(self) -> u32 {
        self.0
    }

    #[inline]
    pub fn advance(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(1);
        self.0
    }
}

/// Player slot index, 0..MAX_PLAYERS.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlayerId(pub u8);

impl PlayerId {
    pub const MAX_PLAYERS: usize = 16;

    #[inline]
    pub fn index(self) -> usize {
        self.0 as usize
    }

    pub fn is_valid(self) -> bool {
        (self.0 as usize) < Self::MAX_PLAYERS
    }
}

/// An entity index in the world. Index 0 is the worldspawn, matching Source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityId(pub u16);

impl EntityId {
    pub const WORLD: EntityId = EntityId(0);
    pub const INVALID: EntityId = EntityId(u16::MAX);

    #[inline]
    pub fn is_world(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub fn is_valid(self) -> bool {
        self.0 != u16::MAX
    }
}

/// Console command button bits, mirroring Source's `CUserCmd::nButtons`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Buttons(pub u32);

impl Buttons {
    pub const IN_ATTACK: u32 = 1 << 0;
    pub const IN_JUMP: u32 = 1 << 1;
    pub const IN_DUCK: u32 = 1 << 2;
    pub const IN_FORWARD: u32 = 1 << 3;
    pub const IN_BACK: u32 = 1 << 4;
    pub const IN_USE: u32 = 1 << 5;
    pub const IN_MOVELEFT: u32 = 1 << 6;
    pub const IN_MOVERIGHT: u32 = 1 << 7;
    pub const IN_MOVEFORWARD: u32 = 1 << 8;
    pub const IN_MOVEBACK: u32 = 1 << 9;
    pub const IN_ATTACK2: u32 = 1 << 10;
    pub const IN_RELOAD: u32 = 1 << 11;
    pub const IN_SPEED: u32 = 1 << 12;

    #[inline]
    pub fn is_set(self, bit: u32) -> bool {
        self.0 & bit != 0
    }

    #[inline]
    pub fn set(&mut self, bit: u32) {
        self.0 |= bit;
    }

    #[inline]
    pub fn clear(&mut self, bit: u32) {
        self.0 &= !bit;
    }
}

/// One client input sample, the analogue of Source's `CUserCmd`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UserCmd {
    /// Button bits held during this tick.
    pub buttons: Buttons,
    /// Movement wish vector in local XY, magnitude clamped to 1.
    pub forwardmove: f32,
    pub sidemove: f32,
    pub upmove: f32,
    /// Aim angles requested this tick.
    pub viewangles: crate::math::QAngle,
    /// Sequence number for client prediction.
    pub sequence: u32,
}

impl UserCmd {
    pub fn new(buttons: Buttons, forwardmove: f32, sidemove: f32, upmove: f32) -> Self {
        Self {
            buttons,
            forwardmove,
            sidemove,
            upmove,
            viewangles: crate::math::QAngle::ZERO,
            sequence: 0,
        }
    }

    #[inline]
    pub fn is_set(&self, bit: u32) -> bool {
        self.buttons.is_set(bit)
    }

    /// Flat 2D wish direction from the movement axes, normalized to wishspeed.
    pub fn wish_dir(
        &self,
        forward: crate::math::Vec3,
        right: crate::math::Vec3,
    ) -> crate::math::Vec3 {
        let f = forward * self.forwardmove;
        let r = right * self.sidemove;
        (f + r).normalize_or_zero()
    }

    /// The command in the seven floats the wire format and the client ABI share.
    ///
    /// The order is buttons, forward, side, up, then pitch, yaw, roll: the same
    /// layout `client_tick` reads, so the launcher hands a command straight over
    /// without repacking it in two places. Buttons go out as a float because a
    /// host outside Rust has no integer type to promise the width of.
    pub fn as_floats(&self) -> [f32; 7] {
        [
            self.buttons.0 as f32,
            self.forwardmove,
            self.sidemove,
            self.upmove,
            self.viewangles.pitch,
            self.viewangles.yaw,
            self.viewangles.roll,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buttons_set_and_clear() {
        let mut b = Buttons::default();
        assert!(!b.is_set(Buttons::IN_JUMP));
        b.set(Buttons::IN_JUMP);
        assert!(b.is_set(Buttons::IN_JUMP));
        b.clear(Buttons::IN_JUMP);
        assert!(!b.is_set(Buttons::IN_JUMP));
    }

    #[test]
    fn wish_dir_is_unit_length() {
        let cmd = UserCmd::new(Buttons::default(), 1.0, 0.0, 0.0);
        let d = cmd.wish_dir(crate::math::vec3::FORWARD, crate::math::vec3::RIGHT);
        assert!((d.length() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn tickcount_advances() {
        let mut t = TickCount::default();
        assert_eq!(t.advance(), 1);
        assert_eq!(t.value(), 1);
    }
}
