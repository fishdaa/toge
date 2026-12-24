//! Offscreen Slint visual verification for in-app and systemwide shortcuts:
//! 1. `Alt+P` and `Ctrl+,` work from the search field, but not during an inline rename
//! 2. `OptionsWindow` -> Shortcuts tab with grouped sections, recording, and guardrails
//! 3. Context-menu hints follow rebinding and Reset defaults in every open `AppWindow`
//! 4. Compositor fallback with Copy command while no portal is available
//! 5. Desktop-granted triggers and Configure, against a mock portal on a private bus
//!
//! Run with an output directory argument to save PPM frames (and encode to `WebM` with ffmpeg).
//! Requires `dbus-daemon`; the desktop session bus and the user's settings are not touched.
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

use slint::LogicalPosition;
use slint::platform::{Key, PointerEventButton, WindowEvent};
use std::cell::Cell;
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::time::Duration;
use toge_core::ipc::session::{
    MAX_SESSION_FRAME_SIZE, SessionRequest, SessionResponse, SessionRow, SessionState, read_frame,
    write_frame,
};
use toge_core::ipc::{DaemonStatus, Request, Response, StatusResponse, WatcherBackend};

const WIDTH: u32 = 900;
const HEIGHT: u32 = 580;
const OPTIONS_SIZE: (u32, u32) = (760, 580);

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
        static LAST_LUMA: Cell<f64> = const { Cell::new(0.0) };
        static CLIPBOARD: RefCell<String> = const { RefCell::new(String::new()) };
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

    pub fn window_count() -> usize {
        WINDOWS.with_borrow(Vec::len)
    }

    /// Dispatch input to a window, including one owned by the app's own code.
    pub fn dispatch(index: usize, event: slint::platform::WindowEvent) {
        let window = WINDOWS.with_borrow(|windows| windows[index].clone());
        window.window().dispatch_event(event);
    }

    pub fn clipboard() -> String {
        CLIPBOARD.with_borrow(Clone::clone)
    }

    pub fn last_luma() -> f64 {
        LAST_LUMA.get()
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
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
            let index = WINDOWS.with_borrow_mut(|windows| {
                windows.push(window.clone());
                windows.len() - 1
            });
            ACTIVE.set(index);
            Ok(window)
        }

        fn set_clipboard_text(&self, text: &str, clipboard: slint::platform::Clipboard) {
            if clipboard == slint::platform::Clipboard::DefaultClipboard {
                CLIPBOARD.set(text.to_string());
            }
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
                while let Ok(task) = self.receive.try_recv() {
                    task();
                }
                slint::platform::update_timers_and_animations();
                if Instant::now() >= next {
                    let active = ACTIVE.get();
                    WINDOWS.with_borrow(|windows| {
                        if let Some(window) = windows.get(active) {
                            pixels.fill(letterbox);
                            window.request_redraw();
                            window.draw_if_needed(|renderer| {
                                renderer.render(&mut pixels, stride);
                            });
                            let sum: u64 = pixels
                                .iter()
                                .map(|p| u64::from(p.r) + u64::from(p.g) + u64::from(p.b))
                                .sum();
                            #[allow(clippy::cast_precision_loss)]
                            LAST_LUMA.set(sum as f64 / (pixels.len() as f64 * 3.0));
                        }
                    });
                    let frame_path = self.output.join(format!("frame-{index:04}.ppm"));
                    let mut file = std::fs::File::create(&frame_path)
                        .map_err(|error| PlatformError::Other(error.to_string()))?;
                    write!(file, "P6\n{WIDTH} {HEIGHT}\n255\n")
                        .map_err(|error| PlatformError::Other(error.to_string()))?;
                    let mut bytes = Vec::with_capacity(pixels.len() * 3);
                    for p in &pixels {
                        bytes.push(p.r);
                        bytes.push(p.g);
                        bytes.push(p.b);
                    }
                    file.write_all(&bytes)
                        .map_err(|error| PlatformError::Other(error.to_string()))?;
                    index += 1;
                    next += Duration::from_millis(200);
                }
                std::thread::sleep(Duration::from_millis(16));
            }
            Ok(())
        }
    }

    pub fn init(output: PathBuf) -> Result<(), PlatformError> {
        std::fs::create_dir_all(&output).map_err(|e| PlatformError::Other(e.to_string()))?;
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless {
            receive,
            send,
            quit: Arc::new(AtomicBool::new(false)),
            output,
        }))
        .map_err(|e| PlatformError::Other(e.to_string()))
    }
}

