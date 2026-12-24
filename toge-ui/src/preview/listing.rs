//! Bounded, read-only listings of folders and archives.
use super::{
    AtomicU64, Command, Duration, File, Instant, Ordering, Path, Preview, RENDER_TIMEOUT, Read,
    ScratchDir, Stdio, file_details, format_bytes, fs, read_output, run_stdout,
};
use std::fmt::Write as _;
use std::time::SystemTime;

const MAX_ENTRIES: usize = 200;
const MAX_NAME: usize = 512;
const MAX_LISTING_BYTES: u64 = 1024 * 1024;
const FOLDER_TIMEOUT: Duration = Duration::from_secs(2);
const SCRIPT: &str = include_str!("archive.py");

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Listing {
    pub summary: String,
    pub entries: Vec<Entry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Entry {
    pub name: String,
    pub detail: String,
    pub folder: bool,
}

impl Listing {
    pub(super) fn memory(&self) -> usize {
        self.entries
            .iter()
            .map(|entry| size_of::<Entry>() + entry.name.len() + entry.detail.len())
            .sum()
    }
}

pub(super) fn model(entries: Vec<Entry>) -> slint::ModelRc<crate::PreviewEntry> {
    slint::ModelRc::new(slint::VecModel::from(
        entries
            .into_iter()
            .map(|entry| crate::PreviewEntry {
                name: entry.name.into(),
                detail: entry.detail.into(),
                folder: entry.folder,
            })
            .collect::<Vec<_>>(),
    ))
}

fn clean(name: &str) -> String {
    name.chars()
        .take(MAX_NAME)
        .map(|ch| if ch.is_control() { '�' } else { ch })
        .collect()
}

/// "1 file", "3 files", or "200+ files" when more were left unread.
fn count(number: usize, singular: &str, plural: &str, more: bool) -> String {
    let word = if number == 1 && !more {
        singular
    } else {
        plural
    };
    format!("{number}{} {word}", if more { "+" } else { "" })
}

pub(super) fn load_folder(
    path: &Path,
    request: u64,
    serial: &AtomicU64,
) -> Result<Preview, &'static str> {
    let started = Instant::now();
    let mut children = Vec::new();
    let mut more = false;
    let (mut folders, mut size) = (0, 0_u64);
    for child in fs::read_dir(path).map_err(|_| "Cannot open folder")? {
        if serial.load(Ordering::Acquire) != request {
            return Err("Preview cancelled");
        }
        if children.len() == MAX_ENTRIES || started.elapsed() > FOLDER_TIMEOUT {
            more = true;
            break;
        }
        let Ok(child) = child else { continue };
        // This does not follow links, which may point to slow or missing places.
        let metadata = child.metadata().ok();
        let folder = metadata.as_ref().is_some_and(fs::Metadata::is_dir);
        let detail = match &metadata {
            Some(info) if info.is_dir() => "Folder".to_owned(),
            Some(info) if info.is_symlink() => "Link".to_owned(),
            Some(info) => {
                size = size.saturating_add(info.len());
                format_bytes(info.len())
            }
            None => String::new(),
        };
        folders += usize::from(folder);
        children.push((
            metadata
                .and_then(|info| info.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH),
            Entry {
                name: clean(&child.file_name().to_string_lossy()),
                detail,
                folder,
            },
        ));
    }
    // Most recently changed first.
    children.sort_by(|(left_time, left), (right_time, right)| {
        right_time
            .cmp(left_time)
            .then_with(|| left.name.cmp(&right.name))
    });
    let summary = if children.is_empty() {
        "Empty folder".to_owned()
    } else {
        format!(
            "{} · {} · {} · {}{}",
            count(children.len(), "item", "items", more),
            count(folders, "folder", "folders", more),
            count(children.len() - folders, "file", "files", more),
            format_bytes(size),
            if more { "+" } else { "" }
        )
    };
    Ok(Preview::Listing(Listing {
        summary,
        entries: children.into_iter().map(|(_, entry)| entry).collect(),
    }))
}

