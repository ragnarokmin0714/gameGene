//! The process list panel: refresh, filter, game detection, attach/detach.

use super::*;

impl GameGeneApp {
    pub(super) fn attach_to(&mut self, pid: u32, name: String) {
        // *Detect game* and a double-click work on the attached process as well.
        // Starting over there would drop a scan that is half way. A closed one
        // does not count: its pid can be another program's by now.
        let running = self.source.as_ref().is_some_and(|s| s.is_running());
        if running && self.attach.pid == Some(pid) {
            self.status = format!("{}{}", self.tr().attached_prefix, self.attach.name);
            return;
        }
        match attach(pid) {
            Ok(src) => self.attached(Arc::from(src), pid, name),
            Err(e) => {
                self.leave_process();
                self.attach.failed = true;
                let tr = self.tr();
                self.status = (tr.msg.attach_failed)(&mem_reason(tr, &e));
            }
        }
    }

    /// Switch everything over to a process that was just opened.
    pub(super) fn attached(&mut self, source: Arc<dyn MemorySource>, pid: u32, name: String) {
        self.leave_process();
        let now = (pid, name.clone());
        let last = self.attach.last.replace(now.clone());
        let same_process = last.as_ref() == Some(&now);
        let same_game = last.is_none_or(|(_, game)| game == name);
        let mut thawed = 0;
        for entry in &mut self.cheats.table.entries {
            if entry.frozen && !stays_frozen(&entry.locator, same_process, same_game) {
                entry.frozen = false;
                thawed += 1;
            }
        }

        self.attach.is_32 = source.is_32_bit();
        self.source = Some(source);
        self.attach.pid = Some(pid);
        self.attach.name = format!("{name} ({pid})");
        self.prefs.attached_to(&name);
        self.attach.game = name;
        let tr = self.tr();
        self.status = format!("{}{}", tr.attached_prefix, self.attach.name);
        if thawed > 0 {
            self.status += &format!(" — {}{thawed}", tr.thawed_on_attach);
        }
    }

    /// Let go of the process, and of everything that only meant something in it:
    /// addresses, the jobs reading them, and saved bytes an undo would write.
    /// Any of it left behind would be read from, or written to, the next one.
    ///
    /// Pointer paths stay: checking them against the restarted game is what they
    /// are for. So does the table; see [`stays_frozen`].
    pub(super) fn leave_process(&mut self) {
        self.source = None;
        self.freezer.set(None, &[]);
        self.attach.pid = None;
        self.attach.name.clear();
        self.attach.game.clear();
        self.attach.failed = false;
        self.attach.closed = None;
        self.attach.is_32 = false;
        self.forget_by_code();

        // Dropping a job stops its work.
        self.scan.job = None;
        self.scan.session = None;
        self.scan.settle_left = 0;
        self.scan.settle_next = None;

        self.group.job = None;
        self.group.results.clear();
        self.group.scanned = false;

        self.find.job = None;
        self.find.results.clear();
        self.find.pinned = None;
        self.find.pinned_text.clear();

        self.ptr.job = None;
        // Dropping the watch detaches its debugger.
        self.watch.job = None;
        self.watch.error = None;
        self.watch.modules = None;

        self.hex.undo = None;
        self.hex.nibble = None;
        self.dissect.fill_plan.clear();
        self.dissect.fill_backup.clear();
        self.cheats.pending_add = None;
    }

    /// About once a second, see whether the game is still there.
    pub(super) fn look_after_process(&mut self) {
        const EVERY: Duration = Duration::from_secs(1);
        if self.attach.checked.is_some_and(|t| t.elapsed() < EVERY) {
            return;
        }
        self.attach.checked = Some(Instant::now());
        self.notice_a_closed_game();
        self.retry_missing_modules();
    }

    /// A game that closed used to stay "attached": every read failed without a
    /// word, and its values turned into dashes.
    fn notice_a_closed_game(&mut self) {
        if self.source.as_ref().is_none_or(|s| s.is_running()) {
            return;
        }
        let (pid, game) = (self.attach.pid, self.attach.game.clone());
        self.leave_process();
        // Neither the list nor *Detect game* should offer what is gone.
        self.attach.processes = list_processes();
        self.attach.selected_pid = self.attach.selected_pid.filter(|p| Some(*p) != pid);
        let gone = |p: &ProcessInfo| Some(p.pid) == pid;
        if self.attach.last_foreground.as_ref().is_some_and(gone) {
            self.attach.last_foreground = None;
        }
        self.status = (self.tr().msg.game_closed)(&game);
        self.attach.closed = Some(game);
    }