/// Send one key press with the given modifiers held.
fn press(window: usize, modifiers: &[Key], key: impl Into<slint::SharedString>) {
    let key = key.into();
    for modifier in modifiers {
        let text = (*modifier).into();
        offscreen::dispatch(window, WindowEvent::KeyPressed { text });
    }
    offscreen::dispatch(window, WindowEvent::KeyPressed { text: key.clone() });
    offscreen::dispatch(window, WindowEvent::KeyReleased { text: key });
    for modifier in modifiers {
        let text = (*modifier).into();
        offscreen::dispatch(window, WindowEvent::KeyReleased { text });
    }
}

fn click_button(window: usize, x: f32, y: f32, button: PointerEventButton) {
    let position = LogicalPosition::new(x, y);
    offscreen::dispatch(window, WindowEvent::PointerMoved { position });
    offscreen::dispatch(window, WindowEvent::PointerPressed { position, button });
    offscreen::dispatch(window, WindowEvent::PointerReleased { position, button });
}

fn click(window: usize, (x, y): (f32, f32)) {
    click_button(window, x, y, PointerEventButton::Left);
}

fn scroll(window: usize, delta_y: f32) {
    offscreen::dispatch(
        window,
        WindowEvent::PointerScrolled {
            position: LogicalPosition::new(450.0, 300.0),
            delta_x: 0.0,
            delta_y,
        },
    );
}

/// Answers status polls and lists three rows, so no real daemon is started.
fn spawn_mock_daemon(socket: &Path) {
    let listener = UnixListener::bind(socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || serve(stream));
        }
    });
}

fn serve(mut stream: std::os::unix::net::UnixStream) {
    let mut length = [0u8; 8];
    if stream.read_exact(&mut length).is_err() {
        return;
    }
    let mut body = vec![0u8; usize::try_from(u64::from_le_bytes(length)).unwrap()];
    if stream.read_exact(&mut body).is_err() {
        return;
    }
    match Request::decode(&body) {
        Ok(Request::Status) => {
            let response = Response::Status(StatusResponse {
                indexed_count: 42_100,
                status: DaemonStatus::Ready,
                status_message: "Ready".into(),
                watcher_healthy: true,
                watched_dir_count: 10,
                watch_failure_count: 0,
                watch_overflow_count: 0,
                watcher_log: Vec::new(),
                last_updated_unix: 0,
                build_duration_ms: 0,
                watcher_backend: WatcherBackend::Fanotify,
                watch_limit: None,
            })
            .encode();
            let _ = stream.write_all(&(response.len() as u64).to_le_bytes());
            let _ = stream.write_all(&response);
        }
        Ok(Request::OpenSessionPage { .. }) => {
            let rows: Vec<_> = ["Quarterly-Report.pdf", "README.md", "diagram.png"]
                .into_iter()
                .map(|name| SessionRow {
                    path: format!("/home/user/Documents/{name}"),
                    is_dir: false,
                    size: 14_320,
                    modified_unix: 1_765_000_000,
                })
                .collect();
            let state = SessionState {
                generation: 1,
                total_count: rows.len(),
                total_size: rows.iter().map(|row| row.size).sum(),
            };
            let page = |offset: usize, len: usize| SessionResponse::Rows {
                state,
                offset,
                rows: rows.iter().skip(offset).take(len).cloned().collect(),
            };
            let _ = write_frame(&mut stream, &page(0, rows.len()).encode());
            while let Ok(Some(bytes)) = read_frame(&mut stream, MAX_SESSION_FRAME_SIZE) {
                let response = match SessionRequest::decode(&bytes) {
                    Ok(SessionRequest::Fetch { offset, len }) => page(offset, len),
                    Ok(SessionRequest::Locate { path }) => SessionResponse::Located {
                        state,
                        position: rows.iter().position(|row| row.path == path),
                    },
                    Ok(_) => SessionResponse::State(state),
                    Err(_) => return,
                };
                if write_frame(&mut stream, &response.encode()).is_err() {
                    return;
                }
            }
        }
        _ => {}
    }
}

type Properties = HashMap<String, zbus::zvariant::OwnedValue>;
type Granted = Vec<(String, Properties)>;

/// Version 2 of the `GlobalShortcuts` portal. It grants Super+Space instead of
/// the requested key, then Ctrl+Alt+Space once the user "configures" it.
struct MockPortal;

fn text(value: &str) -> zbus::zvariant::OwnedValue {
    zbus::zvariant::Str::from(value.to_string()).into()
}

fn granted(trigger: &str) -> Granted {
    let properties = HashMap::from([("trigger_description".to_string(), text(trigger))]);
    vec![("toggle-window".to_string(), properties)]
}

