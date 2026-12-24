//! Offscreen Slint verification of the thumbnails grid: switching from the list on
//! the activity rail, tile sizes, two-dimensional keyboard navigation, ranges, the
//! context menu, inline rename, scrolling, sorting and the preview pane beside it.
//! Real pictures, a video and a PDF are decoded, next to files that keep their icon.
//! It runs against a small daemon stand-in and uses the software renderer without a
//! window.
//!
//! Needs `ffmpeg`, and Poppler or `MuPDF`. Run with an optional output directory. It
//! receives `grid-*.png` and the recording `grid-demo.webm`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "a drawn test pattern"
)]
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
use slint::{ComponentHandle, LogicalPosition, Model, SharedString};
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
/// The lowest that the window gets.
const LOW: u32 = 322;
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

    pub fn resize(width: u32, height: u32) {
        let window = WINDOW.with_borrow(|window| window.clone().expect("window"));
        window.set_size(PhysicalSize::new(width, height));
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

/// A landscape with its own colors and shape for every `number`.
fn picture(number: u32, width: u32, height: u32) -> image::RgbImage {
    const SKIES: [[f32; 3]; 6] = [
        [90.0, 160.0, 230.0],
        [240.0, 150.0, 90.0],
        [60.0, 70.0, 130.0],
        [150.0, 200.0, 210.0],
        [230.0, 120.0, 140.0],
        [110.0, 180.0, 160.0],
    ];
    let sky = SKIES[number as usize % SKIES.len()];
    let seed = number as f32;
    image::RgbImage::from_fn(width, height, |x, y| {
        let (u, v) = (x as f32 / width as f32, y as f32 / height as f32);
        let ridge = |depth: f32| {
            0.45 + depth * 0.15
                + 0.09 * (u * (5.0 + depth * 3.0) + seed * 1.7 + depth).sin()
                + 0.04 * (u * 17.0 + seed * depth).cos()
        };
        let sun = (u - 0.2 - (seed * 0.37).fract() * 0.6)
            .hypot((v - 0.22) * height as f32 / width as f32);
        let color = match (0..3).rev().find(|depth| v > ridge(*depth as f32)) {
            Some(depth) => sky.map(|part| part * (0.62 - depth as f32 * 0.2)),
            None if sun < 0.07 => [255.0, 244.0, 214.0],
            None => sky.map(|part| part + (255.0 - part) * v * 1.1),
        };
        image::Rgb(color.map(|part| part.clamp(0.0, 255.0) as u8))
    })
}

/// One page with a heading and lines, in the fewest objects a reader accepts.
fn document() -> String {
    use std::fmt::Write as _;

    let mut page = String::from("0.1 0.35 0.65 rg 60 700 300 34 re f 0.75 g ");
    for line in 0..22 {
        let width = 480 - (line * 67) % 150;
        let _ = write!(page, "60 {} {width} 9 re f ", 650 - line * 26);
    }
    format!(
        "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
         2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
         3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Contents 4 0 R>>endobj\n\
         4 0 obj<</Length {}>>stream\n{page}\nendstream endobj\n\
         trailer<</Root 1 0 R>>\n",
        page.len()
    )
}

/// Pictures and other files below `home`.
fn fixture(home: &Path) -> Result<Index, Box<dyn std::error::Error>> {
    let pictures = home.join("Pictures/Holiday");
    std::fs::create_dir_all(pictures.join("Album"))?;
    let sizes = [(960, 640), (640, 960), (800, 800), (1280, 540)];
    for number in 0..60 {
        let (width, height) = sizes[number as usize % sizes.len()];
        let extension = if number % 3 == 0 { "png" } else { "jpg" };
        let name = format!("IMG_{:04}.{extension}", 2041 + number);
        picture(number, width, height).save(pictures.join(name))?;
    }
    let long = "A walk along the coast with everybody, second day, before the rain.jpg";
    picture(7, 960, 640).save(pictures.join(long))?;
    image::RgbImage::from_pixel(48, 48, image::Rgb([61, 174, 233]))
        .save(pictures.join("Badge.png"))?;
    std::fs::write(pictures.join("Broken.png"), "not a picture")?;
    std::fs::write(pictures.join("Itinerary.pdf"), document())?;
    std::fs::write(pictures.join("Packing list.txt"), "Boots\nMap\n")?;
    std::fs::write(pictures.join("Backup.zip"), "")?;
    let status = std::process::Command::new("ffmpeg")
        .args(["-loglevel", "error", "-loop", "1", "-t", "2", "-i"])
        .arg(pictures.join("IMG_2041.png"))
        .args(["-vf", "scale=480:320,format=yuv420p", "-r", "10"])
        .arg(pictures.join("Clip.webm"))
        .status()?;
    if !status.success() {
        return Err("ffmpeg could not make the video".into());
    }
    let mut index = Index::new();
    let mut entries: Vec<_> = std::fs::read_dir(&pictures)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let metadata = entry.metadata()?;
        let modified = metadata.modified()?.duration_since(std::time::UNIX_EPOCH)?;
        index.insert_with_metadata(
            &entry.path().to_string_lossy(),
            metadata.is_dir(),
            metadata.len(),
            i64::try_from(modified.as_secs())?,
            0,
            0,
        );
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

fn pointer(ui: &AppWindow, x: f32, y: f32, event: impl Fn(LogicalPosition) -> WindowEvent) {
    ui.window()
        .dispatch_event(event(LogicalPosition::new(x, y)));
}

fn hover(ui: &AppWindow, x: f32, y: f32) {
    pointer(ui, x, y, |position| WindowEvent::PointerMoved { position });
}

/// Centres of the rail's buttons.
const RAIL: f32 = 18.0;
const VIEW: f32 = H - 158.0;
/// Centres of the buttons for the tile size, from the right edge of the results.
const SMALL: f32 = 68.0;
const MEDIUM: f32 = 43.0;
const LARGE: f32 = 18.0;

type Step = (u64, Box<dyn Fn(&AppWindow)>);

fn step(wait_ms: u64, run: impl Fn(&AppWindow) + 'static) -> Step {
    (wait_ms, Box::new(run))
}

fn saved_view() -> preferences::ViewMode {
    preferences::load(&preferences::path()).view_mode
}

/// Click a button at the right end of the heading above the tiles.
fn size_button(ui: &AppWindow, from_right: f32) {
    let pane = if ui.get_preview_visible() {
        ui.get_preview_width() + 5.0
    } else {
        0.0
    };
    click(ui, W - pane - from_right, ui.get_grid_top() - 15.0);
}

/// Centre of the picture of a tile in view.
#[allow(clippy::cast_precision_loss, reason = "a few tiles")]
fn tile(ui: &AppWindow, index: i32) -> (f32, f32) {
    let (row, column) = (index / ui.get_grid_columns(), index % ui.get_grid_columns());
    (
        38.0 + (column as f32 + 0.5) * ui.get_grid_tile_width(),
        ui.get_grid_top() + ui.get_grid_scroll_y() + (row as f32 + 0.4) * ui.get_grid_tile_height(),
    )
}

/// Every tile in view shows its picture, except the files that have none.
fn all_decoded(ui: &AppWindow) {
    let thumbnails = ui.get_thumbnails();
    let results = worker::results(ui);
    for index in ui.get_grid_first_visible()..ui.get_grid_end_visible() {
        let path = results.path(index).unwrap();
        let plain = ["Album", "Broken.png", "Packing list.txt", "Backup.zip"]
            .iter()
            .any(|name| path.ends_with(name));
        let thumbnail = thumbnails
            .row_data(usize::try_from(index).unwrap())
            .unwrap();
        assert_eq!(thumbnail.ready, !plain, "{path}");
    }
}

fn save(path: &Path) {
    offscreen::render();
    offscreen::save(path).unwrap();
}

/// The whole walkthrough. Each step waits, checks the previous step's outcome and
/// then acts.
#[allow(
    clippy::too_many_lines,
    reason = "one scripted walkthrough, read in order"
)]
fn flow(output: &Path) -> Vec<Step> {
    use preferences::{Theme, ViewMode};
    let shot = |name: &str| output.join(format!("grid-{name}.png"));
    let [
        medium,
        light,
        small,
        large,
        preview,
        list,
        menu,
        rename,
        rename_low,
        sorted,
    ] = [
        "medium-dark",
        "medium-light",
        "small-dark",
        "large-dark",
        "with-preview-dark",
        "off-list-dark",
        "menu-light",
        "rename-dark",
        "rename-low-dark",
        "sorted-light",
    ]
    .map(shot);
    vec![
        step(700, |ui| {
            preferences::apply_theme(ui, Theme::Dark);
            assert_eq!(worker::results(ui).total(), 68);
            assert!(!ui.get_grid_active());
            click(ui, RAIL, VIEW);
            assert_eq!(ui.get_view_mode(), 2);
            assert_eq!(saved_view(), ViewMode::GridMedium);
        }),
        // Beside the preview pane, with keys in both directions.
        step(1500, |ui| {
            all_decoded(ui);
            assert_eq!((ui.get_selected(), ui.get_grid_columns()), (0, 5));
            key(ui, Key::RightArrow);
            key(ui, Key::DownArrow);
            assert_eq!(ui.get_selected(), 6);
            key(ui, Key::RightArrow);
            assert_eq!(ui.get_selected(), 7);
        }),
        step(1200, move |ui| {
            assert!(ui.get_preview_ready(), "{}", ui.get_preview_message());
            save(&preview);
            // The pane goes, and the tiles take its place.
            ui.invoke_toggle_preview();
        }),
        step(1200, move |ui| {
            all_decoded(ui);
            assert_eq!((ui.get_selected(), ui.get_grid_columns()), (7, 7));
            save(&medium);
            size_button(ui, SMALL);
            assert_eq!(saved_view(), ViewMode::GridSmall);
        }),
        step(1500, move |ui| {
            all_decoded(ui);
            assert_eq!(ui.get_grid_columns(), 11);
            save(&small);
            size_button(ui, LARGE);
            assert_eq!(saved_view(), ViewMode::GridLarge);
        }),
        step(1500, move |ui| {
            all_decoded(ui);
            assert_eq!(ui.get_grid_columns(), 4);
            save(&large);
            key(ui, Key::PageDown);
            assert_eq!(ui.get_selected(), 11);
        }),
        step(500, |ui| {
            key(ui, Key::End);
            assert_eq!(ui.get_selected(), 67);
        }),
        step(900, |ui| {
            all_decoded(ui);
            assert_eq!(ui.get_grid_end_visible(), 68);
            key(ui, Key::Home);
        }),
        // Rename edits the label in place.
        step(700, |ui| {
            assert!(ui.get_grid_scroll_y().abs() < 0.1);
            key(ui, Key::RightArrow);
            key(ui, Key::RightArrow);
            key(ui, Key::F2);
        }),
        step(500, move |ui| {
            assert_eq!(ui.get_rename_row(), 2);
            save(&rename);
            // The field stays in view when the window gets lower than the tile.
            offscreen::resize(WIDTH, LOW);
        }),
        step(700, |ui| {
            assert!(ui.get_grid_visible_height() < ui.get_grid_tile_height());
            assert_eq!(ui.get_rename_row(), 2);
            key(ui, Key::Escape);
            assert_eq!(ui.get_rename_row(), -1);
            key(ui, Key::RightArrow);
        }),
        // And is brought into view when renaming starts in such a window.
        step(700, |ui| {
            assert_eq!(ui.get_selected(), 3);
            assert!(ui.get_grid_scroll_y().abs() < 0.1);
            key(ui, Key::F2);
        }),
        step(500, |ui| {
            assert_eq!(ui.get_rename_row(), 3);
            key(ui, "Shore");
        }),
        step(700, move |ui| {
            assert!(ui.get_rename_name().starts_with("Shore."));
            assert!(ui.get_grid_scroll_y() < 0.0);
            save(&rename_low);
            key(ui, Key::Escape);
            assert_eq!(ui.get_rename_row(), -1);
            offscreen::resize(WIDTH, HEIGHT);
            size_button(ui, MEDIUM);
        }),
        // The mouse: a range, and the menu for it.
        step(900, |ui| {
            preferences::apply_theme(ui, Theme::Light);
            let (x, y) = tile(ui, 9);
            click(ui, x, y);
            assert_eq!(ui.get_selected(), 9);
        }),
        step(500, move |ui| {
            save(&light);
            let shift = SharedString::from(Key::Shift);
            let window = ui.window();
            window.dispatch_event(WindowEvent::KeyPressed {
                text: shift.clone(),
            });
            let (x, y) = tile(ui, 12);
            click(ui, x, y);
            window.dispatch_event(WindowEvent::KeyReleased { text: shift });
            assert_eq!((ui.get_selection_anchor(), ui.get_selected()), (9, 12));
        }),
        step(500, |ui| {
            let (x, y) = tile(ui, 10);
            let button = PointerEventButton::Right;
            hover(ui, x, y);
            pointer(ui, x, y, |position| WindowEvent::PointerPressed {
                position,
                button,
            });
            pointer(ui, x, y, |position| WindowEvent::PointerReleased {
                position,
                button,
            });
            assert!(ui.get_context_menu_open());
            assert_eq!(ui.get_selection_anchor(), 9);
        }),
        step(500, move |ui| {
            // Keys leave the selection alone while the menu is open.
            for code in [Key::DownArrow, Key::LeftArrow, Key::End, Key::PageUp] {
                key(ui, code);
            }
            assert!(ui.get_context_menu_open());
            assert_eq!((ui.get_selection_anchor(), ui.get_selected()), (9, 12));
            save(&menu);
            key(ui, Key::Escape);
            assert!(!ui.get_context_menu_open());
        }),
        // Scrolling, one notch at a time.
        step(300, |ui| scroll(ui, -120.0)),
        step(100, |ui| scroll(ui, -120.0)),
        step(100, |ui| scroll(ui, -120.0)),
        step(100, |ui| scroll(ui, -120.0)),
        step(700, |ui| {
            all_decoded(ui);
            assert_eq!(ui.get_grid_first_visible(), 14);
            // The headings sort as those of the list do.
            click(ui, 105.0, ui.get_grid_top() - 15.0);
            assert_eq!(ui.get_sort_column(), 0);
        }),
        step(700, move |ui| {
            save(&sorted);
            preferences::apply_theme(ui, Theme::Dark);
            ui.invoke_select_row(20);
        }),
        step(500, |ui| {
            click(ui, RAIL, VIEW);
            assert!(!ui.get_grid_active());
            assert_eq!(saved_view(), ViewMode::List);
        }),
        step(500, move |ui| {
            assert_eq!(ui.get_selected(), 20);
            save(&list);
            key(ui, Key::DownArrow);
            assert_eq!(ui.get_selected(), 21);
        }),
    ]
}

fn scroll(ui: &AppWindow, delta_y: f32) {
    pointer(ui, 400.0, 400.0, |position| WindowEvent::PointerScrolled {
        position,
        delta_x: 0.0,
        delta_y,
    });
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
        || PathBuf::from("visual-test-artifacts/thumbnails"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&output)?;
    let profile = tempfile::Builder::new().prefix("visual-").tempdir()?;
    let root = profile.path();
    let frames = std::env::var_os("KEEP").map_or_else(|| root.join("frames"), PathBuf::from);
    std::fs::create_dir_all(&frames)?;
    let socket = root.join("toged.sock");
    // SAFETY: set before spawning any threads in this standalone visual harness.
    unsafe {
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
    let steps = flow(&output);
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
                "step {index}: selected {}, {}",
                ui.get_selected(),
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
    let video = output.join("grid-demo.webm");
    encode(&frames, &video)?;
    println!("PASS: {}", video.display());
    Ok(())
}
