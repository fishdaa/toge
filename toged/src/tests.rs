use crate::{
    Daemon, IndexChange, IndexLock, WatchScope, apply_changes, apply_highlight_ranges, build_index,
    canonical_starts_with, discover_roots, ensure_private_dir, hand_off_to_watcher, handle_query,
    handle_request, highlight_path, index_created_path, index_excludes, init_watcher_with,
    is_ignored_path, is_own_path, is_within_roots, mark_watcher_enospc, mark_watcher_ready,
    mark_watcher_unavailable, metadata_snapshot, read_request, reconcile_served_index,
    remove_deleted_path, replace_index, resolve_events, status_response, stream_results,
    write_stream_event,
};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use std::{fs, io, thread};

use toge_core::config::Config;
use toge_core::highlight::Highlighter;
use toge_core::index::Index;
use toge_core::ipc::{
    DaemonStatus, OutputFormat, QueryRequest, Request, Response, StreamOrder, StreamQueryRequest,
    WatcherBackend,
};
use toge_core::query::{Query, SearchMode, Sort, TextTerm};

fn visible_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("toged-test-")
        .tempdir_in(std::env::temp_dir())
        .unwrap()
}

#[test]
fn moved_in_directory_is_indexed_recursively() {
    let root = visible_tempdir();
    let torrent = root.path().join("completed-torrent");
    let season = torrent.join("season");
    let episode = season.join("episode.mkv");
    fs::create_dir_all(&season).unwrap();
    fs::write(&episode, b"complete").unwrap();

    let mut index = Index::new();
    index_created_path(
        &mut index,
        torrent.to_str().unwrap(),
        true,
        &Config::default_config(),
    );

    assert!(index.id_by_path(episode.to_str().unwrap()).is_some());
    assert!(index.id_by_path(season.to_str().unwrap()).is_some());
}

#[test]
fn deleting_directory_removes_indexed_descendants() {
    let mut index = Index::new();
    index.insert("/downloads/torrent", true);
    index.insert("/downloads/torrent/season", true);
    index.insert("/downloads/torrent/season/episode.mkv", false);
    index.insert("/downloads/torrent-2/keep.mkv", false);

    remove_deleted_path(&mut index, "/downloads/torrent", &[]);

    assert!(index.id_by_path("/downloads/torrent").is_none());
    assert!(
        index
            .id_by_path("/downloads/torrent/season/episode.mkv")
            .is_none()
    );
    assert!(index.id_by_path("/downloads/torrent-2/keep.mkv").is_some());
}

#[test]
fn watcher_runtime_failure_marks_daemon_ready_but_degraded() {
    let daemon = Daemon::new(
        Index::new(),
        DaemonStatus::StartingWatcher,
        "Setting up file watcher",
    );

    mark_watcher_unavailable(&daemon, "permission denied");

    let state = daemon.status();
    assert_eq!(state.status, DaemonStatus::Ready);
    assert!(!state.watcher.is_healthy);
    assert_eq!(state.watcher.watch_failure_count, 1);
    assert!(state.status_message.contains("sudo setcap"));
    assert!(
        state
            .watcher_log
            .last()
            .unwrap()
            .contains("permission denied")
    );
}

#[test]
fn watcher_spawn_failure_still_lets_indexing_reach_ready() {
    let daemon = Daemon::new(Index::new(), DaemonStatus::LoadingIndex, "");
    let mut state = daemon.status();

    hand_off_to_watcher(&mut state, Some("thread spawn error: busy"));
    assert_eq!(state.status, DaemonStatus::Ready);
    assert!(!state.watcher.is_healthy);

    state.status = DaemonStatus::LoadingIndex;
    hand_off_to_watcher(&mut state, None);
    assert_eq!(state.status, DaemonStatus::StartingWatcher);
}

/// Helper to build and run the daemon binary with given args.
fn run_needled(args: &[&str]) -> std::process::Output {
    Command::new("cargo")
        .args(["run", "--bin", "toged", "--"])
        .args(args)
        .output()
        .expect("failed to run toged")
}

#[test]
fn needled_help_exits_zero() {
    let output = run_needled(&["-h"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("toged") || stdout.contains("Options"));
    assert!(output.status.success());
}

#[test]
fn needled_version_prints_version() {
    let output = run_needled(&["-v"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        format!("toged {}", env!("CARGO_PKG_VERSION"))
    );
    assert!(output.status.success());
}

#[test]
fn query_before_ready_returns_not_ready_error() {
    let temp = std::env::temp_dir().join(format!("toged-unit-{}", std::process::id()));
    let state = Daemon::new(Index::new(), DaemonStatus::Starting, "");

    let resp = handle_request(
        Request::Query(QueryRequest {
            id: 1,
            raw: "foo".into(),
            max_results: 10,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        }),
        &temp,
        &Config::default_config(),
        &state,
        None,
    );

    assert_eq!(resp, Response::Error("daemon not ready".into()));
}

#[test]
fn modified_sort_refreshes_timestamps_when_metadata_indexing_is_disabled() {
    let root = visible_tempdir();
    let older = root.path().join("older.txt");
    let newer = root.path().join("newer.txt");
    fs::write(&older, b"older").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(1));
    fs::write(&newer, b"newer").unwrap();

    let mut index = Index::new();
    index.insert_with_metadata(older.to_str().unwrap(), false, 0, 0, 0, 0);
    index.insert_with_metadata(newer.to_str().unwrap(), false, 0, 0, 0, 0);

    let response = handle_query(
        &IndexLock::new(index),
        &QueryRequest {
            id: 1,
            raw: "sort:modified-desc".into(),
            max_results: 10,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        },
        false,
        None,
    );

    let Response::Results(results) = response else {
        panic!("expected sorted results");
    };
    assert_eq!(results.rows[0].path, newer.to_str().unwrap());
    assert!(results.rows[0].modified_unix > results.rows[1].modified_unix);
}

#[test]
fn status_response_uses_the_last_real_index_update_time() {
    let daemon = Daemon::new(Index::new(), DaemonStatus::Ready, "");
    daemon.status().last_updated_unix = 1_700_000_000;

    let state = daemon.status();
    assert_eq!(status_response(&state, 0).last_updated_unix, 1_700_000_000);
    assert_eq!(status_response(&state, 0).last_updated_unix, 1_700_000_000);
}

#[test]
fn highlight_ranges_merge_overlapping_matches() {
    let highlighted = apply_highlight_ranges("foobar", &mut [(0, 3), (3, 6)]);
    assert_eq!(highlighted, "*foobar*");
}

#[test]
fn highlight_path_marks_multiple_terms() {
    let query = Query {
        raw: "foo bar".into(),
        mode: SearchMode::Substring,
        match_case: false,
        match_whole_word: false,
        match_path: false,
        require_file: false,
        require_folder: false,
        whole_filename: false,
        duplicate_names: false,
        duplicate_sizes: false,
        terms: vec![
            TextTerm::Substring("foo".into()),
            TextTerm::Substring("bar".into()),
        ],
        ext: None,
        path_filter: None,
        parent_filter: None,
        under: Vec::new(),
        depth: None,
        size: None,
        date_modified: None,
        date_created: None,
        date_accessed: None,
        recent_change: None,
        run_count: None,
        attributes: None,
        content: Vec::new(),
        media: Vec::new(),
        offset: 0,
        max_results: usize::MAX,
        sort: Sort::NameAsc,
    };

    assert_eq!(
        highlight_path("/tmp/foo_bar.txt", &Highlighter::new(&query)),
        "/tmp/*foo*_*bar*.txt"
    );
}

#[test]
fn highlight_path_leaves_non_matching_name_unchanged() {
    let query = Query {
        raw: "missing".into(),
        mode: SearchMode::Substring,
        match_case: false,
        match_whole_word: false,
        match_path: false,
        require_file: false,
        require_folder: false,
        whole_filename: false,
        duplicate_names: false,
        duplicate_sizes: false,
        terms: vec![TextTerm::Substring("missing".into())],
        ext: None,
        path_filter: None,
        parent_filter: None,
        under: Vec::new(),
        depth: None,
        size: None,
        date_modified: None,
        date_created: None,
        date_accessed: None,
        recent_change: None,
        run_count: None,
        attributes: None,
        content: Vec::new(),
        media: Vec::new(),
        offset: 0,
        max_results: usize::MAX,
        sort: Sort::NameAsc,
    };

    assert_eq!(
        highlight_path("/tmp/foo_bar.txt", &Highlighter::new(&query)),
        "/tmp/foo_bar.txt"
    );
}

#[test]
fn highlight_ranges_ignore_invalid_spans() {
    let highlighted = apply_highlight_ranges("foobar", &mut [(10, 12), (4, 4)]);
    assert_eq!(highlighted, "foobar");
}

#[test]
fn ensure_private_dir_sets_owner_only_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let private = dir.path().join("state");
    ensure_private_dir(&private).unwrap();
    let mode = fs::metadata(&private).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700);
}

