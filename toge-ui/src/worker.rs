use crate::model::{Command, Focus, PAGE, Results};
use slint::Model as _;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use toge_core::ipc::session::{SessionOpen, SessionRequest, SessionResponse, SessionState};
use toge_core::sort::SortKey;

/// How often an idle session asks the daemon whether its results changed.
const SYNC_INTERVAL: Duration = Duration::from_secs(1);
/// Fetches queued behind a fast scroll are dropped except for the latest few.
const FETCH_BACKLOG: usize = 4;
/// Pause in typing after which a query runs. Superseded queries are cancelled,
/// so this only has to absorb key repeat and fast bursts.
const TYPING_DEBOUNCE: Duration = Duration::from_millis(30);
/// How often the status bar refreshes the daemon's index summary.
const INDEX_STATUS_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone, Debug)]
pub struct Query {
    pub id: u64,
    pub text: String,
    pub due: Instant,
}
#[derive(Default)]
struct State {
    generation: u64,
    pending: Option<Query>,
    closed: bool,
    active: Option<(u64, std::os::unix::net::UnixStream)>,
    sort: Option<(i32, bool)>,
    /// Replaces the table's order for the latest query only.
    order: Option<(SortKey, bool)>,
}
impl State {
    fn supersede(&mut self) {
        self.generation += 1;
        if let Some((_, socket)) = self.active.take() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
    }
}
#[derive(Default)]
pub struct Mailbox {
    state: Mutex<State>,
    wake: Condvar,
    status_dirty: std::sync::atomic::AtomicBool,
}
impl Mailbox {
    /// Search for `text` in the order chosen in the table, or in `order`.
    pub fn submit(&self, text: String, order: Option<(SortKey, bool)>, immediate: bool) {
        let mut s = self.state.lock().unwrap();
        s.supersede();
        s.order = order;
        s.pending = Some(Query {
            id: s.generation,
            text,
            due: Instant::now()
                + if immediate {
                    Duration::ZERO
                } else {
                    TYPING_DEBOUNCE
                },
        });
        self.wake.notify_one();
    }
    /// Drop the current search without starting another. Nothing it still
    /// delivers is shown.
    pub fn cancel(&self) {
        let mut s = self.state.lock().unwrap();
        s.supersede();
        s.pending = None;
        s.order = None;
    }
    fn mark_status_dirty(&self) {
        self.status_dirty
            .store(true, std::sync::atomic::Ordering::Release);
    }
    fn take_status_dirty(&self) -> bool {
        self.status_dirty
            .swap(false, std::sync::atomic::Ordering::AcqRel)
    }
    /// Table sort used when the next session opens.
    pub fn set_sort(&self, sort: Option<(i32, bool)>) {
        let mut s = self.state.lock().unwrap();
        s.sort = sort;
        s.order = None;
    }
    pub fn sort(&self) -> Option<(i32, bool)> {
        self.state.lock().unwrap().sort
    }
    /// The order the current query's session should have.
    fn order(&self) -> Option<(SortKey, bool)> {
        let s = self.state.lock().unwrap();
        s.order.or_else(|| sort_key(s.sort))
    }
    pub fn closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }
    /// Identifies the current search until another one, even for the same text,
    /// replaces it. See [`Self::current`].
    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }
    pub fn current(&self, id: u64) -> bool {
        let s = self.state.lock().unwrap();
        !s.closed && s.generation == id
    }
    fn register(&self, id: u64, socket: &std::os::unix::net::UnixStream) -> std::io::Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.closed || s.generation != id {
            return Err(std::io::Error::other("superseded"));
        }
        s.active = Some((id, socket.try_clone()?));
        Ok(())
    }
    fn finish(&self, id: u64) {
        let mut s = self.state.lock().unwrap();
        if s.active.as_ref().is_some_and(|(active, _)| *active == id) {
            s.active = None;
        }
    }
    pub fn close(&self) {
        let mut s = self.state.lock().unwrap();
        s.closed = true;
        if let Some((_, socket)) = s.active.take() {
            let _ = socket.shutdown(std::net::Shutdown::Both);
        }
        self.wake.notify_one();
    }
    fn next(&self) -> Option<Query> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.closed {
                return None;
            }
            if let Some(q) = &s.pending {
                let remaining = q.due.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return s.pending.take();
                }
                s = self.wake.wait_timeout(s, remaining).unwrap().0;
            } else {
                s = self.wake.wait(s).unwrap();
            }
        }
    }
}

/// Table columns map to daemon sort keys; anything else keeps the query's order.
pub fn sort_key(sort: Option<(i32, bool)>) -> Option<(SortKey, bool)> {
    let (column, ascending) = sort?;
    let key = match column {
        0 => SortKey::Name,
        1 => SortKey::Path,
        2 => SortKey::Size,
        3 => SortKey::Modified,
        _ => return None,
    };
    Some((key, ascending))
}

/// Serve the window's searches. The first one starts the daemon; without one,
/// `wake_daemon` starts it already.
pub fn start(mailbox: Arc<Mailbox>, ui: slint::Weak<crate::AppWindow>, wake_daemon: bool) {
    // Serializes only the daemon-launch check, not query handling: each dispatched
    // query runs on its own thread so a slow/stale query (e.g. a broad substring
    // scan that takes ~1s server-side) can't stall a fresher one that supersedes
    // it mid-flight, the way a single shared worker thread would.
    let daemon_start = Arc::new(Mutex::new(()));
    let size_indexed = Arc::new(SizeIndexed::new(config_path()));
    if wake_daemon {
        let daemon_start = daemon_start.clone();
        std::thread::spawn(move || {
            let _guard = daemon_start.lock().unwrap();
            if let Err(error) = crate::client::ensure_daemon_running(&crate::client::socket_path())
            {
                eprintln!("Could not start toged: {error}");
            }
        });
    }
    {
        let (ui, socket, mailbox) = (ui.clone(), crate::client::socket_path(), mailbox.clone());
        std::thread::spawn(move || poll_index_status(&ui, &socket, &mailbox));
    }
    std::thread::spawn(move || {
        let socket = crate::client::socket_path();
        while let Some(q) = mailbox.next() {
            let mailbox = mailbox.clone();
            let ui = ui.clone();
            let socket = socket.clone();
            let daemon_start = daemon_start.clone();
            let size_indexed = size_indexed.clone();
            std::thread::spawn(move || {
                run_session(
                    &q,
                    &mailbox,
                    &ui,
                    &socket,
                    &daemon_start,
                    size_indexed.get(),
                );
            });
        }
    });
}

