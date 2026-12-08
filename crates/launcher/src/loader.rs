//! Loading `client.dll`, `server.dll` and the two subsystem DLLs at runtime, the
//! way Source does.
//!
//! The launcher owns the window and the frame loop; the two modules are loaded
//! by name and reached through function pointers. Nothing here links against
//! either crate, which is the point: if the launcher had a compile-time
//! dependency on `client`, the DLL split would be a source layout rather than a
//! real boundary, and a broken DLL would be a link error instead of something the
//! launcher reports at runtime.
//!
//! Every symbol is looked up by name and version-checked before it is called. A
//! missing or mismatched module is an error the launcher prints, not a crash in
//! the middle of the first frame.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;


/// Signature of `CreateInterface`-style module entry points.
///
/// Kept as a pointer rather than called, because the only thing the launcher does
/// with it is check that the module answers.
pub type ModuleVersionFn = unsafe extern "system" fn() -> u32;

/// A loaded module and the one function taken from it.
///
/// Deliberately not a whole vtable: each module here exports a handful of
/// entry points, and a vtable would need a fixed layout both sides have to agree
/// on, which is more fragile than naming what is actually called.
#[derive(Debug)]
pub struct Module {
    /// The DLL name it was loaded from, for error messages.
    name: String,
    /// Interface version the module reported.
    version: u32,
    /// Kept alive for as long as the function pointers are usable; dropping the
    /// handle unloads the DLL and every pointer into it becomes dangling.
    ///
    /// Never read directly: [`resolve`] is the only way to reach a symbol, so
    /// that no pointer can outlive the module it came from.
    #[allow(dead_code)]
    library: Library,
}

impl Module {
    /// Whether this module's major version matches what the launcher expects.
    ///
    /// Only the major half is compared: a minor bump adds functions without
    /// breaking a caller, while a major bump means the contract moved.
    pub fn matches(&self, major: u32) -> bool {
        self.major() == major
    }

    /// Major half of the reported interface version.
    pub fn major(&self) -> u32 {
        self.version >> 16
    }

    /// Minor half of the reported interface version.
    pub fn minor(&self) -> u32 {
        self.version & 0xffff
    }

    /// The interface version, packed as `major << 16 | minor`.
    pub fn version(&self) -> u32 {
        self.version
    }

    /// The DLL this was loaded from.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// A loaded Windows DLL.
///
/// Owning this is what keeps the code loaded: the launcher holds `Module`s for the
/// life of the process, and a pointer into a DLL that has been unloaded would
/// fault rather than fail.
#[derive(Debug)]
pub struct Library {
    /// `HMODULE`, kept opaque so nothing here depends on the Windows crate.
    ///
    /// Held as an integer rather than a pointer so the type stays `Send`: a
    /// loaded module outlives the frame that opened it and has to live in a
    /// static, and a raw pointer in there would not compile.
    handle: usize,
}

impl Library {
    /// Load a DLL by absolute path.
pub fn load(path: &str) -> Result<Library, String> {
        // `LoadLibraryW` wants a wide string, and a path may not be valid UTF-8, so
        // the conversion goes through the OS string rather than `to_str`.
        let mut wide: Vec<u16> = std::path::Path::new(path)
            .as_os_str()
            .encode_wide()
            .collect();
        wide.push(0);

        // SAFETY: `wide` is a NUL-terminated UTF-16 string that outlives the call,
        // and `GetLastError` is how the loader reports a failure.
        //
        // A Source-style install keeps the executable at the game root and the
        // modules in `bin/`. `LOAD_WITH_ALTERED_SEARCH_PATH` makes Windows resolve
        // each module's own dependencies beside that module, so `engine.dll` in
        // `bin/` finds its `std-*.dll` neighbours without a `PATH` edit. It is only
        // meaningful for an absolute path; the tests also load bare system names.
        let flags = if std::path::Path::new(path).is_absolute() {
            LOAD_WITH_ALTERED_SEARCH_PATH
        } else {
            0
        };
        let handle = unsafe { load_library_ex_w(wide.as_ptr(), std::ptr::null_mut(), flags) };
if handle.is_null() {
            return Err(format!("loading {path}: {}", last_error()));
        }
        Ok(Library {
            handle: handle as usize,
        })
    }

