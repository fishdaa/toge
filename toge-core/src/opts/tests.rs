use super::*;

#[test]
fn test_parse_positional_search() {
    let opts = NdlOptions::parse(["toge".into(), "foo.txt".into()]).unwrap();
    assert_eq!(opts.search, "foo.txt");
}

#[test]
fn test_parse_multiple_positional_terms() {
    let opts = NdlOptions::parse(["toge".into(), "foo".into(), "bar".into()]).unwrap();
    assert_eq!(opts.search, "foo bar");
}

#[test]
fn test_parse_regex_flag() {
    let opts = NdlOptions::parse(["toge".into(), "-r".into(), "^foo\\d+".into()]).unwrap();
    assert_eq!(opts.regex, Some("^foo\\d+".into()));
}

#[test]
fn test_parse_case_flag() {
    let opts = NdlOptions::parse(["toge".into(), "-i".into(), "ABC".into()]).unwrap();
    assert!(opts.case);
}

#[test]
fn test_parse_whole_word_flags() {
    let opts = NdlOptions::parse(["toge".into(), "-w".into(), "foo".into()]).unwrap();
    assert!(opts.whole_word);

    let opts = NdlOptions::parse(["toge".into(), "-ww".into(), "foo".into()]).unwrap();
    assert!(opts.whole_word);
}

#[test]
fn test_parse_match_path_flag() {
    let opts = NdlOptions::parse(["toge".into(), "-p".into(), "docs".into()]).unwrap();
    assert!(opts.match_path);
}

#[test]
fn test_parse_max_results() {
    let opts = NdlOptions::parse(["toge".into(), "-n".into(), "10".into(), "foo".into()]).unwrap();
    assert_eq!(opts.max_results, 10);
}

#[test]
fn test_parse_offset() {
    let opts = NdlOptions::parse(["toge".into(), "-o".into(), "5".into(), "foo".into()]).unwrap();
    assert_eq!(opts.offset, 5);
}

#[test]
fn test_parse_show_columns() {
    let opts =
        NdlOptions::parse(["toge".into(), "-size".into(), "-dm".into(), "foo".into()]).unwrap();
    assert!(opts.show_size);
    assert!(opts.show_modified);
}

#[test]
fn test_parse_sort() {
    let opts = NdlOptions::parse([
        "toge".into(),
        "-sort".into(),
        "size-desc".into(),
        "foo".into(),
    ])
    .unwrap();
    assert_eq!(opts.sort, Some("size-desc".into()));
}

#[test]
fn test_parse_output_formats() {
    for (flag, expected) in [
        ("-csv", OutputFormat::Csv),
        ("-tsv", OutputFormat::Tsv),
        ("-txt", OutputFormat::Txt),
        ("-efu", OutputFormat::Efu),
    ] {
        let opts = NdlOptions::parse(["toge".into(), flag.into(), "foo".into()]).unwrap();
        assert_eq!(opts.format, expected, "failed for {flag}");
    }
}

#[test]
fn test_parse_export_file() {
    let opts = NdlOptions::parse([
        "toge".into(),
        "-export-csv".into(),
        "out.csv".into(),
        "foo".into(),
    ])
    .unwrap();
    assert_eq!(opts.export_file, Some("out.csv".into()));
    assert_eq!(opts.format, OutputFormat::Csv);
}

#[test]
fn test_parse_display_flags() {
    let opts = NdlOptions::parse([
        "toge".into(),
        "-no-header".into(),
        "-highlight".into(),
        "-highlight-color".into(),
        "7".into(),
        "foo".into(),
    ])
    .unwrap();
    assert!(opts.no_header);
    assert!(opts.highlight);
    assert_eq!(opts.highlight_color, 7);
}

#[test]
fn test_parse_meta_flags() {
    let opts = NdlOptions::parse(["toge".into(), "-status".into()]).unwrap();
    assert!(opts.status);

    let opts = NdlOptions::parse(["toge".into(), "-save-db".into()]).unwrap();
    assert!(opts.save_db);

    let opts = NdlOptions::parse(["toge".into(), "-reindex".into()]).unwrap();
    assert!(opts.reindex);

    let opts =
        NdlOptions::parse(["toge".into(), "-get-result-count".into(), "foo".into()]).unwrap();
    assert!(opts.get_result_count);

    let opts = NdlOptions::parse(["toge".into(), "-get-total-size".into(), "foo".into()]).unwrap();
    assert!(opts.get_total_size);
}

