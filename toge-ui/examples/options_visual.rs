//! Offscreen Slint verification of the Options window and the status bar: the
//! sidebar's pages, switching between Dark and Light, the live updates card in its
//! states, the index health dot, and the shortcut hints, which make way in narrow
//! windows. It also uses the run history card, the query syntax help, and searches
//! for recent changes and opened files. It types media filters with the help of
//! suggestions and removes their pills; the stand-in picks files by type only, as
//! there are none to read. It creates custom filters, uses them in the
//! main window, and sets the home search. It also draws the About and live updates approval windows. The software
//! renderer draws the real UI without a window, against a small daemon stand-in.
//!
//! Run with an optional output directory. It receives `options-dark.png`,
//! `options-light.png`, `statusbar-dark.png`, pictures of the other states, and the
//! recording `options-demo.webm`.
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
use slint::{ComponentHandle, Global, LogicalPosition, Model};
use std::cell::Cell;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use toge_core::Index;
use toge_core::ipc::session::{
    MAX_SESSION_FRAME_SIZE, SessionRequest, SessionResponse, SessionRow, SessionState, read_frame,
    write_frame,
};
use toge_core::ipc::{DaemonStatus, Request, Response, StatusResponse, WatcherBackend};
use toge_core::query::Query;

const FRAME: Duration = Duration::from_millis(100);
const MAIN_SIZE: (u32, u32) = (900, 580);
const NARROW_SIZE: (u32, u32) = (560, 580);
const OPTIONS_SIZE: (u32, u32) = (760, 580);
const ADVANCED_SIZE: (u32, u32) = (720, 680);
/// The windows, in the order they are created.
const MAIN: usize = 0;
const OPTIONS: usize = 1;
const ABOUT: usize = 2;
const ACCESS: usize = 3;
/// Opened by the shortcut, after the others.
const ADVANCED: usize = 4;
/// Centres of the sidebar's pages.
const PAGE_X: f32 = 80.0;
const PAGES: [f32; 5] = [29.0, 67.0, 105.0, 143.0, 181.0];
/// The checkbox and the button of the run history card on General, which is
/// scrolled this far.
const RUNS_SCROLL: f32 = -150.0;
const COUNT_RUNS: (f32, f32) = (205.0, 386.0);
const CLEAR_RUNS: (f32, f32) = (250.0, 443.0);
/// The box on General that chooses what an empty search shows.
const HOME_MODE: (f32, f32) = (370.0, 407.0);
/// The button that starts a new filter.
const NEW_FILTER: (f32, f32) = (690.0, 42.0);
/// Edit of the first filter, and the buttons of both while it is being edited.
const EDIT_FIRST: (f32, f32) = (620.0, 157.0);
const DELETE_WHILE_EDITING: (f32, f32) = (694.0, 415.0);
const EDIT_WHILE_EDITING: (f32, f32) = (620.0, 460.0);
/// The filters on the rail of the main window.
const FILTERS: (f32, f32) = (18.0, 95.0);
/// The query syntax help on the rail of the main window.
const HELP: (f32, f32) = (18.0, 523.0);
/// Whether the daemon was asked to forget the run history.
static CLEARED: AtomicBool = AtomicBool::new(false);
/// The Theme box on General, and the choices it drops down.
const THEME_BOX: (f32, f32) = (320.0, 131.0);

/// Software-rendered windows, numbered in creation order. The active one is drawn,
/// and saved as a frame of the recording when that is on.
mod offscreen {
    use super::{FRAME, MAIN_SIZE};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
    use slint::{PhysicalSize, Rgb8Pixel};
    use std::cell::{Cell, RefCell};
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::{Duration, Instant};

    type Task = Box<dyn FnOnce() + Send>;

    thread_local! {
        static WINDOWS: RefCell<Vec<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(Vec::new()) };
        static PIXELS: RefCell<Vec<Rgb8Pixel>> = const { RefCell::new(Vec::new()) };
        static ACTIVE: Cell<usize> = const { Cell::new(0) };
        static RECORDING: Cell<bool> = const { Cell::new(false) };
    }

    pub fn activate(index: usize, (width, height): (u32, u32)) {
        ACTIVE.set(index);
        active().set_size(PhysicalSize::new(width, height));
    }

    pub fn record(on: bool) {
        RECORDING.set(on);
    }

    fn active() -> Rc<MinimalSoftwareWindow> {
        WINDOWS.with_borrow(|windows| windows[ACTIVE.get()].clone())
    }

    struct Proxy(mpsc::Sender<Task>, Arc<AtomicBool>);
    impl EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            self.1.store(true, Ordering::Release);
            Ok(())
        }
        fn invoke_from_event_loop(&self, event: Task) -> Result<(), slint::EventLoopError> {
            self.0
                .send(event)
                .map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }

    struct Headless {
        receive: mpsc::Receiver<Task>,
        send: mpsc::Sender<Task>,
        quit: Arc<AtomicBool>,
        output: PathBuf,
    }

    /// Draw the whole active window now. Returns its size.
    pub fn render() -> PhysicalSize {
        let window = active();
        let size = window.size();
        PIXELS.with_borrow_mut(|pixels| {
            pixels.clear();
            pixels.resize((size.width * size.height) as usize, Rgb8Pixel::default());
            window.request_redraw();
            window.draw_if_needed(|renderer| {
                renderer.render(pixels, size.width as usize);
            });
        });
        size
    }

    /// The color drawn at a place in the active window.
    pub fn pixel(x: u32, y: u32) -> slint::Color {
        let size = render();
        let pixel = PIXELS.with_borrow(|pixels| pixels[(y * size.width + x) as usize]);
        slint::Color::from_rgb_u8(pixel.r, pixel.g, pixel.b)
    }

    pub fn save(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let size = render();
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, size.width, size.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::Fast);
        let bytes: Vec<u8> =
            PIXELS.with_borrow(|pixels| pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect());
        encoder.write_header()?.write_image_data(&bytes)?;
        Ok(())
    }

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            window.set_size(PhysicalSize::new(MAIN_SIZE.0, MAIN_SIZE.1));
            WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
            Ok(window)
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Proxy(self.send.clone(), self.quit.clone())))
        }
        fn run_event_loop(&self) -> Result<(), PlatformError> {
            let mut next = Instant::now();
            let mut index = 0;
            while !self.quit.load(Ordering::Acquire) {
                while let Ok(task) = self.receive.try_recv() {
                    task();
                }
                slint::platform::update_timers_and_animations();
                if RECORDING.get() && Instant::now() >= next {
                    save(&self.output.join(format!("frame-{index:04}.png")))
                        .map_err(|error| PlatformError::Other(error.to_string()))?;
                    index += 1;
                    next = Instant::now() + FRAME;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(())
        }
    }

    pub fn install(output: PathBuf) -> Result<(), PlatformError> {
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless {
            receive,
            send,
            quit: Arc::new(AtomicBool::new(false)),
            output,
        }))
        .map_err(|error| PlatformError::Other(error.to_string()))
    }
}

