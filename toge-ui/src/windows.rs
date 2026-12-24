//! Search windows. Each window has its own query, daemon session and worker;
//! table settings and the About window are shared.
use crate::diagnostics::{self, Snapshot};
use crate::home::{self, Plan};
use crate::instance::Request;
use crate::{
    AboutWindow, AdvancedSearchWindow, AppWindow, OptionsWindow, advanced_search, options_search,
    preferences, search_controls, settings, shortcuts, worker,
};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static GRANTING_LIVE_UPDATES: AtomicBool = AtomicBool::new(false);
static REINDEXING: AtomicBool = AtomicBool::new(false);

struct Entry {
    id: u64,
    ui: AppWindow,
    mailbox: Arc<worker::Mailbox>,
    controls: Rc<search_controls::Controls>,
}

#[derive(Default)]
struct App {
    /// Most recently opened first. Toggle and Show act on the first window.
    windows: Vec<Entry>,
    next_id: u64,
    about: Option<AboutWindow>,
    options: Option<OptionsWindow>,
    advanced_search: Option<AdvancedSearchWindow>,
    /// The search window that the advanced search was opened from.
    advanced_search_for: u64,
    shortcuts: Option<Rc<RefCell<shortcuts::Shortcuts>>>,
    preferences: Option<Rc<RefCell<preferences::UiState>>>,
}

thread_local! {
    static APP: RefCell<App> = RefCell::default();
}

pub fn handle(request: &Request) {
    if let Err(error) = try_handle(request) {
        eprintln!("Could not open a Toge window: {error}");
    }
}

/// [`handle`], for a caller that cannot go on without a window.
pub fn try_handle(request: &Request) -> Result<(), slint::PlatformError> {
    match request {
        Request::Show => show(),
        Request::NewWindow => open().map(|_| ()),
        Request::Toggle => toggle(),
        Request::Hide => hide(),
        Request::Background => Ok(()),
        Request::Search { query, new_window } => {
            let ui = match current().filter(|_| !new_window) {
                Some(ui) => ui,
                None => open_searching(Some(query))?,
            };
            replace_search(&ui, query)
        }
    }
}

/// Show the window of `ui` and search for `query` in it, just as a bookmark does.
fn replace_search(ui: &AppWindow, query: &str) -> Result<(), slint::PlatformError> {
    let shown = reveal(ui);
    ui.invoke_cancel_rename(false);
    ui.invoke_bookmark_apply(query.into());
    shown
}

/// Number of open windows, visible or hidden.
pub fn count() -> usize {
    APP.with_borrow(|app| {
        app.windows.len()
            + usize::from(
                app.options
                    .as_ref()
                    .is_some_and(|ui| ui.window().is_visible()),
            )
    })
}

fn current() -> Option<AppWindow> {
    APP.with_borrow(|app| app.windows.first().map(|entry| entry.ui.clone_strong()))
}

fn show() -> Result<(), slint::PlatformError> {
    match current() {
        Some(ui) => reveal(&ui),
        None => open().map(|_| ()),
    }
}

fn toggle() -> Result<(), slint::PlatformError> {
    match current() {
        Some(ui) if ui.window().is_visible() => ui.hide(),
        Some(ui) => reveal(&ui),
        None => open().map(|_| ()),
    }
}

fn hide() -> Result<(), slint::PlatformError> {
    match current() {
        Some(ui) => ui.hide(),
        None => Ok(()),
    }
}

fn reveal(ui: &AppWindow) -> Result<(), slint::PlatformError> {
    ui.window().set_minimized(false);
    ui.show()?;
    ui.invoke_focus_search();
    Ok(())
}

/// Open and show a new search window with the home search.
pub fn open() -> Result<AppWindow, slint::PlatformError> {
    open_searching(None)
}

/// [`open`], but without the home search if the caller searches for `query` next.
fn open_searching(query: Option<&str>) -> Result<AppWindow, slint::PlatformError> {
    let ui = AppWindow::new()?;
    let results = Rc::new(crate::model::Results::default());
    ui.set_rows(slint::ModelRc::from(results.clone()));
    crate::thumbnails::connect(&ui, results);
    let mailbox = Arc::new(worker::Mailbox::default());
    let state = preference_state();
    preferences::connect(&ui, preferences::path(), state, mailbox.clone());
    let shortcut_state = shortcut_state();
    ui.set_context_menu_hints(shortcut_state.borrow().context_menu_hints());
    ui.set_status_hints(shortcut_state.borrow().status_hints());
    ui.on_shortcut_action(move |text, control, alt, shift, meta| {
        let event = shortcuts::Chord::from_event(&text, control, alt, shift, meta);
        event
            .and_then(|event| shortcut_state.borrow().action(&event))
            .unwrap_or_default()
            .into()
    });
    ui.on_about(show_about);
    ui.on_open_options(show_options);
    ui.on_manage_filters(|| show_filters(None));
    ui.on_save_as_filter(|query| show_filters(Some(&query)));
    ui.on_new_window(|| handle(&Request::NewWindow));
    ui.on_enable_live_updates(enable_live_updates);
    if GRANTING_LIVE_UPDATES.load(Ordering::Relaxed) {
        ui.set_watcher_granting(true);
    }
    let controls = search_controls::connect(&ui);
    let assist = crate::search_assist::connect(&ui, controls.clone());
    crate::preview::connect(&ui);
    let id = APP.with_borrow_mut(|app| {
        app.next_id += 1;
        app.next_id
    });
    ui.on_open_advanced_search(move || show_advanced_search(id));
    let weak = ui.as_weak();
    ui.on_dismiss_window(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let _ = ui.hide();
        if !crate::tray::resident() {
            close(id);
        }
    });
    ui.window().on_close_requested(move || {
        close(id);
        slint::CloseRequestResponse::HideWindow
    });
    for immediate in [false, true] {
        let m = mailbox.clone();
        let weak = ui.as_weak();
        let (assist, controls) = (assist.clone(), controls.clone());
        let callback = move |text: slint::SharedString| {
            if let Some(ui) = weak.upgrade() {
                search(&ui, &m, &text, immediate);
                controls.sync(&ui, &text);
                assist.query_changed(&ui, &text, immediate);
                ui.set_notice("".into());
            }
        };
        if immediate {
            ui.on_submit(callback);
        } else {
            ui.on_query_edited(callback);
        }
    }
    let weak = ui.as_weak();
    let last_click = RefCell::new(None::<(String, std::time::Instant)>);
    ui.on_row_clicked(move |index| {
        if let Some(ui) = weak.upgrade() {
            let Some(path) = worker::results(&ui).path(index) else {
                return;
            };
            let now = std::time::Instant::now();
            let previous = last_click.borrow_mut().take();
            if previous.is_some_and(|(p, at)| {
                p == path && now.duration_since(at) < std::time::Duration::from_millis(400)
            }) {
                ui.invoke_action("open".into());
            } else {
                *last_click.borrow_mut() = Some((path, now));
            }
        }
    });
    crate::actions::connect(&ui, &mailbox);
    ui.show()?;
    let wake_daemon = preference_state().borrow().home.plan("") == Plan::Nothing;
    worker::start(mailbox.clone(), ui.as_weak(), wake_daemon);
    if query.is_none() {
        search(&ui, &mailbox, "", true);
        controls.sync(&ui, "");
    }
    APP.with_borrow_mut(|app| {
        app.windows.insert(
            0,
            Entry {
                id,
                ui: ui.clone_strong(),
                mailbox,
                controls,
            },
        );
    });
    Ok(ui)
}

