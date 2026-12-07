//! A networked test game: this process hosts the server, and a client DLL talks to it.
//!
//! It runs both halves of a network game in one process without opening a window,
//! which is what makes the split testable: if `server.dll` and `client.dll` agree
//! on the protocol, a player really moves and the client's prediction stays close
//! to the server's position. Nothing here draws, so a failure points at the
//! network rather than at the renderer.
//!
//! Run it with `cargo run --release --bin network_test` or `+map test_hall`.

use std::time::Duration;

use engine::core::types::{Buttons, UserCmd};
use engine::net::client::{Connection, GameClient};
use engine::net::protocol::TICKRATE;
use engine::net::server::GameServer;
use engine::physics::map;
use engine::physics::mapfile;

/// How long the run lasts before stopping on its own.
///
/// Long enough for a player to fall, walk into a wall and be reconciled, short
/// enough that a mistake fails fast rather than hanging.
const RUN_TICKS: u32 = 400;

/// How far the client may sit from the server before the run fails.
///
/// The two halves simulate the same command from the same spawn, so they should
/// agree closely. A large gap means prediction has drifted and never corrected,
/// which is the failure this test exists to catch.
const MAX_DRIFT: f32 = 16.0;

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let map_name = arg(&args, "+map").unwrap_or_else(|| "test_hall".to_string());
    let map_data = load_map(&map_name);
    println!(
        "map {}: {} brushes, {} lights",
        map_name,
        map_data.brushes.len(),
        map_data.lights.len()
    );

    // Bind the server to an OS-chosen port on loopback, then connect a client to
    // whatever port it actually got. Two processes could run this at once.
    let mut server = GameServer::bind(
        (std::net::Ipv4Addr::LOCALHOST, 0).into(),
        map_data.brushes.clone(),
        true,
    )?;
    let address = server.local_address();
    println!("server on {address}, tickrate {TICKRATE}");

    let mut client = GameClient::new(address, "NetworkTest".to_string())?;
    // Both halves need the same geometry, or the client's prediction would differ
    // from the server's for reasons that have nothing to do with the network.
    client.set_world(map_data.brushes.clone());
    client.connect();
    println!("client connecting to {address}");

    let dt = 1.0 / TICKRATE;
    let interval = Duration::from_secs_f32(dt);
    let mut worst_drift = 0.0f32;
    let mut reconciled = 0u32;
    let mut peak_packets = 0u32;

    for tick in 0..RUN_TICKS {
        // Hold forward and look slightly around, so the run exercises movement,
        // gravity and prediction rather than standing still.
        let angles = engine::math::QAngle::new(-5.0, (tick as f32) * 0.5, 0.0);
        let cmd = UserCmd {
            buttons: Buttons(Buttons::IN_FORWARD | Buttons::IN_JUMP),
            forwardmove: 1.0,
            sidemove: 0.0,
            upmove: 0.0,
            viewangles: angles,
            sequence: tick,
        };

        // The server steps first: it is authoritative, so the client should be
        // answering a snapshot from this tick rather than the next one.
        server.step(dt)?;
        let received = client.tick(&cmd, dt);
        if received {
            reconciled += 1;
        }
        peak_packets = peak_packets.max(client.packets());

        if server.client_count() > 0 {
            let server_origin = server.origin_of_slot(0).expect("client 0");
            let drift = server_origin.distance(client.origin());
            worst_drift = worst_drift.max(drift);
        }

        std::thread::sleep(interval);
    }

    println!("--- results ---");
    println!("ticks:              {RUN_TICKS}");
    println!("server clients:     {}", server.client_count());
    println!("snapshots received: {reconciled}");
    println!("peak packets:       {peak_packets}");
    println!("worst drift:        {worst_drift:.2} units");
    println!(
        "final connection:   {:?}",
        client.connection()
    );
    println!(
        "client position:    {:.1} {:.1} {:.1}",
        client.origin().x,
        client.origin().y,
        client.origin().z
    );

    // Each of these is a way the two halves could fail to agree, so each is
    // reported separately rather than as one pass or fail.
    let mut failures: Vec<&str> = Vec::new();
    if server.client_count() == 0 {
        failures.push("the server never saw a client");
    }
    if client.connection() != Connection::Connected {
        failures.push("the client never reported itself connected");
    }
    if reconciled < RUN_TICKS / 4 {
        failures.push("the client received too few snapshots");
    }
    if worst_drift > MAX_DRIFT {
        failures.push("prediction drifted further than the client can reconcile");
        println!("  drift was {worst_drift:.1} units");
    }

    if failures.is_empty() {
        println!("network test passed");
        Ok(())
    } else {
        for failure in &failures {
            eprintln!("FAILED: {failure}");
        }
        Err(format!("{} network check(s) failed", failures.len()))
    }
}

/// The value that follows `flag`, if it is there.
fn arg(args: &[String], flag: &str) -> Option<String> {
    let index = args.iter().position(|a| a == flag)?;
    args.get(index + 1).cloned()
}

/// Load a map in either format, through the shared loader.
///
/// The launcher, the server and this test all come through the same call, so a
/// change to how a map is found cannot leave the server hosting a different world
/// from the one the game is playing.
fn load_map(name: &str) -> map::MapData {
    let (loaded, source) = mapfile::load(name);
    println!("map {name}: {} brushes, {} lights, from {}", loaded.brushes.len(), loaded.lights.len(), source.describe());
    loaded
}
