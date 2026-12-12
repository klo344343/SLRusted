//! SLRusted runtime monitor: a read-only htop-style TUI.
//!
//! The binary is `sl-monitor`; this library exists so the parser, model and UI can be tested
//! without entering an alternate screen.

pub mod app;
pub mod config;
pub mod local;
pub mod locale;
pub mod model;
pub mod source;
pub mod ui;

/// Version shown in the title and the export.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
