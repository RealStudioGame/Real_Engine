//! Valve's compiled `.bsp`, read into this engine's map data.
//!
//! The binary format is the one Hammer produces: a 64-entry lump table, and
//! inside it the planes, vertices, edges, faces and texture metadata that make
//! up the world, plus the entity text and the brush list. This engine does not
//! use Source's BSP tree for collision - [`crate::physics::bsp::BspTree`] is
//! built from brush bounds - but it does read the geometry, because a real map
//! is not a list of boxes and an engine that only renders boxes cannot show one.
//!
//! # What is read
//!
//! | lump | use |
//! |------|-----|
//! | planes, vertices, edges, surfedges, faces | polygon geometry |
//! | texinfo, texdata, string data/table | material names and texture coordinates |
//! | models | world bounds |
//! | brushes, brushsides | collision boxes |
//! | entities | spawn point, lights, sun |
//!
//! Displacements are read as their base face: a terrain patch renders as the
//! flat tessellation the compiler started from rather than as nothing. Baked
//! lightmaps are not sampled yet; the engine lights the triangles with its own
//! sun and point lights, the same way it lights the box formats.
//!
//! # Why the geometry has its own vertex type
//!
//! [`crate::physics::map::MapData`] is also what the editor and the network
//! exchange, so it should not grow a renderer type. [`MapVertex`] is a neutral
//! triangle vertex: position, normal, UV, slot and light. The renderer turns it
//! into its own [`crate::render::Vertex`] when it builds the mesh.

use crate::core::keyvalues;
use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::map::{MapData, MapLight, MapVertex, SunSettings};
use crate::physics::trace::{
    Contents, CONTENTS_EMPTY, CONTENTS_GRATE, CONTENTS_PLAYERCLIP, CONTENTS_SLIME, CONTENTS_SOLID,
    CONTENTS_WATER, CONTENTS_WINDOW,
};

/// The four bytes at the start of a Valve-compiled map: `V`, `B`, `S`, `P`.
pub const MAGIC: [u8; 4] = *b"VBSP";

/// Header bytes: magic, version, 64 lumps, map revision.
const HEADER_BYTES: usize = 4 + 4 + 64 * 16 + 4;

/// Bytes in one lump table entry.
const LUMP_BYTES: usize = 16;

/// Versions this reader knows: Source 2004 through the 2007+ maps.
const VERSIONS: [i32; 3] = [19, 20, 21];

/// The 64 lump indices used here.
mod lump {
    pub const ENTITIES: usize = 0;
    pub const PLANES: usize = 1;
    pub const TEXDATA: usize = 2;
    pub const VERTICES: usize = 3;
    pub const TEXINFO: usize = 6;
    pub const FACES: usize = 7;
    pub const EDGES: usize = 12;
    pub const SURFEDGES: usize = 13;
    pub const MODELS: usize = 14;
    pub const BRUSHES: usize = 18;
    pub const BRUSHSIDES: usize = 19;
    pub const PAKFILE: usize = 40;
    pub const TEXDATA_STRING_DATA: usize = 43;
    pub const TEXDATA_STRING_TABLE: usize = 44;
    pub const FACES_HDR: usize = 58;
}

/// How far outside a brush plane a point may sit and still belong to the brush.
const PLANE_EPSILON: f32 = 0.1;

/// Why a compiled map could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VbspError {
    /// The file is too short to hold a header.
    TooShort { needed: usize, had: usize },
    /// The magic is not `VBSP`.
    NotVbsp,
    /// A version this build does not know.
    Version { found: i32 },
    /// A lump points outside the file.
    BadLump {
        index: usize,
        offset: usize,
        length: usize,
    },
    /// A lump is too short for the record it claims to hold.
    TruncatedLump {
        index: usize,
        needed: usize,
        had: usize,
    },
    /// A Source LZMA-compressed lump could not be decoded.
    Decompression { index: usize, reason: String },
    /// The file has no world geometry at all.
    NoGeometry,
    /// The entity text is broken enough that the spawn point cannot be trusted.
    BadEntities(keyvalues::KvError),
}

impl std::fmt::Display for VbspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VbspError::TooShort { needed, had } => {
                write!(f, ".bsp is too short: needed {needed} bytes, had {had}")
            }
            VbspError::NotVbsp => write!(f, "not a Valve .bsp file"),
            VbspError::Version { found } => {
                write!(f, ".bsp version {found}; this build reads 19 to 21")
            }
            VbspError::BadLump {
                index,
                offset,
                length,
            } => write!(
                f,
                ".bsp lump {index} points outside the file (offset {offset}, length {length})"
            ),
            VbspError::TruncatedLump { index, needed, had } => write!(
                f,
                ".bsp lump {index} ends early: needed {needed} bytes, had {had}"
            ),
            VbspError::Decompression { index, reason } => {
                write!(f, ".bsp lump {index} LZMA decompression failed: {reason}")
            }
            VbspError::NoGeometry => write!(f, "the .bsp has no faces to draw"),
            VbspError::BadEntities(error) => write!(f, "the .bsp entity lump: {error}"),
        }
    }
}

impl std::error::Error for VbspError {}

