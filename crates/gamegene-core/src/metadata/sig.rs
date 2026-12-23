//! Decoding a field's signature blob into a type.
//!
//! Slice 1 carried each field's signature through verbatim. That blob is the
//! only place metadata records *what a field is*: the `Field` table row says
//! `gold`, and the blob says `int`. Without it the layout pass cannot size a
//! single field, so this is the step that has to come first.
//!
//! A field signature is tiny — `FIELD CustomMod* Type` — but `Type` is a small
//! recursive grammar (`ELEMENT_TYPE_*`, ECMA-335 II.23.1.16) that can nest
//! arrays, pointers and generic instantiations, so it is parsed rather than
//! pattern-matched.
//!
//! **Sizes here are the ones layout needs, not the ones C# documents.** A
//! `string` field is a *reference*: it occupies eight bytes in the object and
//! the characters live elsewhere. The same is true of every class, array and
//! delegate. Only value types are stored inline, and those are the ones this
//! module cannot size alone — it names the target and leaves the recursion to
//! [`super::layout`].

use crate::constants::POINTER_SIZE;
use crate::error::MetaError;
use crate::metadata::TypeLink;

/// Pointer width, as a size in the layout arithmetic. GameGene is 64-bit only.
pub const POINTER: u64 = POINTER_SIZE as u64;

/// How many types one signature may nest. Compiled code stays in single
/// digits; without a limit, a file that nests a hundred thousand arrays in one
/// blob overflows the stack, which no caller can catch.
const MAX_DEPTH: usize = 64;

/// A field's type, as far as metadata describes it.
///
/// Element types that cannot appear in a field signature (`ELEMENT_TYPE_BYREF`,
/// sentinels, the `MODIFIER` bits) are rejected rather than represented.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigType {
    Void,
    Bool,
    Char,
    I1,
    U1,
    I2,
    U2,
    I4,
    U4,
    I8,
    U8,
    R4,
    R8,
    /// `nint` / `nuint`: pointer-width integers.
    IntPtr,
    UIntPtr,
    /// A reference to a `System.String`.
    Str,
    /// A reference to a `System.Object`.
    Object,
    /// `TypedReference` — a runtime-internal pair of pointers.
    TypedByRef,
    /// A reference to an instance of a class. Pointer-sized, whatever the
    /// class contains.
    Class(TypeLink),
    /// A struct or enum, stored **inline**: its own size, not a pointer.
    ValueType(TypeLink),
    /// `T[]`, a reference to an array object.
    SzArray(Box<SigType>),
    /// A multi-dimensional array. Also a reference; the rank is kept for
    /// display only.
    Array {
        elem: Box<SigType>,
        rank: u32,
    },
    /// An unmanaged pointer. Pointer-sized, but not a GC reference.
    Ptr(Box<SigType>),
    /// A function pointer. The method signature that follows it is not decoded
    /// — a field signature ends here, and the width is a pointer either way.
    FnPtr,
    /// `List<int>`: a generic instantiation. `value_type` separates a generic
    /// struct (inline, and un-layoutable from metadata) from a generic class
    /// (a plain reference, which lays out fine).
    GenericInst {
        value_type: bool,
        base: TypeLink,
        args: Vec<SigType>,
    },
    /// `!0` — a type parameter of the declaring type.
    Var(u32),
    /// `!!0` — a type parameter of the declaring method.
    MVar(u32),
}

impl SigType {
    /// Whether the field holds a pointer the garbage collector traces.
    ///
    /// This is the input to Mono's GC-aware auto layout, which groups such
    /// fields first — see [`super::layout`]. An unmanaged `Ptr` is pointer-
    /// sized but *not* traced, so it does not belong in the first group.
    pub fn is_gc_reference(&self) -> bool {
        matches!(
            self,
            SigType::Str
                | SigType::Object
                | SigType::Class(_)
                | SigType::SzArray(_)
                | SigType::Array { .. }
        ) || matches!(
            self,
            SigType::GenericInst {
                value_type: false,
                ..
            }
        )
    }

