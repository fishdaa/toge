//! Which parts of a result's Name and Path cells matched the query.
//!
//! Spans are computed only for the rows on screen, from the query the search
//! field holds, so highlighting costs nothing per result however many there are.
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use toge_core::query::{Query, TextTerm};

/// Spans drawn per cell; a one-letter query can match a long path many times.
const MAX_SPANS: usize = 24;
/// Cells whose spans are remembered, comfortably more than fit on a screen.
const CACHE_LIMIT: usize = 1024;

/// One character of a text as it is compared, and the bytes it came from.
/// Lowercasing can change lengths, so offsets are carried along.
struct Folded {
    ch: char,
    source: Range<usize>,
}

fn fold(text: &str, match_case: bool) -> Vec<Folded> {
    let mut result = Vec::with_capacity(text.len());
    for (start, ch) in text.char_indices() {
        let source = start..start + ch.len_utf8();
        if match_case {
            result.push(Folded { ch, source });
        } else {
            result.extend(ch.to_lowercase().map(|ch| Folded {
                ch,
                source: source.clone(),
            }));
        }
    }
    result
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Ranges of the maximal runs of word characters.
fn words(text: &[Folded]) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    let mut start = None;
    for (index, folded) in text.iter().enumerate() {
        if is_word_char(folded.ch) {
            start.get_or_insert(index);
        } else if let Some(start) = start.take() {
            result.push(start..index);
        }
    }
    if let Some(start) = start {
        result.push(start..text.len());
    }
    result
}

/// A run of a wildcard pattern between `*`s; `None` stands for `?`.
type Chunk = Vec<Option<char>>;

fn chunk_at(text: &[Folded], chunk: &Chunk, at: usize) -> bool {
    text.get(at..at + chunk.len()).is_some_and(|window| {
        window
            .iter()
            .zip(chunk)
            .all(|(folded, expected)| expected.is_none_or(|ch| ch == folded.ch))
    })
}

/// Match `pattern` within `bounds` and mark the characters it names literally.
/// `anchored` requires the pattern to span all of `bounds`.
fn wildcard(
    text: &[Folded],
    pattern: &[Folded],
    bounds: &Range<usize>,
    anchored: bool,
    marks: &mut Vec<Range<usize>>,
) {
    let text = &text[..bounds.end];
    let chunks: Vec<Chunk> = pattern
        .split(|folded| folded.ch == '*')
        .map(|chunk| {
            chunk
                .iter()
                .map(|folded| (folded.ch != '?').then_some(folded.ch))
                .collect()
        })
        .collect();
    let mut at = bounds.start;
    let mut placed = Vec::new();
    for (index, chunk) in chunks.iter().enumerate() {
        let position = if anchored && index + 1 == chunks.len() {
            // The last chunk ends the text, and also starts it without any `*`.
            text.len()
                .checked_sub(chunk.len())
                .filter(|&end| end >= at && (index > 0 || end == at))
                .filter(|&end| chunk_at(text, chunk, end))
        } else if anchored && index == 0 {
            chunk_at(text, chunk, at).then_some(at)
        } else {
            (at..=text.len()).find(|&start| chunk_at(text, chunk, start))
        };
        let Some(position) = position else { return };
        placed.push((position, chunk));
        at = position + chunk.len();
    }
    for (position, chunk) in placed {
        for (offset, expected) in chunk.iter().enumerate() {
            if expected.is_some() {
                marks.push(position + offset..position + offset + 1);
            }
        }
    }
}

fn substring(text: &[Folded], needle: &[Folded], whole_word: bool, marks: &mut Vec<Range<usize>>) {
    if needle.is_empty() {
        return;
    }
    let same = |window: &[Folded]| {
        window.len() == needle.len() && window.iter().zip(needle).all(|(a, b)| a.ch == b.ch)
    };
    if whole_word {
        marks.extend(
            words(text)
                .into_iter()
                .filter(|word| same(&text[word.clone()])),
        );
        return;
    }
    let mut at = 0;
    while at + needle.len() <= text.len() {
        if same(&text[at..at + needle.len()]) {
            marks.push(at..at + needle.len());
            at += needle.len();
        } else {
            at += 1;
        }
    }
}