/// One lump table entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Lump {
    offset: usize,
    length: usize,
    /// Source stores the uncompressed byte count here for LZMA-compressed lumps.
    four_cc: u32,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawPlane {
    normal: Vec3,
    dist: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawEdge {
    v: [u16; 2],
}

#[derive(Clone, Copy, Debug, Default)]
struct RawFace {
    planenum: u16,
    side: u8,
    firstedge: i32,
    numedges: i32,
    texinfo: i16,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawTexInfo {
    texture_vecs: [[f32; 4]; 2],
    flags: i32,
    texdata: i32,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawTexData {
    name_id: i32,
    width: i32,
    height: i32,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawModel {
    mins: Vec3,
    maxs: Vec3,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawBrush {
    firstside: i32,
    numsides: i32,
    contents: i32,
}

#[derive(Clone, Copy, Debug, Default)]
struct RawBrushSide {
    planenum: u16,
}

static EMBEDDED_MATERIALS: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>>,
> = std::sync::OnceLock::new();

fn embedded_materials() -> &'static std::sync::Mutex<std::collections::HashMap<String, Vec<u8>>> {
    EMBEDDED_MATERIALS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Read a map-packed VMT/VTF, if the active BSP contains it in its pakfile lump.
pub fn embedded_material_file(relative: &str) -> Option<Vec<u8>> {
    let key = relative
        .replace('\\', "/")
        .trim_start_matches('/')
        .to_ascii_lowercase();
    embedded_materials().lock().ok()?.get(&key).cloned()
}

/// Clear map-local resources before a different map is resolved.
pub fn clear_embedded_materials() {
    if let Ok(mut current) = embedded_materials().lock() {
        current.clear();
    }
}

fn mount_embedded_materials(pakfile: &[u8]) {
    const MAX_FILES: usize = 20_000;
    const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
    const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
    let mut found = std::collections::HashMap::new();
    let mut total = 0u64;
    if pakfile.starts_with(b"PK\x03\x04") {
        if let Ok(mut archive) = zip::ZipArchive::new(std::io::Cursor::new(pakfile)) {
            let count = archive.len().min(MAX_FILES);
            for index in 0..count {
                let Ok(mut file) = archive.by_index(index) else {
                    continue;
                };
                let name = file.name().replace('\\', "/");
                let lower = name.to_ascii_lowercase();
                let safe_path = lower.starts_with("materials/")
                    && !lower.contains(':')
                    && !lower
                        .split('/')
                        .any(|part| part.is_empty() || part == "." || part == "..");
                if !safe_path
                    || !(lower.ends_with(".vmt") || lower.ends_with(".vtf"))
                    || file.size() > MAX_FILE_BYTES
                    || total.saturating_add(file.size()) > MAX_TOTAL_BYTES
                {
                    continue;
                }
                let declared_size = file.size();
                let mut bytes = Vec::with_capacity(declared_size as usize);
                // Bound the actual decompressed stream too; ZIP headers are
                // untrusted and must not be allowed to overrun their declared size.
                let mut bounded = std::io::Read::take(&mut file, MAX_FILE_BYTES + 1);
                if std::io::Read::read_to_end(&mut bounded, &mut bytes).is_ok()
                    && bytes.len() as u64 == declared_size
                    && bytes.len() as u64 <= MAX_FILE_BYTES
                {
                    total += bytes.len() as u64;
                    found.insert(lower, bytes);
                }
            }
        }
    }
    if let Ok(mut current) = embedded_materials().lock() {
        *current = found;
    }
}

/// Read a Valve-compiled `.bsp` into this engine's map data.
pub fn read(bytes: &[u8]) -> Result<MapData, VbspError> {
    if bytes.len() < HEADER_BYTES {
        return Err(VbspError::TooShort {
            needed: HEADER_BYTES,
            had: bytes.len(),
        });
    }
    if bytes.get(..4) != Some(&MAGIC) {
        return Err(VbspError::NotVbsp);
    }
    let version = i32_at(bytes, 4)?;
    if !VERSIONS.contains(&version) {
        return Err(VbspError::Version { found: version });
    }

    let mut lumps = [Lump::default(); 64];
    for (index, slot) in lumps.iter_mut().enumerate() {
        let at = 8 + index * LUMP_BYTES;
        let offset = i32_at(bytes, at)?;
        let length = i32_at(bytes, at + 4)?;
        let four_cc = u32_at(bytes, at + 12).unwrap_or(0);
        if offset < 0 || length < 0 {
            continue;
        }
        let (offset, length) = (offset as usize, length as usize);
        let end = offset.checked_add(length).unwrap_or(usize::MAX);
        if length > 0 && (offset >= bytes.len() || end > bytes.len()) {
            return Err(VbspError::BadLump {
                index,
                offset,
                length,
            });
        }
        *slot = Lump {
            offset,
            length,
            four_cc,
        };
    }

    let pakfile = lump_bytes(bytes, lumps[lump::PAKFILE], lump::PAKFILE)?;

    let planes = read_planes(&lump_bytes(bytes, lumps[lump::PLANES], lump::PLANES)?)?;
    let vertices = read_vertices(&lump_bytes(bytes, lumps[lump::VERTICES], lump::VERTICES)?)?;
    let edges = read_edges(&lump_bytes(bytes, lumps[lump::EDGES], lump::EDGES)?)?;
    let surfedges = read_i32s(&lump_bytes(bytes, lumps[lump::SURFEDGES], lump::SURFEDGES)?)?;
    let texinfos = read_texinfos(&lump_bytes(bytes, lumps[lump::TEXINFO], lump::TEXINFO)?)?;
    let texdatas = read_texdatas(&lump_bytes(bytes, lumps[lump::TEXDATA], lump::TEXDATA)?)?;
    let models = read_models(&lump_bytes(bytes, lumps[lump::MODELS], lump::MODELS)?)?;
    let brushes = read_brushes(&lump_bytes(bytes, lumps[lump::BRUSHES], lump::BRUSHES)?)?;
    let brush_sides = read_brush_sides(&lump_bytes(
        bytes,
        lumps[lump::BRUSHSIDES],
        lump::BRUSHSIDES,
    )?)?;

    let mut faces = read_faces(&lump_bytes(bytes, lumps[lump::FACES], lump::FACES)?)?;
    let hdr_faces = read_faces(&lump_bytes(bytes, lumps[lump::FACES_HDR], lump::FACES_HDR)?)?;
    if !hdr_faces.is_empty() {
        faces = hdr_faces;
    }
    if faces.is_empty() {
        return Err(VbspError::NoGeometry);
    }

    let string_data = lump_bytes(
        bytes,
        lumps[lump::TEXDATA_STRING_DATA],
        lump::TEXDATA_STRING_DATA,
    )?;
    let string_table = read_i32s(&lump_bytes(
        bytes,
        lumps[lump::TEXDATA_STRING_TABLE],
        lump::TEXDATA_STRING_TABLE,
    )?)?;

    let names = texdata_names(&texdatas, &string_data, &string_table);
    let mut slots: [Option<String>; crate::render::texture::MATERIAL_COUNT] =
        std::array::from_fn(|_| None);
    let missing_slot = crate::physics::map::material_index("debug").unwrap_or(8) as usize;
    slots[missing_slot] = Some(crate::render::texture::MISSING_MATERIAL_NAME.to_string());
    let mut slot_for_texdata = vec![0u16; texdatas.len()];
    for (index, name) in names.iter().enumerate() {
        slot_for_texdata[index] = material_slot(name, &mut slots);
    }

    let entities = entities(bytes, lumps[lump::ENTITIES])?;
    let spawn = spawn_point(&entities);
    let lights = point_lights(&entities);
    let sun = sun_settings(&entities);

    let mut surfaces = Vec::new();
    for face in &faces {
        let texinfo = match usize::try_from(face.texinfo)
            .ok()
            .and_then(|index| texinfos.get(index))
        {
            Some(texinfo) => texinfo,
            None => continue,
        };
        // SURF_SKY2D, SURF_SKY, SURF_TRIGGER, SURF_NODRAW and SURF_SKIP
        // are not ordinary world albedo faces. Drawing them as flat materials
        // is the source of many grey/blocked-looking surfaces in Source maps.
        const SURF_NOT_DRAWN: i32 = 0x0002 | 0x0004 | 0x0040 | 0x0080 | 0x0200;
        if texinfo.flags & SURF_NOT_DRAWN != 0 {
            continue;
        }
        let texdata_index = usize::try_from(texinfo.texdata).unwrap_or(usize::MAX);
        let slot = slot_for_texdata
            .get(texdata_index)
            .copied()
            .unwrap_or(missing_slot as u16);
        let (uv_scale_u, uv_scale_v) = texdatas
            .get(texdata_index)
            .map(|data| {
                (
                    if data.width > 0 {
                        1.0 / data.width as f32
                    } else {
                        1.0 / 128.0
                    },
                    if data.height > 0 {
                        1.0 / data.height as f32
                    } else {
                        1.0 / 128.0
                    },
                )
            })
            .unwrap_or((1.0 / 128.0, 1.0 / 128.0));

        let normal = plane_normal(planes.get(face.planenum as usize), face.side);
        let mut polygon: Vec<Vec3> = Vec::new();
        let mut uvs: Vec<[f32; 2]> = Vec::new();
        for offset in 0..face.numedges.max(0) {
            let Some(se) = surfedges.get((face.firstedge + offset) as usize) else {
                break;
            };
            let edge_index = se.unsigned_abs() as usize;
            let Some(edge) = edges.get(edge_index) else {
                break;
            };
            let vertex_index = edge.v[if *se < 0 { 1 } else { 0 }] as usize;
            let Some(vertex) = vertices.get(vertex_index) else {
                break;
            };
            polygon.push(*vertex);
            uvs.push([
                texture_coord(*vertex, texinfo.texture_vecs[0]) * uv_scale_u,
                texture_coord(*vertex, texinfo.texture_vecs[1]) * uv_scale_v,
            ]);
        }
        if polygon.len() < 3 {
            continue;
        }

        // A face with a displacement still has its base polygon. Reading the
        // displacement vertices is a separate job; using the base keeps the
        // surface visible instead of leaving a hole where the terrain is.
        for triangle in 1..polygon.len() - 1 {
            for index in [0, triangle, triangle + 1] {
                surfaces.push(MapVertex {
                    position: polygon[index],
                    normal,
                    uv: uvs[index],
                    material: slot,
                    light: 1.0,
                });
            }
        }
    }

    if surfaces.is_empty() {
        return Err(VbspError::NoGeometry);
    }

    let mut collision = brush_bounds(&brushes, &brush_sides, &planes);
    // A model's bounds are the compiler's own statement of where the world is.
    // Using them as a fallback means a map whose brush sides could not be solved
    // still has a floor to stand on instead of an empty collision world.
    if collision.is_empty() {
        if let Some(model) = models.first() {
            if model.maxs.x > model.mins.x
                && model.maxs.y > model.mins.y
                && model.maxs.z > model.mins.z
            {
                collision.push(Brush::new(
                    Aabb::new(model.mins, model.maxs),
                    CONTENTS_SOLID,
                ));
            }
        }
    }

    mount_embedded_materials(&pakfile);

    Ok(MapData {
        spawn,
        brushes: collision,
        lights,
        surfaces,
        material_names: slots
            .into_iter()
            .map(|name| name.unwrap_or_default())
            .collect(),
        named_materials: Vec::new(),
        sun,
    })
}

/// The bytes of one lump, or an error naming it when the table lied.
fn lump_bytes(bytes: &[u8], lump: Lump, index: usize) -> Result<Vec<u8>, VbspError> {
    if lump.length == 0 {
        return Ok(Vec::new());
    }
    let end = lump
        .offset
        .checked_add(lump.length)
        .ok_or(VbspError::BadLump {
            index,
            offset: lump.offset,
            length: lump.length,
        })?;
    let data = bytes.get(lump.offset..end).ok_or(VbspError::BadLump {
        index,
        offset: lump.offset,
        length: lump.length,
    })?;

    if data.get(..4) != Some(b"LZMA") {
        if lump.four_cc != 0 {
            return Err(VbspError::Decompression {
                index,
                reason: "fourCC marks this lump compressed, but its header is not LZMA".to_string(),
            });
        }
        return Ok(data.to_vec());
    }

    if data.len() < 17 {
        return Err(VbspError::Decompression {
            index,
            reason: "compressed lump is shorter than its 17-byte header".to_string(),
        });
    }
    let expected = u32_at(data, 4).ok_or(VbspError::Decompression {
        index,
        reason: "missing uncompressed length".to_string(),
    })? as usize;
    let compressed = u32_at(data, 8).ok_or(VbspError::Decompression {
        index,
        reason: "missing compressed length".to_string(),
    })? as usize;
    const MAX_DECOMPRESSED_LUMP: usize = 512 * 1024 * 1024;
    if expected == 0 || expected > MAX_DECOMPRESSED_LUMP {
        return Err(VbspError::Decompression {
            index,
            reason: format!("uncompressed size {expected} is invalid or exceeds the safety limit"),
        });
    }
    if lump.four_cc != 0 && lump.four_cc as usize != expected {
        return Err(VbspError::Decompression {
            index,
            reason: format!(
                "header size {expected} does not match lump table size {}",
                lump.four_cc
            ),
        });
    }
    let compressed_end = 17usize
        .checked_add(compressed)
        .ok_or(VbspError::Decompression {
            index,
            reason: "compressed length overflow".to_string(),
        })?;
    let payload = data
        .get(12..compressed_end)
        .ok_or(VbspError::Decompression {
            index,
            reason: "compressed payload is truncated".to_string(),
        })?;
    if payload.len() < 5 {
        return Err(VbspError::Decompression {
            index,
            reason: "LZMA properties are missing".to_string(),
        });
    }

    // Source's LZMA lump header stores the five LZMA properties and payload,
    // while lzma-rs consumes the standard 13-byte LZMA-Alone header. Rebuild
    // that header from Source's uncompressed byte count before decoding.
    let mut stream = Vec::with_capacity(payload.len() + 8);
    stream.extend_from_slice(&payload[..5]);
    stream.extend_from_slice(&(expected as u64).to_le_bytes());
    stream.extend_from_slice(&payload[5..]);
    let mut decoded = Vec::with_capacity(expected);
    let options = lzma_rs::decompress::Options {
        memlimit: Some(MAX_DECOMPRESSED_LUMP),
        ..Default::default()
    };
    lzma_rs::lzma_decompress_with_options(
        &mut std::io::Cursor::new(stream),
        &mut decoded,
        &options,
    )
    .map_err(|error| VbspError::Decompression {
        index,
        reason: error.to_string(),
    })?;
    if decoded.len() != expected {
        return Err(VbspError::Decompression {
            index,
            reason: format!("decoded {} bytes, expected {expected}", decoded.len()),
        });
    }
    Ok(decoded)
}

fn read_planes(bytes: &[u8]) -> Result<Vec<RawPlane>, VbspError> {
    const SIZE: usize = 20;
    let mut planes = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        planes.push(RawPlane {
            normal: Vec3::new(f32_at(record, 0)?, f32_at(record, 4)?, f32_at(record, 8)?),
            dist: f32_at(record, 12)?,
        });
    }
    Ok(planes)
}

fn read_vertices(bytes: &[u8]) -> Result<Vec<Vec3>, VbspError> {
    const SIZE: usize = 12;
    let mut vertices = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        vertices.push(Vec3::new(
            f32_at(record, 0)?,
            f32_at(record, 4)?,
            f32_at(record, 8)?,
        ));
    }
    Ok(vertices)
}

fn read_edges(bytes: &[u8]) -> Result<Vec<RawEdge>, VbspError> {
    const SIZE: usize = 4;
    let mut edges = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        edges.push(RawEdge {
            v: [u16_at(record, 0)?, u16_at(record, 2)?],
        });
    }
    Ok(edges)
}

fn read_i32s(bytes: &[u8]) -> Result<Vec<i32>, VbspError> {
    let mut values = Vec::with_capacity(bytes.len() / 4);
    for record in bytes.chunks_exact(4) {
        values.push(i32_at(record, 0)?);
    }
    Ok(values)
}

fn read_faces(bytes: &[u8]) -> Result<Vec<RawFace>, VbspError> {
    const SIZE: usize = 56;
    let mut faces = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        faces.push(RawFace {
            planenum: u16_at(record, 0)?,
            side: u8_at(record, 2)?,
            firstedge: i32_at(record, 4)?,
            numedges: i16_at(record, 8)? as i32,
            texinfo: i16_at(record, 10)?,
        });
    }
    Ok(faces)
}

fn read_texinfos(bytes: &[u8]) -> Result<Vec<RawTexInfo>, VbspError> {
    const SIZE: usize = 72;
    let mut infos = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        infos.push(RawTexInfo {
            texture_vecs: [
                [
                    f32_at(record, 0)?,
                    f32_at(record, 4)?,
                    f32_at(record, 8)?,
                    f32_at(record, 12)?,
                ],
                [
                    f32_at(record, 16)?,
                    f32_at(record, 20)?,
                    f32_at(record, 24)?,
                    f32_at(record, 28)?,
                ],
            ],
            flags: i32_at(record, 64)?,
            texdata: i32_at(record, 68)?,
        });
    }
    Ok(infos)
}

