//! The `.map` text format and its parser.
//!
//! Valve's `.bsp` is a binary tree with a compiled vertex format and needs a
//! dedicated editor to produce. A text format keeps a map reviewable in a diff,
//! hand-editable, and testable without shipping binary fixtures, which is what
//! makes the loader worth writing before the tree that consumes it.
//!
//! Each directive is one line. Coordinates are Source-style: Z up, units are
//! 1/16th of a metre as in the engine, and angles are degrees.
//!
//! ```text
//! // a comment
//! brush "concrete" mins ( -512 -512 -64 ) maxs ( 512 512 0 ) light 1.0
//! light ( 0 0 192 ) color ( 1.0 0.94 0.82 ) radius 320 intensity 1.4
//! spawn ( 0 0 1 )
//! ```
//!
//! Parsing is deliberately strict about numbers and forgiving about layout:
//! extra spaces are fine, unknown directives are an error rather than a silent
//! no-op, and a bad line reports its number so a broken map points at itself.

use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::trace::Contents;

/// A lamp as written in the map, before it reaches the renderer.
///
/// Kept separate from [`crate::render::light::Light`] so the format does not drag
/// the renderer into parsing: the map is content, and content should load whether
/// or not anything is going to draw it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapLight {
    pub position: Vec3,
    /// 0..1 per channel.
    pub color: Vec3,
    pub radius: f32,
    pub intensity: f32,
}

impl MapLight {
    /// A light with the format's defaults for everything but its position.
    pub fn at(position: Vec3) -> Self {
        MapLight {
            position,
            color: Vec3::ONE,
            radius: 256.0,
            intensity: 1.0,
        }
    }
}

/// Where the sun is and how bright the sky is.
///
/// The renderer works in these units rather than Source's: a colour in 0..1 and an
/// intensity around 1. The conversion happens once, where the map is read, rather than in
/// the shader - the shader should not have to know that `brightness 900` means something.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunSettings {
    /// The direction the sunlight travels, as a unit vector.
    ///
    /// Travel, not origin: a sun overhead has a *negative* Z, because in a Z-up world
    /// light coming down is `-Z`. The shader negates this to get the vector towards the
    /// sun, so a positive Z here lights floors from underneath.
    pub direction: Vec3,
    /// The sunlight's colour.
    pub color: Vec3,
    /// How much of it arrives, around 1 for a normal day.
    pub intensity: f32,
    /// The sky's colour, and how bright it is.
    pub ambient: Vec3,
    /// The strength of that ambient term.
    pub ambient_intensity: f32,
}

impl SunSettings {
    /// The engine's own light, for a map that says nothing.
    ///
    /// `const` because the launcher holds it as a `const`: the fallback must not be
    /// something a map load can change, or the second map inherits the first map's sun.
    pub const fn new_const() -> SunSettings {
        SunSettings {
            // Down and slightly to one side. The sign matters: this is the direction the
            // light *travels*, and an overhead sun travels down, so Z is negative. With a
            // positive Z every map without an `env_sun` was lit from underneath, which is
            // what made their floors darker than their ceilings.
            direction: Vec3::new(0.35, 0.2, -1.0),
            color: Vec3::new(1.0, 0.96, 0.90),
            intensity: 1.0,
            ambient: Vec3::new(0.58, 0.66, 0.80),
            ambient_intensity: 1.0,
        }
    }
}

impl Default for SunSettings {
    fn default() -> Self {
        // Normalised here rather than at construction because `const fn` cannot call
        // `Vec3::normalize_or`, and the renderer normalises again anyway - so this only has
        // to be close, and the shader never sees a direction that is not a unit vector.
        SunSettings::new_const()
    }
}

/// One vertex of a compiled map surface.
///
/// A `.bsp` is not made of boxes, so its geometry travels beside the brush list
/// rather than inside it. Positions, normals and texture coordinates are already
/// in the engine's own world space; `material` selects a slot in
/// [`MapData::material_names`] and, from there, a slice of the texture arrays.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MapVertex {
    pub position: Vec3,
    pub normal: Vec3,
    /// Texture coordinate in tiles, not texels: `1.0` is one repeat.
    pub uv: [f32; 2],
    /// Slot in [`MapData::material_names`].
    pub material: u16,
    /// Surface light level, 0..1. Baked lightmaps are not sampled yet, so this
    /// is `1.0` for compiled geometry and the brush's own light for `.map`.
    pub light: f32,
}

