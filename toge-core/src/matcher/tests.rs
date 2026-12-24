use super::*;
use crate::index::Index;
use crate::query::{Query, RangeFilter, SearchMode, TextTerm};

#[test]
fn extension_filters_match_uppercase_names_in_every_search_mode() {
    let mut index = Index::new();
    index.insert("/fixture/report.PDF", false);
    index.insert("/fixture/other.Pdf", false);
    index.insert("/fixture/normal.pdf", false);
    index.insert("/fixture/folder.pdf", true);
    for raw in ["ext:pdf", "ext:PDF", "doc:", "case: ext:pdf"] {
        let query = Query::parse(raw).unwrap();
        assert_eq!(match_query(&index, &query), vec![0, 1, 2], "{raw}");
        assert_eq!(
            iter_query(&index, &query).collect::<Vec<_>>(),
            vec![0, 1, 2],
            "incremental {raw}"
        );
    }
    index.remove("/fixture/other.Pdf");
    index.remove("/fixture/report.PDF");
    let query = Query::parse("doc:").unwrap();
    assert_eq!(match_query(&index, &query).len(), 1);
    index.compact();
    assert_eq!(match_query(&index, &query).len(), 1);
}

#[test]
fn structural_filters_work_in_both_collected_and_incremental_searches() {
    let mut index = Index::new();
    for (path, dir) in [
        ("/root/Report.pdf", false),
        ("/root/.hidden.pdf", false),
        ("/root/sub", true),
        ("/root/sub/deep.pdf", false),
        ("/root/.cache", true),
        ("/other/report.pdf", false),
    ] {
        index.insert(path, dir);
    }
    for (raw, expected) in [
        ("parent:/ROOT/ ext:pdf", vec![0, 1]),
        ("case: parent:/ROOT/", vec![]),
        ("parent:/root folder:", vec![2, 4]),
        ("depth:1 ext:pdf", vec![0, 1, 5]),
        ("depth:>1", vec![3]),
        ("attrib:H", vec![1, 4]),
        ("attrib:DH", vec![4]),
        ("regex:^report\\.pdf$", vec![0, 5]),
        ("case: regex:^report\\.pdf$", vec![5]),
    ] {
        let query = Query::parse(raw).unwrap();
        assert_eq!(match_query(&index, &query), expected, "{raw}");
        assert_eq!(
            iter_query(&index, &query).collect::<Vec<_>>(),
            expected,
            "incremental {raw}"
        );
    }
}

fn sample_index() -> Index {
    let mut idx = Index::new();
    idx.insert("/home/alice/docs/foo.txt", false);
    idx.insert("/home/alice/docs/bar.rs", false);
    idx.insert("/home/alice/docs/dir1", true);
    idx.insert("/home/bob/music/song.mp3", false);
    idx.insert("/home/bob/music/README", false);
    idx.records[0].size = 1024; // placeholder metadata for size filter test
    idx
}

fn substring_query(text: &str) -> Query {
    Query {
        raw: text.into(),
        mode: SearchMode::Substring,
        match_case: false,
        match_whole_word: false,
        match_path: false,
        require_file: false,
        require_folder: false,
        whole_filename: false,
        duplicate_names: false,
        duplicate_sizes: false,
        terms: vec![TextTerm::Substring(text.into())],
        ext: None,
        path_filter: None,
        parent_filter: None,
        under: Vec::new(),
        depth: None,
        size: None,
        date_modified: None,
        date_created: None,
        date_accessed: None,
        recent_change: None,
        run_count: None,
        attributes: None,
        content: Vec::new(),
        media: Vec::new(),
        offset: 0,
        max_results: usize::MAX,
        sort: crate::query::Sort::NameAsc,
    }
}

#[test]
fn test_substring_match_filename() {
    let idx = sample_index();
    let q = substring_query("foo");
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![0]);
}

#[test]
fn test_substring_case_insensitive() {
    let idx = sample_index();
    let mut q = substring_query("FOO");
    q.match_case = false;
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![0]);
}

#[test]
fn test_match_path_includes_parent_directories() {
    let idx = sample_index();
    let mut q = substring_query("docs");
    q.match_path = true;
    let mut ids = match_query(&idx, &q);
    ids.sort_unstable();
    assert_eq!(ids, vec![0, 1, 2]);
}

#[test]
fn test_wildcard_whole_filename() {
    let idx = sample_index();
    let mut q = substring_query("*.mp3");
    q.mode = SearchMode::Wildcard;
    q.whole_filename = true;
    q.terms = vec![TextTerm::Wildcard("*.mp3".into())];
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![3]);
}

