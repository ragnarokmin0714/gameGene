//! Metadata reader tests.
//!
//! The fixture is a **synthetic assembly built byte by byte** rather than a
//! real `.dll`. Two reasons: a shipped game's assembly is copyrighted content
//! that has no business in this repo, and a hand-built image can be made to
//! exercise the exact edges that matter — an empty field range, a nested type,
//! a static field — which an arbitrary real assembly may or may not contain.

use gamegene_core::metadata::{self, layout};
use gamegene_core::{AssemblySet, LayoutError, MetaError, SigType, TypeId, TypeLink};

/// A type in a one-assembly set.
fn id(index: usize) -> TypeId {
    TypeId { assembly: 0, index }
}

// String heap offsets in the fixture, named so the assertions read.
const S_EMPTY: u32 = 0;
const S_GAME: u32 = 1; // "Game"
const S_PLAYER: u32 = 6; // "Player"
const S_GOLD: u32 = 13; // "gold"
const S_HP: u32 = 18; // "hp"
const S_INNER: u32 = 21; // "Inner"
const S_VALUE: u32 = 27; // "value"
const S_SYSTEM: u32 = 33; // "System"
const S_OBJECT: u32 = 40; // "Object"
const S_VALUETYPE: u32 = 47; // "ValueType"

/// `TypeDefOrRef` coded indexes: two tag bits (0 = TypeDef, 1 = TypeRef) under
/// the row number.
const EXT_OBJECT: u16 = (1 << 2) | 1; // TypeRef row 1: System.Object
const EXT_VALUETYPE: u16 = (2 << 2) | 1; // TypeRef row 2: System.ValueType
const DEF_GAME: u16 = 1 << 2; // TypeDef row 1: Game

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

    // Valid: TypeRef (0x01), TypeDef (0x02), Field (0x04), NestedClass (0x29).
    let valid: u64 = (1 << 0x01) | (1 << 0x02) | (1 << 0x04) | (1 << 0x29);
    push_u32(&mut t, valid as u32);
    push_u32(&mut t, (valid >> 32) as u32);
    push_u32(&mut t, 0); // Sorted lo
    push_u32(&mut t, 0); // Sorted hi

    // Row counts, ascending by table number.
    push_u32(&mut t, 2); // TypeRef
    push_u32(&mut t, 3); // TypeDef
    push_u32(&mut t, 4); // Field
    push_u32(&mut t, 1); // NestedClass

    // --- TypeRef: ResolutionScope(coded) Name(str) Namespace(str)
    // The bases that live in another assembly. `System.Object` and
    // `System.ValueType` are what separate a class from a struct.
    for name in [S_OBJECT, S_VALUETYPE] {
        push_u16(&mut t, 0); // ResolutionScope: unused here
        push_u16(&mut t, name as u16);
        push_u16(&mut t, S_SYSTEM as u16);
    }

    // --- TypeDef: Flags(u32) Name(str) Namespace(str) Extends(coded)
    //              FieldList(idx) MethodList(idx)
    let mut typedef = |flags: u32, name: u32, ns: u32, extends: u16, first_field: u16| {
        push_u32(&mut t, flags);
        push_u16(&mut t, name as u16);
        push_u16(&mut t, ns as u16);
        push_u16(&mut t, extends);
        push_u16(&mut t, first_field);
        push_u16(&mut t, 1); // MethodList, unused here
    };
    typedef(0x0010_0001, S_GAME, S_EMPTY, EXT_OBJECT, 1); // no fields: start == next start
    typedef(0x0010_0001, S_PLAYER, S_GAME, DEF_GAME, 1); // gold, hp; extends Game
    typedef(0x0010_2002, S_INNER, S_EMPTY, EXT_VALUETYPE, 3); // a struct: value, and a const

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
    let strings: &[u8] = b"\0Game\0Player\0gold\0hp\0Inner\0value\0System\0Object\0ValueType\0";
    // Blob index 0 is the empty blob; index 1 is a 2-byte field signature
    // (FIELD, ELEMENT_TYPE_I4) — every field in the fixture is an `int`.
    let blob: &[u8] = &[0x00, 0x02, 0x06, 0x08];
    image(&table_stream(), strings, blob)
}

