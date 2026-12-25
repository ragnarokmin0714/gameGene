<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/gamegene-dark.svg" />
  <img src="assets/gamegene.svg" width="88" align="right" alt="GameGene logo" />
</picture>

# GameGene

A memory scanner and value editor for **single-player games** — find a value
(HP, MP, EXP, currency, item count), pin down its address, and edit or freeze
it. Save what you find to a *cheat table* so you never have to rescan.

> **Scope & ethics.** GameGene is for single-player / offline games and your own
> processes, on your own machine. Using it against online or multiplayer games
> violates their terms of service, trips anti-cheat, and affects other players.
> Don't. See [Legal & ethical notes](#legal--ethical-notes).

---

## How it's built

GameGene is a Cargo workspace of three crates, each with one job:

| Crate | Role | Contents | OS-dependent? |
|-------|------|----------|---------------|
| **`gamegene-core`** | The brain (rules) | Value types, the scan engine (first scan → next scan), the cheat table, and the `MemorySource` trait. | No — pure logic, unit-tested on any platform. |
| **`gamegene-platform`** | The hands (touching the OS) | Implementations of `MemorySource`: Windows (`ReadProcessMemory`/`WriteProcessMemory`), Linux (`/proc`), and a mock. The right one is chosen at compile time via `cfg`. | Yes — all `unsafe` syscalls live here. |
| **`gamegene-app`** | The face (UI) | The egui desktop app (`gamegene` binary) that wires core + platform together. | Through the two crates above. |

The key idea: **`gamegene-core` never calls the operating system.** It talks to
the world only through the `MemorySource` trait. That's what makes the scan
logic testable without a real game, and what keeps the risky platform code
quarantined in one place. Adding a new OS means adding one file in
`gamegene-platform`; core doesn't change.

```
  gamegene-app        ──  egui desktop UI; the binary you launch
       │  calls
       ▼
  gamegene-core       ──  scan engine, cheat table, value types;
       ▲                 defines the MemorySource trait; no OS calls
       │  implements the trait
  gamegene-platform   ──  Windows / Linux / mock; the real syscalls
```

---

## Building

