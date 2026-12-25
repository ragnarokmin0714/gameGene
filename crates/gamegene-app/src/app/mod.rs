//! The GameGene desktop app: attach to a process, scan, narrow, and manage a
//! cheat table of found values.

use eframe::egui::{self, Key, RichText};
use gamegene_core::constants::{APP_NAME, REFRESH_INTERVAL_MS, SETTLE_INTERVAL_MS, SETTLE_PASSES};
use gamegene_core::fill::{plan_fixed, plan_increment};
use gamegene_core::find::{parse_aob, preview, text_pattern, PreviewStyle, TextEncoding};
use gamegene_core::group::{GroupHit, GroupQuery};
use gamegene_core::hexview::{ascii_char, focus_on, interpret, selected_offset};
use gamegene_core::pointer::revalidate;
use gamegene_core::scan::{Compare, ResultFilter, ScanSession};
use gamegene_core::signature::pattern_text;
use gamegene_core::structure::{dissect, infer_fields, Field, StrideOptions};
use gamegene_core::table::{CheatTable, Locator, TableEntry};
use gamegene_core::value::{ScanValue, ValueType};
use gamegene_core::{read_prefix, MemError, MemorySource, ScanError, TableError};
use gamegene_platform::{
    attach, foreground_process, list_processes, pref_store, ProcessInfo, BACKEND_NAME,
};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::fonts;
use crate::i18n::{self, Lang};
use crate::settings::{Action, KeyBindings};
use crate::theme;
use serde::{Deserialize, Serialize};

mod array;
mod by_code;
mod chrome;
mod find_job;
mod freezer;
mod job;
mod memview;
mod pointer_job;
mod prefs;
mod process;
mod scan;
mod scan_job;
mod table;
#[cfg(test)]
mod test_memory;
mod types;
mod watch;
mod watch_job;

use find_job::FindJob;
use job::JobKind;
use scan_job::{GroupDone, GroupJob, JobDone, ScanJob};

/// User-facing scan predicate choices.
#[derive(Clone, Copy, PartialEq)]
enum ScanMode {
    Exact,
    GreaterThan,
    LessThan,
    Between,
    Unknown,
    Changed,
    Unchanged,
    Increased,
    Decreased,
}

impl ScanMode {
    const FIRST: [ScanMode; 5] = [
        ScanMode::Exact,
        ScanMode::GreaterThan,
        ScanMode::LessThan,
        ScanMode::Between,
        ScanMode::Unknown,
    ];
    /// Narrowing modes, relative ones first. `Unknown` is gone (the snapshot is
    /// already taken), so the mode carried over from an unknown first scan falls
    /// back to `NEXT[0]` — which is why `Changed` leads: after "unknown initial
    /// value" the useful next step is always a relative comparison, never a
    /// value you would have typed into the first scan.
    const NEXT: [ScanMode; 8] = [
        ScanMode::Changed,
        ScanMode::Unchanged,
        ScanMode::Increased,
        ScanMode::Decreased,
        ScanMode::Exact,
        ScanMode::GreaterThan,
        ScanMode::LessThan,
        ScanMode::Between,
    ];

    fn label(self, tr: &i18n::Tr) -> &'static str {
        match self {
            ScanMode::Exact => tr.m_exact,
            ScanMode::GreaterThan => tr.m_greater,
            ScanMode::LessThan => tr.m_less,
            ScanMode::Between => tr.m_between,
            ScanMode::Unknown => tr.m_unknown,
            ScanMode::Changed => tr.m_changed,
            ScanMode::Unchanged => tr.m_unchanged,
            ScanMode::Increased => tr.m_increased,
            ScanMode::Decreased => tr.m_decreased,
        }
    }

    fn needs_value(self) -> bool {
        matches!(
            self,
            ScanMode::Exact | ScanMode::GreaterThan | ScanMode::LessThan | ScanMode::Between
        )
    }

    fn needs_two(self) -> bool {
        self == ScanMode::Between
    }
}

/// Theme selection: an Apple skin (follow OS / forced light / forced dark) or a
/// warm skin (light / dark).
#[derive(Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
enum ThemeChoice {
    #[default]
    System,
    Light,
    Dark,
    /// The aliases are the names these two were saved under up to 0.23.0-rc.2.
    /// Without them an old settings file fails to parse *as a whole*, and the
    /// language and shortcuts would reset along with the theme.
    #[serde(alias = "Claude")]
    Warm,
    #[serde(alias = "ClaudeDark")]
    WarmDark,
}

impl ThemeChoice {
    /// Resolve to the concrete (skin, dark) to paint. `sys_dark` is the OS
    /// preference, used only by [`ThemeChoice::System`].
    fn resolve(self, sys_dark: bool) -> (theme::Skin, bool) {
        match self {
            ThemeChoice::System => (theme::Skin::Apple, sys_dark),
            ThemeChoice::Light => (theme::Skin::Apple, false),
            ThemeChoice::Dark => (theme::Skin::Apple, true),
            ThemeChoice::Warm => (theme::Skin::Warm, false),
            ThemeChoice::WarmDark => (theme::Skin::Warm, true),
        }
    }
}

/// The value side of the results filter. Sign filters are the common case (a
/// negative or absurd number is almost always junk rather than the stat you are
/// hunting), so they get their own entries instead of making the user type a
/// range every time.
#[derive(Clone, Copy, PartialEq, Default)]
enum ValueFilter {
    #[default]
    Any,
    Positive,
    Negative,
    Between,
}

/// How the "Find" box interprets its query.
///
/// Text no longer asks which encoding: a game's strings are UTF-16 if it is
/// .NET/Unity and UTF-8 if it is native C++, and the user has no way to know
/// which. Making them pick turned one wrong guess into "this feature is
/// broken" — so Text searches both and each hit says which one matched.
#[derive(Clone, Copy, PartialEq)]
enum FindMode {
    Text,
    Aob,
}

/// One search hit: where it is, how to read it, and a preview of what is there.
struct FindHit {
    addr: u64,
    /// Which encoding matched, for the row's tag. Empty for a byte signature.
    encoding: &'static str,
    /// How to decode this hit's bytes — differs per hit once Text matches both
    /// encodings in the same search.
    style: PreviewStyle,
    preview: String,
}

/// Which scan mode the scan panel is showing — a single value, or a group of
/// several values that must occur close together.
#[derive(Clone, Copy, PartialEq, Default)]
enum ScanTab {
    #[default]
    Value,
    Group,
    /// Byte / text search. A peer of the other two rather than a fold-out under
    /// the value scan: it is a way of *locating* something, used on its own,
    /// and burying it made it look like an accessory to scanning.
    Find,
}

