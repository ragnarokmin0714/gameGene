//! The watchpoint window: pick an address, watch it, and list the code that
//! touches it.
//!
//! The engine is `gamegene_core::watch` (tested) and, on Windows, the debugger
//! loop in `gamegene_platform::watch_win`; the [`WatchJob`] on this panel owns
//! the worker thread and folds the hits. This file is just the panel: an address
//! to watch, the access kind and width, and a table of hit sites. On a build without the backend the window still opens and explains
//! why nothing will be found — the panel is not compiled out.

use super::*;

use gamegene_core::watch::{
    describe_code_address, WatchKind, WatchRequest, WatchWidth, MAX_WATCHPOINTS,
};
use gamegene_core::ModuleInfo;

use super::watch_job::{WatchEnd, WatchJob};

/// State for the watchpoint window. Lives on [`GameGeneApp`] like every other
/// panel's state (see the crate's "panel owns its state" convention).
#[derive(Default)]
pub(super) struct WatchPanel {
    pub show: bool,
    /// The address to watch, as typed (hex).
    pub addr_input: String,
    pub kind: WatchKindChoice,
    pub width: WidthChoice,
    /// The live watch, if one is running. Dropping it detaches the debugger.
    pub job: Option<WatchJob>,
    /// The game's modules, to name the sites by, and when they were listed:
    /// asking the system walks everything the game has loaded.
    pub modules: Option<(Instant, Vec<ModuleInfo>)>,
    /// Last error to show under the controls (bad address, unaligned, backend
    /// missing) — cleared when a fresh watch starts.
    pub error: Option<String>,
}

/// The two access kinds worth offering. Execute is omitted: this window is for
/// data, and a read-only variant is impossible on x86 (see `WatchKind`).
#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum WatchKindChoice {
    #[default]
    Write,
    ReadWrite,
}

impl WatchKindChoice {
    fn to_kind(self) -> WatchKind {
        match self {
            WatchKindChoice::Write => WatchKind::Write,
            WatchKindChoice::ReadWrite => WatchKind::ReadWrite,
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq)]
pub(super) enum WidthChoice {
    B1,
    B2,
    #[default]
    B4,
    B8,
}

impl WidthChoice {
    fn to_width(self) -> WatchWidth {
        match self {
            WidthChoice::B1 => WatchWidth::B1,
            WidthChoice::B2 => WatchWidth::B2,
            WidthChoice::B4 => WatchWidth::B4,
            WidthChoice::B8 => WatchWidth::B8,
        }
    }

    fn label(self) -> &'static str {
        match self {
            WidthChoice::B1 => "1",
            WidthChoice::B2 => "2",
            WidthChoice::B4 => "4",
            WidthChoice::B8 => "8",
        }
    }
}

/// How often the window looks for new hits, and how long a list of the game's
/// modules is used for naming them.
const WATCH_REPAINT: Duration = Duration::from_millis(100);
const WATCH_MODULES: Duration = Duration::from_secs(1);

impl GameGeneApp {
    /// List the game's modules if there is no list yet, or an old one while new
    /// hits can still come from a module loaded since.
    fn refresh_watch_modules(&mut self, running: bool) {
        let old = (self.watch.modules.as_ref())
            .is_none_or(|(at, _)| running && at.elapsed() >= WATCH_MODULES);
        if let (true, Some(source)) = (old, &self.source) {
            self.watch.modules = Some((Instant::now(), source.modules()));
        }
    }

    /// Open the watchpoint window aimed at `addr`.
    pub(super) fn open_watch_at(&mut self, addr: u64) {
        self.watch.show = true;
        self.watch.addr_input = format!("{addr:X}");
        self.watch.error = None;
    }

    /// Begin a watch from the panel's current inputs. Validates the address and
    /// its alignment here, where the message can be shown, rather than letting
    /// the hardware silently ignore a bad request.
    pub(super) fn start_watch(&mut self) {
        let tr = self.tr();
        let Some(pid) = self.attach.pid else {
            self.watch.error = Some(tr.msg.attach_first.to_string());
            return;
        };
        let Some(addr) = parse_address(&self.watch.addr_input) else {
            self.watch.error = Some(tr.msg.need_address.to_string());
            return;
        };
        let request = WatchRequest {
            addr,
            width: self.watch.width.to_width(),
            kind: self.watch.kind.to_kind(),
        };
        if !request.is_armable() {
            self.watch.error = Some(tr.watch_unaligned.to_string());
            return;
        }
        self.watch.error = None;
        self.watch.modules = None;
        self.watch.job = Some(WatchJob::start(pid, vec![request]));
    }

    /// Stop the running watch (if any) but keep its results on screen.
    pub(super) fn stop_watch(&mut self) {
        if let Some(job) = &self.watch.job {
            job.request_stop();
        }
    }

