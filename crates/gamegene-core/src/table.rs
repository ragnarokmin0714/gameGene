//! The cheat table: save found addresses so you never rescan the same value.
//!
//! Once a scan pins down an address, you promote it into a [`TableEntry`] with a
//! label and (optionally) a value to write or freeze. The table serializes to
//! JSON, so a later session just loads it and re-applies — no rescan.
//!
//! Raw addresses only stay valid for one game run (ASLR moves everything on
//! restart). To survive restarts, store the address as a [`Locator::ModuleOffset`]
//! or [`Locator::Pointer`] chain, which is re-resolved against the live process.
//! A game *update* moves the module offsets those start from; a
//! [`Locator::Signature`] finds its start again from the code that uses it.

use crate::constants::{POINTER_SIZE, TABLE_FORMAT_BASE, TABLE_FORMAT_VERSION};
use crate::error::{MemError, TableError};
use crate::process::MemorySource;
use crate::scan::ScanControl;
use crate::signature::{find_static, make_signatures, CodeSignature, SignatureError};
use crate::value::{ScanValue, ValueType};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

/// A filesystem-safe file stem from a detected process/game name, for
/// defaulting the save dialog to the game being edited. Strips a trailing
/// `.exe`, keeps alphanumerics / `-` / `_`, collapses whitespace to a
/// single `_`, and drops everything else (path separators, punctuation).
/// Returns `None` when nothing usable remains, so the caller can fall
/// back to a default like the app name.
pub fn table_file_stem(process_name: &str) -> Option<String> {
    let trimmed = process_name.trim();
    // Drop a Windows executable suffix; other platforms rarely carry one.
    let base = trimmed
        .strip_suffix(".exe")
        .or_else(|| trimmed.strip_suffix(".EXE"))
        .unwrap_or(trimmed);

    let mut out = String::with_capacity(base.len());
    let mut pending_gap = false;
    for ch in base.chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' {
            if pending_gap && !out.is_empty() {
                out.push('_');
            }
            pending_gap = false;
            out.push(ch);
        } else {
            // Whitespace or punctuation: remember a gap, emit at most one
            // separator, and never a leading or trailing one.
            pending_gap = true;
        }
    }

    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// How to locate an entry's address in the live process.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Locator {
    /// A fixed address. Valid only for the current game session.
    Absolute(u64),
    /// `module_base + offset`. Survives restart as long as the module loads.
    ModuleOffset { module: String, offset: i64 },
    /// A pointer chain `[[[module+base_offset] + offsets[0]] + …]`.
    /// The last offset is added, not dereferenced — standard CE semantics.
    Pointer {
        module: String,
        base_offset: i64,
        offsets: Vec<i64>,
    },
    /// A pointer chain whose start is found by the code that refers to it, so it
    /// survives a game update that moves `base_offset`.
    Signature {
        module: String,
        signatures: Vec<CodeSignature>,
        offsets: Vec<i64>,
        /// The `base_offset` found in the attached process, by
        /// [`look_up`](Locator::look_up). It is one build's answer, so it is
        /// never saved, and until it is there the entry has no address: looking
        /// it up reads all of the module's code, which cannot happen on every
        /// refresh and freeze tick.
        #[serde(skip)]
        base_offset: Option<i64>,
    },
}

impl Locator {
    /// Resolve to a concrete address against the live process, or `None` if the
    /// module is missing or a pointer in the chain could not be read.
    pub fn resolve(&self, src: &dyn MemorySource) -> Option<u64> {
        match self {
            Locator::Absolute(addr) => Some(*addr),
            Locator::ModuleOffset { module, offset } => {
                let base = src.module_base(module)?;
                Some(base.wrapping_add_signed(*offset))
            }
            Locator::Pointer {
                module,
                base_offset,
                offsets,
            } => follow(src, module, *base_offset, offsets),
            Locator::Signature {
                module,
                base_offset,
                offsets,
                ..
            } => follow(src, module, (*base_offset)?, offsets),
        }
    }

    /// This pointer path, found by its code from now on. Reads the module's code
    /// several times over, so not for the UI thread.
    pub fn by_code(
        &self,
        src: &dyn MemorySource,
        control: &ScanControl,
    ) -> Result<Locator, SignatureError> {
        let Locator::Pointer {
            module,
            base_offset,
            offsets,
        } = self
        else {
            return Err(SignatureError::NotAPath);
        };
        Ok(Locator::Signature {
            module: module.clone(),
            signatures: make_signatures(src, module, *base_offset, control)?,
            offsets: offsets.clone(),
            base_offset: Some(*base_offset),
        })
    }

