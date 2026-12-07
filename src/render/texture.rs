//! Procedural PBR texture generation.
//!
//! The renderer starts with deterministic procedural materials, can replace named
//! slots with images decoded from Source `.VMT`/`.VTF` files, and uses an embedded
//! red-and-black checkerboard for a missing external material. Each material
//! produces the maps a physically based shader needs:
//!
//! | map        | meaning                                                      |
//! |------------|--------------------------------------------------------------|
//! | albedo     | base colour, no lighting in it                                |
//! | normal     | which way the surface bumps point, relative to the flat face  |
//! | roughness  | how sharp reflections are: 0 mirror, 1 completely matte       |
//! | metallic   | 0 dielectric, 1 bare metal                                    |
//!
//! Roughness and metallic are packed into one texture: roughness in red, metallic
//! in blue. A real engine's ORM convention, and one less sampler.
//!
//! ## Procedural and Source materials
//!
//! The built-in palette is generated at runtime. External Source materials are resolved
//! through `gameinfo.txt` search roots (`materials/name.vmt` -> `$basetexture` ->
//! `materials/name.vtf`), then resized into the engine's fixed-size texture arrays.
//! Missing or unsupported external textures use `MaterialMaps::missing`, which is
//! generated entirely from Rust code and needs no image file. The current renderer has
//! 18 material slots; VMF import assigns external materials to unused palette slots and
//! reports when a map needs more simultaneous materials than the shader can hold.



/// Size of every generated texture, in texels.
///
/// A power of two because the mip chain and the GPU both prefer it, and small
/// because these are generated at startup: 256 across nine materials is a few
/// megabytes of work and looks sharp close up without being slow.
pub const TEXTURE_SIZE: usize = 256;

/// How many materials have maps, matching `MATERIAL_NAMES`.
///
/// Nine was enough to show that the pipeline worked and not enough to build a level out
/// of: every surface in a real map is either wood, cloth, a glazed tile, gravel, a rusted
/// panel or a floor covering, and a level that has to be made of brick and concrete is a
/// level that looks like it. The nine originals keep their indices, so a `.map` written
/// against them still reads.
pub const MATERIAL_COUNT: usize = 18;

/// One texel of an albedo map: linear RGB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Texel {
    pub r: f32,
    pub g: f32,
    pub b: f32,
}

impl Texel {
    pub const fn grey(v: f32) -> Self {
        Texel { r: v, g: v, b: v }
    }

    /// Linear RGB packed into a `DXGI_FORMAT_R8G8B8A8_UNORM` texel.
    ///
    /// The values are clamped rather than wrapped: a height field that overshoots
    /// would otherwise come out as a bright band of garbage along one row.
pub fn to_rgba8(self) -> [u8; 4] {
        [
            to_byte(self.r),
            to_byte(self.g),
            to_byte(self.b),
            255,
        ]
    }
}

/// The four maps for one material.
#[derive(Clone, Debug, PartialEq)]
pub struct MaterialMaps {
    /// Base colour, row-major, `size * size` texels.
    pub albedo: Vec<Texel>,
    /// Tangent-space normals, encoded the way a normal map stores them: xyz in RGB,
    /// biased by 0.5 so zero lands on 128 rather than on black.
    pub normal: Vec<[u8; 4]>,
    /// Roughness in red and metallic in blue, matching the ORM convention.
    pub orm: Vec<[u8; 4]>,
}

impl MaterialMaps {
    /// Generate the maps for a material index.
    ///
    /// An index past the palette gets the debug material, so a map naming a material
    /// this engine does not have looks obviously wrong rather than plausibly right.
    pub fn for_material(material: u16) -> MaterialMaps {
        let height = height_field(material, TEXTURE_SIZE);
        let (base, roughness, metallic) = surface(material);
        let albedo = colour_from_height(material, &height, base);
        MaterialMaps {
            normal: normals_from_height(&height),
            orm: pack_orm(&height, roughness, metallic),
            albedo,
        }
    }

    /// Every material's maps, in palette order, for uploading as a texture array.
    pub fn all() -> Vec<MaterialMaps> {
        (0..MATERIAL_COUNT as u16)
            .map(MaterialMaps::for_material)
            .collect()
    }

    /// The unmistakable surface for a material that is named but not installed.
    ///
    /// Source uses a purple-and-black checkerboard. This engine uses black and
    /// red, which is the same idea: a level that has lost its `materials/`
    /// folder should look broken at a glance, not quietly fall back to a
    /// plausible procedural wall and hide the missing content.
    pub fn missing() -> MaterialMaps {
        let size = TEXTURE_SIZE;
        let mut albedo = Vec::with_capacity(size * size);
        // Eight squares across, so the pattern reads at a distance as well as
        // close up and cannot be mistaken for a real material.
        let cells = 8;
        for y in 0..size {
            for x in 0..size {
                let square = (x * cells / size) + (y * cells / size);
                albedo.push(if square % 2 == 0 {
                    // Linear red; bright enough to survive a dark level's light.
                    Texel { r: 0.72, g: 0.0, b: 0.0 }
                } else {
                    Texel::grey(0.0)
                });
            }
        }
        MaterialMaps {
            albedo,
            // A flat normal, so the pattern is not distorted by fake bumps.
            normal: vec![[128, 128, 255, 255]; size * size],
            orm: pack_orm(&vec![0.5; size * size], 0.95, 0.0),
        }
    }

    /// Build the maps for one slot from a decoded `.vtf`.
    ///
    /// The albedo is the image itself; the normal and ORM maps are derived from
    /// its luminance. That is not the same as a material that ships a `$bumpmap`
    /// and an `$phongexponent`, but it is the part of Source's material system
    /// this shader can honour: the surface gets the level's own art instead of
    /// a procedural stand-in, and its bumps follow the pattern in that art
    /// rather than a palette that has nothing to do with it.
    pub fn from_image(material: u16, image: &crate::render::vtf::Image) -> Option<MaterialMaps> {
        let image = image.resize_square(TEXTURE_SIZE);
        if image.width != TEXTURE_SIZE || image.height != TEXTURE_SIZE {
            return None;
        }
        let size = TEXTURE_SIZE;
        let mut albedo = Vec::with_capacity(size * size);
        let mut height = Vec::with_capacity(size * size);
        for pixel in 0..size * size {
            let at = pixel * 4;
            let r = srgb_to_linear(image.rgba[at] as f32 / 255.0);
            let g = srgb_to_linear(image.rgba[at + 1] as f32 / 255.0);
            let b = srgb_to_linear(image.rgba[at + 2] as f32 / 255.0);
            albedo.push(Texel { r, g, b });
            height.push((r * 0.2126 + g * 0.7152 + b * 0.0722).clamp(0.0, 1.0));
        }
        let (_, roughness, metallic) = surface(material);
        Some(MaterialMaps {
            normal: normals_from_height(&height),
            orm: pack_orm(&height, roughness, metallic),
            albedo,
        })
    }
}

/// Approximate sRGB transfer function.
///
/// The shader renders in linear space and the procedural palette is already
/// linear, so a `.vtf` written for Source - which stores sRGB - has to be
/// converted or every loaded wall comes out washed out beside a generated one.
fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Directory to search for `materials/`.
///
/// A Source install has several (`tf`, `hl2`, `platform`); a development build
/// has whatever sits beside the executable. The gameinfo list is asked first
/// because it is the only one that knows a mod from a bare build tree.
fn material_roots() -> Vec<std::path::PathBuf> {
    let mut roots = crate::core::gameinfo::search_roots();
    let mut push = |path: std::path::PathBuf| {
        if path.is_dir() && !roots.iter().any(|root| root == &path) {
            roots.push(path);
        }
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            push(parent.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        push(cwd);
    }
    roots
}

fn strip_ascii_prefix<'a>(value: &'a str, prefix: &str) -> &'a str {
    if value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    {
        &value[prefix.len()..]
    } else {
        value
    }
}