fn wait_until_ready(
    q: &Query,
    mailbox: &Arc<Mailbox>,
    ui: &slint::Weak<crate::AppWindow>,
    socket: &std::path::Path,
    daemon_start: &Arc<Mutex<()>>,
) -> std::io::Result<()> {
    {
        let _guard = daemon_start.lock().unwrap();
        crate::client::ensure_daemon_running(socket)?;
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if !mailbox.current(q.id) {
            return Err(std::io::Error::other("superseded"));
        }
        if Instant::now() >= deadline {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Daemon is still busy or indexing. Retry shortly.",
            ));
        }
        let status = match crate::client::status(socket) {
            Ok(status) => status,
            Err(error) if error.kind() == std::io::ErrorKind::TimedOut => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            Err(error) => return Err(error),
        };
        if status.status == toge_core::ipc::DaemonStatus::Ready {
            let summary = crate::format::index_status(&status);
            let health = crate::format::index_health(Some(&status));
            let degraded = watcher_degraded(&status);
            let (banner_text, action_label) = crate::format::watcher_banner_copy(&status);
            let ready_status = status.clone();
            let _ = ui.upgrade_in_event_loop(move |ui| {
                ui.set_index_status(summary.into());
                ui.set_index_health(health);
                if !ui.get_watcher_granting() {
                    ui.set_watcher_degraded(degraded);
                    if degraded {
                        ui.set_watcher_banner_text(banner_text.into());
                        ui.set_watcher_action_label(action_label.into());
                    } else {
                        ui.set_watcher_error("".into());
                    }
                }
                crate::windows::sync_options_watcher_status(Some(&ready_status));
            });
            return Ok(());
        }
        let message = crate::format::daemon_busy_status(&status);
        let summary = crate::format::index_status(&status);
        let health = crate::format::index_health(Some(&status));
        let degraded = watcher_degraded(&status);
        let (banner_text, action_label) = crate::format::watcher_banner_copy(&status);
        let m = mailbox.clone();
        let id = q.id;
        let _ = ui.upgrade_in_event_loop(move |ui| {
            if m.current(id) {
                ui.set_status(message.into());
                ui.set_index_status(summary.into());
                ui.set_index_health(health);
                m.mark_status_dirty();
                if !ui.get_watcher_granting() {
                    ui.set_watcher_degraded(degraded);
                    if degraded {
                        ui.set_watcher_banner_text(banner_text.into());
                        ui.set_watcher_action_label(action_label.into());
                    }
                }
            }
        });
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Keep only the latest few fetches of a backlog, preserving command order.
fn coalesce(commands: Vec<Command>) -> Vec<Command> {
    let mut kept_fetches = Vec::new();
    for command in commands.iter().rev() {
        if let Command::Fetch(page) = command
            && !kept_fetches.contains(page)
            && kept_fetches.len() < FETCH_BACKLOG
        {
            kept_fetches.push(*page);
        }
    }
    let mut seen = Vec::new();
    commands
        .into_iter()
        .filter(|command| match command {
            Command::Fetch(page) => {
                if kept_fetches.contains(page) && !seen.contains(page) {
                    seen.push(*page);
                    true
                } else {
                    false
                }
            }
            _ => true,
        })
        .collect()
}

/// What the UI should do with a daemon response besides adopting its state.
enum Reply {
    Rows {
        offset: usize,
        rows: Vec<toge_core::ipc::session::SessionRow>,
    },
    Located {
        focus: Focus,
        position: Option<usize>,
    },
    Rebuilt {
        rows: Vec<toge_core::ipc::session::SessionRow>,
    },
    Synced {
        rows: Vec<toge_core::ipc::session::SessionRow>,
    },
}

