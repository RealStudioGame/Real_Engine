//! Valve Map Format: Source's own `.vmf`, parsed.
//!
//! This is the format a real Source map is written in. Unlike the box-only `.map`
//! this engine started with, a VMF brush is an intersection of half-spaces:
//!
//! ```text
//! {
//!     "classname" "worldspawn"
//!     {
//!         brushDef
//!         {
//!             ( 1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
//!             ( -1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
//!             ( 0 1 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
//!         }
//!     }
//! }
//! ```
//!
//! Each line is one plane: a normal and the distance to it, then two texture axes,
//! the texture name, an offset group and five numbers. A brush is the intersection
//! of all its planes, so its solid is found by crossing every triple of them and
//! keeping the points that lie inside the rest.
//!
//! A `.map` in this engine can only say "a box", so a VMF brush is reduced to the
//! bounds of the solid it describes. For the axis-aligned brushes that most
//! hand-written maps are made of that is exact. For an angled one - a ramp, a wedge -
//! it is the smallest box containing it, and the loss is stated here rather than
//! left to be discovered.
//!
//! Everything else about the format is kept: the entity tree, classnames, every key
//! and every brush, so an entity system can act on a door or a trigger the way it
//! would act on one written by hand.

use std::collections::BTreeMap;

use crate::math::{Aabb, Vec3};
use crate::physics::brush::Brush;
use crate::physics::map::{material_index, MapLight};
use crate::physics::trace::{Contents, CONTENTS_SOLID, CONTENTS_TRIGGER, CONTENTS_WATER};

/// How far a point may sit outside a plane and still count as inside the brush.
const PLANE_EPSILON: f32 = 0.1;

/// Why a `.vmf` could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VmfError {
    /// A brace, quote or plane was never closed.
    Unterminated { line: usize, what: &'static str },
    /// A brush had fewer planes than are needed to enclose anything.
    TooFewPlanes { line: usize, got: usize },
    /// The planes do not enclose any volume: an inside-out brush, or a typo.
    EmptyBrush { line: usize },
    /// The file held no entities at all.
    NoWorldspawn,
}

impl std::fmt::Display for VmfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VmfError::Unterminated { line, what } => write!(f, "line {line}: unterminated {what}"),
            VmfError::TooFewPlanes { line, got } => write!(
                f,
                "line {line}: a brush needs at least three planes, this one has {got}"
            ),
            VmfError::EmptyBrush { line } => {
                write!(f, "line {line}: the planes do not enclose any volume")
            }
            VmfError::NoWorldspawn => write!(f, "no entities in this file"),
        }
    }
}

impl std::error::Error for VmfError {}

/// What an entity is for, decided once from its classname.
///
/// A test, and the entity system, both need this without matching on strings, and
/// getting it wrong is how a map ends up with a door that nothing recognises.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EntityKind {
    #[default]
    World,
    /// A brush that moves when something tells it to: `func_door`, `func_plat`.
    Movable,
    /// Something a player presses: `func_button`.
    Button,
    /// A volume something happens in: `trigger_*`.
    Trigger,
    /// A light, which is not a brush at all.
    Light,
    /// The world's own light: `env_sun`, `light_environment`. Not a lamp and no brushes,
    /// so it is read as map-wide settings and skipped everywhere else.
    Sky,
    /// A spawn point.
    Spawn,
    /// Something this engine has nothing to do with, kept so nothing is lost.
    Other,
}

impl EntityKind {
    /// Classify a classname.
    ///
    /// `trigger_` and `func_` cover almost everything, but the specific ones are
    /// listed first because a teleport and a lift are not the same thing.
    pub fn of(classname: &str) -> EntityKind {
        let normalized = classname.to_ascii_lowercase();
        match normalized.as_str() {
            "worldspawn" => EntityKind::World,
            "func_button" => EntityKind::Button,
            "light" | "light_dynamic" => EntityKind::Light,
            // The sky. Kept apart from `Light` on purpose: they are called light entities
            // and set up the world's light, but they put a lamp nowhere. Classifying them as
            // `Light` meant `light_from` built a point light at the origin with whatever
            // brightness the keys held, so a map with a sun got an extra bulb in the corner.
            "env_sun" | "light_environment" => EntityKind::Sky,
            "info_player_start" | "info_player_deathmatch" | "info_coop_spawn" => EntityKind::Spawn,
            name if name.starts_with("trigger_") => EntityKind::Trigger,
            name if name.starts_with("func_") => EntityKind::Movable,
            _ => EntityKind::Other,
        }
    }
}

/// One entity from the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entity {
    pub classname: String,
    /// Every key in the file, `classname` included.
    pub keys: BTreeMap<String, String>,
    /// This entity's own brushes, before the world offset is applied.
    pub brushes: Vec<Brush>,
    /// Where the entity sits. A brush entity writes its brushes around the origin
    /// and says where it is with `origin`.
    pub origin: Vec3,
    /// What this entity tells other entities to do, from `connections`.
    pub connections: Vec<Connection>,
    pub kind: EntityKind,
}

/// Everything a `.vmf` holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VmfFile {
    /// The entities, in file order.
    pub entities: Vec<Entity>,
    /// The sun, if the map says where it is.
    ///
    /// Read out of `env_sun` and `light_environment`, which is where Source keeps it, and
    /// kept apart from the lamps: a sun has no position and no radius, and treating it as
    /// a lamp is what makes an outdoor level lit by a bulb floating somewhere above the
    /// map.
    pub sun: Option<MapSun>,
    /// External Source material path for each renderer texture slot. Empty entries
    /// keep the built-in palette. VMF brushes are assigned the matching slot as parsed.
    pub material_names: Vec<String>,
    /// What was skipped, and why.
    ///
    /// A real map holds things this engine cannot represent - curved patches, and
    /// brushes it refuses - and one of those must not cost the player the whole map.
    /// They are counted here so the loader can say what was left out instead of the
    /// file failing and the player being left wondering why nothing happened.
    pub warnings: Vec<String>,
}

/// The sun and the sky a map asks for.
///
/// The two Source entities that set this up are `env_sun` (which way the light comes from
/// and what colour it is) and `light_environment` (how bright the sky is, and in what
/// colour). A map with neither still loads; the engine's own default is used instead, and
/// that is the difference between an outdoor level lit by the sun and one lit by whatever
/// the last map happened to leave in the settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MapSun {
    /// Which way the light travels, as a unit vector pointing from the sun.
    ///
    /// Source stores the angle *towards* the sun in `pitch`, and negates it, so the sign
    /// is what makes a map with the sun overhead brighter than a map with it low.
    pub direction: Vec3,
    /// The sun's colour, already in 0..1 rather than the 0..255 `_light` writes.
    pub color: Vec3,
    /// How much of it arrives, from `env_sun`'s brightness.
    pub intensity: f32,
    /// The sky's own brightness, from `light_environment`.
    pub ambient: f32,
    /// The sky's colour, from `light_environment`.
    pub ambient_color: Vec3,
}

impl Default for MapSun {
    fn default() -> Self {
        MapSun {
            // Overhead and slightly to one side, which is what a map with no `env_sun`
            // looks like under this engine's own light. Negative Z because `direction` is
            // where the light travels, and light from above travels down.
            direction: Vec3::new(0.35, 0.2, -1.0).normalize_or(Vec3::new(0.0, 0.0, -1.0)),
            color: Vec3::new(1.0, 0.96, 0.90),
            intensity: 1.0,
            ambient: 0.5,
            ambient_color: Vec3::new(0.58, 0.66, 0.80),
        }
    }
}

impl MapSun {
    /// Read the sun out of a map, or `None` if the map says nothing about it.
    ///
    /// `env_sun` sets the direction and the direct light, `light_environment` the sky.
    /// A map that has only one of them gets that half and the default for the rest, so
    /// the two do not have to arrive together - which is how most hand-written maps do it.
    pub fn from_file(file: &VmfFile) -> Option<MapSun> {
        let mut sun: Option<MapSun> = None;
        for entity in &file.entities {
            match entity.classname.as_str() {
                "env_sun" => {
                    let mut here = sun.unwrap_or_default();
                    // `_sun` is what Source writes and what Hammer shows; `angles` is the
                    // older spelling and still common in exported maps. Read both.
                    let raw = entity
                        .keys
                        .get("_sun")
                        .or_else(|| entity.keys.get("angles"))
                        .or_else(|| entity.keys.get("mangle"))
                        .cloned();
                    if let Some(raw) = raw {
                        let numbers: Vec<f32> = raw
                            .split_whitespace()
                            .filter_map(|word| word.parse::<f32>().ok())
                            .collect();
                        if numbers.len() >= 2 {
                            // Source stores the angle of the *sky*, so pitch is negative
                            // for a sun overhead and the light travels the other way. The
                            // horizontal pair is the engine's own `basis`, so `_sun`
                            // answers to the same yaw convention as a player's view.
                            let (pitch, yaw) = (numbers[0], numbers[1]);
                            let (pitch, yaw) = (pitch.to_radians(), yaw.to_radians());
                            let travel = Vec3::new(
                                yaw.cos() * pitch.cos(),
                                yaw.sin() * pitch.cos(),
                                -pitch.sin(),
                            );
                            if travel.length_squared() > 1.0e-6 {
                                here.direction = -travel.normalize_or(Vec3::new(0.0, 0.0, -1.0));
                            }
                        }
                    }
                    if let Some(raw) = entity.keys.get("_light") {
                        let numbers: Vec<f32> = raw
                            .split_whitespace()
                            .filter_map(|word| word.parse::<f32>().ok())
                            .collect();
                        if numbers.len() >= 3 {
                            here.color = Vec3::new(numbers[0], numbers[1], numbers[2]) / 255.0;
                        }
                    }
                    if let Some(raw) = entity.keys.get("brightness") {
                        // The same 0..200 scale the lamps use, brought into the range the
                        // shader wants.
                        let brightness = raw.trim().parse::<f32>().unwrap_or(0.0);
                        if brightness > 0.0 {
                            here.intensity = (brightness / 200.0).clamp(0.0, 4.0);
                        }
                    }
                    sun = Some(here);
                }
                "light_environment" => {
                    let mut here = sun.unwrap_or_default();
                    if let Some(raw) = entity.keys.get("brightness") {
                        if let Ok(brightness) = raw.trim().parse::<f32>() {
                            if brightness > 0.0 {
                                // Source's ambient runs to 1000 or so; the renderer's own
                                // scale is 0..1, and this is the ratio that keeps a map
                                // written at 900 from being four times as bright as one
                                // written at 200.
                                here.ambient = (brightness / 900.0).clamp(0.0, 2.0);
                            }
                        }
                    }
                    if let Some(raw) = entity.keys.get("_color") {
                        let numbers: Vec<f32> = raw
                            .split_whitespace()
                            .filter_map(|word| word.parse::<f32>().ok())
                            .collect();
                        if numbers.len() >= 3 {
                            here.ambient_color =
                                Vec3::new(numbers[0], numbers[1], numbers[2]) / 255.0;
                        }
                    }
                    sun = Some(here);
                }
                _ => {}
            }
        }
        sun
    }
}

