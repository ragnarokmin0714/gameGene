//! The real backend against real processes: this one, and a second one started
//! for the purpose.
//!
//! This is the closest thing to "attach to a running game and edit it" that CI
//! can run, and the only place the Windows backend is run at all before a
//! release: everything else tests against `MockMemory`.
#![cfg(any(target_os = "linux", target_os = "windows"))]

use gamegene_core::scan::{Compare, ScanSession};
use gamegene_core::value::{ScanValue, ValueType};
use gamegene_core::{read_prefix, MemoryRegion, MemorySource};
use gamegene_platform::{attach, list_processes};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn this_process() -> Box<dyn MemorySource> {
    attach(std::process::id()).expect("attach to self")
}

fn region_of(regions: &[MemoryRegion], addr: u64) -> MemoryRegion {
    *(regions.iter())
        .find(|r| r.base <= addr && addr < r.base + r.size)
        .unwrap_or_else(|| panic!("{addr:#x} is in no region"))
}

/// Constant data of the executable, which nothing can write to.
static CONSTANT: [u8; 32] = *b"a constant GameGene looks up!...";

#[test]
fn scans_and_edits_own_process_memory() {
    // A distinctive value unlikely to occur by accident, forced onto the heap.
    let sentinel: i64 = 0x1234_5678_9ABC_DEF0u64 as i64;
    let boxed = Box::new(sentinel);
    let addr = &*boxed as *const i64 as u64;

    let src = this_process();

    let session = ScanSession::first_scan(
        &*src,
        ValueType::I64,
        Compare::Exact(ScanValue::I64(sentinel)),
    )
    .expect("first scan");

    assert!(
        session.matches().iter().any(|m| m.address == addr),
        "planted value at {addr:#x} not found among {} matches",
        session.len()
    );

    // Edit it through the backend; our own boxed variable must observe it.
    src.write(addr, &999i64.to_le_bytes())
        .expect("write to own memory");
    let now = unsafe { std::ptr::read_volatile(&*boxed) };
    assert_eq!(now, 999, "write via backend did not take effect");
}

/// Scans leave out what cannot be written, and code signatures look only at
/// what can be run. A wrong flag there finds nothing, without an error.
#[test]
fn regions_say_what_can_be_written_and_what_can_be_run() {
    let boxed = Box::new(0u64);
    let code = regions_say_what_can_be_written_and_what_can_be_run as fn() as usize as u64;
    let regions = this_process().regions();

    let heap = region_of(&regions, &*boxed as *const u64 as u64);
    assert!(heap.writable && !heap.executable, "{heap:?}");
    let code = region_of(&regions, code);
    assert!(code.executable && !code.writable, "{code:?}");
    let constant = region_of(&regions, CONSTANT.as_ptr() as u64);
    assert!(!constant.writable, "{constant:?}");
}

/// A read across the end of what is mapped fails as a whole on Windows and
/// comes back short on Linux; `read_prefix` has to make the same of both.
#[test]
fn a_read_across_the_end_of_a_region_gives_what_is_there() {
    let src = this_process();
    let regions = src.regions();
    // From the executable's constants up to the first gap.
    let mut end = CONSTANT.as_ptr() as u64;
    while let Some(r) = (regions.iter()).find(|r| r.base <= end && end < r.base + r.size) {
        end = r.base + r.size;
    }
    let mut buf = [0u8; 300];
    assert_eq!(read_prefix(&*src, end - 100, &mut buf), 100, "at {end:#x}");
    assert_eq!(read_prefix(&*src, end, &mut buf), 0);
    assert!(src.read(end, &mut buf).map_or(true, |n| n == 0));
    assert!(src.write(end, &[0]).is_err());
}

/// Saved addresses are kept as an offset into a module, so the module has to be
/// found by name and lie where its code and data are.
#[test]
fn the_executable_is_among_the_modules() {
    let src = this_process();
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_name().unwrap().to_str().unwrap();
    let modules = src.modules();
    let module = (modules.iter().find(|m| m.name == name))
        .unwrap_or_else(|| panic!("no {name} in {modules:?}"));

    assert!(module.contains(CONSTANT.as_ptr() as u64), "{module:?}");
    assert_eq!(src.module_base(name), Some(module.base));
    assert_eq!(src.module_base("no such module.dll"), None);
    let path = std::path::Path::new(&module.path);
    assert_eq!(path.file_name(), exe.file_name());
    // The names of Windows files mean the same in any case.
    if cfg!(windows) {
        assert_eq!(src.module_base(&name.to_uppercase()), Some(module.base));
    }
}

const CHILD: &str = "GAMEGENE_SELFTEST_CHILD";
static VALUE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(4321);

/// Not a test: what `another_process_…` starts and attaches to. It says where
/// its value is, answers each line it is sent with what the value is by then,
/// and ends when its input does.
#[test]
#[ignore = "the second process of another test"]
fn child() {
    if std::env::var_os(CHILD).is_none() {
        return;
    }
    // Straight to the stream: the test harness holds back what `println!` says.
    let say = |text: String| {
        let mut out = std::io::stdout();
        writeln!(out, "\n@{text}")
            .and_then(|()| out.flush())
            .unwrap();
    };
    say(format!("{}", VALUE.as_ptr() as u64));
    for _ in std::io::stdin().lock().lines() {
        say(format!(
            "{}",
            VALUE.load(std::sync::atomic::Ordering::SeqCst)
        ));
    }
}

#[test]
fn another_process_can_be_listed_read_written_and_seen_to_end() {
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(&exe)
        .args(["--exact", "child", "--ignored", "--nocapture"])
        .env(CHILD, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut orders = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut answer = || loop {
        let line = lines.next().expect("the child ended early").unwrap();
        if let Some(text) = line.strip_prefix('@') {
            break text.to_owned();
        }
    };
    let addr: u64 = answer().parse().unwrap();

    let listed = list_processes();
    let entry = (listed.iter().find(|p| p.pid == child.id())).expect("not listed");
    // Linux cuts the names it keeps for processes to 15 bytes.
    let name = exe.file_name().unwrap().to_str().unwrap();
    assert!(!entry.name.is_empty() && name.starts_with(&entry.name));

    let src = attach(child.id()).expect("attach to the child");
    assert!(src.is_running());
    assert!(!src.is_32_bit());
    let mut buf = [0u8; 4];
    assert_eq!(src.read(addr, &mut buf).unwrap(), 4);
    assert_eq!(i32::from_le_bytes(buf), 4321);
    src.write(addr, &77i32.to_le_bytes()).unwrap();
    writeln!(orders, "value").unwrap();
    assert_eq!(answer(), "77");

    drop(orders);
    child.wait().unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    while src.is_running() {
        assert!(Instant::now() < end, "an ended process counts as running");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_process_that_does_not_exist_is_refused() {
    assert!(attach(0xFFFF_FFF0).is_err());
}
