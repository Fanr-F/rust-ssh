//! Draggable one-column divider between sidebar and main content.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::theme;

pub const MIN_SIDEBAR_WIDTH: u16 = 18;
pub const MAX_SIDEBAR_WIDTH: u16 = 48;
pub const DEFAULT_SIDEBAR_WIDTH: u16 = 28;

pub fn draw_divider(area: Rect, buf: &mut Buffer) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    buf.set_style(area, Style::default().bg(theme::BG).fg(theme::BORDER));
    for y in area.top()..area.bottom() {
        buf.set_stringn(
            area.x,
            y,
            "│",
            usize::from(area.width),
            Style::default().fg(theme::BORDER).bg(theme::BG),
        );
    }
}

/// Clamp a requested sidebar width to the allowed range and available screen.
pub fn clamp_sidebar_width(requested: u16, total_width: u16) -> u16 {
    let min_width = MIN_SIDEBAR_WIDTH.min(total_width.saturating_sub(4));
    let max_width = MAX_SIDEBAR_WIDTH
        .min(total_width.saturating_sub(12))
        .max(min_width);
    requested.clamp(min_width, max_width)
}
