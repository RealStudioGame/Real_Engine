//! `tier0` equivalent: cvars, commands, the console buffer and the log.

pub mod commands;
pub mod console;
pub mod cfg;
pub mod cvar;
pub mod error;
pub mod gameinfo;
pub mod interface;
pub mod keyvalues;
pub mod launch;
pub mod log;
pub mod scratch;
pub mod types;

pub use cfg::Outcome as ConfigOutcome;
pub use commands::Settings;
pub use console::{Console, LineKind};
pub use error::{EngineError, Result};
pub use launch::{DevLevel, LaunchOptions};