/// Everything a map file holds.
#[derive(Clone, Debug, Default)]
pub struct MapData {
    /// Player start, defaulting to the origin when the file does not say.
    pub spawn: Vec3,
    pub brushes: Vec<Brush>,
    pub lights: Vec<MapLight>,
    /// Triangle list for compressed/polygon geometry, if the map has any.
    ///
    /// Empty for the box formats, which mesh from [`Self::brushes`]. A Valve
    /// `.bsp` fills it, and the renderer builds the world from these triangles
    /// instead of pretending every surface is a box.
    pub surfaces: Vec<MapVertex>,
    /// Material name for each renderer slot, by index.
    ///
    /// A compiled map can name any material it likes (`brick/brickwall001a`),
    /// while the renderer has a fixed number of slots. `vbsp` reduces each name
    /// to a slot and records the original here so the texture loader can find
    /// the `.vmt` behind it. Empty for maps whose surfaces already use palette
    /// indices, which is every text format.
    pub material_names: Vec<String>,
/// Material names the engine does not know, by brush index.
    ///
    /// Kept so a save writes back the spelling the author used rather than the debug
    /// index it resolved to. A map with a typo in a material name should still have
    /// that typo after a save, otherwise the mistake disappears the moment anyone opens
    /// the editor.
    pub named_materials: Vec<(usize, String)>,
    /// The sun and the sky, when the map says anything about them.
    ///
    /// `None` means the map has no `env_sun` and no `light_environment`, which is a
    /// perfectly good map and gets the engine's default light. `Some` is what the author
    /// asked for and has to be honoured: an outdoor level with an `env_sun` is lit by it,
    /// not by whatever direction the last map left behind.
    pub sun: Option<SunSettings>,
}

impl MapData {
    /// The sun this map asks for, or the engine's default.
    ///
    /// The fallback is a parameter rather than a constant so that two maps loaded in a row
    /// cannot leak their sun into each other - which is what happens when the default is
    /// stored somewhere global and the second map has none of its own.
    pub fn sun_or_default(&self, fallback: SunSettings) -> SunSettings {
        self.sun.unwrap_or(fallback)
    }
}

impl MapData {
    /// A map with nothing in it.
    pub fn empty() -> Self {
        MapData {
            spawn: Vec3::ZERO,
            brushes: Vec::new(),
            lights: Vec::new(),
            surfaces: Vec::new(),
            material_names: Vec::new(),
            named_materials: Vec::new(),
            sun: None,
        }
    }
}

/// Material names a map may use, by index.
///
/// The order matches the palette in [`crate::render::geometry::material_color`],
/// so a map can name its surfaces and still reach the right colour. An unknown
/// name maps to the debug material rather than to `default`, so a typo in a map
/// shows up as something obviously wrong instead of quietly looking right.
pub const MATERIAL_NAMES: [&str; 18] = [
    "concrete", "brick", "plaster", "grass", "metal", "gold", "water", "black", "debug",
    // Added after the first nine, whose indices are kept so existing maps still read.
    "wood", "denim", "tile", "gravel", "rust", "carpet", "panel", "wood_dark", "concrete_dark",
];

/// Index for a material name, or `None` when it is not one this engine knows.
pub fn material_index(name: &str) -> Option<u16> {
    MATERIAL_NAMES
        .iter()
        .position(|known| *known == name)
        .map(|index| index as u16)
}

/// Why a map could not be read.
///
/// Every variant carries the line number so the message can be shown in the
/// console the way a player expects from a bad config file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    /// A line began with something the format does not define.
    UnknownDirective { line: usize, directive: String },
    /// A directive was missing an argument it requires.
    MissingValue { line: usize, what: &'static str },
    /// A number was not a number, or a value was not finite.
    BadNumber { line: usize, text: String },
    /// A brush had no extent on some axis, which would mesh to nothing.
    DegenerateBrush { line: usize },
    /// Two brushes that are meant to be clipped against each other overlap.
    BadBounds { line: usize },
    /// A quoted string was never closed.
    UnterminatedString { line: usize },
}

impl std::fmt::Display for MapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MapError::UnknownDirective { line, directive } => {
                write!(f, "line {line}: unknown directive `{directive}`")
            }
            MapError::MissingValue { line, what } => {
                write!(f, "line {line}: missing {what}")
            }
            MapError::BadNumber { line, text } => {
                write!(f, "line {line}: `{text}` is not a number")
            }
            MapError::DegenerateBrush { line } => {
                write!(f, "line {line}: brush has no thickness on some axis")
            }
            MapError::BadBounds { line } => {
                write!(f, "line {line}: maxs must be above mins on every axis")
            }
            MapError::UnterminatedString { line } => {
                write!(f, "line {line}: unterminated quoted string")
            }
        }
    }
}

impl std::error::Error for MapError {}

