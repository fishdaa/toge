//! Bounded previews using installed system tools. Work stays off the UI thread;
//! one worker per window keeps only the newest selection.
use slint::{ComponentHandle, Rgba8Pixel, SharedPixelBuffer};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

#[path = "preview/cache.rs"]
mod cache;
#[path = "preview/listing.rs"]
mod listing;
#[path = "preview/raster.rs"]
mod raster;
#[path = "preview/spreadsheet.rs"]
mod spreadsheet;
#[path = "preview/text.rs"]
pub mod text;
#[path = "preview/tools.rs"]
mod tools;
pub use cache::Stamp;
use cache::{Key, PreviewCache};
use std::time::{Duration, Instant};
pub use tools::desktop_cache;

const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_PDF_BYTES: u64 = 64 * 1024 * 1024;
const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 64 * 1024;
const MAX_SVG_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PIXELS: u64 = 24_000_000;
const MAX_SIDE: u32 = 8_192;
const PREVIEW_SIDE: u32 = 1_200;
const MAX_RENDER_BYTES: u64 = 10 * 1024 * 1024;
const RENDER_TIMEOUT: Duration = Duration::from_secs(8);
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(10);
const SETTLE: Duration = Duration::from_millis(75);

type Pixels = SharedPixelBuffer<Rgba8Pixel>;
const VIDEO_SIDE: u32 = 640;
const VIDEO_FRAMES: usize = 5;
const VIDEO_FRAMES_F32: f32 = 5.0;
const VIDEO_FRAME_INTERVAL: Duration = Duration::from_millis(850);

struct Request {
    path: String,
    page: u32,
    serial: u64,
    width: u32,
    dark: bool,
    preserve_wrap: bool,
}

#[derive(Clone)]
enum Preview {
    Image {
        pixels: Pixels,
        details: String,
    },
    Video {
        pixels: Pixels,
        frame: usize,
        details: String,
    },
    Listing(listing::Listing),
    Pdf {
        page: u32,
        pages: u32,
        previous: Option<PdfPage>,
        current: PdfPage,
        next: Option<PdfPage>,
    },
    Text(String),
    FormattedText {
        contents: text::TextPreview,
        dark: bool,
        preserve_wrap: bool,
    },
    Audio {
        pixels: Option<Pixels>,
        details: String,
    },
}

impl Preview {
    /// A cached text keeps its colors, but the Wrap choice belongs to the request.
    fn for_request(mut self, request: &Request) -> Self {
        if let Self::FormattedText { preserve_wrap, .. } = &mut self {
            *preserve_wrap = request.preserve_wrap;
        }
        self
    }

    /// Approximate heap use, for the cache budget.
    fn memory(&self) -> usize {
        let image = |pixels: &Pixels| pixels.as_bytes().len();
        match self {
            Self::Image { pixels, .. } | Self::Video { pixels, .. } => image(pixels),
            Self::Listing(listing) => listing.memory(),
            Self::Pdf {
                previous,
                current,
                next,
                ..
            } => {
                image(current) + previous.as_ref().map_or(0, image) + next.as_ref().map_or(0, image)
            }
            Self::Text(text) => text.len(),
            Self::FormattedText { contents, .. } => contents.memory(),
            Self::Audio { pixels, details } => details.len() + pixels.as_ref().map_or(0, image),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Archive,
    Raster,
    Svg,
    Pdf,
    Video,
    Document,
    Spreadsheet,
    Audio,
    Text,
    Unsupported,
}

fn kind(path: &str) -> Kind {
    let file = Path::new(path);
    if file
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            matches!(
                name.to_ascii_lowercase().as_str(),
                ".gitignore" | ".env" | "dockerfile"
            )
        })
    {
        return Kind::Text;
    }
    let ext = file
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "tga"
        | "pnm" | "pbm" | "pgm" | "ppm" | "avif" | "heic" | "heif" => Kind::Raster,
        "svg" => Kind::Svg,
        "pdf" => Kind::Pdf,
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "mpg" | "mpeg" | "ogv" | "3gp" | "mts"
        | "m2ts" | "wmv" | "flv" | "vob" => Kind::Video,
        "doc" | "docx" | "odt" | "rtf" => Kind::Document,
        "xlsx" | "ods" => Kind::Spreadsheet,
        "mp3" | "flac" | "ogg" | "oga" | "wav" | "m4a" | "aac" | "opus" | "aiff" | "aif"
        | "wma" => Kind::Audio,
        "txt" | "text" | "md" | "markdown" | "log" | "csv" | "tsv" | "json" | "jsonl" | "toml"
        | "yaml" | "yml" | "xml" | "html" | "htm" | "css" | "js" | "jsx" | "ts" | "tsx" | "rs"
        | "py" | "sh" | "bash" | "zsh" | "c" | "h" | "cc" | "cpp" | "hpp" | "go" | "java"
        | "kt" | "swift" | "rb" | "php" | "sql" | "ini" | "conf" | "config" | "env" => Kind::Text,
        _ if listing::archive_type(file).is_some() => Kind::Archive,
        _ => Kind::Unsupported,
    }
}

/// Whether the rendered preview contains colors chosen for the light or dark theme.
fn is_themed(path: &str) -> bool {
    matches!(kind(path), Kind::Text | Kind::Document | Kind::Spreadsheet)
}

// Kept here because the visual examples include this file without the app's modules.
#[allow(
    clippy::cast_precision_loss,
    reason = "one decimal is shown; precision loss needs sizes above 2^52 bytes"
)]
fn format_bytes(size: u64) -> String {
    if size < 1024 {
        return format!("{size} B");
    }
    let mut value = size as f64 / 1024.0;
    let mut unit = 0;
    let units = ["KB", "MB", "GB", "TB", "PB", "EB"];
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", units[unit])
}

/// "PNG · 2.4 MB"
fn file_details(format: &str, size: u64) -> String {
    let size = format_bytes(size);
    if format.is_empty() {
        size
    } else {
        format!("{} · {size}", format.to_uppercase())
    }
}

/// Format from the file extension, and file size.
fn path_details(path: &Path) -> String {
    let extension = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    file_details(extension, fs::metadata(path).map_or(0, |info| info.len()))
}

type Pending = Arc<Mutex<Option<(u64, Result<Preview, &'static str>)>>>;

// The request callback is owned by the window. Its destruction must also
// interrupt streaming; a dropped Slint weak handle silently skips callbacks.
struct CancelOnDrop(Arc<AtomicU64>);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }
}

fn publish(
    weak: &slint::Weak<crate::AppWindow>,
    pending: &Pending,
    serial: &Arc<AtomicU64>,
    id: u64,
    result: Result<Preview, &'static str>,
) -> bool {
    if serial.load(Ordering::Acquire) != id {
        return true;
    }
    let mut slot = pending.lock().unwrap();
    let scheduled = slot.is_some();
    *slot = Some((id, result));
    drop(slot);
    if scheduled {
        return true;
    }
    let pending = pending.clone();
    let serial = serial.clone();
    weak.upgrade_in_event_loop(move |ui| {
        let Some((id, result)) = pending.lock().unwrap().take() else {
            return;
        };
        if serial.load(Ordering::Acquire) != id {
            return;
        }
        if !ui.window().is_visible() && ui.get_preview_video_active() {
            serial.fetch_add(1, Ordering::AcqRel);
            return;
        }
        match result {
            Ok(Preview::Video {
                pixels,
                frame,
                details,
            }) => {
                ui.set_preview_details(details.into());
                ui.set_preview_image(slint::Image::from_rgba8(pixels));
                ui.set_preview_video_frame(i32::try_from(frame + 1).unwrap_or(1));
                ui.set_preview_ready(true);
                ui.set_preview_message("".into());
            }
            Ok(Preview::Listing(listing)) => {
                // A folder may be named like a PDF or a video.
                ui.set_preview_pdf_active(false);
                ui.set_preview_video_active(false);
                ui.set_preview_audio_active(false);
                ui.set_preview_details(listing.summary.into());
                ui.set_preview_entries(listing::model(listing.entries));
                ui.set_preview_listing_ready(true);
                ui.set_preview_message("".into());
            }
            Ok(Preview::Image { pixels, details }) => {
                ui.set_preview_details(details.into());
                ui.set_preview_image(slint::Image::from_rgba8(pixels));
                ui.set_preview_ready(true);
                ui.set_preview_message(if ui.get_preview_video_active() {
                    "Loading video frames…".into()
                } else {
                    "".into()
                });
            }
            Ok(Preview::Pdf {
                page,
                pages,
                previous,
                current,
                next,
            }) => {
                ui.set_preview_pdf_rendered_page(i32::try_from(page).unwrap_or(1));
                ui.set_preview_pdf_pages(i32::try_from(pages).unwrap_or(1));
                ui.set_preview_pdf_previous_ready(previous.is_some());
                if let Some(previous) = previous {
                    ui.set_preview_pdf_previous_image(slint::Image::from_rgba8(previous));
                } else {
                    ui.set_preview_pdf_previous_image(slint::Image::default());
                }
                ui.set_preview_image(slint::Image::from_rgba8(current));
                ui.set_preview_pdf_next_ready(next.is_some());
                if let Some(next) = next {
                    ui.set_preview_pdf_next_image(slint::Image::from_rgba8(next));
                } else {
                    ui.set_preview_pdf_next_image(slint::Image::default());
                }
                ui.set_preview_ready(true);
                ui.set_preview_message("".into());
            }
            Ok(Preview::FormattedText {
                contents,
                dark,
                preserve_wrap,
            }) => {
                if ui.get_preview_dark() != dark {
                    ui.invoke_preview_theme_changed();
                    return;
                }
                ui.set_preview_ready(false);
                ui.set_preview_image(slint::Image::default());
                ui.set_preview_font_family(contents.font.into());
                ui.set_preview_copy_text(contents.source.into());
                ui.set_preview_text_columns(contents.columns);
                ui.set_preview_text_label(contents.label.into());
                if !preserve_wrap {
                    ui.set_preview_wrap(contents.wrap);
                }
                ui.set_preview_text(text::model(contents.lines));
                ui.set_preview_text_ready(true);
                ui.set_preview_message("".into());
                // Keep the reader's place when only the colors changed.
                show_content_match(&ui, !preserve_wrap);
            }
            Ok(Preview::Audio { pixels, details }) => {
                ui.set_preview_audio_details(details.into());
                ui.set_preview_ready(pixels.is_some());
                if let Some(pixels) = pixels {
                    ui.set_preview_image(slint::Image::from_rgba8(pixels));
                    ui.set_preview_message("".into());
                } else {
                    ui.set_preview_message("No embedded cover art".into());
                }
            }
            Ok(Preview::Text(_)) => unreachable!("text is formatted by the worker"),
            Err(message) => {
                // Keep a useful still if sampling fails after the poster appeared.
                if ui.get_preview_ready() && !ui.get_preview_pdf_active() {
                    if ui.get_preview_video_active() {
                        ui.set_preview_message(message.into());
                    }
                    return;
                }
                ui.set_preview_ready(false);
                ui.set_preview_listing_ready(false);
                ui.set_preview_video_frame(0);
                ui.set_preview_message(message.into());
            }
        }
    })
    .is_ok()
}

