//! Metadata reader tests.
//!
//! The fixture is a **synthetic assembly built byte by byte** rather than a
//! real `.dll`. Two reasons: a shipped game's assembly is copyrighted content
//! that has no business in this repo, and a hand-built image can be made to
//! exercise the exact edges that matter — an empty field range, a nested type,
//! a static field — which an arbitrary real assembly may or may not contain.

use gamegene_core::metadata;
use gamegene_core::MetaError;

// String heap offsets in the fixture, named so the assertions read.
const S_EMPTY: u32 = 0;
const S_GAME: u32 = 1; // "Game"
const S_PLAYER: u32 = 6; // "Player"
const S_GOLD: u32 = 13; // "gold"
const S_HP: u32 = 18; // "hp"
const S_INNER: u32 = 21; // "Inner"
const S_VALUE: u32 = 27; // "value"

/// `FieldAttributes`: public, and public|static.
const F_PUBLIC: u16 = 0x0006;
const F_PUBLIC_STATIC: u16 = 0x0016;
const F_LITERAL: u16 = 0x0046;

fn push_u16(v: &mut Vec<u8>, n: u16) {
    v.extend_from_slice(&n.to_le_bytes());
}
fn push_u32(v: &mut Vec<u8>, n: u32) {
    v.extend_from_slice(&n.to_le_bytes());
}
fn put_u32(v: &mut [u8], at: usize, n: u32) {
    v[at..at + 4].copy_from_slice(&n.to_le_bytes());
}
fn put_u16(v: &mut [u8], at: usize, n: u16) {
    v[at..at + 2].copy_from_slice(&n.to_le_bytes());
}

/// The `#~` stream: three types, four fields, one nesting relationship.
///
/// Field ranges are the subtle part. `FieldList` marks only where each type's
/// run *starts*; the run ends where the next type's begins, so `Game` (start 1,
/// next start 1) owns nothing while `Player` (start 1, next start 3) owns two.
fn table_stream() -> Vec<u8> {
    let mut t = Vec::new();
    push_u32(&mut t, 0); // Reserved
    t.push(2); // MajorVersion
    t.push(0); // MinorVersion
    t.push(0); // HeapSizes: every heap index is 2 bytes wide
    t.push(1); // Reserved

    // Valid: TypeDef (0x02), Field (0x04), NestedClass (0x29).
    let valid: u64 = (1 << 0x02) | (1 << 0x04) | (1 << 0x29);
    push_u32(&mut t, valid as u32);
    push_u32(&mut t, (valid >> 32) as u32);
    push_u32(&mut t, 0); // Sorted lo
    push_u32(&mut t, 0); // Sorted hi

    // Row counts, ascending by table number.
    push_u32(&mut t, 3); // TypeDef
    push_u32(&mut t, 4); // Field
    push_u32(&mut t, 1); // NestedClass

    // --- TypeDef: Flags(u32) Name(str) Namespace(str) Extends(coded)
    //              FieldList(idx) MethodList(idx)
    let mut typedef = |flags: u32, name: u32, ns: u32, first_field: u16| {
        push_u32(&mut t, flags);
        push_u16(&mut t, name as u16);
        push_u16(&mut t, ns as u16);
        push_u16(&mut t, 0); // Extends: none
        push_u16(&mut t, first_field);
        push_u16(&mut t, 1); // MethodList, unused here
    };
    typedef(0x0010_0001, S_GAME, S_EMPTY, 1); // no fields: start == next start
    typedef(0x0010_0001, S_PLAYER, S_GAME, 1); // gold, hp
    typedef(0x0010_2002, S_INNER, S_EMPTY, 3); // value, and a const

    // --- Field: Flags(u16) Name(str) Signature(blob)
    let mut field = |flags: u16, name: u32, sig: u16| {
        push_u16(&mut t, flags);
        push_u16(&mut t, name as u16);
        push_u16(&mut t, sig);
    };
    field(F_PUBLIC, S_GOLD, 1);
    field(F_PUBLIC_STATIC, S_HP, 1);
    field(F_PUBLIC, S_VALUE, 1);
    field(F_LITERAL, S_VALUE, 1); // a const: present, but occupies no storage

    // --- NestedClass: NestedClass(idx) EnclosingClass(idx)
    push_u16(&mut t, 3); // Inner
    push_u16(&mut t, 2); // ... is nested inside Player
    t
}

