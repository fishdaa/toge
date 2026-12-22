//! Evaluate a parsed Query against Index entries.

use crate::index::{Entry, Index, contains_ignore_case, entry_id};
use crate::query::{Query, RangeFilter, TextTerm};
use memchr::{memchr2, memmem};
use regex::{Regex, RegexBuilder};
use std::path::{Component, Path, PathBuf};

struct CompiledTerms {
    items: Vec<CompiledTerm>,
    /// Expected parent folder, lowercased once when matching ignores case.
    parent: Option<ParentFilter>,
    /// `path:` substring, prepared once for the whole scan.
    path_filter: Option<PathFilter>,
}

struct ParentFilter {
    expected: PathBuf,
    /// The expected path's bytes when it is in canonical form (no empty or `.`
    /// segments), which lets most entries be rejected by a byte comparison.
    canonical: Option<Box<[u8]>>,
}

impl ParentFilter {
    fn new(expected: PathBuf) -> Self {
        let bytes = expected.as_os_str().as_encoded_bytes();
        let canonical = (cfg!(unix) && is_canonical_path(bytes)).then(|| bytes.into());
        Self {
            expected,
            canonical,
        }
    }

    /// `actual == expected`, comparing ASCII-insensitively when `fold` (the
    /// expected path is then already lowercase).
    fn matches(&self, actual: &Path, fold: bool) -> bool {
        let bytes = actual.as_os_str().as_encoded_bytes();
        if let Some(expected) = &self.canonical
            && (!fold || bytes.is_ascii())
        {
            if bytes.len() < expected.len() {
                // Normalising never lengthens a path.
                return false;
            }
            let same = if fold {
                bytes.eq_ignore_ascii_case(expected)
            } else {
                bytes == &**expected
            };
            if bytes.len() == expected.len() {
                // Equal length and different text: `actual` is canonical too, or
                // it would normalise to something shorter than `expected`.
                return same;
            }
            if same || is_canonical_path(bytes) {
                return same;
            }
            // A longer, non-canonical spelling (`a//b`, `a/./b`) may still equal it.
        }
        if !fold {
            actual == self.expected
        } else if actual.as_os_str().is_ascii() {
            paths_eq_ignore_ascii_case(actual, &self.expected)
        } else {
            Path::new(&actual.to_string_lossy().to_lowercase()) == self.expected
        }
    }
}

/// Whether `path` is spelled exactly as its components joined by `/`: no empty
/// segments (`//`, trailing `/`) and no `.` segments.
fn is_canonical_path(path: &[u8]) -> bool {
    path.split(|&byte| byte == b'/')
        .enumerate()
        .all(|(index, segment)| {
            if index == 0 {
                segment != b"."
            } else {
                !segment.is_empty() && segment != b"."
            }
        })
}

enum PathFilter {
    /// Case-sensitive: a searcher built once from the filter text.
    Exact(Box<memmem::Finder<'static>>),
    /// Case-insensitive: the lowercased filter, compared without copying the path.
    Folded(Box<[u8]>),
}

impl PathFilter {
    fn new(filter: &str, match_case: bool) -> Self {
        if match_case {
            Self::Exact(Box::new(
                memmem::Finder::new(filter.as_bytes()).into_owned(),
            ))
        } else {
            Self::Folded(filter.to_lowercase().into_bytes().into_boxed_slice())
        }
    }

    fn is_in(&self, path: &str) -> bool {
        match self {
            Self::Exact(finder) => finder.find(path.as_bytes()).is_some(),
            Self::Folded(needle) => contains_ignore_case(path, needle),
        }
    }
}

enum CompiledTerm {
    Substring(String),
    Wildcard(String),
    Regex(Regex),
    Not(Box<CompiledTerm>),
    Or(Vec<CompiledTerm>),
}

// Case-insensitive needles are lowercased once here rather than per entry.
fn compile_terms(terms: &[TextTerm], match_case: bool) -> Vec<CompiledTerm> {
    let cased = |text: &String| {
        if match_case {
            text.clone()
        } else {
            text.to_lowercase()
        }
    };
    terms
        .iter()
        .map(|term| match term {
            TextTerm::Substring(s) => CompiledTerm::Substring(cased(s)),
            TextTerm::Wildcard(p) => CompiledTerm::Wildcard(cased(p)),
            TextTerm::Regex(p) => CompiledTerm::Regex(
                RegexBuilder::new(p)
                    .case_insensitive(!match_case)
                    .build()
                    .expect("regex patterns should be validated during query parsing"),
            ),
            TextTerm::Not(inner) => CompiledTerm::Not(Box::new(
                compile_terms(&[inner.as_ref().clone()], match_case)
                    .into_iter()
                    .next()
                    .unwrap(),
            )),
            TextTerm::Or(items) => CompiledTerm::Or(compile_terms(items, match_case)),
        })
        .collect()
}

fn compile(query: &Query) -> CompiledTerms {
    CompiledTerms {
        items: compile_terms(&query.terms, query.match_case),
        parent: query.parent_filter.as_ref().map(|parent| {
            ParentFilter::new(if query.match_case {
                PathBuf::from(parent)
            } else {
                PathBuf::from(parent.to_lowercase())
            })
        }),
        path_filter: query
            .path_filter
            .as_deref()
            .map(|filter| PathFilter::new(filter, query.match_case)),
    }
}

/// A reusable matcher for incremental scans, without a result-ID buffer.
/// Sorting and result limits are the caller's responsibility.
pub struct QueryMatcher {
    query: Query,
    compiled: CompiledTerms,
}

impl QueryMatcher {
    pub fn new(query: Query) -> Self {
        let compiled = compile(&query);
        Self { query, compiled }
    }

