use super::*;
use crate::query::{Query, TextTerm};

#[test]
fn test_render_ansi_wraps_marked_terms() {
    let rendered = render_ansi("*foo*.txt", 2); // green
    assert!(rendered.contains("\x1b[32mfoo\x1b[0m"));
    assert!(!rendered.contains('*'));
}

#[test]
fn test_render_ansi_escapes_literal_asterisks() {
    let rendered = render_ansi("**foo**.txt", 2);
    assert!(rendered.contains("*foo*"));
    assert!(!rendered.contains("\x1b[32m*foo*\x1b[0m"));
}

#[test]
fn test_strip_ansi_removes_codes() {
    let raw = "\x1b[32mfoo\x1b[0m".to_string();
    assert_eq!(strip_ansi(&raw), "foo");
}

/// The marked parts of a name.
fn name<'a>(raw: &str, text: &'a str) -> Vec<&'a str> {
    marked(raw, text, false)
}

fn marked<'a>(raw: &str, text: &'a str, is_path: bool) -> Vec<&'a str> {
    match_spans(text, &Query::parse(raw).unwrap(), is_path)
        .into_iter()
        .map(|(start, end)| &text[start..end])
        .collect()
}

#[test]
fn plain_terms_mark_every_occurrence_and_merge() {
    assert_eq!(name("report", "Report-myreport.pdf"), ["Report", "report"]);
    assert_eq!(name("case: Report", "Report-report"), ["Report"]);
    assert_eq!(name("ann rep", "annual report"), ["ann", "rep"]);
    assert_eq!(name("pdf|doc", "a.doc.pdf"), ["doc", "pdf"]);
    assert_eq!(name("repo port", "report"), ["report"]);
    assert_eq!(name("ab cd", "abcd"), ["abcd"]);
    assert_eq!(name("ext:pdf report !draft", "report.pdf"), ["report"]);
    for raw in ["", "ext:pdf", "!draft", "size:>1kb", "content:report"] {
        assert!(name(raw, "report.pdf").is_empty(), "{raw}");
    }
    assert!(name("report", "").is_empty());
}

#[test]
fn whole_words_skip_partial_matches() {
    let query = Query::parse("ww: report").unwrap();
    assert_eq!(match_spans("myreport report", &query, false), [(9, 15)]);
    assert_eq!(name("ww: rep*", "prep report"), ["rep"]);
    assert_eq!(name("ww: regex: rep.*", "prep report"), ["report"]);
}

#[test]
fn wildcards_mark_literals_where_the_matcher_finds_them() {
    assert_eq!(name("*.rs", "main.rs"), [".rs"]);
    assert_eq!(name("r?p*t", "my-report"), ["r", "p", "t"]);
    assert_eq!(name("wholefilename: re*rt", "re-xrt-rt"), ["re", "rt"]);
    assert!(name("wholefilename: re*x", "re-rt").is_empty());
    assert!(name("wholefilename: a?", "ab-c").is_empty());
    // A pattern reaches the end of the name, so only the last suffix counts.
    let query = Query::parse("*.rs").unwrap();
    assert_eq!(match_spans("a.rs.rs", &query, false), [(4, 7)]);
    assert!(name("a*b", "a-b.txt").is_empty());
}

#[test]
fn fuzzy_terms_mark_the_characters_they_share() {
    assert_eq!(name("fuzzy: report", "My-Report.pdf"), ["Report"]);
    assert_eq!(name("fuzzy: repprt", "report.pdf"), ["rep", "rt"]);
    assert_eq!(name("fuzzy: reoprt", "report.pdf"), ["report"]);
    assert_eq!(name("fuzzy: mtchr", "matcher.rs"), ["m", "tch", "r"]);
    assert_eq!(name("ww: fuzzy: reprt", "xreport report"), ["rep", "rt"]);
    assert!(name("fuzzy: report", "invoice").is_empty());
}

#[test]
fn regexes_mark_what_they_match() {
    assert_eq!(name("regex:^rep", "Report-rep.pdf"), ["Rep"]);
    assert_eq!(name(r"regex:\d+", "a12-b345.txt"), ["12", "345"]);
    assert_eq!(name("regex:(jpg|png)$", "png-a.png"), ["png"]);
    assert_eq!(name("case: regex:[A-Z]+", "ABcDE"), ["AB", "DE"]);
    assert_eq!(name("regex:o+ ext:pdf", "Foo.pdf"), ["oo"]);
    // Empty matches mark nothing.
    assert!(name("regex:x*", "report").is_empty());
    assert!(name("regex: !^foo", "report").is_empty());
    let broken = Query {
        terms: vec![TextTerm::Regex("(".into())],
        ..Query::default()
    };
    assert!(match_spans("(", &broken, false).is_empty());
}

#[test]
fn paths_are_marked_where_the_query_looks() {
    let path = "/home/src/src.rs";
    let spans = |raw: &str| match_spans(path, &Query::parse(raw).unwrap(), true);
    assert_eq!(spans("src"), [(10, 13)]);
    assert_eq!(spans("regex:^s"), [(10, 11)]);
    assert_eq!(spans("path: src"), [(6, 9), (10, 13)]);
    assert_eq!(spans("path: regex:^/home"), [(0, 5)]);
    // A filter may match across the separator.
    assert_eq!(spans("path:src/s"), [(6, 11)]);
    assert_eq!(spans("path:home nopath: rs"), [(1, 5), (14, 16)]);
    assert!(match_spans("/", &Query::parse("a").unwrap(), true).is_empty());
}

#[test]
fn unicode_case_folding_keeps_spans_on_character_boundaries() {
    // "İ" lowercases to two characters and three bytes.
    assert_eq!(name("report", "İİ-REPORT.pdf"), ["REPORT"]);
    assert_eq!(name("été", "L'ÉTÉ 日本"), ["ÉTÉ"]);
    assert_eq!(name("ΟΣ", "ΟΣ-1.txt"), ["ΟΣ"]);
    for raw in [
        "i",
        "regex:i",
        "fuzzy:i",
        "\u{307}",
        "regex:\u{307}",
        "*i?.txt",
    ] {
        assert!(name(raw, "日İ.txt")[0].starts_with('İ'), "{raw}");
    }
    assert_eq!(name("case: İ", "İi"), ["İ"]);

    let texts = ["İ", "aİb", "İİ İ/ẞß-ǅ", "Å\u{30a}ΣΑΣ", "🦀İ.İ", ""];
    let queries = [
        "i",
        "İ",
        "ww: i",
        "?",
        "*?*",
        "İ*",
        "ww: *",
        "regex:.",
        "regex:.*",
        r"regex:\W",
        "ww: regex:.*",
        "fuzzy:iiab",
        "fuzzy:i\u{307}b",
        "ww: fuzzy:abcd",
        "path:İ i",
        "ss|ß",
    ];
    for text in texts {
        for raw in queries {
            for case in ["", "case: "] {
                let query = Query::parse(&format!("{case}{raw}")).unwrap();
                for is_path in [false, true] {
                    let spans = match_spans(text, &query, is_path);
                    let mut last = None;
                    for &(start, end) in &spans {
                        assert!(
                            last.is_none_or(|last| last < start) && start < end,
                            "{raw} {text}"
                        );
                        assert!(text.get(start..end).is_some(), "{raw} {text}");
                        last = Some(end);
                    }
                }
            }
        }
    }
}
