//! The `#~` table stream: schemas, row sizes, and cell reads.
//!
//! The metadata tables are a packed array-of-structs with no per-row length and
//! no padding, so **row `n` of table `T` can only be located by knowing the
//! exact width of every column of every table before it**. Column widths in
//! turn depend on how many rows the *referenced* tables have (an index is 2
//! bytes while the target has < 2^16 rows, 4 bytes after that) and on three
//! heap-size flags. That coupling is why this file carries the full schema for
//! all 38 tables even though the first slice of the feature only reads two of
//! them: skipping a table wrongly does not fail, it silently shifts everything
//! after it.
//!
//! Reference: ECMA-335 II.22 (table definitions) and II.24.2.6 (`#~`).

use crate::error::MetaError;
use crate::metadata::pe::{slice, u32_at};

// Table numbers, in the order they appear in the stream. Only the ones this
// module names elsewhere are given constants; the rest are indexed numerically
// by the schema table below.
pub const MODULE: u8 = 0x00;
pub const TYPE_REF: u8 = 0x01;
pub const TYPE_DEF: u8 = 0x02;
pub const FIELD_PTR: u8 = 0x03;
pub const FIELD: u8 = 0x04;
pub const METHOD_PTR: u8 = 0x05;
pub const METHOD_DEF: u8 = 0x06;
pub const PARAM: u8 = 0x08;
pub const CLASS_LAYOUT: u8 = 0x0F;
pub const FIELD_LAYOUT: u8 = 0x10;
pub const ASSEMBLY: u8 = 0x20;
pub const ASSEMBLY_REF: u8 = 0x23;
pub const EXPORTED_TYPE: u8 = 0x27;
pub const NESTED_CLASS: u8 = 0x29;
pub const GENERIC_PARAM: u8 = 0x2A;

/// The number of table slots the `Valid` bitmask can describe.
const TABLE_COUNT: usize = 64;

/// A coded index: one column that can point into several tables, with the
/// target table encoded in the low bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coded {
    TypeDefOrRef,
    HasConstant,
    HasCustomAttribute,
    HasFieldMarshal,
    HasDeclSecurity,
    MemberRefParent,
    HasSemantics,
    MethodDefOrRef,
    MemberForwarded,
    Implementation,
    CustomAttributeType,
    ResolutionScope,
    TypeOrMethodDef,
}

impl Coded {
    /// How many low bits carry the table tag, and which tables can be named.
    /// Only the table list matters for sizing; the tag width is what makes a
    /// coded index narrower than a plain one.
    fn shape(self) -> (u32, &'static [u8]) {
        match self {
            Coded::TypeDefOrRef => (2, &[0x02, 0x01, 0x1B]),
            Coded::HasConstant => (2, &[0x04, 0x08, 0x17]),
            Coded::HasCustomAttribute => (
                5,
                &[
                    0x06, 0x04, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x00, 0x0E, 0x17, 0x14, 0x11, 0x1A,
                    0x1B, 0x20, 0x23, 0x26, 0x27, 0x28, 0x2A, 0x2C, 0x2B,
                ],
            ),
            Coded::HasFieldMarshal => (1, &[0x04, 0x08]),
            Coded::HasDeclSecurity => (2, &[0x02, 0x06, 0x20]),
            Coded::MemberRefParent => (3, &[0x02, 0x01, 0x1A, 0x06, 0x1B]),
            Coded::HasSemantics => (1, &[0x14, 0x17]),
            Coded::MethodDefOrRef => (1, &[0x06, 0x0A]),
            Coded::MemberForwarded => (1, &[0x04, 0x06]),
            Coded::Implementation => (2, &[0x26, 0x23, 0x27]),
            // Five tag values, two of them unused; the tag is still 3 bits.
            Coded::CustomAttributeType => (3, &[0x06, 0x0A]),
            Coded::ResolutionScope => (2, &[0x00, 0x1A, 0x23, 0x01]),
            Coded::TypeOrMethodDef => (1, &[0x02, 0x06]),
        }
    }
}

/// One column of a table row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Col {
    /// A fixed-width number that is not an index.
    U8,
    U16,
    U32,
    /// An index into `#Strings`, `#GUID`, `#Blob` — width set by the heap flags.
    Str,
    Guid,
    Blob,
    /// A simple index into one table.
    Idx(u8),
    /// An index into one of several tables, tagged in the low bits.
    Code(Coded),
}

