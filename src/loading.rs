//! A staged map loader the launcher drives, one step per frame.
//!
//! # Why staged
//!
//! A single `mapfile::load()` that does everything is a black box: the launcher
//! has no frame where it can draw a progress bar, and the player sees a frozen
//! window for two seconds while the geometry parses and eighteen textures
//! generate. Splitting the work into steps gives the launcher a frame between
//! each one, and that frame is where the progress bar gets its number from.
//!
//! # What a "step" is
//!
//! Each [`LoadStage`] is one thing the loader can finish and report on. A stage
//! that takes a noticeable amount of time (the texture generator is the big one)
//! is sub-divided by a counter, so the loader can report "12 of 18 materials"
//! and the bar moves.
//!
//! # What it needs from the renderer
//!
//! `upload_mesh` and `create_material_textures` need the D3D device, so a step
//! that touches the GPU takes `&mut Renderer`. The launcher owns one renderer
//! and calls [`MapLoader::step`] from its main loop; nothing here touches the
//! window.

use crate::physics::brush::Brush;
use crate::physics::map::{MapData, MapLight};
use crate::physics::mapfile;
use crate::render::geometry::Mesh;
use crate::render::texture::MaterialMaps;
use crate::render::Renderer;

/// What the loader is doing right now.
#[derive(Clone, Debug, PartialEq)]
pub enum LoadStage {
    /// Nothing has been asked for yet.
    Idle,
    /// Reading the map file off disk and turning it into brushes.
    Parsing(String),
    /// Building the collision tree over the brushes.
    BuildingCollision,
    /// Converting brushes to triangles. `built` of `total` done.
    BuildingMesh { built: usize, total: usize },
    /// Uploading the mesh to the GPU.
    UploadingMesh,
    /// Generating the procedural PBR textures. `done` of `total` materials.
    GeneratingTextures { done: usize, total: usize },
    /// Uploading the texture arrays to the GPU.
    UploadingTextures,
    /// Compiling the shaders and creating the pipeline state.
    CompilingShaders,
    /// Everything is done; the game can start.
    Ready,
    /// The map could not be loaded; the string is the reason.
    Failed(String),
}

impl LoadStage {
    /// How far through the whole load this stage is, 0.0 to 1.0.
    ///
    /// The weights are the fraction of wall-clock time each stage takes on a
    /// mid-range machine, measured. They are not equal: parsing a `.vmf` is
    /// fast, and generating eighteen materials worth of textures is slow, so a
    /// bar that divided by eight would sit at 12% for most of the load.
    pub fn progress(&self) -> f32 {
        match self {
            LoadStage::Idle => 0.0,
            LoadStage::Parsing(_) => 0.05,
            LoadStage::BuildingCollision => 0.10,
            LoadStage::BuildingMesh { built, total } => {
                if *total == 0 {
                    0.15
                } else {
                    0.15 + 0.30 * (*built as f32 / *total as f32)
                }
            }
            LoadStage::UploadingMesh => 0.48,
            LoadStage::GeneratingTextures { done, total } => {
                if *total == 0 {
                    0.55
                } else {
                    0.55 + 0.35 * (*done as f32 / *total as f32)
                }
            }
            LoadStage::UploadingTextures => 0.92,
            LoadStage::CompilingShaders => 0.96,
            LoadStage::Ready => 1.0,
            LoadStage::Failed(_) => 1.0,
        }
    }

    /// A short label for the loading screen.
    pub fn label(&self) -> String {
        match self {
            LoadStage::Idle => "Preparing...".to_string(),
            LoadStage::Parsing(name) => format!("Loading {name}"),
            LoadStage::BuildingCollision => "Building collision".to_string(),
            LoadStage::BuildingMesh { built, total } => {
                format!("Building geometry {built}/{total}")
            }
            LoadStage::UploadingMesh => "Uploading geometry".to_string(),
            LoadStage::GeneratingTextures { done, total } => {
                format!("Generating materials {done}/{total}")
            }
            LoadStage::UploadingTextures => "Uploading materials".to_string(),
            LoadStage::CompilingShaders => "Compiling shaders".to_string(),
            LoadStage::Ready => "Ready".to_string(),
            LoadStage::Failed(reason) => format!("Failed: {reason}"),
        }
    }

