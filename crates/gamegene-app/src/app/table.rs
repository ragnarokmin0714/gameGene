//! The cheat table panel: entries, freeze/apply, pinning, save/load.

use super::*;

impl GameGeneApp {
    pub(super) fn add_to_table(&mut self, address: u64, value_type: ValueType) {
        self.cheats.counter += 1;
        let label = format!("Value {}", self.cheats.counter);
        self.add_to_table_labeled(address, value_type, label);
    }

    /// Add an entry under a specific label (used by the array-cell confirmation).
    pub(super) fn add_to_table_labeled(
        &mut self,
        address: u64,
        value_type: ValueType,
        label: String,
    ) {
        let desired = self
            .source
            .as_deref()
            .and_then(|s| read_value(s, address, value_type));
        let label = if label.trim().is_empty() {
            self.cheats.counter += 1;
            format!("Value {}", self.cheats.counter)
        } else {
            label
        };
        self.cheats.table.add(TableEntry {
            id: 0,
            label,
            value_type,
            locator: Locator::Absolute(address),
            desired,
            frozen: false,
            notes: String::new(),
        });
        self.status = (self.tr().msg.added)(address);
    }

    /// The array cell-add confirmation. Shown when a cell was clicked; lets the
    /// user name the entry (or cancel) before it lands in the table.
    pub(super) fn confirm_add_window(&mut self, ctx: &egui::Context) {
        let Some((addr, ty)) = self.cheats.pending_add else {
            return;
        };
        let tr = self.tr();
        let value = self
            .source
            .as_deref()
            .and_then(|s| read_value(s, addr, ty))
            .map(|v| v.display())
            .unwrap_or_else(|| "—".into());

        let mut open = true;
        let mut do_add = false;
        let mut cancel = false;
        egui::Window::new(tr.add_confirm_title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.monospace(format!("{addr:#014X}  {}  = {value}", ty.label()));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    bar_label(ui, tr.add_confirm_label);
                    let resp = ui.add(control_edit(&mut self.cheats.pending_label, 180.0));
                    // Enter in the name field confirms.
                    if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        do_add = true;
                    }
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button(tr.add_confirm_ok).clicked() {
                        do_add = true;
                    }
                    if ui.button(tr.cancel_scan).clicked() {
                        cancel = true;
                    }
                });
            });

        if do_add {
            let label = self.cheats.pending_label.clone();
            self.add_to_table_labeled(addr, ty, label);
            self.cheats.pending_add = None;
        } else if cancel || !open {
            self.cheats.pending_add = None;
        }
    }

    /// Confirmation for clearing the whole cheat table.
    pub(super) fn confirm_clear_window(&mut self, ctx: &egui::Context) {
        if !self.cheats.confirm_clear {
            return;
        }
        let tr = self.tr();
        let count = self.cheats.table.entries.len();
        let mut open = true;
        let mut do_clear = false;
        egui::Window::new(tr.clear_all)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(format!("{}{count}", tr.clear_all_confirm));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.button(tr.clear_all).clicked() {
                        do_clear = true;
                    }
                    if ui.button(tr.cancel_scan).clicked() {
                        self.cheats.confirm_clear = false;
                    }
                });
            });

        if do_clear {
            self.cheats.table.clear();
            self.cheats.removed = None;
            self.cheats.confirm_clear = false;
            self.status = (tr.msg.cleared)(count);
        } else if !open {
            self.cheats.confirm_clear = false;
        }
    }

    /// Confirmation for loading a table over the one on screen.
    pub(super) fn confirm_load_window(&mut self, ctx: &egui::Context) {
        let Some((_, from)) = &self.cheats.pending_load else {
            return;
        };
        let tr = self.tr();
        let mut open = true;
        let mut replace = false;
        let mut cancel = false;
        egui::Window::new(tr.load_replace)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(RichText::new(from).weak());
                ui.label(format!(
                    "{}{}",
                    tr.load_confirm,
                    self.cheats.table.entries.len()
                ));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    replace = ui.button(tr.load_replace).clicked();
                    cancel = ui.button(tr.cancel_scan).clicked();
                });
            });

        if replace {
            if let Some((table, from)) = self.cheats.pending_load.take() {
                self.install_table(table, &from);
            }
        } else if cancel || !open {
            self.cheats.pending_load = None;
        }
    }

    fn put_back_entry(&mut self) {
        if let Some((at, mut entry)) = self.cheats.removed.take() {
            // Its address may belong to another process by now.
            entry.frozen = false;
            self.cheats.table.put_back(at, entry);
        }
    }

    /// Whether closing now would lose something from the table.
    fn unsaved(&self) -> bool {
        let entries = &self.cheats.table.entries;
        !entries.is_empty() && kept(entries) != self.cheats.saved
    }

    /// Ask before the window closes over a table that is in no file.
    pub(super) fn confirm_close_window(&mut self, ctx: &egui::Context) {
        let asked = ctx.input(|i| i.viewport().close_requested());
        if asked && !self.cheats.closing && self.unsaved() {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.cheats.confirm_close = true;
        }
        if !self.cheats.confirm_close {
            return;
        }
        let tr = self.tr();
        let mut open = true;
        let (mut save, mut discard, mut cancel) = (false, false, false);
        egui::Window::new(tr.close_title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .open(&mut open)
            .show(ctx, |ui| {
                let count = self.cheats.table.entries.len();
                ui.label(format!("{}{count}", tr.close_confirm));
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    save = ui.button(tr.close_save).clicked();
                    discard = ui.button(tr.close_discard).clicked();
                    cancel = ui.button(tr.cancel_scan).clicked();
                });
            });

        if save {
            // No file chosen, or not written: the question stays.
            self.save_table();
        }
        if discard || (save && !self.unsaved()) {
            self.cheats.closing = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else if cancel || !open {
            self.cheats.confirm_close = false;
        }
    }

    pub(super) fn table_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("table")
            .resizable(true)
            .default_width(340.0)
            .show(ctx, |ui| {
                let tr = self.tr();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.strong(tr.cheat_table);
                    if ui.small_button(tr.save).clicked() {
                        self.save_table();
                    }
                    if ui.small_button(tr.load).clicked() {
                        self.load_table();
                    }
                    // Wiping a table full of hard-won addresses is not undoable,
                    // so it asks first — and only offers itself when there is
                    // something to clear.
                    ui.add_enabled_ui(!self.cheats.table.entries.is_empty(), |ui| {
                        if ui
                            .small_button(tr.clear_all)
                            .on_hover_text(tr.clear_all_hint)
                            .clicked()
                        {
                            self.cheats.confirm_clear = true;
                        }
                    });
                });
                ui.label(RichText::new(tr.table_subtitle).weak());
                // One stray click on "×" is all it takes to remove an entry.
                if let Some((_, entry)) = &self.cheats.removed {
                    let label = (tr.msg.put_back)(&short_value(&entry.label, 24));
                    if ui.small_button(label).clicked() {
                        self.put_back_entry();
                    }
                }
                ui.separator();

                let src = self.source.as_deref();
                let mut remove_id = None;
                let mut apply_id = None;
                let mut ask = None;
                let mut goto_addr = None;
                let mut watch_addr = None;

                egui::ScrollArea::vertical().show(ui, |ui| {
                    for entry in &mut self.cheats.table.entries {
                        ui.group(|ui| {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(&mut entry.label)
                                        .desired_width(120.0),
                                );
                                ui.checkbox(&mut entry.frozen, tr.freeze);
                                if ui.small_button("×").clicked() {
                                    remove_id = Some(entry.id);
                                }
                            });
                            // Show the entry's current address so it can be told
                            // apart from others, and jump the memory viewer there.
                            ui.horizontal(|ui| {
                                let addr = match &entry.locator {
                                    Locator::Absolute(a) => Some(*a),
                                    _ => src.and_then(|s| entry.locator.resolve(s)),
                                };
                                if let Some(a) = addr {
                                    ui.monospace(
                                        RichText::new(format!("{a:#014X}"))
                                            .color(egui::Color32::from_rgb(0, 122, 255)),
                                    );
                                    if ui
                                        .small_button(tr.mem_view)
                                        .on_hover_text(tr.entry_goto_hint)
                                        .clicked()
                                    {
                                        goto_addr = Some(a);
                                    }
                                    // Find what writes this address: the fast
                                    // path from a wandering heap value to the
                                    // instruction and, from there, a pointer
                                    // path that survives a restart.
                                    if ui
                                        .small_button(tr.watch_open)
                                        .on_hover_text(tr.watch_purpose)
                                        .clicked()
                                    {
                                        watch_addr = Some(a);
                                    }
                                } else {
                                    ui.label(RichText::new("—").weak());
                                }
                            });
                            let row =
                                by_code::locator_row(ui, tr, entry, &self.by_code, &self.attach);
                            if let Some(asked) = row {
                                ask = Some((entry.id, asked));
                            }
                            ui.horizontal(|ui| {
                                let current = src
                                    .and_then(|s| entry.read_current(s))
                                    .map(|v| v.display())
                                    .unwrap_or_else(|| "—".into());
                                // Fixed-width cell so a live value changing
                                // length (a fluctuating float) does not reflow
                                // the row and shake the panel; full value on
                                // hover, like the memory-viewer inspector.
                                ui.allocate_ui_with_layout(
                                    egui::vec2(130.0, ui.spacing().interact_size.y),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(format!(
                                                    "{}{current}",
                                                    tr.now_prefix
                                                ))
                                                .weak(),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&current);
                                    },
                                );
                                ui.label("->");
                                value_box(ui, entry, &mut self.cheats.editing, tr.set_hint);
                                if ui.small_button(tr.apply).clicked() {
                                    apply_id = Some(entry.id);
                                }
                            });
                            // A note on the entry — what it is, how it was
                            // found — so a saved table is self-documenting when
                            // it is reopened weeks later. Full width, multi-line
                            // capable, and persisted with the entry (the field
                            // was already serialized; this is only the editor).
                            let notes = egui::TextEdit::multiline(&mut entry.notes)
                                .desired_rows(1)
                                .desired_width(f32::INFINITY)
                                .font(egui::TextStyle::Small);
                            let inner = ui.add(notes).rect;
                            if entry.notes.is_empty() {
                                paint_hint(ui, inner, tr.notes_hint, egui::TextStyle::Small);
                            }
                        });
                    }
                });

                if let Some(a) = goto_addr {
                    self.hex.show = true;
                    self.hex.addr = a & !0xF;
                    self.hex.sel = Some(a);
                    self.hex.addr_input = format!("{a:X}");
                }
                if let Some(a) = watch_addr {
                    self.open_watch_at(a);
                }
                if let Some(id) = remove_id {
                    self.cheats.removed = self.cheats.table.remove(id);
                    self.cheats.editing.remove(&id);
                }
                if let Some(id) = apply_id {
                    if self.cheats.editing.contains_key(&id) {
                        // Applying now would write the value from before the edit.
                        self.status = tr.bad_value.into();
                    } else if let (Some(src), Some(entry)) =
                        (self.source.as_deref(), self.cheats.table.get_mut(id))
                    {
                        match entry.apply_desired(src) {
                            Ok(()) => self.status = (tr.msg.applied)(&entry.label),
                            Err(e) => self.status = (tr.msg.write_failed)(&mem_reason(tr, &e)),
                        }
                    }
                }
                if let Some((id, ask)) = ask {
                    self.answer_locator_row(id, ask);
                }
            });
    }

    /// Run a pointer scan for a table entry's current address and open the
    /// candidates for narrowing.
    ///
    /// It used to take the first path found and pin it silently. One scan
    /// cannot tell a stable path from a coincidence — both resolve correctly in
    /// the run they were found in — so "pinned" promised something it had no
    /// evidence for. The candidates now go to a window where restarts can
    /// eliminate the lucky ones.
    pub(super) fn pin_entry(&mut self, id: u64) {
        let Some(src) = self.source.as_deref() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        let Some(entry) = self.cheats.table.get_mut(id) else {
            return;
        };
        let Some(addr) = entry.locator.resolve(src) else {
            self.status = self.tr().msg.no_address.into();
            return;
        };
        // The sweep is seconds on a large game, so it runs on a worker thread
        // (see PointerJob); the window opens immediately with a progress bar,
        // and `poll_pointer_job` installs the results when it finishes.
        let Some(source) = self.source.clone() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        self.status = (self.tr().msg.ptr_scanning)(addr);
        self.ptr.paths.clear();
        self.ptr.initial = 0;
        self.ptr.partial = false;
        self.ptr.entry = Some(id);
        self.ptr.target_input = format!("{addr:X}");
        self.ptr.show = true;
        self.ptr.job = Some(pointer_job::PointerJob::to(source, addr));
    }

    /// Collect a finished pointer scan (if any) and install its results. Called
    /// once per frame from the window.
    fn poll_pointer_job(&mut self, ctx: &egui::Context) {
        // A running scan needs the UI to keep painting so the bar advances even
        // without mouse movement.
        if self.ptr.job.is_some() {
            ctx.request_repaint();
        }
        let Some(job) = &mut self.ptr.job else { return };
        let Some(done) = job.poll() else { return };
        self.ptr.job = None;

        let msg = &self.tr().msg;
        let Ok(done) = done else {
            self.status = msg.job_crashed.into();
            return;
        };
        self.ptr.partial = done.cancelled;
        self.ptr.initial = done.paths.len();
        self.ptr.paths = done.paths;
        self.status = match (self.ptr.paths.len(), done.cancelled) {
            (0, true) => msg.ptr_cancelled.into(),
            (0, false) => msg.ptr_none.into(),
            (n, true) => (msg.ptr_partial)(n),
            (n, false) => (msg.ptr_found)(n),
        };
        if done.truncated {
            self.status += &format!(" — {}", msg.ptr_limit);
        }
    }

    /// The pointer-path window: candidates for one entry, a revalidation pass
    /// to run after each restart, and adoption of a survivor as the locator.
    pub(super) fn pointer_window(&mut self, ctx: &egui::Context) {
        if !self.ptr.show {
            return;
        }
        self.poll_pointer_job(ctx);
        let tr = self.tr();
        let mut open = true;
        let mut do_revalidate = false;
        let mut adopt = None;
        let mut cancel = false;
        let scanning = self.ptr.job.is_some();
        egui::Window::new(tr.ptr_title)
            .open(&mut open)
            .resizable(true)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(RichText::new(tr.ptr_hint).weak());

                if scanning {
                    // The scan owns the window while it runs: a determinate bar
                    // over the swept fraction, and a cancel that yields the
                    // partial-but-valid results found so far.
                    let frac = self.ptr.job.as_ref().and_then(|j| j.fraction());
                    let mut bar = egui::ProgressBar::new(frac.unwrap_or(0.0)).show_percentage();
                    if frac.is_none() {
                        bar = bar.animate(true);
                    }
                    ui.add(bar);
                    let cancelling = self.ptr.job.as_ref().is_some_and(|j| j.is_cancelling());
                    ui.add_enabled_ui(!cancelling, |ui| {
                        if ui.button(tr.cancel_scan).clicked() {
                            cancel = true;
                        }
                    });
                    ui.label(RichText::new(tr.scanning).weak());
                    if let Some(job) = &mut self.ptr.job {
                        if cancel {
                            job.request_cancel();
                        }
                    }
                    // Nothing else is meaningful mid-scan; end the window body.
                    return;
                }

                if self.ptr.partial {
                    ui.label(
                        RichText::new(tr.ptr_partial)
                            .weak()
                            .color(ui.visuals().warn_fg_color),
                    );
                }
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!(
                        "{} / {}",
                        self.ptr.paths.len(),
                        self.ptr.initial
                    )));
                    bar_label(ui, tr.ptr_target);
                    ui.label("0x");
                    ui.add(control_edit(&mut self.ptr.target_input, 130.0));
                    if ui
                        .button(tr.ptr_revalidate)
                        .on_hover_text(tr.ptr_revalidate_hint)
                        .clicked()
                    {
                        do_revalidate = true;
                    }
                });
                ui.separator();
                let src = self.source.as_deref();
                egui::ScrollArea::vertical()
                    .max_height(260.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        egui::Grid::new("ptr_grid")
                            .num_columns(3)
                            .striped(true)
                            .show(ui, |ui| {
                                for (i, path) in self.ptr.paths.iter().enumerate() {
                                    ui.monospace(describe_locator(path));
                                    // Resolving live is the only honest column:
                                    // a path that cannot resolve right now is
                                    // already known to be worthless.
                                    let now = src
                                        .and_then(|s| path.resolve(s))
                                        .map(|a| format!("{a:#014X}"))
                                        .unwrap_or_else(|| "—".into());
                                    ui.monospace(now);
                                    if ui.small_button(tr.ptr_adopt).clicked() {
                                        adopt = Some(i);
                                    }
                                    ui.end_row();
                                }
                            });
                    });
            });

        if do_revalidate {
            self.revalidate_paths();
        }
        if let Some(i) = adopt {
            self.adopt_path(i);
        }
        if !open {
            self.ptr.show = false;
        }
    }

    /// Drop the candidates that no longer reach the value's current address.
    fn revalidate_paths(&mut self) {
        let Some(src) = self.source.as_deref() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        let text = self
            .ptr
            .target_input
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        let Ok(target) = u64::from_str_radix(text, 16) else {
            self.status = self.tr().msg.ptr_need_address.into();
            return;
        };
        let before = self.ptr.paths.len();
        self.ptr.paths = revalidate(src, &self.ptr.paths, target);
        let msg = &self.tr().msg;
        self.status = match self.ptr.paths.len() {
            // Better to say so than to leave a path that has been disproved.
            0 => (msg.ptr_none_left)(before, target),
            left => (msg.ptr_left)(left, before, target),
        };
    }

    /// Make candidate `i` the entry's locator, so it survives restarts.
    fn adopt_path(&mut self, i: usize) {
        let Some(id) = self.ptr.entry else { return };
        let Some(path) = self.ptr.paths.get(i).cloned() else {
            return;
        };
        let tr = self.tr();
        if let Some(entry) = self.cheats.table.get_mut(id) {
            entry.locator = path;
            self.by_code.repinned(id);
            self.status = (tr.msg.pinned)(&entry.label);
        }
        self.ptr.show = false;
    }

    pub(super) fn save_table(&mut self) {
        // Default the file name to the attached game (e.g. "eldenring"),
        // so a table lands next to the game it belongs to; fall back to
        // the app name when nothing is attached. The .ggtable extension
        // already reads as "table", so no redundant suffix is added.
        let stem = gamegene_core::table_file_stem(&self.attach.game)
            .unwrap_or_else(|| APP_NAME.to_owned());
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "GameGene table",
                &[gamegene_core::constants::TABLE_FILE_EXT],
            )
            .set_file_name(format!(
                "{stem}.{}",
                gamegene_core::constants::TABLE_FILE_EXT
            ))
            .save_file()
        {
            self.save_table_to(&path);
        }
    }

    fn save_table_to(&mut self, path: &std::path::Path) {
        // Stamp the current app version so the file records who wrote it,
        // even if this table was loaded from an older build.
        self.cheats.table.app_version = env!("CARGO_PKG_VERSION").to_owned();
        let tr = self.tr();
        self.status = match self.cheats.table.save(path) {
            Ok(()) => {
                self.cheats.saved = kept(&self.cheats.table.entries);
                (tr.msg.saved)(&path.display().to_string())
            }
            Err(e) => (tr.msg.save_failed)(&table_reason(tr, &e)),
        };
    }

    pub(super) fn load_table(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter(
                "GameGene table",
                &[gamegene_core::constants::TABLE_FILE_EXT],
            )
            .pick_file()
        {
            match CheatTable::load(&path) {
                Ok(t) => self.offer_table(t, path.display().to_string()),
                Err(e) => {
                    let tr = self.tr();
                    self.status = (tr.msg.load_failed)(&table_reason(tr, &e));
                }
            }
        }
    }

    /// Take a loaded table, unless that would lose the one on screen: then ask.
    pub(super) fn offer_table(&mut self, table: CheatTable, from: String) {
        if self.cheats.table.entries.is_empty() {
            self.install_table(table, &from);
        } else {
            self.cheats.pending_load = Some((table, from));
        }
    }

    /// Put a loaded table on screen, with every freeze switched off.
    ///
    /// Opening a file must not write to the game: its raw addresses are from
    /// another run, and the file may not even be the user's own.
    fn install_table(&mut self, mut table: CheatTable, from: &str) {
        let mut thawed = 0;
        for entry in &mut table.entries {
            thawed += usize::from(std::mem::take(&mut entry.frozen));
        }
        self.cheats.saved = kept(&table.entries);
        self.cheats.table = table;
        self.cheats.removed = None;
        self.cheats.editing.clear();
        // Ids start over in each table, so these would point at a new entry.
        self.forget_by_code();
        self.ptr = PointerPanel::default();
        self.status = (self.tr().msg.loaded)(from);
        if thawed > 0 {
            self.status += &format!(" — {}{thawed}", self.tr().thawed_on_load);
        }
    }
}

