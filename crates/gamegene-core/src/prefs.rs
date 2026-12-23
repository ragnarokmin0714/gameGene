//! Unity *PlayerPrefs*, the way a Windows build stores them.
//!
//! Some games never hold a stat as a number between two uses: they keep it as
//! text in PlayerPrefs and parse it each time it is needed. No value scan can
//! find such a number, because there is no address where it stays. It does stay
//! in the registry, under `HKCU\Software\<company>\<product>`, and this module
//! reads and rewrites it there.
//!
//! Everything here is pure: naming, decoding, encoding and the rules for a safe
//! overwrite. The registry itself is behind [`PrefStore`], which the platform
//! crate implements, so all of it is tested with no registry at all.
//!
//! What Unity writes:
//! - the value's **name** is `<key>_h<hash>`. The registry ignores case and
//!   PlayerPrefs keys do not, so a hash of the key keeps `Gold` and `gold`
//!   apart. See [`key_hashes`].
//! - an **int** is a `REG_DWORD`; a **float** is *also* marked `REG_DWORD` but
//!   carries the eight bytes of a `double`; a **string** is `REG_BINARY`,
//!   UTF-8 with a terminating NUL.

use crate::error::PrefsError;
use std::collections::HashMap;

/// `REG_BINARY`: how a string is stored.
pub const REG_BINARY: u32 = 3;
/// `REG_DWORD`: how an int is stored, and (with eight bytes) a float.
pub const REG_DWORD: u32 = 4;

/// Which game's PlayerPrefs: the company and product name in its build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefsLocation {
    company: String,
    product: String,
}

impl PrefsLocation {
    /// Both names are one registry key each. A backslash would silently reach a
    /// *different* key, so it is refused rather than passed on.
    pub fn new(company: &str, product: &str) -> Result<Self, PrefsError> {
        let clean = |s: &str| {
            let s = s.trim();
            let bad = s.is_empty() || s.contains(['\\', '\0', '\r', '\n']);
            (!bad)
                .then(|| s.to_owned())
                .ok_or_else(|| PrefsError::BadLocation(s.to_owned()))
        };
        Ok(PrefsLocation {
            company: clean(company)?,
            product: clean(product)?,
        })
    }

    /// From `<Game>_Data/app.info`, which a Unity build ships beside the
    /// executable: the company name on the first line, the product on the
    /// second.
    pub fn from_app_info(text: &str) -> Result<Self, PrefsError> {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        Self::new(
            lines.next().unwrap_or_default(),
            lines.next().unwrap_or_default(),
        )
    }

    pub fn company(&self) -> &str {
        &self.company
    }

    pub fn product(&self) -> &str {
        &self.product
    }

    /// The key below `HKEY_CURRENT_USER`.
    pub fn subkey(&self) -> String {
        format!(r"Software\{}\{}", self.company, self.product)
    }
}

/// One registry value exactly as stored.
///
/// The name stays UTF-16: writing back must hit the very value that was read,
/// and a name that is not valid text would not survive a trip through `String`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPref {
    pub name: Vec<u16>,
    pub kind: u32,
    pub data: Vec<u8>,
}

/// A value decoded into what the game stored.
#[derive(Debug, Clone, PartialEq)]
pub enum PrefValue {
    Int(i32),
    Float(f32),
    Text(String),
    /// Not a form Unity writes. Shown, never edited.
    Unknown,
}

impl PrefValue {
    fn decode(kind: u32, data: &[u8]) -> PrefValue {
        if let (REG_DWORD, Ok(b)) = (kind, <[u8; 4]>::try_from(data)) {
            return PrefValue::Int(i32::from_le_bytes(b));
        }
        if let (REG_DWORD, Ok(b)) = (kind, <[u8; 8]>::try_from(data)) {
            // Unity widened a `float` to get these bytes. Anything that does
            // not narrow back exactly was not written that way.
            let wide = f64::from_le_bytes(b);
            let narrow = wide as f32;
            if narrow.is_finite() && f64::from(narrow) == wide {
                return PrefValue::Float(narrow);
            }
            return PrefValue::Unknown;
        }
        if kind == REG_BINARY {
            let text = data.strip_suffix(&[0]).unwrap_or(data);
            if let Ok(s) = std::str::from_utf8(text) {
                return PrefValue::Text(s.to_owned());
            }
        }
        PrefValue::Unknown
    }

