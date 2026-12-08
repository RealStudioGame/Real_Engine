//! Direct3D 11 rendering: device, shaders, and the brush pipeline.
//!
//! The split follows Source: `geometry` decides what to draw and is pure Rust,
//! while this module owns the GPU objects.

pub mod bloom;
pub mod brdf;
pub mod capture;
pub mod console_view;
pub mod font;
pub mod fxaa;
pub mod geometry;
pub mod hud;
pub mod light;
pub mod lightgrid;
pub mod renderer;
pub mod shader;
pub mod shadow;
pub mod texture;
pub mod vmt;
pub mod vpk;
pub mod vtf;

pub use capture::FrameStats;
pub use console_view::ConsoleView;
pub use font::{GLYPH_HEIGHT, GLYPH_WIDTH};
pub use geometry::{
    build_brush_mesh, build_map_mesh, build_surface_mesh, build_world_mesh, material_color, Camera,
    Face, Frustum, Mesh, Vertex, MATERIAL_COLORS, TEXTURE_TILE_UNITS,
};
pub use hud::{palette, Color, Rect, TextBatch};
pub use light::{Light, LightSet, MAX_LIGHTS};
pub use lightgrid::{pack_frame, LIGHTS_PER_CELL};
pub use renderer::{RenderDevice, RenderStats, Renderer, Weather};
pub use shader::{compile_shader, ShaderError, ShaderTarget, PIXEL_SHADER, VERTEX_SHADER};
pub use shadow::{BIAS, MAP_SIZE, RADIUS};
pub use texture::{MaterialMaps, TEXTURE_SIZE};
pub use vmt::Vmt;
pub use vtf::Image;
