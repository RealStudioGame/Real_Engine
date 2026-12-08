//! Developer console: the buffer, the input line and the command plumbing.
//!
//! Commands and cvars already live in [`crate::core::cvar`], which is the Source
//! split between `ConCommand`/`ConVar` and the engine that owns them. This module
//! adds the part a player actually sees: the scrollback, the caret, history and
//! tab completion.
//!
//! Nothing here touches DirectX. [`render`](crate::render) reads the finished
//! lines and draws them, so the console can be exercised headless.

use std::collections::VecDeque;

/// Lines kept in the scrollback. Older lines are dropped, as in Source.
pub const MAX_LINES: usize = 256;

/// Characters remembered per history entry.
const MAX_LINE_LEN: usize = 512;

/// One line of console output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    /// Text without the trailing newline.
    pub text: String,
    /// Severity, which decides the colour in the renderer.
    pub kind: LineKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Normal,
    /// `echo`, command echoes, informational.
    Echo,
    /// Anything that went wrong.
    Error,
}

impl ConsoleLine {
    fn new(text: impl Into<String>, kind: LineKind) -> Self {
        let mut text = text.into();
        // A message may contain newlines; split them so one entry is one line and
        // the renderer can address it directly.
        if text.contains('\n') {
            text = text.replace('\r', "");
        }
        ConsoleLine { text, kind }
    }
}

/// Where the caret sits while editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cursor {
    /// Index into `Console::input`, in characters.
    pos: usize,
}

/// What a key press asked the console to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConsoleAction {
    /// Nothing the console cares about; the key belongs to the game.
    Ignored,
    /// The console changed state and should be redrawn.
    Redraw,
    /// Submit the line the console was left holding.
    Submit,
    /// Toggle the console open or closed.
    Toggle,
}

/// One keyboard event, as the window hands it over.
///
/// The console needs its own view of keys because a key can mean different things
/// with the console open than with it closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyPress {
    /// Printable character, if the key produced one.
    pub character: Option<char>,
    /// `VK_*` virtual key code.
    pub virtual_key: u16,
    /// Ctrl held.
    pub control: bool,
    /// Shift held.
    pub shift: bool,
}

impl KeyPress {
    /// A plain printable character.
    pub fn character(c: char) -> Self {
        KeyPress {
            character: Some(c),
            virtual_key: 0,
            control: false,
            shift: false,
        }
    }

    /// A non-printable key such as an arrow or Backspace.
    pub fn key(virtual_key: u16) -> Self {
        KeyPress {
            character: None,
            virtual_key,
            control: false,
            shift: false,
        }
    }

    pub fn with_modifiers(mut self, control: bool, shift: bool) -> Self {
        self.control = control;
        self.shift = shift;
        self
    }
}

/// `VK_*` codes the console handles itself.
pub mod key {
    /// `VK_OEM_3`, the key below Escape on a US layout. Source opens its
    /// developer console with it, and so does this one.
    pub const TILDE: u16 = 0xc0;
    pub const BACK: u16 = 0x08;
    pub const TAB: u16 = 0x09;
    pub const ENTER: u16 = 0x0d;
    pub const ESCAPE: u16 = 0x1b;
    pub const HOME: u16 = 0x24;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const END: u16 = 0x23;
    pub const DELETE: u16 = 0x2e;
    pub const A: u16 = 0x41;
    pub const C: u16 = 0x43;
    pub const E: u16 = 0x45;
    pub const V: u16 = 0x56;
}

/// Everything the console needs to draw itself and accept typing.
#[derive(Debug)]
pub struct Console {
    lines: VecDeque<ConsoleLine>,
    /// Text being typed.
    input: String,
    cursor: Cursor,
    /// Past submissions, oldest first.
    history: VecDeque<String>,
    /// Where we are while paging through history.
    history_pos: Option<usize>,
    /// Text being restored by tab completion, so a second Tab cycles matches.
    completion_prefix: Option<String>,
    /// Matches left for the current Tab cycle.
    completion_matches: Vec<String>,
    completion_index: usize,
    /// Whether the console is drawn and takes keystrokes.
    open: bool,
    /// Lines scrolled back from the bottom, 0 meaning "pinned to newest".
    scrollback: usize,
    /// Height in lines the renderer asked for; caps the scrollback.
    visible_lines: usize,
    /// Number of lines the text editor would wrap onto.
    wrapped_lines: usize,
    /// The line Enter just submitted, held until the host collects it with
    /// [`Console::take_submitted`]. `handle_key` already clears the input row, so
    /// without this the host would find nothing left to run.
    submitted: Option<String>,
}

