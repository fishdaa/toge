use crate::client::RUN_RECORDER;
use crate::portal::SaveOutcome;
use crate::worker::Mailbox;
use clipboard_rs::{Clipboard, ClipboardContent, ClipboardContext};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::collections::HashSet;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FILE_CLIPBOARD_TYPE: &str = "x-special/gnome-copied-files";

pub fn file_uri(path: &Path) -> io::Result<String> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut uri = String::from("file://");
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            uri.push(byte as char);
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}").unwrap();
        }
    }
    Ok(uri)
}

fn clipboard_payload(paths: &[PathBuf], cut: bool) -> io::Result<String> {
    let mut payload = String::from(if cut { "cut" } else { "copy" });
    for path in paths {
        payload.push('\n');
        payload.push_str(&file_uri(path)?);
    }
    Ok(payload)
}

fn joined_paths(paths: &[PathBuf]) -> String {
    let paths: Vec<_> = paths.iter().map(|path| path.to_string_lossy()).collect();
    paths.join("\n")
}

/// File and folder names without their location, one per line.
fn joined_names(paths: &[PathBuf]) -> String {
    let names: Vec<_> = paths
        .iter()
        .map(|path| {
            path.file_name()
                .unwrap_or(path.as_os_str())
                .to_string_lossy()
        })
        .collect();
    names.join("\n")
}

fn file_clipboard(paths: &[PathBuf], cut: bool) -> io::Result<Vec<ClipboardContent>> {
    let payload = clipboard_payload(paths, cut)?;
    let mut uri_list = String::new();
    for uri in payload.lines().skip(1) {
        uri_list.push_str(uri);
        uri_list.push_str("\r\n");
    }
    Ok(vec![
        ClipboardContent::Text(joined_paths(paths)),
        ClipboardContent::Other("text/uri-list".into(), uri_list.into_bytes()),
        ClipboardContent::Other(FILE_CLIPBOARD_TYPE.into(), payload.into_bytes()),
        ClipboardContent::Other(
            "application/x-kde-cutselection".into(),
            if cut { b"1" } else { b"0" }.to_vec(),
        ),
    ])
}

fn write_clipboard(contents: Vec<ClipboardContent>) -> io::Result<()> {
    // Retain the X11 selection owner after the action's worker finishes.
    static CLIPBOARD: Mutex<Option<ClipboardContext>> = Mutex::new(None);
    let mut clipboard = CLIPBOARD
        .lock()
        .map_err(|_| io::Error::other("Clipboard unavailable"))?;
    if clipboard.is_none() {
        *clipboard = Some(ClipboardContext::new().map_err(io::Error::other)?);
    }
    clipboard
        .as_ref()
        .unwrap()
        .set(contents)
        .map_err(io::Error::other)
}

fn trash_with(path: &Path, program: &Path) -> io::Result<()> {
    let output = Command::new(program)
        .arg("trash")
        .arg("--")
        .arg(path)
        .output()?;
    if output.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "Could not move to Trash: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )))
    }
}

