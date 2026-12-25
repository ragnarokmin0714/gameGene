//! The scan panel: single-value scan, group scan, find bytes/text, and the
//! shared results list.

use super::*;

impl GameGeneApp {
    /// Translate the current UI mode + inputs into a [`Compare`].
    fn build_compare(&self) -> Result<Compare, String> {
        let parse = |t: &str| parse_value(self.tr(), self.scan.value_type, t);
        Ok(match self.scan.mode {
            ScanMode::Exact => {
                let (ty, text) = (self.scan.value_type, &self.scan.value_text);
                Compare::shown_as(ty, text).map_err(|_| not_a_value(self.tr(), ty, text))?
            }
            ScanMode::GreaterThan => Compare::GreaterThan(parse(&self.scan.value_text)?),
            ScanMode::LessThan => Compare::LessThan(parse(&self.scan.value_text)?),
            ScanMode::Between => {
                let lo = parse(&self.scan.value_text)?;
                let hi = match self.scan.value2_text.trim() {
                    "" => plus_one(lo),
                    text => parse(text)?,
                };
                Compare::Between(lo, hi)
            }
            ScanMode::Unknown => Compare::Unknown,
            ScanMode::Changed => Compare::Changed,
            ScanMode::Unchanged => Compare::Unchanged,
            ScanMode::Increased => Compare::Increased,
            ScanMode::Decreased => Compare::Decreased,
        })
    }

    /// The comparison to scan with, or `None` after saying what is wrong with
    /// the inputs.
    fn compare_or_explain(&mut self) -> Option<Compare> {
        self.order_between_inputs();
        self.scan.value_missing =
            self.scan.mode.needs_value() && self.scan.value_text.trim().is_empty();
        if self.scan.value_missing {
            self.status = self.tr().need_value.into();
            return None;
        }
        self.build_compare().map_err(|e| self.status = e).ok()
    }

    /// Swap the two "between" inputs if they are the wrong way round, so
    /// "28…11" becomes "11…28".
    fn order_between_inputs(&mut self) {
        if self.scan.mode != ScanMode::Between {
            return;
        }
        let parse = |t: &str| ScanValue::parse(self.scan.value_type, t);
        if let (Ok(a), Ok(b)) = (parse(&self.scan.value_text), parse(&self.scan.value2_text)) {
            if a.as_f64() > b.as_f64() {
                std::mem::swap(&mut self.scan.value_text, &mut self.scan.value2_text);
            }
        }
    }

    /// What the empty upper "between" box shows in grey: the bound the scan
    /// uses if it stays empty.
    ///
    /// Shown, never filled in. A bound written into the box is still there when
    /// the lower one is retyped for the next scan: 30…31 became 50…31, was put
    /// in order, and searched 31…50.
    fn upper_hint(&self) -> String {
        match ScanValue::parse(self.scan.value_type, &self.scan.value_text) {
            Ok(lo) => {
                let hi = plus_one(lo).display();
                hi.strip_suffix(".0").unwrap_or(&hi).to_owned()
            }
            Err(_) => self.tr().value_hint.to_owned(),
        }
    }

    pub(super) fn do_first_scan(&mut self) {
        if self.scan.job.is_some() {
            return; // a scan is already running
        }
        let Some(src) = self.source.clone() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        let Some(compare) = self.compare_or_explain() else {
            return;
        };
        // Relative predicates need a previous scan; reject before spawning so
        // the error shows immediately rather than after a thread round-trip.
        if needs_previous(compare) {
            self.status = self.tr().msg.need_first_scan.into();
            return;
        }
        // A fresh scan starts from a fresh view; a display type left over from
        // the last hunt would silently re-interpret the new results.
        self.scan.display_as = None;
        self.status = self.tr().scanning.into();
        self.scan.job = Some(ScanJob::first(
            src,
            self.scan.value_type,
            compare,
            self.skip_read_only,
        ));
    }

    /// The range an exact scan for the float typed searches, to show beside it:
    /// `29.5…30.5` for 30. `None` for an integer, which is searched as typed.
    fn rounded_range(&self) -> Option<String> {
        if self.scan.mode != ScanMode::Exact {
            return None;
        }
        match Compare::shown_as(self.scan.value_type, &self.scan.value_text) {
            Ok(Compare::Between(lo, hi)) => Some(format!("{}…{}", lo.display(), hi.display())),
            _ => None,
        }
    }

    /// Drop the candidates and start over. Not while a scan runs: it would
    /// put its result back a moment later.
    pub(super) fn reset_scan(&mut self) {
        if self.scan.job.is_some() {
            return;
        }
        self.scan.session = None;
        self.scan.mode = ScanMode::Exact;
        self.scan.value_missing = false;
        self.scan.settle_left = 0;
        self.scan.settle_next = None;
        self.status = self.tr().msg.scan_reset.into();
    }

    pub(super) fn do_next_scan(&mut self) {
        if self.scan.job.is_some() {
            return;
        }
        let Some(compare) = self.compare_or_explain() else {
            return;
        };
        self.narrow_with(compare);
    }

    /// Pin a search hit open below the list: read a wide window around it and
    /// decode it the way the search did, so it can be read at length and copied.
    fn pin_find_hit(&mut self, addr: u64) {
        let Some(src) = self.source.as_deref() else {
            return;
        };
        let style = self
            .find
            .results
            .iter()
            .find(|h| h.addr == addr)
            .map_or(PreviewStyle::Text(TextEncoding::Utf8), |h| h.style);
        let bytes = read_context(src, addr, DETAIL_BYTES);
        self.find.pinned_text = preview(&bytes, style, DETAIL_CHARS);
        self.find.pinned = Some(addr);
    }

    /// The type the results list renders — and the type an entry added from it
    /// gets, so the cheat table's set-value box takes the number you can read
    /// (`3000`) and writes the bytes the game wants (`3000.0f`).
    pub(super) fn display_type(&self) -> ValueType {
        self.scan.display_as.unwrap_or(self.scan.value_type)
    }

    /// Turn the filter inputs into a [`ResultFilter`]. Unparsable or empty
    /// fields simply don't constrain anything, so a half-typed address never
    /// blanks the list — it just doesn't filter yet.
    fn build_result_filter(&self) -> ResultFilter {
        let hex = |t: &str| {
            let t = t.trim().trim_start_matches("0x").trim_start_matches("0X");
            (!t.is_empty()).then(|| u64::from_str_radix(t, 16).ok())?
        };
        // Bounds are typed as what the list is *showing*, so a filter reads in
        // the same units as the values next to it.
        let ty = self.display_type();
        let num = |t: &str| ScanValue::parse(ty, t.trim()).ok();
        let zero = ScanValue::parse(ty, "0").ok();
        ResultFilter {
            addr_min: hex(&self.scan.addr_min),
            addr_max: hex(&self.scan.addr_max),
            as_type: self.scan.display_as,
            value: match self.scan.filter_value {
                ValueFilter::Any => None,
                ValueFilter::Positive => zero.map(Compare::GreaterThan),
                ValueFilter::Negative => zero.map(Compare::LessThan),
                // Both bounds are needed for a range; with only one typed the
                // filter waits rather than guessing the other end.
                ValueFilter::Between => num(&self.scan.lo)
                    .zip(num(&self.scan.hi))
                    .map(|(lo, hi)| Compare::Between(lo, hi)),
            },
        }
    }

    /// The addresses the results list shows, and how many candidates pass
    /// `filter` in all.
    ///
    /// Kept until the filter or the candidates change: a filter has to look at
    /// every candidate, and an unknown-value scan has tens of millions, so doing
    /// it for each frame froze the window.
    pub(super) fn shown_results(&mut self, filter: ResultFilter) -> (Arc<[u64]>, usize) {
        let Some(session) = self.scan.session.as_ref() else {
            return (Arc::new([]), 0);
        };
        match &self.scan.shown {
            Some((f, addrs, count)) if *f == filter => (addrs.clone(), *count),
            _ => {
                let (matches, count) = if filter.is_active() {
                    session.filtered_matches(&filter)
                } else {
                    (session.display_matches(), session.len())
                };
                let addrs: Arc<[u64]> = matches.iter().map(|m| m.address).collect();
                self.scan.shown = Some((filter, addrs.clone(), count));
                (addrs, count)
            }
        }
    }

