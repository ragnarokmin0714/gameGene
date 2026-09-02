//! Where each field of a type actually sits in memory.
//!
//! Names alone do not let a cheat table read `RPGStats.gold`; an offset does.
//! This module reproduces the arithmetic the Mono runtime performs when it
//! lays out a class, so a field can be read out of a live instance without
//! injecting anything into the game — the "static metadata, not injection"
//! decision in the ROADMAP.
//!
//! # The rules being reproduced
//!
//! - A **class instance** starts with an object header: a vtable pointer and a
//!   sync block, [`OBJECT_HEADER`] bytes on a 64-bit runtime. Its base class's
//!   fields come next, then its own — which is why the whole base chain has to
//!   be resolvable before a single offset is known.
//! - A **value type** (struct, enum) has no header and is stored inline in
//!   whatever holds it. Offsets reported for one are relative to the struct
//!   itself.
//! - Each field is aligned to its own width, unless `[StructLayout(Pack = n)]`
//!   caps it. A reference field — `string`, any class, any array — is one
//!   pointer wide whatever it points at.
//! - `static` and `const` fields take no slot at all ([`FieldDef::is_instance`]).
//!
//! # The one thing metadata does not settle
//!
//! Mono's default is *auto* layout, and its GC-aware variant groups the fields
//! the collector traces ahead of the rest to speed up scanning. Whether that
//! variant is active is a property of the **runtime build**, not of the
//! assembly — nothing in the file says which one laid out the object. So it is
//! an option here, not a guess: [`LayoutOptions::reference_first`] defaults to
//! declaration order, and flipping it reproduces the grouped form. The two
//! agree for every type whose fields are all references or all primitives, and
//! disagree exactly where a mixed type would; when they disagree, the way to
//! settle it is the check the ROADMAP already calls for — dissect a struct with
//! one field whose value a scan already found, and see which order predicts it.
//!
//! Everything this module cannot derive is a [`LayoutError`], never a guess.

use crate::error::LayoutError;
use crate::metadata::sig::{SigType, POINTER};
use crate::metadata::{Assembly, LayoutKind, TypeLink};

/// The header on every class instance: vtable pointer + sync block. A value
/// type has none.
pub const OBJECT_HEADER: u64 = 2 * POINTER;

/// How deep a struct-in-struct chain is followed when deciding whether a field
/// contains a traced reference. Real code nests a handful deep; the cap only
/// stops a malformed file from recursing without end.
const MAX_REF_DEPTH: u32 = 32;

/// One field, placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldSlot {
    pub name: String,
    pub ty: SigType,
    /// Offset from the start of the object (a class) or of the value (a struct).
    pub offset: u64,
    /// Bytes this field occupies. A reference is [`POINTER`] wide; an inline
    /// struct is its own size.
    pub size: u64,
    /// Index into [`Assembly::types`] of the type that declares the field,
    /// which for an inherited field is a base class, not the type asked about.
    pub declared_by: usize,
    /// Whether the field came from a base class.
    pub inherited: bool,
}

/// A type's complete instance layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Index into [`Assembly::types`] of the type described.
    pub type_index: usize,
    /// How far the instance extends: the last field's end, rounded up to
    /// [`align`](Layout::align), and the header included for a class. The
    /// allocator may round the *allocation* further; that changes no offset.
    pub size: u64,
    /// The widest alignment any field needs. A class's header is already
    /// pointer-aligned, so only fields raise this.
    pub align: u64,
    /// Bytes before this type's own first field — the header plus every base
    /// class's fields. Also where a base-class-relative offset ends and this
    /// type's own storage begins.
    pub base_size: u64,
    /// Every instance field, inherited ones included, in **memory order**.
    pub fields: Vec<FieldSlot>,
}

impl Layout {
    /// The field at exactly this offset, for turning a dissection row into a
    /// name.
    pub fn field_at(&self, offset: u64) -> Option<&FieldSlot> {
        self.fields.iter().find(|f| f.offset == offset)
    }

    /// The field whose extent covers this offset, for an address that lands
    /// inside an inline struct rather than at its start.
    pub fn field_covering(&self, offset: u64) -> Option<&FieldSlot> {
        self.fields
            .iter()
            .find(|f| offset >= f.offset && offset < f.offset + f.size.max(1))
    }
}

