//! The memory viewer window: hex grid, value inspector, and writes.

use super::*;

/// Bytes per row of the hex grid.
const HEX_ROW_BYTES: u64 = 16;
/// Bytes the grid shows at once (16 rows).
const HEX_PAGE_BYTES: u64 = HEX_ROW_BYTES * 16;
/// Wheel travel (points) that steps the view one row. Roughly one notch on a
/// mouse wheel; a trackpad's smaller deltas accumulate until they reach it.
const HEX_SCROLL_STEP: f32 = 20.0;

impl GameGeneApp {
    /// Open the memory viewer focused on `a` (row-aligned, byte selected).
    pub(super) fn open_hex_at(&mut self, a: u64) {
        self.hex.show = true;
        let focus = focus_on(a);
        self.hex.addr = focus.window;
        self.hex.sel = Some(focus.selected);
        self.hex.addr_input = format!("{a:X}");
    }

    /// [`open_hex_at`](Self::open_hex_at) a value of a known type, which is then
    /// the one to write or add.
    pub(super) fn open_hex_as(&mut self, a: u64, ty: ValueType) {
        self.open_hex_at(a);
        self.hex.write_type = ty;
    }

    /// Move the selected byte with the arrow keys, scrolling the window when the
    /// selection would leave it.
    ///
    /// Skipped while a text field has focus (`wants_keyboard_input`) or a
    /// shortcut is being re-bound, so typing an address never also walks the
    /// grid.
    fn hex_keyboard_nav(&mut self, ctx: &egui::Context) {
        let Some(sel) = self.hex.sel else { return };
        if ctx.wants_keyboard_input() || self.capturing.is_some() {
            return;
        }
        let step = ctx.input(|i| {
            let mut d: i64 = 0;
            if i.key_pressed(egui::Key::ArrowLeft) {
                d -= 1;
            }
            if i.key_pressed(egui::Key::ArrowRight) {
                d += 1;
            }
            if i.key_pressed(egui::Key::ArrowUp) {
                d -= HEX_ROW_BYTES as i64;
            }
            if i.key_pressed(egui::Key::ArrowDown) {
                d += HEX_ROW_BYTES as i64;
            }
            if i.key_pressed(egui::Key::PageUp) {
                d -= HEX_PAGE_BYTES as i64;
            }
            if i.key_pressed(egui::Key::PageDown) {
                d += HEX_PAGE_BYTES as i64;
            }
            d
        });
        if step == 0 {
            return;
        }
        let next = if step < 0 {
            sel.saturating_sub(step.unsigned_abs())
        } else {
            sel.saturating_add(step as u64)
        };
        // Moving away abandons a half-typed byte rather than completing it
        // somewhere the user is no longer looking.
        self.hex.nibble = None;
        self.select_byte(next);
    }

    /// Select `addr`, scrolling the window by whole rows if it would fall
    /// outside — so the grid stays row-aligned and the address column keeps its
    /// familiar step.
    fn select_byte(&mut self, addr: u64) {
        self.hex.sel = Some(addr);
        if addr < self.hex.addr {
            let rows = (self.hex.addr - addr).div_ceil(HEX_ROW_BYTES);
            self.hex.addr = self.hex.addr.saturating_sub(rows * HEX_ROW_BYTES);
        } else if addr >= self.hex.addr + HEX_PAGE_BYTES {
            let rows = (addr - (self.hex.addr + HEX_PAGE_BYTES)).div_ceil(HEX_ROW_BYTES) + 1;
            self.hex.addr = self.hex.addr.saturating_add(rows * HEX_ROW_BYTES);
        }
    }