/// Search for `text`, or do what is set for an empty search. Whatever the window
/// searched for before no longer changes it.
fn search(ui: &AppWindow, mailbox: &worker::Mailbox, text: &str, immediate: bool) {
    refresh_filters();
    let plan = preference_state().borrow().home.plan(text);
    let table = mailbox.sort().unwrap_or((-1, true));
    let (column, ascending) = match &plan {
        Plan::Search { sort, .. } if sort.key().is_some() => sort.column(),
        _ => table,
    };
    ui.set_sort_column(column);
    ui.set_sort_ascending(ascending);
    ui.set_home_hidden(plan == Plan::Nothing);
    match plan {
        Plan::Nothing => {
            mailbox.cancel();
            ui.set_home_query("".into());
            worker::show_nothing(ui);
        }
        Plan::Search { text, home, sort } => {
            ui.set_home_query(if home { text.as_str() } else { "" }.into());
            mailbox.submit(text, sort.key(), immediate);
            ui.set_busy(true);
            ui.set_has_error(false);
            ui.set_has_query_error(false);
            ui.set_status("Searching…".into());
        }
    }
}

/// Close one window for good; the GUI exits once no window remains, unless
/// the tray icon keeps it running.
fn close(id: u64) {
    let entry = APP.with_borrow_mut(|app| {
        let index = app.windows.iter().position(|entry| entry.id == id)?;
        let dialog = app
            .advanced_search
            .as_ref()
            .filter(|_| app.advanced_search_for == id)
            .map(slint::ComponentHandle::clone_strong);
        Some((app.windows.remove(index), dialog))
    });
    let Some((entry, dialog)) = entry else { return };
    // It has no window left to search in.
    if let Some(dialog) = dialog {
        let _ = dialog.hide();
    }
    // Discards the daemon's copy of this window's results and stops its threads.
    entry.mailbox.close();
    // The component is still running its close handler; drop it afterwards.
    slint::Timer::single_shot(std::time::Duration::ZERO, move || drop(entry));
    if count() == 0 && !crate::tray::resident() {
        let _ = slint::quit_event_loop();
    }
}

/// Close every window's session before the process exits.
pub fn shutdown() {
    let windows = APP.with_borrow_mut(|app| {
        app.about = None;
        app.options = None;
        app.advanced_search = None;
        std::mem::take(&mut app.windows)
    });
    for entry in windows {
        entry.mailbox.close();
    }
}

pub fn show_about() {
    let about =
        match APP.with_borrow(|app| app.about.as_ref().map(slint::ComponentHandle::clone_strong)) {
            Some(ui) => ui,
            None => match AboutWindow::new() {
                Ok(ui) => {
                    ui.set_version(concat!("v", env!("CARGO_PKG_VERSION")).into());
                    preferences::apply_theme(&ui, preference_state().borrow().theme);
                    APP.with_borrow_mut(|app| app.about = Some(ui.clone_strong()));
                    ui
                }
                Err(error) => {
                    eprintln!("Could not open About: {error}");
                    return;
                }
            },
        };
    let _ = about.show();
}

/// The advanced search, if it was opened before.
pub fn advanced_search_window() -> Option<AdvancedSearchWindow> {
    APP.with_borrow(|app| {
        app.advanced_search
            .as_ref()
            .map(slint::ComponentHandle::clone_strong)
    })
}

/// Open the advanced search for the search window `id`, as it was left.
fn show_advanced_search(id: u64) {
    APP.with_borrow_mut(|app| app.advanced_search_for = id);
    let dialog = match advanced_search_window().map_or_else(create_advanced_search_window, Ok) {
        Ok(dialog) => dialog,
        Err(error) => {
            eprintln!("Could not open the advanced search: {error}");
            return;
        }
    };
    dialog.window().set_minimized(false);
    if let Err(error) = dialog.show() {
        eprintln!("Could not show the advanced search: {error}");
        return;
    }
    dialog.invoke_focus_first();
}

fn create_advanced_search_window() -> Result<AdvancedSearchWindow, slint::PlatformError> {
    let dialog = AdvancedSearchWindow::new()?;
    preferences::apply_theme(&dialog, preference_state().borrow().theme);
    advanced_search::connect(&dialog, run_advanced_search);
    APP.with_borrow_mut(|app| app.advanced_search = Some(dialog.clone_strong()));
    Ok(dialog)
}

