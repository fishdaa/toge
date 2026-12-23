use super::*;
use std::os::unix::process::ExitStatusExt;

fn status() -> StatusResponse {
    StatusResponse {
        indexed_count: 1234,
        status: DaemonStatus::Ready,
        status_message: "Indexed 1234 entries in 5ms".into(),
        watcher_healthy: true,
        watched_dir_count: 100,
        watch_failure_count: 0,
        watch_overflow_count: 0,
        watcher_log: Vec::new(),
        last_updated_unix: 0,
        build_duration_ms: 5,
        watcher_backend: WatcherBackend::Inotify,
        watch_limit: Some(1000),
    }
}

fn report(daemon: Daemon) -> Report {
    Report {
        socket: "/run/toged.sock".into(),
        daemon,
        pid: Some(42),
        binary: Some("/opt/my toge/toged".into()),
        binary_replaced: false,
        file_capabilities: Some(String::new()),
        process_capable: Some(false),
        index_path: "/state/index.bin".into(),
        index_bytes: Some(3 * 1024 * 1024 / 2),
        config_path: "/config/config.toml".into(),
        config_exists: true,
        config: Ok(Config::default_config()),
        roots: vec![("/home/u".into(), true)],
        max_user_watches: Some(1000),
        portal: Portal::Available { version: 2 },
    }
}

fn hint_with<'a>(hints: &'a [Hint], text: &str) -> &'a Hint {
    hints
        .iter()
        .find(|hint| hint.message.contains(text))
        .unwrap_or_else(|| {
            let all: Vec<&str> = hints.iter().map(|hint| hint.message.as_str()).collect();
            panic!("no hint about {text:?} in {all:#?}")
        })
}

#[test]
fn only_the_bare_command_is_the_doctor() {
    let args = |args: &[&str]| args.iter().map(ToString::to_string).collect::<Vec<_>>();
    assert_eq!(requested(&args(&["doctor"])), Some(false));
    assert_eq!(requested(&args(&["doctor", "--json"])), Some(true));
    assert_eq!(requested(&args(&["doctor", "-json"])), Some(true));
    for search in [
        &[][..],
        &["doctor", "who"],
        &["--", "doctor"],
        &["--json", "doctor"],
        &["doctor", "json"],
    ] {
        assert_eq!(requested(&args(search)), None, "{search:?}");
    }
}

#[test]
fn healthy_inotify_reports_headroom_and_an_optional_upgrade() {
    let report = report(Daemon::Running(status()));
    let hints = report.hints();
    assert_eq!(hints.len(), 1);
    assert_eq!(hints[0].severity, Severity::Info);
    assert!(hints[0].message.contains("+ep '/opt/my toge/toged'"));
    let text = report.render_text(&hints);
    for expected in [
        "running (pid 42)",
        "Entries:      1234",
        "inotify, healthy",
        "100 of 1000 (900 left)",
        "/state/index.bin (1.5 MiB)",
        "size on, folder_sizes off",
        "Capabilities: none",
        "available (version 2)",
    ] {
        assert!(text.contains(expected), "{expected:?} not in {text}");
    }
    let json = report.render_json(&hints);
    assert!(json.contains("\"headroom\":900"), "{json}");
    assert!(json.contains("\"ok\":true"), "{json}");
}

#[test]
fn watcher_trouble_is_explained() {
    let mut crowded = status();
    crowded.watched_dir_count = 800;
    let hints = report(Daemon::Running(crowded)).hints();
    let hint = hint_with(&hints, "max_user_watches=524288");
    assert_eq!(hint.severity, Severity::Warning);
    assert!(!has_errors(&hints));

    let mut failed = status();
    failed.watcher_healthy = false;
    failed.watch_failure_count = 1;
    failed.status_message = "Live updates unavailable: ENOSPC".into();
    let failed = report(Daemon::Running(failed));
    let hints = failed.hints();
    assert_eq!(hint_with(&hints, "ENOSPC").severity, Severity::Error);
    assert!(failed.render_text(&hints).contains("inotify, degraded"));

    let mut resyncing = status();
    resyncing.watcher_healthy = false;
    resyncing.watch_overflow_count = 1;
    let hints = report(Daemon::Running(resyncing)).hints();
    assert_eq!(hint_with(&hints, "dropped").severity, Severity::Warning);

    // Not ready yet is not degraded.
    let mut starting = status();
    starting.status = DaemonStatus::Indexing;
    starting.watcher_healthy = false;
    starting.watcher_backend = WatcherBackend::None;
    let starting = report(Daemon::Running(starting));
    assert!(!starting.watcher_degraded());
    assert_eq!(starting.hints().len(), 1);

    let mut capable = report(Daemon::Running(status()));
    capable.file_capabilities = Some("cap_dac_read_search,cap_sys_admin=ep".into());
    assert_eq!(
        hint_with(&capable.hints(), "restart it").severity,
        Severity::Warning
    );

    let mut fanotify = status();
    fanotify.watcher_backend = WatcherBackend::Fanotify;
    fanotify.watch_limit = None;
    let fanotify = report(Daemon::Running(fanotify));
    assert!(fanotify.hints().is_empty());
    assert_eq!(fanotify.watch_headroom(), None);
    let text = fanotify.render_text(&[]);
    assert!(text.contains("no watch limit") && text.contains("No problems found."));
}

