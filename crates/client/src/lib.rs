//! The `client` module, loaded as a DLL by the launcher.
//!
//! This is the seam that makes the split real rather than nominal. Everything
//! here is `extern "C"` and passes only plain data across the boundary: a handle
//! is an opaque pointer, and every other argument is an integer or a float. No
//! Rust type, no `String`, and no `Arc` crosses, because the caller may be a
//! launcher written in another language and does not share our allocator.
//!
//! `CreateInterface` is the entry point Source uses, and it is exported under
//! that name so the launcher can look the module up the same way.
//!
//! # The two exceptions
//!
//! Two entry points take a pointer to a type from the engine crate:
//! [`client_menu_key`], which edits a cvar, and [`client_menu_draw`], which fills
//! an overlay batch. Both are pointers to memory the *host* allocated, and both
//! sides were built against the same version of `real_engine`, which is what the
//! interface version check below enforces. Nothing is allocated here and freed
//! there: the menu creates its strings on this side and drops them on this side,
//! and only integers and fixed-size values are written through a pointer.

pub mod menu;
pub mod menu_view;

use engine::core::types::UserCmd;
use engine::net::client::{Connection, GameClient};
use engine::net::protocol::TICKRATE;
use engine::physics::brush::Brush;
use engine::render::hud::{Rect, TextBatch};

use menu::{Menu, MenuOutcome, Screen};
use menu_view::MenuView;

/// Version of this module's interface, as `major.minor` packed into an integer.
///
/// The launcher compares it before calling anything else, so loading a stale DLL
/// reports a mismatch instead of corrupting memory.
///
/// Major 2 is the first version whose entry points take pointers to engine
/// types, so a host built against major 1 must not call into it: the two would
/// disagree about what a `CvarSystem` looks like.
///
/// Major 3 is the first version whose clients take a display name, and whose
/// map state and player names are exposed through the ABI.
const CLIENT_INTERFACE_MAJOR: u32 = 3;
const CLIENT_INTERFACE_MINOR: u32 = 0;

/// Every handle this module hands out, indexed by an integer.
///
/// Holding the client in a fixed array behind an index means a handle is a plain
/// `u32`, which is the only kind of value that can safely cross a DLL boundary.
const MAX_CLIENTS: usize = 8;

/// Every client this module holds.
///
/// A `Mutex` rather than a `static mut` so the compiler can check the access is
/// synchronised. The table is only touched from one thread in practice, but a
/// launcher driving client and server on separate threads may not be.
static CLIENTS: std::sync::Mutex<Vec<Option<GameClient>>> = std::sync::Mutex::new(Vec::new());

/// Interface version, for the launcher's compatibility check.
#[no_mangle]
pub extern "C" fn client_interface_version() -> u32 {
    (CLIENT_INTERFACE_MAJOR << 16) | CLIENT_INTERFACE_MINOR
}

/// Major version alone, which is what a host should compare.
#[no_mangle]
pub extern "C" fn client_interface_major() -> u32 {
    CLIENT_INTERFACE_MAJOR
}

/// Tickrate this client module simulates at.
#[no_mangle]
pub extern "C" fn client_tickrate() -> f32 {
    TICKRATE
}

/// Create a client aimed at `address`, returning a handle or 0 on failure.
///
/// `address` packs the loopback host in the low byte and the port in the next
/// two, which avoids passing a string across the boundary. It cannot express a
/// host outside `127.0.0.0/8`; [`client_create_ipv4`] can.
///
/// A client made this way has no display name; the server gives it a default
/// ("Player <slot>") when it registers. [`client_create_with_name`] is what a
/// launcher that has a `-name` passes calls instead.
#[no_mangle]
pub extern "C" fn client_create(address: u32) -> u32 {
    let port = ((address >> 8) & 0xffff) as u16;
    let host = (address & 0xff) as u8;
    create_client(
        std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(host, 0, 0, 1)),
            port,
        ),
        String::new(),
    )
}

/// Create a client for a full IPv4 address and port, returning a handle or 0.
///
/// `octets` is the address in network order, most significant octet first, so
/// `127.0.0.1` is `0x7f000001` and `192.168.1.5` is `0xc0a80105`.
#[no_mangle]
pub extern "C" fn client_create_ipv4(octets: u32, port: u16) -> u32 {
    if port == 0 {
        return 0;
    }
    create_client(ipv4_socket(octets, port), String::new())
}

/// Create a client with a display name, packed as UTF-8.
///
/// Same as [`client_create`] except the name travels with the client, so the
/// server's roster says who the player is. The launcher passes `-name` here.
///
/// # Safety
///
/// `name` must be null or point at `name_len` readable bytes of UTF-8.
#[no_mangle]
pub unsafe extern "C" fn client_create_with_name(
    address: u32,
    name: *const u8,
    name_len: u32,
) -> u32 {
    let port = ((address >> 8) & 0xffff) as u16;
    let host = (address & 0xff) as u8;
    let name_str = if name.is_null() || name_len == 0 {
        String::new()
    } else {
        let bytes = unsafe { std::slice::from_raw_parts(name, name_len as usize) };
        std::str::from_utf8(bytes).unwrap_or("").to_string()
    };
    create_client(
        std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::new(host, 0, 0, 1)),
            port,
        ),
        name_str,
    )
}

/// Build a socket address from packed octets and a port.
fn ipv4_socket(octets: u32, port: u16) -> std::net::SocketAddr {
    std::net::SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::from(octets)),
        port,
    )
}

/// Store a new client in the lowest free slot, or 0 when there is no room.
///
/// The name rides along into the `GameClient`. An empty name is legal and means
/// "the server may choose one".
fn create_client(addr: std::net::SocketAddr, name: String) -> u32 {
    let Ok(client) = GameClient::new(addr, name) else {
        return 0;
    };
    let mut slots = lock_ready();
    let Some(index) = slots.iter().position(Option::is_none) else {
        return 0;
    };
    slots[index] = Some(client);
    (index + 1) as u32
}