/// Close the advanced search and run `query` in the window it was opened from.
fn run_advanced_search(query: &str) {
    if let Some(dialog) = advanced_search_window() {
        let _ = dialog.hide();
    }
    let target = APP.with_borrow(|app| {
        app.windows
            .iter()
            .find(|entry| entry.id == app.advanced_search_for)
            .map(|entry| entry.ui.clone_strong())
    });
    let Some(ui) = target else { return };
    if let Err(error) = replace_search(&ui, query) {
        eprintln!("Could not show the search window: {error}");
    }
}

fn preference_state() -> Rc<RefCell<preferences::UiState>> {
    APP.with_borrow_mut(|app| {
        app.preferences
            .get_or_insert_with(|| Rc::new(RefCell::new(preferences::load(&preferences::path()))))
            .clone()
    })
}

/// Whether opening a result should dismiss its window.
pub fn hide_on_open() -> bool {
    preference_state().borrow().hide_on_open
}

/// Whether opened files and folders are counted.
pub fn run_history_enabled() -> bool {
    preference_state().borrow().run_history_enabled
}

pub fn apply_theme_to_all(theme: preferences::Theme) {
    APP.with_borrow(|app| {
        for entry in &app.windows {
            preferences::apply_theme(&entry.ui, theme);
        }
        if let Some(options) = &app.options {
            preferences::apply_theme(options, theme);
        }
        if let Some(about) = &app.about {
            preferences::apply_theme(about, theme);
        }
        if let Some(dialog) = &app.advanced_search {
            preferences::apply_theme(dialog, theme);
        }
    });
}

fn shortcut_state() -> Rc<RefCell<shortcuts::Shortcuts>> {
    APP.with_borrow_mut(|app| {
        app.shortcuts
            .get_or_insert_with(|| {
                Rc::new(RefCell::new(shortcuts::Shortcuts::load(&shortcuts::path())))
            })
            .clone()
    })
}

fn string_model(values: Vec<String>) -> slint::ModelRc<slint::SharedString> {
    let items: Vec<slint::SharedString> = values.into_iter().map(Into::into).collect();
    slint::ModelRc::from(Rc::new(slint::VecModel::from(items)))
}

fn apply_config_to_options(ui: &OptionsWindow, config: &toge_core::config::Config) {
    ui.set_index_size(config.index_size);
    ui.set_indexed_folders(string_model(
        config
            .roots
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect(),
    ));
    ui.set_excluded_folders(string_model(config.exclude_folders.clone()));
}

/// Keep an open Options window in sync with periodic daemon status polls.
pub fn sync_options_watcher_status(status: Option<&toge_core::ipc::StatusResponse>) {
    APP.with_borrow(|app| {
        if let Some(options) = &app.options
            && !options.get_live_updates_granting()
        {
            match status {
                Some(status) => apply_live_updates_to_options(options, status),
                None => clear_live_updates_on_options(options),
            }
        }
    });
}

fn clear_live_updates_on_options(ui: &OptionsWindow) {
    ui.set_live_updates_status("Background index service is not running yet.".into());
    ui.set_live_updates_headroom_note("".into());
    ui.set_live_updates_active(false);
    ui.set_live_updates_degraded(false);
    ui.set_live_updates_can_upgrade(false);
    ui.set_live_updates_action_label("".into());
}

fn apply_live_updates_to_options(ui: &OptionsWindow, status: &toge_core::ipc::StatusResponse) {
    let view = crate::format::live_updates_view(status, worker::watcher_degraded(status));
    ui.set_live_updates_status(view.status_text.into());
    ui.set_live_updates_headroom_note(view.headroom_note.into());
    ui.set_live_updates_active(view.active);
    ui.set_live_updates_degraded(view.degraded);
    ui.set_live_updates_can_upgrade(view.can_upgrade);
    ui.set_live_updates_action_label(view.action_label.into());
}

fn refresh_options_state(ui: &OptionsWindow) {
    let theme = preference_state().borrow().theme;
    ui.set_theme_index(theme.index());
    preferences::apply_theme(ui, theme);
    ui.set_hide_on_open(hide_on_open());
    ui.set_run_history_enabled(run_history_enabled());
    ui.set_run_history_message("".into());
    let home = preference_state().borrow().home.clone();
    options_search::show(ui, &home);
    ui.set_autostart_enabled(settings::autostart_enabled(&settings::xdg_config_home()));
    match settings::load_config(&settings::config_path()) {
        Ok(config) => apply_config_to_options(ui, &config),
        Err(error) => ui.set_error_message(format!("Could not load config.toml: {error}").into()),
    }
    ui.set_live_updates_granting(GRANTING_LIVE_UPDATES.load(Ordering::Relaxed));
    ui.set_reindexing(REINDEXING.load(Ordering::Relaxed));
    refresh_options_daemon_status(ui.as_weak());
    refresh_diagnostics(ui);
}

/// Collect the Diagnostics tab's contents off the UI thread.
fn refresh_diagnostics(ui: &OptionsWindow) {
    if ui.get_diagnostics_loading() {
        return;
    }
    ui.set_diagnostics_loading(true);
    let weak = ui.as_weak();
    let socket = crate::client::socket_path();
    std::thread::spawn(move || {
        let sections = Snapshot::collect(&socket).sections();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.set_diagnostics_loading(false);
            show_diagnostics(&ui, sections);
        });
    });
}

