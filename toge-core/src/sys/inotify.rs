//! Unprivileged recursive Linux `inotify` filesystem watcher.
//!
//! Unlike [`super::FanotifyWatcher`], `inotify` requires no special Linux
//! capabilities (`CAP_SYS_ADMIN` / `CAP_DAC_READ_SEARCH`), making it suitable
//! as the zero-setup default for watching user directories. It installs one
//! watch per non-excluded directory, auto-watches newly created subdirectories,
//! and propagates `ENOSPC` when `fs.inotify.max_user_watches` is exhausted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs;
use std::io;
use std::ops::Bound;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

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

/// Read the kernel's `fs.inotify.max_user_watches` limit from `/proc`,
/// returning `None` if unreadable or unparseable.
pub fn read_max_user_watches() -> Option<usize> {
    let raw = fs::read_to_string("/proc/sys/fs/inotify/max_user_watches").ok()?;
    parse_max_user_watches(&raw)
}

fn parse_max_user_watches(raw: &str) -> Option<usize> {
    raw.trim().parse::<usize>().ok().filter(|&limit| limit > 0)
}

fn is_hidden_name(name: &OsStr) -> bool {
    let bytes = name.as_encoded_bytes();
    bytes.len() > 1 && bytes.starts_with(b".")
}

fn path_affected_by(candidate: &str, prefix: &str) -> bool {
    candidate == prefix
        || (candidate.len() > prefix.len()
            && candidate.starts_with(prefix)
            && candidate.as_bytes()[prefix.len()] == b'/')
}

/// Deduplicate repeated `Modify` events for the same path within one
/// `poll_events()` batch while preserving exact ordering relative to
/// structural events (`Create`, `Delete`, `Move`, `Overflow`).
fn coalesce_modifies(events: Vec<WatchEvent>) -> Vec<WatchEvent> {
    let modify_count = events
        .iter()
        .filter(|ev| matches!(ev, WatchEvent::Modify { .. }))
        .count();
    if modify_count < 2 {
        return events;
    }

    let mut out = Vec::with_capacity(events.len());
    let mut active_modifies: HashSet<String> = HashSet::new();
    for ev in events {
        match &ev {
            WatchEvent::Modify { path } => {
                if !active_modifies.insert(path.clone()) {
                    continue;
                }
            }
            WatchEvent::Create { path, is_dir } | WatchEvent::MovedIn { path, is_dir } => {
                if *is_dir {
                    active_modifies.retain(|p| !path_affected_by(p, path));
                } else {
                    active_modifies.remove(path);
                }
            }
            WatchEvent::Delete { path } => {
                active_modifies.retain(|p| !path_affected_by(p, path));
            }
            WatchEvent::Move { from, to } => {
                active_modifies.retain(|p| !path_affected_by(p, from) && !path_affected_by(p, to));
            }
            WatchEvent::Overflow { .. } => {
                active_modifies.clear();
            }
        }
        out.push(ev);
    }
    out
}