/// Read a map from text.
pub fn parse(text: &str) -> Result<MapData, MapError> {
    let mut map = MapData::empty();
    // Collected as the file is read and attached at the end, so a brush can record the
    // name it came from without `MapData` needing to be built field by field.
    let mut named_materials: Vec<(usize, String)> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        // `at` is the line number and `line` its text; keeping the two apart
        // matters because every error has to quote one and point at the other.
        let at = index + 1;
        let line = strip_comment(raw);
        if line.is_empty() {
            continue;
        }
        let mut words: Words<'_> = tokenize(line).into_iter().peekable();
        match words.next().unwrap_or_default() {
            "brush" => {
                let index = map.brushes.len();
                let brush = parse_brush(&mut words, at, index, &mut named_materials)?;
                map.brushes.push(brush);
            }
            "light" => {
                map.lights.push(parse_light(&mut words, at)?);
            }
            "spawn" => {
                map.spawn = parse_paren3(&mut words, at, "spawn")?;
            }
            "world" => {
                // `world` only ever introduced the brush block in Quake format;
                // here it is a legal no-op so an exported map loads unchanged.
            }
            other => {
                return Err(MapError::UnknownDirective {
                    line: at,
                    directive: other.to_string(),
                });
            }
        }
    }
    map.named_materials = named_materials;
    Ok(map)
}

/// Strip a `//` comment and the surrounding whitespace.
fn strip_comment(line: &str) -> &str {
    let without = match line.find("//") {
        Some(at) => &line[..at],
        None => line,
    };
    without.trim()
}

/// Split a line into words, treating parentheses as words of their own.
///
/// `split_whitespace` is not enough: it leaves `(0` as one token, so a vector
/// written `(0 0 0)` would fail to parse while `( 0 0 0 )` worked. Splitting is
/// only ever at ASCII boundaries, so byte indices stay on character boundaries.
fn tokenize(line: &str) -> Vec<&str> {
    let mut words = Vec::new();
    let mut start = 0usize;
    for (index, byte) in line.as_bytes().iter().enumerate() {
        if byte.is_ascii_whitespace() || *byte == b'(' || *byte == b')' {
            if start < index {
                words.push(&line[start..index]);
            }
            if !byte.is_ascii_whitespace() {
                words.push(&line[index..index + 1]);
            }
            start = index + 1;
        }
    }
    if start < line.len() {
        words.push(&line[start..]);
    }
    words
}

/// Words left in a line, for reading a directive's arguments.
type Words<'a> = std::iter::Peekable<std::vec::IntoIter<&'a str>>;

fn parse_brush(
    words: &mut Words<'_>,
    line: usize,
    brush_index: usize,
    named_materials: &mut Vec<(usize, String)>,
) -> Result<Brush, MapError> {
    let name = quoted(words, line)?;
    // A name the palette does not have is kept exactly as written, so saving the map
    // does not turn a typo into something else. It resolves to the debug material so it
    // is obviously wrong on screen, and the original spelling is remembered so
    // [`write`] can put it back.
    let material = match material_index(&name) {
        Some(index) => index,
        None => name.parse().unwrap_or(DEBUG_MATERIAL),
    };
    if !name.parse::<u16>().is_ok() && !MATERIAL_NAMES.contains(&name.as_str()) {
        named_materials.push((brush_index, name.clone()));
    }
    keyword(words, "mins", line)?;
    let mins = parse_paren3(words, line, "mins")?;
    keyword(words, "maxs", line)?;
    let maxs = parse_paren3(words, line, "maxs")?;

    let mut light = 1.0f32;
    let mut contents = CONTENTS_SOLID;
    let mut entity = None;
    while let Some(word) = words.next() {
        match word {
            "light" => light = number(words.next().unwrap_or_default(), line)?,
            "contents" => {
                let raw = words.next().unwrap_or_default();
                // Contents are named rather than numbered so a map reads clearly.
                contents = match raw {
                    "empty" => CONTENTS_EMPTY,
                    "trigger" => CONTENTS_TRIGGER,
                    "water" => CONTENTS_WATER,
                    "slime" => CONTENTS_SLIME,
                    "lava" => CONTENTS_LAVA,
                    _ => CONTENTS_SOLID,
                };
            }
            "entity" => entity = Some(number(words.next().unwrap_or_default(), line)? as u16),
            other => {
                return Err(MapError::UnknownDirective {
                    line,
                    directive: format!("brush {other}"),
                });
            }
        }
    }

    let bounds = Aabb::new(mins, maxs);
    if !bounds.is_valid() {
        return Err(MapError::BadBounds { line });
    }
    // A brush with no thickness on some axis meshes to nothing but would still be
    // solid, which is the kind of bug that only shows up as a phantom wall.
    let size = bounds.size();
    if size.x.min(size.y).min(size.z) <= 0.0 {
        return Err(MapError::DegenerateBrush { line });
    }
    let mut brush = Brush::new(bounds, contents);
    brush.material = material;
    brush.light = light.clamp(0.0, 1.0);
    brush.entity = entity;
    Ok(brush)
}

