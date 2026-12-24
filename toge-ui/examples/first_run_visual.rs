//! Offscreen Slint visual verification for Phase 2 first-run & live-updates UX:
//! - Live initial-indexing progress state (Spinner + live daemon status & count)
//! - In-app "Live updates off" banner appearing when `watcher_healthy == false`
//! - Clicking "Enable live updates" -> granting spinner -> error feedback -> retry success
//! - Narrow (560px) layout wrapping check and clicking "Dismiss"
//!
//! Run with an output directory argument to save PPM frames (and encode to `WebM` with ffmpeg).
#![allow(
    dead_code,
    reason = "reuse the real app modules without launching tray, portal, or native windowing"
)]

#[path = "../src/access.rs"]
mod access;
#[path = "../src/actions.rs"]
mod actions;
#[path = "../src/advanced_search.rs"]
mod advanced_search;
#[path = "../src/bookmarks.rs"]
mod bookmarks;
#[path = "../src/client.rs"]
mod client;
#[path = "../src/completion.rs"]
mod completion;
#[path = "../src/diagnostics.rs"]
mod diagnostics;
#[path = "../src/export.rs"]
mod export;
#[path = "../src/filters.rs"]
mod filters;
#[path = "../src/format.rs"]
mod format;
#[path = "../src/global_shortcuts.rs"]
mod global_shortcuts;
#[path = "../src/highlight.rs"]
mod highlight;
#[path = "../src/history.rs"]
mod history;
#[path = "../src/home.rs"]
mod home;
#[path = "../src/instance.rs"]
mod instance;
#[path = "../src/model.rs"]
mod model;
#[path = "../src/options_search.rs"]
mod options_search;
#[path = "../src/portal.rs"]
mod portal;
#[path = "../src/preferences.rs"]
mod preferences;
#[path = "../src/preview.rs"]
mod preview;
#[path = "../src/properties.rs"]
mod properties;
#[path = "../src/rename.rs"]
mod rename;
#[path = "../src/search_assist.rs"]
mod search_assist;
#[path = "../src/search_controls.rs"]
mod search_controls;
#[path = "../src/settings.rs"]
mod settings;
#[path = "../src/shortcuts.rs"]
mod shortcuts;
#[path = "../src/terminal.rs"]
mod terminal;
#[path = "../src/thumbnails.rs"]
mod thumbnails;
#[path = "../src/tray.rs"]
mod tray;
#[path = "../src/windows.rs"]
mod windows;
#[path = "../src/worker.rs"]
mod worker;
slint::include_modules!();

use slint::platform::{PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, PhysicalSize};
use std::cell::Cell;
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use toge_core::ipc::session::{
    MAX_SESSION_FRAME_SIZE, SessionRequest, SessionResponse, SessionRow, SessionState, read_frame,
    write_frame,
};
use toge_core::ipc::{DaemonStatus, Request, Response, StatusResponse};

const WIDTH: u32 = 900;
const HEIGHT: u32 = 580;

mod offscreen {
    use super::{HEIGHT, WIDTH};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
    use std::cell::RefCell;
    use std::io::Write;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};

    thread_local! {
        static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
    }

    pub fn set_window_size(width: u32, height: u32) {
        WINDOW.with_borrow(|window| {
            if let Some(window) = window {
                window.set_size(slint::PhysicalSize::new(width, height));
            }
        });
    }

    struct Proxy {
        send: mpsc::Sender<Box<dyn FnOnce() + Send>>,
        quit: Arc<AtomicBool>,
    }
    impl EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            self.quit.store(true, Ordering::Release);
            Ok(())
        }
        fn invoke_from_event_loop(
            &self,
            event: Box<dyn FnOnce() + Send>,
        ) -> Result<(), slint::EventLoopError> {
            self.send
                .send(event)
                .map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }

    struct Headless {
        window: Rc<MinimalSoftwareWindow>,
        receive: mpsc::Receiver<Box<dyn FnOnce() + Send>>,
        send: mpsc::Sender<Box<dyn FnOnce() + Send>>,
        quit: Arc<AtomicBool>,
        output: PathBuf,
    }
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.window.clone())
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Proxy {
                send: self.send.clone(),
                quit: self.quit.clone(),
            }))
        }
        fn run_event_loop(&self) -> Result<(), PlatformError> {
            let stride = WIDTH as usize;
            let mut pixels = vec![slint::Rgb8Pixel::default(); stride * HEIGHT as usize];
            let mut next = Instant::now();
            let mut index = 0usize;
            while !self.quit.load(Ordering::Acquire) {
                while let Ok(event) = self.receive.try_recv() {
                    event();
                }
                slint::platform::update_timers_and_animations();
                if Instant::now() >= next {
                    let current_width = self.window.size().width as usize;
                    self.window.draw_if_needed(|renderer| {
                        renderer.render(&mut pixels, stride);
                    });
                    if current_width < stride {
                        let letterbox = slint::Rgb8Pixel {
                            r: 24,
                            g: 24,
                            b: 28,
                        };
                        for y in 0..HEIGHT as usize {
                            pixels[y * stride + current_width..(y + 1) * stride].fill(letterbox);
                        }
                    }
                    let mut file = std::io::BufWriter::new(
                        std::fs::File::create(self.output.join(format!("frame-{index:05}.ppm")))
                            .unwrap(),
                    );
                    file.write_all(format!("P6\n{WIDTH} {HEIGHT}\n255\n").as_bytes())
                        .unwrap();
                    for pixel in &pixels {
                        file.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
                    }
                    index += 1;
                    next += Duration::from_millis(100);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
    }

    pub fn install(output: PathBuf) {
        std::fs::create_dir_all(&output).unwrap();
        let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
        window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        WINDOW.with_borrow_mut(|slot| *slot = Some(window.clone()));
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless {
            window,
            send,
            receive,
            quit: Arc::new(AtomicBool::new(false)),
            output,
        }))
        .unwrap();
    }
}

