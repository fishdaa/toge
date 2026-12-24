//! Custom filters: named searches in `toge/filters.toml`, as an array of
//! `[[filter]]` tables with string `name`, `macro_name` and `query` keys.
//!
//! A filter with a macro name can be used in any search: `rust:` stands for the
//! filter's query, and `rust:parser` also searches for `parser`. Clients expand
//! macros with [`expand`] before they send a search, so the daemon never sees
//! them.

use crate::query::{ParseError, Query, is_builtin};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Name of the file in Toge's configuration directory.
pub const FILE_NAME: &str = "filters.toml";
/// Longest name and macro name, in characters.
pub const MAX_NAME: usize = 60;
pub const MAX_MACRO: usize = 32;
/// How deep macros may refer to other macros.
const MAX_DEPTH: usize = 8;
/// Most text that macros may add to one search, in bytes. Macros that repeat
/// each other could otherwise grow it exponentially.
const MAX_EXPANSION: usize = 16 * 1024;

/// Keeps temporary file names unique within the process.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomFilter {
    pub name: String,
    /// Makes the filter usable as `macro_name:` in searches.
    pub macro_name: Option<String>,
    pub query: String,
}

/// What a filters file holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterFile {
    /// The filters that can be used.
    pub filters: Vec<CustomFilter>,
    /// What was wrong with the rest. Such a file is never written, because that
    /// would lose the parts that were not understood.
    pub problems: Vec<String>,
}

/// Why a filter cannot be saved, for each of its fields.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Problems {
    pub name: Option<String>,
    pub macro_name: Option<String>,
    pub query: Option<String>,
}

impl Problems {
    pub fn is_empty(&self) -> bool {
        self.first().is_none()
    }

    fn first(&self) -> Option<&String> {
        self.name
            .as_ref()
            .or(self.macro_name.as_ref())
            .or(self.query.as_ref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveError {
    /// The filter itself is not usable.
    Invalid(Problems),
    /// Something else prevents the change.
    Refused(String),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid(problems) => problems.first().map_or("", String::as_str),
            Self::Refused(message) => message,
        })
    }
}

impl std::error::Error for SaveError {}

/// `$XDG_CONFIG_HOME/toge/filters.toml`, or the same below `~/.config`.
pub fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(
            || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
            PathBuf::from,
        )
        .join("toge")
        .join(FILE_NAME)
}

// The file.

/// A one-line TOML string, optionally followed by a comment.
pub fn parse_toml_string(value: &str) -> Option<String> {
    let value = value.trim_start();
    let (text, rest) = if let Some(literal) = value.strip_prefix('\'') {
        let (text, rest) = literal.split_once('\'')?;
        (text.to_string(), rest)
    } else {
        let mut chars = value.strip_prefix('"')?.chars();
        let mut text = String::new();
        loop {
            match chars.next()? {
                '"' => break,
                '\\' => text.push(match chars.next()? {
                    '\\' => '\\',
                    '"' => '"',
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'b' => '\u{8}',
                    'f' => '\u{c}',
                    'u' => unicode_escape(&mut chars, 4)?,
                    'U' => unicode_escape(&mut chars, 8)?,
                    _ => return None,
                }),
                ch => text.push(ch),
            }
        }
        (text, chars.as_str())
    };
    let rest = rest.trim_start();
    (rest.is_empty() || rest.starts_with('#')).then_some(text)
}

fn unicode_escape(chars: &mut std::str::Chars<'_>, digits: usize) -> Option<char> {
    let mut code = 0;
    for _ in 0..digits {
        code = code * 16 + chars.next()?.to_digit(16)?;
    }
    char::from_u32(code)
}

/// `value` as a TOML string, which [`parse_toml_string`] reads back.
pub fn format_toml_string(value: &str) -> String {
    let mut text = String::with_capacity(value.len() + 2);
    text.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => text.push_str("\\\\"),
            '"' => text.push_str("\\\""),
            '\n' => text.push_str("\\n"),
            '\r' => text.push_str("\\r"),
            '\t' => text.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(text, "\\u{:04X}", u32::from(ch));
            }
            ch => text.push(ch),
        }
    }
    text.push('"');
    text
}

/// A `[[filter]]` table as read, and the line it starts on.
#[derive(Default)]
struct Table {
    line: usize,
    name: Option<String>,
    macro_name: Option<String>,
    query: Option<String>,
}

