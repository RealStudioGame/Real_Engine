//! Interface registry, the analogue of Source's `CreateInterface`.
//!
//! Each subsystem exposes a versioned interface name (for example
//! `"EngineInterface007"`). The launcher and the game DLL resolve those names to
//! `Arc<dyn Any + Send + Sync>` handles, which keeps the registry usable from both
//! Rust and raw DLL boundaries.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// A registry slot holding a typed interface instance.
#[derive(Clone)]
struct Entry {
    version: String,
    type_id: TypeId,
    instance: Arc<dyn Any + Send + Sync>,
}

#[derive(Default)]
struct Registry {
    entries: HashMap<String, Entry>,
}

static REGISTRY: OnceLock<Mutex<Registry>> = OnceLock::new();

fn registry() -> &'static Mutex<Registry> {
    REGISTRY.get_or_init(|| Mutex::new(Registry::default()))
}

/// Publish `instance` under `name`. Re-registering the same name replaces the
/// previous entry, which matches Source's behaviour for a single module owning a
/// given interface.
pub fn register<T: Any + Send + Sync>(name: &str, version: &str, instance: T) {
    let mut reg = registry().lock().unwrap();
    reg.entries.insert(
        name.to_ascii_lowercase(),
        Entry {
            version: version.to_string(),
            type_id: TypeId::of::<T>(),
            instance: Arc::new(instance) as Arc<dyn Any + Send + Sync>,
        },
    );
}

/// Resolve an interface by name, downcasting to `T`.
///
/// Returns `None` when the name is unknown or the stored interface has a different
/// concrete type, which is exactly the failure a mismatched interface version
/// produces in Source.
pub fn create_interface<T: Any + Send + Sync>(name: &str) -> Option<Arc<T>> {
    let reg = registry().lock().unwrap();
    let entry = reg.entries.get(&name.to_ascii_lowercase())?;
    if entry.type_id != TypeId::of::<T>() {
        return None;
    }
    // `Arc::downcast` does the fat-pointer to thin-pointer conversion the right
    // way round: it asks the vtable whether the concrete type is `T` and only
    // then rebuilds the `Arc`, so no vtable is ever discarded.
    entry.instance.clone().downcast::<T>().ok()
}

/// Version string registered for `name`, if present.
pub fn interface_version(name: &str) -> Option<String> {
    let reg = registry().lock().unwrap();
    reg.entries
        .get(&name.to_ascii_lowercase())
        .map(|e| e.version.clone())
}

/// Every registered interface name, sorted.
pub fn registered() -> Vec<String> {
    let reg = registry().lock().unwrap();
    let mut names: Vec<String> = reg.entries.keys().cloned().collect();
    names.sort();
    names
}

/// Remove every registration. Callers that reset the engine between runs (a
/// dedicated-server shutdown, or a test binary) use this; individual tests should
/// register under their own name instead so they cannot race each other.
pub fn clear() {
    registry().lock().unwrap().entries.clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq)]
    struct Widget(u32);

    #[derive(Debug, PartialEq)]
    struct Other(u32);

    // The registry is process global, so each test uses its own interface name
    // instead of clearing the table, which would race the other tests.

    #[test]
    fn register_and_resolve() {
        register("TestResolveWidget001", "1", Widget(7));
        let w = create_interface::<Widget>("testresolvewidget001").expect("registered");
        assert_eq!(*w, Widget(7));
        assert_eq!(
            interface_version("TestResolveWidget001").as_deref(),
            Some("1")
        );
    }

    #[test]
    fn wrong_type_resolves_to_none() {
        register("TestWrongTypeWidget001", "1", Widget(1));
        assert!(create_interface::<Other>("TestWrongTypeWidget001").is_none());
    }

    #[test]
    fn unknown_name_resolves_to_none() {
        assert!(create_interface::<Widget>("Missing").is_none());
    }

    #[test]
    fn re_registering_replaces_the_entry() {
        register("TestReplaceWidget001", "1", Widget(1));
        register("TestReplaceWidget001", "2", Widget(2));
        let w = create_interface::<Widget>("TestReplaceWidget001").expect("registered");
        assert_eq!(*w, Widget(2));
        assert_eq!(
            interface_version("TestReplaceWidget001").as_deref(),
            Some("2")
        );
        assert!(registered().iter().any(|n| n == "testreplacewidget001"));
    }
}
