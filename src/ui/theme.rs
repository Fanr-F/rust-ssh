//! Tokyo Night palette. Every colour used by the TUI is defined here (or
//! derived from the ANSI palette helper below for remote terminal content).

use ratatui::style::{Color, Modifier, Style};

use crate::types::{StatusKind, StatusMessage};

pub const BG: Color = Color::Rgb(0x16, 0x16, 0x1e);
pub const SURFACE: Color = Color::Rgb(0x1a, 0x1b, 0x26);
pub const SURFACE_ACTIVE: Color = Color::Rgb(0x1f, 0x23, 0x35);
pub const SURFACE_HOVER: Color = Color::Rgb(0x29, 0x2e, 0x42);
pub const BORDER: Color = Color::Rgb(0x3b, 0x42, 0x61);
pub const BORDER_ACTIVE: Color = Color::Rgb(0x7a, 0xa2, 0xf7);
pub const TEXT: Color = Color::Rgb(0xc0, 0xca, 0xf5);
pub const TEXT_NORMAL: Color = Color::Rgb(0xa9, 0xb1, 0xd6);
pub const TEXT_DIM: Color = Color::Rgb(0x56, 0x5f, 0x89);
pub const TEXT_MUTED: Color = Color::Rgb(0x41, 0x48, 0x68);
pub const BLUE: Color = Color::Rgb(0x7a, 0xa2, 0xf7);
pub const CYAN: Color = Color::Rgb(0x7d, 0xcf, 0xff);
pub const GREEN: Color = Color::Rgb(0x9e, 0xce, 0x6a);
pub const YELLOW: Color = Color::Rgb(0xe0, 0xaf, 0x68);
pub const RED: Color = Color::Rgb(0xf7, 0x76, 0x8e);
pub const MAGENTA: Color = Color::Rgb(0xbb, 0x9a, 0xf7);
pub const SELECTION: Color = Color::Rgb(0x33, 0x46, 0x7c);
pub const STATUS_BG: Color = Color::Rgb(0x24, 0x28, 0x3b);
pub const OVERLAY: Color = Color::Rgb(0x00, 0x00, 0x00);

/// Base style for the whole application.
pub fn base_style() -> Style {
    Style::default().fg(TEXT).bg(BG)
}

pub fn panel_style() -> Style {
    Style::default().fg(TEXT).bg(SURFACE)
}

pub fn block_style(focused: bool) -> Style {
    Style::default()
        .fg(if focused { BORDER_ACTIVE } else { BORDER })
        .bg(BG)
}

pub fn selection_style() -> Style {
    Style::default().fg(TEXT).bg(SELECTION)
}

pub fn status_color(kind: StatusKind) -> Color {
    match kind {
        StatusKind::Info => CYAN,
        StatusKind::Success => GREEN,
        StatusKind::Warning => YELLOW,
        StatusKind::Error => RED,
    }
}

pub fn status_style(status: &StatusMessage) -> Style {
    Style::default().fg(status_color(status.kind)).bg(STATUS_BG)
}

/// Convert a standard ANSI 256-colour index into an RGB colour suitable for
/// rendering remote terminal cells. Indices 0-15 use a Tokyo Night tuned
/// palette so terminal output matches the rest of the UI.
pub fn ansi_indexed_color(index: u8) -> Color {
    const BASIC: [Color; 16] = [
        Color::Rgb(0x15, 0x16, 0x1e), // black
        Color::Rgb(0xf7, 0x76, 0x8e), // red
        Color::Rgb(0x9e, 0xce, 0x6a), // green
        Color::Rgb(0xe0, 0xaf, 0x68), // yellow
        Color::Rgb(0x7a, 0xa2, 0xf7), // blue
        Color::Rgb(0xbb, 0x9a, 0xf7), // magenta
        Color::Rgb(0x7d, 0xcf, 0xff), // cyan
        Color::Rgb(0xa9, 0xb1, 0xd6), // white
        Color::Rgb(0x41, 0x48, 0x68), // bright black
        Color::Rgb(0xf7, 0x76, 0x8e), // bright red
        Color::Rgb(0x9e, 0xce, 0x6a), // bright green
        Color::Rgb(0xe0, 0xaf, 0x68), // bright yellow
        Color::Rgb(0x7a, 0xa2, 0xf7), // bright blue
        Color::Rgb(0xbb, 0x9a, 0xf7), // bright magenta
        Color::Rgb(0x7d, 0xcf, 0xff), // bright cyan
        Color::Rgb(0xc0, 0xca, 0xf5), // bright white
    ];
    match index {
        0..=15 => BASIC[index as usize],
        16..=231 => {
            let i = index - 16;
            let r = i / 36;
            let g = (i % 36) / 6;
            let b = i % 6;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color::Rgb(level(r), level(g), level(b))
        }
        232..=255 => {
            let gray = 8 + (index - 232) * 10;
            Color::Rgb(gray, gray, gray)
        }
    }
}

pub fn rgb_color(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

pub fn bold_style(color: Color) -> Style {
    Style::default().fg(color).add_modifier(Modifier::BOLD)
}

pub fn dim_style() -> Style {
    Style::default().fg(TEXT_DIM).bg(BG)
}
