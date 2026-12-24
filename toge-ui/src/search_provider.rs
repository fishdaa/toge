//! Results for the search of the desktop itself: the GNOME Shell overview
//! (`org.gnome.Shell.SearchProvider2`) and `KRunner` (`org.kde.krunner1`).
//!
//! D-Bus starts `toge-ui --search-provider` for the first search. It opens no window,
//! asks the daemon, and exits when nobody has searched for a while.
use crate::client::{self, RUN_RECORDER};
use crate::{actions, home};
use std::collections::HashMap;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};
use toge_core::filters::{self, FilterFile};
use toge_core::ipc::{OutputFormat, QueryRequest, ResultRow};
use toge_core::run_history;
use zbus::zvariant::Value;

const BUS_NAME: &str = "io.github.fishdaa.Toge.SearchProvider";
const GNOME_PATH: &str = "/io/github/fishdaa/Toge/SearchProvider";
const KRUNNER_PATH: &str = "/krunner";

/// How long to stay after the last call.
const IDLE: Duration = Duration::from_secs(90);
/// How long one search may take. The desktop waits for every provider.
const SEARCH_TIMEOUT: Duration = Duration::from_millis(1500);
/// Results handed to the desktop.
const MAX_RESULTS: usize = 20;
/// Matches fetched to choose the results from.
const CANDIDATES: usize = 200;

const OPEN_FOLDER: &str = "open-folder";
const OPEN_TOGE: &str = "open-toge";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// Matches.

#[derive(Clone, Debug, PartialEq)]
struct Hit {
    path: String,
    name: String,
    is_dir: bool,
    /// From 0 to 1, falling from one result to the next.
    relevance: f64,
    /// Whether the name starts with the search text, instead of only containing it.
    close: bool,
}

/// Whether `text` is worth a search. A single letter matches nearly everything, but
/// a single character of another script may be a word.
fn searchable(text: &str) -> bool {
    !home::is_empty(text) && text.trim().len() > 1
}

/// The words of a search without any syntax, in lower case.
fn plain_words(text: &str) -> Option<Vec<String>> {
    let words: Vec<_> = text.split_whitespace().map(str::to_lowercase).collect();
    let plain = !words.is_empty() && !text.contains([':', '"', '|', '!', '*', '?']);
    plain.then_some(words)
}

/// A search for names that start with the first word. In the daemon's order by name,
/// they can come after more matches than are fetched.
fn prefix_search(words: &[String]) -> String {
    let rest: String = words[1..]
        .iter()
        .flat_map(|word| [" *", word, "*"])
        .collect();
    format!("wholefilename: {}*{rest}", words[0])
}

/// How well `name` fits the search text `needle`, whose first word is `first`, all
/// in lower case.
fn closeness(name: &str, needle: &str, first: &str) -> f64 {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    if name == needle || stem == needle {
        0.9
    } else if name.starts_with(needle) {
        0.8
    } else if name.starts_with(first) {
        0.7
    } else if name.match_indices(needle).any(|(at, _)| {
        name[..at]
            .chars()
            .next_back()
            .is_some_and(|before| !before.is_alphanumeric())
    }) {
        0.6
    } else if name.contains(needle) {
        0.5
    } else {
        0.4
    }
}

/// The best results, best first. `words` are those of a search without syntax; the
/// order of any other search is left to the daemon.
fn rank(rows: Vec<ResultRow>, words: Option<&[String]>) -> Vec<Hit> {
    let needle = words.map(|words| words.join(" "));
    let mut hits: Vec<_> = rows
        .into_iter()
        .map(|row| {
            let relevance = words.zip(needle.as_deref()).map_or(0.5, |(words, needle)| {
                closeness(&row.name.to_lowercase(), needle, &words[0])
            });
            Hit {
                name: display_name(&row.path),
                path: row.path,
                is_dir: row.is_dir,
                relevance,
                close: relevance > 0.65,
            }
        })
        .collect();
    if needle.is_some() {
        hits.sort_by(|a, b| {
            b.relevance
                .total_cmp(&a.relevance)
                .then_with(|| a.name.chars().count().cmp(&b.name.chars().count()))
        });
    }
    hits.truncate(MAX_RESULTS);
    // KRunner sorts by relevance again, so equal ones would lose their order.
    let mut step = 0.0;
    for hit in &mut hits {
        hit.relevance -= step;
        step += 0.001;
    }
    hits
}

