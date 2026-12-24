//! CLI display and export integration tests using a real toged instance.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;
use toge_core::ipc::{Request, Response};

fn test_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("toge-cli-test-{}-{}", std::process::id(), name))
}

fn socket_path(name: &str) -> PathBuf {
    test_dir(name).join("state").join("toged.sock")
}

fn needled_binary() -> PathBuf {
    sibling_binary("toged")
}

fn ndl_binary() -> PathBuf {
    std::env::var_os("CARGO_BIN_EXE_toge").map_or_else(|| sibling_binary("toge"), PathBuf::from)
}

fn sibling_binary(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("current exe");
    exe.parent()
        .and_then(Path::parent)
        .expect("target debug dir")
        .join(name)
}

fn spawn_needled(args: &[&str]) -> Child {
    Command::new(needled_binary())
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("failed to spawn toged")
}

fn wait_for_socket(path: &Path, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if path.exists() {
            return true;
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

fn run_ndl(socket: &Path, args: &[&str]) -> std::process::Output {
    Command::new(ndl_binary())
        .env("TOGE_SOCKET", socket)
        .args(args)
        .output()
        .expect("failed to run toge")
}

fn wait_for_ready(sock: &Path, timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if let Ok(mut s) = UnixStream::connect(sock) {
            send_request(&mut s, &Request::Status);
            match read_response(&mut s) {
                Response::Status(st) if st.status == toge_core::ipc::DaemonStatus::Ready => {
                    return true;
                }
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    false
}

fn send_request(stream: &mut UnixStream, req: &Request) {
    let bytes = req.encode();
    stream
        .write_all(&(bytes.len() as u64).to_le_bytes())
        .unwrap();
    stream.write_all(&bytes).unwrap();
    stream.flush().unwrap();
}

fn read_response(stream: &mut UnixStream) -> Response {
    let mut len_buf = [0u8; 8];
    stream.read_exact(&mut len_buf).unwrap();
    let len = usize::try_from(u64::from_le_bytes(len_buf)).unwrap();
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf).unwrap();
    Response::decode(&buf).unwrap()
}

fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let dir = test_dir(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();

    let state = dir.join("state");
    fs::create_dir_all(&state).unwrap();

    let root = dir.join("root");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("foo.txt"), "hello").unwrap();
    fs::write(root.join("food.txt"), "world!").unwrap();

    let cfg = dir.join("config.toml");
    let contents = format!(
        r#"
[roots]
include = ["{}"]

[index]
size = true
"#,
        root.display()
    );
    fs::write(&cfg, contents).unwrap();
    (dir, state, cfg, root)
}

fn cleanup(dir: &PathBuf, child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_dir_all(dir);
}

fn uds_available(name: &str) -> bool {
    let dir = test_dir(&format!("probe-{name}"));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("probe.sock");
    let available = UnixListener::bind(&sock).is_ok();
    let _ = fs::remove_dir_all(&dir);
    available
}

#[test]
fn ndl_status_recovers_from_stale_socket_by_starting_daemon() {
    if !uds_available("stale-socket") {
        return;
    }

    let dir = test_dir("stale-socket");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("toged.sock");

    let listener = UnixListener::bind(&sock).unwrap();
    drop(listener);
    assert!(sock.exists(), "expected stale socket file");

    let output = Command::new(ndl_binary())
        .env("HOME", &dir)
        .env("TOGE_SOCKET", &sock)
        .args(["-status"])
        .output()
        .expect("failed to run toge");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("status:"), "unexpected stdout: {stdout}");

    let mut stream = UnixStream::connect(&sock).unwrap();
    send_request(&mut stream, &Request::Quit);
    let _ = read_response(&mut stream);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ndl_csv_output_has_header_and_crlf() {
    if !uds_available("csv") {
        return;
    }
    let (dir, state, cfg, root) = setup("csv");
    let sock = socket_path("csv");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);

    assert!(wait_for_socket(&sock, 2_000), "socket not created");
    assert!(wait_for_ready(&sock, 5_000), "daemon not ready");

    let output = run_ndl(&sock, &["-csv", "foo"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.starts_with("Name\r\n"));
    assert!(stdout.contains(&format!("\"{}\"", root.join("foo.txt").display())));

    cleanup(&dir, &mut child);
}

#[test]
fn ndl_csv_no_header_omits_header() {
    if !uds_available("csv-no-header") {
        return;
    }
    let (dir, state, cfg, root) = setup("csv-no-header");
    let sock = socket_path("csv-no-header");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);

    assert!(wait_for_socket(&sock, 2_000), "socket not created");
    assert!(wait_for_ready(&sock, 5_000), "daemon not ready");

    let output = run_ndl(&sock, &["-csv", "-no-header", "foo.txt"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(!stdout.contains("Name\r\n"));
    assert_eq!(
        stdout,
        format!("\"{}\"\r\n", root.join("foo.txt").display())
    );

    cleanup(&dir, &mut child);
}

#[test]
fn ndl_get_result_count_prints_number_only() {
    if !uds_available("count") {
        return;
    }
    let (dir, state, cfg, _root) = setup("count");
    let sock = socket_path("count");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);

    assert!(wait_for_socket(&sock, 2_000), "socket not created");
    assert!(wait_for_ready(&sock, 5_000), "daemon not ready");

    let output = run_ndl(&sock, &["-get-result-count", "foo"]);
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(stdout.parse::<usize>().is_ok());
    assert_eq!(stdout, "2");

    cleanup(&dir, &mut child);
}

#[test]
fn ndl_get_total_size_prints_number_only() {
    if !uds_available("total-size") {
        return;
    }
    let (dir, state, cfg, _root) = setup("total-size");
    let sock = socket_path("total-size");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);

    assert!(wait_for_socket(&sock, 2_000), "socket not created");
    assert!(wait_for_ready(&sock, 5_000), "daemon not ready");

    let output = run_ndl(&sock, &["-get-total-size", "foo"]);
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    assert!(stdout.parse::<u64>().is_ok());
    assert_eq!(stdout, "11");

    cleanup(&dir, &mut child);
}

#[test]
fn ndl_export_csv_creates_file() {
    if !uds_available("export") {
        return;
    }
    let (dir, state, cfg, _root) = setup("export");
    let sock = socket_path("export");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);

    assert!(wait_for_socket(&sock, 2_000), "socket not created");
    assert!(wait_for_ready(&sock, 5_000), "daemon not ready");

    let path = dir.join("out.csv");
    let path_str = path.to_str().unwrap();
    let output = run_ndl(&sock, &["-export-csv", path_str, "foo"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(path.exists());

    cleanup(&dir, &mut child);
}

#[test]
fn streaming_cli_matches_sorted_output_and_exports_multiple_batches() {
    if !uds_available("stream") {
        return;
    }
    let (dir, state, cfg, root) = setup("stream");
    for i in 0..300 {
        fs::write(root.join(format!("file-{i:04}.txt")), "abc").unwrap();
    }
    let sock = socket_path("stream");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);
    assert!(wait_for_ready(&sock, 10_000));
    let normal = run_ndl(&sock, &["--csv", "--sort", "name-asc", "file-"]);
    let streamed = run_ndl(&sock, &["--stream", "--csv", "--sort", "name-asc", "file-"]);
    assert!(
        normal.status.success(),
        "{}",
        String::from_utf8_lossy(&normal.stderr)
    );
    assert!(
        streamed.status.success(),
        "{}",
        String::from_utf8_lossy(&streamed.stderr)
    );
    assert_eq!(normal.stdout, streamed.stdout);
    assert_eq!(
        String::from_utf8_lossy(&streamed.stdout)
            .matches("Name\r\n")
            .count(),
        1
    );
    let limited = run_ndl(
        &sock,
        &[
            "--stream",
            "--sort",
            "name-asc",
            "--offset",
            "10",
            "--max-results",
            "3",
            "file-",
        ],
    );
    assert!(limited.status.success());
    assert_eq!(String::from_utf8_lossy(&limited.stdout).lines().count(), 3);
    assert!(String::from_utf8_lossy(&limited.stdout).contains("file-0010.txt"));
    let count = run_ndl(&sock, &["--stream", "--get-result-count", "file-"]);
    assert!(count.status.success());
    assert_eq!(String::from_utf8_lossy(&count.stdout).trim(), "300");
    let size = run_ndl(&sock, &["--stream", "--get-total-size", "file-"]);
    assert!(size.status.success());
    assert_eq!(String::from_utf8_lossy(&size.stdout).trim(), "900");
    let export = dir.join("stream.csv");
    let output = run_ndl(
        &sock,
        &[
            "--stream",
            "--sort",
            "name-asc",
            "--export-csv",
            export.to_str().unwrap(),
            "file-",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&export).unwrap(), normal.stdout);
    let failed = run_ndl(
        &sock,
        &[
            "--stream",
            "--export-csv",
            export.to_str().unwrap(),
            "regex:(",
        ],
    );
    assert!(!failed.status.success());
    assert_eq!(
        fs::read(&export).unwrap(),
        normal.stdout,
        "failed stream replaced completed export"
    );
    assert!(!fs::read_dir(&dir).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")
    }));
    let empty = run_ndl(
        &sock,
        &[
            "--stream",
            "--csv",
            "--hide-empty-search-results",
            "no-match",
        ],
    );
    assert!(empty.status.success());
    assert!(empty.stdout.is_empty());
    let missing = run_ndl(&sock, &["--stream", "--no-result-error", "no-match"]);
    assert_eq!(missing.status.code(), Some(9));
    cleanup(&dir, &mut child);
}

