//! Logging to console and file, like Source's `spew` output.

use std::fs::OpenOptions;
use std::io::Write;
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Warning,
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Debug => "DBG",
            Level::Info => "  ",
            Level::Warning => "WRN",
            Level::Error => "ERR",
        }
    }
}

struct Sink {
    file: Option<std::fs::File>,
    min_level: Level,
}

static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();

fn sink() -> &'static Mutex<Sink> {
    SINK.get_or_init(|| {
        Mutex::new(Sink {
            file: None,
            min_level: Level::Info,
        })
    })
}

/// Mirror all output into `path`, appending if it exists.
pub fn set_log_file(path: &str) -> std::io::Result<()> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    sink().lock().unwrap().file = Some(file);
    Ok(())
}

pub fn set_min_level(level: Level) {
    sink().lock().unwrap().min_level = level;
}

pub fn min_level() -> Level {
    sink().lock().unwrap().min_level
}

fn emit(level: Level, msg: &str) {
    let mut guard = sink().lock().unwrap();
    if level < guard.min_level {
        return;
    }
    let line = format!("[{}] {}\n", level.tag(), msg.trim_end());
    let _ = std::io::stdout().write_all(line.as_bytes());
    let _ = std::io::stdout().flush();
    if let Some(file) = guard.file.as_mut() {
        let _ = file.write_all(line.as_bytes());
        let _ = file.flush();
    }
}

pub fn debug(msg: &str) {
    emit(Level::Debug, msg);
}

pub fn info(msg: &str) {
    emit(Level::Info, msg);
}

pub fn warning(msg: &str) {
    emit(Level::Warning, msg);
}

pub fn error(msg: &str) {
    emit(Level::Error, msg);
}

/// Prefix and print, used by subsystem init banners.
pub fn banner(subsystem: &str) {
    info(&format!("----- {subsystem} -----"));
}