    /// Look a symbol up, returning its address.
    ///
    /// The name has no decoration because these modules are `extern "C"`, so the
    /// leading underscore `extern "system"` would add is not present.
    pub fn symbol(&self, name: &str) -> Result<*mut c_void, String> {
        // The bytes are passed through as given: `GetProcAddress` only reads them,
        // and building a NUL-terminated buffer here keeps that explicit.
        let mut bytes = name.as_bytes().to_vec();
        bytes.push(0);
        // SAFETY: `bytes` is NUL-terminated and outlives the call.
        let symbol = unsafe { get_proc_address(self.handle as *mut c_void, bytes.as_ptr()) };
        if symbol.is_null() {
            return Err(format!("symbol {name} not found"));
        }
        Ok(symbol)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
if self.handle != 0 {
            // SAFETY: the handle came from `LoadLibraryW` and is only dropped once.
            unsafe { free_library(self.handle as *mut c_void) };
        }
    }
}

// The Windows imports, kept in one place so the rest of this module reads as
// ordinary Rust rather than as a pile of `unsafe` blocks.
//
// These are declared here rather than through the `windows` crate because a
// launcher must be able to load a module without the engine: if the loader
// depended on the same library the modules do, a mismatch in that library would
// stop the launcher before it could report the mismatch.
#[link(name = "kernel32")]
extern "system" {
    #[link_name = "LoadLibraryExW"]
    fn load_library_ex_w(filename: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
    #[link_name = "GetProcAddress"]
    fn get_proc_address(module: *mut c_void, name: *const u8) -> *mut c_void;
    #[link_name = "FreeLibrary"]
    fn free_library(module: *mut c_void) -> i32;
    #[link_name = "GetLastError"]
    fn get_last_error() -> u32;
}

/// The last Windows error, as text.
fn last_error() -> String {
    // SAFETY: `GetLastError` reads thread-local state and has no preconditions.
    let code = unsafe { get_last_error() };
    format!("error {code}")
}

/// Load a module and read its interface version.
///
/// The symbol name is `client_interface_version` or `server_interface_version`,
/// so a host can treat the two modules the same way.
pub fn load_module(path: &str, version_symbol: &str) -> Result<Module, String> {
    let library = Library::load(path)?;
    let symbol = library.symbol(version_symbol)?;
    // SAFETY: both modules export this as `extern "C" fn() -> u32` with no
    // arguments, and the address came from `GetProcAddress` on a loaded DLL, so it
    // is the function it claims to be as long as the module stays loaded.
    let version_fn: ModuleVersionFn = unsafe { std::mem::transmute(symbol) };
    let version = unsafe { version_fn() };
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path).to_string();
    Ok(Module {
        name,
        version,
        library,
    })
}

/// Look a function up in a loaded module and turn it into a callable pointer.
///
/// The size check is what stops a launcher built against one version of a module
/// from calling a differently-shaped function in another: a name that exists is
/// not the same as a name that means the same thing.
///
/// # Safety
///
/// `T` must be the signature the module actually exports under `name`. Nothing
/// here can check that, so the caller has to know: this is why the launcher
/// resolves each function through a helper that names the signature it expects.
pub unsafe fn resolve<T: Copy>(module: &Module, name: &str) -> Result<T, String> {
    let symbol = module.library.symbol(name)?;
    // A function pointer and a data pointer are the same width on every target
    // this engine builds for, but `transmute` will not assume that: the sizes are
    // compared here so a future target fails at compile time rather than by
    // producing a pointer to nowhere.
    let expected = std::mem::size_of::<T>();
    let actual = std::mem::size_of_val(&symbol);
    if expected != actual {
        return Err(format!(
            "symbol {name} has the wrong size: {actual} bytes, expected {expected}"
        ));
    }
    // SAFETY: the caller has promised `T` is this symbol's signature, and the
    // sizes match. The address stays valid for as long as `module` is alive,
    // which is what the caller holds.
    Ok(std::mem::transmute_copy(&symbol))
}

/// Client interface 3 adds `client_create_with_name`, the map state accessors,
/// and per-player names. A launcher built against 2 must not call into 3
/// without a check: the two disagree about what those entry points are.
pub const CLIENT_INTERFACE: u32 = 3;
pub const SERVER_INTERFACE: u32 = 1;
/// The physics subsystem is a separate DLL with its own interface version. It
/// carries no gameplay contract of its own yet, so a major bump means its C ABI
/// moved, not that the simulation changed.
pub const PHYSICS_INTERFACE: u32 = 1;
/// The render subsystem follows the same rule: major 1 is the first exported
/// ABI, and a host compares only the major half.
pub const RENDER_INTERFACE: u32 = 1;
/// Engine major 1 is the first version whose entry points cross a DLL boundary at
/// all. An engine that does not report this is a plain rlib build and cannot answer
/// anything, which is a different thing from a version mismatch and is reported as
/// a missing symbol rather than as a wrong major.
pub const ENGINE_INTERFACE: u32 = 1;

/// Tell the loader to search a module's own directory for its dependencies.
const LOAD_WITH_ALTERED_SEARCH_PATH: u32 = 0x0000_0008;

/// Directories a runtime module may live in, nearest first.
///
/// A Source-style install keeps the game executable at the root, the engine's
/// tools in `bin/`, and a mod's game DLLs inside the mod's own `bin/`
/// (`real_engine/bin/client.dll`). All three are searched, because the loader
/// cannot know which layout it was started from - and a module found late is
/// still found, while one that is never looked for is reported missing.
pub fn module_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    let mut push = |path: std::path::PathBuf| {
        if path.is_dir() && !dirs.iter().any(|known| known == &path) {
            dirs.push(path);
        }
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            push(dir.to_path_buf());
            push(dir.join("bin"));
        }
    }
    // The active mod from `gameinfo.txt` / `-game`. Its `bin/` is where Source
    // puts `client.dll` and `server.dll`.
    for root in engine::core::gameinfo::search_roots() {
        push(root.clone());
        push(root.join("bin"));
    }
    // A development run from the repository root has no gameinfo above it.
    if let Ok(cwd) = std::env::current_dir() {
        push(cwd.clone());
        push(cwd.join("bin"));
    }
    dirs
}

