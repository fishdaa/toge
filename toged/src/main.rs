//! toged — background indexing daemon.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::ops::{Deref, DerefMut};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering as AtomicOrdering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use toge_core::config::Config;
use toge_core::highlight::Highlighter;
use toge_core::index::{Entry, EntryRef, Index, Metadata, entry_id};
use toge_core::ipc::{
    DaemonStatus, MAX_IPC_MESSAGE_SIZE, MAX_STREAM_FRAME_SIZE, QueryRequest, Request, Response,
    ResultRow, ResultsResponse, STREAM_BATCH_SIZE, StatusResponse, StreamEvent, StreamOrder,
    StreamQueryRequest, StreamSummary, WatcherBackend,
};
use toge_core::matcher::{QueryMatcher, candidate_ids, match_query};
use toge_core::query::Query;
use toge_core::run_history::{self, RunHistory};
use toge_core::sort::{OrderCache, SortKey};
use toge_core::sys::inotify::{is_watch_limit_error, read_max_user_watches};
use toge_core::sys::{FanotifyWatcher, FsWatcher, InotifyWatcher, WatchEvent};
use toge_core::walker::{
    Excludes, excluded_under_roots, has_hidden_ancestor_dir, is_hidden_dir_path, reconcile_live,
    walk,
};

mod content;
mod session;

use content::match_contents;

/// Daemon state shared by every connection and background thread.
///
/// The index sits behind a read/write lock ([`IndexLock`]): queries, streams,
/// sessions and saves read it concurrently, and only changes to it (watcher
/// events, reconciliation, metadata refreshes) take it exclusively. Status
/// fields have their own mutex, so a status poll never waits for a slow query
/// or an index write. Lock order: run history, index, then the order cache, then
/// status.
struct Daemon {
    index: IndexLock,
    /// Which files were opened how often. The index holds a copy of the counts.
    runs: Mutex<RunHistory>,
    status: Mutex<StatusState>,
}

/// What `toge status` reports, apart from the entry count.
struct StatusState {
    status: DaemonStatus,
    status_message: String,
    build_duration_ms: u64,
    last_updated_unix: i64,
    watcher: WatcherStatus,
    watcher_log: Vec<String>,
}

impl Daemon {
    fn new(index: Index, status: DaemonStatus, status_message: impl Into<String>) -> Self {
        Self {
            index: IndexLock::new(index),
            runs: Mutex::default(),
            status: Mutex::new(StatusState {
                status,
                status_message: status_message.into(),
                build_duration_ms: 0,
                last_updated_unix: 0,
                watcher: WatcherStatus::default(),
                watcher_log: Vec::new(),
            }),
        }
    }

    /// Let `content:` searches read files below `roots`, as configured and as
    /// resolved. Without this they read none.
    fn with_roots(mut self, roots: &[PathBuf]) -> Self {
        let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
        self.index.roots = with_resolved(&roots);
        self
    }

    /// Start with the run history kept in `state_dir`.
    fn with_run_history(mut self, state_dir: &Path) -> Self {
        let runs =
            RunHistory::load(&state_dir.join(run_history::FILE_NAME)).unwrap_or_else(|error| {
                eprintln!("Could not read the run history: {error}");
                RunHistory::default()
            });
        self.index.write().index.set_run_counts(runs.counts());
        self.runs = Mutex::new(runs);
        self
    }

    /// Change the run history, save it in `state_dir`, and let searches see it.
    /// If it cannot be saved, nothing changes.
    fn update_runs(
        &self,
        state_dir: &Path,
        change: impl FnOnce(&mut RunHistory),
    ) -> io::Result<()> {
        let mut runs = self.runs.lock().unwrap();
        let mut changed = runs.clone();
        change(&mut changed);
        ensure_private_dir(state_dir)?;
        changed.save(&state_dir.join(run_history::FILE_NAME))?;
        self.index.write().index.set_run_counts(changed.counts());
        *runs = changed;
        Ok(())
    }

    fn status(&self) -> MutexGuard<'_, StatusState> {
        self.status.lock().unwrap()
    }

    fn is_ready(&self) -> bool {
        self.status().status == DaemonStatus::Ready
    }
}

/// The served index with the caches tied to it.
const PENDING_MOVE_TTL: Duration = Duration::from_secs(30);
const MAX_PENDING_MOVES: usize = 256;

type PendingMoveMap = HashMap<String, (Instant, Vec<(String, i64)>)>;

struct IndexState {
    index: Index,
    /// Whole-index name/path orders shared by all queries. Its own mutex lets
    /// readers that share the index lock bring it up to date.
    orders: Mutex<OrderCache>,
    /// Preserved child `rc:` timestamps for directories whose intermediate rename
    /// target was already moved on before the next watcher read arrived.
    pending_moves: PendingMoveMap,
    /// Bumped by [`replace_index`], so a background reconcile can tell that the
    /// index it was updating is gone.
    generation: u64,
}

/// [`IndexState`] behind a read/write lock, with its entry count mirrored
/// in an atomic so status polls need no index lock at all.
struct IndexLock {
    state: RwLock<IndexState>,
    count: AtomicUsize,
    /// The directories `content:` searches may read below.
    roots: Vec<PathBuf>,
}

/// Exclusive access to the index; publishes the entry count when dropped.
struct IndexWrite<'a> {
    guard: RwLockWriteGuard<'a, IndexState>,
    count: &'a AtomicUsize,
}

impl Deref for IndexWrite<'_> {
    type Target = IndexState;

    fn deref(&self) -> &IndexState {
        &self.guard
    }
}

impl DerefMut for IndexWrite<'_> {
    fn deref_mut(&mut self) -> &mut IndexState {
        &mut self.guard
    }
}

impl Drop for IndexWrite<'_> {
    fn drop(&mut self) {
        self.count
            .store(self.guard.index.count(), AtomicOrdering::Relaxed);
    }
}

impl IndexLock {
    fn new(index: Index) -> Self {
        Self {
            count: AtomicUsize::new(index.count()),
            state: RwLock::new(IndexState {
                index,
                orders: Mutex::new(OrderCache::default()),
                pending_moves: HashMap::new(),
                generation: 0,
            }),
            roots: Vec::new(),
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, IndexState> {
        self.state.read().unwrap()
    }

    fn write(&self) -> IndexWrite<'_> {
        IndexWrite {
            guard: self.state.write().unwrap(),
            count: &self.count,
        }
    }

    #[cfg(test)]
    fn try_write(&self) -> Option<IndexWrite<'_>> {
        self.state.try_write().ok().map(|guard| IndexWrite {
            guard,
            count: &self.count,
        })
    }

    /// Entries in the index as of the last write.
    fn count(&self) -> usize {
        self.count.load(AtomicOrdering::Relaxed)
    }
}

#[derive(Clone, Debug, Default)]
struct WatcherStatus {
    is_healthy: bool,
    watched_dir_count: usize,
    watch_failure_count: usize,
    watch_overflow_count: u64,
    backend: WatcherBackend,
    watch_limit: Option<usize>,
}

const WATCHER_LOG_LIMIT: usize = 50;
const WATCHER_POLL_TIMEOUT: Duration = Duration::from_millis(250);
const WATCHER_REMEDIATION: &str = "Live updates unavailable: watcher setup failed. Enable fanotify with `sudo setcap cap_sys_admin,cap_dac_read_search+ep <path-to-toged>` (the `toged` beside your Toge binaries, or `$(command -v toged)`), then restart Toge.";

fn append_watcher_log(st: &mut StatusState, message: impl Into<String>) {
    let timestamp = current_unix_time();
    st.last_updated_unix = timestamp;
    st.watcher_log
        .push(format!("[{}] {}", timestamp, message.into()));
    if st.watcher_log.len() > WATCHER_LOG_LIMIT {
        let excess = st.watcher_log.len() - WATCHER_LOG_LIMIT;
        st.watcher_log.drain(0..excess);
    }
}

fn ensure_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn set_owner_only(path: &Path) -> io::Result<()> {
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))
}

fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let fd = stream.as_raw_fd();
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    // `size_of::<ucred>()` is a small compile-time constant that always fits in
    // `socklen_t` (a `u32` on Linux); the FFI signature requires this type.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "size_of::<ucred>() is a small constant that always fits in socklen_t"
    )]
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != std::mem::size_of::<libc::ucred>() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected peer credential size",
        ));
    }
    Ok(cred.uid)
}

fn authorize_peer(stream: &UnixStream) -> io::Result<()> {
    let peer = peer_uid(stream)?;
    let owner = unsafe { libc::geteuid() };
    if peer != owner {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unauthorized peer uid",
        ));
    }
    Ok(())
}

fn usage() {
    println!("toged [options]");
    println!("Options:");
    println!("  --socket <path>     Unix domain socket path");
    println!("  --config <path>     Config file path");
    println!("  --state-dir <path>  State directory (for index.bin)");
    println!("  --clean             Delete old index before starting");
    println!("  -h, --help          Show this help");
    println!("  -v, --version       Show version");
}

fn version() {
    println!("toged {}", env!("CARGO_PKG_VERSION"));
}

fn default_state_dir() -> PathBuf {
    env::var_os("XDG_STATE_HOME")
        .map_or_else(
            || {
                let home = env::var_os("HOME").expect("HOME not set");
                PathBuf::from(home).join(".local/state")
            },
            PathBuf::from,
        )
        .join("toge")
}

fn default_config_dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map_or_else(
            || {
                let home = env::var_os("HOME").expect("HOME not set");
                PathBuf::from(home).join(".config")
            },
            PathBuf::from,
        )
        .join("toge")
}

