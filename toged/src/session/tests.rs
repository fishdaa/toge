use super::*;
use crate::replace_index;
use std::fs;
use toge_core::ipc::DaemonStatus;
use toge_core::ipc::session::SessionClient;

fn daemon(paths: &[(&str, u64)]) -> Daemon {
    let mut index = Index::new();
    for (path, size) in paths {
        index.insert_with_metadata(path, false, *size, 1_700_000_000 + size.cast_signed(), 1, 1);
    }
    Daemon::new(index, DaemonStatus::Ready, "")
}

fn modified_of(st: &Daemon, path: &str) -> i64 {
    let state = st.index.read();
    state
        .index
        .entry(state.index.id_by_path(path).unwrap())
        .modified
}

fn open(st: &Daemon, raw: &str, sort: Option<(SortKey, bool)>) -> Session {
    Session::open(
        st,
        &SessionOpen {
            raw: raw.into(),
            sort,
        },
        false,
        None,
    )
    .unwrap()
}

fn fetch_paths(
    session: &mut Session,
    st: &Daemon,
    env: &SessionEnv,
    offset: usize,
    len: usize,
) -> Vec<String> {
    match session.handle(st, SessionRequest::Fetch { offset, len }, env) {
        SessionResponse::Rows { rows, .. } => rows.into_iter().map(|row| row.path).collect(),
        other => panic!("unexpected {other:?}"),
    }
}

fn locate(session: &mut Session, st: &Daemon, env: &SessionEnv, path: &str) -> Option<usize> {
    match session.handle(st, SessionRequest::Locate { path: path.into() }, env) {
        SessionResponse::Located { position, .. } => position,
        other => panic!("unexpected {other:?}"),
    }
}

#[test]
fn session_serves_ranges_resorts_and_locates_without_copying_results() {
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[
        ("/r/b.mkv", 20),
        ("/r/a.mkv", 30),
        ("/r/c.txt", 1),
        ("/r/d.mkv", 10),
    ]);
    let mut session = open(&st, ".mkv", Some((SortKey::Name, true)));
    assert_eq!(
        session.state(),
        SessionState {
            generation: 1,
            total_count: 3,
            total_size: 60
        }
    );
    assert_eq!(
        fetch_paths(&mut session, &st, &env, 0, 2),
        ["/r/a.mkv", "/r/b.mkv"]
    );
    assert_eq!(fetch_paths(&mut session, &st, &env, 2, 10), ["/r/d.mkv"]);
    assert!(fetch_paths(&mut session, &st, &env, 9, 10).is_empty());
    assert!(matches!(
        session.handle(
            &st,
            SessionRequest::Fetch {
                offset: 0,
                len: MAX_SESSION_FETCH + 1
            },
            &env
        ),
        SessionResponse::Error(_)
    ));

    let resorted = session.handle(
        &st,
        SessionRequest::Resort {
            sort: Some((SortKey::Size, false)),
        },
        &env,
    );
    assert_eq!(resorted.state().unwrap().generation, 2);
    assert_eq!(
        fetch_paths(&mut session, &st, &env, 0, 3),
        ["/r/a.mkv", "/r/b.mkv", "/r/d.mkv"]
    );
    assert_eq!(locate(&mut session, &st, &env, "/r/d.mkv"), Some(2));
    assert_eq!(locate(&mut session, &st, &env, "/r/c.txt"), None);
    assert_eq!(locate(&mut session, &st, &env, "/missing"), None);
}

#[test]
fn removals_rebuild_before_stale_ids_can_be_served() {
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[("/r/a.mkv", 1), ("/r/b.mkv", 2), ("/r/z.txt", 3)]);
    let mut session = open(&st, ".mkv", Some((SortKey::Name, true)));
    // Removing an early entry swaps the last entry (z.txt) into its ID slot.
    assert!(st.index.write().index.remove("/r/a.mkv"));
    let response = session.handle(&st, SessionRequest::Fetch { offset: 0, len: 8 }, &env);
    let SessionResponse::Rows { state, rows, .. } = response else {
        panic!("expected rows");
    };
    assert_eq!(state.generation, 2);
    assert_eq!(state.total_count, 1);
    assert_eq!(rows[0].path, "/r/b.mkv");
}