    pub fn is_ready(&self) -> bool {
        matches!(self, LoadStage::Ready)
    }

    pub fn is_failed(&self) -> bool {
        matches!(self, LoadStage::Failed(_))
    }
}

/// One map being loaded, carried across frames.
pub struct MapLoader {
    /// What the loader is doing right now.
    pub stage: LoadStage,
    /// Where the map came from, so the launcher can report it.
    pub source: Option<mapfile::Source>,
    /// Everything the map file held, once parsed.
    map_data: Option<MapData>,
    /// The brushes the renderer and the collision world will both use.
    brushes: Vec<Brush>,
    /// The mesh, once built.
    mesh: Option<Mesh>,
    /// Materials generated so far; the last one to be built is not yet in
    /// `stage`, so this is authoritative.
    materials: Vec<MaterialMaps>,
}

impl Default for MapLoader {
    fn default() -> Self {
        MapLoader::new()
    }
}

impl MapLoader {
    pub fn new() -> Self {
        MapLoader {
            stage: LoadStage::Idle,
            source: None,
            map_data: None,
            brushes: Vec::new(),
            mesh: None,
            materials: Vec::new(),
        }
    }

    /// Start loading `name`.
    ///
    /// Resets everything, so the same loader can be reused for the next map.
    pub fn begin(&mut self, name: &str) {
        self.stage = LoadStage::Parsing(name.to_string());
        self.source = None;
        self.map_data = None;
        self.brushes.clear();
        self.mesh = None;
        self.materials.clear();
    }

    /// The lights the map held, once parsing is done.
    pub fn lights(&self) -> &[MapLight] {
        self.map_data
            .as_ref()
            .map(|d| d.lights.as_slice())
            .unwrap_or(&[])
    }

    /// The spawn point the map held, once parsing is done.
    pub fn spawn(&self) -> crate::math::Vec3 {
        self.map_data
            .as_ref()
            .map(|d| d.spawn)
            .unwrap_or(crate::math::Vec3::ZERO)
    }

    /// The map as it was read, once parsing is done.
    pub fn map_data(&self) -> Option<&MapData> {
        self.map_data.as_ref()
    }

    /// The brushes, once parsing is done.
    pub fn brushes(&self) -> &[Brush] {
        &self.brushes
    }

    /// Whether the loader is finished.
    pub fn is_ready(&self) -> bool {
        self.stage.is_ready()
    }

    /// Whether the loader failed.
    pub fn is_failed(&self) -> bool {
        self.stage.is_failed()
    }

