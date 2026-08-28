//! Running a pointer scan on a background thread.
//!
//! A pointer scan sweeps the whole address space to collect pointer-shaped
//! words, then searches backward for chains — seconds on a large game, and it
//! ran inline, freezing the window with no progress and no cancel. This mirrors
//! [`crate::app::scan_job::ScanJob`]: the worker owns the scan through an
//! `Arc<dyn MemorySource>`, the UI polls each frame for a progress fraction, and
//! a shared [`ScanControl`] is the cancel button. The engine reports a partial
//! but still-valid result if cancelled — every returned chain was validated —
//! so a cancel is never a corrupt answer, only an incomplete one.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;

use gamegene_core::pointer::{pointer_scan_cancellable, PointerScanOptions};
use gamegene_core::scan::ScanControl;
use gamegene_core::{Locator, MemorySource};

/// The finished work: the candidate paths and whether the pointer collection
/// hit its record cap (a truncated sweep can miss the real chain).
pub struct PointerDone {
    pub paths: Vec<Locator>,
    pub truncated: bool,
    /// True when the user cancelled — the paths are a partial, not the whole
    /// answer, and the panel says so.
    pub cancelled: bool,
}

/// A pointer scan in flight on a background thread. The table entry it belongs
/// to is remembered by the panel, not here.
pub struct PointerJob {
    control: Arc<ScanControl>,
    rx: Receiver<PointerDone>,
    cancelling: bool,
    handle: Option<JoinHandle<()>>,
}

impl PointerJob {
    /// Spawn a scan for pointer paths reaching `target`.
    pub fn start(source: Arc<dyn MemorySource>, target: u64) -> PointerJob {
        let control = Arc::new(ScanControl::new());
        let (tx, rx) = channel();
        let c = control.clone();
        let handle = std::thread::spawn(move || {
            let (paths, truncated) =
                pointer_scan_cancellable(&*source, target, PointerScanOptions::default(), &c);
            let _ = tx.send(PointerDone {
                paths,
                truncated,
                cancelled: c.is_cancelled(),
            });
        });
        PointerJob {
            control,
            rx,
            cancelling: false,
            handle: Some(handle),
        }
    }

    /// Fraction swept in `0.0..=1.0`, or `None` before the total is known.
    pub fn fraction(&self) -> Option<f32> {
        let (done, total) = self.control.progress();
        (total > 0).then(|| (done as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// Ask the scan to stop; the job must still be polled until it returns.
    pub fn request_cancel(&mut self) {
        self.control.request_cancel();
        self.cancelling = true;
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancelling
    }

    /// Take the result if the worker has finished, else `None`.
    pub fn poll(&mut self) -> Option<PointerDone> {
        match self.rx.try_recv() {
            Ok(done) => {
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
                Some(done)
            }
            Err(_) => None,
        }
    }
}

impl Drop for PointerJob {
    fn drop(&mut self) {
        // A dropped job must not leave a worker sweeping a process the app is
        // done with; ask it to stop and join.
        self.control.request_cancel();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