impl Default for Console {
    fn default() -> Self {
        Self::new()
    }
}

impl Console {
    pub fn new() -> Self {
        Console {
            lines: VecDeque::new(),
            input: String::new(),
            cursor: Cursor { pos: 0 },
            history: VecDeque::new(),
            history_pos: None,
            completion_prefix: None,
            completion_matches: Vec::new(),
            completion_index: 0,
            open: false,
            scrollback: 0,
            visible_lines: 12,
            wrapped_lines: 80,
            submitted: None,
        }
    }

    /// Empty the scrollback, as the `clear` command does.
    pub fn clear_buffer(&mut self) {
        self.lines.clear();
        self.scrollback = 0;
    }

    /// Whether the console is currently accepting input.
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Open or close, reporting the new state so a caller can clear its HUD.
    pub fn toggle(&mut self) -> bool {
        self.open = !self.open;
        if self.open {
            self.scrollback = 0;
        } else {
            // Drop a half-typed command so reopening does not resurrect it.
            self.input.clear();
            self.cursor.pos = 0;
            self.clear_completion();
        }
        self.open
    }

    pub fn set_visible_lines(&mut self, lines: usize) {
        self.visible_lines = lines.max(1);
        self.clamp_scrollback();
    }

    /// Width in characters, used to wrap the input line.
    pub fn set_wrapped_width(&mut self, columns: usize) {
        self.wrapped_lines = columns.max(1);
    }

    /// How many characters fit on one row.
    ///
    /// A command that prints a list needs this: text longer than a row is wrapped
    /// onto a second one, so a listing of thirty items becomes sixty rows and half
    /// of them fall off the top of the console.
    pub fn wrapped_width(&self) -> usize {
        self.wrapped_lines
    }

    pub fn input(&self) -> &str {
        &self.input
    }

    pub fn cursor(&self) -> usize {
        self.cursor.pos
    }

    /// The output buffer, oldest first.
    pub fn lines(&self) -> impl Iterator<Item = &ConsoleLine> {
        self.lines.iter()
    }

    /// Number of buffered lines.
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn scrollback(&self) -> usize {
        self.scrollback
    }

    /// The lines to draw: the newest [`Console::visible_lines`], less whatever the
    /// user has scrolled back, followed by the input line.
    pub fn visible(&self) -> Vec<&ConsoleLine> {
        let take = self.visible_lines.saturating_sub(self.input_rows());
        let end = self.lines.len().saturating_sub(self.scrollback);
        let start = end.saturating_sub(take);
        self.lines.range(start..end).collect()
    }

    /// Append a line without running it through the log.
    pub fn print(&mut self, text: impl Into<String>, kind: LineKind) {
        // Split embedded newlines so the buffer stays one entry per row.
        let text = text.into();
        for part in text.split('\n') {
            let part = part.trim_end_matches('\r').to_string();
            self.lines.push_back(ConsoleLine::new(part, kind));
        }
        while self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
        self.clamp_scrollback();
    }

    /// Append a line the way a command would.
    pub fn echo(&mut self, text: impl Into<String>) {
        self.print(text, LineKind::Echo);
    }

    /// Append an error line.
    pub fn error(&mut self, text: impl Into<String>) {
        self.print(text, LineKind::Error);
    }

    /// Scroll the view. A positive `lines` moves back towards the oldest output, a
    /// negative one moves forward, matching a wheel rolled up or down.
    pub fn scroll(&mut self, lines: i32) {
        let max = self.max_scrollback();
        let next = self.scrollback as i64 + lines as i64;
        self.scrollback = next.clamp(0, max as i64) as usize;
    }

    /// Jump back to the newest output.
    pub fn scroll_to_end(&mut self) {
        self.scrollback = 0;
    }

    pub fn input_rows(&self) -> usize {
        self.rows_for(&self.input).max(1)
    }

    fn rows_for(&self, text: &str) -> usize {
        // The prompt is four columns wide.
        let columns = self.wrapped_lines.saturating_sub(4).max(1);
        let mut rows = 0;
        for line in text.split('\n') {
            rows += line.chars().count().div_ceil(columns);
        }
        rows.max(if text.is_empty() { 1 } else { 0 })
    }

    /// Most lines that can be scrolled back, given the visible window.
    fn max_scrollback(&self) -> usize {
        self.lines.len().saturating_sub(self.visible_lines)
    }

    fn clamp_scrollback(&mut self) {
        let max = self.max_scrollback();
        if self.scrollback > max {
            self.scrollback = max;
        }
    }

