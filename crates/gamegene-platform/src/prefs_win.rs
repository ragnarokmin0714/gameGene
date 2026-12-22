//! PlayerPrefs over the Windows registry.
//!
//! Only `HKEY_CURRENT_USER`, only a key that already exists, and only the
//! rights each call needs: listing cannot write, and nothing here can create or
//! delete a key or a value.

use gamegene_core::{PrefStore, PrefsError, PrefsLocation, RawPref};
use windows::core::{HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SAM_FLAGS, REG_VALUE_TYPE,
};

pub struct RegistryPrefs;

/// The longest name a registry value can have, plus its terminator.
const MAX_NAME: usize = 16_384;

/// Turn a Win32 status into a result, with Windows' own wording.
fn check(status: WIN32_ERROR) -> Result<(), PrefsError> {
    if status == ERROR_SUCCESS {
        return Ok(());
    }
    let e = windows::core::Error::from(status.to_hresult());
    Err(PrefsError::Os(format!("{} ({})", e.message(), status.0)))
}

/// An open registry key, closed on drop.
struct Key(HKEY);

impl Key {
    fn open(at: &PrefsLocation, access: REG_SAM_FLAGS) -> Result<Key, PrefsError> {
        let subkey = at.subkey();
        let mut key = HKEY::default();
        // SAFETY: the name outlives the call, and `key` is a valid out-pointer.
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(&subkey),
                0,
                access,
                &mut key,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Err(PrefsError::NoSuchKey(format!("HKCU\\{subkey}")));
        }
        check(status)?;
        Ok(Key(key))
    }
}

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: the handle came from a successful open and is closed once.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

/// `name` with the terminator the API wants.
fn terminated(name: &[u16]) -> Vec<u16> {
    name.iter().copied().chain([0]).collect()
}

impl PrefStore for RegistryPrefs {
    fn list(&self, at: &PrefsLocation) -> Result<Vec<RawPref>, PrefsError> {
        let key = Key::open(at, KEY_QUERY_VALUE)?;
        let mut longest = 0u32;
        // SAFETY: only the one out-pointer is passed; the rest may be null.
        check(unsafe {
            RegQueryInfoKeyW(
                key.0,
                PWSTR::null(),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                Some(&mut longest),
                None,
                None,
            )
        })?;

        let mut out = Vec::new();
        let mut name = vec![0u16; MAX_NAME];
        let mut data = vec![0u8; longest as usize];
        let mut index = 0;
        loop {
            let mut name_len = name.len() as u32;
            let mut data_len = data.len() as u32;
            let mut kind = 0u32;
            // SAFETY: both buffers are as long as the lengths passed with them.
            let status = unsafe {
                RegEnumValueW(
                    key.0,
                    index,
                    PWSTR(name.as_mut_ptr()),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
            };
            if status == ERROR_NO_MORE_ITEMS {
                return Ok(out);
            }
            if status == ERROR_MORE_DATA {
                // The game grew a value since the size was asked for.
                let grown = (data_len as usize).max(data.len() * 2).max(64);
                data.resize(grown, 0);
                continue;
            }
            check(status)?;
            out.push(RawPref {
                name: name[..name_len as usize].to_vec(),
                kind,
                data: data[..data_len as usize].to_vec(),
            });
            index += 1;
        }
    }

    fn read(&self, at: &PrefsLocation, name: &[u16]) -> Result<Option<RawPref>, PrefsError> {
        let key = Key::open(at, KEY_QUERY_VALUE)?;
        let wide = terminated(name);
        let mut data = vec![0u8; 256];
        loop {
            let mut kind = REG_VALUE_TYPE::default();
            let mut len = data.len() as u32;
            // SAFETY: `wide` is terminated and `data` is `len` bytes long.
            let status = unsafe {
                RegQueryValueExW(
                    key.0,
                    PCWSTR(wide.as_ptr()),
                    None,
                    Some(&mut kind),
                    Some(data.as_mut_ptr()),
                    Some(&mut len),
                )
            };
            if status == ERROR_FILE_NOT_FOUND {
                return Ok(None);
            }
            if status == ERROR_MORE_DATA {
                data.resize((len as usize).max(data.len() * 2), 0);
                continue;
            }
            check(status)?;
            data.truncate(len as usize);
            return Ok(Some(RawPref {
                name: name.to_vec(),
                kind: kind.0,
                data,
            }));
        }
    }

    fn write(&self, at: &PrefsLocation, pref: &RawPref) -> Result<(), PrefsError> {
        let key = Key::open(at, KEY_SET_VALUE)?;
        let wide = terminated(&pref.name);
        // SAFETY: `wide` is terminated; the data slice carries its own length.
        check(unsafe {
            RegSetValueExW(
                key.0,
                PCWSTR(wide.as_ptr()),
                0,
                REG_VALUE_TYPE(pref.kind),
                Some(&pref.data),
            )
        })
    }
}

/// These run on the Windows CI, against a key of their own.
#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::prefs::{key_hashes, load, overwrite};
    use gamegene_core::PrefValue;
    use windows::Win32::System::Registry::{RegCreateKeyW, RegDeleteTreeW};