#[test]
fn canonical_starts_with_handles_symlinked_children() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let target = dir.path().join("target");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&target).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&target, state.join("link")).unwrap();

    let linked_child = state.join("link").join("file.txt");
    fs::write(target.join("file.txt"), "x").unwrap();

    assert!(!canonical_starts_with(&linked_child, &state));
}

#[test]
fn is_own_path_uses_canonical_paths() {
    let dir = tempfile::tempdir().unwrap();
    let state = dir.path().join("state");
    let config = dir.path().join("config");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&config).unwrap();
    let file = state.join("index.bin");
    fs::write(&file, "x").unwrap();

    assert!(is_own_path(file.to_str().unwrap(), &state, &config));
}

#[test]
fn is_own_path_fails_closed_for_nonexistent_path() {
    let dir = visible_tempdir();
    let state = dir.path().join("state");
    let config = dir.path().join("config");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&config).unwrap();

    let missing = state.join("missing").join("index.bin");
    assert!(!is_own_path(missing.to_str().unwrap(), &state, &config));
}

#[test]
fn canonical_starts_with_returns_false_when_root_is_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("child");
    fs::write(&path, "x").unwrap();

    assert!(!canonical_starts_with(
        &path,
        &dir.path().join("missing-root")
    ));
}

#[test]
fn is_ignored_path_matches_hidden_directory_contents() {
    let dir = visible_tempdir();
    let state = dir.path().join("state");
    let config = dir.path().join("config");
    let hidden = dir.path().join(".hidden");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&config).unwrap();
    fs::create_dir_all(&hidden).unwrap();
    let hidden_file = hidden.join("episode.mkv");
    fs::write(&hidden_file, "x").unwrap();

    assert!(is_ignored_path(
        hidden_file.to_str().unwrap(),
        &state,
        &config,
        false
    ));
}

#[test]
fn is_ignored_path_keeps_hidden_files_outside_hidden_dirs() {
    let dir = visible_tempdir();
    let state = dir.path().join("state");
    let config = dir.path().join("config");
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&config).unwrap();
    let dotfile = dir.path().join(".episode.mkv");
    fs::write(&dotfile, "x").unwrap();

    assert!(!is_ignored_path(
        dotfile.to_str().unwrap(),
        &state,
        &config,
        false
    ));
}

#[test]
fn discover_roots_falls_back_to_home_directory() {
    let cfg = Config::default_config();
    let expected_home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from));

    match expected_home {
        Some(home) => assert_eq!(
            discover_roots(&Config {
                roots: Vec::new(),
                ..cfg
            }),
            vec![home]
        ),
        None => assert!(
            discover_roots(&Config {
                roots: Vec::new(),
                ..cfg
            })
            .is_empty()
        ),
    }
}

#[test]
fn is_within_roots_rejects_paths_outside_home_root() {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(std::path::PathBuf::from));

    let Some(home) = home else {
        return;
    };

    assert!(is_within_roots(
        &home.join("documents/file.txt").to_string_lossy(),
        std::slice::from_ref(&home)
    ));
    assert!(!is_within_roots("/var/tmp/outside.txt", &[home]));
}

#[test]
fn unlimited_query_returns_every_match_and_handles_nonzero_offsets() {
    let mut index = Index::new();
    for i in 0..10_003 {
        index.insert(&format!("/unlimited/file-{i:05}.txt"), false);
    }
    let index = IndexLock::new(index);
    for offset in [0, 3, usize::MAX] {
        let Response::Results(results) = handle_query(
            &index,
            &QueryRequest {
                id: 7,
                raw: String::new(),
                max_results: usize::MAX,
                offset,
                format: OutputFormat::Default,
                highlight: false,
            },
            false,
            None,
        ) else {
            panic!("expected results")
        };
        assert_eq!(results.total_count, 10_003);
        assert_eq!(results.rows.len(), 10_003 - offset.min(10_003));
        if offset < 10_003 {
            assert_eq!(
                results.rows[0].path,
                format!("/unlimited/file-{offset:05}.txt")
            );
            assert_eq!(
                results.rows.last().unwrap().path,
                "/unlimited/file-10002.txt"
            );
        }
    }
}

