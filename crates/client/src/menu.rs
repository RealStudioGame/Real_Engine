//! The pause menu: a list of items the player walks with the arrow keys and
//! activates with Enter.
//!
//! This lives in the client module because that is where a menu belongs: it is
//! client state, it is driven by player input, and the launcher that hosts us
//! has no business knowing what rows we show. The launcher reaches it only
//! through the C ABI at the bottom of this crate.
//!
//! Like the console it owns no pixels: it decides what is selected and what
//! activating an item means, and [`crate::menu_view`] turns that into geometry.
//! Splitting it this way means the navigation rules are testable without a GPU,
//! which is where the awkward cases live (wrapping, clamping at the ends of a
//! slider, a slider that must not wrap to its minimum).
//!
//! The cvar system is passed in rather than reached for globally so the rules
//! can be exercised against a private registry: the game passes the process-wide
//! one, tests pass their own, and neither has to care what the other is doing.
//!
//! The rows are engine cvars, not client ones, so the values behind them are
//! read through the host's `CvarSystem` rather than any registry of our own: a
//! statically linked copy of the engine in this DLL would be a second, empty
//! registry, and a slider that silently did nothing would look exactly like one
//! that was already at its limit.

use engine::core::cvar::CvarSystem;

/// Which page of the menu is showing.
///
/// A single flat list cannot be a game menu: the settings and the map list are different
/// lengths with different rules, and flattening them means walking past eight sliders to
/// reach Quit. Pages also give Back somewhere to go, which is what makes a menu feel like
/// a menu rather than a list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    /// The page the game opens on: play, maps, settings, quit.
    #[default]
    Main,
    /// The maps the host found in its map folder.
    Maps,
    /// Sensitivity, field of view, rain, and the rest of it.
    Settings,
    /// The page shown while a level is running.
    Pause,
}

impl Screen {
    /// The page to go back to.
    ///
    /// Everything leads back to the main page, including the pause menu; whether that also
    /// closes the menu is [`Self::back_closes_menu`]'s business rather than this one's.
    pub fn back(self) -> Screen {
        Screen::Main
    }

    /// Whether going back from this page should close the menu instead.
    ///
    /// Only the pause menu closes, because it was opened over a running level and the
    /// player expects Escape to hand the level back.
    pub fn back_closes_menu(self) -> bool {
        self == Screen::Pause
    }
}

/// What activating a menu item does.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MenuAction {
    /// Close the menu and hand control back to the player.
    Resume,
    /// Leave the game.
    Quit,
    /// Open the developer console.
    OpenConsole,
    /// Flip a boolean cvar between `0` and `1`.
    ToggleCvar(&'static str),
    /// Add `step` to a numeric cvar, clamped to `min..=max`.
    AdjustCvar {
        name: &'static str,
        step: f32,
        min: f32,
        max: f32,
    },
    /// Load the map that is currently chosen and start playing.
    Play,
    /// Switch to another screen.
    Goto(Screen),
    /// Go back one screen, which for the pause menu means closing it.
    Back,
}

impl MenuAction {
    /// The cvar this action edits, if it edits one.
    pub fn cvar(&self) -> Option<&'static str> {
        match self {
            MenuAction::ToggleCvar(name) => Some(name),
            MenuAction::AdjustCvar { name, .. } => Some(name),
            _ => None,
        }
    }
}

/// One line of the menu.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuItem {
    /// Text shown in the list.
    pub label: &'static str,
    /// Explanation shown at the bottom of the panel while this item is selected.
    pub hint: &'static str,
    /// What Enter does.
    pub action: MenuAction,
}

impl MenuItem {
    /// The row's right-hand value, read from `sys`.
    ///
    /// Actions have nothing to display, so they return `None`.
    pub fn value(&self, sys: &CvarSystem) -> Option<String> {
        match self.action {
            MenuAction::ToggleCvar(name) => {
                let on = sys.get_bool(name);
                Some(if on { "on".into() } else { "off".into() })
            }
            MenuAction::AdjustCvar { name, .. } => {
                let value = sys.get_f32(name);
                // Whole numbers read as `90`, not `90.0`, which is what a player
                // scanning the list expects from a field-of-view row.
                if value.fract().abs() < f32::EPSILON {
                    Some(format!("{value:.0}"))
                } else {
                    Some(format!("{value:.1}"))
                }
            }
            _ => None,
        }
    }
}

/// What the caller has to do after [`Menu::activate`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuOutcome {
    /// Nothing changed.
    None,
    /// A cvar changed and the panel needs repainting.
    Changed,
    /// Close the menu.
    Resume,
    /// Open the console.
    OpenConsole,
    /// Leave the game.
    Quit,
    /// Load the chosen map and start playing.
    Play,
    /// A map was picked; the host does nothing yet and the menu returns to the main page.
    ChoseMap,
}

/// Navigation state for the menu.
#[derive(Clone, Debug)]
pub struct Menu {
    /// Which page is showing.
    screen: Screen,
    /// The rows of each page, with the highlight each one was left on.
    ///
    /// The highlight lives here rather than in a single `selected` because the pages
    /// have different lengths: with one shared highlight, opening the settings page
    /// from row 4 of the main page lands on row 4 of a list whose meaning is
    /// unrelated, and walking back drops the player somewhere they did not leave.
    /// Keying the rows by page means each page remembers its own place.
    pages: Vec<Page>,
    /// Where in `pages` the current screen is.
    current: usize,
    open: bool,
    /// Maps the host told us about, in the order it found them.
    maps: Vec<String>,
    /// Which of `maps` the highlight is on.
    map_cursor: usize,
    /// Which of `maps` is chosen, or `None` while nothing has been picked.
    chosen: Option<usize>,
}

