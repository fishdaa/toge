//! Result sessions: keep a query's matching IDs in the daemon and serve only
//! the row ranges a client displays. See `toge_core::ipc::session`.

use crate::content::{ContentMatches, match_contents};
use crate::{
    Daemon, IndexLock, IndexState, NeedsMetadata, apply_metadata, current_unix_time,
    discover_roots, index_created_path, index_excludes, is_ignored_path, is_within_roots,
    missing_query_dates, missing_sort_date, parse_query, prepare_query_ids, refresh_copy,
    refresh_metadata, remove_deleted_path, restore_changes, sort_params,
};
use std::io;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::RwLockReadGuard;
use std::time::{Duration, Instant};
use toge_core::config::Config;
use toge_core::index::{Index, entry_id};
use toge_core::ipc::session::SESSION_PREVIEW_ROWS;
use toge_core::ipc::session::{
    MAX_SESSION_FETCH, MAX_SESSION_FRAME_SIZE, SessionOpen, SessionRequest, SessionResponse,
    SessionRow, SessionState, read_frame, write_frame,
};
use toge_core::matcher::{QueryMatcher, candidate_ids, retain_duplicates};
use toge_core::query::{Query, Sort};
use toge_core::sort::SortKey;
use toge_core::walker::{Excludes, excluded_under_roots};

/// Clients poll with `Sync`; a session left silent this long is abandoned.
const IDLE_TIMEOUT: Duration = Duration::from_mins(2);
/// Live refreshes re-run the whole query, so pace them by its cost.
const SYNC_MIN_INTERVAL: Duration = Duration::from_secs(1);
/// The same for `content:` queries, which read every candidate file again, and
/// how many times longer than their last run they pause.
const CONTENT_SYNC_MIN_INTERVAL: Duration = Duration::from_secs(10);
const CONTENT_SYNC_PAUSE_FACTOR: u32 = 20;
/// Queries answered within this time skip provisional previews: the final page
/// is about to arrive, so a preview would only flash.
const PREVIEW_DELAY: Duration = Duration::from_millis(15);
/// Matches whose metadata is read from disk after matching, from which the
/// remaining work is assumed to outlast [`PREVIEW_DELAY`].
const SLOW_METADATA_READS: usize = 1024;

pub(crate) struct SessionEnv<'a> {
    pub config: &'a Config,
    pub roots: Vec<PathBuf>,
    pub excludes: Excludes,
    pub state_dir: &'a Path,
    pub config_dir: &'a Path,
}

impl<'a> SessionEnv<'a> {
    pub fn new(config: &'a Config, state_dir: &'a Path, config_dir: &'a Path) -> Self {
        Self {
            config,
            roots: discover_roots(config),
            excludes: index_excludes(config),
            state_dir,
            config_dir,
        }
    }
}

pub(crate) struct Session {
    query: Query,
    sort: Option<(SortKey, bool)>,
    ids: Vec<u32>,
    total_size: u64,
    epoch: u64,
    revision: u64,
    metadata_revision: u64,
    activity_revision: u64,
    generation: u64,
    built_at: Instant,
    build_cost: Duration,
    /// The connection to watch while reading files, for `content:` queries.
    client: Option<UnixStream>,
    /// Tells the time `rc:` periods are relative to.
    clock: fn() -> i64,
}

fn query_sort(key: SortKey, ascending: bool) -> Sort {
    match (key, ascending) {
        (SortKey::Name, true) => Sort::NameAsc,
        (SortKey::Name, false) => Sort::NameDesc,
        (SortKey::Path, true) => Sort::PathAsc,
        (SortKey::Path, false) => Sort::PathDesc,
        (SortKey::Size, true) => Sort::SizeAsc,
        (SortKey::Size, false) => Sort::SizeDesc,
        (SortKey::Modified, true) => Sort::ModifiedAsc,
        (SortKey::Modified, false) => Sort::ModifiedDesc,
        (SortKey::Created, true) => Sort::CreatedAsc,
        (SortKey::Created, false) => Sort::CreatedDesc,
        (SortKey::Accessed, true) => Sort::AccessedAsc,
        (SortKey::Accessed, false) => Sort::AccessedDesc,
        (SortKey::Extension, true) => Sort::ExtensionAsc,
        (SortKey::Extension, false) => Sort::ExtensionDesc,
        (SortKey::RecentChange, true) => Sort::RecentChangeAsc,
        (SortKey::RecentChange, false) => Sort::RecentChangeDesc,
        (SortKey::RunCount, true) => Sort::RunCountAsc,
        (SortKey::RunCount, false) => Sort::RunCountDesc,
    }
}

