//! The scan engine: first scan, then iteratively narrow.
//!
//! The workflow mirrors Cheat Engine: a first scan collects every address whose
//! value matches a predicate; each subsequent scan re-reads those addresses and
//! keeps only the ones still matching. Repeatedly changing the value in-game and
//! re-scanning collapses thousands of candidates down to the one you want.
//!
//! Two internal representations keep this efficient on multi-GB targets:
//! - a **candidate list** of explicit `(address, last value)` pairs, used after
//!   a known-value scan or any narrowing step;
//! - a **snapshot** of raw region bytes plus one bit per slot, used for an
//!   "unknown initial value" scan where every address is a candidate — storing
//!   bytes (1x memory) rather than a struct per address (which would blow up to
//!   many GB). Narrowing clears bits, and becomes a list once few enough remain.
//!
//! Re-scanning a candidate list coalesces nearby addresses into block reads, so
//! a dense next-scan costs a handful of syscalls instead of one per address.

use crate::constants::{
    MAX_RESULTS_DISPLAY, MAX_SCAN_MATCHES, NEXT_SCAN_BLOCK, SCAN_CHUNK_SIZE, SCAN_WORK_ITEM,
};
use crate::error::ScanError;
use crate::process::{read_spans, MemorySource};
use crate::value::{ScanValue, ValueType};
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Mutex;

/// A comparison predicate applied to each candidate address.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Compare {
    /// Equal to a specific value.
    Exact(ScanValue),
    /// Strictly greater than a value.
    GreaterThan(ScanValue),
    /// Strictly less than a value.
    LessThan(ScanValue),
    /// Within an inclusive `[lo, hi]` range.
    Between(ScanValue, ScanValue),
    /// Keep everything (used to snapshot an "unknown initial value").
    Unknown,
    /// Changed since the previous scan.
    Changed,
    /// Unchanged since the previous scan.
    Unchanged,
    /// Increased since the previous scan.
    Increased,
    /// Decreased since the previous scan.
    Decreased,
}

impl Compare {
    /// Equal to the number in `text`, as far as `text` tells it.
    ///
    /// An integer is itself. A float is whatever rounds to `text` at the decimals
    /// it has, both ends included: `30` is 29.5…30.5 and `30.4` is 30.35…30.45. A
    /// game that shows 30 may hold 29.6, which [`Exact`](Self::Exact) never hits.
    pub fn shown_as(ty: ValueType, text: &str) -> Result<Compare, ScanError> {
        let exact = ScanValue::parse(ty, text)?;
        if !matches!(ty, ValueType::F32 | ValueType::F64) {
            return Ok(Compare::Exact(exact));
        }
        let decimals = decimals(text.trim());
        let v = ScanValue::parse(ValueType::F64, text)?.as_f64();
        let half = 0.5 * 10f64.powi(-(decimals as i32));
        // By way of text, which rounds the bound to the decimals it has: as
        // sums, 0.1 would end at 0.15000000000000002.
        let bound = |x: f64| ScanValue::parse(ty, &format!("{x:.*}", decimals + 1));
        Ok(Compare::Between(bound(v - half)?, bound(v + half)?))
    }

    /// Whether this predicate references the previous scan's value and so
    /// cannot be used for a first scan.
    fn needs_previous(&self) -> Option<&'static str> {
        match self {
            Compare::Changed => Some("changed"),
            Compare::Unchanged => Some("unchanged"),
            Compare::Increased => Some("increased"),
            Compare::Decreased => Some("decreased"),
            _ => None,
        }
    }

    /// Refuse a value of another type than the one being scanned.
    ///
    /// Slots are compared as one native type, so such a value cannot match; a
    /// scan that went ahead panicked, and took the candidates with it.
    fn check_type(&self, scanned: ValueType) -> Result<(), ScanError> {
        let values = match self {
            Compare::Exact(v) | Compare::GreaterThan(v) | Compare::LessThan(v) => [v, v],
            Compare::Between(lo, hi) => [lo, hi],
            _ => return Ok(()),
        };
        match values.into_iter().find(|v| v.value_type() != scanned) {
            Some(v) => Err(ScanError::WrongType {
                scanned: scanned.label(),
                asked: v.value_type().label(),
            }),
            None => Ok(()),
        }
    }

    pub(crate) fn eval(&self, current: ScanValue, previous: Option<ScanValue>) -> bool {
        match self {
            Compare::Unknown => true,
            Compare::Exact(t) => current == *t,
            Compare::GreaterThan(t) => current.num_cmp(t) == Some(Ordering::Greater),
            Compare::LessThan(t) => current.num_cmp(t) == Some(Ordering::Less),
            Compare::Between(lo, hi) => {
                !matches!(current.num_cmp(lo), Some(Ordering::Less) | None)
                    && !matches!(current.num_cmp(hi), Some(Ordering::Greater) | None)
            }
            Compare::Changed => previous.is_some_and(|p| current != p),
            Compare::Unchanged => previous.is_some_and(|p| current == p),
            Compare::Increased => {
                previous.and_then(|p| current.num_cmp(&p)) == Some(Ordering::Greater)
            }
            Compare::Decreased => {
                previous.and_then(|p| current.num_cmp(&p)) == Some(Ordering::Less)
            }
        }
    }
}

/// How many decimals a parsable number has: 2 for `30.45`, 4 for `1.5e-3`.
fn decimals(number: &str) -> usize {
    let (digits, exponent) = number.split_once(['e', 'E']).unwrap_or((number, "0"));
    let written = digits.split_once('.').map_or(0, |(_, d)| d.len() as i64);
    let shift: i64 = exponent.parse().unwrap_or(0);
    // Past this many, half a unit is far below what a float can tell apart.
    written.saturating_sub(shift).clamp(0, 300) as usize
}

/// A view filter over a finished scan's candidates: an address window, a
/// predicate on the value, or both.
///
/// This narrows what the results list *shows*; it does not touch the candidate
/// set, so clearing the filter brings everything back and the next scan still
/// works from the full list. That is the difference from running another scan
/// with the same predicate, which discards the candidates for good.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ResultFilter {
    /// Lowest address to show (inclusive).
    pub addr_min: Option<u64>,
    /// Highest address to show (inclusive).
    pub addr_max: Option<u64>,
    /// A predicate on the value recorded at the last scan. Only absolute
    /// predicates make sense here; relative ones have no previous to compare
    /// against and are treated as "no filter".
    pub value: Option<Compare>,
    /// Reinterpret each candidate's bytes as this type before applying `value`.
    ///
    /// Set when the results are being *shown* as a different type than they were
    /// scanned as (an Int32 scan rendering its positive floats as Float), so a
    /// filter like "between 2000 and 3000" means the same numbers the user is
    /// reading. Ignored when the target type is wider than the scanned one —
    /// the extra bytes were never recorded, so they cannot be decoded.
    pub as_type: Option<ValueType>,
}

