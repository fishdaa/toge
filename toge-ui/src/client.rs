// Client for the toged IPC wire protocol.
use std::env;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};
use toge_core::ipc::session::{
    SessionClient, SessionOpen, SessionRequest, SessionResponse, SessionRow,
};
use toge_core::ipc::{
    MAX_IPC_MESSAGE_SIZE, MAX_RECORDED_RUNS, QueryRequest, Request, Response, ResultRow,
    StatusResponse,
};

pub fn socket_path() -> PathBuf {
    env::var_os("TOGE_SOCKET").map_or_else(|| default_state_dir().join("toged.sock"), PathBuf::from)
}

/// Where the daemon keeps its socket and index unless told otherwise.
pub fn default_state_dir() -> PathBuf {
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

fn resolve_daemon_binary(
    current_exe: Option<&Path>,
    path_var: Option<&OsStr>,
) -> io::Result<PathBuf> {
    if let Some(bin_dir) = current_exe.and_then(Path::parent) {
        let sibling = bin_dir.join("toged");
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    if let Some(paths) = path_var {
        for dir in env::split_paths(paths) {
            let candidate = dir.join("toged");
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "Could not locate the toged binary.",
    ))
}

fn is_trusted_regular_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_file() && (meta.permissions().mode() & 0o111 != 0)
}

fn resolve_sibling_daemon_binary(current_exe: Option<&Path>) -> io::Result<PathBuf> {
    let bin_dir = current_exe.and_then(Path::parent).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Could not determine the installation directory for toge-ui.",
        )
    })?;
    let sibling = bin_dir.join("toged");
    if is_trusted_regular_executable(&sibling) {
        return Ok(sibling);
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Refusing to grant capabilities without a bundled sibling toged executable next to toge-ui.",
    ))
}

/// Resolve the bundled sibling `toged` executable next to `toge-ui` for
/// privileged capability grants. Never falls back to `PATH` or symlinks.
pub fn sibling_daemon_binary() -> io::Result<PathBuf> {
    let current = env::current_exe().ok();
    resolve_sibling_daemon_binary(current.as_deref())
}

/// Resolve the `toged` executable using the same lookup order as [`daemon_command`]:
/// sibling binary next to `toge-ui` first, then `PATH`.
pub fn daemon_binary() -> io::Result<PathBuf> {
    let current = env::current_exe().ok();
    let path_var = env::var_os("PATH");
    resolve_daemon_binary(current.as_deref(), path_var.as_deref())
}

fn daemon_command(sock: &Path) -> Command {
    let program = daemon_binary().unwrap_or_else(|_| PathBuf::from("toged"));
    let mut cmd = Command::new(program);
    cmd.arg("--socket").arg(sock);
    cmd
}

/// Ask a running daemon to exit cleanly. Succeeds if no daemon is listening.
pub fn quit(sock: &Path) -> io::Result<()> {
    let mut stream = match Connection::within(sock, STATUS_TIMEOUT) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    send_request(&mut stream, &Request::Quit)?;
    match read_response(&mut stream)? {
        Response::Ok => Ok(()),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected response type",
        )),
    }
}

fn wait_until_stopped(sock: &Path, timeout: Duration) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        match status(sock) {
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) =>
            {
                return Ok(());
            }
            Ok(_) | Err(_) if Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(50));
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Existing background service did not stop in time.",
                ));
            }
            Err(error) => return Err(error),
        }
    }
}

/// Stop the running daemon (if any) and start a fresh one so newly granted
/// file capabilities take effect.
pub fn restart_daemon(sock: &Path) -> io::Result<()> {
    quit(sock)?;
    wait_until_stopped(sock, Duration::from_secs(5))?;
    ensure_daemon_running(sock)
}

pub fn ensure_daemon_running(sock: &Path) -> io::Result<()> {
    match status(sock) {
        // A connected daemon may be busy with another query holding its index lock.
        // A status timeout is not evidence that it needs to be launched again.
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => return Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(e) => return Err(e),
    }
    let mut child = daemon_command(sock)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    thread::spawn(move || {
        let _ = child.wait();
    });
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
        match status(sock) {
            Ok(_) => return Ok(()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
                ) => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "daemon did not start",
    ))
}

const STATUS_TIMEOUT: Duration = Duration::from_secs(2);
const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
const REINDEX_TIMEOUT: Duration = Duration::from_mins(5);

