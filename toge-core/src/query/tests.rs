use super::*;

#[test]
fn quoted_filter_values_and_literal_modifiers_are_distinct() {
    let query = Query::parse("parent:\"/My Files\" \"folder:\" \"two words\"").unwrap();
    assert_eq!(query.parent_filter.as_deref(), Some("/My Files"));
    assert!(!query.require_folder);
    assert_eq!(
        query.terms,
        vec![
            TextTerm::Substring("folder:".into()),
            TextTerm::Substring("two words".into())
        ]
    );
    assert!(
        Query::parse("parent:\"/My Files")
            .unwrap_err()
            .to_string()
            .contains("unterminated")
    );
    for name in ["parent", "infolder", "nosubfolders"] {
        assert_eq!(
            Query::parse(&format!("{name}:/tmp"))
                .unwrap()
                .parent_filter
                .as_deref(),
            Some("/tmp")
        );
        assert!(Query::parse(&format!("{name}:")).is_err());
    }
}

#[test]
fn unsupported_filters_and_attributes_report_errors() {
    for raw in [
        "child:foo",
        "empty:",
        "diacritics:",
        "attrib:R",
        "attrib:S",
        "attrib:X",
        "attrib:",
        "ext:",
    ] {
        assert!(Query::parse(raw).is_err(), "silently accepted {raw}");
    }
    let attributes = Query::parse("attrib:dh").unwrap().attributes.unwrap();
    assert_eq!(attributes.dir, Some(true));
    assert_eq!(attributes.hidden, Some(true));
}

#[test]
fn depth_filters_validate_ranges_and_overflow() {
    for (raw, min, max) in [
        ("depth:2", Some(2), Some(2)),
        ("parents:2..4", Some(2), Some(4)),
        ("depth:>2", Some(3), None),
        ("depth:<=2", None, Some(2)),
    ] {
        assert_eq!(
            Query::parse(raw).unwrap().depth,
            Some(RangeFilter { min, max })
        );
    }
    for raw in [
        "depth:",
        "depth:<0",
        "depth:4-2",
        "depth:>18446744073709551615",
        "depth:-1",
        "depth:1mb",
    ] {
        assert!(Query::parse(raw).is_err(), "accepted invalid range: {raw}");
    }
}

#[test]
fn regex_mode_preserves_grouped_alternation_and_escaped_pipes() {
    for pattern in ["^(foo|bar)\\.pdf$", "foo\\|bar"] {
        let query = Query::parse(&format!("regex: {pattern}")).unwrap();
        assert_eq!(query.terms, vec![TextTerm::Regex(pattern.into())]);
    }
}

#[test]
fn test_parse_simple_substring() {
    let q = Query::parse("foo").unwrap();
    assert_eq!(q.mode, SearchMode::Substring);
    assert!(!q.match_case);
    assert!(!q.match_path);
    assert_eq!(q.terms, vec![TextTerm::Substring("foo".into())]);
}

#[test]
fn test_parse_wildcard_mode_auto_detected() {
    let q = Query::parse("*.mp3").unwrap();
    assert_eq!(q.mode, SearchMode::Wildcard);
    assert_eq!(q.terms, vec![TextTerm::Wildcard("*.mp3".into())]);
}

#[test]
fn test_parse_regex_prefix() {
    let q = Query::parse("regex:^foo\\d+").unwrap();
    assert_eq!(q.mode, SearchMode::Regex);
    assert_eq!(q.terms, vec![TextTerm::Regex("^foo\\d+".into())]);
}

#[test]
fn test_parse_or_operator() {
    let q = Query::parse("foo|bar").unwrap();
    assert_eq!(
        q.terms,
        vec![TextTerm::Or(vec![
            TextTerm::Substring("foo".into()),
            TextTerm::Substring("bar".into())
        ])]
    );
}

#[test]
fn test_parse_and_operator_space() {
    let q = Query::parse("foo bar").unwrap();
    assert_eq!(
        q.terms,
        vec![
            TextTerm::Substring("foo".into()),
            TextTerm::Substring("bar".into())
        ]
    );
}

#[test]
fn test_parse_case_modifier() {
    let q = Query::parse("case:ABC").unwrap();
    assert!(q.match_case);
}

#[test]
fn test_parse_file_folder_modifiers() {
    let q = Query::parse("file: foo").unwrap();
    assert!(q.require_file);

    let q = Query::parse("folder: foo").unwrap();
    assert!(q.require_folder);
}

