//! Reading class and field names out of a managed assembly (`Assembly-CSharp.dll`).
//!
//! Structure dissection can detect that a record is 0x48 bytes wide and that
//! the number at +0x38 looks like an `Int32`. For a Mono/Unity game the real
//! answer is sitting on disk: the assembly is ECMA-335 metadata, and it names
//! every class and field the game has. Reading it turns "field at +0x38, looks
//! like Int32" into `RPGStats.gold`.
//!
//! **This module never opens a file.** It parses a buffer the caller supplies,
//! which is what keeps `gamegene-core` free of OS calls — and, per the
//! ROADMAP's "static metadata, not injection" decision, keeps the feature from
//! adding one byte to the tool's antivirus surface.
//!
//! # Scope of this slice
//!
//! Names only: every type, its namespace, its enclosing type when nested, and
//! its fields with their attribute flags. **Field types and instance offsets
//! are not decoded yet** — that is the harder half (Mono's auto layout may
//! reorder fields, base-class fields come first, and generics cannot be laid
//! out from metadata alone) and it lands next. Nothing here guesses: a field's
//! signature blob is carried through verbatim for that pass to decode.

pub mod pe;
pub mod tables;

use crate::error::MetaError;
use tables::{Tables, FIELD, FIELD_PTR, NESTED_CLASS, TYPE_DEF};

/// A field's `FieldAttributes`. Only the bits this crate acts on are named.
mod field_flags {
    /// Not part of an instance: it lives in the type's static storage, so it
    /// has a process-wide address instead of an offset into an object.
    pub const STATIC: u16 = 0x0010;
    /// A compile-time constant. It occupies **no storage at all**, so it must
    /// be skipped when reproducing an instance layout.
    pub const LITERAL: u16 = 0x0040;
}

/// One field of a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    /// Raw `FieldAttributes`.
    pub flags: u16,
    /// The field's signature, straight from `#Blob`. Decoding it into a type
    /// is the next slice's job; carrying it now means that pass does not have
    /// to re-walk the tables.
    pub signature: Vec<u8>,
}

impl FieldDef {
    /// Static fields have one address for the whole process — the thing a
    /// cheat table most wants, since it survives a restart without a pointer
    /// chain.
    pub fn is_static(&self) -> bool {
        self.flags & field_flags::STATIC != 0
    }

    /// A `const`. It has no storage, so it never appears in an instance and
    /// must not consume an offset when the layout is computed.
    pub fn is_literal(&self) -> bool {
        self.flags & field_flags::LITERAL != 0
    }

    /// Whether this field takes up room in an instance of its type.
    pub fn is_instance(&self) -> bool {
        !self.is_static() && !self.is_literal()
    }
}

/// One type (class, struct, interface or enum) declared in the assembly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeDef {
    pub namespace: String,
    pub name: String,
    /// Raw `TypeAttributes`.
    pub flags: u32,
    /// Index into [`Assembly::types`] of the type this one is nested inside.
    pub enclosing: Option<usize>,
    pub fields: Vec<FieldDef>,
}

impl TypeDef {
    /// `Namespace.Name` for a top-level type; the bare name for a nested one,
    /// whose full path needs [`Assembly::full_name`] to walk its parents.
    pub fn qualified_name(&self) -> String {
        if self.namespace.is_empty() {
            self.name.clone()
        } else {
            format!("{}.{}", self.namespace, self.name)
        }
    }

    /// Interfaces declare no storage, so dissection should never offer one.
    pub fn is_interface(&self) -> bool {
        self.flags & 0x0000_0020 != 0
    }

    /// The fields that actually occupy space in an instance, in declaration
    /// order. **Declaration order is not memory order** under Mono's default
    /// auto layout — this is the input to the layout pass, not its answer.
    pub fn instance_fields(&self) -> impl Iterator<Item = &FieldDef> {
        self.fields.iter().filter(|f| f.is_instance())
    }
}

/// Everything this slice reads out of one assembly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assembly {
    /// In metadata order, so a `TypeDef` row number `n` is `types[n - 1]`.
    pub types: Vec<TypeDef>,
}

impl Assembly {
    /// The first type whose [`qualified_name`](TypeDef::qualified_name) or bare
    /// name matches, so a user can type `RPGStats` without the namespace.
    pub fn find(&self, name: &str) -> Option<&TypeDef> {
        self.types
            .iter()
            .find(|t| t.qualified_name() == name || t.name == name)
    }