    /// Size and alignment in bytes, for every type that does not need another
    /// type's layout to answer.
    ///
    /// `None` means "ask the layout pass": an inline value type, or a generic
    /// parameter that has no size until it is instantiated.
    pub fn simple_size(&self) -> Option<(u64, u64)> {
        let s = match self {
            SigType::Bool | SigType::I1 | SigType::U1 => 1,
            SigType::Char | SigType::I2 | SigType::U2 => 2,
            SigType::I4 | SigType::U4 | SigType::R4 => 4,
            SigType::I8 | SigType::U8 | SigType::R8 => 8,
            SigType::IntPtr
            | SigType::UIntPtr
            | SigType::Str
            | SigType::Object
            | SigType::Class(_)
            | SigType::SzArray(_)
            | SigType::Array { .. }
            | SigType::Ptr(_)
            | SigType::FnPtr => POINTER,
            // Two pointers wide, and never something a cheat table edits.
            SigType::TypedByRef => POINTER * 2,
            SigType::GenericInst {
                value_type: false, ..
            } => POINTER,
            // A `void` field cannot occur; treat it as sizeless rather than
            // inventing a width for it.
            SigType::Void => 0,
            SigType::ValueType(_)
            | SigType::GenericInst { .. }
            | SigType::Var(_)
            | SigType::MVar(_) => return None,
        };
        // Every primitive here is naturally aligned on x86-64.
        Some((s, s.max(1)))
    }
}

/// Decode one field signature.
///
/// `type_refs` is the `TypeRef` table's qualified names, used to name a type
/// this assembly only references. Anything the reader does not understand is an
/// error rather than a guess — a wrong size shifts every field after it.
pub fn field_type(blob: &[u8], type_refs: &[String]) -> Result<SigType, MetaError> {
    let mut at = 0usize;
    let conv = *blob.first().ok_or(MetaError::BadSignature(0))?;
    // FieldSig ::= FIELD (0x06) CustomMod* Type. The low bits are the calling
    // convention; a `MethodSig` blob reaching here means the tables were
    // mis-walked, so say so instead of decoding a method as a field.
    if conv & 0x0F != 0x06 {
        return Err(MetaError::NotFieldSig(conv));
    }
    at += 1;
    let mut p = Parser {
        blob,
        at,
        depth: 0,
        type_refs,
    };
    p.skip_custom_mods()?;
    p.ty()
}

struct Parser<'a> {
    blob: &'a [u8],
    at: usize,
    /// How many [`ty`](Self::ty) calls are on the stack.
    depth: usize,
    type_refs: &'a [String],
}

