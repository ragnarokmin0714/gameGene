//! Scratch: dump a game's types, fields, and computed instance layout.
//! Not part of the shipped surface.
//!
//! ```text
//! cargo run --example dump_meta -- <Managed-dir | Assembly-CSharp.dll> [name-filter] [--grouped]
//! ```
//!
//! Given a `Managed` folder, every non-framework assembly in it is a root;
//! given one `.dll`, that file is the root. Either way everything the roots
//! reference is loaded from the same folder, the way the game itself would
//! find it, so base classes and inline structs from the engine resolve.
//!
//! `--grouped` switches to Mono's GC-aware auto layout (reference fields
//! first). The two orders disagree only for types that mix references with
//! primitives; comparing a known field's real address against both is how to
//! tell which one the target runtime used.

use gamegene_core::metadata::layout;
use gamegene_core::metadata::set::{self, is_framework_assembly};
use gamegene_core::{LayoutError, TypeId};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let grouped = args.iter().any(|a| a == "--grouped");
    let mut plain = args.iter().filter(|a| !a.starts_with("--"));
    let target = PathBuf::from(
        plain
            .next()
            .expect("usage: dump_meta <Managed-dir | dll> [filter] [--grouped]"),
    );
    let want = plain.next().cloned();

    let (dir, roots) = if target.is_dir() {
        let mut roots: Vec<String> = std::fs::read_dir(&target)
            .expect("read dir")
            .filter_map(|e| e.ok())
            .filter_map(|e| stem_if_dll(&e.path()))
            .filter(|n| !is_framework_assembly(n))
            .collect();
        roots.sort();
        (target.clone(), roots)
    } else {
        let stem = stem_if_dll(&target).expect("not a .dll");
        let dir = target.parent().unwrap_or(Path::new(".")).to_path_buf();
        (dir, vec![stem])
    };

    let (set, report) = set::load(&roots, |name| {
        std::fs::read(dir.join(format!("{name}.dll"))).ok()
    });
    let options = layout::LayoutOptions {
        reference_first: grouped,
    };

    println!(
        "loaded {} assemblies ({} roots); order: {}",
        set.assemblies().len(),
        report.roots.len(),
        if grouped {
            "references first"
        } else {
            "declaration"
        }
    );
    if !report.missing.is_empty() {
        println!("missing: {}", report.missing.join(", "));
    }
    for (name, e) in &report.failed {
        println!("not loaded: {name}: {e}");
    }

    // Why a type has no layout is the interesting number: it says how much of
    // the game this feature can actually name offsets in. Counted over the
    // roots only — the framework's own types are not what anyone is hunting.
    let mut refused: BTreeMap<String, usize> = BTreeMap::new();
    let mut ok = 0usize;
    let mut total = 0usize;

    for &a in &report.roots {
        let asm = &set.assemblies()[a];
        let fields: usize = asm.types.iter().map(|t| t.fields.len()).sum();
        let statics: usize = asm
            .types
            .iter()
            .flat_map(|t| &t.fields)
            .filter(|f| f.is_static())
            .count();
        println!(
            "\n[{}] types: {}  fields: {fields} ({statics} static)",
            asm.name,
            asm.types.len()
        );

        for (i, t) in asm.types.iter().enumerate() {
            let id = TypeId {
                assembly: a,
                index: i,
            };
            let full = asm.full_name(i);
            let result = layout::of_with(&set, id, options);
            total += 1;
            match &result {
                Ok(_) => ok += 1,
                Err(e) => *refused.entry(reason(e)).or_default() += 1,
            }
            let Some(w) = &want else { continue };
            if !full.contains(w.as_str()) {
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
                            set.describe(f.declared_by.assembly, &f.ty),
                            f.name,
                            f.size,
                            if f.inherited {
                                format!("  (from {})", set.full_name(f.declared_by))
                            } else {
                                String::new()
                            }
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
    }

    println!("\nlaid out: {ok} of {total}");
    for (why, n) in refused {
        println!("  {n:>5}  {why}");
    }
}

/// `Foo` for `.../Foo.dll`, case-insensitively on the extension.
fn stem_if_dll(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("dll") {
        return None;
    }
    Some(path.file_stem()?.to_str()?.to_string())
}

/// Collapse a layout error to its kind, so the summary counts categories
/// rather than one line per type name. A missing assembly keeps its name: that
/// is the line that says which file to add.
fn reason(e: &LayoutError) -> String {
    match e {
        LayoutError::Generic(_) => "generic".into(),
        LayoutError::UnknownBase(_) => "base class not found anywhere".into(),
        LayoutError::UnknownFieldType { .. } => "field type not found anywhere".into(),
        LayoutError::MissingAssembly { assembly, .. } => format!("needs {assembly}.dll"),
        LayoutError::NotInAssembly { assembly, .. } => format!("not defined in {assembly}"),
        LayoutError::Undecodable(_) => "signature not decoded".into(),
        LayoutError::MissingOffset(..) => "explicit layout without an offset".into(),
        LayoutError::Cycle(_) => "cycle".into(),
        LayoutError::TooDeep(..) => "nested too deep".into(),
        LayoutError::Interface(_) => "interface".into(),
        LayoutError::NoSuchType(_) => "no such type".into(),
    }
}