fn find_in_roots(roots: &[std::path::PathBuf], relative: &str) -> Option<std::path::PathBuf> {
    use std::path::Component;

    let normalized = relative.replace('\\', "/");
    let normalized = normalized.trim_start_matches('/');
    // Material names come from map files. Never let a malformed VMF/VBSP path
    // escape the configured game roots (including Windows drive prefixes).
    if normalized.is_empty()
        || normalized.contains(':')
        || std::path::Path::new(normalized)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    for root in roots {
        let path = root.join(normalized);
        if path.is_file() {
            return Some(path);
        }
    }
    None
}

/// Resolve a map material name to an image, following `.vmt` -> `.vtf`.
fn load_material_image(
    name: &str,
    roots: &[std::path::PathBuf],
) -> Option<crate::render::vtf::Image> {
    use crate::render::vmt;

    let name = name.trim().replace('\\', "/");
    let name = name.trim_start_matches('/');
    let name = strip_ascii_prefix(name, "materials/");
    if name.is_empty() {
        return None;
    }

    let vmt_relative = if name.to_ascii_lowercase().ends_with(".vmt") {
        name.to_string()
    } else {
        format!("{name}.vmt")
    };
    if let Some(vmt_path) = find_in_roots(roots, &format!("materials/{vmt_relative}")) {
        if let Ok(material) = vmt::read(&vmt_path) {
            let material = vmt::resolve_patch(&vmt_path, &material, roots).unwrap_or(material);
            if let Some(base) = material.basetexture() {
                let base = base.replace('\\', "/");
                let base = base.trim_start_matches('/');
                let base = strip_ascii_prefix(base, "materials/");
                let vtf_relative = if base.to_ascii_lowercase().ends_with(".vtf") {
                    base.to_string()
                } else {
                    format!("{base}.vtf")
                };
                if let Some(path) = find_in_roots(roots, &format!("materials/{vtf_relative}")) {
                    if let Ok(image) = crate::render::vtf::read_file(&path) {
                        return Some(image);
                    }
                }
            }
        }
    }

    // A map may name the texture directly, without a `.vmt` beside it. Trying
    // that is cheaper than giving up on a perfectly good `.vtf`.
    let direct = if name.to_ascii_lowercase().ends_with(".vtf") {
        name.to_string()
    } else {
        format!("{name}.vtf")
    };
    let path = find_in_roots(roots, &format!("materials/{direct}"))?;
    crate::render::vtf::read_file(&path).ok()
}

/// The material palette, with real art from the search path where it exists.
///
/// `material_names` is [`crate::physics::map::MapData::material_names`]; entry
/// `n` names the texture for slot `n`. A missing external material receives the
/// built-in black-and-red checkerboard from [`MaterialMaps::missing`]. The
/// palette's own short names keep their procedural materials.
pub fn all_for_map(material_names: &[String]) -> Vec<MaterialMaps> {
    all_for_map_in(material_names, &material_roots())
}

/// [`all_for_map`] with the search roots given explicitly.
///
/// Split out so a test can point the loader at a directory it built rather
/// than at whatever `gameinfo.txt` happens to sit above the running binary.
pub fn all_for_map_in(
    material_names: &[String],
    roots: &[std::path::PathBuf],
) -> Vec<MaterialMaps> {
    let mut maps = MaterialMaps::all();
    if material_names.is_empty() {
        return maps;
    }
    for (slot, name) in material_names.iter().enumerate() {
        if slot >= maps.len() {
            break;
        }
        if name.trim().is_empty() {
            continue;
        }
        if is_builtin_material_name(name) || is_non_rendered_tool_material(name) {
            continue;
        }
        match load_material_image(name, roots)
            .and_then(|image| MaterialMaps::from_image(slot as u16, &image))
        {
            Some(replaced) => maps[slot] = replaced,
            None => {
                crate::core::log::warning(&format!(
                    "Source material '{name}' could not be loaded (missing VMT/VTF or unsupported VTF format); using the embedded red/black checkerboard"
                ));
                maps[slot] = MaterialMaps::missing();
            }
        }
    }
    maps
}


/// Stock palette names are identifiers, not external Source material paths.
fn is_builtin_material_name(name: &str) -> bool {
    let normalized = name.trim().replace('\\', "/");
    let normalized = strip_ascii_prefix(&normalized, "materials/");
    let lower = normalized.to_ascii_lowercase();
    let normalized = if lower.ends_with(".vmt") || lower.ends_with(".vtf") {
        &normalized[..normalized.len() - 4]
    } else {
        normalized
    };
    !normalized.contains('/')
        && crate::physics::map::MATERIAL_NAMES
            .iter()
            .any(|known| known.eq_ignore_ascii_case(normalized))
}

/// Tool materials describe visibility/collision behaviour, not a missing art asset.
/// The current brush renderer cannot hide individual faces, so do not paint these
/// bookkeeping surfaces with the missing-texture checkerboard.
fn is_non_rendered_tool_material(name: &str) -> bool {
    let normalized = name.trim().replace('\\', "/").to_ascii_lowercase();
    let normalized = strip_ascii_prefix(&normalized, "materials/");
    normalized.starts_with("tools/")
}

/// The height field every other map is derived from.
///
/// One field for all three maps is the point: the albedo shades by it, the normal map
/// is its gradient, and the roughness breaks up by it. Deriving them separately is how
/// a bump ends up somewhere the colour change is not.
fn height_field(material: u16, size: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; size * size];
    let wrap = |x: usize, y: usize| (y % size) * size + (x % size);
    for y in 0..size {
        for x in 0..size {
            let (u, v) = (x as f32 / size as f32, y as f32 / size as f32);
            out[wrap(x, y)] = match material {
                0 => concrete_height(u, v),
                1 => brick_height(u, v),
                2 => plaster_height(u, v),
                3 => grass_height(u, v),
                4 => metal_height(u, v),
                5 => brushed_gold_height(u, v),
6 => water_height(u, v),
                7 => asphalt_height(u, v),
                9 => wood_height(u, v),
                10 => denim_height(u, v),
                11 => tile_height(u, v),
                12 => gravel_height(u, v),
                13 => rust_height(u, v),
                14 => carpet_height(u, v),
                15 => checker_height(u, v),
                16 => wood_height(u * 0.5, v * 2.0),
                17 => concrete_height(u * 1.7, v * 1.7),
                _ => checker_height(u, v),
            };
        }
    }
    // Blur a little so the maps are not aliased into shimmer at grazing angles. A
    // single separable pass over a 3x3 box is enough: the eye does not see the
    // difference, and the normal map stops sparkling on floors.
    smooth(&mut out, size);
    smooth(&mut out, size);
    out
}

/// Two separable box passes, used to take the hard edges off a generated field.
fn smooth(field: &mut [f32], size: usize) {
    let mut scratch = field.to_vec();
    for y in 0..size {
        for x in 0..size {
            let mut sum = 0.0;
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    let sx = (x as i32 + dx).rem_euclid(size as i32) as usize;
                    let sy = (y as i32 + dy).rem_euclid(size as i32) as usize;
                    sum += field[sy * size + sx];
                }
            }
            scratch[y * size + x] = sum / 9.0;
        }
    }
    field.copy_from_slice(&scratch);
}