#[test]
fn test_ext_filter() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.ext = Some(vec!["rs".into()]);
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![1]);
}

#[test]
fn test_file_modifier_skips_dirs() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.require_file = true;
    let mut ids = match_query(&idx, &q);
    ids.sort_unstable();
    // dir1 excluded.
    assert_eq!(ids, vec![0, 1, 3, 4]);
}

#[test]
fn test_folder_modifier_includes_only_dirs() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.require_folder = true;
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![2]);
}

#[test]
fn test_size_filter() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.size = Some(RangeFilter {
        min: Some(500),
        max: Some(1500),
    });
    let ids = match_query(&idx, &q);
    // foo.txt is 1024 bytes (placeholder metadata).
    assert_eq!(ids, vec![0]);
}

#[test]
fn test_not_term() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.terms = vec![TextTerm::Not(Box::new(TextTerm::Substring("foo".into())))];
    let mut ids = match_query(&idx, &q);
    ids.sort_unstable();
    assert_eq!(ids, vec![1, 2, 3, 4]);
}

#[test]
fn test_or_term_matches_either_side() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.terms = vec![TextTerm::Or(vec![
        TextTerm::Substring("foo".into()),
        TextTerm::Substring("bar".into()),
    ])];
    let mut ids = match_query(&idx, &q);
    ids.sort_unstable();
    assert_eq!(ids, vec![0, 1]);
}

#[test]
fn test_whole_word_substring_does_not_match_partial_word() {
    let idx = sample_index();
    let mut q = substring_query("read");
    q.match_whole_word = true;
    let ids = match_query(&idx, &q);
    assert!(ids.is_empty());

    q.terms = vec![TextTerm::Substring("README".into())];
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![4]);
}

#[test]
fn test_whole_word_regex_requires_full_word_match() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.mode = SearchMode::Regex;
    q.match_whole_word = true;
    q.terms = vec![TextTerm::Regex("read".into())];
    let ids = match_query(&idx, &q);
    assert!(ids.is_empty());

    q.terms = vec![TextTerm::Regex("readme".into())];
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![4]);
}

#[test]
fn test_matcher_case_insensitive_unicode_substring() {
    let mut idx = Index::new();
    idx.insert("/tmp/Äpfel.txt", false);
    let q = substring_query("äpf");
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![0]);
}

#[test]
fn test_matcher_whole_word_unicode_substring() {
    let mut idx = Index::new();
    idx.insert("/tmp/straße.rs", false);
    let mut q = substring_query("straße");
    q.match_whole_word = true;
    let ids = match_query(&idx, &q);
    assert_eq!(ids, vec![0]);
}

#[test]
fn test_match_path_filter_excludes_non_matching_paths() {
    let idx = sample_index();
    let mut q = substring_query("");
    q.path_filter = Some("videos".into());
    let ids = match_query(&idx, &q);
    assert!(ids.is_empty());
}

#[test]
fn test_all_terms_must_match_for_and_query() {
    let idx = sample_index();
    let q = Query {
        raw: "foo missing".into(),
        mode: SearchMode::Substring,
        match_case: false,
        match_whole_word: false,
        match_path: false,
        require_file: false,
        require_folder: false,
        whole_filename: false,
        duplicate_names: false,
        duplicate_sizes: false,
        terms: vec![
            TextTerm::Substring("foo".into()),
            TextTerm::Substring("missing".into()),
        ],
        ext: None,
        path_filter: None,
        parent_filter: None,
        under: Vec::new(),
        depth: None,
        size: None,
        date_modified: None,
        date_created: None,
        date_accessed: None,
        recent_change: None,
        run_count: None,
        attributes: None,
        content: Vec::new(),
        media: Vec::new(),
        offset: 0,
        max_results: usize::MAX,
        sort: crate::query::Sort::NameAsc,
    };
    let ids = match_query(&idx, &q);
    assert!(ids.is_empty());
}

#[test]
fn test_long_substring_uses_selective_trigram_candidates() {
    let mut idx = Index::new();
    for i in 0..2_000 {
        idx.insert(&format!("/tmp/document-{i:04}.txt"), false);
    }
    let first = idx.insert("/videos/movie-one.mkv", false).unwrap();
    let second = idx.insert("/videos/movie-two.MKV", false).unwrap();
    let query = substring_query(".mkv");

    let candidates = idx.search_substring(".mkv");
    assert_eq!(candidates, vec![first, second]);
    assert_eq!(match_query(&idx, &query), vec![first, second]);
}

#[test]
fn test_trigram_seed_preserves_case_sensitive_semantics() {
    let mut idx = Index::new();
    idx.insert("/videos/lower.mkv", false);
    let upper = idx.insert("/videos/upper.MKV", false).unwrap();
    let mut query = substring_query(".MKV");
    query.match_case = true;

    assert_eq!(match_query(&idx, &query), vec![upper]);
}