/// Emit the `Response` for a request and return its handle.
async fn respond(
    connection: &zbus::Connection,
    options: &Properties,
    results: Properties,
) -> zbus::zvariant::OwnedObjectPath {
    let token = <&str>::try_from(&options["handle_token"]).unwrap();
    let path = format!("/org/freedesktop/portal/desktop/request/mock/{token}");
    connection
        .emit_signal(
            None::<&str>,
            path.as_str(),
            "org.freedesktop.portal.Request",
            "Response",
            &(0u32, results),
        )
        .await
        .unwrap();
    path.try_into().unwrap()
}

#[allow(
    clippy::unused_self,
    reason = "the D-Bus interface fixes these signatures"
)]
#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl MockPortal {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        2
    }

    async fn create_session(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
        options: Properties,
    ) -> zbus::zvariant::OwnedObjectPath {
        let session = text("/org/freedesktop/portal/desktop/session/mock/toge");
        let results = HashMap::from([("session_handle".to_string(), session)]);
        respond(connection, &options, results).await
    }

    async fn bind_shortcuts(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
        session: zbus::zvariant::OwnedObjectPath,
        shortcuts: Granted,
        parent: String,
        options: Properties,
    ) -> zbus::zvariant::OwnedObjectPath {
        assert!(session.as_str().ends_with("/toge") && parent.is_empty());
        assert_eq!(shortcuts.len(), 1);
        assert_eq!(shortcuts[0].0, "toggle-window");
        assert_eq!(shortcuts[0].1["preferred_trigger"], text("CTRL+space"));
        let value = zbus::zvariant::Value::from(granted("Super+Space"));
        let results = HashMap::from([("shortcuts".to_string(), value.try_into().unwrap())]);
        respond(connection, &options, results).await
    }

    async fn configure_shortcuts(
        &self,
        #[zbus(connection)] connection: &zbus::Connection,
        session: zbus::zvariant::OwnedObjectPath,
        parent: String,
        options: Properties,
    ) {
        assert!(parent.is_empty() && options.is_empty());
        connection
            .emit_signal(
                None::<&str>,
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.portal.GlobalShortcuts",
                "ShortcutsChanged",
                &(session, granted("Ctrl+Alt+Space")),
            )
            .await
            .unwrap();
    }
}

/// Private session bus, stopped when the test ends.
struct Bus(Child);

