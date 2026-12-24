//! Table entries found by the game's code: making the signatures of a pinned
//! entry, and finding it by them again in the next process.
//!
//! Either reads all of a module's code, so it runs as a [`Job`], one entry at a
//! time. The answer holds for one process and is never saved; see
//! [`Locator::Signature`].

use super::job::{Job, JobKind};
use super::*;
use gamegene_core::SignatureError;

/// Work in flight for one entry.
struct Work {
    entry: u64,
    /// What the entry had when it started. One changed since keeps its own.
    from: Locator,
    job: Job<Result<Locator, SignatureError>>,
}

#[derive(Default)]
pub(super) struct ByCode {
    work: Option<Work>,
    /// Why it did not work out, by entry id: `None` where the worker crashed.
    /// Such an entry is left alone until the user asks again.
    failed: HashMap<u64, Option<SignatureError>>,
}

impl ByCode {
    /// The entry has another locator now, and what was said of the old one no
    /// longer goes for it.
    pub(super) fn repinned(&mut self, id: u64) {
        self.failed.remove(&id);
    }
}

/// What was clicked in an entry's locator row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Ask {
    /// Search for pointer paths.
    Pin,
    /// Make signatures for a path, or look them up again.
    Find,
    Cancel,
    BackToPath,
}

impl GameGeneApp {
    /// Collect finished work, then start on the next entry whose address is not
    /// known yet. Once per frame.
    pub(super) fn tick_by_code(&mut self) {
        self.poll_by_code();
        if self.by_code.work.is_some() || self.source.is_none() {
            return;
        }
        let next = self.cheats.table.entries.iter().find(|e| {
            let unknown = matches!(
                e.locator,
                Locator::Signature {
                    base_offset: None,
                    ..
                }
            );
            unknown && !self.by_code.failed.contains_key(&e.id)
        });
        if let Some(id) = next.map(|e| e.id) {
            self.find_by_code(id);
        }
    }

    pub(super) fn answer_locator_row(&mut self, id: u64, ask: Ask) {
        match ask {
            Ask::Pin => self.pin_entry(id),
            Ask::Find => self.find_by_code(id),
            Ask::Cancel => {
                if let Some(work) = &mut self.by_code.work {
                    work.job.request_cancel();
                }
            }
            Ask::BackToPath => {
                if let Some(entry) = self.cheats.table.get_mut(id) {
                    if let Some(path) = entry.locator.as_path() {
                        entry.locator = path;
                    }
                }
            }
        }
    }

    /// Give a pinned entry its signatures, or find the address by those it has.
    fn find_by_code(&mut self, id: u64) {
        let Some(source) = self.source.clone() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        let Some(entry) = self.cheats.table.get_mut(id) else {
            return;
        };
        let from = entry.locator.clone();
        let locator = from.clone();
        self.by_code.failed.remove(&id);
        self.by_code.work = Some(Work {
            entry: id,
            from,
            job: Job::start(JobKind::First, move |control| match locator {
                Locator::Signature { .. } => locator.look_up(&*source, control),
                _ => locator.by_code(&*source, control),
            }),
        });
    }

    fn poll_by_code(&mut self) {
        let Some(done) = self.by_code.work.as_mut().and_then(|w| w.job.poll()) else {
            return;
        };
        let Some(work) = self.by_code.work.take() else {
            return;
        };
        let entry = self.cheats.table.get_mut(work.entry);
        let Some(entry) = entry.filter(|e| e.locator == work.from) else {
            return;
        };
        match done {
            Ok(Ok(found)) => {
                entry.locator = found;
                let label = entry.label.clone();
                // A look-up nobody asked for shows in its row only: the status
                // bar still says what attaching did.
                if matches!(work.from, Locator::Pointer { .. }) {
                    self.status = (self.tr().msg.sig_made)(&label);
                }
            }
            Ok(Err(why)) => {
                self.by_code.failed.insert(work.entry, Some(why));
            }
            Err(_) => {
                self.by_code.failed.insert(work.entry, None);
            }
        }
    }

    /// Try again where only the module was missing, once it is there: a game
    /// loads some of its modules after its window opens.
    pub(super) fn retry_missing_modules(&mut self) {
        let Some(source) = self.source.as_deref() else {
            return;
        };
        let entries = &self.cheats.table.entries;
        self.by_code.failed.retain(|id, why| {
            let loaded = || {
                entries.iter().any(|e| match &e.locator {
                    Locator::Signature { module, .. } => {
                        e.id == *id && source.module_base(module).is_some()
                    }
                    _ => false,
                })
            };
            *why != Some(SignatureError::NoModule) || !loaded()
        });
    }

    /// Nothing found by code holds in another process.
    pub(super) fn forget_by_code(&mut self) {
        self.by_code = ByCode::default();
        for entry in &mut self.cheats.table.entries {
            entry.locator.forget();
        }
    }
}