    /// The results filter row: an address window and a predicate on the value.
    /// Collapsed by default — it is a refinement, not part of the main flow.
    fn filter_bar(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        egui::CollapsingHeader::new(tr.filter_title)
            .id_source("result_filter")
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    bar_label(ui, tr.filter_addr);
                    bar_label(ui, "0x");
                    hinted(ui, &mut self.scan.addr_min, tr.filter_from, |t| {
                        control_edit(t, 110.0)
                    });
                    bar_label(ui, "…0x");
                    hinted(ui, &mut self.scan.addr_max, tr.filter_to, |t| {
                        control_edit(t, 110.0)
                    });
                });
                ui.horizontal_wrapped(|ui| {
                    bar_label(ui, tr.filter_value);
                    egui::ComboBox::from_id_source("filter_value")
                        .selected_text(match self.scan.filter_value {
                            ValueFilter::Any => tr.filter_any,
                            ValueFilter::Positive => tr.filter_pos,
                            ValueFilter::Negative => tr.filter_neg,
                            ValueFilter::Between => tr.m_between,
                        })
                        .show_ui(ui, |ui| {
                            for (v, label) in [
                                (ValueFilter::Any, tr.filter_any),
                                (ValueFilter::Positive, tr.filter_pos),
                                (ValueFilter::Negative, tr.filter_neg),
                                (ValueFilter::Between, tr.m_between),
                            ] {
                                ui.selectable_value(&mut self.scan.filter_value, v, label);
                            }
                        });
                    if self.scan.filter_value == ValueFilter::Between {
                        hinted(ui, &mut self.scan.lo, tr.value_hint, |t| {
                            control_edit(t, 90.0)
                        });
                        bar_label(ui, "…");
                        hinted(ui, &mut self.scan.hi, tr.value_hint, |t| {
                            control_edit(t, 90.0)
                        });
                    }
                    if ui.button(tr.filter_clear).clicked() {
                        self.scan.addr_min.clear();
                        self.scan.addr_max.clear();
                        self.scan.lo.clear();
                        self.scan.hi.clear();
                        self.scan.filter_value = ValueFilter::Any;
                    }
                });
                ui.label(RichText::new(tr.filter_note).weak());
            });
    }

    /// Whether there is a candidate set to narrow — including while a narrowing
    /// pass is in flight, which holds the session on the worker thread. Anything
    /// that asks "is a scan in progress?" must use this rather than
    /// `session.is_some()`, or it will see a false gap for the length of a scan.
    pub(super) fn narrowing(&self) -> bool {
        self.scan.session.is_some()
            || self
                .scan
                .job
                .as_ref()
                .is_some_and(|j| j.kind == JobKind::Next)
    }

    /// Narrow the current session with an explicit predicate, bypassing the mode
    /// combo. Used by the drop-fluctuating-values filter, which runs its own
    /// `Unchanged` passes without disturbing what the user has selected.
    fn narrow_with(&mut self, compare: Compare) {
        let Some(src) = self.source.clone() else {
            self.status = self.tr().msg.need_first_scan.into();
            return;
        };
        let Some(session) = self.scan.session.take() else {
            self.status = self.tr().msg.need_first_scan.into();
            return;
        };
        self.status = self.tr().narrowing.into();
        self.scan.job = Some(ScanJob::next(src, Box::new(session), compare));
    }

    /// Start the drop-fluctuating-values filter: several `Unchanged` narrowing
    /// passes spread over time, which removes candidates that keep moving on
    /// their own (timers, animation, physics, per-frame scratch) and leaves the
    /// ones sitting still. A single `Unchanged` scan compares two instants only,
    /// so a value that happens to be equal at both survives it; sampling
    /// repeatedly is what makes the filter stick.
    pub(super) fn start_settle_filter(&mut self) {
        if self.scan.session.is_none() || self.scan.job.is_some() {
            return;
        }
        self.scan.settle_left = SETTLE_PASSES;
        self.scan.settle_next = Some(Instant::now());
    }

    /// Drive the filter: one pass per interval, until the passes run out or the
    /// session is gone (narrowed to nothing, or reset under it).
    ///
    /// Order matters. A pass in flight has *taken* the session (see
    /// [`narrow_with`](Self::narrow_with)), so "no session" only means the run
    /// is over once no job is running too — testing it first stopped the filter
    /// dead after its first pass, which left the fluctuating values it exists to
    /// remove still in the list.
    pub(super) fn tick_settle_filter(&mut self) {
        match settle_step(
            self.scan.settle_left,
            self.scan.job.is_some(),
            self.scan.session.is_some(),
            self.scan.settle_next.is_none_or(|t| Instant::now() >= t),
        ) {
            SettleStep::Idle => {}
            SettleStep::Stop => {
                self.scan.settle_left = 0;
                self.scan.settle_next = None;
            }
            SettleStep::Run => {
                self.scan.settle_left -= 1;
                self.scan.settle_next =
                    Some(Instant::now() + Duration::from_millis(SETTLE_INTERVAL_MS));
                self.narrow_with(Compare::Unchanged);
                self.status = (self.tr().msg.settle_left)(self.scan.settle_left.into());
            }
        }
    }

    /// Poll a running scan; when it finishes, install the result (or discard it
    /// if the user cancelled) and clear the job. Called every frame from the
    /// update loop.
    pub(super) fn poll_scan_job(&mut self) {
        let Some(job) = self.scan.job.as_mut() else {
            return;
        };
        let cancelling = job.is_cancelling();
        let Some(done) = job.poll() else {
            return;
        };
        self.scan.job = None;
        // The only place a session is installed, so the only one where the list
        // on screen can go stale.
        self.scan.shown = None;
        let msg = &self.tr().msg;
        let Ok(done) = done else {
            // A narrowing pass took the candidates with it.
            self.scan.settle_left = 0;
            self.status = msg.job_crashed.into();
            return;
        };
        match done {
            JobDone::First(result) => {
                if cancelling {
                    self.status = msg.scan_cancelled.into();
                    return;
                }
                match result {
                    // No matches: nothing to narrow, so auto-reset (leave the
                    // session empty) — the next First scan is immediately usable.
                    Ok(s) if s.is_empty() && !s.truncated() => {
                        self.status = msg.first_none.into();
                    }
                    Ok(s) => {
                        self.status = if s.truncated() {
                            (msg.first_stopped)(s.len())
                        } else {
                            (msg.first_found)(s.len())
                        };
                        self.scan.session = Some(s);
                    }
                    Err(e) => self.status = scan_reason(self.tr(), &e),
                }
            }
            JobDone::Next { session, result } => {
                // Put the session back regardless; narrowing mutates it in place.
                let session = *session;
                if cancelling {
                    // Of a run of passes, all of it: the rest went on dropping
                    // candidates after *Cancel*.
                    self.scan.settle_left = 0;
                    self.scan.settle_next = None;
                    self.status = msg.scan_cancelled.into();
                    self.scan.session = Some(session);
                    return;
                }
                match result {
                    // Narrowed to nothing: auto-reset instead of leaving a dead,
                    // empty candidate set that can only be Reset by hand.
                    Ok(()) if session.is_empty() => {
                        self.status = msg.next_none.into();
                    }
                    Ok(()) => {
                        self.status = (msg.next_found)(session.len());
                        self.scan.session = Some(session);
                    }
                    Err(e) => {
                        self.status = scan_reason(self.tr(), &e);
                        self.scan.session = Some(session);
                    }
                }
            }
        }
    }

    /// Start a text or byte search on a background thread.
    fn do_find(&mut self) {
        if self.find.job.is_some() {
            return;
        }
        let Some(src) = self.source.clone() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        let query = self.find.query.trim();
        if query.is_empty() {
            return;
        }
        // Text runs both encodings and keeps whichever matched, so a game's
        // choice of string representation never has to be guessed.
        let passes = match self.find.mode {
            FindMode::Text => vec![
                (
                    text_pattern(query, TextEncoding::Utf8),
                    "UTF-8",
                    PreviewStyle::Text(TextEncoding::Utf8),
                ),
                (
                    text_pattern(query, TextEncoding::Utf16Le),
                    "UTF-16",
                    PreviewStyle::Text(TextEncoding::Utf16Le),
                ),
            ],
            FindMode::Aob => match parse_aob(query) {
                Ok(p) => vec![(p, "", PreviewStyle::Hex)],
                Err(_) => {
                    self.status = self.tr().msg.find_bad_bytes.into();
                    return;
                }
            },
        };

        self.status = self.tr().scanning.into();
        self.find.job = Some(FindJob::search(
            src,
            passes,
            gamegene_core::constants::MAX_RESULTS_DISPLAY,
        ));
    }

    /// Poll a running search; list what it found, or keep the old list if it
    /// was cancelled.
    pub(super) fn poll_find_job(&mut self) {
        let Some(job) = self.find.job.as_mut() else {
            return;
        };
        let cancelling = job.is_cancelling();
        let Some(done) = job.poll() else {
            return;
        };
        self.find.job = None;
        let msg = &self.tr().msg;
        let Ok(done) = done else {
            self.status = msg.job_crashed.into();
            return;
        };
        if cancelling {
            self.status = msg.scan_cancelled.into();
            return;
        }
        self.status = (msg.find_found)(done.hits.len());
        if done.counts.len() > 1 {
            // Naming the count per encoding is the quickest way to see that a
            // search "found nothing" only in the encoding you expected.
            let parts: Vec<String> = (done.counts.iter())
                .map(|(encoding, n)| format!("{encoding} {n}"))
                .collect();
            self.status += &format!(" — {}", parts.join(", "));
        }
        // The old pin points into the previous search's results; keeping it open
        // would show text unrelated to what is now listed.
        self.find.pinned = None;
        self.find.pinned_text.clear();
        self.find.results = done.hits;
    }

    /// Parse the group-scan query into typed queries (at least two), reporting
    /// problems in the status line.
    fn parse_group_values(&mut self) -> Option<Vec<GroupQuery>> {
        let queries = match parse_group_query(self.tr(), self.group.value_type, &self.group.query) {
            Ok(q) => q,
            Err(e) => {
                self.status = e;
                return None;
            }
        };
        if queries.len() < 2 {
            self.status = self.tr().msg.group_two.into();
            return None;
        }
        Some(queries)
    }

    /// Spawn a first group scan on a background thread — find where the values
    /// all occur within `group_span` bytes of each other.
    fn do_group_scan(&mut self) {
        if self.group.job.is_some() || self.group.scanned {
            return;
        }
        let Some(values) = self.parse_group_values() else {
            return;
        };
        let Some(src) = self.source.clone() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        self.status = self.tr().scanning.into();
        self.group.job = Some(GroupJob::first(
            src,
            values,
            self.group.span,
            gamegene_core::constants::MAX_RESULTS_DISPLAY,
            self.skip_read_only,
        ));
    }

    /// Narrow the previous group-scan hits with the values as they are *now*
    /// (change them in game first, then type the new numbers and rescan).
    fn do_group_rescan(&mut self) {
        if self.group.job.is_some() {
            return;
        }
        let Some(values) = self.parse_group_values() else {
            return;
        };
        let Some(src) = self.source.clone() else {
            self.status = self.tr().msg.attach_first.into();
            return;
        };
        self.status = self.tr().narrowing.into();
        self.group.job = Some(GroupJob::next(
            src,
            self.group.results.clone(),
            values,
            self.group.span,
        ));
    }

    /// Reset the group scan: drop results and re-enable first scan.
    fn reset_group_scan(&mut self) {
        self.group.results.clear();
        self.group.scanned = false;
        self.status = self.tr().msg.scan_reset.into();
    }

    /// Poll a running group scan; install what it found, or keep the list there
    /// is if it was cancelled or broke down.
    pub(super) fn poll_group_job(&mut self) {
        let Some(job) = self.group.job.as_mut() else {
            return;
        };
        let cancelling = job.is_cancelling();
        let Some(done) = job.poll() else {
            return;
        };
        self.group.job = None;
        let msg = &self.tr().msg;
        let done = match done {
            _ if cancelling => {
                self.status = msg.scan_cancelled.into();
                return;
            }
            Ok(done) => done,
            Err(_) => {
                self.status = msg.job_crashed.into();
                return;
            }
        };
        match done {
            GroupDone::First(hits, truncated) => {
                self.group.results = hits;
                // No matches: auto-reset (stay unlocked) so First scan is
                // immediately usable again, like the value scan.
                self.group.scanned = !self.group.results.is_empty();
                self.status = match self.group.results.len() {
                    0 => msg.first_none.into(),
                    n => (msg.first_found)(n),
                };
                // A value so common it exceeded the per-value sweep limit can
                // hide real groups; say so rather than let the user rescan a
                // silently incomplete result.
                if truncated {
                    self.status += &format!(" — {}", msg.group_too_common);
                }
            }
            GroupDone::Next(hits) => {
                self.group.results = hits;
                if self.group.results.is_empty() {
                    self.group.scanned = false; // narrowed to nothing → reset
                    self.status = msg.next_none.into();
                } else {
                    self.status = (msg.next_found)(self.group.results.len());
                }
            }
        }
    }

    pub(super) fn scan_panel(&mut self, ctx: &egui::Context) {
        let tr = self.tr();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.selectable_value(&mut self.scan_tab, ScanTab::Value, tr.tab_value);
                ui.selectable_value(&mut self.scan_tab, ScanTab::Group, tr.tab_group);
                ui.selectable_value(&mut self.scan_tab, ScanTab::Find, tr.tab_find);
            });
            ui.separator();

            // Each search kind owns a tab; the single-value scan is the body of
            // this function.
            match self.scan_tab {
                ScanTab::Group => {
                    self.group_tab(ui);
                    return;
                }
                ScanTab::Find => {
                    self.find_tab(ui);
                    return;
                }
                ScanTab::Value => {}
            }

            ui.horizontal_wrapped(|ui| {
                bar_label(ui, tr.ty);
                let locked = self.narrowing();
                type_box(ui, "vt", &mut self.scan.value_type, locked, tr);

                bar_label(ui, tr.scan);
                // A running next scan has *taken* the session, so `session` alone
                // would flip this back to the first-scan list mid-narrow and
                // clobber the user's choice with `FIRST[0]` — picking Decreased
                // and watching it snap to Exact the moment the scan started.
                let modes: &[ScanMode] = if self.narrowing() {
                    &ScanMode::NEXT
                } else {
                    &ScanMode::FIRST
                };
                if !modes.contains(&self.scan.mode) {
                    self.scan.mode = modes[0];
                }
                egui::ComboBox::from_id_source("mode")
                    .selected_text(self.scan.mode.label(tr))
                    .show_ui(ui, |ui| {
                        for m in modes {
                            ui.selectable_value(&mut self.scan.mode, *m, m.label(tr));
                        }
                    });
            });

            ui.horizontal_wrapped(|ui| {
                if self.scan.mode.needs_value() {
                    value_edit(
                        ui,
                        &mut self.scan.value_text,
                        tr.value_hint,
                        self.scan.value_missing,
                    );
                    self.scan.value_missing &= self.scan.value_text.trim().is_empty();
                }
                if self.scan.mode.needs_two() {
                    let hint = self.upper_hint();
                    bar_label(ui, "…");
                    value_edit(ui, &mut self.scan.value2_text, &hint, false);
                }
                if let Some(range) = self.rounded_range() {
                    bar_label(ui, RichText::new(range).weak()).on_hover_text(tr.rounded_hint);
                }
            });

            // While a scan runs on the worker thread, replace the buttons with a
            // progress bar and a cancel button; keep repainting so it animates.
            if let Some(job) = self.scan.job.as_mut() {
                let label = match job.kind {
                    JobKind::First => tr.scanning,
                    JobKind::Next => tr.narrowing,
                };
                if progress_row(ui, tr, label, job.fraction(), job.is_cancelling()) {
                    job.request_cancel();
                }
            } else {
                ui.horizontal_wrapped(|ui| {
                    // Once a scan is in progress, first scan is disabled until Reset
                    // so an accidental click can't wipe the narrowed results.
                    let next = self.narrowing();
                    let first = ui.add_enabled(!next, egui::Button::new(tr.first_scan));
                    if first.clicked() {
                        self.do_first_scan();
                    }
                    if ui
                        .add_enabled(next, egui::Button::new(tr.next_scan))
                        .clicked()
                    {
                        self.do_next_scan();
                    }
                    if ui
                        .add_enabled(next, egui::Button::new(tr.settle))
                        .on_hover_text(tr.settle_hint)
                        .clicked()
                    {
                        self.start_settle_filter();
                    }
                    if ui.button(tr.reset).clicked() {
                        self.reset_scan();
                    }
                    if let Some(s) = &self.scan.session {
                        bar_label(
                            ui,
                            RichText::new(format!("{} {}", s.len(), tr.matches)).weak(),
                        );
                    }
                });
            }

            ui.separator();
            ui.horizontal_wrapped(|ui| {
                bar_label(ui, RichText::new(tr.results).strong());
                // Re-interpret the same bytes without rescanning: an Int32 scan
                // finds positive floats too (their bit patterns order the same
                // way), and this is how you read them back as numbers.
                bar_label(ui, tr.show_as);
                let current = self.display_type();
                egui::ComboBox::from_id_source("display_as")
                    .selected_text(match self.scan.display_as {
                        None => tr.show_as_scan,
                        Some(t) => t.label(),
                    })
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.scan.display_as, None, tr.show_as_scan)
                            .on_hover_text(tr.show_as_hint);
                        for t in ValueType::ALL {
                            ui.selectable_value(&mut self.scan.display_as, Some(t), t.label());
                        }
                    });
                if self.scan.display_as.is_some() {
                    bar_label(ui, RichText::new(format!("({})", current.label())).weak());
                }
            });
            self.filter_bar(ui);

            let filter = self.build_result_filter();
            let total = self.scan.session.as_ref().map_or(0, ScanSession::len);
            let (addrs, shown) = self.shown_results(filter);
            if !self.narrowing() {
                // An empty list is where a first visit looks for what to do.
                let steps = if self.source.is_some() {
                    tr.start_scan
                } else {
                    tr.start_attach
                };
                ui.add_space(4.0);
                ui.label(steps);
            } else if filter.is_active() {
                ui.label(RichText::new(format!("{} / {} {}", shown, total, tr.matches)).weak());
            }
            let (add_addr, goto_addr) = self.results_list(ui, "results", &addrs);

            if let Some(addr) = add_addr {
                // The displayed type, not the scanned one: an entry added from a
                // list rendered as Float must be a Float entry, so its set-value
                // box takes 3000 and writes 3000.0f.
                self.add_to_table(addr, self.display_type());
            }
            if let Some(a) = goto_addr {
                self.open_hex_as(a, self.display_type());
            }
        });
    }

    /// The "find" tab: locate a byte signature or a piece of text, list the
    /// hits with a decoded preview, and pin one open to read it in full.
    fn find_tab(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        let mut do_find = false;
        let mut find_add = None;
        let mut goto_addr = None;
        let mut pin_addr = None;
        let mut unpin = false;
        let mut dissect_from = None;
        let mut narrow_to = None;

        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_source("findmode")
                .selected_text(match self.find.mode {
                    FindMode::Text => tr.find_text,
                    FindMode::Aob => tr.find_aob,
                })
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.find.mode, FindMode::Text, tr.find_text)
                        .on_hover_text(tr.find_text_hint);
                    ui.selectable_value(&mut self.find.mode, FindMode::Aob, tr.find_aob);
                });
            let resp = hinted(ui, &mut self.find.query, tr.find_hint, |t| {
                control_edit(t, 220.0)
            });
            let entered = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let idle = self.find.job.is_none();
            let search = ui.add_enabled(idle, egui::Button::new(tr.find_search));
            if search.clicked() || entered {
                do_find = true;
            }
            if !self.find.results.is_empty() {
                let count = format!("{} {}", self.find.results.len(), tr.matches);
                bar_label(ui, RichText::new(count).weak());
            }
        });
        if let Some(job) = self.find.job.as_mut() {
            if progress_row(ui, tr, tr.scanning, job.fraction(), job.is_cancelling()) {
                job.request_cancel();
            }
        }
        // What this is *for*. Without it the panel is a text box with no stated
        // purpose, and the useful workflow — anchor on a name, then scan nearby
        // — is invisible. Pinning a hit is that workflow under way, and needs the
        // room.
        if self.find.pinned.is_none() {
            ui.label(RichText::new(tr.find_purpose).weak());
        }
        ui.separator();

        // The pinned pane is above the list and fixed in height, so picking
        // through hits does not make the text you are reading jump around. In a
        // low window it leaves the list half of what there is.
        if let Some(addr) = self.find.pinned {
            ui.horizontal_wrapped(|ui| {
                let address = RichText::new(format!("{addr:#014X}")).monospace();
                bar_label(ui, address.color(egui::Color32::from_rgb(0, 122, 255)));
                if ui.small_button(tr.mem_view).clicked() {
                    goto_addr = Some(addr);
                }
                if ui.small_button(tr.add_table).clicked() {
                    find_add = Some(addr);
                }
                if ui.small_button(tr.arr_dissect).clicked() {
                    dissect_from = Some(addr);
                }
                if ui
                    .small_button(tr.find_narrow)
                    .on_hover_text(tr.find_narrow_hint)
                    .clicked()
                {
                    narrow_to = Some(addr);
                }
                if ui.small_button(tr.find_refresh).clicked() {
                    pin_addr = Some(addr); // re-read: the bytes may have changed
                }
                if ui.small_button("×").clicked() {
                    unpin = true;
                }
            });
            egui::ScrollArea::vertical()
                .id_source("find_detail")
                .max_height((ui.available_height() / 2.0).min(150.0))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Selectable so it can be copied out — the whole reason a
                    // hover tooltip was not enough.
                    ui.add(
                        egui::Label::new(RichText::new(&self.find.pinned_text).monospace())
                            .selectable(true)
                            .wrap(),
                    );
                });
            ui.separator();
        }

        // The preview takes what the address and the button leave, so the button
        // stays in view in a narrow window.
        let address = text_width(ui, "0x000000000000  UTF-16", egui::TextStyle::Monospace)
            + 2.0 * ui.spacing().button_padding.x; // it is a selectable label
        let (room, add) = row_room(ui, tr, address, 60.0);
        let preview_width = room.clamp(40.0, 300.0);
        egui::ScrollArea::vertical()
            .id_source("find_results")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("find_grid")
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        for hit in &self.find.results {
                            let selected = self.find.pinned == Some(hit.addr);
                            let label = if hit.encoding.is_empty() {
                                format!("{:#014x}", hit.addr)
                            } else {
                                // The encoding is output, not a question: it
                                // says which representation this game used.
                                format!("{:#014x}  {}", hit.addr, hit.encoding)
                            };
                            if ui
                                .selectable_label(selected, RichText::new(label).monospace())
                                .on_hover_text(tr.find_row_hint)
                                .clicked()
                            {
                                pin_addr = Some(hit.addr);
                            }
                            ui.add_sized(
                                [preview_width, ui.spacing().interact_size.y],
                                egui::Label::new(RichText::new(&hit.preview).monospace())
                                    .truncate(),
                            );
                            if ui.small_button(add).on_hover_text(tr.add_table).clicked() {
                                find_add = Some(hit.addr);
                            }
                            ui.end_row();
                        }
                    });
            });

        if do_find {
            self.do_find();
        }
        if let Some(addr) = pin_addr {
            self.pin_find_hit(addr);
        }
        if unpin {
            self.find.pinned = None;
            self.find.pinned_text.clear();
        }
        if let Some(addr) = find_add {
            self.add_to_table(addr, self.display_type());
        }
        if let Some(addr) = goto_addr {
            self.open_hex_at(addr);
        }
        if let Some(addr) = dissect_from {
            self.dissect.show = true;
            self.dissect.base = addr;
            self.dissect.base_input = format!("{addr:X}");
            self.struct_detect();
        }
        if let Some(addr) = narrow_to {
            // Seed the results filter with a window around the hit and switch to
            // the value tab, where that filter takes effect. This is the whole
            // point of finding a string: the field you want lives beside the
            // text that names it, and a few KB beats scanning the address space.
            let lo = addr.saturating_sub(FIND_RANGE_HALF);
            let hi = addr.saturating_add(FIND_RANGE_HALF);
            self.scan.addr_min = format!("{lo:X}");
            self.scan.addr_max = format!("{hi:X}");
            self.scan_tab = ScanTab::Value;
            self.status = (tr.msg.results_near)(lo, hi);
        }
    }

    /// The "group scan" tab: pick the type, enter several values, and search for
    /// where they all occur within a byte span of each other.
    fn group_tab(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        ui.horizontal_wrapped(|ui| {
            bar_label(ui, tr.ty);
            let locked = self.group.scanned || self.group.job.is_some();
            type_box(ui, "group_vt", &mut self.group.value_type, locked, tr);
        });
        // Only the step at hand: both at once left the results no room in a
        // small window.
        let hint = if self.group.scanned {
            tr.group_narrow_hint
        } else {
            tr.group_hint
        };
        ui.label(RichText::new(hint).weak());
        let mut do_group = false;
        let mut do_rescan = false;
        let mut do_reset = false;
        ui.horizontal_wrapped(|ui| {
            hinted(ui, &mut self.group.query, tr.group_values_hint, |t| {
                control_edit(t, 200.0)
            })
            .on_hover_text(tr.group_values_help);
            bar_label(ui, tr.group_span);
            ui.add(egui::DragValue::new(&mut self.group.span).range(4..=65536));
        });
        // While a group scan runs on the worker thread, show the same progress
        // bar as the value scan.
        if let Some(job) = self.group.job.as_mut() {
            let label = match job.kind {
                JobKind::First => tr.scanning,
                JobKind::Next => tr.narrowing,
            };
            if progress_row(ui, tr, label, job.fraction(), job.is_cancelling()) {
                job.request_cancel();
            }
        } else {
            ui.horizontal_wrapped(|ui| {
                // First scan locks after it runs (like value scan) so an
                // accidental click can't wipe narrowed results — Reset unlocks it.
                let first = !self.group.scanned;
                do_group |= ui
                    .add_enabled(first, egui::Button::new(tr.first_scan))
                    .clicked();
                let next = self.group.scanned && !self.group.results.is_empty();
                do_rescan |= ui
                    .add_enabled(next, egui::Button::new(tr.next_scan))
                    .clicked();
                if ui.button(tr.reset).clicked() {
                    do_reset = true;
                }
                if self.group.scanned {
                    let count = format!("{} {}", self.group.results.len(), tr.matches);
                    bar_label(ui, RichText::new(count).weak());
                }
            });
        }
        // Live interpretation of the query: floats become ranges, so typing
        // `12` immediately shows the `11.5…12.5` that will be searched.
        if let Ok(qs) = parse_group_query(tr, self.group.value_type, &self.group.query) {
            if qs.iter().any(|q| matches!(q, GroupQuery::Range(..))) {
                let ranges: Vec<String> = qs.iter().map(group_query_label).collect();
                ui.label(
                    RichText::new(format!("{} {}", tr.group_range_note, ranges.join("  "))).weak(),
                );
            }
        }
        if do_group {
            self.do_group_scan();
        }
        if do_rescan {
            self.do_group_rescan();
        }
        if do_reset {
            self.reset_group_scan();
        }

        ui.separator();
        ui.strong(tr.results);
        let mut add_addr = None;
        let mut goto_addr = None;
        let src = self.source.as_deref();
        let vt = self.group.value_type;
        let address = text_width(ui, "0x000000000000", egui::TextStyle::Monospace);
        let (room, add) = row_room(ui, tr, address, 100.0);
        let value_width = (room / 2.0).clamp(50.0, 90.0);
        let offsets_width = (room - value_width).clamp(50.0, 150.0);
        egui::ScrollArea::vertical()
            .id_source("group_results")
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("group_results_grid")
                    .num_columns(4)
                    .striped(true)
                    .show(ui, |ui| {
                        for hit in &self.group.results {
                            let address = hit.anchor;
                            let resp = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(format!("{address:#014x}")).monospace(),
                                    )
                                    .sense(egui::Sense::click()),
                                )
                                .on_hover_text(tr.row_hint);
                            if resp.double_clicked() {
                                add_addr = Some(address);
                            }
                            resp.context_menu(|ui| {
                                if ui.button(tr.add_table).clicked() {
                                    add_addr = Some(address);
                                    ui.close_menu();
                                }
                                if ui.button(tr.mem_view).clicked() {
                                    goto_addr = Some(address);
                                    ui.close_menu();
                                }
                            });
                            let now = src
                                .and_then(|s| read_value(s, address, vt))
                                .map(|v| v.display())
                                .unwrap_or_else(|| "—".into());
                            ui.add_sized(
                                [value_width, ui.spacing().interact_size.y],
                                egui::Label::new(&now).truncate(),
                            )
                            .on_hover_text(&now);
                            // Where the other values sit relative to the anchor
                            // — the group's layout, no Dissect needed (Dissect
                            // is for repeating arrays, not a single struct).
                            let (cells, lines) = group_offsets(src, vt, hit);
                            ui.add_sized(
                                [offsets_width, ui.spacing().interact_size.y],
                                egui::Label::new(RichText::new(cells).monospace()).truncate(),
                            )
                            .on_hover_text(format!("{}\n{lines}", tr.group_others_hint));
                            if ui.small_button(add).on_hover_text(tr.add_table).clicked() {
                                add_addr = Some(address);
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(addr) = add_addr {
            self.add_to_table(addr, self.group.value_type);
        }
        if let Some(a) = goto_addr {
            self.open_hex_as(a, self.group.value_type);
        }
    }

    /// Render a scrollable list of result addresses (address · live value ·
    /// add), returning any address the user chose to add to the table or to
    /// open in the memory viewer. Shared by the single-value and group tabs.
    fn results_list(
        &self,
        ui: &mut egui::Ui,
        id: &str,
        addrs: &[u64],
    ) -> (Option<u64>, Option<u64>) {
        let tr = self.tr();
        let src = self.source.as_deref();
        let vt = self.display_type();
        let mut add_addr = None;
        let mut goto_addr = None;
        let address = text_width(ui, "0x000000000000", egui::TextStyle::Monospace);
        let (room, add) = row_room(ui, tr, address, 50.0);
        let value_width = room.clamp(50.0, 90.0);
        egui::ScrollArea::vertical()
            .id_source(id)
            .max_height(ui.available_height())
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new(format!("{id}_grid"))
                    .num_columns(3)
                    .striped(true)
                    .show(ui, |ui| {
                        for &address in addrs {
                            // Double-click a row to add it; right-click for a
                            // menu (add / open in the memory viewer).
                            let resp = ui
                                .add(
                                    egui::Label::new(
                                        RichText::new(format!("{address:#014x}")).monospace(),
                                    )
                                    .sense(egui::Sense::click()),
                                )
                                .on_hover_text(tr.row_hint);
                            if resp.double_clicked() {
                                add_addr = Some(address);
                            }
                            resp.context_menu(|ui| {
                                if ui.button(tr.add_table).clicked() {
                                    add_addr = Some(address);
                                    ui.close_menu();
                                }
                                if ui.button(tr.mem_view).clicked() {
                                    goto_addr = Some(address);
                                    ui.close_menu();
                                }
                            });
                            // Read the whole slot, not just the displayed type, so
                            // hovering can answer "what else could these bytes
                            // be?" — the question you hit when a float shows up
                            // in an Int32 column as 1157984256 and means 2135.
                            let slot = src.and_then(|s| read_slot(s, address));
                            let now = slot
                                .and_then(|(len, buf)| {
                                    (len >= vt.size())
                                        .then(|| ScanValue::from_le_bytes(vt, &buf).display())
                                })
                                .unwrap_or_else(|| "—".into());
                            // Fixed width so a live value changing length does not
                            // reflow the grid and shake the list; long values
                            // (many decimals) truncate, full value on hover.
                            ui.add_sized(
                                [value_width, ui.spacing().interact_size.y],
                                egui::Label::new(&now).truncate(),
                            )
                            .on_hover_ui(|ui| {
                                ui.monospace(&now);
                                let Some((len, buf)) = slot else { return };
                                ui.separator();
                                ui.label(RichText::new(tr.as_types).weak());
                                for (ty, v) in interpret(&buf[..len]) {
                                    ui.monospace(format!("{:<7}{}", ty.label(), v.display()));
                                }
                            });
                            if ui.small_button(add).on_hover_text(tr.add_table).clicked() {
                                add_addr = Some(address);
                            }
                            ui.end_row();
                        }
                    });
            });
        (add_addr, goto_addr)
    }
}

