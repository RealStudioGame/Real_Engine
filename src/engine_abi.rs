//! The C ABI of `engine.dll`.
//!
//! # Why this module is its own crate
//!
//! Cargo names a `cdylib` after its library target, so the shared `real_engine`
//! crate builds `real_engine.dll` — not the `engine.dll` the module layout calls
//! for. Rather than rename the crate every other module imports, the ABI lives
//! here in a crate whose library is called `engine`, which is also where it
//! belongs: `crates/engine`, `crates/client` and `crates/server` are then the
//! three loadable files, and `real_engine` stays the single rlib they all share.
//!
//! # Why there is an ABI at all
//!
//! Without one there is no single file a host can load to ask the engine what it
//! can do, and nowhere to check that the engine and its host agree on a format.
//! This exports the handful of entry points a host genuinely needs before it can
//! start: what version this is, what the simulation rate is, which maps are
//! installed, and what colour the sky is.
//!
//! # What is deliberately not here
//!
//! Nothing that takes a Rust type across the boundary. No `Vec3`, no `MapData`, no
//! `&str`: a host written in C has no way to construct those and no way to free
//! anything we allocate. Every argument below is an integer or a float, and every
//! string comes back into a buffer the host owns. That is the same rule
//! `client.dll` follows, and it is why these entry points are so few.
//!
//! The three modules still link the engine statically, so this is an interface
//! rather than a relocation: loading `engine.dll` is how a host *checks* the
//! engine, not how it gets the code. Making the modules import their symbols from
//! this DLL at load time instead is a larger change than it looks, because every
//! `Vec3` in every signature would have to become a versioned struct passed by
//! pointer.

use crate::math::Vec3;
use crate::physics::map::SunSettings;
use crate::physics::mapfile;

/// Version of this module's interface, as `major.minor` packed into an integer.
///
/// The launcher compares it before calling anything else, so a stale DLL reports a
/// mismatch instead of returning a map list in a shape the caller misreads.
const ENGINE_INTERFACE_MAJOR: u32 = 1;
const ENGINE_INTERFACE_MINOR: u32 = 0;

/// Interface version, for the loader's compatibility check.
#[no_mangle]
pub extern "C" fn engine_interface_version() -> u32 {
    (ENGINE_INTERFACE_MAJOR << 16) | ENGINE_INTERFACE_MINOR
}

/// Major version alone, which is what a host should compare.
#[no_mangle]
pub extern "C" fn engine_interface_major() -> u32 {
    ENGINE_INTERFACE_MAJOR
}

/// The tickrate the simulation runs at.
///
/// Here rather than only in `client.dll` because the host needs it to size its own
/// fixed-step accumulator before it has loaded anything else.
#[no_mangle]
pub extern "C" fn engine_tickrate() -> f32 {
    crate::net::protocol::TICKRATE
}

/// How many maps are installed.
///
/// The names themselves come from [`engine_map_name`], one at a time, rather than as
/// one packed buffer: a host that only wants the count should not have to allocate
/// for the whole list, and this keeps the shape of the call identical to the one
/// `client.dll` uses for the menu.
#[no_mangle]
pub extern "C" fn engine_map_count() -> u32 {
    mapfile::available().len() as u32
}

/// Copy the name of the map at `index` into `out` as UTF-8, returning its byte length.
///
/// Returns 0 when there is no such map, which is how a host tells the end of the
/// list from an empty name without counting first.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn engine_map_name(index: u32, out: *mut u8, capacity: u32) -> u32 {
    if out.is_null() {
        return 0;
    }
    let maps = mapfile::available();
    let Some((name, _)) = maps.get(index as usize) else {
        return 0;
    };
    let bytes = name.as_bytes();
    let capacity = capacity as usize;
    let mut length = bytes.len().min(capacity.saturating_sub(1));
    // Never cut inside a multi-byte character: the host decodes this as UTF-8, and a
    // half-written code point is worse than a short name.
    while length > 0 && !name.is_char_boundary(length) {
        length -= 1;
    }
    // SAFETY: the host promised `capacity` writable bytes at `out`, and `length` is
    // below `capacity`, so the text and its NUL both land inside that buffer.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, length);
        *out.add(length) = 0;
    }
    length as u32
}

/// The sky colour for a given exposure and rain amount, written to `out`.
///
/// This is the same clear colour the renderer uses for the back buffer, which is
/// what lets the main menu paint a backdrop that matches the weather the player is
/// about to walk into. Without it the menu would have to guess at a gradient, and it
/// would disagree with the first frame of the level.
///
/// `sun_yaw` and `sun_pitch` are degrees, matching how a map's `env_sun` is written,
/// so a host can ask for the sky of a specific map without loading the map.
///
/// # Safety
///
/// `out` must be null or point at four writable floats.
#[no_mangle]
pub unsafe extern "C" fn engine_sky_colour(
    exposure: f32,
    rain: f32,
    sun_yaw: f32,
    sun_pitch: f32,
    out: *mut f32,
) -> u32 {
    if out.is_null() {
        return 0;
    }
    let sun = sun_from_angles(sun_yaw, sun_pitch);
    let colour = crate::render::renderer::sky_colour(exposure, rain, sun);
    // SAFETY: the host promised four writable floats at `out`, and `colour` is
    // exactly four.
    unsafe { std::ptr::copy_nonoverlapping(colour.as_ptr(), out, 4) };
    1
}

