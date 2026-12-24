//! Everything-compatible query parser.
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchMode {
    Substring,
    Wildcard,
    Regex,
    /// Typo-tolerant terms, set by a bare `fuzzy:`.
    Fuzzy,
}

/// Longest `fuzzy:` term in characters; the matcher's scratch rows are this long.
pub const MAX_FUZZY_TERM_LEN: usize = 64;

/// Longest `content:`, `artist:`, `album:` or `title:` text in bytes.
const MAX_CONTENT_LEN: usize = 1024;

/// An `aspect:` of 1 to 1, as aspect ratios are counted in millionths.
pub const ASPECT_ONE: u64 = 1_000_000;

const MAX_REGEX_PATTERN_LEN: usize = 512;
const MAX_REGEX_GROUP_DEPTH: usize = 8;
const MAX_REGEX_ALTERNATIONS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each field mirrors a distinct, independently-set query modifier; grouping them \
              into flags would be a public API break for little benefit"
)]
pub struct Query {
    pub raw: String,
    pub mode: SearchMode,
    pub match_case: bool,
    pub match_whole_word: bool,
    pub match_path: bool,
    pub require_file: bool,
    pub require_folder: bool,
    pub whole_filename: bool,
    /// `dupe:` keeps entries sharing their name with another match.
    pub duplicate_names: bool,
    /// `sizedupe:` keeps files sharing their size with another match.
    pub duplicate_sizes: bool,
    pub terms: Vec<TextTerm>,
    pub ext: Option<Vec<String>>,
    pub path_filter: Option<String>,
    pub parent_filter: Option<String>,
    /// `under:` folders, all of which an entry must be below, at any depth. Full
    /// paths without `.`, `..` or a slash at the end, compared as they are: letter
    /// case always counts. Several narrow each other, so that text added to a query
    /// cannot widen it.
    pub under: Vec<String>,
    pub depth: Option<RangeFilter<u64>>,
    pub size: Option<RangeFilter<u64>>,
    pub date_modified: Option<RangeFilter<i64>>,
    pub date_created: Option<RangeFilter<i64>>,
    pub date_accessed: Option<RangeFilter<i64>>,
    /// `rc:` keeps entries with a live change observed in this period, or at
    /// any time if it is open on both ends.
    pub recent_change: Option<RangeFilter<i64>>,
    /// `runcount:` compares how often entries were opened.
    pub run_count: Option<RangeFilter<u64>>,
    pub attributes: Option<AttributeFilter>,
    /// `content:` texts, all of which a file must contain. The index holds no
    /// file contents, so [`crate::matcher`] ignores this field: callers read
    /// the matching files and test them with a
    /// [`ContentMatcher`](crate::matcher::ContentMatcher).
    pub content: Vec<String>,
    /// `width:`, `duration:`, `artist:` and the like, all of which must hold. The
    /// index holds no media metadata, so [`crate::matcher`] only drops entries
    /// whose type rules them out: callers read the other files and test them with
    /// a [`MediaMatcher`](crate::media::MediaMatcher).
    pub media: Vec<MediaFilter>,
    pub offset: usize,
    pub max_results: usize,
    pub sort: Sort,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextTerm {
    Substring(String),
    Wildcard(String),
    Regex(String),
    /// Matches names that contain something close to this text.
    Fuzzy(String),
    Not(Box<TextTerm>),
    Or(Vec<TextTerm>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeFilter<T> {
    pub min: Option<T>,
    pub max: Option<T>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttributeFilter {
    pub dir: Option<bool>,
    pub hidden: Option<bool>,
    pub readonly: Option<bool>,
    pub system: Option<bool>,
}

/// A test of what an image, audio or video file says about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaFilter {
    /// `!width:>1920` keeps exactly what `width:>1920` does not: also folders,
    /// and files that have no width.
    pub negated: bool,
    pub test: MediaTest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaTest {
    /// Pixels.
    Width(RangeFilter<u64>),
    Height(RangeFilter<u64>),
    /// Width divided by height, in units of 1 / [`ASPECT_ONE`].
    Aspect(RangeFilter<u64>),
    Orientation(Orientation),
    /// Whole seconds, to which durations are rounded.
    Duration(RangeFilter<u64>),
    /// Text in the tag of that name.
    Artist(String),
    Album(String),
    Title(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Landscape,
    Portrait,
    Square,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    NameAsc,
    NameDesc,
    PathAsc,
    PathDesc,
    SizeAsc,
    SizeDesc,
    ModifiedAsc,
    ModifiedDesc,
    CreatedAsc,
    CreatedDesc,
    AccessedAsc,
    AccessedDesc,
    ExtensionAsc,
    ExtensionDesc,
    RecentChangeAsc,
    RecentChangeDesc,
    RunCountAsc,
    RunCountDesc,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            raw: String::new(),
            mode: SearchMode::Substring,
            match_case: false,
            match_whole_word: false,
            match_path: false,
            require_file: false,
            require_folder: false,
            whole_filename: false,
            duplicate_names: false,
            duplicate_sizes: false,
            terms: Vec::new(),
            ext: None,
            path_filter: None,
            parent_filter: None,
            under: Vec::new(),
            depth: None,
            size: None,
            date_modified: None,
            date_created: None,
            date_accessed: None,
            recent_change: None,
            run_count: None,
            attributes: None,
            content: Vec::new(),
            media: Vec::new(),
            offset: 0,
            max_results: usize::MAX,
            sort: Sort::NameAsc,
        }
    }
}

impl Query {
    pub fn parse(input: &str) -> Result<Self, ParseError> {
        Self::parse_at(input, unix_now())
    }

    /// [`Query::parse`] with periods such as `today` as of `now`, in Unix seconds.
    pub fn parse_at(input: &str, now: i64) -> Result<Self, ParseError> {
        let mut query = Query {
            raw: input.to_string(),
            ..Self::default()
        };

        let tokens = tokenize(input)?;
        for token in tokens {
            match token {
                Token::Modifier(name, value) => apply_modifier(&mut query, &name, &value)?,
                Token::Function(name, value) => apply_function(&mut query, &name, &value, now)?,
                Token::Media(name, value, negated) => {
                    let test = parse_media_test(&name, &value)?;
                    query.media.push(MediaFilter { negated, test });
                    // Only files have metadata.
                    query.require_file |= !negated;
                }
                Token::Macro(name) => apply_macro(&mut query, &name),
                Token::Text(text) => add_text_term(&mut query, &text)?,
                Token::Literal(text) => add_term_parts(&mut query, &text)?,
            }
        }

        Ok(query)
    }

    /// Whether the query compares matches with each other (`dupe:`,
    /// `sizedupe:`), so an entry cannot be accepted by looking at it alone.
    /// See [`crate::matcher::retain_duplicates`].
    pub fn filters_duplicates(&self) -> bool {
        self.duplicate_names || self.duplicate_sizes
    }

    /// Whether matches depend on live changes or run counts (`rc:`,
    /// `runcount:`), which change without the entries themselves changing.
    pub fn filters_activity(&self) -> bool {
        self.recent_change.is_some() || self.run_count.is_some()
    }

    /// Whether matches depend on what files contain (`content:`), which the
    /// index cannot answer.
    pub fn filters_content(&self) -> bool {
        !self.content.is_empty()
    }

    /// Whether matches depend on the metadata in media files (`width:`,
    /// `artist:` and the like), which the index does not hold either.
    pub fn filters_media(&self) -> bool {
        !self.media.is_empty()
    }

    /// Whether files have to be read to tell which of them match.
    pub fn reads_files(&self) -> bool {
        self.filters_content() || self.filters_media()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Text(String),
    /// Text that began with a quote, so a leading `!` is not negation.
    Literal(String),
    Modifier(String, String),
    Function(String, String),
    /// Name, value, and whether a `!` came before them.
    Media(String, String, bool),
    Macro(String),
}

fn tokenize(input: &str) -> Result<Vec<Token>, ParseError> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    let mut current = String::new();
    let mut literal = false;
    // `!"artist:x"` excludes that very text.
    let mut excluded_literal = false;

    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\n' | '\r' => {
                if !current.is_empty() {
                    let text = std::mem::take(&mut current);
                    tokens.push(finish_token(text, literal, excluded_literal));
                }
                literal = false;
                excluded_literal = false;
            }
            '"' => {
                literal |= current.is_empty();
                excluded_literal |= current == "!";
                let mut closed = false;
                for qc in chars.by_ref() {
                    if qc == '"' {
                        closed = true;
                        break;
                    }
                    current.push(qc);
                }
                if !closed {
                    return Err(ParseError("unterminated quoted search term".into()));
                }
            }
            _ => current.push(c),
        }
    }