    pub(super) fn watch_window(&mut self, ctx: &egui::Context) {
        if !self.watch.show {
            return;
        }

        // Surface how a finished job ended (unsupported build, attach failure)
        // as the panel error.
        let tr = self.tr();
        let mut running = false;
        if let Some(job) = &mut self.watch.job {
            match job.pump() {
                None | Some(WatchEnd::Stopped) => {}
                Some(WatchEnd::Unsupported) => {
                    self.watch.error = Some(tr.watch_unsupported.to_string());
                }
                Some(WatchEnd::Failed(reason)) => self.watch.error = Some(reason),
                Some(WatchEnd::Crashed) => {
                    self.watch.error = Some(tr.msg.job_crashed.to_string());
                }
            }
            running = job.is_running();
            if running {
                // The hits come without the mouse moving. Often enough to look
                // live, and only for as long as there can be new ones.
                ctx.request_repaint_after(WATCH_REPAINT);
            }
        }
        let log = (self.watch.job.as_ref()).map(|job| job.log());
        if log.as_ref().is_some_and(|log| !log.is_empty()) {
            self.refresh_watch_modules(running);
        }

        let mut open = true;
        let mut start = false;
        let mut stop = false;
        let mut copy_site: Option<String> = None;

        let max_size = ctx.screen_rect().shrink(24.0).size() - egui::vec2(16.0, 56.0);
        egui::Window::new(tr.watch_title)
            .open(&mut open)
            .resizable(true)
            .default_width(520.0)
            .default_height(420.0)
            .min_width(320.0)
            .min_height(240.0)
            .max_width(max_size.x)
            .max_height(max_size.y)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(tr.watch_purpose).weak());
                ui.add_space(4.0);

