//! End-to-end search latency against a real `toged` serving 500k files.
//!
//! Drives the shipped worker (`Mailbox` + `start`) and an offscreen
//! `AppWindow`, so it measures what a keystroke costs whatever the protocol
//! between client and daemon looks like:
//!
//! ```sh
//! cargo build --release -p toged
//! cargo test --release -p toge-ui -- --ignored --nocapture ui_daemon_latency
//! ```
//!
//! `TOGE_BENCH_DIR` keeps the generated tree between runs (default: a directory
//! under the system temp dir), so before/after digests are comparable.
#![allow(
    clippy::cast_precision_loss,
    reason = "durations are only formatted as approximate milliseconds here"
)]

use crate::model::{PAGE, Results};
use crate::worker::{Mailbox, results, start};
use slint::ComponentHandle;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};
use toge_core::ipc::DaemonStatus;
use toge_core::ipc::session::{
    MAX_SESSION_FRAME_SIZE, SessionClient, SessionOpen, SessionRequest, SessionResponse,
    SessionRow, SessionState, read_frame, write_frame,
};

const DIRS: usize = 5_000;
const FILES_PER_DIR: usize = 99;
const SAMPLES: usize = 100;
const WORDS: [&str; 10] = [
    "report", "invoice", "main", "index", "photo", "backup", "module", "notes", "config", "track",
];
const EXTENSIONS: [&str; 7] = ["rs", "txt", "jpg", "pdf", "json", "mkv", "toml"];
const QUERIES: [(&str, &str); 5] = [
    ("selective", "invoice_123451"),
    ("common", "report"),
    ("empty", ""),
    ("full scan", "o"),
    ("slow regex", "regex:[a-z]+o[a-z]*_[0-9]*7[0-9]*[.](rs|pdf)"),
];

type Event = Box<dyn FnOnce() + Send>;

struct Proxy(Sender<Event>);
impl EventLoopProxy for Proxy {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(&self, event: Event) -> Result<(), slint::EventLoopError> {
        self.0
            .send(event)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

struct Offscreen {
    window: Rc<MinimalSoftwareWindow>,
    events: Sender<Event>,
}
impl Platform for Offscreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Proxy(self.events.clone())))
    }
}

struct Search {
    /// Until the first rows appeared, provisional or not.
    first_rows: Duration,
    /// Until the final first page was shown.
    first_page: Duration,
    wakeups: usize,
}

/// The UI thread: runs posted events and counts them, one per loop wakeup.
struct Ui {
    window: crate::AppWindow,
    events: Receiver<Event>,
}
impl Ui {
    fn new() -> Self {
        let (send, events) = channel();
        slint::platform::set_platform(Box::new(Offscreen {
            window: MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer),
            events: send,
        }))
        .unwrap();
        let window = crate::AppWindow::new().unwrap();
        window.set_rows(slint::ModelRc::from(Rc::new(Results::default())));
        Self { window, events }
    }

    fn pump_for(&self, duration: Duration) -> usize {
        let deadline = Instant::now() + duration;
        let mut wakeups = 0;
        while let Ok(event) = self
            .events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            event();
            wakeups += 1;
        }
        wakeups
    }

    /// Submit a query and run the event loop until its first page is shown.
    fn search(&self, mailbox: &Mailbox, text: &str, immediate: bool) -> Search {
        while let Ok(event) = self.events.try_recv() {
            event();
        }
        // What the window's own edit handler does.
        self.window.set_busy(true);
        let started = Instant::now();
        mailbox.submit(text.into(), None, immediate);
        let (mut wakeups, mut first_rows) = (0, None);
        while self.window.get_busy() {
            self.events.recv_timeout(Duration::from_mins(1)).unwrap()();
            wakeups += 1;
            // Provisional rows are generation zero.
            if !self.window.get_busy() || results(&self.window).generation() == 0 {
                first_rows.get_or_insert_with(|| started.elapsed());
            }
        }
        let first_page = started.elapsed();
        assert!(!self.window.get_has_error(), "{}", self.window.get_status());
        Search {
            first_rows: first_rows.unwrap(),
            first_page,
            wakeups,
        }
    }
}

