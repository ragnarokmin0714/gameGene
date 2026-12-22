//! Watch aggregation and code-address formatting — the half of watchpoints
//! that can be tested without a live Windows target.

use gamegene_core::watch::{
    describe_code_address, DebugRegs, WatchControl, WatchKind, WatchLog, WatchRequest, WatchWidth,
    MAX_WATCHPOINTS,
};
use gamegene_core::ModuleInfo;

fn module(name: &str, base: u64, size: u64) -> ModuleInfo {
    ModuleInfo {
        path: String::new(),
        name: name.to_string(),
        base,
        size,
    }
}

/// A hot address is hit thousands of times by a few instructions, so the log
/// folds by site and keeps the busiest first — that top row is the answer the
/// user came for.
#[test]
fn hits_fold_by_instruction_and_sort_by_frequency() {
    let mut log = WatchLog::new();
    assert!(log.is_empty());

    log.record(0x1000, 7);
    log.record(0x2000, 7);
    log.record(0x2000, 7);
    log.record(0x2000, 9);
    log.record(0x1000, 7);
    log.record(0x3000, 4);

    let hits = log.hits();
    assert_eq!(hits.len(), 3, "one row per distinct instruction");
    assert_eq!(log.total(), 6, "every access counted, repeats included");

    assert_eq!(hits[0].rip, 0x2000);
    assert_eq!(hits[0].hits, 3);
    // The most recent thread, not the first one seen: a site that migrates
    // between threads should not report a stale sighting.
    assert_eq!(hits[0].thread_id, 9);
    assert_eq!(hits[1].rip, 0x1000);
    assert_eq!(hits[1].hits, 2);
    assert_eq!(hits[2].hits, 1);

    log.clear();
    assert!(log.is_empty());
    assert_eq!(log.total(), 0);
}

/// Equal counts must not reorder under the user's cursor while the game runs.
#[test]
fn equal_counts_keep_a_stable_order() {
    let mut log = WatchLog::new();
    for rip in [0xa000_u64, 0xb000, 0xc000] {
        log.record(rip, 1);
    }
    let order: Vec<u64> = log.hits().iter().map(|h| h.rip).collect();
    for _ in 0..20 {
        let now: Vec<u64> = log.hits().iter().map(|h| h.rip).collect();
        assert_eq!(now, order, "rows shuffled without any new hit");
    }

    // A new hit promotes exactly one row and leaves the tie below it intact.
    log.record(0xc000, 1);
    let after: Vec<u64> = log.hits().iter().map(|h| h.rip).collect();
    assert_eq!(after, vec![0xc000, 0xa000, 0xb000]);
}

/// `module+offset` is the part worth writing down; ASLR makes the raw address
/// worthless across restarts.
#[test]
fn code_addresses_render_against_the_module_that_holds_them() {
    let modules = vec![
        module("game.exe", 0x0040_0000, 0x10_0000),
        module("GameAssembly.dll", 0x7fff_0000_0000, 0x80_0000),
    ];

    assert_eq!(
        describe_code_address(0x0040_1234, &modules),
        "game.exe+1234"
    );
    assert_eq!(
        describe_code_address(0x7fff_0000_0000, &modules),
        "GameAssembly.dll+0"
    );
    // JIT-compiled Mono code belongs to no module and stays a bare address.
    assert_eq!(
        describe_code_address(0x1bad_c0de, &modules),
        "000000001badc0de"
    );
    // The byte one past a module's image is outside it.
    assert_eq!(
        describe_code_address(0x0050_0000, &modules),
        "0000000000500000"
    );
}

/// A misaligned data breakpoint is silently ignored by the CPU — it would look
/// armed and never fire. Refusing it up front is the only honest option.
#[test]
fn a_watch_must_be_aligned_to_its_width() {
    let armable = |addr, width| {
        WatchRequest {
            addr,
            width,
            kind: WatchKind::Write,
        }
        .is_armable()
    };

    assert!(armable(0x1000, WatchWidth::B4));
    assert!(!armable(0x1002, WatchWidth::B4));
    assert!(armable(0x1002, WatchWidth::B2));
    assert!(!armable(0x1004, WatchWidth::B8));
    assert!(armable(0x1008, WatchWidth::B8));
    // Every address is 1-byte aligned.
    assert!(armable(0x1003, WatchWidth::B1));
}

#[test]
fn width_covers_the_value_being_watched() {
    assert_eq!(WatchWidth::covering(1), Some(WatchWidth::B1));
    assert_eq!(WatchWidth::covering(3), Some(WatchWidth::B4));
    assert_eq!(WatchWidth::covering(8), Some(WatchWidth::B8));
    // Wider than any debug register can cover.
    assert_eq!(WatchWidth::covering(16), None);
}

