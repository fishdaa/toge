//! Offscreen Slint verification of folder, archive, image, video and PDF previews,
//! and of instant switching back to cached files, in the Light and Dark themes.
//!
//! Needs `python3` and `ffmpeg`; the PDF steps also need Poppler. Frames go to a
//! temporary directory and are encoded to the path given as the first argument
//! (default `visual-test-artifacts/preview-enhanced-visual.webm`).
slint::include_modules!();
#[allow(dead_code, unused_imports)]
#[path = "../src/filters.rs"]
mod filters;
#[allow(dead_code, unused_imports)]
#[path = "../src/preview.rs"]
mod preview;

use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, Model, ModelRc, StandardListViewItem, VecModel};
use std::cell::Cell;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};

const WIDTH: u32 = 1000;
const HEIGHT: u32 = 580;
const FRAME: Duration = Duration::from_millis(100);
/// Uncached previews wait this long before loading; cached ones must beat it.
const SETTLE: Duration = Duration::from_millis(75);

mod offscreen {
    use super::{FRAME, HEIGHT, WIDTH};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{EventLoopProxy, Platform, PlatformError, WindowAdapter};
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    };
    use std::time::{Duration, Instant};

    type Task = Box<dyn FnOnce() + Send>;

    struct Proxy {
        send: mpsc::Sender<Task>,
        quit: Arc<AtomicBool>,
    }

    impl EventLoopProxy for Proxy {
        fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
            self.quit.store(true, Ordering::Release);
            Ok(())
        }
        fn invoke_from_event_loop(&self, event: Task) -> Result<(), slint::EventLoopError> {
            self.send
                .send(event)
                .map_err(|_| slint::EventLoopError::EventLoopTerminated)
        }
    }

    struct Headless {
        window: Rc<MinimalSoftwareWindow>,
        receive: mpsc::Receiver<Task>,
        send: mpsc::Sender<Task>,
        quit: Arc<AtomicBool>,
        output: PathBuf,
    }

    impl Platform for Headless {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(self.window.clone())
        }

        fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
            Some(Box::new(Proxy {
                send: self.send.clone(),
                quit: self.quit.clone(),
            }))
        }

        fn run_event_loop(&self) -> Result<(), PlatformError> {
            let mut pixels = vec![slint::Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
            let mut next = Instant::now();
            let mut index = 0;
            while !self.quit.load(Ordering::Acquire) {
                while let Ok(task) = self.receive.try_recv() {
                    task();
                }
                slint::platform::update_timers_and_animations();
                if Instant::now() >= next {
                    self.window.request_redraw();
                    self.window.draw_if_needed(|renderer| {
                        renderer.render(&mut pixels, WIDTH as usize);
                    });
                    let mut bytes = format!("P6\n{WIDTH} {HEIGHT}\n255\n").into_bytes();
                    bytes.extend(pixels.iter().flat_map(|pixel| [pixel.r, pixel.g, pixel.b]));
                    std::fs::write(self.output.join(format!("frame-{index:05}.ppm")), bytes)
                        .map_err(|error| PlatformError::Other(error.to_string()))?;
                    index += 1;
                    next += FRAME;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(())
        }
    }

    pub fn install(output: PathBuf) -> Result<(), PlatformError> {
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        window.set_size(slint::PhysicalSize::new(WIDTH, HEIGHT));
        let (send, receive) = mpsc::channel();
        slint::platform::set_platform(Box::new(Headless {
            window,
            receive,
            send,
            quit: Arc::new(AtomicBool::new(false)),
            output,
        }))
        .map_err(|error| PlatformError::Other(error.to_string()))
    }
}

const ROWS: [&str; 6] = [
    "Projects",
    "release.zip",
    "source.tar.gz",
    "landscape.png",
    "clip.mp4",
    "report.pdf",
];
const FOLDER: i32 = 0;
const ZIP: i32 = 1;
const TARBALL: i32 = 2;
const IMAGE: i32 = 3;
const VIDEO: i32 = 4;
const PDF: i32 = 5;

const ARCHIVES: &str = r"
import io, sys, tarfile, zipfile
folder = sys.argv[1]
files = [('README.md', 4200), ('bin/toge', 2400000), ('share/icons/toge.svg', 9100)]
with zipfile.ZipFile(folder + '/release.zip', 'w', zipfile.ZIP_DEFLATED) as archive:
    archive.writestr('bin/', b'')
    for name, size in files: archive.writestr(name, b'x' * size)
with tarfile.open(folder + '/source.tar.gz', 'w:gz') as archive:
    for index in range(260):
        info = tarfile.TarInfo(f'src/module_{index:03}.rs'); info.size = 900 + index
        archive.addfile(info, io.BytesIO(b'x' * info.size))
";

/// A PDF whose second page is taller than the first, so page positions move as it loads.
fn write_pdf(path: &Path) -> std::io::Result<()> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        "<< /Type /Pages /Kids [3 0 R 5 0 R 7 0 R] /Count 3 >>".to_owned(),
    ];
    for (page, (height, color)) in [(280, "0.8 0.9 1"), (420, "1 0.9 0.8"), (280, "0.8 1 0.8")]
        .into_iter()
        .enumerate()
    {
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 {height}] /Contents {} 0 R \
             /Resources << /Font << /F << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>",
            page * 2 + 4
        ));
        let stream = format!(
            "{color} rg 0 0 200 {height} re f 0 g BT /F 24 Tf 40 {} Td (Page {}) Tj ET\n",
            height - 50,
            page + 1
        );
        objects.push(format!(
            "<< /Length {} >>\nstream\n{stream}endstream",
            stream.len()
        ));
    }
    let mut pdf = "%PDF-1.4\n".to_owned();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        let _ = write!(pdf, "{} 0 obj\n{object}\nendobj\n", index + 1);
    }
    let xref = pdf.len();
    let size = objects.len() + 1;
    let _ = write!(pdf, "xref\n0 {size}\n0000000000 65535 f \n");
    for offset in offsets {
        let _ = writeln!(pdf, "{offset:010} 00000 n ");
    }
    let _ = write!(
        pdf,
        "trailer\n<< /Size {size} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
    );
    std::fs::write(path, pdf)
}