#[test]
fn lazy_matching_agrees_with_materialized_queries() {
    let idx = sample_index();
    for raw in [
        "",
        "foo",
        "FOO",
        "ext:txt",
        "ext:txt;rs",
        "folder:",
        "file:",
        "path:alice",
        "regex:^f",
        "*.txt",
        "!foo",
        "foo|bar",
        "size:>500",
        "case:README",
    ] {
        let query = Query::parse(raw).unwrap();
        assert_eq!(
            iter_query(&idx, &query).collect::<Vec<_>>(),
            match_query(&idx, &query),
            "{raw}"
        );
    }
    let query = Query::default();
    assert_eq!(iter_query(&idx, &query).take(2).collect::<Vec<_>>(), [0, 1]);
}

#[test]
fn candidate_seeds_match_a_full_index_order_scan() {
    let mut idx = sample_index();
    idx.insert("/home/bob/video/Movie.MKV", false);
    idx.insert("/home/bob/video/notes.mkv.txt", false);
    idx.insert("/home/bob/video/.mkv", true);
    // Watcher removals swap-move the last entry; seeds must stay sorted.
    idx.remove("/home/alice/docs/bar.rs");
    for raw in [
        ".mkv",
        "MKV",
        "ext:mkv",
        "ext:mkv .mk",
        "case:.MKV",
        "file:.mkv",
        "so",
        "zzz",
    ] {
        let query = Query::parse(raw).unwrap();
        let matcher = QueryMatcher::new(query.clone());
        let seeded: Vec<u32> = match candidate_ids(&idx, &query) {
            Some(ids) => {
                assert!(ids.windows(2).all(|w| w[0] < w[1]), "{raw}: unsorted seed");
                ids.into_iter()
                    .filter(|&id| matcher.matches(idx.entry(id)))
                    .collect()
            }
            None => iter_query(&idx, &query).collect(),
        };
        assert_eq!(
            seeded,
            iter_query(&idx, &query).collect::<Vec<_>>(),
            "{raw}"
        );
    }
    let mkv = Query::parse(".mkv").unwrap();
    assert!(candidate_ids(&idx, &mkv).unwrap().len() < idx.count());
    assert!(candidate_ids(&idx, &Query::parse("so").unwrap()).is_none());
}

#[test]
fn test_glob_match_patterns() {
    assert!(glob_match("song.mp3", "*.mp3"));
    assert!(!glob_match("song.mp3.bak", "*.mp3"));
    assert!(glob_match("abx", "*?x"));
    assert!(glob_match("aaab", "*a*b"));
    assert!(glob_match("mississippi", "m*iss*ppi"));
    assert!(!glob_match("mississippi", "m*iss*ppx"));
    assert!(glob_match("", "**"));
    assert!(!glob_match("", "?"));
    assert!(glob_match("naïve", "na?ve"));
    assert!(glob_match("日本語.txt", "??語*"));
    assert!(!glob_match("日本語.txt", "?語*"));
}

#[test]
fn test_glob_match_substring_matches_any_suffix() {
    assert!(glob_match_substring("main.rs", "*.rs", false));
    // A match must run to the end of the text, as with the former suffix scan.
    assert!(!glob_match_substring("main.rs", "a?n", false));
    assert!(glob_match_substring("main.rs", "a?n*", false));
    assert!(!glob_match_substring("main.rs.orig", "*.rs", false));
    assert!(glob_match_substring("main.rs.orig", "*.rs*", false));
    assert!(glob_match_substring("résumé.pdf", "?.pdf", false));
    assert!(!glob_match_substring("main.rs", "x?", false));
    // Folding lowercases ASCII text against an already-lowercase pattern.
    assert!(glob_match_substring("Main.RS", "*.rs", true));
    assert!(glob_match_substring("README.md", "readme", true));
    assert!(!glob_match_substring("Main.RS", "*.rs", false));
}

#[test]
fn parsed_negation_excludes_matching_names() {
    let mut index = Index::new();
    for path in ["/a/foo.txt", "/a/bar.txt", "/a/foo.pdf", "/a/!foo"] {
        index.insert(path, false);
    }
    let ids = |raw: &str| match_query(&index, &Query::parse(raw).unwrap());
    assert_eq!(ids("!foo"), vec![1]);
    assert_eq!(ids("txt !\"foo\""), vec![1]);
    assert_eq!(ids("!*.txt"), vec![2, 3]);
    assert_eq!(ids("\"!foo\""), vec![3]);
}