/// Unprivileged recursive `inotify` watcher.
pub struct InotifyWatcher {
    fd: OwnedFd,
    watches: HashMap<i32, PathBuf>,
    path_to_wd: BTreeMap<PathBuf, i32>,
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
            path_to_wd: BTreeMap::new(),
            excludes,
            buf: vec![0u8; READ_BUF_LEN],
        })
    }

    /// Number of directories currently watched.
    pub fn watch_count(&self) -> usize {
        self.watches.len()
    }

    /// Block until filesystem events are ready to read or `timeout` elapses.
    pub fn wait_for_events(&self, timeout: Duration) -> io::Result<bool> {
        super::poll_fd(self.fd.as_raw_fd(), timeout)
    }

    fn should_skip_subdir(&self, path: &Path) -> bool {
        path.file_name().is_some_and(is_hidden_name) || self.excludes.is_excluded(path)
    }

    fn is_watched_path(&self, path: &Path) -> bool {
        self.path_to_wd.contains_key(path)
    }

    fn register_watch(&mut self, wd: i32, dir: PathBuf) {
        if let Some(old_path) = self.watches.insert(wd, dir.clone())
            && old_path != dir
            && self.path_to_wd.get(&old_path) == Some(&wd)
        {
            self.path_to_wd.remove(&old_path);
        }
        if let Some(old_wd) = self.path_to_wd.insert(dir, wd)
            && old_wd != wd
        {
            self.watches.remove(&old_wd);
        }
    }

    fn remove_wd(&mut self, wd: i32) {
        if let Some(old_path) = self.watches.remove(&wd)
            && self.path_to_wd.get(&old_path) == Some(&wd)
        {
            self.path_to_wd.remove(&old_path);
        }
    }

    fn subtree_entries(&self, prefix: &Path) -> Vec<(PathBuf, i32)> {
        self.path_to_wd
            .range::<Path, _>((Bound::Included(prefix), Bound::Unbounded))
            .take_while(|(p, _)| p.starts_with(prefix))
            .map(|(p, &wd)| (p.clone(), wd))
            .collect()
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
        self.register_watch(wd, dir.to_path_buf());
        Ok(())
    }

    /// Install watches for `root` and every directory in `known_dirs` under `root`
    /// without doing a `fs::read_dir` walk.
    ///
    /// Already-watched, hidden, excluded, or vanished directories are skipped;
    /// `ENOSPC` is propagated immediately.
    /// Returns true if every relative ancestor from `root` down to `dir` is a
    /// real (non-symlink) directory. Caches verified prefixes in `verified`.
    fn has_no_symlink_ancestor(root: &Path, rel: &Path, verified: &mut HashSet<PathBuf>) -> bool {
        let mut cur = root.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            if verified.contains(&cur) {
                continue;
            }
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_dir() && !meta.file_type().is_symlink() => {
                    verified.insert(cur.clone());
                }
                _ => return false,
            }
        }
        true
    }

    pub fn watch_known_dirs(&mut self, root: &Path, known_dirs: &[PathBuf]) -> io::Result<usize> {
        if self.excludes.is_excluded(root) {
            return Ok(0);
        }
        let mut added = 0;
        if !self.is_watched_path(root) {
            self.add_dir(root)?;
            added += 1;
        }
        let mut verified_ancestors: HashSet<PathBuf> = HashSet::new();
        for dir in known_dirs {
            let Ok(rel) = dir.strip_prefix(root) else {
                continue;
            };
            if rel.as_os_str().is_empty() || self.is_watched_path(dir) {
                continue;
            }
            if rel.components().any(|c| is_hidden_name(c.as_os_str()))
                || self.excludes.is_excluded(dir)
            {
                continue;
            }
            if !Self::has_no_symlink_ancestor(root, rel, &mut verified_ancestors) {
                continue;
            }
            match self.add_dir(dir) {
                Ok(()) => {
                    added += 1;
                }
                Err(err) if is_watch_limit_error(&err) => return Err(err),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                    ) || matches!(err.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(added)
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

    /// Rewrite watched paths under `from` to `to`. Returns `(rewritten_count, collided)`
    /// where `collided` is true if any destination path already belonged to another watch
    /// (for example during `renameat2(RENAME_EXCHANGE)`).
    fn rewrite_watch_prefix(&mut self, from: &Path, to: &Path) -> (usize, bool) {
        let entries = self.subtree_entries(from);
        let count = entries.len();
        if count == 0 {
            return (0, false);
        }
        for (old_path, _) in &entries {
            self.path_to_wd.remove(old_path);
        }
        let mut collided = false;
        for (old_path, wd) in entries {
            let new_path = match old_path.strip_prefix(from) {
                Ok(rest) if rest.as_os_str().is_empty() => to.to_path_buf(),
                Ok(rest) => to.join(rest),
                Err(_) => old_path,
            };
            self.watches.insert(wd, new_path.clone());
            if let Some(old_wd) = self.path_to_wd.insert(new_path, wd)
                && old_wd != wd
            {
                collided = true;
                self.watches.remove(&old_wd);
            }
        }
        (count, collided)
    }

    fn parse_events(&mut self, raw_len: usize) -> io::Result<Vec<WatchEvent>> {
        let head = std::mem::size_of::<libc::inotify_event>();
        let mut out = Vec::new();
        // cookie -> (index in `out`, source path, is_dir)
        let mut pending_moves: HashMap<u32, (usize, PathBuf, bool)> = HashMap::new();
        let mut collided_subtrees: Vec<PathBuf> = Vec::new();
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
                self.remove_wd(ev.wd);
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
                                let was_watched = self.is_watched_path(&from_path);
                                let (_, collided) = self.rewrite_watch_prefix(&from_path, &path);
                                if collided {
                                    collided_subtrees.push(from_path.clone());
                                    collided_subtrees.push(path.clone());
                                } else if !was_watched {
                                    self.try_watch_subdir(&path)?;
                                }
                            }
                        }
                    } else {
                        out.push(WatchEvent::MovedIn {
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

        // Rebuild both subtrees on rename collisions (e.g. RENAME_EXCHANGE) so
        // descriptor mappings stay exact for subsequent events under both paths.
        if !collided_subtrees.is_empty() {
            collided_subtrees.sort();
            collided_subtrees.dedup();
            for dir in &collided_subtrees {
                let _ = self.unwatch(dir);
            }
            for dir in &collided_subtrees {
                self.try_watch_subdir(dir)?;
            }
        }

        Ok(coalesce_modifies(out))
    }
}

impl AsRawFd for InotifyWatcher {
    fn as_raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }
}

impl FsWatcher for InotifyWatcher {
    fn watch(&mut self, path: &Path) -> io::Result<()> {
        self.add_tree(path)
    }

    fn unwatch(&mut self, path: &Path) -> io::Result<()> {
        let entries = self.subtree_entries(path);
        for (watched_path, id) in entries {
            unsafe {
                libc::inotify_rm_watch(self.fd.as_raw_fd(), id);
            }
            self.watches.remove(&id);
            self.path_to_wd.remove(&watched_path);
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

    fn assert_maps_in_sync(watcher: &InotifyWatcher) {
        assert_eq!(
            watcher.watches.len(),
            watcher.path_to_wd.len(),
            "watches and path_to_wd lengths diverged"
        );
        for (&wd, path) in &watcher.watches {
            assert_eq!(
                watcher.path_to_wd.get(path),
                Some(&wd),
                "missing or mismatched reverse entry for {path:?}"
            );
        }
    }

    #[test]
    fn maps_stay_in_sync_across_subtree_unwatch_and_prefix_rewrite() {
        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        let paths = [
            "/root/dir",
            "/root/dir/a",
            "/root/dir/a/b",
            "/root/dir-2",
            "/root/dir-2/x",
            "/root/dir_3",
            "/root/dir.bak",
            "/root/dir space",
            "/root/other",
        ];
        for (i, path) in paths.iter().enumerate() {
            watcher.register_watch(i32::try_from(i + 1).unwrap(), PathBuf::from(path));
        }
        assert_maps_in_sync(&watcher);

        // Rewrite `/root/dir` -> `/root/renamed`: siblings sharing string prefix must stay untouched.
        let rewritten =
            watcher.rewrite_watch_prefix(Path::new("/root/dir"), Path::new("/root/renamed"));
        assert_eq!(rewritten, (3, false));
        assert_maps_in_sync(&watcher);
        assert!(watcher.is_watched_path(Path::new("/root/renamed")));
        assert!(watcher.is_watched_path(Path::new("/root/renamed/a")));
        assert!(watcher.is_watched_path(Path::new("/root/renamed/a/b")));
        assert!(!watcher.is_watched_path(Path::new("/root/dir")));
        assert!(watcher.is_watched_path(Path::new("/root/dir-2")));
        assert!(watcher.is_watched_path(Path::new("/root/dir-2/x")));
        assert!(watcher.is_watched_path(Path::new("/root/dir_3")));
        assert!(watcher.is_watched_path(Path::new("/root/dir.bak")));
        assert!(watcher.is_watched_path(Path::new("/root/dir space")));

        // Unwatch `/root/renamed` leaves siblings untouched.
        watcher.unwatch(Path::new("/root/renamed")).unwrap();
        assert_maps_in_sync(&watcher);
        assert_eq!(watcher.watch_count(), 6);
        assert!(watcher.is_watched_path(Path::new("/root/dir-2/x")));

        // Simulated IN_IGNORED removes both directions cleanly.
        let other_wd = *watcher.path_to_wd.get(Path::new("/root/other")).unwrap();
        watcher.remove_wd(other_wd);
        assert_maps_in_sync(&watcher);
        assert!(!watcher.is_watched_path(Path::new("/root/other")));
    }

    #[test]
    fn hidden_dir_renamed_to_visible_is_auto_watched() {
        let dir = visible_tempdir();
        let hidden = dir.path().join(".staging");
        let nested = hidden.join("sub");
        fs::create_dir_all(&nested).unwrap();

        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(dir.path()).unwrap();
        assert_eq!(watcher.watch_count(), 1);

        let visible = dir.path().join("published");
        fs::rename(&hidden, &visible).unwrap();
        let from_str = hidden.to_string_lossy().into_owned();
        let to_str = visible.to_string_lossy().into_owned();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Move { from, to } if from == &from_str && to == &to_str)
            }),
            "expected Move event for hidden->visible rename"
        );
        assert_maps_in_sync(&watcher);
        assert_eq!(watcher.watch_count(), 3);

        let child = visible.join("sub").join("ready.txt");
        let child_str = child.to_string_lossy().into_owned();
        fs::write(&child, b"ok").unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Create { path, is_dir: false } if path == &child_str)
            }),
            "expected Create inside newly visible renamed subtree"
        );
    }

    #[test]
    fn watch_known_dirs_watches_listed_dirs_and_filters_hidden_excluded_missing() {
        let dir = visible_tempdir();
        let src = dir.path().join("src");
        let deep = src.join("deep");
        let hidden = dir.path().join(".git");
        let excluded = dir.path().join("node_modules");
        let outside = visible_tempdir();
        fs::create_dir_all(&deep).unwrap();
        fs::create_dir_all(&hidden).unwrap();
        fs::create_dir_all(&excluded).unwrap();

        let excludes = Excludes {
            folders: vec!["node_modules".into()],
            ..Excludes::default()
        };
        let mut watcher = InotifyWatcher::new(excludes).unwrap();
        let known = vec![
            dir.path().to_path_buf(),
            src.clone(),
            deep.clone(),
            deep.clone(), // duplicate
            hidden,
            excluded,
            dir.path().join("vanished"),
            outside.path().to_path_buf(),
        ];
        watcher.watch_known_dirs(dir.path(), &known).unwrap();
        assert_maps_in_sync(&watcher);
        assert_eq!(watcher.watch_count(), 3);

        let file = deep.join("mod.rs");
        let file_str = file.to_string_lossy().into_owned();
        fs::write(&file, b"pub fn hi() {}").unwrap();
        assert!(
            wait_for_event(&mut watcher, Duration::from_secs(2), |ev| {
                matches!(ev, WatchEvent::Create { path, is_dir: false } if path == &file_str)
            }),
            "expected Create event in known-watched dir"
        );
    }

    #[test]
    fn coalesce_modifies_dedups_bursts_while_preserving_structural_order() {
        let events = vec![
            WatchEvent::Modify { path: "/a".into() },
            WatchEvent::Modify { path: "/b".into() },
            WatchEvent::Modify { path: "/a".into() },
            WatchEvent::Modify { path: "/a".into() },
            WatchEvent::Delete { path: "/a".into() },
            WatchEvent::Create {
                path: "/a".into(),
                is_dir: false,
            },
            WatchEvent::Modify { path: "/a".into() },
            WatchEvent::Modify { path: "/a".into() },
            WatchEvent::Move {
                from: "/b".into(),
                to: "/c".into(),
            },
            WatchEvent::Modify { path: "/b".into() },
        ];
        let coalesced = coalesce_modifies(events);
        assert_eq!(
            coalesced,
            vec![
                WatchEvent::Modify { path: "/a".into() },
                WatchEvent::Modify { path: "/b".into() },
                WatchEvent::Delete { path: "/a".into() },
                WatchEvent::Create {
                    path: "/a".into(),
                    is_dir: false,
                },
                WatchEvent::Modify { path: "/a".into() },
                WatchEvent::Move {
                    from: "/b".into(),
                    to: "/c".into(),
                },
                WatchEvent::Modify { path: "/b".into() },
            ]
        );
    }

    #[test]
    fn wait_for_events_times_out_when_idle_and_wakes_promptly_on_event() {
        let dir = visible_tempdir();
        let mut watcher = InotifyWatcher::new(Excludes::default()).unwrap();
        watcher.watch(dir.path()).unwrap();

        assert!(!watcher.wait_for_events(Duration::from_millis(20)).unwrap());

        let file = dir.path().join("wake.txt");
        let file_clone = file.clone();
        let producer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(25));
            let written_at = Instant::now();
            fs::write(&file_clone, b"ping").unwrap();
            written_at
        });

        assert!(watcher.wait_for_events(Duration::from_secs(2)).unwrap());
        let woke_at = Instant::now();
        let written_at = producer.join().unwrap();
        assert!(
            woke_at.saturating_duration_since(written_at) < Duration::from_millis(100),
            "poll() wake took unexpectedly long"
        );
        let events = watcher.poll_events().unwrap();
        assert!(!events.is_empty());
    }

    #[test]
    fn parse_max_user_watches_handles_valid_and_invalid_values() {
        assert_eq!(parse_max_user_watches("207486\n"), Some(207_486));
        assert_eq!(parse_max_user_watches("  524288  "), Some(524_288));
        assert_eq!(parse_max_user_watches("0\n"), None);
        assert_eq!(parse_max_user_watches("not-a-number"), None);
        assert_eq!(parse_max_user_watches(""), None);
    }

    #[test]
    #[ignore = "manual performance benchmark"]
    fn bench_inotify_perf() {
        use std::io::Write as _;
        // 1. Real 20,000-directory tree startup watch registration:
        //    full fs::read_dir walk vs watch_known_dirs from index.
        let tree_root = visible_tempdir();
        let mut known_dirs = Vec::with_capacity(20_000);
        for i in 0..200 {
            let parent = tree_root.path().join(format!("pkg_{i:03}"));
            fs::create_dir(&parent).unwrap();
            known_dirs.push(parent.clone());
            for j in 0..99 {
                let leaf = parent.join(format!("mod_{j:02}"));
                fs::create_dir(&leaf).unwrap();
                known_dirs.push(leaf);
            }
        }
        assert_eq!(known_dirs.len(), 20_000);

        let mut watch_walk_times = Vec::new();
        for _ in 0..3 {
            let mut w = InotifyWatcher::new(Excludes::default()).unwrap();
            let t0 = Instant::now();
            w.watch(tree_root.path()).unwrap();
            watch_walk_times.push(t0.elapsed());
            assert_eq!(w.watch_count(), 20_001);
        }
        watch_walk_times.sort();
        println!(
            "AFTER startup watch (fs::read_dir walk, 20,001 dirs): median={:?} (all={:?})",
            watch_walk_times[1], watch_walk_times
        );

        let mut watch_known_times = Vec::new();
        for _ in 0..3 {
            let mut w = InotifyWatcher::new(Excludes::default()).unwrap();
            let t0 = Instant::now();
            w.watch_known_dirs(tree_root.path(), &known_dirs).unwrap();
            watch_known_times.push(t0.elapsed());
            assert_eq!(w.watch_count(), 20_001);
        }
        watch_known_times.sort();
        println!(
            "AFTER startup watch_known_dirs (20,001 dirs, 0 read_dir): median={:?} (all={:?})",
            watch_known_times[1], watch_known_times
        );

        // 2. rewrite_watch_prefix on 20,000-dir synthetic watch map (100-dir subtree)
        let mut synth = InotifyWatcher::new(Excludes::default()).unwrap();
        let mut wd = 1i32;
        for i in 0..200 {
            let parent = PathBuf::from(format!("/bench/root/pkg_{i:03}"));
            synth.register_watch(wd, parent.clone());
            wd += 1;
            for j in 0..99 {
                let leaf = parent.join(format!("mod_{j:02}"));
                synth.register_watch(wd, leaf);
                wd += 1;
            }
        }
        let from_a = PathBuf::from("/bench/root/pkg_100");
        let to_b = PathBuf::from("/bench/root/pkg_100_renamed");
        let iters = 1_000;
        let t0 = Instant::now();
        for k in 0..iters {
            if k % 2 == 0 {
                synth.rewrite_watch_prefix(&from_a, &to_b);
            } else {
                synth.rewrite_watch_prefix(&to_b, &from_a);
            }
        }
        let rewrite_per_op = t0.elapsed() / iters;
        println!(
            "AFTER rewrite_watch_prefix (20,000 dirs, 100-dir subtree): {rewrite_per_op:?}/op"
        );

        // 3. unwatch on 20,000-dir watch map (100-dir subtree)
        let mut unwatch_total = Duration::ZERO;
        let unwatch_iters = 50;
        for _ in 0..unwatch_iters {
            let mut w = InotifyWatcher::new(Excludes::default()).unwrap();
            let mut wd = 1i32;
            for i in 0..200 {
                let parent = PathBuf::from(format!("/bench/root/pkg_{i:03}"));
                w.register_watch(wd, parent.clone());
                wd += 1;
                for j in 0..99 {
                    let leaf = parent.join(format!("mod_{j:02}"));
                    w.register_watch(wd, leaf);
                    wd += 1;
                }
            }
            let target = PathBuf::from("/bench/root/pkg_100");
            let t0 = Instant::now();
            w.unwatch(&target).unwrap();
            unwatch_total += t0.elapsed();
            assert_eq!(w.watch_count(), 19_900);
        }
        println!(
            "AFTER unwatch (20,000 dirs, 100-dir subtree): {:?}/op",
            unwatch_total / unwatch_iters
        );

        // 4. In-tree directory rename of 100-dir subtree inside 20,001 watched dirs
        let mut real_w = InotifyWatcher::new(Excludes::default()).unwrap();
        real_w
            .watch_known_dirs(tree_root.path(), &known_dirs)
            .unwrap();
        let src = tree_root.path().join("pkg_100");
        let dst = tree_root.path().join("pkg_100_moved");
        fs::rename(&src, &dst).unwrap();
        let t0 = Instant::now();
        let evs = real_w.poll_events().unwrap();
        let rename_poll_dur = t0.elapsed();
        println!(
            "AFTER in-tree dir rename poll_events (100-dir subtree in 20,001 dirs): {:?} (events={})",
            rename_poll_dur,
            evs.len()
        );
        fs::rename(&dst, &src).unwrap();
        let _ = real_w.poll_events().unwrap();

        // 5. Event reaction latency with libc::poll wait_for_events
        let single_dir = visible_tempdir();
        let mut w = InotifyWatcher::new(Excludes::default()).unwrap();
        w.watch(single_dir.path()).unwrap();
        let mut latencies = Vec::new();
        for i in 0u64..10 {
            let file = single_dir.path().join(format!("ev_{i}.txt"));
            let trigger_delay = Duration::from_millis(i * 10 + 5);
            let file_clone = file.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            let producer = std::thread::spawn(move || {
                std::thread::sleep(trigger_delay);
                let written_at = Instant::now();
                fs::write(&file_clone, b"x").unwrap();
                tx.send(written_at).unwrap();
            });
            let seen_at = loop {
                if w.wait_for_events(Duration::from_millis(250)).unwrap() {
                    let evs = w.poll_events().unwrap();
                    if !evs.is_empty() {
                        break Instant::now();
                    }
                }
            };
            let written_at = rx.recv().unwrap();
            producer.join().unwrap();
            latencies.push(seen_at.saturating_duration_since(written_at));
            // Drain any trailing IN_MODIFY from the completed fs::write before the next trial.
            while !w.poll_events().unwrap().is_empty() {}
        }
        latencies.sort();
        let avg_lat: Duration =
            latencies.iter().copied().sum::<Duration>() / u32::try_from(latencies.len()).unwrap();
        println!(
            "AFTER event reaction latency (libc::poll wait): median={:?} avg={:?} max={:?}",
            latencies[latencies.len() / 2],
            avg_lat,
            latencies.last().unwrap()
        );

        // 6. Burst IN_MODIFY events (1,000 writes across 5 files)
        let burst_dir = visible_tempdir();
        let mut bw = InotifyWatcher::new(Excludes::default()).unwrap();
        bw.watch(burst_dir.path()).unwrap();
        let mut files: Vec<fs::File> = (0..5)
            .map(|i| fs::File::create(burst_dir.path().join(format!("b_{i}.log"))).unwrap())
            .collect();
        let _ = bw.poll_events().unwrap();
        for i in 0..1_000 {
            files[i % 5].write_all(b"chunk").unwrap();
        }
        let mut modify_count = 0usize;
        loop {
            let evs = bw.poll_events().unwrap();
            if evs.is_empty() {
                break;
            }
            modify_count += evs
                .iter()
                .filter(|e| matches!(e, WatchEvent::Modify { .. }))
                .count();
        }
        println!("AFTER burst IN_MODIFY (1,000 writes to 5 files): {modify_count} Modify events");
    }

    #[test]
    fn watch_known_dirs_skips_symlinked_ancestors_outside_root() {
        use std::os::unix::fs::symlink;

        let root_dir = tempfile::tempdir().unwrap();
        let outside_dir = tempfile::tempdir().unwrap();
        let outside_b = outside_dir.path().join("b");
        fs::create_dir(&outside_b).unwrap();

        // Replace root/a with a symlink pointing outside root, while cached
        // known_dirs still lists root/a/b.
        let link_a = root_dir.path().join("a");
        symlink(outside_dir.path(), &link_a).unwrap();
        let cached_b = link_a.join("b");

        let mut watcher = InotifyWatcher::new(Excludes::new()).unwrap();
        let added = watcher
            .watch_known_dirs(root_dir.path(), std::slice::from_ref(&cached_b))
            .unwrap();
        assert_eq!(added, 1, "only root itself should be watched");
        assert!(!watcher.is_watched_path(&cached_b));

        // Writing into outside_dir/b must not produce any event.
        fs::write(outside_b.join("secret.txt"), b"outside").unwrap();
        let events = watcher.poll_events().unwrap();
        assert!(events.is_empty(), "unexpected outside events: {events:?}");
    }

    #[test]
    fn rename_exchange_keeps_both_exchanged_directories_watched_under_new_paths() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::create_dir(&a).unwrap();
        fs::create_dir(&b).unwrap();

        let mut watcher = InotifyWatcher::new(Excludes::new()).unwrap();
        watcher.watch(dir.path()).unwrap();
        let _ = watcher.poll_events().unwrap();

        let c_a = CString::new(a.as_os_str().as_encoded_bytes()).unwrap();
        let c_b = CString::new(b.as_os_str().as_encoded_bytes()).unwrap();
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                c_a.as_ptr(),
                libc::AT_FDCWD,
                c_b.as_ptr(),
                libc::RENAME_EXCHANGE,
            )
        };
        if rc != 0 {
            // Filesystem does not support RENAME_EXCHANGE; skip gracefully.
            return;
        }
        let _ = watcher.poll_events().unwrap();

        let fa = a.join("under_a.txt");
        let fb = b.join("under_b.txt");
        fs::write(&fa, b"1").unwrap();
        fs::write(&fb, b"2").unwrap();
        let events = watcher.poll_events().unwrap();
        let fa_s = fa.to_string_lossy().into_owned();
        let fb_s = fb.to_string_lossy().into_owned();
        assert!(
            events.iter().any(
                |ev| matches!(ev, WatchEvent::Create { path, is_dir: false } if *path == fa_s)
            ),
            "missing create under exchanged a: {events:?}"
        );
        assert!(
            events.iter().any(
                |ev| matches!(ev, WatchEvent::Create { path, is_dir: false } if *path == fb_s)
            ),
            "missing create under exchanged b: {events:?}"
        );
    }
}
