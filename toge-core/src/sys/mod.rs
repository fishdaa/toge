//! Platform abstraction layer for filesystem watching.

use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::RawFd;
use std::path::Path;
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

/// Wait for `fd` to become readable using `libc::poll`, retrying on `EINTR`
/// until `timeout` elapses. Returns `Ok(true)` when events are ready to read
/// and `Ok(false)` on timeout.
#[cfg(target_os = "linux")]
pub(crate) fn poll_fd(fd: RawFd, timeout: Duration) -> io::Result<bool> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let timeout_ms = if remaining.is_zero() {
            0
        } else {
            i32::try_from(remaining.as_millis().max(1)).unwrap_or(i32::MAX)
        };
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let rc = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
        if rc > 0 {
            return Ok(true);
        }
        if rc == 0 {
            return Ok(false);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            if Instant::now() >= deadline {
                return Ok(false);
            }
            continue;
        }
        return Err(err);
    }
}

/// The process at the other end of a Unix socket connection: for a client, the
/// one that started listening on it. `None` when the kernel does not tell.
#[cfg(target_os = "linux")]
pub fn peer_pid(stream: &std::os::unix::net::UnixStream) -> Option<u32> {
    use std::os::fd::AsRawFd;
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = libc::socklen_t::try_from(size_of::<libc::ucred>()).ok()?;
    // SAFETY: `cred` and `len` are valid for writes, and `len` is the size of
    // `cred`, for the whole call on an open socket.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut cred).cast::<libc::c_void>(),
            &raw mut len,
        )
    };
    u32::try_from(cred.pid)
        .ok()
        .filter(|&pid| rc == 0 && pid > 0)
}

/// A filesystem event produced by a watcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Create {
        path: String,
        is_dir: bool,
    },
    /// Came from somewhere that is not watched. What a folder holds came along
    /// unchanged.
    MovedIn {
        path: String,
        is_dir: bool,
    },
    Delete {
        path: String,
    },
    Modify {
        path: String,
    },
    Move {
        from: String,
        to: String,
    },
    Overflow {
        path: String,
    },
}

/// Abstract filesystem watcher.
pub trait FsWatcher: Send {
    fn watch(&mut self, path: &Path) -> io::Result<()>;
    fn unwatch(&mut self, path: &Path) -> io::Result<()>;
    fn poll_events(&mut self) -> io::Result<Vec<WatchEvent>>;

    /// Whether items appearing in a folder just created always have events of
    /// their own. Otherwise some may have appeared before it was watched.
    fn reports_new_folder_contents(&self) -> bool {
        false
    }
}

#[cfg(target_os = "linux")]
pub mod fanotify;
#[cfg(target_os = "linux")]
mod handle_cache;
#[cfg(target_os = "linux")]
pub mod inotify;

#[cfg(target_os = "linux")]
pub use fanotify::FanotifyWatcher;
#[cfg(target_os = "linux")]
pub use inotify::InotifyWatcher;

#[cfg(test)]
mod tests;
