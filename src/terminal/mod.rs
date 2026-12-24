//! Terminal emulation (vt100), input encoding and grid rendering.

pub mod emulator;
pub mod input;
pub mod render;

pub use emulator::TerminalEmulator;
pub use input::{
    encode_key, encode_paste, normalize_paste_text, page_key_route, scroll_step, PageDirection,
    PageRoute,
};
pub use render::render_terminal;
