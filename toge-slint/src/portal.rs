//! Desktop portal calls other than `GlobalShortcuts`: identifying this app to
//! the portal, the "Open with…" application chooser, and the file chooser.
use crate::global_shortcuts::{
    DEST, Options, PATH, PortalResult, REQUEST_INTERFACE, TIMEOUT, listen_responses, next_token,
    portal_signals, wait_for_response,
};
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zbus::blocking::{Connection, connection};
use zbus::zvariant::{Fd, ObjectPath, OwnedObjectPath, OwnedValue, Value};

/// Matches the installed `toge.desktop`.
pub const APP_ID: &str = "toge";

/// How long a file chooser may stay open. It is closed afterwards.
const CHOOSER_TIMEOUT: Duration = Duration::from_mins(5);

static REGISTERED: AtomicBool = AtomicBool::new(false);

/// Whether the portal accepted [`APP_ID`] for this process.
pub fn app_registered() -> bool {
    REGISTERED.load(Ordering::Acquire)
}

/// Tell the portal which app `connection` belongs to. Without it the portal
/// guesses from the systemd scope, which fails when Toge is started from a
/// terminal. It must be the first portal call on the connection. Failure is
/// harmless: older portals lack the interface, and newer ones refuse an id
/// without an installed desktop file.
pub fn register_app(connection: &Connection) {
    let options = HashMap::<&str, Value>::new();
    let accepted = connection
        .call_method(
            Some(DEST),
            PATH,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &(APP_ID, options),
        )
        .is_ok();
    REGISTERED.store(accepted, Ordering::Release);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Choice {
    Opened,
    Cancelled,
    Failed,
}

/// Show the desktop's application chooser for `file` and wait for the answer.
/// An error means that the desktop has no chooser.
pub fn choose_app(file: &File) -> zbus::Result<Choice> {
    choose_app_on(&connect()?, file)
}

/// A connection for one dialog. The portal drops the dialog when the connection
/// that asked for it closes, so keep it until the answer arrives.
fn connect() -> zbus::Result<Connection> {
    let connection = connection::Builder::session()?
        .method_timeout(TIMEOUT)
        .build()?;
    register_app(&connection);
    Ok(connection)
}

fn choose_app_on(connection: &Connection, file: &File) -> zbus::Result<Choice> {
    // Subscribe first so that a fast answer is not missed.
    let responses = portal_signals(connection, REQUEST_INTERFACE, "Response")?;
    let token = format!("toge_open_{}", next_token());
    let options = HashMap::from([
        ("handle_token", Value::from(token)),
        ("ask", Value::from(true)),
    ]);
    let handle: OwnedObjectPath = connection
        .call_method(
            Some(DEST),
            PATH,
            Some("org.freedesktop.portal.OpenURI"),
            "OpenFile",
            &("", Fd::from(file), options),
        )?
        .body()
        .deserialize()?;
    for message in responses {
        let message = message?;
        if message.header().path().map(ObjectPath::as_str) != Some(handle.as_str()) {
            continue;
        }
        let (code, _): (u32, HashMap<String, OwnedValue>) = message.body().deserialize()?;
        return Ok(match code {
            0 => Choice::Opened,
            1 => Choice::Cancelled,
            _ => Choice::Failed,
        });
    }
    Ok(Choice::Failed)
}

/// How asking for a save location ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveOutcome {
    Chosen(PathBuf),
    /// The file chooser was shown but ended without a usable location, so
    /// nothing may be written.
    Cancelled,
    /// The desktop has no file chooser, or it could not be reached.
    Unavailable(String),
}

/// Ask where to save a file, starting in `folder` with the file name `name`.
/// The desktop confirms replacing an existing file. The dialog is closed, and
/// counts as cancelled, after [`CHOOSER_TIMEOUT`].
pub fn choose_save_path(name: &str, folder: &Path) -> SaveOutcome {
    let connection = match connect() {
        Ok(connection) => connection,
        Err(error) => return SaveOutcome::Unavailable(error.to_string()),
    };
    let outcome = choose_save_path_on(&connection, name, folder)
        .unwrap_or_else(|error| SaveOutcome::Unavailable(error.to_string()));
    // Also ends the thread that listens for responses.
    let _ = connection.close();
    outcome
}

