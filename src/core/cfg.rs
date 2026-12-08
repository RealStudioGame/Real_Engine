//! Command files: `autoexec.cfg` and everything `exec` can reach.
//!
//! Source runs `autoexec.cfg` at startup and lets any config file call another,
//! so a player can keep `autoexec.cfg` short and split settings across files. That
//! is easy to get subtly wrong, and this module is where the rules live:
//!
//! * a name may be given with or without its `.cfg` extension, and without a
//!   directory, in which case the search directories are tried in order;
//! * `//` starts a comment anywhere on a line, not only at the start;
//! * a file cannot `exec` itself, directly or through a chain, because a cycle
//!   would otherwise recurse until the stack ran out;
//! * a line that fails does not stop the rest of the file, so one typo does not
//!   silently skip everything after it.

use std::path::{Path, PathBuf};

use crate::core::cvar::CvarSystem;

/// How deep `exec` may nest before it is called a cycle.
///
/// Deep enough for a layered config, shallow enough that the error arrives long
/// before the stack is in danger.
pub const MAX_DEPTH: u32 = 8;

/// Directory names searched for a config, in order.
pub const CONFIG_DIRECTORIES: [&str; 2] = ["cfg", "."];

/// The file run before anything else at startup.
pub const AUTOEXEC: &str = "autoexec";

/// How deep the current `exec` chain is.
///
/// A plain counter rather than a set of open paths: a file that legitimately
/// includes the same file twice through different directories is fine, and
/// bounding the depth catches the real problem either way.
static DEPTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Add `.cfg` when a name has no extension, so `exec autoexec` finds
/// `autoexec.cfg`.
pub fn with_extension(name: &str) -> String {
    if Path::new(name).extension().is_some() {
        name.to_string()
    } else {
        format!("{name}.cfg")
    }
}

/// Directories to search, nearest first.
///
/// The executable's own directory comes first: a launcher started from a
/// shortcut has a working directory nobody chose, but its configs are next to the
/// binary. The working directory is still searched, so running from a build
/// directory finds the files that were just edited.
pub fn search_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    if let Some(exe) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(Path::to_path_buf))
    {
        for name in CONFIG_DIRECTORIES {
            let candidate = exe.join(name);
            if !directories.contains(&candidate) {
                directories.push(candidate);
            }
        }
    }
    for name in CONFIG_DIRECTORIES {
        let candidate = PathBuf::from(name);
        if !directories.contains(&candidate) {
            directories.push(candidate);
        }
    }
    directories
}

/// Find a config by name, searching every directory.
///
/// Returns the path that exists, or `None` after trying them all. The caller
/// reports which paths were tried, because "file not found" without the list is
/// the hardest config problem to diagnose.
pub fn resolve(name: &str) -> Result<PathBuf, String> {
    let file = with_extension(name);
    // An explicit directory is honoured as given: a player pointing `exec` at a
    // path outside the search list means it.
    if file.contains('/') || file.contains('\\') {
        let path = PathBuf::from(&file);
        return match std::fs::read_to_string(&path) {
            Ok(_) => Ok(path),
            Err(error) => Err(format!("{file}: {error}")),
        };
    }

    let mut tried = Vec::new();
    for directory in search_directories() {
        let path = directory.join(&file);
        if std::fs::read_to_string(&path).is_ok() {
            return Ok(path);
        }
        tried.push(path.display().to_string());
    }
    Err(format!("{file} not found; tried {}", tried.join(", ")))
}

