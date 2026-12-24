//! Modal confirmation dialog model and renderer.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::widgets::{Block, Borders, Clear, Widget};
use unicode_width::UnicodeWidthStr;

use super::theme;

/// Description of a confirmation request. Resolution lives in the caller
/// (modal state in `App`, or a oneshot responder for background SFTP tasks).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmRequest {
    pub title: String,
    pub message: String,
    pub confirm_label: String,
    pub cancel_label: String,
    /// Render the confirm button in the danger colour.
    pub danger: bool,
}

impl ConfirmRequest {
    pub fn new(title: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            confirm_label: "Confirm".to_string(),
            cancel_label: "Cancel".to_string(),
            danger: false,
        }
    }

    pub fn confirm_label(mut self, label: impl Into<String>) -> Self {
        self.confirm_label = label.into();
        self
    }

    pub fn cancel_label(mut self, label: impl Into<String>) -> Self {
        self.cancel_label = label.into();
        self
    }

    pub fn danger(mut self, danger: bool) -> Self {
        self.danger = danger;
        self
    }
}

/// Clickable rectangles produced by rendering the dialog.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfirmHitAreas {
    pub cancel_button: Rect,
    pub confirm_button: Rect,
    pub dialog: Rect,
}

/// Dialog geometry: centered box, width 56 (clamped to screen), height based
/// on wrapped message lines.
pub fn confirm_dialog_area(area: Rect) -> Rect {
    let max_width = area.width.saturating_sub(4).min(56);
    let width = if max_width < 20 {
        20.min(area.width)
    } else {
        max_width
    };
    let max_height = area.height.saturating_sub(2).min(9);
    let height = if max_height < 6 {
        6.min(area.height)
    } else {
        max_height
    };
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    Rect::new(x, y, width, height)
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return Vec::new();
    }
    let mut lines = Vec::new();
    for raw_line in text.lines() {
        let mut current = String::new();
        let mut current_width = 0usize;
        for word in raw_line.split(' ') {
            let word_width = UnicodeWidthStr::width(word);
            if current_width > 0 && current_width + 1 + word_width > width {
                lines.push(std::mem::take(&mut current));
                current_width = 0;
            }
            if current_width > 0 {
                current.push(' ');
                current_width += 1;
            }
            if word_width > width {
                // Hard-wrap overlong words.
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
                current_width += word_width;
            }
        }
        lines.push(current);
    }
    if lines.is_empty() {
        lines.push(String::new());
    }
    lines
}

/// Render the confirm dialog. `focused_button`: 0 = Cancel, 1 = Confirm.
pub fn render_confirm_dialog(
    buf: &mut Buffer,
    area: Rect,
    request: &ConfirmRequest,
    focused_button: usize,
) -> ConfirmHitAreas {
    let dialog = confirm_dialog_area(area);
    if dialog.width < 4 || dialog.height < 4 {
        return ConfirmHitAreas {
            dialog,
            ..Default::default()
        };
    }
    Clear.render(dialog, buf);
    buf.set_style(dialog, Style::default().bg(theme::BG).fg(theme::TEXT));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::BORDER_ACTIVE).bg(theme::BG))
        .style(Style::default().bg(theme::BG).fg(theme::TEXT))
        .title(format!("  {}  ", request.title));
    let inner = block.inner(dialog);
    Widget::render(block, dialog, buf);

    let text_width = usize::from(inner.width.saturating_sub(2));
    let lines = wrap_text(&request.message, text_width);
    let max_lines = usize::from(inner.height.saturating_sub(3)).max(1);
    for (i, line) in lines.iter().take(max_lines).enumerate() {
        let y = inner.y + i as u16;
        buf.set_stringn(
            inner.x + 1,
            y,
            line,
            text_width,
            Style::default().fg(theme::TEXT).bg(theme::BG),
        );
    }

    let button_y = dialog.y + dialog.height.saturating_sub(2);
    let cancel_label = format!(" {} ", request.cancel_label);
    let confirm_label = format!(" {} ", request.confirm_label);
    let cancel_width = UnicodeWidthStr::width(cancel_label.as_str()) as u16 + 2;
    let confirm_width = UnicodeWidthStr::width(confirm_label.as_str()) as u16 + 2;
    let gap = 2u16;
    let total = cancel_width + gap + confirm_width;
    let start_x = dialog.x + dialog.width.saturating_sub(total) / 2;

    let cancel_rect = Rect::new(start_x, button_y, cancel_width, 1);
    let confirm_rect = Rect::new(start_x + cancel_width + gap, button_y, confirm_width, 1);

    let draw_button = |buf: &mut Buffer, rect: Rect, label: &str, selected: bool, base_fg| {
        let style = if selected {
            Style::default()
                .fg(theme::BG)
                .bg(theme::BORDER_ACTIVE)
                .add_modifier(ratatui::style::Modifier::BOLD)
        } else {
            Style::default().fg(base_fg).bg(theme::BG)
        };
        buf.set_stringn(
            rect.x,
            rect.y,
            format!("[{label}]"),
            usize::from(rect.width),
            style,
        );
    };
    draw_button(
        buf,
        cancel_rect,
        cancel_label.trim(),
        focused_button == 0,
        theme::TEXT_DIM,
    );
    draw_button(
        buf,
        confirm_rect,
        confirm_label.trim(),
        focused_button == 1,
        if request.danger {
            theme::RED
        } else {
            theme::TEXT
        },
    );

    ConfirmHitAreas {
        cancel_button: cancel_rect,
        confirm_button: confirm_rect,
        dialog,
    }
}