// What is shown.

fn display_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.into(), |name| name.to_string_lossy().into_owned())
}

/// The folder that `path` is in, with `~` for the home folder.
fn location(path: &str, home: &str) -> String {
    let parent = Path::new(path).parent().map_or(path, |parent| {
        parent.to_str().expect("part of a string at a slash")
    });
    let home = home.trim_end_matches('/');
    match parent.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => parent.into(),
    }
}

/// Icon names from the freedesktop icon naming specification, the best one first.
fn icon_names(path: &str, is_dir: bool) -> &'static [&'static str] {
    if is_dir {
        return &["folder"];
    }
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "svg" | "avif"
        | "heic" | "ico" | "xcf" => &["image-x-generic"],
        "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" | "aac" | "wma" => &["audio-x-generic"],
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "mpg" | "mpeg" => &["video-x-generic"],
        "pdf" => &["application-pdf", "x-office-document"],
        "doc" | "docx" | "odt" | "rtf" => &["x-office-document"],
        "xls" | "xlsx" | "ods" | "csv" => &["x-office-spreadsheet"],
        "ppt" | "pptx" | "odp" => &["x-office-presentation"],
        "zip" | "tar" | "gz" | "xz" | "zst" | "bz2" | "7z" | "rar" | "deb" | "rpm" => {
            &["package-x-generic"]
        }
        "sh" | "py" | "rs" | "c" | "h" | "cpp" | "js" | "ts" | "go" | "lua" | "java" => {
            &["text-x-script", "text-x-generic"]
        }
        "html" | "htm" => &["text-html", "text-x-generic"],
        "ttf" | "otf" | "woff" | "woff2" => &["font-x-generic"],
        _ => &["text-x-generic"],
    }
}

/// The names as text that `g_icon_new_for_string` reads.
fn gicon(names: &[&str]) -> String {
    match names {
        [name] => (*name).into(),
        _ => format!(". GThemedIcon {}", names.join(" ")),
    }
}

/// `name` as search text that finds it, however it is written.
fn quoted(name: &str) -> String {
    // Quotes have no escape, but words that all match are nearly as good.
    let words: Vec<_> = name
        .split('"')
        .filter(|part| !part.trim().is_empty())
        .map(|part| format!("\"{part}\""))
        .collect();
    words.join(" ")
}

// Staying alive while there is work.

#[derive(Default)]
struct Activity {
    state: Mutex<ActivityState>,
    changed: Condvar,
}

#[derive(Default)]
struct ActivityState {
    working: usize,
    /// When the last work ended.
    since: Option<Instant>,
}

/// Work in progress, until dropped.
struct Working(Arc<Activity>);

impl Activity {
    fn begin(self: &Arc<Self>) -> Working {
        lock(&self.state).working += 1;
        Working(self.clone())
    }

    /// Wait until there has been no work for `idle`.
    fn wait_until_idle(&self, idle: Duration) {
        let started = Instant::now();
        let mut state = lock(&self.state);
        loop {
            let quiet = state.since.unwrap_or(started).elapsed();
            if state.working == 0 && quiet >= idle {
                return;
            }
            state = if state.working == 0 {
                self.changed
                    .wait_timeout(state, idle.saturating_sub(quiet))
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            } else {
                self.changed
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner)
            };
        }
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        let mut state = lock(&self.0.state);
        state.working -= 1;
        state.since = Some(Instant::now());
        self.0.changed.notify_all();
    }
}

// The provider.

/// The files, folders and programs that the provider uses.
struct Environment {
    socket: PathBuf,
    /// The index that tells whether Toge has been used before.
    index: PathBuf,
    filters: PathBuf,
    preferences: PathBuf,
    home: String,
    opener: PathBuf,
    client: PathBuf,
}

