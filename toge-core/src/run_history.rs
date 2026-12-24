//! How often files and folders were opened, kept across restarts.
//!
//! Stored as one `count<TAB>last_run<TAB>path` line per entry. Backslashes, tabs
//! and line breaks in paths are escaped with a backslash. Lines that make no
//! sense are skipped, so a damaged file loses only those.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// The desktop client's preferences, beside `filters.toml`.
pub const PREFERENCES_FILE_NAME: &str = "slint-ui.toml";

/// Whether the desktop client's preferences at `path` allow counting what is
/// opened. Counting is on unless it was turned off in Options.
pub fn enabled(path: &Path) -> bool {
    let Ok(text) = fs::read_to_string(path) else {
        return true;
    };
    text.lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| key.trim() == "run_history_enabled")
        .filter_map(|(_, value)| value.split('#').next()?.trim().parse().ok())
        .next_back()
        .unwrap_or(true)
}

/// Name of the file in Toge's state directory.
pub const FILE_NAME: &str = "run-history.tsv";
/// Entries kept. Beyond this, the least used are forgotten, oldest first.
pub const MAX_ENTRIES: usize = 5000;

/// Keeps temporary file names unique within the process.
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunEntry {
    pub count: u32,
    pub last_run_unix: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunHistory {
    entries: HashMap<String, RunEntry>,
}

impl RunHistory {
    /// Read the history at `path`. A missing file is an empty history.
    pub fn load(path: &Path) -> io::Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        let mut entries = HashMap::new();
        for line in bytes.split(|&byte| byte == b'\n') {
            if let Some((path, entry)) = std::str::from_utf8(line).ok().and_then(parse_line) {
                entries.insert(path, entry);
            }
        }
        if entries.len() > MAX_ENTRIES {
            let mut ranked: Vec<_> = entries.into_iter().collect();
            ranked.sort_unstable_by_key(|(_, entry)| Reverse((entry.count, entry.last_run_unix)));
            ranked.truncate(MAX_ENTRIES);
            entries = ranked.into_iter().collect();
        }
        Ok(Self { entries })
    }

    /// Replace the file at `path`, readable only by its owner. The old file stays
    /// intact if anything fails.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::fmt::Write as _;
        use std::os::unix::fs::OpenOptionsExt;
        let parent = path
            .parent()
            .ok_or_else(|| io::Error::other("missing state directory"))?;
        fs::create_dir_all(parent)?;
        let mut text = String::new();
        for (path, entry) in &self.entries {
            let _ = write!(text, "{}\t{}\t", entry.count, entry.last_run_unix);
            escape_into(path, &mut text);
            text.push('\n');
        }
        let temp = parent.join(format!(
            ".{FILE_NAME}-{}-{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = file
            .write_all(text.as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// Count one run of `path` at `unix_secs`.
    pub fn record(&mut self, path: &str, unix_secs: i64) {
        if let Some(entry) = self.entries.get_mut(path) {
            entry.count = entry.count.saturating_add(1);
            entry.last_run_unix = unix_secs;
            return;
        }
        let entry = RunEntry {
            count: 1,
            last_run_unix: unix_secs,
        };
        self.entries.insert(path.to_owned(), entry);
        if self.entries.len() > MAX_ENTRIES {
            // A new path would otherwise never get past well-used ones.
            self.evict(path);
        }
    }

    /// Forget the least used entry, the oldest of several, but not `keep`.
    fn evict(&mut self, keep: &str) {
        let least = self
            .entries
            .iter()
            .filter(|(path, _)| path.as_str() != keep)
            .min_by_key(|(_, entry)| (entry.count, entry.last_run_unix))
            .map(|(path, _)| path.clone());
        if let Some(path) = least {
            self.entries.remove(&path);
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn get(&self, path: &str) -> Option<RunEntry> {
        self.entries.get(path).copied()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every path with its number of runs.
    pub fn counts(&self) -> impl Iterator<Item = (&str, u32)> {
        self.entries
            .iter()
            .map(|(path, entry)| (path.as_str(), entry.count))
    }
}

fn parse_line(line: &str) -> Option<(String, RunEntry)> {
    let mut fields = line.splitn(3, '\t');
    let count = fields.next()?.parse().ok().filter(|&count| count > 0)?;
    let last_run_unix = fields.next()?.parse().ok()?;
    let path = unescape(fields.next()?)?;
    path.starts_with('/').then_some((
        path,
        RunEntry {
            count,
            last_run_unix,
        },
    ))
}

fn escape_into(path: &str, out: &mut String) {
    for ch in path.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
}

fn unescape(text: &str) -> Option<String> {
    let mut path = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        path.push(match ch {
            '\\' => match chars.next()? {
                '\\' => '\\',
                't' => '\t',
                'n' => '\n',
                'r' => '\r',
                _ => return None,
            },
            _ => ch,
        });
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn history_round_trips_privately_and_replaces_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/toge").join(FILE_NAME);
        assert!(RunHistory::load(&path).unwrap().is_empty());
        let mut history = RunHistory::default();
        history.record("/a/report.pdf", 100);
        history.record("/a/report.pdf", 200);
        history.record("/odd/tab\there\nline\\end\r é", 300);
        history.save(&path).unwrap();
        history.record("/b", 400);
        history.save(&path).unwrap();
        assert_eq!(RunHistory::load(&path).unwrap(), history);
        assert_eq!(
            history.get("/a/report.pdf"),
            Some(RunEntry {
                count: 2,
                last_run_unix: 200
            })
        );
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // No temporary files are left behind.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn counting_is_on_unless_the_preferences_turn_it_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PREFERENCES_FILE_NAME);
        assert!(enabled(&path), "no preferences yet");
        for (text, expected) in [
            ("", true),
            ("theme = \"dark\"\nrun_history_enabled = false\n", false),
            ("run_history_enabled=false # private", false),
            ("run_history_enabled = true\n", true),
            ("# run_history_enabled = false\n", true),
            ("run_history_enabled = maybe\n", true),
        ] {
            fs::write(&path, text).unwrap();
            assert_eq!(enabled(&path), expected, "{text:?}");
        }
    }

    #[test]
    fn damaged_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let mut bytes = b"3\t50\t/good\nnonsense\n0\t5\t/never\n-1\t5\t/negative\n\
            1\tsoon\t/time\n1\t5\trelative\n1\t5\t/bad\\escape\n99999999999\t5\t/huge\n1\t5\t/"
            .to_vec();
        bytes.extend([0xff, b'\n']);
        bytes.extend(b"7\t60\t/also good");
        fs::write(&path, bytes).unwrap();
        let history = RunHistory::load(&path).unwrap();
        let mut counts: Vec<_> = history.counts().collect();
        counts.sort_unstable();
        assert_eq!(counts, [("/also good", 7), ("/good", 3)]);
    }

    #[test]
    fn a_failed_save_leaves_no_temporary_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::create_dir(&path).unwrap();
        assert!(RunHistory::default().save(&path).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_least_used_and_oldest_entry_makes_room() {
        let mut history = RunHistory::default();
        for number in 0..MAX_ENTRIES {
            let time = i64::try_from(number).unwrap();
            history.record(&format!("/{number}"), time);
            if number != 7 {
                history.record(&format!("/{number}"), time);
            }
        }
        // The new path is the least used, but it is the one just opened.
        history.record("/new", 1);
        assert_eq!(history.len(), MAX_ENTRIES);
        assert!(history.get("/7").is_none() && history.get("/new").is_some());
        history.record("/newer", 2);
        assert!(history.get("/new").is_none() && history.get("/0").is_some());

        // A longer file is cut down to the limit the same way.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        history.save(&path).unwrap();
        let mut text = fs::read_to_string(&path).unwrap();
        text.extend((0..MAX_ENTRIES).map(|number| format!("1\t0\t/extra{number}\n")));
        fs::write(&path, text).unwrap();
        assert_eq!(RunHistory::load(&path).unwrap(), history);
    }
}
