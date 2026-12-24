//! Which parts of a result's Name and Path cells matched the query.
//!
//! Spans are computed only for the rows on screen, from the query the search
//! field holds, so highlighting costs nothing per result however many there are.
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use toge_core::filters::FilterFile;
use toge_core::highlight::Highlighter;
use toge_core::query::Query;

/// Spans drawn per cell; a one-letter query can match a long path many times.
const MAX_SPANS: usize = 24;
/// Cells whose spans are remembered, comfortably more than fit on a screen.
const CACHE_LIMIT: usize = 1024;

/// Matched byte ranges within the Path cell (`path_column`) or the Name cell.
fn cell_ranges(
    highlighter: &Highlighter,
    name: &str,
    parent: &str,
    path_column: bool,
) -> Vec<Range<usize>> {
    // Path matches may run across the separator, so search the whole path and
    // keep the part that falls inside this cell.
    let path = format!("{parent}/{name}");
    let cell = if path_column {
        0..parent.len()
    } else {
        parent.len() + 1..path.len()
    };
    highlighter
        .spans(&path, true)
        .into_iter()
        .map(|(start, end)| start.max(cell.start)..end.min(cell.end))
        .filter(|range| range.start < range.end)
        .map(|range| range.start - cell.start..range.end - cell.start)
        .take(MAX_SPANS)
        .collect()
}

type Spans = ModelRc<crate::MatchSpan>;

/// Spans for the cells on screen, kept until the query changes so that
/// scrolling only computes rows that come into view.
struct CellCache {
    raw: String,
    /// The filters its macros were read with.
    filters: Arc<FilterFile>,
    highlighter: Highlighter,
    cells: HashMap<(SharedString, SharedString, bool), Spans>,
}

impl Default for CellCache {
    fn default() -> Self {
        Self {
            raw: String::new(),
            filters: Arc::default(),
            highlighter: Highlighter::new(&Query::default()),
            cells: HashMap::new(),
        }
    }
}

impl CellCache {
    fn spans(&mut self, raw: &str, name: SharedString, parent: SharedString, path: bool) -> Spans {
        let filters = crate::filters::current();
        if self.raw != raw || !Arc::ptr_eq(&self.filters, &filters) {
            self.raw = raw.to_string();
            // Keep the last valid query's highlights while a quote is still open.
            if let Ok(query) = toge_core::filters::parse(raw, &filters.filters) {
                self.highlighter = Highlighter::new(&query);
                self.cells.clear();
            }
            self.filters = filters;
        }
        if self.cells.len() >= CACHE_LIMIT {
            self.cells.clear();
        }
        let highlighter = &self.highlighter;
        self.cells
            .entry((name, parent, path))
            .or_insert_with_key(|(name, parent, path)| {
                let cell = if *path { parent } else { name };
                let spans: Vec<_> = cell_ranges(highlighter, name, parent, *path)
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
    let cache = RefCell::new(CellCache::default());
    ui.on_match_spans(move |raw, name, parent, path_column| {
        cache.borrow_mut().spans(&raw, name, parent, path_column)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn marked(raw: &str, name: &str, parent: &str, path: bool) -> Vec<String> {
        let highlighter = Highlighter::new(&Query::parse(raw).unwrap());
        let cell = if path { parent } else { name };
        cell_ranges(&highlighter, name, parent, path)
            .into_iter()
            .map(|range| cell[range].to_string())
            .collect()
    }
    fn name(raw: &str, name: &str) -> Vec<String> {
        marked(raw, name, "/home/me/report", false)
    }

    fn starts(raw: &str, name: &str) -> Vec<usize> {
        cell_ranges(
            &Highlighter::new(&Query::parse(raw).unwrap()),
            name,
            "",
            false,
        )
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
    fn filters_and_exclusions_are_not_highlighted() {
        for raw in ["ext:pdf", "!draft", "file: size:>1kb", "content:report"] {
            assert!(name(raw, "report.pdf").is_empty(), "{raw}");
        }
        assert_eq!(name("ext:pdf report !draft", "report.pdf"), ["report"]);
    }

    #[test]
    fn regex_matches_are_highlighted_in_the_column_they_fall_in() {
        assert_eq!(name("regex: ^rep", "Report-rep.pdf"), ["Rep"]);
        assert_eq!(name(r"regex:\d+", "a12-b345.txt"), ["12", "345"]);
        assert_eq!(name("regex: (jpg|png)$", "png-a.png"), ["png"]);
        assert_eq!(name("case: regex:[A-Z]+", "ABcDE"), ["AB", "DE"]);
        assert!(marked("regex: src", "src.rs", "/home/src", true).is_empty());
        // With path matching, one match can cover both columns.
        let parent = "/home/src";
        assert_eq!(
            marked("path: regex:src/m", "main.rs", parent, true),
            ["src"]
        );
        assert_eq!(marked("path: regex:src/m", "main.rs", parent, false), ["m"]);
        // An incomplete pattern does not parse, so nothing changes on screen.
        assert!(Query::parse("regex: (").is_err());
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
        let mut cache = CellCache::default();
        let mut spans = |raw: &str| cache.spans(raw, "report.pdf".into(), "/x".into(), false);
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
