# Changelog

All notable changes to this project are documented here. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project
follows [Semantic Versioning](https://semver.org/) (0.x: minor bumps may include
breaking changes).

## [Unreleased]

### Added
- **A pinned value can survive a game update (*Survive updates* on a pinned
  entry).** A pointer path survives a restart, but it starts from a fixed place in
  the game's file, and an update moves that place. GameGene can now remember the
  code that uses it: up to three short pieces, from different functions, with
  everything a rebuild changes left blank. After an update it finds the same code
  again, reads where the data is now, and the entry works without a new scan. This
  happens by itself each time you attach.
  - **A certain answer or none.** Every piece that is still there has to be there
    exactly once, and all have to agree. Otherwise the entry says why, has no
    address, and is neither written nor frozen: a guess would write to somebody
    else's memory. *Back to path* turns it into a plain pinned entry again.
  - **The code is only read**, with the reads a scan already uses. Nothing in the
    game is changed and no new Windows call is needed for it.
  - **What it cannot do**: Unity games running on Mono, which make their code while
    they run; 32-bit games; and an update that rewrote that code or moved the value
    inside its own record. Between released versions of GameGene itself it found 7
    to 9 of every 10 places again, and never a wrong one where that could be checked.
  - Tables with such an entry need this version or newer. All others are saved as
    before, and older tables load as before.
- **A choice to skip read-only memory (*Settings*), on by default.** A game cannot
  change a value there without unlocking the memory first, and hardly any does, so
  first scans of the *Value* and *Group* tabs leave it out: less to read, and fewer
  results that only look like the value. Switch it off if a value never turns up.
  The text search and the pointer scan still look everywhere.
- **GameGene says when the game has closed.** The panel went on saying *Attached*
  in green while every value turned into a dash. Now it lets go of the game within
  a second or so, says what to do next, and refreshes the process list.
- **GameGene says when a game is 32-bit.** Scanning, editing and freezing work
  there, but its pointers are half as long, so pinning always came back empty
  without a word about why. *Pin* is greyed out now, and the panel says why.
- **A PlayerPrefs editor for Unity games (the *PlayerPrefs* window).** Some
  games keep gold, HP and the like as *text* in Unity's PlayerPrefs, which on
  Windows is the registry, and only turn it into a number for the instant they
  need one. There is nothing in memory to find, so a scan always ends at zero
  matches. Attach, open the window, search by name or by the amount on screen,
  and write a new value. Typing the company and game name works with the game
  closed.
  - **Everything is backed up first.** Before the first edit, all of the
    game's values are saved to a `.reg` file; double-clicking it puts them
    back. If the backup cannot be written, nothing is edited. Each value also
    has its own *Undo*, which brings back text you deleted from the box too.
  - **It says when the game undoes an edit.** The selected value is read again
    every second, so "nothing happened" and "the game wrote its own number
    over it" no longer look the same. *Changed only* lists what differs since
    the last read: spend some gold, press *Read again* beside it, and there it
    is.
  - **It says to save afterwards.** An edit changes what the running game reads
    next; unless the game then saves, its old number is back after a restart.
  - **Names that are not ASCII are readable.** Unity stores them garbled in the
    registry. Each carries a hash of the real name, and games often keep a list
    of their own names as text, so whatever fits a hash is put back. A name the
    game never stores stays garbled; searching for the real one still finds it.
  - **Only this game's own values can be reached**: its key under
    `HKEY_CURRENT_USER\Software`, existing entries, same type. There is no way
    to create or delete one. This is the first time GameGene uses the
    registry: nothing is read until you open that window, and nothing is
    written until you press *Write* or *Undo*.
- **A type browser for Mono/Unity games (the *Types* window).** Attach to a
  Unity game and press *Detect*: GameGene finds the `<Game>_Data\Managed`
  folder next to the executable, reads the game's assemblies, and lists its
  classes. Pick one to see every field with its real name, type and offset;
  type an address — of the instance, or of any field you already found by
  scanning — and each field's live value appears beside it, with a ＋ to add
  it to the cheat table under its own name (`Player.gold`). "A record is 0x48
  bytes and +0x38 looks like an `Int32`" becomes a named struct you can read.
  Saying which field the address is of scrolls to that field and marks it.
  - **Base classes and structs from other assemblies now resolve.** Nearly
    every class a Unity game defines derives from `MonoBehaviour`, which
    lives in `UnityEngine.CoreModule.dll`, and a `Vector3` or `DateTime`
    field is stored inline with a size only its own assembly knows. The
    reader now loads every assembly the game references from the same
    folder, follows each reference to the assembly it names, and through
    facades such as `netstandard` (which declare nothing and forward every
    type elsewhere). These were 244 of the 260 types the single-assembly
    reader could not lay out.
  - **What is missing is named.** A type whose base needs a file that is not
    in the folder says so — "needs UnityEngine.CoreModule.dll" — rather than
    showing nothing; a generic type says it has no size until instantiated.
  - **Loads on a background thread**, so a game with tens of megabytes of
    assemblies does not freeze the window.
  - **Still read-only and injection-free.** The only new thing the app does
    is read `.dll` files from disk; the folder is found from the module list
    the process attach already reads. No new Windows API, nothing run inside
    the game.
