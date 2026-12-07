//! Drawing the menu with the 2D overlay.
//!
//! [`crate::menu::Menu`] decides which row is selected and what activating it
//! means; this turns that into geometry on the same [`TextBatch`] the console
//! uses, so both appear in one overlay pass. Keeping layout here rather than in
//! the menu state means a test can assert where things landed without a GPU.
//!
//! The batch is allocated by whoever hosts us and handed in, because the overlay
//! pipeline that uploads it belongs to the engine. What goes into it is ours.
//!
//! # Why the backdrop is drawn here
//!
//! The main menu has to be visible before any map is loaded, so there is no world
//! behind it to dim: the renderer clears to the sky and stops. That would leave a
//! flat colour behind the panel, which reads as a crash rather than as a menu. So
//! the menu paints its own sky, as bands of colour over the whole client area,
//! and lets them drift with the host's clock.
//!
//! It is drawn as bands rather than as a texture because the overlay batch only
//! knows how to push flat rectangles, and because a gradient that recomputes from
//! the clock costs nothing per frame and cannot go stale between two hosts.

use crate::menu::{Menu, Screen};
use engine::core::cvar::CvarSystem;
use engine::render::font;
use engine::render::hud::{palette, Color, Rect, TextBatch};

/// Font scale for menu text.
pub const TEXT_SCALE: u32 = 1;

/// Font scale for the game's name on the main page.
pub const TITLE_SCALE: u32 = 3;

/// Blank space between the panel border and its contents.
pub const PADDING: i32 = 8;

/// Blank space between menu rows.
pub const ROW_SPACING: i32 = 4;

/// Blank space between the row label and its value column.
pub const VALUE_GUTTER: i32 = 16;

/// Heading at the top of the panel, on the pages that are not the main one.
pub const TITLE: &str = "REAL ENGINE";

/// The game's name, drawn large on the main page.
pub const GAME_TITLE: &str = "REAL ENGINE";

/// Version line under the title on the main page.
pub const SUBTITLE: &str = "VERSION 0.1.0";

/// How many horizontal bands the painted sky is built from.
///
/// Enough that the gradient does not band visibly on its own, few enough that the
/// main menu costs nothing to draw. The count is a constant rather than a function
/// of the window height because the bands are sized in pixels and the panel has to
/// stay the same size whatever the resolution.
pub const SKY_BANDS: i32 = 24;

/// How fast the clouds drift, in cycles per second.
///
/// Slow on purpose: this is a background for reading a menu, not a screensaver.
/// A faster drift pulls the eye off the text the player is trying to read.
pub const SKY_SPEED: f32 = 0.03;

/// How far the clouds shift sideways at the fastest, in pixels.
///
/// Bounded by hand rather than derived from the screen size, so the sky on a 4K
/// display does not slide a cloud off the edge and leave half of it static.
pub const SKY_DRIFT: f32 = 48.0;

/// Heading at the top of a page, chosen from which page it is.
fn title_for(screen: Screen) -> &'static str {
    match screen {
        Screen::Main => GAME_TITLE,
        Screen::Maps => "CHOOSE A MAP",
        Screen::Settings => "SETTINGS",
        Screen::Pause => "PAUSED",
    }
}

/// The line under the heading.
fn subtitle_for(screen: Screen) -> &'static str {
    match screen {
        Screen::Main => SUBTITLE,
        Screen::Maps => "Enter to choose, Back to return",
        Screen::Settings => "Left and Right to change a value",
        Screen::Pause => SUBTITLE,
    }
}

/// Pixels one menu row occupies.
pub fn row_step() -> i32 {
    font::line_height(TEXT_SCALE) as i32 + ROW_SPACING
}

/// Pixels one line of body text occupies, used for the title and hint.
pub fn line_step() -> i32 {
    font::line_height(TEXT_SCALE) as i32
}

/// Layout for one menu frame.
#[derive(Clone, Copy, Debug)]
pub struct MenuView {
    /// Font scale for rows.
    pub scale: u32,
}

impl Default for MenuView {
    fn default() -> Self {
        MenuView { scale: TEXT_SCALE }
    }
}

impl MenuView {
    /// The rows the panel has to fit, which is not the same as the rows in the menu.
    ///
    /// The map page draws its list instead of menu rows, and the main page puts the
    /// title above the panel rather than inside it, so both contribute a count that
    /// [`Self::panel_rect`] can size against.
    fn row_count(&self, menu: &Menu) -> usize {
        match menu.screen() {
            Screen::Maps => menu.maps().len(),
            _ => menu.items().len(),
        }
    }