#[test]
fn sync_picks_up_additions_only_after_the_refresh_interval() {
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[("/r/a.mkv", 1)]);
    let mut session = open(&st, ".mkv", None);
    st.index
        .write()
        .index
        .insert_with_metadata("/r/new.mkv", false, 5, 1_700_000_005, 1, 1);
    let state = session
        .handle(&st, SessionRequest::Sync, &env)
        .state()
        .unwrap();
    assert_eq!((state.generation, state.total_count), (1, 1));
    session.built_at -= SYNC_MIN_INTERVAL;
    let state = session
        .handle(&st, SessionRequest::Sync, &env)
        .state()
        .unwrap();
    assert_eq!((state.generation, state.total_count), (2, 2));
    // Nothing changed since: no rebuild, the generation is stable.
    session.built_at -= SYNC_MIN_INTERVAL;
    let state = session
        .handle(&st, SessionRequest::Sync, &env)
        .state()
        .unwrap();
    assert_eq!(state.generation, 2);
}

#[test]
fn sync_rebuilds_on_metadata_changes_only_when_they_matter() {
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[("/r/a.mkv", 1), ("/r/b.mkv", 2)]);
    let mut by_name = open(&st, ".mkv", None);
    let mut by_size = open(&st, ".mkv", Some((SortKey::Size, false)));
    let mut sized = open(&st, ".mkv size:>2", None);
    // A growing file, as a download or a log would be.
    st.index
        .write()
        .index
        .insert_with_metadata("/r/a.mkv", false, 10, 1_700_000_001, 1, 1);
    for session in [&mut by_name, &mut by_size, &mut sized] {
        session.built_at -= SYNC_MIN_INTERVAL;
    }
    let state = by_name
        .handle(&st, SessionRequest::Sync, &env)
        .state()
        .unwrap();
    assert_eq!((state.generation, state.total_size), (1, 12));
    let state = by_size
        .handle(&st, SessionRequest::Sync, &env)
        .state()
        .unwrap();
    assert_eq!(state.generation, 2);
    assert_eq!(
        by_size.ids[0],
        st.index.read().index.id_by_path("/r/a.mkv").unwrap()
    );
    let state = sized
        .handle(&st, SessionRequest::Sync, &env)
        .state()
        .unwrap();
    assert_eq!((state.generation, state.total_count), (2, 1));
}

#[test]
fn reindex_replacement_invalidates_sessions() {
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[("/r/a.mkv", 1), ("/r/b.mkv", 2)]);
    let mut session = open(&st, ".mkv", Some((SortKey::Name, true)));
    let mut replacement = Index::new();
    replacement.insert_with_metadata("/r/c.mkv", false, 3, 1_700_000_003, 1, 1);
    replace_index(&st, replacement);
    assert_eq!(fetch_paths(&mut session, &st, &env, 0, 8), ["/r/c.mkv"]);
}

