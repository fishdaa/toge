//! The Properties dialog: one item's metadata, and its SHA-256 on request.
use sha2::{Digest, Sha256};
use slint::ComponentHandle;
use std::ffi::CStr;
use std::fmt::Write as _;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Start of a file read to recognize its type.
const SNIFF_LEN: u64 = 512;
const HASH_CHUNK: usize = 1024 * 1024;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
struct Row {
    label: &'static str,
    value: String,
    warning: bool,
}

#[derive(Debug)]
struct Details {
    name: String,
    rows: Vec<Row>,
    /// Whether the item, or what it links to, is a regular file.
    can_hash: bool,
}

/// `rwxr-xr-x`, with `s` and `t` where the special bits are set.
fn permission_text(mode: u32) -> String {
    let mut text = String::with_capacity(9);
    for (shift, special, set) in [(6, 0o4000, 's'), (3, 0o2000, 's'), (0, 0o1000, 't')] {
        let bits = mode >> shift;
        text.push(if bits & 4 == 0 { '-' } else { 'r' });
        text.push(if bits & 2 == 0 { '-' } else { 'w' });
        text.push(match (mode & special != 0, bits & 1 != 0) {
            (false, false) => '-',
            (false, true) => 'x',
            (true, true) => set,
            (true, false) => set.to_ascii_uppercase(),
        });
    }
    text
}

/// "12,345 bytes (12.1 KB)"
fn size_text(size: u64) -> String {
    let grouped = crate::format::group_digits(usize::try_from(size).unwrap_or(usize::MAX));
    match size {
        1 => "1 byte".into(),
        0..1024 => format!("{grouped} bytes"),
        _ => format!("{grouped} bytes ({})", crate::format::format_size(size)),
    }
}

fn time_text(time: io::Result<SystemTime>) -> String {
    let seconds = time
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|age| i64::try_from(age.as_secs()).ok());
    match seconds.map(|unix| (unix, crate::format::format_time(unix))) {
        Some((unix, minutes)) if !minutes.is_empty() => {
            format!("{minutes}:{:02}", unix.rem_euclid(60))
        }
        _ => "Not recorded".into(),
    }
}

/// Run a `getpwuid_r`-style lookup, growing its buffer as far as it asks.
fn account_name(id: u32, lookup: impl Fn(&mut [libc::c_char]) -> (i32, Option<String>)) -> String {
    let mut buffer = vec![0; 1024];
    loop {
        match lookup(&mut buffer) {
            (libc::ERANGE, _) if buffer.len() < 1024 * 1024 => buffer.resize(buffer.len() * 4, 0),
            (_, Some(name)) => return format!("{name} ({id})"),
            _ => return id.to_string(),
        }
    }
}

fn user_name(uid: u32) -> String {
    account_name(uid, |buffer| {
        // SAFETY: an all-zero passwd is valid, the buffer's real length is passed,
        // and the name is copied before the buffer is used again.
        unsafe {
            let mut entry: libc::passwd = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let (start, len) = (buffer.as_mut_ptr(), buffer.len());
            let code = libc::getpwuid_r(uid, &raw mut entry, start, len, &raw mut found);
            let name = (!found.is_null())
                .then(|| CStr::from_ptr(entry.pw_name).to_string_lossy().into_owned());
            (code, name)
        }
    })
}

fn group_name(gid: u32) -> String {
    account_name(gid, |buffer| {
        // SAFETY: as in `user_name`.
        unsafe {
            let mut entry: libc::group = std::mem::zeroed();
            let mut found = std::ptr::null_mut();
            let (start, len) = (buffer.as_mut_ptr(), buffer.len());
            let code = libc::getgrgid_r(gid, &raw mut entry, start, len, &raw mut found);
            let name = (!found.is_null())
                .then(|| CStr::from_ptr(entry.gr_name).to_string_lossy().into_owned());
            (code, name)
        }
    })
}

