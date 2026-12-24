//! Thumbnails for the grid view. Tiles read them from a model that answers from a
//! bounded cache; a few threads decode what is missing. The grid reports which
//! tiles are in view, and everything else that was still waiting is dropped.
use crate::model::{Change, Results};
use crate::preview::{self, Stamp};
use slint::{ComponentHandle, Model, ModelNotify, ModelTracker, Rgba8Pixel, SharedPixelBuffer};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Decoded pixels kept per window.
const MAX_BYTES: usize = 32 * 1024 * 1024;
/// Also counts files that have no thumbnail, which take no pixels.
const MAX_ENTRIES: usize = 4096;
/// Each may hold one full-size image while it scales it down.
const THREADS: usize = 2;
/// Longest side of a thumbnail in physical pixels.
const SIDES: std::ops::RangeInclusive<u32> = 32..=512;
/// Rows of tiles decoded ahead of scrolling, below and above those in view.
const ROWS_BELOW: usize = 1;
const ROWS_ABOVE: usize = 1;
/// The request number of every decode; a cancelled one gets another.
const WANTED: u64 = 1;

type Pixels = SharedPixelBuffer<Rgba8Pixel>;

/// A version of a file at one size. The index notices changed files.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Key {
    path: String,
    modified_unix: i64,
    size: u64,
    side: u32,
}

impl Key {
    fn same_file(&self, other: &Self) -> bool {
        self.size == other.size
            && self.modified_unix == other.modified_unix
            && self.path == other.path
    }
}

struct Entry {
    /// Not ready for a file that could not be decoded.
    thumbnail: crate::Thumbnail,
    bytes: usize,
    /// The file when it was decoded, which tells more than the index does.
    stamp: Option<Stamp>,
    /// The results it was last compared with the file for.
    epoch: u64,
    used: u64,
}

/// Forgets the least recently used thumbnails first.
struct Cache {
    entries: HashMap<Key, Entry>,
    bytes: usize,
    clock: u64,
    max_bytes: usize,
    max_entries: usize,
}

impl Cache {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            clock: 0,
            max_bytes,
            max_entries,
        }
    }

    fn get(&mut self, key: &Key) -> Option<&mut Entry> {
        self.clock += 1;
        let entry = self.entries.get_mut(key)?;
        entry.used = self.clock;
        Some(entry)
    }

    /// The best picture of the same version of the file at another size.
    fn other_size(&self, key: &Key) -> Option<crate::Thumbnail> {
        self.entries
            .iter()
            .filter(|(other, entry)| entry.thumbnail.ready && other.same_file(key))
            .max_by_key(|(other, _)| other.side)
            .map(|(_, entry)| entry.thumbnail.clone())
    }

    fn insert(&mut self, key: Key, pixels: Option<Pixels>, stamp: Option<Stamp>, epoch: u64) {
        // Older versions of the file will not be asked for again.
        let old: Vec<_> = self
            .entries
            .keys()
            .filter(|other| other.path == key.path && (**other == key || !other.same_file(&key)))
            .cloned()
            .collect();
        for key in old {
            self.remove(&key);
        }
        let bytes = pixels.as_ref().map_or(0, |pixels| pixels.as_bytes().len());
        if bytes > self.max_bytes {
            return;
        }
        while self.bytes + bytes > self.max_bytes || self.entries.len() >= self.max_entries {
            let oldest = self.entries.iter().min_by_key(|(_, entry)| entry.used);
            let Some(oldest) = oldest.map(|(key, _)| key.clone()) else {
                break;
            };
            self.remove(&oldest);
        }
        self.clock += 1;
        self.bytes += bytes;
        let thumbnail = pixels.map_or_else(crate::Thumbnail::default, |pixels| crate::Thumbnail {
            ready: true,
            // Everything else was scaled down to exactly this size.
            small: pixels.width().max(pixels.height()) < key.side,
            image: slint::Image::from_rgba8(pixels),
        });
        let entry = Entry {
            thumbnail,
            bytes,
            stamp,
            epoch,
            used: self.clock,
        };
        self.entries.insert(key, entry);
    }

    fn remove(&mut self, key: &Key) {
        if let Some(entry) = self.entries.remove(key) {
            self.bytes -= entry.bytes;
        }
    }
}

struct Job {
    key: Key,
    /// The file as last decoded. If it is still the same, there is nothing to do;
    /// if not, it was replaced by one that the index cannot tell from it.
    known: Option<Stamp>,
    epoch: u64,
}

enum Outcome {
    Unchanged,
    /// Without pixels, the file has no thumbnail.
    Decoded(Option<Pixels>, Option<Stamp>),
}

/// Decodes one job. The atomic no longer holds `WANTED` once it is cancelled.
type Decode = dyn Fn(&Job, &AtomicU64) -> Outcome + Send + Sync;

fn decode(job: &Job, wanted: &AtomicU64) -> Outcome {
    decode_with(job, wanted, preview::desktop_cache().as_deref())
}

/// `desktop` is the folder with the thumbnails that other programs made.
fn decode_with(job: &Job, wanted: &AtomicU64, desktop: Option<&Path>) -> Outcome {
    let path = Path::new(&job.key.path);
    // Taken first, so that a file written meanwhile is decoded again.
    let stamp = std::fs::metadata(path)
        .ok()
        .and_then(|metadata| Stamp::new(&metadata));
    if stamp.is_some() && stamp == job.known {
        return Outcome::Unchanged;
    }
    // Those thumbnails are matched by name and whole seconds, and may still show
    // the file from before.
    let desktop = desktop.filter(|_| job.known.is_none());
    let pixels = catch_unwind(AssertUnwindSafe(|| {
        preview::thumbnail(path, job.key.side, desktop, WANTED, wanted).ok()
    }));
    Outcome::Decoded(pixels.unwrap_or_default(), stamp)
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Job>,
    running: Vec<(Key, Arc<AtomicU64>)>,
    finished: Vec<(Job, Outcome)>,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    wake: Condvar,
    decode: Box<Decode>,
    /// Called when there are finished jobs to take.
    ready: Box<dyn Fn() + Send + Sync>,
}

impl Shared {
    fn work(&self) {
        let mut queue = self.queue.lock().unwrap();
        loop {
            if queue.closed {
                return;
            }
            let Some(job) = queue.waiting.pop_front() else {
                queue = self.wake.wait(queue).unwrap();
                continue;
            };
            let wanted = Arc::new(AtomicU64::new(WANTED));
            queue.running.push((job.key.clone(), wanted.clone()));
            drop(queue);
            let outcome = (self.decode)(&job, &wanted);
            queue = self.queue.lock().unwrap();
            queue
                .running
                .retain(|(_, running)| !Arc::ptr_eq(running, &wanted));
            if wanted.load(Ordering::Acquire) != WANTED {
                continue;
            }
            queue.finished.push((job, outcome));
            if queue.finished.len() == 1 {
                drop(queue);
                (self.ready)();
                queue = self.queue.lock().unwrap();
            }
        }
    }
}