fn read_texdatas(bytes: &[u8]) -> Result<Vec<RawTexData>, VbspError> {
    const SIZE: usize = 32;
    let mut data = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        data.push(RawTexData {
            name_id: i32_at(record, 12)?,
            width: i32_at(record, 16)?,
            height: i32_at(record, 20)?,
        });
    }
    Ok(data)
}

fn read_models(bytes: &[u8]) -> Result<Vec<RawModel>, VbspError> {
    const SIZE: usize = 48;
    let mut models = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        models.push(RawModel {
            mins: Vec3::new(f32_at(record, 0)?, f32_at(record, 4)?, f32_at(record, 8)?),
            maxs: Vec3::new(
                f32_at(record, 12)?,
                f32_at(record, 16)?,
                f32_at(record, 20)?,
            ),
        });
    }
    Ok(models)
}

fn read_brushes(bytes: &[u8]) -> Result<Vec<RawBrush>, VbspError> {
    const SIZE: usize = 12;
    let mut brushes = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        brushes.push(RawBrush {
            firstside: i32_at(record, 0)?,
            numsides: i32_at(record, 4)?,
            contents: i32_at(record, 8)?,
        });
    }
    Ok(brushes)
}

fn read_brush_sides(bytes: &[u8]) -> Result<Vec<RawBrushSide>, VbspError> {
    const SIZE: usize = 8;
    let mut sides = Vec::with_capacity(bytes.len() / SIZE);
    for record in bytes.chunks_exact(SIZE) {
        sides.push(RawBrushSide {
            planenum: u16_at(record, 0)?,
        });
    }
    Ok(sides)
}

