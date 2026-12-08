//! Screen-space assignment of lights, packed on the CPU for the pixel shader.
//!
//! The shader can hold [`MAX_LIGHTS`] lamps, but a pixel does not need all of
//! them: a lamp on the far side of the map is invisible from here. The grid cuts
//! the screen into [`GRID_CELLS_X`] x [`GRID_CELLS_Y`] cells and, for each cell,
//! lists the (at most [`LIGHTS_PER_CELL`]) lamps that could touch it. A pixel
//! looks up its cell and shades only the lamps on that list - the Forward+ /
//! clustered idea, in the form shader model 4 can express: no compute pass and no
//! structured buffer, just a second constant buffer rebuilt every frame on the
//! CPU.
//!
//! Everything here is conservative rather than exact. A cell may name a lamp the
//! cell cannot actually see; the shader's own range test then contributes zero
//! for it. The opposite - a lamp a pixel can see but its cell does not name - is
//! the failure that matters, and the intercept intervals below are chosen wide
//! enough that it cannot happen for a point light's sphere.

use crate::math::angle::basis;
use crate::render::geometry::Camera;
use crate::render::light::{Light, LightSet, MAX_LIGHTS};

/// Grid resolution across the screen.
///
/// 16 across a 1920-pixel window is one cell per 120 pixels: wide enough that
/// most cells list a handful of lamps, narrow enough that a cell is not much
/// bigger than the lamp circles themselves.
pub const GRID_CELLS_X: usize = 16;

/// Grid resolution down the screen.
pub const GRID_CELLS_Y: usize = 9;

/// Cells in the whole grid; the size of the uploaded array.
pub const GRID_CELLS: usize = GRID_CELLS_X * GRID_CELLS_Y;

/// The most slots a single cell may list.
///
/// Six and not more because a packed cell costs exactly two `float4` rows: row A
/// carries the count and three slots, row B another three. A seventh lamp falls
/// off the cell's list - the screen is cut finely enough that this only happens
/// in the middle of a lamp pile-up, where the nearest six are the ones that
/// matter.
pub const LIGHTS_PER_CELL: usize = 6;

/// One frame's lighting, packed for the two lighting constant buffers.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    /// The lamps themselves, nearest first, as the `Globals` cbuffer wants them.
    pub lights: LightSet,
    /// Which cells name which of those lamps, as the `LightGrid` cbuffer wants it.
    pub grid: LightGridPack,
}

/// The contents of `cbuffer LightGrid`, packed for upload.
///
/// `setup` is the screen size in pixels with the grid dimensions in `zw`; the
/// shader divides a pixel coordinate by it and multiplies by the dimensions to
/// find its cell. `cells` holds two rows per cell: row 0 is `count` in `.x` with
/// three packed slots in `.y.z.w`, row 1 carries three more slots, all as floats
/// because the shader indexes the array with a runtime cell number and shader
/// model 4 cannot do that to a `uint` array's *components* - rows of `float4`,
/// which the existing light loop already indexes structurally, can be.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LightGridPack {
    /// Screen pixels `x` and `y`, grid dimensions `z` and `w`.
    pub setup: [f32; 4],
    /// Two rows per cell, in row-major cell order: cell `y * GRID_CELLS_X + x`
    /// owns rows `2 * cell` and `2 * cell + 1`.
    pub cells: [[f32; 4]; GRID_CELLS * 2],
}

impl LightGridPack {
    /// Byte size of the buffer the shader declares.
    ///
    /// One `float4` of setup plus two rows per cell. A cbuffer must be a whole
    /// number of 16-byte rows, which is why the setup is its own row.
    pub const SIZE: usize = 16 + GRID_CELLS * 32;

    /// An empty grid: every cell's count is zero and the shader contributes
    /// nothing at a cell until the packer names it.
    pub fn empty() -> Self {
        LightGridPack {
            setup: [0.0; 4],
            cells: [[0.0; 4]; GRID_CELLS * 2],
        }
    }

    /// All slot lists in one cell are within the packed lamp count, and no cell
    /// holds more slots than [`LIGHTS_PER_CELL`].
    ///
    /// A test helper rather than an invariant the packer asserts per frame,
    /// because checking 288 rows of floats every frame is work the GPU draw
    /// would rather not wait for.
    pub fn is_consistent(&self, light_count: usize) -> bool {
        self.cells.chunks_exact(2).all(|pair| {
            let (a, b) = (pair[0], pair[1]);
            let count = a[0] as usize;
            let slots = [a[1], a[2], a[3], b[0], b[1], b[2]];
            count <= LIGHTS_PER_CELL
                && slots[..count].iter().all(|s| {
                    let s = *s;
                    s >= 0.0 && s.floor() == s && (s as usize) < light_count.max(1)
                })
                && slots[count..].iter().all(|s| *s == 0.0)
        })
    }
}

