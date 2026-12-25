//! Windows backend: the real target platform.
//!
//! Uses the Win32 APIs `OpenProcess` / `ReadProcessMemory` /
//! `WriteProcessMemory` / `VirtualQueryEx` and the ToolHelp snapshot APIs for
//! process and module enumeration.
//!
//! NOTE: this module only compiles on Windows. `tests/selftest.rs` runs it
//! against real processes in the Windows CI job; the dev box cannot.

use super::module_cache::ModuleCache;
use super::ProcessInfo;
use gamegene_core::{MemError, MemoryRegion, MemorySource, ModuleInfo};
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, BOOL, HANDLE};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
    MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Memory::{
    VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_READWRITE,
    PAGE_WRITECOPY,
};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, IsWow64Process, OpenProcess, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

/// Decode a UTF-16 fixed array (NUL-terminated) into a String.
fn wide_to_string(wide: &[u16]) -> String {
    let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

pub fn list_processes() -> Vec<ProcessInfo> {
    let mut out = Vec::new();
    unsafe {
        let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return out;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                out.push(ProcessInfo {
                    pid: entry.th32ProcessID,
                    name: wide_to_string(&entry.szExeFile),
                });
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

/// The process whose window is in front.
///
/// Called every frame, so its name is looked up only when another window or
/// process comes to the front: finding it walks every process there is.
pub fn foreground_process() -> Option<ProcessInfo> {
    static LAST: Mutex<Option<(isize, ProcessInfo)>> = Mutex::new(None);
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let window = hwnd.0 as isize;
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((w, p)) = last.as_ref() {
            if *w == window && p.pid == pid {
                return Some(p.clone());
            }
        }
        let found = list_processes().into_iter().find(|p| p.pid == pid);
        *last = found.clone().map(|p| (window, p));
        found.or(Some(ProcessInfo {
            pid,
            name: String::new(),
        }))
    }
}

pub fn attach(pid: u32) -> Result<Box<dyn MemorySource>, MemError> {
    let full =
        PROCESS_QUERY_INFORMATION | PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_VM_OPERATION;
    // Fall back to read-only if we lack write permission (mirrors the Linux
    // backend); scanning still works, only edits will fail with a clear error
    // later.
    let read_only = PROCESS_QUERY_INFORMATION | PROCESS_VM_READ;
    let handle = unsafe { OpenProcess(full, false, pid) }
        .or_else(|_| unsafe { OpenProcess(read_only, false, pid) })
        .map_err(|e| MemError::Read {
            addr: 0,
            reason: format!("OpenProcess failed: {e}"),
        })?;
    Ok(Box::new(WindowsProcess {
        pid,
        handle,
        kept_modules: ModuleCache::default(),
    }))
}

struct WindowsProcess {
    pid: u32,
    handle: HANDLE,
    kept_modules: ModuleCache,
}

// A process handle is just a kernel object reference; Win32 memory APIs are
// safe to call from any thread with it.
unsafe impl Send for WindowsProcess {}
unsafe impl Sync for WindowsProcess {}

impl Drop for WindowsProcess {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl MemorySource for WindowsProcess {
    fn regions(&self) -> Vec<MemoryRegion> {
        let mut regions = Vec::new();
        let mut addr: usize = 0;
        loop {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            let written = unsafe {
                VirtualQueryEx(
                    self.handle,
                    Some(addr as *const c_void),
                    &mut mbi,
                    std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if written == 0 {
                break; // reached the end of the address space
            }
            let region_size = mbi.RegionSize;
            let protect = mbi.Protect;
            let committed = mbi.State == MEM_COMMIT;
            let guarded = (protect & PAGE_GUARD).0 != 0 || (protect & PAGE_NOACCESS).0 != 0;
            if committed && !guarded {
                regions.push(MemoryRegion {
                    base: mbi.BaseAddress as u64,
                    size: region_size as u64,
                    writable: is_writable(protect.0),
                    executable: is_executable(protect.0),
                });
            }
            // Advance past this region; guard against wraparound at the top.
            let next = (mbi.BaseAddress as usize).checked_add(region_size);
            match next {
                Some(n) if n > addr => addr = n,
                _ => break,
            }
        }
        regions
    }

    fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
        let mut read: usize = 0;
        let res = unsafe {
            ReadProcessMemory(
                self.handle,
                addr as *const c_void,
                buf.as_mut_ptr() as *mut c_void,
                buf.len(),
                Some(&mut read),
            )
        };
        match res {
            Ok(()) => Ok(read),
            // A partial read still returns an error but sets `read`; treat any
            // bytes we got as a short read so scanning skips the bad tail.
            Err(_) if read > 0 => Ok(read),
            Err(e) => Err(MemError::Read {
                addr,
                reason: e.to_string(),
            }),
        }
    }

    fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
        let mut written: usize = 0;
        unsafe {
            WriteProcessMemory(
                self.handle,
                addr as *const c_void,
                data.as_ptr() as *const c_void,
                data.len(),
                Some(&mut written),
            )
        }
        .map_err(|e| MemError::Write {
            addr,
            reason: e.to_string(),
        })?;
        if written != data.len() {
            return Err(MemError::Write {
                addr,
                reason: format!("only {written} of {} bytes written", data.len()),
            });
        }
        Ok(())
    }

    fn module_base(&self, name: &str) -> Option<u64> {
        self.kept_modules.base(
            Instant::now(),
            || self.modules(),
            |m| m.name.eq_ignore_ascii_case(name),
        )
    }

    fn modules(&self) -> Vec<ModuleInfo> {
        let mut out = Vec::new();
        unsafe {
            let Ok(snapshot) =
                CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, self.pid)
            else {
                return out;
            };
            let mut entry = MODULEENTRY32W {
                dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
                ..Default::default()
            };
            if Module32FirstW(snapshot, &mut entry).is_ok() {
                loop {
                    out.push(ModuleInfo {
                        name: wide_to_string(&entry.szModule),
                        base: entry.modBaseAddr as u64,
                        size: entry.modBaseSize as u64,
                        // Same snapshot entry, no extra call: the module
                        // walk already reports where each image lives.
                        path: wide_to_string(&entry.szExePath),
                    });
                    if Module32NextW(snapshot, &mut entry).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snapshot);
        }
        out
    }

    fn is_running(&self) -> bool {
        // What the exit code reads as until there is one.
        const STILL_ACTIVE: u32 = 259;
        let mut code = 0u32;
        match unsafe { GetExitCodeProcess(self.handle, &mut code) } {
            Ok(()) => code == STILL_ACTIVE,
            Err(_) => true,
        }
    }

    fn is_32_bit(&self) -> bool {
        let mut wow64 = BOOL(0);
        unsafe { IsWow64Process(self.handle, &mut wow64) }.is_ok() && wow64.as_bool()
    }
}

/// Whether a page-protection constant permits running what is there.
fn is_executable(protect: u32) -> bool {
    let x =
        PAGE_EXECUTE.0 | PAGE_EXECUTE_READ.0 | PAGE_EXECUTE_READWRITE.0 | PAGE_EXECUTE_WRITECOPY.0;
    protect & x != 0
}

/// Whether a page-protection constant permits writing.
fn is_writable(protect: u32) -> bool {
    let w =
        PAGE_READWRITE.0 | PAGE_WRITECOPY.0 | PAGE_EXECUTE_READWRITE.0 | PAGE_EXECUTE_WRITECOPY.0;
    protect & w != 0
}