fn run_session(
    q: &Query,
    mailbox: &Arc<Mailbox>,
    ui: &slint::Weak<crate::AppWindow>,
    socket: &std::path::Path,
    daemon_start: &Arc<Mutex<()>>,
    size_indexed: bool,
) {
    let expanded = toge_core::filters::expand(&q.text, &crate::filters::current().filters)
        .map(std::borrow::Cow::into_owned);
    let (raw, query_error) = match expanded {
        Ok(raw) => {
            let error = toge_core::query::Query::parse(&raw).err();
            (raw, error)
        }
        Err(error) => (String::new(), Some(error)),
    };
    let outcome = (|| {
        if let Some(error) = &query_error {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                error.to_string(),
            ));
        }
        let open = || {
            let sort = mailbox.order();
            crate::client::open_session(
                socket,
                &SessionOpen {
                    raw: raw.clone(),
                    sort,
                },
                PAGE,
                |socket| mailbox.register(q.id, socket),
                |rows| {
                    if !mailbox.current(q.id) {
                        return Err(std::io::Error::other("superseded"));
                    }
                    let (m, id) = (mailbox.clone(), q.id);
                    ui.upgrade_in_event_loop(move |ui| {
                        if m.current(id) {
                            results(&ui).set_size_indexed(size_indexed);
                            if results(&ui).preview(rows, ui.get_selected()) {
                                ui.invoke_select_row(-1);
                            }
                            ui.set_busy(true);
                            ui.set_status("Searching… (preview)".into());
                        }
                    })
                    .map_err(|error| std::io::Error::other(error.to_string()))
                },
            )
            .map(|(session, rows)| (session, rows, sort))
        };
        // The daemon is nearly always up, so check on it only if opening fails.
        let (mut session, rows, sort) = match open() {
            Err(error) if crate::client::daemon_unavailable(&error) => {
                wait_until_ready(q, mailbox, ui, socket, daemon_start)?;
                open()?
            }
            opened => opened?,
        };
        let (commands, inbox) = channel();
        let (m, id, state) = (mailbox.clone(), q.id, session.state());
        ui.upgrade_in_event_loop(move |ui| {
            if m.current(id) {
                opened(&ui, &m, commands, state, rows, sort, size_indexed);
            }
        })
        .map_err(|error| std::io::Error::other(error.to_string()))?;
        serve_commands(q, mailbox, ui, &mut session, &inbox)
    })();
    mailbox.finish(q.id);
    if let Err(error) = outcome {
        let (m, id) = (mailbox.clone(), q.id);
        let _ = ui.upgrade_in_event_loop(move |ui| {
            if m.current(id) {
                results(&ui).detach();
                ui.set_busy(false);
                ui.set_has_error(true);
                ui.set_has_query_error(query_error.is_some());
                ui.set_status(if query_error.is_some() {
                    error.to_string().into()
                } else {
                    format!("{error} — Retry to reconnect").into()
                });
            }
        });
    }
}

fn first_page<S: std::io::Read + std::io::Write>(
    session: &mut toge_core::ipc::session::SessionClient<S>,
) -> std::io::Result<Vec<toge_core::ipc::session::SessionRow>> {
    crate::client::fetch_page(session, PAGE)
}

/// Ask the daemon for changes. Returns the new first page if the session moved
/// on from the state the UI last adopted, or `None` to leave the UI asleep.
fn sync<S: std::io::Read + std::io::Write>(
    session: &mut toge_core::ipc::session::SessionClient<S>,
    shown: SessionState,
) -> std::io::Result<Option<Vec<toge_core::ipc::session::SessionRow>>> {
    session.request(&SessionRequest::Sync)?;
    if session.state() == shown {
        return Ok(None);
    }
    first_page(session).map(Some)
}

