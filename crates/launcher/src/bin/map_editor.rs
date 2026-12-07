//! The map editor's window: input, drawing, and nothing else.
//!
//! Every decision - where a brush goes, what a click does, what a save contains - lives
//! in [`engine::editor`], where it can be tested. This file turns key presses into
//! calls on it and draws what comes back, and is deliberately kept dull for that reason.

use engine::editor::{Editor, Tool, FAST_MULTIPLIER, FLY_SPEED, GRID, GRID_EXTENT};
use engine::math::{Aabb, Vec3};
use engine::physics::brush::Brush;
use engine::platform::{CursorLock, Key, Window};
use engine::render::geometry::{build_world_mesh, Camera};
use engine::render::hud::{Rect, TextBatch, palette};
use engine::render::{Renderer, Weather};

/// Win32 virtual key codes, for the keys that produce no character.
mod vk {
    pub const SPACE: u16 = 0x20;
    pub const Z: u16 = 0x5A;
    pub const X: u16 = 0x58;
    pub const G: u16 = 0x47;
    pub const P: u16 = 0x50;
    pub const L: u16 = 0x4C;
    pub const S: u16 = 0x53;
    pub const O: u16 = 0x4F;
    pub const F1: u16 = 0x70;
    pub const F2: u16 = 0x71;
    /// `1`, the first of the quick-pick material keys.
    pub const ONE: u16 = 0x31;
    /// How many materials a digit key picks directly.
    ///
    /// The palette is longer than this - it is
    /// [`engine::physics::map::MATERIAL_NAMES`] - so the rest are reached with the
    /// cycle key. Hard-coded to nine because that is how many digit keys there are, not
    /// because the palette is nine long.
    pub const MATERIALS: u16 = 9;
    /// `M`, which walks the whole palette rather than the first nine.
    pub const M: u16 = 0x4D;
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // `--export` loads, saves and quits without opening a window: the same code the
    // editor runs for `Ctrl+S`, reachable from a script so a conversion can be checked
    // without a person at the keyboard.
    let export = args.iter().any(|a| a == "--export");
    let requested = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("untitled"));

    // A name is the part without a directory or an extension, because that is what the
    // status bar shows and what `entity_list` and the console report. Where the file
    // lives is kept separately: `map_editor C:\maps\level.vmf` has to save back to
    // `C:\maps\level.map` and not into the working directory.
    let stem = requested
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| requested.to_string_lossy().into_owned());
    let directory = match requested.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => std::path::PathBuf::from("maps"),
    };

    let mut window = Window::new("Real Engine - Map Editor", 1280, 800)
        .map_err(|e| format!("creating the window: {e}"))?;
    let (mut width, mut height) = window.client_size();
    let mut renderer = Renderer::new(window.hwnd(), width, height)
        .map_err(|e| format!("creating the renderer: {e}"))?;

    let mut editor = Editor::new(&stem);
    let mut log: Vec<String> = Vec::new();

    /// Print a report to the console and keep it in the on-screen log.
    ///
    /// Takes `impl Into<Report>` so the same call handles a report from the editor and a
    /// plain message about the file system, which has no editor state behind it.
    fn say(log: &mut Vec<String>, report: impl Into<engine::editor::Report>) {
        let message = report.into().message;
        if message.is_empty() {
            return;
        }
        eprintln!("{message}");
        // Bounded: a held key can produce a lot of these and an unbounded log is a leak
        // with a user interface.
        if log.len() >= 200 {
            log.remove(0);
        }
        log.push(message);
    }
    say(&mut log, format!("editing {stem}"));

    // A `.map` first, then the `.vmf` the level was authored in, so opening something
    // that exists as either does something rather than starting an empty map beside it.
    // A `.bsp` is not offered: it is binary, and the convert_map example is how one
    // becomes something editable.
    let candidates = [
        directory.join(format!("{stem}.map")),
        directory.join(format!("{stem}.vmf")),
    ];
    let mut opened = false;
    for path in &candidates {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let shown = path.display().to_string();
// The extension, not `Path::ends_with`: that asks whether the last component of the
        // path *is* ".map", which is never true for a real file name.
        let report = if path.extension().is_some_and(|e| e == "map") {
            editor.load_text(&text, &stem)
        } else {
            // A `.vmf` is read through the same path the game uses, so what the editor
            // shows is what the game will load - including its entities, which the
            // `.map` format has nowhere to put.
            match engine::physics::vmf::parse(&text) {
                Ok(file) => {
                    let (brushes, lights, spawn, sun) =
                        engine::physics::vmf::to_map_data_with_sun(&file);
                    editor.load_map(
                        engine::physics::MapData {
                            spawn,
                            brushes,
                            lights,
                            surfaces: Vec::new(),
                            material_names: Vec::new(),
                            named_materials: Vec::new(),
                            sun,
                        },
                        &stem,
                    )
                }
                Err(error) => engine::editor::Report::from(format!("{shown}: {error}")),
            }
        };
        say(&mut log, report);
        opened = true;
        break;
    }
    if !opened {
        let tried: Vec<String> = candidates
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        say(
            &mut log,
            format!("none of {} is there, starting empty", tried.join(" or ")),
        );
        say(
            &mut log,
            format!(
                "the spawn at {:?} has nothing under it, and a player will fall",
                editor.spawn()
            ),
        );
    } else if !editor.spawn_has_ground() {
        say(
            &mut log,
            format!(
                "the spawn at {:?} has nothing under it, and a player will fall",
                editor.spawn()
            ),
        );
    }

    if export {
        // A window and a renderer are already up by this point, which is wasteful for a
        // script but keeps one save path rather than two.
        say(&mut log, save(&mut editor, &directory));
        return Ok(());
    }

    let mut lock: Option<CursorLock> = None;
    let mut looking = false;
    let mut was_left_down = false;
    let mut running = true;
    // Frames the display refused to show. Counted rather than treated as a quit.
    let mut dropped = 0u64;
    let mut last = std::time::Instant::now();
    let mut batch = TextBatch::default();

