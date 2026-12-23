//! Systemwide window commands via the XDG `GlobalShortcuts` portal. Portal work
//! stays off the Slint thread; only granted activations enter the event loop.
use crate::instance::Request;
use crate::shortcuts::Shortcuts;
use crate::windows;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};
use zbus::MatchRule;
use zbus::blocking::{Connection, MessageIterator, Proxy, connection};
use zbus::message::Type;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Str};

pub type PortalResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub type Options = HashMap<String, OwnedValue>;
/// Shortcut ids with their properties, D-Bus type `a(sa{sv})`.
type PortalShortcuts = Vec<(String, Options)>;
/// Shortcut id, label and preferred trigger.
type Entry = (&'static str, &'static str, String);

pub const DEST: &str = "org.freedesktop.portal.Desktop";
pub const PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";
pub const REQUEST_INTERFACE: &str = "org.freedesktop.portal.Request";
const SESSION_INTERFACE: &str = "org.freedesktop.portal.Session";
/// Limit for method replies and for requests that need no user input.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// `BindShortcuts` usually waits for the user to answer a desktop dialog.
const DIALOG_TIMEOUT: Duration = Duration::from_mins(2);

static SENDER: OnceLock<mpsc::Sender<Command>> = OnceLock::new();
static STATUS: Mutex<String> = Mutex::new(String::new());
static GRANTED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);
static PORTAL_AVAILABLE: AtomicBool = AtomicBool::new(false);
static PORTAL_VERSION: AtomicU32 = AtomicU32::new(0);
static CAN_CONFIGURE: AtomicBool = AtomicBool::new(false);
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(0);

enum Command {
    Refresh(Shortcuts),
    Configure,
    /// `ShortcutsChanged` for a session. Handled by the worker so that it is
    /// applied after the reply to any request already in progress.
    Changed(OwnedObjectPath, PortalShortcuts),
    /// The desktop closed a session.
    Closed(String),
}

/// A `Response` signal: request path, response code and results.
#[derive(Debug)]
pub struct Response {
    path: String,
    /// 0 for success, 1 when the user cancelled, 2 when it ended in some other way.
    pub code: u32,
    pub results: Options,
}

impl Response {
    /// The results, or an error unless the request succeeded.
    fn accepted(self) -> io::Result<Options> {
        if self.code == 0 {
            Ok(self.results)
        } else {
            Err(io::Error::other(format!(
                "the desktop declined the request (code {})",
                self.code
            )))
        }
    }
}

pub fn status() -> String {
    STATUS.lock().unwrap().clone()
}

/// Whether the desktop offers the `GlobalShortcuts` portal.
pub fn portal_available() -> bool {
    PORTAL_AVAILABLE.load(Ordering::Acquire)
}

/// The portal's interface version, or 0 while it is unavailable.
pub fn portal_version() -> u32 {
    PORTAL_VERSION.load(Ordering::Acquire)
}

/// Whether the desktop can show its own shortcut settings for the active session.
pub fn can_configure() -> bool {
    CAN_CONFIGURE.load(Ordering::Acquire)
}

/// Desktop-granted shortcut ids with the trigger text to display. The text is
/// empty when the desktop did not report a trigger.
pub fn granted_triggers() -> HashMap<String, String> {
    GRANTED.lock().unwrap().clone().unwrap_or_default()
}

fn publish(message: impl Into<String>) {
    let message = message.into();
    STATUS.lock().unwrap().clone_from(&message);
    let _ = slint::invoke_from_event_loop(move || windows::set_global_shortcut_status(&message));
}

pub fn start() {
    let (tx, rx) = mpsc::channel();
    if SENDER.set(tx.clone()).is_err() {
        return;
    }
    std::thread::spawn(move || {
        if let Err(error) = run(tx, &rx) {
            PORTAL_AVAILABLE.store(false, Ordering::Release);
            CAN_CONFIGURE.store(false, Ordering::Release);
            publish(format!(
                "Systemwide shortcuts unavailable: {error}. Use compositor bindings for toge-slint --toggle, --hide, or --new-window."
            ));
        }
    });
    refresh(&Shortcuts::load(&crate::shortcuts::path()));
}

pub fn refresh(shortcuts: &Shortcuts) {
    if let Some(sender) = SENDER.get() {
        let _ = sender.send(Command::Refresh(shortcuts.clone()));
    }
}

