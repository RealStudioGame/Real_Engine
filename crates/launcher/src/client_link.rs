//! The launcher's side of `client.dll`: loading it once and driving both halves.
//!
//! The launcher owns the window and the GPU, so it is the only thing that can
//! drive the client module, and it does so through plain `extern "C"` calls
//! resolved at runtime. The module is held for the life of the process rather
//! than per command: every function pointer taken from it stays valid only while
//! it is loaded, and dropping it to call later would fault rather than fail.

use std::net::Ipv4Addr;
use std::sync::Mutex;

use crate::loader::{self, Module};
use engine::core::commands::{say_error, say_ok};
use engine::core::cvar::CvarSystem;
use engine::math::Vec3;
use engine::net::client::Connection;
use engine::render::hud::TextBatch;

/// The port a player gets when they type `connect` with no address.
pub const DEFAULT_PORT: u16 = 27015;

// Menu outcome codes, as the module reports them.
pub const MENU_NONE: u32 = 0;
pub const MENU_RESUME: u32 = 2;
pub const MENU_OPEN_CONSOLE: u32 = 3;
pub const MENU_QUIT: u32 = 4;
pub const MENU_PLAY: u32 = 5;
pub const MENU_CHOSE_MAP: u32 = 6;

// Screen codes, from the same ABI.
pub const SCREEN_MAIN: u32 = 0;
pub const SCREEN_MAPS: u32 = 1;
pub const SCREEN_SETTINGS: u32 = 2;
pub const SCREEN_PAUSE: u32 = 3;

// Map state codes, from `client_map_state`.
pub const MAP_WAITING: u32 = 0;
pub const MAP_DOWNLOADING: u32 = 1;
pub const MAP_READY: u32 = 2;
pub const MAP_FAILED: u32 = 3;

/// `client_create_ipv4(octets, port) -> handle`
type CreateFn = unsafe extern "C" fn(u32, u16) -> u32;
/// `client_create_with_name(address, name_ptr, name_len) -> handle`
type CreateWithNameFn = unsafe extern "C" fn(u32, *const u8, u32) -> u32;
/// `client_menu_key(handle, key, sys) -> outcome`
type MenuKeyFn = unsafe extern "C" fn(u32, u32, *mut CvarSystem) -> u32;
/// `client_menu_back(handle) -> outcome`
type MenuBackFn = unsafe extern "C" fn(u32) -> u32;
/// `client_menu_draw(handle, sys, time, width, height, batch) -> drew`
type MenuDrawFn =
    unsafe extern "C" fn(u32, *const CvarSystem, f32, u32, u32, *mut TextBatch) -> u32;
/// `client_menu_draw_hint(width, height, out, capacity, batch) -> drew`
type MenuHintFn = unsafe extern "C" fn(u32, u32, *mut u8, u32, *mut TextBatch) -> u32;
/// `client_menu_set_maps(handle, names, count, bytes) -> ok`
type SetMapsFn = unsafe extern "C" fn(u32, *const u8, u32, u32) -> u32;
/// `client_menu_map_name(handle, index, out, capacity) -> bytes`
type MapNameFn = unsafe extern "C" fn(u32, u32, *mut u8, u32) -> u32;
/// `client_menu_chosen_map(handle, out, capacity) -> bytes`
type ChosenMapFn = unsafe extern "C" fn(u32, *mut u8, u32) -> u32;
/// `client_menu_choose_map(handle, index) -> ok`
type ChooseMapFn = unsafe extern "C" fn(u32, u32) -> u32;
/// `client_tick(handle, cmd, dt, received) -> ok`
type TickFn = unsafe extern "C" fn(u32, *const f32, f32, *mut u32) -> u32;
/// `client_origin(handle, out) -> ok`
type VectorFn = unsafe extern "C" fn(u32, *mut f32) -> u32;
/// `client_player_origin(handle, slot, out) -> ok`
type PlayerOriginFn = unsafe extern "C" fn(u32, u32, *mut f32) -> u32;
/// `client_player_name(handle, slot, out, capacity) -> bytes`
type PlayerNameFn = unsafe extern "C" fn(u32, u32, *mut u8, u32) -> u32;
/// `client_map_state_name(handle, out, capacity) -> bytes`
type MapStateNameFn = unsafe extern "C" fn(u32, *mut u8, u32) -> u32;
/// Everything else here takes a handle and returns something worth reporting.
type HandleFn = unsafe extern "C" fn(u32) -> u32;
/// `client_menu_create() -> handle`
type CreateMenuFn = unsafe extern "C" fn() -> u32;

