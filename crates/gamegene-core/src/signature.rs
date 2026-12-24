//! Finding a static address by the code that uses it.
//!
//! A pointer path starts at `module + offset`, and a game *update* moves that
//! offset: the new build puts its static data somewhere else. The code that uses
//! the data changes less. A short run of its bytes, with the parts that vary left
//! blank, finds the same instruction in the new build, and the instruction says
//! where the data is now.
//!
//! The code is only read. Nothing here writes to it, hooks it, or runs any.
//!
//! Only x86-64 code inside a module can be found this way. That covers native
//! games and Unity's IL2CPP (`GameAssembly.dll`); Mono compiles its code while the
//! game runs, outside any module.

use crate::find::{find_pattern_with, parse_aob, sweep, Pattern};
use crate::process::{read_prefix, MemoryRegion, MemorySource, ModuleInfo, Narrowed};
use crate::scan::ScanControl;
use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// How many signatures are kept for one address, each from a different place in
/// the code. An update that rewrites one of them leaves the others.
pub const MAX_SIGNATURES: usize = 3;

/// How many places are tried for them. A global that everything uses has
/// thousands, and each try reads the module's code once.
const MAX_TRIES: usize = 24;

/// Places closer than this are taken for the same function, which one change
/// would break together.
const SAME_FUNCTION: u64 = 0x100;

/// Fewest bytes a signature pins down. A shorter run can be the only one of its
/// kind in this build and one of two in the next.
const MIN_FIXED: usize = 12;

/// Longest signature, in bytes: past this it covers so much code that any change
/// nearby breaks it.
const MAX_LEN: usize = 96;

/// Most bytes an instruction has ahead of its displacement: prefixes, opcode and
/// the byte that says it is relative to the next instruction.
const MAX_LEAD: usize = 10;

/// Longest x86 instruction.
const MAX_INSTRUCTION: usize = 15;

/// Give up counting matches here and try a longer signature.
const MANY: usize = 4096;

/// Why an address was not found by its code. None of these is a partial answer:
/// the address is certain, or there is none.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureError {
    #[error("the module is not loaded")]
    NoModule,
    #[error("no code in the module refers to the address")]
    NoReference,
    #[error("the code that refers to the address looks like other code")]
    NotUnique,
    #[error("no code matches the signature")]
    NoMatch,
    #[error("the signatures match in more than one place")]
    Ambiguous,
    #[error("only a pointer path can be looked up by its code")]
    NotAPath,
    #[error("cancelled")]
    Cancelled,
}

/// One instruction that refers to a static address, and enough of the code after
/// it to recognise it by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSignature {
    /// The bytes, with `??` where the next build may differ:
    /// `48 8B 05 ?? ?? ?? ?? 48 85 C0 74 ??`.
    #[serde(with = "as_text")]
    pub bytes: Pattern,
    /// Where in `bytes` the distance to the address is: four bytes, signed.
    pub distance_at: usize,
    /// Where in `bytes` it is counted from, which is the next instruction.
    pub counts_from: usize,
}

impl CodeSignature {
    /// The address the instruction at `at` refers to.
    fn target(&self, code: &dyn MemorySource, at: u64) -> Option<u64> {
        // A table file can hold anything.
        if self.distance_at.checked_add(4)? > self.bytes.len()
            || self.counts_from > self.bytes.len()
        {
            return None;
        }
        let mut distance = [0u8; 4];
        let from = at + self.distance_at as u64;
        (read_prefix(code, from, &mut distance) == 4).then(|| {
            (at + self.counts_from as u64)
                .wrapping_add_signed(i64::from(i32::from_le_bytes(distance)))
        })
    }
}