/// Typos a `fuzzy:` term of `len` characters may have, as in toge-core's matcher.
fn max_edits(len: usize) -> usize {
    match len {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

/// Align `needle` with the closest part of `bounds` (all of it when `anchored`)
/// and mark the characters they share. Returns whether it is close enough.
fn near(
    text: &[Folded],
    needle: &[Folded],
    bounds: &Range<usize>,
    anchored: bool,
    marks: &mut Vec<Range<usize>>,
) -> bool {
    let window = &text[bounds.clone()];
    // costs[i][j]: edits between the first i needle characters and text ending at j.
    let mut costs = vec![vec![0; window.len() + 1]; needle.len() + 1];
    if anchored {
        costs[0] = (0..=window.len()).collect();
    }
    let swapped = |i: usize, j: usize| {
        i > 1
            && j > 1
            && needle[i - 1].ch == window[j - 2].ch
            && needle[i - 2].ch == window[j - 1].ch
    };
    for i in 1..=needle.len() {
        costs[i][0] = i;
        for j in 1..=window.len() {
            let mut cost = (costs[i - 1][j - 1]
                + usize::from(needle[i - 1].ch != window[j - 1].ch))
            .min(costs[i - 1][j] + 1)
            .min(costs[i][j - 1] + 1);
            if swapped(i, j) {
                cost = cost.min(costs[i - 2][j - 2] + 1);
            }
            costs[i][j] = cost;
        }
    }
    let last = &costs[needle.len()];
    let end = if anchored {
        window.len()
    } else {
        (0..=window.len()).min_by_key(|&j| last[j]).unwrap_or(0)
    };
    if last[end] > max_edits(needle.len()) {
        return false;
    }
    let (mut i, mut j) = (needle.len(), end);
    while i > 0 && j > 0 {
        let same = needle[i - 1].ch == window[j - 1].ch;
        if costs[i][j] == costs[i - 1][j - 1] + usize::from(!same) {
            if same {
                marks.push(bounds.start + j - 1..bounds.start + j);
            }
            (i, j) = (i - 1, j - 1);
        } else if swapped(i, j) && costs[i][j] == costs[i - 2][j - 2] + 1 {
            marks.push(bounds.start + j - 2..bounds.start + j);
            (i, j) = (i - 2, j - 2);
        } else if costs[i][j] == costs[i - 1][j] + 1 {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    true
}

/// Mark the first place where `needle`'s characters occur in order and close
/// together, as an abbreviation does.
fn spread(text: &[Folded], needle: &[Folded], marks: &mut Vec<Range<usize>>) {
    if needle.len() < 3 {
        return;
    }
    let limit = needle.len() * 2 + 2;
    for start in 0..text.len() {
        let mut at = start;
        let end = text.len().min(start + limit);
        let found: Option<Vec<_>> = needle
            .iter()
            .map(|expected| {
                let offset = text[at..end].iter().position(|c| c.ch == expected.ch)?;
                at += offset + 1;
                Some(at - 1..at)
            })
            .collect();
        if let Some(found) = found {
            marks.extend(found);
            return;
        }
    }
}

fn mark_term(query: &Query, term: &TextTerm, text: &[Folded], marks: &mut Vec<Range<usize>>) {
    match term {
        TextTerm::Substring(needle) => {
            let needle = fold(needle, query.match_case);
            substring(text, &needle, query.match_whole_word, marks);
        }
        TextTerm::Wildcard(pattern) => {
            let pattern = fold(pattern, query.match_case);
            if query.whole_filename {
                wildcard(text, &pattern, &(0..text.len()), true, marks);
            } else if query.match_whole_word {
                for word in words(text) {
                    wildcard(text, &pattern, &word, true, marks);
                }
            } else {
                wildcard(text, &pattern, &(0..text.len()), false, marks);
            }
        }
        TextTerm::Fuzzy(needle) => {
            let needle = fold(needle, query.match_case);
            let before = marks.len();
            substring(text, &needle, query.match_whole_word, marks);
            if marks.len() > before {
                return;
            }
            if query.match_whole_word {
                for word in words(text) {
                    near(text, &needle, &word, true, marks);
                }
            } else if !near(text, &needle, &(0..text.len()), false, marks) {
                spread(text, &needle, marks);
            }
        }
        TextTerm::Or(terms) => {
            for term in terms {
                mark_term(query, term, text, marks);
            }
        }
        // An excluded term is absent by definition. Regular expressions would
        // need the engine toge-core keeps private; guessing would mislead.
        TextTerm::Not(_) | TextTerm::Regex(_) => {}
    }
}

/// Byte ranges of the original text covered by `marks`, sorted and merged.
fn source_ranges(text: &[Folded], marks: &[Range<usize>]) -> Vec<Range<usize>> {
    let mut ranges: Vec<Range<usize>> = marks
        .iter()
        .filter(|mark| !mark.is_empty())
        .map(|mark| text[mark.start].source.start..text[mark.end - 1].source.end)
        .collect();
    ranges.sort_unstable_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::with_capacity(ranges.len());
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// Matched byte ranges within the Path cell (`path_column`) or the Name cell.
pub fn cell_ranges(
    query: &Query,
    name: &str,
    parent: &str,
    path_column: bool,
) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    if !path_column && !query.match_path {
        let text = fold(name, query.match_case);
        let mut marks = Vec::new();
        for term in &query.terms {
            mark_term(query, term, &text, &mut marks);
        }
        ranges = source_ranges(&text, &marks);
    }
    if query.match_path || query.path_filter.is_some() {
        // Path matches may run across the separator, so search the whole path
        // and keep the part that falls inside this cell.
        let path = format!("{parent}/{name}");
        let text = fold(&path, query.match_case);
        let mut marks = Vec::new();
        if query.match_path {
            for term in &query.terms {
                mark_term(query, term, &text, &mut marks);
            }
        }
        if let Some(filter) = &query.path_filter {
            substring(&text, &fold(filter, query.match_case), false, &mut marks);
        }
        let cell = if path_column {
            0..parent.len()
        } else {
            parent.len() + 1..path.len()
        };
        ranges.extend(
            source_ranges(&text, &marks)
                .into_iter()
                .map(|range| range.start.max(cell.start)..range.end.min(cell.end))
                .filter(|range| range.start < range.end)
                .map(|range| range.start - cell.start..range.end - cell.start),
        );
        ranges.sort_unstable_by_key(|range| (range.start, range.end));
    }
    ranges.truncate(MAX_SPANS);
    ranges
}

type Spans = ModelRc<crate::MatchSpan>;

/// Spans for the cells on screen, kept until the query changes so that
/// scrolling only computes rows that come into view.
#[derive(Default)]
struct Highlighter {
    raw: String,
    query: Query,
    cells: HashMap<(SharedString, SharedString, bool), Spans>,
}

impl Highlighter {
    fn spans(&mut self, raw: &str, name: SharedString, parent: SharedString, path: bool) -> Spans {
        if self.raw != raw {
            self.raw = raw.to_string();
            // Keep the last valid query's highlights while a quote is still open.
            if let Ok(query) = Query::parse(raw) {
                self.query = query;
                self.cells.clear();
            }
        }
        if self.cells.len() >= CACHE_LIMIT {
            self.cells.clear();
        }
        let query = &self.query;
        self.cells
            .entry((name, parent, path))
            .or_insert_with_key(|(name, parent, path)| {
                let cell = if *path { parent } else { name };
                let spans: Vec<_> = cell_ranges(query, name, parent, *path)
                    .into_iter()
                    .map(|range| crate::MatchSpan {
                        through: cell[..range.end].into(),
                        text: cell[range].into(),
                    })
                    .collect();
                ModelRc::from(Rc::new(VecModel::from(spans)))
            })
            .clone()
    }
}

pub fn connect(ui: &crate::AppWindow) {
    let highlighter = RefCell::new(Highlighter::default());
    ui.on_match_spans(move |raw, name, parent, path_column| {
        highlighter
            .borrow_mut()
            .spans(&raw, name, parent, path_column)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn marked(raw: &str, name: &str, parent: &str, path: bool) -> Vec<String> {
        let query = Query::parse(raw).unwrap();
        let cell = if path { parent } else { name };
        cell_ranges(&query, name, parent, path)
            .into_iter()
            .map(|range| cell[range].to_string())
            .collect()
    }
    fn name(raw: &str, name: &str) -> Vec<String> {
        marked(raw, name, "/home/me/report", false)
    }

    fn starts(raw: &str, name: &str) -> Vec<usize> {
        cell_ranges(&Query::parse(raw).unwrap(), name, "", false)
            .into_iter()
            .map(|range| range.start)
            .collect()
    }

    #[test]
    fn terms_highlight_every_occurrence_in_the_name_only() {
        assert_eq!(name("report", "Report-myreport.pdf"), ["Report", "report"]);
        assert_eq!(name("case: Report", "Report-report"), ["Report"]);
        assert_eq!(name("ann rep", "annual report"), ["ann", "rep"]);
        assert_eq!(name("pdf|doc", "a.doc.pdf"), ["doc", "pdf"]);
        assert!(marked("report", "report", "/home/report", true).is_empty());
        assert!(name("", "report").is_empty());
    }

    #[test]
    fn overlapping_and_touching_matches_merge() {
        assert_eq!(name("repo port", "report"), ["report"]);
        assert_eq!(name("ab cd", "abcd"), ["abcd"]);
        assert_eq!(name("a", &"a-".repeat(60)).len(), MAX_SPANS);
    }

    #[test]
    fn filters_exclusions_and_regex_are_not_highlighted() {
        for raw in ["ext:pdf", "!draft", "file: size:>1kb", "regex: ^rep"] {
            assert!(name(raw, "report.pdf").is_empty(), "{raw}");
        }
        assert_eq!(name("ext:pdf report !draft", "report.pdf"), ["report"]);
    }

    #[test]
    fn whole_words_skip_partial_matches() {
        assert_eq!(name("ww: report", "report myreport"), ["report"]);
        assert_eq!(starts("ww: report", "myreport report"), [9]);
        assert_eq!(name("ww: rep*", "prep report"), ["rep"]);
    }

    #[test]
    fn wildcards_highlight_their_literal_characters() {
        assert_eq!(name("*.rs", "main.rs"), [".rs"]);
        assert_eq!(name("r?p*t", "my-report"), ["r", "p", "t"]);
        assert_eq!(name("wholefilename: re*rt", "re-xrt-rt"), ["re", "rt"]);
        assert_eq!(starts("wholefilename: re*rt", "re-rt-rt"), [0, 6]);
        assert!(name("wholefilename: re*x", "re-rt").is_empty());
        assert!(name("wholefilename: a?", "ab-c").is_empty());
    }

    #[test]
    fn fuzzy_terms_highlight_the_characters_they_share() {
        assert_eq!(name("fuzzy: report", "My-Report.pdf"), ["Report"]);
        // One wrong, one missing, one extra and two swapped characters.
        assert_eq!(name("fuzzy: repprt", "report.pdf"), ["rep", "rt"]);
        assert_eq!(name("fuzzy: reprt", "report.pdf"), ["rep", "rt"]);
        assert_eq!(name("fuzzy: repoort", "report.pdf"), ["report"]);
        assert_eq!(name("fuzzy: reoprt", "report.pdf"), ["report"]);
        assert_eq!(name("fuzzy: mtchr", "matcher.rs"), ["m", "tch", "r"]);
        assert!(name("fuzzy: report", "invoice").is_empty());
        assert!(name("fuzzy: zq", "report").is_empty());
        assert_eq!(name("ww: fuzzy: reprt", "xreport report"), ["rep", "rt"]);
    }

    #[test]
    fn path_matching_splits_highlights_between_the_columns() {
        let parent = "/home/me/src";
        assert_eq!(marked("path:src", "src.rs", parent, true), ["src"]);
        assert_eq!(marked("path:src", "src.rs", parent, false), ["src"]);
        // A match across the separator covers the end of one cell and the
        // start of the other.
        assert_eq!(marked("path:src/ma", "main.rs", parent, true), ["src"]);
        assert_eq!(marked("path:src/ma", "main.rs", parent, false), ["ma"]);
        // Plain terms also search the path while path matching is on.
        assert_eq!(marked("path: home", "main.rs", parent, true), ["home"]);
        // nopath: keeps the restriction but matches terms on names only.
        assert_eq!(
            marked("path:src nopath: me", "me.rs", parent, true),
            ["src"]
        );
        assert_eq!(
            marked("path:src nopath: me", "me.rs", parent, false),
            ["me"]
        );
        assert_eq!(marked("path:etc", "fstab", "/etc", true), ["etc"]);
        assert!(marked("path:x", "x", "", true).is_empty());
    }

    #[test]
    fn unicode_case_folding_keeps_byte_offsets_valid() {
        // "İ" lowercases to two characters and three bytes.
        assert_eq!(name("report", "İİ-REPORT.pdf"), ["REPORT"]);
        assert_eq!(name("été", "L'ÉTÉ 日本"), ["ÉTÉ"]);
        assert_eq!(name("日", "L'ÉTÉ 日本"), ["日"]);
    }

    #[test]
    fn highlights_survive_incomplete_queries_and_reuse_cached_cells() {
        let mut highlighter = Highlighter::default();
        let mut spans = |raw: &str| highlighter.spans(raw, "report.pdf".into(), "/x".into(), false);
        let first = spans("report");
        assert_eq!(first.row_count(), 1);
        assert_eq!(first, spans("report"), "scrolling recomputed a cell");
        assert_eq!(first, spans("report \"un"), "open quote dropped highlights");
        let changed = spans("pdf");
        assert_eq!(changed.row_data(0).unwrap().through, "report.pdf");
        assert_eq!(changed.row_data(0).unwrap().text, "pdf");
        assert_eq!(spans("").row_count(), 0);
    }
}
