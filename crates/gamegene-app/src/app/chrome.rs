//! App chrome: the top bar, the settings window, and keyboard shortcuts.

use super::*;

impl GameGeneApp {
    /// Capture a key when re-binding, otherwise fire any matching shortcut.
    pub(super) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if let Some(action) = self.capturing {
            // Bind the first non-modifier key pressed; Esc cancels.
            let captured = ctx.input(|i| {
                Key::ALL
                    .iter()
                    .find(|k| i.key_pressed(**k))
                    .map(|k| (i.modifiers, *k))
            });
            if let Some((mods, key)) = captured {
                if key != Key::Escape {
                    self.keys
                        .set(action, crate::settings::Hotkey::from_parts(mods, key));
                }
                self.capturing = None;
            }
            return; // don't also trigger actions while binding
        }

        for action in Action::ALL {
            if let Some(sc) = self.keys.get(action).to_shortcut() {
                if ctx.input_mut(|i| i.consume_shortcut(&sc)) {
                    self.run_action(action);
                }
            }
        }
    }

    /// Perform a shortcut action (also usable from buttons).
    fn run_action(&mut self, action: Action) {
        match action {
            Action::DetectGame => {
                if let Some(fg) = self.attach.last_foreground.clone() {
                    self.attach.selected_pid = Some(fg.pid);
                    self.attach_to(fg.pid, fg.name);
                }
            }
            Action::Attach => {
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
            Action::Save => self.save_table(),
            Action::Load => self.load_table(),
            Action::ToggleMemory => self.hex.show = !self.hex.show,
            Action::FirstScan => {
                if self.scan.session.is_none() {
                    self.do_first_scan();
                }
            }
            Action::NextScan => {
                if self.scan.session.is_some() {
                    self.do_next_scan();
                }
            }
            Action::ResetScan => self.reset_scan(),
        }
    }

    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            // A shortcut can only be changed while its row is on screen. Left
            // waiting for a key, the next one typed anywhere became the
            // shortcut, and until then none of the others worked.
            self.capturing = None;
            return;
        }
        let tr = self.tr();
        let mut open = self.show_settings;
        let mut start_capture = None;
        let mut reset = false;

        egui::Window::new(tr.settings)
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.strong(tr.sc_title);
                ui.label(RichText::new(tr.sc_hint).weak());
                ui.add_space(4.0);
                egui::Grid::new("shortcuts")
                    .num_columns(3)
                    .striped(true)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        for action in Action::ALL {
                            ui.label(action_label(tr, action));
                            if self.capturing == Some(action) {
                                ui.colored_label(egui::Color32::from_rgb(0, 122, 255), tr.sc_press);
                            } else {
                                ui.monospace(self.keys.get(action).label());
                            }
                            if ui.small_button(tr.sc_change).clicked() {
                                start_capture = Some(action);
                            }
                            ui.end_row();
                        }
                    });
                ui.separator();
                if ui.button(tr.sc_reset).clicked() {
                    reset = true;
                }
            });

        if let Some(a) = start_capture {
            self.capturing = Some(a);
        }
        if reset {
            self.keys = KeyBindings::default();
            self.capturing = None;
        }
        self.show_settings = open;
    }

    pub(super) fn top_bar(&mut self, ctx: &egui::Context) {
        let tr = self.tr();
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.heading(APP_NAME);
                ui.label(
                    RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                        .weak()
                        .small(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.toggle_value(&mut self.show_settings, tr.settings);
                    ui.toggle_value(&mut self.prefs.show, tr.prefs_view);
                    ui.toggle_value(&mut self.types.show, tr.types_view);
                    ui.toggle_value(&mut self.dissect.show, tr.arr_view);
                    ui.toggle_value(&mut self.hex.show, tr.mem_view);
                    let lang = self.lang;
                    egui::ComboBox::from_id_source("lang")
                        .selected_text(match self.lang {
                            Lang::En => "English",
                            Lang::ZhHant => "繁體中文",
                            Lang::Ja => "日本語",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.lang, Lang::En, "English");
                            ui.selectable_value(&mut self.lang, Lang::ZhHant, "繁體中文");
                            ui.selectable_value(&mut self.lang, Lang::Ja, "日本語");
                        });
                    if self.lang != lang {
                        // The message on screen is in the language just left.
                        self.status = (self.tr().msg.ready)(BACKEND_NAME);
                    }
                    egui::ComboBox::from_id_source("theme")
                        .selected_text(match self.theme {
                            ThemeChoice::System => tr.theme_system,
                            ThemeChoice::Light => tr.theme_light,
                            ThemeChoice::Dark => tr.theme_dark,
                            ThemeChoice::Warm => tr.theme_warm,
                            ThemeChoice::WarmDark => tr.theme_warm_dark,
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.theme,
                                ThemeChoice::System,
                                tr.theme_system,
                            );
                            ui.selectable_value(
                                &mut self.theme,
                                ThemeChoice::Light,
                                tr.theme_light,
                            );
                            ui.selectable_value(&mut self.theme, ThemeChoice::Dark, tr.theme_dark);
                            ui.selectable_value(&mut self.theme, ThemeChoice::Warm, tr.theme_warm);
                            ui.selectable_value(
                                &mut self.theme,
                                ThemeChoice::WarmDark,
                                tr.theme_warm_dark,
                            );
                        });
                    let attached = if self.source.is_some() {
                        RichText::new(format!("• {}", self.attach.name))
                            .color(egui::Color32::from_rgb(52, 199, 89))
                    } else {
                        RichText::new(tr.not_attached).weak()
                    };
                    ui.add(egui::Label::new(attached).truncate());

                    // Decoration goes last, in the room the controls leave:
                    // drawn first, it ended up underneath them.
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        let uptime = fmt_hms(self.started.elapsed());
                        for text in [tr.tagline.into(), format!("{}{uptime}", tr.uptime_prefix)] {
                            label_if_it_fits(ui, text);
                        }
                    });
                });
            });
            ui.add_space(4.0);
        });
        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(2.0);
            ui.label(&self.status);
            ui.add_space(2.0);
        });
    }
}

/// A weak label, or nothing when the row has no room left for all of it.
fn label_if_it_fits(ui: &mut egui::Ui, text: String) {
    let font = egui::TextStyle::Body.resolve(ui.style());
    let color = ui.visuals().weak_text_color();
    let galley = ui.fonts(|f| f.layout_no_wrap(text, font, color));
    if galley.size().x <= ui.available_width() {
        ui.label(galley);
    }
}

/// Label for an action in the shortcuts list, reusing the button strings.
fn action_label(tr: &i18n::Tr, action: Action) -> &'static str {
    match action {
        Action::DetectGame => tr.detect_game,
        Action::Attach => tr.attach,
        Action::Save => tr.save,
        Action::Load => tr.load,
        Action::ToggleMemory => tr.mem_view,
        Action::FirstScan => tr.first_scan,
        Action::NextScan => tr.next_scan,
        Action::ResetScan => tr.reset,
    }
}
