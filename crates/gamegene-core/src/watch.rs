//! Watchpoints: which code touches an address.
//!
//! The discovery tool the scanner cannot replace. A scan tells you *where* a
//! value lives; a watchpoint tells you *what writes it*, which is how you get
//! from a wandering heap address to the instruction — and from there to the
//! struct base and a pointer path that survives a restart.
//!
//! This module is the platform-independent half: what a watch requests, and
//! what comes back. The mechanism (x86 debug registers behind a debugger
//! loop) lives in `gamegene-platform` and only exists on Windows. Everything
//! here is pure, so the aggregation and the address formatting — where the
//! display bugs actually are — stay testable with no game running.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::process::ModuleInfo;

/// x86 exposes four debug address registers (DR0–DR3), so four watches is the
/// hardware ceiling — not a chosen limit.
pub const MAX_WATCHPOINTS: usize = 4;

/// What kind of access trips a watch.
///
/// There is deliberately no read-only variant: the x86 DR7 read/write field
/// encodes execute, write-only, I/O, and read-*or*-write. Hardware cannot
/// break on reads alone, so offering it would be a lie the UI could not keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchKind {
    /// Data writes only. The usual choice: it answers "what sets this value".
    Write,
    /// Reads and writes both. Noisier — a value the game renders every frame
    /// is read constantly — but it finds code that only *consults* the value.
    ReadWrite,
    /// Execution of the address as code. For a code address, not a value.
    Execute,
}

/// How many bytes the watch covers. The hardware encodes exactly these widths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchWidth {
    B1,
    B2,
    B4,
    B8,
}

impl WatchWidth {
    pub fn bytes(self) -> u64 {
        match self {
            WatchWidth::B1 => 1,
            WatchWidth::B2 => 2,
            WatchWidth::B4 => 4,
            WatchWidth::B8 => 8,
        }
    }

    /// The narrowest width that covers a value of `size` bytes, if any does.
    pub fn covering(size: u64) -> Option<WatchWidth> {
        [
            WatchWidth::B1,
            WatchWidth::B2,
            WatchWidth::B4,
            WatchWidth::B8,
        ]
        .into_iter()
        .find(|w| w.bytes() >= size)
    }
}

/// One address to watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchRequest {
    pub addr: u64,
    pub width: WatchWidth,
    pub kind: WatchKind,
}

impl WatchRequest {
    /// Whether the hardware can actually arm this request.
    ///
    /// A data breakpoint's address must be aligned to its width — the CPU
    /// silently ignores a misaligned one rather than reporting an error, so a
    /// watch that looks armed would simply never fire. Refuse it here instead,
    /// where the UI can say why.
    pub fn is_armable(&self) -> bool {
        self.addr.is_multiple_of(self.width.bytes())
    }
}

/// One instruction seen touching the watched address.
///
/// `rip` is the address of the instruction *after* the access: x86 data
/// breakpoints are traps, not faults, so the CPU reports the watch after the
/// access has completed. The exact instruction is the one before it, which
/// needs a disassembler to find (and is why naming the operands is a later
/// job) — the module+offset of `rip` is already enough to identify the site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchHit {
    pub rip: u64,
    pub thread_id: u32,
    pub hits: u64,
}

/// Accumulated watch hits, one row per instruction.
///
/// A hot address is touched thousands of times a second by a handful of
/// instructions, so the useful view is "which sites, how often", not a running
/// log. Rows stay ordered by hit count so the writer that matters is at the top
/// without the UI having to sort every frame.
#[derive(Debug, Clone, Default)]
pub struct WatchLog {
    hits: Vec<WatchHit>,
    total: u64,
}

impl WatchLog {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one hit in, merging by instruction address.
    pub fn record(&mut self, rip: u64, thread_id: u32) {
        self.total = self.total.saturating_add(1);
        if let Some(row) = self.hits.iter_mut().find(|h| h.rip == rip) {
            row.hits = row.hits.saturating_add(1);
            // The last thread to hit it, so a row that moves between threads
            // shows the most recent rather than a stale first sighting.
            row.thread_id = thread_id;
        } else {
            self.hits.push(WatchHit {
                rip,
                thread_id,
                hits: 1,
            });
        }
        // Stable sort, descending by count: sites with equal counts keep
        // first-seen order rather than shuffling under the user's cursor.
        self.hits.sort_by_key(|h| std::cmp::Reverse(h.hits));
    }

    /// Distinct instruction sites, most frequent first.
    pub fn hits(&self) -> &[WatchHit] {
        &self.hits
    }

    /// Every access counted, including repeats from the same site.
    pub fn total(&self) -> u64 {
        self.total
    }

    pub fn is_empty(&self) -> bool {
        self.hits.is_empty()
    }

