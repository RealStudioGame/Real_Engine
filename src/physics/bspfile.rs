//! The binary `.bsp` format: the same map as [`crate::physics::map`], compiled.
//!
//! Valve's `.bsp` stores a compiled tree and a vertex-lit mesh, because their
//! renderer needs both. This engine rebuilds its collision tree from brush bounds
//! when a world loads (see [`crate::physics::bsp::BspTree`]) and lights its faces
//! per-pixel, so what is worth keeping in a binary file is the geometry and the
//! lights in a form that costs nothing to read.
//!
//! That makes `.bsp` a cache, not a replacement: it saves parsing a text file and
//! nothing else, and it is written automatically beside the `.map` it came from.
//! A future version can carry the tree itself; the section table is what lets one
//! be added without breaking the files that do not have it.
//!
//! # Layout
//!
//! ```text
//! header      magic "RBSP", format version, section count
//! sections    one 16 byte entry per section: kind, offset, bytes, items
//! spawn       3 x f32
//! brushes     item count, then per brush:
//!                mins 3 x f32, maxs 3 x f32,
//!                contents u32, entity u32, material u16, reserved u16, light f32
//! lights      item count, then per light:
//!                position 3 x f32, colour 3 x f32, radius f32, intensity f32
//! ```
//!
//! Everything is little-endian, which is the only byte order this engine runs on.

use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::map::{MapData, MapLight};

/// First four bytes of the file: `R`, `B`, `S`, `P`.
pub const MAGIC: u32 = u32::from_le_bytes(*b"RBSP");

/// Format version this build writes and the newest it reads.
pub const VERSION: u32 = 1;

/// Bytes in the file header.
const HEADER_BYTES: usize = 16;
/// Bytes in one section table entry.
const SECTION_BYTES: usize = 16;

/// Which section a table entry describes.
mod kind {
    /// The player start.
    pub const SPAWN: u32 = 1;
    /// Brush geometry.
    pub const BRUSHES: u32 = 2;
    /// Lights.
    pub const LIGHTS: u32 = 3;
}

/// Bytes one brush occupies in the file.
const BRUSH_BYTES: usize = 3 * 4 * 2 + 4 + 4 + 2 + 2 + 4;
/// Bytes one light occupies in the file.
const LIGHT_BYTES: usize = 3 * 4 * 2 + 4 + 4;

/// Why a `.bsp` could not be read.
///
/// Every variant says what was wrong in terms a player can act on, because the
/// usual cause is a file that was written by another build or truncated by a full
/// disk, and "invalid data" would not help with either.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BspError {
    /// The file does not start with the magic.
    NotABsp,
    /// A Valve-compiled `.bsp`, which is a different format entirely.
    ///
    /// Half-Life ships these beside the `.vmf` they were built from, so this is the
    /// commonest thing a player puts in the maps directory. Saying what it is, and
    /// which file to use instead, is the whole point.
    ValveBsp,
    /// The magic is right but the version is not one this build knows.
    Version { found: u32 },
    /// The file ended in the middle of something.
    Truncated { needed: usize, had: usize },
    /// A section claimed an offset outside the file.
    BadSection { kind: u32 },
    /// A count in the file is impossible: it would need more bytes than exist.
    BadCount { what: &'static str, count: u32 },
}

impl std::fmt::Display for BspError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BspError::NotABsp => write!(f, "this is not a .bsp file"),
            BspError::ValveBsp => write!(
                f,
                "this is a Valve-compiled .bsp, which this engine cannot read; \
                 load the .vmf it was compiled from instead"
            ),
            BspError::Version { found } => {
                write!(f, ".bsp format version {found}, this build reads {VERSION}")
            }
            BspError::Truncated { needed, had } => {
                write!(f, ".bsp ends early: needed {needed} bytes, had {had}")
            }
            BspError::BadSection { kind } => {
                write!(f, ".bsp section {kind} points outside the file")
            }
            BspError::BadCount { what, count } => {
                write!(f, ".bsp says {what} has {count} items, which cannot fit")
            }
        }
    }
}

impl std::error::Error for BspError {}

/// One section table entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Section {
    kind: u32,
    offset: usize,
    bytes: usize,
    count: u32,
}