/// Opens the desktop's shortcut settings, or requests the shortcuts again when
/// the portal cannot show them.
pub fn configure() {
    let sent = SENDER
        .get()
        .is_some_and(|sender| sender.send(Command::Configure).is_ok());
    if !sent {
        publish(
            "Systemwide shortcuts are unavailable on this desktop. Use compositor bindings for toge-slint --toggle, --hide, or --new-window.",
        );
    }
}

fn run(tx: mpsc::Sender<Command>, rx: &mpsc::Receiver<Command>) -> PortalResult<()> {
    let connection = connection::Builder::session()?
        .method_timeout(TIMEOUT)
        .build()?;
    crate::portal::register_app(&connection);
    let mut worker = Worker::new(connection, tx)?;
    PORTAL_VERSION.store(worker.version, Ordering::Release);
    PORTAL_AVAILABLE.store(true, Ordering::Release);
    for command in rx {
        worker.handle(command);
    }
    Ok(())
}

struct Worker {
    connection: Connection,
    portal: Proxy<'static>,
    version: u32,
    responses: mpsc::Receiver<Response>,
    /// Session whose shortcuts are bound; shared with the activation listener.
    active: Arc<Mutex<Option<OwnedObjectPath>>>,
    /// Shortcuts most recently requested by the user's settings.
    entries: Vec<Entry>,
}

