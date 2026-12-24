//! Offscreen Slint visual verification for search ergonomics, in Light and Dark:
//! 1. Matched text tinted in the Name and Path columns
//! 2. Filter suggestions: `Tab`, `Enter`, `Escape`, arrow keys and clicking
//! 3. Recent searches with `Alt+Up` / `Alt+Down`, returning to the draft
//! 4. Bookmarks: save, apply and delete
//! 5. Highlights staying aligned while scrolling 500,000 results
//!
//! The windows, worker and query engine are the real ones; only the daemon is a
//! small in-process stand-in. Frames go to `visual-test-artifacts/
//! search-ergonomics-frames/` (or the directory given as an argument) and are
//! encoded beside it as `search-ergonomics-visual.webm` with ffmpeg.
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
use slint::{ComponentHandle, LogicalPosition, LogicalSize, Model, SharedString};
use std::cell::Cell;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use toge_core::Index;
use toge_core::ipc::session::{
    MAX_SESSION_FRAME_SIZE, SessionRequest, SessionResponse, SessionRow, SessionState, read_frame,
    write_frame,
};
use toge_core::ipc::{DaemonStatus, Request, Response, StatusResponse, WatcherBackend};
use toge_core::query::Query;

const WIDTH: u32 = 900;
const HEIGHT: u32 = 580;
const FRAME: Duration = Duration::from_millis(100);
const LOGS: usize = 500_000;

/// A software-rendered window whose frames are saved as PNG files.
mod offscreen {
    use super::{FRAME, HEIGHT, WIDTH};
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
        static WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
        static PIXELS: RefCell<Vec<Rgb8Pixel>> = const { RefCell::new(Vec::new()) };
        static RENDER_TIME: Cell<Duration> = const { Cell::new(Duration::ZERO) };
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

    /// Draw the whole window now. Returns how long that took.
    pub fn render() -> Duration {
        let window = WINDOW.with_borrow(|window| window.clone().expect("window"));
        PIXELS.with_borrow_mut(|pixels| {
            pixels.clear();
            // Narrower windows leave the rest of the frame grey.
            pixels.resize((WIDTH * HEIGHT) as usize, Rgb8Pixel::new(24, 24, 28));
            window.request_redraw();
            let start = Instant::now();
            window.draw_if_needed(|renderer| {
                renderer.render(pixels, WIDTH as usize);
            });
            start.elapsed()
        })
    }

    /// Count the drawn pixels within `x`, `y` for which `test` holds.
    pub fn count(
        x: std::ops::Range<usize>,
        y: std::ops::Range<usize>,
        test: impl Fn(Rgb8Pixel) -> bool,
    ) -> usize {
        render();
        PIXELS.with_borrow(|pixels| {
            y.flat_map(|y| x.clone().map(move |x| (x, y)))
                .filter(|(x, y)| test(pixels[y * WIDTH as usize + x]))
                .count()
        })
    }

    fn save(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, WIDTH, HEIGHT);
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
            window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
            WINDOW.set(Some(window.clone()));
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
                if Instant::now() >= next {
                    render();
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

fn fixture() -> Index {
    let mut index = Index::new();
    for (path, size) in [
        ("/home/user/Documents/Quarterly-Report.pdf", 2_450_000),
        ("/home/user/Documents/Annual-Report.pdf", 5_120_000),
        ("/home/user/Documents/reports/report-draft.docx", 48_200),
        ("/home/user/Documents/reports/Reporting guide.md", 9_120),
        ("/home/user/Projects/toge/src/report.rs", 14_320),
        ("/home/user/Projects/toge/src/main.rs", 3_020),
        ("/home/user/Projects/toge/src/highlight.rs", 11_870),
        ("/home/user/Projects/toge/README.md", 18_900),
        ("/home/user/Pictures/architecture-diagram.png", 840_120),
        ("/home/user/Pictures/reportage/Café Report.jpg", 3_300_000),
    ] {
        index.insert_with_metadata(path, false, size, 1_765_000_000, 0, 0);
    }
    for number in 0..LOGS {
        let path = format!("/srv/logs/{:03}/service-{number:06}.log", number / 1000);
        index.insert_with_metadata(&path, false, 1_000, 1_765_000_000, 0, 0);
    }
    index
}

fn answer(stream: &mut UnixStream, index: &Index) -> std::io::Result<()> {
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
        Ok(Request::Status) => reply(&Response::Status(StatusResponse {
            indexed_count: index.count(),
            status: DaemonStatus::Ready,
            status_message: String::new(),
            watcher_healthy: true,
            watched_dir_count: 12,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 0,
            watcher_backend: WatcherBackend::Fanotify,
            watch_limit: None,
        })),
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
                total_size: 0,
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
                            is_dir: false,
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

fn serve(socket: &Path, index: Index) -> std::io::Result<()> {
    let listener = UnixListener::bind(socket)?;
    let index = Arc::new(index);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let index = index.clone();
            // Superseded queries close their connection, which ends the reply.
            std::thread::spawn(move || answer(&mut stream, &index));
        }
    });
    Ok(())
}

