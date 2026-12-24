use slint::{Model, ModelNotify, ModelRc, ModelTracker, StandardListViewItem, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};
use toge_core::ipc::session::{SessionRow, SessionState};

/// Rows are fetched from the daemon in pages of this size.
pub const PAGE: usize = 256;
/// Loaded pages kept around, so memory stays bounded however far the user scrolls.
const PAGE_LIMIT: usize = 16;
/// A page requested this long ago without arriving may be requested again.
const REQUEST_RETRY: Duration = Duration::from_secs(2);

/// How a located row should be selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    /// Select and scroll to the row (new query, rename).
    Scroll,
    /// Update the selection index without moving the viewport (live refresh).
    Keep,
    /// Re-attach the inline rename editor.
    Rename,
}

/// Requests from the UI thread to the thread that owns the daemon session.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Fetch(usize),
    /// Resolve a selection without retaining its pages in the display cache.
    Action {
        generation: u64,
        offset: usize,
        len: usize,
        action: String,
    },
    /// Write every result to a file.
    Export {
        destination: crate::export::Destination,
        format: crate::export::Format,
        size_indexed: bool,
    },
    /// Table column and direction, or `None` for the query's own order.
    Resort(Option<(i32, bool)>),
    Locate {
        path: String,
        focus: Focus,
    },
    /// Re-read changed paths, then select `select` (or clear the selection).
    Reconcile {
        paths: Vec<String>,
        select: Option<String>,
    },
}

struct Row {
    path: Box<str>,
    is_dir: bool,
    size: u64,
    modified_unix: i64,
}
impl Row {
    fn split(path: &str) -> (&str, &str) {
        path.rsplit_once('/')
            .map_or((path, ""), |(parent, name)| (name, parent))
    }
}
impl From<SessionRow> for Row {
    fn from(row: SessionRow) -> Self {
        Self {
            path: row.path.into_boxed_str(),
            is_dir: row.is_dir,
            size: row.size,
            modified_unix: row.modified_unix,
        }
    }
}

/// One fetched page of rows, with each row's table cells built on first use and
/// kept so repainting or scrolling over it only clones a reference.
struct Page {
    rows: Vec<Row>,
    cells: Vec<Option<ModelRc<StandardListViewItem>>>,
    /// The `size_indexed` setting the cached cells were built with.
    size_indexed: bool,
}
impl Page {
    fn new(rows: Vec<Row>) -> Self {
        Self {
            cells: vec![None; rows.len()],
            rows,
            size_indexed: false,
        }
    }

    /// The cells of row `index` within the page, if it exists. Cached cells are
    /// rebuilt when `size_indexed` has changed since they were made.
    fn cells(&mut self, index: usize, size_indexed: bool) -> Option<ModelRc<StandardListViewItem>> {
        if self.size_indexed != size_indexed {
            self.size_indexed = size_indexed;
            self.cells.fill(None);
        }
        let row = self.rows.get(index)?;
        let cells = self.cells[index].get_or_insert_with(|| Self::build(row, size_indexed));
        Some(ModelRc::clone(cells))
    }

    fn build(row: &Row, size_indexed: bool) -> ModelRc<StandardListViewItem> {
        let (name, parent) = Row::split(&row.path);
        let size = if size_indexed {
            crate::format::format_size(row.size)
        } else {
            "—".into()
        };
        // The table's four columns, then the kind of file for the row's icon.
        let cells = [
            name.to_string(),
            parent.to_string(),
            size,
            crate::format::format_time(row.modified_unix),
            crate::format::file_kind(name, row.is_dir).into(),
        ];
        ModelRc::new(VecModel::from(
            cells
                .into_iter()
                .map(|text| StandardListViewItem::from(slint::SharedString::from(text)))
                .collect::<Vec<_>>(),
        ))
    }
}

#[derive(Default)]
struct Pages {
    loaded: HashMap<usize, Page>,
    /// Least recently used first.
    order: VecDeque<usize>,
    requested: HashMap<usize, Instant>,
}
impl Pages {
    fn touch(&mut self, page: usize) {
        if self.order.back() != Some(&page) {
            self.order.retain(|&p| p != page);
            self.order.push_back(page);
        }
    }
}

/// What happened to the rows, for [`Results::observe`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Every row was replaced; the new ones may not be loaded yet.
    Reset,
    Loaded(std::ops::Range<usize>),
}

/// The file behind a row, as the index knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_unix: i64,
}

type Observer = Box<dyn Fn(Change)>;

