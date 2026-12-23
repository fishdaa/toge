//! Writing the current search results to a CSV, TSV or JSON file.
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use toge_core::ipc::session::{
    MAX_SESSION_FETCH, SessionClient, SessionRequest, SessionResponse, SessionRow,
};

/// How often an export starts over because the index changed underneath it.
const ATTEMPTS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Csv,
    Tsv,
    Json,
}

impl Format {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "csv" => Some(Self::Csv),
            "tsv" => Some(Self::Tsv),
            "json" => Some(Self::Json),
            _ => None,
        }
    }

    const fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Tsv => "tsv",
            Self::Json => "json",
        }
    }

    const fn header(self) -> &'static str {
        match self {
            Self::Csv => "Path,Name,Type,Size,Modified\r\n",
            Self::Tsv => "Path\tName\tType\tSize\tModified\n",
            Self::Json => "[",
        }
    }

    const fn footer(self) -> &'static str {
        match self {
            Self::Csv | Self::Tsv => "",
            Self::Json => "\n]\n",
        }
    }

    /// Append `row` to `out`. Sizes and times that are not indexed stay empty.
    fn row(self, out: &mut String, row: &SessionRow, first: bool, size_indexed: bool) {
        let (parent, name) = row.path.rsplit_once('/').unwrap_or(("", &row.path));
        let size = size_indexed.then_some(row.size);
        let modified = (row.modified_unix > 0).then_some(row.modified_unix);
        if self == Self::Json {
            let text = |value: &str| serde_json::Value::from(value).to_string();
            let _ = write!(
                out,
                "{}\n  {{\"path\":{},\"name\":{},\"parent\":{},\"is_dir\":{},\"size\":{},\"modified\":{}}}",
                if first { "" } else { "," },
                text(&row.path),
                text(name),
                text(parent),
                row.is_dir,
                size.map_or_else(|| "null".into(), |size| size.to_string()),
                modified.map_or_else(|| "null".into(), |time| time.to_string()),
            );
            return;
        }
        let (separator, line_end) = if self == Self::Csv {
            (',', "\r\n")
        } else {
            ('\t', "\n")
        };
        push_field(out, &row.path, separator);
        out.push(separator);
        push_field(out, name, separator);
        out.push(separator);
        out.push_str(if row.is_dir { "folder" } else { "file" });
        out.push(separator);
        if let Some(size) = size {
            let _ = write!(out, "{size}");
        }
        out.push(separator);
        if let Some(time) = modified
            .and_then(|unix| OffsetDateTime::from_unix_timestamp(unix).ok())
            .and_then(|time| time.format(&Rfc3339).ok())
        {
            out.push_str(&time);
        }
        out.push_str(line_end);
    }
}

/// Neutralize spreadsheet formula triggers (`=`, `+`, `-`, `@`), including
/// after leading whitespace or control characters, so CSV/TSV exports cannot
/// execute formulas when opened in spreadsheet apps. JSON exports keep raw values.
fn neutralize_formula(value: &str) -> std::borrow::Cow<'_, str> {
    let trimmed =
        value.trim_start_matches(|c: char| c.is_ascii_control() || c.is_ascii_whitespace());
    if trimmed.starts_with(['=', '+', '-', '@']) {
        let mut safe = String::with_capacity(value.len() + 1);
        safe.push('\'');
        safe.push_str(value);
        std::borrow::Cow::Owned(safe)
    } else {
        std::borrow::Cow::Borrowed(value)
    }
}

/// Quote a field that would otherwise break its row. File names may contain
/// separators, quotes and line breaks.
fn push_field(out: &mut String, value: &str, separator: char) {
    let safe = neutralize_formula(value);
    if safe.contains([separator, '"', '\n', '\r']) {
        out.push('"');
        out.push_str(&safe.replace('"', "\"\""));
        out.push('"');
    } else {
        out.push_str(&safe);
    }
}

/// The `XDG_DOWNLOAD_DIR` entry of a `user-dirs.dirs` file.
fn parse_download_dir(text: &str, home: &Path) -> Option<PathBuf> {
    let value = text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("XDG_DOWNLOAD_DIR="))
        .next_back()?
        .trim()
        .trim_matches('"');
    match value.strip_prefix("$HOME") {
        Some(rest) => Some(home.join(rest.trim_start_matches('/'))),
        None => Some(PathBuf::from(value)).filter(|path| path.is_absolute()),
    }
}