                // Address + access + width, disabled while a watch runs so the
                // target of the hits on screen cannot change under them.
                ui.add_enabled_ui(!running, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(tr.watch_addr);
                        ui.add(
                            egui::TextEdit::singleline(&mut self.watch.addr_input)
                                .desired_width(160.0)
                                .font(egui::TextStyle::Monospace),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr.watch_kind);
                        ui.selectable_value(
                            &mut self.watch.kind,
                            WatchKindChoice::Write,
                            tr.watch_kind_write,
                        );
                        ui.selectable_value(
                            &mut self.watch.kind,
                            WatchKindChoice::ReadWrite,
                            tr.watch_kind_readwrite,
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr.watch_width);
                        for choice in [
                            WidthChoice::B1,
                            WidthChoice::B2,
                            WidthChoice::B4,
                            WidthChoice::B8,
                        ] {
                            ui.selectable_value(&mut self.watch.width, choice, choice.label());
                        }
                    });
                });

                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if running {
                        if ui.button(tr.watch_stop).clicked() {
                            stop = true;
                        }
                        ui.label(egui::RichText::new(tr.watch_running).weak());
                    } else if ui.button(tr.watch_start).clicked() {
                        start = true;
                    }
                });

                if let Some(err) = &self.watch.error {
                    ui.add_space(2.0);
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }

                ui.separator();

                // The hit table. An address in no module, which JIT-compiled code
                // is, shows as bare hex.
                let modules = (self.watch.modules.as_ref()).map_or(&[][..], |(_, m)| m);

                match &log {
                    Some(log) if !log.is_empty() => {
                        ui.label(format!("{} {}", log.total(), tr.watch_total));
                        ui.add_space(2.0);
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            egui::Grid::new("watch-hits")
                                .num_columns(3)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong(tr.watch_hits_col);
                                    ui.strong(tr.watch_site_col);
                                    ui.strong(tr.watch_thread_col);
                                    ui.end_row();
                                    for hit in log.hits() {
                                        ui.monospace(format!("{}", hit.hits));
                                        let site = describe_code_address(hit.rip, modules);
                                        if ui
                                            .add(
                                                egui::Label::new(
                                                    egui::RichText::new(&site).monospace(),
                                                )
                                                .sense(egui::Sense::click()),
                                            )
                                            .on_hover_text(tr.watch_add_note)
                                            .clicked()
                                        {
                                            copy_site = Some(site);
                                        }
                                        ui.monospace(format!("{}", hit.thread_id));
                                        ui.end_row();
                                    }
                                });
                        });
                    }
                    Some(_) => {
                        ui.label(egui::RichText::new(tr.watch_empty).weak());
                    }
                    None => {}
                }

                // At most four watches exist in hardware; today the panel arms
                // one at a time, and this note is where a future multi-watch UI
                // will hang. Kept as a constant reference so the ceiling is not
                // re-hardcoded elsewhere.
                let _ = MAX_WATCHPOINTS;
            });

        if start {
            self.start_watch();
        }
        if stop {
            self.stop_watch();
        }
        if let Some(site) = copy_site {
            ctx.copy_text(site);
        }
        // Closing the window ends the watch: a debugger attached to a game the
        // user has dismissed from view is exactly what should not linger.
        if !open {
            self.watch.show = false;
            self.watch.job = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_memory::TestMemory;
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const BASE: u64 = 0x10_000;

    /// An app whose watch has seen three hits, and goes on until it is stopped.
    /// The flag says that it has let go of the game.
    fn watching(ctx: &egui::Context) -> (GameGeneApp, Arc<TestMemory>, Arc<AtomicBool>) {
        let mem = Arc::new(TestMemory::new(BASE, 4096));
        let mut app = GameGeneApp::with_context(ctx);
        app.attached(mem.clone(), 1, "game.exe".into());
        app.open_watch_at(BASE);
        let detached = Arc::new(AtomicBool::new(false));
        let flag = detached.clone();
        app.watch.job = Some(WatchJob::spawn(move |control, log| {
            for rip in [BASE + 8, BASE + 8, BASE + 64] {
                log.lock().unwrap().record(rip, 7);
            }
            while !control.is_stopped() {
                std::thread::sleep(Duration::from_millis(1));
            }
            flag.store(true, Ordering::SeqCst);
            WatchEnd::Stopped
        }));
        let job = app.watch.job.as_ref().unwrap();
        while job.log().total() < 3 {
            std::thread::sleep(Duration::from_millis(1));
        }
        (app, mem, detached)
    }

    /// One frame, well after the one before but within the time of a click.
    fn draw(
        ctx: &egui::Context,
        app: &mut GameGeneApp,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(ctx.input(|i| i.time) + 0.4),
            events,
            ..Default::default()
        };
        ctx.run(input, |ctx| app.watch_window(ctx))
    }

    /// The same; returns how soon the window asks for the next frame.
    fn frame(ctx: &egui::Context, app: &mut GameGeneApp, events: Vec<egui::Event>) -> Duration {
        let out = draw(ctx, app, events);
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay
    }

    /// Closing the window ends the watch — a debugger must not stay attached to
    /// a game the user has dismissed from view.
    #[test]
    fn closing_the_watch_window_detaches_from_the_game() {
        let ctx = egui::Context::default();
        let (mut app, _, detached) = watching(&ctx);
        frame(&ctx, &mut app, vec![]);
        frame(&ctx, &mut app, vec![]);
        // The close button is a cross: the highest of the slanted lines.
        let shapes = draw(&ctx, &mut app, vec![]).shapes;
        let slanted = shapes.iter().filter_map(|s| match s.shape {
            egui::Shape::LineSegment { points: [a, b], .. } if a.x != b.x && a.y != b.y => {
                Some(a + (b - a) / 2.0)
            }
            _ => None,
        });
        let pos = (slanted.min_by(|a, b| a.y.total_cmp(&b.y))).expect("no close button");
        assert!(app.watch.job.is_some() && !detached.load(Ordering::SeqCst));

        frame(&ctx, &mut app, vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            let press = egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            };
            frame(&ctx, &mut app, vec![press]);
        }
        assert!(!app.watch.show, "the click at {pos} closed nothing");
        assert!(app.watch.job.is_none());
        assert!(detached.load(Ordering::SeqCst));
    }

    /// A watch that had ended kept the whole app drawing at full speed, and
    /// every one of those frames listed all of the game's modules.
    #[test]
    fn the_window_is_at_rest_once_the_watch_has_ended() {
        let ctx = egui::Context::default();
        let (mut app, mem, detached) = watching(&ctx);
        mem.take_listings();
        for _ in 0..20 {
            frame(&ctx, &mut app, vec![]);
        }
        assert!(frame(&ctx, &mut app, vec![]) <= WATCH_REPAINT);
        assert!((1..10).contains(&mem.take_listings()));

        app.stop_watch();
        while !detached.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        while app.watch.job.as_ref().unwrap().is_running() {
            frame(&ctx, &mut app, vec![]);
        }
        mem.take_listings();
        frame(&ctx, &mut app, vec![]);
        assert!(frame(&ctx, &mut app, vec![]) > Duration::from_secs(60));
        assert_eq!(mem.take_listings(), 0);
        // What it found is still there to read.
        assert_eq!(app.watch.job.as_ref().unwrap().log().hits().len(), 2);
        assert_eq!(app.watch.error, None);
    }

    #[test]
    fn a_watch_that_breaks_down_says_so_once() {
        let ctx = egui::Context::default();
        let (mut app, ..) = watching(&ctx);
        app.watch.job = Some(WatchJob::spawn(|_, _| panic!("a test of a crash")));
        while app.watch.error.is_none() {
            frame(&ctx, &mut app, vec![]);
        }
        assert_eq!(app.watch.error.as_deref(), Some(app.tr().msg.job_crashed));
        // A message that comes later is not written over by the old one.
        app.watch.error = Some("later".into());
        frame(&ctx, &mut app, vec![]);
        assert_eq!(app.watch.error.as_deref(), Some("later"));
    }

    /// The message was the caption of the box, "Address (hex)", and an address
    /// copied with its `0x` counted as wrong.
    #[test]
    fn an_address_may_start_with_0x_and_a_wrong_one_is_explained() {
        let ctx = egui::Context::default();
        let (mut app, ..) = watching(&ctx);
        app.watch.job = None;
        for bad in ["", "0x", "gold", "0x1_000", "+10", "12345678123456789"] {
            app.watch.addr_input = bad.into();
            app.start_watch();
            assert!(app.watch.job.is_none(), "{bad:?} was taken");
            assert_eq!(app.watch.error.as_deref(), Some(app.tr().msg.need_address));
        }
        for good in ["10040", " 0x10040 ", "0X10040"] {
            assert_eq!(parse_address(good), Some(0x10040));
        }
    }
}