    pub(super) fn process_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("processes")
            .resizable(true)
            .default_width(260.0)
            .show(ctx, |ui| {
                let tr = self.tr();
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.strong(tr.processes);
                    if ui.small_button(tr.refresh).clicked() {
                        self.attach.processes = list_processes();
                    }
                });
                hinted(ui, &mut self.attach.filter, tr.filter_hint, |t| {
                    egui::TextEdit::singleline(t)
                });

                // Attach / detach controls for the selected process.
                ui.horizontal(|ui| {
                    // Nothing left to do once the selected one is attached, and
                    // *Detect game* attaches by itself.
                    let selected = self.attach.selected_pid;
                    let can_attach = selected.is_some() && selected != self.attach.pid;
                    if ui
                        .add_enabled(can_attach, egui::Button::new(tr.attach))
                        .on_hover_text(tr.attach_hint)
                        .clicked()
                    {
                        if let Some(pid) = self.attach.selected_pid {
                            let name = self
                                .attach
                                .processes
                                .iter()
                                .find(|p| p.pid == pid)
                                .map(|p| p.name.clone())
                                .unwrap_or_default();
                            self.attach_to(pid, name);
                        }
                    }
                    if self.source.is_some() && ui.button(tr.detach).clicked() {
                        self.leave_process();
                        self.status = tr.msg.detached.into();
                    }
                });

                // Lock onto whatever game is currently in the foreground. Until
                // something is attached this is the way in, so it stands out.
                let detect = egui::Button::new(tr.detect_game)
                    .selected(self.source.is_none())
                    .rounding(ui.visuals().widgets.inactive.rounding);
                if ui
                    .add_enabled(self.attach.last_foreground.is_some(), detect)
                    .on_hover_text(tr.detect_hint)
                    .clicked()
                {
                    if let Some(fg) = self.attach.last_foreground.clone() {
                        self.attach.selected_pid = Some(fg.pid);
                        self.attach_to(fg.pid, fg.name);
                    }
                }
                // Show what "Detect game" would grab, so the target is visible.
                if let Some(fg) = &self.attach.last_foreground {
                    ui.label(RichText::new(format!("→ {} ({})", fg.name, fg.pid)).weak());
                }

                // Prominent attached / error state so the result is never missed.
                if self.source.is_some() {
                    ui.colored_label(
                        egui::Color32::from_rgb(52, 199, 89),
                        format!("{}{}", tr.attached_prefix, self.attach.name),
                    );
                    if self.attach.is_32 {
                        ui.colored_label(ui.visuals().warn_fg_color, tr.only_64);
                    }
                } else if let Some(game) = &self.attach.closed {
                    let text = (tr.msg.game_closed)(game);
                    ui.colored_label(ui.visuals().warn_fg_color, text);
                } else if self.attach.failed {
                    ui.colored_label(egui::Color32::from_rgb(255, 69, 58), tr.attach_failed);
                }

                ui.separator();
                ui.label(RichText::new(tr.proc_hint).weak());

                let filter = self.attach.filter.to_lowercase();
                let mut new_selected = None;
                let mut attach_now = None;
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for p in
                        self.attach.processes.iter().filter(|p| {
                            filter.is_empty() || p.name.to_lowercase().contains(&filter)
                        })
                    {
                        let selected = self.attach.selected_pid == Some(p.pid);
                        let resp =
                            ui.selectable_label(selected, format!("{}  ·  {}", p.name, p.pid));
                        if resp.clicked() {
                            new_selected = Some(p.pid);
                        }
                        if resp.double_clicked() {
                            attach_now = Some((p.pid, p.name.clone()));
                        }
                    }
                });
                if let Some(pid) = new_selected {
                    self.attach.selected_pid = Some(pid);
                }
                if let Some((pid, name)) = attach_now {
                    self.attach.selected_pid = Some(pid);
                    self.attach_to(pid, name);
                }
            });
    }
}

/// Whether a frozen entry may stay frozen in the process just attached to.
///
/// A raw address means nothing in any other process, not even in the same game
/// started again: writing there corrupts whatever now lives at it. A pinned
/// entry is looked up through a module and follows a restart, but another game
/// can have a module of the same name (`UnityPlayer.dll`).
pub(super) fn stays_frozen(locator: &Locator, same_process: bool, same_game: bool) -> bool {
    same_process || (same_game && !matches!(locator, Locator::Absolute(_)))
}