fn odd_names_index() -> Index {
    let mut index = Index::new();
    for (path, is_dir) in [
        ("/srv/Data/Reports/file_one.txt", false),
        ("/srv/data/reports/File_Two.TXT", false),
        ("/srv/data/reports/sub/deep_file.txt", false),
        ("/srv/data//reports/spaced.txt", false),
        ("/srv/data/./reports/dotted.txt", false),
        ("/srv/data/reports/", false),
        ("/srv/data/reports/trail/", true),
        ("/srv/Ünï/rëports/naïve file.txt", false),
        ("/srv/data/reports/ww one two_three-four.txt", false),
        ("/srv/data/reports/ww.txt", false),
        ("/srv/data/reports/budget_report_final.md", false),
        ("/srv/data/reports/budget.md", false),
        ("/srv/data/reports/report.md", false),
        ("relative/reports/rel.txt", false),
        ("./reports/dot.txt", false),
        ("/top.txt", false),
        ("top2.txt", false),
    ] {
        index.insert(path, is_dir);
    }
    index
}

/// Every query must give the same answer through the candidate-seeded
/// `match_query` and the full scan of `iter_query`, which never uses seeds.
#[test]
fn seeded_and_scanned_searches_agree() {
    let index = odd_names_index();
    for raw in [
        "file one",
        "file txt",
        "report budget",
        "budget report",
        "report budget final",
        "rep bud",
        "FILE_TWO txt",
        "case: file_two txt",
        "naïve file",
        "path:/srv/data/reports/ txt",
        "path:SRV/DATA",
        "case: path:SRV/DATA",
        "case: path:srv/data",
        "path:Ünï",
        "parent:/srv/data/reports",
        "parent:/SRV/Data/Reports",
        "case: parent:/srv/data/reports",
        "case: parent:/srv/Data/Reports",
        "parent:/srv/data/reports/",
        "parent:relative/reports",
        "parent:./reports",
        "parent:/srv/ünï/rëports",
        "parent:/",
        "ww: one",
        "ww: ww",
        "ww: two_three",
        "ww: two",
        "ww: TWO_THREE",
        "case: ww: Two",
        "ww: txt",
        "ww: file",
        "ww: file_one",
        "ww: naïve",
        "ww: path: one",
        "ww: ww.txt",
        "ww: one.two",
        "path: file_one",
        "ext:md budget report",
        "ext:txt file",
        "!budget report",
        "file|report budget",
    ] {
        let query = Query::parse(raw).unwrap();
        let scanned: Vec<u32> = iter_query(&index, &query).collect();
        assert_eq!(match_query(&index, &query), scanned, "{raw}");
    }
}

#[test]
fn every_positive_substring_term_narrows_the_candidates() {
    let index = odd_names_index();
    let candidates = |raw: &str| candidate_ids(&index, &Query::parse(raw).unwrap());
    let both = candidates("report budget").unwrap();
    assert_eq!(both, vec![10]);
    // The longer term alone leaves more candidates than both together.
    assert!(candidates("budget").unwrap().len() > both.len());
    assert!(candidates("report").unwrap().len() > both.len());
    // Short terms, negations, alternatives and path searches don't seed.
    assert!(candidates("ab").is_none());
    assert!(candidates("!budget").is_none());
    assert!(candidates("budget|report").is_none());
    assert!(candidates("path: budget").is_none());
    assert_eq!(candidates("ext:md report budget").unwrap(), vec![10]);
    assert_eq!(
        candidates("budget ab").unwrap(),
        candidates("budget").unwrap()
    );
}

#[test]
fn parent_filter_compares_path_components_not_spellings() {
    let index = odd_names_index();
    let names = |raw: &str| -> Vec<String> {
        match_query(&index, &Query::parse(raw).unwrap())
            .into_iter()
            .map(|id| index.entry(id).name().to_string())
            .collect()
    };
    // `//`, `/./` and a trailing `/` in the stored path don't change its parent.
    let in_reports = names("parent:/srv/data/reports");
    for expected in ["File_Two.TXT", "spaced.txt", "dotted.txt", "ww.txt"] {
        assert!(in_reports.iter().any(|n| n == expected), "{expected}");
    }
    assert!(!in_reports.iter().any(|n| n == "deep_file.txt"));
    assert_eq!(in_reports, names("parent:/srv/data/reports/"));
    assert_eq!(in_reports, names("parent:/SRV/data/Reports"));
    assert!(!names("case: parent:/SRV/data/Reports").contains(&"File_Two.TXT".to_string()));
    assert_eq!(names("parent:relative/reports"), ["rel.txt"]);
    assert_eq!(names("parent:./reports"), ["dot.txt"]);
    assert_eq!(names("parent:/"), ["top.txt"]);
    assert_eq!(names("parent:/srv/ünï/rëports"), ["naïve file.txt"]);
}