Prerequisites: a recent Rust toolchain via [rustup](https://rustup.rs).

```sh
# from the workspace root
cargo build --release        # release binary at target/release/gamegene[.exe]
cargo test  --workspace      # run the engine + cheat-table + backend tests
```

GameGene is a **64-bit** program for 64-bit games. In a 32-bit game scanning,
editing and freezing work, and pinning does not.

---

## Using it per platform

### Windows 11 (primary target)

1. `cargo build --release` → `target\release\gamegene.exe`.
2. **Run as Administrator.** Attaching to another process needs the
   `PROCESS_VM_READ | PROCESS_VM_WRITE | PROCESS_VM_OPERATION` rights, which a
   normal user token may not grant against a game.
3. Launch your single-player game, switch back to GameGene and press **Detect
   and attach**, or pick the process in the left list → **Attach**.
4. Scan → change the value in-game → **Next scan** to narrow → edit or freeze.

Caveats:

- **Windows Defender / SmartScreen may flag it** — as a `HackTool`/PUA, or with
  a generic machine-learning verdict such as `Trojan:Win32/Wacatac.H!ml`. That
  is expected for anything that reads and writes another process's memory; it is
  a false positive, not a virus. See
  [Antivirus false positives](#antivirus-false-positives) for why, and how to
  verify the download yourself.
- **Anti-tamper (e.g. Denuvo) on some AAA titles** does integrity checks that
  can revert writes or make addresses hard to locate. This is a difficulty
  wall, not a legal one, and it only matters for protected big-budget games —
  simpler single-player titles behave like the examples above.

### SteamOS / Steam Deck

The important nuance: most Windows games on the Deck (e.g. FF7 Rebirth) run
through **Proton (Wine)**. From Linux's point of view that game is still just a
**normal Linux process**, and its memory lives in that process's address space —
so the Linux `/proc` backend can scan it.

1. Switch to **Desktop Mode** (KDE Plasma) — GameGene is a windowed GUI.
2. Install Rust with rustup. SteamOS's system partition is read-only, but
   rustup and Cargo install under `~/.cargo` in your home directory, which is
   writable, so no `steamos-readonly disable` is needed just to build.
   (Building the GUI may need X11/Wayland dev headers; if a build fails on
   missing system libraries, install them or build on another Linux box and
   copy the binary.)
3. `cargo build --release`, run `./target/release/gamegene`.
4. Attach to the game process. Under Proton it's usually the game's `.exe`
   running under `wine`/`pv-bwrap`; the Windows PE modules show up in
   `/proc/<pid>/maps`, so module-relative locators can still resolve.

Permissions: reading/writing another process needs ptrace access. Same-user
processes usually work; if attach fails, check `kernel.yama.ptrace_scope`
(`sysctl kernel.yama.ptrace_scope`) or run with `sudo`.

### Other Linux

Same as above, minus Proton — attach directly to a native Linux game process
via the `/proc` backend. The included `selftest` integration test attaches to a
second process, reads and edits it, and so proves the backend end to end, on
Linux and on Windows.

### macOS

Not supported yet: the backend returns an empty process list. Adding support
means implementing `MemorySource` with `mach_vm_read_overwrite` /
`mach_vm_write` in `gamegene-platform` (and code signing / entitlements to attach
to other processes).

---

## Antivirus false positives

Windows Defender (and some other engines) may quarantine `gamegene.exe` or warn
on download, often with a generic label like **`Trojan:Win32/Wacatac.H!ml`**.
**This is a false positive.** Here is the honest explanation so you can decide
for yourself.

**Why it happens.** GameGene enumerates running processes, opens another
process, and reads and writes its memory (`OpenProcess`,
`ReadProcessMemory` / `WriteProcessMemory`, `VirtualQueryEx`). That exact
sequence is what a game trainer does — and also what a malicious injector does.
Heuristic / ML scanners match on the *behaviour*, not the intent, so any honest
memory tool trips them. The `!ml` suffix means the verdict came from a machine-
learning model, not a specific signature; `Wacatac` is a catch-all family name.
It is the single most common false-positive label for unsigned developer tools.

**What GameGene does *not* do**, unlike real Wacatac trojans:

- No network connection — it never phones home or contacts a command server.
- No persistence — it does not add itself to startup, services or scheduled
  tasks.
- No data collection — no credentials, keystrokes, browser data, or wallets.
- No dropping / downloading of other executables.

What it does do is read and write the memory of the process **you** attach to,
and — only in the *PlayerPrefs* window — read that one Unity game's own saved
values in the registry (`HKEY_CURRENT_USER\Software\<company>\<game>`), and
change the ones you press *Write* for, after backing them all up. And it's
open source — you can read every `unsafe` syscall in
[`gamegene-platform`](crates/gamegene-platform/src) and build it yourself.

### Verify the download yourself

Every GitHub release ships a `.sha256` checksum next to each archive. Confirm the
file you downloaded is byte-for-byte the one the workflow built:

```powershell
# Windows (PowerShell)
Get-FileHash -Algorithm SHA256 .\gamegene-<version>-windows-x86_64.zip
```

```sh
# Linux / macOS
sha256sum gamegene-<version>-linux-x86_64.tar.gz   # or: shasum -a 256 <file>
```

Compare the output to the published `.sha256`. If it matches, the file was not
tampered with in transit.

**See the community scan on VirusTotal.** Take the SHA-256 from above and open:

```
https://www.virustotal.com/gui/file/<paste-the-sha256-here>
```

You'll typically see only a couple of heuristic/ML engines flagging it while the
large majority report clean — the fingerprint of a false positive. You can also
upload the archive there yourself.

### If a warning still worries you

- **Report the false positive to Microsoft** at
  <https://www.microsoft.com/wdsi/filesubmission> (choose *software developer →
  incorrectly detected*). They usually clear it from the cloud definitions
  within a day or two.
- **Build from source** instead of downloading a binary (see
  [Building](#building)) — you control exactly what runs.
- **Prefer a longer-established build?** Every past release stays available on
  the [Releases page](../../releases). Builds from **0.16.0 and earlier** have
  been public and unchanged for much longer, so if you'd rather run something
  with a longer track record, pick one of those. Note it's the same class of
  tool, so Defender may still flag it — the detection is behavioural, not
  specific to any version.

---

## The cheat table (so you never rescan)

Once a scan pins down an address, click **＋ Table** to save it. A table entry
has a label, a value type, a *locator*, and an optional value to write or
freeze. Tables save/load as `.ggtable` JSON files.

A locator says *how to find the address again*:

- **Absolute** — a fixed address. Only valid for the current game run, because
  the OS relocates everything (ASLR) on restart.
- **Module + offset** — `game.exe + 0x1234`. Survives a restart as long as the
  module loads at a resolvable base.
- **Pointer chain** — `[[[game.exe+base] + o1] + o2] + o3`. The robust option:
  it re-derives the address by following pointers, surviving restarts even when
  the value's allocation moves.
- **Code** — a pointer chain whose start is found by the game's own code that uses
  it. It survives small game *updates* as well, which move `game.exe+base`.

Click **Pin** on a table entry to run a *pointer scan*: GameGene searches for
pointer paths from a static module base to the entry's current address and lists
them. One scan cannot tell a stable path from a coincidence, so restart the game,
find the value again, enter its new address and press **Revalidate**; after a few
rounds, press **Use this** on one that is left. The entry then survives restarts.

Press **Survive updates** on a pinned entry to have it found by its code from then
on, each time you attach. The code is only read. If an update changed too much, the
entry says so and writes nothing. It works for native games and Unity games built
with IL2CPP, not for Unity games on Mono.

So the "avoid rescanning" workflow is: find it once → **Pin** it → next session,
**Load** the table and **Apply** or **Freeze** without scanning again.

---

## When a scan finds nothing: PlayerPrefs

If every scan of a Unity game ends at zero matches, the number may not be in
memory as a number at all. Some games keep their stats as text in Unity's
*PlayerPrefs* (the registry, on Windows). Attach to the game, open
**PlayerPrefs**, search for the amount you see in the game, and write a new one.

Load your save first and edit after: loading usually overwrites these values.
Then save in the game. An edit the game never saved is gone when it restarts.
Before the first edit GameGene saves all of them to a `.reg` file and shows
where; double-click it to put everything back.

---

## Legal & ethical notes

- **Single-player / offline only.** Editing values in a game you own, running on
  your own machine, affecting only your own save, is equivalent to a built-in
  cheat code. That is GameGene's intended use.
- **Do not use it on online or multiplayer games.** It breaks their terms of
  service, trips anti-cheat (bans), and can affect the shared server state and
  other players — regardless of how harmless your intent is.
- Loading a cheat table from an untrusted source lets it write attacker-chosen
  values into the process you attach. Only load tables you trust.

## License

MIT, see [LICENSE](LICENSE). The fonts built into the program have licences of
their own, in [licenses/](licenses/); both come with every download.