#[test]
fn test_parse_path_modifier() {
    let q = Query::parse("path:docs foo").unwrap();
    assert!(q.match_path);
    assert_eq!(q.path_filter, Some("docs".into()));
}

#[test]
fn test_parse_ext_function() {
    let q = Query::parse("ext:txt;pdf foo").unwrap();
    assert_eq!(q.ext, Some(vec!["txt".into(), "pdf".into()]));
}

#[test]
fn test_parse_size_comparison() {
    let q = Query::parse("size:>1mb foo").unwrap();
    assert!(q.size.is_some());
    let size = q.size.unwrap();
    // "Greater than" is strict: 1 MB itself is excluded, so the minimum is 1_000_001.
    assert_eq!(size.min, Some(1_000_001));
    assert_eq!(size.max, None);
}

#[test]
fn test_parse_size_range() {
    let q = Query::parse("size:1mb..10mb foo").unwrap();
    let size = q.size.unwrap();
    assert_eq!(size.min, Some(1_000_000));
    assert_eq!(size.max, Some(10_000_000));
}

#[test]
fn test_parse_strictly_less_than_zero_size_is_error() {
    let err = Query::parse("size:<0 foo").unwrap_err();
    assert!(err.to_string().contains("strictly less than zero"));
}

#[test]
fn test_parse_date_modified_today() {
    let q = Query::parse("dm:today foo").unwrap();
    assert!(q.date_modified.is_some());
}

#[test]
fn test_parse_date_modified_explicit_day() {
    let q = Query::parse("dm:2025-01-01 foo").unwrap();
    assert_eq!(
        q.date_modified,
        Some(RangeFilter {
            min: Some(1_735_689_600),
            max: Some(1_735_775_999),
        })
    );
}

#[test]
fn test_parse_date_modified_invalid_value_errors() {
    let err = Query::parse("dm:not-a-date foo").unwrap_err();
    assert!(err.to_string().contains("invalid date"));
}

#[test]
fn test_parse_date_modified_invalid_calendar_day_errors() {
    let err = Query::parse("dm:2025-02-29 foo").unwrap_err();
    assert!(err.to_string().contains("invalid date"));
}

#[test]
fn test_parse_date_modified_invalid_month_errors() {
    let err = Query::parse("dm:2025-13-01 foo").unwrap_err();
    assert!(err.to_string().contains("invalid date"));
}

#[test]
fn test_parse_date_modified_missing_day_errors() {
    let err = Query::parse("dm:2025-01 foo").unwrap_err();
    assert!(err.to_string().contains("invalid date"));
}

#[test]
fn test_parse_date_created_today() {
    let q = Query::parse("dc:today foo").unwrap();
    assert!(q.date_created.is_some());
}

#[test]
fn test_parse_date_accessed_today() {
    let q = Query::parse("da:today foo").unwrap();
    assert!(q.date_accessed.is_some());
}

#[test]
fn test_parse_file_type_macro_doc() {
    let q = Query::parse("doc: report").unwrap();
    assert!(q.ext.is_some());
    let exts = q.ext.unwrap();
    assert!(exts.contains(&"pdf".into()));
    assert!(exts.contains(&"txt".into()));
}

#[test]
fn test_parse_file_type_macro_pic_uses_webp() {
    let q = Query::parse("pic: image").unwrap();
    let exts = q.ext.unwrap();
    assert!(exts.contains(&"webp".into()));
    assert!(!exts.contains(&"webm".into()));
}

#[test]
fn test_parse_invalid_regex_reports_error() {
    // Unclosed group should produce a parse error.
    let result = Query::parse("regex:(foo");
    assert!(result.is_err());
}

#[test]
fn test_parse_semantically_invalid_regex_reports_error() {
    let result = Query::parse("regex:(?P< foo");
    assert!(result.is_err());
}

#[test]
fn test_parse_invalid_sort_reports_error() {
    let err = Query::parse("sort:not-a-sort foo").unwrap_err();
    assert!(err.to_string().contains("unknown sort"));
}

#[test]
fn test_parse_sort_function() {
    let q = Query::parse("sort:size-desc foo").unwrap();
    assert_eq!(q.sort, Sort::SizeDesc);
}

#[test]
fn test_parse_overlong_regex_reports_error() {
    let pattern = "a".repeat(513);
    let err = Query::parse(&format!("regex:{pattern}")).unwrap_err();
    assert!(err.to_string().contains("regex too long"));
}

