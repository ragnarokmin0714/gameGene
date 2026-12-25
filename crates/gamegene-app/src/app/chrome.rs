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
                    let hotkey = crate::settings::Hotkey::from_parts(mods, key);
                    if !hotkey.is_no_typing() {
                        // It would fire in the middle of a name or a number. Wait
                        // for another one.
                        self.capture_refused = true;
                        return;
                    }
                    self.keys.set(action, hotkey);
                }
                self.capturing = None;
            }
            return; // don't also trigger actions while binding
        }

        let typing = ctx.wants_keyboard_input();
        for action in Action::ALL {
            let hotkey = self.keys.get(action);
            // Plain keys could be chosen up to 0.23.0-rc.7.
            if typing && !hotkey.is_no_typing() {
                continue;
            }
            if let Some(sc) = hotkey.to_shortcut() {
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

        let room = ctx.screen_rect().shrink(24.0).height() - 56.0;
        egui::Window::new(tr.settings)
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            // Both, so that a height remembered from another window size, or from
            // an older version, does not count.
            .min_height(room)
            .max_height(room)
            .show(ctx, |ui| {
                // As tall as what is in it, or as the room there is, and then it
                // scrolls.
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.strong(tr.scan);
                    ui.checkbox(&mut self.skip_read_only, tr.skip_read_only);
                    // Wraps to the shortcuts below it rather than setting the width.
                    ui.set_max_width(400.0);
                    ui.label(RichText::new(tr.skip_read_only_hint).weak());
                    ui.separator();
                    ui.strong(tr.sc_title);
                    if self.capturing.is_some() && self.capture_refused {
                        ui.colored_label(ui.visuals().error_fg_color, tr.sc_plain_key);
                    } else {
                        ui.label(RichText::new(tr.sc_hint).weak());
                    }
                    ui.add_space(4.0);
                    egui::Grid::new("shortcuts")
                        .num_columns(3)
                        .striped(true)
                        .spacing([12.0, 6.0])
                        .show(ui, |ui| {
                            for action in Action::ALL {
                                ui.label(action_label(tr, action));
                                if self.capturing == Some(action) {
                                    ui.colored_label(
                                        egui::Color32::from_rgb(0, 122, 255),
                                        tr.sc_press,
                                    );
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
            });

        if let Some(a) = start_capture {
            self.capturing = Some(a);
            self.capture_refused = false;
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

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2, Event, Rect};

    /// The last button of the settings is on screen as the window opens, and one
    /// turn of the wheel away in the smallest one.
    #[test]
    fn everything_in_the_settings_can_be_reached() {
        for lang in [Lang::En, Lang::ZhHant, Lang::Ja] {
            let ctx = egui::Context::default();
            let mut app = GameGeneApp::with_context(&ctx);
            (app.lang, app.show_settings) = (lang, true);
            let (skin, dark) = ThemeChoice::Light.resolve(false);
            theme::apply(&ctx, skin, dark);
            // In one go, as egui remembers a window's size.
            let (large, small) = (crate::DEFAULT_WINDOW, crate::MIN_WINDOW);
            for (size, scrolls) in [(small, true), (large, false), (small, true)] {
                let screen = Rect::from_min_size(egui::Pos2::ZERO, size.into());
                let mut shown = |events| {
                    let input = egui::RawInput {
                        screen_rect: Some(screen),
                        events,
                        ..Default::default()
                    };
                    let drawn = ctx.run(input, |ctx| app.settings_window(ctx)).shapes;
                    drawn.iter().any(|s| match &s.shape {
                        egui::Shape::Text(t) => {
                            let text = t.galley.rect.translate(t.pos.to_vec2());
                            t.galley.text() == lang.strings().sc_reset
                                && screen.intersect(s.clip_rect).contains_rect(text)
                        }
                        _ => false,
                    })
                };
                let mut last = false;
                for _ in 0..4 {
                    last = shown(vec![]);
                }
                if scrolls {
                    let middle =
                        ctx.memory(|m| m.area_rect(egui::Id::new(lang.strings().settings)));
                    let at = middle.map_or(pos2(200.0, 200.0), |r| r.center());
                    let wheel = Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, -400.0),
                        modifiers: Default::default(),
                    };
                    shown(vec![Event::PointerMoved(at)]);
                    shown(vec![wheel]);
                    for _ in 0..60 {
                        last = shown(vec![]);
                    }
                }
                assert!(last, "{} at {size:?}", lang.strings().sc_reset);
            }
        }
    }

    /// A letter on its own could be a shortcut, and then fired in the middle of
    /// a name or a number.
    #[test]
    fn a_key_that_is_typed_is_no_shortcut() {
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        let press = |app: &mut GameGeneApp, key, modifiers, in_a_box: bool| {
            let input = egui::RawInput {
                modifiers,
                events: vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers,
                }],
                ..Default::default()
            };
            let id = egui::Id::new("a box");
            if in_a_box {
                ctx.memory_mut(|m| m.request_focus(id));
            }
            let _ = ctx.run(input, |ctx| {
                app.handle_shortcuts(ctx);
                egui::CentralPanel::default().show(ctx, |ui| {
                    ui.add(egui::TextEdit::singleline(&mut String::new()).id(id));
                });
            });
        };
        let none = egui::Modifiers::NONE;
        app.capturing = Some(Action::ToggleMemory);
        for (key, mods) in [(Key::M, none), (Key::M, egui::Modifiers::SHIFT)] {
            press(&mut app, key, mods, false);
            assert!(app.capturing.is_some(), "{key:?} was taken");
            assert!(app.capture_refused);
        }
        press(&mut app, Key::F8, none, false);
        assert!(app.capturing.is_none());
        assert_eq!(app.keys.get(Action::ToggleMemory).label(), "F8");
        press(&mut app, Key::F8, none, true);
        assert!(app.hex.show);

        // One chosen before that was refused works, but not while typing.
        let plain = crate::settings::Hotkey::from_parts(none, Key::M);
        app.keys.set(Action::ToggleMemory, plain);
        press(&mut app, Key::A, none, true);
        press(&mut app, Key::M, none, true);
        assert!(app.hex.show, "it fired in a text box");
        ctx.memory_mut(|m| m.surrender_focus(egui::Id::new("a box")));
        press(&mut app, Key::A, none, false);
        press(&mut app, Key::M, none, false);
        assert!(!app.hex.show);
    }
}
