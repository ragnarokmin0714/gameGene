//! The array / structure window: stride detection, the record grid, and
//! fill / bulk write.

use super::*;

impl GameGeneApp {
    /// Parse the array base-address input (hex) into `struct_base`.
    fn struct_parse_base(&mut self) -> bool {
        let s = self.dissect.base_input.trim().trim_start_matches("0x");
        match u64::from_str_radix(s, 16) {
            Ok(a) => {
                self.dissect.base = a;
                true
            }
            Err(_) => {
                self.status = self.tr().msg.arr_need_address.into();
                false
            }
        }
    }

    /// Auto-detect the record size at the base address and infer its fields.
    pub(super) fn struct_detect(&mut self) {
        if !self.struct_parse_base() {
            return;
        }
        let Some(src) = self.source.as_deref() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        match dissect(src, self.dissect.base, StrideOptions::default()) {
            Some(d) => {
                self.dissect.stride = d.stride;
                self.dissect.stride_input = d.stride.to_string();
                self.dissect.fields = d.fields;
                self.status =
                    (self.tr().msg.arr_found)(self.dissect.stride, self.dissect.fields.len());
            }
            None => {
                self.status = self.tr().msg.arr_not_found.into();
            }
        }
    }

    /// Re-infer fields for a manually-entered stride.
    fn struct_apply_stride(&mut self) {
        if !self.struct_parse_base() {
            return;
        }
        let opts = StrideOptions::default();
        // A record longer than the window is read, and typed, from nothing.
        let allowed = 4..=opts.window;
        let typed = self.dissect.stride_input.trim().parse::<usize>();
        let Some(stride) = typed.ok().filter(|s| allowed.contains(s)) else {
            self.status = (self.tr().msg.arr_bad_stride)(opts.window);
            return;
        };
        let Some(src) = self.source.as_deref() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        let mut buf = vec![0u8; opts.window];
        let got = read_prefix(src, self.dissect.base, &mut buf);
        buf.truncate(got);
        let records = (buf.len() / stride).max(1);
        self.dissect.stride = stride;
        self.dissect.fields = infer_fields(&buf, stride, records);
        self.status = (self.tr().msg.arr_found)(stride, self.dissect.fields.len());
    }

    /// Build the list of writes for the current fill settings, for preview.
    fn fill_preview(&mut self) {
        let tr = self.tr();
        if self.dissect.fields.is_empty() || self.dissect.stride < 4 {
            self.status = tr.msg.fill_no_array.into();
            return;
        }
        let idx = self.dissect.fill_field.min(self.dissect.fields.len() - 1);
        let field = self.dissect.fields[idx];
        let count = if self.dissect.fill_count == 0 {
            self.dissect.rows
        } else {
            self.dissect.fill_count
        };

        let plan = if self.dissect.fill_increment {
            if matches!(field.ty, ValueType::F32 | ValueType::F64) {
                self.status = tr.msg.fill_whole_only.into();
                return;
            }
            let Ok(start) = self.dissect.fill_value.trim().parse::<i64>() else {
                self.status = tr.msg.fill_bad_number.into();
                return;
            };
            let Ok(step) = self.dissect.fill_step.trim().parse::<i64>() else {
                self.status = tr.msg.fill_bad_number.into();
                return;
            };
            plan_increment(
                self.dissect.base,
                self.dissect.stride,
                field.offset,
                field.ty,
                start,
                step,
                count,
            )
        } else {
            let value = match parse_value(tr, field.ty, self.dissect.fill_value.trim()) {
                Ok(v) => v,
                Err(why) => {
                    self.status = why;
                    return;
                }
            };
            plan_fixed(
                self.dissect.base,
                self.dissect.stride,
                field.offset,
                &value,
                count,
            )
        };

        self.status = (tr.msg.fill_ready)(plan.len());
        self.dissect.fill_plan = plan;
    }