/// [`Pattern`] as the text one types to search for it, so a saved table can be
/// read, compared and pasted into the byte search.
mod as_text {
    use super::*;
    use serde::{de::Error, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &Pattern, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(&pattern_text(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Pattern, D::Error> {
        parse_aob(&String::deserialize(from)?).map_err(D::Error::custom)
    }
}

/// A pattern the way [`parse_aob`] reads it.
pub fn pattern_text(pattern: &Pattern) -> String {
    let bytes: Vec<String> = (pattern.iter())
        .map(|b| b.map_or("??".into(), |b| format!("{b:02X}")))
        .collect();
    bytes.join(" ")
}

/// The loaded module of that name.
fn module(source: &dyn MemorySource, name: &str) -> Result<ModuleInfo, SignatureError> {
    // Through `module_base`, so what counts as the same name is decided once.
    let base = source.module_base(name).ok_or(SignatureError::NoModule)?;
    (source.modules().into_iter())
        .find(|m| m.base == base)
        .ok_or(SignatureError::NoModule)
}

/// The part of `source` that is `module`'s code.
fn code_of<'a>(source: &'a dyn MemorySource, module: &ModuleInfo) -> impl MemorySource + 'a {
    let (from, to) = (module.base, module.base.saturating_add(module.size));
    Narrowed {
        source,
        keep: move |r: MemoryRegion| {
            let base = r.base.max(from);
            let end = r.base.saturating_add(r.size).min(to);
            (r.executable && base < end).then(|| MemoryRegion {
                base,
                size: end - base,
                ..r
            })
        },
    }
}

/// Write signatures for the static address `offset` into `module_name`: up to
/// [`MAX_SIGNATURES`], each matching exactly once in the module's code.
pub fn make_signatures(
    source: &dyn MemorySource,
    module_name: &str,
    offset: i64,
    control: &ScanControl,
) -> Result<Vec<CodeSignature>, SignatureError> {
    let module = module(source, module_name)?;
    let code = code_of(source, &module);
    let target = module.base.wrapping_add_signed(offset);

    let places = references(&code, target, control);
    let tries = places.len().min(MAX_TRIES);
    // Spread over the module, and the first few far apart: places next to each
    // other are one function.
    let mut order: Vec<usize> = (0..tries).collect();
    order.sort_by_key(|i| i % (MAX_TRIES / MAX_SIGNATURES));

    let mut found: Vec<(u64, CodeSignature)> = Vec::new();
    let mut refers = false;
    for place in order.iter().map(|i| places[i * places.len() / tries]) {
        if control.is_cancelled() {
            return Err(SignatureError::Cancelled);
        }
        let Some(usage) = Usage::at(&code, place, target) else {
            continue; // four bytes that happen to fit, not an instruction
        };
        refers = true;
        if found
            .iter()
            .any(|(at, _)| at.abs_diff(usage.start) < SAME_FUNCTION)
        {
            continue;
        }
        if let Some(len) = usage.shortest_unique(&code, control) {
            let mut signature = usage.signature;
            signature.bytes.truncate(len);
            found.push((usage.start, signature));
            if found.len() == MAX_SIGNATURES {
                break;
            }
        }
    }
    match (found.is_empty(), refers) {
        _ if control.is_cancelled() => Err(SignatureError::Cancelled),
        (true, false) => Err(SignatureError::NoReference),
        (true, true) => Err(SignatureError::NotUnique),
        (false, _) => Ok(found.into_iter().map(|(_, s)| s).collect()),
    }
}

/// The offset into `module_name` of the static address the signatures lead to.
///
/// Each signature has to match exactly once to count, and all that do have to
/// agree. Taking the first of several matches would be a guess, and what is built
/// on it is written to.
pub fn find_static(
    source: &dyn MemorySource,
    module_name: &str,
    signatures: &[CodeSignature],
    control: &ScanControl,
) -> Result<i64, SignatureError> {
    let module = module(source, module_name)?;
    let code = code_of(source, &module);
    let mut address = None;
    let mut several = false;
    for signature in signatures {
        let hits = find_pattern_with(&code, &signature.bytes, 2, control);
        if control.is_cancelled() {
            return Err(SignatureError::Cancelled);
        }
        let &[at] = &hits[..] else {
            several |= hits.len() > 1;
            continue;
        };
        let Some(target) = signature.target(&code, at).filter(|t| module.contains(*t)) else {
            continue;
        };
        if address.is_some_and(|a| a != target) {
            return Err(SignatureError::Ambiguous);
        }
        address = Some(target);
    }
    match address {
        Some(a) => Ok(a.wrapping_sub(module.base) as i64),
        None if several => Err(SignatureError::Ambiguous),
        None => Err(SignatureError::NoMatch),
    }
}

/// Every place in the code whose next four bytes could be the distance to
/// `target`. The distance counts from the next instruction, which starts right
/// after it or after an immediate value of one, two or four bytes.
fn references(code: &dyn MemorySource, target: u64, control: &ScanControl) -> Vec<u64> {
    let mut places = Vec::new();
    sweep(code, 3, control, &mut |base, bytes| {
        for (i, four) in bytes.windows(4).enumerate() {
            let at = base + i as u64;
            let distance = i32::from_le_bytes([four[0], four[1], four[2], four[3]]);
            let reached = (at + 4).wrapping_add_signed(i64::from(distance));
            if target.wrapping_sub(reached) <= 4 {
                places.push(at);
            }
        }
        true
    });
    places
}

/// An instruction that refers to the address, with the code that follows it.
struct Usage {
    start: u64,
    /// As long as the code allows; see [`Usage::shortest_unique`].
    signature: CodeSignature,
    /// The lengths it can be cut to: after an instruction, once enough bytes are
    /// pinned down.
    lengths: Vec<usize>,
}

impl Usage {
    /// Decode the instruction whose distance to `target` is at `place`, and what
    /// comes after it. `None` when those bytes are not such an instruction.
    fn at(code: &dyn MemorySource, place: u64, target: u64) -> Option<Usage> {
        let mut bytes = [0u8; MAX_LEAD + MAX_LEN + MAX_INSTRUCTION];
        let window = place.checked_sub(MAX_LEAD as u64)?;
        let have = read_prefix(code, window, &mut bytes);
        let bytes = &bytes[..have];

        let lead = lead_of(bytes, window, target)?;
        let from = MAX_LEAD - lead;
        let start = window + from as u64;
        let mut decoder = Decoder::with_ip(64, &bytes[from..], start, DecoderOptions::NONE);
        let mut signature = CodeSignature {
            bytes: Pattern::new(),
            distance_at: lead,
            counts_from: 0,
        };
        let mut lengths = Vec::new();
        while decoder.can_decode() {
            let at = decoder.position();
            let instruction = decoder.decode();
            let end = decoder.position();
            if instruction.is_invalid() || end > MAX_LEN {
                break;
            }
            let varies = varying(&decoder, &instruction);
            (signature.bytes).extend((at..end).map(|i| {
                let blank = varies.iter().any(|v| v.contains(&(i - at)));
                (!blank).then_some(bytes[from + i])
            }));
            if at == 0 {
                signature.counts_from = end;
            }
            if signature.bytes.iter().flatten().count() >= MIN_FIXED {
                lengths.push(end);
            }
            // What comes after these is another function, and a new build may put
            // a different one there.
            if matches!(
                instruction.mnemonic(),
                Mnemonic::Jmp | Mnemonic::Ret | Mnemonic::Int3 | Mnemonic::Ud2
            ) {
                break;
            }
        }
        Some(Usage {
            start,
            signature,
            lengths,
        })
    }

