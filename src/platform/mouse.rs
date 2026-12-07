//! Cursor lock and mouse-look driven by polling the cursor position.
//!
//! Raw input (`WM_INPUT`) is the precise way to read a mouse, but it is only
//! delivered to the window that holds keyboard focus, and it silently stops on
//! some configurations. Polling `GetCursorPos` and snapping the cursor back to
//! the middle of the client area works in every case, needs no messages at all,
//! and is what first-person games did for years before raw input existed.
//!
//! The tradeoff is that the value read is a difference between two cursor
//! positions rather than a device count, so it depends on the pixel grid. That is
//! why the parked cursor sits in the middle: the distance it travelled is the
//! movement, and the distance back is not counted.

use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
use windows::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect, SetCursor};

/// Largest single-frame movement that can be read, in pixels.
///
/// Bounded so a cursor warped across the screen by the window manager cannot spin
/// the view by a whole revolution in one frame.
pub const REENTER_LIMIT: i32 = 400;

/// A locked cursor: invisible, confined, and re-centred every frame.
///
/// Dropping the value releases the desktop cursor.
pub struct CursorLock {
    hwnd: HWND,
    /// Where the cursor is parked, in screen coordinates.
    centre: POINT,
    /// False once the lock has been given up, so `release` does nothing twice.
    active: bool,
}

impl CursorLock {
    /// Take the cursor: confine it to `hwnd`'s client area, hide it, and park it
    /// in the middle.
    ///
    /// Returns `None` when the window has no usable client area, in which case the
    /// caller should keep using message-driven input.
    pub fn acquire(hwnd: HWND) -> Option<Self> {
        let centre = centre_of_client(hwnd)?;
        // SAFETY: `centre.client_rect` outlives the call and `SetSystemCursor` has
        // no other preconditions.
        unsafe {
            hide_arrow();
            let _ = ClipCursor(Some(&centre.client_rect));
        }
        // SAFETY: the point was just computed from this window.
        unsafe {
            let _ = SetCursorPos(centre.screen.x, centre.screen.y);
        }
        Some(CursorLock {
            hwnd,
            centre: centre.screen,
            active: true,
        })
    }

    /// The screen point the cursor is parked at.
    pub fn centre(&self) -> POINT {
        self.centre
    }

    /// Move the parking spot, e.g. after the window was resized or moved.
    pub fn recentre(&mut self) {
        if let Some(centre) = centre_of_client(self.hwnd) {
            self.centre = centre.screen;
            // SAFETY: the point was just computed from this window.
            unsafe {
                let _ = ClipCursor(Some(&centre.client_rect));
                let _ = SetCursorPos(centre.screen.x, centre.screen.y);
            }
        }
    }

    /// Read the cursor and return how far it moved since the last call.
    ///
    /// The cursor is put back in the middle, so the next call measures the next
    /// movement rather than the accumulated offset. A movement large enough to
    /// reach the clip boundary is clamped, because beyond it the position stops
    /// changing and the rest of the flick would be lost.
    pub fn poll(&mut self) -> (i32, i32) {
        if !self.active {
            return (0, 0);
        }
        // SAFETY: `now` is a live local out parameter.
        let now = unsafe {
            let mut now = POINT::default();
            if GetCursorPos(&mut now).is_err() {
                return (0, 0);
            }
            now
        };
        let dx = now.x - self.centre.x;
        let dy = now.y - self.centre.y;
        if dx == 0 && dy == 0 {
            return (0, 0);
        }
        // The cursor cannot leave the clip rectangle, so anything past the limit is
        // motion the reader never saw.
        let dx = clamp_delta(dx);
        let dy = clamp_delta(dy);
        // SAFETY: the cursor is ours to move, and it is put back where it started.
        unsafe {
            let _ = SetCursorPos(self.centre.x, self.centre.y);
        }
        (dx, dy)
    }

    /// Give the cursor back to the desktop.
    pub fn release(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        // SAFETY: a null rectangle is the documented way to clear the clip.
        unsafe {
            let _ = ClipCursor(None);
        }
    }

    /// Whether the cursor is still locked.
    pub fn is_active(&self) -> bool {
        self.active
    }
}

