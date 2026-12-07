//! The map editor's decisions, without a window.
//!
//! Everything here is about *what* to do - which brush goes where, what a save
//! contains, what the crosshair is on - and nothing about how it is drawn. The binary
//! in `src/bin/map_editor.rs` owns the window, the input and the drawing, and calls in
//! here.
//!
//! It is split this way for a reason that is not tidiness: an editor whose logic lives
//! in an event loop can only be tested by a person with a mouse. Every rule below -
//! a brush lands against the face it was placed on, a grab keeps hold of the same brush,
//! a save round-trips - is the kind of thing that is easy to get subtly wrong and
//! impossible to notice until a map has been ruined.

use crate::math::{Aabb, QAngle, Vec3};
use crate::physics::brush::Brush;
use crate::physics::collision::CollisionWorld;
use crate::physics::map::{self, MapData, MapLight, MATERIAL_NAMES};
use crate::physics::trace::Hull;

/// How far the camera moves a second at walking speed.
pub const FLY_SPEED: f32 = 480.0;

/// How much holding the speed key multiplies it by.
pub const FAST_MULTIPLIER: f32 = 4.0;

/// How far ahead a brush is placed when the crosshair is over nothing.
pub const EMPTY_PLACE_DISTANCE: f32 = 320.0;

/// The smallest and largest half-extent a brush may have, in units.
pub const MIN_BRUSH_HALF: f32 = 4.0;
pub const MAX_BRUSH_HALF: f32 = 512.0;

/// How much one press of the resize keys changes the brush.
pub const SIZE_STEP: f32 = 16.0;

/// Grid spacing, in units.
pub const GRID: f32 = 128.0;

/// How far the grid is drawn either side of the origin.
pub const GRID_EXTENT: i32 = 12;

/// What a click does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Look around and fly.
    Fly,
    /// Place brushes.
    Place,
    /// Move the brush under the crosshair.
    Grab,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Fly => "fly",
            Tool::Place => "place",
            Tool::Grab => "grab",
        }
    }

    /// The next tool in the cycle.
    pub fn next(self) -> Tool {
        match self {
            Tool::Fly => Tool::Place,
            Tool::Place => Tool::Grab,
            Tool::Grab => Tool::Fly,
        }
    }

    /// Whether a click in this mode changes the map.
    pub fn edits(self) -> bool {
        matches!(self, Tool::Place | Tool::Grab)
    }
}

/// What happened, for the status bar and the log.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub message: String,
    /// False when nothing changed, so the caller does not mark the map dirty for a
    /// click that did nothing.
    pub changed: bool,
}

/// A message can be turned into a report that changes nothing, for the cases where
/// something went wrong rather than something being edited.
impl From<String> for Report {
    fn from(message: String) -> Report {
        Report::said(message)
    }
}

impl From<&str> for Report {
    fn from(message: &str) -> Report {
        Report::said(message.to_string())
    }
}

impl Report {
    fn said(message: impl Into<String>) -> Report {
        Report {
            message: message.into(),
            changed: false,
        }
    }

    fn did(message: impl Into<String>) -> Report {
        Report {
            message: message.into(),
            changed: true,
        }
    }
}

/// Everything the editor is holding.
pub struct Editor {
    data: MapData,
    name: String,
    eye: Vec3,
    angles: QAngle,
    half: Vec3,
    material: u16,
    tool: Tool,
    grabbed: Option<usize>,
    collision: CollisionWorld,
    dirty: bool,
}