/// Whether a process is the OS shell / system UI rather than a real app.
/// These briefly take the foreground as the user switches windows (clicking the
/// taskbar, alt-tab, the desktop), so they must not overwrite the detected game.
pub(super) fn is_shell_process(name: &str) -> bool {
    const IGNORE: &[&str] = &[
        "explorer.exe",
        "dwm.exe",
        "applicationframehost.exe",
        "searchhost.exe",
        "searchapp.exe",
        "startmenuexperiencehost.exe",
        "shellexperiencehost.exe",
        "textinputhost.exe",
        "systemsettings.exe",
        "lockapp.exe",
    ];
    let lower = name.to_ascii_lowercase();
    IGNORE.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::mock::MockMemory;
    use gamegene_core::{MemoryRegion, ModuleInfo};
    use std::sync::atomic::{AtomicBool, Ordering};

    const BASE: u64 = 0x10_000;

    fn memory() -> Arc<dyn MemorySource> {
        Arc::new(MockMemory::new(BASE, 4096).with_module("UnityPlayer.dll", BASE))
    }

    fn frozen(app: &mut GameGeneApp, locator: Locator) {
        app.cheats.table.add(TableEntry {
            id: 0,
            label: "HP".into(),
            value_type: ValueType::I32,
            locator,
            desired: Some(ScanValue::I32(99999)),
            frozen: true,
            notes: String::new(),
        });
    }

    /// The table used here: one raw address, one pinned to a module.
    fn app_with_frozen_entries(ctx: &egui::Context) -> GameGeneApp {
        let mut app = GameGeneApp::with_context(ctx);
        app.attached(memory(), 1, "game.exe".into());
        frozen(&mut app, Locator::Absolute(BASE + 0x40));
        let module = "UnityPlayer.dll".to_owned();
        frozen(&mut app, Locator::ModuleOffset { module, offset: 8 });
        app
    }

    fn still_frozen(app: &GameGeneApp) -> [bool; 2] {
        [0, 1].map(|i| app.cheats.table.entries[i].frozen)
    }

    /// A frozen address from one program was written into the next one. Only the
    /// same process may keep it; a restart keeps what is looked up by module.
    #[test]
    fn freezing_does_not_carry_over_into_another_process() {
        let ctx = egui::Context::default();
        for (pid, name, expected) in [
            (1, "game.exe", [true, true]),
            (2, "game.exe", [false, true]),
            (2, "other.exe", [false, false]),
        ] {
            let mut app = app_with_frozen_entries(&ctx);
            // Detaching first must not make the next process look like the first.
            app.leave_process();
            app.attached(memory(), pid, name.into());
            assert_eq!(still_frozen(&app), expected, "{name} ({pid})");
            let told = app.status.contains(app.tr().thawed_on_attach);
            assert_eq!(told, expected != [true, true], "{}", app.status);
        }
    }

    /// Everything else that holds an address, or bytes to put back at one.
    #[test]
    fn leaving_a_process_forgets_what_was_found_in_it() {
        let ctx = egui::Context::default();
        let mut app = app_with_frozen_entries(&ctx);
        let source = app.source.clone().unwrap();
        app.scan.session =
            Some(ScanSession::first_scan(&*source, ValueType::I32, Compare::Unknown).unwrap());
        app.scan.settle_left = 3;
        app.scan.job = Some(ScanJob::first(
            source.clone(),
            ValueType::I32,
            Compare::Unknown,
            false,
        ));
        app.group.results = vec![GroupHit {
            anchor: BASE,
            others: vec![],
        }];
        app.group.scanned = true;
        app.find.results = vec![FindHit {
            addr: BASE,
            encoding: "",
            style: PreviewStyle::Hex,
            preview: String::new(),
        }];
        app.find.pinned = Some(BASE);
        app.hex.undo = Some((BASE, 7));
        app.dissect.fill_plan = vec![(BASE, vec![1])];
        app.dissect.fill_backup = vec![(BASE, vec![1])];
        app.cheats.pending_add = Some((BASE, ValueType::I32));
        app.ptr.paths = vec![Locator::Absolute(BASE)];

        app.attached(memory(), 2, "other.exe".into());

        assert!(app.scan.session.is_none() && app.scan.job.is_none());
        assert_eq!(app.scan.settle_left, 0);
        assert!(app.group.results.is_empty() && !app.group.scanned);
        assert!(app.find.results.is_empty() && app.find.pinned.is_none());
        assert!(app.hex.undo.is_none());
        assert!(app.dissect.fill_plan.is_empty() && app.dissect.fill_backup.is_empty());
        assert!(app.cheats.pending_add.is_none());
        assert_eq!(app.ptr.paths.len(), 1, "narrowed across restarts");
        assert_eq!(app.attach.pid, Some(2));
    }

    /// A game whose memory is `mem`, for what a plain mock cannot be.
    struct Game {
        mem: MockMemory,
        running: AtomicBool,
        writable: bool,
        is_32: bool,
    }

    impl Game {
        fn new(writable: bool, is_32: bool) -> Arc<Game> {
            Arc::new(Game {
                mem: MockMemory::new(BASE, 4096),
                running: AtomicBool::new(true),
                writable,
                is_32,
            })
        }
    }

    impl MemorySource for Game {
        fn modules(&self) -> Vec<ModuleInfo> {
            self.mem.modules()
        }
        fn regions(&self) -> Vec<MemoryRegion> {
            let mut regions = self.mem.regions();
            regions.iter_mut().for_each(|r| r.writable = self.writable);
            regions
        }
        fn read(&self, addr: u64, buf: &mut [u8]) -> Result<usize, MemError> {
            self.mem.read(addr, buf)
        }
        fn write(&self, addr: u64, data: &[u8]) -> Result<(), MemError> {
            self.mem.write(addr, data)
        }
        fn is_running(&self) -> bool {
            self.running.load(Ordering::Relaxed)
        }
        fn is_32_bit(&self) -> bool {
            self.is_32
        }
    }

    /// Pressing *Detect game* once more threw the narrowed candidates away.
    #[test]
    fn attaching_to_the_attached_process_changes_nothing() {
        let mut app = GameGeneApp::with_context(&egui::Context::default());
        let game = Game::new(true, false);
        let pid = std::process::id();
        app.attached(game.clone(), pid, "game.exe".into());
        app.scan.session =
            Some(ScanSession::first_scan(&*game, ValueType::I32, Compare::Unknown).unwrap());

        app.attach_to(pid, "game.exe".into());
        assert!(app.scan.session.is_some());
        assert!(app.status.contains("game.exe"), "{}", app.status);

        game.running.store(false, Ordering::Relaxed);
        app.attach_to(pid, "game.exe".into());
        assert!(app.scan.session.is_none(), "it is another process now");
    }

    #[test]
    fn a_game_that_closed_is_let_go_of() {
        let mut app = GameGeneApp::with_context(&egui::Context::default());
        let game = Game::new(true, false);
        // A pid no system hands out, so the refreshed list cannot hold it.
        let info = |pid| ProcessInfo {
            pid,
            name: "game.exe".into(),
        };
        app.attached(game.clone(), u32::MAX, "game.exe".into());
        app.attach.selected_pid = Some(u32::MAX);
        app.attach.last_foreground = Some(info(u32::MAX));
        app.notice_a_closed_game();
        assert!(app.source.is_some() && app.attach.closed.is_none());

        game.running.store(false, Ordering::Relaxed);
        app.notice_a_closed_game();
        assert!(app.source.is_none() && app.attach.pid.is_none());
        assert_eq!(app.attach.closed.as_deref(), Some("game.exe"));
        assert_eq!(app.status, (app.tr().msg.game_closed)("game.exe"));
        assert!(app.attach.selected_pid.is_none());
        assert!(app.attach.last_foreground.is_none());

        // Said until the next game, and only about the one that closed.
        app.notice_a_closed_game();
        assert!(app.attach.closed.is_some());
        app.attach.last_foreground = Some(info(7));
        app.attached(Game::new(true, true), 7, "game.exe".into());
        assert!(app.attach.closed.is_none() && app.attach.is_32);
        app.leave_process();
        assert!(!app.attach.is_32 && app.attach.last_foreground.is_some());
    }

    /// Read-only memory is left out of a first scan unless the setting says
    /// otherwise.
    #[test]
    fn a_first_scan_leaves_out_read_only_memory_when_told_to() {
        for (writable, skip, found) in [
            (false, true, false),
            (false, false, true),
            (true, true, true),
        ] {
            let mut app = GameGeneApp::with_context(&egui::Context::default());
            assert!(app.skip_read_only, "the default");
            app.skip_read_only = skip;
            app.attached(Game::new(writable, false), 1, "game.exe".into());
            app.scan.mode = ScanMode::Unknown;
            app.do_first_scan();
            while app.scan.job.is_some() {
                app.poll_scan_job();
                std::thread::sleep(Duration::from_millis(1));
            }
            assert_eq!(app.scan.session.is_some(), found, "{writable} {skip}");
        }
    }

    /// The highlighted row is whatever was clicked last; a debugger must never
    /// be attached to it.
    #[test]
    fn a_watch_needs_an_attached_process_not_a_highlighted_one() {
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.attach.selected_pid = Some(std::process::id());
        app.open_watch_at(BASE);
        app.start_watch();
        assert!(app.watch.job.is_none());
        assert_eq!(app.watch.error.as_deref(), Some(app.tr().msg.attach_first));
    }
}