/// How an entry is found again, and what can be done about that.
pub(super) fn locator_row(
    ui: &mut egui::Ui,
    tr: &i18n::Tr,
    entry: &TableEntry,
    by_code: &ByCode,
    attach: &Attach,
) -> Option<Ask> {
    let mut ask = None;
    let small = |ui: &mut egui::Ui, on: bool, text: &str, hint: &str| {
        let button = ui.add_enabled(on, egui::Button::new(text).small());
        let hint = if on || !attach.is_32 {
            hint
        } else {
            tr.only_64
        };
        if hint.is_empty() {
            return button.clicked();
        }
        button
            .on_hover_text(hint)
            .on_disabled_hover_text(hint)
            .clicked()
    };
    let working = by_code.work.as_ref().filter(|w| w.entry == entry.id);
    let failed = by_code.failed.get(&entry.id);
    let attached = attach.pid.is_some();
    ui.horizontal(|ui| {
        if let Some(work) = working {
            ui.spinner();
            ui.label(RichText::new(tr.sig_looking).weak());
            let stop = small(ui, !work.job.is_cancelling(), tr.cancel_scan, "");
            ask = stop.then_some(Ask::Cancel);
            return;
        }
        // One at a time, and a path's pointers are 64-bit ones.
        let free = by_code.work.is_none() && attached;
        match &entry.locator {
            Locator::Absolute(_) => {
                if small(ui, !attach.is_32, tr.pin, tr.pin_hint) {
                    ask = Some(Ask::Pin);
                }
            }
            path @ (Locator::ModuleOffset { .. } | Locator::Pointer { .. }) => {
                // A path the code gives no hold on is worth trading for another.
                if failed.is_some() {
                    if small(ui, !attach.is_32, tr.pin, tr.pin_hint) {
                        ask = Some(Ask::Pin);
                    }
                } else {
                    ui.label(RichText::new(tr.pin).weak())
                        .on_hover_text(describe_locator(path));
                }
                if matches!(path, Locator::Pointer { .. })
                    && small(ui, free && !attach.is_32, tr.sig_make, tr.sig_make_hint)
                {
                    ask = Some(Ask::Find);
                }
            }
            Locator::Signature { base_offset, .. } => {
                let state = match base_offset {
                    Some(_) => tr.sig_found,
                    None if attached => tr.sig_lost,
                    None => tr.sig_waiting,
                };
                ui.label(RichText::new(state).weak())
                    .on_hover_text(describe_locator(&entry.locator));
                if base_offset.is_some() {
                    if small(ui, true, tr.sig_back, tr.sig_back_hint) {
                        ask = Some(Ask::BackToPath);
                    }
                } else if attached && small(ui, free, tr.sig_retry, "") {
                    ask = Some(Ask::Find);
                }
            }
        }
    });
    if working.is_none() {
        if let Some(why) = failed {
            ui.label(RichText::new(failure(tr, *why)).color(ui.visuals().warn_fg_color));
        }
    }
    ask
}

