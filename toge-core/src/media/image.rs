//! Dimensions of images.

use super::MediaInfo;
use super::source::Source;
use std::io::{Read, Seek};

/// How much of an SVG file is searched for its root element, in bytes.
const SVG_HEAD: u64 = 64 * 1024;

/// Whether an EXIF orientation shows the picture turned by a quarter.
fn turned(orientation: u64) -> bool {
    (5..=8).contains(&orientation)
}

pub(super) fn png<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    if &source.array::<4>(12)? != b"IHDR" {
        return None;
    }
    let (width, height) = (source.u32_be(16)?, source.u32_be(20)?);
    info.set_dimensions(width.into(), height.into());
    Some(())
}

pub(super) fn gif<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    let (width, height) = (source.u16_le(6)?, source.u16_le(8)?);
    info.set_dimensions(width.into(), height.into());
    Some(())
}

pub(super) fn bmp<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    let (width, height) = if source.u32_le(14)? == 12 {
        (source.u16_le(18)?.into(), source.u16_le(20)?.into())
    } else {
        // Images stored from top to bottom have a negative height.
        let signed = |value: u32| value.cast_signed().unsigned_abs();
        (signed(source.u32_le(18)?), signed(source.u32_le(22)?))
    };
    info.set_dimensions(width.into(), height.into());
    Some(())
}

pub(super) fn webp<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    let u24 = |bytes: &[u8]| u64::from(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0]));
    let (width, height) = match &source.array::<4>(12)? {
        b"VP8X" => {
            let size = source.array::<6>(24)?;
            (u24(&size[..3]) + 1, u24(&size[3..]) + 1)
        }
        b"VP8L" => {
            let [0x2F, size @ ..] = source.array::<5>(20)? else {
                return None;
            };
            let size = u32::from_le_bytes(size);
            (
                u64::from(size & 0x3FFF) + 1,
                u64::from((size >> 14) & 0x3FFF) + 1,
            )
        }
        b"VP8 " => {
            let [0x9D, 0x01, 0x2A, w0, w1, h0, h1] = source.array::<7>(23)? else {
                return None;
            };
            // The upper two bits are a scaling hint.
            let size = |low, high| u64::from(u16::from_le_bytes([low, high]) & 0x3FFF);
            (size(w0, w1), size(h0, h1))
        }
        _ => return None,
    };
    info.set_dimensions(width, height);
    Some(())
}

pub(super) fn jpeg<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    let mut at = 2;
    let mut sideways = false;
    loop {
        if source.u8(at)? != 0xFF {
            return None;
        }
        let marker = source.u8(at + 1)?;
        match marker {
            // Fill bytes may come before a marker.
            0xFF => {
                at += 1;
                continue;
            }
            // Markers without a segment.
            0x01 | 0xD0..=0xD8 => {
                at += 2;
                continue;
            }
            // Image data or the end of the image came first.
            0xD9 | 0xDA => return None,
            _ => {}
        }
        let length = u64::from(source.u16_be(at + 2)?);
        let segment = at + 4;
        match marker {
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                let (height, width) = (source.u16_be(segment + 1)?, source.u16_be(segment + 3)?);
                let (width, height) = if sideways {
                    (height, width)
                } else {
                    (width, height)
                };
                info.set_dimensions(width.into(), height.into());
                return Some(());
            }
            0xE1 if length > 16 && source.array(segment) == Some(*b"Exif\0\0") => {
                if let Some(Directory {
                    orientation: Some(orientation),
                    ..
                }) = directory(source, segment + 6)
                {
                    sideways = turned(orientation);
                }
            }
            _ => {}
        }
        // The length counts its own two bytes.
        at += 2 + length.max(2);
    }
}

pub(super) fn tiff<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    let found = directory(source, 0)?;
    let (width, height) = (found.width?, found.height?);
    if found.orientation.is_some_and(turned) {
        info.set_dimensions(height, width);
    } else {
        info.set_dimensions(width, height);
    }
    Some(())
}

#[derive(Default)]
struct Directory {
    width: Option<u64>,
    height: Option<u64>,
    orientation: Option<u64>,
}