/// Wrap a `#~` stream and its two heaps in a complete, parseable PE image.
fn image(tables: &[u8], strings: &[u8], blob: &[u8]) -> Vec<u8> {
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

    for (name, body) in names.iter().zip([tables, strings, blob]) {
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

#[test]
fn a_base_class_is_resolved_whether_it_is_local_or_external() {
    let asm = metadata::parse(&fixture()).unwrap();
    assert_eq!(
        asm.types[0].extends,
        Some(TypeLink::External("System.Object".into())),
        "a base from another assembly survives as its name"
    );
    assert_eq!(
        asm.types[1].extends,
        Some(TypeLink::Def(0)),
        "a base declared here is an index, so its fields can be walked"
    );
    // Extending `System.ValueType` is the only thing that marks a struct.
    assert!(asm.is_value_type(2));
    assert!(!asm.is_value_type(1));
}

#[test]
fn field_types_are_decoded_at_parse_time() {
    let asm = metadata::parse(&fixture()).unwrap();
    let gold = &asm.find("Game.Player").unwrap().fields[0];
    assert_eq!(gold.ty, Some(SigType::I4));
    assert_eq!(asm.describe(gold.ty.as_ref().unwrap()), "int");
}

#[test]
fn the_path_from_bytes_to_offsets_runs_end_to_end() {
    // Every other layout test builds an `Assembly` by hand; this one is the
    // proof that what `parse` produces is actually what the layout pass needs.
    let asm = AssemblySet::from(metadata::parse(&fixture()).unwrap());

    let player = layout::of(&asm, id(1)).unwrap();
    assert_eq!(
        player.base_size, 16,
        "`Game` adds no fields, so only the object header precedes `gold`"
    );
    let names: Vec<_> = player
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.offset))
        .collect();
    assert_eq!(names, [("gold", 16)], "the static `hp` takes no slot");
    assert_eq!(player.size, 20);

    // The struct has no header, and its `const` is not a field of it.
    let inner = layout::of(&asm, id(2)).unwrap();
    assert_eq!(inner.base_size, 0);
    assert_eq!(inner.size, 4);
    assert_eq!(inner.fields.len(), 1);
    assert_eq!(inner.field_at(0).unwrap().name, "value");
}

#[test]
fn an_interface_parsed_from_the_image_is_still_refused_a_layout() {
    // 0x2002 in the fixture's third type is `interface | nested public`; the
    // layout pass has to see the flag through the whole pipeline.
    let mut asm = metadata::parse(&fixture()).unwrap();
    asm.types[2].flags |= 0x0000_0020;
    let asm = AssemblySet::from(asm);
    assert_eq!(
        layout::of(&asm, id(2)),
        Err(LayoutError::Interface("Game.Player+Inner".into()))
    );
}

// ---------------------------------------------------------------------------
// Several assemblies: manifests, scoped references, forwarders, and loading.
// ---------------------------------------------------------------------------

/// A small builder for one assembly's metadata. Every table here stays far
/// below 2^16 rows and both heaps below 64 KiB, so every index column is two
/// bytes and the column widths can be written down per table.
struct Meta {
    strings: Vec<u8>,
    blob: Vec<u8>,
    tables: std::collections::BTreeMap<u8, Vec<Vec<u32>>>,
}

/// Column widths for the tables these fixtures use (ECMA-335 II.22, with
/// every heap and table index two bytes wide).
fn widths(table: u8) -> &'static [usize] {
    match table {
        0x01 => &[2, 2, 2],                   // TypeRef
        0x02 => &[4, 2, 2, 2, 2, 2],          // TypeDef
        0x04 => &[2, 2, 2],                   // Field
        0x20 => &[4, 2, 2, 2, 2, 4, 2, 2, 2], // Assembly
        0x23 => &[2, 2, 2, 2, 4, 2, 2, 2, 2], // AssemblyRef
        0x27 => &[4, 4, 2, 2, 2],             // ExportedType
        _ => panic!("no widths for table {table:#x}"),
    }
}