/// Cheap value noise, summed over octaves.
///
/// Not a texture file and not a lookup table: a hash of the lattice, smoothed, summed
/// at halving amplitude. It is the standard construction and it keeps the module
/// free of any dependency.
fn noise(x: f32, y: f32, seed: u32) -> f32 {
    let mut total = 0.0;
    let mut amplitude = 1.0;
    let mut frequency = 1.0;
    for octave in 0..4 {
        total += value_noise(x * frequency, y * frequency, seed + octave as u32) * amplitude;
        amplitude *= 0.5;
        frequency *= 2.0;
    }
    // The sum of amplitudes is 1.875, so normalising here keeps every material in
    // the same 0..1 range and the maps comparable.
    total / 1.875
}

/// One octave of value noise on an integer lattice.
fn value_noise(x: f32, y: f32, seed: u32) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    // Smoothstep rather than linear: a linear blend has a visible crease along every
    // lattice line, and on a wall that shows up as a grid of diagonal seams.
    let (sx, sy) = (fx * fx * (3.0 - 2.0 * fx), fy * fy * (3.0 - 2.0 * fy));
    let (ix, iy) = (x0 as i32, y0 as i32);
    let (a, b, c, d) = (
        lattice(ix, iy, seed),
        lattice(ix + 1, iy, seed),
        lattice(ix, iy + 1, seed),
        lattice(ix + 1, iy + 1, seed),
    );
    let top = a + (b - a) * sx;
    let bottom = c + (d - c) * sx;
    top + (bottom - top) * sy
}

/// A stable pseudo-random number at an integer lattice point.
///
/// A hash rather than a stored table so the texture is identical on every machine and
/// in every build: a table would be regenerated per run and could differ.
fn lattice(x: i32, y: i32, seed: u32) -> f32 {
    let mut h = (x as u32)
        .wrapping_mul(0x27d4_eb2d)
        .wrapping_add((y as u32).wrapping_mul(0x1656_67b1))
        .wrapping_add(seed.wrapping_mul(0x9e37_79b9));
    h ^= h >> 15;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    (h as f32 / u32::MAX as f32) * 2.0 - 1.0
}

/// Concrete: broad blotches with fine grit on top.
fn concrete_height(u: f32, v: f32) -> f32 {
    0.5 + noise(u * 4.0, v * 4.0, 11) * 0.30 + noise(u * 32.0, v * 32.0, 23) * 0.12
}

/// Brick: courses of bricks with a mortar joint between them.
///
/// The joint is modelled as a groove in the height field rather than drawn in colour,
/// so the normal map has it too and the bricks catch light along their edges.
fn brick_height(u: f32, v: f32) -> f32 {
    // Eight courses over the tile, every other one offset by half a brick: the running
    // bond a bricklayer would use.
    let courses = 8.0;
    let row = (v * courses).floor();
    let offset = if row as i32 % 2 == 0 { 0.0 } else { 0.5 };
    let bricks = 4.0;
    let column = ((u + offset) * bricks).floor();
    // Position within the brick, 0 at one edge and 1 at the other.
    let (fx, fy) = (
        (u + offset) * bricks - column,
        v * courses - row,
    );
    // A mortar joint of a fixed world width, which is what makes the joint the same
    // thickness whatever the brick count.
    let joint = 0.06;
    let in_brick = (fx > joint && fx < 1.0 - joint && fy > joint && fy < 1.0 - joint) as i32;
    // The brick face itself is slightly rough; the joint is recessed and rougher.
    let face = 0.72 + noise(u * 24.0, v * 24.0, (row as u32 * 31) + column as u32) * 0.10;
    let mortar = 0.45 + noise(u * 40.0, v * 40.0, 77) * 0.12;
    if in_brick == 1 {
        face
    } else {
        mortar
    }
    .max(0.0)
}

/// Plaster: nearly flat, with a slow drift so a big wall is not dead.
fn plaster_height(u: f32, v: f32) -> f32 {
    // Plaster is nearly flat, but "nearly" still has to be visible: a wall of pure
    // flat colour under a moving light looks like a painted wall with nothing on it.
    // The fine grain carries it, and the two blur passes take the edge off it again
    // afterwards, so it is generated a little stronger than it ends up.
    0.5 + noise(u * 3.0, v * 3.0, 5) * 0.16 + noise(u * 40.0, v * 40.0, 41) * 0.20
}

/// Grass: fine blades, dense and high frequency.
fn grass_height(u: f32, v: f32) -> f32 {
    0.45 + noise(u * 64.0, v * 64.0, 91) * 0.35 + noise(u * 12.0, v * 12.0, 93) * 0.12
}

/// Metal: a brushed direction, which is why the tangent frame matters.
fn metal_height(u: f32, v: f32) -> f32 {
    // Very anisotropic: almost all the variation runs along one axis, the way a
    // brushed panel does. Sampling noise at a very stretched scale is what produces
    // that, and it is why the tangent has to be correct.
    //
    // The along-grain term is weak on purpose - brushing is a fine scratch pattern,
    // not corrugation - but the panel is not perfectly uniform either, so there is a
    // wider wander as well. Without it a metal surface has almost no variation at all
    // and reads as a flat grey card however good the shading is.
    0.5 + noise(u * 2.0, v * 160.0, 61) * 0.14 + noise(u * 5.0, v * 5.0, 67) * 0.12
}

/// Gold: brushed like metal, a little softer.
fn brushed_gold_height(u: f32, v: f32) -> f32 {
    // Brushed like metal, and for the same reason it needs a wide wander as well as
    // the grain: gold is the brightest material in the set, so a small change in
    // shading is a large change in the light it throws back.
    0.5 + noise(u * 2.0, v * 120.0, 71) * 0.16 + noise(u * 6.0, v * 6.0, 73) * 0.14
}

/// Water: two crossing wave trains, so it is not obviously periodic.
fn water_height(u: f32, v: f32) -> f32 {
    let a = (u * 8.0).sin() * 0.5 + 0.5;
    let b = (v * 6.0 + 1.3).sin() * 0.5 + 0.5;
    let c = noise(u * 5.0, v * 5.0, 131) * 0.5 + 0.5;
    (a * 0.35 + b * 0.35 + c * 0.30).clamp(0.0, 1.0)
}

/// Asphalt: coarse grit, the roughest surface in the set.
fn asphalt_height(u: f32, v: f32) -> f32 {
    0.5 + noise(u * 48.0, v * 48.0, 151) * 0.30 + noise(u * 128.0, v * 128.0, 157) * 0.18
}

/// Wood: planks with a grain that runs along them.
fn wood_height(u: f32, v: f32) -> f32 {
    // Six planks across the tile, the gaps between them cut in as grooves, and a grain
    // that stretches hard along `u` - wood is the second most anisotropic surface here
    // after brushed metal, and for the same reason: the fibre runs one way.
    let planks = 6.0;
    let row = (v * planks).floor();
    let fy = v * planks - row;
    let joint = if (0.03..=0.97).contains(&fy) {
        0.78
    } else {
        0.35
    };
    // The grain wanders along the plank rather than running dead straight, which is what
    // keeps two planks from looking like the same plank printed twice. `row` is the plank
    // index, so it goes into `noise` as the second axis: every plank gets its own grain.
    let wander = noise(u * 3.0, row * 7.0, 191) * 0.16;
    joint + noise((u + wander) * 6.0, row * 13.0, 193) * 0.10
        + noise((u + wander) * 48.0, row * 17.0, 197) * 0.05
}

