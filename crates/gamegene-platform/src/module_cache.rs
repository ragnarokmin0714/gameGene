//! A process's module list, kept for a moment.
//!
//! A pinned table entry is found through its module's base address, every frame
//! for the display and many times a second while it is frozen. Asking the system
//! each time means walking every module the game has loaded, for an answer that
//! practically never changes.

use gamegene_core::ModuleInfo;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a list is believed. Short, because a frozen entry *writes* through
/// it: a module that did move is noticed within this time.
const KEEP: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(crate) struct ModuleCache(Mutex<Option<(Instant, Vec<ModuleInfo>)>>);

impl ModuleCache {
    /// The base of the first module `is_it` accepts, calling `list` only when
    /// the list kept is older than [`KEEP`].
    pub(crate) fn base(
        &self,
        now: Instant,
        list: impl FnOnce() -> Vec<ModuleInfo>,
        is_it: impl Fn(&ModuleInfo) -> bool,
    ) -> Option<u64> {
        let mut kept = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if (kept.as_ref()).is_none_or(|(at, _)| now.saturating_duration_since(*at) >= KEEP) {
            // An empty list is a failed call, not a process without modules.
            *kept = Some((now, list())).filter(|(_, modules)| !modules.is_empty());
        }
        let (_, modules) = kept.as_ref()?;
        modules.iter().find(|m| is_it(m)).map(|m| m.base)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn module(name: &str, base: u64) -> ModuleInfo {
        ModuleInfo {
            name: name.into(),
            base,
            size: 0x1000,
            path: String::new(),
        }
    }

    #[test]
    fn the_system_is_asked_once_a_second_and_a_moved_module_is_noticed() {
        let cache = ModuleCache::default();
        let start = Instant::now();
        let asked = Cell::new(0);
        let base = |after_ms: u64, at: u64| {
            let list = || {
                asked.set(asked.get() + 1);
                vec![module("game.exe", at), module("engine.dll", at + 0x5000)]
            };
            let now = start + Duration::from_millis(after_ms);
            cache.base(now, list, |m| m.name == "engine.dll")
        };
        assert_eq!(base(0, 0x1000), Some(0x6000));
        for ms in [1, 500, 999] {
            assert_eq!(base(ms, 0x9000), Some(0x6000));
        }
        assert_eq!(asked.get(), 1);
        assert_eq!(base(1000, 0x9000), Some(0xE000));
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn a_failed_listing_is_tried_again_at_once() {
        let cache = ModuleCache::default();
        let now = Instant::now();
        assert_eq!(cache.base(now, Vec::new, |_| true), None);
        let list = || vec![module("game.exe", 0x1000)];
        assert_eq!(cache.base(now, list, |_| true), Some(0x1000));
    }
}