impl Editor {
    /// A new, empty map called `name`.
    pub fn new(name: &str) -> Editor {
        let mut editor = Editor {
            data: MapData::empty(),
            name: name.to_string(),
            // Started above the origin rather than inside it, so the first click does
            // not land inside the floor.
            eye: Vec3::new(0.0, 0.0, 192.0),
            angles: QAngle::ZERO,
            half: Vec3::splat(64.0),
            material: 0,
            tool: Tool::Place,
            grabbed: None,
            collision: CollisionWorld::new(),
            dirty: false,
        };
        editor.rebuild();
        editor
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn set_name(&mut self, name: &str) {
        self.name = name.to_string();
    }

    pub fn data(&self) -> &MapData {
        &self.data
    }

    pub fn brushes(&self) -> &[Brush] {
        &self.data.brushes
    }

    pub fn lights(&self) -> &[MapLight] {
        &self.data.lights
    }

    pub fn spawn(&self) -> Vec3 {
        self.data.spawn
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn tool(&self) -> Tool {
        self.tool
    }

    pub fn half(&self) -> Vec3 {
        self.half
    }

    pub fn material(&self) -> u16 {
        self.material
    }

    pub fn material_name(&self) -> &'static str {
        MATERIAL_NAMES
            .get(self.material as usize)
            .copied()
            .unwrap_or("?")
    }

    pub fn eye(&self) -> Vec3 {
        self.eye
    }

    pub fn angles(&self) -> QAngle {
        self.angles
    }

/// Rebuild the collision world, which is what the crosshair picks against.
    ///
    /// Every time a brush moves rather than once on load: a stale world picks the brush
    /// that used to be there, which is how a brush ends up being moved twice.
    ///
    /// The brushes handed to it are stamped with their index as an entity id. A trace can
    /// only report *which* brush it hit through that field, and a brush without one is
    /// invisible to the crosshair - which is why picking, grabbing and deleting all
    /// quietly did nothing. The stamp is only on the copy: the map itself keeps the ids
    /// it was saved with, so a saved file is not littered with indices.
    fn rebuild(&mut self) {
        let mut brushes = self.data.brushes.clone();
        for (index, brush) in brushes.iter_mut().enumerate() {
            brush.entity = Some(index as u16);
        }
        self.collision.set_brushes(brushes);
    }

/// Take a map that has already been read.
    ///
    /// Separate from [`Self::load_text`] because the binary has two formats to read and
    /// they go through different parsers before arriving here. Whatever the source, the
    /// editor ends up holding the same thing afterwards.
    pub fn load_map(&mut self, data: MapData, name: &str) -> Report {
        let brushes = data.brushes.len();
        let lamps = data.lights.len();
        self.data = data;
        self.name = name.to_string();
        self.grabbed = None;
        self.dirty = false;
        self.rebuild();
        self.eye = Vec3::new(0.0, 0.0, self.height_estimate() + 256.0);
        Report::said(format!("opened {name}: {brushes} brushes, {lamps} lamps"))
    }

    /// Read a map. Returns a report rather than panicking, because a map with a typo in
    /// it is the normal case and not a reason to lose the one already open.
    pub fn load_text(&mut self, text: &str, name: &str) -> Report {
        match map::parse(text) {
            Ok(data) => {
                self.data = data;
                self.name = name.to_string();
                self.grabbed = None;
                self.dirty = false;
                self.rebuild();
                // Put the camera above the middle of the map rather than wherever it
                // was, so opening a level does not start the camera inside a wall.
                self.eye = Vec3::new(0.0, 0.0, self.height_estimate() + 256.0);
                Report::said(format!(
                    "opened {name}: {} brushes, {} lamps",
                    self.data.brushes.len(),
                    self.data.lights.len()
                ))
            }
            Err(error) => Report::said(format!("{name}: {error}")),
        }
    }

/// A height to put the camera at, from the middle of whatever is there.
    fn height_estimate(&self) -> f32 {
        // Folded rather than `Iterator::min`, which needs the element type to be
        // ordered and a float is not.
        self.data
            .brushes
            .iter()
            .map(|b| b.bounds.mins.z)
            .fold(None, |lowest: Option<f32>, z| {
                Some(lowest.map_or(z, |low| low.min(z)))
            })
            .unwrap_or(0.0)
    }

    /// The map as text, ready to be written out.
    pub fn save_text(&self) -> String {
        map::write(&self.data, &[])
    }

    /// Mark a save as done.
    pub fn mark_saved(&mut self) {
        self.dirty = false;
    }

    pub fn set_tool(&mut self, tool: Tool) {
        self.tool = tool;
        self.grabbed = None;
    }

    /// Cycle to the next tool.
    pub fn cycle_tool(&mut self) {
        let next = self.tool.next();
        self.set_tool(next);
    }

    /// Pick a material by name, ignoring one the palette does not have.
    pub fn set_material(&mut self, index: u16) -> Report {
        if (index as usize) >= MATERIAL_NAMES.len() {
            return Report::said(format!(
                "there are only {} materials",
                MATERIAL_NAMES.len()
            ));
        }
        self.material = index;
        Report::said(format!("material: {}", MATERIAL_NAMES[index as usize]))
    }

    /// Step to the next material, wrapping at the end of the palette.
    ///
    /// The digit keys only reach the first nine, and the palette is longer than that now,
    /// so without this the last materials were unreachable from the keyboard. Wrapping
    /// rather than clamping is what makes a held-down key visit every one of them.
    pub fn cycle_material(&mut self) -> Report {
        let next = (self.material as usize + 1) % MATERIAL_NAMES.len();
        self.set_material(next as u16)
    }


    /// Grow or shrink the brush about to be placed.
    pub fn resize(&mut self, smaller: bool) -> Report {
        let step = if smaller { -SIZE_STEP } else { SIZE_STEP };
        let mut halves = self.half.to_array();
        for axis in halves.iter_mut() {
            *axis = (*axis + step).clamp(MIN_BRUSH_HALF, MAX_BRUSH_HALF);
        }
        self.half = Vec3::from(halves);
        Report::said(format!("brush half-extent {}", self.half))
    }

    /// The direction the camera is looking along.
    pub fn forward(&self) -> Vec3 {
        let (yaw, pitch) = (self.angles.yaw.to_radians(), self.angles.pitch.to_radians());
        let flat = pitch.cos();
        Vec3::new(yaw.cos() * flat, yaw.sin() * flat, -pitch.sin())
    }

    /// The direction the camera's right hand points.
    pub fn right(&self) -> Vec3 {
        let yaw = self.angles.yaw.to_radians();
        Vec3::new(-yaw.sin(), yaw.cos(), 0.0)
    }

pub fn set_view(&mut self, eye: Vec3, angles: QAngle) {
        self.eye = eye;
        self.angles = angles;
    }

    /// Point the camera, without moving it.
    pub fn set_angles(&mut self, angles: QAngle) {
        self.angles = angles;
    }

    /// Where the camera is looking from, moved by the last [`Self::fly`].
    pub fn camera_eye(&self) -> Vec3 {
        self.eye
    }

    /// Move the camera. `direction` is the caller's accumulated input.
    ///
    /// Normalised before it is applied, so holding two ways at once is not faster than
    /// holding one. An editor that speeds up diagonally cannot line anything up.
    pub fn fly(&mut self, direction: Vec3, speed: f32, dt: f32) {
        if self.tool == Tool::Grab {
            return;
        }
        let length = direction.length();
        if length < 1e-4 {
            return;
        }
        self.eye += (direction / length) * speed.clamp(1.0, FLY_SPEED * FAST_MULTIPLIER) * dt;
    }

/// Where the crosshair is pointing, and which brush it is on.
    ///
    /// `None` for nothing; the brush index is `None` for geometry that is not one of
    /// the map's brushes. The index comes straight off the entity id, which
    /// [`Self::rebuild`] made equal to the brush's position in the list - searching the
    /// list for a matching stamp instead would be comparing against copies that do not
    /// carry one.
    pub fn pick(&self) -> Option<Pick> {
        let trace = self.collision.trace_line(self.eye, self.eye + self.forward() * 8192.0);
        // A trace that starts inside something is no use here: it stops at the origin
        // and reports the far end of the ray, so a brush placed off it would land
        // thousands of units away. Standing against a surface is enough to trigger it.
        if !trace.hit() || trace.startsolid {
            return None;
        }
        let brush = trace
            .entity
            .map(|id| id.0 as usize)
            .filter(|index| *index < self.data.brushes.len());
        Some(Pick {
            point: trace.endpos,
            normal: trace.plane.normal,
            brush,
        })
    }

/// How far the brush reaches from its centre along `normal`.
    ///
    /// The support of the box on that direction, which is how far it sticks out on that
    /// side. Using the length of the half-extent vector instead puts a cube out by its
    /// diagonal - 110 units for a 64 unit cube - so every brush would land with a gap
    /// under it that is invisible until two walls fail to meet.
    fn support(&self, normal: Vec3) -> f32 {
        let h = self.half.to_array();
        let n = normal.to_array();
        (0..3).map(|axis| h[axis] * n[axis].abs()).sum()
    }

    /// Where a new brush would sit.
    ///
    /// Against the face under the crosshair rather than overlapping it: an editor that
    /// drops brushes inside each other produces geometry that cannot be picked apart
    /// afterwards, which is the one mistake that ruins a level.
    pub fn placement_point(&self) -> Vec3 {
        match self.pick() {
            Some(hit) => hit.point + hit.normal * self.support(hit.normal),
            None => self.eye + self.forward() * EMPTY_PLACE_DISTANCE,
        }
    }

    /// Put a brush down.
    pub fn place(&mut self) -> Report {
        if !self.tool.edits() {
            return Report::said(format!("{} tool, nothing placed", self.tool.name()));
        }
        let centre = self.placement_point();
        let bounds = Aabb::new(centre - self.half, centre + self.half);
        if !bounds.is_valid() {
            return Report::said("that spot has no room for a brush");
        }
        let material = self.material;
        self.data.brushes.push(Brush::solid(bounds, material));
        self.dirty = true;
        self.rebuild();
        Report::did(format!(
            "placed {}, {} brush(es) total",
            MATERIAL_NAMES[material as usize],
            self.data.brushes.len()
        ))
    }

    /// Remove the brush under the crosshair.
    pub fn delete_under_crosshair(&mut self) -> Report {
        if !self.tool.edits() {
            return Report::said(format!("{} tool, nothing deleted", self.tool.name()));
        }
        let Some(hit) = self.pick() else {
            return Report::said("nothing under the crosshair");
        };
        let Some(index) = hit.brush else {
            return Report::said("that surface is not a brush you placed");
        };
        let removed = self.data.brushes.remove(index);
        // The grab index is a position in a list that has just shifted, so it is
        // dropped rather than nudged: keeping it would move whichever brush slid into
        // that slot on the next drag.
        self.grabbed = None;
        self.dirty = true;
        self.rebuild();
        Report::did(format!(
            "deleted {}, {} left",
            MATERIAL_NAMES
                .get(removed.material as usize)
                .copied()
                .unwrap_or("?"),
            self.data.brushes.len()
        ))
    }

    /// Start or continue dragging the brush under the crosshair.
    ///
    /// `delta` is how far the mouse moved this frame, in degrees of yaw and pitch. It
    /// is passed in rather than worked out from the angles because the caller has
    /// already applied them: comparing against the current angles would always give
    /// zero.
    ///
    /// Holds on to the brush it first picked rather than re-picking every frame: after
    /// the first movement the brush that has moved is no longer the one under the
    /// crosshair, so re-picking drags a different one each time.
    pub fn grab(&mut self, delta: (f32, f32)) -> Report {
        if self.tool != Tool::Grab {
            self.grabbed = None;
            return Report::said("not grabbing");
        }
        let (dx, dy) = delta;
        if dx.abs() < 1e-6 && dy.abs() < 1e-6 {
            return Report::said("");
        }

        let index = match self.grabbed {
            Some(index) => index,
            None => match self.pick() {
                Some(hit) => match hit.brush {
                    Some(index) if index < self.data.brushes.len() => {
                        self.grabbed = Some(index);
                        index
                    }
                    _ => return Report::said("nothing to grab"),
                },
                None => return Report::said("nothing to grab"),
            },
        };

        // A degree of turn is a fraction of the world at this distance, so grabbing
        // feels the same whether the brush is across the room or underfoot.
        let distance = self
            .pick()
            .map(|hit| (hit.point - self.eye).length())
            .unwrap_or(256.0);
        let scale = distance / 400.0;
        let horizontal = self.forward().reject_from(Vec3::new(0.0, 0.0, 1.0));
        let motion = self.right() * (dx * scale) - horizontal * (dy * scale);
        if let Some(brush) = self.data.brushes.get_mut(index) {
            brush.bounds = Aabb::new(brush.bounds.mins + motion, brush.bounds.maxs + motion);
        }
        self.dirty = true;
        self.rebuild();
        Report::did(format!("moved brush to {:?}", self.data.brushes[index].bounds.mins))
    }

    /// Put the spawn where the crosshair is pointing.
    pub fn place_spawn(&mut self) -> Report {
        let point = self.placement_point();
        self.data.spawn = point;
        self.dirty = true;
        Report::did(format!("spawn at {point:?}"))
    }

    /// Put a lamp where the crosshair is pointing.
    pub fn place_light(&mut self) -> Report {
        let position = self.placement_point();
        self.data.lights.push(MapLight {
            position,
            color: Vec3::ONE,
            radius: 512.0,
            intensity: 2.0,
        });
        self.dirty = true;
        Report::did(format!(
            "lamp at {position:?}, {} total",
            self.data.lights.len()
        ))
    }

    /// Whether the spawn has something to stand on.
    ///
    /// The engine falls forever otherwise, and a level whose player arrives in the void
    /// looks like a broken map rather than like a bad spawn point.
pub fn spawn_has_ground(&self) -> bool {
        self.collision.spawn_has_ground(self.data.spawn, Hull::player_stand())
    }

    /// One line for the status bar.
    pub fn status(&self) -> String {
        format!(
            "{} | {} | {} | half {} | spawn {:?} | {} brush(es), {} lamp(s) | {}",
            self.name,
            self.tool.name(),
            self.material_name(),
            self.half,
            self.data.spawn,
            self.data.brushes.len(),
            self.data.lights.len(),
            if self.dirty { "*unsaved" } else { "saved" },
        )
    }

    /// The lines printed by the help key.
    pub fn help() -> &'static [&'static str; 13] {
        &[
            "W A S D  fly            Q E  down / up",
            "shift  fast             ctrl  slow",
            "right mouse drag  look",
            "left mouse  place a brush on what the crosshair is on",
            "ctrl + left mouse  delete the brush under the crosshair",
            "1 .. 9  first materials  M  next material (cycles all)",
            "Z X  brush smaller / bigger     space  cycle tool",
            "P  put the spawn here  L  put a lamp here",
            "ctrl + S  save (and compile)   O  open another map",
            "F1  this list           F2  quit",
            "",
            "A brush is placed against the face under the crosshair, so it never lands",
            "inside another one. With nothing there it goes 320 units ahead.",
        ]
    }
}