#[test]
fn errors_come_first() {
    let mut report = report(Daemon::NotRunning("no socket".into()));
    report.config = Err("expected true/false, got: \"maybe\"".into());
    report.roots = vec![("/gone".into(), false)];
    report.portal = Portal::Unavailable("no bus".into());
    let hints = report.hints();
    let severities: Vec<Severity> = hints.iter().map(|hint| hint.severity).collect();
    assert_eq!(
        severities,
        [
            Severity::Error,
            Severity::Error,
            Severity::Warning,
            Severity::Info
        ]
    );
    let json = report.render_json(&hints);
    for expected in [
        "\"ok\":false",
        "\"reachable\":false",
        "\"error\":\"no socket\"",
        "\"entries\":null",
        "\"valid\":false",
        "got: \\\"maybe\\\"",
        "{\"path\":\"/gone\",\"exists\":false}",
        "\"available\":false",
    ] {
        assert!(json.contains(expected), "{expected:?} not in {json}");
    }

    report.binary = None;
    hint_with(&report.hints(), "was not found");
}

#[test]
fn helper_output_is_parsed() {
    let output = |code: i32, stdout: &str, stderr: &str| Output {
        status: std::process::ExitStatus::from_raw(code << 8),
        stdout: stdout.into(),
        stderr: stderr.into(),
    };
    for text in ["u 1\n", "(<uint32 1>,)\n"] {
        assert!(matches!(
            parse_portal(&output(0, text, "")),
            Portal::Available { version: 1 }
        ));
    }
    assert!(matches!(
        parse_portal(&output(1, "", "\nUnknown interface\n")),
        Portal::Unavailable(reason) if reason == "Unknown interface"
    ));
    assert!(matches!(
        parse_portal(&output(0, "", "")),
        Portal::Unknown(_)
    ));

    assert_eq!(parse_getcap("", "/a b/toged"), "");
    for text in [
        "/a b/toged cap_sys_admin=ep\n",
        "/a b/toged = cap_sys_admin=ep\n",
    ] {
        assert_eq!(parse_getcap(text, "/a b/toged"), "cap_sys_admin=ep");
    }

    let caps = |set: &str| has_fanotify_caps(&format!("Name:\ttoged\nCapEff:\t{set}\n"));
    assert_eq!(caps("0000000000200004"), Some(true));
    assert_eq!(caps("0000000000200000"), Some(false));
    assert_eq!(has_fanotify_caps("Name:\ttoged\n"), None);
}

#[test]
fn hanging_helpers_are_given_up_on() {
    let mut command = Command::new("sleep");
    command.arg("60");
    let error = run_helper(command).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
}

#[test]
fn daemon_path_options_resolve_against_its_folder() {
    let process = DaemonProcess {
        args: ["toged", "--config", "my.toml", "--state-dir", "/state", ""]
            .map(String::from)
            .to_vec(),
        cwd: Some("/work".into()),
        ..DaemonProcess::default()
    };
    assert_eq!(
        process.path_option("--config"),
        Some("/work/my.toml".into())
    );
    assert_eq!(process.path_option("--state-dir"), Some("/state".into()));
    assert_eq!(process.path_option("--socket"), None);
}

#[test]
fn sizes_are_readable() {
    assert_eq!(human_size(1023), "1023 bytes");
    assert_eq!(human_size(1024), "1.0 KiB");
    assert_eq!(human_size(10 * 1024 * 1024 + 600 * 1024), "10.5 MiB");
}