/// One page of the menu: its rows and where the highlight is.
#[derive(Clone, Debug)]
struct Page {
    screen: Screen,
    items: Vec<MenuItem>,
    selected: usize,
}

impl Page {
    /// A page over `items`, starting with the highlight on the first row.
    fn new(screen: Screen, items: Vec<MenuItem>) -> Self {
        Page {
            screen,
            items,
            selected: 0,
        }
    }

    /// Keep the highlight on a row that exists.
    ///
    /// Called after a page's rows change underneath it. A page whose rows went away
    /// entirely leaves the highlight at zero, which reads as "nothing selected" and is
    /// what an empty list should say.
    fn clamp(&mut self) {
        if self.items.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.items.len() {
            self.selected = self.items.len() - 1;
        }
    }
}

impl Default for Menu {
    fn default() -> Self {
        Menu {
            screen: Screen::Main,
            pages: vec![
                Page::new(Screen::Main, default_items(Screen::Main)),
                // The map page holds no rows: the map list is its content, and the
                // highlight walks `maps` instead. It is still a page so that switching
                // to it, and the tests that check it, go through one code path.
                Page::new(Screen::Maps, Vec::new()),
                Page::new(Screen::Settings, default_items(Screen::Settings)),
                Page::new(Screen::Pause, default_items(Screen::Pause)),
            ],
            current: 0,
            open: false,
            maps: Vec::new(),
            map_cursor: 0,
            chosen: None,
        }
    }
}

impl Menu {
    /// A menu over the default items.
    pub fn new() -> Self {
        Self::default()
    }

    /// A menu over a caller-supplied list of rows.
    ///
    /// The shipped rows are [`default_items`], but a test or a future mode may
    /// want its own list without having to fake the cvar registry the rows point
    /// at. The list lands on the pause page, because that is the page a caller
    /// supplying rows is describing.
    pub fn from_items(items: Vec<MenuItem>) -> Self {
        let mut menu = Menu {
            screen: Screen::Pause,
            pages: vec![Page::new(Screen::Pause, items)],
            current: 0,
            open: false,
            maps: Vec::new(),
            map_cursor: 0,
            chosen: None,
        };
        menu.page_mut().clamp();
        menu
    }

    /// The page that is showing.
    fn page(&self) -> &Page {
        // `current` is only ever set from a `screen` that exists in `pages`, and this
        // fallback keeps that true even for a caller-supplied menu that lacked one.
        self.pages
            .get(self.current)
            .or_else(|| self.pages.first())
            .expect("a menu always has a page")
    }

    /// The page that is showing, mutably.
    fn page_mut(&mut self) -> &mut Page {
        let index = self.current.min(self.pages.len().saturating_sub(1));
        &mut self.pages[index]
    }

    /// Which page is showing.
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// Show a page, putting its highlight back where the player left it.
    ///
    /// A page the menu does not have is not shown: falling back to the main page means
    /// a key that arrives out of order lands somewhere coherent rather than on nothing.
    pub fn go_to(&mut self, screen: Screen) {
        let Some(index) = self.pages.iter().position(|page| page.screen == screen) else {
            // A page the menu does not have is not shown. Falling back to the main
            // page is only possible when there is one: a caller-supplied menu with
            // no main page must not recurse looking for it.
            if self.pages.iter().any(|page| page.screen == Screen::Main) {
                self.go_to(Screen::Main);
            }
            return;
        };
        self.current = index;
        self.screen = screen;
        self.page_mut().clamp();
    }

    /// The maps the host told us about.
    pub fn maps(&self) -> &[String] {
        &self.maps
    }

    /// Replace the map list, keeping the chosen map if it is still there.
    ///
    /// The host rescans its map folder on every reload, so a map that has been renamed or
    /// deleted must not leave the player holding an index that points somewhere else. The
    /// old choice is resolved by name for exactly that reason.
    pub fn set_maps(&mut self, maps: Vec<String>) {
        let previous = self
            .chosen
            .and_then(|index| self.maps.get(index))
            .cloned();
        self.maps = maps;
        // Fall back to the first map rather than to nothing: a player who opens Play
        // should not be told there is no game on offer because the map they had before was
        // deleted.
        self.chosen = match previous {
            Some(name) => self.maps.iter().position(|m| *m == name).or(Some(0)),
            None => None,
        };
        if self.maps.is_empty() {
            self.chosen = None;
        }
        if self.map_cursor >= self.maps.len() {
            self.map_cursor = self.maps.len().saturating_sub(1);
        }
    }

    /// The chosen map's name, if there is one.
    pub fn chosen_map(&self) -> Option<&str> {
        self.chosen
            .and_then(|index| self.maps.get(index))
            .map(String::as_str)
    }

    /// Whether the map page has a highlightable map on it.
    pub fn has_maps(&self) -> bool {
        !self.maps.is_empty()
    }

    /// The rows shown, in order.
    pub fn items(&self) -> &[MenuItem] {
        &self.page().items
    }

    /// What to draw on the right of `item`.
    ///
    /// [`MenuItem::value`] covers the cvar rows, but Play's value is the chosen map, and
    /// that lives on the menu rather than on the cvar registry.
    pub fn item_value(&self, item: &MenuItem, sys: &CvarSystem) -> Option<String> {
        if item.action == MenuAction::Play {
            return Some(self.chosen_map().unwrap_or("no map").to_string());
        }
        item.value(sys)
    }

    /// Index of the highlighted row.
    pub fn selected(&self) -> usize {
        self.page().selected
    }

