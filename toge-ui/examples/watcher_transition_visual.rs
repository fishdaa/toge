//! Offscreen Slint visual verification for `inotify` -> `fanotify` transition:
//! 1. `OptionsWindow` -> General in healthy `inotify` mode (active count/limit + "Upgrade to fanotify…")
//! 2. `OptionsWindow` -> General with >80% inotify watch headroom warning
//! 3. Clicking "Upgrade to fanotify…" -> granting spinner -> live transition to `fanotify` mode
//! 4. `AppWindow` in mid-run `ENOSPC` degraded state (explicit watch-limit banner + narrow 560px wrap check)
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

use slint::ComponentHandle;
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
use toge_core::ipc::{DaemonStatus, Request, Response, StatusResponse, WatcherBackend};

const WIDTH: u32 = 900;
const HEIGHT: u32 = 580;

mod offscreen {
    use super::{HEIGHT, WIDTH};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
    use std::cell::{Cell, RefCell};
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
        static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(Vec::new()) };
        static ACTIVE: Cell<usize> = const { Cell::new(0) };
    }

    pub fn set_active(index: usize, width: u32, height: u32) {
        ACTIVE.set(index);
        WINDOWS.with_borrow(|windows| {
            if let Some(window) = windows.get(index) {
                window.set_size(slint::PhysicalSize::new(width, height));
                window.request_redraw();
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
        receive: mpsc::Receiver<Box<dyn FnOnce() + Send>>,
        send: mpsc::Sender<Box<dyn FnOnce() + Send>>,
        quit: Arc<AtomicBool>,
        output: PathBuf,
    }
    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer);
            window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
            let index = WINDOWS.with_borrow_mut(|windows| {
                windows.push(window.clone());
                windows.len() - 1
            });
            ACTIVE.set(index);
            Ok(window)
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
            let letterbox = slint::Rgb8Pixel {
                r: 24,
                g: 24,
                b: 28,
            };
            let mut next = Instant::now();
            let mut index = 0usize;
            while !self.quit.load(Ordering::Acquire) {
                while let Ok(event) = self.receive.try_recv() {
                    event();
                }
                slint::platform::update_timers_and_animations();
                if Instant::now() >= next {
                    let active = ACTIVE.get();
                    let window = WINDOWS.with_borrow(|windows| windows.get(active).cloned());
                    if let Some(window) = window {
                        let size = window.size();
                        let current_width = (size.width as usize).min(stride);
                        let current_height = (size.height as usize).min(HEIGHT as usize);
                        window.draw_if_needed(|renderer| {
                            renderer.render(&mut pixels, stride);
                        });
                        if current_width < stride {
                            for y in 0..current_height {
                                pixels[y * stride + current_width..(y + 1) * stride]
                                    .fill(letterbox);
                            }
                        }
                        if current_height < HEIGHT as usize {
                            pixels[current_height * stride..].fill(letterbox);
                        }
                        let mut file = std::io::BufWriter::new(
                            std::fs::File::create(
                                self.output.join(format!("frame-{index:05}.ppm")),
                            )
                            .unwrap(),
                        );
                        file.write_all(format!("P6\n{WIDTH} {HEIGHT}\n255\n").as_bytes())
                            .unwrap();
                        for pixel in &pixels {
                            file.write_all(&[pixel.r, pixel.g, pixel.b]).unwrap();
                        }
                        index += 1;
                    }
                    next += Duration::from_millis(100);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
    }

    pub fn install(output: PathBuf) {
        std::fs::create_dir_all(&output).unwrap();
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless {
            send,
            receive,
            quit: Arc::new(AtomicBool::new(false)),
            output,
        }))
        .unwrap();
    }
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
                path: "/home/user/Projects/toge/toge-core/src/sys/inotify.rs".into(),
                is_dir: false,
                size: 18_940,
                modified_unix: 1_765_200_000,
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

fn apply_options_status(opt: &OptionsWindow, status: &StatusResponse) {
    let view = format::live_updates_view(status, worker::watcher_degraded(status));
    opt.set_live_updates_status(view.status_text.into());
    opt.set_live_updates_headroom_note(view.headroom_note.into());
    opt.set_live_updates_active(view.active);
    opt.set_live_updates_degraded(view.degraded);
    opt.set_live_updates_can_upgrade(view.can_upgrade);
    opt.set_live_updates_action_label(view.action_label.into());
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = PathBuf::from(
        std::env::args()
            .nth(1)
            .expect("pass an output directory for captured frames"),
    );
    let temp = tempfile::tempdir()?;
    let sock = temp.path().join("toged.sock");
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(config_dir.join("toge"))?;
    std::fs::write(
        config_dir.join("toge/config.toml"),
        "roots = [\"/home/user\"]\nexclude_folders = [\"node_modules\", \"target\"]\nindex_size = true\n",
    )?;
    // SAFETY: single-threaded setup before spawning background threads.
    unsafe {
        std::env::set_var("TOGE_SOCKET", &sock);
        std::env::set_var("XDG_CONFIG_HOME", &config_dir);
        std::env::set_var("XDG_STATE_HOME", config_dir.join("state"));
    }

    let daemon_status = Arc::new(Mutex::new(StatusResponse {
        indexed_count: 128_450,
        status: DaemonStatus::Ready,
        status_message: "Indexed 128450 entries in 140ms".into(),
        watcher_healthy: true,
        watched_dir_count: 4_120,
        watch_failure_count: 0,
        watch_overflow_count: 0,
        watcher_log: Vec::new(),
        last_updated_unix: 0,
        build_duration_ms: 140,
        watcher_backend: WatcherBackend::Inotify,
        watch_limit: Some(207_486),
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let _daemon = spawn_mock_daemon(&sock, daemon_status.clone(), stop.clone());

    offscreen::install(output);

    // Window 0: AppWindow (background initially; shown in stage 4 for ENOSPC banner)
    let app_ui = windows::open()?;
    // Window 1: OptionsWindow (shown first for inotify -> headroom -> fanotify transition)
    let opt_ui = windows::create_options_window()?;
    offscreen::set_active(1, 760, 580);
    opt_ui.show()?;

    // Deterministic Polkit upgrade handler for headless verification
    let opt_weak_upgrade = opt_ui.as_weak();
    let status_for_upgrade = daemon_status.clone();
    opt_ui.on_enable_live_updates(move || {
        let Some(opt) = opt_weak_upgrade.upgrade() else {
            return;
        };
        opt.set_live_updates_granting(true);
        opt.set_error_message("".into());
        opt.set_general_message("".into());
        let opt_done = opt.as_weak();
        let status_done = status_for_upgrade.clone();
        slint::Timer::single_shot(Duration::from_millis(800), move || {
            let new_status = {
                let mut st = status_done.lock().unwrap();
                st.watcher_backend = WatcherBackend::Fanotify;
                st.watcher_healthy = true;
                st.watched_dir_count = 2;
                st.watch_limit = None;
                st.watch_failure_count = 0;
                st.clone()
            };
            if let Some(opt) = opt_done.upgrade() {
                opt.set_live_updates_granting(false);
                apply_options_status(&opt, &new_status);
                opt.set_general_message("Switched to fanotify live updates.".into());
            }
        });
    });

    let timer = slint::Timer::default();
    let step = Rc::new(Cell::new(0u32));
    let app_weak = app_ui.as_weak();
    let opt_weak = opt_ui.as_weak();
    let status_step = daemon_status.clone();
    let stop_step = stop.clone();

    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        move || {
            let app = app_weak.upgrade().unwrap();
            let opt = opt_weak.upgrade().unwrap();
            let stage = step.get() + 1;
            step.set(stage);
            println!(
                "stage {stage}: opt_status={:?} headroom={:?} can_upgrade={} granting={} app_degraded={} app_banner={:?}",
                opt.get_live_updates_status(),
                opt.get_live_updates_headroom_note(),
                opt.get_live_updates_can_upgrade(),
                opt.get_live_updates_granting(),
                app.get_watcher_degraded(),
                app.get_watcher_banner_text(),
            );
            match stage {
                2 => {
                    // Verify healthy inotify state in OptionsWindow -> General
                    assert_eq!(
                        opt.get_live_updates_status(),
                        "Active: inotify (4,120 / 207,486 directories)"
                    );
                    assert!(opt.get_live_updates_active());
                    assert!(opt.get_live_updates_can_upgrade());
                    assert_eq!(opt.get_live_updates_action_label(), "Upgrade to fanotify…");
                    assert_eq!(opt.get_live_updates_headroom_note(), "");
                }
                4 => {
                    // Simulate >80% inotify watch usage -> non-intrusive headroom note
                    let high = {
                        let mut st = status_step.lock().unwrap();
                        st.watched_dir_count = 177_000;
                        st.clone()
                    };
                    apply_options_status(&opt, &high);
                    assert!(
                        opt.get_live_updates_headroom_note().contains("85%"),
                        "expected 85% headroom warning"
                    );
                    assert!(opt.get_live_updates_can_upgrade());
                }
                7 => {
                    // Trigger one-click "Upgrade to fanotify…" flow
                    opt.invoke_enable_live_updates();
                    assert!(opt.get_live_updates_granting());
                }
                10 => {
                    // Verify live transition to fanotify completed
                    assert!(!opt.get_live_updates_granting());
                    assert_eq!(
                        opt.get_live_updates_status(),
                        "Active: fanotify (system-wide, 2 filesystems)"
                    );
                    assert!(!opt.get_live_updates_can_upgrade());
                    assert_eq!(opt.get_live_updates_headroom_note(), "");
                    assert_eq!(
                        opt.get_general_message(),
                        "Switched to fanotify live updates."
                    );
                }
                13 => {
                    // Switch to AppWindow and verify mid-run ENOSPC degraded banner
                    let enospc = {
                        let mut st = status_step.lock().unwrap();
                        st.watcher_backend = WatcherBackend::Inotify;
                        st.watcher_healthy = false;
                        st.watched_dir_count = 207_486;
                        st.watch_limit = Some(207_486);
                        st.watch_failure_count = 1;
                        st.status_message = "Live updates unavailable: ENOSPC: inotify watch limit reached while watching new subdirectory (fs.inotify.max_user_watches (207486)); upgrade to fanotify for unlimited watching".into();
                        st.clone()
                    };
                    let (banner_text, action_label) = format::watcher_banner_copy(&enospc);
                    app.set_watcher_degraded(true);
                    app.set_watcher_banner_dismissed(false);
                    app.set_watcher_banner_text(banner_text.into());
                    app.set_watcher_action_label(action_label.into());
                    app.set_index_status(format::index_status(&enospc).into());
                    app.set_index_health(format::index_health(Some(&enospc)));
                    offscreen::set_active(0, WIDTH, HEIGHT);
                    assert!(app.get_watcher_degraded() && !app.get_index_healthy());
                    assert!(app.get_watcher_banner_text().contains("watch limit"));
                    assert_eq!(app.get_watcher_action_label(), "Upgrade to fanotify…");
                }
                16 => {
                    // Narrow layout check (560px) for ENOSPC banner wrapping
                    offscreen::set_active(0, 560, HEIGHT);
                }
                19 => {
                    println!("PASS: offscreen inotify-to-fanotify visual verification");
                    stop_step.store(true, Ordering::Release);
                    windows::shutdown();
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        },
    );

    slint::run_event_loop_until_quit()?;
    Ok(())
}