/// The first image file directory of the TIFF data at `base`, which EXIF uses too.
fn directory<R: Read + Seek>(source: &mut Source<R>, base: u64) -> Option<Directory> {
    let big_endian = match &source.array::<4>(base)? {
        [b'M', b'M', 0, 42] => true,
        [b'I', b'I', 42, 0] => false,
        _ => return None,
    };
    let u16_at = |source: &mut Source<R>, at| {
        if big_endian {
            source.u16_be(at)
        } else {
            source.u16_le(at)
        }
    };
    let u32_at = |source: &mut Source<R>, at| {
        if big_endian {
            source.u32_be(at)
        } else {
            source.u32_le(at)
        }
    };
    let start = base + u64::from(u32_at(source, base + 4)?);
    let count = u64::from(u16_at(source, start)?);
    let mut found = Directory::default();
    for entry in (0..count).map(|number| start + 2 + number * 12) {
        // What came before a cut is still good.
        let Some(tag) = u16_at(source, entry) else {
            break;
        };
        let field = match tag {
            0x0100 => &mut found.width,
            0x0101 => &mut found.height,
            0x0112 => &mut found.orientation,
            _ => continue,
        };
        *field = match u16_at(source, entry + 2) {
            Some(3) => u16_at(source, entry + 8).map(u64::from),
            Some(4) => u32_at(source, entry + 8).map(u64::from),
            _ => None,
        };
    }
    Some(found)
}

pub(super) fn svg<R: Read + Seek>(source: &mut Source<R>, info: &mut MediaInfo) -> Option<()> {
    let head = source.bytes(0, source.len().min(SVG_HEAD))?;
    let head = String::from_utf8_lossy(&head);
    let mut width = None;
    let mut height = None;
    let mut view = None;
    for (name, value) in root_attributes(&head)? {
        match name {
            "width" => width = svg_length(value),
            "height" => height = svg_length(value),
            "viewBox" => {
                let mut numbers = value
                    .split(|ch: char| ch == ',' || ch.is_ascii_whitespace())
                    .filter(|number| !number.is_empty())
                    .skip(2);
                view = numbers.next().and_then(svg_length).zip(
                    // Only the last two of the four numbers are a size.
                    numbers.next().and_then(svg_length),
                );
            }
            _ => {}
        }
    }
    let (width, height) = width.zip(height).or(view)?;
    info.set_dimensions(width, height);
    Some(())
}

/// The attributes of the `<svg>` element that a document starts with.
fn root_attributes(text: &str) -> Option<Vec<(&str, &str)>> {
    let mut rest = text;
    let mut element = loop {
        rest = &rest[rest.find('<')?..];
        rest = if let Some(comment) = rest.strip_prefix("<!--") {
            &comment[comment.find("-->")?..]
        } else if rest.starts_with("<?") || rest.starts_with("<!") {
            &rest[1..]
        } else {
            let element = rest.strip_prefix("<svg")?;
            break element
                .starts_with(|ch: char| ch.is_ascii_whitespace())
                .then_some(element)?;
        };
    };
    let mut attributes = Vec::new();
    loop {
        element = element.trim_start();
        if element.starts_with(['>', '/']) {
            return Some(attributes);
        }
        let (name, value) = element.split_once('=')?;
        let value = value.trim_start();
        let quote = value.chars().next().filter(|ch| matches!(ch, '"' | '\''))?;
        let (value, after) = value[1..].split_once(quote)?;
        attributes.push((name.trim_end(), value));
        element = after;
    }
}

/// A length in pixels, unless it depends on where the image is shown.
fn svg_length(text: &str) -> Option<u64> {
    let text = text.trim();
    let unit_at = text
        .find(|ch: char| ch.is_ascii_alphabetic() || ch == '%')
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(unit_at);
    let scale = match unit {
        "" | "px" => 1.0,
        "pt" => 96.0 / 72.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        _ => return None,
    };
    let pixels = (number.trim().parse::<f64>().ok()? * scale).round();
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked to be a whole number in range"
    )]
    (1.0..=f64::from(u32::MAX))
        .contains(&pixels)
        .then_some(pixels as u64)
}
