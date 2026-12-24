use super::*;
use crate::{Daemon, handle_query, replace_index, stream_results};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use toge_core::config::Config;
use toge_core::ipc::session::{SessionOpen, SessionRequest, SessionResponse};
use toge_core::ipc::{
    DaemonStatus, OutputFormat, QueryRequest, Response, StreamOrder, StreamQueryRequest,
    stream_query,
};
use toge_core::sort::SortKey;

struct Files {
    dir: tempfile::TempDir,
    daemon: Daemon,
}

impl Files {
    fn new(files: &[(&str, &[u8])]) -> Self {
        let dir = tempfile::Builder::new()
            .prefix("toged-content-")
            .tempdir()
            .unwrap();
        let daemon = Daemon::new(Index::new(), DaemonStatus::Ready, "")
            .with_roots(&[dir.path().to_path_buf()]);
        Self { dir, daemon }.with(files)
    }

    fn with(self, files: &[(&str, &[u8])]) -> Self {
        for (name, contents) in files {
            self.add(name, contents);
        }
        self
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn add(&self, name: &str, contents: &[u8]) {
        let path = self.path(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        self.index(name, false, contents.len() as u64);
    }

    fn index(&self, name: &str, is_dir: bool, size: u64) {
        let path = self.path(name);
        let mut state = self.daemon.index.write();
        (state.index).insert_with_metadata(path.to_str().unwrap(), is_dir, size, 1, 1, 1);
    }

    fn names(&self, paths: Vec<String>) -> Vec<String> {
        let root = format!("{}/", self.dir.path().display());
        paths
            .into_iter()
            .map(|path| path.strip_prefix(&root).unwrap().to_string())
            .collect()
    }

    fn query(&self, raw: &str) -> Vec<String> {
        match handle_query(&self.daemon.index, &request(raw), true, None) {
            Response::Results(results) => {
                assert_eq!(results.total_count, results.rows.len());
                self.names(results.paths())
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    fn open(&self, raw: &str) -> crate::session::Session {
        let open = SessionOpen {
            raw: raw.into(),
            sort: Some((SortKey::Name, true)),
        };
        crate::session::Session::open(&self.daemon, &open, true, None).unwrap()
    }
}

fn request(raw: &str) -> QueryRequest {
    QueryRequest {
        id: 1,
        raw: raw.into(),
        max_results: usize::MAX,
        offset: 0,
        format: OutputFormat::Default,
        highlight: false,
    }
}

#[test]
fn content_combines_with_index_filters_quotes_and_case() {
    let files = Files::new(&[
        ("a.rs", b"fn main() { Needle Here }"),
        ("b.txt", b"needle here"),
        ("c.rs", b"nothing"),
        ("sub/d.rs", b"a needle, here"),
        ("needle.md", b"only the name matches"),
        ("empty.rs", b""),
    ]);
    assert_eq!(files.query("content:needle"), ["a.rs", "b.txt", "sub/d.rs"]);
    assert_eq!(files.query("content:needle ext:rs"), ["a.rs", "sub/d.rs"]);
    assert_eq!(files.query("content:\"needle here\""), ["a.rs", "b.txt"]);
    assert_eq!(files.query("case: content:Needle"), ["a.rs"]);
    assert_eq!(files.query("content:needle path:sub"), ["sub/d.rs"]);
    assert_eq!(files.query("content:needle size:<12"), ["b.txt"]);
    assert_eq!(files.query("content:needle content:main"), ["a.rs"]);
    assert_eq!(files.query("content:name needle"), ["needle.md"]);
    assert_eq!(
        files.query("content:needle sort:name-desc"),
        ["sub/d.rs", "b.txt", "a.rs"]
    );
    assert!(files.query("content:needle folder:").is_empty());
    assert!(files.query("content:absent").is_empty());
}

#[test]
fn duplicates_are_compared_among_files_with_the_text() {
    let files = Files::new(&[
        ("a/x.txt", b"needle"),
        ("b/x.txt", b"other!"),
        ("a/y.txt", b"needle 1"),
        ("b/y.txt", b"needle 2"),
    ]);
    assert_eq!(
        files.query("content:needle dupe: sort:path"),
        ["a/y.txt", "b/y.txt"]
    );
}

#[test]
fn unsearchable_files_are_skipped() {
    let limit = usize::try_from(MAX_FILE_SIZE).unwrap();
    let text = |len: usize| {
        let mut text = vec![b'.'; len];
        text[len - 6..].copy_from_slice(b"needle");
        text
    };
    let head = usize::try_from(BINARY_CHECK_LEN).unwrap();
    let mut late_nul = text(head * 2);
    late_nul[head] = 0;
    let files = Files::new(&[
        ("binary", b"needle\0"),
        ("late-nul", &late_nul),
        ("latin1", b"caf\xe9 needle"),
        ("largest", &text(limit)),
        ("too-large", &text(limit + 1)),
        // The text straddles the end of the part checked for NUL bytes.
        ("straddling", &[&text(head + 3)[..], b"x"].concat()),
        ("gone", b"needle"),
    ]);
    fs::remove_file(files.path("gone")).unwrap();
    // Entries the index still believes to be files.
    let outside = tempfile::NamedTempFile::new().unwrap();
    fs::write(outside.path(), b"needle").unwrap();
    std::os::unix::fs::symlink(outside.path(), files.path("link")).unwrap();
    files.index("link", false, 6);
    fs::create_dir(files.path("folder")).unwrap();
    files.index("folder", false, 6);
    let _socket = std::os::unix::net::UnixListener::bind(files.path("socket")).unwrap();
    files.index("socket", false, 0);
    assert_eq!(
        files.query("content:needle"),
        ["largest", "late-nul", "latin1", "straddling"]
    );
}

/// The calling thread's `CapInh`, `CapPrm`, `CapEff` and `CapAmb` masks.
fn capabilities() -> Vec<(String, u64)> {
    let status = fs::read_to_string("/proc/thread-self/status").unwrap();
    let masks: Vec<_> = status
        .lines()
        .filter_map(|line| line.split_once(":\t"))
        .filter(|(name, _)| ["CapInh", "CapPrm", "CapEff", "CapAmb"].contains(name))
        .map(|(name, mask)| (name.to_string(), u64::from_str_radix(mask, 16).unwrap()))
        .collect();
    assert_eq!(masks.len(), 4);
    masks
}

#[test]
fn dropping_capabilities_clears_only_the_calling_thread() {
    let before = capabilities();
    let dropped = thread::spawn(|| {
        drop_capabilities().unwrap();
        capabilities()
    });
    for (name, mask) in dropped.join().unwrap() {
        assert_eq!(mask, 0, "{name}");
    }
    assert_eq!(capabilities(), before);
}

/// Only telling when run with capabilities, such as under `unshare -r`.
#[test]
fn scans_do_not_use_the_daemons_capabilities() {
    use std::os::unix::fs::PermissionsExt;
    let files = Files::new(&[("open.txt", b"needle"), ("secret.txt", b"needle")]);
    let none = fs::Permissions::from_mode(0o000);
    fs::set_permissions(files.path("secret.txt"), none).unwrap();
    let before = capabilities();
    assert_eq!(files.query("content:needle"), ["open.txt"]);
    assert_eq!(capabilities(), before);
}

#[test]
fn folders_replaced_by_links_are_not_followed() {
    let files = Files::new(&[
        ("kept/a.txt", b"needle"),
        ("sub/a.txt", b"needle"),
        ("sub/deep/b.txt", b"needle"),
    ]);
    assert_eq!(files.query("content:needle").len(), 3);
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(outside.path().join("deep")).unwrap();
    fs::write(outside.path().join("a.txt"), b"needle").unwrap();
    fs::write(outside.path().join("deep/b.txt"), b"needle").unwrap();
    fs::remove_dir_all(files.path("sub")).unwrap();
    std::os::unix::fs::symlink(outside.path(), files.path("sub")).unwrap();
    // The link does lead to the text.
    assert_eq!(fs::read(files.path("sub/deep/b.txt")).unwrap(), b"needle");
    assert!(files.query("content:needle path:sub").is_empty());
    assert_eq!(files.query("content:needle"), ["kept/a.txt"]);
}

#[test]
fn only_files_below_a_root_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real");
    fs::create_dir(&real).unwrap();
    fs::write(real.join("a.txt"), b"needle").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let matches = |roots: &[PathBuf], path: PathBuf| {
        let mut index = Index::new();
        index.insert(path.to_str().unwrap(), false);
        let daemon = Daemon::new(index, DaemonStatus::Ready, "").with_roots(roots);
        match handle_query(&daemon.index, &request("content:needle"), true, None) {
            Response::Results(results) => results.total_count,
            other => panic!("unexpected {other:?}"),
        }
    };
    // A root may itself be a link, and events then name its target.
    assert_eq!(matches(std::slice::from_ref(&link), link.join("a.txt")), 1);
    assert_eq!(matches(std::slice::from_ref(&link), real.join("a.txt")), 1);
    assert_eq!(matches(&["/".into()], real.join("a.txt")), 1);
    assert_eq!(matches(&[], real.join("a.txt")), 0);
    let other = dir.path().join("rea");
    assert_eq!(matches(&[other], real.join("a.txt")), 0);
    let escape = link.join("../real/a.txt");
    assert_eq!(matches(&[link], escape), 0);
}

#[test]
fn reading_leaves_access_times_alone() {
    use std::os::unix::fs::MetadataExt;
    let files = Files::new(&[("a.txt", b"needle")]);
    let path = files.path("a.txt");
    let long_ago = std::time::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let times = fs::FileTimes::new().set_accessed(long_ago);
    (File::options().write(true).open(&path).unwrap())
        .set_times(times)
        .unwrap();
    assert_eq!(files.query("content:needle"), ["a.txt"]);
    assert_eq!(fs::metadata(&path).unwrap().atime(), 1_000_000);
}

#[test]
fn streams_filter_contents_in_either_order() {
    let files = Files::new(&[("b.txt", b"needle"), ("a.txt", b"needle"), ("c.txt", b"no")]);
    for (order, expected) in [
        (StreamOrder::Index, ["b.txt", "a.txt"]),
        (StreamOrder::Sorted, ["a.txt", "b.txt"]),
    ] {
        let request = StreamQueryRequest {
            query: request("content:needle"),
            order,
        };
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let mut paths = Vec::new();
        let summary = thread::scope(|scope| {
            scope.spawn(|| {
                let _ = crate::read_request(&mut server);
                stream_results(&mut server, &request, &files.daemon.index, true).unwrap();
            });
            stream_query(&mut client, &request, |rows| {
                paths.extend(rows.iter().map(|row| row.path.clone()));
                Ok(())
            })
            .unwrap()
        });
        assert_eq!(files.names(paths), expected);
        assert_eq!((summary.total_count, summary.total_size), (2, 12));
    }
}

#[test]
fn a_scan_stops_when_its_client_hangs_up() {
    let files = Files::new(&[("a.txt", b"needle"), ("b.txt", b"needle")]);
    let query = Query::parse("content:needle").unwrap();
    let index = &files.daemon.index;
    let (client, server) = UnixStream::pair().unwrap();
    // The client leaves after the scan has started.
    let mut client = Some(client);
    let result = match_contents(index, &query, true, true, Some(&server), 0, &mut |_, _| {
        drop(client.take());
        Ok(())
    });
    assert_eq!(result.err().unwrap().to_string(), "superseded");
    assert!(matches!(
        handle_query(index, &request("content:needle"), true, Some(&server)),
        Response::Error(_)
    ));
}

#[test]
fn the_index_can_change_during_a_scan() {
    let names: Vec<String> = (0..BATCH_FILES * 2 + 10)
        .map(|i| format!("{i:05}"))
        .collect();
    let contents: Vec<(&str, &[u8])> = names.iter().map(|n| (n.as_str(), &b"needle"[..])).collect();
    let files = Files::new(&contents);
    let index = &files.daemon.index;
    let query = Query::parse("content:needle").unwrap();

    let mut calls = 0;
    let mut previews = Vec::new();
    thread::scope(|scope| {
        let matches = match_contents(index, &query, true, true, None, 5, &mut |_, ids| {
            calls += 1;
            previews.push(ids.len());
            if calls == 1 {
                // Waits for the lock this callback runs under, which the scan
                // of the first batch then releases.
                scope.spawn(|| {
                    let mut state = index.write();
                    for name in [&names[0], &names[BATCH_FILES + 5]] {
                        let path = files.path(name);
                        assert!(state.index.remove(path.to_str().unwrap()));
                    }
                });
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(previews, [0, 5, 5, 5]);
        let state = matches.state;
        let mut found: Vec<_> = (matches.ids.iter())
            .map(|&id| state.index.entry(id).name().to_string())
            .collect();
        found.sort();
        let mut expected = names.clone();
        expected.remove(BATCH_FILES + 5);
        expected.remove(0);
        assert_eq!(found, expected);
        assert!(matches.revision < state.index.revision());
    });

    // A rebuilt index is searched from the start.
    let mut calls = 0;
    thread::scope(|scope| {
        let matches = match_contents(index, &query, true, true, None, 0, &mut |_, _| {
            calls += 1;
            if calls == 1 {
                scope.spawn(|| {
                    let mut replacement = Index::new();
                    replacement.insert(files.path(&names[7]).to_str().unwrap(), false);
                    replace_index(&files.daemon, replacement);
                });
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(matches.ids.len(), 1);
    });
}

#[test]
fn sessions_keep_content_matches_through_removals() {
    let files = Files::new(&[
        ("a.txt", b"no"),
        ("b.txt", b"needle"),
        ("c.txt", b"needle"),
        ("d.txt", b"needle"),
    ]);
    let config = Config::default_config();
    let dir = Path::new("/nonexistent");
    let env = crate::session::SessionEnv::new(&config, dir, dir);
    let mut session = files.open("content:needle");
    assert_eq!(session.state().total_count, 3);
    // Changed behind the index's back: only a new scan would notice.
    fs::write(files.path("b.txt"), b"changed").unwrap();
    let mut fetch = || {
        let request = SessionRequest::Fetch { offset: 0, len: 9 };
        match session.handle(&files.daemon, request, &env) {
            SessionResponse::Rows { rows, state, .. } => (
                files.names(rows.into_iter().map(|row| row.path).collect()),
                state.generation,
            ),
            other => panic!("unexpected {other:?}"),
        }
    };
    let remove = |name: &str| {
        let path = files.path(name);
        let mut state = files.daemon.index.write();
        assert!(state.index.remove(path.to_str().unwrap()));
    };
    // Renumbers d.txt, but the results stay the same.
    remove("a.txt");
    assert_eq!(
        fetch(),
        (vec!["b.txt".into(), "c.txt".into(), "d.txt".into()], 1)
    );
    remove("c.txt");
    assert_eq!(fetch(), (vec!["b.txt".into(), "d.txt".into()], 2));
    // An index built anew says nothing about the old IDs.
    let mut replacement = Index::new();
    replacement.insert(files.path("b.txt").to_str().unwrap(), false);
    replacement.insert(files.path("d.txt").to_str().unwrap(), false);
    replace_index(&files.daemon, replacement);
    assert_eq!(fetch(), (vec!["d.txt".into()], 3));
}

#[test]
fn a_served_session_previews_and_pages_content_matches() {
    let files = Files::new(&[("b.txt", b"needle"), ("a.txt", b"needle"), ("c.txt", b"no")]);
    let config = Config::default_config();
    let (client, mut server) = UnixStream::pair().unwrap();
    thread::scope(|scope| {
        let daemon = &files.daemon;
        let served = scope.spawn(move || {
            let dir = Path::new("/nonexistent");
            let env = crate::session::SessionEnv::new(&config, dir, dir);
            let open = SessionOpen {
                raw: "content:needle".into(),
                sort: Some((SortKey::Name, true)),
            };
            crate::session::serve_session_with_preview(&mut server, &open, &env, daemon, true)
        });
        let mut client = client;
        let mut read = || {
            let frame = toge_core::ipc::session::read_frame(&mut client, 1 << 20);
            SessionResponse::decode(&frame.unwrap().unwrap()).unwrap()
        };
        let SessionResponse::Rows { rows, state, .. } = read() else {
            panic!("expected a preview");
        };
        assert_eq!((rows.len(), state.generation), (2, 0));
        let state = read().state().unwrap();
        assert_eq!((state.generation, state.total_count), (1, 2));
        drop(client);
        let started = Instant::now();
        served.join().unwrap().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
    });
}

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut file = b"\x89PNG\r\n\x1A\n\0\0\0\x0DIHDR".to_vec();
    file.extend(width.to_be_bytes());
    file.extend(height.to_be_bytes());
    file
}

/// Silence, by `artist` if that is not empty.
fn wav(seconds: u32, artist: &str) -> Vec<u8> {
    let mut chunks = b"WAVEfmt \x10\0\0\0\x01\0\x01\0".to_vec();
    chunks.extend(1000u32.to_le_bytes());
    chunks.extend(1000u32.to_le_bytes());
    chunks.extend([1, 0, 8, 0]);
    if !artist.is_empty() {
        let length = u32::try_from(artist.len()).unwrap();
        chunks.extend(b"LIST");
        chunks.extend((length + 12).to_le_bytes());
        chunks.extend(b"INFOIART");
        chunks.extend(length.to_le_bytes());
        chunks.extend(artist.as_bytes());
        chunks.resize(chunks.len().next_multiple_of(2), 0);
    }
    chunks.extend(b"data");
    chunks.extend((seconds * 1000).to_le_bytes());
    chunks.resize(
        chunks.len() + usize::try_from(seconds * 1000).unwrap(),
        0x80,
    );
    let mut file = b"RIFF".to_vec();
    file.extend(u32::try_from(chunks.len()).unwrap().to_le_bytes());
    file.extend(chunks);
    file
}

#[test]
fn media_filters_combine_with_the_index_contents_and_each_other() {
    let files = Files::new(&[
        ("wide.png", &png(1920, 1080)),
        ("tall.PNG", &png(1080, 1920)),
        ("small.png", &png(16, 16)),
        ("cut.png", &png(1920, 1080)[..20]),
        ("song.wav", &wav(90, "Miles Davis")),
        ("other.wav", &wav(5, "")),
        ("notes.txt", b"width artist"),
        (
            "logo.svg",
            b"<svg width='64' height='32'><!-- needle --></svg>",
        ),
    ]);
    files.index("folder.png", true, 0);
    assert_eq!(files.query("width:>1000"), ["tall.PNG", "wide.png"]);
    assert_eq!(files.query("width:1920 height:>=1080"), ["wide.png"]);
    assert_eq!(files.query("aspect:16:9"), ["wide.png"]);
    assert_eq!(files.query("orientation:portrait"), ["tall.PNG"]);
    assert_eq!(files.query("width:<=64 !height:16"), ["logo.svg"]);
    assert_eq!(files.query("duration:>1m"), ["song.wav"]);
    assert_eq!(files.query("artist:\"miles davis\""), ["song.wav"]);
    assert!(files.query("case: artist:miles").is_empty());
    assert!(files.query("width:>0 folder:").is_empty());
    assert!(files.query("width:>0 ext:txt").is_empty());
    assert_eq!(files.query("width:>0 content:needle"), ["logo.svg"]);
    assert_eq!(
        files.query("width:>1000 sort:name-desc"),
        ["wide.png", "tall.PNG"]
    );
    // Everything else, whether or not it is media.
    assert_eq!(
        files.query("!width:>0"),
        [
            "cut.png",
            "folder.png",
            "notes.txt",
            "other.wav",
            "song.wav"
        ]
    );
    assert_eq!(files.query("!artist:miles ext:wav"), ["other.wav"]);
    assert_eq!(files.query("!width:>0 content:artist"), ["notes.txt"]);
    assert_eq!(files.query("!width:<100 !duration:<10 file:").len(), 5);
}

#[test]
fn media_files_are_read_like_contents() {
    use std::os::unix::fs::PermissionsExt;
    // Unlike text, however large they are.
    let mut large = png(100, 100);
    large.resize(usize::try_from(MAX_FILE_SIZE).unwrap() + 1, 0);
    let files = Files::new(&[
        ("kept/a.png", &large),
        ("sub/deep/b.png", &png(100, 100)),
        ("secret.png", &png(100, 100)),
        ("link.png", &png(100, 100)),
        ("gone.png", &png(100, 100)),
    ]);
    assert_eq!(files.query("width:100").len(), 5);
    let outside = tempfile::tempdir().unwrap();
    fs::create_dir(outside.path().join("deep")).unwrap();
    let target = outside.path().join("deep/b.png");
    fs::write(&target, png(100, 100)).unwrap();
    fs::remove_dir_all(files.path("sub")).unwrap();
    std::os::unix::fs::symlink(outside.path(), files.path("sub")).unwrap();
    fs::remove_file(files.path("link.png")).unwrap();
    std::os::unix::fs::symlink(&target, files.path("link.png")).unwrap();
    fs::remove_file(files.path("gone.png")).unwrap();
    // Only telling when run with capabilities, such as under `unshare -r`.
    let none = fs::Permissions::from_mode(0o000);
    fs::set_permissions(files.path("secret.png"), none).unwrap();
    // The links do lead to pictures.
    assert_eq!(fs::read(files.path("sub/deep/b.png")).unwrap().len(), 24);
    let before = capabilities();
    assert_eq!(files.query("width:100"), ["kept/a.png"]);
    assert_eq!(capabilities(), before);
}

/// The tests of unreadable files prove most where the daemon could read them, as
/// it can with the capabilities of a user namespace of its own.
#[test]
fn a_privileged_daemon_does_not_read_for_its_user_either() {
    let unshare = || {
        let mut command = std::process::Command::new("unshare");
        command.arg("-r");
        command
    };
    let allowed = unshare().arg("true").output();
    if !allowed.is_ok_and(|output| output.status.success()) {
        eprintln!("skipped: user namespaces are not available");
        return;
    }
    let output = unshare()
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "content::tests::media_files_are_read_like_contents",
            "content::tests::scans_do_not_use_the_daemons_capabilities",
        ])
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "{report}");
    assert!(report.contains("2 passed"), "{report}");
}

#[test]
fn unread_matches_follow_changes_during_a_scan() {
    let pictures: Vec<String> = (0..BATCH_FILES + 5)
        .map(|i| format!("{i:05}.png"))
        .collect();
    let picture = png(10, 10);
    let mut contents: Vec<(&str, &[u8])> = vec![("a.txt", b""), ("b.txt", b"")];
    contents.extend(pictures.iter().map(|name| (name.as_str(), &picture[..])));
    contents.push(("z.txt", b""));
    let files = Files::new(&contents);
    let index = &files.daemon.index;
    let query = Query::parse("!width:>10").unwrap();
    let mut previews = Vec::new();
    thread::scope(|scope| {
        let matches = match_contents(index, &query, true, true, None, 4, &mut |index, ids| {
            let names: Vec<_> = (ids.iter())
                .map(|&id| index.entry(id).name().to_string())
                .collect();
            if previews.is_empty() {
                scope.spawn(|| {
                    // Moves z.txt, the last entry, into its place.
                    let mut state = files.daemon.index.write();
                    assert!(state.index.remove(files.path("a.txt").to_str().unwrap()));
                });
            }
            previews.push(names);
            Ok(())
        })
        .unwrap();
        let index = &matches.state.index;
        let mut found: Vec<_> = (matches.ids.iter())
            .map(|&id| index.entry(id).name().to_string())
            .collect();
        found.sort();
        let mut expected = pictures.clone();
        expected.extend(["b.txt".into(), "z.txt".into()]);
        assert_eq!(found, expected);
    });
    assert_eq!(previews[0], ["a.txt", "b.txt", "z.txt"]);
    assert_eq!(previews.len(), 3);
    assert_eq!(previews[1][..2], ["z.txt", "b.txt"]);
    assert_eq!(previews[1].len(), 4);
}

#[test]
fn sessions_and_streams_answer_media_filters() {
    let files = Files::new(&[
        ("b.png", &png(300, 200)),
        ("a.png", &png(400, 200)),
        ("c.png", &png(100, 200)),
        ("d.txt", b""),
    ]);
    assert_eq!(files.open("width:>=300").state().total_count, 2);
    assert_eq!(files.open("!width:>=300").state().total_count, 2);
    for (raw, order, expected) in [
        ("width:>=300", StreamOrder::Index, ["b.png", "a.png"]),
        ("width:>=300", StreamOrder::Sorted, ["a.png", "b.png"]),
        ("!width:>=300", StreamOrder::Index, ["c.png", "d.txt"]),
    ] {
        let request = StreamQueryRequest {
            query: request(raw),
            order,
        };
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let mut paths = Vec::new();
        thread::scope(|scope| {
            scope.spawn(|| {
                let _ = crate::read_request(&mut server);
                stream_results(&mut server, &request, &files.daemon.index, true).unwrap();
            });
            stream_query(&mut client, &request, |rows| {
                paths.extend(rows.iter().map(|row| row.path.clone()));
                Ok(())
            })
            .unwrap();
        });
        assert_eq!(files.names(paths), expected, "{raw}");
    }
    let (client, server) = UnixStream::pair().unwrap();
    drop(client);
    assert!(matches!(
        handle_query(
            &files.daemon.index,
            &request("width:>1"),
            true,
            Some(&server)
        ),
        Response::Error(_)
    ));
}

#[test]
fn negated_media_filters_keep_extension_eligibility_with_content_and_other_media() {
    let svg_needle = br#"<svg width="1001" height="1000"><!-- needle --></svg>"#;
    let files = Files::new(&[
        ("a.txt", svg_needle),
        ("b.svg", svg_needle),
        ("c.mp3", svg_needle),
    ]);
    assert_eq!(files.query("content:needle"), ["a.txt", "b.svg", "c.mp3"]);
    assert_eq!(files.query("width:>1000"), ["b.svg"]);
    assert_eq!(files.query("!width:>1000"), ["a.txt", "c.mp3"]);
    assert_eq!(
        files.query("!width:>1000 content:needle"),
        ["a.txt", "c.mp3"]
    );
    assert_eq!(files.query("!width:>1000 !artist:foo"), ["a.txt", "c.mp3"]);
}