/// Mark the first line of the shown text that the query's `content:` filter
/// matches, and scroll to it if asked.
fn show_content_match(ui: &crate::AppWindow, jump: bool) {
    let line = if ui.get_preview_text_ready() {
        text::first_match(&ui.get_preview_copy_text(), &ui.get_searched_text())
    } else {
        None
    };
    let line = line.and_then(|line| i32::try_from(line).ok()).unwrap_or(0);
    let moved = ui.get_preview_match_line() != line;
    ui.set_preview_match_line(line);
    if line > 0 && (jump || moved) {
        ui.invoke_jump_to_preview_match();
    }
}

pub fn connect(ui: &crate::AppWindow) {
    let weak = ui.as_weak();
    ui.on_preview_query_changed(move || {
        if let Some(ui) = weak.upgrade() {
            show_content_match(&ui, false);
        }
    });
    let (send, receive) = mpsc::channel::<Request>();
    let serial = Arc::new(AtomicU64::new(0));
    let weak = ui.as_weak();
    let worker_serial = serial.clone();
    // Keep at most one decoded result waiting for the UI thread. A backed-up
    // event loop must not retain every image visited while scrolling.
    let pending = Arc::new(Mutex::new(None::<(u64, Result<Preview, &'static str>)>));
    let worker_pending = pending.clone();
    std::thread::spawn(move || {
        let mut pdf_cache = PdfCache::default();
        let mut cache = PreviewCache::default();
        'requests: while let Ok(mut request) = receive.recv() {
            // Set when a cached folder listing is on screen and only needs a refresh.
            let mut shown = None;
            // Wait briefly for keyboard navigation to settle, retaining only the
            // last selection. A decode already in progress is discarded by serial.
            // Cached previews need no work, so they skip the wait.
            let key = loop {
                shown.take();
                let mut key = None;
                if worker_serial.load(Ordering::Acquire) == request.serial {
                    key = Key::new(&request);
                    if let Some(preview) = cache.find(&request.path, key.as_ref()) {
                        if !publish(
                            &weak,
                            &worker_pending,
                            &worker_serial,
                            request.serial,
                            Ok(preview.clone().for_request(&request)),
                        ) {
                            break 'requests;
                        }
                        // A folder's time does not change when a file inside it grows.
                        if !key.as_ref().is_some_and(Key::is_folder) {
                            continue 'requests;
                        }
                        shown = Some(preview);
                    }
                }
                match receive.recv_timeout(SETTLE) {
                    Ok(next) => request = next,
                    Err(_) => break key,
                }
            };
            let id = request.serial;
            if worker_serial.load(Ordering::Acquire) != id {
                continue;
            }
            let send = |result| publish(&weak, &worker_pending, &worker_serial, id, result);
            let path = Path::new(&request.path);
            let file_kind = if path.is_dir() {
                None
            } else {
                Some(kind(&request.path))
            };
            if file_kind == Some(Kind::Video) {
                let result = cycle_video_frames(&request, &worker_serial, |frame| send(Ok(frame)));
                if let Err(message) = result {
                    send(Err(message));
                }
                continue;
            }
            if file_kind == Some(Kind::Pdf) {
                let mut latest = None;
                let result =
                    stream_pdf_preview(&request, &worker_serial, &mut pdf_cache, |preview| {
                        latest = Some(preview.clone());
                        send(Ok(preview))
                    });
                match result {
                    Err(message) => {
                        send(Err(message));
                    }
                    Ok(()) => {
                        if worker_serial.load(Ordering::Acquire) == id
                            && let (Some(key), Some(preview)) = (key, latest)
                        {
                            cache.insert(key, preview);
                        }
                    }
                }
                continue;
            }
            if matches!(
                file_kind,
                Some(Kind::Raster | Kind::Svg | Kind::Document | Kind::Spreadsheet)
            ) && let Some(pixels) = tools::cached_thumbnail(path, 128)
            {
                send(Ok(Preview::Image {
                    pixels,
                    details: path_details(path),
                }));
            }
            let result = load(&request.path, id, &worker_serial).map(|preview| match preview {
                Preview::Text(contents) => Preview::FormattedText {
                    contents: text::prepare(&contents, path, request.dark, id, &worker_serial),
                    dark: request.dark,
                    preserve_wrap: request.preserve_wrap,
                },
                other => other,
            });
            if worker_serial.load(Ordering::Acquire) != id {
                continue;
            }
            if let (Some(Preview::Listing(old)), Ok(Preview::Listing(new))) = (&shown, &result)
                && old == new
            {
                continue;
            }
            if let (Some(key), Ok(preview)) = (key, &result) {
                cache.insert(key, preview.clone());
            }
            if !send(result) {
                break;
            }
        }
    });

    let weak_copy = ui.as_weak();
    ui.on_preview_copy_requested(move || {
        let Some(ui) = weak_copy.upgrade() else {
            return;
        };
        ui.set_status(
            if tools::copy_text(ui.get_preview_copy_text().to_string()).is_ok() {
                "Copied preview text"
            } else {
                "Clipboard unavailable"
            }
            .into(),
        );
    });
    let current_path = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let weak_theme = ui.as_weak();
    let serial_theme = serial.clone();
    let pending_theme = pending.clone();
    let send_theme = send.clone();
    let theme_path = current_path.clone();
    ui.on_preview_theme_changed(move || {
        let Some(ui) = weak_theme.upgrade() else {
            return;
        };
        let path = theme_path.borrow().clone();
        if path.is_empty() || !is_themed(&path) {
            return;
        }
        let id = serial_theme.fetch_add(1, Ordering::AcqRel) + 1;
        pending_theme.lock().unwrap().take();
        let _ = send_theme.send(Request {
            path,
            page: 1,
            serial: id,
            width: pdf_width(&ui),
            dark: ui.get_preview_dark(),
            preserve_wrap: true,
        });
    });

    let send_resize = send.clone();
    let serial_resize = serial.clone();
    let pending_resize = pending.clone();
    let send_scroll = send.clone();
    let serial_scroll = serial.clone();
    let pending_scroll = pending.clone();
    let cancel_on_drop = CancelOnDrop(serial.clone());
    let weak = ui.as_weak();
    ui.on_preview_requested(move |path, page| {
        *current_path.borrow_mut() = path.to_string();
        let _keep_alive = &cancel_on_drop;
        let Some(ui) = weak.upgrade() else { return };
        let id = serial.fetch_add(1, Ordering::AcqRel) + 1;
        pending.lock().unwrap().take();
        ui.set_preview_ready(false);
        ui.set_preview_text_ready(false);
        ui.set_preview_listing_ready(false);
        ui.set_preview_entries(slint::ModelRc::default());
        ui.set_preview_details("".into());
        ui.set_preview_text(slint::ModelRc::default());
        ui.set_preview_copy_text("".into());
        ui.set_preview_text_columns(0);
        ui.set_preview_text_label("".into());
        ui.set_preview_match_line(0);
        ui.set_preview_audio_details("".into());
        ui.set_preview_image(slint::Image::default());
        ui.set_preview_pdf_previous_image(slint::Image::default());
        ui.set_preview_pdf_next_image(slint::Image::default());
        ui.set_preview_pdf_previous_ready(false);
        ui.set_preview_pdf_next_ready(false);
        ui.set_preview_pdf_rendered_page(0);
        let path = path.to_string();
        let file_kind = kind(&path);
        ui.set_preview_pdf_active(!path.is_empty() && file_kind == Kind::Pdf);
        ui.set_preview_video_active(!path.is_empty() && file_kind == Kind::Video);
        ui.set_preview_audio_active(!path.is_empty() && file_kind == Kind::Audio);
        ui.set_preview_video_frame(0);
        ui.set_preview_pdf_page(page.max(1));
        if page <= 1 {
            ui.set_preview_pdf_pages(0);
        }
        if path.is_empty() {
            ui.set_preview_message(
                if ui.get_selected() >= 0 {
                    "Loading result…"
                } else {
                    "Select a file"
                }
                .into(),
            );
        } else {
            let message = match file_kind {
                Kind::Raster | Kind::Svg => "Loading image…",
                Kind::Pdf => "Loading PDF…",
                Kind::Video => "Loading video frames…",
                Kind::Document => "Loading document…",
                Kind::Spreadsheet => "Loading spreadsheet…",
                Kind::Audio => "Loading audio details…",
                Kind::Text => "Loading text…",
                Kind::Archive => "Loading archive…",
                // This may be a folder; the worker finds out.
                Kind::Unsupported => "Loading preview…",
            };
            ui.set_preview_message(message.into());
            {
                let _ = send.send(Request {
                    path,
                    page: u32::try_from(page.max(1)).unwrap_or(1),
                    serial: id,
                    width: pdf_width(&ui),
                    dark: ui.get_preview_dark(),
                    preserve_wrap: false,
                });
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_preview_pdf_scrolled(move |path, position| {
        let Some(ui) = weak.upgrade() else { return };
        let pages = ui.get_preview_pdf_pages();
        if pages < 1 || path.is_empty() {
            return;
        }
        // The position is bounded by the scroll range and the page count.
        #[allow(clippy::cast_possible_truncation)]
        let page = (position.floor() as i32 + 1).clamp(1, pages);
        if page == ui.get_preview_pdf_page() {
            return;
        }
        ui.set_preview_pdf_page(page);
        ui.set_preview_message(format!("Loading page {page}…").into());
        let id = serial_scroll.fetch_add(1, Ordering::AcqRel) + 1;
        pending_scroll.lock().unwrap().take();
        let _ = send_scroll.send(Request {
            path: path.to_string(),
            page: u32::try_from(page).unwrap_or(1),
            serial: id,
            width: pdf_width(&ui),
            dark: ui.get_preview_dark(),
            preserve_wrap: false,
        });
    });
    let weak = ui.as_weak();
    ui.on_preview_pdf_resized(move |path, page| {
        let Some(ui) = weak.upgrade() else { return };
        if path.is_empty() {
            return;
        }
        let id = serial_resize.fetch_add(1, Ordering::AcqRel) + 1;
        pending_resize.lock().unwrap().take();
        let _ = send_resize.send(Request {
            path: path.to_string(),
            page: u32::try_from(page.max(1)).unwrap_or(1),
            serial: id,
            width: pdf_width(&ui),
            dark: ui.get_preview_dark(),
            preserve_wrap: false,
        });
    });
}

fn pdf_width(ui: &crate::AppWindow) -> u32 {
    // Render at the actual viewport width in physical pixels, including DPI.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let width = (ui.get_preview_pdf_width() * ui.window().scale_factor()).round() as u32;
    width.clamp(100, 1_200)
}

type PdfPage = Pixels;

#[derive(Default)]
struct PdfCache {
    path: PathBuf,
    stamp: Option<cache::Stamp>,
    width: u32,
    pages: u32,
    images: BTreeMap<u32, PdfPage>,
}

fn load(path: &str, request: u64, serial: &AtomicU64) -> Result<Preview, &'static str> {
    let path = Path::new(path);
    let metadata = std::fs::metadata(path).map_err(|_| "File is unavailable")?;
    if metadata.is_dir() {
        return listing::load_folder(path, request, serial);
    }
    if !metadata.is_file() {
        return Err("Preview unavailable for this file type");
    }
    match kind(path.to_str().unwrap_or("")) {
        Kind::Raster | Kind::Svg => load_image(path, PREVIEW_SIDE, request, serial).map(|image| {
            let mut details = file_details(&image.format, metadata.len());
            if let Some((width, height)) = image.source {
                details = format!("{width} × {height} · {details}");
            }
            Preview::Image {
                pixels: image.pixels,
                details,
            }
        }),
        Kind::Archive => listing::load_archive(path, request, serial),
        Kind::Pdf => unreachable!("PDF uses the progressive worker"),
        Kind::Video => unreachable!("video uses the frame cycle worker"),
        Kind::Document => load_document(path, request, serial),
        Kind::Spreadsheet => spreadsheet::load(path, request, serial),
        Kind::Audio => load_audio(path, request, serial),
        Kind::Text => load_text(path).map(Preview::Text),
        Kind::Unsupported => tools::cached_thumbnail(path, 128)
            .map(|pixels| Preview::Image {
                pixels,
                details: path_details(path),
            })
            .ok_or("Preview unavailable for this file type"),
    }
}

// Keep scratch files private and remove them even when a preview is cancelled.
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("toge-preview-{}-{id}", std::process::id()));
            let mut builder = fs::DirBuilder::new();
            builder.mode(0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "preview scratch names exhausted",
        ))
    }

    fn join(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// A single process helper carries the bounds and errors for every backend.
#[allow(clippy::too_many_arguments)]
fn run_command(
    mut command: Command,
    monitor: &Path,
    max_bytes: u64,
    timeout: Duration,
    request: u64,
    serial: &AtomicU64,
    unavailable: &'static str,
    failed: &'static str,
) -> Result<(), &'static str> {
    if serial.load(Ordering::Acquire) != request {
        return Err("Preview cancelled");
    }
    if !tools::available(command.get_program()) {
        return Err(unavailable);
    }
    command.stderr(Stdio::null());
    let mut child = command.spawn().map_err(|_| unavailable)?;
    let started = Instant::now();
    loop {
        if serial.load(Ordering::Acquire) != request {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Preview cancelled");
        }
        if started.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Preview timed out");
        }
        if fs::metadata(monitor).is_ok_and(|info| info.len() > max_bytes) {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Preview output too large");
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                return if fs::metadata(monitor).is_ok_and(|info| info.len() <= max_bytes) {
                    Ok(())
                } else {
                    Err(failed)
                };
            }
            Ok(Some(_)) => return Err(failed),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(failed);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_stdout(
    mut command: Command,
    output: &Path,
    max_bytes: u64,
    timeout: Duration,
    request: u64,
    serial: &AtomicU64,
    unavailable: &'static str,
    failed: &'static str,
) -> Result<(), &'static str> {
    let file = File::create(output).map_err(|_| "Cannot prepare preview")?;
    command.stdout(Stdio::from(file));
    run_command(
        command,
        output,
        max_bytes,
        timeout,
        request,
        serial,
        unavailable,
        failed,
    )
}

/// Open a regular file for reading, without waiting on a pipe or device that
/// took its place.
pub fn open_file(path: &Path) -> io::Result<(File, fs::Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_file() {
        Ok((file, metadata))
    } else {
        Err(io::Error::other("This is not a regular file"))
    }
}

fn read_output(path: &Path, limit: u64) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::new();
    open_file(path)
        .map_err(|_| "Cannot read preview")?
        .0
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read preview")?;
    if bytes.len() as u64 > limit {
        return Err("Preview output too large");
    }
    Ok(bytes)
}

fn dimensions(
    path: &Path,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
) -> Result<(u32, u32), &'static str> {
    let output = scratch.join("dimensions.txt");
    let mut command = Command::new("ffprobe");
    command.args([
        "-v",
        "error",
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height",
        "-of",
        "csv=p=0:s=x",
    ]);
    command.arg(path);
    run_stdout(
        command,
        &output,
        128,
        RENDER_TIMEOUT,
        request,
        serial,
        "Install FFmpeg to preview images",
        "Cannot inspect image",
    )?;
    let text = fs::read_to_string(output).map_err(|_| "Cannot inspect image")?;
    let (width, height) = text.trim().split_once('x').ok_or("Cannot inspect image")?;
    let width: u32 = width.parse().map_err(|_| "Cannot inspect image")?;
    let height: u32 = height.parse().map_err(|_| "Cannot inspect image")?;
    if width == 0 || height == 0 {
        return Err("Cannot inspect image");
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("Image dimensions too large to preview");
    }
    Ok((width, height))
}