    /// The shortest length at which the signature matches here and nowhere else.
    fn shortest_unique(&self, code: &dyn MemorySource, control: &ScanControl) -> Option<usize> {
        let mut hits: Option<Vec<u64>> = None;
        for &len in &self.lengths {
            let pattern = self.signature.bytes[..len].to_vec();
            let left = match hits.take() {
                // A longer one can only match where the shorter one did.
                Some(mut hits) => {
                    hits.retain(|&at| matches(code, at, &pattern));
                    hits
                }
                None => find_pattern_with(code, &pattern, MANY, control),
            };
            if control.is_cancelled() {
                return None;
            }
            if left[..] == [self.start] {
                return Some(len);
            }
            // Cut off at the limit, the list says nothing about the rest.
            hits = (left.len() < MANY).then_some(left);
        }
        None
    }
}

fn matches(code: &dyn MemorySource, at: u64, pattern: &Pattern) -> bool {
    let mut bytes = [0u8; MAX_LEN];
    let bytes = &mut bytes[..pattern.len()];
    read_prefix(code, at, bytes) == bytes.len()
        && (pattern.iter().zip(&*bytes)).all(|(p, b)| p.is_none_or(|p| p == *b))
}

/// How many bytes the instruction has ahead of its distance, which is at
/// [`MAX_LEAD`] in `bytes`.
///
/// x86 code cannot be read backwards, so every start that fits is tried. Those
/// that reach `target` all end at the same byte, and only disagree on whether a
/// byte in front is a prefix of this instruction or the tail of the last one: it
/// is a prefix when it changes what the instruction does.
fn lead_of(bytes: &[u8], window: u64, target: u64) -> Option<usize> {
    let mut best: Option<(usize, Instruction)> = None;
    for lead in 1..=MAX_LEAD {
        let from = MAX_LEAD - lead;
        let ip = window + from as u64;
        let mut decoder = Decoder::with_ip(64, bytes.get(from..)?, ip, DecoderOptions::NONE);
        let instruction = decoder.decode();
        let offsets = decoder.get_constant_offsets(&instruction);
        if !instruction.is_invalid()
            && instruction.is_ip_rel_memory_operand()
            && instruction.ip_rel_memory_address() == target
            && offsets.displacement_offset() == lead
            && best.is_none_or(|(_, shorter)| shorter != instruction)
        {
            best = Some((lead, instruction));
        }
    }
    best.map(|(lead, _)| lead)
}

/// The parts of an instruction a rebuild changes even when its source did not:
/// distances to data and to other code, and absolute addresses.
fn varying(decoder: &Decoder<'_>, instruction: &Instruction) -> Vec<std::ops::Range<usize>> {
    let parts = decoder.get_constant_offsets(instruction);
    let mut out = Vec::new();
    if instruction.is_ip_rel_memory_operand() {
        let at = parts.displacement_offset();
        out.push(at..at + parts.displacement_size());
    }
    let branch = matches!(
        instruction.op0_kind(),
        OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
    );
    if branch || parts.immediate_size() == 8 {
        let at = parts.immediate_offset();
        out.push(at..at + parts.immediate_size());
    }
    out
}