/// Archive type from the file name, or `None` for other files.
pub(super) fn archive_type(path: &Path) -> Option<&'static str> {
    let name = Path::new(path.file_name()?).to_str()?.to_ascii_lowercase();
    let name = Path::new(&name);
    let extension = name.extension()?.to_str()?;
    let tarball = Path::new(name.file_stem()?).extension() == Some("tar".as_ref());
    match extension {
        "zip" => Some("zip"),
        "7z" => Some("7z"),
        "tar" => Some("tar"),
        "tgz" => Some("tar.gz"),
        "gz" if tarball => Some("tar.gz"),
        "txz" => Some("tar.xz"),
        "xz" if tarball => Some("tar.xz"),
        "tzst" => Some("tar.zst"),
        "zst" if tarball => Some("tar.zst"),
        "tbz2" => Some("tar.bz2"),
        "bz2" if tarball => Some("tar.bz2"),
        _ => None,
    }
}

struct Contents {
    entries: Vec<(String, u64, bool)>,
    count: usize,
    size: u64,
    complete: bool,
}

pub(super) fn load_archive(
    path: &Path,
    request: u64,
    serial: &AtomicU64,
) -> Result<Preview, &'static str> {
    let archive_type = archive_type(path).ok_or("Archive type is unsupported")?;
    let archive_size = fs::metadata(path).map_err(|_| "File is unavailable")?.len();
    // An absolute path cannot be mistaken for an option, a list file or a remote host.
    let absolute = std::path::absolute(path).map_err(|_| "File is unavailable")?;
    let scratch = ScratchDir::new().map_err(|_| "Cannot prepare archive preview")?;
    let contents = list_archive(&absolute, archive_type, &scratch, request, serial)?;
    let more = !contents.complete;
    let mut summary = if contents.count == 0 && !more {
        "Empty archive".to_owned()
    } else {
        format!(
            "{} · {}{} unpacked",
            count(contents.count, "entry", "entries", more),
            format_bytes(contents.size),
            if more { "+" } else { "" }
        )
    };
    let _ = write!(summary, " · {}", file_details(archive_type, archive_size));
    if contents.complete && contents.count > contents.entries.len() {
        let _ = write!(summary, " · first {} shown", contents.entries.len());
    }
    Ok(Preview::Listing(Listing {
        summary,
        entries: contents
            .entries
            .into_iter()
            .map(|(name, size, folder)| Entry {
                name: clean(&name),
                detail: if folder {
                    "Folder".to_owned()
                } else {
                    format_bytes(size)
                },
                folder,
            })
            .collect(),
    }))
}

fn list_archive(
    path: &Path,
    archive_type: &str,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
) -> Result<Contents, &'static str> {
    if archive_type == "7z" {
        return list_7z(path, scratch, request, serial);
    }
    match list_python(path, archive_type, scratch, request, serial) {
        Err("Python 3 unavailable") => {}
        result => return result,
    }
    let mut command;
    let columns = if archive_type == "zip" {
        command = Command::new("unzip");
        command.arg("-Z").arg(path);
        // Mode, version, system, size, type, method, date, time, name.
        (3, 8)
    } else {
        command = Command::new("tar");
        command.env_remove("TAR_OPTIONS").arg("-tvf").arg(path);
        // Mode, owner, size, date, time, name.
        (2, 5)
    };
    command.env("LC_ALL", "C.UTF-8");
    let (text, complete) = run_listing(
        command,
        scratch,
        request,
        serial,
        "Install Python 3, tar or unzip to preview archives",
    )?;
    Ok(collect(
        text.lines()
            .filter_map(|line| parse_columns(line, columns.0, columns.1)),
        complete,
    ))
}

fn list_python(
    path: &Path,
    archive_type: &str,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
) -> Result<Contents, &'static str> {
    let output = scratch.join("listing.json");
    let mut command = Command::new("python3");
    command
        .args(["-I", "-c", SCRIPT])
        .arg(path)
        .arg(archive_type)
        .stdin(Stdio::null());
    run_stdout(
        command,
        &output,
        MAX_LISTING_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        "Python 3 unavailable",
        "Cannot read archive",
    )?;
    parse_json(&read_output(&output, MAX_LISTING_BYTES)?).ok_or("Cannot read archive")
}

