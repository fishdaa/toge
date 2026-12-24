//! Offscreen Slint visual verification for Phase 3 daily-use UI polish:
//! - Search input + Clear (`×`) button + Escape behavior (clear then dismiss)
//! - Query Help (`?`) popover open, Escape dismiss, and click-outside dismiss
//! - Preview pane toggle (collapse & expand, persisted to `slint-ui.toml`, plus 560px narrow check)
//! - Context menu with right-aligned shortcut hints and content-sized height
//! - Expanded `OptionsWindow` (General / Folders / Shortcuts tabs) + `AboutWindow` version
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

use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

    pub fn set_active_size(width: u32, height: u32) {
        let index = ACTIVE.get();
        WINDOWS.with_borrow(|windows| {
            if let Some(window) = windows.get(index) {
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

fn click_button(window: &slint::Window, x: f32, y: f32, button: PointerEventButton) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn click(window: &slint::Window, x: f32, y: f32) {
    click_button(window, x, y, PointerEventButton::Left);
}

fn right_click(window: &slint::Window, x: f32, y: f32) {
    click_button(window, x, y, PointerEventButton::Right);
}

fn press_key(window: &slint::Window, text: slint::SharedString) {
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn type_text(window: &slint::Window, text: &str) {
    for ch in text.chars() {
        press_key(window, ch.to_string().into());
    }
}

fn spawn_mock_daemon(
    sock: &Path,
    status: Arc<Mutex<StatusResponse>>,
    reindex_count: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let listener = UnixListener::bind(sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    std::thread::spawn(move || {
        let all_rows = vec![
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
                path: "/home/user/Documents/Annual-Report.pdf".into(),
                is_dir: false,
                size: 5_120_000,
                modified_unix: 1_765_300_000,
            },
        ];
        while !stop.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            };
            let status = status.clone();
            let all_rows = all_rows.clone();
            let reindex_count = reindex_count.clone();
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
                    Request::Reindex => {
                        reindex_count.fetch_add(1, Ordering::Relaxed);
                        let resp = Response::Ok.encode();
                        let _ = stream.write_all(&(resp.len() as u64).to_le_bytes());
                        let _ = stream.write_all(&resp);
                    }
                    Request::OpenSessionPage { open, .. } => {
                        let needle = open.raw.trim().to_ascii_lowercase();
                        let rows: Vec<_> = if needle.is_empty() {
                            all_rows
                        } else {
                            all_rows
                                .into_iter()
                                .filter(|r| r.path.to_ascii_lowercase().contains(&needle))
                                .collect()
                        };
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
                                rows: rows.clone(),
                            }
                            .encode(),
                        );
                        while let Ok(Some(bytes)) = read_frame(&mut stream, MAX_SESSION_FRAME_SIZE)
                        {
                            let Ok(req) = SessionRequest::decode(&bytes) else {
                                break;
                            };
                            let response = match req {
                                SessionRequest::Sync
                                | SessionRequest::Resort { .. }
                                | SessionRequest::Reconcile { .. } => SessionResponse::State(state),
                                SessionRequest::Fetch { offset, len } => {
                                    let slice =
                                        rows.iter().skip(offset).take(len).cloned().collect();
                                    SessionResponse::Rows {
                                        state,
                                        offset,
                                        rows: slice,
                                    }
                                }
                                SessionRequest::Locate { path } => {
                                    let position = rows.iter().position(|r| r.path == path);
                                    SessionResponse::Located { state, position }
                                }
                            };
                            if write_frame(&mut stream, &response.encode()).is_err() {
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
            .expect("Usage: daily_ui_visual <frame-output-dir>"),
    );
    let temp = tempfile::tempdir()?;
    let sock = temp.path().join("toged.sock");
    let config_dir = temp.path().join("config");
    std::fs::create_dir_all(&config_dir)?;
    // Seed a realistic config.toml for the Options -> Folders tab.
    let mut initial_cfg = toge_core::config::Config::default_config();
    initial_cfg.roots = vec![PathBuf::from("/home/user"), PathBuf::from("/srv/media")];
    initial_cfg.exclude_folders = vec!["target".into(), ".git".into()];
    initial_cfg.save(&config_dir.join("toge/config.toml"))?;

    // SAFETY: set before spawning any threads in this standalone visual harness.
    unsafe {
        std::env::set_var("TOGE_SOCKET", &sock);
        std::env::set_var("XDG_CONFIG_HOME", &config_dir);
        std::env::set_var("XDG_STATE_HOME", config_dir.join("state"));
    }

    let daemon_status = Arc::new(Mutex::new(StatusResponse {
        indexed_count: 42_100,
        status: DaemonStatus::Ready,
        status_message: "Live updates unavailable".into(),
        watcher_healthy: false,
        watched_dir_count: 0,
        watch_failure_count: 1,
        watch_overflow_count: 0,
        watcher_log: Vec::new(),
        last_updated_unix: 0,
        build_duration_ms: 0,
        watcher_backend: toge_core::ipc::WatcherBackend::None,
        watch_limit: None,
    }));
    let reindex_count = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let _daemon = spawn_mock_daemon(
        &sock,
        daemon_status.clone(),
        reindex_count.clone(),
        stop.clone(),
    );

    offscreen::install(output);

    let ui = windows::open()?;
    // Keep banner dismissed so the rail & overlays stay front and center.
    ui.set_watcher_banner_dismissed(true);

    let dismissed = Rc::new(Cell::new(false));
    let dismissed_flag = dismissed.clone();
    ui.on_dismiss_window(move || {
        dismissed_flag.set(true);
    });

    let options_slot: Rc<RefCell<Option<OptionsWindow>>> = Rc::new(RefCell::new(None));
    let options_for_open = options_slot.clone();
    ui.on_open_options(move || {
        let opt = windows::create_options_window().unwrap();
        offscreen::set_active_size(760, 580);
        opt.show().unwrap();
        *options_for_open.borrow_mut() = Some(opt);
    });

    let about_slot: Rc<RefCell<Option<AboutWindow>>> = Rc::new(RefCell::new(None));

    let timer = slint::Timer::default();
    let step = Rc::new(Cell::new(0u32));
    let weak = ui.as_weak();
    let stop_step = stop.clone();
    let config_dir_step = config_dir.clone();
    let reindex_step = reindex_count.clone();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(500),
        move || {
            let ui = weak.upgrade().unwrap();
            let stage = step.get() + 1;
            step.set(stage);
            println!(
                "stage {stage}: query={:?} rows={} preview={} help={} menu={} dismissed={}",
                ui.get_query_text(),
                worker::results(&ui).total(),
                ui.get_preview_visible(),
                ui.get_help_open(),
                ui.get_context_menu_open(),
                dismissed.get(),
            );
            match stage {
                1 => {
                    assert!(!ui.get_busy());
                    assert_eq!(worker::results(&ui).total(), 4);
                    assert!(ui.get_preview_visible());
                    // Type a search query to reveal the Clear (×) button.
                    ui.invoke_focus_search();
                    type_text(ui.window(), "Report");
                }
                3 => {
                    assert_eq!(ui.get_query_text(), "Report");
                    assert_eq!(worker::results(&ui).total(), 2);
                    // Click Clear (×) button inside the right edge of the search field.
                    click(ui.window(), 742.0, 26.0);
                    assert_eq!(ui.get_query_text(), "");
                }
                5 => {
                    assert_eq!(worker::results(&ui).total(), 4);
                    // Type again and test Escape #1 (clears search) and Escape #2 (dismisses window).
                    type_text(ui.window(), "README");
                }
                7 => {
                    assert_eq!(ui.get_query_text(), "README");
                    assert_eq!(worker::results(&ui).total(), 1);
                    press_key(ui.window(), Key::Escape.into());
                    assert_eq!(ui.get_query_text(), "");
                    assert!(
                        !dismissed.get(),
                        "Escape on non-empty search must only clear"
                    );
                }
                9 => {
                    assert_eq!(worker::results(&ui).total(), 4);
                    press_key(ui.window(), Key::Escape.into());
                    assert!(
                        dismissed.get(),
                        "Escape on empty search must dismiss window"
                    );
                    // Open Query Help (?) popover from the rail.
                    click(ui.window(), 18.0, 524.0);
                    assert!(ui.get_help_open());
                }
                11 => {
                    // Dismiss Query Help via Escape.
                    press_key(ui.window(), Key::Escape.into());
                    assert!(!ui.get_help_open());
                    // Re-open Query Help and dismiss by clicking outside the popover.
                    click(ui.window(), 18.0, 524.0);
                    assert!(ui.get_help_open());
                }
                12 => {
                    click(ui.window(), 560.0, 300.0);
                    assert!(
                        !ui.get_help_open(),
                        "clicking outside must dismiss query help"
                    );
                }
                13 => {
                    // Toggle Preview Pane off -> collapse divider & preview pane.
                    click(ui.window(), 18.0, 456.0);
                    assert!(!ui.get_preview_visible());
                    let saved = preferences::load(&config_dir_step.join("toge/slint-ui.toml"));
                    assert!(!saved.preview_visible, "preview_visible=false must persist");
                }
                15 => {
                    // Narrow layout check (560px) with preview collapsed.
                    offscreen::set_active_size(560, HEIGHT);
                }
                17 => {
                    // Restore width and toggle Preview Pane back on.
                    offscreen::set_active_size(WIDTH, HEIGHT);
                    click(ui.window(), 18.0, 456.0);
                    assert!(ui.get_preview_visible());
                    let saved = preferences::load(&config_dir_step.join("toge/slint-ui.toml"));
                    assert!(saved.preview_visible, "preview_visible=true must persist");
                }
                19 => {
                    // Right-click a result row to open the context menu with shortcut hints.
                    right_click(ui.window(), 180.0, 145.0);
                    assert!(ui.get_context_menu_open());
                }
                21 => {
                    press_key(ui.window(), Key::Escape.into());
                    assert!(!ui.get_context_menu_open());
                    // Click Options button on the rail.
                    click(ui.window(), 18.0, 558.0);
                    assert!(
                        options_slot.borrow().is_some(),
                        "Options button must open OptionsWindow"
                    );
                }
                23 => {
                    // General tab: toggle Start on login & trigger Reindex now.
                    let opt = options_slot.borrow();
                    let opt = opt.as_ref().unwrap();
                    assert_eq!(opt.get_active_tab(), 0);
                    opt.set_autostart_enabled(true);
                    opt.invoke_toggle_autostart(true);
                    assert!(settings::autostart_enabled(&config_dir_step));
                    opt.invoke_reindex_now();
                }
                25 => {
                    assert!(
                        reindex_step.load(Ordering::Relaxed) >= 1,
                        "Reindex now must send Request::Reindex"
                    );
                    // Switch to Folders tab by clicking the Folders tab button.
                    let opt = options_slot.borrow();
                    let opt = opt.as_ref().unwrap();
                    click(opt.window(), 80.0, 67.0);
                    assert_eq!(opt.get_active_tab(), 1);
                }
                27 => {
                    // Add an indexed folder and an excluded folder, then verify persistence.
                    let opt = options_slot.borrow();
                    let opt = opt.as_ref().unwrap();
                    opt.invoke_add_indexed_folder("/srv/docs".into());
                    opt.invoke_add_excluded_folder("node_modules".into());
                    assert_eq!(opt.get_indexed_folders().row_count(), 3);
                    assert_eq!(opt.get_excluded_folders().row_count(), 3);
                    let cfg =
                        settings::load_config(&config_dir_step.join("toge/config.toml")).unwrap();
                    assert!(cfg.roots.contains(&PathBuf::from("/srv/docs")));
                    assert!(cfg.exclude_folders.contains(&"node_modules".to_string()));
                }
                29 => {
                    // Switch to Shortcuts tab by clicking the Shortcuts tab button.
                    let opt = options_slot.borrow();
                    let opt = opt.as_ref().unwrap();
                    click(opt.window(), 80.0, 143.0);
                    assert_eq!(opt.get_active_tab(), 3);
                }
                31 => {
                    // Show AboutWindow to verify workspace version display.
                    let about = AboutWindow::new().unwrap();
                    about.set_version(concat!("v", env!("CARGO_PKG_VERSION")).into());
                    offscreen::set_active_size(360, 295);
                    about.show().unwrap();
                    *about_slot.borrow_mut() = Some(about);
                }
                33 => {
                    println!("PASS: offscreen Phase 3 daily UI polish visual verification");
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