    /// The panel rectangle for `menu` on a `screen`-sized client area.
    ///
    /// Sized from the text so a long hint or a wide value cannot be clipped, then
    /// clamped to the screen so a tiny window shows a usable panel rather than one
    /// hanging off the edge. A screen with no area yields an empty rectangle,
    /// which [`Self::draw`] treats as "nothing to draw".
    pub fn panel_rect(&self, menu: &Menu, sys: &CvarSystem, screen: Rect) -> Rect {
        let title = title_for(menu.screen());
        let mut label_width: u32 = font::text_width(title, self.scale);
        let mut value_width: u32 = 0;
        for item in menu.items() {
            label_width = label_width.max(font::text_width(item.label, self.scale));
            if let Some(value) = menu.item_value(item, sys) {
                value_width = value_width.max(font::text_width(&value, self.scale));
            }
        }
        for name in menu.maps() {
            label_width = label_width.max(font::text_width(name, self.scale));
        }
        // The hint belongs to the highlighted row and can change at any time, so
        // the panel has to be wide enough for the longest one on its own.
        let hint_width = font::text_width(menu.hint(), self.scale);

        let content = (label_width as i32)
            .max(label_width as i32 + VALUE_GUTTER + value_width as i32)
            .max(hint_width as i32);
        let width = (content + PADDING * 2).max(1) as u32;
        // A page with no rows still needs room for its heading, subtitle and hint,
        // or the player is shown an empty box and told nothing.
        let rows = self.row_count(menu).max(1) as i32;
        let height = (PADDING * 2
            + line_step()
            + self.subtitle_step(menu)
            + rows * row_step()
            + line_step())
        .max(1) as u32;

        let width = width.min(screen.width);
        let height = height.min(screen.height);
        screen.centered(width, height)
    }

    /// Pixels the subtitle line takes under the heading, or zero when there is none.
    fn subtitle_step(&self, menu: &Menu) -> i32 {
        let subtitle = subtitle_for(menu.screen());
        if subtitle.is_empty() {
            0
        } else {
            line_step() + ROW_SPACING
        }
    }

    /// Queue the menu onto `batch`.
    ///
    /// `time` is the host's clock in seconds and only the backdrop moves with it; the
    /// panel itself is still every frame, so a host that stops drawing does not leave
    /// a stale menu on screen either.
    ///
    /// The screen is painted first so the panel reads as the focused thing, then the
    /// panel, then the rows. Nothing is drawn when either the screen or the panel has
    /// no area, which is what a minimised window looks like.
    pub fn draw(
        &self,
        batch: &mut TextBatch,
        menu: &Menu,
        sys: &CvarSystem,
        screen: Rect,
        time: f32,
    ) {
        if screen.width == 0 || screen.height == 0 {
            return;
        }
        if menu.screen() != Screen::Maps && menu.items().is_empty() {
            return;
        }
        self.draw_sky(batch, screen, time, menu.screen());
        let panel = self.panel_rect(menu, sys, screen);
        if panel.width == 0 || panel.height == 0 {
            return;
        }

        batch.push_rect(panel, palette::PANEL, panel);
        batch.push_frame(panel.inset(1), palette::BORDER, 1, panel);

        let left = panel.x + PADDING;
        let mut y = panel.y + PADDING;
        batch.push_text(
            title_for(menu.screen()),
            left,
            y,
            self.scale,
            palette::TEXT,
            panel,
        );
        y += line_step();
        let subtitle = subtitle_for(menu.screen());
        if !subtitle.is_empty() {
            y += ROW_SPACING;
            batch.push_text(subtitle, left, y, self.scale, palette::TEXT_DIM, panel);
            y += line_step();
        }

        if menu.screen() == Screen::Maps {
            y = self.draw_map_list(batch, menu, panel, left, y);
        } else {
            y = self.draw_rows(batch, menu, sys, panel, left, y);
        }

        if y + font::line_height(self.scale) as i32 <= panel.bottom() {
            batch.push_text(menu.hint(), left, y, self.scale, palette::TEXT_DIM, panel);
        }
    }

