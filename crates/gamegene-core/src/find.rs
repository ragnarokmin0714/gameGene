//! Byte-pattern and text search — a locate tool, complementary to the numeric
//! scanner.
//!
//! Numeric scanning finds a value you can edit; this finds *where something is*
//! by its bytes or text — e.g. an item's name string, to home in on the
//! inventory structure, or a known byte signature (AOB). Wildcards let a
//! signature skip bytes that vary (`4A ?? 3C 90`).
//!
//! Results are addresses; from one you add a numeric entry to the cheat table
//! and edit the value (an item ID, a count, …) as usual.

use crate::constants::SCAN_CHUNK_SIZE;
use crate::process::{read_spans, MemorySource};
use crate::scan::ScanControl;

/// One byte of a search pattern. `None` is a wildcard matching any byte.
pub type Pattern = Vec<Option<u8>>;

/// Text encoding to search for. Windows games are usually UTF-16 (little
/// endian); many cross-platform ones use UTF-8/ASCII.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    Utf8,
    Utf16Le,
}

/// Build an exact (no-wildcard) pattern from text in the given encoding.
pub fn text_pattern(text: &str, encoding: TextEncoding) -> Pattern {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().iter().map(|b| Some(*b)).collect(),
        TextEncoding::Utf16Le => text
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .map(Some)
            .collect(),
    }
}

/// Parse an "array of bytes" string like `4A ?? 3C 90` (whitespace-separated
/// hex bytes; `?` or `??` is a wildcard) into a [`Pattern`].
pub fn parse_aob(text: &str) -> Result<Pattern, String> {
    let mut pattern = Pattern::new();
    for tok in text.split_whitespace() {
        if tok == "?" || tok == "??" {
            pattern.push(None);
        } else {
            let byte = u8::from_str_radix(tok, 16)
                .map_err(|_| format!("`{tok}` is not a hex byte or wildcard"))?;
            pattern.push(Some(byte));
        }
    }
    if pattern.is_empty() {
        return Err("pattern is empty".to_string());
    }
    Ok(pattern)
}

/// How to render bytes for a one-line preview of a search hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewStyle {
    /// Decode as text in the encoding that was searched for.
    Text(TextEncoding),
    /// Space-separated hex — for byte signatures, where the bytes *are* the
    /// answer and decoding them as text would only obscure them.
    Hex,
}

/// Stand-in for a byte that has no readable character. A middle dot rather than
/// `.`, so it cannot be mistaken for a period that is genuinely in the text.
const NON_PRINTABLE: char = '·';

/// Render the bytes at a search hit as a single line of at most `max_chars`
/// characters, for showing beside the address in the results list.
///
/// A list of bare addresses cannot be triaged: a text search over a running game
/// returns every place the needle occurs, and the only way to tell the
/// interesting one from a dozen string constants is to look at what surrounds
/// it. Control and unpaired characters collapse to [`NON_PRINTABLE`] so one line
/// stays one line whatever the bytes hold.
pub fn preview(bytes: &[u8], style: PreviewStyle, max_chars: usize) -> String {
    match style {
        PreviewStyle::Hex => {
            let mut s = String::new();
            for b in bytes.iter().take(max_chars) {
                if !s.is_empty() {
                    s.push(' ');
                }
                s.push_str(&format!("{b:02X}"));
            }
            s
        }
        // Decoded properly rather than byte-by-byte: a CJK game's strings are
        // multi-byte, and a Latin-1 style gutter would render all of them as
        // dots — exactly the text you most want to read.
        PreviewStyle::Text(TextEncoding::Utf8) => String::from_utf8_lossy(bytes)
            .chars()
            .take(max_chars)
            .map(printable)
            .collect(),
        PreviewStyle::Text(TextEncoding::Utf16Le) => bytes
            .as_chunks::<2>()
            .0
            .iter()
            .take(max_chars)
            .map(|c| char::from_u32(u16::from_le_bytes(*c) as u32).map_or(NON_PRINTABLE, printable))
            .collect(),
    }
}

/// A character as it should appear in a preview line.
fn printable(c: char) -> char {
    if c.is_control() || c == char::REPLACEMENT_CHARACTER {
        NON_PRINTABLE
    } else {
        c
    }
}

/// Whether `pattern` matches at the start of `window` (which must be at least
/// `pattern.len()` bytes).
fn matches_at(pattern: &Pattern, window: &[u8]) -> bool {
    pattern
        .iter()
        .zip(window)
        .all(|(p, b)| p.is_none_or(|want| want == *b))
}

/// Find up to `max_results` addresses where `pattern` occurs, scanning every
/// readable region unaligned (step 1).
///
/// Rather than test the pattern at every byte, we anchor on the first
/// *concrete* (non-wildcard) byte and use SIMD [`memchr`] to jump straight to
/// its next occurrence, only running the full compare there. For real
/// signatures — which almost always start with a concrete byte — this skips the
/// vast majority of positions.
pub fn find_pattern(source: &dyn MemorySource, pattern: &Pattern, max_results: usize) -> Vec<u64> {
    let control = ScanControl::new();
    control.set_total(readable_bytes(source));
    find_pattern_with(source, pattern, max_results, &control)
}

/// How many bytes one search sweeps: the total to give [`ScanControl`] before
/// running [`find_pattern_with`], once per pattern.
pub fn readable_bytes(source: &dyn MemorySource) -> u64 {
    source.regions().iter().map(|r| r.size).sum()
}

