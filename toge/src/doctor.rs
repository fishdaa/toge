//! `toge doctor`: check the parts Toge depends on and explain what is degraded.
//!
//! Unlike every other command this never starts the daemon, so it reports the
//! state it finds. Everything is read from the outside (the status request,
//! `/proc`, the config file), which also works with older daemons.

use crate::{
    default_state_dir, json_string, read_response, send_request, sibling_daemon, status_name,
};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};
use toge_core::config::Config;
use toge_core::ipc::{DaemonStatus, Request, Response, StatusResponse, WatcherBackend};
use toge_core::sys::inotify::read_max_user_watches;
use toge_core::sys::peer_pid;

/// How long to wait for the daemon's status, which it answers without locking.
const DAEMON_TIMEOUT: Duration = Duration::from_secs(2);
/// How long to wait for a helper program such as `busctl`.
const HELPER_TIMEOUT: Duration = Duration::from_secs(2);
/// Inotify use from which the kernel limit is worth raising, in percent. The
/// desktop client warns at the same level.
const WATCH_USE_WARNING: u128 = 80;
/// `CAP_DAC_READ_SEARCH` and `CAP_SYS_ADMIN` as bits of a capability set.
const FANOTIFY_CAPS: u64 = 1 << 2 | 1 << 21;
const FANOTIFY_CAP_NAMES: [&str; 2] = ["cap_sys_admin", "cap_dac_read_search"];

/// Whether the arguments after the program name ask for the doctor, and if so,
/// whether as JSON. Anything more than `doctor [--json]` stays a search.
pub(crate) fn requested(args: &[String]) -> Option<bool> {
    let (first, rest) = args.split_first()?;
    let is_json = |arg: &String| {
        arg.strip_prefix('-')
            .map(|flag| flag.strip_prefix('-').unwrap_or(flag))
            .is_some_and(|flag| matches!(flag, "json" | "jsonl"))
    };
    (first == "doctor" && rest.iter().all(is_json)).then_some(!rest.is_empty())
}

/// Print the report. Returns the exit code: 1 when something is broken, 0 when
/// all is well or only degraded.
pub(crate) fn run(sock: &Path, json: bool) -> i32 {
    let report = Report::collect(sock);
    let hints = report.hints();
    let text = if json {
        report.render_json(&hints)
    } else {
        report.render_text(&hints)
    };
    // A closed pipe is the reader's choice; the exit code still counts.
    let _ = io::stdout().write_all(text.as_bytes());
    i32::from(has_errors(&hints))
}

enum Daemon {
    Running(StatusResponse),
    /// Nothing accepts connections on the socket.
    NotRunning(String),
    /// Something accepted the connection but gave no usable status.
    NotResponding(String),
}

enum Portal {
    Available { version: u32 },
    Unavailable(String),
    Unknown(String),
}

struct Report {
    socket: PathBuf,
    daemon: Daemon,
    pid: Option<u32>,
    /// The running daemon's executable, or the one `toge` would start.
    binary: Option<PathBuf>,
    /// The running daemon's executable was replaced or deleted since it started.
    binary_replaced: bool,
    /// `getcap` output for `binary` (empty for none), or `None` if unknown.
    file_capabilities: Option<String>,
    /// Whether the running daemon holds the capabilities fanotify needs.
    process_capable: Option<bool>,
    index_path: PathBuf,
    index_bytes: Option<u64>,
    config_path: PathBuf,
    config_exists: bool,
    config: Result<Config, String>,
    /// Indexed folders, and whether each is a directory.
    roots: Vec<(PathBuf, bool)>,
    max_user_watches: Option<usize>,
    portal: Portal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Error => "error",
        }
    }
}

struct Hint {
    severity: Severity,
    message: String,
}

fn has_errors(hints: &[Hint]) -> bool {
    hints.iter().any(|hint| hint.severity == Severity::Error)
}