impl Parser<'_> {
    fn byte(&mut self) -> Result<u8, MetaError> {
        let b = *self.blob.get(self.at).ok_or(MetaError::Truncated {
            at: self.at,
            need: 1,
        })?;
        self.at += 1;
        Ok(b)
    }

    fn peek(&self) -> Option<u8> {
        self.blob.get(self.at).copied()
    }

    fn compressed(&mut self) -> Result<u32, MetaError> {
        compressed_u32(self.blob, &mut self.at).ok_or(MetaError::Truncated {
            at: self.at,
            need: 1,
        })
    }

    /// `modopt` / `modreq` carry no layout meaning (they mark `volatile` and
    /// interop details), so they are skipped rather than represented.
    fn skip_custom_mods(&mut self) -> Result<(), MetaError> {
        while matches!(self.peek(), Some(elem::CMOD_REQD | elem::CMOD_OPT)) {
            self.at += 1;
            self.type_link()?;
        }
        Ok(())
    }

    /// A `TypeDefOrRef` coded index, compressed: two tag bits, then the row.
    fn type_link(&mut self) -> Result<TypeLink, MetaError> {
        let coded = self.compressed()?;
        let row = (coded >> 2) as usize;
        Ok(match coded & 0x03 {
            // Rows are 1-based; `types` is 0-based.
            0 if row >= 1 => TypeLink::Def(row - 1),
            1 => TypeLink::External(
                self.type_refs
                    .get(row.wrapping_sub(1))
                    .cloned()
                    .unwrap_or_default(),
            ),
            // A TypeSpec is an instantiated generic; metadata alone cannot lay
            // one out, and the layout pass reports that rather than guessing.
            2 => TypeLink::Spec,
            _ => TypeLink::Spec,
        })
    }

    fn ty(&mut self) -> Result<SigType, MetaError> {
        if self.depth == MAX_DEPTH {
            return Err(MetaError::NestedTooDeep(MAX_DEPTH));
        }
        self.depth += 1;
        let ty = self.ty_inner();
        self.depth -= 1;
        ty
    }

    fn ty_inner(&mut self) -> Result<SigType, MetaError> {
        let e = self.byte()?;
        Ok(match e {
            elem::VOID => SigType::Void,
            elem::BOOLEAN => SigType::Bool,
            elem::CHAR => SigType::Char,
            elem::I1 => SigType::I1,
            elem::U1 => SigType::U1,
            elem::I2 => SigType::I2,
            elem::U2 => SigType::U2,
            elem::I4 => SigType::I4,
            elem::U4 => SigType::U4,
            elem::I8 => SigType::I8,
            elem::U8 => SigType::U8,
            elem::R4 => SigType::R4,
            elem::R8 => SigType::R8,
            elem::STRING => SigType::Str,
            elem::OBJECT => SigType::Object,
            elem::I => SigType::IntPtr,
            elem::U => SigType::UIntPtr,
            elem::TYPEDBYREF => SigType::TypedByRef,
            elem::CLASS => SigType::Class(self.type_link()?),
            elem::VALUETYPE => SigType::ValueType(self.type_link()?),
            elem::SZARRAY => {
                self.skip_custom_mods()?;
                SigType::SzArray(Box::new(self.ty()?))
            }
            elem::PTR => {
                self.skip_custom_mods()?;
                SigType::Ptr(Box::new(self.ty()?))
            }
            elem::FNPTR => SigType::FnPtr,
            elem::VAR => SigType::Var(self.compressed()?),
            elem::MVAR => SigType::MVar(self.compressed()?),
            elem::ARRAY => {
                // Type Rank NumSizes Size* NumLoBounds LoBound* — the shape is
                // consumed so a nested parse stays aligned, but only the rank
                // is worth keeping: the field itself is one reference.
                let elem_ty = self.ty()?;
                let rank = self.compressed()?;
                let sizes = self.compressed()?;
                for _ in 0..sizes {
                    self.compressed()?;
                }
                let lo = self.compressed()?;
                for _ in 0..lo {
                    self.compressed()?;
                }
                SigType::Array {
                    elem: Box::new(elem_ty),
                    rank,
                }
            }
            elem::GENERICINST => {
                let kind = self.byte()?;
                let base = self.type_link()?;
                let count = self.compressed()?;
                // Every argument is at least one byte, so the file's own count
                // is only believed up to what is left to read.
                let left = self.blob.len().saturating_sub(self.at);
                let mut args = Vec::with_capacity((count as usize).min(left));
                for _ in 0..count {
                    self.skip_custom_mods()?;
                    args.push(self.ty()?);
                }
                SigType::GenericInst {
                    value_type: kind == elem::VALUETYPE,
                    base,
                    args,
                }
            }
            other => return Err(MetaError::BadSignature(other)),
        })
    }
}

/// ECMA-335's compressed unsigned integer: the top bits of the first byte say
/// whether the value is 1, 2 or 4 bytes wide.
///
/// Shared with the `#Blob` length prefix, which uses the same encoding.
pub fn compressed_u32(buf: &[u8], at: &mut usize) -> Option<u32> {
    let first = *buf.get(*at)?;
    if first & 0x80 == 0 {
        *at += 1;
        Some(first as u32)
    } else if first & 0xC0 == 0x80 {
        let b1 = *buf.get(*at + 1)?;
        *at += 2;
        Some((((first & 0x3F) as u32) << 8) | b1 as u32)
    } else if first & 0xE0 == 0xC0 {
        let (b1, b2, b3) = (*buf.get(*at + 1)?, *buf.get(*at + 2)?, *buf.get(*at + 3)?);
        *at += 4;
        Some((((first & 0x1F) as u32) << 24) | ((b1 as u32) << 16) | ((b2 as u32) << 8) | b3 as u32)
    } else {
        None
    }
}

