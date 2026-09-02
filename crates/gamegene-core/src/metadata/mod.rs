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
//! # What is here
//!
//! - [`parse`] walks the container ([`pe`]) and the table stream ([`tables`])
//!   and returns every type: namespace, nesting, base class, attribute flags,
//!   and its fields with their decoded types ([`sig`]).
//! - [`layout`] turns that into memory offsets — the half that makes the names
//!   usable against a live process.
//!
//! Generic types are read but deliberately not laid out; see [`layout`] for
//! why that is a refusal rather than a gap.

pub mod layout;
pub mod pe;
pub mod sig;
pub mod tables;

use crate::error::MetaError;
use sig::SigType;
use std::collections::HashMap;
use tables::{
    Tables, CLASS_LAYOUT, FIELD, FIELD_LAYOUT, FIELD_PTR, GENERIC_PARAM, NESTED_CLASS, TYPE_DEF,
    TYPE_REF,
};

/// A field's `FieldAttributes`. Only the bits this crate acts on are named.
mod field_flags {
    /// Not part of an instance: it lives in the type's static storage, so it
    /// has a process-wide address instead of an offset into an object.
    pub const STATIC: u16 = 0x0010;
    /// A compile-time constant. It occupies **no storage at all**, so it must
    /// be skipped when reproducing an instance layout.
    pub const LITERAL: u16 = 0x0040;
}

/// A type's `TypeAttributes`. Only the bits this crate acts on are named.
mod type_flags {
    pub const LAYOUT_MASK: u32 = 0x0000_0018;
    pub const SEQUENTIAL: u32 = 0x0000_0008;
    pub const EXPLICIT: u32 = 0x0000_0010;
    pub const INTERFACE: u32 = 0x0000_0020;
}

/// Where a `TypeDefOrRef` — a base class, or a type named inside a signature —
/// actually points.
///
/// The three cases are not decoration: they are exactly the three outcomes the
/// layout pass has to distinguish. A [`Def`](TypeLink::Def) can be laid out, an
/// [`External`](TypeLink::External) can only be named, and a
/// [`Spec`](TypeLink::Spec) is an instantiated generic that metadata alone
/// cannot size.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeLink {
    /// A type declared in this same assembly: an index into [`Assembly::types`].
    Def(usize),
    /// A type from another assembly (`System.Object`, `UnityEngine.MonoBehaviour`),
    /// carried as its qualified name because nothing else about it is here.
    External(String),
    /// A `TypeSpec` row: a constructed type such as `Foo<int>`.
    Spec,
}

/// How a type's fields are placed in memory, from its `TypeAttributes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    /// The default, and the hard one: the runtime may place fields in an order
    /// of its choosing.
    Auto,
    /// `[StructLayout(LayoutKind.Sequential)]` — declaration order, padded for
    /// alignment.
    Sequential,
    /// `[StructLayout(LayoutKind.Explicit)]` — every field carries its own
    /// offset in the `FieldLayout` table.
    Explicit,
}

/// One field of a type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    pub name: String,
    /// Raw `FieldAttributes`.
    pub flags: u16,
    /// The decoded field type. `None` means the signature used something this
    /// reader does not decode — the layout pass then refuses the type rather
    /// than assuming a width.
    pub ty: Option<SigType>,
    /// The field's signature, straight from `#Blob`, kept beside the decoded
    /// form so an undecodable one can still be inspected.
    pub signature: Vec<u8>,
    /// An offset from the `FieldLayout` table. Present only under
    /// `[StructLayout(LayoutKind.Explicit)]`, where it overrides all layout
    /// arithmetic.
    pub explicit_offset: Option<u32>,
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
    /// The base class. `None` only for `System.Object` itself and for
    /// interfaces, which extend nothing.
    pub extends: Option<TypeLink>,
    /// Index into [`Assembly::types`] of the type this one is nested inside.
    pub enclosing: Option<usize>,
    /// How many type parameters the type declares. Anything above zero cannot
    /// be laid out from metadata alone.
    pub generic_params: u16,
    /// `[StructLayout(Pack = n)]`: caps every field's alignment. 0 = unset.
    pub packing: u16,
    /// `[StructLayout(Size = n)]`: a floor on the instance size. 0 = unset.
    pub class_size: u32,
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
        self.flags & type_flags::INTERFACE != 0
    }

    /// A struct or enum. Value types are stored **inline** in whatever holds
    /// them and carry no object header, which is why the layout pass has to
    /// tell them from classes before it places a single byte.
    pub fn is_value_type(&self) -> bool {
        matches!(&self.extends, Some(TypeLink::External(n))
            if n == "System.ValueType" || n == "System.Enum")
    }

    /// An enum: one instance field (`value__`) of the underlying integer type,
    /// plus a `const` per member. The layout falls out of the ordinary rules —
    /// this only exists so the UI can say which it is.
    pub fn is_enum(&self) -> bool {
        matches!(&self.extends, Some(TypeLink::External(n)) if n == "System.Enum")
    }

    /// Which of the three placement rules applies to this type.
    pub fn layout_kind(&self) -> LayoutKind {
        match self.flags & type_flags::LAYOUT_MASK {
            type_flags::SEQUENTIAL => LayoutKind::Sequential,
            type_flags::EXPLICIT => LayoutKind::Explicit,
            _ => LayoutKind::Auto,
        }
    }

    /// The fields that actually occupy space in an instance, in declaration
    /// order. **Declaration order is not necessarily memory order** — this is
    /// the input to [`layout`], not its answer.
    pub fn instance_fields(&self) -> impl Iterator<Item = &FieldDef> {
        self.fields.iter().filter(|f| f.is_instance())
    }
}