/// A window onto results held by the daemon. Only pages near what the table
/// displays are loaded; other rows render as blank placeholders until their
/// page arrives.
#[derive(Default)]
pub struct Results {
    generation: Cell<u64>,
    preview_selection: RefCell<Option<String>>,
    total: Cell<usize>,
    pages: RefCell<Pages>,
    session: RefCell<Option<Sender<Command>>>,
    placeholder: RefCell<Option<ModelRc<StandardListViewItem>>>,
    pub size_indexed: Cell<bool>,
    observer: RefCell<Option<Observer>>,
    notify: ModelNotify,
}
impl Results {
    /// Attach a newly opened session. Rows from any previous session are dropped.
    pub fn attach(&self, session: Sender<Command>, state: SessionState) {
        *self.session.borrow_mut() = Some(session);
        self.reset(state);
    }

    /// Display a bounded provisional page while the query is still being built.
    pub fn preview(&self, rows: Vec<SessionRow>, selected: i32) -> bool {
        let first = self.generation.get() != 0 || self.session.borrow().is_some();
        if self.session.borrow().is_some() {
            *self.preview_selection.borrow_mut() = self.path(selected);
        }
        self.detach();
        self.reset(SessionState {
            generation: 0,
            total_count: rows.len(),
            total_size: 0,
        });
        self.fill(0, 0, rows);
        first
    }

    pub fn take_preview_selection(&self) -> Option<String> {
        self.preview_selection.borrow_mut().take()
    }

    /// Stop sending requests to a session that is gone.
    pub fn detach(&self) {
        self.session.borrow_mut().take();
    }

    /// Show no rows and forget the session.
    pub fn clear(&self) {
        self.detach();
        self.take_preview_selection();
        self.reset(SessionState {
            generation: 0,
            total_count: 0,
            total_size: 0,
        });
    }

    pub fn send(&self, command: Command) -> bool {
        self.session
            .borrow()
            .as_ref()
            .is_some_and(|session| session.send(command).is_ok())
    }

    pub fn generation(&self) -> u64 {
        self.generation.get()
    }

    pub fn total(&self) -> usize {
        self.total.get()
    }

    /// Adopt a (possibly rebuilt) daemon state. Returns true when the results
    /// were rebuilt and every loaded row was discarded.
    pub fn apply_state(&self, state: SessionState) -> bool {
        if state.generation == self.generation.get() && state.total_count == self.total.get() {
            return false;
        }
        self.reset(state);
        true
    }

    fn reset(&self, state: SessionState) {
        self.generation.set(state.generation);
        self.total.set(state.total_count);
        *self.pages.borrow_mut() = Pages::default();
        self.notify.reset();
        self.tell(Change::Reset);
    }

    /// Call `observer` after every change to the rows. It may read them.
    pub fn observe(&self, observer: impl Fn(Change) + 'static) {
        *self.observer.borrow_mut() = Some(Box::new(observer));
    }

    fn tell(&self, change: Change) {
        if let Some(observer) = &*self.observer.borrow() {
            observer(change);
        }
    }

    /// Store fetched rows. Rows from an older generation are discarded.
    pub fn fill(&self, generation: u64, offset: usize, rows: Vec<SessionRow>) {
        if generation != self.generation.get() || !offset.is_multiple_of(PAGE) {
            return;
        }
        let page = offset / PAGE;
        let count = rows.len().min(self.total.get().saturating_sub(offset));
        {
            let mut pages = self.pages.borrow_mut();
            pages.requested.remove(&page);
            pages.loaded.insert(
                page,
                Page::new(rows.into_iter().take(count).map(Row::from).collect()),
            );
            pages.touch(page);
            while pages.loaded.len() > PAGE_LIMIT {
                let Some(oldest) = pages.order.pop_front() else {
                    break;
                };
                pages.loaded.remove(&oldest);
            }
        }
        for row in offset..offset + count {
            self.notify.row_changed(row);
        }
        self.tell(Change::Loaded(offset..offset + count));
    }

    /// The file of row `index`, or `None` while its page is not loaded.
    pub fn source(&self, index: usize) -> Option<Source> {
        let pages = self.pages.borrow();
        let row = pages.loaded.get(&(index / PAGE))?.rows.get(index % PAGE)?;
        Some(Source {
            path: row.path.to_string(),
            is_dir: row.is_dir,
            size: row.size,
            modified_unix: row.modified_unix,
        })
    }

    pub fn path(&self, index: i32) -> Option<String> {
        let index = usize::try_from(index).ok()?;
        self.pages
            .borrow()
            .loaded
            .get(&(index / PAGE))?
            .rows
            .get(index % PAGE)
            .map(|row| row.path.to_string())
    }

    pub fn set_size_indexed(&self, value: bool) {
        if self.size_indexed.replace(value) != value {
            self.notify.reset();
        }
    }

    fn request(&self, pages: &mut Pages, page: usize) {
        if page * PAGE >= self.total.get() || pages.loaded.contains_key(&page) {
            return;
        }
        let now = Instant::now();
        if pages
            .requested
            .get(&page)
            .is_some_and(|at| now.duration_since(*at) < REQUEST_RETRY)
        {
            return;
        }
        if self.send(Command::Fetch(page)) {
            pages.requested.insert(page, now);
        }
    }

