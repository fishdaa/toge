#[allow(
    clippy::cast_precision_loss,
    reason = "approximate human-readable size formatting; precision loss only matters above 2^52 bytes"
)]
pub fn format_size(size: u64) -> String {
    if size < 1024 {
        return format!("{size} B");
    }
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    let mut value = size as f64;
    let mut unit_idx = 0;
    while value >= 1024.0 && unit_idx + 1 < units.len() {
        value /= 1024.0;
        unit_idx += 1;
    }
    format!("{:.1} {}", value, units[unit_idx])
}

/// Kind of file by its name, which picks the row's icon in `FileIcon`.
pub fn file_kind(name: &str, is_dir: bool) -> &'static str {
    if is_dir {
        return "folder";
    }
    // A leading dot hides a file rather than starting its extension.
    let Some((_, extension)) = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()) else {
        return match name.to_ascii_lowercase().as_str() {
            "makefile" | "dockerfile" => "code",
            "readme" | "license" | "copying" => "text",
            _ => "file",
        };
    };
    match extension.to_ascii_lowercase().as_str() {
        "rs" | "ts" | "tsx" | "js" | "jsx" | "mjs" | "py" | "go" | "c" | "h" | "cc" | "cpp"
        | "hpp" | "java" | "kt" | "swift" | "rb" | "php" | "lua" | "sh" | "bash" | "zsh"
        | "fish" | "sql" | "html" | "htm" | "css" | "scss" | "slint" | "vue" | "json" | "jsonl"
        | "toml" | "yaml" | "yml" | "xml" | "nix" | "patch" | "diff" => "code",
        "txt" | "text" | "md" | "markdown" | "rst" | "tex" | "log" | "csv" | "tsv" | "ini"
        | "conf" | "cfg" | "doc" | "docx" | "odt" | "rtf" | "ods" | "xls" | "xlsx" | "odp"
        | "ppt" | "pptx" | "epub" => "text",
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "ico" | "tif" | "tiff" | "avif"
        | "heic" | "heif" | "svg" | "psd" | "xcf" | "tga" | "ppm" => "image",
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "mpg" | "mpeg" | "ogv" | "3gp" | "mts"
        | "m2ts" | "wmv" | "flv" | "vob" => "video",
        "mp3" | "flac" | "ogg" | "oga" | "wav" | "m4a" | "aac" | "opus" | "aiff" | "aif"
        | "wma" | "mid" | "midi" | "ac3" => "audio",
        "pdf" => "pdf",
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "xz" | "txz" | "zst" | "7z" | "rar"
        | "cab" | "jar" | "deb" | "rpm" | "iso" => "archive",
        _ => "file",
    }
}

/// Search summary shown in the status bar.
pub fn search_status(total_count: usize, total_size: u64, size_indexed: bool) -> String {
    if size_indexed {
        format!("{total_count} | {}", format_size(total_size))
    } else {
        format!("{total_count} | size unavailable")
    }
}

/// Live daemon progress message shown while the daemon is starting or indexing.
pub fn daemon_busy_status(status: &toge_core::ipc::StatusResponse) -> String {
    let label = match status.status {
        toge_core::ipc::DaemonStatus::Starting => "Starting",
        toge_core::ipc::DaemonStatus::LoadingConfig => "Loading config",
        toge_core::ipc::DaemonStatus::LoadingIndex => "Loading index",
        toge_core::ipc::DaemonStatus::Indexing => "Indexing",
        toge_core::ipc::DaemonStatus::StartingWatcher => "Starting watcher",
        toge_core::ipc::DaemonStatus::Ready => "Ready",
        toge_core::ipc::DaemonStatus::Error => "Error",
    };
    let message = status.status_message.trim();
    let base = if message.is_empty()
        || message.eq_ignore_ascii_case(label)
        || message.eq_ignore_ascii_case(&format!("{:?}", status.status))
    {
        format!("{label}…")
    } else if message.starts_with(label) {
        message.to_string()
    } else {
        format!("{label}: {message}")
    };
    if status.indexed_count > 0 {
        format!("{base} ({} indexed)", group_digits(status.indexed_count))
    } else {
        base
    }
}

