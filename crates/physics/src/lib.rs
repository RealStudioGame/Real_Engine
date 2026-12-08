//! The `physics` subsystem, loaded as `physics.dll` by the launcher.
//!
//! The engine's own collision code is a swept-box solver written in Rust. This
//! module is the replacement path: it wraps [Jolt Physics] through the `oxijolt`
//! bindings and exposes it behind the same kind of plain C ABI as `client.dll`
//! and `server.dll`. Nothing here crosses the boundary except integers, floats
//! and caller-owned byte buffers, so the module can be loaded by a host that was
//! not built by this Rust compiler.
//!
//! # What is actually here
//!
//! This is the loadable backend, not yet the engine's simulation loop. It proves
//! the whole chain works: the archive links, a Jolt world is created, a body
//! falls under gravity, the solver steps it, and the resting position comes back
//! across the ABI. The launcher runs [`physics_self_test`] at startup and prints
//! the result, so a broken physics build is reported as a line in the console
//! instead of a crash on the first map.
//!
//! # Interface
//!
//! | symbol                          | meaning                                  |
//! |---------------------------------|------------------------------------------|
//! | `physics_interface_version`     | `major << 16 \| minor`, currently 1.0    |
//! | `physics_backend_name`          | UTF-8 name of the backend                |
//! | `physics_jolt_version`          | Jolt version, `major << 16 \| minor`     |
//! | `physics_self_test`             | run the falling-box check: 0 is success  |
//! | `physics_last_resting_height`   | box centre height from the last run      |
//! | `physics_last_error`            | why the last self test failed, as UTF-8  |
//!
//! # Building on Windows
//!
//! `oxijolt` links Jolt from its release archive when it can prove the archive's
//! MSVC toolset matches the linker. A Cargo config that sets
//! `target.x86_64-pc-windows-msvc.linker = "rust-lld.exe"` hides that toolset, so
//! the build falls back to compiling Jolt's C++ sources with CMake. `build.ps1`
//! passes the installed `link.exe` as a one-off override for this crate, which
//! keeps the fast prebuilt path without changing the engine's own linker.
//!
//! [Jolt Physics]: https://github.com/jrouwe/JoltPhysics

use std::sync::{Mutex, OnceLock};

use oxijolt::prelude::math::*;
use oxijolt::prelude::*;

/// Version of this module's interface, packed as `major << 16 | minor`.
///
/// Major 1 is the first version that exports anything at all, so a host that
/// compares majors can tell a stale DLL from a missing one.
const PHYSICS_INTERFACE_MAJOR: u32 = 1;
const PHYSICS_INTERFACE_MINOR: u32 = 0;

/// Jolt Physics release this backend links.
///
/// Reported separately from the interface version because it is Jolt's number,
/// not ours: upgrading the physics library must not look like an interface break
/// to a host that only implements the calls below.
const JOLT_VERSION_MAJOR: u32 = 5;
const JOLT_VERSION_MINOR: u32 = 6;

const BACKEND_NAME: &str = "Jolt Physics 5.6.0";

/// Why the last self test failed, or `None` after a successful run.
///
/// A status code alone cannot say which stage failed, and a host printing
/// `-3` learns nothing. The message is kept here so the launcher can show the
/// reason without the ABI passing a `String` across.
static LAST_ERROR: OnceLock<Mutex<Option<String>>> = OnceLock::new();

/// Box centre height from the last successful self test, as raw `f32` bits.
///
/// An `AtomicU32` rather than a mutex: the value is written once per run and read
/// by a text report, and `f32` has no atomic type on stable Rust.
static LAST_RESTING_HEIGHT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(f32::NAN.to_bits());

fn last_error() -> &'static Mutex<Option<String>> {
    LAST_ERROR.get_or_init(|| Mutex::new(None))
}

fn record_error(message: Option<String>) {
    if let Ok(mut slot) = last_error().lock() {
        *slot = message;
    }
}

/// Interface version, for the loader's compatibility check.
#[no_mangle]
pub extern "C" fn physics_interface_version() -> u32 {
    (PHYSICS_INTERFACE_MAJOR << 16) | PHYSICS_INTERFACE_MINOR
}

/// Major version alone, which is what a host should compare.
#[no_mangle]
pub extern "C" fn physics_interface_major() -> u32 {
    PHYSICS_INTERFACE_MAJOR
}