    /// The same locator with the start of its path found in this process. Only a
    /// [`Locator::Signature`] has anything to look up.
    pub fn look_up(
        &self,
        src: &dyn MemorySource,
        control: &ScanControl,
    ) -> Result<Locator, SignatureError> {
        let mut found = self.clone();
        if let Locator::Signature {
            module,
            signatures,
            base_offset,
            ..
        } = &mut found
        {
            *base_offset = Some(find_static(src, module, signatures, control)?);
        }
        Ok(found)
    }

    /// Forget what [`look_up`](Self::look_up) found, as it is another process's.
    pub fn forget(&mut self) {
        if let Locator::Signature { base_offset, .. } = self {
            *base_offset = None;
        }
    }

    /// The plain pointer path a looked-up signature stands for, for going back
    /// to one.
    pub fn as_path(&self) -> Option<Locator> {
        match self {
            Locator::Signature {
                module,
                offsets,
                base_offset: Some(base_offset),
                ..
            } => Some(Locator::Pointer {
                module: module.clone(),
                base_offset: *base_offset,
                offsets: offsets.clone(),
            }),
            _ => None,
        }
    }
}

/// Follow a pointer chain from `module + base_offset`.
fn follow(src: &dyn MemorySource, module: &str, base_offset: i64, offsets: &[i64]) -> Option<u64> {
    let start = src.module_base(module)?.wrapping_add_signed(base_offset);
    let mut addr = read_pointer(src, start)?;
    let Some((last, hops)) = offsets.split_last() else {
        return Some(addr);
    };
    // Dereference through all but the last offset...
    for off in hops {
        addr = read_pointer(src, addr.wrapping_add_signed(*off))?;
    }
    // ...then add the last one without dereferencing.
    Some(addr.wrapping_add_signed(*last))
}

fn read_pointer(src: &dyn MemorySource, addr: u64) -> Option<u64> {
    let mut buf = [0u8; POINTER_SIZE];
    let n = src.read(addr, &mut buf).ok()?;
    if n < POINTER_SIZE {
        return None;
    }
    Some(u64::from_le_bytes(buf))
}

/// One saved value: where it is, what type, and the value to enforce.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableEntry {
    /// Stable id within a table, assigned by [`CheatTable::add`].
    pub id: u64,
    /// User-facing name, e.g. "HP" or "Gil".
    pub label: String,
    pub value_type: ValueType,
    pub locator: Locator,
    /// Value to write on "apply" and to keep re-writing while frozen. Always a
    /// number: JSON cannot hold `NaN` or an infinity.
    #[serde(default, with = "number_or_none")]
    pub desired: Option<ScanValue>,
    /// Whether this entry is currently frozen (continuously re-written).
    pub frozen: bool,
    /// Free-form notes.
    #[serde(default)]
    pub notes: String,
}

impl TableEntry {
    /// Read the entry's current in-game value.
    pub fn read_current(&self, src: &dyn MemorySource) -> Option<ScanValue> {
        let addr = self.locator.resolve(src)?;
        let size = self.value_type.size();
        let mut buf = [0u8; 8];
        let n = src.read(addr, &mut buf[..size]).ok()?;
        if n < size {
            return None;
        }
        Some(ScanValue::from_le_bytes(self.value_type, &buf))
    }

    /// Write an explicit value to the entry's address.
    pub fn write_value(&self, src: &dyn MemorySource, value: ScanValue) -> Result<(), MemError> {
        let addr = self.locator.resolve(src).ok_or(MemError::Unresolved)?;
        src.write(addr, &value.to_le_bytes())
    }

    /// Write the desired value, if one is set. No-op otherwise.
    pub fn apply_desired(&self, src: &dyn MemorySource) -> Result<(), MemError> {
        match self.desired {
            Some(v) => self.write_value(src, v),
            None => Ok(()),
        }
    }
}

/// `{"F32": null}` is what `NaN` turns into in JSON, and reading that back failed
/// for the whole table. It is written as no value now, and read as one, so that
/// the tables saved like that open again.
mod number_or_none {
    use super::ScanValue;
    use serde::{de::Error, Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(v: &Option<ScanValue>, s: S) -> Result<S::Ok, S::Error> {
        v.filter(ScanValue::is_finite).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<ScanValue>, D::Error> {
        let raw = serde_json::Value::deserialize(d)?;
        let not_a_number =
            (raw.as_object()).is_some_and(|v| v.len() == 1 && v.values().all(|n| n.is_null()));
        if not_a_number {
            return Ok(None);
        }
        serde_json::from_value(raw).map_err(D::Error::custom)
    }
}

/// Write `bytes` beside `path`, then put that in its place: writing over the old
/// file directly loses it when the disk is full or the program dies half way.
fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let part = path.with_file_name(name);
    let write = || {
        let mut file = std::fs::File::create(&part)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&part, path)
    };
    write().inspect_err(|_| {
        let _ = std::fs::remove_file(&part);
    })
}

