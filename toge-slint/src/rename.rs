//! Renaming one item, or many at once with find and replace.
use slint::ComponentHandle;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::CString;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Most items one batch may rename; each is checked on disk after every edit.
pub const MAX_BATCH: usize = 1000;
/// Longest file name the kernel accepts, in bytes.
const MAX_NAME: usize = 255;

unsafe extern "C" {
    fn renameat2(
        oldfd: i32,
        old: *const std::ffi::c_char,
        newfd: i32,
        new: *const std::ffi::c_char,
        flags: u32,
    ) -> i32;
}

/// Why `name` cannot be a file name, if it cannot.
fn name_problem(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        Some("The name would be empty")
    } else if name == "." || name == ".." {
        Some("“.” and “..” are not file names")
    } else if name.contains('/') {
        Some("A name cannot contain “/”")
    } else if name.contains('\0') {
        Some("A name cannot contain a null character")
    } else if name.len() > MAX_NAME {
        Some("The name is too long")
    } else {
        None
    }
}

/// Move `path` to `target` in one step, never replacing anything there.
fn move_to(path: &Path, target: &Path) -> io::Result<()> {
    let old = CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    let new = CString::new(target.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // RENAME_NOREPLACE prevents overwriting a destination, including a dangling
    // symlink, atomically rather than relying on a racy existence check.
    // SAFETY: both strings are null-terminated and outlive the call.
    let result = unsafe { renameat2(-100, old.as_ptr(), -100, new.as_ptr(), 1) };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

pub fn rename(path: &Path, name: &str) -> io::Result<PathBuf> {
    if name_problem(name).is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Enter a filename without slashes.",
        ));
    }
    let parent = path
        .parent()
        .filter(|_| path.file_name().is_some())
        .ok_or_else(|| io::Error::other("This location cannot be renamed."))?;
    let target = parent.join(name);
    if target != path {
        move_to(path, &target)?;
    }
    Ok(target)
}

/// One item of a batch, as it is and as it would be.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    path: PathBuf,
    before: String,
    after: String,
    problem: Option<String>,
}

impl Entry {
    fn changed(&self) -> bool {
        self.before != self.after
    }

    fn target(&self) -> PathBuf {
        self.path.with_file_name(&self.after)
    }
}

/// What replacing `find` in every name would do. Nothing is renamed.
fn plan(paths: &[PathBuf], find: &str, replace: &str) -> Vec<Entry> {
    let mut entries: Vec<Entry> = paths
        .iter()
        .map(|path| {
            let before = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let after = if find.is_empty() {
                before.clone()
            } else {
                before.replace(find, replace)
            };
            Entry {
                path: path.clone(),
                before,
                after,
                problem: None,
            }
        })
        .collect();
    // An invalid name is no target: joining "/etc" to a folder leaves it.
    let valid = |entry: &Entry| name_problem(&entry.after).is_none();
    let mut targets = HashMap::<PathBuf, usize>::new();
    for entry in entries.iter().filter(|entry| valid(entry)) {
        *targets.entry(entry.target()).or_default() += 1;
    }
    let moving: HashSet<PathBuf> = entries
        .iter()
        .filter(|entry| entry.changed())
        .map(|entry| entry.path.clone())
        .collect();
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    for entry in entries.iter_mut().filter(|entry| entry.changed()) {
        entry.problem = if let Some(problem) = name_problem(&entry.after) {
            Some(problem.into())
        } else if targets[&entry.target()] > 1 {
            Some("Another selected item gets the same name".into())
        } else if !exists(&entry.path) {
            Some("This item no longer exists".into())
        } else if !moving.contains(&entry.target()) && exists(&entry.target()) {
            Some("An item with this name already exists".into())
        } else {
            None
        };
    }
    entries
}

/// One line about a plan, and whether it can be carried out.
fn summary(entries: &[Entry], find: &str) -> (String, bool) {
    let changed = entries.iter().filter(|entry| entry.changed()).count();
    let problems = entries.iter().filter(|e| e.problem.is_some()).count();
    if find.is_empty() {
        ("Type the text to find in the names".into(), false)
    } else if changed == 0 {
        ("No name would change".into(), false)
    } else if problems > 0 {
        let subject = if problems == 1 {
            "1 name has a problem".into()
        } else {
            format!("{problems} names have problems")
        };
        (format!("{subject}; nothing can be renamed yet"), false)
    } else {
        (
            format!("{changed} of {} items will be renamed", entries.len()),
            true,
        )
    }
}