fn answer(
    stream: &mut UnixStream,
    index: &Index,
    daemon: &Mutex<StatusResponse>,
) -> std::io::Result<()> {
    let mut length = [0; 8];
    stream.read_exact(&mut length)?;
    let mut body = vec![0; usize::try_from(u64::from_le_bytes(length)).unwrap()];
    stream.read_exact(&mut body)?;
    let mut reply = |response: &Response| {
        let bytes = response.encode();
        stream.write_all(&(bytes.len() as u64).to_le_bytes())?;
        stream.write_all(&bytes)
    };
    match Request::decode(&body) {
        Ok(Request::Status) => {
            let status = daemon.lock().unwrap().clone();
            reply(&Response::Status(status))
        }
        Ok(Request::ClearRunHistory) => {
            CLEARED.store(true, Ordering::Release);
            reply(&Response::Ok)
        }
        Ok(Request::OpenSessionPage { open, .. }) => {
            let query = match Query::parse(&open.raw) {
                Ok(query) => query,
                Err(error) => {
                    return write_frame(
                        stream,
                        &SessionResponse::Error(error.to_string()).encode(),
                    );
                }
            };
            let ids = toge_core::matcher::match_query(index, &query);
            let state = SessionState {
                generation: 1,
                total_count: ids.len(),
                total_size: ids.iter().map(|&id| index.entry(id).size).sum(),
            };
            let page = |offset: usize, len: usize| SessionResponse::Rows {
                state,
                offset,
                rows: ids
                    .iter()
                    .skip(offset)
                    .take(len)
                    .map(|&id| {
                        let entry = index.entry(id);
                        SessionRow {
                            path: entry.path(),
                            is_dir: entry.is_dir,
                            size: entry.size,
                            modified_unix: entry.modified,
                        }
                    })
                    .collect(),
            };
            write_frame(stream, &page(0, model::PAGE).encode())?;
            while let Some(bytes) = read_frame(stream, MAX_SESSION_FRAME_SIZE)? {
                let response = match SessionRequest::decode(&bytes) {
                    Ok(SessionRequest::Fetch { offset, len }) => page(offset, len),
                    Ok(SessionRequest::Locate { path }) => SessionResponse::Located {
                        state,
                        position: ids.iter().position(|&id| index.entry(id).path() == path),
                    },
                    Ok(_) => SessionResponse::State(state),
                    Err(_) => break,
                };
                write_frame(stream, &response.encode())?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn serve(socket: &Path, index: Index, daemon: Arc<Mutex<StatusResponse>>) -> std::io::Result<()> {
    let listener = UnixListener::bind(socket)?;
    let index = Arc::new(index);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (index, daemon) = (index.clone(), daemon.clone());
            // Superseded queries close their connection, which ends the reply.
            std::thread::spawn(move || answer(&mut stream, &index, &daemon));
        }
    });
    Ok(())
}

/// Files listed with made-up sizes; none of them exist.
fn fixture() -> Index {
    let mut index = Index::new();
    let files = [
        ("Documents/Quarterly-Report.pdf", 2_450_000),
        ("Projects/toge/README.md", 18_900),
        ("Projects/toge/toge-ui/ui/options.slint", 24_310),
        ("Projects/toge/toge-ui/ui/theme.slint", 3_420),
        ("Projects/toge/toge-core/src/matcher.rs", 96_200),
        ("Pictures/Holiday/beach-panorama.jpg", 6_300_000),
        ("Videos/options-walkthrough.webm", 12_800_000),
    ];
    for (number, (file, size)) in (0..).zip(files) {
        let path = format!("/home/user/{file}");
        index.insert_with_metadata(&path, false, size, 1_766_400_000 - number * 250_000, 0, 0);
    }
    index.record_change(3, 1_766_400_000);
    index.record_change(4, 1_766_400_100);
    index.set_run_counts([("/home/user/Documents/Quarterly-Report.pdf", 4)]);
    index
}

/// What each step may touch.
struct Stage {
    app: AppWindow,
    options: OptionsWindow,
    about: AboutWindow,
    access: AccessWindow,
    daemon: Arc<Mutex<StatusResponse>>,
    output: PathBuf,
}

impl Stage {
    fn save(&self, name: &str) {
        offscreen::save(&self.output.join(format!("{name}.png"))).unwrap();
    }

    fn page(&self, page: usize) {
        click(self.options.window(), PAGE_X, PAGES[page]);
        assert_eq!(self.options.get_active_tab(), i32::try_from(page).unwrap());
    }

    fn daemon(&self, change: impl FnOnce(&mut StatusResponse)) {
        change(&mut self.daemon.lock().unwrap());
    }

    /// Show in Options that the watcher works, or that it hit its limit.
    fn watching(&self, healthy: bool) {
        let mut status = self.daemon.lock().unwrap().clone();
        if !healthy {
            status.watcher_healthy = false;
            status.watch_failure_count = 1;
            status.watched_dir_count = 207_486;
            status.status_message = "Live updates unavailable: ENOSPC: watch limit".into();
        }
        let view = format::live_updates_view(&status, worker::watcher_degraded(&status));
        assert_eq!((view.active, view.degraded), (healthy, !healthy));
        self.options
            .set_live_updates_status(view.status_text.into());
        self.options.set_live_updates_active(view.active);
        self.options.set_live_updates_degraded(view.degraded);
        self.options.set_live_updates_can_upgrade(view.can_upgrade);
        self.options
            .set_live_updates_action_label(view.action_label.into());
    }

    fn theme(&self, theme: preferences::Theme) {
        let saved = preferences::load(&preferences::path()).theme;
        assert_eq!(saved, theme, "the choice must be saved");
        let dark = theme == preferences::Theme::Dark;
        assert_eq!(self.options.global::<Theme>().get_is_dark(), dark);
        preferences::apply_theme(&self.app, theme);
        preferences::apply_theme(&self.about, theme);
        preferences::apply_theme(&self.access, theme);
    }

    fn colors(&self) -> Theme<'_> {
        Theme::get(&self.app)
    }

    fn other_windows(&self, theme: &str) {
        offscreen::record(false);
        offscreen::activate(ABOUT, (360, 295));
        self.save(&format!("about-{theme}"));
        offscreen::activate(ACCESS, (480, 340));
        self.save(&format!("access-{theme}"));
        offscreen::activate(OPTIONS, OPTIONS_SIZE);
        offscreen::record(true);
    }
}