/// The name of each texdata entry, by index.
fn texdata_names(data: &[RawTexData], string_data: &[u8], table: &[i32]) -> Vec<String> {
    data.iter()
        .map(|entry| {
            let offset = usize::try_from(entry.name_id)
                .ok()
                .and_then(|index| table.get(index))
                .and_then(|offset| usize::try_from(*offset).ok());
            let Some(offset) = offset else {
                return String::new();
            };
            let rest = string_data.get(offset..).unwrap_or(&[]);
            let end = rest
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(rest.len());
            String::from_utf8_lossy(&rest[..end]).into_owned()
        })
        .collect()
}

/// Map a material path to one of the renderer's palette slots.
///
/// Source names are paths, often with a detail suffix: `concrete/concretefloor001a`,
/// `metal/metalwall005b`. Matching the family in the path is how a compiled map
/// lands on a sensible procedural surface even before its `.vmt` is found. The
/// original spelling is kept in the slot so the texture loader can still look up
/// the real asset.
fn material_slot(name: &str, assigned: &mut [Option<String>]) -> u16 {
    const KEYS: [(&str, u16); 18] = [
        ("concrete_dark", 17),
        ("concrete", 0),
        ("brick", 1),
        ("plaster", 2),
        ("grass", 3),
        ("metal", 4),
        ("gold", 5),
        ("water", 6),
        ("black", 7),
        ("wood_dark", 16),
        ("wood", 9),
        ("denim", 10),
        ("tile", 11),
        ("gravel", 12),
        ("rust", 13),
        ("carpet", 14),
        ("panel", 15),
        ("debug", 8),
    ];
    let missing_slot = crate::physics::map::material_index("debug").unwrap_or(8) as usize;
    if name.trim().is_empty()
        || name.eq_ignore_ascii_case(crate::render::texture::MISSING_MATERIAL_NAME)
    {
        return missing_slot as u16;
    }
    if let Some((slot, _)) = assigned.iter().enumerate().find(|(_, entry)| {
        entry
            .as_deref()
            .is_some_and(|old| old.eq_ignore_ascii_case(name))
    }) {
        return slot as u16;
    }
    let lower = name.to_ascii_lowercase();
    for (key, slot) in KEYS {
        if !lower.contains(key) {
            continue;
        }
        let slot = slot as usize;
        if key == "debug" {
            return missing_slot as u16;
        }
        if assigned[slot].is_none() {
            assigned[slot] = Some(name.to_string());
            return slot as u16;
        }
        if let Some((free, entry)) = assigned
            .iter_mut()
            .enumerate()
            .find(|(_, entry)| entry.is_none())
        {
            *entry = Some(name.to_string());
            return free as u16;
        }
        return missing_slot as u16;
    }
    if let Some((free, entry)) = assigned
        .iter_mut()
        .enumerate()
        .find(|(_, entry)| entry.is_none())
    {
        *entry = Some(name.to_string());
        return free as u16;
    }
    // Use all non-reserved slices before assigning the explicit missing checker.
    missing_slot as u16
}

