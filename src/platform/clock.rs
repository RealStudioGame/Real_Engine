//! Fixed-rate simulation clock.
//!
//! Source does not tie the simulation to the display refresh: the client samples
//! input and the host runs whole simulation ticks, keeping a fractional
//! remainder for render interpolation. This module is that accumulator, with no
//! Windows dependency so the timing rules can be unit tested.

/// Number of ticks a single long frame is allowed to run before the engine
/// starts dropping simulation time. Without this a debugger breakpoint or a
/// loading hitch produces a burst of ticks that takes even longer to catch up.
pub const DEFAULT_MAX_TICKS_PER_FRAME: u32 = 10;

/// Accumulator that turns real elapsed time into whole simulation ticks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TickClock {
    interval: f32,
    max_ticks: u32,
    accumulator: f32,
    ticks: u32,
    alpha: f32,
    frames: u64,
    dropped_ticks: u64,
}

impl Default for TickClock {
    fn default() -> Self {
        Self::new(66.0)
    }
}

impl TickClock {
    /// Build a clock running at `tickrate` ticks per second.
    ///
    /// # Panics
    /// Panics if `tickrate` is not finite and positive.
    pub fn new(tickrate: f32) -> Self {
        assert!(
            tickrate.is_finite() && tickrate > 0.0,
            "tickrate must be > 0"
        );
        Self {
            interval: 1.0 / tickrate,
            max_ticks: DEFAULT_MAX_TICKS_PER_FRAME,
            accumulator: 0.0,
            ticks: 0,
            alpha: 0.0,
            frames: 0,
            dropped_ticks: 0,
        }
    }

    /// Seconds one tick represents.
    #[inline]
    pub fn interval(&self) -> f32 {
        self.interval
    }

    #[inline]
    pub fn tickrate(&self) -> f32 {
        1.0 / self.interval
    }

    /// Change the tick rate, keeping the pending remainder so the rate can be
    /// raised or lowered mid-game without losing already accumulated time.
    pub fn set_tickrate(&mut self, tickrate: f32) {
        assert!(
            tickrate.is_finite() && tickrate > 0.0,
            "tickrate must be > 0"
        );
        self.interval = 1.0 / tickrate;
    }

    /// Clamp on how many ticks one call to [`TickClock::advance`] may return.
    pub fn set_max_ticks_per_frame(&mut self, max_ticks: u32) {
        self.max_ticks = max_ticks.max(1);
    }

    /// Feed real elapsed seconds and return how many simulation ticks to run.
    ///
    /// Ticks beyond [`TickClock::set_max_ticks_per_frame`] are discarded and
    /// counted in [`TickClock::dropped_ticks`] so the netcode can tell a stutter
    /// apart from genuine lag.
    pub fn advance(&mut self, elapsed: f32) -> u32 {
        self.frames = self.frames.wrapping_add(1);
        self.ticks = 0;

        if !elapsed.is_finite() || elapsed <= 0.0 {
            return 0;
        }

        // Clamp first: a huge elapsed value must not spend the rest of the session
        // catching up, it should be reported as dropped time.
        let budget = self.interval * self.max_ticks as f32;
        if elapsed > budget {
            self.dropped_ticks = self.dropped_ticks.wrapping_add(1);
            self.accumulator = 0.0;
            self.alpha = 0.0;
            return 0;
        }

        self.accumulator += elapsed;
        while self.accumulator >= self.interval {
            self.accumulator -= self.interval;
            self.ticks += 1;
        }

        // Remainder relative to a whole tick, for render interpolation.
        self.alpha = (self.accumulator / self.interval).clamp(0.0, 1.0);
        self.ticks
    }

    /// Ticks returned by the most recent [`TickClock::advance`].
    #[inline]
    pub fn ticks_last_frame(&self) -> u32 {
        self.ticks
    }

    /// Fraction of a tick left over, in `0.0..=1.0`.
    #[inline]
    pub fn alpha(&self) -> f32 {
        self.alpha
    }

