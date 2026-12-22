//! Filesystem walking and exclusion logic.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::UNIX_EPOCH;

use crate::index::{Index, fnv1a_64};

/// Simple exclusion rules used while walking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Excludes {
    pub skip_hidden: bool,
    pub skip_system_paths: bool,
    pub patterns: Vec<String>,
    pub folders: Vec<String>,
    pub paths: Vec<PathBuf>,
    pub include_only: Vec<String>,
}

impl Excludes {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_excluded(&self, path: &Path) -> bool {
        self.is_excluded_by_leaf(path, path.file_name())
            || self.folders.iter().any(|p| folder_matches(path, p))
    }

    /// The rules decided by `path` as a whole or by its final component
    /// (`name`) alone; the folder rules, which look at every component, are
    /// left to the caller.
    fn is_excluded_by_leaf(&self, path: &Path, name: Option<&OsStr>) -> bool {
        if self.skip_system_paths {
            let s = path.as_os_str().as_encoded_bytes();
            if s == b"/proc" || s == b"/sys" || s == b"/dev" {
                return true;
            }
        }

        if self.paths.iter().any(|root| path.starts_with(root)) {
            return true;
        }

        if self.skip_hidden && name.is_some_and(|n| n.as_encoded_bytes().starts_with(b".")) {
            return true;
        }

        if self.include_only.is_empty() && self.patterns.is_empty() {
            return false;
        }
        let name = name.map(OsStr::to_string_lossy).unwrap_or_default();

        if !self.include_only.is_empty() && !self.include_only.iter().any(|p| glob_match(&name, p))
        {
            return true;
        }

        self.patterns.iter().any(|p| glob_match(&name, p))
    }

    /// [`Excludes::is_excluded`] for a direct child `name` of a directory whose
    /// own path (and every ancestor) is already known not to be excluded by the
    /// folder rules, so only the new final component needs checking.
    fn is_child_excluded(&self, path: &Path, name: &OsStr) -> bool {
        self.is_excluded_by_leaf(path, Some(name))
            || name.to_str().is_some_and(|component| {
                self.folders
                    .iter()
                    .any(|p| glob_match(component, folder_pattern(p)))
            })
    }
}

pub fn has_hidden_ancestor_dir(path: &Path) -> bool {
    path.parent().is_some_and(|parent| {
        parent.components().any(|component| {
            let name = component.as_os_str().as_encoded_bytes();
            name.len() > 1 && name.starts_with(b".")
        })
    })
}

pub fn is_hidden_dir_path(path: &Path, is_dir: bool) -> bool {
    has_hidden_ancestor_dir(path)
        || (is_dir
            && path.file_name().is_some_and(|n| {
                let name = n.as_encoded_bytes();
                name.len() > 1 && name.starts_with(b".")
            }))
}

/// Walk a directory tree and insert entries into the index.
/// When `fetch_metadata` is false, size/timestamps are set to 0 to avoid a `stat` syscall per file.
pub fn walk(root: &Path, index: &mut Index, excludes: &Excludes, fetch_metadata: bool) -> usize {
    visit(root, excludes, fetch_metadata, |path, is_dir, metadata| {
        let (size, modified, created, accessed) = metadata;
        index.insert_with_metadata(path, is_dir, size, modified, created, accessed);
        true
    })
}

/// Reconcile a persisted index with the current contents of the configured roots.
///
/// Existing entries are updated in place, new entries are inserted, and entries that
/// are no longer present (or are now excluded) are removed.
pub fn reconcile(
    roots: &[PathBuf],
    index: &mut Index,
    excludes: &Excludes,
    fetch_metadata: bool,
) -> usize {
    reconcile_live(roots, excludes, fetch_metadata, |step| {
        step(index);
        true
    })
}

/// Walked entries applied per [`reconcile_live`] step.
const RECONCILE_BATCH: usize = 4096;
/// Stale entries removed per [`reconcile_live`] step.
const RECONCILE_REMOVE_BATCH: usize = 64;

/// A walked entry: path, whether it is a directory, and (size, modified, created, accessed).
type Walked = (String, bool, (u64, i64, i64, i64));

