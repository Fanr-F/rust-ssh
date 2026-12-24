//! SFTP dual-panel view renderer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Widget};
use unicode_width::UnicodeWidthStr;

use super::text::truncate_display;
use super::theme;
use crate::sftp::file_list::format_file_line;
use crate::sftp::tab::{SftpState, HELP_LINE_DEFAULT, HELP_LINE_TRANSFER};
use crate::sftp::types::PanelSide;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SftpViewInfo {
    pub local_inner: Rect,
    pub remote_inner: Rect,
    /// Hardware cursor position when in command mode (before modal checks).
    pub cmd_cursor: Option<(u16, u16)>,
}

fn draw_panel(
    rect: Rect,
    buf: &mut Buffer,
    side: PanelSide,
    state: &mut SftpState,
    focused: bool,
) -> Rect {
    let is_active = focused && state.active_side == side;
    buf.set_style(rect, Style::default().bg(theme::SURFACE).fg(theme::TEXT));
    let title = match side {
        PanelSide::Local => " Local ",
        PanelSide::Remote => " Remote ",
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if is_active {
            theme::BORDER_ACTIVE
        } else {
            theme::BORDER
        }))
        .style(Style::default().bg(theme::SURFACE))
        .title(title);
    let inner = block.inner(rect);
    Widget::render(block, rect, buf);
    if inner.width == 0 || inner.height == 0 {
        return inner;
    }

    let panel = state.panel_mut(side);
    let resized = panel.viewport_height != inner.height;
    panel.viewport_height = inner.height;
    if resized {
        panel.ensure_visible();
    } else {
        panel.clamp_scroll();
    }
    let width = usize::from(inner.width);
    let start = panel.scroll_offset;
    let end = (start + usize::from(inner.height)).min(panel.items.len());
    for (row, index) in (start..end).enumerate() {
        let Some(item) = panel.items.get(index) else {
            break;
        };
        let y = inner.y + row as u16;
        let is_selected = index == panel.selected_index;
        let style = if is_selected {
            theme::selection_style()
        } else {
            Style::default().fg(theme::TEXT_DIM).bg(theme::SURFACE)
        };
        if is_selected {
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        }
        let line = truncate_display(&format_file_line(item), width);
        buf.set_stringn(inner.x, y, line, width, style);
    }
    inner
}

/// Render the SFTP tab content (header, hints, dual panels, command/help line).
pub fn draw_sftp_view(
    area: Rect,
    buf: &mut Buffer,
    state: &mut SftpState,
    focused: bool,
) -> SftpViewInfo {
    let mut info = SftpViewInfo::default();
    if area.width == 0 || area.height == 0 {
        return info;
    }
    buf.set_style(area, Style::default().bg(theme::BG).fg(theme::TEXT));

    // Header: paths for both panels.
    let header_y = area.y;
    let half = area.width / 2;
    let local_style = Style::default()
        .fg(if focused && state.active_side == PanelSide::Local {
            theme::CYAN
        } else {
            theme::TEXT_DIM
        })
        .bg(theme::BG);
    let remote_style = Style::default()
        .fg(if focused && state.active_side == PanelSide::Remote {
            theme::CYAN
        } else {
            theme::TEXT_DIM
        })
        .bg(theme::BG);
    let local_text = truncate_display(
        &format!(" Local: {}", state.local.current_path),
        usize::from(half),
    );
    buf.set_stringn(area.x, header_y, local_text, usize::from(half), local_style);
    let remote_width = area.width.saturating_sub(half);
    let remote_text = truncate_display(
        &format!(" Remote: {}", state.remote.current_path),
        usize::from(remote_width),
    );
    buf.set_stringn(
        area.x + half,
        header_y,
        remote_text,
        usize::from(remote_width),
        remote_style,
    );

    if area.height == 1 {
        return info;
    }
    // Hints line.
    let hints = " SFTP | Tab: switch  Up/Down: select  Enter: open  Bksp: parent  :: command  Ctrl+U: upload  Ctrl+D: download";
    let hints_text = truncate_display(hints, usize::from(area.width));
    buf.set_stringn(
        area.x,
        area.y + 1,
        hints_text,
        usize::from(area.width),
        Style::default().fg(theme::TEXT_MUTED).bg(theme::BG),
    );

    if area.height < 3 {
        return info;
    }

    let panels_y = area.y + 2;
    let bottom_y = area.bottom() - 1;
    let panels_height = bottom_y.saturating_sub(panels_y);
    let left_width = area.width / 2;
    let right_width = area.width.saturating_sub(left_width);
    let left_rect = Rect::new(area.x, panels_y, left_width, panels_height);
    let right_rect = Rect::new(area.x + left_width, panels_y, right_width, panels_height);
    if panels_height > 0 {
        info.local_inner = draw_panel(left_rect, buf, PanelSide::Local, state, focused);
        info.remote_inner = draw_panel(right_rect, buf, PanelSide::Remote, state, focused);
    }

    // Bottom line: command prompt or mode help.
    buf.set_style(
        Rect::new(area.x, bottom_y, area.width, 1),
        Style::default().bg(theme::BG).fg(theme::TEXT),
    );
    if state.cmd_mode {
        let sanitized: String = state
            .cmd_buffer
            .chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .collect();
        let chars: Vec<char> = sanitized.chars().collect();
        let avail = usize::from(area.width.saturating_sub(4)).max(1);
        let cursor = state.cmd_cursor.min(chars.len());
        let start = if cursor >= avail {
            cursor + 1 - avail
        } else {
            0
        };
        let visible: String = chars.iter().skip(start).take(avail).collect();
        buf.set_stringn(
            area.x + 1,
            bottom_y,
            "> ",
            2,
            Style::default().fg(theme::CYAN).bg(theme::BG),
        );
        buf.set_stringn(
            area.x + 3,
            bottom_y,
            &visible,
            avail,
            Style::default().fg(theme::TEXT).bg(theme::BG),
        );
        let before: String = sanitized.chars().take(cursor).collect();
        let before_width = UnicodeWidthStr::width(before.as_str()) as u16;
        let max_offset = area.width.saturating_sub(4).max(1);
        let offset = before_width.min(max_offset.saturating_sub(1));
        info.cmd_cursor = Some((area.x + 3 + offset, bottom_y));
    } else {
        let (text, color) = if state.is_transferring() {
            (HELP_LINE_TRANSFER, theme::YELLOW)
        } else {
            (HELP_LINE_DEFAULT, theme::TEXT_DIM)
        };
        let line = truncate_display(text, usize::from(area.width.saturating_sub(1)));
        buf.set_stringn(
            area.x + 1,
            bottom_y,
            line,
            usize::from(area.width.saturating_sub(1)),
            Style::default().fg(color).bg(theme::BG),
        );
    }
    info
}