fn discover_roots(config: &Config) -> Vec<PathBuf> {
    if !config.roots.is_empty() {
        return config.roots.clone();
    }
    env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(PathBuf::from))
        .into_iter()
        .collect()
}

fn index_excludes(config: &Config) -> Excludes {
    let mut folders = Vec::new();
    let mut paths = Vec::new();
    for entry in &config.exclude_folders {
        if Path::new(entry).is_absolute() {
            let trimmed = entry.trim_end_matches('/');
            paths.push(PathBuf::from(if trimmed.is_empty() {
                "/"
            } else {
                trimmed
            }));
        } else {
            folders.push(entry.clone());
        }
    }
    Excludes {
        skip_hidden: config.exclude_hidden,
        skip_system_paths: true,
        patterns: config.exclude_patterns.clone(),
        folders,
        paths,
        include_only: config.include_only.clone(),
    }
}

fn fetches_metadata(config: &Config) -> bool {
    config.index_size
        || config.index_date_modified
        || config.index_date_created
        || config.index_date_accessed
        || config.index_folder_sizes
}

/// Parse a client's query, refusing filters the configuration cannot answer:
/// without indexed sizes, `sizedupe:` would silently find nothing or little.
fn parse_query(raw: &str, index_size: bool) -> Result<Query, String> {
    let query = Query::parse(raw).map_err(|error| error.to_string())?;
    if query.duplicate_sizes && !index_size {
        return Err(
            "sizedupe: needs indexed file sizes; set `size = true` under [index] in config.toml \
             and restart toged"
                .into(),
        );
    }
    Ok(query)
}

/// Walk the configured roots into a fresh index.
fn build_index(config: &Config, daemon: &Daemon) -> (Index, u64) {
    let start = Instant::now();
    let excludes = index_excludes(config);
    let fetch_metadata = fetches_metadata(config);
    let roots = discover_roots(config);

    let mut index = Index::new();
    let total_roots = roots.len();
    for (i, root) in roots.iter().enumerate() {
        {
            let mut st = daemon.status();
            st.status = DaemonStatus::Indexing;
            st.status_message = format!("Indexing {}/{}: {}", i + 1, total_roots, root.display());
        }
        walk(root, &mut index, &excludes, fetch_metadata);
    }

    index.set_folder_sizes(config.index_folder_sizes);
    index.compact();
    let duration_ms = elapsed_ms(start);
    (index, duration_ms)
}

/// Swap in a newly built index, invalidating IDs handed out by the old one.
/// Returns the new index generation.
fn replace_index(daemon: &Daemon, mut index: Index) -> u64 {
    let mut state = daemon.index.write();
    index.succeed(&state.index);
    let old = std::mem::replace(&mut state.index, index);
    state.pending_moves.clear();
    state.generation += 1;
    let generation = state.generation;
    drop(state);
    // Free the old index without holding the lock.
    drop(old);
    generation
}

/// Load the startup index and hand over to the watcher.
///
/// A cached index is served immediately and then reconciled with the disk in the
/// background, since changes made while the daemon was stopped can only be found
/// by walking. Without a usable cache, a fresh index is built first.
fn start_index(
    state_dir: &Path,
    config: &Config,
    daemon: &Daemon,
    watcher_failure: Option<&str>,
    reconciled_dirs_tx: Option<&mpsc::Sender<Vec<PathBuf>>>,
) {
    let start = Instant::now();
    let Ok(mut cached) = Index::load(&state_dir.join("index.bin")) else {
        let (index, duration) = build_index(config, daemon);
        let _ = save_index(&index, state_dir);
        let generation = replace_index(daemon, index);
        {
            let mut st = daemon.status();
            st.build_duration_ms = duration;
            st.last_updated_unix = current_unix_time();
            hand_off_to_watcher(&mut st, watcher_failure);
        }
        // Wait for watcher installation, then catch up any files/dirs created
        // after their parent was scanned during the cold build.
        loop {
            if daemon.status().status != DaemonStatus::StartingWatcher {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        if reconcile_served_index(config, daemon, generation) {
            let reconciled_dirs = {
                let state = daemon.index.read();
                let _ = save_index(&state.index, state_dir);
                reconciled_dirs_tx.map(|_| state.index.dir_paths())
            };
            if let (Some(tx), Some(dirs)) = (reconciled_dirs_tx, reconciled_dirs) {
                let _ = tx.send(dirs);
            }
        }
        return;
    };

    cached.set_folder_sizes(config.index_folder_sizes);
    let generation = replace_index(daemon, cached);
    {
        let mut st = daemon.status();
        st.build_duration_ms = elapsed_ms(start);
        st.last_updated_unix = current_unix_time();
        hand_off_to_watcher(&mut st, watcher_failure);
    }

    // Walk only once the watcher is installed: every change after that point is
    // seen by the watcher, and every change before it by the walk.
    loop {
        {
            let mut st = daemon.status();
            if st.status != DaemonStatus::StartingWatcher {
                if st.watcher.is_healthy {
                    st.status_message =
                        format!("Reconciling {} cached entries", daemon.index.count());
                }
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }

    if !reconcile_served_index(config, daemon, generation) {
        return;
    }
    let reconciled_dirs = {
        // Saving only reads the index, so queries keep running meanwhile.
        let state = daemon.index.read();
        let _ = save_index(&state.index, state_dir);
        reconciled_dirs_tx.map(|_| state.index.dir_paths())
    };
    if let (Some(tx), Some(dirs)) = (reconciled_dirs_tx, reconciled_dirs) {
        let _ = tx.send(dirs);
    }
    let mut st = daemon.status();
    st.build_duration_ms = elapsed_ms(start);
    st.last_updated_unix = current_unix_time();
    if st.status == DaemonStatus::Ready && st.watcher.is_healthy {
        st.status_message = format!(
            "Indexed {} entries in {}ms",
            daemon.index.count(),
            st.build_duration_ms
        );
    }
}

/// Let the watcher thread take over once the index is served. Without a
/// watcher thread nothing would leave `StartingWatcher`, so go straight to Ready.
fn hand_off_to_watcher(st: &mut StatusState, watcher_failure: Option<&str>) {
    if let Some(detail) = watcher_failure {
        mark_watcher_unavailable_locked(st, detail);
    } else {
        st.status = DaemonStatus::StartingWatcher;
        st.status_message = "Setting up file watcher".to_string();
    }
}

/// Reconcile the served index with the disk while it stays searchable.
/// Returns false, leaving the rest to the new owner, if the index was
/// replaced (generation `generation` ended) in the meantime.
fn reconcile_served_index(config: &Config, daemon: &Daemon, generation: u64) -> bool {
    reconcile_live(
        &discover_roots(config),
        &index_excludes(config),
        fetches_metadata(config),
        |step| {
            let mut state = daemon.index.write();
            if state.generation != generation {
                return false;
            }
            step(&mut state.index);
            true
        },
    );
    let mut state = daemon.index.write();
    if state.generation != generation {
        return false;
    }
    state.index.compact();
    true
}

fn save_index(index: &Index, state_dir: &Path) -> io::Result<()> {
    ensure_private_dir(state_dir)?;
    let path = state_dir.join("index.bin");
    index.save(&path)?;
    Ok(())
}

fn current_unix_time() -> i64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .cast_signed()
}

/// Milliseconds elapsed since `start`, saturating instead of wrapping in the
/// astronomically unlikely case a duration exceeds `u64::MAX` milliseconds.
fn elapsed_ms(start: Instant) -> u64 {
    u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)
}

fn is_ignored_path(path: &str, state_dir: &Path, config_dir: &Path, is_dir: bool) -> bool {
    let path = Path::new(path);
    canonical_starts_with(path, state_dir)
        || canonical_starts_with(path, config_dir)
        || has_hidden_ancestor_dir(path)
        || (is_dir
            && path.file_name().is_some_and(|name| {
                let bytes = name.as_encoded_bytes();
                bytes.len() > 1 && bytes.starts_with(b".")
            }))
}

fn is_within_roots(path: &str, roots: &[PathBuf]) -> bool {
    let path = Path::new(path);
    roots.iter().any(|root| path_matches_root(path, root))
}

fn path_matches_root(path: &Path, root: &Path) -> bool {
    match (fs::canonicalize(path), fs::canonicalize(root)) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        (_, Ok(root)) => path.starts_with(&root),
        _ => path.starts_with(root),
    }
}

fn metadata_snapshot(path: &str) -> (u64, i64, i64, i64) {
    let now = current_unix_time();
    let Ok(metadata) = fs::metadata(path) else {
        return (0, now, now, now);
    };

    let read_time = |value: io::Result<SystemTime>| {
        value
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map_or(now, |d| d.as_secs().cast_signed())
    };

    (
        metadata.len(),
        read_time(metadata.modified()),
        read_time(metadata.created()),
        read_time(metadata.accessed()),
    )
}

fn index_created_path(index: &mut Index, path: &str, is_dir: bool, config: &Config) {
    index_created_path_with(index, path, is_dir, metadata_snapshot(path), config);
}

/// [`index_created_path`] with metadata the caller already read, so the
/// `stat` can happen before the index lock is taken.
fn index_created_path_with(
    index: &mut Index,
    path: &str,
    is_dir: bool,
    metadata: (u64, i64, i64, i64),
    config: &Config,
) {
    let (size, modified, created, accessed) = metadata;
    index.insert_with_metadata(path, is_dir, size, modified, created, accessed);

    if is_dir {
        let excludes = index_excludes(config);
        walk(Path::new(path), index, &excludes, fetches_metadata(config));
    }
}

fn remove_deleted_path(index: &mut Index, path: &str, roots: &[PathBuf]) {
    // Files have no descendants. Configured roots are omitted by the initial
    // walk, but deleting a root must still remove its indexed subtree.
    match index.id_by_path(path) {
        Some(id) => {
            if !index.entry(id).is_dir {
                index.remove(path);
                return;
            }
        }
        None if roots.iter().any(|root| root == Path::new(path)) => {}
        None => return,
    }
    let deleted = Path::new(path);
    // Indexed paths are normalized, so every descendant starts with the
    // normalized path as a string; that cheap check skips parsing components
    // of every entry while the index lock is held.
    let prefix: PathBuf = deleted.components().collect();
    let prefix = prefix.to_string_lossy();
    let paths: Vec<String> = index
        .iter()
        .filter(|entry| entry.path_starts_with(prefix.as_ref()))
        .map(|entry| entry.path())
        .filter(|path| Path::new(path).starts_with(deleted))
        .collect();
    for path in paths {
        index.remove(&path);
    }
}

/// Remember a live change to `path`, if it is indexed.
fn record_change(index: &mut Index, path: &str, time: i64) {
    if let Some(id) = index.id_by_path(path) {
        index.record_change(id, time);
    }
}

/// Put back `changes`, taken with [`Index::changes_under`] before their entries
/// were removed, for the entries now at and below `path`.
fn restore_changes(index: &mut Index, path: &str, changes: &[(String, i64)]) {
    for (rest, time) in changes {
        record_change(index, &format!("{path}{rest}"), *time);
    }
}

#[cfg(test)]
fn mark_watcher_unavailable(daemon: &Daemon, detail: &str) {
    mark_watcher_unavailable_locked(&mut daemon.status(), detail);
}

fn mark_watcher_init_failed(daemon: &Daemon, err: &WatcherInitError) {
    let mut st = daemon.status();
    if err.backend != WatcherBackend::None {
        st.watcher.backend = err.backend;
    }
    if err.watch_limit.is_some() {
        st.watcher.watch_limit = err.watch_limit;
    }
    if err.watched_dir_count > 0 {
        st.watcher.watched_dir_count = err.watched_dir_count;
    }
    mark_watcher_unavailable_locked(&mut st, &err.detail);
}

fn mark_watcher_enospc(
    daemon: &Daemon,
    watch_count: usize,
    watch_limit: Option<usize>,
    context: &str,
) {
    let limit_suffix = watch_limit.map_or_else(String::new, |limit| format!(" ({limit})"));
    let detail = format!(
        "ENOSPC: inotify watch limit reached while watching {context} (fs.inotify.max_user_watches{limit_suffix}); upgrade to fanotify for unlimited watching"
    );
    eprintln!("{detail}");
    let mut st = daemon.status();
    st.watcher.backend = WatcherBackend::Inotify;
    st.watcher.watched_dir_count = watch_count;
    st.watcher.watch_limit = watch_limit;
    mark_watcher_unavailable_locked(&mut st, &detail);
}

fn mark_watcher_unavailable_locked(st: &mut StatusState, detail: &str) {
    st.watcher.is_healthy = false;
    st.watcher.watch_failure_count = st.watcher.watch_failure_count.max(1);
    st.status = DaemonStatus::Ready;
    st.status_message = if detail.is_empty() {
        WATCHER_REMEDIATION.to_string()
    } else {
        format!(
            "Live updates unavailable: {detail}. Enable fanotify with `sudo setcap cap_sys_admin,cap_dac_read_search+ep <path-to-toged>` (the `toged` beside your Toge binaries, or `$(command -v toged)`), then restart Toge."
        )
    };
    append_watcher_log(
        st,
        format!("watcher setup failed: {detail}; {WATCHER_REMEDIATION}"),
    );
}

fn status_response(st: &StatusState, indexed_count: usize) -> StatusResponse {
    StatusResponse {
        indexed_count,
        status: st.status.clone(),
        status_message: st.status_message.clone(),
        watcher_healthy: st.watcher.is_healthy,
        watched_dir_count: st.watcher.watched_dir_count,
        watch_failure_count: st.watcher.watch_failure_count,
        watch_overflow_count: st.watcher.watch_overflow_count,
        watcher_log: st.watcher_log.clone(),
        last_updated_unix: st.last_updated_unix,
        build_duration_ms: st.build_duration_ms,
        watcher_backend: st.watcher.backend,
        watch_limit: st.watcher.watch_limit,
    }
}

enum ActiveWatcher {
    Fanotify(FanotifyWatcher),
    Inotify(InotifyWatcher),
}

impl ActiveWatcher {
    fn kind(&self) -> &'static str {
        match self {
            Self::Fanotify(_) => "fanotify",
            Self::Inotify(_) => "inotify",
        }
    }

    fn watch_count(&self) -> usize {
        match self {
            Self::Fanotify(watcher) => watcher.fs_count(),
            Self::Inotify(watcher) => watcher.watch_count(),
        }
    }

    fn wait_for_events(&self, timeout: Duration) -> io::Result<bool> {
        match self {
            Self::Fanotify(watcher) => watcher.wait_for_events(timeout),
            Self::Inotify(watcher) => watcher.wait_for_events(timeout),
        }
    }

    fn watch_known_dirs(&mut self, root: &Path, known_dirs: &[PathBuf]) -> io::Result<usize> {
        match self {
            Self::Fanotify(watcher) => watcher.watch(root).map(|()| 0),
            Self::Inotify(watcher) => watcher.watch_known_dirs(root, known_dirs),
        }
    }
}

