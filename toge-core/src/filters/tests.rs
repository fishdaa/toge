use super::*;
use crate::query::{SearchMode, TextTerm};
use std::os::unix::fs::PermissionsExt;

fn filter(name: &str, macro_name: &str, query: &str) -> CustomFilter {
    CustomFilter {
        name: name.into(),
        macro_name: (!macro_name.is_empty()).then(|| macro_name.into()),
        query: query.into(),
    }
}

fn samples() -> Vec<CustomFilter> {
    vec![
        filter("Rust code", "rust", "ext:rs;toml;md"),
        filter("My work", "work", "rust: path:dev"),
        filter("Numbers", "num", r"regex: ^\d+$"),
        filter("Big files", "", "size:>100mb"),
    ]
}

fn expanded(text: &str) -> String {
    expand(text, &samples()).unwrap().into_owned()
}

fn store() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config/toge").join(FILE_NAME);
    (dir, path)
}

fn invalid(result: Result<Vec<CustomFilter>, SaveError>) -> Problems {
    match result {
        Err(SaveError::Invalid(problems)) => problems,
        other => panic!("{other:?}"),
    }
}

#[test]
fn macros_expand_alone_and_with_a_term() {
    assert_eq!(expanded("rust:"), "ext:rs;toml;md");
    assert_eq!(expanded("rust:parser"), "ext:rs;toml;md parser");
    assert_eq!(expanded("RUST: main"), "ext:rs;toml;md main");
    assert_eq!(
        expanded("a  rust:\"two words\" b"),
        "a  ext:rs;toml;md \"two words\" b"
    );
    assert_eq!(expanded("rust:!draft"), "ext:rs;toml;md !draft");
    // The attached term may be a filter or another macro.
    assert_eq!(expanded("rust:size:>1kb"), "ext:rs;toml;md size:>1kb");
    let query = parse("rust:parser", &samples()).unwrap();
    assert_eq!(query.ext.unwrap(), ["rs", "toml", "md"]);
    assert_eq!(query.terms, [TextTerm::Substring("parser".into())]);
}

#[test]
fn nested_macros_expand() {
    assert_eq!(expanded("work:"), "ext:rs;toml;md path:dev");
    assert_eq!(
        expanded("work:rust:x"),
        "ext:rs;toml;md path:dev ext:rs;toml;md x"
    );
}

#[test]
fn text_without_macros_is_returned_as_it_is() {
    for text in [
        "",
        "  two  words ",
        "http://example.com",
        ": :x a:b:c",
        "\"rust:\" x\"rust:\"",
        "path:\"rust:x y\"",
        "regex:rust:foo",
        "regex:^rust:",
        "content:rust:",
        "content:\"see rust: there\"",
        "artist:rust:",
        "!title:rust:x",
        "!rust:",
        "rust",
        "(rust:x)",
        "\"rust: open quote",
    ] {
        let result = expand(text, &samples()).unwrap();
        assert!(
            matches!(result, Cow::Borrowed(same) if same == text),
            "{text}"
        );
    }
}

#[test]
fn text_in_a_regular_expression_is_left_alone() {
    // A bare macro still filters, like audio: does, but a:b is an expression.
    assert_eq!(expanded("regex: rust:foo"), "regex: rust:foo");
    assert_eq!(
        expanded("regex: rust: ^main"),
        "regex: noregex: ext:rs;toml;md regex: ^main"
    );
    assert_eq!(
        expanded("regex: a:b noregex: rust:foo"),
        "regex: a:b noregex: ext:rs;toml;md foo"
    );
}

#[test]
fn a_filter_does_not_change_how_the_rest_is_read() {
    let query = parse("num: a.b", &samples()).unwrap();
    assert_eq!(
        query.terms,
        [
            TextTerm::Regex(r"^\d+$".into()),
            TextTerm::Substring("a.b".into())
        ]
    );
    let filters = [filter("Text", "text", "a.b")];
    let query = parse("fuzzy: text: reprot", &filters).unwrap();
    assert_eq!(query.mode, SearchMode::Fuzzy);
    assert_eq!(
        query.terms,
        [
            TextTerm::Substring("a.b".into()),
            TextTerm::Fuzzy("reprot".into())
        ]
    );
}