/// Compile `map` into the binary form.
pub fn write(map: &MapData) -> Vec<u8> {
    // The three payloads are laid out first and the table is written in front of
    // them, so the offsets are known before the header exists.
    let spawn_bytes = 3 * 4;
    let brush_count = map.brushes.len() as u32;
    let light_count = map.lights.len() as u32;
    let brush_bytes = 4 + map.brushes.len() * BRUSH_BYTES;
    let light_bytes = 4 + map.lights.len() * LIGHT_BYTES;

    let table = 3 * SECTION_BYTES;
    let spawn_offset = HEADER_BYTES + table;
    let brush_offset = spawn_offset + spawn_bytes;
    let light_offset = brush_offset + brush_bytes;
    let total = light_offset + light_bytes;

    let mut out = vec![0u8; total];
    put_u32(&mut out, 0, MAGIC);
    put_u32(&mut out, 4, VERSION);
    put_u32(&mut out, 8, 3);
    put_u32(&mut out, 12, 0);

    let entries = [
        Section {
            kind: kind::SPAWN,
            offset: spawn_offset,
            bytes: spawn_bytes,
            count: 1,
        },
        Section {
            kind: kind::BRUSHES,
            offset: brush_offset,
            bytes: brush_bytes,
            count: brush_count,
        },
        Section {
            kind: kind::LIGHTS,
            offset: light_offset,
            bytes: light_bytes,
            count: light_count,
        },
    ];
    for (index, entry) in entries.iter().enumerate() {
        let at = HEADER_BYTES + index * SECTION_BYTES;
        put_u32(&mut out, at, entry.kind);
        put_u32(&mut out, at + 4, entry.offset as u32);
        put_u32(&mut out, at + 8, entry.bytes as u32);
        put_u32(&mut out, at + 12, entry.count);
    }

    // The spawn point.
    let mut at = spawn_offset;
    for axis in [map.spawn.x, map.spawn.y, map.spawn.z] {
        put_f32(&mut out, at, axis);
        at += 4;
    }

    // Brushes.
    put_u32(&mut out, brush_offset, brush_count);
    at = brush_offset + 4;
    for brush in &map.brushes {
        for v in [
            brush.bounds.mins.x,
            brush.bounds.mins.y,
            brush.bounds.mins.z,
        ] {
            put_f32(&mut out, at, v);
            at += 4;
        }
        for v in [
            brush.bounds.maxs.x,
            brush.bounds.maxs.y,
            brush.bounds.maxs.z,
        ] {
            put_f32(&mut out, at, v);
            at += 4;
        }
        put_u32(&mut out, at, brush.contents);
        at += 4;
        // 0 means "worldspawn", which is what `None` means in the text format.
        put_u32(&mut out, at, u32::from(brush.entity.unwrap_or(0)));
        at += 4;
        put_u16(&mut out, at, brush.material);
        at += 2;
        put_u16(&mut out, at, 0);
        at += 2;
        put_f32(&mut out, at, brush.light);
        at += 4;
    }

    // Lights.
    put_u32(&mut out, light_offset, light_count);
    at = light_offset + 4;
    for light in &map.lights {
        for v in [light.position.x, light.position.y, light.position.z] {
            put_f32(&mut out, at, v);
            at += 4;
        }
        for v in [light.color.x, light.color.y, light.color.z] {
            put_f32(&mut out, at, v);
            at += 4;
        }
        put_f32(&mut out, at, light.radius);
        at += 4;
        put_f32(&mut out, at, light.intensity);
        at += 4;
    }

    out
}