#[test]
fn reconcile_applies_client_changes_within_roots_only() {
    let root = tempfile::Builder::new()
        .prefix("toged-session-")
        .tempdir_in(std::env::temp_dir())
        .unwrap();
    let outside = tempfile::tempdir_in(std::env::temp_dir()).unwrap();
    let mut config = Config::default_config();
    config.roots = vec![root.path().to_path_buf()];
    let state_dir = root.path().join(".state");
    let env = SessionEnv::new(&config, &state_dir, &state_dir);
    let old = root.path().join("old.mkv");
    let new = root.path().join("new.mkv");
    let stray = outside.path().join("stray.mkv");
    fs::write(&old, b"x").unwrap();
    fs::write(&stray, b"x").unwrap();
    let old = old.to_str().unwrap();
    let new_path = new.to_str().unwrap();
    let st = daemon(&[]);
    st.index.write().index.insert(old, false);
    let mut session = open(&st, ".mkv", None);
    assert_eq!(session.state().total_count, 1);

    fs::rename(old, &new).unwrap();
    let state = session
        .handle(
            &st,
            SessionRequest::Reconcile {
                paths: vec![old.into(), new_path.into(), stray.to_str().unwrap().into()],
            },
            &env,
        )
        .state()
        .unwrap();
    assert_eq!(state.total_count, 1);
    assert_eq!(fetch_paths(&mut session, &st, &env, 0, 8), [new_path]);
    assert!(
        st.index
            .read()
            .index
            .id_by_path(stray.to_str().unwrap())
            .is_none()
    );

    fs::remove_file(&new).unwrap();
    let state = session
        .handle(
            &st,
            SessionRequest::Reconcile {
                paths: vec![new_path.into(), "relative.mkv".into()],
            },
            &env,
        )
        .state()
        .unwrap();
    assert_eq!(state.total_count, 0);
}

#[test]
fn reconcile_skips_paths_the_index_excludes() {
    let root = tempfile::Builder::new()
        .prefix("toged-session-")
        .tempdir_in(std::env::temp_dir())
        .unwrap();
    let mut config = Config::default_config();
    config.roots = vec![root.path().to_path_buf()];
    config.exclude_folders = vec!["build".into()];
    config.exclude_patterns = vec!["*.tmp".into()];
    let state_dir = root.path().join(".state");
    let env = SessionEnv::new(&config, &state_dir, &state_dir);
    fs::create_dir(root.path().join("build")).unwrap();
    let in_excluded_folder = root.path().join("build").join("out.mkv");
    let excluded_name = root.path().join("clip.tmp");
    let kept = root.path().join("kept.mkv");
    for path in [&in_excluded_folder, &excluded_name, &kept] {
        fs::write(path, b"x").unwrap();
    }
    let st = daemon(&[]);
    let mut session = open(&st, "", None);

    session.handle(
        &st,
        SessionRequest::Reconcile {
            paths: [&in_excluded_folder, &excluded_name, &kept]
                .map(|path| path.to_str().unwrap().to_string())
                .to_vec(),
        },
        &env,
    );
    assert!(
        st.index
            .read()
            .index
            .id_by_path(in_excluded_folder.to_str().unwrap())
            .is_none()
    );
    assert!(
        st.index
            .read()
            .index
            .id_by_path(excluded_name.to_str().unwrap())
            .is_none()
    );
    assert!(
        st.index
            .read()
            .index
            .id_by_path(kept.to_str().unwrap())
            .is_some()
    );
}

#[test]
fn served_session_answers_until_the_client_disconnects() {
    let config = Config::default_config();
    let state = daemon(&[("/r/a.mkv", 1), ("/r/b.mkv", 2)]);
    let (client, mut daemon_side) = UnixStream::pair().unwrap();
    std::thread::scope(|scope| {
        let server = scope.spawn(|| {
            let bytes = read_frame(&mut daemon_side, 1 << 20).unwrap().unwrap();
            let toge_core::ipc::Request::OpenSession(open) =
                toge_core::ipc::Request::decode(&bytes).unwrap()
            else {
                panic!("expected open");
            };
            let dir = Path::new("/nonexistent");
            let env = SessionEnv::new(&config, dir, dir);
            serve_session(&mut daemon_side, &open, &env, &state)
        });
        let mut session = SessionClient::open(
            client,
            SessionOpen {
                raw: ".mkv".into(),
                sort: Some((SortKey::Size, false)),
            },
        )
        .unwrap();
        assert_eq!(session.state().total_count, 2);
        let SessionResponse::Rows { rows, .. } = session
            .request(&SessionRequest::Fetch { offset: 1, len: 1 })
            .unwrap()
        else {
            panic!("expected rows");
        };
        assert_eq!(rows[0].path, "/r/a.mkv");
        // The index lock is free between requests.
        drop(state.index.write());
        drop(session);
        server.join().unwrap().unwrap();
    });
}

