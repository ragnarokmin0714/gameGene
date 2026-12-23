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

/// The size the window opens with, in points.
pub const DEFAULT_WINDOW: [f32; 2] = [1000.0, 680.0];

/// The smallest the window can be made: below this the scan panel, which gets
/// what the two side panels leave, has no room for a row of results. It is half
/// of a 1920-wide screen, so the window can sit beside the game.
pub const MIN_WINDOW: [f32; 2] = [960.0, 520.0];
