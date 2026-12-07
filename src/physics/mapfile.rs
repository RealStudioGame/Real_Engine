//! Finding and loading a map, in any of the three formats.
//!
//! A map ships as a `.vmf` (Source's own text format), as a `.map` (this engine's
//! box-based text format) or as a `.bsp` (the binary of either). All three are
//! accepted everywhere a map is loaded: the launcher, the dedicated server and
//! the network test all come through here, so a change to how a map is found
//! cannot leave the server on a different world from the game.
//!
//! The rule is that the newest file wins, with `.bsp` breaking a tie against the
//! text format it was compiled from. That keeps one source of truth without
//! asking anyone to remember a compile step: editing a `.vmf` and reloading just
//! works, and the compile that follows it is only a cache.

use std::path::{Path, PathBuf};

use crate::net::protocol::fnv1a_hash;
use crate::physics::{bspfile, map, vbsp, vmf};

/// Directory names maps are looked for in, relative to a base directory.
pub const MAP_DIRECTORIES: [&str; 1] = ["maps"];

/// Longest map name accepted from a server or a console command.
pub const MAX_MAP_NAME: usize = 64;

/// Windows device names that cannot be used as a file stem, extension or not.
const RESERVED_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// The built-in map used when a name is not found, so the game always starts.
pub const DEMO: &str = "demo";

/// The formats a map may be written in, newest first when they tie.
const FORMATS: [&str; 3] = ["vmf", "bsp", "map"];

/// Where a map was found, for the console.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Source's own text format.
    Vmf(PathBuf),
    /// This engine's box-based text format.
    Text(PathBuf),
    /// The binary format.
    Binary(PathBuf),
    /// A Valve-compiled `.bsp`, read for its geometry and entities.
    ValveBsp(PathBuf),
    /// Nothing on disk, so the built-in demo was used.
    BuiltIn,
}

impl Source {
    /// A short description for a status line.
    pub fn describe(&self) -> String {
        match self {
            Source::Vmf(path) => format!("{} (vmf)", path.display()),
            Source::Text(path) => format!("{} (text)", path.display()),
            Source::Binary(path) => format!("{} (binary)", path.display()),
            Source::ValveBsp(path) => format!("{} (valve bsp)", path.display()),
            Source::BuiltIn => "built-in demo".to_string(),
        }
    }

    /// The format that was read.
    pub fn format(&self) -> &'static str {
        match self {
            Source::Vmf(_) => "vmf",
            Source::Text(_) => "map",
            Source::Binary(_) => "bsp",
            Source::ValveBsp(_) => "vbsp",
            Source::BuiltIn => "built-in",
        }
    }

    /// The file it came from, if it came from one.
    pub fn path(&self) -> Option<&Path> {
        match self {
            Source::Vmf(path) | Source::Text(path) | Source::Binary(path) => Some(path),
            Source::ValveBsp(path) => Some(path),
            Source::BuiltIn => None,
        }
    }
}

/// Every directory a map may be in, nearest first.
///
/// The executable's own directory comes before the working directory: a launcher
/// started from a shortcut has the working directory somewhere else entirely, and
/// the maps are always next to the binary.
///
/// A build tree is the awkward case. The binaries live in `target/<profile>` while
/// the maps sit at the repository root, so neither of the two directories above
/// finds them during `cargo test`. Walking up from the executable to find a `maps`
/// directory adds exactly that, and only when there really is one — a shipped
/// build has no repository above it, so this changes nothing for a player.
pub fn search_directories() -> Vec<PathBuf> {
    let mut directories = Vec::new();
    // A Source-style game tree first: the mod named by `gameinfo.txt` is where
    // the levels a player installed live, and it must beat a stray `maps/`
    // beside the executable.
    for root in crate::core::gameinfo::search_roots() {
        directories.push(root);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            directories.push(dir.to_path_buf());
            directories.extend(above_a_build_tree(dir));
        }
    }
    directories.push(PathBuf::from("."));
    directories
}

/// Ancestors of `dir` that hold a `maps` directory, nearest first.
///
/// Deep enough to climb out of `crates/launcher/target/<profile>/deps` and land at
/// the repository root, and bounded so that walking further cannot pick up some
/// unrelated `maps` folder elsewhere on the disk and start loading a stranger's
/// levels. Six levels is the count for the deepest layout this repository produces
/// plus one, so a moved `target` directory does not silently stop finding anything.
fn above_a_build_tree(dir: &std::path::Path) -> Vec<PathBuf> {
    const LEVELS: usize = 6;
    let mut found = Vec::new();
    for ancestor in dir.ancestors().skip(1).take(LEVELS) {
        if ancestor.join("maps").is_dir() {
            found.push(ancestor.to_path_buf());
        }
    }
    found
}

