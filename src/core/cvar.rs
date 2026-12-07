//! Console system: ConVar, ConCommand and the command dispatcher.
//!
//! Closely follows Source's `cvar.cpp` behaviour: variables are registered with a
//! name, default value and flags; commands are registered as callbacks; both are
//! looked up from a single string table and driven by console input lines.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// ConVar flags, mirroring Source's FC_* constants where practical.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CVarFlags(pub u32);

impl CVarFlags {
    pub const NONE: CVarFlags = CVarFlags(0);
    /// Saved to config on shutdown.
    pub const ARCHIVE: CVarFlags = CVarFlags(1 << 0);
    /// Read-only (settable only from code).
    pub const READONLY: CVarFlags = CVarFlags(1 << 1);
    /// Replicated to clients (server cvars).
    pub const REPLICATED: CVarFlags = CVarFlags(1 << 2);
    /// Cheat-cvar: reset when a new map loads.
    pub const CHEAT: CVarFlags = CVarFlags(1 << 3);
    /// Replicates to other servers (rcon).
    pub const SERVERINFO: CVarFlags = CVarFlags(1 << 4);

    pub fn contains(self, other: CVarFlags) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn union(self, other: CVarFlags) -> Self {
        CVarFlags(self.0 | other.0)
    }
}

/// A single console variable.
#[derive(Clone, Debug, PartialEq)]
pub struct ConVar {
    name: String,
    default_value: String,
    value: String,
    help: String,
    flags: CVarFlags,
}

