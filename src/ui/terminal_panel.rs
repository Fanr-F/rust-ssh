//! Terminal panel chrome and idle/connecting/connected/error/disconnected
//! overlay states.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::widgets::{Block, Borders, Widget};
use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::ssh::types::SshConnectionState;
use crate::terminal::emulator::TerminalEmulator;
use crate::terminal::render::{render_terminal, terminal_cursor_position, Selection};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TerminalPanelLayout {
    pub inner: Rect,
    pub cursor: Option<(u16, u16)>,
}

fn centered_lines(inner: Rect, buf: &mut Buffer, lines: &[(String, ratatui::style::Color, bool)]) {
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let total = lines.len() as u16;
    let start_y = inner.y + inner.height.saturating_sub(total) / 2;
    let width = usize::from(inner.width.saturating_sub(2));
    let mut y = start_y;
    for (text, color, bold) in lines {
        if y >= inner.bottom() {
            break;
        }
        // Wrap the text into chunks that fit the panel width.
        let wrapped = wrap_for_panel(text, width.max(1));
        for chunk in wrapped {
            if y >= inner.bottom() {
                break;
            }
            let w = UnicodeWidthStr::width(chunk.as_str()) as u16;
            let x = inner.x + inner.width.saturating_sub(w) / 2;
            let mut style = Style::default().fg(*color).bg(theme::SURFACE);
            if *bold {
                style = style.add_modifier(Modifier::BOLD);
            }
            buf.set_stringn(x, y, &chunk, usize::from(inner.width), style);
            y += 1;
        }
    }
}

fn wrap_for_panel(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut lines = Vec::new();
    for raw in text.split('\n') {
        let mut current = String::new();
        let mut current_width = 0usize;
        for word in raw.split(' ') {
            let word_w = UnicodeWidthStr::width(word);
            if current_width > 0 && current_width + 1 + word_w > width {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            if current_width > 0 {
                current.push(' ');
                current_width += 1;
            }
            if word_w > width {
                for ch in word.chars() {
                    let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
                    if current_width + w > width {
                        lines.push(std::mem::take(&mut current));
                        current_width = 0;
                    }
                    current.push(ch);
                    current_width += w;
                }
            } else {
                current.push_str(word);
                current_width += word_w;
            }
        }
        lines.push(current);
    }
    lines
}

fn draw_panel_block(area: Rect, buf: &mut Buffer, focused: bool) -> Rect {
    if area.width == 0 || area.height == 0 {
        return area;
    }
    buf.set_style(area, Style::default().bg(theme::SURFACE).fg(theme::TEXT));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(if focused {
            theme::BORDER_ACTIVE
        } else {
            theme::BORDER
        }))
        .style(Style::default().bg(theme::SURFACE));
    let inner = block.inner(area);
    Widget::render(block, area, buf);
    inner
}

/// Idle placeholder shown when no tabs are open.
pub fn draw_idle_panel(area: Rect, buf: &mut Buffer, error: Option<&str>, focused: bool) {
    let inner = draw_panel_block(area, buf, focused);
    if let Some(message) = error {
        let lines = vec![
            (format!("Connection failed: {message}"), theme::RED, true),
            (String::new(), theme::TEXT_DIM, false),
            (
                "Select a connection to begin".to_string(),
                theme::TEXT_DIM,
                false,
            ),
        ];
        centered_lines(inner, buf, &lines);
    } else {
        centered_lines(
            inner,
            buf,
            &[(
                "← Select a connection to begin".to_string(),
                theme::TEXT_DIM,
                false,
            )],
        );
    }
}

pub struct TerminalPanelParams<'a> {
    pub state: SshConnectionState,
    pub host: &'a str,
    pub error: Option<&'a str>,
    pub emulator: Option<&'a TerminalEmulator>,
    pub selection: Option<Selection>,
    pub focused: bool,
}

/// Draw a terminal tab's panel. Returns the inner area and (when visible) the
/// cursor position for the active terminal.
pub fn draw_terminal_panel(
    area: Rect,
    buf: &mut Buffer,
    params: TerminalPanelParams<'_>,
) -> TerminalPanelLayout {
    let inner = draw_panel_block(area, buf, params.focused);
    match params.state {
        SshConnectionState::Connecting => {
            centered_lines(
                inner,
                buf,
                &[(
                    format!("Connecting to {}…", params.host),
                    theme::YELLOW,
                    false,
                )],
            );
            TerminalPanelLayout {
                inner,
                cursor: None,
            }
        }
        SshConnectionState::Disconnected => {
            centered_lines(
                inner,
                buf,
                &[("Connection closed".to_string(), theme::YELLOW, false)],
            );
            TerminalPanelLayout {
                inner,
                cursor: None,
            }
        }
        SshConnectionState::Closing => {
            centered_lines(
                inner,
                buf,
                &[("Disconnecting…".to_string(), theme::YELLOW, false)],
            );
            TerminalPanelLayout {
                inner,
                cursor: None,
            }
        }
        SshConnectionState::Connected => {
            if let Some(emulator) = params.emulator {
                render_terminal(emulator, inner, buf, params.selection);
                let cursor = terminal_cursor_position(emulator, inner, params.focused);
                TerminalPanelLayout { inner, cursor }
            } else {
                TerminalPanelLayout {
                    inner,
                    cursor: None,
                }
            }
        }
    }
}

/// Error overlay (used by tests and transient states): draws the panel with a
/// centered red error message.
pub fn draw_error_panel(area: Rect, buf: &mut Buffer, message: &str, focused: bool) -> Rect {
    let inner = draw_panel_block(area, buf, focused);
    centered_lines(
        inner,
        buf,
        &[(format!("Error: {message}"), theme::RED, true)],
    );
    inner
}
