//! `content:` searches: narrow to candidate files with the index first, then
//! read those files. The index lock is only held to look up a batch of paths
//! and to turn the matches back into IDs, never while reading files, so a long
//! scan holds up neither watcher updates nor other queries.

use crate::session::client_gone;
use crate::{IndexLock, IndexState, StreamCursor, prepare_query_ids, sort_params};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::RwLockReadGuard;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use toge_core::index::{Index, entry_id};
use toge_core::matcher::{ContentMatcher, retain_duplicates};
use toge_core::query::Query;

/// Larger files are skipped. A worker holds one file in memory at a time.
const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
/// A NUL byte this early marks a file as binary, which is skipped.
const BINARY_CHECK_LEN: u64 = 8 * 1024;
/// Files read between two looks at the index, and so between two previews.
const BATCH_FILES: usize = 1024;
const MAX_WORKERS: usize = 8;

/// The matches of a `content:` query.
pub(crate) struct ContentMatches<'a> {
    /// The lock `ids` are valid under.
    pub state: RwLockReadGuard<'a, IndexState>,
    pub ids: Vec<u32>,
    /// The index's revision and metadata revision when the candidates were
    /// chosen: later changes are not reflected in `ids`.
    pub revision: u64,
    pub metadata_revision: u64,
}

/// Run a query that has `content:` filters, returning its matches in index order
/// unless `apply_sort`. After each batch of files
/// `progress` is given the first `preview_len` matches so far, in index order.
/// Fails when `progress` does, or once `client` has hung up.
pub(crate) fn match_contents<'a>(
    index_lock: &'a IndexLock,
    query: &Query,
    index_size: bool,
    apply_sort: bool,
    client: Option<&UnixStream>,
    preview_len: usize,
    progress: &mut dyn FnMut(&Index, &[u32]) -> io::Result<()>,
) -> io::Result<ContentMatches<'a>> {
    let matcher = ContentMatcher::new(query);
    'rebuilt: loop {
        // With `dupe:` or `sizedupe:` this already drops files that no other
        // candidate resembles; what the scan leaves is compared again below.
        let (state, ids) = prepare_query_ids(index_lock, query, index_size, false);
        let revision = state.index.revision();
        let metadata_revision = state.index.metadata_revision();
        let mut epoch = state.index.epoch();
        let mut count = state.index.count();
        drop(state);

        let mut candidates = StreamCursor::Ids { ids, next: 0 };
        // Kept as paths, since IDs change while the lock is released.
        let mut matched: Vec<String> = Vec::new();
        loop {
            let state = index_lock.read();
            let index = &state.index;
            if index.epoch() != epoch {
                let Some(removals) = index.removals_since(epoch) else {
                    continue 'rebuilt;
                };
                let remap = Index::renumbering(removals, entry_id(count));
                candidates.renumber(&remap, index.count());
                epoch = index.epoch();
            }
            count = index.count();
            let shown: Vec<u32> = matched
                .iter()
                .filter_map(|path| index.id_by_path(path))
                .take(preview_len)
                .collect();
            progress(index, &shown)?;
            let batch: Vec<String> = std::iter::from_fn(|| candidates.pop())
                .take(BATCH_FILES)
                .map(|id| index.entry(id).path())
                .collect();
            drop(state);
            if batch.is_empty() {
                break;
            }
            matched.extend(scan(batch, &matcher, client)?);
        }

        let state = index_lock.read();
        let index = &state.index;
        let mut ids: Vec<u32> = matched
            .iter()
            .filter_map(|path| index.id_by_path(path))
            .collect();
        drop(matched);
        ids.sort_unstable();
        retain_duplicates(index, query, &mut ids);
        if apply_sort {
            let (key, ascending) = sort_params(query.sort);
            (state.orders.lock().unwrap()).sort(index, &mut ids, key, ascending);
        }
        return Ok(ContentMatches {
            state,
            ids,
            revision,
            metadata_revision,
        });
    }
}

/// The files among `paths` whose contents match, in the same order.
fn scan(
    paths: Vec<String>,
    matcher: &ContentMatcher,
    client: Option<&UnixStream>,
) -> io::Result<Vec<String>> {
    let next = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let work = || {
        let mut found = Vec::new();
        let mut buffer = Vec::new();
        while !cancelled.load(Ordering::Relaxed) {
            let position = next.fetch_add(1, Ordering::Relaxed);
            let Some(path) = paths.get(position) else {
                break;
            };
            if client.is_some_and(client_gone) {
                cancelled.store(true, Ordering::Relaxed);
                break;
            }
            // Files that cannot be read do not match.
            if read_text(Path::new(path), &mut buffer).unwrap_or(false) && matcher.matches(&buffer)
            {
                found.push(position);
            }
        }
        found
    };
    let workers = thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_WORKERS)
        .min(paths.len());
    let mut found = thread::scope(|scope| {
        // This thread is one of the workers. If the system refuses more
        // threads, the ones there are do all the work.
        let others: Vec<_> = (1..workers)
            .map_while(|_| thread::Builder::new().spawn_scoped(scope, work).ok())
            .collect();
        let mut found = work();
        for other in others {
            found.extend(other.join().expect("content worker panicked"));
        }
        found
    });
    if cancelled.into_inner() {
        return Err(io::Error::other("superseded"));
    }
    found.sort_unstable();
    let mut paths = paths;
    Ok(found
        .into_iter()
        .map(|position| std::mem::take(&mut paths[position]))
        .collect())
}

/// Read the file at `path` into `buffer`. Returns false if it should not be
/// searched: anything but a regular file, too large, or binary. Symbolic links
/// are not followed, so a scan never leaves the indexed folders; a target
/// inside them is indexed itself.
fn read_text(path: &Path, buffer: &mut Vec<u8>) -> io::Result<bool> {
    buffer.clear();
    let searchable =
        |metadata: &fs::Metadata| metadata.is_file() && metadata.len() <= MAX_FILE_SIZE;
    // Checked before opening, since opening a device can have side effects, and
    // on the open file, in case it was replaced in between.
    if !searchable(&fs::symlink_metadata(path)?) {
        return Ok(false);
    }
    let file = open(path)?;
    if !searchable(&file.metadata()?) {
        return Ok(false);
    }
    (&file).take(BINARY_CHECK_LEN).read_to_end(buffer)?;
    if buffer.contains(&0) {
        return Ok(false);
    }
    // The limit also holds for a file that grows while it is read.
    (&file)
        .take(MAX_FILE_SIZE - BINARY_CHECK_LEN)
        .read_to_end(buffer)?;
    Ok(true)
}

fn open(path: &Path) -> io::Result<File> {
    let open = |flags| {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | flags)
            .open(path)
    };
    // Searching should not make every file look recently used to `da:`. Only a
    // file's owner may ask for that.
    open(libc::O_NOATIME).or_else(|error| {
        if error.raw_os_error() == Some(libc::EPERM) {
            open(0)
        } else {
            Err(error)
        }
    })
}

#[cfg(test)]
mod tests;
