//! rust-ssh library crate.
//!
//! Pure logic (storage, keymap, protocol helpers, SFTP path/command helpers,
//! form models) lives in modules independent from the TUI so it can be tested
//! without a terminal. `app` and `ui` build the interactive client on top.

pub mod app;
pub mod keymap;
pub mod logging;
pub mod sftp;
pub mod ssh;
pub mod storage;
pub mod terminal;
pub mod types;
pub mod ui;