fn parse_json(bytes: &[u8]) -> Option<Contents> {
    let value: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    Some(Contents {
        entries: value["entries"]
            .as_array()?
            .iter()
            .take(MAX_ENTRIES)
            .map(|entry| {
                Some((
                    entry[0].as_str()?.to_owned(),
                    entry[1].as_u64()?,
                    entry[2].as_bool()?,
                ))
            })
            .collect::<Option<_>>()?,
        count: usize::try_from(value["count"].as_u64()?).ok()?,
        size: value["size"].as_u64()?,
        complete: value["complete"].as_bool()?,
    })
}

fn list_7z(
    path: &Path,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
) -> Result<Contents, &'static str> {
    for executable in ["7z", "7zz", "7za"] {
        let mut command = Command::new(executable);
        // Technical listing without headers; no wildcard matching on the archive name.
        command
            .args(["l", "-slt", "-ba", "-spd", "-sccUTF-8", "--"])
            .arg(path);
        match run_listing(command, scratch, request, serial, "7-Zip unavailable") {
            Err("7-Zip unavailable") => {}
            Err(error) => return Err(error),
            Ok((text, complete)) => return Ok(collect(parse_7z(&text), complete)),
        }
    }
    Err("Install 7-Zip to preview 7z archives")
}

/// Runs a listing tool. A listing cut off at the size limit is still useful.
fn run_listing(
    mut command: Command,
    scratch: &ScratchDir,
    request: u64,
    serial: &AtomicU64,
    unavailable: &'static str,
) -> Result<(String, bool), &'static str> {
    let output = scratch.join("listing.txt");
    command.stdin(Stdio::null());
    let complete = match run_stdout(
        command,
        &output,
        MAX_LISTING_BYTES,
        RENDER_TIMEOUT,
        request,
        serial,
        unavailable,
        "Cannot read archive",
    ) {
        Ok(()) => true,
        Err("Preview output too large") => false,
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    File::open(output)
        .map_err(|_| "Cannot read archive")?
        .take(MAX_LISTING_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|_| "Cannot read archive")?;
    if !complete {
        // The last line may be incomplete.
        let end = bytes.iter().rposition(|byte| *byte == b'\n').unwrap_or(0);
        bytes.truncate(end);
    }
    Ok((String::from_utf8_lossy(&bytes).into_owned(), complete))
}

fn collect(all: impl IntoIterator<Item = (String, u64, bool)>, complete: bool) -> Contents {
    let mut contents = Contents {
        entries: Vec::new(),
        count: 0,
        size: 0,
        complete,
    };
    for entry in all {
        contents.count += 1;
        contents.size = contents.size.saturating_add(entry.1);
        if contents.entries.len() < MAX_ENTRIES {
            contents.entries.push(entry);
        }
    }
    contents
}

fn parse_7z(text: &str) -> Vec<(String, u64, bool)> {
    let mut entries: Vec<(String, u64, bool)> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        if key == "Path" {
            entries.push((value.to_owned(), 0, false));
        } else if let Some(entry) = entries.last_mut() {
            match key {
                "Size" => entry.1 = value.parse().unwrap_or(0),
                "Attributes" => entry.2 = value.starts_with('D'),
                "Folder" => entry.2 |= value == "+",
                _ => {}
            }
        }
    }
    entries
}