    if !current.is_empty() {
        tokens.push(finish_token(current, literal, excluded_literal));
    }

    Ok(tokens)
}

fn finish_token(text: String, literal: bool, excluded_literal: bool) -> Token {
    if literal {
        Token::Literal(text)
    } else if excluded_literal {
        Token::Text(text)
    } else {
        classify_token(&text)
    }
}

fn classify_token(s: &str) -> Token {
    if let Some((name, value)) = s.split_once(':') {
        if name.is_empty() {
            return Token::Text(s.to_string());
        }
        let name_lower = name.to_lowercase();
        if is_modifier(&name_lower) {
            return Token::Modifier(name_lower, value.to_string());
        }
        if is_function(&name_lower) {
            return Token::Function(name_lower, value.to_string());
        }
        if is_file_type_macro(&name_lower) {
            return Token::Macro(name_lower);
        }
        let bare = name_lower.strip_prefix('!');
        let filter = bare.unwrap_or(&name_lower);
        if is_media_filter(filter) {
            return Token::Media(filter.to_string(), value.to_string(), bare.is_some());
        }
    }
    Token::Text(s.to_string())
}

/// Whether `name:` already means something to the parser, in lower case.
pub fn is_builtin(name: &str) -> bool {
    is_modifier(name) || is_function(name) || is_file_type_macro(name) || is_media_filter(name)
}