/// [`reconcile`] an index that stays in use while the roots are walked.
///
/// The walk runs outside `with_index`, which applies each batch of entries (e.g.
/// under the index's lock) and returns false once the index has been replaced,
/// ending the reconcile. Other writers such as a watcher may change the index
/// between batches, so an entry the walk did not see is removed only if it is
/// gone from disk or would no longer be indexed.
pub fn reconcile_live(
    roots: &[PathBuf],
    excludes: &Excludes,
    fetch_metadata: bool,
    mut with_index: impl FnMut(&mut dyn FnMut(&mut Index)) -> bool,
) -> usize {
    // Path hashes rather than IDs: other writers may renumber entries between batches.
    let mut seen: HashSet<u64> = HashSet::new();
    let mut batch: Vec<Walked> = Vec::new();
    let mut live = true;
    let mut apply = |batch: &mut Vec<Walked>| {
        let ok = with_index(&mut |index| {
            for (path, is_dir, (size, modified, created, accessed)) in batch.drain(..) {
                index.insert_with_metadata(&path, is_dir, size, modified, created, accessed);
            }
        });
        batch.clear();
        ok
    };

    let mut count = 0;
    for root in roots {
        count += visit(root, excludes, fetch_metadata, |path, is_dir, metadata| {
            seen.insert(fnv1a_64(path.as_bytes()));
            batch.push((path.to_string(), is_dir, metadata));
            if batch.len() >= RECONCILE_BATCH {
                live = apply(&mut batch);
            }
            live
        });
        if !live {
            return count;
        }
    }
    if !apply(&mut batch) {
        return count;
    }

    let mut unseen: Vec<String> = Vec::new();
    if !with_index(&mut |index| {
        unseen = index
            .entries
            .iter()
            .filter(|entry| !seen.contains(&fnv1a_64(entry.path.as_bytes())))
            .map(|entry| entry.path.clone())
            .collect();
    }) {
        return count;
    }
    // Removals are costly and can number in the thousands after lost watcher
    // events, so apply them in small steps. Each step re-checks the disk while
    // it holds the index, so a path another writer re-created is kept.
    for batch in unseen.chunks(RECONCILE_REMOVE_BATCH) {
        let live = with_index(&mut |index| {
            for path in batch {
                if !still_indexed(Path::new(path), roots, excludes) {
                    index.remove(path);
                }
            }
        });
        if !live {
            break;
        }
    }
    count
}

/// Whether `path` lies under one of `roots` but is itself excluded or inside an
/// excluded directory, so a walk of that root never indexes it. Only the path
/// text is inspected; paths under no root are left to the caller.
pub fn excluded_under_roots(path: &Path, roots: &[PathBuf], excludes: &Excludes) -> bool {
    roots.iter().any(|root| {
        path != root
            && path.starts_with(root)
            && path
                .ancestors()
                .take_while(|ancestor| ancestor != root)
                .any(|ancestor| excludes.is_excluded(ancestor))
    })
}

/// Whether a walk of `roots` would index `path` as it is on disk now.
fn still_indexed(path: &Path, roots: &[PathBuf], excludes: &Excludes) -> bool {
    if has_hidden_ancestor_dir(path) {
        return false;
    }
    let under_root = roots.iter().any(|root| {
        path != root
            && path.starts_with(root)
            && path
                .ancestors()
                .take_while(|ancestor| ancestor != root)
                .all(|ancestor| !excludes.is_excluded(ancestor))
    });
    if !under_root {
        return false;
    }
    match fs::symlink_metadata(path) {
        Ok(md) => !md.file_type().is_symlink() && !is_hidden_dir_path(path, md.is_dir()),
        Err(_) => false,
    }
}

/// Entries per batch handed from a walker thread to the caller.
const WALK_BATCH: usize = 512;
/// Batches buffered between the walker threads and the caller before the
/// threads wait, bounding memory when `on_entry` is slower than the disk.
const WALK_BACKLOG: usize = 32;
/// Most threads reading directories at once.
const MAX_WALK_THREADS: usize = 8;

/// Directories still to read, shared by the walker threads.
struct WorkQueue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

struct QueueState {
    dirs: Vec<PathBuf>,
    /// Directories a thread has taken but not finished (they may add more).
    busy: usize,
    /// The walk is over (complete, or the caller stopped it).
    closed: bool,
}