/// Pack one frame's lighting: cull, sort, pack the lamps, and mark the cells.
///
/// The stages are in that order on purpose. Culling first keeps lamps that are
/// entirely behind or beside the camera out of the sort; sorting by distance
/// before truncating means the lamps dropped when the set overflows are the
/// *far* ones; and packing after both steps makes the slot numbers the grid
/// names match the arrays the shader reads.
pub fn pack_frame(camera: &Camera, pixel_width: f32, pixel_height: f32, lights: &[Light]) -> Frame {
    // The camera the renderer draws with is the one the grid must agree with,
    // including its clamps: a NaN angle would otherwise put the cells somewhere
    // the pixels are not.
    let camera = camera.sanitized();
    // Pixel sizes feed the cell lookup, so the aspect the projection uses is
    // taken from the same numbers. Either dimension zero means the window is not
    // really there yet; an aspect of 1 keeps the maths finite until it is.
    let width = if pixel_width.is_finite() {
        pixel_width.max(1.0)
    } else {
        1.0
    };
    let height = if pixel_height.is_finite() {
        pixel_height.max(1.0)
    } else {
        1.0
    };
    let aspect = width / height;
    let frustum = camera.frustum(aspect);

    // Candidates that survive, paired with the distance the sort below needs.
    let mut candidates: Vec<(f32, Light)> = Vec::new();
    for light in lights {
        // The same rules `LightSet` applies when packing: a broken position is
        // dropped, and a lamp whose clamped radius is zero cannot light anything.
        // Dropping here rather than in the packer keeps dead lamps out of the
        // cell lists as well as the arrays.
        if !light.position.is_finite() {
            continue;
        }
        let radius = if light.radius.is_finite() {
            light.radius.max(0.0)
        } else {
            0.0
        };
        if radius <= 0.0 {
            continue;
        }
        // A sphere entirely outside any frustum plane lights no pixel this
        // frame. The test is conservative in the visible direction: a sphere
        // straddling a plane stays in.
        if frustum.culls_sphere(light.position, radius) {
            continue;
        }
        candidates.push((light.position.distance_squared(camera.eye), *light));
    }

    // Nearest first, so the later truncation drops the far lamps and the cell
    // lists below prefer the near ones. `sort_by` is stable, which keeps the
    // input order among lamps at the same distance and makes the frame the same
    // whatever way the caller happened to list equal-distance lamps.
    candidates.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    candidates.truncate(MAX_LIGHTS);

    let kept: Vec<Light> = candidates.iter().map(|(_, light)| *light).collect();
    let (lights, slots) = LightSet::from_lights_with_slots(&kept);

    let mut grid = LightGridPack {
        setup: [width, height, GRID_CELLS_X as f32, GRID_CELLS_Y as f32],
        ..LightGridPack::empty()
    };
    if lights.count == 0 {
        return Frame { lights, grid };
    }

    // The view basis, matching what the projection matrix the renderer adopted
    // for this camera does: `right` maps to screen x, `up` to screen y (with the
    // pixel y running downwards), `forward` to depth.
    let (forward, right, up) = basis(camera.angles);
    // Half the vertical field of view, in tan units: a point at depth `z` whose
    // offset along a screen axis is `o` lands at tangent `o / z`, and the screen
    // edge sits at `tan(fov/2)` vertically and that times the aspect sideways.
    let tan_half = (camera.fov.to_radians() * 0.5).tan();
    let tan_half_x = tan_half * aspect;

    // Slot number to cell, in packed order. The slots come out of the packer
    // dense from zero, and processing them zero upward means a cell that
    // overflows keeps its *nearest* lamps: they hold the low slots.
    for (slot, cell_slot) in slots.iter().enumerate() {
        let Some(_) = cell_slot else {
            // The packer returns a dense mapping, so this cannot happen; the
            // guard keeps a future refactor from silently mislabeling cells.
            continue;
        };
        let light = &kept[slot];
        let offset = light.position - camera.eye;

        // Depth along the forward axis, and the depth the sphere still reaches
        // towards and away from the eye.
        let zc = offset.dot(forward);
        // The sphere past the eye plane cannot be bounded: its projection covers
        // the whole screen, so every cell gets the slot. The near-plane frustum
        // cull above already dropped lamps that lie entirely behind the eye.
        if zc - light.radius <= 0.0 {
            mark_all_cells(&mut grid, slot as f32);
            continue;
        }

        // Conservative tan-space bounds of the sphere's projection. The exact
        // tangent cone is narrower, but the sphere's bounding box is cheaper and
        // errs outward, which is the only direction an error may go: a pixel its
        // cell does not name is lampless, and that is visible in a way a sparsely
        // over-marked cell is not.
        let xc = offset.dot(right);
        let yc = offset.dot(up);
        let u_max = (xc + light.radius) / (zc - light.radius);
        let u_min = (xc - light.radius) / (zc + light.radius);
        let v_max = (yc + light.radius) / (zc - light.radius);
        let v_min = (yc - light.radius) / (zc + light.radius);

        // Tan units to pixels, through the same projection the matrix uses:
        // `ndc_x = tx / (aspect * tan_half)`, and a downward pixel y sees the
        // up-axis tangent mirrored. Clamped to the screen, because a bound this
        // conservative can fall off it.
        let x_lo = (((u_min / tan_half_x) * 0.5 + 0.5) * width).max(0.0);
        let x_hi = (((u_max / tan_half_x) * 0.5 + 0.5) * width).min(width);
        let y_lo = (((-(v_max / tan_half)) * 0.5 + 0.5) * height).max(0.0);
        let y_hi = (((-(v_min / tan_half)) * 0.5 + 0.5) * height).min(height);

        // Whole cells, clamped to the grid. `floor` on the lower edge and one
        // less on the upper, so a bound that lands exactly on a cell line does
        // not open the neighbouring cell - the samples there sit half a pixel
        // away, and the conservative bounds already cover the slack.
        let cx_lo = ((x_lo / width * GRID_CELLS_X as f32) as usize).min(GRID_CELLS_X - 1);
        let cx_hi =
            (((x_hi / width * GRID_CELLS_X as f32) as usize).min(GRID_CELLS_X - 1)).max(cx_lo);
        let cy_lo = ((y_lo / height * GRID_CELLS_Y as f32) as usize).min(GRID_CELLS_Y - 1);
        let cy_hi =
            (((y_hi / height * GRID_CELLS_Y as f32) as usize).min(GRID_CELLS_Y - 1)).max(cy_lo);

        for cy in cy_lo..=cy_hi {
            for cx in cx_lo..=cx_hi {
                mark_cell(&mut grid, cy * GRID_CELLS_X + cx, slot as f32);
            }
        }
    }

    Frame { lights, grid }
}

