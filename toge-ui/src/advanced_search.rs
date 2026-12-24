//! The advanced search dialog: turns its form into a search as one would type it.
//!
//! [`build`] is a plain function of the form. What was typed is always searched
//! for as text: it is quoted where the parser would read it as something else,
//! and refused where the query syntax has no way to say it.
use crate::{AdvancedSearchErrors, AdvancedSearchForm, AdvancedSearchWindow};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::path::PathBuf;
use std::rc::Rc;
use toge_core::filters;
use toge_core::query::Query;

/// Choices of the dialog's lists, by index: what they are called, and what they
/// add to the search.
type Choice = (&'static str, &'static str);

const FILE_TYPES: [Choice; 9] = [
    ("Any", ""),
    ("Files", "file:"),
    ("Folders", "folder:"),
    ("Images", "pic:"),
    ("Audio", "audio:"),
    ("Video", "video:"),
    ("Documents", "doc:"),
    ("Archives", "zip:"),
    ("Code", crate::search_controls::CODE),
];
const FILES: &str = "file:";
const FOLDERS: &str = "folder:";

const PERIODS: [Choice; 8] = [
    ("Any time", ""),
    ("Today", "today"),
    ("Yesterday", "yesterday"),
    ("This week", "thisweek"),
    ("Last week", "lastweek"),
    ("This month", "thismonth"),
    ("Last month", "lastmonth"),
    ("On a date…", CUSTOM_PERIOD),
];
/// Takes the date from its own field.
const CUSTOM_PERIOD: &str = "custom";

const ORIENTATIONS: [Choice; 4] = [
    ("Any", ""),
    ("Landscape", "landscape"),
    ("Portrait", "portrait"),
    ("Square", "square"),
];

/// The second part names what the comparison needs: a lower or an upper limit.
const SIZE_MODES: [Choice; 4] = [
    ("Any size", ""),
    ("At least", "min"),
    ("At most", "max"),
    ("Between", "min max"),
];

/// Largest last. The parser knows bytes without a unit only.
const SIZE_UNITS: [(&str, &str, u64); 4] = [
    ("B", "", 1),
    ("KB", "kb", 1_000),
    ("MB", "mb", 1_000_000),
    ("GB", "gb", 1_000_000_000),
];
const MEGABYTES: i32 = 2;

/// The filters for media files that take what was typed: name, label, the field
/// and where its problem goes.
type MediaField = (
    &'static str,
    &'static str,
    fn(&AdvancedSearchForm) -> &str,
    fn(&mut AdvancedSearchErrors) -> &mut SharedString,
);
const MEDIA_FIELDS: [MediaField; 7] = [
    ("width", "Width", |form| &form.width, |e| &mut e.width),
    ("height", "Height", |form| &form.height, |e| &mut e.height),
    ("aspect", "Aspect", |form| &form.aspect, |e| &mut e.aspect),
    (
        "duration",
        "Duration",
        |form| &form.duration,
        |e| &mut e.duration,
    ),
    ("artist", "Artist", |form| &form.artist, |e| &mut e.artist),
    ("album", "Album", |form| &form.album, |e| &mut e.album),
    ("title", "Title", |form| &form.title, |e| &mut e.title),
];

/// The form with nothing filled in.
pub fn blank() -> AdvancedSearchForm {
    AdvancedSearchForm {
        subfolders: true,
        size_unit: MEGABYTES,
        ..AdvancedSearchForm::default()
    }
}

/// What a form means.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Built {
    /// The search, without the fields that have a problem.
    pub query: String,
    pub errors: AdvancedSearchErrors,
    /// The first problem, with the name of its field.
    pub problem: Option<String>,
}

impl Built {
    /// Whether there is something to search for, and nothing left to correct.
    pub fn is_ready(&self) -> bool {
        self.problem.is_none() && !self.query.is_empty()
    }

    /// Take the text of one field, or note what is wrong with it.
    fn field(
        &mut self,
        label: &str,
        slot: impl Fn(&mut AdvancedSearchErrors) -> &mut SharedString,
        text: Result<String, String>,
    ) -> String {
        text.unwrap_or_else(|problem| {
            *slot(&mut self.errors) = problem.as_str().into();
            self.problem
                .get_or_insert_with(|| format!("{label}: {problem}"));
            String::new()
        })
    }
}