    /// The highlighted row.
    pub fn selected_item(&self) -> Option<&MenuItem> {
        let page = self.page();
        page.items.get(page.selected)
    }

    /// Whether the menu is showing.
    ///
    /// While it is open the game must stop simulating and the cursor lock must
    /// be released, otherwise the player would be steering the view with no way
    /// to aim at a row.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Show the menu on the main page.
    ///
    /// The main page is where a game starts, so opening the menu without a level
    /// running means showing that page rather than whatever was last on screen.
    pub fn open(&mut self) {
        self.go_to(Screen::Main);
        self.open = true;
    }

    /// Open the pause menu rather than the main page.
    ///
    /// Escape means "pause what I am doing" while a level is running and "put this away"
    /// when there is no level running, so the two cannot be the same page.
    pub fn open_pause(&mut self) {
        self.go_to(Screen::Pause);
        self.open = true;
    }

    /// Hide the menu, leaving the selection where it was so a player who
    /// reopened it lands on the row they were last using.
    pub fn close(&mut self) {
        self.open = false;
    }

    /// Flip between shown and hidden, returning the new state.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        self.open
    }

    /// Move the highlight by `delta` rows, wrapping at both ends.
    ///
    /// Wrapping is what makes a list of this length feel right: the player can
    /// hold Down and keep going rather than dead-ending on the last row.
    ///
    /// The map page has no rows, so this walks the map highlight instead. Both wrap, so
    /// one Down press means the same thing everywhere.
    pub fn move_selection(&mut self, delta: i32) {
        if self.screen == Screen::Maps {
            self.move_map_cursor(delta);
            return;
        }
        let page = self.page_mut();
        if page.items.is_empty() {
            return;
        }
        let len = page.items.len() as i32;
        // `rem_euclid` keeps the result positive, which a plain `%` would not.
        page.selected = (page.selected as i32 + delta).rem_euclid(len) as usize;
    }

    /// Walk the map highlight by `delta`, wrapping at both ends.
    pub fn move_map_cursor(&mut self, delta: i32) {
        if self.maps.is_empty() {
            self.map_cursor = 0;
            return;
        }
        let len = self.maps.len() as i32;
        self.map_cursor = (self.map_cursor as i32 + delta).rem_euclid(len) as usize;
    }

    /// The name of the map under the highlight on the map page.
    pub fn highlighted_map(&self) -> Option<&str> {
        self.maps.get(self.map_cursor).map(String::as_str)
    }

    /// The hint line for the highlighted row, if it has one.
    pub fn hint(&self) -> &str {
        match self.screen {
            // The map page has no rows, so the hint is about the map rather than the row.
            Screen::Maps => match self.highlighted_map() {
                Some(name) => {
                    if self.chosen_map() == Some(name) {
                        "The map you are about to play"
                    } else {
                        "Press Enter to choose this map"
                    }
                }
                None => "No maps were found",
            },
            _ => self.selected_item().map(|i| i.hint).unwrap_or(""),
        }
    }

    /// Activate the highlighted row, editing `sys` for the cvar-backed rows.
    ///
    /// Sliders clamp instead of wrapping: wrapping would make it impossible to
    /// walk a value up to its maximum, because the step past the end would send
    /// it back to the minimum.
    pub fn activate(&mut self, sys: &mut CvarSystem) -> MenuOutcome {
        if self.screen == Screen::Maps {
            return self.choose_highlighted_map();
        }
        let page = self.page();
        let Some(item) = page.items.get(page.selected) else {
            return MenuOutcome::None;
        };
        let action = item.action;
        match action {
            MenuAction::Resume => MenuOutcome::Resume,
            MenuAction::Quit => MenuOutcome::Quit,
            MenuAction::OpenConsole => MenuOutcome::OpenConsole,
            MenuAction::Play => MenuOutcome::Play,
            MenuAction::Goto(screen) => {
                self.go_to(screen);
                MenuOutcome::Changed
            }
            MenuAction::Back => self.go_back(),
            MenuAction::ToggleCvar(name) => {
                let next = !sys.get_bool(name);
                set_cvar(sys, name, if next { "1" } else { "0" });
                MenuOutcome::Changed
            }
            MenuAction::AdjustCvar { name, step, min, max } => {
                self.write_slider(sys, name, step, min, max, 1)
            }
        }
    }

    /// Choose the highlighted map and return to the main page.
    ///
    /// Choosing is not playing: the player picks a map, sees it named on the main page,
    /// and then presses Play. Jumping straight into the level means a mis-click on a list
    /// of similar names costs a load.
    fn choose_highlighted_map(&mut self) -> MenuOutcome {
        if self.maps.is_empty() {
            return MenuOutcome::None;
        }
        self.chosen = Some(self.map_cursor);
        self.go_to(Screen::Main);
        MenuOutcome::ChoseMap
    }

    /// Choose the map at `index` directly, without walking the list.
    ///
    /// This is for a host that already knows which map it wants — a `+map` on the
    /// command line, or a saved last-played — and should not have to fake a series of
    /// arrow keys to get there. An index past the end is ignored rather than clamped,
    /// because silently choosing a different map than the one asked for is worse than
    /// choosing nothing.
    pub fn choose_map(&mut self, index: usize) -> bool {
        if index >= self.maps.len() {
            return false;
        }
        self.map_cursor = index;
        self.chosen = Some(index);
        self.go_to(Screen::Main);
        true
    }

    /// Go back one page, or close the menu if this is the pause menu.
    ///
    /// Public because Escape means "put this away" and on a sub-page it means
    /// "one step back" rather than "shut the whole menu". A player three rows deep
    /// in the settings who presses Escape once expects the settings to close, not
    /// the game.
    pub fn back(&mut self) -> MenuOutcome {
        self.go_back()
    }

    /// Go back one page, or close the menu if this is the pause menu.
    fn go_back(&mut self) -> MenuOutcome {
        if self.screen.back_closes_menu() {
            self.close();
            return MenuOutcome::Resume;
        }
        self.go_to(self.screen.back());
        MenuOutcome::Changed
    }

    /// Nudge the highlighted slider by `steps`, used when the player holds
    /// Left/Right on a row.
    ///
    /// Returns `None` for rows that are not sliders, so the caller can leave
    /// Left/Right free to do something else.
    pub fn adjust_selected(&mut self, sys: &mut CvarSystem, steps: i32) -> Option<MenuOutcome> {
        let page = self.page();
        let item = page.items.get(page.selected)?;
        let MenuAction::AdjustCvar { name, step, min, max } = item.action else {
            return None;
        };
        Some(self.write_slider(sys, name, step, min, max, steps))
    }

    /// Move a slider by `steps * step` and write the clamped result.
    ///
    /// Always reports a change, even when the value was already pinned at an end,
    /// so the caller repaints and the row shows its formatted value.
    fn write_slider(
        &mut self,
        sys: &mut CvarSystem,
        name: &'static str,
        step: f32,
        min: f32,
        max: f32,
        steps: i32,
    ) -> MenuOutcome {
        let current = read_number(sys, name);
        let next = (current + step * steps as f32).clamp(min, max);
        if next != current {
            set_cvar(sys, name, &format!("{next}"));
        }
        MenuOutcome::Changed
    }
}