/// Assemble a complete, parseable PE image around the tables above.
fn fixture() -> Vec<u8> {
    let strings: &[u8] = b"\0Game\0Player\0gold\0hp\0Inner\0value\0";
    // Blob index 0 is the empty blob; index 1 is a 2-byte signature.
    let blob: &[u8] = &[0x00, 0x02, 0x06, 0x08];
    let tables = table_stream();

    // --- Metadata root -----------------------------------------------------
    let version = b"v4.0.30319\0\0"; // padded to a multiple of 4
    let mut headers = Vec::new();
    let mut bodies: Vec<(&[u8], usize)> = Vec::new();

    // Stream header sizes depend only on the names, so they can be sized
    // before the bodies are placed.
    let names: [&[u8]; 3] = [b"#~", b"#Strings", b"#Blob"];
    let header_len: usize = names
        .iter()
        .map(|n| 8 + (n.len() + 1).div_ceil(4) * 4)
        .sum();
    let root_prefix = 4 + 2 + 2 + 4 + 4 + version.len() + 2 + 2;
    let mut body_at = root_prefix + header_len;

    for (name, body) in names.iter().zip([tables.as_slice(), strings, blob]) {
        push_u32(&mut headers, body_at as u32);
        push_u32(&mut headers, body.len() as u32);
        let mut padded = name.to_vec();
        padded.push(0);
        while padded.len() % 4 != 0 {
            padded.push(0);
        }
        headers.extend_from_slice(&padded);
        bodies.push((body, body_at));
        body_at += body.len();
    }

    let mut root = Vec::new();
    push_u32(&mut root, 0x424A_5342); // "BSJB"
    push_u16(&mut root, 1);
    push_u16(&mut root, 1);
    push_u32(&mut root, 0);
    push_u32(&mut root, version.len() as u32);
    root.extend_from_slice(version);
    push_u16(&mut root, 0); // Flags
    push_u16(&mut root, names.len() as u16);
    root.extend_from_slice(&headers);
    for (body, at) in bodies {
        assert_eq!(root.len(), at, "stream body landed at the declared offset");
        root.extend_from_slice(body);
    }

    // --- PE container ------------------------------------------------------
    const PE_AT: usize = 0x80;
    const OPT_SIZE: usize = 240;
    const SEC_RAW: usize = 0x200;
    const SEC_RVA: u32 = 0x2000;
    const CLI_RVA: u32 = 0x2000;
    const META_RVA: u32 = 0x2100;

    let mut img = vec![0u8; SEC_RAW];
    img[0..2].copy_from_slice(b"MZ");
    put_u32(&mut img, 0x3C, PE_AT as u32);
    img[PE_AT..PE_AT + 4].copy_from_slice(b"PE\0\0");

    let coff = PE_AT + 4;
    put_u16(&mut img, coff, 0x8664); // Machine: amd64
    put_u16(&mut img, coff + 2, 1); // NumberOfSections
    put_u16(&mut img, coff + 16, OPT_SIZE as u16);

    let opt = coff + 20;
    put_u16(&mut img, opt, 0x20B); // PE32+
    put_u32(&mut img, opt + 108, 16); // NumberOfRvaAndSizes
    let dirs = opt + 112;
    put_u32(&mut img, dirs + 14 * 8, CLI_RVA); // the CLI header directory
    put_u32(&mut img, dirs + 14 * 8 + 4, 72);

    let sec = opt + OPT_SIZE;
    img[sec..sec + 5].copy_from_slice(b".text");
    put_u32(&mut img, sec + 8, 0x1000); // VirtualSize
    put_u32(&mut img, sec + 12, SEC_RVA); // VirtualAddress
    put_u32(&mut img, sec + 16, 0x1000); // SizeOfRawData
    put_u32(&mut img, sec + 20, SEC_RAW as u32); // PointerToRawData

    // CLI header at the start of .text, metadata 0x100 further in.
    img.resize(SEC_RAW + 72, 0);
    put_u32(&mut img, SEC_RAW, 72); // cb
    put_u16(&mut img, SEC_RAW + 4, 2);
    put_u16(&mut img, SEC_RAW + 6, 5);
    put_u32(&mut img, SEC_RAW + 8, META_RVA);
    put_u32(&mut img, SEC_RAW + 12, root.len() as u32);

    let meta_at = SEC_RAW + (META_RVA - SEC_RVA) as usize;
    img.resize(meta_at, 0);
    img.extend_from_slice(&root);
    img
}

