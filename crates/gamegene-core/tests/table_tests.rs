//! Cheat-table tests: locator resolution, apply/freeze, and round-trip save.

use gamegene_core::mock::MockMemory;
use gamegene_core::process::MemorySource;
use gamegene_core::table::{CheatTable, Locator, TableEntry};
use gamegene_core::value::{ScanValue, ValueType};

const MOD_BASE: u64 = 0x400000;

fn entry(label: &str, locator: Locator, desired: Option<ScanValue>) -> TableEntry {
    TableEntry {
        id: 0,
        label: label.to_string(),
        value_type: ValueType::I32,
        locator,
        desired,
        frozen: false,
        notes: String::new(),
    }
}

#[test]
fn module_offset_resolves_and_writes() {
    let mem = MockMemory::new(MOD_BASE, 0x1000).with_module("game.exe", MOD_BASE);
    mem.poke(MOD_BASE + 0x100, &50i32.to_le_bytes());

    let e = entry(
        "HP",
        Locator::ModuleOffset {
            module: "game.exe".into(),
            offset: 0x100,
        },
        Some(ScanValue::I32(9999)),
    );

    assert_eq!(e.read_current(&mem), Some(ScanValue::I32(50)));
    e.apply_desired(&mem).unwrap();
    assert_eq!(e.read_current(&mem), Some(ScanValue::I32(9999)));
}

#[test]
fn absolute_locator_reads_back() {
    let mem = MockMemory::new(MOD_BASE, 0x1000);
    mem.poke(MOD_BASE + 0x20, &7i32.to_le_bytes());
    let e = entry("XP", Locator::Absolute(MOD_BASE + 0x20), None);
    assert_eq!(e.read_current(&mem), Some(ScanValue::I32(7)));
}

#[test]
fn pointer_chain_resolves() {
    // Layout in a module-based buffer:
    //   [MOD_BASE + 0x10]  holds a pointer -> MOD_BASE + 0x200
    //   final address = (MOD_BASE + 0x200) + 0x8 holds the target value 1234
    let mem = MockMemory::new(MOD_BASE, 0x1000).with_module("game.exe", MOD_BASE);
    mem.poke(MOD_BASE + 0x10, &(MOD_BASE + 0x200).to_le_bytes());
    mem.poke(MOD_BASE + 0x208, &1234i32.to_le_bytes());

    let e = entry(
        "Gil",
        Locator::Pointer {
            module: "game.exe".into(),
            base_offset: 0x10,
            offsets: vec![0x8],
        },
        None,
    );
    assert_eq!(e.read_current(&mem), Some(ScanValue::I32(1234)));
}

#[test]
fn missing_module_does_not_resolve() {
    let mem = MockMemory::new(MOD_BASE, 0x100); // no modules registered
    let e = entry(
        "HP",
        Locator::ModuleOffset {
            module: "ghost.exe".into(),
            offset: 0,
        },
        Some(ScanValue::I32(1)),
    );
    assert_eq!(e.read_current(&mem), None);
    assert!(e.apply_desired(&mem).is_err());
}

#[test]
fn add_assigns_incrementing_ids_and_remove_works() {
    let mut table = CheatTable::new();
    let id1 = table.add(entry("HP", Locator::Absolute(1), None));
    let id2 = table.add(entry("MP", Locator::Absolute(2), None));
    assert_ne!(id1, id2);
    assert_eq!(table.entries.len(), 2);
    let (at, removed) = table.remove(id1).unwrap();
    assert_eq!((at, removed.id), (0, id1));
    assert!(table.remove(id1).is_none());
    assert_eq!(table.entries.len(), 1);
}

#[test]
fn json_round_trip_preserves_entries_and_bumps_next_id() {
    let mut table = CheatTable::new();
    table.game_hint = "Some Single-Player RPG".into();
    let id = table.add(entry(
        "HP",
        Locator::ModuleOffset {
            module: "game.exe".into(),
            offset: 0x1234,
        },
        Some(ScanValue::I32(9999)),
    ));

    let json = table.to_json().unwrap();
    let mut loaded = CheatTable::from_json(&json).unwrap();

    assert_eq!(loaded.entries.len(), 1);
    assert_eq!(loaded.entries[0].label, "HP");
    assert_eq!(loaded.entries[0].id, id);

    // The rebuilt id counter must not collide with the loaded entry.
    let new_id = loaded.add(entry("MP", Locator::Absolute(0), None));
    assert!(new_id > id);
}