#[test]
fn test_parse_sort_direction_flags_affect_search() {
    let opts = NdlOptions::parse([
        "toge".into(),
        "-sort".into(),
        "size".into(),
        "-sort-ascending".into(),
        "foo".into(),
    ])
    .unwrap();
    assert!(opts.search.contains("sort:size-asc"));

    let opts = NdlOptions::parse([
        "toge".into(),
        "-sort".into(),
        "size".into(),
        "-sort-descending".into(),
        "foo".into(),
    ])
    .unwrap();
    assert!(opts.search.contains("sort:size-desc"));
}

#[test]
fn test_parse_help_and_version() {
    let opts = NdlOptions::parse(["toge".into(), "-h".into()]).unwrap();
    assert!(opts.help);

    let opts = NdlOptions::parse(["toge".into(), "-version".into()]).unwrap();
    assert!(opts.version);
}

#[test]
fn test_parse_windows_style_attribute_flags() {
    let opts = NdlOptions::parse(["toge".into(), "/ad".into(), "foo".into()]).unwrap();
    assert!(opts.search.contains("folder:"));

    let opts = NdlOptions::parse(["toge".into(), "/a-d".into(), "foo".into()]).unwrap();
    assert!(opts.search.contains("file:"));
}

#[test]
fn test_parse_negative_max_results_is_error() {
    let result = NdlOptions::parse(["toge".into(), "-n".into(), "-5".into(), "foo".into()]);
    assert!(result.is_err());
}

#[test]
fn test_parse_double_dash_keeps_following_args_as_search_text() {
    let opts = NdlOptions::parse([
        "toge".into(),
        "-n".into(),
        "5".into(),
        "--".into(),
        "-foo".into(),
        "/home/user".into(),
        "--json".into(),
    ])
    .unwrap();
    assert_eq!(opts.max_results, 5);
    assert_eq!(opts.search, "-foo /home/user --json");
    assert_eq!(opts.format, OutputFormat::Default);
}

#[test]
fn test_parse_json_flags() {
    for flag in ["--json", "--jsonl", "-json"] {
        let opts = NdlOptions::parse(["toge".into(), flag.into(), "foo".into()]).unwrap();
        assert_eq!(opts.format, OutputFormat::Jsonl, "{flag}");
    }
}

#[test]
fn test_parse_no_wait_flag() {
    let opts = NdlOptions::parse(["toge".into(), "--no-wait".into(), "foo".into()]).unwrap();
    assert!(opts.no_wait);
    assert_eq!(opts.search, "foo");
}

#[test]
fn activity_sorts_default_to_the_most_active_first() {
    use crate::query::{Query, Sort};
    for (args, expected) in [
        (vec!["--sort", "recent-change"], Sort::RecentChangeDesc),
        (vec!["--sort", "rc"], Sort::RecentChangeDesc),
        (vec!["--sort", "run-count"], Sort::RunCountDesc),
        (vec!["--sort", "run-count-asc"], Sort::RunCountAsc),
    ] {
        let args = std::iter::once("toge").chain(args).map(String::from);
        let opts = NdlOptions::parse(args).unwrap();
        assert_eq!(Query::parse(&opts.search).unwrap().sort, expected);
    }
}

#[test]
fn custom_filters_are_collected_by_name() {
    let args = ["toge", "--filter", "Rust code", "-filter", "work", "main"];
    let opts = NdlOptions::parse(args.map(String::from)).unwrap();
    assert_eq!(opts.filters, ["Rust code", "work"]);
    assert_eq!(opts.search, "main");
    assert!(NdlOptions::parse(["toge", "--filter"].map(String::from)).is_err());
}

#[test]
fn opened_paths_are_collected_as_they_are() {
    let args = ["toge", "--record-run", "/a b", "-record-run", "/c\"$(id)"];
    let opts = NdlOptions::parse(args.map(String::from)).unwrap();
    assert_eq!(opts.record_runs, ["/a b", "/c\"$(id)"]);
    assert_eq!(opts.search, "");
    assert!(NdlOptions::parse(["toge", "--record-run"].map(String::from)).is_err());
}
