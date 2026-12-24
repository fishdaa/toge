//! Evaluate a parsed Query against Index entries.

use crate::index::{EntryRef, Index, contains_ignore_case, entry_id};
use crate::media;
use crate::query::{Query, RangeFilter, TextTerm};
use fuzzy::FuzzyNeedle;
use memchr::{memchr2, memmem};
use regex::{Regex, RegexBuilder};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

pub(crate) mod fuzzy;

struct CompiledTerms {
    items: Vec<CompiledTerm>,
    /// Expected parent folder, lowercased once when matching ignores case.
    parent: Option<ParentFilter>,
    /// `path:` substring, prepared once for the whole scan.
    path_filter: Option<PathFilter>,
    /// Parent, `under:`, depth and `path:` results per parent directory: entries of
    /// one directory share them, so each directory is checked once.
    dir_memo: RefCell<DirMemo>,
    /// Reused buffer for building entry paths.
    scratch: RefCell<String>,
}

/// [`DirMemo`] flags: the directory was checked; its entries pass the parent,
/// `under:` and depth filters; its path already contains the `path:` text.
const MEMO_KNOWN: u8 = 1;
const MEMO_DIR_OK: u8 = 2;
const MEMO_PATH_IN_PARENT: u8 = 4;
const MEMO_PATH_MAY_STRADDLE: u8 = 8;

#[derive(Default)]
struct DirMemo {
    /// The [`Index::dirs_version`] the flags belong to.
    version: u64,
    flags: Vec<u8>,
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

    fn needle_bytes(&self) -> &[u8] {
        match self {
            Self::Exact(finder) => finder.needle(),
            Self::Folded(needle) => needle,
        }
    }

    fn needle_len(&self) -> usize {
        self.needle_bytes().len()
    }

    fn has_slash(&self) -> bool {
        self.needle_bytes().contains(&b'/')
    }

    /// Whether a match can straddle the `'/'` between `parent` and a child's
    /// filename. True only if the filter contains a `'/'` and `parent` ends
    /// with the prefix before some `'/'` in the filter.
    fn may_straddle(&self, parent: &str) -> bool {
        let needle = self.needle_bytes();
        let mut parent_lower: Option<String> = None;
        for (slash, &byte) in needle.iter().enumerate() {
            if byte != b'/' {
                continue;
            }
            if slash == 0 {
                return true;
            }
            let prefix = &needle[..slash];
            let matches = match self {
                Self::Exact(_) => parent.as_bytes().ends_with(prefix),
                Self::Folded(_) => {
                    if parent.is_ascii() && prefix.is_ascii() {
                        parent.len() >= prefix.len()
                            && parent.as_bytes()[parent.len() - prefix.len()..]
                                .eq_ignore_ascii_case(prefix)
                    } else {
                        let lowered = parent_lower.get_or_insert_with(|| parent.to_lowercase());
                        lowered.as_bytes().ends_with(prefix)
                    }
                }
            };
            if matches {
                return true;
            }
        }
        false
    }

    /// Whether the filter text occurs in `entry`'s path somewhere other
    /// than wholly inside its parent directory: in the name, or across the
    /// separator. `scratch` receives the end of the path that can hold
    /// such a match: the name, the separator and as many characters of the
    /// parent as the filter is long, less one (every character folds to at
    /// least one byte).
    fn is_in_tail(&self, entry: EntryRef<'_>, scratch: &mut String) -> bool {
        let [parent, separator, name] = entry.path_parts();
        let keep = self.needle_len().saturating_sub(1);
        let tail_start = if keep == 0 {
            parent.len()
        } else {
            parent
                .char_indices()
                .rev()
                .nth(keep - 1)
                .map_or(0, |(at, _)| at)
        };
        scratch.clear();
        scratch.push_str(&parent[tail_start..]);
        scratch.push_str(separator);
        scratch.push_str(name);
        self.is_in(scratch)
    }
}

/// Whether an entry's parent and depth checks depend only on its parent
/// directory's text: true unless its name makes `Path` treat the last
/// component specially.
fn parent_determines_dir_checks(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
}

enum CompiledTerm {
    Substring(String),
    Wildcard(String),
    Regex(Regex),
    Fuzzy(Box<FuzzyNeedle>),
    Not(Box<CompiledTerm>),
    Or(Vec<CompiledTerm>),
}