    pub fn matches(&self, entry: &Entry) -> bool {
        entry_matches(entry, &self.query, &self.compiled)
    }
}

/// Lazily yield matching IDs in index order, using memory independent of index size.
/// This scans entries rather than materializing trigram candidates. Dropping the
/// iterator cancels the scan. Metadata is read as stored in the index.
pub fn iter_query<'a>(index: &'a Index, query: &Query) -> impl Iterator<Item = u32> + 'a {
    let matcher = QueryMatcher::new(query.clone());
    index
        .entries
        .iter()
        .enumerate()
        .filter(move |(_, entry)| matcher.matches(entry))
        .map(|(id, _)| entry_id(id))
}

/// Sorted (index-order) IDs that may match, taken from the extension and
/// trigram indexes, or `None` when the query has no selective seed and every
/// entry must be scanned. Candidates still need the full matcher.
pub fn candidate_ids(index: &Index, query: &Query) -> Option<Vec<u32>> {
    // Every positive substring term must appear in the name, so all of their
    // trigrams are intersected: a rare term prunes what a common one leaves.
    // Trigrams are indexed on `name.to_lowercase()`, which is context-sensitive
    // for some Unicode characters (e.g. Greek sigma: "ΟΣ" -> "ος" while "ΟΣΑ"
    // -> "οσα"). Under `match_case`, seed only with ASCII terms so case-sensitive
    // Unicode matches are never dropped before exact verification.
    let seeds: Vec<&str> = if query.match_path {
        Vec::new()
    } else {
        query
            .terms
            .iter()
            .filter_map(|term| match term {
                TextTerm::Substring(value)
                    if value.len() >= 3 && (!query.match_case || value.is_ascii()) =>
                {
                    Some(value.as_str())
                }
                _ => None,
            })
            .collect()
    };
    if let Some(exts) = &query.ext {
        let mut ext_ids: Vec<u32> = Vec::new();
        for ext in exts {
            if let Some(ids_for_ext) = index.by_extension(ext) {
                ext_ids.extend(ids_for_ext);
            }
        }
        ext_ids.sort_unstable();
        ext_ids.dedup();
        Some(if seeds.is_empty() {
            ext_ids
        } else {
            intersect_sorted_ids(&ext_ids, &index.search_substrings(&seeds))
        })
    } else if seeds.is_empty() {
        None
    } else {
        Some(index.search_substrings(&seeds))
    }
}

pub fn match_query(index: &Index, query: &Query) -> Vec<u32> {
    let mut ids =
        candidate_ids(index, query).unwrap_or_else(|| (0..entry_id(index.count())).collect());
    let compiled = compile(query);

    ids.retain(|&id| {
        let entry = &index.entries[id as usize];
        entry_matches(entry, query, &compiled)
    });
    ids
}

fn intersect_sorted_ids(left: &[u32], right: &[u32]) -> Vec<u32> {
    let mut result = Vec::with_capacity(left.len().min(right.len()));
    let (mut left_idx, mut right_idx) = (0, 0);

    while left_idx < left.len() && right_idx < right.len() {
        match left[left_idx].cmp(&right[right_idx]) {
            std::cmp::Ordering::Less => left_idx += 1,
            std::cmp::Ordering::Greater => right_idx += 1,
            std::cmp::Ordering::Equal => {
                result.push(left[left_idx]);
                left_idx += 1;
                right_idx += 1;
            }
        }
    }

    result
}