#[test]
fn reads_every_type_with_its_namespace() {
    let asm = metadata::parse(&fixture()).expect("fixture parses");
    let names: Vec<_> = asm.types.iter().map(|t| t.qualified_name()).collect();
    assert_eq!(names, vec!["Game", "Game.Player", "Inner"]);
}

#[test]
fn field_runs_are_split_by_the_next_types_start() {
    // The boundary encoding is the easiest thing to get wrong: a type with no
    // fields has the same FieldList as the type after it.
    let asm = metadata::parse(&fixture()).unwrap();
    assert_eq!(asm.types[0].fields.len(), 0, "Game owns no fields");

    let player: Vec<_> = asm.types[1].fields.iter().map(|f| &f.name).collect();
    assert_eq!(player, vec!["gold", "hp"]);

    let inner: Vec<_> = asm.types[2].fields.iter().map(|f| &f.name).collect();
    assert_eq!(inner, vec!["value", "value"], "the const is listed too");
}

#[test]
fn last_type_runs_to_the_end_of_the_field_table() {
    // There is no row after the final type to bound it, so the parser has to
    // fall back to the table's row count.
    let asm = metadata::parse(&fixture()).unwrap();
    assert_eq!(asm.types.last().unwrap().fields.len(), 2);
}

#[test]
fn static_and_const_fields_are_distinguished_from_instance_ones() {
    let asm = metadata::parse(&fixture()).unwrap();
    let player = asm.find("Game.Player").unwrap();

    let gold = &player.fields[0];
    assert!(!gold.is_static() && gold.is_instance());

    let hp = &player.fields[1];
    assert!(hp.is_static(), "a static field has no place in an instance");
    assert!(!hp.is_instance());

    // A const occupies no storage, so it must not consume a layout slot.
    let inner = asm.find("Inner").unwrap();
    assert!(inner.fields[1].is_literal());
    assert_eq!(inner.instance_fields().count(), 1);
}

#[test]
fn nested_types_report_their_enclosing_type() {
    let asm = metadata::parse(&fixture()).unwrap();
    assert_eq!(asm.types[2].enclosing, Some(1));
    assert_eq!(asm.full_name(2), "Game.Player+Inner");
    // A top-level type is unaffected.
    assert_eq!(asm.full_name(1), "Game.Player");
}

#[test]
fn field_signature_blob_is_carried_through_verbatim() {
    // The layout pass has to decode these; this pass must not mangle them.
    let asm = metadata::parse(&fixture()).unwrap();
    assert_eq!(
        asm.find("Game.Player").unwrap().fields[0].signature,
        [0x06, 0x08]
    );
}

#[test]
fn find_matches_on_the_bare_name_too() {
    let asm = metadata::parse(&fixture()).unwrap();
    assert!(asm.find("Player").is_some(), "namespace should be optional");
    assert!(asm.find("Nope").is_none());
}

#[test]
fn a_native_or_junk_file_is_rejected_rather_than_guessed_at() {
    assert_eq!(
        metadata::parse(b"not a pe file at all"),
        Err(MetaError::NotPe)
    );
    assert_eq!(metadata::parse(&[]), Err(MetaError::NotPe));

    // A real PE with no CLI directory is a native DLL, and must say so rather
    // than produce an empty type list that looks like a successful parse.
    let mut native = fixture();
    let dirs = 0x80 + 4 + 20 + 112;
    put_u32(&mut native, dirs + 14 * 8, 0);
    assert_eq!(metadata::parse(&native), Err(MetaError::NotManaged));
}

#[test]
fn truncation_at_any_point_errors_instead_of_panicking() {
    // Every read goes through a bounds-checked helper; this is the assertion
    // that keeps it that way, since a malformed assembly must never take the
    // UI down with it.
    let full = fixture();
    for cut in 0..full.len() {
        let _ = metadata::parse(&full[..cut]);
    }
}

#[test]
fn a_corrupt_metadata_root_is_named_as_such() {
    let mut img = fixture();
    let meta_at = 0x300;
    img[meta_at] = b'X';
    assert_eq!(metadata::parse(&img), Err(MetaError::BadMetadataRoot));
}
