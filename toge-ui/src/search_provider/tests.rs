use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::process::{Child, Stdio};
use std::sync::mpsc::{Receiver, channel};
use toge_core::ipc::{Request, Response, ResultsResponse};
use zbus::zvariant::OwnedValue;

type ReceivedMatch = (
    String,
    String,
    String,
    i32,
    f64,
    HashMap<String, OwnedValue>,
);

const WAIT: Duration = Duration::from_secs(10);

fn row(path: &str) -> ResultRow {
    let (parent, name) = path.rsplit_once('/').unwrap();
    ResultRow {
        path: path.into(),
        name: name.into(),
        parent: parent.into(),
        extension: String::new(),
        is_dir: false,
        size: 0,
        modified_unix: 0,
        created_unix: 0,
        accessed_unix: 0,
    }
}

fn words(text: &str) -> Vec<String> {
    plain_words(text).unwrap()
}

fn names(hits: &[Hit]) -> Vec<&str> {
    hits.iter().map(|hit| hit.name.as_str()).collect()
}

/// A daemon that answers requests with `answer` and reports them.
fn daemon(
    socket: &Path,
    answer: impl Fn(&QueryRequest) -> Response + Send + 'static,
) -> Receiver<Request> {
    let listener = UnixListener::bind(socket).unwrap();
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut length = [0; 8];
            if stream.read_exact(&mut length).is_err() {
                continue;
            }
            let mut bytes = vec![0; usize::try_from(u64::from_le_bytes(length)).unwrap()];
            stream.read_exact(&mut bytes).unwrap();
            let request = Request::decode(&bytes).unwrap();
            let response = match &request {
                Request::Query(query) => answer(query),
                _ => Response::Ok,
            };
            let _ = tx.send(request);
            let bytes = response.encode();
            let _ = stream.write_all(&(bytes.len() as u64).to_le_bytes());
            let _ = stream.write_all(&bytes);
        }
    });
    rx
}

fn results(paths: &[&str]) -> Response {
    Response::Results(ResultsResponse {
        id: 1,
        total_count: paths.len(),
        total_size: 0,
        rows: paths.iter().map(|path| row(path)).collect(),
    })
}