#[test]
fn opening_before_ready_reports_an_error() {
    let st = daemon(&[]);
    st.status().status = DaemonStatus::Indexing;
    assert!(
        Session::open(
            &st,
            &SessionOpen {
                raw: String::new(),
                sort: None
            },
            false,
            None,
        )
        .is_err()
    );
}

#[test]
fn superseded_open_is_skipped_without_running_the_query() {
    let config = Config::default_config();
    let state = daemon(&[("/r/a.mkv", 1)]);
    let (client, mut daemon_side) = UnixStream::pair().unwrap();
    client.shutdown(std::net::Shutdown::Both).unwrap();
    assert!(client_gone(&daemon_side));
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let open = SessionOpen {
        raw: ".mkv".into(),
        sort: None,
    };
    serve_session(&mut daemon_side, &open, &env, &state).unwrap();
    // No session was built, so the shared order cache was never populated.
    assert!(format!("{:?}", state.index.read().orders.lock().unwrap()).contains("name: None"));
    let (live, _peer) = UnixStream::pair().unwrap();
    assert!(!client_gone(&live));
}

#[test]
fn progressive_open_previews_before_sort_and_keeps_exact_final_results() {
    let paths: Vec<_> = (0..600u64)
        .rev()
        .map(|i| (format!("/r/{i:04}.txt"), i))
        .collect();
    let refs: Vec<_> = paths
        .iter()
        .map(|(path, size)| (path.as_str(), *size))
        .collect();
    let st = daemon(&refs);
    let request = SessionOpen {
        raw: "txt".into(),
        sort: Some((SortKey::Name, true)),
    };
    let mut previews = Vec::new();
    let session =
        Session::open_preview(&st, &request, false, None, Duration::ZERO, |index, ids| {
            assert!(ids.len() <= SESSION_PREVIEW_ROWS);
            if !ids.is_empty() {
                previews.push(index.entry(ids[0]).path());
            }
            Ok(())
        })
        .unwrap();
    assert_eq!(previews[0], "/r/0599.txt");
    assert_eq!(session.state().total_count, 600);
    assert_eq!(session.state().total_size, (0..600u64).sum());
    assert_eq!(
        st.index.read().index.entry(session.ids[0]).path(),
        "/r/0000.txt"
    );
    assert_eq!(session.ids, open(&st, "txt", request.sort).ids);
    let mut calls = 0;
    let error = Session::open_preview(&st, &request, false, None, Duration::ZERO, |_, _| {
        calls += 1;
        Err(io::Error::other("cancelled"))
    })
    .err()
    .unwrap();
    assert_eq!(error.to_string(), "cancelled");
    assert_eq!(calls, 1);
}

#[test]
fn progressive_wire_session_switches_from_preview_to_sorted_pages() {
    let config = Config::default_config();
    let state = daemon(&[("/r/z.txt", 2), ("/r/a.txt", 1)]);
    std::thread::scope(|scope| {
        let (client, mut server) = UnixStream::pair().unwrap();
        let (state, config) = (&state, &config);
        let daemon = scope.spawn(move || {
            let bytes = read_frame(&mut server, MAX_SESSION_FRAME_SIZE)?.unwrap();
            let toge_core::ipc::Request::OpenSessionPreview(open) =
                toge_core::ipc::Request::decode(&bytes).unwrap()
            else {
                panic!("expected progressive open")
            };
            let dir = Path::new("/nonexistent");
            let env = SessionEnv::new(config, dir, dir);
            serve_session_with_preview(&mut server, &open, &env, state, true)
        });
        let mut previewed = false;
        let mut session = SessionClient::open_with_preview(
            client,
            SessionOpen {
                raw: "txt".into(),
                sort: Some((SortKey::Name, true)),
            },
            |rows| {
                assert_eq!(rows[0].path, "/r/z.txt");
                previewed = true;
                Ok(())
            },
        )
        .unwrap();
        assert!(previewed);
        assert_eq!(session.state().total_count, 2);
        let SessionResponse::Rows { rows, .. } = session
            .request(&SessionRequest::Fetch { offset: 0, len: 2 })
            .unwrap()
        else {
            panic!("expected sorted rows")
        };
        assert_eq!(rows[0].path, "/r/a.txt");
        drop(session);
        daemon.join().unwrap().unwrap();
    });
}

