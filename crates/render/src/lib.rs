//! The `render` subsystem, loaded as `render.dll` by the launcher.
//!
//! Direct3D 11 lives here behind a plain C ABI. The engine still draws through
//! its own copy of the renderer in `engine.dll`; this module is the separate
//! backend boundary the engine is being split along, and its job today is to
//! prove that boundary is real. A device is created without a window, the adapter
//! is named, and the result is reported to the launcher, so a machine with a
//! broken driver says so before the game opens a swap chain.
//!
//! # Interface
//!
//! | symbol                       | meaning                                     |
//! |------------------------------|---------------------------------------------|
//! | `render_interface_version`   | `major << 16 \| minor`, currently 1.0       |
//! | `render_backend_name`        | UTF-8 name of the graphics backend          |
//! | `render_self_test`           | create a device: 0 is success               |
//! | `render_adapter_name`        | adapter description from the last test      |
//! | `render_feature_level`       | D3D feature level the device reached        |
//! | `render_uses_warp`           | 1 when hardware creation failed and WARP ran|
//! | `render_last_error`          | why the last self test failed, as UTF-8     |
//!
//! WARP is Microsoft's software rasteriser. Falling back to it is better than
//! refusing to start, and the flag tells the launcher to say which one is in use
//! rather than pretending the GPU answered.

use std::sync::{Mutex, OnceLock};

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIAdapter};

/// Version of this module's interface, packed as `major << 16 | minor`.
const RENDER_INTERFACE_MAJOR: u32 = 1;
const RENDER_INTERFACE_MINOR: u32 = 0;

const BACKEND_NAME: &str = "Direct3D 11";

/// The feature levels the backend accepts, newest first.
///
/// Asking for 11.0 down to 10.0 matches what the engine's shaders target. A
/// device below 10.0 could still be created, but the shader model would not be,
/// so accepting it would report a backend that cannot draw the game.
const FEATURE_LEVELS: [D3D_FEATURE_LEVEL; 3] = [
    D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_10_1,
    D3D_FEATURE_LEVEL_10_0,
];

/// Adapter description from the last successful self test.
static ADAPTER: OnceLock<Mutex<String>> = OnceLock::new();
/// Why the last self test failed, or `None` after success.
static LAST_ERROR: OnceLock<Mutex<Option<String>>> = OnceLock::new();
/// Feature level the last device reached, storing the raw `D3D_FEATURE_LEVEL`.
static FEATURE_LEVEL: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// 1 when the last successful device was WARP rather than a GPU.
static USES_WARP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

fn adapter_slot() -> &'static Mutex<String> {
    ADAPTER.get_or_init(|| Mutex::new(String::new()))
}

fn error_slot() -> &'static Mutex<Option<String>> {
    LAST_ERROR.get_or_init(|| Mutex::new(None))
}

/// Interface version, for the loader's compatibility check.
#[no_mangle]
pub extern "C" fn render_interface_version() -> u32 {
    (RENDER_INTERFACE_MAJOR << 16) | RENDER_INTERFACE_MINOR
}

/// Major version alone, which is what a host should compare.
#[no_mangle]
pub extern "C" fn render_interface_major() -> u32 {
    RENDER_INTERFACE_MAJOR
}

/// Copy the backend name into `out` as UTF-8, returning its byte length.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn render_backend_name(out: *mut u8, capacity: u32) -> u32 {
    // SAFETY: the caller promised a writable buffer of `capacity` bytes.
    unsafe { write_text(BACKEND_NAME, out, capacity) }
}

/// Copy the adapter description from the last self test into `out` as UTF-8.
///
/// Empty before any run, which is how a host tells "no device yet" from a device
/// with no name.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn render_adapter_name(out: *mut u8, capacity: u32) -> u32 {
    let name = adapter_slot()
        .lock()
        .map(|slot| slot.clone())
        .unwrap_or_default();
    // SAFETY: the caller promised a writable buffer of `capacity` bytes.
    unsafe { write_text(&name, out, capacity) }
}

/// Copy the last self-test error into `out` as UTF-8, returning its byte length.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn render_last_error(out: *mut u8, capacity: u32) -> u32 {
    let message = error_slot()
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_default();
    // SAFETY: the caller promised a writable buffer of `capacity` bytes.
    unsafe { write_text(&message, out, capacity) }
}

