//! GameGene's desktop UI as a library.
//!
//! The binary in `main.rs` is a dozen lines that open a window; everything else
//! lives here so it can be driven from a test. A UI whose only entry point is a
//! `[[bin]]` cannot be tested at all — `tests/layout_probe.rs` had to
//! *reimplement* the layout it was checking, with a comment asking whoever
//! changed the real code to remember to change the copy too. Bugs in this crate
//! have consistently been state-machine bugs (a mode reverting mid-scan, a
//! filter cancelling itself), and those are exactly what a test can catch once
//! it can reach the real code.
pub mod app;
pub mod fonts;
pub mod i18n;
pub mod icon;
pub mod settings;
pub mod theme;

pub use app::GameGeneApp;