/// [`find_pattern`] with progress and cancellation. A cancelled search returns
/// what it found so far.
///
/// It adds to `control`'s progress but does not set the total, because one
/// search by the user can be several patterns: the same text as UTF-8 and as
/// UTF-16 is two sweeps under one progress bar.
pub fn find_pattern_with(
    source: &dyn MemorySource,
    pattern: &Pattern,
    max_results: usize,
    control: &ScanControl,
) -> Vec<u64> {
    let plen = pattern.len();
    let mut hits = Vec::new();
    // A chunk must hold the pattern and still move forward past the overlap.
    if plen == 0 || plen > SCAN_CHUNK_SIZE || max_results == 0 {
        return hits;
    }
    // Index and value of the first concrete byte to anchor the search on.
    let anchor = pattern
        .iter()
        .enumerate()
        .find_map(|(i, p)| Some((i, (*p)?)));
    // Overlap by one byte less than the pattern, so a match across a chunk
    // boundary is found, and found once.
    sweep(source, plen - 1, control, &mut |base, bytes| {
        matches_in(bytes, pattern, anchor, &mut |start| {
            hits.push(base + start as u64);
            hits.len() < max_results
        });
        hits.len() < max_results
    });
    hits
}

/// Read every region of `source` a chunk at a time and hand each readable part to
/// `each` with its address, until it returns `false`. Successive chunks share
/// `overlap` bytes, which must be fewer than [`SCAN_CHUNK_SIZE`].
///
/// One readable part at a time: a match across a gap would join bytes that are
/// not neighbours.
pub(crate) fn sweep(
    source: &dyn MemorySource,
    overlap: usize,
    control: &ScanControl,
    each: &mut dyn FnMut(u64, &[u8]) -> bool,
) {
    let mut buf = vec![0u8; SCAN_CHUNK_SIZE];
    for region in source.regions() {
        let mut offset = 0u64;
        while offset < region.size {
            if control.is_cancelled() {
                return;
            }
            let want = ((region.size - offset) as usize).min(SCAN_CHUNK_SIZE);
            let at = region.base + offset;
            for span in read_spans(source, at, &mut buf[..want]) {
                if !each(at + span.start as u64, &buf[span]) {
                    return;
                }
            }
            let last = offset + want as u64 >= region.size;
            let step = if last { want } else { want - overlap };
            control.add_scanned(step as u64);
            offset += step as u64;
        }
    }
}

/// Call `hit` with the offset of every match in `window`, in order, until it
/// returns `false`.
fn matches_in(
    window: &[u8],
    pattern: &Pattern,
    anchor: Option<(usize, u8)>,
    hit: &mut dyn FnMut(usize) -> bool,
) {
    let Some(last_start) = window.len().checked_sub(pattern.len()) else {
        return;
    };
    let Some((ai, aval)) = anchor else {
        // Only wildcards: every position matches.
        let _ = (0..=last_start).all(hit);
        return;
    };
    // A match starting at `i` has the anchor byte at `i + ai`, so only those
    // positions are worth looking at.
    for start in memchr::memchr_iter(aval, &window[ai..=last_start + ai]) {
        if matches_at(pattern, &window[start..]) && !hit(start) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::atomic::{AtomicMemory, Stale};

    const HEAP: u64 = 0x10_0000;

    /// A page freed after the regions were listed must cost that page, not the
    /// whole chunk around it.
    #[test]
    fn a_search_reads_around_a_freed_page() {
        let mem = Stale(AtomicMemory::new(HEAP, 0x8000));
        mem.0.unmap(0x3000..0x4000);
        for at in [0x100, 0x2FFD, 0x4000, 0x7FFD] {
            mem.0.poke(HEAP + at, b"ore");
        }
        let hits = find_pattern(&mem, &text_pattern("ore", TextEncoding::Utf8), 16);
        assert_eq!(hits, [0x100, 0x2FFD, 0x4000, 0x7FFD].map(|at| HEAP + at));
    }

    /// The chunk boundary is an accident of how memory is read, so a match across
    /// it counts — once.
    #[test]
    fn a_match_across_a_chunk_boundary_is_found_once() {
        let mem = Stale(AtomicMemory::new(HEAP, SCAN_CHUNK_SIZE + 0x1000));
        let edge = HEAP + SCAN_CHUNK_SIZE as u64;
        for at in [edge - 9, edge - 5, edge - 1, edge + 2, edge + 0xFFD] {
            mem.0.poke(at, b"ore");
        }
        let hits = find_pattern(&mem, &text_pattern("ore", TextEncoding::Utf8), 16);
        assert_eq!(hits, [edge - 9, edge - 5, edge - 1, edge + 2, edge + 0xFFD]);
    }

    #[test]
    fn progress_ends_at_the_total_and_a_cancelled_search_stops() {
        let mem = Stale(AtomicMemory::new(HEAP, SCAN_CHUNK_SIZE + 0x1000));
        let ore = text_pattern("ore", TextEncoding::Utf8);
        let control = ScanControl::new();
        control.set_total(readable_bytes(&mem));
        find_pattern_with(&mem, &ore, 16, &control);
        let (done, total) = control.progress();
        assert_eq!(done, total);

        mem.0.poke(HEAP, b"ore");
        control.request_cancel();
        assert!(find_pattern_with(&mem, &ore, 16, &control).is_empty());
    }

    /// Bytes on the two sides of a gap are not neighbours, so together they are
    /// not a match.
    #[test]
    fn a_match_never_spans_a_gap() {
        let mem = Stale(AtomicMemory::new(HEAP, 0x8000));
        mem.0.unmap(0x3000..0x4000);
        mem.0.poke(HEAP + 0x2FFE, b"or");
        mem.0.poke(HEAP + 0x4000, b"e");
        let hits = find_pattern(&mem, &text_pattern("ore", TextEncoding::Utf8), 16);
        assert!(hits.is_empty(), "{hits:X?}");
    }
}
