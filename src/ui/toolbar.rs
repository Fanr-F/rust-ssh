//! Top toolbar with clickable shortcut buttons derived from the binding table.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use unicode_width::UnicodeWidthStr;

use super::text::truncate_display;
use super::theme;
use crate::keymap::{binding_shortcut, FocusZone};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ToolbarAction {
    New,
    Edit,
    Connect,
    Delete,
    Quit,
    Help,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolbarHit {
    pub action: ToolbarAction,
    pub rect: Rect,
}

struct Item {
    action: ToolbarAction,
    label: &'static str,
    binding_id: &'static str,
    color: ratatui::style::Color,
}

fn items() -> [Item; 6] {
    [
        Item {
            action: ToolbarAction::New,
            label: "new",
            binding_id: "sidebar.add",
            color: theme::GREEN,
        },
        Item {
            action: ToolbarAction::Edit,
            label: "edit",
            binding_id: "sidebar.edit",
            color: theme::YELLOW,
        },
        Item {
            action: ToolbarAction::Connect,
            label: "connect",
            binding_id: "sidebar.connect",
            color: theme::BLUE,
        },
        Item {
            action: ToolbarAction::Delete,
            label: "delete",
            binding_id: "sidebar.delete",
            color: theme::RED,
        },
        Item {
            action: ToolbarAction::Quit,
            label: "quit",
            binding_id: "app.quit",
            color: theme::MAGENTA,
        },
        Item {
            action: ToolbarAction::Help,
            label: "help",
            binding_id: "help.toggle",
            color: theme::CYAN,
        },
    ]
}

/// Draw the toolbar and return clickable rectangles for each button.
pub fn draw_toolbar(area: Rect, buf: &mut Buffer, focus: Option<FocusZone>) -> Vec<ToolbarHit> {
    let mut hits = Vec::new();
    if area.width == 0 || area.height == 0 {
        return hits;
    }
    let y = area.y;
    buf.set_style(area, Style::default().bg(theme::SURFACE).fg(theme::TEXT));

    // Leading accent bar.
    let mut x = area.x;
    if x < area.right() {
        buf.set_stringn(
            x,
            y,
            "▌",
            1,
            Style::default().fg(theme::CYAN).bg(theme::SURFACE),
        );
        x += 1;
    }

    // Right-aligned focus indicator (drawn first so buttons can take priority).
    let focus_labels = [
        (FocusZone::Sidebar, "sidebar"),
        (FocusZone::Terminal, "terminal"),
        (FocusZone::Sftp, "sftp"),
    ];
    let mut focus_spans: Vec<(String, ratatui::style::Color)> = Vec::new();
    for (index, (zone, label)) in focus_labels.iter().enumerate() {
        if index > 0 {
            focus_spans.push((" │ ".to_string(), theme::TEXT_MUTED));
        }
        let color = if focus == Some(*zone) {
            theme::CYAN
        } else {
            theme::TEXT_DIM
        };
        focus_spans.push((format!(" {label} "), color));
    }
    let focus_width: u16 = focus_spans
        .iter()
        .map(|(s, _)| UnicodeWidthStr::width(s.as_str()) as u16)
        .sum();
    let focus_start = area.right().saturating_sub(focus_width);

    // Buttons.
    for item in items() {
        let shortcut = binding_shortcut(item.binding_id);
        let label = format!(" {}[{}] ", item.label, shortcut);
        let width = UnicodeWidthStr::width(label.as_str()) as u16;
        if x + width > area.right() {
            break;
        }
        let base = Style::default().bg(theme::SURFACE);
        buf.set_stringn(x, y, &label, usize::from(width), base.fg(item.color));
        // Draw the shortcut hint inside the brackets in a muted colour.
        let label_start = format!(" {}", item.label);
        let hint = format!("[{shortcut}]");
        let hint_x = x + UnicodeWidthStr::width(label_start.as_str()) as u16;
        if hint_x + UnicodeWidthStr::width(hint.as_str()) as u16 <= area.right() {
            buf.set_stringn(
                hint_x,
                y,
                &hint,
                usize::from(width),
                base.fg(theme::TEXT_MUTED),
            );
        }
        hits.push(ToolbarHit {
            action: item.action,
            rect: Rect::new(x, y, width.min(area.right() - x), 1),
        });
        x += width;
    }

    // Focus hints only when there is free space after the buttons.
    if x < focus_start {
        let mut fx = focus_start;
        for (text, color) in focus_spans {
            let w = UnicodeWidthStr::width(text.as_str()) as u16;
            if fx + w <= area.right() {
                buf.set_stringn(
                    fx,
                    y,
                    text,
                    usize::from(w),
                    Style::default().fg(color).bg(theme::SURFACE),
                );
            }
            fx += w;
        }
    }

    // Keep the unused tail clean.
    if x < area.right() && x < focus_start {
        let start = x;
        let end = focus_start.min(area.right());
        if end > start {
            buf.set_style(
                Rect::new(start, y, end - start, 1),
                Style::default().bg(theme::SURFACE),
            );
        }
    }
    let _ = truncate_display("", 0);
    hits
}
