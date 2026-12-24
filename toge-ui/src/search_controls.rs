//! Search controls edit the same raw query that is sent to the daemon.
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::ops::Range;
use std::rc::Rc;
use toge_core::filters::{self, CustomFilter, words};
use toge_core::query::{Query, SearchMode};

struct Preset {
    label: &'static str,
    /// Names the icon, as in `FileIcon`.
    kind: &'static str,
    filter: &'static str,
}

const fn preset(label: &'static str, kind: &'static str, filter: &'static str) -> Preset {
    Preset {
        label,
        kind,
        filter,
    }
}

/// `AppWindow.filter-preset` is an index into this, or its length when the
/// query's type filters are none of these.
const PRESETS: [Preset; 10] = [
    preset("Everything", "any", ""),
    preset("File", "file", "file:"),
    preset("Folder", "folder", "folder:"),
    preset("Audio", "audio", "audio:"),
    preset("Document", "text", "doc:"),
    preset("Picture", "image", "pic:"),
    preset("Video", "video", "video:"),
    preset("Compressed", "archive", "zip:"),
    preset("Code", "code", CODE),
    preset("Executable", "exec", "exe:"),
];
/// The order in which the popover lists them.
const PRESET_ORDER: [usize; PRESETS.len()] = [0, 3, 7, 4, 9, 1, 2, 5, 6, 8];
const CODE: &str = "ext:rs;ts;tsx;js;jsx;py;go;c;h;cpp;hpp;java;kt;sh;toml;yaml;yml;json;sql;md";

fn tokens(raw: &str) -> Vec<&str> {
    words(raw).map(|range| &raw[range]).collect()
}

fn modifier(token: &str) -> Option<(String, &str)> {
    if token.starts_with('"') {
        return None;
    }
    token
        .split_once(':')
        .map(|(name, value)| (name.to_ascii_lowercase(), value))
}

pub fn set_option(raw: &str, option: &str, enabled: bool) -> String {
    let (positive, negative) = match option {
        "case" => ("case", "nocase"),
        "ww" => ("ww", "noww"),
        "path" => ("path", "nopath"),
        "regex" => ("regex", "noregex"),
        _ => return raw.to_string(),
    };
    let mut kept = Vec::new();
    for token in tokens(raw) {
        if let Some((name, value)) = modifier(token)
            && (name == positive
                || name == negative
                || (option == "regex" && matches!(name.as_str(), "wildcards" | "nowildcards")))
        {
            if option == "path" && !value.is_empty() {
                // A path restriction remains useful even with filename-only matching.
                kept.push(token.to_string());
            } else if option == "regex" && !value.is_empty() {
                kept.push(if enabled {
                    token.to_string()
                } else {
                    value.to_string()
                });
            }
            continue;
        }
        kept.push(token.to_string());
    }
    let rest = kept.join(" ");
    // Off is the default, so the query needs no switch unless something else in
    // it, such as path:value, turns the option on.
    if !enabled && !Options::of(&rest).is_on(option) {
        return rest;
    }
    let modifier = format!("{}:", if enabled { positive } else { negative });
    // Modes must precede text so the parser interprets all its terms consistently.
    // Path switches come last to override a preserved path:value restriction.
    if option == "path" {
        kept.push(modifier);
    } else {
        kept.insert(0, modifier);
    }
    kept.join(" ")
}

fn type_filter(name: &str) -> bool {
    matches!(
        name,
        "file" | "folder" | "ext" | "audio" | "doc" | "exe" | "pic" | "video" | "zip"
    )
}

/// A piece of the query that the controls handle as a whole.
struct Part {
    range: Range<usize>,
    /// The custom filter it stands for, by index.
    custom: Option<usize>,
}

