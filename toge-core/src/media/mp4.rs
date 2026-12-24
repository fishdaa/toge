//! MP4 and its relatives: MOV, M4V, M4A and 3GP files, which consist of nested
//! boxes.

use super::audio::utf16;
use super::source::Source;
use super::{Fields, MAX_TAG_TEXT, MediaInfo, Tag};
use std::io::{Read, Seek};
use std::ops::Range;

struct Atom {
    kind: [u8; 4],
    /// Where its contents are.
    body: Range<u64>,
}

/// The box at `at`, which ends by `end`. The next one starts where its body ends.
fn atom<R: Read + Seek>(source: &mut Source<R>, at: u64, end: u64) -> Option<Atom> {
    if at.checked_add(8)? > end {
        return None;
    }
    let size = u64::from(source.u32_be(at)?);
    let kind = source.array(at + 4)?;
    let (header, size) = match size {
        // The rest of the file.
        0 => (8, end - at),
        1 => (16, source.u64_be(at + 8)?),
        size => (8, size),
    };
    if size < header {
        return None;
    }
    let body = at + header..at.checked_add(size)?.min(end);
    (body.start <= body.end).then_some(Atom { kind, body })
}

/// The first box called `kind` in `range`.
fn find<R: Read + Seek>(
    source: &mut Source<R>,
    range: &Range<u64>,
    kind: [u8; 4],
) -> Option<Range<u64>> {
    let mut at = range.start;
    loop {
        let atom = atom(source, at, range.end)?;
        if atom.kind == kind {
            return Some(atom.body);
        }
        at = atom.body.end;
    }
}

pub(super) fn read<R: Read + Seek>(
    source: &mut Source<R>,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    let file = 0..source.len();
    let movie = find(source, &file, *b"moov")?;
    if wanted.duration
        && let Some((count, rate)) = duration(source, &movie)
    {
        info.set_duration(count, rate);
    }
    let mut at = movie.start;
    while let Some(atom) = atom(source, at, movie.end) {
        at = atom.body.end;
        match &atom.kind {
            b"trak" if wanted.dimensions && info.dimensions.is_none() => {
                if let Some((width, height)) = track_size(source, &atom.body) {
                    info.set_dimensions(width, height);
                }
            }
            b"udta" if wanted.tags => {
                let _ = user_data(source, &atom.body, info);
            }
            b"meta" if wanted.tags => {
                let _ = item_list(source, &atom.body, info);
            }
            _ => {}
        }
    }
    Some(())
}

fn within(body: &Range<u64>, needed: u64) -> Option<u64> {
    (body.start.checked_add(needed)? <= body.end).then_some(body.start)
}

fn duration<R: Read + Seek>(source: &mut Source<R>, movie: &Range<u64>) -> Option<(u64, u64)> {
    let body = find(source, movie, *b"mvhd")?;
    let header = within(&body, 1)?;
    let (rate, count) = if source.u8(header)? == 1 {
        within(&body, 32)?;
        (source.u32_be(header + 20)?, source.u64_be(header + 24)?)
    } else {
        within(&body, 20)?;
        let count = source.u32_be(header + 16)?;
        // All ones stand for an unknown duration.
        let count = if count == u32::MAX { 0 } else { count.into() };
        (source.u32_be(header + 12)?, count)
    };
    if count != 0 && count != u64::MAX {
        return Some((count, rate.into()));
    }
    // Files made in fragments tell it elsewhere, if at all.
    let extends = find(source, movie, *b"mvex")?;
    let body = find(source, &extends, *b"mehd")?;
    let header = within(&body, 1)?;
    let count = if source.u8(header)? == 1 {
        within(&body, 12)?;
        source.u64_be(header + 4)?
    } else {
        within(&body, 8)?;
        source.u32_be(header + 4)?.into()
    };
    Some((count, rate.into()))
}

/// Width and height of a video track, as shown.
fn track_size<R: Read + Seek>(source: &mut Source<R>, track: &Range<u64>) -> Option<(u64, u64)> {
    let media = find(source, track, *b"mdia")?;
    let handler = within(&find(source, &media, *b"hdlr")?, 12)?;
    // Subtitle tracks have a size too.
    if &source.array::<4>(handler + 8)? != b"vide" {
        return None;
    }
    let body = find(source, track, *b"tkhd")?;
    let header = within(&body, 1)?;
    let offset = if source.u8(header)? == 1 { 52 } else { 40 };
    within(&body, offset + 44)?;
    let matrix = header + offset;
    let (a, b) = (source.u32_be(matrix)?, source.u32_be(matrix + 4)?);
    // Rounded from 16.16 fixed point.
    let size = |value: u32| (u64::from(value) + 0x8000) >> 16;
    let width = size(source.u32_be(matrix + 36)?);
    let height = size(source.u32_be(matrix + 40)?);
    // Turned by a quarter, as phones record upright videos.
    Some(if a == 0 && b != 0 {
        (height, width)
    } else {
        (width, height)
    })
}

fn tag_of(kind: [u8; 4]) -> Option<Tag> {
    match &kind {
        b"\xA9ART" => Some(Tag::Artist),
        b"\xA9alb" => Some(Tag::Album),
        b"\xA9nam" => Some(Tag::Title),
        _ => None,
    }
}

fn user_data<R: Read + Seek>(
    source: &mut Source<R>,
    data: &Range<u64>,
    info: &mut MediaInfo,
) -> Option<()> {
    let mut at = data.start;
    loop {
        let atom = atom(source, at, data.end)?;
        at = atom.body.end;
        if &atom.kind == b"meta" {
            let _ = item_list(source, &atom.body, info);
        } else if let Some(tag) = tag_of(atom.kind) {
            // As QuickTime writes them: a length, a language and the text.
            let start = atom.body.start;
            if atom.body.end - start < 4 {
                continue;
            }
            let length = u64::from(source.u16_be(start)?).min(atom.body.end - start - 4);
            let text = source.bytes(start + 4, length.min(MAX_TAG_TEXT))?;
            info.add_tag(tag, &String::from_utf8_lossy(&text));
        }
    }
}

/// The tags in a `meta` box, as iTunes writes them.
fn item_list<R: Read + Seek>(
    source: &mut Source<R>,
    meta: &Range<u64>,
    info: &mut MediaInfo,
) -> Option<()> {
    // QuickTime leaves out the version that comes first elsewhere.
    let versioned = source.array(meta.start + 4)? != *b"hdlr";
    let boxes = meta.start + if versioned { 4 } else { 0 }..meta.end;
    let list = find(source, &boxes, *b"ilst")?;
    let mut at = list.start;
    loop {
        let item = atom(source, at, list.end)?;
        at = item.body.end;
        let Some(tag) = tag_of(item.kind) else {
            continue;
        };
        let mut value_at = item.body.start;
        while let Some(value) = atom(source, value_at, item.body.end) {
            value_at = value.body.end;
            let (start, length) = (value.body.start, value.body.end - value.body.start);
            if &value.kind != b"data" || length < 8 {
                continue;
            }
            let text = source.bytes(start + 8, (length - 8).min(MAX_TAG_TEXT))?;
            let text = if source.u32_be(start)? == 2 {
                utf16(&text, u16::from_be_bytes)
            } else {
                String::from_utf8_lossy(&text).into()
            };
            info.add_tag(tag, &text);
        }
    }
}