#[test]
fn cycles_and_deep_or_huge_expansions_fail() {
    let cycle = [
        filter("One", "a", "b:"),
        filter("Two", "b", "x c:y"),
        filter("Three", "c", "a:"),
        filter("Self", "me", "me:"),
    ];
    let error = expand("z a:", &cycle).unwrap_err().0;
    assert!(error.contains("a: → b: → c: → a:"), "{error}");
    assert!(expand("me:", &cycle).unwrap_err().0.contains("me: → me:"));
    // Repeating a macro is not a cycle, however long the word.
    let filters = [filter("X", "x", "y")];
    assert!(expand(&"x:".repeat(5_000), &filters).is_ok());

    let chain = |length: usize, uses: usize| -> Vec<CustomFilter> {
        (0..length)
            .map(|n| {
                let query = format!("m{}: ", n + 1).repeat(uses);
                filter(&format!("F{n}"), &format!("m{n}"), &query)
            })
            .chain([filter("End", &format!("m{length}"), "end")])
            .collect()
    };
    assert_eq!(expand("m0:", &chain(7, 1)).unwrap().trim(), "end");
    assert!(expand("m0:", &chain(8, 1)).unwrap_err().0.contains("deep"));
    // 20^7 words if nothing stopped it.
    assert!(expand("m0:", &chain(7, 20)).unwrap_err().0.contains("long"));
}

#[test]
fn filters_apply_by_name_or_macro_before_the_search() {
    let filters = samples();
    let apply = |text: &str, names: &[&str]| {
        let names: Vec<_> = names.iter().map(|&name| name.to_string()).collect();
        apply(text, &names, &filters)
    };
    assert_eq!(
        apply("sort:name-asc rust:x", &["big FILES"]).unwrap(),
        "size:>100mb sort:name-asc ext:rs;toml;md x"
    );
    assert_eq!(apply("", &["rust"]).unwrap(), "ext:rs;toml;md");
    assert_eq!(
        apply("a.b", &["num:", "Big files"]).unwrap(),
        r"regex: ^\d+$ noregex: size:>100mb a.b"
    );
    let error = apply("x", &["missing"]).unwrap_err().0;
    assert!(error.contains("missing"), "{error}");
}

#[test]
fn built_in_names_are_never_macros() {
    let (_dir, path) = store();
    for name in [
        "ext",
        "path",
        "parent",
        "size",
        "dm",
        "dc",
        "da",
        "rc",
        "runcount",
        "content",
        "regex",
        "fuzzy",
        "dupe",
        "sizedupe",
        "sort",
        "file",
        "folder",
        "case",
        "nocase",
        "ww",
        "noww",
        "audio",
        "zip",
        "depth",
        "under",
        "attrib",
        "width",
        "height",
        "aspect",
        "orientation",
        "duration",
        "artist",
        "album",
        "title",
    ] {
        assert!(is_builtin(name), "{name}");
        let problems = invalid(save_filter(&path, None, &filter("Mine", name, "x")));
        assert!(problems.macro_name.unwrap().contains("built-in"), "{name}");
    }
    // Also not when a later version makes one of an existing macro.
    let filters = [filter("Old", "audio", "hijacked")];
    assert_eq!(expand("audio:x", &filters).unwrap(), "audio:x");
    assert!(!path.exists());
}

#[test]
fn words_that_could_be_macros_are_recognized() {
    for text in ["rust:", "a b-c:d", "RUST:x"] {
        assert!(may_use_macros(text), "{text}");
    }
    for text in ["", "rust", "ext:rs", "\"rust:\"", "regex:a:b", "é:x", ":x"] {
        assert!(!may_use_macros(text), "{text}");
    }
}