/// A connection for one request. Connecting, writing and reading share one deadline,
/// so a daemon that is stuck or slow cannot hold the caller up for longer, however it
/// spreads its answer. Every operation fails with `TimedOut` from then on.
struct Connection {
    /// Never blocks.
    stream: UnixStream,
    deadline: Instant,
}

/// How often to try again while the daemon's queue of new connections is full.
const CONNECT_RETRY: Duration = Duration::from_millis(5);

impl Connection {
    /// Connect to `sock`. `register` sees the socket before every attempt, and ends
    /// them with an error.
    fn open(
        sock: &Path,
        deadline: Instant,
        mut register: impl FnMut(&UnixStream) -> io::Result<()>,
    ) -> io::Result<Self> {
        let (address, length) = socket_address(sock)?;
        let kind = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
        // SAFETY: takes no pointers.
        let fd = unsafe { libc::socket(libc::AF_UNIX, kind, 0) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor was just opened, and nothing else owns it.
        let stream = UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let connection = Self { stream, deadline };
        loop {
            connection.time_left()?;
            register(&connection.stream)?;
            // SAFETY: `address` is a valid address of `length` bytes that outlives the call.
            let connected = unsafe { libc::connect(fd, (&raw const address).cast(), length) };
            if connected == 0 {
                return Ok(connection);
            }
            let error = io::Error::last_os_error();
            match error.kind() {
                io::ErrorKind::Interrupted => {}
                // The queue is full. Unlike for other sockets, no connection is under
                // way then, so there is nothing that `poll` could wait for.
                io::ErrorKind::WouldBlock => {
                    thread::sleep(CONNECT_RETRY.min(connection.time_left()?));
                }
                _ => return Err(error),
            }
        }
    }

    fn within(sock: &Path, timeout: Duration) -> io::Result<Self> {
        Self::open(sock, Instant::now() + timeout, |_| Ok(()))
    }

    fn time_left(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        Ok(left)
    }

    /// Wait until the socket is ready for `events`, or has failed.
    fn wait(&self, events: libc::c_short) -> io::Result<()> {
        loop {
            // Rounded up, as waiting for 0 ms would spin.
            let left = self.time_left()?.as_millis() + 1;
            let mut socket = libc::pollfd {
                fd: self.stream.as_raw_fd(),
                events,
                revents: 0,
            };
            let timeout = libc::c_int::try_from(left).unwrap_or(libc::c_int::MAX);
            // SAFETY: `socket` is one valid entry that outlives the call.
            match unsafe { libc::poll(&raw mut socket, 1, timeout) } {
                0 => {}
                1.. => return Ok(()),
                _ => {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted {
                        return Err(error);
                    }
                }
            }
        }
    }

    /// Repeat `work` until it no longer has to wait for `events`.
    fn when_ready<T>(
        &self,
        events: libc::c_short,
        mut work: impl FnMut(&UnixStream) -> io::Result<T>,
    ) -> io::Result<T> {
        loop {
            // Also when there is always something to do.
            self.time_left()?;
            match work(&self.stream) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => self.wait(events)?,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                result => return result,
            }
        }
    }
}

impl Read for Connection {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLIN, |mut stream| stream.read(buf))
    }
}

impl Write for Connection {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.when_ready(libc::POLLOUT, |mut stream| stream.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// `sock` as the kernel takes it, and the size of that.
fn socket_address(sock: &Path) -> io::Result<(libc::sockaddr_un, libc::socklen_t)> {
    let path = sock.as_os_str().as_bytes();
    let mut address = libc::sockaddr_un {
        sun_family: libc::sa_family_t::try_from(libc::AF_UNIX).expect("a small constant"),
        sun_path: [0; 108],
    };
    // The path ends with a zero byte.
    if path.len() >= address.sun_path.len() || path.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "The path of the daemon's socket is too long",
        ));
    }
    for (target, byte) in address.sun_path.iter_mut().zip(path) {
        *target = libc::c_char::from_ne_bytes([*byte]);
    }
    let length = libc::socklen_t::try_from(size_of::<libc::sockaddr_un>());
    Ok((address, length.expect("a small constant")))
}

/// A connection for a result session, which stays open. The daemon has `timeout` to
/// accept it, and then for every answer.
fn connect_session(sock: &Path, timeout: Duration) -> io::Result<UnixStream> {
    let stream = Connection::within(sock, timeout)?.stream;
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    Ok(stream)
}