#[test]
fn stream_sends_bounded_batches_and_final_totals_in_both_orders() {
    use toge_core::ipc::{STREAM_BATCH_SIZE, StreamOrder, StreamQueryRequest};
    for order in [StreamOrder::Index, StreamOrder::Sorted] {
        let mut index = Index::new();
        for i in (0..300).rev() {
            index.insert_with_metadata(&format!("/tmp/file-{i:04}.txt"), false, i, 0, 0, 0);
        }
        let expected_total_size = index.iter().map(|entry| entry.size).sum::<u64>();
        let request = StreamQueryRequest {
            query: QueryRequest {
                id: 7,
                raw: "file".into(),
                max_results: 270,
                offset: 5,
                format: OutputFormat::Default,
                highlight: false,
            },
            order,
        };
        let (mut server, mut client) = UnixStream::pair().unwrap();
        let producer_request = request.clone();
        let producer = thread::spawn(move || {
            assert_eq!(
                read_request(&mut server).unwrap(),
                Some(Request::StreamQuery(producer_request.clone()))
            );
            let state = IndexLock::new(index);
            stream_results(&mut server, &producer_request, &state, false)
        });
        let mut paths = Vec::new();
        let mut batch_sizes = Vec::new();
        let summary = toge_core::ipc::stream_query(&mut client, &request, |rows| {
            batch_sizes.push(rows.len());
            paths.extend(rows.iter().map(|row| row.path.clone()));
            Ok(())
        })
        .unwrap();
        producer.join().unwrap().unwrap();
        assert_eq!(batch_sizes, [STREAM_BATCH_SIZE, STREAM_BATCH_SIZE, 14]);
        assert_eq!(summary.total_count, 300);
        assert_eq!(summary.returned_count, 270);
        assert_eq!(summary.total_size, expected_total_size);
        match order {
            StreamOrder::Index => assert_eq!(paths[0], "/tmp/file-0294.txt"),
            StreamOrder::Sorted => assert_eq!(paths[0], "/tmp/file-0005.txt"),
        }
    }
}

#[test]
fn disconnected_stream_and_expired_write_stop_promptly() {
    let mut index = Index::new();
    index.insert("/tmp/foo.txt", false);
    let request = toge_core::ipc::StreamQueryRequest {
        query: QueryRequest {
            id: 1,
            raw: String::new(),
            max_results: usize::MAX,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        },
        order: toge_core::ipc::StreamOrder::Index,
    };
    let (mut server, client) = UnixStream::pair().unwrap();
    drop(client);
    assert!(stream_results(&mut server, &request, &IndexLock::new(index), false).is_err());
    let (mut server, _client) = UnixStream::pair().unwrap();
    let event = toge_core::ipc::StreamEvent::Done(toge_core::ipc::StreamSummary {
        id: 1,
        total_count: 0,
        total_size: 0,
        returned_count: 0,
    });
    assert_eq!(
        write_stream_event(&mut server, &event, Some(Instant::now()))
            .unwrap_err()
            .kind(),
        io::ErrorKind::TimedOut
    );
}

/// Make writes to `socket` block after a few KiB, so a producer outpaces its
/// reader within the first batches.
fn shrink_send_buffer(socket: &UnixStream) {
    use std::os::fd::AsRawFd;
    let buffer: libc::c_int = 4096;
    // SAFETY: the socket is live and the option points to a valid integer.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const buffer).cast(),
                libc::socklen_t::try_from(std::mem::size_of_val(&buffer)).unwrap(),
            )
        },
        0
    );
}

#[test]
fn stalled_stream_reader_does_not_hold_the_index_lock() {
    let mut index = Index::new();
    for i in 0..2_000 {
        index.insert(&format!("/r/{}-{i}.txt", "a".repeat(200)), false);
    }
    let request = toge_core::ipc::StreamQueryRequest {
        query: QueryRequest {
            id: 1,
            raw: "txt".into(),
            max_results: usize::MAX,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        },
        order: toge_core::ipc::StreamOrder::Index,
    };
    let state = IndexLock::new(index);
    let (mut server, client) = UnixStream::pair().unwrap();
    shrink_send_buffer(&server);
    thread::scope(|scope| {
        let producer = scope.spawn(|| stream_results(&mut server, &request, &state, false));
        // Nothing is read, so the producer soon blocks writing a batch that
        // does not fit the tiny send buffer.
        thread::sleep(Duration::from_millis(100));
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut unlocked = false;
        while Instant::now() < deadline {
            if state.try_write().is_some() {
                unlocked = true;
                break;
            }
            thread::yield_now();
        }
        client.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(producer.join().unwrap().is_err());
        assert!(unlocked, "a stalled stream reader kept the index locked");
    });
}

#[test]
fn stream_follows_entries_renumbered_between_batches() {
    use std::collections::HashSet;
    use toge_core::ipc::{StreamOrder, StreamQueryRequest};
    for (order, raw) in [
        (StreamOrder::Index, ""),
        (StreamOrder::Index, "file"),
        (StreamOrder::Sorted, ""),
    ] {
        let mut index = Index::new();
        let paths: Vec<String> = (0..1_000).map(|i| format!("/r/file-{i:04}")).collect();
        for path in &paths {
            index.insert(path, false);
        }
        let request = StreamQueryRequest {
            query: QueryRequest {
                id: 3,
                raw: raw.into(),
                max_results: usize::MAX,
                offset: 0,
                format: OutputFormat::Default,
                highlight: false,
            },
            order,
        };
        let state = IndexLock::new(index);
        let (mut server, mut client) = UnixStream::pair().unwrap();
        shrink_send_buffer(&server);
        // A producer that fails before Done must fail the test, not hang it.
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        // Removing low IDs moves the highest, still unstreamed, entries into
        // slots the stream has already passed.
        let removed: HashSet<String> = paths.iter().step_by(7).take(40).cloned().collect();
        let mut streamed = Vec::new();
        thread::scope(|scope| {
            let producer = scope.spawn(|| stream_results(&mut server, &request, &state, false));
            let mut first = true;
            toge_core::ipc::stream_query(&mut client, &request, |rows| {
                streamed.extend(rows.iter().map(|row| row.path.clone()));
                if std::mem::take(&mut first) {
                    let mut guard = state.write();
                    for path in &removed {
                        assert!(guard.index.remove(path));
                    }
                }
                Ok(())
            })
            .unwrap();
            producer.join().unwrap().unwrap();
        });
        let unique: HashSet<&String> = streamed.iter().collect();
        assert_eq!(
            unique.len(),
            streamed.len(),
            "{order:?} {raw:?} repeated a row"
        );
        for path in paths.iter().filter(|path| !removed.contains(*path)) {
            assert!(unique.contains(path), "{order:?} {raw:?} skipped {path}");
        }
    }
}

struct NullWatcher;
impl toge_core::sys::FsWatcher for NullWatcher {
    fn watch(&mut self, _: &std::path::Path) -> io::Result<()> {
        Ok(())
    }
    fn unwatch(&mut self, _: &std::path::Path) -> io::Result<()> {
        Ok(())
    }
    fn poll_events(&mut self) -> io::Result<Vec<toge_core::sys::WatchEvent>> {
        Ok(Vec::new())
    }
}

