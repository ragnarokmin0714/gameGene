//! The scan panel: single-value scan, group scan, find bytes/text, and the
//! shared results list.

use super::*;

impl GameGeneApp {
    /// Translate the current UI mode + inputs into a [`Compare`].
    fn build_compare(&self) -> Result<Compare, String> {
        let parse = |t: &str| ScanValue::parse(self.scan.value_type, t).map_err(|e| e.to_string());
        Ok(match self.scan.mode {
            ScanMode::Exact => Compare::Exact(parse(&self.scan.value_text)?),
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
            self.status = "Attach to a process first.".into();
            return;
        };
        let Some(compare) = self.compare_or_explain() else {
            return;
        };
        // Relative predicates need a previous scan; reject before spawning so
        // the error shows immediately rather than after a thread round-trip.
        if let Err(e) = compare_valid_for_first(compare) {
            self.status = e;
            return;
        }
        // A fresh scan starts from a fresh view; a display type left over from
        // the last hunt would silently re-interpret the new results.
        self.scan.display_as = None;
        self.status = "Scanning…".into();
        self.scan.job = Some(ScanJob::first(src, self.scan.value_type, compare));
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
                    ui.label("0x");
                    ui.add(control_edit(&mut self.scan.addr_min, 110.0).hint_text(tr.filter_from));
                    ui.label("…0x");
                    ui.add(control_edit(&mut self.scan.addr_max, 110.0).hint_text(tr.filter_to));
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
                        ui.add(control_edit(&mut self.scan.lo, 90.0).hint_text(tr.value_hint));
                        ui.label("…");
                        ui.add(control_edit(&mut self.scan.hi, 90.0).hint_text(tr.value_hint));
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
            self.status = "Run a first scan before narrowing.".into();
            return;
        };
        let Some(session) = self.scan.session.take() else {
            self.status = "Run a first scan before narrowing.".into();
            return;
        };
        self.status = "Narrowing…".into();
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
                self.status = format!(
                    "Dropping fluctuating values… {} left",
                    self.scan.settle_left
                );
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
        match done {
            JobDone::First(result) => {
                if cancelling {
                    self.status = "Scan cancelled".into();
                    return;
                }
                match result {
                    // No matches: nothing to narrow, so auto-reset (leave the
                    // session empty) — the next First scan is immediately usable.
                    Ok(s) if s.is_empty() && !s.truncated() => {
                        self.status = "First scan: 0 matches — reset".into();
                    }
                    Ok(s) => {
                        self.status = if s.truncated() {
                            format!(
                                "Stopped at {} matches — value too common, narrow it",
                                s.len()
                            )
                        } else {
                            format!("First scan: {} matches", s.len())
                        };
                        self.scan.session = Some(s);
                    }
                    Err(e) => self.status = e.to_string(),
                }
            }
            JobDone::Next { session, result } => {
                // Put the session back regardless; narrowing mutates it in place.
                let session = *session;
                if cancelling {
                    self.status = "Scan cancelled".into();
                    self.scan.session = Some(session);
                    return;
                }
                match result {
                    // Narrowed to nothing: auto-reset instead of leaving a dead,
                    // empty candidate set that can only be Reset by hand.
                    Ok(()) if session.is_empty() => {
                        self.status = "Narrowed to 0 matches — reset".into();
                    }
                    Ok(()) => {
                        self.status = format!("Narrowed to {} matches", session.len());
                        self.scan.session = Some(session);
                    }
                    Err(e) => {
                        self.status = e.to_string();
                        self.scan.session = Some(session);
                    }
                }
            }
        }
    }

    fn do_find(&mut self) {
        let Some(src) = self.source.as_deref() else {
            self.status = "Attach to a process first.".into();
            return;
        };
        let query = self.find.query.trim();
        if query.is_empty() {
            return;
        }
        // Text runs both encodings and keeps whichever matched, so a game's
        // choice of string representation never has to be guessed.
        let passes: Vec<(Pattern, &'static str, PreviewStyle)> = match self.find.mode {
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
                Err(e) => {
                    self.status = format!("Bad pattern: {e}");
                    return;
                }
            },
        };

        let cap = gamegene_core::constants::MAX_RESULTS_DISPLAY;
        let mut hits: Vec<FindHit> = Vec::new();
        let mut per_encoding = Vec::new();
        for (pattern, encoding, style) in passes {
            let found = find_pattern(src, &pattern, cap);
            per_encoding.push((encoding, found.len()));
            for addr in found {
                let bytes = read_context(src, addr, PREVIEW_BYTES);
                hits.push(FindHit {
                    addr,
                    encoding,
                    style,
                    preview: preview(&bytes, style, PREVIEW_CHARS),
                });
            }
        }
        hits.sort_unstable_by_key(|h| h.addr);
        hits.truncate(cap);

