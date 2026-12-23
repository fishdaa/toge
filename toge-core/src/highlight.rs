//! Result highlighting: which parts of a result matched, and how to mark them.

use crate::matcher::fuzzy::{max_edits, max_spread};
use crate::matcher::{is_word_char, term_regex};
use crate::query::{MAX_FUZZY_TERM_LEN, Query, TextTerm};
use regex::Regex;
use std::ops::Range;

/// The byte ranges of `text` that `query` matched: sorted, non-empty, neither
/// overlapping nor touching, and always on character boundaries.
///
/// `text` is a file name, or a full path when `is_path`. In a path, terms are
/// looked for where the query matched them: in the last component, or anywhere
/// under `path:`; the text of a `path:` filter is marked as well. To highlight
/// a path shown in several columns, pass the whole path and split the ranges.
///
/// Substrings are marked at every occurrence, wildcards at the characters they
/// name literally, `fuzzy:` terms at the characters they share with the text and
/// regular expressions at every match. Excluded terms and other filters mark
/// nothing. This prepares the query each time; use a [`Highlighter`] for many
/// texts.
pub fn match_spans(text: &str, query: &Query, is_path: bool) -> Vec<(usize, usize)> {
    Highlighter::new(query).spans(text, is_path)
}

/// A query prepared for highlighting many results. See [`match_spans`].
#[allow(
    clippy::struct_excessive_bools,
    reason = "each field mirrors a distinct query modifier, as in `Query`"
)]
pub struct Highlighter {
    terms: Vec<Term>,
    path_filter: Option<String>,
    match_case: bool,
    match_whole_word: bool,
    match_path: bool,
    whole_filename: bool,
}

/// A term to highlight, lowercased unless the query matches case.
enum Term {
    Substring(String),
    /// Pattern split at each `*`; `None` stands for `?`.
    Wildcard(Vec<Vec<Option<char>>>),
    Regex(Regex),
    Fuzzy(Vec<char>),
}

impl Highlighter {
    pub fn new(query: &Query) -> Self {
        let mut terms = Vec::new();
        for term in &query.terms {
            prepare_term(term, query.match_case, &mut terms);
        }
        Self {
            terms,
            path_filter: (query.path_filter.as_ref()).map(|text| cased(text, query.match_case)),
            match_case: query.match_case,
            match_whole_word: query.match_whole_word,
            match_path: query.match_path,
            whole_filename: query.whole_filename,
        }
    }

    /// See [`match_spans`].
    pub fn spans(&self, text: &str, is_path: bool) -> Vec<(usize, usize)> {
        let name_start = if is_path && !self.match_path {
            text.rfind('/').map_or(0, |slash| slash + 1)
        } else {
            0
        };
        let mut spans = Vec::new();
        if !self.terms.is_empty() {
            let folded = Folded::new(&text[name_start..], self.match_case);
            let mut marks = Vec::new();
            for term in &self.terms {
                self.mark(term, &folded, &mut marks);
            }
            folded.push_sources(&marks, name_start, &mut spans);
        }
        if let Some(filter) = self.path_filter.as_deref().filter(|_| is_path) {
            let folded = Folded::new(text, self.match_case);
            let mut marks = Vec::new();
            mark_substring(&folded, filter, false, &mut marks);
            folded.push_sources(&marks, 0, &mut spans);
        }
        merge(spans)
    }

    fn mark(&self, term: &Term, text: &Folded, marks: &mut Vec<Range<usize>>) {
        let whole = 0..text.chars.len();
        match term {
            Term::Substring(needle) => {
                mark_substring(text, needle, self.match_whole_word, marks);
            }
            Term::Wildcard(chunks) => {
                if self.whole_filename {
                    mark_wildcard(text, chunks, &whole, true, marks);
                } else if self.match_whole_word {
                    for word in text.words() {
                        mark_wildcard(text, chunks, &word, true, marks);
                    }
                } else {
                    mark_wildcard(text, chunks, &whole, false, marks);
                }
            }
            Term::Regex(regex) => {
                if self.match_whole_word {
                    marks.extend(text.words().into_iter().filter(|word| {
                        let word = text.slice(word);
                        regex
                            .find_iter(word)
                            .any(|found| found.range() == (0..word.len()))
                    }));
                } else {
                    let found = regex.find_iter(&text.text);
                    marks.extend(found.map(|found| text.char_range(&found.range())));
                }
            }
            Term::Fuzzy(needle) => {
                let before = marks.len();
                let exact: String = needle.iter().collect();
                mark_substring(text, &exact, self.match_whole_word, marks);
                if marks.len() > before {
                    return;
                }
                if self.match_whole_word {
                    for word in text.words() {
                        mark_near(text, needle, &word, true, marks);
                    }
                } else if !mark_near(text, needle, &whole, false, marks) {
                    mark_spread(text, needle, marks);
                }
            }
        }
    }
}