#[test]
fn ndl_json_output_and_status_are_machine_readable() {
    if !uds_available("json") {
        return;
    }
    let (dir, state, cfg, root) = setup("json");
    fs::write(root.join("-dash.txt"), "x").unwrap();
    let sock = socket_path("json");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);

    assert!(wait_for_socket(&sock, 2_000), "socket not created");
    assert!(wait_for_ready(&sock, 5_000), "daemon not ready");

    let output = run_ndl(&sock, &["--json", "--no-wait", "sort:name-asc", "foo"]);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "unexpected stdout: {stdout}");
    assert_eq!(
        lines[0],
        format!(
            "{{\"path\":\"{}\",\"name\":\"foo.txt\",\"parent\":\"{}\",\"ext\":\"txt\",\"is_dir\":false,\"size\":5,",
            root.join("foo.txt").display(),
            root.display()
        ) + &lines[0][lines[0].find("\"modified\"").unwrap()..]
    );
    assert!(lines[1].contains("\"name\":\"food.txt\""));

    let streamed = run_ndl(&sock, &["--json", "--stream", "food"]);
    assert!(streamed.status.success());
    assert!(String::from_utf8_lossy(&streamed.stdout).contains("\"name\":\"food.txt\""));

    let dashed = run_ndl(&sock, &["--json", "--", "-dash"]);
    assert!(
        dashed.status.success(),
        "{}",
        String::from_utf8_lossy(&dashed.stderr)
    );
    assert!(String::from_utf8_lossy(&dashed.stdout).contains("\"name\":\"-dash.txt\""));

    let status = run_ndl(&sock, &["--status", "--json"]);
    assert!(status.status.success());
    let status = String::from_utf8_lossy(&status.stdout);
    assert!(
        status.starts_with("{\"status\":\"ready\",\"ready\":true,"),
        "{status}"
    );

    cleanup(&dir, &mut child);
}