    /// Apply the previewed writes, backing up the original bytes for undo.
    fn fill_apply(&mut self) {
        let plan = std::mem::take(&mut self.dissect.fill_plan);
        if plan.is_empty() {
            self.status = self.tr().msg.fill_no_preview.into();
            return;
        }
        let Some(src) = self.source.as_deref() else {
            self.status = self.tr().msg.attach_first.into();
            self.dissect.fill_plan = plan;
            return;
        };
        let mut backup = Vec::with_capacity(plan.len());
        let mut written = 0usize;
        for (addr, bytes) in &plan {
            let mut orig = vec![0u8; bytes.len()];
            if src.read(*addr, &mut orig).unwrap_or(0) == bytes.len() {
                backup.push((*addr, orig));
            }
            if src.write(*addr, bytes).is_ok() {
                written += 1;
            }
        }
        self.dissect.fill_backup = backup;
        self.status = (self.tr().msg.fill_done)(written);
    }

    /// Restore the bytes backed up by the last [`fill_apply`].
    fn fill_undo(&mut self) {
        let backup = std::mem::take(&mut self.dissect.fill_backup);
        if backup.is_empty() {
            self.status = self.tr().msg.nothing_to_undo.into();
            return;
        }
        let Some(src) = self.source.as_deref() else {
            self.status = self.tr().msg.attach_first.into();
            self.dissect.fill_backup = backup;
            return;
        };
        let mut reverted = 0usize;
        for (addr, bytes) in &backup {
            if src.write(*addr, bytes).is_ok() {
                reverted += 1;
            }
        }
        self.status = (self.tr().msg.fill_undone)(reverted);
    }