fn send_request(stream: &mut impl Write, req: &Request) -> io::Result<()> {
    let bytes = req.encode();
    stream.write_all(&(bytes.len() as u64).to_le_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}

fn read_response(stream: &mut impl Read) -> io::Result<Response> {
    read_response_frame(stream).map_err(response_error)
}

fn response_error(error: io::Error) -> io::Error {
    if matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    ) {
        io::Error::new(
            io::ErrorKind::TimedOut,
            "Daemon response timed out. Retry shortly.",
        )
    } else {
        error
    }
}

fn read_response_frame(stream: &mut impl Read) -> io::Result<Response> {
    let mut len_buf = [0u8; 8];
    stream.read_exact(&mut len_buf)?;
    let len = usize::try_from(u64::from_le_bytes(len_buf)).unwrap_or(usize::MAX);
    if len > MAX_IPC_MESSAGE_SIZE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "response too large",
        ));
    }
    let mut buf = vec![0u8; len];
    stream.read_exact(&mut buf)?;
    Response::decode(&buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn status(sock: &Path) -> io::Result<StatusResponse> {
    status_with_pid(sock).map(|(status, _)| status)
}

/// The daemon's status and, if the kernel tells, its process ID.
pub fn status_with_pid(sock: &Path) -> io::Result<(StatusResponse, Option<u32>)> {
    let mut stream = Connection::within(sock, STATUS_TIMEOUT)?;
    let pid = toge_core::sys::peer_pid(&stream.stream);
    send_request(&mut stream, &Request::Status)?;
    match read_response(&mut stream)? {
        Response::Status(s) => Ok((s, pid)),
        Response::Error(e) => Err(io::Error::other(e)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected response type",
        )),
    }
}

/// Ask the running daemon to rebuild its index from disk.
pub fn reindex(sock: &Path) -> io::Result<()> {
    request_ok(sock, REINDEX_TIMEOUT, &Request::Reindex)
}

/// Decides which opened files are still to be counted. Opening can take as long as
/// the user looks at the app chooser, and by then counting may have been turned
/// off or the counts cleared.
pub struct RunRecorder {
    /// Bumped when what was begun before is no longer to be counted.
    generation: AtomicU64,
    /// Held while the daemon is told, so that an older open cannot arrive after
    /// the request to clear the counts.
    sending: Mutex<()>,
}

pub static RUN_RECORDER: RunRecorder = RunRecorder::new();

impl RunRecorder {
    const fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            sending: Mutex::new(()),
        }
    }

    /// Note that something is being opened. The result is for
    /// [`RunRecorder::record`], once it is open.
    pub fn begin(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Do not count what is being opened now: counting was turned off. Does not wait
    /// for the daemon, so the window can call this.
    pub fn forget_begun(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Count one opening of each of `paths`, unless counting was turned off or the
    /// counts were cleared since `begun`.
    pub fn record(&self, begun: u64, sock: &Path, paths: &[PathBuf]) -> io::Result<()> {
        let _sending = self.lock();
        if self.generation.load(Ordering::Acquire) != begun {
            return Ok(());
        }
        record_run(sock, paths)
    }

    /// Forget which files were opened, including those being opened now.
    pub fn clear(&self, sock: &Path) -> io::Result<()> {
        self.generation.fetch_add(1, Ordering::AcqRel);
        let _sending = self.lock();
        clear_run_history(sock)
    }

    fn lock(&self) -> MutexGuard<'_, ()> {
        self.sending.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Count one opening of each of `paths`.
fn record_run(sock: &Path, paths: &[PathBuf]) -> io::Result<()> {
    for paths in paths.chunks(MAX_RECORDED_RUNS) {
        let paths = paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        run_history_request(sock, &Request::RecordRun { paths })?;
    }
    Ok(())
}

/// Forget which files were opened.
fn clear_run_history(sock: &Path) -> io::Result<()> {
    run_history_request(sock, &Request::ClearRunHistory)
}

fn run_history_request(sock: &Path, request: &Request) -> io::Result<()> {
    request_ok(sock, STATUS_TIMEOUT, request).map_err(|error| {
        if unknown_request(&error) {
            // A daemon from before run history, still running after an update.
            io::Error::other("The running toged is too old for run history. Restart it.")
        } else {
            error
        }
    })
}

/// Whether the daemon answered that it does not know the request.
fn unknown_request(error: &io::Error) -> bool {
    error.to_string() == "unknown request type"
}

fn request_ok(sock: &Path, timeout: Duration, request: &Request) -> io::Result<()> {
    let mut stream = Connection::within(sock, timeout)?;
    send_request(&mut stream, request)?;
    match read_response(&mut stream)? {
        Response::Ok => Ok(()),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected response type",
        )),
    }
}

