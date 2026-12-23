use super::*;
use std::io::Write;
use std::path::Path;

#[test]
fn test_default_config_values() {
    let cfg = Config::default_config();
    let expected_home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from));
    match expected_home {
        Some(home) => assert_eq!(cfg.roots, vec![home]),
        None => assert!(cfg.roots.is_empty()),
    }
    assert_eq!(cfg.operator_precedence, OperatorOrder::OrAnd);
    assert!(cfg.index_size);
    assert!(!cfg.index_date_created);
    assert!(!cfg.exclude_hidden);
}

#[test]
fn test_load_config_from_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut f = std::fs::File::create(&path).unwrap();
    f.write_all(
        br#"
[index]
size = true
date_modified = true

[roots]
include = ["/home", "/data"]
exclude_fstypes = ["tmpfs", "nfs4"]

[exclude]
hidden_files = true
patterns = ["*.tmp"]
folders = ["**/node_modules"]

# Removed options are still accepted so older configs keep loading.
[polling]
interval_secs = 60
"#,
    )
    .unwrap();

    let cfg = Config::load(&path).unwrap();
    assert!(cfg.index_size);
    assert!(cfg.index_date_modified);
    assert!(cfg.exclude_hidden);
    assert_eq!(cfg.roots, vec![Path::new("/home"), Path::new("/data")]);
    assert!(cfg.exclude_patterns.contains(&"*.tmp".to_string()));
    assert!(cfg.exclude_folders.contains(&"**/node_modules".to_string()));
}

#[test]
fn test_load_missing_config_falls_back_to_defaults() {
    let cfg = Config::load(Path::new("/nonexistent/needle/config.toml")).unwrap();
    assert_eq!(cfg, Config::default_config());
}

#[test]
fn legacy_keyboard_sections_are_ignored_and_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    // Keyboard sections sit between real ones, and include values the old parser rejected.
    std::fs::write(
        &path,
        r#"
[index]
size = false
date_modified = true
operator_precedence = and_or

[keyboard]
new_window_hotkey = "Ctrl+N"
show_window_hotkey = ""
toggle_window_hotkey = unquoted

[roots]
auto_detect = false
include = ["/home", "/data"]

[keyboard.shortcuts]
global = ["window.open_options|Ctrl+Comma"]
search_edit = ["no-separator"]
result_list = [
    "result.open|Enter",
]

[keyboard.shortcuts.global]
size = true
include = ["/wrong"]

[exclude]
hidden_files = true
patterns = ["*.tmp"]
folders = ["**/node_modules"]
include_only = ["*.rs"]
"#,
    )
    .unwrap();

    let cfg = Config::load(&path).unwrap();
    let expected = Config {
        roots: vec![PathBuf::from("/home"), PathBuf::from("/data")],
        exclude_hidden: true,
        exclude_patterns: vec!["*.tmp".to_string()],
        exclude_folders: vec!["**/node_modules".to_string()],
        include_only: vec!["*.rs".to_string()],
        index_size: false,
        index_date_modified: true,
        operator_precedence: OperatorOrder::AndOr,
        ..Config::default_config()
    };
    assert_eq!(cfg, expected);

    cfg.save(&path).unwrap();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(!saved.contains("keyboard"), "{saved}");
    assert!(!saved.contains("hotkey"), "{saved}");
    assert_eq!(Config::load(&path).unwrap(), expected);
}

#[test]
fn config_round_trips_special_characters_in_roots_and_excludes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = Config::default_config();
    cfg.roots = vec![
        PathBuf::from("/tmp/a,b#c"),
        PathBuf::from(r#"/tmp/quote"and\slash"#),
    ];
    cfg.exclude_folders = vec!["foo#bar".to_string(), "one,two".to_string()];
    cfg.save(&path).unwrap();

    let loaded = Config::load(&path).unwrap();
    assert_eq!(loaded.roots, cfg.roots);
    assert_eq!(loaded.exclude_folders, cfg.exclude_folders);
}

#[test]
fn folder_sizes_are_opt_in_and_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let mut cfg = Config::default_config();
    assert!(!cfg.index_folder_sizes);
    assert!(cfg.to_toml().contains("\nfolder_sizes = false\n"));
    cfg.index_folder_sizes = true;
    cfg.save(&path).unwrap();
    assert_eq!(Config::load(&path).unwrap(), cfg);
    for (text, expected) in [
        ("[index]\nfolder_sizes = true\n", true),
        ("[index]\nindex_folder_sizes = true\n", true),
        ("[index]\nsize = true\n", false),
    ] {
        assert_eq!(Config::parse(text).unwrap().index_folder_sizes, expected);
    }
}