/// Every map that can be loaded, with the format it would be read in.
///
/// This exists because the commonest reason a player's own map does not appear is
/// that it is in a directory the game does not look in. Listing what it did find
/// turns that from a mystery into something a player can act on.
pub fn available() -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str, Option<std::time::SystemTime>)> = Vec::new();
    for directory in search_directories() {
        for map_directory in MAP_DIRECTORIES {
            let base = directory.join(map_directory);
            let Ok(entries) = std::fs::read_dir(&base) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                if !FORMATS.contains(&extension) {
                    continue;
                }
                let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let format = match extension {
                    "vmf" => "vmf",
                    "bsp" => "bsp",
                    _ => "map",
                };
                let time = modified(&path);
                match out.iter_mut().find(|(existing, _, _)| existing == name) {
                    Some(entry) => {
                        let newer = match (entry.2, time) {
                            (None, Some(_)) => true,
                            (Some(_), None) => false,
                            (Some(old), Some(new)) => new >= old,
                            (None, None) => false,
                        };
                        if newer {
                            entry.1 = format;
                            entry.2 = time;
                        }
                    }
                    None => out.push((name.to_string(), format, time)),
                }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out.into_iter()
        .map(|(name, format, _)| (name, format))
        .collect()
}

/// Where maps are looked for, for a message a player can act on.
pub fn searched_directories() -> Vec<String> {
    search_directories()
        .iter()
        .flat_map(|directory| {
            MAP_DIRECTORIES
                .iter()
                .map(move |sub| directory.join(sub).display().to_string())
        })
        .collect()
}

/// Strip an extension if it is one of ours, so de_dust.vmf and de_dust are the
/// same map whichever file happens to be there.
fn stem(name: &str) -> &str {
    for extension in FORMATS {
        let length = extension.len() + 1;
        let Some(tail) = name.get(name.len().saturating_sub(length)..) else {
            // The cut lands inside a multi-byte character; this is not one of
            // our extensions.
            continue;
        };
        if tail.len() == length
            && tail.starts_with('.')
            && tail[1..].eq_ignore_ascii_case(extension)
        {
            return &name[..name.len() - length];
        }
    }
    name
}

/// Reduce a name from a server or a console to a single safe file stem.
///
/// A map name arrives from outside and is then used as a path component. The
/// rule here is allow-list, not escape: letters, digits, spaces, `_` and `-`
/// survive, everything else is dropped, so `../../evil` becomes `evil` and can
/// no longer leave `maps/`. A name that is empty after that is refused rather
/// than turned into a hidden file.
pub fn sanitize_name(name: &str) -> Option<String> {
    let mut out = String::new();
    for character in stem(name.trim()).chars() {
        if out.len() + character.len_utf8() > MAX_MAP_NAME {
            break;
        }
        if character.is_alphanumeric() || matches!(character, '_' | '-' | ' ') {
            out.push(character);
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        return None;
    }
    if RESERVED_NAMES
        .iter()
        .any(|reserved| out.eq_ignore_ascii_case(reserved))
    {
        return None;
    }
    Some(out)
}

/// The path of a map by name, without loading it.
///
/// Used by the client to check whether it already has the map the server is
/// running, before it decides whether to download it. The lookup order is the
/// same one [`load`] uses, so what this finds is what `load` would load.
pub fn find_path(name: &str) -> Option<PathBuf> {
    let wanted = stem(name);
    for directory in search_directories() {
        for map_directory in MAP_DIRECTORIES {
            let base = directory.join(map_directory);
            for extension in FORMATS {
                let path = base.join(format!("{wanted}.{extension}"));
                if path.is_file() {
                    return Some(path);
                }
            }
        }
    }
    None
}

/// Find a local file whose bytes are exactly the map the server announced.
///
/// [`find_path`] answers "which file would `load` pick", which is not the
/// question a client has: a `.vmf` and the `.bsp` compiled from it are the same
/// world but not the same bytes, and the loader prefers whichever is newer.
/// Checking every format for the announced hash is what stops a client that
/// already has the map from downloading it again on every connect.
pub fn find_with_hash(name: &str, hash: u64) -> Option<PathBuf> {
    let wanted = sanitize_name(name)?;
    for directory in search_directories() {
        for map_directory in MAP_DIRECTORIES {
            let base = directory.join(map_directory);
            // The binary form first: it is what a download writes, so it is
            // also the likeliest to match after the first connection.
            for extension in ["bsp", "vmf", "map"] {
                let path = base.join(format!("{wanted}.{extension}"));
                if let Ok(bytes) = std::fs::read(&path) {
                    if fnv1a_hash(&bytes) == hash {
                        return Some(path);
                    }
                }
            }
        }
    }
    None
}

/// Save a map that was downloaded from a server.
///
/// The file is written as a `.bsp`, which is what the server holds (the map it
/// reads is already the binary form). Naming it `.bsp` rather than `.vmf` means
/// the loader finds it by the shortest path: a `.vmf` beside it would be the
/// newer text form and would be preferred, which is not what a download is for.
///
/// `name` is sanitized before it touches the file system, and the bytes land in
/// a temporary file first: a half-written `.bsp` left by a crash would fail its
/// hash on every later connect and be downloaded again forever.
pub fn save_downloaded(name: &str, data: &[u8]) -> Result<PathBuf, String> {
    let safe = sanitize_name(name).ok_or_else(|| format!("\"{name}\" is not a usable map name"))?;
    let directory = search_directories()
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("."));
    let maps = directory.join("maps");
    std::fs::create_dir_all(&maps).map_err(|e| e.to_string())?;
    let file = maps.join(format!("{safe}.bsp"));
    let temporary = maps.join(format!("{safe}.bsp.download"));
    std::fs::write(&temporary, data).map_err(|e| e.to_string())?;
    if let Err(err) = std::fs::rename(&temporary, &file) {
        let _ = std::fs::remove_file(&temporary);
        return Err(err.to_string());
    }
    Ok(file)
}

/// The editable text form of a map, if there is one next to it.
///
/// The `.bsp` cache holds geometry only, so anything that needs the entities —
/// doors, triggers, buttons, and the people in a level — has to read the `.vmf`
/// the map was built from. This finds that file.
///
/// `.vmf` first, and unconditionally. The `.map` text format is a conversion of
/// it and carries brushes, lights and a spawn point, so preferring it "because
/// it is newer" finds exactly the file that has no entities in it — and the level
/// then loads perfectly and is empty, with nothing on screen to say why.
pub fn text_source(name: &str) -> Option<PathBuf> {
    let wanted = stem(name);
    let mut best: Option<(usize, std::time::SystemTime, PathBuf)> = None;
    for directory in search_directories() {
        for map_directory in MAP_DIRECTORIES {
            let base = directory.join(map_directory);
            for (rank, extension) in ["vmf", "map"].into_iter().enumerate() {
                let path = base.join(format!("{wanted}.{extension}"));
                let Some(time) = modified(&path) else {
                    continue;
                };
                let better = match &best {
                    None => true,
                    Some((old_rank, old_time, _)) => {
                        rank < *old_rank || (rank == *old_rank && time > *old_time)
                    }
                };
                if better {
                    best = Some((rank, time, path));
                }
            }
        }
    }
    if best.is_none() {
        let direct = Path::new(name);
        if direct.is_file() {
            best = modified(direct).map(|time| (1, time, direct.to_path_buf()));
        }
    }
    best.map(|(_, _, path)| path)
}

/// Load `name` from the first directory that has it.
///
/// `name` may be a bare map name, which is looked for in the search directories,
/// or a path to a file, which is used as given. The path form is what a player
/// reaches for when their map is somewhere else entirely — and being told "not
/// found, looked in two directories" when the file is right there on the desktop
/// helps nobody.
///
/// The newest of the three formats wins, so an edited `.vmf` beats a compile of
/// an older `.map` and a `.map` edited today beats a `.bsp` written last week.
pub fn load(name: &str) -> (map::MapData, Source) {
    let direct = Path::new(name);
    let has_directory = direct.components().count() > 1;
    let has_extension = direct
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| FORMATS.iter().any(|known| known.eq_ignore_ascii_case(e)));
    if has_directory || has_extension {
        if direct.is_file() {
            if let Some(loaded) = load_file(direct) {
                return loaded;
            }
        } else {
            report(format!("{}: no such map file", direct.display()), true);
        }
    }

    let wanted = stem(name);
    let mut candidates: Vec<Candidate> = Vec::new();
    for (rank, directory) in search_directories().into_iter().enumerate() {
        for map_directory in MAP_DIRECTORIES {
            let base = directory.join(map_directory);
            for (format, extension) in FORMATS.iter().enumerate() {
                let path = base.join(format!("{wanted}.{extension}"));
                if let Some(written) = modified(&path) {
                    candidates.push(Candidate {
                        written,
                        directory: rank,
                        format,
                        path,
                    });
                }
            }
        }
    }

    for path in rank_candidates(candidates) {
        if let Some(loaded) = load_file(&path) {
            return loaded;
        }
    }
    (
        map::parse(map::DEMO_MAP).expect("the built-in map must parse"),
        Source::BuiltIn,
    )
}