impl FsWatcher for ActiveWatcher {
    fn watch(&mut self, path: &Path) -> io::Result<()> {
        match self {
            Self::Fanotify(watcher) => watcher.watch(path),
            Self::Inotify(watcher) => watcher.watch(path),
        }
    }

    fn unwatch(&mut self, path: &Path) -> io::Result<()> {
        match self {
            Self::Fanotify(watcher) => watcher.unwatch(path),
            Self::Inotify(watcher) => watcher.unwatch(path),
        }
    }

    fn poll_events(&mut self) -> io::Result<Vec<WatchEvent>> {
        match self {
            Self::Fanotify(watcher) => watcher.poll_events(),
            Self::Inotify(watcher) => watcher.poll_events(),
        }
    }

    fn reports_new_folder_contents(&self) -> bool {
        match self {
            Self::Fanotify(watcher) => watcher.reports_new_folder_contents(),
            Self::Inotify(watcher) => watcher.reports_new_folder_contents(),
        }
    }
}

#[derive(Debug)]
struct WatcherInitError {
    detail: String,
    backend: WatcherBackend,
    watched_dir_count: usize,
    watch_limit: Option<usize>,
}

struct InitializedWatcher {
    watcher: ActiveWatcher,
    status: WatcherStatus,
    log_message: String,
}

fn is_permission_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || matches!(err.raw_os_error(), Some(libc::EPERM | libc::EACCES))
}

fn init_inotify_watcher(
    dirs: &[PathBuf],
    excludes: Excludes,
    known_dirs: Option<&[PathBuf]>,
) -> Result<InitializedWatcher, WatcherInitError> {
    let watch_limit = read_max_user_watches();
    let mut watcher = InotifyWatcher::new(excludes).map_err(|err| {
        let detail = if is_watch_limit_error(&err) {
            format!(
                "ENOSPC: inotify watch limit reached ({err}); increase fs.inotify.max_user_watches or upgrade to fanotify"
            )
        } else {
            format!("inotify initialization error: {err}")
        };
        WatcherInitError {
            detail,
            backend: WatcherBackend::Inotify,
            watched_dir_count: 0,
            watch_limit,
        }
    })?;

    for dir in dirs {
        let has_known_for_root =
            known_dirs.is_some_and(|known| known.iter().any(|path| path.starts_with(dir)));
        let result = if let Some(known) = known_dirs
            && has_known_for_root
        {
            watcher.watch_known_dirs(dir, known).map(|_| ())
        } else {
            watcher.watch(dir)
        };
        if let Err(err) = result {
            let detail = if is_watch_limit_error(&err) {
                format!(
                    "ENOSPC: inotify watch limit exceeded while watching {} (fs.inotify.max_user_watches); upgrade to fanotify for large directory trees",
                    dir.display()
                )
            } else {
                format!("failed to watch {} with inotify: {err}", dir.display())
            };
            return Err(WatcherInitError {
                detail,
                backend: WatcherBackend::Inotify,
                watched_dir_count: watcher.watch_count(),
                watch_limit,
            });
        }
    }

    let count = watcher.watch_count();
    Ok(InitializedWatcher {
        watcher: ActiveWatcher::Inotify(watcher),
        status: WatcherStatus {
            is_healthy: true,
            watched_dir_count: count,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            backend: WatcherBackend::Inotify,
            watch_limit,
        },
        log_message: format!("Watching {count} directories with inotify (unprivileged)"),
    })
}

fn init_watcher_with_known_dirs(
    dirs: &[PathBuf],
    excludes: Excludes,
    known_dirs: Option<&[PathBuf]>,
) -> Result<InitializedWatcher, WatcherInitError> {
    init_watcher_with(dirs, excludes, known_dirs, FanotifyWatcher::new)
}