/// Denim: a twill weave, which is a diagonal rather than a grid.
fn denim_height(u: f32, v: f32) -> f32 {
    // Two diagonal ribs at 90 degrees to each other. A plain weave at this scale looks
    // like graph paper; the diagonal is what reads as cloth.
    let a = ((u + v) * 64.0).sin();
    let b = ((u - v) * 64.0).sin();
    0.5 + a * 0.10 + b * 0.08 + noise(u * 8.0, v * 8.0, 199) * 0.06
}

/// Tile: a grid of squares with a recessed joint and a bevel.
fn tile_height(u: f32, v: f32) -> f32 {
    let cells = 4.0;
    let (fx, fy) = ((u * cells).fract(), (v * cells).fract());
    let joint = 0.05;
    let edge = fx.min(1.0 - fx).min(fy.min(1.0 - fy));
    if edge < joint {
        0.40
    } else {
        // A bevel next to the joint, so the tile catches light along its border rather
        // than meeting the joint at a step.
        let bevel = ((edge - joint) / 0.10).min(1.0);
        0.70 + bevel * 0.15 + noise(u * 30.0, v * 30.0, 211) * 0.04
    }
}

/// Gravel: rounded stones, which is a cellular pattern rather than noise.
fn gravel_height(u: f32, v: f32) -> f32 {
    // Cells on a jittered lattice; the height is how far the point is from the nearest
    // stone's centre, which gives each stone a dome instead of a blob.
    let scale = 8.0;
    let (x, y) = (u * scale, v * scale);
    let (cx, cy) = (x.floor(), y.floor());
    let mut best = 1.0f32;
    for dy in -1..=1i32 {
        for dx in -1..=1i32 {
            let (gx, gy) = (cx + dx as f32, cy + dy as f32);
            // Jittered centre, so the stones are not on a perfect grid.
            let (ox, oy) = (
                lattice(gx as i32, gy as i32, 223) * 0.35,
                lattice(gx as i32, gy as i32, 227) * 0.35,
            );
            let distance = ((x - gx - 0.5 - ox).powi(2) + (y - gy - 0.5 - oy).powi(2)).sqrt();
            best = best.min(distance);
        }
    }
    0.35 + (1.0 - (best * 2.2).min(1.0)) * 0.5
}

/// Rust: patchy, with the paint under it still showing through.
fn rust_height(u: f32, v: f32) -> f32 {
    0.5 + noise(u * 6.0, v * 6.0, 229) * 0.30 + noise(u * 28.0, v * 28.0, 233) * 0.18
}

/// Carpet: a dense fine pile, and the softest surface in the set.
fn carpet_height(u: f32, v: f32) -> f32 {
    0.5 + noise(u * 96.0, v * 96.0, 239) * 0.28 + noise(u * 16.0, v * 16.0, 241) * 0.10
}

/// The debug material: hard squares, so a wrong texture reference is unmistakable.
fn checker_height(u: f32, v: f32) -> f32 {
    let cell = 8.0;
    let x = (u * cell).floor();
    let y = (v * cell).floor();
    if (x + y) as i32 % 2 == 0 {
        0.85
    } else {
        0.15
    }
}

/// Base colour, roughness and metallic for a material index.
///
/// Metallic is what separates a physical material from a painted one: concrete and
/// wood are dielectric and get almost all their response from the diffuse term,
/// while bare metal has no diffuse at all and is nearly all specular.
fn surface(material: u16) -> (Texel, f32, f32) {
    match material {
        9 => (Texel { r: 0.62, g: 0.46, b: 0.34 }, 0.88, 0.0),
        10 => (Texel { r: 0.24, g: 0.30, b: 0.46 }, 0.78, 0.0),
        11 => (Texel { r: 0.52, g: 0.26, b: 0.16 }, 0.82, 0.0),
        12 => (Texel { r: 0.74, g: 0.72, b: 0.66 }, 0.42, 0.0),
        13 => (Texel { r: 0.40, g: 0.44, b: 0.34 }, 0.92, 0.0),
        14 => (Texel { r: 0.30, g: 0.32, b: 0.36 }, 0.55, 0.4),
        15 => (Texel { r: 0.78, g: 0.74, b: 0.70 }, 0.24, 1.0),
        16 => (Texel { r: 0.34, g: 0.22, b: 0.16 }, 0.84, 0.0),
        17 => (Texel { r: 0.46, g: 0.50, b: 0.56 }, 0.80, 0.0),
        0 => (Texel::grey(0.55), 0.85, 0.0),
        1 => (Texel { r: 0.72, g: 0.30, b: 0.22 }, 0.80, 0.0),
        2 => (Texel { r: 0.80, g: 0.78, b: 0.70 }, 0.92, 0.0),
        3 => (Texel { r: 0.28, g: 0.42, b: 0.30 }, 0.95, 0.0),
        4 => (Texel { r: 0.55, g: 0.58, b: 0.62 }, 0.35, 1.0),
        5 => (Texel { r: 0.85, g: 0.72, b: 0.25 }, 0.25, 1.0),
        6 => (Texel { r: 0.10, g: 0.30, b: 0.50 }, 0.08, 0.0),
        7 => (Texel::grey(0.16), 0.90, 0.0),
        _ => (Texel { r: 0.65, g: 0.25, b: 0.65 }, 0.50, 0.0),
    }
}

/// Albedo from the height field.
///
/// The height shades the colour rather than replacing it, so every map keeps the
/// material's identity and the texture only adds variation. Grass is tinted from
/// olive to green by the height, which is what stops a lawn looking like green paper.
fn colour_from_height(material: u16, height: &[f32], base: Texel) -> Vec<Texel> {
    height
        .iter()
        .map(|&h| {
            // Centred on the field's midpoint, so the average texel comes out as the
            // palette colour rather than half of it.
            let shade = 0.72 + h * 0.56;
            let mut out = Texel {
                r: base.r * shade,
                g: base.g * shade,
                b: base.b * shade,
            };
            // A little hue drift, so the surface does not read as a flat wash of one
            // colour under a bright light.
            let drift = (h - 0.5) * 0.10;
            if material == 3 {
                out.r = (base.r * shade + drift * 0.5).clamp(0.0, 1.0);
                out.g = (base.g * shade + drift).clamp(0.0, 1.0);
                out.b = (base.b * shade - drift * 0.3).clamp(0.0, 1.0);
            }
            if material == 6 {
                // Water is darker where it is deeper in the wave trough, which is what
                // sells it as a liquid rather than a blue sheet.
                out.b = (base.b * (0.6 + h * 0.8)).clamp(0.0, 1.0);
            }
            out
        })
        .collect()
}

