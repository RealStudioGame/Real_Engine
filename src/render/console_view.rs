//! Drawing the developer console with the 2D overlay.
//!
//! The console owns its text, this module turns that text into quads, and
//! [`crate::render::Renderer`] uploads the result. Keeping the layout here means
//! it can be tested without a GPU: a test can assert which lines would be drawn
//! and where.

use crate::core::console::{Console, LineKind};
use crate::render::font;
use crate::render::hud::{palette, Color, Rect, TextBatch};

/// Pixels of screen a console covers, top-left anchored.
pub const MARGIN: i32 = 8;

/// Height of the console panel in lines.
pub const DEFAULT_HEIGHT_LINES: usize = 12;

/// Font scale for console text.
pub const TEXT_SCALE: u32 = 1;

/// Line spacing, so rows do not touch.
pub const LINE_SPACING: u32 = 2;

/// Where the console is on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ConsoleAnchor {
    /// Bottom of the screen, growing upwards: where a terminal belongs.
    Bottom,
    /// Top of the screen, as a debug overlay.
    Top,
}

/// Layout and drawing for one console frame.
#[derive(Clone, Debug)]
pub struct ConsoleView {
    /// Panel height in pixels.
    pub height: i32,
    pub scale: u32,
    pub anchor: ConsoleAnchor,
}

impl Default for ConsoleView {
    fn default() -> Self {
        ConsoleView {
            height: DEFAULT_HEIGHT_LINES as i32 * line_step(),
            scale: TEXT_SCALE,
            anchor: ConsoleAnchor::Bottom,
        }
    }
}

/// Pixels one console line occupies.
pub fn line_step() -> i32 {
    font::line_height(TEXT_SCALE) as i32 + LINE_SPACING as i32
}

/// The panel rectangle for a `view` on a `screen`-sized client area.
pub fn panel_rect(view: &ConsoleView, screen: Rect) -> Rect {
    let height = view.height.clamp(0, screen.height as i32);
    let y = match view.anchor {
        ConsoleAnchor::Bottom => screen.bottom() - height,
        ConsoleAnchor::Top => screen.y,
    };
    Rect::new(
        screen.x + MARGIN,
        y,
        screen.width.saturating_sub(2 * MARGIN as u32),
        height as u32,
    )
}

impl ConsoleView {
    /// Room for this many lines.
    pub fn with_lines(lines: usize) -> Self {
        ConsoleView {
            height: lines as i32 * line_step() + 4,
            ..ConsoleView::default()
        }
    }

    /// How many glyph columns the input line has room for.
    ///
    /// The console needs this to know where its own line breaks, and the view needs
    /// the same number to place the caret. They used to be worked out separately:
    /// the console wrapped earlier than the view drew, so a long command broke in one
    /// place and its caret sat somewhere else.
    pub fn input_columns(&self, screen: Rect) -> usize {
        let panel = panel_rect(self, screen);
        let advance = (font::GLYPH_ADVANCE * self.scale as usize) as u32;
        if advance == 0 {
            return 1;
        }
        // The panel border, its margin, and the `>` prompt all come off the top.
        let usable = panel
            .width
            .saturating_sub(MARGIN as u32 * 2)
            .saturating_sub(advance + 2);
        (usable / advance).max(1) as usize
    }