/// Run one query, giving up at `deadline`, whatever the daemon does until then.
/// `register` sees the socket before every attempt to connect, so that a newer query
/// can shut it down, and its error ends the query.
pub fn query(
    sock: &Path,
    query: QueryRequest,
    deadline: Instant,
    register: impl FnMut(&UnixStream) -> io::Result<()>,
) -> io::Result<Vec<ResultRow>> {
    let mut stream = Connection::open(sock, deadline, register)?;
    send_request(&mut stream, &Request::Query(query))?;
    match read_response(&mut stream)? {
        Response::Results(results) => Ok(results.rows),
        Response::Error(error) => Err(io::Error::other(error)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unexpected response type",
        )),
    }
}

/// Whether opening a session failed because the daemon is not running or is
/// not serving its index yet, as opposed to rejecting the query.
pub fn daemon_unavailable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    ) || error.to_string() == "daemon not ready"
}

/// Open a result session with its first `rows` rows. `register` sees the socket
/// before the (possibly slow) initial query runs, so a superseding edit can shut
/// it down.
pub fn open_session(
    sock: &Path,
    open: &SessionOpen,
    rows: usize,
    register: impl Fn(&UnixStream) -> io::Result<()>,
    mut preview: impl FnMut(Vec<SessionRow>) -> io::Result<()>,
) -> io::Result<(SessionClient<UnixStream>, Vec<SessionRow>)> {
    let connection = connect_session(sock, QUERY_TIMEOUT)?;
    register(&connection)?;
    let opened = SessionClient::open_with_page(connection, open.clone(), rows, &mut preview);
    match opened {
        // A daemon from before inline first pages, still running after an update.
        Err(error) if unknown_request(&error) => {}
        opened => return opened.map_err(response_error),
    }
    let connection = connect_session(sock, QUERY_TIMEOUT)?;
    register(&connection)?;
    let mut session = SessionClient::open_with_preview(connection, open.clone(), preview).map_err(
        |error| {
            if unknown_request(&error) {
                io::Error::other(
                    "Daemon does not support progressive result sessions. Restart or rebuild toged.",
                )
            } else {
                response_error(error)
            }
        },
    )?;
    let page = fetch_page(&mut session, rows)?;
    Ok((session, page))
}

