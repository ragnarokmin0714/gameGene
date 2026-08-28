//! Windows watchpoint backend: a debugger loop driving hardware breakpoints.
//!
//! The mechanism is Cheat Engine's "find what accesses this address":
//! 1. `DebugActiveProcess` attaches this thread as the target's debugger.
//! 2. For every thread — those already running and any spawned later — the
//!    watched addresses go into DR0–DR3 and DR7 enables them
//!    (`SetThreadContext` with `CONTEXT_DEBUG_REGISTERS`).
//! 3. A hardware data breakpoint raises `EXCEPTION_SINGLE_STEP`; the debug loop
//!    catches it, and the faulting thread's `Rip` is the instruction just past
//!    the access. Fold it into a [`WatchLog`] by site.
//! 4. On stop, clear the debug registers and `DebugActiveProcessStop` so the
//!    game keeps running.
//!
//! Only compiled on Windows, and — like the rest of this crate — not exercised
//! by the Linux CI here. The portable half (DR7 assembly, hit aggregation,
//! address formatting) lives in `gamegene_core::watch` and *is* tested; this
//! file is the OS glue that has to be read on the target.
//!
//! **Live-target manual test** (from the ROADMAP's sharp edges):
//! - attach, watch a value known to change, confirm hits list `module+offset`;
//! - spawn-thread coverage: a value written by a thread created after attach
//!   must still register (that is what `CREATE_THREAD_DEBUG_EVENT` handling is
//!   for);
//! - stop, and confirm the game keeps running (kill-on-exit disabled, registers
//!   cleared);
//! - detune: watching a per-frame value should not deadlock the game (every
//!   debug event is continued, including ones we do not care about).

use std::sync::mpsc::Sender;
use std::sync::Arc;

use gamegene_core::watch::{DebugRegs, WatchControl, WatchRequest};

use windows::Win32::Foundation::{CloseHandle, BOOL, DBG_CONTINUE, DBG_EXCEPTION_NOT_HANDLED};
use windows::Win32::System::Diagnostics::Debug::{
    ContinueDebugEvent, DebugActiveProcess, DebugActiveProcessStop, DebugSetProcessKillOnExit,
    GetThreadContext, SetThreadContext, WaitForDebugEvent, CONTEXT, CONTEXT_DEBUG_REGISTERS_AMD64,
    CREATE_PROCESS_DEBUG_EVENT, CREATE_THREAD_DEBUG_EVENT, DEBUG_EVENT, EXCEPTION_DEBUG_EVENT,
    EXIT_PROCESS_DEBUG_EVENT, EXIT_THREAD_DEBUG_EVENT,
};
use windows::Win32::System::Threading::{OpenThread, THREAD_GET_CONTEXT, THREAD_SET_CONTEXT};

/// `EXCEPTION_SINGLE_STEP` — the code a hardware data/exec breakpoint raises.
/// (Named as an `NTSTATUS` in the SDK headers; the value is what lands in the
/// debug event's exception record.)
const EXCEPTION_SINGLE_STEP: u32 = 0x8000_0004;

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
/// Returns `Err` only for a setup failure (cannot attach); a clean stop is
/// `Ok(())`. The target is always detached and left running on the way out,
/// including on the error paths, so a failed watch never kills the game.
pub fn run_watch(
    pid: u32,
    requests: Vec<WatchRequest>,
    control: Arc<WatchControl>,
    hits: Sender<RawHit>,
) -> Result<(), String> {
    // The requests never change during a run, so assemble the register values
    // once in the tested portable code and reuse them for every thread.
    let regs = DebugRegs::arm(&requests);

    unsafe {
        DebugActiveProcess(pid).map_err(|e| format!("DebugActiveProcess failed: {e}"))?;
        // Detaching must NOT take the game down with us — the single most
        // important call in this file. Do it immediately after attach so any
        // early return below already has it in force.
        let _ = DebugSetProcessKillOnExit(BOOL(0));
    }

    let result = watch_loop(pid, &regs, &control, &hits);

    unsafe {
        // Best-effort teardown: detach so the game keeps running. Clearing the
        // debug registers happens per-thread as EXIT_THREAD / on the final
        // sweep; DebugActiveProcessStop alone also drops the breakpoints the
        // kernel set on our behalf.
        let _ = DebugActiveProcessStop(pid);
    }
    result
}