impl Environment {
    fn current() -> Self {
        let filters = filters::path();
        Self {
            socket: client::socket_path(),
            index: client::default_state_dir().join("index.bin"),
            preferences: filters.with_file_name(run_history::PREFERENCES_FILE_NAME),
            filters,
            home: std::env::var("HOME").unwrap_or_default(),
            opener: "xdg-open".into(),
            // An upgrade may have replaced the running file.
            client: std::env::current_exe()
                .ok()
                .filter(|path| path.is_file())
                .unwrap_or_else(|| "toge-ui".into()),
        }
    }
}

#[derive(Default)]
struct State {
    /// The latest search text, for opening it in Toge.
    query: String,
    /// The latest results, by path, and whether they are folders.
    folders: HashMap<String, bool>,
    /// The connection of the search in progress, and its number.
    running: Option<UnixStream>,
    latest: u64,
    /// Lets the next program that is started take the focus.
    activation_token: Option<String>,
}

struct Provider {
    environment: Environment,
    state: Mutex<State>,
    activity: Arc<Activity>,
    starting_daemon: Arc<AtomicBool>,
}

impl Provider {
    fn new(environment: Environment) -> Self {
        Self {
            environment,
            state: Mutex::default(),
            activity: Arc::default(),
            starting_daemon: Arc::default(),
        }
    }

    /// Search for `text`. Nothing is found while the daemon is not ready, when the
    /// text is no valid search (yet), or once a newer search has begun.
    fn search(&self, text: &str) -> Vec<Hit> {
        let number = {
            let mut state = lock(&self.state);
            text.clone_into(&mut state.query);
            state.latest += 1;
            // The daemon notices, and stops reading files for that search.
            if let Some(stream) = state.running.take() {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
            state.latest
        };
        if !searchable(text) {
            return Vec::new();
        }
        let hits = self.find(text, number).unwrap_or_else(|error| {
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) {
                self.start_daemon();
            }
            Vec::new()
        });
        let mut state = lock(&self.state);
        if state.latest != number {
            return Vec::new();
        }
        state.running = None;
        state.folders = hits
            .iter()
            .map(|hit| (hit.path.clone(), hit.is_dir))
            .collect();
        hits
    }

    fn find(&self, text: &str, number: u64) -> io::Result<Vec<Hit>> {
        let words = plain_words(text);
        let expanded = if filters::may_use_macros(text) {
            let file = FilterFile::load(&self.environment.filters);
            filters::apply(text, &[], &file.filters).map_err(io::Error::other)?
        } else {
            text.into()
        };
        let deadline = Instant::now() + SEARCH_TIMEOUT;
        let mut rows = Vec::new();
        if let Some(words) = &words {
            rows = self.query(prefix_search(words), CANDIDATES, number, deadline)?;
        }
        if rows.len() < MAX_RESULTS {
            let limit = if words.is_some() {
                CANDIDATES
            } else {
                MAX_RESULTS
            };
            for row in self.query(expanded, limit, number, deadline)? {
                if !rows.iter().any(|known| known.path == row.path) {
                    rows.push(row);
                }
            }
        }
        Ok(rank(rows, words.as_deref()))
    }

    fn query(
        &self,
        raw: String,
        max_results: usize,
        number: u64,
        deadline: Instant,
    ) -> io::Result<Vec<ResultRow>> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let request = QueryRequest {
            id: number,
            raw,
            max_results,
            offset: 0,
            format: OutputFormat::Default,
            highlight: false,
        };
        client::query(&self.environment.socket, request, left, |stream| {
            let mut state = lock(&self.state);
            if state.latest == number {
                state.running = stream.try_clone().ok();
            } else {
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        })
    }

    /// Start the daemon for the next search, if Toge has been used before. A search in
    /// the desktop is no reason to begin indexing somebody's files.
    fn start_daemon(&self) {
        if !self.environment.index.is_file() || self.starting_daemon.swap(true, Ordering::AcqRel) {
            return;
        }
        let socket = self.environment.socket.clone();
        let starting = self.starting_daemon.clone();
        let working = self.activity.begin();
        std::thread::spawn(move || {
            let _working = working;
            if let Err(error) = client::ensure_daemon_running(&socket) {
                eprintln!("Could not start toged: {error}");
            }
            starting.store(false, Ordering::Release);
        });
    }

    fn is_folder(&self, path: &str) -> bool {
        let known = lock(&self.state).folders.get(path).copied();
        known.unwrap_or_else(|| Path::new(path).is_dir())
    }