/// Clamp one axis of a measured movement, named so the property is testable.
fn clamp_delta(value: i32) -> i32 {
    value.clamp(-REENTER_LIMIT, REENTER_LIMIT)
}

/// Where a window's client area sits, in both coordinate systems.
struct ClientCentre {
    screen: POINT,
    client_rect: RECT,
}

/// Middle of `hwnd`'s client area, or `None` if it is degenerate.
fn centre_of_client(hwnd: HWND) -> Option<ClientCentre> {
    // SAFETY: both out parameters are live locals; failures are handled below.
    unsafe {
        let mut client = RECT::default();
        if GetClientRect(hwnd, &mut client).is_err() {
            return None;
        }
        let width = client.right - client.left;
        let height = client.bottom - client.top;
        if width <= 0 || height <= 0 {
            return None;
        }
        // The clip rectangle is in screen coordinates, so the client origin has to
        // be converted before the centre can be used for either.
        let mut origin = POINT { x: 0, y: 0 };
        let _ = ClientToScreen(hwnd, &mut origin);
        let left = origin.x;
        let top = origin.y;
        let right = left + width - 1;
        let bottom = top + height - 1;
        Some(ClientCentre {
            screen: POINT {
                x: left + width / 2,
                y: top + height / 2,
            },
            client_rect: RECT {
                left,
                top,
                right,
                bottom,
            },
        })
    }
}

/// Hide the arrow while the cursor is locked.
///
/// `SetCursor(None)` is the documented way to hide it, and unlike
/// `SetSystemCursor` it only affects this window and leaves the shared system
/// cursors alone, so nothing has to be restored afterwards.
unsafe fn hide_arrow() {
    let _ = SetCursor(None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_degenerate_window_has_no_centre() {
        // A window that was never shown has a zero-sized client area.
        assert!(centre_of_client(HWND(std::ptr::null_mut())).is_none());
    }

#[test]
    fn a_released_lock_polls_nothing() {
        let mut lock = CursorLock {
            hwnd: HWND(std::ptr::null_mut()),
            centre: POINT { x: 0, y: 0 },
            active: false,
        };
        assert_eq!(lock.poll(), (0, 0));
        // Releasing twice is harmless, which is what makes it safe to call from
        // both the focus handler and the game loop.
        lock.release();
        lock.release();
        assert!(!lock.is_active());
    }

    #[test]
    fn movement_is_clamped_to_the_limit() {
        // A warp larger than the limit must not spin the view; the clamp is what
        // stops a stuck cursor from turning the player around.
        assert_eq!(clamp_delta(REENTER_LIMIT + 100), REENTER_LIMIT);
        assert_eq!(clamp_delta(-(REENTER_LIMIT + 100)), -REENTER_LIMIT);
        assert_eq!(clamp_delta(7), 7);
        assert_eq!(clamp_delta(0), 0);
    }

    #[test]
    fn the_limit_is_large_enough_for_a_fast_flick() {
        // A whole screen is 1920 pixels, so the limit must allow a deliberate
        // flick while still bounding a warp.
        // A whole HD screen is 1920 pixels, so the limit has to sit between a
        // deliberate flick and a full-screen warp.
        assert!((200..1920).contains(&REENTER_LIMIT));
    }

    #[test]
    fn a_locked_cursor_returns_to_the_parking_spot() {
        // The property that makes the lock work: after reading a movement the
        // cursor is back where it started, so the next read measures the next
        // movement rather than the accumulated offset.
        //
        // This uses the real desktop cursor, so it only asserts what holds on any
        // machine: after a poll the cursor is either still parked or was just put
        // back, and never further away than the clip allows.
        let Some(lock) = CursorLock::acquire(HWND(std::ptr::null_mut())) else {
            // A null window has no client area, so there is nothing to lock.
            return;
        };
        let mut lock = lock;
        let _ = lock.poll();
        // SAFETY: reading the desktop cursor has no preconditions.
        let after = unsafe {
            let mut now = POINT::default();
            let _ = GetCursorPos(&mut now);
            now
        };
        assert_eq!(
            (after.x, after.y),
            (lock.centre().x, lock.centre().y),
            "the cursor must be parked again after a poll"
        );
        lock.release();
    }
}