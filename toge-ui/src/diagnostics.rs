//! The Diagnostics tab in Options: a snapshot of the daemon, index, watcher and
//! desktop integration, and its plain-text report. `toge doctor` is the
//! command-line counterpart.
use crate::format::{format_size, group_digits};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use toge_core::config::Config;
use toge_core::ipc::{DaemonStatus, StatusResponse, WatcherBackend};

/// `CAP_DAC_READ_SEARCH` and `CAP_SYS_ADMIN`, which fanotify needs, as bits of
/// a capability set.
const FANOTIFY_CAPS: [(u64, &str); 2] =
    [(1 << 21, "cap_sys_admin"), (1 << 2, "cap_dac_read_search")];

pub struct Portal {
    pub available: bool,
    pub version: u32,
    pub can_configure: bool,
    pub registered: bool,
    pub status: String,
}

pub struct Snapshot {
    pub socket: PathBuf,
    pub daemon: Result<StatusResponse, String>,
    pub pid: Option<u32>,
    pub binary: Option<PathBuf>,
    /// Capabilities stored on the daemon's executable.
    pub file_caps: Option<u64>,
    /// Capabilities the running daemon holds.
    pub process_caps: Option<u64>,
    pub index_path: PathBuf,
    pub index_bytes: Option<u64>,
    pub config: Result<Config, String>,
    /// The kernel's inotify limit, for when the daemon does not report one.
    pub watch_limit: Option<usize>,
    pub portal: Portal,
    pub desktop: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub label: &'static str,
    pub value: String,
    pub warning: bool,
}

pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

fn row(label: &'static str, value: impl Into<String>) -> Row {
    Row {
        label,
        value: value.into(),
        warning: false,
    }
}

fn warn_if(warning: bool, row: Row) -> Row {
    Row { warning, ..row }
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn capability_names(set: Option<u64>) -> String {
    let Some(set) = set else {
        return "unknown".into();
    };
    let names: Vec<&str> = FANOTIFY_CAPS
        .iter()
        .filter(|(bit, _)| set & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() {
        "none".into()
    } else {
        names.join(", ")
    }
}

/// `CapEff` from the text of `/proc/<pid>/status`.
fn effective_caps(status: &str) -> Option<u64> {
    let value = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))?;
    u64::from_str_radix(value.trim(), 16).ok()
}

/// The permitted set of a `security.capability` attribute: a flags word, then
/// permitted and inheritable words for the low and, since version 2, high half.
fn permitted_caps(attribute: &[u8]) -> Option<u64> {
    let word = |index: usize| {
        let bytes = attribute.get(index * 4..index * 4 + 4)?;
        Some(u64::from(u32::from_le_bytes(bytes.try_into().ok()?)))
    };
    Some(word(1)? | word(3).unwrap_or(0) << 32)
}

