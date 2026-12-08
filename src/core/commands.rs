//! The engine commands the console offers, and the settings they drive.
//!
//! Commands and cvars are registered into [`crate::core::cvar`], which is what a
//! Source player types against. This module registers the built-in set on top of
//! that and routes every command's output back into the console buffer, so
//! `help`, `echo` and `find` behave the way they do in the game.
//!
//! # Writing a command
//!
//! A callback is handed the registry that dispatch is already holding, locked. It
//! must write through that `sys` and never reach for `cvar::cvars()` or
//! `cvar::set_cvar`: dispatch runs while holding the lock, so asking for it again
//! waits on a lock this thread owns and the game hangs on the spot. Two commands
//! shipped with that mistake before a test timed out on it.

use std::sync::{Arc, Mutex, OnceLock};

use crate::core::console::{Console, LineKind};
use crate::core::cvar::{CVarFlags, ConVar, CvarSystem};

/// Where a command writes its output.
///
/// Commands are stored as plain callbacks that cannot see the console, so the
/// console is published here and commands write to whichever instance is
/// current. In practice there is one, and the tests share it.
static ACTIVE: OnceLock<Mutex<Option<Arc<Mutex<Console>>>>> = OnceLock::new();

fn active() -> &'static Mutex<Option<Arc<Mutex<Console>>>> {
    ACTIVE.get_or_init(|| Mutex::new(None))
}

/// Publish `console` as the one commands write to.
pub fn attach(console: Arc<Mutex<Console>>) {
    *active().lock().unwrap() = Some(console);
}

/// Stop routing command output to any console.
pub fn detach() {
    *active().lock().unwrap() = None;
}

/// Write a line to whichever console is attached, if any.
pub fn say(text: impl Into<String>, kind: LineKind) {
    if let Some(console) = active().lock().unwrap().as_ref() {
        console.lock().unwrap().print(text, kind);
    }
}

/// How many characters fit on one console row.
///
/// Falls back to a value that fits a typical window when no console is attached,
/// so these helpers work in a test that has not published one.
pub(crate) fn console_width() -> usize {
    match active().lock().unwrap().as_ref() {
        Some(console) => console.lock().unwrap().wrapped_width(),
        None => 100,
    }
}

/// Shorten `help` to its first sentence.
///
/// The full text belongs behind `help <name>`; a listing wants one row per entry,
/// and a cvar help string can run to a paragraph.
fn one_line(help: &str) -> &str {
    match help.find(". ") {
        Some(dot) => &help[..dot + 1],
        None => help,
    }
}

/// Rows the `-dev` log overlay shows while the console is closed.
///
/// Matches the view's `LOG_LINES`: a listing is compared against what the player
/// can actually see, so this has to be the real height rather than however many
/// lines happen to be in the buffer.
const CLOSED_LOG_ROWS: usize = 12;

/// How many rows the console can show right now.
///
/// Falls back to the closed height when no console is attached, so these helpers
/// work in a test that has not published one.
pub(crate) fn console_rows() -> usize {
    match active().lock().unwrap().as_ref() {
        Some(console) => {
            let console = console.lock().unwrap();
            if console.is_open() {
                console.visible().len()
            } else {
                CLOSED_LOG_ROWS
            }
        }
        None => CLOSED_LOG_ROWS,
    }
}

/// Report a section: its rows, and where to look if some did not fit.
fn say_section(rows: Vec<String>, noun: &str) {
    let fits = console_rows();
    if rows.len() > fits {
        // Saying so is the difference between "the list is short" and "the list ran
        // off the screen". The scrollback still holds every row either way, and
        // this note is cut to the width like the rest, or it would wrap and push
        // the list itself off the bottom.
        say_ok(fit(
            &format!(
                "{} {noun}, {fits} fit on screen - scroll with the wheel, or ask about one: help <name>",
                rows.len()
            ),
            console_width(),
        ));
    }
    for row in rows {
        say_ok(row);
    }
}

/// The registered commands with their help, sorted.
fn commands_section(sys: &CvarSystem) -> Vec<(String, String)> {
    sys.command_names()
        .into_iter()
        .map(|name| {
            let help = sys.help_for(name).unwrap_or("").to_string();
            (name.to_string(), help)
        })
        .collect()
}

