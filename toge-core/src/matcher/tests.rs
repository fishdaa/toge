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
    idx.entries[0].size = 1024; // placeholder metadata for size filter test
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
        terms: vec![TextTerm::Substring(text.into())],
        ext: None,
        path_filter: None,
        parent_filter: None,
        depth: None,
        size: None,
        date_modified: None,
        date_created: None,
        date_accessed: None,
        attributes: None,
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
        terms: vec![
            TextTerm::Substring("foo".into()),
            TextTerm::Substring("missing".into()),
        ],
        ext: None,
        path_filter: None,
        parent_filter: None,
        depth: None,
        size: None,
        date_modified: None,
        date_created: None,
        date_accessed: None,
        attributes: None,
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
                    .filter(|&id| matcher.matches(&idx.entries[id as usize]))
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
            .map(|id| index.entries[id as usize].name().to_string())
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
