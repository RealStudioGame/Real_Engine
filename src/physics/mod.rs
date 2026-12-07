//! Physics: collision world, traces and player movement.
//!
//! Layout follows Source's `shared/` physics code:
//!
//! - [`trace`] — `trace_t`, hulls, contents flags
//! - [`brush`] — world brushes and the broad phase
//! - [`collision`] — `CCollisionWorld` / `ClipMoveTo`
//! - [`movement`] — `player_movement.cpp`

pub mod brush;
pub mod bsp;
pub mod bspfile;
pub mod collision;
pub mod map;
pub mod mapfile;
pub mod movement;
pub mod trace;
pub mod vbsp;
pub mod vmf;

pub use brush::{BroadPhase, Brush};
pub use bsp::BspTree;
pub use collision::{sweep_hull, CollisionWorld};
pub use map::{material_index, MapData, MapError, MapLight, MapVertex, MATERIAL_NAMES};
pub use movement::{
    accelerate, air_move, apply_look_delta, friction, player_move, MoveConfig, MoveResult,
    MoveState,
};
pub use trace::{
    blocks_player, blocks_sight, Contents, Hull, Plane, Ray, Trace, CONTENTS_DEBRIS,
    CONTENTS_EMPTY, CONTENTS_GRATE, CONTENTS_LAVA, CONTENTS_MONSTER, CONTENTS_PLAYERCLIP,
    CONTENTS_SLIME, CONTENTS_SOLID, CONTENTS_TRIGGER, CONTENTS_WATER, CONTENTS_WINDOW,
};