/// The query's words. A macro is a part of its own, also in `rust:parser`, and
/// so are the words of a custom filter that has no macro.
fn parts(raw: &str, custom: &[CustomFilter]) -> Vec<Part> {
    let words: Vec<_> = words(raw).collect();
    let macros = filters::macro_uses(raw, custom);
    let mut parts = Vec::new();
    let mut at = 0;
    while let Some(word) = words.get(at) {
        if let Some((filter, length)) = spelled_out(raw, &words[at..], custom) {
            parts.push(Part {
                range: word.start..words[at + length - 1].end,
                custom: Some(filter),
            });
            at += length;
            continue;
        }
        let mut start = word.start;
        for used in macros
            .iter()
            .filter(|used| word.contains(&used.range.start))
        {
            start = used.range.end;
            parts.push(Part {
                range: used.range.clone(),
                custom: Some(used.filter),
            });
        }
        if start < word.end {
            parts.push(Part {
                range: start..word.end,
                custom: None,
            });
        }
        at += 1;
    }
    parts
}

/// The filter without a macro whose query `found` starts with, and its number of
/// words. Plain words alone are more likely just typed.
fn spelled_out(
    raw: &str,
    found: &[Range<usize>],
    custom: &[CustomFilter],
) -> Option<(usize, usize)> {
    custom
        .iter()
        .enumerate()
        .filter(|(_, filter)| filter.macro_name.is_none())
        .filter_map(|(index, filter)| {
            let query = tokens(&filter.query);
            let same = found.len() >= query.len()
                && query
                    .iter()
                    .zip(found)
                    .all(|(word, range)| *word == &raw[range.clone()]);
            (same && query.iter().any(|word| modifier(word).is_some()))
                .then_some((index, query.len()))
        })
        .max_by_key(|(_, length)| *length)
}

/// Whether a custom filter chooses types of files, as the presets do.
fn restricts_type(filter: &CustomFilter, custom: &[CustomFilter]) -> bool {
    filters::expand(&filter.query, custom)
        .is_ok_and(|query| tokens(&query).into_iter().any(is_type))
}

fn is_type(token: &str) -> bool {
    modifier(token).is_some_and(|(name, _)| type_filter(&name))
}

impl Part {
    fn is_type(&self, raw: &str, custom: &[CustomFilter]) -> bool {
        match self.custom {
            Some(filter) => restricts_type(&custom[filter], custom),
            None => is_type(&raw[self.range.clone()]),
        }
    }
}

/// The parts of the query that `keep` accepts, as separate words.
fn retain(raw: &str, custom: &[CustomFilter], keep: impl Fn(&Part) -> bool) -> String {
    let kept: Vec<_> = parts(raw, custom)
        .into_iter()
        .filter(keep)
        .map(|part| &raw[part.range])
        .collect();
    kept.join(" ")
}

pub fn set_preset(raw: &str, preset: usize, custom: &[CustomFilter]) -> String {
    let Some(Preset { filter, .. }) = PRESETS.get(preset) else {
        return raw.to_string();
    };
    let kept = retain(raw, custom, |part| !part.is_type(raw, custom));
    join(&kept, filter)
}

/// Take the custom filter out of the query, or put it in. One that chooses types
/// of files replaces the others that do.
fn toggle_filter(raw: &str, index: usize, custom: &[CustomFilter]) -> String {
    let Some(filter) = custom.get(index) else {
        return raw.to_string();
    };
    let used = |part: &Part| part.custom == Some(index);
    if parts(raw, custom).iter().any(used) {
        return retain(raw, custom, |part| !used(part));
    }
    let kept = if restricts_type(filter, custom) {
        retain(raw, custom, |part| !part.is_type(raw, custom))
    } else {
        raw.trim().to_string()
    };
    match &filter.macro_name {
        Some(name) => join(&kept, &format!("{name}:")),
        // At the end it would become part of a regular expression.
        None if Options::of(raw).regex => join(&filter.query, &kept),
        None => join(&kept, &filter.query),
    }
}

fn join(first: &str, second: &str) -> String {
    let space = if first.is_empty() || second.is_empty() {
        ""
    } else {
        " "
    };
    format!("{first}{space}{second}")
}

