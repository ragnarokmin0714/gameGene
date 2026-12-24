//! The watchpoint window: pick an address, watch it, and list the code that
//! touches it.
//!
//! The engine is `gamegene_core::watch` (tested) and, on Windows, the debugger
//! loop in `gamegene_platform::watch_win`; the [`WatchJob`] on this panel owns
//! the worker thread. This file is just the panel: an address to watch, the
//! access kind and width, and a table of hit sites that the job folds each
//! frame. On a build without the backend the window still opens and explains
//! why nothing will be found — the panel is not compiled out.

use super::*;

use gamegene_core::watch::{
    describe_code_address, WatchKind, WatchRequest, WatchWidth, MAX_WATCHPOINTS,
};

use super::watch_job::WatchJob;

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

impl GameGeneApp {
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
            self.watch.error = Some(tr.not_attached.to_string());
            return;
        };
        let Ok(addr) = u64::from_str_radix(self.watch.addr_input.trim(), 16) else {
            self.watch.error = Some(tr.watch_addr.to_string());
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

        // Fold this frame's hits in, and surface a finished job's terminal
        // reason (unsupported build, attach failure) as the panel error.
        if let Some(job) = &mut self.watch.job {
            job.pump();
            match job.outcome() {
                None | Some(Ok("")) => {}
                Some(Ok(reason)) => self.watch.error = Some(reason.to_string()),
                Some(Err(_)) => {
                    self.watch.error = Some(self.lang.strings().msg.job_crashed.to_string());
                }
            }
            // A watch streams hits continuously; keep repainting so the table
            // updates without needing mouse movement.
            ctx.request_repaint();
        }

        let tr = self.tr();
        let mut open = true;
        let mut start = false;
        let mut stop = false;
        let mut copy_site: Option<String> = None;

        let running = self.watch.job.as_ref().is_some_and(|j| !j.is_finished());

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

                // The hit table. Modules come from the attached source so a
                // JIT address (no module) still shows as bare hex.
                let modules = self
                    .source
                    .as_ref()
                    .map(|s| s.modules())
                    .unwrap_or_default();

                match &self.watch.job {
                    Some(job) if !job.log().is_empty() => {
                        ui.label(format!("{} {}", job.seen(), tr.watch_total));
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
                                    for hit in job.log().hits() {
                                        ui.monospace(format!("{}", hit.hits));
                                        let site = describe_code_address(hit.rip, &modules);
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