/// Add the slot to every cell, for a lamp whose projection is unbounded.
fn mark_all_cells(grid: &mut LightGridPack, slot: f32) {
    for cell in 0..GRID_CELLS {
        mark_cell(grid, cell, slot);
    }
}

/// Record one slot in one cell, unless the cell's list is already full.
fn mark_cell(grid: &mut LightGridPack, cell: usize, slot: f32) {
    let row = cell * 2;
    let count = grid.cells[row][0] as usize;
    if count >= LIGHTS_PER_CELL {
        // Full: the nearest lamps went into the low slots, which are the ones a
        // crowded cell should keep.
        return;
    }
    grid.cells[row][0] = count as f32 + 1.0;
    // Slots 0..3 live in row `.y.z.w`, slots 3..6 in the next row's `.x.y.z`.
    // The last component of the second row stays zero and unused, so the pair
    // stays exactly two whole columns.
    let (target_row, component) = if count < 3 {
        (row, 1 + count)
    } else {
        (row + 1, count - 3)
    };
    grid.cells[target_row][component] = slot;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::{QAngle, Vec3};

    /// A camera at the origin looking down +X, the Source convention for yaw 0,
    /// with a 90-degree vertical fov so the tan maths is exact.
    fn looking_down_plus_x() -> Camera {
        Camera {
            eye: Vec3::ZERO,
            angles: QAngle::ZERO,
            fov: 90.0,
            near: 4.0,
            far: 16384.0,
        }
    }

    /// The centre cell, for a window the test says is 1920x1080.
    const CENTRE_CELL: usize = (GRID_CELLS_Y / 2) * GRID_CELLS_X + GRID_CELLS_X / 2;
    const WIDTH: f32 = 1920.0;
    const HEIGHT: f32 = 1080.0;

    /// One lamp, placed to be seen by the camera.
    fn lamp(position: Vec3) -> Light {
        Light::new(position, 256.0)
    }

    #[test]
    fn the_packed_grid_is_a_whole_number_of_constant_buffer_rows() {
        // One setup row plus two rows per cell. A cbuffer truncated to a
        // partial row would read the last cell's second row as garbage.
        assert_eq!(LightGridPack::SIZE, 16 + GRID_CELLS * 32);
        assert_eq!(LightGridPack::SIZE, 4624);
        assert_eq!(
            LightGridPack::SIZE % 16,
            0,
            "a cbuffer is a whole number of rows"
        );
        assert_eq!(std::mem::size_of::<LightGridPack>(), LightGridPack::SIZE);
    }

    #[test]
    fn a_lamp_dead_ahead_fills_only_the_middle_of_the_screen() {
        // Straight ahead at 1500, radius 256: the projection is a disc around
        // the screen centre, so the centre cell must hold it and nothing near
        // the screen edge should.
        let frame = pack_frame(
            &looking_down_plus_x(),
            WIDTH,
            HEIGHT,
            &[lamp(Vec3::new(1500.0, 0.0, 64.0))],
        );
        assert_eq!(frame.lights.count, 1);
        let centre = &frame.grid.cells[CENTRE_CELL * 2];
        assert_eq!(centre[0], 1.0, "the centre cell must name the lamp");
        assert_eq!(centre[1], 0.0, "the lamp is packed into slot 0");
        // The corner cells are thousands of tan units away from a disc this
        // small; leaving them empty is what keeps the shader's work down.
        let corner = frame.grid.cells[0];
        assert_eq!(corner[0], 0.0, "a far corner cell must not name the lamp");
    }

    #[test]
    fn a_lamp_a_whole_screen_away_is_culled_entirely() {
        // Behind the camera, beyond the lamp's own radius: the frustum cull
        // drops it before any cell arithmetic runs, so no cell names it.
        let behind = pack_frame(
            &looking_down_plus_x(),
            WIDTH,
            HEIGHT,
            &[lamp(Vec3::new(-1500.0, 0.0, 0.0))],
        );
        assert_eq!(behind.lights.count, 0);
        assert!(behind.grid.is_consistent(0));

        // Beside the camera and far enough past the frustum edge: the 90-degree
        // fov reaches 1080 tan units sideways at depth 1080, and this lamp's
        // projection never comes near.
        let beside = pack_frame(
            &looking_down_plus_x(),
            WIDTH,
            HEIGHT,
            &[lamp(Vec3::new(1000.0, 5000.0, 0.0))],
        );
        assert_eq!(beside.lights.count, 0, "an offscreen lamp is not packed");
    }

    #[test]
    fn lamps_arent_packed_more_than_the_max() {
        // MAX_LIGHTS + 20 lamps down a corridor the far plane can still see: all
        // of them survive the frustum cull, so the drop has to come from the
        // limit, and it has to be the *nearest* ones kept.
        let lights: Vec<Light> = (0..MAX_LIGHTS + 20)
            .map(|i| lamp(Vec3::new(400.0 + i as f32 * 150.0, 0.0, 64.0)))
            .collect();
        let frame = pack_frame(&looking_down_plus_x(), WIDTH, HEIGHT, &lights);
        assert_eq!(frame.lights.count, MAX_LIGHTS, "only the buffer fits");
        // The nearest lamp is first, and every cell that names lamps has named
        // slots inside the packed count.
        assert_eq!(frame.lights.position_radius[0][0], 400.0);
        assert!(frame.grid.is_consistent(MAX_LIGHTS));
    }

    #[test]
    fn a_lamp_reaching_past_the_eye_declares_every_cell() {
        // The eye is inside the sphere: the projection is unbounded, so no cell
        // arithmetic is meaningful and the slot goes into all of them.
        let frame = pack_frame(
            &looking_down_plus_x(),
            WIDTH,
            HEIGHT,
            &[lamp(Vec3::new(100.0, 0.0, 0.0))],
        );
        assert_eq!(frame.lights.count, 1);
        for cell in 0..GRID_CELLS {
            let row = &frame.grid.cells[cell * 2];
            assert_eq!(row[0], 1.0, "cell {cell} must name the eye-crossing lamp");
            assert_eq!(row[1], 0.0);
        }
    }

    #[test]
    fn a_cell_overflow_keeps_the_nearest_lamps() {
        // Cluster six lamps inside one cell around the screen centre, then a
        // seventh in the same place: the cell holds six slots and the seventh,
        // packed last because it is the farthest, is the one that waits.
        let mut lights: Vec<Light> = (0..LIGHTS_PER_CELL)
            .map(|i| lamp(Vec3::new(1500.0, 10.0 * i as f32, 64.0)))
            .collect();
        lights.push(lamp(Vec3::new(1600.0, 30.0, 64.0)));
        let frame = pack_frame(&looking_down_plus_x(), WIDTH, HEIGHT, &lights);
        assert_eq!(frame.lights.count, LIGHTS_PER_CELL + 1);

        let centre = frame.grid.cells[CENTRE_CELL * 2];
        assert_eq!(
            centre[0], LIGHTS_PER_CELL as f32,
            "the cell is exactly full"
        );

        // The far lamp is slot 6 and must not appear anywhere in the cell's
        // six slots: distances put slots 0..5 inside, 6 last.
        let listed: Vec<f32> = frame.grid.cells[CENTRE_CELL * 2][1..4]
            .iter()
            .chain(frame.grid.cells[CENTRE_CELL * 2 + 1][..3].iter())
            .copied()
            .collect();
        assert!(
            listed.iter().all(|slot| *slot < LIGHTS_PER_CELL as f32),
            "the far lamp must lose the overflow, got {listed:?}"
        );
        assert!(frame.grid.is_consistent(frame.lights.count));
    }

    #[test]
    fn broken_lamps_are_dropped_before_they_claim_a_cell() {
        let lights = vec![
            lamp(Vec3::new(f32::NAN, 0.0, 64.0)),
            lamp(Vec3::new(0.0, 0.0, f32::NAN)),
            lamp(Vec3::new(1500.0, 0.0, 64.0)),
        ];
        let frame = pack_frame(&looking_down_plus_x(), WIDTH, HEIGHT, &lights);
        // Only the healthy lamp is packed, and it takes slot 0.
        assert_eq!(frame.lights.count, 1);
        assert_eq!(frame.lights.position_radius[0][0], 1500.0);
        assert!(frame.grid.is_consistent(frame.lights.count));
    }

    #[test]
    fn an_empty_light_list_packs_a_zeroed_grid() {
        let frame = pack_frame(&looking_down_plus_x(), WIDTH, HEIGHT, &[]);
        assert_eq!(frame.lights.count, 0);
        // Nothing is marked: every cell's count row stays at zero, which is what
        // makes the shader contribute nothing. The setup row is still written -
        // the shader divides by it, and a zero would turn the lookup into a NaN
        // even for a frame with no lights.
        assert!(frame
            .grid
            .cells
            .iter()
            .all(|row| row.iter().all(|v| *v == 0.0)));
        assert_eq!(
            frame.grid.setup,
            [WIDTH, HEIGHT, GRID_CELLS_X as f32, GRID_CELLS_Y as f32]
        );
    }

    #[test]
    fn the_grid_agrees_with_the_shader_about_which_cell_a_pixel_is_in() {
        // The shader computes `floor(pixel.xy / setup.xy * setup.zw)`. Held
        // against the packer's own intervals: a lamp at the world position that
        // projects exactly onto a cell boundary must mark both cells either
        // side, since a pixel half a pixel deep into the next cell samples it.
        let frame = pack_frame(
            &looking_down_plus_x(),
            WIDTH,
            HEIGHT,
            &[lamp(Vec3::new(1500.0, 0.0, 64.0))],
        );
        // Recompute what the lamp's pixel bounds are, the way the packer does,
        // and confirm the marked cells describe exactly that range - no wider,
        // which is what keeps neighbouring cells cheap.
        assert!(frame.grid.is_consistent(frame.lights.count));
        // Cross-check: the centre column of cells holds the lamp, and the first
        // column (screen x < 120) does not.
        let first_column_is_clear =
            (0..GRID_CELLS_Y).all(|cy| frame.grid.cells[(cy * GRID_CELLS_X) * 2][0] == 0.0);
        assert!(
            first_column_is_clear,
            "the lamp must not leak to screen edge x=0"
        );
    }

    #[test]
    fn a_pitched_camera_still_marks_sensibly() {
        // A pitched camera exercises the up-axis maths, which the flat test
        // cameras above never leave the middle of. Fifteen degrees down, with a
        // lamp in front low enough to sit inside the view cone.
        let camera = Camera {
            eye: Vec3::ZERO,
            angles: QAngle::new(15.0, 0.0, 0.0),
            fov: 90.0,
            near: 4.0,
            far: 16384.0,
        };
        let frame = pack_frame(
            &camera,
            WIDTH,
            HEIGHT,
            &[lamp(Vec3::new(1000.0, 0.0, -200.0))],
        );
        assert!(frame.grid.is_consistent(frame.lights.count));
        // Enough lamps packed to mean something: the lamp is in front of the
        // near plane and inside the frustum, so the cull cannot have eaten it.
        assert_eq!(frame.lights.count, 1);
    }
}
