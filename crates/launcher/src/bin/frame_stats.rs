//! Render frames from a level and report what the numbers say.
//!
//!     cargo run --release --example frame_stats -- rain_valley
//!
//! Renders the same level from several angles and in dry weather and rain, reads each
//! frame back off the GPU, and prints the brightness numbers. With `--bmp` it also writes
//! the frames out as BMPs, so what the numbers claim can be looked at.
//!
//! This is how "the picture is too dark" becomes something a fix can be measured against:
//! a mean that is inside the readable range, almost nothing crushed or clipped, and a
//! colour count that says there is a picture there and not a flat wash.

use engine::math::QAngle;
use engine::physics::mapfile;
use engine::platform::Window;
use engine::render::capture::{write_bmp, write_png};
use engine::render::geometry::{build_world_mesh, Camera};
use engine::render::{Light, Renderer, Weather};
use engine::Vec3;

/// The view points tried, as `(label, eye, angles)`.
///
/// Deliberately varied: a level that only ever looks at one spot hides the bugs that
/// only appear at a grazing angle, from above, or at a distance. Pitch follows Source,
/// where a positive pitch looks down.
const VIEWS: [(&str, [f32; 3], [f32; 3]); 6] = [
    ("the spawn, looking along the valley", [-1400.0, -240.0, 17.0], [0.0, 0.0, 0.0]),
    ("the spawn, looking back the way it came", [-1400.0, -240.0, 17.0], [180.0, 0.0, 0.0]),
    ("above the level, looking down", [0.0, 0.0, 600.0], [45.0, 0.0, 0.0]),
    ("the middle of the level, at eye height", [0.0, 0.0, 65.0], [0.0, 10.0, 0.0]),
    ("a wall, close up", [700.0, 0.0, 65.0], [0.0, 0.0, 0.0]),
    ("the floor, from close above", [0.0, 0.0, 120.0], [60.0, 0.0, 0.0]),
];

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let map = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .cloned()
        .unwrap_or_else(|| "rain_valley".to_string());
    let write_images = args.iter().any(|a| a == "--bmp");
    let png = args.iter().any(|a| a == "--png");
    let debug = args.iter().any(|a| a == "--debug");
    // `--no-lights` isolates the sun and the sky from the lamps, which is how a frame
    // that is too bright gets attributed to one of the three.
    let no_lights = args.iter().any(|a| a == "--no-lights");
    // `--flat` turns the texture maps off, which isolates a texture that is too bright
    // from lighting that is too bright: same shading model, same lights, no albedo map.
    let flat = args.iter().any(|a| a == "--flat");
    // `--exposure N` for finding the value the picture wants to be read at.
    let exposure: Option<f32> = args
        .iter()
        .position(|a| a == "--exposure")
        .and_then(|at| args.get(at + 1))
        .and_then(|value| value.parse().ok());

    let (map, _) = mapfile::load(&map);
    if map.brushes.is_empty() {
        return Err(format!("no brushes in {map:?}"));
    }
    // The map's own sun, so a level with an `env_sun` is measured under it rather than
    // under the engine default - otherwise the tool reports a picture the game never shows.
    let sun = map.sun_or_default(engine::physics::map::SunSettings::default());
    eprintln!(
        "sun: direction {:?}, intensity {:.2}, ambient {:?} at {:.2}{}",
        sun.direction.to_array(),
        sun.intensity,
        sun.ambient.to_array(),
        sun.ambient_intensity,
        if map.sun.is_some() { " (from the map)" } else { " (engine default)" }
    );
    let mut lights: Vec<Light> = map
        .lights
        .iter()
        .map(|light| {
            Light::new(light.position, light.radius)
                .with_color(light.color)
                .with_intensity(light.intensity)
        })
        .collect();
    if no_lights {
        lights.clear();
    }
    eprintln!(
        "{} brushes, {} lamps, spawn {:?}",
        map.brushes.len(),
        lights.len(),
        map.spawn
    );

    let window = Window::new("Real Engine - frame stats", 640, 400).map_err(|e| e.to_string())?;
    let (width, height) = window.client_size();
    let mut renderer = Renderer::new(window.hwnd(), width, height).map_err(|e| e.to_string())?;
    renderer
        .upload_mesh(&build_world_mesh(&map.brushes))
        .map_err(|e| e.to_string())?;

    let mut unreadable = 0;
    let mut total = 0;

    for (label, eye, angles) in VIEWS {
        for rain in [0.0f32, 1.0f32] {
            let camera = Camera {
                eye: Vec3::new(eye[0], eye[1], eye[2]),
                angles: QAngle::new(angles[0], angles[1], angles[2]),
                fov: 90.0,
                ..Camera::default()
            };
            let weather = Weather {
                rain,
                time: 12.5,
                textures: !flat,
                exposure: exposure.unwrap_or(1.6),
                sun,
            };

            // Rendered more than once: the first frame of a fresh texture upload can land
            // before the copy, and a number read off an unfinished frame is worse than no
            // number at all.
            for _ in 0..3 {
                renderer
                    .render(&camera, &lights, weather)
                    .map_err(|e| e.to_string())?;
            }
let image = renderer.read_back_buffer().map_err(|e| e.to_string())?;
            total += 1;
            let readable = image.is_readable();
            if !readable {
                unreadable += 1;
            }
            println!(
                "{:<44} rain {:.0}  {}  {}{}",
                label,
                rain,
                image.summary(),
                if readable { "readable" } else { "UNREADABLE" },
                if image.looks_flat() { " (flat)" } else { "" }
            );
            if debug {
                let stats = renderer.stats();
                let forward = camera.angles.forward();
                println!(
                    "    forward {forward:?} near {} far {} drawn {} tris in {} calls",
                    camera.near, camera.far, stats.triangles, stats.draw_calls
                );
            }
            // PNG by default, because the point of the tool is looking at the frame; a
            // BMP is offered because it is a quarter of the writing effort.
            let stem = format!(
                "target/frame_{}_{}_{}",
                label.split(',').next().unwrap_or("view").replace(' ', "_"),
                rain as u8,
                total
            );
            if write_images {
                let name = format!("{stem}.bmp");
                write_bmp(std::path::Path::new(&name), &image).map_err(|e| e.to_string())?;
                println!("    wrote {name}");
            }
            if png || !write_images {
                let name = format!("{stem}.png");
                write_png(std::path::Path::new(&name), &image).map_err(|e| e.to_string())?;
                println!("    wrote {name}");
            }
        }
    }

    println!("\n{total} frames, {unreadable} unreadable");
    if unreadable > 0 {
        eprintln!("{unreadable} of {total} frames are outside the readable range");
        std::process::exit(1);
    }
    Ok(())
}