    /// Insert a character at the caret.
    pub fn insert(&mut self, c: char) {
        if self.input.chars().count() >= MAX_LINE_LEN {
            return;
        }
        let index = self.byte_index(self.cursor.pos);
        self.input.insert(index, c);
        self.cursor.pos += 1;
        self.dirty_completion();
    }

    /// Delete the character before the caret.
    pub fn backspace(&mut self) {
        if self.cursor.pos == 0 {
            return;
        }
        let index = self.byte_index(self.cursor.pos);
        let previous = self.input[..index]
            .char_indices()
            .next_back()
            .map(|(i, _)| i)
            .unwrap_or(0);
        self.input.replace_range(previous..index, "");
        self.cursor.pos -= 1;
        self.dirty_completion();
    }

    /// Delete the character after the caret.
    pub fn delete(&mut self) {
        let count = self.input.chars().count();
        if self.cursor.pos >= count {
            return;
        }
        let index = self.byte_index(self.cursor.pos);
        let next = self.input[index..]
            .char_indices()
            .nth(1)
            .map(|(i, _)| index + i)
            .unwrap_or(self.input.len());
        self.input.replace_range(index..next, "");
        self.dirty_completion();
    }

    /// Remove everything left of the caret.
    pub fn delete_to_start(&mut self) {
        let index = self.byte_index(self.cursor.pos);
        self.input.replace_range(..index, "");
        self.cursor.pos = 0;
        self.dirty_completion();
    }

    /// Remove everything right of the caret.
    pub fn delete_to_end(&mut self) {
        let index = self.byte_index(self.cursor.pos);
        self.input.truncate(index);
        self.dirty_completion();
    }

    /// Move the caret by `delta` characters.
    pub fn move_cursor(&mut self, delta: i32) {
        let count = self.input.chars().count() as i64;
        let next = self.cursor.pos as i64 + delta as i64;
        self.cursor.pos = next.clamp(0, count) as usize;
        self.clear_completion();
    }

    /// Move to the start of the line.
    pub fn home(&mut self) {
        self.cursor.pos = 0;
        self.clear_completion();
    }

    /// Move past the last character.
    pub fn end(&mut self) {
        self.cursor.pos = self.input.chars().count();
        self.clear_completion();
    }

    /// Byte offset of character `index`.
    fn byte_index(&self, index: usize) -> usize {
        self.input
            .char_indices()
            .nth(index)
            .map(|(i, _)| i)
            .unwrap_or(self.input.len())
    }

    fn dirty_completion(&mut self) {
        if self.completion_prefix.is_some() {
            // Editing after a completion invalidates the candidate list.
            self.clear_completion();
        }
    }

    fn clear_completion(&mut self) {
        self.completion_prefix = None;
        self.completion_matches.clear();
        self.completion_index = 0;
    }

    /// Step back through history. `true` when there was something to step to.
    pub fn history_prev(&mut self) -> bool {
        let next = match self.history_pos {
            None => match self.history.back() {
                Some(line) => line.clone(),
                None => return false,
            },
            Some(0) => return false,
            Some(p) => {
                self.history_pos = Some(p - 1);
                self.history[p - 1].clone()
            }
        };
        if self.history_pos.is_none() {
            self.history_pos = Some(self.history.len().saturating_sub(1));
        }
        self.set_input(&next);
        true
    }

    /// Step forward through history, returning to the empty line at the end.
    pub fn history_next(&mut self) -> bool {
        let Some(pos) = self.history_pos else {
            return false;
        };
        if pos + 1 >= self.history.len() {
            self.history_pos = None;
            self.set_input("");
            return true;
        }
        self.history_pos = Some(pos + 1);
        let line = self.history[pos + 1].clone();
        self.set_input(&line);
        true
    }

    fn set_input(&mut self, text: &str) {
        self.input = text.to_string();
        self.cursor.pos = self.input.chars().count();
        self.clear_completion();
    }

    /// Return the completed line, or an error when the prefix is ambiguous.
    pub fn take_input(&mut self) -> Option<String> {
        let line = self.input.trim().to_string();
        if line.is_empty() {
            return None;
        }
        self.input.clear();
        self.cursor.pos = 0;
        self.history_pos = None;
        self.clear_completion();
        // Consecutive duplicates would only pad the list.
        if self.history.back().map(String::as_str) != Some(line.as_str()) {
            self.history.push_back(line.clone());
        }
        Some(line)
    }

