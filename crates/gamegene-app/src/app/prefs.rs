//! The PlayerPrefs window: edit the stats a Unity game keeps as text in the
//! registry, which no memory scan can find.
//!
//! The rules live in `gamegene_core::prefs`; this is the panel over them. Its
//! state changes sit on [`PrefsPanel`] and know nothing of egui, so a test can
//! drive them against a mock store.

use super::*;

use gamegene_core::prefs::{self, Pref, PrefStore, PrefValue, PrefsLocation, RawPref};
use gamegene_core::{ModuleInfo, PrefsError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How often the selected value is read again, to show the game changing it.
const POLL: Duration = Duration::from_millis(1000);

/// Longest text the edit box takes. A save slot can be megabytes; laying that
/// out every frame would freeze the window, and nobody edits one by hand.
const MAX_EDIT: usize = 4096;

/// Characters of a value a row shows.
const PREVIEW: usize = 80;

/// One listed value. `preview` is cut once, not per frame: values can be huge.
struct Row {
    pref: Pref,
    preview: String,
    /// What it was at the previous reading, if it has changed since.
    was: Option<String>,
    /// The last reading's value and preview, if following this one value has
    /// moved past them. The next reading compares with these: comparing with
    /// what was followed would call a value that just changed unchanged.
    read: Option<(RawPref, String)>,
}

impl Row {
    fn new(pref: Pref, was: Option<String>) -> Row {
        let preview = preview_of(&pref.value);
        Row {
            pref,
            preview,
            was,
            read: None,
        }
    }
}

fn preview_of(value: &PrefValue) -> String {
    match value {
        PrefValue::Text(s) => {
            // `take` before anything that walks the string to its end.
            let head: String = s.chars().take(PREVIEW + 1).collect();
            short_value(&head, PREVIEW).replace(['\n', '\r'], " ")
        }
        PrefValue::Unknown => "—".into(),
        other => other.display(),
    }
}

/// The PlayerPrefs of one game, as last read.
struct Loaded {
    at: PrefsLocation,
    rows: Vec<Row>,
    /// The value each edited entry had before its first edit here.
    undo: HashMap<Vec<u16>, RawPref>,
    /// What was last written to each entry, to notice the game undoing it.
    wrote: HashMap<Vec<u16>, PrefValue>,
    /// The backup made before the first edit.
    backup: Option<PathBuf>,
}

/// What the line under the editor says about the last action.
#[derive(Debug, Clone, PartialEq)]
enum Note {
    Written,
    Undone,
    /// The game put this back over what was written.
    Reverted(String),
    Failed(Problem),
}

#[derive(Debug, Clone, PartialEq)]
enum Problem {
    Prefs(PrefsError),
    /// No edit is made without a backup, so failing to write one stops it.
    Backup(String),
    /// No `app.info` beside the game: not Unity, or not a build that has one.
    NoAppInfo,
    NotAttached,
}

impl From<PrefsError> for Problem {
    fn from(e: PrefsError) -> Self {
        Problem::Prefs(e)
    }
}

impl Problem {
    fn text(&self, tr: &i18n::Tr) -> String {
        match self {
            Problem::Prefs(PrefsError::Unsupported) => tr.prefs_unsupported.into(),
            Problem::Prefs(PrefsError::NoSuchKey(k)) => format!("{} {k}", tr.prefs_no_key),
            Problem::Prefs(PrefsError::Gone) => tr.prefs_gone.into(),
            Problem::Prefs(PrefsError::BadValue(_)) => tr.bad_value.into(),
            Problem::Prefs(PrefsError::BadLocation(_)) => tr.prefs_bad_location.into(),
            Problem::Prefs(e) => e.to_string(),
            Problem::Backup(why) => format!("{} {why}", tr.prefs_backup_failed),
            Problem::NoAppInfo => tr.prefs_no_info.into(),
            Problem::NotAttached => tr.not_attached.into(),
        }
    }
}

pub(super) struct PrefsPanel {
    pub show: bool,
    store: Arc<dyn PrefStore>,
    /// Where backups go; `None` if the OS offers no place, and then no edits.
    backup_dir: Option<PathBuf>,
    /// The process last attached to, by name.
    game: String,
    company: String,
    product: String,
    loaded: Option<Loaded>,
    /// Whether the attached game's names have been looked up without being
    /// asked. Once per attach: a failure must not repeat every frame.
    looked: bool,
    /// Why the last detect or read failed.
    error: Option<Problem>,
    query: String,
    only_changed: bool,
    /// The rows that pass the filter, rebuilt when what it depends on changes:
    /// matching walks every value, and there can be megabytes of them.
    listed: Vec<usize>,
    listed_for: Option<(String, bool, usize)>,
    generation: usize,
    /// The selected entry, by its exact stored name.
    selected: Option<Vec<u16>>,
    /// Bring the selected entry into view: the editor opens over the end of the
    /// list, where it may have been clicked.
    show_selected: bool,
    input: String,
    note: Option<Note>,
    polled: Instant,
}

impl PrefsPanel {
    pub(super) fn new(store: Arc<dyn PrefStore>, backup_dir: Option<PathBuf>) -> Self {
        PrefsPanel {
            show: false,
            store,
            backup_dir,
            game: String::new(),
            company: String::new(),
            product: String::new(),
            loaded: None,
            looked: false,
            error: None,
            query: String::new(),
            only_changed: false,
            listed: Vec::new(),
            listed_for: None,
            generation: 0,
            selected: None,
            show_selected: false,
            input: String::new(),
            note: None,
            polled: Instant::now(),
        }
    }

    /// A process was attached. If it is another game than before, forget the
    /// old one's values: an edit must not land in a game the user has left.
    ///
    /// Detaching forgets nothing, because editing while the game is closed is
    /// a normal thing to do here.
    pub(super) fn attached_to(&mut self, game: &str) {
        let changed = !self.game.is_empty() && self.game != game;
        self.game = game.to_owned();
        self.looked = false;
        if !changed {
            return;
        }
        self.loaded = None;
        self.selected = None;
        self.note = None;
        self.error = None;
        self.company.clear();
        self.product.clear();
        self.generation += 1;
    }

    /// Read company and product from the game's `app.info`, then its values.
    fn detect(&mut self, modules: &[ModuleInfo]) -> Result<(), Problem> {
        let at = unity_data_dirs(modules)
            .iter()
            .find_map(|dir| std::fs::read_to_string(dir.join("app.info")).ok())
            .and_then(|text| PrefsLocation::from_app_info(&text).ok())
            .ok_or(Problem::NoAppInfo)?;
        self.company = at.company().to_owned();
        self.product = at.product().to_owned();
        self.read()
    }

    /// Whether to look the game up unasked: the window is open on an attached
    /// game and there is nothing in it yet that could be lost.
    fn should_look(&self) -> bool {
        !self.looked
            && self.loaded.is_none()
            && self.company.trim().is_empty()
            && self.product.trim().is_empty()
    }

    /// Whether the two boxes name what is listed, so that reading means reading
    /// it *again* rather than opening something else.
    fn names_what_is_listed(&self) -> bool {
        (self.loaded.as_ref()).is_some_and(|l| {
            l.at.company() == self.company.trim() && l.at.product() == self.product.trim()
        })
    }

    /// Read every value at the location in the two boxes. Reading the same
    /// location again marks what changed since the last time.
    fn read(&mut self) -> Result<(), Problem> {
        let at = PrefsLocation::new(&self.company, &self.product)?;
        let prefs = prefs::load(&*self.store, &at)?;
        self.generation += 1;
        match &mut self.loaded {
            Some(l) if l.at == at => {
                let old: HashMap<&[u16], &Row> =
                    (l.rows.iter().map(|r| (&r.pref.raw.name[..], r))).collect();
                let rows = prefs
                    .into_iter()
                    .map(|p| {
                        let was = match old.get(&p.raw.name[..]) {
                            Some(r) => {
                                let (raw, preview) = match &r.read {
                                    Some((raw, preview)) => (raw, preview),
                                    None => (&r.pref.raw, &r.preview),
                                };
                                (*raw != p.raw).then(|| preview.clone())
                            }
                            None => Some("—".into()),
                        };
                        Row::new(p, was)
                    })
                    .collect();
                l.rows = rows;
            }
            _ => {
                self.selected = None;
                self.note = None;
                self.loaded = Some(Loaded {
                    at,
                    rows: prefs.into_iter().map(|p| Row::new(p, None)).collect(),
                    undo: HashMap::new(),
                    wrote: HashMap::new(),
                    backup: None,
                });
            }
        }
        Ok(())
    }

    /// Rebuild the filtered list if the query, the filter or the rows changed.
    fn refresh_list(&mut self) {
        let key = (self.query.clone(), self.only_changed, self.generation);
        if self.listed_for.as_ref() == Some(&key) {
            return;
        }
        let rows = self.loaded.as_ref().map_or(&[][..], |l| &l.rows);
        self.listed = (0..rows.len())
            .filter(|&i| !self.only_changed || rows[i].was.is_some())
            .filter(|&i| rows[i].pref.matches(&self.query))
            .collect();
        self.listed_for = Some(key);
    }

    fn selected_row(&self) -> Option<&Row> {
        let name = self.selected.as_ref()?;
        let rows = &self.loaded.as_ref()?.rows;
        rows.iter().find(|r| r.pref.raw.name == *name)
    }

    fn select(&mut self, index: usize) {
        let Some(row) = self.loaded.as_ref().and_then(|l| l.rows.get(index)) else {
            return;
        };
        self.selected = Some(row.pref.raw.name.clone());
        self.show_selected = true;
        self.input = if editable(&row.pref.value) {
            row.pref.value.display()
        } else {
            String::new()
        };
        self.note = None;
        self.polled = Instant::now();
    }

    /// Write what is in the edit box over the selected value.
    fn apply(&mut self) -> Result<(), Problem> {
        let Some(row) = self.selected_row() else {
            return Ok(());
        };
        let pref = row.pref.clone();
        let value = pref.value.parse_like(&self.input)?;
        self.back_up()?;
        let Some(l) = self.loaded.as_mut() else {
            return Ok(());
        };
        let before = prefs::overwrite(&*self.store, &l.at, &pref, &value)?;
        let name = pref.raw.name;
        l.undo.entry(name.clone()).or_insert(before);
        l.wrote.insert(name, value);
        self.reread()?;
        self.note = Some(Note::Written);
        Ok(())
    }

    /// Whether there is anything to undo: a value written here, or text in the
    /// box that is not what the game has.
    fn can_undo(&self) -> bool {
        let Some(row) = self.selected_row() else {
            return false;
        };
        let written =
            (self.loaded.as_ref()).is_some_and(|l| l.undo.contains_key(&row.pref.raw.name));
        written || self.input != row.pref.value.display()
    }

    /// Put back what the selected value was before its first edit. If nothing
    /// was written, only the box is behind: put the stored value back in it.
    fn undo(&mut self) -> Result<(), Problem> {
        let stored = self.selected_row().map(|r| r.pref.value.display());
        let (Some(name), Some(l)) = (&self.selected, self.loaded.as_mut()) else {
            return Ok(());
        };
        let Some(original) = l.undo.get(name).cloned().and_then(Pref::decode) else {
            self.input = stored.unwrap_or_default();
            self.note = None;
            return Ok(());
        };
        prefs::overwrite(&*self.store, &l.at, &original, &original.value)?;
        l.undo.remove(name);
        l.wrote.remove(name);
        self.input = original.value.display();
        self.reread()?;
        self.note = Some(Note::Undone);
        Ok(())
    }

    /// Before the first edit of a game's values, save them all as a `.reg`
    /// file. PlayerPrefs can hold the whole save, so losing it is not an
    /// acceptable way to find out an edit was a mistake.
    fn back_up(&mut self) -> Result<(), Problem> {
        let Some(l) = self.loaded.as_mut() else {
            return Ok(());
        };
        if l.backup.is_some() {
            return Ok(());
        }
        let dir = (self.backup_dir.as_deref())
            .ok_or_else(|| Problem::Backup("no application data folder".into()))?;
        let fresh = prefs::load(&*self.store, &l.at)?;
        let bytes = prefs::to_reg_file(&l.at, &fresh);
        let file = write_backup(dir, &l.at, &bytes).map_err(|e| Problem::Backup(e.to_string()))?;
        l.backup = Some(file);
        Ok(())
    }

    /// Read the selected value again.
    fn reread(&mut self) -> Result<(), Problem> {
        self.polled = Instant::now();
        let (Some(name), Some(l)) = (&self.selected, self.loaded.as_mut()) else {
            return Ok(());
        };
        let now = self.store.read(&l.at, name)?.ok_or(PrefsError::Gone)?;
        let Some(row) = l.rows.iter_mut().find(|r| r.pref.raw.name == *name) else {
            return Ok(());
        };
        if row.pref.raw == now {
            return Ok(());
        }
        let read = (row.read.take())
            .unwrap_or_else(|| (row.pref.raw.clone(), std::mem::take(&mut row.preview)));
        if let Some(mut pref) = Pref::decode(now) {
            // The name took the whole list to work out; see `prefs::load`.
            pref.key = std::mem::take(&mut row.pref.key);
            pref.verified = row.pref.verified;
            let changed = read.0 != pref.raw;
            *row = Row::new(pref, changed.then(|| read.1.clone()));
            row.read = changed.then_some(read);
        }
        self.generation += 1;
        Ok(())
    }

    /// Follow the selected value while the window is open, and say so when the
    /// game writes over an edit: that is the answer to "why did nothing
    /// change", and it cannot be seen any other way.
    fn poll(&mut self) {
        if self.selected.is_none() || self.polled.elapsed() < POLL {
            return;
        }
        if let Err(e) = self.reread() {
            self.note = Some(Note::Failed(e));
            return;
        }
        let reverted = (self.selected_row()).and_then(|row| {
            let l = self.loaded.as_ref()?;
            let wrote = l.wrote.get(&row.pref.raw.name)?;
            (*wrote != row.pref.value).then(|| row.preview.clone())
        });
        if let Some(now) = reverted {
            self.note = Some(Note::Reverted(now));
        }
    }
}

/// `<dir>/prefs-backup/<company>-<product>-<unix time>.reg`. Never overwrites.
fn write_backup(dir: &Path, at: &PrefsLocation, bytes: &[u8]) -> std::io::Result<PathBuf> {
    use std::io::Write;
    let dir = dir.join("prefs-backup");
    std::fs::create_dir_all(&dir)?;
    let safe = |s: &str| -> String {
        (s.chars().take(40))
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect()
    };
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let stem = format!("{}-{}-{now}", safe(at.company()), safe(at.product()));
    // Two in one second is possible; losing the first of them is not.
    for n in 0.. {
        let path = match n {
            0 => dir.join(format!("{stem}.reg")),
            n => dir.join(format!("{stem}-{n}.reg")),
        };
        match std::fs::File::create_new(&path) {
            Ok(mut f) => {
                f.write_all(bytes)?;
                f.sync_all()?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 100 => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("the loop returns by its hundredth pass")
}

fn kind_label(tr: &i18n::Tr, value: &PrefValue) -> &'static str {
    match value {
        PrefValue::Int(_) => tr.prefs_int,
        PrefValue::Float(_) => tr.prefs_float,
        PrefValue::Text(_) => tr.prefs_text,
        PrefValue::Unknown => tr.prefs_other,
    }
}

/// What the window asks for this frame, done after the borrow of the panel ends.
enum Act {
    Detect,
    Read,
    Select(usize),
    Apply,
    Undo,
}

impl GameGeneApp {
    pub(super) fn prefs_window(&mut self, ctx: &egui::Context) {
        if !self.prefs.show {
            return;
        }
        let tr = self.tr();
        let mut open = true;
        let mut act = None;
        if self.source.is_some() && self.prefs.should_look() {
            self.prefs.looked = true;
            self.prefs_act(Act::Detect);
        }
        self.prefs.poll();
        self.prefs.refresh_list();
        let panel = &mut self.prefs;

        // Clamped every frame, like the other windows: a size saved by an
        // older version must not spill past the screen.
        let max_size = ctx.screen_rect().shrink(24.0).size() - egui::vec2(16.0, 56.0);
        egui::Window::new(tr.prefs_title)
            .open(&mut open)
            .resizable(true)
            .default_width(680.0)
            .default_height(480.0)
            .min_width(420.0)
            .min_height(320.0)
            .max_width(max_size.x)
            .max_height(max_size.y)
            .show(ctx, |ui| {
                ui.label(RichText::new(tr.prefs_purpose).weak());
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    bar_label(ui, tr.prefs_company);
                    ui.add(control_edit(&mut panel.company, 140.0));
                    bar_label(ui, tr.prefs_product);
                    ui.add(control_edit(&mut panel.product, 160.0));
                    if ui.button(tr.types_detect).clicked() {
                        act = Some(Act::Detect);
                    }
                    // Once they are listed, reading them again is part of finding
                    // what changed, and its button sits there.
                    if !panel.names_what_is_listed() && ui.button(tr.prefs_read).clicked() {
                        act = Some(Act::Read);
                    }
                });
                if let Some(e) = &panel.error {
                    ui.colored_label(ui.visuals().error_fg_color, e.text(tr));
                }
                if panel.loaded.is_none() {
                    ui.add_space(8.0);
                    ui.label(RichText::new(tr.prefs_none_loaded).weak());
                    return;
                }

                ui.horizontal_wrapped(|ui| {
                    bar_label(ui, tr.types_search);
                    hinted(ui, &mut panel.query, tr.prefs_search_hint, |t| {
                        control_edit(t, 200.0)
                    });
                    bar_label(ui, format!("{} {}", panel.listed.len(), tr.matches));
                });
                act = changes_bar(ui, panel, tr).or(act.take());
                ui.separator();

                // The editor is drawn first, at the bottom, so the list gets
                // exactly what is left and neither can push the other out.
                // Its height is given, not taken from its content: content that
                // outgrows its panel stretches the window, which never shrinks
                // back, so each click would leave it bigger.
                let height = match panel.selected {
                    None => 36.0, // one line, saying to select something
                    Some(_) if is_long(&panel.input) => 240.0,
                    Some(_) => 150.0,
                };
                egui::TopBottomPanel::bottom("prefs-editor")
                    .frame(egui::Frame::none())
                    .exact_height(f32::min(height, ui.available_height() * 0.6))
                    .show_separator_line(true)
                    .show_inside(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .id_source("prefs-editor-scroll")
                            .auto_shrink([false, false])
                            .min_scrolled_height(0.0) // else it outgrows one line
                            .show(ui, |ui| {
                                act = editor(ui, panel, tr).or(act.take());
                            });
                    });
                let show = std::mem::take(&mut panel.show_selected);
                act = rows(ui, panel, tr, show).or(act.take());
            });

        if let Some(act) = act {
            self.prefs_act(act);
        }
        if !open {
            self.prefs.show = false;
        }
    }

    fn prefs_act(&mut self, act: Act) {
        match act {
            Act::Detect => {
                let modules = self.source.as_deref().map(|s| s.modules());
                self.prefs.error = match modules {
                    Some(m) => self.prefs.detect(&m).err(),
                    None => Some(Problem::NotAttached),
                };
            }
            Act::Read => self.prefs.error = self.prefs.read().err(),
            Act::Select(i) => self.prefs.select(i),
            Act::Apply => {
                if let Err(e) = self.prefs.apply() {
                    self.prefs.note = Some(Note::Failed(e));
                }
            }
            Act::Undo => {
                if let Err(e) = self.prefs.undo() {
                    self.prefs.note = Some(Note::Failed(e));
                }
            }
        }
    }
}