/// The part of the entries worth asking about before it is lost. Freezing is
/// not: it is switched on and off while playing, and off again on loading.
fn kept(entries: &[TableEntry]) -> Vec<TableEntry> {
    let thawed = |e: &TableEntry| TableEntry {
        frozen: false,
        ..e.clone()
    };
    entries.iter().map(thawed).collect()
}

/// The box that sets an entry's value.
///
/// What is typed stays text in `editing` until the box loses focus, and only
/// then becomes the value. Parsing at every key turned "-5" into 5, because "-"
/// alone is no number and was wiped, and a frozen entry wrote 1 and 10 to the
/// game on the way to 100. Text that is no such value stays, in red, and changes
/// nothing; Escape puts the old value back.
fn value_box(
    ui: &mut egui::Ui,
    entry: &mut TableEntry,
    editing: &mut HashMap<u64, String>,
    hint: &str,
) {
    // Empty means "no value", which is how a value is cleared.
    let parse = |ty, text: &str| match text.trim() {
        "" => Ok(None),
        text => ScanValue::parse(ty, text).map(Some),
    };
    let typed = editing.remove(&entry.id);
    let was_editing = typed.is_some();
    let mut text = typed.unwrap_or_else(|| entry.desired.map(|v| v.display()).unwrap_or_default());

    let refused = parse(entry.value_type, &text).is_err();
    let mut edit = egui::TextEdit::singleline(&mut text)
        .id_source(("set-value", entry.id))
        .desired_width(90.0);
    if refused {
        edit = edit.text_color(ui.visuals().error_fg_color);
    }
    let resp = ui.add(edit);
    if text.is_empty() {
        paint_hint(ui, resp.rect, hint, egui::TextStyle::Body);
    }
    if resp.has_focus() {
        editing.insert(entry.id, text);
    } else if was_editing && !ui.input(|i| i.key_pressed(Key::Escape)) {
        match parse(entry.value_type, &text) {
            Ok(value) => entry.desired = value,
            Err(_) => {
                editing.insert(entry.id, text);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::Shape;
    use egui::{pos2, vec2, Event, PointerButton, Pos2, RawInput, Rect};
    use gamegene_core::mock::MockMemory;

    const AT: u64 = 0x10_000;

    fn entry(value_type: ValueType, desired: Option<ScanValue>, frozen: bool) -> TableEntry {
        TableEntry {
            id: 0,
            label: "HP".into(),
            value_type,
            locator: Locator::Absolute(AT),
            desired,
            frozen,
            notes: String::new(),
        }
    }

    /// The real panel, driven by key presses and clicks.
    struct Driver {
        ctx: egui::Context,
        app: GameGeneApp,
        mem: Arc<MockMemory>,
        /// Every piece of text on screen after the last frame, and where.
        texts: Vec<(String, Rect)>,
        /// What the last frame asked of the window itself.
        commands: Vec<egui::ViewportCommand>,
        /// The close button of the window was pressed.
        close: bool,
    }

    impl Driver {
        fn new(entries: Vec<TableEntry>) -> Driver {
            let ctx = egui::Context::default();
            let mem = Arc::new(MockMemory::new(AT, 64));
            let mut app = GameGeneApp::with_context(&ctx);
            app.attached(mem.clone(), 1, "game.exe".into());
            for e in entries {
                app.cheats.table.add(e);
            }
            let mut d = Driver {
                ctx,
                app,
                mem,
                texts: Vec::new(),
                commands: Vec::new(),
                close: false,
            };
            d.frame(vec![]);
            d.frame(vec![]);
            d
        }

        fn frame(&mut self, events: Vec<Event>) {
            fn texts(shape: &Shape, out: &mut Vec<(String, Rect)>) {
                match shape {
                    Shape::Text(t) => {
                        let rect = t.galley.rect.translate(t.pos.to_vec2());
                        out.push((t.galley.text().to_owned(), rect));
                    }
                    Shape::Vec(shapes) => shapes.iter().for_each(|s| texts(s, out)),
                    _ => {}
                }
            }
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))),
                events,
                ..Default::default()
            };
            if std::mem::take(&mut self.close) {
                let window = input.viewports.entry(egui::ViewportId::ROOT).or_default();
                window.events.push(egui::ViewportEvent::Close);
            }
            let app = &mut self.app;
            let output = self.ctx.run(input, |ctx| {
                app.table_panel(ctx);
                app.confirm_load_window(ctx);
                app.confirm_close_window(ctx);
            });
            self.commands = (output.viewport_output)
                .into_values()
                .flat_map(|v| v.commands)
                .collect();
            self.texts.clear();
            for clipped in &output.shapes {
                texts(&clipped.shape, &mut self.texts);
            }
        }

        /// Click the `nth` piece of text that reads `text`, `dx` to its side.
        fn click(&mut self, text: &str, nth: usize, dx: f32) {
            let found = self.texts.iter().filter(|(t, _)| t == text).nth(nth);
            let (_, rect) = found.unwrap_or_else(|| panic!("no {text:?} in {:?}", self.texts));
            let pos = pos2(rect.center().x + dx, rect.center().y);
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
            self.frame(vec![]);
        }

        /// Click the `nth` entry's set-value box, left of its Apply button.
        fn click_box(&mut self, nth: usize) {
            let apply = self.app.tr().apply;
            self.click(apply, nth, -80.0);
        }

        fn click_apply(&mut self, nth: usize) {
            let apply = self.app.tr().apply;
            self.click(apply, nth, 0.0);
        }

        fn key(&mut self, key: Key) {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Default::default(),
            }]);
        }

        /// One character per frame, as a person types.
        fn type_text(&mut self, text: &str) {
            for c in text.chars() {
                self.frame(vec![Event::Text(c.to_string())]);
            }
        }

        fn desired(&self, i: usize) -> Option<ScanValue> {
            self.app.cheats.table.entries[i].desired
        }

        fn bytes(&self) -> [u8; 4] {
            let mut b = [0; 4];
            self.mem.read(AT, &mut b).unwrap();
            b
        }
    }

    /// Typed one key at a time, "-5" used to arrive as 5 and "0.25" as 25.
    #[test]
    fn negative_and_decimal_values_can_be_typed() {
        for (typed, value) in [
            ("-5", ScanValue::I32(-5)),
            ("250", ScanValue::I32(250)),
            ("0.25", ScanValue::F32(0.25)),
            ("-1.5", ScanValue::F32(-1.5)),
        ] {
            let mut d = Driver::new(vec![entry(value.value_type(), None, false)]);
            d.click_box(0);
            d.type_text(typed);
            d.click_apply(0);
            assert_eq!(d.desired(0), Some(value), "typed {typed}");
            assert_eq!(d.bytes()[..], value.to_le_bytes()[..], "typed {typed}");
        }
    }

    /// A frozen entry keeps writing its value, so a half-typed one must not
    /// become it.
    #[test]
    fn a_value_changes_only_when_typing_is_finished() {
        let old = Some(ScanValue::I32(7));
        let mut d = Driver::new(vec![entry(ValueType::I32, old, true)]);
        d.click_box(0);
        d.key(Key::End);
        d.type_text("00");
        assert_eq!(d.desired(0), old);
        d.key(Key::Enter);
        assert_eq!(d.desired(0), Some(ScanValue::I32(700)));

        d.click_box(0);
        d.key(Key::End);
        d.type_text("1");
        d.key(Key::Escape);
        d.frame(vec![]);
        assert_eq!(d.desired(0), Some(ScanValue::I32(700)), "Escape gives up");
        assert!(d.app.cheats.editing.is_empty());
    }

    /// Going straight from one box to another, up or down the list, must keep
    /// what was typed in the first.
    #[test]
    fn moving_to_another_box_keeps_what_was_typed() {
        for (from, to) in [(0, 1), (1, 0)] {
            let mut d = Driver::new(vec![
                entry(ValueType::I32, None, false),
                entry(ValueType::I32, None, false),
            ]);
            d.click_box(from);
            d.type_text("-12");
            d.click_box(to);
            d.type_text("34");
            d.key(Key::Enter);
            assert_eq!(d.desired(from), Some(ScanValue::I32(-12)));
            assert_eq!(d.desired(to), Some(ScanValue::I32(34)));
        }
    }

    /// Text that is no value of the type stays for the user to fix, and Apply
    /// says so instead of writing the value from before.
    #[test]
    fn text_that_does_not_fit_is_kept_and_not_applied() {
        let old = Some(ScanValue::I32(7));
        let mut d = Driver::new(vec![entry(ValueType::I32, old, false)]);
        d.click_box(0);
        d.key(Key::End);
        d.type_text("x");
        d.click_apply(0);
        assert_eq!(d.desired(0), old);
        assert_eq!(d.bytes(), [0; 4], "nothing was written");
        assert_eq!(d.app.status, d.app.tr().bad_value);
        assert_eq!(d.app.cheats.editing[&1], "7x");
    }

    fn file(frozen: bool) -> CheatTable {
        let mut t = CheatTable::new();
        t.add(entry(ValueType::I32, Some(ScanValue::I32(99999)), frozen));
        t
    }

    /// Opening a file must neither write to the game nor lose the table on
    /// screen without asking.
    #[test]
    fn a_loaded_table_starts_unfrozen_and_replaces_only_after_a_yes() {
        let mut d = Driver::new(vec![]);
        d.app.offer_table(file(true), "a.ggtable".into());
        assert!(d.app.cheats.pending_load.is_none(), "nothing to lose");
        assert!(!d.app.cheats.table.entries[0].frozen);
        assert!(d.app.status.contains(d.app.tr().thawed_on_load));

        let tr = d.app.tr();
        for (button, replaced) in [(tr.cancel_scan, false), (tr.load_replace, true)] {
            d.app.cheats.table.entries[0].label = "mine".into();
            d.app.offer_table(file(false), "b.ggtable".into());
            d.frame(vec![]);
            d.frame(vec![]);
            assert_eq!(d.app.cheats.table.entries[0].label, "mine", "it asks first");
            // The replace button reads the same as the window's title above it.
            let same = d.texts.iter().filter(|(t, _)| t == button).enumerate();
            let lowest = same.max_by(|(_, a), (_, b)| a.1.top().total_cmp(&b.1.top()));
            d.click(button, lowest.expect("the button is shown").0, 0.0);
            assert!(d.app.cheats.pending_load.is_none());
            assert_eq!(d.app.cheats.table.entries[0].label == "HP", replaced);
        }
        assert!(!d.app.status.contains(tr.thawed_on_load));
    }

    /// Loading over a table asks first; closing the window threw it away.
    #[test]
    fn closing_asks_before_it_loses_the_table() {
        use egui::ViewportCommand::{CancelClose, Close};
        let mut d = Driver::new(vec![]);
        let tr = d.app.tr();
        let close = |d: &mut Driver| {
            d.close = true;
            d.frame(vec![]);
            let stays = d.commands.contains(&CancelClose);
            d.frame(vec![]);
            assert_eq!(d.texts.iter().any(|(t, _)| t == tr.close_discard), stays);
            stays
        };
        assert!(!close(&mut d), "there is nothing to lose");

        d.app.cheats.table.add(entry(ValueType::I32, None, false));
        assert!(close(&mut d));
        d.click(tr.cancel_scan, 0, 0.0);
        assert!(!d.app.cheats.confirm_close && !d.app.cheats.closing);

        // Saved, there is nothing to ask, whatever is frozen meanwhile.
        let file = std::env::temp_dir().join(format!("gamegene-close-{}", std::process::id()));
        d.app.save_table_to(&file);
        d.app.cheats.table.entries[0].frozen = true;
        assert!(!close(&mut d), "{}", d.app.status);

        // Changed since, there is.
        d.app.cheats.table.entries[0].label = "Gold".into();
        assert!(close(&mut d));
        let table = CheatTable::load(&file).unwrap();
        std::fs::remove_file(&file).unwrap();
        d.app.install_table(table, "file");
        assert!(!d.app.unsaved());

        d.app.cheats.table.entries[0].notes = "slot 1".into();
        assert!(close(&mut d));
        let found = d.texts.iter().find(|(t, _)| t == tr.close_discard);
        let pos = found.unwrap().1.center();
        for pressed in [None, Some(true), Some(false)] {
            d.frame(vec![match pressed {
                None => Event::PointerMoved(pos),
                Some(pressed) => Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                },
            }]);
        }
        assert!(d.commands.contains(&Close), "{:?}", d.commands);
        d.close = true;
        d.frame(vec![]);
        assert!(!d.commands.contains(&CancelClose), "it was answered");
    }

    #[test]
    fn an_entry_removed_by_mistake_can_be_put_back() {
        let named = |name: &str| TableEntry {
            label: name.into(),
            ..entry(ValueType::I32, Some(ScanValue::I32(7)), true)
        };
        let mut d = Driver::new(vec![named("HP"), named("Gold"), named("AP")]);
        let before = kept(&d.app.cheats.table.entries);
        let button = (d.app.tr().msg.put_back)("Gold");
        let offered = |d: &Driver| d.texts.iter().any(|(t, _)| *t == button);

        assert!(!offered(&d));
        d.click("×", 1, 0.0);
        assert_eq!(d.app.cheats.table.entries.len(), 2);
        d.click(&button, 0, 0.0);
        assert_eq!(d.app.cheats.table.entries[1], before[1], "and not frozen");
        assert_eq!(kept(&d.app.cheats.table.entries), before);
        assert!(!offered(&d));

        // Not into another table, where its id is somebody else's.
        d.click("×", 1, 0.0);
        d.app.install_table(CheatTable::new(), "file");
        d.frame(vec![]);
        assert!(!offered(&d));
    }
}
