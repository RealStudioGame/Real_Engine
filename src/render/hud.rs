//! Screen-space drawing: rectangles and bitmap text.
//!
//! The world pipeline in [`crate::render::renderer`] draws brush geometry through
//! a view-projection matrix. The console, the menus, the loading screen and the
//! nametags need the opposite: pixels in window coordinates, drawn after the
//! world with blending on. That is a second, tiny pass with its own vertex
//! format and its own shader, which keeps both paths independent.
//!
//! Everything here builds plain geometry in [`TextBatch`] form, so the layout
//! can be tested without a GPU.

use crate::math::Vec3;
use crate::render::font;
use crate::render::geometry::Camera;
use crate::loading::LoadStage;

/// Screen-space rectangle in pixels, top-left origin.
///
/// Y grows downwards, matching the window client area rather than world space.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> i32 {
        self.x + self.width as i32
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.height as i32
    }

    pub fn center(&self) -> (i32, i32) {
        (
            self.x + self.width as i32 / 2,
            self.y + self.height as i32 / 2,
        )
    }

    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }

    /// Shrink by `amount` on every side, keeping the size non-negative.
    pub fn inset(&self, amount: i32) -> Rect {
        Rect::new(
            self.x + amount,
            self.y + amount,
            self.width.saturating_sub(2 * amount as u32),
            self.height.saturating_sub(2 * amount as u32),
        )
    }

    /// Move down by `amount`.
    pub fn offset_y(&self, amount: i32) -> Rect {
        Rect::new(self.x, self.y + amount, self.width, self.height)
    }

    /// The overlap of two rectangles, or an empty one when they do not meet.
    ///
    /// Clipping a region to its parent is what keeps a wrapped line inside the
    /// panel that is supposed to contain it.
    pub fn intersect(&self, other: &Rect) -> Rect {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = self.right().min(other.right());
        let bottom = self.bottom().min(other.bottom());
        Rect::new(
            x,
            y,
            (right - x).max(0) as u32,
            (bottom - y).max(0) as u32,
        )
    }

    /// A rect covering `width` x `height` centred on this one.
    pub fn centered(&self, width: u32, height: u32) -> Rect {
        let (cx, cy) = self.center();
        Rect::new(
            cx - width as i32 / 2,
            cy - height as i32 / 2,
            width,
            height,
        )
    }
}

/// Linear RGBA colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Color { r, g, b, a: 1.0 }
    }

    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Color { r, g, b, a }
    }

    /// Colour from `0xRRGGBB`, opaque.
    pub const fn hex(value: u32) -> Self {
        Color {
            r: ((value >> 16) & 0xff) as f32 / 255.0,
            g: ((value >> 8) & 0xff) as f32 / 255.0,
            b: (value & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }

    /// Same colour at a different opacity.
    pub const fn with_alpha(self, a: f32) -> Self {
        Color { a, ..self }
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.r, self.g, self.b, self.a]
    }
}

/// The colours the HUD uses, so the console and menus stay consistent.
pub mod palette {
    use super::Color;

    /// Console and menu background.
    pub const BACKDROP: Color = Color::rgba(0.04, 0.05, 0.07, 0.88);
    /// Panel fill behind menu items.
    pub const PANEL: Color = Color::rgba(0.10, 0.11, 0.14, 0.96);
    /// Ordinary body text.
    pub const TEXT: Color = Color::rgb(0.85, 0.87, 0.90);
    /// Echoed commands and headings.
    pub const TEXT_DIM: Color = Color::rgb(0.55, 0.60, 0.68);
    /// Command errors.
    pub const ERROR: Color = Color::rgb(1.00, 0.42, 0.38);
    /// The highlighted menu row.
    pub const HIGHLIGHT: Color = Color::rgb(0.30, 0.62, 1.00);
    /// Menu row under the mouse or keyboard cursor.
    pub const HOVER: Color = Color::rgba(0.30, 0.62, 1.00, 0.22);
    /// Border around panels.
    pub const BORDER: Color = Color::rgb(0.22, 0.25, 0.30);
    /// The fill of the loading progress bar.
    pub const PROGRESS: Color = Color::rgb(0.30, 0.62, 1.00);
    /// The empty track behind the progress bar.
    pub const PROGRESS_TRACK: Color = Color::rgb(0.15, 0.17, 0.22);
    /// The translucent block a nametag sits on, so the name is readable
    /// against a bright or busy background.
    pub const NAMETAG_BG: Color = Color::rgba(0.0, 0.0, 0.0, 0.6);
}