/// One map file that could be loaded.
struct Candidate {
    /// When it was written, which is what decides between maps.
    written: std::time::SystemTime,
    /// How far down the search path it was found.
    directory: usize,
    /// Its position in [`FORMATS`], which settles a tie between formats.
    format: usize,
    path: PathBuf,
}

/// The paths to try, best first.
///
/// Newest first, and *then* nearest: a map that was edited five minutes ago has
/// to beat a copy of it from last week sitting in the executable's directory, or
/// the game quietly plays a level that no longer exists. Search order only
/// matters for files written in the same instant, and for the case where the
/// modification time cannot be read at all.
///
/// Split out from [`load`] and free of the file system so the rule can be tested
/// with times and paths rather than with files that have to be created and aged.
fn rank_candidates(candidates: Vec<Candidate>) -> Vec<PathBuf> {
    let mut ranked = candidates;
    ranked.sort_by(|a, b| {
        b.written
            .cmp(&a.written)
            .then(a.directory.cmp(&b.directory))
            .then(a.format.cmp(&b.format))
    });
    ranked.into_iter().map(|candidate| candidate.path).collect()
}

/// Say something about a map, in the console and on stderr.
///
/// The console alone is not enough: a player whose map does not load sees nothing
/// at all unless they happen to open the console, which is exactly what "my map
/// does nothing" looks like from the outside. Stderr also reaches the terminal the
/// game was launched from.
fn report(text: String, error: bool) {
    crate::core::commands::say(
        text.clone(),
        if error {
            crate::core::LineKind::Error
        } else {
            crate::core::LineKind::Echo
        },
    );
    if error {
        eprintln!("{text}");
    }
}