/// Start a program that may keep running, such as a viewer or a terminal. An
/// error means that it could not start or failed right away.
pub fn launch(command: &mut Command) -> io::Result<()> {
    if let Some(mut child) = start(command)? {
        std::thread::spawn(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}

/// [`launch`], returning the program if it is still running. The caller has to wait
/// for it at some time.
pub fn start(command: &mut Command) -> io::Result<Option<std::process::Child>> {
    use std::os::unix::process::CommandExt;
    const EARLY: Duration = Duration::from_secs(1);
    let mut child = command
        .stdin(std::process::Stdio::null())
        // Keep it alive when Toge is interrupted from a terminal.
        .process_group(0)
        .spawn()?;
    let deadline = Instant::now() + EARLY;
    loop {
        match child.try_wait()? {
            Some(status) if status.success() => return Ok(None),
            Some(status) => return Err(io::Error::other(format!("it stopped with {status}"))),
            None if Instant::now() >= deadline => return Ok(Some(child)),
            None => std::thread::sleep(Duration::from_millis(15)),
        }
    }
}

/// Whether the item was opened, and what to tell the user.
fn open_with(path: &Path) -> io::Result<(bool, String)> {
    use crate::portal::Choice;
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;
    // Never block on a named pipe.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(O_NONBLOCK)
        .open(path)?;
    match crate::portal::choose_app(&file) {
        Ok(Choice::Opened) => Ok((true, "Opened with the chosen app".into())),
        Ok(Choice::Cancelled) => Ok((false, "Open with… cancelled".into())),
        Ok(Choice::Failed) => Err(io::Error::other("The desktop could not open this item.")),
        Err(error) => {
            eprintln!("Application chooser unavailable: {error}");
            launch(Command::new("xdg-open").arg(path))?;
            let message = "This desktop has no app chooser — opened with the default app";
            Ok((true, message.into()))
        }
    }
}

/// Each path itself or, for `parents`, the folder it is in, without repeats.
fn distinct_targets(paths: &[PathBuf], parents: bool) -> Vec<&Path> {
    let mut seen = HashSet::new();
    paths
        .iter()
        .map(|path| {
            if parents {
                path.parent().unwrap_or(path)
            } else {
                path
            }
        })
        .filter(|target| seen.insert(*target))
        .collect()
}

/// Permanently remove a path. Symlinks are removed themselves, never their targets.
pub fn delete_permanently(path: &Path) -> io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Adds the files and folders that were opened to `opened`, also when a later one
/// fails.
fn file_action(action: &str, paths: &[PathBuf], opened: &mut Vec<PathBuf>) -> io::Result<String> {
    let count = paths.len();
    match action {
        "copy" | "cut" => {
            write_clipboard(file_clipboard(paths, action == "cut")?)?;
            Ok(match (action == "cut", count) {
                (true, 1) => "Cut file — paste in your file manager to move it".into(),
                (true, _) => format!("Cut {count} files — paste in your file manager to move them"),
                (false, 1) => "Copied file — paste in your file manager".into(),
                (false, _) => format!("Copied {count} files — paste in your file manager"),
            })
        }
        "copy-path" => {
            write_clipboard(vec![ClipboardContent::Text(joined_paths(paths))])?;
            Ok(if count == 1 {
                "Copied path".into()
            } else {
                format!("Copied {count} paths")
            })
        }
        "copy-name" => {
            write_clipboard(vec![ClipboardContent::Text(joined_names(paths))])?;
            Ok(if count == 1 {
                "Copied filename".into()
            } else {
                format!("Copied {count} filenames")
            })
        }
        "open" | "parent" => {
            // Open each highlighted folder once, even when several rows share it.
            for target in distinct_targets(paths, action == "parent") {
                launch(Command::new("xdg-open").arg(target))
                    .map_err(|_| io::Error::other("Could not open this location."))?;
                opened.push(target.to_path_buf());
            }
            Ok("Opened".into())
        }
        "open-with" => match paths {
            [path] => {
                let (chosen, message) = open_with(path)?;
                if chosen {
                    opened.push(path.clone());
                }
                Ok(message)
            }
            _ => Err(io::Error::other("Select one item for Open with…")),
        },
        "terminal" => {
            const LIMIT: usize = 5;
            let folders: Vec<PathBuf> = paths
                .iter()
                .map(|path| {
                    if path.is_dir() {
                        path.clone()
                    } else {
                        path.parent().unwrap_or(path).to_path_buf()
                    }
                })
                .collect();
            let folders = distinct_targets(&folders, false);
            if folders.len() > LIMIT {
                return Err(io::Error::other(format!(
                    "Select items in at most {LIMIT} folders."
                )));
            }
            for folder in &folders {
                crate::terminal::open(folder)?;
            }
            Ok(match folders.as_slice() {
                [folder] => format!("Opened a terminal in {}", folder.display()),
                _ => format!("Opened {} terminals", folders.len()),
            })
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unknown file action",
        )),
    }
}

/// Keep the editor attached to its original path when fresh query results arrive.
pub fn place_rename(ui: &crate::AppWindow, position: Option<i32>) {
    if ui.get_rename_path().is_empty() {
        return;
    }
    let index = position.unwrap_or(-1);
    ui.set_rename_row(index);
    if index < 0 {
        ui.invoke_cancel_rename(false);
    }
}

/// Snapshot the selected indices; paths can be resolved by the session worker.
fn selected_range(ui: &crate::AppWindow) -> Option<(usize, usize)> {
    let total = i32::try_from(crate::worker::results(ui).total()).unwrap_or(i32::MAX);
    let last = total - 1;
    let current = ui.get_selected().min(last);
    let anchor = ui.get_selection_anchor().min(last);
    if current < 0 {
        return None;
    }
    let (start, end) = if anchor >= 0 {
        (anchor.min(current), anchor.max(current))
    } else {
        (current, current)
    };
    // `start`/`end` are non-negative here: `current >= 0` was checked above, and
    // `anchor` is only used when `>= 0`.
    let start = usize::try_from(start).unwrap_or(0);
    let end = usize::try_from(end).unwrap_or(start);
    Some((start, end - start + 1))
}

pub fn item_count(count: usize) -> String {
    if count == 1 {
        "1 item".into()
    } else {
        format!("{count} items")
    }
}

/// The paths that lie in no other listed folder. Removing a folder also removes
/// what is inside it, so trying those items afterwards would only fail.
fn outermost(paths: &[PathBuf]) -> Vec<&PathBuf> {
    let listed: HashSet<&Path> = paths.iter().map(PathBuf::as_path).collect();
    paths
        .iter()
        .filter(|path| !path.ancestors().skip(1).any(|above| listed.contains(above)))
        .collect()
}

/// What became of `total` items, `done` of which were removed.
fn removal_summary(
    done: usize,
    total: usize,
    permanent: bool,
    error: Option<&io::Error>,
) -> String {
    match (error, permanent) {
        (None, true) if total == 1 => "Deleted permanently".into(),
        (None, false) if total == 1 => "Moved to Trash".into(),
        (None, true) => format!("Deleted {} permanently", item_count(total)),
        (None, false) => format!("Moved {} to Trash", item_count(total)),
        (Some(error), _) if total == 1 => error.to_string(),
        (Some(error), true) => format!("Deleted {done} of {total} items permanently — {error}"),
        (Some(error), false) => format!("Moved {done} of {total} items to Trash — {error}"),
    }
}

/// Run a trash or permanent delete off the UI thread, then refresh the rows.
fn remove(
    ui: &crate::AppWindow,
    paths: Vec<PathBuf>,
    permanent: bool,
    pending_deletes: &Arc<Mutex<HashSet<PathBuf>>>,
) {
    // Ignore repeated key events for items already being removed.
    let paths: Vec<_> = {
        let mut pending = pending_deletes.lock().unwrap();
        paths
            .into_iter()
            .filter(|path| pending.insert(path.clone()))
            .collect()
    };
    if paths.is_empty() {
        return;
    }
    ui.invoke_cancel_rename(false);
    ui.set_selection_anchor(-1);
    ui.set_status(
        if permanent {
            "Deleting…"
        } else {
            "Moving to Trash…"
        }
        .into(),
    );
    let pending = pending_deletes.clone();
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut removed = Vec::new();
        let mut first_error = None;
        for path in outermost(&paths) {
            let outcome = if permanent {
                delete_permanently(path)
                    .map_err(|error| io::Error::other(format!("Could not delete: {error}")))
            } else {
                trash_with(path, Path::new("gio"))
            };
            match outcome {
                Ok(()) => removed.extend(
                    paths
                        .iter()
                        .filter(|inside| inside.starts_with(path))
                        .map(|inside| inside.to_string_lossy().into_owned()),
                ),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let mut pending = pending.lock().unwrap();
            for path in &paths {
                pending.remove(path);
            }
            drop(pending);
            let (done, total) = (removed.len(), paths.len());
            if done > 0 {
                crate::worker::results(&ui).send(crate::model::Command::Reconcile {
                    paths: removed,
                    select: None,
                });
            }
            let summary = removal_summary(done, total, permanent, first_error.as_ref());
            if first_error.is_some() {
                // The status beside a selected row is too narrow for this.
                ui.set_status("".into());
                ui.invoke_show_notice(summary.into());
            } else {
                ui.set_status(summary.into());
            }
        });
    });
}