impl ConVar {
    pub fn new(name: &str, default_value: &str, flags: CVarFlags, help: &str) -> Self {
        Self {
            name: name.to_ascii_lowercase(),
            default_value: default_value.to_string(),
            value: default_value.to_string(),
            help: help.to_string(),
            flags,
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn help(&self) -> &str {
        &self.help
    }

    pub fn flags(&self) -> CVarFlags {
        self.flags
    }

    pub fn is_readonly(&self) -> bool {
        self.flags.contains(CVarFlags::READONLY)
    }

    pub fn string(&self) -> &str {
        &self.value
    }

    pub fn default_string(&self) -> &str {
        &self.default_value
    }

    /// Set the value from a console command. Returns false if rejected.
    pub fn try_set(&mut self, raw: &str) -> bool {
        if self.is_readonly() {
            return false;
        }
        self.value = raw.to_string();
        true
    }

    /// Reset to the registered default.
    pub fn reset(&mut self) {
        self.value = self.default_value.clone();
    }

    pub fn f32(&self) -> f32 {
        self.value.parse().unwrap_or(0.0)
    }

    pub fn i32(&self) -> i32 {
        self.value.parse().unwrap_or(0)
    }

    pub fn bool(&self) -> bool {
        let v = self.value.trim();
        v != "0" && !v.eq_ignore_ascii_case("false") && !v.eq_ignore_ascii_case("off")
    }
}

/// The signature every console command callback has.
pub type CommandFn = Arc<dyn Fn(&mut CvarSystem, &str) + Send + Sync>;

/// A registered console command.
///
/// The callback receives the system it is running inside, because `execute` holds
/// the global lock while dispatching: a command that read names or help through
/// the free functions would deadlock against itself. With `&CvarSystem` in hand
/// it can read anything it needs re-entrantly.
pub struct ConCommand {
    name: String,
    help: String,
    flags: CVarFlags,
    callback: CommandFn,
}

impl ConCommand {
    pub fn new<F>(name: &str, help: &str, flags: CVarFlags, callback: F) -> Self
    where
        F: Fn(&mut CvarSystem, &str) + Send + Sync + 'static,
    {
        Self {
            name: name.to_ascii_lowercase(),
            help: help.to_string(),
            flags,
            callback: Arc::new(callback),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn help(&self) -> &str {
        &self.help
    }

    pub fn flags(&self) -> CVarFlags {
        self.flags
    }

pub fn dispatch(&self, system: &mut CvarSystem, args: &str) {
        (self.callback)(system, args);
    }

    /// A second handle to the same callback.
    ///
    /// [`CvarSystem::execute`] needs one so it can lend `&mut self` to the
    /// callback while still being able to look the command up; commands are
    /// registered once and run many times, so cloning the box is cheap next to
    /// rewriting the entry.
    pub fn duplicate(&self) -> ConCommand {
        ConCommand {
            name: self.name.clone(),
            help: self.help.clone(),
            flags: self.flags,
            callback: self.callback.clone(),
        }
    }
}

/// Lookup table of every ConVar and ConCommand in the process.
pub struct CvarSystem {
    cvars: HashMap<String, ConVar>,
    commands: HashMap<String, ConCommand>,
    /// Ordered names, so `list_convars` output is stable.
    order: Vec<String>,
}

impl Default for CvarSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl CvarSystem {
    pub fn new() -> Self {
        Self {
            cvars: HashMap::new(),
            commands: HashMap::new(),
            order: Vec::new(),
        }
    }

    /// Register a cvar. An existing registration with the same name is replaced,
    /// matching how Source warns but overwrites duplicates.
    pub fn register(&mut self, cvar: ConVar) -> &str {
        let name = cvar.name().to_string();
        if self.cvars.insert(name.clone(), cvar).is_some() {
            crate::core::log::warning(&format!("cvar \"{name}\" registered twice"));
        } else {
            self.order.push(name.clone());
        }
        &self.cvars.get(&name).unwrap().name
    }

    /// Register a command. Duplicate names overwrite the previous callback.
    pub fn register_command(&mut self, cmd: ConCommand) -> &str {
        let name = cmd.name().to_string();
        if self.commands.insert(name.clone(), cmd).is_some() {
            crate::core::log::warning(&format!("command \"{name}\" registered twice"));
        } else if !self.order.contains(&name) {
            self.order.push(name.clone());
        }
        // Re-borrow so callers get a reference tied to the system lifetime.
        self.commands.get_key_value(&name).unwrap().0
    }

    pub fn find(&self, name: &str) -> Option<&ConVar> {
        self.cvars.get(&name.to_ascii_lowercase())
    }

    pub fn find_mut(&mut self, name: &str) -> Option<&mut ConVar> {
        self.cvars.get_mut(&name.to_ascii_lowercase())
    }

    pub fn find_command(&self, name: &str) -> Option<&ConCommand> {
        self.commands.get(&name.to_ascii_lowercase())
    }

    pub fn get_f32(&self, name: &str) -> f32 {
        self.find(name).map(|c| c.f32()).unwrap_or(0.0)
    }

    pub fn get_bool(&self, name: &str) -> bool {
        self.find(name).map(|c| c.bool()).unwrap_or(false)
    }

    /// Current value as text, for cvars that are not numeric.
    pub fn get_string(&self, name: &str) -> Option<String> {
        self.find(name).map(|c| c.string().to_string())
    }

    /// Execute a console line: either a `name value` cvar assignment or a command.
    /// Returns true if anything handled the line.
    pub fn execute(&mut self, line: &str) -> bool {
        let line = line.trim();
        if line.is_empty() || line.starts_with("//") || line.starts_with('#') {
            return false;
        }

        let (name, args) = match line.split_once(char::is_whitespace) {
            Some((n, a)) => (n.trim(), a.trim()),
            None => (line, ""),
        };
        let name = name.to_ascii_lowercase();

// The callback gets `&mut self` so a command can change cvars. Holding a borrow
        // into `self.commands` across that call is impossible, and removing the
        // entry would hide it from commands that list commands, such as `help`.
        // What is borrowed instead is the command itself, which is cloned out of
        // the map for the call and dropped afterwards; commands are small.
        if let Some(cmd) = self.commands.get(&name).map(|c| c.duplicate()) {
            cmd.dispatch(self, args);
            return true;
        }

        if let Some(cvar) = self.cvars.get_mut(&name) {
            if args.is_empty() {
                crate::core::log::info(&format!(
                    "\"{}\" = \"{}\" (default \"{}\")",
                    cvar.name(),
                    cvar.string(),
                    cvar.default_string()
                ));
            } else if !cvar.try_set(args) {
                crate::core::log::warning(&format!("\"{}\" is read-only", cvar.name()));
            }
            return true;
        }

        crate::core::log::warning(&format!("Unknown command \"{name}\""));
        false
    }

    /// Reset every cvar marked CHEAT, done on map load.
    pub fn reset_cheat_cvars(&mut self) {
        for cvar in self.cvars.values_mut() {
            if cvar.flags().contains(CVarFlags::CHEAT) {
                cvar.reset();
            }
        }
    }

    pub fn names(&self) -> &[String] {
        &self.order
    }

    /// Every registered command name, sorted, for `help` and tab completion.
    pub fn command_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.commands.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// Cvar and command names together, sorted. This is what the console
    /// completes against, since a player cannot tell the two apart by name.
    pub fn all_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.cvars.keys().map(String::as_str).collect();
        names.extend(self.commands.keys().map(String::as_str));
        names.sort_unstable();
        names
    }

    /// Names starting with `prefix`, sorted.
    pub fn matching_names(&self, prefix: &str) -> Vec<&str> {
        let prefix = prefix.to_ascii_lowercase();
        self.all_names()
            .into_iter()
            .filter(|name| name.starts_with(&prefix))
            .collect()
    }

    /// Help text for a cvar or command, if the name is known.
    pub fn help_for(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.commands
            .get(&name)
            .map(|c| c.help())
            .or_else(|| self.cvars.get(&name).map(|c| c.help()))
    }

    /// Drop every registration. Only used by tests that need a clean table.
    pub fn clear(&mut self) {
        self.cvars.clear();
        self.commands.clear();
        self.order.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = &ConVar> {
        self.cvars.values()
    }
}

static CVARS: OnceLock<Mutex<CvarSystem>> = OnceLock::new();

/// Process-wide cvar system.
pub fn cvars() -> &'static Mutex<CvarSystem> {
    CVARS.get_or_init(|| Mutex::new(CvarSystem::new()))
}

/// Register a cvar in the global system.
pub fn register_cvar(cvar: ConVar) {
    let mut sys = cvars().lock().unwrap();
    sys.register(cvar);
}

/// Register a cvar from a name/default pair with no special flags.
pub fn cvar(name: &str, default_value: &str, help: &str) {
    register_cvar(ConVar::new(name, default_value, CVarFlags::NONE, help));
}

/// Register a console command in the global system.
///
/// The callback runs while the global lock is held, so it is given the system to
/// read from rather than reaching back through these free functions.
pub fn register_command<F>(name: &str, help: &str, flags: CVarFlags, callback: F)
where
    F: Fn(&mut CvarSystem, &str) + Send + Sync + 'static,
{
    let mut sys = cvars().lock().unwrap();
    sys.register_command(ConCommand::new(name, help, flags, callback));
}

/// Read a float cvar from the global system.
pub fn cvar_f32(name: &str) -> f32 {
    cvars().lock().unwrap().get_f32(name)
}

/// Read a bool cvar from the global system.
pub fn cvar_bool(name: &str) -> bool {
    cvars().lock().unwrap().get_bool(name)
}

/// Read a cvar's text value from the global system.
pub fn cvar_string(name: &str) -> Option<String> {
    cvars().lock().unwrap().get_string(name)
}

/// Write a cvar in the global system, ignoring read-only violations.
pub fn set_cvar(name: &str, value: &str) -> bool {
    let mut sys = cvars().lock().unwrap();
    match sys.find_mut(name) {
        Some(c) => c.try_set(value),
        None => false,
    }
}

/// Execute a console line: either a `name value` cvar assignment or a command.
///
/// The callback runs while the global lock is held, so a command must not call
/// back into this module's free functions; it would deadlock. The
/// [`CvarSystem`] methods on the borrowed `self` are re-entrant instead, because
/// they only need the lock the caller already has.
pub fn execute(line: &str) -> bool {
    cvars().lock().unwrap().execute(line)
}

/// Every cvar and command name, sorted.
///
/// Takes the global lock, so it must not be called from inside a command callback.
pub fn all_names() -> Vec<String> {
    cvars()
        .lock()
        .unwrap()
        .all_names()
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Names starting with `prefix`, sorted. Backs console tab completion.
///
/// Takes the global lock, so it must not be called from inside a command callback
/// while a command is running.
pub fn matching_names(prefix: &str) -> Vec<String> {
    cvars()
        .lock()
        .unwrap()
        .matching_names(prefix)
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Help text for a cvar or command.
///
/// Takes the global lock, so it must not be called from inside a command callback
/// while a command is running.
pub fn help_for(name: &str) -> Option<String> {
    cvars()
        .lock()
        .unwrap()
        .help_for(name)
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_and_read_floats() {
        let mut sys = CvarSystem::new();
        sys.register(ConVar::new("sv_gravity", "800", CVarFlags::REPLICATED, ""));
        sys.execute("sv_gravity 980");
        assert_eq!(sys.get_f32("sv_gravity"), 980.0);
    }

    #[test]
    fn readonly_cvar_rejects_writes() {
        let mut sys = CvarSystem::new();
        sys.register(ConVar::new("sv_profile", "1", CVarFlags::READONLY, ""));
        sys.execute("sv_profile 2");
        assert_eq!(sys.get_f32("sv_profile"), 1.0);
    }

    #[test]
    fn commands_dispatch_with_args() {
        use std::sync::atomic::{AtomicU32, Ordering};
        static SEEN: AtomicU32 = AtomicU32::new(0);
        let mut sys = CvarSystem::new();
        sys.register_command(ConCommand::new(
            "echo_test",
            "",
            CVarFlags::NONE,
            |_, args| {
                let n: u32 = args.parse().unwrap_or(0);
                SEEN.store(n, Ordering::SeqCst);
            },
        ));
        sys.execute("echo_test 42");
        assert_eq!(SEEN.load(Ordering::SeqCst), 42);
    }

    #[test]
    fn cheat_cvars_reset() {
        let mut sys = CvarSystem::new();
        sys.register(ConVar::new("sv_cheat", "0", CVarFlags::CHEAT, ""));
        sys.execute("sv_cheat 1");
        sys.reset_cheat_cvars();
        assert_eq!(sys.get_f32("sv_cheat"), 0.0);
    }

    #[test]
    fn unknown_line_is_ignored() {
        let mut sys = CvarSystem::new();
        assert!(!sys.execute("nonexistent_command_xyz 1"));
    }
}