fn entry_matches(entry: &Entry, query: &Query, compiled: &CompiledTerms) -> bool {
    if let Some(exts) = &query.ext
        && (entry.is_dir
            || !exts.iter().any(|ext| {
                if entry.extension().is_ascii() && ext.is_ascii() {
                    ext.eq_ignore_ascii_case(entry.extension())
                } else {
                    *ext == entry.extension().to_lowercase()
                }
            }))
    {
        return false;
    }
    if let Some(parent) = &compiled.parent {
        let actual = Path::new(&entry.path)
            .parent()
            .unwrap_or_else(|| Path::new(""));
        if !parent.matches(actual, !query.match_case) {
            return false;
        }
    }
    if let Some(depth) = &query.depth {
        let count = Path::new(&entry.path).parent().map_or(0, |parent| {
            parent
                .components()
                .filter(|part| matches!(part, Component::Normal(_)))
                .count()
        });
        if !in_range(u64::try_from(count).unwrap_or(u64::MAX), depth) {
            return false;
        }
    }
    if query.require_file && entry.is_dir {
        return false;
    }
    if query.require_folder && !entry.is_dir {
        return false;
    }

    if let Some(path_filter) = &compiled.path_filter
        && !path_filter.is_in(&entry.path)
    {
        return false;
    }

    if let Some(size_filter) = &query.size
        && !in_range(entry.size, size_filter)
    {
        return false;
    }

    if let Some(dm) = &query.date_modified
        && !in_range(entry.modified, dm)
    {
        return false;
    }

    if let Some(dc) = &query.date_created
        && !in_range(entry.created, dc)
    {
        return false;
    }

    if let Some(da) = &query.date_accessed
        && !in_range(entry.accessed, da)
    {
        return false;
    }

    if let Some(attrs) = &query.attributes
        && attrs.dir.is_some()
        && attrs.dir != Some(entry.is_dir)
    {
        return false;
    }
    if let Some(attrs) = &query.attributes
        && attrs
            .hidden
            .is_some_and(|hidden| hidden != entry.name().starts_with('.'))
    {
        return false;
    }

    if compiled.items.is_empty() {
        return true;
    }

    compiled
        .items
        .iter()
        .all(|term| compiled_term_matches(entry, term, query))
}

fn compiled_term_matches(entry: &Entry, term: &CompiledTerm, query: &Query) -> bool {
    match term {
        CompiledTerm::Substring(s) => {
            let needle = s.as_bytes();
            if needle.is_empty() {
                return true;
            }
            let text = if query.match_path {
                entry.path.as_str()
            } else {
                entry.name()
            };
            if query.match_whole_word {
                if query.match_case {
                    contains_whole_word_bytes(text.as_bytes(), needle)
                } else {
                    contains_whole_word_ignore_case(text, needle)
                }
            } else if query.match_case {
                text.as_bytes().windows(needle.len()).any(|w| w == needle)
            } else {
                contains_ignore_case(text, needle)
            }
        }
        CompiledTerm::Wildcard(pattern) => {
            let text = if query.match_path {
                &entry.path
            } else {
                entry.name()
            };
            // The pattern is already lowercased. ASCII text is folded while
            // matching instead of copying every entry's name to lowercase it.
            let lowered;
            let (target, fold) = if query.match_case {
                (text, false)
            } else if text.is_ascii() {
                (text, true)
            } else {
                lowered = text.to_lowercase();
                (lowered.as_str(), false)
            };
            if query.whole_filename {
                glob_match_from(target.as_bytes(), pattern.as_bytes(), false, fold)
            } else if query.match_whole_word {
                glob_match_word(target, pattern, fold)
            } else {
                glob_match_substring(target, pattern, fold)
            }
        }
        CompiledTerm::Regex(re) => {
            let text = if query.match_path {
                &entry.path
            } else {
                entry.name()
            };
            if query.match_case {
                regex_matches(re, text, query.match_whole_word)
            } else {
                regex_matches(re, &text.to_lowercase(), query.match_whole_word)
            }
        }
        CompiledTerm::Not(inner) => !compiled_term_matches(entry, inner, query),
        CompiledTerm::Or(items) => items
            .iter()
            .any(|item| compiled_term_matches(entry, item, query)),
    }
}

fn in_range<T: PartialOrd + Copy>(value: T, range: &RangeFilter<T>) -> bool {
    if let Some(min) = range.min
        && value < min
    {
        return false;
    }
    if let Some(max) = range.max
        && value > max
    {
        return false;
    }
    true
}

fn contains_whole_word_bytes(text: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    if !text.is_ascii() || !needle.is_ascii() {
        let text = std::str::from_utf8(text).unwrap_or_default();
        let needle = std::str::from_utf8(needle).unwrap_or_default();
        return contains_whole_word(text, needle);
    }

    ascii_word_match(text, needle, false)
}

/// Whole-word match of a lowercased `needle` against `text` ignoring case,
/// without copying `text` when it is ASCII.
fn contains_whole_word_ignore_case(text: &str, needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if text.is_ascii() && needle_lower.is_ascii() {
        return ascii_word_match(text.as_bytes(), needle_lower, true);
    }
    contains_whole_word_bytes(text.to_lowercase().as_bytes(), needle_lower)
}