impl ResultFilter {
    /// Whether this filter would drop anything (an all-`None` filter is skipped
    /// entirely, so the unfiltered path stays free).
    pub fn is_active(&self) -> bool {
        self.addr_min.is_some() || self.addr_max.is_some() || self.value.is_some()
    }

    fn keeps(&self, m: &Match) -> bool {
        if self.addr_min.is_some_and(|lo| m.address < lo) {
            return false;
        }
        if self.addr_max.is_some_and(|hi| m.address > hi) {
            return false;
        }
        match self.value {
            // `eval` with no previous: absolute predicates ignore it, relative
            // ones can never hold, so guard them into a no-op instead.
            Some(c) if c.needs_previous().is_none() => c.eval(self.view(m.previous), None),
            _ => true,
        }
    }

    /// `v` decoded as [`as_type`](Self::as_type), or unchanged when no
    /// reinterpretation is asked for or the target does not fit.
    fn view(&self, v: ScanValue) -> ScanValue {
        match self.as_type {
            Some(ty) if ty != v.value_type() && ty.size() <= v.value_type().size() => {
                ScanValue::from_le_bytes(ty, &v.to_le_bytes())
            }
            _ => v,
        }
    }
}

/// Cooperative progress + cancellation for a running scan.
///
/// The engine reports bytes scanned and checks [`is_cancelled`](Self::is_cancelled)
/// at chunk boundaries, so a long scan on a background thread can drive a
/// progress bar and be stopped without waiting for it to finish. All counters
/// are atomic, so the same control can be read from the UI thread while worker
/// threads update it.
#[derive(Debug, Default)]
pub struct ScanControl {
    cancel: AtomicBool,
    scanned: AtomicU64,
    total: AtomicU64,
}

impl ScanControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the scan to stop as soon as it notices (at the next chunk).
    pub fn request_cancel(&self) {
        self.cancel.store(true, AtomicOrdering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(AtomicOrdering::Relaxed)
    }

    /// Set the total number of bytes the scan will cover (for the progress bar).
    pub fn set_total(&self, total: u64) {
        self.total.store(total, AtomicOrdering::Relaxed);
    }

    pub(crate) fn add_scanned(&self, n: u64) {
        self.scanned.fetch_add(n, AtomicOrdering::Relaxed);
    }

    /// `(bytes_scanned, bytes_total)` — total is 0 until [`set_total`](Self::set_total).
    pub fn progress(&self) -> (u64, u64) {
        (
            self.scanned.load(AtomicOrdering::Relaxed),
            self.total.load(AtomicOrdering::Relaxed),
        )
    }
}

/// One surviving candidate address and the value it held at the last scan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Match {
    pub address: u64,
    pub previous: ScanValue,
}

/// A primitive the scanner compares natively. Comparing raw typed values and
/// building a [`ScanValue`] only for the (rare) matches skips the per-slot enum
/// construction that dominated the old hot loop — and compares integers at full
/// width instead of via `f64`, so 64-bit values past 2^53 order correctly.
trait Prim: Copy + PartialOrd {
    const SIZE: usize;
    /// Decode from the front of `b` (`b.len() >= SIZE`, guaranteed by caller).
    fn from_le(b: &[u8]) -> Self;
    /// Extract from a [`ScanValue`] known to hold this exact type.
    fn of(v: ScanValue) -> Self;
}

macro_rules! impl_prim {
    ($t:ty, $variant:ident) => {
        impl Prim for $t {
            const SIZE: usize = std::mem::size_of::<$t>();
            fn from_le(b: &[u8]) -> Self {
                <$t>::from_le_bytes(b[..Self::SIZE].try_into().unwrap())
            }
            fn of(v: ScanValue) -> Self {
                match v {
                    ScanValue::$variant(x) => x,
                    _ => unreachable!("group/scan built a predicate of the wrong type"),
                }
            }
        }
    };
}
impl_prim!(i8, I8);
impl_prim!(i16, I16);
impl_prim!(i32, I32);
impl_prim!(i64, I64);
impl_prim!(u8, U8);
impl_prim!(u16, U16);
impl_prim!(u32, U32);
impl_prim!(u64, U64);
impl_prim!(f32, F32);
impl_prim!(f64, F64);

/// A [`Compare`] lowered to one native primitive type. Ordering uses the type's
/// own `PartialOrd`, so NaN/None simply doesn't match — same as the old
/// `num_cmp` path.
enum NativePred<T> {
    Exact(T),
    Gt(T),
    Lt(T),
    Between(T, T),
    Any,
    Changed,
    Unchanged,
    Increased,
    Decreased,
}

impl<T: Copy + PartialOrd> NativePred<T> {
    fn from_compare(cmp: Compare) -> Self
    where
        T: Prim,
    {
        match cmp {
            Compare::Exact(v) => NativePred::Exact(T::of(v)),
            Compare::GreaterThan(v) => NativePred::Gt(T::of(v)),
            Compare::LessThan(v) => NativePred::Lt(T::of(v)),
            Compare::Between(lo, hi) => NativePred::Between(T::of(lo), T::of(hi)),
            Compare::Unknown => NativePred::Any,
            Compare::Changed => NativePred::Changed,
            Compare::Unchanged => NativePred::Unchanged,
            Compare::Increased => NativePred::Increased,
            Compare::Decreased => NativePred::Decreased,
        }
    }

    #[inline]
    fn hit(&self, c: T, p: Option<T>) -> bool {
        match self {
            NativePred::Exact(t) => c == *t,
            NativePred::Gt(t) => c > *t,
            NativePred::Lt(t) => c < *t,
            NativePred::Between(lo, hi) => c >= *lo && c <= *hi,
            NativePred::Any => true,
            NativePred::Changed => p.is_some_and(|p| c != p),
            NativePred::Unchanged => p.is_some_and(|p| c == p),
            NativePred::Increased => p.is_some_and(|p| c > p),
            NativePred::Decreased => p.is_some_and(|p| c < p),
        }
    }
}