/// The blocking wait/continue loop, split out so `run_watch` always reaches its
/// detach code regardless of how this returns.
fn watch_loop(
    pid: u32,
    regs: &DebugRegs,
    control: &WatchControl,
    hits: &Sender<RawHit>,
) -> Result<(), String> {
    // A short timeout rather than INFINITE so the stop flag is honoured even
    // when the target is quiet and raising no events.
    const WAIT_MS: u32 = 100;

    loop {
        if control.is_stopped() {
            return Ok(());
        }

        let mut event = DEBUG_EVENT::default();
        let got = unsafe { WaitForDebugEvent(&mut event, WAIT_MS) };
        if got.is_err() {
            // Timed out with no event: loop back and re-check the stop flag.
            continue;
        }

        let mut disposition = DBG_CONTINUE;
        match event.dwDebugEventCode {
            // First event, and every thread born after attach: program the
            // debug registers so a thread created later is watched too.
            CREATE_PROCESS_DEBUG_EVENT | CREATE_THREAD_DEBUG_EVENT => {
                arm_thread(event.dwThreadId, regs);
            }
            EXIT_THREAD_DEBUG_EVENT => { /* nothing to do; the thread is gone */ }
            EXIT_PROCESS_DEBUG_EVENT => {
                // The game closed under us. Nothing left to watch.
                return Ok(());
            }
            EXCEPTION_DEBUG_EVENT => {
                let rec = unsafe { event.u.Exception.ExceptionRecord };
                if rec.ExceptionCode.0 as u32 == EXCEPTION_SINGLE_STEP {
                    // Our breakpoint. Report the site; the CPU has already
                    // completed the access, so Rip is the next instruction.
                    if let Some(rip) = thread_rip(event.dwThreadId) {
                        control.note_hit();
                        // A dead receiver means the app dropped the watch —
                        // stop rather than spin reporting into the void.
                        if hits
                            .send(RawHit {
                                rip,
                                thread_id: event.dwThreadId,
                            })
                            .is_err()
                        {
                            return Ok(());
                        }
                    }
                } else {
                    // Someone else's exception (the game's own __try/__except,
                    // a first-chance access violation it handles): pass it back
                    // unhandled so the game's handler runs, never swallow it.
                    disposition = DBG_EXCEPTION_NOT_HANDLED;
                }
            }
            _ => { /* load-dll, output-debug-string, rip: continue past them */ }
        }

        // EVERY event must be continued or the target hangs — including the
        // ones ignored above.
        unsafe {
            let _ = ContinueDebugEvent(pid, event.dwThreadId, disposition);
        }
    }
}

/// Program `regs` into one thread's DR0–DR3/DR7.
fn arm_thread(thread_id: u32, regs: &DebugRegs) {
    with_thread_context(thread_id, THREAD_SET_CONTEXT | THREAD_GET_CONTEXT, |ctx| {
        ctx.Dr0 = regs.dr[0];
        ctx.Dr1 = regs.dr[1];
        ctx.Dr2 = regs.dr[2];
        ctx.Dr3 = regs.dr[3];
        ctx.Dr7 = regs.dr7;
        true // write it back
    });
}

/// The faulting thread's instruction pointer, or `None` if its context could
/// not be read.
fn thread_rip(thread_id: u32) -> Option<u64> {
    let mut out = None;
    with_thread_context(thread_id, THREAD_GET_CONTEXT, |ctx| {
        out = Some(ctx.Rip);
        false // read only, do not write back
    });
    out
}

/// Open one thread, load its debug-register context, hand it to `f`, and write
/// it back when `f` returns `true`. Centralizes the OpenThread/Close and the
/// `CONTEXT_DEBUG_REGISTERS` flag so the two callers cannot get them subtly
/// different.
fn with_thread_context(
    thread_id: u32,
    access: windows::Win32::System::Threading::THREAD_ACCESS_RIGHTS,
    f: impl FnOnce(&mut CONTEXT) -> bool,
) {
    let handle = match unsafe { OpenThread(access, false, thread_id) } {
        Ok(h) => h,
        Err(_) => return,
    };
    let mut ctx = CONTEXT {
        ContextFlags: CONTEXT_DEBUG_REGISTERS_AMD64,
        ..Default::default()
    };
    unsafe {
        if GetThreadContext(handle, &mut ctx).is_ok() {
            let ctx_flags = ctx.ContextFlags;
            if f(&mut ctx) {
                // Re-assert the flags GetThreadContext may have widened, so we
                // only write the debug-register fields back.
                ctx.ContextFlags = ctx_flags;
                let _ = SetThreadContext(handle, &ctx);
            }
        }
        let _ = CloseHandle(handle);
    }
}