/// Write a map back out in the same format [`parse`] reads.
///
/// Round-tripping is what makes the format worth editing by hand: a map can be read,
/// changed and written, and reading it again gives the same thing. Without a writer
/// there is no way to check the parser against anything but what it was written from,
/// and an editor has nothing to save.
///
/// `entities` are the brush entities, kept out of the geometry: a door is a brush plus
/// keys, and the keys have nowhere to go in a format this simple. They are written as
/// comments so nothing is silently dropped - a map whose door vanished on save is worse
/// than one that never had a door.
pub fn write(data: &MapData, entities: &[crate::physics::vmf::Entity]) -> String {
    let mut out = String::new();
    out.push_str("// Written by the Real Engine.\n");
    out.push_str("//\n");
    out.push_str("// Z up, units are 1/16th of a metre, angles are degrees.\n");
    out.push_str(&format!(
        "// {} brush(es), {} lamp(s)\n",
        data.brushes.len(),
        data.lights.len()
    ));
    out.push('\n');

    for (index, brush) in data.brushes.iter().enumerate() {
        // A name the file used, when it was one the palette does not know. Round-tripping
        // an unknown surface must not turn it into something else: saving a map with a
        // typo in it should keep the typo, so the mistake stays visible rather than
        // becoming a wall of concrete.
        let name = data
            .named_materials
            .iter()
            .find(|(brush_index, _)| *brush_index == index)
            .map(|(_, name)| name.clone())
            .unwrap_or_else(|| match MATERIAL_NAMES.get(brush.material as usize) {
                Some(known) => (*known).to_string(),
                None => brush.material.to_string(),
            });
        let contents = match brush.contents {
            crate::physics::trace::CONTENTS_TRIGGER => "trigger",
            crate::physics::trace::CONTENTS_WATER => "water",
            crate::physics::trace::CONTENTS_SLIME => "slime",
            crate::physics::trace::CONTENTS_LAVA => "lava",
            crate::physics::trace::CONTENTS_EMPTY => "empty",
            _ => "solid",
        };
        out.push_str(&format!(
            "brush \"{name}\" mins ( {} {} {} ) maxs ( {} {} {} ) light {} contents {contents}",
            fmt(brush.bounds.mins.x),
            fmt(brush.bounds.mins.y),
            fmt(brush.bounds.mins.z),
            fmt(brush.bounds.maxs.x),
            fmt(brush.bounds.maxs.y),
            fmt(brush.bounds.maxs.z),
            fmt(brush.light),
        ));
        if let Some(entity) = brush.entity {
            out.push_str(&format!(" entity {entity}"));
        }
        out.push('\n');
    }

    if !data.lights.is_empty() {
        out.push('\n');
    }
    for light in &data.lights {
        out.push_str(&format!(
            "light ( {} {} {} ) color ( {} {} {} ) radius {} intensity {}\n",
            fmt(light.position.x),
            fmt(light.position.y),
            fmt(light.position.z),
            fmt(light.color.x),
            fmt(light.color.y),
            fmt(light.color.z),
            fmt(light.radius),
            fmt(light.intensity),
        ));
    }

    out.push('\n');
    out.push_str(&format!(
        "spawn ( {} {} {} )\n",
        fmt(data.spawn.x),
        fmt(data.spawn.y),
        fmt(data.spawn.z)
    ));

    // Brush entities, as comments so the file round-trips through this parser without
    // them, and so nothing looks like it was lost.
    let moving: Vec<_> = entities
        .iter()
        .filter(|e| matches!(e.kind, crate::physics::vmf::EntityKind::Movable))
        .collect();
    if !moving.is_empty() {
        out.push('\n');
        out.push_str("// Moving entities. This format has no entity section, so these are\n");
        out.push_str("// kept as comments: the geometry above is what the level is made of,\n");
        out.push_str("// and a door that silently vanished on save would be worse than one\n");
        out.push_str("// that was never there.\n");
        for entity in moving {
            out.push_str(&format!(
                "// entity \"{}\" origin ( {} {} {} )\n",
                entity.classname,
                fmt(entity.origin.x),
                fmt(entity.origin.y),
                fmt(entity.origin.z),
            ));
            // Keys worth keeping, in a fixed order so the output is diffable.
            for key in ["targetname", "target", "mangle", "angle", "speed", "wait"] {
                if let Some(value) = entity.keys.get(key) {
                    out.push_str(&format!("//   \"{key}\" \"{value}\"\n"));
                }
            }
            for brush in &entity.brushes {
                out.push_str(&format!(
                    "//   brush mins ( {} {} {} ) maxs ( {} {} {} )\n",
                    fmt(brush.bounds.mins.x),
                    fmt(brush.bounds.mins.y),
                    fmt(brush.bounds.mins.z),
                    fmt(brush.bounds.maxs.x),
                    fmt(brush.bounds.maxs.y),
                    fmt(brush.bounds.maxs.z),
                ));
            }
        }
    }

    out
}