#[test]
fn watcher_drops_events_in_excluded_folders_before_locking() {
    use toge_core::sys::WatchEvent;
    let root = visible_tempdir();
    let roots = [root.path().to_path_buf()];
    let excludes = toge_core::walker::Excludes {
        folders: vec!["target".into()],
        ..Default::default()
    };
    let other = visible_tempdir();
    let scope = WatchScope::new(&roots, excludes, other.path(), other.path());
    let at = |name: &str| root.path().join(name).to_str().unwrap().to_string();
    let changes = resolve_events(
        vec![
            WatchEvent::Create {
                path: at("target/debug/a.o"),
                is_dir: false,
            },
            WatchEvent::Delete {
                path: at("target/debug/a.o"),
            },
            WatchEvent::Create {
                path: at("src/main.rs"),
                is_dir: false,
            },
            WatchEvent::Move {
                from: at("src/lib.rs"),
                to: at("target/lib.rs"),
            },
        ],
        &scope,
        &NullWatcher,
    );
    assert!(matches!(
        changes.as_slice(),
        [IndexChange::Create { path, .. }, IndexChange::Delete { path: moved }]
            if *path == at("src/main.rs") && *moved == at("src/lib.rs")
    ));
}

#[test]
fn deleting_a_file_leaves_entries_sharing_its_prefix() {
    let mut index = Index::new();
    index.insert("/data/report", false);
    index.insert("/data/report.bak", false);
    index.insert("/data/reports/q1.txt", false);

    remove_deleted_path(&mut index, "/data/report", &[]);

    assert!(index.id_by_path("/data/report").is_none());
    assert!(index.id_by_path("/data/report.bak").is_some());
    assert!(index.id_by_path("/data/reports/q1.txt").is_some());
}

#[test]
fn deleting_an_unindexed_root_removes_only_its_descendants() {
    let root = std::path::PathBuf::from("/downloads/torrent");
    let mut index = Index::new();
    index.insert("/downloads/torrent/season", true);
    index.insert("/downloads/torrent/season/episode.mkv", false);
    index.insert("/downloads/torrent-2/keep.mkv", false);
    assert!(index.id_by_path(root.to_str().unwrap()).is_none());
    remove_deleted_path(
        &mut index,
        root.to_str().unwrap(),
        std::slice::from_ref(&root),
    );
    assert_eq!(index.count(), 1);
    assert!(index.id_by_path("/downloads/torrent-2/keep.mkv").is_some());
}

#[test]
fn status_polls_and_queries_do_not_wait_for_each_other() {
    let mut index = Index::new();
    for i in 0..100 {
        index.insert(&format!("/r/file-{i:03}.txt"), false);
    }
    let daemon = Daemon::new(index, DaemonStatus::Ready, "");
    let temp = std::env::temp_dir();
    let config = Config::default_config();
    let query = || {
        Request::Query(QueryRequest {
            id: 1,
            raw: "file".into(),
            max_results: 5,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        })
    };
    // A slow reader (a long query or an order-cache build) holds the shared
    // index lock: other queries and status polls still answer.
    let slow_reader = daemon.index.read();
    thread::scope(|scope| {
        let other = scope.spawn(|| {
            let Response::Results(results) = handle_request(query(), &temp, &config, &daemon, None)
            else {
                panic!("expected results");
            };
            results.total_count
        });
        assert_eq!(other.join().unwrap(), 100);
    });
    let Response::Status(status) = handle_request(Request::Status, &temp, &config, &daemon, None)
    else {
        panic!("expected status");
    };
    assert_eq!(status.indexed_count, 100);
    drop(slow_reader);

    // Even an index write in progress does not hold up a status poll, which
    // reports the count published by the last completed write.
    let mut writer = daemon.index.write();
    writer.index.insert("/r/new.txt", false);
    thread::scope(|scope| {
        let poll = scope.spawn(|| handle_request(Request::Status, &temp, &config, &daemon, None));
        let Response::Status(status) = poll.join().unwrap() else {
            panic!("expected status");
        };
        assert_eq!(status.indexed_count, 100);
    });
    drop(writer);
    assert_eq!(daemon.index.count(), 101);
}

#[test]
fn apply_metadata_skips_entries_updated_by_a_newer_modify() {
    let mut index = Index::new();
    let id = index
        .insert_with_metadata("/r/doc.txt", false, 0, 100, 0, 0)
        .unwrap();
    let original = index.entry(id).metadata();
    let epoch = index.epoch();
    let lock = IndexLock::new(index);

    // Simulate a watcher Modify landing after a reader collected a stale stat.
    {
        let mut writer = lock.write();
        writer
            .index
            .insert_with_metadata("/r/doc.txt", false, 999, 500, 0, 0);
    }

    crate::apply_metadata(&lock, epoch, &[(id, original, (123, 200, 0, 0))]);
    let state = lock.read();
    assert_eq!(state.index.entry(id).size, 999);
    assert_eq!(state.index.entry(id).modified, 500);
}