- **Class and field names — and their memory offsets — read out of a Mono/Unity
  assembly.** Structure dissection could say "a record is 0x48 bytes wide and
  the number at +0x38 looks like an `Int32`"; for a Mono game the real answer is
  on disk. `Assembly-CSharp.dll` is ECMA-335 metadata, and
  `gamegene-core::metadata` now parses it into every type — namespace, nesting,
  base class, attribute flags — with its fields, their `FieldAttributes`,
  their decoded types, and where each one sits in an instance. "Field at +0x38,
  looks like Int32" becomes `RPGStats.LevelData.HP_TOTAL : int` at `+0x1c`.
  - **Field types.** Each field's signature blob is decoded into a type, which
    is what makes a size possible at all. The distinction that matters is that
    a `string`, a class, an array or a delegate field holds a *reference* —
    eight bytes, wherever the data itself lives — while a struct or enum is
    stored inline and is as wide as its own layout. Getting that backwards
    would not misreport one field, it would shift every field after it.
  - **Instance layout.** The offsets are computed the way the Mono runtime
    computes them: the object header a class instance starts with, base-class
    fields ahead of derived ones (so the whole base chain has to resolve before
    any offset is known), each field aligned to its own width,
    `[StructLayout]`'s packing, declared size and explicit `[FieldOffset]`s
    honoured, and `static` / `const` fields taking no slot. Value types get
    struct-relative offsets and no header. Against a real game's assembly, 531
    of 791 types lay out.
  - **The one rule the assembly does not settle** is Mono's GC-aware auto
    layout, which groups the fields the collector traces ahead of the rest.
    Whether it is active is a property of the runtime build, not of the file,
    so it is an option (`LayoutOptions::reference_first`) rather than a guess:
    the default is declaration order. The two agree except where a type mixes
    references with primitives, and the way to settle it on a given game is the
    check this feature always required — dissect a struct with one field whose
    address a scan already found, and see which order predicts it.
  - **What cannot be derived is refused, never guessed.** A generic type, a
    base class or struct field from another assembly, an undecodable
    signature: each is a named error saying which type is missing, not a
    plausible-looking wrong offset the user has no way to check. Of the 260
    types that did not lay out from that assembly alone, 244 were
    `MonoBehaviour` subclasses whose base lives in
    `UnityEngine.CoreModule.dll` — which the type browser above now loads.
  - **No new OS surface.** The parser is handed a byte buffer and never opens
    a file, so it lives in `gamegene-core` under `unsafe_code = "forbid"` and
    adds nothing to the antivirus picture — the reason the ROADMAP chose static
    parsing over Cheat Engine's inject-and-ask-the-runtime approach. It is
    tested against a synthetic assembly built byte by byte in the test, and the
    layout rules against assemblies built directly in the test, so the whole
    reader is verified with no game, no display, and no vendor `.dll` in the
    repository.
- **The pointer scan runs on a background thread.** Pinning a value to hunt a
  pointer path swept the whole address space inline, freezing the window with
  no progress and no way out — worse since pinning started opening a window
  rather than finishing silently. It now runs on a worker (the `ScanJob` /
  `ScanControl` machinery the value and group scans already use): the window
  opens at once with a progress bar and a cancel button, and the results
  install when the sweep finishes. A cancelled scan yields the paths found so
  far — every returned chain is validated, so a partial list is correct, just
  not exhaustive — and the window says the results are partial.
- **Notes on a cheat-table entry.** Each entry gets a free-form note field —
  what it is, how it was found, "freeze this *and* the source at +0x18" — so a
  table reopened weeks later documents itself. The `notes` field was already on
  `TableEntry` and already serialized; this is the editor and the save/load
  round-trip coverage. A table written before the field existed still loads
  (`#[serde(default)]`), its note simply empty.
- **Watchpoints — "find what accesses this address".** Watch a value's address
  and list the code that reads or writes it, the way to get from a wandering
  heap address to the instruction, and from there to a struct base and a
  pointer path that survives a restart. Opens from a cheat-table row's *Find
  what accesses this* button; the hit table shows each site as
  `module+offset` (the part that outlives ASLR), how many times it fired, and
  its thread, busiest first. Clicking a site copies it.
  - Windows-only, and **behind the `watchpoints` feature, off by default.** The
    mechanism is a debugger loop (`DebugActiveProcess` + `WaitForDebugEvent`)
    driving hardware data breakpoints in the x86 debug registers
    (`SetThreadContext` with `CONTEXT_DEBUG_REGISTERS`), programmed on every
    thread including ones spawned after attach. That API surface is a stronger
    "hacking tool" signal to antivirus than plain RPM/WPM, so a build that does
    not want the feature does not carry it — the limitation is deliberate, like
    the `RegisterHotKey` ceiling.
  - Detaching must not take the game down: `DebugSetProcessKillOnExit(FALSE)` is
    set immediately after attach, and stopping (or closing the window) clears
    the debug registers of every thread before it detaches.
  - The portable half lives in `gamegene-core::watch` and is fully tested with
    no game running: DR7 assembly (including the out-of-order 8-byte length
    code), hit aggregation by instruction, alignment refusal, and
    `module+offset` formatting. The Windows debugger glue is tested in CI on
    another process: the test watches a value that several threads keep
    writing, stops, and checks the process lives on.

### Changed
- **An exact scan for a Float finds what the game rounds to that number.** A game
  that shows 30 may hold 29.6 or 30.4, and only a value of exactly 30.0 used to
  match, so the first scan could answer "0 matches" for a number in plain sight.
  It now searches everything that rounds to what you typed, at the decimals you
  typed: 30 is 29.5…30.5, 30.4 is 30.35…30.45. The range is shown beside the
  box. Type more decimals to search closer. For a game that drops the decimals
  instead (30.9 shown as 30), *Between* still searches 30…31 with the second box
  empty. Integers are matched exactly, as before.
- **A group scan reads a Float the same way**: 30 is now 29.5…30.5 there too, where
  it was 30…31. The line under the box shows what is searched, as before.
- **A group scan takes ranges**: `30~31 12` is one value from 30 to 31 beside a 12,
  for floats and integers alike. This is how to search a game that drops decimals,
  or a number you only know roughly.
- **An unknown-value scan uses every core**, and so does narrowing it, up to the
  point where few enough candidates are left to list. On 2 GB with 8 cores (Linux)
  the first scan went from 0.9 to 0.3 seconds and *Unchanged* from 2.0 to 0.4,
  with the same results and no more memory.
- **The empty results list says what to do next**, instead of "not scanned yet":
  how to attach, then how to scan. *Detect game* is now *Detect and attach* and
  stands out until something is attached, because that is what it always did;
  *Attach* is greyed out once there is nothing left for it to do, and its
  tooltip says that attaching does not touch the game's save.
- **The two "Claude" themes are now called "Warm" and "Warm Dark".** Colours and
  typeface are unchanged, and a theme you had already picked stays picked.
- **The status bar speaks your language.** Its messages, about seventy of them,
  were English whatever the language was set to. What the system itself says
  about an error is passed on as it is.
- **The byte/text search runs in the background**, with a progress bar and a
  cancel button like the other scans. It used to freeze the window until it had
  read the whole game, twice for text.
