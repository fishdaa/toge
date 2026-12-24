//! Matroska files, also called `WebM`, which consist of nested EBML elements.

use super::source::Source;
use super::{Fields, MAX_TAG_TEXT, MediaInfo, Tag};
use std::io::{Read, Seek};
use std::ops::Range;

const EBML: u32 = 0x1A45_DFA3;
const SEGMENT: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const SEEK: u32 = 0x4DBB;
const SEEK_ID: u32 = 0x53AB;
const SEEK_POSITION: u32 = 0x53AC;
const INFO: u32 = 0x1549_A966;
const TIMESTAMP_SCALE: u32 = 0x002A_D7B1;
const DURATION: u32 = 0x4489;
const TITLE: u32 = 0x7BA9;
const TRACKS: u32 = 0x1654_AE6B;
const TRACK: u32 = 0xAE;
const VIDEO: u32 = 0xE0;
const PIXEL_WIDTH: u32 = 0xB0;
const PIXEL_HEIGHT: u32 = 0xBA;
const CLUSTER: u32 = 0x1F43_B675;
const TAGS: u32 = 0x1254_C367;
const TAG: u32 = 0x7373;
const SIMPLE_TAG: u32 = 0x67C8;
const TAG_NAME: u32 = 0x45A3;
const TAG_STRING: u32 = 0x4487;

struct Element {
    id: u32,
    body: Range<u64>,
}

/// The number of bytes of a variable-length integer, from its first one.
fn length_of(first: u8) -> u64 {
    u64::from(first.leading_zeros()) + 1
}

/// The element at `at`, which ends by `end`, as does one of unknown size.
fn element<R: Read + Seek>(source: &mut Source<R>, at: u64, end: u64) -> Option<Element> {
    if at >= end {
        return None;
    }
    let id_length = length_of(source.u8(at)?);
    if id_length > 4 {
        return None;
    }
    let id = u32::try_from(unsigned(source, &(at..at + id_length))?).ok()?;
    let at = at + id_length;
    let size_length = length_of(source.u8(at)?);
    if size_length > 8 {
        return None;
    }
    let mask = (1 << (7 * size_length)) - 1;
    let size = unsigned(source, &(at..at + size_length))? & mask;
    let start = at + size_length;
    let stop = if size == mask {
        end
    } else {
        start.checked_add(size)?.min(end)
    };
    (start <= stop).then_some(Element {
        id,
        body: start..stop,
    })
}

/// Call `visit` with each element in `range` until it returns `None`.
fn each<R: Read + Seek>(
    source: &mut Source<R>,
    range: &Range<u64>,
    mut visit: impl FnMut(&mut Source<R>, Element) -> Option<()>,
) {
    let mut at = range.start;
    while let Some(element) = element(source, at, range.end) {
        at = element.body.end;
        if visit(source, element).is_none() {
            break;
        }
    }
}

fn unsigned<R: Read + Seek>(source: &mut Source<R>, body: &Range<u64>) -> Option<u64> {
    let length = usize::try_from(body.end - body.start).ok()?;
    let mut bytes = [0; 8];
    source.read_exact(body.start, bytes.get_mut(8usize.checked_sub(length)?..)?)?;
    Some(u64::from_be_bytes(bytes))
}

fn float<R: Read + Seek>(source: &mut Source<R>, body: &Range<u64>) -> Option<f64> {
    match body.end - body.start {
        4 => source
            .array(body.start)
            .map(f32::from_be_bytes)
            .map(f64::from),
        8 => source.array(body.start).map(f64::from_be_bytes),
        _ => None,
    }
}

fn text<R: Read + Seek>(source: &mut Source<R>, body: &Range<u64>) -> Option<String> {
    let bytes = source.bytes(body.start, (body.end - body.start).min(MAX_TAG_TEXT))?;
    Some(String::from_utf8_lossy(&bytes).into())
}