/// What the drop-fluctuating-values filter should do this frame.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SettleStep {
    /// Not running, or waiting (for the interval, or for a pass to finish).
    Idle,
    /// The run is over: no passes left, or the session went away for good.
    Stop,
    /// Start the next pass now.
    Run,
}

/// Sequencing for the filter, split out so the ordering it depends on is
/// testable without a running app. The subtlety is `job_running`: a pass in
/// flight has taken the session, so `has_session == false` means "the run
/// ended" only when no job is running.
fn settle_step(passes_left: u8, job_running: bool, has_session: bool, due: bool) -> SettleStep {
    if passes_left == 0 {
        return SettleStep::Idle;
    }
    if job_running {
        return SettleStep::Idle; // a pass is still running; it holds the session
    }
    if !has_session {
        return SettleStep::Stop; // narrowed to nothing, or reset under us
    }
    if due {
        SettleStep::Run
    } else {
        SettleStep::Idle
    }
}

/// Reject relative predicates for a first scan (they need a previous scan to
/// compare against). Mirrors the engine's own check, but done before spawning
/// the worker so the error is immediate.
fn needs_previous(c: Compare) -> bool {
    matches!(
        c,
        Compare::Changed | Compare::Unchanged | Compare::Increased | Compare::Decreased
    )
}