fn serve_commands(
    q: &Query,
    mailbox: &Arc<Mailbox>,
    ui: &slint::Weak<crate::AppWindow>,
    session: &mut toge_core::ipc::session::SessionClient<std::os::unix::net::UnixStream>,
    inbox: &Receiver<Command>,
) -> std::io::Result<()> {
    // The state the UI was last told about. An action can move the session on
    // without the UI adopting its state; the next sync then catches up.
    let mut shown = session.state();
    loop {
        if !mailbox.current(q.id) {
            return Ok(());
        }
        let first = match inbox.recv_timeout(SYNC_INTERVAL) {
            Ok(command) => Some(command),
            Err(RecvTimeoutError::Timeout) => None,
            // The UI attached a newer session or closed.
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let Some(first) = first else {
            if let Some(rows) = sync(session, shown)? {
                shown = session.state();
                post(mailbox, ui, q.id, shown, Reply::Synced { rows })?;
            }
            continue;
        };
        let backlog = std::iter::once(first).chain(inbox.try_iter()).collect();
        for command in coalesce(backlog) {
            if !mailbox.current(q.id) {
                return Ok(());
            }
            let adopted = !matches!(command, Command::Action { .. } | Command::Export { .. });
            match command {
                Command::Action {
                    generation,
                    offset,
                    len,
                    action,
                } => {
                    let outcome =
                        selection_paths(session, generation, offset, len, || mailbox.current(q.id));
                    let state = session.state();
                    let m = mailbox.clone();
                    let id = q.id;
                    ui.upgrade_in_event_loop(move |ui| {
                        if !m.current(id) {
                            return;
                        }
                        match outcome {
                            Ok(paths) if results(&ui).generation() == generation => {
                                set_search_status(&ui, state, results(&ui).size_indexed.get());
                                ui.invoke_resolved_action(
                                    action.into(),
                                    slint::ModelRc::new(slint::VecModel::from(
                                        paths
                                            .into_iter()
                                            .map(slint::SharedString::from)
                                            .collect::<Vec<_>>(),
                                    )),
                                );
                            }
                            Ok(_) => ui.set_status(
                                "Results changed — select the items again and retry".into(),
                            ),
                            Err(error) => ui.set_status(format!("Action failed: {error}").into()),
                        }
                    })
                    .map_err(|error| std::io::Error::other(error.to_string()))?;
                }
                Command::Export {
                    destination,
                    format,
                    size_indexed,
                } => {
                    let outcome =
                        crate::export::export(session, &destination, format, size_indexed, || {
                            mailbox.current(q.id)
                        });
                    let message = match outcome {
                        Ok((path, rows)) => format!(
                            "Exported {} to {}",
                            crate::actions::item_count(rows),
                            path.display()
                        ),
                        Err(error) => format!("Could not export: {error}"),
                    };
                    // Shown even if a newer search replaced this one.
                    ui.upgrade_in_event_loop(move |ui| ui.invoke_show_notice(message.into()))
                        .map_err(|error| std::io::Error::other(error.to_string()))?;
                }
                Command::Fetch(page) => {
                    let request = SessionRequest::Fetch {
                        offset: page * PAGE,
                        len: PAGE,
                    };
                    if let SessionResponse::Rows { offset, rows, .. } = session.request(&request)? {
                        post(
                            mailbox,
                            ui,
                            q.id,
                            session.state(),
                            Reply::Rows { offset, rows },
                        )?;
                    }
                }
                Command::Resort(sort) => {
                    session.request(&SessionRequest::Resort {
                        sort: sort_key(sort),
                    })?;
                    let rows = first_page(session)?;
                    post(mailbox, ui, q.id, session.state(), Reply::Rebuilt { rows })?;
                }
                Command::Locate { path, focus } => {
                    locate(session, mailbox, ui, q.id, path, focus)?;
                }
                Command::Reconcile { paths, select } => {
                    reconcile(session, &paths)?;
                    let rows = first_page(session)?;
                    post(mailbox, ui, q.id, session.state(), Reply::Rebuilt { rows })?;
                    match select {
                        Some(path) => locate(session, mailbox, ui, q.id, path, Focus::Scroll)?,
                        None => post(
                            mailbox,
                            ui,
                            q.id,
                            session.state(),
                            Reply::Located {
                                focus: Focus::Scroll,
                                position: None,
                            },
                        )?,
                    }
                }
            }
            if adopted {
                shown = session.state();
            }
        }
    }
}

/// Collect only the action's paths, leaving the bounded display cache alone.
/// Abort if any batch belongs to a rebuilt order; mixing generations could
/// otherwise rename, open or delete items the user did not select.
fn selection_paths<S: std::io::Read + std::io::Write>(
    session: &mut toge_core::ipc::session::SessionClient<S>,
    generation: u64,
    offset: usize,
    len: usize,
    current: impl Fn() -> bool,
) -> std::io::Result<Vec<String>> {
    use toge_core::ipc::session::MAX_SESSION_FETCH;
    let end = offset
        .checked_add(len)
        .filter(|&end| end <= session.state().total_count)
        .ok_or_else(|| std::io::Error::other("Selection is no longer available"))?;
    let mut paths = Vec::new();
    let mut start = offset;
    while start < end {
        if !current() || session.state().generation != generation {
            return Err(std::io::Error::other(
                "Results changed — select the items again and retry",
            ));
        }
        let count = (end - start).min(MAX_SESSION_FETCH);
        match session.request(&SessionRequest::Fetch {
            offset: start,
            len: count,
        })? {
            SessionResponse::Rows {
                state,
                offset,
                rows,
            } if state.generation == generation && offset == start && rows.len() == count => {
                paths.extend(rows.into_iter().map(|row| row.path));
            }
            _ => {
                return Err(std::io::Error::other(
                    "Results changed — select the items again and retry",
                ));
            }
        }
        start += count;
    }
    Ok(paths)
}

/// Keep a single UI action within the wire protocol's per-request path limit.
/// The caller publishes one refreshed page after every batch has completed.
fn reconcile<S: std::io::Read + std::io::Write>(
    session: &mut toge_core::ipc::session::SessionClient<S>,
    paths: &[String],
) -> std::io::Result<()> {
    for batch in paths.chunks(toge_core::ipc::session::MAX_SESSION_RECONCILE) {
        session.request(&SessionRequest::Reconcile {
            paths: batch.to_vec(),
        })?;
    }
    Ok(())
}

fn locate(
    session: &mut toge_core::ipc::session::SessionClient<std::os::unix::net::UnixStream>,
    mailbox: &Arc<Mailbox>,
    ui: &slint::Weak<crate::AppWindow>,
    id: u64,
    path: String,
    focus: Focus,
) -> std::io::Result<()> {
    if let SessionResponse::Located { position, .. } =
        session.request(&SessionRequest::Locate { path })?
    {
        post(
            mailbox,
            ui,
            id,
            session.state(),
            Reply::Located { focus, position },
        )?;
    }
    Ok(())
}

fn post(
    mailbox: &Arc<Mailbox>,
    ui: &slint::Weak<crate::AppWindow>,
    id: u64,
    state: SessionState,
    reply: Reply,
) -> std::io::Result<()> {
    let m = mailbox.clone();
    ui.upgrade_in_event_loop(move |ui| {
        if m.current(id) {
            apply(&ui, state, reply);
        }
    })
    .map_err(|error| std::io::Error::other(error.to_string()))
}

pub fn results(ui: &crate::AppWindow) -> impl std::ops::Deref<Target = Results> + '_ {
    struct Handle(slint::ModelRc<slint::ModelRc<slint::StandardListViewItem>>);
    impl std::ops::Deref for Handle {
        type Target = Results;
        fn deref(&self) -> &Results {
            self.0.as_any().downcast_ref::<Results>().unwrap()
        }
    }
    Handle(ui.get_rows())
}

fn status_text(state: SessionState, size_indexed: bool) -> String {
    crate::format::search_status(state.total_count, state.total_size, size_indexed)
}

fn set_search_status(ui: &crate::AppWindow, state: SessionState, size_indexed: bool) {
    let text = status_text(state, size_indexed);
    ui.set_result_summary(text.clone().into());
    ui.set_status(text.into());
}