impl FilterFile {
    /// Read the filters at `path`. A missing file holds none. Damaged parts are
    /// reported and skipped, so the other filters keep working.
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(error) => Self {
                filters: Vec::new(),
                problems: vec![format!("could not be read: {error}")],
            },
        }
    }

    fn parse(text: &str) -> Self {
        let mut file = Self::default();
        let mut table: Option<Table> = None;
        for (line, raw) in (1..).zip(text.lines()) {
            let raw = raw.trim();
            if raw.is_empty() || raw.starts_with('#') {
                continue;
            }
            let header = raw.split('#').next().unwrap_or_default();
            if header.split_whitespace().collect::<String>() == "[[filter]]" {
                let started = Table {
                    line,
                    ..Table::default()
                };
                if let Some(finished) = table.replace(started) {
                    file.finish(finished);
                }
                continue;
            }
            if raw.starts_with('[') {
                // What follows belongs to something else.
                if let Some(finished) = table.take() {
                    file.finish(finished);
                }
            }
            let entry = raw.split_once('=').and_then(|(key, value)| {
                let table = table.as_mut()?;
                let field = match key.trim() {
                    "name" => &mut table.name,
                    "macro_name" => &mut table.macro_name,
                    "query" => &mut table.query,
                    _ => return None,
                };
                if field.is_some() {
                    return None;
                }
                *field = Some(parse_toml_string(value)?);
                Some(())
            });
            if entry.is_none() {
                file.problems
                    .push(format!("line {line} is not part of a filter"));
            }
        }
        if let Some(finished) = table {
            file.finish(finished);
        }
        file
    }

    fn finish(&mut self, table: Table) {
        let filter = CustomFilter {
            name: table.name.unwrap_or_default().trim().to_string(),
            macro_name: table.macro_name.filter(|name| !name.is_empty()),
            query: table.query.unwrap_or_default().trim().to_string(),
        };
        // Whether the query makes sense shows when it is used. It may refer to
        // filters further down.
        let problem = name_problem(&self.filters, &filter.name)
            .or_else(|| macro_problem(&self.filters, filter.macro_name.as_deref()))
            .or_else(|| {
                filter
                    .query
                    .is_empty()
                    .then(|| "Enter a search".to_string())
            });
        match problem {
            Some(problem) => self
                .problems
                .push(format!("the filter on line {}: {problem}", table.line)),
            None => self.filters.push(filter),
        }
    }

    /// One line about everything that is wrong, if anything is.
    pub fn problem(&self) -> Option<String> {
        let first = self.problems.first()?;
        Some(match self.problems.len() - 1 {
            0 => format!("{FILE_NAME}: {first}"),
            more => format!("{FILE_NAME}: {first} (and {more} more)"),
        })
    }
}

/// The filters at `path`, if the file may be written again.
fn editable(path: &Path) -> Result<Vec<CustomFilter>, SaveError> {
    let file = FilterFile::load(path);
    match file.problem() {
        Some(problem) => Err(SaveError::Refused(format!(
            "Correct the file by hand first, so that nothing in it is lost. {problem}"
        ))),
        None => Ok(file.filters),
    }
}

