//! OS-specific implementations of [`gamegene_core::MemorySource`].
//!
//! The rest of the app is written against the trait and this crate's small
//! [`list_processes`] / [`attach`] API; the actual syscalls live in per-OS
//! modules selected by `cfg`. Windows is the primary target; a Linux
//! (`/proc`) backend exists so the engine can be exercised end-to-end on a dev
//! machine, and any other OS degrades gracefully to "no processes".

use gamegene_core::{MemError, MemorySource, PrefStore};
use std::sync::Arc;

/// A process the user could attach to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    pub pid: u32,
    pub name: String,
}

#[cfg(any(target_os = "windows", target_os = "linux"))]
mod module_cache;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as backend;

/// The Windows watchpoint backend (hardware debug registers via a debugger
/// loop). Behind the `watchpoints` feature so a build that does not want the
/// DebugActiveProcess/SetThreadContext API surface does not carry it.
#[cfg(all(target_os = "windows", feature = "watchpoints"))]
pub mod watch_win;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as backend;

/// List candidate target processes, most-relevant first.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub fn list_processes() -> Vec<ProcessInfo> {
    backend::list_processes()
}

/// Attach to a process by pid.
#[cfg(any(target_os = "windows", target_os = "linux"))]
pub fn attach(pid: u32) -> Result<Box<dyn MemorySource>, MemError> {
    backend::attach(pid)
}

/// The process owning the foreground (focused) window, if it can be
/// determined. Used to "lock onto" the game the user is currently playing.
/// Only implemented on Windows; elsewhere returns `None`.
#[cfg(target_os = "windows")]
pub fn foreground_process() -> Option<ProcessInfo> {
    backend::foreground_process()
}

#[cfg(not(target_os = "windows"))]
pub fn foreground_process() -> Option<ProcessInfo> {
    None
}

#[cfg(target_os = "windows")]
mod prefs_win;

/// Unity PlayerPrefs on this machine: the registry on Windows, and a store that
/// says it is unsupported anywhere else.
pub fn pref_store() -> Arc<dyn PrefStore> {
    #[cfg(target_os = "windows")]
    return Arc::new(prefs_win::RegistryPrefs);
    #[cfg(not(target_os = "windows"))]
    return Arc::new(no_prefs::NoPrefs);
}

#[cfg(not(target_os = "windows"))]
mod no_prefs {
    use gamegene_core::{PrefStore, PrefsError, PrefsLocation, RawPref};

    pub struct NoPrefs;

    impl PrefStore for NoPrefs {
        fn list(&self, _: &PrefsLocation) -> Result<Vec<RawPref>, PrefsError> {
            Err(PrefsError::Unsupported)
        }
        fn read(&self, _: &PrefsLocation, _: &[u16]) -> Result<Option<RawPref>, PrefsError> {
            Err(PrefsError::Unsupported)
        }
        fn write(&self, _: &PrefsLocation, _: &RawPref) -> Result<(), PrefsError> {
            Err(PrefsError::Unsupported)
        }
    }
}

/// Fallback for unsupported platforms (e.g. macOS): nothing to attach to.
#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn list_processes() -> Vec<ProcessInfo> {
    Vec::new()
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
pub fn attach(_pid: u32) -> Result<Box<dyn MemorySource>, MemError> {
    Err(MemError::NotAttached)
}

/// The name of the OS backend compiled in, for display in the UI.
pub const BACKEND_NAME: &str = if cfg!(target_os = "windows") {
    "Windows (ReadProcessMemory)"
} else if cfg!(target_os = "linux") {
    "Linux (/proc)"
} else {
    "unsupported"
};
