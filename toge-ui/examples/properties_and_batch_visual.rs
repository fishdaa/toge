//! Offscreen Slint visual verification of the Properties and Batch rename dialogs,
//! in Light and Dark themes, against a real `toged`:
//! 1. Alt+Enter in the search field, Compute SHA-256, copying and cancelling it
//! 2. Batch rename from the context menu: live preview, a name collision, the rename
//! 3. Regular expression highlighting, and the `content:` match in the preview
//!
//! The session bus, display and clipboard of the desktop are not used. Needs
//! `ffmpeg` and `sha256sum`. Build `toged` first:
//!
//! ```sh
//! cargo build -p toged
//! cargo run -p toge-ui --example properties_and_batch_visual -- [recording.webm]
//! ```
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
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

const WIDTH: u32 = 900;
const HEIGHT: u32 = 580;
const FRAME: Duration = Duration::from_millis(100);
const STAGE: Duration = Duration::from_millis(1200);
/// Stages run once for each theme.
const STAGES: u32 = 17;
/// Line of `main.rs` that holds the text the `content:` search looks for.
const TODO_LINE: usize = 180;
/// The "Batch rename…" entry of the context menu opened by the test.
const BATCH_ITEM: (f32, f32) = (230.0, 395.0);
/// Sparse, and large enough that hashing it is still running at the next stage.
const DISK_SIZE: u64 = 64 << 30;