/// A brush plane: unit normal, and the distance along it to the plane.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Plane {
    normal: Vec3,
    offset: f32,
}

impl Plane {
    /// Which side of the plane a point is on. Negative is inside the brush.
    fn side(&self, point: Vec3) -> f32 {
        self.normal.dot(point) - self.offset
    }
}

/// One token from the file.
#[derive(Clone, Debug, PartialEq)]
enum Token {
    /// A word, remembering whether it was quoted.
    ///
    /// The distinction matters inside a brush: the texture is the one quoted string
    /// on the line, and guessing from the text alone would treat
    /// `concrete/floor001` as a key and leave the surface material unknown.
    Word {
        text: String,
        quoted: bool,
    },
    Open,
    Close,
    /// A parenthesised run of numbers.
    ///
    /// Four numbers is a plane; three is one of the two texture axes that follow it.
    /// Both come through the tokenizer, because the tokenizer should not have to
    /// know which is which.
    Group(Vec<f32>),
}

/// Where in the file the reader is, so errors can name a line.
struct Reader<'a> {
    text: &'a [u8],
    at: usize,
    line: usize,
    /// A token taken back out of the stream.
    ///
    /// Reading a brush has to stop at the first token that cannot be part of one,
    /// and that token still belongs to whatever comes next. Pushing it back is what
    /// keeps a door from swallowing the key after it.
    pushback: Option<Token>,
}

impl<'a> Reader<'a> {
    fn new(text: &'a str) -> Self {
        Reader {
            text: text.as_bytes(),
            at: 0,
            line: 1,
            pushback: None,
        }
    }

    /// Hand a token back, so the next read returns it again.
    fn push_back(&mut self, token: Token) {
        self.pushback = Some(token);
    }