/// Compile a regex term, or `None` if it is invalid.
pub(crate) fn term_regex(pattern: &str, match_case: bool) -> Option<Regex> {
    RegexBuilder::new(pattern)
        .case_insensitive(!match_case)
        .build()
        .ok()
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
                term_regex(p, match_case)
                    .expect("regex patterns should be validated during query parsing"),
            ),
            TextTerm::Fuzzy(s) => CompiledTerm::Fuzzy(Box::new(FuzzyNeedle::new(&cased(s)))),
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
        dir_memo: RefCell::default(),
        scratch: RefCell::default(),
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
/// Sorting and result limits are the caller's responsibility, and so are the
/// filters that compare matches with each other: when
/// [`Query::filters_duplicates`], collect the matches and pass them to
/// [`retain_duplicates`].
pub struct QueryMatcher {
    query: Query,
    compiled: CompiledTerms,
}

impl QueryMatcher {
    pub fn new(query: Query) -> Self {
        let compiled = compile(&query);
        Self { query, compiled }
    }

    pub fn matches(&self, entry: EntryRef<'_>) -> bool {
        entry_matches(entry, &self.query, &self.compiled)
    }
}

/// Tests file contents against the `content:` texts of a query. Works on bytes,
/// so text in another encoding still matches where it is ASCII. Letter case is
/// ignored, for every script, unless the query matches case.
pub struct ContentMatcher {
    needles: Vec<regex::bytes::Regex>,
}

impl ContentMatcher {
    pub fn new(query: &Query) -> Self {
        let needles = query
            .content
            .iter()
            .map(|text| {
                regex::bytes::RegexBuilder::new(&regex::escape(text))
                    .case_insensitive(!query.match_case)
                    .build()
                    .expect("content texts should be length-checked during query parsing")
            })
            .collect();
        Self { needles }
    }

    /// Whether `contents` holds every text.
    pub fn matches(&self, contents: &[u8]) -> bool {
        self.needles.iter().all(|needle| needle.is_match(contents))
    }
}

/// Lazily yield matching IDs in index order, using memory independent of index size.
/// This scans entries rather than materializing trigram candidates. Dropping the
/// iterator cancels the scan. Metadata is read as stored in the index.
/// Duplicate filters (`dupe:`, `sizedupe:`) have to see every match before
/// yielding any, so those queries collect their matches up front.
/// `content:` is not applied; see [`ContentMatcher`]. Neither are media filters,
/// except that files of the wrong type are left out; see
/// [`MediaMatcher`](crate::media::MediaMatcher).
pub fn iter_query<'a>(index: &'a Index, query: &Query) -> impl Iterator<Item = u32> + 'a {
    let (collected, scan) = if query.filters_duplicates() {
        (match_query(index, query), None)
    } else {
        let matcher = QueryMatcher::new(query.clone());
        let scan = index
            .iter()
            .enumerate()
            .filter(move |(_, entry)| matcher.matches(*entry))
            .map(|(id, _)| entry_id(id));
        (Vec::new(), Some(scan))
    };
    collected.into_iter().chain(scan.into_iter().flatten())
}