const SIG_I4: &[u8] = &[0x06, 0x08];
const SIG_U8: &[u8] = &[0x06, 0x0B];
const SIG_NATIVE_INT: &[u8] = &[0x06, 0x18];

impl Meta {
    fn new(name: &str) -> Meta {
        let mut m = Meta {
            strings: vec![0],
            blob: vec![0],
            tables: Default::default(),
        };
        let n = m.s(name);
        m.row(0x20, &[0x8004, 0, 0, 0, 0, 0, 0, n, 0]);
        m
    }

    fn s(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        let at = self.strings.len() as u32;
        self.strings.extend_from_slice(text.as_bytes());
        self.strings.push(0);
        at
    }

    fn sig(&mut self, bytes: &[u8]) -> u32 {
        let at = self.blob.len() as u32;
        self.blob.push(bytes.len() as u8);
        self.blob.extend_from_slice(bytes);
        at
    }

    fn row(&mut self, table: u8, cells: &[u32]) -> u32 {
        assert_eq!(cells.len(), widths(table).len(), "table {table:#x} arity");
        let rows = self.tables.entry(table).or_default();
        rows.push(cells.to_vec());
        rows.len() as u32
    }

    /// Add an `AssemblyRef`; returns its row.
    fn assembly_ref(&mut self, name: &str) -> u32 {
        let n = self.s(name);
        self.row(0x23, &[0, 0, 0, 0, 0, 0, n, 0, 0])
    }

    /// Add a `TypeRef` with a raw `ResolutionScope`; returns its row.
    fn type_ref(&mut self, scope: u32, ns: &str, name: &str) -> u32 {
        let (n, ns) = (self.s(name), self.s(ns));
        self.row(0x01, &[scope, n, ns])
    }

    /// Add a `TypeDef` whose fields start at Field row `first_field`.
    fn type_def(&mut self, flags: u32, ns: &str, name: &str, extends: u32, first_field: u32) {
        let (n, ns) = (self.s(name), self.s(ns));
        self.row(0x02, &[flags, n, ns, extends, first_field, 1]);
    }

    fn field(&mut self, name: &str, sig: &[u8]) {
        let (n, b) = (self.s(name), self.sig(sig));
        self.row(0x04, &[0x0006, n, b]);
    }

    fn build(&self) -> Vec<u8> {
        let mut t = Vec::new();
        push_u32(&mut t, 0);
        t.extend_from_slice(&[2, 0, 0, 1]);
        let valid: u64 = self.tables.keys().map(|k| 1u64 << k).sum();
        push_u32(&mut t, valid as u32);
        push_u32(&mut t, (valid >> 32) as u32);
        push_u32(&mut t, 0);
        push_u32(&mut t, 0);
        for rows in self.tables.values() {
            push_u32(&mut t, rows.len() as u32);
        }
        for (table, rows) in &self.tables {
            for row in rows {
                for (cell, w) in row.iter().zip(widths(*table)) {
                    match w {
                        2 => push_u16(&mut t, *cell as u16),
                        _ => push_u32(&mut t, *cell),
                    }
                }
            }
        }
        image(&t, &self.strings, &self.blob)
    }
}

/// `ResolutionScope` coded index naming `AssemblyRef` row `row`.
fn in_assembly(row: u32) -> u32 {
    (row << 2) | 2
}
/// `TypeDefOrRef` coded indexes.
fn def(row: u32) -> u32 {
    row << 2
}
fn tref(row: u32) -> u32 {
    (row << 2) | 1
}

const CLASS: u32 = 0x0010_0001;
const STRUCT: u32 = 0x0000_0109; // public | sequential | sealed

