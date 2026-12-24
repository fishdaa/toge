//! Search controls edit the same raw query that is sent to the daemon.
use slint::{ComponentHandle, ModelRc, VecModel};
use std::ops::Range;
use std::rc::Rc;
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

/// Keep quoted values and quoted literal modifiers together while editing.
fn tokens(raw: &str) -> Vec<&str> {
    token_ranges(raw).map(|range| &raw[range]).collect()
}

fn token_ranges(raw: &str) -> impl Iterator<Item = Range<usize>> {
    let mut result = Vec::new();
    let mut start = None;
    let mut quoted = false;
    for (offset, ch) in raw.char_indices() {
        if ch.is_whitespace() && !quoted {
            if let Some(start) = start.take() {
                result.push(start..offset);
            }
        } else {
            start.get_or_insert(offset);
            if ch == '"' {
                quoted = !quoted;
            }
        }
    }
    if let Some(start) = start {
        result.push(start..raw.len());
    }
    result.into_iter()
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

pub fn set_preset(raw: &str, preset: usize) -> String {
    let Some(Preset { filter, .. }) = PRESETS.get(preset) else {
        return raw.to_string();
    };
    let mut kept: Vec<_> = tokens(raw)
        .into_iter()
        .filter(|token| !modifier(token).is_some_and(|(name, _)| type_filter(&name)))
        .collect();
    if !filter.is_empty() {
        kept.push(filter);
    }
    kept.join(" ")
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
fn pills(raw: &str) -> Vec<Pill> {
    let preset = usize::try_from(preset_index(raw))
        .ok()
        .and_then(|index| PRESETS.get(index));
    token_ranges(raw)
        .filter_map(|range| {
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
fn remove_pill(raw: &str, index: usize) -> String {
    let Some(Pill { range, .. }) = pills(raw).into_iter().nth(index) else {
        return raw.to_string();
    };
    let (before, after) = (raw[..range.start].trim_end(), raw[range.end..].trim_start());
    let space = if before.is_empty() || after.is_empty() {
        ""
    } else {
        " "
    };
    format!("{before}{space}{after}")
}

/// Make the controls show what the query says.
pub fn sync(ui: &crate::AppWindow, raw: &str) {
    let options = Options::of(raw);
    ui.set_match_case(options.case);
    ui.set_match_whole_word(options.whole);
    ui.set_match_path(options.path);
    ui.set_regex_enabled(options.regex);
    ui.set_filter_preset(preset_index(raw));
    let pills: Vec<_> = pills(raw)
        .into_iter()
        .map(|pill| crate::FilterPill {
            name: pill.name.into(),
            value: pill.value.into(),
        })
        .collect();
    // Typing the rest of the query must not rebuild unchanged pills.
    if !slint::Model::iter(&ui.get_filter_pills()).eq(pills.iter().cloned()) {
        ui.set_filter_pills(ModelRc::from(Rc::new(VecModel::from(pills))));
    }
}

fn preset_index(raw: &str) -> i32 {
    let types: Vec<_> = tokens(raw)
        .into_iter()
        .filter(|token| modifier(token).is_some_and(|(name, _)| type_filter(&name)))
        .collect();
    let index = match types.as_slice() {
        [] => 0,
        [token] => PRESETS
            .iter()
            .position(|preset| token.eq_ignore_ascii_case(preset.filter))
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
            apply(&ui, &set_preset(&ui.get_query_text(), preset));
        }
    });
    let weak = ui.as_weak();
    ui.on_filter_removed(move |index| {
        if let Some(ui) = weak.upgrade() {
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            apply(&ui, &remove_pill(&ui.get_query_text(), index));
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
        let raw = set_preset(raw, 6);
        let query = Query::parse(&raw).unwrap();
        assert!(!query.require_folder && !query.require_file);
        assert!(query.ext.unwrap().contains(&"webm".into()));
        assert!(query.match_case);
        assert_eq!(query.parent_filter.as_deref(), Some("/My Files"));
        assert!(raw.contains("\"video:\""));
        assert_eq!(preset_index(&raw), 6);
        let raw = set_preset(&raw, 0);
        assert_eq!(preset_index(&raw), 0);
        assert!(Query::parse(&raw).unwrap().ext.is_none());
        assert_eq!(preset_index("ext:pdf"), 10);
        assert_eq!(set_preset("ext:pdf", 10), "ext:pdf");
    }

    #[test]
    fn code_preset_is_recognized_and_replaced_as_a_whole() {
        let raw = set_preset("folder: main", 8);
        assert_eq!(raw, format!("main {CODE}"));
        assert_eq!(preset_index(&raw), 8);
        assert_eq!(preset_index("ext:rs"), 10);
        assert_eq!(set_preset(&raw, 0), "main");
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
            let raw = set_preset("", preset);
            assert_eq!(match_query(&index, &Query::parse(&raw).unwrap()), expected);
            assert_eq!(
                match_query(&index, &Query::parse(&set_preset(&raw, 0)).unwrap()).len(),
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
        pills(raw)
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
        assert_eq!(labels(&set_preset("main", 8)), ["type=Code"]);
        assert_eq!(labels("file: size:<1kb"), ["type=File", "size=<1kb"]);
        // Several type filters are not a preset.
        assert_eq!(labels("file: ext:rs"), ["file=", "ext=rs"]);
        let raw = remove_pill("song audio:", 0);
        assert_eq!(raw, "song");
        assert_eq!(preset_index(&raw), 0);
    }

    #[test]
    fn removing_a_pill_takes_out_only_its_own_token() {
        let raw = "path:\"my dir\" annual  \"path:my dir\" ext:pdf report path:\"my dir\"";
        assert_eq!(
            remove_pill(raw, 0),
            "annual  \"path:my dir\" ext:pdf report path:\"my dir\""
        );
        assert_eq!(
            remove_pill(raw, 1),
            "path:\"my dir\" annual  \"path:my dir\" report path:\"my dir\""
        );
        assert_eq!(
            remove_pill(raw, 2),
            "path:\"my dir\" annual  \"path:my dir\" ext:pdf report"
        );
        assert_eq!(remove_pill(raw, 3), raw);
        assert_eq!(remove_pill("  size:>1mb  ", 0), "");
        assert_eq!(remove_pill("café content:\"naïve café\" é", 0), "café é");
    }
}