/// Read a numeric cvar, treating an unparseable one as its floor.
///
/// A cvar can hold any text a player typed, so the value here is not guaranteed
/// to be a number. Clamping NaN would poison the slider permanently, so a broken
/// value restarts from the bottom of the range instead.
fn read_number(sys: &CvarSystem, name: &str) -> f32 {
    let value = sys.get_f32(name);
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// Write a cvar, ignoring a missing one so the menu cannot panic on a bad name.
fn set_cvar(sys: &mut CvarSystem, name: &str, value: &str) {
    if let Some(cvar) = sys.find_mut(name) {
        cvar.try_set(value);
    }
}

/// The rows a page ships with.
///
/// Split by page rather than one list, because the main page and the pause page want
/// different things in the middle: one offers to start a game, the other offers to put it
/// away. Sharing a list would mean a pause menu with a Play row on it, which restarts the
/// level a player opened the menu to look at the settings in.
///
/// Each page lists only the rows that mean something on that page. The settings page has
/// no Play row, so pressing Enter there can never look like it started a level, and the
/// map page has no rows at all because the map list is its content.
pub fn default_items(screen: Screen) -> Vec<MenuItem> {
    let mut items = Vec::new();
    match screen {
        Screen::Main => {
            items.push(MenuItem {
                label: "Play",
                hint: "Start the chosen map",
                action: MenuAction::Play,
            });
            items.push(MenuItem {
                label: "Maps",
                hint: "Choose which map to play",
                action: MenuAction::Goto(Screen::Maps),
            });
            items.push(MenuItem {
                label: "Settings",
                hint: "Mouse, field of view and the weather",
                action: MenuAction::Goto(Screen::Settings),
            });
        }
        Screen::Settings => items.extend(settings_items()),
        Screen::Pause => {
            items.push(MenuItem {
                label: "Resume Game",
                hint: "Back to the game",
                action: MenuAction::Back,
            });
            items.push(MenuItem {
                label: "Settings",
                hint: "Mouse, field of view and the weather",
                action: MenuAction::Goto(Screen::Settings),
            });
        }
        // The map list draws itself, so this page contributes only the way out.
        Screen::Maps => {}
    }
    items.push(MenuItem {
        label: "Console",
        hint: "Open the developer console",
        action: MenuAction::OpenConsole,
    });
    items.push(MenuItem {
        label: "Quit",
        hint: "Leave the game",
        action: MenuAction::Quit,
    });
    if screen != Screen::Main {
        items.push(MenuItem {
            label: "Back",
            hint: "Return to the previous page",
            action: MenuAction::Back,
        });
    }
    items
}

/// The cvar rows, shared by every page that offers settings.
///
/// On the settings page they are the whole point, so they come first; on the main and
/// pause pages they sit below the rows that do something, because a player opening the
/// pause menu wants their mouse back rather than a sensitivity slider.
fn settings_items() -> Vec<MenuItem> {
    vec![
        MenuItem {
            label: "Mouse Sensitivity",
            hint: "How far the view turns per pixel of mouse movement",
            action: MenuAction::AdjustCvar {
                name: "sensitivity",
                step: 1.0,
                min: 1.0,
                max: 50.0,
            },
        },
        MenuItem {
            label: "Field of View",
            hint: "Vertical field of view in degrees",
            action: MenuAction::AdjustCvar {
                name: "fov",
                step: 10.0,
                min: 60.0,
                max: 110.0,
            },
        },
        MenuItem {
            label: "Rain",
            hint: "How hard it is raining, from dry to heavy",
            action: MenuAction::AdjustCvar {
                name: "r_rain",
                step: 0.1,
                min: 0.0,
                max: 1.0,
            },
        },
        MenuItem {
            label: "Volume",
            hint: "Loudness of the generated sound",
            action: MenuAction::AdjustCvar {
                name: "s_volume",
                step: 0.1,
                min: 0.0,
                max: 1.0,
            },
        },
        MenuItem {
            label: "Brightness",
            hint: "Exposure of the final image, before the tone curve",
            action: MenuAction::AdjustCvar {
                name: "r_exposure",
                step: 0.1,
                min: 0.5,
                max: 3.0,
            },
        },
        MenuItem {
            label: "Lock Mouse",
            hint: "Hide and centre the cursor while playing",
            action: MenuAction::ToggleCvar("cl_grabcursor"),
        },
        MenuItem {
            label: "Show FPS",
            hint: "Draw a frames-per-second counter",
            action: MenuAction::ToggleCvar("cl_showfps"),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::core::cvar::{ConVar, CVarFlags};

    /// A private registry holding just the cvars the menu edits, so these tests
    /// neither depend on nor disturb the process-wide one.
    ///
    /// The defaults match the ones the engine registers, because a test that
    /// asserted against different defaults would pass here and fail in the game.
    fn registry() -> CvarSystem {
        let mut sys = CvarSystem::new();
        for (name, default) in [
            ("sensitivity", "5"),
            ("fov", "90"),
            ("r_rain", "0"),
            ("s_volume", "0.7"),
            ("r_exposure", "1.6"),
            ("cl_grabcursor", "1"),
            ("cl_showfps", "0"),
        ] {
            sys.register(ConVar::new(name, default, CVarFlags::NONE, "menu"));
        }
        sys
    }

    /// A menu sitting on the settings page, which is where the sliders live.
    fn settings_menu() -> Menu {
        let mut menu = Menu::new();
        menu.go_to(Screen::Settings);
        menu
    }

    /// A menu sitting on the pause page, which is the one with Resume.
    fn pause_menu() -> Menu {
        let mut menu = Menu::new();
        menu.open_pause();
        menu
    }

    /// A menu with three maps in it, as the host would supply.
    fn with_maps() -> Menu {
        let mut menu = Menu::new();
        menu.set_maps(vec!["atrium".into(), "rain_valley".into(), "sas".into()]);
        menu
    }

    /// Rows for a test that only needs navigation, not real cvars.
    fn plain_items() -> Vec<MenuItem> {
        vec![
            MenuItem {
                label: "One",
                hint: "first",
                action: MenuAction::Resume,
            },
            MenuItem {
                label: "Two",
                hint: "second",
                action: MenuAction::Quit,
            },
        ]
    }

    fn select(menu: &mut Menu, label: &str) {
        let index = menu
            .items()
            .iter()
            .position(|i| i.label == label)
            .unwrap_or_else(|| panic!("no item called {label}"));
        menu.page_mut().selected = index;
    }

    #[test]
    fn the_menu_starts_closed_on_the_first_row_of_the_main_page() {
        let menu = Menu::new();
        assert!(!menu.is_open());
        assert_eq!(menu.screen(), Screen::Main);
        assert_eq!(menu.selected(), 0);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Play"));
    }

    #[test]
    fn the_main_page_offers_a_game_to_start_rather_than_a_game_to_resume() {
        let menu = Menu::new();
        let labels: Vec<&str> = menu.items().iter().map(|i| i.label).collect();
        assert_eq!(labels, ["Play", "Maps", "Settings", "Console", "Quit"]);
        assert!(
            !labels.contains(&"Resume Game"),
            "there is no game running to resume"
        );
    }

    #[test]
    fn the_pause_page_offers_to_put_the_game_back_and_not_to_start_one() {
        let menu = pause_menu();
        let labels: Vec<&str> = menu.items().iter().map(|i| i.label).collect();
        assert_eq!(
            labels,
            ["Resume Game", "Settings", "Console", "Quit", "Back"]
        );
    }

    #[test]
    fn the_settings_page_is_only_settings_and_the_way_out() {
        let menu = settings_menu();
        let labels: Vec<&str> = menu.items().iter().map(|i| i.label).collect();
        assert_eq!(labels[0], "Mouse Sensitivity");
        assert_eq!(labels[labels.len() - 1], "Back");
        for unwanted in ["Play", "Maps", "Resume Game"] {
            assert!(
                !labels.contains(&unwanted),
                "{unwanted} has no meaning on the settings page"
            );
        }
    }

    #[test]
    fn the_map_page_has_no_rows_because_the_map_list_is_its_content() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        assert!(menu.items().is_empty(), "the list draws itself");
        let mut sys = registry();
        menu.activate(&mut sys);
        assert_eq!(menu.chosen_map(), Some("atrium"));
    }

    #[test]
    fn an_empty_map_page_activates_to_nothing() {
        let mut menu = Menu::new();
        menu.go_to(Screen::Maps);
        let mut sys = registry();
        menu.move_selection(1);
        assert_eq!(menu.activate(&mut sys), MenuOutcome::None);
        assert_eq!(menu.chosen_map(), None);
    }

    #[test]
    fn going_back_from_a_sub_page_lands_on_the_main_page() {
        let mut menu = settings_menu();
        select(&mut menu, "Back");
        let mut sys = registry();
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Changed);
        assert_eq!(menu.screen(), Screen::Main);
    }

    #[test]
    fn going_back_from_the_pause_menu_closes_it_and_resumes() {
        let mut menu = pause_menu();
        select(&mut menu, "Resume Game");
        let mut sys = registry();
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Resume);
        assert!(!menu.is_open(), "Escape should hand the level back");
    }

    #[test]
    fn the_highlight_is_kept_per_page_rather_than_shared() {
        let mut menu = Menu::new();
        let mut sys = registry();
        // Leave the main page on Settings.
        menu.move_selection(2);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Settings"));
        menu.activate(&mut sys);
        // Walk the settings page down to its last row, Back.
        menu.move_selection(menu.items().len() as i32 - 1);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Back"));
        menu.activate(&mut sys);

        assert_eq!(menu.screen(), Screen::Main);
        assert_eq!(
            menu.selected_item().map(|i| i.label),
            Some("Settings"),
            "the settings page must not have moved the main page's highlight"
        );
        // The settings page kept its own place, which is what makes going back in
        // land on Back rather than silently at the top of a list of sliders.
        menu.activate(&mut sys);
        assert_eq!(
            menu.selected_item().map(|i| i.label),
            Some("Back"),
            "each page remembers where the player left it"
        );
    }

    #[test]
    fn a_page_the_menu_does_not_have_falls_back_to_the_main_one() {
        let mut menu = Menu::from_items(plain_items());
        // The caller-supplied menu has only a pause page, so a request for the map
        // list has nowhere to go. Landing on a real page beats landing on nothing.
        menu.go_to(Screen::Maps);
        assert_eq!(menu.screen(), Screen::Pause);
        assert_eq!(menu.items().len(), 2);
    }

    #[test]
    fn a_sub_page_below_the_one_that_was_left_clamps_the_highlight() {
        let mut menu = Menu::new();
        // Walk to the last row of the five-row main page.
        menu.move_selection(4);
        let mut sys = registry();
        select(&mut menu, "Settings");
        menu.activate(&mut sys);
        assert!(
            menu.selected() < menu.items().len(),
            "the highlight has to land on a row that exists"
        );
    }

    #[test]
    fn play_asks_the_caller_to_load_the_chosen_map() {
        let mut menu = with_maps();
        let mut sys = registry();
        select(&mut menu, "Play");
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Play);
    }

    #[test]
    fn play_says_so_when_there_is_no_map_to_play() {
        let menu = Menu::new();
        let play = menu.items().iter().find(|i| i.label == "Play").unwrap();
        let sys = registry();
        assert_eq!(menu.item_value(play, &sys).as_deref(), Some("no map"));
    }

    #[test]
    fn play_shows_the_map_it_will_load() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        menu.move_selection(1);
        let mut sys = registry();
        assert_eq!(menu.activate(&mut sys), MenuOutcome::ChoseMap);
        let play = menu.items().iter().find(|i| i.label == "Play").unwrap();
        assert_eq!(
            menu.item_value(play, &sys).as_deref(),
            Some("rain_valley")
        );
    }

    #[test]
    fn choosing_a_map_returns_to_the_main_page_rather_than_loading_it() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        let mut sys = registry();
        menu.activate(&mut sys);
        assert_eq!(
            menu.screen(),
            Screen::Main,
            "a mis-click on a list should not cost a load"
        );
        assert_eq!(menu.chosen_map(), Some("atrium"));
    }

    #[test]
    fn the_map_highlight_wraps_at_both_ends() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        menu.move_selection(-1);
        assert_eq!(menu.highlighted_map(), Some("sas"), "up from the first");
        menu.move_selection(1);
        assert_eq!(menu.highlighted_map(), Some("atrium"), "past the last");
    }

    #[test]
    fn moving_by_more_than_the_map_count_still_lands_on_a_real_map() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        for delta in [-10, 7] {
            menu.move_selection(delta);
            assert!(menu.highlighted_map().is_some(), "delta {delta}");
        }
    }

    #[test]
    fn the_map_page_says_what_pressing_enter_will_do() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        assert_eq!(menu.hint(), "Press Enter to choose this map");
        let mut sys = registry();
        menu.activate(&mut sys);
        menu.go_to(Screen::Maps);
        menu.move_selection(1);
        assert_eq!(menu.hint(), "Press Enter to choose this map");
        menu.move_selection(-1);
        assert_eq!(
            menu.hint(),
            "The map you are about to play",
            "the chosen map is not asking to be chosen again"
        );
    }

    #[test]
    fn an_empty_map_folder_says_so_instead_of_pretending() {
        let mut menu = Menu::new();
        menu.set_maps(Vec::new());
        menu.go_to(Screen::Maps);
        assert_eq!(menu.hint(), "No maps were found");
        assert!(!menu.has_maps());
        assert_eq!(menu.chosen_map(), None);
    }

    #[test]
    fn a_rescan_keeps_the_map_the_player_had_chosen() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        menu.move_selection(1);
        let mut sys = registry();
        menu.activate(&mut sys);
        assert_eq!(menu.chosen_map(), Some("rain_valley"));
        // A new map appears at the end; the old indices must not shift under the player.
        menu.set_maps(vec![
            "atrium".into(),
            "rain_valley".into(),
            "sas".into(),
            "attic".into(),
        ]);
        assert_eq!(menu.chosen_map(), Some("rain_valley"));
    }

    #[test]
    fn a_rescan_that_drops_the_chosen_map_falls_back_to_one_that_exists() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        menu.move_selection(2);
        let mut sys = registry();
        menu.activate(&mut sys);
        assert_eq!(menu.chosen_map(), Some("sas"));
        menu.set_maps(vec!["atrium".into(), "rain_valley".into()]);
        assert_eq!(
            menu.chosen_map(),
            Some("atrium"),
            "Play must not point at a map that was deleted"
        );
    }

    #[test]
    fn a_rescan_of_nothing_leaves_nothing_chosen() {
        let mut menu = with_maps();
        menu.go_to(Screen::Maps);
        let mut sys = registry();
        menu.activate(&mut sys);
        assert!(menu.chosen_map().is_some());
        menu.set_maps(Vec::new());
        assert_eq!(menu.chosen_map(), None);
    }

    #[test]
    fn the_host_can_hand_the_menu_a_map_list_before_it_is_ever_shown() {
        let mut menu = Menu::new();
        assert!(!menu.has_maps());
        menu.set_maps(vec!["atrium".into()]);
        assert!(menu.has_maps());
        assert_eq!(menu.maps().len(), 1);
    }

    #[test]
    fn choosing_a_map_returns_to_the_main_page_with_the_highlight_where_it_was() {
        let mut menu = with_maps();
        // Walk down to Maps from the top of the main page.
        menu.move_selection(1);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Maps"));
        let maps_row = menu.selected();
        let mut sys = registry();
        menu.activate(&mut sys);
        assert_eq!(menu.screen(), Screen::Maps);

        menu.activate(&mut sys);
        assert_eq!(menu.screen(), Screen::Main);
        assert_eq!(
            menu.selected(),
            maps_row,
            "coming back should land on the row the player came from"
        );
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Maps"));
    }

    #[test]
    fn the_highlight_is_kept_per_page_after_a_round_trip_through_the_settings() {
        let mut menu = Menu::new();
        let mut sys = registry();
        // Leave the main page on Settings, go in, walk down twice to Rain, then come
        // back out.
        menu.move_selection(2);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Settings"));
        menu.activate(&mut sys);
        menu.move_selection(2);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Rain"));
        // Back is the last row of the settings page, so step there from Rain.
        let back = menu.items().len() - 1;
        menu.move_selection(back as i32 - menu.selected() as i32);
        assert_eq!(menu.selected_item().map(|i| i.label), Some("Back"));
        menu.activate(&mut sys);
        assert_eq!(menu.screen(), Screen::Main);
        assert_eq!(
            menu.selected_item().map(|i| i.label),
            Some("Settings"),
            "the main page keeps the row that was used to leave it"
        );
    }

    #[test]
    fn the_map_list_is_sorted_by_the_host_not_by_the_menu() {
        let mut menu = Menu::new();
        menu.set_maps(vec!["sas".into(), "atrium".into()]);
        assert_eq!(menu.maps()[0], "sas", "the menu shows what it was given");
    }

    #[test]
    fn opening_and_closing_flips_the_flag() {
        let mut menu = Menu::new();
        assert!(menu.toggle());
        assert!(menu.is_open());
        assert!(!menu.toggle());
        assert!(!menu.is_open());
    }

    #[test]
    fn the_selection_is_remembered_across_a_close() {
        let mut menu = Menu::new();
        menu.move_selection(2);
        let before = menu.selected();
        menu.open();
        menu.close();
        assert_eq!(menu.selected(), before, "reopening should keep the row");
    }

    #[test]
    fn moving_down_past_the_end_wraps_to_the_top() {
        let mut menu = Menu::new();
        menu.move_selection(menu.items().len() as i32);
        assert_eq!(menu.selected(), 0, "past the last row should wrap");
    }

    #[test]
    fn moving_up_from_the_first_row_wraps_to_the_bottom() {
        let mut menu = Menu::new();
        menu.move_selection(-1);
        assert_eq!(menu.selected(), menu.items().len() - 1);
    }

    #[test]
    fn moving_by_more_than_the_list_length_still_lands_in_range() {
        let mut menu = Menu::new();
        let len = menu.items().len() as i32;
        for delta in [-len * 3 - 1, len * 2 + 1] {
            menu.move_selection(delta);
            assert!(menu.selected() < menu.items().len(), "delta {delta}");
        }
    }

    #[test]
    fn activating_resume_asks_the_caller_to_resume() {
        let mut menu = pause_menu();
        let mut sys = registry();
        select(&mut menu, "Resume Game");
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Resume);
    }

    #[test]
    fn activating_quit_asks_the_caller_to_leave() {
        let mut menu = Menu::new();
        let mut sys = registry();
        select(&mut menu, "Quit");
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Quit);
    }

    #[test]
    fn activating_the_console_row_asks_for_the_console() {
        let mut menu = Menu::new();
        let mut sys = registry();
        select(&mut menu, "Console");
        assert_eq!(menu.activate(&mut sys), MenuOutcome::OpenConsole);
    }

    #[test]
    fn activating_a_toggle_flips_the_cvar() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Show FPS");
        assert!(!sys.get_bool("cl_showfps"));
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Changed);
        assert!(sys.get_bool("cl_showfps"));
        menu.activate(&mut sys);
        assert!(!sys.get_bool("cl_showfps"), "a second press flips back");
    }

    #[test]
    fn a_toggle_shows_its_state_as_the_row_value() {
        let mut sys = registry();
        let menu = settings_menu();
        let item = menu.items().iter().find(|i| i.label == "Lock Mouse").unwrap();
        assert_eq!(item.value(&sys).as_deref(), Some("on"));
        sys.find_mut("cl_grabcursor").unwrap().try_set("0");
        assert_eq!(item.value(&sys).as_deref(), Some("off"));
    }

    #[test]
    fn activating_a_slider_steps_it_up() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Field of View");
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Changed);
        assert_eq!(sys.get_f32("fov"), 100.0);
    }

    #[test]
    fn a_slider_stops_at_its_maximum_instead_of_wrapping() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Field of View");
        // 110 is the ceiling; a further step must pin there, not fall back to 60.
        sys.find_mut("fov").unwrap().try_set("110");
        menu.activate(&mut sys);
        assert_eq!(sys.get_f32("fov"), 110.0, "clamped at the maximum");
        sys.find_mut("fov").unwrap().try_set("60");
        menu.adjust_selected(&mut sys, -1);
        assert_eq!(sys.get_f32("fov"), 60.0, "clamped at the minimum");
    }

    #[test]
    fn a_slider_can_be_walked_all_the_way_up_one_step_at_a_time() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Field of View");
        sys.find_mut("fov").unwrap().try_set("60");
        for _ in 0..10 {
            menu.adjust_selected(&mut sys, 1);
        }
        assert_eq!(sys.get_f32("fov"), 110.0);
    }

    #[test]
    fn adjust_step_is_relative_not_absolute() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Field of View");
        sys.find_mut("fov").unwrap().try_set("80");
        menu.adjust_selected(&mut sys, 1);
        assert_eq!(sys.get_f32("fov"), 90.0);
        menu.adjust_selected(&mut sys, -2);
        assert_eq!(sys.get_f32("fov"), 70.0);
    }

    #[test]
    fn adjusting_a_non_slider_row_reports_that_it_is_not_one() {
        let mut menu = Menu::new();
        let mut sys = registry();
        select(&mut menu, "Quit");
        assert_eq!(menu.adjust_selected(&mut sys, 5), None);
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Quit, "still armed");
    }

    #[test]
    fn a_slider_survives_a_cvar_holding_nonsense() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Field of View");
        sys.find_mut("fov").unwrap().try_set("not-a-number");
        // Reading a broken cvar yields 0; stepping from there must still land in
        // range rather than staying stuck or turning into NaN forever.
        menu.adjust_selected(&mut sys, 1);
        let value = sys.get_f32("fov");
        assert!(value.is_finite(), "fov became {value}");
        assert!((60.0..=110.0).contains(&value), "fov left its range: {value}");
    }

    #[test]
    fn a_whole_number_reads_clean_and_a_fractional_one_does_not() {
        let mut sys = registry();
        let menu = settings_menu();
        let fov = menu.items().iter().find(|i| i.label == "Field of View").unwrap();
        assert_eq!(fov.value(&sys).as_deref(), Some("90"));
        let sens = menu
            .items()
            .iter()
            .find(|i| i.label == "Mouse Sensitivity")
            .unwrap();
        sys.find_mut("sensitivity").unwrap().try_set("37.5");
        assert_eq!(sens.value(&sys).as_deref(), Some("37.5"));
    }

    #[test]
    fn action_rows_have_no_value_to_show() {
        let sys = registry();
        let menu = pause_menu();
        for label in ["Resume Game", "Quit", "Console", "Back"] {
            let item = menu.items().iter().find(|i| i.label == label).unwrap();
            assert_eq!(item.value(&sys), None, "{label} should show no value");
        }
    }

    #[test]
    fn only_the_cvar_rows_name_a_cvar() {
        let cvar_rows = [
            "Mouse Sensitivity",
            "Field of View",
            "Rain",
            "Volume",
            "Brightness",
            "Lock Mouse",
            "Show FPS",
        ];
        let menu = settings_menu();
        for item in menu.items() {
            if cvar_rows.contains(&item.label) {
                assert!(item.action.cvar().is_some(), "{} names no cvar", item.label);
            } else {
                assert_eq!(item.action.cvar(), None, "{}", item.label);
            }
        }
    }

    #[test]
    fn every_row_carries_a_hint() {
        for menu in [Menu::new(), settings_menu(), pause_menu()] {
            for item in menu.items() {
                assert!(!item.hint.is_empty(), "{} has no hint", item.label);
            }
        }
    }

    #[test]
    fn the_hint_follows_the_selection() {
        let mut menu = settings_menu();
        select(&mut menu, "Quit");
        assert_eq!(menu.hint(), "Leave the game");
        select(&mut menu, "Mouse Sensitivity");
        assert_ne!(menu.hint(), "Leave the game");
    }

    #[test]
    fn each_sliders_range_contains_the_shipped_default() {
        let sys = registry();
        let menu = settings_menu();
        for item in menu.items() {
            let MenuAction::AdjustCvar { name, min, max, .. } = item.action else {
                continue;
            };
            assert!(min < max, "{}: empty range {min}..{max}", item.label);
            let default = sys.get_f32(name);
            assert!(
                (min..=max).contains(&default),
                "{}: default {default} is outside {min}..={max}",
                item.label
            );
        }
    }

    #[test]
    fn the_rain_slider_can_dry_the_game_out_again() {
        let mut menu = settings_menu();
        let mut sys = registry();
        select(&mut menu, "Rain");
        menu.adjust_selected(&mut sys, 5);
        assert!(sys.get_f32("r_rain") > 0.0);
        menu.adjust_selected(&mut sys, -20);
        assert_eq!(
            sys.get_f32("r_rain"),
            0.0,
            "the slider has to be able to get back to dry"
        );
    }

    #[test]
    fn editing_an_unknown_cvar_is_ignored_rather_than_panicking() {
        let mut menu = Menu::from_items(vec![MenuItem {
            label: "Ghost",
            hint: "points at a cvar that does not exist",
            action: MenuAction::ToggleCvar("no_such_cvar"),
        }]);
        let mut sys = registry();
        assert_eq!(menu.activate(&mut sys), MenuOutcome::Changed);
        assert_eq!(menu.items()[0].value(&sys).as_deref(), Some("off"));
    }

    #[test]
    fn a_caller_supplied_list_replaces_the_default_rows() {
        let menu = Menu::from_items(plain_items());
        assert_eq!(menu.items().len(), 2);
        assert_eq!(menu.items()[0].label, "One");
    }

    #[test]
    fn an_empty_menu_survives_navigation_and_activation() {
        let mut sys = registry();
        let mut menu = Menu::from_items(Vec::new());
        menu.move_selection(1);
        assert_eq!(menu.selected(), 0);
        assert_eq!(menu.activate(&mut sys), MenuOutcome::None);
        assert_eq!(menu.adjust_selected(&mut sys, 1), None);
        assert_eq!(menu.hint(), "");
        assert_eq!(menu.selected_item(), None);
    }
}