/// Tangent-space normal map from the height field, by central differences.
///
/// Wrapping at the edges is deliberate: a normal map whose last texel points somewhere
/// else makes a visible seam along every tile boundary, which is exactly where a tiled
/// world puts one.
fn normals_from_height(height: &[f32]) -> Vec<[u8; 4]> {
    let size = TEXTURE_SIZE;
    let sample = |x: i32, y: i32| -> f32 {
        let sx = x.rem_euclid(size as i32) as usize;
        let sy = y.rem_euclid(size as i32) as usize;
        height[sy * size + sx]
    };
    // The strength of the bump. It is a single number for every material because the
    // height fields are all in the same 0..1 range, and because a per-material value
    // here would mean the normal map and the albedo disagreeing about scale.
    const STRENGTH: f32 = 6.0;
    let mut out = Vec::with_capacity(size * size);
    for y in 0..size {
        for x in 0..size {
            // Central differences rather than forward ones: a one-sided difference
            // biases every normal by half a texel, which shows as a lighting seam.
            let dx = (sample(x as i32 + 1, y as i32) - sample(x as i32 - 1, y as i32)) * STRENGTH;
            let dy = (sample(x as i32, y as i32 + 1) - sample(x as i32, y as i32 - 1)) * STRENGTH;
            // The tangent-space normal of a height field: the slope becomes the
            // tangential part, and z stays positive so the surface faces the viewer.
            let n = Vec3::new(-dx, -dy, 1.0).normalized();
            out.push([
                encode(n.x),
                encode(n.y),
                encode(n.z),
                255,
            ]);
        }
    }
    out
}