/// Knobs for the one rule metadata does not settle. See the module docs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayoutOptions {
    /// Reproduce Mono's **GC-aware auto layout**: place the fields the
    /// collector traces first, then the rest. Off by default, which is plain
    /// declaration order. Ignored for sequential and explicit layout, which
    /// the runtime is not free to reorder.
    pub reference_first: bool,
}

/// Lay out the type at `index` in declaration order.
pub fn of(asm: &Assembly, index: usize) -> Result<Layout, LayoutError> {
    of_with(asm, index, LayoutOptions::default())
}

/// Lay out the type at `index` under explicit [`LayoutOptions`].
pub fn of_with(
    asm: &Assembly,
    index: usize,
    options: LayoutOptions,
) -> Result<Layout, LayoutError> {
    Ctx {
        asm,
        options,
        stack: Vec::new(),
    }
    .layout(index)
}

/// Recursion state: a value type's fields can be other value types, so laying
/// out one type means laying out others, and a malformed file could make that
/// cycle.
struct Ctx<'a> {
    asm: &'a Assembly,
    options: LayoutOptions,
    stack: Vec<usize>,
}

impl Ctx<'_> {
    fn layout(&mut self, index: usize) -> Result<Layout, LayoutError> {
        let t = self
            .asm
            .types
            .get(index)
            .ok_or(LayoutError::NoSuchType(index))?;
        let name = self.asm.full_name(index);

        if t.is_interface() {
            return Err(LayoutError::Interface(name));
        }
        if t.generic_params > 0 {
            return Err(LayoutError::Generic(name));
        }
        if self.stack.contains(&index) {
            return Err(LayoutError::Cycle(name));
        }
        self.stack.push(index);
        let result = self.layout_inner(index, &name);
        self.stack.pop();
        result
    }

    fn layout_inner(&mut self, index: usize, name: &str) -> Result<Layout, LayoutError> {
        let t = &self.asm.types[index];
        let is_value = t.is_value_type();

        // --- What comes before this type's own fields ------------------------
        let (base_size, mut fields, mut align) = if is_value {
            // A struct is stored inline and inherits nothing: `System.ValueType`
            // contributes no storage.
            (0u64, Vec::new(), 1u64)
        } else {
            match &t.extends {
                // `System.Object` itself, or a type that extends it: the header
                // is all that precedes the fields. Alignment starts at 1 and is
                // raised by the fields — the header is already pointer-aligned,
                // so it constrains nothing, and a pointer floor here would push
                // a derived `byte` past its base's padding instead of into it.
                None => (OBJECT_HEADER, Vec::new(), 1),
                Some(TypeLink::External(n)) if n == "System.Object" => {
                    (OBJECT_HEADER, Vec::new(), 1)
                }
                // The wall this feature keeps hitting in a Unity game: a
                // `MonoBehaviour` subclass inherits fields from an assembly
                // that is not this one, so its own fields' offsets are unknown
                // until that assembly is read too.
                Some(TypeLink::External(n)) => return Err(LayoutError::UnknownBase(n.clone())),
                Some(TypeLink::Spec) => {
                    return Err(LayoutError::Generic(format!("base of `{name}`")))
                }
                Some(TypeLink::Def(base)) => {
                    let base = *base;
                    let b = self.layout(base)?;
                    let mut inherited = b.fields;
                    for f in &mut inherited {
                        f.inherited = true;
                    }
                    (b.size, inherited, b.align)
                }
            }
        };

        let t = &self.asm.types[index];
        let packing = if t.packing > 0 {
            t.packing as u64
        } else {
            u64::MAX
        };

        // --- Place this type's own fields ------------------------------------
        let own: Vec<_> = t.fields.iter().filter(|f| f.is_instance()).collect();
        let mut end = base_size;

        if t.layout_kind() == LayoutKind::Explicit {
            // `[FieldOffset]` decides everything; the only arithmetic left is
            // the header a class still carries in front of the declared offsets.
            for f in &own {
                let ty =
                    f.ty.clone()
                        .ok_or_else(|| LayoutError::Undecodable(f.name.clone()))?;
                let (size, natural) = self.size_of(&ty, &f.name)?;
                // The offsets are the author's, but the instance still ends on
                // the widest field's alignment.
                align = align.max(natural.min(packing).max(1));
                let at = f
                    .explicit_offset
                    .ok_or_else(|| LayoutError::MissingOffset(name.into(), f.name.clone()))?
                    as u64
                    + base_size;
                end = end.max(at + size);
                fields.push(FieldSlot {
                    name: f.name.clone(),
                    ty,
                    offset: at,
                    size,
                    declared_by: index,
                    inherited: false,
                });
            }
        } else {
            // Auto layout may run twice: references first, then everything
            // else. One pass is plain declaration order.
            let grouped =
                self.options.reference_first && t.layout_kind() == LayoutKind::Auto && !is_value;
            let passes = if grouped { 2 } else { 1 };

            for pass in 0..passes {
                for f in &own {
                    let ty =
                        f.ty.clone()
                            .ok_or_else(|| LayoutError::Undecodable(f.name.clone()))?;
                    if grouped && self.traces_references(&ty, 0) != (pass == 0) {
                        continue;
                    }
                    let (size, natural) = self.size_of(&ty, &f.name)?;
                    let a = natural.min(packing).max(1);
                    end = end.div_ceil(a) * a;
                    fields.push(FieldSlot {
                        name: f.name.clone(),
                        ty,
                        offset: end,
                        size,
                        declared_by: index,
                        inherited: false,
                    });
                    end += size;
                    align = align.max(a);
                }
            }
        }

        // --- Round out the instance -----------------------------------------
        let mut size = end.div_ceil(align) * align;
        if t.class_size > 0 {
            // `[StructLayout(Size = n)]` is a floor, and for a class it is a
            // floor on the fields, not on the header in front of them.
            size = size.max(t.class_size as u64 + base_size);
        }
        // An empty struct is still one byte, so that an array of them has
        // distinct elements.
        if is_value && size == 0 {
            size = 1;
        }

        // Base fields are already at lower offsets, but the reference-first
        // pass can place a later-declared field earlier, so sort rather than
        // claim an order the arithmetic does not guarantee.
        fields.sort_by_key(|f| f.offset);

        Ok(Layout {
            type_index: index,
            size,
            align,
            base_size,
            fields,
        })
    }

    /// Size and natural alignment of one field's type.
    fn size_of(&mut self, ty: &SigType, field: &str) -> Result<(u64, u64), LayoutError> {
        if let Some(sa) = ty.simple_size() {
            return Ok(sa);
        }
        match ty {
            // An inline struct or enum: its size is its own layout, so this is
            // where the recursion happens.
            SigType::ValueType(TypeLink::Def(i)) => {
                let l = self.layout(*i)?;
                Ok((l.size, l.align))
            }
            SigType::ValueType(TypeLink::External(n)) => Err(LayoutError::UnknownFieldType {
                field: field.into(),
                ty: n.clone(),
            }),
            _ => Err(LayoutError::Generic(format!("type of field `{field}`"))),
        }
    }

    /// Whether a field holds anything the collector traces — directly, or
    /// inside an inline struct.
    ///
    /// Only consulted for [`LayoutOptions::reference_first`]; a type it cannot
    /// resolve is reported as reference-free, since the placement pass that
    /// follows raises the real error.
    fn traces_references(&mut self, ty: &SigType, depth: u32) -> bool {
        if ty.is_gc_reference() {
            return true;
        }
        if depth >= MAX_REF_DEPTH {
            return false;
        }
        match ty {
            SigType::ValueType(TypeLink::Def(i)) => {
                let Some(t) = self.asm.types.get(*i) else {
                    return false;
                };
                // A struct that contained itself would loop; the depth cap and
                // the cycle check in `layout` both stop that.
                t.fields
                    .iter()
                    .filter(|f| f.is_instance())
                    .filter_map(|f| f.ty.as_ref())
                    .any(|inner| self.traces_references(&inner.clone(), depth + 1))
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::{FieldDef, TypeDef};

    /// The layout pass takes an [`Assembly`], not an image, so these tests
    /// build one directly — a PE fixture would only obscure what is under test.
    fn field(name: &str, ty: SigType) -> FieldDef {
        FieldDef {
            name: name.into(),
            flags: 0x0006, // public
            ty: Some(ty),
            signature: Vec::new(),
            explicit_offset: None,
        }
    }

    fn class(name: &str, base: Option<TypeLink>, fields: Vec<FieldDef>) -> TypeDef {
        TypeDef {
            namespace: String::new(),
            name: name.into(),
            flags: 0x0010_0001,
            extends: Some(base.unwrap_or(TypeLink::External("System.Object".into()))),
            enclosing: None,
            generic_params: 0,
            packing: 0,
            class_size: 0,
            fields,
        }
    }

    fn value_type(name: &str, fields: Vec<FieldDef>) -> TypeDef {
        TypeDef {
            extends: Some(TypeLink::External("System.ValueType".into())),
            ..class(name, None, fields)
        }
    }

    fn asm(types: Vec<TypeDef>) -> Assembly {
        Assembly {
            types,
            type_refs: Vec::new(),
        }
    }

    fn offsets(l: &Layout) -> Vec<(String, u64)> {
        l.fields
            .iter()
            .map(|f| (f.name.clone(), f.offset))
            .collect()
    }

    #[test]
    fn a_class_starts_its_fields_after_the_object_header() {
        let a = asm(vec![class(
            "Player",
            None,
            vec![field("gold", SigType::I4), field("hp", SigType::I4)],
        )]);
        let l = of(&a, 0).unwrap();
        assert_eq!(l.base_size, OBJECT_HEADER);
        assert_eq!(offsets(&l), [("gold".into(), 16), ("hp".into(), 20)]);
        assert_eq!(l.size, 24);
    }

    #[test]
    fn fields_are_padded_to_their_own_alignment() {
        // byte, then long: the long cannot start at 17.
        let a = asm(vec![class(
            "Rec",
            None,
            vec![
                field("flag", SigType::U1),
                field("id", SigType::I8),
                field("small", SigType::U2),
            ],
        )]);
        let l = of(&a, 0).unwrap();
        assert_eq!(
            offsets(&l),
            [("flag".into(), 16), ("id".into(), 24), ("small".into(), 32)]
        );
        // Rounded out to the widest field's alignment, or an array of these
        // would misalign every element after the first.
        assert_eq!(l.size, 40);
    }

    #[test]
    fn a_reference_field_is_one_pointer_whatever_it_points_at() {
        // The mistake that would skew everything after it: a `string` field is
        // not the string's characters.
        let a = asm(vec![
            class(
                "Item",
                None,
                vec![field("a", SigType::I8), field("b", SigType::I8)],
            ),
            class(
                "Bag",
                None,
                vec![
                    field("name", SigType::Str),
                    field("item", SigType::Class(TypeLink::Def(0))),
                    field("count", SigType::I4),
                ],
            ),
        ]);
        let l = of(&a, 1).unwrap();
        assert_eq!(
            offsets(&l),
            [
                ("name".into(), 16),
                ("item".into(), 24),
                ("count".into(), 32)
            ]
        );
        assert_eq!(l.fields[1].size, POINTER, "a class field holds a reference");
    }

    #[test]
    fn a_struct_field_is_stored_inline_and_carries_no_header() {
        let a = asm(vec![
            value_type(
                "Vec2",
                vec![field("x", SigType::R4), field("y", SigType::R4)],
            ),
            class(
                "Body",
                None,
                vec![
                    field("pos", SigType::ValueType(TypeLink::Def(0))),
                    field("mass", SigType::R4),
                ],
            ),
        ]);
        let v = of(&a, 0).unwrap();
        assert_eq!(v.base_size, 0, "a value type has no object header");
        assert_eq!(v.size, 8);

        let b = of(&a, 1).unwrap();
        assert_eq!(offsets(&b), [("pos".into(), 16), ("mass".into(), 24)]);
        assert_eq!(b.fields[0].size, 8, "the struct is inline, not a pointer");
    }

    #[test]
    fn base_class_fields_come_first_and_derived_ones_follow() {
        let a = asm(vec![
            class("Base", None, vec![field("id", SigType::I4)]),
            class(
                "Derived",
                Some(TypeLink::Def(0)),
                vec![field("extra", SigType::I4)],
            ),
        ]);
        let l = of(&a, 1).unwrap();
        assert_eq!(offsets(&l), [("id".into(), 16), ("extra".into(), 20)]);
        assert!(l.fields[0].inherited);
        assert_eq!(l.fields[0].declared_by, 0);
        assert!(!l.fields[1].inherited);
        assert_eq!(
            l.base_size, 20,
            "the derived field packs against the base's fields, not past its padding"
        );
    }

    #[test]
    fn static_and_const_fields_take_no_slot() {
        let mut fields = vec![
            field("gold", SigType::I4),
            field("shared", SigType::I4),
            field("MAX", SigType::I4),
        ];
        fields[1].flags |= 0x0010; // static
        fields[2].flags |= 0x0040; // literal
        let a = asm(vec![class("Player", None, fields)]);
        let l = of(&a, 0).unwrap();
        assert_eq!(offsets(&l), [("gold".into(), 16)]);
        assert_eq!(l.size, 20);
    }

    #[test]
    fn packing_caps_alignment_without_changing_field_sizes() {
        let mut t = class(
            "Packed",
            None,
            vec![field("flag", SigType::U1), field("id", SigType::I8)],
        );
        t.packing = 1;
        let a = asm(vec![t]);
        let l = of(&a, 0).unwrap();
        assert_eq!(offsets(&l), [("flag".into(), 16), ("id".into(), 17)]);
        assert_eq!(l.size, 25);
    }

    #[test]
    fn explicit_layout_uses_the_declared_offsets_and_may_overlap() {
        let mut t = class(
            "Union",
            None,
            vec![field("asInt", SigType::I4), field("asFloat", SigType::R4)],
        );
        t.flags |= 0x0000_0010; // explicit layout
        t.fields[0].explicit_offset = Some(0);
        t.fields[1].explicit_offset = Some(0);
        let a = asm(vec![t]);
        let l = of(&a, 0).unwrap();
        // Both start at the same place: that is what a union is for, and the
        // reader must report it rather than "correcting" the overlap.
        assert_eq!(offsets(&l), [("asInt".into(), 16), ("asFloat".into(), 16)]);
        assert_eq!(l.size, 20);
    }

    #[test]
    fn explicit_layout_without_an_offset_is_an_error_not_a_zero() {
        let mut t = class("Union", None, vec![field("asInt", SigType::I4)]);
        t.flags |= 0x0000_0010;
        let a = asm(vec![t]);
        assert_eq!(
            of(&a, 0),
            Err(LayoutError::MissingOffset("Union".into(), "asInt".into()))
        );
    }

    #[test]
    fn gc_aware_layout_groups_reference_fields_ahead_of_the_rest() {
        // The one rule metadata does not settle, so both answers are available
        // and neither is silent.
        let a = asm(vec![class(
            "Mixed",
            None,
            vec![
                field("count", SigType::I4),
                field("name", SigType::Str),
                field("level", SigType::I4),
            ],
        )]);
        assert_eq!(
            offsets(&of(&a, 0).unwrap()),
            [
                ("count".into(), 16),
                ("name".into(), 24),
                ("level".into(), 32)
            ]
        );

        let grouped = of_with(
            &a,
            0,
            LayoutOptions {
                reference_first: true,
            },
        )
        .unwrap();
        assert_eq!(
            offsets(&grouped),
            [
                ("name".into(), 16),
                ("count".into(), 24),
                ("level".into(), 28)
            ]
        );
    }

    #[test]
    fn a_struct_holding_a_reference_is_grouped_with_the_references() {
        let a = asm(vec![
            value_type("Holder", vec![field("text", SigType::Str)]),
            class(
                "Row",
                None,
                vec![
                    field("n", SigType::I4),
                    field("held", SigType::ValueType(TypeLink::Def(0))),
                ],
            ),
        ]);
        let l = of_with(
            &a,
            1,
            LayoutOptions {
                reference_first: true,
            },
        )
        .unwrap();
        assert_eq!(offsets(&l), [("held".into(), 16), ("n".into(), 24)]);
    }

    #[test]
    fn an_enum_field_is_as_wide_as_its_underlying_type() {
        let mut e = value_type("Rarity", vec![field("value__", SigType::U1)]);
        e.extends = Some(TypeLink::External("System.Enum".into()));
        let a = asm(vec![
            e,
            class(
                "Item",
                None,
                vec![
                    field("rarity", SigType::ValueType(TypeLink::Def(0))),
                    field("id", SigType::I4),
                ],
            ),
        ]);
        assert!(a.types[0].is_enum());
        let l = of(&a, 1).unwrap();
        assert_eq!(offsets(&l), [("rarity".into(), 16), ("id".into(), 20)]);
        assert_eq!(l.fields[0].size, 1);
    }

    #[test]
    fn a_base_class_from_another_assembly_is_refused_by_name() {
        // Every MonoBehaviour subclass in a Unity game lands here, so the
        // message has to say which base is missing, not just "cannot".
        let a = asm(vec![class(
            "Enemy",
            Some(TypeLink::External("UnityEngine.MonoBehaviour".into())),
            vec![field("hp", SigType::I4)],
        )]);
        assert_eq!(
            of(&a, 0),
            Err(LayoutError::UnknownBase("UnityEngine.MonoBehaviour".into()))
        );
    }

    #[test]
    fn an_external_struct_field_is_refused_rather_than_assumed() {
        let a = asm(vec![class(
            "Body",
            None,
            vec![field(
                "pos",
                SigType::ValueType(TypeLink::External("UnityEngine.Vector3".into())),
            )],
        )]);
        assert_eq!(
            of(&a, 0),
            Err(LayoutError::UnknownFieldType {
                field: "pos".into(),
                ty: "UnityEngine.Vector3".into()
            })
        );
    }

    #[test]
    fn generic_types_and_generic_fields_are_refused() {
        let mut g = class("Box", None, vec![field("item", SigType::Var(0))]);
        g.generic_params = 1;
        let a = asm(vec![
            g,
            class("User", None, vec![field("b", SigType::Var(0))]),
        ]);
        assert_eq!(of(&a, 0), Err(LayoutError::Generic("Box".into())));
        assert!(matches!(of(&a, 1), Err(LayoutError::Generic(_))));
    }

    #[test]
    fn an_undecodable_signature_stops_the_type_instead_of_shifting_it() {
        let mut t = class("Odd", None, vec![field("x", SigType::I4)]);
        t.fields[0].ty = None;
        let a = asm(vec![t]);
        assert_eq!(of(&a, 0), Err(LayoutError::Undecodable("x".into())));
    }

    #[test]
    fn a_value_type_that_contains_itself_is_caught_rather_than_recursed() {
        let a = asm(vec![value_type(
            "Loop",
            vec![field("me", SigType::ValueType(TypeLink::Def(0)))],
        )]);
        assert_eq!(of(&a, 0), Err(LayoutError::Cycle("Loop".into())));
    }

    #[test]
    fn interfaces_and_missing_indexes_are_named_as_such() {
        let mut i = class("IThing", None, vec![]);
        i.flags |= 0x0000_0020;
        let a = asm(vec![i]);
        assert_eq!(of(&a, 0), Err(LayoutError::Interface("IThing".into())));
        assert_eq!(of(&a, 9), Err(LayoutError::NoSuchType(9)));
    }

    #[test]
    fn an_empty_struct_still_occupies_a_byte() {
        let a = asm(vec![value_type("Unit", vec![])]);
        assert_eq!(of(&a, 0).unwrap().size, 1);
    }

    #[test]
    fn a_declared_size_is_a_floor_on_the_fields() {
        let mut t = value_type("Fixed", vec![field("x", SigType::I4)]);
        t.class_size = 16;
        let a = asm(vec![t]);
        assert_eq!(of(&a, 0).unwrap().size, 16);
    }

    #[test]
    fn a_placed_field_can_be_found_by_offset() {
        let a = asm(vec![
            value_type(
                "Vec2",
                vec![field("x", SigType::R4), field("y", SigType::R4)],
            ),
            class(
                "Body",
                None,
                vec![field("pos", SigType::ValueType(TypeLink::Def(0)))],
            ),
        ]);
        let l = of(&a, 1).unwrap();
        assert_eq!(l.field_at(16).unwrap().name, "pos");
        assert!(
            l.field_at(20).is_none(),
            "20 is inside `pos`, not its start"
        );
        assert_eq!(l.field_covering(20).unwrap().name, "pos");
        assert!(l.field_covering(64).is_none());
    }
}