/// Replace the file at `path`, readable only by its owner. The old file stays
/// intact if anything fails.
fn write(path: &Path, filters: &[CustomFilter]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("missing configuration directory"))?;
    fs::create_dir_all(parent)?;
    let mut text = String::new();
    for filter in filters {
        let _ = writeln!(
            text,
            "[[filter]]\nname = {}",
            format_toml_string(&filter.name)
        );
        if let Some(name) = &filter.macro_name {
            let _ = writeln!(text, "macro_name = {}", format_toml_string(name));
        }
        let _ = writeln!(text, "query = {}\n", format_toml_string(&filter.query));
    }
    let temp = parent.join(format!(
        ".{FILE_NAME}-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn save(path: &Path, filters: Vec<CustomFilter>) -> Result<Vec<CustomFilter>, SaveError> {
    write(path, &filters)
        .map_err(|error| SaveError::Refused(format!("Could not save {FILE_NAME}: {error}")))?;
    Ok(filters)
}

/// Save `filter` in place of the one named `replaces`, which must still exist, or
/// as a new one. Returns all filters.
pub fn save_filter(
    path: &Path,
    replaces: Option<&str>,
    filter: &CustomFilter,
) -> Result<Vec<CustomFilter>, SaveError> {
    let mut filters = editable(path)?;
    let filter = tidy(filter);
    let replaced = match replaces {
        // Adding it instead would bring back a filter that was deleted.
        Some(name) => Some(position(&filters, name).ok_or_else(|| {
            SaveError::Refused(format!(
                "“{name}” no longer exists. Save again to add this as a new filter."
            ))
        })?),
        None => None,
    };
    let problems = check(&filters, replaces, &filter);
    if !problems.is_empty() {
        return Err(SaveError::Invalid(problems));
    }
    if let Some(index) = replaced {
        let old = filters[index].clone();
        if old.macro_name != filter.macro_name {
            refuse_if_used(&filters, &old)?;
        }
        filters[index] = filter;
    } else {
        filters.push(filter);
    }
    save(path, filters)
}

/// Delete the filter named `name`. Returns the remaining ones.
pub fn remove_filter(path: &Path, name: &str) -> Result<Vec<CustomFilter>, SaveError> {
    let mut filters = editable(path)?;
    if let Some(index) = position(&filters, name) {
        refuse_if_used(&filters, &filters[index])?;
        filters.remove(index);
    }
    save(path, filters)
}

/// Without its macro, other filters would search for the macro's own text.
fn refuse_if_used(filters: &[CustomFilter], filter: &CustomFilter) -> Result<(), SaveError> {
    let user = filters.iter().find(|other| {
        other.name != filter.name
            && scan(&other.query, filters)
                .0
                .iter()
                .any(|used| filters[used.filter].name == filter.name)
    });
    match (user, &filter.macro_name) {
        (Some(user), Some(name)) => Err(SaveError::Refused(format!(
            "“{}” uses {name}: in its search. Change that filter first.",
            user.name
        ))),
        _ => Ok(()),
    }
}

// Validation.

fn position(filters: &[CustomFilter], name: &str) -> Option<usize> {
    let name = name.to_lowercase();
    filters
        .iter()
        .position(|filter| filter.name.to_lowercase() == name)
}

/// The filter called `name`, or else the one with that macro.
pub fn find<'a>(filters: &'a [CustomFilter], name: &str) -> Option<&'a CustomFilter> {
    position(filters, name.trim())
        .or_else(|| macro_position(filters, name.trim().trim_end_matches(':')))
        .map(|index| &filters[index])
}

fn macro_position(filters: &[CustomFilter], name: &str) -> Option<usize> {
    let name = name.to_lowercase();
    if is_builtin(&name) {
        return None;
    }
    filters
        .iter()
        .position(|filter| filter.macro_name.as_deref() == Some(name.as_str()))
}

fn valid_macro(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
}

fn name_problem(others: &[CustomFilter], name: &str) -> Option<String> {
    if name.is_empty() {
        Some("Enter a name".into())
    } else if name.chars().count() > MAX_NAME {
        Some(format!("Use at most {MAX_NAME} characters"))
    } else if name.chars().any(char::is_control) {
        Some("Names cannot contain control characters".into())
    } else {
        position(others, name).map(|index| format!("“{}” already exists", others[index].name))
    }
}

fn macro_problem(others: &[CustomFilter], name: Option<&str>) -> Option<String> {
    let name = name?;
    if !valid_macro(name) {
        Some("Use only a-z, 0-9, _ and -".into())
    } else if name.len() > MAX_MACRO {
        Some(format!("Use at most {MAX_MACRO} characters"))
    } else if is_builtin(name) {
        Some(format!("{name}: is a built-in filter"))
    } else {
        macro_position(others, name)
            .map(|index| format!("{name}: already belongs to “{}”", others[index].name))
    }
}

/// `filter` without what is only a matter of typing: spaces around its fields and
/// the colon of the macro.
pub fn tidy(filter: &CustomFilter) -> CustomFilter {
    CustomFilter {
        name: filter.name.trim().to_string(),
        macro_name: filter
            .macro_name
            .as_deref()
            .map(|name| name.trim().trim_end_matches(':').to_string())
            .filter(|name| !name.is_empty()),
        query: filter.query.trim().to_string(),
    }
}