#[test]
fn test_parse_deeply_nested_regex_reports_error() {
    let err = Query::parse("regex:(((((((((a)))))))))").unwrap_err();
    assert!(err.to_string().contains("regex too complex"));
}

#[test]
fn test_parse_many_alternations_regex_reports_error() {
    let pattern = (0..34)
        .map(|i| format!("p{i}"))
        .collect::<Vec<_>>()
        .join("|");
    let err = Query::parse(&format!("regex:{pattern}")).unwrap_err();
    assert!(err.to_string().contains("regex too complex"));
}
#[test]
fn empty_quoted_term_does_not_hide_next_filter() {
    let query = Query::parse("\"\" file:").unwrap();
    assert!(query.require_file);
    assert!(query.terms.is_empty());
}

#[test]
fn leading_bang_negates_terms_unless_quoted() {
    let not = |term| TextTerm::Not(Box::new(term));
    assert_eq!(
        Query::parse("!foo !\"two words\" !*.txt !a|b")
            .unwrap()
            .terms,
        vec![
            not(TextTerm::Substring("foo".into())),
            not(TextTerm::Substring("two words".into())),
            not(TextTerm::Wildcard("*.txt".into())),
            not(TextTerm::Or(vec![
                TextTerm::Substring("a".into()),
                TextTerm::Substring("b".into())
            ])),
        ]
    );
    assert_eq!(
        Query::parse("regex: !^foo").unwrap().terms,
        vec![not(TextTerm::Regex("^foo".into()))]
    );
    // A quoted bang and a bare bang are literal text.
    assert_eq!(
        Query::parse("\"!foo\" !").unwrap().terms,
        vec![
            TextTerm::Substring("!foo".into()),
            TextTerm::Substring("!".into())
        ]
    );
}

#[test]
fn fuzzy_applies_to_its_own_term_or_to_the_following_ones() {
    let fuzzy = |text: &str| TextTerm::Fuzzy(text.into());
    let exact = |text: &str| TextTerm::Substring(text.into());
    let query = Query::parse("fuzzy:reprot final ext:pdf").unwrap();
    assert_eq!(query.terms, vec![fuzzy("reprot"), exact("final")]);
    assert_eq!(query.mode, SearchMode::Substring);
    assert_eq!(query.ext, Some(vec!["pdf".into()]));

    let query = Query::parse("one fuzzy: two *.txt three nofuzzy: four").unwrap();
    assert_eq!(
        query.terms,
        vec![
            exact("one"),
            fuzzy("two"),
            TextTerm::Wildcard("*.txt".into()),
            fuzzy("three"),
            exact("four"),
        ]
    );
    assert_eq!(
        Query::parse("fuzzy:\"two words\" fuzzy:a|b FUZZY:!c")
            .unwrap()
            .terms,
        vec![
            fuzzy("two words"),
            TextTerm::Or(vec![fuzzy("a"), fuzzy("b")]),
            TextTerm::Not(Box::new(fuzzy("c"))),
        ]
    );

    assert!(Query::parse(&format!("fuzzy:{}", "x".repeat(MAX_FUZZY_TERM_LEN))).is_ok());
    let error = Query::parse(&format!("fuzzy:{}", "x".repeat(MAX_FUZZY_TERM_LEN + 1))).unwrap_err();
    assert!(error.to_string().contains("limited to"), "{error}");
}

#[test]
fn duplicate_filters_parse_alone_and_with_a_term() {
    let query = Query::parse("dupe:").unwrap();
    assert!(query.duplicate_names && !query.duplicate_sizes && query.terms.is_empty());
    let query = Query::parse("sizedupe:holiday ext:jpg").unwrap();
    assert!(!query.duplicate_names && query.duplicate_sizes);
    assert_eq!(query.terms, vec![TextTerm::Substring("holiday".into())]);
    assert!(!Query::parse("dupe").unwrap().filters_duplicates());
}