/// A sun pointing the way `sun_yaw` and `sun_pitch` degrees describe.
///
/// The angles are the same ones a map's `env_sun` is written in, so a host can ask
/// for the sky of a specific map without loading the map first. `pitch` is the angle
/// down from horizontal, and the result is the direction the light *travels*, which
/// is why a sun overhead comes out as negative Z in this Z-up world.
fn sun_from_angles(yaw: f32, pitch: f32) -> SunSettings {
    let (yaw, pitch) = (yaw.to_radians(), pitch.to_radians());
    let horizontal = pitch.cos();
    SunSettings {
        direction: Vec3::new(yaw.cos() * horizontal, yaw.sin() * horizontal, -pitch.sin()),
        ..SunSettings::new_const()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read back a string the ABI wrote.
    fn text(out: &[u8; 64], written: u32) -> String {
        String::from_utf8(out[..written as usize].to_vec()).expect("valid utf-8")
    }

    #[test]
    fn the_interface_is_major_one_and_reports_itself() {
        assert_eq!(engine_interface_major(), 1);
        // Major in the top half, minor in the bottom, which is what the loader reads.
        assert_eq!(engine_interface_version(), 1 << 16);
    }

    #[test]
    fn the_tickrate_is_the_one_the_simulation_uses() {
        assert_eq!(engine_tickrate(), crate::net::protocol::TICKRATE);
        assert!(
            engine_tickrate() > 0.0,
            "a tickrate of zero divides by zero"
        );
    }

    #[test]
    fn a_null_buffer_is_refused_rather_than_written_through() {
        // The whole point of the null checks: a host that passes nothing must get
        // nothing back rather than a crash inside the engine.
        assert_eq!(unsafe { engine_map_name(0, std::ptr::null_mut(), 16) }, 0);
        assert_eq!(
            unsafe { engine_sky_colour(1.6, 0.0, 0.0, 0.0, std::ptr::null_mut()) },
            0
        );
    }

    #[test]
    fn an_index_past_the_end_of_the_map_list_writes_nothing() {
        let mut out = [0xffu8; 64];
        let count = engine_map_count();
        assert_eq!(
            unsafe { engine_map_name(count + 10, out.as_mut_ptr(), 64) },
            0
        );
        assert_eq!(out[0], 0xff, "the buffer must be left alone");
    }

    #[test]
    fn a_map_name_is_nul_terminated_inside_the_buffer() {
        let count = engine_map_count();
        if count == 0 {
            // Nothing is installed here, which is a legitimate state rather than a
            // reason for the count and the names to disagree.
            return;
        }
        let mut out = [0u8; 64];
        let written = unsafe { engine_map_name(0, out.as_mut_ptr(), 64) };
        assert!(written > 0);
        assert!(written < 64, "the name must leave room for the NUL");
        assert_eq!(out[written as usize], 0);
        let name = text(&out, written);
        assert!(!name.is_empty());
        assert!(
            !name.contains('\0'),
            "one entry per call, not the whole list: {name:?}"
        );
    }

    #[test]
    fn a_name_too_long_for_the_buffer_is_cut_and_still_terminated() {
        // A name cannot be that long in practice, so the truncation is provoked with a
        // tiny buffer instead. The rule is the same either way.
        let mut out = [0u8; 4];
        let written = unsafe { engine_map_name(0, out.as_mut_ptr(), 4) };
        assert!(written <= 3, "the NUL has to fit");
        assert_eq!(out[written as usize], 0);
        // Whatever survived has to be valid UTF-8, or the host has to deal with a
        // broken string it cannot report.
        assert!(std::str::from_utf8(&out[..written as usize]).is_ok());
    }

    #[test]
    fn the_sky_colour_comes_back_as_four_floats_in_range() {
        let mut out = [0.0f32; 4];
        assert_eq!(
            unsafe { engine_sky_colour(1.6, 0.0, 45.0, 30.0, out.as_mut_ptr()) },
            1
        );
        assert_eq!(out[3], 1.0, "alpha is opaque by construction");
        for channel in &out[..3] {
            assert!(
                (0.0..=1.0).contains(channel),
                "{channel} out of range: {out:?}"
            );
        }
    }

    #[test]
    fn the_sky_matches_the_renderer_because_it_is_the_renderer() {
        // The menu backdrop and the back buffer have to agree, so this compares the
        // export against the function the renderer itself calls.
        let mut out = [0.0f32; 4];
        unsafe { engine_sky_colour(1.6, 0.4, 45.0, 30.0, out.as_mut_ptr()) };
        let expected = crate::render::renderer::sky_colour(1.6, 0.4, sun_from_angles(45.0, 30.0));
        for channel in 0..4 {
            assert!(
                (out[channel] - expected[channel]).abs() < 1e-6,
                "channel {channel}: {} vs {}",
                out[channel],
                expected[channel]
            );
        }
    }

    #[test]
    fn rain_washes_the_exported_sky_towards_grey() {
        let mut dry = [0.0f32; 4];
        let mut wet = [0.0f32; 4];
        unsafe { engine_sky_colour(1.6, 0.0, 45.0, 30.0, dry.as_mut_ptr()) };
        unsafe { engine_sky_colour(1.6, 1.0, 45.0, 30.0, wet.as_mut_ptr()) };
        // How far the three channels are from each other. Rain desaturates, so the
        // spread has to shrink.
        let spread = |c: [f32; 4]| {
            let max = c[..3].iter().copied().fold(f32::MIN, f32::max);
            let min = c[..3].iter().copied().fold(f32::MAX, f32::min);
            max - min
        };
        assert!(
            spread(wet) < spread(dry),
            "rain should desaturate: {dry:?} vs {wet:?}"
        );
    }
}
