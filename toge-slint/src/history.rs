//! Recent searches, most recent first, one per line in `toge/history.txt`.
use std::io;
use std::path::{Path, PathBuf};

pub const LIMIT: usize = 50;

/// `$XDG_STATE_HOME/toge/history.txt`, or the same under `~/.local/state`.
pub fn path() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .filter(|dir| !dir.is_empty())
        .map_or_else(
            || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state"),
            PathBuf::from,
        )
        .join("toge/history.txt")
}

pub fn load(path: &Path) -> io::Result<Vec<String>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries: Vec<String> = Vec::new();
    for line in text.lines().map(str::trim) {
        if !line.is_empty() && !entries.iter().any(|entry| entry == line) {
            entries.push(line.to_string());
        }
    }
    entries.truncate(LIMIT);
    Ok(entries)
}

/// Move `query` to the front of the saved history. `replaces` names an entry
/// that `query` finishes typing, which is dropped. Returns whether `query` was
/// not in the history before.
pub fn record(path: &Path, query: &str, replaces: Option<&str>) -> io::Result<bool> {
    let query = query.trim();
    if query.is_empty() || query.contains(['\n', '\r']) {
        return Ok(false);
    }
    // Reading first merges entries saved by other windows.
    let mut entries = load(path)?;
    let known = entries.iter().any(|entry| entry == query);
    if entries.first().is_some_and(|entry| entry == query) {
        return Ok(false);
    }
    entries.retain(|entry| entry != query && Some(entry.as_str()) != replaces);
    entries.insert(0, query.to_string());
    entries.truncate(LIMIT);
    let mut text = entries.join("\n");
    text.push('\n');
    crate::settings::write_atomic(path, &text)?;
    Ok(!known)
}

/// A walk through the history that began from an unsaved draft.
#[derive(Default)]
pub struct Cursor {
    active: Option<Walk>,
}

struct Walk {
    draft: String,
    /// The history when the walk began, without the draft itself.
    entries: Vec<String>,
    index: usize,
}

impl Cursor {
    /// Forget the walk; the next step back starts from whatever is typed then.
    pub fn reset(&mut self) {
        self.active = None;
    }

    /// The next older query, or `None` at the oldest one.
    pub fn older(&mut self, current: &str, load: impl FnOnce() -> Vec<String>) -> Option<String> {
        if let Some(walk) = &mut self.active {
            let entry = walk.entries.get(walk.index + 1)?.clone();
            walk.index += 1;
            return Some(entry);
        }
        let mut entries = load();
        entries.retain(|entry| entry != current.trim());
        let first = entries.first()?.clone();
        self.active = Some(Walk {
            draft: current.to_string(),
            entries,
            index: 0,
        });
        Some(first)
    }

    /// The next newer query, ending with the draft the walk began from.
    pub fn newer(&mut self) -> Option<String> {
        let walk = self.active.as_mut()?;
        if let Some(index) = walk.index.checked_sub(1) {
            walk.index = index;
            return Some(walk.entries[index].clone());
        }
        self.active.take().map(|walk| walk.draft)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/toge/history.txt");
        (dir, path)
    }

    #[test]
    fn recording_dedupes_and_orders_by_recent_use() {
        let (_dir, path) = store();
        assert!(load(&path).unwrap().is_empty());
        for query in ["alpha", "beta", "  alpha ", "", "   ", "two\nlines"] {
            record(&path, query, None).unwrap();
        }
        assert_eq!(load(&path).unwrap(), ["alpha", "beta"]);
        // Case matters: `case:` queries differ by it.
        assert!(record(&path, "Alpha", None).unwrap());
        assert!(!record(&path, "beta", None).unwrap());
        assert_eq!(load(&path).unwrap(), ["beta", "Alpha", "alpha"]);
    }

    #[test]
    fn history_is_bounded_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = store();
        for index in 0..LIMIT + 5 {
            record(&path, &format!("query {index}"), None).unwrap();
        }
        let entries = load(&path).unwrap();
        assert_eq!(entries.len(), LIMIT);
        assert_eq!(entries[0], format!("query {}", LIMIT + 4));
        assert_eq!(entries[LIMIT - 1], "query 5");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(files, 1, "temporary files were left behind");
    }

    #[test]
    fn finishing_a_paused_query_replaces_its_beginning() {
        let (_dir, path) = store();
        record(&path, "old", None).unwrap();
        record(&path, "rep", None).unwrap();
        record(&path, "report", Some("rep")).unwrap();
        assert_eq!(load(&path).unwrap(), ["report", "old"]);
    }

    #[test]
    fn unreadable_history_is_reported_and_left_alone() {
        let (_dir, path) = store();
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert!(record(&path, "query", None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);
    }

    #[test]
    fn walking_back_and_forth_restores_the_draft() {
        let load = || vec!["c".to_string(), "b".into(), "a".into()];
        let mut cursor = Cursor::default();
        assert_eq!(cursor.newer(), None);
        assert_eq!(cursor.older("draft ", load).as_deref(), Some("c"));
        assert_eq!(cursor.older("c", load).as_deref(), Some("b"));
        assert_eq!(cursor.older("b", load).as_deref(), Some("a"));
        assert_eq!(cursor.older("a", load), None);
        assert_eq!(cursor.newer().as_deref(), Some("b"));
        assert_eq!(cursor.newer().as_deref(), Some("c"));
        assert_eq!(cursor.newer().as_deref(), Some("draft "));
        assert_eq!(cursor.newer(), None);
    }

    #[test]
    fn walks_skip_the_current_query_and_restart_after_a_reset() {
        let load = || vec!["b".to_string(), "a".into()];
        let mut cursor = Cursor::default();
        assert_eq!(cursor.older("b", load).as_deref(), Some("a"));
        cursor.reset();
        assert_eq!(cursor.newer(), None);
        assert_eq!(cursor.older("", load).as_deref(), Some("b"));
        assert_eq!(Cursor::default().older("x", Vec::new), None);
        assert_eq!(Cursor::default().older("x", || vec!["x".into()]), None);
    }
}