    /// Type hex digits straight over the selected cell.
    ///
    /// Two digits make a byte and the byte is written immediately — the same
    /// feel as Cheat Engine's memory view. Run **before** the window's read, so
    /// the grid, the ASCII gutter and the inspector above all render from
    /// memory as it stands *after* the edit; doing it during the grid would
    /// leave the inspector a frame behind, showing the value the user just
    /// replaced.
    fn hex_type_edit(&mut self, ctx: &egui::Context) {
        let Some(sel) = self.hex.sel else { return };
        if !self.hex.typing || ctx.wants_keyboard_input() || self.capturing.is_some() {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.hex.nibble = None;
            return;
        }
        // Text events rather than key codes: they already account for keyboard
        // layout, shift state and the numpad.
        let typed: String = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Text(t) => Some(t.as_str()),
                    _ => None,
                })
                .collect()
        });
        // Track the cursor locally: typing fast enough to land two bytes in one
        // frame must write both, not drop the second.
        let mut cur = sel;
        for c in typed.chars() {
            let Some(digit) = c.to_digit(16) else {
                continue; // ignore anything that is not a hex digit
            };
            match self.hex.nibble.take() {
                None => self.hex.nibble = Some(digit as u8),
                Some(high) => {
                    self.write_byte(cur, (high << 4) | digit as u8);
                    // Advance like a hex editor, so a run of bytes can be typed
                    // without touching the mouse.
                    cur = cur.saturating_add(1);
                    self.select_byte(cur);
                }
            }
        }
    }

    /// Write one byte, remembering what was there for [`hex_undo`].
    fn write_byte(&mut self, addr: u64, byte: u8) {
        let tr = self.tr();
        let Some(src) = self.source.as_deref() else {
            self.status = tr.msg.attach_first.into();
            return;
        };
        let mut before = [0u8; 1];
        let had = src.read(addr, &mut before).ok().filter(|n| *n == 1);
        match src.write(addr, &[byte]) {
            Ok(()) => {
                if had.is_some() {
                    self.hex.undo = Some((addr, before[0]));
                }
                self.status = format!("{addr:#014X} = {byte:02X}");
            }
            // Read-only pages (code, mapped images) reject writes; say so rather
            // than leave the grid looking as though it took.
            Err(e) => self.status = (tr.msg.write_failed)(&mem_reason(tr, &e)),
        }
    }

    /// Put back the byte the last in-grid edit overwrote.
    pub(super) fn undo_byte(&mut self) {
        let Some((addr, byte)) = self.hex.undo.take() else {
            return;
        };
        let tr = self.tr();
        let Some(src) = self.source.as_deref() else {
            return;
        };
        match src.write(addr, &[byte]) {
            Ok(()) => self.status = (tr.msg.byte_restored)(addr, byte),
            Err(e) => self.status = (tr.msg.write_failed)(&mem_reason(tr, &e)),
        }
    }

    pub(super) fn hex_window(&mut self, ctx: &egui::Context) {
        if !self.hex.show {
            self.hex.typing = false;
            return;
        }
        self.hex_keyboard_nav(ctx);
        self.hex_type_edit(ctx);
        let tr = self.tr();
        let mut open = true;
        let mut new_sel = None;
        let mut do_write = None;
        let mut add_addr = None;
        let mut dissect_from = None;
        let mut grid_rect = None;
        let mut undo = false;

        // Window sizes persist in egui memory across restarts, so a size saved
        // by an old version (which auto-grew past the viewport) would otherwise
        // come back forever, with the bottom and the resize corner out of
        // reach. Clamp to the app window every frame.
        let max_size = ctx.screen_rect().shrink(24.0).size() - egui::vec2(16.0, 56.0);
        let window = egui::Window::new(tr.mem_title)
            .open(&mut open)
            .resizable(true)
            .default_width(560.0)
            .default_height(480.0)
            .min_width(300.0)
            .min_height(220.0)
            .max_width(max_size.x)
            .max_height(max_size.y)
            .show(ctx, |ui| {
                // The wheel means two different things in this window: over the
                // hex grid it walks the address space a row at a time (the grid
                // is a viewport onto memory, not a list), everywhere else it
                // scrolls the panel. Route it by where the pointer is, using the
                // grid rect drawn last frame, and switch the scroll area off
                // while it is over the grid so the two never both act. Handled
                // before the read below, so the grid painted this frame is the
                // one the wheel just asked for.
                let over_grid = ctx
                    .pointer_latest_pos()
                    .is_some_and(|p| self.hex.grid_rect.is_some_and(|r| r.contains(p)));
                if over_grid {
                    self.hex.scroll_accum += ui.input(|i| i.raw_scroll_delta.y);
                    // Positive delta is a scroll *up*, which reveals lower
                    // addresses — the row above the current top.
                    let rows = (self.hex.scroll_accum / HEX_SCROLL_STEP) as i64;
                    if rows != 0 {
                        self.hex.scroll_accum -= rows as f32 * HEX_SCROLL_STEP;
                        let bytes = rows.unsigned_abs() * HEX_ROW_BYTES;
                        self.hex.addr = if rows > 0 {
                            self.hex.addr.saturating_sub(bytes)
                        } else {
                            self.hex.addr.saturating_add(bytes)
                        };
                    }
                } else {
                    self.hex.scroll_accum = 0.0;
                }

                // Windowed read: only the visible 256 bytes, so this is cheap.
                // Best-effort, because the grid can be scrolled to a region
                // edge, where a single 256-byte read returns nothing at all and
                // the whole page would show as unreadable.
                let mut buf = [0u8; 256];
                let got = self
                    .source
                    .as_deref()
                    .map(|s| read_prefix(s, self.hex.addr, &mut buf))
                    .unwrap_or(0);

                // Fixed address bar; the body below scrolls independently. It
                // wraps at narrow widths so it can never poke past the frame.
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("0x");
                    hinted(ui, &mut self.hex.addr_input, tr.mem_addr_hint, |t| {
                        control_edit(t, 130.0)
                    });
                    if ui.button(tr.mem_goto).clicked() {
                        if let Some(a) = parse_address(&self.hex.addr_input) {
                            // Same navigation as a result double-click: move
                            // the window AND re-select, so the inspector
                            // follows the jump instead of lingering on the
                            // old (now off-window) address.
                            let focus = focus_on(a);
                            self.hex.addr = focus.window;
                            self.hex.sel = Some(focus.selected);
                        } else {
                            self.status = tr.msg.need_address.into();
                        }
                    }
                    if ui.button("- 256").clicked() {
                        self.hex.addr = self.hex.addr.saturating_sub(256);
                    }
                    if ui.button("+ 256").clicked() {
                        self.hex.addr = self.hex.addr.saturating_add(256);
                    }
                    ui.add_enabled_ui(self.hex.undo.is_some(), |ui| {
                        if ui
                            .button(tr.mem_undo)
                            .on_hover_text(tr.mem_undo_hint)
                            .clicked()
                        {
                            undo = true;
                        }
                    });
                });
                ui.separator();

                // Everything below the address bar shares one scroll area (no
                // nested panels), so the window stays a fixed viewport: the body
                // scrolls instead of spilling past the frame or jittering when a
                // live value changes width. The inspector sits at the top for
                // easy reach.
                egui::ScrollArea::both()
                    .auto_shrink([false, false])
                    .enable_scrolling(!over_grid)
                    .show(ui, |ui| {
                        ui.add_space(4.0);
                        if let Some(sel) = self.hex.sel {
                            ui.monospace(format!("@ {sel:#014X}"));
                            if let Some(off) = selected_offset(self.hex.addr, sel, got) {
                                // Show the raw bytes plus the common types (Int32,
                                // Float); "more" expands to every type. Long values
                                // (f64) truncate with the full value on hover, so
                                // they never blow out the panel width.
                                let more = self.hex.more;
                                let region = &buf[off..got];
                                egui::Grid::new("hex_interp")
                                    .num_columns(2)
                                    .striped(true)
                                    .show(ui, |ui| {
                                        let h = ui.spacing().interact_size.y;
                                        // Fixed-width value cell: a live value that
                                        // changes length must not reflow the grid and
                                        // shake the whole window left-right.
                                        let value_row =
                                            |ui: &mut egui::Ui, label: &str, val: &str| {
                                                ui.monospace(label);
                                                ui.allocate_ui_with_layout(
                                                    egui::vec2(220.0, h),
                                                    egui::Layout::left_to_right(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.add(
                                                            egui::Label::new(
                                                                RichText::new(val).monospace(),
                                                            )
                                                            .truncate(),
                                                        )
                                                        .on_hover_text(val);
                                                    },
                                                );
                                                ui.end_row();
                                            };

                                        let raw: String = region
                                            .iter()
                                            .take(8)
                                            .map(|b| format!("{b:02X} "))
                                            .collect();
                                        value_row(ui, tr.mem_raw, raw.trim_end());

                                        for (ty, v) in interpret(region) {
                                            let common =
                                                matches!(ty, ValueType::I32 | ValueType::F32);
                                            if more || common {
                                                value_row(ui, ty.label(), &v.display());
                                            }
                                        }
                                    });
                                let label = if more { tr.mem_less } else { tr.mem_more };
                                if ui.button(label).clicked() {
                                    self.hex.more = !more;
                                }
                            }
                            ui.horizontal(|ui| {
                                egui::ComboBox::from_id_source("hexwt")
                                    .selected_text(self.hex.write_type.label())
                                    .show_ui(ui, |ui| {
                                        for t in ValueType::ALL {
                                            ui.selectable_value(
                                                &mut self.hex.write_type,
                                                t,
                                                t.label(),
                                            );
                                        }
                                    });
                                hinted(ui, &mut self.hex.write_text, tr.set_hint, |t| {
                                    control_edit(t, 110.0)
                                });
                                if ui.button(tr.mem_write).clicked() {
                                    do_write = Some(sel);
                                }
                                if ui.button(tr.add_table).clicked() {
                                    add_addr = Some(sel);
                                }
                                if ui.button(tr.arr_dissect).clicked() {
                                    dissect_from = Some(sel);
                                }
                            });
                        } else {
                            ui.label(RichText::new(tr.mem_pick_hint).weak());
                        }
                        ui.add_space(4.0);
                        ui.separator();
                        ui.add_space(2.0);

                        // Hex/ASCII grid, in the same scroll area as the inspector.
                        let grid = egui::Grid::new("hexgrid")
                            .spacing([3.0, 2.0])
                            .show(ui, |ui| {
                                for row in 0..16usize {
                                    let row_addr = self.hex.addr + (row * 16) as u64;
                                    ui.monospace(format!("{row_addr:012X}"));
                                    for col in 0..16usize {
                                        let i = row * 16 + col;
                                        let addr = self.hex.addr + i as u64;
                                        if i < got {
                                            let selected = self.hex.sel == Some(addr);
                                            // A half-typed byte shows its first
                                            // digit and a placeholder, so it is
                                            // obvious the cell is mid-edit and
                                            // nothing has been written yet.
                                            let text = match self.hex.nibble {
                                                Some(high) if selected => {
                                                    format!("{high:X}_")
                                                }
                                                _ => format!("{:02X}", buf[i]),
                                            };
                                            if ui
                                                .selectable_label(selected, text)
                                                .on_hover_text(tr.mem_edit_hint)
                                                .clicked()
                                            {
                                                new_sel = Some(addr);
                                            }
                                        } else {
                                            ui.monospace("··");
                                        }
                                    }
                                    let ascii: String = (0..16)
                                        .map(|col| {
                                            let i = row * 16 + col;
                                            if i < got {
                                                ascii_char(buf[i])
                                            } else {
                                                ' '
                                            }
                                        })
                                        .collect();
                                    ui.monospace(ascii);
                                    ui.end_row();
                                }
                            });
                        grid_rect = Some(grid.response.rect);
                    });
            });

        if let Some(at) =
            ctx.input(|i| i.pointer.press_origin().filter(|_| i.pointer.any_pressed()))
        {
            let own = window.map(|w| w.response.layer_id);
            self.hex.typing = own.is_some() && ctx.layer_id_at(at) == own;
        }

        // Remember where the grid landed, for next frame's wheel routing. A
        // closed or scrolled-away grid clears it, so the wheel goes back to
        // scrolling the panel.
        self.hex.grid_rect = grid_rect;
        if undo {
            self.undo_byte();
        }
        if let Some(addr) = do_write {
            self.hex_write_at(addr);
        }
        // The write box acts after this frame's read, so without a repaint the
        // inspector above would spend a frame showing the value just replaced.
        // (Typed edits run before the read and are already consistent.)
        if undo || do_write.is_some() {
            ctx.request_repaint();
        }
        if let Some(a) = new_sel {
            // Clicking elsewhere abandons a half-typed byte, same as arrowing
            // away from it.
            self.hex.nibble = None;
            self.hex.sel = Some(a);
        }
        if let Some(addr) = add_addr {
            self.add_to_table(addr, self.hex.write_type);
        }
        if let Some(addr) = dissect_from {
            self.dissect.show = true;
            self.dissect.base = addr;
            self.dissect.base_input = format!("{addr:X}");
            self.struct_detect();
        }
        self.hex.show = open;
    }

    fn hex_write_at(&mut self, addr: u64) {
        let tr = self.tr();
        let value = match parse_value(tr, self.hex.write_type, &self.hex.write_text) {
            Ok(v) => v,
            Err(why) => {
                self.status = why;
                return;
            }
        };
        match self.source.as_deref() {
            Some(src) => match src.write(addr, &value.to_le_bytes()) {
                Ok(()) => self.status = (tr.msg.wrote)(&value.display(), addr),
                Err(e) => self.status = (tr.msg.write_failed)(&mem_reason(tr, &e)),
            },
            None => self.status = tr.msg.attach_first.into(),
        }
    }
}