/// `ELEMENT_TYPE_*`, ECMA-335 II.23.1.16.
mod elem {
    pub const VOID: u8 = 0x01;
    pub const BOOLEAN: u8 = 0x02;
    pub const CHAR: u8 = 0x03;
    pub const I1: u8 = 0x04;
    pub const U1: u8 = 0x05;
    pub const I2: u8 = 0x06;
    pub const U2: u8 = 0x07;
    pub const I4: u8 = 0x08;
    pub const U4: u8 = 0x09;
    pub const I8: u8 = 0x0A;
    pub const U8: u8 = 0x0B;
    pub const R4: u8 = 0x0C;
    pub const R8: u8 = 0x0D;
    pub const STRING: u8 = 0x0E;
    pub const PTR: u8 = 0x0F;
    pub const VALUETYPE: u8 = 0x11;
    pub const CLASS: u8 = 0x12;
    pub const VAR: u8 = 0x13;
    pub const ARRAY: u8 = 0x14;
    pub const GENERICINST: u8 = 0x15;
    pub const TYPEDBYREF: u8 = 0x16;
    pub const I: u8 = 0x18;
    pub const U: u8 = 0x19;
    pub const FNPTR: u8 = 0x1B;
    pub const OBJECT: u8 = 0x1C;
    pub const SZARRAY: u8 = 0x1D;
    pub const MVAR: u8 = 0x1E;
    pub const CMOD_REQD: u8 = 0x1F;
    pub const CMOD_OPT: u8 = 0x20;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refs() -> Vec<String> {
        vec!["System.Object".into(), "UnityEngine.Vector3".into()]
    }

    fn decode(bytes: &[u8]) -> SigType {
        field_type(bytes, &refs()).expect("signature decodes")
    }

    #[test]
    fn primitives_decode_to_their_widths() {
        assert_eq!(decode(&[0x06, 0x08]), SigType::I4);
        assert_eq!(decode(&[0x06, 0x0D]), SigType::R8);
        assert_eq!(decode(&[0x06, 0x02]), SigType::Bool);
        assert_eq!(SigType::I4.simple_size(), Some((4, 4)));
        assert_eq!(SigType::Bool.simple_size(), Some((1, 1)));
        assert_eq!(SigType::R8.simple_size(), Some((8, 8)));
    }

    #[test]
    fn a_string_field_is_a_pointer_not_its_characters() {
        // The mistake that would skew every field after it.
        let s = decode(&[0x06, 0x0E]);
        assert_eq!(s, SigType::Str);
        assert_eq!(s.simple_size(), Some((POINTER, POINTER)));
        assert!(s.is_gc_reference());
    }

    #[test]
    fn a_class_reference_names_its_target_and_stays_pointer_sized() {
        // CLASS, TypeDefOrRef coded index 2 -> tag 0 (TypeDef), row 1.
        let c = decode(&[0x06, 0x12, 0x04]);
        assert_eq!(c, SigType::Class(TypeLink::Def(0)));
        assert_eq!(c.simple_size(), Some((POINTER, POINTER)));

        // Tag 1 (TypeRef), row 2 -> the second name in the fixture.
        let ext = decode(&[0x06, 0x12, 0x09]);
        assert_eq!(
            ext,
            SigType::Class(TypeLink::External("UnityEngine.Vector3".into()))
        );
    }

    #[test]
    fn a_value_type_defers_its_size_to_the_layout_pass() {
        let v = decode(&[0x06, 0x11, 0x09]);
        assert_eq!(
            v,
            SigType::ValueType(TypeLink::External("UnityEngine.Vector3".into()))
        );
        assert_eq!(v.simple_size(), None, "an inline struct needs its layout");
        assert!(!v.is_gc_reference(), "a struct is not a traced pointer");
    }

    #[test]
    fn arrays_and_pointers_wrap_an_element_type() {
        assert_eq!(
            decode(&[0x06, 0x1D, 0x08]),
            SigType::SzArray(Box::new(SigType::I4))
        );
        // ARRAY I4 rank=2 sizes=0 lobounds=0
        assert_eq!(
            decode(&[0x06, 0x14, 0x08, 0x02, 0x00, 0x00]),
            SigType::Array {
                elem: Box::new(SigType::I4),
                rank: 2
            }
        );
        let p = decode(&[0x06, 0x0F, 0x05]);
        assert_eq!(p, SigType::Ptr(Box::new(SigType::U1)));
        assert!(
            !p.is_gc_reference(),
            "an unmanaged pointer is not traced, so it is not grouped with references"
        );
    }