/// Paths for the permanent-delete dialog, capped so a long range stays readable.
fn delete_summary(paths: &[PathBuf]) -> String {
    const SHOWN: usize = 5;
    let mut summary = joined_paths(&paths[..paths.len().min(SHOWN)]);
    if paths.len() > SHOWN {
        use std::fmt::Write;
        let _ = write!(summary, "\n…and {} more", paths.len() - SHOWN);
    }
    summary
}

/// Ask the desktop where to save, then export there. The session thread is not
/// kept waiting, so the results stay usable while the file chooser is open.
fn choose_export(
    ui: &crate::AppWindow,
    mailbox: &Arc<Mailbox>,
    format: crate::export::Format,
    choosing: &Arc<AtomicBool>,
) {
    if choosing.swap(true, Ordering::AcqRel) {
        ui.invoke_show_notice("A file chooser for an export is already open".into());
        return;
    }
    ui.invoke_show_notice("Choose where to save the export…".into());
    let search = mailbox.generation();
    let (choosing, mailbox) = (choosing.clone(), mailbox.clone());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let folder = crate::export::directory();
        let name = crate::export::suggested_name(format);
        let outcome = crate::portal::choose_save_path(&name, &folder);
        choosing.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            finish_export(&ui, &mailbox, search, outcome, folder, format);
        });
    });
}