#[test]
fn date_sessions_use_indexed_metadata_and_sync_watcher_changes() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    fs::write(&a, "a").unwrap();
    fs::write(&b, "b").unwrap();
    let (a, b) = (a.to_str().unwrap(), b.to_str().unwrap());
    let st = daemon(&[(a, 1), (b, 2)]);
    // Deliberately distinct indexed timestamps: querying must not overwrite
    // watcher-maintained values with another full filesystem scan.
    st.index
        .write()
        .index
        .insert_with_metadata(a, false, 1, 20, 30, 40);
    st.index
        .write()
        .index
        .insert_with_metadata(b, false, 2, 10, 20, 30);
    let mut session = open(&st, "", Some((SortKey::Modified, true)));
    assert_eq!(modified_of(&st, a), 20);
    assert_eq!(session.ids[0], st.index.read().index.id_by_path(b).unwrap());
    let config = Config::default_config();
    let env = SessionEnv::new(&config, dir.path(), dir.path());
    session.resort(&st.index, Some((SortKey::Modified, false)), true);
    assert_eq!(session.ids[0], st.index.read().index.id_by_path(a).unwrap());
    // The watcher updates an existing entry rather than adding/removing it.
    st.index
        .write()
        .index
        .insert_with_metadata(b, false, 2, 50, 20, 30);
    session.built_at = Instant::now().checked_sub(Duration::from_secs(2)).unwrap();
    session.handle(&st, SessionRequest::Sync, &env);
    assert_eq!(session.ids[0], st.index.read().index.id_by_path(b).unwrap());
    let before = modified_of(&st, a);
    Session::open_preview(
        &st,
        &SessionOpen {
            raw: String::new(),
            sort: Some((SortKey::Modified, true)),
        },
        true,
        None,
        Duration::ZERO,
        |_, _| Ok(()),
    )
    .unwrap();
    assert_eq!(modified_of(&st, a), before);
}

#[test]
fn stalled_preview_reader_does_not_hold_the_index_lock() {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let path = format!("/r/{}.txt", "a".repeat(20_000));
    let config = Config::default_config();
    let state = daemon(&[(&path, 1)]);
    let (mut client, mut server) = UnixStream::pair().unwrap();
    let buffer: libc::c_int = 4096;
    // SAFETY: the socket is live and the option points to a valid integer.
    assert_eq!(
        unsafe {
            libc::setsockopt(
                server.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&raw const buffer).cast(),
                libc::socklen_t::try_from(std::mem::size_of_val(&buffer)).unwrap(),
            )
        },
        0
    );
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    std::thread::scope(|scope| {
        let producer = scope.spawn(|| {
            let dir = Path::new("/nonexistent");
            let env = SessionEnv::new(&config, dir, dir);
            serve_session_with_preview(
                &mut server,
                &SessionOpen {
                    raw: "txt".into(),
                    sort: None,
                },
                &env,
                &state,
                true,
            )
        });
        // The first frame cannot fit in the tiny send buffer. Leave its body
        // unread so the preview writer stays blocked while checking the lock.
        let mut header = [0; 8];
        client.read_exact(&mut header).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut unlocked = false;
        while Instant::now() < deadline {
            if state.index.try_write().is_some() {
                unlocked = true;
                break;
            }
            std::thread::yield_now();
        }
        client.shutdown(std::net::Shutdown::Both).unwrap();
        assert!(producer.join().unwrap().is_err());
        assert!(unlocked, "socket backpressure kept the shared index locked");
    });
}

