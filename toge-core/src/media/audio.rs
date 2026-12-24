//! Duration and tags of audio files.

use super::source::Source;
use super::{Fields, MAX_TAG_TEXT, MediaInfo, Tag};
use std::io::{Cursor, Read, Seek};

/// Most bytes of an Ogg comment packet or an unsynchronised ID3 tag that are
/// put together in memory. Texts usually come before pictures.
const MAX_PACKET: u64 = 1024 * 1024;
/// Largest possible Ogg page. The last one of a file is within so many bytes of
/// its end.
const MAX_OGG_PAGE: u64 = 27 + 255 + 255 * 255;
/// How far to look for the first MPEG frame.
const MAX_MPEG_GAP: u64 = 64 * 1024;

// Vorbis comments, used by FLAC, Ogg Vorbis and Opus.

/// Read the comments between `at` and `end`.
fn vorbis_comments<R: Read + Seek>(
    source: &mut Source<R>,
    at: u64,
    end: u64,
    info: &mut MediaInfo,
) -> Option<()> {
    let vendor = u64::from(source.u32_le(at)?);
    let mut at = at + 4 + vendor;
    let count = source.u32_le(at)?;
    at += 4;
    for _ in 0..count {
        let length = u64::from(source.u32_le(at)?);
        at += 4;
        if at + length > end {
            return None;
        }
        // Pictures are comments too. Only their names are read.
        let name = source.bytes(at, length.min(7))?.to_ascii_lowercase();
        let tag = [
            (&b"artist="[..], Tag::Artist),
            (b"album=", Tag::Album),
            (b"title=", Tag::Title),
        ]
        .into_iter()
        .find(|(prefix, _)| name.starts_with(prefix));
        if let Some((prefix, tag)) = tag {
            let skipped = prefix.len();
            let text = source.bytes(at, length.min(MAX_TAG_TEXT))?;
            info.add_tag(tag, &String::from_utf8_lossy(&text[skipped..]));
        }
        at += length;
    }
    Some(())
}

/// A FLAC stream whose first metadata block is at `at`.
pub(super) fn flac<R: Read + Seek>(
    source: &mut Source<R>,
    mut at: u64,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    loop {
        let header = source.u32_be(at)?;
        let last = header >> 31 == 1;
        let length = u64::from(header & 0x00FF_FFFF);
        at += 4;
        match (header >> 24) & 0x7F {
            0 => {
                // 20 bits of sample rate, 8 of other things, 36 of sample count.
                let bits = source.u64_be(at + 10)?;
                info.set_duration(bits & 0xF_FFFF_FFFF, bits >> 44);
            }
            4 if wanted.tags => {
                let _ = vorbis_comments(source, at, at + length, info);
            }
            _ => {}
        }
        // The samples are always counted first.
        if last || !wanted.tags {
            return Some(());
        }
        at += length;
    }
}

struct OggPage {
    serial: u32,
    segments: Vec<u8>,
    /// Where its data starts.
    data: u64,
}

fn ogg_page<R: Read + Seek>(source: &mut Source<R>, at: u64) -> Option<OggPage> {
    if &source.array::<4>(at)? != b"OggS" {
        return None;
    }
    let serial = source.u32_le(at + 14)?;
    let count = u64::from(source.u8(at + 26)?);
    Some(OggPage {
        serial,
        segments: source.bytes(at + 27, count)?,
        data: at + 27 + count,
    })
}

pub(super) fn ogg<R: Read + Seek>(
    source: &mut Source<R>,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    let first = ogg_page(source, 0)?;
    // The sample rate, samples to leave out at the start, and what the comment
    // packet starts with.
    let (rate, skipped, comment_start) = match &source.array::<8>(first.data)? {
        b"OpusHead" => (48_000, source.u16_le(first.data + 10)?, &b"OpusTags"[..]),
        [1, b'v', b'o', b'r', b'b', b'i', b's', _] => {
            (source.u32_le(first.data + 12)?, 0, &b"\x03vorbis"[..])
        }
        _ => return None,
    };
    if wanted.duration
        && let Some(position) = last_ogg_position(source, first.serial)
    {
        info.set_duration(position.saturating_sub(skipped.into()), rate.into());
    }
    if wanted.tags {
        let packet = second_ogg_packet(source, &first);
        let skipped = u64::try_from(comment_start.len()).ok()?;
        if packet.starts_with(comment_start) {
            let mut packet = Source::new(Cursor::new(packet))?;
            let end = packet.len();
            vorbis_comments(&mut packet, skipped, end, info);
        }
    }
    Some(())
}

