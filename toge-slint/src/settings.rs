//! Daemon configuration (`config.toml`) and XDG autostart helpers used by the
//! Options window.
use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use toge_core::config::Config;

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn desktop_exec_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg.chars().any(|ch| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    '"' | '\''
                        | '\\'
                        | '`'
                        | '$'
                        | '>'
                        | '<'
                        | '~'
                        | '|'
                        | '&'
                        | ';'
                        | '*'
                        | '?'
                        | '#'
                        | '('
                        | ')'
                        | '='
                )
        });
    if !needs_quotes {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for ch in arg.chars() {
        if matches!(ch, '"' | '`' | '$' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

fn autostart_desktop_entry(exe: Option<&Path>) -> String {
    let program = exe.map_or_else(
        || "toge-slint".to_string(),
        |path| path.to_string_lossy().into_owned(),
    );
    let exec = format!("{} --background", desktop_exec_arg(&program));
    format!(
        "[Desktop Entry]\nType=Application\nName=Toge\nComment=Fast local file search\nExec={exec}\nIcon=toge\nTerminal=false\nCategories=Utility;\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Base XDG configuration directory (`$XDG_CONFIG_HOME`, or `$HOME/.config`).
pub fn xdg_config_home() -> PathBuf {
    xdg_config_home_from(env::var_os("XDG_CONFIG_HOME"), env::var_os("HOME"))
}

fn xdg_config_home_from(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
) -> PathBuf {
    if let Some(dir) = xdg
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    PathBuf::from(home.unwrap_or_default()).join(".config")
}

/// Path to `toged`'s `config.toml`.
pub fn config_path() -> PathBuf {
    xdg_config_home().join("toge/config.toml")
}

/// Path to Toge's XDG autostart desktop entry inside `config_home`.
pub fn autostart_path(config_home: &Path) -> PathBuf {
    config_home.join("autostart/toge.desktop")
}

/// Whether XDG autostart is currently enabled under `config_home`.
pub fn autostart_enabled(config_home: &Path) -> bool {
    let Ok(contents) = std::fs::read_to_string(autostart_path(config_home)) else {
        return false;
    };
    let mut enabled = true;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("Hidden=true")
            || trimmed.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
        {
            enabled = false;
        }
    }
    enabled
}

/// Enable or disable Toge's XDG autostart entry under `config_home`.
pub fn set_autostart(config_home: &Path, enabled: bool) -> io::Result<()> {
    let path = autostart_path(config_home);
    if !enabled {
        return match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        };
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("Missing autostart directory"))?;
    std::fs::create_dir_all(parent)?;
    let temp = parent.join(format!(
        ".toge-autostart-{}-{}.tmp",
        std::process::id(),
        NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (|| {
        let entry = autostart_desktop_entry(env::current_exe().ok().as_deref());
        file.write_all(entry.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, &path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temp);
    }
    result
}

/// Load `config.toml`, falling back to defaults if the file does not exist yet.
pub fn load_config(path: &Path) -> Result<Config, String> {
    Config::load(path)
}

/// Toggle `config.index_size` in `config.toml`.
pub fn set_index_size(path: &Path, enabled: bool) -> Result<Config, String> {
    let mut config = Config::load(path)?;
    config.index_size = enabled;
    config.save(path)?;
    Ok(config)
}

fn expand_tilde(input: &str) -> String {
    if input == "~" {
        return env::var("HOME").unwrap_or_else(|_| input.to_string());
    }
    if let Some(rest) = input.strip_prefix("~/")
        && let Ok(home) = env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    input.to_string()
}

/// Add an indexed root folder to `config.toml`.
pub fn add_root(path: &Path, raw: &str) -> Result<Config, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a folder path to add.".to_string());
    }
    let candidate = PathBuf::from(expand_tilde(trimmed));
    let mut config = Config::load(path)?;
    if config.roots.iter().any(|existing| existing == &candidate) {
        return Err(format!("Folder already indexed: {}", candidate.display()));
    }
    config.roots.push(candidate);
    config.save(path)?;
    Ok(config)
}

/// Remove an indexed root folder from `config.toml`.
pub fn remove_root(path: &Path, target: &str) -> Result<Config, String> {
    let mut config = Config::load(path)?;
    let before = config.roots.len();
    config
        .roots
        .retain(|existing| existing.to_string_lossy() != target);
    if config.roots.len() == before {
        return Err(format!("Folder not found: {target}"));
    }
    config.save(path)?;
    Ok(config)
}

/// Add an excluded folder name or path to `config.toml`.
pub fn add_exclude_folder(path: &Path, raw: &str) -> Result<Config, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a folder name or path to exclude.".to_string());
    }
    let entry = expand_tilde(trimmed);
    let mut config = Config::load(path)?;
    if config
        .exclude_folders
        .iter()
        .any(|existing| existing == &entry)
    {
        return Err(format!("Folder already excluded: {entry}"));
    }
    config.exclude_folders.push(entry);
    config.save(path)?;
    Ok(config)
}

/// Remove an excluded folder entry from `config.toml`.
pub fn remove_exclude_folder(path: &Path, target: &str) -> Result<Config, String> {
    let mut config = Config::load(path)?;
    let before = config.exclude_folders.len();
    config.exclude_folders.retain(|existing| existing != target);
    if config.exclude_folders.len() == before {
        return Err(format!("Excluded folder not found: {target}"));
    }
    config.save(path)?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn xdg_config_home_prefers_env_then_home_dot_config() {
        assert_eq!(
            xdg_config_home_from(Some(OsString::from("/tmp/xdg")), Some(OsString::from("/h"))),
            PathBuf::from("/tmp/xdg")
        );
        assert_eq!(
            xdg_config_home_from(Some(OsString::new()), Some(OsString::from("/h"))),
            PathBuf::from("/h/.config")
        );
        assert_eq!(
            xdg_config_home_from(None, Some(OsString::from("/h"))),
            PathBuf::from("/h/.config")
        );
    }

    #[test]
    fn autostart_enable_and_disable_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let config_home = xdg_config_home_from(Some(dir.path().as_os_str().to_os_string()), None);
        assert!(!autostart_enabled(&config_home));

        set_autostart(&config_home, true).unwrap();
        assert!(autostart_enabled(&config_home));
        let desktop = autostart_path(&config_home);
        assert!(desktop.is_file());
        let contents = std::fs::read_to_string(&desktop).unwrap();
        assert!(contents.contains("Exec=") && contents.contains(" --background"));
        assert!(contents.contains("Type=Application"));
        assert!(contents.contains("Name=Toge"));

        // Disabling removes the desktop file and is idempotent.
        set_autostart(&config_home, false).unwrap();
        assert!(!autostart_enabled(&config_home));
        assert!(!desktop.exists());
        set_autostart(&config_home, false).unwrap();

        // A desktop file marked Hidden=true counts as disabled.
        std::fs::create_dir_all(desktop.parent().unwrap()).unwrap();
        std::fs::write(&desktop, "[Desktop Entry]\nHidden=true\n").unwrap();
        assert!(!autostart_enabled(&config_home));
    }

    #[test]
    fn config_index_size_toggle_and_folder_add_remove_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("toge/config.toml");

        let cfg = set_index_size(&path, false).unwrap();
        assert!(!cfg.index_size);
        assert!(!load_config(&path).unwrap().index_size);

        let cfg = set_index_size(&path, true).unwrap();
        assert!(cfg.index_size);
        assert!(load_config(&path).unwrap().index_size);

        let cfg = add_root(&path, "  /srv/projects  ").unwrap();
        assert!(cfg.roots.contains(&PathBuf::from("/srv/projects")));
        // Duplicates and empty inputs are rejected cleanly.
        assert!(add_root(&path, "/srv/projects").is_err());
        assert!(add_root(&path, "   ").is_err());

        let cfg = add_exclude_folder(&path, "node_modules").unwrap();
        assert_eq!(cfg.exclude_folders, vec!["node_modules"]);
        let cfg = add_exclude_folder(&path, "/srv/projects/target").unwrap();
        assert_eq!(
            cfg.exclude_folders,
            vec!["node_modules", "/srv/projects/target"]
        );
        assert!(add_exclude_folder(&path, "node_modules").is_err());
        assert!(add_exclude_folder(&path, "").is_err());

        // Reload from disk to verify persistence and preservation of index_size.
        let reloaded = load_config(&path).unwrap();
        assert!(reloaded.index_size);
        assert!(reloaded.roots.contains(&PathBuf::from("/srv/projects")));
        assert_eq!(
            reloaded.exclude_folders,
            vec!["node_modules", "/srv/projects/target"]
        );

        let cfg = remove_root(&path, "/srv/projects").unwrap();
        assert!(!cfg.roots.contains(&PathBuf::from("/srv/projects")));
        assert!(remove_root(&path, "/srv/projects").is_err());

        let cfg = remove_exclude_folder(&path, "node_modules").unwrap();
        assert_eq!(cfg.exclude_folders, vec!["/srv/projects/target"]);
        assert!(remove_exclude_folder(&path, "missing").is_err());
    }

    #[test]
    fn autostart_entry_quotes_executable_paths_with_spaces() {
        let entry = autostart_desktop_entry(Some(Path::new("/opt/My Apps/toge-slint")));
        assert!(entry.contains("Exec=\"/opt/My Apps/toge-slint\" --background"));
        let plain = autostart_desktop_entry(Some(Path::new("/usr/local/bin/toge-slint")));
        assert!(plain.contains("Exec=/usr/local/bin/toge-slint --background"));
    }
}