impl Report {
    fn collect(sock: &Path) -> Self {
        let (daemon, pid) = query_daemon(sock);
        let process = pid.map(DaemonProcess::read).unwrap_or_default();

        let index_path = process
            .path_option("--state-dir")
            .unwrap_or_else(default_state_dir)
            .join("index.bin");
        let config_path = process
            .path_option("--config")
            .unwrap_or_else(|| default_config_dir().join("config.toml"));
        let config = Config::load(&config_path);
        let roots = config
            .as_ref()
            .map_or_else(
                |_| Config::default_config().roots,
                |config| {
                    if config.roots.is_empty() {
                        // toged falls back to the home folder as well.
                        Config::default_config().roots
                    } else {
                        config.roots.clone()
                    }
                },
            )
            .into_iter()
            .map(|root| {
                let found = root.is_dir();
                (root, found)
            })
            .collect();

        let binary = process.binary.or_else(find_daemon_binary);
        Self {
            socket: sock.to_path_buf(),
            daemon,
            pid,
            file_capabilities: binary.as_deref().and_then(file_capabilities),
            binary,
            binary_replaced: process.binary_replaced,
            process_capable: process.capable,
            index_bytes: fs::metadata(&index_path).ok().map(|meta| meta.len()),
            index_path,
            config_exists: config_path.exists(),
            config_path,
            config,
            roots,
            max_user_watches: read_max_user_watches(),
            portal: check_portal(),
        }
    }

    fn status(&self) -> Option<&StatusResponse> {
        match &self.daemon {
            Daemon::Running(status) => Some(status),
            _ => None,
        }
    }

    /// The config toged runs with: it ignores a file it cannot parse.
    fn effective_config(&self) -> Config {
        self.config
            .clone()
            .unwrap_or_else(|_| Config::default_config())
    }

    fn watch_limit(&self) -> Option<usize> {
        self.status()
            .and_then(|status| status.watch_limit)
            .or(self.max_user_watches)
    }

    /// Watches the daemon can still add, when it uses inotify. Other programs
    /// of the same user draw on the same limit.
    fn watch_headroom(&self) -> Option<usize> {
        let status = self.status()?;
        (status.watcher_backend == WatcherBackend::Inotify)
            .then(|| self.watch_limit())?
            .map(|limit| limit.saturating_sub(status.watched_dir_count))
    }

    /// Set once the index is served without live updates.
    fn watcher_degraded(&self) -> bool {
        self.status()
            .is_some_and(|status| status.status == DaemonStatus::Ready && !status.watcher_healthy)
    }

    fn file_capable(&self) -> Option<bool> {
        self.file_capabilities
            .as_ref()
            .map(|caps| FANOTIFY_CAP_NAMES.iter().all(|name| caps.contains(name)))
    }

    fn setcap_command(&self) -> String {
        let binary = self.binary.as_ref().map_or_else(
            || "<path-to-toged>".to_string(),
            |path| shell_quote(&path.to_string_lossy()),
        );
        format!("sudo setcap cap_sys_admin,cap_dac_read_search+ep {binary}")
    }