/// The column layout of every table, by table number. `&[]` marks a table
/// number that does not exist; it is never present in `Valid`, so its width is
/// never consulted.
fn schema(table: u8) -> &'static [Col] {
    use Col::*;
    match table {
        0x00 => &[U16, Str, Guid, Guid, Guid],             // Module
        0x01 => &[Code(Coded::ResolutionScope), Str, Str], // TypeRef
        0x02 => &[
            U32,
            Str,
            Str,
            Code(Coded::TypeDefOrRef),
            Idx(FIELD),
            Idx(METHOD_DEF),
        ], // TypeDef
        0x03 => &[Idx(FIELD)],                             // FieldPtr
        0x04 => &[U16, Str, Blob],                         // Field
        0x05 => &[Idx(METHOD_DEF)],                        // MethodPtr
        0x06 => &[U32, U16, U16, Str, Blob, Idx(PARAM)],   // MethodDef
        0x07 => &[Idx(PARAM)],                             // ParamPtr
        0x08 => &[U16, U16, Str],                          // Param
        0x09 => &[Idx(TYPE_DEF), Code(Coded::TypeDefOrRef)], // InterfaceImpl
        0x0A => &[Code(Coded::MemberRefParent), Str, Blob], // MemberRef
        0x0B => &[U8, U8, Code(Coded::HasConstant), Blob], // Constant
        0x0C => &[
            Code(Coded::HasCustomAttribute),
            Code(Coded::CustomAttributeType),
            Blob,
        ], // CustomAttribute
        0x0D => &[Code(Coded::HasFieldMarshal), Blob],     // FieldMarshal
        0x0E => &[U16, Code(Coded::HasDeclSecurity), Blob], // DeclSecurity
        0x0F => &[U16, U32, Idx(TYPE_DEF)],                // ClassLayout
        0x10 => &[U32, Idx(FIELD)],                        // FieldLayout
        0x11 => &[Blob],                                   // StandAloneSig
        0x12 => &[Idx(TYPE_DEF), Idx(0x14)],               // EventMap
        0x13 => &[Idx(0x14)],                              // EventPtr
        0x14 => &[U16, Str, Code(Coded::TypeDefOrRef)],    // Event
        0x15 => &[Idx(TYPE_DEF), Idx(0x17)],               // PropertyMap
        0x16 => &[Idx(0x17)],                              // PropertyPtr
        0x17 => &[U16, Str, Blob],                         // Property
        0x18 => &[U16, Idx(METHOD_DEF), Code(Coded::HasSemantics)], // MethodSemantics
        0x19 => &[
            Idx(TYPE_DEF),
            Code(Coded::MethodDefOrRef),
            Code(Coded::MethodDefOrRef),
        ], // MethodImpl
        0x1A => &[Str],                                    // ModuleRef
        0x1B => &[Blob],                                   // TypeSpec
        0x1C => &[U16, Code(Coded::MemberForwarded), Str, Idx(0x1A)], // ImplMap
        0x1D => &[U32, Idx(FIELD)],                        // FieldRVA
        0x1E => &[U32, U32],                               // EncLog
        0x1F => &[U32],                                    // EncMap
        0x20 => &[U32, U16, U16, U16, U16, U32, Blob, Str, Str], // Assembly
        0x21 => &[U32],                                    // AssemblyProcessor
        0x22 => &[U32, U32, U32],                          // AssemblyOS
        0x23 => &[U16, U16, U16, U16, U32, Blob, Str, Str, Blob], // AssemblyRef
        0x24 => &[U32, Idx(0x23)],                         // AssemblyRefProcessor
        0x25 => &[U32, U32, U32, Idx(0x23)],               // AssemblyRefOS
        0x26 => &[U32, Str, Blob],                         // File
        0x27 => &[U32, U32, Str, Str, Code(Coded::Implementation)], // ExportedType
        0x28 => &[U32, U32, Str, Code(Coded::Implementation)], // ManifestResource
        0x29 => &[Idx(TYPE_DEF), Idx(TYPE_DEF)],           // NestedClass
        0x2A => &[U16, U16, Code(Coded::TypeOrMethodDef), Str], // GenericParam
        0x2B => &[Code(Coded::MethodDefOrRef), Blob],      // MethodSpec
        0x2C => &[Idx(0x2A), Code(Coded::TypeDefOrRef)],   // GenericParamConstraint
        _ => &[],
    }
}

/// A parsed `#~` stream: row counts, row widths, and where each table starts.
pub struct Tables<'a> {
    rows: [u32; TABLE_COUNT],
    row_size: [usize; TABLE_COUNT],
    start: [usize; TABLE_COUNT],
    data: &'a [u8],
    /// Widths of the three heap index kinds, in bytes: strings, guid, blob.
    heap: [usize; 3],
}