/// Whether `name:` is a filter for the metadata of media files, in lower case.
/// A `!` before it negates the filter.
pub fn is_media_filter(name: &str) -> bool {
    matches!(
        name,
        "width" | "height" | "aspect" | "orientation" | "duration" | "artist" | "album" | "title"
    )
}

fn is_modifier(name: &str) -> bool {
    matches!(
        name,
        "case"
            | "nocase"
            | "file"
            | "folder"
            | "path"
            | "nopath"
            | "ww"
            | "noww"
            | "wildcards"
            | "nowildcards"
            | "regex"
            | "noregex"
            | "fuzzy"
            | "nofuzzy"
            | "dupe"
            | "sizedupe"
            | "diacritics"
            | "wholefilename"
            | "nowholefilename"
    )
}

fn is_function(name: &str) -> bool {
    matches!(
        name,
        "ext"
            | "parent"
            | "infolder"
            | "nosubfolders"
            | "under"
            | "size"
            | "dm"
            | "dc"
            | "da"
            | "rc"
            | "runcount"
            | "attrib"
            | "child"
            | "depth"
            | "parents"
            | "empty"
            | "sort"
            | "content"
    )
}

fn is_file_type_macro(name: &str) -> bool {
    matches!(name, "audio" | "doc" | "exe" | "pic" | "video" | "zip")
}

fn apply_modifier(query: &mut Query, name: &str, value: &str) -> Result<(), ParseError> {
    match name {
        "case" => query.match_case = true,
        "nocase" => query.match_case = false,
        "file" => query.require_file = true,
        "folder" => query.require_folder = true,
        "path" => {
            query.match_path = true;
            if !value.is_empty() {
                query.path_filter = Some(value.to_string());
            }
        }
        "nopath" => query.match_path = false,
        "ww" => query.match_whole_word = true,
        "noww" => query.match_whole_word = false,
        "wildcards" => query.mode = SearchMode::Wildcard,
        "regex" => {
            query.mode = SearchMode::Regex;
            if !value.is_empty() {
                validate_regex(value)?;
                query.terms.push(TextTerm::Regex(value.to_string()));
            }
        }
        // `fuzzy:term` affects that term only; a bare `fuzzy:` the ones after it.
        "fuzzy" if value.is_empty() => query.mode = SearchMode::Fuzzy,
        "fuzzy" => {
            let mode = std::mem::replace(&mut query.mode, SearchMode::Fuzzy);
            add_text_term(query, value)?;
            query.mode = mode;
        }
        "dupe" | "sizedupe" => {
            if name == "dupe" {
                query.duplicate_names = true;
            } else {
                query.duplicate_sizes = true;
            }
            if !value.is_empty() {
                add_text_term(query, value)?;
            }
        }
        "nowildcards" | "noregex" | "nofuzzy" => query.mode = SearchMode::Substring,
        "wholefilename" => query.whole_filename = true,
        "nowholefilename" => query.whole_filename = false,
        _ => return Err(ParseError(format!("unsupported search modifier: {name}:"))),
    }
    Ok(())
}

fn apply_function(query: &mut Query, name: &str, value: &str, now: i64) -> Result<(), ParseError> {
    match name {
        "ext" => {
            let exts: Vec<String> = value
                .split(';')
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
            if exts.is_empty() {
                return Err(ParseError("ext: requires at least one extension".into()));
            }
            query.ext = Some(exts);
        }
        "parent" | "infolder" | "nosubfolders" => {
            if value.is_empty() {
                return Err(ParseError(format!("{name}: requires a folder path")));
            }
            query.parent_filter = Some(value.to_string());
        }
        "under" => query.under.push(parse_full_folder(name, value)?),
        "depth" | "parents" => query.depth = Some(parse_count("depth", value)?),
        "size" => query.size = Some(parse_size(value)?),
        "dm" => query.date_modified = Some(parse_date(value, now)?),
        "dc" => query.date_created = Some(parse_date(value, now)?),
        "da" => query.date_accessed = Some(parse_date(value, now)?),
        "rc" => query.recent_change = Some(parse_recent_change(value, now)?),
        "runcount" => {
            query.run_count = Some(if value.trim().is_empty() {
                RangeFilter {
                    min: Some(1),
                    max: None,
                }
            } else {
                parse_count("runcount", value)?
            });
        }
        "attrib" => query.attributes = Some(parse_attributes(value)?),
        "sort" => query.sort = parse_sort(value)?,
        "content" => {
            query.content.push(parse_contained_text(name, value)?);
            // Only files have contents.
            query.require_file = true;
        }
        _ => return Err(ParseError(format!("unsupported search filter: {name}:"))),
    }
    Ok(())
}