/// The slice of state saved between runs (via eframe's storage).
#[derive(Serialize, Deserialize)]
#[serde(default)]
struct Persisted {
    theme: ThemeChoice,
    lang: Lang,
    keys: KeyBindings,
    skip_read_only: bool,
}

impl Default for Persisted {
    fn default() -> Self {
        Persisted {
            theme: ThemeChoice::default(),
            lang: Lang::default(),
            keys: KeyBindings::default(),
            skip_read_only: true,
        }
    }
}

/// Everything the single-value scan tab owns: what is being scanned for, the
/// candidate set, and how the results are shown.
///
/// Grouped because "is a scan in progress?" was answered differently in
/// different places when these lived loose on `GameGeneApp` — a narrowing pass
/// `take()`s the session, and code that read `session.is_some()` directly saw a
/// gap that meant "no scan yet". One owner, one answer.
struct ScanPanel {
    // Scan controls
    value_type: ValueType,
    mode: ScanMode,
    value_text: String,
    value2_text: String,
    /// A scan was asked for with nothing in the value box, which stays marked
    /// until something is typed there.
    value_missing: bool,
    session: Option<ScanSession>,
    /// A scan running on a background thread, if any. While set, the scan
    /// controls show a progress bar and a cancel button instead.
    job: Option<ScanJob>,
    /// Narrowing passes the drop-fluctuating-values filter still owes, and when
    /// the next one is due. Zero means the filter isn't running.
    settle_left: u8,
    settle_next: Option<Instant>,
    /// Type the results list renders values as, when it should differ from the
    /// type being scanned. `None` follows the scan type.
    ///
    /// These come apart because scanning as Int32 deliberately covers positive
    /// floats — an f32's bit pattern orders the same way as the number, so
    /// Increased/Decreased track it correctly — but the *value* then reads as a
    /// huge integer (2135.0f shows as 1157984256). Rendering as Float turns the
    /// list back into numbers you recognize, without touching the session.
    display_as: Option<ValueType>,
    /// What the results list shows: the filter it was made with, the addresses,
    /// and how many candidates pass. See `shown_results`.
    shown: Option<(ResultFilter, Arc<[u64]>, usize)>,
    // Results filter — a view over the candidates, not a narrowing step.
    addr_min: String,
    addr_max: String,
    filter_value: ValueFilter,
    lo: String,
    hi: String,
}

/// The find tab: the query, its hits, and the hit pinned open for reading.
struct FindPanel {
    // Find (byte / text search)
    query: String,
    mode: FindMode,
    /// Each hit's address plus a snapshot of the bytes there, decoded for
    /// reading. Captured once when the search runs rather than re-read every
    /// frame: a text search can return thousands of hits, and one read per row
    /// per frame would be thousands of syscalls a second for a list that only
    /// ever shows a screenful.
    results: Vec<FindHit>,
    job: Option<FindJob>,
    pinned_text: String,
    /// The hit whose surroundings are pinned open below the list, and the text
    /// read there. Pinned because a hover tooltip vanishes the moment the
    /// pointer moves toward it — unreadable for anything longer than a glance,
    /// and impossible to copy from.
    pinned: Option<u64>,
}

/// The memory viewer window: where it is looking, what is selected, and any
/// edit in progress.
struct HexView {
    // Memory viewer
    show: bool,
    addr_input: String,
    addr: u64,
    sel: Option<u64>,
    write_type: ValueType,
    write_text: String,
    /// Show every interpreted type in the memory viewer, not just the common few.
    more: bool,
    /// Screen rect of the hex grid as drawn last frame, so a wheel event over it
    /// can be routed to address stepping instead of to the scroll area.
    grid_rect: Option<egui::Rect>,
    /// Leftover wheel travel not yet worth a whole row, so a trackpad's fine
    /// scrolling accumulates instead of being rounded away every frame.
    scroll_accum: f32,
    /// The last click landed in this window, so typed digits are meant for it.
    /// Without this a number typed after clicking a button elsewhere went into
    /// the game.
    typing: bool,
    /// High nibble of a byte being typed over the hex grid, if any. A byte is
    /// written only once both digits are in, so a half-typed edit never reaches
    /// the game.
    nibble: Option<u8>,
    /// `(address, byte before the write)` for the last in-grid edit, so a
    /// mistyped byte can be put back. Cheat Engine has no undo here and a wrong
    /// byte in a live game is otherwise unrecoverable; the fill writer already
    /// set the precedent that a write this tool makes can be taken back.
    undo: Option<(u64, u8)>,
}

impl Default for ScanPanel {
    fn default() -> Self {
        ScanPanel {
            // Int32 is where a hunt starts: it also covers positive floats and
            // small 64-bit values (see `display_as`).
            value_type: ValueType::I32,
            mode: ScanMode::Exact,
            value_text: String::new(),
            value2_text: String::new(),
            value_missing: false,
            session: None,
            job: None,
            settle_left: 0,
            settle_next: None,
            display_as: None,
            shown: None,
            addr_min: String::new(),
            addr_max: String::new(),
            filter_value: ValueFilter::default(),
            lo: String::new(),
            hi: String::new(),
        }
    }
}

impl Default for FindPanel {
    fn default() -> Self {
        FindPanel {
            job: None,
            query: String::new(),
            mode: FindMode::Text,
            results: Vec::new(),
            pinned_text: String::new(),
            pinned: None,
        }
    }
}

impl Default for HexView {
    fn default() -> Self {
        HexView {
            show: false,
            addr_input: String::new(),
            addr: 0,
            sel: None,
            write_type: ValueType::I32,
            write_text: String::new(),
            more: false,
            grid_rect: None,
            scroll_accum: 0.0,
            typing: false,
            nibble: None,
            undo: None,
        }
    }
}

/// The process-attachment panel: what is listed, what is filtered, what is
/// attached. The `MemorySource` itself stays on `GameGeneApp` — every panel
/// reads through it, so it is genuinely app-wide rather than this panel's.
#[derive(Default)]
struct Attach {
    processes: Vec<ProcessInfo>,
    filter: String,
    /// Display name of the attached process, pid included.
    name: String,
    /// Raw process name, for defaulting the saved table's file name.
    game: String,
    /// The attached process. Not `selected_pid`, which is only the highlighted
    /// row and moves with a click.
    pid: Option<u32>,
    /// The attached process is a 32-bit one, whose pointers are half as long as
    /// the ones pinning looks for.
    is_32: bool,
    /// The last attempt to attach was refused.
    failed: bool,
    /// The game that was attached until it closed.
    closed: Option<String>,
    /// When the process was last looked after; see `look_after_process`.
    checked: Option<Instant>,
    /// Pid and name of the last process attached to, kept after detaching: it
    /// is what the table's addresses belong to.
    last: Option<(u32, String)>,
    selected_pid: Option<u32>,
    /// Last foreground process that wasn't ourselves — the "detect game" target.
    last_foreground: Option<ProcessInfo>,
}