#[test]
fn whole_word_search_is_bounded_by_non_word_characters() {
    let index = odd_names_index();
    let count = |raw: &str| match_query(&index, &Query::parse(raw).unwrap()).len();
    assert_eq!(count("ww: ww"), 2);
    assert_eq!(count("ww: one"), 1);
    assert_eq!(count("ww: file"), 1);
    assert_eq!(count("ww: two_three"), 1);
    assert_eq!(count("ww: THREE"), 0);
    assert_eq!(count("ww: two"), 0);
    assert_eq!(count("ww: file_two"), 1);
    assert_eq!(count("case: ww: file_two"), 0);
    // A needle with a non-word character can never equal a word.
    assert_eq!(count("ww: ww.txt"), 0);
    assert_eq!(count("ww: naïve"), 1);
}

#[test]
fn case_sensitive_unicode_sigma_matches_exhaustive_scan() {
    let mut index = Index::new();
    index.insert("/dir/longprefix-ΟΣΑ", false);
    index.insert("/dir/longprefix-ΟΣ", false);
    index.insert("/dir/longprefix-οσα", false);
    index.insert("/dir/other-ΟΣΑ", false);

    for raw in [
        "case: longprefix ΟΣ",
        "case: ΟΣ",
        "case: ΟΣΑ",
        "case: longprefix ΟΣΑ",
    ] {
        let query = Query::parse(raw).unwrap();
        let indexed = match_query(&index, &query);
        let exhaustive: Vec<u32> = iter_query(&index, &query).collect();
        assert_eq!(indexed, exhaustive, "mismatch for query `{raw}`");
        assert!(!indexed.is_empty(), "expected matches for `{raw}`");
    }
}

fn named(names: &[&str]) -> Index {
    let mut index = Index::new();
    for name in names {
        index.insert(&format!("/r/{name}"), false).unwrap();
    }
    index
}

/// Names of the matches, checking that every way to run a query agrees.
fn matching(index: &Index, raw: &str) -> Vec<String> {
    let query = Query::parse(raw).unwrap();
    let ids = match_query(index, &query);
    assert_eq!(
        iter_query(index, &query).collect::<Vec<_>>(),
        ids,
        "incremental {raw}"
    );
    let entry_name = |&id: &u32| index.entry(id).name().to_string();
    ids.iter().map(entry_name).collect()
}

#[test]
fn fuzzy_terms_tolerate_typos_and_abbreviations() {
    let index = named(&[
        "Quarterly_Report.pdf",
        "matcher.rs",
        "notes.txt",
        "Überblick.md",
    ]);
    for (raw, expected) in [
        // Swapped, missing, extra and wrong characters.
        ("fuzzy:reprot", vec!["Quarterly_Report.pdf"]),
        ("fuzzy:reort", vec!["Quarterly_Report.pdf"]),
        ("fuzzy:repoort", vec!["Quarterly_Report.pdf"]),
        ("fuzzy:repart", vec!["Quarterly_Report.pdf"]),
        ("fuzzy:qaurtely", vec!["Quarterly_Report.pdf"]),
        // Characters in order and close together.
        ("fuzzy:mtchr", vec!["matcher.rs"]),
        ("fuzzy:mtrs", vec!["matcher.rs"]),
        // Plain substrings still match, however short.
        ("fuzzy:no", vec!["notes.txt"]),
        ("fuzzy:überblik", vec!["Überblick.md"]),
        // Too many typos, or too few characters to allow any.
        ("fuzzy:rxpxrt", vec![]),
        ("fuzzy:nx", vec![]),
        ("fuzzy:nzt", vec![]),
        // Spread over the whole name.
        ("fuzzy:qlpf", vec![]),
    ] {
        assert_eq!(matching(&index, raw), expected, "{raw}");
    }
}

#[test]
fn fuzzy_terms_combine_with_other_filters() {
    let mut index = named(&["report.pdf", "report.txt", "Report_draft.pdf"]);
    index.insert("/other/reports", true);
    for (raw, expected) in [
        (
            "fuzzy:reprot ext:pdf",
            vec!["report.pdf", "Report_draft.pdf"],
        ),
        ("fuzzy:reprot ext:pdf !draft", vec!["report.pdf"]),
        ("fuzzy:reprot fuzzy:darft", vec!["Report_draft.pdf"]),
        ("fuzzy:reprot folder:", vec!["reports"]),
        ("fuzzy:reprot path:/other", vec!["reports"]),
        ("fuzzy:othre path:", vec!["reports"]),
        ("fuzzy:!reprot", vec![]),
        ("case: fuzzy:Reprot", vec!["Report_draft.pdf"]),
        // Whole words: `reports` is one typo from `report`, two from `reprot`.
        ("ww: fuzzy:report folder:", vec!["reports"]),
        ("ww: fuzzy:rport ext:txt", vec!["report.txt"]),
        ("ww: fuzzy:repo", vec![]),
    ] {
        assert_eq!(matching(&index, raw), expected, "{raw}");
    }
}

