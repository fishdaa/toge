//! The parts of Options about searches: custom filters and the home search.
use crate::home::{HomeMode, HomeSearch, HomeSort};
use crate::{OptionsWindow, filters, preferences, search_controls, windows};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use toge_core::filters::{CustomFilter, SaveError, check, macro_uses, remove_filter, save_filter};

type Preferences = Rc<RefCell<preferences::UiState>>;

/// Show the settings as saved. An unfinished filter in the editor stays.
pub fn show(ui: &OptionsWindow, home: &HomeSearch) {
    windows::refresh_filters();
    show_filters(ui);
    ui.set_home_mode(home.mode.index());
    ui.set_home_query(home.query.as_str().into());
    ui.set_home_sort(home.sort.index());
    ui.set_home_query_error(home_query_error(&home.query).into());
}

/// List the custom filters as last read.
pub fn show_filters(ui: &OptionsWindow) {
    let file = filters::current();
    ui.set_filter_file_problem(file.problem().unwrap_or_default().into());
    let entries = search_controls::custom_entries(&file.filters, |_| false);
    ui.set_custom_filters(ModelRc::from(Rc::new(VecModel::from(entries))));
    let mut names: Vec<SharedString> = vec!["Use a filter…".into()];
    names.extend(
        file.filters
            .iter()
            .map(|filter| filter.name.as_str().into()),
    );
    ui.set_home_filter_names(ModelRc::from(Rc::new(VecModel::from(names))));
}

fn home_query_error(query: &str) -> String {
    filters::parse(query)
        .err()
        .map(|error| error.0)
        .unwrap_or_default()
}

fn draft(ui: &OptionsWindow) -> CustomFilter {
    CustomFilter {
        name: ui.get_filter_name().into(),
        macro_name: Some(ui.get_filter_macro().into()),
        query: ui.get_filter_query().into(),
    }
}

/// The name of the filter being edited; `None` for a new one.
fn replaces(ui: &OptionsWindow) -> Option<String> {
    Some(ui.get_filter_replaces().to_string()).filter(|name| !name.is_empty())
}

fn show_problems(ui: &OptionsWindow, problems: toge_core::filters::Problems) {
    ui.set_filter_name_error(problems.name.unwrap_or_default().into());
    ui.set_filter_macro_error(problems.macro_name.unwrap_or_default().into());
    ui.set_filter_query_error(problems.query.unwrap_or_default().into());
}

/// Point out what is wrong while typing, but not what is still to be filled in.
fn check_draft(ui: &OptionsWindow) {
    let draft = draft(ui);
    let mut problems = check(&filters::current().filters, replaces(ui).as_deref(), &draft);
    if draft.name.trim().is_empty() {
        problems.name = None;
    }
    if draft.query.trim().is_empty() {
        problems.query = None;
    }
    show_problems(ui, problems);
}

/// Why the filter `name` must keep its macro: the home search would look for the
/// macro's own text without it.
fn used_by_home(name: &str, home: &HomeSearch, custom: &[CustomFilter]) -> Result<(), SaveError> {
    let used = macro_uses(&home.query, custom)
        .into_iter()
        .map(|used| &custom[used.filter])
        .find(|filter| filter.name == name);
    match used.and_then(|filter| filter.macro_name.as_deref()) {
        Some(name) => Err(SaveError::Refused(format!(
            "The home search uses {name}:. Change it in General first."
        ))),
        None => Ok(()),
    }
}

fn save_draft(ui: &OptionsWindow, home: &HomeSearch) {
    windows::refresh_filters();
    let draft = toge_core::filters::tidy(&draft(ui));
    let replaces = replaces(ui);
    let old = replaces
        .as_deref()
        .and_then(|name| toge_core::filters::find(&filters::current().filters, name).cloned());
    let outcome = match &old {
        Some(old) if old.macro_name != draft.macro_name => {
            used_by_home(&old.name, home, &filters::current().filters)
        }
        _ => Ok(()),
    }
    .and_then(|()| save_filter(&filters::path(), replaces.as_deref(), &draft));
    match outcome {
        Ok(_) => {
            show_problems(ui, toge_core::filters::Problems::default());
            ui.set_error_message("".into());
            ui.set_filters_message(format!("Saved “{}”.", draft.name).into());
            ui.set_editing_filter(false);
            windows::refresh_filters();
            show_filters(ui);
        }
        Err(SaveError::Invalid(problems)) => show_problems(ui, problems),
        Err(SaveError::Refused(message)) => {
            ui.set_error_message(message.into());
            // The draft is worth more than the filter it was made from.
            if replaces.is_some() && old.is_none() && filters::current().problems.is_empty() {
                ui.set_filter_replaces("".into());
            }
        }
    }
}