/// A note on an entry survives the save/load round-trip — the whole point of
/// the field is that a table reopened weeks later still explains itself.
#[test]
fn notes_survive_the_round_trip() {
    let mut table = CheatTable::new();
    let id = table.add(entry("Gold", Locator::Absolute(0x1000), None));
    table.get_mut(id).unwrap().notes = "cached copy - freeze this AND the source at +0x18".into();

    let loaded = CheatTable::from_json(&table.to_json().unwrap()).unwrap();
    assert_eq!(
        loaded.entries[0].notes,
        "cached copy - freeze this AND the source at +0x18"
    );
}

/// A table written before the notes field existed still loads: the field is
/// `#[serde(default)]`, so an old file's missing `notes` becomes empty rather
/// than failing the whole load.
#[test]
fn an_old_table_without_notes_still_loads() {
    let json = r#"{
        "version": 1,
        "game_hint": "",
        "entries": [
            {
                "id": 1,
                "label": "HP",
                "value_type": "I32",
                "locator": { "Absolute": 4096 },
                "desired": null,
                "frozen": false
            }
        ]
    }"#;
    let loaded = CheatTable::from_json(json).expect("a pre-notes table must still load");
    assert_eq!(loaded.entries.len(), 1);
    assert_eq!(loaded.entries[0].notes, "");
}

#[test]
fn rejects_unknown_format_version() {
    let json = r#"{"version":9999,"game_hint":"","entries":[]}"#;
    let err = CheatTable::from_json(json).unwrap_err();
    assert!(matches!(
        err,
        gamegene_core::error::TableError::Version { found: 9999, .. }
    ));
}

#[test]
fn tick_frozen_only_writes_frozen_entries() {
    let mem = MockMemory::new(MOD_BASE, 0x1000).with_module("game.exe", MOD_BASE);
    mem.poke(MOD_BASE + 0x10, &1i32.to_le_bytes());
    mem.poke(MOD_BASE + 0x20, &1i32.to_le_bytes());

    let mut table = CheatTable::new();
    let frozen = TableEntry {
        frozen: true,
        ..entry(
            "frozen",
            Locator::ModuleOffset {
                module: "game.exe".into(),
                offset: 0x10,
            },
            Some(ScanValue::I32(777)),
        )
    };
    table.add(frozen);
    table.add(entry(
        "not-frozen",
        Locator::ModuleOffset {
            module: "game.exe".into(),
            offset: 0x20,
        },
        Some(ScanValue::I32(777)),
    ));

    let errs = table.tick_frozen(&mem);
    assert!(errs.is_empty());

    let read = |off: u64| {
        let mut b = [0u8; 4];
        mem.read(MOD_BASE + off, &mut b).unwrap();
        i32::from_le_bytes(b)
    };
    assert_eq!(read(0x10), 777); // frozen entry was enforced
    assert_eq!(read(0x20), 1); // untouched
}

#[test]
fn file_stem_from_game_name() {
    use gamegene_core::table::table_file_stem;

    // A Windows exe: drop the suffix.
    assert_eq!(
        table_file_stem("eldenring.exe").as_deref(),
        Some("eldenring")
    );
    assert_eq!(table_file_stem("Game.EXE").as_deref(), Some("Game"));
    // Spaces and punctuation collapse to single underscores, none at the ends.
    assert_eq!(
        table_file_stem("Hollow Knight").as_deref(),
        Some("Hollow_Knight")
    );
    assert_eq!(
        table_file_stem("  Papers, Please  ").as_deref(),
        Some("Papers_Please")
    );
    assert_eq!(table_file_stem("Game (Demo)").as_deref(), Some("Game_Demo"));
    // A plain name is unchanged; internal dots are dropped.
    assert_eq!(
        table_file_stem("hollow_knight").as_deref(),
        Some("hollow_knight")
    );
    // Nothing usable: fall back is the caller's job.
    assert_eq!(table_file_stem(""), None);
    assert_eq!(table_file_stem("  ///  "), None);
}