/// Start the export that the file chooser's `outcome` asks for. The file goes to
/// `folder` only when the desktop has no file chooser. `search` is the generation
/// of the search whose results were to be exported.
fn finish_export(
    ui: &crate::AppWindow,
    mailbox: &Mailbox,
    search: u64,
    outcome: SaveOutcome,
    folder: PathBuf,
    format: crate::export::Format,
) {
    let destination = match outcome {
        SaveOutcome::Chosen(path) => crate::export::Destination::File(path),
        SaveOutcome::Cancelled => {
            ui.invoke_show_notice("Export cancelled".into());
            return;
        }
        SaveOutcome::Unavailable(error) => {
            eprintln!("No file chooser for the export: {error}");
            crate::export::Destination::Folder(folder)
        }
    };
    // The same text can list something else by now: the home search or a custom
    // filter may have changed.
    if !mailbox.current(search) {
        ui.invoke_show_notice("The search changed — export the results again".into());
        return;
    }
    let results = crate::worker::results(ui);
    let sent = results.send(crate::model::Command::Export {
        destination,
        format,
        size_indexed: results.size_indexed.get(),
    });
    ui.invoke_show_notice(
        if sent {
            "Exporting…"
        } else {
            "Results are not ready to export — try again when the search finishes"
        }
        .into(),
    );
}

