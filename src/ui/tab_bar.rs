//! Multi-tab bar with per-tab hit rectangles for mouse switching/closing.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use unicode_width::UnicodeWidthStr;

use super::text::truncate_display;
use super::theme;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabBarItem {
    pub id: String,
    pub title: String,
}

/// Draw the tab bar and return `(tab_id, rect)` hit regions.
pub fn draw_tab_bar(
    area: Rect,
    buf: &mut Buffer,
    tabs: &[TabBarItem],
    active_id: Option<&str>,
) -> Vec<(String, Rect)> {
    let mut hits = Vec::new();
    if area.width == 0 || area.height == 0 {
        return hits;
    }
    let y = area.y;
    buf.set_style(area, Style::default().bg(theme::BG).fg(theme::TEXT_DIM));

    let mut x = area.x + 1;
    if x >= area.right() {
        return hits;
    }

    if tabs.is_empty() {
        buf.set_stringn(
            x,
            y,
            " No open tabs",
            usize::from(area.right() - x),
            Style::default().fg(theme::TEXT_MUTED).bg(theme::BG),
        );
        return hits;
    }

    for (index, tab) in tabs.iter().enumerate() {
        let remaining = usize::from(area.right().saturating_sub(x));
        if remaining < 4 {
            break;
        }
        let is_active = active_id == Some(tab.id.as_str());
        let prefix = format!(" {} ", index + 1);
        let label = format!(" {prefix}{} ", tab.title);
        let full_width = UnicodeWidthStr::width(label.as_str());
        let width = full_width.min(remaining) as u16;
        let style = if is_active {
            Style::default()
                .fg(theme::TEXT)
                .bg(theme::SURFACE_ACTIVE)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::TEXT_DIM).bg(theme::BG)
        };
        let text = if full_width > remaining {
            truncate_display(&label, remaining)
        } else {
            label
        };
        buf.set_stringn(x, y, text, usize::from(width), style);
        if is_active {
            // Accent underline marker on the leading cell.
            buf.set_stringn(
                x,
                y,
                "▎",
                1,
                Style::default().fg(theme::CYAN).bg(theme::SURFACE_ACTIVE),
            );
        }
        hits.push((tab.id.clone(), Rect::new(x, y, width, 1)));
        x += width;
    }
    hits
}