impl Worker {
    fn new(connection: Connection, commands: mpsc::Sender<Command>) -> PortalResult<Self> {
        let portal = Proxy::new(&connection, DEST, PATH, INTERFACE)?;
        let version = portal.get_property("version")?;
        let active = Arc::new(Mutex::new(None));
        listen_activated(&portal, active.clone())?;
        listen_changed(&portal, commands.clone())?;
        listen_closed(&connection, commands)?;
        let responses = listen_responses(&connection)?;
        Ok(Self {
            connection,
            portal,
            version,
            responses,
            active,
            entries: Vec::new(),
        })
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Refresh(shortcuts) => self.refresh(shortcuts.global_entries()),
            Command::Configure => self.configure(),
            Command::Changed(session, shortcuts) => {
                if self.session().as_ref() == Some(&session) {
                    self.publish_granted(parse_triggers(shortcuts));
                }
            }
            Command::Closed(path) => {
                if self
                    .session()
                    .is_some_and(|session| session.as_str() == path)
                {
                    self.set_session(None);
                    publish(
                        "The desktop ended the systemwide shortcut session. Change a shortcut to request it again.",
                    );
                }
            }
        }
    }

    fn session(&self) -> Option<OwnedObjectPath> {
        self.active.lock().unwrap().clone()
    }

    /// Records the bound session. Grants belong to a session, so clearing it
    /// also clears them.
    fn set_session(&self, session: Option<OwnedObjectPath>) {
        CAN_CONFIGURE.store(self.version >= 2 && session.is_some(), Ordering::Release);
        if session.is_none() {
            *GRANTED.lock().unwrap() = None;
        }
        *self.active.lock().unwrap() = session;
    }

    fn publish_granted(&self, granted: HashMap<String, String>) {
        let message = format_granted_status(&granted, &self.entries);
        *GRANTED.lock().unwrap() = Some(granted);
        publish(message);
    }

    fn refresh(&mut self, entries: Vec<Entry>) {
        // A session accepts BindShortcuts only once, so it can be kept only
        // while the requested shortcuts stay the same.
        if entries == self.entries
            && let Some(session) = self.session()
            && let Ok(granted) = self.list(&session)
        {
            self.publish_granted(granted);
            return;
        }
        self.entries = entries;
        self.rebind();
    }

    fn rebind(&self) {
        if let Some(previous) = self.session() {
            self.set_session(None);
            self.close(previous.as_str(), SESSION_INTERFACE);
        }
        if self.entries.is_empty() {
            publish(
                "No systemwide shortcuts assigned. Add one above to request it from your desktop.",
            );
            return;
        }
        publish("Requesting systemwide shortcuts from the desktop…");
        match self.bind() {
            Ok((session, granted)) => {
                self.set_session(Some(session));
                self.publish_granted(granted);
            }
            Err(error) => publish(format!("Could not register systemwide shortcuts: {error}")),
        }
    }

    fn configure(&self) {
        let Some(session) = self.session().filter(|_| self.version >= 2) else {
            self.rebind();
            return;
        };
        // Unlike the other calls this returns no Request; edits arrive through
        // ShortcutsChanged.
        let result: zbus::Result<()> = self
            .portal
            .call("ConfigureShortcuts", &(session, "", Options::new()));
        if let Err(error) = result {
            publish(format!(
                "Could not open the desktop's shortcut settings: {error}"
            ));
        }
    }

    fn bind(&self) -> PortalResult<(OwnedObjectPath, HashMap<String, String>)> {
        let create = self.request(TIMEOUT, |mut options| {
            let token = format!("toge_session_{}", next_token());
            options.insert("session_handle_token".to_string(), string_value(&token));
            self.portal.call("CreateSession", &options)
        })?;
        let session: String = create
            .get("session_handle")
            .ok_or_else(|| io::Error::other("Portal did not return a session"))?
            .clone()
            .try_into()?;
        let session = OwnedObjectPath::try_from(session)?;
        let definitions: PortalShortcuts = self
            .entries
            .iter()
            .map(|(id, label, trigger)| {
                let properties = HashMap::from([
                    ("description".to_string(), string_value(label)),
                    ("preferred_trigger".to_string(), string_value(trigger)),
                ]);
                ((*id).to_string(), properties)
            })
            .collect();
        let response = self.request(DIALOG_TIMEOUT, |options| {
            self.portal
                .call("BindShortcuts", &(&session, definitions, "", options))
        });
        match response {
            Ok(results) => Ok((session, response_triggers(&results))),
            Err(error) => {
                self.close(session.as_str(), SESSION_INTERFACE);
                Err(error)
            }
        }
    }

    fn list(&self, session: &OwnedObjectPath) -> PortalResult<HashMap<String, String>> {
        let results = self.request(TIMEOUT, |options| {
            self.portal.call("ListShortcuts", &(session, options))
        })?;
        Ok(response_triggers(&results))
    }

    /// Closes a portal `Request` or `Session` object, ignoring failures because
    /// it may already be gone.
    fn close(&self, path: &str, interface: &str) {
        let _ = self
            .connection
            .call_method(Some(DEST), path, Some(interface), "Close", &());
    }

    fn request(
        &self,
        timeout: Duration,
        call: impl FnOnce(Options) -> zbus::Result<OwnedObjectPath>,
    ) -> PortalResult<Options> {
        let token = format!("toge_{}", next_token());
        let options = HashMap::from([("handle_token".to_string(), string_value(&token))]);
        let handle = call(options)?;
        let result = wait_for_response(&self.responses, handle.as_str(), timeout);
        if matches!(&result, Err(error) if error.kind() == io::ErrorKind::TimedOut) {
            self.close(handle.as_str(), REQUEST_INTERFACE);
        }
        Ok(result?.accepted()?)
    }
}

/// Unique suffix for the object path elements this process asks the portal to use.
pub fn next_token() -> String {
    format!(
        "{}_{}",
        std::process::id(),
        NEXT_REQUEST.fetch_add(1, Ordering::Relaxed)
    )
}

fn string_value(value: &str) -> OwnedValue {
    OwnedValue::from(Str::from(value))
}

fn listen_activated(
    portal: &Proxy<'static>,
    active: Arc<Mutex<Option<OwnedObjectPath>>>,
) -> PortalResult<()> {
    let activations = portal.receive_signal("Activated")?;
    std::thread::spawn(move || {
        for message in activations {
            let body: Result<(OwnedObjectPath, String, u64, Options), _> =
                message.body().deserialize();
            let Ok((session, id, _, _)) = body else {
                continue;
            };
            if active.lock().unwrap().as_ref() != Some(&session) {
                continue;
            }
            let request = match id.as_str() {
                "toggle-window" => Request::Toggle,
                "show-window" => Request::Show,
                "hide-window" => Request::Hide,
                "global-new-window" => Request::NewWindow,
                _ => continue,
            };
            let _ = slint::invoke_from_event_loop(move || windows::handle(request));
        }
    });
    Ok(())
}