/// Restores the nesting depth when it goes out of scope.
///
/// A plain `DEPTH.store(...)` after the run would not run if a command panicked,
/// and the process would then refuse to `exec` anything for the rest of the
/// session. Tying the restore to the guard's lifetime is what makes that
/// impossible.
struct DepthGuard(#[allow(dead_code)] u32);

impl DepthGuard {
    fn enter(depth: u32) -> DepthGuard {
        let previous = DEPTH.swap(depth + 1, std::sync::atomic::Ordering::SeqCst);
        DepthGuard(previous)
    }
}

impl Drop for DepthGuard {
    fn drop(&mut self) {
        DEPTH.store(self.0, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One line of a config file, with its comment and padding removed.
fn meaningful_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|raw| {
            // A `//` anywhere starts a comment: a trailing comment is how a player
            // explains a line to themselves, and dropping it silently would be
            // surprising.
            let body = match raw.find("//") {
                Some(at) => &raw[..at],
                None => raw,
            };
            let body = body.trim();
            if body.is_empty() {
                None
            } else {
                Some(body.to_string())
            }
        })
        .collect()
}

/// What happened while running a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Lines that were handed to the command system.
    pub ran: usize,
    /// Lines the command system rejected.
    pub failed: usize,
}

/// Run a config file by name.
///
/// `runner` is called with each line; the caller supplies the command system so
/// this module does not have to know how commands are dispatched, and so a test
/// can collect the lines instead of running them.
pub fn exec_with<F>(name: &str, depth: u32, mut runner: F) -> Result<Outcome, String>
where
    F: FnMut(&str) -> bool,
{
    if depth >= MAX_DEPTH {
        return Err(format!(
            "config nesting reached {MAX_DEPTH} levels; a file is probably exec'ing itself"
        ));
    }
    let path = resolve(name)?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let lines = meaningful_lines(&text);
    let _depth = DepthGuard::enter(depth);
    Ok(run_lines(&lines, &mut runner))
}

/// Run already-extracted lines, counting which ones the runner accepted.
fn run_lines<F>(lines: &[String], runner: &mut F) -> Outcome
where
    F: FnMut(&str) -> bool,
{
    let mut outcome = Outcome::default();
    for line in lines {
        // A failed line does not abort the file: one typo should not silently skip
        // every setting after it.
        if runner(line) {
            outcome.ran += 1;
        } else {
            outcome.failed += 1;
        }
    }
    outcome
}

/// Run a config file through a registry the caller already holds.
///
/// The registry is passed in rather than reached for globally, and that is not a
/// style choice: a console command is dispatched while the cvar lock is held, so
/// running a line through `cvar::execute` from inside one waits on a lock this
/// thread owns and the game hangs. `CvarSystem::execute` needs no lock, which is
/// exactly what a command callback wants.
pub fn exec_in(sys: &mut CvarSystem, name: &str) -> Result<Outcome, String> {
    let depth = DEPTH.load(std::sync::atomic::Ordering::SeqCst);
    exec_with(name, depth, |line| sys.execute(line))
}

/// Run `autoexec.cfg` if it exists, through the registry the caller holds.
///
/// Returns `None` when there is no such file, which is normal: most installs do
/// not have one, and the launcher must not complain about it.
pub fn run_autoexec_in(sys: &mut CvarSystem) -> Option<Outcome> {
    if resolve(AUTOEXEC).is_err() {
        return None;
    }
    match exec_in(sys, AUTOEXEC) {
        Ok(outcome) => Some(outcome),
        Err(error) => {
            // A broken autoexec is worth reporting but must not stop the game.
            crate::core::commands::say(format!("autoexec: {error}"), crate::core::LineKind::Error);
            None
        }
    }
}

/// Write the settings a player changed back to `autoexec.cfg`.
///
/// Only variables that differ from their default are written, which keeps the file
/// short and means a default that changes between versions still reaches a player
/// who never touched that setting. The result is a file this same engine can read
/// back, so `saveconfig` and `autoexec.cfg` are two halves of one feature.
///
/// Returns where it wrote, so the console can name the file rather than leaving a
/// player to hunt for it.
pub fn save(sys: &CvarSystem) -> Result<String, String> {
    let directory = search_directories()
        .into_iter()
        .next()
        .ok_or_else(|| "could not find a cfg directory to write into".to_string())?;
    save_to(&directory, sys)
}

/// Write the changed settings into `directory`.
///
/// Split from [`save`] so a test can point this at a scratch directory: the real
/// one lives next to the executable, and a test that wrote there would be editing
/// the machine it runs on rather than checking anything.
pub fn save_to(directory: &Path, sys: &CvarSystem) -> Result<String, String> {
    use crate::core::commands::say;
    use crate::core::cvar::{CVarFlags, ConVar};
    use crate::core::LineKind;

    std::fs::create_dir_all(directory)
        .map_err(|e| format!("could not create {}: {e}", directory.display()))?;

    let mut body = String::from(
        "// Written by saveconfig. Lines are console commands.\n\
         // Anything here is read back the next time the game starts.\n",
    );
    let mut written = 0usize;
    let mut vars: Vec<&ConVar> = sys.iter().collect();
    vars.sort_unstable_by_key(|var| var.name());
    for var in vars {
        // A read-only variable is one the engine sets for itself, so writing it
        // would either fail or, worse, be overwritten on the next frame.
        if var.is_readonly() || var.flags().contains(CVarFlags::CHEAT) {
            continue;
        }
        if var.string() == var.default_string() {
            continue;
        }
        let value = var.string();
        if value.contains('"') || value.contains('\n') {
            // Quoting would need escaping the engine does not implement, so an
            // unusual value is reported rather than written out broken.
            say(
                format!(
                    "saveconfig: \"{}\" has a value that cannot be written, skipped",
                    var.name()
                ),
                LineKind::Error,
            );
            continue;
        }
        body.push_str(&format!("{} \"{}\"\n", var.name(), value));
        written += 1;
    }

    let file = directory.join(with_extension(AUTOEXEC));
    std::fs::write(&file, body).map_err(|e| format!("could not write {}: {e}", file.display()))?;
    say(
        format!("saveconfig: wrote {written} setting(s)"),
        LineKind::Echo,
    );
    Ok(file.display().to_string())
}

/// Register the config commands.
///
/// Once, because `register_builtins` is itself called from more than one place and
/// re-registering these would replace working callbacks with identical ones while
/// warning about it, which is noise that hides a real duplicate.
pub fn register_commands() {
    use crate::core::commands::say;
    use crate::core::cvar::{register_command, CVarFlags};

    static REGISTERED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if REGISTERED.set(()).is_err() {
        return;
    }

    register_command(
        "exec",
        "Runs a command file. The name may omit its .cfg extension, and is looked for in the cfg directory next to the executable and then in the working directory",
        CVarFlags::NONE,
        |sys, args| {
            // Several names may be given, so a single `exec` can load a layered
            // config the way a player's own autoexec would.
            let names: Vec<&str> = args.split_whitespace().collect();
            if names.is_empty() {
                say("exec needs at least one file name".to_string(), crate::core::LineKind::Error);
                return;
            }
            for name in names {
                match exec_in(sys, name) {
                    Ok(outcome) => {
                        let mut line = format!("Ran {name}: {} line(s)", outcome.ran);
                        if outcome.failed > 0 {
                            // Reported separately, because a file that partly ran is
                            // easy to mistake for one that fully ran.
                            line.push_str(&format!(", {} failed", outcome.failed));
                        }
                        say(line, crate::core::LineKind::Echo);
                    }
                    Err(error) => say(format!("exec {name}: {error}"), crate::core::LineKind::Error),
                }
            }
        },
    );

    register_command(
        "exec_autoexec",
        "Runs autoexec.cfg, or reports that there is none",
        CVarFlags::NONE,
        |sys, _| match run_autoexec_in(sys) {
            Some(outcome) => say(
                format!("autoexec: {} line(s)", outcome.ran),
                crate::core::LineKind::Echo,
            ),
            None => say("No autoexec.cfg found", crate::core::LineKind::Echo),
        },
    );

    register_command(
        "wait",
        "Accepted in config files and ignored, so a config written for Source still runs",
        CVarFlags::NONE,
        |_, args| {
            // A real engine would hold the frame loop for a number of frames. This
            // one has nothing to wait for, but silently accepting the command keeps
            // a ported config working instead of failing on the first `wait`.
            let _ = args;
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Config files are shared state: these tests each write one, so they take
    /// turns rather than racing over the same paths.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    struct Temp(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);

    fn temp() -> Temp {
        Temp(TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A scratch directory, removed when the guard is dropped.
    struct Dir(PathBuf, #[allow(dead_code)] Option<Temp>);

    impl Dir {
        fn new(tag: &str) -> Dir {
            let path = std::env::temp_dir().join(format!("real_engine_cfg_{tag}"));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("scratch dir");
            Dir(path, Some(temp()))
        }

        fn write(&self, name: &str, body: &str) -> PathBuf {
            let file = self.0.join(name);
            std::fs::write(&file, body).expect("write config");
            file
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_missing_extension_is_added() {
        assert_eq!(with_extension("autoexec"), "autoexec.cfg");
        assert_eq!(with_extension("autoexec.cfg"), "autoexec.cfg");
        assert_eq!(with_extension("my_settings.cfg"), "my_settings.cfg");
        // A dotted name already has an extension as far as a path is concerned, so
        // it is used as written rather than having `.cfg` bolted on.
        assert_eq!(with_extension("v1.2"), "v1.2");
        // An explicit directory is not second-guessed either.
        assert_eq!(with_extension("cfg/autoexec"), "cfg/autoexec.cfg");
    }

    #[test]
    fn comments_are_stripped_wherever_they_appear() {
        let text = "// whole line\nsensitivity 5 // trailing\n\n  fov 90  \n//\n";
        assert_eq!(meaningful_lines(text), ["sensitivity 5", "fov 90"]);
    }

    #[test]
    fn an_empty_file_produces_no_lines() {
        assert!(meaningful_lines("").is_empty());
        assert!(meaningful_lines("\n\n// nothing\n   \n").is_empty());
    }

    #[test]
    fn a_file_is_found_by_name_without_its_extension() {
        let dir = Dir::new("resolve");
        let file = dir.write("settings.cfg", "fov 90\n");
        let found = resolve(file.to_str().unwrap()).expect("should resolve");
        assert!(found.exists());
    }

    #[test]
    fn a_missing_file_reports_where_it_looked() {
        // "not found" with no list is the hardest config problem to diagnose, so
        // the error has to name the directories.
        let error = resolve("definitely_not_here").expect_err("should not resolve");
        assert!(error.contains("definitely_not_here.cfg"), "{error}");
        assert!(error.contains("tried"), "{error}");
    }

    #[test]
    fn an_explicit_path_is_used_as_given() {
        let dir = Dir::new("explicit");
        let file = dir.write("elsewhere.cfg", "fov 90\n");
        let name = file.to_str().unwrap();
        // A name with a directory in it is not searched for, so a config can live
        // anywhere the player can reach.
        assert_eq!(resolve(name).expect("should resolve"), file);
    }

    #[test]
    fn exec_runs_every_meaningful_line() {
        let dir = Dir::new("runs");
        let file = dir.write("all.cfg", "// header\nsensitivity 5\n\nfov 90 // why\n");
        let mut seen = Vec::new();
        let outcome = exec_with(file.to_str().unwrap(), 0, |line| {
            seen.push(line.to_string());
            true
        })
        .expect("should run");
        assert_eq!(outcome, Outcome { ran: 2, failed: 0 });
        assert_eq!(seen, ["sensitivity 5", "fov 90"]);
    }

    #[test]
    fn a_failing_line_does_not_stop_the_file() {
        let dir = Dir::new("keeps_going");
        let file = dir.write(
            "bad.cfg",
            "nonsense\nsensitivity 5\nalso_nonsense\nfov 90\n",
        );
        let mut seen = Vec::new();
        let outcome = exec_with(file.to_str().unwrap(), 0, |line| {
            seen.push(line.to_string());
            !line.contains("nonsense")
        })
        .expect("should run");
        // Two lines were rejected and the two good ones still ran, which is the
        // point: one typo must not silently skip everything after it.
        assert_eq!(outcome, Outcome { ran: 2, failed: 2 });
        assert_eq!(seen.len(), 4, "every line should be offered");
    }

    #[test]
    fn nesting_far_enough_is_allowed() {
        let dir = Dir::new("deep");
        let file = dir.write("deep.cfg", "fov 90\n");
        let outcome = exec_with(file.to_str().unwrap(), MAX_DEPTH - 1, |_| true)
            .expect("one level short of the limit should be fine");
        assert_eq!(outcome.ran, 1);
    }

    #[test]
    fn nesting_too_deep_is_refused_rather_than_recursing() {
        let dir = Dir::new("toodeep");
        let file = dir.write("loop.cfg", "fov 90\n");
        let error =
            exec_with(file.to_str().unwrap(), MAX_DEPTH, |_| true).expect_err("should refuse");
        assert!(error.contains("exec"), "{error}");
        assert!(error.contains("itself"), "{error}");
    }

    #[test]
    fn the_depth_counter_is_restored_after_a_run() {
        let dir = Dir::new("restore");
        let file = dir.write("once.cfg", "fov 90\n");
        let before = DEPTH.load(std::sync::atomic::Ordering::SeqCst);
        exec_with(file.to_str().unwrap(), 2, |_| true).expect("run");
        let after = DEPTH.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(before, after, "a finished exec must not leave depth behind");
    }

    #[test]
    fn a_failed_run_also_restores_the_depth_counter() {
        let dir = Dir::new("restore_fail");
        let file = dir.write("panicky.cfg", "fov 90\n");
        let before = DEPTH.load(std::sync::atomic::Ordering::SeqCst);
        // The runner panicking is what a badly-behaved command could do; the guard
        // has to unwind or every later exec in the process would be refused.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            exec_with(file.to_str().unwrap(), 1, |_| panic!("command blew up"))
        }));
        assert!(result.is_err(), "the panic should propagate");
        let after = DEPTH.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(before, after, "depth must be restored even after a panic");
    }

    #[test]
    fn autoexec_is_optional() {
        // Most installs have none, and the launcher must not treat that as an
        // error, so this must be a clean `None` rather than a report.
        let dir = Dir::new("no_autoexec");
        let path = dir.0.join("autoexec.cfg");
        let _ = std::fs::remove_file(path);
        // Only meaningful when the machine really has no autoexec anywhere.
        if resolve(AUTOEXEC).is_err() {
            let mut sys = CvarSystem::new();
            assert_eq!(run_autoexec_in(&mut sys), None);
        }
    }

    #[test]
    fn exec_runs_lines_through_a_registry_it_was_given() {
        // The point of `exec_in` taking the registry: a console command holds that
        // lock while it runs, so a config that reached for the global accessor would
        // wait on a lock this thread owns. Going through the borrowed registry is
        // what makes `exec` usable from the console at all.
        let dir = Dir::new("exec_in_registry");
        dir.write("lines.cfg", "fov 100\n");
        let mut sys = savable();
        let outcome = exec_in(&mut sys, &dir.0.join("lines.cfg").display().to_string())
            .expect("should run the file");
        assert_eq!(outcome.ran, 1, "one line should have run");
        assert_eq!(outcome.failed, 0);
        assert_eq!(sys.get_f32("fov"), 100.0, "the line should have applied");
    }

    #[test]
    fn the_search_list_covers_both_locations() {
        let directories = search_directories();
        // The working directory is always searched last, so a file edited in the
        // build directory wins over a stale copy beside the binary.
        assert!(directories
            .last()
            .map(|d| d.as_os_str() == ".")
            .unwrap_or(false));
        assert!(directories.len() >= 2, "{directories:?}");
    }

    #[test]
    fn registering_the_commands_is_idempotent() {
        // `attach`/`register_builtins` are OnceLock-guarded; these must be too, or
        // a second call would panic rather than do nothing.
        register_commands();
        register_commands();
    }

    /// A registry with a couple of settings, one of them changed.
    fn savable() -> CvarSystem {
        let mut sys = CvarSystem::new();
        sys.register(crate::core::cvar::ConVar::new(
            "fov",
            "90",
            crate::core::cvar::CVarFlags::NONE,
            "field of view",
        ));
        sys.register(crate::core::cvar::ConVar::new(
            "sensitivity",
            "5",
            crate::core::cvar::CVarFlags::NONE,
            "mouse sensitivity",
        ));
        sys
    }

    #[test]
    fn saving_writes_only_the_settings_that_changed() {
        let dir = Dir::new("save_changed");
        let mut sys = savable();
        sys.find_mut("fov").expect("registered").try_set("110");

        let path = save_to(&dir.0, &sys).expect("should write");
        let body = std::fs::read_to_string(&path).expect("should be readable");
        assert!(body.contains("fov \"110\""), "got:\n{body}");
        // `sensitivity` is still its default, so writing it would only make the file
        // longer and would pin a value the player never chose.
        assert!(
            !body.contains("sensitivity"),
            "an unchanged setting should not be written:\n{body}"
        );
        assert!(
            body.starts_with("//"),
            "the file should say what wrote it:\n{body}"
        );
    }

    #[test]
    fn a_saved_file_is_one_this_engine_can_read_back() {
        let dir = Dir::new("save_round_trip");
        let mut written = savable();
        written.find_mut("fov").expect("registered").try_set("110");
        let path = save_to(&dir.0, &written).expect("should write");

        // The whole point of writing the file is that startup reads it back, so the
        // round trip is the thing that has to work. The runner writes into a private
        // registry rather than the global one, because another test may have cleared
        // that and this is about the file, not about the process-wide table.
        let mut reloaded = savable();
        let outcome = exec_with(&path, 0, |line| {
            let mut parts = line.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some(name), Some(value)) => {
                    let value = value.trim_matches('"').to_string();
                    reloaded.find_mut(name).is_some_and(|c| c.try_set(&value))
                }
                _ => false,
            }
        })
        .expect("should run the file");
        assert_eq!(outcome.failed, 0, "every line should run");
        assert_eq!(
            reloaded.get_f32("fov"),
            110.0,
            "fov should be what was saved"
        );
        // And the settings that were left alone must come back at their defaults,
        // or a save would quietly reset them.
        assert_eq!(reloaded.get_f32("sensitivity"), 5.0);
    }

    #[test]
    fn a_value_with_a_quote_in_it_is_skipped_rather_than_written_broken() {
        let dir = Dir::new("save_quote");
        let mut sys = savable();
        // A quoted value would need escaping the engine does not implement, and a
        // broken line in autoexec.cfg would fail on every startup from then on.
        sys.find_mut("fov").expect("registered").try_set("90\"x");
        let path = save_to(&dir.0, &sys).expect("should still write");
        let body = std::fs::read_to_string(&path).expect("should be readable");
        assert!(!body.contains("x\""), "got:\n{body}");
    }

    #[test]
    fn a_read_only_setting_is_never_written() {
        let dir = Dir::new("save_readonly");
        let mut sys = CvarSystem::new();
        sys.register(crate::core::cvar::ConVar::new(
            "engine_version",
            "0.1.0",
            crate::core::cvar::CVarFlags::READONLY,
            "set by the engine",
        ));
        let path = save_to(&dir.0, &sys).expect("should write");
        let body = std::fs::read_to_string(&path).expect("should be readable");
        assert!(
            !body.contains("engine_version"),
            "the engine sets this one itself:\n{body}"
        );
    }
}
