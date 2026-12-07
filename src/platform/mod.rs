//! `vstdlib` equivalent: windowing, timing and input.
//!
//! Nothing above this layer imports `windows::Win32`, so the simulation and the
//! renderer can be exercised headless in tests.

pub mod audio;
pub mod clock;
pub mod input;
pub mod mouse;
pub mod window;

pub use audio::{Sound, SoundId, SoundLibrary, SoundSystem, SAMPLE_RATE};
pub use clock::{TickClock, DEFAULT_MAX_TICKS_PER_FRAME};
pub use input::{InputState, Key, DEFAULT_SENSITIVITY, MAX_PITCH};
pub use mouse::{CursorLock, REENTER_LIMIT};
pub use window::{raise, ungrab_cursor, FrameEvents, TypedKey, Window};