fn listen_changed(portal: &Proxy<'static>, commands: mpsc::Sender<Command>) -> PortalResult<()> {
    let changes = portal.receive_signal("ShortcutsChanged")?;
    std::thread::spawn(move || {
        for message in changes {
            if let Ok((session, shortcuts)) = message.body().deserialize()
                && commands.send(Command::Changed(session, shortcuts)).is_err()
            {
                break;
            }
        }
    });
    Ok(())
}

fn listen_closed(connection: &Connection, commands: mpsc::Sender<Command>) -> PortalResult<()> {
    let messages = portal_signals(connection, SESSION_INTERFACE, "Closed")?;
    std::thread::spawn(move || {
        for message in messages.flatten() {
            if let Some(path) = message.header().path()
                && commands.send(Command::Closed(path.to_string())).is_err()
            {
                break;
            }
        }
    });
    Ok(())
}

/// Forwards every `Response` signal to a channel. Subscribing once, before any
/// request, avoids missing a fast reply and lets the worker wait with a timeout.
pub fn listen_responses(connection: &Connection) -> PortalResult<mpsc::Receiver<Response>> {
    let messages = portal_signals(connection, REQUEST_INTERFACE, "Response")?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for message in messages.flatten() {
            let header = message.header();
            let Some(path) = header.path() else {
                continue;
            };
            // Code 2 is the portal's "ended in some other way".
            let (code, results) = message
                .body()
                .deserialize()
                .unwrap_or_else(|_| (2, Options::new()));
            let response = Response {
                path: path.to_string(),
                code,
                results,
            };
            if tx.send(response).is_err() {
                break;
            }
        }
    });
    Ok(rx)
}

pub fn portal_signals(
    connection: &Connection,
    interface: &'static str,
    member: &'static str,
) -> zbus::Result<MessageIterator> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .sender(DEST)?
        .interface(interface)?
        .member(member)?
        .build();
    MessageIterator::for_match_rule(rule, connection, None)
}

/// Waits for the response to the request at `path`, discarding late responses
/// to requests that were already given up on. Any response code is returned.
pub fn wait_for_response(
    responses: &mpsc::Receiver<Response>,
    path: &str,
    timeout: Duration,
) -> io::Result<Response> {
    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let response = responses
            .recv_timeout(remaining)
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => io::Error::new(
                    io::ErrorKind::TimedOut,
                    "the desktop did not answer the request in time",
                ),
                mpsc::RecvTimeoutError::Disconnected => {
                    io::Error::other("the desktop portal connection closed")
                }
            })?;
        if response.path == path {
            return Ok(response);
        }
    }
}

/// Reads the `shortcuts` result of `BindShortcuts` and `ListShortcuts`.
fn response_triggers(results: &Options) -> HashMap<String, String> {
    results
        .get("shortcuts")
        .and_then(|value| PortalShortcuts::try_from(value.clone()).ok())
        .map(parse_triggers)
        .unwrap_or_default()
}

/// Maps each granted id to its `trigger_description`, or to an empty string
/// when the desktop gave none: the shortcut is still granted.
fn parse_triggers(shortcuts: PortalShortcuts) -> HashMap<String, String> {
    shortcuts
        .into_iter()
        .map(|(id, properties)| {
            let trigger = properties
                .get("trigger_description")
                .and_then(|value| <&str>::try_from(value).ok())
                .unwrap_or_default()
                .trim()
                .to_string();
            (id, trigger)
        })
        .collect()
}

