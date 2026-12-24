//! In-process decoding for common raster formats: no subprocess and no scratch files.
use super::{
    AtomicU64, MAX_IMAGE_BYTES, MAX_PIXELS, MAX_SIDE, Ordering, Path, Pixels, io, pixels_from_rgba,
    read_output, scaled_dimensions,
};
use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use std::io::{BufReader, Cursor, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Decoder memory, enough for `MAX_PIXELS` at 16 bits per channel.
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;

pub(super) struct Raster {
    pub pixels: Pixels,
    /// Size of the source image as displayed, before downscaling.
    pub width: u32,
    pub height: u32,
    pub format: &'static str,
}

/// Stops a decode at its next read once another file is selected.
struct Cancellable<'a> {
    bytes: Cursor<Vec<u8>>,
    request: u64,
    serial: &'a AtomicU64,
}

impl Read for Cancellable<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.serial.load(Ordering::Acquire) != self.request {
            return Err(io::Error::other("Preview cancelled"));
        }
        self.bytes.read(buffer)
    }
}

impl Seek for Cancellable<'_> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(position)
    }
}

/// Scaled down to fit `side`. `Ok(None)` means the image needs an external tool.
pub(super) fn load(
    path: &Path,
    side: u32,
    request: u64,
    serial: &AtomicU64,
) -> Result<Option<Raster>, &'static str> {
    let bytes = read_output(path, MAX_IMAGE_BYTES)?;
    // External tools isolate crashes on malformed files; keep the worker alive here too.
    let result = catch_unwind(AssertUnwindSafe(|| decode(bytes, side, request, serial)));
    if serial.load(Ordering::Acquire) != request {
        return Err("Preview cancelled");
    }
    result.unwrap_or(Ok(None))
}

