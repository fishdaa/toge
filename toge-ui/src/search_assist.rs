//! Wires recent searches, bookmarks, filter suggestions and match highlights
//! to a search window.
use crate::{AppWindow, bookmarks, completion, history};
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// A query left alone this long is remembered without pressing Enter.
const SETTLE: Duration = Duration::from_millis(1500);

pub struct Assist {
    walk: RefCell<history::Cursor>,
    settle: slint::Timer,
    /// Entry added by a pause in the current typing run; typing on replaces it.
    paused: RefCell<Option<String>>,
    /// Search text before the current edit.
    text: RefCell<String>,
    suggestions: RefCell<Vec<completion::Completion>>,
    /// The text is being replaced by this module rather than typed.
    replacing: Cell<bool>,
    controls: Rc<crate::search_controls::Controls>,
}

fn record(query: &str, replaces: Option<&str>) -> bool {
    if crate::filters::parse(query).is_err() {
        return false;
    }
    history::record(&history::path(), query, replaces).unwrap_or_else(|error| {
        eprintln!("Could not save search history: {error}");
        false
    })
}

fn show_bookmarks(ui: &AppWindow, result: Result<Vec<bookmarks::Bookmark>, String>) -> bool {
    match result {
        Ok(bookmarks) => {
            let rows: Vec<_> = bookmarks
                .into_iter()
                .map(|bookmark| crate::BookmarkEntry {
                    name: bookmark.name.into(),
                    query: bookmark.query.into(),
                })
                .collect();
            ui.set_bookmarks(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
            ui.set_bookmark_error("".into());
            true
        }
        Err(error) => {
            ui.set_bookmark_error(error.into());
            false
        }
    }
}

impl Assist {
    /// Follow a query that was typed (`immediate` false) or submitted.
    pub fn query_changed(self: &Rc<Self>, ui: &AppWindow, text: &str, immediate: bool) {
        let previous = self.text.replace(text.to_string());
        if self.replacing.get() {
            self.settle.stop();
            self.suggest(ui, Vec::new());
            return;
        }
        self.walk.borrow_mut().reset();
        if immediate {
            self.settle.stop();
            self.paused.take();
            self.suggest(ui, Vec::new());
            record(text, None);
            return;
        }
        let cursor = completion::edit_position(&previous, text);
        self.suggest(
            ui,
            completion::suggest(text, cursor, &crate::filters::current().filters),
        );
        if text.trim().is_empty() {
            self.settle.stop();
            self.paused.take();
            return;
        }
        let assist = Rc::downgrade(self);
        self.settle
            .start(slint::TimerMode::SingleShot, SETTLE, move || {
                if let Some(assist) = assist.upgrade() {
                    assist.settled();
                }
            });
    }

    fn settled(&self) {
        let text = self.text.borrow().trim().to_string();
        let paused = self.paused.take();
        let unfinished = paused.as_deref().filter(|entry| text.starts_with(entry));
        if record(&text, unfinished.filter(|entry| *entry != text)) || unfinished == Some(&text) {
            self.paused.replace(Some(text));
        }
    }

    fn suggest(&self, ui: &AppWindow, suggestions: Vec<completion::Completion>) {
        if *self.suggestions.borrow() == suggestions && ui.get_completion_index() < 0 {
            return;
        }
        let rows: Vec<_> = suggestions
            .iter()
            .map(|completion| crate::CompletionEntry {
                label: completion.label.as_str().into(),
                description: completion.description.as_str().into(),
            })
            .collect();
        ui.set_completion_index(-1);
        ui.set_completions(slint::ModelRc::from(Rc::new(slint::VecModel::from(rows))));
        self.suggestions.replace(suggestions);
    }

    /// Put a query in the search field and run it.
    fn replace(&self, ui: &AppWindow, text: &str) {
        self.replacing.set(true);
        self.controls.forget();
        ui.set_query_text(text.into());
        ui.invoke_query_edited(text.into());
        self.replacing.set(false);
        ui.invoke_place_search_cursor(i32::try_from(text.len()).unwrap_or(i32::MAX));
    }

    fn accept(&self, ui: &AppWindow, index: i32) {
        let Some(completion) = usize::try_from(index)
            .ok()
            .and_then(|index| self.suggestions.borrow().get(index).cloned())
        else {
            return;
        };
        ui.set_query_text(completion.text.as_str().into());
        // Counts as typing, so choosing a filter name goes on to its values.
        ui.invoke_query_edited(completion.text.as_str().into());
        if !completion.expects_value {
            self.suggest(ui, Vec::new());
        }
        ui.invoke_place_search_cursor(i32::try_from(completion.cursor).unwrap_or(i32::MAX));
    }
}

pub fn connect(ui: &AppWindow, controls: Rc<crate::search_controls::Controls>) -> Rc<Assist> {
    let assist = Rc::new(Assist {
        walk: RefCell::default(),
        settle: slint::Timer::default(),
        paused: RefCell::default(),
        text: RefCell::default(),
        suggestions: RefCell::default(),
        replacing: Cell::new(false),
        controls,
    });
    crate::highlight::connect(ui);

    let (weak, state) = (ui.as_weak(), assist.clone());
    ui.on_history_step(move |older| {
        let Some(ui) = weak.upgrade() else { return };
        let entry = if older {
            state.walk.borrow_mut().older(&ui.get_query_text(), || {
                history::load(&history::path()).unwrap_or_else(|error| {
                    eprintln!("Could not read search history: {error}");
                    Vec::new()
                })
            })
        } else {
            state.walk.borrow_mut().newer()
        };
        if let Some(entry) = entry {
            state.paused.take();
            state.replace(&ui, &entry);
        }
    });

    let (weak, state) = (ui.as_weak(), assist.clone());
    ui.on_completion_accepted(move |index| {
        if let Some(ui) = weak.upgrade() {
            state.accept(&ui, index);
        }
    });
    let (weak, state) = (ui.as_weak(), assist.clone());
    ui.on_completions_dismissed(move || {
        if let Some(ui) = weak.upgrade() {
            state.suggest(&ui, Vec::new());
        }
    });

    let weak = ui.as_weak();
    ui.on_bookmarks_requested(move || {
        if let Some(ui) = weak.upgrade() {
            show_bookmarks(&ui, bookmarks::load(&bookmarks::path()));
        }
    });
    let weak = ui.as_weak();
    ui.on_bookmark_save(move |name| {
        weak.upgrade().is_some_and(|ui| {
            show_bookmarks(
                &ui,
                bookmarks::add(&bookmarks::path(), &name, &ui.get_query_text()),
            )
        })
    });
    let weak = ui.as_weak();
    ui.on_bookmark_delete(move |name| {
        if let Some(ui) = weak.upgrade() {
            show_bookmarks(&ui, bookmarks::remove(&bookmarks::path(), &name));
        }
    });
    let (weak, state) = (ui.as_weak(), assist.clone());
    ui.on_bookmark_apply(move |query| {
        if let Some(ui) = weak.upgrade() {
            state.controls.forget();
            ui.set_query_text(query.clone());
            ui.invoke_submit(query.clone());
            ui.invoke_focus_search();
            ui.invoke_place_search_cursor(i32::try_from(query.len()).unwrap_or(i32::MAX));
        }
    });
    assist
}