/// The search options a query turns on.
#[derive(Default)]
// Independent switches, one for each toggle in the search field.
#[allow(clippy::struct_excessive_bools)]
struct Options {
    case: bool,
    whole: bool,
    path: bool,
    regex: bool,
}

impl Options {
    fn of(raw: &str) -> Self {
        if let Ok(query) = Query::parse(raw) {
            return Self {
                case: query.match_case,
                whole: query.match_whole_word,
                path: query.match_path,
                regex: query.mode == SearchMode::Regex,
            };
        }
        // Keep controls responsive even while a regex or quoted value is incomplete.
        let mut options = Self::default();
        for token in tokens(raw) {
            if let Some((name, _)) = modifier(token) {
                match name.as_str() {
                    "case" => options.case = true,
                    "nocase" => options.case = false,
                    "ww" => options.whole = true,
                    "noww" => options.whole = false,
                    "path" => options.path = true,
                    "nopath" => options.path = false,
                    "regex" => options.regex = true,
                    "noregex" | "wildcards" => options.regex = false,
                    _ => {}
                }
            }
        }
        options
    }

    fn is_on(&self, option: &str) -> bool {
        match option {
            "case" => self.case,
            "ww" => self.whole,
            "path" => self.path,
            "regex" => self.regex,
            _ => false,
        }
    }
}

/// A filter in the query, shown as a removable pill.
#[derive(Debug, PartialEq, Eq)]
struct Pill {
    name: String,
    value: String,
    /// The bytes of the query that it stands for.
    range: Range<usize>,
}

/// The filters in effect, in query order. Unfinished ones, such as `size:>`, are
/// left out until they mean something; so are plain switches such as `path:`,
/// which the search field shows itself.
fn pills(raw: &str, custom: &[CustomFilter]) -> Vec<Pill> {
    let preset = usize::try_from(preset_index(raw, custom))
        .ok()
        .and_then(|index| PRESETS.get(index));
    parts(raw, custom)
        .into_iter()
        .filter_map(|part| {
            let range = part.range;
            if let Some(filter) = part.custom {
                return Some(Pill {
                    name: "filter".into(),
                    value: custom[filter].name.clone(),
                    range,
                });
            }
            let token = &raw[range.clone()];
            let (name, value) = modifier(token)?;
            let value = value.replace('"', "");
            let filter = match name.as_str() {
                "path" => !value.is_empty(),
                "fuzzy" | "dupe" | "sizedupe" | "dm" | "dc" | "da" | "rc" | "runcount" | "size"
                | "parent" | "infolder" | "nosubfolders" | "depth" | "parents" | "content"
                | "attrib" => true,
                _ => type_filter(&name),
            };
            if !filter || Query::parse(token).is_err() {
                return None;
            }
            // The only type filter is the chosen preset, which has a better name.
            let (name, value) = match preset {
                Some(preset) if type_filter(&name) => ("type".into(), preset.label.into()),
                _ => (name, value),
            };
            Some(Pill { name, value, range })
        })
        .collect()
}

/// The query without its pill number `index`; the rest stays as typed.
fn remove_pill(raw: &str, index: usize, custom: &[CustomFilter]) -> String {
    let Some(Pill { range, .. }) = pills(raw, custom).into_iter().nth(index) else {
        return raw.to_string();
    };
    join(raw[..range.start].trim_end(), raw[range.end..].trim_start())
}

