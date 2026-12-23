//! Running a byte/text search on a background thread.
//!
//! A search sweeps the whole process like a scan does, and once per encoding,
//! so running it inline froze the window for as long. This mirrors
//! [`ScanJob`](super::scan_job::ScanJob): the worker shares the process through
//! an [`Arc`], the UI polls each frame, and a [`ScanControl`] carries progress
//! one way and the cancel the other.

use super::{read_context, FindHit, PREVIEW_BYTES, PREVIEW_CHARS};
use gamegene_core::find::{find_pattern_with, preview, readable_bytes, Pattern, PreviewStyle};
use gamegene_core::scan::ScanControl;
use gamegene_core::MemorySource;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;

/// One sweep of a search: what to look for, the name of the encoding it is in
/// (empty for a byte signature), and how to show the bytes at a hit.
pub(super) type FindPass = (Pattern, &'static str, PreviewStyle);

/// The finished search.
pub(super) struct FindDone {
    /// Every hit, by address.
    pub hits: Vec<FindHit>,
    /// How many hits each pass had, by encoding.
    pub counts: Vec<(&'static str, usize)>,
}

/// A search in flight on a background thread.
pub(super) struct FindJob {
    control: Arc<ScanControl>,
    rx: Receiver<FindDone>,
    cancelling: bool,
    handle: Option<JoinHandle<()>>,
}

impl FindJob {
    /// Start searching for every pass, keeping at most `cap` hits.
    pub fn start(source: Arc<dyn MemorySource>, passes: Vec<FindPass>, cap: usize) -> FindJob {
        let control = Arc::new(ScanControl::new());
        let (tx, rx) = channel();
        let c = control.clone();
        let handle = std::thread::spawn(move || {
            let _ = tx.send(search(&*source, passes, cap, &c));
        });
        FindJob {
            control,
            rx,
            cancelling: false,
            handle: Some(handle),
        }
    }

    /// Fraction searched in `0.0..=1.0`, or `None` before the total is known.
    pub fn fraction(&self) -> Option<f32> {
        let (done, total) = self.control.progress();
        (total > 0).then(|| (done as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// Ask the search to stop; the job must still be polled until it returns.
    pub fn request_cancel(&mut self) {
        self.control.request_cancel();
        self.cancelling = true;
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancelling
    }

    /// Take the result if the worker has finished, else `None`.
    pub fn poll(&mut self) -> Option<FindDone> {
        let done = self.rx.try_recv().ok()?;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        Some(done)
    }
}

/// Run every pass and read what is around each hit.
fn search(
    source: &dyn MemorySource,
    passes: Vec<FindPass>,
    cap: usize,
    control: &ScanControl,
) -> FindDone {
    control.set_total(readable_bytes(source) * passes.len() as u64);
    let mut hits = Vec::new();
    let mut counts = Vec::new();
    for (pattern, encoding, style) in passes {
        let found = find_pattern_with(source, &pattern, cap, control);
        counts.push((encoding, found.len()));
        for addr in found {
            let bytes = read_context(source, addr, PREVIEW_BYTES);
            hits.push(FindHit {
                addr,
                encoding,
                style,
                preview: preview(&bytes, style, PREVIEW_CHARS),
            });
        }
    }
    hits.sort_unstable_by_key(|h: &FindHit| h.addr);
    hits.truncate(cap);
    FindDone { hits, counts }
}
