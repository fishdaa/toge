mod access;
mod actions;
mod advanced_search;
mod bookmarks;
mod client;
mod completion;
mod diagnostics;
mod export;
mod filters;
mod folder_query;
mod format;
mod global_shortcuts;
mod highlight;
mod history;
mod home;
mod instance;
#[cfg(test)]
mod latency_bench;
mod model;
mod options_search;
mod portal;
mod preferences;
mod preview;
mod properties;
mod rename;
mod search_assist;
mod search_controls;
mod search_provider;
mod settings;
mod shortcuts;
mod terminal;
mod thumbnails;
mod tray;
mod windows;
mod worker;
slint::include_modules!();

const USAGE: &str = "Usage: toge-ui [--new-window] [--query <text>] [--in-folder <folder>]
       toge-ui --toggle | --hide | --background | --search-provider | --version | --help";

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    RequestWatcherAccess(std::path::PathBuf),
    SearchProvider,
    Run(instance::Request),
}

fn parse_cli(args: &[std::ffi::OsString]) -> Result<CliAction, String> {
    if args
        .first()
        .is_some_and(|arg| arg == "--request-watcher-access")
    {
        return if args.len() == 2 {
            Ok(CliAction::RequestWatcherAccess(std::path::PathBuf::from(
                &args[1],
            )))
        } else {
            Err("Usage: toge-ui --request-watcher-access path/to/toged".into())
        };
    }
    match args {
        [arg] if arg == "--help" || arg == "-h" => Ok(CliAction::Help),
        [arg] if arg == "--version" || arg == "-V" => Ok(CliAction::Version),
        [arg] if arg == "--search-provider" => Ok(CliAction::SearchProvider),
        [] => Ok(CliAction::Run(instance::Request::Show)),
        args => match args {
            [arg] => instance::Request::from_arg(arg.to_str()),
            _ => None,
        }
        .map_or_else(|| parse_search(args), Ok)
        .map(CliAction::Run),
    }
}

/// The options that say what to search for. Their values are taken as they are, also
/// when they start with a dash.
fn parse_search(args: &[std::ffi::OsString]) -> Result<instance::Request, String> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let (mut query, mut folder, mut new_window) = (None, None, false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--new-window" {
            new_window = true;
            continue;
        }
        // `--query=text` or `--query text`.
        let bytes = arg.as_bytes();
        let (name, value) = match bytes.iter().position(|byte| *byte == b'=') {
            Some(at) => (&bytes[..at], Some(bytes[at + 1..].to_vec())),
            None => (bytes, None),
        };
        let target = match name {
            b"--query" => &mut query,
            b"--in-folder" => &mut folder,
            _ => return Err(USAGE.into()),
        };
        let value = match value {
            Some(value) => std::ffi::OsString::from_vec(value),
            None => args.next().ok_or(USAGE)?.clone(),
        };
        if target.replace(value).is_some() {
            return Err(USAGE.into());
        }
    }
    let mut text = match &folder {
        // With a space, so that text typed after it is a word of its own.
        Some(folder) => {
            folder_query::within(std::path::Path::new(folder), &folder_query::roots())? + " "
        }
        None => String::new(),
    };
    if let Some(query) = &query {
        text.push_str(query.to_str().ok_or("The search text is not valid UTF-8")?);
    }
    if text.len() > instance::MAX_QUERY {
        return Err("The search text is too long".into());
    }
    Ok(instance::Request::Search {
        query: text,
        new_window,
    })
}

