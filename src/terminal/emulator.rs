//! Thin wrapper around `vt100::Parser` with scrollback, resize and selection.

use std::num::NonZeroU16;

use vt100::Parser;

pub const DEFAULT_SCROLLBACK: usize = 10_000;

pub struct TerminalEmulator {
    parser: Parser,
    rows: u16,
    cols: u16,
    max_scrollback: usize,
    /// True while Shift+PageUp temporarily shows the primary screen's
    /// scrollback instead of an active alternate-screen application. New
    /// output, scrolling back to the bottom, or resizing re-enters the
    /// preserved alternate grid.
    alt_overlay: bool,
}

fn non_zero(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value.max(1)).expect("max(1) is non-zero")
}

impl TerminalEmulator {
    pub fn new(rows: u16, cols: u16) -> Self {
        Self::with_scrollback(rows, cols, DEFAULT_SCROLLBACK)
    }

    pub fn with_scrollback(rows: u16, cols: u16, max_scrollback: usize) -> Self {
        let rows = rows.max(1);
        let cols = cols.max(1);
        let parser = Parser::new(non_zero(rows), non_zero(cols), max_scrollback);
        Self {
            parser,
            rows,
            cols,
            max_scrollback,
            alt_overlay: false,
        }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.leave_alt_overlay();
        self.parser.process(bytes);
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let rows = rows.max(1);
        let cols = cols.max(1);
        if rows == self.rows && cols == self.cols {
            return;
        }
        self.leave_alt_overlay();
        self.rows = rows;
        self.cols = cols;
        self.parser.set_size(non_zero(rows), non_zero(cols));
    }

    pub fn rows(&self) -> u16 {
        self.rows
    }

    pub fn cols(&self) -> u16 {
        self.cols
    }

    pub fn max_scrollback(&self) -> usize {
        self.max_scrollback
    }

    pub fn screen(&self) -> &vt100::Screen {
        self.parser.screen()
    }

    pub fn screen_mut(&mut self) -> &mut vt100::Screen {
        self.parser.screen_mut()
    }

    pub fn contents(&self) -> String {
        self.parser.screen().contents()
    }

    pub fn cursor_position(&self) -> (u16, u16) {
        self.parser.screen().cursor_position()
    }

    pub fn alternate_screen(&self) -> bool {
        self.parser.screen().alternate_screen()
    }

    pub fn is_alt_overlay(&self) -> bool {
        self.alt_overlay
    }

    fn leave_alt_overlay(&mut self) {
        if self.alt_overlay {
            // Re-enter the preserved alternate grid. `?47h` does not clear it
            // and does not touch the saved primary cursor.
            self.parser.process(b"\x1b[?47h");
            self.alt_overlay = false;
        }
    }

    pub fn application_cursor(&self) -> bool {
        self.parser.screen().application_cursor()
    }

    pub fn bracketed_paste(&self) -> bool {
        self.parser.screen().bracketed_paste()
    }

    pub fn hide_cursor(&self) -> bool {
        self.parser.screen().hide_cursor()
    }

    pub fn scrollback_len(&self) -> usize {
        self.parser.screen().scrollback_len()
    }

    pub fn scrollback_offset(&self) -> usize {
        self.parser.screen().scrollback()
    }

    /// Scroll up into history (towards older output) by `lines`.
    /// When an alternate-screen application is active this temporarily shows
    /// the primary screen's scrollback (preserving the alternate grid).
    pub fn scroll_up(&mut self, lines: usize) {
        if self.parser.screen().alternate_screen() && !self.alt_overlay {
            // Leave the alternate grid without clearing it, then scroll the
            // primary grid's history.
            self.parser.process(b"\x1b[?1049l");
            self.alt_overlay = true;
            let max = self.parser.screen().scrollback_len();
            let next = lines.min(max);
            self.parser.screen_mut().set_scrollback(next);
            return;
        }
        let current = self.parser.screen().scrollback();
        let max = self.parser.screen().scrollback_len();
        let next = current.saturating_add(lines).min(max);
        self.parser.screen_mut().set_scrollback(next);
    }

    /// Scroll down towards live output by `lines`. In the alternate-screen
    /// scrollback overlay, reaching the bottom re-enters the application.
    pub fn scroll_down(&mut self, lines: usize) {
        let current = self.parser.screen().scrollback();
        let next = current.saturating_sub(lines);
        self.parser.screen_mut().set_scrollback(next);
        if self.alt_overlay && next == 0 {
            self.leave_alt_overlay();
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        if self.alt_overlay {
            self.leave_alt_overlay();
        } else {
            self.parser.screen_mut().set_scrollback(0);
        }
    }

    pub fn set_scrollback(&mut self, offset: usize) {
        if self.alt_overlay && offset == 0 {
            self.leave_alt_overlay();
        } else {
            self.parser.screen_mut().set_scrollback(offset);
        }
    }

    /// Extract text between two viewport cells (inclusive), normalising the
    /// order so selections can be dragged in any direction. Trailing spaces
    /// on each selected row are trimmed.
    pub fn selection_text(&self, a: (u16, u16), b: (u16, u16)) -> String {
        let (start, end) = if a <= b { (a, b) } else { (b, a) };
        let screen = self.parser.screen();
        let mut lines: Vec<String> = Vec::new();
        let last_row = end.0.min(self.rows.saturating_sub(1));
        let last_col = end.1.min(self.cols.saturating_sub(1));
        for row in start.0.min(self.rows.saturating_sub(1))..=last_row {
            let col_start = if row == start.0 {
                start.1.min(self.cols.saturating_sub(1))
            } else {
                0
            };
            let col_end = if row == end.0 {
                last_col
            } else {
                self.cols.saturating_sub(1)
            };
            let mut line = String::new();
            let mut col = col_start;
            while col <= col_end {
                let Some(cell) = screen.cell(row, col) else {
                    break;
                };
                if cell.is_wide_continuation() {
                    col += 1;
                    continue;
                }
                let text = cell.contents();
                if text.is_empty() {
                    line.push(' ');
                } else {
                    line.push_str(text);
                }
                col += 1;
            }
            while line.ends_with(' ') {
                line.pop();
            }
            lines.push(line);
        }
        while lines.last().is_some_and(|l| l.is_empty()) {
            lines.pop();
        }
        lines.join("\n")
    }
}