/// Apply `dupe:` and `sizedupe:` to `ids`, the entries matching the rest of
/// `query`: keep those whose name and/or size occurs more than once among them.
/// With both filters an entry must share its name *and* size with the same
/// other entry. Names ignore case unless the query matches case. Sizes only
/// compare files, and a size of 0 is never a duplicate: it also stands for a
/// size that was not indexed.
pub fn retain_duplicates(index: &Index, query: &Query, ids: &mut Vec<u32>) {
    if !query.filters_duplicates() {
        return;
    }
    let key = |id: u32| {
        let entry = index.entry(id);
        if query.duplicate_sizes && (entry.is_dir || entry.size == 0) {
            return None;
        }
        let name = if !query.duplicate_names {
            Cow::Borrowed("")
        } else if query.match_case || is_lowercase_ascii(entry.name()) {
            Cow::Borrowed(entry.name())
        } else {
            Cow::Owned(entry.name().to_lowercase())
        };
        let size = if query.duplicate_sizes { entry.size } else { 0 };
        Some((name, size))
    };
    let mut repeated: HashMap<(Cow<'_, str>, u64), bool> = HashMap::new();
    for key in ids.iter().filter_map(|&id| key(id)) {
        repeated
            .entry(key)
            .and_modify(|repeated| *repeated = true)
            .or_insert(false);
    }
    ids.retain(|&id| key(id).is_some_and(|key| repeated[&key]));
}

fn is_lowercase_ascii(text: &str) -> bool {
    text.bytes()
        .all(|byte| byte.is_ascii() && !byte.is_ascii_uppercase())
}

/// Sorted (index-order) IDs that may match, taken from the observed changes, the
/// run counts, or the extension and trigram indexes, or `None` when the query has
/// no selective seed and every entry must be scanned. Candidates still need the
/// full matcher.
pub fn candidate_ids(index: &Index, query: &Query) -> Option<Vec<u32>> {
    // Few entries have run counts or changes, so checking those is enough.
    if (query.run_count.as_ref()).is_some_and(|runs| runs.min.is_some_and(|min| min > 0)) {
        return Some(index.run_ids());
    }
    if query.recent_change.is_some() {
        return Some(index.changed_ids());
    }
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
    let by_extensions = |exts: &mut dyn Iterator<Item = &str>| {
        let mut ext_ids: Vec<u32> = Vec::new();
        for ext in exts {
            if let Some(ids_for_ext) = index.by_extension(ext) {
                ext_ids.extend(ids_for_ext);
            }
        }
        ext_ids.sort_unstable();
        ext_ids.dedup();
        ext_ids
    };
    if let Some(exts) = &query.ext {
        let ext_ids = by_extensions(&mut exts.iter().map(String::as_str));
        Some(if seeds.is_empty() {
            ext_ids
        } else {
            intersect_sorted_ids(&ext_ids, &index.search_substrings(&seeds))
        })
    } else if seeds.is_empty() {
        // Only a few types of files have dimensions, a duration or tags.
        media::candidate_extensions(&query.media).map(|exts| by_extensions(&mut exts.into_iter()))
    } else {
        Some(index.search_substrings(&seeds))
    }
}

pub fn match_query(index: &Index, query: &Query) -> Vec<u32> {
    let compiled = compile(query);
    let mut ids = match candidate_ids(index, query) {
        Some(mut ids) => {
            ids.retain(|&id| entry_matches(index.entry(id), query, &compiled));
            ids
        }
        None => (0..entry_id(index.count()))
            .filter(|&id| entry_matches(index.entry(id), query, &compiled))
            .collect(),
    };
    retain_duplicates(index, query, &mut ids);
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

fn entry_matches(entry: EntryRef<'_>, query: &Query, compiled: &CompiledTerms) -> bool {
    if query.require_file && entry.is_dir {
        return false;
    }
    if query.require_folder && !entry.is_dir {
        return false;
    }
    if let Some(attrs) = &query.attributes
        && attrs.dir.is_some()
        && attrs.dir != Some(entry.is_dir)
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
    if let Some(changed) = &query.recent_change
        && !entry
            .recent_change()
            .is_some_and(|time| in_range(time, changed))
    {
        return false;
    }
    if let Some(runs) = &query.run_count
        && !in_range(u64::from(entry.run_count()), runs)
    {
        return false;
    }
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
    if !query.media.is_empty()
        && media::decide_unread(&query.media, entry.extension(), entry.is_dir) == Some(false)
    {
        return false;
    }
    if checks_dirs(query, compiled) && !dir_checks_pass(entry, query, compiled) {
        return false;
    }

    if let Some(path_filter) = &compiled.path_filter {
        if let Some(dir) = entry.parent_id() {
            let flags = dir_flags(entry, dir, query, compiled);
            if flags & MEMO_PATH_IN_PARENT == 0 {
                let matched = if path_filter.has_slash() {
                    flags & MEMO_PATH_MAY_STRADDLE != 0
                        && path_filter.is_in_tail(entry, &mut compiled.scratch.borrow_mut())
                } else {
                    path_filter.is_in(entry.name())
                };
                if !matched {
                    return false;
                }
            }
        } else if !path_filter.is_in_tail(entry, &mut compiled.scratch.borrow_mut()) {
            return false;
        }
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

    if query.match_path {
        let mut path = compiled.scratch.borrow_mut();
        entry.write_path(&mut path);
        compiled
            .items
            .iter()
            .all(|term| compiled_term_matches(&path, term, query))
    } else {
        let name = entry.name();
        compiled
            .items
            .iter()
            .all(|term| compiled_term_matches(name, term, query))
    }
}

/// Whether the query has filters that [`dir_checks_on_path`] applies.
fn checks_dirs(query: &Query, compiled: &CompiledTerms) -> bool {
    compiled.parent.is_some() || query.depth.is_some() || !query.under.is_empty()
}

/// The `parent:`, `under:` and `depth:` filters, applied to the full path `path`.
fn dir_checks_on_path(path: &str, query: &Query, compiled: &CompiledTerms) -> bool {
    if !query.under.is_empty() {
        // Whole components from the root on: neither `/backup/docs` nor `/docs2` is
        // below `/docs`.
        let parent = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
        if !query.under.iter().all(|folder| parent.starts_with(folder)) {
            return false;
        }
    }
    if let Some(parent) = &compiled.parent {
        let actual = Path::new(path).parent().unwrap_or_else(|| Path::new(""));
        if !parent.matches(actual, !query.match_case) {
            return false;
        }
    }
    if let Some(depth) = &query.depth {
        let count = Path::new(path).parent().map_or(0, |parent| {
            parent
                .components()
                .filter(|part| matches!(part, Component::Normal(_)))
                .count()
        });
        if !in_range(u64::try_from(count).unwrap_or(u64::MAX), depth) {
            return false;
        }
    }
    true
}

fn dir_checks_pass(entry: EntryRef<'_>, query: &Query, compiled: &CompiledTerms) -> bool {
    match entry.parent_id() {
        Some(dir) if parent_determines_dir_checks(entry.name()) => {
            dir_flags(entry, dir, query, compiled) & MEMO_DIR_OK != 0
        }
        _ => {
            let mut path = compiled.scratch.borrow_mut();
            entry.write_path(&mut path);
            dir_checks_on_path(&path, query, compiled)
        }
    }
}

/// The memoized flags of parent directory `dir`, computing them from
/// `entry` (an entry of that directory) the first time.
fn dir_flags(entry: EntryRef<'_>, dir: u32, query: &Query, compiled: &CompiledTerms) -> u8 {
    let mut memo = compiled.dir_memo.borrow_mut();
    let index = entry.index();
    if memo.version != index.dirs_version() {
        memo.version = index.dirs_version();
        memo.flags.clear();
    }
    if memo.flags.len() < index.dir_slots() {
        memo.flags.resize(index.dir_slots(), 0);
    }
    let flags = memo.flags[dir as usize];
    if flags & MEMO_KNOWN != 0 {
        return flags;
    }
    let parent = entry.parent().unwrap_or_default();
    let mut flags = MEMO_KNOWN;
    if let Some(filter) = &compiled.path_filter {
        if filter.is_in(parent) {
            flags |= MEMO_PATH_IN_PARENT;
        } else if filter.may_straddle(parent) {
            flags |= MEMO_PATH_MAY_STRADDLE;
        }
    }
    if checks_dirs(query, compiled) {
        // Any entry of the directory with a plain name gives the same answer,
        // so a stand-in name is used for entries that have none.
        let mut path = compiled.scratch.borrow_mut();
        path.clear();
        path.push_str(parent);
        path.push_str("/x");
        if dir_checks_on_path(&path, query, compiled) {
            flags |= MEMO_DIR_OK;
        }
    } else {
        flags |= MEMO_DIR_OK;
    }
    memo.flags[dir as usize] = flags;
    flags
}

/// Whether `term` matches `text`: the entry's name, or its path when the
/// query matches paths.
fn compiled_term_matches(text: &str, term: &CompiledTerm, query: &Query) -> bool {
    match term {
        CompiledTerm::Substring(s) => {
            let needle = s.as_bytes();
            if needle.is_empty() {
                return true;
            }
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
            if query.match_case {
                regex_matches(re, text, query.match_whole_word)
            } else {
                regex_matches(re, &text.to_lowercase(), query.match_whole_word)
            }
        }
        CompiledTerm::Fuzzy(needle) => {
            needle.matches(text, !query.match_case, query.match_whole_word)
        }
        CompiledTerm::Not(inner) => !compiled_term_matches(text, inner, query),
        CompiledTerm::Or(items) => items
            .iter()
            .any(|item| compiled_term_matches(text, item, query)),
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

pub(crate) fn is_word_char(ch: char) -> bool {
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