/// The end of the stream `serial`, in samples.
fn last_ogg_position<R: Read + Seek>(source: &mut Source<R>, serial: u32) -> Option<u64> {
    let start = source.len().saturating_sub(MAX_OGG_PAGE);
    let tail = source.bytes(start, source.len() - start)?;
    memchr::memmem::rfind_iter(&tail, b"OggS").find_map(|at| {
        let page = tail.get(at..at + 18)?;
        let position = u64::from_le_bytes(page[6..14].try_into().ok()?);
        // Samples up to the end of the page, or -1 if no packet ends on it.
        (page[14..] == serial.to_le_bytes() && position != u64::MAX).then_some(position)
    })
}

/// The packet after the one that fills the page `first`, up to [`MAX_PACKET`].
fn second_ogg_packet<R: Read + Seek>(source: &mut Source<R>, first: &OggPage) -> Vec<u8> {
    let size = |segments: &[u8]| segments.iter().map(|&size| u64::from(size)).sum::<u64>();
    let mut at = first.data + size(&first.segments);
    let mut packet = Vec::new();
    let mut room = MAX_PACKET;
    while room > 0 {
        let Some(page) = ogg_page(source, at) else {
            break;
        };
        at = page.data + size(&page.segments);
        // Videos have pages of other streams in between.
        if page.serial != first.serial {
            continue;
        }
        // A segment shorter than 255 bytes ends the packet.
        let end = page.segments.iter().position(|&size| size < 255);
        let length = size(&page.segments[..end.map_or(page.segments.len(), |end| end + 1)]);
        let length = length.min(room);
        let Some(data) = source.bytes(page.data, length) else {
            break;
        };
        packet.extend(data);
        room -= length;
        if end.is_some() {
            break;
        }
    }
    packet
}

pub(super) fn wav<R: Read + Seek>(
    source: &mut Source<R>,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    let mut at = 12;
    let mut byte_rate = 0;
    let mut large_data = None;
    while let Some(id) = source.array::<4>(at) {
        // Unfinished recordings have the largest size, and so does the sound in
        // files over 4 GiB, which tell the real one before.
        let left = source.len().checked_sub(at + 8)?;
        let length = match (source.u32_le(at + 4)?, large_data) {
            (u32::MAX, Some(length)) if &id == b"data" => length,
            (length, _) => u64::from(length),
        }
        .min(left);
        at += 8;
        match &id {
            b"ds64" => large_data = source.array(at + 8).map(u64::from_le_bytes),
            b"fmt " => byte_rate = source.u32_le(at + 8)?,
            b"data" => info.set_duration(length, byte_rate.into()),
            b"LIST" if wanted.tags && source.array(at) == Some(*b"INFO") => {
                let _ = wav_info(source, at + 4, at + length, info);
            }
            b"id3 " | b"ID3 " if wanted.tags => {
                let _ = id3v2(source, at, info);
            }
            _ => {}
        }
        if info.duration_ms.is_some() && !wanted.tags {
            break;
        }
        at += length + length % 2;
    }
    Some(())
}

fn wav_info<R: Read + Seek>(
    source: &mut Source<R>,
    mut at: u64,
    end: u64,
    info: &mut MediaInfo,
) -> Option<()> {
    while at + 8 <= end {
        let id = source.array::<4>(at)?;
        let length = u64::from(source.u32_le(at + 4)?).min(end - at - 8);
        at += 8;
        let tag = match &id {
            b"IART" => Some(Tag::Artist),
            b"IPRD" => Some(Tag::Album),
            b"INAM" => Some(Tag::Title),
            _ => None,
        };
        if let Some(tag) = tag {
            let text = source.bytes(at, length.min(MAX_TAG_TEXT))?;
            info.add_tag(tag, &utf8_or_latin1(&text));
        }
        at += length + length % 2;
    }
    Some(())
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().copied().map(char::from).collect()
}

fn utf8_or_latin1(bytes: &[u8]) -> String {
    std::str::from_utf8(bytes).map_or_else(|_| latin1(bytes), Into::into)
}