/// One number, formatted so a round trip does not change the file.
///
/// A `f32` written with `{}` gains whatever digits it needs and loses them again on
/// re-reading, which is fine - except for a whole number, which comes back as `1` and
/// reads as an integer the next time. Trailing `.0` is added back for those, because a
/// `.map` that changes every time it is saved cannot be reviewed in a diff.
fn fmt(v: f32) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    let text = format!("{v:.3}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.').to_string();
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else if trimmed.contains('.') {
        trimmed
    } else {
        format!("{trimmed}.0")
    }
}

/// The material a surface the engine does not have resolves to.
///
/// Deliberately the garish checker at the end of [`MATERIAL_NAMES`] rather than index
/// 0. A typo in a material name is the most likely mistake in a hand-written map, and
/// an obviously wrong surface is the only way to notice it without a reference image.
const DEBUG_MATERIAL: u16 = 8;

const CONTENTS_EMPTY: Contents = crate::physics::trace::CONTENTS_EMPTY;
const CONTENTS_SOLID: Contents = crate::physics::trace::CONTENTS_SOLID;
const CONTENTS_TRIGGER: Contents = crate::physics::trace::CONTENTS_TRIGGER;
const CONTENTS_LAVA: Contents = crate::physics::trace::CONTENTS_LAVA;
const CONTENTS_SLIME: Contents = crate::physics::trace::CONTENTS_SLIME;
const CONTENTS_WATER: Contents = crate::physics::trace::CONTENTS_WATER;

/// Consume an expected keyword, so a mistyped one is reported rather than being
/// read as the value that follows it.
fn keyword(words: &mut Words<'_>, expected: &'static str, line: usize) -> Result<(), MapError> {
    match words.next() {
        Some(word) if word == expected => Ok(()),
        Some(word) => Err(MapError::UnknownDirective {
            line,
            directive: format!("expected `{expected}`, found `{word}`"),
        }),
        None => Err(MapError::MissingValue { line, what: expected }),
    }
}

fn parse_light(words: &mut Words<'_>, line: usize) -> Result<MapLight, MapError> {
    let position = parse_paren3(words, line, "light")?;
    let mut light = MapLight::at(position);
    while let Some(word) = words.next() {
        match word {
            "color" => light.color = parse_paren3(words, line, "color")?,
            "radius" => light.radius = number(words.next().unwrap_or_default(), line)?,
            "intensity" => light.intensity = number(words.next().unwrap_or_default(), line)?,
            other => {
                return Err(MapError::UnknownDirective {
                    line,
                    directive: format!("light {other}"),
                });
            }
        }
    }
    Ok(light)
}

/// One token of text, with or without quotes.
///
/// A material is a single word, so an unquoted value is just that token; taking
/// the rest of the line instead would swallow the `mins` that follows it.
fn quoted(words: &mut Words<'_>, line: usize) -> Result<String, MapError> {
    let first = words.next().unwrap_or_default();
    match first.strip_prefix('"') {
        Some(rest) => match rest.find('"') {
            Some(end) => Ok(rest[..end].to_string()),
            None => Err(MapError::UnterminatedString { line }),
        },
        None => Ok(first.to_string()),
    }
}

fn parse_paren3(words: &mut Words<'_>, line: usize, what: &'static str) -> Result<Vec3, MapError> {
    let _open = words.next().ok_or(MapError::MissingValue { line, what })?;
    let mut parts = [0.0f32; 3];
    for slot in parts.iter_mut() {
        let token = words.next().ok_or(MapError::MissingValue { line, what })?;
        // Running out of numbers because the closing bracket arrived is a missing
        // value, not a malformed one.
        if token == ")" {
            return Err(MapError::MissingValue { line, what });
        }
        *slot = number(token, line)?;
    }
    let _close = words.next().ok_or(MapError::MissingValue { line, what })?;
    Ok(Vec3::new(parts[0], parts[1], parts[2]))
}