/// An error means that the chooser could not be reached.
fn choose_save_path_on(
    connection: &Connection,
    name: &str,
    folder: &Path,
) -> PortalResult<SaveOutcome> {
    // Subscribe first so that a fast answer is not missed.
    let responses = listen_responses(connection)?;
    let token = format!("toge_save_{}", next_token());
    let options = save_options(name, folder, &token);
    let handle: OwnedObjectPath = connection
        .call_method(
            Some(DEST),
            PATH,
            Some("org.freedesktop.portal.FileChooser"),
            "SaveFile",
            &("", "Export results", options),
        )?
        .body()
        .deserialize()?;
    match wait_for_response(&responses, handle.as_str(), CHOOSER_TIMEOUT) {
        Ok(response) => Ok(save_outcome(response.code, &response.results)),
        Err(error) if error.kind() == io::ErrorKind::TimedOut => {
            let _ = connection.call_method(
                Some(DEST),
                handle.as_str(),
                Some(REQUEST_INTERFACE),
                "Close",
                &(),
            );
            Ok(SaveOutcome::Cancelled)
        }
        Err(error) => Err(error.into()),
    }
}

/// What the file chooser's response means. Every answer proves that there is a
/// chooser, so none of them is `Unavailable`.
fn save_outcome(code: u32, results: &Options) -> SaveOutcome {
    match code {
        0 => chosen_path(results).map_or_else(
            || {
                eprintln!("The file chooser did not return a local file");
                SaveOutcome::Cancelled
            },
            SaveOutcome::Chosen,
        ),
        1 => SaveOutcome::Cancelled,
        // Some desktops answer 2 when the dialog's window is closed.
        _ => {
            eprintln!("The file chooser closed without an answer (code {code})");
            SaveOutcome::Cancelled
        }
    }
}

fn save_options<'a>(name: &'a str, folder: &Path, token: &'a str) -> HashMap<&'a str, Value<'a>> {
    // The portal expects a null-terminated byte string.
    let mut folder = folder.as_os_str().as_bytes().to_vec();
    folder.push(0);
    HashMap::from([
        ("handle_token", Value::from(token)),
        ("modal", Value::from(true)),
        ("current_name", Value::from(name)),
        ("current_folder", Value::from(folder)),
    ])
}

/// The first of the `uris` in a file chooser's results, as a local path.
fn chosen_path(results: &Options) -> Option<PathBuf> {
    let uris = Vec::<String>::try_from(results.get("uris")?.clone()).ok()?;
    let uri = url::Url::parse(uris.first()?).ok()?;
    let path = uri.to_file_path().ok()?;
    path.file_name().is_some().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results(uris: &[&str]) -> Options {
        let uris: Vec<String> = uris.iter().map(ToString::to_string).collect();
        Options::from([(
            "uris".to_string(),
            OwnedValue::try_from(Value::from(uris)).unwrap(),
        )])
    }

    #[test]
    fn chosen_files_are_decoded_and_must_be_local() {
        assert_eq!(
            chosen_path(&results(&["file:///srv/my%20exports/%C3%A9.csv"])),
            Some("/srv/my exports/é.csv".into())
        );
        for uris in [
            &["https://example.com/a.csv"][..],
            &["file:///"],
            &["a.csv"],
            &[],
        ] {
            assert_eq!(chosen_path(&results(uris)), None, "{uris:?}");
        }
        assert_eq!(chosen_path(&Options::new()), None);
    }

    #[test]
    fn only_a_chosen_local_file_is_saved_to() {
        let chosen = results(&["file:///srv/a.csv"]);
        assert_eq!(
            save_outcome(0, &chosen),
            SaveOutcome::Chosen("/srv/a.csv".into())
        );
        for code in [1, 2] {
            assert_eq!(save_outcome(code, &chosen), SaveOutcome::Cancelled);
            assert_eq!(save_outcome(code, &Options::new()), SaveOutcome::Cancelled);
        }
        assert_eq!(
            save_outcome(0, &results(&["https://example.com/a.csv"])),
            SaveOutcome::Cancelled
        );
    }

    #[test]
    fn save_dialog_starts_with_the_suggested_name_and_folder() {
        let options = save_options("toge-export-1.csv", Path::new("/srv/dl"), "token");
        assert_eq!(options["current_name"], Value::from("toge-export-1.csv"));
        assert_eq!(options["current_folder"].value_signature(), "ay");
        assert_eq!(
            options["current_folder"],
            Value::from(b"/srv/dl\0".to_vec())
        );
    }
}
