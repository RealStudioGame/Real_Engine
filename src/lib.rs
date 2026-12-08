//! Real Engine - a Source-engine-style 3D engine written in Rust on DirectX 11.
//!
//! Module layout mirrors Valve's Source engine:
//!
//! | Source         | Real Engine                      |
//! |----------------|----------------------------------|
//! | `engine.dll`   | this crate, built as a `dylib`   |
//! | `client.dll`   | `client`                         |
//! | `server.dll`   | `server`                         |
//! | launcher       | `crates/launcher`                |
//! | `tier0`        | `core`                           |
//! | `mathlib`      | `math`                           |
//! | `vstdlib`      | `platform`                       |
//! | `hw`/`material`| `render`                         |

pub mod core;
pub mod editor;
pub mod engine_abi;
pub mod entity;
pub mod loading;
pub mod math;
pub mod net;
pub mod npc;
pub mod physics;
pub mod platform;
pub mod render;
pub mod sandbox;
pub mod weapon;

pub use core::{Console, DevLevel, LaunchOptions, LineKind, Settings};
pub use entity::{Entities, State, TriggerEvent};
pub use loading::{LoadStage, MapLoader};
pub use math::{Aabb, Mat4, QAngle, Quat, Vec3};
pub use physics::{CollisionWorld, Contents, Trace};
pub use platform::{FrameEvents, InputState, Key, TickClock, Window};
pub use render::{build_world_mesh, Camera, ConsoleView, Mesh, Renderer, Vertex};