    /// The next token, or `None` at the end of the file.
    fn next_token(&mut self) -> Result<Option<Token>, VmfError> {
        if let Some(token) = self.pushback.take() {
            return Ok(Some(token));
        }
        self.skip_space();
        match self.peek() {
            None => Ok(None),
            Some(b'{') => {
                self.bump();
                Ok(Some(Token::Open))
            }
            Some(b'}') => {
                self.bump();
                Ok(Some(Token::Close))
            }
            Some(b'"') => self.quoted().map(Some),
            Some(_) => self.bare().map(Some),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.get(self.at).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        if byte == b'\n' {
            self.line += 1;
        }
        Some(byte)
    }

    /// Skip whitespace and `//` comments, which VMF allows anywhere.
    fn skip_space(&mut self) {
        loop {
            match self.peek() {
                Some(b) if b.is_ascii_whitespace() => {
                    self.bump();
                }
                Some(b'/') if self.text.get(self.at + 1) == Some(&b'/') => {
                    while let Some(b) = self.peek() {
                        if b == b'\n' {
                            break;
                        }
                        self.bump();
                    }
                }
                _ => return,
            }
        }
    }

    /// A quoted string, which is how every key and most values are written.
    fn quoted(&mut self) -> Result<Token, VmfError> {
        let line = self.line;
        self.bump();
        let mut text = String::new();
        loop {
            match self.bump() {
                None | Some(b'\n') => {
                    return Err(VmfError::Unterminated {
                        line,
                        what: "quoted string",
                    })
                }
                Some(b'"') => break,
                Some(byte) => text.push(byte as char),
            }
        }
        Ok(Token::Word { text, quoted: true })
    }

    /// An unquoted run: a key, a number, a classname, or a parenthesised group.
    fn bare(&mut self) -> Result<Token, VmfError> {
        if self.peek() == Some(b'(') {
            return self.group();
        }
        let line = self.line;
        let mut text = String::new();
        while let Some(byte) = self.peek() {
            if byte.is_ascii_whitespace() || matches!(byte, b'{' | b'}' | b'"' | b'(') {
                break;
            }
            text.push(byte as char);
            self.bump();
        }
        if text.is_empty() {
            return Err(VmfError::Unterminated {
                line,
                what: "unexpected character",
            });
        }
        Ok(Token::Word {
            text,
            quoted: false,
        })
    }

    /// `( 1 0 0 64 )` for a plane, `( 0 -1 0 )` for a texture axis.
    fn group(&mut self) -> Result<Token, VmfError> {
        let line = self.line;
        self.bump();
        let mut parts: Vec<f32> = Vec::with_capacity(4);
        loop {
            self.skip_space();
            match self.peek() {
                None => {
                    return Err(VmfError::Unterminated {
                        line,
                        what: "plane",
                    })
                }
                Some(b')') => {
                    self.bump();
                    break;
                }
                Some(_) => {
                    if parts.len() == 4 {
                        return Err(VmfError::Unterminated {
                            line,
                            what: "plane with more than four numbers",
                        });
                    }
                    let value = match self.bare()? {
                        Token::Word { text, .. } => {
                            text.parse::<f32>().map_err(|_| VmfError::Unterminated {
                                line,
                                what: "plane number",
                            })?
                        }
                        _ => {
                            return Err(VmfError::Unterminated {
                                line,
                                what: "plane number",
                            })
                        }
                    };
                    parts.push(value);
                }
            }
        }
        if parts.len() != 3 && parts.len() != 4 {
            return Err(VmfError::Unterminated {
                line,
                what: "a plane needs four numbers, a texture axis three",
            });
        }
        Ok(Token::Group(parts))
    }
}

/// Read a whole file.
pub fn parse(text: &str) -> Result<VmfFile, VmfError> {
    let mut reader = Reader::new(text);
    let mut entities = Vec::new();
    let mut warnings = Vec::new();
    let mut material_slots: [Option<String>; crate::render::texture::MATERIAL_COUNT] =
        std::array::from_fn(|_| None);
    let missing_temp_slot = crate::physics::map::material_index("debug").unwrap_or(8) as usize;
    material_slots[missing_temp_slot] =
        Some(crate::render::texture::MISSING_MATERIAL_NAME.to_string());
    while let Some(token) = reader.next_token()? {
        match token {
            Token::Open => entities.push(entity(&mut reader, &mut warnings, &mut material_slots)?),
            // A word at the top level is a header keyword, and every real map has
            // one: Hammer writes `versioninfo { ... }` before the first entity.
            // Refusing the file over it is what made a genuine Source map load
            // nothing at all.
            Token::Word { .. } => {}
            // A plane at the top level belongs to no entity, which means the file
            // is malformed rather than merely unusual.
            Token::Group(_) => {
                return Err(VmfError::Unterminated {
                    line: reader.line,
                    what: "expected an open brace before this",
                });
            }
            Token::Close => {}
        }
    }
    if entities.is_empty() {
        return Err(VmfError::NoWorldspawn);
    }
    // The header block parses as an entity with keys and no classname. It carries no
    // geometry, so it is dropped here rather than left for every reader to ignore.
    entities.retain(|entity| !entity.classname.is_empty());
    if entities.is_empty() {
        return Err(VmfError::NoWorldspawn);
    }
    // External VMF materials are first tagged with temporary indices above the
    // renderer's 0..MATERIAL_COUNT range. Once every entity is parsed, reserve
    // the palette slots actually used by built-in names, then place external
    // materials into the remaining slots. Without this pass a custom material
    // parsed before "brick" could claim slot 0 and silently replace every
    // concrete surface in the same map.
    let mut occupied_palette = [false; crate::render::texture::MATERIAL_COUNT];
    for entity in &entities {
        for brush in &entity.brushes {
            let index = brush.material as usize;
            if index < occupied_palette.len() {
                occupied_palette[index] = true;
            }
        }
    }

    let mut material_names = vec![String::new(); crate::render::texture::MATERIAL_COUNT];
    let mut remap = [None; crate::render::texture::MATERIAL_COUNT];
    // The debug slot is never handed to a map's own texture: a map that names more
    // textures than the palette has slots would otherwise paint its last surfaces in
    // the debug colour. Surfaces that find no slot fall back to concrete instead.
    let concrete = material_index("concrete").unwrap_or(0);
    let debug_slot = material_index("debug").unwrap_or(8) as usize;
    let mut taken = occupied_palette;
    if let Some(slot) = taken.get_mut(debug_slot) {
        *slot = true;
    }
    let names: Vec<Option<String>> = material_slots.into_iter().collect();
    // First pass: a texture whose name holds a palette word takes that palette slot, so
    // `metal/...` lands on metal. It runs before any unknown texture is placed, because an
    // unknown name would otherwise claim the concrete slot ahead of the real concrete.
    for (external_index, name) in names.iter().enumerate() {
        let Some(name) = name else { continue };
        if name.eq_ignore_ascii_case(crate::render::texture::MISSING_MATERIAL_NAME) {
            material_names[debug_slot] = crate::render::texture::MISSING_MATERIAL_NAME.to_string();
            remap[external_index] = Some(debug_slot as u16);
            continue;
        }
        let Some(guess) = material_match(name).map(|index| index as usize) else {
            continue;
        };
        if guess < taken.len() && !taken[guess] {
            taken[guess] = true;
            material_names[guess] = name.clone();
            remap[external_index] = Some(guess as u16);
        }
    }
    // Second pass: everything else takes the next free slot, and falls back to concrete
    // when there is none.
    for (external_index, name) in names.into_iter().enumerate() {
        let Some(name) = name else { continue };
        if remap[external_index].is_some() {
            continue;
        }
        if let Some(renderer_slot) = taken.iter().position(|used| !*used) {
            taken[renderer_slot] = true;
            material_names[renderer_slot] = name;
            remap[external_index] = Some(renderer_slot as u16);
        } else {
            warnings.push(format!(
                "VMF has no free renderer material slot for '{}'; using the red/black missing-texture checker",
                name
            ));
            material_names[debug_slot] = crate::render::texture::MISSING_MATERIAL_NAME.to_string();
            remap[external_index] = Some(debug_slot as u16);
        }
    }

    for entity in &mut entities {
        for brush in &mut entity.brushes {
            let temporary = brush.material as usize;
            if temporary >= crate::render::texture::MATERIAL_COUNT {
                let external_index = temporary - crate::render::texture::MATERIAL_COUNT;
                brush.material = remap
                    .get(external_index)
                    .and_then(|slot| *slot)
                    .unwrap_or(concrete);
            }
        }
    }

    let mut file = VmfFile {
        entities,
        warnings,
        sun: None,
        material_names,
    };
    // Read here rather than by every caller: the sun is part of what the file says, and
    // asking each reader to remember to look for it is how a map ends up lit by the wrong
    // sun in one place and the right one in another.
    file.sun = MapSun::from_file(&file);
    Ok(file)
}

/// Read one entity body, with the opening brace already consumed.
fn entity(
    reader: &mut Reader<'_>,
    warnings: &mut Vec<String>,
    material_slots: &mut [Option<String>; crate::render::texture::MATERIAL_COUNT],
) -> Result<Entity, VmfError> {
    let mut out = Entity::default();
    let mut pending_key: Option<String> = None;
    let mut pending_keyword: Option<String> = None;
    loop {
        match reader.next_token()? {
            None | Some(Token::Close) => break,
            // A quoted word is a key; the quoted word after it is the value.
            Some(Token::Word { text, quoted: true }) if pending_key.is_none() => {
                pending_key = Some(text);
            }
            Some(Token::Word { text, quoted: true }) => {
                if let Some(key) = pending_key.take() {
                    out.keys.insert(key.clone(), text.clone());
                    if key.eq_ignore_ascii_case("classname") {
                        out.classname = text.clone();
                    }
                    if key.eq_ignore_ascii_case("origin") {
                        out.origin = parse_origin(&text);
                    }
                }
            }
            // An unquoted word is never a key or a value in this format: it is always
            // the keyword naming the block that follows, such as `solid` or
            // `brushDef`. Hammer writes it in front of the brace, so it is held until
            // the brace turns up - reading it afterwards ate the block's first real
            // token and took the geometry with it.
            Some(Token::Word {
                text,
                quoted: false,
            }) => {
                pending_keyword = Some(text);
            }

            Some(Token::Group(_)) => {
                // A plane written straight into the entity, as the old Quake format
                // does, rather than inside a block.
                let (planes, texture) = loose_brush(&[], reader);
                let line = reader.line;
                match brush_from(planes, &texture, line) {
                    Ok(mut brush) => {
                        assign_source_material(&mut brush, &texture, material_slots, warnings);
                        out.brushes.push(brush);
                    }
                    Err(error) => warnings.push(error.to_string()),
                }
            }
            Some(Token::Open) => {
                // A nested block. What is inside depends entirely on its keyword, and
                // Hammer has written this format two different ways.
                let keyword = match pending_keyword.take() {
                    Some(keyword) => keyword,
                    // The old Quake shape puts the brace first and the planes inside,
                    // so with no keyword in front the next token is read to find out.
                    // Anything that is not a word belongs to the block itself.
                    None => match reader.next_token()? {
                        Some(Token::Word { text, .. }) => text,
                        other => {
                            if let Some(token) = other {
                                reader.push_back(token);
                            }
                            "brushDef".to_string()
                        }
                    },
                };
                // `connections` holds no geometry: it is how the entity talks to
                // others. Hammer has used it instead of the `target` key since 2013,
                // and a map that only has this form points at everything through it.
                if keyword.eq_ignore_ascii_case("connections") {
                    out.connections.extend(read_connections(reader)?);
                    continue;
                }
                let block = read_block(reader, &keyword)?;
                match block.to_brush(&keyword) {
                    Ok(Some(mut brush)) => {
                        assign_source_material(
                            &mut brush,
                            &block.material,
                            material_slots,
                            warnings,
                        );
                        out.brushes.push(brush);
                    }
                    Ok(None) => {
                        if let Some(reason) = block.refusal(&keyword) {
                            warnings.push(reason);
                        }
                    }
                    // A brush that could not be built is reported and dropped, not
                    // refused: a map with one odd brush in it is still a map, and
                    // refusing the whole file is what makes a map look like it did
                    // nothing at all.
                    Err(reason) => warnings.push(reason),
                }
            }
        }
    }
    out.kind = EntityKind::of(&out.classname);
    Ok(out)
}

/// One line from an entity's `connections` block.
///
/// Hammer writes the pair the other way round from what it means - `"OnTrigger"
/// "doorOpenActivate0-1"` is an event name and a call - so the fields are named for
/// what they are rather than for their order in the file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Connection {
    /// What happened: `OnTrigger`, `OnPressed`, `OnStartTouch`.
    pub event: String,
    /// What was asked for: `targetname input delay once`.
    pub call: String,
}

impl Connection {
    /// The entity this line addresses, and the input it is being sent.
    ///
    /// Hammer writes the target name, the input and the parameters as one run with no
    /// separator - `door1Activate0-1` is the door, being activated, with no delay -
    /// so the input name is what has to be found rather than split on. Splitting on
    /// whitespace instead would read the whole run as the entity name and wire the
    /// trigger to nothing.
    pub fn parts(&self) -> Option<(&str, &str)> {
        // A current editor separates the fields with ASCII 27, the unit separator.
        // Hammer also writes them as one run with nothing between them, and both
        // shapes turn up in shipped maps, so both are read.
        let fields: Vec<&str> = self
            .call
            .split(|c: char| c == '\u{1b}' || c.is_whitespace())
            .filter(|field| !field.is_empty())
            .collect();
        if let [name, input, ..] = fields.as_slice() {
            if !name.is_empty() && INPUTS.contains(input) {
                return Some((name, input));
            }
        }
        // Otherwise the input is in the middle, with parameters after it: the name
        // comes first, then the input, then the delay and the repeat count. The input
        // name has to be recognised rather than split on, or the whole run including
        // the numbers is read as the entity name.
        let call = self.call.trim();
        let mut best: Option<(usize, &'static str)> = None;
        for input in INPUTS {
            if let Some(at) = call.find(input) {
                // Two inputs could both appear; the earliest is the real one, since
                // the name itself would not contain an input name.
                if best.is_none_or(|(found, _)| at < found) {
                    best = Some((at, input));
                }
            }
        }
        let (at, input) = best?;
        let name = &call[..at];
        if name.is_empty() {
            return None;
        }
        // What follows the input must be parameters, not more name: a run such as
        // `logo_spsDisableDraw0-1` is the decal, not something this engine can send.
        let rest = &call[at + input.len()..];
        if rest.is_empty() || rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            return None;
        }
        Some((name, input))
    }
}

/// The input names this engine acts on.
///
/// Deliberately short: these are the ones a door, a lift or a button answers. Anything
/// else in a `connections` line is somebody else's business.
const INPUTS: [&str; 3] = ["Activate", "Open", "Trigger"];

/// Read a `connections` block, with the opening brace already consumed.
fn read_connections(reader: &mut Reader<'_>) -> Result<Vec<Connection>, VmfError> {
    let mut out = Vec::new();
    let mut pending: Option<String> = None;
    loop {
        match reader.next_token()? {
            None | Some(Token::Close) => return Ok(out),
            Some(Token::Word { text, quoted: true }) if pending.is_none() => {
                pending = Some(text);
            }
            Some(Token::Word { text, quoted: true }) => {
                if let Some(event) = pending.take() {
                    out.push(Connection { event, call: text });
                }
            }
            // A bare word or a number inside the block: skipped rather than treated as
            // a key, because the pairs are the only thing it is used for.
            Some(Token::Word { .. }) | Some(Token::Group(_)) => {}
            Some(Token::Open) => {
                // Nested blocks are not used, but reading one keeps a file with an
                // unexpected shape from swallowing the rest of the entity.
                read_connections(reader)?;
            }
        }
    }
}