/// The upper bound that goes with a lower one typed alone: a game that shows 30
/// often holds 30.4. An integer stops at the largest its type can hold.
fn plus_one(v: ScanValue) -> ScanValue {
    match v {
        ScanValue::I8(n) => ScanValue::I8(n.saturating_add(1)),
        ScanValue::I16(n) => ScanValue::I16(n.saturating_add(1)),
        ScanValue::I32(n) => ScanValue::I32(n.saturating_add(1)),
        ScanValue::I64(n) => ScanValue::I64(n.saturating_add(1)),
        ScanValue::U8(n) => ScanValue::U8(n.saturating_add(1)),
        ScanValue::U16(n) => ScanValue::U16(n.saturating_add(1)),
        ScanValue::U32(n) => ScanValue::U32(n.saturating_add(1)),
        ScanValue::U64(n) => ScanValue::U64(n.saturating_add(1)),
        ScanValue::F32(f) => ScanValue::F32(f + 1.0),
        ScanValue::F64(f) => ScanValue::F64(f + 1.0),
    }
}

/// The type to scan for. `locked` once there are candidates: they were found as
/// one type and are compared as it, so another needs a fresh scan.
fn type_box(ui: &mut egui::Ui, id: &str, ty: &mut ValueType, locked: bool, tr: &i18n::Tr) {
    ui.add_enabled_ui(!locked, |ui| {
        egui::ComboBox::from_id_source(id)
            .selected_text(ty.label())
            .show_ui(ui, |ui| {
                for t in ValueType::ALL {
                    ui.selectable_value(ty, t, t.label());
                }
            })
            .response
            .on_disabled_hover_text(tr.type_locked);
    });
}