/// The search that `form` describes. `home` is what `~` stands for in a folder.
pub fn build(form: &AdvancedSearchForm, home: &str) -> Built {
    let mut built = Built::default();
    let words = [
        built.field(
            "All of these words",
            |e| &mut e.all_words,
            all_words(&form.all_words, form.regex),
        ),
        built.field(
            "Exact phrase",
            |e| &mut e.exact_phrase,
            exact_phrase(&form.exact_phrase, form.regex),
        ),
        built.field(
            "Any of these words",
            |e| &mut e.any_words,
            any_words(&form.any_words, form.regex),
        ),
        built.field(
            "None of these words",
            |e| &mut e.none_words,
            none_words(&form.none_words, form.regex),
        ),
    ];
    let words = join(&words);

    let folder = built.field(
        "Located in",
        |e| &mut e.folder,
        folder(&form.folder, form.subfolders, home),
    );
    let extensions = built.field(
        "Extensions",
        |e| &mut e.extensions,
        extensions(&form.extensions, choice(&FILE_TYPES, form.file_type)),
    );
    let size = built.field("Size", |e| &mut e.size, size(form));
    let modified = built.field("Date modified", |e| &mut e.modified, modified(form));
    let content = built.field(
        "Content contains",
        |e| &mut e.content,
        filter("content", &form.content),
    );
    let mut media: Vec<_> = MEDIA_FIELDS
        .iter()
        .map(|(name, label, value, slot)| built.field(label, slot, filter(name, value(form))))
        .collect();
    media.push(prefixed(
        "orientation",
        choice(&ORIENTATIONS, form.orientation).1,
    ));
    let media = join(&media);

    let file_type = choice(&FILE_TYPES, form.file_type);
    let files_only = [&form.extensions, &form.content]
        .iter()
        .any(|text| !text.trim().is_empty())
        || media_count(form) > 0;
    let file_type = built.field(
        "File type",
        |e| &mut e.file_type,
        if file_type.1 == FOLDERS && files_only {
            Err("Folders have no extension, contents or media metadata".into())
        } else if file_type.1 != FILES && !extensions.is_empty() {
            // The extensions are some of the type's own, and replace them.
            Ok(String::new())
        } else {
            Ok(file_type.1.into())
        },
    );

    // Options come only with something that they change.
    let option = |on: bool, text: &str| if on { text } else { "" }.to_string();
    let has_words = !words.is_empty();
    let tags = [&form.artist, &form.album, &form.title];
    let has_case = has_words
        || !folder.is_empty()
        || !content.is_empty()
        || tags.iter().any(|t| !blank_text(t));
    let in_path = folder.starts_with("path:");
    built.query = join(&[
        option(form.match_case && has_case, "case:"),
        option(form.whole_words && has_words, "ww:"),
        option(form.regex && has_words, "regex:"),
        words,
        folder,
        // `path:/folder/` would match the words with the whole path too.
        option(in_path && has_words && !form.match_path, "nopath:"),
        option(!in_path && has_words && form.match_path, "path:"),
        file_type,
        extensions,
        size,
        modified,
        content,
        media,
    ]);
    // Every part was checked already, so this only guards against mistakes here.
    if let Err(error) = parse(&built.query) {
        built.problem.get_or_insert(error);
    }
    built
}

/// How many of the fields for media files are filled in.
fn media_count(form: &AdvancedSearchForm) -> usize {
    MEDIA_FIELDS
        .iter()
        .filter(|(_, _, value, _)| !blank_text(value(form)))
        .count()
        + usize::from(!choice(&ORIENTATIONS, form.orientation).1.is_empty())
}

fn choice<const N: usize>(choices: &[Choice; N], index: i32) -> Choice {
    usize::try_from(index)
        .ok()
        .and_then(|index| choices.get(index))
        .copied()
        .unwrap_or(choices[0])
}

fn blank_text(text: &str) -> bool {
    text.trim().is_empty()
}

fn join(parts: &[String]) -> String {
    let parts: Vec<_> = parts
        .iter()
        .map(String::as_str)
        .filter(|part| !part.is_empty())
        .collect();
    parts.join(" ")
}

/// `name:value`, or nothing without a value.
fn prefixed(name: &str, value: &str) -> String {
    if value.is_empty() {
        String::new()
    } else {
        format!("{name}:{value}")
    }
}

/// Parse part of the search. A message fit for a line below a field if it fails.
fn parse(query: &str) -> Result<Query, String> {
    Query::parse(query).map_err(|error| {
        // Errors of regular expressions draw the place over several lines.
        let last = error.0.lines().last().unwrap_or_default().trim();
        let last = last.strip_prefix("error: ").unwrap_or(last);
        let mut chars = last.chars();
        chars.next().map_or_else(String::new, |first| {
            first.to_uppercase().chain(chars).collect()
        })
    })
}

/// `text` in quotes unless it consists of letters, digits and `also`.
fn quote(text: &str, also: &str) -> String {
    if text
        .chars()
        .all(|ch| ch.is_alphanumeric() || also.contains(ch))
    {
        text.into()
    } else {
        format!("\"{text}\"")
    }
}

/// Text to look for. A colon could make it a filter and `!` would exclude it, so
/// both need quotes.
fn quote_words(text: &str) -> String {
    quote(text, r"-_.,;/~+@#%&=<>*?()[]{}^$\'|")
}

/// The value of a filter, where a colon and `!` are nothing special any more.
fn quote_value(text: &str) -> String {
    quote(text, r"-_.,;/~+@#%&=<>*?()[]{}^$\'|:!")
}

/// Quotes have no escape: inside a search they always start or end quoted text.
fn refuse_quotes(text: &str) -> Result<(), String> {
    if text.contains('"') {
        Err("Quotation marks cannot be searched for".into())
    } else {
        Ok(())
    }
}

/// The words of a field. Quotes keep words together, as they do in a search.
fn split_words(text: &str) -> Result<Vec<String>, String> {
    if text.matches('"').count() % 2 == 1 {
        return Err("Add the missing quotation mark".into());
    }
    Ok(filters::words(text)
        .map(|range| text[range].replace('"', ""))
        .filter(|word| !blank_text(word))
        .collect())
}

/// Whether `word` works as a regular expression on its own.
fn check_regex(word: &str) -> Result<(), String> {
    parse(&format!("regex: {}", quote_words(word))).map(|_| ())
}

fn all_words(text: &str, regex: bool) -> Result<String, String> {
    if blank_text(text) {
        return Ok(String::new());
    }
    if regex {
        // One expression, in which spaces and quotes are ordinary.
        let expression = escape_quotes(text);
        check_regex(&expression)?;
        return Ok(quote_words(&expression));
    }
    let words = split_words(text)?;
    if words.iter().any(|word| word.contains('|')) {
        return Err("Put alternatives in “Any of these words”".into());
    }
    let words: Vec<_> = words.iter().map(|word| quote_words(word)).collect();
    Ok(join(&words))
}

fn exact_phrase(text: &str, regex: bool) -> Result<String, String> {
    let mut phrase = text.trim();
    // Quotes around the phrase are how one would type it in a search.
    if let Some(inner) = phrase
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        phrase = inner.trim();
    }
    if regex {
        let expression = escape_regex(phrase);
        if !expression.is_empty() {
            check_regex(&expression)?;
        }
        return Ok(quote_words(&expression));
    }
    refuse_quotes(phrase)?;
    if let Some(special) = phrase.chars().find(|ch| "*?|".contains(*ch)) {
        return Err(format!(
            "“{special}” has a special meaning. Turn on Regular expression to find it as it is"
        ));
    }
    Ok(quote_words(phrase))
}