fn init_watcher_with(
    dirs: &[PathBuf],
    excludes: Excludes,
    known_dirs: Option<&[PathBuf]>,
    try_fanotify: impl FnOnce() -> io::Result<FanotifyWatcher>,
) -> Result<InitializedWatcher, WatcherInitError> {
    match try_fanotify() {
        Ok(mut fanotify) => {
            let mut perm_denied = false;
            let mut failures = 0usize;
            let mut last_err = None;

            for dir in dirs {
                if let Err(err) = fanotify.watch(dir) {
                    if is_permission_error(&err) {
                        perm_denied = true;
                        break;
                    }
                    failures += 1;
                    eprintln!(
                        "Failed to install fanotify filesystem watch for {}: {}",
                        dir.display(),
                        err
                    );
                    last_err = Some(err.to_string());
                }
            }

            if perm_denied {
                return init_inotify_watcher(dirs, excludes, known_dirs);
            }

            if failures == 0 {
                return Ok(InitializedWatcher {
                    status: WatcherStatus {
                        is_healthy: true,
                        watched_dir_count: fanotify.fs_count(),
                        watch_failure_count: 0,
                        watch_overflow_count: 0,
                        backend: WatcherBackend::Fanotify,
                        watch_limit: None,
                    },
                    watcher: ActiveWatcher::Fanotify(fanotify),
                    log_message: "using fanotify filesystem watcher".to_string(),
                });
            }

            Err(WatcherInitError {
                detail: last_err.unwrap_or_else(|| "fanotify watch setup failed".into()),
                backend: WatcherBackend::Fanotify,
                watched_dir_count: 0,
                watch_limit: None,
            })
        }
        Err(err) if is_permission_error(&err) => init_inotify_watcher(dirs, excludes, known_dirs),
        Err(err) => Err(WatcherInitError {
            detail: format!("fanotify initialization error: {err}"),
            backend: WatcherBackend::None,
            watched_dir_count: 0,
            watch_limit: None,
        }),
    }
}

fn mark_watcher_ready(daemon: &Daemon, watcher_status: WatcherStatus, log_message: String) {
    let mut st = daemon.status();
    st.watcher = watcher_status;
    st.status = DaemonStatus::Ready;
    st.status_message = format!(
        "Indexed {} entries in {}ms",
        daemon.index.count(),
        st.build_duration_ms
    );
    append_watcher_log(&mut st, log_message);
}

/// Answer a request that takes a single response. `client` is watched during
/// long scans, which stop once it hangs up.
fn handle_request(
    req: Request,
    state_dir: &Path,
    config: &Config,
    daemon: &Daemon,
    client: Option<&UnixStream>,
) -> Response {
    match req {
        Request::Flush => {
            let state = daemon.index.read();
            match save_index(&state.index, state_dir) {
                Ok(()) => Response::Ok,
                Err(e) => Response::Error(e.to_string()),
            }
        }
        Request::Reindex => {
            let _ = fs::remove_file(state_dir.join("index.bin"));
            {
                let mut st = daemon.status();
                st.status = DaemonStatus::Indexing;
                st.status_message = "Reindexing".to_string();
            }
            let (new_index, duration) = build_index(config, daemon);
            if let Err(e) = save_index(&new_index, state_dir) {
                return Response::Error(e.to_string());
            }
            replace_index(daemon, new_index);
            let mut st = daemon.status();
            st.build_duration_ms = duration;
            st.last_updated_unix = current_unix_time();
            st.status = DaemonStatus::Ready;
            st.status_message = format!("Indexed {} entries", daemon.index.count());
            Response::Ok
        }
        Request::RecordRun { paths } => {
            let now = current_unix_time();
            let recorded = daemon.update_runs(state_dir, |runs| {
                for path in paths.iter().filter(|path| path.starts_with('/')) {
                    runs.record(path, now);
                }
            });
            match recorded {
                Ok(()) => Response::Ok,
                Err(e) => Response::Error(format!("could not save the run history: {e}")),
            }
        }
        Request::ClearRunHistory => match daemon.update_runs(state_dir, RunHistory::clear) {
            Ok(()) => Response::Ok,
            Err(e) => Response::Error(format!("could not clear the run history: {e}")),
        },
        Request::Status => {
            let st = daemon.status();
            Response::Status(status_response(&st, daemon.index.count()))
        }
        Request::Query(q) => {
            if !daemon.is_ready() {
                return Response::Error("daemon not ready".into());
            }
            handle_query(&daemon.index, &q, config.index_size, client)
        }
        Request::StreamQuery(_)
        | Request::OpenSession(_)
        | Request::OpenSessionPreview(_)
        | Request::OpenSessionPage { .. } => {
            Response::Error("stream request requires a streaming connection".into())
        }
        Request::Quit => unreachable!(),
    }
}

fn handle_query(
    index_lock: &IndexLock,
    q: &QueryRequest,
    index_size: bool,
    client: Option<&UnixStream>,
) -> Response {
    let query = match parse_query(&q.raw, index_size) {
        Ok(query) => query,
        Err(e) => return Response::Error(e),
    };

    let (state, ids) = if query.filters_content() {
        match match_contents(
            index_lock,
            &query,
            index_size,
            true,
            client,
            0,
            &mut |_, _| Ok(()),
        ) {
            Ok(matches) => (matches.state, matches.ids),
            Err(e) => return Response::Error(e.to_string()),
        }
    } else {
        prepare_query_ids(index_lock, &query, index_size, true)
    };
    let index = &state.index;

    let total = ids.len();
    let total_size: u64 = ids.iter().map(|&id| index.entry(id).summed_size()).sum();

    let offset = q.offset.min(total);
    let end = offset.saturating_add(q.max_results).min(total);
    let page = &ids[offset..end];

    let highlighter = q.highlight.then(|| Highlighter::new(&query));
    let rows = page
        .iter()
        .map(|&id| result_row(index.entry(id), highlighter.as_ref()))
        .collect();

    Response::Results(ResultsResponse {
        id: q.id,
        total_count: total,
        total_size,
        rows,
    })
}

/// Selects the entries whose cached metadata should be re-read.
type NeedsMetadata<'q> = Box<dyn Fn(&Entry) -> bool + 'q>;

/// Re-read the metadata of the entries `ids` (every entry for `None`) that
/// `needs` selects. The `stat` calls run under the shared lock `state`; only
/// values that changed take the exclusive lock, briefly. Returns a shared
/// lock on the refreshed index: if its epoch differs from the one `ids` came
/// from, `ids` are stale.
fn refresh_metadata<'a>(
    index_lock: &'a IndexLock,
    state: RwLockReadGuard<'a, IndexState>,
    ids: Option<&[u32]>,
    needs: &dyn Fn(&Entry) -> bool,
) -> RwLockReadGuard<'a, IndexState> {
    let index = &state.index;
    let epoch = index.epoch();
    let mut updates = Vec::new();
    let mut check = |id: u32| {
        let entry = index.entry(id);
        let original = entry.metadata();
        if needs(&entry)
            && let Some(metadata) = index.read_metadata(id)
            && metadata != original
        {
            updates.push((id, original, metadata));
        }
    };
    match ids {
        Some(ids) => ids.iter().copied().for_each(&mut check),
        None => (0..entry_id(index.count())).for_each(&mut check),
    }
    if updates.is_empty() {
        return state;
    }
    drop(state);
    apply_metadata(index_lock, epoch, &updates);
    index_lock.read()
}

/// Store metadata read under a shared lock at `epoch`, unless the IDs have
/// changed meaning or a writer has already updated that entry since.
fn apply_metadata(index_lock: &IndexLock, epoch: u64, updates: &[(u32, Metadata, Metadata)]) {
    if updates.is_empty() {
        return;
    }
    let mut state = index_lock.write();
    if state.index.epoch() == epoch {
        for &(id, original, metadata) in updates {
            if state.index.entry(id).metadata() == original {
                state.index.set_metadata_by_id(id, metadata);
            }
        }
    }
}

/// Refresh `entry`, a copy of entry `id`, from the filesystem, remembering a
/// changed value in `pending` for [`apply_metadata`].
fn refresh_copy(
    index: &Index,
    id: u32,
    entry: &mut Entry,
    pending: &mut Vec<(u32, Metadata, Metadata)>,
) {
    let original = entry.metadata();
    if let Some(metadata) = index.read_metadata(id)
        && metadata != original
    {
        entry.set_metadata(metadata);
        pending.push((id, original, metadata));
    }
}

/// Match and sort `query`, returning the IDs with the shared index lock they
/// are valid under. Does not apply `content:`, which [`match_contents`] adds.
fn prepare_query_ids<'a>(
    index_lock: &'a IndexLock,
    query: &Query,
    index_size: bool,
    apply_sort: bool,
) -> (RwLockReadGuard<'a, IndexState>, Vec<u32>) {
    let (sort_key, ascending) = sort_params(query.sort);

    // Indexing, reconciliation and watcher events maintain cached metadata.
    // Hydrate missing date fields instead of stat-ing every match on every
    // query/rebuild while holding the index lock.
    let needs_all_metadata = query.date_modified.is_some()
        || query.date_created.is_some()
        || query.date_accessed.is_some();
    let mut state = index_lock.read();
    if needs_all_metadata {
        state = refresh_metadata(index_lock, state, None, &|entry| {
            missing_query_dates(entry, query)
        });
    }

    let mut ids = match_query(&state.index, query);

    let needs: Option<NeedsMetadata<'_>> = if matches!(
        sort_key,
        SortKey::Modified | SortKey::Created | SortKey::Accessed
    ) && !needs_all_metadata
    {
        Some(Box::new(move |entry| missing_sort_date(entry, sort_key)))
    } else if index_size {
        Some(Box::new(|entry| !entry.is_dir && entry.size == 0))
    } else {
        None
    };
    if let Some(needs) = needs {
        let epoch = state.index.epoch();
        let revision = state.index.revision();
        let metadata_revision = state.index.metadata_revision();
        let activity_revision = state.index.activity_revision();
        let metadata_matters = needs_all_metadata || query.size.is_some() || query.duplicate_sizes;
        state = refresh_metadata(index_lock, state, Some(&ids), &needs);
        if state.index.epoch() != epoch
            || state.index.revision() != revision
            || (metadata_matters && state.index.metadata_revision() != metadata_revision)
            || (query.filters_activity() && state.index.activity_revision() != activity_revision)
        {
            ids = match_query(&state.index, query);
        }
    }

    if apply_sort {
        state
            .orders
            .lock()
            .unwrap()
            .sort(&state.index, &mut ids, sort_key, ascending);
    }

    (state, ids)
}

