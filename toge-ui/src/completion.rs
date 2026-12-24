//! Suggestions for the filter being typed in the search field.
use toge_core::filters::CustomFilter;
use toge_core::query::{Query, TextTerm, is_media_filter};

const LIMIT: usize = 8;
/// Shorter words are usually ordinary searches.
const MIN_NAME: usize = 2;

struct Filter {
    name: &'static str,
    description: &'static str,
    /// Common values, best first. The first also checks that the query parser
    /// knows the filter at all.
    values: &'static [(&'static str, &'static str)],
    /// The filter stands alone, so the next word is a new term.
    complete: bool,
}

const fn filter(
    name: &'static str,
    description: &'static str,
    values: &'static [(&'static str, &'static str)],
) -> Filter {
    Filter {
        name,
        description,
        values,
        complete: false,
    }
}
const fn switch(name: &'static str, description: &'static str) -> Filter {
    Filter {
        name,
        description,
        values: &[],
        complete: true,
    }
}

const DATES: &[(&str, &str)] = &[
    ("today", "Since midnight"),
    ("yesterday", "The day before"),
    ("thisweek", "This week"),
    ("lastweek", "Last week"),
    ("thismonth", "This month"),
    ("lastmonth", "Last month"),
    ("thisyear", "This year"),
];

const FILTERS: &[Filter] = &[
    filter(
        "ext",
        "File extension",
        &[
            ("pdf", "PDF documents"),
            ("docx", "Word documents"),
            ("xlsx", "Spreadsheets"),
            ("txt", "Plain text"),
            ("md", "Markdown"),
            ("jpg;png", "JPEG and PNG images"),
            ("mp4", "MP4 video"),
            ("zip", "Zip archives"),
        ],
    ),
    filter("dm", "Date modified", DATES),
    filter("dc", "Date created", DATES),
    filter("da", "Date accessed", DATES),
    filter(
        "rc",
        "Recently changed",
        &[
            ("today", "Since midnight"),
            ("last5mins", "In the last 5 minutes"),
            ("last10mins", "In the last 10 minutes"),
            ("last1hour", "In the last hour"),
            ("last24hours", "In the last 24 hours"),
            ("yesterday", "The day before"),
            ("thisweek", "This week"),
        ],
    ),
    filter(
        "runcount",
        "Times opened from Toge",
        &[
            (">0", "Opened before"),
            (">=3", "Opened 3 times or more"),
            (">=10", "Opened 10 times or more"),
            ("0", "Never opened"),
        ],
    ),
    filter(
        "size",
        "File size",
        &[
            (">10mb", "Larger than 10 MB"),
            (">100mb", "Larger than 100 MB"),
            (">1gb", "Larger than 1 GB"),
            ("<1mb", "Smaller than 1 MB"),
            ("<10kb", "Smaller than 10 KB"),
            ("1mb..50mb", "Between 1 and 50 MB"),
            ("empty", "Empty files"),
        ],
    ),
    filter(
        "sort",
        "Result order",
        &[
            ("modified-desc", "Newest first"),
            ("modified-asc", "Oldest first"),
            ("size-desc", "Largest first"),
            ("size-asc", "Smallest first"),
            ("name-asc", "Name, A to Z"),
            ("name-desc", "Name, Z to A"),
            ("path-asc", "Folder path"),
            ("extension-asc", "File extension"),
            ("created-desc", "Recently created"),
            ("accessed-desc", "Recently opened"),
            ("recent-change-desc", "Recently changed"),
            ("run-count-desc", "Most opened"),
        ],
    ),
    filter("path", "Text anywhere in the path", &[]),
    filter("parent", "Directly inside a folder", &[]),
    filter("under", "In a folder or its subfolders", &[]),
    filter("content", "Text inside files", &[]),
    filter(
        "width",
        "Image or video width in pixels",
        &[
            (">=1920", "Full HD or wider"),
            (">=3840", "4K or wider"),
            ("<800", "Narrower than 800 pixels"),
            ("1000..2000", "Between 1000 and 2000 pixels"),
        ],
    ),
    filter(
        "height",
        "Image or video height in pixels",
        &[
            (">=1080", "Full HD or taller"),
            (">=2160", "4K or taller"),
            ("<600", "Lower than 600 pixels"),
            ("720..1080", "Between 720 and 1080 pixels"),
        ],
    ),
    filter(
        "aspect",
        "Width compared with height",
        &[
            ("16:9", "Widescreen"),
            ("4:3", "Classic screen or photo"),
            ("3:2", "Camera photo"),
            ("1:1", "Square, or nearly"),
            ("9:16", "Upright phone video"),
            (">2", "Panorama"),
        ],
    ),
    filter(
        "orientation",
        "Image or video orientation",
        &[
            ("landscape", "Wider than tall"),
            ("portrait", "Taller than wide"),
            ("square", "As wide as tall"),
        ],
    ),
    filter(
        "duration",
        "Length of audio or video",
        &[
            ("<30s", "Shorter than 30 seconds"),
            (">5m", "Longer than 5 minutes"),
            (">1h", "Longer than an hour"),
            ("1m..10m", "Between 1 and 10 minutes"),
        ],
    ),
    filter("artist", "Artist in audio or video tags", &[]),
    filter("album", "Album in audio or video tags", &[]),
    filter("title", "Title in audio or video tags", &[]),
    filter(
        "depth",
        "Number of parent folders",
        &[
            ("<=3", "Up to 3 folders deep"),
            ("1..4", "1 to 4 folders deep"),
            (">5", "More than 5 folders deep"),
        ],
    ),
    filter(
        "attrib",
        "File attributes",
        &[("H", "Hidden"), ("D", "Folders"), ("DH", "Hidden folders")],
    ),
    switch("folder", "Folders only"),
    switch("file", "Files only"),
    switch("case", "Match upper and lower case"),
    switch("ww", "Match whole words"),
    filter("regex", "Regular expression", &[]),
    switch("fuzzy", "Allow approximate matches"),
    switch("dupe", "Files with the same name"),
    switch("sizedupe", "Files with the same size"),
    switch("audio", "Audio files"),
    switch("doc", "Documents"),
    switch("pic", "Pictures"),
    switch("video", "Video files"),
    switch("zip", "Archives"),
];