/// The cheat table and the staging state around adding to it.
#[derive(Default)]
struct Cheats {
    table: CheatTable,
    counter: u32,
    /// Whether the "clear the whole table" confirmation is showing.
    confirm_clear: bool,
    /// An array cell click stages an add here; a confirmation window turns it
    /// into an entry.
    pending_add: Option<(u64, ValueType)>,
    pending_label: String,
    /// What is being typed in the set-value boxes, by entry id, until it is
    /// finished and valid. See `table::value_box`.
    editing: HashMap<u64, String>,
    /// The entry last removed and its place, until it is put back.
    removed: Option<(usize, TableEntry)>,
    /// What the file last saved or loaded holds; see [`GameGeneApp::unsaved`].
    saved: Vec<TableEntry>,
    /// Whether the window was asked to close with something unsaved in it.
    confirm_close: bool,
    /// The user has seen that question and wants the window closed.
    closing: bool,
    /// A loaded table, and the file it came from, waiting for the user to agree
    /// to losing the one on screen.
    pending_load: Option<(CheatTable, String)>,
}

/// The group-scan tab: several values that must sit close together.
struct GroupPanel {
    /// Its own, not the value scan's: changing the type here must not change it
    /// under a value scan that is half way, or the other way round.
    value_type: ValueType,
    query: String,
    span: u64,
    results: Vec<GroupHit>,
    job: Option<GroupJob>,
    /// Whether a first scan has run — locks it until Reset, so an accidental
    /// click cannot wipe narrowed results.
    scanned: bool,
}

impl Default for GroupPanel {
    fn default() -> Self {
        GroupPanel {
            value_type: ValueType::I32,
            query: String::new(),
            // Wide enough to span a typical struct, narrow enough that
            // unrelated values rarely fall inside it.
            span: 512,
            results: Vec::new(),
            job: None,
            scanned: false,
        }
    }
}

/// Pointer-path candidates for one table entry, narrowed across restarts.
///
/// Working material rather than a finding: only one candidate ever becomes an
/// entry's locator, and a list that has not survived a restart is not worth
/// saving to a cheat table.
#[derive(Default)]
struct PointerPanel {
    show: bool,
    /// Which table entry the candidates belong to.
    entry: Option<u64>,
    paths: Vec<Locator>,
    /// How many the first scan produced, so the narrowing is visible.
    initial: usize,
    /// Where the value lives in the *current* run — not where it lived when
    /// the paths were found.
    target_input: String,
    /// The scan in flight, if one is running. Its results replace `paths` when
    /// it finishes; while it runs the window shows a progress bar and cancel.
    job: Option<pointer_job::PointerJob>,
    /// Set when the last shown results came from a cancelled (partial) scan.
    partial: bool,
}

/// Structure dissection and the bulk fill writer that operates on it.
struct DissectPanel {
    show: bool,
    base: u64,
    base_input: String,
    stride: usize,
    stride_input: String,
    rows: usize,
    fields: Vec<Field>,
    fill_field: usize,
    fill_increment: bool,
    fill_value: String,
    fill_step: String,
    fill_count: usize,
    /// Previewed writes, shown before applying.
    fill_plan: Vec<(u64, Vec<u8>)>,
    /// Original bytes from the last applied fill, for undo.
    fill_backup: Vec<(u64, Vec<u8>)>,
}

impl Default for DissectPanel {
    fn default() -> Self {
        DissectPanel {
            show: false,
            base: 0,
            base_input: String::new(),
            stride: 0,
            stride_input: String::new(),
            rows: 16,
            fields: Vec::new(),
            fill_field: 0,
            fill_increment: false,
            fill_value: String::new(),
            fill_step: "1".to_owned(),
            fill_count: 0,
            fill_plan: Vec::new(),
            fill_backup: Vec::new(),
        }
    }
}

pub struct GameGeneApp {
    /// The attached process. App-wide on purpose: every panel reads through it.
    source: Option<Arc<dyn MemorySource>>,
    /// Keeps frozen values written, on its own thread.
    freezer: freezer::Freezer,
    /// Which scan tab is showing.
    scan_tab: ScanTab,

    attach: Attach,
    cheats: Cheats,
    by_code: by_code::ByCode,
    scan: ScanPanel,
    group: GroupPanel,
    find: FindPanel,
    ptr: PointerPanel,
    hex: HexView,
    dissect: DissectPanel,
    watch: watch::WatchPanel,
    types: types::TypesPanel,
    prefs: prefs::PrefsPanel,

    // Chrome and cross-cutting state. These stay flat because they have no
    // single panel: `status` is written from every subsystem, and the theme,
    // language and key bindings apply to the whole window.
    theme: ThemeChoice,
    applied_theme: Option<(theme::Skin, bool)>,
    /// System CJK font bytes, loaded once; reused on every font rebuild.
    cjk_font: Option<Vec<u8>>,
    /// Whether the serif face is installed, to avoid rebuilding fontsevery frame.
    applied_serif: Option<bool>,
    lang: Lang,
    keys: KeyBindings,
    /// First scans leave out what a game cannot change; see `writable_only`.
    skip_read_only: bool,
    show_settings: bool,
    /// Action whose shortcut is being re-bound (waiting for a key press).
    capturing: Option<Action>,
    /// The key pressed for it was one that is also typed.
    capture_refused: bool,
    status: String,
    started: Instant,
}

impl GameGeneApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        // Restore saved theme / language / shortcuts, if any.
        let saved: Persisted = cc
            .storage
            .and_then(|s| eframe::get_value(s, eframe::APP_KEY))
            .unwrap_or_default();
        Self::build(&cc.egui_ctx, saved)
    }

    /// Build against a bare [`egui::Context`], with default settings.
    ///
    /// `CreationContext` only exists inside eframe's startup, so without this
    /// the app cannot be constructed anywhere else — which is why the UI went
    /// untested and its layout probe had to reimplement what it was checking.
    pub fn with_context(ctx: &egui::Context) -> Self {
        Self::build(ctx, Persisted::default())
    }

    fn build(egui_ctx: &egui::Context, saved: Persisted) -> Self {
        // Install fonts up front: default sans + a CJK fallback so Traditional
        // Chinese renders. The serif face is swapped in later if the warm
        // theme is chosen.
        let cjk_font = fonts::load_cjk();
        fonts::apply(egui_ctx, false, &cjk_font);
        GameGeneApp {
            attach: Attach {
                // The list is the one thing here that needs the OS at startup.
                processes: list_processes(),
                ..Attach::default()
            },
            cheats: Cheats::default(),
            by_code: by_code::ByCode::default(),
            scan: ScanPanel::default(),
            group: GroupPanel::default(),
            find: FindPanel::default(),
            ptr: PointerPanel::default(),
            hex: HexView::default(),
            dissect: DissectPanel::default(),
            watch: watch::WatchPanel::default(),
            types: types::TypesPanel::default(),
            prefs: prefs::PrefsPanel::new(pref_store(), eframe::storage_dir(APP_NAME)),
            source: None,
            freezer: freezer::Freezer::default(),
            scan_tab: ScanTab::default(),
            theme: saved.theme,
            applied_theme: None,
            cjk_font,
            applied_serif: Some(false),
            lang: saved.lang,
            keys: saved.keys,
            skip_read_only: saved.skip_read_only,
            show_settings: false,
            capturing: None,
            capture_refused: false,
            status: (saved.lang.strings().msg.ready)(BACKEND_NAME),
            started: Instant::now(),
        }
    }

    fn tr(&self) -> &'static i18n::Tr {
        self.lang.strings()
    }
}