/// Run `toge doctor` away from the user's own files and session bus.
fn run_doctor(dir: &Path, sock: &Path, args: &[&str]) -> (Option<i32>, String) {
    let output = Command::new(ndl_binary())
        .env("HOME", dir)
        .env("XDG_CONFIG_HOME", dir.join("config-home"))
        .env("XDG_STATE_HOME", dir.join("state-home"))
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .env("TOGE_SOCKET", sock)
        .arg("doctor")
        .args(args)
        .output()
        .expect("failed to run toge doctor");
    (
        output.status.code(),
        String::from_utf8(output.stdout).unwrap(),
    )
}

#[test]
fn doctor_reports_a_stopped_daemon_without_starting_it() {
    let dir = test_dir("doctor-down");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("config-home/toge")).unwrap();
    fs::write(
        dir.join("config-home/toge/config.toml"),
        "[index]\nsize = maybe\n",
    )
    .unwrap();
    let sock = dir.join("toged.sock");

    let (code, text) = run_doctor(&dir, &sock, &[]);
    assert_eq!(code, Some(1), "{text}");
    assert!(text.contains("not running (no socket)"), "{text}");
    assert!(text.contains("config.toml (invalid)"), "{text}");
    assert!(text.contains("[error] toged is not running"), "{text}");

    let (code, json) = run_doctor(&dir, &sock, &["--json"]);
    assert_eq!(code, Some(1), "{json}");
    assert_eq!(json.lines().count(), 1, "{json}");
    assert!(json.contains("\"reachable\":false"), "{json}");
    assert!(json.contains("\"valid\":false"), "{json}");
    assert!(!sock.exists(), "doctor started the daemon");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn doctor_and_power_queries_work_against_a_running_daemon() {
    if !uds_available("doctor-up") {
        return;
    }
    let (dir, state, cfg, root) = setup("doctor-up");
    fs::create_dir(root.join("copy")).unwrap();
    fs::write(root.join("copy/foo.txt"), "HELLO").unwrap();
    fs::write(root.join("quarterly report.txt"), vec![b'x'; 9000]).unwrap();
    let mut config = fs::read_to_string(&cfg).unwrap();
    config.push_str("folder_sizes = true\n");
    fs::write(&cfg, config).unwrap();
    let sock = socket_path("doctor-up");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);
    assert!(wait_for_ready(&sock, 10_000), "daemon not ready");

    // The paths come from the running daemon's command line, not the defaults.
    let (code, text) = run_doctor(&dir, &sock, &[]);
    assert_eq!(code, Some(0), "{text}");
    assert!(
        text.contains(&format!("running (pid {})", child.id())),
        "{text}"
    );
    assert!(text.contains("Entries:      5"), "{text}");
    assert!(
        text.contains(&format!("{} (valid)", cfg.display())),
        "{text}"
    );
    assert!(
        text.contains(&state.join("index.bin").display().to_string()),
        "{text}"
    );
    assert!(text.contains("folder_sizes on"), "{text}");
    assert!(text.contains(&root.display().to_string()), "{text}");

    let (code, json) = run_doctor(&dir, &sock, &["--json"]);
    assert_eq!(code, Some(0), "{json}");
    for expected in [
        "\"ok\":true",
        "\"reachable\":true",
        "\"ready\":true",
        "\"entries\":5",
        "\"degraded\":false",
        "\"valid\":true",
    ] {
        assert!(json.contains(expected), "{expected} not in {json}");
    }

    let paths = |args: &[&str]| -> Vec<String> {
        let output = run_ndl(&sock, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let text = String::from_utf8(output.stdout).unwrap();
        text.lines().map(String::from).collect()
    };
    let path = |name: &str| root.join(name).display().to_string();
    assert_eq!(
        paths(&["fuzzy:reprot", "ext:txt"]),
        [path("quarterly report.txt")]
    );
    let copies = [path("copy/foo.txt"), path("foo.txt")];
    assert_eq!(paths(&["dupe:", "sort:path"]), copies);
    assert_eq!(paths(&["sizedupe:", "sort:path"]), copies);
    let folder = run_ndl(&sock, &["--json", "folder:", "sort:size-desc"]);
    let folder = String::from_utf8(folder.stdout).unwrap();
    assert!(folder.contains("\"size\":5,"), "{folder}");
    // The word itself can still be searched for.
    assert!(paths(&["--", "doctor"]).is_empty());

    cleanup(&dir, &mut child);
}