/// The size that fits a square of `side` pixels, never larger than the source.
fn scaled_dimensions(width: u32, height: u32, side: u32) -> (u32, u32) {
    let longest = width.max(height);
    if longest <= side {
        return (width, height);
    }
    let scale = |length: u32| {
        u32::try_from(u64::from(length) * u64::from(side) / u64::from(longest))
            .unwrap_or(side)
            .max(1)
    };
    (scale(width), scale(height))
}

struct VideoInfo {
    width: u32,
    height: u32,
    /// Size as displayed, before downscaling.
    source: (u32, u32),
    duration: f32,
}

fn parse_video_info(text: &str) -> Result<VideoInfo, &'static str> {
    let mut width = 0;
    let mut height = 0;
    let mut duration = 0.0_f32;
    let mut rotation = 0_i32;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once('=') {
            match key {
                "width" => width = value.parse().unwrap_or(0),
                "height" => height = value.parse().unwrap_or(0),
                "duration" => {
                    if let Ok(seconds) = value.parse::<f32>()
                        && seconds.is_finite()
                        && seconds > 0.0
                    {
                        duration = seconds;
                    }
                }
                "rotation" => rotation = value.parse().unwrap_or(0),
                _ => {}
            }
        }
    }
    if width == 0 || height == 0 || duration <= 0.0 {
        return Err("Cannot inspect video stream or duration");
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("Video dimensions too large to preview");
    }
    if rotation.rem_euclid(180) == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    let source = (width, height);
    let largest = width.max(height).max(VIDEO_SIDE);
    width = (width * VIDEO_SIDE / largest).max(1);
    height = (height * VIDEO_SIDE / largest).max(1);
    Ok(VideoInfo {
        width,
        height,
        source,
        duration,
    })
}

/// "1:02:03" or "0:07"
fn format_duration(seconds: f32) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let seconds = seconds.round() as u64;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn random_seed() -> u64 {
    let mut bytes = [0_u8; 8];
    if File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .is_ok()
    {
        return u64::from_ne_bytes(bytes);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_secs() ^ u64::from(now.subsec_nanos())
}

fn sample_positions(duration: f32, seed: u64) -> [f32; VIDEO_FRAMES] {
    let mut state = seed;
    // Pick one random instant from each fifth, then display them in time order.
    // Stay clear of the reported end: sparse videos may have no frame there.
    let span = duration * 0.90;
    std::array::from_fn(|index| {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut bits = state;
        bits = (bits ^ (bits >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        bits = (bits ^ (bits >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        bits ^= bits >> 31;
        #[allow(clippy::cast_precision_loss)]
        let fraction = ((bits >> 40) as u32) as f32 / 16_777_216.0;
        #[allow(clippy::cast_precision_loss)]
        let segment = index as f32 + fraction;
        segment * span / VIDEO_FRAMES_F32
    })
}

fn decode_video_frame(
    path: &Path,
    info: &VideoInfo,
    position: f32,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
) -> Result<Pixels, &'static str> {
    let output = scratch.join("video-frame.rgba");
    let mut command = Command::new("ffmpeg");
    command
        .args(["-nostdin", "-v", "error", "-threads", "1", "-ss"])
        .arg(format!("{position:.6}"))
        .arg("-i")
        .arg(path)
        .args([
            "-map",
            "0:v:0",
            "-an",
            "-sn",
            "-dn",
            "-frames:v",
            "1",
            "-vf",
        ])
        .arg(format!(
            "scale={}:{}:flags=bilinear,setsar=1",
            info.width, info.height
        ))
        .args([
            "-threads", "1", "-pix_fmt", "rgba", "-f", "rawvideo", "pipe:1",
        ]);
    let frame_bytes = u64::from(info.width) * u64::from(info.height) * 4;
    run_stdout(
        command,
        &output,
        frame_bytes,
        RENDER_TIMEOUT,
        request,
        serial,
        "Install FFmpeg for video previews",
        "Cannot decode video frame",
    )?;
    let bytes = read_output(&output, frame_bytes)?;
    if bytes.len() != usize::try_from(frame_bytes).unwrap() {
        return Err("Cannot decode video frame");
    }
    let mut pixels = Pixels::new(info.width, info.height);
    pixels.make_mut_bytes().copy_from_slice(&bytes);
    Ok(pixels)
}

fn inspect_video(
    path: &Path,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
    duration: bool,
) -> Result<VideoInfo, &'static str> {
    let output = scratch.join("video-info.txt");
    let mut probe = Command::new("ffprobe");
    probe
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            if duration {
                "stream=width,height,duration:stream_side_data=rotation:format=duration"
            } else {
                "stream=width,height:stream_side_data=rotation"
            },
            "-of",
            "default=noprint_wrappers=1",
            "-i",
        ])
        .arg(path);
    run_stdout(
        probe,
        &output,
        4096,
        RENDER_TIMEOUT,
        request,
        serial,
        "Install FFmpeg (ffmpeg and ffprobe) for video previews",
        "Cannot inspect video",
    )?;
    let mut info = fs::read_to_string(output).map_err(|_| "Cannot inspect video")?;
    if !duration {
        // The first-frame decode needs bounded dimensions, but no duration or seek.
        info.push_str("\nduration=1\n");
    }
    parse_video_info(&info)
}

fn cycle_video_frames(
    request: &Request,
    serial: &AtomicU64,
    mut emit: impl FnMut(Preview) -> bool,
) -> Result<(), &'static str> {
    let path = Path::new(&request.path);
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err("Video file is unavailable");
    }
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare video preview")?;
    let info = inspect_video(path, &scratch, request.serial, serial, false)?;
    let first = decode_video_frame(path, &info, 0.0, &scratch, request.serial, serial)?;
    let resolution = format!("{} × {}", info.source.0, info.source.1);
    let file = path_details(path);
    if !emit(Preview::Image {
        pixels: first,
        details: format!("{resolution} · {file}"),
    }) {
        return Ok(());
    }
    let info = inspect_video(path, &scratch, request.serial, serial, true)?;
    let details = format!("{resolution} · {} · {file}", format_duration(info.duration));
    let positions = sample_positions(info.duration, random_seed());
    let mut frames = Vec::with_capacity(VIDEO_FRAMES);
    let mut first_shown = Instant::now();
    for (index, position) in positions.into_iter().enumerate() {
        if serial.load(Ordering::Acquire) != request.serial {
            return Err("Preview cancelled");
        }
        let pixels = decode_video_frame(path, &info, position, &scratch, request.serial, serial)?;
        if index == 0 {
            first_shown = Instant::now();
            if !emit(Preview::Video {
                pixels: pixels.clone(),
                frame: 0,
                details: details.clone(),
            }) {
                return Ok(());
            }
        }
        frames.push(pixels);
    }
    let mut index = 1;
    let mut next = first_shown + VIDEO_FRAME_INTERVAL;
    loop {
        while Instant::now() < next {
            if serial.load(Ordering::Acquire) != request.serial {
                return Err("Preview cancelled");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if serial.load(Ordering::Acquire) != request.serial {
            return Err("Preview cancelled");
        }
        if !emit(Preview::Video {
            pixels: frames[index].clone(),
            frame: index,
            details: details.clone(),
        }) {
            return Ok(());
        }
        index = (index + 1) % VIDEO_FRAMES;
        next = Instant::now() + VIDEO_FRAME_INTERVAL;
    }
}

struct LoadedImage {
    pixels: Pixels,
    /// Size of the source image, when known.
    source: Option<(u32, u32)>,
    format: String,
}

/// Bitmaps are scaled down to fit `side`; renderers of other formats use
/// `PREVIEW_SIDE`.
fn load_image(
    path: &Path,
    side: u32,
    request: u64,
    serial: &AtomicU64,
) -> Result<LoadedImage, &'static str> {
    let max_file_bytes = if kind(path.to_str().unwrap_or("")) == Kind::Svg {
        MAX_SVG_BYTES
    } else {
        MAX_IMAGE_BYTES
    };
    if fs::metadata(path).map_err(|_| "File is unavailable")?.len() > max_file_bytes {
        return Err("Image too large to preview");
    }
    let format = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
    let loaded = |pixels, source| LoadedImage {
        pixels,
        source,
        format: format.to_owned(),
    };
    let svg = kind(path.to_str().unwrap_or("")) == Kind::Svg;
    if !svg && let Some(image) = raster::load(path, side, request, serial)? {
        return Ok(LoadedImage {
            pixels: image.pixels,
            source: Some((image.width, image.height)),
            format: image.format.to_owned(),
        });
    }
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare image preview")?;
    if svg && let Ok(pixels) = tools::render_svg(path, &scratch, request, serial) {
        return Ok(loaded(pixels, None));
    }
    let mut last_error = match load_image_ffmpeg(path, side, &scratch, request, serial) {
        Ok((pixels, source)) => return Ok(loaded(pixels, Some(source))),
        Err("Image dimensions too large to preview") => {
            return Err("Image dimensions too large to preview");
        }
        Err("Install FFmpeg to preview images") => {
            "Install FFmpeg or ImageMagick to preview images"
        }
        Err(error) => error,
    };
    if serial.load(Ordering::Acquire) != request {
        return Err("Preview cancelled");
    }
    for executable in ["magick", "convert", "gm"] {
        match load_image_magick(path, &scratch, executable, request, serial) {
            Ok(pixels) => return Ok(loaded(pixels, None)),
            Err(error) if error != "ImageMagick unavailable" => last_error = error,
            Err(_) => {}
        }
        if serial.load(Ordering::Acquire) != request {
            return Err("Preview cancelled");
        }
    }
    Err(last_error)
}