fn write_fixtures(folder: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let projects = folder.join("Projects");
    for name in ["assets", "notes"] {
        std::fs::create_dir_all(projects.join(name))?;
    }
    for (name, size) in [
        ("budget.csv", 2_300),
        ("plan.md", 740),
        ("demo.mov", 5_400_000),
    ] {
        std::fs::write(projects.join(name), vec![b'x'; size])?;
    }
    #[allow(clippy::cast_possible_truncation, reason = "values stay below 256")]
    image::RgbImage::from_fn(1920, 1080, |x, y| {
        let hills = 620.0 + 90.0 * (f64::from(x) / 190.0).sin();
        if f64::from(y) > hills {
            image::Rgb([40, (150 - y / 12) as u8, 70])
        } else {
            image::Rgb([(90 + y / 6) as u8, (150 + y / 10) as u8, 235])
        }
    })
    .save(folder.join("landscape.png"))?;
    write_pdf(&folder.join("report.pdf"))?;
    let archives = Command::new("python3")
        .args(["-I", "-c", ARCHIVES])
        .arg(folder)
        .status()?;
    let video = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
        .args(["testsrc2=s=1280x720:r=12:d=8", "-pix_fmt", "yuv420p"])
        .arg(folder.join("clip.mp4"))
        .status()?;
    assert!(archives.success() && video.success(), "fixtures");
    Ok(())
}