pub(super) fn mp3<R: Read + Seek>(
    source: &mut Source<R>,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    let start = if &source.array::<3>(0)? == b"ID3" {
        let size = synchsafe(source.u32_be(6)?)?;
        // A footer repeats the header.
        let footer = if source.u8(5)? & 0x10 == 0 { 0 } else { 10 };
        if wanted.tags {
            let _ = id3v2(source, 0, info);
        }
        10 + u64::from(size) + footer
    } else {
        0
    };
    if source.array(start) == Some(*b"fLaC") {
        return flac(source, start + 4, wanted, info);
    }
    let mut end = source.len();
    if let Some(at) = end.checked_sub(128)
        && let Some([b'T', b'A', b'G', texts @ ..]) = source.array::<128>(at)
    {
        end = at;
        for (tag, known, text) in [
            (Tag::Title, info.title.is_empty(), &texts[..30]),
            (Tag::Artist, info.artist.is_empty(), &texts[30..60]),
            (Tag::Album, info.album.is_empty(), &texts[60..90]),
        ] {
            // These are cut short, so the newer tag is better.
            if known && wanted.tags {
                let text = text.split(|&byte| byte == 0).next().unwrap_or_default();
                info.add_tag(tag, &utf8_or_latin1(text));
            }
        }
    }
    if wanted.duration {
        mpeg_duration(source, start, end, info)?;
    }
    Some(())
}

fn synchsafe(value: u32) -> Option<u32> {
    let [a, b, c, d] = value.to_be_bytes().map(u32::from);
    (value & 0x8080_8080 == 0).then_some(a << 21 | b << 14 | c << 7 | d)
}

/// Undo the zero that ID3 puts after 0xFF, so that players do not take a tag for
/// sound.
fn resynchronise(bytes: &[u8]) -> Vec<u8> {
    let mut after_ff = false;
    bytes
        .iter()
        .copied()
        .filter(|&byte| {
            let inserted = after_ff && byte == 0;
            after_ff = byte == 0xFF;
            !inserted
        })
        .collect()
}

/// The ID3 tag at `at`, in version 2.2, 2.3 or 2.4.
fn id3v2<R: Read + Seek>(source: &mut Source<R>, at: u64, info: &mut MediaInfo) -> Option<()> {
    let [b'I', b'D', b'3', version @ 2..=4, _, flags] = source.array::<6>(at)? else {
        return None;
    };
    let size = u64::from(synchsafe(source.u32_be(at + 6)?)?);
    let start = at + 10;
    if version < 4 && flags & 0x80 != 0 {
        // Frame sizes count the bytes before zeros were put in.
        let length = size.min(MAX_PACKET).min(source.len().checked_sub(start)?);
        let tag = resynchronise(&source.bytes(start, length)?);
        let mut tag = Source::new(Cursor::new(tag))?;
        let end = tag.len();
        return id3_frames(&mut tag, 0, end, version, flags, info);
    }
    id3_frames(source, start, start + size, version, flags, info)
}

fn id3_frames<R: Read + Seek>(
    source: &mut Source<R>,
    mut at: u64,
    end: u64,
    version: u8,
    tag_flags: u8,
    info: &mut MediaInfo,
) -> Option<()> {
    if version > 2 && tag_flags & 0x40 != 0 {
        let size = source.u32_be(at)?;
        at += if version == 4 {
            synchsafe(size)?.into()
        } else {
            u64::from(size) + 4
        };
    }
    let header = if version == 2 { 6 } else { 10 };
    while at + header <= end {
        let (tag, size, flags) = if version == 2 {
            let [a, b, c, size @ ..] = source.array::<6>(at)?;
            let tag = match &[a, b, c] {
                b"TP1" => Some(Tag::Artist),
                b"TAL" => Some(Tag::Album),
                b"TT2" => Some(Tag::Title),
                [0, ..] => return Some(()),
                _ => None,
            };
            (tag, u32::from_be_bytes([0, size[0], size[1], size[2]]), 0)
        } else {
            let tag = match &source.array::<4>(at)? {
                b"TPE1" => Some(Tag::Artist),
                b"TALB" => Some(Tag::Album),
                b"TIT2" => Some(Tag::Title),
                // Padding follows the last frame.
                [0, ..] => return Some(()),
                _ => None,
            };
            let size = source.u32_be(at + 4)?;
            // Some programs write plain sizes in version 2.4.
            let size = if version == 4 {
                synchsafe(size).unwrap_or(size)
            } else {
                size
            };
            (tag, size, source.u16_be(at + 8)?)
        };
        at += header;
        let size = u64::from(size);
        if at + size > end {
            return None;
        }
        // Compressed and encrypted frames are left out.
        let readable = match version {
            4 => flags & 0x000C == 0,
            _ => flags & 0x00C0 == 0,
        };
        if let Some(tag) = tag.filter(|_| readable) {
            let mut frame = source.bytes(at, size.min(MAX_TAG_TEXT))?;
            if version == 4 && flags & 0x0002 != 0 {
                frame = resynchronise(&frame);
            }
            // Frames may start with a group or, in version 2.4, their length.
            let extra = match version {
                4 => usize::from(flags & 0x0040 != 0) + 4 * usize::from(flags & 0x0001 != 0),
                _ => usize::from(flags & 0x0020 != 0),
            };
            if let Some(text) = frame.get(extra..).and_then(id3_text) {
                info.add_tag(tag, &text);
            }
        }
        at += size;
    }
    Some(())
}