- **The window can no longer be made smaller than 960 × 520**, half of a 1920
  screen. The scan panel gets what the two side panels leave, and at the old
  780 × 520 that was too little for a row of results.
- The *Types* window says `0` when no assembly is missing, instead of nothing.
- GameGene does less while idle on Windows: the name of the program in front is
  looked up when that changes rather than for each frame, and the module list a
  pinned entry needs once a second.
- `gamegene-platform` gains a `watchpoints` feature; `gamegene-app` forwards it
  as its own `watchpoints` feature. Neither is on by default.
- `ModuleInfo` carries the module's full `path`. On Windows it comes from the
  same Toolhelp snapshot entry the module list already read, so no new call.

### Fixed
- **Closing the window asks before it loses the cheat table.** Loading another
  table always did; the close button threw away whatever was not saved. Now it
  offers to save first, and stays quiet when there is nothing new to save.
- **An entry removed from the cheat table by mistake can be put back.** One click on
  the *×* was final. A button under the title now returns the last one removed.
- **Typing a number elsewhere no longer writes it into the game.** With the memory
  viewer open, digits typed while no box was active went over the byte selected in
  it, for example after pressing *Next scan*. They count there only after a click
  in the viewer.
- ***+ Table* in the memory viewer uses the type chosen beside it.** It took the one
  of the scan tab. Opening the viewer from a result or an entry sets that type.
- ***Detect game* on the game already attached keeps the scan.** Pressing it again,
  or double-clicking the process, started over and dropped the narrowed results.
- ***Cancel* stops *Drop moving* altogether.** It ended only the pass that was
  running; the next one started a moment later and went on removing candidates.
- **Changing the type in the middle of a scan no longer loses the candidates.**
  After an *Unknown initial value* scan as Int32, picking Float and scanning for a
  value broke the scan down, and everything found so far was gone. The type is now
  fixed until *Reset*; *Show as* still reads the results as any other. The *Group*
  tab has a type of its own, so choosing one there leaves the value scan alone.
- ***Pin* lists the shortest pointer paths first.** It followed long chains before
  short ones and stopped at 16, so where a game had many of them the direct path,
  the likeliest to last, was never looked at.
- **A save that fails no longer costs the old table.** Saving over a file emptied it
  first, so a full disk in the middle left neither the old table nor the new one.
- **A saved cheat table can always be opened again.** An entry added as Float where
  the game keeps something else can read as *not a number*, which the file format
  has no way to write: the whole table was then refused as *not a GameGene table*.
  Such an entry is now saved without a set value, and tables saved like that open.
- **Cancelling *Next scan* on the *Group* tab keeps the list.** It was emptied, and
  all that was left was to start over. The progress bar moves there now, too.
- **A scan or search that breaks down says so.** If its thread died the window
  showed *Scanning…* until GameGene was restarted.
- **Results are in view in a small window.** With the window near its smallest, the
  text and buttons above them left no room for the results of a group scan, or of a
  search with a hit pinned, in English and Japanese: something was found and nothing
  was shown. The group tab now explains only the step you are at, and the find tab
  drops its introduction while a hit is pinned. *+ Table* at the end of a row is no
  longer cut off; where it does not fit it is a *+*.
- **Headings were invisible on the light themes.** Panel titles and table
  headers were drawn white on white. Selected tabs and rows, blue on blue in
  the dark theme, are readable now too. A test checks the contrast of every
  theme.
- **Buttons of the scan panel were cut off**: *Search* at the size the window
  opens with, *Reset* and others in a smaller one or in Japanese. The rows wrap
  now, and a test looks for every button in all three languages.
- **Empty boxes no longer look filled in.** On the dark and warm themes the hint
  was as bright as typed text. It is grey in every box now, on the line where
  you type.
- **Closing *Settings* while it waits for a shortcut key stops the waiting.** The
  shortcuts were dead until then, and the next key typed anywhere became one.
- **The byte/text search and the pointer scan read around gaps too.** One page
  the game had freed made them skip the 4 MB around it, with whatever was there.
- **The top bar no longer draws over itself** in a narrow window or with a long
  game name: the tagline and the timer give way to the buttons.
- ***Find what accesses this* could not find anything, and stopping it could
  crash the game** (0.23.0-rc.1 to rc.3). Windows refuses the debug-register
  call unless its data sits on a 16-byte boundary, which the bindings do not
  ensure and nothing reported; the instruction address would have read as 0;
  and the registers were left set on detach, where the next access raises an
  exception with no debugger left to handle it. If no thread can be watched, the
  window now says why. It also watches the *attached* process: it used whichever
  row was highlighted in the list.
- **Long lists no longer slow the window down.** Every row was read from the game
  and drawn on every frame, in view or not: up to 5,000 results, or thousands of
  cells in the array window. Only what is in view is now. A record size too long
  to read is refused, and fields close to the end of a memory region are told
  apart again; they all came out as Int32 there.
- ***Find what accesses this* no longer keeps the PC busy after it has stopped.**
  The window went on drawing at full speed until it was closed, and listed every
  module of the game each time. Hits no longer pile up in memory while GameGene is
  minimised, either.
- **The cheat table no longer promises that every address is kept.** Under its
  title it said saved addresses persist; only pinned entries still work after the
  game restarts, and it says that now.
- **An address can be typed with or without `0x` in every box**, and one that is no
  address is explained. *Find what accesses this* refused `0x…` and answered with
  the caption of the box; *Go to* in the memory viewer did nothing.
- **The PlayerPrefs list has the window to itself until a value is selected.** The
  empty editor below it left two rows in a small window.
- **A plain letter can no longer be made a shortcut**, as it fired in the middle of
  typing a name. One set earlier still works, but not while a box is active.
- **The array window detected a multiple of the record size.** Records two or
  thirteen apart line up as well as neighbours do, and whichever repeated best
  by luck was taken: 16-byte records came out as 48 or 208. Of the sizes that
  fit equally well it now takes the smallest.
- **Freezing goes on while GameGene is minimised.** It ran with the drawing of
  the window, which stops when there is no window to draw, so a frozen value
  thawed the moment you went back to a full-screen game. It has its own thread
  now.
- **Attaching to another program no longer writes the last one's values into
  it.** Frozen raw addresses kept being written every 100 ms, wherever they
  landed in the new process. They are switched off now, and the status bar says
  how many; pinned entries stay frozen when the same game was restarted.
  Results, running scans, a running watch, and the undo of a hex edit or a fill
  no longer survive the switch either.
