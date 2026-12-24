//! The scans that run as a [`Job`]: single value and group, first and next.

use super::job::{Job, JobKind};
use gamegene_core::group::{group_rescan_with, group_scan_with, GroupHit, GroupQuery};
use gamegene_core::scan::{Compare, ScanSession};
use gamegene_core::value::ValueType;
use gamegene_core::{writable_only, MemorySource, ScanError};
use std::sync::Arc;

/// Run `scan` over the process, or over the part of it a game can change.
fn within<T>(
    source: &dyn MemorySource,
    skip_read_only: bool,
    scan: impl FnOnce(&dyn MemorySource) -> T,
) -> T {
    if skip_read_only {
        scan(&writable_only(source))
    } else {
        scan(source)
    }
}

/// The finished work of a single-value scan.
pub enum JobDone {
    First(Result<ScanSession, ScanError>),
    /// The session is returned (mutated in place) alongside the narrow result,
    /// so the app can put it back whether or not narrowing errored.
    Next {
        session: Box<ScanSession>,
        result: Result<(), ScanError>,
    },
}

pub type ScanJob = Job<JobDone>;

impl Job<JobDone> {
    /// Start a first scan.
    pub fn first(
        source: Arc<dyn MemorySource>,
        value_type: ValueType,
        compare: Compare,
        skip_read_only: bool,
    ) -> ScanJob {
        Job::start(JobKind::First, move |control| {
            JobDone::First(within(&*source, skip_read_only, |source| {
                ScanSession::first_scan_with(source, value_type, compare, control)
            }))
        })
    }

    /// Start a narrowing (next) scan over an existing session.
    pub fn next(
        source: Arc<dyn MemorySource>,
        mut session: Box<ScanSession>,
        compare: Compare,
    ) -> ScanJob {
        Job::start(JobKind::Next, move |control| {
            let result = session.next_scan_with(&*source, compare, control);
            JobDone::Next { session, result }
        })
    }
}

/// The finished work of a group scan.
pub enum GroupDone {
    /// Hits, plus whether a value matched too many slots to sweep in full — the
    /// results may then be missing groups, so the UI says so.
    First(Vec<GroupHit>, bool),
    Next(Vec<GroupHit>),
}

pub type GroupJob = Job<GroupDone>;

impl Job<GroupDone> {
    /// Start a first group scan.
    pub fn first(
        source: Arc<dyn MemorySource>,
        queries: Vec<GroupQuery>,
        span: u64,
        max_results: usize,
        skip_read_only: bool,
    ) -> GroupJob {
        Job::start(JobKind::First, move |control| {
            let (hits, truncated) = within(&*source, skip_read_only, |source| {
                group_scan_with(source, &queries, span, max_results, control)
            });
            GroupDone::First(hits, truncated)
        })
    }

    /// Start a group rescan (narrowing) over a copy of the hits, so that the
    /// list on screen is there to go back to.
    pub fn next(
        source: Arc<dyn MemorySource>,
        hits: Vec<GroupHit>,
        queries: Vec<GroupQuery>,
        span: u64,
    ) -> GroupJob {
        Job::start(JobKind::Next, move |control| {
            GroupDone::Next(group_rescan_with(&*source, &hits, &queries, span, control))
        })
    }
}