    /// Queue the rows of a page that has them, returning the y below the last one.
    fn draw_rows(
        &self,
        batch: &mut TextBatch,
        menu: &Menu,
        sys: &CvarSystem,
        panel: Rect,
        left: i32,
        mut y: i32,
    ) -> i32 {
        let step = row_step();
        for (index, item) in menu.items().iter().enumerate() {
            if y + font::line_height(self.scale) as i32 > panel.bottom() {
                break;
            }
            let selected = index == menu.selected();

            if selected {
                // A highlight bar across the full row width reads more clearly
                // than a colour change alone.
                let bar = Rect::new(panel.x + 1, y - 1, panel.width.saturating_sub(2), step as u32);
                batch.push_rect(bar, palette::HOVER, panel);
            }

            let label_color = if selected {
                palette::HIGHLIGHT
            } else {
                palette::TEXT_DIM
            };
            let marker_x = left;
            let text_x = marker_x + (font::GLYPH_ADVANCE * self.scale as usize) as i32;
            if selected {
                batch.push_text(">", marker_x, y, self.scale, palette::HIGHLIGHT, panel);
            }
            batch.push_text(item.label, text_x, y, self.scale, label_color, panel);

            if let Some(value) = menu.item_value(item, sys) {
                // Right-align the value against the panel edge so the numbers form
                // a column instead of floating at different depths.
                let width = font::text_width(&value, self.scale) as i32;
                let x = panel.right() - PADDING - width;
                batch.push_text(&value, x, y, self.scale, label_color, panel);
            }
            y += step;
        }
        y
    }

    /// Queue the map list, marking the chosen map as well as the highlighted one.
    ///
    /// The chosen map gets a tick rather than the highlight bar, because the bar is
    /// where the player's eyes are and two marks on one row would be ambiguous. The
    /// tick sits to the left of the name, in the column the `>` marker uses elsewhere.
    fn draw_map_list(
        &self,
        batch: &mut TextBatch,
        menu: &Menu,
        panel: Rect,
        left: i32,
        mut y: i32,
    ) -> i32 {
        let step = row_step();
        let text_x = left + (font::GLYPH_ADVANCE * self.scale as usize) as i32;
        let highlighted = menu.maps();
        let Some(cursor) = menu
            .highlighted_map()
            .and_then(|name| highlighted.iter().position(|m| m == name))
        else {
            return y;
        };
        for (index, name) in menu.maps().iter().enumerate() {
            if y + font::line_height(self.scale) as i32 > panel.bottom() {
                break;
            }
            let selected = index == cursor;
            if selected {
                let bar = Rect::new(panel.x + 1, y - 1, panel.width.saturating_sub(2), step as u32);
                batch.push_rect(bar, palette::HOVER, panel);
            }
            let color = if selected {
                palette::HIGHLIGHT
            } else if menu.chosen_map() == Some(name.as_str()) {
                palette::TEXT
            } else {
                palette::TEXT_DIM
            };
            if selected {
                batch.push_text(">", left, y, self.scale, palette::HIGHLIGHT, panel);
            } else if menu.chosen_map() == Some(name.as_str()) {
                batch.push_text("*", left, y, self.scale, palette::TEXT, panel);
            }
            batch.push_text(name, text_x, y, self.scale, color, panel);
            y += step;
        }
        y
    }

    /// Paint the backdrop: an animated sky on the main page, a dim on the others.
    ///
    /// The dim on a sub-page is what makes the panel the focused thing; the sky on the
    /// main page is the whole point, because there is no map behind it yet.
    fn draw_sky(&self, batch: &mut TextBatch, screen: Rect, time: f32, page: Screen) {
        if page != Screen::Main {
            batch.push_rect(screen, Color::rgba(0.0, 0.0, 0.0, 0.55), screen);
            return;
        }
        // The renderer clears to the sky and draws nothing when no map is loaded, so
        // a gradient over that clear is what the player sees. It is painted top to
        // bottom from the night at the zenith to a warmer horizon.
        let band = (screen.height as i32 / SKY_BANDS).max(1);
        for index in 0..SKY_BANDS {
            let top = index * band;
            if top >= screen.height as i32 {
                break;
            }
            let height = band.min(screen.bottom() - top) as u32;
            let colour = sky_band(index as f32 / SKY_BANDS as f32, time);
            let strip = Rect::new(screen.x, top, screen.width, height);
            batch.push_rect(strip, colour, screen);
        }
    }

    /// A hint about the menu keys, shown over the world while it is closed.
    pub fn draw_hint(&self, batch: &mut TextBatch, screen: Rect, text: &str) {
        let width = font::text_width(text, self.scale);
        let y = screen.bottom() - font::line_height(self.scale) as i32 - 8;
        batch.push_text(text, screen.right() - width as i32 - 8, y, self.scale, palette::TEXT_DIM, screen);
    }
}