/// The full path of a folder, in the spelling of the index.
fn parse_full_folder(name: &str, value: &str) -> Result<String, ParseError> {
    let path = Path::new(value);
    if !path.has_root() || path.components().any(|part| part == Component::ParentDir) {
        return Err(ParseError(format!(
            "{name}: requires the full path of a folder, such as {name}:/home"
        )));
    }
    let path: PathBuf = path.components().collect();
    Ok(path.to_string_lossy().into_owned())
}

/// Text that the filter `name` looks for as it is.
fn parse_contained_text(name: &str, value: &str) -> Result<String, ParseError> {
    if value.is_empty() {
        return Err(ParseError(format!("{name}: requires text to look for")));
    }
    if value.len() > MAX_CONTENT_LEN {
        return Err(ParseError(format!(
            "{name}: text is limited to {MAX_CONTENT_LEN} bytes"
        )));
    }
    Ok(value.to_string())
}

fn parse_media_test(name: &str, value: &str) -> Result<MediaTest, ParseError> {
    let invalid = |examples: &str| {
        let value = value.trim();
        ParseError(if value.is_empty() {
            format!("{name}: requires a value; try {examples}")
        } else {
            format!("invalid {name}: {value}; try {examples}")
        })
    };
    let pixels = || {
        parse_range(name, value, |text| {
            text.trim()
                .parse()
                .map_err(|_| invalid("1920, >=1080 or 1000..2000"))
        })
    };
    Ok(match name {
        "width" => MediaTest::Width(pixels()?),
        "height" => MediaTest::Height(pixels()?),
        "aspect" => {
            let trimmed = value.trim();
            let mut range = parse_range(name, value, |text| {
                parse_ratio(text.trim()).ok_or_else(|| invalid("16:9, 1.5, >1 or 1.3..1.8"))
            })?;
            // Few files have the exact ratio: 1366x768 passes for 16:9.
            // Explicit ranges (such as `1..1` or `1-1`) stay exact.
            let explicit_range = trimmed.contains("..")
                || trimmed.starts_with(['>', '<', '='])
                || trimmed.contains('-');
            if !explicit_range
                && let (Some(min), Some(max)) = (range.min, range.max)
                && min == max
            {
                range = RangeFilter {
                    min: Some(min - min / 100),
                    max: Some(max + max / 100),
                };
            }
            MediaTest::Aspect(range)
        }
        "orientation" => MediaTest::Orientation(match value.trim().to_lowercase().as_str() {
            "landscape" => Orientation::Landscape,
            "portrait" => Orientation::Portrait,
            "square" => Orientation::Square,
            _ => return Err(invalid("landscape, portrait or square")),
        }),
        "duration" => MediaTest::Duration(parse_range(name, value, |text| {
            parse_duration(&text.trim().to_lowercase())
                .ok_or_else(|| invalid("90, 3:30, >5m, 1h30m or 1m..10m"))
        })?),
        "artist" => MediaTest::Artist(parse_contained_text(name, value)?),
        "album" => MediaTest::Album(parse_contained_text(name, value)?),
        "title" => MediaTest::Title(parse_contained_text(name, value)?),
        _ => return Err(ParseError(format!("unsupported search filter: {name}:"))),
    })
}

/// A ratio such as `16:9`, `2.39:1` or `1.5`, in units of 1 / [`ASPECT_ONE`].
fn parse_ratio(text: &str) -> Option<u64> {
    let (width, height) = text.split_once(':').unwrap_or((text, "1"));
    let (width, height) = (parse_millionths(width)?, parse_millionths(height)?);
    let ratio = (width * ASPECT_ONE).checked_div(height)?;
    (ratio > 0).then_some(ratio)
}