#[test]
fn open_preview_rematches_when_an_insert_lands_during_preview_handoff() {
    let dir = tempfile::tempdir().unwrap();
    let a = dir.path().join("a.txt");
    let b = dir.path().join("b.txt");
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();

    let mut index = Index::new();
    index.insert(a.to_str().unwrap(), false);
    let daemon = Daemon::new(index, DaemonStatus::Ready, "ready");
    let open = SessionOpen {
        raw: "dm:today .txt".into(),
        sort: Some((SortKey::Name, true)),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let daemon_ref = &daemon;
    let b_path = b.to_str().unwrap().to_string();
    let session = std::thread::scope(|scope| {
        let writer = scope.spawn(move || {
            if rx.recv().is_err() {
                return;
            }
            let mut st = daemon_ref.index.write();
            st.index.insert(&b_path, false);
        });
        let mut tx = Some(tx);
        let session =
            Session::open_preview(&daemon, &open, false, None, Duration::ZERO, move |_, _| {
                if let Some(tx) = tx.take() {
                    tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(30));
                }
                Ok(())
            })
            .unwrap();
        writer.join().unwrap();
        session
    });
    // Either the writer landed during the preview lock handoff (open_preview
    // rematched immediately -> 2) or after open_preview released its final read
    // lock (session keeps the pre-insert revision, so Sync will rebuild).
    // In neither case may the session stamp the post-insert revision on 1 row.
    let index_rev = daemon.index.read().index.revision();
    assert!(
        session.state().total_count == 2 || session.revision < index_rev,
        "stale session stamped with post-insert revision: count={}, session.rev={}, index.rev={index_rev}",
        session.state().total_count,
        session.revision,
    );
}

/// Open over a socket pair with the first page inline, collecting previews.
fn open_page(
    state: &Daemon,
    raw: &str,
    sort: Option<(SortKey, bool)>,
    rows: usize,
    check: impl FnOnce(SessionClient<UnixStream>, Vec<SessionRow>, usize),
) {
    let config = Config::default_config();
    let (client, mut server) = UnixStream::pair().unwrap();
    std::thread::scope(|scope| {
        let daemon = scope.spawn(|| {
            let bytes = read_frame(&mut server, MAX_SESSION_FRAME_SIZE)?.unwrap();
            let toge_core::ipc::Request::OpenSessionPage { open, rows } =
                toge_core::ipc::Request::decode(&bytes).unwrap()
            else {
                panic!("expected an open with a page")
            };
            let dir = Path::new("/nonexistent");
            let env = SessionEnv::new(&config, dir, dir);
            serve_session_with_page(&mut server, &open, &env, state, rows)
        });
        let mut previews = 0;
        let open = SessionOpen {
            raw: raw.into(),
            sort,
        };
        let (session, page) = SessionClient::open_with_page(client, open, rows, |rows| {
            assert!(!rows.is_empty());
            previews += 1;
            Ok(())
        })
        .unwrap();
        check(session, page, previews);
        daemon.join().unwrap().unwrap();
    });
}

#[test]
fn page_open_matches_a_plain_open_followed_by_a_fetch() {
    let paths: Vec<_> = (0..600u64)
        .rev()
        .map(|i| (format!("/r/{i:04}.txt"), i + 1))
        .collect();
    let refs: Vec<_> = paths
        .iter()
        .map(|(path, size)| (path.as_str(), *size))
        .collect();
    let st = daemon(&refs);
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    for (raw, sort) in [
        ("txt", Some((SortKey::Name, true))),
        ("", Some((SortKey::Size, false))),
        ("0042", None),
        ("no such file", None),
    ] {
        let mut plain = open(&st, raw, sort);
        let expected = plain.handle(
            &st,
            SessionRequest::Fetch {
                offset: 0,
                len: 256,
            },
            &env,
        );
        open_page(&st, raw, sort, 256, |mut session, page, _| {
            let state = session.state();
            assert_eq!(
                SessionResponse::Rows {
                    state,
                    offset: 0,
                    rows: page
                },
                expected
            );
            // The connection goes on as an ordinary session.
            session.request(&SessionRequest::Sync).unwrap();
            assert_eq!(session.state(), state);
        });
    }
}