fn missing_sort_date(entry: &Entry, key: SortKey) -> bool {
    match key {
        SortKey::Modified => entry.modified == 0,
        SortKey::Created => entry.created == 0,
        SortKey::Accessed => entry.accessed == 0,
        _ => false,
    }
}

fn missing_query_dates(entry: &Entry, query: &Query) -> bool {
    (query.date_modified.is_some() && entry.modified == 0)
        || (query.date_created.is_some() && entry.created == 0)
        || (query.date_accessed.is_some() && entry.accessed == 0)
}

fn result_row(entry: EntryRef<'_>, highlighter: Option<&Highlighter>) -> ResultRow {
    let path = entry.path();
    let display_path = match highlighter {
        Some(highlighter) => highlight_path(&path, highlighter),
        None => path,
    };
    ResultRow {
        path: display_path,
        name: entry.name().to_string(),
        parent: entry.parent().unwrap_or_default().to_string(),
        extension: entry.extension().to_string(),
        is_dir: entry.is_dir,
        size: entry.size,
        modified_unix: entry.modified,
        created_unix: entry.created,
        accessed_unix: entry.accessed,
    }
}

/// Write one length-prefixed stream frame. `deadline` bounds the whole write;
/// `None` waits as long as the client takes to read, which is only safe
/// while no lock is held.
fn write_stream_event(
    stream: &mut UnixStream,
    event: &StreamEvent,
    deadline: Option<Instant>,
) -> io::Result<()> {
    let bytes = event.encode();
    if bytes.len() > MAX_STREAM_FRAME_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "stream frame too large",
        ));
    }
    let length = (bytes.len() as u64).to_le_bytes();
    for mut pending in [length.as_slice(), bytes.as_slice()] {
        while !pending.is_empty() {
            let timeout = deadline
                .map(|deadline| {
                    deadline
                        .checked_duration_since(Instant::now())
                        .filter(|duration| !duration.is_zero())
                        .ok_or_else(|| {
                            io::Error::new(io::ErrorKind::TimedOut, "stream deadline exceeded")
                        })
                })
                .transpose()?;
            stream.set_write_timeout(timeout)?;
            match stream.write(pending) {
                Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "stream closed")),
                Ok(written) => pending = &pending[written..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
    Ok(())
}

/// Total time a stream may spend holding the index lock.
const STREAM_LOCK_BUDGET: Duration = Duration::from_mins(1);
/// Entries visited per lock hold, so a stream that has stopped returning rows
/// (past `max_results`, or few matches) still lets other requests in.
const STREAM_SLICE_ENTRIES: usize = 1 << 16;

/// The entries a stream has yet to visit, as IDs of the index epoch it last
/// saw.
enum StreamCursor {
    /// Matches or trigram candidates, in the order they are streamed.
    Ids { ids: Vec<u32>, next: usize },
    /// Every slot in `next..end`, then `moved`: unvisited entries that a
    /// removal moved into an already visited slot.
    Scan {
        next: u32,
        end: u32,
        moved: Vec<u32>,
    },
}

impl StreamCursor {
    fn pop(&mut self) -> Option<u32> {
        match self {
            Self::Ids { ids, next } => {
                let id = ids.get(*next).copied()?;
                *next += 1;
                Some(id)
            }
            Self::Scan { next, end, moved } => {
                if next < end {
                    *next += 1;
                    Some(*next - 1)
                } else {
                    moved.pop()
                }
            }
        }
    }

    /// Follow removals that renumbered entries while the lock was released.
    fn renumber(&mut self, remap: &std::collections::HashMap<u32, Option<u32>>, count: usize) {
        let current = |id: u32| remap.get(&id).copied().unwrap_or(Some(id));
        match self {
            Self::Ids { ids, next } => {
                *ids = ids[*next..].iter().filter_map(|&id| current(id)).collect();
                *next = 0;
            }
            Self::Scan { next, end, moved } => {
                *moved = moved.iter().filter_map(|&id| current(id)).collect();
                // Removal moves the last entry down into the freed slot. An
                // unvisited entry that lands behind the scan is visited later;
                // one that lands ahead of it is reached by the scan itself.
                for (&original, &now) in remap {
                    if let Some(now) = now
                        && (*next..*end).contains(&original)
                        && now < *next
                    {
                        moved.push(now);
                    }
                }
                *end = (*end).min(entry_id(count));
            }
        }
    }
}

/// Stream the results of `request`, holding the shared index lock only while
/// filling each batch. The lock is released while the client reads, so a slow
/// reader such as a pager holds up nothing but its own stream, and other
/// readers run alongside it. Metadata read while filling a batch is stored
/// under a brief exclusive lock afterwards.
fn stream_results(
    stream: &mut UnixStream,
    request: &StreamQueryRequest,
    index_lock: &IndexLock,
    index_size: bool,
) -> io::Result<()> {
    let query = match parse_query(&request.query.raw, index_size) {
        Ok(query) => query,
        Err(error) => {
            return write_stream_event(
                stream,
                &StreamEvent::Error(error),
                Some(Instant::now() + Duration::from_secs(5)),
            );
        }
    };
    let matcher = QueryMatcher::new(query.clone());
    let highlighter = request.query.highlight.then(|| Highlighter::new(&query));
    let needs_dates = query.date_modified.is_some()
        || query.date_created.is_some()
        || query.date_accessed.is_some();
    // Sorted streams already hold only matches, and so do streams of
    // duplicates, which are only known once every match has been seen, and
    // of contents, which are not read under the lock.
    let sorted = request.order == StreamOrder::Sorted;
    let matched = sorted || query.filters_duplicates() || query.filters_content();
    let mut summary = StreamSummary {
        id: request.query.id,
        total_count: 0,
        total_size: 0,
        returned_count: 0,
    };
    let mut budget = STREAM_LOCK_BUDGET;
    let (mut cursor, mut epoch, mut count) = {
        let mut started = Instant::now();
        // Index-order streams visit only trigram/extension candidates when
        // the query has a selective seed; posting lists are sorted, so order
        // holds. Otherwise every slot is scanned without an ID buffer.
        let (state, ids) = if query.filters_content() {
            let matches = match_contents(
                index_lock,
                &query,
                index_size,
                sorted,
                Some(stream),
                0,
                &mut |_, _| Ok(()),
            )?;
            // Reading files took no lock time.
            started = Instant::now();
            (matches.state, Some(matches.ids))
        } else if matched {
            let (state, ids) = prepare_query_ids(index_lock, &query, index_size, sorted);
            (state, Some(ids))
        } else {
            let state = index_lock.read();
            let ids = candidate_ids(&state.index, &query);
            (state, ids)
        };
        let index = &state.index;
        let cursor = match ids {
            Some(ids) => StreamCursor::Ids { ids, next: 0 },
            None => StreamCursor::Scan {
                next: 0,
                end: entry_id(index.count()),
                moved: Vec::new(),
            },
        };
        budget = budget.saturating_sub(started.elapsed());
        (cursor, index.epoch(), index.count())
    };
    let mut pending: Vec<(u32, Metadata, Metadata)> = Vec::new();
    loop {
        let mut rows = Vec::with_capacity(STREAM_BATCH_SIZE);
        let finished = {
            let state = index_lock.read();
            let index = &state.index;
            let started = Instant::now();
            if index.epoch() != epoch {
                let Some(removals) = index.removals_since(epoch) else {
                    drop(state);
                    return write_stream_event(
                        stream,
                        &StreamEvent::Error("the index was rebuilt during the stream".into()),
                        Some(Instant::now() + Duration::from_secs(5)),
                    );
                };
                let remap = Index::renumbering(removals, entry_id(count));
                cursor.renumber(&remap, index.count());
                epoch = index.epoch();
            }
            // Stays false when the batch fills or the slice runs out first.
            let mut finished = false;
            for visited in 0..STREAM_SLICE_ENTRIES {
                if visited % 4096 == 0 && started.elapsed() >= budget {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "stream deadline exceeded",
                    ));
                }
                let Some(id) = cursor.pop() else {
                    finished = true;
                    break;
                };
                // A copy, so metadata read now can be used before it is stored.
                let mut entry = *index.entry(id);
                if !matched && needs_dates && missing_query_dates(&entry, &query) {
                    refresh_copy(index, id, &mut entry, &mut pending);
                }
                if !matched && !matcher.matches(index.view(id, &entry)) {
                    continue;
                }
                if !matched && index_size && !entry.is_dir && entry.size == 0 {
                    refresh_copy(index, id, &mut entry, &mut pending);
                }
                let ordinal = summary.total_count;
                summary.total_count += 1;
                summary.total_size = summary
                    .total_size
                    .saturating_add(index.view(id, &entry).summed_size());
                if ordinal < request.query.offset
                    || summary.returned_count >= request.query.max_results
                {
                    continue;
                }
                rows.push(result_row(index.view(id, &entry), highlighter.as_ref()));
                summary.returned_count += 1;
                if rows.len() == STREAM_BATCH_SIZE {
                    break;
                }
            }
            budget = budget.saturating_sub(started.elapsed());
            count = index.count();
            finished
        };
        apply_metadata(index_lock, epoch, &pending);
        pending.clear();
        if !rows.is_empty() {
            write_stream_event(
                stream,
                &StreamEvent::Rows {
                    id: summary.id,
                    rows,
                },
                None,
            )?;
        }
        if finished {
            break;
        }
    }
    write_stream_event(stream, &StreamEvent::Done(summary), None)
}