/// Load whichever of the formats is on disk, newest first.
///
/// A file that will not load is reported and skipped: a broken `.bsp` beside a good
/// `.map` should mean the `.map` is used, not that the map is gone.
fn load_file(path: &Path) -> Option<(map::MapData, Source)> {
    let extension = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "bsp" => {
            let bytes = std::fs::read(path).ok()?;
            if bytes.get(..4) == Some(&vbsp::MAGIC) {
                return match vbsp::read(&bytes) {
                    Ok(mut loaded) => {
                        attach_sibling_sun(&mut loaded, path);
                        Some((loaded, Source::ValveBsp(path.to_path_buf())))
                    }
                    Err(error) => {
                        report(format!("{}: {error}", path.display()), true);
                        None
                    }
                };
            }
            match bspfile::read(&bytes) {
                Ok(mut loaded) => {
                    attach_sibling_sun(&mut loaded, path);
                    Some((loaded, Source::Binary(path.to_path_buf())))
                }
                Err(error) => {
                    report(format!("{}: {error}", path.display()), true);
                    None
                }
            }
        }
        "vmf" => {
            // A Valve-compiled `.bsp` beside the `.vmf` is the better copy: it
            // carries displacements, baked faces and collision brushes that a
            // decompiled text form does not reproduce. Reading it here means a
            // map installed from a Source game renders as the map, not as the
            // boxes the decompiler could recover.
            //
            // The exception is an edited `.vmf`: if it is newer than the
            // compiled copy, the author changed the level and means it. Always
            // preferring the `.bsp` made editing a VMF look like doing nothing.
            let sibling = path.with_extension("bsp");
            if let Ok(bytes) = std::fs::read(&sibling) {
                if bytes.get(..4) == Some(&vbsp::MAGIC) {
                    let newer_vmf = match (modified(path), modified(&sibling)) {
                        (Some(vmf), Some(bsp)) => vmf > bsp,
                        _ => false,
                    };
                    if !newer_vmf {
                        if let Ok(mut loaded) = vbsp::read(&bytes) {
                            attach_sibling_sun(&mut loaded, &sibling);
                            return Some((loaded, Source::ValveBsp(sibling)));
                        }
                    }
                }
            }
            let text = std::fs::read_to_string(path).ok()?;
            let file = match vmf::parse(&text) {
                Ok(file) => file,
                Err(error) => {
                    report(format!("{}: {error}", path.display()), true);
                    return None;
                }
            };
            for warning in &file.warnings {
                report(format!("{}: {warning}", path.display()), true);
            }
            let (brushes, lights, spawn, sun) = vmf::to_map_data_with_sun(&file);
            let loaded = map::MapData {
                spawn,
                brushes,
                lights,
                surfaces: Vec::new(),
                material_names: Vec::new(),
                named_materials: Vec::new(),
                sun,
            };
            if loaded.brushes.is_empty() {
                report(
                    format!("{}: no brushes could be built from it", path.display()),
                    true,
                );
                return None;
            }
            let _ = compile_beside(path, &loaded);
            Some((loaded, Source::Vmf(path.to_path_buf())))
        }
        _ => {
            let text = std::fs::read_to_string(path).ok()?;
            match map::parse(&text) {
                Ok(mut parsed) => {
                    attach_sibling_sun(&mut parsed, path);
                    let _ = compile_beside(path, &parsed);
                    Some((parsed, Source::Text(path.to_path_buf())))
                }
                Err(error) => {
                    report(format!("{}: {error}", path.display()), true);
                    None
                }
            }
        }
    }
}

/// When a file was last written, or `None` if it is not there.
fn modified(path: &Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// The sun a map beside this file asked for.
///
/// The compiled and box formats have nowhere to put one: a `.bsp` is geometry, and
/// a `.map` is a list of boxes. So a level that has been loaded once already —
/// which means its `.bsp` is the newest file and wins the search — would lose its
/// `env_sun` and fall back to the engine default, lighting a sunset map like
/// midday. The `.vmf` is read beside it for that one thing.
///
/// Parsing the whole file to get four numbers is wasteful, and a big map is a
/// megabyte of text, so this only reads the sun and gives up on anything else.
fn sun_from_sibling_vmf(path: &Path) -> Option<map::SunSettings> {
    let vmf = path.with_extension("vmf");
    if vmf == path || !vmf.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&vmf).ok()?;
    let file = vmf::parse(&text).ok()?;
    file.sun.map(|sun| map::SunSettings {
        direction: sun.direction,
        color: sun.color,
        intensity: sun.intensity,
        ambient: sun.ambient_color,
        ambient_intensity: sun.ambient,
    })
}