    /// Parse `text` as a new value *of the same kind as this one*. The game
    /// asks for a key by type, and answers with its default if the type is not
    /// the one stored, so an edit never changes the type.
    pub fn parse_like(&self, text: &str) -> Result<PrefValue, PrefsError> {
        let bad = || PrefsError::BadValue(text.to_owned());
        Ok(match self {
            PrefValue::Int(_) => PrefValue::Int(text.trim().parse().map_err(|_| bad())?),
            PrefValue::Float(_) => {
                let v: f32 = text.trim().parse().map_err(|_| bad())?;
                if !v.is_finite() {
                    return Err(bad());
                }
                PrefValue::Float(v)
            }
            // A NUL would end the string early when the game reads it.
            PrefValue::Text(_) if text.contains('\0') => return Err(bad()),
            PrefValue::Text(_) => PrefValue::Text(text.to_owned()),
            PrefValue::Unknown => return Err(PrefsError::NotEditable),
        })
    }

    /// `(registry type, bytes)`, or `None` for [`PrefValue::Unknown`].
    fn encode(&self) -> Option<(u32, Vec<u8>)> {
        Some(match self {
            PrefValue::Int(v) => (REG_DWORD, v.to_le_bytes().to_vec()),
            PrefValue::Float(v) => (REG_DWORD, f64::from(*v).to_le_bytes().to_vec()),
            PrefValue::Text(s) => {
                let mut b = s.clone().into_bytes();
                b.push(0);
                (REG_BINARY, b)
            }
            PrefValue::Unknown => return None,
        })
    }

    /// The value as the user reads and types it.
    pub fn display(&self) -> String {
        match self {
            PrefValue::Int(v) => v.to_string(),
            PrefValue::Float(v) => v.to_string(),
            PrefValue::Text(s) => s.clone(),
            PrefValue::Unknown => String::new(),
        }
    }

    /// Whether replacing this text with `new` turns a number into something
    /// that is not one. A game that parses its text falls back to a default (or
    /// throws) on such a value, so the edit deserves a warning.
    pub fn stops_being_a_number(&self, new: &str) -> bool {
        let number = |s: &str| s.trim().parse::<f64>().is_ok_and(f64::is_finite);
        matches!(self, PrefValue::Text(old) if number(old) && !number(new))
    }
}

/// One PlayerPrefs entry.
#[derive(Debug, Clone, PartialEq)]
pub struct Pref {
    pub raw: RawPref,
    /// The key as the game spells it, without the hash.
    pub key: String,
    /// Whether the hash confirms `key`. A key that is not plain ASCII is damaged
    /// on its way into the registry. [`load`] gives it its name back if it can;
    /// if not, this is false, the key reads as garbage, and searching for the
    /// real key still finds it.
    pub verified: bool,
    pub value: PrefValue,
    hash: u32,
}

impl Pref {
    /// `None` when the value is not named the way PlayerPrefs names them. That
    /// is also what keeps the editor off everything else in the registry.
    pub fn decode(raw: RawPref) -> Option<Pref> {
        let name = String::from_utf16_lossy(&raw.name);
        let (key, hash) = name.rsplit_once("_h")?;
        if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let hash: u32 = hash.parse().ok()?;
        Some(Pref {
            verified: key_hashes(key).contains(&hash),
            key: key.to_owned(),
            value: PrefValue::decode(raw.kind, &raw.data),
            hash,
            raw,
        })
    }

