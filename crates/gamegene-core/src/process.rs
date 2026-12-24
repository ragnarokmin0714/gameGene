//! The boundary between the platform-independent engine and the OS.
//!
//! Everything above this trait (scanning, the cheat table) is pure logic and
//! runs on any platform, which is what makes it unit-testable without a real
//! game running. The platform crate provides the real Windows/Linux
//! implementations; tests use [`crate::mock::MockMemory`].

use crate::constants::SCAN_CHUNK_SIZE;
use crate::error::MemError;
use std::ops::Range;

/// A contiguous run of the target's address space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryRegion {
    /// Start address in the target process.
    pub base: u64,
    /// Length in bytes.
    pub size: u64,
    /// Whether the region is writable (candidate for edits).
    pub writable: bool,
    /// Whether the region holds code, which is where a signature is looked for.
    pub executable: bool,
}

/// A loaded module (executable / library) image in the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleInfo {
    pub name: String,
    pub base: u64,
    pub size: u64,
    /// The image's full path as the OS reports it, or empty when unknown. A
    /// Unity game's `Managed` folder sits next to its executable, so this is
    /// how the type browser finds the assemblies without asking.
    pub path: String,
}

impl ModuleInfo {
    /// Whether `addr` falls within this module's image — i.e. is a "static"
    /// address that keeps a stable offset from the module base across restarts.
    pub fn contains(&self, addr: u64) -> bool {
        addr >= self.base && addr < self.base.saturating_add(self.size)
    }
}

/// Read/write access to another process's memory, plus module lookup.
///
/// Implementations must be safe to call from the scan engine with `&self`;
/// backends that need interior mutation use their own synchronization.
pub trait MemorySource: Send + Sync {
    /// Regions worth scanning (committed, readable, non-guarded).
    fn regions(&self) -> Vec<MemoryRegion>;

    /// Read into `buf`, returning how many bytes were actually read.
    ///
    /// A short read (fewer bytes than requested) is normal near the end of a
    /// region or across an unreadable page and must not be treated as an error.
    fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError>;

    /// Write `data` at `addr`.
    fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError>;

    /// Base address of a loaded module (e.g. `"game.exe"`), if present.
    ///
    /// Used to turn a saved module+offset locator back into a live address
    /// after the game restarts and ASLR moves everything.
    fn module_base(&self, _name: &str) -> Option<u64> {
        None
    }

    /// All loaded modules, used by the pointer scanner to recognize static
    /// anchor addresses. Defaults to empty (no module info available).
    fn modules(&self) -> Vec<ModuleInfo> {
        Vec::new()
    }

    /// Whether the process is still there. `true` when the system cannot say:
    /// taking a live game for a closed one would drop everything found in it.
    fn is_running(&self) -> bool {
        true
    }

    /// Whether the process is a 32-bit one. Its values scan like any other's,
    /// but its pointers are half of [`POINTER_SIZE`](crate::constants::POINTER_SIZE).
    fn is_32_bit(&self) -> bool {
        false
    }
}

/// A process seen through the regions `keep` accepts, and otherwise unchanged:
/// what a scan sweeps is whatever [`MemorySource::regions`] lists.
pub(crate) struct Narrowed<'a, F> {
    pub source: &'a dyn MemorySource,
    /// The part of a region to sweep, or `None` to leave it out.
    pub keep: F,
}

impl<F: Fn(MemoryRegion) -> Option<MemoryRegion> + Send + Sync> MemorySource for Narrowed<'_, F> {
    fn regions(&self) -> Vec<MemoryRegion> {
        (self.source.regions().into_iter())
            .filter_map(&self.keep)
            .collect()
    }
    fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
        self.source.read(addr, buf)
    }
    fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
        self.source.write(addr, data)
    }
    fn module_base(&self, name: &str) -> Option<u64> {
        self.source.module_base(name)
    }
    fn modules(&self) -> Vec<ModuleInfo> {
        self.source.modules()
    }
    fn is_running(&self) -> bool {
        self.source.is_running()
    }
    fn is_32_bit(&self) -> bool {
        self.source.is_32_bit()
    }
}

/// The process without its read-only memory: code, constants, mapped files. A
/// value the game changes is not there, so a scan is faster and its list
/// shorter without it — except in the few games that keep a value in a page they
/// unlock only to write, which is why this is a choice.
pub fn writable_only(source: &dyn MemorySource) -> impl MemorySource + '_ {
    Narrowed {
        source,
        keep: |r: MemoryRegion| r.writable.then_some(r),
    }
}