/// The colour of one band of the painted sky.
///
/// `t` runs from 0 at the zenith to 1 at the bottom of the screen. `time` slides the
/// cloud layer sideways, so a still frame shows sky and a moving one shows weather.
///
/// The drift is a triangle wave rather than a sine because a sine spends most of its
/// time near its extremes, which looks like the clouds stopping and starting. A
/// triangle wave moves at a constant speed and reverses, which reads as wind.
pub fn sky_band(t: f32, time: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    // Zenith: near-black blue. Horizon: a dim warm grey. Deliberately dark, because
    // this is a background for white text and a bright sky would fight it.
    let zenith = [0.03, 0.04, 0.07];
    let horizon = [0.16, 0.17, 0.20];
    let cloud = 0.5 + 0.5 * triangle(time * SKY_SPEED + t * 2.0);
    let mut rgb = [0.0f32; 3];
    for channel in 0..3 {
        // The cloud lightens the band rather than replacing its colour, so the
        // gradient survives the animation.
        rgb[channel] = zenith[channel] + (horizon[channel] - zenith[channel]) * t
            + cloud * 0.02 * (1.0 - t);
    }
    Color::rgba(rgb[0], rgb[1], rgb[2], 1.0)
}

/// A triangle wave in `-1..1`, period one.
fn triangle(phase: f32) -> f32 {
    let phase = phase - phase.floor();
    if phase < 0.5 {
        4.0 * phase - 1.0
    } else {
        3.0 - 4.0 * phase
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::core::cvar::{ConVar, CVarFlags, CvarSystem};
    use crate::menu::{Menu, MenuAction, MenuItem};

    /// Vertices queued by one filled rectangle.
    ///
    /// [`TextBatch::push_rect`] emits four corners and indexes them as two
    /// triangles, so a quad is four vertices.
    const RECT_VERTICES: usize = 4;

    fn screen() -> Rect {
        Rect::new(0, 0, 800, 600)
    }

    fn registry() -> CvarSystem {
        let mut sys = CvarSystem::new();
        for (name, default) in [
            ("sensitivity", "50"),
            ("fov", "90"),
            ("cl_grabcursor", "1"),
            ("cl_showfps", "0"),
        ] {
            sys.register(ConVar::new(name, default, CVarFlags::NONE, "menu"));
        }
        sys
    }

    fn small_menu() -> Menu {
        Menu::from_items(vec![
            MenuItem {
                label: "Play",
                hint: "start the game",
                action: MenuAction::Resume,
            },
            MenuItem {
                label: "Sensitivity",
                hint: "turn rate",
                action: MenuAction::AdjustCvar {
                    name: "sensitivity",
                    step: 5.0,
                    min: 10.0,
                    max: 200.0,
                },
            },
        ])
    }

    fn long_label(n: usize) -> &'static str {
        // A leaked label keeps the `&'static str` the menu rows require, which is
        // fine for a test fixture and avoids widening MenuItem to a String.
        Box::leak("x".repeat(n).into_boxed_str())
    }

    /// Vertices belonging to the panel and its contents, skipping the screen dim
    /// and the panel fill that `draw` queues first.
    ///
    /// Those two quads deliberately cover more than the panel, so a containment
    /// check over every vertex would always fail.
    fn panel_vertices(batch: &TextBatch) -> &[engine::render::hud::TextVertex] {
        &batch.vertices[RECT_VERTICES * 2..]
    }

    /// The y of the selection highlight bar, found by its colour.
    fn highlight_y(batch: &TextBatch) -> Option<i32> {
        let bar = palette::HOVER.to_array();
        batch
            .vertices
            .iter()
            .find(|v| v.color == bar)
            .map(|v| v.y as i32)
    }

    #[test]
    fn row_step_is_the_glyph_height_plus_spacing() {
        assert_eq!(row_step(), font::GLYPH_HEIGHT as i32 + ROW_SPACING);
    }

    #[test]
    fn the_panel_is_centred_on_the_screen() {
        let menu = small_menu();
        let sys = registry();
        let panel = MenuView::default().panel_rect(&menu, &sys, screen());
        let (cx, cy) = screen().center();
        let pc = panel.center();
        assert_eq!(pc.0, cx, "panel off-centre horizontally");
        assert_eq!(pc.1, cy, "panel off-centre vertically");
    }

    #[test]
    fn the_panel_is_taller_for_more_rows() {
        let sys = registry();
        let view = MenuView::default();
        let two = view.panel_rect(&small_menu(), &sys, screen());
        let mut many = small_menu();
        many = Menu::from_items(many.items().repeat(4).to_vec());
        let eight = view.panel_rect(&many, &sys, screen());
        assert!(eight.height > two.height, "rows did not grow the panel");
    }

    #[test]
    fn the_panel_widens_for_a_longer_label() {
        let sys = registry();
        let view = MenuView::default();
        let narrow = view.panel_rect(&small_menu(), &sys, screen());
        let wide = Menu::from_items(vec![MenuItem {
            label: "A Very Long Menu Row Label Indeed",
            hint: "",
            action: MenuAction::Resume,
        }]);
        let wider = view.panel_rect(&wide, &sys, screen());
        assert!(wider.width > narrow.width, "label did not widen the panel");
    }

    #[test]
    fn the_panel_widens_for_the_hint_of_the_selected_row() {
        let sys = registry();
        let view = MenuView::default();
        let with_hint = Menu::from_items(vec![MenuItem {
            label: "Short",
            hint: "an extremely long explanation of what this row does",
            action: MenuAction::Resume,
        }]);
        let without = Menu::from_items(vec![MenuItem {
            label: "Short",
            hint: "short",
            action: MenuAction::Resume,
        }]);
        let with_hint = view.panel_rect(&with_hint, &sys, screen());
        let without = view.panel_rect(&without, &sys, screen());
        assert!(
            with_hint.width > without.width,
            "the hint must fit without being clipped"
        );
    }

    #[test]
    fn the_panel_widens_for_a_wider_value() {
        let mut sys = registry();
        let view = MenuView::default();
        let menu = Menu::from_items(vec![
            MenuItem {
                label: "Play",
                hint: "",
                action: MenuAction::Resume,
            },
            MenuItem {
                label: "Field of View",
                hint: "",
                action: MenuAction::AdjustCvar {
                    name: "fov",
                    step: 10.0,
                    min: 60.0,
                    max: 110.0,
                },
            },
        ]);
        sys.find_mut("fov").unwrap().try_set("110");
        let two_digit = view.panel_rect(&menu, &sys, screen());
        sys.find_mut("fov").unwrap().try_set("1000");
        let four_digit = view.panel_rect(&menu, &sys, screen());
        assert!(
            four_digit.width > two_digit.width,
            "the value column did not grow"
        );
    }

    #[test]
    fn a_panel_wider_than_the_screen_is_clamped() {
        let sys = registry();
        let menu = Menu::from_items(vec![MenuItem {
            label: long_label(500),
            hint: "",
            action: MenuAction::Resume,
        }]);
        let panel = MenuView::default().panel_rect(&menu, &sys, screen());
        assert_eq!(panel.width, 800, "panel ran off an 800px screen");
        assert!(panel.width <= screen().width);
        assert_eq!(panel.center(), screen().center(), "still centred");
    }

    #[test]
    fn drawing_queues_a_dim_a_panel_and_rows() {
        let mut batch = TextBatch::default();
        let menu = small_menu();
        let sys = registry();
        MenuView::default().draw(&mut batch, &menu, &sys, screen(), 0.0);
        assert!(!batch.is_empty(), "nothing was drawn");
        // The dim covers the whole screen, the panel, one bar, then text. Two
        // rows of text is many more triangles than the three filled rectangles.
        assert!(
            batch.triangle_count() > 6,
            "only {} triangles queued",
            batch.triangle_count()
        );
    }

    #[test]
    fn the_dim_covers_the_whole_screen() {
        let mut batch = TextBatch::default();
        let menu = small_menu();
        let sys = registry();
        MenuView::default().draw(&mut batch, &menu, &sys, screen(), 0.0);
        // The dim is the first quad, so its four corners are the screen edges.
        // `right` and `bottom` are exclusive, so the far corner sits on them.
        let dim = &batch.vertices[..RECT_VERTICES];
        let corners: Vec<(i32, i32)> = dim.iter().map(|v| (v.x as i32, v.y as i32)).collect();
        assert!(corners.contains(&(0, 0)), "dim missed the top left: {corners:?}");
        assert!(
            corners.contains(&(800, 600)),
            "dim missed the far corner: {corners:?}"
        );
    }

    #[test]
    fn a_zero_sized_screen_draws_nothing() {
        let mut batch = TextBatch::default();
        let menu = small_menu();
        let sys = registry();
        // A minimised window reports a client area of zero; the menu must not
        // leave stray geometry behind at the origin.
        MenuView::default().draw(&mut batch, &menu, &sys, Rect::new(0, 0, 0, 0), 0.0);
        assert!(batch.is_empty(), "drew into a zero-sized screen");
    }

    #[test]
    fn an_empty_menu_draws_nothing() {
        let mut batch = TextBatch::default();
        let sys = registry();
        let menu = Menu::from_items(Vec::new());
        MenuView::default().draw(&mut batch, &menu, &sys, screen(), 0.0);
        assert!(batch.is_empty());
    }

    #[test]
    fn the_selection_bar_moves_with_the_highlighted_row() {
        let sys = registry();
        let view = MenuView::default();
        let mut menu = small_menu();
        let mut batch = TextBatch::default();
        view.draw(&mut batch, &menu, &sys, screen(), 0.0);
        let first = highlight_y(&batch).expect("a selection bar");

        batch.clear();
        menu.move_selection(1);
        view.draw(&mut batch, &menu, &sys, screen(), 0.0);
        let second = highlight_y(&batch).expect("a selection bar");

        assert!(
            second > first,
            "the bar stayed at y {first} instead of {second}"
        );
        assert_eq!(second - first, row_step(), "rows are one step apart");
    }

    #[test]
    fn a_selection_bar_exists_inside_the_panel_for_every_row() {
        let sys = registry();
        let view = MenuView::default();
        let mut menu = small_menu();
        for index in 0..menu.items().len() {
            menu.move_selection(index as i32);
            let mut batch = TextBatch::default();
            view.draw(&mut batch, &menu, &sys, screen(), 0.0);
            let bar = highlight_y(&batch).expect("a selection bar");
            let panel = view.panel_rect(&menu, &sys, screen());
            assert!(
                bar >= panel.y && bar <= panel.bottom(),
                "the bar for row {index} sits at {bar}, outside {panel:?}"
            );
        }
    }

    #[test]
    fn a_value_is_drawn_for_the_cvar_row_and_not_for_a_plain_action() {
        let sys = registry();
        let menu = small_menu();
        let view = MenuView::default();
        assert_eq!(menu.items()[0].value(&sys), None);
        assert_eq!(menu.items()[1].value(&sys).as_deref(), Some("50"));

        // The value column is right-aligned, so nothing inside the panel may spill
        // past its edge.
        let mut batch = TextBatch::default();
        view.draw(&mut batch, &menu, &sys, screen(), 0.0);
        let panel = view.panel_rect(&menu, &sys, screen());
        for v in panel_vertices(&batch) {
            assert!(
                v.x >= panel.x as f32 && v.x <= panel.right() as f32,
                "vertex {} escaped the panel {panel:?}",
                v.x
            );
        }
    }

    #[test]
    fn nothing_inside_the_panel_is_drawn_above_or_below_it() {
        let sys = registry();
        let menu = small_menu();
        let view = MenuView::default();
        let panel = view.panel_rect(&menu, &sys, screen());
        let mut batch = TextBatch::default();
        view.draw(&mut batch, &menu, &sys, screen(), 0.0);

        assert!(!panel_vertices(&batch).is_empty(), "no panel content at all");
        for v in panel_vertices(&batch) {
            assert!(
                v.y >= panel.y as f32 && v.y <= panel.bottom() as f32,
                "vertex {} escaped the panel vertically {panel:?}",
                v.y
            );
        }
    }

    #[test]
    fn the_hint_line_stays_inside_the_panel() {
        let sys = registry();
        let menu = Menu::from_items(vec![MenuItem {
            label: "Play",
            hint: "a hint long enough to matter",
            action: MenuAction::Resume,
        }]);
        let view = MenuView::default();
        let panel = view.panel_rect(&menu, &sys, screen());
        let mut batch = TextBatch::default();
        view.draw(&mut batch, &menu, &sys, screen(), 0.0);
        let max_y = panel_vertices(&batch)
            .iter()
            .map(|v| v.y)
            .fold(0.0f32, f32::max);
        assert!(
            max_y <= panel.bottom() as f32,
            "text reached y {max_y}, past the panel bottom {}",
            panel.bottom()
        );
    }

    #[test]
    fn the_closed_menu_hint_sits_in_the_corner() {
        let mut batch = TextBatch::default();
        MenuView::default().draw_hint(&mut batch, screen(), "ESC menu");
        assert!(!batch.is_empty());
        let max_x = batch.vertices.iter().map(|v| v.x).fold(0.0f32, f32::max);
        assert!(max_x <= 800.0, "hint ran off the right edge: {max_x}");
    }
}