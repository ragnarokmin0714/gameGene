//! A watchpoint running on a background thread.
//!
//! The debug loop blocks — `WaitForDebugEvent` owns its thread for the whole
//! life of the watch — so it cannot run on the UI thread the way a quick scan
//! could. Unlike a [`Job`](super::job::Job) it has no one result: hits are folded
//! into a shared [`WatchLog`] as they come, whether or not the window is being
//! drawn, and a shared [`WatchControl`] is the stop button.
//!
//! Only the Windows backend actually runs a loop; on every other target the
//! job constructs but reports itself unsupported, so the panel can render and
//! explain rather than being compiled out.

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use gamegene_core::watch::{WatchControl, WatchLog, WatchRequest};

/// How a watch ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEnd {
    /// It was asked to stop, or the game closed.
    #[cfg_attr(
        not(all(target_os = "windows", feature = "watchpoints")),
        allow(dead_code)
    )]
    Stopped,
    /// This build cannot watch anything.
    #[cfg_attr(all(target_os = "windows", feature = "watchpoints"), allow(dead_code))]
    Unsupported,
    /// The system refused, and why.
    #[cfg_attr(
        not(all(target_os = "windows", feature = "watchpoints")),
        allow(dead_code)
    )]
    Failed(String),
    /// The worker panicked.
    Crashed,
}

/// A live watch: the worker thread, the stop flag, and what it has seen.
pub struct WatchJob {
    control: Arc<WatchControl>,
    log: Arc<Mutex<WatchLog>>,
    /// `None` once it has ended.
    handle: Option<JoinHandle<WatchEnd>>,
}

fn lock(log: &Mutex<WatchLog>) -> MutexGuard<'_, WatchLog> {
    log.lock().unwrap_or_else(|e| e.into_inner())
}

impl WatchJob {
    /// Attach to `pid` and begin watching `requests`. Returns a job whether or
    /// not the platform can actually watch — a build without the backend
    /// reports "unsupported" through the same surface rather than vanishing.
    pub fn start(pid: u32, requests: Vec<WatchRequest>) -> WatchJob {
        Self::spawn(move |control, log| watch(pid, requests, control, log))
    }

    /// Run `worker` on a thread of its own. It has to return soon after the
    /// control is asked to stop.
    pub(super) fn spawn(
        worker: impl FnOnce(Arc<WatchControl>, Arc<Mutex<WatchLog>>) -> WatchEnd + Send + 'static,
    ) -> WatchJob {
        let control = Arc::new(WatchControl::new());
        let log = Arc::new(Mutex::new(WatchLog::new()));
        let shared = (control.clone(), log.clone());
        WatchJob {
            control,
            log,
            handle: Some(std::thread::spawn(move || worker(shared.0, shared.1))),
        }
    }

    /// Look whether the worker has ended, and return how, once. Call this every
    /// frame.
    pub fn pump(&mut self) -> Option<WatchEnd> {
        let handle = self.handle.take_if(|h| h.is_finished())?;
        Some(handle.join().unwrap_or(WatchEnd::Crashed))
    }

    /// The hits so far, one row per place in the code.
    pub fn log(&self) -> WatchLog {
        lock(&self.log).clone()
    }

    /// Ask the debug loop to detach. It keeps running until it notices, so the
    /// job must still be pumped until it is no longer [running](Self::is_running).
    pub fn request_stop(&self) {
        self.control.request_stop();
    }

    /// Whether the worker is still there, as far as [`pump`](Self::pump) knows.
    pub fn is_running(&self) -> bool {
        self.handle.is_some()
    }
}

/// The platform's debug loop, with its hits folded into `log` by a thread that
/// does nothing else: the loop itself has to get back to the game quickly.
#[cfg(all(target_os = "windows", feature = "watchpoints"))]
fn watch(
    pid: u32,
    requests: Vec<WatchRequest>,
    control: Arc<WatchControl>,
    log: Arc<Mutex<WatchLog>>,
) -> WatchEnd {
    use gamegene_platform::watch_win::{run_watch, RawHit};
    let (tx, rx) = std::sync::mpsc::channel::<RawHit>();
    let folding = std::thread::spawn(move || {
        for hit in rx {
            lock(&log).record(hit.rip, hit.thread_id);
        }
    });
    let outcome = run_watch(pid, requests, control, tx);
    // The loop has dropped its sender, so this ends once every hit is in.
    let _ = folding.join();
    match outcome {
        Ok(()) => WatchEnd::Stopped,
        Err(e) => WatchEnd::Failed(e),
    }
}

#[cfg(not(all(target_os = "windows", feature = "watchpoints")))]
fn watch(
    _pid: u32,
    _requests: Vec<WatchRequest>,
    _control: Arc<WatchControl>,
    _log: Arc<Mutex<WatchLog>>,
) -> WatchEnd {
    WatchEnd::Unsupported
}

impl Drop for WatchJob {
    fn drop(&mut self) {
        // A dropped watch must not leave the game attached to a debugger that
        // is about to disappear. Ask the loop to stop and join it.
        self.control.request_stop();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