/// The threads that decode, and what they are to decode. Dropping it stops them.
struct Loader {
    shared: Arc<Shared>,
    started: Cell<bool>,
}

impl Loader {
    fn new(decode: Box<Decode>, ready: Box<dyn Fn() + Send + Sync>) -> Self {
        Self {
            shared: Arc::new(Shared {
                queue: Mutex::default(),
                wake: Condvar::new(),
                decode,
                ready,
            }),
            started: Cell::new(false),
        }
    }

    /// Do `jobs` next, in this order, and none of those from before. Unless
    /// `finish_running`, this also stops decodes that are not among them. A file
    /// already being decoded is not started again, even for replaced results.
    fn request(&self, mut jobs: Vec<Job>, finish_running: bool) {
        let idle = jobs.is_empty();
        let mut queue = self.shared.queue.lock().unwrap();
        for (key, wanted) in &queue.running {
            if !finish_running && !jobs.iter().any(|job| job.key == *key) {
                wanted.store(0, Ordering::Release);
            }
            if wanted.load(Ordering::Acquire) == WANTED {
                jobs.retain(|job| job.key != *key);
            }
        }
        queue.waiting = jobs.into();
        drop(queue);
        self.shared.wake.notify_all();
        if !idle && !self.started.replace(true) {
            for _ in 0..THREADS {
                let shared = self.shared.clone();
                let thread = std::thread::Builder::new().name("thumbnails".into());
                if let Err(error) = thread.spawn(move || shared.work()) {
                    eprintln!("Could not start decoding thumbnails: {error}");
                }
            }
        }
    }

    fn take_finished(&self) -> Vec<(Job, Outcome)> {
        std::mem::take(&mut self.shared.queue.lock().unwrap().finished)
    }
}

impl Drop for Loader {
    fn drop(&mut self) {
        let mut queue = self.shared.queue.lock().unwrap();
        queue.closed = true;
        for (_, wanted) in &queue.running {
            wanted.store(0, Ordering::Release);
        }
        self.shared.wake.notify_all();
    }
}

/// The tiles in view, as last reported by the grid.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct View {
    first: usize,
    /// One past the last tile; nothing is in view while it is `first`.
    end: usize,
    columns: usize,
    /// Size of a tile's picture in physical pixels.
    side: u32,
}

/// The largest size, up to `side`, at which `count` thumbnails fit the cache.
/// Without this a screen full of large tiles would push out its own pictures.
fn affordable_side(side: u32, count: usize) -> u32 {
    let side = side.clamp(*SIDES.start(), *SIDES.end());
    let pixels = u32::try_from(MAX_BYTES / 4 / count.max(1)).unwrap_or(u32::MAX);
    if side.saturating_mul(side) <= pixels {
        return side;
    }
    // In steps, so that resizing the window does not decode everything again.
    (pixels.isqrt() / 32 * 32).max(*SIDES.start())
}

/// One thumbnail for each row of the results.
pub struct Thumbnails {
    results: Rc<Results>,
    cache: RefCell<Cache>,
    view: Cell<View>,
    side: Cell<u32>,
    /// Counts replaced results, after which files are looked at again.
    epoch: Cell<u64>,
    loader: Loader,
    notify: ModelNotify,
}

impl Thumbnails {
    fn new(results: Rc<Results>, loader: Loader) -> Rc<Self> {
        let thumbnails = Rc::new(Self {
            results,
            cache: RefCell::new(Cache::new(MAX_BYTES, MAX_ENTRIES)),
            view: Cell::default(),
            side: Cell::new(*SIDES.start()),
            epoch: Cell::new(0),
            loader,
            notify: ModelNotify::default(),
        });
        let weak = Rc::downgrade(&thumbnails);
        thumbnails.results.observe(move |change| {
            if let Some(thumbnails) = weak.upgrade() {
                thumbnails.rows_changed(&change);
            }
        });
        thumbnails
    }

    fn rows_changed(&self, change: &Change) {
        match change {
            Change::Reset => {
                self.epoch.set(self.epoch.get() + 1);
                self.notify.reset();
                self.update();
            }
            Change::Loaded(rows) => {
                for row in rows.clone() {
                    self.notify.row_changed(row);
                }
                let (view, wanted) = (self.view.get(), self.wanted());
                if view.first < view.end
                    && wanted.iter().any(|range| {
                        range.start < rows.end && rows.start < range.end && !range.is_empty()
                    })
                {
                    self.update();
                }
            }
        }
    }

    fn set_view(&self, view: View) {
        if self.view.replace(view) != view {
            self.update();
        }
    }

    /// Rows to decode, by importance: those in view, below them, and above them.
    fn wanted(&self) -> [std::ops::Range<usize>; 3] {
        let (view, total) = (self.view.get(), self.results.total());
        let end = view.end.min(total);
        let first = view.first.min(end);
        [
            first..end,
            end..(end + ROWS_BELOW * view.columns).min(total),
            first.saturating_sub(ROWS_ABOVE * view.columns)..first,
        ]
    }

    /// The thumbnail that row `index` needs. `Err` while the row is not loaded.
    fn key(&self, index: usize) -> Result<Option<Key>, ()> {
        let source = self.results.source(index).ok_or(())?;
        let visual = !source.is_dir && preview::has_thumbnail(&source.path);
        Ok(visual.then(|| Key {
            path: source.path,
            modified_unix: source.modified_unix,
            size: source.size,
            side: self.side.get(),
        }))
    }

    /// Ask for what is in view and not in the cache, and for nothing else.
    fn update(&self) {
        self.take_finished();
        let view = self.view.get();
        if view.first >= view.end {
            self.loader.request(Vec::new(), false);
            return;
        }
        let wanted = self.wanted();
        let count = wanted.iter().map(ExactSizeIterator::len).sum();
        let side = affordable_side(view.side, count);
        if self.side.replace(side) != side {
            self.notify.reset();
        }
        let epoch = self.epoch.get();
        // Rows in view that are about to load may be the ones being decoded.
        let mut loading = false;
        let mut jobs = Vec::new();
        {
            let mut cache = self.cache.borrow_mut();
            for index in wanted.into_iter().flatten() {
                let key = match self.key(index) {
                    Ok(Some(key)) => key,
                    Ok(None) => continue,
                    Err(()) => {
                        loading |= index < view.end && index >= view.first;
                        continue;
                    }
                };
                let known = match cache.get(&key) {
                    Some(entry) if entry.epoch == epoch => continue,
                    Some(entry) => entry.stamp,
                    None => None,
                };
                jobs.push(Job { key, known, epoch });
            }
        }
        self.loader.request(jobs, loading);
    }