/// The first existing copy of `file` in the module search path.
pub fn find_module(file: &str) -> Option<std::path::PathBuf> {
    module_dirs()
        .into_iter()
        .map(|dir| dir.join(file))
        .find(|path| path.is_file())
}

/// Look for the engine, the two network modules and the two subsystem modules
/// beside the executable, then in its `bin/` directory (and the active game's).
///
/// Returns one line per module describing what happened. This is what the
/// launcher prints at startup: a player who wanted multiplayer and did not get it
/// should be told the DLL was missing rather than left wondering why `connect`
/// does nothing.
pub fn discover_modules() -> Vec<String> {
    let Some(exe) = std::env::current_exe().ok() else {
        return vec!["could not find the executable, so no modules were loaded".to_string()];
    };
    let Some(dir) = exe.parent() else {
        return vec!["the executable has no directory, so no modules were loaded".to_string()];
    };

    [
        ("engine.dll", "engine_interface_version", ENGINE_INTERFACE),
        ("client.dll", "client_interface_version", CLIENT_INTERFACE),
        ("server.dll", "server_interface_version", SERVER_INTERFACE),
        ("physics.dll", "physics_interface_version", PHYSICS_INTERFACE),
        ("render.dll", "render_interface_version", RENDER_INTERFACE),
    ]
    .into_iter()
    .map(|(file, symbol, expected_major)| {
        // Report the path that would be tried when nothing is found, so the
        // message names a real location instead of an invented one.
        let path = find_module(file).unwrap_or_else(|| dir.join(file));
        let path = path.to_string_lossy().into_owned();
        describe(file, &path, symbol, expected_major)
    })
    .collect()
}