/// Whether the daemon reported an `inotify` watch-limit (`ENOSPC`) failure.
fn mentions_watch_limit(text: &str) -> bool {
    text.contains("ENOSPC") || text.contains("max_user_watches") || text.contains("watch limit")
}

pub fn watcher_hit_watch_limit(status: &toge_core::ipc::StatusResponse) -> bool {
    !status.watcher_healthy
        && (mentions_watch_limit(&status.status_message)
            || status
                .watcher_log
                .iter()
                .rev()
                .take(10)
                .any(|line| mentions_watch_limit(line)))
}

/// Non-intrusive headroom note shown when `inotify` usage exceeds 80% of
/// `fs.inotify.max_user_watches`.
pub fn inotify_headroom_note(status: &toge_core::ipc::StatusResponse) -> String {
    if status.watcher_backend != toge_core::ipc::WatcherBackend::Inotify || !status.watcher_healthy
    {
        return String::new();
    }
    let Some(limit) = status.watch_limit.filter(|&limit| limit > 0) else {
        return String::new();
    };
    let watched = status.watched_dir_count;
    if (watched as u128) * 100 < (limit as u128) * 80 {
        return String::new();
    }
    let pct = ((watched as u128) * 100 / (limit as u128)).min(100);
    format!(
        "Using {pct}% of the kernel inotify watch limit ({} / {}). Upgrade to fanotify to remove this limit.",
        group_digits(watched),
        group_digits(limit)
    )
}

/// Banner copy and action label for the in-app degraded-watcher banner.
pub fn watcher_banner_copy(status: &toge_core::ipc::StatusResponse) -> (String, String) {
    if watcher_hit_watch_limit(status) {
        let message = match status.watch_limit {
            Some(limit) if status.watched_dir_count > 0 => format!(
                "Live updates paused — inotify watch limit hit ({} / {}). Upgrade to fanotify.",
                group_digits(status.watched_dir_count),
                group_digits(limit)
            ),
            _ => "Live updates paused — inotify watch limit hit. Upgrade to fanotify.".to_string(),
        };
        (message, "Upgrade to fanotify…".to_string())
    } else {
        (
            "Live file updates are off — newly changed files won’t appear until reindexed."
                .to_string(),
            "Enable live updates".to_string(),
        )
    }
}

/// View model for the "Live file updates" section in `OptionsWindow` → General.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveUpdatesView {
    pub status_text: String,
    pub headroom_note: String,
    /// Changes are being watched right now.
    pub active: bool,
    pub degraded: bool,
    pub can_upgrade: bool,
    pub action_label: String,
}