#[test]
fn fuzzy_matching_agrees_with_a_plain_edit_distance() {
    // Smallest edit distance (with swaps) between `needle` and any part of `text`.
    fn distance(needle: &[u8], text: &[u8], whole: bool) -> usize {
        let full = |part: &[u8]| {
            let mut table = vec![vec![0; part.len() + 1]; needle.len() + 1];
            for i in 0..=needle.len() {
                for j in 0..=part.len() {
                    table[i][j] = if i == 0 || j == 0 {
                        i + j
                    } else {
                        let same = needle[i - 1] == part[j - 1];
                        let mut best = (table[i - 1][j - 1] + usize::from(!same))
                            .min(table[i - 1][j] + 1)
                            .min(table[i][j - 1] + 1);
                        if i > 1
                            && j > 1
                            && needle[i - 1] == part[j - 2]
                            && needle[i - 2] == part[j - 1]
                        {
                            best = best.min(table[i - 2][j - 2] + 1);
                        }
                        best
                    };
                }
            }
            table[needle.len()][part.len()]
        };
        if whole {
            return full(text);
        }
        (0..=text.len())
            .flat_map(|start| (start..=text.len()).map(move |end| (start, end)))
            .map(|(start, end)| full(&text[start..end]))
            .min()
            .unwrap()
    }
    // Whether the needle's characters occur in order within `spread` characters.
    fn in_order(needle: &[u8], text: &[u8], spread: usize) -> bool {
        (0..text.len()).any(|start| {
            let mut rest = needle;
            for &byte in text[start..].iter().take(spread) {
                if rest.first() == Some(&byte) {
                    rest = &rest[1..];
                }
            }
            rest.is_empty()
        })
    }

    let mut seed = 7_u64;
    let mut word = |max: u64| {
        let mut next = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            seed >> 33
        };
        let len = next() % max + 1;
        (0..len)
            .map(|_| b"abcd"[usize::try_from(next() % 4).unwrap()])
            .collect::<Vec<u8>>()
    };
    let mut matched = 0;
    for _ in 0..3_000 {
        let (needle, text) = (word(9), word(14));
        let edits = match needle.len() {
            0..=3 => 0,
            4..=7 => 1,
            _ => 2,
        };
        let expected = distance(&needle, &text, false) <= edits
            || (needle.len() > 2 && in_order(&needle, &text, needle.len() * 2 + 2));
        let whole = distance(&needle, &text, true) <= edits;
        let (needle, text) = (
            std::str::from_utf8(&needle).unwrap(),
            std::str::from_utf8(&text).unwrap(),
        );
        assert_eq!(
            FuzzyNeedle::new(needle).matches(text, true, false),
            expected,
            "{needle} in {text}"
        );
        assert_eq!(
            FuzzyNeedle::new(needle).matches(text, true, true),
            whole,
            "whole word {needle} in {text}"
        );
        matched += usize::from(expected);
    }
    assert!((300..2_700).contains(&matched), "{matched}");

    // The longest term uses every bit of the matcher's words.
    let longest = "abcdefgh".repeat(8);
    let needle = FuzzyNeedle::new(&longest);
    for (text, expected) in [
        (longest.clone(), true),
        (format!("zz{}", longest.replacen("ab", "ba", 2)), true),
        (longest.replacen('a', "z", 3), false),
    ] {
        assert_eq!(needle.matches(&text, true, false), expected, "{text}");
    }
}