    fn placeholder(&self) -> ModelRc<StandardListViewItem> {
        self.placeholder
            .borrow_mut()
            .get_or_insert_with(|| {
                ModelRc::new(VecModel::from(vec![StandardListViewItem::default(); 5]))
            })
            .clone()
    }
}
impl Model for Results {
    type Data = ModelRc<StandardListViewItem>;
    fn row_count(&self) -> usize {
        self.total.get()
    }
    fn row_data(&self, row: usize) -> Option<Self::Data> {
        if row >= self.total.get() {
            return None;
        }
        let page = row / PAGE;
        let size_indexed = self.size_indexed.get();
        let mut pages = self.pages.borrow_mut();
        let Some(cells) = pages
            .loaded
            .get_mut(&page)
            .and_then(|loaded| loaded.cells(row % PAGE, size_indexed))
        else {
            self.request(&mut pages, page);
            return Some(self.placeholder());
        };
        pages.touch(page);
        // Prefetch neighbours so ordinary scrolling rarely shows placeholders.
        if row % PAGE >= PAGE / 2 {
            self.request(&mut pages, page + 1);
        } else if page > 0 {
            self.request(&mut pages, page - 1);
        }
        Some(cells)
    }
    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::{Receiver, channel};

    fn state(generation: u64, total_count: usize) -> SessionState {
        SessionState {
            generation,
            total_count,
            total_size: 0,
        }
    }
    fn rows(offset: usize, count: usize) -> Vec<SessionRow> {
        (offset..offset + count)
            .map(|i| SessionRow {
                path: format!("/tmp/dir/{i}.txt"),
                is_dir: false,
                size: i as u64,
                modified_unix: 0,
            })
            .collect()
    }
    fn attached(total: usize) -> (Results, Receiver<Command>) {
        let (tx, rx) = channel();
        let model = Results::default();
        model.attach(tx, state(1, total));
        (model, rx)
    }
    fn text(model: &Results, row: usize, column: usize) -> String {
        model
            .row_data(row)
            .unwrap()
            .row_data(column)
            .unwrap()
            .text
            .to_string()
    }

    #[test]
    fn clearing_leaves_no_rows_and_no_session() {
        let (model, rx) = attached(10);
        model.fill(1, 0, rows(0, 10));
        model.clear();
        assert_eq!((model.row_count(), model.total()), (0, 0));
        assert!(!model.send(Command::Fetch(0)));
        assert!(rx.try_recv().is_err());
        // The next session starts as in a new window.
        let (tx, _rx) = channel();
        model.attach(tx, state(1, 3));
        model.fill(1, 0, rows(0, 3));
        assert_eq!(text(&model, 2, 0), "2.txt");
    }

    #[test]
    fn preview_is_visible_without_fetching_and_final_state_discards_it() {
        let (model, rx) = attached(10);
        model.fill(1, 0, rows(0, 10));
        model.preview(rows(20, 32), 3);
        assert_eq!(model.row_count(), 32);
        assert_eq!(text(&model, 0, 0), "20.txt");
        assert!(!model.send(Command::Fetch(1)));
        model.preview(rows(20, 64), -1);
        assert_eq!(
            model.take_preview_selection().as_deref(),
            Some("/tmp/dir/3.txt")
        );
        assert_eq!(rx.try_iter().count(), 0);
        let (tx, _) = channel();
        model.attach(tx, state(1, 100));
        assert!(model.path(0).is_none());
        model.fill(1, 0, rows(0, 100));
        assert_eq!(text(&model, 0, 0), "0.txt");
    }