fn show_diagnostics(ui: &OptionsWindow, sections: Vec<diagnostics::Section>) {
    let report = diagnostics::report(&sections);
    // Replacing unchanged rows would drop a text selection.
    if ui.get_diagnostics_report() == report.as_str() {
        return;
    }
    ui.set_diagnostics_report(report.into());
    let sections: Vec<_> = sections
        .into_iter()
        .map(|section| {
            let rows: Vec<_> = section
                .rows
                .into_iter()
                .map(|row| crate::DiagnosticRow {
                    label: row.label.into(),
                    value: row.value.into(),
                    warning: row.warning,
                })
                .collect();
            crate::DiagnosticSection {
                title: section.title.into(),
                rows: slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))),
            }
        })
        .collect();
    ui.set_diagnostics(slint::ModelRc::from(Rc::new(slint::VecModel::from(
        sections,
    ))));
}

fn refresh_options_daemon_status(weak: slint::Weak<OptionsWindow>) {
    let socket = crate::client::socket_path();
    std::thread::spawn(move || {
        let result = crate::client::status(&socket);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if GRANTING_LIVE_UPDATES.load(Ordering::Relaxed) {
                return;
            }
            if let Ok(status) = result {
                apply_live_updates_to_options(&ui, &status);
            } else {
                clear_live_updates_on_options(&ui);
            }
        });
    });
}

fn trigger_reindex(ui: &OptionsWindow, config_changed: bool, folder_tab: bool) {
    if REINDEXING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        if folder_tab {
            ui.set_folders_message(
                "Saved to config.toml. A reindex is already in progress.".into(),
            );
        } else {
            ui.set_general_message("A reindex is already in progress.".into());
        }
        return;
    }
    ui.set_reindexing(true);
    ui.set_error_message("".into());
    if folder_tab {
        ui.set_folders_message("Saved to config.toml. Reloading daemon…".into());
    } else if config_changed {
        ui.set_general_message("Saved to config.toml. Reloading daemon…".into());
    } else {
        ui.set_general_message("Reindexing…".into());
    }
    let weak = ui.as_weak();
    let socket = crate::client::socket_path();
    std::thread::spawn(move || {
        let outcome = if config_changed {
            crate::client::restart_daemon(&socket).map(|()| {
                let _ = wait_for_watcher_status(&socket, Duration::from_secs(5));
            })
        } else {
            crate::client::reindex(&socket)
        };
        let _ = slint::invoke_from_event_loop(move || {
            REINDEXING.store(false, Ordering::Release);
            if let Some(ui) = weak.upgrade() {
                ui.set_reindexing(false);
                match &outcome {
                    Ok(()) => {
                        let msg = if config_changed {
                            "Saved and reloaded daemon."
                        } else {
                            "Reindex complete."
                        };
                        if folder_tab {
                            ui.set_folders_message(msg.into());
                        } else {
                            ui.set_general_message(msg.into());
                        }
                        refresh_options_daemon_status(ui.as_weak());
                    }
                    Err(error) if config_changed && crate::client::daemon_unavailable(error) => {
                        let msg =
                            "Saved to config.toml. Changes will apply next time toged starts.";
                        if folder_tab {
                            ui.set_folders_message(msg.into());
                        } else {
                            ui.set_general_message(msg.into());
                        }
                    }
                    Err(error) => {
                        ui.set_error_message(format!("Reindex failed: {error}").into());
                        if folder_tab {
                            ui.set_folders_message("Saved to config.toml.".into());
                        } else {
                            ui.set_general_message("".into());
                        }
                    }
                }
            }
            if outcome.is_ok() {
                resubmit_searches();
            }
        });
    });
}

/// Run every open window's search again.
fn resubmit_searches() {
    for (ui, mailbox, _) in search_windows() {
        search(&ui, &mailbox, &ui.get_query_text(), true);
    }
}

/// Searching calls back into this module, so it must not happen while the
/// list of windows is borrowed.
fn search_windows() -> Vec<(
    AppWindow,
    Arc<worker::Mailbox>,
    Rc<search_controls::Controls>,
)> {
    APP.with_borrow(|app| {
        app.windows
            .iter()
            .map(|entry| {
                (
                    entry.ui.clone_strong(),
                    entry.mailbox.clone(),
                    entry.controls.clone(),
                )
            })
            .collect()
    })
}

/// Apply a changed home search to the windows that show it.
pub fn home_changed() {
    for (ui, mailbox, _) in search_windows() {
        let text = ui.get_query_text();
        if home::is_empty(&text) {
            search(&ui, &mailbox, &text, true);
        }
    }
}

/// Read the custom filters again if their file changed. Everything that lists
/// them then shows the new ones, and the searches they change run again.
pub fn refresh_filters() {
    let before = crate::filters::current();
    let after = crate::filters::refresh();
    if before == after {
        return;
    }
    let options = APP.with_borrow(|app| {
        app.options
            .as_ref()
            .map(slint::ComponentHandle::clone_strong)
    });
    if let Some(options) = options {
        options_search::show_filters(&options);
    }
    for (ui, mailbox, controls) in search_windows() {
        let text = ui.get_query_text();
        controls.sync(&ui, &text);
        let plan = preference_state().borrow().home.plan(&text);
        if let Plan::Search { text: planned, .. } = plan {
            let expanded = |filters| toge_core::filters::expand(&planned, filters);
            if expanded(&before.filters) != expanded(&after.filters) {
                search(&ui, &mailbox, &text, true);
            }
        }
    }
}

/// Exclude the selected folders, or the folders of selected files, and restart
/// the daemon so that it applies the change.
pub fn exclude_from_index(ui: &AppWindow, paths: Vec<PathBuf>) {
    let weak = ui.as_weak();
    // Reads each path's type, which may be slow on network filesystems.
    std::thread::spawn(move || {
        let folders = settings::exclusion_targets(&paths);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if let Err(error) = folders.and_then(|folders| save_excludes(&ui, &folders)) {
                ui.invoke_show_notice(format!("Could not exclude: {error}").into());
            }
        });
    });
}