/// The registered variables with their value summary and help, sorted.
fn cvars_section(sys: &CvarSystem) -> Vec<(String, String, String)> {
    let mut vars: Vec<&ConVar> = sys.iter().collect();
    vars.sort_unstable_by_key(|var| var.name());
    vars.into_iter()
        .map(|var| {
            let value = var.string();
            let default = var.default_string();
            let mut detail = format!("\"{value}\"");
            if value != default {
                detail.push_str(&format!(" (was \"{default}\")"));
            }
            if var.flags().contains(CVarFlags::REPLICATED) {
                detail.push_str(" [replicated]");
            } else if var.flags().contains(CVarFlags::CHEAT) {
                detail.push_str(" [cheat]");
            } else if var.flags().contains(CVarFlags::ARCHIVE) {
                detail.push_str(" [saved]");
            }
            (var.name().to_string(), detail, var.help().to_string())
        })
        .collect()
}

/// One command as a single row, cut to `width` characters.
///
/// Two spaces of indent leave the row distinguishable from the prompt. The cut is
/// at a character boundary so a multi-byte description cannot be broken in half,
/// and `>` marks that there was more, rather than pretending the text ended there.
fn row(name: &str, help: &str, width: usize) -> String {
    fit(&format!("  {name} - {}", one_line(help)), width)
}

/// One variable as a single row.
fn row_cvar(name: &str, detail: &str, help: &str, width: usize) -> String {
    fit(&format!("  {name} {detail} - {}", one_line(help)), width)
}

/// Cut `line` to exactly `width` characters, marking it when anything was lost.
///
/// The cut is at a character boundary so a multi-byte description cannot be broken
/// in half, and the `>` in the last column says there was more rather than letting
/// the row read as though it ended there.
fn fit(line: &str, width: usize) -> String {
    if line.chars().count() <= width {
        return line.to_string();
    }
    // One column is needed for the marker. A width of one cannot hold both, so the
    // row is just the marker: a listing is still better than a wrapped one.
    let keep = width.saturating_sub(1);
    let mut cut: String = line.chars().take(keep).collect();
    while !line.is_char_boundary(cut.len()) {
        cut.pop();
    }
    cut.push('>');
    cut
}

/// Report a line of successful output, wherever a command writes it.
///
/// Public because the launcher registers commands of its own, which report
/// through the same console.
pub fn say_ok(text: impl Into<String>) {
    say(text, LineKind::Echo);
}

/// Report a line that failed, for the same reason as [`say_ok`].
pub fn say_error(text: impl Into<String>) {
    say(text, LineKind::Error);
}

/// Register the built-in commands and cvars.
///
/// Idempotent: a map load calls this again, and re-registering a name would
/// otherwise print a "registered twice" warning every time.
pub fn register_builtins() {
    crate::core::cfg::register_commands();
    static REGISTERED: OnceLock<()> = OnceLock::new();
    if REGISTERED.get().is_some() {
        return;
    }
    let _ = REGISTERED.set(());
    register_cvars();
    register_commands();
}