/// What the crosshair is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pick {
    /// Where the ray stopped.
    pub point: Vec3,
    /// Which way that surface faces.
    pub normal: Vec3,
    /// Which brush it belongs to, if it is one the editor placed.
    pub brush: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An editor looking at a floor from above, which is how it is used.
    fn over_a_floor() -> Editor {
        let mut editor = Editor::new("test");
        editor.set_view(Vec3::new(0.0, 0.0, 256.0), QAngle::ZERO);
        // A floor from -64 to 0, so the camera is well above it looking down -X.
        editor.data.brushes.push(Brush::solid(
            Aabb::new(Vec3::new(-512.0, -512.0, -64.0), Vec3::new(512.0, 512.0, 0.0)),
            0,
        ));
        editor.rebuild();
        editor
    }

    #[test]
    fn a_brush_lands_against_the_face_under_the_crosshair() {
        let mut editor = over_a_floor();
        editor.set_tool(Tool::Place);
        editor.angles = QAngle::new(0.0, 0.0, 0.0); // looking at nothing
        editor.set_view(Vec3::new(0.0, 0.0, 256.0), QAngle::new(0.0, 0.0, 0.0));
        // Look down instead, so the crosshair is on the floor.
        editor.set_view(
            Vec3::new(0.0, 0.0, 256.0),
            QAngle::new(90.0, 0.0, 0.0),
        );

        let before = editor.brushes().len();
        let report = editor.place();
        assert!(report.changed, "{report:?}");
        assert_eq!(editor.brushes().len(), before + 1);

// The new brush must sit on top of the floor, not inside it.
        let placed = editor.brushes().last().expect("a brush was placed");
        assert!(
            placed.bounds.mins.z >= 0.0,
            "placed into the floor at {:?}",
            placed.bounds
        );
        // Sitting *on* it, not floating above it: a gap here is the bug a player sees
        // as a brush hovering, and it only shows up at a distance.
        assert!(
            (placed.bounds.mins.z - 0.0).abs() < 1.0,
            "the brush is not touching the floor: {:?}",
            placed.bounds
        );
        // Its centre has to be a full half-extent above the floor, which is the
        // opposite of the diagonal it used to use.
        assert!(
            (placed.bounds.center().z - 64.0).abs() < 1.0,
            "expected a 64 unit half-extent above the floor, got {:?}",
            placed.bounds.center()
        );
    }

    #[test]
    fn a_brush_never_lands_inside_the_one_it_was_placed_against() {
        // The failure this guards against is a second brush dropped into the first,
        // which then cannot be picked apart at all.
        let mut editor = over_a_floor();
        editor.set_tool(Tool::Place);
        editor.set_view(
            Vec3::new(0.0, 0.0, 256.0),
            QAngle::new(90.0, 0.0, 0.0),
        );
for _ in 0..4 {
            // Lifted before each placement, because stacking a brush under the camera
            // leaves the camera touching the one just placed, and a trace from inside
            // something cannot say what it hit.
            let eye = Vec3::new(0.0, 0.0, editor.placement_point().z + 320.0);
            editor.set_view(eye, QAngle::new(90.0, 0.0, 0.0));
            editor.place();
        }
        // Each brush should overlap only the floor, not its neighbours.
        let brushes = editor.brushes();
        for (index, a) in brushes.iter().enumerate() {
            for b in brushes.iter().skip(index + 1) {
                let overlap = a.bounds.mins.max(b.bounds.mins).x < a.bounds.maxs.min(b.bounds.maxs).x
                    && a.bounds.mins.max(b.bounds.mins).y < a.bounds.maxs.min(b.bounds.maxs).y
                    && a.bounds.mins.max(b.bounds.mins).z < a.bounds.maxs.min(b.bounds.maxs).z;
                assert!(!overlap, "two placed brushes overlap: {a:?} and {b:?}");
            }
        }
    }

    #[test]
    fn placing_with_nothing_under_the_crosshair_goes_a_fixed_distance_ahead() {
        let mut editor = Editor::new("test");
        editor.set_tool(Tool::Place);
        editor.set_view(Vec3::new(0.0, 0.0, 0.0), QAngle::ZERO);
        assert!(editor.pick().is_none(), "there is nothing to hit");
        let point = editor.placement_point();
        assert!(
            (point - Vec3::new(EMPTY_PLACE_DISTANCE, 0.0, 0.0)).length() < 1.0,
            "expected it straight ahead, got {point:?}"
        );
    }

    #[test]
    fn the_fly_tool_places_nothing() {
        // Otherwise a click while flying fills a level with brushes nobody asked for.
        let mut editor = over_a_floor();
        editor.set_tool(Tool::Fly);
        let before = editor.brushes().len();
        let report = editor.place();
        assert!(!report.changed);
        assert_eq!(editor.brushes().len(), before);
    }

    #[test]
    fn deleting_under_nothing_changes_nothing() {
        let mut editor = Editor::new("test");
        editor.set_tool(Tool::Place);
        editor.set_view(Vec3::ZERO, QAngle::ZERO);
        let report = editor.delete_under_crosshair();
        assert!(!report.changed, "{report:?}");
        assert!(!editor.is_dirty());
    }

    #[test]
    fn a_saved_map_reads_back_the_same() {
        // The whole point of a `.map` being text: an editor that changes a level on
        // every save makes it impossible to see what it did, or to undo it.
        let mut editor = over_a_floor();
        editor.set_tool(Tool::Place);
        editor.set_view(Vec3::new(0.0, 0.0, 256.0), QAngle::new(90.0, 0.0, 0.0));
        editor.place();
        editor.place_light();
        editor.place_spawn();

        let written = editor.save_text();
        let mut reloaded = Editor::new("test");
        let report = reloaded.load_text(&written, "test");
        assert!(!report.changed, "{report:?}");
        assert_eq!(reloaded.brushes().len(), editor.brushes().len());
        assert_eq!(reloaded.lights().len(), editor.lights().len());
        assert!((reloaded.spawn() - editor.spawn()).length() < 0.01,
            "the spawn moved: {:?} against {:?}",
            reloaded.spawn(),
            editor.spawn());
for (a, b) in editor.brushes().iter().zip(reloaded.brushes().iter()) {
            // The file holds three decimals, so a coordinate saved and read back can
            // differ in the last bit. Anything that moved further than that would mean
            // the writer is losing real precision.
            assert!(
                (a.bounds.mins - b.bounds.mins).length() < 0.01,
                "mins moved: {:?} against {:?}",
                a.bounds.mins,
                b.bounds.mins
            );
            assert!(
                (a.bounds.maxs - b.bounds.maxs).length() < 0.01,
                "maxs moved: {:?} against {:?}",
                a.bounds.maxs,
                b.bounds.maxs
            );
            assert_eq!(a.material, b.material);
        }
        assert!(!reloaded.is_dirty(), "a freshly opened map is not unsaved");
    }

    #[test]
    fn a_broken_map_does_not_destroy_the_one_already_open() {
        // A typo while opening is the normal case, not a reason to lose the work.
        let mut editor = over_a_floor();
        editor.set_tool(Tool::Place);
        editor.set_view(Vec3::new(0.0, 0.0, 256.0), QAngle::new(90.0, 0.0, 0.0));
        editor.place();
        let before = editor.brushes().len();

        let report = editor.load_text("this is not a map", "broken");
        assert!(!report.changed);
        assert_eq!(
            editor.brushes().len(),
            before,
            "the open map was replaced by a broken one"
        );
    }

    #[test]
    fn a_brush_cannot_be_shrunk_past_nothing_or_grown_past_the_level() {
        let mut editor = Editor::new("test");
        for _ in 0..80 {
            editor.resize(true);
        }
        assert!(editor.half().x >= MIN_BRUSH_HALF, "{:?}", editor.half());
        for _ in 0..200 {
            editor.resize(false);
        }
        assert!(editor.half().x <= MAX_BRUSH_HALF, "{:?}", editor.half());
    }

    #[test]
    fn a_material_past_the_palette_is_refused_rather_than_panicking() {
        let mut editor = Editor::new("test");
        let report = editor.set_material(99);
        assert!(!report.changed);
        assert_eq!(editor.material(), 0, "the material should not have moved");
    }

    #[test]
    fn cycling_materials_reaches_every_one_and_comes_back_round() {
        // The palette grew past the nine digit keys, so anything past the ninth is only
        // reachable by cycling. Walking it has to visit every material and return to the
        // start, or the tail of the palette is unreachable.
        let mut editor = Editor::new("test");
        let mut seen = vec![editor.material()];
        for _ in 0..MATERIAL_NAMES.len() {
            // A material pick reports without marking the map dirty - it changes what the
            // next brush is made of, not the map - so only the message and the index are
            // checked here.
            let report = editor.cycle_material();
            assert!(
                report.message.contains(MATERIAL_NAMES[editor.material() as usize]),
                "the report should name the material it moved to: {report:?}"
            );
            seen.push(editor.material());
        }
        assert_eq!(
            seen[..MATERIAL_NAMES.len()],
            (0..MATERIAL_NAMES.len() as u16).collect::<Vec<u16>>(),
            "cycling skipped or repeated a material: {seen:?}"
        );
        assert_eq!(
            editor.material(),
            0,
            "a full lap should wrap back to the first material"
        );
    }


    #[test]
    fn flying_two_ways_at_once_is_not_faster_than_flying_one() {
        // An editor that speeds up diagonally cannot line anything up.
        let mut editor = Editor::new("test");
        editor.set_tool(Tool::Fly);
        let start = editor.eye();
        editor.fly(Vec3::new(1.0, 1.0, 0.0), 400.0, 0.1);
        let diagonal = (editor.eye() - start).length();
        editor.set_view(start, QAngle::ZERO);
        editor.fly(Vec3::new(1.0, 0.0, 0.0), 400.0, 0.1);
        let straight = (editor.eye() - start).length();
        assert!(
            (diagonal - straight).abs() < 1e-3,
            "{diagonal} against {straight}"
        );
    }

    #[test]
    fn a_spawn_with_nothing_under_it_is_reported() {
        // The level whose player arrives in the void and falls forever: a bad spawn is
        // indistinguishable from a broken map unless something says so.
        let mut editor = Editor::new("test");
        editor.data.spawn = Vec3::new(0.0, 0.0, 4096.0);
        editor.rebuild();
        assert!(!editor.spawn_has_ground(), "there is nothing down there");

        let mut standing = Editor::new("test");
        standing.data.brushes.push(Brush::solid(
            Aabb::new(Vec3::new(-512.0, -512.0, -64.0), Vec3::new(512.0, 512.0, 0.0)),
            0,
        ));
        standing.data.spawn = Vec3::new(0.0, 0.0, 1.0);
        standing.rebuild();
        assert!(standing.spawn_has_ground(), "there is a floor under it");
    }

    #[test]
    fn a_grabbed_brush_follows_the_mouse_and_keeps_its_size() {
        let mut editor = over_a_floor();
        editor.set_tool(Tool::Place);
        editor.set_view(Vec3::new(0.0, 0.0, 256.0), QAngle::new(90.0, 0.0, 0.0));
        editor.place();
        let before = editor.brushes().last().expect("a brush").bounds;
        let size = before.size();

        editor.set_tool(Tool::Grab);
        // A tenth of a turn to the right, which is what a mouse flick looks like.
        let report = editor.grab((10.0, 0.0));
        assert!(report.changed, "{report:?}");

        let after = editor.brushes().last().expect("a brush").bounds;
        assert_eq!(after.size(), size, "dragging resized the brush");
        assert!(
            (after.center() - before.center()).length() > 1.0,
            "the brush did not move: {before:?} -> {after:?}"
        );
    }

    #[test]
    fn the_tool_cycle_visits_every_tool_and_only_edits_two() {
        let mut tool = Tool::Fly;
        let mut seen = vec![tool];
        for _ in 0..3 {
            tool = tool.next();
            seen.push(tool);
        }
        assert_eq!(seen.len(), 4);
        assert!(seen.contains(&Tool::Grab));
        assert!(Tool::Place.edits());
        assert!(Tool::Grab.edits());
        assert!(!Tool::Fly.edits(), "flying should never edit the map");
    }
}