        self.status = if per_encoding.len() > 1 {
            // Naming the count per encoding is the quickest way to see that a
            // search "found nothing" only in the encoding you expected.
            let parts: Vec<String> = per_encoding
                .iter()
                .map(|(e, n)| format!("{e} {n}"))
                .collect();
            format!("Found {} match(es) — {}", hits.len(), parts.join(", "))
        } else {
            format!("Found {} match(es)", hits.len())
        };
        // The old pin points into the previous search's results; keeping it open
        // would show text unrelated to what is now listed.
        self.find.pinned = None;
        self.find.pinned_text.clear();
        self.find.results = hits;
    }

    /// Parse the group-scan query into typed queries (at least two), reporting
    /// problems in the status line.
    fn parse_group_values(&mut self) -> Option<Vec<GroupQuery>> {
        let queries = match parse_group_query(self.scan.value_type, &self.group.query) {
            Ok(q) => q,
            Err(e) => {
                self.status = e;
                return None;
            }
        };
        if queries.len() < 2 {
            self.status = "Enter at least two values, separated by spaces.".into();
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
            self.status = "Attach to a process first.".into();
            return;
        };
        self.status = "Scanning…".into();
        self.group.job = Some(GroupJob::first(
            src,
            values,
            self.group.span,
            gamegene_core::constants::MAX_RESULTS_DISPLAY,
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
            self.status = "Attach to a process first.".into();
            return;
        };
        self.status = "Narrowing…".into();
        self.group.job = Some(GroupJob::next(
            src,
            std::mem::take(&mut self.group.results),
            values,
            self.group.span,
        ));
    }

    /// Reset the group scan: drop results and re-enable first scan.
    fn reset_group_scan(&mut self) {
        self.group.results.clear();
        self.group.scanned = false;
        self.status = "Group scan reset".into();
    }

    /// Poll a running group scan; install results (or discard on cancel).
    pub(super) fn poll_group_job(&mut self) {
        let Some(job) = self.group.job.as_mut() else {
            return;
        };
        let cancelling = job.is_cancelling();
        let Some(done) = job.poll() else {
            return;
        };
        self.group.job = None;
        if cancelling {
            self.status = "Scan cancelled".into();
            // A cancelled first scan leaves nothing scanned; a cancelled rescan
            // consumed the old results, so either way there is nothing to keep.
            self.group.scanned = !self.group.results.is_empty();
            return;
        }
        match done {
            GroupDone::First(hits, truncated) => {
                self.group.results = hits;
                // No matches: auto-reset (stay unlocked) so First scan is
                // immediately usable again, like the value scan.
                self.group.scanned = !self.group.results.is_empty();
                self.status = if self.group.results.is_empty() {
                    "Group scan: 0 match(es) — reset".into()
                } else {
                    format!("Group scan: {} match(es)", self.group.results.len())
                };
                // A value so common it exceeded the per-value sweep limit can
                // hide real groups; say so rather than let the user rescan a
                // silently incomplete result.
                if truncated {
                    self.status
                        .push_str(" — a value was too common to sweep fully; use rarer values");
                }
            }
            GroupDone::Next(hits) => {
                self.group.results = hits;
                if self.group.results.is_empty() {
                    self.group.scanned = false; // narrowed to nothing → reset
                    self.status = "Group rescan: 0 match(es) — reset".into();
                } else {
                    self.status =
                        format!("Group rescan: {} match(es) left", self.group.results.len());
                }
            }
        }
    }

    pub(super) fn scan_panel(&mut self, ctx: &egui::Context) {
        let tr = self.tr();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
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

            ui.horizontal(|ui| {
                ui.label(tr.ty);
                egui::ComboBox::from_id_source("vt")
                    .selected_text(self.scan.value_type.label())
                    .show_ui(ui, |ui| {
                        for t in ValueType::ALL {
                            ui.selectable_value(&mut self.scan.value_type, t, t.label());
                        }
                    });

                ui.label(tr.scan);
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

            ui.horizontal(|ui| {
                if self.scan.mode.needs_value() {
                    hinted_edit(
                        ui,
                        &mut self.scan.value_text,
                        tr.value_hint,
                        self.scan.value_missing,
                    );
                    self.scan.value_missing &= self.scan.value_text.trim().is_empty();
                }
                if self.scan.mode.needs_two() {
                    let hint = self.upper_hint();
                    ui.label("…");
                    hinted_edit(ui, &mut self.scan.value2_text, &hint, false);
                }
            });

            // While a scan runs on the worker thread, replace the buttons with a
            // progress bar and a cancel button; keep repainting so it animates.
            if let Some(job) = self.scan.job.as_mut() {
                let label = match job.kind {
                    JobKind::First => tr.scanning,
                    JobKind::Next => tr.narrowing,
                };
                ui.horizontal(|ui| {
                    let mut bar = egui::ProgressBar::new(job.fraction().unwrap_or(0.0))
                        .desired_width(220.0)
                        .text(label);
                    if job.fraction().is_none() {
                        bar = bar.animate(true);
                    }
                    ui.add(bar);
                    ui.add_enabled_ui(!job.is_cancelling(), |ui| {
                        if ui.button(tr.cancel_scan).clicked() {
                            job.request_cancel();
                        }
                    });
                });
                // Keep animating the bar while the worker runs.
                ui.ctx().request_repaint();
            } else {
                ui.horizontal(|ui| {
                    // Once a scan is in progress, first scan is disabled until Reset
                    // so an accidental click can't wipe the narrowed results.
                    ui.add_enabled_ui(!self.narrowing(), |ui| {
                        if ui.button(tr.first_scan).clicked() {
                            self.do_first_scan();
                        }
                    });
                    ui.add_enabled_ui(self.narrowing(), |ui| {
                        if ui.button(tr.next_scan).clicked() {
                            self.do_next_scan();
                        }
                        if ui.button(tr.settle).on_hover_text(tr.settle_hint).clicked() {
                            self.start_settle_filter();
                        }
                    });
                    if ui.button(tr.reset).clicked() {
                        self.scan.session = None;
                        self.scan.mode = ScanMode::Exact;
                        self.scan.value_missing = false;
                        self.scan.settle_left = 0;
                        self.scan.settle_next = None;
                        self.status = "Scan reset".into();
                    }
                    if let Some(s) = &self.scan.session {
                        ui.label(RichText::new(format!("{} {}", s.len(), tr.matches)).weak());
                    }
                });
            }

            ui.separator();
            ui.horizontal(|ui| {
                ui.strong(tr.results);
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
                    ui.label(RichText::new(format!("({})", current.label())).weak());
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
                self.open_hex_at(a);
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

        ui.horizontal(|ui| {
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
            let resp = ui.add(control_edit(&mut self.find.query, 220.0).hint_text(tr.find_hint));
            let entered = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button(tr.find_search).clicked() || entered {
                do_find = true;
            }
            if !self.find.results.is_empty() {
                ui.label(
                    RichText::new(format!("{} {}", self.find.results.len(), tr.matches)).weak(),
                );
            }
        });
        // What this is *for*. Without it the panel is a text box with no stated
        // purpose, and the useful workflow — anchor on a name, then scan nearby
        // — is invisible.
        ui.label(RichText::new(tr.find_purpose).weak());
        ui.separator();

        // The pinned pane is above the list and fixed in height, so picking
        // through hits does not make the text you are reading jump around.
        if let Some(addr) = self.find.pinned {
            ui.horizontal(|ui| {
                ui.monospace(
                    RichText::new(format!("{addr:#014X}"))
                        .color(egui::Color32::from_rgb(0, 122, 255)),
                );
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
                .max_height(150.0)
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
                                [300.0, ui.spacing().interact_size.y],
                                egui::Label::new(RichText::new(&hit.preview).monospace())
                                    .truncate(),
                            );
                            if ui.small_button(tr.add_table).clicked() {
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
            self.status = format!("Results filtered to {lo:#X}…{hi:#X}");
        }
    }

    /// The "group scan" tab: pick the type, enter several values, and search for
    /// where they all occur within a byte span of each other.
    fn group_tab(&mut self, ui: &mut egui::Ui) {
        let tr = self.tr();
        ui.horizontal(|ui| {
            ui.label(tr.ty);
            egui::ComboBox::from_id_source("group_vt")
                .selected_text(self.scan.value_type.label())
                .show_ui(ui, |ui| {
                    for t in ValueType::ALL {
                        ui.selectable_value(&mut self.scan.value_type, t, t.label());
                    }
                });
        });
        ui.label(RichText::new(tr.group_hint).weak());
        let mut do_group = false;
        let mut do_rescan = false;
        let mut do_reset = false;
        ui.horizontal(|ui| {
            ui.add(control_edit(&mut self.group.query, 200.0).hint_text(tr.group_values_hint));
            bar_label(ui, tr.group_span);
            ui.add(egui::DragValue::new(&mut self.group.span).range(4..=65536));
        });
        // While a group scan runs on the worker thread, show the same progress
        // bar as the value scan (determinate for the first scan, which reports a
        // fraction across every value's sweep; indeterminate for the rescan).
        if let Some(job) = self.group.job.as_mut() {
            let label = match job.kind {
                JobKind::First => tr.scanning,
                JobKind::Next => tr.narrowing,
            };
            ui.horizontal(|ui| {
                let mut bar = egui::ProgressBar::new(job.fraction().unwrap_or(0.0))
                    .desired_width(220.0)
                    .text(label);
                if job.fraction().is_none() {
                    bar = bar.animate(true);
                }
                ui.add(bar);
                ui.add_enabled_ui(!job.is_cancelling(), |ui| {
                    if ui.button(tr.cancel_scan).clicked() {
                        job.request_cancel();
                    }
                });
            });
            ui.ctx().request_repaint();
        } else {
            ui.horizontal(|ui| {
                // First scan locks after it runs (like value scan) so an
                // accidental click can't wipe narrowed results — Reset unlocks it.
                ui.add_enabled_ui(!self.group.scanned, |ui| {
                    if ui.button(tr.first_scan).clicked() {
                        do_group = true;
                    }
                });
                ui.add_enabled_ui(self.group.scanned && !self.group.results.is_empty(), |ui| {
                    if ui.button(tr.next_scan).clicked() {
                        do_rescan = true;
                    }
                });
                if ui.button(tr.reset).clicked() {
                    do_reset = true;
                }
                if self.group.scanned {
                    ui.label(
                        RichText::new(format!("{} {}", self.group.results.len(), tr.matches))
                            .weak(),
                    );
                }
            });
        }
        // Live interpretation of the query: floats become v…v+1 ranges, so
        // typing `12` immediately shows the `12…13` that will be searched.
        if let Ok(qs) = parse_group_query(self.scan.value_type, &self.group.query) {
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
        let vt = self.scan.value_type;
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
                                [90.0, ui.spacing().interact_size.y],
                                egui::Label::new(&now).truncate(),
                            )
                            .on_hover_text(&now);
                            // Where the other values sit relative to the anchor
                            // — the group's layout, no Dissect needed (Dissect
                            // is for repeating arrays, not a single struct).
                            let (cells, lines) = group_offsets(src, vt, hit);
                            ui.add_sized(
                                [150.0, ui.spacing().interact_size.y],
                                egui::Label::new(RichText::new(cells).monospace()).truncate(),
                            )
                            .on_hover_text(format!("{}\n{lines}", tr.group_others_hint));
                            if ui.small_button(tr.add_table).clicked() {
                                add_addr = Some(address);
                            }
                            ui.end_row();
                        }
                    });
            });
        if let Some(addr) = add_addr {
            self.add_to_table(addr, self.scan.value_type);
        }
        if let Some(a) = goto_addr {
            self.open_hex_at(a);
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
                                [90.0, ui.spacing().interact_size.y],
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
                            if ui.small_button(tr.add_table).clicked() {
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
fn compare_valid_for_first(c: Compare) -> Result<(), String> {
    match c {
        Compare::Changed | Compare::Unchanged | Compare::Increased | Compare::Decreased => Err(
            "That comparison needs a previous scan — first scan with a value or Unknown.".into(),
        ),
        _ => Ok(()),
    }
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

/// Parse a group-scan query string: values separated by spaces or commas;
/// brackets and parentheses are ignored, so a pasted `[ 100  50  12 ]` works.
/// Float values match a `v…v+1` range (the HUD usually shows only the integer
/// part, so the exact bits are unknowable); integers match exactly.
fn parse_group_query(ty: ValueType, text: &str) -> Result<Vec<GroupQuery>, String> {
    text.split(|c: char| matches!(c, ',' | '[' | ']' | '(' | ')') || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .map(|tok| {
            let v = ScanValue::parse(ty, tok).map_err(|e| e.to_string())?;
            Ok(match v {
                ScanValue::F32(_) | ScanValue::F64(_) => GroupQuery::Range(v, plus_one(v)),
                _ => GroupQuery::Exact(v),
            })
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
        let qs = parse_group_query(ValueType::I32, "[ 100,   50    12 ]").unwrap();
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
    fn group_query_floats_become_plus_one_ranges() {
        let qs = parse_group_query(ValueType::F32, "12 20.5").unwrap();
        assert_eq!(
            qs,
            vec![
                GroupQuery::Range(ScanValue::F32(12.0), ScanValue::F32(13.0)),
                GroupQuery::Range(ScanValue::F32(20.5), ScanValue::F32(21.5)),
            ]
        );
        assert_eq!(group_query_label(&qs[0]), "12.0…13.0");
    }

    #[test]
    fn group_query_rejects_junk() {
        assert!(parse_group_query(ValueType::I32, "100 abc").is_err());
    }
}