#[test]
fn previews_wait_for_the_delay_or_for_slow_metadata_reads() {
    let paths: Vec<_> = (0..2000).map(|i| format!("/r/{i:04}.txt")).collect();
    let refs: Vec<_> = paths.iter().map(|path| (path.as_str(), 0)).collect();
    let st = daemon(&refs);
    let previewed = |sort, index_size, delay| {
        let mut rows = 0;
        let mut checks = 0;
        let request = SessionOpen {
            raw: "txt".into(),
            sort: Some((sort, true)),
        };
        let session = Session::open_preview(&st, &request, index_size, None, delay, |_, ids| {
            checks += 1;
            rows = rows.max(ids.len());
            Ok(())
        })
        .unwrap();
        assert_eq!(session.state().total_count, 2000);
        // Cancellation is still checked while previews are held back.
        assert!(checks > 1);
        rows
    };
    let never = Duration::from_hours(1);
    assert_eq!(previewed(SortKey::Name, true, never), 0);
    assert_eq!(
        previewed(SortKey::Name, true, Duration::ZERO),
        SESSION_PREVIEW_ROWS
    );
    // Sizes are unknown, so sorting by size has to stat every match.
    assert_eq!(previewed(SortKey::Size, true, never), SESSION_PREVIEW_ROWS);
}

#[test]
fn duplicate_sessions_skip_previews_and_follow_size_changes() {
    let st = daemon(&[("/r/a", 5), ("/r/b", 5), ("/r/c", 6), ("/r/d/a", 7)]);
    let previewed = |raw: &str| {
        let open = SessionOpen {
            raw: raw.into(),
            sort: None,
        };
        let mut most = 0;
        let session = Session::open_preview(&st, &open, true, None, Duration::ZERO, |_, ids| {
            most = most.max(ids.len());
            Ok(())
        })
        .unwrap();
        (session.state().total_count, most)
    };
    assert_eq!(previewed("sizedupe:"), (2, 2));
    assert_eq!(previewed("dupe:").0, 2);

    let open_sized = SessionOpen {
        raw: "sizedupe:".into(),
        sort: None,
    };
    let session = Session::open(&st, &open_sized, true, None).unwrap();
    assert!(session.depends_on_metadata());
    let error = Session::open(&st, &open_sized, false, None).err().unwrap();
    assert!(error.contains("sizedupe:"), "{error}");
}

#[test]
fn open_sessions_follow_changes_and_runs_and_drop_expired_ones() {
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[("/r/a", 1), ("/r/b", 2), ("/r/c", 3)]);
    let now = crate::current_unix_time();
    let mut recent = open(&st, "rc:last5mins", None);
    let mut ranked = open(&st, "", Some((SortKey::RunCount, false)));
    let mut plain = open(&st, "", Some((SortKey::Name, true)));
    let sync = |session: &mut Session| {
        session.built_at = Instant::now().checked_sub(Duration::from_mins(1)).unwrap();
        session.handle(&st, SessionRequest::Sync, &env).state()
    };
    assert_eq!(recent.state().total_count, 0);
    {
        let mut state = st.index.write();
        state.index.record_change(1, now);
        state.index.set_run_counts([("/r/c", 2)]);
    }
    assert_eq!(sync(&mut recent).unwrap().total_count, 1);
    assert_eq!(fetch_paths(&mut recent, &st, &env, 0, 9), ["/r/b"]);
    sync(&mut ranked);
    assert_eq!(fetch_paths(&mut ranked, &st, &env, 0, 1), ["/r/c"]);
    // Other searches are not rebuilt for this, nor these without a reason.
    assert_eq!(sync(&mut plain).unwrap().generation, 1);
    let generation = recent.state().generation;
    assert_eq!(sync(&mut recent).unwrap().generation, generation);

    // Six minutes later, without any further change.
    st.index.write().index.record_change(1, now - 360);
    recent.activity_revision = st.index.read().index.activity_revision();
    assert_eq!(sync(&mut recent).unwrap().total_count, 0);
}

