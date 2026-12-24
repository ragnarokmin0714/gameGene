# Roadmap

Planned work, so a future version bump can be decided from one document.
Shipped changes are recorded in [CHANGELOG.md](CHANGELOG.md), not here.

## Next up — checks owed on 0.23.0 (needs the Windows machine)

Nothing below can be verified on the headless dev box, and 0.23.0 final waits
on what is not ticked. Ticked items were seen working on 0.23.0-rc.4
(2026-12-24); the rest is for rc.6, which also changed the scan engine.

**Scanning** (new in rc.6, measured and tested on Linux only):

- [ ] An unknown-value scan, then *Unchanged* and *Decreased*, still ends at the
      right address, and is faster than in rc.5.
- [ ] An exact Float scan finds a number shown without its decimals, and the next
      scan narrows it. The grey range beside the box matches what was typed.
- [ ] A group scan with a range (`30~31 12`) finds the group.

**PlayerPrefs window**, on a Unity game that keeps its stats there:

- [x] The company and game name come from `app.info`.
- [ ] Names that are not ASCII are readable. rc.4 showed them garbled; the real
      ones are now recovered from the game's own key list.
- [x] Searching for the amount on screen finds the entry.
- [x] The running game shows an edit after changing screens or buying something,
      and keeps it through saving and loading. After a restart it is there only
      if the game was saved; the window says so since rc.5.
- [x] *Undo* restores the value.
- [ ] *Undo* also brings back a value that was only deleted from the box.
- [ ] Double-clicking the backup `.reg` restores everything.
- [x] A `float` entry reads as the right number.

**Types window**, on a Mono game (one with a `<Game>_Data\Managed` folder):

- [x] *Detect* finds the folder (rc.2: 154 assemblies, 10910 types, none
      missing).
- [x] A `MonoBehaviour` subclass shows offsets rather than a refusal (rc.2).
- [x] Find one plain field by scanning, pick its type, enter the address and
      choose that field as what the address is. The *other* fields' values
      made sense, in a live game.
- [ ] Choosing that field scrolls to its row and marks it.
- [ ] Toggle *GC-aware order* on a type that mixes references and numbers, and
      note which setting matches. That is this game's layout order.
- [ ] ＋ adds the field to the cheat table, and the entry reads and writes.
- [x] The window looks right in all three languages.

**Next scan** (fixed after rc.2, reproduced only against simulated Windows
reads): narrow a known value on a live game, and rescan an unchanged value; the
count should barely move. Not on a game that keeps its stats in PlayerPrefs:
there, zero matches is the right answer.

**Fixes that only a real game and window can confirm** (each has a test behind
it, none has run on Windows by hand):

- [x] Freeze a value, minimise GameGene, play on: the value stays put.
- [ ] Restart the game and attach again: raw addresses are no longer frozen, and
      the status bar says so; a pinned entry still is.
- [ ] An unknown-value scan, then *Unchanged*, on a game using several GB: memory
      use hardly rises.
- [ ] A text search on that game: the window keeps moving, and *Cancel* works.

**Watchpoints**: the two checks listed under *Watchpoints* below, and only once
the Windows CI job is green: `watch_live` is what shows that stopping a watch
leaves the target running. Save the game first all the same.

**VirusTotal**: scan the zip and note the count, the engines and their labels.
Look up the two older zips by SHA-256 for comparison. v0.22.0 has neither
feature, and of rc.1's changes only watchpoints touch new Windows APIs, so the
three together show which feature moves the count:

- v0.22.0 `785a4c1d9c66b8f51034772a2c086169bcc36af46d51c984c589a1eb4037b35b`
- rc.1 `da30b4527c84940b10030c47e89e5a11a93b58a9646b1665e3ff1f1fa75ed6cc`

rc.4 adds the registry calls of the PlayerPrefs window, and suspends threads to
set their debug registers; if its count rises above rc.3's, those are why.