/// Everything this reader takes out of one assembly.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Assembly {
    /// In metadata order, so a `TypeDef` row number `n` is `types[n - 1]`.
    pub types: Vec<TypeDef>,
    /// Qualified names from the `TypeRef` table, in row order: the types this
    /// assembly mentions but does not declare.
    pub type_refs: Vec<String>,
}

impl Assembly {
    /// The first type whose [`qualified_name`](TypeDef::qualified_name) or bare
    /// name matches, so a user can type `RPGStats` without the namespace.
    pub fn find(&self, name: &str) -> Option<&TypeDef> {
        self.types
            .iter()
            .find(|t| t.qualified_name() == name || t.name == name)
    }

    /// Index of the first type matching `name`, for the APIs that take one.
    pub fn find_index(&self, name: &str) -> Option<usize> {
        self.types
            .iter()
            .position(|t| t.qualified_name() == name || t.name == name)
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

    /// Name a [`TypeLink`] for display.
    pub fn link_name(&self, link: &TypeLink) -> String {
        match link {
            TypeLink::Def(i) => self.full_name(*i),
            TypeLink::External(n) => n.clone(),
            TypeLink::Spec => "<constructed type>".into(),
        }
    }

    /// A C#-shaped name for a decoded field type: `int`, `string`, `Item[]`,
    /// `List<int>`.
    pub fn describe(&self, ty: &SigType) -> String {
        match ty {
            SigType::Void => "void".into(),
            SigType::Bool => "bool".into(),
            SigType::Char => "char".into(),
            SigType::I1 => "sbyte".into(),
            SigType::U1 => "byte".into(),
            SigType::I2 => "short".into(),
            SigType::U2 => "ushort".into(),
            SigType::I4 => "int".into(),
            SigType::U4 => "uint".into(),
            SigType::I8 => "long".into(),
            SigType::U8 => "ulong".into(),
            SigType::R4 => "float".into(),
            SigType::R8 => "double".into(),
            SigType::IntPtr => "nint".into(),
            SigType::UIntPtr => "nuint".into(),
            SigType::Str => "string".into(),
            SigType::Object => "object".into(),
            SigType::TypedByRef => "TypedReference".into(),
            SigType::FnPtr => "delegate*".into(),
            SigType::Class(l) | SigType::ValueType(l) => self.link_name(l),
            SigType::SzArray(e) => format!("{}[]", self.describe(e)),
            SigType::Array { elem, rank } => {
                format!(
                    "{}[{}]",
                    self.describe(elem),
                    ",".repeat((*rank).max(1) as usize - 1)
                )
            }
            SigType::Ptr(e) => format!("{}*", self.describe(e)),
            SigType::Var(n) => format!("!{n}"),
            SigType::MVar(n) => format!("!!{n}"),
            SigType::GenericInst { base, args, .. } => {
                let name = self.link_name(base);
                // `List`1` is how the CLR spells the arity; the readable form
                // puts the arguments where a C# reader expects them.
                let stem = name.split('`').next().unwrap_or(&name).to_string();
                let inner: Vec<_> = args.iter().map(|a| self.describe(a)).collect();
                format!("{stem}<{}>", inner.join(", "))
            }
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

    // The types this assembly only references. Signatures name them by row, so
    // they have to be read before any field type can be decoded.
    let mut type_refs = Vec::with_capacity(tables.rows(TYPE_REF) as usize);
    for row in 1..=tables.rows(TYPE_REF) {
        let name = string_at(streams.strings, tables.cell(TYPE_REF, row, 1)?);
        let ns = string_at(streams.strings, tables.cell(TYPE_REF, row, 2)?);
        type_refs.push(if ns.is_empty() {
            name
        } else {
            format!("{ns}.{name}")
        });
    }

    // Side tables, gathered up front so the main loop is one pass. Each is
    // keyed by the row it annotates, and each is empty in most assemblies.
    let mut explicit: HashMap<u32, u32> = HashMap::new();
    for row in 1..=tables.rows(FIELD_LAYOUT) {
        explicit.insert(
            tables.cell(FIELD_LAYOUT, row, 1)?,
            tables.cell(FIELD_LAYOUT, row, 0)?,
        );
    }
    let mut class_layout: HashMap<u32, (u16, u32)> = HashMap::new();
    for row in 1..=tables.rows(CLASS_LAYOUT) {
        class_layout.insert(
            tables.cell(CLASS_LAYOUT, row, 2)?,
            (
                tables.cell(CLASS_LAYOUT, row, 0)? as u16,
                tables.cell(CLASS_LAYOUT, row, 1)?,
            ),
        );
    }
    let mut generic_params: HashMap<u32, u16> = HashMap::new();
    for row in 1..=tables.rows(GENERIC_PARAM) {
        // Owner is a TypeOrMethodDef coded index: tag 0 is TypeDef, 1 MethodDef.
        let owner = tables.cell(GENERIC_PARAM, row, 2)?;
        if owner & 1 == 0 {
            *generic_params.entry(owner >> 1).or_default() += 1;
        }
    }

    let mut types = Vec::with_capacity(type_rows as usize);
    for row in 1..=type_rows {
        let flags = tables.cell(TYPE_DEF, row, 0)?;
        let name = string_at(streams.strings, tables.cell(TYPE_DEF, row, 1)?);
        let namespace = string_at(streams.strings, tables.cell(TYPE_DEF, row, 2)?);
        let extends = type_link(tables.cell(TYPE_DEF, row, 3)?, &type_refs);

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
            let signature = blob_at(streams.blob, tables.cell(FIELD, field_row, 2)?).to_vec();
            fields.push(FieldDef {
                flags: tables.cell(FIELD, field_row, 0)? as u16,
                name: string_at(streams.strings, tables.cell(FIELD, field_row, 1)?),
                // A signature this reader cannot decode is recorded as such;
                // it must not fail the whole assembly, since every other type
                // in it is still usable.
                ty: sig::field_type(&signature, &type_refs).ok(),
                signature,
                explicit_offset: explicit.get(&field_row).copied(),
            });
        }

        let (packing, class_size) = class_layout.get(&row).copied().unwrap_or((0, 0));
        types.push(TypeDef {
            namespace,
            name,
            flags,
            extends,
            enclosing: None,
            generic_params: generic_params.get(&row).copied().unwrap_or(0),
            packing,
            class_size,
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

    Ok(Assembly { types, type_refs })
}

/// Decode a `TypeDefOrRef` coded index from a table column.
///
/// Zero means "no such type" — an interface, or `System.Object` itself — and is
/// the only value that yields `None`.
fn type_link(coded: u32, type_refs: &[String]) -> Option<TypeLink> {
    let row = (coded >> 2) as usize;
    if row == 0 {
        return None;
    }
    Some(match coded & 0x03 {
        0 => TypeLink::Def(row - 1),
        1 => TypeLink::External(type_refs.get(row - 1).cloned().unwrap_or_default()),
        _ => TypeLink::Spec,
    })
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
/// The prefix is the same compressed unsigned integer the signature grammar
/// uses, so both go through [`sig::compressed_u32`].
fn blob_at(blob: &[u8], index: u32) -> &[u8] {
    let mut at = index as usize;
    let Some(len) = sig::compressed_u32(blob, &mut at) else {
        return &[];
    };
    blob.get(at..at + len as usize).unwrap_or(&[])
}