    pub fn clear(&mut self) {
        self.hits.clear();
        self.total = 0;
    }
}

/// The x86 debug-control (DR7) and debug-address (DR0–DR3) register values
/// that arm a set of watches — computed here, in portable code, so the bit
/// twiddling is unit-tested rather than discovered on a live target where a
/// wrong field means "never fires" with no error to show.
///
/// DR7 layout used here (Intel SDM Vol. 3B §17.2):
/// - bit `2*slot`      — local enable for that slot (we do not use global
///   enable: it needs a task switch to clear and we tear down explicitly).
/// - bits `16+4*slot`  — read/write condition (00 execute, 01 write, 11 r/w).
/// - bits `18+4*slot`  — length (00→1, 01→2, 10→8, 11→4; note the odd order,
///   which is exactly the kind of thing a test should pin).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DebugRegs {
    /// DR0–DR3: the watched linear addresses, one per used slot.
    pub dr: [u64; MAX_WATCHPOINTS],
    /// DR7: the control word enabling and describing each slot.
    pub dr7: u64,
}

/// The 2-bit DR7 read/write encoding for a [`WatchKind`].
fn rw_bits(kind: WatchKind) -> u64 {
    match kind {
        WatchKind::Execute => 0b00,
        WatchKind::Write => 0b01,
        // 0b10 is I/O breakpoints; data read-or-write is 0b11.
        WatchKind::ReadWrite => 0b11,
    }
}

/// The 2-bit DR7 length encoding for a [`WatchWidth`]. The 8-byte code is
/// `0b10`, which sits out of order between 2 and 4 — a genuine hardware quirk,
/// not a typo.
fn len_bits(width: WatchWidth) -> u64 {
    match width {
        WatchWidth::B1 => 0b00,
        WatchWidth::B2 => 0b01,
        WatchWidth::B8 => 0b10,
        WatchWidth::B4 => 0b11,
    }
}

impl DebugRegs {
    /// Assemble the register values for up to [`MAX_WATCHPOINTS`] requests.
    ///
    /// Requests past the fourth are dropped — there are only four address
    /// registers, and the panel refuses to queue more, but clamping here means
    /// the platform layer can trust the slice it is handed. A request the
    /// hardware would ignore ([`WatchRequest::is_armable`] false) is skipped
    /// rather than silently arming a dead slot.
    pub fn arm(requests: &[WatchRequest]) -> DebugRegs {
        let mut regs = DebugRegs::default();
        for (slot, req) in requests
            .iter()
            .filter(|r| r.is_armable())
            .take(MAX_WATCHPOINTS)
            .enumerate()
        {
            regs.dr[slot] = req.addr;
            // Local-enable this slot.
            regs.dr7 |= 1 << (2 * slot);
            // Condition and length go in the upper half, four bits per slot.
            let shift = 16 + 4 * slot;
            regs.dr7 |= rw_bits(req.kind) << shift;
            regs.dr7 |= len_bits(req.width) << (shift + 2);
        }
        regs
    }

    /// How many slots this control word enables (popcount of the local-enable
    /// bits, which sit at even positions 0,2,4,6).
    pub fn armed_slots(&self) -> u32 {
        (0..MAX_WATCHPOINTS)
            .filter(|slot| self.dr7 & (1 << (2 * slot)) != 0)
            .count() as u32
    }
}

/// Render a code address as `module+offset`, or bare hex when it belongs to no
/// loaded module (JIT-compiled code, which is most of a Mono game's own logic).
///
/// The offset is what survives a restart: ASLR moves the module base every
/// launch, so `GameAssembly.dll+1a2b3c` is a note worth keeping and the raw
/// address is not.
pub fn describe_code_address(addr: u64, modules: &[ModuleInfo]) -> String {
    match modules.iter().find(|m| m.contains(addr)) {
        Some(m) => format!("{}+{:x}", m.name, addr - m.base),
        None => format!("{addr:016x}"),
    }
}

/// Shared stop flag and counter for a watch running on its own thread.
///
/// Mirrors [`crate::scan::ScanControl`]: the UI holds one end, the debug loop
/// polls the other. A watch differs from a scan in that it never finishes on
/// its own — it runs until it is stopped, so the flag is the only exit.
#[derive(Debug, Default)]
pub struct WatchControl {
    stop: AtomicBool,
    seen: AtomicU64,
}

impl WatchControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the debug loop to detach at its next event.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub fn note_hit(&self) {
        self.seen.fetch_add(1, Ordering::Relaxed);
    }

    /// Hits seen so far, for a live counter while the log is being drained.
    pub fn seen(&self) -> u64 {
        self.seen.load(Ordering::Relaxed)
    }
}