    /// Whether `query` finds this entry: part of the key or of the value,
    /// ignoring case, or the exact key even if the stored name is garbled.
    pub fn matches(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() || key_hashes(q).contains(&self.hash) {
            return true;
        }
        let q = q.to_lowercase();
        self.key.to_lowercase().contains(&q) || self.value.display().to_lowercase().contains(&q)
    }

    /// This entry holding `value` instead, ready to be stored.
    fn with(&self, value: &PrefValue) -> Option<RawPref> {
        let (kind, data) = value.encode()?;
        Some(RawPref {
            name: self.raw.name.clone(),
            kind,
            data,
        })
    }
}

/// The hash Unity appends to a key: djb2 with xor, 32-bit.
///
/// Checked against the example in Unity's own documentation. For an ASCII key
/// there is one answer. For any other key it depends on what is fed in, which
/// is not documented: UTF-8 bytes (as unsigned or as C's signed `char`) or
/// UTF-16 units. All three are given; a match on any identifies the key.
pub fn key_hashes(key: &str) -> [u32; 3] {
    fn djb2(units: impl Iterator<Item = u32>) -> u32 {
        units.fold(5381, |h: u32, c| h.wrapping_mul(33) ^ c)
    }
    [
        djb2(key.bytes().map(u32::from)),
        djb2(key.bytes().map(|b| b as i8 as u32)),
        djb2(key.encode_utf16().map(u32::from)),
    ]
}

/// Where PlayerPrefs live. Implemented over the registry on Windows.
///
/// There is deliberately no way to create or delete a value here.
pub trait PrefStore: Send + Sync {
    /// Every value under the location, whatever it is named.
    fn list(&self, at: &PrefsLocation) -> Result<Vec<RawPref>, PrefsError>;
    /// One value by its exact name, or `None` if there is none.
    fn read(&self, at: &PrefsLocation, name: &[u16]) -> Result<Option<RawPref>, PrefsError>;
    /// Overwrite one value. Call [`overwrite`] instead, which checks first.
    fn write(&self, at: &PrefsLocation, pref: &RawPref) -> Result<(), PrefsError>;
}

/// Longest key looked for when giving garbled ones their names back, in bytes.
const MAX_KEY: usize = 256;

/// Give keys that were garbled in the registry their real names back.
///
/// The damage cannot be undone from the name itself, but the hash beside it was
/// made from the real key. Games that list or save their own keys spell them out
/// in the values, which are stored intact, so every piece of text there is tried
/// against the hashes. A match is as good as the check a readable name passes.
fn restore_names(prefs: &mut [Pref]) {
    let mut garbled: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, p) in prefs.iter().enumerate().filter(|(_, p)| !p.verified) {
        garbled.entry(p.hash).or_default().push(i);
    }
    if garbled.is_empty() {
        return;
    }
    let mut found: Vec<(usize, String)> = Vec::new();
    for p in prefs.iter() {
        let PrefValue::Text(text) = &p.value else {
            continue;
        };
        let pieces = text.split([',', ';', '|', ':', '"', '\n', '\r', '\t']);
        for piece in std::iter::once(&text[..]).chain(pieces) {
            let piece = piece.trim();
            // An ASCII key is stored undamaged, so it is never the one missing.
            if piece.len() > MAX_KEY || piece.is_ascii() {
                continue;
            }
            for hash in key_hashes(piece) {
                for i in garbled.remove(&hash).into_iter().flatten() {
                    found.push((i, piece.to_owned()));
                }
            }
        }
        if garbled.is_empty() {
            break;
        }
    }
    for (i, key) in found {
        prefs[i].key = key;
        prefs[i].verified = true;
    }
}

/// The game's PlayerPrefs, sorted by key.
pub fn load(store: &dyn PrefStore, at: &PrefsLocation) -> Result<Vec<Pref>, PrefsError> {
    let mut out: Vec<Pref> = (store.list(at)?.into_iter())
        .filter_map(Pref::decode)
        .collect();
    restore_names(&mut out);
    out.sort_by_cached_key(|p| (p.key.to_lowercase(), p.hash));
    Ok(out)
}

