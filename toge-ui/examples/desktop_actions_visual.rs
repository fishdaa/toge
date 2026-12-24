//! Offscreen Slint visual verification for desktop actions and diagnostics, in
//! Light and Dark themes, against a real `toged`:
//! 1. `AppWindow` context menu with the new file actions
//! 2. Open in terminal, Open with… (without a portal) and Exclude folder
//! 3. Export results popover, and the file it writes
//! 4. Options -> General -> Hide window after opening a result, and its effect
//! 5. Options -> Diagnostics, Refresh and Copy report
//!
//! Programs are stubs in a temporary folder, and the session bus, display and
//! clipboard of the desktop are not used. Build `toged` first:
//!
//! ```sh
//! cargo build -p toged
//! cargo run -p toge-ui --example desktop_actions_visual -- <frames directory>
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
use std::rc::Rc;
use std::time::Duration;

const WIDTH: u32 = 900;
const HEIGHT: u32 = 580;
const FRAME: Duration = Duration::from_millis(100);
const STAGE: Duration = Duration::from_millis(1300);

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
            while !self.quit.load(Ordering::Acquire) {
                while let Ok(task) = self.receive.try_recv() {
                    task();
                }
                slint::platform::update_timers_and_animations();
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

fn click_with(window: &slint::Window, x: f32, y: f32, button: PointerEventButton) {
    let position = LogicalPosition::new(x, y);
    window.dispatch_event(WindowEvent::PointerMoved { position });
    window.dispatch_event(WindowEvent::PointerPressed { position, button });
    window.dispatch_event(WindowEvent::PointerReleased { position, button });
}

fn click(window: &slint::Window, x: f32, y: f32) {
    click_with(window, x, y, PointerEventButton::Left);
}

fn press(window: &slint::Window, key: Key) {
    let text: slint::SharedString = key.into();
    window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window.dispatch_event(WindowEvent::KeyReleased { text });
}

/// Install a program that appends its name and arguments to `log`.
fn stub(bin: &Path, name: &str, log: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = bin.join(name);
    let script = format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n", log.display());
    std::fs::write(&path, script)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
}

/// A home folder with a few files, and settings that index it.
fn fixture(root: &Path) -> std::io::Result<()> {
    let home = root.join("home");
    for (file, size) in [
        ("Documents/Quarterly-Report.pdf", 24_500),
        ("Documents/Budget, final.ods", 9_120),
        ("Projects/toge/README.md", 1_890),
        ("Projects/toge/main.rs", 3_020),
        ("Projects/build-output/app.bin", 84_012),
        ("Projects/build-output/app.map", 33_000),
    ] {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap())?;
        std::fs::write(path, vec![b'x'; size])?;
    }
    std::fs::create_dir_all(home.join("Downloads"))?;
    std::fs::create_dir_all(root.join("config/toge"))?;
    std::fs::create_dir_all(root.join("bin"))?;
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

fn exports(downloads: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(downloads)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    files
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
    options: OptionsWindow,
    root: PathBuf,
}

impl Scene {
    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("log")).unwrap_or_default()
    }

    fn set_theme(&self, theme: preferences::Theme) {
        self.options.set_theme_index(theme.index());
        self.options.invoke_theme_changed(theme.index());
    }

    /// Select a result and open its context menu with the mouse.
    fn right_click_first_row(&self) {
        click_with(self.app.window(), 160.0, 97.0, PointerEventButton::Right);
        assert!(self.app.get_context_menu_open());
    }

    fn run(&self, stage: u32) -> bool {
        let app = &self.app;
        let options = &self.options;
        let downloads = self.root.join("home/Downloads");
        match stage {
            0 => {
                offscreen::activate(0, WIDTH, HEIGHT);
                self.set_theme(preferences::Theme::Light);
                assert!(!app.get_busy(), "status: {}", app.get_status());
                app.set_preview_visible(false);
            }
            1 | 9 => self.right_click_first_row(),
            2 => {
                assert!(offscreen::luma() > 170, "light: {}", offscreen::luma());
                press(app.window(), Key::Escape);
                assert!(!app.get_context_menu_open());
                app.set_selected(find(app, "Quarterly-Report.pdf"));
                app.invoke_action("terminal".into());
            }
            3 => {
                let folder = self.root.join("home/Documents");
                assert_eq!(
                    app.get_notice(),
                    format!("Opened a terminal in {}", folder.display())
                );
                let expected = format!("kitty --directory {}\n", folder.display());
                assert!(self.log().contains(&expected), "{}", self.log());
                app.invoke_action("open-with".into());
            }
            4 => {
                assert!(
                    app.get_notice().contains("no app chooser"),
                    "{}",
                    app.get_notice()
                );
                assert!(self.log().contains("xdg-open "));
                // The Export button on the rail.
                click(app.window(), 18.0, 490.0);
                assert!(app.get_export_open());
            }
            5 => {
                // CSV, the leftmost of the popover's three buttons.
                click(app.window(), 103.0, 541.0);
                assert!(!app.get_export_open());
            }
            6 => {
                let files = exports(&downloads);
                assert_eq!(files.len(), 1, "{}", app.get_notice());
                assert!(app.get_notice().ends_with(&files[0].display().to_string()));
                let text = std::fs::read_to_string(&files[0]).unwrap();
                assert!(text.starts_with("Path,Name,Type,Size,Modified\r\n"));
                assert!(text.contains("\"Budget, final.ods\",file,9120,"), "{text}");
                app.set_selected(find(app, "app.bin"));
                app.invoke_action("exclude".into());
            }
            7 => {
                let folder = self.root.join("home/Projects/build-output");
                assert!(app.get_notice().contains(&*folder.to_string_lossy()));
                let config = settings::load_config(&settings::config_path()).unwrap();
                assert_eq!(config.exclude_folders, [folder.to_string_lossy()]);
            }
            8 => {
                assert!(
                    app.get_notice().contains("undo in Options"),
                    "{}",
                    app.get_notice()
                );
                self.set_theme(preferences::Theme::Dark);
            }
            10 => {
                assert!(offscreen::luma() < 70, "dark: {}", offscreen::luma());
                press(app.window(), Key::Escape);
                click(app.window(), 18.0, 490.0);
            }
            11 => {
                press(app.window(), Key::Escape);
                assert!(!app.get_export_open());
                // Opening a result leaves the window alone by default.
                app.set_selected(find(app, "README.md"));
                app.invoke_action("open".into());
            }
            12 => {
                assert_eq!(app.get_status(), "Opened");
                assert!(app.window().is_visible());
                options.show().unwrap();
                offscreen::activate(1, 760, 580);
                self.set_theme(preferences::Theme::Light);
                options.set_active_tab(0);
                assert!(!options.get_hide_on_open());
            }
            13 => {
                // The checkbox under "Search window".
                click(options.window(), 205.0, 252.0);
                assert!(options.get_hide_on_open());
                assert!(preferences::load(&preferences::path()).hide_on_open);
            }
            14 => self.set_theme(preferences::Theme::Dark),
            17 => {
                self.set_theme(preferences::Theme::Dark);
                // Down to the shortcuts section.
                options
                    .window()
                    .dispatch_event(WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(450.0, 400.0),
                        delta_x: 0.0,
                        delta_y: -600.0,
                    });
            }
            15 => {
                self.set_theme(preferences::Theme::Light);
                // The Diagnostics tab.
                click(options.window(), 80.0, 181.0);
                assert_eq!(options.get_active_tab(), 4);
            }
            16 => {
                assert_eq!(options.get_diagnostics().row_count(), 4);
                let report = options.get_diagnostics_report();
                assert!(report.contains("Connection: connected (pid "), "{report}");
                assert!(report.contains("Backend: inotify (healthy)"), "{report}");
                click(options.window(), 685.0, 52.0);
                assert_eq!(offscreen::clipboard(), report.as_str());
            }
            18 => {
                // Back to the search window: opening now dismisses it.
                offscreen::activate(0, WIDTH, HEIGHT);
                app.invoke_action("open".into());
            }
            19 => {
                assert!(!app.window().is_visible());
                windows::handle(&instance::Request::Toggle);
                assert!(app.window().is_visible());
            }
            _ => return false,
        }
        true
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/desktop-actions-frames"),
        PathBuf::from,
    );
    std::fs::create_dir_all(&output)?;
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
    for name in ["kitty", "xdg-open"] {
        stub(&root.join("bin"), name, &root.join("log"))?;
    }
    let path =
        std::env::join_paths([root.join("bin"), programs, "/usr/bin".into(), "/bin".into()])?;
    // SAFETY: single-threaded setup before spawning background worker threads.
    unsafe {
        std::env::set_var("PATH", path);
        std::env::set_var("HOME", root.join("home"));
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        std::env::set_var("XDG_STATE_HOME", root.join("state"));
        std::env::set_var("XDG_DOWNLOAD_DIR", root.join("home/Downloads"));
        std::env::set_var("TOGE_SOCKET", root.join("toged.sock"));
        // Keep the test away from the real desktop.
        std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent");
        for name in ["TERMINAL", "WAYLAND_DISPLAY", "DISPLAY"] {
            std::env::remove_var(name);
        }
    }
    offscreen::install(output)?;
    // As with a tray icon: a dismissed window is hidden, not closed.
    tray::set_background(true);
    let _daemon = Daemon;
    client::ensure_daemon_running(&client::socket_path())?;
    let scene = Scene {
        app: windows::open()?,
        options: windows::create_options_window()?,
        root,
    };
    let timer = slint::Timer::default();
    let stage = Rc::new(Cell::new(0));
    timer.start(slint::TimerMode::Repeated, STAGE, move || {
        let current = stage.replace(stage.get() + 1);
        println!("stage {current}: {}", scene.app.get_notice());
        if !scene.run(current) {
            let _ = slint::quit_event_loop();
        }
    });
    let result = slint::run_event_loop_until_quit();
    windows::shutdown();
    result?;
    Ok(())
}