    /// Start `command` in the background, then call `started` if that worked.
    fn launch(&self, mut command: Command, started: impl FnOnce() + Send + 'static) {
        if let Some(token) = lock(&self.state).activation_token.take() {
            command.env("XDG_ACTIVATION_TOKEN", token);
        }
        let working = self.activity.begin();
        std::thread::spawn(move || {
            let _working = working;
            match actions::launch(&mut command) {
                Ok(()) => started(),
                Err(error) => eprintln!(
                    "Could not start {}: {error}",
                    command.get_program().display()
                ),
            }
        });
    }

    /// Open `path` and count that. Only full paths are ids of results; anything else
    /// could be an option or an address.
    fn open(&self, path: &str) -> zbus::fdo::Result<()> {
        let path = full_path(path)?.to_path_buf();
        let mut command = Command::new(&self.environment.opener);
        command.arg(&path);
        let socket = self.environment.socket.clone();
        let counted = run_history::enabled(&self.environment.preferences);
        self.launch(command, move || {
            if counted
                && let Err(error) = RUN_RECORDER.record(RUN_RECORDER.begin(), &socket, &[path])
            {
                eprintln!("Could not update the run history: {error}");
            }
        });
        Ok(())
    }

    fn open_toge(&self, query: &str) {
        let mut command = Command::new(&self.environment.client);
        command.arg("--query").arg(query);
        self.launch(command, || {});
    }

    fn run_action(&self, path: &str, action: &str) -> zbus::fdo::Result<()> {
        let full = full_path(path)?;
        match action {
            "" => self.open(path),
            OPEN_FOLDER => self.open(&full.parent().unwrap_or(full).to_string_lossy()),
            OPEN_TOGE => {
                let mut query = lock(&self.state).query.clone();
                if query.trim().is_empty() {
                    // This process was started after the search.
                    query = quoted(&display_name(path));
                }
                self.open_toge(&query);
                Ok(())
            }
            _ => Err(zbus::fdo::Error::InvalidArgs(format!(
                "unknown action: {action}"
            ))),
        }
    }
}

fn full_path(path: &str) -> zbus::fdo::Result<&Path> {
    let path = Path::new(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(zbus::fdo::Error::InvalidArgs("not a full path".into()))
    }
}

/// [`Provider::search`] without blocking the connection.
async fn search(provider: &Arc<Provider>, text: String) -> Vec<Hit> {
    let provider = provider.clone();
    let working = provider.activity.begin();
    blocking::unblock(move || {
        let _working = working;
        provider.search(&text)
    })
    .await
}

struct GnomeShell(Arc<Provider>);

type Metas = Vec<HashMap<&'static str, Value<'static>>>;

impl GnomeShell {
    fn metas(&self, identifiers: &[String]) -> Metas {
        identifiers
            .iter()
            .take(MAX_RESULTS)
            .map(|path| {
                let icon = gicon(icon_names(path, self.0.is_folder(path)));
                HashMap::from([
                    ("id", Value::from(path.clone())),
                    ("name", display_name(path).into()),
                    (
                        "description",
                        location(path, &self.0.environment.home).into(),
                    ),
                    ("gicon", icon.into()),
                ])
            })
            .collect()
    }
}

#[zbus::interface(name = "org.gnome.Shell.SearchProvider2")]
impl GnomeShell {
    async fn get_initial_result_set(&self, terms: Vec<String>) -> Vec<String> {
        let hits = search(&self.0, terms.join(" ")).await;
        hits.into_iter().map(|hit| hit.path).collect()
    }

    /// The previous results are only the best few, so they are no place to look for
    /// what matches a longer text.
    #[allow(unused_variables, reason = "the signature of the call")]
    async fn get_subsearch_result_set(
        &self,
        previous_results: Vec<String>,
        terms: Vec<String>,
    ) -> Vec<String> {
        self.get_initial_result_set(terms).await
    }

    #[allow(clippy::needless_pass_by_value, reason = "the signature of the call")]
    fn get_result_metas(&self, identifiers: Vec<String>) -> Metas {
        let _working = self.0.activity.begin();
        self.metas(&identifiers)
    }

