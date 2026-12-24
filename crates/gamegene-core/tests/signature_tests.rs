//! Finding a static address by its code: two builds of one made-up module, the
//! second with its code moved, its static data elsewhere and its branches
//! re-aimed, as a game update leaves them.

use gamegene_core::constants::{TABLE_FORMAT_BASE, TABLE_FORMAT_VERSION};
use gamegene_core::find::parse_aob;
use gamegene_core::mock::MockMemory;
use gamegene_core::process::{MemoryRegion, MemorySource, ModuleInfo};
use gamegene_core::scan::ScanControl;
use gamegene_core::signature::{
    find_static, make_signatures, pattern_text, CodeSignature, SignatureError,
};
use gamegene_core::table::{CheatTable, Locator, TableEntry};
use gamegene_core::value::{ScanValue, ValueType};
use gamegene_core::{MemError, TableError};

const GAME: &str = "game.exe";
const MODULE: u64 = 0x7FF6_0000_0000;
const MODULE_SIZE: u64 = 0x20000;
const HEAP: u64 = MODULE + MODULE_SIZE;

/// Functions that use one global pointer. `SS` stands for the four bytes that
/// lead to it, `RR` for a distance to other code, which differs per build.
const LOAD: &str = "48 83 EC 28 48 8B 05 SS 48 85 C0 74 RR 48 8B 48 30 8B 51 58 48 83 C4 28 C3";
const HEAL: &str = "40 53 48 8B 0D SS 48 85 C9 74 RR 8B 41 58 83 C0 05 89 41 58 5B C3";
/// Ends in an immediate byte, so the distance counts from one byte further on.
const GUARD: &str = "48 83 3D SS 00 75 RR E8 RR RR RR RR 0F B6 C3 48 83 C4 30 5B C3";

/// One build of the module: code from `MODULE + 0x1000`, one global in its data
/// that leads to a value on the heap.
struct Build {
    mem: MockMemory,
    global: u64,
    next: u64,
    /// Fills the bytes that differ from build to build.
    salt: u8,
}

impl Build {
    fn new(global: u64, code: u64, salt: u8) -> Build {
        let mem = MockMemory::new(MODULE, 0x30000).with_module_range(GAME, MODULE, MODULE_SIZE);
        let build = Build {
            mem,
            global: MODULE + global,
            next: MODULE + code,
            salt,
        };
        // global → +0x30 → +0x58
        build.pointer(build.global, HEAP + 0x100);
        build.pointer(HEAP + 0x130, HEAP + 0x800);
        build.mem.poke(HEAP + 0x858, &1234i32.to_le_bytes());
        build
    }

    fn pointer(&self, at: u64, to: u64) {
        self.mem.poke(at, &to.to_le_bytes());
    }

    /// Append a function that uses the global, and return where it starts.
    fn add(&mut self, function: &str) -> u64 {
        self.add_using(function, self.global)
    }

    fn add_using(&mut self, function: &str, global: u64) -> u64 {
        let start = self.next;
        let mut bytes = Vec::new();
        let mut distance_at = None;
        for part in function.split(' ') {
            match part {
                "SS" => {
                    distance_at = Some(bytes.len());
                    bytes.extend([0; 4]);
                }
                "RR" => bytes.push(self.salt),
                hex => bytes.push(u8::from_str_radix(hex, 16).unwrap()),
            }
        }
        if let Some(at) = distance_at {
            let immediate = u64::from(function.starts_with(GUARD));
            let from = start + at as u64 + 4 + immediate;
            let distance = global.wrapping_sub(from) as i64 as i32;
            bytes[at..at + 4].copy_from_slice(&distance.to_le_bytes());
        }
        self.mem.poke(start, &bytes);
        self.next = start + 0x200;
        start
    }

    fn path(&self) -> Locator {
        Locator::Pointer {
            module: GAME.into(),
            base_offset: (self.global - MODULE) as i64,
            offsets: vec![0x30, 0x58],
        }
    }

    fn value(&self, locator: &Locator) -> Option<ScanValue> {
        entry(locator.clone()).read_current(&self.mem)
    }
}

fn entry(locator: Locator) -> TableEntry {
    TableEntry {
        id: 0,
        label: "HP".into(),
        value_type: ValueType::I32,
        locator,
        desired: Some(ScanValue::I32(9)),
        frozen: true,
        notes: String::new(),
    }
}

fn old_build() -> Build {
    let mut old = Build::new(0x18040, 0x1000, 0x11);
    for f in [LOAD, HEAL, GUARD] {
        old.add(f);
    }
    old
}

/// The same game after an update: everything moved.
fn new_build(functions: &[&str]) -> Build {
    let mut new = Build::new(0x1A7C8, 0x3450, 0x2F);
    for f in functions {
        new.add(f);
    }
    new
}