/// What keeps `filter` from being saved among `filters`, in place of the one
/// named `replaces`.
pub fn check(filters: &[CustomFilter], replaces: Option<&str>, filter: &CustomFilter) -> Problems {
    let filter = tidy(filter);
    let mut changed = filters.to_vec();
    let slot = replaces.and_then(|name| position(&changed, name));
    if let Some(index) = slot {
        changed.remove(index);
    }
    let name = name_problem(&changed, &filter.name);
    let macro_name = macro_problem(&changed, filter.macro_name.as_deref());
    let query = if filter.query.is_empty() {
        Some("Enter a search".into())
    } else {
        // Its own macro counts too, so that a filter using itself is found.
        let index = slot.unwrap_or(changed.len());
        changed.insert(index, filter);
        usable(&changed, index)
            .and_then(|query| Query::parse(&query))
            .map_err(|error| error.0)
            .err()
            .or_else(|| {
                // Others may use it and become too deep or too long with it.
                (0..changed.len()).find_map(|other| {
                    let error = usable(&changed, other).err()?;
                    let name = &changed[other].name;
                    usable(filters, position(filters, name)?).ok()?;
                    Some(format!("“{name}” would stop working: {error}"))
                })
            })
    };
    Problems {
        name,
        macro_name,
        query,
    }
}

// Macros in searches.

/// How the parser reads plain words at some point of a search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Plain,
    Regex,
    Fuzzy,
}

impl Mode {
    const fn switch(self) -> &'static str {
        match self {
            Self::Plain => "noregex:",
            Self::Regex => "regex:",
            Self::Fuzzy => "fuzzy:",
        }
    }

    /// The mode after the built-in filter `name:value`.
    fn after(self, name: &str, value: &str) -> Self {
        match name {
            "regex" => Self::Regex,
            "fuzzy" if value.is_empty() => Self::Fuzzy,
            "noregex" | "nofuzzy" | "nowildcards" | "wildcards" => Self::Plain,
            _ => self,
        }
    }
}

/// A macro in a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacroUse {
    /// The bytes of `name:`, without a term attached to it.
    pub range: Range<usize>,
    /// Which filter it stands for.
    pub filter: usize,
    mode: Mode,
}

/// The words of a search, split as the parser splits them. Quoted text, also
/// when its quote is still open, belongs to the word it is in.
pub fn words(text: &str) -> impl Iterator<Item = Range<usize>> + '_ {
    let mut at = 0;
    std::iter::from_fn(move || {
        let space = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\n' | b'\r');
        let bytes = text.as_bytes();
        let start = at + bytes[at..].iter().position(|byte| !space(byte))?;
        let mut quoted = false;
        let length = bytes[start..].iter().position(|byte| {
            quoted ^= *byte == b'"';
            space(byte) && !quoted
        });
        at = length.map_or(bytes.len(), |length| start + length);
        Some(start..at)
    })
}

/// The macros in `text`, and the mode at its end. Quoted text and the values of
/// other filters, such as `regex:` and `content:`, are left alone. After a bare
/// `regex:`, only a macro without a term counts, like the built-in `audio:`;
/// `a:b` is part of the expression.
fn scan(text: &str, filters: &[CustomFilter]) -> (Vec<MacroUse>, Mode) {
    let mut uses = Vec::new();
    let mut mode = Mode::Plain;
    for word in words(text) {
        let mut at = word.start;
        // What follows a macro is a word of its own.
        while let Some((name, value)) = text[at..word.end].split_once(':') {
            if name.is_empty() || name.contains('"') {
                break;
            }
            let lower = name.to_lowercase();
            if is_builtin(&lower) {
                mode = mode.after(&lower, value);
                break;
            }
            if mode == Mode::Regex && !value.is_empty() {
                break;
            }
            let Some(filter) = macro_position(filters, &lower) else {
                break;
            };
            let end = at + name.len() + 1;
            uses.push(MacroUse {
                range: at..end,
                filter,
                mode,
            });
            at = end;
        }
    }
    (uses, mode)
}

/// The macros in the search `text`, in order.
pub fn macro_uses(text: &str, filters: &[CustomFilter]) -> Vec<MacroUse> {
    if filters.iter().all(|filter| filter.macro_name.is_none()) {
        return Vec::new();
    }
    scan(text, filters).0
}

/// Whether `text` has a word that would be a macro if a filter defined it.
pub fn may_use_macros(text: &str) -> bool {
    words(text).any(|word| {
        text[word].split_once(':').is_some_and(|(name, _)| {
            let name = name.to_lowercase();
            valid_macro(&name) && !is_builtin(&name)
        })
    })
}