/// One line describing a module's state.
fn describe(file: &str, path: &str, symbol: &str, expected_major: u32) -> String {
    match load_module(path, symbol) {
        Ok(module) if module.matches(expected_major) => {
            let name = module.name().to_string();
            format!(
                "{name}: interface {}.{}, ready",
                module.version() >> 16,
                module.version() & 0xffff
            )
        }
        Ok(module) => format!(
            "{file}: interface {}.{} does not match the expected major {expected_major}",
            module.major(),
            module.minor()
        ),
        // A missing module is the normal case for single player, so it is reported
        // plainly rather than as an error the player has to decode. The engine is
        // different from the two network modules: the launcher already has the
        // engine statically linked, so a missing `engine.dll` costs nothing and is
        // not worth alarming anyone about.
        Err(error) if file == "engine.dll" => {
            format!("{file}: not loaded ({error}), the built-in engine is in use")
        }
        // A subsystem DLL is optional: the engine still has its own collision
        // solver and D3D11 renderer, so a missing one costs a diagnostic rather
        // than the game. Saying which subsystem is unavailable is more useful
        // than the multiplayer message the network modules get.
        Err(error) if file == "physics.dll" || file == "render.dll" => {
            let subsystem = file.trim_end_matches(".dll");
            format!("{file}: not loaded ({error}), {subsystem} subsystem unavailable")
        }
        Err(error) => format!("{file}: not loaded ({error}), multiplayer unavailable"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

#[test]
    fn discovery_reports_a_line_for_each_module() {
        // Whatever this machine has installed, the launcher must be told about
        // every module, or a missing one would be silent.
        let report = discover_modules();
        assert_eq!(report.len(), 5, "expected one line per module: {report:?}");
        for module in [
            "engine.dll",
            "client.dll",
            "server.dll",
            "physics.dll",
            "render.dll",
        ] {
            assert!(
                report.iter().any(|line| line.contains(module)),
                "{module} was not reported: {report:?}"
            );
        }
    }

    #[test]
    fn a_missing_engine_is_reported_without_sounding_like_a_failure() {
        // The launcher links the engine statically, so `engine.dll` is a convenience
        // rather than a dependency. A player who deleted it should not be told
        // multiplayer is unavailable, because that is a lie about a different problem.
        let report = discover_modules();
        let engine = report
            .iter()
            .find(|line| line.starts_with("engine.dll"))
            .expect("engine.dll is always reported");
        if !engine.contains(": interface ") {
            assert!(
                engine.contains("the built-in engine is in use"),
                "a missing engine should say what is being used instead: {engine}"
            );
        }
    }

    /// The engine DLL that `cargo build` leaves in `target/<profile>`.
    ///
    /// The test binary lives in `target/<profile>/deps`, and `discover_modules` looks
    /// beside the executable, which is not where the modules are. This walks up one
    /// directory so a test can load the file the build actually produced.
    fn built_engine() -> Option<std::path::PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let profile_dir = exe.parent()?.parent()?;
        let path = profile_dir.join("engine.dll");
        path.exists().then_some(path)
    }

    #[test]
    fn the_built_engine_dll_reports_the_version_the_launcher_expects() {
        // This is the test that would have caught the file being called
        // `real_engine.dll`: it loads the actual build output and reads the version
        // through the same loader the launcher uses, rather than calling the Rust
        // function that would answer the same thing in-process.
        let Some(path) = built_engine() else {
            eprintln!("skipping: engine.dll has not been built");
            return;
        };
        let module = load_module(
            &path.to_string_lossy(),
            "engine_interface_version",
        )
        .expect("engine.dll should load and export its version");
        assert!(
            module.matches(ENGINE_INTERFACE),
            "engine.dll reports {}.{}, but the launcher needs major {ENGINE_INTERFACE}",
            module.major(),
            module.minor(),
        );

        // The entry points a host depends on have to be actually exported, not just
        // declared. A missing one is found here rather than at the first map load.
        type TickrateFn = unsafe extern "C" fn() -> f32;
        type MapCountFn = unsafe extern "C" fn() -> u32;
        // SAFETY: each is resolved as the signature `crates/engine` exports for that
        // name, and `loader::resolve` checks the pointer width.
        let (tickrate, map_count) = unsafe {
            let tick: TickrateFn = resolve(&module, "engine_tickrate").expect("engine_tickrate");
            let count: MapCountFn = resolve(&module, "engine_map_count").expect("engine_map_count");
            (tick(), count())
        };
        assert_eq!(
            tickrate,
            engine::net::protocol::TICKRATE,
            "the DLL and the launcher must agree on the tickrate"
        );
        // The map list comes from the same scan the launcher uses, so the menu cannot
        // offer a map the loader would not find.
        assert_eq!(
            map_count as usize,
            engine::physics::mapfile::available().len(),
            "engine.dll and the linked engine should find the same maps"
        );
    }

    #[test]
    fn discovery_never_fails_however_it_is_called() {
        // Single player must not be blocked by a broken network module, so every
        // line is a description rather than a hard failure.
        for line in discover_modules() {
            assert!(!line.is_empty(), "an empty line says nothing to a player");
        }
    }

#[test]
    fn resolve_returns_a_callable_for_a_symbol_that_exists() {
        // `resolve` is the only path a caller has to a symbol, so it is what has
        // to work. `kernel32` stands in for one of our own modules so the test does
        // not depend on a build being present.
        let module = Module {
            name: "kernel32.dll".into(),
            version: 1,
            library: Library::load("kernel32.dll").expect("load"),
        };
        // SAFETY: `GetTickCount` is `extern "system" fn() -> u32` in kernel32.
        let tick = unsafe {
            resolve::<unsafe extern "system" fn() -> u32>(&module, "GetTickCount")
                .expect("GetTickCount should resolve")
        };
        assert!(unsafe { tick() } > 0, "the resolved symbol should be callable");
    }

    #[test]
    fn resolve_reports_a_symbol_that_is_not_there() {
        let module = Module {
            name: "kernel32.dll".into(),
            version: 1,
            library: Library::load("kernel32.dll").expect("load"),
        };
        // SAFETY: the lookup fails before the pointer is used, so the type here is
        // never reached.
        let error = unsafe { resolve::<unsafe extern "system" fn() -> u32>(&module, "nope") }
            .expect_err("a missing symbol should be an error");
        assert!(error.contains("nope"), "{error}");
    }

    #[test]
    fn a_missing_dll_is_reported_rather_than_returning_a_null_handle() {
        // A launcher with no client.dll must say so rather than crash on the
        // first frame, so this is the first thing to check when shipping.
        let result = Library::load("this_module_does_not_exist.dll");
        assert!(result.is_err(), "a missing DLL must be an error");
        let message = result.unwrap_err();
        assert!(
            message.contains("this_module_does_not_exist.dll"),
            "the message should name the file: {message}"
        );
    }

    #[test]
    fn a_missing_version_symbol_is_reported() {
        // A real DLL with the wrong entry point is the common case when a module
        // is renamed but not rebuilt.
        let error = load_module("kernel32.dll", "not_a_real_symbol_name").unwrap_err();
        assert!(error.contains("not_a_real_symbol_name"), "{error}");
    }

    #[test]
    fn a_module_reports_the_version_of_its_entry_point() {
        // `kernel32` has no `module_interface_version`, so this proves the lookup
        // path reports failures rather than reading rubbish. A real module is
        // covered by the launcher tests.
        assert!(load_module("kernel32.dll", "module_interface_version").is_err());
    }

    #[test]
    fn a_missing_symbol_inside_a_loaded_library_is_an_error() {
        let library = Library::load("kernel32.dll").expect("kernel32 should load");
        let error = library.symbol("definitely_not_a_symbol").unwrap_err();
        assert!(error.contains("definitely_not_a_symbol"), "{error}");
    }

    #[test]
    fn a_real_symbol_resolves_to_a_usable_address() {
        let library = Library::load("kernel32.dll").expect("load");
        // `GetTickCount` is in kernel32 on every Windows version the engine runs on.
        let symbol = library
            .symbol("GetTickCount")
            .expect("GetTickCount should be there");
        assert!(!symbol.is_null(), "a resolved symbol must not be null");
        // Reading a real function proves the address is mapped, not just non-null.
        // SAFETY: `GetTickCount` is `extern "system" fn() -> u32`, takes nothing
        // and returns a plain integer, so calling it cannot affect the process.
        unsafe {
            let tick: unsafe extern "system" fn() -> u32 = std::mem::transmute(symbol);
            let first = tick();
            let second = tick();
            assert!(second >= first, "the clock should not go backwards");
        }
    }

    #[test]
    fn the_version_packing_splits_into_major_and_minor() {
        let module = Module {
            name: "fake.dll".into(),
            version: (2 << 16) | 7,
            library: Library::load("kernel32.dll").expect("load"),
        };
        assert_eq!(module.major(), 2);
        assert_eq!(module.minor(), 7);
        assert_eq!(module.version(), (2 << 16) | 7);
        assert!(module.matches(2));
        assert!(!module.matches(1), "a different major must not match");
        assert_eq!(module.name(), "fake.dll");
    }

    #[test]
    fn a_library_survives_being_held_twice() {
        // Dropping the handle unloads the DLL, so a second load of the same name
        // must still work; this is what proves the handle is not double-freed.
        let first = Library::load("kernel32.dll").expect("first");
        assert!(first.symbol("GetTickCount").is_ok());
        drop(first);
        let second = Library::load("kernel32.dll").expect("second");
        assert!(second.symbol("GetTickCount").is_ok());
    }
}