#[test]
fn open_sessions_follow_calendar_periods_past_midnight() {
    thread_local! {
        static NOW: std::cell::Cell<i64> = const { std::cell::Cell::new(0) };
    }
    const MIDNIGHT: i64 = 20_000 * 86_400;
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[("/r/before", 1), ("/r/evening", 2), ("/r/never", 3)]);
    {
        let index = &mut st.index.write().index;
        index.record_change(0, MIDNIGHT - 86_400 - 60);
        index.record_change(1, MIDNIGHT - 60);
    }
    let sync = |session: &mut Session, now: i64| {
        NOW.set(now);
        session.built_at = Instant::now().checked_sub(Duration::from_mins(1)).unwrap();
        let state = session.handle(&st, SessionRequest::Sync, &env).state();
        (
            state.unwrap().generation,
            fetch_paths(session, &st, &env, 0, 9),
        )
    };
    let (before, evening) = (String::from("/r/before"), String::from("/r/evening"));
    // Results just before and just after midnight, without any new event.
    for (raw, late, early) in [
        ("rc:yesterday", vec![before.clone()], vec![evening.clone()]),
        (
            "rc:<today",
            vec![before.clone()],
            vec![before.clone(), evening.clone()],
        ),
        (
            "rc:<=yesterday",
            vec![before.clone()],
            vec![before.clone(), evening.clone()],
        ),
        ("rc:today", vec![evening.clone()], vec![]),
        ("rc:>yesterday", vec![evening.clone()], vec![]),
        ("rc:last5mins", vec![evening.clone()], vec![evening.clone()]),
        (
            "rc:",
            vec![before.clone(), evening.clone()],
            vec![before.clone(), evening.clone()],
        ),
    ] {
        let mut session = open(&st, raw, None);
        session.clock = || NOW.get();
        NOW.set(MIDNIGHT - 30);
        session.build(&st.index, false);
        let built = session.state().generation;
        assert_eq!(sync(&mut session, MIDNIGHT - 1), (built, late.clone()));
        // The query runs again only if that can change the results.
        let rebuilt = built + u64::from(late != early);
        let expected = (rebuilt, early);
        assert_eq!(sync(&mut session, MIDNIGHT), expected, "{raw}");
        assert_eq!(sync(&mut session, MIDNIGHT + 60), expected, "{raw}");
    }
}

#[test]
fn reconciling_a_path_keeps_its_recent_change() {
    let root = tempfile::Builder::new()
        .prefix("toged-test-")
        .tempdir()
        .unwrap();
    let file = root.path().join("renamed.txt");
    fs::write(&file, b"1").unwrap();
    let file = file.to_str().unwrap();
    let config = Config {
        roots: vec![root.path().to_path_buf()],
        ..Config::default_config()
    };
    let dir = Path::new("/nonexistent");
    let env = SessionEnv::new(&config, dir, dir);
    let st = daemon(&[(file, 1)]);
    st.index.write().index.record_change(0, 77);
    let mut session = open(&st, "rc:", None);
    let paths = vec![file.to_owned()];
    session.handle(&st, SessionRequest::Reconcile { paths }, &env);
    assert_eq!(fetch_paths(&mut session, &st, &env, 0, 9), [file]);
}
