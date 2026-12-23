//! PlayerPrefs naming, decoding and safe overwriting, with no registry.

use gamegene_core::prefs::{
    key_hashes, load, overwrite, to_reg_file, MockPrefs, Pref, PrefStore, PrefValue, PrefsLocation,
    RawPref, REG_BINARY, REG_DWORD,
};
use gamegene_core::PrefsError;

fn at() -> PrefsLocation {
    PrefsLocation::new("Acme", "Hero").unwrap()
}

fn raw(name: &str, kind: u32, data: &[u8]) -> RawPref {
    RawPref {
        name: name.encode_utf16().collect(),
        kind,
        data: data.to_vec(),
    }
}

fn text(s: &str) -> PrefValue {
    PrefValue::Text(s.into())
}

#[test]
fn the_hash_matches_names_unity_really_writes() {
    // The first is the example in Unity's PlayerPrefs documentation; the rest
    // are in the registry of practically every machine with a Unity game.
    for (key, hash) in [
        ("DeckBase", 3232628825),
        ("unity.cloud_userid", 2665564582),
        ("Screenmanager Resolution Width", 182942802),
        ("UnityGraphicsQuality", 1669003810),
    ] {
        assert_eq!(key_hashes(key), [hash; 3], "{key}");
    }
}

#[test]
fn each_type_decodes_and_encodes_the_way_unity_stores_it() {
    let store = MockPrefs::default();
    for (name, kind, data, want) in [
        (
            "i_h1",
            REG_DWORD,
            &(-7i32).to_le_bytes()[..],
            PrefValue::Int(-7),
        ),
        (
            "f_h2",
            REG_DWORD,
            &1.5f64.to_le_bytes()[..],
            PrefValue::Float(1.5),
        ),
        ("s_h3", REG_BINARY, "金錢\0".as_bytes(), text("金錢")),
        ("empty_h4", REG_BINARY, b"\0", text("")),
    ] {
        store.clear();
        store.set_raw(raw(name, kind, data));
        let list = load(&store, &at()).unwrap();
        assert_eq!(list[0].value, want);
        // Writing the same value back must reproduce the same bytes.
        overwrite(&store, &at(), &list[0], &want).unwrap();
        assert_eq!(store.list(&at()).unwrap(), [raw(name, kind, data)]);
    }
}

#[test]
fn what_unity_does_not_write_is_shown_but_not_editable() {
    for (kind, data) in [
        (REG_BINARY, &[0xFF, 0xFE, 0x00][..]),  // not UTF-8
        (REG_DWORD, &0.1f64.to_le_bytes()[..]), // a double no float widens to
        (REG_DWORD, &[1, 2][..]),
        (1, b"a\0\0\0"), // REG_SZ
    ] {
        let p = Pref::decode(raw("x_h1", kind, data)).unwrap();
        assert_eq!(p.value, PrefValue::Unknown);
        assert_eq!(p.value.parse_like("1"), Err(PrefsError::NotEditable));
        let store = MockPrefs::default();
        store.set_raw(p.raw.clone());
        assert!(overwrite(&store, &at(), &p, &PrefValue::Unknown).is_err());
    }
}

#[test]
fn values_not_named_like_player_prefs_are_never_listed() {
    let store = MockPrefs::default();
    for name in ["Run", "", "_h", "OneDrive_home", "a_h12x", "a_h99999999999"] {
        store.set_raw(raw(name, REG_BINARY, b"x\0"));
    }
    assert!(load(&store, &at()).unwrap().is_empty());
    // A key may itself contain the separator.
    store.set("a_h1", PrefValue::Int(1));
    let list = load(&store, &at()).unwrap();
    assert_eq!((list[0].key.as_str(), list[0].verified), ("a_h1", true));
}

#[test]
fn a_garbled_name_is_still_found_by_its_real_key() {
    let hash = key_hashes("金錢")[1];
    let p = Pref::decode(raw(&format!("??_h{hash}"), REG_BINARY, b"2135\0")).unwrap();
    assert!(!p.verified);
    assert!(p.matches("金錢"));
    assert!(p.matches("213"), "part of the value");
    assert!(!p.matches("體力"));

    let p = Pref::decode(raw("Gold_h1", REG_DWORD, &[1, 0, 0, 0])).unwrap();
    assert!(p.matches(" gOLD ") && p.matches(""));
}

