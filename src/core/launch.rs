//! Launch parameters, the `-dev` flag and the `dev` console command.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

static DEV_SESSION: AtomicBool = AtomicBool::new(false);

pub fn dev_session() -> bool {
    DEV_SESSION.load(Ordering::SeqCst)
}

pub fn mark_dev_session() {
    DEV_SESSION.store(true, Ordering::SeqCst);
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum DevLevel {
    #[default]
    None,
    Developer,
    Verbose,
}

static LEVEL: AtomicU32 = AtomicU32::new(0);

impl DevLevel {
    fn as_u32(self) -> u32 {
        match self {
            DevLevel::None => 0,
            DevLevel::Developer => 1,
            DevLevel::Verbose => 2,
        }
    }
    fn from_u32(value: u32) -> DevLevel {
        match value {
            0 => DevLevel::None,
            1 => DevLevel::Developer,
            _ => DevLevel::Verbose,
        }
    }
    pub fn allows_cheats(self) -> bool {
        self >= DevLevel::Developer
    }
    pub fn shows_console_log(self) -> bool {
        self >= DevLevel::Developer
    }
    pub fn shows_frame_stats(self) -> bool {
        self >= DevLevel::Verbose
    }
}

pub fn level() -> DevLevel {
    DevLevel::from_u32(LEVEL.load(Ordering::SeqCst))
}

pub fn set_level(new: DevLevel) {
    LEVEL.store(new.as_u32(), Ordering::SeqCst);
    if new.allows_cheats() {
        DEV_SESSION.store(true, Ordering::SeqCst);
    }
}

pub fn clear_session() {
    DEV_SESSION.store(false, Ordering::SeqCst);
    LEVEL.store(DevLevel::None.as_u32(), Ordering::SeqCst);
}

pub fn enable_cheats() -> bool {
    if !dev_session() {
        return false;
    }
    crate::core::cvar::set_cvar("sv_cheats", "1")
}

pub fn enable_cheats_with(system: &mut crate::core::cvar::CvarSystem) -> bool {
    if !dev_session() {
        return false;
    }
    match system.find_mut("sv_cheats") {
        Some(c) => c.try_set("1"),
        None => false,
    }
}

pub fn cheats_enabled() -> bool {
    crate::core::cvar::cvar_bool("sv_cheats")
}

/// Parsed launch parameters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub dev_level: DevLevel,
    pub width: u32,
    pub height: u32,
    pub fullscreen: bool,
    pub no_intro: bool,
    /// The player's display name, from `-name`.
    ///
    /// Empty when the flag was not given; the launcher fills in a default
    /// (`Player <slot>`) when it makes a client with no name.
    pub name: String,
    /// The mod directory named by `-game`, e.g. `real_engine`.
    ///
    /// Source uses this to pick which `gameinfo.txt` to obey when the engine is
    /// installed once and several games share it. `None` means "discover the
    /// mod directories beside the executable", which is what a one-game install
    /// wants.
    pub game: Option<String>,
    pub startup_commands: Vec<String>,
    pub unknown: Vec<String>,
}

pub const DEFAULT_WIDTH: u32 = 1280;
pub const DEFAULT_HEIGHT: u32 = 720;

pub fn parse(args: &[String]) -> LaunchOptions {
    parse_from(args, 1)
}