pub(super) fn read<R: Read + Seek>(
    source: &mut Source<R>,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    let end = source.len();
    let header = element(source, 0, end).filter(|header| header.id == EBML)?;
    let segment = element(source, header.body.end, end).filter(|found| found.id == SEGMENT)?;
    let mut tags_at = None;
    let mut tags_read = false;
    each(source, &segment.body, |source, part| {
        match part.id {
            SEEK_HEAD if wanted.tags => {
                tags_at = tags_at.or_else(|| seek_tags(source, &part.body));
            }
            INFO => segment_info(source, &part.body, wanted, info),
            TRACKS if wanted.dimensions => tracks(source, &part.body, info),
            TAGS if wanted.tags => {
                tags(source, &part.body, info);
                tags_read = true;
            }
            // Sound and pictures. What comes after them is found by its position.
            CLUSTER => return None,
            _ => {}
        }
        Some(())
    });
    if let Some(position) = tags_at.filter(|_| !tags_read)
        && let Some(at) = segment.body.start.checked_add(position)
        && let Some(found) = element(source, at, segment.body.end)
        && found.id == TAGS
    {
        tags(source, &found.body, info);
    }
    Some(())
}

/// Where the tags are, counted from the start of the segment's contents.
fn seek_tags<R: Read + Seek>(source: &mut Source<R>, head: &Range<u64>) -> Option<u64> {
    let mut found = None;
    each(source, head, |source, seek| {
        if seek.id != SEEK {
            return Some(());
        }
        let (mut id, mut position) = (None, None);
        each(source, &seek.body, |source, part| {
            match part.id {
                SEEK_ID => id = unsigned(source, &part.body),
                SEEK_POSITION => position = unsigned(source, &part.body),
                _ => {}
            }
            Some(())
        });
        if id == Some(TAGS.into()) {
            found = position;
            return None;
        }
        Some(())
    });
    found
}

fn segment_info<R: Read + Seek>(
    source: &mut Source<R>,
    body: &Range<u64>,
    wanted: Fields,
    info: &mut MediaInfo,
) {
    // Nanoseconds in the unit of the duration.
    let mut scale = 1_000_000;
    let mut duration = None;
    each(source, body, |source, part| {
        match part.id {
            TIMESTAMP_SCALE => scale = unsigned(source, &part.body)?,
            DURATION if wanted.duration => duration = float(source, &part.body),
            TITLE if wanted.tags => info.add_tag(Tag::Title, &text(source, &part.body)?),
            _ => {}
        }
        Some(())
    });
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_precision_loss,
        clippy::cast_sign_loss,
        reason = "checked to be in range, and a scale needs few digits"
    )]
    if let Some(ms) = duration.map(|duration| (duration * scale as f64 / 1e6).round())
        && (1.0..1e15).contains(&ms)
    {
        info.duration_ms = Some(ms as u64);
    }
}

fn tracks<R: Read + Seek>(source: &mut Source<R>, body: &Range<u64>, info: &mut MediaInfo) {
    each(source, body, |source, track| {
        if track.id != TRACK {
            return Some(());
        }
        each(source, &track.body, |source, part| {
            if part.id != VIDEO {
                return Some(());
            }
            let (mut width, mut height) = (0, 0);
            each(source, &part.body, |source, part| {
                match part.id {
                    PIXEL_WIDTH => width = unsigned(source, &part.body)?,
                    PIXEL_HEIGHT => height = unsigned(source, &part.body)?,
                    _ => {}
                }
                Some(())
            });
            info.set_dimensions(width, height);
            None
        });
        // The first video track counts.
        info.dimensions.is_none().then_some(())
    });
}

fn tags<R: Read + Seek>(source: &mut Source<R>, body: &Range<u64>, info: &mut MediaInfo) {
    each(source, body, |source, tag| {
        if tag.id != TAG {
            return Some(());
        }
        each(source, &tag.body, |source, part| {
            if part.id != SIMPLE_TAG {
                return Some(());
            }
            let (mut name, mut value) = (String::new(), String::new());
            each(source, &part.body, |source, part| {
                match part.id {
                    TAG_NAME => name = text(source, &part.body)?,
                    TAG_STRING => value = text(source, &part.body)?,
                    _ => {}
                }
                Some(())
            });
            let tag = match name.to_ascii_uppercase().as_str() {
                "ARTIST" => Some(Tag::Artist),
                "ALBUM" => Some(Tag::Album),
                "TITLE" => Some(Tag::Title),
                _ => None,
            };
            if let Some(tag) = tag {
                info.add_tag(tag, &value);
            }
            Some(())
        });
        Some(())
    });
}
