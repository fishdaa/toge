mod access;
mod actions;
mod advanced_search;
mod bookmarks;
mod client;
mod completion;
mod diagnostics;
mod export;
mod filters;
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
mod settings;
mod shortcuts;
mod terminal;
mod thumbnails;
mod tray;
mod windows;
mod worker;
slint::include_modules!();

const USAGE: &str =
    "Usage: toge-ui [--new-window | --toggle | --hide | --background | --version | --help]";

#[derive(Debug, PartialEq, Eq)]
enum CliAction {
    Help,
    Version,
    RequestWatcherAccess(std::path::PathBuf),
    Run(instance::Request),
}

fn parse_cli(args: &[std::ffi::OsString]) -> Result<CliAction, &'static str> {
    if args
        .first()
        .is_some_and(|arg| arg == "--request-watcher-access")
    {
        return if args.len() == 2 {
            Ok(CliAction::RequestWatcherAccess(std::path::PathBuf::from(
                &args[1],
            )))
        } else {
            Err("Usage: toge-ui --request-watcher-access path/to/toged")
        };
    }
    match args {
        [arg] if arg == "--help" || arg == "-h" => Ok(CliAction::Help),
        [arg] if arg == "--version" || arg == "-V" => Ok(CliAction::Version),
        [] => instance::Request::from_arg(None)
            .map(CliAction::Run)
            .ok_or(USAGE),
        [arg] => instance::Request::from_arg(arg.to_str())
            .map(CliAction::Run)
            .ok_or(USAGE),
        _ => Err(USAGE),
    }
}

fn print_help() {
    println!("toge-ui {}", env!("CARGO_PKG_VERSION"));
    println!();
    println!("{USAGE}");
    println!();
    println!("Options:");
    println!("  --new-window   Open a new search window");
    println!("  --toggle       Show or hide the search window");
    println!("  --hide         Hide the search window if running");
    println!("  --background   Start in the background tray without opening a window");
    println!("  -h, --help     Print help");
    println!("  -V, --version  Print version");
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let request = match parse_cli(&args)? {
        CliAction::Help => {
            print_help();
            return Ok(());
        }
        CliAction::Version => {
            println!("toge-ui {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliAction::RequestWatcherAccess(path) => return access::request(&path),
        CliAction::Run(request) => request,
    };
    let socket = instance::socket_path();
    match instance::send(&socket, request) {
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
        windows::open()?;
    }
    let owns_socket = listener.is_some();
    if let Some(listener) = listener {
        instance::serve(listener, |request| {
            let _ = slint::invoke_from_event_loop(move || windows::handle(request));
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
}