/// Read a map back out of the binary form.
pub fn read(bytes: &[u8]) -> Result<MapData, BspError> {
    if bytes.len() < HEADER_BYTES {
        return Err(BspError::Truncated {
            needed: HEADER_BYTES,
            had: bytes.len(),
        });
    }
    if get_u32(bytes, 0)? != MAGIC {
        // A Valve-compiled `.bsp` is a completely different format that happens to
        // share the extension. Recognising it turns "this is not a .bsp file" into
        // something a player can act on, and these files ship beside the `.vmf`
        // they were built from.
        if get_u32(bytes, 0)? == u32::from_le_bytes(*b"VBSP") {
            return Err(BspError::ValveBsp);
        }
        return Err(BspError::NotABsp);
    }
    let version = get_u32(bytes, 4)?;
    if version != VERSION {
        return Err(BspError::Version { found: version });
    }
    let count = get_u32(bytes, 8)? as usize;
    // Each entry is 16 bytes, so a count that cannot fit is a corrupt file rather
    // than a large one.
    if count.saturating_mul(SECTION_BYTES) > bytes.len() {
        return Err(BspError::BadCount {
            what: "the section table",
            count: count as u32,
        });
    }

    let mut spawn = Vec3::ZERO;
    let mut brushes = Vec::new();
    let mut lights = Vec::new();
    for index in 0..count {
        let at = HEADER_BYTES + index * SECTION_BYTES;
        let section = Section {
            kind: get_u32(bytes, at)?,
            offset: get_u32(bytes, at + 4)? as usize,
            bytes: get_u32(bytes, at + 8)? as usize,
            count: get_u32(bytes, at + 12)?,
        };
        let end = section
            .offset
            .checked_add(section.bytes)
            .ok_or(BspError::BadSection { kind: section.kind })?;
        if end > bytes.len() {
            return Err(BspError::BadSection { kind: section.kind });
        }
        let body = &bytes[section.offset..end];

        match section.kind {
            kind::SPAWN => {
                if section.bytes < 12 {
                    return Err(BspError::BadSection { kind: section.kind });
                }
                spawn = Vec3::new(f32_at(body, 0)?, f32_at(body, 4)?, f32_at(body, 8)?);
            }
            kind::BRUSHES => read_brushes(body, section.count, &mut brushes)?,
            kind::LIGHTS => read_lights(body, section.count, &mut lights)?,
            // A section this build does not know is skipped rather than refused: the
            // table is what lets a newer file carry something extra.
            _ => {}
        }
    }

    Ok(MapData {
        spawn,
        brushes,
        lights,
        surfaces: Vec::new(),
        material_names: Vec::new(),
        // Not carried through the cache: a `.bsp` holds geometry, and a material name
        // the engine does not recognise is only useful to whoever is editing the text.
        named_materials: Vec::new(),
        // Nor the sun, for the same reason - and this one matters more, because a `.bsp`
        // is what the game loads while the `.vmf` beside it holds the `env_sun`. The
        // loader reads that separately rather than expecting the cache to carry it, which
        // is the same arrangement it already needs for doors and triggers.
        sun: None,
    })
}

/// Read the brush section body.
fn read_brushes(body: &[u8], count: u32, out: &mut Vec<Brush>) -> Result<(), BspError> {
    let count = count as usize;
    let needed = 4 + count.saturating_mul(BRUSH_BYTES);
    if needed > body.len() {
        return Err(BspError::BadCount {
            what: "brushes",
            count: count as u32,
        });
    }
    let stored = get_u32(body, 0)? as usize;
    if stored != count {
        return Err(BspError::BadCount {
            what: "brushes",
            count: stored as u32,
        });
    }
    let mut at = 4;
    for _ in 0..count {
        let mins = Vec3::new(
            f32_at(body, at)?,
            f32_at(body, at + 4)?,
            f32_at(body, at + 8)?,
        );
        let maxs = Vec3::new(
            f32_at(body, at + 12)?,
            f32_at(body, at + 16)?,
            f32_at(body, at + 20)?,
        );
        let contents = get_u32(body, at + 24)?;
        let entity = get_u32(body, at + 28)?;
        let material = get_u16(body, at + 32)?;
        let light = f32_at(body, at + 36)?;
        let mut brush = Brush::new(Aabb::new(mins, maxs), contents);
        brush.material = material;
        brush.entity = if entity == 0 {
            None
        } else {
            Some(entity as u16)
        };
        brush.light = light;
        out.push(brush);
        at += BRUSH_BYTES;
    }
    Ok(())
}