/// Finding what a move in the game changed: the filter, the button it needs, and
/// what to do with them, tinted as one thing while the filter is on.
fn changes_bar(ui: &mut egui::Ui, panel: &mut PrefsPanel, tr: &i18n::Tr) -> Option<Act> {
    let on = panel.only_changed;
    let selection = ui.visuals().selection.bg_fill;
    let mut act = None;
    egui::Frame::none()
        .fill(if on {
            selection.gamma_multiply(0.25)
        } else {
            egui::Color32::TRANSPARENT
        })
        .rounding(6.0)
        .inner_margin(egui::Margin::symmetric(if on { 6.0 } else { 0.0 }, 3.0))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.checkbox(&mut panel.only_changed, tr.prefs_only_changed)
                    .on_hover_text(tr.prefs_changed_hint);
                let mut again = egui::Button::new(tr.prefs_reread);
                if on {
                    again = again.stroke(ui.visuals().selection.stroke);
                }
                if ui.add(again).clicked() {
                    act = Some(Act::Read);
                }
            });
            // On its own line: beside the button, a long translation wrapped
            // back underneath it.
            if on {
                ui.label(tr.prefs_changed_steps);
            }
        });
    act
}

/// The list: key, type, value. Painted by hand so that a row is one fixed-height
/// click target however long its value is, and only the visible ones cost.
fn rows(ui: &mut egui::Ui, panel: &PrefsPanel, tr: &i18n::Tr, show_selected: bool) -> Option<Act> {
    let all = panel.loaded.as_ref().map_or(&[][..], |l| &l.rows);
    let mut act = None;
    let row_h = ui.spacing().interact_size.y;
    ui.spacing_mut().item_spacing.y = 0.0;
    // A half-scrolled row must stop at the separator, not run through it.
    ui.visuals_mut().clip_rect_margin = 0.0;
    let key_w = (ui.available_width() * 0.42).min(320.0);
    let kind_w = 64.0;

    let columns = |ui: &egui::Ui, rect: egui::Rect, texts: [(&str, _); 3], strong: bool| {
        let body = egui::TextStyle::Body.resolve(ui.style());
        let mono = egui::TextStyle::Monospace.resolve(ui.style());
        let edges = [0.0, key_w, key_w + kind_w, rect.width()];
        for (i, (text, color)) in texts.into_iter().enumerate() {
            let cell = egui::Rect::from_min_max(
                rect.min + egui::vec2(edges[i] + 6.0, 0.0),
                egui::pos2(rect.min.x + edges[i + 1] - 6.0, rect.max.y),
            );
            let font = if i == 2 && !strong { &mono } else { &body };
            ui.painter()
                .with_clip_rect(cell.intersect(ui.clip_rect()))
                .text(
                    cell.left_center(),
                    egui::Align2::LEFT_CENTER,
                    text,
                    font.clone(),
                    color,
                );
        }
    };

    let (head, _) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), row_h),
        egui::Sense::hover(),
    );
    let color = ui.visuals().strong_text_color();
    let titles = [tr.prefs_col_key, tr.types_col_type, tr.types_col_value];
    columns(ui, head, titles.map(|t| (t, color)), true);

    egui::ScrollArea::vertical()
        .id_source("prefs-list")
        .auto_shrink([false, false])
        .show_rows(ui, row_h, panel.listed.len(), |ui, range| {
            let is_selected = |&i: &usize| panel.selected.as_ref() == Some(&all[i].pref.raw.name);
            let at = (show_selected.then(|| panel.listed.iter().position(is_selected))).flatten();
            if let Some(at) = at {
                let top = ui.max_rect().left_top();
                let down = (at as f32 - range.start as f32) * row_h;
                let row =
                    egui::Rect::from_min_size(top + egui::vec2(0.0, down), egui::vec2(1.0, row_h));
                ui.scroll_to_rect(row, None);
            }
            for &i in &panel.listed[range] {
                let row = &all[i];
                let (rect, resp) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), row_h),
                    egui::Sense::click(),
                );
                let picked = panel.selected.as_ref() == Some(&row.pref.raw.name);
                let visuals = ui.visuals();
                if picked {
                    ui.painter()
                        .rect_filled(rect, 4.0, visuals.selection.bg_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 4.0, visuals.faint_bg_color);
                }
                let plain = if picked {
                    visuals.strong_text_color()
                } else {
                    visuals.text_color()
                };
                let value = match &row.was {
                    Some(_) => visuals.warn_fg_color,
                    None => plain,
                };
                let cells = [
                    (row.pref.key.as_str(), plain),
                    (kind_label(tr, &row.pref.value), plain),
                    (row.preview.as_str(), value),
                ];
                columns(ui, rect, cells, false);

                if resp.clicked() && !picked {
                    act = Some(Act::Select(i));
                }
                if let Some(was) = &row.was {
                    resp.on_hover_text(format!("{} {was}", tr.prefs_was));
                } else if !row.pref.verified {
                    resp.on_hover_text(tr.prefs_garbled);
                }
            }
        });
    act
}