/// Whether the daemon's filesystem watcher has failed or is degraded.
/// During initial startup/indexing before the watcher initializes, `watcher_healthy`
/// is still false with zero failures, so we only flag degradation once the daemon is
/// ready or has recorded a watch failure.
pub fn watcher_degraded(status: &toge_core::ipc::StatusResponse) -> bool {
    !status.watcher_healthy
        && (status.watch_failure_count > 0 || status.status == toge_core::ipc::DaemonStatus::Ready)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WatcherBannerState {
    degraded: bool,
    text: String,
    action_label: String,
}

/// Keep the status bar's index summary and watcher health current, checking
/// every 3s and waking the UI only when something changed.
/// Only reads daemon status; searches are what start the daemon. Stops when
/// the window closes.
type MainPollSnapshot = (String, crate::IndexHealth, Option<WatcherBannerState>);

fn build_poll_snapshots(
    raw_status: Option<&toge_core::ipc::StatusResponse>,
) -> (MainPollSnapshot, Option<crate::format::LiveUpdatesView>) {
    let health = crate::format::index_health(raw_status);
    let main = match raw_status {
        Some(status) => {
            let degraded = watcher_degraded(status);
            let (text, action_label) = crate::format::watcher_banner_copy(status);
            (
                crate::format::index_status(status),
                health,
                Some(WatcherBannerState {
                    degraded,
                    text,
                    action_label,
                }),
            )
        }
        None => ("Index unavailable".to_string(), health, None),
    };
    let options =
        raw_status.map(|status| crate::format::live_updates_view(status, watcher_degraded(status)));
    (main, options)
}

fn poll_main_should_publish(
    mailbox: &Mailbox,
    shown_main: Option<&MainPollSnapshot>,
    next_main: &MainPollSnapshot,
) -> bool {
    mailbox.take_status_dirty() || shown_main != Some(next_main)
}

fn poll_index_status(
    ui: &slint::Weak<crate::AppWindow>,
    socket: &std::path::Path,
    mailbox: &Mailbox,
) {
    let mut shown_main: Option<MainPollSnapshot> = None;
    let mut shown_options: Option<Option<crate::format::LiveUpdatesView>> = None;
    while !mailbox.closed() {
        let raw_status = crate::client::status(socket).ok();
        let (next_main, next_options) = build_poll_snapshots(raw_status.as_ref());
        let main_changed = poll_main_should_publish(mailbox, shown_main.as_ref(), &next_main);
        let options_changed = shown_options.as_ref() != Some(&next_options);
        if main_changed || options_changed {
            if main_changed {
                shown_main = Some(next_main.clone());
            }
            if options_changed {
                shown_options = Some(next_options);
            }
            let (text, health, watcher_state) = next_main;
            let raw_for_options = raw_status;
            let posted = ui.clone().upgrade_in_event_loop(move |ui| {
                if main_changed {
                    ui.set_index_status(text.into());
                    ui.set_index_health(health);
                    if let Some(banner) = watcher_state
                        && !ui.get_watcher_granting()
                    {
                        ui.set_watcher_degraded(banner.degraded);
                        if banner.degraded {
                            ui.set_watcher_banner_text(banner.text.into());
                            ui.set_watcher_action_label(banner.action_label.into());
                        } else {
                            ui.set_watcher_error("".into());
                        }
                    }
                }
                if options_changed {
                    crate::windows::sync_options_watcher_status(raw_for_options.as_ref());
                }
            });
            if posted.is_err() {
                return;
            }
        }
        std::thread::sleep(INDEX_STATUS_INTERVAL);
    }
}

fn opened(
    ui: &crate::AppWindow,
    mailbox: &Mailbox,
    commands: std::sync::mpsc::Sender<Command>,
    state: SessionState,
    rows: Vec<toge_core::ipc::session::SessionRow>,
    sort: Option<(SortKey, bool)>,
    size_indexed: bool,
) {
    let results = results(ui);
    let previous = results
        .take_preview_selection()
        .or_else(|| results.path(ui.get_selected()));
    results.set_size_indexed(size_indexed);
    results.attach(commands, state);
    results.fill(state.generation, 0, rows);
    // A header click while the session was opening was sent to the old session.
    if mailbox.order() != sort {
        results.send(Command::Resort(mailbox.sort()));
    }
    ui.set_has_error(false);
    ui.set_busy(false);
    set_search_status(ui, state, size_indexed);
    match previous {
        // The previously selected path may still match; keep it selected.
        Some(path) => {
            results.send(Command::Locate {
                path,
                focus: Focus::Scroll,
            });
        }
        None => ui.invoke_select_row(if state.total_count > 0 { 0 } else { -1 }),
    }
    follow_rename(ui, &results);
}

/// List nothing, after the search was cancelled.
pub fn show_nothing(ui: &crate::AppWindow) {
    results(ui).clear();
    ui.invoke_select_row(-1);
    ui.set_busy(false);
    ui.set_has_error(false);
    ui.set_has_query_error(false);
    ui.set_result_summary("".into());
    ui.set_status("Type to search".into());
}

/// Re-attach an open inline rename editor to its path's new position.
fn follow_rename(ui: &crate::AppWindow, results: &Results) {
    if !ui.get_rename_path().is_empty() {
        results.send(Command::Locate {
            path: ui.get_rename_path().to_string(),
            focus: Focus::Rename,
        });
    }
}

fn apply(ui: &crate::AppWindow, state: SessionState, reply: Reply) {
    let results = results(ui);
    let selected = results.path(ui.get_selected());
    if results.apply_state(state) {
        // Live refreshes keep the selected file selected wherever it moved.
        // Explicit rebuilds (sort, rename, delete) set the selection themselves
        // and keep the action's status message.
        if !matches!(reply, Reply::Rebuilt { .. }) {
            set_search_status(ui, state, results.size_indexed.get());
            if let Some(path) = selected {
                results.send(Command::Locate {
                    path,
                    focus: Focus::Keep,
                });
            }
            follow_rename(ui, &results);
        }
    }
    let total = i32::try_from(results.total()).unwrap_or(i32::MAX);
    match reply {
        Reply::Rows { offset, rows } => results.fill(state.generation, offset, rows),
        Reply::Located { focus, position } => {
            let position = position.map(|p| i32::try_from(p).unwrap_or(i32::MAX));
            match focus {
                Focus::Scroll => {
                    ui.invoke_select_row(position.unwrap_or(if total > 0 { 0 } else { -1 }));
                }
                Focus::Keep => match position {
                    Some(position) => ui.set_selected(position),
                    None if ui.get_selected() >= total => ui.set_selected(total - 1),
                    None => {}
                },
                Focus::Rename => crate::actions::place_rename(ui, position),
            }
        }
        Reply::Rebuilt { rows } | Reply::Synced { rows } => {
            results.fill(state.generation, 0, rows);
            if ui.get_selected() >= total {
                ui.set_selected(total - 1);
            }
        }
    }
    ui.set_has_error(false);
}

fn config_path() -> std::path::PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map_or_else(
            || {
                std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
                    .join(".config")
            },
            std::path::PathBuf::from,
        )
        .join("toge/config.toml")
}

