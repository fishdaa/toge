use super::fixtures::{self as make, Tags};
use super::*;
use crate::index::Index;
use crate::matcher::{candidate_ids, match_query};
use std::io::{self, Cursor, SeekFrom};

const ALL: Fields = Fields::VIDEO;
const TAGS: Tags<'_> = ["Miles Davis", "Kind of Blue", "So What"];

fn info(file: &[u8]) -> MediaInfo {
    read(Cursor::new(file), ALL)
}

fn size(file: &[u8]) -> Option<(u32, u32)> {
    info(file).dimensions
}

/// `file` has these tags and lasts `ms`.
fn assert_sound(file: &[u8], ms: u64, tags: Tags<'_>) {
    let info = info(file);
    assert_eq!(info.duration_ms, Some(ms));
    assert_eq!([info.artist, info.album, info.title], tags.map(|tag| [tag]));
}

#[test]
fn images_tell_their_dimensions() {
    assert_eq!(size(&make::png(1920, 1080)), Some((1920, 1080)));
    assert_eq!(size(&make::gif(320, 65_535)), Some((320, 65_535)));
    assert_eq!(size(&make::bmp(640, 480)), Some((640, 480)));
    // Stored from top to bottom.
    assert_eq!(size(&make::bmp(640, -480)), Some((640, 480)));
    assert_eq!(size(&make::jpeg(4000, 3000, None)), Some((4000, 3000)));
    assert_eq!(size(&make::jpeg(4000, 3000, Some(3))), Some((4000, 3000)));
    for big_endian in [false, true] {
        let mut entries = vec![(0x0100, 800), (0x0101, 600), (0x0106, 2)];
        assert_eq!(size(&make::tiff(big_endian, &entries)), Some((800, 600)));
        entries.push((0x0112, 8));
        assert_eq!(size(&make::tiff(big_endian, &entries)), Some((600, 800)));
    }
    let lossy = b"\0\0\0\x9D\x01\x2A\x80\x07\x38\x44";
    let lossless = [0x2F, 0x7F, 0xC7, 0x0D, 0x01];
    let extended = [0, 0, 0, 0, 0x7F, 0x07, 0, 0x37, 0x04, 0];
    for (kind, data) in [
        (b"VP8 ", &lossy[..]),
        (b"VP8L", &lossless),
        (b"VP8X", &extended),
    ] {
        let file = make::riff(b"WEBP", &[(kind, data)]);
        assert_eq!(size(&file), Some((1920, 1080)), "{kind:?}");
    }
    // Nothing is not a size.
    assert_eq!(size(&make::png(0, 100)), None);
    assert_eq!(size(&make::png(100, 0)), None);
}

#[test]
fn photos_turned_on_their_side_are_measured_as_shown() {
    for orientation in 5..=8 {
        let file = make::jpeg(4000, 3000, Some(orientation));
        assert_eq!(size(&file), Some((3000, 4000)));
    }
}

#[test]
fn drawings_have_the_size_of_their_root_element() {
    for (text, expected) in [
        ("<svg width='24' height=\"48px\"/>", Some((24, 48))),
        ("<svg width=\"1in\" height=\"25.4mm\">", Some((96, 96))),
        (
            "\u{FEFF}<?xml version=\"1.0\"?>\n<!DOCTYPE svg>\n<!-- <svg width='1' height='1'> -->\
             <svg\n viewBox = '0 0, 300.4 150' width=\"100%\" height=\"100%\">",
            Some((300, 150)),
        ),
        ("<svg width='10' viewBox='0 0 30 20'>", Some((30, 20))),
        ("<svg width='-1' height='nan'>", None),
        ("<svg width='1e999' height='1'>", None),
        ("<svg width=", None),
        ("<svg><rect width='1' height='1'/></svg>", None),
        ("<html><svg width='1' height='1'/></html>", None),
        ("<é='", None),
        ("<svg é='1' width=é1é", None),
    ] {
        assert_eq!(size(text.as_bytes()), expected, "{text}");
    }
}