/// Walk aligned slots of `cur` (optionally paired with `prev` for relative
/// predicates), calling `emit(byte_offset)` for each match. Monomorphized per
/// primitive, so the comparison is a couple of native instructions per slot.
fn scan_slots<T: Prim>(
    cur: &[u8],
    prev: Option<&[u8]>,
    pred: &NativePred<T>,
    mut emit: impl FnMut(usize),
) {
    let size = T::SIZE;
    match prev {
        None => {
            let mut i = 0;
            while i + size <= cur.len() {
                if pred.hit(T::from_le(&cur[i..]), None) {
                    emit(i);
                }
                i += size;
            }
        }
        Some(pb) => {
            let n = cur.len().min(pb.len());
            let mut i = 0;
            while i + size <= n {
                if pred.hit(T::from_le(&cur[i..]), Some(T::from_le(&pb[i..]))) {
                    emit(i);
                }
                i += size;
            }
        }
    }
}

/// Dispatch [`scan_slots`] on the runtime value type.
fn for_each_match(
    vt: ValueType,
    cmp: Compare,
    cur: &[u8],
    prev: Option<&[u8]>,
    mut emit: impl FnMut(usize),
) {
    macro_rules! go {
        ($t:ty) => {
            scan_slots::<$t>(cur, prev, &NativePred::<$t>::from_compare(cmp), &mut emit)
        };
    }
    match vt {
        ValueType::I8 => go!(i8),
        ValueType::I16 => go!(i16),
        ValueType::I32 => go!(i32),
        ValueType::I64 => go!(i64),
        ValueType::U8 => go!(u8),
        ValueType::U16 => go!(u16),
        ValueType::U32 => go!(u32),
        ValueType::U64 => go!(u64),
        ValueType::F32 => go!(f32),
        ValueType::F64 => go!(f64),
    }
}

/// Split every readable region into aligned work items no larger than
/// [`SCAN_WORK_ITEM`], so the thread pool balances even across a few huge
/// regions. Each item's start is a whole number of work-item sizes from its
/// region base, keeping every item boundary on an aligned slot.
fn work_items(source: &dyn MemorySource) -> Vec<(u64, u64)> {
    let mut items = Vec::new();
    for region in source.regions() {
        let mut off = 0u64;
        while off < region.size {
            let len = SCAN_WORK_ITEM.min(region.size - off);
            items.push((region.base + off, len));
            off += len;
        }
    }
    items
}

/// How many threads to share `jobs` pieces of work between: one per core, but no
/// more than there are pieces.
fn worker_count(jobs: usize) -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(jobs.max(1))
}

/// Scan every readable slot with an absolute predicate, in parallel across the
/// available cores, calling `emit` for each match to build a per-thread result
/// of type `R`. Honors `control` (progress + cancel) and stops at `cap` total
/// results (setting `*truncated`). Merged results are in no particular order;
/// callers that need ordering sort afterwards.
///
/// When `set_total` is true this sweep's byte count becomes the progress total;
/// a group scan does several sweeps and sets one aggregate total itself, so it
/// passes false to keep the bar advancing across all of them.
fn parallel_collect<R, E>(
    source: &dyn MemorySource,
    control: &ScanControl,
    cap: usize,
    set_total: bool,
    emit: E,
) -> (Vec<R>, bool)
where
    R: Send,
    E: Fn(&[u8], u64, &mut Vec<R>) + Sync,
{
    let items = work_items(source);
    if set_total {
        control.set_total(items.iter().map(|(_, len)| len).sum());
    }

    let threads = worker_count(items.len());

    let cursor = AtomicUsize::new(0);
    let count = AtomicUsize::new(0);
    let truncated = AtomicBool::new(false);

    let worker = || {
        let mut local: Vec<R> = Vec::new();
        let mut counted = 0usize; // results already added to the shared tally
        let mut buf = vec![0u8; SCAN_CHUNK_SIZE];
        loop {
            if control.is_cancelled() || truncated.load(AtomicOrdering::Relaxed) {
                break;
            }
            let idx = cursor.fetch_add(1, AtomicOrdering::Relaxed);
            let Some(&(base, len)) = items.get(idx) else {
                break;
            };
            let mut off = 0u64;
            while off < len {
                if control.is_cancelled() {
                    break;
                }
                let want = ((len - off) as usize).min(SCAN_CHUNK_SIZE);
                let read_addr = base + off;
                let spans = read_spans(source, read_addr, &mut buf[..want]);
                control.add_scanned(want as u64);
                for span in spans {
                    let at = read_addr + span.start as u64;
                    emit(&buf[span], at, &mut local);
                }
                off += want as u64;
            }
            // Publish this item's new results to the shared tally and stop
            // everyone once the cap is reached. `saturating_sub` because an
            // `emit` may bound its own local list (see
            // [`collect_addresses_with`]), shrinking it below the last tally.
            let delta = local.len().saturating_sub(counted);
            counted = local.len();
            if count.fetch_add(delta, AtomicOrdering::Relaxed) + delta >= cap {
                truncated.store(true, AtomicOrdering::Relaxed);
                break;
            }
        }
        local
    };

    let mut merged: Vec<R> = Vec::new();
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads).map(|_| s.spawn(worker)).collect();
        for h in handles {
            merged.append(&mut h.join().unwrap_or_default());
        }
    });

    let truncated = truncated.load(AtomicOrdering::Relaxed) || merged.len() >= cap;
    if merged.len() > cap {
        merged.truncate(cap);
    }
    (merged, truncated)
}

/// A contiguous run of raw bytes captured during an "unknown value" scan, at
/// most [`SCAN_CHUNK_SIZE`] long, and which of its slots are still candidates.
#[derive(Debug)]
struct Snapshot {
    base: u64,
    bytes: Vec<u8>,
    /// One bit per slot, set while that slot is a candidate.
    alive: Vec<u64>,
    /// How many bits of `alive` are set, so counting never walks them.
    count: usize,
}

impl Snapshot {
    /// Every slot of `bytes` starts out a candidate.
    fn new(base: u64, bytes: Vec<u8>, vt: ValueType) -> Snapshot {
        let count = slot_count(bytes.len(), vt.size());
        let mut alive = vec![u64::MAX; count.div_ceil(64)];
        if let (Some(last), 1..) = (alive.last_mut(), count % 64) {
            *last = (1 << (count % 64)) - 1;
        }
        Snapshot {
            base,
            bytes,
            alive,
            count,
        }
    }

    fn matches(&self, vt: ValueType) -> impl Iterator<Item = Match> + '_ {
        let slots = self.alive.iter().enumerate().flat_map(|(w, &word)| {
            // Successive set bits, so a dead stretch costs a word per 64 slots.
            std::iter::successors(Some(word), |bits| Some(bits & bits.wrapping_sub(1)))
                .take_while(|&bits| bits != 0)
                .map(move |bits| w * 64 + bits.trailing_zeros() as usize)
        });
        slots.map(move |slot| {
            let at = slot * vt.size();
            Match {
                address: self.base + at as u64,
                previous: ScanValue::from_le_bytes(vt, &self.bytes[at..]),
            }
        })
    }
}