/// The health dot, right of the rail, is drawn in this color.
fn assert_dot(expected: slint::Color) {
    assert_eq!(offscreen::pixel(51, MAIN_SIZE.1 - 13), expected);
}

fn click(window: &slint::Window, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        window.dispatch_event(event);
    }
}

fn key(window: &slint::Window, key: Key) {
    let text = slint::SharedString::from(key);
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

/// Type into whatever has the focus.
fn type_text(window: &slint::Window, text: &str) {
    for ch in text.chars() {
        let text = slint::SharedString::from(ch);
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }
}

fn scroll(window: &slint::Window, delta_y: f32) {
    scroll_at(window, (735.0, 400.0), delta_y);
}

fn scroll_at(window: &slint::Window, (x, y): (f32, f32), delta_y: f32) {
    window.dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(x, y),
        delta_x: 0.0,
        delta_y,
    });
}

type Step = (u64, Box<dyn Fn(&Stage)>);

fn step(wait_ms: u64, run: impl Fn(&Stage) + 'static) -> Step {
    (wait_ms, Box::new(run))
}

/// Wraps onto a second line.
const HEADROOM: &str = "Using 85% of the kernel inotify watch limit (177,000 / 207,486). \
    Upgrade to fanotify to remove per-directory watch limits.";

/// Longer than the main window waits between two looks at the daemon's status.
const POLL: u64 = 3400;

/// The main window's status bar, in dark.
fn status_bar() -> Vec<Step> {
    vec![
        step(1000, |stage| {
            let app = &stage.app;
            assert!(!app.get_busy() && !app.get_has_error());
            assert!(app.get_index_healthy());
            assert_dot(stage.colors().get_status_ok());
            assert_eq!(app.get_status_hints().open, "Enter");
            app.invoke_select_row(-1);
            stage.save("statusbar-unselected-dark");
            app.invoke_select_row(0);
        }),
        step(500, |stage| {
            stage.save("statusbar-dark");
            offscreen::activate(MAIN, NARROW_SIZE);
            stage.save("statusbar-narrow-dark");
            assert_dot(stage.colors().get_status_ok());
            // Neither an invalid query nor a running search is the index's fault.
            offscreen::activate(MAIN, MAIN_SIZE);
            stage.app.set_has_error(true);
            stage.app.set_has_query_error(true);
            assert_dot(stage.colors().get_status_ok());
            stage.app.set_has_query_error(false);
            assert_dot(stage.colors().get_status_err());
            stage.save("statusbar-error-dark");
            stage.app.set_has_error(false);
            stage.app.set_busy(true);
            assert_dot(stage.colors().get_status_ok());
            stage.app.set_busy(false);
            stage.daemon(|status| status.status = DaemonStatus::Indexing);
        }),
        step(POLL, |stage| {
            assert!(!stage.app.get_index_healthy() && !stage.app.get_watcher_degraded());
            assert_dot(stage.colors().get_status_warn());
            stage.daemon(|status| {
                status.status = DaemonStatus::Ready;
                status.watcher_healthy = false;
                status.watch_failure_count = 1;
            });
        }),
        step(POLL, |stage| {
            assert!(stage.app.get_watcher_degraded());
            assert_dot(stage.colors().get_status_warn());
            stage.daemon(|status| {
                status.watcher_healthy = true;
                status.watch_failure_count = 0;
            });
        }),
        step(POLL, |stage| {
            assert!(stage.app.get_index_healthy());
            assert_dot(stage.colors().get_status_ok());
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
            offscreen::record(true);
        }),
    ]
}

/// Every page of Options, by mouse, in the theme it is in.
fn pages(theme: &'static str) -> Vec<Step> {
    vec![
        step(900, move |stage| {
            stage.save(&format!("options-{theme}"));
            scroll(stage.options.window(), -5000.0);
        }),
        step(900, move |stage| {
            stage.save(&format!("options-general-end-{theme}"));
            let options = &stage.options;
            let active = options.get_live_updates_active();
            assert!(active && options.get_live_updates_can_upgrade());
            options.set_live_updates_granting(true);
        }),
        step(900, move |stage| {
            stage.save(&format!("options-granting-{theme}"));
            stage.options.set_live_updates_granting(false);
            stage
                .options
                .set_live_updates_headroom_note(HEADROOM.into());
            stage.save(&format!("options-headroom-{theme}"));
            stage.options.set_live_updates_headroom_note("".into());
            stage.watching(false);
        }),
        step(900, move |stage| {
            stage.save(&format!("options-degraded-{theme}"));
            stage.watching(true);
            // An error stays readable at the bottom of any page.
            stage
                .options
                .set_error_message("Could not save shortcuts".into());
            stage.save(&format!("options-error-{theme}"));
            stage.page(1);
            assert_eq!(stage.options.get_error_message(), "");
        }),
        step(1000, move |stage| {
            assert_eq!(stage.options.get_indexed_folders().row_count(), 2);
            stage.save(&format!("options-folders-{theme}"));
            stage.page(2);
        }),
        step(1000, move |stage| {
            assert_eq!(stage.options.get_custom_filters().row_count(), 2);
            stage.save(&format!("options-filters-{theme}"));
            stage.page(3);
        }),
        step(1000, move |stage| {
            stage.save(&format!("options-shortcuts-{theme}"));
            scroll(stage.options.window(), -5000.0);
        }),
        step(1000, move |stage| {
            stage.save(&format!("options-shortcuts-end-{theme}"));
            stage.page(4);
        }),
        step(1200, move |stage| {
            assert!(stage.options.get_diagnostics().row_count() > 0);
            stage.save(&format!("options-diagnostics-{theme}"));
            stage.page(0);
        }),
    ]
}