    pub(super) fn struct_window(&mut self, ctx: &egui::Context) {
        if !self.dissect.show {
            return;
        }
        let tr = self.tr();
        let mut open = self.dissect.show;
        let mut detect = false;
        let mut apply = false;
        let mut add: Option<(u64, ValueType)> = None;
        let mut want_preview = false;
        let mut want_apply_fill = false;
        let mut want_undo_fill = false;

        // Same viewport clamp as the memory viewer: never let a persisted or
        // grown size push the frame (and its resize corner) off the app window.
        let max_size = ctx.screen_rect().shrink(24.0).size() - egui::vec2(16.0, 56.0);
        egui::Window::new(tr.arr_title)
            .open(&mut open)
            .resizable(true)
            .default_width(660.0)
            .default_height(460.0)
            .min_width(320.0)
            .min_height(240.0)
            .max_width(max_size.x)
            .max_height(max_size.y)
            .show(ctx, |ui| {
                // Fixed control bar; the body below scrolls independently. It
                // wraps at narrow widths so it can never poke past the frame.
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    bar_label(ui, "0x");
                    hinted(ui, &mut self.dissect.base_input, tr.mem_addr_hint, |t| {
                        control_edit(t, 120.0)
                    });
                    if ui.button(tr.arr_detect).clicked() {
                        detect = true;
                    }
                    ui.separator();
                    bar_label(ui, tr.arr_stride);
                    ui.add(control_edit(&mut self.dissect.stride_input, 56.0));
                    if ui.button(tr.arr_apply).clicked() {
                        apply = true;
                    }
                    bar_label(ui, tr.arr_rows);
                    ui.add(egui::DragValue::new(&mut self.dissect.rows).range(1..=128))
                        .on_hover_text(tr.arr_rows_hint);
                });
                ui.label(RichText::new(tr.arr_hint).weak());
                ui.separator();

                // No nested panels: the window stays a fixed viewport and the
                // body scrolls, so nothing spills past the frame.
                if self.dissect.fields.is_empty() || self.dissect.stride < 4 {
                    ui.label(RichText::new(tr.arr_none).weak());
                    return;
                }
                let src = self.source.as_deref();
                // Fill controls and the array grid share one scroll area, so
                // the window resizes cleanly and nothing spills outside it.
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Fill / bulk write, collapsed by default.
                        egui::CollapsingHeader::new(tr.fill_title).show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(tr.fill_field);
                                let cur =
                                    self.dissect.fill_field.min(self.dissect.fields.len() - 1);
                                let cur_f = self.dissect.fields[cur];
                                egui::ComboBox::from_id_source("fill_field")
                                    .selected_text(format!(
                                        "+{:X} {}",
                                        cur_f.offset,
                                        cur_f.ty.label()
                                    ))
                                    .show_ui(ui, |ui| {
                                        for i in 0..self.dissect.fields.len() {
                                            let f = self.dissect.fields[i];
                                            let lbl = format!("+{:X} {}", f.offset, f.ty.label());
                                            ui.selectable_value(
                                                &mut self.dissect.fill_field,
                                                i,
                                                lbl,
                                            );
                                        }
                                    });
                                ui.checkbox(&mut self.dissect.fill_increment, tr.fill_increment);
                            });
                            ui.horizontal(|ui| {
                                ui.label(if self.dissect.fill_increment {
                                    tr.fill_start
                                } else {
                                    tr.fill_value
                                });
                                ui.add(control_edit(&mut self.dissect.fill_value, 90.0));
                                if self.dissect.fill_increment {
                                    ui.label(tr.fill_step);
                                    ui.add(control_edit(&mut self.dissect.fill_step, 50.0));
                                }
                                ui.label(tr.fill_count);
                                ui.add(
                                    egui::DragValue::new(&mut self.dissect.fill_count)
                                        .range(0..=gamegene_core::fill::MAX_FILL),
                                );
                            });
                            ui.label(RichText::new(tr.fill_count_hint).weak());
                            ui.horizontal(|ui| {
                                if ui.button(tr.fill_preview_btn).clicked() {
                                    want_preview = true;
                                }
                                if ui
                                    .add_enabled(
                                        !self.dissect.fill_plan.is_empty(),
                                        egui::Button::new(tr.fill_apply_btn),
                                    )
                                    .clicked()
                                {
                                    want_apply_fill = true;
                                }
                                if ui
                                    .add_enabled(
                                        !self.dissect.fill_backup.is_empty(),
                                        egui::Button::new(tr.fill_undo_btn),
                                    )
                                    .clicked()
                                {
                                    want_undo_fill = true;
                                }
                            });
                            if !self.dissect.fill_plan.is_empty() {
                                ui.label(
                                    RichText::new(format!(
                                        "{} {}",
                                        self.dissect.fill_plan.len(),
                                        tr.fill_writes
                                    ))
                                    .weak(),
                                );
                                egui::ScrollArea::vertical()
                                    .id_source("fill_preview")
                                    .max_height(90.0)
                                    .show(ui, |ui| {
                                        for (addr, bytes) in self.dissect.fill_plan.iter().take(64)
                                        {
                                            let hex: String =
                                                bytes.iter().map(|b| format!("{b:02X} ")).collect();
                                            ui.monospace(format!(
                                                "{addr:012X}  {}",
                                                hex.trim_end()
                                            ));
                                        }
                                    });
                            }
                        });
                        if let Some(cell) = array_grid(ui, tr, src, &self.dissect) {
                            add = Some(cell);
                        }
                    });
            });

        if detect {
            self.struct_detect();
        }
        if apply {
            self.struct_apply_stride();
        }
        if let Some((addr, ty)) = add {
            // Don't add straight to the table — a cell click is easy to trigger
            // by accident. Open a confirmation with an editable label instead.
            self.cheats.pending_add = Some((addr, ty));
            self.cheats.pending_label = format!("Value {}", self.cheats.counter + 1);
        }
        if want_preview {
            self.fill_preview();
        }
        if want_apply_fill {
            self.fill_apply();
        }
        if want_undo_fill {
            self.fill_undo();
        }
        self.dissect.show = open;
    }
}

/// Width of one field in the grid. All are the same, so that the ones out of
/// view can be left out without moving the rest.
const CELL_WIDTH: f32 = 92.0;