/// The width left in a results row for its last text, next to columns `taken`
/// wide in all, and the label of the add button at its end: "+" alone where the
/// whole label would leave the text less than `least`.
fn row_room(ui: &egui::Ui, tr: &i18n::Tr, taken: f32, least: f32) -> (f32, &'static str) {
    let spacing = ui.spacing();
    let room = |button| {
        let button =
            text_width(ui, button, egui::TextStyle::Button) + 2.0 * spacing.button_padding.x;
        // Between four columns at most, and before the scroll bar.
        let gaps = 4.0 * spacing.item_spacing.x;
        ui.available_width() - taken - button - gaps - spacing.scroll.bar_width
    };
    match room(tr.add_table) {
        full if full >= least => (full, tr.add_table),
        _ => (room("+"), "+"),
    }
}

/// The bar and cancel button that stand in for a tab's buttons while its scan
/// runs. Returns whether cancel was clicked.
fn progress_row(
    ui: &mut egui::Ui,
    tr: &i18n::Tr,
    label: &str,
    fraction: Option<f32>,
    cancelling: bool,
) -> bool {
    // Nothing else repaints while the worker runs and the mouse is still.
    ui.ctx().request_repaint();
    ui.horizontal_wrapped(|ui| {
        let bar = egui::ProgressBar::new(fraction.unwrap_or(0.0))
            .desired_width(ui.available_width().min(220.0))
            .animate(fraction.is_none())
            .text(label);
        ui.add(bar);
        ui.add_enabled(!cancelling, egui::Button::new(tr.cancel_scan))
            .clicked()
    })
    .inner
}

