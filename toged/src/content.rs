//! Searches that depend on what is in files, which the index does not hold:
//! `content:`, and media filters such as `width:` or `artist:`. Narrow to candidate
//! files with the index first, then read those files, or only the headers of media
//! files. The index lock is only held to look up a batch of paths
//! and to turn the matches back into IDs, never while reading files, so a long
//! scan holds up neither watcher updates nor other queries.
//!
//! The daemon may hold capabilities that let it read any file. Files are only
//! read on worker threads that have given those up, so a search finds nothing
//! its user could not read, and never through a symbolic link below a root.

use crate::session::client_gone;
use crate::{IndexLock, IndexState, StreamCursor, prepare_query_ids, sort_params};
use std::ffi::{CString, OsStr};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::sync::RwLockReadGuard;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use toge_core::index::{Index, entry_id};
use toge_core::matcher::{ContentMatcher, retain_duplicates};
use toge_core::media::{self, MediaMatcher};
use toge_core::query::Query;

/// Larger files are not searched for text. A worker holds one file in memory at a time.
const MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;
/// A NUL byte this early marks a file as binary, which is skipped.
const BINARY_CHECK_LEN: u64 = 8 * 1024;
/// Files read between two looks at the index, and so between two previews.
const BATCH_FILES: usize = 1024;
const MAX_WORKERS: usize = 8;

/// What a query asks of files.
struct FileMatcher {
    content: Option<ContentMatcher>,
    media: Option<MediaMatcher>,
}

impl FileMatcher {
    fn new(query: &Query) -> Self {
        Self {
            content: query.filters_content().then(|| ContentMatcher::new(query)),
            media: query.filters_media().then(|| MediaMatcher::new(query)),
        }
    }

    /// Whether an entry that passed all other filters matches, if its type tells.
    fn decide_unread(&self, extension: &str, is_dir: bool) -> Option<bool> {
        let media = (self.media.as_ref())
            .map_or(Some(true), |media| media.decide_unread(extension, is_dir));
        if media == Some(false) {
            return Some(false);
        }
        if self.content.is_some() {
            return None;
        }
        media
    }

    /// Whether the file at `path` matches. One that cannot be read holds neither
    /// text nor metadata. `buffer` is reused between files.
    fn matches(&self, roots: &[PathBuf], path: &Path, buffer: &mut Vec<u8>) -> bool {
        let ext = path.extension().and_then(|ext| ext.to_str()).unwrap_or("");
        self.media.as_ref().is_none_or(|matcher| {
            if let Some(decided) = matcher.decide_unread(ext, false) {
                return decided;
            }
            let allowed = media::Fields::of_extension(ext);
            let wanted = matcher.wanted().intersect(allowed);
            let mut info = open_regular(roots, path, u64::MAX)
                .ok()
                .flatten()
                .map(|file| media::read(file, wanted))
                .unwrap_or_default();
            info.mask(allowed);
            matcher.matches(&info)
        }) && self.content.as_ref().is_none_or(|matcher| {
            read_text(roots, path, buffer).unwrap_or(false) && matcher.matches(buffer)
        })
    }
}

/// The matches of a query that reads files.
pub(crate) struct ContentMatches<'a> {
    /// The lock `ids` are valid under.
    pub state: RwLockReadGuard<'a, IndexState>,
    pub ids: Vec<u32>,
    /// The index's revision, metadata revision and activity revision when the
    /// candidates were chosen: later changes are not reflected in `ids`.
    pub revision: u64,
    pub metadata_revision: u64,
    pub activity_revision: u64,
}