    /// A scratch key under `HKCU\Software\GameGene-test-<pid>`, removed on drop.
    struct Scratch(String);

    impl Scratch {
        fn new() -> (Scratch, PrefsLocation) {
            let company = format!("GameGene-test-{}", std::process::id());
            let at = PrefsLocation::new(&company, "Hero").unwrap();
            let mut key = HKEY::default();
            // SAFETY: as in `Key::open`.
            let made =
                unsafe { RegCreateKeyW(HKEY_CURRENT_USER, &HSTRING::from(at.subkey()), &mut key) };
            check(made).unwrap();
            drop(Key(key));
            (Scratch(format!("Software\\{company}")), at)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // SAFETY: deletes only the key this test created.
            let _ = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, &HSTRING::from(&self.0)) };
        }
    }

    #[test]
    fn values_survive_the_real_registry_exactly() {
        let (_scratch, at) = Scratch::new();
        let store = RegistryPrefs;
        assert!(store.list(&at).unwrap().is_empty());

        let put = |key: &str, kind: u32, data: &[u8]| {
            let name = format!("{key}_h{}", key_hashes(key)[0]);
            let raw = RawPref {
                name: name.encode_utf16().collect(),
                kind,
                data: data.to_vec(),
            };
            store.write(&at, &raw).unwrap();
            raw
        };
        // An eight-byte REG_DWORD is the odd one: the registry must take it.
        let float = put("volume", 4, &0.5f64.to_le_bytes());
        put("金錢", 3, b"2135\0");
        put("slot", 3, &[b'x'; 100_000]);

        let list = load(&store, &at).unwrap();
        assert_eq!(list.len(), 3);
        let gold = list.iter().find(|p| p.matches("金錢")).unwrap();
        assert!(gold.verified);
        assert_eq!(gold.value, PrefValue::Text("2135".into()));

        let before = overwrite(&store, &at, gold, &PrefValue::Text("99999".into())).unwrap();
        assert_eq!(before.data, b"2135\0");
        let now = store.read(&at, &gold.raw.name).unwrap().unwrap();
        assert_eq!(now.data, b"99999\0");
        assert_eq!(store.read(&at, &float.name).unwrap(), Some(float));
        assert_eq!(store.read(&at, &[u16::from(b'?')]).unwrap(), None);
    }

    #[test]
    fn a_missing_key_is_named_and_not_created() {
        let at = PrefsLocation::new("GameGene-no-such-company", "x").unwrap();
        for _ in 0..2 {
            assert_eq!(
                RegistryPrefs.list(&at),
                Err(PrefsError::NoSuchKey(
                    r"HKCU\Software\GameGene-no-such-company\x".into()
                ))
            );
        }
    }
}