fn cased(text: &str, match_case: bool) -> String {
    if match_case {
        text.to_string()
    } else {
        text.to_lowercase()
    }
}

fn prepare_term(term: &TextTerm, match_case: bool, out: &mut Vec<Term>) {
    match term {
        TextTerm::Substring(text) => out.push(Term::Substring(cased(text, match_case))),
        TextTerm::Wildcard(pattern) => {
            let pattern = cased(pattern, match_case);
            out.push(if pattern.contains(['*', '?']) {
                let chunk = |chunk: &str| chunk.chars().map(|c| (c != '?').then_some(c)).collect();
                Term::Wildcard(pattern.split('*').map(chunk).collect())
            } else {
                Term::Substring(pattern)
            });
        }
        // A pattern that does not compile matches nothing.
        TextTerm::Regex(pattern) => out.extend(term_regex(pattern, match_case).map(Term::Regex)),
        TextTerm::Fuzzy(text) => out.push(Term::Fuzzy(
            (cased(text, match_case).chars())
                .take(MAX_FUZZY_TERM_LEN)
                .collect(),
        )),
        TextTerm::Or(terms) => {
            for term in terms {
                prepare_term(term, match_case, out);
            }
        }
        // An excluded term is absent by definition.
        TextTerm::Not(_) => {}
    }
}

/// A text as the matcher compares it. Lowercasing can change a character's
/// length and even turn it into several ("İ"), so each character remembers the
/// bytes it came from. Marks are ranges of character positions.
struct Folded {
    text: String,
    chars: Vec<FoldedChar>,
}

struct FoldedChar {
    ch: char,
    /// Where it starts in [`Folded::text`].
    at: usize,
    /// The original character's bytes.
    source: Range<usize>,
}

impl Folded {
    fn new(original: &str, match_case: bool) -> Self {
        // Lowercased as a whole, like the matcher does: a final sigma lowercases
        // differently, though never to another number of characters.
        let text = cased(original, match_case);
        let sources = original.char_indices().flat_map(|(start, ch)| {
            let count = if match_case {
                1
            } else {
                ch.to_lowercase().count()
            };
            std::iter::repeat_n(start..start + ch.len_utf8(), count)
        });
        let chars = text
            .char_indices()
            .zip(sources)
            .map(|((at, ch), source)| FoldedChar { ch, at, source })
            .collect();
        Self { text, chars }
    }

    /// The character positions covering `bytes` of the folded text.
    fn char_range(&self, bytes: &Range<usize>) -> Range<usize> {
        let position = |byte| self.chars.partition_point(|c| c.at < byte);
        position(bytes.start)..position(bytes.end)
    }

    /// The folded text of a range of characters.
    fn slice(&self, range: &Range<usize>) -> &str {
        let byte = |position: usize| self.chars.get(position).map_or(self.text.len(), |c| c.at);
        &self.text[byte(range.start)..byte(range.end)]
    }

    /// The maximal runs of word characters.
    fn words(&self) -> Vec<Range<usize>> {
        let mut at = 0;
        self.chars
            .chunk_by(|a, b| is_word_char(a.ch) == is_word_char(b.ch))
            .filter_map(|run| {
                let start = at;
                at += run.len();
                is_word_char(run[0].ch).then_some(start..at)
            })
            .collect()
    }

    /// Add the original byte ranges of `marks`, moved by `offset`.
    fn push_sources(&self, marks: &[Range<usize>], offset: usize, out: &mut Vec<(usize, usize)>) {
        out.extend(marks.iter().filter(|mark| !mark.is_empty()).map(|mark| {
            (
                offset + self.chars[mark.start].source.start,
                offset + self.chars[mark.end - 1].source.end,
            )
        }));
    }
}

/// Sort `spans` and join those that overlap or touch.
fn merge(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.sort_unstable();
    spans.dedup_by(|next, last| {
        let joined = next.0 <= last.1;
        if joined {
            last.1 = last.1.max(next.1);
        }
        joined
    });
    spans
}

fn mark_substring(text: &Folded, needle: &str, whole_word: bool, marks: &mut Vec<Range<usize>>) {
    if needle.is_empty() {
        return;
    }
    if whole_word {
        let words = text.words().into_iter();
        marks.extend(words.filter(|word| text.slice(word) == needle));
    } else {
        let found = text.text.match_indices(needle);
        marks.extend(found.map(|(at, found)| text.char_range(&(at..at + found.len()))));
    }
}

