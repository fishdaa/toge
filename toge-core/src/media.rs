//! What image, audio and video files say about themselves: dimensions, duration,
//! and the artist, album and title in their tags.
//!
//! [`read`] understands the headers of common formats and skips over everything
//! else, so it reads a few KiB of most files whatever their size, and never more
//! than [`READ_BUDGET`]. Damaged and hostile files yield less metadata, not errors.
//! [`MediaMatcher`] tests the result against a query.

use crate::query::{ASPECT_ONE, MediaFilter, MediaTest, Orientation, Query, RangeFilter};
use regex::{Regex, RegexBuilder};
use source::Source;
use std::io::{Read, Seek};

mod audio;
mod image;
mod matroska;
mod mp4;
mod source;

pub use source::READ_BUDGET;

/// Longest tag text that is read, in bytes.
const MAX_TAG_TEXT: u64 = 4096;
/// Most values kept for one tag.
const MAX_TAG_VALUES: usize = 32;

/// Which kinds of metadata something is about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Fields {
    pub dimensions: bool,
    pub duration: bool,
    pub tags: bool,
}

impl Fields {
    const NONE: Self = Self {
        dimensions: false,
        duration: false,
        tags: false,
    };
    const IMAGE: Self = Self {
        dimensions: true,
        ..Self::NONE
    };
    const AUDIO: Self = Self {
        duration: true,
        tags: true,
        ..Self::NONE
    };
    const VIDEO: Self = Self {
        dimensions: true,
        duration: true,
        tags: true,
    };

    /// What files with this extension, in any letter case, can tell. Nothing, if
    /// their format is not supported.
    pub fn of_extension(extension: &str) -> Self {
        let mut lower = [0; 4];
        let Some(lower) = lower.get_mut(..extension.len()) else {
            return Self::NONE;
        };
        lower.copy_from_slice(extension.as_bytes());
        lower.make_ascii_lowercase();
        match &*lower {
            b"png" | b"jpg" | b"jpeg" | b"jpe" | b"jfif" | b"gif" | b"webp" | b"bmp" | b"dib"
            | b"tif" | b"tiff" | b"svg" => Self::IMAGE,
            b"mp3" | b"flac" | b"ogg" | b"oga" | b"opus" | b"wav" | b"m4a" | b"m4b" | b"mka" => {
                Self::AUDIO
            }
            b"mp4" | b"m4v" | b"mov" | b"3gp" | b"mkv" | b"webm" => Self::VIDEO,
            _ => Self::NONE,
        }
    }

    fn of_test(test: &MediaTest) -> Self {
        match test {
            MediaTest::Width(_)
            | MediaTest::Height(_)
            | MediaTest::Aspect(_)
            | MediaTest::Orientation(_) => Self {
                dimensions: true,
                ..Self::NONE
            },
            MediaTest::Duration(_) => Self {
                duration: true,
                ..Self::NONE
            },
            MediaTest::Artist(_) | MediaTest::Album(_) | MediaTest::Title(_) => Self {
                tags: true,
                ..Self::NONE
            },
        }
    }

    #[must_use]
    pub fn intersect(self, other: Self) -> Self {
        Self {
            dimensions: self.dimensions && other.dimensions,
            duration: self.duration && other.duration,
            tags: self.tags && other.tags,
        }
    }

    fn overlap(self, other: Self) -> bool {
        (self.dimensions && other.dimensions)
            || (self.duration && other.duration)
            || (self.tags && other.tags)
    }
}

/// Every extension that [`Fields::of_extension`] knows.
const EXTENSIONS: [&str; 27] = [
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "bmp", "dib", "tif", "tiff", "svg", "mp3",
    "flac", "ogg", "oga", "opus", "wav", "m4a", "m4b", "mka", "mp4", "m4v", "mov", "3gp", "mkv",
    "webm",
];

/// The metadata found in a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaInfo {
    /// Width and height in pixels, as shown: a photo or video marked as turned on
    /// its side has them swapped. Neither is 0.
    pub dimensions: Option<(u32, u32)>,
    pub duration_ms: Option<u64>,
    /// Tags may hold several values.
    pub artist: Vec<String>,
    pub album: Vec<String>,
    pub title: Vec<String>,
}

#[derive(Debug, Clone, Copy)]
enum Tag {
    Artist,
    Album,
    Title,
}