fn plane_normal(plane: Option<&RawPlane>, side: u8) -> Vec3 {
    let normal = plane.map(|plane| plane.normal).unwrap_or(Vec3::UP);
    if side != 0 {
        -normal
    } else {
        normal
    }
}

fn texture_coord(point: Vec3, vec: [f32; 4]) -> f32 {
    point.x * vec[0] + point.y * vec[1] + point.z * vec[2] + vec[3]
}

/// Bounding boxes for the brush list, which is the collision world.
fn brush_bounds(brushes: &[RawBrush], sides: &[RawBrushSide], planes: &[RawPlane]) -> Vec<Brush> {
    let mut out = Vec::new();
    for brush in brushes {
        let first = brush.firstside.max(0) as usize;
        let count = brush.numsides.max(0) as usize;
        let Some(records) = sides.get(first..first.saturating_add(count)) else {
            continue;
        };
        let mut brush_planes: Vec<(Vec3, f32)> = Vec::with_capacity(records.len());
        for side in records {
            if let Some(plane) = planes.get(side.planenum as usize) {
                brush_planes.push((plane.normal, plane.dist));
            }
        }
        let Some(bounds) = enclose(&brush_planes) else {
            continue;
        };
        let contents = contents_from_source(brush.contents);
        if contents == CONTENTS_EMPTY {
            continue;
        }
        let collision_planes = brush_planes
            .iter()
            .map(|(normal, dist)| crate::physics::brush::BrushPlane {
                normal: *normal,
                dist: *dist,
            })
            .collect();
        out.push(Brush::new(bounds, contents).with_collision_planes(collision_planes));
    }
    out
}

