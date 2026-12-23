//! Opening a folder in the user's terminal emulator.
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Terminals tried when `$TERMINAL` is unset or not installed. The first two
/// are launchers that follow the user's or the distribution's choice.
const PROBED: &[&str] = &[
    "xdg-terminal-exec",
    "x-terminal-emulator",
    "kitty",
    "foot",
    "alacritty",
    "wezterm",
    "ghostty",
    "gnome-terminal",
    "ptyxis",
    "konsole",
    "xfce4-terminal",
    "xterm",
];

/// Arguments that make `terminal` start in `dir`. Terminals without such an
/// option start in the directory they are launched from.
fn directory_args(terminal: &str, dir: &Path) -> Vec<OsString> {
    let joined = |flag: &str| {
        let mut arg = OsString::from(flag);
        arg.push(dir);
        vec![arg]
    };
    match terminal {
        "kitty" => vec!["--directory".into(), dir.into()],
        "alacritty" => vec!["--working-directory".into(), dir.into()],
        "wezterm" => vec!["start".into(), "--cwd".into(), dir.into()],
        "konsole" => vec!["--workdir".into(), dir.into()],
        "ptyxis" => {
            let mut args = vec!["--new-window".into()];
            args.extend(joined("--working-directory="));
            args
        }
        "foot" | "ghostty" | "gnome-terminal" | "xfce4-terminal" => joined("--working-directory="),
        _ => Vec::new(),
    }
}

fn find_program(name: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let runnable = |path: &Path| {
        path.metadata()
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        let path = PathBuf::from(name);
        return runnable(&path).then_some(path);
    }
    std::env::split_paths(path_var?)
        .map(|dir| dir.join(name))
        .find(|path| runnable(path))
}

/// The program and arguments that open a terminal in `dir`: `preferred` (the
/// value of `$TERMINAL`, which may carry arguments), else an installed one.
fn resolve(
    dir: &Path,
    preferred: Option<&str>,
    path_var: Option<&OsStr>,
) -> Option<(PathBuf, Vec<OsString>)> {
    let preferred = preferred.map(|value| value.split_whitespace().collect::<Vec<_>>());
    preferred
        .into_iter()
        .chain(PROBED.iter().map(|name| vec![*name]))
        .find_map(|words| {
            let (name, own_args) = words.split_first()?;
            let program = find_program(name, path_var)?;
            let kind = Path::new(name).file_name()?.to_str()?;
            let mut args: Vec<OsString> = own_args.iter().map(OsString::from).collect();
            args.extend(directory_args(kind, dir));
            Some((program, args))
        })
}

pub fn open(dir: &Path) -> io::Result<()> {
    let preferred = std::env::var("TERMINAL").ok();
    let path_var = std::env::var_os("PATH");
    let (program, args) =
        resolve(dir, preferred.as_deref(), path_var.as_deref()).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "No terminal emulator found. Set $TERMINAL to the one you use.",
            )
        })?;
    crate::actions::launch(Command::new(program).args(args).current_dir(dir))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn install(dir: &Path, name: &str, mode: u32) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, "").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[test]
    fn terminal_env_wins_then_installed_terminals_are_probed_in_order() {
        let bin = tempfile::tempdir().unwrap();
        let path_var = Some(bin.path().as_os_str());
        let dir = Path::new("/srv/my files");
        assert_eq!(resolve(dir, None, path_var), None);
        assert_eq!(resolve(dir, Some("kitty"), None), None);

        let xterm = install(bin.path(), "xterm", 0o755);
        let foot = install(bin.path(), "foot", 0o755);
        // Not executable, so it is skipped although it is probed first.
        install(bin.path(), "kitty", 0o644);
        let foot_command = (foot, vec!["--working-directory=/srv/my files".into()]);
        assert_eq!(resolve(dir, None, path_var).unwrap(), foot_command);
        assert_eq!(
            resolve(dir, Some("xterm"), path_var).unwrap(),
            (xterm.clone(), vec![])
        );
        // Unset, blank or missing choices fall back to probing.
        for missing in ["", "  ", "kitty", "/nonexistent/term"] {
            assert_eq!(
                resolve(dir, Some(missing), path_var).unwrap(),
                foot_command,
                "{missing:?}"
            );
        }
        // Arguments in $TERMINAL are kept, and a full path selects its flag.
        let wezterm = install(bin.path(), "wezterm", 0o755);
        let value = format!("{} --skip-config", wezterm.display());
        assert_eq!(
            resolve(dir, Some(&value), path_var).unwrap(),
            (
                wezterm,
                ["--skip-config", "start", "--cwd", "/srv/my files"]
                    .map(OsString::from)
                    .to_vec()
            )
        );
    }

    #[test]
    fn each_terminal_gets_its_own_directory_option() {
        let dir = Path::new("/srv");
        for (terminal, expected) in [
            ("kitty", vec!["--directory", "/srv"]),
            ("alacritty", vec!["--working-directory", "/srv"]),
            ("ghostty", vec!["--working-directory=/srv"]),
            ("gnome-terminal", vec!["--working-directory=/srv"]),
            ("ptyxis", vec!["--new-window", "--working-directory=/srv"]),
            ("konsole", vec!["--workdir", "/srv"]),
            ("xfce4-terminal", vec!["--working-directory=/srv"]),
            // These start in the directory they are launched from.
            ("xterm", vec![]),
            ("xdg-terminal-exec", vec![]),
        ] {
            assert_eq!(directory_args(terminal, dir), expected, "{terminal}");
        }
    }
}
