//! The custom filters in `toge/filters.toml`, shared by every window and search.
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use toge_core::filters::{self, FilterFile};
use toge_core::query::{ParseError, Query};

/// Identifies one version of a file; `None` if it does not exist.
pub type FileStamp = Option<(std::time::SystemTime, u64, u64)>;

pub fn file_stamp(path: &Path) -> FileStamp {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).ok()?;
    // The inode catches a file replaced within the timestamp's granularity.
    Some((metadata.modified().ok()?, metadata.len(), metadata.ino()))
}

static LOADED: Mutex<Option<(FileStamp, Arc<FilterFile>)>> = Mutex::new(None);

/// The filters as last read. Cheap enough to ask for every table cell.
pub fn current() -> Arc<FilterFile> {
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    let (_, file) = loaded.get_or_insert_with(|| {
        // Tests must not depend on the filters of whoever runs them.
        if cfg!(test) {
            (None, Arc::default())
        } else {
            read()
        }
    });
    file.clone()
}

fn read() -> (FileStamp, Arc<FilterFile>) {
    let path = filters::path();
    // Taken before reading, so a write in between is picked up next time.
    let stamp = file_stamp(&path);
    (stamp, Arc::new(FilterFile::load(&path)))
}

/// The filters as they are now, read again if the file changed. Unchanged ones
/// stay the same `Arc`, which caches rely on.
pub fn refresh() -> Arc<FilterFile> {
    let mut loaded = LOADED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((seen, file)) = &*loaded
        && *seen == file_stamp(&filters::path())
    {
        return file.clone();
    }
    loaded.insert(read()).1.clone()
}

/// Parse a search as typed, with its macros.
pub fn parse(raw: &str) -> Result<Query, ParseError> {
    filters::parse(raw, &current().filters)
}