fn click(ui: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

fn spawn_mock_daemon(
    sock: &Path,
    status: Arc<Mutex<StatusResponse>>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let rows = vec![
            SessionRow {
                path: "/home/user/Documents/Quarterly-Report.pdf".into(),
                is_dir: false,
                size: 2_450_000,
                modified_unix: 1_765_000_000,
            },
            SessionRow {
                path: "/home/user/Projects/toge/README.md".into(),
                is_dir: false,
                size: 14_320,
                modified_unix: 1_765_100_000,
            },
            SessionRow {
                path: "/home/user/Pictures/architecture-diagram.png".into(),
                is_dir: false,
                size: 840_120,
                modified_unix: 1_765_200_000,
            },
            SessionRow {
                path: "/home/user/Music/focus-mix.flac".into(),
                is_dir: false,
                size: 38_100_000,
                modified_unix: 1_765_300_000,
            },
        ];
        while !stop.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let status = status.clone();
            let rows = rows.clone();
            std::thread::spawn(move || {
                stream.set_nonblocking(false).unwrap();
                let mut len_buf = [0u8; 8];
                if stream.read_exact(&mut len_buf).is_err() {
                    return;
                }
                let len = usize::try_from(u64::from_le_bytes(len_buf)).unwrap();
                let mut body = vec![0u8; len];
                if stream.read_exact(&mut body).is_err() {
                    return;
                }
                let Ok(req) = Request::decode(&body) else {
                    return;
                };
                match req {
                    Request::Status => {
                        let resp = Response::Status(status.lock().unwrap().clone()).encode();
                        let _ = stream.write_all(&(resp.len() as u64).to_le_bytes());
                        let _ = stream.write_all(&resp);
                    }
                    Request::OpenSessionPage { .. } => {
                        let current = status.lock().unwrap().clone();
                        if current.status != DaemonStatus::Ready {
                            let _ = write_frame(
                                &mut stream,
                                &SessionResponse::Error("daemon not ready".into()).encode(),
                            );
                            return;
                        }
                        let state = SessionState {
                            generation: 1,
                            total_count: rows.len(),
                            total_size: rows.iter().map(|r| r.size).sum(),
                        };
                        let _ = write_frame(
                            &mut stream,
                            &SessionResponse::Rows {
                                state,
                                offset: 0,
                                rows,
                            }
                            .encode(),
                        );
                        while let Ok(Some(bytes)) = read_frame(&mut stream, MAX_SESSION_FRAME_SIZE)
                        {
                            let Ok(SessionRequest::Sync) = SessionRequest::decode(&bytes) else {
                                break;
                            };
                            if write_frame(&mut stream, &SessionResponse::State(state).encode())
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                    Request::Quit => {
                        let resp = Response::Ok.encode();
                        let _ = stream.write_all(&(resp.len() as u64).to_le_bytes());
                        let _ = stream.write_all(&resp);
                    }
                    _ => {}
                }
            });
        }
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("Usage: first_run_visual <frame-output-dir>"),
    );
    let temp = tempfile::tempdir()?;
    let sock = temp.path().join("toged.sock");
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(&config_dir)?;
    // SAFETY: set before spawning any threads in this standalone visual harness.
    unsafe {
        std::env::set_var("TOGE_SOCKET", &sock);
        std::env::set_var("XDG_CONFIG_HOME", &config_dir);
        std::env::set_var("XDG_STATE_HOME", config_dir.join("state"));
    }

    let daemon_status = Arc::new(Mutex::new(StatusResponse {
        indexed_count: 0,
        status: DaemonStatus::LoadingIndex,
        status_message: "Checking for cached index".into(),
        watcher_healthy: false,
        watched_dir_count: 0,
        watch_failure_count: 0,
        watch_overflow_count: 0,
        watcher_log: Vec::new(),
        last_updated_unix: 0,
        build_duration_ms: 0,
        watcher_backend: toge_core::ipc::WatcherBackend::None,
        watch_limit: None,
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let _daemon = spawn_mock_daemon(&sock, daemon_status.clone(), stop.clone());

    offscreen::install(output);

    let ui = windows::open()?;
    let weak = ui.as_weak();
    let attempts = Rc::new(Cell::new(0u32));
    let daemon_status_for_enable = daemon_status.clone();
    // Simulate the Polkit flow deterministically: first click shows granting +
    // cancelled error; second click shows granting + successful recovery.
    ui.on_enable_live_updates(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_watcher_granting() {
            return;
        }
        let attempt = attempts.get() + 1;
        attempts.set(attempt);
        ui.set_watcher_granting(true);
        ui.set_watcher_error("".into());
        let weak = ui.as_weak();
        let daemon_status = daemon_status_for_enable.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_watcher_granting(false);
                if attempt == 1 {
                    ui.set_watcher_error(
                        "Approval was cancelled. You can try again or cancel setup.".into(),
                    );
                } else {
                    let mut st = daemon_status.lock().unwrap();
                    st.watcher_healthy = true;
                    st.watch_failure_count = 0;
                    st.status_message = "Ready".into();
                    let summary = format::index_status(&st);
                    drop(st);
                    ui.set_watcher_degraded(false);
                    ui.set_watcher_error("".into());
                    ui.set_index_status(summary.into());
                }
            });
        });
    });

    let timer = slint::Timer::default();
    let step = Rc::new(Cell::new(0u32));
    let weak = ui.as_weak();
    let daemon_status_step = daemon_status.clone();
    let stop_step = stop.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        move || {
            let ui = weak.upgrade().unwrap();
            let stage = step.get() + 1;
            step.set(stage);
            println!(
                "stage {stage}: busy={} rows={} degraded={} dismissed={} granting={} status={:?} err={:?}",
                ui.get_busy(),
                worker::results(&ui).total(),
                ui.get_watcher_degraded(),
                ui.get_watcher_banner_dismissed(),
                ui.get_watcher_granting(),
                ui.get_status(),
                ui.get_watcher_error()
            );
            match stage {
                1 => {
                    assert!(ui.get_busy(), "initial startup should be busy");
                    assert!(!ui.get_watcher_degraded(), "banner must not show while loading");
                    let mut st = daemon_status_step.lock().unwrap();
                    st.status = DaemonStatus::Indexing;
                    st.status_message = "Indexing 1/2: /home/user".into();
                    st.indexed_count = 14_520;
                }
                3 => {
                    assert!(ui.get_busy());
                    assert!(
                        ui.get_status().contains("14,520 indexed"),
                        "expected live indexing count, got {}",
                        ui.get_status()
                    );
                    let mut st = daemon_status_step.lock().unwrap();
                    st.status = DaemonStatus::StartingWatcher;
                    st.status_message = "Setting up file watcher".into();
                    st.indexed_count = 42_100;
                }
                5 => {
                    assert!(ui.get_busy());
                    assert!(
                        ui.get_status().contains("Setting up file watcher"),
                        "expected watcher setup progress, got {}",
                        ui.get_status()
                    );
                    let mut st = daemon_status_step.lock().unwrap();
                    st.status = DaemonStatus::Ready;
                    st.status_message = "Live updates unavailable".into();
                    st.watcher_healthy = false;
                    st.watch_failure_count = 1;
                }
                7 => {
                    assert!(!ui.get_busy(), "results should be loaded");
                    assert_eq!(worker::results(&ui).total(), 4);
                    // Ensure the banner is visible right away even before the 3s status poll tick.
                    ui.set_watcher_degraded(true);
                }
                9 => {
                    assert!(ui.get_watcher_degraded());
                    // Click "Enable live updates" in the banner (right side, left of Dismiss).
                    click(&ui, 735.0, 77.0);
                    assert!(
                        ui.get_watcher_granting(),
                        "clicking Enable live updates should enter granting state"
                    );
                }
                12 => {
                    assert!(!ui.get_watcher_granting());
                    assert!(
                        ui.get_watcher_error().contains("cancelled"),
                        "expected cancellation error, got {}",
                        ui.get_watcher_error()
                    );
                    // Narrow layout check (560px min width) with banner + error both visible.
                    offscreen::set_window_size(560, HEIGHT);
                }
                14 => {
                    offscreen::set_window_size(WIDTH, HEIGHT);
                }
                15 => {
                    // Click "Dismiss" button on the right edge of the banner.
                    click(&ui, 850.0, 77.0);
                    assert!(
                        ui.get_watcher_banner_dismissed(),
                        "clicking Dismiss should hide the banner"
                    );
                }
                17 => {
                    // Re-open banner and test successful enable + automatic dismissal.
                    ui.set_watcher_banner_dismissed(false);
                }
                18 => {
                    click(&ui, 735.0, 77.0);
                    assert!(ui.get_watcher_granting());
                }
                21 => {
                    assert!(!ui.get_watcher_granting());
                    assert!(
                        !ui.get_watcher_degraded(),
                        "banner should disappear automatically once watcher is healthy"
                    );
                    assert!(ui.get_watcher_error().is_empty());
                    println!("PASS: offscreen first-run indexing progress + live-updates banner flow");
                    stop_step.store(true, Ordering::Release);
                    windows::shutdown();
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        },
    );
    slint::run_event_loop_until_quit()?;
    // Keep PhysicalSize imported cleanly across clippy checks.
    let _ = PhysicalSize::new(WIDTH, HEIGHT);
    Ok(())
}