#[test]
fn date_keywords_name_whole_utc_periods() {
    let day = |text: &str| parse_explicit_date(text).unwrap();
    let range = |keyword: &str, today: &str| {
        let (start, end) = day(today);
        // The time of day makes no difference.
        assert_eq!(date_keyword(keyword, start), date_keyword(keyword, end));
        date_keyword(keyword, start).unwrap()
    };
    for (keyword, today, first, last) in [
        ("today", "2025-03-01", "2025-03-01", "2025-03-01"),
        ("yesterday", "2025-03-01", "2025-02-28", "2025-02-28"),
        // 2025-01-01 was a Wednesday; weeks run from Monday across the year end.
        ("thisweek", "2025-01-01", "2024-12-30", "2025-01-05"),
        ("thisweek", "2024-12-30", "2024-12-30", "2025-01-05"),
        ("thisweek", "2025-01-05", "2024-12-30", "2025-01-05"),
        ("lastweek", "2025-01-05", "2024-12-23", "2024-12-29"),
        ("lastweek", "2025-01-06", "2024-12-30", "2025-01-05"),
        ("thismonth", "2024-02-10", "2024-02-01", "2024-02-29"),
        ("thismonth", "2025-12-31", "2025-12-01", "2025-12-31"),
        ("thismonth", "2025-01-01", "2025-01-01", "2025-01-31"),
        ("lastmonth", "2025-01-31", "2024-12-01", "2024-12-31"),
        ("lastmonth", "2025-03-31", "2025-02-01", "2025-02-28"),
        ("lastmonth", "2000-03-01", "2000-02-01", "2000-02-29"),
    ] {
        assert_eq!(
            range(keyword, today),
            (day(first).0, day(last).1),
            "{keyword} on {today}"
        );
    }
    assert_eq!(date_keyword("nextweek", 0), None);
}

#[test]
fn date_keywords_work_in_every_date_filter() {
    for keyword in ["thisweek", "lastweek", "ThisMonth", "lastmonth"] {
        let query = Query::parse(&format!("dm:{keyword} dc:{keyword} da:{keyword}")).unwrap();
        let range = query.date_modified.clone().unwrap();
        assert!(range.min < range.max);
        assert_eq!(query.date_created, query.date_modified);
        assert_eq!(query.date_accessed, query.date_modified);
    }
    assert!(Query::parse("dm:nextweek").is_err());
}

#[test]
fn content_filters_parse_quoted_text_and_select_files() {
    let query = Query::parse("content:todo ext:rs Content:\"Exact phrase: 1|2\" main").unwrap();
    assert_eq!(query.content, ["todo", "Exact phrase: 1|2"]);
    assert!(query.filters_content() && query.require_file);
    assert_eq!(query.terms, vec![TextTerm::Substring("main".into())]);

    let literal = Query::parse("\"content:todo\" content").unwrap();
    assert!(!literal.filters_content());
    assert_eq!(literal.terms.len(), 2);

    assert!(Query::parse("content:").is_err());
    assert!(Query::parse("content:\"open").is_err());
    assert!(Query::parse(&format!("content:{}", "x".repeat(MAX_CONTENT_LEN + 1))).is_err());
}

#[test]
fn recent_change_periods_are_relative_named_or_compared() {
    // 2025-01-15 (a Wednesday) at noon.
    let now = 1_736_942_400;
    let midnight = now - 43_200;
    let day = 86_400;
    for (value, min, max) in [
        ("", None, None),
        ("today", Some(midnight), Some(midnight + day - 1)),
        ("Yesterday", Some(midnight - day), Some(midnight - 1)),
        (
            "thisweek",
            Some(midnight - 2 * day),
            Some(midnight + 5 * day - 1),
        ),
        (
            "lastweek",
            Some(midnight - 9 * day),
            Some(midnight - 2 * day - 1),
        ),
        ("last5mins", Some(now - 300), None),
        ("last10mins", Some(now - 600), None),
        ("last1hour", Some(now - 3600), None),
        ("LastHour", Some(now - 3600), None),
        ("last24hours", Some(now - day), None),
        ("last2days", Some(now - 2 * day), None),
        ("last2weeks", Some(now - 14 * day), None),
        (
            "2025-01-10",
            Some(midnight - 5 * day),
            Some(midnight - 4 * day - 1),
        ),
        (">2025-01-10", Some(midnight - 4 * day), None),
        (">=2025-01-10", Some(midnight - 5 * day), None),
        ("<2025-01-10", None, Some(midnight - 5 * day - 1)),
        ("<=yesterday", None, Some(midnight - 1)),
    ] {
        let parsed = parse_recent_change(value, now).unwrap();
        assert_eq!(parsed, RangeFilter { min, max }, "{value}");
    }
    for value in [
        "someday",
        ">",
        "last",
        "last5",
        "last5parsecs",
        "last99999999999999999999mins",
        "last9223372036854775807weeks",
        "2025-13-01",
    ] {
        assert!(parse_recent_change(value, now).is_err(), "{value}");
    }
    let query = Query::parse("RC: report").unwrap();
    assert!(query.recent_change.is_some() && query.filters_activity());
    assert_eq!(query.terms.len(), 1);
}