/// The `index_size` setting, parsed again only after `config.toml` changed.
struct SizeIndexed {
    path: std::path::PathBuf,
    cached: Mutex<Option<(crate::filters::FileStamp, bool)>>,
}
impl SizeIndexed {
    fn new(path: std::path::PathBuf) -> Self {
        Self {
            path,
            cached: Mutex::new(None),
        }
    }

    fn get(&self) -> bool {
        let mut cached = self.cached.lock().unwrap();
        // Taken before reading, so a write in between is picked up next time.
        let stamp = crate::filters::file_stamp(&self.path);
        if let Some((seen, value)) = *cached
            && seen == stamp
        {
            return value;
        }
        let value = toge_core::config::Config::load(&self.path)
            .unwrap_or_else(|_| toge_core::config::Config::default_config())
            .sizes_indexed();
        *cached = Some((stamp, value));
        value
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn selection_spans_more_pages_than_the_display_cache_and_rejects_rebuilds() {
        use toge_core::ipc::session::{
            MAX_SESSION_FRAME_SIZE, SessionClient, SessionRow, read_frame, write_frame,
        };
        for rebuild in [false, true] {
            let (client, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
            let daemon = std::thread::spawn(move || {
                read_frame(&mut server, MAX_SESSION_FRAME_SIZE)
                    .unwrap()
                    .unwrap();
                let mut state = SessionState {
                    generation: 1,
                    total_count: 6000,
                    total_size: 0,
                };
                write_frame(&mut server, &SessionResponse::State(state).encode()).unwrap();
                let mut batches = 0;
                while let Some(bytes) = read_frame(&mut server, MAX_SESSION_FRAME_SIZE).unwrap() {
                    let SessionRequest::Fetch { offset, len } =
                        SessionRequest::decode(&bytes).unwrap()
                    else {
                        panic!("expected fetch");
                    };
                    assert!(len <= toge_core::ipc::session::MAX_SESSION_FETCH);
                    batches += 1;
                    if rebuild && batches == 2 {
                        state.generation += 1;
                    }
                    let rows = (offset..offset + len)
                        .map(|i| SessionRow {
                            path: format!("/fixture/{i}.txt"),
                            is_dir: false,
                            size: 0,
                            modified_unix: 0,
                        })
                        .collect();
                    write_frame(
                        &mut server,
                        &SessionResponse::Rows {
                            state,
                            offset,
                            rows,
                        }
                        .encode(),
                    )
                    .unwrap();
                }
                batches
            });
            let mut session = SessionClient::open(
                client,
                SessionOpen {
                    raw: String::new(),
                    sort: None,
                },
            )
            .unwrap();
            let paths = selection_paths(&mut session, 1, 17, 5000, || true);
            if rebuild {
                assert!(paths.unwrap_err().to_string().contains("Results changed"));
            } else {
                let paths = paths.unwrap();
                assert_eq!(paths.len(), 5000);
                assert_eq!(paths.first().unwrap(), "/fixture/17.txt");
                assert_eq!(paths.last().unwrap(), "/fixture/5016.txt");
                assert!(selection_paths(&mut session, 1, 0, 1, || false).is_err());
            }
            drop(session);
            assert_eq!(daemon.join().unwrap(), if rebuild { 2 } else { 5 });
        }
    }

    #[test]
    fn large_reconciliation_keeps_the_session_usable() {
        use toge_core::ipc::session::{
            MAX_SESSION_FRAME_SIZE, MAX_SESSION_RECONCILE, SessionClient, read_frame, write_frame,
        };
        let (client, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
        let paths: Vec<_> = (0..=(MAX_SESSION_RECONCILE * 2))
            .map(|i| format!("/fixture/{i}.txt"))
            .collect();
        let expected = paths.clone();
        let daemon = std::thread::spawn(move || {
            let bytes = read_frame(&mut server, MAX_SESSION_FRAME_SIZE)
                .unwrap()
                .unwrap();
            assert!(matches!(
                toge_core::ipc::Request::decode(&bytes).unwrap(),
                toge_core::ipc::Request::OpenSession(_)
            ));
            let mut state = SessionState {
                generation: 1,
                total_count: 0,
                total_size: 0,
            };
            write_frame(&mut server, &SessionResponse::State(state).encode()).unwrap();
            let mut received = Vec::new();
            for expected_len in [MAX_SESSION_RECONCILE, MAX_SESSION_RECONCILE, 1] {
                let bytes = read_frame(&mut server, MAX_SESSION_FRAME_SIZE)
                    .unwrap()
                    .unwrap();
                let SessionRequest::Reconcile { paths } = SessionRequest::decode(&bytes).unwrap()
                else {
                    panic!("expected reconciliation");
                };
                assert_eq!(paths.len(), expected_len);
                received.extend(paths);
                state.generation += 1;
                write_frame(&mut server, &SessionResponse::State(state).encode()).unwrap();
            }
            assert_eq!(received, expected);
            let bytes = read_frame(&mut server, MAX_SESSION_FRAME_SIZE)
                .unwrap()
                .unwrap();
            assert_eq!(
                SessionRequest::decode(&bytes).unwrap(),
                SessionRequest::Sync
            );
            write_frame(&mut server, &SessionResponse::State(state).encode()).unwrap();
        });
        let mut session = SessionClient::open(
            client,
            SessionOpen {
                raw: String::new(),
                sort: None,
            },
        )
        .unwrap();
        reconcile(&mut session, &paths).unwrap();
        session.request(&SessionRequest::Sync).unwrap();
        assert_eq!(session.state().generation, 4);
        daemon.join().unwrap();
    }

    #[test]
    fn sync_reports_only_states_the_ui_has_not_adopted() {
        use toge_core::ipc::session::{
            MAX_SESSION_FRAME_SIZE, SessionClient, read_frame, write_frame,
        };
        let state = |generation| SessionState {
            generation,
            total_count: 0,
            total_size: 0,
        };
        let page = move |generation| SessionResponse::Rows {
            state: state(generation),
            offset: 0,
            rows: vec![],
        };
        let (client, mut server) = std::os::unix::net::UnixStream::pair().unwrap();
        let daemon = std::thread::spawn(move || {
            for response in [
                SessionResponse::State(state(1)), // open
                SessionResponse::State(state(1)), // sync: unchanged
                SessionResponse::State(state(2)), // sync: rebuilt
                page(2),
                page(3),                          // fetch for an action: rebuilt
                SessionResponse::State(state(3)), // sync: unchanged since the action
                page(3),
            ] {
                read_frame(&mut server, MAX_SESSION_FRAME_SIZE)
                    .unwrap()
                    .unwrap();
                write_frame(&mut server, &response.encode()).unwrap();
            }
        });
        let mut session = SessionClient::open(
            client,
            SessionOpen {
                raw: String::new(),
                sort: None,
            },
        )
        .unwrap();
        let shown = session.state();
        assert!(sync(&mut session, shown).unwrap().is_none());
        assert!(sync(&mut session, shown).unwrap().is_some());
        let shown = session.state();
        // An action's fetch rebuilds the session behind the UI's back.
        first_page(&mut session).unwrap();
        assert_ne!(session.state(), shown);
        assert!(sync(&mut session, shown).unwrap().is_some());
        daemon.join().unwrap();
    }

    #[test]
    fn size_setting_follows_config_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let default = toge_core::config::Config::default_config();
        let setting = SizeIndexed::new(path.clone());
        assert_eq!(setting.get(), default.index_size);
        for index_size in [!default.index_size, default.index_size] {
            let config = toge_core::config::Config {
                index_size,
                ..default.clone()
            };
            config.save(&path).unwrap();
            assert_eq!(setting.get(), index_size);
            assert_eq!(setting.get(), index_size);
        }
        std::fs::remove_file(&path).unwrap();
        assert_eq!(setting.get(), default.index_size);
    }

    #[test]
    fn typing_is_debounced_briefly_and_submitting_is_not() {
        let m = Mailbox::default();
        let before = Instant::now();
        m.submit("typed".into(), None, false);
        m.next().unwrap();
        assert!(before.elapsed() >= TYPING_DEBOUNCE);
        let before = Instant::now();
        m.submit("submitted".into(), None, true);
        assert!(m.next().unwrap().due <= Instant::now());
        assert!(before.elapsed() < TYPING_DEBOUNCE);
    }

    #[test]
    fn latest_edit_invalidates_active_query_before_debounce() {
        let m = Mailbox::default();
        m.submit("old".into(), None, true);
        let old = m.next().unwrap();
        m.submit("new".into(), None, false);
        assert!(!m.current(old.id));
        m.submit("newest".into(), None, true);
        assert_eq!(m.next().unwrap().text, "newest");
        m.close();
        assert!(m.next().is_none());
    }

    #[test]
    fn fast_scroll_backlog_keeps_only_the_latest_distinct_fetches_in_order() {
        let locate = Command::Locate {
            path: "/a".into(),
            focus: Focus::Keep,
        };
        let backlog = vec![
            Command::Fetch(0),
            Command::Fetch(1),
            locate.clone(),
            Command::Fetch(2),
            Command::Fetch(3),
            Command::Fetch(4),
            Command::Fetch(5),
            Command::Fetch(4),
        ];
        assert_eq!(
            coalesce(backlog),
            [
                locate,
                Command::Fetch(2),
                Command::Fetch(3),
                Command::Fetch(4),
                Command::Fetch(5),
            ]
        );
    }

    #[test]
    fn table_columns_map_to_daemon_sort_keys() {
        assert_eq!(sort_key(Some((0, true))), Some((SortKey::Name, true)));
        assert_eq!(sort_key(Some((1, false))), Some((SortKey::Path, false)));
        assert_eq!(sort_key(Some((2, true))), Some((SortKey::Size, true)));
        assert_eq!(sort_key(Some((3, false))), Some((SortKey::Modified, false)));
        assert_eq!(sort_key(Some((4, true))), None);
        assert_eq!(sort_key(None), None);
        let m = Mailbox::default();
        assert_eq!(m.sort(), None);
        m.set_sort(Some((2, false)));
        assert_eq!(m.sort(), Some((2, false)));
    }

    #[test]
    fn a_query_can_replace_the_table_order_until_a_header_is_clicked() {
        let m = Mailbox::default();
        m.set_sort(Some((2, false)));
        let table = Some((SortKey::Size, false));
        assert_eq!(m.order(), table);
        let opened = Some((SortKey::RunCount, false));
        m.submit(String::new(), opened, true);
        assert_eq!((m.order(), m.sort()), (opened, Some((2, false))));
        m.submit("typed".into(), None, true);
        assert_eq!(m.order(), table);
        m.submit(String::new(), opened, true);
        m.set_sort(Some((0, true)));
        assert_eq!(m.order(), Some((SortKey::Name, true)));
    }

    #[test]
    fn cancelling_drops_the_running_and_the_waiting_query() {
        let m = Mailbox::default();
        m.submit("running".into(), None, true);
        let running = m.next().unwrap();
        m.submit("waiting".into(), None, false);
        m.cancel();
        assert!(!m.current(running.id));
        assert!(m.state.lock().unwrap().pending.is_none());
        // The next search works as before.
        m.submit("next".into(), None, true);
        let next = m.next().unwrap();
        assert!(m.current(next.id) && next.text == "next");
    }

    #[test]
    fn poll_snapshots_detect_options_disconnect_and_watcher_count_changes() {
        use toge_core::ipc::{DaemonStatus, StatusResponse, WatcherBackend};

        let healthy = StatusResponse {
            indexed_count: 100,
            status: DaemonStatus::Ready,
            status_message: String::new(),
            watcher_healthy: true,
            watched_dir_count: 40,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 0,
            watcher_backend: WatcherBackend::Inotify,
            watch_limit: Some(524_288),
        };
        let (main1, opt1) = build_poll_snapshots(Some(&healthy));
        assert_eq!(main1.1, crate::IndexHealth::Ready);
        assert!(opt1.as_ref().unwrap().active);

        // Watched count changes without altering main summary/banner -> Options view still changes.
        let mut more_watches = healthy.clone();
        more_watches.watched_dir_count = 85;
        let (main2, opt2) = build_poll_snapshots(Some(&more_watches));
        assert_eq!(main1, main2);
        assert_ne!(opt1, opt2);

        // Daemon disconnects -> Options view becomes None (resetting Active pill) and health is Unavailable.
        let (main_off, opt_off) = build_poll_snapshots(None);
        assert_eq!(main_off.1, crate::IndexHealth::Unavailable);
        assert!(opt_off.is_none());

        // Daemon recovers -> Options view returns to Active.
        let (main_back, opt_back) = build_poll_snapshots(Some(&healthy));
        assert_eq!(main_back.1, crate::IndexHealth::Ready);
        assert!(opt_back.as_ref().unwrap().active);
    }

    #[test]
    fn superseded_wait_invalidates_poll_cache_so_next_ready_poll_publishes() {
        use toge_core::ipc::{DaemonStatus, StatusResponse, WatcherBackend};

        let ready = StatusResponse {
            indexed_count: 100,
            status: DaemonStatus::Ready,
            status_message: String::new(),
            watcher_healthy: true,
            watched_dir_count: 40,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 0,
            watcher_backend: WatcherBackend::Inotify,
            watch_limit: Some(524_288),
        };
        let (ready_main, _) = build_poll_snapshots(Some(&ready));
        let mailbox = Mailbox::default();

        // Poller already cached Ready.
        let shown = Some(ready_main.clone());
        assert!(!poll_main_should_publish(
            &mailbox,
            shown.as_ref(),
            &ready_main
        ));

        // Query A enters wait_until_ready during a brief restart and publishes Working,
        // then Query B supersedes it and opens directly after recovery.
        mailbox.mark_status_dirty();
        mailbox.submit("new".into(), None, false);

        // Even with the exact same Ready snapshot, the next poll must publish to restore Ready.
        assert!(poll_main_should_publish(
            &mailbox,
            shown.as_ref(),
            &ready_main
        ));
        // Once consumed, subsequent unchanged polls are skipped again.
        assert!(!poll_main_should_publish(
            &mailbox,
            shown.as_ref(),
            &ready_main
        ));
    }

    #[test]
    fn watcher_degraded_ignores_startup_and_flags_failed_or_unhealthy_ready() {
        let mut status = toge_core::ipc::StatusResponse {
            indexed_count: 0,
            status: toge_core::ipc::DaemonStatus::Starting,
            status_message: String::new(),
            watcher_healthy: false,
            watched_dir_count: 0,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 0,
            watcher_backend: toge_core::ipc::WatcherBackend::None,
            watch_limit: None,
        };
        for starting in [
            toge_core::ipc::DaemonStatus::Starting,
            toge_core::ipc::DaemonStatus::LoadingConfig,
            toge_core::ipc::DaemonStatus::LoadingIndex,
            toge_core::ipc::DaemonStatus::Indexing,
            toge_core::ipc::DaemonStatus::StartingWatcher,
        ] {
            status.status = starting;
            assert!(!watcher_degraded(&status));
        }
        status.status = toge_core::ipc::DaemonStatus::Ready;
        assert!(watcher_degraded(&status));
        status.watcher_healthy = true;
        assert!(!watcher_degraded(&status));
        status.watcher_healthy = false;
        status.status = toge_core::ipc::DaemonStatus::Indexing;
        status.watch_failure_count = 1;
        assert!(watcher_degraded(&status));
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    #[test]
    fn editing_or_closing_shuts_down_active_socket_without_waiting_for_a_batch() {
        let mailbox = Mailbox::default();
        mailbox.submit("old".into(), None, true);
        let old = mailbox.next().unwrap();
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        mailbox.register(old.id, &socket).unwrap();
        mailbox.submit("new".into(), None, true);
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
        assert!(mailbox.register(old.id, &socket).is_err());
        let new = mailbox.next().unwrap();
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        mailbox.register(new.id, &socket).unwrap();
        // A stale worker finishing must not remove the current socket.
        mailbox.finish(old.id);
        mailbox.close();
        assert_eq!(peer.read(&mut [0; 1]).unwrap(), 0);
        assert!(mailbox.register(new.id, &socket).is_err());
    }
}
