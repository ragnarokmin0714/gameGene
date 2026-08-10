//! Fill / repeat writer: compute the exact writes to set one field across every
//! record of an array in one go — a fixed value, or an incrementing integer.
//!
//! This module only *plans* the writes (address + little-endian bytes). The app
//! previews the plan, backs up the original bytes, and only then applies it, so
//! a bulk edit is always reversible. Nothing here touches memory.

use crate::value::{ScanValue, ValueType};

/// Hard cap on how many records one fill may touch, so a wrong stride or count
/// can't scribble across huge swaths of memory.
pub const MAX_FILL: usize = 8192;

/// One planned write: where, and the exact bytes to put there.
pub type Write = (u64, Vec<u8>);

/// Address of record `r`'s field, or `None` if it runs past the address space.
///
/// Checked, not wrapping: `base` comes from a hex box the user types into, so a
/// base near `u64::MAX` is reachable. Plain arithmetic panicked in debug and —
/// worse — wrapped in release, pointing a bulk write of up to `MAX_FILL`
/// records at an address nothing asked for.
fn field_addr(base: u64, stride: usize, offset: usize, r: usize) -> Option<u64> {
    base.checked_add((r as u64).checked_mul(stride as u64)?)?
        .checked_add(offset as u64)
}

/// Plan writing the same `value` into the field at `offset` of `count` records.
pub fn plan_fixed(
    base: u64,
    stride: usize,
    offset: usize,
    value: &ScanValue,
    count: usize,
) -> Vec<Write> {
    let bytes = value.to_le_bytes();
    // `map_while`: records stop where the address space does, rather than
    // wrapping round to the bottom of it.
    (0..count.min(MAX_FILL))
        .map_while(|r| Some((field_addr(base, stride, offset, r)?, bytes.clone())))
        .collect()
}

/// Plan writing an incrementing integer (`start`, `start+step`, …) into the
/// field at `offset` of `count` records. The value is truncated to the field's
/// width, wrapping like a raw memory write.
pub fn plan_increment(
    base: u64,
    stride: usize,
    offset: usize,
    ty: ValueType,
    start: i64,
    step: i64,
    count: usize,
) -> Vec<Write> {
    let width = ty.size().min(8);
    (0..count.min(MAX_FILL))
        .map_while(|r| {
            let n = start.wrapping_add((r as i64).wrapping_mul(step));
            let bytes = n.to_le_bytes()[..width].to_vec();
            Some((field_addr(base, stride, offset, r)?, bytes))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixed_writes_same_bytes_at_each_stride() {
        let plan = plan_fixed(0x1000, 16, 4, &ScanValue::I32(99), 3);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0].0, 0x1004);
        assert_eq!(plan[1].0, 0x1014);
        assert_eq!(plan[2].0, 0x1024);
        assert_eq!(plan[0].1, 99i32.to_le_bytes());
        assert_eq!(plan[1].1, 99i32.to_le_bytes());
    }

    #[test]
    fn increment_steps_and_truncates_to_width() {
        // u8 field, start 10 step 5 → 10,15,20; each one byte.
        let plan = plan_increment(0x2000, 8, 0, ValueType::U8, 10, 5, 3);
        assert_eq!(plan.len(), 3);
        assert_eq!(plan[0], (0x2000, vec![10]));
        assert_eq!(plan[1], (0x2008, vec![15]));
        assert_eq!(plan[2], (0x2010, vec![20]));
    }

    /// A base near the top of the address space must truncate the plan, not
    /// panic (debug) or wrap into unrelated memory (release).
    #[test]
    fn records_stop_at_the_end_of_the_address_space() {
        let base = u64::MAX - 8;
        let plan = plan_fixed(base, 64, 0, &ScanValue::I32(1), 5);
        assert_eq!(plan.len(), 1, "only the record at the base still fits");
        assert_eq!(plan[0].0, base);

        // Same for the incrementing writer.
        let plan = plan_increment(base, 64, 0, ValueType::U8, 0, 1, 5);
        assert_eq!(plan.len(), 1);

        // An offset that alone overruns yields nothing at all.
        assert!(plan_fixed(u64::MAX, 4, 8, &ScanValue::U8(1), 3).is_empty());
    }

    #[test]
    fn count_is_capped() {
        let plan = plan_fixed(0, 4, 0, &ScanValue::U8(1), MAX_FILL + 100);
        assert_eq!(plan.len(), MAX_FILL);
    }
}
