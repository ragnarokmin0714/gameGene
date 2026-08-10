# CLAUDE.md — GameGene

Conventions that are not visible from reading the code, and the ones that cause
rework when missed. Commit-message rules live in the personal global
`~/.claude/CLAUDE.md` and are not repeated here.

## What this is

A Cheat Engine-style memory scanner for **single-player, unprotected games**.
Attach to a process, find a value, pin its address, edit or freeze it, save the
findings to a cheat table.

## Architecture — the dependency direction is the whole design

```
gamegene-app       egui UI; a library, plus a ~20-line binary that opens a window
     │ calls
     ▼
gamegene-core      scan engine, cheat table, value types; DEFINES `MemorySource`
     ▲                                    ← no OS calls, ever
     │ implements
gamegene-platform  Windows (RPM/WPM) / Linux (/proc) / and `MockMemory` in core
```

Ports and adapters. Core states what it needs (`MemorySource`) and never learns
what is on the other side, so the engine runs against a `Vec<u8>` in tests.

- **`gamegene-core` has `unsafe_code = "forbid"`.** Every `unsafe` in the
  project lives in `gamegene-platform` (~500 lines, small enough to audit).
  Keep it that way; it is the main safety argument for the tool.
- **New OS support = a new adapter**, not a change to core.
- `MemorySource::read` may return a **short read**; that is normal near a region
  edge and is not an error. On Windows it can also fail *atomically* — use
  `process::read_prefix` for any fixed-size window read rather than one call.

## Verification — run all four, in this order

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings   # --all-targets: CI uses it
cargo test --workspace
cargo build --release --workspace                       # before tagging only
```

`--all-targets` is not optional: without it, lints in test files slip through
and CI fails after you have pushed.

## Testing

- **Core logic is tested against `MockMemory`** — no game, no display, no
  privileges. If a change to core is hard to test this way, the abstraction is
  probably wrong.
- **App state machines are where the bugs are.** Two shipped in 0.18.0 (a
  filter that cancelled itself, a mode that reverted mid-scan) and `cargo test`
  could not see either. Two ways to reach them:
  - extract the decision into a **pure function** (`settle_step` in `app/scan.rs`)
    and test the ordering directly;
  - or drive the real panel: `GameGeneApp::with_context(&ctx)` then
    `ctx.run(|ctx| app.scan_panel(ctx))` — see `app::tests`.
- `tests/layout_probe.rs` measures geometry headlessly. `egui::Grid` sizes from
  the **previous** frame, so run ≥2 frames before asserting.
- **Do not add test-only public API to core.** Put the test inline in the module
  where the internals are already reachable.

## Docs are part of the change

- **CHANGELOG.md** — user-facing, and says *why*, not just what.
- **ROADMAP.md** — planned work, **rejected alternatives with reasons**, and
  standing constraints. It is closer to an ADR log than a to-do list.
- **Delete a roadmap item when it ships.** Both files have contradicted the code
  more than once (the roadmap claimed native integer comparison was outstanding
  after the changelog said it was done — each was half right). When touching an
  area, check what these two say about it.

## Releases

- The version bump is **its own commit**: `chore(release): X.Y.Z`.
- **Pushing `main` does not release anything.** `.github/workflows/release.yml`
  triggers on the `v*` tag; `git push origin vX.Y.Z` is what builds and
  publishes. Check `git ls-remote --tags origin` rather than assuming.
- 0.x semantics: any new feature → **minor**; fixes only → **patch**.
- **UI changes get a smoke test on Windows before the tag.** Green tests are not
  evidence that an egui panel renders. Cut a **pre-release** to get a built
  Windows binary to test with, rather than building locally or publishing a
  final release you may have to follow with a fix:

  ```
  version = "0.22.0-rc.1"   →  tag v0.22.0-rc.1   # published as a pre-release
  smoke test the built artifact
  version = "0.22.0"        →  tag v0.22.0        # the real thing
  ```

  A tag containing `-` is marked pre-release by the workflow, so it never shows
  as "Latest". Keep the changelog section as `[Unreleased]` until the final tag
  — an rc is a candidate, not a released version.
- Never rewrite a published commit or move a published tag. Verify against the
  remote first — a local view can be several pushes stale.

## i18n

`i18n/mod.rs` holds a `Tr` struct; `en.rs` / `zh_hant.rs` / `ja.rs` each define
every field, so a missing translation is a **compile error**. Adding one string
means editing four files. Value-type labels (`Int32`, `Float`) are deliberately
left untranslated.

## Standing constraints

These are decisions, not open questions — see ROADMAP "Non-goals".

- **No code injection into the target.** Read, write, and (later) debug-register
  watchpoints are the ceiling. Calling a method inside the game is out of scope,
  whatever it would buy. This rules out a Cheat Engine-style Mono dissector and
  any BepInEx-equivalent.
- **Global hotkeys stop at `RegisterHotKey`.** If it is not enough, drop the
  feature — a low-level keyboard hook is the keylogger API, and combined with
  RPM/WPM it completes a malware profile.
- **Single-player, unprotected games.** Defeating anti-cheat is not a gap to
  close.
- Antivirus false positives are a real constraint, documented in the README.
  Weigh any new OS API against it; reading a file from disk costs nothing,
  `DebugActiveProcess` costs a lot.

## Environment

- The dev box is **headless Linux (aarch64)**; the user tests **Windows release
  builds**. Anything that needs a display must be verified there.
- 64-bit targets only (`POINTER_SIZE = 8`); little-endian is assumed throughout.
- `[profile.dev] debug = "line-tables-only"` — full symbols tripled
  `target/debug`, and a version bump makes every artifact new while cargo never
  collects the old ones. `cargo clean` after a run of releases.
