//! The pointer scan that runs as a [`Job`].
//!
//! A cancelled one still returns what it had found: every chain was validated, so
//! that is never a corrupt answer, only an incomplete one.

use super::job::{Job, JobKind};
use gamegene_core::pointer::{pointer_scan_cancellable, PointerScanOptions};
use gamegene_core::{Locator, MemorySource};
use std::sync::Arc;

/// The finished work: the candidate paths and whether the pointer collection
/// hit its record cap (a truncated sweep can miss the real chain).
pub struct PointerDone {
    pub paths: Vec<Locator>,
    pub truncated: bool,
    /// True when the user cancelled — the paths are a partial, not the whole
    /// answer, and the panel says so.
    pub cancelled: bool,
}

/// A pointer scan in flight. The table entry it belongs to is remembered by the
/// panel, not here.
pub type PointerJob = Job<PointerDone>;

impl Job<PointerDone> {
    /// Start a scan for pointer paths reaching `target`.
    pub fn to(source: Arc<dyn MemorySource>, target: u64) -> PointerJob {
        Job::start(JobKind::First, move |control| {
            let (paths, truncated) =
                pointer_scan_cancellable(&*source, target, PointerScanOptions::default(), control);
            PointerDone {
                paths,
                truncated,
                cancelled: control.is_cancelled(),
            }
        })
    }
}
