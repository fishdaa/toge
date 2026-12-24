//! Search controls edit the same raw query that is sent to the daemon.
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;
use toge_core::filters::{self, CustomFilter, words};
use toge_core::query::{Query, SearchMode, is_media_filter};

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
pub const CODE: &str =
    "ext:rs;ts;tsx;js;jsx;py;go;c;h;cpp;hpp;java;kt;sh;toml;yaml;yml;json;sql;md";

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

/// A query, and which of its words were put there by choosing a custom filter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Search {
    raw: String,
    picks: Vec<Pick>,
}

/// A custom filter without a macro, chosen from the list. If its words are plain,
/// nothing else tells them from words that were just typed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pick {
    name: String,
    range: Range<usize>,
}

impl Search {
    /// Append `text` as a word of its own, or as part of the last one if `glued`.
    /// It stands for the filter called `pick`, if given.
    fn add(&mut self, text: &str, glued: bool, pick: Option<&str>) {
        if text.is_empty() {
            return;
        }
        if !self.raw.is_empty() && !glued {
            self.raw.push(' ');
        }
        let start = self.raw.len();
        self.raw.push_str(text);
        if let Some(name) = pick {
            self.picks.push(Pick {
                name: name.into(),
                range: start..self.raw.len(),
            });
        }
    }

    fn append(&mut self, other: Self) {
        self.add(&other.raw, false, None);
        let offset = self.raw.len() - other.raw.len();
        self.picks.extend(other.picks.into_iter().map(|pick| Pick {
            range: pick.range.start + offset..pick.range.end + offset,
            ..pick
        }));
    }

    /// Take over an edited text. Chosen filters stay chosen where the edit left
    /// their words alone.
    fn follow(&mut self, raw: &str) {
        if self.raw == raw {
            return;
        }
        let (old, new) = (self.raw.as_bytes(), raw.as_bytes());
        let same_start = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let same_end = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let (old_len, new_len) = (old.len(), new.len());
        let (same_start, same_end) = if new_len < old_len && same_start + same_end > new_len {
            // A deletion whose prefix and suffix overlap is ambiguous: drop picks
            // inside the repeated span so deleting a filter cannot adopt typed words.
            (new_len - same_end, new_len - same_start)
        } else {
            (same_start, same_end)
        };
        let separated = |range: &std::ops::Range<usize>| {
            (range.start == 0 || new[range.start - 1].is_ascii_whitespace())
                && (range.end == new_len || new[range.end].is_ascii_whitespace())
        };
        self.picks.retain_mut(|pick| {
            if pick.range.end <= same_start {
                return separated(&pick.range);
            }
            if pick.range.start < old_len - same_end {
                return false;
            }
            let shifted = pick.range.start + new_len - old_len..pick.range.end + new_len - old_len;
            if !separated(&shifted) {
                return false;
            }
            pick.range = shifted;
            true
        });
        self.raw = raw.into();
    }
}

