//! The `server` module, loaded as a DLL by the launcher.
//!
//! The mirror image of `client_dll.rs`: same shape of boundary, opposite
//! responsibility. This module owns the world and decides what happened, and it
//! exports no way to move a player directly — a host sends input and reads state,
//! exactly as a network client would.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use engine::net::protocol::TICKRATE;
use engine::net::server::GameServer;
use engine::physics::brush::Brush;

const SERVER_INTERFACE_MAJOR: u32 = 1;
const SERVER_INTERFACE_MINOR: u32 = 1; // bumped: `server_set_map` was added

const MAX_SERVERS: usize = 4;
const DEFAULT_PORT: u16 = 27015;

static SERVERS: Mutex<Vec<Option<GameServer>>> = Mutex::new(Vec::new());

fn lock_ready() -> MutexGuard<'static, Vec<Option<GameServer>>> {
    let mut slots = lock();
    while slots.len() < MAX_SERVERS {
        slots.push(None);
    }
    slots
}

static TICKS_SIMULATED: AtomicU32 = AtomicU32::new(0);

#[no_mangle]
pub extern "C" fn server_interface_version() -> u32 {
    (SERVER_INTERFACE_MAJOR << 16) | SERVER_INTERFACE_MINOR
}

#[no_mangle]
pub extern "C" fn server_interface_major() -> u32 {
    SERVER_INTERFACE_MAJOR
}

#[no_mangle]
pub extern "C" fn server_tickrate() -> f32 {
    TICKRATE
}

#[no_mangle]
pub extern "C" fn server_default_port() -> u16 {
    DEFAULT_PORT
}

#[no_mangle]
pub extern "C" fn server_create(address: u32, dedicated: u32) -> u32 {
    let port = ((address >> 8) & 0xffff) as u16;
    let host = (address & 0xff) as u8;
    let addr = std::net::SocketAddr::new(
        std::net::IpAddr::V4(std::net::Ipv4Addr::new(host, 0, 0, 1)),
        port,
    );
    let Ok(server) = GameServer::bind(addr, Vec::new(), dedicated != 0) else {
        return 0;
    };
    let mut slots = lock_ready();
    let Some(index) = slots.iter().position(Option::is_none) else {
        return 0;
    };
    slots[index] = Some(server);
    (index + 1) as u32
}

/// Register the map the server is running, for the client's benefit.
///
/// `name` is the map's name (with or without extension) and `data` is the raw
/// bytes of the file. Both are borrowed for the duration of the call; the server
/// copies them into its own storage, so the caller can free them afterwards.
///
/// This is what makes `ServerInfo` and the map-download path work: without it,
/// every client is told the map has no name and no hash, and downloads nothing.
///
/// # Safety
///
/// `name` must point at `name_len` readable bytes, and `data` at `data_len`
/// readable bytes. Both may be null, in which case the map is left alone; a
/// null `name` with a non-zero `name_len` is a caller error and is treated as
/// a length of zero.
#[no_mangle]
pub unsafe extern "C" fn server_set_map(
    handle: u32,
    name: *const u8,
    name_len: u32,
    data: *const u8,
    data_len: u32,
) -> u32 {
    let name_bytes = if name.is_null() || name_len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(name, name_len as usize)
    };
    let data_bytes = if data.is_null() || data_len == 0 {
        &[][..]
    } else {
        std::slice::from_raw_parts(data, data_len as usize)
    };
    let Ok(name) = std::str::from_utf8(name_bytes) else {
        return 0;
    };
    // Do not report success when the handle does not refer to a live server.
    match with_server(handle, |server| {
        server.set_map(name.to_string(), data_bytes.to_vec());
    }) {
        Some(()) => 1,
        None => 0,
    }
}

fn write_u32(out: *mut u32, value: u32) {
    unsafe {
        if !out.is_null() {
            *out = value;
        }
    }
}

fn lock() -> MutexGuard<'static, Vec<Option<GameServer>>> {
    SERVERS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn with_server<R>(handle: u32, body: impl FnOnce(&mut GameServer) -> R) -> Option<R> {
    let index = slot_of(handle)?;
    let mut slots = lock();
    slots.get_mut(index)?.as_mut().map(body)
}

fn slot_of(handle: u32) -> Option<usize> {
    if handle == 0 || handle as usize > MAX_SERVERS {
        return None;
    }
    Some(handle as usize - 1)
}

#[no_mangle]
pub extern "C" fn server_make_address(host: u8, port: u16) -> u32 {
    (host as u32 & 0xff) | ((port as u32) << 8)
}

