//! Draggable, scrollable help popup generated from the keymap binding table.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::keymap::{docs_to_lines, Lang};

/// Reference geometry helper: popup is 50% wide and 80% tall, so the maximum
/// top-left position in percent is left 50%, top 20%. Kept for parity tests.
pub fn clamp_popup_position(left_pct: i32, top_pct: i32) -> (i32, i32) {
    (left_pct.clamp(0, 50), top_pct.clamp(0, 20))
}

/// Clamp a pixel/cell position so a popup of `popup_w` x `popup_h` stays fully
/// inside the screen.
pub fn clamp_popup_position_pixels(
    screen_w: u16,
    screen_h: u16,
    popup_w: u16,
    popup_h: u16,
    x: i32,
    y: i32,
) -> (u16, u16) {
    let max_x = i32::from(screen_w.saturating_sub(popup_w));
    let max_y = i32::from(screen_h.saturating_sub(popup_h));
    (
        x.clamp(0, max_x.max(0)) as u16,
        y.clamp(0, max_y.max(0)) as u16,
    )
}

/// Compute the popup rectangle for a screen and optional stored top-left.
pub fn help_popup_rect(screen: Rect, position: Option<(u16, u16)>) -> Rect {
    let width = (screen.width / 2)
        .max(40)
        .min(screen.width.saturating_sub(2).max(1))
        .min(screen.width);
    let height = ((u32::from(screen.height) * 4) / 5) as u16;
    let height = height.max(8).min(screen.height).max(1);
    let default_x = screen.x + screen.width.saturating_sub(width) / 2;
    let default_y = screen.y + screen.height.saturating_sub(height) / 2;
    let (x, y) = match position {
        Some((px, py)) => clamp_popup_position_pixels(
            screen.width,
            screen.height,
            width,
            height,
            i32::from(px),
            i32::from(py),
        ),
        None => (default_x, default_y),
    };
    Rect::new(screen.x + x, screen.y + y, width, height)
}

pub struct HelpState {
    pub lines: Vec<String>,
    pub scroll: usize,
    pub max_scroll: usize,
    pub viewport_height: usize,
    /// Stored top-left position after the user dragged the popup.
    pub position: Option<(u16, u16)>,
}

impl Default for HelpState {
    fn default() -> Self {
        Self::new(Lang::En)
    }
}

impl HelpState {
    pub fn new(lang: Lang) -> Self {
        Self {
            lines: docs_to_lines(lang),
            scroll: 0,
            max_scroll: 0,
            viewport_height: 1,
            position: None,
        }
    }

    pub fn scroll_up(&mut self, lines: usize) {
        self.scroll = self.scroll.saturating_sub(lines);
    }

    pub fn scroll_down(&mut self, lines: usize) {
        self.scroll = (self.scroll + lines).min(self.max_scroll);
    }

    pub fn drag_to(&mut self, screen: Rect, popup: Rect, dx: i32, dy: i32) {
        let current_x = i32::from(popup.x.saturating_sub(screen.x));
        let current_y = i32::from(popup.y.saturating_sub(screen.y));
        let clamped = clamp_popup_position_pixels(
            screen.width,
            screen.height,
            popup.width,
            popup.height,
            current_x + dx,
            current_y + dy,
        );
        self.position = Some(clamped);
    }
}

fn wrap_line(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    let mut current = String::new();
    let mut current_width = 0usize;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if current_width + w > width {
            out.push(std::mem::take(&mut current));
            current_width = 0;
        }
        current.push(ch);
        current_width += w;
    }
    out.push(current);
    out
}

/// Draw the help popup and update `max_scroll`/`viewport_height`. Returns the
/// popup rectangle for mouse dragging.
pub fn draw_help_popup(screen: Rect, buf: &mut Buffer, state: &mut HelpState) -> Rect {
    let rect = help_popup_rect(screen, state.position);
    Clear.render(rect, buf);
    buf.set_style(rect, Style::default().bg(theme::BG).fg(theme::TEXT));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER_ACTIVE).bg(theme::BG))
        .style(Style::default().bg(theme::BG).fg(theme::TEXT))
        .title(" Help — F1 / Esc to close ");
    let inner = block.inner(rect);
    Widget::render(block, rect, buf);
    if inner.width == 0 || inner.height == 0 {
        state.viewport_height = 1;
        state.max_scroll = 0;
        state.scroll = 0;
        return rect;
    }

    let width = usize::from(inner.width.saturating_sub(1));
    let wrapped: Vec<String> = state
        .lines
        .iter()
        .flat_map(|line| wrap_line(line, width))
        .collect();
    let visible = usize::from(inner.height);
    state.viewport_height = visible;
    state.max_scroll = wrapped.len().saturating_sub(visible);
    if state.scroll > state.max_scroll {
        state.scroll = state.max_scroll;
    }

    for (row, line) in wrapped.iter().skip(state.scroll).take(visible).enumerate() {
        let style = if line.contains("──") {
            Style::default()
                .fg(theme::CYAN)
                .bg(theme::BG)
                .add_modifier(Modifier::BOLD)
        } else if line.starts_with("Only active") || line.starts_with("Command mode is persistent")
        {
            Style::default().fg(theme::TEXT_DIM).bg(theme::BG)
        } else {
            Style::default().fg(theme::TEXT_NORMAL).bg(theme::BG)
        };
        buf.set_stringn(
            inner.x,
            inner.y + row as u16,
            line,
            usize::from(inner.width),
            style,
        );
    }

    // Scroll position indicator in the bottom-right border cell.
    if state.max_scroll > 0 {
        let indicator = format!(" {}/{} ", state.scroll, state.max_scroll);
        let w = UnicodeWidthStr::width(indicator.as_str()) as u16;
        if w + 2 <= rect.width {
            buf.set_stringn(
                rect.x + rect.width - w - 1,
                rect.y + rect.height - 1,
                indicator,
                usize::from(w),
                Style::default().fg(theme::TEXT_DIM).bg(theme::BG),
            );
        }
    }
    rect
}