/// How a session stores its surviving candidates.
#[derive(Debug)]
enum Results {
    /// Raw captured bytes, with a bit per slot saying which are candidates.
    Snapshot(Vec<Snapshot>),
    /// Explicit candidates, kept sorted by address.
    List(Vec<Match>),
}

/// A live scan: the chosen type plus the current candidate set.
#[derive(Debug)]
pub struct ScanSession {
    value_type: ValueType,
    results: Results,
    scan_count: u32,
    /// Whether the last scan stopped at [`MAX_SCAN_MATCHES`] before covering
    /// everything — the value was too common; narrow with a more specific one.
    truncated: bool,
}

impl ScanSession {
    /// The value type this session scans for.
    pub fn value_type(&self) -> ValueType {
        self.value_type
    }

    /// Whether the last scan hit the candidate cap and stopped early.
    pub fn truncated(&self) -> bool {
        self.truncated
    }

    /// Number of candidates still alive.
    pub fn len(&self) -> usize {
        match &self.results {
            Results::List(v) => v.len(),
            Results::Snapshot(snaps) => snaps.iter().map(|s| s.count).sum(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many scans (first + next) have run.
    pub fn scan_count(&self) -> u32 {
        self.scan_count
    }

    /// Materialize up to `MAX_RESULTS_DISPLAY` candidates for the UI.
    pub fn display_matches(&self) -> Vec<Match> {
        self.iter_matches().take(MAX_RESULTS_DISPLAY).collect()
    }

    /// Like [`display_matches`](Self::display_matches), but keeping only
    /// candidates that pass `filter`, and returning how many passed in total.
    ///
    /// Filtering happens *before* the display cap, so a filter can reach
    /// candidates past the first `MAX_RESULTS_DISPLAY` — the whole point when
    /// the interesting address sits in the middle of a million-candidate list.
    /// The returned count is the true number of survivors, which may exceed the
    /// vector's length.
    pub fn filtered_matches(&self, filter: &ResultFilter) -> (Vec<Match>, usize) {
        let mut kept = Vec::new();
        let mut total = 0usize;
        let mut visit = |m: Match| {
            if filter.keeps(&m) {
                total += 1;
                if kept.len() < MAX_RESULTS_DISPLAY {
                    kept.push(m);
                }
            }
        };
        // Not through `iter_matches`: this walks every candidate, and a boxed
        // iterator costs a virtual call for each of them.
        match &self.results {
            Results::List(v) => v.iter().copied().for_each(visit),
            Results::Snapshot(snaps) => {
                (snaps.iter()).for_each(|s| s.matches(self.value_type).for_each(&mut visit));
            }
        }
        (kept, total)
    }

    /// Materialize every candidate. Cheap for a list; for a snapshot this
    /// expands every slot, so only call it on bounded data (e.g. in tests).
    pub fn matches(&self) -> Vec<Match> {
        self.iter_matches().collect()
    }

    fn iter_matches(&self) -> Box<dyn Iterator<Item = Match> + '_> {
        match &self.results {
            Results::List(v) => Box::new(v.iter().copied()),
            Results::Snapshot(snaps) => {
                let vt = self.value_type;
                Box::new(snaps.iter().flat_map(move |s| s.matches(vt)))
            }
        }
    }

    /// Run the first scan over every readable region of `source`.
    ///
    /// Relative predicates (`Changed`, `Increased`, …) are rejected here since
    /// there is no previous scan to compare against. `Unknown` captures a byte
    /// snapshot; every other predicate produces an explicit candidate list.
    pub fn first_scan(
        source: &dyn MemorySource,
        value_type: ValueType,
        compare: Compare,
    ) -> Result<ScanSession, ScanError> {
        Self::first_scan_with(source, value_type, compare, &ScanControl::new())
    }

    /// [`first_scan`](Self::first_scan) with progress + cancellation, for
    /// running on a background thread.
    pub fn first_scan_with(
        source: &dyn MemorySource,
        value_type: ValueType,
        compare: Compare,
        control: &ScanControl,
    ) -> Result<ScanSession, ScanError> {
        if let Some(name) = compare.needs_previous() {
            return Err(ScanError::NeedsPrevious(name));
        }
        compare.check_type(value_type)?;

        let (results, truncated) = if compare == Compare::Unknown {
            (
                Results::Snapshot(snapshot_regions(source, value_type, control)),
                false,
            )
        } else {
            let (mut matches, truncated) =
                parallel_collect(source, control, MAX_SCAN_MATCHES, true, |buf, addr, out| {
                    for_each_match(value_type, compare, buf, None, |i| {
                        out.push(Match {
                            address: addr + i as u64,
                            previous: ScanValue::from_le_bytes(value_type, &buf[i..]),
                        });
                    });
                });
            matches.sort_unstable_by_key(|m| m.address);
            (Results::List(matches), truncated)
        };

        Ok(ScanSession {
            value_type,
            results,
            scan_count: 1,
            truncated,
        })
    }

    /// Re-read the current candidates and keep those matching `compare`.
    ///
    /// A snapshot is compared slot-by-slot against the captured bytes, and
    /// becomes a candidate list once at most [`MAX_SCAN_MATCHES`] remain. A
    /// candidate list is re-read with block-coalesced I/O. Either way the stored
    /// `previous` value is refreshed so the next relative scan compares against
    /// this scan.
    pub fn next_scan(
        &mut self,
        source: &dyn MemorySource,
        compare: Compare,
    ) -> Result<(), ScanError> {
        self.next_scan_with(source, compare, &ScanControl::new())
    }

    /// [`next_scan`](Self::next_scan) with progress + cancellation.
    ///
    /// Cancelling never drops a candidate that was not compared. A list comes
    /// back as it was; a snapshot, which is narrowed in place because a second
    /// copy could be gigabytes, keeps the part it had not reached.
    pub fn next_scan_with(
        &mut self,
        source: &dyn MemorySource,
        compare: Compare,
        control: &ScanControl,
    ) -> Result<(), ScanError> {
        let vt = self.value_type;
        compare.check_type(vt)?;
        let list = match &mut self.results {
            Results::List(matches) => Some(rescan_list(source, vt, compare, matches, control)),
            Results::Snapshot(snaps) => {
                rescan_snapshot(source, vt, compare, snaps, control);
                let left: usize = snaps.iter().map(|s| s.count).sum();
                (left <= MAX_SCAN_MATCHES && !control.is_cancelled()).then(|| {
                    let mut list = Vec::with_capacity(left);
                    // Draining frees each snapshot as soon as it is listed.
                    snaps.drain(..).for_each(|s| list.extend(s.matches(vt)));
                    list.sort_unstable_by_key(|m: &Match| m.address);
                    list
                })
            }
        };
        if control.is_cancelled() {
            return Ok(());
        }
        if let Some(list) = list {
            self.results = Results::List(list);
        }
        self.scan_count += 1;
        // Narrowing an existing candidate set only ever shrinks it, so it can
        // never exceed the cap; clear any earlier truncation.
        self.truncated = false;
        Ok(())
    }
}

/// Number of aligned `size`-byte slots that fit in `len` bytes.
fn slot_count(len: usize, size: usize) -> usize {
    if len >= size {
        (len - size) / size + 1
    } else {
        0
    }
}

/// Collect the `cap` lowest addresses of aligned slots matching `compare` — the
/// per-value search behind the group scan — plus whether more than `cap` slots
/// matched. Honors a [`ScanControl`] (for a cancellable group scan on a
/// background thread). `set_total` controls whether this sweep owns the progress
/// total — false when a group scan aggregates the total across several sweeps.
///
/// The cap is applied *deterministically*: every work item is always swept and
/// the globally lowest `cap` addresses are kept, so two identical scans return
/// identical lists. Letting [`parallel_collect`]'s own cap stop the sweep would
/// instead keep whichever subset the threads happened to finish first, which
/// makes a group scan over a common value (an item count, a small level number)
/// find the group on one run and miss it on the next.
///
/// Memory stays bounded because a thread only ever needs the `cap` lowest
/// addresses *it* has seen: the global lowest `cap` is always a subset of the
/// union of the per-thread lowest `cap`.
pub(crate) fn collect_addresses_with(
    source: &dyn MemorySource,
    vt: ValueType,
    compare: Compare,
    cap: usize,
    control: &ScanControl,
    set_total: bool,
) -> (Vec<u64>, bool) {
    let total = AtomicUsize::new(0);
    // usize::MAX disables parallel_collect's own (order-dependent) cap; the
    // bounding below replaces it.
    let (mut addrs, _) =
        parallel_collect(source, control, usize::MAX, set_total, |buf, addr, out| {
            let before = out.len();
            for_each_match(vt, compare, buf, None, |i| out.push(addr + i as u64));
            total.fetch_add(out.len() - before, AtomicOrdering::Relaxed);
            // Amortized: only re-sort once the local list has grown to twice
            // the cap, so the common (uncapped) case never sorts at all.
            if out.len() > cap.saturating_mul(2) {
                out.sort_unstable();
                out.truncate(cap);
            }
        });
    addrs.sort_unstable();
    let truncated = total.load(AtomicOrdering::Relaxed) > cap;
    addrs.truncate(cap);
    (addrs, truncated)
}

/// First scan for `Unknown`: capture readable memory as contiguous byte runs, in
/// address order. A run ends wherever a read fails, so every stored byte maps
/// linearly to its address (`base + offset`), and at every [`SCAN_CHUNK_SIZE`],
/// so narrowing needs buffers of that size rather than of the largest region.
fn snapshot_regions(
    source: &dyn MemorySource,
    vt: ValueType,
    control: &ScanControl,
) -> Vec<Snapshot> {
    let (mut snaps, _) = parallel_collect(source, control, usize::MAX, true, |buf, addr, out| {
        out.push(Snapshot::new(addr, buf.to_vec(), vt));
    });
    snaps.sort_unstable_by_key(|s| s.base);
    snaps
}

/// Re-scan an explicit candidate list, coalescing nearby addresses into single
/// block reads (candidates are sorted first to make coalescing possible).
/// A block runs from one candidate to another and says nothing about what lies
/// between them, so it can cover unmapped pages; see [`read_spans`].
/// Serial: candidate lists are already narrowed and small, and the win here is
/// block-coalesced I/O, not compute.
fn rescan_list(
    source: &dyn MemorySource,
    vt: ValueType,
    compare: Compare,
    matches: &mut [Match],
    control: &ScanControl,
) -> Vec<Match> {
    let size = vt.size();
    matches.sort_by_key(|m| m.address);
    control.set_total(matches.len() as u64);

    let mut out = Vec::new();
    let mut buf = vec![0u8; NEXT_SCAN_BLOCK + size];
    let n = matches.len();
    let mut i = 0;
    while i < n {
        if control.is_cancelled() {
            break;
        }
        let start = matches[i].address;
        // Grow the block while the far end stays within the window.
        let mut j = i;
        while j + 1 < n
            && (matches[j + 1].address + size as u64).saturating_sub(start)
                <= NEXT_SCAN_BLOCK as u64
        {
            j += 1;
        }
        let block_len = (matches[j].address + size as u64 - start) as usize;
        if buf.len() < block_len {
            buf.resize(block_len, 0);
        }
        let spans = read_spans(source, start, &mut buf[..block_len]);

        // Both lists ascend, so one pass over the spans serves the block.
        let mut spans = spans.into_iter().peekable();
        for m in &matches[i..=j] {
            let off = (m.address - start) as usize;
            while spans.next_if(|s| s.end < off + size).is_some() {}
            if spans.peek().is_none_or(|s| off < s.start) {
                continue; // fell in an unreadable part of the block
            }
            let current = ScanValue::from_le_bytes(vt, &buf[off..]);
            if compare.eval(current, Some(m.previous)) {
                out.push(Match {
                    address: m.address,
                    previous: current,
                });
            }
        }
        control.add_scanned((j - i + 1) as u64);
        i = j + 1;
    }
    out
}

/// Re-scan a byte snapshot in place: compare each run with what memory holds
/// now, clear the bits of the slots that no longer qualify, and keep the new
/// bytes for the next relative scan.
///
/// In place because the candidates can be nearly every slot — "unchanged" right
/// after an unknown-value scan is — and a [`Match`] is six times the size of an
/// `Int32`. Listing them made a scan of a 4 GB game need 32 GB.
///
/// Runs are independent of each other, so they are spread over the cores: one
/// core reads and compares several times slower than memory can deliver.
fn rescan_snapshot(
    source: &dyn MemorySource,
    vt: ValueType,
    compare: Compare,
    snaps: &mut Vec<Snapshot>,
    control: &ScanControl,
) {
    let size = vt.size();
    control.set_total(snaps.iter().map(|s| s.bytes.len() as u64).sum());
    let threads = worker_count(snaps.len());
    let queue = Mutex::new(snaps.iter_mut());

    let worker = || {
        let mut buf = vec![0u8; SCAN_CHUNK_SIZE];
        while !control.is_cancelled() {
            let next = queue.lock().unwrap().next();
            let Some(snap) = next else { break };
            let now = &mut buf[..snap.bytes.len()];
            let mut alive = vec![0u64; snap.alive.len()];
            let mut count = 0;
            for span in read_spans(source, snap.base, now) {
                // Slots are counted from the start of the run.
                let from = span.start.next_multiple_of(size).min(span.end);
                let (now, before) = (&now[from..span.end], &snap.bytes[from..span.end]);
                for_each_match(vt, compare, now, Some(before), |i| {
                    let slot = (from + i) / size;
                    let bit = snap.alive[slot / 64] & (1 << (slot % 64));
                    alive[slot / 64] |= bit;
                    count += usize::from(bit != 0);
                });
            }
            // Whatever could not be read is stale here, and no longer alive.
            snap.bytes.copy_from_slice(now);
            snap.alive = alive;
            snap.count = count;
            control.add_scanned(snap.bytes.len() as u64);
        }
    };
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(worker);
        }
    });
    snaps.retain(|s| s.count > 0);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::MockMemory;
    use crate::process::atomic::{AtomicMemory, Stale};

    const HEAP: u64 = 0x10_0000;

    fn exact(v: i32) -> Compare {
        Compare::Exact(ScanValue::I32(v))
    }

    fn addresses(s: &ScanSession) -> Vec<u64> {
        s.matches().iter().map(|m| m.address).collect()
    }

    /// The candidate being hunted shares a block with an unrelated match on the
    /// far side of an unmapped page. Read in one call the block fails whole on
    /// Windows, and the second scan answered "0 matches" for a value that was
    /// sitting exactly where the first scan found it.
    #[test]
    fn a_next_scan_keeps_candidates_on_both_sides_of_a_gap() {
        let mem = AtomicMemory::new(HEAP, 0x8000);
        mem.unmap(0x3000..0x4000);
        for off in [0x100, 0x2FFC, 0x4000, 0x5000] {
            mem.poke(HEAP + off, &7391i32.to_le_bytes());
        }
        let mut s = ScanSession::first_scan(&mem, ValueType::I32, exact(7391)).unwrap();
        assert_eq!(s.len(), 4);

        mem.poke(HEAP + 0x100, &7204i32.to_le_bytes());
        mem.poke(HEAP + 0x4000, &7204i32.to_le_bytes());
        s.next_scan(&mem, exact(7204)).unwrap();
        assert_eq!(addresses(&s), [HEAP + 0x100, HEAP + 0x4000]);
    }

    /// The game frees memory between the scans: only what was in the freed page
    /// may go.
    #[test]
    fn a_next_scan_loses_only_the_page_that_was_freed() {
        let mem = AtomicMemory::new(HEAP, 0x8000);
        for off in [0x100, 0x3800, 0x5000] {
            mem.poke(HEAP + off, &7391i32.to_le_bytes());
        }
        let mut s = ScanSession::first_scan(&mem, ValueType::I32, exact(7391)).unwrap();
        mem.unmap(0x3000..0x4000);
        s.next_scan(&mem, exact(7391)).unwrap();
        assert_eq!(addresses(&s), [HEAP + 0x100, HEAP + 0x5000]);
    }

    /// The unknown-value path compares whole runs, and used to give up on a run
    /// at its first unreadable page.
    #[test]
    fn an_unknown_value_scan_sees_changes_past_a_freed_page() {
        let mem = AtomicMemory::new(HEAP, 0x8000);
        let mut s = ScanSession::first_scan(&mem, ValueType::I32, Compare::Unknown).unwrap();
        mem.unmap(0x3000..0x4000);
        mem.poke(HEAP + 0x100, &1i32.to_le_bytes());
        mem.poke(HEAP + 0x5000, &7i32.to_le_bytes());
        s.next_scan(&mem, Compare::Changed).unwrap();
        assert_eq!(addresses(&s), [HEAP + 0x100, HEAP + 0x5000]);
        assert_eq!(s.matches()[1].previous, ScanValue::I32(7));
    }

    /// "Unchanged" right after an unknown-value scan keeps nearly every slot.
    /// Listing them all took 24 bytes a slot, so a 4 GB game ran the machine out
    /// of memory; capping the list instead would lose the value being hunted.
    #[test]
    fn narrowing_an_unknown_scan_never_lists_more_than_the_cap() {
        let size = MAX_SCAN_MATCHES + 3 * SCAN_CHUNK_SIZE;
        let mem = MockMemory::new(HEAP, size);
        let hunted = HEAP + size as u64 - 1;
        let mut s = ScanSession::first_scan(&mem, ValueType::I8, Compare::Unknown).unwrap();
        assert_eq!(s.len(), size);

        mem.poke(HEAP + 5, &[1]);
        s.next_scan(&mem, Compare::Unchanged).unwrap();
        assert_eq!(s.len(), size - 1);
        assert!(matches!(s.results, Results::Snapshot(_)));
        assert_eq!(s.display_matches()[5].address, HEAP + 6);

        // The slot dropped above changes again, and must stay dropped.
        mem.poke(HEAP + 5, &[2]);
        mem.poke(HEAP + 70, &[3]);
        mem.poke(hunted, &[4]);
        s.next_scan(&mem, Compare::Increased).unwrap();
        assert_eq!(addresses(&s), [HEAP + 70, hunted]);
        assert!(matches!(s.results, Results::List(_)));

        // Relative to the last scan, not the first.
        mem.poke(hunted, &[3]);
        s.next_scan(&mem, Compare::Decreased).unwrap();
        assert_eq!(addresses(&s), [hunted]);
    }

    /// Cancelling used to keep only what had been compared so far, so a scan
    /// stopped early threw the candidates away.
    #[test]
    fn cancelling_a_next_scan_keeps_what_it_had_not_compared() {
        let mem = MockMemory::new(HEAP, 0x4000);
        let stop = ScanControl::new();
        stop.request_cancel();
        for first in [Compare::Unknown, exact(0)] {
            let mut s = ScanSession::first_scan(&mem, ValueType::I32, first).unwrap();
            s.next_scan_with(&mem, exact(1), &stop).unwrap();
            assert_eq!(s.len(), 0x1000);
            assert_eq!(s.scan_count(), 1);
        }
    }

    /// The runs are captured and compared on several threads, which finish in
    /// any order; the results list pages through them by address.
    #[test]
    fn an_unknown_scan_over_many_runs_covers_every_slot_in_address_order() {
        let size = 5 * SCAN_WORK_ITEM as usize + 4096;
        let mem = MockMemory::new(HEAP, size);
        let control = ScanControl::new();
        let mut s =
            ScanSession::first_scan_with(&mem, ValueType::I64, Compare::Unknown, &control).unwrap();
        assert_eq!(s.len(), size / 8);
        assert_eq!(control.progress(), (size as u64, size as u64));
        let Results::Snapshot(snaps) = &s.results else {
            panic!("an unknown scan is a snapshot");
        };
        let mut at = HEAP;
        for snap in snaps {
            assert_eq!(snap.base, at);
            at += snap.bytes.len() as u64;
        }

        // One change in every run, each to a value of its own.
        let runs = size.div_ceil(SCAN_CHUNK_SIZE);
        let changed: Vec<u64> = (0..runs)
            .map(|r| HEAP + (r * SCAN_CHUNK_SIZE) as u64 + 8 * r as u64)
            .collect();
        for (r, &addr) in changed.iter().enumerate() {
            mem.poke(addr, &(r as i64 + 1).to_le_bytes());
        }
        let control = ScanControl::new();
        s.next_scan_with(&mem, Compare::Changed, &control).unwrap();
        assert_eq!(control.progress(), (size as u64, size as u64));
        assert_eq!(addresses(&s), changed);
        let values: Vec<_> = s.matches().iter().map(|m| m.previous).collect();
        let expected: Vec<_> = (1..=runs as i64).map(ScanValue::I64).collect();
        assert_eq!(values, expected);
    }

    #[test]
    fn a_float_is_matched_at_the_decimals_it_is_typed_with() {
        for (text, lo, hi) in [
            ("30", "29.5", "30.5"),
            (" 30. ", "29.5", "30.5"),
            ("30.4", "30.35", "30.45"),
            ("30.40", "30.395", "30.405"),
            ("-1", "-1.5", "-0.5"),
            ("0", "-0.5", "0.5"),
            // A sum would make this 0.15000000000000002.
            (".1", "0.05", "0.15"),
            // Written with an exponent, still to the unit and no coarser.
            ("1e3", "999.5", "1000.5"),
            ("1.5e-3", "0.00145", "0.00155"),
        ] {
            for ty in [ValueType::F32, ValueType::F64] {
                let v = |t| ScanValue::parse(ty, t).unwrap();
                let got = Compare::shown_as(ty, text).unwrap();
                assert_eq!(got, Compare::Between(v(lo), v(hi)), "{text}");
                assert!(got.eval(v(text), None), "{text} is not in its own range");
            }
        }
    }

    /// Where half a unit is less than the type can tell apart, and at the ends
    /// of its range.
    #[test]
    fn a_float_too_large_or_too_fine_for_a_range_still_matches_itself() {
        let texts = [
            "123456789012345678".to_owned(),
            "0.1234567890123456789012345".to_owned(),
            format!("{}", f32::MAX),
            format!("{}", f32::MIN),
            "1e-400".to_owned(),
            format!("0.{}1", "0".repeat(400)),
        ];
        for text in &texts {
            for ty in [ValueType::F32, ValueType::F64] {
                let v = ScanValue::parse(ty, text).unwrap();
                assert!(Compare::shown_as(ty, text).unwrap().eval(v, None), "{text}");
            }
        }
        let max = format!("{}", f64::MAX);
        let v = ScanValue::F64(f64::MAX);
        let range = Compare::shown_as(ValueType::F64, &max).unwrap();
        assert!(range.eval(v, None));
        assert!(Compare::shown_as(ValueType::F32, &max).is_err());
    }

    #[test]
    fn an_integer_is_matched_as_itself() {
        let got = Compare::shown_as(ValueType::I32, " 30 ").unwrap();
        assert_eq!(got, exact(30));
        for bad in ["30.5", "", "3o"] {
            assert!(Compare::shown_as(ValueType::I32, bad).is_err());
        }
        for bad in ["", "3o", "NaN", "inf"] {
            assert!(Compare::shown_as(ValueType::F32, bad).is_err());
        }
    }

    #[test]
    fn a_snapshot_yields_only_the_slots_still_alive() {
        for slots in [0, 1, 63, 64, 65, 200] {
            let mut snap = Snapshot::new(HEAP, vec![7; slots * 4 + 3], ValueType::I32);
            let at = |s: &Snapshot| -> Vec<u64> {
                (s.matches(ValueType::I32).map(|m| (m.address - HEAP) / 4)).collect()
            };
            assert_eq!(snap.count, slots);
            assert_eq!(at(&snap), (0..slots as u64).collect::<Vec<_>>());
            snap.alive.iter_mut().for_each(|w| *w &= 1 << 63);
            let last_of_each: Vec<u64> = (63..slots as u64).step_by(64).collect();
            assert_eq!(at(&snap), last_of_each);
        }
    }

    /// A first scan lists the regions, then reads them; a page freed in between
    /// must not take the rest of its chunk with it.
    #[test]
    fn a_first_scan_survives_a_page_freed_after_the_regions_were_listed() {
        let mem = Stale(AtomicMemory::new(HEAP, 0x8000));
        mem.0.unmap(0x3000..0x4000);
        mem.0.poke(HEAP + 0x100, &7391i32.to_le_bytes());
        mem.0.poke(HEAP + 0x5000, &7391i32.to_le_bytes());
        let s = ScanSession::first_scan(&mem, ValueType::I32, exact(7391)).unwrap();
        assert_eq!(addresses(&s), [HEAP + 0x100, HEAP + 0x5000]);

        let s = ScanSession::first_scan(&mem, ValueType::I32, Compare::Unknown).unwrap();
        assert_eq!(s.len(), 0x7000 / 4, "every slot but the freed page's");
        assert!(addresses(&s).contains(&(HEAP + 0x5000)));
    }

    /// The per-value cap of a group scan must keep a *fixed* subset — the lowest
    /// matching addresses — not whichever ones the worker threads finished
    /// first. An order-dependent cap made a group scan over a common value find
    /// the group on one run and miss it on the next.
    #[test]
    fn capped_collect_is_deterministic_and_reports_truncation() {
        let base = 0x10_000u64;
        let mem = MockMemory::new(base, 64 * 1024);
        // Every i32 slot is zero, so the whole region matches: far more than the
        // cap, which forces the truncation path.
        let slots = (64 * 1024 / 4) as u64;
        let cap = 100;
        let zero = Compare::Exact(ScanValue::I32(0));

        let (first, truncated) =
            collect_addresses_with(&mem, ValueType::I32, zero, cap, &ScanControl::new(), true);
        assert!(
            truncated,
            "{slots} matches over a cap of {cap} must truncate"
        );
        assert_eq!(first.len(), cap);
        // Exactly the lowest `cap` slots, in address order.
        let expected: Vec<u64> = (0..cap as u64).map(|i| base + i * 4).collect();
        assert_eq!(first, expected);

        // Identical inputs, identical output — the property that was broken.
        for _ in 0..4 {
            let (again, t) =
                collect_addresses_with(&mem, ValueType::I32, zero, cap, &ScanControl::new(), true);
            assert!(t);
            assert_eq!(again, first);
        }
    }

    /// The two predicates outside the specialized scan loop that consume
    /// `num_cmp` — the result filter and (via `GroupQuery`) the group scan —
    /// never got 0.14.0's native-comparison fix, so assert exactness here.
    #[test]
    fn range_predicates_separate_integers_f64_would_merge() {
        // 2^53 and 2^53+1 are the same f64.
        let lo = 1i64 << 53;
        let hi = lo + 1;
        assert_eq!(lo as f64, hi as f64);

        let base = 0x60_000u64;
        let mem = MockMemory::new(base, 256);
        mem.poke(base, &lo.to_le_bytes());
        mem.poke(base + 8, &hi.to_le_bytes());
        let session = ScanSession::first_scan(&mem, ValueType::I64, Compare::Unknown).unwrap();

        let f = ResultFilter {
            value: Some(Compare::GreaterThan(ScanValue::I64(lo))),
            ..Default::default()
        };
        let (kept, total) = session.filtered_matches(&f);
        assert_eq!(total, 1, "only the larger of the two may pass");
        assert_eq!(kept[0].address, base + 8);
    }

    /// A result filter narrows the *view*, and does so before the display cap
    /// so it can reach candidates the unfiltered list would never show.
    #[test]
    fn result_filter_narrows_by_address_and_value() {
        let base = 0x30_000u64;
        let mem = MockMemory::new(base, 4096);
        // Fill with a value outside the scanned range so the region's zeroed
        // slots don't join the candidate set and blur what the filter did.
        for slot in 0..1024u64 {
            mem.poke(base + slot * 4, &9999i32.to_le_bytes());
        }
        for (off, v) in [(0x00u64, 5i32), (0x10, -7), (0x20, 5), (0x800, 5)] {
            mem.poke(base + off, &v.to_le_bytes());
        }
        let session = ScanSession::first_scan(
            &mem,
            ValueType::I32,
            Compare::Between(ScanValue::I32(-10), ScanValue::I32(10)),
        )
        .unwrap();
        assert_eq!(session.len(), 4);

        // Address window.
        let f = ResultFilter {
            addr_min: Some(base + 0x10),
            addr_max: Some(base + 0x20),
            ..Default::default()
        };
        assert!(f.is_active());
        let (kept, total) = session.filtered_matches(&f);
        assert_eq!(total, kept.len());
        assert_eq!(
            kept.iter().map(|m| m.address).collect::<Vec<_>>(),
            vec![base + 0x10, base + 0x20]
        );

        // Value predicate: negatives only.
        let f = ResultFilter {
            value: Some(Compare::LessThan(ScanValue::I32(0))),
            ..Default::default()
        };
        let (kept, _) = session.filtered_matches(&f);
        assert_eq!(
            kept.iter().map(|m| m.address).collect::<Vec<_>>(),
            vec![base + 0x10]
        );

        // An empty filter is inert, and never claims to be active.
        let none = ResultFilter::default();
        assert!(!none.is_active());
        assert_eq!(session.filtered_matches(&none).1, session.len());
    }

    /// Scanning as Int32 finds positive floats (their bit patterns order the
    /// same way as the numbers), but the recorded value then reads as a huge
    /// integer. A filter typed in the units the user is *reading* must therefore
    /// reinterpret the bytes before comparing.
    #[test]
    fn result_filter_reinterprets_bytes_for_the_displayed_type() {
        let base = 0x50_000u64;
        let mem = MockMemory::new(base, 256);
        // 2135.0f32 — as Int32 this is 1157984256.
        mem.poke(base + 0x10, &2135.0f32.to_le_bytes());
        mem.poke(base + 0x20, &7i32.to_le_bytes());
        let session = ScanSession::first_scan(&mem, ValueType::I32, Compare::Unknown).unwrap();

        // "Between 2000 and 3000" means nothing to the Int32 the scan recorded…
        let as_scanned = ResultFilter {
            value: Some(Compare::Between(ScanValue::I32(2000), ScanValue::I32(3000))),
            ..Default::default()
        };
        assert_eq!(session.filtered_matches(&as_scanned).1, 0);

        // …but read as Float it is exactly the value on screen.
        let as_shown = ResultFilter {
            as_type: Some(ValueType::F32),
            value: Some(Compare::Between(
                ScanValue::F32(2000.0),
                ScanValue::F32(3000.0),
            )),
            ..Default::default()
        };
        let (kept, total) = session.filtered_matches(&as_shown);
        assert_eq!(total, 1);
        assert_eq!(kept[0].address, base + 0x10);
    }

    /// Widening cannot work — the bytes past the scanned width were never
    /// recorded — so it must leave the value alone rather than decode garbage.
    #[test]
    fn result_filter_does_not_widen_beyond_the_scanned_type() {
        let f = ResultFilter {
            as_type: Some(ValueType::F64),
            ..Default::default()
        };
        assert_eq!(f.view(ScanValue::I32(7)), ScanValue::I32(7));
    }

    /// A relative predicate has no previous value to compare a *view* against,
    /// so it must not silently filter everything out.
    #[test]
    fn result_filter_ignores_relative_predicates() {
        let base = 0x40_000u64;
        let mem = MockMemory::new(base, 256);
        mem.poke(base, &1i32.to_le_bytes());
        let session =
            ScanSession::first_scan(&mem, ValueType::I32, Compare::Exact(ScanValue::I32(1)))
                .unwrap();
        let f = ResultFilter {
            value: Some(Compare::Increased),
            ..Default::default()
        };
        assert_eq!(session.filtered_matches(&f).1, session.len());
    }

    /// Below the cap nothing is dropped and truncation is not reported.
    #[test]
    fn uncapped_collect_keeps_every_match() {
        let base = 0x20_000u64;
        let mem = MockMemory::new(base, 4096);
        for off in [0x10u64, 0x40, 0x800] {
            mem.poke(base + off, &7i32.to_le_bytes());
        }
        let (addrs, truncated) = collect_addresses_with(
            &mem,
            ValueType::I32,
            Compare::Exact(ScanValue::I32(7)),
            1000,
            &ScanControl::new(),
            true,
        );
        assert!(!truncated);
        assert_eq!(addrs, vec![base + 0x10, base + 0x40, base + 0x800]);
    }
}