#[test]
fn filters_round_trip_privately() {
    let (_dir, path) = store();
    assert_eq!(FilterFile::load(&path), FilterFile::default());
    let odd = filter(
        "Quo\"ted \\ été #1",
        "odd_1-x",
        r#"regex:"^a\t b\.pdf$" # not a comment = 'x'"#,
    );
    save_filter(&path, None, &odd).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    // Spaces and the macro's colon are only a matter of typing.
    let all = save_filter(&path, None, &filter(" Rust ", " rust: ", " ext:rs ")).unwrap();
    assert_eq!(all, [odd, filter("Rust", "rust", "ext:rs")]);
    let file = FilterFile::load(&path);
    assert_eq!((file.filters, file.problems.len()), (all, 0));
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // No temporary files are left behind.
    assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn control_characters_survive_the_file_format() {
    for text in ["a\nb\r\t\u{8}\u{1f}\u{7f}", "\\u0041", "é\u{1F600}"] {
        assert_eq!(parse_toml_string(&format_toml_string(text)).unwrap(), text);
    }
    assert_eq!(
        parse_toml_string(r#""\u00e9\U0001F600" # x"#).unwrap(),
        "é😀"
    );
    for bad in [
        "",
        "x",
        "\"open",
        "'open",
        r#""\q""#,
        r#""\ud800""#,
        "\"a\" b",
    ] {
        assert_eq!(parse_toml_string(bad), None, "{bad}");
    }
}

#[test]
fn invalid_filters_are_refused_field_by_field() {
    let (_dir, path) = store();
    save_filter(&path, None, &filter("Rust", "rust", "ext:rs")).unwrap();
    let before = fs::read(&path).unwrap();
    let problems = invalid(save_filter(&path, None, &filter(" ", "Bad!", " ")));
    assert!(problems.name.is_some() && problems.macro_name.is_some() && problems.query.is_some());
    let problems = invalid(save_filter(&path, None, &filter("RUST", "rust", "ext:rs")));
    assert!(problems.name.unwrap().contains("Rust"));
    assert!(problems.macro_name.unwrap().contains("Rust"));
    for query in ["size:huge-ish", "\"open", "regex:(", "self:", "ext:"] {
        let problems = invalid(save_filter(&path, None, &filter("New", "self", query)));
        assert!(problems.query.is_some(), "{query}");
    }
    let long = filter(&"é".repeat(MAX_NAME + 1), &"a".repeat(MAX_MACRO + 1), "x");
    let problems = invalid(save_filter(&path, None, &long));
    assert!(problems.name.is_some() && problems.macro_name.is_some());
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn editing_keeps_the_place_and_never_breaks_other_filters() {
    let (_dir, path) = store();
    save_filter(&path, None, &filter("Rust", "rust", "ext:rs")).unwrap();
    save_filter(&path, None, &filter("Work", "work", "rust: path:dev")).unwrap();
    // Its own name and macro are free for the filter being edited.
    let all = save_filter(&path, Some("Rust"), &filter("rust", "rust", "ext:rs;toml")).unwrap();
    assert_eq!(all[0], filter("rust", "rust", "ext:rs;toml"));
    let problems = invalid(save_filter(
        &path,
        Some("rust"),
        &filter("rust", "rust", "work:"),
    ));
    assert!(problems.query.unwrap().contains("uses itself"));
    for result in [
        save_filter(&path, Some("rust"), &filter("rust", "rs", "ext:rs")),
        remove_filter(&path, "rust"),
    ] {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("“Work” uses rust:"), "{error}");
    }
    assert_eq!(remove_filter(&path, "WORK").unwrap().len(), 1);
    assert_eq!(remove_filter(&path, "missing").unwrap().len(), 1);
    assert!(remove_filter(&path, "rust").unwrap().is_empty());
    assert_eq!(FilterFile::load(&path), FilterFile::default());
}

#[test]
fn an_edit_of_a_deleted_filter_does_not_bring_it_back() {
    let (_dir, path) = store();
    save_filter(&path, None, &filter("Rust", "rust", "ext:rs")).unwrap();
    save_filter(&path, None, &filter("Work", "work", "path:dev")).unwrap();
    remove_filter(&path, "Rust").unwrap();
    let before = fs::read(&path).unwrap();
    // Neither under its old name nor under a new one.
    for name in ["Rust", "Renamed"] {
        let edit = filter(name, "rust", "ext:rs;toml");
        match save_filter(&path, Some("Rust"), &edit) {
            Err(SaveError::Refused(message)) => {
                assert!(message.contains("“Rust” no longer exists"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(fs::read(&path).unwrap(), before);
}

#[test]
fn an_edit_that_nests_other_filters_too_deep_is_refused() {
    let (_dir, path) = store();
    for n in 0..8 {
        let query = if n == 0 {
            "x".to_string()
        } else {
            format!("m{}:", n - 1)
        };
        save_filter(
            &path,
            None,
            &filter(&format!("F{n}"), &format!("m{n}"), &query),
        )
        .unwrap();
    }
    save_filter(&path, None, &filter("Leaf", "leaf", "y")).unwrap();
    let edit = filter("F0", "m0", "leaf:");
    let problems = invalid(save_filter(&path, Some("F0"), &edit));
    assert!(problems.query.unwrap().contains("“F7” would stop working"));
}

#[test]
fn hand_written_files_load() {
    let file = FilterFile::parse(
        "# mine\r\n\r\n [[ filter ]] # first\r\nquery = 'regex: \\d+' # digits\r\nname=\"Digits\"\r\n\
         [[filter]]\nname = \"PDF\"\nmacro_name = \"\"\nquery = \"ext:pdf\"\n",
    );
    assert_eq!(file.problems, Vec::<String>::new());
    assert_eq!(
        file.filters,
        [
            filter("Digits", "", r"regex: \d+"),
            filter("PDF", "", "ext:pdf")
        ]
    );
}

#[test]
fn damaged_files_keep_their_good_filters_and_are_never_overwritten() {
    let (_dir, path) = store();
    let good = "[[filter]]\nname = \"Rust\"\nmacro_name = \"rust\"\nquery = \"ext:rs\"\n";
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for bad in [
        "name = \"orphan\"",
        "[[filter]]\nname = unquoted",
        "[[filter]]\nname = \"a\" trailing\nquery = \"x\"",
        "[[filter]]\nname = \"b\"\nquery = \"x\"\ncolor = \"red\"",
        "[[filter]]\nname = \"c\"\nname = \"d\"\nquery = \"x\"",
        "[[filter]]\nname = \"rust\"\nquery = \"x\"",
        "[[filter]]\nname = \"e\"\nmacro_name = \"ext\"\nquery = \"x\"",
        "[[filter]]\nname = \"no query\"",
        "[other]\nname = \"f\"",
        "nonsense",
    ] {
        let text = format!("{good}{bad}\n");
        fs::write(&path, &text).unwrap();
        let file = FilterFile::load(&path);
        assert_eq!(file.filters[0], filter("Rust", "rust", "ext:rs"), "{bad}");
        assert!(file.problem().unwrap().starts_with(FILE_NAME), "{bad}");
        assert_eq!(expand("rust:", &file.filters).unwrap(), "ext:rs");
        for result in [
            save_filter(&path, None, &filter("New", "", "x")),
            remove_filter(&path, "Rust"),
        ] {
            assert!(matches!(result, Err(SaveError::Refused(_))), "{bad}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
    // Not even text.
    fs::write(&path, [0xff, 0xfe]).unwrap();
    assert!(FilterFile::load(&path).problem().is_some());
    assert!(save_filter(&path, None, &filter("New", "", "x")).is_err());
    assert_eq!(fs::read(&path).unwrap(), [0xff, 0xfe]);
}

#[test]
fn an_open_quote_in_a_filter_does_not_swallow_the_search() {
    let filters = [filter("Open", "open", "\"a")];
    let error = expand("open: b", &filters).unwrap_err().0;
    assert!(error.contains("unclosed quote"), "{error}");
}