fn save_excludes(ui: &AppWindow, folders: &[PathBuf]) -> Result<(), String> {
    if REINDEXING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err("the index is being rebuilt; try again when it finishes".into());
    }
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let config = settings::add_excludes(&settings::config_path(), folders, &home)
        .inspect_err(|_| REINDEXING.store(false, Ordering::Release))?;
    let options = APP.with_borrow(|app| {
        app.options
            .as_ref()
            .map(slint::ComponentHandle::clone_strong)
    });
    if let Some(options) = options {
        apply_config_to_options(&options, &config);
        options.set_reindexing(true);
    }
    let subject = match folders {
        [folder] => folder.display().to_string(),
        _ => format!("{} folders", folders.len()),
    };
    ui.invoke_show_notice(
        format!("Adding {subject} to the excluded folders and reloading the index…").into(),
    );
    let weak = ui.as_weak();
    let socket = crate::client::socket_path();
    std::thread::spawn(move || {
        let outcome = crate::client::restart_daemon(&socket);
        let _ = slint::invoke_from_event_loop(move || {
            REINDEXING.store(false, Ordering::Release);
            APP.with_borrow(|app| {
                if let Some(options) = &app.options {
                    options.set_reindexing(false);
                }
            });
            let message = match outcome {
                Ok(()) => {
                    format!("Added {subject} to the excluded folders (undo in Options → Folders)")
                }
                Err(error) => {
                    format!("Saved, but the index service did not reload: {error}")
                }
            };
            if let Some(ui) = weak.upgrade() {
                ui.invoke_show_notice(message.into());
            }
            resubmit_searches();
        });
    });
    Ok(())
}

/// Build and wire an [`OptionsWindow`] (used both by [`show_options`] and visual tests).
pub fn create_options_window() -> Result<OptionsWindow, slint::PlatformError> {
    let ui = OptionsWindow::new()?;
    let state = shortcut_state();
    show_shortcuts(&ui, &state.borrow());
    show_global_shortcut_state(&ui, &state.borrow(), &crate::global_shortcuts::status());
    refresh_options_state(&ui);
    options_search::connect(&ui, &preference_state());

    let weak = ui.as_weak();
    let pref_state = preference_state();
    ui.on_theme_changed(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        let theme = preferences::Theme::from_index(index);
        ui.set_theme_index(theme.index());
        preferences::apply_theme(&ui, theme);
        apply_theme_to_all(theme);
        let mut state = pref_state.borrow_mut();
        state.theme = theme;
        match state.save(&preferences::path()) {
            Ok(()) => {
                ui.set_error_message("".into());
                ui.set_general_message(format!("Theme set to {}.", theme.label()).into());
            }
            Err(error) => {
                ui.set_general_message("".into());
                ui.set_error_message(
                    format!("Theme applied for this session, but could not be saved: {error}")
                        .into(),
                );
            }
        }
    });

    let weak = ui.as_weak();
    let pref_state = preference_state();
    ui.on_toggle_hide_on_open(move |enabled| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = pref_state.borrow_mut();
        let previous = std::mem::replace(&mut state.hide_on_open, enabled);
        match state.save(&preferences::path()) {
            Ok(()) => {
                ui.set_error_message("".into());
                ui.set_general_message(
                    if enabled {
                        "The search window hides after opening a result."
                    } else {
                        "The search window stays open after opening a result."
                    }
                    .into(),
                );
            }
            Err(error) => {
                state.hide_on_open = previous;
                ui.set_hide_on_open(previous);
                ui.set_general_message("".into());
                ui.set_error_message(format!("Could not save this setting: {error}").into());
            }
        }
    });

    let weak = ui.as_weak();
    let pref_state = preference_state();
    ui.on_toggle_run_history(move |enabled| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = pref_state.borrow_mut();
        let previous = std::mem::replace(&mut state.run_history_enabled, enabled);
        match state.save(&preferences::path()) {
            Ok(()) => {
                if !enabled {
                    crate::client::RUN_RECORDER.forget_begun();
                }
                ui.set_error_message("".into());
                ui.set_general_message(
                    if enabled {
                        "Opened files and folders are counted."
                    } else {
                        "Opened files and folders are no longer counted. Earlier counts are kept until you clear them."
                    }
                    .into(),
                );
            }
            Err(error) => {
                state.run_history_enabled = previous;
                ui.set_run_history_enabled(previous);
                ui.set_general_message("".into());
                ui.set_error_message(format!("Could not save this setting: {error}").into());
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_clear_run_history(move || {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_clearing_run_history(true);
        ui.set_run_history_message("".into());
        let weak = ui.as_weak();
        let socket = crate::client::socket_path();
        std::thread::spawn(move || {
            let outcome = crate::client::RUN_RECORDER.clear(&socket);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.set_clearing_run_history(false);
                let (message, error) = match outcome {
                    Ok(()) => ("Cleared".to_string(), String::new()),
                    Err(error) => (
                        String::new(),
                        format!("Could not clear the run history: {error}"),
                    ),
                };
                ui.set_run_history_message(message.into());
                ui.set_error_message(error.into());
            });
        });
    });

    let weak = ui.as_weak();
    ui.on_refresh_diagnostics(move |automatic| {
        if let Some(ui) = weak.upgrade()
            && (!automatic || ui.window().is_visible())
        {
            refresh_diagnostics(&ui);
        }
    });

    let weak = ui.as_weak();
    ui.on_toggle_autostart(move |enabled| {
        let Some(ui) = weak.upgrade() else { return };
        match settings::set_autostart(&settings::xdg_config_home(), enabled) {
            Ok(()) => {
                ui.set_error_message("".into());
                ui.set_general_message(
                    if enabled {
                        "Enabled start on login (toge-ui --background)."
                    } else {
                        "Disabled start on login."
                    }
                    .into(),
                );
            }
            Err(error) => {
                ui.set_autostart_enabled(!enabled);
                ui.set_error_message(format!("Could not update autostart: {error}").into());
            }
        }
    });

    let weak = ui.as_weak();
    ui.on_toggle_index_size(move |enabled| {
        let Some(ui) = weak.upgrade() else { return };
        match settings::set_index_size(&settings::config_path(), enabled) {
            Ok(config) => {
                apply_config_to_options(&ui, &config);
                trigger_reindex(&ui, true, false);
            }
            Err(error) => {
                ui.set_index_size(!enabled);
                ui.set_error_message(format!("Could not save config.toml: {error}").into());
            }
        }
    });

    ui.on_enable_live_updates(enable_live_updates);

    let weak = ui.as_weak();
    ui.on_reindex_now(move || {
        if let Some(ui) = weak.upgrade() {
            trigger_reindex(&ui, false, false);
        }
    });

    let weak = ui.as_weak();
    ui.on_add_indexed_folder(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        match settings::add_root(&settings::config_path(), &folder) {
            Ok(config) => {
                ui.set_new_indexed_folder("".into());
                apply_config_to_options(&ui, &config);
                trigger_reindex(&ui, true, true);
            }
            Err(error) => ui.set_error_message(error.into()),
        }
    });

    let weak = ui.as_weak();
    ui.on_remove_indexed_folder(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        match settings::remove_root(&settings::config_path(), &folder) {
            Ok(config) => {
                apply_config_to_options(&ui, &config);
                trigger_reindex(&ui, true, true);
            }
            Err(error) => ui.set_error_message(error.into()),
        }
    });

    let weak = ui.as_weak();
    ui.on_add_excluded_folder(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        match settings::add_exclude_folder(&settings::config_path(), &folder) {
            Ok(config) => {
                ui.set_new_excluded_folder("".into());
                apply_config_to_options(&ui, &config);
                trigger_reindex(&ui, true, true);
            }
            Err(error) => ui.set_error_message(error.into()),
        }
    });

    let weak = ui.as_weak();
    ui.on_remove_excluded_folder(move |folder| {
        let Some(ui) = weak.upgrade() else { return };
        match settings::remove_exclude_folder(&settings::config_path(), &folder) {
            Ok(config) => {
                apply_config_to_options(&ui, &config);
                trigger_reindex(&ui, true, true);
            }
            Err(error) => ui.set_error_message(error.into()),
        }
    });

    let weak = ui.as_weak();
    let clear_state = state.clone();
    ui.on_save_shortcut(move |id, binding| {
        if let Some(ui) = weak.upgrade() {
            update_shortcut(&ui, &clear_state, &id, &binding);
        }
    });
    let weak = ui.as_weak();
    let reset_state = state.clone();
    ui.on_reset_shortcuts(move || {
        if let Some(ui) = weak.upgrade() {
            let mut updated = reset_state.borrow().clone();
            updated.reset_defaults();
            apply_shortcuts(&ui, &reset_state, updated, false);
        }
    });
    ui.on_configure_global_shortcuts(crate::global_shortcuts::configure);
    let weak = ui.as_weak();
    ui.on_record_shortcut(move |id, text, control, alt, shift, meta| {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        let Some(chord) = shortcuts::Chord::from_event(&text, control, alt, shift, meta) else {
            return false;
        };
        update_shortcut(&ui, &state, &id, &chord.display())
    });
    ui.window().on_close_requested(|| {
        slint::Timer::single_shot(std::time::Duration::ZERO, || {
            if count() == 0 && !crate::tray::resident() {
                let _ = slint::quit_event_loop();
            }
        });
        slint::CloseRequestResponse::HideWindow
    });
    Ok(ui)
}