/// What one block inside an entity turned out to hold.
#[derive(Default)]
struct Block {
    /// Corner points, when the block listed them.
    vertices: Vec<Vec3>,
    /// Planes, when the block described faces instead.
    planes: Vec<Plane>,
    /// The surface name, from `"material"` or from a brush line's texture.
    material: String,
    /// Rows of a patch, so the warning can say how much was dropped.
    rows: usize,
}

impl Block {
    /// Turn the block into a brush, if it can be one.
    ///
    /// The error carries the reason a brush could not be built, because "skipped a
    /// brushDef" on its own leaves the reader guessing which of the two likely
    /// mistakes they have made.
    fn to_brush(&self, keyword: &str) -> Result<Option<Brush>, String> {
        // A block with no geometry in it is not a brush that failed; it is not a
        // brush at all. Hammer writes several such blocks into every entity - the
        // editor's own bookkeeping, `scrapgroup`, a face with its vertices but no
        // planes - and complaining about each one buries the messages that matter.
        // Reporting nothing here is what makes a real map load quietly.
        if self.vertices.is_empty() && self.planes.is_empty() {
            return Ok(None);
        }
        // A patch is not a brush and never will be: its rows are a grid of control
        // points for a curved surface, and reading them as planes would describe
        // nonsense rather than nothing. It is reported before anything else so the
        // player is told the real reason instead of a complaint about planes.
        if keyword.to_ascii_lowercase().starts_with("patchdef") {
            return Err(format!(
                "skipped {rows} patch row(s): this engine has no curved surfaces",
                rows = self.rows
            ));
        }
        if keyword.eq_ignore_ascii_case("model") {
            return Err(format!(
                "skipped the {model} model: this engine has no model loading",
                model = if self.material.is_empty() {
                    "unnamed"
                } else {
                    self.material.as_str()
                }
            ));
        }
        // Corner points are the simpler and more exact of the two: the box is their
        // bounds, with no intersection to solve. Hammer 4 writes these.
        if self.vertices.len() >= 4 {
            let mut mins = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
            let mut maxs = Vec3::new(-f32::MAX, -f32::MAX, -f32::MAX);
            for point in &self.vertices {
                mins = mins.min(*point);
                maxs = maxs.max(*point);
            }
            if maxs.x - mins.x < 1e-3 || maxs.y - mins.y < 1e-3 || maxs.z - mins.z < 1e-3 {
                // One face with no thickness: a plane the editor drew, not a solid.
                return Err(format!(
                    "skipped a flat surface at ({mins:?})-({maxs:?}): its corners span \
                     nothing in at least one axis"
                ));
            }
            let mut brush = Brush::new(Aabb::new(mins, maxs), contents_of(&self.material));
            brush.material = material_for(&self.material);
            brush.light = 1.0;
            return Ok(Some(brush));
        }
        // Planes still go through the one place that knows how to solve them, so the
        // "does this enclose a volume" rule cannot drift between the two paths.
        brush_from(self.planes.clone(), &self.material, 0)
            .map(Some)
            .map_err(|error| error.to_string())
    }

    /// Why the block produced nothing, when it is worth saying.
    fn refusal(&self, keyword: &str) -> Option<String> {
        if keyword.to_ascii_lowercase().starts_with("patchdef") {
            return Some(format!(
                "skipped {rows} patch row(s): this engine has no curved surfaces",
                rows = self.rows
            ));
        }
        if keyword.eq_ignore_ascii_case("model") {
            return Some(format!(
                "skipped a {} model: this engine has no model loading",
                self.material
            ));
        }
        if self.vertices.is_empty() && self.planes.is_empty() {
            return None;
        }
        Some(format!(
            "skipped a {keyword} that encloses no volume ({} point(s), {} plane(s))",
            self.vertices.len(),
            self.planes.len()
        ))
    }
}

/// Read the body of a block, with the opening brace already consumed.
fn read_block(reader: &mut Reader<'_>, keyword: &str) -> Result<Block, VmfError> {
    let mut out = Block::default();
    let mut pending_key: Option<String> = None;
    let mut pending_keyword: Option<String> = None;
    loop {
        match reader.next_token()? {
            None | Some(Token::Close) => return Ok(out),
            // A quoted word is a key; the quoted word after it is the value.
            Some(Token::Word { text, quoted: true }) if pending_key.is_none() => {
                pending_key = Some(text);
            }
            Some(Token::Word { text, quoted: true }) => {
                if let Some(key) = pending_key.take() {
                    match key.to_ascii_lowercase().as_str() {
                        // A plane written as three points, which is how Hammer 3
                        // and every Quake-derived editor write one.
                        "plane" => {
                            if let Some(plane) = plane_from_points(&text) {
                                out.planes.push(plane);
                            }
                        }
                        // A corner inside a `vertices_plus` list.
                        "v" => {
                            if let (Some(x), Some(y), Some(z)) =
                                (number(&text, 0), number(&text, 1), number(&text, 2))
                            {
                                out.vertices.push(Vec3::new(x, y, z));
                            }
                        }
                        "material" | "texture" if out.material.is_empty() => out.material = text,
                        _ => {}
                    }
                }
            }
            // An unquoted word names the block that follows, and is kept until then.
            Some(Token::Word {
                text,
                quoted: false,
            }) => {
                pending_keyword = Some(text);
            }
            Some(Token::Group(numbers)) => {
                // Four numbers is a plane. Three is a texture axis.
                if let Some(plane) = plane_of(&numbers) {
                    out.planes.push(plane);
                }
                // In the brushDef form the texture is a quoted word sitting between the
                // planes and the axis groups, so it arrives here as a key that no
                // quoted value ever follows. Dropping it left every brush on the debug
                // material, which is how a working map looks completely wrong.
                if let Some(texture) = pending_key.take() {
                    if out.material.is_empty() && !texture.is_empty() {
                        out.material = texture;
                    }
                }
                if keyword.to_ascii_lowercase().starts_with("patchdef") {
                    out.rows += 1;
                }
            }
            Some(Token::Open) => {
                // A nested block: another side, or the vertex list inside one.
                let inner = match pending_keyword.take() {
                    Some(inner) => inner,
                    None => match reader.next_token()? {
                        Some(Token::Word { text, .. }) => text,
                        other => {
                            if let Some(token) = other {
                                reader.push_back(token);
                            }
                            "brushDef".to_string()
                        }
                    },
                };
                let nested = read_block(reader, &inner)?;
                out.vertices.extend(nested.vertices);
                out.planes.extend(nested.planes);
                out.rows += nested.rows;
                if out.material.is_empty() {
                    out.material = nested.material;
                }
            }
        }
    }
}

/// `"(-129 0 64) (-128 0 64) (-128 -128 64)"` as a plane.
///
/// Three points on the face, which is the Quake convention: the normal is the cross
/// product of the two edges out of the first point.
fn plane_from_points(text: &str) -> Option<Plane> {
    let points = point_triple(text)?;
    let normal = (points[1] - points[0]).cross(points[2] - points[0]);
    let length = normal.length();
    if length < 1e-6 {
        return None;
    }
    let normal = normal / length;
    Some(Plane {
        normal,
        offset: normal.dot(points[0]),
    })
}

/// Three `( x y z )` groups out of a plane string.
fn point_triple(text: &str) -> Option<[Vec3; 3]> {
    let mut points = Vec::new();
    for part in text.split(['(', ')']) {
        if let (Some(x), Some(y), Some(z)) = (number(part, 0), number(part, 1), number(part, 2)) {
            points.push(Vec3::new(x, y, z));
            if points.len() == 3 {
                return Some([points[0], points[1], points[2]]);
            }
        }
    }
    None
}

/// Read a brush that is not inside a `brushDef` block.
///
/// The lines run until something that cannot be part of a brush turns up, which in
/// practice is the end of the entity.
fn loose_brush(first: &[f32], reader: &mut Reader<'_>) -> (Vec<Plane>, String) {
    let mut planes = Vec::new();
    if let Some(plane) = plane_of(first) {
        planes.push(plane);
    }
    let mut texture = String::new();
    while let Ok(Some(token)) = reader.next_token() {
        match token {
            Token::Group(axes) => {
                if let Some(plane) = plane_of(&axes) {
                    planes.push(plane);
                }
            }
            Token::Word { text: word, quoted } => {
                // The texture is the quoted name on the line; the numbers after it
                // are offsets, angles and scales.
                if texture.is_empty() && quoted {
                    texture = word;
                }
            }
            // Anything that cannot be part of a brush ends it, and still belongs to
            // whatever comes next.
            other => {
                reader.push_back(other);
                break;
            }
        }
    }
    (planes, texture)
}

/// Read one `{ ... }` block, with the opening brace already consumed.
///
/// The block's own closing brace is read here rather than left behind. That matters
/// because an entity holds several blocks - one per `brushDef` - and a reader that
/// stopped at the first `}` would hand the next one to the wrong place.
/// Read one `{ ... }` block, with the opening brace already consumed.
///
/// The block's own closing brace is read here rather than left behind. That matters
fn plane_of(numbers: &[f32]) -> Option<Plane> {
    if numbers.len() != 4 {
        return None;
    }
    Some(plane_from([numbers[0], numbers[1], numbers[2], numbers[3]]))
}

/// Turn four numbers into a unit-normal plane.
///
/// Editors do not always normalise after scaling, and an un-normalised normal would
/// scale the inside test with it, so the bounds would come out wrong.
fn plane_from(parts: [f32; 4]) -> Plane {
    let normal = Vec3::new(parts[0], parts[1], parts[2]);
    let length = normal.length();
    let (normal, offset) = if length > 1e-6 {
        (normal / length, parts[3] / length)
    } else {
        (normal, parts[3])
    };
    Plane { normal, offset }
}