/// The user's download folder, or the home folder when there is none.
pub fn directory() -> PathBuf {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    std::env::var_os("XDG_DOWNLOAD_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            let dirs = crate::settings::xdg_config_home().join("user-dirs.dirs");
            parse_download_dir(&std::fs::read_to_string(dirs).ok()?, &home)
        })
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .unwrap_or(home)
}

/// Local time as used in file names, such as `2026-12-23-124210`.
fn timestamp(unix: i64) -> String {
    let minutes = crate::format::format_time(unix);
    format!(
        "{}{:02}",
        minutes.replace(' ', "-").replace(':', ""),
        unix.rem_euclid(60)
    )
}

/// Create a new owner-only (`0600`) file in `dir`, never replacing an existing one.
fn create(dir: &Path, stamp: &str, extension: &str) -> io::Result<(PathBuf, File)> {
    use std::os::unix::fs::OpenOptionsExt;
    for number in 1..100 {
        let suffix = if number == 1 {
            String::new()
        } else {
            format!("-{number}")
        };
        let path = dir.join(format!("toge-export-{stamp}{suffix}.{extension}"));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// The name offered in the desktop's file chooser.
pub fn suggested_name(format: Format) -> String {
    let stamp = timestamp(OffsetDateTime::now_utc().unix_timestamp());
    format!("toge-export-{stamp}.{}", format.extension())
}

/// Where an export goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    /// A new file in this folder.
    Folder(PathBuf),
    /// This file. The file chooser already asked before replacing one.
    File(PathBuf),
}

impl Destination {
    /// Create the file to write, and say where it belongs once complete.
    fn create(&self, extension: &str) -> io::Result<(PathBuf, PathBuf, File)> {
        let stamp = timestamp(OffsetDateTime::now_utc().unix_timestamp());
        match self {
            Self::Folder(folder) => {
                let (path, file) = create(folder, &stamp, extension)?;
                Ok((path.clone(), path, file))
            }
            Self::File(path) => {
                if path.is_dir() {
                    return Err(io::Error::from(io::ErrorKind::IsADirectory));
                }
                // Written beside its destination, so that a failed export
                // leaves a file that is being replaced alone.
                let folder = path.parent().unwrap_or(Path::new("/"));
                let (partial, file) = create(folder, &stamp, "part")?;
                Ok((partial, path.clone(), file))
            }
        }
    }
}

/// Write every row of the session. `None` means that the results were rebuilt
/// midway, so that the rows written so far do not belong together.
fn write_rows<S: Read + Write>(
    session: &mut SessionClient<S>,
    out: &mut impl Write,
    format: Format,
    size_indexed: bool,
    current: &impl Fn() -> bool,
) -> io::Result<Option<usize>> {
    let start = session.state();
    out.write_all(format.header().as_bytes())?;
    let mut written = 0;
    while written < start.total_count {
        if !current() {
            return Err(io::Error::other("the search changed"));
        }
        let len = (start.total_count - written).min(MAX_SESSION_FETCH);
        let request = SessionRequest::Fetch {
            offset: written,
            len,
        };
        let SessionResponse::Rows { state, rows, .. } = session.request(&request)? else {
            return Err(io::Error::other("unexpected response from the daemon"));
        };
        if state.generation != start.generation || rows.len() != len {
            return Ok(None);
        }
        let mut text = String::new();
        for (index, row) in rows.iter().enumerate() {
            format.row(&mut text, row, written + index == 0, size_indexed);
        }
        out.write_all(text.as_bytes())?;
        written += len;
    }
    out.write_all(format.footer().as_bytes())?;
    out.flush()?;
    Ok(Some(written))
}

/// Export the session's results, in their current order, to `destination`.
/// Returns the file's path and the number of rows. The file is only readable by
/// its owner, and no new file is left on failure.
pub fn export<S: Read + Write>(
    session: &mut SessionClient<S>,
    destination: &Destination,
    format: Format,
    size_indexed: bool,
    current: impl Fn() -> bool,
) -> io::Result<(PathBuf, usize)> {
    let (written, path, mut file) = destination.create(format.extension())?;
    let result = (|| {
        for _ in 0..ATTEMPTS {
            file.set_len(0)?;
            file.seek(SeekFrom::Start(0))?;
            let mut out = BufWriter::new(&mut file);
            if let Some(rows) = write_rows(session, &mut out, format, size_indexed, &current)? {
                if written != path {
                    std::fs::rename(&written, &path)?;
                }
                return Ok(rows);
            }
        }
        Err(io::Error::other(
            "files keep changing; try again in a moment",
        ))
    })();
    match result {
        Ok(rows) => Ok((path, rows)),
        Err(error) => {
            let _ = std::fs::remove_file(&written);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use toge_core::ipc::session::{
        MAX_SESSION_FRAME_SIZE, SessionOpen, SessionState, read_frame, write_frame,
    };

    fn row(path: &str, is_dir: bool, size: u64, modified_unix: i64) -> SessionRow {
        SessionRow {
            path: path.into(),
            is_dir,
            size,
            modified_unix,
        }
    }

    fn render(format: Format, rows: &[SessionRow], size_indexed: bool) -> String {
        let mut out = format.header().to_string();
        for (index, row) in rows.iter().enumerate() {
            format.row(&mut out, row, index == 0, size_indexed);
        }
        out + format.footer()
    }

    #[test]
    fn formats_escape_names_and_leave_unknown_values_empty() {
        let rows = [
            row("/r/a, \"b\".txt", false, 12, 1_765_000_000),
            row("/r/tab\there\nline", true, 0, 0),
        ];
        assert_eq!(
            render(Format::Csv, &rows, true),
            "Path,Name,Type,Size,Modified\r\n\
             \"/r/a, \"\"b\"\".txt\",\"a, \"\"b\"\".txt\",file,12,2025-12-06T05:46:40Z\r\n\
             \"/r/tab\there\nline\",\"tab\there\nline\",folder,0,\r\n"
        );
        assert_eq!(
            render(Format::Tsv, &rows[1..], false),
            "Path\tName\tType\tSize\tModified\n\
             \"/r/tab\there\nline\"\t\"tab\there\nline\"\tfolder\t\t\n"
        );
        let json: serde_json::Value =
            serde_json::from_str(&render(Format::Json, &rows, true)).unwrap();
        assert_eq!(json[0]["name"], "a, \"b\".txt");
        assert_eq!(json[0]["parent"], "/r");
        assert_eq!(json[0]["size"], 12);
        assert_eq!(json[0]["modified"], 1_765_000_000);
        assert_eq!(json[1]["path"], "/r/tab\there\nline");
        assert_eq!(json[1]["is_dir"], true);
        assert!(json[1]["modified"].is_null());
        let json: serde_json::Value =
            serde_json::from_str(&render(Format::Json, &rows, false)).unwrap();
        assert!(json[0]["size"].is_null());
        assert_eq!(render(Format::Json, &[], true), "[\n]\n");
    }

    #[test]
    fn download_folder_is_read_from_user_dirs() {
        let home = Path::new("/home/u");
        let parse = |text| parse_download_dir(text, home);
        assert_eq!(
            parse("# comment\nXDG_DESKTOP_DIR=\"$HOME/Desk\"\nXDG_DOWNLOAD_DIR=\"$HOME/My DL\"\n"),
            Some("/home/u/My DL".into())
        );
        assert_eq!(
            parse("XDG_DOWNLOAD_DIR=\"/data/dl\""),
            Some("/data/dl".into())
        );
        assert_eq!(parse("XDG_DOWNLOAD_DIR=\"relative\""), None);
        assert_eq!(parse("#XDG_DOWNLOAD_DIR=\"/x\""), None);
    }

    #[test]
    fn new_files_never_replace_existing_ones() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = timestamp(1_765_000_007);
        assert!(stamp.ends_with("47") && !stamp.contains([' ', ':']));
        let (first, _) = create(dir.path(), "s", "csv").unwrap();
        let (second, _) = create(dir.path(), "s", "csv").unwrap();
        assert_eq!(first, dir.path().join("toge-export-s.csv"));
        assert_eq!(second, dir.path().join("toge-export-s-2.csv"));
    }

    /// Serve `total` rows. The results are rebuilt before each of the first
    /// `rebuilds` second fetches.
    fn serve(total: usize, mut rebuilds: usize) -> SessionClient<UnixStream> {
        let (client, mut server) = UnixStream::pair().unwrap();
        std::thread::spawn(move || {
            let mut state = SessionState {
                generation: 1,
                total_count: total,
                total_size: 0,
            };
            read_frame(&mut server, MAX_SESSION_FRAME_SIZE).unwrap();
            write_frame(&mut server, &SessionResponse::State(state).encode()).unwrap();
            while let Ok(Some(bytes)) = read_frame(&mut server, MAX_SESSION_FRAME_SIZE) {
                let Ok(SessionRequest::Fetch { offset, len }) = SessionRequest::decode(&bytes)
                else {
                    panic!("expected fetch");
                };
                if offset > 0 && rebuilds > 0 {
                    rebuilds -= 1;
                    state.generation += 1;
                }
                let rows = (offset..offset + len)
                    .map(|i| row(&format!("/g{}/{i}", state.generation), false, 1, 0))
                    .collect();
                let response = SessionResponse::Rows {
                    state,
                    offset,
                    rows,
                };
                if write_frame(&mut server, &response.encode()).is_err() {
                    return;
                }
            }
        });
        let open = SessionOpen {
            raw: String::new(),
            sort: None,
        };
        SessionClient::open(client, open).unwrap()
    }

    fn folder(dir: &tempfile::TempDir) -> Destination {
        Destination::Folder(dir.path().to_path_buf())
    }

    #[test]
    fn a_chosen_file_is_replaced_only_by_a_complete_export() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let chosen = dir.path().join("my results.csv");
        std::fs::write(&chosen, "old").unwrap();
        let destination = Destination::File(chosen.clone());
        let mut session = serve(2500, 0);
        assert!(export(&mut session, &destination, Format::Csv, true, || false).is_err());
        assert_eq!(std::fs::read_to_string(&chosen).unwrap(), "old");
        let (path, rows) = export(&mut session, &destination, Format::Csv, true, || true).unwrap();
        assert_eq!((path, rows), (chosen.clone(), 2500));
        assert_eq!(
            std::fs::read_to_string(&chosen).unwrap().lines().count(),
            2501
        );
        let mode = std::fs::metadata(&chosen).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        // The partial file is gone.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(
            export(
                &mut session,
                &Destination::File(dir.path().into()),
                Format::Csv,
                true,
                || true
            )
            .is_err()
        );
    }

    #[test]
    fn suggested_names_carry_the_time_and_format() {
        let name = suggested_name(Format::Tsv);
        let (stem, extension) = name.rsplit_once('.').unwrap();
        assert!(stem.starts_with("toge-export-2") && extension == "tsv");
        assert!(!name.contains(['/', ' ', ':']));
    }

    #[test]
    fn export_restarts_after_a_rebuild_and_writes_every_row_once() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = serve(2500, 1);
        let (path, rows) = export(&mut session, &folder(&dir), Format::Csv, true, || true).unwrap();
        assert_eq!(rows, 2500);
        let text = std::fs::read_to_string(path).unwrap();
        assert_eq!(text.lines().count(), 2501);
        // Rows from before the rebuild are gone.
        assert!(!text.contains("/g1/"));
        assert!(text.contains("/g2/0,") && text.contains("/g2/2499,"));
    }

    #[test]
    fn failed_exports_leave_no_file() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = serve(2500, usize::MAX);
        let error = export(&mut session, &folder(&dir), Format::Json, true, || true).unwrap_err();
        assert!(error.to_string().contains("keep changing"));
        let error = export(&mut session, &folder(&dir), Format::Json, true, || false).unwrap_err();
        assert!(error.to_string().contains("search changed"));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(
            export(
                &mut session,
                &Destination::Folder(dir.path().join("no")),
                Format::Csv,
                true,
                || true
            )
            .is_err()
        );
    }

    #[test]
    fn csv_and_tsv_neutralize_formula_leading_names_while_json_stays_raw() {
        let row = SessionRow {
            path: "/tmp/=1+1".into(),
            is_dir: false,
            size: 12,
            modified_unix: 0,
        };
        let mut csv = String::new();
        Format::Csv.row(&mut csv, &row, true, true);
        assert!(csv.contains(",'=1+1,file,12,"), "{csv}");

        let mut tsv = String::new();
        Format::Tsv.row(&mut tsv, &row, true, true);
        assert!(tsv.contains("\t'=1+1\tfile\t12\t"), "{tsv}");

        let mut json = String::new();
        Format::Json.row(&mut json, &row, true, true);
        assert!(json.contains("\"name\":\"=1+1\""), "{json}");

        let mut leading_ctrl = String::new();
        push_field(&mut leading_ctrl, "\t@SUM(A1)", ',');
        assert_eq!(leading_ctrl, "'\t@SUM(A1)");
    }

    #[test]
    fn export_files_are_created_with_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (path, _file) = create(dir.path(), "2026-12-23-120000", "csv").unwrap();
        let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