/// The first `len` rows of the current result order.
pub fn fetch_page<S: Read + Write>(
    session: &mut SessionClient<S>,
    len: usize,
) -> io::Result<Vec<SessionRow>> {
    match session.request(&SessionRequest::Fetch { offset: 0, len })? {
        SessionResponse::Rows { rows, .. } => Ok(rows),
        _ => Err(io::Error::other("unexpected first page response")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::sync::mpsc;
    use toge_core::ipc::session::{SessionState, read_frame, write_frame};

    #[test]
    fn rejects_oversized_and_truncated_frames() {
        for size in [MAX_IPC_MESSAGE_SIZE as u64 + 1, 4] {
            let (mut reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(&size.to_le_bytes()).unwrap();
            drop(writer);
            let e = read_response(&mut reader).unwrap_err();
            assert_eq!(
                e.kind(),
                if size > MAX_IPC_MESSAGE_SIZE as u64 {
                    io::ErrorKind::InvalidData
                } else {
                    io::ErrorKind::UnexpectedEof
                }
            );
        }
    }

    #[test]
    fn rejects_invalid_payload_and_times_out_on_stalled_peer() {
        let (mut reader, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(&1u64.to_le_bytes()).unwrap();
        writer.write_all(&[255]).unwrap();
        assert_eq!(
            read_response(&mut reader).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        reader
            .set_read_timeout(Some(Duration::from_millis(30)))
            .unwrap();
        let error = read_response(&mut reader).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(error.to_string().contains("Daemon response timed out"));
    }

    /// A daemon whose queue of new connections is full, and the connections in it.
    fn stuck_daemon(path: &Path) -> (UnixListener, Vec<UnixStream>) {
        let listener = UnixListener::bind(path).unwrap();
        // SAFETY: takes no pointers. Makes the queue as short as possible.
        assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 0) }, 0);
        let mut waiting = Vec::new();
        while let Ok(connection) = Connection::within(path, Duration::from_millis(50)) {
            waiting.push(connection.stream);
            assert!(waiting.len() < 10, "the queue does not fill up");
        }
        (listener, waiting)
    }

    fn query_of(raw: String) -> QueryRequest {
        QueryRequest {
            id: 1,
            raw,
            max_results: 1,
            offset: 0,
            format: toge_core::ipc::OutputFormat::Default,
            highlight: false,
        }
    }

    /// How long a query with a deadline in 200 ms takes to time out.
    fn time_out(path: &Path, raw: String) -> Duration {
        const LIMIT: Duration = Duration::from_millis(200);
        let begun = Instant::now();
        let error = query(path, query_of(raw), begun + LIMIT, |_| Ok(())).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut, "{error}");
        let took = begun.elapsed();
        assert!(took >= LIMIT, "{took:?}");
        took
    }

    /// Generous for a busy machine, but far below what the operations take in all.
    const SOON: Duration = Duration::from_secs(2);

    #[test]
    fn a_full_accept_queue_does_not_outlast_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let (listener, waiting) = stuck_daemon(&path);
        assert!(time_out(&path, "report".into()) < SOON);
        // It is connected to once there is room.
        let late = thread::spawn({
            let path = path.clone();
            move || Connection::within(&path, Duration::from_secs(10)).map(|_| ())
        });
        thread::sleep(Duration::from_millis(50));
        for _ in &waiting {
            listener.accept().unwrap();
        }
        late.join().unwrap().unwrap();
    }

    #[test]
    fn waiting_for_a_full_accept_queue_can_be_called_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let _stuck = stuck_daemon(&path);
        let mut attempts = 0;
        let deadline = Instant::now() + Duration::from_mins(1);
        let error = query(&path, query_of("report".into()), deadline, |_| {
            attempts += 1;
            if attempts < 3 {
                return Ok(());
            }
            Err(io::ErrorKind::ConnectionAborted.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn slow_fragments_do_not_renew_the_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_frame(&mut stream, MAX_IPC_MESSAGE_SIZE).unwrap();
            stream.write_all(&1_000_000u64.to_le_bytes()).unwrap();
            // Until the client has left. The whole answer would take hours.
            while stream.write_all(&[0]).is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
        });
        assert!(time_out(&path, "report".into()) < SOON);
        server.join().unwrap();
    }

    #[test]
    fn a_daemon_that_does_not_read_cannot_hold_up_a_request() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let _listener = UnixListener::bind(&path).unwrap();
        // More than the socket buffers.
        assert!(time_out(&path, "x".repeat(8 * 1024 * 1024)) < SOON);
    }

    #[test]
    fn sockets_that_cannot_exist_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let kind = |path: &Path| status(path).unwrap_err().kind();
        assert_eq!(kind(&dir.path().join("none")), io::ErrorKind::NotFound);
        let long = dir.path().join("x".repeat(200));
        assert_eq!(kind(&long), io::ErrorKind::InvalidInput);
        let stale = dir.path().join("stale");
        drop(UnixListener::bind(&stale).unwrap());
        assert_eq!(kind(&stale), io::ErrorKind::ConnectionRefused);
    }

    #[test]
    fn runs_are_recorded_in_bounded_requests_and_old_daemons_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let mut received = Vec::new();
            for (number, stream) in listener.incoming().take(3).enumerate() {
                let mut stream = stream.unwrap();
                let bytes = read_frame(&mut stream, MAX_IPC_MESSAGE_SIZE)
                    .unwrap()
                    .unwrap();
                received.push(Request::decode(&bytes).unwrap());
                let response = if number < 2 {
                    Response::Ok
                } else {
                    Response::Error("unknown request type".into())
                };
                write_frame(&mut stream, &response.encode()).unwrap();
            }
            received
        });
        let paths = vec![PathBuf::from("/tmp/a"); MAX_RECORDED_RUNS + 1];
        record_run(&path, &paths).unwrap();
        let error = clear_run_history(&path).unwrap_err();
        assert!(error.to_string().contains("too old"), "{error}");
        let counts: Vec<_> = server
            .join()
            .unwrap()
            .iter()
            .map(|request| match request {
                Request::RecordRun { paths } => paths.len(),
                _ => 0,
            })
            .collect();
        assert_eq!(counts, [MAX_RECORDED_RUNS, 1, 0]);
    }

    #[test]
    fn a_slow_open_is_not_counted_after_opting_out_or_clearing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let answer = |stream: &mut UnixStream| {
            let bytes = read_frame(stream, MAX_IPC_MESSAGE_SIZE).unwrap().unwrap();
            write_frame(stream, &Response::Ok.encode()).unwrap();
            Request::decode(&bytes).unwrap()
        };
        let recorder = &RunRecorder::new();
        let sock = path.as_path();
        let opened = [PathBuf::from("/tmp/a")];
        // An open that takes until told to finish.
        let slow_open = |finish: mpsc::Receiver<()>| {
            let begun = recorder.begin();
            let opened = &opened;
            move || {
                finish.recv().unwrap();
                recorder.record(begun, sock, opened).unwrap();
            }
        };
        thread::scope(|scope| {
            // Turned off, and on again, while opening.
            let (finish, finished) = mpsc::channel();
            let open = scope.spawn(slow_open(finished));
            recorder.forget_begun();
            finish.send(()).unwrap();
            open.join().unwrap();

            // Cleared while opening: only the request to clear arrives.
            let (finish, finished) = mpsc::channel();
            let open = scope.spawn(slow_open(finished));
            let clear = scope.spawn(|| recorder.clear(sock).unwrap());
            let request = answer(&mut listener.accept().unwrap().0);
            assert!(matches!(request, Request::ClearRunHistory), "{request:?}");
            finish.send(()).unwrap();
            clear.join().unwrap();
            open.join().unwrap();

            // Cleared while an open is being counted: the clearing comes second.
            let (finish, finished) = mpsc::channel();
            let open = scope.spawn(slow_open(finished));
            finish.send(()).unwrap();
            let (mut recording, _) = listener.accept().unwrap();
            let begun = recorder.begin();
            let clear = scope.spawn(|| recorder.clear(sock).unwrap());
            while recorder.begin() == begun {
                thread::yield_now();
            }
            listener.set_nonblocking(true).unwrap();
            thread::sleep(Duration::from_millis(50));
            let early = listener.accept().map(drop).unwrap_err();
            assert_eq!(early.kind(), io::ErrorKind::WouldBlock);
            listener.set_nonblocking(false).unwrap();
            let request = answer(&mut recording);
            assert!(matches!(request, Request::RecordRun { .. }), "{request:?}");
            let request = answer(&mut listener.accept().unwrap().0);
            assert!(matches!(request, Request::ClearRunHistory), "{request:?}");
            open.join().unwrap();
            clear.join().unwrap();
        });
        // Nothing else was sent.
        listener.set_nonblocking(true).unwrap();
        assert!(listener.accept().is_err());
    }

    #[test]
    fn busy_daemon_status_does_not_trigger_a_new_launch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0; 9];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(request[8], 2); // Status request
            let _ = done_rx.recv();
            drop(stream);
        });
        assert!(ensure_daemon_running(&path).is_ok());
        let _ = done_tx.send(());
        server.join().unwrap();
    }

    #[test]
    fn session_open_sends_query_and_sort_and_falls_back_for_older_daemons() {
        let open = SessionOpen {
            raw: ".mkv".into(),
            sort: Some((toge_core::sort::SortKey::Size, false)),
        };
        let state = SessionState {
            generation: 1,
            total_count: 1113,
            total_size: 0,
        };
        let page = SessionResponse::Rows {
            state,
            offset: 0,
            rows: vec![SessionRow {
                path: "/a.mkv".into(),
                is_dir: false,
                size: 1,
                modified_unix: 0,
            }],
        };
        let paged = Request::OpenSessionPage {
            open: open.clone(),
            rows: 256,
        };
        let unknown = || SessionResponse::Error("unknown request type".into());
        // Newest request supported, only previews supported, no sessions at all.
        for supported in [2, 1, 0] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("daemon.sock");
            let listener = UnixListener::bind(&path).unwrap();
            let (open, paged, page) = (open.clone(), paged.clone(), page.clone());
            let preview_request = Request::OpenSessionPreview(open.clone());
            let server = thread::spawn(move || {
                let accept = |expected: &Request, response: &SessionResponse| {
                    let (mut stream, _) = listener.accept().unwrap();
                    let bytes = read_frame(&mut stream, 1 << 20).unwrap().unwrap();
                    assert_eq!(&Request::decode(&bytes).unwrap(), expected);
                    write_frame(&mut stream, &response.encode()).unwrap();
                    stream
                };
                let answer = |stream: &mut UnixStream, expected, response: &SessionResponse| {
                    let bytes = read_frame(stream, 1 << 20).unwrap().unwrap();
                    assert_eq!(SessionRequest::decode(&bytes).unwrap(), expected);
                    write_frame(stream, &response.encode()).unwrap();
                };
                let fetch = SessionRequest::Fetch {
                    offset: 0,
                    len: 256,
                };
                let mut stream = match supported {
                    2 => accept(&paged, &page),
                    1 => {
                        accept(&paged, &unknown());
                        let mut stream = accept(&preview_request, &SessionResponse::State(state));
                        answer(&mut stream, fetch, &page);
                        stream
                    }
                    _ => {
                        accept(&paged, &unknown());
                        accept(&preview_request, &unknown());
                        return;
                    }
                };
                answer(
                    &mut stream,
                    SessionRequest::Sync,
                    &SessionResponse::State(state),
                );
            });
            let registered = std::cell::Cell::new(0);
            let result = open_session(
                &path,
                &open,
                256,
                |_| {
                    registered.set(registered.get() + 1);
                    Ok(())
                },
                |_| Ok(()),
            );
            // Every connection can be cancelled by a superseding edit.
            assert_eq!(registered.get(), if supported == 2 { 1 } else { 2 });
            if supported > 0 {
                let (mut session, rows) = result.unwrap();
                assert_eq!(session.state().total_count, 1113);
                assert_eq!(rows[0].path, "/a.mkv");
                session.request(&SessionRequest::Sync).unwrap();
                // The fake daemon closes after the request: EOF is an error.
                assert!(session.request(&SessionRequest::Sync).is_err());
            } else {
                let error = result.err().unwrap();
                assert!(error.to_string().contains("Restart or rebuild"));
            }
            server.join().unwrap();
        }
    }

    #[test]
    fn only_a_missing_or_starting_daemon_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let open = SessionOpen {
            raw: String::new(),
            sort: None,
        };
        let attempt = || {
            open_session(&path, &open, 256, |_| Ok(()), |_| Ok(()))
                .err()
                .unwrap()
        };
        assert!(daemon_unavailable(&attempt()));
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            for error in ["daemon not ready", "invalid regex"] {
                let (mut stream, _) = listener.accept().unwrap();
                read_frame(&mut stream, 1 << 20).unwrap().unwrap();
                write_frame(&mut stream, &SessionResponse::Error(error.into()).encode()).unwrap();
            }
        });
        assert!(daemon_unavailable(&attempt()));
        assert!(!daemon_unavailable(&attempt()));
        server.join().unwrap();
        // Refused like a stale socket file. Dropping the listener would not do:
        // a process spawned by a parallel test can briefly keep it open.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, "").unwrap();
        assert_eq!(attempt().kind(), io::ErrorKind::ConnectionRefused);
        assert!(daemon_unavailable(&attempt()));
    }

    #[test]
    fn registration_failure_aborts_before_the_query_is_sent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(read_frame(&mut stream, 1 << 20).unwrap().is_none());
        });
        let result = open_session(
            &path,
            &SessionOpen {
                raw: String::new(),
                sort: None,
            },
            256,
            |_| Err(io::Error::other("superseded")),
            |_| Ok(()),
        );
        assert_eq!(result.err().unwrap().to_string(), "superseded");
        server.join().unwrap();
    }

    #[test]
    fn resolve_daemon_binary_prefers_sibling_then_path() {
        let dir = tempfile::tempdir().unwrap();
        let sibling_dir = dir.path().join("bin");
        let path_dir = dir.path().join("path-bin");
        std::fs::create_dir_all(&sibling_dir).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();

        let fake_exe = sibling_dir.join("toge-ui");
        let path_toged = path_dir.join("toged");
        std::fs::write(&path_toged, "").unwrap();

        // Missing sibling falls back to PATH.
        let found = resolve_daemon_binary(Some(&fake_exe), Some(path_dir.as_os_str())).unwrap();
        assert_eq!(found, path_toged);

        // Present sibling wins over PATH.
        let sibling_toged = sibling_dir.join("toged");
        std::fs::write(&sibling_toged, "").unwrap();
        let found = resolve_daemon_binary(Some(&fake_exe), Some(path_dir.as_os_str())).unwrap();
        assert_eq!(found, sibling_toged);

        // Missing in both locations reports NotFound.
        let empty = dir.path().join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let err = resolve_daemon_binary(Some(&empty.join("toge-ui")), Some(empty.as_os_str()))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn quit_sends_quit_request_and_ignores_missing_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        // Missing daemon is treated as already stopped.
        assert!(quit(&path).is_ok());

        let listener = UnixListener::bind(&path).unwrap();
        let path_for_server = path.clone();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut len_buf = [0u8; 8];
            stream.read_exact(&mut len_buf).unwrap();
            let len = usize::try_from(u64::from_le_bytes(len_buf)).unwrap();
            let mut body = vec![0u8; len];
            stream.read_exact(&mut body).unwrap();
            assert_eq!(Request::decode(&body).unwrap(), Request::Quit);
            let reply = Response::Ok.encode();
            stream
                .write_all(&(reply.len() as u64).to_le_bytes())
                .unwrap();
            stream.write_all(&reply).unwrap();
            drop(listener);
            let _ = std::fs::remove_file(&path_for_server);
        });
        assert!(quit(&path).is_ok());
        assert!(wait_until_stopped(&path, Duration::from_secs(2)).is_ok());
        server.join().unwrap();
    }

    #[test]
    fn sibling_daemon_binary_refuses_path_shadowing_and_symlinks() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let app_dir = tempfile::tempdir().unwrap();
        let fake_path_dir = tempfile::tempdir().unwrap();
        let exe = app_dir.path().join("toge-ui");
        std::fs::write(&exe, b"").unwrap();
        let shadowed = fake_path_dir.path().join("toged");
        std::fs::write(&shadowed, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&shadowed, std::fs::Permissions::from_mode(0o755)).unwrap();

        // PATH-only binary is accepted for normal lookup, but refused for capability grants.
        assert_eq!(
            resolve_daemon_binary(Some(&exe), Some(fake_path_dir.path().as_os_str())).unwrap(),
            shadowed
        );
        assert!(resolve_sibling_daemon_binary(Some(&exe)).is_err());

        // Symlink sibling is refused.
        let sibling = app_dir.path().join("toged");
        symlink(&shadowed, &sibling).unwrap();
        assert!(resolve_sibling_daemon_binary(Some(&exe)).is_err());
        std::fs::remove_file(&sibling).unwrap();

        // Non-executable regular sibling is refused.
        std::fs::write(&sibling, b"not exec").unwrap();
        std::fs::set_permissions(&sibling, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(resolve_sibling_daemon_binary(Some(&exe)).is_err());

        // Executable regular sibling is accepted.
        std::fs::set_permissions(&sibling, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(resolve_sibling_daemon_binary(Some(&exe)).unwrap(), sibling);
    }

    #[test]
    fn reindex_sends_reindex_request_and_propagates_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("daemon.sock");
        let listener = UnixListener::bind(&path).unwrap();
        let server = thread::spawn(move || {
            for response in [Response::Ok, Response::Error("disk full".into())] {
                let (mut stream, _) = listener.accept().unwrap();
                let mut len_buf = [0u8; 8];
                stream.read_exact(&mut len_buf).unwrap();
                let len = usize::try_from(u64::from_le_bytes(len_buf)).unwrap();
                let mut body = vec![0u8; len];
                stream.read_exact(&mut body).unwrap();
                assert_eq!(Request::decode(&body).unwrap(), Request::Reindex);
                let reply = response.encode();
                stream
                    .write_all(&(reply.len() as u64).to_le_bytes())
                    .unwrap();
                stream.write_all(&reply).unwrap();
            }
        });
        assert!(reindex(&path).is_ok());
        let err = reindex(&path).unwrap_err();
        assert!(err.to_string().contains("disk full"));
        server.join().unwrap();
    }
}