impl WorkQueue {
    fn new(root: PathBuf) -> Self {
        Self {
            state: Mutex::new(QueueState {
                dirs: vec![root],
                busy: 0,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next directory to read, waiting while other threads may still add
    /// some; `None` once the walk is over.
    fn take(&self) -> Option<PathBuf> {
        let mut state = self.lock();
        loop {
            if state.closed {
                return None;
            }
            if let Some(dir) = state.dirs.pop() {
                state.busy += 1;
                return Some(dir);
            }
            if state.busy == 0 {
                state.closed = true;
                self.ready.notify_all();
                return None;
            }
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Finish a directory taken with [`WorkQueue::take`], queueing its subdirectories.
    fn finish(&self, subdirs: &mut Vec<PathBuf>) {
        let mut state = self.lock();
        state.busy -= 1;
        let added = subdirs.len();
        state.dirs.append(subdirs);
        if added == 1 {
            self.ready.notify_one();
        } else if added > 1 || state.busy == 0 {
            self.ready.notify_all();
        }
    }

    fn close(&self) {
        self.lock().closed = true;
        self.ready.notify_all();
    }
}

/// Ends the walk when dropped, so threads never wait on a caller that is gone.
struct CloseOnDrop<'a>(&'a WorkQueue);
impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// What a walker thread needs to read one directory.
struct DirReader<'a> {
    excludes: &'a Excludes,
    fetch_metadata: bool,
}

impl DirReader<'_> {
    /// Read `dir`, sending its kept entries to `out` in batches (before any of
    /// its subdirectories are queued, so a directory is reported before its
    /// contents). Returns false once the receiver has gone away.
    ///
    /// Hidden directories and excluded entries are never queued, so every
    /// directory read has visible, non-excluded ancestors: only an entry's own
    /// name needs checking here.
    fn read(&self, dir: &Path, subdirs: &mut Vec<PathBuf>, out: &SyncSender<Vec<Walked>>) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return true;
        };
        let mut batch: Vec<Walked> = Vec::new();

        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name() else {
                continue;
            };
            let is_dir = match entry.file_type() {
                Ok(ft) => {
                    if ft.is_symlink() {
                        continue;
                    }
                    ft.is_dir()
                }
                Err(_) => match entry.metadata() {
                    Ok(md) => {
                        if md.file_type().is_symlink() {
                            continue;
                        }
                        md.is_dir()
                    }
                    Err(_) => path.is_dir(),
                },
            };

            let name_bytes = name.as_encoded_bytes();
            if is_dir && name_bytes.len() > 1 && name_bytes.starts_with(b".") {
                continue;
            }
            if self.excludes.is_child_excluded(&path, name) {
                continue;
            }

            let stamps = if self.fetch_metadata {
                let time = |t: std::io::Result<std::time::SystemTime>| {
                    t.ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_secs().cast_signed())
                };
                // Relative to the open directory, which is cheaper than a path lookup.
                entry.metadata().ok().map_or((0, 0, 0, 0), |m| {
                    (
                        m.len(),
                        time(m.modified()),
                        time(m.created()),
                        time(m.accessed()),
                    )
                })
            } else {
                (0, 0, 0, 0)
            };

            let text = if is_dir {
                let text = path.to_str().unwrap_or("").to_owned();
                subdirs.push(path);
                text
            } else {
                path.into_os_string().into_string().unwrap_or_default()
            };
            batch.push((text, is_dir, stamps));
            if batch.len() >= WALK_BATCH && out.send(std::mem::take(&mut batch)).is_err() {
                return false;
            }
        }
        batch.is_empty() || out.send(batch).is_ok()
    }
}

/// Walk `root` with several threads reading directories while the calling
/// thread feeds each entry to `on_entry`, which therefore never runs
/// concurrently with itself. Entries arrive grouped by directory, a directory
/// before its contents, but in no fixed order between directories. Returning
/// false from `on_entry` stops the walk. Returns the number of `on_entry` calls.
fn visit(
    root: &Path,
    excludes: &Excludes,
    fetch_metadata: bool,
    mut on_entry: impl FnMut(&str, bool, (u64, i64, i64, i64)) -> bool,
) -> usize {
    // Every entry's path contains `root`, so anything that hides or excludes
    // the root's own components applies to the whole walk.
    let root_has_hidden_component = root.components().any(|component| {
        let name = component.as_os_str().as_encoded_bytes();
        name.len() > 1 && name.starts_with(b".")
    });
    if root_has_hidden_component
        || excludes.paths.iter().any(|path| root.starts_with(path))
        || excludes.folders.iter().any(|p| folder_matches(root, p))
    {
        return 0;
    }

    let queue = WorkQueue::new(root.to_path_buf());
    let reader = DirReader {
        excludes,
        fetch_metadata,
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .clamp(1, MAX_WALK_THREADS);
    let mut count = 0;

    std::thread::scope(|scope| {
        let _end_walk = CloseOnDrop(&queue);
        let (sender, receiver) = sync_channel::<Vec<Walked>>(WALK_BACKLOG);
        for _ in 0..threads {
            let sender = sender.clone();
            let (queue, reader) = (&queue, &reader);
            scope.spawn(move || {
                let mut subdirs = Vec::new();
                while let Some(dir) = queue.take() {
                    let alive = reader.read(&dir, &mut subdirs, &sender);
                    queue.finish(&mut subdirs);
                    if !alive {
                        queue.close();
                        break;
                    }
                }
            });
        }
        drop(sender);

        for batch in receiver {
            for (path, is_dir, metadata) in batch {
                count += 1;
                if !on_entry(&path, is_dir, metadata) {
                    // Dropping the receiver on return unblocks threads mid-send.
                    return;
                }
            }
        }
    });

    count
}

/// Check if a path matches a folder exclude pattern like `**/node_modules`.
fn folder_matches(path: &Path, pattern: &str) -> bool {
    let normalized = folder_pattern(pattern);
    for component in path.components() {
        if let Some(s) = component.as_os_str().to_str()
            && glob_match(s, normalized)
        {
            return true;
        }
    }
    false
}

fn folder_pattern(pattern: &str) -> &str {
    pattern.strip_prefix("**/").unwrap_or(pattern)
}

/// Very small glob matcher supporting `*` and `?`, shared with the query matcher.
fn glob_match(name: &str, pattern: &str) -> bool {
    crate::matcher::glob_match_from(name.as_bytes(), pattern.as_bytes(), false, false)
}

#[cfg(test)]
mod tests;
