//! One-line status bar showing operation results and errors.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::text::truncate_display;
use super::theme;
use crate::types::StatusMessage;

pub fn draw_status_bar(area: Rect, buf: &mut Buffer, status: &StatusMessage) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    buf.set_style(
        area,
        Style::default().fg(theme::TEXT_DIM).bg(theme::STATUS_BG),
    );
    let text = truncate_display(&format!(" {}", status.text), usize::from(area.width));
    buf.set_stringn(
        area.x,
        area.y,
        text,
        usize::from(area.width),
        theme::status_style(status),
    );
}
