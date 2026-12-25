//! Memory for tests that behaves like a real process where `MockMemory` does
//! not: a read that runs past the end fails whole. It also counts what a real
//! process would be slow at.

use gamegene_core::mock::MockMemory;
use gamegene_core::{MemError, MemoryRegion, MemorySource, ModuleInfo};
use std::sync::atomic::{AtomicUsize, Ordering};

pub(super) struct TestMemory {
    pub mem: MockMemory,
    /// The first address after the mapped memory.
    end: u64,
    reads: AtomicUsize,
    listings: AtomicUsize,
}

impl TestMemory {
    pub fn new(base: u64, size: usize) -> Self {
        TestMemory {
            mem: MockMemory::new(base, size),
            end: base + size as u64,
            reads: AtomicUsize::new(0),
            listings: AtomicUsize::new(0),
        }
    }

    /// How many reads there were since the last time this was asked.
    pub fn take_reads(&self) -> usize {
        self.reads.swap(0, Ordering::Relaxed)
    }

    /// How many times the modules were listed since the last time this was asked.
    pub fn take_listings(&self) -> usize {
        self.listings.swap(0, Ordering::Relaxed)
    }
}

impl MemorySource for TestMemory {
    fn regions(&self) -> Vec<MemoryRegion> {
        self.mem.regions()
    }
    fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if addr + buf.len() as u64 > self.end {
            return Err(MemError::Read {
                addr,
                reason: "only part of it is mapped".into(),
            });
        }
        self.mem.read(addr, buf)
    }
    fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
        self.mem.write(addr, data)
    }
    fn modules(&self) -> Vec<ModuleInfo> {
        self.listings.fetch_add(1, Ordering::Relaxed);
        self.mem.modules()
    }
}