pub fn show_options() {
    options_window();
}

/// Open the custom filters in Options, with a new one for `query` if given.
fn show_filters(query: Option<&str>) {
    if let Some(ui) = options_window() {
        ui.invoke_show_filters();
        if let Some(query) = query {
            ui.invoke_new_filter(query.into());
        }
    }
}

fn options_window() -> Option<OptionsWindow> {
    let options = match APP.with_borrow(|app| {
        app.options
            .as_ref()
            .map(slint::ComponentHandle::clone_strong)
    }) {
        Some(ui) => {
            refresh_options_state(&ui);
            ui
        }
        None => match create_options_window() {
            Ok(ui) => {
                APP.with_borrow_mut(|app| app.options = Some(ui.clone_strong()));
                ui
            }
            Err(error) => {
                eprintln!("Could not open Options: {error}");
                return None;
            }
        },
    };
    options.window().set_minimized(false);
    if let Err(error) = options.show() {
        eprintln!("Could not show Options: {error}");
        return None;
    }
    options.invoke_focus_recorder();
    Some(options)
}

/// Show the latest desktop portal status and granted triggers in Options.
pub fn set_global_shortcut_status(status: &str) {
    let state = shortcut_state();
    APP.with_borrow(|app| {
        if let Some(options) = &app.options {
            show_global_shortcut_state(options, &state.borrow(), status);
        }
    });
}

fn shortcut_model(rows: Vec<crate::ShortcutEntry>) -> slint::ModelRc<crate::ShortcutEntry> {
    slint::ModelRc::from(Rc::new(slint::VecModel::from(rows)))
}

fn show_shortcuts(ui: &OptionsWindow, shortcuts: &shortcuts::Shortcuts) {
    ui.set_shortcuts(shortcut_model(shortcuts.app_rows()));
    ui.set_global_shortcuts(shortcut_model(
        shortcuts.global_rows(&crate::global_shortcuts::granted_triggers()),
    ));
}

fn show_global_shortcut_state(ui: &OptionsWindow, shortcuts: &shortcuts::Shortcuts, status: &str) {
    ui.set_global_status(status.into());
    ui.set_portal_available(crate::global_shortcuts::portal_available());
    ui.set_can_configure_global(crate::global_shortcuts::can_configure());
    ui.set_global_shortcuts(shortcut_model(
        shortcuts.global_rows(&crate::global_shortcuts::granted_triggers()),
    ));
}