fn any_words(text: &str, regex: bool) -> Result<String, String> {
    let words = split_words(text)?;
    if regex {
        words.iter().try_for_each(|word| check_regex(word))?;
        let expression = if words.len() > 1 {
            words
                .iter()
                .map(|word| format!("(?:{word})"))
                .collect::<Vec<_>>()
                .join("|")
        } else {
            words.join("|")
        };
        if !expression.is_empty() {
            check_regex(&expression)?;
        }
        return Ok(quote_words(&expression));
    }
    // `a|b` is how one would type it in a search.
    let words: Vec<_> = words
        .iter()
        .flat_map(|word| word.split('|'))
        .filter(|word| !blank_text(word))
        .collect();
    Ok(quote_words(&words.join("|")))
}

fn none_words(text: &str, regex: bool) -> Result<String, String> {
    let words = split_words(text)?;
    if regex {
        words.iter().try_for_each(|word| check_regex(word))?;
    }
    // Excluding any of several words excludes each of them, so `a|b` is fine.
    let words: Vec<_> = words
        .iter()
        .filter(|word| regex || word.chars().any(|ch| ch != '|'))
        .map(|word| format!("!{}", quote_words(word)))
        .collect();
    Ok(join(&words))
}

/// Write the quotes in a regular expression in a way that needs none.
fn escape_quotes(expression: &str) -> String {
    let mut text = String::with_capacity(expression.len());
    let mut chars = expression.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => text.push_str(r"\x22"),
            '\\' => match chars.next() {
                Some('"') => text.push_str(r"\x22"),
                escaped => {
                    text.push('\\');
                    text.extend(escaped);
                }
            },
            ch => text.push(ch),
        }
    }
    text
}

/// A regular expression that matches exactly `text`.
fn escape_regex(text: &str) -> String {
    let mut expression = String::with_capacity(text.len());
    for ch in text.chars() {
        if r"\.+*?()|[]{}^$".contains(ch) {
            expression.push('\\');
        }
        expression.push(ch);
    }
    escape_quotes(&expression)
}

fn folder(text: &str, subfolders: bool, home: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    refuse_quotes(text)?;
    let expanded = match text.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{home}{rest}"),
        _ => text.into(),
    };
    let absolute = expanded.starts_with('/');
    let names: Vec<_> = expanded
        .split('/')
        .filter(|name| !matches!(*name, "" | "."))
        .collect();
    if names.contains(&"..") {
        return Err("Enter the folder without “..”".into());
    }
    if names.is_empty() && !absolute {
        return Err("Enter the full path of a folder".into());
    }
    let path = names.join("/");
    if !subfolders {
        // Compared with the whole path of the parent folder.
        return if absolute {
            Ok(prefixed("parent", &quote_value(&format!("/{path}"))))
        } else {
            Err("Without subfolders, enter the full path, starting with / or ~".into())
        };
    }
    // Part of the path. The slashes keep /home/me/Doc from finding /home/me/Documents.
    let path = if path.is_empty() {
        "/".into()
    } else {
        format!("/{path}/")
    };
    Ok(prefixed("path", &quote_value(&path)))
}

fn extensions(text: &str, (type_label, type_filter): Choice) -> Result<String, String> {
    if blank_text(text) {
        return Ok(String::new());
    }
    let mut extensions: Vec<String> = Vec::new();
    for word in text.split(|ch: char| ch.is_whitespace() || matches!(ch, ';' | ',')) {
        let extension = word.strip_prefix('*').unwrap_or(word);
        let extension = extension.strip_prefix('.').unwrap_or(extension);
        if extension.is_empty() {
            continue;
        }
        if let Some((_, last)) = extension.rsplit_once('.') {
            return Err(format!(
                "Enter only what follows the last dot: {last}, not {extension}"
            ));
        }
        if extension.contains(|ch: char| r#""/\*?:|"#.contains(ch)) {
            return Err(format!("{extension} is not an extension"));
        }
        let extension = extension.to_lowercase();
        if !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    if extensions.is_empty() {
        return Err("Enter extensions such as pdf; docx".into());
    }
    // A second list would replace the type's own one instead of narrowing it.
    if let Some(known) = Query::parse(type_filter).ok().and_then(|query| query.ext)
        && let Some(other) = extensions.iter().find(|ext| !known.contains(ext))
    {
        return Err(format!(
            "The type {type_label} does not include {other}. Choose Any or Files instead"
        ));
    }
    let filter = prefixed("ext", &quote_value(&extensions.join(";")));
    parse(&filter)?;
    Ok(filter)
}

/// A size as the search writes it, and in bytes. The parser takes whole numbers
/// only, so 1.5 GB becomes 1500mb.
fn size_limit(text: &str, unit: i32) -> Result<(String, u64), String> {
    let invalid = || "Enter a number such as 10 or 1.5".to_string();
    let text = text.trim();
    if text.is_empty() {
        return Err("Enter a size".into());
    }
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    let fraction = fraction.trim_end_matches('0');
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(whole) || !digits(fraction) || !text.contains(|ch: char| ch.is_ascii_digit()) {
        return Err(invalid());
    }
    let too_large = || "This size is too large".to_string();
    let unit = usize::try_from(unit).unwrap_or(0).min(SIZE_UNITS.len() - 1);
    let (_, suffix, scale) = SIZE_UNITS[unit];
    let whole: u64 = format!("0{whole}").parse().map_err(|_| too_large())?;
    let bytes = whole.checked_mul(scale).ok_or_else(too_large)?;
    if fraction.is_empty() {
        return Ok((format!("{whole}{suffix}"), bytes));
    }
    // Shorter than the unit has zeros, so that what is left are whole bytes.
    let places = u32::try_from(fraction.len()).unwrap_or(u32::MAX);
    let part = 10u64
        .checked_pow(places)
        .filter(|parts| scale % parts == 0)
        .and_then(|parts| Some(fraction.parse::<u64>().ok()? * (scale / parts)))
        .ok_or("Sizes are whole bytes. Use fewer decimal places")?;
    let bytes = bytes.checked_add(part).ok_or_else(too_large)?;
    let (_, suffix, scale) = SIZE_UNITS
        .iter()
        .rev()
        .find(|(_, _, scale)| bytes % scale == 0)
        .unwrap_or(&SIZE_UNITS[0]);
    Ok((format!("{}{suffix}", bytes / scale), bytes))
}

fn size(form: &AdvancedSearchForm) -> Result<String, String> {
    let limit = |text: &str| size_limit(text, form.size_unit);
    let value = match choice(&SIZE_MODES, form.size_mode).1 {
        "min" => format!(">={}", limit(&form.size_value)?.0),
        "max" => format!("<={}", limit(&form.size_value)?.0),
        "min max" => {
            let (min, max) = (limit(&form.size_value)?, limit(&form.size_upper)?);
            if min.1 > max.1 {
                return Err("The first size must not be larger than the second".into());
            }
            format!("{}..{}", min.0, max.0)
        }
        _ => return Ok(String::new()),
    };
    let filter = prefixed("size", &value);
    parse(&filter)?;
    Ok(filter)
}

fn modified(form: &AdvancedSearchForm) -> Result<String, String> {
    let period = choice(&PERIODS, form.modified).1;
    if period != CUSTOM_PERIOD {
        return Ok(prefixed("dm", period));
    }
    let date = form.modified_date.trim();
    refuse_quotes(date)?;
    let filter = prefixed("dm", &quote_value(date));
    if filter.is_empty() || parse(&filter).is_err() {
        return Err("Enter a date such as 2026-12-24".into());
    }
    Ok(filter)
}

/// The filter `name` for what was typed, which the parser checks.
fn filter(name: &str, text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    refuse_quotes(text)?;
    let filter = prefixed(name, &quote_value(text));
    parse(&filter)?;
    Ok(filter)
}

fn labels<const N: usize>(choices: [&str; N]) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        choices.map(SharedString::from).to_vec(),
    )))
}