/// A decimal number below ten million with up to six decimal places, in millionths.
fn parse_millionths(text: &str) -> Option<u64> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, "0"));
    let digits =
        |text: &str, most| text.len() <= most && text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(whole, 7) || !digits(fraction, 6) || (whole.is_empty() && fraction.is_empty()) {
        return None;
    }
    let whole: u64 = format!("0{whole}").parse().ok()?;
    let fraction: u64 = format!("{fraction:0<6}").parse().ok()?;
    Some(whole * 1_000_000 + fraction)
}

/// Seconds in `90`, `90s`, `5m`, `1h30m`, `3:30` or `1:02:03`.
fn parse_duration(text: &str) -> Option<u64> {
    let number = |text: &str| {
        (text.bytes().all(|byte| byte.is_ascii_digit()))
            .then(|| text.parse::<u64>().ok())
            .flatten()
    };
    if text.contains(':') {
        let parts: Vec<_> = text.split(':').collect();
        if parts.len() > 3 {
            return None;
        }
        let mut total = number(parts[0])?;
        for part in &parts[1..] {
            let part = number(part).filter(|&part| part < 60)?;
            total = total.checked_mul(60)?.checked_add(part)?;
        }
        return Some(total);
    }
    if let Some(seconds) = number(text) {
        return Some(seconds);
    }
    // Each unit once, largest first.
    let mut rest = text;
    let mut total = 0u64;
    for (unit, seconds) in [('h', 3600), ('m', 60), ('s', 1)] {
        if let Some((count, after)) = rest.split_once(unit) {
            total = total.checked_add(number(count)?.checked_mul(seconds)?)?;
            rest = after;
        }
    }
    (rest.is_empty() && !text.is_empty()).then_some(total)
}

fn parse_sort(value: &str) -> Result<Sort, ParseError> {
    match value.trim().to_lowercase().as_str() {
        "name" | "name-asc" => Ok(Sort::NameAsc),
        "name-desc" => Ok(Sort::NameDesc),
        "path" | "path-asc" => Ok(Sort::PathAsc),
        "path-desc" => Ok(Sort::PathDesc),
        "size" | "size-asc" => Ok(Sort::SizeAsc),
        "size-desc" => Ok(Sort::SizeDesc),
        "modified" | "date-modified" | "modified-asc" | "date-modified-asc" => {
            Ok(Sort::ModifiedAsc)
        }
        "modified-desc" | "date-modified-desc" => Ok(Sort::ModifiedDesc),
        "created" | "date-created" | "created-asc" | "date-created-asc" => Ok(Sort::CreatedAsc),
        "created-desc" | "date-created-desc" => Ok(Sort::CreatedDesc),
        "accessed" | "date-accessed" | "accessed-asc" | "date-accessed-asc" => {
            Ok(Sort::AccessedAsc)
        }
        "accessed-desc" | "date-accessed-desc" => Ok(Sort::AccessedDesc),
        "extension" | "ext" | "extension-asc" | "ext-asc" => Ok(Sort::ExtensionAsc),
        "extension-desc" | "ext-desc" => Ok(Sort::ExtensionDesc),
        "recent-change" | "rc" | "recent-change-asc" | "rc-asc" => Ok(Sort::RecentChangeAsc),
        "recent-change-desc" | "rc-desc" => Ok(Sort::RecentChangeDesc),
        "run-count" | "runcount" | "run-count-asc" | "runcount-asc" => Ok(Sort::RunCountAsc),
        "run-count-desc" | "runcount-desc" => Ok(Sort::RunCountDesc),
        other => Err(ParseError(format!("unknown sort: {other}"))),
    }
}

fn apply_macro(query: &mut Query, name: &str) {
    let exts = match name {
        "audio" => "aac;ac3;aiff;flac;m4a;mid;midi;mp3;ogg;ra;wav;wma",
        "doc" => "doc;docx;odt;ods;odp;xls;xlsx;ppt;pptx;pdf;txt;rtf;csv;epub",
        "exe" => "exe;com;bat;cmd;msi;scr;pif",
        "pic" => "avif;bmp;gif;heic;heif;ico;jpg;jpeg;png;psd;svg;tif;tiff;webp",
        "video" => "avi;flv;m4v;mkv;mov;mp4;mpeg;mpg;webm;wmv",
        "zip" => "7z;cab;bz2;gz;rar;tar;tgz;zip",
        _ => return,
    };
    let list: Vec<String> = exts
        .split(';')
        .map(std::string::ToString::to_string)
        .collect();
    query.ext = Some(list);
}

fn add_text_term(query: &mut Query, text: &str) -> Result<(), ParseError> {
    let Some(rest) = text.strip_prefix('!').filter(|rest| !rest.is_empty()) else {
        return add_term_parts(query, text);
    };
    let count = query.terms.len();
    add_term_parts(query, rest)?;
    if query.terms.len() > count
        && let Some(term) = query.terms.pop()
    {
        query.terms.push(TextTerm::Not(Box::new(term)));
    }
    Ok(())
}

