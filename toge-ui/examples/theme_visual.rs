//! Offscreen Slint visual verification for the System / Light / Dark theme setting:
//! 1. `OptionsWindow` -> General tab in Light theme (`Appearance` -> `Theme` `ComboBox`)
//! 2. Switching to Dark theme updates `OptionsWindow` live and persists `theme = "dark"`
//! 3. `AppWindow` in Light theme with query, results, watcher banner, and code preview
//! 4. Switching to Dark theme updates `AppWindow` and re-renders the code preview in dark mode
//! 5. Switching back to System persists `theme = "system"`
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

use slint::{ComponentHandle, Model};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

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
        static LAST_LUMA: Cell<f64> = const { Cell::new(0.0) };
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
                    next += Duration::from_millis(500);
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

fn write_sample_rust_file(dir: &Path) -> PathBuf {
    let file = dir.join("theme_demo.rs");
    std::fs::write(
        &file,
        "//! Sample Rust file for light/dark preview verification.\n\
         pub enum Theme {\n\
             System,\n\
             Light,\n\
             Dark,\n\
         }\n\
         \n\
         pub fn describe(theme: Theme) -> &'static str {\n\
             match theme {\n\
                 Theme::System => \"Follows desktop color scheme\",\n\
                 Theme::Light => \"Always light\",\n\
                 Theme::Dark => \"Always dark\",\n\
             }\n\
         }\n",
    )
    .expect("write sample rust file");
    file
}

