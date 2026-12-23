//! Desktop portal calls other than `GlobalShortcuts`: identifying this app to
//! the portal, and the "Open with…" application chooser.
use crate::global_shortcuts::{DEST, PATH, REQUEST_INTERFACE, TIMEOUT, next_token, portal_signals};
use std::collections::HashMap;
use std::fs::File;
use std::sync::atomic::{AtomicBool, Ordering};
use zbus::blocking::{Connection, connection};
use zbus::zvariant::{Fd, ObjectPath, OwnedObjectPath, OwnedValue, Value};

/// Matches the installed `toge.desktop`.
pub const APP_ID: &str = "toge";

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
    // The portal drops the dialog when the connection that asked for it closes,
    // so this one lives until the answer arrives.
    let connection = connection::Builder::session()?
        .method_timeout(TIMEOUT)
        .build()?;
    register_app(&connection);
    choose_app_on(&connection, file)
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