impl eframe::App for GameGeneApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // Resolve and apply the theme only when it actually changes.
        let sys_dark = ctx.style().visuals.dark_mode;
        let resolved = self.theme.resolve(sys_dark);
        if self.applied_theme != Some(resolved) {
            theme::apply(ctx, resolved.0, resolved.1);
            self.applied_theme = Some(resolved);
        }
        // The warm skin uses a serif face; swap fonts only on change.
        let serif = resolved.0 == theme::Skin::Warm;
        if self.applied_serif != Some(serif) {
            fonts::apply(ctx, serif, &self.cjk_font);
            self.applied_serif = Some(serif);
        }

        // Track the foreground game so "Detect game" can lock onto it. Ignore
        // our own window (foreground whenever the user clicks here) and the
        // Windows shell/system UI (explorer, taskbar, alt-tab, etc.), which
        // otherwise clobber the real game as the user switches windows.
        if let Some(fg) = foreground_process() {
            if fg.pid != std::process::id() && fg.pid != 0 && !process::is_shell_process(&fg.name) {
                self.attach.last_foreground = Some(fg);
            }
        }

        // Repaint even when idle, so the values on screen, the clock and the
        // foreground detection stay current.
        ctx.request_repaint_after(Duration::from_millis(REFRESH_INTERVAL_MS));

        self.look_after_process();
        self.tick_by_code();

        // Pick up a finished background scan (installs results or clears on
        // cancel). Kept before drawing so this frame shows the outcome.
        self.poll_scan_job();
        self.poll_group_job();
        self.poll_find_job();
        self.tick_settle_filter();

        self.handle_shortcuts(ctx);

        self.top_bar(ctx);
        self.process_panel(ctx);
        self.table_panel(ctx);
        self.scan_panel(ctx);
        self.hex_window(ctx);
        self.watch_window(ctx);
        self.struct_window(ctx);
        self.types_window(ctx);
        self.prefs_window(ctx);
        self.confirm_add_window(ctx);
        self.confirm_clear_window(ctx);
        self.confirm_load_window(ctx);
        self.confirm_close_window(ctx);
        self.pointer_window(ctx);
        self.settings_window(ctx);

        // Last, so what this frame froze, edited or removed takes effect now.
        self.freezer
            .set(self.source.as_ref(), &self.cheats.table.entries);
    }

    /// Persist theme / language / shortcuts. eframe calls this on exit and
    /// periodically while running.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let persisted = Persisted {
            theme: self.theme,
            lang: self.lang,
            keys: self.keys.clone(),
            skip_read_only: self.skip_read_only,
        };
        eframe::set_value(storage, eframe::APP_KEY, &persisted);
    }
}

// UI sections, split out for readability.

/// Shorten a display string to at most `max` characters, appending an ellipsis
/// when truncated. Used for grid cells where a long value (e.g. a float with
/// many decimals) would otherwise widen the column.
fn short_value(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let head: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{head}…")
}

/// A single-line text input at the standard control height
/// ([`theme::CONTROL_HEIGHT`]). A plain `TextEdit` is shorter than a button,
/// so a control row mixing the two looks vertically ragged; control bars use
/// this so every control in the row shares one height and centreline.
fn control_edit(text: &mut String, width: f32) -> egui::TextEdit<'_> {
    egui::TextEdit::singleline(text)
        .desired_width(width)
        .vertical_align(egui::Align::Center)
        .min_size(egui::vec2(0.0, theme::CONTROL_HEIGHT))
}

/// Add the text box `edit` makes, with `hint` in grey inside it while it is
/// empty.
///
/// The hint is painted here because egui's `hint_text` takes the theme's text
/// colour where a theme sets one, which makes the hint look typed, and sits at
/// the top of a box as tall as a [`control_edit`].
fn hinted(
    ui: &mut egui::Ui,
    text: &mut String,
    hint: &str,
    edit: impl for<'t> FnOnce(&'t mut String) -> egui::TextEdit<'t>,
) -> egui::Response {
    let resp = ui.add(edit(text));
    if text.is_empty() {
        paint_hint(ui, resp.rect, hint, egui::TextStyle::Body);
    }
    resp
}