fn create_tree(root: &Path) {
    let marker = root.with_extension("complete");
    if marker.exists() {
        return;
    }
    std::thread::scope(|scope| {
        for worker in 0..8 {
            scope.spawn(move || {
                for dir in (worker..DIRS).step_by(8) {
                    let parent = root.join(format!("team_{:02}/project_{dir:04}", dir % 50));
                    std::fs::create_dir_all(&parent).unwrap();
                    for file in 0..FILES_PER_DIR {
                        let n = dir * FILES_PER_DIR + file;
                        let name = format!(
                            "{}_{n:06}.{}",
                            WORDS[n % WORDS.len()],
                            EXTENSIONS[n % EXTENSIONS.len()]
                        );
                        let file = std::fs::File::create(parent.join(name)).unwrap();
                        file.set_len((n * 7919 % 1_000_003 + 1) as u64).unwrap();
                        file.set_modified(
                            std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + n as u64),
                        )
                        .unwrap();
                    }
                }
            });
        }
    });
    std::fs::write(marker, "").unwrap();
}

struct DaemonProcess(std::process::Child);
impl Drop for DaemonProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_daemon(dir: &Path, socket: &Path) -> DaemonProcess {
    // target/release/deps/toge_ui-* -> target/release/toged
    let binary = std::env::current_exe()
        .unwrap()
        .ancestors()
        .nth(2)
        .unwrap()
        .join("toged");
    let child = std::process::Command::new(&binary)
        .arg("--clean")
        .arg("--socket")
        .arg(socket)
        .arg("--state-dir")
        .arg(dir.join("state"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("build toged with the same profile first");
    let daemon = DaemonProcess(child);
    let deadline = Instant::now() + Duration::from_mins(2);
    loop {
        if let Ok(status) = crate::client::status(socket)
            && status.status == DaemonStatus::Ready
        {
            assert!(status.indexed_count >= 500_000, "{status:?}");
            println!("indexed entries: {}", status.indexed_count);
            return daemon;
        }
        assert!(Instant::now() < deadline, "daemon did not become ready");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[derive(Default)]
struct Traffic {
    connections: AtomicUsize,
    requests: AtomicUsize,
}
impl Traffic {
    fn take(&self) -> (usize, usize) {
        (
            self.connections.swap(0, Ordering::Relaxed),
            self.requests.swap(0, Ordering::Relaxed),
        )
    }
}

/// Forward every connection to the daemon, counting connections and requests.
fn counting_proxy(listener: UnixListener, daemon: PathBuf) -> Arc<Traffic> {
    let traffic = Arc::new(Traffic::default());
    let counts = traffic.clone();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            counts.connections.fetch_add(1, Ordering::Relaxed);
            let upstream = UnixStream::connect(&daemon).unwrap();
            let (mut replies, mut back) =
                (upstream.try_clone().unwrap(), client.try_clone().unwrap());
            std::thread::spawn(move || {
                let _ = std::io::copy(&mut replies, &mut back);
                let _ = back.shutdown(std::net::Shutdown::Both);
            });
            let counts = counts.clone();
            let (mut client, mut upstream) = (client, upstream);
            std::thread::spawn(move || {
                while let Ok(Some(frame)) = read_frame(&mut client, MAX_SESSION_FRAME_SIZE) {
                    counts.requests.fetch_add(1, Ordering::Relaxed);
                    if write_frame(&mut upstream, &frame).is_err() {
                        break;
                    }
                }
                let _ = upstream.shutdown(std::net::Shutdown::Both);
            });
        }
    });
    traffic
}

/// First page and totals from the oldest session request, as ground truth.
fn reference(socket: &Path, text: &str) -> (SessionState, Vec<SessionRow>) {
    let mut session = SessionClient::open(
        UnixStream::connect(socket).unwrap(),
        SessionOpen {
            raw: text.into(),
            sort: None,
        },
    )
    .unwrap();
    let SessionResponse::Rows { state, rows, .. } = session
        .request(&SessionRequest::Fetch {
            offset: 0,
            len: PAGE,
        })
        .unwrap()
    else {
        panic!("expected rows")
    };
    (state, rows)
}

fn shown_rows(ui: &Ui) -> Vec<String> {
    let results = results(&ui.window);
    (0..results.total().min(PAGE))
        .map(|row| results.path(i32::try_from(row).unwrap()).unwrap())
        .collect()
}

fn percentile<T: Ord + Copy>(values: &mut [T], percent: usize) -> T {
    values.sort_unstable();
    values[(values.len() * percent).div_ceil(100).max(1) - 1]
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn point(link: &Path, target: &Path) {
    let _ = std::fs::remove_file(link);
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
#[ignore = "benchmark: indexes 500k generated files with a release toged"]
fn ui_daemon_latency() {
    let dir = std::env::var_os("TOGE_BENCH_DIR").map_or_else(
        || std::env::temp_dir().join("toge-ui-latency"),
        PathBuf::from,
    );
    let config_dir = dir.join("config/toge");
    std::fs::create_dir_all(&config_dir).unwrap();
    let config = toge_core::config::Config {
        roots: vec![dir.join("tree")],
        ..toge_core::config::Config::default_config()
    };
    config.save(&config_dir.join("config.toml")).unwrap();
    create_tree(&dir.join("tree"));

    let sockets = tempfile::tempdir().unwrap();
    // The worker resolves this once; repointing it switches between the daemon
    // and the counting proxy without restarting the worker.
    let link = sockets.path().join("ui.sock");
    // SAFETY: nothing else in this process reads the environment yet; the
    // worker threads and the daemon are started below.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
        std::env::set_var("XDG_STATE_HOME", dir.join("state"));
        std::env::set_var("TOGE_SOCKET", &link);
    }
    let daemon_socket = sockets.path().join("daemon/toged.sock");
    let _daemon = spawn_daemon(&dir, &daemon_socket);
    point(&link, &daemon_socket);

    let ui = Ui::new();
    let mailbox = Arc::new(Mailbox::default());
    start(mailbox.clone(), ui.window.as_weak(), false);

    for (_, text) in QUERIES.repeat(5) {
        ui.search(&mailbox, text, true);
    }
    println!("query\tmode\tfirst page median ms\tp95 ms\tfirst rows median ms\tUI wakeups");
    for (label, immediate, samples) in [("submit", true, SAMPLES), ("typed", false, 50)] {
        let mut runs = QUERIES.map(|_| Vec::new());
        for _ in 0..samples {
            for (query, runs) in QUERIES.iter().zip(&mut runs) {
                runs.push(ui.search(&mailbox, query.1, immediate));
            }
        }
        for (query, runs) in QUERIES.iter().zip(&runs) {
            let mut pages: Vec<_> = runs.iter().map(|run| run.first_page).collect();
            let mut rows: Vec<_> = runs.iter().map(|run| run.first_rows).collect();
            let mut wakeups: Vec<_> = runs.iter().map(|run| run.wakeups).collect();
            println!(
                "{}\t{label}\t{:.2}\t{:.2}\t{:.2}\t{}",
                query.0,
                ms(percentile(&mut pages, 50)),
                ms(percentile(&mut pages, 95)),
                ms(percentile(&mut rows, 50)),
                percentile(&mut wakeups, 50),
            );
        }
    }

    println!("query\ttotal_count\ttotal_size\tfirst page digest");
    for (label, text) in QUERIES {
        let (state, rows) = reference(&daemon_socket, text);
        ui.search(&mailbox, text, true);
        assert_eq!(
            shown_rows(&ui),
            rows.iter().map(|r| r.path.clone()).collect::<Vec<_>>()
        );
        assert_eq!(
            ui.window.get_result_summary(),
            crate::format::search_status(state.total_count, state.total_size, true)
        );
        let mut digest = DefaultHasher::new();
        for row in &rows {
            (&row.path, row.is_dir, row.size, row.modified_unix).hash(&mut digest);
        }
        println!(
            "{label}\t{}\t{}\t{:016x}",
            state.total_count,
            state.total_size,
            digest.finish()
        );
    }

    let proxy_socket = sockets.path().join("proxy.sock");
    let listener = UnixListener::bind(&proxy_socket).unwrap();
    let traffic = counting_proxy(listener, daemon_socket.clone());
    point(&link, &proxy_socket);
    ui.search(&mailbox, "", true);
    println!("query\tconnections\trequests (per keystroke)");
    for (label, text) in QUERIES {
        let (mut connections, mut requests) = (Vec::new(), Vec::new());
        for _ in 0..21 {
            ui.pump_for(Duration::from_millis(20));
            traffic.take();
            ui.search(&mailbox, text, true);
            // The index-summary poll is occasional; the median excludes it.
            let (opened, sent) = traffic.take();
            connections.push(opened);
            requests.push(sent);
        }
        println!(
            "{label}\t{}\t{}",
            percentile(&mut connections, 50),
            percentile(&mut requests, 50)
        );
    }

    ui.pump_for(Duration::from_secs(4));
    traffic.take();
    let wakeups = ui.pump_for(Duration::from_secs(5));
    println!("idle UI wakeups in 5 s: {wakeups}");
    println!("idle requests in 5 s: {}", traffic.take().1);
    mailbox.close();
}
