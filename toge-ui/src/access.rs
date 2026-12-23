use slint::ComponentHandle;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const CAPABILITIES: &str = "cap_dac_read_search,cap_sys_admin=ep";

fn system_tool(name: &str) -> io::Result<PathBuf> {
    ["/usr/bin", "/usr/sbin", "/bin", "/sbin"]
        .into_iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("Install {name} to enable live updates."),
            )
        })
}

fn has_capabilities(binary: &Path, getcap: &Path) -> io::Result<bool> {
    let output = Command::new(getcap).arg(binary).output()?;
    if !output.status.success() {
        return Err(io::Error::other(
            "Could not check background service access.",
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim()
        == format!("{} {CAPABILITIES}", binary.display()))
}

fn file_identity(binary: &Path) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = std::fs::symlink_metadata(binary)?;
    if !meta.file_type().is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Refusing to grant capabilities to a symlink or non-regular file.",
        ));
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Refusing to grant capabilities to a non-executable file.",
        ));
    }
    Ok((meta.dev(), meta.ino()))
}

fn grant(binary: &Path, pkexec: &Path, setcap: &Path, getcap: &Path) -> io::Result<()> {
    let before = file_identity(binary)?;
    let output = Command::new(pkexec)
        .arg("--disable-internal-agent")
        .arg(setcap)
        .arg(CAPABILITIES)
        .arg(binary)
        .output()?;
    match output.status.code() {
        Some(0) => {
            if file_identity(binary)? != before {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "Background service binary changed during approval.",
                ));
            }
            if has_capabilities(binary, getcap)? {
                Ok(())
            } else {
                Err(io::Error::other(
                    "Access could not be verified. Live updates remain disabled.",
                ))
            }
        }
        Some(126) => Err(io::Error::other(
            "Approval was cancelled. You can try again or cancel setup.",
        )),
        _ => Err(io::Error::other(
            "Access was not approved. Check that a system authentication agent is running, then try again.",
        )),
    }
}