    /// Keep what the threads finished, and show it. A decode from before the
    /// results were replaced may have read an older file, so that is checked again.
    fn receive(&self) {
        if self.take_finished() {
            self.update();
        }
    }

    /// Whether anything finished was asked for by results replaced since.
    fn take_finished(&self) -> bool {
        let finished = self.loader.take_finished();
        if finished.is_empty() {
            return false;
        }
        let epoch = self.epoch.get();
        let outdated = finished.iter().any(|(job, _)| job.epoch != epoch);
        let mut changed = Vec::new();
        {
            let mut cache = self.cache.borrow_mut();
            for (job, outcome) in finished {
                match outcome {
                    Outcome::Unchanged => {
                        if let Some(entry) = cache.get(&job.key) {
                            entry.epoch = job.epoch;
                        }
                    }
                    Outcome::Decoded(pixels, stamp) => {
                        changed.push(job.key.clone());
                        cache.insert(job.key, pixels, stamp, job.epoch);
                    }
                }
            }
        }
        for index in self.wanted().into_iter().flatten() {
            if let Ok(Some(key)) = self.key(index)
                && changed.contains(&key)
            {
                self.notify.row_changed(index);
            }
        }
        outdated
    }
}

impl Model for Thumbnails {
    type Data = crate::Thumbnail;

