//! Reusable scratch buffers for the queries that run every tick.
//!
//! # Why this exists
//!
//! The broadphase queries used to build a fresh `Vec` per call:
//!
//! ```text
//! let mut hits = Vec::new();
//! self.broadphase.query(b, &mut hits);
//! ```
//!
//! That is invisible in a test and ruinous in a running game. `boxes_overlapping`
//! sits under `point_solid`, which the NPC walk calls twice per candidate step and
//! up to twenty times for somebody steering round a wall — so a room of people costs
//! hundreds of allocations a tick, each one malloc, each one freed a moment later.
//! The allocation is the cost; the vector itself is never the problem.
//!
//! # Why a pool and not one buffer
//!
//! The obvious fix is a single `thread_local` buffer, and it is wrong the moment one
//! query calls another. `trace` builds a candidate list and *then* loops over it
//! calling `sweep_hull`, and a future change that made any of those helpers query
//! the broadphase again would overwrite the list being walked. A pool hands out a
//! distinct buffer per nesting level and takes it back afterwards, so nesting works
//! without the caller knowing.
//!
//! After the first few calls the pool is warm and the steady state is zero
//! allocations: the buffers stay at the high-water mark of whatever was asked for.

use std::cell::{Cell, RefCell};

// One thread's pool of buffers, indexed by nesting depth.
thread_local! {
    static POOL: RefCell<Vec<Vec<u32>>> = const { RefCell::new(Vec::new()) };
    /// Buffers currently lent out.
    ///
    /// Tracked separately from the pool's length because a buffer leaves the pool for
    /// the duration of `body`, so the pool alone reads as one *fewer* while a query is
    /// running — which is the opposite of what a nesting check needs to see.
    static IN_FLIGHT: Cell<usize> = const { Cell::new(0) };
}

/// Run `body` with a scratch buffer, and hand the buffer back afterwards.
///
/// The buffer arrives empty and leaves empty, so the caller never has to clear it
/// and a forgotten `clear` cannot make a later query see stale brush indices.
///
/// The pool is borrowed only to take a buffer and to give it back — never across
/// `body`. Holding that borrow would make the obvious nesting case fail: `trace`
/// gathers candidates through `with`, and gathering them calls `with` again for the
/// tree's deduplicating set, which would be a second `borrow_mut` of a cell the
/// first call still held.
/// A buffer on loan, which goes back to the pool when it is dropped.
///
/// The drop is the whole point. A panic part-way through a query unwinds past the
/// code that would have returned the buffer, and a thread-local pool that lost one
/// would quietly shrink for the rest of the session — the engine gets slower every
/// time something went wrong.
struct Lent {
    buffer: Option<Vec<u32>>,
}

impl Lent {
    /// Take a buffer out of the pool, or make one if the pool is empty.
    fn take() -> Self {
        let buffer = POOL.with(|pool| pool.borrow_mut().pop().unwrap_or_default());
        IN_FLIGHT.with(|count| count.set(count.get() + 1));
        Lent {
            buffer: Some(buffer),
        }
    }

    /// The buffer, for the caller to fill.
    fn get(&mut self) -> &mut Vec<u32> {
        self.buffer
            .as_mut()
            .expect("the buffer is only taken back when this is dropped")
    }
}

impl Drop for Lent {
    fn drop(&mut self) {
        if let Some(mut buffer) = self.buffer.take() {
            buffer.clear();
            POOL.with(|pool| pool.borrow_mut().push(buffer));
            IN_FLIGHT.with(|count| count.set(count.get().saturating_sub(1)));
        }
    }
}

/// Run `body` with a scratch buffer, and hand the buffer back afterwards.
///
/// The buffer arrives empty and leaves empty, so the caller never has to clear it
/// and a forgotten `clear` cannot make a later query see stale brush indices.
///
/// The pool is borrowed only to take a buffer and to give it back — never across
/// `body`. Holding that borrow would make the obvious nesting case fail: `trace`
/// gathers candidates through `with`, and gathering them calls `with` again for the
/// tree's deduplicating set, which would be a second `borrow_mut` of a cell the
/// first call still held.
pub fn with<R>(body: impl FnOnce(&mut Vec<u32>) -> R) -> R {
    let mut lent = Lent::take();
    body(lent.get())
}