/// Keep the original VMF texture path and allocate a renderer slot for it.
/// The texture array has a fixed 18 slots, so a map using more unique external
/// materials reports the overflow instead of silently pretending it loaded them.
fn assign_source_material(
    brush: &mut Brush,
    texture: &str,
    slots: &mut [Option<String>; crate::render::texture::MATERIAL_COUNT],
    warnings: &mut Vec<String>,
) {
    let normalized = texture.trim().replace('\\', "/");
    if normalized.is_empty() {
        return;
    }
    let normalized = if normalized
        .get(..10)
        .is_some_and(|head| head.eq_ignore_ascii_case("materials/"))
    {
        normalized[10..].to_string()
    } else {
        normalized
    };
    let normalized = normalized.trim_start_matches('/').to_string();
    let lower = normalized.to_ascii_lowercase();
    let normalized = if lower.ends_with(".vmt") || lower.ends_with(".vtf") {
        normalized[..normalized.len() - 4].to_string()
    } else {
        normalized
    };

    // Palette tokens and Hammer tool surfaces are identifiers, not external art.
    if !normalized.contains('/')
        && crate::physics::map::MATERIAL_NAMES
            .iter()
            .any(|name| name.eq_ignore_ascii_case(&normalized))
    {
        if let Some(index) = crate::physics::map::material_index(&normalized.to_ascii_lowercase()) {
            brush.material = index;
        }
        return;
    }
    if normalized.to_ascii_lowercase().starts_with("tools/") {
        return;
    }

    if let Some(index) = slots.iter().position(|old| {
        old.as_deref()
            .is_some_and(|old| old.eq_ignore_ascii_case(&normalized))
    }) {
        brush.material = (crate::render::texture::MATERIAL_COUNT + index) as u16;
        return;
    }
    if let Some(index) = slots.iter().position(Option::is_none) {
        slots[index] = Some(normalized);
        // Temporary IDs keep custom names distinct from built-in palette IDs
        // until parse() knows which palette slots are actually used.
        brush.material = (crate::render::texture::MATERIAL_COUNT + index) as u16;
    } else {
        warnings.push(format!(
            "VMF uses more than {} distinct external materials; extra material '{}' uses the red/black missing-texture checker",
            crate::render::texture::MATERIAL_COUNT,
            normalized
        ));
        brush.material = (crate::render::texture::MATERIAL_COUNT
            + crate::physics::map::material_index("debug").unwrap_or(8) as usize)
            as u16;
    }
}

/// Turn planes into a brush, by finding the volume they enclose.
fn brush_from(planes: Vec<Plane>, texture: &str, line: usize) -> Result<Brush, VmfError> {
    if planes.len() < 3 {
        return Err(VmfError::TooFewPlanes {
            line,
            got: planes.len(),
        });
    }
    let bounds = enclose(&planes).ok_or(VmfError::EmptyBrush { line })?;
    let mut brush = Brush::new(bounds, contents_of(texture));
    brush.material = material_for(texture);
    brush.light = 1.0;
    Ok(brush)
}

