//! Small files put together by hand: complete enough for their headers to be read.
#![allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "byte string literals are references"
)]

pub fn png(width: u32, height: u32) -> Vec<u8> {
    let mut file = b"\x89PNG\r\n\x1A\n\0\0\0\x0DIHDR".to_vec();
    file.extend(width.to_be_bytes());
    file.extend(height.to_be_bytes());
    file.extend([8, 2, 0, 0, 0]);
    file
}

pub fn gif(width: u16, height: u16) -> Vec<u8> {
    let mut file = b"GIF89a".to_vec();
    file.extend(width.to_le_bytes());
    file.extend(height.to_le_bytes());
    file.extend([0, 0, 0]);
    file
}

pub fn bmp(width: i32, height: i32) -> Vec<u8> {
    let mut file = b"BM".to_vec();
    file.extend([0; 12]);
    file.extend(40u32.to_le_bytes());
    file.extend(width.to_le_bytes());
    file.extend(height.to_le_bytes());
    file
}

pub fn riff(form: &[u8; 4], chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = form.to_vec();
    for (id, data) in chunks {
        body.extend(*id);
        body.extend(u32::try_from(data.len()).unwrap().to_le_bytes());
        body.extend(*data);
        body.resize(body.len() + data.len() % 2, 0);
    }
    let mut file = b"RIFF".to_vec();
    file.extend(u32::try_from(body.len()).unwrap().to_le_bytes());
    file.extend(body);
    file
}