/// Software-rendered windows; frames of the active one are saved as PNG files.
mod offscreen {
    use super::{FRAME, HEIGHT, WIDTH};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Clipboard, EventLoopProxy, Platform, PlatformError, WindowAdapter};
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
        static ACTIVE: Cell<usize> = const { Cell::new(0) };
        static CLIPBOARD: RefCell<String> = const { RefCell::new(String::new()) };
        static LUMA: Cell<u64> = const { Cell::new(0) };
    }

    /// Record window `index` (in creation order) at this size from now on.
    pub fn activate(index: usize, width: u32, height: u32) {
        ACTIVE.set(index);
        WINDOWS.with_borrow(|windows| windows[index].set_size(PhysicalSize::new(width, height)));
    }

    pub fn clipboard() -> String {
        CLIPBOARD.with_borrow(Clone::clone)
    }

    /// Average brightness of the latest frame.
    pub fn luma() -> u64 {
        LUMA.get()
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

    fn save(path: &Path, pixels: &[Rgb8Pixel]) -> Result<(), Box<dyn std::error::Error>> {
        let file = std::io::BufWriter::new(std::fs::File::create(path)?);
        let mut encoder = png::Encoder::new(file, WIDTH, HEIGHT);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_compression(png::Compression::Fast);
        let bytes: Vec<u8> = pixels.iter().flat_map(|p| [p.r, p.g, p.b]).collect();
        encoder.write_header()?.write_image_data(&bytes)?;
        Ok(())
    }

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
            window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
            WINDOWS.with_borrow_mut(|windows| windows.push(window.clone()));
            Ok(window)
        }
        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Proxy(self.send.clone(), self.quit.clone())))
        }
        fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
            if clipboard == Clipboard::DefaultClipboard {
                CLIPBOARD.set(text.to_string());
            }
        }
        fn run_event_loop(&self) -> Result<(), PlatformError> {
            let mut next = Instant::now();
            let mut index = 0;
            let mut pixels = Vec::new();
            let mut scratch = vec![Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
            while !self.quit.load(Ordering::Acquire) {
                while let Ok(task) = self.receive.try_recv() {
                    task();
                }
                slint::platform::update_timers_and_animations();
                // Like a real window, draw every change, not only the recorded
                // frames: a ListView places its rows while it is drawn.
                let window = WINDOWS.with_borrow(|windows| windows.get(ACTIVE.get()).cloned());
                if let Some(window) = window.filter(|window| window.window().is_visible()) {
                    window.draw_if_needed(|renderer| {
                        renderer.render(&mut scratch, WIDTH as usize);
                    });
                }
                if Instant::now() >= next {
                    let window = WINDOWS.with_borrow(|windows| windows[ACTIVE.get()].clone());
                    pixels.clear();
                    // Smaller and hidden windows leave the rest of the frame grey.
                    pixels.resize((WIDTH * HEIGHT) as usize, Rgb8Pixel::new(90, 90, 96));
                    if window.window().is_visible() {
                        window.request_redraw();
                        window.draw_if_needed(|renderer| {
                            renderer.render(&mut pixels, WIDTH as usize);
                        });
                    }
                    let sum: u64 = pixels.iter().map(|p| u64::from(p.g)).sum();
                    LUMA.set(sum / pixels.len() as u64);
                    save(&self.output.join(format!("frame-{index:04}.png")), &pixels)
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

fn click(window: &slint::Window, x: f32, y: f32, button: PointerEventButton) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn press(window: &slint::Window, key: impl Into<slint::SharedString>) {
    let text = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

fn type_text(window: &slint::Window, text: &str) {
    for ch in text.chars() {
        press(window, ch);
    }
}

fn fixture(root: &Path) -> std::io::Result<()> {
    let home = root.join("home");
    let mut report = b"%PDF-1.4\n".to_vec();
    report.resize(24_500, b'x');
    let code: String = (1..=300)
        .map(|line| {
            if line == TODO_LINE {
                "// TODO: verify the match jump\n".into()
            } else {
                format!("fn step_{line}() {{}}\n")
            }
        })
        .collect();
    let mut files = vec![
        ("Documents/Quarterly-Report.pdf".to_string(), report),
        ("Projects/main.rs".to_string(), code.into_bytes()),
        ("Pictures/trip-0003.jpg".to_string(), b"keep".to_vec()),
    ];
    for number in 1..=6 {
        files.push((
            format!("Pictures/IMG_{number:04}.jpg"),
            format!("photo {number}").into_bytes(),
        ));
    }
    for (file, contents) in files {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, contents)?;
    }
    std::fs::File::create(home.join("disk.img"))?.set_len(DISK_SIZE)?;
    std::fs::create_dir_all(root.join("config/toge"))?;
    std::fs::write(
        root.join("config/toge/config.toml"),
        format!(
            "[index]\nsize = true\n\n[roots]\nauto_detect = false\ninclude = [\"{}\"]\n",
            home.display()
        ),
    )
}

/// Index of the result with this file name.
fn find(app: &AppWindow, name: &str) -> i32 {
    let results = worker::results(app);
    (0..i32::try_from(results.total()).unwrap())
        .find(|&index| {
            results
                .path(index)
                .is_some_and(|path| path.ends_with(&format!("/{name}")))
        })
        .unwrap_or_else(|| panic!("{name} is not listed"))
}

/// Stops the test's daemon, also when an assertion fails.
struct Daemon;
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = client::quit(&client::socket_path());
    }
}

struct Scene {
    app: AppWindow,
    root: PathBuf,
}

impl Scene {
    fn search(&self, query: &str) {
        self.app.set_query_text(query.into());
        self.app.invoke_submit(query.into());
    }

    fn property(&self, label: &str) -> String {
        let rows = self.app.get_properties_rows();
        let row = rows.iter().find(|row| row.label == label);
        row.unwrap_or_else(|| panic!("no {label} row"))
            .value
            .to_string()
    }

    fn pictures(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.root.join("home/Pictures"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn run(&self, stage: u32) -> bool {
        let app = &self.app;
        let window = app.window();
        let dark = stage >= STAGES;
        // The second pass renames the pictures back.
        let (old, new) = if dark {
            ("holiday-", "IMG_")
        } else {
            ("IMG_", "holiday-")
        };
        match stage % STAGES {
            0 if stage == 2 * STAGES => return false,
            0 => {
                let theme = if dark {
                    preferences::Theme::Dark
                } else {
                    preferences::Theme::Light
                };
                preferences::apply_theme(app, theme);
                app.set_preview_visible(false);
                self.search("report");
                app.invoke_focus_search();
            }
            1 => {
                let luma = offscreen::luma();
                assert!(if dark { luma < 70 } else { luma > 170 }, "{luma}");
                assert_eq!(find(app, "Quarterly-Report.pdf"), 0);
                app.set_selected(0);
                window.dispatch_event(WindowEvent::KeyPressed {
                    text: Key::Alt.into(),
                });
                press(window, Key::Return);
                window.dispatch_event(WindowEvent::KeyReleased {
                    text: Key::Alt.into(),
                });
            }
            2 => {
                assert!(app.get_modal_open());
                assert_eq!(self.property("Name"), "Quarterly-Report.pdf");
                assert_eq!(self.property("Type"), "File · application/pdf");
                assert_eq!(self.property("Size"), "24,500 bytes (23.9 KB)");
                assert!(self.property("Permissions").starts_with("rw"));
                // From the dialog to its Compute SHA-256 button.
                press(window, Key::Tab);
                press(window, Key::Return);
            }
            3 => {
                let output = Command::new("sha256sum")
                    .arg(app.get_properties_path().as_str())
                    .output()
                    .unwrap();
                let expected = String::from_utf8(output.stdout).unwrap();
                assert_eq!(app.get_properties_hash(), expected[..64]);
                // The same button copies the result.
                press(window, Key::Return);
                assert_eq!(offscreen::clipboard(), expected[..64]);
            }
            4 => {
                press(window, Key::Escape);
                assert!(!app.get_modal_open());
                self.search("disk.img");
            }
            5 => {
                app.set_selected(0);
                app.invoke_action("properties".into());
            }
            6 => {
                assert_eq!(app.get_properties_hash(), "");
                press(window, Key::Tab);
                press(window, Key::Return);
                assert!(app.get_properties_hashing());
            }
            7 => {
                let status = app.get_properties_hash_status();
                assert!(status.ends_with('%'), "{status}");
                press(window, Key::Return);
                assert!(!app.get_properties_hashing());
                assert_eq!(app.get_properties_hash_status(), "");
            }
            8 => {
                assert_eq!(app.get_properties_hash(), "", "a cancelled hash arrived");
                press(window, Key::Escape);
                self.search("ext:jpg sort:name-asc");
            }
            9 => {
                app.set_selected(find(app, &format!("{old}0006.jpg")));
                app.set_selection_anchor(find(app, &format!("{old}0001.jpg")));
                // A row inside the highlighted range keeps it.
                click(window, 160.0, 129.0, PointerEventButton::Right);
                assert!(app.get_context_menu_open());
            }
            10 => {
                assert_eq!(
                    app.get_selected() - app.get_selection_anchor(),
                    5,
                    "the right click changed the range"
                );
                click(window, BATCH_ITEM.0, BATCH_ITEM.1, PointerEventButton::Left);
                assert!(app.get_batch_open(), "Batch rename… was not clicked");
            }
            11 => {
                assert_eq!(app.get_batch_entries().row_count(), 6);
                assert!(!app.get_batch_ready());
                type_text(window, old);
                press(window, Key::Tab);
                type_text(window, "trip-");
                assert_eq!(app.get_batch_find(), old);
                assert_eq!(app.get_batch_replace(), "trip-");
            }
            12 => {
                // trip-0003.jpg already exists, so nothing may be renamed.
                let entry = app.get_batch_entries().row_data(2).unwrap();
                assert_eq!(entry.after, "trip-0003.jpg");
                assert!(entry.problem.contains("already exists"));
                assert!(!app.get_batch_ready());
                press(window, Key::Return);
                assert!(!app.get_batch_working());
                for _ in 0.."trip-".len() {
                    press(window, Key::Backspace);
                }
                type_text(window, new);
            }
            13 => {
                assert_eq!(app.get_batch_summary(), "6 of 6 items will be renamed");
                assert!(app.get_batch_ready());
                press(window, Key::Return);
            }
            14 => {
                assert!(!app.get_modal_open(), "{}", app.get_batch_error());
                let names = self.pictures();
                assert_eq!(names.len(), 7);
                assert_eq!(names.iter().filter(|n| n.starts_with(new)).count(), 6);
                assert_eq!(app.get_selected(), find(app, &format!("{new}0001.jpg")));
                self.search(r"regex:(hol|img).*\d{2}\.");
            }
            15 => {
                assert_eq!(worker::results(app).total(), 6);
                let spans = app.invoke_match_spans(
                    app.get_query_text(),
                    "IMG_0001.jpg".into(),
                    "/x".into(),
                    false,
                );
                assert_eq!(spans.row_data(0).unwrap().text, "IMG_0001.");
                app.set_preview_visible(true);
                self.search("content:todo");
            }
            16 => {
                assert_eq!(find(app, "main.rs"), 0);
                assert_eq!(
                    app.get_preview_match_line(),
                    i32::try_from(TODO_LINE).unwrap()
                );
                // The match lands a third of the way down the pane.
                let top = f32::from(u16::try_from(TODO_LINE - 1).unwrap()) * 22.0
                    - app.get_preview_text_height() / 3.0;
                let scrolled = -app.get_preview_text_scroll_y();
                assert!((scrolled - top).abs() < 2.0, "{scrolled} instead of {top}");
            }
            _ => unreachable!(),
        }
        true
    }
}

fn encode(frames: &Path, output: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-framerate", "10", "-i"])
        .arg(frames.join("frame-%04d.png"))
        .args(["-c:v", "libvpx-vp9", "-crf", "30", "-b:v", "0"])
        .args(["-pix_fmt", "yuv420p"])
        .arg(output)
        .status()?;
    if !status.success() {
        return Err("ffmpeg could not encode the recording".into());
    }
    println!("Recording: {}", output.display());
    Ok(())
}

/// Encodes the frames at the end, also when an assertion fails.
struct Recording {
    frames: PathBuf,
    output: PathBuf,
}
impl Drop for Recording {
    fn drop(&mut self) {
        if let Err(error) = encode(&self.frames, &self.output) {
            eprintln!("{error}");
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::path::absolute(std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/properties-and-batch-visual.webm"),
        PathBuf::from,
    ))?;
    let programs = std::env::current_exe()?
        .parent()
        .and_then(Path::parent)
        .ok_or("no build directory")?
        .to_path_buf();
    if !programs.join("toged").is_file() {
        return Err("Run `cargo build -p toged` first".into());
    }
    let temp = tempfile::Builder::new().prefix("toge-visual-").tempdir()?;
    let root = temp.path().to_path_buf();
    fixture(&root)?;
    let frames = root.join("frames");
    std::fs::create_dir(&frames)?;
    let path = std::env::join_paths([programs, "/usr/bin".into(), "/bin".into()])?;
    // SAFETY: single-threaded setup before spawning background worker threads.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("TOGE_SOCKET", root.join("toged.sock"));
        // Keep the test away from the real desktop.
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
        for name in ["WAYLAND_DISPLAY", "DISPLAY"] {
            std::env::remove_var(name);
        }
    }
    let _recording = Recording {
        frames: frames.clone(),
        output,
    };
    offscreen::install(frames)?;
    let _daemon = Daemon;
    client::ensure_daemon_running(&client::socket_path())?;
    let scene = Scene {
        app: windows::open()?,
        root,
    };
    offscreen::activate(0, WIDTH, HEIGHT);
    let timer = slint::Timer::default();
    let stage = Rc::new(Cell::new(0));
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    timer.start(slint::TimerMode::Repeated, STAGE, move || {
        let current = stage.replace(stage.get() + 1);
        println!("stage {current}: {}", scene.app.get_status());
        if !scene.run(current) {
            done.set(true);
            let _ = slint::quit_event_loop();
        }
    });
    let result = slint::run_event_loop_until_quit();
    windows::shutdown();
    result?;
    assert!(finished.get());
    println!("PASS: Properties with SHA-256, batch rename, regex highlights and content match");
    Ok(())
}