#[test]
fn run_counts_take_numbers_ranges_and_comparisons() {
    for (raw, min, max) in [
        ("runcount:", Some(1), None),
        ("runcount:>0", Some(1), None),
        ("runcount:>=3", Some(3), None),
        ("runcount:<=3", None, Some(3)),
        ("runcount:0", Some(0), Some(0)),
        ("runcount:2..5", Some(2), Some(5)),
    ] {
        let query = Query::parse(raw).unwrap();
        assert_eq!(query.run_count, Some(RangeFilter { min, max }), "{raw}");
        assert!(query.filters_activity());
    }
    for (raw, message) in [
        ("runcount:often", "invalid runcount: often"),
        ("runcount:<0", "runcount cannot be less than zero"),
        ("runcount:5..2", "runcount range is reversed"),
    ] {
        assert_eq!(Query::parse(raw).unwrap_err().to_string(), message);
    }
    assert!(!Query::parse("report").unwrap().filters_activity());
}

#[test]
fn activity_sort_keys_parse_in_both_directions() {
    for (raw, sort) in [
        ("sort:recent-change", Sort::RecentChangeAsc),
        ("sort:rc-asc", Sort::RecentChangeAsc),
        ("sort:recent-change-desc", Sort::RecentChangeDesc),
        ("sort:rc-desc", Sort::RecentChangeDesc),
        ("sort:run-count", Sort::RunCountAsc),
        ("sort:run-count-desc", Sort::RunCountDesc),
        ("sort:runcount-desc", Sort::RunCountDesc),
    ] {
        assert_eq!(Query::parse(raw).unwrap().sort, sort, "{raw}");
    }
}

fn media(raw: &str) -> MediaFilter {
    let query = Query::parse(raw).unwrap();
    assert_eq!((query.media.len(), query.terms.len()), (1, 0), "{raw}");
    assert!(query.filters_media() && query.reads_files());
    query.media[0].clone()
}

#[test]
fn media_numbers_take_values_comparisons_and_ranges() {
    fn range(min: impl Into<Option<u64>>, max: impl Into<Option<u64>>) -> RangeFilter<u64> {
        RangeFilter {
            min: min.into(),
            max: max.into(),
        }
    }
    for (value, expected) in [
        ("1920", range(1920, 1920)),
        (">1000", range(1001, None)),
        (">=1920", range(1920, None)),
        ("<800", range(None, 799)),
        ("<=1080", range(None, 1080)),
        ("1000..2000", range(1000, 2000)),
        ("1000-2000", range(1000, 2000)),
    ] {
        let test = media(&format!("width:{value}")).test;
        assert_eq!(test, MediaTest::Width(expected.clone()), "{value}");
        let test = media(&format!("Height:{value}")).test;
        assert_eq!(test, MediaTest::Height(expected), "{value}");
    }
    for (value, expected) in [
        ("90", range(90, 90)),
        ("90s", range(90, 90)),
        ("5M", range(300, 300)),
        ("1h", range(3600, 3600)),
        ("1h30m", range(5400, 5400)),
        ("1h2m3s", range(3723, 3723)),
        ("3:30", range(210, 210)),
        ("1:02:03", range(3723, 3723)),
        ("90:00", range(5400, 5400)),
        (">5m", range(301, None)),
        ("<=30s", range(None, 30)),
        ("1m..10m", range(60, 600)),
        ("1:00-1:30", range(60, 90)),
    ] {
        let test = media(&format!("duration:{value}")).test;
        assert_eq!(test, MediaTest::Duration(expected), "{value}");
    }
    for (value, expected) in [
        // Within one percent.
        ("16:9", range(1_760_000, 1_795_554)),
        ("1.5", range(1_485_000, 1_515_000)),
        ("2.39:1", range(2_366_100, 2_413_900)),
        (">1.5", range(1_500_001, None)),
        ("<=1.0", range(None, 1_000_000)),
        (">=4:3", range(1_333_333, None)),
        ("1.3..1.8", range(1_300_000, 1_800_000)),
        ("4:3..16:9", range(1_333_333, 1_777_777)),
    ] {
        let test = media(&format!("aspect:{value}")).test;
        assert_eq!(test, MediaTest::Aspect(expected), "{value}");
    }
    let test = media("orientation:Portrait").test;
    assert_eq!(test, MediaTest::Orientation(Orientation::Portrait));
}