    /// What is wrong or could be better, most important first.
    fn hints(&self) -> Vec<Hint> {
        let mut hints = Vec::new();
        let mut hint = |severity, message: String| hints.push(Hint { severity, message });

        match &self.daemon {
            Daemon::Running(status) => match status.status {
                DaemonStatus::Ready => {}
                DaemonStatus::Error => hint(
                    Severity::Error,
                    format!("The daemon reports an error: {}", status.status_message),
                ),
                _ => hint(
                    Severity::Info,
                    format!(
                        "The index is not ready yet ({}); run `toge doctor` again shortly.",
                        status.status_message
                    ),
                ),
            },
            Daemon::NotRunning(_) if self.binary.is_none() => hint(
                Severity::Error,
                "toged is not running and was not found: install it next to `toge` or on PATH."
                    .into(),
            ),
            Daemon::NotRunning(_) => hint(
                Severity::Error,
                "toged is not running: start it with `toged &`, or run any search to start it."
                    .into(),
            ),
            Daemon::NotResponding(_) => hint(
                Severity::Error,
                "toged accepts connections but does not answer: stop it (`pkill -x toged`) and \
                 start it again."
                    .into(),
            ),
        }
        if self.binary_replaced {
            hint(
                Severity::Warning,
                "The toged executable changed since the daemon started: restart toged to use the \
                 new one."
                    .into(),
            );
        }

        if let Err(error) = &self.config {
            hint(
                Severity::Error,
                format!(
                    "The config file is invalid ({error}), so toged ignores it and uses its \
                     defaults: fix {} and restart toged.",
                    self.config_path.display()
                ),
            );
        }
        for (root, _) in self.roots.iter().filter(|(_, found)| !found) {
            hint(
                Severity::Warning,
                format!(
                    "The indexed folder {} does not exist or is not a folder.",
                    root.display()
                ),
            );
        }

        self.watcher_hints(&mut hint);

        if let Portal::Unavailable(_) = &self.portal {
            hint(
                Severity::Info,
                "No GlobalShortcuts portal: the desktop app cannot register its shortcut itself; \
                 bind one in the desktop's keyboard settings instead. The CLI is not affected."
                    .into(),
            );
        }
        // Stable: hints of equal severity stay in the order of the checks.
        hints.sort_by_key(|hint| std::cmp::Reverse(hint.severity as u8));
        hints
    }

    fn watcher_hints(&self, hint: &mut impl FnMut(Severity, String)) {
        let Some(status) = self
            .status()
            .filter(|status| status.status == DaemonStatus::Ready)
        else {
            return;
        };
        let limit = self.watch_limit();
        let nearly_full = status.watcher_backend == WatcherBackend::Inotify
            && limit.is_some_and(|limit| {
                status.watched_dir_count as u128 * 100 >= limit as u128 * WATCH_USE_WARNING
            });

        if self.watcher_degraded() && status.watch_failure_count == 0 {
            hint(
                Severity::Warning,
                "The kernel dropped file events and the index is being reconciled with the disk; \
                 results may be out of date until that finishes."
                    .into(),
            );
        } else if self.watcher_degraded() {
            // The daemon's message explains the failure and how to fix it.
            hint(Severity::Error, status.status_message.clone());
        }
        if nearly_full {
            let raised = limit.unwrap_or_default().saturating_mul(2).max(524_288);
            hint(
                Severity::Warning,
                format!(
                    "Inotify watches are nearly used up ({} of {}): raise the limit with `sudo \
                     sysctl fs.inotify.max_user_watches={raised}`, or switch to fanotify with \
                     `{}` and restart toged.",
                    status.watched_dir_count,
                    limit.unwrap_or_default(),
                    self.setcap_command()
                ),
            );
        }
        if status.watcher_backend == WatcherBackend::Inotify {
            if self.file_capable() == Some(true) && self.process_capable == Some(false) {
                hint(
                    Severity::Warning,
                    "toged was given the fanotify capabilities after it started: restart it to \
                     use them."
                        .into(),
                );
            } else if self.file_capable() == Some(false) && !nearly_full && !self.watcher_degraded()
            {
                hint(
                    Severity::Info,
                    format!(
                        "Optional: `{}` lets toged watch whole filesystems with fanotify, \
                         without a watch limit.",
                        self.setcap_command()
                    ),
                );
            }
        }
    }