    fn row_count(&self) -> usize {
        self.results.total()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        if row >= self.results.total() {
            return None;
        }
        let Ok(Some(key)) = self.key(row) else {
            return Some(Self::Data::default());
        };
        let mut cache = self.cache.borrow_mut();
        let exact = cache.get(&key).map(|entry| entry.thumbnail.clone());
        // Another size stands in until the right one is decoded.
        exact
            .or_else(|| cache.other_size(&key))
            .or_else(|| Some(Self::Data::default()))
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

/// Give the window thumbnails of `results`, which are decoded while its grid
/// reports tiles in view.
pub fn connect(ui: &crate::AppWindow, results: Rc<Results>) {
    let weak = ui.as_weak();
    let ready = move || {
        // Fails only once the application quits.
        let _ = weak.upgrade_in_event_loop(|ui| {
            if let Some(thumbnails) = ui.get_thumbnails().as_any().downcast_ref::<Thumbnails>() {
                thumbnails.receive();
            }
        });
    };
    let thumbnails = Thumbnails::new(results, Loader::new(Box::new(decode), Box::new(ready)));
    ui.set_thumbnails(slint::ModelRc::from(thumbnails.clone()));
    ui.on_thumbnail_view_changed(move |first, end, columns, side| {
        let index = |value| usize::try_from(value).unwrap_or(0);
        thumbnails.set_view(View {
            first: index(first),
            end: index(end),
            columns: index(columns),
            side: u32::try_from(side).unwrap_or(0),
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Command;
    use slint::platform::{Key as KeyCode, PointerEventButton, WindowEvent};
    // Slint has no public access to what a screen reader is told.
    use slint::private_unstable_api::re_exports as slint_items;
    use slint::{LogicalPosition, SharedString};
    use std::fs;
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};
    use toge_core::ipc::session::{SessionRow, SessionState};

    fn key(path: &str, side: u32) -> Key {
        Key {
            path: path.into(),
            modified_unix: 1,
            size: 1,
            side,
        }
    }

    fn cached(cache: &mut Cache, key: &Key) -> bool {
        cache.get(key).is_some()
    }

    fn row(path: &Path, modified_unix: i64) -> SessionRow {
        SessionRow {
            path: path.to_string_lossy().into_owned(),
            is_dir: path.is_dir(),
            size: 1,
            modified_unix,
        }
    }

    fn state(generation: u64, total_count: usize) -> SessionState {
        SessionState {
            generation,
            total_count,
            total_size: 0,
        }
    }

    /// Results listing `/pics/0.png` and so on, with their first page loaded.
    fn numbered(total: usize) -> (Rc<Results>, Receiver<Command>) {
        let results = Rc::new(Results::default());
        let (send, receive) = channel();
        results.attach(send, state(1, total));
        fill(&results, 1, 0, total);
        (results, receive)
    }

    fn fill(results: &Results, generation: u64, offset: usize, total: usize) {
        let rows = (offset..total.min(offset + crate::model::PAGE))
            .map(|index| row(Path::new(&format!("/pics/{index}.png")), 1))
            .collect();
        results.fill(generation, offset, rows);
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    fn the_byte_budget_evicts_the_least_recently_used() {
        // Each 10 × 10 picture takes 400 bytes.
        let mut cache = Cache::new(900, 100);
        let keys = ["/a", "/b", "/c"].map(|path| key(path, 10));
        let picture = || Some(Pixels::new(10, 10));
        cache.insert(keys[0].clone(), picture(), None, 0);
        cache.insert(keys[1].clone(), picture(), None, 0);
        assert!(cached(&mut cache, &keys[0]), "makes b the oldest");
        cache.insert(keys[2].clone(), picture(), None, 0);
        assert_eq!(cache.bytes, 800);
        assert!(!cached(&mut cache, &keys[1]));
        assert!(cached(&mut cache, &keys[0]) && cached(&mut cache, &keys[2]));

        // Replacing one does not count it twice, and one too large is not kept.
        cache.insert(keys[0].clone(), picture(), None, 0);
        assert_eq!((cache.bytes, cache.entries.len()), (800, 2));
        cache.insert(key("/huge", 100), Some(Pixels::new(100, 100)), None, 0);
        assert_eq!((cache.bytes, cache.entries.len()), (800, 2));

        // However many are added, neither limit is exceeded.
        let mut cache = Cache::new(MAX_BYTES, 50);
        for index in 0..500 {
            let pixels = (index % 2 == 0).then(|| Pixels::new(512, 512));
            cache.insert(key(&index.to_string(), 512), pixels, None, 0);
            assert!(cache.bytes <= MAX_BYTES && cache.entries.len() <= 50);
        }
        assert!(cached(&mut cache, &key("499", 512)));
        let bytes: usize = cache.entries.values().map(|entry| entry.bytes).sum();
        assert_eq!(cache.bytes, bytes);
    }

    #[test]
    fn a_changed_file_misses_and_its_old_versions_are_dropped() {
        let mut cache = Cache::new(MAX_BYTES, MAX_ENTRIES);
        let old = key("/a.png", 96);
        cache.insert(old.clone(), Some(Pixels::new(96, 50)), None, 0);
        cache.insert(key("/b.png", 96), Some(Pixels::new(96, 50)), None, 0);
        for changed in [
            Key {
                modified_unix: 2,
                ..old.clone()
            },
            Key {
                size: 2,
                ..old.clone()
            },
        ] {
            assert!(!cached(&mut cache, &changed));
            assert!(cache.other_size(&changed).is_none());
        }
        // Another size of the same version stands in meanwhile.
        let larger = Key {
            side: 160,
            ..old.clone()
        };
        assert!(!cached(&mut cache, &larger));
        assert_eq!(cache.other_size(&larger).unwrap().image.size().width, 96);
        cache.insert(larger.clone(), Some(Pixels::new(160, 80)), None, 0);
        assert!(cached(&mut cache, &old) && cached(&mut cache, &larger));

        let new = Key {
            modified_unix: 2,
            ..old.clone()
        };
        cache.insert(new.clone(), Some(Pixels::new(96, 50)), None, 0);
        assert!(!cached(&mut cache, &old) && !cached(&mut cache, &larger));
        assert!(cached(&mut cache, &new) && cached(&mut cache, &key("/b.png", 96)));
        assert_eq!(cache.bytes, 2 * 96 * 50 * 4);
    }

    #[test]
    fn a_screen_of_thumbnails_always_fits_the_budget() {
        assert_eq!(affordable_side(160, 40), 160);
        assert_eq!(affordable_side(5000, 1), 512);
        assert_eq!(affordable_side(0, 0), 32);
        for side in [96, 160, 256, 512] {
            for count in [1, 7, 60, 250, 1000, 4000] {
                let chosen = usize::try_from(affordable_side(side, count)).unwrap();
                assert!(chosen * chosen * 4 * count <= MAX_BYTES, "{side} × {count}");
            }
        }
    }

    #[test]
    fn stale_jobs_are_dropped_and_running_ones_cancelled() {
        let (started, starts) = channel();
        let started = Mutex::new(started);
        // Decodes "slow" files until they are cancelled.
        let loader = Loader::new(
            Box::new(move |job, wanted| {
                started.lock().unwrap().send(job.key.path.clone()).unwrap();
                while job.key.path.starts_with("slow") && wanted.load(Ordering::Acquire) == WANTED {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Outcome::Decoded(None, None)
            }),
            Box::new(|| {}),
        );
        let jobs = |paths: &[&str]| {
            paths
                .iter()
                .map(|path| Job {
                    key: key(path, 96),
                    known: None,
                    epoch: 0,
                })
                .collect::<Vec<_>>()
        };
        let next = || starts.recv_timeout(Duration::from_secs(20)).unwrap();
        loader.request(jobs(&["slow 1", "slow 2", "never"]), false);
        let mut running = [next(), next()];
        running.sort();
        assert_eq!(running, ["slow 1", "slow 2"]);

        // The view moved on: one stays wanted, and is not started again.
        loader.request(jobs(&["new", "slow 2"]), false);
        assert_eq!(next(), "new");
        wait_for("the new job", || {
            loader.shared.queue.lock().unwrap().finished.len() == 1
        });
        // While rows are loading, running decodes may still be wanted.
        loader.request(Vec::new(), true);
        assert_eq!(loader.shared.queue.lock().unwrap().running.len(), 1);
        // Cancelled and wanted again before it noticed: it runs once more.
        loader.request(Vec::new(), false);
        loader.request(jobs(&["slow 2"]), false);
        assert_eq!(next(), "slow 2");

        let finished: Vec<_> = loader
            .take_finished()
            .into_iter()
            .map(|(job, _)| job.key.path)
            .collect();
        assert_eq!(finished, ["new"], "a cancelled decode has no result");
        // Closing the window ends the threads.
        let shared = Arc::downgrade(&loader.shared);
        drop(loader);
        wait_for("the threads to end", || shared.strong_count() == 0);
        assert!(starts.try_recv().is_err(), "a dropped job was started");
    }

    /// Thumbnails whose decoder only notes what it was asked for.
    fn recorded(results: Rc<Results>) -> (Rc<Thumbnails>, Receiver<(String, u32, bool)>) {
        let (send, receive) = channel();
        let send = Mutex::new(send);
        let stamp = Stamp::new(&fs::metadata("/").unwrap());
        let decode = move |job: &Job, _: &AtomicU64| {
            let checks = job.known.is_some();
            let asked = (job.key.path.clone(), job.key.side, checks);
            let _ = send.lock().unwrap().send(asked);
            if checks {
                return Outcome::Unchanged;
            }
            Outcome::Decoded(Some(Pixels::new(job.key.side, 20)), stamp)
        };
        let loader = Loader::new(Box::new(decode), Box::new(|| {}));
        (Thumbnails::new(results, loader), receive)
    }

    fn settle(thumbnails: &Thumbnails) {
        wait_for("thumbnails", || {
            thumbnails.receive();
            let queue = thumbnails.loader.shared.queue.lock().unwrap();
            queue.waiting.is_empty() && queue.running.is_empty() && queue.finished.is_empty()
        });
    }

    #[test]
    fn only_the_view_and_a_margin_are_decoded_for_any_number_of_results() {
        let (results, _commands) = numbered(100_000);
        let (thumbnails, asked) = recorded(results.clone());
        assert_eq!(thumbnails.row_count(), 100_000);
        let numbers = |asked: &Receiver<(String, u32, bool)>| {
            let mut numbers: Vec<usize> = asked
                .try_iter()
                .map(|(path, ..)| path[6..path.len() - 4].parse().unwrap())
                .collect();
            numbers.sort_unstable();
            numbers
        };
        let view = |first, end| View {
            first,
            end,
            columns: 4,
            side: 96,
        };
        thumbnails.set_view(view(8, 20));
        settle(&thumbnails);
        assert_eq!(numbers(&asked), (4..24).collect::<Vec<_>>());
        assert!(thumbnails.row_data(8).unwrap().ready);
        assert!(!thumbnails.row_data(40).unwrap().ready);
        assert!(thumbnails.row_data(100_000).is_none());

        // Scrolling decodes only what is new; jumping waits for the rows.
        thumbnails.set_view(view(12, 24));
        settle(&thumbnails);
        assert_eq!(numbers(&asked), (24..28).collect::<Vec<_>>());
        thumbnails.set_view(view(512, 520));
        settle(&thumbnails);
        assert_eq!(numbers(&asked), Vec::<usize>::new());
        fill(&results, 1, 512, 100_000);
        settle(&thumbnails);
        assert_eq!(numbers(&asked), (512..524).collect::<Vec<_>>());

        // The list view needs none, and coming back finds them in the cache.
        thumbnails.set_view(View::default());
        thumbnails.set_view(view(512, 520));
        settle(&thumbnails);
        assert_eq!(numbers(&asked), Vec::<usize>::new());
    }

    #[test]
    fn replaced_results_are_checked_again_and_changed_files_decoded_again() {
        let (results, _commands) = numbered(3);
        let (thumbnails, asked) = recorded(results.clone());
        let view = View {
            first: 0,
            end: 3,
            columns: 3,
            side: 96,
        };
        thumbnails.set_view(view);
        settle(&thumbnails);
        assert_eq!(asked.try_iter().count(), 3);

        // As after a live refresh, in which the index noticed one new file time.
        results.apply_state(state(2, 3));
        let paths = ["/pics/0.png", "/pics/1.png", "/pics/2.png"].map(Path::new);
        let rows = [row(paths[0], 1), row(paths[1], 7), row(paths[2], 1)];
        results.fill(2, 0, rows.to_vec());
        assert!(thumbnails.row_data(0).unwrap().ready, "shown meanwhile");
        assert!(
            !thumbnails.row_data(1).unwrap().ready,
            "an outdated picture"
        );
        settle(&thumbnails);
        let mut again: Vec<_> = asked.try_iter().collect();
        again.sort();
        assert_eq!(
            again,
            [
                ("/pics/0.png".into(), 96, true),
                ("/pics/1.png".into(), 96, false),
                ("/pics/2.png".into(), 96, true),
            ]
        );
        assert!(thumbnails.row_data(1).unwrap().ready);

        // Another tile size starts from the pictures at hand.
        thumbnails.set_view(View { side: 160, ..view });
        assert!(thumbnails.row_data(0).unwrap().ready);
        settle(&thumbnails);
        assert_eq!(
            asked.try_iter().filter(|(_, side, _)| *side == 160).count(),
            3
        );
        assert_eq!(thumbnails.row_data(0).unwrap().image.size().width, 160);

        // An empty search leaves nothing to do.
        results.clear();
        settle(&thumbnails);
        assert!(thumbnails.row_data(0).is_none());
        assert_eq!(asked.try_iter().count(), 0);
    }

    #[test]
    fn real_files_become_thumbnails_and_damaged_ones_keep_their_icon() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str| dir.path().join(name);
        let wide = image::RgbImage::from_pixel(800, 400, image::Rgb([200, 40, 60]));
        wide.save(file("wide.png")).unwrap();
        wide.save(file("wide.jpg")).unwrap();
        image::RgbImage::from_pixel(300, 900, image::Rgb([20, 90, 160]))
            .save(file("tall.png"))
            .unwrap();
        image::RgbImage::new(16, 16).save(file("tiny.png")).unwrap();
        let png = fs::read(file("wide.png")).unwrap();
        fs::write(file("damaged.png"), &png[..png.len() / 2]).unwrap();
        fs::write(file("nonsense.jpg"), "not a picture").unwrap();
        fs::write(file("empty.png"), "").unwrap();
        fs::write(file("notes.txt"), "text").unwrap();
        fs::create_dir(file("folder.png")).unwrap();
        // Reading a named pipe would block the thread for good.
        preview::make_pipe(&file("pipe.png"));
        let large = fs::File::create(file("large.png")).unwrap();
        large.set_len(33 * 1024 * 1024).unwrap();

        let expected = [
            ("wide.png", Some((160, 80, false))),
            ("wide.jpg", Some((160, 80, false))),
            ("tall.png", Some((53, 160, false))),
            ("tiny.png", Some((16, 16, true))),
            ("damaged.png", None),
            ("nonsense.jpg", None),
            ("empty.png", None),
            ("notes.txt", None),
            ("folder.png", None),
            ("pipe.png", None),
            ("large.png", None),
            ("missing.png", None),
        ];
        let results = Rc::new(Results::default());
        let (send, _commands) = channel();
        results.attach(send, state(1, expected.len()));
        let rows = expected.iter().map(|(name, _)| row(&file(name), 1));
        results.fill(1, 0, rows.collect());
        let thumbnails = Thumbnails::new(results, Loader::new(Box::new(decode), Box::new(|| {})));
        thumbnails.set_view(View {
            first: 0,
            end: expected.len(),
            columns: 4,
            side: 160,
        });
        settle(&thumbnails);
        for (index, (name, size)) in expected.iter().enumerate() {
            let thumbnail = thumbnails.row_data(index).unwrap();
            let image = thumbnail.image.size();
            let found = thumbnail
                .ready
                .then_some((image.width, image.height, thumbnail.small));
            assert_eq!(found, *size, "{name}");
        }
        let pixels = thumbnails.row_data(0).unwrap().image.to_rgba8().unwrap();
        assert_eq!(pixels.as_bytes()[..4], [200, 40, 60, 255]);
        // Neither text nor folders were tried, and failures are remembered.
        assert_eq!(thumbnails.cache.borrow().entries.len(), expected.len() - 2);
        thumbnails.update();
        let queue = thumbnails.loader.shared.queue.lock().unwrap();
        assert!(queue.waiting.is_empty() && queue.running.is_empty());
    }

    #[test]
    fn a_file_replaced_during_its_decode_is_decoded_again() {
        const RED: [u8; 3] = [200, 0, 0];
        const GREEN: [u8; 3] = [0, 200, 0];
        const BLUE: [u8; 3] = [0, 0, 200];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.bmp");
        // The same size and time whatever the color, as the index sees it.
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let replace = |color| {
            let new = dir.path().join("new.bmp");
            let picture = image::RgbImage::from_pixel(256, 256, image::Rgb(color));
            picture.save(&new).unwrap();
            let file = fs::File::options().write(true).open(&new).unwrap();
            file.set_modified(time).unwrap();
            fs::rename(&new, &path).unwrap();
        };
        replace(RED);
        // Another program finishes its thumbnail of the first version late.
        let uri = url::Url::from_file_path(&path).unwrap().to_string();
        let folder = dir.path().join("thumbnails/large");
        fs::create_dir_all(&folder).unwrap();
        let name = format!("{:x}.png", md5::compute(uri.as_bytes()));
        let file = fs::File::create(folder.join(name)).unwrap();
        let mut encoder = png::Encoder::new(&file, 256, 256);
        encoder.set_color(png::ColorType::Rgb);
        for (tag, value) in [("Thumb::URI", uri), ("Thumb::MTime", "1700000000".into())] {
            encoder.add_text_chunk(tag.into(), value).unwrap();
        }
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&GREEN.repeat(256 * 256)).unwrap();
        writer.finish().unwrap();
        file.set_modified(std::time::SystemTime::now() + Duration::from_hours(1))
            .unwrap();

        // The first decode ends only once it is released.
        let ((started, starts), (release, released)) = (channel(), channel::<()>());
        let gate = Mutex::new(Some((started, released)));
        let desktop = dir.path().to_path_buf();
        let decode = move |job: &Job, wanted: &AtomicU64| {
            let outcome = decode_with(job, wanted, Some(&desktop));
            let gate = gate.lock().unwrap().take();
            if let Some((started, released)) = gate {
                started.send(()).unwrap();
                let _ = released.recv_timeout(Duration::from_secs(20));
            }
            outcome
        };
        let results = Rc::new(Results::default());
        let (send, _commands) = channel();
        results.attach(send, state(1, 1));
        results.fill(1, 0, vec![row(&path, 1)]);
        let loader = Loader::new(Box::new(decode), Box::new(|| {}));
        let thumbnails = Thumbnails::new(results.clone(), loader);
        let color = || {
            let shown = thumbnails.row_data(0).unwrap();
            assert!(shown.ready);
            let pixels = shown.image.to_rgba8().unwrap();
            <[u8; 3]>::try_from(&pixels.as_bytes()[..3]).unwrap()
        };
        let view = View {
            first: 0,
            end: 1,
            columns: 1,
            side: 96,
        };
        thumbnails.set_view(view);
        starts.recv_timeout(Duration::from_secs(20)).unwrap();

        replace(BLUE);
        results.apply_state(state(2, 1));
        results.fill(2, 0, vec![row(&path, 1)]);
        assert!(!thumbnails.row_data(0).unwrap().ready);
        release.send(()).unwrap();
        // What the threads finished arrives; nothing scrolls or changes the view.
        wait_for("the old picture", || {
            thumbnails.receive();
            thumbnails.row_data(0).unwrap().ready
        });
        assert_eq!(color(), GREEN);
        settle(&thumbnails);
        assert_eq!(color(), BLUE);

        // Unchanged since, it is not decoded once more.
        let before = thumbnails.row_data(0).unwrap().image;
        results.apply_state(state(3, 1));
        results.fill(3, 0, vec![row(&path, 1)]);
        settle(&thumbnails);
        assert_eq!(thumbnails.row_data(0).unwrap().image, before);
    }

    /// A window over `total` numbered results, in the grid view.
    fn grid(total: usize, view_mode: i32) -> (crate::AppWindow, Receiver<Command>) {
        crate::preview::headless_window(900, 580);
        let ui = crate::AppWindow::new().unwrap();
        let (results, commands) = numbered(total);
        ui.set_rows(slint::ModelRc::from(results.clone()));
        connect(&ui, results);
        ui.on_shortcut_action(|text, control, alt, shift, meta| {
            crate::shortcuts::Chord::from_event(&text, control, alt, shift, meta)
                .and_then(|chord| crate::shortcuts::Shortcuts::default().action(&chord))
                .unwrap_or_default()
                .into()
        });
        ui.set_busy(false);
        ui.set_preview_visible(false);
        ui.show().unwrap();
        draw(&ui);
        ui.invoke_set_view(view_mode);
        ui.invoke_select_row(0);
        draw(&ui);
        (ui, commands)
    }

    /// Let timers and `changed` handlers run, and lay out the window.
    fn draw(ui: &crate::AppWindow) {
        for _ in 0..3 {
            std::thread::sleep(Duration::from_millis(3));
            slint::platform::update_timers_and_animations();
            let _ = ui.window().take_snapshot().unwrap();
        }
    }

    fn press(ui: &crate::AppWindow, code: KeyCode) -> i32 {
        let text = SharedString::from(code);
        let window = ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        window.dispatch_event(WindowEvent::KeyReleased { text });
        draw(ui);
        ui.get_selected()
    }

    fn click(ui: &crate::AppWindow, index: i32, button: PointerEventButton) {
        let columns = ui.get_grid_columns();
        #[allow(clippy::cast_precision_loss, reason = "a few tiles")]
        let position = LogicalPosition::new(
            38.0 + ((index % columns) as f32 + 0.5) * ui.get_grid_tile_width(),
            ui.get_grid_top()
                + ui.get_grid_scroll_y()
                + ((index / columns) as f32 + 0.4) * ui.get_grid_tile_height(),
        );
        ui.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    /// The items of the window that a screen reader finds, in order.
    fn accessible_items(ui: &crate::AppWindow) -> Vec<slint_items::ItemRc> {
        fn visit(item: slint_items::ItemRc, found: &mut Vec<slint_items::ItemRc>) {
            let mut child = item.first_child();
            if item.is_accessible() {
                found.push(item);
            }
            while let Some(item) = child {
                child = item.next_sibling();
                visit(item, found);
            }
        }
        let root = slint_items::WindowInner::from_pub(ui.window()).component();
        let mut found = Vec::new();
        visit(slint_items::ItemRc::new_root(root), &mut found);
        found
    }

    /// Names of the results that are announced as selected.
    fn announced(ui: &crate::AppWindow) -> Vec<String> {
        use slint_items::{AccessibleRole, AccessibleStringProperty as Property};
        accessible_items(ui)
            .iter()
            .filter(|item| {
                item.accessible_role() == AccessibleRole::ListItem
                    && item.accessible_string_property(Property::ItemSelected)
                        == Some("true".into())
            })
            .filter_map(|item| item.accessible_string_property(Property::Label))
            .map(|label| label.split(',').next().unwrap().to_owned())
            .collect()
    }

    fn in_view(ui: &crate::AppWindow, index: i32) -> bool {
        #[allow(clippy::cast_precision_loss, reason = "small enough")]
        let top = (index / ui.get_grid_columns()) as f32 * ui.get_grid_tile_height()
            + ui.get_grid_scroll_y();
        top >= 0.0 && top + ui.get_grid_tile_height() <= ui.get_grid_visible_height()
    }

    #[test]
    fn columns_follow_the_width_and_the_tile_size() {
        let (ui, _commands) = grid(100, 1);
        // 862 px beside the rail; tiles are at least 112, 176 and 272 px wide.
        for (mode, columns, height) in [(1, 7, 144.0), (2, 4, 208.0), (3, 3, 304.0)] {
            ui.invoke_set_view(mode);
            draw(&ui);
            assert_eq!(ui.get_grid_columns(), columns);
            assert!((ui.get_grid_tile_height() - height).abs() < 0.1);
            #[allow(clippy::cast_precision_loss, reason = "a few columns")]
            let width = ui.get_grid_tile_width() * columns as f32;
            assert!((width - 862.0).abs() < 0.5, "{width}");
        }
        // The narrowest results: large tiles shrink rather than disappear.
        ui.set_preview_visible(true);
        crate::preview::headless_window(560, 580);
        draw(&ui);
        assert_eq!(ui.get_grid_columns(), 1);
        assert!(ui.get_grid_tile_width() < 272.0);
    }

    #[test]
    fn only_tiles_in_view_exist_in_a_huge_result() {
        let (ui, commands) = grid(100_000, 2);
        let _ = commands.try_iter().count();
        let tiles =
            |ui: &crate::AppWindow| (ui.get_grid_first_visible(), ui.get_grid_end_visible());
        assert_eq!(tiles(&ui), (0, 16));
        assert_eq!(press(&ui, KeyCode::End), 99_999);
        assert!(in_view(&ui, 99_999));
        let (first, end) = tiles(&ui);
        assert!(end == 100_000 && end - first <= 16, "{first}..{end}");
        // Only the last pages were asked for on the way.
        let fetched: Vec<_> = commands.try_iter().collect();
        assert!(fetched.contains(&Command::Fetch(390)), "{fetched:?}");
        assert!(fetched.len() <= 3, "{fetched:?}");
        assert_eq!(press(&ui, KeyCode::Home), 0);
        assert_eq!(tiles(&ui), (0, 16));
    }

    #[test]
    fn keys_move_in_two_dimensions_and_scroll_the_tile_into_view() {
        // Four columns; the last row holds 40 and 41.
        let (ui, _commands) = grid(42, 2);
        for (code, expected) in [
            (KeyCode::LeftArrow, 0),
            (KeyCode::UpArrow, 0),
            (KeyCode::RightArrow, 1),
            (KeyCode::DownArrow, 5),
            (KeyCode::RightArrow, 6),
            (KeyCode::RightArrow, 7),
            // On to the next row, and back.
            (KeyCode::RightArrow, 8),
            (KeyCode::LeftArrow, 7),
            (KeyCode::DownArrow, 11),
            (KeyCode::UpArrow, 7),
            // Two rows fit.
            (KeyCode::PageDown, 15),
            (KeyCode::PageUp, 7),
            (KeyCode::PageUp, 3),
            (KeyCode::PageUp, 3),
            (KeyCode::End, 41),
            (KeyCode::RightArrow, 41),
            (KeyCode::DownArrow, 41),
            (KeyCode::PageDown, 41),
            (KeyCode::UpArrow, 37),
            (KeyCode::RightArrow, 38),
            // Nothing is below 38 but the end of the short row.
            (KeyCode::DownArrow, 41),
            (KeyCode::PageUp, 33),
            (KeyCode::PageDown, 41),
            (KeyCode::Home, 0),
        ] {
            assert_eq!(press(&ui, code), expected, "{code:?}");
            assert!(
                in_view(&ui, expected),
                "{code:?} left {expected} out of view"
            );
        }
        // A key without a selection starts at the first tile.
        ui.invoke_select_row(-1);
        draw(&ui);
        assert_eq!(press(&ui, KeyCode::UpArrow), -1);
        assert_eq!(press(&ui, KeyCode::RightArrow), 0);

        // The search field keeps Left and Right, but not Up and Down.
        ui.invoke_focus_search();
        assert_eq!(press(&ui, KeyCode::RightArrow), 0);
        assert_eq!(press(&ui, KeyCode::DownArrow), 4);

        // And the list still has one dimension.
        ui.invoke_toggle_view();
        assert_eq!(ui.get_view_mode(), 0);
        draw(&ui);
        assert_eq!(press(&ui, KeyCode::DownArrow), 5);
        assert_eq!(press(&ui, KeyCode::RightArrow), 5);
        ui.invoke_toggle_view();
        assert_eq!(ui.get_view_mode(), 2);
    }

    #[test]
    fn clicks_ranges_menu_open_and_rename_work_on_tiles() {
        let (ui, _commands) = grid(42, 2);
        let actions = Rc::new(RefCell::new(Vec::new()));
        let log = actions.clone();
        ui.on_action(move |action| log.borrow_mut().push(action.to_string()));
        let shift = SharedString::from(KeyCode::Shift);
        let window = ui.window();
        click(&ui, 5, PointerEventButton::Left);
        assert_eq!((ui.get_selected(), ui.get_selection_anchor()), (5, -1));
        assert_eq!(press(&ui, KeyCode::Return), 5);

        // Shift extends the range by clicks and in both directions by keys.
        window.dispatch_event(WindowEvent::KeyPressed {
            text: shift.clone(),
        });
        click(&ui, 7, PointerEventButton::Left);
        assert_eq!((ui.get_selected(), ui.get_selection_anchor()), (7, 5));
        press(&ui, KeyCode::DownArrow);
        press(&ui, KeyCode::LeftArrow);
        assert_eq!((ui.get_selected(), ui.get_selection_anchor()), (10, 5));
        window.dispatch_event(WindowEvent::KeyReleased { text: shift });

        // The menu keeps the range it is opened on, and drops another.
        click(&ui, 6, PointerEventButton::Right);
        assert!(ui.get_context_menu_open());
        assert_eq!((ui.get_selected(), ui.get_selection_anchor()), (10, 5));
        press(&ui, KeyCode::Escape);
        assert!(!ui.get_context_menu_open());
        click(&ui, 4, PointerEventButton::Right);
        assert_eq!((ui.get_selected(), ui.get_selection_anchor()), (4, -1));
        press(&ui, KeyCode::Escape);
        press(&ui, KeyCode::F2);
        press(&ui, KeyCode::Delete);
        assert_eq!(*actions.borrow(), ["open", "rename", "delete"]);

        // Keys edit the name instead of moving the selection.
        let renamed = Rc::new(RefCell::new(String::new()));
        let name = renamed.clone();
        ui.on_rename_commit(move |text| *name.borrow_mut() = text.to_string());
        ui.set_rename_path("/pics/4.png".into());
        ui.invoke_begin_rename(4, "4.png".into(), 1);
        draw(&ui);
        window.dispatch_event(WindowEvent::KeyPressed { text: "x".into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: "x".into() });
        assert_eq!(press(&ui, KeyCode::RightArrow), 4);
        press(&ui, KeyCode::Return);
        assert_eq!(*renamed.borrow(), "x.png");
        press(&ui, KeyCode::Escape);
        assert_eq!(ui.get_rename_row(), -1);
    }

    fn hold_shift(ui: &crate::AppWindow, run: impl FnOnce()) {
        let text = SharedString::from(KeyCode::Shift);
        let window = ui.window();
        window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        run();
        window.dispatch_event(WindowEvent::KeyReleased { text });
    }

    #[test]
    fn keys_do_not_move_the_selection_under_an_open_menu() {
        // Thumbnails, and the list with rows of 28 px.
        for mode in [2, 0] {
            let (ui, _commands) = grid(42, 2);
            let actions = Rc::new(RefCell::new(Vec::new()));
            let log = actions.clone();
            ui.on_action(move |action| log.borrow_mut().push(action.to_string()));
            ui.invoke_set_view(mode);
            draw(&ui);
            let open_menu = |index: i32| {
                if mode > 0 {
                    return click(&ui, index, PointerEventButton::Right);
                }
                #[allow(clippy::cast_precision_loss, reason = "a few rows")]
                let y = ui.get_grid_top() + (index as f32 + 0.5) * 28.0;
                let position = LogicalPosition::new(300.0, y);
                let button = PointerEventButton::Right;
                for event in [
                    WindowEvent::PointerPressed { position, button },
                    WindowEvent::PointerReleased { position, button },
                ] {
                    ui.window().dispatch_event(event);
                }
            };
            for (first, last) in [(5, 5), (5, 7)] {
                ui.invoke_select_row(first);
                draw(&ui);
                if last > first {
                    ui.set_selection_anchor(first);
                    ui.set_selected(last);
                }
                open_menu(6.min(last));
                draw(&ui);
                let selection = || (ui.get_selection_anchor(), ui.get_selected());
                let before = selection();
                assert_eq!(before, (if last > first { first } else { -1 }, last));
                for code in [
                    KeyCode::DownArrow,
                    KeyCode::UpArrow,
                    KeyCode::RightArrow,
                    KeyCode::LeftArrow,
                    KeyCode::End,
                    KeyCode::Home,
                    KeyCode::PageDown,
                    KeyCode::PageUp,
                ] {
                    press(&ui, code);
                    assert_eq!(selection(), before, "{code:?} in view {mode}");
                    hold_shift(&ui, || {
                        press(&ui, code);
                    });
                    assert_eq!(selection(), before, "Shift+{code:?} in view {mode}");
                    assert!(ui.get_context_menu_open(), "{code:?} in view {mode}");
                }
                // The keys work again once the menu is closed.
                press(&ui, KeyCode::Escape);
                assert!(!ui.get_context_menu_open());
                assert_ne!(press(&ui, KeyCode::DownArrow), last, "view {mode}");
            }
            assert!(actions.borrow().is_empty());
        }
    }

    #[test]
    fn every_highlighted_result_is_announced_as_selected() {
        let (ui, _commands) = grid(42, 2);
        for mode in [2, 0] {
            ui.invoke_set_view(mode);
            ui.invoke_select_row(3);
            draw(&ui);
            assert_eq!(announced(&ui), ["3.png"], "view {mode}");
            hold_shift(&ui, || {
                press(&ui, KeyCode::DownArrow);
            });
            let last = ui.get_selected();
            assert!(last > 3);
            let names: Vec<_> = (3..=last).map(|row| format!("{row}.png")).collect();
            assert_eq!(announced(&ui), names, "view {mode}");
            ui.invoke_select_row(-1);
            draw(&ui);
            assert!(announced(&ui).is_empty(), "view {mode}");
        }
    }

    /// Assert that all of the field for the new name is within the results.
    fn assert_editor_in_view(ui: &crate::AppWindow, when: &str) {
        use slint_items::{AccessibleRole, AccessibleStringProperty as Property};
        let name = Some(ui.get_rename_name());
        let items = accessible_items(ui);
        let editor = items.iter().find(|item| {
            item.accessible_role() == AccessibleRole::TextInput
                && item.accessible_string_property(Property::Value) == name
        });
        let editor = editor.unwrap_or_else(|| panic!("no editor {when}"));
        let place = editor.geometry();
        let top = editor.map_to_window(place.origin).y;
        let results = ui.get_grid_top();
        assert!(place.size.height > 10.0, "{when}: {place:?}");
        assert!(
            top >= results && top + place.size.height <= results + ui.get_grid_visible_height(),
            "{when}: {top} + {} in {results} + {}",
            place.size.height,
            ui.get_grid_visible_height()
        );
    }

    #[test]
    fn renaming_shows_the_name_field_in_the_lowest_window() {
        let (ui, _commands) = grid(42, 3);
        let rename = |index: i32| {
            ui.set_rename_path(format!("/pics/{index}.png").into());
            let stem = index.to_string();
            let end = i32::try_from(stem.len()).unwrap();
            ui.invoke_begin_rename(index, format!("{stem}.png").into(), end);
            draw(&ui);
        };
        let resize = |height| {
            crate::preview::headless_window(900, height);
            draw(&ui);
        };
        resize(322);
        assert!(ui.get_grid_visible_height() < ui.get_grid_tile_height());
        for index in [0, 4, 41] {
            // The view starts at the top of the tile, without its name.
            ui.invoke_select_row(index);
            draw(&ui);
            rename(index);
            assert_editor_in_view(&ui, &format!("renaming {index}"));
            // What is typed changes the field on screen.
            let shot = || ui.window().take_snapshot().unwrap();
            let before = shot();
            let text = SharedString::from("W");
            ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
            draw(&ui);
            assert_eq!(ui.get_rename_name(), "W.png");
            assert_ne!(before.as_bytes(), shot().as_bytes(), "tile {index}");
            press(&ui, KeyCode::Escape);
            assert_eq!(ui.get_rename_row(), -1);
        }

        // Also when the window shrinks or gets narrower meanwhile.
        resize(580);
        ui.invoke_select_row(4);
        draw(&ui);
        rename(4);
        assert_editor_in_view(&ui, "before resizing");
        resize(322);
        assert_editor_in_view(&ui, "after lowering the window");
        crate::preview::headless_window(560, 322);
        draw(&ui);
        assert_editor_in_view(&ui, "after narrowing the window");
        // And when a refresh of the results moves the file.
        ui.set_rename_row(30);
        draw(&ui);
        assert_editor_in_view(&ui, "after the file moved");
        assert_eq!(ui.get_rename_name(), "4.png");
    }

    #[test]
    fn another_tile_size_or_width_keeps_the_place() {
        let (ui, _commands) = grid(250, 2);
        ui.invoke_select_row(150);
        draw(&ui);
        for mode in [1, 3, 2, 0, 3, 1] {
            ui.invoke_set_view(mode);
            draw(&ui);
            assert_eq!(ui.get_selected(), 150);
            assert!(mode == 0 || in_view(&ui, 150), "view {mode}");
        }
        for width in [560, 1200, 900] {
            crate::preview::headless_window(width, 580);
            draw(&ui);
            assert!(in_view(&ui, 150), "{width} px wide");
        }
        // Without a selection in view, the first tile in view stays.
        ui.invoke_set_view(2);
        draw(&ui);
        for _ in 0..10 {
            ui.window().dispatch_event(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(300.0, 300.0),
                delta_x: 0.0,
                delta_y: 400.0,
            });
        }
        draw(&ui);
        let first = ui.get_grid_first_visible();
        assert!(first > 0 && !in_view(&ui, 150), "{first}");
        ui.invoke_set_view(1);
        draw(&ui);
        let columns = ui.get_grid_columns();
        assert_eq!(ui.get_grid_first_visible(), first / columns * columns);
    }
}