/// The type a file's first bytes give away.
fn magic_type(head: &[u8]) -> Option<&'static str> {
    const MAGIC: &[(&[u8], &str)] = &[
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"GIF87a", "image/gif"),
        (b"GIF89a", "image/gif"),
        (b"%PDF-", "application/pdf"),
        (b"\x7fELF", "application/x-executable"),
        (b"fLaC", "audio/flac"),
        (b"SQLite format 3\0", "application/vnd.sqlite3"),
        (b"7z\xbc\xaf\x27\x1c", "application/x-7z-compressed"),
        (b"\xfd7zXZ\0", "application/x-xz"),
        (b"\x28\xb5\x2f\xfd", "application/zstd"),
        (b"\x1f\x8b", "application/gzip"),
        (b"PK\x03\x04", "application/zip"),
        (b"#!", "text/x-script"),
    ];
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP") {
        return Some("image/webp");
    }
    MAGIC
        .iter()
        .find(|(magic, _)| head.starts_with(magic))
        .map(|(_, mime)| *mime)
}

/// Types that many more specific formats are built on, so the name knows better.
fn is_container(mime: &str) -> bool {
    matches!(
        mime,
        "application/zip"
            | "application/gzip"
            | "application/zstd"
            | "application/x-xz"
            | "application/x-executable"
            | "application/vnd.sqlite3"
            | "text/x-script"
    )
}

/// Look `name` up in a shared-mime-info `globs2` file, whose lines read
/// `weight:type:pattern` with an optional `:cs` for patterns that match case.
/// Longer patterns win, then heavier ones.
fn glob_type(globs: &str, name: &str) -> Option<String> {
    let lowercase = name.to_lowercase();
    let mut best: Option<((usize, u32), &str)> = None;
    for line in globs.lines().filter(|line| !line.starts_with('#')) {
        let mut fields = line.splitn(4, ':');
        let (Some(weight), Some(mime), Some(pattern)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (pattern, name) = if fields.next() == Some("cs") {
            (pattern.to_string(), name)
        } else {
            (pattern.to_lowercase(), lowercase.as_str())
        };
        let matches = match pattern.strip_prefix('*') {
            Some(suffix) => !suffix.contains(['*', '?', '[']) && name.ends_with(suffix),
            None => name == pattern,
        };
        let rank = (pattern.len(), weight.parse().unwrap_or(0));
        if matches && best.is_none_or(|(best, _)| rank > best) {
            best = Some((rank, mime));
        }
    }
    best.map(|(_, mime)| mime.to_string())
}

/// The type the desktop's MIME database gives this file name.
fn name_type(name: &str) -> Option<String> {
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    std::env::split_paths(&dirs)
        .filter_map(|dir| std::fs::read_to_string(dir.join("mime/globs2")).ok())
        .find_map(|globs| glob_type(&globs, name))
}

/// Best guess from the contents, then the name, then whether it reads as text.
fn mime_type(name: &str, head: Option<&[u8]>) -> String {
    let magic = head.and_then(magic_type);
    if let Some(magic) = magic.filter(|magic| !is_container(magic)) {
        return magic.into();
    }
    name_type(name)
        .or_else(|| magic.map(Into::into))
        .unwrap_or_else(|| {
            match head {
                Some([]) => "application/x-zerosize",
                Some(head) if !head.contains(&0) => "text/plain",
                _ => "application/octet-stream",
            }
            .into()
        })
}

/// Open a regular file for reading, without waiting on a pipe or device that
/// took its place.
fn open_file(path: &Path) -> io::Result<(File, Metadata)> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if metadata.is_file() {
        Ok((file, metadata))
    } else {
        Err(io::Error::other("This is not a regular file"))
    }
}

fn read_head(path: &Path) -> Option<Vec<u8>> {
    let mut head = Vec::new();
    let (file, _) = open_file(path).ok()?;
    file.take(SNIFF_LEN).read_to_end(&mut head).ok()?;
    Some(head)
}

fn type_text(path: &Path, name: &str, metadata: &Metadata) -> String {
    let kind = metadata.file_type();
    if kind.is_file() {
        return format!("File · {}", mime_type(name, read_head(path).as_deref()));
    }
    if kind.is_dir() {
        "Folder · inode/directory"
    } else if kind.is_symlink() {
        "Symbolic link · inode/symlink"
    } else if kind.is_fifo() {
        "Named pipe · inode/fifo"
    } else if kind.is_socket() {
        "Socket · inode/socket"
    } else if kind.is_block_device() {
        "Block device · inode/blockdevice"
    } else {
        "Character device · inode/chardevice"
    }
    .into()
}