    fn render_text(&self, hints: &[Hint]) -> String {
        let mut out = format!("toge doctor {}\n", env!("CARGO_PKG_VERSION"));
        let mut section = |title: &str, lines: &[String]| {
            let _ = writeln!(out, "\n{title}");
            for line in lines {
                let _ = writeln!(out, "  {line}");
            }
        };

        let mut lines = vec![
            format!("Socket:       {}", self.socket.display()),
            match &self.daemon {
                Daemon::Running(_) => match self.pid {
                    Some(pid) => format!("Status:       running (pid {pid})"),
                    None => "Status:       running".into(),
                },
                Daemon::NotRunning(reason) => format!("Status:       not running ({reason})"),
                Daemon::NotResponding(reason) => {
                    format!("Status:       not responding ({reason})")
                }
            },
        ];
        lines.push(format!(
            "Binary:       {}",
            or_unknown(self.binary.as_ref())
        ));
        section("Daemon", &lines);

        let config = self.effective_config();
        let mut lines = Vec::new();
        if let Some(status) = self.status() {
            lines.push(format!("Entries:      {}", status.indexed_count));
            lines.push(format!(
                "State:        {} ({})",
                status_name(&status.status),
                status.status_message
            ));
        }
        lines.push(format!(
            "Metadata:     {}",
            on_off(&metadata_settings(&config))
        ));
        lines.push(format!(
            "File:         {} ({})",
            self.index_path.display(),
            self.index_bytes
                .map_or_else(|| "not saved yet".into(), human_size)
        ));
        section("Index", &lines);

        let mut lines = Vec::new();
        if let Some(status) = self.status() {
            let health = if self.watcher_degraded() {
                ", degraded"
            } else if status.status == DaemonStatus::Ready {
                ", healthy"
            } else {
                ", starting"
            };
            lines.push(format!(
                "Backend:      {}{health}",
                status.watcher_backend.as_str()
            ));
            lines.push(match (self.watch_headroom(), self.watch_limit()) {
                (Some(left), Some(limit)) => format!(
                    "Watches:      {} of {limit} ({left} left)",
                    status.watched_dir_count
                ),
                _ if status.watcher_backend == WatcherBackend::Fanotify => format!(
                    "Watches:      {} filesystems (no watch limit)",
                    status.watched_dir_count
                ),
                _ => format!("Watches:      {}", status.watched_dir_count),
            });
            lines.push(format!(
                "Lost events:  {} overflows, {} failed watches",
                status.watch_overflow_count, status.watch_failure_count
            ));
        } else {
            lines.push("Backend:      unknown while the daemon is not answering".into());
            lines.push(format!(
                "Watch limit:  {}",
                or_unknown(self.max_user_watches.map(|n| n.to_string()).as_ref())
            ));
        }
        lines.push(format!(
            "Capabilities: {}",
            match self.file_capabilities.as_deref() {
                None => "unknown (getcap is not available)",
                Some("") => "none",
                Some(caps) => caps,
            }
        ));
        section("Watcher", &lines);

        let mut lines = vec![format!(
            "File:         {} ({})",
            self.config_path.display(),
            match (&self.config, self.config_exists) {
                (Err(_), _) => "invalid",
                (Ok(_), true) => "valid",
                (Ok(_), false) => "not present, using defaults",
            }
        )];
        for (root, found) in &self.roots {
            let missing = if *found { "" } else { " (missing)" };
            lines.push(format!("Root:         {}{missing}", root.display()));
        }
        lines.push(format!(
            "Hidden files: {}",
            if config.exclude_hidden {
                "excluded"
            } else {
                "indexed"
            }
        ));
        for (label, values) in [
            ("Folders out:  ", &config.exclude_folders),
            ("Patterns out: ", &config.exclude_patterns),
            ("Only names:   ", &config.include_only),
        ] {
            if !values.is_empty() {
                lines.push(format!("{label}{}", values.join(", ")));
            }
        }
        section("Config", &lines);

        section(
            "Desktop",
            &[format!(
                "Global shortcuts portal: {}",
                match &self.portal {
                    Portal::Available { version } => format!("available (version {version})"),
                    Portal::Unavailable(reason) => format!("not available ({reason})"),
                    Portal::Unknown(reason) => format!("unknown ({reason})"),
                }
            )],
        );

        if hints.is_empty() {
            out.push_str("\nNo problems found.\n");
        } else {
            out.push_str("\nHints\n");
            for hint in hints {
                let _ = writeln!(out, "  [{}] {}", hint.severity.as_str(), hint.message);
            }
        }
        out
    }

