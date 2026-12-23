//! Small in-memory cache of finished previews, so returning to a file is instant.
use super::{Kind, Preview, Request, fs, is_themed, kind};
use std::collections::VecDeque;
use std::os::unix::fs::MetadataExt;
use std::time::SystemTime;

const MAX_ENTRIES: usize = 24;
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Identifies one version of a file. The inode and change time catch a file that
/// was replaced by one with the same size and a preserved modification time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Stamp {
    modified: SystemTime,
    size: u64,
    device: u64,
    inode: u64,
    /// Seconds and nanoseconds.
    changed: (i64, i64),
}

impl Stamp {
    /// `None` when the filesystem records no modification time.
    pub(super) fn new(metadata: &fs::Metadata) -> Option<Self> {
        Some(Self {
            modified: metadata.modified().ok()?,
            size: metadata.len(),
            device: metadata.dev(),
            inode: metadata.ino(),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Key {
    path: String,
    stamp: Stamp,
    folder: bool,
    page: u32,
    width: u32,
    dark: bool,
}

impl Key {
    /// Reads the file's current state. `None` means the file cannot be cached.
    pub(super) fn new(request: &Request) -> Option<Self> {
        let metadata = fs::metadata(&request.path).ok()?;
        let folder = metadata.is_dir();
        if !folder && (!metadata.is_file() || kind(&request.path) == Kind::Video) {
            return None;
        }
        let paged = !folder && kind(&request.path) == Kind::Pdf;
        Some(Self {
            path: request.path.clone(),
            stamp: Stamp::new(&metadata)?,
            folder,
            // Ignore inputs that do not change the result, so that resizing the
            // pane or switching themes keeps images, folders and archives cached.
            page: if paged { request.page } else { 1 },
            width: if paged { request.width } else { 0 },
            dark: request.dark && !folder && is_themed(&request.path),
        })
    }

    pub(super) fn is_folder(&self) -> bool {
        self.folder
    }
}

struct Entry {
    key: Key,
    preview: Preview,
    bytes: usize,
}

pub(super) struct PreviewCache {
    /// Most recently used first.
    entries: VecDeque<Entry>,
    max_entries: usize,
    max_bytes: usize,
}

impl Default for PreviewCache {
    fn default() -> Self {
        Self::with_limits(MAX_ENTRIES, MAX_BYTES)
    }
}

impl PreviewCache {
    fn with_limits(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries,
            max_bytes,
        }
    }

    /// Looks up the request and drops results made from an older version of the file.
    pub(super) fn find(&mut self, path: &str, key: Option<&Key>) -> Option<Preview> {
        self.entries.retain(|entry| {
            entry.key.path != path || key.is_some_and(|key| key.stamp == entry.key.stamp)
        });
        let index = self
            .entries
            .iter()
            .position(|entry| Some(&entry.key) == key)?;
        let entry = self.entries.remove(index)?;
        let preview = entry.preview.clone();
        self.entries.push_front(entry);
        Some(preview)
    }

    pub(super) fn insert(&mut self, key: Key, preview: Preview) {
        self.entries.retain(|entry| entry.key != key);
        let bytes = preview.memory();
        if bytes > self.max_bytes {
            return;
        }
        self.entries.push_front(Entry {
            key,
            preview,
            bytes,
        });
        while self.entries.len() > self.max_entries || self.bytes() > self.max_bytes {
            self.entries.pop_back();
        }
    }

    fn bytes(&self) -> usize {
        self.entries.iter().map(|entry| entry.bytes).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::{Path, Pixels};
    use std::time::Duration;

    fn request(path: &Path) -> Request {
        Request {
            path: path.to_string_lossy().into_owned(),
            page: 1,
            serial: 1,
            width: 300,
            dark: false,
            preserve_wrap: false,
        }
    }

    fn image(width: u32, height: u32) -> Preview {
        Preview::Image {
            pixels: Pixels::new(width, height),
            details: String::new(),
        }
    }

    fn find(cache: &mut PreviewCache, request: &Request) -> bool {
        let key = Key::new(request);
        cache.find(&request.path, key.as_ref()).is_some()
    }

    #[test]
    fn hits_until_the_file_changes_or_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.png");
        fs::write(&path, b"one").unwrap();
        let request = request(&path);
        let mut cache = PreviewCache::default();
        let store = |cache: &mut PreviewCache| {
            cache.insert(Key::new(&request).unwrap(), image(2, 2));
        };
        assert!(!find(&mut cache, &request));
        store(&mut cache);
        assert!(find(&mut cache, &request));

        // Same size, new modification time.
        let file = fs::File::options().write(true).open(&path).unwrap();
        let modified = file.metadata().unwrap().modified().unwrap();
        file.set_modified(modified + Duration::from_secs(5))
            .unwrap();
        assert!(!find(&mut cache, &request));
        assert!(cache.entries.is_empty(), "stale entries free their memory");

        // Same modification time, new size.
        store(&mut cache);
        fs::write(&path, b"longer").unwrap();
        file.set_modified(modified + Duration::from_secs(5))
            .unwrap();
        assert!(!find(&mut cache, &request));

        store(&mut cache);
        fs::remove_file(&path).unwrap();
        assert!(!find(&mut cache, &request));
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn an_atomic_replacement_with_the_same_size_and_time_misses() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.png");
        fs::write(&path, b"old").unwrap();
        let request = request(&path);
        let mut cache = PreviewCache::default();
        cache.insert(Key::new(&request).unwrap(), image(2, 2));
        assert!(find(&mut cache, &request));

        let before = fs::metadata(&path).unwrap();
        let replacement = dir.path().join("replacement");
        fs::write(&replacement, b"new").unwrap();
        let file = fs::File::options().write(true).open(&replacement).unwrap();
        file.set_modified(before.modified().unwrap()).unwrap();
        fs::rename(&replacement, &path).unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!(
            (after.len(), after.modified().unwrap()),
            (before.len(), before.modified().unwrap())
        );
        // The PDF page cache compares the same stamps.
        assert_ne!(Stamp::new(&before), Stamp::new(&after));
        assert!(!find(&mut cache, &request));
        assert!(cache.entries.is_empty());
    }

    #[test]
    fn evicts_least_recently_used_by_count_and_by_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let requests = ["a.png", "b.png", "c.png"].map(|name| {
            let path = dir.path().join(name);
            fs::write(&path, name).unwrap();
            request(&path)
        });
        for mut cache in [
            PreviewCache::with_limits(2, usize::MAX),
            // Each 10 × 10 image takes 400 bytes.
            PreviewCache::with_limits(24, 900),
        ] {
            cache.insert(Key::new(&requests[0]).unwrap(), image(10, 10));
            cache.insert(Key::new(&requests[1]).unwrap(), image(10, 10));
            assert!(find(&mut cache, &requests[0]), "makes b the oldest");
            cache.insert(Key::new(&requests[2]).unwrap(), image(10, 10));
            assert!(find(&mut cache, &requests[0]));
            assert!(!find(&mut cache, &requests[1]));
            assert!(find(&mut cache, &requests[2]));
        }
        let mut cache = PreviewCache::with_limits(24, 900);
        cache.insert(Key::new(&requests[0]).unwrap(), image(10, 10));
        cache.insert(Key::new(&requests[1]).unwrap(), image(100, 100));
        assert!(find(&mut cache, &requests[0]));
        assert!(!find(&mut cache, &requests[1]), "larger than the budget");
    }

    #[test]
    fn key_follows_only_inputs_that_change_the_result() {
        let dir = tempfile::tempdir().unwrap();
        let key = |name: &str, page, width, dark| {
            let path = dir.path().join(name);
            if !path.exists() {
                fs::write(&path, name).unwrap();
            }
            Key::new(&Request {
                page,
                width,
                dark,
                ..request(&path)
            })
            .unwrap()
        };
        assert_eq!(key("a.png", 1, 300, false), key("a.png", 1, 500, true));
        assert_ne!(key("a.rs", 1, 300, false), key("a.rs", 1, 300, true));
        assert_eq!(key("a.rs", 1, 300, false), key("a.rs", 1, 500, false));
        assert_ne!(key("a.pdf", 1, 300, false), key("a.pdf", 2, 300, false));
        assert_ne!(key("a.pdf", 1, 300, false), key("a.pdf", 1, 500, false));
    }
}
