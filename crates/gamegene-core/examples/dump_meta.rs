//! Scratch: dump an assembly's types/fields. Not part of the shipped surface.
fn main() {
    let path = std::env::args().nth(1).expect("usage: dump_meta <dll>");
    let bytes = std::fs::read(&path).expect("read");
    let asm = gamegene_core::metadata::parse(&bytes).expect("parse");
    println!("types: {}", asm.types.len());
    let want = std::env::args().nth(2);
    for (i, t) in asm.types.iter().enumerate() {
        let full = asm.full_name(i);
        if let Some(w) = &want {
            if !full.contains(w.as_str()) {
                continue;
            }
        }
        println!(
            "\n{} [flags {:#x}] {} fields",
            full,
            t.flags,
            t.fields.len()
        );
        for f in &t.fields {
            println!(
                "    {:<40} flags={:#06x}{}{} sig={:02x?}",
                f.name,
                f.flags,
                if f.is_static() { " static" } else { "" },
                if f.is_literal() { " const" } else { "" },
                f.signature
            );
        }
    }
}