fn by_code(build: &Build) -> Locator {
    (build.path().by_code(&build.mem, &ScanControl::new())).expect("a signature")
}

fn look_up(locator: &Locator, in_build: &Build) -> Result<Locator, SignatureError> {
    locator.look_up(&in_build.mem, &ScanControl::new())
}

#[test]
fn a_signature_survives_the_update_that_breaks_the_path() {
    let (old, new) = (old_build(), new_build(&[GUARD, HEAL, LOAD]));
    let by_code = by_code(&old);
    let value = Some(ScanValue::I32(1234));
    assert_eq!(old.value(&by_code), value);
    assert_eq!(old.value(&old.path()), value);

    assert_eq!(new.value(&old.path()), None, "the global is elsewhere now");
    let found = look_up(&by_code, &new).unwrap();
    assert_eq!(new.value(&found), value);
    assert_eq!(found.as_path(), Some(new.path()));
}

#[test]
fn a_signature_blanks_what_a_rebuild_changes_and_nothing_else() {
    let old = old_build();
    let Locator::Signature { signatures, .. } = by_code(&old) else {
        panic!("not a signature");
    };
    let texts: Vec<String> = signatures.iter().map(|s| pattern_text(&s.bytes)).collect();
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("48 8B 05 ?? ?? ?? ?? 48 85 C0 74 ?? 48 8B 48 30")),
        "{texts:#?}"
    );
    assert!(
        texts
            .iter()
            .any(|t| t.starts_with("48 83 3D ?? ?? ?? ?? 00 75 ?? E8 ?? ?? ?? ?? 0F")),
        "{texts:#?}"
    );
    for s in &signatures {
        assert!(s.bytes.iter().flatten().count() >= 12, "{s:?}");
        assert_eq!(parse_aob(&pattern_text(&s.bytes)).unwrap(), s.bytes);
    }
}

#[test]
fn one_rewritten_function_leaves_the_other_signatures() {
    let by_code = by_code(&old_build());
    for left in [[LOAD], [HEAL], [GUARD]] {
        let new = new_build(&left);
        let found = look_up(&by_code, &new).unwrap();
        assert_eq!(new.value(&found), Some(ScanValue::I32(1234)), "{left:?}");
    }
    let gone = look_up(&by_code, &new_build(&[]));
    assert_eq!(gone, Err(SignatureError::NoMatch));
}

/// Until it is looked up, and whenever the answer is not certain, there is no
/// address, so nothing is read and nothing is written.
#[test]
fn without_a_certain_answer_there_is_no_address() {
    let old = old_build();
    let mut unknown = by_code(&old);
    unknown.forget();
    assert_eq!(old.value(&unknown), None);
    let refused = entry(unknown.clone()).apply_desired(&old.mem);
    assert!(matches!(refused, Err(MemError::Unresolved)));
    assert_eq!(unknown.as_path(), None);

    // Every signature matches twice.
    let twice = new_build(&[LOAD, HEAL, GUARD, LOAD, HEAL, GUARD]);
    assert_eq!(look_up(&unknown, &twice), Err(SignatureError::Ambiguous));

    // Each matches once, but they lead to different places.
    let mut torn = new_build(&[LOAD]);
    torn.add_using(HEAL, torn.global + 8);
    assert_eq!(look_up(&unknown, &torn), Err(SignatureError::Ambiguous));

    // The one match leads out of the module.
    let mut out = new_build(&[]);
    out.add_using(LOAD, HEAP + 8);
    assert_eq!(look_up(&unknown, &out), Err(SignatureError::NoMatch));

    let other = MockMemory::new(MODULE, 0x1000).with_module("other.exe", MODULE);
    let missing = unknown.look_up(&other, &ScanControl::new());
    assert_eq!(missing, Err(SignatureError::NoModule));
}

/// A second function that starts the same makes the signature longer, not wrong,
/// and one that never differs makes it impossible.
#[test]
fn a_signature_grows_until_it_is_the_only_match() {
    let long = format!("{} 41 B8 07 00 00 00 C3", &LOAD[..LOAD.len() - 3]);
    let make = |functions: &[&str], other: &str| {
        let mut build = Build::new(0x18040, 0x1000, 0x11);
        functions.iter().for_each(|f| {
            build.add(f);
        });
        build.add_using(other, build.global + 0x40);
        make_signatures(&build.mem, GAME, 0x18040, &ScanControl::new())
    };
    let made = make(&[&long], LOAD).unwrap();
    let text = pattern_text(&made[0].bytes);
    assert!(text.ends_with("48 83 C4 28 41 B8 07 00 00 00"), "{text}");
    assert_eq!(make(&[LOAD], LOAD), Err(SignatureError::NotUnique));
    assert_eq!(make(&[], LOAD), Err(SignatureError::NoReference));
}