fn key(ui: &AppWindow, text: impl Into<SharedString>) {
    let text = text.into();
    let window = ui.window();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn alt(ui: &AppWindow, with: Key) {
    let alt: SharedString = Key::Alt.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: alt.clone() });
    key(ui, with);
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text: alt });
}

fn type_text(ui: &AppWindow, text: &str) {
    for ch in text.chars() {
        key(ui, ch);
    }
}

fn click(ui: &AppWindow, x: f32, y: f32) {
    let position = LogicalPosition::new(x, y);
    let button = PointerEventButton::Left;
    for event in [
        WindowEvent::PointerMoved { position },
        WindowEvent::PointerPressed { position, button },
        WindowEvent::PointerReleased { position, button },
    ] {
        ui.window().dispatch_event(event);
    }
}

fn query(ui: &AppWindow, expected: &str) {
    assert_eq!(ui.get_query_text(), expected);
}

fn found(ui: &AppWindow, total: usize) {
    assert!(!ui.get_busy() && !ui.get_has_error(), "{}", ui.get_status());
    assert_eq!(
        worker::results(ui).total(),
        total,
        "{}",
        ui.get_query_text()
    );
}

fn suggestions(ui: &AppWindow) -> Vec<String> {
    assert_eq!(
        ui.get_completions_open(),
        ui.get_completions().row_count() > 0
    );
    ui.get_completions()
        .iter()
        .map(|entry| entry.label.to_string())
        .collect()
}

fn bookmark_names(ui: &AppWindow) -> Vec<String> {
    ui.get_bookmarks()
        .iter()
        .map(|entry| entry.name.to_string())
        .collect()
}

/// Amber pixels in a column of the table: the highlight over either background.
fn tint(x: std::ops::Range<usize>, y: std::ops::Range<usize>) -> usize {
    offscreen::count(x, y, |p| {
        i32::from(p.r) - i32::from(p.b) > 30 && i32::from(p.r) - i32::from(p.g) < 90
    })
}

const NAME: std::ops::Range<usize> = 72..246;
const PATH: std::ops::Range<usize> = 270..578;
const ROWS: std::ops::Range<usize> = 84..540;
/// Centre of the Bookmarks button on the rail.
const BOOKMARKS: (f32, f32) = (18.0, 60.0);

type Step = (u64, Box<dyn Fn(&AppWindow)>);

fn step(wait_ms: u64, run: impl Fn(&AppWindow) + 'static) -> Step {
    (wait_ms, Box::new(run))
}