fn set_option(search: &Search, option: &str, enabled: bool, custom: &[CustomFilter]) -> Search {
    let (positive, negative) = match option {
        "case" => ("case", "nocase"),
        "ww" => ("ww", "noww"),
        "path" => ("path", "nopath"),
        "regex" => ("regex", "noregex"),
        _ => return search.clone(),
    };
    let regex = option == "regex";
    let keep = |token: &str, custom_filter: bool| {
        let switch = modifier(token).filter(|(name, _)| {
            name == positive
                || name == negative
                || (regex && matches!(name.as_str(), "wildcards" | "nowildcards"))
        });
        let text = match switch {
            None => token,
            // A path restriction remains useful even with filename-only matching.
            Some((_, value)) if option == "path" && !value.is_empty() => token,
            Some((_, value)) if regex && !value.is_empty() => {
                if enabled {
                    token
                } else {
                    value
                }
            }
            Some(_) => return None,
        };
        // In an expression `rust:parser` is just text. It must not turn into a
        // filter when the expression becomes a plain search.
        let literal =
            regex && !enabled && !custom_filter && !filters::macro_uses(text, custom).is_empty();
        Some(if literal {
            format!("\"{}\"", text.replace('"', ""))
        } else {
            text.to_string()
        })
    };
    let mut first = Search::default();
    let mut kept = Search::default();
    let mut end = 0;
    for part in parts(search, custom) {
        let text = &search.raw[part.range.clone()];
        let pick = part.pick(custom);
        if regex && enabled && part.custom.is_some() {
            // Before the switch, a filter cannot become part of the expression,
            // as `rust:parser` would.
            first.add(text, false, pick);
            continue;
        }
        let glued = part.range.start == end && !(regex && enabled);
        end = part.range.end;
        let words: Vec<_> = tokens(text)
            .into_iter()
            .filter_map(|token| keep(token, part.custom.is_some()))
            .collect();
        kept.add(&words.join(" "), glued, pick);
    }
    // Off is the default, so the query needs no switch unless something else in
    // it, such as path:value, turns the option on.
    if !enabled && !Options::of(&kept.raw).is_on(option) {
        return kept;
    }
    let modifier = format!("{}:", if enabled { positive } else { negative });
    // Modes must precede text so the parser interprets all its terms consistently.
    // Path switches come last to override a preserved path:value restriction.
    if option == "path" {
        kept.add(&modifier, false, None);
        return kept;
    }
    first.add(&modifier, false, None);
    first.append(kept);
    first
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
    /// Whether that filter was chosen from the list.
    picked: bool,
}

/// The query's words. A macro is a part of its own, also in `rust:parser`, and
/// so are the words of a custom filter that has no macro.
fn parts(search: &Search, custom: &[CustomFilter]) -> Vec<Part> {
    let raw = search.raw.as_str();
    let words: Vec<_> = words(raw).collect();
    let macros = filters::macro_uses(raw, custom);
    let mut parts = Vec::new();
    let mut at = 0;
    while let Some(word) = words.get(at) {
        let picked = picked(search, &words[at..], custom);
        if let Some((filter, length)) = picked.or_else(|| spelled_out(raw, &words[at..], custom)) {
            parts.push(Part {
                range: word.start..words[at + length - 1].end,
                custom: Some(filter),
                picked: picked.is_some(),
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
                picked: false,
            });
        }
        if start < word.end {
            parts.push(Part {
                range: start..word.end,
                custom: None,
                picked: false,
            });
        }
        at += 1;
    }
    parts
}

/// The number of words in the filter's query, if `found` starts with them.
fn spells(raw: &str, found: &[Range<usize>], filter: &CustomFilter) -> Option<usize> {
    let query = tokens(&filter.query);
    let same = !query.is_empty()
        && found.len() >= query.len()
        && query
            .iter()
            .zip(found)
            .all(|(word, range)| *word == &raw[range.clone()]);
    same.then_some(query.len())
}

/// The filter that was chosen from the list for the words that `found` starts
/// with, and their number. The words count no more once they were edited, or the
/// filter was.
fn picked(
    search: &Search,
    found: &[Range<usize>],
    custom: &[CustomFilter],
) -> Option<(usize, usize)> {
    let start = found.first()?.start;
    search
        .picks
        .iter()
        .filter(|pick| pick.range.start == start)
        .find_map(|pick| {
            let index = custom.iter().position(|filter| filter.name == pick.name)?;
            let length = spells(&search.raw, found, &custom[index])?;
            (found[length - 1].end == pick.range.end).then_some((index, length))
        })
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
        .filter(|(_, filter)| {
            filter.macro_name.is_none()
                && tokens(&filter.query)
                    .into_iter()
                    .any(|word| modifier(word).is_some())
        })
        .filter_map(|(index, filter)| Some((index, spells(raw, found, filter)?)))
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

    /// The name of the filter that was chosen from the list for it.
    fn pick<'a>(&self, custom: &'a [CustomFilter]) -> Option<&'a str> {
        self.custom
            .filter(|_| self.picked)
            .map(|filter| custom[filter].name.as_str())
    }
}

/// The parts of the query that `keep` accepts, as separate words.
fn retain(search: &Search, custom: &[CustomFilter], keep: impl Fn(&Part) -> bool) -> Search {
    let mut kept = Search::default();
    for part in parts(search, custom).into_iter().filter(keep) {
        kept.add(&search.raw[part.range.clone()], false, part.pick(custom));
    }
    kept
}