impl Bus {
    fn start() -> std::io::Result<(Self, String)> {
        let mut child = Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()?;
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut address)?;
        Ok((Self(child), address.trim().to_string()))
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn saved(id: &str) -> String {
    shortcuts::Shortcuts::load(&shortcuts::path()).binding_display(id)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Positions in the 760 x 580 Options window.
    const SHORTCUTS_TAB: (f32, f32) = (80.0, 143.0);
    const RESET: (f32, f32) = (688.0, 44.0);
    const RECORD_FOCUS_SEARCH: (f32, f32) = (615.0, 138.0);
    const RECORD_COPY: (f32, f32) = (615.0, 458.0);
    // With the list scrolled to the end.
    const RECORD_TOGGLE: (f32, f32) = (615.0, 386.0);
    const COPY_TOGGLE_COMMAND: (f32, f32) = (665.0, 492.0);
    const CONFIGURE: (f32, f32) = (650.0, 304.0);

    let out_dir = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/shortcuts-frames"),
        PathBuf::from,
    );
    let temp = tempfile::tempdir()?;
    let config = temp.path().join("config");
    std::fs::create_dir_all(&config)?;
    let socket = temp.path().join("toged.sock");
    let (_bus, address) = Bus::start()?;
    // SAFETY: single-threaded setup before spawning background worker threads.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &config);
        std::env::set_var("XDG_STATE_HOME", config.join("state"));
        std::env::set_var("TOGE_SOCKET", &socket);
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
    }
    spawn_mock_daemon(&socket);
    let _portal = zbus::blocking::connection::Builder::session()?
        .name("org.freedesktop.portal.Desktop")?
        .serve_at("/org/freedesktop/portal/desktop", MockPortal)?
        .build()?;
    offscreen::init(out_dir)?;

    // Offscreen windows are numbered in creation order; Options becomes the third.
    let first = windows::open()?;
    let second = windows::open()?;
    let options = 2;
    windows::apply_theme_to_all(preferences::Theme::Light);

    let light_luma = Cell::new(0.0f64);
    let step = Rc::new(Cell::new(0u32));
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            let stage = step.get();
            step.set(stage + 1);
            println!("stage {stage}");
            match stage {
                0 => {
                    offscreen::set_active(0, WIDTH, HEIGHT);
                    first.invoke_focus_search();
                    let visible = first.get_preview_visible();
                    press(0, &[Key::Alt], "p");
                    assert_ne!(
                        first.get_preview_visible(),
                        visible,
                        "Alt+P toggles the preview"
                    );
                    assert_eq!(
                        first.get_query_text(),
                        "",
                        "Alt+P must not type into search"
                    );
                }
                1 => {
                    press(0, &[Key::Alt], "p");
                    first.invoke_begin_rename(0, "Quarterly-Report.pdf".into(), 16);
                }
                2 => {
                    let visible = first.get_preview_visible();
                    press(0, &[Key::Control], ",");
                    press(0, &[Key::Alt], "p");
                    assert_eq!(offscreen::window_count(), 2, "rename must block Ctrl+,");
                    assert_eq!(
                        first.get_preview_visible(),
                        visible,
                        "rename must block Alt+P"
                    );
                    first.invoke_cancel_rename(true);
                    click_button(0, 180.0, 145.0, PointerEventButton::Right);
                    assert!(first.get_context_menu_open());
                    assert_eq!(first.get_context_menu_hints().open, "Return");
                    assert_eq!(first.get_context_menu_hints().copy, "Ctrl+C");
                }
                3 => {
                    // Opens from the table, with the context menu still showing.
                    press(0, &[Key::Control], ",");
                    assert!(!first.get_context_menu_open());
                    assert_eq!(offscreen::window_count(), 3, "Ctrl+, opens Options");
                    offscreen::set_active(options, OPTIONS_SIZE.0, OPTIONS_SIZE.1);
                    windows::set_global_shortcut_status(
                        "Systemwide shortcuts unavailable: no portal in this session.",
                    );
                }
                4 => click(options, SHORTCUTS_TAB),
                5 => click(options, RECORD_FOCUS_SEARCH),
                6 => {
                    press(options, &[], "f");
                    assert_eq!(
                        saved("focus-search"),
                        "Ctrl+L",
                        "bare keys must be rejected"
                    );
                }
                7 => {
                    light_luma.set(offscreen::last_luma());
                    press(options, &[], Key::Escape);
                    click(options, RECORD_COPY);
                    press(options, &[Key::Control, Key::Alt], "c");
                    assert_eq!(saved("copy"), "Ctrl+Alt+C");
                    for window in [&first, &second] {
                        assert_eq!(window.get_context_menu_hints().copy, "Ctrl+Alt+C");
                    }
                }
                8 => {
                    offscreen::set_active(1, WIDTH, HEIGHT);
                    click_button(1, 180.0, 145.0, PointerEventButton::Right);
                    assert!(second.get_context_menu_open());
                }
                9 => {
                    offscreen::set_active(options, OPTIONS_SIZE.0, OPTIONS_SIZE.1);
                    scroll(options, -5000.0);
                }
                10 => {
                    click(options, COPY_TOGGLE_COMMAND);
                    assert_eq!(offscreen::clipboard(), "toge-ui --toggle");
                }
                11 => {
                    windows::apply_theme_to_all(preferences::Theme::Dark);
                }
                12 => {
                    let dark = offscreen::last_luma();
                    assert!(
                        light_luma.get() > dark + 80.0,
                        "expected Light ({:.1}) to be much brighter than Dark ({dark:.1})",
                        light_luma.get(),
                    );
                    // The portal appears: the fallback goes away without reopening Options.
                    global_shortcuts::start();
                }
                13 => {
                    assert!(global_shortcuts::portal_available());
                    assert!(!global_shortcuts::can_configure());
                    scroll(options, -5000.0);
                }
                14 => {
                    click(options, RECORD_TOGGLE);
                    press(options, &[], "t");
                    assert_eq!(saved("toggle-window"), "", "bare keys must be rejected");
                }
                15 => {
                    press(options, &[Key::Control], " ");
                    assert_eq!(saved("toggle-window"), "Ctrl+Space");
                }
                16 => {
                    assert!(global_shortcuts::can_configure());
                    assert_eq!(
                        global_shortcuts::granted_triggers()["toggle-window"],
                        "Super+Space"
                    );
                    scroll(options, -5000.0);
                }
                17 => windows::apply_theme_to_all(preferences::Theme::Light),
                18 => click(options, CONFIGURE),
                19 => {
                    assert_eq!(
                        global_shortcuts::granted_triggers()["toggle-window"],
                        "Ctrl+Alt+Space",
                        "Configure must reach the desktop and its change must come back"
                    );
                }
                20 => {
                    click(options, RESET);
                    assert_eq!(saved("copy"), "Ctrl+C");
                    assert_eq!(saved("toggle-window"), "");
                    for window in [&first, &second] {
                        assert_eq!(window.get_context_menu_hints().copy, "Ctrl+C");
                    }
                }
                21 => {
                    assert!(global_shortcuts::granted_triggers().is_empty());
                    assert!(!global_shortcuts::can_configure());
                    scroll(options, 5000.0);
                }
                22 => {
                    println!("PASS: offscreen shortcuts visual verification");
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