/// Parse a group-scan query string: values separated by spaces or commas;
/// brackets and parentheses are ignored, so a pasted `[ 100  50  12 ]` works.
/// Each means what it does in an exact value scan ([`Compare::shown_as`]): a
/// float is whatever rounds to it, an integer only itself. `30~31` is a range
/// with both ends included.
fn parse_group_query(tr: &i18n::Tr, ty: ValueType, text: &str) -> Result<Vec<GroupQuery>, String> {
    // One mark for all: `～` and `〜` are what Chinese and Japanese keyboards type,
    // `…` is how the ranges are shown. Spaces around it do not end the value.
    let text = text.replace(['～', '〜', '…'], "~");
    let text = text.split('~').map(str::trim).collect::<Vec<_>>().join("~");
    text.split(|c: char| matches!(c, ',' | '[' | ']' | '(' | ')') || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|tok| {
            if let Some((a, b)) = tok.split_once('~') {
                let parse = |t| ScanValue::parse(ty, t).map_err(|_| not_a_value(tr, ty, tok));
                let (a, b) = (parse(a)?, parse(b)?);
                let reversed = a.num_cmp(&b) == Some(std::cmp::Ordering::Greater);
                let (lo, hi) = if reversed { (b, a) } else { (a, b) };
                return Ok(GroupQuery::Range(lo, hi));
            }
            match Compare::shown_as(ty, tok) {
                Ok(Compare::Between(lo, hi)) => Ok(GroupQuery::Range(lo, hi)),
                Ok(Compare::Exact(v)) => Ok(GroupQuery::Exact(v)),
                _ => Err(not_a_value(tr, ty, tok)),
            }
        })
        .collect()
}

/// Render a group query for the interpretation line under the input:
/// `12…13` for a range, the plain value otherwise.
fn group_query_label(q: &GroupQuery) -> String {
    match q {
        GroupQuery::Exact(v) => v.display(),
        GroupQuery::Range(lo, hi) => format!("{}…{}", lo.display(), hi.display()),
    }
}