pub fn connect(ui: &crate::AppWindow, mailbox: &Arc<Mailbox>) {
    crate::properties::connect(ui);
    crate::rename::connect(ui);
    let pending_deletes = Arc::new(Mutex::new(HashSet::<PathBuf>::new()));
    // Paths listed in the permanent-delete dialog.
    let confirming = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let weak = ui.as_weak();
    let pending = pending_deletes.clone();
    let to_delete = confirming.clone();
    ui.on_delete_confirmed(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        // Delete the paths shown in the dialog, even if results refreshed meanwhile.
        let paths = to_delete.take();
        ui.invoke_close_delete_confirm();
        if !paths.is_empty() {
            remove(&ui, paths, true, &pending);
        }
    });
    let (weak, mailbox) = (ui.as_weak(), mailbox.clone());
    let choosing = Arc::new(AtomicBool::new(false));
    ui.on_export_results(move |format| {
        if let (Some(ui), Some(format)) = (weak.upgrade(), crate::export::Format::parse(&format)) {
            choose_export(&ui, &mailbox, format, &choosing);
        }
    });
    let weak = ui.as_weak();
    ui.on_rename_commit(move |name| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_rename_path().is_empty() || ui.get_rename_working() {
            return;
        }
        let path = PathBuf::from(ui.get_rename_path().as_str());
        ui.set_rename_working(true);
        ui.set_status("Renaming…".into());
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let outcome = crate::rename::rename(&path, &name);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_rename_working(false);
                match outcome {
                    Ok(target) => {
                        ui.invoke_cancel_rename(true);
                        // The daemon re-reads both paths, so the row moves to
                        // its new sort position without waiting for the watcher.
                        let target = target.to_string_lossy().into_owned();
                        crate::worker::results(&ui).send(crate::model::Command::Reconcile {
                            paths: vec![path.to_string_lossy().into_owned(), target.clone()],
                            select: Some(target),
                        });
                        ui.set_status("Renamed".into());
                    }
                    Err(error) => {
                        ui.set_status(
                            format!("Could not rename: {error} — Enter to retry, Esc to cancel")
                                .into(),
                        );
                        if ui.get_rename_row() < 0 {
                            ui.invoke_cancel_rename(true);
                        } else {
                            ui.invoke_focus_rename();
                        }
                    }
                }
            });
        });
    });
    let weak = ui.as_weak();
    let pending = pending_deletes.clone();
    let to_delete = confirming.clone();
    ui.on_resolved_action(move |action, paths| {
        use slint::Model;
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let paths = paths
            .iter()
            .map(|path| PathBuf::from(path.as_str()))
            .collect();
        perform_action(&ui, action, paths, &pending, &to_delete);
    });
    let weak = ui.as_weak();
    ui.on_action(move |action| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_rename_working() {
            return;
        }
        if action == "rename" {
            // Rename edits the current row, even within a highlighted range.
            let Some(path) = crate::worker::results(&ui).path(ui.get_selected()) else {
                return;
            };
            let path = PathBuf::from(path);
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let selection_end = if path.is_dir() {
                name.len()
            } else {
                path.file_stem().map_or(name.len(), std::ffi::OsStr::len)
            };
            ui.set_rename_path(path.to_string_lossy().into_owned().into());
            ui.invoke_begin_rename(
                ui.get_selected(),
                name.to_string().into(),
                i32::try_from(selection_end).unwrap_or(i32::MAX),
            );
            return;
        }
        if action == "properties" {
            // Like Rename, this shows the current row of a highlighted range.
            if let Some(path) = crate::worker::results(&ui).path(ui.get_selected()) {
                crate::properties::show(&ui, PathBuf::from(path));
            }
            return;
        }
        let Some((offset, len)) = selected_range(&ui) else {
            return;
        };
        let results = crate::worker::results(&ui);
        let paths: Option<Vec<_>> = (offset..offset + len)
            .map(|index| {
                results
                    .path(i32::try_from(index).unwrap_or(i32::MAX))
                    .map(PathBuf::from)
            })
            .collect();
        if let Some(paths) = paths {
            perform_action(&ui, action, paths, &pending_deletes, &confirming);
        } else if results.send(crate::model::Command::Action {
            generation: results.generation(),
            offset,
            len,
            action: action.to_string(),
        }) {
            ui.set_status("Loading selection…".into());
        } else {
            ui.set_status("Selection unavailable — retry after reconnecting".into());
        }
    });
}