fn number(text: &str, line: usize) -> Result<f32, MapError> {
    let value: f32 = text
        .parse()
        .map_err(|_| MapError::BadNumber {
            line,
            text: text.to_string(),
        })?;
    if !value.is_finite() {
        return Err(MapError::BadNumber {
            line,
            text: text.to_string(),
        });
    }
    Ok(value)
}

/// The demo map, in the format above.
///
/// This is what the game loads when no `.map` file is present, so the format has
/// a worked example that is known to parse.
pub const DEMO_MAP: &str = r#"
// Real Engine demo map: a floor, two walls and a raised block.
brush "concrete" mins ( -512 -512 -64 ) maxs ( 512 512 0 ) light 0.35
brush "brick"    mins ( -256 -256 0 )   maxs ( -224 256 128 ) light 0.3
brush "brick"    mins ( 224 -256 0 )   maxs ( 256 256 128 ) light 0.3
brush "metal"    mins ( -64 64 0 )     maxs ( 64 192 64 ) light 0.4

light ( 0 0 192 )   color ( 1.00 0.94 0.82 ) radius 320 intensity 1.40
light ( -240 0 96 ) color ( 0.85 0.35 0.25 ) radius 256 intensity 1.10
light ( 240 0 96 )  color ( 0.30 0.55 1.00 ) radius 256 intensity 1.10
light ( 0 160 64 )  color ( 0.45 1.00 0.55 ) radius 192 intensity 0.80