impl Session {
    /// `client` is watched while files are read for `content:` filters, which
    /// stops once it hangs up.
    pub fn open(
        daemon: &Daemon,
        open: &SessionOpen,
        index_size: bool,
        client: Option<&UnixStream>,
    ) -> Result<Self, String> {
        if !daemon.is_ready() {
            return Err("daemon not ready".into());
        }
        let query = parse_query(&open.raw, index_size)?;
        let mut session = Self::unbuilt(query, open.sort, client);
        if session.query.filters_content() {
            let built = session.build_contents(&daemon.index, index_size, &mut |_, _| Ok(()));
            drop(built.map_err(|error| error.to_string())?);
        } else {
            session.build(&daemon.index, index_size);
        }
        Ok(session)
    }

    fn unbuilt(query: Query, sort: Option<(SortKey, bool)>, client: Option<&UnixStream>) -> Self {
        let client = client
            .filter(|_| query.filters_content())
            .and_then(|client| client.try_clone().ok());
        Self {
            query,
            sort,
            ids: Vec::new(),
            total_size: 0,
            epoch: 0,
            revision: 0,
            metadata_revision: 0,
            activity_revision: 0,
            generation: 0,
            built_at: Instant::now(),
            build_cost: Duration::ZERO,
            client,
            clock: current_unix_time,
        }
    }

    /// Run the query, passing the first matches to `preview` once it has taken
    /// `preview_after`. Until then `preview` gets no rows, and only decides
    /// whether to go on.
    fn open_preview(
        daemon: &Daemon,
        open: &SessionOpen,
        index_size: bool,
        client: Option<&UnixStream>,
        preview_after: Duration,
        mut preview: impl FnMut(&Index, &[u32]) -> io::Result<()>,
    ) -> io::Result<Self> {
        if !daemon.is_ready() {
            return Err(io::Error::other("daemon not ready"));
        }
        let index_lock = &daemon.index;
        let started = Instant::now();
        let mut preview = |index: &Index, ids: &[u32], now: bool| {
            let due = now || started.elapsed() >= preview_after;
            let shown = if due {
                ids.len().min(SESSION_PREVIEW_ROWS)
            } else {
                0
            };
            preview(index, &ids[..shown])
        };
        let mut query = parse_query(&open.raw, index_size).map_err(io::Error::other)?;
        if let Some((key, ascending)) = open.sort {
            query.sort = query_sort(key, ascending);
        }
        if query.filters_content() {
            // Which matches are duplicates is unknown until all are found.
            let previewable = !query.filters_duplicates();
            let mut session = Self::unbuilt(query, open.sort, client);
            drop(
                session.build_contents(index_lock, index_size, &mut |index, ids| {
                    preview(index, if previewable { ids } else { &[] }, false)
                })?,
            );
            return Ok(session);
        }
        let matcher = QueryMatcher::new(query.clone());
        let dates = query.date_modified.is_some()
            || query.date_created.is_some()
            || query.date_accessed.is_some();
        let state = index_lock.read();
        let index = &state.index;
        let epoch = index.epoch();
        let revision = index.revision();
        let metadata_revision = index.metadata_revision();
        let activity_revision = index.activity_revision();
        let activity_matters = query.filters_activity();
        let metadata_matters = dates || query.size.is_some() || query.duplicate_sizes;
        // Which matches are duplicates is unknown until all are found.
        let previewable = !query.filters_duplicates();
        let candidates = candidate_ids(index, &query);
        let count = candidates.as_ref().map_or(index.count(), Vec::len);
        let mut ids = Vec::new();
        let mut pending = Vec::new();
        for position in 0..count {
            let id = candidates
                .as_ref()
                .map_or(entry_id(position), |ids| ids[position]);
            // A copy, so metadata read now can be used before it is stored.
            let mut entry = *index.entry(id);
            if dates && missing_query_dates(&entry, &query) {
                refresh_copy(index, id, &mut entry, &mut pending);
            }
            if matcher.matches(index.view(id, &entry)) {
                ids.push(id);
                if previewable
                    && ids.len() <= SESSION_PREVIEW_ROWS
                    && (ids.len() == 1 || ids.len() % 32 == 0)
                {
                    preview(index, &ids, false)?;
                }
            }
            // Check disconnects even after the preview page is full.
            if position % 4096 == 0 {
                let shown: &[u32] = if previewable { &ids } else { &[] };
                preview(index, shown, false)?;
            }
        }
        retain_duplicates(index, &query, &mut ids);

        let (key, ascending) = sort_params(query.sort);
        let needs: Option<NeedsMetadata<'_>> = if matches!(
            key,
            SortKey::Modified | SortKey::Created | SortKey::Accessed
        ) && !dates
        {
            Some(Box::new(move |entry| missing_sort_date(entry, key)))
        } else if key == SortKey::Size && index_size {
            Some(Box::new(|entry| !entry.is_dir && entry.size == 0))
        } else {
            None
        };
        if !ids.is_empty() {
            // Matching was fast, but sorting may still have to read the disk.
            let reads = needs.as_ref().map_or(0, |needs| {
                ids.iter()
                    .filter(|&&id| needs(&index.entry(id)))
                    .take(SLOW_METADATA_READS)
                    .count()
            });
            preview(index, &ids, reads == SLOW_METADATA_READS)?;
        }
        drop(state);
        apply_metadata(index_lock, epoch, &pending);