fn handle_stream_request(
    stream: &mut UnixStream,
    request: &StreamQueryRequest,
    config: &Config,
    daemon: &Daemon,
) -> io::Result<()> {
    if !daemon.is_ready() {
        return write_stream_event(
            stream,
            &StreamEvent::Error("daemon not ready".into()),
            Some(Instant::now() + Duration::from_secs(5)),
        );
    }
    stream_results(stream, request, &daemon.index, config.index_size)
}

/// `path` with the parts that matched the query between `*`s.
fn highlight_path(path: &str, highlighter: &Highlighter) -> String {
    apply_highlight_ranges(path, &mut highlighter.spans(path, true))
}

fn apply_highlight_ranges(text: &str, ranges: &mut [(usize, usize)]) -> String {
    if ranges.is_empty() {
        return text.to_string();
    }

    ranges.sort_unstable_by_key(|(start, end)| (*start, *end));
    let mut merged = Vec::with_capacity(ranges.len());
    for &(start, end) in ranges.iter() {
        if let Some((_, last_end)) = merged.last_mut()
            && start <= *last_end
        {
            *last_end = (*last_end).max(end);
            continue;
        }
        merged.push((start, end));
    }

    let mut result = String::new();
    let mut last = 0;
    for (start, end) in merged {
        if start > text.len()
            || end > text.len()
            || start >= end
            || !text.is_char_boundary(start)
            || !text.is_char_boundary(end)
        {
            continue;
        }
        result.push_str(&text[last..start]);
        result.push('*');
        result.push_str(&text[start..end]);
        result.push('*');
        last = end;
    }
    result.push_str(&text[last..]);
    result
}

fn sort_params(sort: toge_core::query::Sort) -> (SortKey, bool) {
    match sort {
        toge_core::query::Sort::NameAsc => (SortKey::Name, true),
        toge_core::query::Sort::NameDesc => (SortKey::Name, false),
        toge_core::query::Sort::PathAsc => (SortKey::Path, true),
        toge_core::query::Sort::PathDesc => (SortKey::Path, false),
        toge_core::query::Sort::SizeAsc => (SortKey::Size, true),
        toge_core::query::Sort::SizeDesc => (SortKey::Size, false),
        toge_core::query::Sort::ModifiedAsc => (SortKey::Modified, true),
        toge_core::query::Sort::ModifiedDesc => (SortKey::Modified, false),
        toge_core::query::Sort::CreatedAsc => (SortKey::Created, true),
        toge_core::query::Sort::CreatedDesc => (SortKey::Created, false),
        toge_core::query::Sort::AccessedAsc => (SortKey::Accessed, true),
        toge_core::query::Sort::AccessedDesc => (SortKey::Accessed, false),
        toge_core::query::Sort::ExtensionAsc => (SortKey::Extension, true),
        toge_core::query::Sort::ExtensionDesc => (SortKey::Extension, false),
        toge_core::query::Sort::RecentChangeAsc => (SortKey::RecentChange, true),
        toge_core::query::Sort::RecentChangeDesc => (SortKey::RecentChange, false),
        toge_core::query::Sort::RunCountAsc => (SortKey::RunCount, true),
        toge_core::query::Sort::RunCountDesc => (SortKey::RunCount, false),
    }
}

fn read_request(stream: &mut UnixStream) -> io::Result<Option<Request>> {
    let mut len_buf = [0u8; 8];
    match stream.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = usize::try_from(u64::from_le_bytes(len_buf)).unwrap_or(usize::MAX);
    if len > MAX_IPC_MESSAGE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request too large",
        ));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Request::decode(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        .map(Some)
}