/// One OS page. Reads are cut at page boundaries so an unreadable page costs a
/// page rather than the whole request.
const PAGE: u64 = 4096;

/// Fill as much of `buf` as the source will give, starting at `addr`, and return
/// how many leading bytes were filled.
///
/// `ReadProcessMemory` fails **atomically**: ask for 256 bytes 200 bytes before
/// the end of a region and it returns nothing at all, not the 200 that are
/// there. A single call is therefore the wrong shape for anything reading a
/// fixed-size window at a user-chosen address — the memory viewer showed a whole
/// page as unreadable at a region edge, and structure dissection gave up
/// entirely. Reading forward a page at a time and stopping at the first failure
/// yields the longest readable prefix instead.
///
/// Bytes past the returned length are left untouched, so callers must not read
/// them.
pub fn read_prefix(src: &dyn MemorySource, addr: u64, buf: &mut [u8]) -> usize {
    let mut filled = 0usize;
    while filled < buf.len() {
        let at = addr.saturating_add(filled as u64);
        // Stop at the next page boundary, so a bad page cannot poison a read
        // that would otherwise have succeeded.
        let to_page = PAGE - (at % PAGE);
        let want = to_page.min((buf.len() - filled) as u64) as usize;
        match src.read(at, &mut buf[filled..filled + want]) {
            Ok(got) if got > 0 => {
                filled += got;
                if got < want {
                    break; // short read: a gap starts here
                }
            }
            _ => break,
        }
    }
    filled
}

/// Read as much of `[addr, addr + buf.len())` as is readable, *whatever gaps it
/// has*, and return the filled parts as ascending, non-touching ranges into
/// `buf`.
///
/// Where [`read_prefix`] wants the bytes up to the first gap, a scan wants the
/// bytes on both sides of it. One plain read cannot give them: with
/// `ReadProcessMemory` failing atomically, a single unmapped page inside the
/// request loses all of it, and a scan that takes that for "nothing here" drops
/// every candidate the block covered.
///
/// A gap-free read stays one call per [`SCAN_CHUNK_SIZE`]; only a chunk that
/// comes back short is walked again a page at a time. Bytes outside the
/// returned ranges are unspecified.
pub(crate) fn read_spans(src: &dyn MemorySource, addr: u64, buf: &mut [u8]) -> Vec<Range<usize>> {
    fn keep(spans: &mut Vec<Range<usize>>, from: usize, len: usize) {
        match spans.last_mut() {
            _ if len == 0 => {}
            Some(last) if last.end == from => last.end += len,
            _ => spans.push(from..from + len),
        }
    }

    let mut spans = Vec::new();
    let mut start = 0usize;
    while start < buf.len() {
        let end = buf.len().min(start + SCAN_CHUNK_SIZE);
        let at = addr.saturating_add(start as u64);
        let got = src.read(at, &mut buf[start..end]).unwrap_or(0);
        keep(&mut spans, start, got);

        let mut off = start + got;
        while off < end {
            let at = addr.saturating_add(off as u64);
            let stop = end.min(off + (PAGE - at % PAGE) as usize);
            let got = src.read(at, &mut buf[off..stop]).unwrap_or(0);
            keep(&mut spans, off, got);
            off = stop;
        }
        start = end;
    }
    spans
}

/// A fake process that reads the way Windows does: a request touching any
/// unmapped byte fails whole. `MockMemory` returns the readable part instead,
/// which is why the scans could lose candidates with every test green.
#[cfg(test)]
pub(crate) mod atomic {
    use super::*;
    use std::sync::RwLock;

    pub(crate) struct AtomicMemory {
        base: u64,
        data: RwLock<Vec<u8>>,
        /// Unmapped ranges, as offsets from `base`, ascending.
        gaps: RwLock<Vec<Range<u64>>>,
    }

    impl AtomicMemory {
        pub(crate) fn new(base: u64, size: usize) -> Self {
            AtomicMemory {
                base,
                data: RwLock::new(vec![0; size]),
                gaps: RwLock::new(Vec::new()),
            }
        }

        /// Unmap `[base + gap.start, base + gap.end)`, as a process freeing
        /// memory while it is being scanned would.
        pub(crate) fn unmap(&self, gap: Range<u64>) {
            self.gaps.write().unwrap().push(gap);
        }

        pub(crate) fn poke(&self, addr: u64, bytes: &[u8]) {
            let at = (addr - self.base) as usize;
            self.data.write().unwrap()[at..at + bytes.len()].copy_from_slice(bytes);
        }
    }

