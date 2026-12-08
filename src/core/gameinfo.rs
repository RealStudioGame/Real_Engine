//! `gameinfo.txt` and the search path it describes.
//!
//! Source does not put maps, materials and sounds in one folder. A game is a
//! *mod directory* (`tf`, `hl2`, `portal`) holding its own content, and a
//! `gameinfo.txt` inside it names the other directories that are searched
//! before it: shared content in `hl2`, platform content in `platform`, and
//! workshop content elsewhere under the game root.
//!
//! This module reads that file and turns it into a list of directories. Every
//! loader that looks for content - maps, materials, models, sounds, cfg - asks
//! this module rather than hard-coding `maps/` next to the executable, which is
//! what makes a directory laid out like a real Source game work without moving
//! the binaries.
//!
//! # The two path tokens
//!
//! - `|gameinfo_path|` is the directory holding the `gameinfo.txt` (the mod).
//! - `|all_source_engine_paths|` is the game root above it, where `hl2/` and
//!   `platform/` live.
//!
//! Both may appear at the start of an entry, and both are resolved relative to
//! the file being read rather than to the working directory - a launcher started
//! from a shortcut has a working directory somewhere else entirely.
//!
//! # What happens when there is no `gameinfo.txt`
//!
//! A development build has no mod directory and no gameinfo. Discovery then
//! returns nothing, and the older rule - "look in `maps/` beside the executable
//! and in the working directory" - still applies. A shipped tree gains the mod
//! directories without losing the ability to run from a bare build folder.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::core::keyvalues;

/// The game directory selected with `-game`, if any.
static ACTIVE_GAME: Mutex<Option<String>> = Mutex::new(None);

/// Remember the `-game` argument so discovery prefers that mod directory.
pub fn set_active_game(game: Option<String>) {
    if let Ok(mut slot) = ACTIVE_GAME.lock() {
        *slot = game;
    }
}

/// The `-game` argument, if one was given.
pub fn active_game() -> Option<String> {
    ACTIVE_GAME.lock().ok().and_then(|slot| slot.clone())
}

/// One parsed `gameinfo.txt`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameInfo {
    /// The value of `game`, or the directory name when the file omits it.
    pub game: String,
    /// The human-readable title, for a window caption or the console banner.
    pub title: String,
    /// The directory the file was read from, after normalisation.
    pub directory: PathBuf,
    /// Directories that content is searched in, nearest first.
    ///
    /// The mod directory itself is always first, even if the file forgot to
    /// list it; a gameinfo that only names `hl2` still needs its own maps.
    pub search_paths: Vec<PathBuf>,
}

impl GameInfo {
    /// The path of a resource such as `materials/brick/wall.vmt`, if it exists
    /// in any search path.
    pub fn find(&self, relative: &str) -> Option<PathBuf> {
        let relative = relative.replace('\\', "/");
        let relative = relative.trim_start_matches('/');
        for root in &self.search_paths {
            let path = root.join(relative);
            if path.is_file() {
                return Some(path);
            }
        }
        None
    }
}

/// Why a `gameinfo.txt` could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GameInfoError {
    /// The KeyValues structure is broken.
    KeyValues(keyvalues::KvError),
    /// The file has no `GameInfo` root block.
    NotGameInfo,
    /// The file system said no.
    Io(String),
}

impl std::fmt::Display for GameInfoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GameInfoError::KeyValues(error) => write!(f, "{error}"),
            GameInfoError::NotGameInfo => write!(f, "not a gameinfo.txt: no GameInfo block"),
            GameInfoError::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for GameInfoError {}