/// Replace `pref`'s value and return what was there *just before*, for undo.
///
/// Refuses if the value is gone or has become another type since it was listed:
/// the game is running and owns this data, so the list may be out of date.
pub fn overwrite(
    store: &dyn PrefStore,
    at: &PrefsLocation,
    pref: &Pref,
    value: &PrefValue,
) -> Result<RawPref, PrefsError> {
    let new = pref.with(value).ok_or(PrefsError::NotEditable)?;
    let before = store.read(at, &new.name)?.ok_or(PrefsError::Gone)?;
    if std::mem::discriminant(&PrefValue::decode(before.kind, &before.data))
        != std::mem::discriminant(value)
    {
        return Err(PrefsError::Gone);
    }
    store.write(at, &new)?;
    Ok(before)
}

/// The listed values as a `.reg` file: a backup the user can restore by
/// double-clicking, with or without this tool.
///
/// Every value is written as `hex(type)`, which keeps the exact type and bytes
/// of the ones `regedit` has no notation for, such as an eight-byte
/// `REG_DWORD`. The result is UTF-16 with a byte-order mark, as regedit expects.
pub fn to_reg_file(at: &PrefsLocation, prefs: &[Pref]) -> Vec<u8> {
    let mut out: Vec<u16> = vec![0xFEFF];
    let mut text = |s: &str| out.extend(s.encode_utf16());
    text("Windows Registry Editor Version 5.00\r\n\r\n");
    text(&format!("[HKEY_CURRENT_USER\\{}]\r\n", at.subkey()));
    for p in prefs {
        out.push(u16::from(b'"'));
        for &unit in &p.raw.name {
            if unit == u16::from(b'"') || unit == u16::from(b'\\') {
                out.push(u16::from(b'\\'));
            }
            out.push(unit);
        }
        // Wrapped the way regedit wraps its own exports: a save slot kept in
        // PlayerPrefs would otherwise be one line of several megabytes.
        let hex = (p.raw.data.chunks(25))
            .map(|row| row.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>())
            .map(|row| row.join(","))
            .collect::<Vec<_>>()
            .join(",\\\r\n  ");
        out.extend(format!("\"=hex({:x}):{hex}\r\n", p.raw.kind).encode_utf16());
    }
    out.into_iter().flat_map(u16::to_le_bytes).collect()
}

/// A [`PrefStore`] in memory, for tests here and in the app.
#[derive(Default)]
pub struct MockPrefs {
    values: std::sync::Mutex<Vec<RawPref>>,
}

impl MockPrefs {
    /// Store `value` under `key`, named and encoded as Unity would.
    pub fn set(&self, key: &str, value: PrefValue) {
        let (kind, data) = value.encode().expect("a value Unity can store");
        let name = format!("{key}_h{}", key_hashes(key)[0]);
        self.set_raw(RawPref {
            name: name.encode_utf16().collect(),
            kind,
            data,
        });
    }

    pub fn set_raw(&self, pref: RawPref) {
        let mut values = self.values.lock().unwrap();
        values.retain(|v| v.name != pref.name);
        values.push(pref);
    }

    pub fn clear(&self) {
        self.values.lock().unwrap().clear();
    }
}

impl PrefStore for MockPrefs {
    fn list(&self, _at: &PrefsLocation) -> Result<Vec<RawPref>, PrefsError> {
        Ok(self.values.lock().unwrap().clone())
    }

    fn read(&self, _at: &PrefsLocation, name: &[u16]) -> Result<Option<RawPref>, PrefsError> {
        let values = self.values.lock().unwrap();
        Ok(values.iter().find(|v| v.name == name).cloned())
    }

    fn write(&self, _at: &PrefsLocation, pref: &RawPref) -> Result<(), PrefsError> {
        self.set_raw(pref.clone());
        Ok(())
    }
}