/// Make the controls show what the query says.
pub fn sync(ui: &crate::AppWindow, raw: &str) {
    let file = crate::filters::current();
    let custom = &file.filters;
    let options = Options::of(raw);
    ui.set_match_case(options.case);
    ui.set_match_whole_word(options.whole);
    ui.set_match_path(options.path);
    ui.set_regex_enabled(options.regex);
    ui.set_filter_preset(preset_index(raw, custom));
    let pills: Vec<_> = pills(raw, custom)
        .into_iter()
        .map(|pill| crate::FilterPill {
            name: pill.name.into(),
            value: pill.value.into(),
        })
        .collect();
    // Typing the rest of the query must not rebuild unchanged pills.
    if !ui.get_filter_pills().iter().eq(pills.iter().cloned()) {
        ui.set_filter_pills(ModelRc::from(Rc::new(VecModel::from(pills))));
    }
    let parts = parts(raw, custom);
    let entries = custom_entries(custom, |index| {
        parts.iter().any(|part| part.custom == Some(index))
    });
    if !ui.get_custom_filters().iter().eq(entries.iter().cloned()) {
        ui.set_custom_filters(ModelRc::from(Rc::new(VecModel::from(entries))));
    }
}

/// The custom filters as the windows list them.
pub fn custom_entries(
    custom: &[CustomFilter],
    active: impl Fn(usize) -> bool,
) -> Vec<crate::CustomFilterEntry> {
    custom
        .iter()
        .enumerate()
        .map(|(index, filter)| crate::CustomFilterEntry {
            name: filter.name.as_str().into(),
            macro_name: filter.macro_name.as_deref().unwrap_or_default().into(),
            query: filter.query.as_str().into(),
            active: active(index),
        })
        .collect()
}

fn preset_index(raw: &str, custom: &[CustomFilter]) -> i32 {
    let types: Vec<_> = parts(raw, custom)
        .into_iter()
        .filter(|part| part.is_type(raw, custom))
        .collect();
    let index = match types.as_slice() {
        [] => 0,
        [
            Part {
                range,
                custom: None,
            },
        ] => PRESETS
            .iter()
            .position(|preset| raw[range.clone()].eq_ignore_ascii_case(preset.filter))
            .unwrap_or(PRESETS.len()),
        _ => PRESETS.len(),
    };
    i32::try_from(index).unwrap()
}

/// Put an edited query in the search field and search for it.
fn apply(ui: &crate::AppWindow, raw: &str) {
    ui.set_query_text(raw.into());
    ui.invoke_place_search_cursor(i32::try_from(raw.len()).unwrap_or(i32::MAX));
    sync(ui, raw);
    ui.invoke_query_edited(raw.into());
}