#[test]
fn sound_files_tell_their_duration_and_tags() {
    assert_sound(&make::flac(44_100, 44_100 * 562, TAGS), 562_000, TAGS);
    assert_sound(&make::ogg(false, 44_100 * 95, TAGS), 95_000, TAGS);
    assert_sound(&make::ogg(true, 48_000 * 95 + 312, TAGS), 95_000, TAGS);
    assert_sound(&make::wav(3, Some(TAGS)), 3000, TAGS);
    let unicode = ["Björk", "Début", "人間の行動"];
    assert_sound(&make::flac(48_000, 24_000, unicode), 500, unicode);

    // An unfinished recording: the sound goes on to the end.
    let mut endless = make::wav(3, None);
    let data = endless.windows(4).position(|id| id == b"data").unwrap();
    endless.truncate(data + 8 + 16_000);
    endless[data + 4..data + 8].fill(0xFF);
    assert_eq!(info(&endless).duration_ms, Some(2000));
    // A stream of unknown length.
    assert_eq!(info(&make::flac(44_100, 0, TAGS)).duration_ms, None);
    assert_eq!(info(&make::flac(0, 5, TAGS)).duration_ms, None);
}

#[test]
fn mp3_files_are_timed_by_frame_count_or_bitrate() {
    // 1000 frames of 1152 samples, although only a few are there.
    let counted = make::mpeg(3, Some(1000));
    assert_eq!(info(&counted).duration_ms, Some(26_122));
    // 417 bytes at 128 kbit/s.
    let constant = make::mpeg(100, None);
    assert_eq!(info(&constant).duration_ms, Some(2606));
    let tagged = [&constant[..], &make::id3v1(TAGS)].concat();
    assert_sound(&tagged, 2606, TAGS);
    let mut vbri = make::mpeg(3, None);
    vbri[36..40].copy_from_slice(b"VBRI");
    vbri[50..54].copy_from_slice(&1000u32.to_be_bytes());
    assert_eq!(info(&vbri).duration_ms, Some(26_122));
    // Something else, even if it looks like a frame at first.
    let mut fake = vec![0; 5000];
    fake[..4].copy_from_slice(&constant[..4]);
    assert_eq!(info(&fake).duration_ms, None);
}

#[test]
fn id3_tags_are_read_in_every_version_and_encoding() {
    let utf16 = |text: &str, little: bool| {
        let mut bytes = vec![1];
        bytes.extend(if little { [0xFF, 0xFE] } else { [0xFE, 0xFF] });
        for unit in text.encode_utf16() {
            bytes.extend(if little {
                unit.to_le_bytes()
            } else {
                unit.to_be_bytes()
            });
        }
        bytes
    };
    let sound = make::mpeg(100, None);
    for version in 2..=4 {
        let tag = make::id3v2(
            version,
            [
                b"\0Bj\xF6rk\0",
                &utf16("Début", true),
                &utf16("人間", false),
            ],
        );
        // The older tag at the end is cut short, so it only fills gaps.
        let file = [&tag[..], &sound, &make::id3v1(["x", "y", "z"])].concat();
        assert_sound(&file, 2606, ["Björk", "Début", "人間"]);
    }
    let several = make::id3v2(4, [b"\x03Miles Davis\0John Coltrane\0", b"\x03", b""]);
    let several = info(&[several, sound.clone()].concat());
    assert_eq!(several.artist, ["Miles Davis", "John Coltrane"]);
    assert!(several.album.is_empty() && several.title.is_empty());

    // Zeros put in after 0xFF are taken out again.
    let plain = make::id3v2(3, [&utf16("AB", true), b"\0x", b"\0y"]);
    let mut frames = Vec::new();
    for &byte in &plain[10..] {
        frames.push(byte);
        if byte == 0xFF {
            frames.push(0);
        }
    }
    let mut stuffed = plain[..10].to_vec();
    stuffed[5] = 0x80;
    stuffed[9] += 1;
    stuffed.extend(frames);
    assert_sound(&[stuffed, sound].concat(), 2606, ["AB", "x", "y"]);
}