impl<'a> Tables<'a> {
    /// Parse the `#~` header and compute every table's position.
    pub fn parse(stream: &'a [u8]) -> Result<Tables<'a>, MetaError> {
        // Reserved(4) MajorVersion(1) MinorVersion(1) HeapSizes(1) Reserved(1)
        // Valid(8) Sorted(8), then one u32 row count per bit set in Valid.
        let heap_flags = *slice(stream, 6, 1)?.first().unwrap_or(&0);
        let heap = [
            if heap_flags & 0x01 != 0 { 4 } else { 2 },
            if heap_flags & 0x02 != 0 { 4 } else { 2 },
            if heap_flags & 0x04 != 0 { 4 } else { 2 },
        ];
        let valid_lo = u32_at(stream, 8)? as u64;
        let valid_hi = u32_at(stream, 12)? as u64;
        let valid = valid_lo | (valid_hi << 32);

        let mut rows = [0u32; TABLE_COUNT];
        let mut cur = 24;
        for (t, slot) in rows.iter_mut().enumerate() {
            if valid & (1u64 << t) != 0 {
                *slot = u32_at(stream, cur)?;
                cur += 4;
            }
        }

        // Row widths can only be computed once every row count is known, since
        // an index's width depends on the size of the table it points at.
        let mut row_size = [0usize; TABLE_COUNT];
        for (t, size) in row_size.iter_mut().enumerate() {
            *size = schema(t as u8)
                .iter()
                .map(|c| col_size(*c, &rows, &heap))
                .sum();
        }

        // Tables follow the header back to back, in ascending table number.
        //
        // A row count is only a claim until it is checked against the bytes
        // actually present. Callers size buffers from these counts, so a
        // damaged count of four billion rows must fail here, as a truncated
        // file, rather than as an allocation the process cannot survive.
        let mut start = [0usize; TABLE_COUNT];
        for t in 0..TABLE_COUNT {
            start[t] = cur;
            let need = row_size[t].saturating_mul(rows[t] as usize);
            if stream.len().saturating_sub(cur) < need {
                return Err(MetaError::Truncated { at: cur, need });
            }
            cur += need;
        }

        Ok(Tables {
            rows,
            row_size,
            start,
            data: stream,
            heap,
        })
    }

    /// How many rows table `table` has. Absent tables report 0.
    pub fn rows(&self, table: u8) -> u32 {
        self.rows.get(table as usize).copied().unwrap_or(0)
    }

    /// Read one cell as a number. `row` is 1-based, matching how metadata
    /// tokens and index columns count.
    ///
    /// Every column — number, heap index, table index, coded index — comes back
    /// as a `u32`; interpreting it is the caller's job.
    pub fn cell(&self, table: u8, row: u32, col: usize) -> Result<u32, MetaError> {
        let t = table as usize;
        let rows = self.rows(table);
        if row == 0 || row > rows {
            return Err(MetaError::NoSuchRow { table, row, rows });
        }
        let cols = schema(table);
        if col >= cols.len() {
            return Err(MetaError::NoSuchColumn { table, col });
        }

        let mut at = self.start[t] + (row as usize - 1) * self.row_size[t];
        for c in &cols[..col] {
            at += col_size(*c, &self.rows, &self.heap);
        }

        let width = col_size(cols[col], &self.rows, &self.heap);
        let b = slice(self.data, at, width)?;
        Ok(match width {
            1 => b[0] as u32,
            2 => u16::from_le_bytes([b[0], b[1]]) as u32,
            _ => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        })
    }
}

/// Width in bytes of one column, given the row counts and heap flags.
fn col_size(col: Col, rows: &[u32; TABLE_COUNT], heap: &[usize; 3]) -> usize {
    match col {
        Col::U8 => 1,
        Col::U16 => 2,
        Col::U32 => 4,
        Col::Str => heap[0],
        Col::Guid => heap[1],
        Col::Blob => heap[2],
        // A simple index is 2 bytes while the target fits in 16 bits.
        Col::Idx(t) => {
            if rows[t as usize] < 0x1_0000 {
                2
            } else {
                4
            }
        }
        // A coded index gives up its low bits to the tag, so it overflows to
        // 4 bytes sooner than a simple one.
        Col::Code(c) => {
            let (bits, tables) = c.shape();
            let max = tables.iter().map(|t| rows[*t as usize]).max().unwrap_or(0) as u64;
            if max < (1u64 << (16 - bits)) {
                2
            } else {
                4
            }
        }
    }
}