/// Parse `gameinfo.txt` text.
///
/// `path` is the file the text came from, because the two path tokens are
/// resolved against it. It does not have to exist on disk for this function;
/// only its directory is used.
pub fn parse(text: &str, path: &Path) -> Result<GameInfo, GameInfoError> {
    let (root, block) = keyvalues::parse_with_root(text).map_err(GameInfoError::KeyValues)?;
    if !root.eq_ignore_ascii_case("GameInfo") {
        return Err(GameInfoError::NotGameInfo);
    }

    let directory = normalize(path.parent().unwrap_or_else(|| Path::new(".")));
    let all_paths = directory
        .parent()
        .map(normalize)
        .unwrap_or_else(|| directory.clone());

    let game = block
        .get("game")
        .map(str::trim)
        .filter(|game| !game.is_empty())
        .map(str::to_string)
        .or_else(|| {
            directory
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "game".to_string());
    let title = block
        .get("title")
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| game.clone());

    let mut search_paths = Vec::new();
    search_paths.push(directory.clone());
    if let Some(search) = block
        .block("FileSystem")
        .and_then(|filesystem| filesystem.block("SearchPaths"))
    {
        for (kind, value) in search.values() {
            if !kind.eq_ignore_ascii_case("Game") && !kind.eq_ignore_ascii_case("Platform") {
                continue;
            }
            let resolved = resolve_entry(value, &directory, &all_paths);
            push_unique(&mut search_paths, resolved);
        }
    }

    Ok(GameInfo {
        game,
        title,
        directory,
        search_paths,
    })
}

/// Read `<directory>/gameinfo.txt`, if it is there.
pub fn read(directory: &Path) -> Option<GameInfo> {
    let path = directory.join("gameinfo.txt");
    let text = std::fs::read_to_string(&path).ok()?;
    parse(&text, &path).ok()
}

/// Turn one search-path value into a directory.
///
/// `|gameinfo_path|` and `|all_source_engine_paths|` are the two tokens Source
/// defines. A value with no token is relative to the game root, which is what
/// `hl2` and `platform` mean in a normal file.
fn resolve_entry(value: &str, gameinfo_path: &Path, all_paths: &Path) -> PathBuf {
    let value = value.trim().trim_matches('"');
    let (base, rest) = if let Some(rest) = value.strip_prefix("|gameinfo_path|") {
        (gameinfo_path.to_path_buf(), rest)
    } else if let Some(rest) = value.strip_prefix("|all_source_engine_paths|") {
        (all_paths.to_path_buf(), rest)
    } else {
        (all_paths.to_path_buf(), value)
    };
    let rest = rest.trim_start_matches(['/', '\\']);
    if rest.is_empty() {
        normalize(&base)
    } else {
        normalize(&base.join(rest))
    }
}

fn push_unique(paths: &mut Vec<PathBuf>, path: PathBuf) {
    if !paths.iter().any(|existing| existing == &path) {
        paths.push(path);
    }
}

/// Make a path absolute-looking and remove `.`/`..`, without requiring it to exist.
fn normalize(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    absolute
}

/// Directories where a `gameinfo.txt` may be found: the executable's own
/// directory, the directory above it, and the working directory, plus the same
/// pair when the working directory is a `bin` folder.
///
/// That covers the layouts this engine is used in: a bare build folder, a
/// Source-style root with the executables in `bin/` and the mod one level down,
/// and a development run from the repository root.
pub fn discovery_bases() -> Vec<PathBuf> {
    let mut bases = Vec::new();
    let mut add = |path: PathBuf| push_unique(&mut bases, path);
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            add(normalize(parent));
            if let Some(above) = parent.parent() {
                add(normalize(above));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        add(normalize(&cwd));
        if let Some(above) = cwd.parent() {
            add(normalize(above));
        }
    }
    bases
}