fn row(name: &str, folder: &str) -> ModelRc<StandardListViewItem> {
    ModelRc::new(VecModel::from(
        [name, folder, "", ""]
            .map(StandardListViewItem::from)
            .to_vec(),
    ))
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

fn select(ui: &AppWindow, index: i32) {
    #[allow(clippy::cast_precision_loss)]
    click(ui, 100.0, 97.0 + index as f32 * 28.0);
    assert_eq!(ui.get_selected(), index);
}

fn press(ui: &AppWindow, key: Key) {
    for event in [
        WindowEvent::KeyPressed { text: key.into() },
        WindowEvent::KeyReleased { text: key.into() },
    ] {
        ui.window().dispatch_event(event);
    }
}

fn shown(ui: &AppWindow) -> bool {
    ui.get_preview_ready() || ui.get_preview_listing_ready()
}

fn assert_shown(ui: &AppWindow, index: i32) {
    let details = ui.get_preview_details();
    println!("  {}: {details}", ROWS[usize::try_from(index).unwrap()]);
    let entries = ui.get_preview_entries();
    let expected = match index {
        FOLDER => {
            assert_eq!(entries.row_count(), 5);
            "5 items · 2 folders · 3 files"
        }
        ZIP => {
            assert_eq!(entries.row_count(), 4);
            "4 entries"
        }
        TARBALL => {
            assert_eq!(entries.row_count(), 200);
            "200+ entries"
        }
        IMAGE => "1920 × 1080 · PNG · ",
        VIDEO => "1280 × 720 · 0:08 · MP4 · ",
        _ => "",
    };
    assert!(details.starts_with(expected), "{details}");
    assert_eq!(
        ui.get_preview_listing_ready(),
        matches!(index, FOLDER | ZIP | TARBALL)
    );
    assert_eq!(ui.get_preview_ready(), index >= IMAGE);
}

fn encode(frames: &Path, output: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let status = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-framerate", "10", "-i"])
        .arg(frames.join("frame-%05d.ppm"))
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let output = std::env::args().nth(1).map_or_else(
        || PathBuf::from("visual-test-artifacts/preview-enhanced-visual.webm"),
        PathBuf::from,
    );
    let temp = tempfile::tempdir()?;
    let (folder, frames) = (temp.path().join("files"), temp.path().join("frames"));
    std::fs::create_dir(&folder)?;
    std::fs::create_dir(&frames)?;
    write_fixtures(&folder)?;
    offscreen::install(frames.clone())?;

    let ui = AppWindow::new()?;
    ui.set_busy(false);
    ui.set_index_status("Synthetic local fixtures".into());
    ui.set_rows(ModelRc::new(VecModel::from(
        ROWS.map(|name| row(name, &folder.to_string_lossy()))
            .to_vec(),
    )));
    ui.on_shortcut_action(|key, _, _, _, _| {
        for (name, code) in [("down", Key::DownArrow), ("up", Key::UpArrow)] {
            if key == slint::SharedString::from(code) {
                return name.into();
            }
        }
        "".into()
    });
    preview::connect(&ui);
    ui.global::<Theme>().invoke_set_mode(1);
    ui.show()?;

    // Time from a selection until its preview is shown.
    let selected_at = Rc::new(Cell::new(None::<(Instant, slint::SharedString)>));
    let latency = Rc::new(Cell::new(None::<Duration>));
    let poll = slint::Timer::default();
    let (weak, start, result) = (ui.as_weak(), selected_at.clone(), latency.clone());
    poll.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(1),
        move || {
            let ui = weak.upgrade().unwrap();
            if let Some((started, previous)) = start.take() {
                // The previous file stays up until its replacement is requested.
                if shown(&ui) && ui.get_preview_details() != previous {
                    result.set(Some(started.elapsed()));
                } else {
                    start.set(Some((started, previous)));
                }
            }
        },
    );

    let weak = ui.as_weak();
    let step = Cell::new(0);
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(900),
        move || {
            let ui = weak.upgrade().unwrap();
            let stage = step.get();
            step.set(stage + 1);
            let go = |index| {
                latency.set(None);
                selected_at.set(Some((Instant::now(), ui.get_preview_details())));
                select(&ui, index);
            };
            let arrow = |key, index| {
                latency.set(None);
                selected_at.set(Some((Instant::now(), ui.get_preview_details())));
                press(&ui, key);
                assert_eq!(ui.get_selected(), index);
            };
            let check = |index, cached: bool| {
                assert_shown(&ui, index);
                let latency = latency.get().expect("preview shown");
                let label = if cached { "cached" } else { "first load" };
                println!("    {label}: {:.1} ms", latency.as_secs_f64() * 1000.0);
                assert_eq!(
                    latency < SETTLE,
                    cached,
                    "only cached previews skip the wait"
                );
            };
            let page = |ui: &AppWindow, number| {
                assert_eq!(ui.get_preview_pdf_page(), number);
                assert_eq!(ui.get_preview_pdf_rendered_page(), number);
                assert_eq!(ui.get_preview_pdf_pages(), 3);
            };
            #[allow(clippy::cast_precision_loss)]
            let next_button = (WIDTH as f32 - 26.0, 124.0);
            let previous_button = (next_button.0 - 32.0, next_button.1);
            #[allow(clippy::match_same_arms, reason = "stages read in order")]
            match stage {
                0 => println!("Light"),
                1 => go(FOLDER),
                2 => {
                    check(FOLDER, false);
                    go(ZIP);
                }
                3 => {
                    check(ZIP, false);
                    go(TARBALL);
                }
                4 => {
                    check(TARBALL, false);
                    ui.window().dispatch_event(WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(850.0, 330.0),
                        delta_x: 0.0,
                        delta_y: -400.0,
                    });
                }
                5 => go(IMAGE),
                6 => {
                    check(IMAGE, false);
                    arrow(Key::UpArrow, TARBALL);
                }
                7 => {
                    check(TARBALL, true);
                    arrow(Key::DownArrow, IMAGE);
                }
                8 => {
                    check(IMAGE, true);
                    go(VIDEO);
                }
                11 => {
                    check(VIDEO, false);
                    go(PDF);
                }
                13 => {
                    check(PDF, false);
                    page(&ui, 1);
                    click(&ui, previous_button.0, previous_button.1);
                    page(&ui, 1);
                    click(&ui, next_button.0, next_button.1);
                }
                15 => {
                    page(&ui, 2);
                    click(&ui, next_button.0, next_button.1);
                }
                17 => {
                    page(&ui, 3);
                    click(&ui, previous_button.0, previous_button.1);
                }
                19 => {
                    page(&ui, 2);
                    println!("Dark");
                    ui.global::<Theme>().invoke_set_mode(2);
                    assert!(ui.get_preview_dark());
                }
                20 => go(FOLDER),
                21 => {
                    check(FOLDER, true);
                    arrow(Key::DownArrow, ZIP);
                }
                22 => {
                    check(ZIP, true);
                    arrow(Key::DownArrow, TARBALL);
                }
                23 => {
                    check(TARBALL, true);
                    arrow(Key::DownArrow, IMAGE);
                }
                24 => {
                    check(IMAGE, true);
                    go(PDF);
                }
                25 => {
                    check(PDF, true);
                    page(&ui, 1);
                }
                27 => {
                    println!(
                        "PASS: folder, archives, image, video, PDF buttons and cached switching"
                    );
                    done.set(true);
                    slint::quit_event_loop().unwrap();
                }
                _ => {}
            }
        },
    );
    slint::run_event_loop_until_quit()?;
    assert!(finished.get());
    encode(&frames, &output)
}