struct Client {
    _module: Module,
    create: CreateFn,
    create_with_name: CreateWithNameFn,
    connect: HandleFn,
    disconnect: HandleFn,
    destroy: HandleFn,
    state: HandleFn,
    packets: HandleFn,
    player_id: HandleFn,
    tick: TickFn,
    origin: VectorFn,
    player_origin: PlayerOriginFn,
    player_name: PlayerNameFn,
    map_state: HandleFn,
    map_state_name: MapStateNameFn,
    map_state_progress: HandleFn,
    menu_create: CreateMenuFn,
    menu_is_open: HandleFn,
    menu_close: HandleFn,
    menu_open_pause: HandleFn,
    menu_open_main: HandleFn,
    menu_screen: HandleFn,
    menu_key: MenuKeyFn,
    menu_back: MenuBackFn,
    menu_draw: MenuDrawFn,
    menu_draw_hint: MenuHintFn,
    menu_set_maps: SetMapsFn,
    menu_map_count: HandleFn,
    menu_map_name: MapNameFn,
    menu_chosen_map: ChosenMapFn,
    menu_choose_map: ChooseMapFn,
    menu: u32,
    handle: u32,
    address: String,
    server_origin: [f32; 3],
    map_name: String,
    reported: bool,
}

static CLIENT: Mutex<Option<Client>> = Mutex::new(None);

