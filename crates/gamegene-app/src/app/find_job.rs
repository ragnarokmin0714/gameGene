//! The byte/text search that runs as a [`Job`]: it sweeps the whole process like a
//! scan does, and once per encoding.

use super::job::{Job, JobKind};
use super::{read_context, FindHit, PREVIEW_BYTES, PREVIEW_CHARS};
use gamegene_core::find::{find_pattern_with, preview, readable_bytes, Pattern, PreviewStyle};
use gamegene_core::scan::ScanControl;
use gamegene_core::MemorySource;
use std::sync::Arc;

/// One sweep of a search: what to look for, the name of the encoding it is in
/// (empty for a byte signature), and how to show the bytes at a hit.
pub(super) type FindPass = (Pattern, &'static str, PreviewStyle);

/// The finished search.
pub struct FindDone {
    /// Every hit, by address.
    pub hits: Vec<FindHit>,
    /// How many hits each pass had, by encoding.
    pub counts: Vec<(&'static str, usize)>,
}

pub type FindJob = Job<FindDone>;

impl Job<FindDone> {
    /// Start searching for every pass, keeping at most `cap` hits.
    pub fn search(source: Arc<dyn MemorySource>, passes: Vec<FindPass>, cap: usize) -> FindJob {
        Job::start(JobKind::First, move |control| {
            search(&*source, passes, cap, control)
        })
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