/// The slot table.
fn lock() -> std::sync::MutexGuard<'static, Vec<Option<GameClient>>> {
    CLIENTS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Write through an optional output pointer.
fn write_u32(out: *mut u32, value: u32) {
    unsafe {
        if !out.is_null() {
            *out = value;
        }
    }
}

/// Lock the table and make sure it has room for every slot.
fn lock_ready() -> std::sync::MutexGuard<'static, Vec<Option<GameClient>>> {
    let mut slots = lock();
    while slots.len() < MAX_CLIENTS {
        slots.push(None);
    }
    slots
}

#[cfg(test)]
fn is_free(slot: usize) -> bool {
    lock()
        .get(slot)
        .map(|entry| entry.is_none())
        .unwrap_or(true)
}

/// Run `body` against the client behind `handle`.
fn with_client<R>(handle: u32, body: impl FnOnce(&mut GameClient) -> R) -> Option<R> {
    let index = slot_of(handle)?;
    let mut slots = lock();
    slots.get_mut(index)?.as_mut().map(body)
}

#[cfg(test)]
fn socket_addr(address: u32) -> Option<std::net::SocketAddr> {
    let port = ((address >> 8) & 0xffff) as u16;
    let host = (address & 0xff) as u8;
    Some(std::net::SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::new(host, 0, 0, 1)),
        port,
    ))
}

#[no_mangle]
pub extern "C" fn client_make_address(host: u8, port: u16) -> u32 {
    (host as u32 & 0xff) | ((port as u32) << 8)
}

#[no_mangle]
pub extern "C" fn client_destroy(handle: u32) -> u32 {
    let Some(index) = slot_of(handle) else {
        return 0;
    };
    let mut slots = lock();
    match slots.get_mut(index) {
        Some(slot @ Some(_)) => {
            *slot = None;
            1
        }
        _ => 0,
    }
}

fn slot_of(handle: u32) -> Option<usize> {
    if handle == 0 || handle as usize > MAX_CLIENTS {
        return None;
    }
    Some(handle as usize - 1)
}

/// Replace a client's world geometry.
///
/// # Safety
///
/// `boxes` must point at `count * 6` readable floats. A null pointer is accepted
/// and loads an empty world.
#[no_mangle]
pub unsafe extern "C" fn client_set_world(handle: u32, boxes: *const f32, count: u32) -> u32 {
    let count = count as usize;
    let mut brushes = Vec::with_capacity(count.min(MAX_BOXES));
    for i in 0..count.min(MAX_BOXES) {
        if boxes.is_null() {
            break;
        }
        let base = i * 6;
        let mut mins = [0.0f32; 3];
        let mut maxs = [0.0f32; 3];
        for axis in 0..3 {
            mins[axis] = *boxes.add(base + axis);
            maxs[axis] = *boxes.add(base + 3 + axis);
        }
        brushes.push(Brush::solid(
            engine::math::Aabb::new(
                engine::math::Vec3::from(mins),
                engine::math::Vec3::from(maxs),
            ),
            0,
        ));
    }
    match with_client(handle, |client| client.set_world(brushes)) {
        Some(()) => 1,
        None => 0,
    }
}

pub const MAX_BOXES: usize = 4096;

#[no_mangle]
pub extern "C" fn client_connect(handle: u32) -> u32 {
    match with_client(handle, |client| client.connect()) {
        Some(()) => 1,
        None => 0,
    }
}

/// # Safety
///
/// `cmd` must point at seven readable floats, or be null. `received` must be
/// null or writable.
#[no_mangle]
pub unsafe extern "C" fn client_tick(
    handle: u32,
    cmd: *const f32,
    dt: f32,
    received: *mut u32,
) -> u32 {
    let mut command = UserCmd::default();
    if !cmd.is_null() {
        command.buttons = engine::core::types::Buttons(*cmd.add(0) as u32);
        command.forwardmove = *cmd.add(1);
        command.sidemove = *cmd.add(2);
        command.upmove = *cmd.add(3);
        command.viewangles = engine::math::QAngle::new(*cmd.add(4), *cmd.add(5), *cmd.add(6));
    }
    let got = with_client(handle, |client| client.tick(&command, dt));
    write_u32(received, u32::from(got.unwrap_or(false)));
    u32::from(got.is_some())
}

unsafe fn write_vec3(out: *mut f32, value: engine::math::Vec3) {
    if out.is_null() {
        return;
    }
    *out = value.x;
    *out.add(1) = value.y;
    *out.add(2) = value.z;
}

unsafe fn write3(out: *mut f32, x: f32, y: f32, z: f32) {
    if out.is_null() {
        return;
    }
    *out = x;
    *out.add(1) = y;
    *out.add(2) = z;
}

#[no_mangle]
pub unsafe extern "C" fn client_origin(handle: u32, out: *mut f32) -> u32 {
    let Some(origin) = with_client(handle, |client| client.origin()) else {
        return 0;
    };
    write_vec3(out, origin);
    1
}

#[no_mangle]
pub unsafe extern "C" fn client_angles(handle: u32, out: *mut f32) -> u32 {
    let Some(angles) = with_client(handle, |client| client.angles()) else {
        return 0;
    };
    write3(out, angles.pitch, angles.yaw, angles.roll);
    1
}

#[no_mangle]
pub extern "C" fn client_connection(handle: u32) -> u32 {
    with_client(handle, |client| client.connection() as u32).unwrap_or(Connection::Offline as u32)
}