fn make_rows(dir: &Path) -> slint::ModelRc<slint::ModelRc<slint::StandardListViewItem>> {
    let dir_str = dir.to_string_lossy().to_string();
    let entries = [
        ("theme_demo.rs", dir_str.as_str(), "342 B", "Today 10:15"),
        ("preferences.rs", dir_str.as_str(), "15.4 KB", "Today 10:12"),
        ("main.slint", dir_str.as_str(), "72.1 KB", "Today 10:10"),
    ];
    let rows: Vec<slint::ModelRc<slint::StandardListViewItem>> = entries
        .into_iter()
        .map(|(name, parent, size, modified)| {
            let cells = vec![
                slint::StandardListViewItem::from(name),
                slint::StandardListViewItem::from(parent),
                slint::StandardListViewItem::from(size),
                slint::StandardListViewItem::from(modified),
            ];
            slint::ModelRc::from(Rc::new(slint::VecModel::from(cells)))
        })
        .collect();
    slint::ModelRc::from(Rc::new(slint::VecModel::from(rows)))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out_dir = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/theme-frames"),
        PathBuf::from,
    );
    let temp = tempfile::tempdir()?;
    let xdg = temp.path().join("config");
    std::fs::create_dir_all(&xdg)?;
    // SAFETY: single-threaded setup before spawning background worker threads.
    unsafe {
        std::env::set_var("XDG_CONFIG_HOME", &xdg);
        std::env::set_var("XDG_STATE_HOME", xdg.join("state"));
    }

    let sample = write_sample_rust_file(temp.path());
    offscreen::init(out_dir)?;

    let options = windows::create_options_window()?;
    options.set_active_tab(0);
    options.set_live_updates_status("Live updates active (fanotify)".into());
    options.set_live_updates_headroom_note("".into());
    options.set_live_updates_active(true);
    options.set_live_updates_degraded(false);
    options.set_live_updates_can_upgrade(false);
    options.show()?;

    let app = AppWindow::new()?;
    app.set_rows(make_rows(temp.path()));
    app.set_query_text("theme".into());
    app.set_busy(false);
    app.set_status("3 items".into());
    app.set_result_summary("3 items (87.8 KB)".into());
    app.set_index_status("128,420 items indexed · fanotify".into());
    app.set_index_health(IndexHealth::Ready);
    app.set_watcher_degraded(true);
    app.set_watcher_banner_text(
        "Live file updates are off — newly changed files won’t appear until reindexed.".into(),
    );
    app.set_preview_visible(true);
    preview::connect(&app);
    app.show()?;
    app.invoke_select_row(0);

    let initial_system_dark = options.global::<Theme>().get_is_dark();
    let options_weak = options.as_weak();
    let app_weak = app.as_weak();
    let step = Rc::new(Cell::new(0u32));
    let light_options_luma = Rc::new(Cell::new(0.0f64));
    let light_app_luma = Rc::new(Cell::new(0.0f64));
    let light_token_color = Rc::new(Cell::new(slint::Color::default()));
    let timer = slint::Timer::default();
    let sample_dir = sample.parent().unwrap().to_path_buf();
    let _keep_temp = temp;

    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(750),
        move || {
            let Some(options) = options_weak.upgrade() else {
                return;
            };
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let stage = step.get();
            step.set(stage + 1);
            match stage {
                0 => {
                    // Stage 0: OptionsWindow in Light theme.
                    offscreen::set_active(0, WIDTH, HEIGHT);
                    options.set_theme_index(preferences::Theme::Light.index());
                    options.invoke_theme_changed(preferences::Theme::Light.index());
                    preferences::apply_theme(&app, preferences::Theme::Light);
                    assert!(!options.global::<Theme>().get_is_dark());
                    assert_eq!(
                        preferences::UiState::load(&preferences::path())
                            .unwrap()
                            .theme,
                        preferences::Theme::Light
                    );
                }
                1 => {
                    light_options_luma.set(offscreen::last_luma());
                    // Stage 1: Switch OptionsWindow to Dark theme.
                    options.set_theme_index(preferences::Theme::Dark.index());
                    options.invoke_theme_changed(preferences::Theme::Dark.index());
                    preferences::apply_theme(&app, preferences::Theme::Dark);
                    assert!(options.global::<Theme>().get_is_dark());
                    assert_eq!(
                        preferences::UiState::load(&preferences::path())
                            .unwrap()
                            .theme,
                        preferences::Theme::Dark
                    );
                }
                2 => {
                    let dark_luma = offscreen::last_luma();
                    assert!(
                        light_options_luma.get() > dark_luma + 80.0,
                        "expected Light OptionsWindow ({:.1}) to be much brighter than Dark ({:.1})",
                        light_options_luma.get(),
                        dark_luma
                    );
                    // Stage 2: AppWindow in Light theme (with code preview + banner).
                    offscreen::set_active(1, WIDTH, HEIGHT);
                    options.set_theme_index(preferences::Theme::Light.index());
                    options.invoke_theme_changed(preferences::Theme::Light.index());
                    preferences::apply_theme(&app, preferences::Theme::Light);
                    assert!(!app.get_preview_dark());
                    let _ = &sample_dir;
                }
                3 | 5 => {
                    // Wait one extra tick so async syntax-highlighted preview finishes.
                }
                4 => {
                    assert!(app.get_preview_text_ready(), "Light code preview should be ready");
                    let light_line = app.get_preview_text().row_data(1).expect("line 2");
                    let light_tok = light_line.tokens.row_data(0).expect("token 0");
                    light_token_color.set(light_tok.color);
                    // Enable Wrap explicitly and verify theme switching preserves it.
                    app.set_preview_wrap(true);
                    light_app_luma.set(offscreen::last_luma());
                    // Stage 4: Switch AppWindow to Dark theme -> triggers preview-dark re-render.
                    options.set_theme_index(preferences::Theme::Dark.index());
                    options.invoke_theme_changed(preferences::Theme::Dark.index());
                    preferences::apply_theme(&app, preferences::Theme::Dark);
                    assert!(app.get_preview_dark());
                }
                6 => {
                    let dark_app_luma = offscreen::last_luma();
                    assert!(
                        light_app_luma.get() > dark_app_luma + 80.0,
                        "expected Light AppWindow ({:.1}) to be much brighter than Dark ({:.1})",
                        light_app_luma.get(),
                        dark_app_luma
                    );
                    assert!(app.get_preview_text_ready(), "Dark code preview should be ready");
                    assert!(app.get_preview_wrap(), "theme switch should preserve Wrap");
                    let dark_line = app.get_preview_text().row_data(1).expect("line 2");
                    let dark_tok = dark_line.tokens.row_data(0).expect("token 0");
                    assert_ne!(
                        light_token_color.get(),
                        dark_tok.color,
                        "syntax-highlighted preview token color should change between Light and Dark"
                    );
                    // Stage 6: Switch back to System and verify persistence + effective palette.
                    offscreen::set_active(0, WIDTH, HEIGHT);
                    options.set_theme_index(preferences::Theme::System.index());
                    options.invoke_theme_changed(preferences::Theme::System.index());
                    preferences::apply_theme(&app, preferences::Theme::System);
                    assert_eq!(
                        options.global::<Theme>().get_is_dark(),
                        initial_system_dark,
                        "returning to System should restore initial desktop palette"
                    );
                    assert_eq!(
                        preferences::UiState::load(&preferences::path())
                            .unwrap()
                            .theme,
                        preferences::Theme::System
                    );
                }
                _ => {
                    let _ = slint::quit_event_loop();
                }
            }
        },
    );

    slint::run_event_loop()?;
    Ok(())
}