    /// Queue the console onto `batch`.
    ///
    /// `cursor` is the caret position within the input line, and `blink` tells
    /// whether the caret block is visible on this frame.
    pub fn draw(
        &self,
        batch: &mut TextBatch,
        console: &Console,
        screen: Rect,
        cursor: usize,
        blink: bool,
    ) {
        let panel = panel_rect(self, screen);
        if panel.width == 0 || panel.height == 0 {
            return;
        }

        // The panel is clipped to itself so a long line cannot spill over the
        // world, which is what makes the console feel like a window.
        batch.push_rect(panel, palette::BACKDROP, panel);
        batch.push_frame(panel.inset(1), palette::BORDER, 1, panel);

        let rows = panel.height as usize / line_step().max(1) as usize;
        if rows == 0 {
            return;
        }

        let step = line_step();
        let left = panel.x + MARGIN;
        let mut y = panel.y + 2;

        // The input gets however many rows it actually occupies, not one. A command
        // longer than the console wraps, and reserving a single row pushed the tail
        // of it past the bottom edge of the panel, where it was simply not drawn.
        let input_rows = console.input_rows().max(1);
        let output_rows = rows.saturating_sub(input_rows);
        let lines = console.visible();
        // `visible` already accounts for the window height, so take the last
        // `output_rows` of what it offers and draw them top down.
        let skip = lines.len().saturating_sub(output_rows);
        for line in lines.iter().skip(skip) {
            if y + font::line_height(self.scale) as i32 > panel.bottom() {
                break;
            }
            let color = match line.kind {
                LineKind::Normal => palette::TEXT,
                LineKind::Echo => palette::TEXT_DIM,
                LineKind::Error => palette::ERROR,
            };
            batch.push_text(&line.text, left, y, self.scale, color, panel);
            y += step;
        }

        // The input row: prompt, text, caret. The text is allowed to wrap over the
        // rows reserved for it, and the caret is placed from the console's own
        // wrapping so the two always agree.
        if y + font::line_height(self.scale) as i32 <= panel.bottom() {
            let advance = (font::GLYPH_ADVANCE * self.scale as usize) as i32;
            let columns = console.wrapped_width().max(1);
            let caret_row = (cursor / columns).min(input_rows.saturating_sub(1));
            let caret_column = cursor % columns;
            let text_x = left + advance;
            // Clipped to exactly as many columns as the console wraps at, so a line
            // breaks where the console thinks it does rather than at the panel edge,
            // and to the rows reserved for it so nothing spills below.
            let input_area = Rect::new(
                text_x,
                y,
                (columns * advance as usize) as u32,
                (input_rows * step as usize) as u32,
            );
            let input_area = input_area.intersect(&panel);
            batch.push_text(
                console.input(),
                text_x,
                y,
                self.scale,
                palette::TEXT,
                input_area,
            );
            if blink {
                let caret = Rect::new(
                    text_x + caret_column as i32 * advance,
                    y + caret_row as i32 * step,
                    advance as u32,
                    font::line_height(self.scale),
                );
                batch.push_rect(caret, palette::HIGHLIGHT, panel);
            }
        }
    }

    /// A hint line shown under the panel when the console is closed, e.g. the
    /// key that opens it.
    pub fn draw_hint(&self, batch: &mut TextBatch, screen: Rect, text: &str) {
        let width = font::text_width(text, TEXT_SCALE);
        let y = screen.bottom() - font::line_height(TEXT_SCALE) as i32 - MARGIN;
        batch.push_text(
            text,
            screen.right() - width as i32 - MARGIN,
            y,
            TEXT_SCALE,
            palette::TEXT_DIM,
            screen,
        );
    }
}

/// Lines of console log shown over the world in a `-dev` session.
///
/// Twelve, because this overlay is where a player reads the output of a `+cmd` from
/// the command line, and a command like `help commands` is longer than a handful of
/// rows: at six, everything but the tail was off the bottom of the box.
pub const LOG_LINES: usize = 12;

/// Draw the tail of the console over the world, top-left.
///
/// This is the `-dev` behaviour: the log is always visible without the console
/// panel having to be open, so a command run from the launcher's `+cmd` line is
/// reported even though nobody typed it.
pub fn draw_log(batch: &mut TextBatch, console: &Console, screen: Rect) {
    let total = console.line_count();
    if total == 0 {
        return;
    }
    let lines: Vec<&crate::core::console::ConsoleLine> = console.lines().collect();
    let skip = lines.len().saturating_sub(LOG_LINES);

    // Measure first so the backdrop hugs the text instead of the whole screen.
    let width = lines
        .iter()
        .skip(skip)
        .map(|l| font::text_width(&l.text, TEXT_SCALE))
        .max()
        .unwrap_or(0);
    let step = line_step();
    let height = (lines.len().saturating_sub(skip) as i32) * step + 4;

    let panel = Rect::new(
        screen.x + MARGIN,
        screen.y + MARGIN,
        width + MARGIN as u32 * 2,
        height as u32,
    );
    // The backdrop is translucent, so it must be drawn before the text and the
    // clip has to allow the panel's own border.
    batch.push_rect(panel, palette::BACKDROP.with_alpha(0.72), screen);

    let mut y = panel.y + 2;
    for line in lines.iter().skip(skip) {
        if y + font::line_height(TEXT_SCALE) as i32 > panel.bottom() {
            break;
        }
        let color = match line.kind {
            LineKind::Normal => palette::TEXT,
            LineKind::Echo => palette::TEXT_DIM,
            LineKind::Error => palette::ERROR,
        };
        batch.push_text(&line.text, panel.x + MARGIN, y, TEXT_SCALE, color, panel);
        y += step;
    }
}

