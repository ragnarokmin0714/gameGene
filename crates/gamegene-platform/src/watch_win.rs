//! Windows watchpoint backend: a debugger loop driving hardware breakpoints.
//!
//! The mechanism is Cheat Engine's "find what accesses this address":
//! 1. `DebugActiveProcess` attaches this thread as the target's debugger.
//! 2. For every thread — those already running and any spawned later — the
//!    watched addresses go into DR0–DR3 and DR7 enables them
//!    (`SetThreadContext` with `CONTEXT_DEBUG_REGISTERS`).
//! 3. A hardware data breakpoint raises `EXCEPTION_SINGLE_STEP`; the debug loop
//!    catches it, and the exception's address is the instruction just past the
//!    access. The app folds it into a `WatchLog` by site.
//! 4. On stop, clear the debug registers of every thread, then
//!    `DebugActiveProcessStop`. In that order: the registers belong to the
//!    threads and outlive the debugger, so the next access after a bare detach
//!    raises an exception that nobody is there to handle, and the game dies.
//!
//! The portable half (DR7 assembly, hit aggregation, address formatting) lives
//! in `gamegene_core::watch`. This half is tested on Windows against a real
//! process by `tests/watch_live.rs`, which CI runs.

use std::collections::HashSet;
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gamegene_core::watch::{DebugRegs, WatchControl, WatchRequest};

use windows::core::{Error, Result as WinResult};
use windows::Win32::Foundation::{
    CloseHandle, BOOL, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED, HANDLE, NTSTATUS,
};
use windows::Win32::System::Diagnostics::Debug::{
    ContinueDebugEvent, DebugActiveProcess, DebugActiveProcessStop, DebugSetProcessKillOnExit,
    SetThreadContext, WaitForDebugEvent, CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64,
    CREATE_PROCESS_DEBUG_EVENT, CREATE_THREAD_DEBUG_EVENT, DEBUG_EVENT, EXCEPTION_DEBUG_EVENT,
    EXIT_PROCESS_DEBUG_EVENT, EXIT_THREAD_DEBUG_EVENT, LOAD_DLL_DEBUG_EVENT,
};
use windows::Win32::System::Threading::{
    OpenThread, ResumeThread, SuspendThread, THREAD_SET_CONTEXT, THREAD_SUSPEND_RESUME,
};

/// The codes a hardware breakpoint and an `int3` raise, as they appear in the
/// debug event's exception record.
const EXCEPTION_SINGLE_STEP: u32 = 0x8000_0004;
const EXCEPTION_BREAKPOINT: u32 = 0x8000_0003;

/// How long one wait for a debug event lasts, so the stop flag is honoured even
/// when the target is quiet and raises none.
const WAIT_MS: u32 = 100;

/// After the registers are cleared, how long without an event means that every
/// hit made before then has been collected, and when to give up waiting for it.
const QUIET_MS: u32 = 20;
const QUIET_LIMIT: Duration = Duration::from_secs(1);

/// One accumulated hit, streamed to the app: the instruction address and the
/// thread that hit it. Aggregation into a `WatchLog` happens on the app side so
/// the debug loop stays as short as possible between `ContinueDebugEvent`s.
pub struct RawHit {
    pub rip: u64,
    pub thread_id: u32,
}

/// Run the watch loop until `control` is asked to stop. Blocking — the caller
/// runs it on its own thread and holds the other end of `control` and `hits`.
///
/// Returns `Err` when the target cannot be watched; a clean stop is `Ok(())`.
/// The target is always detached and left running on the way out, including on
/// the error paths, so a failed watch never kills the game.
pub fn run_watch(
    pid: u32,
    requests: Vec<WatchRequest>,
    control: Arc<WatchControl>,
    hits: Sender<RawHit>,
) -> Result<(), String> {
    let attached = unsafe {
        DebugActiveProcess(pid).map_err(|e| format!("DebugActiveProcess failed: {e}"))?;
        // By default the target dies with its debugger, so this has to be in
        // force before anything else happens.
        DebugSetProcessKillOnExit(BOOL(0))
    };

    let mut watch = Watch {
        // The requests never change during a run, so the register values are
        // assembled once, in the tested portable code, for every thread.
        regs: DebugRegs::arm(&requests),
        control: &control,
        hits: &hits,
        armed: HashSet::new(),
        failed: None,
        seen_attach_break: false,
        over: false,
    };
    let result = match attached {
        Ok(()) => watch.run(),
        Err(e) => Err(format!("DebugSetProcessKillOnExit failed: {e}")),
    };
    watch.disarm();
    let detached = unsafe { DebugActiveProcessStop(pid) };
    match detached {
        Err(e) if !watch.over => result.and(Err(format!("DebugActiveProcessStop failed: {e}"))),
        _ => result,
    }
}

struct Watch<'a> {
    regs: DebugRegs,
    control: &'a WatchControl,
    hits: &'a Sender<RawHit>,
    /// Threads whose debug registers are set, and so have to be cleared.
    armed: HashSet<u32>,
    /// Why the last thread could not be armed.
    failed: Option<Error>,
    /// Whether the `int3` that attaching itself causes has been seen.
    seen_attach_break: bool,
    /// The target exited, so there is nothing left to clear or detach from.
    over: bool,
}

