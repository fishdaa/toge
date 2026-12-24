//! Offscreen Slint verification of the main window: the activity rail and its
//! popovers, the search field with its inline options, filter pills, results with
//! file icons and match tints, the empty state, and the resizable preview pane
//! with its header actions. The flow runs in dark, then in light, against a small
//! daemon stand-in over real files. It uses the software renderer without a window.
//!
//! Run with an optional output directory. It receives `idea-b-dark.png`,
//! `idea-b-light.png`, `idea-b-empty.png` and the recording `idea-b-demo.webm`.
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

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 700;
const FRAME: Duration = Duration::from_millis(100);
/// The size of the window, for places measured from its right or bottom edge.
const W: f32 = 1280.0;
const H: f32 = 700.0;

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

    pub fn save(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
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

const CODE: &str = r#"//! Colors shared by every window.
use std::fmt;

/// The scheme chosen in Options.
#[derive(Clone, Copy, Debug, Default)]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const fn index(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
        }
    }
}

impl fmt::Display for Theme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let name = match self {
            Self::System => "Follow the desktop",
            Self::Light => "Light",
            Self::Dark => "Dark",
        };
        f.write_str(name)
    }
}
"#;

/// Files below `home`, listed with made-up sizes.
fn fixture(home: &Path) -> std::io::Result<Index> {
    let mut index = Index::new();
    let folders = ["Projects/toge/src/themes", "Pictures/My Themes", "Music"];
    let files = [
        ("Projects/toge/src/theme.rs", 14_320),
        ("Projects/toge/src/theme_tokens.rs", 9_870),
        ("Projects/toge/src/main.rs", 3_020),
        ("Projects/toge/src/theme_test.py", 2_210),
        ("Projects/toge/assets/theme-preview.png", 840_120),
        ("Projects/toge/themes.zip", 1_204_000),
        ("Projects/website/src/theme.css", 18_440),
        ("Projects/website/src/ThemeSwitcher.tsx", 6_112),
        ("Projects/website/src/themes.json", 4_730),
        ("Documents/Theme park tickets.pdf", 245_000),
        ("Documents/Quarterly theme review.odt", 48_200),
        ("Pictures/My Themes/Breeze dark.jpg", 3_300_000),
        ("Music/Main Theme.flac", 31_400_000),
        ("Videos/theme-demo.webm", 12_800_000),
        ("Projects/toge/README.md", 18_900),
        ("Projects/toge/Makefile", 1_140),
    ];
    let day = 86_400;
    for (number, folder) in (0..).zip(folders) {
        std::fs::create_dir_all(home.join(folder))?;
        let path = home.join(folder).to_string_lossy().into_owned();
        index.insert_with_metadata(&path, true, 0, 1_765_000_000 - number * day, 0, 0);
    }
    for (number, (file, size)) in (0..).zip(files) {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(&path, CODE)?;
        let modified = 1_766_400_000 - number * day * 3;
        index.insert_with_metadata(&path.to_string_lossy(), false, size, modified, 0, 0);
    }
    Ok(index)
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

fn pills(ui: &AppWindow) -> Vec<String> {
    ui.get_filter_pills()
        .iter()
        .map(|pill| format!("{} {}", pill.name, pill.value).trim_end().into())
        .collect()
}

fn pointer(ui: &AppWindow, x: f32, y: f32, event: impl Fn(LogicalPosition) -> WindowEvent) {
    ui.window()
        .dispatch_event(event(LogicalPosition::new(x, y)));
}

fn hover(ui: &AppWindow, x: f32, y: f32) {
    pointer(ui, x, y, |position| WindowEvent::PointerMoved { position });
}

fn press(ui: &AppWindow, x: f32, y: f32) {
    let button = PointerEventButton::Left;
    hover(ui, x, y);
    pointer(ui, x, y, |position| WindowEvent::PointerPressed {
        position,
        button,
    });
}

fn release(ui: &AppWindow, x: f32, y: f32) {
    let button = PointerEventButton::Left;
    pointer(ui, x, y, |position| WindowEvent::PointerReleased {
        position,
        button,
    });
}

/// Centres of the rail's buttons.
const RAIL: f32 = 18.0;
const BOOKMARKS: f32 = 60.0;
const FILTER: f32 = 94.0;
const PREVIEW: f32 = H - 124.0;
const EXPORT: f32 = H - 90.0;
const HELP: f32 = H - 56.0;
/// Centres of the search options, from the window's right edge.
const MATCH_CASE: f32 = W - 113.0;
const SEARCH_ROW: f32 = 26.0;
/// Centre of the first result while pills are shown.
const FIRST_ROW: f32 = 129.0;
/// Centre of the preview's header, and of its Open button.
const PREVIEW_HEADER: f32 = 104.0;
const OPEN: f32 = W - 103.0;
const PROPERTIES: f32 = W - 19.0;

const QUERY: &str = "theme path:toge size:>2kb";

type Step = (u64, Box<dyn Fn(&AppWindow)>);

fn step(wait_ms: u64, run: impl Fn(&AppWindow) + 'static) -> Step {
    (wait_ms, Box::new(run))
}

fn saved_width() -> Option<f32> {
    preferences::load(&preferences::path()).preview_width
}

/// The whole flow in one theme. Each step waits, checks the previous step's
/// outcome and then acts.
#[allow(
    clippy::too_many_lines,
    reason = "one scripted walkthrough, read in order"
)]
fn flow(theme: preferences::Theme, output: &Path, log: &Path) -> Vec<Step> {
    let dark = theme == preferences::Theme::Dark;
    let shot = output.join(if dark {
        "idea-b-dark.png"
    } else {
        "idea-b-light.png"
    });
    let empty = output.join("idea-b-empty.png");
    let log = log.to_path_buf();
    vec![
        step(300, move |ui| {
            preferences::apply_theme(ui, theme);
            ui.invoke_clear_search();
            ui.invoke_select_row(-1);
        }),
        step(700, |ui| {
            found(ui, 19);
            assert!(pills(ui).is_empty());
            type_text(ui, QUERY);
        }),
        // The File type popover, with the mouse.
        step(900, |ui| {
            found(ui, 5);
            assert_eq!(pills(ui), ["path toge", "size >2kb"]);
            click(ui, RAIL, FILTER);
            assert!(ui.get_filter_open());
        }),
        step(900, |ui| {
            // From Everything to Code, the last of the choices.
            for _ in 0..9 {
                key(ui, Key::DownArrow);
            }
        }),
        step(600, |ui| {
            key(ui, Key::Return);
            assert!(!ui.get_filter_open());
            assert_eq!(ui.get_filter_preset(), 8);
            assert_eq!(pills(ui), ["path toge", "size >2kb", "type Code"]);
        }),
        step(700, |ui| {
            found(ui, 3);
            click(ui, 200.0, FIRST_ROW);
            assert_eq!(ui.get_selected(), 0);
        }),
        // The split pane.
        step(1000, |ui| {
            assert!(ui.get_preview_text_ready(), "{}", ui.get_preview_message());
            let divider = W - ui.get_preview_width() - 2.5;
            press(ui, divider, 400.0);
            hover(ui, divider - 60.0, 400.0);
        }),
        step(300, |ui| {
            hover(ui, W - ui.get_preview_width() - 42.5, 400.0);
        }),
        step(300, |ui| {
            let divider = W - ui.get_preview_width() - 2.5;
            release(ui, divider, 400.0);
            assert!((ui.get_preview_width() - 400.0).abs() < 1.5);
            assert_eq!(saved_width(), Some(ui.get_preview_width().round()));
            hover(ui, 300.0, 400.0);
        }),
        step(700, move |_| {
            offscreen::render();
            offscreen::save(&shot).unwrap();
        }),
        // The preview's header.
        step(300, move |ui| {
            let _ = std::fs::remove_file(&log);
            click(ui, OPEN, PREVIEW_HEADER);
            let log = log.clone();
            slint::Timer::single_shot(Duration::from_millis(500), move || {
                let log = std::fs::read_to_string(&log).unwrap();
                assert!(log.contains("/Projects/toge/src/theme.rs"), "{log}");
            });
        }),
        step(800, |ui| {
            click(ui, PROPERTIES, PREVIEW_HEADER);
        }),
        step(900, |ui| {
            assert!(ui.get_modal_open());
            key(ui, Key::Escape);
            assert!(!ui.get_modal_open());
            // A double click brings the default width back.
            let divider = W - ui.get_preview_width() - 2.5;
            click(ui, divider, 400.0);
            click(ui, divider, 400.0);
            assert!((ui.get_preview_width() - 300.0).abs() < 0.1);
            assert_eq!(saved_width(), Some(300.0));
            hover(ui, 300.0, 400.0);
        }),
        // Search options.
        step(600, |ui| {
            click(ui, MATCH_CASE, SEARCH_ROW);
            assert!(ui.get_match_case());
            query(
                ui,
                &format!(
                    "case: {QUERY} {}",
                    ui.get_query_text().rsplit(' ').next().unwrap()
                ),
            );
        }),
        step(800, |ui| {
            click(ui, MATCH_CASE, SEARCH_ROW);
            assert!(!ui.get_match_case());
            assert!(ui.get_query_text().starts_with(QUERY));
        }),
        // Pills go one at a time; the first is always at the same place.
        step(700, |ui| {
            click(ui, 130.0, 64.0);
            assert_eq!(pills(ui), ["size >2kb", "type Code"]);
        }),
        step(700, |ui| {
            found(ui, 5);
            click(ui, 128.0, 64.0);
            assert_eq!(pills(ui), ["type Code"]);
        }),
        step(700, |ui| {
            click(ui, 130.0, 64.0);
            assert!(pills(ui).is_empty());
            assert_eq!(ui.get_filter_preset(), 0);
            query(ui, "theme");
        }),
        // Nothing found, and the way out.
        step(700, |ui| {
            found(ui, 14);
            ui.invoke_clear_search();
            type_text(ui, "budget ext:ods size:>10mb");
        }),
        step(900, move |ui| {
            found(ui, 0);
            assert!(ui.get_no_matches());
            if dark {
                ui.invoke_completions_dismissed();
                offscreen::render();
                offscreen::save(&empty).unwrap();
            }
        }),
        step(900, |ui| {
            click(ui, 38.0 + (W - 343.0) / 2.0, 447.0);
            query(ui, "");
        }),
        // The other popovers, and closing them.
        step(700, |ui| {
            found(ui, 19);
            click(ui, RAIL, BOOKMARKS);
            assert!(ui.get_bookmarks_open());
        }),
        step(800, |ui| {
            // Another rail button switches over directly.
            click(ui, RAIL, EXPORT);
            assert!(ui.get_export_open() && !ui.get_bookmarks_open());
        }),
        step(800, |ui| {
            click(ui, RAIL, HELP);
            assert!(ui.get_help_open() && !ui.get_export_open());
        }),
        step(900, |ui| {
            click(ui, 900.0, 300.0);
            assert!(!ui.get_help_open());
            click(ui, RAIL, PREVIEW);
            assert!(!ui.get_preview_visible());
        }),
        step(700, |ui| {
            click(ui, RAIL, PREVIEW);
            assert!(ui.get_preview_visible());
            // The narrowest window, with everything open.
            type_text(
                ui,
                "theme size:>1kb path:Projects dm:2025-12-04 ext:rs;tsx;css",
            );
            ui.invoke_select_row(0);
            ui.window().set_size(LogicalSize::new(560.0, H));
        }),
        step(1200, |ui| {
            found(ui, 1);
            assert_eq!(pills(ui).len(), 4);
            assert!(ui.get_preview_width() >= 220.0 && ui.get_preview_width() < 300.0);
            ui.window().set_size(LogicalSize::new(W, H));
        }),
        step(400, |ui| {
            // The chosen width is back.
            assert!((ui.get_preview_width() - 300.0).abs() < 0.1);
        }),
    ]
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

/// An `xdg-open` that only writes down what it was asked to open.
fn stub_opener(bin: &Path, log: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(bin)?;
    let path = bin.join("xdg-open");
    std::fs::write(
        &path,
        format!("#!/bin/sh\necho \"$1\" >> '{}'\n", log.display()),
    )?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/v040-pr2"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&output)?;
    let profile = tempfile::Builder::new().prefix("visual-").tempdir()?;
    let root = profile.path();
    let frames = std::env::var_os("KEEP").map_or_else(|| root.join("frames"), PathBuf::from);
    std::fs::create_dir_all(&frames)?;
    let (socket, log) = (root.join("toged.sock"), root.join("opened"));
    stub_opener(&root.join("bin"), &log)?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(root.join("bin")).chain(std::env::split_paths(&path)),
    )?;
    // SAFETY: set before spawning any threads in this standalone visual harness.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("TOGE_SOCKET", &socket);
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_CACHE_HOME", root.join("cache"));
        // Keep the test away from the real desktop.
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
    }
    serve(&socket, fixture(&root.join("home"))?)?;
    offscreen::install(frames.clone())?;

    let ui = windows::open()?;
    let steps: Vec<_> = [preferences::Theme::Dark, preferences::Theme::Light]
        .into_iter()
        .flat_map(|theme| flow(theme, &output, &log))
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
    let video = output.join("idea-b-demo.webm");
    encode(&frames, &video)?;
    println!("PASS: {}", video.display());
    Ok(())
}