/// Whether the linked parser treats `token` as a filter and accepts its value,
/// so nothing is suggested that would search for its own text or fail.
fn supported(token: &str) -> bool {
    Query::parse(token).is_ok_and(|query| {
        !query
            .terms
            .iter()
            .any(|term| matches!(term, TextTerm::Substring(text) | TextTerm::Wildcard(text) if text == token))
    })
}

impl Filter {
    fn supported(&self) -> bool {
        // Filters without common values take any text, or need a full path.
        let sample = self.values.first().map_or("/x", |(value, _)| value);
        supported(&format!("{}:{sample}", self.name))
            || (self.complete && supported(&format!("{}:", self.name)))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub description: String,
    /// The whole search text once this suggestion is accepted.
    pub text: String,
    /// Where typing continues, in bytes.
    pub cursor: usize,
    /// A filter name whose value may be suggested next.
    pub expects_value: bool,
}

/// Where the text cursor is after `old` was edited into `new`. The search field
/// does not report its cursor, so it is the end of the changed part.
pub fn edit_position(old: &str, new: &str) -> usize {
    let prefix: usize = old
        .chars()
        .zip(new.chars())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    let suffix: usize = old[prefix..]
        .chars()
        .rev()
        .zip(new[prefix..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(ch, _)| ch.len_utf8())
        .sum();
    new.len() - suffix
}

/// Start of the unquoted word that ends exactly at `cursor`.
fn word_start(raw: &str, cursor: usize) -> Option<usize> {
    if raw[cursor..]
        .chars()
        .next()
        .is_some_and(|ch| !ch.is_whitespace())
    {
        return None;
    }
    let mut start = 0;
    let mut quoted = false;
    for (offset, ch) in raw[..cursor].char_indices() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch.is_whitespace() && !quoted {
            start = offset + ch.len_utf8();
        }
    }
    (!quoted && start < cursor && !raw[start..cursor].contains('"')).then_some(start)
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

pub fn suggest(raw: &str, cursor: usize, custom: &[CustomFilter]) -> Vec<Completion> {
    let Some(start) = word_start(raw, cursor) else {
        return Vec::new();
    };
    let word = &raw[start..cursor];
    let replace = |keep: &str, label: &str, space: bool| {
        let mut text = format!("{}{keep}{label}", &raw[..start]);
        if space && raw[cursor..].is_empty() {
            text.push(' ');
        }
        let cursor_after = text.len();
        text.push_str(&raw[cursor..]);
        (text, cursor_after)
    };
    // Media filters can be negated.
    let (negation, word) = word
        .strip_prefix('!')
        .map_or(("", word), |word| ("!", word));
    let suggested = |name: &str| negation.is_empty() || is_media_filter(&name.to_ascii_lowercase());
    let Some((name, value)) = word.split_once(':') else {
        if word.len() < MIN_NAME {
            return Vec::new();
        }
        // The user's own filters come first.
        let custom = custom.iter().filter_map(|filter| {
            let name = filter.macro_name.as_deref()?;
            Some((name, filter.name.as_str(), true))
        });
        let builtin = FILTERS
            .iter()
            .filter(|filter| starts_with_ignore_case(filter.name, word) && filter.supported())
            .map(|filter| (filter.name, filter.description, filter.complete));
        return custom
            .filter(|(name, ..)| starts_with_ignore_case(name, word))
            .chain(builtin)
            .filter(|(name, ..)| suggested(name))
            .take(LIMIT)
            .map(|(name, description, complete)| {
                let label = format!("{negation}{name}:");
                let (text, cursor) = replace("", &label, complete);
                Completion {
                    label,
                    description: description.into(),
                    text,
                    cursor,
                    expects_value: !complete,
                }
            })
            .collect();
    };
    let Some(filter) = FILTERS
        .iter()
        .find(|filter| filter.name.eq_ignore_ascii_case(name) && suggested(name))
    else {
        return Vec::new();
    };
    // ext: takes a list, so complete its last item.
    let list = if filter.name == "ext" {
        value.rfind(';').map_or(0, |at| at + 1)
    } else {
        0
    };
    let (kept, value) = value.split_at(list);
    let keep = format!("{negation}{name}:{kept}");
    filter
        .values
        .iter()
        .filter(|(candidate, _)| {
            starts_with_ignore_case(candidate, value)
                && !candidate.eq_ignore_ascii_case(value)
                && supported(&format!("{}:{candidate}", filter.name))
        })
        .take(LIMIT)
        .map(|(candidate, description)| {
            let (text, cursor) = replace(&keep, candidate, false);
            Completion {
                label: format!("{negation}{}:{candidate}", filter.name),
                description: (*description).into(),
                text,
                cursor,
                expects_value: false,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(raw: &str) -> Vec<String> {
        suggest(raw, raw.len(), &[])
            .into_iter()
            .map(|completion| completion.label)
            .collect()
    }

    #[test]
    fn filter_names_complete_from_two_letters() {
        assert!(labels("").is_empty());
        assert!(labels("d").is_empty());
        assert_eq!(labels("DE"), ["depth:"]);
        assert_eq!(labels("pa"), ["path:", "parent:"]);
        assert_eq!(labels("un"), ["under:"]);
        assert_eq!(labels("report fi"), ["file:"]);
        assert_eq!(labels("con"), ["content:"]);
        assert_eq!(labels("rc"), ["rc:"]);
        assert_eq!(labels("ru"), ["runcount:"]);
        assert_eq!(labels("wi"), ["width:"]);
        assert_eq!(labels("ar"), ["artist:"]);
        assert_eq!(labels("du"), ["duration:", "dupe:"]);
        assert!(labels("report ").is_empty());
        assert!(labels("fishing").is_empty());
    }

    #[test]
    fn values_narrow_while_typing_and_vanish_once_complete() {
        let dates = labels("dm:");
        assert_eq!(dates[..2], ["dm:today", "dm:yesterday"]);
        assert_eq!(labels("dm:to"), ["dm:today"]);
        assert_eq!(labels("dm:this"), ["dm:thisweek", "dm:thismonth"]);
        assert_eq!(labels("dm:last"), ["dm:lastweek", "dm:lastmonth"]);
        assert_eq!(labels("rc:last1"), ["rc:last10mins", "rc:last1hour"]);
        assert_eq!(labels("runcount:>="), ["runcount:>=3", "runcount:>=10"]);
        assert_eq!(
            labels("sort:r"),
            ["sort:recent-change-desc", "sort:run-count-desc"]
        );
        assert!(labels("content:").is_empty());
        assert!(labels("dm:today").is_empty());
        assert_eq!(
            labels("sort:mod"),
            ["sort:modified-desc", "sort:modified-asc"]
        );
        assert_eq!(labels("size:>10"), ["size:>10mb", "size:>100mb"]);
        assert!(labels("sort:").len() <= LIMIT);
        assert!(labels("path:").is_empty());
        assert!(labels("http:").is_empty());
    }

    #[test]
    fn media_filters_complete_their_values_and_negation() {
        assert_eq!(labels("width:>=1"), ["width:>=1920"]);
        assert_eq!(labels("aspect:1"), ["aspect:16:9", "aspect:1:1"]);
        assert_eq!(labels("orientation:p"), ["orientation:portrait"]);
        assert_eq!(labels("duration:>"), ["duration:>5m", "duration:>1h"]);
        assert!(labels("artist:mi").is_empty());
        assert_eq!(labels("!wi"), ["!width:"]);
        assert_eq!(labels("!Orientation:s"), ["!orientation:square"]);
        let accepted = suggest("song !dur", 9, &[]).remove(0);
        assert_eq!(accepted.text, "song !duration:");
        assert!(accepted.expects_value);
        // Other filters would only become text.
        assert!(labels("!siz").is_empty());
        assert!(labels("!size:>1").is_empty());
        assert!(labels("!").is_empty());
    }

    #[test]
    fn every_suggestion_is_a_filter_the_parser_accepts() {
        for filter in FILTERS {
            let known = labels(filter.name).contains(&format!("{}:", filter.name));
            assert_eq!(known, filter.supported(), "{}", filter.name);
            for completion in suggest(&format!("{}:", filter.name), filter.name.len() + 1, &[]) {
                assert!(supported(&completion.text), "{}", completion.text);
            }
        }
        for name in [
            "ext",
            "dm",
            "rc",
            "runcount",
            "size",
            "sort",
            "path",
            "parent",
            "under",
            "depth",
            "attrib",
            "folder",
            "file",
            "case",
            "ww",
            "regex",
            "content",
            "audio",
            "doc",
            "pic",
            "video",
            "zip",
            "width",
            "height",
            "aspect",
            "orientation",
            "duration",
            "artist",
            "album",
            "title",
        ] {
            assert!(labels(name).contains(&format!("{name}:")), "{name}");
        }
        // Unknown filters would silently search for their own text.
        assert!(!supported("nonsense:"));
        assert!(!supported("dm:someday"));
    }

    #[test]
    fn accepting_replaces_only_the_word_being_typed() {
        let accept = |raw: &str, cursor: usize| suggest(raw, cursor, &[]).remove(0);
        let completion = accept("report ex", 9);
        assert_eq!(
            (completion.text.as_str(), completion.cursor),
            ("report ext:", 11)
        );
        assert!(completion.expects_value);
        let completion = accept("fold", 4);
        // folder: ignores text attached to it, so typing continues after a space.
        assert_eq!(
            (completion.text.as_str(), completion.cursor),
            ("folder: ", 8)
        );
        assert!(!completion.expects_value);
        let completion = accept("dm:y report", 4);
        assert_eq!(
            (completion.text.as_str(), completion.cursor),
            ("dm:yesterday report", 12)
        );
        let completion = accept("ext:doc;pd", 10);
        assert_eq!(completion.text, "ext:doc;pdf");
    }

    #[test]
    fn custom_macros_are_suggested_first_by_name() {
        let filter = |name: &str, macro_name: Option<&str>| CustomFilter {
            name: name.into(),
            macro_name: macro_name.map(Into::into),
            query: "ext:rs".into(),
        };
        let custom = [filter("Rust code", Some("rust")), filter("rules", None)];
        let found = suggest("main RU", 7, &custom);
        let labels: Vec<_> = found.iter().map(|found| found.label.as_str()).collect();
        assert_eq!(labels, ["rust:", "runcount:"]);
        assert_eq!(found[0].description, "Rust code");
        // It stands alone, so typing goes on with the next word.
        assert_eq!(
            (found[0].text.as_str(), found[0].cursor),
            ("main rust: ", 11)
        );
        assert!(!found[0].expects_value);
        assert!(suggest("rust:", 5, &custom).is_empty());
        assert!(suggest("\"ru", 3, &custom).is_empty());
    }

    #[test]
    fn quoted_text_and_words_edited_in_the_middle_are_left_alone() {
        assert!(labels("\"dm:").is_empty());
        assert!(labels("\"my files\" \"ex").is_empty());
        assert!(suggest("external", 2, &[]).is_empty());
        assert_eq!(labels("\"my ex\" ex"), ["ext:"]);
    }

    #[test]
    fn edit_position_follows_insertions_and_deletions() {
        assert_eq!(edit_position("fo", "foo"), 3);
        assert_eq!(edit_position("foo", "fo"), 2);
        assert_eq!(edit_position("d report", "dm report"), 2);
        assert_eq!(edit_position("dmx report", "dm report"), 2);
        assert_eq!(edit_position("", "ext"), 3);
        assert_eq!(edit_position("é b", "éà b"), 4);
        assert_eq!(edit_position("same", "same"), 4);
    }
}