fn add_term_parts(query: &mut Query, text: &str) -> Result<(), ParseError> {
    if query.mode == SearchMode::Regex {
        // Alternation belongs to the regex, including groups and escaped pipes.
        validate_regex(text)?;
        query.terms.push(TextTerm::Regex(text.to_string()));
        return Ok(());
    }
    let mut terms = Vec::new();
    for part in text.split('|') {
        if part.is_empty() {
            continue;
        }
        let term = match query.mode {
            _ if part.contains('*') || part.contains('?') => {
                if query.mode != SearchMode::Fuzzy {
                    query.mode = SearchMode::Wildcard;
                }
                TextTerm::Wildcard(part.to_string())
            }
            SearchMode::Fuzzy => {
                // Lowercasing can lengthen a term, and that is what is matched.
                if part.to_lowercase().chars().count() > MAX_FUZZY_TERM_LEN {
                    return Err(ParseError(format!(
                        "fuzzy: terms are limited to {MAX_FUZZY_TERM_LEN} characters"
                    )));
                }
                TextTerm::Fuzzy(part.to_string())
            }
            _ => TextTerm::Substring(part.to_string()),
        };
        terms.push(term);
    }

    match terms.len() {
        0 => {}
        1 => query.terms.push(terms.remove(0)),
        _ => query.terms.push(TextTerm::Or(terms)),
    }
    Ok(())
}

fn parse_size(value: &str) -> Result<RangeFilter<u64>, ParseError> {
    let value = value.trim();
    if let Some((min_s, max_s)) = value.split_once("..") {
        return Ok(RangeFilter {
            min: Some(parse_size_value(min_s.trim())?),
            max: Some(parse_size_value(max_s.trim())?),
        });
    }
    if let Some((min_s, max_s)) = value.split_once('-') {
        return Ok(RangeFilter {
            min: Some(parse_size_value(min_s.trim())?),
            max: Some(parse_size_value(max_s.trim())?),
        });
    }
    if let Some(rest) = value.strip_prefix(">=") {
        return Ok(RangeFilter {
            min: Some(parse_size_value(rest)?),
            max: None,
        });
    }
    if let Some(rest) = value.strip_prefix("<=") {
        return Ok(RangeFilter {
            min: None,
            max: Some(parse_size_value(rest)?),
        });
    }
    if let Some(rest) = value.strip_prefix('>') {
        return Ok(RangeFilter {
            min: Some(parse_size_value(rest)? + 1),
            max: None,
        });
    }
    if let Some(rest) = value.strip_prefix('<') {
        let max = parse_size_value(rest)?.checked_sub(1).ok_or_else(|| {
            ParseError("strictly less than zero bytes is not a valid size filter".into())
        })?;
        return Ok(RangeFilter {
            min: None,
            max: Some(max),
        });
    }
    Ok(RangeFilter {
        min: Some(parse_size_value(value)?),
        max: Some(parse_size_value(value)?),
    })
}

fn parse_size_value(s: &str) -> Result<u64, ParseError> {
    let s = s.trim().to_lowercase();
    if s == "empty" {
        return Ok(0);
    }
    if s == "tiny" {
        return Ok(10 * 1024);
    }
    if s == "small" {
        return Ok(100 * 1024);
    }
    if s == "medium" {
        return Ok(1024 * 1024);
    }
    if s == "large" {
        return Ok(16 * 1024 * 1024);
    }
    if s == "huge" {
        return Ok(128 * 1024 * 1024);
    }
    if s == "gigantic" {
        return Ok(128 * 1024 * 1024 + 1);
    }

    let multiplier = if let Some(num) = s.strip_suffix("gb") {
        (num.trim(), 1_000_000_000u64)
    } else if let Some(num) = s.strip_suffix("mb") {
        (num.trim(), 1_000_000u64)
    } else if let Some(num) = s.strip_suffix("kb") {
        (num.trim(), 1_000u64)
    } else {
        (s.as_str(), 1u64)
    };

    multiplier
        .0
        .parse::<u64>()
        .map(|n| n * multiplier.1)
        .map_err(|_| ParseError(format!("invalid size: {s}")))
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .cast_signed()
}

fn parse_date(value: &str, now: i64) -> Result<RangeFilter<i64>, ParseError> {
    let (start, end) = parse_period(value.trim(), now)?;
    Ok(RangeFilter {
        min: Some(start),
        max: Some(end),
    })
}

/// The first and last second of a named period or an explicit day.
fn parse_period(value: &str, now: i64) -> Result<(i64, i64), ParseError> {
    match date_keyword(&value.to_lowercase(), now) {
        Some(range) => Ok(range),
        None => parse_explicit_date(value),
    }
}