/// The smallest box containing the intersection of the half-spaces.
fn enclose(planes: &[(Vec3, f32)]) -> Option<Aabb> {
    if planes.len() < 4 {
        return None;
    }
    let mut mins = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
    let mut maxs = Vec3::new(-f32::MAX, -f32::MAX, -f32::MAX);
    let mut found = false;
    for a in 0..planes.len() {
        for b in (a + 1)..planes.len() {
            for c in (b + 1)..planes.len() {
                let Some(point) = meet(planes[a], planes[b], planes[c]) else {
                    continue;
                };
                if planes
                    .iter()
                    .any(|(normal, dist)| normal.dot(point) - dist > PLANE_EPSILON)
                {
                    continue;
                }
                found = true;
                mins = mins.min(point);
                maxs = maxs.max(point);
            }
        }
    }
    if !found {
        return None;
    }
    if maxs.x - mins.x < 1e-3 || maxs.y - mins.y < 1e-3 || maxs.z - mins.z < 1e-3 {
        return None;
    }
    Some(Aabb::new(mins, maxs))
}

fn meet((a, da): (Vec3, f32), (b, db): (Vec3, f32), (c, dc): (Vec3, f32)) -> Option<Vec3> {
    let det = a.dot(b.cross(c));
    if det.abs() < 1e-6 {
        return None;
    }
    let point = (da * b.cross(c) + db * c.cross(a) + dc * a.cross(b)) / det;
    Some(point)
}

fn contents_from_source(contents: i32) -> Contents {
    let mut out = CONTENTS_EMPTY;
    if contents & 0x1 != 0 {
        out |= CONTENTS_SOLID;
    }
    if contents & 0x2 != 0 {
        out |= CONTENTS_WINDOW;
    }
    if contents & 0x8 != 0 {
        out |= CONTENTS_GRATE;
    }
    if contents & 0x10 != 0 {
        out |= CONTENTS_SLIME;
    }
    if contents & 0x20 != 0 {
        out |= CONTENTS_WATER;
    }
    if contents & 0x10000 != 0 {
        out |= CONTENTS_PLAYERCLIP;
    }
    out
}

/// The entity lump, parsed into one key list per entity.
fn entities(bytes: &[u8], lump: Lump) -> Result<Vec<keyvalues::Block>, VbspError> {
    let data = lump_bytes(bytes, lump, lump::ENTITIES)?;
    let end = data
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(data.len());
    let text = std::str::from_utf8(&data[..end]).map_err(|_| {
        // Entity text is ASCII in practice; a non-UTF-8 byte is a broken file,
        // not a reason to hand back a map with no spawn. Replacing it keeps the
        // rest readable.
        VbspError::BadEntities(keyvalues::KvError::UnexpectedEnd {
            line: 1,
            expected: "text entity data",
        })
    });
    let text = text.unwrap_or_else(|_| std::str::from_utf8(&data[..end]).unwrap_or(""));
    keyvalues::parse_anonymous_blocks(text).map_err(VbspError::BadEntities)
}

fn spawn_point(entities: &[keyvalues::Block]) -> Vec3 {
    const SPAWNS: [&str; 5] = [
        "info_player_start",
        "info_player_terrorist",
        "info_player_counterterrorist",
        "info_player_teamspawn",
        "info_player_deathmatch",
    ];
    for wanted in SPAWNS {
        if let Some(entity) = entities.iter().find(|entity| {
            entity
                .get("classname")
                .is_some_and(|classname| classname.eq_ignore_ascii_case(wanted))
        }) {
            return origin(entity);
        }
    }
    Vec3::ZERO
}

fn point_lights(entities: &[keyvalues::Block]) -> Vec<MapLight> {
    let mut lights = Vec::new();
    for entity in entities {
        let classname = entity.get("classname").unwrap_or("");
        if !matches!(classname, "light" | "light_spot") {
            continue;
        }
        let origin = origin(entity);
        let (color, brightness) = light_values(entity);
        let distance = entity
            .get("_distance")
            .and_then(|value| value.trim().parse::<f32>().ok())
            .unwrap_or(0.0);
        let radius = if distance > 0.0 {
            distance
        } else {
            (320.0 + brightness * 4.0).min(2048.0)
        };
        lights.push(MapLight {
            position: origin,
            color,
            radius,
            intensity: (brightness / 200.0).clamp(0.0, 4.0),
        });
    }
    lights
}

fn sun_settings(entities: &[keyvalues::Block]) -> Option<SunSettings> {
    let entity = entities.iter().find(|entity| {
        entity
            .get("classname")
            .is_some_and(|name| name.eq_ignore_ascii_case("light_environment"))
    })?;
    let mut sun = SunSettings::new_const();

    let raw = entity
        .get("angles")
        .or_else(|| entity.get("_sun"))
        .or_else(|| entity.get("mangle"));
    if let Some(raw) = raw {
        let numbers: Vec<f32> = raw
            .split_whitespace()
            .filter_map(|word| word.parse::<f32>().ok())
            .collect();
        if numbers.len() >= 2 {
            // `angles` is where the sky *is*; the light travels the other way.
            let (pitch, yaw) = (numbers[0].to_radians(), numbers[1].to_radians());
            let toward_sky = Vec3::new(
                yaw.cos() * pitch.cos(),
                yaw.sin() * pitch.cos(),
                -pitch.sin(),
            );
            if toward_sky.length_squared() > 1.0e-6 {
                sun.direction = -toward_sky.normalize_or(Vec3::new(0.0, 0.0, -1.0));
            }
        }
    }

    let (color, brightness) = light_values(entity);
    sun.color = color;
    if brightness > 0.0 {
        sun.intensity = (brightness / 200.0).clamp(0.0, 4.0);
    }
    if let Some(raw) = entity.get("_ambient") {
        let numbers: Vec<f32> = raw
            .split_whitespace()
            .filter_map(|word| word.parse::<f32>().ok())
            .collect();
        if numbers.len() >= 3 {
            sun.ambient = Vec3::new(numbers[0], numbers[1], numbers[2]) / 255.0;
        }
        if let Some(brightness) = numbers.get(3) {
            sun.ambient_intensity = (brightness / 900.0).clamp(0.0, 2.0);
        }
    }
    Some(sun)
}

