//! The custom filters in `toge/filters.toml`, shared by every window and search.
use std::path::Path;
use std::sync::Arc;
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

type Loaded = Option<(FileStamp, Arc<FilterFile>)>;

#[cfg(not(test))]
pub use toge_core::filters::path;

#[cfg(not(test))]
fn with_loaded<T>(work: impl FnOnce(&mut Loaded) -> T) -> T {
    use std::sync::{Mutex, PoisonError};
    static LOADED: Mutex<Loaded> = Mutex::new(None);
    work(&mut LOADED.lock().unwrap_or_else(PoisonError::into_inner))
}

#[cfg(test)]
pub use testing::{path, with_loaded};

/// The filters as last read. Cheap enough to ask for every table cell.
pub fn current() -> Arc<FilterFile> {
    with_loaded(|loaded| loaded.get_or_insert_with(read).1.clone())
}

fn read() -> (FileStamp, Arc<FilterFile>) {
    let path = path();
    // Taken before reading, so a write in between is picked up next time.
    let stamp = file_stamp(&path);
    (stamp, Arc::new(FilterFile::load(&path)))
}

/// The filters as they are now, read again if the file changed. Unchanged ones
/// stay the same `Arc`, which caches rely on. Windows must hear of a change, so
/// use [`crate::windows::refresh_filters`] instead.
pub fn refresh() -> Arc<FilterFile> {
    with_loaded(|loaded| {
        if let Some((seen, file)) = &*loaded
            && *seen == file_stamp(&path())
        {
            return file.clone();
        }
        loaded.insert(read()).1.clone()
    })
}

/// Parse a search as typed, with its macros.
pub fn parse(raw: &str) -> Result<Query, ParseError> {
    filters::parse(raw, &current().filters)
}

/// Tests must not depend on the filters of whoever runs them, nor on each other.
#[cfg(test)]
pub mod testing {
    use super::Loaded;
    use std::cell::RefCell;
    use std::path::PathBuf;
    use toge_core::filters::format_toml_string;

    thread_local! {
        static LOADED: RefCell<Loaded> = const { RefCell::new(None) };
        static PATH: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub fn path() -> PathBuf {
        PATH.with_borrow(Clone::clone)
            .unwrap_or_else(|| "/nonexistent/filters.toml".into())
    }

    pub fn with_loaded<T>(work: impl FnOnce(&mut Loaded) -> T) -> T {
        LOADED.with_borrow_mut(work)
    }

    /// This test's own filters file, until it is dropped.
    pub struct Store(tempfile::TempDir);

    impl Store {
        /// `filters` are pairs of a name and a macro, which may be empty, and a query.
        pub fn new(filters: &[(&str, &str, &str)]) -> Self {
            let store = Self(tempfile::tempdir().unwrap());
            PATH.set(Some(store.0.path().join("filters.toml")));
            store.write(filters);
            super::refresh();
            store
        }

        /// Replace the file, as another program would.
        pub fn write(&self, filters: &[(&str, &str, &str)]) {
            use std::fmt::Write;
            let mut text = String::new();
            for (name, macro_name, query) in filters {
                let [name, macro_name, query] =
                    [name, macro_name, query].map(|t| format_toml_string(t));
                let _ = writeln!(
                    text,
                    "[[filter]]\nname = {name}\nmacro_name = {macro_name}\nquery = {query}"
                );
            }
            let new = self.0.path().join("new");
            std::fs::write(&new, text).unwrap();
            std::fs::rename(new, path()).unwrap();
        }
    }

    impl Drop for Store {
        fn drop(&mut self) {
            PATH.set(None);
            LOADED.set(None);
        }
    }
}