while running {
        let now = std::time::Instant::now();
        let dt = (now - last).as_secs_f32().min(0.1);
        last = now;

        let quit_event = window.take_events().quit;
        if should_quit(quit_event, false) {
            break;
        }

        // The handle is taken before pumping: `pump` borrows the window for as long as
        // the input state lives, and the cursor lock needs the handle straight after.
        let hwnd = window.hwnd();

        // Keys are drained before pumping. Both borrow the window mutably, and the
        // typed queue has to be emptied every frame or the same press arrives again
        // next frame and one keypress does four things.
        let typed = window.take_typed_keys();
        let input = window.pump();
        let view = input.view_angles();
        // How far the mouse moved this frame, in degrees. The window only exposes the
        // absolute angles, so the difference is taken here - before `set_view` overwrites
        // them, or it would always be zero.
        let look_delta = (view.yaw - editor.angles().yaw, view.pitch - editor.angles().pitch);

        // Right mouse looks, which leaves the left one free to place a brush.
        if input.is_down(Key::Mouse1) {
            if !looking {
                looking = true;
                lock = CursorLock::acquire(hwnd);
            }
        } else if looking {
            looking = false;
            if let Some(mut held) = lock.take() {
                held.release();
            }
        }

        // The mouse as an edge rather than a level. A click that fires once is what a
        // click is; reading the held state places a brush every frame it is down.
        let left_down = input.is_down(Key::Mouse0);
        if left_down && !was_left_down {
            let report = if input.is_down(Key::CtrlLeft) {
                editor.delete_under_crosshair()
            } else {
                editor.place()
            };
            say(&mut log, report);
        }
        was_left_down = left_down;

        for key in typed {
            match key.virtual_key {
                vk::SPACE => editor.cycle_tool(),
                vk::Z => say(&mut log, editor.resize(true)),
                vk::X => say(&mut log, editor.resize(false)),
                vk::G => {
                    editor.set_tool(if editor.tool() == Tool::Grab {
                        Tool::Place
                    } else {
                        Tool::Grab
                    });
                }
                vk::P => say(&mut log, editor.place_spawn()),
                vk::L => say(&mut log, editor.place_light()),
                // Always saved as a `.map`, whichever format was opened: the text format is
                // what an editor can round-trip, and the entities of a `.vmf` were already
                // noted as comments when it was written out.
                vk::S if key.control => say(&mut log, save(&mut editor, &directory)),
                vk::O => say(&mut log, open_another(&mut editor, &directory)),
                vk::F1 => {
                    for line in Editor::help() {
                        log.push((*line).to_string());
                    }
                }
                vk::F2 => running = false,
                // `M` steps through every material in the palette, which is how the ones
                // past the ninth are reached: there are only nine digit keys.
                vk::M => say(&mut log, editor.cycle_material()),
                // A digit picks one of the first nine materials. Matched as a range, which
                // a `match` on a list of alternatives cannot do.
                other
                    if (vk::ONE..=vk::ONE + vk::MATERIALS - 1).contains(&other) =>
                {
                    say(&mut log, editor.set_material(other - vk::ONE));
                }
                _ => {}
            }
        }

// The angles follow the mouse; the position is ours. Set before the direction is
        // read, because `forward` and `right` are derived from the angles.
        editor.set_angles(view);
        let mut direction = Vec3::ZERO;
        if input.is_down(Key::W) {
            direction += editor.forward();
        }
        if input.is_down(Key::S) {
            direction -= editor.forward();
        }
        if input.is_down(Key::D) {
            direction += editor.right();
        }
        if input.is_down(Key::A) {
            direction -= editor.right();
        }
        if input.is_down(Key::E) {
            direction += Vec3::new(0.0, 0.0, 1.0);
        }
        if input.is_down(Key::Q) {
            direction -= Vec3::new(0.0, 0.0, 1.0);
        }
        let mut speed = FLY_SPEED;
        if input.is_down(Key::ShiftLeft) {
            speed *= FAST_MULTIPLIER;
        }
        if input.is_down(Key::CtrlLeft) {
            speed /= FAST_MULTIPLIER;
        }
        editor.fly(direction, speed, dt);
        if looking {
            say(&mut log, editor.grab(look_delta));
        }

        let (mesh, lights) = draw_list(&editor);
        renderer
            .upload_mesh(&mesh)
            .map_err(|e| format!("uploading the map: {e}"))?;
        let camera = Camera {
            eye: editor.eye(),
            angles: editor.angles(),
            fov: 90.0,
            ..Camera::default()
        };
        renderer
            .render(&camera, &lights, Weather::default())
            .map_err(|e| format!("drawing: {e}"))?;

        batch.clear();
        let screen = Rect::new(0, 0, width, height);
        batch.push_text(&editor.status(), 8, 8, 1, palette::TEXT, screen);
        for (index, line) in log.iter().rev().take(8).enumerate() {
            batch.push_text(
                line,
                8,
                height as i32 - 24 - index as i32 * 16,
                1,
                palette::TEXT_DIM,
                screen,
            );
        }
        renderer
            .draw_overlay(&batch)
            .map_err(|e| format!("drawing the overlay: {e}"))?;

        let events = window.take_events();
        if events.resized {
            let (w, h) = window.client_size();
            renderer
                .resize(w, h)
                .map_err(|e| format!("resizing: {e}"))?;
            width = w;
            height = h;
        }
// A frame that was not shown is not a reason to quit. `Present` runs with
        // `DO_NOT_WAIT`, so it fails whenever the window is occluded, minimised, or
        // simply behind the console it was launched from - which is every time somebody
        // types `map_editor` in a terminal. Treating that as "close" is why the editor
        // used to appear for a moment and then vanish on its own.
        // Capped like the game is: an editor left open on a second monitor is otherwise
        // a full-load CPU and GPU for a picture that changes when you press a key.
        if !renderer.present(120.0) {
            dropped += 1;
        }
    }

    // Released on the way out: losing focus with the cursor held leaves it trapped, and
    // an editor that traps the cursor cannot be closed by clicking the X.
    if let Some(mut held) = lock {
        held.release();
    }
    eprintln!("closed");
    if dropped > 0 {
        // Said rather than swallowed: a frame that never reached the screen is the
        // difference between "the editor is slow" and "the editor is not running".
        eprintln!("{dropped} frame(s) were not shown, usually because the window was behind something else");
    }
    Ok(())
}