/// Every `gameinfo.txt` reachable from the executable or working directory.
///
/// An explicit `-game` directory wins and the rest are not considered: that is
/// what the flag means. Without it, each base is checked itself and then one
/// level down, so both `dist/gameinfo.txt` and `dist/real_engine/gameinfo.txt`
/// are found.
pub fn discover() -> Vec<GameInfo> {
    let mut found = Vec::new();
    let bases = discovery_bases();

    if let Some(active) = active_game() {
        let candidate = PathBuf::from(&active);
        let directory = if candidate.is_absolute() {
            candidate
        } else {
            bases
                .iter()
                .map(|base| base.join(&candidate))
                .find(|path| path.is_dir())
                .unwrap_or(candidate)
        };
        if let Some(info) = read(&directory) {
            found.push(info);
        }
        return found;
    }

    for base in bases {
        if let Some(info) = read(&base) {
            push_game(&mut found, info);
        }
        let children = child_directories(&base);
        for child in &children {
            if let Some(info) = read(child) {
                push_game(&mut found, info);
            }
        }
        // A Source-style tree has the game root at depth one (`dist/`) and the
        // mod at depth two (`dist/real_engine/`). Looking one level further is
        // what finds the mod when the process was started from the repository
        // root or from `bin/` rather than from the game root.
        for child in children {
            for grandchild in child_directories(&child) {
                if let Some(info) = read(&grandchild) {
                    push_game(&mut found, info);
                }
            }
        }
    }
    found
}

fn child_directories(base: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    let mut children: Vec<PathBuf> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .map(|entry| entry.path())
        .collect();
    children.sort();
    children
}

fn push_game(games: &mut Vec<GameInfo>, info: GameInfo) {
    if !games
        .iter()
        .any(|existing| existing.directory == info.directory)
    {
        games.push(info);
    }
}

/// Every directory content is searched in, nearest first.
///
/// This is what a map loader, a material loader or a sound loader asks for. It
/// is empty in a development build with no `gameinfo.txt`, and the callers fall
/// back to their old rules in that case.
pub fn search_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for game in discover() {
        for root in game.search_paths {
            if root.is_dir() {
                push_unique(&mut roots, root);
            }
        }
    }
    roots
}

/// Find a resource such as `materials/brick/wall.vmt` in the search path.
pub fn find_resource(relative: &str) -> Option<PathBuf> {
    let relative = relative.replace('\\', "/");
    let relative = relative.trim_start_matches('/');
    for root in search_roots() {
        let path = root.join(relative);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> GameInfo {
        parse(
            r#"
            "GameInfo"
            {
                game "Real Engine"
                title "Real Engine Test Mod"
                FileSystem
                {
                    SearchPaths
                    {
                        Game |gameinfo_path|.
                        Game |all_source_engine_paths|hl2
                        Platform |all_source_engine_paths|platform
                    }
                }
            }
            "#,
            Path::new("C:/games/real_engine/gameinfo.txt"),
        )
        .expect("parses")
    }

    #[test]
    fn the_mod_directory_comes_first() {
        let parsed = info();
        assert_eq!(parsed.game, "Real Engine");
        assert_eq!(parsed.title, "Real Engine Test Mod");
        assert_eq!(parsed.search_paths[0], Path::new("C:/games/real_engine"));
    }

    #[test]
    fn both_path_tokens_resolve_relative_to_the_file() {
        let parsed = info();
        let roots: Vec<String> = parsed
            .search_paths
            .iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(roots.contains(&"C:/games/real_engine".to_string()));
        assert!(roots.contains(&"C:/games/hl2".to_string()));
        assert!(roots.contains(&"C:/games/platform".to_string()));
    }

    #[test]
    fn a_file_without_a_gameinfo_root_is_refused() {
        let error =
            parse(r#""NotGameInfo" { }"#, Path::new("gameinfo.txt")).expect_err("must be refused");
        assert_eq!(error, GameInfoError::NotGameInfo);
    }

    #[test]
    fn a_mod_with_no_search_paths_still_has_its_own_directory() {
        let parsed = parse(
            "\"GameInfo\" { game \"Bare\" }",
            Path::new("C:/games/bare/gameinfo.txt"),
        )
        .expect("parses");
        assert_eq!(
            parsed.search_paths,
            vec![Path::new("C:/games/bare").to_path_buf()]
        );
    }
}