    /// [`AtomicMemory`] whose region list is out of date: one gap-free region
    /// over all of it, as a scan sees when a page is freed after the regions
    /// were listed. The region is also the one module, so a pointer scan has an
    /// anchor in it.
    pub(crate) struct Stale(pub(crate) AtomicMemory);

    impl MemorySource for Stale {
        fn regions(&self) -> Vec<MemoryRegion> {
            vec![MemoryRegion {
                base: self.0.base,
                size: self.0.data.read().unwrap().len() as u64,
                writable: true,
                executable: true,
            }]
        }

        fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
            self.0.read(addr, buf)
        }

        fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
            self.0.write(addr, data)
        }

        fn module_base(&self, name: &str) -> Option<u64> {
            (name == "game.exe").then_some(self.0.base)
        }

        fn modules(&self) -> Vec<ModuleInfo> {
            vec![ModuleInfo {
                name: "game.exe".into(),
                path: "/game.exe".into(),
                base: self.0.base,
                size: self.0.data.read().unwrap().len() as u64,
            }]
        }
    }

    impl MemorySource for AtomicMemory {
        fn regions(&self) -> Vec<MemoryRegion> {
            let size = self.data.read().unwrap().len() as u64;
            let mut out = Vec::new();
            let mut from = 0;
            for gap in self.gaps.read().unwrap().iter() {
                out.push(from..gap.start);
                from = gap.end;
            }
            out.push(from..size);
            out.into_iter()
                .filter(|r| !r.is_empty())
                .map(|r| MemoryRegion {
                    base: self.base + r.start,
                    size: r.end - r.start,
                    writable: true,
                    executable: true,
                })
                .collect()
        }

        fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
            let data = self.data.read().unwrap();
            let end = addr + buf.len() as u64;
            let mapped = addr >= self.base
                && end <= self.base + data.len() as u64
                && !(self.gaps.read().unwrap().iter())
                    .any(|g| addr < self.base + g.end && end > self.base + g.start);
            if !mapped {
                return Err(MemError::Read {
                    addr,
                    reason: "only part of the request was mapped".into(),
                });
            }
            let at = (addr - self.base) as usize;
            buf.copy_from_slice(&data[at..at + buf.len()]);
            Ok(buf.len())
        }

        fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
            self.poke(addr, data);
            Ok(())
        }

        fn module_base(&self, _name: &str) -> Option<u64> {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::atomic::AtomicMemory;
    use super::*;
    use crate::mock::MockMemory;

    #[test]
    fn read_spans_returns_both_sides_of_a_gap() {
        let base = 0x10_000u64;
        let mem = AtomicMemory::new(base, 0x4000);
        mem.poke(base + 0x2000, &[9]);
        mem.unmap(0x1000..0x2000);
        // Starts mid-page: the walk must still stop at page boundaries.
        let mut buf = vec![0u8; 0x3000];
        let spans = read_spans(&mem, base + 0x10, &mut buf);
        assert_eq!(spans, [0..0xFF0, 0x1FF0..0x3000]);
        assert_eq!(buf[0x1FF0], 9);
    }

    #[test]
    fn read_spans_of_mapped_memory_is_one_range_and_of_unmapped_is_none() {
        let mem = AtomicMemory::new(0x10_000, 0x4000);
        let mut buf = vec![0u8; 0x4000];
        let whole = |n: usize| vec![Range { start: 0, end: n }];
        assert_eq!(read_spans(&mem, 0x10_000, &mut buf), whole(0x4000));
        assert!(read_spans(&mem, 0x90_000, &mut buf).is_empty());
        // A source that reads short instead of failing gives the same answer.
        let mem = MockMemory::new(0x10_000, 100);
        assert_eq!(read_spans(&mem, 0x10_000, &mut buf), whole(100));
    }

    #[test]
    fn read_prefix_returns_the_readable_part_at_a_region_edge() {
        // A 100-byte region: asking for 256 must yield the 100 that exist.
        let base = 0x10_000u64;
        let mem = MockMemory::new(base, 100);
        mem.poke(base + 96, &[1, 2, 3, 4]);
        let mut buf = [0u8; 256];
        let n = read_prefix(&mem, base, &mut buf);
        assert_eq!(n, 100);
        assert_eq!(&buf[96..100], &[1, 2, 3, 4]);
    }

    #[test]
    fn read_prefix_of_an_unreadable_address_is_empty() {
        let mem = MockMemory::new(0x10_000, 64);
        let mut buf = [0u8; 16];
        assert_eq!(read_prefix(&mem, 0x1_000, &mut buf), 0);
    }
}