/// `mscorlib`: `Object`, `ValueType`, and a `DateTime` that extends a
/// `ValueType` declared in the same file.
fn corlib() -> Vec<u8> {
    let mut m = Meta::new("mscorlib");
    m.type_def(CLASS, "System", "Object", 0, 1);
    m.type_def(CLASS, "System", "ValueType", def(1), 1);
    m.type_def(STRUCT, "System", "DateTime", def(2), 1);
    m.field("_dateData", SIG_U8);
    m.build()
}

/// `netstandard`: a facade. Declares nothing; forwards `DateTime`.
fn facade() -> Vec<u8> {
    let mut m = Meta::new("netstandard");
    let corlib = m.assembly_ref("mscorlib");
    let (n, ns) = (m.s("DateTime"), m.s("System"));
    // Implementation coded index: tag 1 = AssemblyRef.
    m.row(0x27, &[0x0020_0000, 0, n, ns, (corlib << 2) | 1]);
    m.build()
}

/// `UnityEngine.CoreModule`: `Object` with the native pointer, and a
/// `MonoBehaviour` that adds nothing.
fn engine() -> Vec<u8> {
    let mut m = Meta::new("UnityEngine.CoreModule");
    let corlib = m.assembly_ref("mscorlib");
    let object = m.type_ref(in_assembly(corlib), "System", "Object");
    m.type_def(CLASS, "UnityEngine", "Object", tref(object), 1);
    m.type_def(CLASS, "UnityEngine", "MonoBehaviour", def(1), 2);
    m.field("m_CachedPtr", SIG_NATIVE_INT);
    m.build()
}

/// `Assembly-CSharp`: `Enemy : MonoBehaviour` with an `int` and a
/// `DateTime`, the latter reached through the facade. Also a nested type
/// reference declared *before* its enclosing one.
fn game() -> Vec<u8> {
    let mut m = Meta::new("Assembly-CSharp");
    let engine = m.assembly_ref("UnityEngine.CoreModule");
    let netstd = m.assembly_ref("netstandard");
    let behaviour = m.type_ref(in_assembly(engine), "UnityEngine", "MonoBehaviour");
    let date = m.type_ref(in_assembly(netstd), "System", "DateTime");
    // Row 3 is nested inside row 4: ResolutionScope tag 3 = TypeRef.
    m.type_ref((4 << 2) | 3, "", "Inner");
    m.type_ref(in_assembly(engine), "UnityEngine", "Outer");
    m.type_def(CLASS, "", "Enemy", tref(behaviour), 1);
    m.field("hp", SIG_I4);
    m.field("when", &[0x06, 0x11, tref(date) as u8]);
    m.build()
}

fn files() -> std::collections::HashMap<&'static str, Vec<u8>> {
    [
        ("Assembly-CSharp", game()),
        ("UnityEngine.CoreModule", engine()),
        ("netstandard", facade()),
        ("mscorlib", corlib()),
    ]
    .into_iter()
    .collect()
}

#[test]
fn the_manifest_names_the_assembly_and_what_it_references() {
    let asm = metadata::parse(&game()).unwrap();
    assert_eq!(asm.name, "Assembly-CSharp");
    assert_eq!(asm.references, ["UnityEngine.CoreModule", "netstandard"]);
}

#[test]
fn a_type_reference_carries_the_assembly_it_names() {
    use gamegene_core::{RefScope, TypeRef};
    let asm = metadata::parse(&game()).unwrap();
    assert_eq!(
        asm.type_refs[0],
        TypeRef {
            name: "UnityEngine.MonoBehaviour".into(),
            scope: RefScope::Assembly("UnityEngine.CoreModule".into()),
        }
    );
}

#[test]
fn a_nested_type_reference_is_named_through_its_enclosing_one() {
    use gamegene_core::{RefScope, TypeRef};
    // The enclosing row comes *after* the nested one; naming must not depend
    // on table order.
    let asm = metadata::parse(&game()).unwrap();
    assert_eq!(
        asm.type_refs[2],
        TypeRef {
            name: "UnityEngine.Outer+Inner".into(),
            scope: RefScope::Assembly("UnityEngine.CoreModule".into()),
        }
    );
}

