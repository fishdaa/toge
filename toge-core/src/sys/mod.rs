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

/// A filesystem event produced by a watcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    Create { path: String, is_dir: bool },
    Delete { path: String },
    Modify { path: String },
    Move { from: String, to: String },
    Overflow { path: String },
}

/// Abstract filesystem watcher.
pub trait FsWatcher: Send {
    fn watch(&mut self, path: &Path) -> io::Result<()>;
    fn unwatch(&mut self, path: &Path) -> io::Result<()>;
    fn poll_events(&mut self) -> io::Result<Vec<WatchEvent>>;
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