fn id3_text(frame: &[u8]) -> Option<String> {
    let (&encoding, text) = frame.split_first()?;
    Some(match encoding {
        0 => latin1(text),
        1 => match text {
            [0xFE, 0xFF, text @ ..] => utf16(text, u16::from_be_bytes),
            [0xFF, 0xFE, text @ ..] | text => utf16(text, u16::from_le_bytes),
        },
        2 => utf16(text, u16::from_be_bytes),
        3 => String::from_utf8_lossy(text).into(),
        _ => return None,
    })
}

pub(super) fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.chunks_exact(2).map(|pair| unit([pair[0], pair[1]]));
    char::decode_utf16(units)
        .map(|ch| ch.unwrap_or(char::REPLACEMENT_CHARACTER))
        // Every value of a tag may start with a byte order mark.
        .filter(|&ch| ch != '\u{FEFF}')
        .collect()
}

struct MpegFrame {
    /// Kilobits per second.
    bitrate: u32,
    rate: u32,
    samples: u32,
    length: u64,
    /// Where a header about the whole file would be, after the frame's own.
    side_info: u64,
}

fn mpeg_frame(header: u32) -> Option<MpegFrame> {
    if header >> 21 != 0x7FF {
        return None;
    }
    let field = |shift: u32, bits: u32| (header >> shift) & ((1 << bits) - 1);
    let version_1 = match field(19, 2) {
        3 => true,
        0 | 2 => false,
        _ => return None,
    };
    // Only layer III, which is what MP3 files hold.
    if field(17, 2) != 1 {
        return None;
    }
    // For bitrate indexes 1 to 14.
    let bitrates: [u32; 14] = if version_1 {
        [
            32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
        ]
    } else {
        [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]
    };
    let bitrate_index = usize::try_from(field(12, 4)).ok()?.checked_sub(1)?;
    let bitrate = *bitrates.get(bitrate_index)?;
    let rate = *[44_100, 48_000, 32_000].get(usize::try_from(field(10, 2)).ok()?)?;
    let rate = match field(19, 2) {
        3 => rate,
        2 => rate / 2,
        _ => rate / 4,
    };
    let samples = if version_1 { 1152 } else { 576 };
    let mono = field(6, 2) == 3;
    Some(MpegFrame {
        bitrate,
        rate,
        samples,
        length: u64::from(samples / 8 * bitrate * 1000 / rate + field(9, 1)),
        side_info: match (version_1, mono) {
            (true, false) => 32,
            (false, true) => 9,
            _ => 17,
        },
    })
}

/// The duration of the MPEG audio between `start` and `end`: from the number of
/// frames if the first one tells it, or else as if all frames had its bitrate.
fn mpeg_duration<R: Read + Seek>(
    source: &mut Source<R>,
    start: u64,
    end: u64,
    info: &mut MediaInfo,
) -> Option<()> {
    let gap = end.checked_sub(start)?.min(MAX_MPEG_GAP);
    let head = source.bytes(start, gap)?;
    let (offset, frame) = head.windows(4).enumerate().find_map(|(offset, header)| {
        let frame = mpeg_frame(u32::from_be_bytes(header.try_into().ok()?))?;
        // Other data can look like a header, but not twice at the right distance.
        let next = start + u64::try_from(offset).ok()? + frame.length;
        let follows = next >= end
            || source
                .u32_be(next)
                .and_then(mpeg_frame)
                .is_some_and(|next| next.rate == frame.rate);
        follows.then_some((offset, frame))
    })?;
    let at = start + u64::try_from(offset).ok()?;
    let xing = at + 4 + frame.side_info;
    let frames = match source.array::<8>(xing) {
        Some(
            [b'X', b'i', b'n', b'g', _, _, _, flags] | [b'I', b'n', b'f', b'o', _, _, _, flags],
        ) if flags & 1 != 0 => source.u32_be(xing + 8),
        _ if source.array(at + 36) == Some(*b"VBRI") => source.u32_be(at + 50),
        _ => None,
    };
    if let Some(frames) = frames.filter(|&frames| frames > 0) {
        info.set_duration(
            u64::from(frames) * u64::from(frame.samples),
            frame.rate.into(),
        );
    } else {
        info.set_duration((end - at) * 8, u64::from(frame.bitrate) * 1000);
    }
    Some(())
}