#[test]
fn a_facade_lists_where_it_forwards_each_type() {
    use gamegene_core::RefScope;
    let asm = metadata::parse(&facade()).unwrap();
    assert!(asm.types.is_empty(), "a facade declares nothing");
    assert_eq!(asm.exported.len(), 1);
    assert_eq!(asm.exported[0].name, "System.DateTime");
    assert_eq!(asm.exported[0].scope, RefScope::Assembly("mscorlib".into()));
}

#[test]
fn loading_follows_references_and_lays_out_across_files() {
    let files = files();
    let (set, report) =
        metadata::set::load(&["Assembly-CSharp".into()], |name| files.get(name).cloned());
    assert_eq!(report.roots, [0]);
    assert!(report.missing.is_empty(), "{:?}", report.missing);
    assert!(report.failed.is_empty());
    assert_eq!(set.assemblies().len(), 4);

    let enemy = set.find("Enemy").unwrap();
    let l = layout::of(&set, enemy).unwrap();
    let got: Vec<_> = l
        .fields
        .iter()
        .map(|f| (f.name.as_str(), f.offset, f.size))
        .collect();
    // Header 0x10, then the engine's native pointer, then the game's own.
    // `DateTime` came through `netstandard`'s forwarder into `mscorlib`, and
    // is inline because its base is `System.ValueType` there.
    assert_eq!(
        got,
        [("m_CachedPtr", 0x10, 8), ("hp", 0x18, 4), ("when", 0x20, 8)]
    );
    assert_eq!(l.base_size, 0x18);
    assert_eq!(l.size, 0x28);
    assert_eq!(set.full_name(l.fields[0].declared_by), "UnityEngine.Object");
    assert_eq!(
        set.describe(l.fields[2].declared_by.assembly, &l.fields[2].ty),
        "System.DateTime"
    );
}

#[test]
fn a_missing_file_is_reported_and_the_layout_says_which_one() {
    let mut files = files();
    files.remove("UnityEngine.CoreModule");
    let (set, report) =
        metadata::set::load(&["Assembly-CSharp".into()], |name| files.get(name).cloned());
    assert_eq!(report.missing, ["UnityEngine.CoreModule"]);
    let enemy = set.find("Enemy").unwrap();
    assert_eq!(
        layout::of(&set, enemy),
        Err(LayoutError::MissingAssembly {
            ty: "UnityEngine.MonoBehaviour".into(),
            assembly: "UnityEngine.CoreModule".into(),
        })
    );
}

#[test]
fn each_assembly_is_loaded_once_however_often_it_is_referenced() {
    // Both the facade and the engine reference mscorlib.
    let files = files();
    let mut fetched = Vec::new();
    let (set, _) = metadata::set::load(&["Assembly-CSharp".into()], |name| {
        fetched.push(name.to_string());
        files.get(name).cloned()
    });
    fetched.sort();
    assert_eq!(
        fetched,
        [
            "Assembly-CSharp",
            "UnityEngine.CoreModule",
            "mscorlib",
            "netstandard"
        ]
    );
    assert_eq!(set.assemblies().len(), 4);
}

#[test]
fn a_damaged_multi_assembly_image_errors_or_parses_but_never_panics() {
    // The new tables (AssemblyRef, ExportedType, nested TypeRef scopes) are
    // read from whatever a game ships; a damaged or hostile file must not take
    // the UI down. Every byte flipped once, and every truncation.
    let full = game();
    for at in 0..full.len() {
        let mut bad = full.clone();
        bad[at] ^= 0xFF;
        if let Ok(asm) = metadata::parse(&bad) {
            let set = AssemblySet::from(asm);
            for id in set.ids().collect::<Vec<_>>() {
                let _ = layout::of(&set, id);
            }
        }
    }
    for cut in 0..full.len() {
        let _ = metadata::parse(&full[..cut]);
    }
}
