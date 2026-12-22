//! Freezing on its own thread.
//!
//! Frozen values used to be re-written from the UI's update loop, and eframe
//! stops calling that while the window is minimised — which is exactly when the
//! user is in the game. The UI now only says *what* is frozen; this thread does
//! the writing, whatever the window is doing.

use gamegene_core::constants::FREEZE_INTERVAL_MS;
use gamegene_core::table::{CheatTable, TableEntry};
use gamegene_core::MemorySource;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

/// What to keep writing, and where.
struct Work {
    source: Arc<dyn MemorySource>,
    /// Only the frozen entries.
    table: CheatTable,
}

#[derive(Default)]
struct State {
    work: Option<Arc<Work>>,
    quit: bool,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    /// Nothing here panics with the lock held, and freezing must not stop if
    /// that ever changes.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Owns the freezing thread, which starts with the first frozen entry and ends
/// when this is dropped.
#[derive(Default)]
pub(super) struct Freezer {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl Freezer {
    /// Freeze exactly the frozen ones among `entries`, in `source`. Called every
    /// frame, so it does nothing unless something changed.
    pub(super) fn set(&mut self, source: Option<&Arc<dyn MemorySource>>, entries: &[TableEntry]) {
        let frozen = || entries.iter().filter(|e| e.frozen);
        let mut state = self.shared.lock();
        let same = match (&state.work, source) {
            (None, None) => true,
            (None, Some(_)) => frozen().next().is_none(),
            (Some(_), None) => false,
            (Some(work), Some(source)) => {
                Arc::ptr_eq(&work.source, source) && work.table.entries.iter().eq(frozen())
            }
        };
        if same {
            return;
        }
        let mut table = CheatTable::new();
        table.entries.extend(frozen().cloned());
        state.work = (source.filter(|_| !table.entries.is_empty())).map(|source| {
            Arc::new(Work {
                source: source.clone(),
                table,
            })
        });
        let working = state.work.is_some();
        drop(state);
        self.shared.wake.notify_one();
        if working && self.thread.is_none() {
            let shared = self.shared.clone();
            self.thread = Some(std::thread::spawn(move || run(&shared)));
        }
    }
}

impl Drop for Freezer {
    fn drop(&mut self) {
        self.shared.lock().quit = true;
        self.shared.wake.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(shared: &Shared) {
    let mut state = shared.lock();
    while !state.quit {
        let Some(work) = state.work.clone() else {
            state = (shared.wake.wait(state)).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        // Not under the lock: resolving a pinned entry walks the target's module
        // list, and the UI takes this lock every frame.
        drop(state);
        work.table.tick_frozen(&*work.source);
        drop(work);

        state = shared.lock();
        if !state.quit {
            let pause = Duration::from_millis(FREEZE_INTERVAL_MS);
            state = (shared.wake.wait_timeout(state, pause))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::mock::MockMemory;
    use gamegene_core::table::Locator;
    use gamegene_core::value::{ScanValue, ValueType};
    use std::time::Instant;

    const AT: u64 = 0x10_000;

    fn entry(value: i32, frozen: bool) -> TableEntry {
        TableEntry {
            id: 1,
            label: "HP".into(),
            value_type: ValueType::I32,
            locator: Locator::Absolute(AT),
            desired: Some(ScanValue::I32(value)),
            frozen,
            notes: String::new(),
        }
    }

    fn value(mem: &MockMemory) -> i32 {
        let mut b = [0u8; 4];
        mem.read(AT, &mut b).unwrap();
        i32::from_le_bytes(b)
    }

    /// Wait for `want`, as the game keeps setting the value to something else.
    fn reaches(mem: &MockMemory, want: i32) -> bool {
        let end = Instant::now() + Duration::from_secs(10);
        while Instant::now() < end {
            if value(mem) == want {
                return true;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        false
    }

    /// Nothing but the first `set` happens on this thread, as when the window is
    /// minimised and no frame is ever drawn.
    #[test]
    fn a_frozen_value_is_written_without_any_frame() {
        let mem = Arc::new(MockMemory::new(AT, 64));
        let source: Arc<dyn MemorySource> = mem.clone();
        let mut freezer = Freezer::default();
        freezer.set(Some(&source), &[entry(500, true)]);
        for _ in 0..3 {
            assert!(reaches(&mem, 500), "the freeze stopped");
            mem.poke(AT, &1i32.to_le_bytes());
        }

        freezer.set(Some(&source), &[entry(700, true)]);
        assert!(reaches(&mem, 700), "an edited value is picked up");
    }

    #[test]
    fn nothing_is_written_once_unfrozen_or_detached() {
        for detach in [false, true] {
            let mem = Arc::new(MockMemory::new(AT, 64));
            let source: Arc<dyn MemorySource> = mem.clone();
            let mut freezer = Freezer::default();
            freezer.set(Some(&source), &[entry(500, true)]);
            assert!(reaches(&mem, 500));

            if detach {
                freezer.set(None, &[entry(500, true)]);
            } else {
                freezer.set(Some(&source), &[entry(500, false)]);
            }
            // One pass may have been under way already; it must be the last.
            let quiet = (0..10).any(|_| {
                mem.poke(AT, &1i32.to_le_bytes());
                std::thread::sleep(Duration::from_millis(FREEZE_INTERVAL_MS * 3));
                value(&mem) == 1
            });
            assert!(quiet, "still writing");
        }
    }

    #[test]
    fn no_thread_runs_until_something_is_frozen() {
        let source: Arc<dyn MemorySource> = Arc::new(MockMemory::new(AT, 64));
        let mut freezer = Freezer::default();
        freezer.set(Some(&source), &[entry(500, false)]);
        assert!(freezer.thread.is_none());
        freezer.set(Some(&source), &[entry(500, true)]);
        assert!(freezer.thread.is_some());
    }
}