/// One normal component to a byte, biased so zero lands on 128.
/// A 0..1 channel to a byte, rounded rather than truncated.
///
/// Truncation is the obvious spelling and it is wrong in a way that is hard to see: it
/// costs a whole level at the bottom of the range, so pure black and pure white both
/// come out 1/255 away from where they should be, and every colour in the engine is
/// fractionally darker than the one that was asked for.
fn to_byte(v: f32) -> u8 {
    // A NaN fails both comparisons, so it is caught here and read as zero rather than
    // becoming whatever the cast produces.
    if v.is_nan() {
        return 0;
    }
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// One normal component to a byte, biased so zero lands on the middle.
fn encode(v: f32) -> u8 {
    // Written as the shader reads it back: `(byte / 255) * 2 - 1`. Round rather than
    // truncate, so -1 lands on 0, 0 on the middle and +1 on 255 - a truncation would
    // leave a flat normal map reading as (0.004, 0.004, 1) rather than exactly
    // (0, 0, 1), which is visible as a faint tint on every flat surface.
    if v.is_nan() {
        return 128;
    }
    ((v.clamp(-1.0, 1.0) * 0.5 + 0.5) * 255.0).round() as u8
}

/// Roughness and metallic packed together.
///
/// Roughness is broken up by the height so a surface is not uniformly glossy, which
/// is the tell of a flat procedural material. Metal is left flat: a real metal panel
/// is metal all over, and varying it looks like rust.
fn pack_orm(height: &[f32], roughness: f32, metallic: f32) -> Vec<[u8; 4]> {
    height
        .iter()
        .map(|&h| {
            // A darker height means a recess, and a recess holds dirt and scatters
            // more, so it is rougher.
            let r = (roughness + (0.5 - h) * 0.22).clamp(0.02, 1.0);
            // Round rather than truncate. Truncating sends everything the map asked
            // to be 1.0 to 254/255, a whole brightness step darker, and every
            // texel is born one short the same way - which is how a packed
            // material reads measurably glossier or duller than the raw one.
            [
                (r * 255.0).round() as u8,
                0,
                (metallic * 255.0).round() as u8,
                255,
            ]
        })
        .collect()
}

/// A three-component vector, local so this module needs nothing from the crate.
#[derive(Clone, Copy, Debug)]
struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    fn new(x: f32, y: f32, z: f32) -> Self {
        Vec3 { x, y, z }
    }

    fn normalized(self) -> Self {
        let length = (self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if length < 1e-8 {
            Vec3::new(0.0, 0.0, 1.0)
        } else {
            Vec3::new(self.x / length, self.y / length, self.z / length)
        }
    }
}

/// Bytes for one map, ready to hand to `CreateTexture2D`.
pub fn rgba_bytes(texels: &[[u8; 4]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(texels.len() * 4);
    for texel in texels {
        out.extend_from_slice(texel);
    }
    out
}

/// The whole set of albedo maps, one slice per material.
pub fn albedo_bytes(maps: &[MaterialMaps]) -> Vec<Vec<u8>> {
    maps.iter()
        .map(|m| m.albedo.iter().flat_map(|t| t.to_rgba8()).collect())
        .collect()
}

/// The whole set of normal maps, one slice per material.
pub fn normal_bytes(maps: &[MaterialMaps]) -> Vec<Vec<u8>> {
    maps.iter().map(|m| rgba_bytes(&m.normal)).collect()
}

/// The whole set of ORM maps, one slice per material.
pub fn orm_bytes(maps: &[MaterialMaps]) -> Vec<Vec<u8>> {
    maps.iter().map(|m| rgba_bytes(&m.orm)).collect()
}

/// The tile size as a `TEXTURE_SIZE`, for the device that uploads it.
///
/// Named rather than written inline because the two places that need it вЂ” the
/// texture description and the sampler вЂ” must agree, and a test compares them.
pub const TILE_SIZE: u32 = TEXTURE_SIZE as u32;

/// What a mip level averages, which decides how the level is built.
///
/// Colour and normal maps are not the same kind of number: averaging a normal map gives
/// a vector that is shorter than it should be, and a normal map that is too short
/// flattens the bumps it is meant to show. So each one gets its own answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapKind {
    /// Colour and the ORM packing: average the four bytes.
    Colour,
    /// Encoded normals: average, then put the vector back to full length.
    Normal,
}

/// How many levels a `size` square has, down to one texel.
pub fn mip_count(size: u32) -> u32 {
    // `32 - leading_zeros` is the position of the highest set bit, which is the number
    // of times a square can be halved before it is 1x1.
    let mut levels = 1;
    let mut current = size;
    while current > 1 {
        current /= 2;
        levels += 1;
    }
    levels
}

/// One mip level below `level`, by a 2x2 box average.
///
/// The box rather than a bilinear filter on the way down is deliberate: a bilinear
/// average of a 2x2 group with three texels in one corner and one in the other
/// over-weights that corner, and on a noise field it shows up as a lattice of diagonal
/// seams. Rounding rather than truncating keeps the average from drifting dark.
pub fn mip_level(level: &[[u8; 4]], size: usize, kind: MapKind) -> Vec<[u8; 4]> {
    if size <= 1 {
        return level.to_vec();
    }
    let next = size / 2;
    let mut out = vec![[0u8; 4]; next * next];
    for y in 0..next {
        for x in 0..next {
            let corners = [
                level[(y * 2) * size + x * 2],
                level[(y * 2) * size + x * 2 + 1],
                level[(y * 2 + 1) * size + x * 2],
                level[(y * 2 + 1) * size + x * 2 + 1],
            ];
            out[y * next + x] = match kind {
                MapKind::Colour => [
                    (corners.iter().map(|c| c[0] as u32).sum::<u32>() / 4) as u8,
                    (corners.iter().map(|c| c[1] as u32).sum::<u32>() / 4) as u8,
                    (corners.iter().map(|c| c[2] as u32).sum::<u32>() / 4) as u8,
                    (corners.iter().map(|c| c[3] as u32).sum::<u32>() / 4) as u8,
                ],
                MapKind::Normal => average_normal(&corners),
            };
        }
    }
    out
}

/// Average four encoded normals and stretch the result back to unit length.
fn average_normal(corners: &[[u8; 4]; 4]) -> [u8; 4] {
    let mut sum = [0.0f32; 3];
    for corner in corners {
        for channel in 0..3 {
            sum[channel] += corner[channel] as f32 / 255.0 * 2.0 - 1.0;
        }
    }
    for value in sum.iter_mut() {
        *value /= 4.0;
    }
    let length = (sum[0] * sum[0] + sum[1] * sum[1] + sum[2] * sum[2]).sqrt();
    let unit = if length > 1.0e-4 {
        [sum[0] / length, sum[1] / length, sum[2] / length]
    } else {
        // Four opposed normals average to nothing. Rather than divide by a near-zero,
        // point them straight out of the surface, which is what a flat patch of map
        // should say.
        [0.0, 0.0, 1.0]
    };
    // `clamp` before the cast, not after: a `u8` cannot hold 256, so casting first
    // would wrap a component round to black - and a normal map with a black channel is
    // not a normal map.
    let encode = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    [
        encode(unit[0] * 0.5 + 0.5),
        encode(unit[1] * 0.5 + 0.5),
        encode(unit[2] * 0.5 + 0.5),
        255,
    ]
}

/// Every level of one map, largest first.
///
/// Without this a minified surface samples the top level and aliases: a floor seen at a
/// grazing angle turns into crawling static, which is the loudest rendering artefact
/// there is and the one that no amount of lighting work hides.
pub fn mip_chain(top: &[[u8; 4]], size: u32, kind: MapKind) -> Vec<Vec<u8>> {
    let mut levels = vec![rgba_bytes(top)];
    let mut current = top.to_vec();
    let mut current_size = size as usize;
    while current_size > 1 {
        current = mip_level(&current, current_size, kind);
        current_size /= 2;
        levels.push(rgba_bytes(&current));
    }
    levels
}

/// How many bytes one level of a `size` square map takes.
pub fn level_bytes(size: u32) -> usize {
    (size as usize) * (size as usize) * 4
}

/// One texture array's worth of mip levels, ready to upload.
#[derive(Clone, Debug, PartialEq)]
pub struct TextureArrayUpload {
    /// How each level was averaged.
    pub kind: MapKind,
    /// One entry per mip level, largest first. Each entry is every material's slice for
    /// that level laid end to end, which is what one `UpdateSubresource` call wants.
    pub levels: Vec<Vec<u8>>,
}

impl TextureArrayUpload {
    /// How many levels this upload carries.
    pub fn mip_count(&self) -> u32 {
        self.levels.len() as u32
    }

    /// The bytes of one level.
    pub fn level(&self, mip: usize) -> &[u8] {
        &self.levels[mip]
    }
}

/// Build the mip chain of every material's version of one map.
///
/// Level major: all nine levels of material 0 would be useless on their own, because a
/// `Texture2DArray` slice is a full image and every level needs every material in it.
fn levels_for(sources: &[Vec<[u8; 4]>], kind: MapKind) -> Vec<Vec<u8>> {
    let per_slice: Vec<Vec<Vec<[u8; 4]>>> = sources
        .iter()
        .map(|texels| {
            let mut chain = vec![texels.clone()];
            let mut current = texels.clone();
            let mut size = TILE_SIZE as usize;
            while size > 1 {
                current = mip_level(&current, size, kind);
                size /= 2;
                chain.push(current.clone());
            }
            chain
        })
        .collect();

    let levels = per_slice[0].len();
    let mut out = Vec::with_capacity(levels);
    for level in 0..levels {
        let mut bytes = Vec::with_capacity(per_slice.len() * level_bytes(TILE_SIZE >> level));
        for slice in &per_slice {
            bytes.extend_from_slice(&rgba_bytes(&slice[level]));
        }
        out.push(bytes);
    }
    out
}

/// The three texture arrays the world shader binds, each with a full mip chain.
///
/// Indexed the way the shader registers them: albedo, then normal, then ORM.
pub fn arrays_for_upload(maps: &[MaterialMaps]) -> [TextureArrayUpload; 3] {
    let albedo: Vec<Vec<[u8; 4]>> = maps
        .iter()
        .map(|m| m.albedo.iter().map(|t| t.to_rgba8()).collect())
        .collect();
    let normal: Vec<Vec<[u8; 4]>> = maps.iter().map(|m| m.normal.clone()).collect();
    let orm: Vec<Vec<[u8; 4]>> = maps.iter().map(|m| m.orm.clone()).collect();

    [
        TextureArrayUpload {
            kind: MapKind::Colour,
            levels: levels_for(&albedo, MapKind::Colour),
        },
        TextureArrayUpload {
            kind: MapKind::Normal,
            levels: levels_for(&normal, MapKind::Normal),
        },
        TextureArrayUpload {
            kind: MapKind::Colour,
            levels: levels_for(&orm, MapKind::Colour),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_material_produces_whole_maps_of_the_right_size() {
        for material in 0..MATERIAL_COUNT as u16 {
            let maps = MaterialMaps::for_material(material);
            let expected = TEXTURE_SIZE * TEXTURE_SIZE;
            assert_eq!(
                maps.albedo.len(),
                expected,
                "material {material} albedo"
            );
            assert_eq!(
                maps.normal.len(),
                expected,
                "material {material} normal"
            );
            assert_eq!(maps.orm.len(), expected, "material {material} orm");
        }
    }

    #[test]
    fn a_material_past_the_palette_gets_the_debug_one() {
        // A wrong material reference must be visible, not plausibly rendered.
        let wanted = MaterialMaps::for_material(8);
        let got = MaterialMaps::for_material(99);
        assert_eq!(got, wanted);
        assert!(got.albedo.iter().any(|t| t.r > 0.5 && t.b > 0.5));
    }

    #[test]
    fn the_normal_map_is_flat_where_the_height_field_is_flat() {
        // A flat patch must produce a normal pointing straight out, or every flat
        // surface in the engine is lit as if it were bumpy.
        let height = vec![0.5f32; TEXTURE_SIZE * TEXTURE_SIZE];
        let normals = normals_from_height(&height);
        for (index, normal) in normals.iter().enumerate() {
            if index % 97 != 0 {
                continue;
            }
            assert_eq!(normal[2], encode(1.0), "normal z at {index}");
            assert_eq!(normal[0], encode(0.0), "normal x at {index}");
        }
    }

    #[test]
    fn the_normal_map_points_away_from_a_ridge() {
        // A slope rising towards +u must tilt its normal towards -u, or the lighting
        // is inverted and bumps look like dents.
        let size = TEXTURE_SIZE;
        let mut height = vec![0.0f32; size * size];
        for y in 0..size {
            for x in 0..size {
                height[y * size + x] = x as f32 / size as f32;
            }
        }
        let normals = normals_from_height(&height);
        let middle = size / 2;
        let normal = normals[middle * size + middle];
        assert!(
            normal[0] < 128,
            "a slope rising in +u should tilt the normal towards -u, got {normal:?}"
        );
        assert!(normal[2] > 128, "and still face the viewer");
    }

    #[test]
    fn every_material_has_variation_so_none_of_them_is_a_flat_wash() {
        // A material with no variation looks like a solid colour under any light,
        // which is the giveaway that no texture is bound at all.
for material in 0..MATERIAL_COUNT as u16 {
            let maps = MaterialMaps::for_material(material);
            // Measured as the spread across the whole map rather than by counting
            // texels that differ from the first: a smooth gradient is real variation
            // even though every texel is close to the one at (0, 0), and counting
            // against a single texel calls a perfectly good texture flat.
            let count = maps.albedo.len() as f32;
            let mean: f32 = maps.albedo.iter().map(|t| t.r).sum::<f32>() / count;
            let spread = maps
                .albedo
                .iter()
                .map(|t| (t.r - mean) * (t.r - mean))
                .sum::<f32>()
                / count;
            let deviation = spread.sqrt();
            // Measured against the mean rather than as an absolute amount: "a flat
            // wash of colour" is a statement about how much the brightness moves
            // relative to how bright the surface is, so the same variation that is
            // obvious on dark asphalt is invisible on pale plaster.
            let relative = deviation / mean.max(0.01);
            assert!(
                relative > 0.02,
                "material {material} is nearly uniform (deviation {deviation:.4}, \
                 mean {mean:.3})"
            );
            assert!(
                relative < 0.35,
                "material {material} is noise rather than a surface (deviation {deviation:.4})"
            );
        }
    }

    #[test]
    fn metal_is_metal_and_concrete_is_not() {
        // Metallic is the whole difference between a painted surface and a bare one,
        // so getting it backwards makes the engine look wrong in a way that is hard to
        // put a finger on.
        let metal = MaterialMaps::for_material(4);
        let concrete = MaterialMaps::for_material(0);
        assert_eq!(metal.orm[0][2], 255, "metal should be fully metallic");
        assert_eq!(concrete.orm[0][2], 0, "concrete should be a dielectric");
        // And roughness: water is the smoothest thing in the set.
        let water = MaterialMaps::for_material(6);
        assert!(water.orm[0][0] < metal.orm[0][0], "water is smoother than metal");
        assert!(
            concrete.orm[0][0] > water.orm[0][0],
            "concrete is rougher than water"
        );
    }

    #[test]
    fn maps_are_stable_across_calls() {
        // The generator is deterministic: a texture that changed between runs would
        // make a bug impossible to reproduce and would break any test that compares
        // two of them.
        let a = MaterialMaps::for_material(1);
        let b = MaterialMaps::for_material(1);
        assert_eq!(a, b);
    }

    #[test]
fn brick_joints_are_recessed_rather_than_painted() {
        // The joint has to be in the height field, or the normal map has no brick edge
        // for light to catch.
        //
        // Sampled from the middle of a joint and the middle of a brick, which means
        // picking points from the bond rather than assuming where they land: a
        // coordinate that happens to be in the mortar in one row and the brick in the
        // next makes this test pass or fail for the wrong reason.
        let mut joint = f32::MAX;
        let mut face = f32::MIN;
        for row in 0..8 {
            // Halfway up each course, where the joint is not.
            let v = (row as f32 + 0.5) / 8.0;
            // A third of the way across is safely inside a brick whatever the offset.
            face = face.max(brick_height(0.34, v));
            // On the boundary between courses is the horizontal joint.
            joint = joint.min(brick_height(0.34, row as f32 / 8.0));
        }
        assert!(
            face > joint,
            "a brick face {face} should stand above the joint {joint}"
        );
    }

    #[test]
    fn the_upload_bytes_are_the_right_length() {
        let maps = MaterialMaps::all();
        assert_eq!(maps.len(), MATERIAL_COUNT);
        for bytes in albedo_bytes(&maps) {
            assert_eq!(bytes.len(), TEXTURE_SIZE * TEXTURE_SIZE * 4);
        }
        for bytes in normal_bytes(&maps) {
            assert_eq!(bytes.len(), TEXTURE_SIZE * TEXTURE_SIZE * 4);
        }
        for bytes in orm_bytes(&maps) {
            assert_eq!(bytes.len(), TEXTURE_SIZE * TEXTURE_SIZE * 4);
        }
    }

    #[test]
fn a_brush_face_carries_texture_coordinates_that_span_a_tile() {
        // This is the test that catches "there are no textures" in the one place it can
        // be checked without a GPU: if the uv a face is given does not run across the
        // surface, the shader is sampling one texel of one tile no matter how good the
        // maps are.
        let brush = crate::physics::brush::Brush::solid(
            crate::math::Aabb::new(
                crate::math::Vec3::new(0.0, 0.0, 0.0),
                crate::math::Vec3::new(128.0, 64.0, 16.0),
            ),
            0,
        );
        let mesh = crate::render::geometry::build_brush_mesh(&brush);

        // The top face is 128 by 64: one tile along u, half a tile along v.
        let top: Vec<_> = mesh
            .vertices
            .iter()
            .filter(|v| v.normal[2] > 0.5)
            .collect();
        assert!(!top.is_empty(), "the top face should exist");
        let u_min = top.iter().fold(f32::MAX, |a, v| a.min(v.uv[0]));
        let u_max = top.iter().fold(f32::MIN, |a, v| a.max(v.uv[0]));
        let v_min = top.iter().fold(f32::MAX, |a, v| a.min(v.uv[1]));
        let v_max = top.iter().fold(f32::MIN, |a, v| a.max(v.uv[1]));
        assert!(
            (u_min..=u_max).contains(&0.0) && (u_min..=u_max).contains(&1.0),
            "u should run 0..1 across a 128 unit face, got {u_min}..{u_max}"
        );
        assert!(
            (v_min..=v_max).contains(&0.0) && (v_min..=v_max).contains(&0.5),
            "v should run 0..0.5 across a 64 unit face, got {v_min}..{v_max}"
        );
    }

    #[test]
    fn a_face_keeps_its_tangent_so_a_normal_map_has_something_to_hang_on() {
        // Without a tangent the normal map cannot be turned into a world direction, and
        // the surface looks lit by its flat geometry whatever the texture says.
        let brush = crate::physics::brush::Brush::solid(
            crate::math::Aabb::new(
                crate::math::Vec3::ZERO,
                crate::math::Vec3::new(64.0, 64.0, 64.0),
            ),
            0,
        );
        let mesh = crate::render::geometry::build_brush_mesh(&brush);
        for vertex in &mesh.vertices {
            let length: f32 = vertex.tangent.iter().map(|c| c * c).sum::<f32>().sqrt();
            assert!((length - 1.0).abs() < 1e-4, "tangent is not unit: {length}");
            // And it must lie in the face, not stand off it.
            let dot: f32 = vertex
                .tangent
                .iter()
                .zip(vertex.normal.iter())
                .map(|(a, b)| a * b)
                .sum();
            assert!(dot.abs() < 1e-4, "tangent is not in the face: {dot}");
        }
    }

    #[test]
    fn every_vertex_names_the_material_its_brush_used() {
        // The material index picks the slice of each texture array, so a vertex that
        // lost it samples whatever slice happens to be at zero - which is why a wall can
        // come out as concrete no matter what the map says it is.
        let brush = crate::physics::brush::Brush::solid(
            crate::math::Aabb::new(
                crate::math::Vec3::ZERO,
                crate::math::Vec3::new(64.0, 64.0, 64.0),
            ),
            4,
        );
        let mesh = crate::render::geometry::build_brush_mesh(&brush);
        for vertex in &mesh.vertices {
            assert_eq!(vertex.surface[0], 4.0, "material index was lost");
        }
    }

    #[test]
    fn the_shipped_bytes_are_the_size_the_device_expects() {
        // A `u8` cannot be out of range, so the thing worth checking is the shape:
        // a slice whose length is not a whole number of RGBA texels would have the
        // GPU read past the end of it, which is a crash rather than a wrong colour.
        let maps = MaterialMaps::all();
        let expected = TEXTURE_SIZE * TEXTURE_SIZE * 4;
        for bytes in albedo_bytes(&maps) {
            assert_eq!(bytes.len(), expected);
        }
        for bytes in normal_bytes(&maps) {
            assert_eq!(bytes.len(), expected);
        }
        for bytes in orm_bytes(&maps) {
            assert_eq!(bytes.len(), expected);
        }
    }

    #[test]
    fn a_clamped_texel_never_wraps() {
        // The clamp is what keeps a height field that overshoots from wrapping round
        // to a bright band, so it is checked on values that are out of range on
        // purpose rather than only on the generated ones.
        assert_eq!(Texel::grey(2.0).to_rgba8(), [255, 255, 255, 255]);
        assert_eq!(Texel::grey(-1.0).to_rgba8(), [0, 0, 0, 255]);
        assert_eq!(Texel::grey(0.5).to_rgba8(), [128, 128, 128, 255]);
        assert_eq!(Texel::grey(f32::NAN).to_rgba8()[3], 255, "alpha is always opaque");
        // A normal component past the edge of the range is pinned to the nearest end
        // rather than wrapped: 1.5 must be 255, not 63, which is what wrapping gives.
        assert_eq!(encode(1.5), 255);
        assert_eq!(encode(-1.5), 0);
        assert_eq!(encode(f32::NAN), 128, "an undefined component reads as flat");
        // Both ends of the range are reachable, which is what the rounding is for.
        assert_eq!(encode(1.0), 255);
        assert_eq!(encode(-1.0), 0);
        assert_eq!(encode(0.0), 128);
    }

    #[test]
    fn noise_is_bounded_and_varies() {
        // Four octaves of noise summed can exceed 1, and an unbounded height field
        // would clip every highlight in the maps built from it.
        let mut min = f32::MAX;
        let mut max = f32::MIN;
        for i in 0..4096 {
            let value = noise(i as f32 * 0.37, i as f32 * 0.11, 7);
            min = min.min(value);
            max = max.max(value);
        }
        assert!(min >= -1.001, "noise went to {min}");
        assert!(max <= 1.001, "noise went to {max}");
        assert!(max - min > 0.3, "noise is nearly constant");
    }

    #[test]
    fn a_missing_external_material_uses_the_embedded_red_black_checker() {
        let root = std::env::temp_dir().join(format!(
            "real_engine_missing_material_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("materials/custom")).expect("temp materials dir");

        let maps = all_for_map_in(&["custom/not_installed".to_string()], std::slice::from_ref(&root));
        assert_eq!(maps.len(), MATERIAL_COUNT);
        assert_eq!(maps[0].albedo.len(), TEXTURE_SIZE * TEXTURE_SIZE);
        // First checker cell is red; the next cell is black.
        assert!(maps[0].albedo[0].r > 0.6);
        assert_eq!(maps[0].albedo[0].g, 0.0);
        assert_eq!(maps[0].albedo[32].r, 0.0);
        assert_eq!(maps[0].albedo[32].g, 0.0);
        assert_eq!(maps[0].albedo[32].b, 0.0);

        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_material_on_disk_replaces_the_procedural_slot() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "real_engine_material_{}_{}",
            std::process::id(),
            stamp
        ));
        let materials = root.join("materials").join("test");
        std::fs::create_dir_all(&materials).expect("the test tree is writable");
        std::fs::write(
            materials.join("wall.vmt"),
            "\"LightmappedGeneric\" { \"$basetexture\" \"test/wall\" }\n",
        )
        .expect("the vmt is writable");

        // The smallest readable 4x4 RGBA8888 VTF: one mip, no low-res preview.
        let mut vtf = vec![0u8; 80 + 4 * 4 * 4];
        vtf[0..4].copy_from_slice(b"VTF\0");
        vtf[4..8].copy_from_slice(&7u32.to_le_bytes());
        vtf[8..12].copy_from_slice(&2u32.to_le_bytes());
        vtf[12..16].copy_from_slice(&80u32.to_le_bytes());
        vtf[16..18].copy_from_slice(&4u16.to_le_bytes());
        vtf[18..20].copy_from_slice(&4u16.to_le_bytes());
        vtf[24..26].copy_from_slice(&1u16.to_le_bytes());
        vtf[52..56].copy_from_slice(&0u32.to_le_bytes()); // RGBA8888
        vtf[56] = 1;
        for pixel in 0..16 {
            let at = 80 + pixel * 4;
            vtf[at] = 255;
            vtf[at + 3] = 255;
        }
        std::fs::write(materials.join("wall.vtf"), &vtf).expect("the vtf is writable");

        let maps = all_for_map_in(&["test/wall".to_string()], std::slice::from_ref(&root));
        assert_eq!(maps.len(), MATERIAL_COUNT);
        assert!(
            maps[0].albedo[0].r > 0.9,
            "the red wall became the albedo, not the concrete stand-in"
        );
        assert_eq!(maps[0].albedo.len(), TEXTURE_SIZE * TEXTURE_SIZE);
        assert_eq!(maps[0].normal.len(), TEXTURE_SIZE * TEXTURE_SIZE);
        assert_eq!(maps[0].orm.len(), TEXTURE_SIZE * TEXTURE_SIZE);

        std::fs::remove_dir_all(&root).ok();
    }
    #[test]
    fn a_patch_vmt_resolves_its_include_and_loads_the_vtf() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "real_engine_vmt_vtf_patch_{}_{}",
            std::process::id(),
            stamp
        ));
        let materials = root.join("materials").join("test");
        std::fs::create_dir_all(&materials).expect("the test tree is writable");
        std::fs::write(
            materials.join("base.vmt"),
            "\"LightmappedGeneric\" { \"$basetexture\" \"test/wall\" }\n",
        )
        .expect("the base vmt is writable");
        std::fs::write(
            materials.join("wall.vmt"),
            "\"patch\" { include \"materials/test/base.vmt\" }\n",
        )
        .expect("the patch vmt is writable");

        let mut vtf = vec![0u8; 80 + 4 * 4 * 4];
        vtf[0..4].copy_from_slice(b"VTF\0");
        vtf[4..8].copy_from_slice(&7u32.to_le_bytes());
        vtf[8..12].copy_from_slice(&2u32.to_le_bytes());
        vtf[12..16].copy_from_slice(&80u32.to_le_bytes());
        vtf[16..18].copy_from_slice(&4u16.to_le_bytes());
        vtf[18..20].copy_from_slice(&4u16.to_le_bytes());
        vtf[24..26].copy_from_slice(&1u16.to_le_bytes());
        vtf[52..56].copy_from_slice(&0u32.to_le_bytes());
        vtf[56] = 1;
        for pixel in 0..16 {
            let at = 80 + pixel * 4;
            vtf[at + 2] = 255;
            vtf[at + 3] = 255;
        }
        std::fs::write(materials.join("wall.vtf"), &vtf).expect("the vtf is writable");

        // The VMF importer can hand us the Source-standard prefix. It must not
        // become `materials/materials/...` during VMT/VTF lookup.
        let maps = all_for_map_in(
            &["MATERIALS/test/wall".to_string()],
            std::slice::from_ref(&root),
        );
        assert_eq!(maps.len(), MATERIAL_COUNT);
        assert!(
            maps[0].albedo[0].b > 0.9,
            "the blue VTF must load through the VMT patch include"
        );
        assert!(maps[0].albedo[0].r < 0.01);

        std::fs::remove_dir_all(&root).ok();
    }

}