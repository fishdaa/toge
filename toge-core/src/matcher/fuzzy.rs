//! Typo-tolerant matching for `fuzzy:` terms.

use super::word_spans;
use crate::query::MAX_FUZZY_TERM_LEN;

// A term's characters are tracked as the bits of one `u64`.
const _: () = assert!(MAX_FUZZY_TERM_LEN <= 64);

/// A `fuzzy:` term prepared for scanning many names. A name matches when it
///
/// - contains the term with at most `max_edits` typos (a missing, extra or wrong
///   character, or two neighbours swapped), or
/// - contains the term's characters in order and close together, so
///   abbreviations such as `mtchr` find `matcher`.
///
/// Terms of one or two characters must occur as they are: anything looser would
/// match nearly every name.
pub(super) struct FuzzyNeedle {
    chars: Box<[char]>,
    /// For each ASCII character, the needle positions holding it.
    ascii_positions: Box<[u64; 128]>,
    max_edits: usize,
    /// Longest stretch of text the characters may be spread over, or 0 to
    /// not accept a spread-out match.
    max_spread: usize,
}

/// The bit standing for `c` in a character set. Characters may share a bit, so
/// sets can claim a character that is absent but never miss one.
fn char_bit(c: char) -> u128 {
    1 << (u32::from(c) & 127)
}

/// Typos allowed in a term of `len` characters.
pub(crate) fn max_edits(len: usize) -> usize {
    match len {
        0..=3 => 0,
        4..=7 => 1,
        _ => 2,
    }
}

/// Longest stretch of text the characters of a term of `len` may be spread
/// over, or 0 when they must not be.
pub(crate) fn max_spread(len: usize) -> usize {
    if len < 3 { 0 } else { len * 2 + 2 }
}

impl FuzzyNeedle {
    /// `needle` must already be lowercase when matching ignores case.
    pub(super) fn new(needle: &str) -> Self {
        // Parsing rejects longer terms; queries built by hand are cut short.
        let chars: Box<[char]> = needle.chars().take(MAX_FUZZY_TERM_LEN).collect();
        let len = chars.len();
        let mut ascii_positions = Box::new([0; 128]);
        for (i, &c) in chars.iter().enumerate().filter(|(_, c)| c.is_ascii()) {
            ascii_positions[c as usize] |= 1 << i;
        }
        Self {
            ascii_positions,
            max_edits: max_edits(len),
            max_spread: max_spread(len),
            chars,
        }
    }

    /// Whether `text` matches, ignoring case when `fold`. With `whole_word`, some
    /// whole word must equal the term up to the allowed typos.
    pub(super) fn matches(&self, text: &str, fold: bool, whole_word: bool) -> bool {
        if fold && !text.is_ascii() {
            return self.matches(&text.to_lowercase(), false, whole_word);
        }
        let chars = |text| folded_chars(text, fold);
        // Each needle character missing from the text costs an edit, which rules
        // out most names without filling the table.
        let present = chars(text).fold(0, |set, c| set | char_bit(c));
        let missing = self
            .chars
            .iter()
            .filter(|&&c| present & char_bit(c) == 0)
            .count();
        if missing > self.max_edits {
            return false;
        }
        if whole_word {
            word_spans(text).any(|word| self.is_near(chars(word)))
        } else {
            self.is_near_part_of(chars(text))
        }
    }

    /// The needle positions holding `c`, as bits.
    fn positions(&self, c: char) -> u64 {
        if let Some(&positions) = self.ascii_positions.get(c as usize) {
            return positions;
        }
        (self.chars.iter().enumerate())
            .filter(|&(_, &expected)| expected == c)
            .fold(0, |positions, (i, _)| positions | 1 << i)
    }

    /// Whether the needle and all of `text` are within the allowed typos.
    fn is_near(&self, text: impl Iterator<Item = char>) -> bool {
        let mut row = EditRow::new(self.chars.len());
        for c in text {
            row.push(self.positions(c), true);
        }
        row.distance <= self.max_edits
    }

    /// Whether some part of `text` is within the allowed typos of the needle, or
    /// holds its characters in order within `max_spread`.
    fn is_near_part_of(&self, text: impl Iterator<Item = char>) -> bool {
        let Some(last) = self.chars.len().checked_sub(1) else {
            return true;
        };
        let mut row = EditRow::new(self.chars.len());
        // Where the latest in-order occurrence of each needle prefix starts.
        let mut starts = [None::<usize>; MAX_FUZZY_TERM_LEN];
        for (at, c) in text.enumerate() {
            let positions = self.positions(c);
            row.push(positions, false);
            if row.distance <= self.max_edits {
                return true;
            }
            if self.max_spread == 0 {
                continue;
            }
            // Longest prefix first: each must extend one that ended before `at`.
            let mut left = positions;
            while left != 0 {
                let i = left.ilog2() as usize;
                left ^= 1 << i;
                starts[i] = if i == 0 { Some(at) } else { starts[i - 1] };
            }
            if positions >> last != 0
                && starts[last].is_some_and(|start| at - start < self.max_spread)
            {
                return true;
            }
        }
        false
    }
}

fn folded_chars(text: &str, fold: bool) -> impl Iterator<Item = char> {
    text.chars()
        .map(move |c| if fold { c.to_ascii_lowercase() } else { c })
}

/// Edit distances (optimal string alignment: swapping two neighbours is one edit)
/// between every needle prefix and the text pushed so far. Neighbouring
/// distances differ by at most one, so a row is kept as the bits of its
/// differences and advanced by a character in a few word operations; see Hyyrö,
/// "A Bit-Vector Algorithm for Computing Levenshtein and Damerau Edit Distances".
struct EditRow {
    /// Needle positions where the distance is one more, or one less, than at
    /// the position before.
    up: u64,
    down: u64,
    /// Positions whose distance equals its diagonal neighbour in the last row.
    diagonal: u64,
    /// The positions of the last character pushed.
    previous: u64,
    /// The bit of the last needle position.
    last: u64,
    /// The distance of the whole needle.
    distance: usize,
}

impl EditRow {
    fn new(needle_len: usize) -> Self {
        Self {
            up: u64::MAX,
            down: 0,
            diagonal: 0,
            previous: 0,
            last: needle_len.checked_sub(1).map_or(0, |last| 1 << last),
            distance: needle_len,
        }
    }

    /// Append a character found at `positions` of the needle. `from_start` counts
    /// the text before a match as typos; otherwise a match may start anywhere.
    fn push(&mut self, positions: u64, from_start: bool) {
        let swapped = ((!self.diagonal & positions) << 1) & self.previous;
        self.diagonal = swapped
            | ((positions & self.up).wrapping_add(self.up) ^ self.up)
            | positions
            | self.down;
        // Positions whose distance grew, or shrank, compared with the last row.
        let grew = self.down | !(self.diagonal | self.up);
        let shrank = self.diagonal & self.up;
        if grew & self.last != 0 {
            self.distance += 1;
        } else if shrank & self.last != 0 {
            self.distance -= 1;
        }
        let grew = grew << 1 | u64::from(from_start);
        self.up = shrank << 1 | !(self.diagonal | grew);
        self.down = grew & self.diagonal;
        self.previous = positions;
    }
}