fn set_preset(search: &Search, preset: usize, custom: &[CustomFilter]) -> Search {
    let Some(Preset { filter, .. }) = PRESETS.get(preset) else {
        return search.clone();
    };
    let mut kept = retain(search, custom, |part| !part.is_type(&search.raw, custom));
    kept.add(filter, false, None);
    kept
}

/// Take the custom filter out of the query, or put it in. One that chooses types
/// of files replaces the others that do.
fn toggle_filter(search: &Search, index: usize, custom: &[CustomFilter]) -> Search {
    let Some(filter) = custom.get(index) else {
        return search.clone();
    };
    let used = |part: &Part| part.custom == Some(index);
    if parts(search, custom).iter().any(used) {
        return retain(search, custom, |part| !used(part));
    }
    let mut kept = if restricts_type(filter, custom) {
        retain(search, custom, |part| !part.is_type(&search.raw, custom))
    } else {
        let mut trimmed = search.clone();
        trimmed.follow(search.raw.trim());
        trimmed
    };
    let name = Some(filter.name.as_str());
    match &filter.macro_name {
        Some(name) => kept.add(&format!("{name}:"), false, None),
        // At the end it would become part of a regular expression.
        None if Options::of(&search.raw).regex => {
            let mut first = Search::default();
            first.add(&filter.query, false, name);
            first.append(kept);
            return first;
        }
        None => kept.add(&filter.query, false, name),
    }
    kept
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
fn pills(search: &Search, custom: &[CustomFilter]) -> Vec<Pill> {
    let raw = search.raw.as_str();
    let preset = usize::try_from(preset_index(search, custom))
        .ok()
        .and_then(|index| PRESETS.get(index));
    parts(search, custom)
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
            let is_media = is_media_filter(name.strip_prefix('!').unwrap_or(&name));
            let filter = match name.as_str() {
                "path" => !value.is_empty(),
                "fuzzy" | "dupe" | "sizedupe" | "dm" | "dc" | "da" | "rc" | "runcount" | "size"
                | "parent" | "infolder" | "nosubfolders" | "under" | "depth" | "parents"
                | "content" | "attrib" => true,
                _ => type_filter(&name) || is_media,
            };
            let parsed = filter.then(|| Query::parse(token).ok()).flatten()?;
            if is_media && parsed.media.is_empty() {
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
fn remove_pill(search: &Search, index: usize, custom: &[CustomFilter]) -> Search {
    let mut rest = search.clone();
    if let Some(Pill { range, .. }) = pills(search, custom).into_iter().nth(index) {
        rest.picks.retain(|pick| pick.range != range);
        rest.follow(&join(
            search.raw[..range.start].trim_end(),
            search.raw[range.end..].trim_start(),
        ));
    }
    rest
}

/// What the controls of one window remember about its query.
#[derive(Default)]
pub struct Controls {
    search: RefCell<Search>,
}

impl Controls {
    /// Make the controls show what the query says.
    pub fn sync(&self, ui: &crate::AppWindow, raw: &str) {
        self.search.borrow_mut().follow(raw);
        show(ui, &self.search.borrow());
    }

    /// The query is about to be replaced by another one, in which no filter was
    /// chosen from the list, even if some words are the same.
    pub fn forget(&self) {
        self.search.borrow_mut().picks.clear();
    }

    fn current(&self, ui: &crate::AppWindow) -> Search {
        let mut search = self.search.borrow_mut();
        search.follow(&ui.get_query_text());
        search.clone()
    }

    /// Put an edited query in the search field and search for it.
    fn apply(&self, ui: &crate::AppWindow, search: Search) {
        let raw = slint::SharedString::from(&search.raw);
        self.search.replace(search);
        ui.set_query_text(raw.clone());
        ui.invoke_place_search_cursor(i32::try_from(raw.len()).unwrap_or(i32::MAX));
        self.sync(ui, &raw);
        ui.invoke_query_edited(raw);
    }
}

fn show(ui: &crate::AppWindow, search: &Search) {
    let file = crate::filters::current();
    let custom = &file.filters;
    let options = Options::of(&search.raw);
    ui.set_match_case(options.case);
    ui.set_match_whole_word(options.whole);
    ui.set_match_path(options.path);
    ui.set_regex_enabled(options.regex);
    ui.set_filter_preset(preset_index(search, custom));
    let pills: Vec<_> = pills(search, custom)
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
    let parts = parts(search, custom);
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

fn preset_index(search: &Search, custom: &[CustomFilter]) -> i32 {
    let raw = search.raw.as_str();
    let types: Vec<_> = parts(search, custom)
        .into_iter()
        .filter(|part| part.is_type(raw, custom))
        .collect();
    let index = match types.as_slice() {
        [] => 0,
        [
            Part {
                range,
                custom: None,
                ..
            },
        ] => PRESETS
            .iter()
            .position(|preset| raw[range.clone()].eq_ignore_ascii_case(preset.filter))
            .unwrap_or(PRESETS.len()),
        _ => PRESETS.len(),
    };
    i32::try_from(index).unwrap()
}

pub fn connect(ui: &crate::AppWindow) -> Rc<Controls> {
    let controls = Rc::new(Controls::default());
    let choices: Vec<_> = PRESET_ORDER
        .iter()
        .map(|&index| crate::FilterPreset {
            label: PRESETS[index].label.into(),
            kind: PRESETS[index].kind.into(),
            index: i32::try_from(index).unwrap(),
        })
        .collect();
    ui.set_filter_presets(ModelRc::from(Rc::new(VecModel::from(choices))));
    let (weak, state) = (ui.as_weak(), controls.clone());
    ui.on_search_option(move |option, enabled| {
        if let Some(ui) = weak.upgrade() {
            let custom = &crate::filters::current().filters;
            state.apply(
                &ui,
                set_option(&state.current(&ui), &option, enabled, custom),
            );
        }
    });
    let (weak, state) = (ui.as_weak(), controls.clone());
    ui.on_preset_selected(move |preset| {
        if let Some(ui) = weak.upgrade() {
            let preset = usize::try_from(preset).unwrap_or(usize::MAX);
            let custom = &crate::filters::current().filters;
            state.apply(&ui, set_preset(&state.current(&ui), preset, custom));
        }
    });
    let (weak, state) = (ui.as_weak(), controls.clone());
    ui.on_filter_removed(move |index| {
        if let Some(ui) = weak.upgrade() {
            let index = usize::try_from(index).unwrap_or(usize::MAX);
            let custom = &crate::filters::current().filters;
            state.apply(&ui, remove_pill(&state.current(&ui), index, custom));
        }
    });
    let (weak, state) = (ui.as_weak(), controls.clone());
    ui.on_custom_filter_toggled(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        // The file may have changed since the list was filled, and with it the
        // places of the filters.
        let Some(entry) = usize::try_from(index)
            .ok()
            .and_then(|index| ui.get_custom_filters().row_data(index))
        else {
            return;
        };
        crate::windows::refresh_filters();
        let custom = &crate::filters::current().filters;
        if let Some(index) = custom.iter().position(|filter| entry.name == filter.name) {
            state.apply(&ui, toggle_filter(&state.current(&ui), index, custom));
        } else {
            state.sync(&ui, &ui.get_query_text());
            ui.invoke_show_notice(format!("The filter “{}” no longer exists", entry.name).into());
        }
    });
    let (weak, state) = (ui.as_weak(), controls.clone());
    ui.on_filters_requested(move || {
        if let Some(ui) = weak.upgrade() {
            crate::windows::refresh_filters();
            state.sync(&ui, &ui.get_query_text());
        }
    });
    controls
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filters::testing::Store;
    use slint::platform::{Key, WindowEvent};
    use toge_core::{Index, matcher::match_query};

    /// A query without filters chosen from the list.
    fn typed(raw: &str) -> Search {
        let mut search = Search::default();
        search.follow(raw);
        search
    }

    // Most tests are only about the text.
    fn set_option(raw: &str, option: &str, enabled: bool) -> String {
        super::set_option(&typed(raw), option, enabled, &[]).raw
    }

    fn set_preset(raw: &str, preset: usize, custom: &[CustomFilter]) -> String {
        super::set_preset(&typed(raw), preset, custom).raw
    }

    fn preset_index(raw: &str, custom: &[CustomFilter]) -> i32 {
        super::preset_index(&typed(raw), custom)
    }

    fn remove_pill(raw: &str, index: usize, custom: &[CustomFilter]) -> String {
        super::remove_pill(&typed(raw), index, custom).raw
    }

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
        shown(&typed(raw), custom)
    }

    fn shown(search: &Search, custom: &[CustomFilter]) -> Vec<String> {
        pills(search, custom)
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
                 rc: rc:last5mins runcount:>=3 parent:/srv under:\"/a b\" depth:2 fuzzy:reprot dupe: sizedupe: content:\"to do\" report"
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
                "under=/a b",
                "depth=2",
                "fuzzy=reprot",
                "dupe=",
                "sizedupe=",
                "content=to do",
            ]
        );
        assert_eq!(
            labels(
                "width:>=1920 !Height:<800 aspect:16:9 orientation:portrait duration:3:30..1h artist:\"Miles Davis\" !artist:x album:a title:t"
            ),
            [
                "width=>=1920",
                "!height=<800",
                "aspect=16:9",
                "orientation=portrait",
                "duration=3:30..1h",
                "artist=Miles Davis",
                "!artist=x",
                "album=a",
                "title=t",
            ]
        );
        assert!(
            labels("width:> aspect:16: !duration:5x artist: \"title:x\" !\"title:x\"").is_empty()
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
        let raw = "!artist:\"Miles Davis\" live width:>1920";
        assert_eq!(remove_pill(raw, 0, &[]), "live width:>1920");
        assert_eq!(remove_pill(raw, 1, &[]), "!artist:\"Miles Davis\" live");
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
        let toggle = |raw: &str, index| toggle_filter(&typed(raw), index, &custom).raw;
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

    #[test]
    fn switching_regex_on_keeps_the_filters_in_effect() {
        let custom = custom();
        let set = |raw: &str, on| super::set_option(&typed(raw), "regex", on, &custom).raw;
        for (raw, expected, pills) in [
            ("rust:parser", "rust: regex: parser", 1),
            ("x RUST:^a", "RUST: regex: x ^a", 1),
            ("rust:new:b case:", "rust: new: regex: b case:", 2),
            ("rust:", "rust: regex:", 1),
            ("a video: size:>1gb b", "video: size:>1gb regex: a b", 1),
            // Not a macro, so it is part of the expression.
            ("foo:bar rust:foo:bar", "rust: regex: foo:bar foo:bar", 1),
        ] {
            let raw = set(raw, true);
            assert_eq!(raw, expected);
            assert_eq!(labels_with(&raw, &custom).len(), pills, "{raw}");
            assert_eq!(set(&raw, true), raw);
        }
        let query = filters::parse(&set("rust:parser", true), &custom).unwrap();
        assert_eq!(query.ext.unwrap(), ["rs", "toml"]);
        assert_eq!(
            query.terms,
            [toge_core::query::TextTerm::Regex("parser".into())]
        );
        // Off again, only the space remains.
        assert_eq!(set("rust: regex: parser", false), "rust: parser");
        // The other options leave it as typed.
        let case = super::set_option(&typed("rust:parser"), "case", true, &custom);
        assert_eq!(case.raw, "case: rust:parser");
    }

    #[test]
    fn text_of_a_regular_expression_does_not_become_a_filter() {
        let custom = custom();
        let set = |raw: &str, on| super::set_option(&typed(raw), "regex", on, &custom).raw;
        for raw in ["regex: rust:parser", "regex: ^rust:a|b$"] {
            assert_eq!(set(raw, true), raw);
            assert!(labels_with(raw, &custom).is_empty());
        }
        for raw in ["regex: rust:parser", "regex:rust:parser"] {
            let off = set(raw, false);
            assert_eq!(off, "\"rust:parser\"");
            assert!(labels_with(&off, &custom).is_empty());
            // It is still the same expression.
            let query = filters::parse(&set(&off, true), &custom).unwrap();
            assert!(query.ext.is_none());
            assert_eq!(
                query.terms,
                [toge_core::query::TextTerm::Regex("rust:parser".into())]
            );
        }
        assert_eq!(set("regex: ^a:b$", false), "^a:b$");
    }

    #[test]
    fn a_chosen_filter_of_plain_words_can_be_taken_out_again() {
        let custom = custom();
        let toggle = |search: &Search| toggle_filter(search, 3, &custom);
        let on = toggle(&typed("x"));
        assert_eq!(on.raw, "x annual report");
        assert_eq!(shown(&on, &custom), ["filter=Report"]);
        assert_eq!(toggle(&on), typed("x"));
        assert_eq!(super::remove_pill(&on, 0, &custom), typed("x"));
        // The same words, typed, stay, on either side of it.
        assert!(labels_with("annual report", &custom).is_empty());
        let mut twice = toggle(&typed("annual report"));
        twice.follow("annual report annual report annual report");
        assert_eq!(shown(&twice, &custom), ["filter=Report"]);
        for off in [toggle(&twice), super::remove_pill(&twice, 0, &custom)] {
            assert_eq!(off.raw, "annual report annual report");
            assert!(shown(&off, &custom).is_empty());
        }
        // Deleting the appended filter in one edit must not transfer its pill
        // onto the identical manually typed words.
        let mut deleted = toggle(&typed("annual report"));
        deleted.follow("annual report");
        assert!(shown(&deleted, &custom).is_empty());
    }

    #[test]
    fn a_chosen_filter_stays_chosen_while_the_rest_is_edited() {
        let custom = custom();
        let mut search = toggle_filter(&typed("é"), 3, &custom);
        for raw in [
            "é annual report b",
            "é a annual report b",
            "é all annual report b",
            "annual report b",
        ] {
            search.follow(raw);
            assert_eq!(shown(&search, &custom), ["filter=Report"], "{raw}");
        }
        let regex = super::set_option(&search, "regex", true, &custom);
        assert_eq!(regex.raw, "annual report regex: b");
        assert_eq!(shown(&regex, &custom), ["filter=Report"]);
        for (option, raw) in [
            ("case", "case: annual report b"),
            ("path", "annual report b path:"),
        ] {
            let search = super::set_option(&search, option, true, &custom);
            assert_eq!(search.raw, raw);
            assert_eq!(
                toggle_filter(&search, 3, &custom).raw,
                raw.replace("annual report ", "")
            );
        }
        let audio = super::set_preset(&search, 3, &custom);
        assert_eq!(shown(&audio, &custom), ["filter=Report", "type=Audio"]);
        let both = toggle_filter(&audio, 1, &custom);
        assert_eq!(super::remove_pill(&both, 0, &custom).raw, "b audio: new:");
        // Its words are no longer the filter once they, or it, changed.
        let mut edited = search.clone();
        edited.follow("annual big report b");
        assert!(shown(&edited, &custom).is_empty());
        edited.follow("annual report b");
        assert!(shown(&edited, &custom).is_empty());
        assert!(shown(&search, &custom[..3]).is_empty());
        search.follow("");
        search.follow("annual report");
        assert!(shown(&search, &custom).is_empty());
    }

    /// A search window with its controls, using these filters.
    fn window(filters: &[(&str, &str, &str)]) -> (crate::AppWindow, Rc<Controls>, Store) {
        crate::preview::headless_window(900, 420);
        let store = Store::new(filters);
        let ui = crate::AppWindow::new().unwrap();
        let controls = connect(&ui);
        controls.sync(&ui, "");
        ui.show().unwrap();
        (ui, controls, store)
    }

    #[test]
    fn the_list_toggles_the_filter_it_shows() {
        let report = ("Report", "", "annual report");
        let (ui, controls, store) = window(&[report, ("Rust", "rust", "ext:rs")]);
        ui.set_query_text("x".into());
        ui.invoke_custom_filter_toggled(0);
        assert_eq!(ui.get_query_text(), "x annual report");
        assert_eq!(ui.get_filter_pills().row_data(0).unwrap().value, "Report");
        assert!(ui.get_custom_filters().row_data(0).unwrap().active);
        ui.invoke_custom_filter_toggled(0);
        assert_eq!(ui.get_query_text(), "x");
        assert_eq!(ui.get_filter_pills().row_count(), 0);
        ui.invoke_custom_filter_toggled(0);
        ui.invoke_filter_removed(0);
        assert_eq!(ui.get_query_text(), "x");

        // A search from the history or a bookmark was not chosen here.
        ui.invoke_custom_filter_toggled(0);
        controls.forget();
        controls.sync(&ui, "x annual report");
        assert_eq!(ui.get_filter_pills().row_count(), 0);

        // The file changed after the list was filled.
        ui.set_query_text("x".into());
        store.write(&[("Rust", "rust", "ext:rs"), report]);
        ui.invoke_custom_filter_toggled(0);
        assert_eq!(ui.get_query_text(), "x annual report");
        store.write(&[report]);
        assert_eq!(ui.get_custom_filters().row_data(0).unwrap().name, "Rust");
        ui.invoke_custom_filter_toggled(0);
        assert_eq!(ui.get_query_text(), "x annual report");
        assert!(ui.get_notice().contains("“Rust” no longer exists"));
        assert_eq!(ui.get_custom_filters().row_count(), 1);
    }

    /// The contrast ratio of two opaque colors, as WCAG defines it.
    fn contrast(a: slint::Color, b: slint::Color) -> f64 {
        let luminance = |color: slint::Color| {
            let linear = |channel: u8| {
                let value = f64::from(channel) / 255.0;
                if value <= 0.04045 {
                    value / 12.92
                } else {
                    ((value + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(color.red())
                + 0.7152 * linear(color.green())
                + 0.0722 * linear(color.blue())
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn the_highlighted_filter_stays_in_view_and_stands_out() {
        use crate::preferences::Theme;
        let names: Vec<_> = (0..30).map(|n| format!("Filter {n}")).collect();
        let filters: Vec<_> = names.iter().map(|name| (name.as_str(), "", "x")).collect();
        let (ui, _controls, _store) = window(&filters);
        for theme in [Theme::Light, Theme::Dark] {
            crate::preferences::apply_theme(&ui, theme);
            let colors = ui.global::<crate::Theme>();
            let (accent, surface) = (colors.get_accent(), colors.get_surface());
            assert!(contrast(accent, surface) >= 4.5, "{theme:?}");
            // The lines of the outline: long runs of its color in the popover.
            let outline = || {
                slint::platform::update_timers_and_animations();
                let shot = ui.window().take_snapshot().unwrap();
                let lines: Vec<_> = shot
                    .as_slice()
                    .chunks(900)
                    .enumerate()
                    .filter(|(_, row)| {
                        let same = |p: &&slint::Rgba8Pixel| {
                            (p.r, p.g, p.b) == (accent.red(), accent.green(), accent.blue())
                        };
                        row[44..304].iter().filter(same).count() > 180
                    })
                    .map(|(y, _)| y)
                    .collect();
                lines
            };
            let press = |key: Key| {
                let text = slint::SharedString::from(key);
                ui.window()
                    .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
                ui.window()
                    .dispatch_event(WindowEvent::KeyReleased { text });
            };
            ui.set_filter_open(true);
            let first = outline();
            let last = PRESETS.len() + names.len() - 1;
            for (key, count) in [(Key::DownArrow, last), (Key::UpArrow, last)] {
                for step in 0..=count {
                    let lines = outline();
                    assert!(
                        matches!(lines[..], [top, bottom] if bottom - top == 27),
                        "{theme:?}, step {step}: {lines:?}"
                    );
                    if step < count {
                        press(key);
                    }
                }
            }
            assert_eq!(outline(), first);
            // The keyboard chose the row that was outlined.
            for _ in 0..last {
                press(Key::DownArrow);
            }
            press(Key::Return);
            assert_eq!(ui.get_query_text(), "x");
            assert_eq!(
                ui.get_filter_pills().row_data(0).unwrap().value,
                "Filter 29"
            );
            ui.invoke_filter_removed(0);
        }
    }

    #[test]
    fn double_negated_media_token_is_not_a_media_pill() {
        assert!(labels_with("!!width:1001", &[]).is_empty());
        assert_eq!(labels_with("!width:1001", &[]), ["!width=1001"]);
    }
}