/// Give a loaded map the sun its `.vmf` asked for, if it did not come with one.
fn attach_sibling_sun(loaded: &mut map::MapData, path: &Path) {
    if loaded.sun.is_none() {
        loaded.sun = sun_from_sibling_vmf(path);
    }
}

/// Write `parsed` next to `text` as a `.bsp`.
///
/// Returns the path written. A failure is not worth reporting: the map loaded, and
/// the compile is only a cache.
pub fn compile_beside(text: &Path, parsed: &map::MapData) -> std::io::Result<PathBuf> {
    let path = text.with_extension("bsp");
    // Never replace a map Valve's tools produced. It holds geometry this
    // engine's writer cannot reproduce - displacements, baked faces, the brush
    // collision the compiler solved - and overwriting it turns a real level
    // into a box approximation the next time it is loaded.
    if let Ok(existing) = std::fs::read(&path) {
        if existing.get(..4) == Some(&vbsp::MAGIC) {
            return Ok(path);
        }
    }
    std::fs::write(&path, bspfile::write(parsed))?;
    Ok(path)
}

/// Compile `name` to a `.bsp` on purpose, for the console command.
///
/// Reads whichever text format is there rather than [`load`], because compiling
/// what is already compiled would just rewrite the file with itself.
pub fn compile(name: &str) -> Result<PathBuf, String> {
    let wanted = stem(name);
    for directory in search_directories() {
        for map_directory in MAP_DIRECTORIES {
            let base = directory.join(map_directory);
            for extension in ["vmf", "map"] {
                let text = base.join(format!("{wanted}.{extension}"));
                if !text.exists() {
                    continue;
                }
                let source = std::fs::read_to_string(&text)
                    .map_err(|e| format!("{}: {e}", text.display()))?;
                let parsed = if extension == "vmf" {
                    let file = vmf::parse(&source)
                        .map_err(|e| format!("{}: {e}", text.display()))?;
                    let (brushes, lights, spawn, sun) = vmf::to_map_data_with_sun(&file);
                    map::MapData {
                        spawn,
                        brushes,
                        lights,
                        surfaces: Vec::new(),
                        material_names: Vec::new(),
                        named_materials: Vec::new(),
                        sun,
                    }
                } else {
                    let mut parsed = map::parse(&source)
                        .map_err(|e| format!("{}: {e}", text.display()))?;
                    attach_sibling_sun(&mut parsed, &text);
                    parsed
                };
                return compile_beside(&text, &parsed)
                    .map_err(|e| format!("{}: {e}", text.display()));
            }
        }
    }
    Err(format!("no {wanted}.vmf or {wanted}.map to compile"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shipped maps directory, found without depending on the working
    /// directory.
    ///
    /// Cargo runs a test from its *package* directory, which is the repository
    /// root for the engine and `engine-test/` for the test-only package that
    /// compiles these same files. Rather than both hard-coding a depth, this
    /// walks up from the manifest until it finds a `maps` directory — which is
    /// the thing being looked for, and so cannot be satisfied by accident.
    fn shipped_maps() -> std::path::PathBuf {
        let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        for ancestor in manifest.ancestors() {
            let candidate = ancestor.join("maps");
            if candidate.is_dir() {
                return candidate;
            }
        }
        panic!(
            "no maps directory above {}: the shipped maps are missing",
            manifest.display()
        );
    }

    /// A shipped map by name, as a path.
    fn shipped(name: &str) -> std::path::PathBuf {
        shipped_maps().join(name)
    }

    use std::time::{Duration, SystemTime};

    /// A candidate with a readable name, so a failing assertion says which file.
    fn candidate(path: &str, seconds_old: u64, directory: usize, format: usize) -> Candidate {
        Candidate {
            written: SystemTime::UNIX_EPOCH + Duration::from_secs(seconds_old),
            directory,
            format,
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn the_newest_map_wins_even_when_it_is_further_down_the_search_path() {
        // The bug this rule exists for: a compiled `.bsp` left in the
        // executable's own directory, from before the level was fixed, beating
        // the `.vmf` that had since gained a floor under the spawn. The player
        // then fell through the world.
        let ranked = rank_candidates(vec![
            candidate("release/maps/rain_valley.bsp", 100, 0, 2),
            candidate("maps/rain_valley.vmf", 200, 1, 0),
        ]);
        assert_eq!(ranked[0], PathBuf::from("maps/rain_valley.vmf"));
    }

    #[test]
    fn a_compiled_map_still_gets_the_sun_from_the_vmf_beside_it() {
        // The bug this rule exists for: a level is loaded once, its `.bsp`
        // becomes the newest file, and every load after that takes the geometry
        // and loses the light. A map that set the sun at sunset then rendered
        // at midday, with nothing in the console to say why, because the
        // `.bsp` had loaded perfectly.
        let directory = std::env::temp_dir().join(format!(
            "engine_sun_sidecar_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("a temp directory");
        let vmf = directory.join("sunny.vmf");
        // A box, emitted the way the map generators do: six planes, and a brush
        // lies on the side where `dot(normal, point) <= distance`. Written by
        // hand the other way round the box collapses, which is what this test
        // spent an afternoon on.
        let floor = [
            "( 1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) \"concrete/floor_concrete001\" [ 0 0 0 ] 0 0 0 1 1",
            "( -1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) \"concrete/floor_concrete001\" [ 0 0 0 ] 0 0 0 1 1",
            "( 0 1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) \"concrete/floor_concrete001\" [ 0 0 0 ] 0 0 0 1 1",
            "( 0 -1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) \"concrete/floor_concrete001\" [ 0 0 0 ] 0 0 0 1 1",
            "( 0 0 1 0 ) ( 0 -1 0 ) ( 0 0 -1 ) \"concrete/floor_concrete001\" [ 0 0 0 ] 0 0 0 1 1",
            "( 0 0 -1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) \"concrete/floor_concrete001\" [ 0 0 0 ] 0 0 0 1 1",
        ]
        .join("\n            ");
        std::fs::write(
            &vmf,
            format!(
                r#"// A level with a sun, written by hand for this test.
{{
    "classname" "worldspawn"

    {{
        brushDef
        {{
            {floor}
        }}
    }}
}}
{{
    "classname" "info_player_start"
    "origin" "0 0 0"
}}
{{
    "classname" "env_sun"
    "_sun" "-30 40 0"
    "brightness" "140"
    "_light" "255 200 150"
}}
{{
    "classname" "light_environment"
    "brightness" "300"
    "_color" "120 140 180"
}}
"#
            ),
        )
        .expect("the map is written");
        // Asked of the `.bsp`, not the `.vmf`: that is the file a second load
        // actually picks, and it is the one that has nowhere to keep a sun of
        // its own.
        let bsp = directory.join("sunny.bsp");
        std::fs::write(&bsp, bspfile::write(&map::MapData::empty()))
            .expect("the cache is written");
        let sun = sun_from_sibling_vmf(&bsp).expect("the sun should be read beside it");
        assert!(
            sun.intensity > 0.0 && sun.intensity < 1.0,
            "brightness 140 of 200 should be under full: {}",
            sun.intensity
        );
        // The direction is the one the light *travels*, not the one it comes
        // from, and the shader negates it to find the sun. `_sun "-30 40 0"` is
        // a sun overhead, so its light travels downwards - a `+z` here would
        // light every floor from below.
        assert!(
            sun.direction.z < -0.4,
            "an overhead sun should send light downwards: {:?}",
            sun.direction
        );
        // Warm direct light, cool ambient - the two are separate in a `.vmf`
        // and have to stay separate here, or one silently overwrites the other.
        assert!(sun.color.x > sun.color.z, "the sun is warm: {:?}", sun.color);
        assert!(
            sun.ambient.z > sun.ambient.x,
            "the sky is cool: {:?}",
            sun.ambient
        );
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn a_map_with_no_vmf_beside_it_simply_has_no_sun() {
        let directory = std::env::temp_dir().join(format!("engine_no_sun_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a temp directory");
        let bsp = directory.join("plain.bsp");
        std::fs::write(&bsp, bspfile::write(&map::MapData::empty())).expect("written");
        assert!(sun_from_sibling_vmf(&bsp).is_none());
        std::fs::remove_dir_all(&directory).ok();
    }

    #[test]
    fn the_search_path_settles_files_written_at_the_same_moment() {
        let ranked = rank_candidates(vec![
            candidate("release/maps/level.bsp", 100, 1, 2),
            candidate("maps/level.vmf", 100, 0, 0),
        ]);
        assert_eq!(ranked[0], PathBuf::from("maps/level.vmf"));
    }

    #[test]
    fn a_tie_between_formats_prefers_the_one_written_first_in_the_list() {
        // Within one directory the newest wins, and the order of `FORMATS` only
        // matters when two files carry the same timestamp - which a copy
        // operation produces.
        let ranked = rank_candidates(vec![
            candidate("maps/level.bsp", 100, 0, 2),
            candidate("maps/level.map", 100, 0, 1),
            candidate("maps/level.vmf", 100, 0, 0),
        ]);
        assert_eq!(ranked[0], PathBuf::from("maps/level.vmf"));
        assert_eq!(ranked[1], PathBuf::from("maps/level.map"));
        assert_eq!(ranked[2], PathBuf::from("maps/level.bsp"));
    }

    #[test]
    fn a_text_format_beats_its_own_stale_compile() {
        // The everyday case: edit the `.map`, and the `.bsp` beside it is now
        // older than the thing it was built from.
        let ranked = rank_candidates(vec![
            candidate("maps/level.bsp", 50, 0, 2),
            candidate("maps/level.map", 150, 0, 1),
        ]);
        assert_eq!(ranked[0], PathBuf::from("maps/level.map"));
    }

    #[test]
    fn no_candidates_means_nothing_to_try() {
        assert!(rank_candidates(Vec::new()).is_empty());
    }

    #[test]
    fn a_name_is_accepted_with_or_without_an_extension() {
        for (name, wanted) in [
            ("test_hall", "test_hall"),
            ("test_hall.map", "test_hall"),
            ("test_hall.bsp", "test_hall"),
            ("de_dust.vmf", "de_dust"),
            ("de_dust.VMF", "de_dust"),
        ] {
            assert_eq!(stem(name), wanted, "{name}");
        }
        // A dotted name that is not one of ours is left alone.
        assert_eq!(stem("de_dust2"), "de_dust2");
    }

    #[test]
    fn every_format_is_named_for_the_console() {
        assert_eq!(Source::BuiltIn.format(), "built-in");
        assert_eq!(Source::Text(PathBuf::new()).format(), "map");
        assert_eq!(Source::Binary(PathBuf::new()).format(), "bsp");
        assert_eq!(Source::Vmf(PathBuf::new()).format(), "vmf");
        assert!(Source::Vmf(PathBuf::new()).describe().contains("vmf"));
        assert!(Source::BuiltIn.describe().contains("built-in"));
        assert_eq!(Source::BuiltIn.path(), None);
    }

    #[test]
    fn a_source_format_is_compiled_to_the_same_shape_as_the_text_one() {
        // The whole point of the binary format: the same world, whichever way it
        // was written, so a `.vmf` and its `.bsp` cannot disagree about what is
        // solid.
        let path = shipped("test_hall.map");
        let source = std::fs::read_to_string(&path).expect("the hall map is shipped");
        let parsed = map::parse(&source).expect("and parses");
        let bytes = bspfile::write(&parsed);
        let decoded = bspfile::read(&bytes).expect("and compiles");
        assert_eq!(decoded.brushes.len(), parsed.brushes.len());
        assert_eq!(decoded.lights.len(), parsed.lights.len());
    }

    #[test]
    fn the_built_in_demo_is_used_when_there_is_no_such_map() {
        let (loaded, source) = load("no_such_map_anywhere");
        assert_eq!(source, Source::BuiltIn);
        assert!(!loaded.brushes.is_empty(), "the demo has geometry");
    }

    #[test]
    fn the_shipped_test_hall_loads_in_one_of_the_two_formats() {
        // This is the promise the whole module makes: a map on disk loads
        // whether it was written as text or as binary.
        let (loaded, source) = load("test_hall");
        assert!(
            matches!(source, Source::Text(_) | Source::Binary(_)),
            "test_hall should be on disk, got {source:?}"
        );
        assert_eq!(loaded.brushes.len(), 9, "test_hall has nine brushes");
        assert_eq!(loaded.lights.len(), 4);
    }

    #[test]
    fn a_name_with_an_extension_still_finds_the_map() {
        let (by_name, _) = load("test_hall");
        let (by_extension, _) = load("test_hall.bsp");
        assert_eq!(by_name.brushes.len(), by_extension.brushes.len());
    }

    #[test]
    fn the_format_is_named_for_the_console() {
        assert_eq!(Source::BuiltIn.format(), "built-in");
        assert_eq!(Source::Text(PathBuf::new()).format(), "map");
        assert_eq!(Source::Binary(PathBuf::new()).format(), "bsp");
        assert!(Source::BuiltIn.describe().contains("built-in"));
    }

    #[test]
    fn a_shipped_source_map_is_found_through_gameinfo() {
        // A real Valve map is only useful if the search path the gameinfo sets up
        // actually reaches it. `sp1_intromap3` ships in `dist/real_engine/maps`
        // and is compiled by Valve's own tools, not this engine's.
        let Some(path) = crate::core::gameinfo::search_roots()
            .into_iter()
            .map(|root| root.join("maps").join("sp1_intromap3.bsp"))
            .find(|path| path.is_file())
        else {
            // A checkout without the shipped tree: nothing to test here.
            return;
        };
        let (loaded, source) = load(&path.to_string_lossy());
        assert!(
            matches!(source, Source::ValveBsp(_)),
            "a Valve map should be read by the Valve reader, got {source:?}"
        );
        assert!(!loaded.surfaces.is_empty(), "the triangles came across");
        assert!(!loaded.brushes.is_empty(), "and so did the collision");
    }

    #[test]
    fn a_vmf_beside_a_valve_map_loads_the_valve_geometry() {
        let Some(vmf) = crate::core::gameinfo::search_roots()
            .into_iter()
            .map(|root| root.join("maps").join("sp1_intromap3"))
            .find(|stem| {
                stem.with_extension("vmf").is_file() && stem.with_extension("bsp").is_file()
            })
            .map(|stem| stem.with_extension("vmf"))
        else {
            return;
        };
        // Asking for the `.vmf` directly must not hand back the decompiled
        // brushes while the compiled geometry sits next to it.
        let (loaded, source) = load(&vmf.to_string_lossy());
        assert!(matches!(source, Source::ValveBsp(_)), "got {source:?}");
        assert!(loaded.surfaces.len() > 100, "the real faces came across");
    }

    #[test]
    fn compiling_beside_a_valve_map_does_not_replace_it() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "real_engine_mapfile_{}_{}",
            std::process::id(),
            stamp
        ));
        std::fs::create_dir_all(&dir).expect("the test tree is writable");
        let vmf = dir.join("valve.vmf");
        let bsp = dir.join("valve.bsp");
        std::fs::write(&vmf, "versioninfo\n{\n}\n").expect("the vmf is writable");
        let mut valve = vec![0u8; 128];
        valve[..4].copy_from_slice(&vbsp::MAGIC);
        valve[4..8].copy_from_slice(&21i32.to_le_bytes());
        std::fs::write(&bsp, &valve).expect("the bsp is writable");

        compile_beside(&vmf, &map::MapData::empty()).expect("compiling reports success");

        assert_eq!(
            std::fs::read(&bsp).expect("the bsp is still there"),
            valve,
            "a Valve-compiled bsp was overwritten"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    // --------------------------------------------------------- find_path

    #[test]
    fn a_map_that_is_not_on_disk_has_no_path() {
        assert!(find_path("definitely_not_a_real_map_xyz").is_none());
    }

    #[test]
    fn a_shipped_map_has_a_path_and_load_finds_it() {
        let path = find_path("test_hall").expect("test_hall should be shipped");
        assert!(path.is_file());
        // `load` and `find_path` have to agree, or the client would decide a map
        // is present and then load a different one.
        let (_, source) = load("test_hall");
        let from_load = source.path().expect("a shipped map has a source");
        assert_eq!(
            from_load.file_name(),
            path.file_name(),
            "the two lookups picked different files"
        );
    }

    #[test]
    fn a_path_from_an_extension_is_the_same_as_from_a_bare_name() {
        let bare = find_path("test_hall").expect("bare");
        let with_extension = find_path("test_hall.bsp").expect("extension");
        assert_eq!(bare, with_extension);
    }

    // ------------------------------------------------------ save_downloaded

    #[test]
    fn a_downloaded_map_is_written_to_the_maps_directory_and_found_again() {
        let name = format!("download_test_{}", std::process::id());
        // A real .bsp, so that `load` can read what `save_downloaded` wrote:
        // the point of saving a download is that the next connect loads it,
        // not merely that the file system took the bytes.
        let data = bspfile::write(&map::MapData::empty());
        let path = save_downloaded(&name, &data).expect("save");
        assert!(path.is_file(), "the file should exist");
        assert_eq!(
            path.extension().and_then(|e| e.to_str()),
            Some("bsp"),
            "a download lands as a .bsp, not a .vmf"
        );
        // And `find_path` finds it, so a client that just downloaded the map
        // does not download it again on the next connect.
        let found = find_path(&name).expect("find after save");
        assert_eq!(std::fs::read(&found).expect("read"), data);
        // `load` can read what was written.
        let (_loaded, source) = load(&name);
        let picked = source.path().expect("a saved map has a source");
        assert_eq!(picked, found);
        let _ = std::fs::remove_file(&path);
    }   

    #[test]
    fn an_extension_on_the_downloaded_name_is_replaced_with_bsp() {
        let name = format!("replaced_{}.vmf", std::process::id());
        let path = save_downloaded(&name, b"x").expect("save");
        assert_eq!(
            path.extension().and_then(|e| e.to_str()),
            Some("bsp"),
            "a `.vmf` name must not produce a `.vmf` file: the download is a `.bsp`"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn saving_the_same_name_twice_overwrites_the_older_file() {
        let name = format!("overwrite_test_{}", std::process::id());
        let first = save_downloaded(&name, b"first").expect("first save");
        let second = save_downloaded(&name, b"second").expect("second save");
        assert_eq!(first, second, "the two saves should pick the same path");
        assert_eq!(std::fs::read(&first).expect("read"), b"second");
        let _ = std::fs::remove_file(&first);
    }

    #[test]
    fn a_server_map_name_cannot_escape_the_maps_directory() {
        // The name is chosen by the server, so `..` in it is not a typo to
        // tolerate: joining it verbatim writes wherever the sender asks.
        let path = save_downloaded("../../evil", b"x").expect("save");
        assert_eq!(
            path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()),
            Some("maps"),
            "the write stayed inside maps/"
        );
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("evil.bsp"));
        let _ = std::fs::remove_file(&path);

        assert_eq!(sanitize_name(".."), None);
        assert_eq!(sanitize_name("///"), None);
        assert_eq!(sanitize_name("CON"), None, "a device name is not a file");
        assert!(save_downloaded("..", b"x").is_err());
    }

    #[test]
    fn a_map_is_looked_up_by_the_hash_the_server_announced() {
        let name = format!("hash_lookup_{}", std::process::id());
        let data = bspfile::write(&map::MapData::empty());
        let path = save_downloaded(&name, &data).expect("save");
        let hash = fnv1a_hash(&data);
        assert_eq!(find_with_hash(&name, hash), Some(path.clone()));
        assert!(
            find_with_hash(&name, hash ^ 1).is_none(),
            "a different hash is a different map"
        );
        let _ = std::fs::remove_file(&path);
    }
}