/// Parses one `ls -l` style line, given the positions of its size and name.
fn parse_columns(line: &str, size: usize, name: usize) -> Option<(String, u64, bool)> {
    if !line.starts_with(['-', 'd', 'l', 'h', '?']) {
        return None;
    }
    let mut rest = line;
    let mut length = 0;
    for column in 0..name {
        let (value, tail) = rest.split_once(' ')?;
        if column == size {
            length = value.parse().ok()?;
        }
        rest = tail.trim_start_matches(' ');
    }
    let folder = line.starts_with('d') || rest.ends_with('/');
    Some((rest.to_owned(), length, folder))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preview::tools;
    use std::ffi::OsStr;

    fn listing(preview: Preview) -> Listing {
        let Preview::Listing(listing) = preview else {
            panic!("listing expected")
        };
        listing
    }

    fn row<'a>(listing: &'a Listing, name: &str) -> &'a Entry {
        listing
            .entries
            .iter()
            .find(|entry| entry.name.trim_end_matches('/') == name)
            .unwrap_or_else(|| panic!("{name} missing from {listing:?}"))
    }

    #[test]
    fn folder_shows_counts_sizes_and_recent_children_first() {
        let dir = tempfile::tempdir().unwrap();
        let serial = AtomicU64::new(1);
        let empty = listing(load_folder(dir.path(), 1, &serial).unwrap());
        assert_eq!(empty.summary, "Empty folder");
        for (name, bytes, age) in [("old.txt", 1024, 100), ("new.txt", 512, 10)] {
            let path = dir.path().join(name);
            fs::write(&path, vec![0; bytes]).unwrap();
            File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/ignored"), vec![0; 4096]).unwrap();
        std::os::unix::fs::symlink("/missing", dir.path().join("link")).unwrap();
        let folder = listing(load_folder(dir.path(), 1, &serial).unwrap());
        assert_eq!(folder.summary, "4 items · 1 folder · 3 files · 1.5 KB");
        let position = |name| {
            folder
                .entries
                .iter()
                .position(|entry| entry.name == name)
                .unwrap()
        };
        assert!(position("new.txt") < position("old.txt"));
        assert_eq!(row(&folder, "old.txt").detail, "1.0 KB");
        assert!(row(&folder, "sub").folder);
        assert_eq!(row(&folder, "link").detail, "Link");
        assert!(load_folder(dir.path(), 1, &AtomicU64::new(2)).is_err());
        assert!(load_folder(&dir.path().join("gone"), 1, &serial).is_err());
    }

    #[test]
    fn huge_folder_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        for index in 0..=MAX_ENTRIES {
            File::create(dir.path().join(index.to_string())).unwrap();
        }
        let folder = listing(load_folder(dir.path(), 1, &AtomicU64::new(1)).unwrap());
        assert_eq!(folder.entries.len(), MAX_ENTRIES);
        assert!(folder.summary.starts_with("200+ items"));
    }

    #[test]
    fn archive_names_are_classified() {
        for (name, expected) in [
            ("a.ZIP", Some("zip")),
            ("a.tar", Some("tar")),
            ("a.tar.gz", Some("tar.gz")),
            ("a.TGZ", Some("tar.gz")),
            ("a.tar.xz", Some("tar.xz")),
            ("a.tar.zst", Some("tar.zst")),
            ("a.7z", Some("7z")),
            ("a.gz", None),
            ("tar.gz", None),
            ("a.txt", None),
        ] {
            assert_eq!(archive_type(Path::new(name)), expected, "{name}");
        }
    }

    const MAKE_ARCHIVE: &str = r"
import io, sys, tarfile, zipfile
path, kind, extra = sys.argv[1], sys.argv[2], int(sys.argv[3])
names = [('docs/read me.txt', 1536), ('-rf', 3)] + [(f'n{i}', 1) for i in range(extra)]
if kind == 'zip':
    with zipfile.ZipFile(path, 'w', zipfile.ZIP_DEFLATED) as archive:
        archive.writestr('docs/', b'')
        for name, size in names: archive.writestr(name, b'x' * size)
else:
    with tarfile.open(path, 'w:' + kind) as archive:
        folder = tarfile.TarInfo('docs'); folder.type = tarfile.DIRTYPE; archive.addfile(folder)
        for name, size in names:
            info = tarfile.TarInfo(name); info.size = size
            archive.addfile(info, io.BytesIO(b'x' * size))
