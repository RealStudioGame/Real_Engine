//! Convert a map between the formats the engine reads, and compile the result.
//!
//!     cargo run --example convert_map -- rain_valley
//!
//! The engine can load a `.vmf`, a `.map` and a `.bsp`, but only the `.map` can be
//! round-tripped by the editor. This converts whatever is there into a `.map` and writes
//! the matching `.bsp` next to it, so a level authored in Hammer is editable and loadable
//! by the game without anyone having to touch the file by hand.
//!
//! Only geometry, lights and the spawn move across. Brush entities - the door, the lift,
//! the triggers - are written as comments, because the `.map` format has nowhere to put
//! entity keys. The comments are the record of what is there; the engine still gets its
//! entities from the sibling `.vmf`, which `mapfile` looks for.

use engine::physics::map;
use engine::physics::mapfile;

fn main() {
    let Some(name) = std::env::args().nth(1) else {
        eprintln!("usage: cargo run --example convert_map -- <map name or path>");
        std::process::exit(2);
    };

    let (data, from) = mapfile::load(&name);
    if data.brushes.is_empty() {
        eprintln!("{name}: nothing to convert");
        std::process::exit(1);
    }

    // Named rather than printed and thrown away: a player watching the conversion wants
    // to know which of three files it actually read.
    println!("read {}", from.describe());

    let text = map::write(&data, &[]);
    // Named after the file it came from, not after what was asked for: converting a
    // direct path should not scatter copies under `maps` under a name nobody typed.
    let stem = from
        .path()
        .and_then(|path| path.file_stem())
        .unwrap_or(std::ffi::OsStr::new(&name))
        .to_string_lossy()
        .into_owned();
    let out = match from.path() {
        // Beside the source, so `maps/rain_valley.vmf` becomes `maps/rain_valley.map`.
        Some(path) => path.with_extension("map").to_string_lossy().into_owned(),
        None => format!("maps/{stem}.map"),
    };
    if let Err(error) = std::fs::write(&out, &text) {
        eprintln!("{out}: {error}");
        std::process::exit(1);
    }
    println!("wrote {out} ({} brushes, {} lights)", data.brushes.len(), data.lights.len());

    // Compiled straight away rather than left to the game: the point of the conversion is
    // that `map` loads the result on the next run, and a stale cache hides a broken write.
    match map::parse(&text) {
        Err(error) => {
            eprintln!("{out}: written but does not read back: {error}");
            std::process::exit(1);
        }
        Ok(parsed) => match mapfile::compile_beside(std::path::Path::new(&out), &parsed) {
            Ok(bsp) => println!("wrote {}", bsp.display()),
            Err(error) => {
                eprintln!("{out}: compile failed: {error}");
                std::process::exit(1);
            }
        },
    }
}