fn enable_live_updates() {
    if GRANTING_LIVE_UPDATES
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let upgrading_from_inotify = APP.with_borrow(|app| {
        app.options
            .as_ref()
            .is_some_and(OptionsWindow::get_live_updates_can_upgrade)
    });
    APP.with_borrow(|app| {
        for entry in &app.windows {
            entry.ui.set_watcher_granting(true);
            entry.ui.set_watcher_error("".into());
        }
        if let Some(options) = &app.options {
            options.set_live_updates_granting(true);
            options.set_error_message("".into());
            options.set_general_message("".into());
        }
    });
    let socket = crate::client::socket_path();
    std::thread::spawn(move || {
        let outcome = (|| -> std::io::Result<Option<toge_core::ipc::StatusResponse>> {
            let binary = crate::client::sibling_daemon_binary()?;
            crate::access::grant_live_updates(&binary)?;
            crate::client::restart_daemon(&socket)?;
            Ok(wait_for_watcher_status(&socket, Duration::from_secs(5)))
        })();
        let _ = slint::invoke_from_event_loop(move || {
            GRANTING_LIVE_UPDATES.store(false, Ordering::Release);
            let restarted = outcome.is_ok();
            APP.with_borrow(|app| match outcome {
                Ok(status) => {
                    let (index_status, degraded, banner_copy, error, general_note) = match status {
                        Some(ref s) if worker::watcher_degraded(s) => (
                            Some(crate::format::index_status(s)),
                            true,
                            Some(crate::format::watcher_banner_copy(s)),
                            "Live updates could not start. Kernel policy or container restrictions may block fanotify.",
                            "",
                        ),
                        Some(ref s)
                            if upgrading_from_inotify
                                && s.watcher_backend == toge_core::ipc::WatcherBackend::Inotify =>
                        {
                            (
                                Some(crate::format::index_status(s)),
                                false,
                                None,
                                "Capabilities were granted, but fanotify did not activate (kernel policy or container restrictions may block fanotify). Continuing with inotify.",
                                "",
                            )
                        }
                        Some(ref s)
                            if s.watcher_backend == toge_core::ipc::WatcherBackend::Fanotify =>
                        {
                            (
                                Some(crate::format::index_status(s)),
                                false,
                                None,
                                "",
                                "Switched to fanotify live updates.",
                            )
                        }
                        Some(ref s) => (Some(crate::format::index_status(s)), false, None, "", ""),
                        None => (None, false, None, "", ""),
                    };
                    for entry in &app.windows {
                        entry.ui.set_watcher_granting(false);
                        entry.ui.set_watcher_degraded(degraded);
                        entry.ui.set_watcher_error(error.into());
                        if let Some((ref text, ref label)) = banner_copy {
                            entry.ui.set_watcher_banner_text(text.clone().into());
                            entry.ui.set_watcher_action_label(label.clone().into());
                        }
                        if let Some(ref text) = index_status {
                            entry.ui.set_index_status(text.clone().into());
                            entry
                                .ui
                                .set_index_health(crate::format::index_health(status.as_ref()));
                        }
                    }
                    if let Some(options) = &app.options {
                        options.set_live_updates_granting(false);
                        options.set_error_message(error.into());
                        if !general_note.is_empty() {
                            options.set_general_message(general_note.into());
                        }
                        if let Some(ref s) = status {
                            apply_live_updates_to_options(options, s);
                        } else {
                            options.set_live_updates_active(false);
                            options.set_live_updates_degraded(degraded);
                            options.set_live_updates_can_upgrade(false);
                            options.set_live_updates_headroom_note("".into());
                            options.set_live_updates_status(
                                "Waiting for daemon status confirmation…".into(),
                            );
                        }
                    }
                }
                Err(error) => {
                    let message = error.to_string();
                    for entry in &app.windows {
                        entry.ui.set_watcher_granting(false);
                        entry.ui.set_watcher_error(message.clone().into());
                    }
                    if let Some(options) = &app.options {
                        options.set_live_updates_granting(false);
                        options.set_error_message(message.into());
                    }
                }
            });
            if restarted {
                resubmit_searches();
            }
        });
    });
}

