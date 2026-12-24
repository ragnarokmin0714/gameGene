//! Linux backend using `/proc/<pid>/maps` and `/proc/<pid>/mem`.
//!
//! Reading another process requires the same uid (and a permissive
//! `ptrace_scope`) or `CAP_SYS_PTRACE`; writing has the same constraints. This
//! backend exists mainly so the whole engine can be tested against a real OS on
//! a Linux dev box — the shipping target is Windows.

use super::module_cache::ModuleCache;
use super::ProcessInfo;
use gamegene_core::{MemError, MemoryRegion, MemorySource, ModuleInfo};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Instant;

pub fn list_processes() -> Vec<ProcessInfo> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
            continue;
        };
        let comm = fs::read_to_string(format!("/proc/{pid}/comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        if !comm.is_empty() {
            out.push(ProcessInfo { pid, name: comm });
        }
    }
    out.sort_by_key(|p| p.name.to_lowercase());
    out
}

pub fn attach(pid: u32) -> Result<Box<dyn MemorySource>, MemError> {
    LinuxProcess::open(pid).map(|p| Box::new(p) as Box<dyn MemorySource>)
}

struct LinuxProcess {
    pid: u32,
    mem: fs::File,
    kept_modules: ModuleCache,
}

impl LinuxProcess {
    fn open(pid: u32) -> Result<Self, MemError> {
        let mem = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(format!("/proc/{pid}/mem"))
            // Fall back to read-only if we lack write permission; scanning
            // still works, only edits will fail with a clear error later.
            .or_else(|_| fs::File::open(format!("/proc/{pid}/mem")))?;
        Ok(LinuxProcess {
            pid,
            mem,
            kept_modules: ModuleCache::default(),
        })
    }
}

impl MemorySource for LinuxProcess {
    fn regions(&self) -> Vec<MemoryRegion> {
        let Ok(maps) = fs::read_to_string(format!("/proc/{}/maps", self.pid)) else {
            return Vec::new();
        };
        maps.lines().filter_map(parse_maps_line).collect()
    }

    fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
        self.mem.read_at(buf, addr).map_err(|e| MemError::Read {
            addr,
            reason: e.to_string(),
        })
    }

    fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
        self.mem
            .write_all_at(data, addr)
            .map_err(|e| MemError::Write {
                addr,
                reason: e.to_string(),
            })
    }

    fn module_base(&self, name: &str) -> Option<u64> {
        self.kept_modules
            .base(Instant::now(), || self.modules(), |m| m.name == name)
    }

    fn modules(&self) -> Vec<ModuleInfo> {
        let Ok(maps) = fs::read_to_string(format!("/proc/{}/maps", self.pid)) else {
            return Vec::new();
        };
        // A module spans several mappings; group file-backed ones by path and
        // take the min start / max end as the image bounds.
        let mut by_path: HashMap<String, (u64, u64)> = HashMap::new();
        for line in maps.lines() {
            let range = line.split_whitespace().next().unwrap_or("");
            let path = maps_path(line);
            if !path.starts_with('/') {
                continue; // only real file-backed images
            }
            let Some((s, e)) = range.split_once('-') else {
                continue;
            };
            let (Ok(start), Ok(end)) = (u64::from_str_radix(s, 16), u64::from_str_radix(e, 16))
            else {
                continue;
            };
            let entry = by_path.entry(path.to_string()).or_insert((start, end));
            entry.0 = entry.0.min(start);
            entry.1 = entry.1.max(end);
        }
        let mut modules: Vec<_> = by_path
            .into_iter()
            .map(|(path, (base, end))| ModuleInfo {
                name: Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&path)
                    .to_string(),
                base,
                size: end - base,
                path,
            })
            .collect();
        // Two files can share a name; the lower one is the answer every time.
        modules.sort_by_key(|m: &ModuleInfo| m.base);
        modules
    }

    fn is_running(&self) -> bool {
        match fs::read_to_string(format!("/proc/{}/stat", self.pid)) {
            Ok(stat) => !has_ended(&stat),
            Err(e) => e.kind() != std::io::ErrorKind::NotFound,
        }
    }

    fn is_32_bit(&self) -> bool {
        let mut head = [0u8; 5];
        // The fifth byte of an ELF file is its class; 1 is 32-bit.
        fs::File::open(format!("/proc/{}/exe", self.pid))
            .and_then(|f| f.read_exact_at(&mut head, 0))
            .is_ok_and(|()| head.starts_with(b"\x7FELF") && head[4] == 1)
    }
}