#[test]
fn update_check_reports_without_a_daemon_and_plain_words_still_search() {
    use std::os::unix::fs::PermissionsExt;
    let dir = test_dir("update");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    // A stand-in for curl, so the test needs no network.
    let curl = dir.join("curl");
    let run = |script: &str, args: &[&str]| {
        fs::write(&curl, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
        Command::new(ndl_binary())
            .env("PATH", format!("{}:/usr/bin:/bin", dir.display()))
            .env("TOGE_SOCKET", dir.join("unused.sock"))
            .args(args)
            .output()
            .unwrap()
    };
    let newer = r#"echo '{"html_url":"x","tag_name":"v999.0.0"}'"#;
    let output = run(newer, &["update", "--check"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success());
    assert!(text.contains("Toge 999.0.0 is available"), "{text}");
    assert!(text.contains("https://github.com/fishdaa/toge/releases/tag/v999.0.0"));
    let output = run(newer, &["update", "--check", "--json"]);
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("\"update_available\":true"), "{text}");

    let output = run(
        "echo 'curl: (28) timed out' >&2; exit 28",
        &["update", "--check"],
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("timed out"));
    assert!(!dir.join("unused.sock").exists(), "a daemon was started");
    let _ = fs::remove_dir_all(&dir);

    if !uds_available("update-search") {
        return;
    }
    let (dir, state, cfg, root) = setup("update-search");
    fs::write(root.join("update-notes.txt"), "Release Notes").unwrap();
    fs::write(root.join("update.bin"), b"release notes\0").unwrap();
    let sock = socket_path("update-search");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);
    assert!(wait_for_ready(&sock, 10_000), "daemon not ready");
    let search = |args: &[&str]| {
        let output = run_ndl(&sock, args);
        assert!(output.status.success(), "{args:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let notes = format!("{}\n", root.join("update-notes.txt").display());
    assert_eq!(search(&["--", "update"]).lines().count(), 2);
    assert_eq!(search(&["update"]).lines().count(), 2);
    // Contents are searched through the plain and the streaming protocol.
    assert_eq!(search(&["content:\"release notes\""]), notes);
    assert_eq!(search(&["--stream", "content:\"release notes\""]), notes);
    assert_eq!(search(&["-case", "content:release"]), "");
    assert_eq!(search(&["content:notes", "ext:md"]), "");
    let marked = search(&["-highlight", r"regex:up\w+"]);
    assert!(
        marked.contains("/\u{1b}[32mupdate\u{1b}[0m-notes.txt"),
        "{marked:?}"
    );
    cleanup(&dir, &mut child);
}

#[test]
fn custom_filters_and_macros_narrow_real_searches() {
    if !uds_available("filters") {
        return;
    }
    let (dir, state, cfg, root) = setup("filters");
    fs::write(root.join("main.rs"), "fn main() {}").unwrap();
    fs::write(root.join("foo.rs"), "mod foo;").unwrap();
    fs::create_dir_all(dir.join("toge")).unwrap();
    fs::write(
        dir.join("toge/filters.toml"),
        "[[filter]]\nname = \"Rust code\"\nmacro_name = \"rust\"\nquery = \"ext:rs\"\n\n\
         [[filter]]\nname = \"Tiny Rust\"\nmacro_name = \"tiny\"\nquery = \"rust: size:<10\"\n\n\
         [[filter]]\nname = \"Loop\"\nmacro_name = \"loop\"\nquery = \"loop:\"\n",
    )
    .unwrap();
    let sock = socket_path("filters");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);
    assert!(wait_for_ready(&sock, 10_000), "daemon not ready");
    let run = |args: &[&str]| {
        let output = Command::new(ndl_binary())
            .env("TOGE_SOCKET", &sock)
            .env("XDG_CONFIG_HOME", &dir)
            .args(args)
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        (
            output.status.code(),
            text(output.stdout),
            text(output.stderr),
        )
    };
    let path = |name: &str| root.join(name).display().to_string();
    let found = |names: &[&str]| -> String { names.iter().map(|&n| path(n) + "\n").collect() };
    for (args, expected) in [
        (&["rust:", "sort:name"][..], &["foo.rs", "main.rs"][..]),
        (&["rust:main"], &["main.rs"]),
        (&["--stream", "RUST:foo"], &["foo.rs"]),
        (&["tiny:"], &["foo.rs"]),
        (&["--filter", "rust code", "main"], &["main.rs"]),
        (
            &["-filter", "rust", "-sort", "name-desc"],
            &["main.rs", "foo.rs"],
        ),
        // Quoted text is searched for as it is.
        (&["\"rust:main\""], &[]),
    ] {
        let (code, out, err) = run(args);
        assert_eq!((code, out), (Some(0), found(expected)), "{args:?} {err}");
        assert_eq!(err, "", "{args:?}");
    }
    assert_eq!(run(&["--get-result-count", "rust:"]).1, "2\n");
    for (args, message) in [
        (&["loop:"][..], "uses itself"),
        (&["--filter", "nothing", "x"], "no custom filter"),
        (&["--filter"], "missing filter name"),
    ] {
        let (code, _, err) = run(args);
        assert_eq!(code, Some(2), "{args:?}");
        assert!(err.contains(message), "{err}");
    }

    cleanup(&dir, &mut child);
}

/// A picture of this size, as far as its header tells.
fn png(width: u32, height: u32) -> Vec<u8> {
    let mut file = b"\x89PNG\r\n\x1A\n\0\0\0\x0DIHDR".to_vec();
    file.extend(width.to_be_bytes());
    file.extend(height.to_be_bytes());
    file
}

#[test]
fn media_filters_read_files_through_the_daemon() {
    if !uds_available("media-search") {
        return;
    }
    let (dir, state, cfg, root) = setup("media-search");
    fs::write(root.join("wide.png"), png(1920, 1080)).unwrap();
    fs::write(root.join("tall.png"), png(1080, 1920)).unwrap();
    fs::write(root.join("broken.png"), "not a picture").unwrap();
    let sock = socket_path("media-search");
    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);
    assert!(wait_for_ready(&sock, 10_000), "daemon not ready");
    let search = |args: &[&str]| {
        let output = run_ndl(&sock, args);
        assert!(output.status.success(), "{args:?}");
        let mut names: Vec<_> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| line.rsplit('/').next().unwrap().to_string())
            .collect();
        names.sort();
        names.join(" ")
    };
    assert_eq!(search(&["width:>1000"]), "tall.png wide.png");
    assert_eq!(search(&["aspect:16:9"]), "wide.png");
    assert_eq!(search(&["--stream", "orientation:portrait"]), "tall.png");
    assert_eq!(search(&["pic:", "!width:>1000"]), "broken.png");
    assert_eq!(
        search(&["file:", "!orientation:portrait"]),
        "broken.png foo.txt food.txt wide.png"
    );
    let output = run_ndl(&sock, &["width:wide"]);
    assert!(!output.status.success());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("invalid width: wide"), "{error}");
    cleanup(&dir, &mut child);
}