/// The run history card: counting off and on again, then clearing the counts.
fn run_history() -> Vec<Step> {
    let saved = || preferences::load(&preferences::path()).run_history_enabled;
    vec![
        step(300, |stage| scroll(stage.options.window(), RUNS_SCROLL)),
        step(900, move |stage| {
            assert!(stage.options.get_run_history_enabled() && saved());
            stage.save("run-history-dark");
            click(stage.options.window(), COUNT_RUNS.0, COUNT_RUNS.1);
            assert!(!stage.options.get_run_history_enabled() && !saved());
            assert!(!windows::run_history_enabled());
        }),
        step(700, move |stage| {
            stage.save("run-history-off-dark");
            click(stage.options.window(), COUNT_RUNS.0, COUNT_RUNS.1);
            assert!(windows::run_history_enabled() && saved());
        }),
        step(700, |stage| {
            assert!(!CLEARED.load(Ordering::Acquire));
            click(stage.options.window(), CLEAR_RUNS.0, CLEAR_RUNS.1);
        }),
        step(700, |stage| {
            assert!(CLEARED.load(Ordering::Acquire));
            assert_eq!(stage.options.get_run_history_message(), "Cleared");
            assert_eq!(stage.options.get_error_message(), "");
            stage.save("run-history-cleared-dark");
        }),
    ]
}

/// Create a filter by keyboard, correcting a mistake on the way, and another.
fn new_filters() -> Vec<Step> {
    vec![
        step(300, |stage| stage.page(2)),
        step(700, |stage| {
            stage.save("options-filters-empty-dark");
            click(stage.options.window(), NEW_FILTER.0, NEW_FILTER.1);
            assert!(stage.options.get_editing_filter());
        }),
        step(500, |stage| {
            let window = stage.options.window();
            type_text(window, "Interface code");
            key(window, Key::Tab);
            type_text(window, "audio");
            assert_eq!(stage.options.get_filter_name(), "Interface code");
            assert!(stage.options.get_filter_macro_error().contains("built-in"));
            // Nothing is said about a field that was not reached yet.
            assert_eq!(stage.options.get_filter_query_error(), "");
        }),
        step(900, |stage| {
            let window = stage.options.window();
            key(window, Key::Return);
            assert!(stage.options.get_editing_filter());
            assert_ne!(stage.options.get_filter_query_error(), "");
        }),
        step(500, |stage| {
            stage.save("options-filters-problems-dark");
            let window = stage.options.window();
            for _ in 0..5 {
                key(window, Key::Backspace);
            }
            type_text(window, "ui");
            key(window, Key::Tab);
            type_text(window, "ext:slint path:toge");
            assert_eq!(stage.options.get_filter_macro_error(), "");
            assert_eq!(stage.options.get_filter_query_error(), "");
        }),
        step(900, |stage| {
            stage.save("options-filters-editor-dark");
            key(stage.options.window(), Key::Return);
            assert!(!stage.options.get_editing_filter());
            let file = std::fs::metadata(toge_core::filters::path()).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
        }),
        step(700, |stage| {
            click(stage.options.window(), NEW_FILTER.0, NEW_FILTER.1);
        }),
        step(300, |stage| {
            let window = stage.options.window();
            type_text(window, "Large files");
            key(window, Key::Tab);
            key(window, Key::Tab);
            type_text(window, "size:>5mb");
            key(window, Key::Return);
            assert_eq!(stage.options.get_custom_filters().row_count(), 2);
        }),
    ]
}

/// Use the filters in the main window: from the rail, by typing, and as a pill.
fn use_filters() -> Vec<Step> {
    vec![
        step(700, |stage| {
            offscreen::activate(MAIN, OPTIONS_SIZE);
            click(stage.app.window(), FILTERS.0, FILTERS.1);
            assert!(stage.app.get_filter_open());
        }),
        step(500, |stage| {
            // Past the ten types of files.
            for _ in 0..10 {
                key(stage.app.window(), Key::DownArrow);
            }
            stage.save("main-filter-menu-dark");
        }),
        step(700, |stage| {
            key(stage.app.window(), Key::Return);
            assert_eq!(stage.app.get_query_text(), "ui:");
        }),
        step(700, |stage| {
            assert_eq!(worker::results(&stage.app).total(), 2);
            type_text(stage.app.window(), "theme");
            assert_eq!(stage.app.get_query_text(), "ui:theme");
        }),
        step(900, |stage| {
            assert_eq!(worker::results(&stage.app).total(), 1);
            let pill = stage.app.get_filter_pills().row_data(0).unwrap();
            assert_eq!(
                (pill.name.as_str(), pill.value.as_str()),
                ("filter", "Interface code")
            );
            stage.save("main-filter-pill-dark");
            // Without its filter the term stays.
            stage.app.invoke_filter_removed(0);
            assert_eq!(stage.app.get_query_text(), "theme");
            stage.app.invoke_clear_search();
        }),
        step(500, |stage| type_text(stage.app.window(), "ui")),
        step(700, |stage| {
            let first = stage.app.get_completions().row_data(0).unwrap();
            assert_eq!(first.label, "ui:");
            stage.save("main-filter-completion-dark");
            stage.app.invoke_clear_search();
            assert!(!stage.app.get_home_hidden());
        }),
    ]
}