fn load_image_ffmpeg(
    path: &Path,
    side: u32,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
) -> Result<(Pixels, (u32, u32)), &'static str> {
    let source = dimensions(path, scratch, request, serial)?;
    let (width, height) = scaled_dimensions(source.0, source.1, side);
    let output = scratch.join("frame.pam");
    let mut command = Command::new("ffmpeg");
    command.args(["-nostdin", "-v", "error", "-threads", "1", "-i"]);
    command.arg(path);
    command.args(["-frames:v", "1", "-vf"]);
    command.arg(format!("scale={width}:{height}:flags=bilinear"));
    command.args([
        "-pix_fmt",
        "rgba",
        "-f",
        "image2pipe",
        "-vcodec",
        "pam",
        "pipe:1",
    ]);
    run_stdout(
        command,
        &output,
        MAX_RENDER_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        "Install FFmpeg to preview images",
        "Cannot decode image",
    )?;
    let pixels = parse_pam(&read_output(&output, MAX_RENDER_BYTES)?)?;
    Ok((pixels, source))
}

fn load_image_magick(
    path: &Path,
    scratch: &ScratchDir,
    executable: &str,
    request: u64,
    serial: &AtomicU64,
) -> Result<Pixels, &'static str> {
    let output = scratch.join("frame.ppm");
    let mut command = Command::new(executable);
    if executable == "gm" {
        command.arg("convert");
        command.arg(path);
        command.args([
            "-thumbnail",
            "1200x1200>",
            "-depth",
            "8",
            "-compress",
            "None",
            "ppm:-",
        ]);
    } else {
        // ImageMagick bounds cache use before producing the thumbnail.
        command.args([
            "-limit", "memory", "128MiB", "-limit", "map", "128MiB", "-limit", "disk", "64MiB",
        ]);
        command.arg(path);
        command.args([
            "-auto-orient",
            "-thumbnail",
            "1200x1200>",
            "-background",
            "white",
            "-alpha",
            "background",
            "-depth",
            "8",
            "-compress",
            "none",
            "ppm:-",
        ]);
    }
    run_stdout(
        command,
        &output,
        MAX_RENDER_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        "ImageMagick unavailable",
        "Cannot decode image",
    )?;
    parse_ppm(&read_output(&output, MAX_RENDER_BYTES)?)
}

/// Whether [`thumbnail`] can show files with this name.
pub fn has_thumbnail(path: &str) -> bool {
    matches!(
        kind(path),
        Kind::Raster | Kind::Svg | Kind::Pdf | Kind::Video
    )
}

/// A small still of an image, a video or the first page of a PDF, scaled down to
/// fit a square of `side` pixels. It has the limits of the preview pane and stops
/// once `serial` is no longer `request`. A current thumbnail in the folder
/// `desktop` saves decoding the file.
pub fn thumbnail(
    path: &Path,
    side: u32,
    desktop: Option<&Path>,
    request: u64,
    serial: &AtomicU64,
) -> Result<Pixels, &'static str> {
    let file_kind = kind(path.to_str().unwrap_or(""));
    // Opening a named pipe would wait for its writer.
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_file()) {
        return Err("File is unavailable");
    }
    let cached = desktop.and_then(|desktop| tools::current_thumbnail(desktop, path, side));
    let pixels = if let Some(pixels) = cached {
        pixels
    } else {
        match file_kind {
            Kind::Raster | Kind::Svg => load_image(path, side, request, serial)?.pixels,
            Kind::Pdf => load_pdf(path, 1, side, request, serial)?,
            Kind::Video => video_still(path, side, request, serial)?,
            _ => return Err("No thumbnail for this file type"),
        }
    };
    let (width, height) = scaled_dimensions(pixels.width(), pixels.height(), side);
    if (width, height) == (pixels.width(), pixels.height()) {
        return Ok(pixels);
    }
    let source = image::ImageBuffer::<image::Rgba<u8>, _>::from_raw(
        pixels.width(),
        pixels.height(),
        pixels.as_bytes(),
    )
    .ok_or("Invalid preview pixels")?;
    let scaled = image::imageops::thumbnail(&source, width, height);
    pixels_from_rgba(width, height, scaled.as_raw())
}

/// A frame from a tenth into the video, as many start with a black one, or else
/// the first frame.
fn video_still(
    path: &Path,
    side: u32,
    request: u64,
    serial: &AtomicU64,
) -> Result<Pixels, &'static str> {
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare video preview")?;
    let frame = |timed| {
        let mut info = inspect_video(path, &scratch, request, serial, timed)?;
        (info.width, info.height) = scaled_dimensions(info.width, info.height, side);
        let position = if timed { info.duration * 0.1 } else { 0.0 };
        decode_video_frame(path, &info, position, &scratch, request, serial)
    };
    frame(true).or_else(|error| {
        if serial.load(Ordering::Acquire) == request {
            frame(false)
        } else {
            Err(error)
        }
    })
}

fn pdf_snapshot(cache: &PdfCache, page: u32) -> Preview {
    Preview::Pdf {
        page,
        pages: cache.pages,
        previous: cache.images.get(&page.saturating_sub(1)).cloned(),
        current: cache.images[&page].clone(),
        next: cache.images.get(&page.saturating_add(1)).cloned(),
    }
}

fn stream_pdf_preview(
    request: &Request,
    serial: &AtomicU64,
    cache: &mut PdfCache,
    mut emit: impl FnMut(Preview) -> bool,
) -> Result<(), &'static str> {
    let path = Path::new(&request.path);
    let metadata = fs::metadata(path).map_err(|_| "File is unavailable")?;
    if !metadata.is_file() || metadata.len() > MAX_PDF_BYTES {
        return Err("PDF too large to preview");
    }
    let stamp = cache::Stamp::new(&metadata);
    let changed = cache.path != path || cache.stamp != stamp || stamp.is_none();
    if changed || cache.width != request.width {
        if changed {
            cache.pages = pdf_page_count(path, request.serial, serial).unwrap_or(1);
        }
        cache.path = path.to_path_buf();
        cache.width = request.width;
        cache.stamp = stamp;
        cache.images.clear();
    }
    let page = request.page;
    if page == 0 || page > cache.pages {
        return Err("PDF page unavailable");
    }
    cache.images.retain(|number, _| number.abs_diff(page) <= 1);
    if !cache.images.contains_key(&page) {
        // Desktop thumbnails describe the first page only. Never use one for another page.
        if page == 1
            && let Some(pixels) = tools::cached_thumbnail(path, request.width)
        {
            cache.images.insert(page, pixels);
            if !emit(pdf_snapshot(cache, page)) {
                return Ok(());
            }
        }
        match load_pdf(path, page, request.width, request.serial, serial) {
            Ok(pixels) => {
                cache.images.insert(page, pixels);
            }
            Err(_)
                if cache.images.contains_key(&page)
                    && serial.load(Ordering::Acquire) == request.serial =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        }
    }
    // Publish the visible page before doing any speculative work.
    if !emit(pdf_snapshot(cache, page)) {
        return Ok(());
    }
    for number in [page.saturating_add(1), page.saturating_sub(1)] {
        if serial.load(Ordering::Acquire) != request.serial {
            return Err("Preview cancelled");
        }
        if number == 0 || number > cache.pages || cache.images.contains_key(&number) {
            continue;
        }
        if let Ok(pixels) = load_pdf(path, number, request.width, request.serial, serial) {
            cache.images.insert(number, pixels);
            if !emit(pdf_snapshot(cache, page)) {
                break;
            }
        }
    }
    Ok(())
}