#[no_mangle]
pub extern "C" fn client_player_id(handle: u32) -> u32 {
    with_client(handle, |client| client.id().0 as u32).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn client_player_origin(handle: u32, slot: u32, out: *mut f32) -> u32 {
    let Some(state) = with_client(handle, |client| client.player(slot as usize)) else {
        return 0;
    };
    match state {
        Some(state) => {
            write_vec3(out, state.origin);
            1
        }
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn client_packets(handle: u32) -> u32 {
    with_client(handle, |client| client.packets()).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn client_disconnect(handle: u32) -> u32 {
    match with_client(handle, |client| client.disconnect()) {
        Some(()) => 1,
        None => 0,
    }
}

// -------------------------------------------------------- map state / names

/// Where the client is in the process of getting the server's map.
///
/// 0 = waiting for the server to say which map; 1 = downloading the map;
/// 2 = the map is on disk and matches the server's hash; 3 = the download
/// failed, and [`client_map_state_name`] returns why.
#[no_mangle]
pub extern "C" fn client_map_state(handle: u32) -> u32 {
    with_client(handle, |client| match client.map_state() {
        engine::net::client::MapState::Waiting => 0,
        engine::net::client::MapState::Downloading { .. } => 1,
        engine::net::client::MapState::Ready(_) => 2,
        engine::net::client::MapState::Failed(_) => 3,
    })
    .unwrap_or(0)
}

/// The map the server is running, or downloading, written as UTF-8 into `out`.
///
/// In the failed state the failure reason comes back instead: the receiver can
/// show why without a second call.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn client_map_state_name(
    handle: u32,
    out: *mut u8,
    capacity: u32,
) -> u32 {
    let Some(name) = with_client(handle, |client| match client.map_state() {
        engine::net::client::MapState::Ready(name) => Some(name.clone()),
        engine::net::client::MapState::Downloading { name, .. } => Some(name.clone()),
        engine::net::client::MapState::Failed(reason) => Some(reason.clone()),
        engine::net::client::MapState::Waiting => None,
    })
    .flatten()
    else {
        return 0;
    };
    unsafe { write_text(out, capacity, &name) }
}

/// How far a download has got, 0..100.
///
/// Zero for anything other than `Downloading`.
#[no_mangle]
pub extern "C" fn client_map_state_progress(handle: u32) -> u32 {
    with_client(handle, |client| match client.map_state() {
        engine::net::client::MapState::Downloading { received, total, .. } => {
            if *total == 0 {
                0
            } else {
                ((*received as f32 / *total as f32) * 100.0).round() as u32
            }
        }
        _ => 0,
    })
    .unwrap_or(0)
}

/// Another player's display name, written as UTF-8 into `out`.
///
/// Returns the byte length, or 0 when no player is in that slot or the server
/// has not told us their name.
///
/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn client_player_name(
    handle: u32,
    slot: u32,
    out: *mut u8,
    capacity: u32,
) -> u32 {
    let Some(name) = with_client(handle, |client| {
        client
            .player_name(engine::core::types::PlayerId(slot as u8))
            .map(|s| s.to_string())
    })
    .flatten()
    else {
        return 0;
    };
    unsafe { write_text(out, capacity, &name) }
}

// ------------------------------------------------------------------- menu

pub const MENU_NONE: u32 = 0;
pub const MENU_CHANGED: u32 = 1;
pub const MENU_RESUME: u32 = 2;
pub const MENU_OPEN_CONSOLE: u32 = 3;
pub const MENU_QUIT: u32 = 4;
pub const MENU_PLAY: u32 = 5;
pub const MENU_CHOSE_MAP: u32 = 6;

pub const SCREEN_MAIN: u32 = 0;
pub const SCREEN_MAPS: u32 = 1;
pub const SCREEN_SETTINGS: u32 = 2;
pub const SCREEN_PAUSE: u32 = 3;

fn outcome_code(outcome: MenuOutcome) -> u32 {
    match outcome {
        MenuOutcome::None => MENU_NONE,
        MenuOutcome::Changed => MENU_CHANGED,
        MenuOutcome::Resume => MENU_RESUME,
        MenuOutcome::OpenConsole => MENU_OPEN_CONSOLE,
        MenuOutcome::Quit => MENU_QUIT,
        MenuOutcome::Play => MENU_PLAY,
        MenuOutcome::ChoseMap => MENU_CHOSE_MAP,
    }
}

fn screen_code(screen: Screen) -> u32 {
    match screen {
        Screen::Main => SCREEN_MAIN,
        Screen::Maps => SCREEN_MAPS,
        Screen::Settings => SCREEN_SETTINGS,
        Screen::Pause => SCREEN_PAUSE,
    }
}

pub const MAX_MENUS: usize = 4;

static MENUS: std::sync::Mutex<Vec<Option<Menu>>> = std::sync::Mutex::new(Vec::new());

fn menu_lock() -> std::sync::MutexGuard<'static, Vec<Option<Menu>>> {
    MENUS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn with_menu<R>(handle: u32, body: impl FnOnce(&mut Menu) -> R) -> Option<R> {
    if handle == 0 || handle as usize > MAX_MENUS {
        return None;
    }
    let mut slots = menu_lock();
    slots.get_mut(handle as usize - 1)?.as_mut().map(body)
}

fn with_menu_ref<R>(handle: u32, body: impl FnOnce(&Menu) -> R) -> Option<R> {
    with_menu(handle, |menu| body(menu))
}

#[no_mangle]
pub extern "C" fn client_menu_create() -> u32 {
    let mut slots = menu_lock();
    while slots.len() < MAX_MENUS {
        slots.push(None);
    }
    let Some(index) = slots.iter().position(Option::is_none) else {
        return 0;
    };
    slots[index] = Some(Menu::new());
    (index + 1) as u32
}

#[no_mangle]
pub extern "C" fn client_menu_destroy(handle: u32) -> u32 {
    if handle == 0 || handle as usize > MAX_MENUS {
        return 0;
    }
    let mut slots = menu_lock();
    match slots.get_mut(handle as usize - 1) {
        Some(slot @ Some(_)) => {
            *slot = None;
            1
        }
        _ => 0,
    }
}

#[no_mangle]
pub extern "C" fn client_menu_is_open(handle: u32) -> u32 {
    u32::from(with_menu_ref(handle, Menu::is_open).unwrap_or(false))
}

#[no_mangle]
pub extern "C" fn client_menu_screen(handle: u32) -> u32 {
    with_menu_ref(handle, |menu| screen_code(menu.screen())).unwrap_or(SCREEN_MAIN)
}

/// # Safety
///
/// `names` must be null or point at `count` NUL-separated NUL-terminated UTF-8
/// strings within `bytes` readable bytes.
#[no_mangle]
pub unsafe extern "C" fn client_menu_set_maps(
    handle: u32,
    names: *const u8,
    count: u32,
    bytes: u32,
) -> u32 {
    let Some(list) = (unsafe { read_map_list(names, count, bytes) }) else {
        return 0;
    };
    with_menu(handle, |menu| {
        menu.set_maps(list);
        true
    })
    .unwrap_or(false) as u32
}

unsafe fn read_map_list(names: *const u8, count: u32, bytes: u32) -> Option<Vec<String>> {
    if names.is_null() {
        return None;
    }
    let raw = unsafe { std::slice::from_raw_parts(names, bytes as usize) };
    let mut list = Vec::new();
    let mut start = 0usize;
    while list.len() < count as usize {
        let Some(end) = raw[start..].iter().position(|byte| *byte == 0) else {
            break;
        };
        let name = &raw[start..start + end];
        if let Ok(name) = std::str::from_utf8(name) {
            if !name.is_empty() {
                list.push(name.to_string());
            }
        }
        start += end + 1;
    }
    Some(list)
}

#[no_mangle]
pub extern "C" fn client_menu_map_count(handle: u32) -> u32 {
    with_menu_ref(handle, |menu| menu.maps().len() as u32).unwrap_or(0)
}

/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn client_menu_map_name(
    handle: u32,
    index: u32,
    out: *mut u8,
    capacity: u32,
) -> u32 {
    let Some(name) = with_menu_ref(handle, |menu| menu.maps().get(index as usize).cloned())
        .flatten()
    else {
        return 0;
    };
    unsafe { write_text(out, capacity, &name) }
}

/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn client_menu_chosen_map(handle: u32, out: *mut u8, capacity: u32) -> u32 {
    let Some(name) =
        with_menu_ref(handle, |menu| menu.chosen_map().map(str::to_string)).flatten()
    else {
        return 0;
    };
    unsafe { write_text(out, capacity, &name) }
}

#[no_mangle]
pub extern "C" fn client_menu_choose_map(handle: u32, index: u32) -> u32 {
    with_menu(handle, |menu| u32::from(menu.choose_map(index as usize))).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn client_menu_back(handle: u32) -> u32 {
    with_menu(handle, |menu| outcome_code(menu.back())).unwrap_or(MENU_NONE)
}

#[no_mangle]
pub extern "C" fn client_menu_toggle(handle: u32) -> u32 {
    with_menu(handle, Menu::toggle).unwrap_or(false) as u32
}

#[no_mangle]
pub extern "C" fn client_menu_open_pause(handle: u32) -> u32 {
    with_menu(handle, |menu| {
        menu.open_pause();
        true
    })
    .unwrap_or(false) as u32
}

#[no_mangle]
pub extern "C" fn client_menu_open_main(handle: u32) -> u32 {
    with_menu(handle, |menu| {
        menu.open();
        true
    })
    .unwrap_or(false) as u32
}

#[no_mangle]
pub extern "C" fn client_menu_close(handle: u32) -> u32 {
    u32::from(with_menu(handle, |menu| {
        menu.close();
        true
    })
    .unwrap_or(false))
}

/// # Safety
///
/// `sys` must be null or point at a live `CvarSystem` the host owns.
#[no_mangle]
pub unsafe extern "C" fn client_menu_key(
    handle: u32,
    key: u32,
    sys: *mut engine::core::cvar::CvarSystem,
) -> u32 {
    if sys.is_null() {
        return MENU_NONE;
    }
    let sys = unsafe { &mut *sys };
    with_menu(handle, |menu| {
        match key {
            0x26 => menu.move_selection(-1),
            0x28 => menu.move_selection(1),
            0x25 => return outcome_of(menu.adjust_selected(sys, -1)),
            0x27 => return outcome_of(menu.adjust_selected(sys, 1)),
            0x0d | 0x20 => return outcome_code(menu.activate(sys)),
            _ => {}
        }
        MENU_NONE
    })
    .unwrap_or(MENU_NONE)
}

fn outcome_of(outcome: Option<MenuOutcome>) -> u32 {
    match outcome {
        Some(outcome) => outcome_code(outcome),
        None => MENU_NONE,
    }
}

/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes.
#[no_mangle]
pub unsafe extern "C" fn client_menu_hint(handle: u32, out: *mut u8, capacity: u32) -> u32 {
    const CLOSED_HINT: &str = "ESC menu";
    let Some(hint) = with_menu_ref(handle, |menu| {
        if menu.is_open() {
            let hint = menu.hint();
            if hint.is_empty() {
                CLOSED_HINT.to_string()
            } else {
                hint.to_string()
            }
        } else {
            CLOSED_HINT.to_string()
        }
    }) else {
        return 0;
    };
    write_text(out, capacity, &hint)
}

/// Copy `text` into a host buffer as UTF-8 with a NUL, and report its length.
unsafe fn write_text(out: *mut u8, capacity: u32, text: &str) -> u32 {
    if out.is_null() {
        return 0;
    }
    let capacity = capacity as usize;
    let bytes = text.as_bytes();
    let mut length = bytes.len().min(capacity.saturating_sub(1));
    while length > 0 && !text.is_char_boundary(length) {
        length -= 1;
    }
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, length) };
    unsafe { *out.add(length) = 0 };
    length as u32
}

/// # Safety
///
/// `sys` must be null or point at a live `CvarSystem`, `batch` at a live
/// `TextBatch`.
#[no_mangle]
pub unsafe extern "C" fn client_menu_draw(
    handle: u32,
    sys: *const engine::core::cvar::CvarSystem,
    time: f32,
    width: u32,
    height: u32,
    batch: *mut TextBatch,
) -> u32 {
    if batch.is_null() {
        return 0;
    }
    let Some(sys) = (unsafe { sys.as_ref() }) else {
        return 0;
    };
    let batch = unsafe { &mut *batch };
    let screen = Rect::new(0, 0, width, height);
    with_menu(handle, |menu| {
        if !menu.is_open() {
            return false;
        }
        MenuView::default().draw(batch, menu, sys, screen, time);
        true
    })
    .unwrap_or(false) as u32
}

/// # Safety
///
/// `out` must be null or point at `capacity` writable bytes, `batch` at a live
/// `TextBatch`.
#[no_mangle]
pub unsafe extern "C" fn client_menu_draw_hint(
    width: u32,
    height: u32,
    out: *mut u8,
    capacity: u32,
    batch: *mut TextBatch,
) -> u32 {
    if batch.is_null() || out.is_null() {
        return 0;
    }
    let batch = unsafe { &mut *batch };
    let text = match unsafe { write_text(out, capacity, "ESC menu") } {
        0 => return 0,
        written => written as usize,
    };
    let hint = unsafe { std::slice::from_raw_parts(out, text) };
    let Ok(hint) = std::str::from_utf8(hint) else {
        return 0;
    };
    MenuView::default().draw_hint(batch, Rect::new(0, 0, width, height), hint);
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Table(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    fn table() -> Table {
        Table(
            TEST_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    #[test]
    fn the_interface_version_is_encoded_as_major_minor() {
        let _table = table();
        let version = client_interface_version();
        assert_eq!(version >> 16, CLIENT_INTERFACE_MAJOR);
        assert_eq!(version & 0xffff, CLIENT_INTERFACE_MINOR);
        assert_eq!(client_interface_major(), CLIENT_INTERFACE_MAJOR);
        assert_eq!(version >> 16, client_interface_major());
        assert_eq!(CLIENT_INTERFACE_MAJOR, 3);
    }

    #[test]
    fn the_module_reports_the_shared_tickrate() {
        let _table = table();
        assert_eq!(client_tickrate(), 66.0);
        assert_eq!(client_tickrate(), TICKRATE);
    }

    #[test]
    fn an_address_round_trips_through_the_packed_form() {
        let _table = table();
        let packed = client_make_address(127, 27015);
        let addr = socket_addr(packed).expect("should unpack");
        assert_eq!(addr.port(), 27015);
        assert_eq!(addr.ip().to_string(), "127.0.0.1");
    }

    #[test]
    fn a_full_ipv4_address_survives_the_boundary() {
        let _table = table();
        let addr = ipv4_socket(0xc0a80105, 27015);
        assert_eq!(addr.ip().to_string(), "192.168.1.5");
        assert_eq!(addr.port(), 27015);
        let handle = client_create_ipv4(0xc0a80105, 27015);
        assert!(handle != 0);
        client_destroy(handle);
    }

    #[test]
    fn a_zero_port_is_refused() {
        let _table = table();
        assert_eq!(client_create_ipv4(0x7f000001, 0), 0);
    }

    #[test]
    fn the_loopback_address_packs_to_the_same_octets() {
        let _table = table();
        assert_eq!(
            ipv4_socket(0x7f000001, 27015),
            socket_addr(client_make_address(127, 27015)).unwrap()
        );
    }

    #[test]
    fn handle_zero_is_never_valid() {
        let _table = table();
        assert_eq!(slot_of(0), None);
        assert_eq!(client_destroy(0), 0);
        assert_eq!(client_connect(0), 0);
        assert_eq!(client_packets(0), 0);
        assert_eq!(client_connection(0), Connection::Offline as u32);
        assert_eq!(client_player_id(0), 0);
        assert_eq!(client_map_state(0), 0);
        assert_eq!(client_map_state_progress(0), 0);
        let mut out = [0.0f32; 3];
        assert_eq!(unsafe { client_origin(0, out.as_mut_ptr()) }, 0);
        assert_eq!(unsafe { client_angles(0, out.as_mut_ptr()) }, 0);
        assert_eq!(unsafe { client_player_origin(0, 0, out.as_mut_ptr()) }, 0);
        let mut buf = [0u8; 16];
        assert_eq!(unsafe { client_map_state_name(0, buf.as_mut_ptr(), 16) }, 0);
        assert_eq!(unsafe { client_player_name(0, 0, buf.as_mut_ptr(), 16) }, 0);
    }

    #[test]
    fn a_handle_beyond_the_table_is_refused() {
        let _table = table();
        assert_eq!(slot_of((MAX_CLIENTS + 1) as u32), None);
        assert_eq!(client_destroy(9999), 0);
    }

    #[test]
    fn creating_and_destroying_a_client_works_through_the_boundary() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        assert!(handle != 0);
        assert!(!is_free(handle as usize - 1));
        assert_eq!(client_destroy(handle), 1);
        assert!(is_free(handle as usize - 1));
        assert_eq!(client_destroy(handle), 0);
    }

    #[test]
    fn a_client_can_be_created_with_a_name() {
        let _table = table();
        let name = b"Alice";
        let handle = unsafe {
            client_create_with_name(
                client_make_address(127, 27015),
                name.as_ptr(),
                name.len() as u32,
            )
        };
        assert!(handle != 0);
        let stored = with_client(handle, |client| client.name().to_string());
        assert_eq!(stored.as_deref(), Some("Alice"));
        client_destroy(handle);
    }

    #[test]
    fn a_client_created_without_a_name_has_an_empty_one() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        let stored = with_client(handle, |client| client.name().to_string());
        assert_eq!(stored.as_deref(), Some(""));
        client_destroy(handle);
    }

    #[test]
    fn a_client_created_with_a_null_name_is_accepted() {
        let _table = table();
        let handle = unsafe {
            client_create_with_name(client_make_address(127, 27015), std::ptr::null(), 0)
        };
        assert!(handle != 0);
        client_destroy(handle);
    }

    #[test]
    fn a_new_client_map_state_is_waiting() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        assert_eq!(client_map_state(handle), 0, "waiting before connect");
        assert_eq!(client_map_state_progress(handle), 0);
        let mut buf = [0xffu8; 8];
        assert_eq!(unsafe { client_map_state_name(handle, buf.as_mut_ptr(), 8) }, 0);
        assert_eq!(buf[0], 0xff, "the buffer must be left alone");
        client_destroy(handle);
    }

    #[test]
    fn a_new_client_has_no_player_names() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        let mut buf = [0u8; 16];
        assert_eq!(unsafe { client_player_name(handle, 0, buf.as_mut_ptr(), 16) }, 0);
        client_destroy(handle);
    }

    #[test]
    fn a_ticking_client_with_no_server_reports_no_packets() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        assert_eq!(client_connect(handle), 1);
        let cmd = [0.0f32; 9];
        let mut received = 1u32;
        assert_eq!(
            unsafe { client_tick(handle, cmd.as_ptr(), 1.0 / 66.0, &mut received) },
            1
        );
        assert_eq!(received, 0);
        assert_eq!(client_packets(handle), 0);
        client_destroy(handle);
    }

    #[test]
    fn a_client_with_no_server_stays_offline() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        client_connect(handle);
        let cmd = [0.0f32; 9];
        let mut received = 0u32;
        for _ in 0..5 {
            unsafe { client_tick(handle, cmd.as_ptr(), 1.0 / 66.0, &mut received) };
        }
        assert_ne!(client_connection(handle), Connection::Connected as u32);
        client_destroy(handle);
    }

    #[test]
    fn a_world_of_boxes_is_accepted_through_the_boundary() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        let boxes = [
            -512.0, -512.0, -64.0, 512.0, 512.0, 0.0, //
            -64.0, -64.0, 0.0, 64.0, 64.0, 64.0,
        ];
        assert_eq!(unsafe { client_set_world(handle, boxes.as_ptr(), 2) }, 1);
        client_destroy(handle);
    }

    #[test]
    fn a_null_command_pointer_is_treated_as_no_input() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        let mut received = 0u32;
        assert_eq!(
            unsafe { client_tick(handle, std::ptr::null(), 1.0 / 66.0, &mut received) },
            1
        );
        client_destroy(handle);
    }

    #[test]
    fn a_null_output_pointer_does_not_crash() {
        let _table = table();
        let handle = client_create(client_make_address(127, 27015));
        assert_eq!(unsafe { client_origin(handle, std::ptr::null_mut()) }, 1);
        assert_eq!(unsafe { client_angles(handle, std::ptr::null_mut()) }, 1);
        assert_eq!(unsafe { client_map_state_name(handle, std::ptr::null_mut(), 8) }, 0);
        assert_eq!(unsafe { client_player_name(handle, 0, std::ptr::null_mut(), 8) }, 0);
        client_destroy(handle);
    }

    #[test]
    fn many_clients_can_be_open_at_once() {
        let _table = table();
        let mut handles = Vec::new();
        for _ in 0..MAX_CLIENTS {
            let handle = client_create(client_make_address(127, 27015));
            if handle != 0 {
                handles.push(handle);
            }
        }
        assert_eq!(handles.len(), MAX_CLIENTS);
        let unique: std::collections::HashSet<u32> = handles.iter().copied().collect();
        assert_eq!(unique.len(), MAX_CLIENTS);
        for handle in handles {
            client_destroy(handle);
        }
    }

    #[test]
    fn slots_are_reused_after_a_client_is_destroyed() {
        let _table = table();
        let first = client_create(client_make_address(127, 27015));
        client_destroy(first);
        let second = client_create(client_make_address(127, 27015));
        assert!(second != 0);
        client_destroy(second);
    }

    /// The menu table is shared by every test here, so they take the same lock.
    fn menu_table() -> std::sync::MutexGuard<'static, ()> {
        let guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for slot in menu_lock().iter_mut() {
            *slot = None;
        }
        guard
    }

    fn menu_cvars() -> engine::core::cvar::CvarSystem {
        use engine::core::cvar::{CVarFlags, CvarSystem};
        let mut sys = CvarSystem::new();
        for name in ["sensitivity", "fov"] {
            sys.register(engine::core::cvar::ConVar::new(
                name,
                if name == "fov" { "90" } else { "5" },
                CVarFlags::NONE,
                "a setting the menu edits",
            ));
        }
        sys
    }

    #[test]
    fn a_menu_is_created_opened_and_destroyed_through_the_boundary() {
        let _lock = menu_table();
        let handle = client_menu_create();
        assert!(handle != 0);
        assert_eq!(client_menu_is_open(handle), 0);
        assert_eq!(client_menu_toggle(handle), 1);
        assert_eq!(client_menu_is_open(handle), 1);
        assert_eq!(client_menu_toggle(handle), 0);
        assert_eq!(client_menu_close(handle), 1);
        assert_eq!(client_menu_destroy(handle), 1);
        assert_eq!(client_menu_destroy(handle), 0);
    }

    #[test]
    fn a_bad_menu_handle_is_refused_rather_than_faulting() {
        let _lock = menu_table();
        assert_eq!(client_menu_is_open(0), 0);
        assert_eq!(client_menu_toggle(0), 0);
        assert_eq!(client_menu_close(0), 0);
        assert_eq!(client_menu_destroy(0), 0);
        assert_eq!(client_menu_destroy(9999), 0);
        let mut out = [0u8; 8];
        assert_eq!(unsafe { client_menu_hint(0, out.as_mut_ptr(), 8) }, 0);
    }

    #[test]
    fn a_slider_moves_the_hosts_cvar_through_the_boundary() {
        let _lock = menu_table();
        let mut sys = menu_cvars();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        assert_eq!(client_menu_screen(handle), SCREEN_MAIN);
        unsafe { client_menu_key(handle, 0x28, &mut sys as *mut _) };
        unsafe { client_menu_key(handle, 0x28, &mut sys as *mut _) };
        assert_eq!(
            unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) },
            MENU_CHANGED
        );
        assert_eq!(client_menu_screen(handle), SCREEN_SETTINGS);
        let before = sys.get_f32("sensitivity");
        assert_eq!(
            unsafe { client_menu_key(handle, 0x27, &mut sys as *mut _) },
            MENU_CHANGED
        );
        let after = sys.get_f32("sensitivity");
        assert!(after > before);
        client_menu_destroy(handle);
    }

    #[test]
    fn enter_on_the_quit_row_reports_quit() {
        let _lock = menu_table();
        let mut sys = menu_cvars();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        assert_eq!(
            unsafe { client_menu_key(handle, 0x26, &mut sys as *mut _) },
            MENU_NONE
        );
        let outcome = unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) };
        assert_eq!(outcome, MENU_QUIT);
        client_menu_destroy(handle);
    }

    #[test]
    fn a_key_with_no_registry_is_refused() {
        let _lock = menu_table();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        assert_eq!(
            unsafe { client_menu_key(handle, 0x27, std::ptr::null_mut()) },
            MENU_NONE
        );
        client_menu_destroy(handle);
    }

    #[test]
    fn drawing_an_open_menu_fills_the_batch_and_a_closed_one_does_not() {
        let _lock = menu_table();
        let sys = menu_cvars();
        let handle = client_menu_create();
        let mut batch = TextBatch::default();
        assert_eq!(
            unsafe {
                client_menu_draw(handle, &sys as *const _, 0.0, 1280, 720, &mut batch as *mut _)
            },
            0
        );
        assert!(batch.is_empty());
        client_menu_toggle(handle);
        assert_eq!(
            unsafe {
                client_menu_draw(handle, &sys as *const _, 0.0, 1280, 720, &mut batch as *mut _)
            },
            1
        );
        assert!(batch.triangle_count() > 0);
        client_menu_destroy(handle);
    }

    #[test]
    fn drawing_tolerates_a_minimised_window_and_null_pointers() {
        let _lock = menu_table();
        let sys = menu_cvars();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        let mut batch = TextBatch::default();
        unsafe { client_menu_draw(handle, &sys as *const _, 0.0, 0, 0, &mut batch as *mut _) };
        assert!(batch.is_empty());
        assert_eq!(
            unsafe {
                client_menu_draw(handle, std::ptr::null(), 0.0, 800, 600, &mut batch as *mut _)
            },
            0
        );
        assert_eq!(
            unsafe {
                client_menu_draw(
                    handle,
                    &sys as *const _,
                    0.0,
                    800,
                    600,
                    std::ptr::null_mut(),
                )
            },
            0
        );
        client_menu_destroy(handle);
    }

    #[test]
    fn the_hint_names_the_key_when_closed_and_the_row_when_open() {
        let _lock = menu_table();
        let handle = client_menu_create();
        let mut out = [0u8; 128];
        let written = unsafe { client_menu_hint(handle, out.as_mut_ptr(), out.len() as u32) };
        assert!(written > 0);
        let closed = std::str::from_utf8(&out[..written as usize]).expect("valid utf-8");
        assert_eq!(closed, "ESC menu");
        assert_eq!(client_menu_open_pause(handle), 1);
        let written = unsafe { client_menu_hint(handle, out.as_mut_ptr(), out.len() as u32) };
        let open = std::str::from_utf8(&out[..written as usize]).expect("valid utf-8");
        assert_eq!(open, "Back to the game");
        client_menu_destroy(handle);
    }

    #[test]
    fn a_hint_too_small_for_the_buffer_is_cut_not_overflowed() {
        let _lock = menu_table();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        let mut out = [0xffu8; 3];
        let written = unsafe { client_menu_hint(handle, out.as_mut_ptr(), 3) };
        assert_eq!(written, 2);
        assert_eq!(out[2], 0);
        assert_eq!(&out[..2], b"St");
        client_menu_destroy(handle);
    }

    #[test]
    fn a_buffer_too_small_for_a_character_is_cut_at_the_boundary() {
        let _lock = menu_table();
        let mut out = [0u8; 4];
        let written = unsafe { write_text(out.as_mut_ptr(), 4, "Вверх") };
        assert_eq!(written, 2);
        assert_eq!(out[2], 0);
        assert_eq!(&out[..2], "В".as_bytes());
        assert!(std::str::from_utf8(&out[..written as usize]).is_ok());
    }

    #[test]
    fn a_null_buffer_writes_nothing() {
        let _lock = menu_table();
        assert_eq!(unsafe { write_text(std::ptr::null_mut(), 16, "anything") }, 0);
    }

    #[test]
    fn the_closed_menu_prompt_can_be_drawn_without_opening_anything() {
        let _lock = menu_table();
        let mut out = [0u8; 32];
        let mut batch = TextBatch::default();
        assert_eq!(
            unsafe {
                client_menu_draw_hint(1280, 720, out.as_mut_ptr(), 32, &mut batch as *mut _)
            },
            1
        );
        assert!(batch.triangle_count() > 0);
        let mut empty = TextBatch::default();
        unsafe { client_menu_draw_hint(0, 0, out.as_mut_ptr(), 32, &mut empty as *mut _) };
        assert!(empty.is_empty());
    }

    #[test]
    fn the_menu_table_refuses_to_grow_past_its_cap() {
        let _lock = menu_table();
        let handles: Vec<u32> = (0..MAX_MENUS + 2)
            .map(|_| client_menu_create())
            .filter(|handle| *handle != 0)
            .collect();
        assert_eq!(handles.len(), MAX_MENUS);
        for handle in handles {
            client_menu_destroy(handle);
        }
    }

    fn map_buffer(names: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for name in names {
            bytes.extend_from_slice(name.as_bytes());
            bytes.push(0);
        }
        bytes
    }

    #[test]
    fn the_host_can_hand_the_menu_its_map_list() {
        let _lock = menu_table();
        let handle = client_menu_create();
        let bytes = map_buffer(&["atrium", "rain_valley"]);
        assert_eq!(
            unsafe { client_menu_set_maps(handle, bytes.as_ptr(), 2, bytes.len() as u32) },
            1
        );
        assert_eq!(client_menu_map_count(handle), 2);
        let mut out = [0u8; 32];
        let written =
            unsafe { client_menu_map_name(handle, 1, out.as_mut_ptr(), out.len() as u32) };
        assert_eq!(
            std::str::from_utf8(&out[..written as usize]),
            Ok("rain_valley")
        );
        client_menu_destroy(handle);
    }

    #[test]
    fn a_map_list_of_nothing_is_not_an_error() {
        let _lock = menu_table();
        let handle = client_menu_create();
        assert_eq!(
            unsafe { client_menu_set_maps(handle, std::ptr::null(), 0, 0) },
            0
        );
        assert_eq!(client_menu_map_count(handle), 0);
        client_menu_destroy(handle);
    }

    #[test]
    fn a_map_name_that_is_not_utf8_is_dropped_rather_than_shown_as_mojibake() {
        let _lock = menu_table();
        let handle = client_menu_create();
        let mut bytes = vec![0xffu8, 0];
        bytes.extend_from_slice(b"atrium\0");
        assert_eq!(
            unsafe { client_menu_set_maps(handle, bytes.as_ptr(), 2, bytes.len() as u32) },
            1
        );
        assert_eq!(client_menu_map_count(handle), 1);
        let mut out = [0u8; 16];
        let written = unsafe { client_menu_map_name(handle, 0, out.as_mut_ptr(), 16) };
        assert_eq!(std::str::from_utf8(&out[..written as usize]), Ok("atrium"));
        client_menu_destroy(handle);
    }

    #[test]
    fn a_count_beyond_the_buffer_stops_at_the_buffer() {
        let _lock = menu_table();
        let handle = client_menu_create();
        let bytes = map_buffer(&["atrium"]);
        assert_eq!(
            unsafe { client_menu_set_maps(handle, bytes.as_ptr(), 4, bytes.len() as u32) },
            1
        );
        assert_eq!(client_menu_map_count(handle), 1);
        client_menu_destroy(handle);
    }

    #[test]
    fn choosing_a_map_through_the_boundary_names_it_back() {
        let _lock = menu_table();
        let mut sys = menu_cvars();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        let bytes = map_buffer(&["atrium", "rain_valley", "sas"]);
        unsafe { client_menu_set_maps(handle, bytes.as_ptr(), 3, bytes.len() as u32) };
        let mut out = [0u8; 32];
        assert_eq!(
            unsafe { client_menu_chosen_map(handle, out.as_mut_ptr(), out.len() as u32) },
            0
        );
        unsafe { client_menu_key(handle, 0x28, &mut sys as *mut _) };
        unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) };
        assert_eq!(client_menu_screen(handle), SCREEN_MAPS);
        unsafe { client_menu_key(handle, 0x28, &mut sys as *mut _) };
        let outcome = unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) };
        assert_eq!(outcome, MENU_CHOSE_MAP);
        assert_eq!(client_menu_screen(handle), SCREEN_MAIN);
        let written = unsafe { client_menu_chosen_map(handle, out.as_mut_ptr(), 32) };
        assert_eq!(
            std::str::from_utf8(&out[..written as usize]),
            Ok("rain_valley")
        );
        client_menu_destroy(handle);
    }

    #[test]
    fn play_after_choosing_asks_the_host_to_load_that_map() {
        let _lock = menu_table();
        let mut sys = menu_cvars();
        let handle = client_menu_create();
        client_menu_toggle(handle);
        let bytes = map_buffer(&["atrium"]);
        unsafe { client_menu_set_maps(handle, bytes.as_ptr(), 1, bytes.len() as u32) };
        unsafe { client_menu_key(handle, 0x28, &mut sys as *mut _) };
        unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) };
        unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) };
        unsafe { client_menu_key(handle, 0x26, &mut sys as *mut _) };
        assert_eq!(
            unsafe { client_menu_key(handle, 0x0d, &mut sys as *mut _) },
            MENU_PLAY
        );
        client_menu_destroy(handle);
    }

    #[test]
    fn a_handle_that_names_no_menu_answers_nothing_rather_than_guessing() {
        let _lock = menu_table();
        let mut out = [0u8; 16];
        assert_eq!(client_menu_screen(999), SCREEN_MAIN);
        assert_eq!(client_menu_map_count(999), 0);
        assert_eq!(unsafe { client_menu_chosen_map(999, out.as_mut_ptr(), 16) }, 0);
        assert_eq!(unsafe { client_menu_map_name(999, 0, out.as_mut_ptr(), 16) }, 0);
    }

    #[test]
    fn opening_the_pause_page_and_the_main_page_are_separate() {
        let _lock = menu_table();
        let handle = client_menu_create();
        assert_eq!(client_menu_screen(handle), SCREEN_MAIN);
        assert_eq!(client_menu_open_pause(handle), 1);
        assert_eq!(client_menu_screen(handle), SCREEN_PAUSE);
        assert_eq!(client_menu_open_main(handle), 1);
        assert_eq!(client_menu_screen(handle), SCREEN_MAIN);
        client_menu_destroy(handle);
    }

    #[test]
    fn the_screen_codes_are_the_ones_a_host_compiled_against() {
        assert_eq!(
            [SCREEN_MAIN, SCREEN_MAPS, SCREEN_SETTINGS, SCREEN_PAUSE],
            [0, 1, 2, 3]
        );
        assert_eq!(
            [
                MENU_NONE,
                MENU_CHANGED,
                MENU_RESUME,
                MENU_OPEN_CONSOLE,
                MENU_QUIT
            ],
            [0, 1, 2, 3, 4]
        );
    }
}