/// Build the `OptionsWindow` live-updates view from a daemon status snapshot.
pub fn live_updates_view(
    status: &toge_core::ipc::StatusResponse,
    degraded: bool,
) -> LiveUpdatesView {
    use toge_core::ipc::WatcherBackend;
    if degraded {
        let (status_text, action_label) = watcher_banner_copy(status);
        return LiveUpdatesView {
            status_text,
            headroom_note: String::new(),
            active: false,
            degraded: true,
            can_upgrade: false,
            action_label,
        };
    }
    if status.watcher_healthy {
        return match status.watcher_backend {
            WatcherBackend::Inotify => {
                let status_text = match status.watch_limit {
                    Some(limit) => format!(
                        "Active: inotify ({} / {} directories)",
                        group_digits(status.watched_dir_count),
                        group_digits(limit)
                    ),
                    None => format!(
                        "Active: inotify ({} directories)",
                        group_digits(status.watched_dir_count)
                    ),
                };
                LiveUpdatesView {
                    status_text,
                    headroom_note: inotify_headroom_note(status),
                    active: true,
                    degraded: false,
                    can_upgrade: true,
                    action_label: "Upgrade to fanotify…".to_string(),
                }
            }
            WatcherBackend::Fanotify => {
                let status_text = match status.watched_dir_count {
                    0 => "Active: fanotify (system-wide)".to_string(),
                    1 => "Active: fanotify (system-wide, 1 filesystem)".to_string(),
                    n => format!(
                        "Active: fanotify (system-wide, {} filesystems)",
                        group_digits(n)
                    ),
                };
                LiveUpdatesView {
                    status_text,
                    headroom_note: String::new(),
                    active: true,
                    degraded: false,
                    can_upgrade: false,
                    action_label: String::new(),
                }
            }
            WatcherBackend::None => {
                let status_text = if status.watched_dir_count > 0 {
                    format!(
                        "Live file updates are active ({} directories watched).",
                        group_digits(status.watched_dir_count)
                    )
                } else {
                    "Live file updates are active.".to_string()
                };
                LiveUpdatesView {
                    status_text,
                    headroom_note: String::new(),
                    active: true,
                    degraded: false,
                    can_upgrade: false,
                    action_label: String::new(),
                }
            }
        };
    }
    LiveUpdatesView {
        status_text: daemon_busy_status(status),
        headroom_note: String::new(),
        active: false,
        degraded: false,
        can_upgrade: false,
        action_label: String::new(),
    }
}

/// The part of the status bar's health dot that depends on the daemon itself;
/// `None` when it did not answer.
pub fn index_health(status: Option<&toge_core::ipc::StatusResponse>) -> crate::IndexHealth {
    use toge_core::ipc::DaemonStatus;
    match status.map(|status| &status.status) {
        None => crate::IndexHealth::Unavailable,
        Some(DaemonStatus::Ready) => crate::IndexHealth::Ready,
        Some(DaemonStatus::Error) => crate::IndexHealth::Failed,
        Some(_) => crate::IndexHealth::Working,
    }
}

/// Daemon summary shown in the status bar.
pub fn index_status(status: &toge_core::ipc::StatusResponse) -> String {
    let count = format!("{} indexed", group_digits(status.indexed_count));
    if watcher_hit_watch_limit(status) {
        return format!("Live updates paused (watch limit) | {count}");
    }
    if !status.watcher_healthy && status.watch_failure_count > 0 {
        return format!("Live updates unavailable | {count}");
    }
    let state = format!("{:?}", status.status);
    let message = status.status_message.trim();
    if message.is_empty() || message == state {
        format!("{state} | {count}")
    } else {
        format!("{state} | {message} | {count}")
    }
}

pub fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn format_time(unix: i64) -> String {
    if unix <= 0 {
        return String::new();
    }

    if let Some(local) = format_time_local(unix) {
        return local;
    }

    format_time_utc(unix)
}

fn format_time_utc(unix: i64) -> String {
    let dt =
        time::OffsetDateTime::from_unix_timestamp(unix).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);

    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        dt.year(),
        dt.month() as u8,
        dt.day(),
        dt.hour(),
        dt.minute()
    )
}

#[cfg(target_os = "linux")]
fn format_time_local(unix: i64) -> Option<String> {
    use std::mem::MaybeUninit;
    use std::os::raw::{c_char, c_int, c_long};

    #[repr(C)]
    struct Tm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        tm_gmtoff: c_long,
        tm_zone: *const c_char,
    }

    unsafe extern "C" {
        fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    }

    let mut tm = MaybeUninit::<Tm>::uninit();
    let ptr = unsafe { localtime_r(&raw const unix, tm.as_mut_ptr()) };
    if ptr.is_null() {
        return None;
    }

    let tm = unsafe { tm.assume_init() };
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min
    ))
}

