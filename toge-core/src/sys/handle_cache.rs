//! Bounded cache of resolved fanotify directory handles.
//!
//! Every directory-entry event carries the parent directory as a file handle.
//! Resolving one costs an `open_by_handle_at` plus a `readlink` of
//! `/proc/self/fd/N`, and a burst of writes in one directory resolves the same
//! handle over and over. The cache maps `(fsid, handle type, handle bytes)` to
//! the resolved path, evicting the least recently used entries when full.
//!
//! A cached path goes stale when its directory, or any ancestor, is renamed or
//! deleted; the watcher calls [`DirHandleCache::invalidate`] for directory
//! delete/move events and [`DirHandleCache::clear`] after a queue overflow,
//! when such events may have been lost.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

/// Largest file handle the kernel hands out (`MAX_HANDLE_SZ`).
pub(crate) const MAX_HANDLE_BYTES: usize = 128;

/// Directories remembered at once (about 300 bytes each).
pub(crate) const DIR_CACHE_CAPACITY: usize = 1024;

/// A directory's identity as fanotify reports it. Built on the stack, so a
/// lookup does not allocate.
#[derive(Clone, Copy)]
pub(crate) struct HandleKey {
    fsid: [u8; 8],
    handle_type: i32,
    len: u8,
    bytes: [u8; MAX_HANDLE_BYTES],
}

impl HandleKey {
    /// `None` for handles longer than the kernel maximum.
    pub(crate) fn new(fsid: [u8; 8], handle_type: i32, handle: &[u8]) -> Option<Self> {
        let len = u8::try_from(handle.len())
            .ok()
            .filter(|&len| usize::from(len) <= MAX_HANDLE_BYTES)?;
        let mut bytes = [0; MAX_HANDLE_BYTES];
        bytes[..handle.len()].copy_from_slice(handle);
        Some(Self {
            fsid,
            handle_type,
            len,
            bytes,
        })
    }

    pub(crate) fn handle(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }

    pub(crate) fn handle_type(&self) -> i32 {
        self.handle_type
    }
}

impl PartialEq for HandleKey {
    fn eq(&self, other: &Self) -> bool {
        self.fsid == other.fsid
            && self.handle_type == other.handle_type
            && self.handle() == other.handle()
    }
}

impl Eq for HandleKey {}

impl Hash for HandleKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.fsid.hash(state);
        self.handle_type.hash(state);
        self.handle().hash(state);
    }
}

struct CachedDir {
    path: PathBuf,
    /// Tick of the last lookup or insert, for LRU eviction.
    used: u64,
}

pub(crate) struct DirHandleCache {
    capacity: usize,
    entries: HashMap<HandleKey, CachedDir>,
    tick: u64,
}