impl MediaInfo {
    /// Drop fields that the file extension does not support.
    pub fn mask(&mut self, allowed: Fields) {
        if !allowed.dimensions {
            self.dimensions = None;
        }
        if !allowed.duration {
            self.duration_ms = None;
        }
        if !allowed.tags {
            self.artist.clear();
            self.album.clear();
            self.title.clear();
        }
    }

    fn set_dimensions(&mut self, width: u64, height: u64) {
        if let (Ok(width @ 1..), Ok(height @ 1..)) = (u32::try_from(width), u32::try_from(height)) {
            self.dimensions = Some((width, height));
        }
    }

    /// The duration of `count` units, of which `rate` make a second.
    fn set_duration(&mut self, count: u64, rate: u64) {
        if count > 0
            && let Some(ms) = (u128::from(count) * 1000).checked_div(u128::from(rate))
            && let Ok(ms) = u64::try_from(ms)
        {
            self.duration_ms = Some(ms);
        }
    }

    /// Add the values in `text`, which some formats separate by NUL.
    fn add_tag(&mut self, tag: Tag, text: &str) {
        let values = match tag {
            Tag::Artist => &mut self.artist,
            Tag::Album => &mut self.album,
            Tag::Title => &mut self.title,
        };
        for value in text.split('\0').map(str::trim) {
            if !value.is_empty()
                && values.len() < MAX_TAG_VALUES
                && !values.iter().any(|known| known == value)
            {
                values.push(value.into());
            }
        }
    }

    fn matches(&self, test: &MediaTest, text: Option<&Regex>) -> bool {
        let tagged = |values: &[String]| {
            text.is_some_and(|text| values.iter().any(|value| text.is_match(value)))
        };
        let dimensions = (self.dimensions).map(|(w, h)| (u64::from(w), u64::from(h)));
        match test {
            MediaTest::Width(range) => dimensions.is_some_and(|(w, _)| in_range(w, range)),
            MediaTest::Height(range) => dimensions.is_some_and(|(_, h)| in_range(h, range)),
            MediaTest::Aspect(range) => {
                dimensions.is_some_and(|(w, h)| in_range(w * ASPECT_ONE / h, range))
            }
            MediaTest::Orientation(orientation) => dimensions.is_some_and(|(w, h)| {
                *orientation
                    == match w.cmp(&h) {
                        std::cmp::Ordering::Greater => Orientation::Landscape,
                        std::cmp::Ordering::Less => Orientation::Portrait,
                        std::cmp::Ordering::Equal => Orientation::Square,
                    }
            }),
            // Encoders pad and trim, so few songs last exactly 3:30.
            MediaTest::Duration(range) => (self.duration_ms)
                .is_some_and(|ms| in_range(ms / 1000 + u64::from(ms % 1000 >= 500), range)),
            MediaTest::Artist(_) => tagged(&self.artist),
            MediaTest::Album(_) => tagged(&self.album),
            MediaTest::Title(_) => tagged(&self.title),
        }
    }
}

fn in_range(value: u64, range: &RangeFilter<u64>) -> bool {
    range.min.is_none_or(|min| value >= min) && range.max.is_none_or(|max| value <= max)
}

/// Whether all `filters` hold for something of this kind, or `None` if that takes
/// reading it.
pub(crate) fn decide_unread<'a>(
    filters: impl IntoIterator<Item = &'a MediaFilter>,
    extension: &str,
    is_dir: bool,
) -> Option<bool> {
    let fields = if is_dir {
        Fields::NONE
    } else {
        Fields::of_extension(extension)
    };
    let mut all_known = true;
    for filter in filters {
        if fields.overlap(Fields::of_test(&filter.test)) {
            all_known = false;
        } else if !filter.negated {
            return Some(false);
        }
    }
    all_known.then_some(true)
}

/// The extensions of all files that may pass `filters`, unless files of other
/// kinds may too.
pub(crate) fn candidate_extensions(filters: &[MediaFilter]) -> Option<Vec<&'static str>> {
    filters.iter().any(|filter| !filter.negated).then(|| {
        EXTENSIONS
            .into_iter()
            .filter(|extension| decide_unread(filters, extension, false) != Some(false))
            .collect()
    })
}

/// Tests files against the media filters of a query. Tags are compared ignoring
/// letter case, for every script, unless the query matches case.
pub struct MediaMatcher {
    /// With the text to look for in tags.
    filters: Vec<(MediaFilter, Option<Regex>)>,
    wanted: Fields,
}