    fn render_json(&self, hints: &[Hint]) -> String {
        let path = |path: &Path| json_string(&path.to_string_lossy());
        let status = self.status();
        let config = self.effective_config();
        let error = match &self.daemon {
            Daemon::Running(_) => None,
            Daemon::NotRunning(reason) | Daemon::NotResponding(reason) => Some(reason),
        };

        let daemon = json_object(&[
            ("socket", path(&self.socket)),
            ("reachable", status.is_some().to_string()),
            ("error", or_null(error.map(|error| json_string(error)))),
            ("pid", or_null(self.pid)),
            ("binary", or_null(self.binary.as_deref().map(path))),
            ("binary_replaced", self.binary_replaced.to_string()),
        ]);

        let mut index = vec![
            (
                "status",
                or_null(status.map(|status| json_string(status_name(&status.status)))),
            ),
            (
                "ready",
                status
                    .is_some_and(|status| status.status == DaemonStatus::Ready)
                    .to_string(),
            ),
            (
                "message",
                or_null(status.map(|status| json_string(&status.status_message))),
            ),
            (
                "entries",
                or_null(status.map(|status| status.indexed_count)),
            ),
            ("path", path(&self.index_path)),
            ("bytes", or_null(self.index_bytes)),
        ];
        let settings = metadata_settings(&config).map(|(name, on)| (name, on.to_string()));
        index.push(("metadata", json_object(&settings)));

        let watcher = json_object(&[
            (
                "backend",
                or_null(status.map(|status| json_string(status.watcher_backend.as_str()))),
            ),
            (
                "healthy",
                or_null(status.map(|status| status.watcher_healthy)),
            ),
            ("degraded", self.watcher_degraded().to_string()),
            (
                "watched_dir_count",
                or_null(status.map(|status| status.watched_dir_count)),
            ),
            ("max_user_watches", or_null(self.max_user_watches)),
            ("headroom", or_null(self.watch_headroom())),
            (
                "watch_failure_count",
                or_null(status.map(|status| status.watch_failure_count)),
            ),
            (
                "watch_overflow_count",
                or_null(status.map(|status| status.watch_overflow_count)),
            ),
            (
                "capabilities",
                or_null(self.file_capabilities.as_deref().map(json_string)),
            ),
            ("fanotify_capable", or_null(self.file_capable())),
        ]);

        let roots = self.roots.iter().map(|(root, found)| {
            json_object(&[("path", path(root)), ("exists", found.to_string())])
        });
        let strings = |values: &[String]| json_array(values.iter().map(|value| json_string(value)));
        let config_json = json_object(&[
            ("path", path(&self.config_path)),
            ("exists", self.config_exists.to_string()),
            ("valid", self.config.is_ok().to_string()),
            (
                "error",
                or_null(self.config.as_ref().err().map(|error| json_string(error))),
            ),
            ("roots", json_array(roots)),
            ("exclude_hidden", config.exclude_hidden.to_string()),
            ("exclude_folders", strings(&config.exclude_folders)),
            ("exclude_patterns", strings(&config.exclude_patterns)),
            ("include_only", strings(&config.include_only)),
        ]);

        let (available, version, detail) = match &self.portal {
            Portal::Available { version } => (Some(true), Some(version), None),
            Portal::Unavailable(reason) => (Some(false), None, Some(reason)),
            Portal::Unknown(reason) => (None, None, Some(reason)),
        };
        let portal = json_object(&[
            ("available", or_null(available)),
            ("version", or_null(version)),
            ("detail", or_null(detail.map(|detail| json_string(detail)))),
        ]);

        let hints_json = json_array(hints.iter().map(|hint| {
            json_object(&[
                ("severity", json_string(hint.severity.as_str())),
                ("message", json_string(&hint.message)),
            ])
        }));
        let mut out = json_object(&[
            ("version", json_string(env!("CARGO_PKG_VERSION"))),
            ("ok", (!has_errors(hints)).to_string()),
            ("daemon", daemon),
            ("index", json_object(&index)),
            ("watcher", watcher),
            ("config", config_json),
            ("global_shortcuts_portal", portal),
            ("hints", hints_json),
        ]);
        out.push('\n');
        out
    }
}