/// Read the metadata of `path` itself; a symbolic link is not followed.
fn collect(path: &Path) -> io::Result<Details> {
    let metadata = std::fs::symlink_metadata(path)?;
    let name = path
        .file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned();
    let row = |label, value| Row {
        label,
        value,
        warning: false,
    };
    let mode = metadata.mode() & 0o7777;
    let mut rows = vec![
        row("Name", name.clone()),
        row("Full path", path.to_string_lossy().into_owned()),
        row("Type", type_text(path, &name, &metadata)),
    ];
    let mut can_hash = metadata.is_file();
    if metadata.is_symlink() {
        let target = std::fs::read_link(path)?;
        let found = std::fs::metadata(path);
        can_hash = found.as_ref().is_ok_and(Metadata::is_file);
        rows.push(Row {
            label: "Link target",
            value: if found.is_ok() {
                target.display().to_string()
            } else {
                format!("{} (not reachable)", target.display())
            },
            warning: found.is_err(),
        });
    }
    rows.push(row(
        "Size",
        if metadata.is_dir() {
            "Not calculated for folders".into()
        } else {
            size_text(metadata.len())
        },
    ));
    rows.extend([
        row(
            "Permissions",
            format!("{} ({mode:04o})", permission_text(mode)),
        ),
        row("Owner", user_name(metadata.uid())),
        row("Group", group_name(metadata.gid())),
        row("Created", time_text(metadata.created())),
        row("Modified", time_text(metadata.modified())),
        row("Accessed", time_text(metadata.accessed())),
    ]);
    Ok(Details {
        name,
        rows,
        can_hash,
    })
}

/// Hash the file, or return `None` once `current` turns false. Reads no more
/// than the size the file had at the start, so one that keeps growing ends too.
fn sha256(
    path: &Path,
    current: impl Fn() -> bool,
    mut progress: impl FnMut(u64, u64),
) -> io::Result<Option<String>> {
    let (mut file, before) = open_file(path)?;
    let total = before.len();
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; HASH_CHUNK];
    let mut done = 0;
    loop {
        if !current() {
            return Ok(None);
        }
        let read = match file.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            read => read?,
        };
        if read == 0 {
            break;
        }
        done += read as u64;
        if done > total {
            break;
        }
        hasher.update(&buffer[..read]);
        progress(done, total);
    }
    let after = file.metadata()?;
    if done != total || after.len() != total || after.modified().ok() != before.modified().ok() {
        return Err(io::Error::other("The file changed while it was read"));
    }
    let mut text = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(text, "{byte:02x}");
    }
    Ok(Some(text))
}

/// Start a request for the dialog, which outdates all earlier ones.
fn begin_request(ui: &crate::AppWindow) -> i32 {
    let request = ui.get_properties_request().wrapping_add(1);
    ui.set_properties_request(request);
    request
}

/// Open the dialog for `path` once its metadata has been read.
pub fn show(ui: &crate::AppWindow, path: PathBuf) {
    let request = begin_request(ui);
    let weak = ui.as_weak();
    // Reading metadata may be slow on network filesystems.
    std::thread::spawn(move || {
        let details = collect(&path);
        let _ = weak.upgrade_in_event_loop(move |ui| present(&ui, request, &path, details));
    });
}