/// The whole flow in one theme. Each step waits, checks the previous step's
/// outcome and then acts.
fn flow(theme: preferences::Theme) -> Vec<Step> {
    vec![
        step(300, move |ui| {
            preferences::apply_theme(ui, theme);
            let _ = std::fs::remove_file(history::path());
            ui.invoke_clear_search();
        }),
        // Match highlighting.
        step(700, |ui| {
            found(ui, LOGS + 10);
            assert_eq!(tint(NAME, ROWS), 0, "an empty query highlights nothing");
            type_text(ui, "report");
        }),
        step(900, |ui| {
            found(ui, 6);
            assert!(suggestions(ui).is_empty(), "ordinary words stay quiet");
            assert!(tint(NAME, ROWS) > 1500, "names are not highlighted");
            assert_eq!(tint(PATH, ROWS), 0, "paths were not searched");
            key(ui, Key::Return);
            type_text(ui, " path:");
        }),
        step(300, |ui| type_text(ui, "documents")),
        step(1200, |ui| {
            found(ui, 4);
            assert!(tint(NAME, ROWS) > 1000 && tint(PATH, ROWS) > 1500);
            key(ui, Key::Return);
        }),
        // Filter suggestions.
        step(300, |ui| {
            ui.invoke_clear_search();
            type_text(ui, "so");
        }),
        step(700, |ui| {
            assert_eq!(suggestions(ui), ["sort:"]);
            key(ui, Key::Tab);
            query(ui, "sort:");
        }),
        step(700, |ui| {
            assert_eq!(suggestions(ui)[0], "sort:modified-desc");
            assert_eq!(ui.get_completion_index(), -1);
            key(ui, Key::Tab);
            key(ui, Key::DownArrow);
            key(ui, Key::DownArrow);
            assert_eq!(ui.get_completion_index(), 2);
        }),
        step(900, |ui| {
            key(ui, Key::Return);
            query(ui, "sort:size-desc");
            assert!(suggestions(ui).is_empty());
            // The cursor follows the inserted text.
            type_text(ui, " dm:");
            query(ui, "sort:size-desc dm:");
        }),
        step(900, |ui| {
            assert!(suggestions(ui).contains(&"dm:yesterday".to_string()));
            // Escape closes the list and leaves the query alone.
            key(ui, Key::Escape);
            query(ui, "sort:size-desc dm:");
            assert!(suggestions(ui).is_empty());
            ui.invoke_clear_search();
            type_text(ui, "size:");
        }),
        step(900, |ui| {
            assert_eq!(suggestions(ui)[0], "size:>10mb");
            // Second row of the list, below the search field.
            click(ui, 160.0, 93.0);
            query(ui, "size:>100mb");
            assert!(suggestions(ui).is_empty());
            key(ui, Key::Return);
        }),
        // Recent searches.
        step(500, |ui| {
            assert_eq!(
                history::load(&history::path()).unwrap(),
                ["size:>100mb", "report path:documents", "report"]
            );
            ui.invoke_clear_search();
            type_text(ui, "main");
        }),
        step(600, |ui| {
            found(ui, 1);
            alt(ui, Key::UpArrow);
            query(ui, "size:>100mb");
        }),
        step(600, |ui| {
            found(ui, 0);
            alt(ui, Key::UpArrow);
            query(ui, "report path:documents");
        }),
        step(600, |ui| {
            found(ui, 4);
            alt(ui, Key::UpArrow);
            alt(ui, Key::UpArrow);
            query(ui, "report");
        }),
        step(600, |ui| {
            found(ui, 6);
            for expected in ["report path:documents", "size:>100mb", "main"] {
                alt(ui, Key::DownArrow);
                query(ui, expected);
            }
            alt(ui, Key::DownArrow);
            query(ui, "main");
            assert_eq!(history::load(&history::path()).unwrap().len(), 3);
        }),
        // A query left alone is remembered without Enter.
        step(300, |ui| type_text(ui, ".rs")),
        step(1900, |ui| {
            assert_eq!(history::load(&history::path()).unwrap()[0], "main.rs");
            key(ui, Key::Escape);
            type_text(ui, "ext:pdf report");
        }),
        // Bookmarks.
        step(500, |ui| {
            found(ui, 2);
            click(ui, BOOKMARKS.0, BOOKMARKS.1);
            assert!(ui.get_bookmarks_open());
        }),
        step(500, |ui| {
            assert!(bookmark_names(ui).is_empty());
            // The name field has focus as soon as the popover opens.
            type_text(ui, "PDF reports");
        }),
        step(500, |ui| {
            key(ui, Key::Return);
            assert_eq!(bookmark_names(ui), ["PDF reports"]);
            query(ui, "ext:pdf report");
            // A search that cannot run is refused with the reason.
            ui.set_query_text("\"open".into());
            assert!(!ui.invoke_bookmark_save("Broken".into()));
            assert!(ui.get_bookmark_error().contains("unterminated"));
        }),
        step(700, |ui| {
            assert_eq!(bookmark_names(ui), ["PDF reports"]);
            ui.set_query_text("ext:pdf report".into());
            key(ui, Key::Escape);
            assert!(!ui.get_bookmarks_open());
            query(ui, "ext:pdf report");
            ui.invoke_clear_search();
            ui.invoke_open_bookmarks();
        }),
        step(800, |ui| {
            // With no query there is nothing to save, so the list comes first.
            click(ui, 160.0, 118.0);
            assert!(!ui.get_bookmarks_open());
            query(ui, "ext:pdf report");
        }),
        step(500, |ui| {
            found(ui, 2);
            ui.invoke_clear_search();
            ui.invoke_open_bookmarks();
        }),
        step(500, |ui| {
            click(ui, 374.0, 118.0);
            assert!(ui.get_bookmarks_open() && bookmark_names(ui).is_empty());
            assert!(bookmarks::load(&bookmarks::path()).unwrap().is_empty());
        }),
        // Large results: scrolled highlights and their cost.
        step(500, |ui| {
            key(ui, Key::Escape);
            type_text(ui, "service");
        }),
        step(2500, |ui| {
            found(ui, LOGS);
            for _ in 0..40 {
                ui.window().dispatch_event(WindowEvent::PointerScrolled {
                    position: LogicalPosition::new(300.0, 300.0),
                    delta_x: 0.0,
                    delta_y: -97.0,
                });
                offscreen::render();
            }
        }),
        step(600, |ui| {
            assert!(
                tint(NAME, ROWS) > 4000,
                "highlights were lost while scrolling"
            );
            measure(ui);
            ui.invoke_select_row(i32::try_from(LOGS - 1).unwrap());
        }),
        step(900, |ui| {
            assert!(tint(NAME, ROWS) > 4000, "the last rows are not highlighted");
            // The rail, pills and popovers still fit at the minimum width.
            ui.window().set_size(LogicalSize::new(560.0, 580.0));
            ui.invoke_select_row(-1);
            ui.invoke_clear_search();
            type_text(ui, "dm:");
        }),
        step(900, |ui| {
            assert!(suggestions(ui).len() > 1);
            ui.invoke_open_bookmarks();
        }),
        step(900, |ui| {
            key(ui, Key::Escape);
            ui.window().set_size(LogicalSize::new(900.0, 580.0));
        }),
    ]
}