    #[allow(
        unused_variables,
        clippy::needless_pass_by_value,
        reason = "the signature of the call"
    )]
    fn activate_result(
        &self,
        identifier: &str,
        terms: Vec<String>,
        timestamp: u32,
    ) -> zbus::fdo::Result<()> {
        let _working = self.0.activity.begin();
        self.0.open(identifier)
    }

    #[allow(
        unused_variables,
        clippy::needless_pass_by_value,
        reason = "the signature of the call"
    )]
    fn launch_search(&self, terms: Vec<String>, timestamp: u32) {
        let _working = self.0.activity.begin();
        self.0.open_toge(&terms.join(" "));
    }
}

struct KRunner(Arc<Provider>);

/// Id, text, icon, kind of match, relevance, and properties.
type Match = (
    String,
    String,
    &'static str,
    i32,
    f64,
    HashMap<&'static str, Value<'static>>,
);

/// `hit` for `KRunner`. The kinds are `PossibleMatch` and `CompletionMatch` in Plasma 5,
/// and low importance in Plasma 6, so that files come after programs of that name.
fn krunner_match(hit: Hit, home: &str) -> Match {
    let mut properties = HashMap::from([
        ("subtext", Value::from(location(&hit.path, home))),
        ("category", "Toge".into()),
    ]);
    if let Ok(uri) = actions::file_uri(Path::new(&hit.path)) {
        properties.insert("urls", vec![uri].into());
    }
    let icon = icon_names(&hit.path, hit.is_dir)[0];
    let kind = if hit.close { 30 } else { 10 };
    (hit.path, hit.name, icon, kind, hit.relevance, properties)
}

#[zbus::interface(name = "org.kde.krunner1")]
impl KRunner {
    fn actions(&self) -> Vec<(&'static str, &'static str, &'static str)> {
        let _working = self.0.activity.begin();
        vec![
            (
                OPEN_FOLDER,
                "Open containing folder",
                "document-open-folder",
            ),
            (OPEN_TOGE, "Search in Toge", "system-search"),
        ]
    }

    #[zbus(name = "Match")]
    async fn find_matches(&self, query: String) -> Vec<Match> {
        search(&self.0, query)
            .await
            .into_iter()
            .map(|hit| krunner_match(hit, &self.0.environment.home))
            .collect()
    }

    /// Called right before `Run` on Wayland.
    fn set_activation_token(&self, token: String) {
        let _working = self.0.activity.begin();
        lock(&self.0.state).activation_token = Some(token).filter(|token| !token.is_empty());
    }

    fn run(&self, match_id: &str, action_id: &str) -> zbus::fdo::Result<()> {
        let _working = self.0.activity.begin();
        self.0.run_action(match_id, action_id)
    }
}

/// Serve searches on `bus` until nobody has searched for `idle`.
fn serve(
    bus: zbus::blocking::connection::Builder<'_>,
    environment: Environment,
    idle: Duration,
) -> zbus::Result<()> {
    let provider = Arc::new(Provider::new(environment));
    let connection = bus
        .serve_at(GNOME_PATH, GnomeShell(provider.clone()))?
        .serve_at(KRUNNER_PATH, KRunner(provider.clone()))?
        // Requested last, when the calls that wait for the name can be answered.
        .name(BUS_NAME)?
        .replace_existing_names(false)
        .build()?;
    provider.activity.wait_until_idle(idle);
    // From here on, D-Bus starts a new process for a call. Those already sent to this
    // one are still answered before the connection closes.
    connection.release_name(BUS_NAME)?;
    std::thread::sleep(Duration::from_millis(200));
    provider.activity.wait_until_idle(Duration::ZERO);
    let (done, closed) = mpsc::channel();
    std::thread::spawn(move || {
        connection.graceful_shutdown();
        let _ = done.send(());
    });
    let _ = closed.recv_timeout(Duration::from_secs(5));
    Ok(())
}

pub fn run() -> Result<(), Box<dyn std::error::Error>> {
    let bus = zbus::blocking::connection::Builder::session()?;
    match serve(bus, Environment::current(), IDLE) {
        // Another process answers already.
        Err(zbus::Error::NameTaken) => Ok(()),
        result => Ok(result?),
    }
}

#[cfg(test)]
mod tests;