/// Read the light section body.
fn read_lights(body: &[u8], count: u32, out: &mut Vec<MapLight>) -> Result<(), BspError> {
    let count = count as usize;
    let needed = 4 + count.saturating_mul(LIGHT_BYTES);
    if needed > body.len() {
        return Err(BspError::BadCount {
            what: "lights",
            count: count as u32,
        });
    }
    let stored = get_u32(body, 0)? as usize;
    if stored != count {
        return Err(BspError::BadCount {
            what: "lights",
            count: stored as u32,
        });
    }
    let mut at = 4;
    for _ in 0..count {
        let position = Vec3::new(
            f32_at(body, at)?,
            f32_at(body, at + 4)?,
            f32_at(body, at + 8)?,
        );
        let color = Vec3::new(
            f32_at(body, at + 12)?,
            f32_at(body, at + 16)?,
            f32_at(body, at + 20)?,
        );
        out.push(MapLight {
            position,
            color,
            radius: f32_at(body, at + 24)?,
            intensity: f32_at(body, at + 28)?,
        });
        at += LIGHT_BYTES;
    }
    Ok(())
}

/// Read four little-endian bytes, or say the file ended early.
///
/// A `.bsp` downloaded off a server can be cut short anywhere. Indexing straight
/// into `bytes` would turn that into a crash at load time; returning a
/// [`BspError::Truncated`] turns it into a message the client can show instead.
fn get_u32(bytes: &[u8], at: usize) -> Result<u32, BspError> {
    let rest = bytes
        .get(at..at.saturating_add(4))
        .ok_or(BspError::Truncated {
            needed: at + 4,
            had: bytes.len(),
        })?;
    Ok(u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]))
}

/// Read two little-endian bytes, or say the file ended early.
fn get_u16(bytes: &[u8], at: usize) -> Result<u16, BspError> {
    let rest = bytes
        .get(at..at.saturating_add(2))
        .ok_or(BspError::Truncated {
            needed: at + 2,
            had: bytes.len(),
        })?;
    Ok(u16::from_le_bytes([rest[0], rest[1]]))
}

/// Read four little-endian bytes as a float, or say the file ended early.
fn f32_at(bytes: &[u8], at: usize) -> Result<f32, BspError> {
    get_u32(bytes, at).map(f32::from_bits)
}

