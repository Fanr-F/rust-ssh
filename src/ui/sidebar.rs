//! Connection sidebar listing saved connections with selection and live dots.

use std::collections::HashSet;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Widget};

use super::text::truncate_display;
use super::theme;
use crate::types::ConnectionConfig;

pub const ITEM_LINES: u16 = 2;

/// Draw the sidebar. `scroll` is the first visible item index, adjusted so the
/// selected connection stays inside the viewport.
pub fn draw_sidebar(
    area: Rect,
    buf: &mut Buffer,
    connections: &[ConnectionConfig],
    selected: usize,
    live_ids: &HashSet<String>,
    focused: bool,
    scroll: &mut usize,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    buf.set_style(area, Style::default().bg(theme::BG).fg(theme::TEXT));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused {
            theme::BORDER_ACTIVE
        } else {
            theme::BORDER
        }))
        .style(Style::default().bg(theme::BG))
        .title(" Connections ");
    let inner = block.inner(area);
    Widget::render(block, area, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if connections.is_empty() {
        *scroll = 0;
        buf.set_stringn(
            inner.x,
            inner.y,
            truncate_display(" No connections", usize::from(inner.width)),
            usize::from(inner.width),
            Style::default().fg(theme::TEXT_DIM).bg(theme::BG),
        );
        if inner.height > 1 {
            buf.set_stringn(
                inner.x,
                inner.y + 1,
                truncate_display(" Press A to add", usize::from(inner.width)),
                usize::from(inner.width),
                Style::default().fg(theme::TEXT_MUTED).bg(theme::BG),
            );
        }
        return;
    }

    let visible_count = usize::from((inner.height / ITEM_LINES).max(1));
    let selected = selected.min(connections.len().saturating_sub(1));
    if selected < *scroll {
        *scroll = selected;
    } else if selected >= *scroll + visible_count {
        *scroll = selected + 1 - visible_count;
    }
    let max_scroll = connections.len().saturating_sub(visible_count);
    if *scroll > max_scroll {
        *scroll = max_scroll;
    }

    for (row_offset, (index, connection)) in connections
        .iter()
        .enumerate()
        .skip(*scroll)
        .take(visible_count)
        .enumerate()
    {
        let y = inner.y + row_offset as u16 * ITEM_LINES;
        if y >= inner.bottom() {
            break;
        }
        let is_selected = index == selected;
        let row_bg = if is_selected {
            theme::SURFACE_ACTIVE
        } else {
            theme::BG
        };
        let name_fg = if is_selected {
            theme::TEXT
        } else {
            theme::TEXT_NORMAL
        };
        buf.set_style(
            Rect::new(inner.x, y, inner.width, 1),
            Style::default().bg(row_bg).fg(name_fg),
        );
        let dot = if live_ids.contains(&connection.id) {
            '●'
        } else {
            '○'
        };
        let line = truncate_display(
            &format!(" {dot} {}", connection.name),
            usize::from(inner.width),
        );
        buf.set_stringn(
            inner.x,
            y,
            line,
            usize::from(inner.width),
            Style::default().fg(name_fg).bg(row_bg),
        );
        if y + 1 < inner.bottom() {
            buf.set_style(
                Rect::new(inner.x, y + 1, inner.width, 1),
                Style::default().bg(row_bg).fg(theme::TEXT_DIM),
            );
            let sub = truncate_display(
                &format!(
                    "   {}@{}:{}",
                    connection.username, connection.host, connection.port
                ),
                usize::from(inner.width),
            );
            buf.set_stringn(
                inner.x,
                y + 1,
                sub,
                usize::from(inner.width),
                Style::default().fg(theme::TEXT_DIM).bg(row_bg),
            );
        }
    }
}