/// Run a query that [reads files](Query::reads_files), returning its matches in
/// index order unless `apply_sort`. After each batch of files
/// `progress` is given the first `preview_len` matches so far, in index order.
/// Fails when `progress` does, once `client` has hung up, or if no thread
/// without capabilities can be had to read files on.
pub(crate) fn match_contents<'a>(
    index_lock: &'a IndexLock,
    query: &Query,
    index_size: bool,
    apply_sort: bool,
    client: Option<&UnixStream>,
    preview_len: usize,
    progress: &mut dyn FnMut(&Index, &[u32]) -> io::Result<()>,
) -> io::Result<ContentMatches<'a>> {
    let matcher = FileMatcher::new(query);
    'rebuilt: loop {
        // With `dupe:` or `sizedupe:` this already drops files that no other
        // candidate resembles; what the scan leaves is compared again below.
        let (state, ids) = prepare_query_ids(index_lock, query, index_size, false);
        let revision = state.index.revision();
        let metadata_revision = state.index.metadata_revision();
        let activity_revision = state.index.activity_revision();
        let mut epoch = state.index.epoch();
        let mut count = state.index.count();
        // `!width:>1920` holds for all the files that are not images. There can be
        // millions, so they are neither opened nor kept as paths.
        let mut accepted = Vec::new();
        let mut unread = ids;
        unread.retain(|&id| {
            let entry = state.index.entry(id);
            let decided = matcher.decide_unread(entry.extension(), entry.is_dir);
            if decided == Some(true) {
                accepted.push(id);
            }
            decided.is_none()
        });
        drop(state);

        let mut candidates = StreamCursor::Ids {
            ids: unread,
            next: 0,
        };
        // Kept as paths, since IDs change while the lock is released.
        let mut matched: Vec<String> = Vec::new();
        let state = loop {
            let state = index_lock.read();
            let index = &state.index;
            if index.epoch() != epoch {
                let Some(removals) = index.removals_since(epoch) else {
                    continue 'rebuilt;
                };
                let remap = Index::renumbering(removals, entry_id(count));
                candidates.renumber(&remap, index.count());
                accepted = (accepted.into_iter())
                    .filter_map(|id| remap.get(&id).copied().unwrap_or(Some(id)))
                    .collect();
                epoch = index.epoch();
            }
            count = index.count();
            let mut shown: Vec<u32> = matched
                .iter()
                .filter_map(|path| index.id_by_path(path))
                .take(preview_len)
                .collect();
            if !accepted.is_empty() {
                shown.extend(accepted.iter().take(preview_len));
                shown.sort_unstable();
                shown.truncate(preview_len);
            }
            progress(index, &shown)?;
            let batch: Vec<String> = std::iter::from_fn(|| candidates.pop())
                .take(BATCH_FILES)
                .map(|id| index.entry(id).path())
                .collect();
            if batch.is_empty() {
                break state;
            }
            drop(state);
            matched.extend(scan(batch, &index_lock.roots, &matcher, client)?);
        };

        let index = &state.index;
        let mut ids = accepted;
        ids.extend(matched.iter().filter_map(|path| index.id_by_path(path)));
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
            activity_revision,
        });
    }
}

/// The files among `paths` that match, in the same order.
fn scan(
    paths: Vec<String>,
    roots: &[PathBuf],
    matcher: &FileMatcher,
    client: Option<&UnixStream>,
) -> io::Result<Vec<String>> {
    let next = AtomicUsize::new(0);
    let cancelled = AtomicBool::new(false);
    let work = || -> io::Result<Vec<usize>> {
        if let Err(error) = drop_capabilities() {
            cancelled.store(true, Ordering::Relaxed);
            return Err(io::Error::new(
                error.kind(),
                format!("cannot drop privileges to read files: {error}"),
            ));
        }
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
            if matcher.matches(roots, Path::new(path), &mut buffer) {
                found.push(position);
            }
        }
        Ok(found)
    };
    let workers = thread::available_parallelism()
        .map_or(1, std::num::NonZero::get)
        .min(MAX_WORKERS)
        .min(paths.len());
    let mut found = thread::scope(|scope| {
        // This thread keeps its capabilities, so it must not read files itself.
        // If the system refuses more threads, the ones there are do all the work.
        let mut threads = Vec::with_capacity(workers);
        for _ in 0..workers {
            match thread::Builder::new().spawn_scoped(scope, work) {
                Ok(thread) => threads.push(thread),
                Err(error) if threads.is_empty() => return Err(error),
                Err(_) => break,
            }
        }
        let mut found = Vec::new();
        for thread in threads {
            found.extend(thread.join().expect("content worker panicked")?);
        }
        Ok(found)
    })?;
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

