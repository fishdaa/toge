//! Checks the built binary under its own name and under its former one.

use std::path::Path;
use std::process::Command;

fn stdout(program: &Path, arg: &str) -> String {
    let output = Command::new(program).arg(arg).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn version_and_help_work_directly_and_through_the_compatibility_symlink() {
    let binary = Path::new(env!("CARGO_BIN_EXE_toge-ui"));
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("toge-slint");
    std::os::unix::fs::symlink(binary, &link).unwrap();
    for program in [binary, &link] {
        assert_eq!(
            stdout(program, "--version"),
            format!("toge-ui {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert!(stdout(program, "--help").contains("Usage: toge-ui [--new-window"));
    }
}

#[test]
fn unusable_arguments_are_explained_without_opening_a_window() {
    let missing = tempfile::tempdir().unwrap().path().join("gone");
    let missing = missing.to_str().unwrap();
    for (args, reason) in [
        (&["--query"][..], "Usage: toge-ui"),
        (&["--in-folder", missing], "Could not open"),
        (&["--query", "a", "--query", "b"], "Usage: toge-ui"),
        (&["--search-provider", "--query", "a"], "Usage: toge-ui"),
        (&["--bogus"], "Usage: toge-ui"),
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_toge-ui"))
            .args(args)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(reason),
            "{args:?}: {output:?}"
        );
    }
}