/// List nothing for an empty search, then the results of a filter.
fn home_search() -> Vec<Step> {
    use home::{HomeMode, HomeSort};
    let saved = || preferences::load(&preferences::path()).home;
    vec![
        step(700, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 7);
            assert_eq!(saved(), home::HomeSearch::default());
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
            stage.page(0);
        }),
        step(600, |stage| {
            click(stage.options.window(), HOME_MODE.0, HOME_MODE.1);
        }),
        step(600, |stage| {
            key(stage.options.window(), Key::DownArrow);
            key(stage.options.window(), Key::Return);
        }),
        step(600, move |stage| {
            assert_eq!(saved().mode, HomeMode::HideResults);
            stage.save("options-general-home-hidden-dark");
            // The open window follows at once.
            offscreen::activate(MAIN, OPTIONS_SIZE);
            assert!(stage.app.get_home_hidden() && !stage.app.get_busy());
            assert_eq!(worker::results(&stage.app).total(), 0);
        }),
        step(900, |stage| {
            offscreen::activate(MAIN, MAIN_SIZE);
            stage.save("main-home-hidden-dark");
            preferences::apply_theme(&stage.app, preferences::Theme::Light);
            stage.save("main-home-hidden-light");
            preferences::apply_theme(&stage.app, preferences::Theme::Dark);
            offscreen::activate(MAIN, NARROW_SIZE);
            stage.save("main-home-hidden-narrow-dark");
            offscreen::activate(MAIN, OPTIONS_SIZE);
            type_text(stage.app.window(), "slint");
        }),
        step(900, |stage| {
            assert!(!stage.app.get_home_hidden());
            assert_eq!(worker::results(&stage.app).total(), 2);
            // Clear the search while the next one is still on its way.
            type_text(stage.app.window(), "x");
            key(stage.app.window(), Key::Escape);
            assert_eq!(stage.app.get_query_text(), "");
            assert!(stage.app.get_home_hidden());
        }),
        step(900, |stage| {
            assert!(stage.app.get_home_hidden());
            assert_eq!(worker::results(&stage.app).total(), 0);
            assert_eq!(stage.app.get_status(), "Type to search");
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
            click(stage.options.window(), HOME_MODE.0, HOME_MODE.1);
        }),
        step(600, |stage| {
            key(stage.options.window(), Key::DownArrow);
            key(stage.options.window(), Key::Return);
        }),
        step(600, move |stage| {
            assert_eq!(saved().mode, HomeMode::CustomQuery);
            // Half a filter is refused, and nothing is saved.
            stage.options.set_home_query("size:>".into());
            stage.options.invoke_home_query_applied("size:>".into());
            assert_ne!(stage.options.get_home_query_error(), "");
            assert_eq!(saved().query, "");
            stage.save("options-general-home-problem-dark");
            stage.options.invoke_home_filter_picked(0);
            stage
                .options
                .invoke_home_sort_changed(HomeSort::SizeDesc.index());
            stage.options.set_home_sort(HomeSort::SizeDesc.index());
            assert_eq!(saved().query, "ui:");
        }),
        step(600, |stage| {
            stage.save("options-general-home-dark");
            offscreen::activate(MAIN, OPTIONS_SIZE);
            assert_eq!(worker::results(&stage.app).total(), 2);
            assert_eq!(stage.app.get_home_query(), "ui:");
            assert_eq!(stage.app.get_sort_column(), 2);
            stage.save("main-home-query-dark");
            // The home search would lose its filter.
            stage.options.invoke_delete_filter("Interface code".into());
            assert_ne!(stage.options.get_error_message(), "");
            assert_eq!(filters::current().filters.len(), 2);
            stage.options.set_error_message("".into());
        }),
        step(900, move |stage| {
            stage.options.invoke_home_mode_changed(0);
            stage.options.invoke_home_sort_changed(0);
            stage.options.set_home_mode(0);
            stage.options.set_home_sort(0);
            assert_eq!(saved().mode, HomeMode::ShowAll);
        }),
        step(700, |stage| {
            assert_eq!(worker::results(&stage.app).total(), 7);
            assert_eq!(stage.app.get_sort_column(), -1);
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
        }),
    ]
}

/// More filters than fit, one of them of plain words, written by another program
/// while the windows are open. Then the editor, which guards its draft.
fn many_filters() -> Vec<Step> {
    use std::fmt::Write as _;
    let backup = || toge_core::filters::path().with_extension("bak");
    let pills = |stage: &Stage| -> Vec<String> {
        let pills = stage.app.get_filter_pills();
        pills.iter().map(|pill| pill.value.to_string()).collect()
    };
    let mut steps = vec![step(300, move |stage| {
        let path = toge_core::filters::path();
        std::fs::copy(&path, backup()).unwrap();
        let mut text = std::fs::read_to_string(&path).unwrap();
        for number in 1..=17 {
            let _ = writeln!(
                text,
                "[[filter]]\nname = \"Project {number}\"\nquery = \"path:p{number}\""
            );
        }
        text += "[[filter]]\nname = \"Quarterly\"\nquery = \"quarterly report\"\n";
        std::fs::write(&path, text).unwrap();
        offscreen::activate(MAIN, OPTIONS_SIZE);
        type_text(stage.app.window(), "documents");
        click(stage.app.window(), FILTERS.0, FILTERS.1);
        assert_eq!(stage.app.get_custom_filters().row_count(), 20);
    })];
    // The list follows the highlighted choice to its end.
    let to_the_end = |stage: &Stage| {
        for _ in 0..29 {
            key(stage.app.window(), Key::DownArrow);
        }
    };
    steps.extend((0..29).map(|_| step(90, |stage| key(stage.app.window(), Key::DownArrow))));
    steps.extend([
        step(500, |stage| {
            stage.save("main-filter-menu-end-dark");
            preferences::apply_theme(&stage.app, preferences::Theme::Light);
            stage.save("main-filter-menu-end-light");
            preferences::apply_theme(&stage.app, preferences::Theme::Dark);
            key(stage.app.window(), Key::Return);
            assert_eq!(stage.app.get_query_text(), "documents quarterly report");
        }),
        step(900, move |stage| {
            assert_eq!(pills(stage), ["Quarterly"]);
            stage.save("main-filter-plain-pill-dark");
            click(stage.app.window(), FILTERS.0, FILTERS.1);
        }),
        step(300, to_the_end),
        step(700, move |stage| {
            stage.save("main-filter-menu-active-dark");
            key(stage.app.window(), Key::Return);
            assert_eq!(stage.app.get_query_text(), "documents");
            assert!(pills(stage).is_empty());
        }),
        step(700, |stage| {
            stage.app.invoke_clear_search();
            type_text(stage.app.window(), "ui:theme");
        }),
        step(700, move |stage| {
            stage.app.invoke_search_option("regex".into(), true);
            assert_eq!(stage.app.get_query_text(), "ui: regex: theme");
            assert_eq!(pills(stage), ["Interface code"]);
        }),
        step(900, |stage| {
            assert_eq!(worker::results(&stage.app).total(), 1);
            stage.save("main-filter-regex-dark");
            stage.app.invoke_clear_search();
        }),
        step(500, move |stage| {
            std::fs::rename(backup(), toge_core::filters::path()).unwrap();
            windows::refresh_filters();
            stage.options.invoke_show_filters();
            // This window was made for the test, so it reads the file by itself.
            options_search::show_filters(&stage.options);
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
        }),
        step(700, |stage| {
            click(stage.options.window(), EDIT_FIRST.0, EDIT_FIRST.1);
            assert_eq!(stage.options.get_filter_replaces(), "Interface code");
        }),
        step(900, |stage| {
            stage.save("options-filters-editing-dark");
            // Neither another draft nor deleting the filter it belongs to.
            let window = stage.options.window();
            click(window, DELETE_WHILE_EDITING.0, DELETE_WHILE_EDITING.1);
            click(window, EDIT_WHILE_EDITING.0, EDIT_WHILE_EDITING.1);
            assert_eq!(stage.options.get_filter_replaces(), "Interface code");
            assert_eq!(filters::current().filters.len(), 2);
            stage.options.invoke_new_filter("ext:md".into());
            assert_eq!(stage.options.get_filter_name(), "Interface code");
            assert_ne!(stage.options.get_error_message(), "");
        }),
        step(900, |stage| {
            stage.save("options-filters-draft-kept-dark");
            stage.options.set_editing_filter(false);
            stage.options.set_error_message("".into());
        }),
        step(300, |stage| stage.page(0)),
    ]);
    steps
}