/// Moves made so far, so that a failure can undo all of them.
#[derive(Default)]
struct Journal(Vec<(PathBuf, PathBuf)>);

impl Journal {
    fn step(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        move_to(from, to)?;
        self.0.push((from.to_path_buf(), to.to_path_buf()));
        Ok(())
    }

    /// Returns the items that could not be put back.
    fn undo(self) -> Vec<PathBuf> {
        self.0
            .into_iter()
            .rev()
            .filter_map(|(from, to)| move_to(&to, &from).is_err().then_some(to))
            .collect()
    }
}

/// An unused name beside `path`, for items that swap or shift names.
fn parking_place(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    path.with_file_name(format!(
        ".toge-rename-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// Rename every changed entry, or none. Returns the old and new paths.
fn apply(entries: &[Entry]) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    if let Some(problem) = entries.iter().find_map(|entry| entry.problem.as_ref()) {
        return Err(io::Error::other(problem.clone()));
    }
    // Deepest first, so that renaming a folder does not move an item still to
    // be renamed inside it.
    let mut levels = BTreeMap::<usize, Vec<&Entry>>::new();
    for entry in entries.iter().filter(|entry| entry.changed()) {
        levels
            .entry(entry.path.components().count())
            .or_default()
            .push(entry);
    }
    let mut journal = Journal::default();
    let result = (|| {
        for level in levels.values().rev() {
            let targets: HashSet<PathBuf> = level.iter().map(|entry| entry.target()).collect();
            let mut moves = Vec::with_capacity(level.len());
            for entry in level {
                // Make way for another item that takes this one's name.
                let from = if targets.contains(&entry.path) {
                    let parked = parking_place(&entry.path);
                    journal.step(&entry.path, &parked)?;
                    parked
                } else {
                    entry.path.clone()
                };
                moves.push((from, entry.target()));
            }
            for (from, to) in moves {
                journal.step(&from, &to)?;
            }
        }
        Ok(())
    })();
    match result {
        Ok(()) => Ok(levels
            .values()
            .flatten()
            .map(|entry| (entry.path.clone(), entry.target()))
            .collect()),
        Err(error) => Err(undone(&error, &journal.undo())),
    }
}

fn undone(error: &io::Error, stuck: &[PathBuf]) -> io::Error {
    io::Error::other(match stuck {
        [] => format!("{error}. No names were changed."),
        [path] => format!("{error}. {} could not be changed back.", path.display()),
        [path, ..] => format!(
            "{error}. {} items could not be changed back, including {}.",
            stuck.len(),
            path.display()
        ),
    })
}

fn show_plan(ui: &crate::AppWindow, entries: Vec<Entry>, find: &str) {
    let (text, ready) = summary(&entries, find);
    let rows: Vec<_> = entries
        .into_iter()
        .map(|entry| crate::BatchRenameEntry {
            changed: entry.changed(),
            before: entry.before.into(),
            after: entry.after.into(),
            problem: entry.problem.unwrap_or_default().into(),
        })
        .collect();
    ui.set_batch_entries(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    ui.set_batch_summary(text.into());
    ui.set_batch_ready(ready);
}

/// Open the batch rename dialog for `paths`.
pub fn show_batch(ui: &crate::AppWindow, paths: &[PathBuf]) {
    if !(2..=MAX_BATCH).contains(&paths.len()) {
        ui.invoke_show_notice(
            format!("Select between 2 and {MAX_BATCH} items for Batch rename…").into(),
        );
        return;
    }
    let model: Vec<slint::SharedString> = paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned().into())
        .collect();
    ui.set_batch_paths(slint::ModelRc::from(Rc::new(slint::VecModel::from(model))));
    ui.invoke_open_batch_rename();
}

fn batch_paths(ui: &crate::AppWindow) -> Vec<PathBuf> {
    use slint::Model;
    ui.get_batch_paths()
        .iter()
        .map(|path| PathBuf::from(path.as_str()))
        .collect()
}

pub fn connect(ui: &crate::AppWindow) {
    // Only the plan for the latest edit is shown.
    let latest = Arc::new(AtomicU64::new(0));
    let weak = ui.as_weak();
    ui.on_batch_edited(move || {
        let Some(ui) = weak.upgrade() else { return };
        let id = latest.fetch_add(1, Ordering::AcqRel) + 1;
        ui.set_batch_ready(false);
        let paths = batch_paths(&ui);
        let find = ui.get_batch_find().to_string();
        let replace = ui.get_batch_replace().to_string();
        let latest = latest.clone();
        let weak = weak.clone();
        // Looking for existing files may be slow on network filesystems.
        std::thread::spawn(move || {
            let entries = plan(&paths, &find, &replace);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if latest.load(Ordering::Acquire) == id {
                    show_plan(&ui, entries, &find);
                }
            });
        });
    });
    let weak = ui.as_weak();
    ui.on_batch_commit(move || {
        let Some(ui) = weak.upgrade() else { return };
        if !ui.get_batch_ready() || ui.get_batch_working() {
            return;
        }
        ui.set_batch_working(true);
        let paths = batch_paths(&ui);
        let find = ui.get_batch_find().to_string();
        let replace = ui.get_batch_replace().to_string();
        let weak = weak.clone();
        std::thread::spawn(move || {
            // Plan again: files may have appeared since the preview was made.
            let outcome = apply(&plan(&paths, &find, &replace));
            let _ = weak.upgrade_in_event_loop(move |ui| finish(&ui, outcome));
        });
    });
}