/// The metadata toged indexes under `config`, by setting name.
fn metadata_settings(config: &Config) -> [(&'static str, bool); 5] {
    [
        // Folder sizes need file sizes, so toged indexes both.
        ("size", config.index_size || config.index_folder_sizes),
        ("folder_sizes", config.index_folder_sizes),
        ("date_modified", config.index_date_modified),
        ("date_created", config.index_date_created),
        ("date_accessed", config.index_date_accessed),
    ]
}

fn on_off(settings: &[(&str, bool)]) -> String {
    settings
        .iter()
        .map(|(name, on)| format!("{name} {}", if *on { "on" } else { "off" }))
        .collect::<Vec<_>>()
        .join(", ")
}

fn or_unknown<T: AsRef<Path>>(value: Option<T>) -> String {
    value.map_or_else(
        || "unknown".into(),
        |value| value.as_ref().display().to_string(),
    )
}

fn or_null<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "null".into(), |value| value.to_string())
}

/// A JSON object of `fields` whose values are JSON already.
fn json_object(fields: &[(&str, String)]) -> String {
    let fields: Vec<String> = fields
        .iter()
        .map(|(name, value)| format!("{}:{value}", json_string(name)))
        .collect();
    format!("{{{}}}", fields.join(","))
}

fn json_array(items: impl Iterator<Item = String>) -> String {
    format!("[{}]", items.collect::<Vec<_>>().join(","))
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut tenths = u128::from(bytes) * 10 / 1024;
    let mut unit = 0;
    while tenths >= 10_240 && unit + 1 < UNITS.len() {
        tenths /= 1024;
        unit += 1;
    }
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

fn shell_quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn query_daemon(sock: &Path) -> (Daemon, Option<u32>) {
    let mut stream = match UnixStream::connect(sock) {
        Ok(stream) => stream,
        Err(error) => {
            let reason = match error.kind() {
                io::ErrorKind::NotFound => "no socket".into(),
                io::ErrorKind::ConnectionRefused => "stale socket".into(),
                _ => error.to_string(),
            };
            return (Daemon::NotRunning(reason), None);
        }
    };
    let pid = peer_pid(&stream);
    let answer = (|| {
        stream.set_read_timeout(Some(DAEMON_TIMEOUT))?;
        stream.set_write_timeout(Some(DAEMON_TIMEOUT))?;
        send_request(&mut stream, &Request::Status)?;
        read_response(&mut stream)
    })();
    let daemon = match answer {
        Ok(Response::Status(status)) => Daemon::Running(status),
        Ok(Response::Error(error)) => Daemon::NotResponding(error),
        Ok(_) => Daemon::NotResponding("unexpected response".into()),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            Daemon::NotResponding(format!("no answer within {} s", DAEMON_TIMEOUT.as_secs()))
        }
        Err(error) => Daemon::NotResponding(error.to_string()),
    };
    (daemon, pid)
}

/// What `/proc` tells about the running daemon.
#[derive(Default)]
struct DaemonProcess {
    args: Vec<String>,
    cwd: Option<PathBuf>,
    binary: Option<PathBuf>,
    binary_replaced: bool,
    capable: Option<bool>,
}

impl DaemonProcess {
    fn read(pid: u32) -> Self {
        let proc = Path::new("/proc").join(pid.to_string());
        let args: Vec<String> = fs::read(proc.join("cmdline"))
            .unwrap_or_default()
            .split(|&byte| byte == 0)
            .map(|arg| String::from_utf8_lossy(arg).into_owned())
            .collect();
        // Not readable for a daemon with file capabilities, whose command
        // line may still hold the full path.
        let (binary, binary_replaced) = match fs::read_link(proc.join("exe")) {
            Ok(exe) => match exe.to_string_lossy().strip_suffix(" (deleted)") {
                Some(original) => (Some(PathBuf::from(original)), true),
                None => (Some(exe), false),
            },
            Err(_) => (
                args.first()
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute()),
                false,
            ),
        };
        Self {
            args,
            cwd: fs::read_link(proc.join("cwd")).ok(),
            binary,
            binary_replaced,
            capable: fs::read_to_string(proc.join("status"))
                .ok()
                .and_then(|status| has_fanotify_caps(&status)),
        }
    }

    /// The value of a path option the daemon was started with.
    fn path_option(&self, name: &str) -> Option<PathBuf> {
        let at = self.args.iter().rposition(|arg| arg == name)?;
        let value = PathBuf::from(self.args.get(at + 1)?);
        Some(match &self.cwd {
            Some(cwd) => cwd.join(value),
            None => value,
        })
    }
}

