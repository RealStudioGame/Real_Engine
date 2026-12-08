//! Result and error types shared across engine subsystems.

use std::fmt;

/// Engine-wide error type. Each subsystem wraps platform or DX errors into a
/// human-readable message, matching how Source surfaces `V_*` errors.
#[derive(Debug)]
pub enum EngineError {
    /// A subsystem failed during initialisation.
    Init(String),
    /// Filesystem or map data problem.
    Resource(String),
    /// Device creation or shader compilation problem.
    Graphics(String),
    /// Windowing / input problem.
    Platform(String),
    /// Bad argument from the caller.
    Invalid(String),
}

impl EngineError {
    pub fn init(msg: impl Into<String>) -> Self {
        EngineError::Init(msg.into())
    }
    pub fn resource(msg: impl Into<String>) -> Self {
        EngineError::Resource(msg.into())
    }
    pub fn graphics(msg: impl Into<String>) -> Self {
        EngineError::Graphics(msg.into())
    }
    pub fn platform(msg: impl Into<String>) -> Self {
        EngineError::Platform(msg.into())
    }
    pub fn invalid(msg: impl Into<String>) -> Self {
        EngineError::Invalid(msg.into())
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Init(m) => write!(f, "init failed: {m}"),
            EngineError::Resource(m) => write!(f, "resource error: {m}"),
            EngineError::Graphics(m) => write!(f, "graphics error: {m}"),
            EngineError::Platform(m) => write!(f, "platform error: {m}"),
            EngineError::Invalid(m) => write!(f, "invalid argument: {m}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Resource(e.to_string())
    }
}

/// Convenience alias.
pub type Result<T> = std::result::Result<T, EngineError>;