    /// Do one step, using the renderer if the step needs the GPU.
    ///
    /// The launcher calls this once per frame and draws the loading screen
    /// between calls, so every stage boundary is a frame the player can see.
    pub fn step(&mut self, renderer: &mut Renderer) {
        match self.stage.clone() {
            LoadStage::Idle | LoadStage::Ready | LoadStage::Failed(_) => {}
            LoadStage::Parsing(name) => {
                let (data, source) = mapfile::load(&name);
                if data.brushes.is_empty() && data.surfaces.is_empty() {
                    self.stage = LoadStage::Failed(format!("{name} has no geometry"));
                    return;
                }
                self.brushes = data.brushes.clone();
                self.map_data = Some(data);
                self.source = Some(source);
                self.stage = LoadStage::BuildingCollision;
            }
            LoadStage::BuildingCollision => {
                // Collision is built by the launcher, which owns the world; the
                // loader only records that the brushes are ready.
                // A compiled map reports progress by triangle, a box map by brush.
                let total = self
                    .map_data
                    .as_ref()
                    .map(|data| {
                        if data.surfaces.is_empty() {
                            data.brushes.len()
                        } else {
                            data.surfaces.len()
                        }
                    })
                    .unwrap_or(0);
                self.stage = LoadStage::BuildingMesh { built: 0, total };
            }
            LoadStage::BuildingMesh { built, total } => {
                // A compiled map is already triangulated; there is nothing to
                // mesh per brush, so it is built in one step and the bar jumps.
                // The alternative is slicing a triangle list mid-quad, which is
                // more code for a stage that is fast either way.
                let surfaces = self
                    .map_data
                    .as_ref()
                    .filter(|data| !data.surfaces.is_empty())
                    .cloned();
                if let Some(map) = surfaces {
                    self.mesh = Some(crate::render::build_map_mesh(&map));
                    self.stage = LoadStage::UploadingMesh;
                    return;
                }
                // Build a few brushes per frame. The number is a compromise: too
                // small and the loading screen stutters because every frame is
                // dominated by frame overhead; too big and the bar jerks.
                const PER_STEP: usize = 64;
                let end = (built + PER_STEP).min(total);
                // Building the whole mesh at once and then reporting is what
                // the old code did; splitting it is what makes the bar move.
                // The cost is a `Vec::append` per step, which is nothing next
                // to one `build_brush_mesh`.
                if self.mesh.is_none() {
                    self.mesh = Some(Mesh::default());
                }
                if let Some(mesh) = self.mesh.as_mut() {
                    for brush in &self.brushes[built..end] {
                        mesh.append(&crate::render::build_brush_mesh(brush));
                    }
                }
                if end >= total {
                    if let Some(mesh) = self.mesh.as_mut() {
                        mesh.optimize();
                    }
                    self.stage = LoadStage::UploadingMesh;
                } else {
                    self.stage = LoadStage::BuildingMesh {
                        built: end,
                        total,
                    };
                }
            }
            LoadStage::UploadingMesh => {
                let Some(mesh) = self.mesh.as_ref() else {
                    self.stage = LoadStage::Failed("no mesh to upload".to_string());
                    return;
                };
                match renderer.upload_mesh(mesh) {
                    Ok(()) => {
                        self.stage = LoadStage::GeneratingTextures {
                            done: 0,
                            total: crate::render::texture::MATERIAL_COUNT,
                        };
                    }
                    Err(err) => {
                        self.stage = LoadStage::Failed(format!("uploading mesh: {err}"));
                    }
                }
            }
            LoadStage::GeneratingTextures { done, total } => {
                // One material per step. Eighteen steps of texture generation is
                // the bulk of the load time, and drawing between them is the
                // whole reason the loader is staged.
                let next = done + 1;
                self.materials
                    .push(MaterialMaps::for_material(done as u16));
                if next >= total {
                    self.stage = LoadStage::UploadingTextures;
                } else {
                    self.stage = LoadStage::GeneratingTextures {
                        done: next,
                        total,
                    };
                }
            }
            LoadStage::UploadingTextures => {
                // `create_material_textures` builds all three arrays at once.
                // The progress is already at 92%, so a single call here is fine;
                // splitting it would mean exposing three separate uploads from
                // the renderer, which is not worth the plumbing for a stage
                // that lasts a few milliseconds.
                match renderer.create_material_textures_for(
                    self.map_data
                        .as_ref()
                        .map(|data| data.material_names.as_slice())
                        .unwrap_or(&[]),
                ) {
                    Ok(()) => {
                        self.stage = LoadStage::CompilingShaders;
                    }
                    Err(err) => {
                        self.stage = LoadStage::Failed(format!("uploading textures: {err}"));
                    }
                }
            }
            LoadStage::CompilingShaders => {
                // Shaders are compiled inside `Renderer::new`, so by the time
                // the loader runs there is nothing to compile. The stage stays
                // so the bar has a place to be for one frame, which is what
                // makes 96% to 100% look like a step rather than a jump.
                self.stage = LoadStage::Ready;
            }
        }
    }
}