fn delete(ui: &OptionsWindow, name: &str, home: &HomeSearch) {
    windows::refresh_filters();
    let outcome = used_by_home(name, home, &filters::current().filters)
        .and_then(|()| remove_filter(&filters::path(), name));
    match outcome {
        Ok(_) => {
            ui.set_error_message("".into());
            ui.set_filters_message(format!("Deleted “{name}”.").into());
            windows::refresh_filters();
            show_filters(ui);
        }
        Err(error) => ui.set_error_message(error.to_string().into()),
    }
}

/// Save a changed home search and use it in windows with an empty search.
fn save_home(ui: &OptionsWindow, state: &Preferences, change: impl FnOnce(&mut HomeSearch)) {
    let mut updated = state.borrow().clone();
    change(&mut updated.home);
    if let Err(error) = updated.save(&preferences::path()) {
        ui.set_general_message("".into());
        ui.set_error_message(format!("Could not save this setting: {error}").into());
        // Undo the choice in the window, but keep a search that was typed.
        let saved = state.borrow().home.clone();
        ui.set_home_mode(saved.mode.index());
        ui.set_home_sort(saved.sort.index());
        return;
    }
    let message = match updated.home.mode {
        HomeMode::ShowAll => "An empty search lists everything.",
        HomeMode::HideResults => "An empty search lists nothing.",
        HomeMode::CustomQuery if updated.home.query.is_empty() => {
            "Enter a home search; until then an empty search lists everything."
        }
        HomeMode::CustomQuery => "An empty search runs your home search.",
    };
    *state.borrow_mut() = updated;
    ui.set_error_message("".into());
    ui.set_general_message(message.into());
    windows::home_changed();
}

fn save_home_query(ui: &OptionsWindow, state: &Preferences, query: &str) {
    windows::refresh_filters();
    let query = query.trim();
    let error = home_query_error(query);
    ui.set_home_query_error(error.as_str().into());
    if error.is_empty() {
        ui.set_home_query(query.into());
        save_home(ui, state, |home| home.query = query.into());
    }
}

/// The filter at `index` of the picker for the home search. It goes by the name
/// shown there, because the file may have changed since the picker was filled.
fn picked_filter(ui: &OptionsWindow, index: i32) -> Result<CustomFilter, String> {
    let name = usize::try_from(index)
        .ok()
        // Below the line that says what the picker does.
        .and_then(|index| ui.get_home_filter_names().row_data(index + 1))
        .ok_or("This filter no longer exists.")?;
    windows::refresh_filters();
    let file = filters::current();
    let filter = file.filters.iter().find(|filter| name == filter.name);
    if filter.is_none() {
        show_filters(ui);
    }
    filter
        .cloned()
        .ok_or_else(|| format!("“{name}” no longer exists."))
}

