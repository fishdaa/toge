//! Native search-controls verification against an isolated, real daemon.
//! Run with `TOGE_SOCKET` and XDG paths pointing at the visual fixture profile.
#![allow(
    dead_code,
    reason = "reuse the real app modules without launching its tray or portal integration"
)]

#[path = "../src/access.rs"]
mod access;
#[path = "../src/actions.rs"]
mod actions;
#[path = "../src/advanced_search.rs"]
mod advanced_search;
#[path = "../src/bookmarks.rs"]
mod bookmarks;
#[path = "../src/client.rs"]
mod client;
#[path = "../src/completion.rs"]
mod completion;
#[path = "../src/diagnostics.rs"]
mod diagnostics;
#[path = "../src/export.rs"]
mod export;
#[path = "../src/filters.rs"]
mod filters;
#[path = "../src/format.rs"]
mod format;
#[path = "../src/global_shortcuts.rs"]
mod global_shortcuts;
#[path = "../src/highlight.rs"]
mod highlight;
#[path = "../src/history.rs"]
mod history;
#[path = "../src/home.rs"]
mod home;
#[path = "../src/instance.rs"]
mod instance;
#[path = "../src/model.rs"]
mod model;
#[path = "../src/options_search.rs"]
mod options_search;
#[path = "../src/portal.rs"]
mod portal;
#[path = "../src/preferences.rs"]
mod preferences;
#[path = "../src/preview.rs"]
mod preview;
#[path = "../src/properties.rs"]
mod properties;
#[path = "../src/rename.rs"]
mod rename;
#[path = "../src/search_assist.rs"]
mod search_assist;
#[path = "../src/search_controls.rs"]
mod search_controls;
#[path = "../src/settings.rs"]
mod settings;
#[path = "../src/shortcuts.rs"]
mod shortcuts;
#[path = "../src/terminal.rs"]
mod terminal;
#[path = "../src/thumbnails.rs"]
mod thumbnails;
#[path = "../src/tray.rs"]
mod tray;
#[path = "../src/windows.rs"]
mod windows;
#[path = "../src/worker.rs"]
mod worker;
slint::include_modules!();

use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::{ComponentHandle, LogicalPosition, LogicalSize, Model};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

fn key(ui: &AppWindow, text: slint::SharedString) {
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn click(ui: &AppWindow, position: LogicalPosition) {
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerPressed {
        position,
        button: PointerEventButton::Left,
    });
    ui.window().dispatch_event(WindowEvent::PointerReleased {
        position,
        button: PointerEventButton::Left,
    });
}

fn replace_query(ui: &AppWindow, text: &str) {
    ui.invoke_focus_search();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    key(ui, "a".into());
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    key(ui, Key::Backspace.into());
    for ch in text.chars() {
        key(ui, ch.to_string().into());
    }
}

/// Pick the choice at `place` in the rail's File type popover with the keyboard.
fn choose_type(ui: &AppWindow, place: usize, preset: i32) {
    click(ui, LogicalPosition::new(18.0, 94.0));
    assert!(ui.get_filter_open());
    for _ in 0..ui.get_filter_presets().row_count() {
        key(ui, Key::UpArrow.into());
    }
    for _ in 0..place {
        key(ui, Key::DownArrow.into());
    }
    key(ui, Key::Return.into());
    assert!(!ui.get_filter_open());
    assert_eq!(ui.get_filter_preset(), preset);
}