/// The first directory of a TIFF file, with 16-bit values.
pub fn tiff(big_endian: bool, entries: &[(u16, u16)]) -> Vec<u8> {
    let short = |value: u16| {
        if big_endian {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    };
    let long = |value: u32| {
        if big_endian {
            value.to_be_bytes()
        } else {
            value.to_le_bytes()
        }
    };
    let mut file = if big_endian { b"MM" } else { b"II" }.to_vec();
    file.extend(short(42));
    file.extend(long(8));
    file.extend(short(u16::try_from(entries.len()).unwrap()));
    for &(tag, value) in entries {
        file.extend(short(tag));
        file.extend(short(3));
        file.extend(long(1));
        file.extend(short(value));
        file.extend([0, 0]);
    }
    file.extend([0; 4]);
    file
}

pub fn jpeg(width: u16, height: u16, orientation: Option<u16>) -> Vec<u8> {
    let mut file = vec![0xFF, 0xD8];
    let mut segment = |marker: u8, data: &[u8]| {
        file.extend([0xFF, marker]);
        file.extend(u16::try_from(data.len() + 2).unwrap().to_be_bytes());
        file.extend(data);
    };
    segment(0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    if let Some(orientation) = orientation {
        let exif = [&b"Exif\0\0"[..], &tiff(true, &[(0x0112, orientation)])].concat();
        segment(0xE1, &exif);
    }
    // Something large, such as a color profile, and a table with a similar marker.
    segment(0xE2, &vec![0xFF; 60_000]);
    segment(0xC4, &[0; 20]);
    let [h0, h1] = height.to_be_bytes();
    let [w0, w1] = width.to_be_bytes();
    segment(0xC2, &[8, h0, h1, w0, w1, 1, 1, 0x11, 0]);
    file.extend([0xFF, 0xD9]);
    file
}

/// Artist, album and title, in this order everywhere below.
pub type Tags<'a> = [&'a str; 3];

pub fn vorbis_comments(tags: Tags<'_>) -> Vec<u8> {
    let mut comments = Vec::new();
    let mut add = |text: &[u8]| {
        comments.extend(u32::try_from(text.len()).unwrap().to_le_bytes());
        comments.extend(text);
    };
    add(b"fixture");
    let count = 4u32.to_le_bytes();
    let picture = [&b"METADATA_BLOCK_PICTURE="[..], &[b'A'; 9000]].concat();
    let [artist, album, title] = tags;
    let mut texts = Vec::new();
    for text in [
        picture,
        format!("ARTIST={artist}").into_bytes(),
        format!("Album={album}").into_bytes(),
        format!("title={title}").into_bytes(),
    ] {
        texts.extend(u32::try_from(text.len()).unwrap().to_le_bytes());
        texts.extend(text);
    }
    comments.extend(count);
    comments.extend(texts);
    comments
}

pub fn flac(rate: u64, samples: u64, tags: Tags<'_>) -> Vec<u8> {
    let mut file = b"fLaC\0\0\0\x22".to_vec();
    file.extend([0; 10]);
    file.extend((rate << 44 | 1 << 41 | 15 << 36 | samples).to_be_bytes());
    file.extend([0; 16]);
    let comments = vorbis_comments(tags);
    file.extend((0x8400_0000 | u32::try_from(comments.len()).unwrap()).to_be_bytes());
    file.extend(comments);
    file
}

fn ogg_page(serial: u32, position: u64, packet: &[u8], ends: bool) -> Vec<u8> {
    let mut segments = vec![255; packet.len() / 255];
    if ends {
        segments.push(u8::try_from(packet.len() % 255).unwrap());
    }
    let mut page = b"OggS\0\0".to_vec();
    page.extend(position.to_le_bytes());
    page.extend(serial.to_le_bytes());
    page.extend([0; 8]);
    page.push(u8::try_from(segments.len()).unwrap());
    page.extend(segments);
    page.extend(packet);
    page
}

/// Opus sound, or else Vorbis, with the comments spread over two pages.
pub fn ogg(opus: bool, position: u64, tags: Tags<'_>) -> Vec<u8> {
    let (mut head, mut comments) = if opus {
        let mut head = b"OpusHead\x01\x02".to_vec();
        head.extend(312u16.to_le_bytes());
        head.extend(44_100u32.to_le_bytes());
        head.extend([0; 3]);
        (head, b"OpusTags".to_vec())
    } else {
        let mut head = b"\x01vorbis\0\0\0\0\x02".to_vec();
        head.extend(44_100u32.to_le_bytes());
        head.extend([0; 14]);
        (head, b"\x03vorbis".to_vec())
    };
    comments.extend(vorbis_comments(tags));
    head = ogg_page(7, 0, &head, true);
    let (first, second) = comments.split_at(255 * 8);
    let mut file = head;
    file.extend(ogg_page(7, u64::MAX, first, false));
    // Another stream in the same file.
    file.extend(ogg_page(8, 5, b"unrelated", true));
    file.extend(ogg_page(7, 0, second, true));
    file.extend(ogg_page(7, position, &[1; 300], true));
    file.extend(ogg_page(7, u64::MAX, &[1; 255], false));
    file.extend(ogg_page(8, 9_999_999, b"unrelated", true));
    file
}

pub fn wav(seconds: u32, tags: Option<Tags<'_>>) -> Vec<u8> {
    let mut format = vec![1, 0, 1, 0];
    format.extend(8000u32.to_le_bytes());
    format.extend(8000u32.to_le_bytes());
    format.extend([1, 0, 8, 0]);
    let sound = vec![0x80; usize::try_from(seconds * 8000).unwrap()];
    let mut info = b"INFO".to_vec();
    for (id, text) in [b"IART", b"IPRD", b"INAM"]
        .iter()
        .zip(tags.unwrap_or_default())
    {
        info.extend(*id);
        info.extend(u32::try_from(text.len() + 1).unwrap().to_le_bytes());
        info.extend(text.as_bytes());
        info.push(0);
        info.resize(info.len().next_multiple_of(2), 0);
    }
    riff(
        b"WAVE",
        &[(b"fmt ", &format), (b"data", &sound), (b"LIST", &info)],
    )
}

fn synchsafe(size: usize) -> [u8; 4] {
    [21, 14, 7, 0].map(|shift| u8::try_from((size >> shift) & 0x7F).unwrap())
}

/// An ID3 tag with a picture before the texts, each of which is given with its
/// encoding byte.
pub fn id3v2(version: u8, texts: [&[u8]; 3]) -> Vec<u8> {
    let mut frames = Vec::new();
    let mut add = |id: &[u8], data: &[u8]| {
        frames.extend(id);
        let size = u32::try_from(data.len()).unwrap().to_be_bytes();
        match version {
            2 => frames.extend(&size[1..]),
            3 => frames.extend(size),
            _ => frames.extend(synchsafe(data.len())),
        }
        if version > 2 {
            frames.extend([0, 0]);
        }
        frames.extend(data);
    };
    let ids: [&[u8]; 4] = if version == 2 {
        [b"PIC", b"TP1", b"TAL", b"TT2"]
    } else {
        [b"APIC", b"TPE1", b"TALB", b"TIT2"]
    };
    add(ids[0], &[0x55; 9000]);
    for (id, text) in ids[1..].iter().zip(texts) {
        add(id, text);
    }
    // Padding.
    frames.extend([0; 64]);
    let mut tag = vec![b'I', b'D', b'3', version, 0, 0];
    tag.extend(synchsafe(frames.len()));
    tag.extend(frames);
    tag
}

/// Frames of 128 kbit/s at 44.1 kHz, which take 417 bytes and 1152 samples each.
/// `total` goes into a header of its own if given.
pub fn mpeg(frames: usize, total: Option<u32>) -> Vec<u8> {
    let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
    frame.resize(417, 0);
    let mut sound = Vec::new();
    if let Some(total) = total {
        let mut first = frame.clone();
        first[36..44].copy_from_slice(b"Xing\0\0\0\x01");
        first[44..48].copy_from_slice(&total.to_be_bytes());
        sound.extend(first);
    }
    for _ in 0..frames {
        sound.extend(&frame);
    }
    sound
}

pub fn id3v1([artist, album, title]: Tags<'_>) -> Vec<u8> {
    let mut tag = b"TAG".to_vec();
    for text in [title, artist, album] {
        let start = tag.len();
        tag.extend(text.as_bytes());
        tag.resize(start + 30, 0);
    }
    tag.resize(128, 0);
    tag
}

pub fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut atom = u32::try_from(body.len() + 8)
        .unwrap()
        .to_be_bytes()
        .to_vec();
    atom.extend(kind);
    atom.extend(body);
    atom
}