/// A named collection of [`TableEntry`] values, saveable to disk.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheatTable {
    pub version: u32,
    /// GameGene version that last wrote this file, e.g. "0.4.1". Recorded for
    /// diagnostics; not enforced on load (older files simply have it empty).
    #[serde(default)]
    pub app_version: String,
    /// Optional note about which game this table is for.
    #[serde(default)]
    pub game_hint: String,
    pub entries: Vec<TableEntry>,
    /// Monotonic id source. Skipped in JSON; recomputed on load.
    #[serde(skip)]
    next_id: u64,
}

impl Default for CheatTable {
    fn default() -> Self {
        CheatTable {
            version: TABLE_FORMAT_BASE,
            app_version: env!("CARGO_PKG_VERSION").to_owned(),
            game_hint: String::new(),
            entries: Vec::new(),
            next_id: 1,
        }
    }
}

impl CheatTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add an entry, assigning and returning its id. The `id` field of the
    /// passed entry is ignored and overwritten.
    pub fn add(&mut self, mut entry: TableEntry) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        entry.id = id;
        entry.desired = entry.desired.filter(ScanValue::is_finite);
        self.entries.push(entry);
        id
    }

    /// Remove an entry by id. Returns it and its place, for
    /// [`put_back`](Self::put_back).
    pub fn remove(&mut self, id: u64) -> Option<(usize, TableEntry)> {
        let at = self.entries.iter().position(|e| e.id == id)?;
        Some((at, self.entries.remove(at)))
    }

    /// Undo a [`remove`](Self::remove) from this table. The entry keeps its id,
    /// which nothing else got in the meantime.
    pub fn put_back(&mut self, at: usize, entry: TableEntry) {
        self.entries.insert(at.min(self.entries.len()), entry);
    }

    /// Drop every entry. `next_id` keeps counting up, so ids are never reused by
    /// entries added after a clear (a stale id can then never resolve to a new
    /// entry).
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut TableEntry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    /// Re-write every frozen entry's desired value. Errors on individual
    /// entries are collected, not fatal — a temporarily unresolvable pointer
    /// shouldn't stop the others from being enforced.
    pub fn tick_frozen(&self, src: &dyn MemorySource) -> Vec<(u64, MemError)> {
        let mut errors = Vec::new();
        for e in &self.entries {
            if e.frozen {
                if let Err(err) = e.apply_desired(src) {
                    errors.push((e.id, err));
                }
            }
        }
        errors
    }

    /// Serialize to pretty JSON, in the oldest format that can hold it.
    pub fn to_json(&self) -> Result<String, TableError> {
        let by_code = |e: &TableEntry| matches!(e.locator, Locator::Signature { .. });
        let table = CheatTable {
            version: if self.entries.iter().any(by_code) {
                TABLE_FORMAT_VERSION
            } else {
                TABLE_FORMAT_BASE
            },
            ..self.clone()
        };
        Ok(serde_json::to_string_pretty(&table)?)
    }

    /// Parse from JSON, rejecting unknown format versions.
    pub fn from_json(json: &str) -> Result<CheatTable, TableError> {
        /// Read on its own first: a newer format can hold entries this build
        /// cannot parse, and "newer" is a better answer than "not a table".
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        let Header { version } = serde_json::from_str(json)?;
        if !(TABLE_FORMAT_BASE..=TABLE_FORMAT_VERSION).contains(&version) {
            return Err(TableError::Version {
                found: version,
                supported: TABLE_FORMAT_VERSION,
            });
        }
        let mut table: CheatTable = serde_json::from_str(json)?;
        // Rebuild the id counter above the highest saved id.
        table.next_id = table.entries.iter().map(|e| e.id).max().unwrap_or(0) + 1;
        Ok(table)
    }

    /// Save to a file path. The file already there stays as it was unless the
    /// new one was written to the end.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<(), TableError> {
        replace_file(path.as_ref(), self.to_json()?.as_bytes())?;
        Ok(())
    }

    /// Load from a file path.
    pub fn load(path: impl AsRef<Path>) -> Result<CheatTable, TableError> {
        let json = std::fs::read_to_string(path)?;
        CheatTable::from_json(&json)
    }
}