impl DirHandleCache {
    pub(crate) fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            entries: HashMap::with_capacity(capacity.max(1)),
            tick: 0,
        }
    }

    /// The cached path of `key`, marking it recently used.
    pub(crate) fn get(&mut self, key: &HandleKey) -> Option<&Path> {
        self.tick += 1;
        let entry = self.entries.get_mut(key)?;
        entry.used = self.tick;
        Some(&entry.path)
    }

    pub(crate) fn insert(&mut self, key: HandleKey, path: PathBuf) {
        self.tick += 1;
        if self.entries.len() >= self.capacity && !self.entries.contains_key(&key) {
            self.evict();
        }
        self.entries.insert(
            key,
            CachedDir {
                path,
                used: self.tick,
            },
        );
    }

    /// Drop the least recently used quarter of the entries (at least one),
    /// so eviction cost is amortized over many inserts.
    fn evict(&mut self) {
        let mut ticks: Vec<u64> = self.entries.values().map(|entry| entry.used).collect();
        let drop_count = (self.capacity / 4).clamp(1, ticks.len());
        let (_, &mut threshold, _) = ticks.select_nth_unstable(drop_count - 1);
        self.entries.retain(|_, entry| entry.used > threshold);
    }

    /// Forget `path` and every directory below it: they were renamed or
    /// deleted, so their cached paths no longer hold.
    pub(crate) fn invalidate(&mut self, path: &Path) {
        self.entries
            .retain(|_, entry| !entry.path.starts_with(path));
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fs: u8, handle: &[u8]) -> HandleKey {
        HandleKey::new([fs; 8], 1, handle).unwrap()
    }

    #[test]
    fn repeated_lookups_hit_and_keys_compare_whole_identity() {
        let mut cache = DirHandleCache::new(8);
        assert!(cache.get(&key(1, b"abc")).is_none());
        cache.insert(key(1, b"abc"), PathBuf::from("/data/a"));
        for _ in 0..3 {
            assert_eq!(cache.get(&key(1, b"abc")), Some(Path::new("/data/a")));
        }
        // Another filesystem, handle type or length is another directory.
        assert!(cache.get(&key(2, b"abc")).is_none());
        assert!(
            cache
                .get(&HandleKey::new([1; 8], 2, b"abc").unwrap())
                .is_none()
        );
        assert!(cache.get(&key(1, b"abcd")).is_none());
        assert!(cache.get(&key(1, b"ab")).is_none());
        assert!(HandleKey::new([0; 8], 1, &[0; MAX_HANDLE_BYTES + 1]).is_none());
    }

    #[test]
    fn full_cache_evicts_least_recently_used_entries() {
        let mut cache = DirHandleCache::new(4);
        for i in 0..4_u8 {
            cache.insert(key(1, &[i]), PathBuf::from(format!("/d{i}")));
        }
        // Touch every entry but the first, then overflow the cache.
        for i in 1..4_u8 {
            assert!(cache.get(&key(1, &[i])).is_some());
        }
        cache.insert(key(1, &[9]), PathBuf::from("/d9"));
        assert!(cache.len() <= 4);
        assert!(cache.get(&key(1, &[0])).is_none(), "LRU entry survived");
        for i in [1, 2, 3, 9_u8] {
            assert!(cache.get(&key(1, &[i])).is_some(), "lost /d{i}");
        }
        // Re-inserting a present key never evicts.
        cache.insert(key(1, &[9]), PathBuf::from("/d9-renamed"));
        assert_eq!(cache.len(), 4);
        assert_eq!(cache.get(&key(1, &[9])), Some(Path::new("/d9-renamed")));
    }

    #[test]
    fn invalidation_drops_moved_directories_and_their_descendants() {
        let mut cache = DirHandleCache::new(16);
        cache.insert(key(1, b"p"), PathBuf::from("/home/u/project"));
        cache.insert(key(1, b"s"), PathBuf::from("/home/u/project/src"));
        cache.insert(key(1, b"q"), PathBuf::from("/home/u/project-old"));
        cache.insert(key(1, b"h"), PathBuf::from("/home/u"));
        cache.invalidate(Path::new("/home/u/project"));
        assert!(cache.get(&key(1, b"p")).is_none());
        assert!(cache.get(&key(1, b"s")).is_none());
        // Component-wise: a sibling sharing the text prefix stays.
        assert!(cache.get(&key(1, b"q")).is_some());
        assert!(cache.get(&key(1, b"h")).is_some());
        cache.clear();
        assert_eq!(cache.len(), 0);
    }

    #[test]
    fn invalidation_handles_non_utf8_directory_basenames() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        let mut cache = DirHandleCache::new(16);
        let parent = PathBuf::from("/home/u");
        let raw_dir = parent.join(OsStr::from_bytes(b"bad\xffdir"));
        let raw_child = raw_dir.join("sub");
        let sibling = parent.join("keep");
        cache.insert(key(1, b"bad"), raw_dir.clone());
        cache.insert(key(1, b"sub"), raw_child);
        cache.insert(key(1, b"ok"), sibling);

        cache.invalidate(&raw_dir);
        assert!(cache.get(&key(1, b"bad")).is_none());
        assert!(cache.get(&key(1, b"sub")).is_none());
        assert!(cache.get(&key(1, b"ok")).is_some());
    }
}