pub fn parse_from(args: &[String], start: usize) -> LaunchOptions {
    let mut options = LaunchOptions {
        dev_level: DevLevel::None,
        width: DEFAULT_WIDTH,
        height: DEFAULT_HEIGHT,
        fullscreen: false,
        no_intro: false,
        name: String::new(),
        game: None,
        startup_commands: Vec::new(),
        unknown: Vec::new(),
    };

    let mut index = start;
    let mut current: Option<String> = None;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some(command) = arg.strip_prefix('+') {
            if let Some(pending) = current.take() {
                options.startup_commands.push(pending);
            }
            if !command.is_empty() {
                current = Some(command.to_string());
            }
            index += 1;
            continue;
        }
        if let Some(pending) = current.as_mut() {
            if !arg.starts_with('-') {
                pending.push(' ');
                pending.push_str(arg);
                index += 1;
                continue;
            }
            options
                .startup_commands
                .push(current.take().expect("a command in progress"));
        }
        match arg.to_ascii_lowercase().as_str() {
            "-dev" => options.dev_level = options.dev_level.max(DevLevel::Developer),
            "-debug" | "-verbose" => options.dev_level = options.dev_level.max(DevLevel::Verbose),
            "-fullscreen" | "-full" => options.fullscreen = true,
            "-windowed" => options.fullscreen = false,
            "-nointro" => options.no_intro = true,
            "-name" => {
                index += 1;
                match args.get(index) {
                    Some(value) if !value.trim().is_empty() => {
                        // Cap at 32 characters — the wire protocol stores the
                        // name in a `u16` length but only so much of it can fit
                        // on a nametag before it becomes unreadable, and a name
                        // that is *too* long is worse than a truncated one.
                        let trimmed = value.trim();
                        options.name = trimmed.chars().take(32).collect();
                    }
                    _ => options.unknown.push(arg.to_string()),
                }
            }
            "-game" => {
                index += 1;
                match args.get(index) {
                    Some(value) if !value.trim().is_empty() => {
                        options.game = Some(value.trim().to_string());
                    }
                    _ => options.unknown.push(arg.to_string()),
                }
            }
            "-width" | "-w" => {
                index += 1;
                match args.get(index).and_then(|v| v.parse::<u32>().ok()) {
                    Some(width) if width > 0 => options.width = width,
                    _ => options.unknown.push(arg.to_string()),
                }
            }
            "-height" | "-h" => {
                index += 1;
                match args.get(index).and_then(|v| v.parse::<u32>().ok()) {
                    Some(height) if height > 0 => options.height = height,
                    _ => options.unknown.push(arg.to_string()),
                }
            }
            _ => {
                if arg.starts_with('-') {
                    options.unknown.push(arg.to_string());
                }
            }
        }
        index += 1;
    }
    if let Some(pending) = current {
        options.startup_commands.push(pending);
    }
    options
}