    /// Time left in the accumulator, in seconds.
    #[inline]
    pub fn pending(&self) -> f32 {
        self.accumulator
    }

    /// Frames fed into [`TickClock::advance`] so far.
    #[inline]
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Frames whose overrun was discarded instead of simulated.
    #[inline]
    pub fn dropped_ticks(&self) -> u64 {
        self.dropped_ticks
    }

    /// Drop the pending remainder and the interpolation alpha.
    pub fn reset(&mut self) {
        self.accumulator = 0.0;
        self.ticks = 0;
        self.alpha = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock() -> TickClock {
        TickClock::new(66.0)
    }

    #[test]
    fn interval_is_one_over_tickrate() {
        let c = TickClock::new(50.0);
        assert!((c.interval() - 0.02).abs() < 1e-6);
        assert!((c.tickrate() - 50.0).abs() < 1e-3);
    }

    #[test]
    fn no_elapsed_time_runs_no_ticks() {
        let mut c = clock();
        assert_eq!(c.advance(0.0), 0);
        assert_eq!(c.advance(-1.0), 0);
        assert_eq!(c.advance(f32::NAN), 0);
        assert_eq!(c.frames(), 3);
    }

    #[test]
    fn a_full_interval_runs_exactly_one_tick() {
        let mut c = clock();
        assert_eq!(c.advance(c.interval()), 1);
        assert!(c.pending() < 1e-6);
    }

    #[test]
    fn ticks_accumulate_across_small_frames() {
        let mut c = clock();
        // Ten frames of a tenth of a tick each should add up to one tick.
        let mut total = 0;
        for _ in 0..10 {
            total += c.advance(c.interval() / 10.0);
        }
        assert_eq!(total, 1);
    }

    #[test]
    fn several_ticks_can_land_in_one_frame() {
        let mut c = clock();
        assert_eq!(c.advance(c.interval() * 3.0), 3);
        assert_eq!(c.ticks_last_frame(), 3);
    }

    #[test]
    fn alpha_is_the_fraction_of_a_tick_left_over() {
        let mut c = clock();
        c.advance(c.interval() * 0.5);
        assert!((c.alpha() - 0.5).abs() < 1e-4, "alpha={}", c.alpha());
        c.advance(c.interval() * 0.5);
        assert!(c.alpha() < 1e-4, "alpha={}", c.alpha());
    }

    #[test]
    fn a_long_stall_is_dropped_instead_of_caught_up() {
        let mut c = clock();
        c.set_max_ticks_per_frame(5);
        assert_eq!(c.advance(10.0), 0);
        assert_eq!(c.dropped_ticks(), 1);
        assert!(c.pending() < 1e-6);
        // The clock keeps working normally afterwards.
        assert_eq!(c.advance(c.interval()), 1);
    }

    #[test]
    fn max_ticks_is_honoured_at_the_budget_edge() {
        let mut c = clock();
        c.set_max_ticks_per_frame(4);
        assert_eq!(c.advance(c.interval() * 4.0), 4);
        assert_eq!(c.dropped_ticks(), 0);
        assert_eq!(c.advance(c.interval() * 4.0001), 0);
        assert_eq!(c.dropped_ticks(), 1);
    }

    #[test]
    fn changing_tickrate_keeps_pending_time() {
        let mut c = clock();
        c.advance(c.interval() * 0.5);
        let pending = c.pending();
        c.set_tickrate(100.0);
        assert!((c.pending() - pending).abs() < 1e-6);
        assert!((c.interval() - 0.01).abs() < 1e-6);
    }

    #[test]
    fn reset_clears_the_remainder() {
        let mut c = clock();
        c.advance(c.interval() * 0.9);
        c.reset();
        assert!(c.pending() < 1e-6);
        assert!(c.alpha() < 1e-6);
    }

    #[test]
    #[should_panic(expected = "tickrate must be > 0")]
    fn zero_tickrate_is_rejected() {
        TickClock::new(0.0);
    }
}