fn ready(ui: &AppWindow, total: usize) {
    assert!(!ui.get_busy(), "still busy: {}", ui.get_status());
    assert!(!ui.get_has_error(), "{}", ui.get_status());
    assert_eq!(
        worker::results(ui).total(),
        total,
        "query={}",
        ui.get_query_text()
    );
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::args().nth(1).expect("fixture root");
    let ui = windows::open()?;
    let timer = slint::Timer::default();
    let step = Rc::new(Cell::new(0));
    let weak = ui.as_weak();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        let ui = weak.upgrade().unwrap();
        let stage = step.get() + 1;
        step.set(stage);
        println!("stage {stage}: query={} rows={} busy={} error={} status={}", ui.get_query_text(), worker::results(&ui).total(), ui.get_busy(), ui.get_has_error(), ui.get_status());
        match stage {
            1 => { assert!(!ui.get_busy()); replace_query(&ui, "Report"); assert!(ui.get_busy(), "typing must enter the loading state"); }
            2 => { ready(&ui, 513); replace_query(&ui, "case: Report"); }
            3 => { ready(&ui, 257); assert!(ui.get_match_case()); replace_query(&ui, "case: ww: Report"); }
            4 => { ready(&ui, 256); assert!(ui.get_match_whole_word()); replace_query(&ui, "regex: ^Report-[0-9]+\\.pdf$"); }
            5 => { ready(&ui, 512); assert!(ui.get_regex_enabled()); replace_query(&ui, "case: regex: ^Report-[0-9]+\\.pdf$"); }
            6 => { ready(&ui, 256); replace_query(&ui, ""); }
            7 => { choose_type(&ui, 5, 1); }
            8 => { ready(&ui, 1026); choose_type(&ui, 6, 2); }
            9 => { ready(&ui, 2); choose_type(&ui, 1, 3); }
            10 => { ready(&ui, 128); choose_type(&ui, 3, 4); }
            11 => { ready(&ui, 514); choose_type(&ui, 7, 5); }
            12 => { ready(&ui, 128); choose_type(&ui, 8, 6); }
            13 => { ready(&ui, 128); choose_type(&ui, 2, 7); }
            14 => { ready(&ui, 128); replace_query(&ui, "file: Nested"); }
            15 => { ready(&ui, 0); replace_query(&ui, "path: file: Nested"); }
            16 => { ready(&ui, 1); assert!(ui.get_match_path()); replace_query(&ui, &format!("parent:\"{root}\" ext:pdf")); }
            17 => { ready(&ui, 513); assert_eq!(ui.get_filter_preset(), 10); replace_query(&ui, "attrib:H"); }
            18 => { ready(&ui, 1); replace_query(&ui, "child:foo"); }
            19 => { assert!(ui.get_has_error()); assert!(ui.get_has_query_error()); assert!(ui.get_status().contains("unsupported search filter: child:")); assert!(!ui.get_status().contains("reconnect")); replace_query(&ui, "video:"); }
            20 => { ready(&ui, 128); assert_eq!(ui.get_filter_preset(), 6); replace_query(&ui, "regex:["); }
            21 => { assert!(ui.get_has_error()); assert!(ui.get_has_query_error()); assert!(ui.get_regex_enabled()); replace_query(&ui, "zzz-no-match"); }
            22 => { ready(&ui, 0); assert!(!ui.get_regex_enabled()); replace_query(&ui, "file:"); }
            23 => { ready(&ui, 1026); click(&ui, LogicalPosition::new(120.0, 210.0)); key(&ui, Key::PageDown.into()); }
            24 => { assert!(ui.get_selected() > 0); ui.window().dispatch_event(WindowEvent::PointerScrolled { position: LogicalPosition::new(150.0, 350.0), delta_x: 0.0, delta_y: -700.0 }); }
            25 => {
                if std::env::var_os("NIRI_SOCKET").is_some() {
                    let output = std::process::Command::new("niri").args(["msg", "--json", "windows"]).output().unwrap();
                    assert!(output.status.success());
                    let windows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
                    let window = windows.iter().find(|window| window["pid"].as_u64() == Some(u64::from(std::process::id()))).expect("native fixture window");
                    let id = window["id"].as_u64().unwrap().to_string();
                    println!("Resizing native fixture window {id}");
                    assert!(std::process::Command::new("niri").args(["msg", "action", "move-window-to-floating", "--id", &id]).status().unwrap().success());
                    assert!(std::process::Command::new("niri").args(["msg", "action", "set-window-width", "--id", &id, "560"]).status().unwrap().success());
                }
                ui.window().set_size(LogicalSize::new(560.0, 720.0));
            }
            26 => {
                if std::env::var_os("NIRI_SOCKET").is_some() {
                    let output = std::process::Command::new("niri").args(["msg", "--json", "windows"]).output().unwrap();
                    let windows: Vec<serde_json::Value> = serde_json::from_slice(&output.stdout).unwrap();
                    let window = windows.iter().find(|window| window["pid"].as_u64() == Some(u64::from(std::process::id()))).unwrap();
                    println!("Native window layout: {}", window["layout"]);
                    let id = window["id"].as_u64().unwrap().to_string();
                    assert!(std::process::Command::new("niri").args(["msg", "action", "set-window-width", "--id", &id, "560"]).status().unwrap().success());
                }
            }
            27 => { let size = ui.window().size().to_logical(ui.window().scale_factor()); assert!(size.width < 700.0, "narrow fixture width={}", size.width); }
            28 => { ready(&ui, 1026); println!("PASS: file type popover, typed option synchronization, all presets, quoted parent/hidden filters, error recovery, loading, focus, keyboard navigation, scrolling and narrow layout"); }
            30 => { windows::shutdown(); slint::quit_event_loop().unwrap(); }
            _ => {}
        }
    });
    slint::run_event_loop_until_quit()?;
    Ok(())
}