fn parse_pdf_page_count(output: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        let (label, value) = line.split_once(':')?;
        (label.trim() == "Pages")
            .then(|| value.trim().parse::<u32>().ok())
            .flatten()
            .filter(|count| *count > 0 && i32::try_from(*count).is_ok())
    })
}

fn pdf_page_count(path: &Path, request: u64, serial: &AtomicU64) -> Option<u32> {
    let scratch = ScratchDir::new().ok()?;
    let output = scratch.join("info.txt");
    for mut command in [Command::new("pdfinfo"), Command::new("mutool")] {
        if command.get_program() == "mutool" {
            command.arg("info");
        }
        command.arg(path);
        if run_stdout(
            command,
            &output,
            64 * 1024,
            RENDER_TIMEOUT,
            request,
            serial,
            "PDF metadata tool unavailable",
            "Cannot read PDF page count",
        )
        .is_ok()
        {
            let bytes = read_output(&output, 64 * 1024).ok()?;
            if let Some(count) = parse_pdf_page_count(&String::from_utf8_lossy(&bytes)) {
                return Some(count);
            }
        }
        if serial.load(Ordering::Acquire) != request {
            return None;
        }
    }
    None
}

fn load_pdf(
    path: &Path,
    page: u32,
    width: u32,
    request: u64,
    serial: &AtomicU64,
) -> Result<Pixels, &'static str> {
    if fs::metadata(path).map_err(|_| "File is unavailable")?.len() > MAX_PDF_BYTES {
        return Err("PDF too large to preview");
    }
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare PDF preview")?;
    let prefix = scratch.join("page");
    let output = scratch.join("page.ppm");
    let mut poppler = Command::new("pdftoppm");
    let page = page.to_string();
    poppler.args(["-f", &page, "-l", &page, "-singlefile", "-scale-to-x"]);
    poppler.arg(width.to_string()).args(["-scale-to-y", "-1"]);
    poppler.arg(path).arg(&prefix).stdout(Stdio::null());
    let poppler_result = run_command(
        poppler,
        &output,
        MAX_RENDER_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        "Poppler unavailable",
        "Cannot render PDF",
    );
    if poppler_result.is_ok()
        && let Ok(pixels) =
            read_output(&output, MAX_RENDER_BYTES).and_then(|bytes| parse_ppm(&bytes))
    {
        return Ok(pixels);
    }
    if serial.load(Ordering::Acquire) != request {
        return Err("Preview cancelled");
    }
    let mut mupdf = Command::new("mutool");
    mupdf.args(["draw", "-q", "-F", "ppm", "-o"]);
    mupdf
        .arg(&output)
        .arg("-w")
        .arg(width.to_string())
        .args(["-m", "134217728"]);
    mupdf.arg(path).arg(&page).stdout(Stdio::null());
    if let Err(error) = run_command(
        mupdf,
        &output,
        MAX_RENDER_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        "Install Poppler or MuPDF to preview PDFs",
        "Cannot render PDF",
    ) {
        return if error == "Install Poppler or MuPDF to preview PDFs"
            && poppler_result != Err("Poppler unavailable")
        {
            Err(poppler_result.err().unwrap_or("Cannot render PDF"))
        } else {
            Err(error)
        };
    }
    parse_ppm(&read_output(&output, MAX_RENDER_BYTES)?)
}

fn parse_pam(bytes: &[u8]) -> Result<Pixels, &'static str> {
    if !bytes.starts_with(b"P7\n") {
        return Err("Invalid image output");
    }
    let end = bytes
        .windows(7)
        .position(|window| window == b"ENDHDR\n")
        .map(|index| index + 7)
        .ok_or("Invalid image output")?;
    if end > 256 {
        return Err("Invalid image output");
    }
    let header = std::str::from_utf8(&bytes[..end]).map_err(|_| "Invalid image output")?;
    let mut width = None;
    let mut height = None;
    let mut depth = None;
    let mut maxval = None;
    let mut tuple = None;
    for line in header.lines() {
        if let Some((key, value)) = line.split_once(' ') {
            match key {
                "WIDTH" => width = value.parse::<u32>().ok(),
                "HEIGHT" => height = value.parse::<u32>().ok(),
                "DEPTH" => depth = value.parse::<u32>().ok(),
                "MAXVAL" => maxval = value.parse::<u32>().ok(),
                "TUPLTYPE" => tuple = Some(value),
                _ => {}
            }
        }
    }
    if depth != Some(4) || maxval != Some(255) || tuple != Some("RGB_ALPHA") {
        return Err("Invalid image output");
    }
    pixels_from_rgba(
        width.ok_or("Invalid image output")?,
        height.ok_or("Invalid image output")?,
        &bytes[end..],
    )
}

fn ppm_token<'a>(bytes: &'a [u8], position: &mut usize) -> Option<&'a [u8]> {
    while *position < bytes.len() {
        match bytes[*position] {
            b'#' => {
                while *position < bytes.len() && bytes[*position] != b'\n' {
                    *position += 1;
                }
            }
            c if c.is_ascii_whitespace() => *position += 1,
            _ => break,
        }
    }
    let start = *position;
    while *position < bytes.len() && !bytes[*position].is_ascii_whitespace() {
        *position += 1;
    }
    (start < *position).then_some(&bytes[start..*position])
}

fn parse_ppm(bytes: &[u8]) -> Result<Pixels, &'static str> {
    let mut position = 0;
    if ppm_token(bytes, &mut position) != Some(&b"P6"[..]) {
        return Err("Invalid PDF image output");
    }
    let width =
        std::str::from_utf8(ppm_token(bytes, &mut position).ok_or("Invalid PDF image output")?)
            .map_err(|_| "Invalid PDF image output")?
            .parse::<u32>()
            .map_err(|_| "Invalid PDF image output")?;
    let height =
        std::str::from_utf8(ppm_token(bytes, &mut position).ok_or("Invalid PDF image output")?)
            .map_err(|_| "Invalid PDF image output")?
            .parse::<u32>()
            .map_err(|_| "Invalid PDF image output")?;
    if ppm_token(bytes, &mut position) != Some(&b"255"[..])
        || !bytes.get(position).is_some_and(u8::is_ascii_whitespace)
    {
        return Err("Invalid PDF image output");
    }
    if bytes[position] == b'\r' && bytes.get(position + 1) == Some(&b'\n') {
        position += 2;
    } else {
        position += 1;
    }
    pixels_from_rgb(width, height, &bytes[position..])
}

fn checked_pixel_count(
    width: u32,
    height: u32,
    channels: usize,
    length: usize,
) -> Result<(), &'static str> {
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err("Invalid preview dimensions");
    }
    let expected = usize::try_from(width).unwrap() * usize::try_from(height).unwrap() * channels;
    if length != expected {
        return Err("Invalid preview pixels");
    }
    Ok(())
}

fn pixels_from_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Pixels, &'static str> {
    checked_pixel_count(width, height, 4, rgba.len())?;
    Ok(SharedPixelBuffer::clone_from_slice(rgba, width, height))
}

fn pixels_from_rgb(width: u32, height: u32, rgb: &[u8]) -> Result<Pixels, &'static str> {
    checked_pixel_count(width, height, 3, rgb.len())?;
    let mut rgba = Vec::with_capacity(rgb.len() / 3 * 4);
    for pixel in rgb.chunks_exact(3) {
        rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], 255]);
    }
    pixels_from_rgba(width, height, &rgba)
}
const PACKAGE_TEXT_SCRIPT: &str = r"
import sys, zipfile, xml.etree.ElementTree as ET
path, kind = sys.argv[1:]
member = 'word/document.xml' if kind == 'docx' else 'content.xml'
with zipfile.ZipFile(path) as archive:
    info = archive.getinfo(member)
    if info.file_size > 8 * 1024 * 1024:
        raise ValueError('document XML too large')
    data = archive.read(member)
root = ET.fromstring(data)
word = '{http://schemas.openxmlformats.org/wordprocessingml/2006/main}'
odt = '{urn:oasis:names:tc:opendocument:xmlns:text:1.0}'
limit = 64 * 1024
output = bytearray()
truncated = False
def add(value):
    global truncated
    encoded = value.encode('utf-8')
    room = limit - len(output)
    if len(encoded) > room:
        output.extend(encoded[:room].decode('utf-8', 'ignore').encode('utf-8'))
        truncated = True
    else:
        output.extend(encoded)
for paragraph in root.iter():
    if kind == 'docx':
        if paragraph.tag != word + 'p':
            continue
        for node in paragraph.iter():
            if node.tag == word + 't': add(node.text or '')
            elif node.tag == word + 'tab': add('\t')
            elif node.tag in (word + 'br', word + 'cr'): add('\n')
            if truncated: break
    else:
        if paragraph.tag not in (odt + 'p', odt + 'h'):
            continue
        for node in paragraph.iter():
            if node.text: add(node.text)
            if node.tag == odt + 's':
                count = min(int(node.get(odt + 'c', '1')), 100)
                add(' ' * count)
            elif node.tag == odt + 'tab': add('\t')
            if node is not paragraph and node.tail: add(node.tail)
            if truncated: break
    add('\n')
    if truncated: break
if truncated: output.extend(b'\n... Preview limited to the first 64 KiB')
sys.stdout.buffer.write(bytes(output).strip())
";

fn load_audio(path: &Path, request: u64, serial: &AtomicU64) -> Result<Preview, &'static str> {
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare audio preview")?;
    let output = scratch.join("audio.json");
    let mut probe = Command::new("ffprobe");
    probe.args(["-v", "error", "-show_entries",
        "stream=codec_type,codec_name,sample_rate,channels:stream_disposition=attached_pic:format=duration:format_tags=title,artist,album", "-of", "json", "-i"]).arg(path);
    run_stdout(
        probe,
        &output,
        64 * 1024,
        RENDER_TIMEOUT,
        request,
        serial,
        "Install FFmpeg for audio previews",
        "Cannot inspect audio",
    )?;
    let metadata: serde_json::Value = serde_json::from_slice(&read_output(&output, 64 * 1024)?)
        .map_err(|_| "Cannot inspect audio")?;
    let streams = metadata["streams"]
        .as_array()
        .ok_or("Cannot inspect audio")?;
    let audio = streams
        .iter()
        .find(|stream| stream["codec_type"] == "audio")
        .ok_or("No audio stream")?;
    let mut details = String::new();
    for (key, label) in [("title", "Title"), ("artist", "Artist"), ("album", "Album")] {
        if let Some(value) = metadata["format"]["tags"][key].as_str() {
            let _ = writeln!(
                details,
                "{label}: {}",
                value
                    .chars()
                    .filter(|ch| !ch.is_control())
                    .take(160)
                    .collect::<String>()
            );
        }
    }
    if let Some(seconds) = metadata["format"]["duration"]
        .as_str()
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|value| value.is_finite() && *value >= 0.0)
    {
        let _ = writeln!(details, "Duration: {seconds:.1} s");
    }
    if let Some(codec) = audio["codec_name"].as_str() {
        let _ = writeln!(details, "Codec: {codec}");
    }
    if let Some(rate) = audio["sample_rate"].as_str() {
        let _ = writeln!(details, "Sample rate: {rate} Hz");
    }
    if let Some(channels) = audio["channels"].as_u64() {
        let _ = write!(details, "Channels: {channels}");
    }
    let mut pixels = tools::cached_thumbnail(path, 128);
    if pixels.is_none()
        && streams
            .iter()
            .any(|stream| stream["disposition"]["attached_pic"] == 1)
    {
        let output = scratch.join("cover.pam");
        let mut command = Command::new("ffmpeg");
        command
            .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
            .arg(path)
            .args([
                "-map",
                "0:v:0",
                "-an",
                "-frames:v",
                "1",
                "-vf",
                "scale=640:640:force_original_aspect_ratio=decrease",
                "-pix_fmt",
                "rgba",
                "-f",
                "image2pipe",
                "-vcodec",
                "pam",
                "pipe:1",
            ]);
        if run_stdout(
            command,
            &output,
            MAX_RENDER_BYTES,
            RENDER_TIMEOUT,
            request,
            serial,
            "Install FFmpeg for cover art",
            "Cannot decode cover art",
        )
        .is_ok()
        {
            pixels = read_output(&output, MAX_RENDER_BYTES)
                .and_then(|bytes| parse_pam(&bytes))
                .ok();
        }
    }
    Ok(Preview::Audio { pixels, details })
}