#[test]
fn launchers_can_count_what_they_open() {
    if !uds_available("record-run") {
        return;
    }
    let (dir, state, cfg, root) = setup("record-run");
    let sock = socket_path("record-run");
    let preferences = dir.join("config/toge/slint-ui.toml");
    fs::create_dir_all(preferences.parent().unwrap()).unwrap();
    let (file, other) = (root.join("foo.txt"), root.join("food.txt"));
    let (file, other) = (file.to_str().unwrap(), other.to_str().unwrap());
    let toge = |args: &[&str]| {
        Command::new(ndl_binary())
            .env("TOGE_SOCKET", &sock)
            .env("XDG_CONFIG_HOME", dir.join("config"))
            .args(args)
            .output()
            .unwrap()
    };

    let output = toge(&["--record-run", file]);
    assert_eq!(output.status.code(), Some(1), "no daemon to count it");
    assert!(!output.stderr.is_empty());
    assert!(!sock.exists(), "a daemon was started");

    let mut child = spawn_needled(&[
        "--socket",
        sock.to_str().unwrap(),
        "--config",
        cfg.to_str().unwrap(),
        "--state-dir",
        state.to_str().unwrap(),
        "--clean",
    ]);
    assert!(wait_for_ready(&sock, 10_000), "daemon not ready");
    let counted = |query: &str| {
        let output = toge(&["-get-result-count", query]);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    };
    assert!(toge(&["--record-run", file]).status.success());
    assert!(
        toge(&["-record-run", file, "-record-run", other])
            .status
            .success()
    );
    assert_eq!(counted("runcount:2"), "1");
    assert_eq!(counted("runcount:1"), "1");

    // Turned off in the desktop client: that is no error, and nothing is kept.
    fs::write(&preferences, "run_history_enabled = false\n").unwrap();
    assert!(toge(&["--record-run", file]).status.success());
    assert_eq!(counted("runcount:2"), "1");
    assert_eq!(counted("runcount:3"), "0");
    cleanup(&dir, &mut child);
}