impl Watch<'_> {
    fn run(&mut self) -> Result<(), String> {
        while !self.control.is_stopped() && !self.over {
            self.step(WAIT_MS);
            // The threads that already existed are all reported before the
            // attach breakpoint. Without one armed nothing could ever be found,
            // and an empty list would look like "nobody touches this address".
            if let (true, true, Some(e)) =
                (self.seen_attach_break, self.armed.is_empty(), &self.failed)
            {
                return Err(format!("cannot set a hardware breakpoint: {e}"));
            }
        }
        Ok(())
    }

    /// Wait for one debug event, act on it, and let the target go on. Returns
    /// whether there was one.
    fn step(&mut self, wait_ms: u32) -> bool {
        let mut event = DEBUG_EVENT::default();
        if unsafe { WaitForDebugEvent(&mut event, wait_ms) }.is_err() {
            return false;
        }
        let disposition = self.handle(&event);
        // EVERY event must be continued or the target hangs.
        let _ = unsafe { ContinueDebugEvent(event.dwProcessId, event.dwThreadId, disposition) };
        true
    }

    fn handle(&mut self, event: &DEBUG_EVENT) -> NTSTATUS {
        let thread_id = event.dwThreadId;
        match event.dwDebugEventCode {
            CREATE_PROCESS_DEBUG_EVENT => {
                close(unsafe { event.u.CreateProcessInfo.hFile });
                self.arm(thread_id);
            }
            CREATE_THREAD_DEBUG_EVENT => self.arm(thread_id),
            // Ids are reused, so a dead thread must not stay listed.
            EXIT_THREAD_DEBUG_EVENT => {
                self.armed.remove(&thread_id);
            }
            EXIT_PROCESS_DEBUG_EVENT => self.over = true,
            LOAD_DLL_DEBUG_EVENT => close(unsafe { event.u.LoadDll.hFile }),
            EXCEPTION_DEBUG_EVENT => {
                let exception = unsafe { event.u.Exception.ExceptionRecord };
                match exception.ExceptionCode.0 as u32 {
                    EXCEPTION_SINGLE_STEP => {
                        self.control.note_hit();
                        let hit = RawHit {
                            rip: exception.ExceptionAddress as u64,
                            thread_id,
                        };
                        // A dead receiver means the app dropped the watch.
                        if self.hits.send(hit).is_err() {
                            self.control.request_stop();
                        }
                    }
                    // Windows attaches by running an `int3` in the target. It is
                    // ours; the game has no handler for it.
                    EXCEPTION_BREAKPOINT if !self.seen_attach_break => {
                        self.seen_attach_break = true;
                    }
                    // The game's own exception (a first-chance access violation
                    // it handles): pass it back so its handler runs.
                    _ => return DBG_EXCEPTION_NOT_HANDLED,
                }
            }
            _ => {}
        }
        DBG_CONTINUE
    }

    /// Watch from one more thread. A no-op once stopped: a thread starts out
    /// with clear registers.
    fn arm(&mut self, thread_id: u32) {
        if self.control.is_stopped() {
            return;
        }
        match set_debug_registers(thread_id, &self.regs) {
            Ok(()) => {
                self.armed.insert(thread_id);
            }
            Err(e) => self.failed = Some(e),
        }
    }

    /// Clear every thread's debug registers, then take delivery of the hits
    /// made before that. One left over would reach the game after the detach.
    fn disarm(&mut self) {
        // Keeps `arm` from setting the registers of a thread that starts now.
        self.control.request_stop();
        if self.over {
            return;
        }
        for thread_id in std::mem::take(&mut self.armed) {
            // Fails only for a thread that has just exited.
            let _ = set_debug_registers(thread_id, &DebugRegs::default());
        }
        let limit = Instant::now() + QUIET_LIMIT;
        while self.step(QUIET_MS) && !self.over && Instant::now() < limit {}
    }
}

/// Close the image file handle that comes with a debug event. Attaching reports
/// every loaded module, so leaving them open leaks hundreds per watch.
fn close(file: HANDLE) {
    if !file.is_invalid() {
        let _ = unsafe { CloseHandle(file) };
    }
}

/// `SetThreadContext` refuses a context that is not 16-byte aligned, and the
/// bindings do not declare that it has to be.
#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

/// Set one thread's DR0–DR3 and DR7, and nothing else of its state.
fn set_debug_registers(thread_id: u32, regs: &DebugRegs) -> WinResult<()> {
    let mut context = AlignedContext(CONTEXT {
        ContextFlags: CONTEXT_DEBUG_REGISTERS_AMD64,
        ..Default::default()
    });
    let ctx = &mut context.0;
    [ctx.Dr0, ctx.Dr1, ctx.Dr2, ctx.Dr3] = regs.dr;
    ctx.Dr7 = regs.dr7;

    unsafe {
        let thread = OpenThread(THREAD_SET_CONTEXT | THREAD_SUSPEND_RESUME, false, thread_id)?;
        // Setting the context of a running thread is undefined.
        let result = if SuspendThread(thread) == u32::MAX {
            Err(Error::from_win32())
        } else {
            let result = SetThreadContext(thread, &context.0);
            ResumeThread(thread);
            result
        };
        let _ = CloseHandle(thread);
        result
    }
}
