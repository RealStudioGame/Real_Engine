//! A headless server, for hosting without a window.
//!
//! `real_engine_server -port 27015 +map test_hall` runs the authoritative
//! simulation and nothing else: no renderer, no console window, no local player.
//! It is the same [`GameServer`] the DLL exposes, so a dedicated box and a listen
//! server simulate identically — only the surrounding process differs.

use std::time::Duration;

use engine::core::commands;
use engine::net::protocol::{fnv1a_hash, TICKRATE};
use engine::net::server::GameServer;
use engine::physics::map;
use engine::physics::mapfile;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let port = arg_value(&args, "-port")
        .or_else(|| arg_value(&args, "+port"))
        .and_then(|value| value.parse().ok())
        .unwrap_or(engine::net::server::DEFAULT_PORT);
    let map_name = arg_value(&args, "+map").unwrap_or_else(|| "demo".to_string());
    let dedicated = !args.iter().any(|a| a == "-listen");

    let map_data = load_map(&map_name);
    let brushes = map_data.brushes;

    // The raw bytes of the map file, so a client without the map can download it.
    //
    // `find_path` walks the same directories `load_map` did, so the file read here
    // is the same one the geometry came from. A map that was loaded from the
    // built-in demo has no file, and `raw` is empty: the server announces a name
    // and a hash of nothing, and the client rightly decides it has nothing to
    // download and just connects.
    let raw = mapfile::find_path(&map_name)
        .and_then(|path| std::fs::read(path).ok())
        .unwrap_or_default();
    // The hash is over the file's bytes, not over the parsed geometry: a client
    // that got the file by any means — from the same directory, from a previous
    // download, from a shared `.bsp` — checks the same hash the server computes
    // and knows whether the two maps are the same world.
    let hash = fnv1a_hash(&raw);

    println!(
        "map {}: {} brushes, {} lights, hash {:016x}",
        map_name,
        brushes.len(),
        map_data.lights.len(),
        hash,
    );

    let address = ([0, 0, 0, 0], port).into();
    let mut server = GameServer::bind(address, brushes, dedicated)?;
    // Register the map with the server *before* any client connects. A client
    // that arrives to a server that has not set its map is told "no map", and
    // every handshake after that is spent catching up on a state the server
    // could have announced on the first connection.
    server.set_map(map_name.clone(), raw);
    println!(
        "server listening on {} ({}), tickrate {TICKRATE}",
        server.local_address(),
        if dedicated { "dedicated" } else { "listen" }
    );

    let interval = Duration::from_secs_f32(1.0 / TICKRATE);
    let mut next = std::time::Instant::now();
    let mut ticks: u64 = 0;
    let mut reported_clients = 0usize;

    loop {
        server.step(interval.as_secs_f32())?;
        ticks += 1;

        // Report a change in player count, so a log shows joins and leaves
        // without printing something every tick.
        let clients = server.client_count();
        if clients != reported_clients {
            println!("players: {clients}");
            reported_clients = clients;
        }

        next += interval;
        let now = std::time::Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            next = now;
        }

        // An hourly uptime line, so a log shows the server has been alive rather
        // than merely silent.
        let per_hour = TICKRATE as u64 * 3_600;
        if ticks > 0 && ticks.is_multiple_of(per_hour) {
            println!("uptime: {ticks} ticks");
        }
        if tick_limit(&args) == Some(ticks) {
            println!("tick limit reached, stopping after {ticks} ticks");
            break;
        }
    }
    Ok(())
}

/// The value that follows `flag`, if it is there.
fn arg_value(args: &[String], flag: &str) -> Option<String> {
    let index = args.iter().position(|a| a == flag)?;
    args.get(index + 1).cloned()
}

/// Stop after this many ticks, from `-ticks N`.
///
/// This exists so the server can be tested and scripted; without it a dedicated
/// server runs until the process is killed.
fn tick_limit(args: &[String]) -> Option<u64> {
    arg_value(args, "-ticks").and_then(|value| value.parse().ok())
}

/// Load a map in either format, through the shared loader.
///
/// The launcher, the server and this test all come through the same call, so a
/// change to how a map is found cannot leave the server hosting a different world
/// from the one the game is playing.
fn load_map(name: &str) -> map::MapData {
    let (loaded, source) = mapfile::load(name);
    println!(
        "map {name}: {} brushes, {} lights, from {}",
        loaded.brushes.len(),
        loaded.lights.len(),
        source.describe()
    );
    loaded
}

/// Keep the command system linked in, so `-dev` style flags behave the same as
/// in the launcher.
#[allow(dead_code)]
fn touch_console() {
    commands::register_builtins();
}