/// D3D feature level the last self test reached, as the raw `D3D_FEATURE_LEVEL`.
///
/// For example `0xb000` is 11.0. Zero before any successful run.
#[no_mangle]
pub extern "C" fn render_feature_level() -> u32 {
    FEATURE_LEVEL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Whether the last successful device was the software rasteriser.
///
/// Returns 1 for WARP, 0 for hardware or no run.
#[no_mangle]
pub extern "C" fn render_uses_warp() -> u32 {
    USES_WARP.load(std::sync::atomic::Ordering::Relaxed)
}

/// Create a Direct3D 11 device and report what answered.
///
/// Hardware is tried first; WARP is the fallback so a virtual machine without a
/// GPU can still run, and it is reported rather than hidden.
///
/// Returns 0 on success, -1 when no device could be created at all, and -2 when
/// the device was created but its adapter could not be named.
#[no_mangle]
pub extern "C" fn render_self_test() -> i32 {
    let mut failure = Vec::new();
    for (driver, is_warp) in [
        (D3D_DRIVER_TYPE_HARDWARE, false),
        (D3D_DRIVER_TYPE_WARP, true),
    ] {
        match create_device(driver) {
            Ok((name, level)) => {
                if let Ok(mut slot) = adapter_slot().lock() {
                    *slot = name;
                }
                if let Ok(mut slot) = error_slot().lock() {
                    *slot = None;
                }
                FEATURE_LEVEL.store(level, std::sync::atomic::Ordering::Relaxed);
                USES_WARP.store(
                    u32::from(is_warp),
                    std::sync::atomic::Ordering::Relaxed,
                );
                return 0;
            }
            Err(error) => {
                let driver_name = if is_warp { "WARP" } else { "hardware" };
                failure.push(format!("{driver_name}: {error}"));
            }
        }
    }

    let message = format!("no Direct3D 11 device could be created ({})", failure.join("; "));
    if let Ok(mut slot) = error_slot().lock() {
        *slot = Some(message);
    }
    FEATURE_LEVEL.store(0, std::sync::atomic::Ordering::Relaxed);
    USES_WARP.store(0, std::sync::atomic::Ordering::Relaxed);
    -1
}

/// Create one device and read back its adapter description and feature level.
fn create_device(
    driver: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE,
) -> Result<(String, u32), String> {
    let mut device: Option<ID3D11Device> = None;
    let mut level = D3D_FEATURE_LEVEL_10_0;

    // SAFETY: every out parameter is a valid slot that outlives the call. The
    // software module argument is null because no driver DLL is supplied.
    unsafe {
        D3D11CreateDevice(
            None::<&IDXGIAdapter>,
            driver,
            HMODULE(std::ptr::null_mut()),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&FEATURE_LEVELS),
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut level),
            None,
        )
    }
    .map_err(|error| format!("creating the device: {error}"))?;

    let device = device.ok_or_else(|| "D3D11CreateDevice returned no device".to_string())?;
    // SAFETY: the device is a live D3D11 device, and `IDXGIDevice` is the DXGI
    // interface every D3D11 device implements. `cast` is safe because the
    // interface query happens through COM and returns an error rather than a
    // dangling pointer.
    let dxgi: IDXGIDevice = device
        .cast()
        .map_err(|error: windows::core::Error| format!("querying the DXGI device: {error}"))?;
    let adapter = unsafe { dxgi.GetAdapter() }
        .map_err(|error| format!("reading the adapter: {error}"))?;
    let desc = unsafe { adapter.GetDesc() }
        .map_err(|error| format!("reading the adapter description: {error}"))?;

    let end = desc
        .Description
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end]).trim().to_string();
    let name = if name.is_empty() {
        "unnamed adapter".to_string()
    } else {
        name
    };
    Ok((name, level.0 as u32))
}

/// Write `text` into a caller-owned buffer as UTF-8, NUL-terminated.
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
        assert_eq!(render_interface_major(), 1);
        assert_eq!(render_interface_version(), 1 << 16);
    }

    #[test]
    fn the_backend_names_direct3d() {
        let mut out = [0u8; 64];
        // SAFETY: `out` is a writable 64-byte buffer.
        let length = unsafe { render_backend_name(out.as_mut_ptr(), out.len() as u32) };
        assert!(read(&out, length).contains("Direct3D"));
    }

    #[test]
    fn a_null_buffer_is_refused() {
        // SAFETY: passing null is explicitly allowed and must not write.
        assert_eq!(unsafe { render_backend_name(std::ptr::null_mut(), 16) }, 0);
        // SAFETY: same contract for the adapter and error text.
        assert_eq!(unsafe { render_adapter_name(std::ptr::null_mut(), 16) }, 0);
        assert_eq!(unsafe { render_last_error(std::ptr::null_mut(), 16) }, 0);
    }

    #[test]
    fn a_device_can_be_created_and_named() {
        // The machine running the tests has some D3D11 device, even if it is the
        // software rasteriser, so this must succeed. A failure here is exactly
        // the failure a player would hit at startup.
        let code = render_self_test();
        assert_eq!(code, 0, "device creation failed");

        let mut out = [0u8; 256];
        // SAFETY: `out` is a writable 256-byte buffer.
        let length = unsafe { render_adapter_name(out.as_mut_ptr(), out.len() as u32) };
        let name = read(&out, length);
        assert!(!name.is_empty(), "the adapter should have a name");
        assert!(render_feature_level() >= 0xa000, "a 10.0 device is the minimum");
    }
}