#[test]
fn videos_tell_everything() {
    let file = make::mp4((1920, 1080), false, 754_400, TAGS);
    assert_sound(&file, 754_400, TAGS);
    assert_eq!(size(&file), Some((1920, 1080)));
    let turned = make::mp4((1920, 1080), true, 1000, TAGS);
    assert_eq!(size(&turned), Some((1080, 1920)));

    let file = make::matroska(1280, 720, 61_500.0, TAGS);
    assert_sound(&file, 61_500, TAGS);
    assert_eq!(size(&file), Some((1280, 720)));
    for ms in [f64::NAN, f64::INFINITY, -5.0, 0.0, 1e300] {
        let file = make::matroska(1280, 720, ms, TAGS);
        assert_eq!(info(&file).duration_ms, None, "{ms}");
    }
}

#[test]
fn only_wanted_metadata_is_looked_for() {
    let video = make::mp4((640, 480), false, 5000, TAGS);
    let only = |wanted| read(Cursor::new(&video), wanted);
    let dimensions = only(Fields::IMAGE);
    assert_eq!(dimensions.dimensions, Some((640, 480)));
    assert!(dimensions.duration_ms.is_none() && dimensions.artist.is_empty());
    let sound = only(Fields::AUDIO);
    assert!(sound.dimensions.is_none() && sound.duration_ms.is_some());
}

fn samples() -> Vec<Vec<u8>> {
    let id3 = make::id3v2(4, [b"\x03a", b"\x01\xFF\xFEb\0", b"\0c"]);
    vec![
        make::png(1, 2),
        make::gif(1, 2),
        make::bmp(1, 2),
        make::jpeg(1, 2, Some(6)),
        make::tiff(true, &[(0x0100, 1), (0x0101, 2)]),
        make::riff(b"WEBP", &[(b"VP8X", &[0; 10])]),
        b"<!-- x --><svg width='1' height='2'/>".to_vec(),
        make::flac(44_100, 100_000, TAGS),
        make::ogg(true, 100_000, TAGS),
        make::ogg(false, 100_000, TAGS),
        make::wav(1, Some(TAGS)),
        [id3, make::mpeg(10, Some(10)), make::id3v1(TAGS)].concat(),
        make::mp4((1, 2), true, 3, TAGS),
        make::matroska(1, 2, 3.0, TAGS),
    ]
}

/// Counts what is read, and pretends to be much larger than it is.
struct Endless {
    file: Vec<u8>,
    at: u64,
    read: u64,
}

impl Read for Endless {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        for byte in &mut *buffer {
            // The sample over and over again.
            let at = usize::try_from(self.at).unwrap() % self.file.len();
            *byte = self.file[at];
            self.at += 1;
        }
        self.read += u64::try_from(buffer.len()).unwrap();
        Ok(buffer.len())
    }
}

impl Seek for Endless {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = match to {
            SeekFrom::Start(at) => at,
            SeekFrom::End(_) => 1 << 60,
            SeekFrom::Current(_) => unreachable!(),
        };
        Ok(self.at)
    }
}

/// A file whose reads fail.
struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::other("broken"))
    }
}

impl Seek for Broken {
    fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
        Ok(1000)
    }
}