#[no_mangle]
pub unsafe extern "C" fn server_set_world(handle: u32, boxes: *const f32, count: u32) -> u32 {
    const MAX_BOXES: usize = 4096;
    let count = (count as usize).min(MAX_BOXES);
    let mut brushes = Vec::with_capacity(count);
    for i in 0..count {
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
    // Keep the C ABI return value consistent: 1 means a live server was updated.
    match with_server(handle, |server| server.set_world(brushes)) {
        Some(()) => 1,
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn server_address(handle: u32) -> u32 {
    with_server(handle, |server| {
        let addr = server.local_address();
        let port = addr.port();
        let host = addr.ip().to_string().parse::<u8>().unwrap_or(127);
        (host as u32 & 0xff) | ((port as u32) << 8)
    })
    .unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn server_step(handle: u32, dt: f32, clients: *mut u32) -> u32 {
    let result = with_server(handle, |server| match server.step(dt) {
        Ok(()) => Some(server.client_count()),
        Err(error) => {
            eprintln!("server: {error}");
            None
        }
    });
    match result {
        Some(Some(count)) => {
            write_u32(clients, count as u32);
            1
        }
        Some(None) => {
            write_u32(clients, 0);
            1
        }
        None => {
            write_u32(clients, 0);
            0
        }
    }
}

#[no_mangle]
pub extern "C" fn server_run(handle: u32, ticks: u32) -> u32 {
    let interval = Duration::from_secs_f32(1.0 / TICKRATE);
    let mut ran = 0u32;
    for _ in 0..ticks {
        let started = Instant::now();
        let ok = with_server(handle, |server| server.step(interval.as_secs_f32()).is_ok());
        match ok {
            Some(true) => {}
            _ => break,
        }
        ran = ran.wrapping_add(1);
        TICKS_SIMULATED.fetch_add(1, Ordering::Relaxed);
        let elapsed = started.elapsed();
        if elapsed < interval {
            std::thread::sleep(interval - elapsed);
        }
    }
    ran
}

#[no_mangle]
pub extern "C" fn server_client_count(handle: u32) -> u32 {
    with_server(handle, |server| server.client_count() as u32).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn server_client_origin(handle: u32, slot: u32, out: *mut f32) -> u32 {
    let Some(origin) = with_server(handle, |server| server.origin_of_slot(slot as usize)) else {
        return 0;
    };
    match origin {
        Some(origin) => {
            if !out.is_null() {
                *out = origin.x;
                *out.add(1) = origin.y;
                *out.add(2) = origin.z;
            }
            1
        }
        None => 0,
    }
}

#[no_mangle]
pub extern "C" fn server_is_dedicated(handle: u32) -> u32 {
    with_server(handle, |server| u32::from(server.is_dedicated())).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn server_destroy(handle: u32) -> u32 {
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

#[cfg(test)]
mod tests {
    use super::*;

    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct Table(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    impl Drop for Table {
        fn drop(&mut self) {
            let mut slots = lock();
            for slot in slots.iter_mut() {
                *slot = None;
            }
        }
    }

    fn table() -> Table {
        Table(
            TEST_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        )
    }

    fn any_port() -> u32 {
        server_make_address(127, 0)
    }

    #[test]
    fn a_server_handle_tracks_a_real_socket() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        assert!(handle != 0);
        assert_eq!(server_client_count(handle), 0);
        assert_eq!(server_is_dedicated(handle), 1);
        let second = server_create(any_port(), 1);
        assert!(second != 0 && second != handle, "servers collided");
        server_destroy(handle);
        server_destroy(second);
    }

    #[test]
    fn the_interface_version_is_encoded_as_major_minor() {
        let _table = table();
        let version = server_interface_version();
        assert_eq!(version >> 16, SERVER_INTERFACE_MAJOR);
        assert_eq!(version & 0xffff, SERVER_INTERFACE_MINOR);
        assert_eq!(server_interface_major(), SERVER_INTERFACE_MAJOR);
    }

    #[test]
    fn the_module_agrees_with_the_client_on_the_tickrate_and_port() {
        let _table = table();
        assert_eq!(server_tickrate(), 66.0);
        assert_eq!(server_default_port(), 27015);
        assert_eq!(server_default_port(), engine::net::server::DEFAULT_PORT);
    }

    #[test]
    fn an_address_round_trips_through_the_packed_form() {
        let _table = table();
        let packed = server_make_address(127, 27016);
        assert_eq!((packed >> 8) & 0xffff, 27016);
        assert_eq!(packed & 0xff, 127);
    }

    #[test]
    fn handle_zero_is_never_valid() {
        let _table = table();
        assert_eq!(slot_of(0), None);
        assert_eq!(server_destroy(0), 0);
        assert_eq!(server_step(0, 1.0 / 66.0, std::ptr::null_mut()), 0);
        assert_eq!(server_client_count(0), 0);
        assert_eq!(server_is_dedicated(0), 0);
        assert_eq!(server_address(0), 0);
    }

    #[test]
    fn a_handle_beyond_the_table_is_refused() {
        let _table = table();
        assert_eq!(slot_of((MAX_SERVERS + 1) as u32), None);
        assert_eq!(server_destroy(9999), 0);
        assert_eq!(server_run(9999, 1), 0);
    }

    #[test]
    fn a_server_can_be_created_and_destroyed() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        assert!(handle != 0, "a server should be created");
        assert_eq!(server_is_dedicated(handle), 1);
        assert_eq!(server_client_count(handle), 0);
        assert_eq!(server_destroy(handle), 1);
        assert_eq!(server_destroy(handle), 0, "destroying twice is a no-op");
    }

    #[test]
    fn the_real_port_is_reported_after_binding_an_ephemeral_one() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let packed = server_address(handle);
        let port = ((packed >> 8) & 0xffff) as u16;
        assert!(port > 0, "the real port should be reported, got {port}");
        assert_eq!(packed & 0xff, 127);
        server_destroy(handle);
    }

    #[test]
    fn a_world_of_boxes_is_accepted_through_the_boundary() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let boxes = [
            -512.0, -512.0, -64.0, 512.0, 512.0, 0.0, //
            -64.0, -64.0, 0.0, 64.0, 64.0, 64.0,
        ];
        assert_eq!(unsafe { server_set_world(handle, boxes.as_ptr(), 2) }, 1);
        server_destroy(handle);
    }

    #[test]
    fn setting_a_world_on_an_invalid_handle_is_refused() {
        let _table = table();
        assert_eq!(unsafe { server_set_world(0, std::ptr::null(), 0) }, 0);
        assert_eq!(unsafe { server_set_world(9999, std::ptr::null(), 0) }, 0);
    }

    #[test]
    fn a_null_box_pointer_loads_an_empty_world_rather_than_faulting() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        assert_eq!(unsafe { server_set_world(handle, std::ptr::null(), 4) }, 1);
        server_destroy(handle);
    }

    #[test]
    fn stepping_a_server_with_nobody_connected_succeeds() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let mut clients = 99u32;
        assert_eq!(server_step(handle, 1.0 / 66.0, &mut clients), 1);
        assert_eq!(clients, 0, "no client has connected");
        server_destroy(handle);
    }

    #[test]
    fn stepping_reports_how_many_clients_are_connected() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let packed = server_address(handle);
        let port = ((packed >> 8) & 0xffff) as u16;

        let peer = std::net::UdpSocket::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("peer");
        peer.send_to(
            &engine::net::protocol::encode_connect(),
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        )
        .expect("connect");
        for _ in 0..5 {
            server_step(handle, 1.0 / 66.0, std::ptr::null_mut());
        }
        let cmd = engine::net::protocol::encode_command(
            engine::core::types::PlayerId(0),
            &engine::core::types::UserCmd::default(),
        );
        peer.send_to(&cmd, std::net::SocketAddr::from(([127, 0, 0, 1], port)))
            .expect("send");
        let mut clients = 0u32;
        for _ in 0..200 {
            server_step(handle, 1.0 / 66.0, &mut clients);
            if clients > 0 {
                break;
            }
        }
        assert_eq!(clients, 1, "the server should have seen the command");
        server_destroy(handle);
    }

    #[test]
    fn a_clients_position_is_readable_after_it_connects() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let packed = server_address(handle);
        let port = ((packed >> 8) & 0xffff) as u16;

        let floor = [-512.0f32, -512.0, -64.0, 512.0, 512.0, 0.0];
        unsafe { server_set_world(handle, floor.as_ptr(), 1) };

        let peer = std::net::UdpSocket::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("peer");
        peer.send_to(
            &engine::net::protocol::encode_connect(),
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        )
        .expect("connect");
        for _ in 0..5 {
            server_step(handle, 1.0 / 66.0, std::ptr::null_mut());
        }
        peer.send_to(
            &engine::net::protocol::encode_command(
                engine::core::types::PlayerId(0),
                &engine::core::types::UserCmd::default(),
            ),
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        )
        .expect("send");
        for _ in 0..200 {
            server_step(handle, 1.0 / 66.0, std::ptr::null_mut());
            if server_client_count(handle) > 0 {
                break;
            }
        }
        let mut origin = [0.0f32; 3];
        assert_eq!(
            unsafe { server_client_origin(handle, 0, origin.as_mut_ptr()) },
            1
        );
        assert!(origin[2] >= 0.0, "fell through the floor: {origin:?}");
        assert_eq!(
            unsafe { server_client_origin(handle, 5, origin.as_mut_ptr()) },
            0
        );
        server_destroy(handle);
    }

    #[test]
    fn a_null_output_pointer_does_not_crash() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        assert_eq!(
            unsafe { server_client_origin(handle, 0, std::ptr::null_mut()) },
            0
        );
        server_destroy(handle);
    }

    #[test]
    fn running_ticks_advances_the_clock_and_returns_the_count() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let ran = server_run(handle, 2);
        assert!(ran > 0 && ran <= 2, "ran {ran} ticks");
        server_destroy(handle);
    }

    #[test]
    fn several_servers_can_run_at_once() {
        let _table = table();
        let mut handles = Vec::new();
        for _ in 0..MAX_SERVERS {
            let handle = server_create(any_port(), 1);
            if handle != 0 {
                handles.push(handle);
            }
        }
        assert_eq!(handles.len(), MAX_SERVERS, "the table should fill up");
        let unique: std::collections::HashSet<u32> = handles.iter().copied().collect();
        assert_eq!(unique.len(), MAX_SERVERS, "each needs its own slot");
        let ports: std::collections::HashSet<u32> = handles
            .iter()
            .map(|h| (server_address(*h) >> 8) & 0xffff)
            .collect();
        assert_eq!(ports.len(), MAX_SERVERS, "ports should differ");
        for handle in handles {
            server_destroy(handle);
        }
    }

    #[test]
    fn slots_are_reused_after_a_server_is_destroyed() {
        let _table = table();
        let first = server_create(any_port(), 1);
        server_destroy(first);
        let second = server_create(any_port(), 1);
        assert!(second != 0, "a freed slot should be available again");
        server_destroy(second);
    }

    // ------------------------------------------------------- server_set_map

    #[test]
    fn a_map_can_be_registered_and_a_handshake_announces_it() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        let name = b"test_hall";
        let data = b"some map bytes";
        assert_eq!(
            unsafe {
                server_set_map(
                    handle,
                    name.as_ptr(),
                    name.len() as u32,
                    data.as_ptr(),
                    data.len() as u32,
                )
            },
            1
        );

        // Connect and read the two answers: the slot, then the server info.
        let packed = server_address(handle);
        let port = ((packed >> 8) & 0xffff) as u16;
        let peer = std::net::UdpSocket::bind(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .expect("peer");
        peer.send_to(
            &engine::net::protocol::encode_connect(),
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        )
        .expect("connect");
        server_step(handle, 1.0 / 66.0, std::ptr::null_mut());
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut buffer = [0u8; 1500];
        let (c1, _) = peer.recv_from(&mut buffer).expect("slot");
        assert!(engine::net::protocol::decode_connect_ok(&buffer[..c1]).is_ok());
        let (c2, _) = peer.recv_from(&mut buffer).expect("info");
        let (announced, hash, _) =
            engine::net::protocol::decode_server_info(&buffer[..c2]).expect("info");
        assert_eq!(announced, "test_hall");
        assert_eq!(hash, engine::net::protocol::fnv1a_hash(data));
        server_destroy(handle);
    }

    #[test]
    fn a_map_registered_on_an_invalid_handle_is_refused() {
        let _table = table();
        for handle in [0, (MAX_SERVERS + 1) as u32, 9999] {
            assert_eq!(
                unsafe {
                    server_set_map(
                        handle,
                        b"x".as_ptr(),
                        1,
                        b"y".as_ptr(),
                        1,
                    )
                },
                0,
                "invalid handle {handle} must be refused",
            );
        }
    }

    #[test]
    fn a_map_with_a_null_name_is_treated_as_empty() {
        let _table = table();
        let handle = server_create(any_port(), 1);
        // Null name, null data: legal, means "no map to sync".
        assert_eq!(
            unsafe { server_set_map(handle, std::ptr::null(), 0, std::ptr::null(), 0) },
            1
        );
        server_destroy(handle);
    }
}