fn editable(value: &PrefValue) -> bool {
    match value {
        PrefValue::Unknown => false,
        PrefValue::Text(s) => s.len() <= MAX_EDIT,
        PrefValue::Int(_) | PrefValue::Float(_) => true,
    }
}

/// Whether a text needs the tall edit box.
fn is_long(text: &str) -> bool {
    text.contains('\n') || text.chars().nth(60).is_some()
}

/// The bottom part: the selected value, a box to type a new one, and what came
/// of it.
fn editor(ui: &mut egui::Ui, panel: &mut PrefsPanel, tr: &i18n::Tr) -> Option<Act> {
    let mut act = None;
    ui.add_space(6.0);
    let Some(row) = panel.selected_row() else {
        ui.label(RichText::new(tr.prefs_pick).weak());
        ui.add_space(2.0);
        return None;
    };
    ui.horizontal(|ui| {
        ui.strong(short_value(&row.pref.key, 40));
        ui.label(RichText::new(tr.now_prefix).weak());
        ui.add(egui::Label::new(RichText::new(&row.preview).monospace()).truncate());
    });

    if !editable(&row.pref.value) {
        ui.label(RichText::new(tr.prefs_read_only).weak());
        ui.add_space(2.0);
        return None;
    }
    // Only now: a value that is not editable can be megabytes to copy.
    let value = row.pref.value.clone();

    let can_undo = panel.can_undo();
    let long = is_long(&panel.input);
    if long {
        egui::ScrollArea::vertical()
            .id_source("prefs-text")
            .max_height(96.0)
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut panel.input)
                        .desired_rows(4)
                        .desired_width(f32::INFINITY)
                        .font(egui::TextStyle::Monospace),
                );
            });
    }
    ui.horizontal(|ui| {
        if !long {
            bar_label(ui, tr.prefs_new_value);
            let resp = ui.add(control_edit(&mut panel.input, 220.0));
            if resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                act = Some(Act::Apply);
            }
        }
        if ui.button(tr.prefs_write).clicked() {
            act = Some(Act::Apply);
        }
        ui.add_enabled_ui(can_undo, |ui| {
            if ui.button(tr.fill_undo_btn).clicked() {
                act = Some(Act::Undo);
            }
        });
    });

    if value.stops_being_a_number(&panel.input) {
        ui.colored_label(ui.visuals().warn_fg_color, tr.prefs_not_number);
    }
    match &panel.note {
        Some(Note::Written) => {
            ui.label(tr.prefs_written);
        }
        Some(Note::Undone) => {
            ui.label(tr.prefs_undone);
        }
        Some(Note::Reverted(now)) => {
            let text = format!("{} {now}", tr.prefs_reverted);
            ui.colored_label(ui.visuals().warn_fg_color, text);
        }
        Some(Note::Failed(e)) => {
            ui.colored_label(ui.visuals().error_fg_color, e.text(tr));
        }
        None => {
            ui.label(RichText::new(tr.prefs_tip).weak());
        }
    }
    if let Some(file) = panel.loaded.as_ref().and_then(|l| l.backup.as_ref()) {
        let text = format!("{} {}", tr.prefs_backup, file.display());
        ui.add(egui::Label::new(RichText::new(text).weak().small()).truncate());
    }
    ui.add_space(2.0);
    act
}