#[test]
fn damaged_files_are_read_within_bounds_and_without_panics() {
    // Repeatable pseudorandom numbers.
    let mut state = 0x9E37_79B9_7F4A_7C15u64;
    let mut random = move |below: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        usize::try_from(state % u64::try_from(below).unwrap()).unwrap()
    };
    for sample in samples() {
        assert_ne!(info(&sample), MediaInfo::default());
        for _ in 0..300 {
            info(&sample[..random(sample.len())]);
        }
        for length in 0..sample.len().min(200) {
            info(&sample[..length]);
        }
        for round in 0..1500 {
            let mut damaged = sample.clone();
            for _ in 0..=random(4) {
                // Mostly in the headers at either end.
                let at = match round % 3 {
                    0 => random(damaged.len()),
                    1 => random(damaged.len().min(120)),
                    _ => damaged.len() - 1 - random(damaged.len().min(600)),
                };
                let value = [0, 1, 0x7F, 0x80, 0xFF, random(256)][random(6)];
                damaged[at] = u8::try_from(value).unwrap();
            }
            info(&damaged);
        }
        let mut endless = Endless {
            file: sample,
            at: 0,
            read: 0,
        };
        read(&mut endless, ALL);
        assert!(endless.read <= READ_BUDGET, "{}", endless.read);
    }
    for hostile in [&b""[..], b"\0", b"ID3", b"RIFF", &[0xFF; 9000], &[0; 9000]] {
        assert_eq!(info(hostile), MediaInfo::default());
    }
    // Sizes that add up to more than fits.
    let mut huge = make::atom(b"ftyp", b"");
    huge.extend([0, 0, 0, 1]);
    huge.extend(b"free");
    huge.extend(u64::MAX.to_be_bytes());
    assert_eq!(info(&huge), MediaInfo::default());
    assert_eq!(read(Broken, ALL), MediaInfo::default());
}

fn passes(raw: &str, info: &MediaInfo) -> bool {
    MediaMatcher::new(&Query::parse(raw).unwrap()).matches(info)
}

#[test]
fn filters_compare_metadata_and_negation_is_the_complement() {
    let media = |width, height, ms| MediaInfo {
        dimensions: Some((width, height)),
        duration_ms: Some(ms),
        artist: vec!["Miles Davis".into(), "Björk".into()],
        album: vec!["Kind of Blue".into()],
        title: Vec::new(),
    };
    let video = media(1920, 1080, 210_400);
    let check = |raw: &str, info: &MediaInfo, expected: bool| {
        assert_eq!(passes(raw, info), expected, "{raw}");
        assert_eq!(passes(&format!("!{raw}"), info), !expected, "!{raw}");
    };
    for (raw, expected) in [
        ("width:1920", true),
        ("width:>1920", false),
        ("width:>=1920", true),
        ("width:<1920", false),
        ("height:1000..2000", true),
        ("height:1000-1079", false),
        ("aspect:16:9", true),
        ("aspect:1.77", true),
        ("aspect:4:3", false),
        ("aspect:>1.5", true),
        ("aspect:<=1.0", false),
        ("aspect:1.3..1.8", true),
        ("orientation:landscape", true),
        ("orientation:portrait", false),
        ("orientation:square", false),
        ("duration:3:30", true),
        ("duration:>3m30s", false),
        ("duration:3m..4m", true),
        ("artist:miles", true),
        ("artist:\"miles davis\"", true),
        ("artist:BJÖRK", true),
        ("artist:coltrane", false),
        ("album:\"of b\"", true),
        ("title:x", false),
    ] {
        check(raw, &video, expected);
    }
    // A laptop screen is not exactly 16:9.
    check("aspect:16:9", &media(1366, 768, 1), true);
    check("aspect:1:1", &media(1000, 1004, 1), true);
    check("orientation:square", &media(1000, 1004, 1), false);
    check("orientation:portrait", &media(1080, 1920, 1), true);
    check("aspect:9:16", &media(1080, 1920, 1), true);
    check("duration:4", &media(1, 1, 3500), true);
    // Nothing is known about these.
    for raw in ["width:<9", "aspect:1:1", "duration:0", "title:a"] {
        check(raw, &MediaInfo::default(), false);
    }
    assert!(passes(
        "width:>1000 width:<2000 artist:miles artist:bj",
        &video
    ));
    assert!(!passes("width:>1000 !artist:miles", &video));
    assert!(passes("case: artist:Miles", &video));
    assert!(!passes("case: artist:miles", &video));
    // Taken literally.
    assert!(!passes("artist:mil.s", &video));
}

