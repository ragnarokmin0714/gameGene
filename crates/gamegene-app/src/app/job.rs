//! Work on a background thread: every scan, search and lookup the window waits
//! for.
//!
//! A scan over a multi-GB game takes seconds, and doing it inline froze the whole
//! window. The worker shares the process through an `Arc`; the UI polls once per
//! frame, and a [`ScanControl`] carries progress one way and the cancel the other.

use gamegene_core::scan::ScanControl;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

/// Whether a job starts something or narrows it down (picks the progress label).
#[derive(Clone, Copy, PartialEq)]
pub enum JobKind {
    First,
    Next,
}

/// The worker panicked: there is no result, and waiting longer brings none.
#[derive(Debug, Clone, Copy)]
pub struct Crashed;

/// Work in flight that ends in a `T`.
pub struct Job<T> {
    pub kind: JobKind,
    control: Arc<ScanControl>,
    rx: Receiver<T>,
    cancelling: bool,
}

impl<T: Send + 'static> Job<T> {
    pub fn start(kind: JobKind, work: impl FnOnce(&ScanControl) -> T + Send + 'static) -> Job<T> {
        let control = Arc::new(ScanControl::new());
        let (tx, rx) = channel();
        let c = control.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(&c)); // nobody may be waiting any more
        });
        Job {
            kind,
            control,
            rx,
            cancelling: false,
        }
    }
}

impl<T> Job<T> {
    /// Fraction done in `0.0..=1.0`, or `None` before the total is known.
    pub fn fraction(&self) -> Option<f32> {
        let (done, total) = self.control.progress();
        (total > 0).then(|| (done as f32 / total as f32).clamp(0.0, 1.0))
    }

    /// Ask the work to stop; the job must still be polled until it returns.
    pub fn request_cancel(&mut self) {
        self.control.request_cancel();
        self.cancelling = true;
    }

    pub fn is_cancelling(&self) -> bool {
        self.cancelling
    }

    /// The result if the worker has ended, else `None` (still running).
    pub fn poll(&mut self) -> Option<Result<T, Crashed>> {
        match self.rx.try_recv() {
            Ok(done) => Some(Ok(done)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Crashed)),
        }
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        // Nobody will read the result. The thread ends at its next look at the
        // flag; waiting for that here would freeze the window.
        self.control.request_cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn wait<T: Send + 'static>(job: &mut Job<T>) -> Result<T, Crashed> {
        loop {
            if let Some(done) = job.poll() {
                return done;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A worker that died used to look like one still running, for ever.
    #[test]
    fn a_worker_that_panics_ends_the_job() {
        let mut job: Job<u8> = Job::start(JobKind::First, |_| panic!("on purpose"));
        assert!(wait(&mut job).is_err());
        let mut job = Job::start(JobKind::First, |_| 7);
        assert_eq!(wait(&mut job).unwrap(), 7);
    }

    #[test]
    fn dropping_a_job_stops_its_work() {
        let (tx, rx) = channel();
        drop(Job::start(JobKind::First, move |control| {
            while !control.is_cancelled() {
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = tx.send(());
        }));
        assert!(rx.recv_timeout(Duration::from_secs(10)).is_ok());
    }
}