fn write_response(stream: &mut UnixStream, resp: &Response) -> io::Result<()> {
    let bytes = resp.encode();
    stream.write_all(&(bytes.len() as u64).to_le_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

/// Whether `req` is a single-response query that reads file contents.
fn scans_contents(req: &Request) -> bool {
    // The text check spares other queries from being parsed twice.
    matches!(req, Request::Query(q) if q.raw.to_ascii_lowercase().contains("content:")
        && Query::parse(&q.raw).is_ok_and(|query| query.filters_content()))
}

fn serve(
    state_dir: &Path,
    config_dir: &Path,
    config: &Config,
    daemon: &Arc<Daemon>,
    socket_path: &Path,
) -> io::Result<()> {
    ensure_private_dir(state_dir.parent().unwrap_or(state_dir))?;
    if let Some(parent) = socket_path.parent() {
        ensure_private_dir(parent)?;
    }
    let _ = fs::remove_file(socket_path);
    let listener = UnixListener::bind(socket_path)?;
    set_owner_only(socket_path)?;

    let mut workers = Vec::new();
    for mut s in listener.incoming().flatten() {
        if let Err(e) = authorize_peer(&s) {
            let _ = write_response(&mut s, &Response::Error(e.to_string()));
            continue;
        }
        let req = match read_request(&mut s) {
            Ok(Some(req)) => req,
            Ok(None) => continue,
            Err(e) => {
                let _ = write_response(&mut s, &Response::Error(e.to_string()));
                continue;
            }
        };

        if matches!(req, Request::Quit) {
            let _ = write_response(&mut s, &Response::Ok);
            break;
        }

        // Requests are read serially above (cheap: local clients write their
        // whole message immediately), but the potentially slow part — running
        // the query against the index — runs on its own thread so one slow
        // request (e.g. a broad substring scan) can't stall every other
        // connection behind it, as a single-threaded accept loop would.
        let state_dir = state_dir.to_path_buf();
        let config_dir = config_dir.to_path_buf();
        let config = config.clone();
        let daemon = Arc::clone(daemon);
        // Sessions stay open until the client leaves, and streams wait on
        // their reader, so Quit shuts their sockets down to unblock them;
        // `content:` scans may run for minutes. Other requests finish on
        // their own.
        let interruptible = matches!(
            req,
            Request::OpenSession(_)
                | Request::OpenSessionPreview(_)
                | Request::OpenSessionPage { .. }
                | Request::StreamQuery(_)
        ) || scans_contents(&req);
        let session_socket = interruptible.then(|| s.try_clone().ok()).flatten();
        let handle = thread::spawn(move || match req {
            Request::StreamQuery(request) => {
                // Transport failures close the connection. EOF without Done
                // lets clients distinguish an interrupted stream from success.
                let _ = handle_stream_request(&mut s, &request, &config, &daemon);
            }
            ref request @ (Request::OpenSession(ref open)
            | Request::OpenSessionPreview(ref open)) => {
                let preview = matches!(request, Request::OpenSessionPreview(_));
                let env = session::SessionEnv::new(&config, &state_dir, &config_dir);
                let _ = session::serve_session_with_preview(&mut s, open, &env, &daemon, preview);
            }
            Request::OpenSessionPage { open, rows } => {
                let env = session::SessionEnv::new(&config, &state_dir, &config_dir);
                let _ = session::serve_session_with_page(&mut s, &open, &env, &daemon, rows);
            }
            req => {
                let resp = handle_request(req, &state_dir, &config, &daemon, Some(&s));
                let _ = write_response(&mut s, &resp);
            }
        });
        workers.push((handle, session_socket));
        workers.retain(|(handle, _)| !handle.is_finished());
    }
    // Refuse new clients before waiting on the in-flight ones.
    drop(listener);
    let _ = fs::remove_file(socket_path);
    for (_, socket) in &workers {
        if let Some(socket) = socket {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
    for (handle, _) in workers {
        let _ = handle.join();
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut socket_path: Option<PathBuf> = None;
    let mut config_path: Option<PathBuf> = None;
    let mut state_dir: Option<PathBuf> = None;
    let mut clean = false;

    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                usage();
                process::exit(0);
            }
            "-v" | "--version" => {
                version();
                process::exit(0);
            }
            "--socket" => {
                socket_path = Some(PathBuf::from(iter.next().expect("missing socket path")));
            }
            "--config" => {
                config_path = Some(PathBuf::from(iter.next().expect("missing config path")));
            }
            "--state-dir" => {
                state_dir = Some(PathBuf::from(iter.next().expect("missing state dir")));
            }
            "--clean" => clean = true,
            _ => {}
        }
    }

    let state_dir = state_dir.unwrap_or_else(default_state_dir);
    let config_dir = default_config_dir();
    ensure_private_dir(&state_dir).unwrap();
    ensure_private_dir(&config_dir).unwrap();

    if clean {
        let _ = fs::remove_file(state_dir.join("index.bin"));
    }

    let mut config = config_path
        .as_deref()
        .map_or_else(
            || Config::load(&config_dir.join("config.toml")),
            Config::load,
        )
        .unwrap_or_else(|_| Config::default_config());
    // Folder sizes are sums of file sizes, so they need those indexed.
    config.index_size |= config.index_folder_sizes;

    let daemon = Daemon::new(
        Index::new(),
        DaemonStatus::LoadingIndex,
        "Checking for cached index",
    );
    let daemon = Arc::new(
        daemon
            .with_roots(&discover_roots(&config))
            .with_run_history(&state_dir),
    );

    let socket = socket_path.unwrap_or_else(|| state_dir.join("toged.sock"));

    let shutdown = Arc::new(AtomicBool::new(false));
    let (reconciled_tx, reconciled_rx) = mpsc::channel::<Vec<PathBuf>>();

    let watcher_state = Arc::clone(&daemon);
    let watcher_state_dir = state_dir.clone();
    let watcher_config_dir = config_dir.clone();
    let watcher_config = config.clone();
    let watcher_shutdown = Arc::clone(&shutdown);
    let watcher_failure = start_watcher(
        watcher_state,
        watcher_state_dir,
        watcher_config_dir,
        watcher_config,
        reconciled_rx,
        watcher_shutdown,
    );

    let index_state_dir = state_dir.clone();
    let index_config = config.clone();
    let index_state = Arc::clone(&daemon);
    let spawn_result = thread::Builder::new().spawn({
        let watcher_failure = watcher_failure.clone();
        let reconciled_tx = reconciled_tx.clone();
        move || {
            start_index(
                &index_state_dir,
                &index_config,
                &index_state,
                watcher_failure.as_deref(),
                Some(&reconciled_tx),
            );
        }
    });

    if let Err(err) = spawn_result {
        eprintln!("background indexing unavailable: {err}");
        start_index(
            &state_dir,
            &config,
            &daemon,
            watcher_failure.as_deref(),
            Some(&reconciled_tx),
        );
    }

    serve(&state_dir, &config_dir, &config, &daemon, &socket).unwrap();
    shutdown.store(true, AtomicOrdering::Release);
}

/// Watcher events applied per index-lock acquisition.
const WATCH_APPLY_BATCH: usize = 256;

/// What the watcher indexes: the configured roots and exclusions, minus the
/// daemon's own files. Directories are resolved once up front: fanotify reports
/// resolved paths, and resolving every event's path would cost a syscall per
/// component while the kernel queue fills.
struct WatchScope {
    /// Roots as configured and as resolved.
    roots: Vec<PathBuf>,
    excludes: Excludes,
    /// The state and config directories, as given and as resolved.
    own_dirs: Vec<PathBuf>,
}

/// `dirs` as given, and as resolved where that differs.
fn with_resolved(dirs: &[&Path]) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for dir in dirs {
        all.push(dir.to_path_buf());
        if let Ok(resolved) = fs::canonicalize(dir)
            && resolved != *dir
        {
            all.push(resolved);
        }
    }
    all
}

impl WatchScope {
    fn new(roots: &[PathBuf], excludes: Excludes, state_dir: &Path, config_dir: &Path) -> Self {
        let roots: Vec<&Path> = roots.iter().map(PathBuf::as_path).collect();
        Self {
            roots: with_resolved(&roots),
            excludes,
            own_dirs: with_resolved(&[state_dir, config_dir]),
        }
    }

    fn covers(&self, path: &str, is_dir: bool) -> bool {
        let path = Path::new(path);
        self.roots.iter().any(|root| path.starts_with(root))
            && !self.own_dirs.iter().any(|dir| path.starts_with(dir))
            && !is_hidden_dir_path(path, is_dir)
            && !excluded_under_roots(path, &self.roots, &self.excludes)
    }
}

/// Overflow reconciles run off the watcher thread, which must keep draining
/// the kernel queue; an overflow during a run schedules one more run.
#[derive(Default)]
struct Resync {
    running: bool,
    again: bool,
}

fn request_resync(
    resync: &Arc<Mutex<Resync>>,
    daemon: &Arc<Daemon>,
    config: &Config,
    state_dir: &Path,
) {
    {
        let mut pending = resync.lock().unwrap();
        if pending.running {
            pending.again = true;
            return;
        }
        pending.running = true;
    }
    let (resync, daemon, config, state_dir) = (
        Arc::clone(resync),
        Arc::clone(daemon),
        config.clone(),
        state_dir.to_path_buf(),
    );
    thread::spawn(move || {
        loop {
            resync_after_overflow(&daemon, &config, &state_dir);
            let mut pending = resync.lock().unwrap();
            if !pending.again {
                pending.running = false;
                break;
            }
            pending.again = false;
        }
        let mut st = daemon.status();
        st.watcher.is_healthy = st.watcher.watch_failure_count == 0;
    });
}

/// Lost events can only be recovered by walking. The current index keeps
/// serving queries meanwhile, as at startup.
fn resync_after_overflow(daemon: &Daemon, config: &Config, state_dir: &Path) {
    daemon.status().status_message = "Reconciling after watcher overflow".to_string();
    let generation = daemon.index.read().generation;
    let start = Instant::now();
    if reconcile_served_index(config, daemon, generation) {
        {
            let state = daemon.index.read();
            let _ = save_index(&state.index, state_dir);
        }
        let mut st = daemon.status();
        st.build_duration_ms = elapsed_ms(start);
        st.last_updated_unix = current_unix_time();
        st.status_message = format!("Reindexed {} entries", daemon.index.count());
        append_watcher_log(&mut st, "reindex completed after watcher overflow");
    }
}

/// A watcher event checked against the [`WatchScope`], with its disk reads
/// already done, so applying it under the index lock stays cheap.
#[derive(Debug)]
enum IndexChange {
    Create {
        path: String,
        is_dir: bool,
        metadata: (u64, i64, i64, i64),
        /// Whether what a folder already holds is new as well, rather than
        /// unchanged or reported by events of its own.
        with_contents: bool,
    },
    Delete {
        path: String,
    },
    Modify {
        path: String,
        metadata: (u64, i64, i64, i64),
    },
    Move {
        from: String,
        to: String,
        /// Whether `to` is a folder, or nothing if it is gone again.
        is_dir: Option<bool>,
    },
    Overflow,
}

/// Whether the item at `path` is a folder, or nothing if there is none. A link to
/// a folder is not one.
fn is_dir_on_disk(path: &str) -> Option<bool> {
    fs::symlink_metadata(path).ok().map(|found| found.is_dir())
}

/// Resolve raw events without holding the index lock. Events outside the
/// scope (e.g. build output in an excluded folder) are dropped here.
fn resolve_events(
    events: Vec<WatchEvent>,
    scope: &WatchScope,
    watcher: &impl FsWatcher,
) -> Vec<IndexChange> {
    let created = |path: String, is_dir, with_contents| IndexChange::Create {
        metadata: metadata_snapshot(&path),
        path,
        is_dir,
        with_contents,
    };
    let move_pairs: Vec<Option<(String, String)>> = events
        .iter()
        .map(|event| match event {
            WatchEvent::Move { from, to } => Some((from.clone(), to.clone())),
            _ => None,
        })
        .collect();
    let mut changes = Vec::new();
    for (idx, event) in events.into_iter().enumerate() {
        match event {
            WatchEvent::Create { path, is_dir } => {
                if scope.covers(&path, is_dir) {
                    let with_contents = !watcher.reports_new_folder_contents();
                    changes.push(created(path, is_dir, with_contents));
                }
            }
            WatchEvent::MovedIn { path, is_dir } => {
                if scope.covers(&path, is_dir) {
                    changes.push(created(path, is_dir, false));
                }
            }
            WatchEvent::Delete { path } => {
                if scope.covers(&path, false) {
                    changes.push(IndexChange::Delete { path });
                }
            }
            WatchEvent::Modify { path } => {
                if scope.covers(&path, false) {
                    let metadata = metadata_snapshot(&path);
                    changes.push(IndexChange::Modify { path, metadata });
                }
            }
            WatchEvent::Move { from, to } => {
                // Covers most renames elsewhere without looking at the disk.
                if !scope.covers(&from, false) && !scope.covers(&to, false) {
                    continue;
                }
                let is_dir = is_dir_on_disk(&to);
                let to_covered = scope.covers(&to, is_dir.unwrap_or(false));
                // The old name can be in use again, by an item whose creation the
                // kernel merged into an event before this one.
                let from_is_dir = is_dir_on_disk(&from);
                let from_reused = from_is_dir.filter(|&is_dir| scope.covers(&from, is_dir));
                let has_onward_move = move_pairs[idx + 1..]
                    .iter()
                    .any(|pair| pair.as_ref().is_some_and(|(next_from, _)| next_from == &to));
                let was_moved_to_earlier = move_pairs[..idx]
                    .iter()
                    .any(|pair| pair.as_ref().is_some_and(|(_, prev_to)| prev_to == &from));
                if is_dir.is_none()
                    && from_reused.is_some()
                    && was_moved_to_earlier
                    && !has_onward_move
                {
                    // Kernel-merged move back (e.g. dir -> moved -> dir -> moved): keep current contents.
                    changes.push(IndexChange::Move {
                        to: from.clone(),
                        from,
                        is_dir: from_reused,
                    });
                    continue;
                }
                let reused = from_reused.map(|is_dir| created(from.clone(), is_dir, false));

                match (scope.covers(&from, false), to_covered) {
                    (false, false) => {}
                    (true, false) => changes.push(IndexChange::Delete { path: from }),
                    (false, true) => changes.push(created(to, is_dir.unwrap_or(false), false)),
                    (true, true) => changes.push(IndexChange::Move { from, to, is_dir }),
                }
                changes.extend(reused);
            }
            WatchEvent::Overflow { .. } => changes.push(IndexChange::Overflow),
        }
    }
    changes
}

/// What applying a batch of changes leaves for later ones.
#[derive(Default)]
struct Applied {
    /// Watcher log lines.
    log: Vec<String>,
    /// Modified files that are not indexed.
    unindexed: Vec<String>,
}

fn stash_pending_move(pending: &mut PendingMoveMap, path: String, changes: Vec<(String, i64)>) {
    if changes.is_empty() {
        return;
    }
    let now = Instant::now();
    pending.retain(|_, (recorded, _)| now.duration_since(*recorded) <= PENDING_MOVE_TTL);
    if pending.len() >= MAX_PENDING_MOVES
        && !pending.contains_key(&path)
        && let Some(oldest) = pending
            .iter()
            .min_by_key(|(_, (recorded, _))| *recorded)
            .map(|(key, _)| key.clone())
    {
        pending.remove(&oldest);
    }
    pending.insert(path, (now, changes));
}

/// Apply one resolved change to the index. Returns true when events were lost and
/// the index must be reconciled with the disk.
fn apply_change(
    index: &mut Index,
    pending_moves: &mut PendingMoveMap,
    change: &IndexChange,
    config: &Config,
    roots: &[PathBuf],
    applied: &mut Applied,
) -> bool {
    let log = &mut applied.log;
    let now = current_unix_time();
    match change {
        IndexChange::Create {
            path,
            is_dir,
            metadata,
            with_contents,
        } => {
            log.push(format!(
                "create {}{}",
                path,
                if *is_dir { " (dir)" } else { "" }
            ));
            let known = index.count();
            index_created_path_with(index, path, *is_dir, *metadata, config);
            record_change(index, path, now);
            if *with_contents {
                for id in known..index.count() {
                    index.record_change(entry_id(id), now);
                }
            }
        }
        IndexChange::Delete { path } => {
            log.push(format!("delete {path}"));
            remove_deleted_path(index, path, roots);
        }
        IndexChange::Modify { path, metadata } => {
            log.push(format!("modify {path}"));
            // Refresh only entries already indexed, with the same type.
            if let Some(id) = index.id_by_path(path) {
                let is_dir = index.entry(id).is_dir;
                let (size, modified, created, accessed) = *metadata;
                index.insert_with_metadata(path, is_dir, size, modified, created, accessed);
                index.record_change(id, now);
            } else {
                applied.unindexed.push(path.clone());
            }
        }
        IndexChange::Move { from, to, is_dir } => {
            log.push(format!("move {from} -> {to}"));
            // Only the moved item itself changed; what it holds keeps its times.
            let mut changes = index.changes_under(from);
            if let Some((recorded, saved)) = pending_moves.remove(from)
                && recorded.elapsed() <= PENDING_MOVE_TTL
                && changes.is_empty()
            {
                changes = saved;
            }
            remove_deleted_path(index, from, roots);
            if let Some(is_dir) = *is_dir {
                index_created_path(index, to, is_dir, config);
                restore_changes(index, to, &changes);
                // Fanotify names a folder as it is called now, so a file modified just
                // before this move was looked for in its new place.
                for path in &applied.unindexed {
                    if Path::new(path).starts_with(to) {
                        record_change(index, path, now);
                    }
                }
                record_change(index, to, now);
            } else {
                // Moved on or deleted before we read the disk: keep child times
                // across watcher reads until the onward move arrives.
                stash_pending_move(pending_moves, to.clone(), changes);
            }
        }
        IndexChange::Overflow => {
            eprintln!("filesystem watcher queue overflow — some events may have been lost");
            log.push(
                "overflow: filesystem watcher queue overflow — some events may have been lost"
                    .into(),
            );
            return true;
        }
    }
    false
}

/// Apply `changes` in chunks, releasing the index lock between chunks so
/// queries are not stuck behind a burst of filesystem activity. Returns
/// whether events were lost.
fn apply_changes(
    daemon: &Daemon,
    changes: &[IndexChange],
    config: &Config,
    roots: &[PathBuf],
) -> bool {
    let mut overflowed = false;
    let mut applied = Applied::default();
    for chunk in changes.chunks(WATCH_APPLY_BATCH) {
        let mut overflows = 0;
        {
            let mut state = daemon.index.write();
            let IndexState {
                index,
                pending_moves,
                ..
            } = &mut *state;
            for change in chunk {
                if apply_change(index, pending_moves, change, config, roots, &mut applied) {
                    overflows += 1;
                }
            }
        }
        let mut st = daemon.status();
        for line in applied.log.drain(..) {
            append_watcher_log(&mut st, line);
        }
        if overflows > 0 {
            st.watcher.watch_overflow_count += overflows;
            st.watcher.is_healthy = false;
            overflowed = true;
        }
    }
    overflowed
}

fn start_watcher(
    daemon: Arc<Daemon>,
    state_dir: PathBuf,
    config_dir: PathBuf,
    config: Config,
    reconciled_dirs_rx: mpsc::Receiver<Vec<PathBuf>>,
    shutdown: Arc<AtomicBool>,
) -> Option<String> {
    let spawn_result = thread::Builder::new()
        .name("fs-watcher".into())
        .spawn(move || {
            loop {
                if shutdown.load(AtomicOrdering::Acquire) {
                    return;
                }
                if daemon.status().status == DaemonStatus::StartingWatcher {
                    break;
                }
                thread::sleep(Duration::from_millis(20));
            }

            let dirs = discover_roots(&config);
            let excludes = index_excludes(&config);
            let known_dirs = daemon.index.read().index.dir_paths();
            let InitializedWatcher {
                mut watcher,
                status: watcher_status,
                log_message,
            } = match init_watcher_with_known_dirs(&dirs, excludes.clone(), Some(&known_dirs)) {
                Ok(initialized) => initialized,
                Err(err) => {
                    eprintln!("Failed to initialize filesystem watcher: {}", err.detail);
                    mark_watcher_init_failed(&daemon, &err);
                    return;
                }
            };

            let watch_limit = watcher_status.watch_limit;
            let mut last_watch_count = watcher_status.watched_dir_count;
            let scope = WatchScope::new(&dirs, excludes, &state_dir, &config_dir);
            let resync = Arc::new(Mutex::new(Resync::default()));
            mark_watcher_ready(&daemon, watcher_status, log_message);

            while !shutdown.load(AtomicOrdering::Acquire) {
                let mut added_watches = 0usize;
                while let Ok(reconciled_dirs) = reconciled_dirs_rx.try_recv() {
                    if matches!(watcher, ActiveWatcher::Inotify(_)) {
                        for root in &dirs {
                            match watcher.watch_known_dirs(root, &reconciled_dirs) {
                                Ok(added) => added_watches += added,
                                Err(err) => {
                                    if is_watch_limit_error(&err) {
                                        mark_watcher_enospc(
                                            &daemon,
                                            watcher.watch_count(),
                                            watch_limit,
                                            &format!("reconciled root {}", root.display()),
                                        );
                                        return;
                                    }
                                    eprintln!(
                                        "Failed to sync inotify watches for {}: {err}",
                                        root.display()
                                    );
                                }
                            }
                        }
                    }
                }
                if added_watches > 0 {
                    // Catch any files created in newly discovered directories between
                    // the reconciliation walk and inotify watch installation.
                    request_resync(&resync, &daemon, &config, &state_dir);
                }

                let events = match watcher.poll_events() {
                    Ok(ev) => ev,
                    Err(e) => {
                        if e.kind() == io::ErrorKind::WouldBlock {
                            let _ = watcher.wait_for_events(WATCHER_POLL_TIMEOUT);
                            continue;
                        }
                        if is_watch_limit_error(&e) {
                            mark_watcher_enospc(
                                &daemon,
                                watcher.watch_count(),
                                watch_limit,
                                "new subdirectory",
                            );
                            return;
                        }
                        eprintln!("{} poll error: {e}", watcher.kind());
                        thread::sleep(Duration::from_secs(1));
                        continue;
                    }
                };

                let current_watch_count = watcher.watch_count();
                if current_watch_count != last_watch_count {
                    last_watch_count = current_watch_count;
                    daemon.status().watcher.watched_dir_count = current_watch_count;
                }

                if events.is_empty() {
                    if let Err(e) = watcher.wait_for_events(WATCHER_POLL_TIMEOUT) {
                        eprintln!("{} wait error: {e}", watcher.kind());
                        thread::sleep(WATCHER_POLL_TIMEOUT);
                    }
                    continue;
                }

                let had_overflow = events
                    .iter()
                    .any(|event| matches!(event, WatchEvent::Overflow { .. }));
                let changes = resolve_events(events, &scope, &watcher);
                if had_overflow {
                    for root in &scope.roots {
                        if let Err(err) = watcher.watch(root) {
                            if is_watch_limit_error(&err) {
                                mark_watcher_enospc(
                                    &daemon,
                                    watcher.watch_count(),
                                    watch_limit,
                                    &format!("overflow repair for {}", root.display()),
                                );
                                return;
                            }
                            eprintln!(
                                "Failed to repair {} watches for {} after overflow: {err}",
                                watcher.kind(),
                                root.display()
                            );
                        }
                    }
                    let repaired_count = watcher.watch_count();
                    if repaired_count != last_watch_count {
                        last_watch_count = repaired_count;
                        daemon.status().watcher.watched_dir_count = repaired_count;
                    }
                }
                if apply_changes(&daemon, &changes, &config, &scope.roots) {
                    request_resync(&resync, &daemon, &config, &state_dir);
                }
            }
        });

    // Reported to start_index, which marks the daemon Ready once the index is
    // served; marking it here would be undone by the StartingWatcher hand-off.
    spawn_result.err().map(|error| {
        eprintln!("Failed to spawn filesystem watcher thread: {error}");
        format!("thread spawn error: {error}")
    })
}

#[cfg(test)]
fn is_own_path(path: &str, state_dir: &Path, config_dir: &Path) -> bool {
    is_ignored_path(path, state_dir, config_dir, false)
}

fn canonical_starts_with(path: &Path, root: &Path) -> bool {
    match (fs::canonicalize(path), fs::canonicalize(root)) {
        (Ok(path), Ok(root)) => path.starts_with(root),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
