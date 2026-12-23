//! Unprivileged recursive Linux `inotify` filesystem watcher.
//!
//! Unlike [`super::FanotifyWatcher`], `inotify` requires no special Linux
//! capabilities (`CAP_SYS_ADMIN` / `CAP_DAC_READ_SEARCH`), making it suitable
//! as the zero-setup default for watching user directories. It installs one
//! watch per non-excluded directory, auto-watches newly created subdirectories,
//! and propagates `ENOSPC` when `fs.inotify.max_user_watches` is exhausted.

use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::fs;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::{FsWatcher, WatchEvent};
use crate::walker::Excludes;

const WATCH_MASK: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MODIFY
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_ONLYDIR
    | libc::IN_DONT_FOLLOW;

const READ_BUF_LEN: usize = 65536;

/// Returns `true` when an `io::Error` indicates the kernel inotify watch limit
/// (`fs.inotify.max_user_watches`) was exceeded.
pub fn is_watch_limit_error(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::ENOSPC)
}

fn is_hidden_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    bytes.len() > 1 && bytes.starts_with(b".")
}

/// Unprivileged recursive `inotify` watcher.
pub struct InotifyWatcher {
    fd: OwnedFd,
    watches: HashMap<i32, PathBuf>,
    excludes: Excludes,
    buf: Vec<u8>,
}

