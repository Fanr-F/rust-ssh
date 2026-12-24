//! Small width-aware text helpers shared by widgets.

/// Truncate `text` to at most `max_width` terminal cells, appending `…` when
/// content is cut. Wide characters count as two cells.
pub fn truncate_display(text: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    if unicode_width::UnicodeWidthStr::width(text) <= max_width {
        return text.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let mut out = String::new();
    let mut width = 0usize;
    for ch in text.chars() {
        let w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + w + 1 > max_width {
            break;
        }
        out.push(ch);
        width += w;
    }
    out.push('…');
    out
}

/// Fill a rectangle with the given background style (keeps existing symbols).
pub fn fill_bg(
    buf: &mut ratatui::buffer::Buffer,
    area: ratatui::layout::Rect,
    style: ratatui::style::Style,
) {
    buf.set_style(area, style);
}