pub fn connect(ui: &OptionsWindow, state: &Preferences) {
    let weak = ui.as_weak();
    ui.on_filter_draft_changed(move || {
        if let Some(ui) = weak.upgrade() {
            check_draft(&ui);
        }
    });
    let (weak, preferences) = (ui.as_weak(), state.clone());
    ui.on_save_filter(move || {
        if let Some(ui) = weak.upgrade() {
            let home = preferences.borrow().home.clone();
            save_draft(&ui, &home);
        }
    });
    let (weak, preferences) = (ui.as_weak(), state.clone());
    ui.on_delete_filter(move |name| {
        if let Some(ui) = weak.upgrade() {
            let home = preferences.borrow().home.clone();
            delete(&ui, &name, &home);
        }
    });
    let (weak, preferences) = (ui.as_weak(), state.clone());
    ui.on_home_mode_changed(move |index| {
        if let Some(ui) = weak.upgrade() {
            save_home(&ui, &preferences, |home| {
                home.mode = HomeMode::from_index(index);
            });
        }
    });
    let (weak, preferences) = (ui.as_weak(), state.clone());
    ui.on_home_sort_changed(move |index| {
        if let Some(ui) = weak.upgrade() {
            save_home(&ui, &preferences, |home| {
                home.sort = HomeSort::from_index(index);
            });
        }
    });
    let (weak, preferences) = (ui.as_weak(), state.clone());
    ui.on_home_query_applied(move |query| {
        if let Some(ui) = weak.upgrade() {
            save_home_query(&ui, &preferences, &query);
        }
    });
    let (weak, preferences) = (ui.as_weak(), state.clone());
    ui.on_home_filter_picked(move |index| {
        let Some(ui) = weak.upgrade() else { return };
        match picked_filter(&ui, index) {
            Ok(filter) => {
                // With a macro, later changes to the filter apply here too.
                let query = match filter.macro_name {
                    Some(name) => format!("{name}:"),
                    None => filter.query,
                };
                save_home_query(&ui, &preferences, &query);
            }
            Err(message) => ui.set_error_message(message.into()),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filters::testing::Store;

    #[test]
    fn the_home_search_keeps_the_filters_it_uses() {
        let filter = |name: &str, macro_name: Option<&str>| CustomFilter {
            name: name.into(),
            macro_name: macro_name.map(Into::into),
            query: "ext:rs".into(),
        };
        let custom = [filter("Code", Some("rust")), filter("Other", None)];
        // Also while another mode is chosen: it can be chosen again.
        let home = HomeSearch {
            query: "RUST:parser".into(),
            ..HomeSearch::default()
        };
        let error = used_by_home("Code", &home, &custom).unwrap_err();
        assert!(error.to_string().contains("rust:"));
        assert!(used_by_home("Other", &home, &custom).is_ok());
        assert!(used_by_home("Code", &HomeSearch::default(), &custom).is_ok());
    }

    /// Options with a filters file of its own, showing it.
    fn options(filters: &[(&str, &str, &str)]) -> (OptionsWindow, Store) {
        crate::preview::headless_window(760, 580);
        let store = Store::new(filters);
        let ui = OptionsWindow::new().unwrap();
        show_filters(&ui);
        (ui, store)
    }

    #[test]
    fn the_home_picker_chooses_the_filter_it_shows() {
        let (a, b) = (("A", "", "alpha"), ("B", "b", "beta"));
        let (ui, store) = options(&[a, b]);
        // Another program changes the order, and a search window reads the file.
        store.write(&[b, a]);
        windows::refresh_filters();
        assert_eq!(filters::current().filters[0].name, "B");
        assert_eq!(picked_filter(&ui, 0).unwrap().name, "A");
        assert_eq!(picked_filter(&ui, 1).unwrap().name, "B");
        // Also if nothing noticed the change yet.
        show_filters(&ui);
        store.write(&[a, ("B", "b", "newer")]);
        assert_eq!(picked_filter(&ui, 0).unwrap().query, "newer");

        // A filter that is gone is not replaced by its neighbour.
        store.write(&[a]);
        let error = picked_filter(&ui, 0).unwrap_err();
        assert!(error.contains("“B” no longer exists"), "{error}");
        assert_eq!(ui.get_home_filter_names().row_count(), 2);
        assert!(picked_filter(&ui, 1).is_err());
        assert!(picked_filter(&ui, -1).is_err());
    }

    #[test]
    fn a_draft_of_a_deleted_filter_is_only_added_on_purpose() {
        let (ui, store) = options(&[("A", "", "alpha"), ("B", "", "beta")]);
        ui.set_editing_filter(true);
        ui.set_filter_replaces("A".into());
        ui.set_filter_name("A".into());
        ui.set_filter_query("changed".into());
        store.write(&[("B", "", "beta")]);
        let names = || -> Vec<_> {
            let file = toge_core::filters::FilterFile::load(&filters::path());
            file.filters.into_iter().map(|filter| filter.name).collect()
        };
        save_draft(&ui, &HomeSearch::default());
        assert_eq!(names(), ["B"]);
        assert!(ui.get_error_message().contains("“A” no longer exists"));
        // The draft is still there and says that it is a new filter now.
        assert!(ui.get_editing_filter());
        assert_eq!(ui.get_filter_query(), "changed");
        assert_eq!(ui.get_filter_replaces(), "");
        save_draft(&ui, &HomeSearch::default());
        assert_eq!(names(), ["B", "A"]);
        assert!(!ui.get_editing_filter());
    }

    #[test]
    fn saving_a_search_as_a_filter_does_not_discard_a_draft() {
        let (ui, _store) = options(&[]);
        ui.invoke_new_filter("ext:rs".into());
        assert_eq!(ui.get_filter_query(), "ext:rs");
        ui.invoke_new_filter("ext:md".into());
        assert_eq!(ui.get_filter_query(), "ext:rs");
        assert!(ui.get_error_message().contains("Save or cancel"));
    }
}