/// The syntax help, and the filters it explains, in the main window.
fn activity_search(theme: &'static str) -> Vec<Step> {
    let search = |raw: &'static str| {
        move |stage: &Stage| {
            stage.app.set_query_text(raw.into());
            stage.app.invoke_query_edited(raw.into());
        }
    };
    vec![
        step(300, |stage| {
            offscreen::record(false);
            offscreen::activate(MAIN, MAIN_SIZE);
            click(stage.app.window(), HELP.0, HELP.1);
        }),
        step(400, move |stage| {
            assert!(stage.app.get_help_open());
            stage.save(&format!("help-{theme}"));
            scroll_at(stage.app.window(), (250.0, 400.0), -5000.0);
            stage.save(&format!("help-end-{theme}"));
            key(stage.app.window(), Key::Escape);
            assert!(!stage.app.get_help_open());
        }),
        step(100, search("rc:")),
        step(600, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 2);
            stage.save(&format!("search-rc-{theme}"));
        }),
        step(100, search("runcount:>0")),
        step(600, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 1);
            stage.save(&format!("search-runcount-{theme}"));
        }),
        step(100, search("")),
        step(400, |_| {
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
            offscreen::record(true);
        }),
    ]
}

/// Media filters: suggested while typing, shown as pills, removed, and explained.
fn media_search(theme: &'static str) -> Vec<Step> {
    let pills = |stage: &Stage| -> Vec<String> {
        let pills = stage.app.get_filter_pills();
        (pills
            .iter()
            .map(|pill| format!("{}={}", pill.name, pill.value)))
        .collect()
    };
    vec![
        step(300, |stage| {
            offscreen::activate(MAIN, OPTIONS_SIZE);
            stage.app.invoke_focus_search();
            type_text(stage.app.window(), "ori");
        }),
        step(600, |stage| {
            assert_eq!(stage.app.get_completions().row_count(), 1);
            key(stage.app.window(), Key::Tab);
            assert_eq!(stage.app.get_query_text(), "orientation:");
        }),
        step(700, move |stage| {
            assert_eq!(stage.app.get_completions().row_count(), 3);
            key(stage.app.window(), Key::Tab);
            stage.save(&format!("media-completion-{theme}"));
        }),
        step(600, move |stage| {
            key(stage.app.window(), Key::Return);
            assert_eq!(stage.app.get_query_text(), "orientation:landscape");
            assert_eq!(pills(stage), ["orientation=landscape"]);
            type_text(stage.app.window(), " width:>=1920");
        }),
        step(900, |stage| {
            // The picture and the video.
            assert_eq!(worker::results(&stage.app).total(), 2);
            type_text(stage.app.window(), " !artist:\"Miles Davis\" duration:>");
        }),
        step(700, |stage| {
            stage.app.invoke_completions_dismissed();
            type_text(stage.app.window(), "5m");
        }),
        step(900, move |stage| {
            assert_eq!(
                pills(stage),
                [
                    "orientation=landscape",
                    "width=>=1920",
                    "!artist=Miles Davis",
                    "duration=>5m"
                ]
            );
            assert_eq!(worker::results(&stage.app).total(), 1);
            stage.save(&format!("media-pills-{theme}"));
            stage.app.invoke_filter_removed(2);
        }),
        step(900, move |stage| {
            assert_eq!(
                stage.app.get_query_text(),
                "orientation:landscape width:>=1920 duration:>5m"
            );
            assert_eq!(pills(stage).len(), 3);
            stage.save(&format!("media-pill-removed-{theme}"));
            stage.app.invoke_clear_search();
        }),
        step(300, |stage| {
            click(stage.app.window(), HELP.0, HELP.1);
            assert!(stage.app.get_help_open());
        }),
        step(500, |stage| {
            scroll_at(stage.app.window(), (250.0, 400.0), -260.0);
        }),
        step(900, move |stage| {
            stage.save(&format!("media-help-{theme}"));
            key(stage.app.window(), Key::Escape);
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
        }),
    ]
}