    #[test]
    fn unloaded_rows_are_placeholders_that_request_their_page_once() {
        let (model, rx) = attached(PAGE * 3 + 5);
        assert_eq!(model.row_count(), PAGE * 3 + 5);
        assert_eq!(text(&model, PAGE + 3, 0), "");
        assert_eq!(text(&model, PAGE + 4, 0), "");
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Command::Fetch(1)]);
        assert!(model.row_data(PAGE * 3 + 5).is_none());
        model.fill(1, PAGE, rows(PAGE, PAGE));
        assert_eq!(text(&model, PAGE + 3, 0), format!("{}.txt", PAGE + 3));
        assert_eq!(text(&model, PAGE + 3, 1), "/tmp/dir");
        assert_eq!(
            model.path(i32::try_from(PAGE + 3).unwrap()).unwrap(),
            format!("/tmp/dir/{}.txt", PAGE + 3)
        );
        // Rendering the first half of a page prefetches the previous page.
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Command::Fetch(0)]);
        assert!(model.path(0).is_none());
        assert!(model.path(-1).is_none());
    }

    #[test]
    fn stale_generations_are_ignored_and_rebuilds_drop_loaded_rows() {
        let (model, rx) = attached(10);
        model.fill(0, 0, rows(0, 10));
        assert!(model.path(0).is_none());
        model.fill(1, 0, rows(0, 10));
        assert!(model.path(9).is_some());
        assert!(!model.apply_state(state(1, 10)));
        assert!(model.apply_state(state(2, 4)));
        assert_eq!(model.row_count(), 4);
        assert!(model.path(0).is_none());
        let _ = model.row_data(0);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Command::Fetch(0)]);
        // Rows past the new total are never exposed.
        model.fill(2, 0, rows(0, 10));
        assert!(model.path(3).is_some());
        assert!(model.path(4).is_none());
    }

    #[test]
    fn loaded_pages_are_bounded_and_evicted_pages_are_fetched_again() {
        let total = PAGE * (PAGE_LIMIT + 4);
        let (model, rx) = attached(total);
        for page in 0..PAGE_LIMIT + 4 {
            model.fill(1, page * PAGE, rows(page * PAGE, PAGE));
        }
        assert_eq!(model.pages.borrow().loaded.len(), PAGE_LIMIT);
        assert!(model.path(0).is_none());
        assert!(model.path(i32::try_from(total - 1).unwrap()).is_some());
        let _ = rx.try_iter().count();
        assert_eq!(text(&model, 0, 0), "");
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Command::Fetch(0)]);
    }

    #[test]
    fn size_column_follows_size_indexing_and_detached_models_stop_requesting() {
        let (model, rx) = attached(PAGE * 2);
        model.fill(1, 0, rows(0, PAGE));
        assert_eq!(text(&model, 3, 2), "—");
        model.set_size_indexed(true);
        assert_eq!(text(&model, 3, 2), crate::format::format_size(3));
        let _ = rx.try_iter().count();
        model.detach();
        let _ = model.row_data(PAGE + 1);
        assert!(!model.send(Command::Fetch(1)));
        assert!(rx.try_iter().next().is_none());
    }

    #[test]
    fn repainted_rows_share_cached_cells_until_the_data_or_size_setting_changes() {
        let (model, _rx) = attached(PAGE * 2);
        model.fill(1, 0, rows(0, PAGE));
        let first = model.row_data(3).unwrap();
        assert!(
            first == model.row_data(3).unwrap(),
            "repaint rebuilt the row"
        );
        assert_ne!(first, model.row_data(4).unwrap());
        assert_eq!(text(&model, 3, 2), "—");

        // Changing the size column rebuilds every cached row.
        model.set_size_indexed(true);
        let sized = model.row_data(3).unwrap();
        assert_ne!(sized, first);
        assert_eq!(
            sized.row_data(2).unwrap().text,
            crate::format::format_size(3)
        );
        assert_eq!(sized, model.row_data(3).unwrap());
        model.set_size_indexed(false);
        assert_eq!(text(&model, 3, 2), "—");

        // A refetched page replaces its rows and their cached cells.
        let before = model.row_data(3).unwrap();
        let mut refreshed = rows(0, PAGE);
        refreshed[3].path = "/tmp/other/renamed.txt".into();
        model.fill(1, 0, refreshed);
        assert_ne!(model.row_data(3).unwrap(), before);
        assert_eq!(text(&model, 3, 0), "renamed.txt");
        assert_eq!(text(&model, 3, 1), "/tmp/other");
        assert_eq!(text(&model, 4, 0), "4.txt");
    }

    /// Repaint throughput of `row_data` over fully loaded pages.
    /// Run with: `cargo test -p toge-ui --release bench_row_data -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark; run explicitly in release mode"]
    fn bench_row_data() {
        const ROUNDS: usize = 200;
        let total = PAGE * PAGE_LIMIT;
        let (model, _rx) = attached(total);
        model.set_size_indexed(true);
        for page in 0..PAGE_LIMIT {
            model.fill(1, page * PAGE, rows(page * PAGE, PAGE));
        }
        let mut samples = Vec::new();
        for round in 0..=10 {
            let start = Instant::now();
            for _ in 0..ROUNDS {
                for row in 0..total {
                    std::hint::black_box(model.row_data(row));
                }
            }
            if round > 0 {
                samples.push(start.elapsed().as_secs_f64());
            }
        }
        samples.sort_by(f64::total_cmp);
        let median = samples[samples.len() / 2];
        #[allow(clippy::cast_precision_loss)]
        let calls = (ROUNDS * total) as f64;
        println!(
            "row_data over {total} loaded rows x {ROUNDS}: median {:.1} ms, {:.0} ns/call, {:.2} M rows/s",
            median * 1000.0,
            median / calls * 1e9,
            calls / median / 1e6
        );
    }
}