/// Whether the editor should stop.
fn should_quit(quit_event: bool, present_failed: bool) -> bool {
    // Only the window saying so. The second argument is here because it is the mistake
    // worth naming: a dropped frame is the display's business, not the editor's.
    let _ = present_failed;
    quit_event
}

/// Everything to draw: the map, the grid, and the brush about to be placed.
///
/// The grid is geometry rather than lines on purpose. It costs nothing extra - no
/// second draw call, no new shader - and it is drawn with the same lighting as
/// everything else, so it sits in the scene instead of floating over it.
fn draw_list(editor: &Editor) -> (engine::render::Mesh, Vec<engine::render::Light>) {
    let mut brushes = editor.brushes().to_vec();
    let long = GRID * GRID_EXTENT as f32;
    for index in -GRID_EXTENT..=GRID_EXTENT {
        let offset = index as f32 * GRID;
        for (axis, other) in [(0usize, 1usize), (1usize, 0usize)] {
            let mut mins = [0.0f32; 3];
            let mut maxs = [0.0f32; 3];
            mins[axis] = offset - 1.0;
            maxs[axis] = offset + 1.0;
            mins[other] = -long;
            maxs[other] = long;
            mins[2] = 0.0;
            maxs[2] = 2.0;
            // Material 7 is the flat dark one: a grid should not compete with the map
            // it is there to line up against.
            brushes.push(Brush::solid(
                Aabb::new(Vec3::from(mins), Vec3::from(maxs)),
                7,
            ));
        }
    }
    // The preview. Seeing where a brush will land before placing it is the whole reason
    // a preview is worth drawing.
    if editor.tool() == Tool::Place {
        let centre = editor.placement_point();
        let half = editor.half();
        brushes.push(Brush::solid(
            Aabb::new(centre - half, centre + half),
            editor.material(),
        ));
    }
    let lights = editor
        .lights()
        .iter()
        .map(|light| {
            engine::render::Light::new(light.position, light.radius)
                .with_color(light.color)
                .with_intensity(light.intensity)
        })
        .collect();
    (build_world_mesh(&brushes), lights)
}