";

    fn make(path: &Path, kind: &str, extra: usize) {
        assert!(
            Command::new("python3")
                .args(["-I", "-c", MAKE_ARCHIVE])
                .arg(path)
                .args([kind, &extra.to_string()])
                .status()
                .unwrap()
                .success()
        );
    }

    fn assert_sample(listing: &Listing) {
        assert!(
            listing.summary.starts_with("3 entries · 1.5 KB unpacked"),
            "{}",
            listing.summary
        );
        assert!(row(listing, "docs").folder);
        assert_eq!(row(listing, "docs/read me.txt").detail, "1.5 KB");
        assert_eq!(row(listing, "-rf").detail, "3 B");
    }

    #[test]
    fn zip_and_tarballs_list_entries_without_extracting() {
        if !tools::available(OsStr::new("python3")) {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let serial = AtomicU64::new(1);
        for (name, kind) in [
            ("-odd [name]*.zip", "zip"),
            ("host:a.tar", ""),
            ("a.tar.gz", "gz"),
            ("a.tar.xz", "xz"),
        ] {
            let path = dir.path().join(name);
            make(&path, kind, 0);
            assert_sample(&listing(load_archive(&path, 1, &serial).unwrap()));
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);

        // Archives with more entries than are shown.
        let path = dir.path().join("many.zip");
        make(&path, "zip", 500);
        let many = listing(load_archive(&path, 1, &serial).unwrap());
        assert_eq!(many.entries.len(), MAX_ENTRIES);
        assert!(many.summary.starts_with("503 entries"));
        assert!(many.summary.ends_with("first 200 shown"));
        let path = dir.path().join("many.tgz");
        make(&path, "gz", 500);
        let many = listing(load_archive(&path, 1, &serial).unwrap());
        assert_eq!(many.entries.len(), MAX_ENTRIES);
        assert!(many.summary.starts_with("200+ entries"));

        fs::write(&path, b"damaged").unwrap();
        assert!(load_archive(&path, 1, &serial).is_err());
        assert!(load_archive(&path, 1, &AtomicU64::new(2)).is_err());
    }

    #[test]
    fn seven_zip_and_zstd_archives_list_entries() {
        let dir = tempfile::tempdir().unwrap();
        let serial = AtomicU64::new(1);
        let source = dir.path().join("source");
        fs::create_dir_all(source.join("docs")).unwrap();
        fs::write(source.join("docs/read me.txt"), vec![b'x'; 1536]).unwrap();
        fs::write(source.join("-rf"), b"xxx").unwrap();
        if tools::available(OsStr::new("7z")) {
            let path = dir.path().join("a*.7z");
            assert!(
                Command::new("7z")
                    .args(["a", "-spd", "-bd", "--"])
                    .arg(&path)
                    .args(["./docs", "./-rf"])
                    .current_dir(&source)
                    .stdout(Stdio::null())
                    .status()
                    .unwrap()
                    .success()
            );
            assert_sample(&listing(load_archive(&path, 1, &serial).unwrap()));
        }
        if ["python3", "tar", "zstd"]
            .iter()
            .all(|tool| tools::available(OsStr::new(tool)))
        {
            let path = dir.path().join("a.tar.zst");
            assert!(
                Command::new("tar")
                    .args(["--zstd", "-cf"])
                    .arg(&path)
                    .args(["--", "docs", "-rf"])
                    .current_dir(&source)
                    .status()
                    .unwrap()
                    .success()
            );
            assert_sample(&listing(load_archive(&path, 1, &serial).unwrap()));
        }
    }

    #[test]
    fn tool_listings_are_parsed_without_python() {
        assert_eq!(
            parse_columns("drwxr-xr-x me/me         0 2024-01-01 10:00 docs/", 2, 5),
            Some(("docs/".into(), 0, true))
        );
        assert_eq!(
            parse_columns(
                "-rw-r--r-- me/me      1536 2024-01-01 10:00 docs/read  me.txt",
                2,
                5
            ),
            Some(("docs/read  me.txt".into(), 1536, false))
        );
        assert_eq!(
            parse_columns(
                "-rw-r--r--  3.0 unx     1536 tx defN 24-Jan-01 10:00 docs/read me.txt",
                3,
                8
            ),
            Some(("docs/read me.txt".into(), 1536, false))
        );
        assert_eq!(parse_columns("Archive:  /tmp/a.zip", 3, 8), None);
        assert_eq!(
            parse_columns(
                "2 files, 10 bytes uncompressed, 10 bytes compressed:  0.0%",
                3,
                8
            ),
            None
        );
        let entries = parse_7z(
            "Path = docs\nSize = 0\nAttributes = D drwxr-xr-x\n\nPath = a = b\nSize = 7\nAttributes = A -rw-r--r--\n",
        );
        assert_eq!(
            entries,
            [("docs".into(), 0, true), ("a = b".into(), 7, false)]
        );
    }
}