fn put_u32(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u16(out: &mut [u8], at: usize, value: u16) {
    out[at..at + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_f32(out: &mut [u8], at: usize, value: f32) {
    out[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::map;

    /// The demo map, which has every field populated.
    fn sample() -> MapData {
        map::parse(map::DEMO_MAP).expect("the demo map parses")
    }

    #[test]
    fn a_map_survives_a_round_trip() {
        let original = sample();
        let decoded = read(&write(&original)).expect("should read back");
        assert_eq!(decoded.spawn, original.spawn);
        assert_eq!(decoded.brushes.len(), original.brushes.len());
        assert_eq!(decoded.lights.len(), original.lights.len());
        for (was, now) in original.brushes.iter().zip(decoded.brushes.iter()) {
            assert_eq!(now.bounds.mins, was.bounds.mins, "mins changed");
            assert_eq!(now.bounds.maxs, was.bounds.maxs, "maxs changed");
            assert_eq!(now.contents, was.contents, "contents changed");
            assert_eq!(now.material, was.material, "material changed");
            assert_eq!(now.entity, was.entity, "entity changed");
            assert_eq!(now.light, was.light, "light level changed");
        }
        for (was, now) in original.lights.iter().zip(decoded.lights.iter()) {
            assert_eq!(now.position, was.position);
            assert_eq!(now.color, was.color);
            assert_eq!(now.radius, was.radius);
            assert_eq!(now.intensity, was.intensity);
        }
    }

    #[test]
    fn an_empty_map_round_trips() {
        let empty = MapData::empty();
        let decoded = read(&write(&empty)).expect("should read back");
        assert!(decoded.brushes.is_empty());
        assert!(decoded.lights.is_empty());
    }

    #[test]
    fn every_field_of_a_brush_survives() {
        // The demo map has no brush entity or unusual contents, so the fields most
        // likely to be dropped are set by hand here.
        let mut brush = Brush::solid(
            Aabb::new(Vec3::new(-1.0, -2.0, -3.0), Vec3::new(4.0, 5.0, 6.0)),
            3,
        );
        brush.contents = crate::physics::trace::CONTENTS_WATER;
        brush.entity = Some(7);
        brush.light = 0.25;
        let map = MapData {
            spawn: Vec3::new(1.0, 2.0, 3.0),
            brushes: vec![brush],
            lights: vec![MapLight {
                position: Vec3::new(9.0, 8.0, 7.0),
                color: Vec3::new(0.1, 0.2, 0.3),
                radius: 111.0,
                intensity: 2.5,
            }],
            surfaces: Vec::new(),
            material_names: Vec::new(),
            named_materials: Vec::new(),
            sun: None,
        };
        let decoded = read(&write(&map)).expect("should read back");
        assert_eq!(
            decoded.brushes[0].contents,
            crate::physics::trace::CONTENTS_WATER
        );
        assert_eq!(decoded.brushes[0].entity, Some(7));
        assert_eq!(decoded.brushes[0].light, 0.25);
        assert_eq!(decoded.brushes[0].material, 3);
        assert_eq!(decoded.lights[0].radius, 111.0);
        assert_eq!(decoded.lights[0].color.z, 0.3);
    }

    #[test]
    fn a_file_that_is_not_a_bsp_is_said_to_be_so() {
        // MapData is not PartialEq, so the error is matched out rather than the
        // whole Result.
        assert!(matches!(
            read(b"not a bsp file at all"),
            Err(BspError::NotABsp)
        ));
        assert!(matches!(read(&[]), Err(BspError::Truncated { .. })));
    }

    #[test]
    fn a_version_from_another_build_is_refused() {
        let mut bytes = write(&sample());
        put_u32(&mut bytes, 4, VERSION + 1);
        assert!(matches!(read(&bytes), Err(BspError::Version { .. })));
    }

    #[test]
    fn a_truncated_file_is_refused_rather_than_read_half_of() {
        let bytes = write(&sample());
        // A file cut in half has to be an error: reading whatever survived would
        // silently load a map with half its brushes missing.
        let cut = &bytes[..bytes.len() / 2];
        assert!(
            matches!(
                read(cut),
                Err(BspError::Truncated { .. }) | Err(BspError::BadSection { .. })
            ),
            "got {:?}",
            read(cut)
        );
    }

    #[test]
    fn a_count_larger_than_the_file_is_refused() {
        let mut bytes = write(&sample());
        // Point the brush section at a count no file could hold.
        let brush_section = HEADER_BYTES + SECTION_BYTES;
        put_u32(&mut bytes, brush_section + 12, 0xffff_ffff);
        assert!(matches!(
            read(&bytes),
            Err(BspError::BadCount {
                what: "brushes",
                ..
            })
        ));
    }

    #[test]
    fn a_section_pointing_outside_the_file_is_refused() {
        let mut bytes = write(&sample());
        let spawn_section = HEADER_BYTES;
        put_u32(&mut bytes, spawn_section + 4, 0xffff_0000);
        assert!(matches!(read(&bytes), Err(BspError::BadSection { .. })));
    }

    #[test]
    fn an_unknown_section_is_skipped_not_refused() {
        // This is what lets a later version add something without breaking the files
        // that do not have it, which is the whole reason there is a section table.
        let mut bytes = write(&sample());
        // Relabel the light section as something this build has never heard of. Its
        // bytes stay in place, so the file is well formed; a reader that insists on
        // knowing every section would refuse a map it can otherwise load.
        let lights_entry = HEADER_BYTES + 2 * SECTION_BYTES;
        let expected = sample().lights.len();
        put_u32(&mut bytes, lights_entry, 77);
        let decoded = read(&bytes).expect("an unknown section should be skipped");
        assert_eq!(decoded.brushes.len(), sample().brushes.len());
        assert!(
            decoded.lights.is_empty(),
            "the skipped section holds the lights"
        );
        assert!(expected > 0, "the demo map should have lights to hide");
    }

    #[test]
    fn the_file_starts_with_the_magic() {
        let bytes = write(&sample());
        assert_eq!(&bytes[..4], b"RBSP");
    }
}