fn grant_if_needed(
    binary: &Path,
    getcap: &Path,
    pkexec: impl FnOnce() -> io::Result<PathBuf>,
    setcap: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<()> {
    if has_capabilities(binary, getcap)? {
        return Ok(());
    }
    grant(binary, &pkexec()?, &setcap()?, getcap)
}

/// Grant fanotify capabilities to `binary` via Polkit (`pkexec setcap`) and
/// verify them with `getcap`. Succeeds immediately if already granted.
pub fn grant_live_updates(binary: &Path) -> io::Result<()> {
    file_identity(binary)?;
    let binary = binary.canonicalize()?;
    let getcap = system_tool("getcap")?;
    grant_if_needed(
        &binary,
        &getcap,
        || system_tool("pkexec"),
        || system_tool("setcap"),
    )
}

pub fn request(binary: &Path) -> Result<(), Box<dyn std::error::Error>> {
    file_identity(binary)?;
    let binary = binary.canonicalize()?;
    let getcap = system_tool("getcap")?;
    if has_capabilities(&binary, &getcap)? {
        return Ok(());
    }
    let ui = crate::AccessWindow::new()?;
    let theme = crate::preferences::load(&crate::preferences::path()).theme;
    crate::preferences::apply_theme(&ui, theme);
    let accepted = Arc::new(AtomicBool::new(false));
    ui.on_cancel(|| {
        let _ = slint::quit_event_loop();
    });
    let weak = ui.as_weak();
    ui.window().on_close_requested(move || {
        if weak.upgrade().is_some_and(|ui| ui.get_granting()) {
            slint::CloseRequestResponse::KeepWindowShown
        } else {
            let _ = slint::quit_event_loop();
            slint::CloseRequestResponse::HideWindow
        }
    });
    let weak = ui.as_weak();
    let approved = accepted.clone();
    ui.on_approve(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        if ui.get_granting() {
            return;
        }
        ui.set_granting(true);
        ui.set_message("".into());
        let weak = ui.as_weak();
        let binary = binary.clone();
        let getcap = getcap.clone();
        let approved = approved.clone();
        std::thread::spawn(move || {
            let result = (|| {
                grant(
                    &binary,
                    &system_tool("pkexec")?,
                    &system_tool("setcap")?,
                    &getcap,
                )
            })();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_granting(false);
                match result {
                    Ok(()) => {
                        approved.store(true, Ordering::Relaxed);
                        let _ = slint::quit_event_loop();
                    }
                    Err(error) => ui.set_message(error.to_string().into()),
                }
            });
        });
    });
    ui.run()?;
    if accepted.load(Ordering::Relaxed) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Live update setup was cancelled.",
        )
        .into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Mutex, MutexGuard};

    /// Serializes tests that write fake tools and then execute them. A child
    /// forked by a parallel test can briefly inherit a script's write handle,
    /// which makes executing that script fail with ETXTBSY.
    static EXEC_LOCK: Mutex<()> = Mutex::new(());

    fn exec_lock() -> MutexGuard<'static, ()> {
        EXEC_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn tool(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn approval_uses_fixed_arguments_and_verifies_capabilities() {
        let _guard = exec_lock();
        let dir = tempfile::tempdir().unwrap();
        let binary = tool(dir.path(), "daemon with spaces", "exit 0");
        let pkexec = tool(
            dir.path(),
            "pkexec",
            "printf '%s\\n' \"$@\" > \"$0.args\"; exit 0",
        );
        let setcap = dir.path().join("setcap");
        let getcap = tool(
            dir.path(),
            "getcap",
            "printf '%s cap_dac_read_search,cap_sys_admin=ep\\n' \"$1\"",
        );
        grant(&binary, &pkexec, &setcap, &getcap).unwrap();
        let args = std::fs::read_to_string(pkexec.with_extension("args")).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            vec![
                "--disable-internal-agent",
                setcap.to_str().unwrap(),
                CAPABILITIES,
                binary.to_str().unwrap(),
            ]
        );
    }

    #[test]
    fn cancelled_or_denied_authentication_never_counts_as_approval() {
        let _guard = exec_lock();
        for code in [126, 127] {
            let dir = tempfile::tempdir().unwrap();
            let pkexec = tool(dir.path(), "pkexec", &format!("exit {code}"));
            let binary = tool(dir.path(), "daemon", "exit 0");
            let error = grant(
                &binary,
                &pkexec,
                Path::new("setcap"),
                Path::new("missing-getcap"),
            )
            .unwrap_err();
            assert!(
                error.to_string().contains(if code == 126 {
                    "cancelled"
                } else {
                    "not approved"
                }),
                "exit {code}: {error}"
            );
        }
    }

    #[test]
    fn successful_command_without_capabilities_is_rejected() {
        let _guard = exec_lock();
        let dir = tempfile::tempdir().unwrap();
        let pkexec = tool(dir.path(), "pkexec", "exit 0");
        let getcap = tool(dir.path(), "getcap", "exit 0");
        let binary = tool(dir.path(), "daemon", "exit 0");
        assert!(
            grant(&binary, &pkexec, Path::new("setcap"), &getcap)
                .unwrap_err()
                .to_string()
                .contains("could not be verified")
        );
    }

    #[test]
    fn grant_if_needed_skips_pkexec_when_capabilities_already_present() {
        let _guard = exec_lock();
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("toged");
        let pkexec = tool(dir.path(), "pkexec", "exit 127");
        let getcap = tool(
            dir.path(),
            "getcap",
            "printf '%s cap_dac_read_search,cap_sys_admin=ep\\n' \"$1\"",
        );
        grant_if_needed(
            &binary,
            &getcap,
            || Ok(pkexec.clone()),
            || Ok(PathBuf::from("setcap")),
        )
        .unwrap();
    }

    #[test]
    fn grant_rejects_binary_replaced_during_approval() {
        let _guard = exec_lock();
        let dir = tempfile::tempdir().unwrap();
        let binary = tool(dir.path(), "toged", "exit 0");
        let replacement = tool(dir.path(), "replacement", "exit 0");
        let pkexec = tool(
            dir.path(),
            "pkexec",
            &format!("mv -f {} \"$4\"; exit 0", replacement.display()),
        );
        let getcap = tool(
            dir.path(),
            "getcap",
            "printf %s cap_dac_read_search,cap_sys_admin=ep\n \"$1\"",
        );
        let err = grant(&binary, &pkexec, Path::new("setcap"), &getcap).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(err.to_string().contains("changed during approval"));
    }
}