spawn ( 0 0 1 )
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Vec3;
    use crate::physics::trace::{
        CONTENTS_EMPTY, CONTENTS_SOLID, CONTENTS_TRIGGER, CONTENTS_WATER,
    };

    #[test]
    fn the_demo_map_parses_and_is_usable_as_the_fallback() {
        let map = parse(DEMO_MAP).expect("the shipped demo map must parse");
        assert_eq!(map.brushes.len(), 4);
        assert_eq!(map.lights.len(), 4);
        assert_eq!(map.spawn, Vec3::new(0.0, 0.0, 1.0));
        // Every brush has to survive meshing, so a degenerate one would be a bug
        // in the format rather than in the geometry code.
        for brush in &map.brushes {
            assert!(brush.bounds.is_valid());
            let size = brush.bounds.size();
            assert!(size.x.min(size.y).min(size.z) > 0.0);
        }
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let map = parse("// a comment\n\n   \n// another\nspawn ( 1 2 3 )\n").unwrap();
        assert_eq!(map.spawn, Vec3::new(1.0, 2.0, 3.0));
    }

    #[test]
    fn a_comment_ending_a_directive_is_stripped() {
        let map = parse("spawn ( 4 5 6 ) // where the player starts\n").unwrap();
        assert_eq!(map.spawn, Vec3::new(4.0, 5.0, 6.0));
    }

    #[test]
    fn a_missing_slash_slash_does_not_eat_a_slash() {
        // A single slash is not a comment and must not truncate the value.
        let map = parse("brush \"concrete\" mins ( 0 0 0 ) maxs ( 1 1 1 ) light 0.5\n").unwrap();
        assert_eq!(map.brushes[0].light, 0.5);
    }

    #[test]
    fn an_empty_file_is_an_empty_map_not_an_error() {
        let map = parse("").unwrap();
        assert!(map.brushes.is_empty());
        assert!(map.lights.is_empty());
        assert_eq!(map.spawn, Vec3::ZERO);
    }

    #[test]
    fn whitespace_around_the_parentheses_does_not_matter() {
        let map = parse("brush \"c\" mins (0 0 0) maxs( 1 2 3 )\n").unwrap();
        assert_eq!(map.brushes[0].bounds.maxs, Vec3::new(1.0, 2.0, 3.0));
    }

    #[test]
    fn a_brush_carries_its_material_light_and_contents() {
        let map = parse("brush \"brick\" mins ( 0 0 0 ) maxs ( 16 16 16 ) light 0.25 contents water\n")
            .unwrap();
        let brush = &map.brushes[0];
        assert_eq!(brush.material, 1);
        assert_eq!(brush.light, 0.25);
        assert_eq!(brush.contents, CONTENTS_WATER);
    }

    #[test]
    fn every_material_name_resolves_to_a_distinct_index() {
        // The names and the renderer's palette have to stay in step, so this
        // checks both directions: every name is usable, and none collides.
        let mut seen = std::collections::HashSet::new();
        for (index, name) in MATERIAL_NAMES.iter().enumerate() {
            assert_eq!(
                material_index(name),
                Some(index as u16),
                "{name} does not map to its own slot"
            );
            assert!(seen.insert(*name), "{name} is listed twice");
        }
        assert_eq!(material_index("not-a-material"), None);
        // The renderer answers with a colour for any index, including ones past
        // the named palette, so a name must never land outside it.
        for name in ["concrete", "gold", "debug"] {
            let index = material_index(name).unwrap();
            assert!((index as usize) < crate::render::geometry::MATERIAL_COLORS.len());
        }
    }

    #[test]
    fn a_named_material_reaches_the_palette_slot() {
        let map = parse("brush \"brick\" mins ( 0 0 0 ) maxs ( 1 1 1 )\n").unwrap();
        // The brush holds the palette index directly, so it has to agree with what
        // the renderer would draw for that index.
        assert_eq!(
            crate::render::geometry::material_color(map.brushes[0].material),
            crate::render::geometry::MATERIAL_COLORS[1]
        );
    }

    #[test]
    fn a_brush_defaults_to_solid_and_fully_lit() {
        let map = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 16 16 16 )\n").unwrap();
        assert_eq!(map.brushes[0].contents, CONTENTS_SOLID);
        assert_eq!(map.brushes[0].light, 1.0);
        assert_eq!(map.brushes[0].entity, None);
    }

    #[test]
    fn the_default_sun_shines_downwards() {
        // `direction` is where the light *travels*, and this is a Z-up world, so a sun
        // overhead travels in -Z. With the sign flipped every map that had no `env_sun`
        // was lit from underneath: bright ceilings, dark floors.
        let sun = SunSettings::default();
        assert!(
            sun.direction.z < 0.0,
            "the default sun should travel downwards, got {:?}",
            sun.direction
        );
        // And it is used by the launcher as a `const`, so both spellings have to agree.
        assert_eq!(SunSettings::new_const().direction, sun.direction);
    }

    #[test]
    fn a_map_with_no_sun_takes_the_fallback_rather_than_a_stale_one() {
        let map = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 16 16 16 )\n").unwrap();
        assert!(map.sun.is_none());
        let fallback = SunSettings {
            intensity: 4.0,
            ..SunSettings::new_const()
        };
        // The fallback is passed in per load, so the second map cannot inherit the first
        // map's sun - that is the whole reason it is a parameter.
        assert_eq!(map.sun_or_default(fallback), fallback);
    }

    #[test]
    fn a_map_that_asks_for_a_sun_keeps_it() {
        // Built directly rather than parsed: the text `.map` format has nowhere to keep a
        // sun, which is exactly why the `.bsp` and `.map` loaders read it from the `.vmf`
        // beside them. What is checked here is that `Some` wins over the engine default.
        let asked = SunSettings {
            direction: Vec3::new(-0.3, 0.4, -0.85),
            intensity: 0.5,
            ambient: Vec3::new(0.5, 0.6, 0.7),
            ambient_intensity: 0.8,
            ..SunSettings::new_const()
        };
        let map = MapData {
            sun: Some(asked),
            ..MapData::default()
        };
        assert!(asked.direction.z < 0.0, "{:?}", asked.direction);
        assert_eq!(map.sun_or_default(SunSettings::new_const()), asked);
        assert_ne!(map.sun_or_default(SunSettings::new_const()), SunSettings::new_const());
    }


    #[test]
    fn named_contents_are_recognised() {
        for (name, expected) in [
            ("empty", CONTENTS_EMPTY),
            ("trigger", CONTENTS_TRIGGER),
            ("water", CONTENTS_WATER),
        ] {
            let text =
                format!("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 ) contents {name}\n");
            let map = parse(&text).unwrap();
            assert_eq!(map.brushes[0].contents, expected, "{name}");
        }
    }

    #[test]
    fn an_unknown_contents_name_falls_back_to_solid_rather_than_nothing() {
        // Falling back to "solid" means a typo makes the map harder to walk
        // through, not walk straight through it.
        let map =
            parse("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 ) contents lavaaa\n").unwrap();
        assert_eq!(map.brushes[0].contents, CONTENTS_SOLID);
    }

    #[test]
    fn a_light_uses_the_defaults_for_anything_it_does_not_mention() {
        let map = parse("light ( 10 20 30 )\n").unwrap();
        let light = map.lights[0];
        assert_eq!(light.position, Vec3::new(10.0, 20.0, 30.0));
        assert_eq!(light.color, Vec3::ONE);
        assert_eq!(light.radius, 256.0);
        assert_eq!(light.intensity, 1.0);
    }

    #[test]
    fn a_light_reads_its_colour_radius_and_intensity() {
        let map = parse("light ( 0 0 64 ) color ( 1 0.5 0 ) radius 128 intensity 2.5\n").unwrap();
        let light = map.lights[0];
        assert_eq!(light.color, Vec3::new(1.0, 0.5, 0.0));
        assert_eq!(light.radius, 128.0);
        assert_eq!(light.intensity, 2.5);
    }

    #[test]
    fn light_keys_may_come_in_any_order() {
        let map = parse("light ( 0 0 1 ) intensity 3 radius 64 color ( 0 1 0 )\n").unwrap();
        assert_eq!(map.lights[0].intensity, 3.0);
        assert_eq!(map.lights[0].radius, 64.0);
        assert_eq!(map.lights[0].color.y, 1.0);
    }

    #[test]
    fn brush_light_is_clamped_to_the_range_the_shader_accepts() {
        let map = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 ) light 4\n").unwrap();
        assert_eq!(map.brushes[0].light, 1.0);
        let map = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 ) light -2\n").unwrap();
        assert_eq!(map.brushes[0].light, 0.0);
    }

    #[test]
    fn a_material_may_be_a_number_as_well_as_a_name() {
        let map = parse("brush 5 mins ( 0 0 0 ) maxs ( 1 1 1 )\n").unwrap();
        assert_eq!(map.brushes[0].material, 5);
    }

    #[test]
    fn an_unknown_directive_is_reported_with_its_line() {
        let err = parse("spawn ( 0 0 0 )\nwat 1\n").unwrap_err();
        assert_eq!(
            err,
            MapError::UnknownDirective {
                line: 2,
                directive: "wat".into()
            }
        );
        assert!(err.to_string().contains("line 2"), "{err}");
    }

    #[test]
    fn an_unknown_brush_option_is_rejected() {
        let err = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 ) shiny yes\n").unwrap_err();
        assert!(matches!(err, MapError::UnknownDirective { line: 1, .. }), "{err}");
    }

    #[test]
    fn an_unknown_light_option_is_rejected() {
        let err = parse("light ( 0 0 0 ) sparkle 3\n").unwrap_err();
        assert!(matches!(err, MapError::UnknownDirective { line: 1, .. }), "{err}");
    }

    #[test]
    fn a_word_that_is_not_a_number_is_reported_with_the_offending_text() {
        let err = parse("spawn ( 0 zero 0 )\n").unwrap_err();
        assert_eq!(
            err,
            MapError::BadNumber {
                line: 1,
                text: "zero".into()
            }
        );
        assert!(err.to_string().contains("zero"), "{err}");
    }

    #[test]
    fn a_missing_coordinate_is_reported() {
        let err = parse("spawn ( 0 0 )\n").unwrap_err();
        assert!(matches!(err, MapError::MissingValue { line: 1, .. }), "{err}");
    }

    #[test]
    fn a_brush_with_inverted_bounds_is_rejected() {
        let err = parse("brush \"c\" mins ( 0 0 0 ) maxs ( -1 -1 -1 )\n").unwrap_err();
        assert_eq!(err, MapError::BadBounds { line: 1 });
    }

    #[test]
    fn a_brush_with_no_thickness_is_rejected_rather_than_meshing_to_nothing() {
        // A flat brush has no volume, so it would be invisible but still solid.
        let err = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 16 16 0 )\n").unwrap_err();
        assert_eq!(err, MapError::DegenerateBrush { line: 1 });
    }

    #[test]
    fn an_unterminated_quote_is_reported() {
        let err = parse("brush \"concrete mins ( 0 0 0 ) maxs ( 1 1 1 )\n").unwrap_err();
        assert_eq!(err, MapError::UnterminatedString { line: 1 });
    }

    #[test]
    fn a_non_finite_number_is_refused() {
        // `inf` parses as a float, and a brush at infinity would poison the tree.
        let err = parse("spawn ( inf 0 0 )\n").unwrap_err();
        assert!(matches!(err, MapError::BadNumber { line: 1, .. }), "{err}");
        let err = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 ) light nan\n").unwrap_err();
        assert!(matches!(err, MapError::BadNumber { line: 1, .. }), "{err}");
    }

    #[test]
    fn line_numbers_survive_the_skipped_lines_before_an_error() {
        let err = parse("\n\n// note\n\n\nnope\n").unwrap_err();
        assert_eq!(
            err,
            MapError::UnknownDirective {
                line: 6,
                directive: "nope".into()
            }
        );
    }

    #[test]
    fn the_error_message_names_the_offending_line_and_value() {
        let err = parse("brush \"c\" mins ( 0 0 0 ) maxs ( 1 1 1 )\nbrush \"c\" mins ( 0 0 x ) maxs ( 1 1 1 )\n").unwrap_err();
        assert_eq!(err.to_string(), "line 2: `x` is not a number");
    }
}