    /// Complete the token the caret sits in. Repeated calls cycle through the
    /// candidates, which is what a second Tab should do.
    ///
    /// `lookup` is given the token and returns every name that starts with it.
    pub fn complete(&mut self, lookup: impl Fn(&str) -> Vec<String>) -> bool {
        // The token is the run of non-whitespace characters around the caret, so
        // completing in the middle of a line replaces the whole word rather than
        // everything from the word to the caret.
        let caret = self.byte_index(self.cursor.pos);
        let before = &self.input[..caret];
        let after = &self.input[caret..];

        let start = before
            .rfind(char::is_whitespace)
            .map(|i| i + before[i..].chars().next().map(char::len_utf8).unwrap_or(1))
            .unwrap_or(0);
        let end = caret + after.find(char::is_whitespace).unwrap_or(after.len());
        let token = self.input[start..end].to_string();

        // After a Tab the line holds a *completed* name (`map`), which is longer
        // than the prefix that produced the candidate list (`ma`). So the cycle
        // continues as long as the word under the caret still starts with the
        // stored prefix; any other edit starts a fresh cycle.
        let continuing = self.completion_prefix.as_deref().is_some_and(|prefix| {
            !prefix.is_empty()
                    && token.starts_with(prefix)
                    && !self.completion_matches.is_empty()
                    // The word was not typed by hand since the last Tab.
                    && self.completion_matches.contains(&token)
        });

        if continuing {
            // The prefix stays as typed: cycling must keep matching against it.
            self.completion_index = (self.completion_index + 1) % self.completion_matches.len();
        } else {
            self.completion_prefix = Some(token.clone());
            self.completion_matches = lookup(&token);
            self.completion_matches.sort_unstable();
            self.completion_matches.dedup();
            self.completion_index = 0;
        }

        if self.completion_matches.is_empty() {
            self.clear_completion();
            return false;
        }
        let candidate = self.completion_matches[self.completion_index].clone();
        self.input.replace_range(start..end, &candidate);
        self.cursor.pos = start + candidate.chars().count();
        true
    }

    /// Candidates the last completion cycle produced.
    pub fn completion_matches(&self) -> &[String] {
        &self.completion_matches
    }

    /// Run the line the player just submitted, writing both the echo and the result
    /// into the buffer.
    ///
    /// `lookup` supplies tab-completion candidates. Command dispatch is left to the
    /// caller, which owns the cvar table, so this only reports what was typed.
    pub fn submit(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.echo(trimmed.to_string());
        Some(trimmed.to_string())
    }

    /// Submit whatever is in the input line.
    pub fn submit_input(&mut self) -> Option<String> {
        let line = self.take_input()?;
        self.submit(&line)
    }

    /// The line the last Enter submitted, if the host has not collected it yet.
    pub fn take_submitted(&mut self) -> Option<String> {
        self.submitted.take()
    }

    /// Turn a key press into whatever the console should do next.
    ///
    /// Editing keys are only honoured while the console is open, so with it
    /// closed the same presses reach the game instead. `lookup` backs Tab.
    pub fn handle_key(
        &mut self,
        press: KeyPress,
        lookup: impl Fn(&str) -> Vec<String>,
    ) -> ConsoleAction {
        // The console toggle works whether or not the console is open.
        if press.virtual_key == key::ESCAPE || press.virtual_key == key::TILDE {
            self.toggle();
            return ConsoleAction::Toggle;
        }
        if !self.open {
            return ConsoleAction::Ignored;
        }

        // Ctrl+C copies the line, Ctrl+V would paste; both are left for the host,
        // which owns the clipboard, so the line is cleared instead of duplicated.
        if press.control {
            match press.virtual_key {
                key::C => {
                    self.clear_input();
                    return ConsoleAction::Redraw;
                }
                key::V => return ConsoleAction::Ignored,
                key::A => {
                    self.home();
                    return ConsoleAction::Redraw;
                }
                key::E => {
                    self.end();
                    return ConsoleAction::Redraw;
                }
                _ => return ConsoleAction::Ignored,
            }
        }

        match press.virtual_key {
            key::ENTER => match self.submit_input() {
                Some(line) => {
                    self.submitted = Some(line);
                    ConsoleAction::Submit
                }
                None => ConsoleAction::Redraw,
            },
            key::BACK => {
                self.backspace();
                ConsoleAction::Redraw
            }
            key::TAB => {
                self.complete(lookup);
                ConsoleAction::Redraw
            }
            key::DELETE => {
                self.delete();
                ConsoleAction::Redraw
            }
            key::HOME => {
                self.home();
                ConsoleAction::Redraw
            }
            key::END => {
                self.end();
                ConsoleAction::Redraw
            }
            key::LEFT => {
                self.move_cursor(-1);
                ConsoleAction::Redraw
            }
            key::RIGHT => {
                self.move_cursor(1);
                ConsoleAction::Redraw
            }
            key::UP => {
                self.history_prev();
                ConsoleAction::Redraw
            }
            key::DOWN => {
                self.history_next();
                ConsoleAction::Redraw
            }
            _ => {
                // Shift+Enter inserts a newline, so multi-line commands are
                // possible; a bare Enter submits.
                if let Some(c) = press.character {
                    // The toggle key also produces a character; typing it into the
                    // line would leave a stray ` behind every time the console opens.
                    if c == '`' || c == '~' {
                        return ConsoleAction::Ignored;
                    }
                    if press.shift && c == '\r' || press.shift && c == '\n' {
                        self.insert('\n');
                    } else if !c.is_control() {
                        self.insert(c);
                    }
                    return ConsoleAction::Redraw;
                }
                ConsoleAction::Ignored
            }
        }
    }