/// Bytes that are really an integer can read as `NaN`. JSON has no such number,
/// and one entry holding it made the whole saved table unreadable.
#[test]
fn a_value_that_is_no_number_does_not_spoil_the_table() {
    let mut table = CheatTable::new();
    table.add(entry(
        "HP",
        Locator::Absolute(0x10),
        Some(ScanValue::I32(9)),
    ));
    let odd = [
        ScanValue::F32(f32::from_bits(u32::MAX)),
        ScanValue::F64(f64::INFINITY),
    ];
    for v in odd {
        let id = table.add(entry("odd", Locator::Absolute(0x20), Some(v)));
        assert_eq!(table.get_mut(id).unwrap().desired, None);
        table.get_mut(id).unwrap().desired = Some(v); // however it got there
    }
    let loaded = CheatTable::from_json(&table.to_json().unwrap()).unwrap();
    let desired: Vec<_> = loaded.entries.iter().map(|e| e.desired).collect();
    assert_eq!(desired, [Some(ScanValue::I32(9)), None, None]);
}

/// Tables saved before that was fixed open as well.
#[test]
fn a_table_with_a_null_float_still_opens() {
    let json = r#"{"version":1,"entries":[
        {"id":1,"label":"a","value_type":"F32","locator":{"Absolute":16},"desired":{"F32":null},"frozen":false},
        {"id":2,"label":"b","value_type":"I32","locator":{"Absolute":32},"desired":{"I32":7},"frozen":false},
        {"id":3,"label":"c","value_type":"I32","locator":{"Absolute":48},"frozen":false}]}"#;
    let table = CheatTable::from_json(json).unwrap();
    let desired: Vec<_> = table.entries.iter().map(|e| e.desired).collect();
    assert_eq!(desired, [None, Some(ScanValue::I32(7)), None]);
    let nonsense = json.replace(r#"{"F32":null}"#, r#"{"F32":"x"}"#);
    assert!(CheatTable::from_json(&nonsense).is_err());
}

#[test]
fn every_kind_of_value_survives_a_round_trip() {
    let values = [
        ScanValue::I64(i64::MIN),
        ScanValue::U64(u64::MAX),
        ScanValue::I8(-1),
        ScanValue::F32(30.4),
        ScanValue::F32(f32::MIN_POSITIVE),
        ScanValue::F32(f32::MAX),
        ScanValue::F64(0.1 + 0.2),
        ScanValue::F64(-f64::MAX),
    ];
    let mut table = CheatTable::new();
    for v in values {
        table.add(entry("v", Locator::Absolute(0x10), Some(v)));
    }
    let loaded = CheatTable::from_json(&table.to_json().unwrap()).unwrap();
    let desired: Vec<_> = loaded.entries.iter().filter_map(|e| e.desired).collect();
    assert_eq!(desired, values);
}

/// Saving wrote over the file directly, so a save cut short by a full disk left
/// neither table. The old one must stay whole until the new one is complete.
#[test]
fn saving_never_touches_the_old_file_before_the_new_one_is_done() {
    let dir = std::env::temp_dir().join(format!("gamegene-save-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("game.ggtable");
    let table = |n: u64| {
        let mut table = CheatTable::new();
        for i in 0..n {
            table.add(entry("v", Locator::Absolute(i), None));
        }
        table
    };

    table(3).save(&path).unwrap();
    // What this reads is the old file itself, whatever has its name now.
    #[cfg(unix)]
    let mut old = std::fs::File::open(&path).unwrap();
    table(1).save(&path).unwrap();
    assert_eq!(CheatTable::load(&path).unwrap().entries.len(), 1);
    #[cfg(unix)]
    {
        let mut json = String::new();
        std::io::Read::read_to_string(&mut old, &mut json).unwrap();
        assert_eq!(CheatTable::from_json(&json).unwrap().entries.len(), 3);
    }

    // A save that fails says so, and leaves nothing behind.
    let taken = dir.join("a-folder");
    std::fs::create_dir(&taken).unwrap();
    assert!(table(1).save(&taken).is_err());
    let mut left: Vec<_> = (std::fs::read_dir(&dir).unwrap())
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["a-folder", "game.ggtable"]);
    std::fs::remove_dir_all(&dir).unwrap();
}