#[test]
fn the_index_only_leaves_files_that_can_match() {
    let mut index = Index::new();
    for (name, is_dir) in [
        ("a.PNG", false),
        ("b.txt", false),
        ("c.mp3", false),
        ("d.mkv", false),
        ("e.png", true),
        ("f", false),
    ] {
        index.insert(&format!("/m/{name}"), is_dir);
    }
    let names = |raw: &str| {
        let query = Query::parse(raw).unwrap();
        let mut names: Vec<_> = match_query(&index, &query)
            .into_iter()
            .map(|id| index.entry(id).name().to_string())
            .collect();
        names.sort();
        (names.join(" "), candidate_ids(&index, &query).is_some())
    };
    let seeded = |names: &str| (names.to_string(), true);
    assert_eq!(names("width:>1"), seeded("a.PNG d.mkv"));
    assert_eq!(names("artist:x"), seeded("c.mp3 d.mkv"));
    assert_eq!(names("artist:x orientation:square"), seeded("d.mkv"));
    assert_eq!(names("width:>1 !artist:x"), seeded("a.PNG d.mkv"));
    assert_eq!(names("width:>1 ext:png;txt"), seeded("a.PNG"));
    // Folders and texts have no width, so it is not over 1.
    let all = ("a.PNG b.txt c.mp3 d.mkv e.png f".to_string(), false);
    assert_eq!(names("!width:>1"), all);

    let matcher = MediaMatcher::new(&Query::parse("!width:>1").unwrap());
    assert_eq!(matcher.decide_unread("txt", false), Some(true));
    assert_eq!(matcher.decide_unread("mp3", false), Some(true));
    assert_eq!(matcher.decide_unread("png", true), Some(true));
    assert_eq!(matcher.decide_unread("PNG", false), None);
    for extension in EXTENSIONS {
        assert_ne!(Fields::of_extension(extension), Fields::NONE);
    }
    assert_eq!(Fields::of_extension("é"), Fields::NONE);
    assert_eq!(Fields::of_extension("longer"), Fields::NONE);
}

#[test]
fn explicit_equal_aspect_range_is_exact_and_truncated_mp4_boxes_do_not_bleed() {
    let svg = MediaInfo {
        dimensions: Some((1001, 1000)),
        ..Default::default()
    };
    assert!(MediaMatcher::new(&Query::parse("aspect:1").unwrap()).matches(&svg));
    assert!(!MediaMatcher::new(&Query::parse("aspect:1..1").unwrap()).matches(&svg));
    assert!(!MediaMatcher::new(&Query::parse("aspect:1-1").unwrap()).matches(&svg));

    // An empty `mvhd` followed by a `free` box containing plausible timescale/duration bytes
    // must not yield a fabricated duration.
    let mut mp4 = Vec::new();
    let ftyp = b"isom    isom";
    mp4.extend_from_slice(&(8 + u32::try_from(ftyp.len()).unwrap()).to_be_bytes());
    mp4.extend_from_slice(b"ftyp");
    mp4.extend_from_slice(ftyp);

    let mut free_body = vec![0u8; 20];
    free_body[12..16].copy_from_slice(&1000u32.to_be_bytes());
    free_body[16..20].copy_from_slice(&5000u32.to_be_bytes());
    let mvhd_size = 8u32; // empty body
    let free_size = 8 + u32::try_from(free_body.len()).unwrap();
    mp4.extend_from_slice(&(8 + mvhd_size + free_size).to_be_bytes());
    mp4.extend_from_slice(b"moov");
    mp4.extend_from_slice(&mvhd_size.to_be_bytes());
    mp4.extend_from_slice(b"mvhd");
    mp4.extend_from_slice(&free_size.to_be_bytes());
    mp4.extend_from_slice(b"free");
    mp4.extend_from_slice(&free_body);

    let info = read(std::io::Cursor::new(mp4), Fields::VIDEO);
    assert_eq!(info.duration_ms, None);
}
