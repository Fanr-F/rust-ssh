//! Render a `TerminalEmulator` grid into a ratatui buffer using the Tokyo
//! Night palette (including ANSI 256-colour conversion from `ui::theme`).

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::emulator::TerminalEmulator;
use crate::ui::theme;

pub type Selection = ((u16, u16), (u16, u16));

fn normalize_selection(selection: Selection) -> ((u16, u16), (u16, u16)) {
    if selection.0 <= selection.1 {
        selection
    } else {
        (selection.1, selection.0)
    }
}

fn is_selected(row: u16, col: u16, selection: Option<((u16, u16), (u16, u16))>) -> bool {
    let Some((start, end)) = selection else {
        return false;
    };
    let pos = (row, col);
    pos >= start && pos <= end
}

fn map_vt_color(color: vt100::Color) -> Option<ratatui::style::Color> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(index) => Some(theme::ansi_indexed_color(index)),
        vt100::Color::Rgb(r, g, b) => Some(theme::rgb_color(r, g, b)),
    }
}

fn cell_style(
    cell: &vt100::Cell,
    row: u16,
    col: u16,
    selection: Option<((u16, u16), (u16, u16))>,
) -> Style {
    let inverse = cell.inverse();
    let mut fg = map_vt_color(cell.fgcolor()).unwrap_or(theme::TEXT);
    let mut bg = map_vt_color(cell.bgcolor()).unwrap_or(theme::SURFACE);
    if inverse {
        std::mem::swap(&mut fg, &mut bg);
    }
    let mut style = Style::default().fg(fg).bg(bg);
    if is_selected(row, col, selection) {
        style = Style::default().fg(theme::TEXT).bg(theme::SELECTION);
    }
    if cell.bold() {
        style = style.add_modifier(Modifier::BOLD);
    }
    if cell.italic() {
        style = style.add_modifier(Modifier::ITALIC);
    }
    if cell.underline() {
        style = style.add_modifier(Modifier::UNDERLINED);
    }
    style
}

/// Render the terminal viewport into `area` of `buf`.
pub fn render_terminal(
    emulator: &TerminalEmulator,
    area: Rect,
    buf: &mut Buffer,
    selection: Option<Selection>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let selection = selection.map(normalize_selection);
    buf.set_style(area, Style::default().fg(theme::TEXT).bg(theme::SURFACE));

    let screen = emulator.screen();
    let rows = emulator.rows().min(area.height);
    let cols = emulator.cols().min(area.width);
    for row in 0..rows {
        let mut col = 0u16;
        while col < cols {
            let Some(cell) = screen.cell(row, col) else {
                break;
            };
            if cell.is_wide_continuation() {
                col += 1;
                continue;
            }
            let raw = cell.contents();
            let symbol = if raw.is_empty() { " " } else { raw };
            let width = (UnicodeWidthStr::width(symbol).max(1) as u16).min(cols - col);
            let style = cell_style(cell, row, col, selection);
            let x = area.x + col;
            let y = area.y + row;
            buf.set_stringn(x, y, symbol, usize::from(width), style);
            col += width;
        }
    }
}

/// Cursor position in absolute screen coordinates, or `None` when the cursor
/// should be hidden (unfocused tab, hidden by the remote, or outside area).
pub fn terminal_cursor_position(
    emulator: &TerminalEmulator,
    area: Rect,
    focused: bool,
) -> Option<(u16, u16)> {
    if !focused
        || emulator.hide_cursor()
        || emulator.is_alt_overlay()
        || area.width == 0
        || area.height == 0
    {
        return None;
    }
    let (row, col) = emulator.cursor_position();
    if row >= area.height.min(emulator.rows()) || col >= area.width.min(emulator.cols()) {
        return None;
    }
    Some((area.x + col, area.y + row))
}