fn is_ascii_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether some maximal run of ASCII word characters in `text` equals `needle`
/// (ignoring ASCII case when `fold`, where `needle` is lowercase). Scans for the
/// needle and checks the bytes around it rather than splitting `text` into words.
fn ascii_word_match(text: &[u8], needle: &[u8], fold: bool) -> bool {
    // A word holds only word characters, so any other needle matches no word.
    if !needle.iter().all(|&byte| is_ascii_word_byte(byte)) {
        return false;
    }
    let first = needle[0];
    let first_upper = if fold {
        first.to_ascii_uppercase()
    } else {
        first
    };
    let mut from = 0;
    while let Some(offset) = memchr2(first, first_upper, &text[from..]) {
        let start = from + offset;
        let end = start + needle.len();
        if end > text.len() {
            return false;
        }
        let bounded = (start == 0 || !is_ascii_word_byte(text[start - 1]))
            && text.get(end).is_none_or(|&byte| !is_ascii_word_byte(byte));
        let same = if fold {
            text[start..end].eq_ignore_ascii_case(needle)
        } else {
            &text[start..end] == needle
        };
        if bounded && same {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Component-wise `Path` equality where `a` may differ in ASCII case from the
/// (already lowercase) `b`.
fn paths_eq_ignore_ascii_case(a: &Path, b: &Path) -> bool {
    let (mut a, mut b) = (a.components(), b.components());
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) => {
                if !x
                    .as_os_str()
                    .as_encoded_bytes()
                    .eq_ignore_ascii_case(y.as_os_str().as_encoded_bytes())
                {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

fn regex_matches(re: &Regex, text: &str, whole_word: bool) -> bool {
    if !whole_word {
        return re.is_match(text);
    }

    word_spans(text).any(|word| {
        re.find_iter(word)
            .any(|m| m.start() == 0 && m.end() == word.len())
    })
}

fn glob_match_word(text: &str, pattern: &str, fold: bool) -> bool {
    word_spans(text).any(|word| glob_match_from(word.as_bytes(), pattern.as_bytes(), false, fold))
}

fn contains_whole_word(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }

    word_spans(text).any(|word| word == needle)
}

/// The maximal runs of word characters in `text`, without collecting them.
fn word_spans(text: &str) -> impl Iterator<Item = &str> {
    text.split(|ch: char| !is_word_char(ch))
        .filter(|word| !word.is_empty())
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[cfg(test)]
fn glob_match(text: &str, pattern: &str) -> bool {
    glob_match_from(text.as_bytes(), pattern.as_bytes(), false, false)
}

/// Whether `pattern` matches some suffix of `text`, i.e. `*` + `pattern`.
fn glob_match_substring(text: &str, pattern: &str, fold: bool) -> bool {
    if !pattern.contains('*') && !pattern.contains('?') {
        return if fold {
            contains_ignore_case(text, pattern.as_bytes())
        } else {
            text.contains(pattern)
        };
    }
    glob_match_from(text.as_bytes(), pattern.as_bytes(), true, fold)
}

/// Iterative `*`/`?` matching with single-star backtracking: O(text × pattern)
/// at worst and allocation-free, since it runs once per indexed entry. Works on
/// UTF-8 bytes; `?` and backtracking step whole characters, so literal bytes are
/// only ever compared from a character boundary. With `fold`, text bytes are
/// ASCII-lowercased before comparing with the (lowercase) pattern.
pub(crate) fn glob_match_from(text: &[u8], pattern: &[u8], leading_star: bool, fold: bool) -> bool {
    let char_len = |lead: u8| match lead {
        0xF0.. => 4,
        0xE0.. => 3,
        0xC0.. => 2,
        _ => 1,
    };
    let (mut ti, mut pi) = (0, 0);
    // Pattern index after the last `*`, and the text index it is retried from.
    let mut star = leading_star.then_some((0, 0));
    while ti < text.len() {
        match pattern.get(pi) {
            Some(b'*') => {
                pi += 1;
                star = Some((pi, ti));
            }
            Some(b'?') => {
                ti += char_len(text[ti]);
                pi += 1;
            }
            Some(&byte) if byte == text[ti] || (fold && byte == text[ti].to_ascii_lowercase()) => {
                ti += 1;
                pi += 1;
            }
            _ => {
                let Some((star_pi, star_ti)) = star else {
                    return false;
                };
                let retry = star_ti + char_len(text[star_ti]);
                star = Some((star_pi, retry));
                (pi, ti) = (star_pi, retry);
            }
        }
    }
    pattern[pi..].iter().all(|&byte| byte == b'*')
}

#[cfg(test)]
mod tests;
