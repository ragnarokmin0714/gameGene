//! The watchpoint backend against a real process, on Windows.
//!
//! What can go wrong here cannot be seen any other way: the hardware ignores a
//! wrong register without an error, and a detach that leaves one set kills the
//! target on its next access. So this starts itself again as a target that keeps
//! writing one value, watches that value, stops, and checks the target lives on.

#[cfg(not(windows))]
fn main() {
    println!("skipped: watchpoints exist only on Windows");
}

#[cfg(windows)]
fn main() {
    if std::env::args().nth(1).as_deref() == Some(target::ARG) {
        target::run();
    } else {
        live::finds_the_writers_and_leaves_the_target_running();
        println!("watch_live: ok");
    }
}

/// The process being watched. Answers one line for each line it is sent, and
/// exits when its input ends, as it does if the test itself fails.
#[cfg(windows)]
mod target {
    use std::io::BufRead;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::mpsc::channel;
    use windows::Win32::System::Threading::GetCurrentThreadId;

    pub const ARG: &str = "watch-target";

    static VALUE: AtomicU32 = AtomicU32::new(0);

    /// Start a thread that never stops writing `VALUE`, and return its id.
    fn writer() -> u32 {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            tx.send(unsafe { GetCurrentThreadId() }).unwrap();
            loop {
                VALUE.fetch_add(1, Ordering::Relaxed);
                std::hint::spin_loop();
            }
        });
        rx.recv().unwrap()
    }

    pub fn run() {
        println!("{}", VALUE.as_ptr() as u64);
        println!("{}", writer());
        for line in std::io::stdin().lock().lines() {
            match line.unwrap().as_str() {
                "writer" => println!("{}", writer()),
                _ => println!("{}", VALUE.load(Ordering::Relaxed)),
            }
        }
        std::process::exit(0);
    }
}

#[cfg(windows)]
mod live {
    use super::target;
    use gamegene_core::watch::{WatchControl, WatchKind, WatchRequest, WatchWidth};
    use gamegene_platform::watch_win::{run_watch, RawHit};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, ChildStdin, Command, Stdio};
    use std::sync::mpsc::{channel, Receiver};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// Far longer than anything here takes, so a hang fails instead of waiting.
    const LIMIT: Duration = Duration::from_secs(30);

    struct Target {
        child: Child,
        input: ChildStdin,
        output: Receiver<u64>,
    }

    impl Target {
        fn start() -> Target {
            let mut child = Command::new(std::env::current_exe().unwrap())
                .arg(target::ARG)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let (tx, output) = channel();
            let lines = BufReader::new(child.stdout.take().unwrap()).lines();
            std::thread::spawn(move || {
                for line in lines.map_while(Result::ok) {
                    let _ = tx.send(line.parse().unwrap());
                }
            });
            let input = child.stdin.take().unwrap();
            Target {
                child,
                input,
                output,
            }
        }

        fn answer(&mut self) -> u64 {
            self.output.recv_timeout(LIMIT).unwrap_or_else(|_| {
                panic!("the target is gone or hangs: {:?}", self.child.try_wait())
            })
        }

        fn ask(&mut self, question: &str) -> u64 {
            // A dead target is reported by `answer`.
            let _ = writeln!(self.input, "{question}");
            self.answer()
        }
    }

    /// The next hit made by `thread_id`.
    fn hit_by(thread_id: u64, hits: &Receiver<RawHit>) -> RawHit {
        let end = Instant::now() + LIMIT;
        while Instant::now() < end {
            let hit = (hits.recv_timeout(LIMIT)).expect("the watch found nothing or ended");
            if u64::from(hit.thread_id) == thread_id {
                return hit;
            }
        }
        panic!("thread {thread_id} was never seen writing");
    }

    pub fn finds_the_writers_and_leaves_the_target_running() {
        let mut target = Target::start();
        let addr = target.answer();
        let mut writers = vec![target.answer()];
        let pid = target.child.id();
        let modules = gamegene_platform::attach(pid).unwrap().modules();

        // Several times over: stopping races the threads that are writing.
        for round in 0..5 {
            let control = Arc::new(WatchControl::new());
            let (tx, hits) = channel();
            let request = WatchRequest {
                addr,
                width: WatchWidth::B4,
                kind: WatchKind::Write,
            };
            let watch = std::thread::spawn({
                let control = control.clone();
                move || run_watch(pid, vec![request], control, tx)
            });

            // Threads from before the attach, then one started under it.
            for &writer in &writers {
                let hit = hit_by(writer, &hits);
                assert!(
                    modules[0].contains(hit.rip),
                    "round {round}: {:#x} is not in {:?}",
                    hit.rip,
                    modules[0]
                );
            }
            if round < 3 {
                writers.push(target.ask("writer"));
                hit_by(writers[writers.len() - 1], &hits);
            }

            control.request_stop();
            watch.join().unwrap().unwrap();

            // Every writer writes at once now, so a register left set, or a hit
            // left undelivered, ends the target here.
            std::thread::sleep(Duration::from_millis(100));
            let before = target.ask("value");
            std::thread::sleep(Duration::from_millis(50));
            assert_ne!(
                target.ask("value"),
                before,
                "round {round}: writing stopped"
            );
        }
        assert!(target.child.try_wait().unwrap().is_none());
    }
}