fn origin(entity: &keyvalues::Block) -> Vec3 {
    let numbers: Vec<f32> = entity
        .get("origin")
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|word| word.parse::<f32>().ok())
        .collect();
    Vec3::new(
        numbers.first().copied().unwrap_or(0.0),
        numbers.get(1).copied().unwrap_or(0.0),
        numbers.get(2).copied().unwrap_or(0.0),
    )
}

/// `_light` is `"r g b brightness"` with the colour in 0..255 and brightness
/// around 200 for a normal lamp.
fn light_values(entity: &keyvalues::Block) -> (Vec3, f32) {
    let numbers: Vec<f32> = entity
        .get("_light")
        .or_else(|| entity.get("_lightcolor"))
        .unwrap_or("")
        .split_whitespace()
        .filter_map(|word| word.parse::<f32>().ok())
        .collect();
    let color = if numbers.len() >= 3 && (numbers[0] + numbers[1] + numbers[2]) > 0.0 {
        Vec3::new(numbers[0], numbers[1], numbers[2]) / 255.0
    } else {
        Vec3::ONE
    };
    let brightness = numbers
        .get(3)
        .copied()
        .filter(|value| *value > 0.0)
        .unwrap_or(200.0);
    (color, brightness)
}

fn u8_at(bytes: &[u8], at: usize) -> Result<u8, VbspError> {
    bytes.get(at).copied().ok_or(VbspError::TruncatedLump {
        index: 0,
        needed: at + 1,
        had: bytes.len(),
    })
}

fn u16_at(bytes: &[u8], at: usize) -> Result<u16, VbspError> {
    let rest = bytes
        .get(at..at.saturating_add(2))
        .ok_or(VbspError::TruncatedLump {
            index: 0,
            needed: at + 2,
            had: bytes.len(),
        })?;
    Ok(u16::from_le_bytes([rest[0], rest[1]]))
}

fn i16_at(bytes: &[u8], at: usize) -> Result<i16, VbspError> {
    u16_at(bytes, at).map(|value| value as i16)
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    let bytes = bytes.get(at..end)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn i32_at(bytes: &[u8], at: usize) -> Result<i32, VbspError> {
    let rest = bytes
        .get(at..at.saturating_add(4))
        .ok_or(VbspError::TruncatedLump {
            index: 0,
            needed: at + 4,
            had: bytes.len(),
        })?;
    Ok(i32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]))
}

