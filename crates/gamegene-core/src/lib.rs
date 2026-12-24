//! # gamegene-core
//!
//! Platform-independent heart of GameGene: value types, the scan engine, and the
//! cheat table. It talks to the outside world only through the
//! [`MemorySource`](process::MemorySource) trait, so all of it is unit-testable
//! against [`mock::MockMemory`] with no real process.

pub mod constants;
pub mod error;
pub mod fill;
pub mod find;
pub mod group;
pub mod hexview;
pub mod metadata;
pub mod mock;
pub mod pointer;
pub mod prefs;
pub mod process;
pub mod scan;
pub mod signature;
pub mod structure;
pub mod table;
pub mod value;
pub mod watch;

pub use error::{LayoutError, MemError, MetaError, PrefsError, ScanError, TableError};
pub use fill::{plan_fixed, plan_increment, MAX_FILL};
pub use find::{find_pattern, parse_aob, text_pattern, Pattern, TextEncoding};
pub use group::group_scan;
pub use metadata::layout::{FieldSlot, Layout, LayoutOptions};
pub use metadata::set::{AssemblySet, LoadReport, TypeId, Unresolved};
pub use metadata::sig::SigType;
pub use metadata::{Assembly, FieldDef, LayoutKind, RefScope, TypeDef, TypeLink, TypeRef};
pub use pointer::{pointer_scan, pointer_scan_cancellable, PointerScanOptions};
pub use prefs::{Pref, PrefStore, PrefValue, PrefsLocation, RawPref};
pub use process::{read_prefix, writable_only, MemoryRegion, MemorySource, ModuleInfo};
pub use scan::{Compare, Match, ResultFilter, ScanControl, ScanSession};
pub use signature::{CodeSignature, SignatureError};
pub use structure::{detect_stride_in, dissect, Dissection, Field, StrideOptions};
pub use table::{table_file_stem, CheatTable, Locator, TableEntry};
pub use value::{ScanValue, ValueType};
pub use watch::{
    describe_code_address, DebugRegs, WatchControl, WatchHit, WatchKind, WatchLog, WatchRequest,
    WatchWidth, MAX_WATCHPOINTS,
};