        let mut state = index_lock.read();
        let unchanged = |index: &Index| {
            index.epoch() == epoch
                && index.revision() == revision
                && (!metadata_matters || index.metadata_revision() == metadata_revision)
                && (!activity_matters || index.activity_revision() == activity_revision)
        };
        if let Some(needs) = needs
            && unchanged(&state.index)
        {
            state = refresh_metadata(index_lock, state, Some(&ids), &needs);
        }
        if !unchanged(&state.index) {
            // The index changed under the preview; finish like a plain open.
            drop(state);
            let mut session =
                Self::open(daemon, open, index_size, client).map_err(io::Error::other)?;
            session.generation = 1;
            return Ok(session);
        }
        state
            .orders
            .lock()
            .unwrap()
            .sort(&state.index, &mut ids, key, ascending);
        let mut session = Self {
            query,
            sort: open.sort,
            ids,
            total_size: 0,
            epoch: state.index.epoch(),
            revision: state.index.revision(),
            metadata_revision: state.index.metadata_revision(),
            activity_revision: state.index.activity_revision(),
            generation: 1,
            built_at: Instant::now(),
            build_cost: started.elapsed(),
            client: None,
            clock: current_unix_time,
        };
        session.recount(&state.index);
        Ok(session)
    }

    pub fn state(&self) -> SessionState {
        SessionState {
            generation: self.generation,
            total_count: self.ids.len(),
            total_size: self.total_size,
        }
    }

    /// Re-run the query.
    fn build(&mut self, index_lock: &IndexLock, index_size: bool) {
        drop(self.build_locked(index_lock, index_size));
    }

    /// Re-run the query, returning the shared index lock the new IDs are
    /// valid under.
    fn build_locked<'a>(
        &mut self,
        index_lock: &'a IndexLock,
        index_size: bool,
    ) -> RwLockReadGuard<'a, IndexState> {
        if self.query.filters_content() {
            if let Ok(state) = self.build_contents(index_lock, index_size, &mut |_, _| Ok(())) {
                return state;
            }
            // Either the client hung up, or files could not be read safely. The
            // old IDs may be invalid, so show nothing until a later sync succeeds.
            let state = index_lock.read();
            self.ids.clear();
            self.total_size = 0;
            self.epoch = state.index.epoch();
            self.revision = u64::MAX;
            self.generation += 1;
            self.built_at = Instant::now();
            return state;
        }
        let started = Instant::now();
        self.move_change_window();
        let mut query = self.query.clone();
        if let Some((key, ascending)) = self.sort {
            query.sort = query_sort(key, ascending);
        }
        // Fetched rows refresh their own metadata, so re-reading every
        // zero-size match only pays off when the order depends on size.
        let size_sorted = sort_params(query.sort).0 == SortKey::Size;
        let (state, ids) = prepare_query_ids(index_lock, &query, index_size && size_sorted, true);
        self.ids = ids;
        let index = &state.index;
        self.recount(index);
        self.epoch = index.epoch();
        self.revision = index.revision();
        self.metadata_revision = index.metadata_revision();
        self.activity_revision = index.activity_revision();
        self.generation += 1;
        self.built_at = Instant::now();
        self.build_cost = started.elapsed();
        state
    }

    /// [`Session::build_locked`] for queries that read files, which can fail
    /// part-way; see [`match_contents`].
    fn build_contents<'a>(
        &mut self,
        index_lock: &'a IndexLock,
        index_size: bool,
        progress: &mut dyn FnMut(&Index, &[u32]) -> io::Result<()>,
    ) -> io::Result<RwLockReadGuard<'a, IndexState>> {
        let started = Instant::now();
        self.move_change_window();
        let mut query = self.query.clone();
        if let Some((key, ascending)) = self.sort {
            query.sort = query_sort(key, ascending);
        }
        let size_sorted = sort_params(query.sort).0 == SortKey::Size;
        let ContentMatches {
            state,
            ids,
            revision,
            metadata_revision,
            activity_revision,
        } = match_contents(
            index_lock,
            &query,
            index_size && size_sorted,
            true,
            self.client.as_ref(),
            SESSION_PREVIEW_ROWS,
            progress,
        )?;
        self.ids = ids;
        self.recount(&state.index);
        self.epoch = state.index.epoch();
        // Changes made during the scan are left for the next refresh.
        self.revision = revision;
        self.metadata_revision = metadata_revision;
        self.activity_revision = activity_revision;
        self.generation += 1;
        self.built_at = Instant::now();
        self.build_cost = started.elapsed();
        Ok(state)
    }

    /// Whether the retained IDs are valid for `index`. Results of a `content:`
    /// query are too costly to find again after every removal, so their IDs are
    /// brought up to date instead when possible.
    fn follow_removals(&mut self, index: &Index) -> bool {
        if self.epoch == index.epoch() {
            return true;
        }
        if !self.query.filters_content() {
            return false;
        }
        let Some(removals) = index.removals_since(self.epoch) else {
            return false;
        };
        let count = self.ids.iter().max().map_or(0, |&id| id + 1);
        let remap = Index::renumbering(removals, count);
        let before = self.ids.len();
        self.ids = (self.ids.iter())
            .filter_map(|&id| remap.get(&id).copied().unwrap_or(Some(id)))
            .collect();
        self.epoch = index.epoch();
        if self.ids.len() != before {
            self.recount(index);
            self.generation += 1;
        }
        true
    }

    /// Whether a size or timestamp change can alter which rows match or
    /// their order.
    fn depends_on_metadata(&self) -> bool {
        let query = &self.query;
        let (key, _) = self.sort.unwrap_or_else(|| sort_params(query.sort));
        query.size.is_some()
            || query.duplicate_sizes
            // A new modification time means new contents.
            || query.filters_content()
            || query.date_modified.is_some()
            || query.date_created.is_some()
            || query.date_accessed.is_some()
            || matches!(
                key,
                SortKey::Size | SortKey::Modified | SortKey::Created | SortKey::Accessed
            )
    }

    /// Whether a live change or an opened file can alter which rows match or
    /// their order.
    fn depends_on_activity(&self) -> bool {
        let (key, _) = self.sort.unwrap_or_else(|| sort_params(self.query.sort));
        self.query.filters_activity() || matches!(key, SortKey::RecentChange | SortKey::RunCount)
    }

    /// `rc:last5mins`, `rc:yesterday` and the like are relative to now, which moves
    /// on while the session is open.
    fn move_change_window(&mut self) {
        if self.query.recent_change.is_some()
            && let Ok(query) = Query::parse_at(&self.query.raw, (self.clock)())
        {
            self.query.recent_change = query.recent_change;
        }
    }

    /// Whether time alone has moved an entry into or out of the `rc:` period
    /// since the query last ran.
    fn has_outdated_changes(&mut self, index: &Index) -> bool {
        let previous = self.query.recent_change.clone();
        self.move_change_window();
        let (Some(previous), Some(current)) = (previous, &self.query.recent_change) else {
            return false;
        };
        // Changes come in when the end moves, as `rc:yesterday` does at midnight,
        // or when the clock was set back.
        if current.max != previous.max || current.min < previous.min {
            return true;
        }
        // A later start, as `rc:last5mins` always has, only drops results.
        let Some(min) = current.min else {
            return false;
        };
        self.ids
            .iter()
            .any(|&id| index.recent_change(id).is_some_and(|time| time < min))
    }

    fn recount(&mut self, index: &Index) {
        self.total_size = self
            .ids
            .iter()
            .map(|&id| index.entry(id).summed_size())
            .fold(0, u64::saturating_add);
    }

    /// Retained IDs are only meaningful for the index epoch they came from:
    /// returns a shared lock under which they are valid.
    fn ensure_valid<'a>(
        &mut self,
        index_lock: &'a IndexLock,
        index_size: bool,
    ) -> RwLockReadGuard<'a, IndexState> {
        let state = index_lock.read();
        if self.follow_removals(&state.index) {
            return state;
        }
        drop(state);
        self.build_locked(index_lock, index_size)
    }

    fn resort(&mut self, index_lock: &IndexLock, sort: Option<(SortKey, bool)>, index_size: bool) {
        self.sort = sort;
        let state = index_lock.read();
        if !self.follow_removals(&state.index) {
            drop(state);
            self.build(index_lock, index_size);
            return;
        }
        let (key, ascending) = sort.unwrap_or_else(|| sort_params(self.query.sort));
        let needs: Option<NeedsMetadata<'_>> = if matches!(
            key,
            SortKey::Modified | SortKey::Created | SortKey::Accessed
        ) {
            Some(Box::new(move |entry| missing_sort_date(entry, key)))
        } else if key == SortKey::Size && index_size {
            // Built without the bulk size refresh; sizes now decide the order.
            Some(Box::new(|entry| !entry.is_dir && entry.size == 0))
        } else {
            None
        };
        let state = match needs {
            Some(needs) => {
                let state = refresh_metadata(index_lock, state, Some(&self.ids), &needs);
                if !self.follow_removals(&state.index) {
                    drop(state);
                    self.build(index_lock, index_size);
                    return;
                }
                self.recount(&state.index);
                state
            }
            None => state,
        };
        state
            .orders
            .lock()
            .unwrap()
            .sort(&state.index, &mut self.ids, key, ascending);
        self.generation += 1;
    }

    pub fn handle(
        &mut self,
        daemon: &Daemon,
        request: SessionRequest,
        env: &SessionEnv,
    ) -> SessionResponse {
        let index_size = env.config.index_size;
        let index_lock = &daemon.index;
        match request {
            SessionRequest::Fetch { offset, len } => {
                if len > MAX_SESSION_FETCH {
                    return SessionResponse::Error("fetch range too large".into());
                }
                let state = self.ensure_valid(index_lock, index_size);
                let index = &state.index;
                let start = offset.min(self.ids.len());
                let end = start.saturating_add(len).min(self.ids.len());
                let mut pending = Vec::new();
                let rows = self.ids[start..end]
                    .iter()
                    .map(|&id| {
                        // Without metadata indexing, stat only the rows being shown.
                        let mut entry = *index.entry(id);
                        if entry.modified == 0 || (index_size && !entry.is_dir && entry.size == 0) {
                            refresh_copy(index, id, &mut entry, &mut pending);
                        }
                        SessionRow {
                            path: index.view(id, &entry).path(),
                            is_dir: entry.is_dir,
                            size: entry.size,
                            modified_unix: entry.modified,
                        }
                    })
                    .collect();
                let epoch = index.epoch();
                drop(state);
                apply_metadata(index_lock, epoch, &pending);
                SessionResponse::Rows {
                    state: self.state(),
                    offset,
                    rows,
                }
            }
            SessionRequest::Resort { sort } => {
                self.resort(index_lock, sort, index_size);
                SessionResponse::State(self.state())
            }
            SessionRequest::Locate { path } => {
                let state = self.ensure_valid(index_lock, index_size);
                let position = state
                    .index
                    .id_by_path(&path)
                    .and_then(|id| self.ids.iter().position(|&candidate| candidate == id));
                drop(state);
                SessionResponse::Located {
                    state: self.state(),
                    position,
                }
            }
            SessionRequest::Sync => {
                let state = index_lock.read();
                let index = &state.index;
                let valid = self.follow_removals(index);
                let pause = if self.query.filters_content() {
                    CONTENT_SYNC_MIN_INTERVAL.max(self.build_cost * CONTENT_SYNC_PAUSE_FACTOR)
                } else {
                    SYNC_MIN_INTERVAL.max(self.build_cost * 4)
                };
                let due = self.built_at.elapsed() >= pause;
                let metadata_changed = self.metadata_revision != index.metadata_revision();
                let stale = self.revision != index.revision()
                    || (metadata_changed && self.depends_on_metadata())
                    || (self.activity_revision != index.activity_revision()
                        && self.depends_on_activity())
                    || (valid && due && self.has_outdated_changes(index));
                if !valid || (stale && due) {
                    drop(state);
                    self.build(index_lock, index_size);
                } else if metadata_changed && !self.depends_on_metadata() {
                    // Rows and order are unchanged; only the size total moves.
                    self.recount(index);
                    self.metadata_revision = index.metadata_revision();
                }
                SessionResponse::State(self.state())
            }
            SessionRequest::Reconcile { paths } => {
                {
                    let mut state = index_lock.write();
                    for path in &paths {
                        reconcile_path(&mut state.index, path, env);
                    }
                }
                self.build(index_lock, index_size);
                SessionResponse::State(self.state())
            }
        }
    }
}