/// The records around the base address, one a row; returns the cell that was
/// clicked. Only the cells in view are read and drawn: 257 rows of 128 fields
/// took 45 ms a frame.
fn array_grid(
    ui: &mut egui::Ui,
    tr: &i18n::Tr,
    src: Option<&dyn MemorySource>,
    array: &DissectPanel,
) -> Option<(u64, ValueType)> {
    let gap = ui.spacing().item_spacing;
    let height = ui.spacing().interact_size.y;
    let address_width = text_width(ui, "000000000000", egui::TextStyle::Monospace) + gap.x;
    let (cell, line) = (CELL_WIDTH + gap.x, height + gap.y);
    // `rows` records on each side of the base address, so that what comes before
    // it is in view too, below a line of headings.
    let back = array.rows as i64;
    let lines = 2 * array.rows + 2;
    let size = egui::vec2(
        address_width + cell * array.fields.len() as f32,
        line * lines as f32,
    );
    let (area, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    let view = ui.clip_rect().intersect(area);
    if !view.is_positive() {
        return None;
    }
    let within = |from: f32, to: f32, step: f32, count: usize| {
        let first = (from / step).max(0.0) as usize;
        first.min(count)..((to / step).max(0.0).ceil() as usize).min(count)
    };
    let shown_lines = within(
        view.top() - area.top(),
        view.bottom() - area.top(),
        line,
        lines,
    );
    let left = area.left() + address_width;
    let shown_fields = within(
        view.left() - left,
        view.right() - left,
        cell,
        array.fields.len(),
    );

    let mut clicked = None;
    for at in shown_lines {
        let top = area.top() + line * at as f32;
        let place = |x: f32, width: f32| {
            egui::Rect::from_min_size(egui::pos2(x, top), egui::vec2(width, height))
        };
        let record = at as i64 - 1 - back;
        let whole = place(area.left(), area.width()).expand2(egui::vec2(0.0, gap.y / 2.0));
        if at > 0 && record == 0 {
            let colour = ui.visuals().selection.bg_fill;
            ui.painter().rect_filled(whole, 2.0, colour);
        } else if at % 2 == 1 {
            let colour = ui.visuals().faint_bg_color;
            ui.painter().rect_filled(whole, 2.0, colour);
        }

        // Near the bottom or the top of the address space there is no record.
        let start = array
            .base
            .checked_add_signed(record.saturating_mul(array.stride as i64));
        let heading = match start {
            _ if at == 0 => RichText::new(tr.arr_addr).strong(),
            None => RichText::new("—").monospace(),
            Some(a) if record == 0 => RichText::new(format!("{a:012X}"))
                .monospace()
                .color(ui.visuals().hyperlink_color)
                .strong(),
            Some(a) => RichText::new(format!("{a:012X}")).monospace(),
        };
        in_cell(ui, place(area.left(), address_width - gap.x), heading);

        for i in shown_fields.clone() {
            let f = array.fields[i];
            let rect = place(left + cell * i as f32, CELL_WIDTH);
            if at == 0 {
                let text = format!("+{:X} {}", f.offset, f.ty.label());
                in_cell(ui, rect, RichText::new(text).strong());
                continue;
            }
            let Some(addr) = start.and_then(|a| a.checked_add(f.offset as u64)) else {
                continue;
            };
            let full = src
                .and_then(|s| read_value(s, addr, f.ty))
                .map(|v| v.display())
                .unwrap_or_else(|| "—".into());
            // Long values (floats with many decimals) are cut to fit the cell;
            // the full value shows on hover.
            let resp = ui.put(rect, egui::Button::new(short_value(&full, 10)).small());
            if resp.clicked() {
                clicked = Some((addr, f.ty));
            }
            resp.on_hover_ui(|ui| {
                ui.label(format!("{addr:#014X}\n{full} — {}", tr.arr_cell_hint));
            });
        }
    }
    clicked
}

/// Text at the left of a cell, cut to fit.
fn in_cell(ui: &mut egui::Ui, rect: egui::Rect, text: RichText) {
    let mut cell = ui.child_ui(rect, egui::Layout::left_to_right(egui::Align::Center), None);
    cell.add(egui::Label::new(text).truncate());
}

#[cfg(test)]
mod tests {
    use super::super::test_memory::TestMemory;
    use super::*;
    use egui::epaint::Shape;

    const BASE: u64 = 0x10_000;

    fn array_app(ctx: &egui::Context, mem: Arc<TestMemory>, at: u64) -> GameGeneApp {
        let mut app = GameGeneApp::with_context(ctx);
        app.attached(mem, 1, "game.exe".into());
        app.dissect.show = true;
        app.dissect.base = at;
        app.dissect.base_input = format!("{at:X}");
        app
    }

    /// One frame; returns the texts drawn and where they are.
    fn frame(
        ctx: &egui::Context,
        app: &mut GameGeneApp,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Rect)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1000.0, 700.0),
            )),
            events,
            ..Default::default()
        };
        let shapes = ctx.run(input, |ctx| app.struct_window(ctx)).shapes;
        let text = |s: egui::epaint::ClippedShape| match s.shape {
            Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect())),
            _ => None,
        };
        shapes.into_iter().filter_map(text).collect()
    }

    fn wheel(over: egui::Pos2, delta: egui::Vec2) -> Vec<egui::Event> {
        vec![
            egui::Event::PointerMoved(over),
            egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point,
                delta,
                modifiers: Default::default(),
            },
        ]
    }

    #[test]
    fn only_the_cells_in_view_are_read_and_all_can_be_reached() {
        let ctx = egui::Context::default();
        let mem = Arc::new(TestMemory::new(BASE, 1 << 18));
        let at = BASE + 512 * 200;
        // The last field of the last record.
        let far = at + 512 * 128 + 127 * 4;
        mem.mem.poke(far, &77_777i32.to_le_bytes());
        let mut app = array_app(&ctx, mem.clone(), at);
        app.dissect.stride = 512;
        app.dissect.rows = 128;
        app.dissect.fields = (0..128)
            .map(|i| Field {
                offset: i * 4,
                ty: ValueType::I32,
            })
            .collect();

        for _ in 0..3 {
            frame(&ctx, &mut app, vec![]);
        }
        mem.take_reads();
        let texts = frame(&ctx, &mut app, vec![]);
        let reads = mem.take_reads();
        assert!((20..600).contains(&reads), "{reads} reads for one frame");
        let first = (texts.iter().find(|(t, _)| t == "+0 Int32")).expect("no heading");

        let over = first.1.center();
        let mut texts = Vec::new();
        for _ in 0..40 {
            texts = frame(
                &ctx,
                &mut app,
                wheel(over, egui::vec2(-20_000.0, -20_000.0)),
            );
        }
        let cell = (texts.iter().find(|(t, _)| t == "77777"))
            .unwrap_or_else(|| panic!("the last cell is not in view: {texts:?}"));

        // A click takes the address that belongs to the cell.
        let pos = cell.1.center();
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
        assert!(app.cheats.pending_add == Some((far, ValueType::I32)));
    }

    /// Windows refuses a read that runs past the end of a region as a whole, and
    /// every field was then taken for an Int32.
    #[test]
    fn fields_are_told_apart_close_to_the_end_of_a_region() {
        let ctx = egui::Context::default();
        let mem = Arc::new(TestMemory::new(BASE, 8192));
        let at = BASE + 4096;
        for i in 0..64u64 {
            let record = at + 16 * i;
            mem.mem.poke(record, &(i as i32 + 1).to_le_bytes());
            mem.mem.poke(record + 4, &(1.5 + i as f32).to_le_bytes());
        }
        let mut app = array_app(&ctx, mem, at);
        app.dissect.stride_input = "16".into();
        app.struct_apply_stride();
        assert_eq!(app.dissect.fields[1].ty, ValueType::F32);
    }

    #[test]
    fn a_record_longer_than_what_is_read_is_refused() {
        let ctx = egui::Context::default();
        let mem = Arc::new(TestMemory::new(BASE, 1 << 16));
        let mut app = array_app(&ctx, mem, BASE);
        for bad in ["3", "8193", "40960", "x"] {
            app.dissect.stride_input = bad.into();
            app.struct_apply_stride();
            assert!(app.dissect.fields.is_empty(), "{bad} was taken");
            assert!(app.status.contains("8192"), "{}", app.status);
        }
        app.dissect.stride_input = "8192".into();
        app.struct_apply_stride();
        assert_eq!(app.dissect.stride, 8192);
    }
}