/// Where a Unity build keeps its data: `<dir>/<exe stem>_Data`, for each
/// executable among the process's modules. Candidates only; the caller checks
/// which one exists.
pub(super) fn unity_data_dirs(modules: &[ModuleInfo]) -> Vec<PathBuf> {
    (modules.iter())
        .filter_map(|m| {
            let path = Path::new(&m.path);
            let ext = path.extension()?.to_str()?;
            if !ext.eq_ignore_ascii_case("exe") {
                return None;
            }
            let stem = path.file_stem()?.to_str()?;
            Some(path.parent()?.join(format!("{stem}_Data")))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::prefs::MockPrefs;

    fn text(s: &str) -> PrefValue {
        PrefValue::Text(s.into())
    }

    /// A folder of this test's own, removed when it ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("gamegene-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A panel over a mock store holding a few values, already read.
    fn panel(dir: &TempDir) -> (Arc<MockPrefs>, PrefsPanel) {
        let store = Arc::new(MockPrefs::default());
        store.set("gold", text("2135"));
        store.set("hp", text("80"));
        store.set("volume", PrefValue::Float(0.5));
        let mut p = PrefsPanel::new(store.clone(), Some(dir.0.clone()));
        p.company = "Acme".into();
        p.product = "Hero".into();
        p.read().unwrap();
        (store, p)
    }

    fn pick(p: &mut PrefsPanel, key: &str) {
        let rows = &p.loaded.as_ref().unwrap().rows;
        let i = rows.iter().position(|r| r.pref.key == key).unwrap();
        p.select(i);
    }

    fn poll_now(p: &mut PrefsPanel) {
        p.polled = Instant::now() - POLL;
        p.poll();
    }

    fn stored(store: &MockPrefs, p: &PrefsPanel, key: &str) -> PrefValue {
        let at = &p.loaded.as_ref().unwrap().at;
        let all = prefs::load(store, at).unwrap();
        all.into_iter().find(|e| e.key == key).unwrap().value
    }

    #[test]
    fn an_edit_is_backed_up_written_and_undone() {
        let dir = TempDir::new("prefs-edit");
        let (store, mut p) = panel(&dir);
        pick(&mut p, "gold");
        assert_eq!(p.input, "2135");
        p.input = "99999".into();
        p.apply().unwrap();
        assert_eq!(stored(&store, &p, "gold"), text("99999"));
        assert_eq!(p.selected_row().unwrap().preview, "99999");

        // The backup holds the values from before the edit, all of them.
        let file = p.loaded.as_ref().unwrap().backup.clone().unwrap();
        let bytes = std::fs::read(&file).unwrap();
        let has = |s: &str| {
            let units: Vec<u8> = s.encode_utf16().flat_map(u16::to_le_bytes).collect();
            bytes.windows(units.len()).any(|w| w == units)
        };
        assert!(has("32,31,33,35,00") && has("\"hp_h"), "2135, and the rest");

        // A second edit keeps the first backup and the first original.
        p.input = "1".into();
        p.apply().unwrap();
        assert_eq!(p.loaded.as_ref().unwrap().backup, Some(file));
        p.undo().unwrap();
        assert_eq!(stored(&store, &p, "gold"), text("2135"));
        assert_eq!(p.input, "2135");
        assert_eq!(p.note, Some(Note::Undone));
    }

    /// Reported from a real session: with the text in the box deleted and nothing
    /// written, Undo was greyed out and the value could not be got back.
    #[test]
    fn undo_brings_back_text_that_was_only_deleted_from_the_box() {
        let dir = TempDir::new("prefs-box");
        let (store, mut p) = panel(&dir);
        pick(&mut p, "gold");
        assert!(!p.can_undo(), "nothing to undo yet");
        p.input.clear();
        assert!(p.can_undo());
        p.undo().unwrap();
        assert_eq!(p.input, "2135");
        assert!(!p.can_undo());

        // The same after a write was undone, and with an emptied value written.
        for new in ["99999", ""] {
            p.input = new.into();
            p.apply().unwrap();
            p.input.clear();
            p.undo().unwrap();
            assert_eq!((&*p.input, p.can_undo()), ("2135", false));
            assert_eq!(stored(&store, &p, "gold"), text("2135"));
            p.input.clear();
            p.undo().unwrap();
            assert_eq!(p.input, "2135");
        }
    }

    /// The selected value is followed every second, so by the time the list is
    /// read again it is already up to date. It changed all the same.
    #[test]
    fn a_followed_value_still_counts_as_changed() {
        let dir = TempDir::new("prefs-followed");
        let (store, mut p) = panel(&dir);
        pick(&mut p, "gold");
        let was = |p: &PrefsPanel| p.selected_row().unwrap().was.clone();
        for value in ["2100", "2050"] {
            store.set("gold", text(value));
            poll_now(&mut p);
            assert_eq!(was(&p).as_deref(), Some("2135"));
        }
        p.read().unwrap();
        assert_eq!(was(&p).as_deref(), Some("2135"), "since the last reading");
        p.read().unwrap();
        assert_eq!(was(&p), None, "nothing since then");

        store.set("gold", text("1"));
        poll_now(&mut p);
        store.set("gold", text("2050"));
        poll_now(&mut p);
        assert_eq!(was(&p), None, "back to what was read");
    }

    /// Following one value must not lose the name the whole list was needed for.
    #[test]
    fn a_restored_name_survives_the_value_changing() {
        let dir = TempDir::new("prefs-name");
        let (store, mut p) = panel(&dir);
        let garbled = |value: &str| {
            let name = format!("?_h{}", prefs::key_hashes("金錢")[1]);
            RawPref {
                name: name.encode_utf16().collect(),
                kind: prefs::REG_BINARY,
                data: [value.as_bytes(), &[0]].concat(),
            }
        };
        store.set_raw(garbled("50"));
        store.set("keys", text("HP,金錢"));
        p.read().unwrap();
        pick(&mut p, "金錢");
        store.set_raw(garbled("40"));
        poll_now(&mut p);
        let row = p.selected_row().unwrap();
        assert_eq!((&*row.pref.key, &*row.preview), ("金錢", "40"));
        assert!(row.pref.verified);
    }

    /// Opening the window on an attached game is enough; a failure is reported
    /// once, and what the user typed is never replaced.
    #[test]
    fn an_attached_game_is_looked_up_when_the_window_opens() {
        let dir = TempDir::new("prefs-open");
        std::fs::create_dir(dir.0.join("Hero_Data")).unwrap();
        std::fs::write(dir.0.join("Hero_Data/app.info"), "Acme\nHero").unwrap();
        let game = |exe: &str| -> Arc<dyn MemorySource> {
            let path = dir.0.join(exe).display().to_string();
            Arc::new(Game(path))
        };
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        let (_, p) = panel(&dir);
        app.prefs = PrefsPanel::new(p.store.clone(), None);
        app.prefs.show = true;
        let frame = |app: &mut GameGeneApp| {
            let _ = ctx.run(Default::default(), |ctx| app.prefs_window(ctx));
        };
        frame(&mut app);
        assert!(app.prefs.loaded.is_none() && app.prefs.error.is_none());

        app.attached(game("Other.exe"), 1, "Other.exe".into());
        frame(&mut app);
        assert_eq!(app.prefs.error, Some(Problem::NoAppInfo));
        app.prefs.error = None;
        frame(&mut app);
        assert_eq!(app.prefs.error, None, "asked once, not every frame");

        app.attached(game("Hero.exe"), 2, "Hero.exe".into());
        frame(&mut app);
        assert_eq!(app.prefs.company, "Acme");
        assert_eq!(app.prefs.loaded.as_ref().unwrap().rows.len(), 3);
        assert!(app.prefs.names_what_is_listed());

        let mut typed = PrefsPanel::new(p.store.clone(), None);
        typed.product = "Mine".into();
        assert!(!typed.should_look() && !typed.names_what_is_listed());
    }

    /// A process that is nothing but an executable at a path.
    struct Game(String);

    impl MemorySource for Game {
        fn read(&self, _: u64, _: &mut [u8]) -> Result<usize, gamegene_core::MemError> {
            Ok(0)
        }
        fn write(&self, _: u64, _: &[u8]) -> Result<(), gamegene_core::MemError> {
            Ok(())
        }
        fn regions(&self) -> Vec<gamegene_core::MemoryRegion> {
            Vec::new()
        }
        fn modules(&self) -> Vec<ModuleInfo> {
            vec![ModuleInfo {
                name: "game.exe".into(),
                base: 0,
                size: 0,
                path: self.0.clone(),
            }]
        }
    }

    #[test]
    fn nothing_is_written_when_the_backup_cannot_be() {
        let dir = TempDir::new("prefs-nobackup");
        let (store, mut p) = panel(&dir);
        // A file where the backup folder should go.
        std::fs::write(dir.0.join("prefs-backup"), b"in the way").unwrap();
        pick(&mut p, "gold");
        p.input = "99999".into();
        assert!(matches!(p.apply(), Err(Problem::Backup(_))));
        assert_eq!(stored(&store, &p, "gold"), text("2135"));
        p.backup_dir = None;
        assert!(matches!(p.apply(), Err(Problem::Backup(_))));
        assert_eq!(stored(&store, &p, "gold"), text("2135"));
    }

    #[test]
    fn a_value_that_does_not_fit_is_refused_before_anything_happens() {
        let dir = TempDir::new("prefs-bad");
        let (store, mut p) = panel(&dir);
        pick(&mut p, "volume");
        p.input = "loud".into();
        let refused = p.apply();
        assert_eq!(
            refused,
            Err(Problem::Prefs(PrefsError::BadValue("loud".into())))
        );
        assert_eq!(stored(&store, &p, "volume"), PrefValue::Float(0.5));
        assert!(!dir.0.join("prefs-backup").exists());
    }

    #[test]
    fn the_game_writing_over_an_edit_is_reported() {
        let dir = TempDir::new("prefs-revert");
        let (store, mut p) = panel(&dir);
        pick(&mut p, "gold");
        p.input = "99999".into();
        p.apply().unwrap();
        poll_now(&mut p);
        assert_eq!(p.note, Some(Note::Written), "still there");

        store.set("gold", text("2130"));
        poll_now(&mut p);
        assert_eq!(p.note, Some(Note::Reverted("2130".into())));
        assert_eq!(p.input, "99999", "what was typed is not taken away");

        store.clear();
        poll_now(&mut p);
        assert_eq!(p.note, Some(Note::Failed(PrefsError::Gone.into())));
    }

    #[test]
    fn reading_again_marks_only_what_changed() {
        let dir = TempDir::new("prefs-changed");
        let (store, mut p) = panel(&dir);
        store.set("gold", text("2100"));
        store.set("days", text("3"));
        p.read().unwrap();
        p.only_changed = true;
        p.refresh_list();
        let rows = &p.loaded.as_ref().unwrap().rows;
        let changed: Vec<_> = (p.listed.iter())
            .map(|&i| (rows[i].pref.key.as_str(), rows[i].was.as_deref().unwrap()))
            .collect();
        assert_eq!(changed, [("days", "—"), ("gold", "2135")]);

        // Another game's values are not compared with this one's.
        p.product = "Other".into();
        p.read().unwrap();
        p.refresh_list();
        assert!(p.listed.is_empty());
    }

    #[test]
    fn detect_reads_the_names_a_unity_build_ships() {
        let dir = TempDir::new("prefs-detect");
        let (_, mut p) = panel(&dir);
        let exe = ModuleInfo {
            name: "Hero.exe".into(),
            base: 0,
            size: 0,
            path: dir.0.join("Hero.exe").display().to_string(),
        };
        let modules = [exe];
        assert_eq!(p.detect(&modules), Err(Problem::NoAppInfo));
        std::fs::create_dir(dir.0.join("Hero_Data")).unwrap();
        std::fs::write(dir.0.join("Hero_Data/app.info"), "Yoü\nHero: II").unwrap();
        p.detect(&modules).unwrap();
        assert_eq!((&*p.company, &*p.product), ("Yoü", "Hero: II"));
    }

    #[test]
    fn attaching_to_another_game_forgets_the_last_one() {
        let dir = TempDir::new("prefs-switch");
        let (_, mut p) = panel(&dir);
        p.attached_to("Hero.exe");
        assert!(p.loaded.is_some(), "names typed before attaching are kept");
        p.attached_to("Hero.exe");
        assert!(p.loaded.is_some(), "the same game, restarted");
        p.attached_to("Villain.exe");
        assert!(p.loaded.is_none() && p.company.is_empty());
    }

    /// Drive the real window at several sizes: the list and the editor must both
    /// stay inside it, and selecting and writing must work through it.
    #[test]
    fn the_window_lists_selects_and_writes() {
        let dir = TempDir::new("prefs-window");
        let (store, p) = panel(&dir);
        // One value far longer than any window, as a save slot is.
        store.set("slot", text(&"x".repeat(200_000)));
        store.set("note", text(&"a line\n".repeat(30)));
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.prefs = p;
        app.prefs.show = true;
        app.prefs.read().unwrap();
        pick(&mut app.prefs, "slot");

        let frames = |app: &mut GameGeneApp, screen| {
            for _ in 0..4 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let _ = ctx.run(input, |ctx| app.prefs_window(ctx));
            }
            let id = egui::Id::new(app.tr().prefs_title);
            let area = ctx.memory(|m| m.area_rect(id)).expect("the window is open");
            assert!(screen.contains_rect(area), "{area:?} in {screen:?}");
            area.size()
        };
        for (w, h) in [(1280.0, 800.0), (780.0, 520.0)] {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
            app.prefs.selected = None;
            let first = frames(&mut app, screen);
            // Selecting makes the editor taller. If that pushed the window out,
            // every click would leave it bigger, up to the whole screen.
            for key in ["slot", "gold", "note", "gold"] {
                pick(&mut app.prefs, key);
                assert_eq!(frames(&mut app, screen), first, "{key} at {w}x{h}");
                app.prefs.note = Some(Note::Failed(Problem::Backup("why ".repeat(60))));
                assert_eq!(frames(&mut app, screen), first, "{key} failed at {w}x{h}");
            }
        }

        pick(&mut app.prefs, "gold");
        app.prefs.input = "7".into();
        app.prefs.apply().unwrap();
        let _ = ctx.run(Default::default(), |ctx| app.prefs_window(ctx));
        assert_eq!(stored(&store, &app.prefs, "gold"), text("7"));
    }

    /// With nothing selected the editor took 150 points to say so, and left two
    /// rows of the list in the smallest window.
    #[test]
    fn the_list_has_the_room_until_something_is_selected() {
        let dir = TempDir::new("prefs-room");
        let (store, p) = panel(&dir);
        for i in 0..60 {
            store.set(&format!("key{i:02}"), text("1"));
        }
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.prefs = p;
        app.prefs.show = true;
        app.prefs.read().unwrap();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, crate::MIN_WINDOW.into());
        // The names that can be read, after `frames` of them.
        let names = |app: &mut GameGeneApp| {
            let mut shapes = Vec::new();
            for _ in 0..30 {
                let input = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                shapes = ctx.run(input, |ctx| app.prefs_window(ctx)).shapes;
            }
            let name = |s: &egui::epaint::ClippedShape| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with("key") => {
                    let line = t.visual_bounding_rect();
                    let whole = s.clip_rect.y_range().contains(line.top())
                        && s.clip_rect.y_range().contains(line.bottom());
                    whole.then(|| t.galley.text().to_owned())
                }
                _ => None,
            };
            shapes.iter().filter_map(name).collect::<Vec<_>>()
        };
        let before = names(&mut app);
        assert!(before.len() >= 5, "{before:?}");

        // The editor opens where this one was.
        let last = before.last().unwrap();
        pick(&mut app.prefs, last);
        let after = names(&mut app);
        assert!(after.len() < before.len());
        assert!(after.contains(last), "{last} is not in {after:?}");
    }
}