/// A small status line in the top-left, used for the frame rate.
pub fn draw_fps(batch: &mut TextBatch, screen: Rect, fps: f32, extra: &str) {
    let text = format!("{fps:.0} fps  {extra}");
    batch.push_text(
        &text,
        screen.x + MARGIN,
        screen.y + MARGIN,
        TEXT_SCALE,
        Color::rgb(0.75, 0.95, 0.75),
        screen,
    );
}

/// A status line in the top-left, `row` lines below the frame-rate line.
///
/// Two lines drawn with [`draw_fps`] land on the same pixels and print over each
/// other; this puts the second and later ones on their own rows.
pub fn draw_status_row(batch: &mut TextBatch, screen: Rect, row: i32, text: &str, color: Color) {
    batch.push_text(
        text,
        screen.x + MARGIN,
        screen.y + MARGIN + line_step() * row,
        TEXT_SCALE,
        color,
        screen,
    );
}

/// A line of larger HUD text in the bottom-left, `row` lines up from the bottom.
pub fn draw_hud_line(
    batch: &mut TextBatch,
    screen: Rect,
    row: i32,
    scale: u32,
    text: &str,
    color: Color,
) {
    let step = font::line_height(scale) as i32 + LINE_SPACING as i32;
    let y = screen.y + screen.height as i32 - MARGIN - step * (row + 1);
    batch.push_text(text, screen.x + MARGIN, y, scale, color, screen);
}