fn lock() -> std::sync::MutexGuard<'static, Option<Client>> {
    CLIENT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn module_path() -> Option<String> {
    // The shared search covers the executable, the engine `bin/`, and the active
    // mod's `bin/` - the Source location for `client.dll`.
    if let Some(found) = loader::find_module("client.dll") {
        return Some(found.to_string_lossy().into_owned());
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    // A Cargo test binary can sit several levels below the profile directory
    // (`target/<profile>/build/<unit>/<hash>/out`) under the newer build-dir
    // layout, while the modules were copied to `target/<profile>`. Walking up
    // finds them without hard-coding that layout.
    for ancestor in dir.ancestors() {
        for candidate in [
            ancestor.join("client.dll"),
            ancestor.join("deps").join("client.dll"),
            ancestor.join("bin").join("client.dll"),
        ] {
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
        }
    }
    Some(dir.join("client.dll").to_string_lossy().into_owned())
}

fn open() -> Result<Client, String> {
    let path = module_path().ok_or_else(|| {
        "could not find the executable, so client.dll was not looked for".to_string()
    })?;
    open_at(&path)
}

fn open_at(path: &str) -> Result<Client, String> {
    let module = loader::load_module(path, "client_interface_version")?;
    if !module.matches(loader::CLIENT_INTERFACE) {
        return Err(format!(
            "client.dll is interface {}.{}, but {} is needed",
            module.major(),
            module.minor(),
            loader::CLIENT_INTERFACE
        ));
    }

    unsafe fn sym<T: Copy>(module: &Module, name: &str) -> Result<T, String> {
        loader::resolve::<T>(module, name)
    }

    let create = unsafe { sym::<CreateFn>(&module, "client_create_ipv4") }?;
    let create_with_name = unsafe { sym::<CreateWithNameFn>(&module, "client_create_with_name") }?;
    let connect = unsafe { sym::<HandleFn>(&module, "client_connect") }?;
    let disconnect = unsafe { sym::<HandleFn>(&module, "client_disconnect") }?;
    let destroy = unsafe { sym::<HandleFn>(&module, "client_destroy") }?;
    let state = unsafe { sym::<HandleFn>(&module, "client_connection") }?;
    let packets = unsafe { sym::<HandleFn>(&module, "client_packets") }?;
    let player_id = unsafe { sym::<HandleFn>(&module, "client_player_id") }?;
    let tick = unsafe { sym::<TickFn>(&module, "client_tick") }?;
    let origin = unsafe { sym::<VectorFn>(&module, "client_origin") }?;
    let player_origin = unsafe { sym::<PlayerOriginFn>(&module, "client_player_origin") }?;
    let player_name = unsafe { sym::<PlayerNameFn>(&module, "client_player_name") }?;
    let map_state = unsafe { sym::<HandleFn>(&module, "client_map_state") }?;
    let map_state_name = unsafe { sym::<MapStateNameFn>(&module, "client_map_state_name") }?;
    let map_state_progress = unsafe { sym::<HandleFn>(&module, "client_map_state_progress") }?;
    let menu_create = unsafe { sym::<CreateMenuFn>(&module, "client_menu_create") }?;
    let menu_is_open = unsafe { sym::<HandleFn>(&module, "client_menu_is_open") }?;
    let menu_close = unsafe { sym::<HandleFn>(&module, "client_menu_close") }?;
    let menu_open_pause = unsafe { sym::<HandleFn>(&module, "client_menu_open_pause") }?;
    let menu_open_main = unsafe { sym::<HandleFn>(&module, "client_menu_open_main") }?;
    let menu_screen = unsafe { sym::<HandleFn>(&module, "client_menu_screen") }?;
    let menu_key = unsafe { sym::<MenuKeyFn>(&module, "client_menu_key") }?;
    let menu_back = unsafe { sym::<MenuBackFn>(&module, "client_menu_back") }?;
    let menu_draw = unsafe { sym::<MenuDrawFn>(&module, "client_menu_draw") }?;
    let menu_draw_hint = unsafe { sym::<MenuHintFn>(&module, "client_menu_draw_hint") }?;
    let menu_set_maps = unsafe { sym::<SetMapsFn>(&module, "client_menu_set_maps") }?;
    let menu_map_count = unsafe { sym::<HandleFn>(&module, "client_menu_map_count") }?;
    let menu_map_name = unsafe { sym::<MapNameFn>(&module, "client_menu_map_name") }?;
    let menu_chosen_map = unsafe { sym::<ChosenMapFn>(&module, "client_menu_chosen_map") }?;
    let menu_choose_map = unsafe { sym::<ChooseMapFn>(&module, "client_menu_choose_map") }?;

    Ok(Client {
        create,
        create_with_name,
        connect,
        disconnect,
        destroy,
        state,
        packets,
        player_id,
        tick,
        origin,
        player_origin,
        player_name,
        map_state,
        map_state_name,
        map_state_progress,
        menu_create,
        menu_is_open,
        menu_close,
        menu_open_pause,
        menu_open_main,
        menu_screen,
        menu_key,
        menu_back,
        menu_draw,
        menu_draw_hint,
        menu_set_maps,
        menu_map_count,
        menu_map_name,
        menu_chosen_map,
        menu_choose_map,
        _module: module,
        menu: 0,
        handle: 0,
        address: String::new(),
        server_origin: [0.0; 3],
        map_name: String::new(),
        reported: false,
    })
}

fn with<R>(body: impl FnOnce(&mut Client) -> R) -> Option<R> {
    let mut slots = lock();
    if slots.is_none() {
        match open() {
            Ok(client) => *slots = Some(client),
            Err(error) => {
                let fresh = slots.as_ref().is_none_or(|c| !c.reported);
                if fresh {
                    say_error(format!("{error}: the menu and multiplayer are unavailable"));
                }
                return None;
            }
        }
    }
    let client = slots.as_mut()?;
    if !client.reported {
        client.reported = true;
    }
    Some(body(client))
}

pub fn parse_address(text: &str) -> Result<(Ipv4Addr, u16), String> {
    let text = text.trim();
    let (host, port) = match text.rsplit_once(':') {
        Some((host, port)) => {
            let port = port.trim();
            let port = if port.is_empty() {
                DEFAULT_PORT
            } else {
                port.parse::<u16>()
                    .map_err(|_| format!("\"{port}\" is not a port number"))?
            };
            (host.trim(), port)
        }
        None => (text, DEFAULT_PORT),
    };

    let loopback = host.is_empty() || host.eq_ignore_ascii_case("localhost");
    let host = if loopback {
        Ipv4Addr::LOCALHOST
    } else {
        host.parse::<Ipv4Addr>()
            .map_err(|_| format!("\"{host}\" is not an address I can reach"))?
    };
    if port == 0 {
        return Err("port 0 is not a port to connect to".to_string());
    }
    Ok((host, port))
}

fn pack(addr: Ipv4Addr) -> u32 {
    u32::from(addr)
}

// ------------------------------------------------------------------- menu

pub fn menu_is_open() -> bool {
    with(|client| {
        if client.menu == 0 {
            client.menu = unsafe { (client.menu_create)() };
        }
        if client.menu == 0 {
            return false;
        }
        unsafe { (client.menu_is_open)(client.menu) != 0 }
    })
    .unwrap_or(false)
}

pub fn menu_close() {
    with(|client| {
        if client.menu != 0 {
            unsafe { (client.menu_close)(client.menu) };
        }
    });
}

pub fn menu_open_pause() -> bool {
    with(|client| {
        if client.menu == 0 {
            client.menu = unsafe { (client.menu_create)() };
        }
        if client.menu == 0 {
            return false;
        }
        unsafe { (client.menu_open_pause)(client.menu) != 0 }
    })
    .unwrap_or(false)
}

pub fn menu_open_main() -> bool {
    with(|client| {
        if client.menu == 0 {
            client.menu = unsafe { (client.menu_create)() };
        }
        if client.menu == 0 {
            return false;
        }
        unsafe { (client.menu_open_main)(client.menu) != 0 }
    })
    .unwrap_or(false)
}

pub fn menu_screen() -> u32 {
    with(|client| {
        if client.menu == 0 {
            return SCREEN_MAIN;
        }
        unsafe { (client.menu_screen)(client.menu) }
    })
    .unwrap_or(SCREEN_MAIN)
}

pub fn menu_key(virtual_key: u16, sys: &mut CvarSystem) -> u32 {
    with(|client| {
        if client.menu == 0 {
            return MENU_NONE;
        }
        unsafe { (client.menu_key)(client.menu, u32::from(virtual_key), sys as *mut CvarSystem) }
    })
    .unwrap_or(MENU_NONE)
}

pub fn menu_back() -> u32 {
    with(|client| {
        if client.menu == 0 {
            return MENU_NONE;
        }
        unsafe { (client.menu_back)(client.menu) }
    })
    .unwrap_or(MENU_NONE)
}

pub fn menu_draw(sys: &CvarSystem, time: f32, width: u32, height: u32, batch: &mut TextBatch) {
    with(|client| {
        if client.menu == 0 {
            return;
        }
        unsafe {
            (client.menu_draw)(
                client.menu,
                sys as *const CvarSystem,
                time,
                width,
                height,
                batch as *mut TextBatch,
            )
        };
    });
}

pub fn menu_draw_hint(width: u32, height: u32, batch: &mut TextBatch) {
    with(|client| {
        let mut text = [0u8; 64];
        unsafe {
            (client.menu_draw_hint)(
                width,
                height,
                text.as_mut_ptr(),
                text.len() as u32,
                batch as *mut TextBatch,
            )
        };
    });
}

pub fn menu_set_maps(names: &[u8], count: u32) {
    with(|client| {
        if client.menu == 0 {
            return;
        }
        unsafe { (client.menu_set_maps)(client.menu, names.as_ptr(), count, names.len() as u32) };
    });
}

pub fn menu_map_count() -> u32 {
    with(|client| {
        if client.menu == 0 {
            return 0;
        }
        unsafe { (client.menu_map_count)(client.menu) }
    })
    .unwrap_or(0)
}

pub fn menu_map_name(index: u32, out: &mut [u8]) -> u32 {
    with(|client| {
        if client.menu == 0 {
            return 0;
        }
        unsafe { (client.menu_map_name)(client.menu, index, out.as_mut_ptr(), out.len() as u32) }
    })
    .unwrap_or(0)
}

pub fn menu_chosen_map(out: &mut [u8]) -> u32 {
    with(|client| {
        if client.menu == 0 {
            return 0;
        }
        unsafe { (client.menu_chosen_map)(client.menu, out.as_mut_ptr(), out.len() as u32) }
    })
    .unwrap_or(0)
}

pub fn menu_choose_map(index: u32) -> u32 {
    with(|client| {
        if client.menu == 0 {
            return 0;
        }
        unsafe { (client.menu_choose_map)(client.menu, index) }
    })
    .unwrap_or(0)
}

// -------------------------------------------------------------- network

/// Connect to a server, with an optional display name.
pub fn connect_with_name(text: &str, name: &str) {
    let (host, port) = match parse_address(text) {
        Ok(parsed) => parsed,
        Err(error) => {
            say_error(format!("connect: {error}"));
            return;
        }
    };

    close();

    with(|client| {
        // The current client.dll ABI has two constructors:
        // - client_create_ipv4(address, port), which supports any port;
        // - client_create_with_name(address, name, len), which has no port
        //   argument and therefore can only be used with DEFAULT_PORT.
        // Use the port-aware constructor for custom ports so connect() targets
        // the address the user actually entered instead of silently using 27015.
        let can_send_name = port == DEFAULT_PORT && !name.is_empty();
        let handle = unsafe {
            if can_send_name {
                let bytes = name.as_bytes();
                (client.create_with_name)(pack(host), bytes.as_ptr(), bytes.len() as u32)
            } else {
                (client.create)(pack(host), port)
            }
        };
        if handle == 0 {
            say_error(format!("connect: could not open a client for {host}:{port}"));
            return;
        }

        if !name.is_empty() && !can_send_name {
            say_ok(format!(
                "note: this client.dll ABI cannot pass a player name with a custom port; connecting to {host}:{port} without a custom name"
            ));
        }

        let started = unsafe { (client.connect)(handle) } != 0;
        client.handle = handle;
        client.address = format!("{host}:{port}");
        client.map_name.clear();
        if started {
            let label = if can_send_name {
                format!(" as {name}")
            } else {
                String::new()
            };
            say_ok(format!("connecting to {host}:{port}{label}"));
        } else {
            say_error(format!("connect: {host}:{port} refused the connection"));
        }
    });
}

/// Connect with no name; the server fills one in.
pub fn connect(text: &str) {
    connect_with_name(text, "");
}

pub fn close() {
    with(|client| {
        if client.handle == 0 {
            return;
        }
        unsafe {
            (client.disconnect)(client.handle);
            (client.destroy)(client.handle);
        }
        client.handle = 0;
        client.address.clear();
        client.map_name.clear();
        say_ok("disconnected");
    });
}

pub fn status() -> Option<String> {
    with(|client| {
        if client.handle == 0 {
            return None;
        }
        let state = unsafe { (client.state)(client.handle) };
        let name = match state {
            v if v == Connection::Connecting as u32 => "connecting",
            v if v == Connection::Connected as u32 => "connected",
            v if v == Connection::Lost as u32 => "lost the connection to",
            _ => "offline, having asked for",
        };
        let packets = unsafe { (client.packets)(client.handle) };
        let id = unsafe { (client.player_id)(client.handle) };
        Some(format!(
            "{name} {} as player {id}, {packets} packet(s) received, server position {:.0} {:.0} {:.0}",
            client.address,
            client.server_origin[0],
            client.server_origin[1],
            client.server_origin[2]
        ))
    })
    .flatten()
}

pub fn frame(cmd: &[f32; 7], dt: f32) {
    with(|client| {
        if client.handle == 0 {
            return;
        }
        let mut received = 0u32;
        unsafe { (client.tick)(client.handle, cmd.as_ptr(), dt, &mut received) };
        unsafe { (client.origin)(client.handle, client.server_origin.as_mut_ptr()) };
    });
}

pub fn map_state() -> u32 {
    with(|client| {
        if client.handle == 0 {
            return MAP_WAITING;
        }
        unsafe { (client.map_state)(client.handle) }
    })
    .unwrap_or(MAP_WAITING)
}

pub fn map_state_name() -> String {
    with(|client| {
        if client.handle == 0 {
            return String::new();
        }
        let mut buf = [0u8; 256];
        let written = unsafe {
            (client.map_state_name)(client.handle, buf.as_mut_ptr(), buf.len() as u32)
        };
        let text = std::str::from_utf8(&buf[..written as usize])
            .unwrap_or("")
            .to_string();
        if !text.is_empty() && text != client.map_name {
            client.map_name = text.clone();
        }
        text
    })
    .unwrap_or_default()
}

pub fn map_state_progress() -> u32 {
    with(|client| {
        if client.handle == 0 {
            return 0;
        }
        unsafe { (client.map_state_progress)(client.handle) }
    })
    .unwrap_or(0)
}

pub fn player_origin(slot: u32) -> Option<Vec3> {
    with(|client| {
        if client.handle == 0 {
            return None;
        }
        let mut out = [0.0f32; 3];
        let ok = unsafe { (client.player_origin)(client.handle, slot, out.as_mut_ptr()) };
        if ok == 0 {
            None
        } else {
            Some(Vec3::new(out[0], out[1], out[2]))
        }
    })
    .flatten()
}

pub fn player_name(slot: u32) -> Option<String> {
    with(|client| {
        if client.handle == 0 {
            return None;
        }
        let mut buf = [0u8; 64];
        let written =
            unsafe { (client.player_name)(client.handle, slot, buf.as_mut_ptr(), buf.len() as u32) };
        if written == 0 {
            return None;
        }
        std::str::from_utf8(&buf[..written as usize])
            .ok()
            .map(|s| s.to_string())
    })
    .flatten()
}

pub fn player_id() -> u32 {
    with(|client| {
        if client.handle == 0 {
            return 0;
        }
        unsafe { (client.player_id)(client.handle) }
    })
    .unwrap_or(0)
}

pub fn register_commands() {
    use engine::core::cvar::{register_command, CVarFlags};

    register_command(
        "connect",
        "Connects to a server, e.g. connect 127.0.0.1:27015.",
        CVarFlags::NONE,
        |_, args| {
            connect(args.trim());
        },
    );

    register_command(
        "disconnect",
        "Leaves the server and goes back to single player",
        CVarFlags::NONE,
        |_, _| close(),
    );

    register_command(
        "net_status",
        "Reports the connection state, packet count and server position",
        CVarFlags::NONE,
        |_, _| match status() {
            Some(line) => say_ok(line),
            None => say_ok("not connected"),
        },
    );

    register_command(
        "net_map",
        "Names the map the server is running, and the local download state",
        CVarFlags::NONE,
        |_, _| {
            let name = map_state_name();
            if name.is_empty() {
                say_ok("not connected, or the server has not said");
                return;
            }
            let state = match map_state() {
                MAP_DOWNLOADING => format!("downloading {}%", map_state_progress()),
                MAP_READY => "ready".to_string(),
                MAP_WAITING => "waiting for the server to say".to_string(),
                // The name slot carries the failure reason in this state, so
                // the reason is what the command ends up quoting.
                MAP_FAILED => "failed".to_string(),
                _ => "unknown".to_string(),
            };
            say_ok(format!("map {name} ({state})"));
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dll_path() -> std::path::PathBuf {
        let mut path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        path.push("..");
        path.push("client");
        path.push("target");
        path.push(if cfg!(debug_assertions) { "debug" } else { "release" });
        path.push("client.dll");
        path
    }

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn alone<R>(body: impl FnOnce() -> R) -> R {
        let _guard = TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *lock() = None;
        body()
    }

    #[test]
    fn a_bare_address_gets_the_default_port() {
        let (host, port) = parse_address("192.168.1.5").expect("should parse");
        assert_eq!(host.to_string(), "192.168.1.5");
        assert_eq!(port, DEFAULT_PORT);
    }

    #[test]
    fn a_port_can_be_given_after_the_host() {
        let (host, port) = parse_address("127.0.0.1:27016").expect("should parse");
        assert_eq!(host.to_string(), "127.0.0.1");
        assert_eq!(port, 27016);
    }

    #[test]
    fn a_port_with_no_host_means_loopback() {
        let (host, port) = parse_address(":27015").expect("should parse");
        assert_eq!(host, Ipv4Addr::LOCALHOST);
        assert_eq!(port, 27015);
    }

    #[test]
    fn localhost_is_loopback() {
        let (host, _) = parse_address("localhost").expect("should parse");
        assert_eq!(host, Ipv4Addr::LOCALHOST);
        let (host, _) = parse_address("LocalHost:1234").expect("should parse");
        assert_eq!(host, Ipv4Addr::LOCALHOST);
    }

    #[test]
    fn surrounding_space_is_ignored() {
        let (host, port) = parse_address("  10.0.0.7 : 30000 ").expect("should parse");
        assert_eq!(host.to_string(), "10.0.0.7");
        assert_eq!(port, 30000);
    }

    #[test]
    fn a_bad_port_or_host_is_an_error_rather_than_a_default() {
        assert!(parse_address("127.0.0.1:notaport").is_err());
        assert!(parse_address("127.0.0.1:99999").is_err());
        assert!(parse_address("127.0.0.1:0").is_err());
        assert!(parse_address("somewhere.example.com").is_err());
        assert!(parse_address("256.0.0.1").is_err());
    }

    #[test]
    fn addresses_survive_packing_for_the_boundary() {
        for text in ["127.0.0.1", "192.168.1.5", "10.0.0.7", "255.255.255.255"] {
            let (host, _) = parse_address(text).expect("should parse");
            assert_eq!(Ipv4Addr::from(pack(host)).to_string(), text);
        }
    }

    #[test]
    fn a_missing_client_dll_is_reported_with_the_path_that_was_tried() {
        alone(|| {
            let error = match open_at("no-such-client.dll") {
                Ok(_) => panic!("there should be no such module"),
                Err(error) => error,
            };
            assert!(
                error.contains("no-such-client.dll"),
                "the message should name the file: {error}"
            );
        });
    }

    #[test]
    fn the_frame_loop_calls_are_safe_with_nothing_connected() {
        alone(|| {
            assert_eq!(status(), None);
            close();
            frame(&[0.0; 7], 1.0 / 66.0);
            let mut batch = TextBatch::default();
            let sys = CvarSystem::new();
            menu_draw(&sys, 0.0, 1280, 720, &mut batch);
            assert!(batch.is_empty());
            menu_draw_hint(1280, 720, &mut batch);
            assert_eq!(map_state(), MAP_WAITING);
            assert_eq!(map_state_name(), "");
            assert_eq!(map_state_progress(), 0);
            assert_eq!(player_id(), 0);
            assert!(player_origin(0).is_none());
            assert!(player_name(0).is_none());
        });
    }

    #[test]
    fn a_bad_address_is_reported_on_the_console() {
        alone(|| {
            let console = std::sync::Arc::new(std::sync::Mutex::new(
                engine::core::console::Console::new(),
            ));
            engine::core::commands::attach(console.clone());
            connect("not-an-address");
            assert_eq!(status(), None);
            let text = console_text(&console);
            assert!(text.contains("connect:"), "nothing was reported:\n{text}");
        });
    }

    fn console_text(console: &std::sync::Mutex<engine::core::console::Console>) -> String {
        console
            .lock()
            .unwrap()
            .lines()
            .map(|line| line.text.clone())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn the_menu_reports_closed_before_it_has_been_opened() {
        alone(|| {
            if !dll_path().exists() {
                eprintln!("skipping: {} has not been built", dll_path().display());
                return;
            }
            let console = std::sync::Arc::new(std::sync::Mutex::new(
                engine::core::console::Console::new(),
            ));
            engine::core::commands::attach(console);
            assert!(!menu_is_open());
            assert!(menu_open_main());
            assert!(menu_is_open());
            let mut sys = CvarSystem::new();
            assert_eq!(menu_key(0x41, &mut sys), MENU_NONE);
            menu_close();
            assert!(!menu_is_open());
        });
    }

    #[test]
    fn the_menu_draws_into_the_overlay_the_launcher_owns() {
        alone(|| {
            if !dll_path().exists() {
                eprintln!("skipping: {} has not been built", dll_path().display());
                return;
            }
            engine::core::commands::attach(std::sync::Arc::new(std::sync::Mutex::new(
                engine::core::console::Console::new(),
            )));
            let mut sys = CvarSystem::new();
            sys.register(engine::core::cvar::ConVar::new(
                "sensitivity",
                "5",
                engine::core::cvar::CVarFlags::NONE,
                "a setting the menu edits",
            ));
            let mut batch = TextBatch::default();
            menu_draw(&sys, 0.0, 1280, 720, &mut batch);
            assert!(batch.is_empty());
            menu_open_main();
            menu_draw(&sys, 0.0, 1280, 720, &mut batch);
            assert!(batch.triangle_count() > 0);
            let before = batch.triangle_count();
            menu_draw_hint(1280, 720, &mut batch);
            assert!(batch.triangle_count() > before);
        });
    }

    #[test]
    fn the_launcher_reaches_a_real_server_through_the_loaded_module() {
        if !dll_path().exists() {
            eprintln!("skipping: {} has not been built", dll_path().display());
            return;
        }

        alone(|| {
            use engine::net::server::GameServer;
            use engine::physics::map;

            engine::core::commands::attach(std::sync::Arc::new(std::sync::Mutex::new(
                engine::core::console::Console::new(),
            )));

            let map_data = map::parse(
                &std::fs::read_to_string("maps/test_hall.map")
                    .expect("the test map should be readable"),
            )
            .expect("the test map should parse");
            let mut server = GameServer::bind(
                (std::net::Ipv4Addr::LOCALHOST, 0).into(),
                map_data.brushes.clone(),
                true,
            )
            .expect("the server should bind");
            let address = server.local_address();

            connect_with_name(&format!("127.0.0.1:{}", address.port()), "Tester");
            let line = status().expect("a connection should be open");
            assert!(line.contains(&address.port().to_string()), "got: {line}");
            assert!(line.contains("connecting"), "got: {line}");

            let dt = 1.0 / engine::net::protocol::TICKRATE;
            let mut connected = false;
            for _ in 0..200 {
                server.step(dt).expect("the server should tick");
                frame(&[0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0], dt);
                std::thread::sleep(std::time::Duration::from_millis(2));
                let line = status().expect("the link should still be open");
                if line.contains("connected") {
                    connected = true;
                    break;
                }
            }
            let line = status().expect("a connection should be open");
            assert!(connected, "never connected to {address}: {line}");
            assert!(
                !line.contains("0 packet(s) received"),
                "no snapshots arrived: {line}"
            );
            close();
            assert_eq!(status(), None);
        });
    }
}