/// Whether a `/proc/<pid>/status` text shows the capabilities fanotify needs.
fn has_fanotify_caps(status: &str) -> Option<bool> {
    let effective = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))?;
    let effective = u64::from_str_radix(effective.trim(), 16).ok()?;
    Some(effective & FANOTIFY_CAPS == FANOTIFY_CAPS)
}

fn default_config_dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .map_or_else(
            || PathBuf::from(env::var_os("HOME").expect("HOME not set")).join(".config"),
            PathBuf::from,
        )
        .join("toge")
}

/// The daemon `toge` would start: the one beside it, else the one on `PATH`.
fn find_daemon_binary() -> Option<PathBuf> {
    sibling_daemon().or_else(|| {
        env::split_paths(&env::var_os("PATH")?)
            .map(|dir| dir.join("toged"))
            .find(|path| path.is_file())
    })
}

/// The file capabilities of `binary` as `getcap` prints them.
fn file_capabilities(binary: &Path) -> Option<String> {
    let binary = fs::canonicalize(binary).ok()?;
    // Often installed outside a normal user's PATH.
    let output = ["getcap", "/usr/sbin/getcap", "/sbin/getcap"]
        .iter()
        .find_map(|getcap| {
            let mut command = Command::new(getcap);
            command.arg(&binary);
            run_helper(command).ok()
        })?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    Some(parse_getcap(&text, &binary.to_string_lossy()))
}

/// `getcap` prints `<path> <caps>`, or `<path> = <caps>` in older versions, and
/// nothing for a file without capabilities.
fn parse_getcap(output: &str, binary: &str) -> String {
    let line = output.trim();
    line.strip_prefix(binary)
        .unwrap_or(line)
        .trim_start_matches([' ', '='])
        .to_string()
}

fn check_portal() -> Portal {
    const NAME: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";

    let mut busctl = Command::new("busctl");
    busctl.args(["--user", "get-property", NAME, PATH, INTERFACE, "version"]);
    let mut gdbus = Command::new("gdbus");
    gdbus.args(["call", "--session", "--dest", NAME, "--object-path", PATH]);
    gdbus.args(["--method", "org.freedesktop.DBus.Properties.Get"]);
    gdbus.args([INTERFACE, "version"]);

    for command in [busctl, gdbus] {
        match run_helper(command) {
            Ok(output) => return parse_portal(&output),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Portal::Unavailable(error.to_string()),
        }
    }
    Portal::Unknown("neither busctl nor gdbus is installed".into())
}

/// Read the interface version from `busctl` (`u 1`) or `gdbus`
/// (`(<uint32 1>,)`) output.
fn parse_portal(output: &Output) -> Portal {
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let reason = stderr.lines().map(str::trim).find(|line| !line.is_empty());
        return Portal::Unavailable(reason.unwrap_or("the request failed").to_string());
    }
    let text = String::from_utf8_lossy(&output.stdout);
    text.split(|c: char| !c.is_ascii_digit())
        .rfind(|digits| !digits.is_empty())
        .and_then(|digits| digits.parse().ok())
        .map_or_else(
            || Portal::Unknown("unexpected answer".into()),
            |version| Portal::Available { version },
        )
}

/// Run a program that prints a line or two, giving up after [`HELPER_TIMEOUT`].
fn run_helper(mut command: Command) -> io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + HELPER_TIMEOUT;
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("no answer within {} s", HELPER_TIMEOUT.as_secs()),
            ));
        }
        thread::sleep(Duration::from_millis(5));
    }
    child.wait_with_output()
}

#[cfg(test)]
mod tests;