#[test]
fn duplicate_filters_compare_the_matches_of_the_other_filters() {
    let mut index = Index::new();
    for (path, is_dir, size) in [
        ("/a/photo.jpg", false, 100),
        ("/b/Photo.JPG", false, 100),
        ("/c/photo.jpg", false, 7),
        ("/a/copy.jpg", false, 100),
        ("/a/notes", false, 7),
        ("/b/notes", true, 100),
        ("/a/empty", false, 0),
        ("/b/blank", false, 0),
        ("/a/unique", false, 55),
    ] {
        index.insert_with_metadata(path, is_dir, size, 1, 1, 1);
    }
    let paths = |raw: &str| -> Vec<String> {
        matching(&index, raw);
        match_query(&index, &Query::parse(raw).unwrap())
            .iter()
            .map(|&id| index.entry(id).path())
            .collect()
    };
    assert_eq!(
        paths("dupe:"),
        [
            "/a/photo.jpg",
            "/b/Photo.JPG",
            "/c/photo.jpg",
            "/a/notes",
            "/b/notes"
        ]
    );
    assert_eq!(
        paths("case: dupe:"),
        ["/a/photo.jpg", "/c/photo.jpg", "/a/notes", "/b/notes"]
    );
    // Only one of the two `notes` is a file.
    assert_eq!(paths("dupe: file:").len(), 3);
    assert!(paths("dupe: parent:/a").is_empty());
    // Neither folders nor unknown (0) sizes count.
    assert_eq!(
        paths("sizedupe:"),
        [
            "/a/photo.jpg",
            "/b/Photo.JPG",
            "/c/photo.jpg",
            "/a/copy.jpg",
            "/a/notes"
        ]
    );
    assert_eq!(
        paths("sizedupe: ext:jpg"),
        ["/a/photo.jpg", "/b/Photo.JPG", "/a/copy.jpg"]
    );
    // Together they need one other file with both the same name and size.
    assert_eq!(paths("dupe: sizedupe:"), ["/a/photo.jpg", "/b/Photo.JPG"]);
    assert_eq!(paths("dupe: fuzzy:phtoo").len(), 3);
}

#[test]
fn size_duplicates_are_empty_without_indexed_sizes() {
    assert!(matching(&named(&["a", "b"]), "sizedupe:").is_empty());
}

#[test]
fn content_matcher_ignores_case_unless_asked_and_takes_text_literally() {
    let matches = |raw: &str, contents: &[u8]| {
        super::ContentMatcher::new(&Query::parse(raw).unwrap()).matches(contents)
    };
    assert!(matches("content:hello", b"Say HELLO there"));
    assert!(!matches("case: content:hello", b"Say HELLO there"));
    // `case:` applies wherever it stands.
    assert!(!matches("content:hello case:", b"Say HELLO there"));
    assert!(matches("content:\"two words\"", b"in Two Words."));
    assert!(!matches("content:\"two words\"", b"two  words"));
    assert!(matches("content:a.b*(", b"xa.b*("));
    assert!(!matches("content:a.b", b"axb"));
    assert!(matches("content:ÉTÉ", "en été".as_bytes()));
    assert!(matches("content:one content:two", b"two one"));
    assert!(!matches("content:one content:two", b"one"));
    // Bytes that are not UTF-8 do not hide the text around them.
    assert!(matches("content:caf", b"\xff caf\xe9"));
    // The longest accepted text still compiles.
    let long = "ß".repeat(512);
    assert!(matches(&format!("content:{long}"), long.as_bytes()));
}

#[test]
fn path_filter_straddle_and_leaf_matches_are_exact() {
    let mut index = Index::new();
    index.insert("/home/user/dev/toge", true);
    index.insert("/home/user/dev/toge/Cargo.toml", false);
    index.insert("/home/user/dev/other/file.rs", false);
    index.insert("/home/user/notes/toge.txt", false);
    index.insert("/home/user/İdir/target.rs", false);
    index.insert("/home/user/Üdir/target.rs", false);

    let hits = |q: &str| -> Vec<String> {
        let query = Query::parse(q).unwrap();
        let mut paths: Vec<String> = match_query(&index, &query)
            .into_iter()
            .filter_map(|id| index.get_path(id))
            .collect();
        paths.sort();
        paths
    };

    // Straddling parent/name match (`dev` + `/` + `toge`) AND descendant match.
    assert_eq!(
        hits("path:dev/toge"),
        vec!["/home/user/dev/toge", "/home/user/dev/toge/Cargo.toml"]
    );
    // Leading slash straddles the separator between any parent and matching name.
    assert_eq!(hits("path:/toge.txt"), vec!["/home/user/notes/toge.txt"]);
    // Slash-free path filter matches either parent or filename without copying paths.
    assert_eq!(
        hits("path:toge"),
        vec![
            "/home/user/dev/toge",
            "/home/user/dev/toge/Cargo.toml",
            "/home/user/notes/toge.txt",
        ]
    );
    // Case-sensitive path filter respects case on straddle boundary.
    assert!(hits("case: path:Dev/toge").is_empty());
    // Unicode case-folding across straddle boundary.
    assert_eq!(hits("path:üdir/target"), vec!["/home/user/Üdir/target.rs"]);
    assert_eq!(hits("path:İdir/target"), vec!["/home/user/İdir/target.rs"]);
}