impl InotifyWatcher {
    /// Create a new non-blocking `inotify` watcher with the given exclusion rules.
    pub fn new(excludes: Excludes) -> io::Result<Self> {
        let raw = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(raw) },
            watches: HashMap::new(),
            excludes,
            buf: vec![0u8; READ_BUF_LEN],
        })
    }

    /// Number of directories currently watched.
    pub fn watch_count(&self) -> usize {
        self.watches.len()
    }

    fn should_skip_subdir(&self, path: &Path) -> bool {
        path.file_name().is_some_and(is_hidden_name) || self.excludes.is_excluded(path)
    }

    fn is_watched_path(&self, path: &Path) -> bool {
        self.watches.values().any(|watched| watched == path)
    }

    fn add_dir(&mut self, dir: &Path) -> io::Result<()> {
        if self.excludes.is_excluded(dir) {
            return Ok(());
        }
        let c_path = CString::new(dir.as_os_str().as_encoded_bytes())
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        let wd =
            unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), c_path.as_ptr(), WATCH_MASK) };
        if wd < 0 {
            return Err(io::Error::last_os_error());
        }
        self.watches.insert(wd, dir.to_path_buf());
        Ok(())
    }

    fn add_tree(&mut self, root: &Path) -> io::Result<()> {
        if self.excludes.is_excluded(root) {
            return Ok(());
        }
        self.add_dir(root)?;
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let entries = match fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            };
            for entry in entries.flatten() {
                let Ok(ft) = entry.file_type() else {
                    continue;
                };
                if ft.is_symlink() || !ft.is_dir() {
                    continue;
                }
                let path = entry.path();
                if self.should_skip_subdir(&path) {
                    continue;
                }
                match self.add_dir(&path) {
                    Ok(()) => stack.push(path),
                    Err(err) if is_watch_limit_error(&err) => return Err(err),
                    Err(err)
                        if matches!(
                            err.kind(),
                            io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                        ) || matches!(err.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        Ok(())
    }

    /// Best-effort recursive watch for a newly created or moved-in subdirectory.
    /// Propagates `ENOSPC` so the caller can detect watch limit exhaustion,
    /// while ignoring transient races such as `ENOENT` or `EACCES`.
    fn try_watch_subdir(&mut self, path: &Path) -> io::Result<()> {
        if self.should_skip_subdir(path) {
            return Ok(());
        }
        match self.add_tree(path) {
            Err(err) if is_watch_limit_error(&err) => Err(err),
            Ok(()) | Err(_) => Ok(()),
        }
    }

    fn rewrite_watch_prefix(&mut self, from: &Path, to: &Path) {
        for watched in self.watches.values_mut() {
            if let Ok(rest) = watched.strip_prefix(from) {
                *watched = if rest.as_os_str().is_empty() {
                    to.to_path_buf()
                } else {
                    to.join(rest)
                };
            }
        }
    }

    fn parse_events(&mut self, raw_len: usize) -> io::Result<Vec<WatchEvent>> {
        let head = std::mem::size_of::<libc::inotify_event>();
        let mut out = Vec::new();
        // cookie -> (index in `out`, source path, is_dir)
        let mut pending_moves: HashMap<u32, (usize, PathBuf, bool)> = HashMap::new();
        let mut off = 0;

        while off + head <= raw_len {
            // SAFETY: `off + head <= raw_len <= self.buf.len()`, and `read_unaligned`
            // has no alignment requirement on the byte buffer.
            let ev = unsafe {
                self.buf
                    .as_ptr()
                    .add(off)
                    .cast::<libc::inotify_event>()
                    .read_unaligned()
            };
            let name_len = ev.len as usize;
            let next_off = off.saturating_add(head).saturating_add(name_len);
            if next_off > raw_len {
                break;
            }

            if ev.mask & libc::IN_Q_OVERFLOW != 0 {
                out.push(WatchEvent::Overflow {
                    path: String::new(),
                });
                off = next_off;
                continue;
            }

            if ev.mask & libc::IN_IGNORED != 0 {
                self.watches.remove(&ev.wd);
                off = next_off;
                continue;
            }

            let Some(base) = self.watches.get(&ev.wd).cloned() else {
                off = next_off;
                continue;
            };

            let child_path = if name_len == 0 {
                None
            } else {
                let raw = &self.buf[off + head..off + head + name_len];
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                if end == 0 {
                    None
                } else {
                    Some(base.join(OsStr::from_bytes(&raw[..end])))
                }
            };

            let is_dir = ev.mask & libc::IN_ISDIR != 0;

            if let Some(path) = child_path {
                let path_str = path.to_string_lossy().into_owned();
                if ev.mask & libc::IN_CREATE != 0 {
                    out.push(WatchEvent::Create {
                        path: path_str.clone(),
                        is_dir,
                    });
                    if is_dir {
                        self.try_watch_subdir(&path)?;
                    }
                }
                if ev.mask & libc::IN_DELETE != 0 {
                    if is_dir {
                        let _ = self.unwatch(&path);
                    }
                    out.push(WatchEvent::Delete {
                        path: path_str.clone(),
                    });
                }
                if ev.mask & libc::IN_MOVED_FROM != 0 {
                    let idx = out.len();
                    out.push(WatchEvent::Delete {
                        path: path_str.clone(),
                    });
                    if ev.cookie != 0 {
                        pending_moves.insert(ev.cookie, (idx, path.clone(), is_dir));
                    } else if is_dir {
                        let _ = self.unwatch(&path);
                    }
                }
                if ev.mask & libc::IN_MOVED_TO != 0 {
                    if ev.cookie != 0
                        && let Some((idx, from_path, _was_dir)) = pending_moves.remove(&ev.cookie)
                    {
                        out[idx] = WatchEvent::Move {
                            from: from_path.to_string_lossy().into_owned(),
                            to: path_str.clone(),
                        };
                        if is_dir {
                            if self.should_skip_subdir(&path) {
                                let _ = self.unwatch(&from_path);
                            } else {
                                self.rewrite_watch_prefix(&from_path, &path);
                                self.try_watch_subdir(&path)?;
                            }
                        }
                    } else {
                        out.push(WatchEvent::Create {
                            path: path_str.clone(),
                            is_dir,
                        });
                        if is_dir {
                            self.try_watch_subdir(&path)?;
                        }
                    }
                }
                if ev.mask & libc::IN_MODIFY != 0 {
                    out.push(WatchEvent::Modify { path: path_str });
                }
            } else if ev.mask & (libc::IN_DELETE_SELF | libc::IN_MOVE_SELF) != 0 {
                // Only emit a Delete for self-events when the parent directory is
                // not watched (i.e. a watched root itself was deleted or moved).
                // Subdirectories whose parent is watched are already reported via
                // the parent's IN_DELETE / IN_MOVED_FROM events, and emitting a
                // self-delete after an in-tree rename would delete the new path.
                let parent_watched = base
                    .parent()
                    .is_some_and(|parent| self.is_watched_path(parent));
                if !parent_watched {
                    out.push(WatchEvent::Delete {
                        path: base.to_string_lossy().into_owned(),
                    });
                    let _ = self.unwatch(&base);
                }
            }

            off = next_off;
        }

        // Unwatch any directory that was moved outside the watched tree.
        for (_, (_, from_path, is_dir)) in pending_moves {
            if is_dir {
                let _ = self.unwatch(&from_path);
            }
        }

        Ok(out)
    }
}

impl FsWatcher for InotifyWatcher {
    fn watch(&mut self, path: &Path) -> io::Result<()> {
        self.add_tree(path)
    }

    fn unwatch(&mut self, path: &Path) -> io::Result<()> {
        let ids: Vec<i32> = self
            .watches
            .iter()
            .filter(|(_, watched)| watched.starts_with(path))
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            unsafe {
                libc::inotify_rm_watch(self.fd.as_raw_fd(), id);
            }
            self.watches.remove(&id);
        }
        Ok(())
    }

    fn poll_events(&mut self) -> io::Result<Vec<WatchEvent>> {
        loop {
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    self.buf.as_mut_ptr().cast(),
                    self.buf.len(),
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                if err.kind() == io::ErrorKind::WouldBlock {
                    return Ok(Vec::new());
                }
                return Err(err);
            }
            return self.parse_events(n.cast_unsigned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn visible_tempdir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("toge-inotify-test-")
            .tempdir_in(std::env::temp_dir())
            .unwrap()
    }

    fn wait_for_event(
        watcher: &mut InotifyWatcher,
        timeout: Duration,
        mut predicate: impl FnMut(&WatchEvent) -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let events = watcher.poll_events().unwrap();
            if events.iter().any(&mut predicate) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        false
    }

    fn drain_events(watcher: &mut InotifyWatcher, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            let events = watcher.poll_events().unwrap();
            if events.is_empty() {
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }

    #[test]
    fn idle_poll_returns_empty() {
        let dir = visible_tempdir();
        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(dir.path()).unwrap();
        assert_eq!(watcher.watch_count(), 1);
        assert!(watcher.poll_events().unwrap().is_empty());
    }

    #[test]
    fn observes_create_modify_and_delete() {
        let dir = visible_tempdir();
        let file = dir.path().join("notes.txt");
        let file_str = file.to_string_lossy().into_owned();

        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(dir.path()).unwrap();

        fs::write(&file, b"hello").unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Create { path, is_dir: false } if *path == file_str)
            }),
            "expected create event for {file_str}"
        );

        drain_events(&mut watcher, Duration::from_millis(50));

        fs::write(&file, b"updated").unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Modify { path } if *path == file_str)
            }),
            "expected modify event for {file_str}"
        );

        drain_events(&mut watcher, Duration::from_millis(50));

        fs::remove_file(&file).unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Delete { path } if *path == file_str)
            }),
            "expected delete event for {file_str}"
        );
    }

    #[test]
    fn observes_file_and_directory_rename() {
        let dir = visible_tempdir();
        let old_file = dir.path().join("before.txt");
        let new_file = dir.path().join("after.txt");
        fs::write(&old_file, b"data").unwrap();

        let old_dir = dir.path().join("folder_a");
        let new_dir = dir.path().join("folder_b");
        fs::create_dir(&old_dir).unwrap();

        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(dir.path()).unwrap();
        drain_events(&mut watcher, Duration::from_millis(50));

        fs::rename(&old_file, &new_file).unwrap();
        let old_file_str = old_file.to_string_lossy().into_owned();
        let new_file_str = new_file.to_string_lossy().into_owned();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Move { from, to } if from == &old_file_str && to == &new_file_str)
            }),
            "expected Move event for file rename"
        );

        fs::rename(&old_dir, &new_dir).unwrap();
        let old_dir_str = old_dir.to_string_lossy().into_owned();
        let new_dir_str = new_dir.to_string_lossy().into_owned();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Move { from, to } if from == &old_dir_str && to == &new_dir_str)
            }),
            "expected Move event for directory rename"
        );

        // Creating a file inside the renamed directory should report the new path.
        let nested = new_dir.join("inside.txt");
        let nested_str = nested.to_string_lossy().into_owned();
        fs::write(&nested, b"ok").unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Create { path, is_dir: false } if path == &nested_str)
            }),
            "expected Create event under renamed directory {nested_str}"
        );
    }

    #[test]
    fn auto_watches_nested_subdir_creation() {
        let dir = visible_tempdir();
        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(dir.path()).unwrap();
        assert_eq!(watcher.watch_count(), 1);

        let nested_dir = dir.path().join("level1").join("level2");
        fs::create_dir_all(&nested_dir).unwrap();

        let level1_str = dir.path().join("level1").to_string_lossy().into_owned();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Create { path, is_dir: true } if path == &level1_str)
            }),
            "expected Create event for newly created subdir"
        );
        assert!(
            watcher.watch_count() >= 3,
            "expected auto-watches on root, level1, and level2; got {}",
            watcher.watch_count()
        );

        let deep_file = nested_dir.join("deep.rs");
        let deep_file_str = deep_file.to_string_lossy().into_owned();
        fs::write(&deep_file, b"fn main() {}").unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Create { path, is_dir: false } if path == &deep_file_str)
            }),
            "expected Create event inside auto-watched nested subdir"
        );
    }

    #[test]
    fn prunes_hidden_and_excluded_directories() {
        let dir = visible_tempdir();
        let visible = dir.path().join("src");
        let hidden = dir.path().join(".git");
        let excluded = dir.path().join("node_modules");
        fs::create_dir_all(&visible).unwrap();
        fs::create_dir_all(&hidden).unwrap();
        fs::create_dir_all(&excluded).unwrap();

        let excludes = Excludes {
            folders: vec!["node_modules".into(), "target".into()],
            skip_system_paths: true,
            ..Excludes::default()
        };
        let mut watcher = InotifyWatcher::new(excludes).unwrap();
        watcher.watch(dir.path()).unwrap();

        // Only root and `src` should be watched (`.git` and `node_modules` pruned).
        assert_eq!(watcher.watch_count(), 2);

        fs::write(hidden.join("HEAD"), b"ref").unwrap();
        fs::write(excluded.join("index.js"), b"module.exports = {}").unwrap();

        let new_excluded = dir.path().join("target");
        fs::create_dir(&new_excluded).unwrap();
        // Process the create event for `target` on root; `target` itself must not be watched.
        drain_events(&mut watcher, Duration::from_millis(80));
        assert_eq!(watcher.watch_count(), 2);

        fs::write(new_excluded.join("artifact.o"), b"bin").unwrap();
        let events = watcher.poll_events().unwrap();
        assert!(
            events.is_empty(),
            "expected no events from excluded or hidden directories, got {events:?}"
        );
    }

    #[test]
    fn parses_queue_overflow_event_with_negative_wd() {
        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        let ev = libc::inotify_event {
            wd: -1,
            mask: libc::IN_Q_OVERFLOW,
            cookie: 0,
            len: 0,
        };
        let size = std::mem::size_of::<libc::inotify_event>();
        // SAFETY: copying a plain `#[repr(C)]` struct into the scratch buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const ev).cast::<u8>(),
                watcher.buf.as_mut_ptr(),
                size,
            );
        }
        let parsed = watcher.parse_events(size).unwrap();
        assert_eq!(
            parsed,
            vec![WatchEvent::Overflow {
                path: String::new(),
            }]
        );
    }

    #[test]
    fn detects_enospc_error() {
        let err = io::Error::from_raw_os_error(libc::ENOSPC);
        assert!(is_watch_limit_error(&err));
        assert!(!is_watch_limit_error(&io::Error::from_raw_os_error(
            libc::EPERM
        )));
    }

    #[test]
    fn observes_watched_root_delete_self() {
        let parent = visible_tempdir();
        let watched_root = parent.path().join("watched");
        fs::create_dir(&watched_root).unwrap();
        let watched_root_str = watched_root.to_string_lossy().into_owned();

        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(&watched_root).unwrap();
        assert_eq!(watcher.watch_count(), 1);

        fs::remove_dir(&watched_root).unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Delete { path } if path == &watched_root_str)
            }),
            "expected Delete event when watched root itself is removed"
        );
    }

    #[test]
    fn delete_and_recreate_directory_before_poll_keeps_watching_new_children() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = InotifyWatcher::new(Excludes::new()).unwrap();
        watcher.watch(dir.path()).unwrap();

        let sub = dir.path().join("recreated");
        fs::create_dir(&sub).unwrap();
        let _ = watcher.poll_events().unwrap();

        // Delete and recreate before a single poll_events() call.
        fs::remove_dir(&sub).unwrap();
        fs::create_dir(&sub).unwrap();
        let _ = watcher.poll_events().unwrap();

        // Subsequent child creation inside the recreated directory must still be observed.
        let child = sub.join("after.txt");
        fs::write(&child, b"ok").unwrap();
        let events = watcher.poll_events().unwrap();
        let child_str = child.to_string_lossy().into_owned();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                WatchEvent::Create { path, is_dir: false } if *path == child_str
            )),
            "expected Create for {child_str}, got {events:?}"
        );
    }

    #[test]
    fn rewatching_root_after_overflow_restores_missed_subdirectory_watches() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = InotifyWatcher::new(Excludes::new()).unwrap();
        watcher.watch(dir.path()).unwrap();

        // Simulate a directory created while events were dropped by creating it and
        // discarding pending events without letting poll_events install its watch.
        let missed = dir.path().join("missed_dir");
        fs::create_dir(&missed).unwrap();
        // Re-walk watches (as toged does on WatchEvent::Overflow).
        watcher.watch(dir.path()).unwrap();
        let _ = watcher.poll_events().unwrap();

        let file = missed.join("edited.txt");
        fs::write(&file, b"hello").unwrap();
        let events = watcher.poll_events().unwrap();
        let file_str = file.to_string_lossy().into_owned();
        assert!(
            events.iter().any(|ev| matches!(
                ev,
                WatchEvent::Create { path, is_dir: false } if *path == file_str
            )),
            "expected Create for {file_str}, got {events:?}"
        );
    }
}