/// Jolt's own version, packed the same way as the interface version.
#[no_mangle]
pub extern "C" fn physics_jolt_version() -> u32 {
    (JOLT_VERSION_MAJOR << 16) | JOLT_VERSION_MINOR
}

/// Copy the backend name into `out` as UTF-8, returning its byte length.
///
/// Returns 0 for a null buffer or a zero capacity, which lets a host probe the
/// length first the same way it does for the engine's map names.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn physics_backend_name(out: *mut u8, capacity: u32) -> u32 {
    // SAFETY: the caller promised a writable buffer of `capacity` bytes.
    unsafe { write_text(BACKEND_NAME, out, capacity) }
}

/// Copy the last self-test error into `out` as UTF-8, returning its byte length.
///
/// A successful run leaves an empty string, so a host can call this
/// unconditionally after [`physics_self_test`].
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn physics_last_error(out: *mut u8, capacity: u32) -> u32 {
    let message = last_error()
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default();
    // SAFETY: the caller promised a writable buffer of `capacity` bytes.
    unsafe { write_text(&message, out, capacity) }
}

/// Box centre height measured by the last successful self test.
///
/// Returns `NaN` before any run, so a host can tell "not run" from "resting at
/// zero". The expected value is 0.5: a unit box dropped on a floor whose surface
/// is at `y = 0` comes to rest with its centre half a box above it.
#[no_mangle]
pub extern "C" fn physics_last_resting_height() -> f32 {
    f32::from_bits(
        LAST_RESTING_HEIGHT.load(std::sync::atomic::Ordering::Relaxed),
    )
}

/// Run a falling-box simulation through Jolt.
///
/// A static floor and a dynamic unit box are created, the world is stepped for
/// five simulated seconds, and the box's final height is checked against the
/// resting height. This exercises the parts a real simulation needs: shape
/// creation, body creation, gravity, collision detection, the solver and body
/// state read-back.
///
/// Returns 0 on success. Every failure is a negative stage code, and
/// [`physics_last_error`] carries the readable reason:
///
/// | code | stage                                                   |
/// |------|---------------------------------------------------------|
/// | -1   | creating the Jolt world                                 |
/// | -2   | creating a shape                                        |
/// | -3   | creating a body                                         |
/// | -4   | stepping the world                                      |
/// | -5   | reading a body back                                     |
/// | -6   | the box did not settle where a floor should put it      |
#[no_mangle]
pub extern "C" fn physics_self_test() -> i32 {
    match run_self_test() {
        Ok(height) => {
            LAST_RESTING_HEIGHT.store(height.to_bits(), std::sync::atomic::Ordering::Relaxed);
            record_error(None);
            0
        }
        Err(failure) => {
            LAST_RESTING_HEIGHT.store(f32::NAN.to_bits(), std::sync::atomic::Ordering::Relaxed);
            record_error(Some(failure.message));
            failure.code
        }
    }
}

/// A self-test failure with the ABI code and the text a host shows a player.
struct Failure {
    code: i32,
    message: String,
}

impl Failure {
    fn new(code: i32, stage: &str, error: impl std::fmt::Display) -> Self {
        Failure {
            code,
            message: format!("{stage}: {error}"),
        }
    }
}