fn failure(tr: &i18n::Tr, why: Option<SignatureError>) -> &'static str {
    let msg = &tr.msg;
    match why {
        None => msg.job_crashed,
        Some(SignatureError::NoModule) => msg.sig_no_module,
        Some(SignatureError::NoReference) => msg.sig_no_reference,
        Some(SignatureError::NotUnique) => msg.sig_not_unique,
        Some(SignatureError::NoMatch) => msg.sig_no_match,
        Some(SignatureError::Ambiguous) => msg.sig_ambiguous,
        Some(SignatureError::NotAPath) => msg.no_address,
        Some(SignatureError::Cancelled) => msg.scan_cancelled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gamegene_core::mock::MockMemory;

    const BASE: u64 = 0x10_000;
    const HEAP: u64 = BASE + 0x8000;
    const GAME: &str = "game.exe";
    /// `mov rax, [global]`, then enough of its own to be told apart. The four
    /// zeros are the distance to the global.
    const CODE: [u8; 27] = [
        0x48, 0x83, 0xEC, 0x28, 0x48, 0x8B, 0x05, 0, 0, 0, 0, 0x48, 0x85, 0xC0, 0x74, 0x0B, 0x48,
        0x8B, 0x48, 0x30, 0x8B, 0x51, 0x58, 0x48, 0x83, 0xC4, 0xC3,
    ];

    /// One version of a game: `global` leads to a value on the heap.
    fn build(code: u64, global: u64) -> MockMemory {
        let mem = MockMemory::new(BASE, 0x9000).with_module_range(GAME, BASE, 0x8000);
        let mut bytes = CODE;
        let distance = (global as i64 - (code + 11) as i64) as i32;
        bytes[7..11].copy_from_slice(&distance.to_le_bytes());
        mem.poke(BASE + code, &bytes);
        mem.poke(BASE + global, &HEAP.to_le_bytes());
        mem.poke(HEAP + 0x58, &1234i32.to_le_bytes());
        mem
    }

    fn path(module: &str, base_offset: i64) -> Locator {
        Locator::Pointer {
            module: module.into(),
            base_offset,
            offsets: vec![0x58],
        }
    }

    fn app_with(locator: Locator, mem: MockMemory) -> GameGeneApp {
        let mut app = GameGeneApp::with_context(&egui::Context::default());
        app.attached(Arc::new(mem), 1, GAME.into());
        app.cheats.table.add(TableEntry {
            id: 0,
            label: "HP".into(),
            value_type: ValueType::I32,
            locator,
            desired: None,
            frozen: false,
            notes: String::new(),
        });
        app
    }

    /// Frames until nothing is left to look up.
    fn settle(app: &mut GameGeneApp) {
        for _ in 0..5000 {
            app.tick_by_code();
            if app.by_code.work.is_none() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("the look-up never ended");
    }

    fn value(app: &GameGeneApp) -> Option<ScanValue> {
        app.cheats.table.entries[0].read_current(app.source.as_deref()?)
    }

    fn is_signature(app: &GameGeneApp) -> bool {
        matches!(
            app.cheats.table.entries[0].locator,
            Locator::Signature { .. }
        )
    }

    /// The whole point: pinned in one version, there by itself in the next.
    #[test]
    fn an_entry_found_by_its_code_survives_an_update() {
        let mut app = app_with(path(GAME, 0x6000), build(0x1000, 0x6000));
        settle(&mut app);
        assert!(!is_signature(&app), "a path stays one until asked");
        app.answer_locator_row(1, Ask::Find);
        settle(&mut app);
        assert!(is_signature(&app), "{:?}", app.by_code.failed);
        assert!(app.status.contains("HP"));
        assert_eq!(value(&app), Some(ScanValue::I32(1234)));

        app.leave_process();
        app.tick_by_code();
        assert!(app.by_code.work.is_none(), "nothing to look in");
        app.attached(Arc::new(build(0x2340, 0x7008)), 2, GAME.into());
        assert_eq!(value(&app), None, "the old address is not used meanwhile");
        let status = app.status.clone();
        settle(&mut app);
        assert_eq!(value(&app), Some(ScanValue::I32(1234)));
        assert_eq!(app.status, status, "what attaching said stays");

        app.answer_locator_row(1, Ask::BackToPath);
        assert_eq!(app.cheats.table.entries[0].locator, path(GAME, 0x7008));
    }

    /// No answer is shown once, and asked for again only by the user.
    #[test]
    fn an_entry_that_is_not_found_waits_for_the_user() {
        let mut app = app_with(path(GAME, 0x6000), build(0x1000, 0x6000));
        app.answer_locator_row(1, Ask::Find);
        settle(&mut app);

        let changed = build(0x1000, 0x6000);
        changed.poke(BASE + 0x1000, &[0xCC; CODE.len()]);
        app.attached(Arc::new(changed), 2, GAME.into());
        settle(&mut app);
        let no_match = Some(SignatureError::NoMatch);
        assert_eq!(app.by_code.failed.get(&1), Some(&no_match));
        app.tick_by_code();
        app.retry_missing_modules();
        app.tick_by_code();
        assert!(app.by_code.work.is_none(), "not over and over");
        app.answer_locator_row(1, Ask::Find);
        assert!(app.by_code.work.is_some());
    }

    #[test]
    fn a_module_that_loads_later_is_looked_in_then() {
        let mut app = app_with(path(GAME, 0x6000), build(0x1000, 0x6000));
        app.answer_locator_row(1, Ask::Find);
        settle(&mut app);
        app.attached(Arc::new(MockMemory::new(BASE, 0x9000)), 2, GAME.into());
        settle(&mut app);
        app.retry_missing_modules();
        let no_module = Some(SignatureError::NoModule);
        assert_eq!(app.by_code.failed.get(&1), Some(&no_module));

        app.source = Some(Arc::new(build(0x1000, 0x6000)));
        app.retry_missing_modules();
        settle(&mut app);
        assert_eq!(value(&app), Some(ScanValue::I32(1234)));
    }

    /// An entry changed or removed while its code is read must not be put back.
    #[test]
    fn an_entry_changed_meanwhile_keeps_the_change() {
        let mut app = app_with(path(GAME, 0x6000), build(0x1000, 0x6000));
        app.answer_locator_row(1, Ask::Find);
        app.cheats.table.entries[0].locator = Locator::Absolute(HEAP);
        settle(&mut app);
        assert_eq!(app.cheats.table.entries[0].locator, Locator::Absolute(HEAP));

        app.cheats.table.entries[0].locator = path(GAME, 0x6000);
        app.answer_locator_row(1, Ask::Find);
        app.cheats.table.remove(1);
        settle(&mut app);
        assert!(app.cheats.table.entries.is_empty());
    }
}