#[cfg(not(target_os = "linux"))]
fn format_time_local(_unix: i64) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_time_uses_utc_fallback_shape() {
        assert_eq!(format_time_utc(60), "1970-01-01 00:01");
    }

    #[test]
    fn format_time_returns_empty_for_zero() {
        assert_eq!(format_time(0), "");
    }

    #[test]
    fn file_kind_follows_the_type_and_the_last_extension() {
        for (name, kind) in [
            ("main.RS", "code"),
            ("notes.tar.gz", "archive"),
            ("Café Report.jpg", "image"),
            ("report.pdf", "pdf"),
            ("clip.webm", "video"),
            ("song.flac", "audio"),
            ("budget.ods", "text"),
            ("Makefile", "code"),
            (".zip", "file"),
            ("data", "file"),
            ("trailing.", "file"),
        ] {
            assert_eq!(file_kind(name, false), kind, "{name}");
        }
        assert_eq!(file_kind("photos.zip", true), "folder");
    }

    #[test]
    fn search_status_format() {
        assert_eq!(search_status(3, 2048, true), "3 | 2.0 KB");
        assert_eq!(search_status(1, 0, false), "1 | size unavailable");
    }

    #[test]
    fn index_status_format() {
        let mut status = toge_core::ipc::StatusResponse {
            indexed_count: 1_234_567,
            status: toge_core::ipc::DaemonStatus::Ready,
            status_message: "Ready".into(),
            watcher_healthy: true,
            watched_dir_count: 0,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 0,
            watcher_backend: toge_core::ipc::WatcherBackend::None,
            watch_limit: None,
        };
        assert_eq!(index_status(&status), "Ready | 1,234,567 indexed");
        assert_eq!(index_health(Some(&status)), crate::IndexHealth::Ready);
        assert_eq!(index_health(None), crate::IndexHealth::Unavailable);
        status.status = toge_core::ipc::DaemonStatus::Indexing;
        status.status_message = "Scanning /home".into();
        status.indexed_count = 999;
        assert_eq!(
            index_status(&status),
            "Indexing | Scanning /home | 999 indexed"
        );
        assert_eq!(index_health(Some(&status)), crate::IndexHealth::Working);
        status.watcher_healthy = false;
        status.watch_failure_count = 2;
        assert_eq!(
            index_status(&status),
            "Live updates unavailable | 999 indexed"
        );
        status.status = toge_core::ipc::DaemonStatus::Error;
        assert_eq!(index_health(Some(&status)), crate::IndexHealth::Failed);
    }

    #[test]
    fn daemon_busy_status_format() {
        let mut status = toge_core::ipc::StatusResponse {
            indexed_count: 0,
            status: toge_core::ipc::DaemonStatus::LoadingIndex,
            status_message: "Checking for cached index".into(),
            watcher_healthy: false,
            watched_dir_count: 0,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 0,
            watcher_backend: toge_core::ipc::WatcherBackend::None,
            watch_limit: None,
        };
        assert_eq!(
            daemon_busy_status(&status),
            "Loading index: Checking for cached index"
        );
        status.status = toge_core::ipc::DaemonStatus::Indexing;
        status.status_message = "Indexing 1/2: /home/user".into();
        status.indexed_count = 14_520;
        assert_eq!(
            daemon_busy_status(&status),
            "Indexing 1/2: /home/user (14,520 indexed)"
        );
        status.status_message = "Scanning /home".into();
        assert_eq!(
            daemon_busy_status(&status),
            "Indexing: Scanning /home (14,520 indexed)"
        );
        status.status = toge_core::ipc::DaemonStatus::Starting;
        status.status_message = String::new();
        status.indexed_count = 0;
        assert_eq!(daemon_busy_status(&status), "Starting…");
    }

    #[test]
    fn live_updates_view_formats_inotify_headroom_fanotify_and_enospc() {
        use toge_core::ipc::{DaemonStatus, StatusResponse, WatcherBackend};
        let base = StatusResponse {
            indexed_count: 10_000,
            status: DaemonStatus::Ready,
            status_message: "Indexed 10000 entries".into(),
            watcher_healthy: true,
            watched_dir_count: 4_120,
            watch_failure_count: 0,
            watch_overflow_count: 0,
            watcher_log: Vec::new(),
            last_updated_unix: 0,
            build_duration_ms: 50,
            watcher_backend: WatcherBackend::Inotify,
            watch_limit: Some(207_486),
        };

        let inotify = live_updates_view(&base, false);
        assert_eq!(
            inotify.status_text,
            "Active: inotify (4,120 / 207,486 directories)"
        );
        assert!(inotify.headroom_note.is_empty());
        assert!(inotify.active);
        assert!(inotify.can_upgrade);
        assert!(!inotify.degraded);
        assert_eq!(inotify.action_label, "Upgrade to fanotify…");

        // >= 80% triggers non-intrusive headroom note
        let high_usage = StatusResponse {
            watched_dir_count: 170_000,
            ..base.clone()
        };
        let high_view = live_updates_view(&high_usage, false);
        assert!(high_view.headroom_note.contains("81%"));
        assert!(high_view.headroom_note.contains("170,000 / 207,486"));
        assert!(high_view.can_upgrade);

        // fanotify mode hides upgrade button and headroom note
        let fanotify = StatusResponse {
            watcher_backend: WatcherBackend::Fanotify,
            watched_dir_count: 2,
            watch_limit: None,
            ..base.clone()
        };
        let fanotify_view = live_updates_view(&fanotify, false);
        assert_eq!(
            fanotify_view.status_text,
            "Active: fanotify (system-wide, 2 filesystems)"
        );
        assert!(fanotify_view.headroom_note.is_empty());
        assert!(fanotify_view.active);
        assert!(!fanotify_view.can_upgrade);

        // Still starting: neither active nor degraded
        let starting = StatusResponse {
            status: DaemonStatus::Indexing,
            watcher_healthy: false,
            ..base.clone()
        };
        let starting_view = live_updates_view(&starting, false);
        assert!(!starting_view.active && !starting_view.degraded);
        assert!(!fanotify_view.degraded);

        // ENOSPC degraded state shows explicit watch-limit wording
        let enospc = StatusResponse {
            watcher_healthy: false,
            watched_dir_count: 207_486,
            watch_failure_count: 1,
            status_message: "Live updates unavailable: ENOSPC: inotify watch limit reached".into(),
            ..base
        };
        let enospc_view = live_updates_view(&enospc, true);
        assert!(enospc_view.degraded && !enospc_view.active);
        assert!(!enospc_view.can_upgrade);
        assert!(enospc_view.status_text.contains("watch limit"));
        assert!(enospc_view.status_text.contains("207,486 / 207,486"));
        assert_eq!(enospc_view.action_label, "Upgrade to fanotify…");
        assert_eq!(
            index_status(&enospc),
            "Live updates paused (watch limit) | 10,000 indexed"
        );
    }

    #[test]
    fn watcher_hit_watch_limit_persists_in_watcher_log_after_reindex_message() {
        let mut status = toge_core::ipc::StatusResponse {
            indexed_count: 500,
            status: toge_core::ipc::DaemonStatus::Ready,
            status_message: "Indexed 500 entries".into(),
            watcher_healthy: false,
            watcher_backend: toge_core::ipc::WatcherBackend::Inotify,
            watched_dir_count: 100,
            watch_limit: Some(100),
            watch_failure_count: 1,
            watch_overflow_count: 0,
            watcher_log: vec!["[1] ENOSPC: inotify watch limit exceeded".into()],
            last_updated_unix: 0,
            build_duration_ms: 0,
        };
        status.watcher_healthy = false;
        status.status_message = "Indexed 500 entries".into();
        status.watcher_log = vec!["[1] ENOSPC: inotify watch limit exceeded".into()];
        assert!(watcher_hit_watch_limit(&status));
    }
}