/// Unity garbles a key that is not plain ASCII, but games tend to keep a list of
/// their own keys as text, and text survives.
#[test]
fn garbled_names_are_restored_from_text_the_game_stores() {
    let garbled = |key: &str, variant: usize, value: &[u8]| {
        let hash = key_hashes(key)[variant];
        raw(&format!("\u{91d1}?\u{e000}_h{hash}"), REG_BINARY, value)
    };
    let store = MockPrefs::default();
    store.set_raw(garbled("金錢", 1, b"2135\0"));
    store.set_raw(garbled("天數", 0, b"3\0"));
    store.set_raw(garbled("お金", 2, b"8\0"));
    store.set_raw(garbled("沒人提過", 1, b"5\0"));
    store.set("KeyList", text("HP,金錢, 天數,AP"));
    store.set("save", text(r#"{"お金":"8","名前":"x"}"#));
    let list = load(&store, &at()).unwrap();
    let named = |value: &str| {
        let p = list.iter().find(|p| p.value == text(value)).unwrap();
        (p.key.as_str(), p.verified)
    };
    assert_eq!(named("2135"), ("金錢", true));
    assert_eq!(named("3"), ("天數", true));
    assert_eq!(named("8"), ("お金", true));
    assert!(!named("5").1, "no text names it, so it stays as stored");
    assert!(list.iter().any(|p| p.matches("天")), "part of a name");

    // The name shown is new; the one written to is the one that was read.
    let gold = list.iter().find(|p| p.key == "金錢").unwrap();
    overwrite(&store, &at(), gold, &text("99999")).unwrap();
    assert_eq!(store.list(&at()).unwrap().len(), 6, "no value was added");
    let written = store.read(&at(), &gold.raw.name).unwrap().unwrap();
    assert_eq!(written.data, b"99999\0");
}

#[test]
fn an_edit_keeps_the_type_and_refuses_what_does_not_fit() {
    assert_eq!(PrefValue::Int(1).parse_like(" 99 "), Ok(PrefValue::Int(99)));
    assert_eq!(text("1").parse_like(" 99"), Ok(text(" 99")), "verbatim");
    for (was, new) in [
        (PrefValue::Int(1), "1.5"),
        (PrefValue::Int(1), "4294967296"),
        (PrefValue::Float(1.0), "NaN"),
        (PrefValue::Float(1.0), "1e99"),
        (text("a"), "b\0c"),
    ] {
        assert_eq!(was.parse_like(new), Err(PrefsError::BadValue(new.into())));
    }
    assert!(text("2135").stops_being_a_number("21a"));
    assert!(!text("2135").stops_being_a_number("99999"));
    assert!(!text("Alice").stops_being_a_number("Bob"));
}

#[test]
fn overwrite_returns_what_was_really_there() {
    let store = MockPrefs::default();
    store.set("gold", text("10"));
    let listed = load(&store, &at()).unwrap().remove(0);
    // The game spends some between the listing and the edit.
    store.set("gold", text("7"));
    let before = overwrite(&store, &at(), &listed, &text("999")).unwrap();
    assert_eq!(before.data, b"7\0", "undo goes back to this, not to 10");
    assert_eq!(load(&store, &at()).unwrap()[0].value, text("999"));
}

#[test]
fn overwrite_refuses_a_value_that_is_gone_or_changed_type() {
    let store = MockPrefs::default();
    store.set("gold", text("10"));
    let listed = load(&store, &at()).unwrap().remove(0);
    store.set("gold", PrefValue::Int(10));
    let refused = overwrite(&store, &at(), &listed, &text("999"));
    assert_eq!(refused, Err(PrefsError::Gone));
    assert_eq!(load(&store, &at()).unwrap()[0].value, PrefValue::Int(10));

    store.clear();
    let refused = overwrite(&store, &at(), &listed, &text("999"));
    assert_eq!(refused, Err(PrefsError::Gone));
    assert!(store.list(&at()).unwrap().is_empty(), "never created");
}

#[test]
fn a_location_is_two_plain_names() {
    let l = PrefsLocation::from_app_info("\u{feff}Yoü Studio\r\nHero: II\r\n").unwrap();
    assert_eq!(l.subkey(), r"Software\Yoü Studio\Hero: II");
    assert_eq!((l.company(), l.product()), ("Yoü Studio", "Hero: II"));
    for (c, p) in [
        ("", "x"),
        ("x", " "),
        (r"Microsoft\Windows", "Run"),
        ("a\0", "b"),
    ] {
        assert!(PrefsLocation::new(c, p).is_err(), "{c:?} {p:?}");
    }
    assert!(PrefsLocation::from_app_info("only one line").is_err());
}

#[test]
fn the_backup_is_a_reg_file_with_exact_types_and_bytes() {
    let store = MockPrefs::default();
    store.set_raw(raw(r#"a"b\c_h1"#, REG_DWORD, &1.5f64.to_le_bytes()));
    store.set_raw(raw("金錢_h2", REG_BINARY, b"10\0"));
    store.set_raw(raw("long_h3", REG_BINARY, &[7; 26]));
    let bytes = to_reg_file(&at(), &load(&store, &at()).unwrap());
    assert_eq!(bytes[..2], [0xFF, 0xFE], "little-endian byte-order mark");
    let units: Vec<u16> = bytes[2..]
        .chunks(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .collect();
    assert_eq!(
        String::from_utf16(&units).unwrap(),
        "Windows Registry Editor Version 5.00\r\n\r\n\
         [HKEY_CURRENT_USER\\Software\\Acme\\Hero]\r\n\
         \"a\\\"b\\\\c_h1\"=hex(4):00,00,00,00,00,00,f8,3f\r\n\
         \"long_h3\"=hex(3):07,07,07,07,07,07,07,07,07,07,07,07,07,07,07,07,07,07,07,07,\
         07,07,07,07,07,\\\r\n  07\r\n\
         \"金錢_h2\"=hex(3):31,30,00\r\n"
    );
}
