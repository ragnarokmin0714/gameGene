//! Error types shared across the core.

use thiserror::Error;

/// Failures raised while reading, writing, or resolving process memory.
#[derive(Error, Debug)]
pub enum MemError {
    #[error("read failed at {addr:#x}: {reason}")]
    Read { addr: u64, reason: String },

    #[error("write failed at {addr:#x}: {reason}")]
    Write { addr: u64, reason: String },

    #[error("address could not be resolved (module missing or pointer chain broke)")]
    Unresolved,

    #[error("no process is attached")]
    NotAttached,

    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

/// Failures raised while running a scan.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum ScanError {
    #[error("comparison `{0}` requires a previous scan to compare against")]
    NeedsPrevious(&'static str),

    #[error("value could not be parsed for the selected type: {0}")]
    Parse(String),
}

/// Failures raised while loading or saving a cheat table.
#[derive(Error, Debug)]
pub enum TableError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),

    #[error("table file is not valid JSON: {0}")]
    Format(#[from] serde_json::Error),

    #[error("unsupported table format version {found} (this build understands {supported})")]
    Version { found: u32, supported: u32 },
}

/// Failures raised while parsing a managed assembly's CLI metadata.
///
/// Every variant is a *file* problem, never an OS one — this parser is handed a
/// buffer and never opens anything itself.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum MetaError {
    #[error("file ends inside a structure it declares (needed {need} bytes at offset {at:#x})")]
    Truncated { at: usize, need: usize },

    #[error("not a PE file: missing the `MZ` / `PE\\0\\0` signatures")]
    NotPe,

    #[error("not a managed assembly: no CLI header (a native DLL carries no metadata)")]
    NotManaged,

    #[error("metadata root does not start with `BSJB`")]
    BadMetadataRoot,

    #[error("required metadata stream `{0}` is missing")]
    MissingStream(&'static str),

    #[error("edit-and-continue assembly (`#-` table stream); only compiled assemblies are read")]
    Uncompressed,

    #[error("rva {0:#x} falls outside every section")]
    BadRva(u32),

    #[error("table {table:#04x} has no row {row} (it has {rows})")]
    NoSuchRow { table: u8, row: u32, rows: u32 },

    #[error("table {table:#04x} has no column {col}")]
    NoSuchColumn { table: u8, col: usize },
}