/// Whether a `/proc/<pid>/stat` line is of a process that has ended and only
/// waits for its parent to notice. The state follows the name, which is in
/// brackets and can hold brackets and spaces of its own.
fn has_ended(stat: &str) -> bool {
    let state = stat.rsplit_once(')').map(|(_, rest)| rest.trim_start());
    state.is_some_and(|s| s.starts_with(['Z', 'X']))
}

/// Pathname column of a maps line. Fields 1–5 are single-space separated; the
/// pathname is everything after them, left-padded with spaces and possibly
/// containing spaces itself, so split at most six times instead of on every
/// whitespace run.
fn maps_path(line: &str) -> &str {
    line.splitn(6, ' ').nth(5).unwrap_or("").trim_start()
}

/// Parse one `/proc/<pid>/maps` line into a readable region, or `None` to skip.
fn parse_maps_line(line: &str) -> Option<MemoryRegion> {
    let mut parts = line.split_whitespace();
    let range = parts.next()?;
    let perms = parts.next()?;
    if !perms.starts_with('r') {
        return None; // unreadable mapping — nothing to scan
    }
    let (start, end) = range.split_once('-')?;
    let base = u64::from_str_radix(start, 16).ok()?;
    let end = u64::from_str_radix(end, 16).ok()?;
    Some(MemoryRegion {
        base,
        size: end.saturating_sub(base),
        writable: perms.as_bytes().get(1) == Some(&b'w'),
        executable: perms.as_bytes().get(2) == Some(&b'x'),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/proc/<pid>/maps` is the one place this crate parses text, and it is the
    /// crate where every `unsafe` lives — the parsing half at least can be held
    /// to the same standard as core.
    #[test]
    fn readable_mappings_are_parsed_with_their_permissions() {
        let r = parse_maps_line("7f0000000000-7f0000001000 r--p 00000000 00:00 0").unwrap();
        assert_eq!(r.base, 0x7f0000000000);
        assert_eq!(r.size, 0x1000);
        assert!(!r.writable);

        let w = parse_maps_line("400000-401000 rw-p 00000000 08:01 123 /usr/bin/game").unwrap();
        assert!(w.writable && !w.executable);
        assert_eq!(w.size, 0x1000);

        let x = parse_maps_line("401000-402000 r-xp 00001000 08:01 123 /usr/bin/game").unwrap();
        assert!(x.executable && !x.writable);
    }

    #[test]
    fn an_ended_process_is_told_from_one_with_an_odd_name() {
        assert!(!has_ended("12 (game) S 1 12 12 0"));
        assert!(!has_ended("12 (a) Z (b) R 1 12 12 0"));
        assert!(has_ended("12 (game) Z 1 12 12 0"));
        assert!(!has_ended(""));
    }

    #[test]
    fn unreadable_and_malformed_lines_are_skipped() {
        // No read permission: nothing to scan there.
        assert!(parse_maps_line("400000-401000 ---p 00000000 00:00 0").is_none());
        assert!(parse_maps_line("400000-401000 -w-p 00000000 00:00 0").is_none());
        // Truncated or nonsense lines must not panic.
        assert!(parse_maps_line("").is_none());
        assert!(parse_maps_line("400000-401000").is_none());
        assert!(parse_maps_line("not-an-address r--p").is_none());
        assert!(parse_maps_line("400000 r--p 0 0 0").is_none());
    }

    /// An end below the start would otherwise underflow into an enormous size
    /// and send the scanner reading gigabytes that are not there.
    #[test]
    fn a_backwards_range_yields_no_size() {
        let r = parse_maps_line("401000-400000 r--p 00000000 00:00 0").unwrap();
        assert_eq!(r.size, 0, "saturating, not wrapped");
    }

    #[test]
    fn the_path_column_survives_spaces_in_the_name() {
        let line = "400000-401000 r--p 00000000 08:01 99 /home/u/My Game/game.exe";
        assert_eq!(maps_path(line), "/home/u/My Game/game.exe");
        // Anonymous mappings have no path.
        assert_eq!(maps_path("400000-401000 rw-p 00000000 00:00 0"), "");
    }
}