    /// The full path of a type, walking out through any enclosing types:
    /// `Some.Space.Outer+Inner`, the same shape .NET itself prints.
    pub fn full_name(&self, index: usize) -> String {
        let Some(t) = self.types.get(index) else {
            return String::new();
        };
        match t.enclosing {
            // A cycle would loop forever; metadata should never contain one,
            // but a malformed file must not hang the UI.
            Some(parent) if parent != index => {
                format!("{}+{}", self.full_name(parent), t.name)
            }
            _ => t.qualified_name(),
        }
    }
}

/// Parse a managed assembly image into its types and fields.
///
/// `image` is the whole `.dll` as bytes. Native DLLs and non-PE files are
/// rejected with [`MetaError`] rather than parsed into nonsense.
pub fn parse(image: &[u8]) -> Result<Assembly, MetaError> {
    let streams = pe::streams(image)?;
    let tables = Tables::parse(streams.tables)?;

    let type_rows = tables.rows(TYPE_DEF);
    let field_rows = tables.rows(FIELD);

    let mut types = Vec::with_capacity(type_rows as usize);
    for row in 1..=type_rows {
        let flags = tables.cell(TYPE_DEF, row, 0)?;
        let name = string_at(streams.strings, tables.cell(TYPE_DEF, row, 1)?);
        let namespace = string_at(streams.strings, tables.cell(TYPE_DEF, row, 2)?);

        // A type owns the run of Field rows from its own FieldList up to the
        // next type's — the tables have no per-type count, only these
        // boundaries, so the last type runs to the end of the Field table.
        let first = tables.cell(TYPE_DEF, row, 4)?;
        let last = if row < type_rows {
            tables.cell(TYPE_DEF, row + 1, 4)?
        } else {
            field_rows + 1
        };

        let mut fields = Vec::new();
        for i in first..last.max(first) {
            // An assembly written by an edit-and-continue compiler puts a
            // FieldPtr indirection table in front of Field; when it is absent
            // (every shipped assembly) the index is already the Field row.
            let field_row = if tables.rows(FIELD_PTR) > 0 {
                tables.cell(FIELD_PTR, i, 0)?
            } else {
                i
            };
            if field_row == 0 || field_row > field_rows {
                continue;
            }
            fields.push(FieldDef {
                flags: tables.cell(FIELD, field_row, 0)? as u16,
                name: string_at(streams.strings, tables.cell(FIELD, field_row, 1)?),
                signature: blob_at(streams.blob, tables.cell(FIELD, field_row, 2)?).to_vec(),
            });
        }

        types.push(TypeDef {
            namespace,
            name,
            flags,
            enclosing: None,
            fields,
        });
    }

    // NestedClass maps inner type -> outer type. Resolved in a second pass
    // because a nested type can be declared before its enclosing one.
    for row in 1..=tables.rows(NESTED_CLASS) {
        let inner = tables.cell(NESTED_CLASS, row, 0)? as usize;
        let outer = tables.cell(NESTED_CLASS, row, 1)? as usize;
        if inner >= 1 && outer >= 1 && inner <= types.len() && outer <= types.len() {
            types[inner - 1].enclosing = Some(outer - 1);
        }
    }

    Ok(Assembly { types })
}

/// Read a NUL-terminated UTF-8 string out of `#Strings`.
///
/// Lossy on purpose: a stray byte in a name must not fail the whole parse, and
/// names here are for display — the offsets that matter are computed from the
/// tables, not from the text.
fn string_at(strings: &[u8], index: u32) -> String {
    let at = index as usize;
    let Some(rest) = strings.get(at..) else {
        return String::new();
    };
    let end = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).into_owned()
}

/// Read one length-prefixed run out of `#Blob`.
///
/// The prefix is ECMA-335's compressed unsigned integer: the top bits of the
/// first byte say whether the length is 1, 2 or 4 bytes wide.
fn blob_at(blob: &[u8], index: u32) -> &[u8] {
    let at = index as usize;
    let Some(rest) = blob.get(at..) else {
        return &[];
    };
    let Some(&first) = rest.first() else {
        return &[];
    };
    let (len, head) = if first & 0x80 == 0 {
        (first as usize, 1)
    } else if first & 0xC0 == 0x80 {
        match rest.get(1) {
            Some(&b1) => ((((first & 0x3F) as usize) << 8) | b1 as usize, 2),
            None => return &[],
        }
    } else if first & 0xE0 == 0xC0 {
        match (rest.get(1), rest.get(2), rest.get(3)) {
            (Some(&b1), Some(&b2), Some(&b3)) => (
                (((first & 0x1F) as usize) << 24)
                    | ((b1 as usize) << 16)
                    | ((b2 as usize) << 8)
                    | b3 as usize,
                4,
            ),
            _ => return &[],
        }
    } else {
        return &[];
    };
    rest.get(head..head + len).unwrap_or(&[])
}