/// The value of `rc:` at time `now`: a period, `last` with a number of minutes,
/// hours, days or weeks, a comparison with a period, or nothing for any time.
fn parse_recent_change(value: &str, now: i64) -> Result<RangeFilter<i64>, ParseError> {
    let value = value.trim();
    let range = |min, max| Ok(RangeFilter { min, max });
    if value.is_empty() {
        return range(None, None);
    }
    if let Some(rest) = value.strip_prefix(">=") {
        return range(Some(parse_period(rest.trim(), now)?.0), None);
    }
    if let Some(rest) = value.strip_prefix("<=") {
        return range(None, Some(parse_period(rest.trim(), now)?.1));
    }
    if let Some(rest) = value.strip_prefix('>') {
        return range(Some(parse_period(rest.trim(), now)?.1 + 1), None);
    }
    if let Some(rest) = value.strip_prefix('<') {
        return range(None, Some(parse_period(rest.trim(), now)?.0 - 1));
    }
    if let Some(seconds) = relative_window(&value.to_lowercase()) {
        // Open-ended, so an open search also shows changes still to come.
        return range(Some(now.saturating_sub(seconds)), None);
    }
    let (start, end) = parse_period(value, now).map_err(|_| {
        ParseError(format!(
            "invalid rc: period: {value}; try today, last10mins, last24hours or >2026-01-31"
        ))
    })?;
    range(Some(start), Some(end))
}

/// Seconds in a window such as `last5mins` or `lasthour`. `lastweek` is not one:
/// it names the previous calendar week.
fn relative_window(keyword: &str) -> Option<i64> {
    let rest = keyword.strip_prefix("last")?;
    let unit_at = rest.find(|ch: char| !ch.is_ascii_digit())?;
    let (count, unit) = rest.split_at(unit_at);
    let seconds = match unit {
        "min" | "mins" | "minute" | "minutes" => 60,
        "hour" | "hours" => 3600,
        "day" | "days" => 86400,
        "week" | "weeks" if !count.is_empty() => 7 * 86400,
        _ => return None,
    };
    let count: i64 = if count.is_empty() {
        1
    } else {
        count.parse().ok()?
    };
    count.checked_mul(seconds)
}

/// The first and last second of the period `keyword` names at time `now`. Days
/// are UTC, weeks start on Monday, and the current week and month include the
/// days still to come.
fn date_keyword(keyword: &str, now: i64) -> Option<(i64, i64)> {
    let today = now.div_euclid(86400);
    // Day 0, 1970-01-01, was a Thursday.
    let monday = today - (today + 3).rem_euclid(7);
    let month_start = today - i64::from(day_of_month(today)) + 1;
    // First day, and the first day after.
    let (first, next) = match keyword {
        "today" => (today, today + 1),
        "yesterday" => (today - 1, today),
        "thisweek" => (monday, monday + 7),
        "lastweek" => (monday - 7, monday),
        "thismonth" => {
            // Day 32 of any month falls in the next one.
            let later = month_start + 31;
            (month_start, later - i64::from(day_of_month(later)) + 1)
        }
        "lastmonth" => {
            let last = month_start - 1;
            (last - i64::from(day_of_month(last)) + 1, month_start)
        }
        _ => return None,
    };
    Some((first * 86400, next * 86400 - 1))
}

/// Day of the month (from 1) of a day counted from 1970-01-01, by the
/// same 400-year-era arithmetic as [`days_since_unix_epoch`].
fn day_of_month(days: i64) -> u32 {
    let days = days + 719_468;
    let doe = days.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let month = (5 * doy + 2) / 153;
    u32::try_from(doy - (153 * month + 2) / 5 + 1).unwrap_or(1)
}

fn parse_explicit_date(value: &str) -> Result<(i64, i64), ParseError> {
    let mut parts = value.split('-');
    let year = parts
        .next()
        .ok_or_else(|| ParseError(format!("invalid date: {value}")))?
        .parse::<i32>()
        .map_err(|_| ParseError(format!("invalid date: {value}")))?;
    let month = parts
        .next()
        .ok_or_else(|| ParseError(format!("invalid date: {value}")))?
        .parse::<u32>()
        .map_err(|_| ParseError(format!("invalid date: {value}")))?;
    let day = parts
        .next()
        .ok_or_else(|| ParseError(format!("invalid date: {value}")))?
        .parse::<u32>()
        .map_err(|_| ParseError(format!("invalid date: {value}")))?;
    if parts.next().is_some() {
        return Err(ParseError(format!("invalid date: {value}")));
    }

    let days = days_since_unix_epoch(year, month, day)
        .ok_or_else(|| ParseError(format!("invalid date: {value}")))?;
    let start = days * 86400;
    Ok((start, start + 86400 - 1))
}