/// Write the map out and compile it, so the game can load it straight away.
///
/// Saved beside whatever was opened rather than into `maps`: a level opened from its own
/// directory should be saved back into that directory, and `maps` is only the default when
/// the map was named without one.
fn save(editor: &mut Editor, directory: &std::path::Path) -> engine::editor::Report {
    let file = directory.join(format!("{}.map", editor.name()));
    let text = editor.save_text();
    if let Err(error) = std::fs::write(&file, &text) {
        return format!("{}: {error}", file.display()).into();
    }
    editor.mark_saved();
    // Compiled here rather than left to the game, because a player who edits a level
    // expects `map` to load it, and a stale cache is a confusing thing to debug.
    let parsed = match engine::physics::map::parse(&text) {
        Ok(parsed) => parsed,
        Err(error) => {
            return format!(
                "{}: written but does not read: {error}",
                file.display()
            )
            .into()
        }
    };
    match engine::physics::mapfile::compile_beside(&file, &parsed) {
        Ok(bsp) => format!("wrote {} and {}", file.display(), bsp.display()).into(),
        Err(error) => format!("wrote {}, compile failed: {error}", file.display()).into(),
    }
}

/// Open a different map, so the editor is not stuck on one file.
fn open_another(editor: &mut Editor, directory: &std::path::Path) -> engine::editor::Report {
    let next = if editor.name() == "untitled" {
        "test_hall"
    } else {
        "untitled"
    };
    let path = directory.join(format!("{next}.map"));
    // A map that is not there is not a failure here: an empty one is a legitimate place
    // to start building, and the spawn warning below says what that means.
    match std::fs::read_to_string(&path) {
        Ok(text) => editor.load_text(&text, next),
        Err(_) => editor.load_text("// Written by the Real Engine.\nspawn ( 0 0 1 )\n", next),
    }
}