fn print_help() {
    println!("toge-ui {}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("{USAGE}");
    println!();
    println!("Options:");
    println!("  --query <text>        Search for a text, which may use filters such as ext:pdf");
    println!("  --in-folder <folder>  Search in a folder and its subfolders");
    println!("  --new-window          Open a new search window");
    println!("  --toggle              Show or hide the search window");
    println!("  --hide                Hide the search window if running");
    println!("  --background          Start in the background tray without opening a window");
    println!("  --search-provider     Answer searches from GNOME Shell and KRunner over D-Bus");
    println!("                        (started by the desktop; exits when idle)");
    println!("  -h, --help            Print help");
    println!("  -V, --version         Print version");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let action = parse_cli(&args).unwrap_or_else(|error| {
        eprintln!("{error}");
        std::process::exit(2);
    });
    let request = match action {
        CliAction::Help => {
            print_help();
            return Ok(());
        }
        CliAction::Version => {
            println!("toge-ui {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliAction::RequestWatcherAccess(path) => return access::request(&path),
        CliAction::SearchProvider => return search_provider::run(),
        CliAction::Run(request) => request,
    };
    let socket = instance::socket_path();
    match instance::send(&socket, &request) {
        Ok(true) => return Ok(()),
        Ok(false) => {}
        Err(error) => eprintln!("Could not reach the running Toge instance: {error}"),
    }
    if request == instance::Request::Hide {
        // There is nothing to hide when no GUI instance is running.
        return Ok(());
    }
    // Without the socket this process still works, but later launches start
    // their own instance instead of opening or toggling a window here.
    let listener = instance::bind(&socket)
        .inspect_err(|error| eprintln!("Toge single-instance socket unavailable: {error}"))
        .ok();
    // Initialize the Slint backend on the main thread before background threads
    // can invoke callbacks into the event loop, without opening a window.
    slint::BackendSelector::new().select()?;
    // The Wayland app_id and X11 WM_CLASS, so desktops match toge.desktop.
    slint::set_xdg_app_id(portal::APP_ID)?;
    if request == instance::Request::Background {
        tray::set_background(true);
        let daemon_socket = client::socket_path();
        std::thread::spawn(move || {
            if let Err(error) = client::ensure_daemon_running(&daemon_socket) {
                eprintln!("Could not start toged in background: {error}");
            }
        });
    } else {
        windows::try_handle(&request)?;
    }
    let owns_socket = listener.is_some();
    if let Some(listener) = listener {
        instance::serve(listener, |request| {
            let _ = slint::invoke_from_event_loop(move || windows::handle(&request));
        });
    }
    tray::start();
    global_shortcuts::start();
    // Hidden (toggled) windows keep the GUI running; closing the last window
    // quits unless the tray icon is registered.
    let result = slint::run_event_loop_until_quit();
    windows::shutdown();
    tray::stop();
    if owns_socket {
        let _ = std::fs::remove_file(&socket);
    }
    result?;
    Ok(())
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use std::ffi::OsString;

    fn os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn cli_version_and_help_flags_parse_cleanly() {
        assert_eq!(parse_cli(&os(&["--version"])), Ok(CliAction::Version));
        assert_eq!(parse_cli(&os(&["-V"])), Ok(CliAction::Version));
        assert_eq!(parse_cli(&os(&["--help"])), Ok(CliAction::Help));
        assert_eq!(parse_cli(&os(&["-h"])), Ok(CliAction::Help));
        assert_eq!(
            parse_cli(&os(&["--search-provider"])),
            Ok(CliAction::SearchProvider)
        );
        assert_eq!(
            parse_cli(&os(&["--toggle"])),
            Ok(CliAction::Run(instance::Request::Toggle))
        );
        assert_eq!(
            parse_cli(&os(&[])),
            Ok(CliAction::Run(instance::Request::Show))
        );
        assert!(parse_cli(&os(&["--unknown"])).is_err());
        assert!(parse_cli(&os(&["--version", "--help"])).is_err());
    }

    fn search(args: &[&str]) -> (String, bool) {
        match parse_cli(&os(args)) {
            Ok(CliAction::Run(instance::Request::Search { query, new_window })) => {
                (query, new_window)
            }
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn query_is_taken_as_it_is() {
        for text in [
            "report ext:pdf",
            "",
            "--toggle",
            "a=b",
            "$(touch /tmp/x); `id` \"q\" 'r' %f",
            "line\nbreak",
        ] {
            assert_eq!(search(&["--query", text]), (text.into(), false));
            assert_eq!(
                search(&[&format!("--query={text}"), "--new-window"]),
                (text.into(), true)
            );
        }
        assert_eq!(
            search(&["--new-window", "--query", "a"]),
            ("a".into(), true)
        );
    }

    #[test]
    fn folder_comes_before_the_query() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().canonicalize().unwrap().join("My Files");
        std::fs::create_dir(&folder).unwrap();
        let folder = folder.to_str().unwrap();
        let scope = format!("under:\"{folder}\" ");
        assert_eq!(search(&["--in-folder", folder]), (scope.clone(), false));
        assert_eq!(
            search(&["--query", "ext:pdf", "--in-folder", folder]),
            (format!("{scope}ext:pdf"), false)
        );
        let missing = format!("{folder}/missing");
        assert!(parse_cli(&os(&["--in-folder", &missing])).is_err());
    }

    #[test]
    fn unclear_searches_are_refused() {
        use std::os::unix::ffi::OsStringExt;
        for args in [
            &["--query"][..],
            &["--in-folder"],
            &["--query", "a", "--query", "b"],
            &["--query", "a", "--toggle"],
            &["--query", "a", "stray"],
            &["--new-window", "--hide"],
            &["report"],
        ] {
            assert_eq!(parse_cli(&os(args)), Err(USAGE.into()), "{args:?}");
        }
        let long = "x".repeat(instance::MAX_QUERY + 1);
        assert!(parse_cli(&os(&["--query", &long])).is_err());
        let invalid = [OsString::from("--query"), OsString::from_vec(vec![0xff])];
        assert!(parse_cli(&invalid).is_err());
    }
}