struct Expander<'a> {
    filters: &'a [CustomFilter],
    /// The filters being expanded, outermost first.
    stack: Vec<usize>,
    output: String,
    /// Bytes that came from filters.
    added: usize,
}

impl<'a> Expander<'a> {
    fn new(filters: &'a [CustomFilter]) -> Self {
        Self {
            filters,
            stack: Vec::new(),
            output: String::new(),
            added: 0,
        }
    }

    fn push(&mut self, text: &str) -> Result<(), ParseError> {
        if !self.stack.is_empty() {
            self.added += text.len();
            if self.added > MAX_EXPANSION {
                return Err(ParseError(
                    "custom filters make this search too long".into(),
                ));
            }
        }
        self.output.push_str(text);
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<Mode, ParseError> {
        let (uses, mode) = scan(text, self.filters);
        let mut at = 0;
        for used in uses {
            self.push(&text[at..used.range.start])?;
            self.filter(used.filter, used.mode)?;
            at = used.range.end;
            if text[at..].starts_with(|ch: char| !matches!(ch, ' ' | '\t' | '\n' | '\r')) {
                self.push(" ")?;
            }
        }
        self.push(&text[at..])?;
        Ok(mode)
    }

    /// Put a filter's query where the search is in `outer` mode. The query is
    /// read as if it stood alone, and does not change how the rest is read.
    fn filter(&mut self, index: usize, outer: Mode) -> Result<(), ParseError> {
        let filters = self.filters;
        let filter = &filters[index];
        if let Some(from) = self.stack.iter().position(|&open| open == index) {
            let chain: Vec<_> = self.stack[from..]
                .iter()
                .chain([&index])
                .map(|&index| match &filters[index].macro_name {
                    Some(name) => format!("{name}:"),
                    None => filters[index].name.clone(),
                })
                .collect();
            return Err(ParseError(format!(
                "the custom filter “{}” uses itself: {}",
                filter.name,
                chain.join(" → ")
            )));
        }
        if self.stack.len() >= MAX_DEPTH {
            return Err(ParseError(format!(
                "custom filters are nested more than {MAX_DEPTH} deep"
            )));
        }
        // Its open quote would swallow the rest of the search.
        if filter.query.matches('"').count() % 2 == 1 {
            return Err(ParseError(format!(
                "the custom filter “{}” has an unclosed quote",
                filter.name
            )));
        }
        self.stack.push(index);
        if outer != Mode::Plain {
            self.push(Mode::Plain.switch())?;
            self.push(" ")?;
        }
        let inner = self.text(&filter.query)?;
        if inner != outer {
            self.push(" ")?;
            self.push(outer.switch())?;
        }
        self.stack.pop();
        Ok(())
    }
}

/// The whole query of one filter.
fn usable(filters: &[CustomFilter], index: usize) -> Result<String, ParseError> {
    let mut expander = Expander::new(filters);
    expander.filter(index, Mode::Plain)?;
    Ok(expander.output)
}

/// `text` with every macro replaced by its filter's query. `rust:parser` becomes
/// that query and `parser`. Words of a search must all match, so the query needs
/// no parentheses.
pub fn expand<'a>(text: &'a str, filters: &[CustomFilter]) -> Result<Cow<'a, str>, ParseError> {
    if macro_uses(text, filters).is_empty() {
        return Ok(Cow::Borrowed(text));
    }
    apply(text, &[], filters).map(Cow::Owned)
}

/// The search `text` within the results of the filters called `names`, with all
/// macros expanded.
pub fn apply(text: &str, names: &[String], filters: &[CustomFilter]) -> Result<String, ParseError> {
    let mut expander = Expander::new(filters);
    for name in names {
        let filter = find(filters, name)
            .and_then(|filter| position(filters, &filter.name))
            .ok_or_else(|| ParseError(format!("no custom filter is called “{name}”")))?;
        expander.filter(filter, Mode::Plain)?;
        expander.output.push(' ');
    }
    expander.text(text)?;
    expander.output.truncate(expander.output.trim_end().len());
    Ok(expander.output)
}

/// Parse a search that may use macros.
pub fn parse(text: &str, filters: &[CustomFilter]) -> Result<Query, ParseError> {
    Query::parse(&expand(text, filters)?)
}

#[cfg(test)]
mod tests;
