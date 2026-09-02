//! Scratch: dump an assembly's types, fields, and computed instance layout.
//! Not part of the shipped surface.
//!
//! ```text
//! cargo run --example dump_meta -- Assembly-CSharp.dll [name-filter] [--grouped]
//! ```
//!
//! `--grouped` switches to Mono's GC-aware auto layout (reference fields
//! first). The two orders disagree only for types that mix references with
//! primitives; comparing a known field's real address against both is how to
//! tell which one the target runtime used.

use gamegene_core::metadata::{self, layout};
use gamegene_core::LayoutError;
use std::collections::BTreeMap;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let grouped = args.iter().any(|a| a == "--grouped");
    let mut plain = args.iter().filter(|a| !a.starts_with("--"));
    let path = plain
        .next()
        .expect("usage: dump_meta <dll> [filter] [--grouped]");
    let want = plain.next().cloned();

    let bytes = std::fs::read(path).expect("read");
    let asm = metadata::parse(&bytes).expect("parse");
    let options = layout::LayoutOptions {
        reference_first: grouped,
    };

    let fields: usize = asm.types.iter().map(|t| t.fields.len()).sum();
    let statics: usize = asm
        .types
        .iter()
        .flat_map(|t| &t.fields)
        .filter(|f| f.is_static())
        .count();
    println!(
        "types: {}  fields: {fields} ({statics} static)  order: {}",
        asm.types.len(),
        if grouped {
            "references first"
        } else {
            "declaration"
        }
    );

    // Why a type has no layout is the interesting number: it says how much of
    // the assembly this feature can actually name offsets in.
    let mut refused: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut ok = 0usize;

    for (i, t) in asm.types.iter().enumerate() {
        let full = asm.full_name(i);
        let result = layout::of_with(&asm, i, options);
        match &result {
            Ok(_) => ok += 1,
            Err(e) => *refused.entry(reason(e)).or_default() += 1,
        }
        if let Some(w) = &want {
            if !full.contains(w.as_str()) {
                continue;
            }
        } else {
            continue;
        }

        match result {
            Ok(l) => {
                println!(
                    "\n{full} [flags {:#x}] size {:#x}, own fields from {:#x}",
                    t.flags, l.size, l.base_size
                );
                for f in &l.fields {
                    println!(
                        "  +{:#06x} {:<24} {:<28} {} bytes{}",
                        f.offset,
                        asm.describe(&f.ty),
                        f.name,
                        f.size,
                        if f.inherited { "  (inherited)" } else { "" }
                    );
                }
            }
            Err(e) => {
                println!("\n{full} [flags {:#x}] — no layout: {e}", t.flags);
                for f in &t.fields {
                    println!(
                        "  {:<28} {}{}{}",
                        f.name,
                        f.ty.as_ref()
                            .map(|s| asm.describe(s))
                            .unwrap_or_else(|| format!("<undecoded {:02x?}>", f.signature)),
                        if f.is_static() { "  static" } else { "" },
                        if f.is_literal() { "  const" } else { "" },
                    );
                }
            }
        }
    }

    println!("\nlaid out: {ok} of {}", asm.types.len());
    for (why, n) in refused {
        println!("  {n:>5}  {why}");
    }
}

/// Collapse a layout error to its kind, so the summary counts categories
/// rather than one line per type name.
fn reason(e: &LayoutError) -> &'static str {
    match e {
        LayoutError::Generic(_) => "generic",
        LayoutError::UnknownBase(_) => "base class in another assembly",
        LayoutError::UnknownFieldType { .. } => "field type in another assembly",
        LayoutError::Undecodable(_) => "signature not decoded",
        LayoutError::MissingOffset(..) => "explicit layout without an offset",
        LayoutError::Cycle(_) => "cycle",
        LayoutError::Interface(_) => "interface",
        LayoutError::NoSuchType(_) => "no such type",
    }
}