impl MediaMatcher {
    pub fn new(query: &Query) -> Self {
        let mut wanted = Fields::NONE;
        let filters = (query.media.iter())
            .map(|filter| {
                let fields = Fields::of_test(&filter.test);
                wanted.dimensions |= fields.dimensions;
                wanted.duration |= fields.duration;
                wanted.tags |= fields.tags;
                let text = match &filter.test {
                    MediaTest::Artist(text) | MediaTest::Album(text) | MediaTest::Title(text) => {
                        Some(
                            RegexBuilder::new(&regex::escape(text))
                                .case_insensitive(!query.match_case)
                                .build()
                                .expect("tag texts should be length-checked during query parsing"),
                        )
                    }
                    _ => None,
                };
                (filter.clone(), text)
            })
            .collect();
        Self { filters, wanted }
    }

    /// Whether every filter holds for an entry of this kind, or `None` if that takes
    /// reading the file. Folders and files of other types have no metadata.
    pub fn decide_unread(&self, extension: &str, is_dir: bool) -> Option<bool> {
        decide_unread(
            self.filters.iter().map(|(filter, _)| filter),
            extension,
            is_dir,
        )
    }

    /// What [`read`] has to look for.
    pub fn wanted(&self) -> Fields {
        self.wanted
    }

    /// Whether every filter holds for a file with this metadata.
    pub fn matches(&self, info: &MediaInfo) -> bool {
        self.filters
            .iter()
            .all(|(filter, text)| info.matches(&filter.test, text.as_ref()) != filter.negated)
    }
}

/// Read the `wanted` metadata of a file. Its format is told by its first bytes, as
/// many images have the extension of another format.
pub fn read(file: impl Read + Seek, wanted: Fields) -> MediaInfo {
    let mut info = MediaInfo::default();
    // What was found before the damaged part still counts.
    if let Some(mut source) = Source::new(file) {
        let _ = read_format(&mut source, wanted, &mut info);
    }
    info
}

fn read_format<R: Read + Seek>(
    source: &mut Source<R>,
    wanted: Fields,
    info: &mut MediaInfo,
) -> Option<()> {
    let mut start = [0; 12];
    let length = source.len().min(12);
    source.read_exact(0, &mut start[..usize::try_from(length).ok()?])?;
    match &start {
        [0x89, b'P', b'N', b'G', ..] => image::png(source, info),
        [b'G', b'I', b'F', b'8', ..] => image::gif(source, info),
        [0xFF, 0xD8, 0xFF, ..] => image::jpeg(source, info),
        [b'I', b'I', 42, 0, ..] | [b'M', b'M', 0, 42, ..] => image::tiff(source, info),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P'] => image::webp(source, info),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E']
        | [b'R', b'F', b'6', b'4', _, _, _, _, b'W', b'A', b'V', b'E'] => {
            audio::wav(source, wanted, info)
        }
        [b'f', b'L', b'a', b'C', ..] => audio::flac(source, 4, wanted, info),
        [b'O', b'g', b'g', b'S', ..] => audio::ogg(source, wanted, info),
        [0x1A, 0x45, 0xDF, 0xA3, ..] => matroska::read(source, wanted, info),
        [_, _, _, _, b'f', b't', b'y', b'p', ..]
        | [_, _, _, _, b'm', b'o', b'o', b'v', ..]
        | [_, _, _, _, b'm', b'd', b'a', b't', ..]
        | [_, _, _, _, b'w', b'i', b'd', b'e', ..]
        | [_, _, _, _, b'f', b'r', b'e', b'e', ..]
        | [_, _, _, _, b's', b'k', b'i', b'p', ..] => mp4::read(source, wanted, info),
        [b'B', b'M', ..] => image::bmp(source, info),
        [b'I', b'D', b'3', ..] | [0xFF, 0xE0..=0xFF, ..] => audio::mp3(source, wanted, info),
        _ => {
            let text = start.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&start);
            if text.trim_ascii_start().starts_with(b"<") {
                image::svg(source, info)
            } else if wanted.duration || wanted.tags {
                // Some MP3 files start with padding.
                audio::mp3(source, wanted, info)
            } else {
                None
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures;
#[cfg(test)]
mod tests;
