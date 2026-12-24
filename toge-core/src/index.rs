//! Core in-memory index.
//!
//! Entries are stored compactly: each keeps the ID of its parent directory in
//! a deduplicated directory table and its filename in one shared byte arena,
//! so no entry owns a heap allocation and a directory's path is stored once
//! however many entries it holds. Trigram posting lists are delta-compressed
//! (see [`posting`]) and paths are found through an ID-only hash table.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Deref;

use memchr::{memchr_iter, memchr2};

mod posting;
mod table;

use posting::{Cursor, Posting};
pub(crate) use table::FxHashMap;
use table::{Dirs, PathTable, hash_table_bytes, path_tag};

/// `Entry::parent` of a path that has no `/`.
const NO_PARENT: u32 = u32::MAX;

/// An entry's stored record: where its name lives, its parent directory and
/// its metadata. Read paths and names through [`EntryRef`] (from
/// [`Index::entry`]), which dereferences to this record for the metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    parent: u32,
    name_start: u32,
    name_len: u32,
    /// Extension start relative to the name (0: no extension).
    ext_rel: u16,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    pub created: i64,
    pub accessed: i64,
}

/// `(size, modified, created, accessed)` as read from the filesystem.
pub type Metadata = (u64, i64, i64, i64);

impl Entry {
    pub fn metadata(&self) -> Metadata {
        (self.size, self.modified, self.created, self.accessed)
    }

    pub fn set_metadata(&mut self, (size, modified, created, accessed): Metadata) {
        self.size = size;
        self.modified = modified;
        self.created = created;
        self.accessed = accessed;
    }
}

/// An entry of an [`Index`]: its record plus access to its name and path.
#[derive(Debug, Clone, Copy)]
pub struct EntryRef<'a> {
    index: &'a Index,
    id: u32,
    entry: &'a Entry,
}

impl Deref for EntryRef<'_> {
    type Target = Entry;

    fn deref(&self) -> &Entry {
        self.entry
    }
}

impl<'a> EntryRef<'a> {
    /// The filename portion of the path.
    #[inline]
    pub fn name(&self) -> &'a str {
        self.index.name_of(self.entry)
    }

    /// The extension (without dot), or an empty string if none.
    pub fn extension(&self) -> &'a str {
        let name = self.name();
        let ext = self.entry.ext_rel as usize;
        if ext > 0 && ext < name.len() {
            &name[ext..]
        } else {
            ""
        }
    }

    /// The text before the last `/` of the path, or `None` without a `/`.
    #[inline]
    pub fn parent(&self) -> Option<&'a str> {
        (self.entry.parent != NO_PARENT).then(|| self.index.dirs.get(self.entry.parent))
    }

    /// Identifies the parent directory within this index while it is
    /// unchanged: entries with equal parent text share it.
    #[inline]
    pub fn parent_id(&self) -> Option<u32> {
        (self.entry.parent != NO_PARENT).then_some(self.entry.parent)
    }

    /// The entry's share of a size total over several entries. Folder totals
    /// (see [`Index::set_folder_sizes`]) do not count: their files may be among
    /// the entries too.
    pub fn summed_size(&self) -> u64 {
        if self.entry.is_dir && self.index.has_folder_sizes() {
            0
        } else {
            self.entry.size
        }
    }

    /// When a live filesystem change to the entry was last observed (see
    /// [`Index::record_change`]), in Unix seconds.
    #[inline]
    pub fn recent_change(&self) -> Option<i64> {
        self.index.recent_change(self.id)
    }

    /// How often the entry was opened (see [`Index::set_run_counts`]).
    #[inline]
    pub fn run_count(&self) -> u32 {
        self.index.run_count(self.id)
    }

    /// The index this entry belongs to.
    pub fn index(&self) -> &'a Index {
        self.index
    }

    /// The path as `[parent, separator, name]`; the separator is empty for
    /// paths without a `/`.
    #[inline]
    pub fn path_parts(&self) -> [&'a str; 3] {
        match self.parent() {
            Some(parent) => [parent, "/", self.name()],
            None => ["", "", self.name()],
        }
    }

    pub fn path(&self) -> String {
        let mut path = String::with_capacity(self.path_len());
        self.write_path(&mut path);
        path
    }

    /// Replace `out` with the path, reusing its allocation.
    pub fn write_path(&self, out: &mut String) {
        out.clear();
        for part in self.path_parts() {
            out.push_str(part);
        }
    }

    pub fn path_len(&self) -> usize {
        self.path_parts().iter().map(|part| part.len()).sum()
    }

    /// Byte offset of the name within the path.
    pub fn name_offset(&self) -> usize {
        self.path_len() - self.name().len()
    }

    /// Byte offset of the extension within the path, or 0 without one.
    pub(crate) fn ext_offset(&self) -> usize {
        match self.entry.ext_rel {
            0 => 0,
            ext => self.name_offset() + usize::from(ext),
        }
    }

    pub fn path_eq(&self, path: &str) -> bool {
        let [parent, separator, name] = self.path_parts();
        path.len() == parent.len() + separator.len() + name.len()
            && path.ends_with(name)
            && path.starts_with(parent)
            && path[parent.len()..].starts_with(separator)
    }

    pub fn path_starts_with(&self, prefix: &str) -> bool {
        let mut rest = prefix.as_bytes();
        for part in self.path_parts() {
            let part = part.as_bytes();
            let shared = rest.len().min(part.len());
            if part[..shared] != rest[..shared] {
                return false;
            }
            rest = &rest[shared..];
        }
        rest.is_empty()
    }

    /// Compare paths bytewise, as `self.path().cmp(&other.path())` would.
    pub fn path_cmp(&self, other: &EntryRef<'_>) -> Ordering {
        cmp_parts(&self.path_parts(), &other.path_parts())
    }

    /// FNV-1a hash of the path, as [`Index`] keys it.
    pub fn path_hash(&self) -> u64 {
        self.path_parts().iter().fold(fnv1a_64(&[]), |hash, part| {
            fnv1a_extend(hash, part.as_bytes())
        })
    }

    pub(crate) fn is_char_boundary(&self, offset: usize) -> bool {
        let mut offset = offset;
        for part in self.path_parts() {
            if offset <= part.len() {
                return part.is_char_boundary(offset);
            }
            offset -= part.len();
        }
        false
    }
}