fn decode(
    bytes: Vec<u8>,
    side: u32,
    request: u64,
    serial: &AtomicU64,
) -> Result<Option<Raster>, &'static str> {
    let source = Cancellable {
        bytes: Cursor::new(bytes),
        request,
        serial,
    };
    let Ok(mut reader) = ImageReader::new(BufReader::new(source)).with_guessed_format() else {
        return Ok(None);
    };
    let format = match reader.format() {
        Some(ImageFormat::Png) => "PNG",
        Some(ImageFormat::Jpeg) => "JPEG",
        Some(ImageFormat::Gif) => "GIF",
        Some(ImageFormat::WebP) => "WebP",
        Some(ImageFormat::Bmp) => "BMP",
        _ => return Ok(None),
    };
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let Ok(mut decoder) = reader.into_decoder() else {
        return Ok(None);
    };
    let (mut width, mut height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Ok(None);
    }
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("Image dimensions too large to preview");
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let Ok(mut image) = DynamicImage::from_decoder(decoder) else {
        return Ok(None);
    };
    let scaled = scaled_dimensions(width, height, side);
    if scaled != (width, height) {
        image = image.thumbnail_exact(scaled.0, scaled.1);
    }
    image.apply_orientation(orientation);
    if matches!(
        orientation,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    ) {
        std::mem::swap(&mut width, &mut height);
    }
    let image = image.into_rgba8();
    Ok(Some(Raster {
        pixels: pixels_from_rgba(image.width(), image.height(), image.as_raw())?,
        width,
        height,
        format,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::{PREVIEW_SIDE, fs};

    #[test]
    fn common_formats_decode_in_process_and_downscale() {
        let dir = tempfile::tempdir().unwrap();
        let serial = AtomicU64::new(1);
        let source = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
            1920,
            1080,
            image::Rgb([200, 40, 60]),
        ));
        for (extension, format) in [
            ("png", "PNG"),
            ("jpg", "JPEG"),
            ("gif", "GIF"),
            ("webp", "WebP"),
            ("bmp", "BMP"),
        ] {
            let path = dir.path().join(format!("photo.{extension}"));
            source.save(&path).unwrap();
            // The contents decide the format, not the name.
            let renamed = dir.path().join("renamed.png");
            fs::rename(&path, &renamed).unwrap();
            let raster = load(&renamed, PREVIEW_SIDE, 1, &serial).unwrap().unwrap();
            assert_eq!((raster.width, raster.height), (1920, 1080));
            assert_eq!((raster.pixels.width(), raster.pixels.height()), (1200, 675));
            assert_eq!(raster.format, format);
            for (actual, expected) in raster.pixels.as_bytes()[..4].iter().zip([200, 40, 60, 255]) {
                assert!(actual.abs_diff(expected) < 8, "{format}");
            }
        }
    }

    #[test]
    fn jpeg_orientation_is_applied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("portrait.jpg");
        // Left half red, right half blue; stored rotated by 90 degrees.
        let source = image::RgbImage::from_fn(64, 32, |x, _| {
            image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] })
        });
        source.save(&path).unwrap();
        let mut bytes = fs::read(&path).unwrap();
        let exif = b"\xff\xe1\x00\x22Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        bytes.splice(2..2, exif.iter().copied());
        fs::write(&path, bytes).unwrap();
        let raster = load(&path, PREVIEW_SIDE, 1, &AtomicU64::new(1))
            .unwrap()
            .unwrap();
        assert_eq!((raster.width, raster.height), (32, 64));
        assert_eq!((raster.pixels.width(), raster.pixels.height()), (32, 64));
        let bytes = raster.pixels.as_bytes();
        assert!(bytes[0] > 200, "red on top");
        assert!(bytes[bytes.len() - 2] > 200, "blue at the bottom");
    }

    #[test]
    fn limits_unknown_formats_damage_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let serial = AtomicU64::new(1);
        let path = dir.path().join("wide.png");
        image::GrayImage::new(MAX_SIDE + 1, 1).save(&path).unwrap();
        assert_eq!(
            load(&path, PREVIEW_SIDE, 1, &serial).err(),
            Some("Image dimensions too large to preview")
        );
        fs::write(&path, b"not an image").unwrap();
        assert!(load(&path, PREVIEW_SIDE, 1, &serial).unwrap().is_none());
        image::GrayImage::new(40, 40).save(&path).unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        assert!(load(&path, PREVIEW_SIDE, 1, &serial).unwrap().is_none());
        fs::write(&path, bytes).unwrap();
        assert_eq!(
            load(&path, PREVIEW_SIDE, 1, &AtomicU64::new(2)).err(),
            Some("Preview cancelled")
        );
    }

    /// `cargo test -p toge-ui --release preview_latency -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    #[allow(clippy::cast_possible_truncation, reason = "wrapping test pattern")]
    fn preview_latency() {
        use crate::preview::{Key, Preview, PreviewCache, Request, ScratchDir, load_image_ffmpeg};
        use std::time::{Duration, Instant};
        fn median(mut run: impl FnMut()) -> Duration {
            let mut times = [Duration::ZERO; 9].map(|_| {
                let started = Instant::now();
                run();
                started.elapsed()
            });
            times.sort();
            times[4]
        }
        let dir = tempfile::tempdir().unwrap();
        let serial = AtomicU64::new(1);
        for (width, height) in [(1920, 1080), (5472, 3648)] {
            let source = image::RgbImage::from_fn(width, height, |x, y| {
                image::Rgb([(x / 8) as u8, (y / 8) as u8, (x * y / 997) as u8])
            });
            for name in ["photo.jpg", "photo.png", "photo.webp"] {
                let path = dir.path().join(name);
                source.save(&path).unwrap();
                let external = median(|| {
                    let scratch = ScratchDir::new().unwrap();
                    load_image_ffmpeg(&path, PREVIEW_SIDE, &scratch, 1, &serial).unwrap();
                });
                let internal = median(|| {
                    load(&path, PREVIEW_SIDE, 1, &serial).unwrap().unwrap();
                });
                let request = Request {
                    path: path.to_string_lossy().into_owned(),
                    page: 1,
                    serial: 1,
                    width: 300,
                    dark: false,
                    preserve_wrap: false,
                };
                let mut cache = PreviewCache::default();
                cache.insert(
                    Key::new(&request).unwrap(),
                    Preview::Image {
                        pixels: load(&path, PREVIEW_SIDE, 1, &serial)
                            .unwrap()
                            .unwrap()
                            .pixels,
                        details: String::new(),
                    },
                );
                let cached = median(|| {
                    let key = Key::new(&request);
                    assert!(cache.find(&request.path, key.as_ref()).is_some());
                });
                println!(
                    "{width}x{height} {name}: ffmpeg {external:?}, in-process {internal:?}, cached {cached:?}"
                );
            }
        }
    }
}