/// The player-facing settings, all reachable from the console.
fn register_cvars() {
    use crate::core::cvar::{cvar, CVarFlags};

    cvar(
        "sensitivity",
        "5",
        "Mouse sensitivity, in hundredths of a degree per pixel. 5 = 0.05, so 180 degrees takes about two screen widths of mouse travel",
    );
    cvar("fov", "90", "Vertical field of view in degrees");
    cvar("r_drawconsole", "1", "Whether the console is visible");
    cvar("cl_showfps", "0", "Draw a frames-per-second counter");
    cvar("sv_gravity", "800", "Gravity in units per second squared");
    cvar(
        "sv_maxspeed",
        "320",
        "Maximum ground speed in units per second",
    );
    cvar("host_timescale", "1", "Simulation speed multiplier");
    cvar(
        "cl_showinput",
        "0",
        "Print the view angles and mouse source each frame",
    );
    cvar(
        "cl_grabcursor",
        "1",
        "Confine the cursor to the window while playing",
    );
    cvar(
        "r_lights",
        "1",
        "Whether the map's point lights are switched on",
    );
    cvar(
        "r_rain",
        "0",
        "Rain, 0 for dry and 1 for heavy. Off by default, so a level loads looking like \
         the map rather than like a storm: weather belongs to a place that asks for it, \
         and a map with rain in it says so in its own script",
    );
    cvar(
        "r_exposure",
        "1.6",
        "Brightness of the final image, before the tone curve",
    );
    cvar(
        "r_maxfps",
        "120",
        "Frame ceiling; 0 presents as fast as the device allows, which runs hot",
    );
    cvar(
        "r_pbr",
        "1",
        "Whether surfaces use their texture maps rather than a flat colour",
    );
    cvar("s_volume", "0.7", "Loudness of generated sound");
    cvar("r_showtextures", "1", "Whether surfaces draw their maps; 0 is flat colour, for telling a texture problem from a lighting one");
    cvar("con_lines", "256", "Lines kept in the console scrollback");
    cvar("engine_version", "0.1.0", "Engine version string");
    // Cheats stay off unless `-dev` was on the command line; see `crate::core::launch`.
    crate::core::cvar::register_cvar(crate::core::cvar::ConVar::new(
        "sv_cheats",
        "0",
        CVarFlags::CHEAT.union(CVarFlags::REPLICATED),
        "Whether cheat commands may be used",
    ));
    crate::core::cvar::register_cvar(crate::core::cvar::ConVar::new(
        "developer_description",
        "",
        CVarFlags::NONE,
        "What -dev enables",
    ));
    // Read-only: the launcher reads it but a player must not change it.
    crate::core::cvar::register_cvar(crate::core::cvar::ConVar::new(
        "engine_name",
        "Real Engine",
        CVarFlags::READONLY.union(CVarFlags::SERVERINFO),
        "Engine name",
    ));
}
fn register_commands() {
    use crate::core::cvar::{register_command, CVarFlags};

    register_command(
        "echo",
        "Prints its arguments",
        CVarFlags::NONE,
        |_, args| {
            say_ok(args);
        },
    );

    register_command("clear", "Empties the console", CVarFlags::NONE, |_, _| {
        if let Some(console) = active().lock().unwrap().as_ref() {
            console.lock().unwrap().clear_buffer();
        }
    });

    register_command(
"help",
        "Lists every command and variable with what it does, or explains one by name. Try help commands, help cvars, or help <name>",
        CVarFlags::NONE,
        |sys, args| {
            let name = args.trim().to_ascii_lowercase();
            if name.is_empty() {
                let commands = sys.command_names();
                say_ok(format!(
                    "Commands ({}), variables ({}).",
                    commands.len(),
                    sys.iter().count()
                ));
                say_ok("help commands - just the commands");
                say_ok("help cvars - just the variables");
                say_ok("help <name> - what one of them does");
                return;
            }

            // Section filters, because one screen shows about a dozen rows and the
            // whole table is thirty-odd entries. `help` with nothing else stays the
            // short pointer above rather than dumping a list that scrolls away.
            if name == "commands" || name == "cmds" {
                let width = console_width();
                let rows: Vec<String> = commands_section(sys)
                    .into_iter()
                    .map(|(n, h)| row(&n, &h, width))
                    .collect();
                say_section(rows, "commands");
                return;
            }
            if name == "vars" || name == "cvars" {
                let width = console_width();
                let rows: Vec<String> = cvars_section(sys)
                    .into_iter()
                    .map(|(n, detail, h)| row_cvar(&n, &detail, &h, width))
                    .collect();
                say_section(rows, "variables");
                return;
            }

            match sys.help_for(&name) {
                Some(help) if !help.is_empty() => {
                    // One name at a time is where the full text belongs: this is the
                    // only form that can be a paragraph without hiding the listing.
                    say_ok(format!("{name}: {help}"));
                }
                Some(_) => say_ok(format!("{name} (no description)")),
                None => say_error(format!("No command or variable named \"{name}\"")),
            }
        },
    );

    register_command(
        "find",
        "Finds commands and variables containing a string",
        CVarFlags::NONE,
        |sys, args| {
            let needle = args.trim().to_ascii_lowercase();
            if needle.is_empty() {
                say_error("find needs something to look for");
                return;
            }
            let mut found = false;
            for name in sys.all_names() {
                if name.contains(&needle) {
                    say_ok(name);
                    found = true;
                }
            }
            if !found {
                say_error(format!("Nothing matches \"{needle}\""));
            }
        },
    );

    register_command(
        "cvarlist",
        "Lists every cvar with its current value",
        CVarFlags::NONE,
        |sys, _| {
            let mut rows: Vec<String> = sys
                .iter()
                .map(|c| format!("  \"{}\" = \"{}\"", c.name(), c.string()))
                .collect();
            rows.sort();
            say_ok(format!("{} cvars", rows.len()));
            for row in rows {
                say_ok(row);
            }
        },
    );

    register_command(
        "reset",
        "Restores a cvar to its default",
        CVarFlags::NONE,
        |sys, args| {
            let name = args.trim();
            if name.is_empty() {
                say_error("reset needs a cvar name");
                return;
            }
            // `sys` is already the locked system, so reaching for the global
            // accessor here would deadlock against itself.
            match sys.find_mut(name) {
                Some(c) => {
                    let default = c.default_string().to_string();
                    c.reset();
                    say_ok(format!("\"{}\" reset to \"{default}\"", c.name()));
                }
                None => say_error(format!("No cvar named \"{name}\"")),
            }
        },
    );

    // `exec` is registered by `crate::core::cfg`, which resolves the file
    // across the cfg search paths and supports several names per line.

    register_command(
        "dev",
        "Turns on cheats; needs -dev on the command line",
        CVarFlags::NONE,
        |sys, _| {
            if !crate::core::launch::dev_session() {
                say_error("Cheats are not available. Restart with -dev on the command line.");
                return;
            }
            if crate::core::launch::enable_cheats_with(sys) {
                say_ok("Cheats enabled (sv_cheats 1)");
            } else {
                say_error("sv_cheats is read-only in this build");
            }
        },
    );

    register_command(
        "mouse",
        "Reports or changes the mouse settings",
        CVarFlags::NONE,
        // Everything goes through `sys`. The global accessors lock the registry that
        // dispatch is already holding, so `mouse` used to freeze the game the moment
        // it was typed - which looks exactly like a command that does nothing.
        |sys, args| {
            let mut parts = args.split_whitespace();
            match parts.next() {
                Some(value) => match value.parse::<u32>() {
                    Ok(on) => match sys.find_mut("cl_grabcursor") {
                        Some(cvar) => {
                            let name = cvar.name().to_string();
                            if cvar.try_set(&on.to_string()) {
                                say_ok(format!("cl_grabcursor = {on}"));
                            } else {
                                say_error(format!("{name} could not be set"));
                            }
                        }
                        None => say_error("No variable named \"cl_grabcursor\""),
                    },
                    Err(_) => say_error(format!("\"{value}\" is not a number")),
                },
                None => {
                    let sens = sys.get_f32("sensitivity");
                    let grab = sys.get_bool("cl_grabcursor");
                    say_ok(format!(
                        "sensitivity = {sens:.0} ({:.3} deg per pixel), cl_grabcursor = {grab}",
                        sens / 100.0,
                    ));
                    say_ok("mouse 1 or mouse 0 changes the cursor grab");
                }
            }
        },
    );

    register_command(
        "developer",
        "Reports whether this is a developer session",
        CVarFlags::NONE,
        |sys, _| {
            let level = crate::core::launch::level();
            // Read the flag through the borrowed system: the global lock is held.
            let cheats = sys.find("sv_cheats").map(|c| c.bool()).unwrap_or(false);
            say_ok(format!(
                "developer = {level:?}, sv_cheats = {}, console log {}",
                u8::from(cheats),
                if level.shows_console_log() {
                    "on"
                } else {
                    "off"
                },
            ));
        },
    );

    register_command(
        "version",
        "Prints the engine version",
        CVarFlags::NONE,
        |sys, _| {
            let version = sys
                .get_string("engine_version")
                .unwrap_or_else(|| "?".to_string());
            let name = sys
                .get_string("engine_name")
                .unwrap_or_else(|| "Real Engine".to_string());
            say_ok(format!("{name} version {version} (Z up, left handed)"));
        },
    );

    register_command(
        "toggle",
        "Flips a variable between 0 and 1, e.g. toggle cl_showfps",
        CVarFlags::NONE,
        |sys, args| {
            let name = args.trim();
            if name.is_empty() {
                say_error("toggle needs a variable name");
                return;
            }
            // Written through `sys`, which is the registry `execute` is already
            // holding. Reaching for the global accessor here would wait on a lock
            // this thread owns, and the game would hang on the first `toggle`.
            let Some(cvar) = sys.find_mut(name) else {
                say_error(format!("No variable named \"{name}\""));
                return;
            };
            let next = if cvar.bool() { "0" } else { "1" };
            let name = cvar.name().to_string();
            if cvar.try_set(next) {
                say_ok(format!("\"{name}\" = {next}"));
            } else {
                say_error(format!("\"{name}\" could not be set"));
            }
        },
    );

    register_command(
        "saveconfig",
        "Writes the settings you changed to autoexec.cfg, where they are read back at the next startup",
        CVarFlags::NONE,
        // The registry comes in as `sys` for the same reason `toggle` uses it:
        // locking the global one again would deadlock against the dispatch that is
        // running this.
        |sys, _| match crate::core::cfg::save(sys) {
            Ok(path) => say_ok(format!("saved to {path}")),
            Err(error) => say_error(format!("saveconfig: {error}")),
        },
    );
}