fn current(ui: &AdvancedSearchWindow) -> Built {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    build(&ui.get_form(), &home.to_string_lossy())
}

fn refresh(ui: &AdvancedSearchWindow) {
    let built = current(ui);
    ui.set_can_search(built.is_ready());
    ui.set_media_count(i32::try_from(media_count(&ui.get_form())).unwrap_or(0));
    ui.set_query_preview(built.query.into());
    ui.set_problem(built.problem.unwrap_or_default().into());
    ui.set_errors(built.errors);
}

/// Fill in the lists of the dialog and make it work. `search` gets the finished
/// search; closing the dialog is up to it.
pub fn connect(ui: &AdvancedSearchWindow, search: impl Fn(&str) + 'static) {
    ui.set_file_types(labels(FILE_TYPES.map(|(label, _)| label)));
    ui.set_periods(labels(PERIODS.map(|(label, _)| label)));
    ui.set_orientations(labels(ORIENTATIONS.map(|(label, _)| label)));
    ui.set_size_modes(labels(SIZE_MODES.map(|(label, _)| label)));
    ui.set_size_units(labels(SIZE_UNITS.map(|(label, ..)| label)));
    ui.set_form(blank());
    refresh(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let font = crate::preview::text::font_family();
        let _ = weak.upgrade_in_event_loop(move |ui| ui.set_preview_font(font.into()));
    });
    let weak = ui.as_weak();
    ui.on_form_edited(move || {
        if let Some(ui) = weak.upgrade() {
            refresh(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_reset(move || {
        if let Some(ui) = weak.upgrade() {
            ui.set_form(blank());
            refresh(&ui);
            ui.invoke_focus_first();
        }
    });
    let weak = ui.as_weak();
    ui.on_cancel(move || {
        if let Some(ui) = weak.upgrade() {
            let _ = ui.hide();
        }
    });
    let weak = ui.as_weak();
    ui.on_search(move || {
        let Some(ui) = weak.upgrade() else { return };
        // Enter may come before the last edit was looked at.
        refresh(&ui);
        let built = current(&ui);
        if built.is_ready() {
            search(&built.query);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::{Key, WindowEvent};
    use std::cell::RefCell;
    use toge_core::Index;
    use toge_core::filters::CustomFilter;
    use toge_core::matcher::match_query;
    use toge_core::query::{MediaTest, Orientation, RangeFilter, SearchMode, TextTerm};

    const HOME: &str = "/home/me";

    fn form(fill: impl FnOnce(&mut AdvancedSearchForm)) -> AdvancedSearchForm {
        let mut form = blank();
        fill(&mut form);
        form
    }

    /// The place of a choice in its list.
    fn at<const N: usize>(choices: &[Choice; N], label: &str) -> i32 {
        let index = choices.iter().position(|(name, _)| *name == label);
        i32::try_from(index.expect(label)).unwrap()
    }

    /// Build a form without problems, and parse the search as the window does.
    /// Macros named like words in the fields must not change it.
    fn good(fill: impl FnOnce(&mut AdvancedSearchForm)) -> (String, Query) {
        let built = build(&form(fill), HOME);
        assert_eq!(built.problem, None, "{}", built.query);
        assert_eq!(built.errors, AdvancedSearchErrors::default());
        assert!(built.is_ready());
        let filter = CustomFilter {
            name: "Rust".into(),
            macro_name: Some("rust".into()),
            query: "ext:rs".into(),
        };
        let query = filters::parse(&built.query, &[filter]).expect(&built.query);
        assert_eq!(query, Query::parse(&built.query).unwrap());
        (built.query, query)
    }

    fn text(fill: impl FnOnce(&mut AdvancedSearchForm)) -> String {
        good(fill).0
    }

    fn bad(fill: impl FnOnce(&mut AdvancedSearchForm)) -> Built {
        let built = build(&form(fill), HOME);
        assert!(built.problem.is_some(), "{}", built.query);
        assert!(!built.is_ready());
        // What is left out must not break the rest.
        Query::parse(&built.query).expect(&built.query);
        built
    }

    fn found(files: &[&str], query: &Query) -> Vec<String> {
        let mut index = Index::new();
        for file in files {
            index.insert(file.trim_end_matches('/'), file.ends_with('/'));
        }
        match_query(&index, query)
            .into_iter()
            .map(|id| index.entry(id).path())
            .collect()
    }

    #[test]
    fn an_empty_form_searches_for_nothing() {
        let built = build(&blank(), HOME);
        assert_eq!(built, Built::default());
        assert!(!built.is_ready());
        // Options and spaces alone are no search either.
        let built = build(
            &form(|f| {
                (f.match_case, f.whole_words, f.match_path, f.regex) = (true, true, true, true);
                f.all_words = "  ".into();
                f.exact_phrase = "\"\"".into();
                f.any_words = "\"\"".into();
                f.width = " ".into();
            }),
            HOME,
        );
        assert_eq!(built, Built::default());
    }

    #[test]
    fn words_become_terms() {
        assert_eq!(
            text(|f| f.all_words = " report  2026 ".into()),
            "report 2026"
        );
        assert_eq!(
            text(|f| f.all_words = "\"annual report\" *.pdf".into()),
            "\"annual report\" *.pdf"
        );
        assert_eq!(
            text(|f| f.exact_phrase = "annual report".into()),
            "\"annual report\""
        );
        assert_eq!(
            text(|f| f.exact_phrase = "\"annual report\"".into()),
            "\"annual report\""
        );
        for typed in ["invoice receipt", "invoice|receipt", "invoice | receipt"] {
            assert_eq!(text(|f| f.any_words = typed.into()), "invoice|receipt");
        }
        let (raw, query) = good(|f| f.any_words = "\"tax return\" receipt".into());
        assert_eq!(raw, "\"tax return|receipt\"");
        assert_eq!(
            query.terms,
            [TextTerm::Or(vec![
                TextTerm::Substring("tax return".into()),
                TextTerm::Substring("receipt".into()),
            ])]
        );
        let (raw, query) = good(|f| f.none_words = "draft \"old copy\"".into());
        assert_eq!(raw, "!draft !\"old copy\"");
        let not = |text: &str| TextTerm::Not(Box::new(TextTerm::Substring(text.into())));
        assert_eq!(query.terms, [not("draft"), not("old copy")]);
        assert_eq!(
            text(|f| {
                f.all_words = "report".into();
                f.exact_phrase = "Q 4".into();
                f.any_words = "a b".into();
                f.none_words = "c".into();
                (f.match_case, f.whole_words, f.match_path) = (true, true, true);
            }),
            "case: ww: report \"Q 4\" a|b !c path:"
        );
    }

    #[test]
    fn words_never_turn_into_syntax() {
        for word in [
            "size:>1gb",
            "!draft",
            "rust:parser",
            "rust:",
            "regex:",
            "case:",
            "!artist:x",
            "sort:size",
            "!",
            "a:b",
            "C++",
            "[x]",
            "über",
            "日本",
            "-",
            ":",
        ] {
            let plain = vec![TextTerm::Substring(word.to_string())];
            let expect = |query: Query, terms: Vec<TextTerm>| {
                assert_eq!(query.terms, terms, "{word}: {}", query.raw);
                let nothing_else = Query {
                    raw: query.raw.clone(),
                    terms: query.terms.clone(),
                    ..Query::default()
                };
                assert_eq!(query, nothing_else);
            };
            expect(good(|f| f.all_words = word.into()).1, plain.clone());
            expect(good(|f| f.exact_phrase = word.into()).1, plain.clone());
            expect(good(|f| f.any_words = word.into()).1, plain.clone());
            let excluded = TextTerm::Not(Box::new(plain[0].clone()));
            expect(good(|f| f.none_words = word.into()).1, vec![excluded]);
        }
        // Quotes cannot end early and let the rest out.
        for typed in ["a\" size:1 \"b", "\"a\" size:1"] {
            let (_, query) = good(|f| f.all_words = typed.into());
            assert_eq!(query.size, None);
            bad(|f| f.content = typed.into());
            bad(|f| f.artist = typed.into());
            bad(|f| f.folder = typed.into());
            bad(|f| f.width = typed.into());
        }
    }

    #[test]
    fn text_the_syntax_cannot_express_is_refused() {
        assert!(
            !bad(|f| f.all_words = "\"open".into())
                .errors
                .all_words
                .is_empty()
        );
        assert!(
            !bad(|f| f.none_words = "\"open".into())
                .errors
                .none_words
                .is_empty()
        );
        assert!(
            !bad(|f| f.any_words = "a \"b".into())
                .errors
                .any_words
                .is_empty()
        );
        assert!(
            !bad(|f| f.all_words = "a|b".into())
                .errors
                .all_words
                .is_empty()
        );
        for phrase in ["a|b", "what?", "2 * 3", "say \"hi\" now"] {
            let built = bad(|f| f.exact_phrase = phrase.into());
            assert!(!built.errors.exact_phrase.is_empty());
            // As the message says, the phrase works with regular expressions.
            let (_, query) = good(|f| {
                f.exact_phrase = phrase.into();
                f.regex = true;
            });
            let names = [
                format!("/x {phrase} y"),
                "/what".into(),
                "/a".into(),
                "/2  3".into(),
            ];
            let names: Vec<_> = names.iter().map(String::as_str).collect();
            assert_eq!(found(&names, &query), [names[0]]);
        }
        let built = bad(|f| {
            f.all_words = "fine".into();
            f.content = "a \"b\"".into();
            f.width = "wide".into();
        });
        assert_eq!(built.query, "fine");
        assert_eq!(
            built.problem.as_deref(),
            Some("Content contains: Quotation marks cannot be searched for")
        );
        assert!(!built.errors.width.is_empty());
    }

    #[test]
    fn regular_expressions_stay_whole() {
        let regex = |text: &str| TextTerm::Regex(text.into());
        let (raw, query) = good(|f| {
            f.regex = true;
            f.all_words = r"^IMG \d{4}:(a|b)$".into();
            f.any_words = r"^x y$".into();
            f.none_words = r"\.bak$ a|b".into();
        });
        assert_eq!(
            raw,
            r#"regex: "^IMG \d{4}:(a|b)$" "(?:^x)|(?:y$)" !\.bak$ !a|b"#
        );
        // Inline flags on one alternative must not leak into the next.
        let (_, scoped) = good(|f| {
            f.regex = true;
            f.match_case = true;
            f.any_words = "(?i)foo bar".into();
        });
        assert_eq!(
            found(&["/d/FOO", "/d/bar", "/d/BAR"], &scoped),
            ["/d/FOO", "/d/bar"]
        );
        assert_eq!(query.mode, SearchMode::Regex);
        assert_eq!(
            query.terms,
            [
                regex(r"^IMG \d{4}:(a|b)$"),
                regex("(?:^x)|(?:y$)"),
                TextTerm::Not(Box::new(regex(r"\.bak$"))),
                TextTerm::Not(Box::new(regex("a|b"))),
            ]
        );
        for quoted in ["\"a\"", "\\\"a\\\""] {
            let (_, query) = good(|f| {
                f.regex = true;
                f.all_words = quoted.into();
            });
            assert_eq!(query.terms, [regex(r"\x22a\x22")]);
            assert_eq!(found(&["/a", "/\"a\""], &query), ["/\"a\""]);
        }
        let broken = |fill: fn(&mut AdvancedSearchForm)| {
            bad(|f| {
                f.regex = true;
                fill(f);
            })
        };
        let built = broken(|f| f.all_words = "(a".into());
        assert_eq!(built.errors.all_words, "Unclosed group");
        let built = broken(|f| f.all_words = "+".into());
        assert!(!built.errors.all_words.contains('\n'));
        assert!(built.errors.all_words.starts_with("Repetition"));
        // Together they would be one valid expression.
        assert!(
            !broken(|f| f.any_words = "(a b)".into())
                .errors
                .any_words
                .is_empty()
        );
        assert!(
            !broken(|f| f.none_words = "[a".into())
                .errors
                .none_words
                .is_empty()
        );
        // The same text is fine as plain words.
        good(|f| f.all_words = "(a".into());
    }

    #[test]
    fn folders_include_their_subfolders_or_not() {
        let files = [
            "/home/me/Doc/",
            "/home/me/Doc/report",
            "/home/me/Doc/old/report",
            "/home/me/Documents/report",
            "/srv/Doc/report",
            "/home/me/My Files/report",
        ];
        let within = |folder: &str, subfolders: bool| {
            let (raw, query) = good(|f| {
                f.folder = folder.into();
                f.subfolders = subfolders;
            });
            (raw, found(&files, &query))
        };
        for folder in ["/home/me/Doc", "~/Doc/", " /home//me/./Doc// "] {
            let (raw, results) = within(folder, true);
            assert_eq!(raw, "path:/home/me/Doc/");
            assert_eq!(results, [files[1], files[2]]);
            let (raw, results) = within(folder, false);
            assert_eq!(raw, "parent:/home/me/Doc");
            assert_eq!(results, [files[1]]);
        }
        let (raw, results) = within("Doc", true);
        assert_eq!(raw, "path:/Doc/");
        assert_eq!(results, [files[1], files[2], files[4]]);
        let (raw, results) = within("~/My Files", true);
        assert_eq!(raw, "path:\"/home/me/My Files/\"");
        assert_eq!(results, [files[5]]);
        assert_eq!(within("/", true).0, "path:/");
        assert_eq!(within("/", false).0, "parent:/");
        assert_eq!(within("~", false).0, "parent:/home/me");
        for folder in ["../x", "/a/../b", ".", "a\"b"] {
            assert!(!bad(|f| f.folder = folder.into()).errors.folder.is_empty());
        }
        let built = bad(|f| {
            f.folder = "Doc".into();
            f.subfolders = false;
        });
        assert!(built.errors.folder.contains("full path"));
    }

    #[test]
    fn a_folder_does_not_match_the_words() {
        let files = ["/home/me/Doc/doc", "/home/me/Doc/other"];
        let words = |match_path: bool, subfolders: bool| {
            let (raw, query) = good(|f| {
                f.all_words = "doc".into();
                f.folder = "~/Doc".into();
                f.match_path = match_path;
                f.subfolders = subfolders;
            });
            assert_eq!(query.match_path, match_path);
            (raw, found(&files, &query).len())
        };
        assert_eq!(
            words(false, true),
            ("doc path:/home/me/Doc/ nopath:".into(), 1)
        );
        assert_eq!(words(true, true), ("doc path:/home/me/Doc/".into(), 2));
        assert_eq!(words(false, false), ("doc parent:/home/me/Doc".into(), 1));
        assert_eq!(
            words(true, false),
            ("doc parent:/home/me/Doc path:".into(), 2)
        );
    }

    #[test]
    fn types_and_extensions_narrow_each_other() {
        let typed = |label: &str, extensions: &str| {
            build(
                &form(|f| {
                    f.file_type = at(&FILE_TYPES, label);
                    f.extensions = extensions.into();
                }),
                HOME,
            )
        };
        for (label, filter) in &FILE_TYPES[1..] {
            let built = typed(label, "");
            assert_eq!(built.query, *filter);
            assert!(built.is_ready());
            Query::parse(filter).unwrap();
        }
        assert_eq!(
            typed("Any", "pdf; .DOCX, *.txt pdf").query,
            "ext:pdf;docx;txt"
        );
        assert_eq!(typed("Files", "pdf").query, "file: ext:pdf");
        assert_eq!(typed("Images", "png").query, "ext:png");
        assert_eq!(typed("Code", "rs").query, "ext:rs");
        assert!(typed("Images", "png;pdf").errors.extensions.contains("pdf"));
        assert!(!typed("Folders", "pdf").errors.file_type.is_empty());
        assert!(typed("Any", "tar.gz").errors.extensions.contains("gz"));
        for wrong in [";", "a/b", "p*", "\"pdf\"", "a:b"] {
            assert!(!typed("Any", wrong).errors.extensions.is_empty(), "{wrong}");
        }
        for fill in [
            |f: &mut AdvancedSearchForm| f.content = "x".into(),
            |f: &mut AdvancedSearchForm| f.width = "1".into(),
            |f: &mut AdvancedSearchForm| f.orientation = 1,
        ] {
            let built = bad(|f| {
                f.file_type = at(&FILE_TYPES, "Folders");
                fill(f);
            });
            assert!(!built.errors.file_type.is_empty());
        }
    }

    #[test]
    fn sizes_use_their_unit() {
        let sized = |mode: &str, value: &str, upper: &str, unit: &str| {
            build(
                &form(|f| {
                    f.size_mode = at(&SIZE_MODES, mode);
                    f.size_value = value.into();
                    f.size_upper = upper.into();
                    let unit = SIZE_UNITS.iter().position(|(label, ..)| *label == unit);
                    f.size_unit = i32::try_from(unit.unwrap()).unwrap();
                }),
                HOME,
            )
        };
        for (mode, value, upper, unit, expected, min, max) in [
            (
                "At least",
                "10",
                "",
                "MB",
                "size:>=10mb",
                Some(10_000_000),
                None,
            ),
            ("At most", " 512 ", "", "B", "size:<=512", None, Some(512)),
            (
                "Between",
                "1",
                "50",
                "KB",
                "size:1kb..50kb",
                Some(1_000),
                Some(50_000),
            ),
            (
                "Between",
                "2",
                "2",
                "GB",
                "size:2gb..2gb",
                Some(2_000_000_000),
                Some(2_000_000_000),
            ),
            (
                "At least",
                "1.5",
                "",
                "GB",
                "size:>=1500mb",
                Some(1_500_000_000),
                None,
            ),
            (
                "At least",
                "0.0015",
                "",
                "MB",
                "size:>=1500",
                Some(1_500),
                None,
            ),
            ("At least", ".5", "", "KB", "size:>=500", Some(500), None),
            (
                "At least",
                "2.00",
                "",
                "KB",
                "size:>=2kb",
                Some(2_000),
                None,
            ),
        ] {
            let built = sized(mode, value, upper, unit);
            assert_eq!(built.query, expected);
            assert!(built.is_ready());
            let size = Query::parse(expected).unwrap().size;
            assert_eq!(size, Some(RangeFilter { min, max }));
        }
        // Left over from another choice.
        assert_eq!(sized("Any size", "x", "y", "MB"), Built::default());
        for (mode, value, upper, unit) in [
            ("At least", "", "", "MB"),
            ("At least", "x", "", "MB"),
            ("At least", ".", "", "MB"),
            ("At least", "-1", "", "MB"),
            ("At least", "1.2.3", "", "MB"),
            ("At least", "1.5", "", "B"),
            ("At least", "1.0000000001", "", "GB"),
            ("At least", "1.00000000000000000000000001", "", "GB"),
            ("At least", "99999999999", "", "GB"),
            ("At least", "99999999999999999999999", "", "B"),
            ("At least", "18446744073.9", "", "GB"),
            ("Between", "1", "", "MB"),
            ("Between", "5", "1", "MB"),
        ] {
            let built = sized(mode, value, upper, unit);
            assert!(
                !built.errors.size.is_empty(),
                "{mode} {value} {upper} {unit}"
            );
            assert_eq!(built.query, "");
        }
    }

    #[test]
    fn dates_are_periods_or_one_day() {
        for (label, period) in &PERIODS[1..PERIODS.len() - 1] {
            let raw = text(|f| f.modified = at(&PERIODS, label));
            assert_eq!(raw, format!("dm:{period}"));
        }
        // The dialog shows the field for the date with the last choice.
        assert_eq!(PERIODS.last().unwrap().1, CUSTOM_PERIOD);
        let on = |date: &str| {
            form(|f| {
                f.modified = at(&PERIODS, "On a date…");
                f.modified_date = date.into();
            })
        };
        assert_eq!(build(&on(" 2026-12-24 "), HOME).query, "dm:2026-12-24");
        for date in [
            "",
            "2026-13-01",
            "2026-12",
            "soon",
            "\"today\"",
            "2026-12-24 x",
        ] {
            let built = build(&on(date), HOME);
            assert!(!built.errors.modified.is_empty(), "{date}");
            assert!(!built.is_ready());
        }
    }

    #[test]
    fn content_and_tags_are_taken_literally() {
        let (raw, query) = good(|f| f.content = " TODO: fix |*! ".into());
        assert_eq!(raw, "content:\"TODO: fix |*!\"");
        assert_eq!(query.content, ["TODO: fix |*!"]);
        assert!(query.require_file);
        assert_eq!(
            text(|f| {
                f.content = "todo".into();
                (f.match_case, f.whole_words, f.match_path, f.regex) = (true, true, true, true);
            }),
            "case: content:todo"
        );
        assert!(
            !bad(|f| f.content = "x".repeat(2000).into())
                .errors
                .content
                .is_empty()
        );
        let (raw, query) = good(|f| {
            f.artist = "Miles Davis".into();
            f.album = "rust:!x".into();
            f.title = "So What".into();
        });
        assert_eq!(
            raw,
            "artist:\"Miles Davis\" album:rust:!x title:\"So What\""
        );
        let tests: Vec<_> = query.media.into_iter().map(|filter| filter.test).collect();
        assert_eq!(
            tests,
            [
                MediaTest::Artist("Miles Davis".into()),
                MediaTest::Album("rust:!x".into()),
                MediaTest::Title("So What".into()),
            ]
        );
    }

    #[test]
    fn media_fields_use_the_syntax_of_their_filters() {
        let filled = form(|f| {
            f.width = ">=1920".into();
            f.height = " 1000..2000 ".into();
            f.aspect = "16:9".into();
            f.duration = "3:30".into();
            f.orientation = at(&ORIENTATIONS, "Portrait");
        });
        assert_eq!(media_count(&filled), 5);
        let built = build(&filled, HOME);
        assert_eq!(
            built.query,
            "width:>=1920 height:1000..2000 aspect:16:9 duration:3:30 orientation:portrait"
        );
        let query = Query::parse(&built.query).unwrap();
        assert_eq!(query.media.len(), 5);
        assert_eq!(
            query.media[4].test,
            MediaTest::Orientation(Orientation::Portrait)
        );
        for (label, value) in &ORIENTATIONS[1..] {
            assert_eq!(
                text(|f| f.orientation = at(&ORIENTATIONS, label)),
                format!("orientation:{value}")
            );
        }
        for value in ["wide", ">", "5..1", "-1", "99999999999999999999"] {
            assert!(
                !bad(|f| f.width = value.into()).errors.width.is_empty(),
                "{value}"
            );
            assert!(
                !bad(|f| f.height = value.into()).errors.height.is_empty(),
                "{value}"
            );
        }
        assert!(!bad(|f| f.aspect = "16:0".into()).errors.aspect.is_empty());
        let built = bad(|f| f.duration = "3:99".into());
        assert!(built.errors.duration.starts_with("Invalid duration: 3:99"));
        assert!(built.problem.unwrap().starts_with("Duration: Invalid"));
    }

    #[test]
    fn everything_together_is_one_search() {
        let (raw, query) = good(|f| {
            f.all_words = "beach".into();
            f.none_words = "copy".into();
            f.folder = "~/My Pictures".into();
            f.file_type = at(&FILE_TYPES, "Images");
            f.size_mode = at(&SIZE_MODES, "At least");
            f.size_value = "2".into();
            f.modified = at(&PERIODS, "This month");
            f.width = ">=1920".into();
        });
        assert_eq!(
            raw,
            "beach !copy path:\"/home/me/My Pictures/\" nopath: pic: size:>=2mb dm:thismonth width:>=1920"
        );
        assert_eq!(query.terms.len(), 2);
        assert_eq!(query.path_filter.as_deref(), Some("/home/me/My Pictures/"));
        assert!(query.ext.unwrap().contains(&"png".into()));
        assert!(query.date_modified.is_some());
        assert_eq!(query.media.len(), 1);
    }

    #[test]
    fn unknown_choices_count_as_none() {
        let built = build(
            &form(|f| (f.file_type, f.size_mode, f.modified, f.orientation) = (99, -1, 99, -1)),
            HOME,
        );
        assert_eq!(built, Built::default());
    }

    fn press(ui: &AdvancedSearchWindow, text: impl Into<SharedString>) {
        let text = text.into();
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        slint::platform::update_timers_and_animations();
    }

    #[test]
    fn the_dialog_works_from_the_keyboard() {
        crate::preview::headless_window(720, 680);
        let ui = AdvancedSearchWindow::new().unwrap();
        let searches = Rc::new(RefCell::new(Vec::new()));
        let log = searches.clone();
        connect(&ui, move |query| log.borrow_mut().push(query.to_string()));
        ui.show().unwrap();
        ui.invoke_focus_first();

        // Nothing to search for.
        press(&ui, Key::Return);
        assert!(searches.borrow().is_empty() && !ui.get_can_search());

        for ch in "report".chars() {
            press(&ui, ch);
        }
        assert_eq!(ui.get_form().all_words, "report");
        assert_eq!(ui.get_query_preview(), "report");
        assert!(ui.get_can_search());
        press(&ui, Key::Return);
        assert_eq!(*searches.borrow(), ["report"]);

        // Past the other text fields to Match case, where Space toggles and Enter
        // still searches.
        for _ in 0..4 {
            press(&ui, Key::Tab);
        }
        press(&ui, " ");
        assert!(ui.get_form().match_case);
        press(&ui, Key::Return);
        assert!(ui.get_form().match_case);
        assert_eq!(searches.borrow().last().unwrap(), "case: report");

        // A mistake blocks the search until it is corrected.
        let mut form = ui.get_form();
        form.width = "wide".into();
        ui.set_form(form.clone());
        press(&ui, Key::Return);
        assert_eq!(searches.borrow().len(), 2);
        assert!(!ui.get_can_search() && ui.get_problem().starts_with("Width: "));
        assert_eq!(ui.get_media_count(), 1);
        form.width = "1920".into();
        ui.set_form(form);
        press(&ui, Key::Return);
        assert_eq!(searches.borrow().last().unwrap(), "case: report width:1920");

        ui.invoke_reset();
        assert_eq!(ui.get_form(), blank());
        assert_eq!(ui.get_query_preview(), "");
        assert!(!ui.get_can_search());

        press(&ui, Key::Escape);
        assert!(!ui.window().is_visible());
        assert_eq!(searches.borrow().len(), 3);
    }
}