    #[test]
    fn a_generic_class_is_a_reference_but_a_generic_struct_is_not_sizeable() {
        // GENERICINST CLASS <TypeRef 1> 1 I4  ->  Foo<int>
        let g = decode(&[0x06, 0x15, 0x12, 0x05, 0x01, 0x08]);
        assert!(g.is_gc_reference());
        assert_eq!(g.simple_size(), Some((POINTER, POINTER)));

        // The same shape as a value type has no size without instantiation.
        let gv = decode(&[0x06, 0x15, 0x11, 0x05, 0x01, 0x08]);
        assert_eq!(gv.simple_size(), None);
    }

    #[test]
    fn custom_modifiers_are_skipped_rather_than_mistaken_for_the_type() {
        // `volatile int` is CMOD_REQD <System.Runtime...IsVolatile> I4.
        assert_eq!(decode(&[0x06, 0x1F, 0x05, 0x08]), SigType::I4);
    }

    #[test]
    fn a_method_signature_or_junk_is_refused_rather_than_decoded() {
        // 0x00 is DEFAULT, a method calling convention — not a field.
        assert_eq!(
            field_type(&[0x00, 0x00, 0x01], &refs()),
            Err(MetaError::NotFieldSig(0x00))
        );
        assert_eq!(field_type(&[], &refs()), Err(MetaError::BadSignature(0)));
        // 0x50 is not an element type at all.
        assert_eq!(
            field_type(&[0x06, 0x50], &refs()),
            Err(MetaError::BadSignature(0x50))
        );
    }

    #[test]
    fn truncation_inside_a_signature_errors_instead_of_panicking() {
        for cut in 0..8usize {
            let full = [0x06, 0x15, 0x12, 0x05, 0x01, 0x08];
            let _ = field_type(&full[..cut.min(full.len())], &refs());
        }
        assert!(field_type(&[0x06, 0x12], &refs()).is_err());
    }

    #[test]
    fn a_signature_nested_too_deep_is_refused_instead_of_overflowing_the_stack() {
        // `T[][][]…`, one byte a level: a damaged or hostile file can hold
        // hundreds of thousands, and each used to cost a stack frame.
        for wrapper in [elem::SZARRAY, elem::PTR, elem::ARRAY] {
            let mut blob = vec![0x06];
            blob.extend(std::iter::repeat_n(wrapper, 1_000_000));
            blob.push(elem::I4);
            assert_eq!(
                field_type(&blob, &refs()),
                Err(MetaError::NestedTooDeep(MAX_DEPTH))
            );
        }

        // What real code nests stays well inside the limit.
        let mut blob = vec![0x06];
        blob.extend(std::iter::repeat_n(elem::SZARRAY, 20));
        blob.push(elem::I4);
        assert!(field_type(&blob, &refs()).is_ok());
    }

    #[test]
    fn a_generic_argument_count_is_not_trusted_for_an_allocation() {
        // GENERICINST CLASS <TypeRef 1>, then a count of 2^29 - 1 with nothing
        // behind it: reserving that many arguments would ask for gigabytes.
        let blob = [0x06, 0x15, 0x12, 0x05, 0xDF, 0xFF, 0xFF, 0xFF];
        assert!(matches!(
            field_type(&blob, &refs()),
            Err(MetaError::Truncated { .. })
        ));
    }

    #[test]
    fn compressed_integers_cover_all_three_widths() {
        let mut at = 0;
        assert_eq!(compressed_u32(&[0x7F], &mut at), Some(0x7F));
        at = 0;
        assert_eq!(compressed_u32(&[0xBF, 0xFF], &mut at), Some(0x3FFF));
        assert_eq!(at, 2);
        at = 0;
        assert_eq!(
            compressed_u32(&[0xDF, 0xFF, 0xFF, 0xFF], &mut at),
            Some(0x1FFF_FFFF)
        );
        assert_eq!(at, 4);
        at = 0;
        assert_eq!(compressed_u32(&[0xFF], &mut at), None);
    }
}