/// Bring one path's index entries in line with the filesystem, applying the
/// same root, ignore and exclude rules as the watcher.
fn reconcile_path(index: &mut Index, path: &str, env: &SessionEnv) {
    if !Path::new(path).is_absolute() || !is_within_roots(path, &env.roots) {
        return;
    }
    let metadata = std::fs::symlink_metadata(path).ok();
    let is_dir = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
    if is_ignored_path(path, env.state_dir, env.config_dir, is_dir) {
        return;
    }
    // The watcher may have seen the change first.
    let changes = index.changes_under(path);
    remove_deleted_path(index, path, &env.roots);
    if metadata.is_some() && !excluded_under_roots(Path::new(path), &env.roots, &env.excludes) {
        index_created_path(index, path, is_dir, env.config);
        restore_changes(index, path, &changes);
    }
}

/// True when the client has already hung up, e.g. because a newer keystroke
/// superseded this query. Such queries are skipped instead of queueing behind
/// the index lock ahead of the query the user is waiting for.
pub(crate) fn client_gone(stream: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut byte = 0u8;
    // SAFETY: a one-byte peek into a valid local buffer on an owned socket.
    let received = unsafe {
        libc::recv(
            stream.as_raw_fd(),
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    received == 0
}

/// Serve one session until the client disconnects or goes idle. The index
/// lock is held only while a single request is answered, never while writing.
#[cfg(test)]
pub(crate) fn serve_session(
    stream: &mut UnixStream,
    open: &SessionOpen,
    env: &SessionEnv,
    daemon: &Daemon,
) -> io::Result<()> {
    serve_session_with_preview(stream, open, env, daemon, false)
}

pub(crate) fn serve_session_with_preview(
    stream: &mut UnixStream,
    open: &SessionOpen,
    env: &SessionEnv,
    daemon: &Daemon,
    progressive: bool,
) -> io::Result<()> {
    // Clients of this request expect previews however fast the query is.
    let preview_after = progressive.then_some(Duration::ZERO);
    serve(stream, open, env, daemon, preview_after, None)
}

/// Serve a session whose completion carries its first `rows` rows, previewing
/// only queries that are still running after [`PREVIEW_DELAY`].
pub(crate) fn serve_session_with_page(
    stream: &mut UnixStream,
    open: &SessionOpen,
    env: &SessionEnv,
    daemon: &Daemon,
    rows: usize,
) -> io::Result<()> {
    serve(stream, open, env, daemon, Some(PREVIEW_DELAY), Some(rows))
}

/// Run the opening query, sending previews once it has taken `preview_after`.
/// The preview writer thread only exists for queries that reach that point.
fn open_progressively(
    stream: &UnixStream,
    open: &SessionOpen,
    index_size: bool,
    daemon: &Daemon,
    preview_after: Duration,
) -> io::Result<Result<Session, String>> {
    std::thread::scope(|scope| {
        let mut writer = None;
        let mut sent = 0;
        let opened = Session::open_preview(
            daemon,
            open,
            index_size,
            Some(stream),
            preview_after,
            |index, ids| {
                if client_gone(stream) {
                    return Err(io::Error::other("superseded"));
                }
                if ids.len() <= sent {
                    return Ok(());
                }
                sent = ids.len();
                let rows = ids
                    .iter()
                    .map(|&id| {
                        let entry = index.entry(id);
                        SessionRow {
                            path: entry.path(),
                            is_dir: entry.is_dir,
                            size: entry.size,
                            modified_unix: entry.modified,
                        }
                    })
                    .collect();
                let frame = SessionResponse::Rows {
                    state: SessionState {
                        generation: 0,
                        total_count: sent,
                        total_size: 0,
                    },
                    offset: 0,
                    rows,
                }
                .encode();
                if writer.is_none() {
                    let mut preview_stream = stream.try_clone()?;
                    // One queued preview bounds memory. A slow reader may miss an
                    // intermediate preview, but never delays the index computation.
                    let (sender, receiver) = std::sync::mpsc::sync_channel::<Vec<u8>>(1);
                    let handle = scope.spawn(move || -> io::Result<()> {
                        for frame in receiver {
                            write_frame(&mut preview_stream, &frame)?;
                        }
                        Ok(())
                    });
                    writer = Some((sender, handle));
                }
                match writer.as_ref().map(|(sender, _)| sender.try_send(frame)) {
                    Some(Err(std::sync::mpsc::TrySendError::Disconnected(_))) => {
                        Err(io::Error::other("preview connection closed"))
                    }
                    _ => Ok(()),
                }
            },
        )
        .map_err(|error| error.to_string());
        // The index lock is released before waiting for the preview writer.
        // Joining also keeps the completion frame after all previews.
        if let Some((sender, handle)) = writer {
            drop(sender);
            handle
                .join()
                .map_err(|_| io::Error::other("preview writer panicked"))??;
        }
        Ok(opened)
    })
}

fn serve(
    stream: &mut UnixStream,
    open: &SessionOpen,
    env: &SessionEnv,
    daemon: &Daemon,
    preview_after: Option<Duration>,
    first_rows: Option<usize>,
) -> io::Result<()> {
    stream.set_read_timeout(Some(IDLE_TIMEOUT))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    if client_gone(stream) {
        return Ok(());
    }
    let index_size = env.config.index_size;
    let opened = match preview_after {
        Some(delay) => open_progressively(stream, open, index_size, daemon, delay)?,
        None => Session::open(daemon, open, index_size, Some(stream)),
    };
    let mut session = match opened {
        Ok(session) => session,
        Err(error) => return write_frame(stream, &SessionResponse::Error(error).encode()),
    };
    let completion = match first_rows {
        Some(len) => session.handle(daemon, SessionRequest::Fetch { offset: 0, len }, env),
        None => SessionResponse::State(session.state()),
    };
    write_frame(stream, &completion.encode())?;
    while let Some(bytes) = read_frame(stream, MAX_SESSION_FRAME_SIZE)? {
        let response = match SessionRequest::decode(&bytes) {
            Ok(request) => session.handle(daemon, request, env),
            Err(error) => SessionResponse::Error(error),
        };
        write_frame(stream, &response.encode())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