/// Capabilities stored on `path`; empty when it has none, `None` if unreadable.
fn file_caps(path: &Path) -> Option<u64> {
    use std::ffi::{CString, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    unsafe extern "C" {
        fn getxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
        ) -> isize;
    }
    const ENODATA: i32 = 61;
    const EOPNOTSUPP: i32 = 95;
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut value = [0u8; 64];
    // SAFETY: both strings are NUL-terminated and `size` is the buffer's length.
    let len = unsafe {
        getxattr(
            path.as_ptr(),
            c"security.capability".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    match usize::try_from(len) {
        Ok(len) => permitted_caps(value.get(..len)?),
        Err(_) => std::io::Error::last_os_error()
            .raw_os_error()
            .filter(|code| [ENODATA, EOPNOTSUPP].contains(code))
            .map(|_| 0),
    }
}

/// The value of path option `name` in a daemon command line. Relative paths
/// are ignored because the daemon's working directory may not be readable.
fn path_option(args: &[String], name: &str) -> Option<PathBuf> {
    args.iter()
        .enumerate()
        .rev()
        .find_map(|(index, arg)| {
            let rest = arg.strip_prefix(name)?;
            if rest.is_empty() {
                args.get(index + 1).map(String::as_str)
            } else {
                rest.strip_prefix('=')
            }
        })
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

impl Snapshot {
    /// Asks the daemon for its status and reads files, so call it off the UI
    /// thread. Never starts the daemon.
    pub fn collect(socket: &Path) -> Self {
        let (daemon, pid) = match crate::client::status_with_pid(socket) {
            Ok((status, pid)) => (Ok(status), pid),
            Err(error) if crate::client::daemon_unavailable(&error) => {
                (Err("not running".into()), None)
            }
            Err(error) => (Err(error.to_string()), None),
        };
        let proc = pid.map(|pid| PathBuf::from(format!("/proc/{pid}")));
        let args: Vec<String> = proc
            .as_ref()
            .and_then(|proc| std::fs::read(proc.join("cmdline")).ok())
            .unwrap_or_default()
            .split(|&byte| byte == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        // The link is unreadable when the daemon has file capabilities.
        let binary = proc
            .as_ref()
            .and_then(|proc| std::fs::read_link(proc.join("exe")).ok())
            .or_else(|| {
                let program = PathBuf::from(args.first()?);
                program.is_absolute().then_some(program)
            })
            .or_else(|| crate::client::daemon_binary().ok());
        let index_path = path_option(&args, "--state-dir")
            .unwrap_or_else(crate::client::default_state_dir)
            .join("index.bin");
        let config_path =
            path_option(&args, "--config").unwrap_or_else(crate::settings::config_path);
        let env = |name| std::env::var(name).unwrap_or_else(|_| "unknown".into());
        Self {
            socket: socket.to_path_buf(),
            daemon,
            pid,
            file_caps: binary.as_deref().and_then(file_caps),
            process_caps: proc
                .and_then(|proc| std::fs::read_to_string(proc.join("status")).ok())
                .and_then(|status| effective_caps(&status)),
            binary,
            index_bytes: index_path.metadata().ok().map(|meta| meta.len()),
            index_path,
            config: crate::settings::load_config(&config_path),
            watch_limit: toge_core::sys::inotify::read_max_user_watches(),
            portal: Portal {
                available: crate::global_shortcuts::portal_available(),
                version: crate::global_shortcuts::portal_version(),
                can_configure: crate::global_shortcuts::can_configure(),
                registered: crate::portal::app_registered(),
                status: crate::global_shortcuts::status(),
            },
            desktop: format!(
                "{} ({})",
                env("XDG_CURRENT_DESKTOP"),
                env("XDG_SESSION_TYPE")
            ),
        }
    }

    fn status(&self) -> Option<&StatusResponse> {
        self.daemon.as_ref().ok()
    }

    fn daemon_rows(&self) -> Vec<Row> {
        let connection = match (&self.daemon, self.pid) {
            (Ok(_), Some(pid)) => format!("connected (pid {pid})"),
            (Ok(_), None) => "connected".into(),
            (Err(reason), _) => reason.clone(),
        };
        let binary = self
            .binary
            .as_ref()
            .map_or_else(|| "not found".into(), |path| path.display().to_string());
        vec![
            row("Socket", self.socket.display().to_string()),
            warn_if(self.daemon.is_err(), row("Connection", connection)),
            warn_if(self.binary.is_none(), row("Executable", binary)),
        ]
    }

    fn index_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        match self.status() {
            Some(status) => {
                let state = if status.status == DaemonStatus::Ready {
                    "ready".into()
                } else {
                    crate::format::daemon_busy_status(status)
                };
                rows.push(row("Entries", group_digits(status.indexed_count)));
                rows.push(warn_if(
                    status.status == DaemonStatus::Error,
                    row("State", state),
                ));
            }
            None => rows.push(row("Entries", "unknown")),
        }
        rows.push(match &self.config {
            Ok(config) => {
                let on = |value| if value { "on" } else { "off" };
                row(
                    "Metadata",
                    format!(
                        "file sizes {}, folder sizes {}, modified dates {}",
                        // Folder sizes need file sizes, so toged indexes both.
                        on(config.index_size || config.index_folder_sizes),
                        on(config.index_folder_sizes),
                        on(config.index_date_modified),
                    ),
                )
            }
            Err(error) => warn_if(
                true,
                row("Metadata", format!("config.toml is invalid: {error}")),
            ),
        });
        rows.push(row("Database", self.index_path.display().to_string()));
        rows.push(row(
            "Size on disk",
            self.index_bytes
                .map_or_else(|| "not saved yet".into(), format_size),
        ));
        rows
    }

    fn watcher_rows(&self) -> Vec<Row> {
        let mut rows = Vec::new();
        if let Some(status) = self.status() {
            let degraded = crate::worker::watcher_degraded(status);
            let health = if degraded {
                "degraded"
            } else if status.watcher_healthy {
                "healthy"
            } else {
                "starting"
            };
            rows.push(warn_if(
                degraded,
                row(
                    "Backend",
                    format!("{} ({health})", status.watcher_backend.as_str()),
                ),
            ));
            let watched = status.watched_dir_count;
            let limit = status.watch_limit.or(self.watch_limit);
            rows.push(match (status.watcher_backend, limit) {
                (WatcherBackend::Fanotify, _) => row(
                    "Watches",
                    format!("{} filesystems, no watch limit", group_digits(watched)),
                ),
                (WatcherBackend::Inotify, Some(limit)) => warn_if(
                    !crate::format::inotify_headroom_note(status).is_empty(),
                    row(
                        "Watches",
                        format!(
                            "{} of {} ({} left)",
                            group_digits(watched),
                            group_digits(limit),
                            group_digits(limit.saturating_sub(watched))
                        ),
                    ),
                ),
                _ => row("Watches", group_digits(watched)),
            });
            rows.push(warn_if(
                status.watch_failure_count > 0,
                row(
                    "Problems",
                    format!(
                        "{} failed watches, {} event overflows",
                        status.watch_failure_count, status.watch_overflow_count
                    ),
                ),
            ));
        } else {
            rows.push(row("Backend", "unknown"));
        }
        let mut capabilities = capability_names(self.file_caps);
        if self.pid.is_some() {
            let running = capability_names(self.process_caps);
            if running != capabilities {
                let _ = write!(capabilities, " (running daemon: {running})");
            }
        }
        rows.push(row("Capabilities", capabilities));
        rows
    }

    fn desktop_rows(&self) -> Vec<Row> {
        let portal = &self.portal;
        let availability = if portal.available {
            format!("available (version {})", portal.version)
        } else {
            "not available".into()
        };
        let status = if portal.status.is_empty() {
            "not requested"
        } else {
            &portal.status
        };
        vec![
            row("Session", self.desktop.clone()),
            row(
                "App ID",
                format!(
                    "{} ({} with the portal)",
                    crate::portal::APP_ID,
                    if portal.registered {
                        "registered"
                    } else {
                        "not registered"
                    }
                ),
            ),
            row("Shortcuts portal", availability),
            row(
                "Desktop settings",
                format!("can open: {}", yes_no(portal.can_configure)),
            ),
            row("Shortcuts", status),
        ]
    }

    pub fn sections(&self) -> Vec<Section> {
        vec![
            Section {
                title: "Daemon",
                rows: self.daemon_rows(),
            },
            Section {
                title: "Index",
                rows: self.index_rows(),
            },
            Section {
                title: "Live updates",
                rows: self.watcher_rows(),
            },
            Section {
                title: "Global shortcuts",
                rows: self.desktop_rows(),
            },
        ]
    }
}

/// Plain text for bug reports.
pub fn report(sections: &[Section]) -> String {
    let mut out = format!("Toge {} diagnostics\n", env!("CARGO_PKG_VERSION"));
    for section in sections {
        let _ = writeln!(out, "\n{}", section.title);
        for row in &section.rows {
            let mark = if row.warning { " (!)" } else { "" };
            let _ = writeln!(out, "  {}: {}{mark}", row.label, row.value);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            socket: "/run/toged.sock".into(),
            daemon: Ok(StatusResponse {
                indexed_count: 128_420,
                status: DaemonStatus::Ready,
                status_message: "Ready".into(),
                watcher_healthy: true,
                watched_dir_count: 9_000,
                watch_failure_count: 0,
                watch_overflow_count: 2,
                watcher_log: Vec::new(),
                last_updated_unix: 0,
                build_duration_ms: 0,
                watcher_backend: WatcherBackend::Inotify,
                watch_limit: Some(10_000),
            }),
            pid: Some(42),
            binary: Some("/usr/bin/toged".into()),
            file_caps: Some(0),
            process_caps: Some(0),
            index_path: "/state/index.bin".into(),
            index_bytes: Some(3 << 20),
            config: Ok(Config::default_config()),
            watch_limit: Some(1),
            portal: Portal {
                available: true,
                version: 2,
                can_configure: true,
                registered: true,
                status: "Active".into(),
            },
            desktop: "niri (wayland)".into(),
        }
    }

    fn find<'a>(sections: &'a [Section], label: &str) -> &'a Row {
        sections
            .iter()
            .flat_map(|section| &section.rows)
            .find(|row| row.label == label)
            .unwrap()
    }

    #[test]
    fn report_describes_a_running_daemon() {
        let text = report(&snapshot().sections());
        for line in [
            "  Socket: /run/toged.sock\n",
            "  Connection: connected (pid 42)\n",
            "  Entries: 128,420\n",
            "  Metadata: file sizes on, folder sizes off, modified dates off\n",
            "  Size on disk: 3.0 MB\n",
            "  Backend: inotify (healthy)\n",
            "  Watches: 9,000 of 10,000 (1,000 left) (!)\n",
            "  Problems: 0 failed watches, 2 event overflows\n",
            "  Capabilities: none\n",
            "  App ID: toge (registered with the portal)\n",
            "  Shortcuts portal: available (version 2)\n",
            "  Shortcuts: Active\n",
        ] {
            assert!(text.contains(line), "missing {line:?} in\n{text}");
        }
    }

    #[test]
    fn degraded_and_stopped_daemons_are_flagged() {
        let mut state = snapshot();
        let caps = (1 << 21) | (1 << 2);
        state.file_caps = Some(caps);
        let status = state.daemon.as_mut().unwrap();
        status.watcher_healthy = false;
        status.watch_failure_count = 3;
        let sections = state.sections();
        assert_eq!(find(&sections, "Backend").value, "inotify (degraded)");
        assert!(find(&sections, "Backend").warning && find(&sections, "Problems").warning);
        // Granted after the daemon started, so it does not hold them yet.
        assert_eq!(
            find(&sections, "Capabilities").value,
            "cap_sys_admin, cap_dac_read_search (running daemon: none)"
        );

        let status = state.daemon.as_mut().unwrap();
        status.watcher_healthy = true;
        status.watcher_backend = WatcherBackend::Fanotify;
        status.watched_dir_count = 2;
        assert_eq!(
            find(&state.sections(), "Watches").value,
            "2 filesystems, no watch limit"
        );

        state.daemon = Err("not running".into());
        state.pid = None;
        state.config = Err("bad line".into());
        state.portal.available = false;
        let sections = state.sections();
        assert_eq!(find(&sections, "Connection").value, "not running");
        assert!(find(&sections, "Connection").warning);
        assert!(find(&sections, "Metadata").value.contains("bad line"));
        assert_eq!(find(&sections, "Shortcuts portal").value, "not available");
    }

    #[test]
    fn collect_reports_a_missing_daemon_without_starting_it() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("toged.sock");
        let state = Snapshot::collect(&socket);
        assert_eq!(state.daemon.unwrap_err(), "not running");
        assert!(!socket.exists());
    }

    #[test]
    fn capabilities_and_daemon_options_are_parsed() {
        assert_eq!(
            effective_caps("Name:\ttoged\nCapEff:\t0000000000200004\n"),
            Some(0x20_0004)
        );
        assert_eq!(effective_caps("Name:\ttoged\n"), None);
        // Version 2 attribute with the effective flag, as setcap writes it.
        let mut attribute = Vec::new();
        for word in [0x0200_0001_u32, 0x20_0004, 0, 0, 0] {
            attribute.extend(word.to_le_bytes());
        }
        assert_eq!(permitted_caps(&attribute), Some(0x20_0004));
        assert_eq!(permitted_caps(&attribute[..6]), None);
        let file = tempfile::NamedTempFile::new().unwrap();
        assert_eq!(file_caps(file.path()), Some(0));
        assert_eq!(file_caps(Path::new("/nonexistent")), None);

        let args = ["toged", "--state-dir", "/a", "--config=/c.toml", "--socket"].map(String::from);
        assert_eq!(path_option(&args, "--state-dir"), Some("/a".into()));
        assert_eq!(path_option(&args, "--config"), Some("/c.toml".into()));
        assert_eq!(path_option(&args, "--socket"), None);
        let relative = ["toged", "--state-dir", "state"].map(String::from);
        assert_eq!(path_option(&relative, "--state-dir"), None);
    }
}