fn days_since_unix_epoch(year: i32, month: u32, day: u32) -> Option<i64> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = days_in_month(year, month);
    if !(1..=max_day).contains(&day) {
        return None;
    }

    let adjust = i32::from(month <= 2);
    let y = i64::from(year - adjust);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// A whole number, a range or a comparison, for the filter `name`.
fn parse_count(name: &str, value: &str) -> Result<RangeFilter<u64>, ParseError> {
    parse_range(name, value, |text| {
        text.parse()
            .map_err(|_| ParseError(format!("invalid {name}: {value}")))
    })
}

/// A value that `number` understands, a range or a comparison, for the filter
/// `name`.
fn parse_range(
    name: &str,
    value: &str,
    number: impl Fn(&str) -> Result<u64, ParseError>,
) -> Result<RangeFilter<u64>, ParseError> {
    let value = value.trim();
    let (min, max) =
        if let Some((min, max)) = value.split_once("..").or_else(|| value.split_once('-')) {
            (Some(number(min)?), Some(number(max)?))
        } else if let Some(rest) = value.strip_prefix(">=") {
            (Some(number(rest)?), None)
        } else if let Some(rest) = value.strip_prefix("<=") {
            (None, Some(number(rest)?))
        } else if let Some(rest) = value.strip_prefix('>') {
            (
                Some(
                    number(rest)?
                        .checked_add(1)
                        .ok_or_else(|| ParseError(format!("{name} is too large")))?,
                ),
                None,
            )
        } else if let Some(rest) = value.strip_prefix('<') {
            (
                None,
                Some(
                    number(rest)?
                        .checked_sub(1)
                        .ok_or_else(|| ParseError(format!("{name} cannot be less than zero")))?,
                ),
            )
        } else {
            let count = number(value)?;
            (Some(count), Some(count))
        };
    if matches!((min, max), (Some(min), Some(max)) if min > max) {
        return Err(ParseError(format!("{name} range is reversed")));
    }
    Ok(RangeFilter { min, max })
}

fn parse_attributes(value: &str) -> Result<AttributeFilter, ParseError> {
    let mut filter = AttributeFilter {
        dir: None,
        hidden: None,
        readonly: None,
        system: None,
    };
    if value.is_empty() {
        return Err(ParseError(
            "attrib: requires D (directory) or H (hidden)".into(),
        ));
    }
    for c in value.to_uppercase().chars() {
        match c {
            'D' => filter.dir = Some(true),
            'H' => filter.hidden = Some(true),
            _ => {
                return Err(ParseError(format!(
                    "unsupported attribute: {c}; supported attributes are D (directory) and H (hidden)"
                )));
            }
        }
    }
    Ok(filter)
}

fn validate_regex(pattern: &str) -> Result<(), ParseError> {
    if pattern.len() > MAX_REGEX_PATTERN_LEN {
        return Err(ParseError(format!(
            "regex too long: {} bytes exceeds {}",
            pattern.len(),
            MAX_REGEX_PATTERN_LEN
        )));
    }

    let mut stack = Vec::new();
    let mut escaped = false;
    let mut group_depth = 0usize;
    let mut max_group_depth = 0usize;
    let mut alternations = 0usize;
    for c in pattern.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match c {
            '\\' => escaped = true,
            '(' => {
                stack.push(c);
                group_depth += 1;
                max_group_depth = max_group_depth.max(group_depth);
            }
            '[' | '{' => stack.push(c),
            ')' => {
                if stack.pop() != Some('(') {
                    return Err(ParseError("unmatched )".into()));
                }
                group_depth = group_depth.saturating_sub(1);
            }
            ']' => {
                if stack.pop() != Some('[') {
                    return Err(ParseError("unmatched ]".into()));
                }
            }
            '}' if stack.pop() != Some('{') => return Err(ParseError("unmatched }".into())),
            '|' => alternations += 1,
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(ParseError("unclosed group".into()));
    }
    if max_group_depth > MAX_REGEX_GROUP_DEPTH {
        return Err(ParseError(format!(
            "regex too complex: group nesting exceeds {MAX_REGEX_GROUP_DEPTH}"
        )));
    }
    if alternations > MAX_REGEX_ALTERNATIONS {
        return Err(ParseError(format!(
            "regex too complex: alternations exceed {MAX_REGEX_ALTERNATIONS}"
        )));
    }
    regex::Regex::new(pattern)
        .map(|_| ())
        .map_err(|e| ParseError(format!("invalid regex: {e}")))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError(pub String);

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for ParseError {}

#[cfg(test)]
mod tests;