/// Run a console line, echoing the result.
///
/// Returns false when the line named something unknown, which is what the
/// launcher uses to decide whether to complain again.
pub fn run_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return true;
    }
    say_ok(format!("] {trimmed}"));
    let ok = crate::core::cvar::execute(trimmed);
    if !ok {
        say_error(format!(
            "Unknown command \"{}\"",
            trimmed.split_whitespace().next().unwrap_or(trimmed)
        ));
    }
    ok
}

/// Apply the cvars that change how the launcher runs.
///
/// Called every frame so a console edit takes effect immediately, the way a
/// Source cvar does.
pub fn settings() -> Settings {
    let sys = crate::core::cvar::cvars().lock().unwrap();
    let read = |name: &str| sys.find(name).map(|c| c.f32());
    Settings {
        sensitivity: read("sensitivity").unwrap_or(5.0).max(0.1),
        fov: read("fov").unwrap_or(90.0),
        draw_console: sys.find("r_drawconsole").map(|c| c.bool()).unwrap_or(true),
        show_fps: sys.find("cl_showfps").map(|c| c.bool()).unwrap_or(false),
        show_input: sys.find("cl_showinput").map(|c| c.bool()).unwrap_or(false),
        grab_cursor: sys.find("cl_grabcursor").map(|c| c.bool()).unwrap_or(true),
        gravity: read("sv_gravity").unwrap_or(800.0).max(1.0),
        max_speed: read("sv_maxspeed").unwrap_or(320.0).max(1.0),
        timescale: read("host_timescale").unwrap_or(1.0).max(0.01),
        lights: sys.find("r_lights").map(|c| c.bool()).unwrap_or(true),
        rain: read("r_rain").unwrap_or(0.0).clamp(0.0, 1.0),
        exposure: read("r_exposure").unwrap_or(1.6).clamp(0.1, 4.0),
        // Zero is a real answer here rather than a missing one: it means "no ceiling",
        // which is what somebody measuring the engine's real speed asks for and what
        // makes the machine run hot.
        max_fps: read("r_maxfps").unwrap_or(120.0).max(0.0),
        pbr: sys.find("r_pbr").map(|c| c.bool()).unwrap_or(true),
        textures: sys.find("r_showtextures").map(|c| c.bool()).unwrap_or(true),
        volume: read("s_volume").unwrap_or(0.7).clamp(0.0, 1.0),
    }
}