/// Write `hint` in grey into an empty text box, cut short with "…" where it does
/// not fit. `inner` is the box's response rectangle, which for a `TextEdit` is
/// the text's, inside the margin.
fn paint_hint(ui: &egui::Ui, inner: egui::Rect, hint: &str, style: egui::TextStyle) {
    let color = ui.visuals().weak_text_color();
    let font = style.resolve(ui.style());
    let mut job = egui::text::LayoutJob::simple_singleline(hint.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(inner.width());
    let galley = ui.fonts(|f| f.layout_job(job));
    let at = egui::Align2::LEFT_CENTER
        .anchor_size(inner.left_center(), galley.size())
        .min;
    ui.painter().galley(at, galley, color);
}

/// The box for a value to scan for. It gets a red frame while it is empty after
/// a scan was refused for that (`missing`).
fn value_edit(ui: &mut egui::Ui, text: &mut String, hint: &str, missing: bool) {
    let margin = egui::vec2(4.0, 2.0);
    let inner = hinted(ui, text, hint, |t| control_edit(t, 120.0).margin(margin)).rect;
    if missing && text.trim().is_empty() {
        ui.painter().rect_stroke(
            inner.expand2(margin),
            ui.visuals().widgets.inactive.rounding,
            egui::Stroke::new(1.5_f32, ui.visuals().error_fg_color),
        );
    }
}

/// A label vertically centred to the control height. A bare `ui.label` in a row
/// of taller widgets (inputs, buttons) top-aligns — it shares the row's top,
/// not its centreline — so the text sits noticeably high. Sizing the label to
/// the control height and letting `add_sized` centre it fixes the alignment.
///
/// It is also laid out as one line first: in a row that wraps, a plain label
/// that does not fit is broken in the middle and its second half lands on the
/// widgets before it.
fn bar_label(ui: &mut egui::Ui, text: impl Into<RichText>) -> egui::Response {
    let galley = egui::WidgetText::from(text.into()).into_galley(
        ui,
        Some(egui::TextWrapMode::Extend),
        f32::INFINITY,
        egui::TextStyle::Body,
    );
    let size = [galley.size().x, theme::CONTROL_HEIGHT];
    ui.add_sized(size, egui::Label::new(galley))
}

/// How wide `text` is on one line.
fn text_width(ui: &egui::Ui, text: &str, style: egui::TextStyle) -> f32 {
    let font = style.resolve(ui.style());
    ui.fonts(|f| {
        f.layout_no_wrap(text.to_owned(), font, egui::Color32::WHITE)
            .size()
            .x
    })
}

/// Format a duration as `HH:MM:SS` for the running-time display.
fn fmt_hms(d: Duration) -> String {
    let s = d.as_secs();
    format!("{:02}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
}

/// A pointer path in the form the user recognizes: `module+base -> +o1 -> +o2`.
///
/// The offsets are the whole content of a path — two candidates differing only
/// in their last hop have to be told apart at a glance.
fn describe_locator(loc: &Locator) -> String {
    let path = |module: &str, base: &str, offsets: &[i64]| {
        let hops: String = offsets.iter().map(|o| format!(" -> +{o:#X}")).collect();
        format!("{module}+{base}{hops}")
    };
    match loc {
        Locator::Absolute(a) => format!("{a:#014X}"),
        Locator::ModuleOffset { module, offset } => path(module, &format!("{offset:#X}"), &[]),
        Locator::Pointer {
            module,
            base_offset,
            offsets,
        } => path(module, &format!("{base_offset:#X}"), offsets),
        Locator::Signature {
            module,
            signatures,
            offsets,
            base_offset,
        } => {
            let base = base_offset.map_or("?".into(), |b| format!("{b:#X}"));
            let code = signatures.iter().map(|s| pattern_text(&s.bytes));
            let lines: Vec<String> = [path(module, &base, offsets)]
                .into_iter()
                .chain(code)
                .collect();
            lines.join("\n")
        }
    }
}

/// Parse what was typed into a box, or say what is wrong with it.
fn parse_value(tr: &i18n::Tr, ty: ValueType, text: &str) -> Result<ScanValue, String> {
    ScanValue::parse(ty, text).map_err(|_| not_a_value(tr, ty, text))
}

/// Say that what was typed is not a value of this type.
fn not_a_value(tr: &i18n::Tr, ty: ValueType, text: &str) -> String {
    (tr.msg.not_a_value)(text.trim(), ty.label())
}

/// Why a read or write failed, to go into a message that already says which it
/// was: the system's own words where it gave some.
fn mem_reason(tr: &i18n::Tr, e: &MemError) -> String {
    match e {
        MemError::Read { reason, .. } | MemError::Write { reason, .. } => reason.clone(),
        MemError::Unresolved => tr.msg.no_address.into(),
        MemError::NotAttached => tr.msg.attach_first.into(),
        MemError::Io(e) => e.to_string(),
    }
}

/// Why a scan could not run.
fn scan_reason(tr: &i18n::Tr, e: &ScanError) -> String {
    match e {
        ScanError::NeedsPrevious(_) => tr.msg.need_first_scan.into(),
        ScanError::Parse(_) => tr.bad_value.into(),
        ScanError::WrongType { .. } => tr.type_locked.into(),
    }
}

/// Why a cheat table could not be saved or loaded.
fn table_reason(tr: &i18n::Tr, e: &TableError) -> String {
    match e {
        TableError::Io(e) => e.to_string(),
        TableError::Format(_) => tr.msg.not_a_table.into(),
        TableError::Version { .. } => tr.msg.newer_table.into(),
    }
}

/// Read one typed value from a source, or `None` if unreadable.
fn read_value(src: &dyn MemorySource, addr: u64, ty: ValueType) -> Option<ScanValue> {
    let mut buf = [0u8; 8];
    let n = src.read(addr, &mut buf[..ty.size()]).ok()?;
    if n < ty.size() {
        return None;
    }
    Some(ScanValue::from_le_bytes(ty, &buf))
}

/// Bytes read at a search hit to build its preview, and the character budget
/// that preview gets. Two bytes per character in UTF-16, so the byte figure is
/// the binding one there.
const PREVIEW_BYTES: usize = 192;
const PREVIEW_CHARS: usize = 96;

/// A pinned hit reads a much wider window than a row preview: the point of
/// pinning is to read a structure (a JSON object, a string table) rather than
/// identify it.
const DETAIL_BYTES: usize = 2048;
const DETAIL_CHARS: usize = 1024;

/// Read an address as people write one: in hex, with or without the `0x`.
fn parse_address(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = (text.strip_prefix("0x"))
        .or_else(|| text.strip_prefix("0X"))
        .unwrap_or(text);
    // The parser of the standard library takes a plus sign as well.
    let hex = !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| u64::from_str_radix(digits, 16).ok())?
}

/// Half-width of the address window "narrow the scan to here" sets around a
/// hit. A game's fields sit in the same allocation as the strings that name
/// them, so a few KB either side is where the value almost always is.
const FIND_RANGE_HALF: u64 = 2048;

/// Read up to `want` bytes at `addr` for a preview.
fn read_context(src: &dyn MemorySource, addr: u64, want: usize) -> Vec<u8> {
    let mut buf = vec![0u8; want];
    let got = read_prefix(src, addr, &mut buf);
    buf.truncate(got);
    buf
}

/// Read as much of the slot at `addr` as is readable, up to the widest value
/// type, returning `(bytes read, buffer)`.
///
/// Narrows on failure rather than giving up: near the end of a region an 8-byte
/// read fails outright even though the 4-byte value the user is looking at is
/// perfectly readable.
fn read_slot(src: &dyn MemorySource, addr: u64) -> Option<(usize, [u8; 8])> {
    let mut buf = [0u8; 8];
    for want in [8usize, 4, 2, 1] {
        if matches!(src.read(addr, &mut buf[..want]), Ok(n) if n == want) {
            return Some((want, buf));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::mock::MockMemory;

    const BASE: u64 = 0x10_000;

    /// A pid for the watch tests, which on Windows really try to attach a
    /// debugger to it: this process, because no process can debug itself.
    fn unwatchable() -> Option<u32> {
        Some(std::process::id())
    }

    /// An app with a mock process attached and one finished scan, so the panel
    /// has a candidate set to narrow.
    fn app_with_session(ctx: &egui::Context) -> GameGeneApp {
        let mut app = GameGeneApp::with_context(ctx);
        let mem = MockMemory::new(BASE, 4096);
        app.scan.session =
            Some(ScanSession::first_scan(&mem, ValueType::I32, Compare::Unknown).unwrap());
        app.source = Some(Arc::new(mem));
        app
    }

    /// Settings saved before the warm themes were renamed must still load, with
    /// everything else in them. Goes through eframe's own (de)serializer.
    #[test]
    fn settings_saved_under_the_old_theme_names_still_load() {
        struct Saved(String);
        impl eframe::Storage for Saved {
            fn get_string(&self, _key: &str) -> Option<String> {
                Some(self.0.clone())
            }
            fn set_string(&mut self, _key: &str, value: String) {
                self.0 = value;
            }
            fn flush(&mut self) {}
        }

        for (theme, new, old) in [
            (ThemeChoice::Warm, "theme:Warm,", "theme:Claude,"),
            (
                ThemeChoice::WarmDark,
                "theme:WarmDark,",
                "theme:ClaudeDark,",
            ),
        ] {
            let mut saved = Saved(String::new());
            let settings = Persisted {
                theme,
                lang: Lang::ZhHant,
                ..Persisted::default()
            };
            eframe::set_value(&mut saved, eframe::APP_KEY, &settings);
            assert!(saved.0.contains(new), "{}", saved.0);
            saved.0 = saved.0.replace(new, old);

            let loaded: Persisted = eframe::get_value(&saved, eframe::APP_KEY)
                .expect("an old settings file must not be discarded");
            assert!(loaded.theme == theme && loaded.lang == Lang::ZhHant);

            // One from before a setting existed gets that setting's default.
            let (new, old) = (",skip_read_only:true", "");
            assert!(saved.0.contains(new), "{}", saved.0);
            saved.0 = saved.0.replace(new, old);
            let loaded: Persisted = eframe::get_value(&saved, eframe::APP_KEY).unwrap();
            assert!(loaded.skip_read_only && loaded.theme == theme);
        }
    }

    /// Shipped in 0.18.0: picking a narrowing mode and watching it snap back to
    /// `Exact`. Driven through the real panel — the layout probe reimplements
    /// its geometry, so nothing before this exercised the panel's own state.
    #[test]
    fn a_chosen_narrowing_mode_survives_a_frame() {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        app.scan.mode = ScanMode::Decreased;

        let _ = ctx.run(Default::default(), |ctx| app.scan_panel(ctx));

        assert!(
            app.scan.mode == ScanMode::Decreased,
            "a mode the user picked must not be replaced while a scan is live"
        );
    }

    /// The filtered list is kept between frames, so it has to be made again when
    /// the filter changes and when a scan changes the candidates.
    #[test]
    fn the_results_list_follows_the_filter_and_the_scan() {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        let mem = Arc::new(MockMemory::new(BASE, 4096));
        app.source = Some(mem.clone());
        let window = |from: u64| ResultFilter {
            addr_min: Some(from),
            ..Default::default()
        };

        assert_eq!(app.shown_results(window(BASE)).1, 1024);
        assert_eq!(app.shown_results(window(BASE + 4092)).1, 1);

        mem.poke(BASE + 8, &5i32.to_le_bytes());
        app.scan.mode = ScanMode::Changed;
        app.do_next_scan();
        for _ in 0..500 {
            app.poll_scan_job();
            if app.scan.job.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let (addrs, count) = app.shown_results(window(BASE + 4092));
        assert_eq!((addrs.len(), count), (0, 0));
        assert_eq!(app.shown_results(window(BASE)).0[..], [BASE + 8]);
    }

    /// After an unknown-value scan the carried-over mode is gone from the list,
    /// and the useful fallback is a relative comparison — never `Exact`, which
    /// is a value the user would have typed into the first scan.
    #[test]
    fn an_unknown_scan_falls_back_to_a_relative_mode() {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        app.scan.mode = ScanMode::Unknown;

        let _ = ctx.run(Default::default(), |ctx| app.scan_panel(ctx));

        assert!(
            app.scan.mode == ScanMode::Changed,
            "unknown is not a narrowing mode; the fallback must be relative"
        );
    }

    /// Feed typed characters, the way a keyboard would.
    fn typed(text: &str) -> egui::RawInput {
        egui::RawInput {
            events: vec![egui::Event::Text(text.to_owned())],
            ..Default::default()
        }
    }

    /// Feed a single key press.
    fn pressed(key: egui::Key) -> egui::RawInput {
        egui::RawInput {
            events: vec![egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }],
            ..Default::default()
        }
    }

    /// The memory viewer, open on a mock process, with `BASE` selected.
    fn app_with_viewer(ctx: &egui::Context) -> (GameGeneApp, Arc<MockMemory>) {
        let mem = Arc::new(MockMemory::new(BASE, 4096));
        let mut app = GameGeneApp::with_context(ctx);
        app.source = Some(mem.clone());
        app.hex.show = true;
        app.hex.addr = BASE;
        app.hex.sel = Some(BASE);
        app.hex.typing = true;
        (app, mem)
    }

    fn byte_at(mem: &MockMemory, addr: u64) -> u8 {
        let mut b = [0u8; 1];
        mem.read(addr, &mut b).unwrap();
        b[0]
    }

    /// A byte is written only once both digits are in — a half-typed edit must
    /// never reach the game.
    #[test]
    fn one_hex_digit_writes_nothing() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);

        let _ = ctx.run(typed("4"), |ctx| app.hex_window(ctx));

        assert_eq!(app.hex.nibble, Some(4), "the digit is held, not written");
        assert_eq!(byte_at(&mem, BASE), 0, "memory is untouched");
        assert_eq!(app.hex.sel, Some(BASE), "the cursor has not moved");
    }

    /// Two digits write the byte and step to the next one, so a run can be
    /// typed without the mouse.
    #[test]
    fn two_hex_digits_write_the_byte_and_advance() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);

        let _ = ctx.run(typed("4"), |ctx| app.hex_window(ctx));
        let _ = ctx.run(typed("a"), |ctx| app.hex_window(ctx));

        assert_eq!(byte_at(&mem, BASE), 0x4A);
        assert_eq!(app.hex.nibble, None);
        assert_eq!(app.hex.sel, Some(BASE + 1));
    }

    /// Both digits arriving in one frame must both land — typing fast is not a
    /// reason to drop input.
    #[test]
    fn a_whole_byte_typed_in_one_frame_lands() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);

        let _ = ctx.run(typed("ff"), |ctx| app.hex_window(ctx));

        assert_eq!(byte_at(&mem, BASE), 0xFF);
        assert_eq!(app.hex.sel, Some(BASE + 1));
    }

    /// With the viewer open beside it, a number typed after pressing *Next scan*
    /// was written over the byte selected there.
    #[test]
    fn digits_reach_the_game_only_after_a_click_in_the_viewer() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);
        app.hex.typing = false;
        let mut frame = |events| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1240.0, 800.0),
                )),
                events,
                ..Default::default()
            };
            let _ = ctx.run(input, |ctx| {
                app.scan_panel(ctx);
                app.hex_window(ctx);
            });
            app.hex.grid_rect
        };
        frame(vec![]);
        let grid = frame(vec![]).unwrap();
        let digits = || vec![egui::Event::Text("4a".into())];

        frame(digits());
        assert_eq!(byte_at(&mem, BASE), 0, "nothing was clicked yet");
        // The fourth cell of the first row, then the panel behind the window.
        for (at, written) in [
            (grid.left_top() + egui::vec2(190.0, 8.0), true),
            (grid.right_bottom() + egui::vec2(300.0, 100.0), false),
        ] {
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(vec![egui::Event::PointerMoved(at)]);
            frame(vec![button(true)]);
            frame(vec![button(false)]);
            mem.poke(BASE, &[0; 256]);
            frame(digits());
            let changed = (0..256).any(|i| byte_at(&mem, BASE + i) != 0);
            assert_eq!(changed, written, "clicked at {at:?}");
        }
    }

    #[test]
    fn escape_abandons_a_half_typed_byte() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);

        let _ = ctx.run(typed("4"), |ctx| app.hex_window(ctx));
        let _ = ctx.run(pressed(egui::Key::Escape), |ctx| app.hex_window(ctx));
        // The digit that would have completed the byte now starts a new one.
        let _ = ctx.run(typed("a"), |ctx| app.hex_window(ctx));

        assert_eq!(byte_at(&mem, BASE), 0, "nothing was written");
        assert_eq!(app.hex.nibble, Some(0xA));
    }

    /// Moving away must abandon the pending nibble rather than complete a byte
    /// somewhere the user is no longer looking.
    #[test]
    fn arrowing_away_abandons_a_half_typed_byte() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);

        let _ = ctx.run(typed("4"), |ctx| app.hex_window(ctx));
        let _ = ctx.run(pressed(egui::Key::ArrowRight), |ctx| app.hex_window(ctx));
        let _ = ctx.run(typed("a"), |ctx| app.hex_window(ctx));

        assert_eq!(app.hex.nibble, Some(0xA));
        assert_eq!(byte_at(&mem, BASE), 0);
        assert_eq!(byte_at(&mem, BASE + 1), 0);
    }

    /// The type box sits beside *+ Table*, which took the scan's type instead.
    #[test]
    fn the_viewer_adds_the_type_shown_beside_the_button() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);
        mem.poke(BASE + 8, &30.5f32.to_le_bytes());
        app.open_hex_as(BASE + 8, ValueType::F32);
        app.scan.value_type = ValueType::I32;
        let label = app.tr().add_table;
        let mut frame = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let shapes = ctx.run(input, |ctx| app.hex_window(ctx)).shapes;
            shapes.into_iter().find_map(|s| match s.shape {
                egui::Shape::Text(t) if t.galley.text() == label => Some(t.visual_bounding_rect()),
                _ => None,
            })
        };
        frame(vec![]);
        let pos = frame(vec![]).unwrap().center();
        frame(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        let added = &app.cheats.table.entries[0];
        assert_eq!(added.value_type, ValueType::F32);
        assert_eq!(added.desired, Some(ScanValue::F32(30.5)));
    }

    /// Undo puts back exactly what was overwritten — the reason it exists is
    /// that a mistyped byte in a live game is otherwise unrecoverable.
    #[test]
    fn undo_restores_the_overwritten_byte() {
        let ctx = egui::Context::default();
        let (mut app, mem) = app_with_viewer(&ctx);
        mem.poke(BASE, &[0x11]);

        let _ = ctx.run(typed("ff"), |ctx| app.hex_window(ctx));
        assert_eq!(byte_at(&mem, BASE), 0xFF);

        app.undo_byte();
        assert_eq!(byte_at(&mem, BASE), 0x11);
        assert!(app.hex.undo.is_none(), "undo is single-level");
    }

    /// With nothing scanned the first-scan modes are what is on offer, so a
    /// relative mode left over from a previous hunt has to give way.
    #[test]
    fn without_a_session_a_relative_mode_gives_way() {
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.scan.mode = ScanMode::Decreased;

        let _ = ctx.run(Default::default(), |ctx| app.scan_panel(ctx));

        assert!(app.scan.mode == ScanMode::Exact);
    }

    /// A pointer scan runs on a worker thread: the window opens at once, and
    /// the results install when the sweep finishes. This drives the real panel
    /// across frames — the install-on-complete path is a small state machine,
    /// which is exactly where this crate's bugs have lived.
    #[test]
    fn a_pointer_scan_runs_async_and_installs_its_results() {
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);

        // A module and a one-hop pointer: static BASE+0x10 -> BASE+0x100, and
        // the target is *(that) + 0x20.
        let mem = MockMemory::new(BASE, 0x1000).with_module("game.exe", BASE);
        mem.poke(BASE + 0x10, &(BASE + 0x100).to_le_bytes());
        let target = BASE + 0x120;
        app.source = Some(Arc::new(mem));

        let id = app.cheats.table.add(TableEntry {
            id: 0,
            label: "T".into(),
            value_type: ValueType::I32,
            locator: Locator::Absolute(target),
            desired: None,
            frozen: false,
            notes: String::new(),
        });

        app.pin_entry(id);
        assert!(app.ptr.show, "the window opens immediately");
        assert!(
            app.ptr.job.is_some(),
            "the scan runs on a worker, not inline"
        );

        // Pump frames until the worker finishes and the panel installs results.
        let mut installed = false;
        for _ in 0..200 {
            let _ = ctx.run(Default::default(), |ctx| app.pointer_window(ctx));
            if app.ptr.job.is_none() {
                installed = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert!(installed, "the async scan never completed");
        assert!(!app.ptr.partial, "an uncancelled scan is not partial");
        assert!(
            !app.ptr.paths.is_empty(),
            "the chain should have been found"
        );
        assert!(app
            .ptr
            .paths
            .iter()
            .all(|pth| pth.resolve(app.source.as_deref().unwrap()) == Some(target)));
    }

    /// The watchpoint window opens where it is aimed, and when the watch cannot
    /// run — no backend in this build, or the process refuses a debugger — it
    /// says so rather than sitting blank. It is not compiled out off Windows.
    #[test]
    fn the_watch_window_opens_and_says_why_it_cannot_watch() {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        app.attach.pid = unwatchable();

        app.open_watch_at(BASE);
        assert!(app.watch.show);
        assert_eq!(app.watch.addr_input, format!("{BASE:X}"));

        // First frame: paint the window and start a watch.
        let _ = ctx.run(Default::default(), |ctx| app.watch_window(ctx));
        app.start_watch();
        // Let the worker run to its terminal state and pump it in over a few
        // frames (the unsupported path sends its Done almost immediately).
        for _ in 0..50 {
            let _ = ctx.run(Default::default(), |ctx| app.watch_window(ctx));
            if app.watch.error.is_some() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let reason = if cfg!(all(target_os = "windows", feature = "watchpoints")) {
            "DebugActiveProcess"
        } else {
            "watchpoints"
        };
        assert!(
            app.watch
                .error
                .as_deref()
                .is_some_and(|e| e.contains(reason)),
            "the panel must explain itself, got {:?}",
            app.watch.error
        );
    }

    /// A misaligned request is refused in the panel, where the reason can be
    /// shown, rather than arming a hardware slot that would never fire.
    #[test]
    fn the_watch_panel_refuses_a_misaligned_address() {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        app.attach.pid = unwatchable();
        app.open_watch_at(BASE);
        // A 4-byte watch on a 2-aligned address cannot be armed.
        app.watch.addr_input = format!("{:X}", BASE + 2);
        app.watch.width = watch::WidthChoice::B4;

        app.start_watch();

        assert!(app.watch.job.is_none(), "an unarmable watch must not start");
        assert!(
            app.watch.error.is_some(),
            "the panel must say why it refused"
        );
    }

    /// What the main screen shows at `size` on scan tab `tab`: every piece of
    /// text that is not cut off at the top or bottom, and those of them that
    /// their panel cuts off at the side.
    fn main_screen(size: egui::Vec2, lang: Lang, tab: ScanTab) -> (Vec<String>, Vec<String>) {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        app.lang = lang;
        app.scan_tab = tab;
        // Text and controls are larger with a theme on than egui's own are.
        let (skin, dark) = ThemeChoice::Light.resolve(false);
        theme::apply(&ctx, skin, dark);
        app.attach.processes.clear();
        app.add_to_table(BASE, ValueType::I32);
        app.group.query = "90~110 50".into();
        app.group.scanned = true;
        app.group.results = (0..20)
            .map(|i| GroupHit {
                anchor: 0x7FF6_1234_5678 + 16 * i,
                others: vec![0x7FF6_1234_567C + 16 * i, 0x7FF6_1234_5680 + 16 * i],
            })
            .collect();
        app.find.pinned = Some(BASE);
        app.find.results = (0..20)
            .map(|i| FindHit {
                addr: 0x7FF6_1234_5678 + 16 * i,
                encoding: "UTF-16",
                style: PreviewStyle::Text(TextEncoding::Utf16Le),
                preview: "gold: 2135 · ".repeat(8),
            })
            .collect();
        let screen = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let frame = || {
            ctx.run(screen.clone(), |ctx| {
                app.top_bar(ctx);
                app.process_panel(ctx);
                app.table_panel(ctx);
                app.scan_panel(ctx);
            })
        };
        // Sizes settle over a few frames; only the last one counts.
        let last = std::iter::repeat_with(frame).nth(3).unwrap();
        let (mut shown, mut cut) = (Vec::new(), Vec::new());
        for s in last.shapes {
            if let egui::Shape::Text(t) = &s.shape {
                let text = t.galley.rect.translate(t.pos.to_vec2());
                let clip = s.clip_rect.expand(0.5);
                if !(clip.y_range().contains(text.min.y) && clip.y_range().contains(text.max.y)) {
                    continue;
                }
                if !(clip.x_range().contains(text.min.x) && clip.x_range().contains(text.max.x)) {
                    cut.push(t.galley.text().to_owned());
                }
                shown.push(t.galley.text().to_owned());
            }
        }
        (shown, cut)
    }

    /// The Search button was cut off at the size the window opens with, and Reset
    /// was out of sight altogether in a small one.
    #[test]
    fn every_scan_button_is_in_view_down_to_the_smallest_window() {
        for size in [crate::MIN_WINDOW, crate::DEFAULT_WINDOW] {
            for lang in [Lang::En, Lang::ZhHant, Lang::Ja] {
                let tr = lang.strings();
                for (tab, buttons) in [
                    (ScanTab::Value, vec![tr.next_scan, tr.settle, tr.reset]),
                    (ScanTab::Group, vec![tr.next_scan, tr.reset]),
                    (ScanTab::Find, vec![tr.find_search, tr.find_narrow, "×"]),
                ] {
                    let (shown, cut) = main_screen(size.into(), lang, tab);
                    assert!(cut.is_empty(), "cut off at {size:?}: {cut:?}");
                    for b in buttons {
                        assert!(shown.iter().any(|t| t == b), "no {b} at {size:?}");
                    }
                }
            }
        }
    }

    /// The text and the buttons above them took all the height of a small window:
    /// a group scan, or a search with a hit pinned, found something and showed
    /// nothing.
    #[test]
    fn results_are_in_view_down_to_the_smallest_window() {
        for lang in [Lang::En, Lang::ZhHant, Lang::Ja] {
            for tab in [ScanTab::Group, ScanTab::Find] {
                let (shown, cut) = main_screen(crate::MIN_WINDOW.into(), lang, tab);
                assert!(cut.is_empty(), "cut off: {cut:?}");
                // The pinned hit's own address is in capitals.
                let row = shown.iter().find(|t| t.starts_with("0x7ff6"));
                assert!(row.is_some(), "no result in {shown:?}");
            }
        }
    }

    /// Closing Settings while it waits for a key left it waiting: the shortcuts
    /// were dead, and the next key typed anywhere became one.
    #[test]
    fn closing_settings_stops_waiting_for_a_shortcut_key() {
        let ctx = egui::Context::default();
        let mut app = app_with_session(&ctx);
        let before = app.keys.get(Action::Save).label();
        app.show_settings = true;
        app.capturing = Some(Action::Save);
        let _ = ctx.run(Default::default(), |ctx| app.settings_window(ctx));
        assert!(app.capturing.is_some(), "still open, still waiting");

        app.show_settings = false;
        let _ = ctx.run(Default::default(), |ctx| app.settings_window(ctx));
        let _ = ctx.run(pressed(Key::K), |ctx| app.handle_shortcuts(ctx));
        assert_eq!(app.keys.get(Action::Save).label(), before);
    }

    /// The panel keeps saying so until the next attempt, whatever else the
    /// status bar says in between.
    #[test]
    fn a_refused_attach_is_shown_until_the_next_attempt() {
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.lang = Lang::ZhHant;
        app.attach_to(u32::MAX, "gone.exe".into());
        assert!(app.attach.failed && app.source.is_none());
        assert!(app.status.starts_with("連接失敗"), "{}", app.status);

        app.attached(Arc::new(MockMemory::new(BASE, 64)), 1, "game.exe".into());
        assert!(!app.attach.failed);
    }
}
