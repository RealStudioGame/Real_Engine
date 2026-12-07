//! The `map` command: asking the frame loop for a different world.
//!
//! A console command is a plain function with no handle on the renderer, so it
//! cannot rebuild the world itself. It leaves the name here instead, and the frame
//! loop takes it on the next tick. That is the same shape Source uses for `map`,
//! and it has the useful property that a command typed while a frame is in flight
//! cannot pull geometry out from under the renderer mid-draw.

use std::sync::Mutex;

/// The map the frame loop has been asked for, if any.
static PENDING: Mutex<Option<String>> = Mutex::new(None);

/// The map whose geometry is on the GPU right now.
///
/// Separate from [`PENDING`] because a request is a wish and this is a fact: the
/// console has to be able to say what is loaded even while something else is on
/// its way, and after a failed upload.
static LOADED: Mutex<Option<String>> = Mutex::new(None);

/// Ask for `name` to be loaded on the next frame.
///
/// A second request before the first is served replaces it: a player who types
/// `map de_a` then `map de_b` wants `de_b`, and loading both would flash a world
/// nobody asked to see.
pub fn request(name: &str) {
    let name = name.trim();
    let mut pending = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if name.is_empty() {
        // An empty name has nothing to load, so it clears a pending request
        // rather than queueing a broken one.
        *pending = None;
    } else {
        *pending = Some(name.to_string());
    }
}

/// Take the pending request, if there is one.
pub fn take() -> Option<String> {
    let mut pending = PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    pending.take()
}

/// The map that has been asked for but not loaded yet.
///
/// Only tests need this: the console reports [`loaded`], because a request is a
/// wish and the player deserves to be told what is actually there.
#[cfg(test)]
pub fn current_name() -> Option<String> {
    PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

/// Record that `name` is now the world on screen.
pub fn set_loaded(name: &str) {
    let mut loaded = LOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    *loaded = Some(name.to_string());
}

/// The map on screen, which is `None` only before the first one is loaded.
pub fn loaded() -> Option<String> {
    LOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests share one process-wide slot, so they run one at a time.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn alone() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *PENDING.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *LOADED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        guard
    }

    #[test]
    fn nothing_is_requested_until_something_is() {
        let _lock = alone();
        assert_eq!(take(), None);
        assert_eq!(current_name(), None);
    }

    #[test]
    fn a_request_is_taken_once_and_then_gone() {
        let _lock = alone();
        request("test_hall");
        assert_eq!(current_name().as_deref(), Some("test_hall"));
        assert_eq!(take().as_deref(), Some("test_hall"));
        // Taking it again must not reload it every frame.
        assert_eq!(take(), None);
    }

    #[test]
    fn a_later_request_replaces_an_earlier_one() {
        let _lock = alone();
        request("de_a");
        request("de_b");
        // One world per request: loading both would flash a map nobody chose.
        assert_eq!(take().as_deref(), Some("de_b"));
        assert_eq!(take(), None);
    }

    #[test]
    fn an_empty_name_clears_the_request_rather_than_queuing_nothing() {
        let _lock = alone();
        request("de_a");
        request("   ");
        assert_eq!(take(), None);
    }

    #[test]
    fn surrounding_space_is_ignored() {
        let _lock = alone();
        request("  test_hall  ");
        assert_eq!(take().as_deref(), Some("test_hall"));
    }

    #[test]
    fn a_name_with_an_extension_is_accepted_as_written() {
        let _lock = alone();
        // `map test_hall.map` is what a player copies out of a directory listing,
        // and the loader appends nothing when there is already an extension.
        request("test_hall.map");
        assert_eq!(take().as_deref(), Some("test_hall.map"));
    }

    #[test]
    fn a_request_is_not_the_same_as_a_loaded_map() {
        let _lock = alone();
        assert_eq!(loaded(), None, "nothing is loaded until it is");
        request("de_a");
        // The console has to be able to report the world on screen while something
        // else is on its way, or it would answer with a map nobody is standing in.
        assert_eq!(loaded(), None);
        assert_eq!(take().as_deref(), Some("de_a"));
        assert_eq!(loaded(), None, "taking the request is not loading it");
        set_loaded("de_a");
        assert_eq!(loaded().as_deref(), Some("de_a"));
    }

    #[test]
    fn a_failed_reload_leaves_the_loaded_map_alone() {
        let _lock = alone();
        set_loaded("de_good");
        // Asking for a map that cannot be uploaded must not overwrite the record
        // of the one that is still on screen.
        request("de_broken");
        assert_eq!(loaded().as_deref(), Some("de_good"));
    }
}