**Bring back** (never into the repo, it is copyrighted): a copy of the game's
`Managed` folder to re-measure with, and one from a single-player Mono game that
uses `ObscuredInt`, for *Obfuscated values* below.

## After 0.23.0 — find an address by its code (signature, read-only)

Planned for 0.24.0; not started. A pointer path survives a *restart*, but a game
*update* often breaks it: the new build puts its static data somewhere else, so
the `game.exe + offset` the path starts from is wrong. The code that uses that
data usually changes less. A short run of its bytes, with the parts that vary
left blank, finds the same instruction in the new build, and the instruction
says where the data is now.

The signature replaces only the start of a path; the offsets after it stay:

```
now      game.exe+0x1A2B3C0             → +0x30 → +0x58
planned  48 8B 05 ?? ?? ?? ?? 48 85 C0  → +0x30 → +0x58
                  └ where the static is, relative to the next instruction
```

- **GameGene writes the signature, not the user.** From a path that survived
  *Revalidate*, sweep that module for the 4-byte displacements that reach its
  static address, take the bytes around each, blank what a rebuild changes, and
  lengthen until it matches once in the module.
- **Exactly one match, or no address.** With none or several, the entry says so
  and is neither written nor frozen. Taking the first of several would write to
  a stranger's memory.
- **Look it up once per attach.** `Locator::resolve` keeps nothing between calls
  and runs for every refresh and freeze tick; sweeping a module of 100 MB or
  more there is out of the question. The result needs a cache that is dropped
  on detach.
- **The table format changes.** A new `Locator` variant needs a new
  `TABLE_FORMAT_VERSION`, and `from_json` accepts only its own version today, so
  it has to learn to read the old one first. It also parses the entries before
  it looks at the version: an older GameGene will call the new file "not a
  table" rather than "newer". Write the new version only when an entry needs it.
- **Tests need no game.** Two `MockMemory` images of one "module", the second
  with the code moved and the static elsewhere: the signature must reach the
  value in both, `module + offset` only in the first.

**Decide first: a disassembler or not.** Knowing which bytes to blank takes
instruction boundaries. `iced-x86` gives them and is wanted for *Watchpoints* v2
as well; without it, only the one displacement can be blanked safely, and the
signature breaks on smaller changes.

Limits to state in the UI rather than discover:

- Only code that sits in a module: native games, and IL2CPP through
  `GameAssembly.dll`. Mono compiles its code at run time, outside any module.
- A rewritten function, or a changed offset further down the path, still breaks
  it. It survives small updates, not all of them.
- Protected executables (Denuvo and the like) may not have readable, stable code
  to match. Then there is no match, and that is the answer; see *Not an
  anti-cheat bypass*.

**Rejected: patching or hooking the code that was found.** It is what most
trainers do with a signature — change the instruction that subtracts HP, or make
it record the player's address. It is code injection, which stays out. Here the
code is only read, through the memory reads a scan already uses: no new Windows
API for an antivirus to weigh.

## Memory-editing story (item / move lists) — shipped

The pieces for bulk item/move editing are now in: the memory viewer (hex view),
**structure dissection / array-stride detection (0.7.0)**, and the **fill /
repeat writer (0.8.0)** — fixed value or incrementing id across a detected
array, with preview, count cap, and undo. Remaining niceties:

- Copy-one-slot-to-all fill (copy a whole record's bytes to every record), on
  top of the current per-field fixed/increment fills.

## Memory viewer enhancements

- Highlight values that are valid pointers; "follow pointer" to jump there.
- Show more than 16 rows at once on a tall window. The wheel now walks the
  address space by rows, so navigation is no longer page-bound; what remains
  is making the *number of visible rows* follow the window height.

## Pointer scanning — shipped, with one piece left

The scanner finds paths (`pointer.rs`) and **0.21.0 added the revalidation
workflow**: candidates open in a window, each restart drops the ones that no
longer reach the value's new address, and a survivor becomes the entry's
locator. Remaining:

- Persist a candidate list between sessions, so narrowing can span days rather
  than one sitting. Needs a decision on where it lives: a cheat table records
  *findings*, and a list that has not survived a restart yet is not one.

## Name the fields — Mono metadata dissection

Structure dissection currently guesses: detect a stride, infer each column's type
from the numbers in it. For a Mono/Unity game the real answer is sitting on disk.
`Assembly-CSharp.dll` is ECMA-335 metadata — class names, field names, field
types, declaration order — and Mono's instance layout is computable from it. Read
it and the dissection view stops saying "field at +0x38, looks like Int32" and
starts saying `PlayerData.gold : ObscuredInt`.

This is the answer to values that cannot be scanned for. An obfuscated value
(Anti-Cheat Toolkit's `ObscuredInt` stores `hiddenValue ^ currentCryptoKey`)
never appears in memory in plain form, so no predicate finds it — but its key
sits in the same struct, and knowing the layout hands you both. The principle
generalizes: when the value is hidden, go after the structure. Turning the two
into a readable number is its own item: *Obfuscated values*, below.

**The reader and the type browser are in (Unreleased).**
`gamegene-core::metadata` walks the PE container to the CLI metadata, parses the
`#~` table stream, decodes each field's signature, and computes the instance
layout Mono would produce — object header, base-class fields first, per-field
alignment, `[StructLayout]` packing / size / explicit offsets, `static` and
`const` taking no slot. An `AssemblySet` holds several assemblies at once and
resolves each reference to the assembly it names, through facades' forwarders,
so a `MonoBehaviour` subclass's base chain and an inline `Vector3` resolve. It is
pure byte parsing over caller-supplied buffers (no file is opened, so
`gamegene-core` keeps its no-OS-calls property), tested against synthetic
assemblies built in the test rather than vendor `.dll`s. The app's *Types*
window finds the game's `Managed` folder, loads it on a worker thread, and shows
each type's fields with live values at an address.

Validated so far against a real Unity Mono game's `Assembly-CSharp.dll` **on its
own**: 791 types, 4684 fields, 531 laid out. The figure with the companion
assemblies loaded is still to measure (`examples/dump_meta.rs` takes a whole
`Managed` folder now).

What is left:

- **Re-measure on a real `Managed` folder**, and check one known field's
  address on a live game — which also settles the auto-layout question below.
- **Name the columns in the array window.** The dissection view still guesses
  types from the numbers; choosing a type from the browser for an array's
  records would replace the guess with the layout.
- **Expand an inline struct** in the field list (a `Vector3` shows as one row
  with no value today). Also step 1 of *Obfuscated values*.
- **Generics** are still refused by name, per the sharp edge below.

### Sharp edge that stays open: which auto layout

Mono's default is auto layout, and its *GC-aware* variant groups the fields the
collector traces ahead of the rest so a collection scans fewer words. Whether
that variant is active is a property of the **runtime build**, not of the
assembly — nothing in the file records which one laid the object out. So the
reader does not pick: `LayoutOptions::reference_first` defaults to declaration
order and can be flipped to the grouped form.

The two orders agree for every type whose fields are all references or all
primitives, and disagree exactly where a type mixes them (in the validated
assembly, `RPGStats+StatModifier` puts its `float` at `+0x20` under one and
`+0x30` under the other). **Settle it empirically, once per game**: scan for a
value that is one field of such a struct, then see which order predicts the
address the scan found. That is the same "verify against a known value before
trusting the view" check this section already called for; it is now also the
answer to a specific question rather than general caution.

### Decision: static metadata, not injection

Three ways to get this, and the choice matters enough to record:

- **A. Inject a DLL and call Mono's own API** — what Cheat Engine does
  (`MonoDataCollector.dll` + a named pipe, calling `mono_get_root_domain`,
  `mono_class_get_fields`, `mono_field_get_offset` in-process). Robust, because
  it uses the runtime's supported entry points. **Rejected**: process injection
  (`VirtualAllocEx` + `CreateRemoteThread`) is the textbook malware behaviour
  (ATT&CK T1055). It would take the antivirus story from "occasionally flagged
  by a static heuristic" — already documented in the README — to "blocked at
  runtime by Defender's ASR rules", and it puts OS calls at the heart of a
  feature, against the crate split.
- **B. Walk Mono's internal structures from outside via `ReadProcessMemory`** —
  no new AV surface, no injection. **Rejected**: `MonoDomain` / `MonoImage` /
  `MonoClass` are internal types with no stable ABI. Their layout shifts between
  Mono and Unity versions, so this means a per-version offset table to maintain
  forever, for a tool with no telemetry to tell us which versions are in use.
- **C. Parse the metadata statically, anchor the instance with the scanner** —
  **chosen.** Reading a file on disk adds *zero* new API calls, so the antivirus
  picture is unchanged. Parsing is pure logic with no OS calls, so it belongs in
  `gamegene-core` and is unit-testable against a checked-in fixture assembly with
  no game running — the property the whole crate split exists to protect.

The half C does not give you is "where is the instance", and that is the half
GameGene already has: scan for any field you *can* find, use it as an anchor, and
read the rest through the computed layout. In effect this is not a new feature so
much as teaching the existing dissection view the real names and types.

**Standing constraint: GameGene does not inject code into the target.** Read,
write, and (later) debug-register watchpoints are the ceiling. Anything needing
code to run inside the game is out of scope, whatever it would buy.

### Sharp edges

- **Static and `const` fields must not take a slot** — handled:
  `FieldDef::is_instance` filters both out, since a `const` has no storage at
  all and a static lives in the type, not the object. A static's *own* address
  is the prize (see below) and is a separate lookup, not an offset.
- **Field layout** — done, and the rules it reproduces are listed above. The one
  part metadata cannot settle has its own section.
- **Generics** instantiate per type argument and cannot be laid out from the
  metadata alone. The reader refuses them by name (`LayoutError::Generic`); the
  UI must show that refusal rather than omit the type silently, so the user
  knows the answer is missing rather than absent.
- **IL2CPP is a separate, easier path**: offsets are baked into
  `global-metadata.dat` plus the binary, so no layout rules to reproduce. Worth
  supporting, but as its own reader — not by pretending the two are one format.
- **Static field addresses are the payoff and are still not implemented.** A
  static has one process-wide address that survives a restart, so
  `RPGStats.Instance → dbManager → …` would need no pointer scan and no
  watchpoints. The layout pass deliberately gives statics no offset; finding
  where Mono put the type's static storage is its own problem, and the honest
  first version is to anchor it with the scanner like anything else.

## Obfuscated values — `ObscuredInt` and friends

**Not possible in one step today.** The type browser says where an obfuscated
field sits, but its row shows no value, because it is an inline struct. Reading
one means anchoring the instance on a plain field, selecting `ObscuredInt`
itself at the computed address, and undoing the arithmetic by hand.

In order, each step useful without the next:

1. **Expand inline structs** in the field list: nested rows at parent + inner
   offset, with ＋ on each leaf. General (it also fixes `Vector3`), and it puts
   the hidden value and its key on screen side by side.
2. **Show the decoded value.** Recognise the known types by full name *and* by
   the fields they must have, then decode in `gamegene-core` as a pure function
   tested on known triples. The arithmetic differs between toolkit versions and
   metadata does not say which one a game shipped, so follow the rule the layout
   code set: offer the candidates and let the user keep the one that matches the
   number on screen. Never pick silently.
3. **Write one back.** Encode with the key read immediately before the write,
   and write key and value together where they are adjacent. A freeze has to
   re-encode on every tick, since a game may rotate the key. This needs a
   cheat-table entry that knows it is obfuscated; a plain locator and value
   type cannot express it.
4. **Find the instance when no field is plain.** Steps 1–3 all need an anchor.
   Candidates: Changed / Unchanged scans on the hidden value (they work until
   the key rotates), a watchpoint, or static field addresses.

**Blocked on a sample.** Steps 2 and 3 need a real single-player Mono game that
uses the toolkit; the exact fields and arithmetic above are from general
knowledge, not yet checked against one. Step 1 is not blocked. The game used for
testing so far does not help here: its values are plain in memory and only its
save file is encrypted.

Limits to keep:

- **Mono only.** An IL2CPP game has no `Managed` folder, so it needs the
  separate reader noted under *Sharp edges* first.
- **Decoding is not detector evasion.** The toolkit can keep a plain decoy next
  to the real value and report whoever edits it. The UI should label that field
  so nobody edits it by accident; disabling a game's detector stays out of scope
  (see *Not an anti-cheat bypass*).

## Watchpoints — "find what accesses this address" (flagship)

Cheat Engine's most valuable discovery tool: watch an address and list the
instructions that read/write it, to find the struct base and pointer path.

**v1 shipped (Unreleased).** A `gamegene-core::watch` abstraction (DR7 assembly,
hit aggregation, `module+offset` formatting — all unit-tested against no game);
a Windows debugger loop in `gamegene-platform::watch_win` behind the
`watchpoints` feature, which releases switch on; an app panel opened from a
cheat-table row. `gamegene-platform/tests/watch_live.rs` runs in the Windows CI
job against a second process: threads from before and after the attach are both
seen, at an address inside the module, while they write in a tight loop, and the
process survives five stops. **Still to check on a real game** before 0.23.0:
- watch a value known to change; hits list `module+offset`;
- stop, and the game keeps running.

Remaining:

- **v2 (CE-level):** disassemble the hit site (`iced-x86`), show operands /
  registers, and the reverse direction ("what addresses does this instruction
  touch"). v1 reports the instruction *after* the access (traps, not faults),
  so the exact instruction needs the disassembler v2 brings.
- **More than one watch at a time.** The hardware allows four (DR0–DR3) and the
  core assembles all four; the panel arms one. `MAX_WATCHPOINTS` is the anchor.
- **Linux/Proton parity** would need a separate `ptrace` + `POKEUSER` backend;
  Windows-first is an accepted asymmetry (CE is Windows-only too).

## Save-file editing (`FileSource`)

Scan and edit a game's save file with the engine that already exists. A
`MemorySource` implementation backed by an mmap'd file — `regions()` returns the
one span, `read`/`write` hit the mapping — and first/next scan, structure
dissection, the hex viewer and the fill writer all work on a save with no change
to `gamegene-core`. This is the design's own claim ("core never calls the OS")
being cashed in, and it is the cheapest large feature on this list.

One workflow it unlocks that a live scanner cannot do at all: **diff two
saves.** Save, spend the money, save again, then run Decreased across the pair.
No animation, no timers, no per-frame scratch — the noise that makes an
unknown-value hunt in live memory so slow simply isn't there.

- Relative scans need a *pair* of files, not one: a second `MemorySource` as the
  "previous" side. That is the one real engine change, since `next_scan`
  currently re-reads the same source it scanned.
- Writes go straight to the file, so back it up first. An undo of the last
  write, like the fill writer already has, is the minimum.
- Table entries would need a locator that means "offset into this file" — a
  saved table should not confuse a file offset with a process address.

Scope this honestly: it works on saves that are **plain, uncompressed and
unchecksummed**. That covers a lot of indie games (bare JSON, bare binary) but
the tool cannot pretend to be general.

- **Checksums / hashes** are per-game; an edited save is rejected on load and
  there is no generic fix. Detecting *that* a save has a trailing hash is
  feasible; recomputing it is not.
- **Encrypted** saves (Unity ES3 in encrypted mode, custom XOR) have no
  plaintext to scan. Out of scope, and should say so rather than return junk.
- **Compressed** saves (RPG Maker's LZString, gzip) must be inflated first. A
  transparent gzip/zlib layer is plausible later; a per-engine format zoo is
  not.

The honest framing is "a hex editor with a scan engine over a save file", not a
save editor that knows any particular game.

## Quality of life

- Global hotkeys to toggle a freeze / set a value without alt-tabbing out of the
  game. **`RegisterHotKey` is the ceiling — if it is not enough, drop the
  feature.** A low-level keyboard hook (`SetWindowsHookEx(WH_KEYBOARD_LL)`) is
  the obvious next step when `RegisterHotKey` turns out to be too limited (few
  usable combinations, loses to a game holding exclusive input), and it is also
  the textbook keylogger API. Combined with what this tool already does —
  reading and writing another process's memory — it completes a malware
  profile that no amount of explaining will talk an antivirus out of. The
  limitation is the point, not an obstacle to route around.
- **PlayerPrefs names in a game that keeps no list of them.** Garbled names are
  recovered from text the game stores, so without such a list they stay garbled.
  The keys written in its code are string constants in its own assemblies (the
  `#US` heap), a second place to try against the hashes.

## Performance

- **Vectorize the compare loop (SIMD)** — low value, measured 2026-12-24. On 2 GB
  of another process, with 8 cores, an exact Int32 scan took 0.18 s and reading
  the same memory without looking at it 0.13 s. The gap is all a faster
  comparison can win. Measure again on Windows before starting.

## Platform / robustness

- **Say when the game has closed.** The panel keeps saying *Attached* in green
  and every value turns into a dash. Needs a "still running?" question on
  `MemorySource`; on Windows `GetExitCodeProcess` answers it with the access the
  handle already has.
- **Say when the game is 32-bit.** Its pointers are four bytes, so a pointer scan
  finds nothing, without a word about why.
- **Skip read-only memory in a value scan.** `MemoryRegion::writable` is filled in
  and nothing uses it. Leaving code and constants out would make the scan faster
  and the list shorter; it has to be a choice, since a few games keep values in
  pages they unlock only to write.
- **Harden the release workflow**: run the tests before it publishes, build with
  `--locked`, pin the actions by commit.
- macOS backend (`mach_vm_read_overwrite` / `mach_vm_write`) behind the
  existing `MemorySource` trait.

## Branding

- Finalize the logo (candidates under `assets/options/`) and wire the chosen
  mark into the window icon and README.

## Non-goals

Things GameGene is deliberately not going to be. Recorded so the question does
not get reopened once per feature.

### Not a mod loader (no BepInEx / MelonLoader equivalent)

A runtime inspector — browse the live scene graph, edit fields by reflection,
call methods, click the debug panel the developer left in the build — is real
value that GameGene will not deliver, because every bit of it requires **code
running inside the game**:

- BepInEx gets in via Unity Doorstop: a native DLL beside the executable that
  the loader picks up by DLL search order, hooking `mono_jit_init_version` to
  load a managed assembly into the runtime. It is not remote injection
  (`CreateRemoteThread`), but DLL search-order hijacking (ATT&CK T1574.001) is
  just as hostile to antivirus heuristics, and it means writing files into the
  game's install directory.
- The inspector itself is a C# plugin. Building one means a second language and
  toolchain in a Rust project.
- It only attaches at launch. GameGene's attach-to-a-running-game model would
  not survive it.

The hard boundary this draws: **calling a method in the target is permanently
out of scope.** Reading and writing its memory is not.

Halfway is still worth having, and is on this list already — see *Name the
fields*, which gives field names and real types over plain RPM/WPM, no
injection. That covers the data half of what an inspector does.

BepInEx is mature, is the community standard, and is complementary rather than
competing: it needs a readable `Assembly-CSharp.dll`, so it covers Mono games
and nothing else. GameGene's ground is native C++ targets, IL2CPP, and
emulators — exactly where a mod loader has nothing to offer. Reimplementing it
would trade that ground for a weaker copy of someone else's tool.

### Not an anti-cheat bypass

Single-player, unprotected games only, as the README already states. Defeating
kernel-mode anti-cheat, anti-tamper, or anti-debug protection is not a feature
gap to be closed — it is outside what this tool is for, and the reason the
watchpoint entry accepts tripping those protections rather than working around
them.