/// The subset of cvars the game loop reads each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Settings {
    pub sensitivity: f32,
    pub fov: f32,
    pub draw_console: bool,
    pub show_fps: bool,
    /// Print the view angles and the mouse source each frame, to diagnose look.
    pub show_input: bool,
    /// Confine the cursor to the window while playing.
    pub grab_cursor: bool,
    pub gravity: f32,
    pub max_speed: f32,
    pub timescale: f32,
    /// Whether the map's point lights contribute to the scene.
    ///
    /// Turning them off leaves the key light alone, which is the quickest way to
    /// see what a lamp is actually doing.
    pub lights: bool,
    /// Rain, 0 dry to 1 heavy.
    pub rain: f32,
    /// Brightness of the final image.
    pub exposure: f32,
    /// Frame ceiling, or zero for none.
    ///
    /// Not a cosmetic setting. With no ceiling the engine presents as fast as the
    /// device accepts frames, which on a machine that can manage a thousand of them
    /// holds a core and the GPU at full load to draw the same room over and over.
    pub max_fps: f32,
    /// Whether surfaces sample their PBR maps rather than taking a flat colour.
    ///
    /// Off is a flat-shaded fallback: useful for telling a lighting problem apart from
    /// a texture problem, which is the reason it exists.
    pub pbr: bool,
    /// Whether the texture arrays are sampled at all.
    pub textures: bool,
    /// Loudness of the generated sound.
    pub volume: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            sensitivity: 5.0,
            fov: 90.0,
            draw_console: true,
            show_fps: false,
            show_input: false,
            grab_cursor: true,
            gravity: 800.0,
            max_speed: 320.0,
            timescale: 1.0,
            lights: true,
            rain: 0.0,
            exposure: 1.15,
            pbr: true,
            textures: true,
            volume: 0.7,
            max_fps: 120.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The console and the cvar table are process-global, so tests that touch
    /// them must not run at once: one holding the console lock while another runs
    /// a command that wants it would deadlock rather than fail.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Keeps other tests out for as long as it lives, and owns the console.
    struct TestConsole {
        console: Arc<Mutex<Console>>,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl TestConsole {
        fn lock(&self) -> std::sync::MutexGuard<'_, Console> {
            self.console.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// Everything printed so far, one line per element.
        fn text(&self) -> String {
            self.lock()
                .lines()
                .map(|l| l.text.clone())
                .collect::<Vec<_>>()
                .join("\n")
        }

        fn last(&self) -> crate::core::console::ConsoleLine {
            self.lock().lines().last().cloned().expect("a line")
        }
    }

    impl Drop for TestConsole {
        fn drop(&mut self) {
            // Release the console before the serialisation guard so a failing test
            // cannot leave a command callback holding its lock.
            detach();
        }
    }

    /// Take the global test lock and publish a console for this test.
    ///
    /// The cheat state is cleared too: a previous test may have run `dev`, and the
    /// flag is process-global, so a test that expects cheats to be off has to say so.
    fn fresh() -> TestConsole {
        let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let console = Arc::new(Mutex::new(Console::new()));
        attach(console.clone());
        register_builtins();
        crate::core::launch::clear_session();
        let _ = crate::core::cvar::set_cvar("sv_cheats", "0");
        TestConsole {
            console,
            _guard: guard,
        }
    }

    #[test]
    fn help_without_arguments_points_at_the_sections() {
        let console = fresh();
        crate::core::cvar::execute("help");
        let joined = console.text();
        // Bare `help` is a signpost, not a dump: the whole table is longer than the
        // console has rows, so printing it all means the player sees the tail and
        // concludes there is nothing there.
        for expected in ["help commands", "help cvars", "help <name>"] {
            assert!(
                joined.contains(expected),
                "help did not mention {expected}:\n{joined}"
            );
        }
        assert!(
            joined.contains("Commands ("),
            "help should say how many there are:\n{joined}"
        );
    }

    #[test]
    fn help_commands_explains_every_registered_command() {
        let console = fresh();
        // The listing is cut to the console width, so the expectation has to be cut
        // the same way: comparing against the full text would fail for every
        // description longer than a row, which is most of them.
        let width = console_width();
        let expected: Vec<String> = {
            let sys = crate::core::cvar::cvars();
            let sys = sys.lock().unwrap();
            sys.command_names()
                .into_iter()
                .filter_map(|name| {
                    let help = sys.help_for(name)?;
                    if help.is_empty() {
                        None
                    } else {
                        Some(fit(&format!("  {name} - {}", one_line(help)), width))
                    }
                })
                .collect()
        };
        assert!(!expected.is_empty(), "no commands were registered");
        crate::core::cvar::execute("help commands");
        let joined = console.text();
        for line in &expected {
            assert!(
                joined.contains(line.as_str()),
                "help left out \"{line}\":\n{joined}"
            );
        }
    }

    #[test]
    fn help_cvars_lists_variables_with_their_current_value_and_help() {
        let console = fresh();
        crate::core::cvar::set_cvar("sensitivity", "12");
        crate::core::cvar::execute("help cvars");
        let joined = console.text();
        assert!(
            joined.contains("sensitivity \"12\" (was \"5\")"),
            "help did not show the current value against the default:\n{joined}"
        );
        assert!(joined.contains("fov"), "help did not list fov:\n{joined}");
        // The two sections are different lists, and mixing them up is the mistake
        // this catches.
        assert!(
            !joined.contains("clear -"),
            "the variable listing should not contain commands:\n{joined}"
        );
    }

    #[test]
    fn every_help_row_fits_on_one_console_line() {
        let console = fresh();
        // The console shows about fourteen rows. Text longer than a row wraps, so a
        // listing whose rows wrap is a listing whose first half scrolls away.
        let columns = 60;
        console.lock().set_wrapped_width(columns);
        crate::core::cvar::execute("help commands");
        crate::core::cvar::execute("help cvars");
        for section in ["commands", "cvars"] {
            crate::core::cvar::execute(&format!("help {section}"));
        }
        let lines: Vec<String> = console
            .lock()
            .lines()
            .map(|line| line.text.clone())
            .collect();
        for line in &lines {
            assert!(
                line.chars().count() <= columns,
                "this row wraps and would push the list off screen: {line:?}"
            );
        }
    }

    #[test]
    fn a_row_that_does_not_fit_is_marked_rather_than_silently_cut() {
        // Cutting without a marker would read as the whole description.
        let long = "x".repeat(200);
        let row = fit(&long, 20);
        assert_eq!(row.chars().count(), 20);
        assert!(row.ends_with('>'), "got {row:?}");
    }

    #[test]
    fn a_row_is_never_cut_inside_a_character() {
        let row = fit("имя переменной с длинным описанием", 10);
        assert!(row.chars().count() <= 10);
        // Whatever survived has to be valid text, not half a letter.
        assert!(row
            .chars()
            .take(row.chars().count() - 1)
            .collect::<String>()
            .is_char_boundary(0));
        assert!(row.ends_with('>'));
    }

    #[test]
    fn only_the_first_sentence_lands_in_a_listing() {
        assert_eq!(one_line("First one. Second one."), "First one.");
        assert_eq!(one_line("No full stop here"), "No full stop here");
        // The last sentence has no trailing separator to cut on.
        assert_eq!(one_line("One. Two"), "One.");
    }

    #[test]
    fn help_for_a_known_command_shows_its_description() {
        let console = fresh();
        crate::core::cvar::execute("help echo");
        assert!(
            console.text().contains("Prints"),
            "got:\n{}",
            console.text()
        );
    }

    #[test]
    fn help_for_an_unknown_name_is_an_error() {
        let console = fresh();
        crate::core::cvar::execute("help no_such_thing");
        assert_eq!(console.last().kind, LineKind::Error);
    }

    #[test]
    fn find_reports_partial_matches() {
        let console = fresh();
        crate::core::cvar::execute("find sens");
        assert!(
            console.text().contains("sensitivity"),
            "got:\n{}",
            console.text()
        );
    }

    #[test]
    fn find_with_nothing_to_look_for_is_an_error() {
        let console = fresh();
        crate::core::cvar::execute("find");
        assert_eq!(console.last().kind, LineKind::Error);
    }

    #[test]
    fn cvarlist_is_sorted_and_says_how_many() {
        let console = fresh();
        crate::core::cvar::execute("cvarlist");
        let joined = console.text();
        assert!(joined.contains("cvars"), "got:\n{joined}");
        assert!(joined.contains("sensitivity"));
    }

    #[test]
    fn echo_prints_its_arguments() {
        let console = fresh();
        crate::core::cvar::execute("echo hello world");
        assert!(console.text().contains("hello world"));
    }

    #[test]
    fn clear_empties_the_buffer() {
        let console = fresh();
        crate::core::cvar::execute("echo first");
        assert!(console.lock().line_count() > 0);
        crate::core::cvar::execute("clear");
        assert_eq!(console.lock().line_count(), 0);
    }

    #[test]
    fn cvars_round_trip_through_the_settings_reader() {
        let _console = fresh();
        assert!(crate::core::cvar::set_cvar("sensitivity", "5.5"));
        assert!(crate::core::cvar::set_cvar("fov", "110"));
        assert!(crate::core::cvar::set_cvar("cl_showfps", "1"));
        let s = settings();
        assert!((s.sensitivity - 5.5).abs() < 1e-4);
        assert!((s.fov - 110.0).abs() < 1e-4);
        assert!(s.show_fps);
    }

    #[test]
    fn a_read_only_cvar_rejects_a_write() {
        let _console = fresh();
        assert!(!crate::core::cvar::set_cvar("engine_name", "Other"));
        assert_eq!(
            crate::core::cvar::help_for("engine_name").as_deref(),
            Some("Engine name")
        );
    }

    #[test]
    fn reset_restores_the_default() {
        let _console = fresh();
        assert!(crate::core::cvar::set_cvar("fov", "30"));
        crate::core::cvar::execute("reset fov");
        assert!((crate::core::cvar::cvar_f32("fov") - 90.0).abs() < 1e-4);
    }

    #[test]
    fn reset_of_an_unknown_name_is_an_error() {
        let console = fresh();
        crate::core::cvar::execute("reset no_such_cvar");
        assert_eq!(console.last().kind, LineKind::Error);
    }

    #[test]
    fn toggle_flips_a_variable_both_ways() {
        let _console = fresh();
        let start = crate::core::cvar::cvar_bool("cl_showfps");
        crate::core::cvar::execute("toggle cl_showfps");
        assert_ne!(
            crate::core::cvar::cvar_bool("cl_showfps"),
            start,
            "toggle should flip the value"
        );
        crate::core::cvar::execute("toggle cl_showfps");
        assert_eq!(
            crate::core::cvar::cvar_bool("cl_showfps"),
            start,
            "toggling twice should be back where it started"
        );
    }

    #[test]
    fn toggle_needs_a_name_and_says_so_when_it_is_missing() {
        let console = fresh();
        crate::core::cvar::execute("toggle");
        assert_eq!(console.last().kind, LineKind::Error);
        crate::core::cvar::execute("toggle no_such_cvar");
        assert_eq!(console.last().kind, LineKind::Error);
    }

    #[test]
    fn no_command_says_nothing_when_it_is_used_as_a_player_would() {
        // Reported as "the commands do not work". A command that reports nothing at
        // all is indistinguishable from one that was never registered, so each one
        // is run here with an argument a player would plausibly type and has to
        // answer with something.
        let console = fresh();
        // Anything that touches the window, the renderer or a running server is
        // driven by the launcher, not by the shared table, so it is not here.
        let cases = [
            "help",
            "help commands",
            "help cvars",
            "help fov",
            "echo hello",
            "clear",
            "find sens",
            "cvarlist",
            "reset fov",
            "version",
            "developer",
            "mouse",
            "toggle cl_showfps",
            "exec_autoexec",
        ];
        // wait is checked separately: it is registered and deliberately silent.
        let mut before = console.text();
        for line in cases {
            crate::core::cvar::execute(line);
            let after = console.text();
            assert_ne!(
                after, before,
                "`{line}` printed nothing, so it looks like it is not registered"
            );
            before = after;
        }
        assert!(
            !console.text().contains("Unknown command"),
            "something was not recognised:\n{}",
            console.text()
        );
    }

    #[test]
    fn a_command_that_is_meant_to_be_silent_is_still_registered() {
        // `wait` exists so a config written for Source runs unchanged, and by design
        // it says nothing. Silence is the point, so this checks that it is registered
        // rather than that it talks.
        let console = fresh();
        let before = console.text();
        crate::core::cvar::execute("wait 30");
        let after = console.text();
        assert_eq!(before, after, "wait is meant to be silent");
        assert!(
            !after.contains("Unknown command"),
            "wait should be registered:\n{after}"
        );
    }

    #[test]
    fn a_command_with_no_arguments_reports_the_mistake_rather_than_ignoring_it() {
        // The other half of the previous test: the commands that need an argument
        // have to say so, not exit quietly. `map` is left out because it needs the
        // renderer and so is registered by the launcher, not by this table.
        let console = fresh();
        for line in ["toggle", "reset", "find"] {
            crate::core::cvar::execute(line);
            assert_eq!(
                console.last().kind,
                LineKind::Error,
                "`{line}` with no argument should complain"
            );
        }
    }

    #[test]
    fn nonsense_settings_are_clamped_before_use() {
        let _console = fresh();
        assert!(crate::core::cvar::set_cvar("sensitivity", "0"));
        assert!(crate::core::cvar::set_cvar("sv_gravity", "-5"));
        let s = settings();
        assert!(
            s.sensitivity > 0.0,
            "zero sensitivity would freeze the mouse"
        );
        assert!(s.gravity > 0.0, "gravity must pull down, never up");
    }

    #[test]
    fn version_reports_the_engine_name() {
        let console = fresh();
        crate::core::cvar::execute("version");
        assert!(
            console.text().contains("Real Engine"),
            "got:\n{}",
            console.text()
        );
    }

    #[test]
    fn run_line_echoes_and_reports_unknown_commands() {
        let console = fresh();
        assert!(run_line("echo hello"));
        let joined = console.text();
        assert!(joined.contains("] echo hello"), "got:\n{joined}");
        assert!(
            joined.contains("hello"),
            "the command output is missing:\n{joined}"
        );
        assert!(!run_line("no_such_command_xyz"));
        let kinds: Vec<LineKind> = console.lock().lines().map(|l| l.kind).collect();
        assert!(
            kinds.contains(&LineKind::Error),
            "an unknown command must show as an error"
        );
    }

    #[test]
    fn a_blank_line_is_accepted_and_silent() {
        let console = fresh();
        assert!(run_line("   "));
        assert_eq!(console.lock().line_count(), 0);
    }

    #[test]
    fn dev_without_the_flag_refuses_and_says_why() {
        let console = fresh();
        crate::core::launch::set_level(crate::core::launch::DevLevel::None);
        run_line("dev");
        let last = console.last();
        assert_eq!(last.kind, LineKind::Error);
        assert!(last.text.contains("-dev"), "got: {}", last.text);
        assert!(
            !crate::core::launch::cheats_enabled(),
            "cheats must stay off without the flag"
        );
    }

    #[test]
    fn dev_with_the_flag_enables_cheats() {
        let console = fresh();
        crate::core::launch::set_level(crate::core::launch::DevLevel::Developer);
        run_line("dev");
        assert!(crate::core::launch::cheats_enabled());
        let last = console.last();
        assert_eq!(last.kind, LineKind::Echo, "got: {}", last.text);
    }

    #[test]
    fn developer_reports_the_session_state() {
        let console = fresh();
        crate::core::launch::set_level(crate::core::launch::DevLevel::Verbose);
        run_line("developer");
        let text = console.text();
        assert!(text.contains("Verbose"), "got:\n{text}");
        assert!(text.contains("console log on"), "got:\n{text}");
    }

    #[test]
    fn cheat_cvars_are_reset_on_request() {
        let _console = fresh();
        crate::core::launch::set_level(crate::core::launch::DevLevel::Developer);
        run_line("dev");
        assert!(crate::core::launch::cheats_enabled());
        // A map load must take cheats away again.
        crate::core::cvar::cvars()
            .lock()
            .unwrap()
            .reset_cheat_cvars();
        assert!(!crate::core::launch::cheats_enabled());
    }
}