/// The simulation behind [`physics_self_test`], written with `?` so each stage
/// names the code it reports.
fn run_self_test() -> Result<f32, Failure> {
    let mut world = PhysicsWorld::new(WorldSettings::default())
        .map_err(|error| Failure::new(-1, "creating the Jolt world", error))?;

    // A wide, thick floor whose top surface is exactly at y = 0.
    let floor_shape = Shape::new_box(Vec3::new(20.0, 1.0, 20.0))
        .map_err(|error| Failure::new(-2, "creating the floor shape", error))?;
    let floor = BodySettings::new_static().position(RVec3::new(0.0, -1.0, 0.0));
    world
        .create_body(&floor_shape, &floor)
        .map_err(|error| Failure::new(-3, "creating the floor body", error))?;

    // A unit cube, dropped from three metres, so there is real travel to solve.
    let box_shape = Shape::new_box(Vec3::new(0.5, 0.5, 0.5))
        .map_err(|error| Failure::new(-2, "creating the box shape", error))?;
    let falling = BodySettings::new_dynamic().position(RVec3::new(0.0, 3.0, 0.0));
    let body = world
        .create_body(&box_shape, &falling)
        .map_err(|error| Failure::new(-3, "creating the box body", error))?;

    // Five seconds at the engine's own simulation rate. A box that falls three
    // metres reaches the floor in under a second; the rest is settling time, and
    // enough that a solver that never resolves the contact shows up as a box
    // still passing through the floor.
    for _ in 0..300 {
        let report = world
            .step(1.0 / 60.0)
            .map_err(|error| Failure::new(-4, "stepping the world", error))?;
        // A step that ran but dropped work is a solver budget problem, not a
        // collision result. Failing here keeps the self test honest: a box that
        // only landed because the step was truncated would report success.
        if !report.is_complete() {
            return Err(Failure {
                code: -4,
                message: "the solver did not finish within its step budget".to_string(),
            });
        }
    }

    let height = world
        .body(body)
        .map_err(|error| Failure::new(-5, "reading the box back", error))?
        .position()
        .y;

    // The solver has tolerances and the box may rock before it sleeps, so the
    // check is a band around the geometric answer, not an equality.
    if !(0.4..=0.6).contains(&height) {
        return Err(Failure {
            code: -6,
            message: format!(
                "the box settled at y = {height:.3}, but a unit box on a floor at y = 0 should rest at 0.5"
            ),
        });
    }
    Ok(height)
}

/// Write `text` into a caller-owned buffer as UTF-8, NUL-terminated.
///
/// The length returned excludes the NUL. A cut is moved back to a character
/// boundary so a host decoding the buffer never sees half a code point.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
unsafe fn write_text(text: &str, out: *mut u8, capacity: u32) -> u32 {
    if out.is_null() || capacity == 0 {
        return 0;
    }
    let capacity = capacity as usize;
    let bytes = text.as_bytes();
    let mut length = bytes.len().min(capacity.saturating_sub(1));
    while length > 0 && !text.is_char_boundary(length) {
        length -= 1;
    }
    // SAFETY: the caller promised `capacity` writable bytes, and `length` is
    // below it, so the text and its terminator both land inside the buffer.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, length);
        *out.add(length) = 0;
    }
    length as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(out: &[u8], written: u32) -> String {
        String::from_utf8(out[..written as usize].to_vec()).expect("valid utf-8")
    }

    #[test]
    fn the_interface_is_major_one_and_reports_itself() {
        assert_eq!(physics_interface_major(), 1);
        assert_eq!(physics_interface_version(), 1 << 16);
    }

    #[test]
    fn the_backend_names_jolt() {
        let mut out = [0u8; 64];
        // SAFETY: `out` is a writable 64-byte buffer.
        let length = unsafe { physics_backend_name(out.as_mut_ptr(), out.len() as u32) };
        assert!(read(&out, length).contains("Jolt"));
    }

    #[test]
    fn the_jolt_version_is_the_one_the_backend_names() {
        let version = physics_jolt_version();
        assert_eq!(version >> 16, 5);
        assert_eq!(version & 0xffff, 6);
    }

    #[test]
    fn a_null_buffer_is_refused() {
        // SAFETY: passing null is explicitly allowed and must not write.
        assert_eq!(unsafe { physics_backend_name(std::ptr::null_mut(), 16) }, 0);
        // SAFETY: same contract for the error text.
        assert_eq!(unsafe { physics_last_error(std::ptr::null_mut(), 16) }, 0);
    }

    #[test]
    fn the_falling_box_comes_to_rest_on_the_floor() {
        // The one test that proves the Jolt archive is linked and solving: this
        // fails to build if the native library is missing and returns -6 if the
        // solver runs but does not collide.
        let code = physics_self_test();
        assert_eq!(code, 0, "self test failed: {code}");
        let height = physics_last_resting_height();
        assert!(
            (0.4..=0.6).contains(&height),
            "resting height was {height}"
        );
    }

    #[test]
    fn a_successful_run_clears_the_error_text() {
        assert_eq!(physics_self_test(), 0);
        let mut out = [0xffu8; 8];
        // SAFETY: `out` is a writable 8-byte buffer.
        let length = unsafe { physics_last_error(out.as_mut_ptr(), out.len() as u32) };
        assert_eq!(length, 0);
        assert_eq!(read(&out, length), "");
    }
}