#[test]
fn recent_changes_and_run_counts_filter_in_every_search_mode() {
    let mut index = Index::new();
    for name in ["old.rs", "new.rs", "new.txt", "quiet.rs", "never.md"] {
        index.insert(&format!("/r/src/{name}"), false);
    }
    // 2025-01-15 and 2025-01-20, at noon.
    index.record_change(0, 1_736_942_400);
    index.record_change(1, 1_737_374_400);
    index.record_change(2, 1_737_374_400);
    index.set_run_counts([("/r/src/old.rs", 1), ("/r/src/quiet.rs", 4)]);
    for (raw, expected) in [
        ("rc:", vec![0, 1, 2]),
        ("rc:2025-01-15", vec![0]),
        ("rc:>2025-01-15", vec![1, 2]),
        ("rc:>=2025-01-15 ext:rs", vec![0, 1]),
        ("rc:<2025-01-20", vec![0]),
        ("rc:last5mins", vec![]),
        ("rc: path:src new", vec![1, 2]),
        ("runcount:", vec![0, 3]),
        ("runcount:>0", vec![0, 3]),
        ("runcount:>=3", vec![3]),
        ("runcount:1", vec![0]),
        ("runcount:0", vec![1, 2, 4]),
        ("runcount:<2 ext:rs", vec![0, 1]),
        ("runcount:0..9", vec![0, 1, 2, 3, 4]),
        ("rc: runcount:", vec![0]),
        ("rc: runcount:0", vec![1, 2]),
    ] {
        let query = Query::parse(raw).unwrap();
        assert_eq!(match_query(&index, &query), expected, "{raw}");
        assert_eq!(
            iter_query(&index, &query).collect::<Vec<_>>(),
            expected,
            "incremental {raw}"
        );
    }
    // Only entries that can match are looked at.
    let candidates = |raw: &str| candidate_ids(&index, &Query::parse(raw).unwrap());
    assert_eq!(candidates("rc:"), Some(vec![0, 1, 2]));
    assert_eq!(candidates("runcount:"), Some(vec![0, 3]));
    assert_eq!(candidates("runcount:0"), None);
}

#[test]
fn under_keeps_descendants_of_exactly_that_folder() {
    let mut index = Index::new();
    for (path, is_dir) in [
        ("/home/me/docs", true),
        ("/home/me/docs/report.pdf", false),
        ("/home/me/docs/sub", true),
        ("/home/me/docs/sub/deep/report.pdf", false),
        ("/home/me/docs/Sub/other.pdf", false),
        ("/home/me/docs2/report.pdf", false),
        ("/home/me/Docs/report.pdf", false),
        ("/backup/home/me/docs/report.pdf", false),
        ("/top.txt", false),
        ("relative/home/me/docs/report.pdf", false),
    ] {
        index.insert(path, is_dir);
    }
    let hits = |raw: &str| -> Vec<String> {
        let query = Query::parse(raw).unwrap();
        let ids = match_query(&index, &query);
        assert_eq!(ids, iter_query(&index, &query).collect::<Vec<_>>(), "{raw}");
        ids.into_iter()
            .filter_map(|id| index.get_path(id))
            .collect()
    };
    let docs = [
        "/home/me/docs/report.pdf",
        "/home/me/docs/sub",
        "/home/me/docs/sub/deep/report.pdf",
        "/home/me/docs/Sub/other.pdf",
    ];
    for raw in [
        "under:/home/me/docs",
        "under:/home/me/docs/",
        "nocase: under:/home/me/docs",
        "under:/home/me/docs under:/home",
    ] {
        assert_eq!(hits(raw), docs, "{raw}");
    }
    // Terms look at names, through the trigram index as well as in a full scan.
    assert_eq!(hits("under:/home/me/docs report"), [docs[0], docs[2]]);
    assert_eq!(hits("under:/home/me/docs ext:pdf re*"), [docs[0], docs[2]]);
    assert!(hits("under:/home/me/docs docs").is_empty());
    // A later path: narrows the search within the folder instead of replacing it.
    assert_eq!(hits("under:/home/me/docs path:sub"), docs[1..]);
    assert!(hits("under:/home/me/docs path:/backup").is_empty());
    assert!(hits("under:/home/me/docs under:/backup").is_empty());
    assert_eq!(
        hits("under:/home/me/docs parent:/home/me/docs/sub/deep"),
        [docs[2]]
    );
    // Everything with a full path is below the root.
    assert_eq!(hits("under:/").len(), index.count() - 1);
    assert_eq!(hits("under:/ depth:0"), ["/top.txt"]);
    assert!(hits("under:/top.txt").is_empty());
}