pub fn apply(options: &LaunchOptions) -> bool {
    set_level(options.dev_level);
    crate::core::gameinfo::set_active_game(options.game.clone());
    if options.dev_level.allows_cheats() {
        let _ = crate::core::cvar::set_cvar("sv_cheats", "1");
    }
    cheats_enabled()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn dev_is_off_without_a_flag() {
        let options = parse_from(&args(&["game"]), 1);
        assert_eq!(options.dev_level, DevLevel::None);
        assert!(!options.dev_level.allows_cheats());
    }

    #[test]
    fn dev_grants_cheats_and_the_console_log() {
        let options = parse_from(&args(&["game", "-dev"]), 1);
        assert_eq!(options.dev_level, DevLevel::Developer);
        assert!(options.dev_level.allows_cheats());
        assert!(options.dev_level.shows_console_log());
        assert!(!options.dev_level.shows_frame_stats());
    }

    #[test]
    fn debug_adds_frame_statistics() {
        let options = parse_from(&args(&["game", "-dev", "-debug"]), 1);
        assert_eq!(options.dev_level, DevLevel::Verbose);
        assert!(options.dev_level.shows_frame_stats());
    }

    #[test]
    fn debug_alone_still_grants_cheats() {
        let options = parse_from(&args(&["game", "-debug"]), 1);
        assert!(options.dev_level.allows_cheats());
    }

    #[test]
    fn flags_are_case_insensitive() {
        let options = parse_from(&args(&["game", "-DEV"]), 1);
        assert_eq!(options.dev_level, DevLevel::Developer);
    }

    #[test]
    fn window_size_can_be_set() {
        let options = parse_from(&args(&["game", "-width", "1600", "-height", "900"]), 1);
        assert_eq!(options.width, 1600);
        assert_eq!(options.height, 900);
    }

    #[test]
    fn a_missing_size_argument_is_reported() {
        let options = parse_from(&args(&["game", "-width"]), 1);
        assert_eq!(options.width, DEFAULT_WIDTH);
        assert_eq!(options.unknown, vec!["-width".to_string()]);
    }

    #[test]
    fn a_nonsense_size_is_ignored_and_the_default_kept() {
        let options = parse_from(&args(&["game", "-height", "tall"]), 1);
        assert_eq!(options.height, DEFAULT_HEIGHT);
    }

    #[test]
    fn a_zero_size_is_rejected() {
        let options = parse_from(&args(&["game", "-width", "0", "-height", "0"]), 1);
        assert_eq!(options.width, DEFAULT_WIDTH);
        assert_eq!(options.height, DEFAULT_HEIGHT);
    }

    #[test]
    fn plus_arguments_become_startup_commands() {
        let options = parse_from(&args(&["game", "+map", "de_test", "-dev"]), 1);
        assert_eq!(options.startup_commands, vec!["map de_test".to_string()]);
        assert_eq!(options.dev_level, DevLevel::Developer);
    }

    #[test]
    fn several_plus_commands_are_kept_in_order() {
        let options = parse_from(&args(&["game", "+sv_gravity 600", "+echo hi"]), 1);
        assert_eq!(
            options.startup_commands,
            vec!["sv_gravity 600".to_string(), "echo hi".to_string()]
        );
    }

    #[test]
    fn a_command_open_at_the_end_still_runs() {
        let options = parse_from(&args(&["game", "+dev"]), 1);
        assert_eq!(options.startup_commands, vec!["dev".to_string()]);
    }

    #[test]
    fn an_empty_plus_argument_is_dropped() {
        let options = parse_from(&args(&["game", "+"]), 1);
        assert!(options.startup_commands.is_empty());
    }

    #[test]
    fn unknown_flags_are_collected_not_swallowed() {
        let options = parse_from(&args(&["game", "-nope", "-dev"]), 1);
        assert_eq!(options.unknown, vec!["-nope".to_string()]);
        assert_eq!(options.dev_level, DevLevel::Developer);
    }

    #[test]
    fn bare_words_without_a_plus_are_ignored() {
        let options = parse_from(&args(&["game", "somefile.txt"]), 1);
        assert!(options.unknown.is_empty());
    }

    #[test]
    fn fullscreen_and_windowed_override_each_other() {
        let options = parse_from(&args(&["game", "-fullscreen", "-windowed"]), 1);
        assert!(!options.fullscreen);
    }

    #[test]
    fn dev_level_orders_from_none_to_verbose() {
        assert!(DevLevel::Verbose > DevLevel::Developer);
        assert!(DevLevel::Developer > DevLevel::None);
        assert!(!DevLevel::None.allows_cheats());
        assert!(!DevLevel::None.shows_console_log());
        assert!(!DevLevel::Developer.shows_frame_stats());
    }

    #[test]
    fn level_round_trips_through_its_encoding() {
        for level in [DevLevel::None, DevLevel::Developer, DevLevel::Verbose] {
            assert_eq!(DevLevel::from_u32(level.as_u32()), level);
        }
    }

    // --------------------------------------------------------------- name

    #[test]
    fn a_name_flag_gives_the_player_a_name() {
        let options = parse_from(&args(&["game", "-name", "Alice"]), 1);
        assert_eq!(options.name, "Alice");
    }

    #[test]
    fn a_name_with_surrounding_space_is_trimmed() {
        let options = parse_from(&args(&["game", "-name", "  Alice  "]), 1);
        assert_eq!(options.name, "Alice");
    }

    #[test]
    fn an_empty_name_is_reported_as_unknown() {
        // The flag was given but the name was not; that is a mistake, and the
        // player should see it rather than silently play as the default.
        let options = parse_from(&args(&["game", "-name", ""]), 1);
        assert!(options.name.is_empty());
        assert!(options.unknown.iter().any(|u| u == "-name"));
    }

    #[test]
    fn a_name_flag_with_no_value_is_reported() {
        let options = parse_from(&args(&["game", "-name"]), 1);
        assert!(options.name.is_empty());
        assert!(options.unknown.iter().any(|u| u == "-name"));
    }

    #[test]
    fn a_very_long_name_is_capped_at_thirty_two_characters() {
        // Nametags are one line wide; a name longer than that wraps into
        // something unreadable over a head. The cap matches what the wire
        // protocol is willing to carry.
        let long: String = "x".repeat(100);
        let options = parse_from(&args(&["game", "-name", &long]), 1);
        assert_eq!(options.name.chars().count(), 32);
    }

    #[test]
    fn the_name_does_not_confuse_a_plus_command() {
        // `-name "Alice" +connect localhost`: the name's argument must not be
        // swallowed by the command parser.
        let options = parse_from(
            &args(&["game", "-name", "Alice", "+connect", "localhost"]),
            1,
        );
        assert_eq!(options.name, "Alice");
        assert_eq!(
            options.startup_commands,
            vec!["connect localhost".to_string()]
        );
    }

    #[test]
    fn no_name_flag_leaves_the_name_empty() {
        let options = parse_from(&args(&["game", "+connect", "localhost"]), 1);
        assert!(options.name.is_empty());
    }

    #[test]
    fn a_game_directory_is_remembered() {
        let options = parse_from(&args(&["game", "-game", "real_engine"]), 1);
        assert_eq!(options.game.as_deref(), Some("real_engine"));
    }

    #[test]
    fn a_game_flag_with_no_value_is_reported() {
        let options = parse_from(&args(&["game", "-game"]), 1);
        assert!(options.game.is_none());
        assert!(options.unknown.iter().any(|u| u == "-game"));
    }
}