/// Show the answer to `request`, unless a newer request was made or a dialog
/// opened meanwhile. Nothing is changed then, because an open Properties dialog
/// must keep showing the file that it would hash.
fn present(ui: &crate::AppWindow, request: i32, path: &Path, details: io::Result<Details>) {
    if ui.get_properties_request() != request || ui.get_modal_open() {
        return;
    }
    let details = match details {
        Ok(details) => details,
        Err(error) => {
            ui.invoke_show_notice(format!("Could not read properties: {error}").into());
            return;
        }
    };
    let rows: Vec<_> = details
        .rows
        .into_iter()
        .map(|row| crate::DiagnosticRow {
            label: row.label.into(),
            value: row.value.into(),
            warning: row.warning,
        })
        .collect();
    ui.set_properties_rows(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
    ui.set_properties_name(details.name.into());
    ui.set_properties_can_hash(details.can_hash);
    ui.invoke_open_properties(path.to_string_lossy().into_owned().into());
}

/// Stops a running hash when the dialog closes or its window goes away.
struct Hashing(Arc<AtomicU64>);
impl Hashing {
    fn advance(&self) -> u64 {
        self.0.fetch_add(1, Ordering::AcqRel) + 1
    }
}
impl Drop for Hashing {
    fn drop(&mut self) {
        self.advance();
    }
}

pub fn connect(ui: &crate::AppWindow) {
    let serial = Arc::new(AtomicU64::new(0));
    let hashing = Hashing(serial.clone());
    let weak = ui.as_weak();
    ui.on_properties_hash_stopped(move || {
        serial.fetch_add(1, Ordering::AcqRel);
        if let Some(ui) = weak.upgrade() {
            ui.set_properties_hashing(false);
            ui.set_properties_hash_status("".into());
        }
    });
    let weak = ui.as_weak();
    ui.on_properties_hash_started(move || {
        let Some(ui) = weak.upgrade() else { return };
        let id = hashing.advance();
        let serial = hashing.0.clone();
        ui.set_properties_hash("".into());
        ui.set_properties_hash_status("Reading…".into());
        ui.set_properties_hashing(true);
        let path = PathBuf::from(ui.get_properties_path().as_str());
        let weak = weak.clone();
        std::thread::spawn(move || {
            let post = |update: Box<dyn FnOnce(&crate::AppWindow) + Send>| {
                let serial = serial.clone();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if serial.load(Ordering::Acquire) == id {
                        update(&ui);
                    }
                });
            };
            let mut shown = Instant::now();
            let outcome = sha256(
                &path,
                || serial.load(Ordering::Acquire) == id,
                |done, total| {
                    if shown.elapsed() >= PROGRESS_INTERVAL {
                        shown = Instant::now();
                        let percent = u128::from(done) * 100 / u128::from(total.max(1));
                        post(Box::new(move |ui| {
                            ui.set_properties_hash_status(format!("Reading… {percent}%").into());
                        }));
                    }
                },
            );
            post(Box::new(move |ui| {
                ui.set_properties_hashing(false);
                ui.set_properties_hash_status("".into());
                match outcome {
                    Ok(Some(hash)) => ui.set_properties_hash(hash.into()),
                    Ok(None) => {}
                    Err(error) => ui.set_properties_hash_status(
                        format!("Could not compute SHA-256: {error}").into(),
                    ),
                }
            }));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn value<'a>(details: &'a Details, label: &str) -> &'a str {
        let row = details.rows.iter().find(|row| row.label == label);
        &row.unwrap_or_else(|| panic!("no {label} row")).value
    }

    #[test]
    fn permissions_show_every_bit() {
        for (mode, text) in [
            (0o755, "rwxr-xr-x"),
            (0o640, "rw-r-----"),
            (0o000, "---------"),
            (0o4755, "rwsr-xr-x"),
            (0o2644, "rw-r-Sr--"),
            (0o1777, "rwxrwxrwt"),
            (0o1666, "rw-rw-rwT"),
        ] {
            assert_eq!(permission_text(mode), text);
        }
    }

    #[test]
    fn sizes_show_exact_bytes_and_a_rounded_value() {
        assert_eq!(size_text(0), "0 bytes");
        assert_eq!(size_text(1), "1 byte");
        assert_eq!(size_text(1023), "1,023 bytes");
        assert_eq!(size_text(1_234_567), "1,234,567 bytes (1.2 MB)");
    }

    #[test]
    fn types_come_from_contents_then_name_then_text() {
        assert_eq!(
            mime_type("photo.txt", Some(b"\x89PNG\r\n\x1a\n")),
            "image/png"
        );
        assert_eq!(mime_type("no-extension", Some(b"hello")), "text/plain");
        assert_eq!(
            mime_type("no-extension", Some(b"a\0b")),
            "application/octet-stream"
        );
        assert_eq!(
            mime_type("no-extension", Some(b"PK\x03\x04")),
            "application/zip"
        );
        let globs = "# comment\n50:application/gzip:*.gz\n50:application/x-compressed-tar:*.tar.gz\n\
                     50:text/x-makefile:makefile\n50:text/x-c++src:*.C:cs\n50:text/x-csrc:*.c\n";
        let named = |name| glob_type(globs, name);
        assert_eq!(
            named("a.TAR.gz").as_deref(),
            Some("application/x-compressed-tar")
        );
        assert_eq!(named("Makefile").as_deref(), Some("text/x-makefile"));
        assert_eq!(named("main.c").as_deref(), Some("text/x-csrc"));
        assert_eq!(named("main.C").as_deref(), Some("text/x-c++src"));
        assert_eq!(named("notes"), None);
    }

    #[test]
    fn details_describe_files_folders_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("report.bin");
        std::fs::write(&file, vec![0; 2048]).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let details = collect(&file).unwrap();
        assert!(details.can_hash);
        assert_eq!(value(&details, "Name"), "report.bin");
        assert_eq!(value(&details, "Full path"), file.to_str().unwrap());
        assert_eq!(value(&details, "Size"), "2,048 bytes (2.0 KB)");
        assert_eq!(value(&details, "Permissions"), "rw-r----- (0640)");
        let uid = std::fs::metadata(&file).unwrap().uid().to_string();
        assert!(value(&details, "Owner").contains(&uid));
        // "2026-12-23 12:42:10"
        assert_eq!(value(&details, "Modified").len(), 19);
        assert!(details.rows.iter().all(|row| row.label != "Link target"));

        let folder = collect(dir.path()).unwrap();
        assert!(!folder.can_hash && value(&folder, "Type").starts_with("Folder"));

        let link = dir.path().join("link");
        std::os::unix::fs::symlink("report.bin", &link).unwrap();
        let details = collect(&link).unwrap();
        assert!(details.can_hash);
        assert_eq!(value(&details, "Link target"), "report.bin");
        std::fs::remove_file(&file).unwrap();
        let details = collect(&link).unwrap();
        assert!(!details.can_hash && value(&details, "Link target").contains("not reachable"));
        assert!(collect(&file).is_err());
    }

    #[test]
    fn late_answers_do_not_replace_a_newer_request_or_an_open_dialog() {
        use slint::Model;
        crate::preview::headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        connect(&ui);
        let answer = |request, name: &str, can_hash| {
            let details = Details {
                name: name.into(),
                rows: vec![Row {
                    label: "Name",
                    value: name.into(),
                    warning: false,
                }],
                can_hash,
            };
            present(&ui, request, &Path::new("/r").join(name), Ok(details));
        };
        let assert_shown = |name: &str| {
            assert_eq!(ui.get_properties_path(), format!("/r/{name}"));
            assert_eq!(ui.get_properties_name(), name);
            assert_eq!(ui.get_properties_rows().row_data(0).unwrap().value, name);
            assert!(ui.get_properties_can_hash());
        };
        let slow = begin_request(&ui);
        let fast = begin_request(&ui);
        // The older answer arrives first: the dialog waits for the newer one.
        answer(slow, "old", false);
        assert_eq!(ui.get_properties_path(), "");
        assert_eq!(ui.get_properties_name(), "");
        answer(fast, "new", true);
        assert_shown("new");
        // It arrives last, or fails.
        answer(slow, "old", false);
        let failed = Err(io::Error::other("gone"));
        present(&ui, slow, Path::new("/r/old"), failed);
        assert_shown("new");
        assert_eq!(ui.get_notice(), "");
        // Even the newest answer leaves an open dialog alone.
        let newest = begin_request(&ui);
        answer(newest, "newest", false);
        assert_shown("new");
        ui.invoke_close_properties();
        let next = begin_request(&ui);
        answer(next, "next", true);
        assert_shown("next");
    }

    #[test]
    fn unknown_accounts_show_their_number() {
        assert_eq!(user_name(0), "root (0)");
        assert_eq!(group_name(4_294_000_123), "4294000123");
    }

    #[test]
    fn sha256_matches_known_values_and_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("abc");
        let hash = |path: &Path| sha256(path, || true, |_, _| {});
        std::fs::write(&path, "").unwrap();
        assert_eq!(
            hash(&path).unwrap().unwrap(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        std::fs::write(&path, "abc").unwrap();
        assert_eq!(
            hash(&path).unwrap().unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // More than one chunk, cancelled after the first.
        std::fs::write(&path, vec![b'a'; HASH_CHUNK * 3]).unwrap();
        let read = std::cell::Cell::new(0);
        let outcome = sha256(&path, || read.get() == 0, |done, _| read.set(done)).unwrap();
        assert_eq!(outcome, None);
        assert_eq!(read.get(), HASH_CHUNK as u64);
        assert!(hash(dir.path()).is_err());
        assert!(hash(&dir.path().join("missing")).is_err());
    }

    #[test]
    fn sha256_rejects_a_file_that_grows_while_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("log");
        std::fs::write(&path, "start").unwrap();
        let grow = |_, _| {
            let mut file = OpenOptions::new().append(true).open(&path).unwrap();
            io::Write::write_all(&mut file, b"more").unwrap();
        };
        let error = sha256(&path, || true, grow).unwrap_err();
        assert!(error.to_string().contains("changed"));
    }
}