/// The byte in front can be the tail of the instruction before, and must not be
/// taken for a prefix: it is another byte in the next build.
#[test]
fn the_byte_before_an_instruction_is_not_part_of_it() {
    for tail in ["66", "41", "90", "05"] {
        let mut build = Build::new(0x18040, 0x1000, 0x11);
        build.add(&format!("B0 {tail} {}", &LOAD["48 83 EC 28 ".len()..]));
        let made = make_signatures(&build.mem, GAME, 0x18040, &ScanControl::new()).unwrap();
        let text = pattern_text(&made[0].bytes);
        assert!(text.starts_with("48 8B 05 ??"), "after {tail}: {text}");
    }
}

/// Code only: the same bytes in a module's data are not a match, and neither is
/// code that belongs to another module.
#[test]
fn only_the_modules_own_code_is_searched() {
    struct Parts(MockMemory, Vec<(u64, u64, bool)>);
    impl MemorySource for Parts {
        fn regions(&self) -> Vec<MemoryRegion> {
            (self.1.iter())
                .map(|&(base, size, executable)| MemoryRegion {
                    base,
                    size,
                    writable: !executable,
                    executable,
                })
                .collect()
        }
        fn read(&self, a: u64, b: &mut [u8]) -> Result<usize, MemError> {
            self.0.read(a, b)
        }
        fn write(&self, a: u64, d: &[u8]) -> Result<(), MemError> {
            self.0.write(a, d)
        }
        fn module_base(&self, n: &str) -> Option<u64> {
            self.0.module_base(n)
        }
        fn modules(&self) -> Vec<ModuleInfo> {
            self.0.modules()
        }
    }

    let mut build = old_build();
    build.next = MODULE + 0x10000; // data
    build.add(LOAD);
    build.next = HEAP + 0x1000; // past the module
    build.add(LOAD);
    let global = build.global;
    let source = Parts(
        build.mem,
        vec![
            (MODULE, 0x10000, true),
            (MODULE + 0x10000, 0x10000, false),
            (HEAP, 0x10000, true),
        ],
    );
    let control = ScanControl::new();
    let made = make_signatures(&source, GAME, 0x18040, &control).unwrap();
    assert_eq!(made.len(), 3);
    let found = find_static(&source, GAME, &made, &control);
    assert_eq!(found, Ok((global - MODULE) as i64));
}

#[test]
fn a_cancelled_search_gives_no_answer() {
    let old = old_build();
    let by_code = by_code(&old);
    let control = ScanControl::new();
    control.request_cancel();
    let cancelled = Err(SignatureError::Cancelled);
    assert_eq!(by_code.look_up(&old.mem, &control), cancelled);
    assert_eq!(old.path().by_code(&old.mem, &control), cancelled);
}

/// A saved table keeps the signature and not the address one build had, and only
/// a table that needs the new format is written in it.
#[test]
fn a_saved_signature_comes_back_without_its_address() {
    let old = old_build();
    let mut table = CheatTable::new();
    table.add(entry(old.path()));
    let json = table.to_json().unwrap();
    assert!(
        json.contains(&format!("\"version\": {TABLE_FORMAT_BASE}")),
        "{json}"
    );

    let by_code = by_code(&old);
    table.add(entry(by_code.clone()));
    let json = table.to_json().unwrap();
    assert!(
        json.contains(&format!("\"version\": {TABLE_FORMAT_VERSION}")),
        "{json}"
    );
    assert!(json.contains("48 8B 05 ?? ?? ?? ??"), "{json}");

    let loaded = CheatTable::from_json(&json).unwrap();
    assert_eq!(loaded.entries[0].locator, old.path());
    let mut forgotten = by_code.clone();
    forgotten.forget();
    assert_eq!(loaded.entries[1].locator, forgotten);
    assert_eq!(look_up(&loaded.entries[1].locator, &old), Ok(by_code));
}

/// "Newer" and not "not a table", though its entries mean nothing here.
#[test]
fn a_table_from_a_newer_build_says_so() {
    let json = r#"{"version":3,"entries":[{"locator":{"Telepathy":{}}}]}"#;
    let refused = CheatTable::from_json(json);
    assert!(matches!(refused, Err(TableError::Version { found: 3, .. })));
}

/// A table file is just a file: places outside the signature must not be read.
#[test]
fn a_signature_that_makes_no_sense_finds_nothing() {
    let old = old_build();
    for (distance_at, counts_from) in [(9, 7), (usize::MAX, 7), (3, 99)] {
        let signature = CodeSignature {
            bytes: parse_aob("48 8B 05 ?? ?? ?? ?? 48 85 C0").unwrap(),
            distance_at,
            counts_from,
        };
        let found = find_static(&old.mem, GAME, &[signature], &ScanControl::new());
        assert_eq!(found, Err(SignatureError::NoMatch));
    }
}
