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
