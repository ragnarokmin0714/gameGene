//! Enough PE/COFF to reach the CLI metadata inside a managed assembly.
//!
//! A .NET assembly is an ordinary Windows PE file whose 15th data directory
//! (index 14, "CLI header") points at a `IMAGE_COR20_HEADER`, which in turn
//! points at the metadata root. Everything here is byte parsing over a buffer
//! the caller already loaded, so despite the Windows-shaped format there is not
//! one OS call in this file — which is what lets it live in `gamegene-core`
//! under `unsafe_code = "forbid"`.
//!
//! Reference: ECMA-335 II.25 (file format) and II.24 (metadata physical layout).

use crate::error::MetaError;

/// The metadata heaps and the table stream, as slices into the original image.
#[derive(Debug, Clone, Copy)]
pub struct Streams<'a> {
    /// `#~` — the compressed table stream (the tables themselves).
    pub tables: &'a [u8],
    /// `#Strings` — UTF-8, NUL-terminated, indexed by byte offset.
    pub strings: &'a [u8],
    /// `#Blob` — length-prefixed byte runs: signatures, constants, attributes.
    pub blob: &'a [u8],
    /// `#GUID` — a flat array of 16-byte GUIDs, indexed from 1.
    pub guid: &'a [u8],
}

/// Read a little-endian `u16`, or fail rather than panic on a short file.
pub fn u16_at(buf: &[u8], at: usize) -> Result<u16, MetaError> {
    let b = slice(buf, at, 2)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

/// Read a little-endian `u32`, or fail rather than panic on a short file.
pub fn u32_at(buf: &[u8], at: usize) -> Result<u32, MetaError> {
    let b = slice(buf, at, 4)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Bounds-checked sub-slice. Every read in this module goes through it, so a
/// truncated or hostile file produces an error and never an out-of-bounds
/// panic.
pub fn slice(buf: &[u8], at: usize, len: usize) -> Result<&[u8], MetaError> {
    buf.get(
        at..at
            .checked_add(len)
            .ok_or(MetaError::Truncated { at, need: len })?,
    )
    .ok_or(MetaError::Truncated { at, need: len })
}

/// One PE section, reduced to what an RVA lookup needs.
struct Section {
    virtual_addr: u32,
    virtual_size: u32,
    raw_ptr: u32,
    raw_size: u32,
}

/// Translate a relative virtual address to a file offset.
///
/// Sections are laid out differently on disk than in memory, so every RVA in
/// the headers has to come through here. `virtual_size` can exceed
/// `raw_size` (BSS-like padding), so the containing test uses the larger of the
/// two and the read is then clamped by [`slice`].
fn rva_to_offset(sections: &[Section], rva: u32) -> Result<usize, MetaError> {
    for s in sections {
        let span = s.virtual_size.max(s.raw_size);
        if rva >= s.virtual_addr && rva < s.virtual_addr.saturating_add(span) {
            return Ok((s.raw_ptr + (rva - s.virtual_addr)) as usize);
        }
    }
    Err(MetaError::BadRva(rva))
}

/// Locate the metadata streams inside a managed assembly image.
///
/// `image` is the whole file as it sits on disk.
pub fn streams(image: &[u8]) -> Result<Streams<'_>, MetaError> {
    // --- DOS header -> PE header ------------------------------------------
    if image.len() < 0x40 || &image[0..2] != b"MZ" {
        return Err(MetaError::NotPe);
    }
    let pe_at = u32_at(image, 0x3C)? as usize;
    if slice(image, pe_at, 4)? != b"PE\0\0" {
        return Err(MetaError::NotPe);
    }

    // --- COFF header ------------------------------------------------------
    let coff = pe_at + 4;
    let num_sections = u16_at(image, coff + 2)? as usize;
    let opt_size = u16_at(image, coff + 16)? as usize;
    let opt = coff + 20;

    // --- Optional header: find data directory 14 (the CLI header) ---------
    // PE32 and PE32+ differ only in the width of a few fields before the
    // directories, so the directory table simply starts at a different offset.
    let magic = u16_at(image, opt)?;
    let dirs_at = match magic {
        0x10B => opt + 96,  // PE32
        0x20B => opt + 112, // PE32+
        _ => return Err(MetaError::NotPe),
    };
    let num_dirs = u32_at(image, dirs_at - 4)? as usize;
    if num_dirs < 15 {
        return Err(MetaError::NotManaged);
    }
    let cli_rva = u32_at(image, dirs_at + 14 * 8)?;
    if cli_rva == 0 {
        return Err(MetaError::NotManaged);
    }

    // --- Section table, needed to resolve every RVA from here on ----------
    let sec_at = opt + opt_size;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let s = sec_at + i * 40;
        sections.push(Section {
            virtual_size: u32_at(image, s + 8)?,
            virtual_addr: u32_at(image, s + 12)?,
            raw_size: u32_at(image, s + 16)?,
            raw_ptr: u32_at(image, s + 20)?,
        });
    }

    // --- CLI header -> metadata root --------------------------------------
    let cli = rva_to_offset(&sections, cli_rva)?;
    let meta_rva = u32_at(image, cli + 8)?;
    let meta_size = u32_at(image, cli + 12)? as usize;
    let meta = rva_to_offset(&sections, meta_rva)?;
    let root = slice(image, meta, meta_size)?;

    // --- Metadata root: BSJB, version string, then the stream headers -----
    if slice(root, 0, 4)? != b"BSJB" {
        return Err(MetaError::BadMetadataRoot);
    }
    let ver_len = u32_at(root, 12)? as usize;
    // Flags (2) + stream count (2) sit after the padded version string.
    let after_ver = 16 + ver_len;
    let count = u16_at(root, after_ver + 2)? as usize;

    let mut cur = after_ver + 4;
    let (mut tables, mut strings, mut blob, mut guid) = (None, None, None, None);
    let mut saw_uncompressed = false;
    for _ in 0..count {
        let off = u32_at(root, cur)? as usize;
        let size = u32_at(root, cur + 4)? as usize;
        // The name is NUL-terminated ASCII padded out to a 4-byte boundary.
        let name_at = cur + 8;
        let name_end =
            root[name_at..]
                .iter()
                .position(|b| *b == 0)
                .ok_or(MetaError::Truncated {
                    at: name_at,
                    need: 1,
                })?;
        let name = &root[name_at..name_at + name_end];
        cur = name_at + (name_end + 1).div_ceil(4) * 4;

        let body = slice(root, off, size)?;
        match name {
            b"#~" => tables = Some(body),
            b"#-" => saw_uncompressed = true,
            b"#Strings" => strings = Some(body),
            b"#Blob" => blob = Some(body),
            b"#GUID" => guid = Some(body),
            _ => {} // #US (user strings) and anything else are not needed here
        }
    }

    if tables.is_none() && saw_uncompressed {
        // `#-` means the tables may carry the *Ptr indirection tables and
        // unsorted rows. Rather than silently mis-read one, say so.
        return Err(MetaError::Uncompressed);
    }

    Ok(Streams {
        tables: tables.ok_or(MetaError::MissingStream("#~"))?,
        strings: strings.ok_or(MetaError::MissingStream("#Strings"))?,
        blob: blob.unwrap_or(&[]),
        guid: guid.unwrap_or(&[]),
    })
}