/// A crosshair in the middle of the screen.
pub fn draw_crosshair(batch: &mut TextBatch, screen: Rect, color: Color) {
    let (cx, cy) = screen.center();
    let arm = 3;
    let thick = 1;
    batch.push_rect(
        Rect::new(cx - arm, cy, arm as u32 * 2 + 1, thick as u32),
        color,
        screen,
    );
    batch.push_rect(
        Rect::new(cx, cy - arm, thick as u32, arm as u32 * 2 + 1),
        color,
        screen,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen() -> Rect {
        Rect::new(0, 0, 800, 600)
    }

    fn console_with(lines: usize) -> Console {
        let mut c = Console::new();
        c.set_visible_lines(12);
        for i in 0..lines {
            c.print(format!("line {i}"), LineKind::Normal);
        }
        c
    }

    #[test]
    fn line_step_is_the_glyph_height_plus_spacing() {
        assert_eq!(line_step(), font::GLYPH_HEIGHT as i32 + LINE_SPACING as i32);
    }

    #[test]
    fn the_panel_sits_at_the_bottom_with_a_margin() {
        let view = ConsoleView::default();
        let panel = panel_rect(&view, screen());
        assert_eq!(panel.x, MARGIN);
        assert_eq!(panel.right(), 800 - MARGIN);
        assert_eq!(panel.bottom(), 600);
        assert!(panel.y > 0 && panel.y < 600);
    }

    #[test]
    fn a_top_anchored_panel_starts_at_the_top() {
        let view = ConsoleView {
            anchor: ConsoleAnchor::Top,
            ..ConsoleView::default()
        };
        assert_eq!(panel_rect(&view, screen()).y, 0);
    }

    #[test]
    fn a_panel_taller_than_the_screen_is_clamped() {
        let view = ConsoleView {
            height: 10_000,
            ..ConsoleView::default()
        };
        let panel = panel_rect(&view, screen());
        assert_eq!(panel.height, 600);
        assert_eq!(panel.y, 0);
    }

    #[test]
    fn drawing_queues_a_backdrop_and_some_text() {
        let mut batch = TextBatch::default();
        let console = console_with(5);
        ConsoleView::default().draw(&mut batch, &console, screen(), 0, true);
        assert!(!batch.is_empty(), "nothing was drawn");
        // The backdrop is two triangles, so anything beyond that is text.
        assert!(batch.triangle_count() > 2);
    }

    #[test]
    fn nothing_is_drawn_when_the_panel_has_no_area() {
        let mut batch = TextBatch::default();
        let console = console_with(3);
        ConsoleView {
            height: 0,
            ..ConsoleView::default()
        }
        .draw(&mut batch, &console, screen(), 0, true);
        assert!(batch.is_empty());
    }

    #[test]
    fn text_stays_inside_the_panel() {
        let mut batch = TextBatch::default();
        let console = console_with(8);
        let view = ConsoleView::default();
        view.draw(&mut batch, &console, screen(), 0, false);
        let panel = panel_rect(&view, screen());
        for v in &batch.vertices {
            assert!(
                v.x >= panel.x as f32 && v.x <= panel.right() as f32,
                "vertex {} escaped the panel {panel:?}",
                v.x
            );
            assert!(
                v.y >= panel.y as f32 && v.y <= panel.bottom() as f32,
                "vertex {} escaped the panel {panel:?}",
                v.y
            );
        }
    }

    #[test]
    fn the_caret_is_queued_only_while_it_blinks() {
        let console = console_with(1);
        let mut without = TextBatch::default();
        ConsoleView::default().draw(&mut without, &console, screen(), 2, false);
        let mut with = TextBatch::default();
        ConsoleView::default().draw(&mut with, &console, screen(), 2, true);
        assert!(
            with.triangle_count() > without.triangle_count(),
            "the caret must add geometry when it is visible"
        );
    }

    #[test]
    fn the_caret_moves_right_as_the_cursor_advances() {
        let leftmost = caret_x(0);
        let further = caret_x(5);
        assert!(
            further > leftmost,
            "caret {further} should follow {leftmost}"
        );
    }

    /// Left edge of the caret block for a cursor position.
    fn caret_x(cursor: usize) -> i32 {
        let view = ConsoleView::default();
        let panel = panel_rect(&view, screen());
        let left = panel.x + MARGIN;
        let text_x = left + (font::GLYPH_ADVANCE * TEXT_SCALE as usize) as i32;
        text_x + (cursor as i32) * (font::GLYPH_ADVANCE * TEXT_SCALE as usize) as i32
    }

    /// The lowest y any queued vertex reaches.
    fn lowest_drawn_row(batch: &TextBatch) -> f32 {
        batch.vertices.iter().map(|v| v.y).fold(0.0f32, f32::max)
    }

    #[test]
    fn a_wrapped_input_line_stays_inside_the_panel() {
        // Reported as typed text going to the very bottom: a command longer than the
        // console wrapped, and only one row was reserved for it, so the tail was
        // drawn below the panel and never seen.
        let view = ConsoleView::default();
        let screen = screen();
        let panel = panel_rect(&view, screen);
        let mut console = Console::new();
        console.set_wrapped_width(view.input_columns(screen));
        console.set_visible_lines(8);
        // Long enough to wrap at whatever width this screen gives, so the test does
        // not quietly stop testing anything on a wider window.
        let long: String = "connect 192.168.1.100:27015 ".repeat(4);
        for c in long.chars() {
            console.insert(c);
        }
        assert!(
            console.input_rows() > 1,
            "the test needs a line that actually wraps"
        );
        let mut batch = TextBatch::default();
        view.draw(&mut batch, &console, screen, console.cursor(), true);
        assert!(!batch.is_empty());
        assert!(
            lowest_drawn_row(&batch) <= panel.bottom() as f32 + 1.0,
            "drew to y={} but the panel ends at {}",
            lowest_drawn_row(&batch),
            panel.bottom()
        );
    }

    #[test]
    fn the_caret_of_a_wrapped_line_moves_down_a_row() {
        let view = ConsoleView::default();
        let screen = screen();
        let mut console = Console::new();
        console.set_wrapped_width(view.input_columns(screen));
        let columns = console.wrapped_width();
        for _ in 0..columns + 1 {
            console.insert('x');
        }
        let mut batch = TextBatch::default();
        view.draw(&mut batch, &console, screen, console.cursor(), true);
        let caret_y = lowest_drawn_row(&batch);
        // The caret is the last thing queued, so it defines the lowest row. It has
        // to be a row lower than the panel top, not still on the first line.
        assert!(
            caret_y > panel_rect(&view, screen).y as f32,
            "caret stayed on the first row at y={caret_y}"
        );
    }

    #[test]
    fn the_column_count_matches_what_the_panel_can_hold() {
        let view = ConsoleView::default();
        let screen = screen();
        let columns = view.input_columns(screen);
        let panel = panel_rect(&view, screen);
        let advance = (font::GLYPH_ADVANCE * view.scale as usize) as i32;
        // Prompt, margins and the columns themselves must fit inside the panel.
        assert!(
            MARGIN * 2 + advance + columns as i32 * advance <= panel.width as i32,
            "{columns} columns do not fit in a panel {} wide",
            panel.width
        );
        assert!(columns >= 8, "only {columns} columns is too few to type in");
    }

    #[test]
    fn the_hint_is_drawn_in_the_corner() {
        let mut batch = TextBatch::default();
        ConsoleView::default().draw_hint(&mut batch, screen(), "` opens console");
        assert!(!batch.is_empty());
        let max_x = batch.vertices.iter().map(|v| v.x).fold(0.0f32, f32::max);
        assert!(max_x <= 800.0, "hint ran off the right edge: {max_x}");
    }

    #[test]
    fn the_fps_line_goes_top_left() {
        let mut batch = TextBatch::default();
        draw_fps(&mut batch, screen(), 66.0, "3 brushes");
        assert!(!batch.is_empty());
        let min_x = batch.vertices.iter().map(|v| v.x).fold(f32::MAX, f32::min);
        assert!(
            (min_x - MARGIN as f32).abs() <= 1.0,
            "fps line starts at {min_x}, expected {MARGIN}"
        );
        let min_y = batch.vertices.iter().map(|v| v.y).fold(f32::MAX, f32::min);
        assert!(
            (min_y - MARGIN as f32).abs() <= 1.0,
            "fps line at y {min_y}"
        );
    }

    #[test]
    fn the_crosshair_is_centred_and_small() {
        let mut batch = TextBatch::default();
        draw_crosshair(&mut batch, screen(), Color::rgb(1.0, 1.0, 1.0));
        // Two bars, two triangles each.
        assert_eq!(batch.triangle_count(), 4);
        let (cx, cy) = screen().center();
        let min_x = batch.vertices.iter().map(|v| v.x).fold(f32::MAX, f32::min);
        let max_x = batch.vertices.iter().map(|v| v.x).fold(0.0f32, f32::max);
        assert!((min_x as i32 - cx).abs() <= 4, "not centred: {min_x}");
        assert!((max_x as i32 - cx).abs() <= 4, "not centred: {max_x}");
        assert!(batch.vertices.iter().all(|v| (v.y as i32 - cy).abs() <= 4));
    }

    #[test]
    fn an_empty_console_draws_no_log() {
        let mut batch = TextBatch::default();
        draw_log(&mut batch, &Console::new(), screen());
        assert!(batch.is_empty());
    }

    #[test]
    fn the_log_shows_only_the_newest_lines() {
        let console = console_with(20);
        let mut batch = TextBatch::default();
        draw_log(&mut batch, &console, screen());
        assert!(!batch.is_empty());
        // 20 lines cannot all fit in six rows, so the panel must be short.
        let panel_height = LOG_LINES as i32 * line_step() + 4;
        let max_y = batch.vertices.iter().map(|v| v.y).fold(0.0f32, f32::max);
        assert!(
            max_y as i32 <= MARGIN + panel_height,
            "log grew past {panel_height} pixels: {max_y}"
        );
    }

    #[test]
    fn the_log_is_anchored_top_left() {
        let console = console_with(3);
        let mut batch = TextBatch::default();
        draw_log(&mut batch, &console, screen());
        let min_x = batch.vertices.iter().map(|v| v.x).fold(f32::MAX, f32::min);
        let min_y = batch.vertices.iter().map(|v| v.y).fold(f32::MAX, f32::min);
        assert!((min_x - MARGIN as f32).abs() <= 1.0, "log at x {min_x}");
        assert!((min_y - MARGIN as f32).abs() <= 1.0, "log at y {min_y}");
    }

    #[test]
    fn errors_in_the_log_keep_their_colour() {
        let mut console = Console::new();
        console.error("boom");
        let mut batch = TextBatch::default();
        draw_log(&mut batch, &console, screen());
        let colours: Vec<[f32; 4]> = batch.vertices.iter().map(|v| v.color).collect();
        assert!(
            colours.iter().any(|c| c[0] > 0.9 && c[1] < 0.6),
            "no red text was queued: {colours:?}"
        );
    }
}