    /// Apply a mouse wheel notch while the console has focus.
    ///
    /// A wheel rolled up (positive) moves back towards older output, the way every
    /// terminal behaves.
    pub fn handle_wheel(&mut self, notches: f32) -> bool {
        if !self.open {
            return false;
        }
        self.scroll(notches as i32);
        true
    }

    /// Handle the buffer the window wrote into, the way Source's `+` key does.
    ///
    /// Returns the line if one arrived.
    pub fn take_paste(&mut self, text: &str) -> Option<String> {
        let line = text.trim();
        if line.is_empty() {
            return None;
        }
        self.echo(format!("paste: {line}"));
        Some(line.to_string())
    }

    /// Drop the typed line without running it, used when the console closes.
    pub fn clear_input(&mut self) {
        self.input.clear();
        self.cursor.pos = 0;
        self.history_pos = None;
        self.clear_completion();
    }

    /// History in submission order.
    pub fn history(&self) -> impl Iterator<Item = &String> {
        self.history.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn console() -> Console {
        let mut c = Console::new();
        c.set_visible_lines(4);
        c.set_wrapped_width(40);
        c
    }

    #[test]
    fn printing_keeps_order_and_trims_to_the_cap() {
        let mut c = console();
        for i in 0..MAX_LINES + 10 {
            c.print(format!("line {i}"), LineKind::Normal);
        }
        assert_eq!(c.line_count(), MAX_LINES);
        // The oldest lines are the ones dropped.
        assert_eq!(c.lines().next().unwrap().text, "line 10");
        assert_eq!(
            c.lines().last().unwrap().text,
            format!("line {}", MAX_LINES + 9)
        );
    }

    #[test]
    fn embedded_newlines_become_separate_lines() {
        let mut c = console();
        c.print("first\nsecond\nthird", LineKind::Normal);
        let texts: Vec<_> = c.lines().map(|l| l.text.as_str()).collect();
        assert_eq!(texts, ["first", "second", "third"]);
    }

    #[test]
    fn typing_and_deleting_move_the_caret() {
        let mut c = console();
        for ch in "abc".chars() {
            c.insert(ch);
        }
        assert_eq!(c.input(), "abc");
        assert_eq!(c.cursor(), 3);
        c.backspace();
        assert_eq!(c.input(), "ab");
        c.move_cursor(-1);
        assert_eq!(c.cursor(), 1);
        c.delete();
        assert_eq!(c.input(), "a");
        c.delete_to_start();
        assert_eq!(c.input(), "");
        assert_eq!(c.cursor(), 0);
    }

    #[test]
    fn home_end_and_delete_to_end() {
        let mut c = console();
        for ch in "hello".chars() {
            c.insert(ch);
        }
        c.home();
        assert_eq!(c.cursor(), 0);
        c.move_cursor(2);
        c.delete_to_end();
        assert_eq!(c.input(), "he");
        c.end();
        c.insert('!');
        assert_eq!(c.input(), "he!");
    }

    #[test]
    fn multibyte_text_edits_by_character_not_byte() {
        let mut c = console();
        c.insert('й');
        c.insert('ц');
        assert_eq!(c.input(), "йц");
        assert_eq!(c.cursor(), 2);
        c.backspace();
        assert_eq!(c.input(), "й");
        c.home();
        c.delete();
        assert_eq!(c.input(), "");
    }

    #[test]
    fn submitting_records_history_and_clears_the_line() {
        let mut c = console();
        for ch in "map de_dust2".chars() {
            c.insert(ch);
        }
        assert_eq!(c.take_input().as_deref(), Some("map de_dust2"));
        assert_eq!(c.input(), "");
        // Consecutive duplicates are not stored twice.
        for ch in "map de_dust2".chars() {
            c.insert(ch);
        }
        c.take_input();
        assert_eq!(c.history().count(), 1);
    }

    #[test]
    fn whitespace_only_input_is_not_submitted() {
        let mut c = console();
        for ch in "   ".chars() {
            c.insert(ch);
        }
        assert_eq!(c.take_input(), None);
    }

    #[test]
    fn history_walks_backwards_then_returns_to_empty() {
        let mut c = console();
        for line in ["one", "two"] {
            for ch in line.chars() {
                c.insert(ch);
            }
            c.take_input();
        }
        assert!(c.history_prev());
        assert_eq!(c.input(), "two");
        assert!(c.history_prev());
        assert_eq!(c.input(), "one");
        // Already at the oldest entry.
        assert!(!c.history_prev());
        assert!(c.history_next());
        assert_eq!(c.input(), "two");
        assert!(c.history_next());
        assert_eq!(c.input(), "");
        // Past the end there is nothing left to move to.
        assert!(!c.history_next());
    }

    #[test]
    fn visible_returns_the_newest_window_plus_space_for_input() {
        let mut c = console();
        for i in 0..10 {
            c.print(format!("l{i}"), LineKind::Normal);
        }
        let visible: Vec<_> = c.visible().iter().map(|l| l.text.as_str()).collect();
        // Four visible lines, one of which the input row occupies.
        assert_eq!(visible, ["l7", "l8", "l9"]);
    }

    #[test]
    fn scrolling_back_hides_newer_lines() {
        let mut c = console();
        for i in 0..10 {
            c.print(format!("l{i}"), LineKind::Normal);
        }
        c.scroll(2);
        let visible: Vec<_> = c.visible().iter().map(|l| l.text.as_str()).collect();
        assert_eq!(visible, ["l5", "l6", "l7"]);
        c.scroll_to_end();
        let visible: Vec<_> = c.visible().iter().map(|l| l.text.as_str()).collect();
        assert_eq!(visible, ["l7", "l8", "l9"]);
    }

    #[test]
    fn scrollback_is_clamped_to_the_buffer() {
        let mut c = console();
        for i in 0..10 {
            c.print(format!("l{i}"), LineKind::Normal);
        }
        // Scrolling back further than the buffer holds stops at the oldest line.
        c.scroll(1000);
        assert_eq!(c.scrollback(), c.max_scrollback());
        // And forward past the newest stops at the end.
        c.scroll(-1000);
        assert_eq!(c.scrollback(), 0);
    }

    #[test]
    fn toggling_open_clears_a_half_typed_line() {
        let mut c = console();
        assert!(c.toggle());
        for ch in "part".chars() {
            c.insert(ch);
        }
        assert!(!c.toggle());
        assert_eq!(c.input(), "");
    }

    #[test]
    fn a_long_input_wraps_onto_several_rows() {
        let mut c = console();
        c.set_wrapped_width(10);
        for _ in 0..25 {
            c.insert('x');
        }
        // 25 characters at 6 usable columns per row is 5 rows.
        assert_eq!(c.input_rows(), 5);
    }

    #[test]
    fn input_length_is_capped() {
        let mut c = console();
        for _ in 0..MAX_LINE_LEN + 50 {
            c.insert('a');
        }
        assert_eq!(c.input().chars().count(), MAX_LINE_LEN);
    }

    /// Stand-in for the cvar table.
    fn fake_lookup(token: &str) -> Vec<String> {
        ["map", "mat_metal", "mat_wood", "maxspeed"]
            .into_iter()
            .filter(|n| n.starts_with(token))
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn completion_fills_in_a_unique_prefix() {
        let mut c = console();
        for ch in "mat_m".chars() {
            c.insert(ch);
        }
        assert!(c.complete(fake_lookup));
        assert_eq!(c.input(), "mat_metal");
        // The caret sits at the end of what was inserted.
        assert_eq!(c.cursor(), "mat_metal".chars().count());
    }

    #[test]
    fn completion_cycles_through_candidates() {
        let mut c = console();
        for ch in "ma".chars() {
            c.insert(ch);
        }
        // The lookup matches map, mat_metal, mat_wood and maxspeed.
        assert!(c.complete(fake_lookup));
        assert_eq!(c.input(), "map");
        assert!(c.complete(fake_lookup));
        assert_eq!(c.input(), "mat_metal");
        assert!(c.complete(fake_lookup));
        assert_eq!(c.input(), "mat_wood");
        assert!(c.complete(fake_lookup));
        assert_eq!(c.input(), "maxspeed");
        // And back round to the first.
        assert!(c.complete(fake_lookup));
        assert_eq!(c.input(), "map");
    }

    #[test]
    fn completion_only_touches_the_word_under_the_caret() {
        let mut c = console();
        for ch in "ma 12".chars() {
            c.insert(ch);
        }
        // Put the caret inside the first word; the argument must survive.
        c.home();
        c.move_cursor(2);
        assert!(c.complete(fake_lookup), "no candidates for 'ma'");
        assert_eq!(c.input(), "map 12");
        assert_eq!(c.cursor(), 3);
    }

    #[test]
    fn completion_with_no_match_reports_failure() {
        let mut c = console();
        for ch in "zz".chars() {
            c.insert(ch);
        }
        assert!(!c.complete(fake_lookup));
        assert_eq!(c.input(), "zz");
    }

    #[test]
    fn typing_after_a_completion_starts_a_new_cycle() {
        let mut c = console();
        for ch in "ma".chars() {
            c.insert(ch);
        }
        c.complete(fake_lookup);
        c.insert('_');
        assert_eq!(c.input(), "map_");
        // The stale candidate list must not be reused for the new token.
        c.complete(fake_lookup);
        assert_eq!(c.input(), "map_");
    }

    fn no_matches(_: &str) -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn escape_toggles_the_console() {
        let mut c = console();
        assert_eq!(
            c.handle_key(KeyPress::key(key::ESCAPE), no_matches),
            ConsoleAction::Toggle
        );
        assert!(c.is_open());
        assert_eq!(
            c.handle_key(KeyPress::key(key::ESCAPE), no_matches),
            ConsoleAction::Toggle
        );
        assert!(!c.is_open());
    }

    #[test]
    fn the_tilde_key_also_toggles() {
        let mut c = console();
        assert_eq!(
            c.handle_key(KeyPress::key(key::TILDE), no_matches),
            ConsoleAction::Toggle
        );
        assert!(c.is_open());
    }

    #[test]
    fn a_closed_console_ignores_editing_keys() {
        let mut c = console();
        assert!(!c.is_open());
        for ch in "abc".chars() {
            assert_eq!(
                c.handle_key(KeyPress::character(ch), no_matches),
                ConsoleAction::Ignored
            );
        }
        assert_eq!(c.input(), "", "keys must reach the game, not the console");
    }

    #[test]
    fn characters_are_inserted_when_open() {
        let mut c = console();
        c.toggle();
        for ch in "sv_gravity 980".chars() {
            assert_eq!(
                c.handle_key(KeyPress::character(ch), no_matches),
                ConsoleAction::Redraw
            );
        }
        assert_eq!(c.input(), "sv_gravity 980");
    }

    #[test]
    fn enter_submits_and_echoes_the_line() {
        let mut c = console();
        c.toggle();
        for ch in "echo hi".chars() {
            c.handle_key(KeyPress::character(ch), no_matches);
        }
        assert_eq!(
            c.handle_key(KeyPress::key(key::ENTER), no_matches),
            ConsoleAction::Submit
        );
        assert_eq!(c.input(), "");
        assert_eq!(c.line_count(), 1);
        assert_eq!(c.lines().next().unwrap().text, "echo hi");
    }

    #[test]
    fn enter_hands_the_submitted_line_to_the_host() {
        let mut c = console();
        c.toggle();
        for ch in "map de_test".chars() {
            c.handle_key(KeyPress::character(ch), no_matches);
        }
        assert_eq!(
            c.handle_key(KeyPress::key(key::ENTER), no_matches),
            ConsoleAction::Submit
        );
        assert_eq!(c.take_submitted().as_deref(), Some("map de_test"));
        assert_eq!(c.take_submitted(), None, "a line is handed over once");
    }

    #[test]
    fn the_letter_keys_a_and_e_do_not_move_the_caret() {
        let mut c = console();
        c.toggle();
        // The window sends the key-down and the character as two events.
        for ch in "hea".chars() {
            let vk = ch.to_ascii_uppercase() as u16;
            c.handle_key(KeyPress::key(vk), no_matches);
            c.handle_key(KeyPress::character(ch), no_matches);
        }
        assert_eq!(c.input(), "hea");
        assert_eq!(c.cursor(), 3);
    }

    #[test]
    fn the_toggle_key_leaves_no_character_in_the_line() {
        let mut c = console();
        c.handle_key(KeyPress::key(key::TILDE), no_matches);
        assert!(c.is_open());
        c.handle_key(KeyPress::character('`'), no_matches);
        assert_eq!(c.input(), "");
    }

    #[test]
    fn enter_on_an_empty_line_does_not_submit() {
        let mut c = console();
        c.toggle();
        assert_eq!(
            c.handle_key(KeyPress::key(key::ENTER), no_matches),
            ConsoleAction::Redraw
        );
        assert_eq!(c.line_count(), 0);
    }

    #[test]
    fn editing_keys_move_the_caret() {
        let mut c = console();
        c.toggle();
        for ch in "abc".chars() {
            c.handle_key(KeyPress::character(ch), no_matches);
        }
        c.handle_key(KeyPress::key(key::LEFT), no_matches);
        assert_eq!(c.cursor(), 2);
        c.handle_key(KeyPress::key(key::HOME), no_matches);
        assert_eq!(c.cursor(), 0);
        c.handle_key(KeyPress::key(key::END), no_matches);
        assert_eq!(c.cursor(), 3);
        c.handle_key(KeyPress::key(key::LEFT), no_matches);
        c.handle_key(KeyPress::key(key::BACK), no_matches);
        assert_eq!(c.input(), "ac");
        c.handle_key(KeyPress::key(key::HOME), no_matches);
        c.handle_key(KeyPress::key(key::DELETE), no_matches);
        assert_eq!(c.input(), "c");
    }

    #[test]
    fn arrow_keys_walk_the_history() {
        let mut c = console();
        c.toggle();
        for line in ["first", "second"] {
            for ch in line.chars() {
                c.handle_key(KeyPress::character(ch), no_matches);
            }
            c.handle_key(KeyPress::key(key::ENTER), no_matches);
        }
        c.handle_key(KeyPress::key(key::UP), no_matches);
        assert_eq!(c.input(), "second");
        c.handle_key(KeyPress::key(key::UP), no_matches);
        assert_eq!(c.input(), "first");
        c.handle_key(KeyPress::key(key::DOWN), no_matches);
        assert_eq!(c.input(), "second");
        c.handle_key(KeyPress::key(key::DOWN), no_matches);
        assert_eq!(c.input(), "", "past the end the line is empty again");
    }

    #[test]
    fn tab_completes_through_the_key_handler() {
        let mut c = console();
        c.toggle();
        for ch in "ma".chars() {
            c.handle_key(KeyPress::character(ch), no_matches);
        }
        assert_eq!(
            c.handle_key(KeyPress::key(key::TAB), fake_lookup),
            ConsoleAction::Redraw
        );
        assert_eq!(c.input(), "map");
    }

    #[test]
    fn ctrl_a_and_ctrl_e_jump_the_caret() {
        let mut c = console();
        c.toggle();
        for ch in "abc".chars() {
            c.handle_key(KeyPress::character(ch), no_matches);
        }
        let press = |vk| KeyPress::key(vk).with_modifiers(true, false);
        c.handle_key(press(key::A), no_matches);
        assert_eq!(c.cursor(), 0);
        c.handle_key(press(key::E), no_matches);
        assert_eq!(c.cursor(), 3);
        // With Ctrl held, the letter keys must not insert text.
        c.handle_key(press(key::C), no_matches);
        assert_eq!(c.input(), "");
    }

    #[test]
    fn control_characters_do_not_reach_the_buffer() {
        let mut c = console();
        c.toggle();
        // A raw Enter character is a control code; the virtual key is what matters.
        c.handle_key(
            KeyPress::character('\r').with_modifiers(false, false),
            no_matches,
        );
        assert_eq!(c.input(), "");
    }

    #[test]
    fn the_wheel_scrolls_only_while_open() {
        let mut c = console();
        assert!(!c.handle_wheel(1.0));
        c.toggle();
        for i in 0..10 {
            c.print(format!("l{i}"), LineKind::Normal);
        }
        assert!(c.handle_wheel(3.0));
        assert!(c.scrollback() > 0);
    }

    #[test]
    fn submit_reports_what_to_run_and_keeps_the_echo() {
        let mut c = console();
        assert_eq!(c.submit("  echo hello  ").as_deref(), Some("echo hello"));
        assert_eq!(c.lines().next().unwrap().text, "echo hello");
        // Blank lines are ignored entirely.
        assert_eq!(c.submit("   "), None);
        assert_eq!(c.line_count(), 1);
    }

    #[test]
    fn a_pasted_line_is_echoed_and_reported() {
        let mut c = console();
        assert_eq!(c.take_paste("map test\r\n").as_deref(), Some("map test"));
        assert_eq!(c.line_count(), 1);
        assert_eq!(c.take_paste("  \n"), None);
    }
}
