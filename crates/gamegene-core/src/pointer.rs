//! Pointer scanning: find a stable pointer path to a found address.
//!
//! A raw address is only valid for one game run (ASLR moves everything on
//! restart). A pointer *path* — `[[[module+base] + o1] + …] + oN` — re-derives
//! the address by following pointers from a static module base, so it survives
//! restarts. This is what lets a saved cheat-table entry keep working next time.
//!
//! The scanner collects every pointer-looking value in memory, then searches
//! backward from the target: find a pointer whose value is within `max_offset`
//! below the target, step to where that pointer is *stored*, and repeat until
//! the storage location lands inside a module (a static anchor). Every emitted
//! chain is validated by actually resolving it, so results are never bogus.

use crate::constants::{MAX_POINTER_RECORDS, POINTER_SIZE, SCAN_CHUNK_SIZE};
use crate::process::{read_spans, MemorySource, ModuleInfo};
use crate::scan::ScanControl;
use crate::table::Locator;
use std::collections::HashSet;

/// Bounds for a pointer scan. Deeper/wider searches find more paths but cost
/// much more time and memory.
#[derive(Debug, Clone, Copy)]
pub struct PointerScanOptions {
    /// Maximum number of offsets in a chain (pointer hops).
    pub max_depth: usize,
    /// Maximum positive offset added at each hop.
    pub max_offset: u64,
    /// Stop once this many valid chains have been found.
    pub max_results: usize,
}

impl Default for PointerScanOptions {
    fn default() -> Self {
        PointerScanOptions {
            max_depth: 4,
            max_offset: 0x400,
            max_results: 16,
        }
    }
}

/// Find pointer paths that resolve to `target`. Returns validated
/// [`Locator::Pointer`] chains (shortest found first), or empty if the process
/// exposes no modules or no path was found within the given bounds.
pub fn pointer_scan(
    source: &dyn MemorySource,
    target: u64,
    opts: PointerScanOptions,
) -> Vec<Locator> {
    pointer_scan_with(source, target, opts).0
}

/// [`pointer_scan`], also reporting whether the pointer collection hit
/// [`MAX_POINTER_RECORDS`].
///
/// A truncated collection can miss the chain entirely — the records kept are
/// the ones found first, not the ones that matter — so "no path found" and "no
/// path found in the part we could hold" are different answers and the caller
/// should be able to tell the user which it got.
pub fn pointer_scan_with(
    source: &dyn MemorySource,
    target: u64,
    opts: PointerScanOptions,
) -> (Vec<Locator>, bool) {
    pointer_scan_cancellable(source, target, opts, &ScanControl::new())
}

/// [`pointer_scan_with`], driven by a [`ScanControl`] so a large target can run
/// on a background thread with a progress bar and a cancel button.
///
/// The sweep that collects pointer-shaped words is the slow phase (it reads the
/// whole address space, like a value scan), so that is where `control` reports
/// progress and checks for cancellation; the backward search checks the flag
/// too so a deep recursion stops promptly. A cancelled scan returns whatever it
/// had found so far — the results are validated chains, so a partial list is
/// still correct, just not exhaustive.
pub fn pointer_scan_cancellable(
    source: &dyn MemorySource,
    target: u64,
    opts: PointerScanOptions,
    control: &ScanControl,
) -> (Vec<Locator>, bool) {
    let modules = source.modules();
    if modules.is_empty() {
        return (Vec::new(), false);
    }
    let (records, truncated) = collect_pointers(source, control);
    if records.is_empty() || control.is_cancelled() {
        return (Vec::new(), truncated);
    }

    let mut ctx = Ctx {
        records: &records,
        modules: &modules,
        opts,
        source,
        target,
        results: Vec::new(),
        visited: HashSet::new(),
        control,
    };
    // One length at a time. Going as deep as allowed from the start filled the
    // list with long detours, and the direct path was never looked at.
    let mut offsets = Vec::new();
    for hops in 1..=opts.max_depth {
        ctx.search(target, &mut offsets, hops);
    }
    (ctx.results, truncated)
}

/// Keep the paths that still resolve to `target`, dropping the rest.
///
/// A single pointer scan cannot tell a stable path from a lucky one: both
/// resolve correctly *right now*, which is the only evidence available in one
/// run. The way to tell them apart is time — restart the game, find the value
/// again, and ask which paths still reach it. Coincidences do not survive an
/// ASLR reshuffle; a real chain does. Repeating this across a few restarts is
/// what turns a list of candidates into one you can save.
///
/// Paths are re-resolved against `source`, so this must run while attached to
/// the *new* run of the process, with `target` being the address the value has
/// **now**.
pub fn revalidate(source: &dyn MemorySource, paths: &[Locator], target: u64) -> Vec<Locator> {
    paths
        .iter()
        .filter(|p| p.resolve(source) == Some(target))
        .cloned()
        .collect()
}

struct Ctx<'a> {
    /// `(pointer value, location holding it)`, sorted by value.
    records: &'a [(u64, u64)],
    modules: &'a [ModuleInfo],
    opts: PointerScanOptions,
    source: &'a dyn MemorySource,
    target: u64,
    results: Vec<Locator>,
    visited: HashSet<u64>,
    control: &'a ScanControl,
}