fn load_document(path: &Path, request: u64, serial: &AtomicU64) -> Result<Preview, &'static str> {
    if fs::metadata(path).map_err(|_| "File is unavailable")?.len() > MAX_DOCUMENT_BYTES {
        return Err("Document too large to preview");
    }
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if matches!(extension.as_str(), "doc" | "docx" | "odt")
        && let Ok(pixels) = load_embedded_document_thumbnail(path, request, serial)
    {
        return Ok(Preview::Image {
            pixels,
            details: path_details(path),
        });
    }
    if let Some(pixels) = render_document_page(path, request, serial) {
        return Ok(Preview::Image {
            pixels,
            details: path_details(path),
        });
    }
    if serial.load(Ordering::Acquire) != request {
        return Err("Document preview cancelled");
    }
    let text = match extension.as_str() {
        "docx" | "odt" => load_package_text(path, &extension, request, serial)?,
        "doc" | "rtf" => load_legacy_document_text(path, request, serial)?,
        _ => return Err("Document type is unsupported"),
    };
    if text.trim().is_empty() {
        return Err("No readable document text");
    }
    Ok(Preview::Text(text))
}

fn load_embedded_document_thumbnail(
    path: &Path,
    request: u64,
    serial: &AtomicU64,
) -> Result<Pixels, &'static str> {
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare document preview")?;
    let thumbnail = scratch.join("thumbnail.png");
    let mut command = Command::new("gsf-office-thumbnailer");
    command
        .arg("-i")
        .arg(path)
        .arg("-o")
        .arg(&thumbnail)
        .arg("-s")
        .arg(PREVIEW_SIDE.to_string())
        .stdout(Stdio::null());
    run_command(
        command,
        &thumbnail,
        MAX_RENDER_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        "Office thumbnailer unavailable",
        "No embedded document thumbnail",
    )?;
    let pixels = load_image(&thumbnail, PREVIEW_SIDE, request, serial)?.pixels;
    // Some document templates contain an empty placeholder thumbnail.
    // Prefer readable text to displaying a blank page for those files.
    let visible_pixels = pixels
        .as_bytes()
        .chunks_exact(4)
        .filter(|pixel| pixel[0] <= 245 || pixel[1] <= 245 || pixel[2] <= 245)
        .take(64)
        .count();
    if visible_pixels < 64 {
        return Err("Blank embedded document thumbnail");
    }
    Ok(pixels)
}

fn render_document_page(path: &Path, request: u64, serial: &AtomicU64) -> Option<Pixels> {
    let scratch = ScratchDir::new().ok()?;
    let output_dir = scratch.join("output");
    fs::create_dir(&output_dir).ok()?;
    let profile = format!("file://{}", scratch.join("profile").display());
    let mut pdf = output_dir.join(path.file_stem()?);
    pdf.set_extension("pdf");
    for executable in ["soffice", "libreoffice", "lowriter"] {
        let mut command = Command::new(executable);
        command.arg(format!("-env:UserInstallation={profile}"));
        command.args(["--headless", "--convert-to", "pdf", "--outdir"]);
        command.arg(&output_dir).arg(path).stdout(Stdio::null());
        if run_command(
            command,
            &pdf,
            MAX_PDF_BYTES,
            DOCUMENT_TIMEOUT,
            request,
            serial,
            "LibreOffice unavailable",
            "Cannot convert document",
        )
        .is_ok()
        {
            return load_pdf(&pdf, 1, 560, request, serial).ok();
        }
        if serial.load(Ordering::Acquire) != request {
            return None;
        }
    }
    None
}

fn load_package_text(
    path: &Path,
    extension: &str,
    request: u64,
    serial: &AtomicU64,
) -> Result<String, &'static str> {
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare document preview")?;
    let output = scratch.join("text.txt");
    let mut python = Command::new("python3");
    python.args(["-I", "-c", PACKAGE_TEXT_SCRIPT]);
    python.arg(path).arg(extension);
    let limit = u64::try_from(MAX_TEXT_BYTES + 128).unwrap();
    match run_stdout(
        python,
        &output,
        limit,
        DOCUMENT_TIMEOUT,
        request,
        serial,
        "Python 3 unavailable",
        "Cannot read document package",
    ) {
        Ok(()) => {
            let bytes = read_output(&output, limit)?;
            return String::from_utf8(bytes).map_err(|_| "Document text is not UTF-8");
        }
        Err("Preview cancelled") => return Err("Preview cancelled"),
        Err(_) => {}
    }
    // On smaller installations, unzip and libxml2 can still provide the text.
    let member = if extension == "docx" {
        "word/document.xml"
    } else {
        "content.xml"
    };
    let xml = scratch.join("document.xml");
    let mut unzip = Command::new("unzip");
    unzip.arg("-p").arg(path).arg(member);
    run_stdout(
        unzip,
        &xml,
        8 * 1024 * 1024,
        DOCUMENT_TIMEOUT,
        request,
        serial,
        "Install Python 3 or unzip and xmllint to preview DOCX/ODT files",
        "Cannot read document package",
    )?;
    let mut xmllint = Command::new("xmllint");
    xmllint.args(["--nonet", "--xpath", "string(//*[local-name()='body'])"]);
    xmllint.arg(&xml);
    run_stdout(
        xmllint,
        &output,
        8 * 1024 * 1024,
        DOCUMENT_TIMEOUT,
        request,
        serial,
        "Install Python 3 or unzip and xmllint to preview DOCX/ODT files",
        "Cannot read document XML",
    )?;
    let mut bytes = Vec::new();
    File::open(output)
        .map_err(|_| "Cannot read document text")?
        .take(u64::try_from(MAX_TEXT_BYTES + 1).unwrap())
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read document text")?;
    let truncated = bytes.len() > MAX_TEXT_BYTES;
    bytes.truncate(MAX_TEXT_BYTES);
    let valid = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.len(),
        Err(error) if truncated && error.error_len().is_none() => error.valid_up_to(),
        Err(_) => return Err("Document text is not UTF-8"),
    };
    bytes.truncate(valid);
    let mut text = String::from_utf8(bytes).map_err(|_| "Document text is not UTF-8")?;
    if truncated {
        text.push_str("\n... Preview limited to the first 64 KiB");
    }
    Ok(text)
}

fn load_legacy_document_text(
    path: &Path,
    request: u64,
    serial: &AtomicU64,
) -> Result<String, &'static str> {
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare document preview")?;
    let output = scratch.join("text.txt");
    let file = File::create(&output).map_err(|_| "Cannot prepare document preview")?;
    let mut command = Command::new("catdoc");
    command
        .args(["-d", "utf-8"])
        .arg(path)
        .stdout(Stdio::from(file))
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| "Install catdoc or LibreOffice to preview DOC/RTF files")?;
    let started = Instant::now();
    loop {
        if serial.load(Ordering::Acquire) != request || started.elapsed() > DOCUMENT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Document preview cancelled or timed out");
        }
        if fs::metadata(&output)
            .is_ok_and(|info| info.len() > u64::try_from(MAX_TEXT_BYTES + 1).unwrap())
        {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err("Cannot read document"),
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Cannot read document");
            }
        }
    }
    let mut bytes = Vec::new();
    File::open(output)
        .map_err(|_| "Cannot read document")?
        .take(u64::try_from(MAX_TEXT_BYTES + 1).unwrap())
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read document")?;
    let truncated = bytes.len() > MAX_TEXT_BYTES;
    bytes.truncate(MAX_TEXT_BYTES);
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if truncated {
        text.push_str("\n... Preview limited to the first 64 KiB");
    }
    Ok(text)
}

fn load_text(path: &Path) -> Result<String, &'static str> {
    let mut bytes = Vec::new();
    open_file(path)
        .map_err(|_| "Cannot open file")?
        .0
        .take(u64::try_from(MAX_TEXT_BYTES + 1).unwrap())
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read file")?;
    let truncated = bytes.len() > MAX_TEXT_BYTES;
    bytes.truncate(MAX_TEXT_BYTES);
    if bytes.contains(&0) {
        return Err("Binary file cannot be shown as text");
    }
    let valid = match std::str::from_utf8(&bytes) {
        Ok(_) => bytes.len(),
        Err(error) if truncated && error.error_len().is_none() => error.valid_up_to(),
        Err(_) => return Err("Text is not UTF-8"),
    };
    bytes.truncate(valid);
    let mut text = String::from_utf8(bytes).map_err(|_| "Text is not UTF-8")?;
    if truncated {
        text.push_str("\n\n... Preview limited to the first 64 KiB");
    }
    Ok(text)
}

#[cfg(test)]
pub fn make_pipe(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: a valid, NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
}

