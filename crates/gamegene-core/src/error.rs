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

    #[error("this scan compares {scanned} values, not {asked}")]
    WrongType {
        scanned: &'static str,
        asked: &'static str,
    },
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

/// Failures raised while reading or editing a game's PlayerPrefs.
#[derive(Error, Debug, PartialEq, Eq, Clone)]
pub enum PrefsError {
    #[error("`{0}` cannot be a company or product name")]
    BadLocation(String),

    #[error("this system has no PlayerPrefs store this build can read")]
    Unsupported,

    #[error("the registry has no key `{0}`")]
    NoSuchKey(String),

    #[error("the value is gone or changed type since it was listed; read the list again")]
    Gone,

    #[error("`{0}` is not a value of this type")]
    BadValue(String),

    #[error("this value is not in a form Unity writes, so it is shown but not edited")]
    NotEditable,

    #[error("registry error: {0}")]
    Os(String),
}

/// Failures raised while parsing a managed assembly's CLI metadata.
///
/// Every variant is a *file* problem, never an OS one — this parser is handed a
/// buffer and never opens anything itself.
#[derive(Error, Debug, PartialEq, Eq, Clone)]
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

    #[error("signature uses element type {0:#04x}, which this reader does not decode")]
    BadSignature(u8),

    #[error("signature nests more than {0} types inside each other")]
    NestedTooDeep(usize),

    #[error("blob is not a field signature (calling convention {0:#04x})")]
    NotFieldSig(u8),
}

/// Reasons a type's instance layout cannot be computed from metadata alone.
///
/// Every variant is a **refusal, not a failure**: the offsets exist, but this
/// assembly does not contain what it takes to derive them. Saying so is the
/// point — a layout view that guessed would put confident wrong offsets in
/// front of a user who has no way to check them.
#[derive(Error, Debug, PartialEq, Eq, Clone)]
pub enum LayoutError {
    #[error("`{0}` is generic: a type argument has no size until it is instantiated")]
    Generic(String),

    #[error(
        "base class `{0}` comes from another assembly, so its fields (and their size) are unknown"
    )]
    UnknownBase(String),

    #[error("field `{field}` is a `{ty}` from another assembly, so its size is unknown")]
    UnknownFieldType { field: String, ty: String },

    /// The reference names the assembly, and that file is not loaded. The
    /// one refusal the user can fix: add the file and the layout appears.
    #[error("`{ty}` is defined in `{assembly}`, which is not loaded")]
    MissingAssembly { ty: String, assembly: String },

    /// The assembly is loaded but does not define the name — usually a
    /// `Managed` folder mixed from two versions of the game or engine.
    #[error("`{ty}` should be in `{assembly}`, but that assembly does not define it")]
    NotInAssembly { ty: String, assembly: String },

    #[error("field `{0}` has a signature this reader cannot decode")]
    Undecodable(String),

    #[error("`{0}` is declared with explicit layout but has no offset for field `{1}`")]
    MissingOffset(String, String),

    #[error("`{0}` contains itself, directly or through another value type")]
    Cycle(String),

    #[error("`{0}` sits under more than {1} base classes and nested structs")]
    TooDeep(String, usize),

    #[error("`{0}` is an interface and has no instance layout")]
    Interface(String),

    #[error("no type {0} (assembly:index) in this set")]
    NoSuchType(crate::metadata::set::TypeId),
}