/// Everything the provider uses, in a temporary folder. The programs it starts write
/// their name, arguments and activation token to a file.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        for name in ["opener", "client"] {
            let script = format!(
                "#!/bin/sh\n{{ printf '%s\\n' {name} \"$@\" \"token=$XDG_ACTIVATION_TOKEN\"; }} \
                 >'{0}/new' && mv '{0}/new' '{0}/started'\n",
                dir.path().display()
            );
            let path = dir.path().join(name);
            std::fs::write(&path, script).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn environment(&self) -> Environment {
        Environment {
            socket: self.path("toged.sock"),
            index: self.path("index.bin"),
            filters: self.path("filters.toml"),
            preferences: self.path("slint-ui.toml"),
            home: "/home/me".into(),
            opener: self.path("opener"),
            client: self.path("client"),
        }
    }

    fn provider(&self) -> Arc<Provider> {
        Arc::new(Provider::new(self.environment()))
    }

    /// What the program that was started got, once it has run.
    fn started(&self) -> String {
        let deadline = Instant::now() + WAIT;
        loop {
            if let Ok(text) = std::fs::read_to_string(self.path("started")) {
                std::fs::remove_file(self.path("started")).unwrap();
                return text;
            }
            assert!(Instant::now() < deadline, "nothing was started");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn only_real_searches_reach_the_daemon() {
    for text in ["", "  ", "a", " b ", "case:", "regex: ww:"] {
        assert!(!searchable(text), "{text:?}");
    }
    for text in ["ab", "水", "ext:pdf", "case: ab"] {
        assert!(searchable(text), "{text:?}");
    }
}

#[test]
fn prefix_search_is_only_for_text_without_syntax() {
    for text in ["ext:pdf", "\"a b\"", "a|b", "!a", "a*", "a?", ""] {
        assert_eq!(plain_words(text), None, "{text}");
    }
    let query = prefix_search(&words("Report  2026"));
    assert_eq!(query, "wholefilename: report* *2026*");
    let query = toge_core::query::Query::parse(&query).unwrap();
    assert!(query.whole_filename);
    assert_eq!(query.terms.len(), 2);
}

#[test]
fn names_closer_to_the_search_come_first() {
    let rows = [
        "/a/unreported.txt",
        "/a/my report.txt",
        "/a/Report-long-name.txt",
        "/a/reports",
        "/b/report.pdf",
    ];
    let hits = rank(rows.map(row).into(), Some(&words("report")));
    assert_eq!(
        names(&hits),
        [
            "report.pdf",
            "reports",
            "Report-long-name.txt",
            "my report.txt",
            "unreported.txt"
        ]
    );
    let close: Vec<_> = hits.iter().map(|hit| hit.close).collect();
    assert_eq!(close, [true, true, true, false, false]);

    let rows = ["/a/2026 tax report", "/a/report-2026"].map(row).into();
    let hits = rank(rows, Some(&words("report 2026")));
    assert_eq!(names(&hits), ["report-2026", "2026 tax report"]);
}

#[test]
fn results_are_bounded_and_keep_the_order_of_other_searches() {
    let rows: Vec<_> = (0..50).map(|n| row(&format!("/a/{n}"))).collect();
    let expected: Vec<_> = (0..MAX_RESULTS).map(|n| n.to_string()).collect();
    for words in [None, Some(&words("zz")[..])] {
        let hits = rank(rows.clone(), words);
        assert_eq!(hits.len(), MAX_RESULTS);
        assert!(hits.is_sorted_by(|a, b| a.relevance > b.relevance));
        assert!(hits.iter().all(|hit| (0.0..=1.0).contains(&hit.relevance)));
        if words.is_none() {
            assert_eq!(names(&hits), expected);
        }
    }
}

#[test]
fn folders_are_shown_relative_to_home() {
    for (path, expected) in [
        ("/home/me/a", "~"),
        ("/home/me/docs/a", "~/docs"),
        ("/home/me", "/home"),
        ("/home/meg/a", "/home/meg"),
        ("/srv/a", "/srv"),
        ("/a", "/"),
        ("/", "/"),
    ] {
        assert_eq!(location(path, "/home/me"), expected, "{path}");
        assert_eq!(location(path, "/home/me/"), expected, "{path}");
    }
    for home in ["", "/"] {
        assert_eq!(location("/srv/x/a", home), "/srv/x");
    }
}

#[test]
fn icons_follow_the_type_and_have_a_fallback() {
    assert_eq!(gicon(icon_names("/a/x.PNG", false)), "image-x-generic");
    assert_eq!(gicon(icon_names("/a/x.png", true)), "folder");
    assert_eq!(gicon(icon_names("/a/x", false)), "text-x-generic");
    assert_eq!(
        gicon(icon_names("/a/x.pdf", false)),
        ". GThemedIcon application-pdf x-office-document"
    );
}

#[test]
fn quoted_names_are_plain_text() {
    assert_eq!(quoted("size:>1 !x.pdf"), r#""size:>1 !x.pdf""#);
    assert_eq!(quoted(r#"5" disk"#), r#""5" " disk""#);
    for name in ["ext:pdf !a", r#"a" ext:pdf "b"#] {
        let query = toge_core::query::Query::parse(&quoted(name)).unwrap();
        assert_eq!(query.ext, None, "{name}");
    }
}

#[test]
fn searches_look_for_names_that_start_with_the_text_first() {
    let fixture = Fixture::new();
    let requests = daemon(&fixture.path("toged.sock"), |query| {
        if query.raw.starts_with("wholefilename:") {
            results(&["/a/report.pdf"])
        } else {
            results(&["/a/a report", "/a/report.pdf"])
        }
    });
    let hits = fixture.provider().search("report");
    assert_eq!(names(&hits), ["report.pdf", "a report"]);
    for raw in ["wholefilename: report*", "report"] {
        let Request::Query(query) = requests.try_recv().unwrap() else {
            panic!("not a query");
        };
        assert_eq!(query.raw, raw);
        assert!(query.max_results <= CANDIDATES);
    }
}

#[test]
fn searches_expand_the_users_macros() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.path("filters.toml"),
        "[[filter]]\nname = \"Rust code\"\nmacro_name = \"rust\"\nquery = \"ext:rs\"\n",
    )
    .unwrap();
    let requests = daemon(&fixture.path("toged.sock"), |_| results(&["/a/parser.rs"]));
    let provider = fixture.provider();
    assert_eq!(names(&provider.search("rust:parser")), ["parser.rs"]);
    let Request::Query(query) = requests.recv().unwrap() else {
        panic!("not a query");
    };
    assert_eq!(query.raw, "ext:rs parser");
    assert_eq!(query.max_results, MAX_RESULTS);
    assert!(requests.try_recv().is_err());
}

#[test]
fn nothing_is_found_without_a_ready_daemon() {
    let fixture = Fixture::new();
    // Toge was never used, so its daemon is not started either.
    let provider = fixture.provider();
    assert!(provider.search("report").is_empty());
    assert!(!provider.starting_daemon.load(Ordering::Acquire));

    let _requests = daemon(&fixture.path("toged.sock"), |_| {
        Response::Error("daemon not ready".into())
    });
    let begun = Instant::now();
    assert!(provider.search("report").is_empty());
    assert!(begun.elapsed() < SEARCH_TIMEOUT);
}

#[test]
fn a_slow_daemon_holds_a_search_up_for_a_limited_time() {
    let fixture = Fixture::new();
    // Accepts connections but never answers.
    let _listener = UnixListener::bind(fixture.path("toged.sock")).unwrap();
    let begun = Instant::now();
    assert!(fixture.provider().search("report").is_empty());
    assert!(begun.elapsed() < SEARCH_TIMEOUT + Duration::from_secs(2));
}

#[test]
fn a_newer_search_ends_the_one_before() {
    let fixture = Fixture::new();
    let listener = UnixListener::bind(fixture.path("toged.sock")).unwrap();
    let provider = fixture.provider();
    let old = std::thread::spawn({
        let provider = provider.clone();
        move || {
            let begun = Instant::now();
            (provider.search("content:slow"), begun.elapsed())
        }
    });
    // The first search has connected, and waits for an answer.
    let (mut stream, _) = listener.accept().unwrap();
    stream.read_exact(&mut [0; 8]).unwrap();
    assert!(provider.search("x").is_empty());
    let (hits, took) = old.join().unwrap();
    assert!(hits.is_empty());
    assert!(took < SEARCH_TIMEOUT, "{took:?}");
}

#[test]
fn opening_passes_the_path_as_one_argument_and_counts_it() {
    let fixture = Fixture::new();
    let requests = daemon(&fixture.path("toged.sock"), |_| results(&[]));
    let provider = fixture.provider();
    let path = "/tmp/$(touch x); `id` 'a' \"b\" & %f";
    provider.open(path).unwrap();
    assert_eq!(fixture.started(), format!("opener\n{path}\ntoken=\n"));
    let recorded = requests.recv_timeout(WAIT).unwrap();
    let paths = vec![path.to_string()];
    assert_eq!(recorded, Request::RecordRun { paths });

    std::fs::write(
        fixture.path("slint-ui.toml"),
        "run_history_enabled = false\n",
    )
    .unwrap();
    provider.open(path).unwrap();
    fixture.started();
    provider.activity.wait_until_idle(Duration::ZERO);
    assert!(requests.try_recv().is_err());
}

#[test]
fn what_could_not_be_opened_is_not_counted() {
    let fixture = Fixture::new();
    let requests = daemon(&fixture.path("toged.sock"), |_| results(&[]));
    std::fs::write(fixture.path("opener"), "#!/bin/sh\nexit 2\n").unwrap();
    let provider = fixture.provider();
    provider.open("/missing").unwrap();
    provider.activity.wait_until_idle(Duration::ZERO);
    assert!(requests.try_recv().is_err());
}

#[test]
fn only_full_paths_are_opened() {
    let fixture = Fixture::new();
    let provider = fixture.provider();
    for id in ["", "--help", "https://example.org", "a/b"] {
        for action in ["", OPEN_FOLDER, OPEN_TOGE] {
            assert!(provider.run_action(id, action).is_err(), "{id} {action}");
        }
    }
    assert!(provider.run_action("/a", "bogus").is_err());
    provider.activity.wait_until_idle(Duration::ZERO);
    assert!(!fixture.path("started").exists());
}

#[test]
fn actions_open_the_folder_or_the_search_in_toge() {
    let fixture = Fixture::new();
    let provider = fixture.provider();
    provider.run_action("/a b/c", OPEN_FOLDER).unwrap();
    assert_eq!(fixture.started(), "opener\n/a b\ntoken=\n");
    provider.run_action("/", OPEN_FOLDER).unwrap();
    assert_eq!(fixture.started(), "opener\n/\ntoken=\n");

    // Without a search, the name of the result has to do.
    provider.run_action("/a b/c:d", OPEN_TOGE).unwrap();
    assert_eq!(fixture.started(), "client\n--query\n\"c:d\"\ntoken=\n");
    provider.search("--hide; $(id)");
    provider.run_action("/a b/c", OPEN_TOGE).unwrap();
    assert_eq!(
        fixture.started(),
        "client\n--query\n--hide; $(id)\ntoken=\n"
    );
}

#[test]
fn idle_time_starts_after_the_last_work() {
    const IDLE: Duration = Duration::from_millis(150);
    let activity = Arc::new(Activity::default());
    let begun = Instant::now();
    activity.wait_until_idle(IDLE);
    assert!(begun.elapsed() >= IDLE);

    let working = activity.begin();
    let (tx, rx) = channel();
    std::thread::spawn({
        let activity = activity.clone();
        move || {
            activity.wait_until_idle(IDLE);
            tx.send(Instant::now()).unwrap();
        }
    });
    assert!(rx.recv_timeout(IDLE * 3).is_err(), "left during work");
    let finished = Instant::now();
    drop(working);
    assert!(rx.recv_timeout(WAIT).unwrap() >= finished + IDLE);
}

/// A private session bus.
struct Bus {
    process: Child,
    address: String,
}

impl Bus {
    /// Nothing without `dbus-daemon`, which CI has.
    fn start() -> Option<Self> {
        let mut process = match Command::new("dbus-daemon")
            .args(["--session", "--nofork", "--print-address"])
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(process) => process,
            Err(error) => {
                eprintln!("skipped: dbus-daemon: {error}");
                return None;
            }
        };
        let mut address = String::new();
        BufReader::new(process.stdout.take().unwrap())
            .read_line(&mut address)
            .unwrap();
        Some(Self {
            process,
            address: address.trim().into(),
        })
    }

    fn builder(&self) -> zbus::blocking::connection::Builder<'static> {
        zbus::blocking::connection::Builder::address(self.address.as_str()).unwrap()
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn text(value: &OwnedValue) -> String {
    value.downcast_ref::<String>().unwrap()
}

#[test]
fn both_desktops_are_served_until_nobody_searches() {
    const IDLE: Duration = Duration::from_secs(2);
    let Some(bus) = Bus::start() else { return };
    let fixture = Fixture::new();
    let _requests = daemon(&fixture.path("toged.sock"), |_| {
        results(&["/home/me/docs/report.pdf", "/srv/a report"])
    });
    let (tx, stopped) = channel();
    let (builder, environment) = (bus.builder(), fixture.environment());
    std::thread::spawn(move || tx.send(serve(builder, environment, IDLE)).unwrap());

    let connection = bus.builder().build().unwrap();
    let bus_proxy = zbus::blocking::fdo::DBusProxy::new(&connection).unwrap();
    let owned = || {
        bus_proxy
            .name_has_owner(BUS_NAME.try_into().unwrap())
            .unwrap()
    };
    let deadline = Instant::now() + WAIT;
    while !owned() {
        assert!(Instant::now() < deadline, "the name was not taken");
        std::thread::sleep(Duration::from_millis(10));
    }
    // A second provider leaves the first one alone.
    let second = serve(bus.builder(), fixture.environment(), IDLE);
    assert!(matches!(second, Err(zbus::Error::NameTaken)), "{second:?}");

    let shell = zbus::blocking::Proxy::new(
        &connection,
        BUS_NAME,
        GNOME_PATH,
        "org.gnome.Shell.SearchProvider2",
    )
    .unwrap();
    let found: Vec<String> = shell
        .call("GetInitialResultSet", &(vec!["report"],))
        .unwrap();
    assert_eq!(found, ["/home/me/docs/report.pdf", "/srv/a report"]);
    let narrowed: Vec<String> = shell
        .call("GetSubsearchResultSet", &(&found, vec!["report", "x"]))
        .unwrap();
    assert_eq!(narrowed.len(), 2);
    let metas: Vec<HashMap<String, OwnedValue>> =
        shell.call("GetResultMetas", &(&found[..1],)).unwrap();
    let meta: HashMap<_, _> = metas[0]
        .iter()
        .map(|(key, value)| (key.as_str(), text(value)))
        .collect();
    assert_eq!(
        meta,
        HashMap::from([
            ("id", "/home/me/docs/report.pdf".into()),
            ("name", "report.pdf".into()),
            ("description", "~/docs".into()),
            (
                "gicon",
                ". GThemedIcon application-pdf x-office-document".into()
            ),
        ])
    );
    shell
        .call::<_, _, ()>("ActivateResult", &(&found[1], vec!["report"], 7u32))
        .unwrap();
    assert_eq!(fixture.started(), "opener\n/srv/a report\ntoken=\n");
    shell
        .call::<_, _, ()>("LaunchSearch", &(vec!["tax", "ext:pdf"], 7u32))
        .unwrap();
    assert_eq!(fixture.started(), "client\n--query\ntax ext:pdf\ntoken=\n");

    let krunner =
        zbus::blocking::Proxy::new(&connection, BUS_NAME, KRUNNER_PATH, "org.kde.krunner1")
            .unwrap();
    let actions: Vec<(String, String, String)> = krunner.call("Actions", &()).unwrap();
    let ids: Vec<_> = actions.iter().map(|(id, ..)| id.as_str()).collect();
    assert_eq!(ids, [OPEN_FOLDER, OPEN_TOGE]);
    let reply = krunner.call_method("Match", &("report",)).unwrap();
    assert_eq!(reply.body().signature().to_string(), "a(sssida{sv})");
    let matches: Vec<ReceivedMatch> = reply.body().deserialize().unwrap();
    let (id, name, icon, kind, relevance, properties) = &matches[0];
    assert_eq!(
        (id.as_str(), name.as_str(), icon.as_str(), *kind),
        (
            "/home/me/docs/report.pdf",
            "report.pdf",
            "application-pdf",
            30
        )
    );
    assert!(*relevance > matches[1].4);
    assert_eq!(text(&properties["subtext"]), "~/docs");
    assert_eq!(text(&properties["category"]), "Toge");
    krunner
        .call::<_, _, ()>("SetActivationToken", &("focus-me",))
        .unwrap();
    krunner.call::<_, _, ()>("Run", &(id, OPEN_TOGE)).unwrap();
    assert_eq!(
        fixture.started(),
        "client\n--query\nreport\ntoken=focus-me\n"
    );
    // The token is good for one program.
    krunner.call::<_, _, ()>("Run", &(id, "")).unwrap();
    assert_eq!(fixture.started(), format!("opener\n{id}\ntoken=\n"));
    assert!(krunner.call::<_, _, ()>("Run", &("--help", "")).is_err());

    assert!(stopped.try_recv().is_err(), "left while in use");
    stopped.recv_timeout(WAIT).unwrap().unwrap();
    assert!(!owned());
}