#[test]
fn the_control_flag_is_the_only_way_out() {
    let control = WatchControl::new();
    assert!(!control.is_stopped());
    assert_eq!(control.seen(), 0);

    control.note_hit();
    control.note_hit();
    assert_eq!(control.seen(), 2);

    control.request_stop();
    assert!(control.is_stopped());
}

/// Four is the hardware ceiling (DR0–DR3), not a product decision.
#[test]
fn the_watch_ceiling_is_four() {
    assert_eq!(MAX_WATCHPOINTS, 4);
}

fn write4(addr: u64) -> WatchRequest {
    WatchRequest {
        addr,
        width: WatchWidth::B4,
        kind: WatchKind::Write,
    }
}

/// One 4-byte write watch: DR0 holds the address, and DR7 carries local-enable
/// bit 0 plus the write (01) and 4-byte (11) codes in slot 0's field.
#[test]
fn one_write_watch_assembles_the_expected_dr7() {
    let regs = DebugRegs::arm(&[write4(0x0040_1000)]);
    assert_eq!(regs.dr[0], 0x0040_1000);
    assert_eq!(regs.armed_slots(), 1);

    // bit 0: local enable slot 0.
    assert_eq!(regs.dr7 & 0b1, 0b1, "slot 0 not locally enabled");
    // bits 16..20: rw=01 (write), len=11 (4 bytes).
    let field = (regs.dr7 >> 16) & 0xf;
    assert_eq!(field, 0b11_01, "slot 0 rw/len field wrong");
    // No other slot touched.
    assert_eq!(regs.dr[1..], [0, 0, 0]);
}

/// The four widths map to the hardware's out-of-order length codes; the 8-byte
/// code (0b10) sitting between 2 and 4 is the trap this pins.
#[test]
fn width_length_codes_follow_the_hardware_quirk() {
    let code = |w| {
        let regs = DebugRegs::arm(&[WatchRequest {
            addr: 0x2000,
            width: w,
            kind: WatchKind::Write,
        }]);
        (regs.dr7 >> 18) & 0b11 // slot 0 length field
    };
    assert_eq!(code(WatchWidth::B1), 0b00);
    assert_eq!(code(WatchWidth::B2), 0b01);
    assert_eq!(code(WatchWidth::B8), 0b10);
    assert_eq!(code(WatchWidth::B4), 0b11);
}

/// Execute / write / read-write map to 00 / 01 / 11 — never 10, which is I/O.
#[test]
fn kind_maps_to_the_rw_field_and_never_io() {
    let rw = |k| {
        let regs = DebugRegs::arm(&[WatchRequest {
            addr: 0x1000,
            width: WatchWidth::B1,
            kind: k,
        }]);
        (regs.dr7 >> 16) & 0b11
    };
    assert_eq!(rw(WatchKind::Execute), 0b00);
    assert_eq!(rw(WatchKind::Write), 0b01);
    assert_eq!(rw(WatchKind::ReadWrite), 0b11);
}

/// Each slot's fields land four bits apart, and every enabled address sits in
/// its own DR register.
#[test]
fn slots_pack_into_separate_fields() {
    let regs = DebugRegs::arm(&[
        write4(0x1000),
        WatchRequest {
            addr: 0x2000,
            width: WatchWidth::B1,
            kind: WatchKind::Execute,
        },
    ]);
    assert_eq!(regs.dr[0], 0x1000);
    assert_eq!(regs.dr[1], 0x2000);
    assert_eq!(regs.armed_slots(), 2);
    // Slot 0 and slot 1 local-enable bits (0 and 2).
    assert_eq!(regs.dr7 & 0b101, 0b101);
    // Slot 1 field at bits 20..24: execute (00) + 1 byte (00) = 0.
    assert_eq!((regs.dr7 >> 20) & 0xf, 0b00_00);
}

/// Only four address registers exist; extra requests are dropped, and a
/// misaligned one is skipped rather than arming a slot that never fires.
#[test]
fn arming_clamps_to_four_and_skips_the_unarmable() {
    let five: Vec<WatchRequest> = (0..5).map(|i| write4(0x1000 + i * 0x1000)).collect();
    assert_eq!(DebugRegs::arm(&five).armed_slots(), MAX_WATCHPOINTS as u32);

    // A 4-byte watch on a 2-aligned address is not armable and is skipped;
    // the aligned one after it still arms, in slot 0.
    let regs = DebugRegs::arm(&[write4(0x1002), write4(0x2000)]);
    assert_eq!(regs.armed_slots(), 1);
    assert_eq!(regs.dr[0], 0x2000);
}

/// No requests, no enabled slots, DR7 clear.
#[test]
fn arming_nothing_enables_nothing() {
    let regs = DebugRegs::arm(&[]);
    assert_eq!(regs.dr7, 0);
    assert_eq!(regs.armed_slots(), 0);
}