fn perform_action(
    ui: &crate::AppWindow,
    action: slint::SharedString,
    paths: Vec<PathBuf>,
    pending_deletes: &Arc<Mutex<HashSet<PathBuf>>>,
    confirming: &RefCell<Vec<PathBuf>>,
) {
    if paths.is_empty() || ui.get_rename_working() {
        return;
    }
    ui.set_notice("".into());
    if action == "exclude" {
        crate::windows::exclude_from_index(ui, paths);
        return;
    }
    if action == "batch-rename" {
        crate::rename::show_batch(ui, &paths);
        return;
    }
    if action == "delete" {
        remove(ui, paths, false, pending_deletes);
        return;
    }
    if action == "delete-permanently" {
        let paths: Vec<_> = {
            let pending = pending_deletes.lock().unwrap();
            paths
                .into_iter()
                .filter(|path| !pending.contains(path))
                .collect()
        };
        let Some(first) = paths.first() else {
            return;
        };
        let name = first
            .file_name()
            .unwrap_or(first.as_os_str())
            .to_string_lossy()
            .into_owned();
        ui.invoke_confirm_delete(
            delete_summary(&paths).into(),
            name.into(),
            i32::try_from(paths.len()).unwrap_or(i32::MAX),
        );
        *confirming.borrow_mut() = paths;
        return;
    }
    let weak = ui.as_weak();
    let begun = crate::windows::run_history_enabled().then(|| RUN_RECORDER.begin());
    std::thread::spawn(move || {
        let mut runs = Vec::new();
        let result = file_action(action.as_str(), &paths, &mut runs);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            let opened = action == "open" && result.is_ok();
            let message: slint::SharedString = match result {
                Ok(message) => message.into(),
                Err(error) => format!("Action failed: {error}").into(),
            };
            // These messages need more room than the status beside a selected row.
            if matches!(action.as_str(), "open-with" | "terminal") {
                ui.invoke_show_notice(message);
            } else {
                ui.set_status(message);
            }
            if opened && crate::windows::hide_on_open() {
                ui.invoke_dismiss_window();
            }
        });
        // Afterwards, so that a slow daemon does not delay anything.
        if let Some(begun) = begun
            && !runs.is_empty()
            && let Err(error) = RUN_RECORDER.record(begun, &crate::client::socket_path(), &runs)
        {
            eprintln!("Could not update the run history: {error}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_popovers_block_result_shortcuts_and_escape_closes_only_the_popover() {
        use slint::platform::{Key, WindowEvent};
        use std::cell::RefCell;
        use std::rc::Rc;

        crate::preview::headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        let row = slint::ModelRc::new(slint::VecModel::from(vec![
            slint::StandardListViewItem::from(slint::SharedString::from("README")),
            slint::StandardListViewItem::from(slint::SharedString::from("")),
            slint::StandardListViewItem::from(slint::SharedString::from("1 KB")),
            slint::StandardListViewItem::from(slint::SharedString::from("Today")),
            slint::StandardListViewItem::from(slint::SharedString::from("text")),
        ]));
        ui.set_rows(slint::ModelRc::new(slint::VecModel::from(vec![row])));
        ui.set_selected(0);

        let previewed: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let previewed_cb = previewed.clone();
        ui.on_preview_requested(move |path, _| previewed_cb.borrow_mut().push(path.to_string()));
        ui.show().unwrap();
        let _ = ui.window().take_snapshot().unwrap();
        assert_eq!(
            previewed.borrow().last().map(String::as_str),
            Some("/README")
        );

        let fired: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let fired_cb = fired.clone();
        ui.on_action(move |name| fired_cb.borrow_mut().push(name.to_string()));
        let dismissed = Rc::new(std::cell::Cell::new(false));
        let dismissed_cb = dismissed.clone();
        ui.on_dismiss_window(move || dismissed_cb.set(true));
        ui.on_shortcut_action(move |text, ctrl, alt, shift, meta| {
            let k = text.as_str();
            if k == char::from(Key::Delete).to_string() && !ctrl && !alt && !meta {
                return if shift {
                    "delete-permanently"
                } else {
                    "delete"
                }
                .into();
            }
            if k == char::from(Key::Return).to_string() && !ctrl && !meta {
                return if alt { "properties" } else { "open" }.into();
            }
            "".into()
        });

        let press = |key: Key| {
            let text: slint::SharedString = key.into();
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };

        // Focus the results table first by clicking row 0, then open Help.
        ui.window().dispatch_event(WindowEvent::PointerPressed {
            position: slint::LogicalPosition { x: 160.0, y: 120.0 },
            button: slint::platform::PointerEventButton::Left,
        });
        ui.window().dispatch_event(WindowEvent::PointerReleased {
            position: slint::LogicalPosition { x: 160.0, y: 120.0 },
            button: slint::platform::PointerEventButton::Left,
        });
        let _ = ui.window().take_snapshot().unwrap();

        // Open Help popover: Delete and Return must not fire file actions.
        ui.set_help_open(true);
        press(Key::Delete);
        press(Key::Return);
        assert!(
            fired.borrow().is_empty(),
            "help popover allowed file action: {:?}",
            fired.borrow()
        );
        // Escape closes only the popover, never dismissing the window.
        press(Key::Escape);
        assert!(!ui.get_help_open());
        assert!(!dismissed.get());

        // Same check for Bookmarks popover.
        ui.invoke_open_bookmarks();
        assert!(ui.get_bookmarks_open());
        press(Key::Delete);
        press(Key::Return);
        assert!(
            fired.borrow().is_empty(),
            "bookmarks popover allowed file action: {:?}",
            fired.borrow()
        );
        press(Key::Escape);
        assert!(!ui.get_bookmarks_open());
        assert!(!dismissed.get());
    }

    #[test]
    fn a_cancelled_export_sends_no_command_and_creates_no_file() {
        use crate::export::{Destination, Format};
        use crate::model::{Command, Results};
        crate::preview::headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        ui.set_rows(slint::ModelRc::new(Results::default()));
        let (send, receive) = std::sync::mpsc::channel();
        let state = toge_core::ipc::session::SessionState {
            generation: 1,
            total_count: 3,
            total_size: 0,
        };
        crate::worker::results(&ui).attach(send, state);
        let dir = tempfile::tempdir().unwrap();
        let mailbox = Mailbox::default();
        mailbox.submit("ext:rs".into(), None, true);
        let search = mailbox.generation();
        let exported = |outcome| {
            while receive.try_recv().is_ok() {}
            let folder = dir.path().into();
            finish_export(&ui, &mailbox, search, outcome, folder, Format::Csv);
            receive.try_iter().find_map(|command| match command {
                Command::Export { destination, .. } => Some(destination),
                _ => None,
            })
        };
        assert_eq!(exported(SaveOutcome::Cancelled), None);
        assert_eq!(ui.get_notice(), "Export cancelled");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

        let file = dir.path().join("chosen.csv");
        assert_eq!(
            exported(SaveOutcome::Chosen(file.clone())),
            Some(Destination::File(file))
        );
        assert_eq!(
            exported(SaveOutcome::Unavailable("no portal".into())),
            Some(Destination::Folder(dir.path().into()))
        );
        assert_eq!(ui.get_notice(), "Exporting…");

        // Another home search takes over while the chooser is open. The search
        // field is empty before and after, and the new session is attached.
        mailbox.submit(String::new(), None, true);
        assert_eq!(ui.get_query_text(), "");
        let file = dir.path().join("late.csv");
        assert_eq!(exported(SaveOutcome::Chosen(file)), None);
        assert!(ui.get_notice().contains("search changed"));
        // Or the window stops listing anything.
        let search = mailbox.generation();
        mailbox.cancel();
        assert!(!mailbox.current(search));
    }
    #[test]
    fn clipboard_files_escape_special_characters_and_preserve_cut_intent() {
        assert_eq!(
            clipboard_payload(&[PathBuf::from("/tmp/a b#%\n.txt")], false).unwrap(),
            "copy\nfile:///tmp/a%20b%23%25%0A.txt"
        );
        assert_eq!(
            clipboard_payload(&[PathBuf::from("/tmp/é.txt")], true).unwrap(),
            "cut\nfile:///tmp/%C3%A9.txt"
        );
        assert_eq!(
            clipboard_payload(&[PathBuf::from("/tmp/a"), PathBuf::from("/tmp/b c")], false)
                .unwrap(),
            "copy\nfile:///tmp/a\nfile:///tmp/b%20c"
        );
    }
    #[test]
    fn file_clipboard_offers_kde_and_gnome_copy_and_cut_formats() {
        for cut in [false, true] {
            let contents = file_clipboard(&[PathBuf::from("/tmp/a b.txt")], cut).unwrap();
            let formats: std::collections::HashMap<_, _> = contents
                .into_iter()
                .filter_map(|content| {
                    if let ClipboardContent::Other(mime, bytes) = content {
                        Some((mime, bytes))
                    } else {
                        None
                    }
                })
                .collect();
            assert_eq!(formats["text/uri-list"], b"file:///tmp/a%20b.txt\r\n");
            assert_eq!(
                formats["application/x-kde-cutselection"],
                if cut { b"1" } else { b"0" }
            );
            assert_eq!(
                formats[FILE_CLIPBOARD_TYPE],
                format!(
                    "{}\nfile:///tmp/a%20b.txt",
                    if cut { "cut" } else { "copy" }
                )
                .as_bytes()
            );
        }
    }
    #[test]
    fn file_clipboard_lists_every_highlighted_file() {
        let paths = [PathBuf::from("/tmp/a.txt"), PathBuf::from("/tmp/b.txt")];
        let contents = file_clipboard(&paths, false).unwrap();
        assert!(
            matches!(&contents[0], ClipboardContent::Text(text) if text == "/tmp/a.txt\n/tmp/b.txt")
        );
        assert!(matches!(
            &contents[1],
            ClipboardContent::Other(_, bytes) if bytes == b"file:///tmp/a.txt\r\nfile:///tmp/b.txt\r\n"
        ));
    }
    #[test]
    fn copied_names_leave_out_the_location() {
        let paths = ["/srv/a b.txt", "/srv/folder", "/"].map(PathBuf::from);
        assert_eq!(joined_names(&paths[..1]), "a b.txt");
        assert_eq!(joined_names(&paths), "a b.txt\nfolder\n/");
    }
    #[test]
    fn copied_paths_are_listed_one_per_line_in_order() {
        let paths = ["/srv/b.txt", "/srv/a b", "/a"].map(PathBuf::from);
        assert_eq!(joined_paths(&paths), "/srv/b.txt\n/srv/a b\n/a");
        assert_eq!(joined_paths(&paths[..1]), "/srv/b.txt");
    }
    #[test]
    fn items_inside_a_removed_folder_are_not_removed_again() {
        let paths = ["/a/b/c", "/a/b", "/a/bc", "/a/b/d/e"].map(PathBuf::from);
        assert_eq!(outermost(&paths), [&paths[1], &paths[2]]);
    }
    #[test]
    fn removal_summary_counts_successes_and_keeps_the_reason() {
        let error = io::Error::other("Could not move to Trash: full");
        assert_eq!(removal_summary(1, 1, false, None), "Moved to Trash");
        assert_eq!(removal_summary(3, 3, false, None), "Moved 3 items to Trash");
        assert_eq!(
            removal_summary(2, 2, true, None),
            "Deleted 2 items permanently"
        );
        assert_eq!(
            removal_summary(2, 3, false, Some(&error)),
            "Moved 2 of 3 items to Trash — Could not move to Trash: full"
        );
        assert_eq!(
            removal_summary(0, 1, false, Some(&error)),
            "Could not move to Trash: full"
        );
    }
    #[test]
    fn shared_folders_are_opened_once() {
        let paths = ["/a/1", "/b/2", "/a/3"].map(PathBuf::from);
        assert_eq!(
            distinct_targets(&paths, true),
            [Path::new("/a"), Path::new("/b")]
        );
        assert_eq!(distinct_targets(&paths, false).len(), 3);
    }
    #[test]
    fn launch_reports_early_failure_but_not_a_program_that_keeps_running() {
        assert!(launch(&mut Command::new("true")).is_ok());
        assert!(launch(&mut Command::new("false")).is_err());
        assert!(launch(&mut Command::new("/nonexistent/program")).is_err());
        let start = Instant::now();
        assert!(launch(Command::new("sleep").arg("3")).is_ok());
        assert!(start.elapsed() < Duration::from_secs(3));
    }
    #[test]
    fn open_with_and_terminal_reject_large_selections() {
        let paths: Vec<_> = (0..6)
            .map(|n| PathBuf::from(format!("/no/{n}/f")))
            .collect();
        assert!(file_action("open-with", &paths, &mut Vec::new()).is_err());
        assert!(file_action("terminal", &paths, &mut Vec::new()).is_err());
    }
    #[test]
    fn delete_summary_caps_long_ranges() {
        let paths: Vec<_> = (1..=7).map(|n| PathBuf::from(format!("/r/{n}"))).collect();
        assert_eq!(delete_summary(&paths[..1]), "/r/1");
        assert_eq!(
            delete_summary(&paths),
            "/r/1\n/r/2\n/r/3\n/r/4\n/r/5\n…and 2 more"
        );
    }
    #[test]
    fn permanent_delete_removes_files_and_folders_but_not_symlink_targets() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file.txt");
        std::fs::write(&file, "gone").unwrap();
        delete_permanently(&file).unwrap();
        assert!(!file.exists());
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(folder.join("nested")).unwrap();
        std::fs::write(folder.join("nested/a.txt"), "a").unwrap();
        delete_permanently(&folder).unwrap();
        assert!(!folder.exists());
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("keep.txt"), "keep").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        delete_permanently(&link).unwrap();
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("keep.txt")).unwrap(),
            "keep"
        );
        assert!(delete_permanently(&dir.path().join("missing")).is_err());
    }
    #[test]
    fn trash_failure_is_reported_without_deleting_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("keep.txt");
        std::fs::write(&file, "keep").unwrap();
        let gio = dir.path().join("gio");
        std::fs::write(&gio, "#!/bin/sh\necho 'Trash unavailable' >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&gio, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            trash_with(&file, &gio)
                .unwrap_err()
                .to_string()
                .contains("Trash unavailable")
        );
        assert!(file.exists());
    }
}