- **Negative numbers and decimals can be typed into the cheat table.** Each key
  was read as a finished number, so typing `-5` set 5 and `0.25` set 25. A value
  now counts once you leave the box or press Enter, which also keeps a frozen
  entry from writing 1 and 10 on the way to 100. Text that is no such value
  turns red and is not applied; Escape brings the old value back.
- **Loading a cheat table no longer writes to the game by itself**, and no longer
  replaces the table on screen without asking. Entries saved as frozen load with
  freezing off; tick the ones you want.
- **Narrowing an unknown-value scan no longer runs the PC out of memory.** The
  first *Changed* or *Unchanged* after it (or *Drop fluctuating*) wrote out
  every remaining candidate at 24 bytes each, so a 4 GB game needed about
  32 GB. Candidates now stay in the captured memory with one bit apiece until
  10 million or fewer are left: narrowing 256 MB peaks at 270 MB instead of
  2 GB, and still without a limit that could drop the value you are after.
- **Cancelling *Next scan* no longer throws candidates away.** It kept only
  what had been compared by then; now whatever was not compared stays.
- **The results filter no longer freezes the window** on a huge candidate list.
  It looked at every candidate again for each frame.
- **A *Between* scan with the second box empty no longer leaves a number behind.**
  It has always searched up to one more than the first box, but wrote that number
  into the second one, where it stayed: after 30…31, typing 50 in the first box
  searched 31…50. The box now shows it in grey and stays empty, so it follows the
  first box at every scan. With the *first* box empty nothing is scanned, as
  before; now the box is marked red and the message is in your language, for the
  other comparisons with a value too.
- **A second scan could drop the very address you were looking for.** Next scan
  re-reads nearby candidates in blocks of up to 64 KB, and `ReadProcessMemory`
  fails a whole request when any page in it is unmapped. A block that crossed
  such a gap, or a page the game freed between the two scans, therefore lost
  every candidate in it and could answer "0 matches" for a value still in
  place. The unknown-value scan was hit harder: it gave up on the rest of a
  region at the first unreadable page. All scan paths now read around gaps, so
  only what sat in the unreadable page is lost. Reads without a gap cost the
  same as before.