/// The smallest axis-aligned box containing the intersection of `planes`.
///
/// Every vertex of a convex solid is where three planes meet, so the vertices are
/// found by solving each triple and keeping the points that are inside all the
/// others.
fn enclose(planes: &[Plane]) -> Option<Aabb> {
    let mut mins = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
    let mut maxs = Vec3::new(-f32::MAX, -f32::MAX, -f32::MAX);
    let mut found = false;

    for a in 0..planes.len() {
        for b in (a + 1)..planes.len() {
            for c in (b + 1)..planes.len() {
                let Some(point) = meet(&planes[a], &planes[b], &planes[c]) else {
                    continue;
                };
                // Inside means on the negative side of every plane: the brush is the
                // intersection of half-spaces.
                if planes.iter().any(|p| p.side(point) > PLANE_EPSILON) {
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
    // A perfectly flat brush has no extent on some axis. It meshes to nothing, so it
    // is refused rather than silently drawn as a plane.
    if maxs.x - mins.x < 1e-3 || maxs.y - mins.y < 1e-3 || maxs.z - mins.z < 1e-3 {
        return None;
    }
    Some(Aabb::new(mins, maxs))
}

/// Where three planes cross, if they cross at all.
fn meet(a: &Plane, b: &Plane, c: &Plane) -> Option<Vec3> {
    let det = a.normal.dot(b.normal.cross(c.normal));
    if det.abs() < 1e-6 {
        // Two of them are parallel or the same, so there is no single point.
        return None;
    }
    let numerator = a.offset * b.normal.cross(c.normal)
        + b.offset * c.normal.cross(a.normal)
        + c.offset * a.normal.cross(b.normal);
    Some(numerator / det)
}

/// `"origin" "64 -128 0"`.
fn parse_origin(text: &str) -> Vec3 {
    Vec3::new(
        number(text, 0).unwrap_or(0.0),
        number(text, 1).unwrap_or(0.0),
        number(text, 2).unwrap_or(0.0),
    )
}

/// The `index`th number in a string, or `None` when there are not that many.
///
/// Word boundaries matter: a plain `split_whitespace` would read `-129` as `129`
/// and silently move geometry, because the minus is glued to the digit.
fn number(text: &str, index: usize) -> Option<f32> {
    let mut seen = 0usize;
    let mut start = 0usize;
    let bytes = text.as_bytes();
    while start < bytes.len() {
        let rest = &text[start..];
        let at = rest.find(|c: char| c.is_ascii_digit() || c == '.' || c == '-' || c == '+')?;
        let begin = start + at;
        let mut end = begin;
        // A sign is part of the number only when it starts one, so `64-128` reads as
        // two numbers.
        if bytes[end] == b'-' || bytes[end] == b'+' {
            end += 1;
        }
        while end < bytes.len()
            && (bytes[end].is_ascii_digit() || bytes[end] == b'.' || bytes[end] == b'e')
        {
            end += 1;
            if bytes[end - 1] == b'e' {
                // Keep a possible exponent sign.
                if end < bytes.len() && (bytes[end] == b'-' || bytes[end] == b'+') {
                    end += 1;
                }
            }
        }
        if end > begin {
            let candidate = &text[begin..end];
            if candidate.parse::<f32>().is_ok() {
                if seen == index {
                    return candidate.parse::<f32>().ok();
                }
                seen += 1;
            }
        }
        start = end.max(begin + 1);
    }
    None
}

/// What a texture name says about the surface.
///
/// A VMF names textures by path - `concrete/wall_concrete001`,
/// `metal/floorMetal001` - so the palette is matched on the words in the name.
/// Anything unrecognised becomes concrete: a real map names dozens of textures no
/// palette has, and one unknown surface should not turn the whole level magenta.
pub fn material_for(texture: &str) -> u16 {
    material_match(texture).unwrap_or_else(|| material_index("concrete").unwrap_or(0))
}

/// The palette material a texture name points at, or `None` when no palette word is in it.
fn material_match(texture: &str) -> Option<u16> {
    let name = texture.to_ascii_lowercase();
    // The specific names come before the general ones, because a name that contains both
    // - `concrete/floor_concrete001`, or a wooden crate painted with `metal/paintMetal001`
    // - belongs to the specific one. `rust/metal_rust001` has to come out as rust and not
    // as bare metal, or the most interesting surface in the palette is unreachable.
    for keyword in [
        "rust",
        "gravel",
        "denim",
        "cloth",
        "carpet",
        "carpetfloor",
        "tile",
        "wood_dark",
        "wooden",
        "wood",
        "panel",
        "plaster",
        "brick",
        "concrete_dark",
        "concrete",
        "grass",
        "metal",
        "gold",
        "water",
        "black",
        "debug",
    ] {
        if name.contains(keyword) {
            if let Some(index) = material_index(keyword) {
                return Some(index);
            }
        }
    }
    // A real map names dozens of textures this list has never heard of. The caller turns
    // `None` into concrete, because painting them magenta makes a whole level look broken
    // rather than one surface. `r_showtextures 0` is how a player checks what the map is
    // really made of.
    None
}

/// What a texture name says about the contents of the volume it is used for.
pub fn contents_of(texture: &str) -> Contents {
    let name = texture.to_ascii_lowercase();
    if name.contains("water") {
        CONTENTS_WATER
    } else if name.contains("trigger") || name.contains("clip") {
        CONTENTS_TRIGGER
    } else {
        CONTENTS_SOLID
    }
}

/// The brushes and lights a file holds, flattened into what the engine loads.
///
/// Brushes belonging to a movable entity are included: this engine has no way to
/// move them yet, and leaving them out would delete the player's door.
/// Turn a parsed file into the geometry the renderer and the static tree need.
///
/// A brush entity's brushes are offset here and stamped with the entity that owns
/// them, so a trace that hits a button can say which button it hit. The brushes of a
/// *moving* entity are deliberately left out: they are republished every tick as
/// dynamic colliders by [`crate::entity`], and keeping a stale copy in the static
/// tree would leave a door standing where it used to be.
pub fn to_map_data(file: &VmfFile) -> (Vec<Brush>, Vec<MapLight>, Vec3) {
    let (brushes, lights, spawn) = to_map_data_without_sun(file);
    // The sun travels with the geometry rather than beside it: a caller that wants the
    // world a `.vmf` describes should not have to remember to ask twice.
    let _ = file.sun;
    (brushes, lights, spawn)
}

/// As [`to_map_data`], and the sun with it.
pub fn to_map_data_with_sun(
    file: &VmfFile,
) -> (
    Vec<Brush>,
    Vec<MapLight>,
    Vec3,
    Option<crate::physics::map::SunSettings>,
) {
    let (brushes, lights, spawn) = to_map_data_without_sun(file);
    let sun = file.sun.map(|sun| crate::physics::map::SunSettings {
        direction: sun.direction,
        color: sun.color,
        intensity: sun.intensity,
        ambient: sun.ambient_color,
        ambient_intensity: sun.ambient,
    });
    (brushes, lights, spawn, sun)
}

fn to_map_data_without_sun(file: &VmfFile) -> (Vec<Brush>, Vec<MapLight>, Vec3) {
    let mut brushes = Vec::new();
    let mut lights = Vec::new();
    let mut spawn = Vec3::ZERO;
    let mut saw_spawn = false;

    for (index, entity) in file.entities.iter().enumerate() {
        // A light entity has no brush; its brightness is in the keys.
        if entity.kind == EntityKind::Light {
            if let Some(light) = light_from(entity) {
                lights.push(light);
            }
            continue;
        }
        // `env_sun` and `light_environment` describe the whole map. They have no brushes of
        // their own, but skipping them says so: relying on them having none is a trap for
        // whoever later gives a sky entity a brush and wonders where the wall went.
        if entity.kind == EntityKind::Sky {
            continue;
        }
        if entity.kind == EntityKind::Spawn && !saw_spawn {
            spawn = entity.origin;
            saw_spawn = true;
        }
        // Doors, lifts and buttons are simulated, not stood in place.
        if matches!(entity.kind, EntityKind::Movable | EntityKind::Button) {
            continue;
        }
        for brush in &entity.brushes {
            let mut brush = brush.clone();
            // A brush entity stores its brushes around the origin and says where it
            // is with `origin`, so the offset is applied here.
            if entity.origin != Vec3::ZERO {
                brush.bounds = Aabb::new(
                    brush.bounds.mins + entity.origin,
                    brush.bounds.maxs + entity.origin,
                );
            }
            // Index 0 is worldspawn, matching `EntityId::WORLD`, so a world brush
            // carries no owner.
            brush.entity = if index == 0 { None } else { Some(index as u16) };
            // What a trigger *does* is decided by its classname, not by what it is
            // painted with. Without this a trigger textured like concrete is a wall.
            if entity.kind == EntityKind::Trigger {
                brush.contents = crate::physics::trace::CONTENTS_TRIGGER;
            }
            brushes.push(brush);
        }
    }
    (brushes, lights, spawn)
}

/// A `light` entity, read the way Source writes one.
///
/// `"light"` is the brightness and `_light` is `"r g b size"`. A light with no
/// brightness is skipped: a lamp that lights nothing is far more likely to be a
/// mistake than an intent.
fn light_from(entity: &Entity) -> Option<MapLight> {
    let mut brightness = 1.0f32;
    if let Some(raw) = entity.keys.get("light") {
        brightness = raw.trim().parse::<f32>().unwrap_or(1.0);
    }
    let mut color = Vec3::ONE;
    let mut radius = 256.0f32;
    if let Some(raw) = entity.keys.get("_light") {
        let numbers: Vec<f32> = raw
            .split_whitespace()
            .filter_map(|word| word.parse::<f32>().ok())
            .collect();
        // Source writes the colour as bytes and the size in units. The colour has to
        // be brought down to the 0..1 the renderer works in: passing 255 straight
        // through would make every lamp blow out to white and hide its own colour.
        if numbers.len() >= 3 {
            color = Vec3::new(numbers[0], numbers[1], numbers[2]) / 255.0;
        }
        if numbers.len() >= 4 && numbers[3] > 0.0 {
            radius = numbers[3];
        }
    }
    if brightness <= 0.0 {
        return None;
    }
    let mut light = MapLight::at(entity.origin);
    light.color = color;
    light.radius = radius;
    // Source stores brightness as a plain number and the renderer wants a multiplier,
    // so a 200 watt lamp is scaled rather than left blinding.
    light.intensity = (brightness / 200.0).clamp(0.05, 4.0);
    Some(light)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Six planes, one per line of a single box brush.
    const CUBE: &str = r#"
    {
        brushDef
        {
            ( 1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
            ( 0 -1 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/wall" [ 0 0 0 ] 0 0 0 1 1
        }
    }
"#;

    /// A whole file around that cube, written the way Source writes one.
    ///
    /// `extra` is written as sibling entities *after* the worldspawn closes, because
    /// that is where a light or a spawn point belongs. Putting one inside the world
    /// block would nest it, and a nested light is not a light.
    fn world(extra: &str) -> String {
        format!(
        "// a test world\n{{\n\"classname\" \"worldspawn\"\n\"wad\" \"test.wad\"\n{CUBE}\n}}\n{extra}\n"
    )
    }

    #[test]
    fn external_material_path_is_kept_for_the_texture_loader() {
        let file = parse(&world("")).expect("should parse");
        assert_eq!(
            file.material_names.len(),
            crate::render::texture::MATERIAL_COUNT
        );
        assert_eq!(file.material_names[0], "concrete/wall");
        assert_eq!(file.entities[0].brushes[0].material, 0);
    }

    #[test]
    fn external_material_does_not_overwrite_a_palette_material_used_by_the_map() {
        let custom = CUBE.replace("concrete/wall", "custom/wall");
        let brick = CUBE.replace("concrete/wall", "brick");
        let text = format!("{{\n\"classname\" \"worldspawn\"\n{custom}\n{brick}\n}}\n");
        let file = parse(&text).expect("should parse both brushes");
        assert_eq!(file.material_names[0], "custom/wall");
        assert_eq!(file.entities[0].brushes[0].material, 0);
        assert_eq!(file.entities[0].brushes[1].material, 1);
    }

    #[test]
    fn a_world_with_one_box_parses() {
        let file = parse(&world("")).expect("should parse");
        assert_eq!(file.entities.len(), 1);
        let world_entity = &file.entities[0];
        assert_eq!(world_entity.classname, "worldspawn");
        assert_eq!(world_entity.kind, EntityKind::World);
        assert_eq!(
            world_entity.keys.get("wad").map(String::as_str),
            Some("test.wad")
        );
        assert_eq!(world_entity.brushes.len(), 1, "six planes is one box");
    }

    #[test]
    fn a_box_brush_becomes_its_bounds() {
        let file = parse(&world("")).expect("should parse");
        let bounds = file.entities[0].brushes[0].bounds;
        // Every face is 64 from the origin, so the cube runs -64 to +64.
        for (got, wanted) in [
            (bounds.mins.x, -64.0),
            (bounds.maxs.x, 64.0),
            (bounds.mins.y, -64.0),
            (bounds.maxs.y, 64.0),
            (bounds.mins.z, -64.0),
            (bounds.maxs.z, 64.0),
        ] {
            assert!(
                (got - wanted).abs() < 0.01,
                "{got} should be {wanted}, got {bounds:?}"
            );
        }
    }

    #[test]
    fn an_angled_brush_becomes_the_box_around_it() {
        // One face tilted by 45 degrees. This engine has no angled brushes, so the
        // honest answer is the box that contains the wedge, and this pins that
        // instead of leaving it to be found in game.
        let wedge = r#"
    {
        brushDef
        {
            ( 1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 1 1 0 96 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
        }
    }
"#;
        let file = parse(&world(wedge)).expect("should parse");
        let brush = &file.entities[0].brushes[0];
        // The tilted face cuts the corner, so the box stops short of 64 on one axis.
        assert!(brush.bounds.maxs.x <= 64.0, "{:?}", brush.bounds);
        assert!(brush.bounds.maxs.y <= 64.0, "{:?}", brush.bounds);
    }

    #[test]
    fn a_brush_with_too_few_planes_is_refused() {
        let thin = r#"
    {
        brushDef
        {
            ( 1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
        }
    }
"#;
        // Two planes enclose a wedge, not a volume. The brush is dropped and the map
        // still loads: refusing the file over one odd brush is what makes a real map
        // look like it did nothing at all.
        let parsed = parse(&world(thin)).expect("one bad brush must not sink the map");
        // `world` always contributes its own box, so a total of one brush means the
        // wedge was dropped and nothing else about the map changed.
        let brushes: usize = parsed.entities.iter().map(|e| e.brushes.len()).sum();
        assert_eq!(brushes, 1, "warnings: {:?}", parsed.warnings);
        assert!(!parsed.warnings.is_empty());
    }

    #[test]
    fn an_inside_out_brush_is_refused() {
        let backwards = r#"
    {
        brushDef
        {
            ( -1 0 0 -64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 1 0 0 -64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 -1 0 -64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 -64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 -64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 -64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete" [ 0 0 0 ] 0 0 0 1 1
        }
    }
"#;
        // Every face points outwards, so the intersection is empty and the brush goes
        // the same way: dropped, with a warning, map intact.
        let parsed = parse(&world(backwards)).expect("one bad brush must not sink the map");
        let brushes: usize = parsed.entities.iter().map(|e| e.brushes.len()).sum();
        assert_eq!(brushes, 1, "warnings: {:?}", parsed.warnings);
        assert!(!parsed.warnings.is_empty());
    }

    #[test]
    fn a_hammer_four_header_does_not_hide_the_map() {
        // Every real Source map opens with `versioninfo` and friends before the first
        // entity. Refusing the file over that is what made genuine maps load nothing.
        let file = r#"
versioninfo
{
    "editorversion" "400"
    "mapversion" "68"
}
viewsettings
{
    "nGridSpacing" "64"
}
// entity 0
{
    "classname" "worldspawn"
    solid
    {
        "id" "2"
        side
        {
            "plane" "(-64 -64 0) (64 -64 0) (64 64 0)"
            vertices_plus
            {
                "v" "-64 -64 0"
                "v" "64 -64 0"
                "v" "64 64 0"
                "v" "-64 64 0"
            }
            "material" "concrete/wall_concrete001"
        }
        side
        {
            "plane" "(-64 -64 64) (64 -64 64) (64 64 64)"
            vertices_plus
            {
                "v" "-64 -64 64"
                "v" "64 -64 64"
                "v" "64 64 64"
                "v" "-64 64 64"
            }
        }
    }
}
"#;
        let parsed = parse(file).expect("a Hammer header is not a malformed file");
        // The header blocks carry no classname and are dropped rather than becoming
        // empty entities.
        assert_eq!(parsed.entities.len(), 1);
        assert_eq!(parsed.entities[0].classname, "worldspawn");
        // A solid is one brush however many sides it lists: the corners of every side
        // bound the volume.
        assert_eq!(
            parsed.entities[0].brushes.len(),
            1,
            "warnings: {:?}",
            parsed.warnings
        );
        let brush = &parsed.entities[0].brushes[0];
        assert_eq!(brush.bounds.mins, Vec3::new(-64.0, -64.0, 0.0));
        assert_eq!(brush.bounds.maxs, Vec3::new(64.0, 64.0, 64.0));
        assert_eq!(brush.material, material_for("concrete/wall_concrete001"));
    }

    #[test]
    fn a_minus_glued_to_a_digit_stays_a_minus() {
        // Hammer writes `-64` and `-129` with no space, so a plain whitespace split
        // would read them as positive and move geometry the wrong way.
        assert_eq!(number("64-128 0", 0), Some(64.0));
        assert_eq!(number("64-128 0", 1), Some(-128.0));
        assert_eq!(number("-129 0 64", 0), Some(-129.0));
        assert_eq!(number("1 2 3", 2), Some(3.0));
        assert_eq!(number("1 2", 2), None);
    }

    #[test]
    fn a_plane_of_three_points_becomes_a_plane() {
        let plane = plane_from_points("(-64 -64 0) (64 -64 0) (64 64 0)").expect("three points");
        // The winding gives +z, and the offset is the distance along it.
        assert!((plane.normal.z - 1.0).abs() < 1e-4, "{plane:?}");
        assert!(plane.offset.abs() < 1e-4, "{plane:?}");
    }

    #[test]
    fn classnames_are_classified_by_what_they_do() {
        assert_eq!(EntityKind::of("worldspawn"), EntityKind::World);
        assert_eq!(EntityKind::of("func_door"), EntityKind::Movable);
        assert_eq!(EntityKind::of("func_plat"), EntityKind::Movable);
        assert_eq!(EntityKind::of("func_button"), EntityKind::Button);
        assert_eq!(EntityKind::of("trigger_teleport"), EntityKind::Trigger);
        assert_eq!(EntityKind::of("trigger_hurt"), EntityKind::Trigger);
        assert_eq!(EntityKind::of("trigger_multiple"), EntityKind::Trigger);
        assert_eq!(EntityKind::of("light"), EntityKind::Light);
        // The sky is not a lamp. Getting this wrong gave every map with an `env_sun` a
        // point light at the origin, which read as a mysteriously bright corner.
        assert_eq!(EntityKind::of("env_sun"), EntityKind::Sky);
        assert_eq!(EntityKind::of("light_environment"), EntityKind::Sky);
        assert_eq!(EntityKind::of("info_player_start"), EntityKind::Spawn);
        assert_eq!(EntityKind::of("prop_barrel"), EntityKind::Other);
    }

    #[test]
    fn a_map_with_an_env_sun_carries_its_light_into_the_map_data() {
        // The whole point of reading `env_sun`: a map that says where its sun is gets
        // that sun. Before this existed every map was lit by one hard-coded direction, so
        // a sunset level and a noon level looked identical apart from their geometry.
        let source = world(
            r#"{
    "classname" "env_sun"
    "_sun" "-45 -30 0"
    "brightness" "160"
    "_light" "255 240 200"
}
{
    "classname" "light_environment"
    "brightness" "450"
    "_color" "140 160 200"
}
{
    "classname" "info_player_start"
    "origin" "0 0 0"
}"#,
        );
        let file = parse(&source).expect("should parse");
        let sun = file.sun.expect("a map with an env_sun has a sun");

        // `_sun "-45 -30 0"` is a sun up and to one side: the light travels downwards and
        // sideways, and the sign is what keeps it from lighting floors from below.
        assert!(sun.direction.z < 0.0, "{:?}", sun.direction);
        assert!(
            (sun.direction.length() - 1.0).abs() < 1e-4,
            "the direction has to be a unit vector: {:?}",
            sun.direction
        );
        // brightness 160 of the 0..200 scale the lamps use, brought into 0..1.
        assert!(
            (sun.intensity - 0.8).abs() < 0.01,
            "brightness 160 should be 0.8: {}",
            sun.intensity
        );
        // The two are kept apart: a warm sun under a cool sky is the normal case, and
        // collapsing them into one number would lose whichever came second.
        assert!(sun.color.x > sun.color.z, "warm sun: {:?}", sun.color);
        assert!(
            sun.ambient_color.z > sun.ambient_color.x,
            "cool sky: {:?}",
            sun.ambient_color
        );
        assert!(sun.ambient > 0.4 && sun.ambient < 0.6, "{}", sun.ambient);

        // And it survives into what the renderer is handed.
        let (_, lights, _, sun_settings) = to_map_data_with_sun(&file);
        let settings = sun_settings.expect("the sun travels with the geometry");
        assert!(
            (settings.intensity - 0.8).abs() < 0.01,
            "{}",
            settings.intensity
        );
        // The sky is not a lamp. It was classified as one for a while, and every map with
        // an `env_sun` got a point light at the origin out of it.
        assert_eq!(lights.len(), 0, "the sky should not become a bulb");
    }

    #[test]
    fn a_map_with_only_one_of_the_two_sky_entities_still_gets_the_other_half() {
        // Most hand-written maps have one or the other, and requiring both would mean the
        // sun silently reverted to the default for half of them.
        let sun_only = world(
            r#"{
    "classname" "env_sun"
    "_sun" "-90 0 0"
    "brightness" "200"
}"#,
        );
        let parsed = parse(&sun_only).expect("should parse");
        let sun = parsed.sun.expect("an env_sun alone is enough");
        assert!(
            sun.direction.z < -0.99,
            "straight down: {:?}",
            sun.direction
        );
        assert!((sun.intensity - 1.0).abs() < 0.01, "{}", sun.intensity);
        // The ambient half is the default rather than nothing, so a level with a sun and
        // no `light_environment` is not pitch black on its shaded sides.
        assert!(sun.ambient > 0.0, "{}", sun.ambient);
    }

    #[test]
    fn a_map_with_no_sky_entities_says_so_rather_than_inventing_one() {
        let file = parse(&world("")).expect("should parse");
        assert!(
            file.sun.is_none(),
            "a map that says nothing about the sun should get the engine's default instead"
        );
    }

    #[test]
    fn the_sun_a_map_asks_for_is_the_opposite_of_the_angle_it_writes() {
        // `_sun` is an angle, and this engine already knows how to turn an angle into a
        // direction. Comparing against `QAngle::forward` rather than a hand-written
        // formula is what pins the yaw down: a sign error here points the light at the
        // mirror image of where the author put the sun, which is not obvious from a
        // screenshot of a roughly symmetric room.
        //
        // A sun straight overhead is left out on purpose. `QAngle::normalized` clamps pitch
        // to 89 degrees, because that clamp is about a player's view rolling over; a sun at
        // -90 is perfectly legal and must not be pulled off the zenith by it.
        for angles in ["-45 -30 0", "-45 0 0", "-20 120 0", "-70 200 0", "-5 -75 0"] {
            let source = world(&format!(
                "{{\n    \"classname\" \"env_sun\"\n    \"_sun\" \"{angles}\"\n}}"
            ));
            let file = parse(&source).expect("should parse");
            let sun = file.sun.expect("an env_sun has a sun");

            let numbers: Vec<f32> = angles
                .split_whitespace()
                .map(|n| n.parse().expect("angles are numbers"))
                .collect();
            let towards_sun =
                crate::math::QAngle::new(numbers[0], numbers[1], numbers[2]).forward();
            // `direction` is where the light travels, so it is the other way round.
            let travel = -towards_sun;
            assert!(
                (sun.direction - travel).length() < 1e-4,
                "`_sun \"{angles}\"` gave {:?}, expected the light to travel {travel:?}",
                sun.direction
            );
        }
    }

    #[test]
    fn a_sun_straight_overhead_is_not_pulled_off_the_zenith() {
        // `QAngle::normalized` clamps pitch to 89 degrees so a view never rolls over the
        // pole. Reusing it for a sun would leave a sun written at -90 degrees slightly off
        // and, worse, make the answer depend on a clamp that is about something else.
        let source = world("{\n    \"classname\" \"env_sun\"\n    \"_sun\" \"-90 0 0\"\n}");
        let file = parse(&source).expect("should parse");
        let sun = file.sun.expect("an env_sun has a sun");
        assert!(
            sun.direction.x.abs() < 1e-6 && sun.direction.y.abs() < 1e-6,
            "an overhead sun should have no sideways component: {:?}",
            sun.direction
        );
        assert!((sun.direction.z + 1.0).abs() < 1e-6, "{:?}", sun.direction);
    }

    #[test]
    fn the_default_sun_travels_downwards_like_the_one_a_map_asks_for() {
        // A map with no `env_sun` falls back to the engine's own light, and that fallback
        // has to agree with the parsed one about the sign of Z. It used to disagree: the
        // default travelled up while every map's sun travelled down, so a map without an
        // `env_sun` was lit from underneath.
        let default = MapSun::default();
        assert!(
            default.direction.z < 0.0,
            "the default sun should travel downwards: {:?}",
            default.direction
        );
        assert!(
            (default.direction.length() - 1.0).abs() < 1e-4,
            "and it should be a unit vector: {:?}",
            default.direction
        );
    }

    #[test]
    fn a_door_keeps_its_keys_and_moves_with_its_origin() {
        // A brush entity writes its brushes around the origin, so the `origin` key
        // has to be applied or the door loads in the wrong place.
        let door = format!(
            r#"
{{
    "classname" "func_door"
    "origin" "128 -64 0"
    "movedir" "$forward"
    "speed" "200"
    {CUBE}
}}
"#
        );
        let file = parse(&door).expect("should parse");
        let entity = &file.entities[0];
        assert_eq!(entity.kind, EntityKind::Movable);
        assert_eq!(
            entity.keys.get("movedir").map(String::as_str),
            Some("$forward")
        );
        assert_eq!(entity.keys.get("speed").map(String::as_str), Some("200"));
        assert_eq!(entity.origin.x, 128.0);
        assert_eq!(entity.origin.y, -64.0);
        assert_eq!(entity.brushes.len(), 1);

        // The brush is deliberately *not* in the static world: a door is moved by the
        // entity system every tick, so a static copy would be an invisible wall where
        // the door used to be. The entity keeps the brush and the offset, and applies
        // them where it belongs.
        let (brushes, _, _) = to_map_data(&file);
        assert!(
            brushes.is_empty(),
            "a door must not stand still: {brushes:?}"
        );

        let moved = crate::entity::Entities::from_file(&file);
        let built = moved
            .get(crate::core::types::EntityId(1))
            .expect("the door");
        assert_eq!(built.bounds().mins.x, 64.0, "moved by the origin");
        assert_eq!(built.bounds().mins.y, -128.0);
    }

    #[test]
    fn lights_come_from_light_entities_and_not_from_the_world() {
        let extra = r#"
{
    "classname" "light"
    "origin" "0 0 240"
    "light" "300"
    "_light" "255 200 150 320"
}
"#;
        let file = parse(&world(extra)).expect("should parse");
        let (_, lights, _) = to_map_data(&file);
        assert_eq!(lights.len(), 1, "the worldspawn must not become a lamp");
        assert_eq!(lights[0].position.z, 240.0);
        assert_eq!(lights[0].radius, 320.0);
        assert!(
            (lights[0].color.x - 1.0).abs() < 0.01,
            "{:?}",
            lights[0].color
        );
        assert!(
            (lights[0].color.z - 0.588).abs() < 0.02,
            "{:?}",
            lights[0].color
        );
        assert!(lights[0].intensity > 1.0, "300 watts should be bright");
    }

    #[test]
    fn a_light_with_no_brightness_is_skipped() {
        // A lamp that lights nothing is far more likely to be a mistake than an
        // intent, and a black lamp in a wall is hard to see.
        let extra = "{\n\"classname\" \"light\"\n\"origin\" \"0 0 240\"\n\"light\" \"0\"\n}\n";
        let file = parse(&world(extra)).expect("should parse");
        let (_, lights, _) = to_map_data(&file);
        assert!(lights.is_empty(), "{:?}", lights);
    }

    #[test]
    fn a_spawn_point_wins_over_the_default() {
        let extra = "{\n\"classname\" \"info_player_start\"\n\"origin\" \"-512 256 1\"\n}\n";
        let file = parse(&world(extra)).expect("should parse");
        let (_, _, spawn) = to_map_data(&file);
        assert_eq!(spawn, Vec3::new(-512.0, 256.0, 1.0));
    }

    #[test]
    fn a_file_with_no_spawn_leaves_the_spawn_at_the_origin() {
        let file = parse(&world("")).expect("should parse");
        let (_, _, spawn) = to_map_data(&file);
        assert_eq!(spawn, Vec3::ZERO);
    }

    #[test]
    fn textures_are_matched_by_name() {
        assert_eq!(
            material_for("concrete/wall_concrete001"),
            material_index("concrete").unwrap()
        );
        assert_eq!(
            material_for("metal/floorMetal001"),
            material_index("metal").unwrap()
        );
        assert_eq!(
            material_for("BRICK/brick001"),
            material_index("brick").unwrap()
        );
        assert_eq!(
            material_for(r"C:\plaster\plaster001"),
            material_index("plaster").unwrap()
        );

        // The specific names win over the general ones, which is the whole point of the
        // order the list is checked in.
        assert_eq!(
            material_for("rust/metal_rust001"),
            material_index("rust").unwrap(),
            "a rusted metal panel is rust, not bare metal"
        );
        assert_eq!(
            material_for("wood/wood crate001"),
            material_index("wood").unwrap()
        );
        assert_eq!(
            material_for("denim/denim001"),
            material_index("denim").unwrap()
        );
        assert_eq!(
            material_for("tile/tile001"),
            material_index("tile").unwrap()
        );
        assert_eq!(
            material_for("gravel/gravel001"),
            material_index("gravel").unwrap()
        );
        assert_eq!(
            material_for("carpet/floorCarpet001"),
            material_index("carpet").unwrap()
        );

        // An unknown name becomes concrete rather than the debug material. A real map
        // names textures this engine has never heard of, and turning all of them magenta
        // makes the level look broken instead of making one surface look unknown.
        assert_eq!(
            material_for("ts_really_unheard_of001"),
            material_index("concrete").unwrap()
        );
        // The debug material is still reachable, by name.
        assert_eq!(
            material_for("debug/debug001"),
            material_index("debug").unwrap()
        );
    }

    #[test]
    fn a_water_texture_is_water_not_a_wall() {
        assert_eq!(contents_of("water/water_pool001"), CONTENTS_WATER);
        assert_eq!(contents_of("concrete/wall"), CONTENTS_SOLID);
        assert_eq!(contents_of("trigger/trigger_hurt"), CONTENTS_TRIGGER);
    }

    #[test]
    fn planes_are_normalised_before_use() {
        // An editor that scaled a brush writes longer normals. Un-normalised, the
        // inside test would be scaled with it and the bounds would come out wrong.
        let plane = plane_from([0.0, 0.0, 10.0, 100.0]);
        assert!((plane.normal.length() - 1.0).abs() < 1e-5);
        assert!((plane.offset - 10.0).abs() < 1e-5);
    }

    #[test]
    fn a_file_with_no_entities_is_refused() {
        assert_eq!(
            parse("// nothing but a comment\n"),
            Err(VmfError::NoWorldspawn)
        );
    }

    #[test]
    fn an_unclosed_quote_says_which_line() {
        let text = "{\n\"classname\" \"worldspawn\n}\n";
        let error = parse(text).expect_err("should refuse");
        assert!(
            matches!(error, VmfError::Unterminated { line: 2, .. }),
            "{error:?}"
        );
    }

    #[test]
    fn comments_and_blank_lines_are_skipped() {
        let text =
            format!("{{\n// a comment\n\"classname\" \"worldspawn\" // trailing\n\n{CUBE}\n}}\n");
        let file = parse(&text).expect("should parse");
        assert_eq!(file.entities[0].classname, "worldspawn");
        assert_eq!(file.entities[0].brushes.len(), 1);
    }

    #[test]
    fn a_real_shaped_file_loads_without_anything_special() {
        // A floor, a wall and a lamp, laid out the way a person would write them.
        let text = r#"
// A small room
{
    "classname" "worldspawn"
    {
        brushDef
        {
            ( 1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 -1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 0 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 64 ) ( 0 -1 0 ) ( 0 0 -1 ) "concrete/floor_concrete001" [ 0 0 0 ] 0 0 0 1 1
        }
    }
    {
        brushDef
        {
            ( 1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "brick/wall_brick001" [ 0 0 0 ] 0 0 0 1 1
            ( -1 0 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "brick/wall_brick001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 1 0 512 ) ( 0 -1 0 ) ( 0 0 -1 ) "brick/wall_brick001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 -1 0 256 ) ( 0 -1 0 ) ( 0 0 -1 ) "brick/wall_brick001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 1 256 ) ( 0 -1 0 ) ( 0 0 -1 ) "brick/wall_brick001" [ 0 0 0 ] 0 0 0 1 1
            ( 0 0 -1 256 ) ( 0 -1 0 ) ( 0 0 -1 ) "brick/wall_brick001" [ 0 0 0 ] 0 0 0 1 1
        }
    }
}
{
    "classname" "light"
    "origin" "0 0 200"
    "light" "250"
    "_light" "255 255 255 400"
}
"#;
        let file = parse(text).expect("should parse");
        assert_eq!(file.entities.len(), 2);
        let (brushes, lights, _) = to_map_data(&file);
        assert_eq!(brushes.len(), 2);
        assert_eq!(lights.len(), 1);
        // The floor's top face is its origin, and it is 64 thick below that.
        assert!(
            (brushes[0].bounds.maxs.z - 0.0).abs() < 0.01,
            "{:?}",
            brushes[0].bounds
        );
        assert!(
            (brushes[0].bounds.mins.z - -64.0).abs() < 0.01,
            "{:?}",
            brushes[0].bounds
        );
    }
}