#[test]
fn unprivileged_fanotify_fallback_uses_inotify_and_receives_live_events() {
    use toge_core::sys::FsWatcher;

    let root = visible_tempdir();
    let subdir = root.path().join("docs");
    fs::create_dir(&subdir).unwrap();
    let own = visible_tempdir();
    let state_dir = own.path().join("state");
    let config_dir = own.path().join("config");
    fs::create_dir_all(&state_dir).unwrap();
    fs::create_dir_all(&config_dir).unwrap();

    let mut config = Config::default_config();
    config.roots = vec![root.path().to_path_buf()];
    let dirs = discover_roots(&config);
    let excludes = index_excludes(&config);

    let mut initialized = init_watcher_with(&dirs, excludes.clone(), None, || {
        Err(io::Error::from_raw_os_error(libc::EPERM))
    })
    .expect("EPERM from fanotify should fall back to inotify");

    assert!(initialized.status.is_healthy);
    assert_eq!(initialized.status.backend, WatcherBackend::Inotify);
    assert_eq!(initialized.status.watched_dir_count, 2);
    assert_eq!(
        initialized.log_message,
        "Watching 2 directories with inotify (unprivileged)"
    );

    let daemon = Daemon::new(
        Index::new(),
        DaemonStatus::StartingWatcher,
        "Setting up file watcher",
    );
    mark_watcher_ready(&daemon, initialized.status, initialized.log_message);

    let status = {
        let st = daemon.status();
        status_response(&st, daemon.index.count())
    };
    assert_eq!(status.status, DaemonStatus::Ready);
    assert!(status.watcher_healthy);
    assert_eq!(status.watcher_backend, WatcherBackend::Inotify);
    assert_eq!(status.watched_dir_count, 2);
    assert!(
        status.watch_limit.is_some(),
        "expected /proc/sys/fs/inotify/max_user_watches to be readable on Linux"
    );
    assert!(
        status
            .watcher_log
            .last()
            .unwrap()
            .contains("Watching 2 directories with inotify (unprivileged)")
    );

    let scope = WatchScope::new(&dirs, excludes, &state_dir, &config_dir);
    let created = subdir.join("live-update.txt");
    let created_str = created.to_string_lossy().into_owned();
    fs::write(&created, b"hello inotify").unwrap();

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut indexed = false;
    while Instant::now() < deadline {
        let events = initialized.watcher.poll_events().unwrap();
        if !events.is_empty() {
            let changes = resolve_events(events, &scope, &initialized.watcher);
            let _ = apply_changes(&daemon, &changes, &config, &scope.roots);
            if daemon.index.read().index.id_by_path(&created_str).is_some() {
                indexed = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(
        indexed,
        "expected inotify fallback to index live created file {created_str}"
    );
}

#[test]
fn inotify_init_uses_known_index_dirs_without_missing_events() {
    use toge_core::sys::FsWatcher;

    let root = visible_tempdir();
    let nested = root.path().join("alpha").join("beta");
    fs::create_dir_all(&nested).unwrap();

    let mut index = Index::new();
    toge_core::walker::walk(
        root.path(),
        &mut index,
        &toge_core::walker::Excludes::default(),
        false,
    );
    let known_dirs = index.dir_paths();
    let dirs = vec![root.path().to_path_buf()];

    let mut initialized = init_watcher_with(
        &dirs,
        toge_core::walker::Excludes::default(),
        Some(&known_dirs),
        || Err(io::Error::from_raw_os_error(libc::EPERM)),
    )
    .unwrap();

    assert_eq!(initialized.status.backend, WatcherBackend::Inotify);
    assert_eq!(initialized.status.watched_dir_count, 3);

    let created = nested.join("fast.txt");
    let created_str = created.to_string_lossy().into_owned();
    fs::write(&created, b"fast").unwrap();

    assert!(
        initialized
            .watcher
            .wait_for_events(Duration::from_secs(2))
            .unwrap()
    );
    let events = initialized.watcher.poll_events().unwrap();
    assert!(events.iter().any(|ev| matches!(
        ev,
        toge_core::sys::WatchEvent::Create { path, is_dir: false } if *path == created_str
    )));
}

#[test]
fn mid_run_enospc_marks_watcher_unhealthy_while_keeping_queries_ready() {
    let mut index = Index::new();
    index.insert("/home/user/notes.txt", false);
    let daemon = Daemon::new(index, DaemonStatus::Ready, "Indexed 1 entries");

    mark_watcher_enospc(&daemon, 207_486, Some(207_486), "new subdirectory");

    let status = {
        let st = daemon.status();
        status_response(&st, daemon.index.count())
    };
    assert_eq!(status.status, DaemonStatus::Ready);
    assert!(!status.watcher_healthy);
    assert_eq!(status.watcher_backend, WatcherBackend::Inotify);
    assert_eq!(status.watched_dir_count, 207_486);
    assert_eq!(status.watch_limit, Some(207_486));
    assert!(status.status_message.contains("ENOSPC"));
    assert!(status.status_message.contains("fanotify"));

    // Queries must continue to be served while watcher is degraded.
    let resp = handle_request(
        Request::Query(QueryRequest {
            id: 1,
            raw: "notes".into(),
            max_results: 10,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        }),
        &std::env::temp_dir(),
        &Config::default_config(),
        &daemon,
        None,
    );
    let Response::Results(results) = resp else {
        panic!("expected query results while watcher is ENOSPC-degraded, got {resp:?}");
    };
    assert_eq!(results.total_count, 1);
}

fn query_paths(index: &IndexLock, raw: &str) -> Result<(Vec<String>, u64), String> {
    let request = QueryRequest {
        id: 1,
        raw: raw.into(),
        max_results: usize::MAX,
        offset: 0,
        format: OutputFormat::Default,
        highlight: false,
    };
    match handle_query(index, &request, true, None) {
        Response::Results(results) => Ok((results.paths(), results.total_size)),
        Response::Error(error) => Err(error),
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn folder_sizes_are_built_and_kept_current_when_enabled() {
    let dir = visible_tempdir();
    let root = dir.path().to_path_buf();
    let text = |path: &Path| path.to_str().unwrap().to_owned();
    let (big, small, deep) = (
        root.join("big"),
        root.join("small"),
        root.join("small/deep"),
    );
    fs::create_dir_all(&deep).unwrap();
    fs::create_dir(&big).unwrap();
    fs::write(big.join("a"), vec![0; 500]).unwrap();
    fs::write(deep.join("b"), vec![0; 30]).unwrap();
    let config = Config {
        roots: vec![root.clone()],
        index_size: false,
        index_folder_sizes: true,
        ..Config::default_config()
    };
    let daemon = Daemon::new(Index::new(), DaemonStatus::Ready, "");
    let (index, _) = build_index(&config, &daemon);
    replace_index(&daemon, index);

    let query = "folder: sort:size-desc";
    let (paths, total) = query_paths(&daemon.index, query).unwrap();
    assert_eq!(paths[0], text(&big));
    assert_eq!(paths.len(), 3);
    assert_eq!(total, 0, "folder totals are not added up");
    assert_eq!(query_paths(&daemon.index, "").unwrap().1, 530);

    // A moved-in folder is walked, and its files count for every folder above.
    let added = deep.join("new");
    fs::create_dir(&added).unwrap();
    fs::write(added.join("c"), vec![0; 900]).unwrap();
    let changes = [IndexChange::Create {
        path: text(&added),
        is_dir: true,
        metadata: metadata_snapshot(&text(&added)),
        with_contents: false,
    }];
    apply_changes(&daemon, &changes, &config, &config.roots);
    let size = |path: &Path| {
        let state = daemon.index.read();
        let id = state.index.id_by_path(&text(path)).unwrap();
        state.index.entry(id).size
    };
    assert_eq!((size(&added), size(&deep), size(&small)), (900, 930, 930));
    assert_eq!(query_paths(&daemon.index, query).unwrap().0[3], text(&big));

    // Reconciling with the disk keeps totals rather than the folders' own size.
    fs::remove_file(added.join("c")).unwrap();
    let generation = daemon.index.read().generation;
    assert!(reconcile_served_index(&config, &daemon, generation));
    assert_eq!((size(&added), size(&small), size(&big)), (0, 30, 500));

    let changes = [IndexChange::Delete { path: text(&deep) }];
    apply_changes(&daemon, &changes, &config, &config.roots);
    assert_eq!(size(&small), 0);
}

#[test]
fn duplicate_queries_agree_across_plain_and_streamed_requests() {
    let mut index = Index::new();
    for (path, size) in [
        ("/r/z/same.txt", 5),
        ("/r/only.txt", 5),
        ("/r/a/same.txt", 9),
    ] {
        index.insert_with_metadata(path, false, size, 1, 1, 1);
    }
    let index = IndexLock::new(index);
    assert_eq!(
        query_paths(&index, "dupe: sort:path").unwrap().0,
        ["/r/a/same.txt", "/r/z/same.txt"]
    );

    let stream = |raw: &str, order, index_size| {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let request = StreamQueryRequest {
            query: QueryRequest {
                id: 1,
                raw: raw.into(),
                max_results: usize::MAX,
                offset: 0,
                format: OutputFormat::Default,
                highlight: false,
            },
            order,
        };
        thread::scope(|scope| {
            scope.spawn(|| {
                let _ = read_request(&mut server);
                stream_results(&mut server, &request, &index, index_size).unwrap();
            });
            let mut paths = Vec::new();
            toge_core::ipc::stream_query(&mut client, &request, |rows| {
                paths.extend(rows.iter().map(|row| row.path.clone()));
                Ok(())
            })
            .map(|_| paths)
        })
    };
    assert_eq!(
        stream("dupe:", StreamOrder::Index, true).unwrap(),
        ["/r/z/same.txt", "/r/a/same.txt"]
    );
    assert_eq!(
        stream("sizedupe: sort:path", StreamOrder::Sorted, true).unwrap(),
        ["/r/only.txt", "/r/z/same.txt"]
    );
    // Without indexed sizes the reason is reported instead of no results.
    let error = stream("sizedupe:", StreamOrder::Index, false).unwrap_err();
    assert!(error.to_string().contains("size = true"), "{error}");
}

#[test]
fn index_excludes_routes_absolute_folders_to_paths() {
    let mut cfg = Config::default_config();
    cfg.exclude_folders = vec!["node_modules".into(), "/tmp/project/skipme/".into()];
    let excludes = index_excludes(&cfg);
    assert_eq!(excludes.folders, vec!["node_modules".to_string()]);
    assert_eq!(
        excludes.paths,
        vec![std::path::PathBuf::from("/tmp/project/skipme")]
    );
    assert!(excludes.is_excluded(Path::new("/tmp/project/skipme/file.txt")));
    assert!(!excludes.is_excluded(Path::new("/tmp/other/skipme/file.txt")));
}

#[test]
fn highlight_path_handles_unicode_case_folding_without_panicking() {
    let query = Query::parse("fuzzy:i").unwrap();
    let highlighted = highlight_path("/tmp/İ.txt", &Highlighter::new(&query));
    assert_eq!(highlighted, "/tmp/*İ*.txt");
}

#[test]
fn highlight_path_marks_regex_matches_and_path_filters() {
    let highlight = |raw: &str| {
        let query = Query::parse(raw).unwrap();
        highlight_path("/tmp/a12.txt", &Highlighter::new(&query))
    };
    assert_eq!(highlight(r"regex:\d+"), "/tmp/a*12*.txt");
    assert_eq!(highlight("path:tmp"), "/*tmp*/a12.txt");
    assert_eq!(highlight("tmp"), "/tmp/a12.txt");
}

/// An index with `paths` served by a ready daemon that keeps state in `state_dir`.
fn daemon_with(paths: &[(&str, bool)], state_dir: &Path) -> Daemon {
    let mut index = Index::new();
    for (path, is_dir) in paths {
        index.insert(path, *is_dir);
    }
    Daemon::new(index, DaemonStatus::Ready, "").with_run_history(state_dir)
}

fn changed(daemon: &Daemon, raw: &str) -> Vec<String> {
    let mut paths = query_paths(&daemon.index, raw).unwrap().0;
    paths.sort();
    paths
}

#[test]
fn live_events_record_recent_changes() {
    let root = visible_tempdir();
    let state = visible_tempdir();
    let path = |name: &str| root.path().join(name).to_str().unwrap().to_owned();
    let paths = |names: &[&str]| names.iter().map(|name| path(name)).collect::<Vec<_>>();
    fs::create_dir_all(root.path().join("dir")).unwrap();
    for name in ["dir/edited", "dir/quiet", "same", "gone"] {
        fs::write(root.path().join(name), b"1").unwrap();
    }
    let config = Config {
        roots: vec![root.path().to_path_buf()],
        ..Config::default_config()
    };
    let daemon = Daemon::new(Index::new(), DaemonStatus::Ready, "").with_run_history(state.path());
    let (index, _) = build_index(&config, &daemon);
    replace_index(&daemon, index);
    // The initial scan is not a change.
    assert!(changed(&daemon, "rc:").is_empty());

    let metadata = |name: &str| metadata_snapshot(&path(name));
    let apply = |changes: &[IndexChange]| {
        apply_changes(&daemon, changes, &config, &config.roots);
    };
    fs::create_dir(root.path().join("made")).unwrap();
    fs::write(root.path().join("made/inside"), b"1").unwrap();
    fs::remove_file(root.path().join("gone")).unwrap();
    apply(&[
        IndexChange::Create {
            path: path("made"),
            is_dir: true,
            metadata: metadata("made"),
            with_contents: true,
        },
        IndexChange::Modify {
            path: path("dir/edited"),
            metadata: metadata("dir/edited"),
        },
        IndexChange::Modify {
            path: path("not-indexed"),
            metadata: metadata("not-indexed"),
        },
        IndexChange::Modify {
            path: path("gone"),
            metadata: (0, 0, 0, 0),
        },
        IndexChange::Delete { path: path("gone") },
    ]);
    let expected = paths(&["dir/edited", "made", "made/inside"]);
    for raw in ["rc:", "rc:today", "rc:last5mins"] {
        assert_eq!(changed(&daemon, raw), expected, "{raw}");
    }
    assert!(changed(&daemon, "rc:yesterday").is_empty());

    // Moving a folder changes the folder; its contents keep their times.
    fs::rename(root.path().join("dir"), root.path().join("moved")).unwrap();
    apply(&[IndexChange::Move {
        from: path("dir"),
        to: path("moved"),
        is_dir: Some(true),
        from_reused: None,
    }]);
    let expected = paths(&["made", "made/inside", "moved", "moved/edited"]);
    assert_eq!(changed(&daemon, "rc:"), expected);

    // A rebuilt index still knows them.
    let (index, _) = build_index(&config, &daemon);
    replace_index(&daemon, index);
    assert_eq!(changed(&daemon, "rc:"), expected);
}

/// Stands in for fanotify, which reports everything in a new folder.
struct WholeFilesystemWatcher;
impl toge_core::sys::FsWatcher for WholeFilesystemWatcher {
    fn watch(&mut self, _: &Path) -> io::Result<()> {
        Ok(())
    }
    fn unwatch(&mut self, _: &Path) -> io::Result<()> {
        Ok(())
    }
    fn poll_events(&mut self) -> io::Result<Vec<toge_core::sys::WatchEvent>> {
        Ok(Vec::new())
    }
    fn reports_new_folder_contents(&self) -> bool {
        true
    }
}

/// A folder `dir` holding `edited`, changed at time 77, and `quiet`, with the
/// daemon that indexes it.
struct ChangedFolder {
    root: tempfile::TempDir,
    config: Config,
    scope: WatchScope,
    daemon: Daemon,
}

impl ChangedFolder {
    fn new() -> Self {
        let root = visible_tempdir();
        fs::create_dir(root.path().join("dir")).unwrap();
        fs::write(root.path().join("dir/edited"), b"1").unwrap();
        fs::write(root.path().join("dir/quiet"), b"1").unwrap();
        let config = Config {
            roots: vec![root.path().to_path_buf()],
            ..Config::default_config()
        };
        let nowhere = Path::new("/nonexistent");
        let scope = WatchScope::new(&config.roots, index_excludes(&config), nowhere, nowhere);
        let daemon = Daemon::new(Index::new(), DaemonStatus::Ready, "");
        let (mut index, _) = build_index(&config, &daemon);
        let edited = root.path().join("dir/edited");
        let id = index.id_by_path(edited.to_str().unwrap()).unwrap();
        index.record_change(id, 77);
        replace_index(&daemon, index);
        Self {
            root,
            config,
            scope,
            daemon,
        }
    }

    fn path(&self, name: &str) -> String {
        self.root.path().join(name).to_str().unwrap().to_owned()
    }

    fn rename(&self, from: &str, to: &str) -> toge_core::sys::WatchEvent {
        fs::rename(self.path(from), self.path(to)).unwrap();
        self.moved(from, to)
    }

    fn moved(&self, from: &str, to: &str) -> toge_core::sys::WatchEvent {
        toge_core::sys::WatchEvent::Move {
            from: self.path(from),
            to: self.path(to),
        }
    }

    fn apply(&self, events: Vec<toge_core::sys::WatchEvent>) {
        let changes = resolve_events(events, &self.scope, &WholeFilesystemWatcher);
        apply_changes(&self.daemon, &changes, &self.config, &self.scope.roots);
    }

    /// Every entry with its time, or 0 for one of just now.
    fn times(&self) -> Vec<(String, Option<i64>)> {
        let now = crate::current_unix_time();
        let state = self.daemon.index.read();
        let mut times: Vec<_> = state
            .index
            .iter()
            .map(|entry| {
                let time = entry.recent_change();
                let path = entry.path().split_off(self.path("").len());
                (
                    path,
                    time.map(|time| if now - time < 60 { 0 } else { time }),
                )
            })
            .collect();
        times.sort();
        times
    }

    fn assert_times(&self, expected: &[(&str, Option<i64>)]) {
        let expected: Vec<_> = expected
            .iter()
            .map(|&(path, time)| (path.to_owned(), time))
            .collect();
        assert_eq!(self.times(), expected);
    }
}

const RENAMED: [(&str, Option<i64>); 3] = [
    ("moved", Some(0)),
    ("moved/edited", Some(77)),
    ("moved/quiet", None),
];

/// Needs the capabilities for fanotify, and checks nothing without them.
#[test]
fn a_folder_renamed_under_fanotify_is_the_only_recent_change() {
    use toge_core::sys::{FanotifyWatcher, FsWatcher, WatchEvent};
    let folder = ChangedFolder::new();
    let Ok(mut watcher) = FanotifyWatcher::new() else {
        return;
    };
    if watcher.watch(folder.root.path()).is_err() {
        return;
    }
    let expected = folder.rename("dir", "moved");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut seen = false;
    while !seen && Instant::now() < deadline {
        watcher.wait_for_events(Duration::from_millis(50)).unwrap();
        let events: Vec<WatchEvent> = watcher.poll_events().unwrap();
        seen = events.contains(&expected);
        let changes = resolve_events(events, &folder.scope, &watcher);
        apply_changes(
            &folder.daemon,
            &changes,
            &folder.config,
            &folder.scope.roots,
        );
    }
    assert!(seen);
    folder.assert_times(&RENAMED);
}

#[test]
fn renamed_folders_keep_the_times_of_what_they_hold() {
    use toge_core::sys::WatchEvent;
    let folder = ChangedFolder::new();
    let event = folder.rename("dir", "moved");
    folder.apply(vec![event]);
    folder.assert_times(&RENAMED);

    // Renamed twice before the events are read.
    let folder = ChangedFolder::new();
    let events = vec![
        folder.rename("dir", "between"),
        folder.rename("between", "moved"),
    ];
    folder.apply(events);
    folder.assert_times(&RENAMED);

    // Renamed twice, with the two events arriving in separate watcher reads.
    let folder = ChangedFolder::new();
    let first = folder.rename("dir", "between");
    let second = folder.rename("between", "moved");
    folder.apply(vec![first]);
    folder.apply(vec![second]);
    folder.assert_times(&RENAMED);

    // Renamed twice and the original folder name recreated before applying.
    let folder = ChangedFolder::new();
    let first = folder.rename("dir", "between");
    let second = folder.rename("between", "moved");
    fs::create_dir(folder.path("dir")).unwrap();
    let recreated = WatchEvent::Create {
        path: folder.path("dir"),
        is_dir: true,
    };
    folder.apply(vec![first, second, recreated]);
    folder.assert_times(&[
        ("dir", Some(0)),
        ("moved", Some(0)),
        ("moved/edited", Some(77)),
        ("moved/quiet", None),
    ]);

    // Same sequence split across separate watcher reads: recreated `dir` must not
    // steal child timestamps before `between -> moved` arrives in the next read.
    let folder = ChangedFolder::new();
    let first = folder.rename("dir", "between");
    let second = folder.rename("between", "moved");
    fs::create_dir(folder.path("dir")).unwrap();
    let recreated = WatchEvent::Create {
        path: folder.path("dir"),
        is_dir: true,
    };
    folder.apply(vec![first]);
    folder.apply(vec![second, recreated]);
    folder.assert_times(&[
        ("dir", Some(0)),
        ("moved", Some(0)),
        ("moved/edited", Some(77)),
        ("moved/quiet", None),
    ]);

    // Into a folder made just before, whose scan already finds it.
    let folder = ChangedFolder::new();
    fs::create_dir(folder.path("new")).unwrap();
    let created = WatchEvent::Create {
        path: folder.path("new"),
        is_dir: true,
    };
    let event = folder.rename("dir", "new/dir");
    folder.apply(vec![created, event]);
    folder.assert_times(&[
        ("new", Some(0)),
        ("new/dir", Some(0)),
        ("new/dir/edited", Some(77)),
        ("new/dir/quiet", None),
    ]);

    // A file modified before the rename, named by where it is now.
    let folder = ChangedFolder::new();
    let event = folder.rename("dir", "moved");
    let path = folder.path("moved/quiet");
    folder.apply(vec![WatchEvent::Modify { path }, event]);
    folder.assert_times(&[
        ("moved", Some(0)),
        ("moved/edited", Some(77)),
        ("moved/quiet", Some(0)),
    ]);

    // Without knowing where it came from, only its contents' old times are lost.
    let folder = ChangedFolder::new();
    folder.rename("dir", "moved");
    folder.apply(vec![
        WatchEvent::Delete {
            path: folder.path("dir"),
        },
        WatchEvent::MovedIn {
            path: folder.path("moved"),
            is_dir: true,
        },
    ]);
    folder.assert_times(&[
        ("moved", Some(0)),
        ("moved/edited", None),
        ("moved/quiet", None),
    ]);
}

#[test]
fn renames_the_kernel_merged_leave_the_index_as_the_disk() {
    // dir -> moved -> dir -> moved, the last merged into the first.
    let folder = ChangedFolder::new();
    folder.rename("dir", "moved");
    folder.apply(vec![
        folder.moved("dir", "moved"),
        folder.moved("moved", "dir"),
    ]);
    folder.assert_times(&RENAMED);

    // Same merged sequence split across separate watcher reads.
    let folder = ChangedFolder::new();
    folder.rename("dir", "moved");
    folder.apply(vec![folder.moved("dir", "moved")]);
    folder.apply(vec![folder.moved("moved", "dir")]);
    folder.assert_times(&RENAMED);

    // A new file took the old name; its creation is merged into an earlier event.
    let folder = ChangedFolder::new();
    let event = folder.rename("dir/quiet", "dir/quiet.bak");
    fs::write(folder.path("dir/quiet"), b"2").unwrap();
    folder.apply(vec![event]);
    folder.assert_times(&[
        ("dir", None),
        ("dir/edited", Some(77)),
        ("dir/quiet", Some(0)),
        ("dir/quiet.bak", Some(0)),
    ]);

    // Deleted after the rename, without an event of its own.
    let folder = ChangedFolder::new();
    let event = folder.rename("dir", "moved");
    fs::remove_dir_all(folder.path("moved")).unwrap();
    folder.apply(vec![event]);
    folder.assert_times(&[]);

    // Moved to a hidden destination that is gone before the read, while a
    // recreated visible source already took the old name.
    let folder = ChangedFolder::new();
    fs::create_dir(folder.path(".cache")).unwrap();
    let event = folder.rename("dir/quiet", ".cache/tmp");
    fs::remove_file(folder.path(".cache/tmp")).unwrap();
    fs::write(folder.path("dir/quiet"), b"2").unwrap();
    folder.apply(vec![event]);
    folder.assert_times(&[
        ("dir", None),
        ("dir/edited", Some(77)),
        ("dir/quiet", Some(0)),
    ]);

    // A renamed link to a folder is still not a folder.
    let folder = ChangedFolder::new();
    std::os::unix::fs::symlink(folder.path("dir"), folder.path("link")).unwrap();
    let event = folder.rename("link", "renamed");
    folder.apply(vec![event]);
    folder.assert_times(&[
        ("dir", None),
        ("dir/edited", Some(77)),
        ("dir/quiet", None),
        ("renamed", Some(0)),
    ]);
}

#[test]
fn a_run_history_that_cannot_be_saved_is_left_alone() {
    use toge_core::run_history::FILE_NAME;
    let state = visible_tempdir();
    // Here a folder is in the way of the file.
    let broken = visible_tempdir();
    fs::create_dir(broken.path().join(FILE_NAME)).unwrap();
    let entries = [("/r/a", false), ("/r/b", false)];
    let daemon = daemon_with(&entries, state.path());
    let config = Config::default_config();
    let request =
        |request: Request, dir: &Path| handle_request(request, dir, &config, &daemon, None);
    let record = |path: &str| Request::RecordRun {
        paths: vec![path.into()],
    };
    assert_eq!(request(record("/r/a"), state.path()), Response::Ok);
    for failing in [Request::ClearRunHistory, record("/r/b")] {
        let response = request(failing, broken.path());
        assert!(matches!(response, Response::Error(_)), "{response:?}");
        assert_eq!(changed(&daemon, "runcount:"), ["/r/a"]);
    }
    assert_eq!(request(record("/r/a"), state.path()), Response::Ok);
    assert_eq!(changed(&daemon, "runcount:2"), ["/r/a"]);
    let restarted = daemon_with(&entries, state.path());
    assert_eq!(changed(&restarted, "runcount:"), ["/r/a"]);
    assert_eq!(changed(&restarted, "runcount:2"), ["/r/a"]);
}

#[test]
fn recorded_runs_are_searchable_persistent_and_clearable() {
    use toge_core::run_history::FILE_NAME;
    let state = visible_tempdir();
    let entries = [("/r/a", false), ("/r/b", false), ("/r/dir", true)];
    let daemon = daemon_with(&entries, state.path());
    let config = Config::default_config();
    let request = |daemon: &Daemon, request: Request| {
        handle_request(request, state.path(), &config, daemon, None)
    };
    let record = |paths: &[&str]| Request::RecordRun {
        paths: paths.iter().map(ToString::to_string).collect(),
    };
    assert_eq!(
        request(
            &daemon,
            record(&["/r/b", "/r/dir", "relative", "/r/unindexed"])
        ),
        Response::Ok
    );
    assert_eq!(request(&daemon, record(&["/r/b"])), Response::Ok);
    let ranked = |daemon: &Daemon, raw: &str| query_paths(&daemon.index, raw).unwrap().0;
    let raw = "runcount:>0 sort:run-count-desc";
    assert_eq!(ranked(&daemon, raw), ["/r/b", "/r/dir"]);
    assert_eq!(ranked(&daemon, "runcount:>=2"), ["/r/b"]);
    assert_eq!(ranked(&daemon, "runcount:0"), ["/r/a"]);
    let file = state.path().join(FILE_NAME);
    let mode = fs::metadata(&file).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // A restarted daemon reads the same counts, also for an index built later.
    let restarted = daemon_with(&[], state.path());
    let mut index = Index::new();
    index.insert("/r/unindexed", false);
    index.insert("/r/b", false);
    replace_index(&restarted, index);
    assert_eq!(ranked(&restarted, raw), ["/r/b", "/r/unindexed"]);

    assert_eq!(request(&restarted, Request::ClearRunHistory), Response::Ok);
    assert!(ranked(&restarted, raw).is_empty());
    assert_eq!(fs::read_to_string(&file).unwrap(), "");
}
