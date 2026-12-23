use super::*;

fn args(args: &[&str]) -> Vec<String> {
    args.iter().map(ToString::to_string).collect()
}

#[test]
fn only_update_with_check_is_the_command() {
    assert_eq!(requested(&args(&["update", "--check"])), Some(false));
    assert_eq!(requested(&args(&["update", "-check"])), Some(false));
    assert_eq!(
        requested(&args(&["update", "--check", "--json"])),
        Some(true)
    );
    assert_eq!(
        requested(&args(&["update", "--json", "--check"])),
        Some(true)
    );
    for search in [
        &[][..],
        &["update"],
        &["update", "--json"],
        &["update", "check"],
        &["update", "--check", "notes"],
        &["--", "update"],
        &["--", "update", "--check"],
        &["--json", "update", "--check"],
    ] {
        assert_eq!(requested(&args(search)), None, "{search:?}");
    }
}

#[test]
fn versions_are_ordered_by_precedence() {
    let ordered = [
        "0.2.5",
        "0.2.10",
        "v0.3.0-alpha",
        "0.3.0-alpha.1",
        "0.3.0-beta.2",
        "0.3.0-beta.11",
        "0.3.0-rc.1",
        "v0.3.0",
        "0.10.0",
        "1.0.0",
    ]
    .map(|text| Version::parse(text).unwrap());
    assert!(ordered.is_sorted_by(|a, b| a < b), "{ordered:?}");
    assert_eq!(Version::parse("v1.2.3+a.5"), Version::parse("1.2.3"));
    assert!(Version::parse(env!("CARGO_PKG_VERSION")).is_some());
    for invalid in [
        "",
        "v",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "+1.2.3",
        "1..3",
        "1.2.3-",
        "1.2.3-a b",
        "1.2.3+\x1b",
    ] {
        assert_eq!(Version::parse(invalid), None, "{invalid:?}");
    }
}

#[test]
fn outcome_compares_and_links_the_release() {
    let check = |tag: &str| Outcome::new("0.3.0", &format!("{{\"tag_name\": \"{tag}\"}}"));
    let newer = check("v0.3.1").unwrap();
    assert!(newer.update_available);
    assert_eq!(
        newer.render_text(),
        "Toge 0.3.1 is available (you have 0.3.0): \
         https://github.com/fishdaa/toge/releases/tag/v0.3.1\n"
    );
    assert_eq!(
        newer.render_json(),
        "{\"current\":\"0.3.0\",\"latest\":\"0.3.1\",\"update_available\":true,\
         \"url\":\"https://github.com/fishdaa/toge/releases/tag/v0.3.1\"}\n"
    );
    for tag in ["v0.3.0", "v0.2.9", "v0.3.0-rc.1"] {
        let outcome = check(tag).unwrap();
        assert!(!outcome.update_available, "{tag}");
        assert!(outcome.render_text().contains("0.3.0 is up to date"));
    }
    assert!(check("nightly").is_err());
    assert!(Outcome::new("0.3.0", "{\"message\":\"Not Found\"}").is_err());
    assert!(Outcome::new("0.3.0", "<html>").is_err());
}

#[test]
fn only_a_top_level_field_counts() {
    let json = r#"{
        "body": "\"tag_name\": \"v9.9.9\" {[ \\",
        "author": {"tag_name": "nested"},
        "assets": ["tag_name", {"tag_name": "nested"}],
        "name": "tag_name", "id": 5, "draft": false,
        "tag_name" : "v1.0.0"
    }"#;
    assert_eq!(top_level_string(json, "tag_name"), Ok(Some("v1.0.0")));
    assert_eq!(top_level_string(json, "missing"), Ok(None));
    for other in [
        "{\"tag_name\":null,\"a\":\"b\"}",
        "[\"tag_name\"]",
        "{}",
        "1",
    ] {
        assert_eq!(top_level_string(other, "tag_name"), Ok(None), "{other}");
    }
}

#[test]
fn truncated_responses_are_rejected() {
    let json = r#"{"tag_name":"v9.9.9","name":"a \u00e9\n","assets":[{"id":-1.5e+3},[],{}],"draft":false}"#;
    assert!(Outcome::new("0.3.0", json).unwrap().update_available);
    for end in 0..json.len() {
        let truncated = &json[..end];
        assert_eq!(
            Outcome::new("0.3.0", truncated),
            Err("GitHub's response is incomplete or malformed".into()),
            "{truncated}"
        );
    }
}

#[test]
fn malformed_json_is_rejected() {
    for rest in [
        "",
        ",}",
        "}}",
        "} x",
        "]",
        ",\"a\"}",
        ",\"a\":}",
        ",\"a\":[1,]}",
        ",\"a\":[1 2]}",
        ",\"a\":01}",
        ",\"a\":1.}",
        ",\"a\":-}",
        ",\"a\":nul}",
        ",\"a\":\"\\x\"}",
        ",\"a\":\"\\u12g4\"}",
        ",\"a\":\"\n\"}",
        ",a:1}",
    ] {
        let json = format!("{{\"tag_name\":\"v1.0.0\"{rest}");
        assert_eq!(
            top_level_string(&json, "tag_name"),
            Err(Malformed),
            "{json}"
        );
    }
    let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
    assert_eq!(top_level_string(&nested(MAX_JSON_DEPTH), "a"), Ok(None));
    assert_eq!(top_level_string(&nested(100_000), "a"), Err(Malformed));
}