/// Format a hit's other values as signed hex offsets from the anchor, with
/// their live values: a compact cell (`+4:20.71  +8:6.02`) plus one hover line
/// per value with the full number and absolute address.
fn group_offsets(
    src: Option<&dyn MemorySource>,
    vt: ValueType,
    hit: &GroupHit,
) -> (String, String) {
    let mut cells = Vec::new();
    let mut lines = Vec::new();
    for &a in &hit.others {
        let delta = a as i128 - hit.anchor as i128;
        let off = if delta >= 0 {
            format!("+{delta:X}")
        } else {
            format!("-{:X}", -delta)
        };
        let val = src
            .and_then(|s| read_value(s, a, vt))
            .map(|v| v.display())
            .unwrap_or_else(|| "—".into());
        cells.push(format!("{off}:{}", short_value(&val, 8)));
        lines.push(format!("{off} = {val} @ {a:#014x}"));
    }
    (cells.join("  "), lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::epaint::Shape;
    use gamegene_core::mock::MockMemory;

    const BASE: u64 = 0x10_000;

    /// An app attached to memory that holds these floats, set to scan for one
    /// between two bounds.
    fn between_app(ctx: &egui::Context, floats: &[f32]) -> (GameGeneApp, Arc<MockMemory>) {
        let mem = Arc::new(MockMemory::new(BASE, 4096));
        for (i, f) in floats.iter().enumerate() {
            mem.poke(BASE + 4 * i as u64, &f.to_le_bytes());
        }
        let mut app = GameGeneApp::with_context(ctx);
        app.attached(mem.clone(), 1, "game.exe".into());
        app.scan.value_type = ValueType::F32;
        app.group.value_type = ValueType::F32;
        app.scan.mode = ScanMode::Between;
        (app, mem)
    }

    fn finish_scan(app: &mut GameGeneApp) -> Vec<u64> {
        assert!(app.scan.job.is_some(), "no scan started: {}", app.status);
        for _ in 0..1000 {
            app.poll_scan_job();
            if app.scan.job.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        app.shown_results(ResultFilter::default()).0.to_vec()
    }

    /// Draw the scan panel; returns its texts, and whether a frame is drawn in
    /// the error colour.
    fn draw(ctx: &egui::Context, app: &mut GameGeneApp) -> (Vec<String>, bool) {
        fn walk(shape: &Shape, red: egui::Color32, out: &mut (Vec<String>, bool)) {
            match shape {
                Shape::Text(t) => out.0.push(t.galley.text().to_owned()),
                Shape::Rect(r) => out.1 |= r.stroke.color == red && r.stroke.width > 0.0,
                Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, red, out)),
                _ => {}
            }
        }
        let mut out = (Vec::new(), false);
        for _ in 0..2 {
            let frame = ctx.run(Default::default(), |ctx| app.scan_panel(ctx));
            let red = ctx.style().visuals.error_fg_color;
            out = (Vec::new(), false);
            frame
                .shapes
                .iter()
                .for_each(|s| walk(&s.shape, red, &mut out));
        }
        out
    }

    /// The bound used for an empty upper box must not outlive the scan: once
    /// written into the box, 30…31 turned into 31…50 when the value went to 50
    /// and only the lower box was retyped.
    #[test]
    fn an_empty_upper_bound_follows_the_lower_one_at_every_scan() {
        let ctx = egui::Context::default();
        let (mut app, mem) = between_app(&ctx, &[30.4, 30.9, 29.9, 31.5]);

        app.scan.value_text = "30".into();
        app.do_first_scan();
        assert_eq!(finish_scan(&mut app), [BASE, BASE + 4]);
        assert_eq!(app.scan.value2_text, "");

        // The wanted value goes to 50; the other one lands inside 31…50.
        mem.poke(BASE, &50.2f32.to_le_bytes());
        mem.poke(BASE + 4, &40f32.to_le_bytes());
        app.scan.value_text = "50".into();
        app.do_next_scan();
        assert_eq!(finish_scan(&mut app), [BASE]);
        assert_eq!(
            (&app.scan.value_text[..], &app.scan.value2_text[..]),
            ("50", "")
        );
    }

    /// A game that shows 30 may hold 29.6 or 30.4, and an exact scan for 30
    /// answered "0 matches" for both.
    #[test]
    fn an_exact_float_scan_finds_what_rounds_to_the_number_typed() {
        let ctx = egui::Context::default();
        let (mut app, mem) = between_app(&ctx, &[29.4, 29.6, 30.0, 30.4, 30.6]);
        app.scan.mode = ScanMode::Exact;
        app.scan.value_text = "30".into();
        assert!(draw(&ctx, &mut app).0.contains(&"29.5…30.5".to_owned()));
        app.do_first_scan();
        assert_eq!(finish_scan(&mut app), [BASE + 4, BASE + 8, BASE + 12]);

        // More decimals ask for more: the next scan is as fine as what is typed.
        mem.poke(BASE + 4, &17.24f32.to_le_bytes());
        mem.poke(BASE + 8, &17.26f32.to_le_bytes());
        app.scan.value_text = "17.2".into();
        app.do_next_scan();
        assert_eq!(finish_scan(&mut app), [BASE + 4]);
    }

    /// Click the first piece of text that says `label`; returns what is then on
    /// screen.
    fn click(ctx: &egui::Context, app: &mut GameGeneApp, label: &str) -> Vec<String> {
        let mut show = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let shapes = ctx.run(input, |ctx| app.scan_panel(ctx)).shapes;
            let text = |s: egui::epaint::ClippedShape| match s.shape {
                Shape::Text(t) => Some((t.galley.text().to_owned(), t.visual_bounding_rect())),
                _ => None,
            };
            shapes.into_iter().filter_map(text).collect::<Vec<_>>()
        };
        show(vec![]);
        let pos = (show(vec![]).iter().find(|(t, _)| t == label))
            .unwrap_or_else(|| panic!("no {label}"))
            .1
            .center();
        show(vec![egui::Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            show(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: Default::default(),
            }]);
        }
        show(vec![]).into_iter().map(|(t, _)| t).collect()
    }

    /// Candidates found as Int32 cannot be narrowed as Float; the worker used to
    /// panic over it, and they were gone.
    #[test]
    fn the_type_is_fixed_while_there_are_candidates() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[1.5]);
        app.scan.value_type = ValueType::I32;
        app.scan.mode = ScanMode::Unknown;
        let offered = |texts: &[String]| texts.iter().any(|t| t == ValueType::F64.label());

        assert!(offered(&click(&ctx, &mut app, "Int32")));
        ctx.memory_mut(|m| m.close_popup());
        app.do_first_scan();
        finish_scan(&mut app);
        assert!(!offered(&click(&ctx, &mut app, "Int32")));

        // The group tab has its own, which leaves this scan alone.
        app.scan_tab = ScanTab::Group;
        app.group.value_type = ValueType::F32;
        app.scan.mode = ScanMode::Exact;
        app.scan.value_text = "0".into();
        app.do_next_scan();
        assert!(!finish_scan(&mut app).is_empty(), "{}", app.status);

        app.scan_tab = ScanTab::Value;
        app.reset_scan();
        assert!(offered(&click(&ctx, &mut app, "Int32")));
    }

    #[test]
    fn cancel_ends_the_whole_run_of_settle_passes() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[1.0, 2.0]);
        app.scan.mode = ScanMode::Unknown;
        app.do_first_scan();
        finish_scan(&mut app);
        let candidates = app.scan.session.as_ref().unwrap().len();

        app.start_settle_filter();
        app.tick_settle_filter();
        app.scan.job.as_mut().unwrap().request_cancel();
        finish_scan(&mut app);
        assert_eq!(app.scan.session.as_ref().unwrap().len(), candidates);

        app.scan.settle_next = None; // the wait for the next pass is over
        app.tick_settle_filter();
        assert!(app.scan.job.is_none(), "{}", app.status);
        assert_eq!(app.status, app.tr().msg.scan_cancelled);
    }

    #[test]
    fn an_exact_integer_scan_stays_exact_and_shows_no_range() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[]);
        app.scan.mode = ScanMode::Exact;
        app.scan.value_type = ValueType::I32;
        app.scan.value_text = "30".into();
        let thirty = Compare::Exact(ScanValue::I32(30));
        assert_eq!(app.build_compare(), Ok(thirty));
        assert!(!(draw(&ctx, &mut app).0.iter()).any(|t| t.contains('…') && t.contains("30")));
    }

    #[test]
    fn the_empty_upper_box_shows_the_bound_it_stands_for() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[]);
        for (ty, lower, shown) in [
            (ValueType::F32, "30", "31"),
            (ValueType::F32, "30.1", "31.1"),
            (ValueType::F64, " -0.5 ", "0.5"),
            (ValueType::I32, "100", "101"),
            // One more is not an Int8: the box stands for the largest there is.
            (ValueType::I8, "127", "127"),
            // Past 2^53, where a detour through f64 would round.
            (
                ValueType::U64,
                "18446744073709551613",
                "18446744073709551614",
            ),
        ] {
            app.scan.value_type = ty;
            app.scan.value_text = lower.into();
            assert_eq!(app.upper_hint(), shown, "{lower} as {}", ty.label());
            let (texts, _) = draw(&ctx, &mut app);
            assert!(texts.iter().any(|t| t == shown), "{shown} not in {texts:?}");
            // What is shown is what is searched.
            let hi = ScanValue::parse(ty, shown).unwrap();
            assert!(matches!(app.build_compare(), Ok(Compare::Between(_, h)) if h == hi));
        }
        for no_number in ["", "3o"] {
            app.scan.value_text = no_number.into();
            assert_eq!(app.upper_hint(), app.tr().value_hint);
        }
    }

    /// Themes that set one colour for all text painted egui's own hint in it too,
    /// so the bound looked typed.
    #[test]
    fn the_hint_does_not_look_typed_in_any_theme() {
        for theme in [
            ThemeChoice::Light,
            ThemeChoice::Dark,
            ThemeChoice::Warm,
            ThemeChoice::WarmDark,
        ] {
            let ctx = egui::Context::default();
            let (skin, dark) = theme.resolve(false);
            theme::apply(&ctx, skin, dark);
            let (mut app, _mem) = between_app(&ctx, &[]);
            app.scan.value_text = "30".into();
            let mut color = HashMap::new();
            for _ in 0..2 {
                let frame = ctx.run(Default::default(), |ctx| app.scan_panel(ctx));
                for s in frame.shapes {
                    if let Shape::Text(t) = s.shape {
                        let own = t.galley.job.sections[0].format.color;
                        let shown = if own == egui::Color32::PLACEHOLDER {
                            t.fallback_color
                        } else {
                            own
                        };
                        color.insert(t.galley.text().to_owned(), (shown, t.pos.y));
                    }
                }
            }
            let (typed, hint) = (color["30"], color["31"]);
            assert_eq!(hint.0, ctx.style().visuals.weak_text_color());
            assert_ne!(hint.0, typed.0);
            assert!((hint.1 - typed.1).abs() < 1.0, "not on the same line");

            // The boxes elsewhere hint the same way.
            let frame = ctx.run(Default::default(), |ctx| app.process_panel(ctx));
            let filter = frame.shapes.iter().find_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text() == app.tr().filter_hint => Some(t),
                _ => None,
            });
            assert_eq!(
                filter.unwrap().galley.job.sections[0].format.color,
                ctx.style().visuals.weak_text_color()
            );
        }
    }

    #[test]
    fn bounds_typed_the_wrong_way_round_are_put_in_order() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[30.4, 60.0]);
        app.scan.value_text = "50".into();
        app.scan.value2_text = "30".into();
        app.do_first_scan();
        assert_eq!(finish_scan(&mut app), [BASE]);
        assert_eq!(
            (&app.scan.value_text[..], &app.scan.value2_text[..]),
            ("30", "50")
        );
    }

    /// No guess for the first box: the scan does not start, the box is marked,
    /// and typing in it takes the mark away.
    #[test]
    fn an_empty_first_box_is_marked_and_nothing_is_scanned() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[30.4]);
        app.scan.value2_text = "31".into();
        assert!(!draw(&ctx, &mut app).1, "nothing was asked for yet");

        app.do_first_scan();
        assert!(app.scan.job.is_none());
        assert_eq!(app.status, app.tr().need_value);
        assert_eq!(app.scan.value2_text, "31");
        assert!(draw(&ctx, &mut app).1);

        app.scan.value_text = "30".into();
        assert!(!draw(&ctx, &mut app).1);
        app.scan.value_text.clear();
        assert!(!draw(&ctx, &mut app).1, "the mark is for a refused scan");

        app.scan.value_text = "30".into();
        app.do_first_scan();
        assert_eq!(finish_scan(&mut app), [BASE]);

        // The same with candidates to narrow: they are all kept.
        app.scan.value_text = " ".into();
        app.do_next_scan();
        assert!(app.scan.job.is_none());
        assert!(draw(&ctx, &mut app).1);
        assert_eq!(app.scan.session.as_ref().map(ScanSession::len), Some(1));
    }

    /// Reset while a scan runs did nothing but say it had: the scan put its
    /// result back.
    #[test]
    fn reset_waits_for_a_running_scan() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[30.4]);
        app.scan.value_text = "30".into();
        app.do_first_scan();
        app.reset_scan();
        assert_ne!(app.status, app.tr().msg.scan_reset);
        assert_eq!(finish_scan(&mut app), [BASE]);
        app.reset_scan();
        assert_eq!(app.status, app.tr().msg.scan_reset);
        assert!(app.scan.session.is_none());
    }

    /// A cancelled group rescan used to leave an empty list, and with it nothing
    /// to scan again but everything. So would a worker that broke down.
    #[test]
    fn a_group_rescan_that_does_not_finish_keeps_the_list() {
        let mut app = GameGeneApp::with_context(&egui::Context::default());
        let hits = vec![GroupHit {
            anchor: 0x10_000,
            others: vec![],
        }];
        app.source = Some(Arc::new(MockMemory::new(0x10_000, 4096)));
        app.group.query = "5 6".into();
        app.group.scanned = true;
        let wait = |app: &mut GameGeneApp| {
            while app.group.job.is_some() {
                app.poll_group_job();
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        app.group.results = hits.clone();
        app.do_group_rescan();
        app.group.job.as_mut().unwrap().request_cancel();
        wait(&mut app);
        assert!(app.group.results == hits && app.group.scanned);
        assert_eq!(app.status, app.tr().msg.scan_cancelled);

        app.group.job = Some(GroupJob::start(JobKind::Next, |_| panic!("on purpose")));
        wait(&mut app);
        assert!(app.group.results == hits && app.group.scanned);
        assert_eq!(app.status, app.tr().msg.job_crashed);

        // One that does finish still narrows.
        app.do_group_rescan();
        wait(&mut app);
        assert!(app.group.results.is_empty());
    }

    /// A search runs beside the UI, lists what it found, and leaves the list
    /// alone when it is cancelled.
    #[test]
    fn a_search_runs_in_the_background_and_can_be_cancelled() {
        fn finish(app: &mut GameGeneApp) {
            while app.find.job.is_some() {
                app.poll_find_job();
                std::thread::yield_now();
            }
        }
        let ctx = egui::Context::default();
        let mut app = GameGeneApp::with_context(&ctx);
        app.find.query = "gold".into();
        app.do_find();
        assert_eq!(app.status, app.tr().msg.attach_first);

        let mem = Arc::new(MockMemory::new(BASE, 4096));
        mem.poke(BASE + 8, b"gold: 2135");
        mem.poke(BASE + 0x100, &text_utf16("gold"));
        app.source = Some(mem.clone());
        app.do_find();
        assert!(
            app.find.results.is_empty(),
            "nothing before the job is done"
        );
        finish(&mut app);
        let found: Vec<_> = (app.find.results.iter())
            .map(|h| (h.addr - BASE, h.encoding))
            .collect();
        assert_eq!(found, [(8, "UTF-8"), (0x100, "UTF-16")]);
        assert!(app.find.results[0].preview.starts_with("gold: 2135"));
        assert!(app.status.contains("UTF-8 1, UTF-16 1"), "{}", app.status);

        app.find.query = "nowhere".into();
        app.do_find();
        app.find.job.as_mut().unwrap().request_cancel();
        finish(&mut app);
        assert_eq!(app.status, app.tr().msg.scan_cancelled);
        assert_eq!(app.find.results.len(), 2);

        // Letting go of the process lets go of the search reading it.
        app.do_find();
        app.leave_process();
        assert!(app.find.job.is_none());
    }

    fn text_utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    /// A pass in flight holds the session, so the filter must wait rather than
    /// read the temporary `None` as "the run is over". Getting this backwards
    /// stopped the filter after a single pass — not enough to remove anything.
    #[test]
    fn settle_waits_for_the_pass_that_holds_the_session() {
        // Pass running: session taken, but the run is very much alive.
        assert_eq!(settle_step(3, true, false, true), SettleStep::Idle);
        assert_eq!(settle_step(3, true, true, true), SettleStep::Idle);
        // Pass finished, session back, interval elapsed: go again.
        assert_eq!(settle_step(3, false, true, true), SettleStep::Run);
        // Not due yet.
        assert_eq!(settle_step(3, false, true, false), SettleStep::Idle);
    }

    #[test]
    fn settle_stops_when_the_run_is_really_over() {
        // No job running and no session: narrowed to nothing, or reset under us.
        assert_eq!(settle_step(3, false, false, true), SettleStep::Stop);
        // Out of passes: idle, whatever else is true.
        assert_eq!(settle_step(0, false, true, true), SettleStep::Idle);
        assert_eq!(settle_step(0, false, false, true), SettleStep::Idle);
    }

    #[test]
    fn group_query_ignores_brackets_and_commas() {
        let qs =
            parse_group_query(Lang::En.strings(), ValueType::I32, "[ 100,   50    12 ]").unwrap();
        assert_eq!(
            qs,
            vec![
                GroupQuery::Exact(ScanValue::I32(100)),
                GroupQuery::Exact(ScanValue::I32(50)),
                GroupQuery::Exact(ScanValue::I32(12)),
            ]
        );
    }

    #[test]
    fn group_query_floats_match_at_the_decimals_typed() {
        let qs = parse_group_query(Lang::En.strings(), ValueType::F32, "12 20.5").unwrap();
        assert_eq!(
            qs,
            vec![
                GroupQuery::Range(ScanValue::F32(11.5), ScanValue::F32(12.5)),
                GroupQuery::Range(ScanValue::F32(20.45), ScanValue::F32(20.55)),
            ]
        );
        assert_eq!(group_query_label(&qs[0]), "11.5…12.5");
    }

    /// Without it, a game that drops decimals (30.9 shown as 30) could not be
    /// searched here at all: this tab has no "between".
    #[test]
    fn a_group_query_can_spell_out_a_range() {
        let tr = Lang::En.strings();
        let float = |lo, hi| GroupQuery::Range(ScanValue::F32(lo), ScanValue::F32(hi));
        for text in [
            "30~31 12",
            "[ 30 ~ 31, 12 ]",
            // What Chinese and Japanese keyboards type.
            "30～31\u{3000}12",
            "30 〜 31 12",
            // The line under the box, copied back into it.
            "30.0…31.0  11.5…12.5",
            "31~30 12",
        ] {
            let got = parse_group_query(tr, ValueType::F32, text).unwrap();
            assert_eq!(got, [float(30.0, 31.0), float(11.5, 12.5)], "{text}");
        }
        assert_eq!(
            parse_group_query(tr, ValueType::I32, "-5~-1 50").unwrap(),
            [
                GroupQuery::Range(ScanValue::I32(-5), ScanValue::I32(-1)),
                GroupQuery::Exact(ScanValue::I32(50)),
            ]
        );
        for bad in ["30~", "~31", "~", "30~31~32", "30~x"] {
            let err = parse_group_query(tr, ValueType::F32, bad).unwrap_err();
            assert!(err.contains(bad), "{err}");
        }
    }

    /// A number means the same in both tabs. HP shown as 30 was 29.6 in memory:
    /// the value scan found it, the group scan searched 30…31.
    #[test]
    fn a_group_scan_finds_the_floats_an_exact_scan_does() {
        let ctx = egui::Context::default();
        let (mut app, _mem) = between_app(&ctx, &[29.6, 11.7]);
        app.group.query = "30 12".into();
        app.do_group_scan();
        for _ in 0..1000 {
            app.poll_group_job();
            if app.group.job.is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let hit = GroupHit {
            anchor: BASE,
            others: vec![BASE + 4],
        };
        assert_eq!(app.group.results, [hit]);
    }

    #[test]
    fn group_query_rejects_junk() {
        assert!(parse_group_query(Lang::En.strings(), ValueType::I32, "100 abc").is_err());
    }
}