- Process list sorting used a double-allocating `sort_by`; now `sort_by_key`.
  (Only ever compiled on Windows, so CI's Linux clippy never flagged it.)
- **A damaged assembly could abort the app.** The metadata reader trusted each
  table's row count and reserved memory for that many rows before reading
  them, so one corrupt count (four billion rows) was an allocation the process
  could not survive. Row counts are now checked against the bytes actually
  present, and a file that claims more is refused as truncated. Found by a new
  test that flips every byte of a fixture assembly in turn.
- **A crafted assembly could still do it, three ways**: a field type nested a
  hundred thousand deep or an endless chain of base classes overflowed the
  stack, one number in a generic type asked for 30 GB of memory, and structs
  that double at every level never finished. Nesting is limited to 64 now, far
  above what compilers produce, and each struct is laid out once. Types that say
  they are declared inside each other overflowed the stack too.

### Security
- **A release is published only after its tests pass on Windows and Linux.** The
  build uses exactly the library versions those tests ran with, and the GitHub
  actions it is made of are pinned to fixed commits, which cannot be swapped.
  Both platforms appear at once, or neither does. Every change is also checked
  against the list of known vulnerabilities in the libraries used.
- **Every download brings its licences along**: that of GameGene (MIT), which was
  only named before, and those of the fonts built into it.
- Updated `serde_json`, `url` and `webbrowser` past their published advisories,
  and `clipboard-win`, `pin-project-lite` and others off withdrawn versions. For
  the Windows build one notice is left: `ttf-parser`, which draws the text, is no
  longer maintained. No hole in it is known, and egui has no replacement yet.

## [0.22.0] - 2026-08-13

### Added
- **Type hex straight over a byte in the memory viewer.** Two digits overwrite
  the selected cell and the write goes out immediately, the way Cheat Engine's
  memory view works; the cell shows `4_` while a byte is half-typed, Esc
  abandons it, and moving away with the arrows or the mouse abandons it too. A
  run of bytes can be typed without touching the mouse — the cursor advances
  after each one.
- **Undo the last byte** written that way. Cheat Engine has no undo here and a
  mistyped byte in a live game is otherwise unrecoverable; the fill writer had
  already set the precedent that a write this tool makes can be taken back.

### Changed
- **`gamegene-app` is a library with a twelve-line binary on top.** A UI whose
  only entry point is a `[[bin]]` cannot be reached from a test at all, which
  is why `tests/layout_probe.rs` *reimplemented* the layout it was checking and
  carried a comment asking whoever changed the real code to remember to change
  the copy. It now reads the app's own `theme::CONTROL_HEIGHT` and applies the
  app's own spacing, so it measures what ships. Every defect this crate has
  shipped has been a state-machine bug, and there are now three tests driving
  the real scan panel through a real `egui::Context` — including the 0.18.0 one
  where a chosen narrowing mode snapped back to `Exact`.
- **The hex editor's state machine is under test.** Six tests drive the real
  memory viewer through an `egui::Context` with synthetic key events: one digit
  writes nothing, two write the byte and advance, both digits in one frame both
  land, Esc and arrowing away each abandon a half-typed byte, and undo restores
  exactly what was overwritten. Hand-written UI state is where this crate's
  shipped defects have come from, and it is now the newest code that is checked
  rather than the newest code that is not.
- **Panel state is owned by the panel.** `GameGeneApp` had grown to 77 loose
  fields; the scan, find and memory-viewer state now live in `ScanPanel`,
  `FindPanel` and `HexView` (51 fields left at the top level). This is the
  structural cause of the 0.18.0 bugs rather than a tidy-up: "is a scan in
  progress?" was answered independently in several places, and a narrowing pass
  `take()`s the session, so code reading `session.is_some()` saw a gap that
  meant "no scan yet".

### Fixed
- **A fill no longer wraps round the address space.** `fill::field_addr` used
  plain arithmetic on an address the user types into a hex box, so a base near
  `u64::MAX` panicked in debug and — worse — wrapped in release, pointing a
  bulk write of up to 8,192 records at somewhere nothing asked for. The array
  *view* had been written with `checked_add` all along; the path that writes to
  memory had not. Records now stop where the address space does.
- **`NaN` and the infinities are rejected as search targets.** All three parse
  as floats and then match nothing — equality is how Exact/Changed/Unchanged
  compare and `NaN != NaN` — so the scan ran, found zero, and gave no reason.
- **The inspector no longer lags a frame behind a write.** Typed edits are
  applied *before* the window reads its 256-byte page, so the hex grid, the
  ASCII gutter and the interpreted values above all render the same post-write
  state; the write box and undo, which necessarily act after that read, now
  request a repaint instead of leaving the replaced value on screen.

## [0.21.1] - 2026-08-08

### Fixed
- **Ordering is exact for every integer now, not just in the scan loop.**
  0.14.0 made the specialized scan comparisons native, and the changelog said
  64-bit ordering was exact past 2^53 — but `ScanValue::num_cmp` still went
  through `f64`, and that is the path the result filter and the group scan's
  per-value check take. `>` / `<` / range predicates on `i64`/`u64` magnitudes
  above 2^53 compared two distinct values as equal. Integers now compare as
  `i128`; only a mixed integer/float comparison converts. (The roadmap still
  listed this as outstanding while the changelog claimed it was done — the
  roadmap was right.)
- **A read at a region edge returns what is there instead of nothing.**
  `ReadProcessMemory` fails atomically, so a fixed-size window read near the
  end of a region returned zero bytes rather than the ones that exist: the
  memory viewer showed a whole page as unreadable when scrolled to an edge,
  and structure dissection gave up entirely. A shared `read_prefix` in
  `gamegene-core` now reads forward a page at a time and returns the longest
  readable prefix; three call sites had each solved this separately.

### Changed
- **The pointer scan stops collecting at 8M pointer records** instead of
  growing until memory runs out — a multi-GB game with a dense managed heap
  can yield tens of millions, at 16 bytes each. Hitting the limit is reported,
  because "no path found" and "no path found in the part we could hold" are
  different answers.

## [0.21.0] - 2026-08-08

### Added
- **Pointer paths can be narrowed across restarts.** Pinning a table entry used
  to run a pointer scan and silently adopt the first path it found. One scan
  cannot tell a stable path from a coincidence — both resolve correctly in the
  run that found them — so "pinned" claimed something it had no evidence for.
  The candidates now open in a window: restart the game, find the value again,
  enter its new address, and revalidate to drop every path that no longer
  reaches it. Repeat across a few restarts and adopt a survivor. `revalidate`
  is pure core logic over `MemorySource`, tested against the mock.

### Changed
- **Text search stopped asking which encoding.** One "Text" mode now searches
  UTF-8 *and* UTF-16 and tags each hit with the one that matched, replacing
  the two modes that made the user guess. Nobody can know in advance whether a
  game stores strings as UTF-16 (.NET/Unity) or UTF-8 (native), so a wrong
  guess returned nothing and read as "this feature is broken". The status line
  reports the count per encoding.
- **The Find tab says what it is for**, and its pinned hit carries the two
  actions that follow from a hit: *Dissect* and *Narrow scan to here*. The
  latter seeds the results filter with a window around the address and returns
  to the value scan — the workflow the feature exists for (anchor on a name
  you can see in the game, then scan the bytes beside it) but never showed.

## [0.20.0] - 2026-08-06

### Added
- **Find is a tab, beside value scan and group scan.** It was folded away in a
  collapsing header under the value scan, which read as an accessory to
  scanning; it is a way of locating something and is used on its own.
- **Pin a search hit open.** Clicking a hit reads a wide window around it and
  holds the decoded text in a scrollable, selectable pane above the list. A
  hover tooltip vanishes the moment the pointer moves toward it — fine for a
  glance, useless for reading a structure or copying anything out of it. The
  pane also carries the buttons to open the address in the memory viewer or
  add it to the table, closing a gap where a search hit could only be reached
  via the cheat table.
- **Arrow keys move the selected byte in the memory viewer.** Left/right by a
  byte, up/down by a row, PageUp/PageDown by a screen, scrolling the window
  when the selection would leave it. Ignored while a text field has focus, so
  typing an address never also walks the grid.

## [0.19.0] - 2026-08-06

### Added
- **Search hits show what is there.** The Find results list gains a preview of
  the bytes at each match, decoded in whatever was searched for (UTF-8, UTF-16,
  or hex for a byte signature), truncated to one line with the rest on hover. A
  list of bare addresses cannot be triaged — a text search over a running game
  returns every occurrence of the needle, and telling the interesting one from
  a dozen string constants meant opening each in the memory viewer. Previews
  are captured once, when the search runs, rather than re-read every frame.

## [0.18.1] - 2026-08-02

### Added
- **"Show as" on the results list.** A type picker beside *Results* re-renders
  the same candidates as another type without rescanning, and hovering a value
  lists every interpretation of those bytes. This is the missing half of
  scanning integers to find floats: an Int32 scan does find a positive `f32`
  (its bit pattern orders the same way as the number), but the value then reads
  as `1157984256` when the game shows `2135`. Switching to Float makes the list
  legible — and an entry added from it becomes a Float entry, so the cheat
  table takes `3000` and writes `3000.0f` rather than making you convert.
- **Results filter.** A collapsible row above the results list narrows what it
  shows by address window and by value (> 0, < 0, or a range), with a
  `shown / total` count. It filters the *view*, not the candidate set, so
  clearing it brings everything back and the next scan still works from every
  candidate. Filtering happens before the 5,000-row display cap, so it can
  reach candidates the unfiltered list would never render. Bounds are typed as
  whatever the list is showing, so a filter reads in the same units as the
  values beside it.

### Fixed
- **The drop-fluctuating-values filter now runs all of its passes.** It tested
  "is there a session?" before "is a pass running?", but a pass in flight has
  taken the session — so the filter read that as "the run is over" and stopped
  after a single pass, which is far too few to remove anything that moves.
- **Picking a narrowing mode no longer snaps back to Exact.** A running next
  scan holds the session on the worker thread, and the mode combo read that
  temporary gap as "no scan yet", swapping its list for the first-scan one and
  overwriting the user's choice with `Exact` — most visible right after an
  unknown-value scan, whose first passes are the slow ones.

## [0.18.0] - 2026-08-01

### Added
- **Drop fluctuating values.** A new button beside *Next scan* narrows the
  candidate list to addresses that hold still, by running several "unchanged"
  passes spread over time. It clears out the timers, animation and per-frame
  scratch that flood the results of an unknown-value scan. A single
  "unchanged" scan compares two instants only, so a value that happens to
  match at both survives it; sampling repeatedly is what makes it stick.
- **Clear the whole cheat table.** A *Clear all* button in the table header,
  behind a confirmation — wiping hard-won addresses is not undoable.

### Changed
- **Narrowing modes lead with the relative ones.** After an "unknown initial
  value" first scan the mode combo now defaults to *Changed* instead of
  *Exact*, and lists Changed / Unchanged / Increased / Decreased first. The
  absolute predicates stay available (they filter the snapshot by its current
  value), just no longer in the way of the step that actually follows an
  unknown scan.
- **The memory viewer scrolls by rows.** The wheel over the hex grid now walks
  the address space one 16-byte row at a time, in either direction, instead of
  being stuck on a fixed 256-byte page reachable only via ±256. Elsewhere in
  the window the wheel still scrolls the panel.

### Fixed
- **Group scan no longer finds a group on one run and misses it on the next.**
  A value matching more slots than the per-value sweep limit kept whichever
  matches the worker threads happened to finish first — a different subset
  every run. The limit now always keeps the same (lowest) matches, the sweep
  is never cut short, and a value too common to sweep in full is reported in
  the status line instead of silently returning partial results. Where a
  value did hit the limit, partners are re-read around the anchor rather than
  dropped for being above the cut.
- **Group rescan no longer drops hits near a region edge.** The window around
  an anchor was read in one call; because `ReadProcessMemory` fails
  atomically, a window running off the end of a region returned nothing and
  discarded the hit even though the partner sat right beside the anchor. The
  window is now read a page at a time.

## [0.17.1] - 2026-07-23

### Added
- **Verifiable downloads.** Every release archive now ships a matching
  `.sha256` checksum, and the release notes explain how to check it.

### Documentation
- **Antivirus false positives explained.** A new README section — and a note
  appended to every release — covers why Windows Defender may flag GameGene as
  `Trojan:Win32/Wacatac.H!ml`, what the tool does *not* do (no network,
  persistence, data collection, or dropped files), and how to verify a
  download via SHA-256 and VirusTotal.

## [0.17.0]

### Changed
- **Save defaults to the game's name.** The save-table dialog now pre-fills
  the file name from the attached process (e.g. `eldenring.ggtable`) instead
  of the generic `GameGene.ggtable`, so tables land beside the game they
  belong to. A trailing `.exe` is dropped and awkward characters are cleaned;
  with nothing attached it falls back to the app name.

## [0.16.1]

### Fixed
- **Memory viewer "Go" now re-selects the jumped-to byte.** Before, only the
  window moved: the old selection (often outside the new window) lingered, so
  the inspector never followed the jump and the address looked "unannotated".
- **Array dissection recognizes whole-number floats.** The field-type
  heuristic required a fractional part, so a column of values like 90.0 —
  exactly what game floats look like (HP, speed, angles) — was typed Int32
  and displayed as 1119092736. Whole-number floats of sane magnitude now
  infer as Float. (Note: a float's *raw bytes* legitimately start with `00`s
  — 90.0f32 is `00 00 B4 42` little-endian; the inspector's Float row is the
  place to read it.)

## [0.16.0]

### Changed
- Group scan now shows the **same determinate progress bar** as the value scan
  — its total spans every value's sweep, so the bar fills 0→100% across the
  whole scan. The rescan stays indeterminate (it only reads a small window
  around each anchor).

### Fixed
- **Group scan with a repeated or decoy value is reliable now.** Rescan
  re-searches around each anchor instead of trusting the single nearest partner
  the first scan recorded, so a real group is no longer dropped when an
  unrelated occurrence of a value happened to sit closer. Covers `[33 30] ->
  [33 34]`, `[20 20] -> [21 20]`, and the decoy case, each with a test.
- Value and group scans **auto-reset when a scan finds 0 matches**, so First
  scan is usable again immediately without a manual Reset.
- Traditional Chinese: the fill "Step" label reads 級距 (was 步進, which is
  really only idiomatic in 步進馬達 / stepper motor).
- CI: reworded a test doc comment whose line began with `+`, which clippy 1.97
  (`doc_lazy_continuation`) parsed as a Markdown list item and rejected under
  `-D warnings` — this had broken the 0.15.0 build.

## [0.15.0]

### Added
- The array / structure view shows records on **both sides** of the base
  address — the base is centred and highlighted (accent colour + tinted row),
  so you can see the records before it, not only after.
- Clicking an array cell now opens an **"Add to table?"** confirmation with an
  editable name (Enter confirms), instead of adding to the table immediately.
- **Group scan runs on a background thread** with a progress indicator and a
  Cancel button, plus a **Reset** button; first scan locks after it runs (like
  the value scan) until Reset, so an accidental click can't wipe results.

### Fixed
- **Group scan with a repeated value** (e.g. `[30 30]`) now pairs two *distinct*
  nearby addresses instead of matching a single value with itself. HP and MP
  both at 30 are found as a group; a lone 30 with no partner nearby no longer
  produces a false hit.
- Array / structure control-bar labels (`0x` / Stride / Rows) are vertically
  centred; a bare label used to top-align against the taller inputs and
  buttons, sitting noticeably high. The same fix is applied to the
  memory-viewer bar and the new confirmation dialog.

## [0.14.0]

### Added
- **Scans run on a background thread** with a progress bar and a Cancel button.
  A first/next scan over a multi-GB game no longer freezes the window, and
  frozen table entries keep being re-written while a scan runs.
- First scan stops at a candidate cap (10M) instead of exhausting memory on a
  too-common value (e.g. scanning for `0`), reporting that the value is too
  common to narrow.

### Changed
- **Faster scanning.** The inner loop is specialized per value type and
  compares raw native values, building a `ScanValue` only for actual matches;
  regions are scanned in parallel across all cores (aligned work splitting, so
  results are identical to the old serial scan). The byte/text finder anchors
  on the first concrete byte and uses SIMD (`memchr`) to skip between
  candidates.

### Fixed
- 64-bit integer comparisons (`>`, `<`, ranges) are now exact past 2^53.
  Ordering previously went through `f64`, which could not distinguish very
  large `i64`/`u64` values.

## [0.13.0]

### Added
- **Group scan with float ranges**: when the value type is Float/Double, each
  entered value matches a `v…v+1` range — the way to find values a HUD shows
  as "12" that are really 12.37 in memory, where an exact match can never hit.
  The interpreted ranges preview live under the input as you type, and
  "Next scan" narrows with ranges too.
- **Offsets column in group results**: each hit now shows where every other
  value sits relative to the anchor, with its live value (hover for full
  numbers and absolute addresses). This is the struct layout at a glance —
  previously the other matches were found but never shown, and Dissect (built
  for repeating arrays, not a single struct) couldn't reveal them.
- Group input ignores brackets and parentheses, so a pasted `[ 100 50 12 ]`
  parses fine.
- Headless layout test asserting toolbar controls share one height and
  centreline, and grid rows centre labels against their cells.

### Changed
- One standard control height across the UI: text inputs now match button
  height, and mixed small/full-size buttons in the same row were unified
  (memory viewer address bar and inspector, process panel Detach). Small
  buttons remain only inside dense grid rows and as heading chips.
- Group-scan exact matches align to the value size (struct fields are
  aligned), reducing false positives from overlapping byte patterns.
- Windows attach asks for read-only access when full access is denied, so
  protected processes can still be scanned; edits then fail with a clear
  error, matching the Linux backend.

### Fixed
- Linux: module paths containing spaces (common under Proton, e.g.
  `.../steamapps/common/Game Name/Game.exe`) now parse correctly from
  `/proc/<pid>/maps`, so module-relative locators resolve for those games.

## [0.12.0]

### Fixed
- Memory viewer and Array / structure windows are clamped inside the app
  window every frame. Window sizes are remembered across restarts, so a size
  saved by an older version (whose layout auto-grew past the frame) used to
  come back after updating — bigger than the app window, with the bottom and
  the resize corner out of reach. Both windows also gained a minimum size, and
  their control bars wrap at narrow widths instead of poking past the frame.
- Cheat table rows no longer shake when a watched value fluctuates — the live
  "now" value sits in a fixed-width cell (full value on hover), as the scan
  results and the memory-viewer inspector already did.

### Added
- **Japanese UI** (日本語), selectable next to English and 繁體中文.
- **Group rescan**: after a group scan, change the values in game, type the new
  numbers, and press "Next scan" to narrow the hits — each hit remembers where
  every value matched, so the whole group is re-checked, not just the first
  value. This is the before/after workflow users expected from the group tab.
- Headless layout regression tests for the viewer windows: window size must
  stay stable while a value fluctuates, resizing is clamped to the viewport,
  and nothing may paint past the frame.

### Changed
- `app.rs` (2000+ lines) split into focused modules — `app/{chrome, process,
  scan, table, memview, array}.rs` — and `i18n.rs` into one file per language
  (`i18n/{en, zh_hant, ja}.rs`), so adding a language or a panel touches one
  small file. No behavior change.

## [0.11.0]

### Fixed
- Memory viewer and Array / structure windows no longer spill their content
  past the window frame and can be resized freely. They dropped the nested
  panels (which made the window auto-grow to its content); a fixed control bar
  now sits above a single scroll area, so the window is a stable viewport and
  the body scrolls within it.
- Memory viewer no longer jitters when a shown value fluctuates — the window is
  now a fixed size instead of resizing to its content every frame.

### Changed
- Group scan hint clarified: it is a single simultaneous search of the values
  as they are *now* (not a before/after scan), and results list the first
  value's address — dissect or open it in the viewer to see the whole group.

## [0.10.0]

### Changed
- Scan panel now has **tabs**: "Value scan" (the usual type + exact/greater/
  between/… scan) and "Group scan". Group scan moved out of a cramped
  collapsible into its own tab with a full results list — double-click, right-
  click, or the button to add a hit to the table, same as normal results.
- Memory viewer and Array / structure windows now keep all their content inside
  one scroll area under a fixed control bar, so the windows resize freely
  without the inspector, fill controls, or grid spilling outside the frame.

### Fixed
- Array / structure cells truncate long values (e.g. floats with many decimals)
  so a single cell can't widen the grid; the full value shows on hover.

## [0.9.0]

### Added
- **Group scan** (in the scan panel): enter several values (e.g. `100 50 12`,
  interpreted as the selected Type) and a byte span, and it finds addresses of
  the first value that have all the others within that span — Cheat Engine's
  "group / commonality" scan, useful for locating a struct from known fields.

### Changed
- Memory viewer: the value inspector and the write / +Table / Dissect controls
  now sit directly under the address bar instead of at the very bottom, so
  editing is within easy reach; the hex grid fills the space below.

## [0.8.0]

### Added
- **Fill / bulk write** in the Array window: set one field across every record at
  once — a fixed value, or an incrementing integer (start + step). It always
  **previews** the exact addresses and bytes first, **caps** the count, and backs
  up the originals so **Undo** restores them. This completes the item/move
  bulk-editing story.

### Changed
- Float values now display with a decimal point (`100.0`, not `100`) so they read
  as floats.
- Scan results truncate long values (many decimals) to keep the column steady;
  the full value shows on hover.

### Fixed
- "Between" inputs are tidied before scanning: a missing upper bound is filled
  with lower + 1 (`11…` → `11…12`), and a reversed range is swapped
  (`28…11` → `11…28`).

## [0.7.0]

### Added
- **Array / structure dissection** (new "Array" window, also reachable from the
  memory viewer's "Dissect array"). Point it at one record's address and it
  detects the record size (stride) by looking for the memory's period, lays the
  array out as one row per record, and infers each field as Int32 or Float. The
  stride is editable, and clicking any cell adds it to the cheat table. This is
  the groundwork for bulk item / move editing (the fill/repeat writer is next).

### Fixed
- Memory viewer no longer shakes left-right when a shown value fluctuates: the
  interpreted-value column is a fixed width, so a value changing length can't
  resize the window each frame.

## [0.6.0]

### Added
- **Settings persist across restarts**: the chosen theme, language, and keyboard
  shortcuts are saved and restored (via eframe storage).
- **Editable keyboard shortcuts** (new "Settings" window): Detect game, Attach,
  Save, Load, toggle Memory, First scan, Next scan, and Reset. Click "Change" to
  rebind (Esc cancels) and "Reset to defaults" to restore them. Defaults are
  Ctrl + a letter (e.g. Ctrl+S save, Ctrl+M memory, Ctrl+G detect game).

### Changed
- Claude Dark uses a warmer, lighter charcoal background (no longer near-black)
  and cleaner near-white text (no more tan tint).
- Memory viewer inspector shows the raw hex plus Int32 and Float by default;
  "More types" expands to every type.

### Fixed
- Memory viewer no longer shakes when hovering a cell — hover/active states no
  longer expand widgets, so the grid stops reflowing under the cursor.

## [0.5.1]

### Added
- The Claude theme now also uses a serif typeface (bundled Liberation Serif,
  SIL OFL 1.1 — see `crates/gamegene-app/assets/serif.LICENSE.txt`), for a
  warmer, more editorial feel closer to Claude's own look.

### Changed
- Memory viewer layout: the address bar (top) and the inspector/editor (bottom)
  are now fixed, while the hex/ASCII grid in the middle scrolls both ways — a
  narrow window shows scrollbars instead of overflowing. Long readings (e.g. an
  `f64`) are truncated with the full value shown on hover.
- Release archives now include the version, e.g.
  `gamegene-0.5.1-linux-x86_64.tar.gz`.

## [0.5.0]

### Added
- **Claude theme.** Two extra options in the theme picker — "Claude" and
  "Claude Dark" — with a warm cream / terracotta palette alongside the existing
  Apple (System / Light / Dark) skins.
- The app version is shown next to the title and in the window title bar, and is
  recorded in saved cheat-table files (`app_version` field).
- Results list is now Cheat-Engine-like to work with: **double-click** a row to
  add it to the table, or **right-click** for a menu (add to table / open in the
  memory viewer).

## [0.4.1]

### Added
- Cheat-table entries now show their current memory address (in accent colour)
  with a "Memory" button that opens the memory viewer focused on that address,
  so entries are easy to tell apart when editing more than one.

### Fixed
- The results list no longer shakes when there are many matches: the live value
  column is a fixed width and the scroll area no longer auto-shrinks, so a value
  changing length can't reflow the grid each frame.
- "First scan" is now disabled once a scan is in progress — use "Reset" to start
  over — so an accidental click can't discard the narrowed results.
- Windows taskbar / Explorer now show the GameGene icon: the icon is embedded
  into the `.exe` as a resource at build time (`build.rs` + `winresource`),
  since the runtime window icon alone does not cover those.

## [0.4.0]

### Added
- **Memory viewer** (toggle "Memory"): a hex/ASCII grid over a windowed read of
  the target, live-refreshed. Click a byte to see it decoded as every value
  type, write a value at that address, or add it to the cheat table. Reads only
  the visible 256 bytes, so it is cheap. Planned follow-ups (structure
  dissection, fill tool) are in [ROADMAP.md](ROADMAP.md).

## [0.3.0]

### Added
- **Pointer scan.** "Pin" a cheat-table entry to search for a pointer path from
  a static module base to its address; the locator is rewritten as that pointer
  chain so the entry keeps working after the game restarts.
- **Find bytes / text.** A locate tool: search for an array of bytes (with `??`
  wildcards) or text (UTF-8 or UTF-16), e.g. an item's name, then add a found
  address to the cheat table and edit it.
- Brand icon (radar + gene-helix motif) as the window/taskbar icon and README
  logo, generated from `assets/make_icon.py`.

### Changed
- Faster, lighter scanning: `next_scan` on a candidate list now coalesces nearby
  addresses into block reads instead of one syscall per address, and an "unknown
  initial value" first scan stores a compact byte snapshot instead of a struct
  per address (no longer blows up to many GB on large targets).

### Fixed
- UI symbols no longer render as "tofu" boxes: the check mark, remove (×),
  arrow, and plus glyphs are replaced with widely-supported characters, and
  attach state is shown with colour plus a plain bullet.

## [0.2.1]

### Fixed
- "Detect game" no longer locks onto the Windows shell (`explorer.exe`) or
  system UI when switching windows — it keeps the real foreground game and now
  shows the detected target (name + pid) next to the button.

### Changed
- Releases are published with the GitHub CLI instead of a third-party action,
  removing the Node-20 deprecation warning and future maintenance.

## [0.2.0]

### Added
- English / Traditional Chinese language toggle, with a system CJK font loaded
  at startup so Chinese renders (Windows 微軟正黑體, Noto CJK on Linux).
- Running-time clock (HH:MM:SS) in the header.
- "Detect game" button that locks onto the current foreground window's process
  (Windows only; no-op elsewhere).

### Changed
- **Renamed the project from MemGene to GameGene** — crates (`gamegene-*`), the
  `gamegene` binary, the config directory, and the cheat-table extension
  (`.mgtable` → `.ggtable`). Tables saved by 0.1.0 keep the old extension.
- Attaching is now explicit: click selects a process (highlighted), then connect
  via an **Attach** button or double-click. Success/failure is shown clearly.
- The cheat-table save dialog now defaults the filename to `GameGene.ggtable`.

### Fixed
- Attach result was previously easy to miss (only a faint status line); it is
  now a prominent success/error indicator.

## [0.1.0]

### Added
- Memory scan engine: first scan and iterative next scan over Int/UInt/Float
  types, with exact / greater / less / between / unknown / changed / unchanged /
  increased / decreased predicates.
- Cheat table with absolute, module+offset, and pointer-chain locators; save and
  load as JSON, apply values, and freeze (continuously re-write).
- egui desktop UI with an Apple-flavored light/dark theme.
- Windows (`ReadProcessMemory`) and Linux (`/proc`) memory backends behind a
  common `MemorySource` trait, plus a mock backend for tests.
- CI (fmt, clippy, tests on Linux; build + test on Windows) and a tag-triggered
  release workflow that builds binaries for Windows and Linux.