pub fn connect(ui: &crate::AppWindow) {
    let choices: Vec<_> = PRESET_ORDER
        .iter()
        .map(|&index| crate::FilterPreset {
            label: PRESETS[index].label.into(),
            kind: PRESETS[index].kind.into(),
            index: i32::try_from(index).unwrap(),
        })
        .collect();
    ui.set_filter_presets(ModelRc::from(Rc::new(VecModel::from(choices))));
    let weak = ui.as_weak();
    ui.on_search_option(move |option, enabled| {
        if let Some(ui) = weak.upgrade() {
            apply(&ui, &set_option(&ui.get_query_text(), &option, enabled));
        }
    });
    let weak = ui.as_weak();
    ui.on_preset_selected(move |preset| {
        if let Some(ui) = weak.upgrade() {
            let preset = usize::try_from(preset).unwrap_or(usize::MAX);
            let raw = set_preset(
                &ui.get_query_text(),
                preset,
                &crate::filters::current().filters,
            );
            apply(&ui, &raw);
        }
    });
    let weak = ui.as_weak();
    ui.on_filter_removed(move |index| {
        if let Some(ui) = weak.upgrade() {
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            let raw = remove_pill(
                &ui.get_query_text(),
                index,
                &crate::filters::current().filters,
            );
            apply(&ui, &raw);
        }
    });
    let weak = ui.as_weak();
    ui.on_custom_filter_toggled(move |index| {
        if let Some(ui) = weak.upgrade() {
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            let raw = toggle_filter(
                &ui.get_query_text(),
                index,
                &crate::filters::current().filters,
            );
            apply(&ui, &raw);
        }
    });
    let weak = ui.as_weak();
    ui.on_filters_requested(move || {
        if let Some(ui) = weak.upgrade() {
            crate::filters::refresh();
            sync(&ui, &ui.get_query_text());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use toge_core::{Index, matcher::match_query};

    #[test]
    fn options_remove_conflicts_and_respect_quoted_literals() {
        let raw = "nocase: case: ww: noww: \"case:\" parent:\"/My Files\" Report";
        let raw = set_option(raw, "case", true);
        let raw = set_option(&raw, "ww", true);
        let query = Query::parse(&raw).unwrap();
        assert!(query.match_case && query.match_whole_word);
        assert_eq!(query.parent_filter.as_deref(), Some("/My Files"));
        assert!(raw.contains("\"case:\""));
        assert_eq!(raw.matches("ww:").count(), 1);
        assert_eq!(set_option(&raw, "ww", true), raw);
    }

    #[test]
    fn path_switch_preserves_the_directory_restriction() {
        let raw = set_option("path:\"/My Files\" report", "path", false);
        let query = Query::parse(&raw).unwrap();
        assert!(!query.match_path);
        assert_eq!(query.path_filter.as_deref(), Some("/My Files"));
        let raw = set_option(&raw, "path", true);
        assert!(Query::parse(&raw).unwrap().match_path);
        assert_eq!(raw.matches("path:\"/My Files\"").count(), 1);
    }

    #[test]
    fn regex_and_case_controls_change_real_matching() {
        let mut index = Index::new();
        index.insert("/fixture/Report.PDF", false);
        index.insert("/fixture/report.pdf", false);
        index.insert("/fixture/myreport.pdf", false);
        let alternate = set_option("^(report|other)\\.pdf$", "regex", true);
        assert_eq!(
            match_query(&index, &Query::parse(&alternate).unwrap()),
            vec![0, 1]
        );
        let raw = set_option("wildcards: ^Report\\.PDF$", "regex", true);
        assert_eq!(
            match_query(&index, &Query::parse(&raw).unwrap()),
            vec![0, 1]
        );
        let raw = set_option(&raw, "case", true);
        assert_eq!(match_query(&index, &Query::parse(&raw).unwrap()), vec![0]);
        let raw = set_option("regex:\"^Report\\.PDF$\"", "regex", false);
        assert_ne!(Query::parse(&raw).unwrap().mode, SearchMode::Regex);
        assert!(match_query(&index, &Query::parse(&raw).unwrap()).is_empty());
    }

    #[test]
    fn presets_replace_type_filters_without_losing_the_search() {
        let raw = "folder: audio: ext:txt case: parent:\"/My Files\" \"video:\" report";
        let raw = set_preset(raw, 6, &[]);
        let query = Query::parse(&raw).unwrap();
        assert!(!query.require_folder && !query.require_file);
        assert!(query.ext.unwrap().contains(&"webm".into()));
        assert!(query.match_case);
        assert_eq!(query.parent_filter.as_deref(), Some("/My Files"));
        assert!(raw.contains("\"video:\""));
        assert_eq!(preset_index(&raw, &[]), 6);
        let raw = set_preset(&raw, 0, &[]);
        assert_eq!(preset_index(&raw, &[]), 0);
        assert!(Query::parse(&raw).unwrap().ext.is_none());
        assert_eq!(preset_index("ext:pdf", &[]), 10);
        assert_eq!(set_preset("ext:pdf", 10, &[]), "ext:pdf");
    }

    #[test]
    fn code_preset_is_recognized_and_replaced_as_a_whole() {
        let raw = set_preset("folder: main", 8, &[]);
        assert_eq!(raw, format!("main {CODE}"));
        assert_eq!(preset_index(&raw, &[]), 8);
        assert_eq!(preset_index("ext:rs", &[]), 10);
        assert_eq!(set_preset(&raw, 0, &[]), "main");
        let extensions = Query::parse(&raw).unwrap().ext.unwrap();
        for extension in ["rs", "tsx", "py", "hpp", "yml", "md"] {
            assert!(extensions.contains(&extension.into()), "{extension}");
        }
    }

    #[test]
    fn every_preset_matches_its_file_type_and_everything_resets_it() {
        let mut index = Index::new();
        for (name, dir) in [
            ("folder", true),
            ("track.mp3", false),
            ("report.odt", false),
            ("image.avif", false),
            ("clip.webm", false),
            ("data.zip", false),
            ("main.rs", false),
            ("setup.exe", false),
        ] {
            index.insert(&format!("/fixture/{name}"), dir);
        }
        for (preset, expected) in [
            (1, vec![1, 2, 3, 4, 5, 6, 7]),
            (2, vec![0]),
            (3, vec![1]),
            (4, vec![2]),
            (5, vec![3]),
            (6, vec![4]),
            (7, vec![5]),
            (8, vec![6]),
            (9, vec![7]),
        ] {
            let raw = set_preset("", preset, &[]);
            assert_eq!(match_query(&index, &Query::parse(&raw).unwrap()), expected);
            assert_eq!(
                match_query(&index, &Query::parse(&set_preset(&raw, 0, &[])).unwrap()).len(),
                8
            );
        }
    }

    #[test]
    fn the_popover_lists_every_preset_once() {
        let mut order = PRESET_ORDER;
        order.sort_unstable();
        assert!(order.into_iter().eq(0..PRESETS.len()));
    }

    #[test]
    fn switching_an_option_off_leaves_no_redundant_modifier() {
        for option in ["case", "ww", "path", "regex"] {
            let on = set_option("report", option, true);
            assert!(Options::of(&on).is_on(option), "{on}");
            assert_eq!(set_option(&on, option, false), "report");
        }
        // Something else keeps the option on, so it has to be switched off.
        let raw = set_option("path:src report", "path", false);
        assert_eq!(raw, "path:src report nopath:");
    }

    fn labels(raw: &str) -> Vec<String> {
        labels_with(raw, &[])
    }

    fn labels_with(raw: &str, custom: &[CustomFilter]) -> Vec<String> {
        pills(raw, custom)
            .into_iter()
            .map(|pill| format!("{}={}", pill.name, pill.value))
            .collect()
    }

    #[test]
    fn pills_show_the_filters_in_effect() {
        assert!(labels("").is_empty());
        assert!(labels("report \"ext:pdf\" !ext:pdf case: ww: path: regex: sort:size").is_empty());
        assert_eq!(
            labels(
                "ext:pdf;docx dm:thisweek dc:2026-01-02 da:today size:>10mb path:\"my dir\" \
                 rc: rc:last5mins runcount:>=3 parent:/srv depth:2 fuzzy:reprot dupe: sizedupe: content:\"to do\" report"
            ),
            [
                "ext=pdf;docx",
                "dm=thisweek",
                "dc=2026-01-02",
                "da=today",
                "size=>10mb",
                "path=my dir",
                "rc=",
                "rc=last5mins",
                "runcount=>=3",
                "parent=/srv",
                "depth=2",
                "fuzzy=reprot",
                "dupe=",
                "sizedupe=",
                "content=to do",
            ]
        );
        // Filters still being typed do not count yet.
        assert!(labels("ext: size:> dm:tod rc:last5 runcount:> content: path:\"my d").is_empty());
    }

    #[test]
    fn a_preset_is_one_pill_named_after_it() {
        assert_eq!(labels("AUDIO: song"), ["type=Audio"]);
        assert_eq!(labels(&set_preset("main", 8, &[])), ["type=Code"]);
        assert_eq!(labels("file: size:<1kb"), ["type=File", "size=<1kb"]);
        // Several type filters are not a preset.
        assert_eq!(labels("file: ext:rs"), ["file=", "ext=rs"]);
        let raw = remove_pill("song audio:", 0, &[]);
        assert_eq!(raw, "song");
        assert_eq!(preset_index(&raw, &[]), 0);
    }

    #[test]
    fn removing_a_pill_takes_out_only_its_own_token() {
        let raw = "path:\"my dir\" annual  \"path:my dir\" ext:pdf report path:\"my dir\"";
        assert_eq!(
            remove_pill(raw, 0, &[]),
            "annual  \"path:my dir\" ext:pdf report path:\"my dir\""
        );
        assert_eq!(
            remove_pill(raw, 1, &[]),
            "path:\"my dir\" annual  \"path:my dir\" report path:\"my dir\""
        );
        assert_eq!(
            remove_pill(raw, 2, &[]),
            "path:\"my dir\" annual  \"path:my dir\" ext:pdf report"
        );
        assert_eq!(remove_pill(raw, 3, &[]), raw);
        assert_eq!(remove_pill("  size:>1mb  ", 0, &[]), "");
        assert_eq!(
            remove_pill("café content:\"naïve café\" é", 0, &[]),
            "café é"
        );
    }

    fn custom() -> Vec<CustomFilter> {
        [
            ("Rust code", Some("rust"), "ext:rs;toml"),
            ("Recent", Some("new"), "dm:thisweek"),
            ("Big videos", None, "video: size:>1gb"),
            ("Report", None, "annual report"),
        ]
        .map(|(name, macro_name, query)| CustomFilter {
            name: name.into(),
            macro_name: macro_name.map(Into::into),
            query: query.into(),
        })
        .into()
    }

    #[test]
    fn a_custom_filter_is_one_pill_without_its_search_term() {
        let custom = custom();
        let labels = |raw: &str| labels_with(raw, &custom);
        assert_eq!(
            labels("rust:parser size:>1kb"),
            ["filter=Rust code", "size=>1kb"]
        );
        assert_eq!(
            labels("RUST: new: x"),
            ["filter=Rust code", "filter=Recent"]
        );
        // Without a macro it is recognized by its words, unless they are plain.
        assert_eq!(labels("a video: size:>1gb b"), ["filter=Big videos"]);
        assert_eq!(labels("video: size:>2gb"), ["type=Video", "size=>2gb"]);
        assert!(labels("annual report \"rust:\"").is_empty());

        assert_eq!(remove_pill("rust:parser x", 0, &custom), "parser x");
        assert_eq!(remove_pill("a rust:new:b", 1, &custom), "a rust: b");
        assert_eq!(remove_pill("a video: size:>1gb b", 0, &custom), "a b");
    }

    #[test]
    fn choosing_a_custom_filter_puts_it_in_and_takes_it_out() {
        let custom = custom();
        let toggle = |raw: &str, index| toggle_filter(raw, index, &custom);
        assert_eq!(toggle("", 0), "rust:");
        assert_eq!(toggle("parser", 0), "parser rust:");
        assert_eq!(toggle("rust:parser new:", 0), "parser new:");
        assert_eq!(toggle("parser", 2), "parser video: size:>1gb");
        assert_eq!(toggle("parser video: size:>1gb", 2), "parser");
        // Two choices of file types would contradict each other.
        assert_eq!(toggle("audio: song new:", 0), "song new: rust:");
        assert_eq!(toggle("rust:parser", 2), "parser video: size:>1gb");
        assert_eq!(toggle("audio: song", 1), "audio: song new:");
        // It must not become part of the expression.
        let raw = toggle("regex: ^a", 2);
        assert_eq!(raw, "video: size:>1gb regex: ^a");
        assert_eq!(toggle("x", 9), "x");
    }

    #[test]
    fn presets_and_custom_filters_for_types_replace_each_other() {
        let custom = custom();
        assert_eq!(
            set_preset("rust:parser new:", 3, &custom),
            "parser new: audio:"
        );
        assert_eq!(set_preset("rust:parser", 0, &custom), "parser");
        assert_eq!(preset_index("rust:parser", &custom), 10);
        // It says nothing about types.
        assert_eq!(preset_index("new:parser", &custom), 0);
        assert_eq!(preset_index("new: audio:", &custom), 3);
    }
}