fn format_granted_status(granted: &HashMap<String, String>, requested: &[Entry]) -> String {
    let shortcuts: Vec<String> = requested
        .iter()
        .filter_map(|(id, label, _)| {
            granted.get(*id).map(|trigger| {
                if trigger.is_empty() {
                    format!("{label} (no trigger reported)")
                } else {
                    format!("{label} ({trigger})")
                }
            })
        })
        .collect();
    if shortcuts.is_empty() {
        return "The desktop did not grant any systemwide shortcuts.".to_string();
    }
    format!(
        "{} of {} systemwide shortcut(s) granted by the desktop: {}.",
        shortcuts.len(),
        requested.len(),
        shortcuts.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use zbus::zvariant::Value;

    fn shortcut(id: &str, properties: &[(&str, &str)]) -> (String, Options) {
        let properties = properties
            .iter()
            .map(|(key, value)| ((*key).to_string(), string_value(value)))
            .collect();
        (id.to_string(), properties)
    }

    fn triggers(entries: &[(&str, &str)]) -> HashMap<String, String> {
        entries
            .iter()
            .map(|(id, trigger)| ((*id).to_string(), (*trigger).to_string()))
            .collect()
    }

    fn requested() -> Vec<Entry> {
        vec![
            ("toggle-window", "Toggle window", "CTRL+space".to_string()),
            ("hide-window", "Hide window", "CTRL+h".to_string()),
        ]
    }

    fn response(path: &str, code: u32) -> Response {
        Response {
            path: path.to_string(),
            code,
            results: HashMap::from([("path".to_string(), string_value(path))]),
        }
    }

    #[test]
    fn response_payload_yields_every_trigger_description() {
        let shortcuts = vec![
            shortcut(
                "toggle-window",
                &[
                    ("description", "Toggle window"),
                    ("trigger_description", "Ctrl+Space"),
                ],
            ),
            shortcut("hide-window", &[("trigger_description", " Meta+H ")]),
        ];
        let value = OwnedValue::try_from(Value::from(shortcuts)).unwrap();
        let results = HashMap::from([("shortcuts".to_string(), value)]);
        assert_eq!(
            response_triggers(&results),
            triggers(&[("toggle-window", "Ctrl+Space"), ("hide-window", "Meta+H")])
        );
    }

    #[test]
    fn missing_empty_or_mistyped_descriptions_stay_granted() {
        let mistyped = HashMap::from([("trigger_description".to_string(), OwnedValue::from(7u32))]);
        let shortcuts = vec![
            shortcut("missing", &[("description", "Toggle window")]),
            shortcut("empty", &[("trigger_description", "")]),
            ("mistyped".to_string(), mistyped),
        ];
        assert_eq!(
            parse_triggers(shortcuts),
            triggers(&[("missing", ""), ("empty", ""), ("mistyped", "")])
        );
    }

    #[test]
    fn absent_or_mistyped_shortcuts_grant_nothing() {
        assert!(response_triggers(&HashMap::new()).is_empty());
        let results = HashMap::from([("shortcuts".to_string(), string_value("nope"))]);
        assert!(response_triggers(&results).is_empty());
    }

    #[test]
    fn granted_status_lists_triggers_in_requested_order() {
        assert_eq!(
            format_granted_status(
                &triggers(&[("hide-window", ""), ("toggle-window", "Meta+Space")]),
                &requested()
            ),
            "2 of 2 systemwide shortcut(s) granted by the desktop: Toggle window (Meta+Space), Hide window (no trigger reported)."
        );
    }

    #[test]
    fn granted_status_counts_only_requested_shortcuts() {
        assert_eq!(
            format_granted_status(
                &triggers(&[("hide-window", "Meta+H"), ("unknown", "Meta+U")]),
                &requested()
            ),
            "1 of 2 systemwide shortcut(s) granted by the desktop: Hide window (Meta+H)."
        );
        assert_eq!(
            format_granted_status(&HashMap::new(), &requested()),
            "The desktop did not grant any systemwide shortcuts."
        );
    }

    #[test]
    fn waiting_skips_stale_responses() {
        let (tx, rx) = mpsc::channel();
        tx.send(response("/stale", 1)).unwrap();
        tx.send(response("/current", 0)).unwrap();
        let response = wait_for_response(&rx, "/current", TIMEOUT).unwrap();
        let results = response.accepted().unwrap();
        assert_eq!(<&str>::try_from(&results["path"]).unwrap(), "/current");
    }

    #[test]
    fn waiting_reports_declined_dropped_and_disconnected_requests() {
        let (tx, rx) = mpsc::channel();
        tx.send(response("/current", 1)).unwrap();
        let declined = wait_for_response(&rx, "/current", TIMEOUT).unwrap();
        assert_eq!(declined.code, 1);
        let declined = declined.accepted().unwrap_err();
        assert!(declined.to_string().contains("code 1"));

        let dropped = wait_for_response(&rx, "/current", Duration::from_millis(10)).unwrap_err();
        assert_eq!(dropped.kind(), io::ErrorKind::TimedOut);

        drop(tx);
        let closed = wait_for_response(&rx, "/current", TIMEOUT).unwrap_err();
        assert_eq!(closed.kind(), io::ErrorKind::Other);
    }
}