fn handler(kind: &[u8; 4]) -> Vec<u8> {
    let mut body = vec![0; 8];
    body.extend(kind);
    body.extend([0; 12]);
    atom(b"hdlr", &body)
}

fn track(kind: &[u8; 4], width: u32, height: u32, turned: bool) -> Vec<u8> {
    let mut header = vec![0; 40];
    let one = 0x1_0000u32;
    let matrix = if turned {
        [0, one, 0, one.wrapping_neg(), 0, 0, 0, 0, 0x4000_0000]
    } else {
        [one, 0, 0, 0, one, 0, 0, 0, 0x4000_0000]
    };
    for value in matrix.into_iter().chain([width << 16, height << 16]) {
        header.extend(value.to_be_bytes());
    }
    let media = atom(b"mdia", &handler(kind));
    atom(b"trak", &[atom(b"tkhd", &header), media].concat())
}

/// A video whose picture is `turned` when shown, and whose index comes last.
pub fn mp4(size: (u32, u32), turned: bool, ms: u32, tags: Tags<'_>) -> Vec<u8> {
    let mut header = vec![0; 12];
    header.extend(1000u32.to_be_bytes());
    header.extend(ms.to_be_bytes());
    header.extend([0; 80]);
    let kinds = [b"\xA9ART", b"\xA9alb", b"\xA9nam"];
    let items: Vec<u8> = kinds
        .into_iter()
        .zip(tags)
        .flat_map(|(kind, text)| {
            let data = [&[0, 0, 0, 1, 0, 0, 0, 0], text.as_bytes()].concat();
            atom(kind, &atom(b"data", &data))
        })
        .collect();
    let meta = [vec![0; 4], handler(b"mdir"), atom(b"ilst", &items)].concat();
    let movie = [
        atom(b"mvhd", &header),
        track(b"soun", 0, 0, false),
        // Subtitles have a size of their own.
        track(b"sbtl", 1000, 60, false),
        track(b"vide", size.0, size.1, turned),
        atom(b"udta", &atom(b"meta", &meta)),
    ]
    .concat();
    let mut file = atom(b"ftyp", b"isom\0\0\x02\0isom");
    // A box with a 64-bit size.
    file.extend([0, 0, 0, 1]);
    file.extend(b"mdat");
    file.extend(5016u64.to_be_bytes());
    file.extend([0; 5000]);
    file.extend(atom(b"moov", &movie));
    file
}

pub fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    let mut element = id.to_vec();
    element.extend((1 << 56 | u64::try_from(body.len()).unwrap()).to_be_bytes());
    element.extend(body);
    element
}

/// A Matroska file with its tags after the pictures.
pub fn matroska(width: u16, height: u16, ms: f64, [artist, album, title]: Tags<'_>) -> Vec<u8> {
    // Units of 0.1 ms.
    let info = [
        element(&[0x2A, 0xD7, 0xB1], &100_000u32.to_be_bytes()),
        element(&[0x44, 0x89], &(ms * 10.0).to_be_bytes()),
        element(&[0x7B, 0xA9], title.as_bytes()),
    ]
    .concat();
    let picture = [
        element(&[0xB0], &width.to_be_bytes()),
        element(&[0xBA], &height.to_be_bytes()),
    ]
    .concat();
    let tracks = [
        element(&[0xAE], &element(&[0x83], &[2])),
        element(&[0xAE], &element(&[0xE0], &picture)),
    ]
    .concat();
    let simple = |name: &str, text: &str| {
        element(
            &[0x67, 0xC8],
            &[
                element(&[0x45, 0xA3], name.as_bytes()),
                element(&[0x44, 0x87], text.as_bytes()),
            ]
            .concat(),
        )
    };
    let tags = [simple("ARTIST", artist), simple("ALBUM", album)].concat();
    let before = [
        element(&[0x15, 0x49, 0xA9, 0x66], &info),
        element(&[0x16, 0x54, 0xAE, 0x6B], &tracks),
        element(&[0x1F, 0x43, 0xB6, 0x75], &[0; 5000]),
    ]
    .concat();
    let seek_head = |position: u32| {
        let seek = [
            element(&[0x53, 0xAB], &[0x12, 0x54, 0xC3, 0x67]),
            element(&[0x53, 0xAC], &position.to_be_bytes()),
        ]
        .concat();
        element(&[0x11, 0x4D, 0x9B, 0x74], &element(&[0x4D, 0xBB], &seek))
    };
    let position = seek_head(0).len() + before.len();
    let segment = [
        seek_head(u32::try_from(position).unwrap()),
        before,
        element(&[0x12, 0x54, 0xC3, 0x67], &element(&[0x73, 0x73], &tags)),
    ]
    .concat();
    let mut file = element(&[0x1A, 0x45, 0xDF, 0xA3], &[]);
    // The size of a segment is unknown while it is recorded.
    file.extend([0x18, 0x53, 0x80, 0x67, 0xFF]);
    file.extend(segment);
    file
}