/// How many buffers are lent out on this thread right now.
///
/// Diagnostics and tests only. At rest this is zero, and inside a nested call it is
/// the nesting depth — which is the number a check like "did every buffer come back"
/// wants.
pub fn depth() -> usize {
    IN_FLIGHT.with(Cell::get)
}

/// How many buffers this thread is holding, lent out or not.
///
/// Diagnostics and tests only. Capacity is not the same question: a returned buffer
/// keeps whatever size it grew to, which is the point, so a pool that grows here is
/// healthy. What must never happen is a *lost* buffer, which shows up as this
/// number falling over time.
pub fn pooled() -> usize {
    POOL.with(|pool| pool.borrow().len())
}

/// The total capacity this thread is holding across every buffer.
///
/// Diagnostics only, and the reason it exists: a regression that started allocating
/// anyway would show up here as a pool that keeps growing rather than as a slow
/// frame.
pub fn capacity() -> usize {
    POOL.with(|pool| pool.borrow().iter().map(Vec::capacity).sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buffer_arrives_empty_and_leaves_empty() {
        let seen = with(|buffer| {
            assert!(buffer.is_empty(), "a fresh buffer must not carry state");
            buffer.extend([1, 2, 3]);
            assert_eq!(buffer.len(), 3);
            buffer.len()
        });
        assert_eq!(seen, 3);
        with(|buffer| assert!(buffer.is_empty(), "the next caller sees it cleaned"));
    }

    #[test]
    fn a_buffer_is_reused_rather_than_reallocated() {
        // Warm the pool, then prove the capacity stops growing: a caller that
        // allocated per call would show a rising total.
        with(|buffer| buffer.extend(std::iter::repeat_n(0, 512)));
        let warm = capacity();
        for _ in 0..64 {
            with(|buffer| buffer.extend(std::iter::repeat_n(0, 512)));
        }
        assert_eq!(capacity(), warm, "the same buffer should be handed back");
    }

    #[test]
    fn nested_calls_get_different_buffers() {
        // This is the case a single thread-local buffer would get wrong: the inner
        // call must not overwrite what the outer one is walking.
        with(|outer| {
            outer.extend([10, 20]);
            with(|inner| {
                inner.extend([99]);
                assert_eq!(inner.as_slice(), &[99], "the inner buffer is its own");
            });
            assert_eq!(
                outer.as_slice(),
                &[10, 20],
                "the outer buffer survived the nested call"
            );
        });
    }

    #[test]
    fn nesting_comes_back_down_afterwards() {
        let base = depth();
        with(|_| {
            assert_eq!(depth(), base + 1);
            with(|_| assert_eq!(depth(), base + 2));
            // Handed back innermost first, so the depth is restored as each returns.
            assert_eq!(depth(), base + 1);
        });
        assert_eq!(depth(), base, "every buffer was returned");
    }

    #[test]
    fn a_panic_does_not_leak_a_buffer() {
        // The pool is thread-local and long-lived, so a buffer that was not returned
        // would shrink the pool for the rest of the session. The guard's `Drop` is
        // what covers this, without anything having to catch the unwind.
        //
        // Warmed first, because the very first call legitimately takes a fresh buffer
        // and puts it back, and that is a different thing from losing one.
        with(|buffer| buffer.push(1));
        let base = depth();
        let buffers_before = pooled();
        let result = std::panic::catch_unwind(|| {
            with(|buffer| {
                buffer.extend([1, 2, 3]);
                panic!("something went wrong mid-query");
            })
        });
        assert!(result.is_err(), "the closure should have unwound");
        assert_eq!(depth(), base, "nothing is still lent out");
        assert_eq!(
            pooled(),
            buffers_before,
            "the buffer came back rather than being lost"
        );
    }

    #[test]
    fn a_returned_buffer_keeps_the_capacity_it_grew_to() {
        // The point of the pool: work done once does not reallocate forever after.
        with(|buffer| buffer.extend(std::iter::repeat_n(0, 4096)));
        let warm = capacity();
        for _ in 0..32 {
            with(|buffer| buffer.extend(std::iter::repeat_n(0, 4096)));
        }
        assert_eq!(capacity(), warm, "the grown buffer should be reused");
    }
}