/// A search below one folder: suggested, shown as a pill, not widened by what is
/// typed after it, and explained.
fn folder_search(theme: &'static str) -> Vec<Step> {
    let pills = |stage: &Stage| stage.app.get_filter_pills().row_count();
    vec![
        step(300, |stage| {
            offscreen::activate(MAIN, OPTIONS_SIZE);
            offscreen::record(true);
            stage.app.invoke_focus_search();
            type_text(stage.app.window(), "un");
        }),
        step(700, move |stage| {
            assert_eq!(stage.app.get_completions().row_count(), 1);
            stage.save(&format!("folder-completion-{theme}"));
            key(stage.app.window(), Key::Tab);
            assert_eq!(stage.app.get_query_text(), "under:");
            type_text(stage.app.window(), "/home/user/Projects");
        }),
        step(900, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 4);
            assert_eq!(pills(stage), 1);
            stage.save(&format!("folder-pill-{theme}"));
            type_text(stage.app.window(), " path:core");
        }),
        step(900, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 1);
            assert_eq!(pills(stage), 2);
            stage.save(&format!("folder-narrowed-{theme}"));
            stage.app.invoke_filter_removed(1);
            type_text(stage.app.window(), " path:/home/user/Documents");
        }),
        step(900, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 0);
            stage.save(&format!("folder-outside-{theme}"));
            stage.app.invoke_clear_search();
            click(stage.app.window(), HELP.0, HELP.1);
        }),
        step(900, move |stage| {
            assert!(stage.app.get_help_open());
            stage.save(&format!("folder-help-{theme}"));
            key(stage.app.window(), Key::Escape);
            assert!(!stage.app.get_help_open());
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
        }),
    ]
}

/// The advanced search: opened with its shortcut, filled in with the keyboard,
/// corrected, and turned into a search.
fn advanced_search_dialog(theme: &'static str) -> Vec<Step> {
    let dialog = || windows::advanced_search_window().unwrap();
    let fill = move |change: fn(&mut AdvancedSearchForm)| {
        let ui = dialog();
        let mut form = ui.get_form();
        change(&mut form);
        ui.set_form(form);
    };
    let open = |stage: &Stage| {
        let window = stage.app.window();
        for text in [Key::Control, Key::Shift] {
            window.dispatch_event(WindowEvent::KeyPressed { text: text.into() });
        }
        type_text(window, "F");
        for text in [Key::Control, Key::Shift] {
            window.dispatch_event(WindowEvent::KeyReleased { text: text.into() });
        }
        let ui = windows::advanced_search_window().expect("the shortcut opens the dialog");
        assert!(ui.window().is_visible());
        offscreen::activate(ADVANCED, ADVANCED_SIZE);
    };
    let mut steps = vec![
        step(200, |stage| {
            offscreen::activate(MAIN, MAIN_SIZE);
            offscreen::record(true);
            stage.app.invoke_clear_search();
        }),
        step(300, open),
        step(300, move |stage| {
            assert_eq!(stage.app.get_query_text(), "", "the F must not be typed");
            assert_eq!(dialog().global::<Theme>().get_is_dark(), theme == "dark");
            assert!(!dialog().get_can_search());
            stage.save(&format!("advanced-search-{theme}"));
            type_text(dialog().window(), "beach");
        }),
        step(200, move |_| {
            assert_eq!(dialog().get_query_preview(), "beach");
            fill(|form| {
                form.none_words = "copy \"old version\"".into();
                form.folder = "/home/user/Pictures".into();
                form.file_type = 3;
                form.size_mode = 3;
                form.size_value = "1.5".into();
                form.size_upper = "50".into();
                form.modified = 7;
                form.modified_date = "2025-12-07".into();
            });
        }),
        step(300, move |stage| {
            assert!(dialog().get_can_search());
            stage.save(&format!("advanced-search-filled-{theme}"));
        }),
    ];
    // From the first field to the header of the last card.
    steps.extend((0..19).map(|_| step(40, move |_| key(dialog().window(), Key::Tab))));
    steps.extend([
        step(200, move |_| {
            assert!(
                dialog().get_scroll_y() < 0.0,
                "Tab must scroll to the focus"
            );
            assert!(!dialog().get_media_open());
            key(dialog().window(), Key::Return);
            assert!(dialog().get_media_open(), "the header must have the focus");
        }),
        step(200, move |_| {
            key(dialog().window(), Key::Tab);
            type_text(dialog().window(), "wide");
        }),
        step(300, move |stage| {
            let ui = dialog();
            assert_eq!(ui.get_form().width, "wide");
            assert!(!ui.get_can_search() && ui.get_problem().starts_with("Width: "));
            key(ui.window(), Key::Return);
            assert!(
                ui.window().is_visible(),
                "a mistake must not be searched for"
            );
            stage.save(&format!("advanced-search-error-{theme}"));
            for _ in 0..4 {
                key(ui.window(), Key::Backspace);
            }
            type_text(ui.window(), ">=1920");
            fill(|form| (form.orientation, form.aspect) = (1, ">1.5".into()));
        }),
        step(200, move |_| {
            // On to the last field, which is below the visible part.
            for _ in 0..7 {
                key(dialog().window(), Key::Tab);
            }
        }),
        step(300, move |stage| {
            assert!(dialog().get_can_search(), "{}", dialog().get_problem());
            stage.save(&format!("advanced-search-media-{theme}"));
            offscreen::record(false);
            offscreen::activate(ADVANCED, (600, 420));
            dialog().invoke_focus_first();
        }),
        step(200, move |stage| {
            stage.save(&format!("advanced-search-small-{theme}"));
            offscreen::activate(ADVANCED, ADVANCED_SIZE);
            offscreen::record(true);
        }),
        step(200, move |_| {
            fill(|form| form.regex = true);
        }),
        step(300, move |stage| {
            stage.save(&format!("advanced-search-regex-{theme}"));
            fill(|form| form.regex = false);
        }),
        step(300, move |stage| {
            key(dialog().window(), Key::Return);
            assert!(!dialog().window().is_visible());
            assert_eq!(
                stage.app.get_query_text(),
                "beach !copy !\"old version\" path:/home/user/Pictures/ nopath: pic: \
                 size:1500kb..50mb dm:2025-12-07 width:>=1920 aspect:>1.5 orientation:landscape"
            );
            offscreen::activate(MAIN, MAIN_SIZE);
        }),
        step(500, move |stage| {
            assert_eq!(worker::results(&stage.app).total(), 1);
            assert_eq!(stage.app.get_filter_pills().row_count(), 7);
            assert!(!stage.app.get_match_path());
            stage.save(&format!("advanced-search-result-{theme}"));
            open(stage);
        }),
        step(300, move |stage| {
            let before = stage.app.get_query_text();
            assert_eq!(
                dialog().get_form().all_words,
                "beach",
                "it comes back as it was"
            );
            dialog().invoke_reset();
            type_text(dialog().window(), "other");
            key(dialog().window(), Key::Escape);
            assert!(!dialog().window().is_visible());
            assert_eq!(stage.app.get_query_text(), before);
            dialog().invoke_reset();
            dialog().set_media_open(false);
            stage.app.invoke_clear_search();
            offscreen::activate(OPTIONS, OPTIONS_SIZE);
        }),
    ]);
    steps
}