#[test]
fn media_filters_explain_values_they_do_not_understand() {
    for raw in [
        "width:",
        "width:wide",
        "width:>",
        "width:-5",
        "width:1.5",
        "width:2000..1000",
        "width:<0",
        "width:99999999999999999999",
        "!height:x",
        "aspect:",
        "aspect:0",
        "aspect:16:0",
        "aspect:0:9",
        "aspect:16:9:1",
        "aspect:inf",
        "aspect:1e3",
        "aspect:.",
        "aspect:2..1",
        "aspect:99999999",
        "orientation:",
        "orientation:up",
        "duration:",
        "duration:5x",
        "duration:m",
        "duration:30m1h",
        "duration:5m30",
        "duration:3:60",
        "duration:1:2:3:4",
        "duration:3:",
        "duration:10m..1m",
        "duration:99999999999999999h",
        "duration:999999999999999999:00:00",
        "artist:",
        "!album:",
        "title:\"open",
    ] {
        let error = Query::parse(raw).unwrap_err().0;
        assert!(!error.is_empty(), "{raw}");
        if !raw.contains('"') {
            let name = raw.trim_start_matches('!').split(':').next().unwrap();
            assert!(error.contains(name), "{raw}: {error}");
        }
    }
    let long = "x".repeat(MAX_CONTENT_LEN + 1);
    assert!(Query::parse(&format!("artist:{long}")).is_err());
    let error = Query::parse("width:wide").unwrap_err().0;
    assert_eq!(error, "invalid width: wide; try 1920, >=1080 or 1000..2000");
}

#[test]
fn media_texts_can_be_quoted_and_negated() {
    let artist = |text: &str| MediaTest::Artist(text.into());
    assert_eq!(media("artist:\"Miles Davis\"").test, artist("Miles Davis"));
    assert_eq!(media("artist:AC/DC").test, artist("AC/DC"));
    let excluded = media("!Artist:\"Miles Davis\"");
    assert_eq!(excluded.test, artist("Miles Davis"));
    assert!(excluded.negated && !media("artist:foo").negated);
    assert!(media("!width:>1920").negated);

    // Only files have metadata, so folders pass a negated filter alone.
    assert!(Query::parse("title:a !album:b").unwrap().require_file);
    assert!(!Query::parse("!album:b").unwrap().require_file);
    let several = Query::parse("width:>9 width:<99 report ext:png").unwrap();
    assert_eq!(several.media.len(), 2);
    assert_eq!(several.terms, [TextTerm::Substring("report".into())]);

    // Quoted, it is only text.
    for raw in ["\"artist:foo\"", "artist", ":artist", "\"!artist:foo\""] {
        let query = Query::parse(raw).unwrap();
        assert!(!query.filters_media(), "{raw}");
        assert_eq!(query.terms.len(), 1, "{raw}");
    }
    let literal = Query::parse("!\"artist:foo\"").unwrap();
    assert!(!literal.filters_media());
    let text = TextTerm::Substring("artist:foo".into());
    assert_eq!(literal.terms, [TextTerm::Not(Box::new(text))]);
}

#[test]
fn under_takes_full_folders_that_add_up() {
    let under = |raw: &str| Query::parse(raw).unwrap().under;
    assert_eq!(under("under:/home/me"), ["/home/me"]);
    assert_eq!(
        under("under:\"/a b/size:>1 !x|y*\""),
        ["/a b/size:>1 !x|y*"]
    );
    assert_eq!(under("UNDER://a/.//b/"), ["/a/b"]);
    assert_eq!(under("under:/"), ["/"]);
    for raw in [
        "under:",
        "under:docs",
        "under:./a",
        "under:~/a",
        "under:/a/../b",
    ] {
        let error = Query::parse(raw).unwrap_err().to_string();
        assert!(error.contains("full path"), "{raw}: {error}");
    }
    // Nothing that follows replaces or widens it, and it changes nothing else.
    let query = Query::parse("under:/a path:b under:/c parent:/d nopath: nocase:").unwrap();
    assert_eq!(query.under, ["/a", "/c"]);
    assert_eq!(query.path_filter.as_deref(), Some("b"));
    let query = Query::parse("under:/a report").unwrap();
    assert!(!query.match_path && !query.match_case && query.path_filter.is_none());
}