/// Briefly wait for the restarted daemon to finish startup and watcher setup
/// so we can reflect its live watcher status right away.
fn wait_for_watcher_status(
    socket: &std::path::Path,
    timeout: Duration,
) -> Option<toge_core::ipc::StatusResponse> {
    use toge_core::ipc::DaemonStatus;
    let deadline = Instant::now() + timeout;
    let mut last = None;
    loop {
        if let Ok(status) = crate::client::status(socket) {
            let settling = matches!(
                status.status,
                DaemonStatus::Starting
                    | DaemonStatus::LoadingConfig
                    | DaemonStatus::LoadingIndex
                    | DaemonStatus::Indexing
                    | DaemonStatus::StartingWatcher
            );
            last = Some(status);
            if !settling {
                return last;
            }
        }
        if Instant::now() >= deadline {
            return last;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn update_shortcut(
    ui: &OptionsWindow,
    state: &Rc<RefCell<shortcuts::Shortcuts>>,
    id: &str,
    binding: &str,
) -> bool {
    let mut updated = state.borrow().clone();
    if let Err(message) = updated.set(id, binding) {
        ui.set_error_message(message.into());
        return false;
    }
    let is_global = shortcuts::DEFINITIONS
        .iter()
        .any(|definition| definition.id == id && definition.global);
    apply_shortcuts(ui, state, updated, is_global)
}

/// Save changed shortcuts, then apply them to the desktop and every open window.
fn apply_shortcuts(
    ui: &OptionsWindow,
    state: &Rc<RefCell<shortcuts::Shortcuts>>,
    updated: shortcuts::Shortcuts,
    force_global_refresh: bool,
) -> bool {
    if updated.save(&shortcuts::path()).is_err() {
        ui.set_error_message("Could not save shortcuts".into());
        return false;
    }
    if force_global_refresh || state.borrow().global_entries() != updated.global_entries() {
        crate::global_shortcuts::refresh(&updated);
    }
    let hints = updated.context_menu_hints();
    let status_hints = updated.status_hints();
    APP.with_borrow(|app| {
        for entry in &app.windows {
            entry.ui.set_context_menu_hints(hints.clone());
            entry.ui.set_status_hints(status_hints.clone());
        }
    });
    ui.set_error_message("".into());
    show_shortcuts(ui, &updated);
    *state.borrow_mut() = updated;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filters::testing::Store;
    use slint::Model;

    #[test]
    fn the_advanced_search_searches_in_the_window_it_was_opened_from() {
        crate::preview::headless_window(900, 580);
        let _store = Store::new(&[]);
        let window = |id| {
            let ui = AppWindow::new().unwrap();
            ui.set_rows(slint::ModelRc::new(crate::model::Results::default()));
            ui.set_query_text("before".into());
            ui.on_open_advanced_search(move || show_advanced_search(id));
            let weak = ui.as_weak();
            ui.on_bookmark_apply(move |query| weak.unwrap().set_query_text(query));
            Entry {
                id,
                mailbox: Arc::default(),
                controls: search_controls::connect(&ui),
                ui,
            }
        };
        APP.with_borrow_mut(|app| {
            app.preferences = Some(Rc::default());
            app.windows = vec![window(2), window(1)];
        });
        let texts = || -> Vec<_> {
            search_windows()
                .iter()
                .map(|(ui, ..)| ui.get_query_text().to_string())
                .collect()
        };
        search_windows()[1].0.invoke_open_advanced_search();
        let ui = advanced_search_window().unwrap();
        let mut form = advanced_search::blank();
        form.all_words = "after".into();
        ui.set_form(form.clone());
        ui.invoke_cancel();
        assert!(!ui.window().is_visible());
        assert_eq!(texts(), ["before", "before"]);

        // It comes back as it was left.
        search_windows()[1].0.invoke_open_advanced_search();
        assert!(ui.window().is_visible());
        assert_eq!(ui.get_form(), form);
        // Tests have one window for everything, so that the dialog closes shows
        // in the visual test only.
        ui.invoke_search();
        assert_eq!(texts(), ["before", "after"]);

        // Handing the visible dialog from one window to another keeps it open
        // when the first window closes, and Search populates the new owner.
        search_windows()[1].0.invoke_open_advanced_search();
        search_windows()[0].0.invoke_open_advanced_search();
        close(1);
        assert!(ui.window().is_visible());
        let mut second_form = advanced_search::blank();
        second_form.all_words = "second".into();
        ui.set_form(second_form);
        ui.invoke_search();
        assert_eq!(texts(), ["second"]);

        // Closing the current owner hides the dialog.
        search_windows()[0].0.invoke_open_advanced_search();
        close(2);
        assert!(!ui.window().is_visible());
        APP.with_borrow_mut(|app| *app = App::default());
    }

    #[test]
    fn a_changed_filters_file_reaches_every_list_and_search_that_uses_it() {
        crate::preview::headless_window(900, 580);
        let (rust, other) = (("Rust", "rust", "ext:rs"), ("Other", "other", "ext:md"));
        let store = Store::new(&[rust, other]);
        let state = preferences::UiState {
            home: home::HomeSearch {
                mode: home::HomeMode::CustomQuery,
                query: "other:".into(),
                ..home::HomeSearch::default()
            },
            ..preferences::UiState::default()
        };
        // Windows without workers, so their searches stay where they are.
        let window = |id, text: &str| {
            let ui = AppWindow::new().unwrap();
            ui.set_rows(slint::ModelRc::new(crate::model::Results::default()));
            let entry = Entry {
                id,
                mailbox: Arc::default(),
                controls: search_controls::connect(&ui),
                ui,
            };
            entry.ui.set_query_text(text.into());
            entry.controls.sync(&entry.ui, text);
            entry
        };
        let options = OptionsWindow::new().unwrap();
        options_search::show_filters(&options);
        APP.with_borrow_mut(|app| {
            app.preferences = Some(Rc::new(RefCell::new(state)));
            app.windows = vec![window(1, "rust:parser"), window(2, "report"), window(3, "")];
            app.options = Some(options.clone_strong());
        });
        let searches = || -> Vec<_> {
            search_windows()
                .iter()
                .map(|(_, mailbox, _)| mailbox.generation())
                .collect()
        };
        refresh_filters();
        assert_eq!(searches(), [0, 0, 0]);

        // Only a new order: the lists follow, and no search changes.
        store.write(&[other, rust]);
        let windows = search_windows();
        windows[1].0.invoke_filters_requested();
        for (ui, ..) in &windows {
            assert_eq!(ui.get_custom_filters().row_data(0).unwrap().name, "Other");
        }
        assert_eq!(
            options.get_custom_filters().row_data(0).unwrap().name,
            "Other"
        );
        assert_eq!(
            options.get_home_filter_names().row_data(1).unwrap(),
            "Other"
        );
        assert_eq!(searches(), [0, 0, 0]);

        // Opening the list in one window runs the search of another one again.
        store.write(&[other, ("Rust", "rust", "ext:rs;toml")]);
        windows[1].0.invoke_filters_requested();
        assert_eq!(searches(), [1, 0, 0]);
        // An export that was started before must not take the new results.
        assert!(!windows[0].1.current(0));

        // So does typing. The home search uses a filter too.
        store.write(&[("Other", "other", "ext:txt")]);
        search(&windows[1].0, &windows[1].1, "report", true);
        assert_eq!(searches(), [2, 1, 1]);
        assert_eq!(windows[0].0.get_filter_pills().row_count(), 0);

        // Another home search leaves the text empty, but is another search.
        preference_state().borrow_mut().home.mode = home::HomeMode::ShowAll;
        home_changed();
        assert_eq!(windows[2].0.get_query_text(), "");
        assert_eq!(searches(), [2, 1, 2]);
        APP.with_borrow_mut(|app| *app = App::default());
    }
}