/// Compare the concatenations of `a` and `b` without building them.
pub fn cmp_parts(a: &[&str], b: &[&str]) -> Ordering {
    let (mut a_part, mut a_pos, mut b_part, mut b_pos) = (0, 0, 0, 0);
    loop {
        while a_part < a.len() && a_pos == a[a_part].len() {
            a_part += 1;
            a_pos = 0;
        }
        while b_part < b.len() && b_pos == b[b_part].len() {
            b_part += 1;
            b_pos = 0;
        }
        match (a_part < a.len(), b_part < b.len()) {
            (false, false) => return Ordering::Equal,
            (false, true) => return Ordering::Less,
            (true, false) => return Ordering::Greater,
            (true, true) => {}
        }
        let left = &a[a_part].as_bytes()[a_pos..];
        let right = &b[b_part].as_bytes()[b_pos..];
        let shared = left.len().min(right.len());
        match left[..shared].cmp(&right[..shared]) {
            Ordering::Equal => {
                a_pos += shared;
                b_pos += shared;
            }
            unequal => return unequal,
        }
    }
}

pub(crate) fn fnv1a_64(data: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    fnv1a_extend(FNV_OFFSET, data)
}

pub(crate) fn fnv1a_extend(mut hash: u64, data: &[u8]) -> u64 {
    const FNV_PRIME: u64 = 0x000_0100_0000_01b3;
    for &b in data {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

/// Lowercase a string and return the byte vector (used at insert/rebuild time only).
#[inline]
pub(crate) fn lowered_bytes(s: &str) -> Vec<u8> {
    s.to_lowercase().into_bytes()
}

/// Pack 3 ASCII bytes into a u32 trigram key.
#[inline]
pub(crate) fn pack_trigram(a: u8, b: u8, c: u8) -> u32 {
    u32::from(a) << 16 | u32::from(b) << 8 | u32::from(c)
}

/// Extract trigram keys from a lowercased byte slice.
#[inline]
pub(crate) fn extract_trigrams(name_lower: &[u8]) -> Vec<u32> {
    if name_lower.len() < 3 {
        return Vec::new();
    }
    let mut trigrams = Vec::with_capacity(name_lower.len() - 2);
    for i in 0..name_lower.len() - 2 {
        trigrams.push(pack_trigram(
            name_lower[i],
            name_lower[i + 1],
            name_lower[i + 2],
        ));
    }
    trigrams
}

#[inline]
pub(crate) fn unique_trigrams(name_lower: &[u8]) -> Vec<u32> {
    let mut trigrams = extract_trigrams(name_lower);
    trigrams.sort_unstable();
    trigrams.dedup();
    trigrams
}

/// Longest name whose lowered bytes and trigram keys fit the scratch buffers
/// of [`with_name_keys`]; longer or non-ASCII names take the heap path.
const SCRATCH_NAME_LEN: usize = 256;

/// Call `f` with the sorted, unique trigram keys of `name` (lowercased) and the
/// first lowercased byte. Typical (short, ASCII) names are processed in stack
/// scratch buffers, so indexing an entry does not allocate for them.
pub(crate) fn with_name_keys<R>(name: &str, f: impl FnOnce(&[u32], Option<u8>) -> R) -> R {
    if !name.is_ascii() || name.len() > SCRATCH_NAME_LEN {
        let lowered = lowered_bytes(name);
        return f(&unique_trigrams(&lowered), lowered.first().copied());
    }
    let mut lowered = [0_u8; SCRATCH_NAME_LEN];
    let lowered = &mut lowered[..name.len()];
    lowered.copy_from_slice(name.as_bytes());
    lowered.make_ascii_lowercase();

    let mut keys = [0_u32; SCRATCH_NAME_LEN];
    let count = lowered.len().saturating_sub(2);
    for (key, window) in keys.iter_mut().zip(lowered.windows(3)) {
        *key = pack_trigram(window[0], window[1], window[2]);
    }
    let keys = &mut keys[..count];
    keys.sort_unstable();
    let mut unique = 0;
    for read in 0..keys.len() {
        if read == 0 || keys[read] != keys[unique - 1] {
            keys[unique] = keys[read];
            unique += 1;
        }
    }
    f(&keys[..unique], lowered.first().copied())
}

/// First index at or after `from` whose value is `>= target` (or `list.len()`),
/// found by exponential then binary search so skipping `n` elements costs
/// `O(log n)`. `list` must be sorted ascending.
#[inline]
fn gallop(list: &[u32], from: usize, target: u32) -> usize {
    if from >= list.len() || list[from] >= target {
        return from;
    }
    // Invariant: list[low] < target.
    let mut low = from;
    let mut step = 1;
    let mut high = from + 1;
    while high < list.len() && list[high] < target {
        low = high;
        step <<= 1;
        high = low.saturating_add(step);
    }
    let high = high.min(list.len());
    low + 1 + list[low + 1..high].partition_point(|&value| value < target)
}

/// Intersect sorted trigram posting lists, starting with the smallest list.
/// Returns entries appearing in all lists, sorted ascending.
///
/// Each list is advanced by galloping to the other lists' current candidate,
/// so intersecting a rare trigram with a huge common one costs
/// `O(rare * log(common))` rather than a scan of the common list.
pub(crate) fn intersect_trigram_lists(
    trigrams: &FxHashMap<u32, Posting>,
    keys: &[u32],
) -> Vec<u32> {
    if keys.is_empty() {
        return Vec::new();
    }

    let mut lists = Vec::<&Posting>::with_capacity(keys.len());
    for key in keys {
        let Some(list) = trigrams.get(key) else {
            return Vec::new();
        };
        lists.push(list);
    }
    lists.sort_unstable_by_key(|list| list.len());

    if lists.len() == 1 {
        return lists[0].to_vec();
    }
    let mut cursors: Vec<Cursor<'_>> = lists.iter().map(|list| list.cursor()).collect();
    let Some(first) = cursors[0].seek(0) else {
        return Vec::new();
    };

    // Leapfrog join: visit the lists in turn, moving each to the first value
    // >= the candidate. A larger value becomes the new candidate; once every
    // list in a row holds the candidate, it is in the intersection.
    let mut result = Vec::new();
    let mut candidate = first;
    let mut agreeing = 0;
    let count = cursors.len();
    'outer: for turn in (0..count).cycle() {
        let Some(value) = cursors[turn].seek(candidate) else {
            break 'outer;
        };
        if value == candidate {
            agreeing += 1;
        } else {
            candidate = value;
            agreeing = 1;
        }
        if agreeing == count {
            result.push(candidate);
            let Some(next) = candidate.checked_add(1) else {
                break;
            };
            candidate = next;
            agreeing = 0;
        }
    }

    result
}

/// Zero-allocation case-insensitive substring check.
/// `needle_lower` must already be lowercased; `haystack` is lowercased byte-by-byte during comparison.
/// ASCII inputs jump between candidate positions with a vectorised search for
/// the needle's first byte in either case.
#[inline]
pub(crate) fn contains_ignore_case(haystack: &str, needle_lower: &[u8]) -> bool {
    let Some((&first, rest)) = needle_lower.split_first() else {
        return true;
    };
    if !haystack.is_ascii() || !needle_lower.is_ascii() {
        let needle = std::str::from_utf8(needle_lower).unwrap_or_default();
        return haystack.to_lowercase().contains(needle);
    }
    let hb = haystack.as_bytes();
    if needle_lower.len() > hb.len() {
        return false;
    }
    let upper = first.to_ascii_uppercase();
    // A match must start early enough for the whole needle to fit.
    let last_start = hb.len() - needle_lower.len();
    let mut pos = 0;
    while pos <= last_start {
        let Some(offset) = memchr2(first, upper, &hb[pos..=last_start]) else {
            return false;
        };
        let start = pos + offset;
        if hb[start + 1..start + needle_lower.len()]
            .iter()
            .zip(rest)
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
        {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Zero-allocation case-insensitive prefix check.
#[inline]
pub(crate) fn starts_with_ignore_case(haystack: &str, prefix_lower: &[u8]) -> bool {
    if !haystack.is_ascii() || !prefix_lower.is_ascii() {
        let prefix = std::str::from_utf8(prefix_lower).unwrap_or_default();
        return haystack.to_lowercase().starts_with(prefix);
    }
    let hb = haystack.as_bytes();
    hb.len() >= prefix_lower.len()
        && hb
            .iter()
            .zip(prefix_lower)
            .all(|(&a, &b)| a.to_ascii_lowercase() == b)
}

/// Grow index vectors by at most 25% (or a few elements for small lists),
/// rather than doubling a large compacted index on the next watcher insert.
pub(crate) fn push_index_value<T>(values: &mut Vec<T>, value: T) {
    if values.len() == values.capacity() {
        values.reserve_exact((values.len() / 4).max(4));
    }
    values.push(value);
}

/// Source of [`Index::dirs_version`] values, unique across every index in
/// the process.
static NEXT_DIRS_VERSION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Names are compacted once removed names take this many bytes and more
/// than half the arena.
const NAME_GARBAGE_MIN: usize = 64 * 1024;

/// Tiered search index.
#[derive(Debug, Clone, Default)]
pub struct Index {
    pub(crate) records: Vec<Entry>,
    /// Every entry's name, back to back. Removed names stay until
    /// [`Index::compact`] or enough of them pile up.
    names: String,
    name_garbage: usize,
    dirs: Dirs,
    dirs_version: u64,
    pub(crate) by_ext: FxHashMap<String, Vec<u32>>,
    paths: PathTable,
    pub(crate) trigrams: FxHashMap<u32, Posting>,
    /// Bumped whenever existing IDs may refer to different entries (removal
    /// swaps the last entry into the freed slot, or the index is replaced).
    pub(crate) epoch: u64,
    /// Bumped whenever the set of entries changes.
    pub(crate) revision: u64,
    /// Bumped whenever an existing entry's size or timestamps change, so
    /// results that filter or sort by metadata can refresh. Name and path
    /// orders ignore it.
    pub(crate) metadata_revision: u64,
    /// Recent removals as `(removed_id, moved_from_id)`: record `i` moved the
    /// index from epoch `removal_base + i` to the next. Lets ID-keyed caches
    /// renumber in place instead of rebuilding.
    pub(crate) removals: Vec<(u32, u32)>,
    pub(crate) removal_base: u64,
    /// `Some` while directory sizes are the totals of the files below them (see
    /// [`Index::set_folder_sizes`]). Holds the totals of directories that
    /// contain entries but are not entries themselves, such as the indexed
    /// roots, in case they become entries.
    folder_totals: Option<FxHashMap<String, u64>>,
    /// Entry ID to the Unix time of its last observed live change. Holds only
    /// entries that changed, and is not saved with the index.
    recent_changes: FxHashMap<u32, i64>,
    /// How often paths were opened, by path hash, whether indexed or not, so
    /// that an entry that comes back is counted again.
    run_history: FxHashMap<u64, u32>,
    /// The counts of `run_history` by entry ID.
    run_counts: FxHashMap<u32, u32>,
    /// Bumped whenever `recent_changes` or `run_history` changes.
    activity_revision: u64,
}

/// Converts a position in the index to its entry ID.
///
/// [`Index::insert_with_metadata`] refuses to grow an index to `u32::MAX`
/// entries, so every position and the entry count itself fit in a `u32`.
pub fn entry_id(position: usize) -> u32 {
    u32::try_from(position).expect("an index holds fewer than u32::MAX entries")
}

/// Removal records kept for [`Index::removals_since`]; older caches rebuild.
const REMOVAL_LOG_LIMIT: usize = 1 << 16;

/// Split `path` at its last `/` into `(parent, name, name_start)`.
fn split_path(path: &str) -> (Option<&str>, &str, usize) {
    match path.rfind('/') {
        Some(slash) => (Some(&path[..slash]), &path[slash + 1..], slash + 1),
        None => (None, path, 0),
    }
}

impl Index {
    pub fn new() -> Self {
        Self::default()
    }

    fn entry_count_u32(&self) -> u32 {
        entry_id(self.records.len())
    }

    /// Counter that changes whenever previously returned IDs may be stale.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Counter that changes whenever an entry is added or removed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Counter that changes whenever an existing entry's size or timestamps
    /// change through [`Index::insert_with_metadata`].
    pub fn metadata_revision(&self) -> u64 {
        self.metadata_revision
    }

    /// Counter that changes whenever a live change or a run count is recorded.
    pub fn activity_revision(&self) -> u64 {
        self.activity_revision
    }

    /// Remember that a live change to entry `id` was observed at `unix_secs`.
    pub fn record_change(&mut self, id: u32, unix_secs: i64) {
        if (id as usize) < self.records.len() {
            self.recent_changes.insert(id, unix_secs);
            self.activity_revision += 1;
        }
    }

    /// When a live change to entry `id` was last observed.
    #[inline]
    pub fn recent_change(&self, id: u32) -> Option<i64> {
        if self.recent_changes.is_empty() {
            return None;
        }
        self.recent_changes.get(&id).copied()
    }

    /// Entries with an observed live change, in index order.
    pub fn changed_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.recent_changes.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// The observed changes at and below `path`, as the rest of the entry's path
    /// after it and the time. Looks only at entries that changed.
    pub fn changes_under(&self, path: &str) -> Vec<(String, i64)> {
        if let Some(id) = self.id_by_path(path)
            && !self.entry(id).is_dir
        {
            let time = self.recent_change(id);
            return time.map(|time| (String::new(), time)).into_iter().collect();
        }
        self.recent_changes
            .iter()
            .filter_map(|(&id, &time)| {
                let entry = self.entry(id);
                if !entry.path_starts_with(path) {
                    return None;
                }
                let rest = entry.path().split_off(path.len());
                (rest.is_empty() || rest.starts_with('/')).then_some((rest, time))
            })
            .collect()
    }

    /// Replace all run counts with those of `counts`, given by path. Paths need
    /// not be indexed: they count once they are.
    pub fn set_run_counts<'a>(&mut self, counts: impl IntoIterator<Item = (&'a str, u32)>) {
        self.run_history = counts
            .into_iter()
            .filter(|&(_, count)| count > 0)
            .map(|(path, count)| (fnv1a_64(path.as_bytes()), count))
            .collect();
        self.resolve_run_counts();
        self.activity_revision += 1;
    }

    /// Look up which entries the run history is about.
    fn resolve_run_counts(&mut self) {
        self.run_counts = self
            .run_history
            .iter()
            .filter_map(|(&hash, &count)| {
                let slot = self
                    .paths
                    .find(path_tag(hash), |id| self.entry(id).path_hash() == hash)?;
                Some((self.paths.id_at(slot), count))
            })
            .collect();
    }

    /// How often entry `id` was opened.
    #[inline]
    pub fn run_count(&self, id: u32) -> u32 {
        if self.run_counts.is_empty() {
            return 0;
        }
        self.run_counts.get(&id).copied().unwrap_or(0)
    }

    /// Entries that were opened at least once, in index order.
    pub fn run_ids(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self.run_counts.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Identifies the meaning of every [`EntryRef::parent_id`]: while it is
    /// unchanged, a parent ID keeps naming the same directory text. Distinct
    /// indexes never share a non-zero version.
    pub fn dirs_version(&self) -> u64 {
        self.dirs_version
    }

    /// Upper bound (exclusive) of [`EntryRef::parent_id`] values.
    pub fn dir_slots(&self) -> usize {
        self.dirs.slot_count()
    }

    /// Deduplicated directory paths currently represented in the index.
    ///
    /// Includes both indexed directory entries (including empty directories)
    /// and any active parent directories not stored as standalone entries.
    pub fn dir_paths(&self) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        for entry in self.iter() {
            if entry.is_dir {
                out.push(std::path::PathBuf::from(entry.path()));
            }
        }
        for dir in self.dirs.live_paths() {
            if !dir.is_empty() && self.id_by_path(dir).is_none() {
                out.push(std::path::PathBuf::from(dir));
            }
        }
        out
    }

    /// Mark this index as the replacement of `previous`, invalidating IDs
    /// handed out by it. Observed changes and run counts carry over.
    pub fn succeed(&mut self, previous: &Index) {
        self.epoch = previous.epoch.max(self.epoch) + 1;
        self.revision = previous.revision.max(self.revision) + 1;
        self.metadata_revision = previous.metadata_revision.max(self.metadata_revision) + 1;
        self.removals.clear();
        self.removal_base = self.epoch;
        for (&id, &time) in &previous.recent_changes {
            if let Some(id) = self.id_by_path(&previous.entry(id).path()) {
                let newest = self.recent_changes.entry(id).or_insert(time);
                *newest = time.max(*newest);
            }
        }
        self.run_history.clone_from(&previous.run_history);
        self.resolve_run_counts();
        self.activity_revision = previous.activity_revision.max(self.activity_revision) + 1;
    }

    /// The removals that took this index from `epoch` to the current one, as
    /// `(removed_id, moved_from_id)` in order, or `None` if they are no longer
    /// known (the index was replaced, or too much has changed since).
    pub fn removals_since(&self, epoch: u64) -> Option<&[(u32, u32)]> {
        let start = epoch.checked_sub(self.removal_base)?;
        let start = usize::try_from(start).ok()?;
        self.removals.get(start..)
    }

    /// Where `removals` (see [`Index::removals_since`]) moved the IDs of the
    /// first `count` entries: `Some(new_id)` for a moved entry, `None` for a
    /// removed one. IDs missing from the map still refer to the same entry.
    pub fn renumbering(removals: &[(u32, u32)], count: u32) -> HashMap<u32, Option<u32>> {
        // Which original ID currently occupies a slot, for slots touched so far.
        let mut owner: HashMap<u32, Option<u32>> = HashMap::new();
        let mut remap: HashMap<u32, Option<u32>> = HashMap::new();
        let owner_of = |owner: &HashMap<u32, Option<u32>>, slot: u32| {
            owner
                .get(&slot)
                .copied()
                .unwrap_or((slot < count).then_some(slot))
        };
        for &(removed, moved_from) in removals {
            if let Some(original) = owner_of(&owner, removed) {
                remap.insert(original, None);
            }
            if removed != moved_from {
                let moved = owner_of(&owner, moved_from);
                owner.insert(removed, moved);
                if let Some(original) = moved {
                    remap.insert(original, Some(removed));
                }
            }
            owner.insert(moved_from, None);
        }
        remap
    }

    #[inline]
    fn name_of(&self, entry: &Entry) -> &str {
        let start = entry.name_start as usize;
        &self.names[start..start + entry.name_len as usize]
    }

    /// The entry with `id`. Panics if there is none, like slice indexing.
    #[inline]
    pub fn entry(&self, id: u32) -> EntryRef<'_> {
        EntryRef {
            index: self,
            id,
            entry: &self.records[id as usize],
        }
    }

    pub fn get(&self, id: u32) -> Option<EntryRef<'_>> {
        self.records.get(id as usize).map(|entry| EntryRef {
            index: self,
            id,
            entry,
        })
    }

    /// View `entry`, a copy of the record of entry `id` (for example with
    /// fresher metadata), with access to its name and path.
    pub fn view<'a>(&'a self, id: u32, entry: &'a Entry) -> EntryRef<'a> {
        EntryRef {
            index: self,
            id,
            entry,
        }
    }

    /// Every entry, in ID order.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = EntryRef<'_>> + '_ {
        self.records
            .iter()
            .enumerate()
            .map(move |(id, entry)| EntryRef {
                index: self,
                id: entry_id(id),
                entry,
            })
    }

    fn find_slot(&self, path: &str, path_hash: u64) -> Option<usize> {
        self.paths
            .find(path_tag(path_hash), |id| self.entry(id).path_eq(path))
    }

    /// Insert or update `path`, returning its entry ID. See
    /// [`Index::insert_with_metadata`] for when this returns `None`.
    pub fn insert(&mut self, path: &str, is_dir: bool) -> Option<u32> {
        self.insert_with_metadata(path, is_dir, 0, 0, 0, 0)
    }

    /// Insert or update `path` with its metadata, returning its entry ID.
    ///
    /// Returns `None`, leaving the index unchanged, when the path cannot be
    /// stored: its filename or extension starts past byte `u16::MAX` (the
    /// saved index format keeps those offsets as `u16`), or the index already
    /// holds `u32::MAX - 1` entries and has no ID left to hand out.
    pub fn insert_with_metadata(
        &mut self,
        path: &str,
        is_dir: bool,
        size: u64,
        modified: i64,
        created: i64,
        accessed: i64,
    ) -> Option<u32> {
        let mut metadata = (size, modified, created, accessed);
        let path_hash = fnv1a_64(path.as_bytes());
        let existing = self
            .find_slot(path, path_hash)
            .map(|slot| self.paths.id_at(slot));
        if let Some(id) = existing {
            let totals = self.folder_totals.is_some();
            let entry = &mut self.records[id as usize];
            if entry.is_dir == is_dir {
                let old_size = entry.size;
                if totals && is_dir {
                    metadata.0 = old_size;
                }
                if entry.metadata() != metadata {
                    self.metadata_revision += 1;
                }
                entry.set_metadata(metadata);
                if totals && metadata.0 != old_size {
                    self.add_to_folders(split_path(path).0, size.wrapping_sub(old_size));
                }
                return Some(id);
            }
        }
        if !Self::storable(path, is_dir) || self.entry_count_u32() == u32::MAX {
            return None;
        }
        if existing.is_some() {
            self.remove(path);
        }
        let id = self.append(path, path_hash, is_dir, metadata, true)?;
        self.revision += 1;
        if let Some(totals) = &mut self.folder_totals {
            if is_dir {
                self.records[id as usize].size = totals.remove(path).unwrap_or(0);
            } else {
                self.add_to_folders(split_path(path).0, size);
            }
        }
        Some(id)
    }

    /// Whether `path`'s name and extension offsets fit the saved format.
    pub(crate) fn storable(path: &str, is_dir: bool) -> bool {
        let (_, name, name_start) = split_path(path);
        let ext_start = if is_dir {
            0
        } else {
            name.rfind('.').map_or(0, |dot| name_start + dot + 1)
        };
        u16::try_from(name_start).is_ok()
            && u16::try_from(ext_start).is_ok()
            && u32::try_from(name.len()).is_ok()
    }

    /// Add a new entry for `path` (known to be absent and storable), indexing
    /// its extension only when `index_ext`.
    pub(crate) fn append(
        &mut self,
        path: &str,
        path_hash: u64,
        is_dir: bool,
        metadata: Metadata,
        index_ext: bool,
    ) -> Option<u32> {
        let (parent, name, _) = split_path(path);
        if u32::try_from(self.names.len() + name.len()).is_err() {
            self.compact_names();
            if u32::try_from(self.names.len() + name.len()).is_err() {
                return None;
            }
        }
        let ext_rel = if is_dir {
            0
        } else {
            name.rfind('.').map_or(0, |dot| dot + 1)
        };
        let id = self.entry_count_u32();
        let parent = parent.map_or(NO_PARENT, |dir| self.intern_dir(dir));
        let name_start = self.push_name(name);
        let mut entry = Entry {
            parent,
            name_start,
            name_len: u32::try_from(name.len()).ok()?,
            ext_rel: u16::try_from(ext_rel).ok()?,
            is_dir,
            size: 0,
            modified: 0,
            created: 0,
            accessed: 0,
        };
        entry.set_metadata(metadata);
        push_index_value(&mut self.records, entry);
        self.paths.insert(path_tag(path_hash), id);
        if !self.run_history.is_empty()
            && let Some(&count) = self.run_history.get(&path_hash)
        {
            self.run_counts.insert(id, count);
        }

        if index_ext && !is_dir {
            let ext = if ext_rel > 0 { &name[ext_rel..] } else { "" };
            self.push_ext(ext, id);
        }

        // Insert into the trigram index from stack scratch buffers.
        let trigrams = &mut self.trigrams;
        with_name_keys(name, |keys, _| {
            for &trigram in keys {
                trigrams.entry(trigram).or_default().push(id);
            }
        });
        Some(id)
    }

    /// Turn a freshly appended (non-directory) entry into a directory,
    /// dropping its extension. Used while loading, before extensions are
    /// indexed.
    pub(crate) fn mark_dir(&mut self, id: u32) {
        let entry = &mut self.records[id as usize];
        entry.is_dir = true;
        entry.ext_rel = 0;
    }

    fn intern_dir(&mut self, dir: &str) -> u32 {
        let (id, new_slot) = self.dirs.intern(dir);
        if new_slot {
            // A new or reused slot changes what its ID means.
            self.bump_dirs_version();
        }
        id
    }

    fn bump_dirs_version(&mut self) {
        self.dirs_version = NEXT_DIRS_VERSION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn push_name(&mut self, name: &str) -> u32 {
        if self.names.capacity() - self.names.len() < name.len() {
            self.names
                .reserve_exact((self.names.len() / 4).max(name.len()).max(64));
        }
        let start = u32::try_from(self.names.len()).expect("checked by the caller");
        self.names.push_str(name);
        start
    }

    /// Rewrite the name arena without removed names.
    fn compact_names(&mut self) {
        let mut names = String::with_capacity(self.names.len() - self.name_garbage);
        for entry in &mut self.records {
            let start = entry.name_start as usize;
            let new_start = u32::try_from(names.len()).expect("live names fit the arena");
            names.push_str(&self.names[start..start + entry.name_len as usize]);
            entry.name_start = new_start;
        }
        self.names = names;
        self.name_garbage = 0;
    }

    /// Append `id` to the lowercased-extension bucket, allocating the bucket
    /// key only the first time an extension is seen.
    fn push_ext(&mut self, ext: &str, id: u32) {
        let mut buffer = [0_u8; 32];
        let lowered = if ext.is_ascii() && ext.len() <= buffer.len() {
            let buffer = &mut buffer[..ext.len()];
            buffer.copy_from_slice(ext.as_bytes());
            buffer.make_ascii_lowercase();
            std::str::from_utf8(buffer).ok()
        } else {
            None
        };
        if let Some(list) = lowered.and_then(|key| self.by_ext.get_mut(key)) {
            push_index_value(list, id);
        } else {
            let key = lowered.map_or_else(|| ext.to_lowercase(), str::to_owned);
            push_index_value(self.by_ext.entry(key).or_default(), id);
        }
    }

    pub fn remove(&mut self, path: &str) -> bool {
        let path_hash = fnv1a_64(path.as_bytes());
        let Some(slot) = self.find_slot(path, path_hash) else {
            return false;
        };
        let id = self.paths.id_at(slot);
        self.paths.remove_at(slot);

        if self.removal_base + self.removals.len() as u64 != self.epoch {
            self.removals.clear();
            self.removal_base = self.epoch;
        }
        if self.removals.len() >= REMOVAL_LOG_LIMIT {
            self.removals.drain(..REMOVAL_LOG_LIMIT / 2);
            self.removal_base += (REMOVAL_LOG_LIMIT / 2) as u64;
        }
        self.removals.push((id, self.entry_count_u32() - 1));
        self.epoch += 1;
        self.revision += 1;

        let entry = self.records[id as usize];
        self.unindex_name(&entry, |list| {
            list.remove(id);
        });
        if !entry.is_dir
            && let Some(list) = self
                .by_ext
                .get_mut(&self.view(id, &entry).extension().to_lowercase())
            && let Ok(pos) = list.binary_search(&id)
        {
            list.remove(pos);
        }
        if entry.parent != NO_PARENT {
            self.dirs.release(entry.parent);
        }
        self.name_garbage += entry.name_len as usize;

        let old_last_id = self.entry_count_u32() - 1;
        self.records.swap_remove(id as usize);
        swap_remove_key(&mut self.recent_changes, id, old_last_id);
        swap_remove_key(&mut self.run_counts, id, old_last_id);

        if id != old_last_id {
            let moved = self.records[id as usize];
            let moved_hash = self.view(id, &moved).path_hash();
            let slot = self
                .paths
                .find(path_tag(moved_hash), |candidate| candidate == old_last_id)
                .expect("every entry is in the path table");
            self.paths.set_id(slot, id);
            self.unindex_name(&moved, |list| list.replace(old_last_id, id));
            if !moved.is_dir {
                let ext = self.view(id, &moved).extension().to_lowercase();
                if let Some(list) = self.by_ext.get_mut(&ext) {
                    replace_sorted_id(list, old_last_id, id);
                }
            }
        }

        if self.name_garbage >= NAME_GARBAGE_MIN && self.name_garbage * 2 > self.names.len() {
            self.compact_names();
        }
        if let Some(totals) = &mut self.folder_totals {
            if !entry.is_dir {
                self.add_to_folders(split_path(path).0, entry.size.wrapping_neg());
            } else if entry.size != 0 {
                // Its contents are still indexed, at least for now.
                totals.insert(path.to_owned(), entry.size);
            }
        }
        true
    }

    /// Whether directory sizes are the totals of the files below them.
    pub fn has_folder_sizes(&self) -> bool {
        self.folder_totals.is_some()
    }

    /// Start or stop keeping every directory's size equal to the total size of
    /// the indexed files below it, at any depth. Turning it on computes all
    /// totals; from then on each change to a file adjusts the directories above
    /// it, and a size passed in for a directory is ignored. It is off in a new
    /// or loaded index, and bulk builds are faster when it is turned on after.
    /// Turning it off leaves the last totals until directories are updated.
    pub fn set_folder_sizes(&mut self, enabled: bool) {
        if !enabled {
            self.folder_totals = None;
            return;
        }
        self.folder_totals = Some(FxHashMap::default());
        // Files of one directory share all their ancestors, so add them once.
        let mut direct = vec![0_u64; self.dirs.slot_count()];
        for entry in &mut self.records {
            if entry.is_dir {
                entry.size = 0;
            } else if entry.parent != NO_PARENT {
                let total = &mut direct[entry.parent as usize];
                *total = total.wrapping_add(entry.size);
            }
        }
        for (dir, total) in (0..).zip(direct) {
            if total != 0 {
                let dir = self.dirs.get(dir).to_owned();
                self.add_to_folders(Some(&dir), total);
            }
        }
        self.metadata_revision += 1;
    }

    /// Add `delta` to the total of `dir` and every directory above it. Totals
    /// wrap, so subtracting is adding the negated size.
    fn add_to_folders(&mut self, dir: Option<&str>, delta: u64) {
        let Some(dir) = dir.filter(|_| delta != 0) else {
            return;
        };
        let bytes = dir.as_bytes();
        let mut hash = fnv1a_64(&[]);
        let mut hashed = 0;
        for end in memchr_iter(b'/', bytes).chain([bytes.len()]) {
            hash = fnv1a_extend(hash, &bytes[hashed..end]);
            hashed = end;
            let folder = &dir[..end];
            if folder.is_empty() {
                continue;
            }
            let id = self
                .find_slot(folder, hash)
                .map(|slot| self.paths.id_at(slot) as usize)
                .filter(|&id| self.records[id].is_dir);
            if let Some(id) = id {
                let size = &mut self.records[id].size;
                *size = size.wrapping_add(delta);
            } else if let Some(totals) = &mut self.folder_totals {
                let total = totals.entry(folder.to_owned()).or_default();
                *total = total.wrapping_add(delta);
                if *total == 0 {
                    totals.remove(folder);
                }
            }
        }
    }

    /// Apply `edit` to the posting list of every trigram of `entry`'s name.
    fn unindex_name(&mut self, entry: &Entry, mut edit: impl FnMut(&mut Posting)) {
        let start = entry.name_start as usize;
        let name = &self.names[start..start + entry.name_len as usize];
        let trigrams = &mut self.trigrams;
        with_name_keys(name, |keys, _| {
            for trigram in keys {
                if let Some(list) = trigrams.get_mut(trigram) {
                    edit(list);
                }
            }
        });
    }

    pub fn update_metadata(&mut self, path: &str) -> bool {
        match self.id_by_path(path) {
            Some(id) => self.update_metadata_by_id(id),
            None => false,
        }
    }

    /// Read an entry's metadata from the filesystem, keeping the stored value
    /// of any field that cannot be read. `None` for an unknown ID.
    pub fn read_metadata(&self, id: u32) -> Option<Metadata> {
        let entry = self.get(id)?;
        let (mut size, mut modified, mut created, mut accessed) = entry.metadata();
        let seconds = |time: std::io::Result<std::time::SystemTime>| {
            time.ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_secs().cast_signed())
        };
        if let Ok(metadata) = std::fs::metadata(entry.path()) {
            // A folder total is not something the filesystem can tell.
            if !(self.has_folder_sizes() && entry.is_dir) {
                size = metadata.len();
            }
            modified = seconds(metadata.modified()).unwrap_or(modified);
            created = seconds(metadata.created()).unwrap_or(created);
            accessed = seconds(metadata.accessed()).unwrap_or(accessed);
        }
        Some((size, modified, created, accessed))
    }

    /// Store metadata read by [`Index::read_metadata`]. Like
    /// [`Index::update_metadata_by_id`], this is a cache refresh and does not
    /// bump [`Index::metadata_revision`].
    pub fn set_metadata_by_id(&mut self, id: u32, metadata: Metadata) -> bool {
        let Some(entry) = self.records.get_mut(id as usize) else {
            return false;
        };
        let old = *entry;
        entry.set_metadata(metadata);
        if self.folder_totals.is_some() && metadata.0 != old.size {
            if old.is_dir {
                entry.size = old.size;
            } else {
                let parent = self.entry(id).parent().map(str::to_owned);
                self.add_to_folders(parent.as_deref(), metadata.0.wrapping_sub(old.size));
            }
        }
        true
    }

    /// Refresh an entry's metadata from the filesystem.
    pub fn update_metadata_by_id(&mut self, id: u32) -> bool {
        match self.read_metadata(id) {
            Some(metadata) => self.set_metadata_by_id(id, metadata),
            None => false,
        }
    }

    pub fn search_substring(&self, text: &str) -> Vec<u32> {
        self.search_substrings(&[text])
    }

    /// IDs whose name contains every one of `texts` (case-insensitively), in
    /// index order. All needles' trigrams are intersected together, so a rare
    /// needle narrows the candidates that a common one would otherwise leave.
    pub fn search_substrings(&self, texts: &[&str]) -> Vec<u32> {
        let needles: Vec<String> = texts
            .iter()
            .filter(|text| !text.is_empty())
            .map(|text| text.to_lowercase())
            .collect();
        if needles.is_empty() {
            return (0..self.entry_count_u32()).collect();
        }
        let matches_all = |id: u32| {
            let name = self.name_of(&self.records[id as usize]);
            needles
                .iter()
                .all(|needle| contains_ignore_case(name, needle.as_bytes()))
        };

        let mut keys: Vec<u32> = Vec::new();
        for needle in needles.iter().filter(|needle| needle.len() >= 3) {
            keys.extend(extract_trigrams(needle.as_bytes()));
        }
        if keys.is_empty() {
            return (0..self.entry_count_u32())
                .filter(|&id| matches_all(id))
                .collect();
        }
        keys.sort_unstable();
        keys.dedup();
        let mut candidates = intersect_trigram_lists(&self.trigrams, &keys);
        candidates.retain(|&id| matches_all(id));
        candidates
    }

    /// IDs whose name starts with `prefix` (case-insensitively), in index
    /// order. Prefixes of three bytes or more only check the entries of their
    /// rarest trigram: the prefix check rejects the rest as cheaply as
    /// intersecting further lists would.
    pub fn search_prefix(&self, prefix: &str) -> Vec<u32> {
        let prefix_lower = prefix.to_lowercase();
        let prefix_bytes = prefix_lower.as_bytes();
        let starts = |id: &u32| {
            starts_with_ignore_case(self.name_of(&self.records[*id as usize]), prefix_bytes)
        };
        if prefix_bytes.len() >= 3 {
            let mut rarest: Option<&Posting> = None;
            for key in extract_trigrams(prefix_bytes) {
                let Some(list) = self.trigrams.get(&key) else {
                    return Vec::new();
                };
                if rarest.is_none_or(|rarest| list.len() < rarest.len()) {
                    rarest = Some(list);
                }
            }
            let mut candidates = rarest.map(Posting::to_vec).unwrap_or_default();
            candidates.retain(starts);
            candidates
        } else {
            (0..self.entry_count_u32()).filter(starts).collect()
        }
    }

    pub fn get_path(&self, id: u32) -> Option<String> {
        self.get(id).map(|entry| entry.path())
    }

    pub fn count(&self) -> usize {
        self.records.len()
    }

    /// Release spare capacity after a bulk build or reconciliation.
    /// Search IDs and ordering are unchanged; subsequent inserts remain supported.
    pub fn compact(&mut self) {
        self.records.shrink_to_fit();
        if self.name_garbage > 0 {
            self.compact_names();
        }
        self.names.shrink_to_fit();
        self.dirs.shrink_to_fit();
        self.by_ext.retain(|_, ids| !ids.is_empty());
        self.trigrams.retain(|_, ids| !ids.is_empty());
        for ids in self.by_ext.values_mut() {
            ids.shrink_to_fit();
        }
        for list in self.trigrams.values_mut() {
            list.shrink_to_fit();
        }
        self.by_ext.shrink_to_fit();
        self.trigrams.shrink_to_fit();
        self.paths.shrink_to_fit();
        self.removals.shrink_to_fit();
        self.recent_changes.shrink_to_fit();
        self.run_counts.shrink_to_fit();
    }

    /// Allocated index storage in bytes: records, the name arena, the
    /// directory table, the path table, the extension and trigram maps
    /// (including hash-table control bytes) and their posting lists, with
    /// spare capacity. Allocator bookkeeping is not included.
    pub fn metadata_size(&self) -> usize {
        self.records.capacity() * size_of::<Entry>()
            + self.names.capacity()
            + self.dirs.heap_bytes()
            + self.paths.heap_bytes()
            + hash_table_bytes(self.by_ext.capacity(), size_of::<(String, Vec<u32>)>())
            + self
                .by_ext
                .iter()
                .map(|(ext, ids)| ext.capacity() + ids.capacity() * size_of::<u32>())
                .sum::<usize>()
            + hash_table_bytes(self.trigrams.capacity(), size_of::<(u32, Posting)>())
            + self
                .trigrams
                .values()
                .map(Posting::heap_bytes)
                .sum::<usize>()
            + self.removals.capacity() * size_of::<(u32, u32)>()
            + hash_table_bytes(self.recent_changes.capacity(), size_of::<(u32, i64)>())
            + hash_table_bytes(self.run_history.capacity(), size_of::<(u64, u32)>())
            + hash_table_bytes(self.run_counts.capacity(), size_of::<(u32, u32)>())
            + self.folder_totals.as_ref().map_or(0, |totals| {
                hash_table_bytes(totals.capacity(), size_of::<(String, u64)>())
                    + totals.keys().map(String::capacity).sum::<usize>()
            })
    }

    /// Look up entries by extension (used by the matcher).
    pub fn by_extension(&self, ext: &str) -> Option<&[u32]> {
        self.by_ext
            .get(&ext.to_lowercase())
            .map(std::vec::Vec::as_slice)
    }

    /// Look up an entry id by full path.
    pub fn id_by_path(&self, path: &str) -> Option<u32> {
        self.find_slot(path, fnv1a_64(path.as_bytes()))
            .map(|slot| self.paths.id_at(slot))
    }

    /// Number of entries in the path table (equals [`Index::count`]).
    #[cfg(test)]
    pub(crate) fn path_table_len(&self) -> usize {
        self.paths.len()
    }
}

/// Mirror `swap_remove(id)` on a map keyed by entry ID, where `last` is the entry
/// that moves into the freed slot.
fn swap_remove_key<V>(map: &mut FxHashMap<u32, V>, id: u32, last: u32) {
    if map.is_empty() {
        return;
    }
    map.remove(&id);
    if let Some(value) = map.remove(&last) {
        map.insert(id, value);
    }
}

fn replace_sorted_id(list: &mut Vec<u32>, old_id: u32, new_id: u32) {
    if old_id == new_id {
        return;
    }
    if let Ok(pos) = list.binary_search(&old_id) {
        list.remove(pos);
        let insert_at = list.binary_search(&new_id).unwrap_or_else(|pos| pos);
        list.insert(insert_at, new_id);
    }
}

#[cfg(test)]
mod tests;