/// Give this test thread its own offscreen window of this size.
#[cfg(test)]
pub fn headless_window(width: u32, height: u32) {
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PlatformError, WindowAdapter};
    use std::rc::Rc;
    thread_local! { static WINDOW: Rc<MinimalSoftwareWindow> = MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer); }
    struct TestPlatform;
    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
            Ok(WINDOW.with(Rc::clone))
        }
    }
    // Tests share one process-wide platform; each test thread gets its own window.
    let _ = slint::platform::set_platform(Box::new(TestPlatform));
    WINDOW.with(|window| window.set_size(slint::PhysicalSize::new(width, height)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_text_reformats_when_theme_changes_and_preserves_wrap() {
        let light = text::prepare(
            "pub fn demo() {}",
            Path::new("demo.rs"),
            false,
            1,
            &AtomicU64::new(1),
        );
        let dark = text::prepare(
            "pub fn demo() {}",
            Path::new("demo.rs"),
            true,
            1,
            &AtomicU64::new(1),
        );
        let light_colors: Vec<_> = light.lines[0].tokens.iter().map(|t| t.color).collect();
        let dark_colors: Vec<_> = dark.lines[0].tokens.iter().map(|t| t.color).collect();
        assert_ne!(light_colors, dark_colors);

        let sheet_light = text::prepare(
            "ColA\tColB\n1\t2",
            Path::new("sheet.xlsx"),
            false,
            1,
            &AtomicU64::new(1),
        );
        let sheet_dark = text::prepare(
            "ColA\tColB\n1\t2",
            Path::new("sheet.xlsx"),
            true,
            1,
            &AtomicU64::new(1),
        );
        assert!(!sheet_light.wrap);
        assert_ne!(
            sheet_light.lines[0].tokens[0].color,
            sheet_dark.lines[0].tokens[0].color
        );
    }

    #[test]
    fn common_formats_are_classified() {
        for name in [
            "photo.BMP",
            "scan.tiff",
            "icon.ico",
            "drawing.svg",
            "image.heic",
        ] {
            assert!(matches!(kind(name), Kind::Raster | Kind::Svg), "{name}");
        }
        for name in [
            "notes.md",
            "data.csv",
            "src/main.rs",
            ".gitignore",
            ".env",
            "Dockerfile",
        ] {
            assert_eq!(kind(name), Kind::Text, "{name}");
        }
        for name in ["report.DOC", "report.docx", "letter.odt", "memo.rtf"] {
            assert_eq!(kind(name), Kind::Document, "{name}");
        }
        assert_eq!(kind("report.PDF"), Kind::Pdf);
        assert_eq!(kind("sheet.xlsx"), Kind::Spreadsheet);
        assert_eq!(kind("sheet.ods"), Kind::Spreadsheet);
        for name in ["track.mp3", "track.flac", "track.opus"] {
            assert_eq!(kind(name), Kind::Audio);
        }
        for name in [
            "clip.MP4",
            "clip.mkv",
            "clip.webm",
            "clip.mov",
            "clip.avi",
            "clip.m2ts",
        ] {
            assert_eq!(kind(name), Kind::Video, "{name}");
        }
        assert_eq!(kind("archive.zip"), Kind::Archive);
        assert_eq!(kind("archive.tar.gz"), Kind::Archive);
        assert_eq!(kind("program.bin"), Kind::Unsupported);
    }

    #[test]
    fn video_probe_bounds_dimensions_and_handles_rotation_and_bad_duration() {
        let info = parse_video_info(
            "width=1920\nheight=1080\nduration=N/A\nrotation=-90\nduration=61.5\n",
        )
        .unwrap();
        assert_eq!((info.width, info.height), (360, 640));
        assert_eq!(info.source, (1080, 1920));
        assert_eq!(format_duration(info.duration), "1:02");
        assert_eq!(format_duration(3_725.0), "1:02:05");
        let positions = sample_positions(info.duration, 1234);
        assert!(
            positions
                .iter()
                .all(|position| *position >= 0.0 && *position < info.duration)
        );
        for (index, position) in positions.iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let start = index as f32 * info.duration * 0.98 / VIDEO_FRAMES_F32;
            #[allow(clippy::cast_precision_loss)]
            let end = (index + 1) as f32 * info.duration * 0.98 / VIDEO_FRAMES_F32;
            assert!(*position >= start && *position < end);
        }
        assert!(
            positions
                .iter()
                .zip(sample_positions(info.duration, 5678))
                .any(|(first, second)| (first - second).abs() > 0.001)
        );
        for duration in ["N/A", "NaN", "inf", "-1", "0"] {
            assert!(
                parse_video_info(&format!("width=1920\nheight=1080\nduration={duration}\n"))
                    .is_err()
            );
        }
        assert!(parse_video_info("width=10000\nheight=10000\nduration=2\n").is_err());
        assert!(parse_video_info("duration=2\n").is_err());
    }

    #[test]
    fn ffmpeg_video_samples_five_frames_loops_and_cancels() {
        if Command::new("ffmpeg").arg("-version").output().is_err()
            || Command::new("ffprobe").arg("-version").output().is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two colors.mkv");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=red:s=32x24:r=12:d=1",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=blue:s=32x24:r=12:d=1",
                    "-filter_complex",
                    "[0:v][1:v]concat=n=2:v=1:a=0",
                    "-c:v",
                    "ffv1",
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let serial = AtomicU64::new(1);
        let mut request = Request {
            path: path.to_string_lossy().into_owned(),
            page: 1,
            serial: 1,
            width: 300,
            dark: false,
            preserve_wrap: false,
        };
        let mut seen = Vec::new();
        let mut poster_seen = false;
        cycle_video_frames(&request, &serial, |preview| {
            if let Preview::Image { pixels, details } = preview {
                assert!(details.starts_with("32 × 24 · MKV · "), "{details}");
                assert!(seen.is_empty());
                assert!(!poster_seen);
                assert_eq!((pixels.width(), pixels.height()), (32, 24));
                assert!(pixels.as_bytes()[0] > pixels.as_bytes()[2]);
                poster_seen = true;
                return true;
            }
            let Preview::Video {
                pixels,
                frame,
                details,
            } = preview
            else {
                panic!("video expected")
            };
            assert!(details.starts_with("32 × 24 · 0:02 · MKV · "), "{details}");
            assert!(
                poster_seen,
                "first frame must appear before seeking for samples"
            );
            assert_eq!((pixels.width(), pixels.height()), (32, 24));
            seen.push((frame, pixels.as_bytes()[0] > pixels.as_bytes()[2]));
            seen.len() < 6
        })
        .unwrap();
        assert!(poster_seen);
        assert_eq!(
            seen.iter().map(|(frame, _)| *frame).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4, 0]
        );
        assert_eq!(seen[0].1, seen[5].1);
        assert!(seen.iter().any(|(_, red)| *red));
        assert!(seen.iter().any(|(_, red)| !*red));

        let started = Instant::now();
        assert_eq!(
            cycle_video_frames(&request, &serial, |_| {
                serial.store(2, Ordering::Release);
                true
            })
            .unwrap_err(),
            "Preview cancelled"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        request.serial = 2;
        request.path = dir.path().join("broken.mp4").to_string_lossy().into_owned();
        fs::write(&request.path, b"invalid video").unwrap();
        assert!(
            cycle_video_frames(&request, &serial, |_| panic!(
                "broken video cannot produce frames"
            ))
            .is_err()
        );
    }

    #[test]
    fn audio_metadata_is_visible_without_decoding_audio() {
        if !tools::available(std::ffi::OsStr::new("ffmpeg"))
            || !tools::available(std::ffi::OsStr::new("ffprobe"))
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("track.wav");
        assert!(
            Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=0.05",
                    "-metadata",
                    "title=Test track"
                ])
                .arg(&path)
                .status()
                .unwrap()
                .success()
        );
        let Preview::Audio { pixels, details } = load_audio(&path, 1, &AtomicU64::new(1)).unwrap()
        else {
            panic!("audio expected")
        };
        assert!(pixels.is_none());
        assert!(details.contains("Title: Test track"));
        assert!(details.contains("44100 Hz"));
        assert!(load_audio(&path, 1, &AtomicU64::new(2)).is_err());
    }

    #[test]
    fn image_output_parsers_enforce_shape_and_preserve_color() {
        let pam = b"P7\nWIDTH 2\nHEIGHT 1\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n\x14\x28\x3c\xff\x01\x02\x03\x80";
        let pixels = parse_pam(pam).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (2, 1));
        assert_eq!(pixels.as_bytes(), &[20, 40, 60, 255, 1, 2, 3, 128]);
        let ppm = b"P6\n# comment\n2 1\n255\n\x14\x28\x3c\x01\x02\x03";
        let pixels = parse_ppm(ppm).unwrap();
        assert_eq!(pixels.as_bytes(), &[20, 40, 60, 255, 1, 2, 3, 255]);
        assert!(parse_pam(&pam[..pam.len() - 1]).is_err());
        assert!(parse_ppm(&ppm[..ppm.len() - 1]).is_err());
    }

    #[test]
    fn pdf_page_navigation_renders_distinct_pages() {
        use std::io::Write;
        assert_eq!(parse_pdf_page_count("Title: Demo\nPages: 2\n"), Some(2));
        assert_eq!(parse_pdf_page_count("Pages: 0\n"), None);
        if Command::new("pdfinfo").arg("-v").output().is_err()
            || Command::new("pdftoppm").arg("-v").output().is_err()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("two-pages.pdf");
        let red = "1 0 0 rg 0 0 100 100 re f\n";
        let blue = "0 0 1 rg 0 0 100 100 re f\n";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{red}endstream", red.len()),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 6 0 R >>".to_string(),
            format!("<< /Length {} >>\nstream\n{blue}endstream", blue.len()),
        ];
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0];
        for (index, object) in objects.iter().enumerate() {
            offsets.push(pdf.len());
            write!(&mut pdf, "{} 0 obj\n{object}\nendobj\n", index + 1).unwrap();
        }
        let xref = pdf.len();
        write!(&mut pdf, "xref\n0 7\n0000000000 65535 f \n").unwrap();
        for offset in offsets.iter().skip(1) {
            writeln!(&mut pdf, "{offset:010} 00000 n ").unwrap();
        }
        write!(
            &mut pdf,
            "trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .unwrap();
        fs::write(&path, pdf).unwrap();
        let serial = AtomicU64::new(1);
        assert_eq!(pdf_page_count(&path, 1, &serial), Some(2));
        let first = load_pdf(&path, 1, 320, 1, &serial).unwrap();
        let second = load_pdf(&path, 2, 320, 1, &serial).unwrap();
        let center = |pixels: &Pixels| {
            let offset = ((pixels.height() / 2 * pixels.width() + pixels.width() / 2) * 4) as usize;
            pixels.as_bytes()[offset..offset + 3].to_vec()
        };
        assert_eq!(center(&first), [255, 0, 0]);
        assert_eq!(center(&second), [0, 0, 255]);
        let fitted = load_pdf(&path, 2, 560, 1, &serial).unwrap();
        assert_eq!((fitted.width(), fitted.height()), (560, 560));
        assert_eq!(center(&fitted), [0, 0, 255]);
        let mut cache = PdfCache::default();
        let mut request = Request {
            path: path.to_string_lossy().into_owned(),
            page: 1,
            serial: 1,
            width: 248,
            dark: false,
            preserve_wrap: false,
        };
        stream_pdf_preview(&request, &serial, &mut cache, |preview| {
            let Preview::Pdf { current, next, .. } = preview else {
                panic!("PDF expected")
            };
            assert_eq!(current.width(), 248);
            assert!(
                next.is_none(),
                "visible page must arrive before adjacent pages"
            );
            false
        })
        .unwrap();
        assert_eq!(cache.images.len(), 1);
        request.width = 548;
        stream_pdf_preview(&request, &serial, &mut cache, |preview| {
            let Preview::Pdf { current, .. } = preview else {
                panic!("PDF expected")
            };
            assert_eq!(current.width(), 548);
            serial.store(2, Ordering::Release);
            true
        })
        .unwrap_err();
        request.serial = 2;
        request.width = 548;
        fs::write(&path, b"invalid PDF changed on disk").unwrap();
        assert!(
            stream_pdf_preview(&request, &serial, &mut cache, |_| panic!(
                "must invalidate stale cached page"
            ))
            .is_err()
        );
    }

    #[test]
    fn docx_text_uses_installed_python_without_a_rust_parser() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.docx");
        let script = r#"import sys, zipfile