/// Match a wildcard pattern within `bounds` and mark the characters it names
/// literally. As in the matcher, a pattern always reaches the end of `bounds`;
/// `from_start` requires it to begin at their start as well.
fn mark_wildcard(
    text: &Folded,
    chunks: &[Vec<Option<char>>],
    bounds: &Range<usize>,
    from_start: bool,
    marks: &mut Vec<Range<usize>>,
) {
    let text = &text.chars[..bounds.end];
    let fits = |chunk: &[Option<char>], at: usize| {
        text.get(at..at + chunk.len()).is_some_and(|window| {
            (window.iter().zip(chunk)).all(|(c, expected)| expected.is_none_or(|ch| ch == c.ch))
        })
    };
    let mut at = bounds.start;
    let mut placed = Vec::with_capacity(chunks.len());
    for (index, chunk) in chunks.iter().enumerate() {
        let pinned = from_start && index == 0;
        let position = if index + 1 == chunks.len() {
            (text.len().checked_sub(chunk.len()))
                .filter(|&start| if pinned { start == at } else { start >= at })
                .filter(|&start| fits(chunk, start))
        } else if pinned {
            fits(chunk, at).then_some(at)
        } else {
            (at..=text.len()).find(|&start| fits(chunk, start))
        };
        let Some(position) = position else { return };
        placed.push((position, chunk));
        at = position + chunk.len();
    }
    for (position, chunk) in placed {
        let literal = chunk.iter().enumerate().filter(|(_, c)| c.is_some());
        marks.extend(literal.map(|(offset, _)| position + offset..position + offset + 1));
    }
}

/// Align `needle` with the closest part of `bounds` (all of it when `anchored`)
/// and mark the characters they share. Returns whether it is close enough.
fn mark_near(
    text: &Folded,
    needle: &[char],
    bounds: &Range<usize>,
    anchored: bool,
    marks: &mut Vec<Range<usize>>,
) -> bool {
    let window = &text.chars[bounds.clone()];
    // costs[i][j]: edits between the first i needle characters and text ending at j.
    let mut costs = vec![vec![0; window.len() + 1]; needle.len() + 1];
    if anchored {
        costs[0] = (0..=window.len()).collect();
    }
    let swapped = |i: usize, j: usize| {
        i > 1 && j > 1 && needle[i - 1] == window[j - 2].ch && needle[i - 2] == window[j - 1].ch
    };
    for i in 1..=needle.len() {
        costs[i][0] = i;
        for j in 1..=window.len() {
            let mut cost = (costs[i - 1][j - 1] + usize::from(needle[i - 1] != window[j - 1].ch))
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
        let same = needle[i - 1] == window[j - 1].ch;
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
fn mark_spread(text: &Folded, needle: &[char], marks: &mut Vec<Range<usize>>) {
    let limit = max_spread(needle.len());
    if limit == 0 {
        return;
    }
    let text = &text.chars;
    for start in 0..text.len() {
        let end = text.len().min(start + limit);
        let mut at = start;
        let found: Option<Vec<_>> = needle
            .iter()
            .map(|&expected| {
                at += text[at..end].iter().position(|c| c.ch == expected)? + 1;
                Some(at - 1..at)
            })
            .collect();
        if let Some(found) = found {
            marks.extend(found);
            return;
        }
    }
}

/// Render a highlighted string by converting `*term*` markers to ANSI escapes.
pub fn render_ansi(input: &str, color: u8) -> String {
    let mut out = String::with_capacity(input.len() + 20);
    let mut chars = input.chars().peekable();
    let open = format!("\x1b[3{}m", color % 8);
    let close = "\x1b[0m";

    while let Some(c) = chars.next() {
        if c == '*' {
            if chars.peek() == Some(&'*') {
                chars.next();
                out.push('*');
                continue;
            }
            let mut term = String::new();
            let mut closed = false;
            for hc in chars.by_ref() {
                if hc == '*' {
                    closed = true;
                    break;
                }
                term.push(hc);
            }
            if closed && !term.is_empty() {
                out.push_str(&open);
                out.push_str(&term);
                out.push_str(close);
            } else {
                out.push('*');
                out.push_str(&term);
            }
        } else {
            out.push(c);
        }
    }

    out
}

/// Convert an ANSI-rendered string back to plain text.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for nc in chars.by_ref() {
                if nc == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests;
