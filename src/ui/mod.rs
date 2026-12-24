//! TUI theme, models, widgets and rendering helpers.

pub mod confirm_dialog;
pub mod connection_form;
pub mod divider;
pub mod form_model;
pub mod help_popup;
pub mod password_field;
pub mod sftp_view;
pub mod sidebar;
pub mod status_bar;
pub mod tab_bar;
pub mod terminal_panel;
pub mod text;
pub mod theme;
pub mod toolbar;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::widgets::Widget;

/// Adapter that lets a closure with raw `Buffer` access participate in
/// `Frame::render_widget` without exposing Frame internals.
pub struct CanvasWidget<F>(pub F);

impl<F> Widget for CanvasWidget<F>
where
    F: FnOnce(Rect, &mut Buffer),
{
    fn render(self, area: Rect, buf: &mut Buffer) {
        (self.0)(area, buf);
    }
}