xml = '<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>A &amp; B</w:t></w:r></w:p><w:p><w:r><w:t>Next</w:t></w:r></w:p></w:body></w:document>'
with zipfile.ZipFile(sys.argv[1], 'w') as archive: archive.writestr('word/document.xml', xml)
"#;
        let status = Command::new("python3")
            .args(["-I", "-c", script])
            .arg(&path)
            .status();
        let Ok(status) = status else { return };
        assert!(status.success());
        let serial = AtomicU64::new(1);
        assert_eq!(
            load_package_text(&path, "docx", 1, &serial).unwrap(),
            "A & B\nNext"
        );
    }

    #[test]
    fn a_pipe_in_place_of_a_file_does_not_block_reading() {
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("photo.png");
        make_pipe(&pipe);
        let link = dir.path().join("link.png");
        std::os::unix::fs::symlink(&pipe, &link).unwrap();
        let (send, receive) = mpsc::channel();
        let paths = [pipe, link, "/dev/null".into(), dir.path().into()];
        // These run after the check of the file type, which it may have passed.
        std::thread::spawn(move || {
            for path in paths {
                let serial = AtomicU64::new(1);
                let raster = raster::load(&path, PREVIEW_SIDE, 1, &serial).err();
                let _ = send.send((
                    read_output(&path, 100).err(),
                    load_text(&path).err(),
                    raster,
                ));
            }
        });
        for _ in 0..4 {
            assert_eq!(
                receive.recv_timeout(Duration::from_secs(20)),
                Ok((
                    Some("Cannot read preview"),
                    Some("Cannot open file"),
                    Some("Cannot read preview")
                ))
            );
        }
    }

    #[test]
    fn text_preview_is_bounded_and_rejects_binary() {
        let dir = tempfile::tempdir().unwrap();
        let text = dir.path().join("large.txt");
        fs::write(&text, "é".repeat(40_000)).unwrap();
        let preview = load_text(&text).unwrap();
        assert!(preview.contains("Preview limited to the first 64 KiB"));
        assert!(preview.len() < MAX_TEXT_BYTES + 64);
        let binary = dir.path().join("bad.txt");
        fs::write(&binary, b"ab\0cd").unwrap();
        assert_eq!(
            load_text(&binary),
            Err("Binary file cannot be shown as text")
        );
    }

    fn preview_row(name: &str, folder: &str) -> slint::ModelRc<slint::StandardListViewItem> {
        let item = |text: &str| {
            let mut item = slint::StandardListViewItem::default();
            item.text = text.into();
            item
        };
        slint::ModelRc::new(slint::VecModel::from(vec![
            item(name),
            item(folder),
            item(""),
            item(""),
        ]))
    }

    #[test]
    fn long_text_preview_renders_with_the_software_renderer() {
        headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![
            preview_row("notes.txt", "/tmp"),
        ])));
        ui.set_selected(0);
        ui.show().unwrap();
        let lines = (1..=5_000).fold(String::new(), |mut text, line| {
            text.push_str(&line.to_string());
            text.push('\n');
            text
        });
        ui.set_preview_text(text::model(
            text::prepare(&lines, Path::new("notes.txt"), false, 1, &AtomicU64::new(1)).lines,
        ));
        ui.set_preview_text_ready(true);
        // Before chunking, one Text item exceeded the renderer's i16 coordinates.
        let _ = ui.window().take_snapshot().unwrap();
        for _ in 0..20 {
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition { x: 750.0, y: 300.0 },
                    delta_x: 0.0,
                    delta_y: -20_000.0,
                });
            let _ = ui.window().take_snapshot().unwrap();
        }
    }

    #[test]
    fn code_preview_scrolls_horizontally_and_keeps_keyboard_focus() {
        use slint::platform::{PointerEventButton, WindowEvent};
        headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![
            preview_row("code.rs", "/tmp"),
            preview_row("other.rs", "/tmp"),
        ])));
        ui.set_selected(0);
        ui.on_shortcut_action(|key, _, _, _, _| {
            if key == slint::SharedString::from(slint::platform::Key::DownArrow) {
                "down".into()
            } else {
                "".into()
            }
        });
        let contents = (0..100)
            .map(|index| {
                format!(
                    "let value_{index} = \"{}\";",
                    "long source line ".repeat(12)
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        let text = text::prepare(
            &contents,
            Path::new("code.rs"),
            false,
            1,
            &AtomicU64::new(1),
        );
        ui.set_preview_font_family(text.font.into());
        ui.set_preview_text_columns(text.columns);
        ui.set_preview_text(text::model(text.lines));
        ui.set_preview_wrap(false);
        ui.set_preview_text_ready(true);
        ui.show().unwrap();
        let _ = ui.window().take_snapshot().unwrap();
        let _ = ui.window().take_snapshot().unwrap();
        assert!(
            ui.get_preview_text_content_width() > 1_000.0,
            "columns={}, glyph={}, content={}",
            ui.get_preview_text_columns(),
            ui.get_preview_character_width(),
            ui.get_preview_text_content_width()
        );
        let position = slint::LogicalPosition::new(750.0, 300.0);
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: PointerEventButton::Left,
        });
        assert!(ui.get_preview_text_has_focus());
        for key in [
            slint::platform::Key::RightArrow,
            slint::platform::Key::DownArrow,
        ] {
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        }
        let _ = ui.window().take_snapshot().unwrap();
        assert!(ui.get_preview_text_scroll_x() < 0.0);
        assert!(ui.get_preview_text_scroll_y() < 0.0);
        assert_eq!(
            ui.get_selected(),
            0,
            "preview navigation must not move the selected result"
        );
    }

    /// Show `lines`, search for the text of the line numbered `matching`, and
    /// check that it ends up in view.
    fn assert_match_is_scrolled_into_view(lines: &[String], matching: i32) {
        headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        connect(&ui);
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![
            preview_row("notes.txt", "/tmp"),
        ])));
        ui.set_selected(0);
        ui.show().unwrap();
        let _ = ui.window().take_snapshot().unwrap();
        let contents = lines.join("\n");
        let text = text::prepare(
            &contents,
            Path::new("notes.txt"),
            false,
            1,
            &AtomicU64::new(1),
        );
        ui.set_preview_copy_text(text.source.into());
        ui.set_preview_text(text::model(text.lines));
        ui.set_preview_text_ready(true);
        let tinted = |ui: &crate::AppWindow| {
            let shot = ui.window().take_snapshot().unwrap();
            // The match's tint is the only yellow area of the preview pane.
            shot.as_slice()
                .chunks(900)
                .map(|row| &row[620..880])
                .enumerate()
                .skip(120)
                .find(|(_, row)| row.iter().filter(|p| p.r > p.b.saturating_add(25)).count() > 100)
                .map(|(y, _)| y)
        };
        assert_eq!(tinted(&ui), None);
        // Editing the query is enough; the file stays selected.
        ui.set_query_text("content:needle".into());
        for _ in 0..30 {
            slint::platform::update_timers_and_animations();
            let _ = ui.window().take_snapshot().unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(ui.get_preview_match_line(), matching);
        // A third of the way down the pane, unless the text ends before that.
        let (top, height) = (ui.get_preview_text_top(), ui.get_preview_text_height());
        let wanted = if lines.len() - usize::try_from(matching).unwrap() < 50 {
            top..top + height
        } else {
            let third = top + height / 3.0;
            third - 3.0..third + 3.0
        };
        assert!(
            tinted(&ui).is_some_and(|y| wanted.contains(&f32::from(u16::try_from(y).unwrap()))),
            "line {matching} is misplaced at {:?}, not in {wanted:?}, after scrolling to {}",
            tinted(&ui),
            ui.get_preview_text_scroll_y()
        );
        ui.set_query_text("notes".into());
        slint::platform::update_timers_and_animations();
        assert_eq!(ui.get_preview_match_line(), 0);
    }

    #[test]
    fn content_match_is_scrolled_into_view_between_wrapped_lines() {
        // Paragraphs of very different heights around the match.
        let lines: Vec<_> = (1..=300)
            .map(|line| match line {
                200 => "the needle".to_string(),
                _ => "some words ".repeat(line * 7 % 40),
            })
            .collect();
        assert_match_is_scrolled_into_view(&lines, 200);
    }

    #[test]
    fn content_match_is_scrolled_into_view_after_clustered_long_lines() {
        // The average row height says little about where the match is: short
        // lines, then paragraphs about as tall as the pane right before it.
        for (matching, total) in [(200, 300), (200, 200), (8, 300)] {
            let lines: Vec<_> = (1..=total)
                .map(|line| match matching - line {
                    0 => "the needle".to_string(),
                    1..=6 => "some words ".repeat(90),
                    _ => "short".to_string(),
                })
                .collect();
            assert_match_is_scrolled_into_view(&lines, matching);
        }
    }

    #[test]
    fn deep_pdf_pages_render_with_the_software_renderer() {
        headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![
            preview_row("report.pdf", "/tmp"),
        ])));
        ui.set_selected(0);
        ui.set_preview_pdf_active(true);
        ui.set_preview_pdf_pages(1_000);
        ui.show().unwrap();
        let _ = ui.window().take_snapshot().unwrap();
        for _ in 0..40 {
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                    position: slint::LogicalPosition { x: 750.0, y: 300.0 },
                    delta_x: 0.0,
                    delta_y: -20_000.0,
                });
            ui.set_preview_pdf_page(ui.get_preview_pdf_page() + 40);
            let _ = ui.window().take_snapshot().unwrap();
        }
    }

    #[test]
    fn divider_drag_resizes_and_window_shrink_clamps_the_pane() {
        use slint::LogicalPosition;
        use slint::platform::{PointerEventButton, WindowEvent};
        headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        ui.show().unwrap();
        let _ = ui.window().take_snapshot().unwrap();
        let position = |x| LogicalPosition { x, y: 260.0 };
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: position(596.0),
            button: PointerEventButton::Left,
        });
        for x in [580.0, 560.0, 540.0, 520.0, 500.0, 480.0] {
            ui.window().dispatch_event(WindowEvent::PointerMoved {
                position: position(x),
            });
        }
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: position(480.0),
            button: PointerEventButton::Left,
        });
        assert!(ui.get_preview_width() > 300.0);
        headless_window(560, 580);
        let _ = ui.window().take_snapshot().unwrap();
        assert!(ui.get_preview_width() <= 340.0);
        assert!(ui.get_preview_width() >= 220.0);
        // The chosen width is only set aside while the window is narrow.
        headless_window(900, 580);
        let _ = ui.window().take_snapshot().unwrap();
        assert!(ui.get_preview_width() > 400.0);
    }
}
