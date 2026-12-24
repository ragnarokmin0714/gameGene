//! A watchpoint running on a background thread.
//!
//! The debug loop blocks — `WaitForDebugEvent` owns its thread for the whole
//! life of the watch — so it cannot run on the UI thread the way a quick scan
//! could. Unlike a [`Job`](super::job::Job) it has no one result: the worker holds the
//! platform loop, the UI drains hits from a channel each frame and folds them
//! into a [`WatchLog`], and a shared [`WatchControl`] is the stop button.
//!
//! Only the Windows backend actually runs a loop; on every other target the
//! job constructs but reports itself unsupported, so the panel can render and
//! explain rather than being compiled out.

use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;

use super::job::Crashed;
use gamegene_core::watch::{WatchControl, WatchLog, WatchRequest};

/// A live watch: the worker thread, the stop flag, and the drained log.
pub struct WatchJob {
    control: Arc<WatchControl>,
    rx: Receiver<HitMsg>,
    log: WatchLog,
    handle: Option<JoinHandle<()>>,
    /// Set when the worker exits — cleanly, or because the backend cannot run
    /// here. `Some` carries the reason to show; `None` means still running.
    finished: Option<Result<String, Crashed>>,
}

/// What the worker streams back: a hit, or its terminal state.
enum HitMsg {
    // Only the Windows backend constructs this; off it, the worker sends a
    // single `Done("unsupported")` and no hits ever flow.
    #[cfg_attr(
        not(all(target_os = "windows", feature = "watchpoints")),
        allow(dead_code)
    )]
    Hit { rip: u64, thread_id: u32 },
    /// The loop ended. Empty string = clean stop; otherwise the error to show.
    Done(String),
}

impl WatchJob {
    /// Attach to `pid` and begin watching `requests`. Returns a job whether or
    /// not the platform can actually watch — a build without the backend
    /// reports "unsupported" through the same surface rather than vanishing.
    pub fn start(pid: u32, requests: Vec<WatchRequest>) -> WatchJob {
        let control = Arc::new(WatchControl::new());
        let (tx, rx) = channel();
        let c = control.clone();

        let handle = std::thread::spawn(move || {
            #[cfg(all(target_os = "windows", feature = "watchpoints"))]
            {
                use gamegene_platform::watch_win::{run_watch, RawHit};
                let (raw_tx, raw_rx) = channel::<RawHit>();
                // The platform loop streams raw hits on its own channel; a tiny
                // relay forwards them as `HitMsg` so this thread owns the loop
                // and the app never sees two channel types.
                let relay = tx.clone();
                let relay_thread = std::thread::spawn(move || {
                    while let Ok(hit) = raw_rx.recv() {
                        if relay
                            .send(HitMsg::Hit {
                                rip: hit.rip,
                                thread_id: hit.thread_id,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                });
                let outcome = run_watch(pid, requests, c, raw_tx);
                // Dropping the platform sender ends the relay's recv loop.
                let _ = relay_thread.join();
                let msg = match outcome {
                    Ok(()) => String::new(),
                    Err(e) => e,
                };
                let _ = tx.send(HitMsg::Done(msg));
            }
            #[cfg(not(all(target_os = "windows", feature = "watchpoints")))]
            {
                // Nothing to watch on this build; report it and exit. The
                // bindings are still referenced so the signature does not rot.
                let _ = (&c, &requests, pid);
                let _ = tx.send(HitMsg::Done(
                    "watchpoints need the Windows build with the `watchpoints` feature".to_string(),
                ));
            }
        });

        WatchJob {
            control,
            rx,
            log: WatchLog::new(),
            handle: Some(handle),
            finished: None,
        }
    }

    /// Drain everything the worker has sent since last frame into the log.
    /// Call once per frame before reading [`log`](Self::log).
    pub fn pump(&mut self) {
        while self.finished.is_none() {
            match self.rx.try_recv() {
                Ok(HitMsg::Hit { rip, thread_id }) => self.log.record(rip, thread_id),
                Ok(HitMsg::Done(reason)) => self.finished = Some(Ok(reason)),
                Err(TryRecvError::Disconnected) => self.finished = Some(Err(Crashed)),
                Err(TryRecvError::Empty) => return,
            }
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }

    /// The folded hits so far.
    pub fn log(&self) -> &WatchLog {
        &self.log
    }

    /// Total accesses seen, including those not yet folded — a live counter
    /// even while the log is being drained.
    pub fn seen(&self) -> u64 {
        self.control.seen()
    }

    /// Ask the debug loop to detach. It keeps running until it notices, so the
    /// job must still be pumped until [`is_finished`](Self::is_finished).
    pub fn request_stop(&self) {
        self.control.request_stop();
    }

    /// Whether the worker has ended (cleanly or unsupported).
    pub fn is_finished(&self) -> bool {
        self.finished.is_some()
    }

    /// The terminal reason once finished: empty for a clean stop, otherwise the
    /// message to show. `None` while still running.
    pub fn outcome(&self) -> Option<Result<&str, Crashed>> {
        self.finished
            .as_ref()
            .map(|end| end.as_deref().map_err(|crashed| *crashed))
    }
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