fn finish(ui: &crate::AppWindow, outcome: io::Result<Vec<(PathBuf, PathBuf)>>) {
    ui.set_batch_working(false);
    let renamed = match outcome {
        Ok(renamed) => renamed,
        Err(error) => {
            ui.set_batch_error(format!("Could not rename: {error}").into());
            ui.invoke_batch_edited();
            return;
        }
    };
    ui.invoke_close_batch_rename();
    let text = |path: &Path| path.to_string_lossy().into_owned();
    // The daemon re-reads both paths of every item, as after a single rename.
    crate::worker::results(ui).send(crate::model::Command::Reconcile {
        paths: renamed
            .iter()
            .flat_map(|(old, new)| [text(old), text(new)])
            .collect(),
        select: renamed.first().map(|(_, new)| text(new)),
    });
    ui.set_status(format!("Renamed {}", crate::actions::item_count(renamed.len())).into());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(dir: &Path, names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|name| {
                let path = dir.join(name);
                std::fs::write(&path, name).unwrap();
                path
            })
            .collect()
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn problems(entries: &[Entry]) -> Vec<&str> {
        entries
            .iter()
            .map(|entry| entry.problem.as_deref().unwrap_or(""))
            .collect()
    }

    #[test]
    fn rename_rejects_traversal_and_does_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.txt");
        let existing = dir.path().join("existing.txt");
        std::fs::write(&source, "source").unwrap();
        std::fs::write(&existing, "keep").unwrap();
        for name in [
            "",
            ".",
            "..",
            "../escape.txt",
            "/tmp/escape.txt",
            "a/b",
            "bad\0name",
            "existing.txt",
        ] {
            assert!(rename(&source, name).is_err(), "{name:?}");
        }
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "source");
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
        let target = rename(&source, "renamed.txt").unwrap();
        assert!(!source.exists());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "source");
    }

    #[test]
    fn rename_preserves_symlinks_and_rejects_dangling_destination() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("link");
        std::os::unix::fs::symlink("missing", &source).unwrap();
        std::os::unix::fs::symlink("also-missing", dir.path().join("taken")).unwrap();
        assert!(rename(&source, "taken").is_err());
        let target = rename(&source, "renamed").unwrap();
        assert_eq!(std::fs::read_link(target).unwrap(), Path::new("missing"));
    }

    #[test]
    fn plan_previews_every_name_without_touching_files() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), &["IMG_1.jpg", "IMG_2.jpg", "notes.txt"]);
        let entries = plan(&paths, "IMG_", "trip-");
        let after: Vec<_> = entries.iter().map(|entry| entry.after.as_str()).collect();
        assert_eq!(after, ["trip-1.jpg", "trip-2.jpg", "notes.txt"]);
        assert_eq!(
            summary(&entries, "IMG_"),
            ("2 of 3 items will be renamed".into(), true)
        );
        assert_eq!(names(dir.path()), ["IMG_1.jpg", "IMG_2.jpg", "notes.txt"]);
        // Letter case matters, and an empty search changes nothing.
        assert!(!summary(&plan(&paths, "img", "x"), "img").1);
        assert!(!summary(&plan(&paths, "", "x"), "").1);
    }

    #[test]
    fn plan_reports_invalid_duplicate_and_existing_names() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), &["a1", "a2", "b"]);
        std::fs::write(dir.path().join("taken2"), "keep").unwrap();
        for (find, replace) in [("a", "x/"), ("a", "../"), ("a", "/etc/"), ("a", "\0")] {
            let entries = plan(&paths, find, replace);
            assert!(problems(&entries)[0].contains("cannot contain"));
            assert!(!summary(&entries, find).1);
            assert!(apply(&entries).is_err());
        }
        assert!(problems(&plan(&paths, "b", ""))[2].contains("empty"));
        assert!(problems(&plan(&paths, "b", ".."))[2].contains("not file names"));
        assert!(problems(&plan(&paths, "b", &"é".repeat(128)))[2].contains("too long"));
        // Two dots inside a name are harmless.
        assert_eq!(problems(&plan(&paths, "a", "a..")), ["", "", ""]);
        let existing = plan(&paths, "a", "taken");
        assert!(problems(&existing)[0].is_empty());
        assert!(problems(&existing)[1].contains("already exists"));

        let twins = files(dir.path(), &["xy", "xyy"]);
        assert!(problems(&plan(&twins, "y", ""))[0].contains("same name"));
        // Also when the other item keeps its name.
        assert!(problems(&plan(&twins, "yy", "y"))[1].contains("same name"));
        std::fs::remove_file(&twins[0]).unwrap();
        assert!(problems(&plan(&twins, "x", "z"))[0].contains("no longer"));
        // Equal names in different folders do not collide.
        let nested = dir.path().join("sub");
        std::fs::create_dir(&nested).unwrap();
        let mut apart = files(&nested, &["a1"]);
        apart.push(paths[0].clone());
        assert_eq!(problems(&plan(&apart, "a", "c")), ["", ""]);
    }

    #[test]
    fn apply_renames_chains_and_nested_items() {
        let dir = tempfile::tempdir().unwrap();
        // a -> aa while aa -> aaaa.
        let paths = files(dir.path(), &["a", "aa"]);
        assert_eq!(apply(&plan(&paths, "a", "aa")).unwrap().len(), 2);
        assert_eq!(names(dir.path()), ["aa", "aaaa"]);
        assert_eq!(std::fs::read(dir.path().join("aa")).unwrap(), b"a");
        assert_eq!(std::fs::read(dir.path().join("aaaa")).unwrap(), b"aa");

        let folder = dir.path().join("old");
        std::fs::create_dir(&folder).unwrap();
        let mut paths = vec![folder.clone()];
        paths.extend(files(&folder, &["old.txt"]));
        apply(&plan(&paths, "old", "new")).unwrap();
        assert!(dir.path().join("new/new.txt").is_file());
        assert!(!folder.exists());
    }

    #[test]
    fn apply_undoes_everything_when_a_name_is_taken_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let paths = files(dir.path(), &["a", "aa", "ab"]);
        let entries = plan(&paths, "a", "aa");
        assert!(summary(&entries, "a").1);
        std::fs::write(dir.path().join("aab"), "keep").unwrap();
        let error = apply(&entries).unwrap_err().to_string();
        assert!(error.contains("No names were changed"), "{error}");
        assert_eq!(names(dir.path()), ["a", "aa", "aab", "ab"]);
        for name in ["a", "aa", "ab"] {
            let contents = std::fs::read_to_string(dir.path().join(name)).unwrap();
            assert_eq!(contents, name);
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("aab")).unwrap(),
            "keep"
        );
    }
}