/// Give up all capabilities of the calling thread, for good. Linux tracks them
/// per thread, so the watcher and other threads keep theirs.
fn drop_capabilities() -> io::Result<()> {
    /// `_LINUX_CAPABILITY_VERSION_3`: 64-bit sets, as two [`Data`] halves.
    const VERSION_3: u32 = 0x2008_0522;
    #[repr(C)]
    struct Header {
        version: u32,
        pid: libc::c_int,
    }
    #[repr(C)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    // PID 0 is the calling thread.
    let mut header = Header {
        version: VERSION_3,
        pid: 0,
    };
    let data = [const {
        Data {
            effective: 0,
            permitted: 0,
            inheritable: 0,
        }
    }; 2];
    // SAFETY: both pointers are to live values laid out as the kernel's
    // `__user_cap_header_struct` and, for version 3, two `__user_cap_data_struct`.
    let result = unsafe { libc::syscall(libc::SYS_capset, &raw mut header, data.as_ptr()) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Read the file at `path` into `buffer`. Returns false if it should not be
/// searched: anything but a regular file, too large, or binary.
fn read_text(roots: &[PathBuf], path: &Path, buffer: &mut Vec<u8>) -> io::Result<bool> {
    buffer.clear();
    let Some(file) = open_regular(roots, path, MAX_FILE_SIZE)? else {
        return Ok(false);
    };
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

/// Open the file at `path` unless it is anything but a regular file of at most
/// `max_size` bytes. Symbolic links are not followed, so a scan never leaves
/// `roots`; a target inside them is indexed itself.
fn open_regular(roots: &[PathBuf], path: &Path, max_size: u64) -> io::Result<Option<File>> {
    let readable = |metadata: &fs::Metadata| metadata.is_file() && metadata.len() <= max_size;
    let (dir, name) = open_parent(roots, path)?;
    // Checked before opening, since opening a device can have side effects, and
    // on the open file, in case it was replaced in between.
    if !readable(&open_at(&dir, name, libc::O_PATH)?.metadata()?) {
        return Ok(None);
    }
    let file = open_file(&dir, name)?;
    Ok(readable(&file.metadata()?).then_some(file))
}

/// Open the directory holding `path`, one component at a time from the innermost
/// of `roots` above it, and return it with the file's name. Only the root itself
/// may be reached through symbolic links, as it is what the user configured.
fn open_parent<'a>(roots: &[PathBuf], path: &'a Path) -> io::Result<(File, &'a OsStr)> {
    let outside = || io::Error::new(io::ErrorKind::InvalidInput, "not below an indexed folder");
    let (root, below) = roots
        .iter()
        .filter_map(|root| Some((root, path.strip_prefix(root).ok()?)))
        .min_by_key(|(_, below)| below.components().count())
        .ok_or_else(outside)?;
    let mut names = below.components().map(|component| match component {
        Component::Normal(name) => Ok(name),
        _ => Err(outside()),
    });
    let mut name = names.next().ok_or_else(outside)??;
    // `O_PATH` asks for no more than the search permission a plain open needs.
    let mut dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open(root)?;
    for next in names {
        dir = open_at(&dir, name, libc::O_PATH | libc::O_DIRECTORY)?;
        name = next?;
    }
    Ok((dir, name))
}

fn open_file(dir: &File, name: &OsStr) -> io::Result<File> {
    let flags = libc::O_RDONLY | libc::O_NONBLOCK;
    // Searching should not make every file look recently used to `da:`. Only a
    // file's owner may ask for that.
    open_at(dir, name, flags | libc::O_NOATIME).or_else(|error| {
        if error.raw_os_error() == Some(libc::EPERM) {
            open_at(dir, name, flags)
        } else {
            Err(error)
        }
    })
}

/// Open `name`, a single path component, in `dir` without following it if it is
/// a symbolic link.
fn open_at(dir: &File, name: &OsStr, flags: libc::c_int) -> io::Result<File> {
    let name = CString::new(name.as_bytes())?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    loop {
        // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated string.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd >= 0 {
            // SAFETY: `openat` returned a new descriptor that nothing else owns.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(test)]
mod tests;