/// Compare scrolling with and without highlights over the same rows.
fn measure(ui: &AppWindow) {
    let scroll = |ui: &AppWindow| {
        let mut total = Duration::ZERO;
        for step in 0..120 {
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(300.0, 300.0),
                delta_x: 0.0,
                delta_y: if step < 60 { -34.0 } else { 34.0 },
            });
            total += offscreen::render();
        }
        total / 120
    };
    scroll(ui);
    let with = scroll(ui);
    // Only the text changes here: the rows stay those of the last search.
    let text = ui.get_query_text();
    ui.set_query_text("".into());
    scroll(ui);
    let without = scroll(ui);
    ui.set_query_text(text);
    println!("scrolling {LOGS} rows: {with:?} per frame with highlights, {without:?} without");
}

fn encode(frames: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let video = frames.with_file_name("search-ergonomics-visual.webm");
    let status = std::process::Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-framerate", "10", "-i"])
        .arg(frames.join("frame-%04d.png"))
        .args(["-c:v", "libvpx-vp9", "-crf", "24", "-b:v", "0"])
        .args(["-pix_fmt", "yuv420p"])
        .arg(&video)
        .status()?;
    if !status.success() {
        return Err("ffmpeg could not encode the frames".into());
    }
    Ok(video)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frames = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/search-ergonomics-frames"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&frames)?;
    // A shorter run must not leave frames of an earlier one in the video.
    for index in 0.. {
        if std::fs::remove_file(frames.join(format!("frame-{index:04}.png"))).is_err() {
            break;
        }
    }
    let profile = tempfile::tempdir()?;
    let socket = profile.path().join("toged.sock");
    // SAFETY: set before spawning any threads in this standalone visual harness.
    unsafe {
        std::env::set_var("TOGE_SOCKET", &socket);
        std::env::set_var("XDG_CONFIG_HOME", profile.path().join("config"));
        std::env::set_var("XDG_STATE_HOME", profile.path().join("state"));
    }
    serve(&socket, fixture())?;
    offscreen::install(frames.clone())?;

    let ui = windows::open()?;
    ui.set_preview_visible(false);
    let steps: Vec<_> = [preferences::Theme::Light, preferences::Theme::Dark]
        .into_iter()
        .flat_map(flow)
        .collect();
    let done = Rc::new(Cell::new(0));
    let (weak, progress) = (ui.as_weak(), done.clone());
    let total = steps.len();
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
            let ui = weak.upgrade().unwrap();
            println!(
                "step {index}: {:?} {}",
                ui.get_query_text(),
                ui.get_status()
            );
            run(&ui);
            progress.set(index + 1);
            let wait = steps.get(index + 1).map_or(500, |step| step.0);
            due = std::time::Instant::now() + Duration::from_millis(wait);
        },
    );
    slint::run_event_loop_until_quit()?;
    timer.stop();
    assert_eq!(done.get(), total);
    windows::shutdown();
    println!("PASS: {}", encode(&frames)?.display());
    Ok(())
}