impl Ctx<'_> {
    /// Search backward for chains of exactly `hops` offsets that reach `goal`.
    /// `offsets` holds the offsets discovered so far, in base→target order.
    fn search(&mut self, goal: u64, offsets: &mut Vec<i64>, hops: usize) {
        // Records whose value V satisfies goal - V in [0, max_offset], the
        // smallest offset first.
        let lo = goal.saturating_sub(self.opts.max_offset);
        let start = self.records.partition_point(|(v, _)| *v < lo);
        let end = self.records.partition_point(|(v, _)| *v <= goal);
        for &(value, location) in self.records[start..end].iter().rev() {
            if self.results.len() >= self.opts.max_results || self.control.is_cancelled() {
                return;
            }
            let off = (goal - value) as i64;
            offsets.insert(0, off);

            match self.modules.iter().find(|m| m.contains(location)) {
                // Static anchor reached — emit and validate the chain.
                Some(m) if hops == 1 => {
                    let loc = Locator::Pointer {
                        module: m.name.clone(),
                        base_offset: location as i64 - m.base as i64,
                        offsets: offsets.clone(),
                    };
                    if loc.resolve(self.source) == Some(self.target) {
                        self.results.push(loc);
                    }
                }
                // It ends a shorter chain, which was listed before.
                Some(_) => {}
                // Follow the chain: we now need to reach `location`.
                None if hops > 1 && self.visited.insert(location) => {
                    self.search(location, offsets, hops - 1);
                    self.visited.remove(&location);
                }
                None => {}
            }

            offsets.remove(0);
        }
    }
}

/// Collect every 8-byte-aligned value that looks like a pointer into mapped
/// memory, as `(value, location)`, sorted by value for range queries.
///
/// Stops at [`MAX_POINTER_RECORDS`] and says so, rather than growing until the
/// process runs out of memory.
fn collect_pointers(source: &dyn MemorySource, control: &ScanControl) -> (Vec<(u64, u64)>, bool) {
    let regions = source.regions();
    // The whole sweep is the progress denominator, like a value scan's.
    control.set_total(regions.iter().map(|r| r.size).sum());
    let mut ranges: Vec<(u64, u64)> = regions
        .iter()
        .map(|r| (r.base, r.base.saturating_add(r.size)))
        .collect();
    ranges.sort_by_key(|(b, _)| *b);
    let is_mapped = |addr: u64| {
        let idx = ranges.partition_point(|(b, _)| *b <= addr);
        idx > 0 && addr < ranges[idx - 1].1
    };

    let mut records = Vec::new();
    let mut buf = vec![0u8; SCAN_CHUNK_SIZE];
    for region in &regions {
        if control.is_cancelled() {
            records.sort_by_key(|(v, _)| *v);
            return (records, false);
        }
        let mut offset = 0u64;
        while offset < region.size {
            if control.is_cancelled() {
                records.sort_by_key(|(v, _)| *v);
                return (records, false);
            }
            let want = ((region.size - offset) as usize).min(SCAN_CHUNK_SIZE);
            let read_addr = region.base + offset;
            for span in read_spans(source, read_addr, &mut buf[..want]) {
                let base = read_addr + span.start as u64;
                // Pointers are stored aligned; a span starts where the readable
                // bytes do.
                let skip = (base.next_multiple_of(POINTER_SIZE as u64) - base) as usize;
                let part = buf[span].get(skip..).unwrap_or_default();
                for (i, raw) in part.as_chunks::<POINTER_SIZE>().0.iter().enumerate() {
                    let value = u64::from_le_bytes(*raw);
                    if is_mapped(value) {
                        records.push((value, base + (skip + i * POINTER_SIZE) as u64));
                        if records.len() >= MAX_POINTER_RECORDS {
                            records.sort_by_key(|(v, _)| *v);
                            return (records, true);
                        }
                    }
                }
            }
            offset += want as u64;
            control.add_scanned(want as u64);
        }
    }
    records.sort_by_key(|(v, _)| *v);
    (records, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::atomic::{AtomicMemory, Stale};

    /// The only pointer to the target shares a chunk with a page that was freed
    /// after the regions were listed. Skipping the chunk loses the path.
    #[test]
    fn a_pointer_scan_reads_around_a_freed_page() {
        const BASE: u64 = 0x10_0000;
        let mem = Stale(AtomicMemory::new(BASE, 0x8000));
        mem.0.unmap(0x3000..0x4000);
        let target = BASE + 0x6010;
        mem.0.poke(BASE + 0x5000, &(target - 0x10).to_le_bytes());

        let paths = pointer_scan(&mem, target, PointerScanOptions::default());
        assert!(
            paths.iter().any(|p| p.resolve(&mem) == Some(target)
                && matches!(
                    p,
                    Locator::Pointer {
                        base_offset: 0x5000,
                        ..
                    }
                )),
            "{paths:?}"
        );
    }
}