fn f32_at(bytes: &[u8], at: usize) -> Result<f32, VbspError> {
    i32_at(bytes, at).map(|bits| f32::from_bits(bits as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build the smallest .bsp that has one quad, one entity and one brush.
    fn synthetic() -> Vec<u8> {
        let mut lumps: Vec<(usize, Vec<u8>)> = vec![(0, Vec::new()); 64];
        // Entities.
        lumps[lump::ENTITIES].1 = b"{\n\"classname\" \"worldspawn\"\n}\n{\n\"classname\" \"info_player_start\"\n\"origin\" \"16 32 48\"\n}".to_vec();
        // Planes: the floor plane.
        lumps[lump::PLANES].1 = vec![0u8; 20];
        // Vertices: a quad at z=0.
        for point in [
            [-64.0f32, -64.0, 0.0],
            [64.0, -64.0, 0.0],
            [64.0, 64.0, 0.0],
            [-64.0, 64.0, 0.0],
        ] {
            for value in point {
                lumps[lump::VERTICES]
                    .1
                    .extend_from_slice(&value.to_le_bytes());
            }
        }
        // Edges and surfedges.
        for pair in [[0u16, 1], [1, 2], [2, 3], [3, 0]] {
            for value in pair {
                lumps[lump::EDGES].1.extend_from_slice(&value.to_le_bytes());
            }
        }
        for index in 0..4i32 {
            lumps[lump::SURFEDGES]
                .1
                .extend_from_slice(&index.to_le_bytes());
        }
        // One face: plane 0, first edge 0, four edges, texinfo 0.
        let mut face = vec![0u8; 56];
        face[4..8].copy_from_slice(&0i32.to_le_bytes());
        face[8..10].copy_from_slice(&4i16.to_le_bytes());
        lumps[lump::FACES].1 = face;
        // Texinfo: U along X, V along Y, texdata 0.
        let mut texinfo = vec![0u8; 72];
        texinfo[0..4].copy_from_slice(&1.0f32.to_le_bytes());
        texinfo[16..20].copy_from_slice(&1.0f32.to_le_bytes());
        texinfo[68..72].copy_from_slice(&0i32.to_le_bytes());
        lumps[lump::TEXINFO].1 = texinfo;
        // Texdata: name 0, 64x64.
        let mut texdata = vec![0u8; 32];
        texdata[16..20].copy_from_slice(&64i32.to_le_bytes());
        texdata[20..24].copy_from_slice(&64i32.to_le_bytes());
        lumps[lump::TEXDATA].1 = texdata;
        lumps[lump::TEXDATA_STRING_DATA].1 = b"concrete/floor\0".to_vec();
        lumps[lump::TEXDATA_STRING_TABLE].1 = 0i32.to_le_bytes().to_vec();
        // One model covering the quad.
        let mut model = vec![0u8; 64];
        model[0..4].copy_from_slice(&(-64.0f32).to_le_bytes());
        model[4..8].copy_from_slice(&(-64.0f32).to_le_bytes());
        model[8..12].copy_from_slice(&(-16.0f32).to_le_bytes());
        model[12..16].copy_from_slice(&64.0f32.to_le_bytes());
        model[16..20].copy_from_slice(&64.0f32.to_le_bytes());
        model[20..24].copy_from_slice(&16.0f32.to_le_bytes());
        lumps[lump::MODELS].1 = model;
        // One solid brush, the quad's box.
        let mut brush = vec![0u8; 12];
        brush[4..8].copy_from_slice(&4i32.to_le_bytes());
        brush[8..12].copy_from_slice(&1i32.to_le_bytes());
        lumps[lump::BRUSHES].1 = brush;
        // Four brush sides referring to the four planes below.
        for plane in [0u16, 1, 2, 3] {
            let mut side = vec![0u8; 8];
            side[0..2].copy_from_slice(&plane.to_le_bytes());
            lumps[lump::BRUSHSIDES].1.extend_from_slice(&side);
        }
        // Replace the single plane with the six sides of a box.
        let mut planes = Vec::new();
        let sides: [([f32; 3], f32); 6] = [
            ([0.0, 0.0, 1.0], 16.0),  // top
            ([0.0, 0.0, -1.0], 16.0), // bottom
            ([1.0, 0.0, 0.0], 64.0),  // +x
            ([-1.0, 0.0, 0.0], 64.0), // -x
            ([0.0, 1.0, 0.0], 64.0),  // +y
            ([0.0, -1.0, 0.0], 64.0), // -y
        ];
        for (normal, dist) in sides {
            for value in normal {
                planes.extend_from_slice(&value.to_le_bytes());
            }
            planes.extend_from_slice(&dist.to_le_bytes());
            planes.extend_from_slice(&0i32.to_le_bytes());
        }
        lumps[lump::PLANES].1 = planes;
        // The brush uses the six box sides.
        lumps[lump::BRUSHES].1[4..8].copy_from_slice(&6i32.to_le_bytes());
        lumps[lump::BRUSHSIDES].1.clear();
        for plane in 0u16..6 {
            let mut side = vec![0u8; 8];
            side[0..2].copy_from_slice(&plane.to_le_bytes());
            lumps[lump::BRUSHSIDES].1.extend_from_slice(&side);
        }

        // Lay the lumps out after the header.
        let mut out = vec![0u8; HEADER_BYTES];
        out[0..4].copy_from_slice(&MAGIC);
        out[4..8].copy_from_slice(&21i32.to_le_bytes());
        let mut cursor = HEADER_BYTES;
        for (index, (_, data)) in lumps.iter().enumerate() {
            if data.is_empty() {
                continue;
            }
            let at = 8 + index * LUMP_BYTES;
            out[at..at + 4].copy_from_slice(&(cursor as i32).to_le_bytes());
            out[at + 4..at + 8].copy_from_slice(&(data.len() as i32).to_le_bytes());
            cursor += data.len();
        }
        for (_, data) in &lumps {
            out.extend_from_slice(data);
        }
        out
    }

    #[test]
    fn a_compiled_map_yields_geometry_a_spawn_and_collision() {
        let map = read(&synthetic()).expect("the synthetic map loads");
        assert_eq!(map.spawn, Vec3::new(16.0, 32.0, 48.0));
        assert!(!map.surfaces.is_empty(), "the quad became triangles");
        assert!(map
            .brushes
            .iter()
            .any(|brush| brush.contents & CONTENTS_SOLID != 0));
        assert_eq!(map.material_names[0], "concrete/floor");
    }

    #[test]
    fn a_file_that_is_not_a_bsp_is_refused() {
        let mut bytes = synthetic();
        bytes[0] = b'R';
        assert!(matches!(read(&bytes), Err(VbspError::NotVbsp)));
    }

    #[test]
    fn a_short_file_is_refused_not_indexed() {
        assert!(matches!(read(b"VBSP"), Err(VbspError::TooShort { .. })));
    }

    #[test]
    fn material_families_land_on_the_palette_slot() {
        let mut assigned: [Option<String>; 18] = std::array::from_fn(|_| None);
        assert_eq!(
            material_slot("concrete/concretefloor001a", &mut assigned),
            0
        );
        assert_eq!(material_slot("brick/brickwall001a", &mut assigned), 1);
        assert_eq!(material_slot("metal/metalwall005b", &mut assigned), 4);
        assert_eq!(assigned[0].as_deref(), Some("concrete/concretefloor001a"));
    }

    #[test]
    fn a_material_with_no_family_takes_a_free_slot() {
        let mut assigned: [Option<String>; 18] = std::array::from_fn(|_| None);
        let slot = material_slot("custom/strange_surface", &mut assigned);
        assert!(slot < 18);
        assert_eq!(
            assigned[slot as usize].as_deref(),
            Some("custom/strange_surface")
        );
    }

    #[test]
    fn a_shipped_source_map_loads() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let candidates = [
            root.join("dist/real_engine/maps/sp1_intromap3.bsp"),
            root.join("../dist/real_engine/maps/sp1_intromap3.bsp"),
            root.join("dist/real_engine/maps/sp1_intromap2_d.bsp"),
            root.join("../dist/real_engine/maps/sp1_intromap2_d.bsp"),
        ];
        let Some(path) = candidates.iter().find(|path| path.is_file()) else {
            // The test suite can run on a checkout without the shipped maps.
            return;
        };
        let bytes = std::fs::read(path).expect("the map is readable");
        let map = read(&bytes).expect("the shipped Valve map loads");
        eprintln!(
            "{}: {} triangles, {} brushes, {} materials",
            path.display(),
            map.surfaces.len(),
            map.brushes.len(),
            map.material_names
                .iter()
                .filter(|name| !name.is_empty())
                .count()
        );
        assert!(!map.surfaces.is_empty());
        assert!(!map.brushes.is_empty());
        assert!(map.material_names.iter().any(|name| !name.is_empty()));
        assert_ne!(map.spawn, Vec3::ZERO);
    }
}