fn steps() -> Vec<Step> {
    use preferences::Theme::{Dark, Light};
    let mut steps = status_bar();
    steps.extend(run_history());
    steps.extend(new_filters());
    steps.extend(use_filters());
    steps.extend(home_search());
    steps.extend(many_filters());
    steps.extend(activity_search("dark"));
    steps.extend(media_search("dark"));
    steps.extend(folder_search("dark"));
    steps.extend(advanced_search_dialog("dark"));
    steps.extend(pages("dark"));
    steps.extend([
        step(900, |stage| {
            click(stage.options.window(), THEME_BOX.0, THEME_BOX.1);
        }),
        step(700, |stage| {
            // Up from Dark, the last choice.
            key(stage.options.window(), Key::UpArrow);
        }),
        step(500, |stage| {
            key(stage.options.window(), Key::Return);
        }),
        step(300, |stage| {
            stage.other_windows("dark");
            stage.theme(Light);
        }),
    ]);
    steps.extend(pages("light"));
    steps.extend(activity_search("light"));
    steps.extend(media_search("light"));
    steps.extend(folder_search("light"));
    steps.extend(advanced_search_dialog("light"));
    steps.push(step(700, |stage| {
        stage.other_windows("light");
        offscreen::record(false);
        // The narrowest window has room for every page.
        offscreen::activate(OPTIONS, (640, 400));
        for page in 0..PAGES.len() {
            stage.page(page);
            stage.save(&format!("options-small-{page}"));
        }
        offscreen::activate(MAIN, MAIN_SIZE);
        assert_dot(stage.colors().get_status_ok());
        stage.save("statusbar-light");
        stage.options.invoke_theme_changed(Dark.index());
        stage.theme(Dark);
    }));
    steps
}

fn encode(frames: &Path, video: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-framerate", "10", "-i"])
        .arg(frames.join("frame-%04d.png"))
        .args(["-c:v", "libvpx-vp9", "-crf", "24", "-b:v", "0"])
        .args(["-cpu-used", "4", "-row-mt", "1", "-pix_fmt", "yuv420p"])
        .arg(video)
        .status()?;
    if !status.success() {
        return Err("ffmpeg could not encode the frames".into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/v041-options"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&output)?;
    let profile = tempfile::Builder::new().prefix("visual-").tempdir()?;
    let root = profile.path();
    let (frames, socket) = (root.join("frames"), root.join("toged.sock"));
    std::fs::create_dir_all(&frames)?;
    std::fs::create_dir_all(root.join("config/toge"))?;
    let mut config = toge_core::config::Config::default_config();
    config.roots = vec!["/home/user".into(), "/srv/media".into()];
    config.exclude_folders = vec!["node_modules".into(), "target".into(), ".cache".into()];
    config.save(&root.join("config/toge/config.toml"))?;
    // SAFETY: set before spawning any threads in this standalone visual harness.
    unsafe {
        std::env::set_var("TOGE_SOCKET", &socket);
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        // Keep the test away from the real desktop.
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
    }
    let index = fixture();
    let daemon = Arc::new(Mutex::new(StatusResponse {
        indexed_count: 128_450,
        status: DaemonStatus::Ready,
        status_message: String::new(),
        watcher_healthy: true,
        watched_dir_count: 4_120,
        watch_failure_count: 0,
        watch_overflow_count: 0,
        watcher_log: Vec::new(),
        last_updated_unix: 1_766_400_000,
        build_duration_ms: 140,
        watcher_backend: WatcherBackend::Inotify,
        watch_limit: Some(207_486),
    }));
    serve(&socket, index, daemon.clone())?;
    offscreen::install(frames.clone())?;

    let app = windows::open()?;
    let options = windows::create_options_window()?;
    options.set_theme_index(preferences::Theme::Dark.index());
    options.invoke_theme_changed(preferences::Theme::Dark.index());
    options.show()?;
    let about = AboutWindow::new()?;
    about.set_version(concat!("v", env!("CARGO_PKG_VERSION")).into());
    about.show()?;
    let access = AccessWindow::new()?;
    access.set_message("Approval was cancelled.".into());
    access.show()?;
    let stage = Stage {
        app,
        options,
        about,
        access,
        daemon,
        output: output.clone(),
    };
    stage.theme(preferences::Theme::Dark);
    offscreen::activate(MAIN, MAIN_SIZE);

    let both_themes = |scene: fn(&'static str) -> Vec<Step>| {
        let mut steps = scene("dark");
        steps.push(step(100, |stage| {
            let light = preferences::Theme::Light;
            stage.options.invoke_theme_changed(light.index());
            stage.theme(light);
        }));
        steps.extend(scene("light"));
        steps
    };
    let steps = match std::env::args().nth(2).as_deref() {
        Some("advanced-search") => both_themes(advanced_search_dialog),
        Some("folder-search") => both_themes(folder_search),
        _ => steps(),
    };
    let total = steps.len();
    let done = Rc::new(Cell::new(0));
    let progress = done.clone();
    let mut due = std::time::Instant::now() + Duration::from_millis(steps[0].0);
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(20),
        move || {
            if std::time::Instant::now() < due {
                return;
            }
            let index = progress.get();
            let Some((_, run)) = steps.get(index) else {
                let _ = slint::quit_event_loop();
                return;
            };
            println!("step {index}: page {}", stage.options.get_active_tab());
            run(&stage);
            progress.set(index + 1);
            let wait = steps.get(index + 1).map_or(500, |step| step.0);
            due = std::time::Instant::now() + Duration::from_millis(wait);
        },
    );
    slint::run_event_loop_until_quit()?;
    timer.stop();
    assert_eq!(done.get(), total);
    windows::shutdown();
    let video = output.join("options-demo.webm");
    encode(&frames, &video)?;
    println!("PASS: {}", video.display());
    Ok(())
}