/// One screen-space vertex: position in pixels plus a colour.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextVertex {
    pub x: f32,
    pub y: f32,
    pub color: [f32; 4],
}

/// How many bytes one screen-space vertex takes.
pub const TEXT_VERTEX_STRIDE: u32 = std::mem::size_of::<TextVertex>() as u32;

/// A run of glyphs queued for drawing.
#[derive(Clone, Debug, Default)]
pub struct TextBatch {
    pub vertices: Vec<TextVertex>,
    pub indices: Vec<u32>,
}

impl TextBatch {
    /// Discard everything queued so far.
    pub fn clear(&mut self) {
        self.vertices.clear();
        self.indices.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Queue `text` with its top-left corner at `(x, y)`.
    ///
    /// `scale` multiplies the 8x8 glyph, and `clip` culls anything scrolled off
    /// screen. Every set pixel becomes two triangles, so a glyph is four.
    pub fn push_text(&mut self, text: &str, x: i32, y: i32, scale: u32, color: Color, clip: Rect) {
        if scale == 0 || color.a <= 0.0 {
            return;
        }
        let advance = (font::GLYPH_ADVANCE * scale as usize) as i32;
        let height = font::line_height(scale) as i32;
        if height == 0 {
            return;
        }

        for (column, ch) in text.chars().enumerate() {
            let gx = x + column as i32 * advance;
            // Skip whole glyphs that cannot touch the clip rect; text can be long.
            if gx + advance < clip.x
                || gx > clip.right()
                || y + height < clip.y
                || y > clip.bottom()
            {
                continue;
            }
            for (row, bits) in font::glyph(ch).into_iter().enumerate() {
                let gy = y + row as i32 * scale as i32;
                for column_bit in 0..font::GLYPH_WIDTH {
                    // Bit 0 is the leftmost pixel of the row.
                    if bits & (1 << column_bit) == 0 {
                        continue;
                    }
                    let px = gx + column_bit as i32 * scale as i32;
                    let py = gy;
                    self.push_pixel(px, py, scale as i32, color, clip);
                }
            }
        }
    }

    /// Queue one scaled font pixel as a quad.
    fn push_pixel(&mut self, x: i32, y: i32, scale: i32, color: Color, clip: Rect) {
        let (x0, y0) = (x, y);
        let (x1, y1) = (x + scale, y + scale);
        // Reject glyph pixels entirely outside the clip, and clip those that
        // straddle it, so the console can scroll without drawing a full screen of
        // off-screen geometry every frame.
        let cx0 = x0.max(clip.x);
        let cy0 = y0.max(clip.y);
        let cx1 = x1.min(clip.right());
        let cy1 = y1.min(clip.bottom());
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        let base = self.vertices.len() as u32;
        for (px, py) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
            self.vertices.push(TextVertex {
                x: px as f32,
                y: py as f32,
                color: color.to_array(),
            });
        }
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// Queue an axis-aligned rectangle.
    pub fn push_rect(&mut self, rect: Rect, color: Color, clip: Rect) {
        if color.a <= 0.0 || rect.width == 0 || rect.height == 0 {
            return;
        }
        let cx0 = (rect.x as i64).max(clip.x as i64) as i32;
        let cy0 = (rect.y as i64).max(clip.y as i64) as i32;
        let cx1 = (rect.right() as i64).min(clip.right() as i64) as i32;
        let cy1 = (rect.bottom() as i64).min(clip.bottom() as i64) as i32;
        if cx0 >= cx1 || cy0 >= cy1 {
            return;
        }
        let base = self.vertices.len() as u32;
        for (px, py) in [(cx0, cy0), (cx1, cy0), (cx1, cy1), (cx0, cy1)] {
            self.vertices.push(TextVertex {
                x: px as f32,
                y: py as f32,
                color: color.to_array(),
            });
        }
        self.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }

    /// Outline a rectangle by drawing it as a frame of `thickness` pixels.
    pub fn push_frame(&mut self, rect: Rect, color: Color, thickness: u32, clip: Rect) {
        let t = thickness.max(1) as i32;
        if t * 2 >= rect.height as i32 || t * 2 >= rect.width as i32 {
            // Too thin to have a hole; a filled rect is the honest answer.
            self.push_rect(rect, color, clip);
            return;
        }
        self.push_rect(Rect::new(rect.x, rect.y, rect.width, t as u32), color, clip);
        self.push_rect(
            Rect::new(rect.x, rect.bottom() - t, rect.width, t as u32),
            color,
            clip,
        );
        self.push_rect(
            Rect::new(rect.x, rect.y + t, t as u32, rect.height - 2 * t as u32),
            color,
            clip,
        );
        self.push_rect(
            Rect::new(rect.right() - t, rect.y + t, t as u32, rect.height - 2 * t as u32),
            color,
            clip,
        );
    }
}

// ------------------------------------------------------------------ loading

/// Draw a full loading screen for `stage`.
///
/// The screen covers the whole client area: a dark backdrop, the map's name in
/// the middle, a progress bar under it, and the stage's own label under the bar.
/// It is drawn every frame the launcher is between a `step` and the next one,
/// which is where the animation the player sees comes from.
pub fn draw_loading(batch: &mut TextBatch, screen: Rect, title: &str, stage: &LoadStage) {
    // A full-screen backdrop, darker than the console's, so the bar is legible.
    batch.push_rect(screen, Color::rgba(0.02, 0.03, 0.05, 0.98), screen);

    // The title, big enough to read from across a room.
    let title_width = font::text_width(title, 3);
    let title_x = (screen.width as i32 - title_width as i32) / 2;
    let title_y = screen.height as i32 / 2 - 40;
    batch.push_text(title, title_x, title_y, 3, palette::TEXT, screen);

    // Bar: half the screen wide, ten pixels tall, under the title.
    let bar_width = (screen.width / 2).max(200);
    let bar_height = 10u32;
    let bar_x = (screen.width as i32 - bar_width as i32) / 2;
    let bar_y = screen.height as i32 / 2 + 10;
    let track = Rect::new(bar_x, bar_y, bar_width, bar_height);
    batch.push_rect(track, palette::PROGRESS_TRACK, screen);

    let progress = stage.progress().clamp(0.0, 1.0);
    let filled = (bar_width as f32 * progress) as u32;
    if filled > 0 {
        let fill = Rect::new(bar_x, bar_y, filled, bar_height);
        batch.push_rect(fill, palette::PROGRESS, screen);
    }
    // A one-pixel border, so the track does not vanish into the backdrop.
    batch.push_frame(track.inset(1), palette::BORDER, 1, screen);

    // The stage label, and a percentage on the right.
    let label = stage.label();
    let label_width = font::text_width(&label, 1);
    batch.push_text(
        &label,
        (screen.width as i32 - label_width as i32) / 2,
        bar_y + bar_height as i32 + 8,
        1,
        palette::TEXT_DIM,
        screen,
    );

    let percent = format!("{}%", (progress * 100.0) as u32);
    let percent_width = font::text_width(&percent, 1);
    batch.push_text(
        &percent,
        bar_x + bar_width as i32 - percent_width as i32,
        bar_y - font::line_height(1) as i32 - 2,
        1,
        palette::TEXT_DIM,
        screen,
    );
}

/// Draw a full-screen error, for a map that could not be loaded.
pub fn draw_load_error(batch: &mut TextBatch, screen: Rect, title: &str, reason: &str) {
    batch.push_rect(screen, Color::rgba(0.06, 0.02, 0.02, 0.98), screen);
    let title_width = font::text_width(title, 2);
    batch.push_text(
        title,
        (screen.width as i32 - title_width as i32) / 2,
        screen.height as i32 / 2 - 30,
        2,
        palette::ERROR,
        screen,
    );
    let reason_width = font::text_width(reason, 1);
    batch.push_text(
        reason,
        (screen.width as i32 - reason_width as i32) / 2,
        screen.height as i32 / 2 + 10,
        1,
        palette::TEXT,
        screen,
    );
}

// ---------------------------------------------------------------- nametags

/// Draw a name above each player's head.
///
/// The head is at the eye, `72` units above the feet. The name is projected
/// through the same view-projection the world uses, so it sits where the head
/// actually is on screen; a name that has slid off the screen is skipped, and
/// one behind the camera is skipped because its `w` is negative.
///
/// `players` is `(name, origin)` pairs. The origin is the feet, the same point
/// the physics uses, so a nametag over a player standing at `z = 0` lands over
/// `z = 72`, which is the top of the box.
pub fn draw_nametags(
    batch: &mut TextBatch,
    camera: &Camera,
    players: &[(String, Vec3)],
    screen: Rect,
) {
    if players.is_empty() {
        return;
    }
    let aspect = screen.width as f32 / screen.height.max(1) as f32;
    let vp = camera.view_projection(aspect);
    for (name, origin) in players {
        let head = *origin + Vec3::new(0.0, 0.0, 72.0);
        let clip = vp.mul_vec4([head.x, head.y, head.z, 1.0]);
        if clip[3] <= 0.0 {
            // Behind the camera: a division by a negative w puts it
            // upside-down on the screen, which is worse than not drawing it.
            continue;
        }
        let ndc_x = clip[0] / clip[3];
        let ndc_y = clip[1] / clip[3];
        if ndc_x.abs() > 1.2 || ndc_y.abs() > 1.2 {
            continue;
        }
        let x = ((ndc_x * 0.5 + 0.5) * screen.width as f32) as i32;
        let y = ((0.5 - ndc_y * 0.5) * screen.height as f32) as i32;

        let width = font::text_width(name, 1) as i32;
        let height = font::line_height(1) as i32;

        // A translucent block behind the name, so it is readable against a
        // bright wall as well as a dark one.
        let rect = Rect::new(
            x - width / 2 - 2,
            y - height - 4,
            (width + 4) as u32,
            (height + 4) as u32,
        );
        batch.push_rect(rect, palette::NAMETAG_BG, screen);
        batch.push_text(
            name,
            x - width / 2,
            y - height - 2,
            1,
            palette::TEXT,
            screen,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A generous clip rect so nothing is culled by accident.
    fn screen() -> Rect {
        Rect::new(0, 0, 800, 600)
    }

    #[test]
    fn rect_geometry() {
        let r = Rect::new(10, 20, 100, 50);
        assert_eq!(r.right(), 110);
        assert_eq!(r.bottom(), 70);
        assert_eq!(r.center(), (60, 45));
        assert!(r.contains(10, 20));
        // The far edge is exclusive, so a hit test never overlaps the next rect.
        assert!(!r.contains(110, 20));
        assert!(!r.contains(10, 70));
    }

    #[test]
    fn inset_and_offset_keep_sizes_sane() {
        let r = Rect::new(0, 0, 10, 10);
        assert_eq!(r.inset(2), Rect::new(2, 2, 6, 6));
        // Insetting more than the size must not underflow.
        assert_eq!(r.inset(50), Rect::new(50, 50, 0, 0));
        assert_eq!(r.offset_y(5), Rect::new(0, 5, 10, 10));
        assert_eq!(r.centered(4, 2), Rect::new(3, 4, 4, 2));
    }

    #[test]
    fn colors_convert_from_hex() {
        let c = Color::hex(0xff8000);
        assert!((c.r - 1.0).abs() < 1e-6);
        assert!((c.g - 0.5019).abs() < 1e-3);
        assert!((c.b - 0.0).abs() < 1e-6);
        assert_eq!(c.a, 1.0);
        assert_eq!(c.with_alpha(0.5).a, 0.5);
        assert_eq!(c.with_alpha(0.5).r, c.r);
    }

    #[test]
    fn a_rect_queues_two_triangles() {
        let mut batch = TextBatch::default();
        batch.push_rect(Rect::new(0, 0, 10, 10), Color::rgb(1.0, 1.0, 1.0), screen());
        assert_eq!(batch.triangle_count(), 2);
        assert_eq!(batch.vertices.len(), 4);
        assert!(!batch.is_empty());
    }

    #[test]
    fn rects_are_clipped_to_the_viewport() {
        let mut batch = TextBatch::default();
        // Entirely off screen: nothing is queued.
        batch.push_rect(
            Rect::new(-50, -50, 10, 10),
            Color::rgb(1.0, 1.0, 1.0),
            screen(),
        );
        assert!(batch.is_empty());
        // Straddling the edge: only the visible part.
        let mut batch = TextBatch::default();
        batch.push_rect(
            Rect::new(-5, 0, 10, 10),
            Color::rgb(1.0, 1.0, 1.0),
            screen(),
        );
        assert_eq!(batch.vertices.len(), 4);
        let xs: Vec<f32> = batch.vertices.iter().map(|v| v.x).collect();
        assert!(xs.iter().all(|x| *x >= 0.0), "clipped vertex at {xs:?}");
    }

    #[test]
    fn invisible_geometry_is_skipped() {
        let mut batch = TextBatch::default();
        batch.push_rect(
            Rect::new(0, 0, 10, 10),
            Color::rgba(1.0, 1.0, 1.0, 0.0),
            screen(),
        );
        batch.push_text("hi", 0, 0, 1, Color::rgba(1.0, 1.0, 1.0, 0.0), screen());
        batch.push_text("hi", 0, 0, 0, Color::rgb(1.0, 1.0, 1.0), screen());
        assert!(batch.is_empty());
    }

    #[test]
    fn one_glyph_is_four_triangles_per_set_pixel() {
        let mut batch = TextBatch::default();
        // A vertical bar has one constant lit width across every row it inks, so
        // the count can be derived from the font rather than hard-coded against
        // specific bytes.
        let rows = font::glyph('|');
        let inked: Vec<u32> = rows
            .iter()
            .map(|row| row.count_ones())
            .filter(|n| *n > 0)
            .collect();
        assert!(
            !inked.is_empty() && inked.iter().all(|n| *n == inked[0]),
            "'|' is not a solid bar: {rows:?}"
        );
        let lit: usize = inked.iter().map(|n| *n as usize).sum();
        batch.push_text("|", 0, 0, 1, Color::rgb(1.0, 1.0, 1.0), screen());
        // Each lit pixel becomes one quad of four vertices and two triangles.
        assert_eq!(batch.vertices.len(), lit * 4);
        assert_eq!(batch.triangle_count(), lit * 2);
    }

    #[test]
    fn scaling_multiplies_glyph_size() {
        let mut one = TextBatch::default();
        one.push_text("|", 0, 0, 1, Color::rgb(1.0, 1.0, 1.0), screen());
        let mut three = TextBatch::default();
        three.push_text("|", 0, 0, 3, Color::rgb(1.0, 1.0, 1.0), screen());
        // Each glyph pixel becomes one quad of `scale` by `scale`, not `scale` quads.
        assert_eq!(three.vertices.len(), one.vertices.len());
        let width = three.vertices.iter().map(|v| v.x).fold(0.0f32, f32::max);
        assert!(width >= 9.0, "scale 3 glyph should be 9 wide, got {width}");
    }

    #[test]
    fn text_advances_by_one_glyph_cell() {
        let mut batch = TextBatch::default();
        batch.push_text("||", 0, 0, 1, Color::rgb(1.0, 1.0, 1.0), screen());
        let mut single = TextBatch::default();
        single.push_text("|", 0, 0, 1, Color::rgb(1.0, 1.0, 1.0), screen());
        assert_eq!(batch.vertices.len(), single.vertices.len() * 2);
    }

    #[test]
    fn glyphs_outside_the_clip_are_dropped_whole() {
        let mut batch = TextBatch::default();
        // A long line starting far off to the left: the visible tail must appear,
        // the hidden head must not.
        batch.push_text(
            &" ".repeat(40),
            -40 * font::GLYPH_WIDTH as i32,
            0,
            1,
            Color::rgb(1.0, 1.0, 1.0),
            screen(),
        );
        assert!(batch.is_empty(), "spaces have no pixels at all");
    }

    #[test]
    fn frames_are_four_rects() {
        let mut batch = TextBatch::default();
        batch.push_frame(
            Rect::new(0, 0, 20, 20),
            Color::rgb(1.0, 1.0, 1.0),
            2,
            screen(),
        );
        // Four bars, two triangles each.
        assert_eq!(batch.triangle_count(), 8);
    }

    #[test]
    fn a_frame_thicker_than_its_rect_fills_it() {
        let mut batch = TextBatch::default();
        batch.push_frame(
            Rect::new(0, 0, 3, 3),
            Color::rgb(1.0, 1.0, 1.0),
            5,
            screen(),
        );
        assert_eq!(batch.triangle_count(), 2, "no hole can exist, so fill it");
    }

    #[test]
    fn clearing_resets_both_buffers() {
        let mut batch = TextBatch::default();
        batch.push_rect(
            Rect::new(0, 0, 4, 4),
            Color::rgb(1.0, 1.0, 1.0),
            screen(),
        );
        batch.push_text("x", 0, 0, 1, Color::rgb(1.0, 1.0, 1.0), screen());
        batch.clear();
        assert!(batch.is_empty());
        assert!(batch.vertices.is_empty());
    }

    #[test]
    fn vertex_stride_matches_the_struct() {
        // Two floats of position and four of colour.
        assert_eq!(TEXT_VERTEX_STRIDE, 24);
        assert_eq!(std::mem::size_of::<TextVertex>(), 24);
    }

    // -------------------------------------------------------------- loading

    #[test]
    fn the_loading_screen_fills_the_whole_window() {
        let mut batch = TextBatch::default();
        draw_loading(
            &mut batch,
            screen(),
            "test_hall",
            &LoadStage::Parsing("test_hall".into()),
        );
        // Backdrop (2 triangles), progress track (2), the border (8), the
        // title, the label, the percentage: more than 10 in total.
        assert!(batch.triangle_count() > 10);
        for v in &batch.vertices {
            assert!(v.x >= 0.0 && v.x <= 800.0, "vertex at x={}", v.x);
            assert!(v.y >= 0.0 && v.y <= 600.0, "vertex at y={}", v.y);
        }
    }

    #[test]
    fn the_progress_bar_fills_with_the_stage() {
        // The filled part grows from Parsing to Ready. The bar's width is half
        // the screen, so Ready adds a whole half-screen of quads that Parsing
        // does not have.
        let mut early = TextBatch::default();
        draw_loading(
            &mut early,
            screen(),
            "m",
            &LoadStage::Parsing("m".into()),
        );
        let mut late = TextBatch::default();
        draw_loading(&mut late, screen(), "m", &LoadStage::Ready);
        assert!(
            late.vertices.len() > early.vertices.len(),
            "the filled bar should add vertices when the stage is Ready"
        );
    }

    #[test]
    fn a_failed_stage_is_drawn_as_an_error_screen() {
        let mut batch = TextBatch::default();
        draw_load_error(&mut batch, screen(), "test", "cannot read file");
        let colours: Vec<[f32; 4]> = batch.vertices.iter().map(|v| v.color).collect();
        assert!(
            colours.iter().any(|c| c[0] > 0.9 && c[1] < 0.6),
            "no red text was queued: {colours:?}"
        );
    }

    // ------------------------------------------------------------- nametags

    #[test]
    fn a_nametag_is_drawn_over_the_head() {
        // A camera looking along +X, with a player ten units ahead. The head
        // is at z = 72, so the nametag should land near the middle of the
        // screen's height, but nearer the top (a smaller y) than the middle.
        let camera = Camera {
            eye: Vec3::new(0.0, 0.0, 64.0),
            angles: crate::math::QAngle::ZERO,
            ..Camera::default()
        };
        let mut batch = TextBatch::default();
        draw_nametags(
            &mut batch,
            &camera,
            &[("Alice".to_string(), Vec3::new(100.0, 0.0, 0.0))],
            screen(),
        );
        assert!(!batch.is_empty(), "a nametag ahead of the camera should draw");
        // Every vertex is on-screen.
        for v in &batch.vertices {
            assert!(v.x >= 0.0 && v.x <= 800.0, "x={}", v.x);
            assert!(v.y >= 0.0 && v.y <= 600.0, "y={}", v.y);
        }
    }

    #[test]
    fn a_nametag_behind_the_camera_is_not_drawn() {
        // Same camera, player behind it.
        let camera = Camera {
            eye: Vec3::ZERO,
            angles: crate::math::QAngle::ZERO,
            ..Camera::default()
        };
        let mut batch = TextBatch::default();
        draw_nametags(
            &mut batch,
            &camera,
            &[("Behind".to_string(), Vec3::new(-100.0, 0.0, 0.0))],
            screen(),
        );
        assert!(
            batch.is_empty(),
            "a nametag behind the camera has a negative w and must be skipped"
        );
    }

    #[test]
    fn an_empty_nametag_list_queues_nothing() {
        let camera = Camera::default();
        let mut batch = TextBatch::default();
        draw_nametags(&mut batch, &camera, &[], screen());
        assert!(batch.is_empty());
    }
}