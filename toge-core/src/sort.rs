//! Sorting utilities and fast-sort indexes.

use crate::index::{EntryRef, Index, cmp_parts, entry_id};
use std::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Path,
    Size,
    Modified,
    Created,
    Accessed,
    Extension,
    /// Last observed live change; entries without one count as oldest.
    RecentChange,
    /// How often the entry was opened.
    RunCount,
}

pub fn sort_ids(index: &Index, ids: &mut [u32], key: SortKey, ascending: bool) {
    match key {
        SortKey::Name => {
            let mut cached: Vec<(u32, &str)> =
                ids.iter().map(|&id| (id, index.entry(id).name())).collect();
            cached.sort_by(|a, b| cmp_str(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::Path => {
            let mut cached: Vec<(u32, [&str; 3])> = ids
                .iter()
                .map(|&id| (id, index.entry(id).path_parts()))
                .collect();
            cached.sort_by(|a, b| {
                let order = cmp_parts(&a.1, &b.1);
                if ascending { order } else { order.reverse() }
            });
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::Extension => {
            let mut cached: Vec<(u32, &str)> = ids
                .iter()
                .map(|&id| (id, index.entry(id).extension()))
                .collect();
            cached.sort_by(|a, b| cmp_str(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::Size => {
            let mut cached: Vec<(u32, u64)> =
                ids.iter().map(|&id| (id, index.entry(id).size)).collect();
            cached.sort_by(|a, b| cmp_u64(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::Modified => {
            let mut cached: Vec<(u32, i64)> = ids
                .iter()
                .map(|&id| (id, index.entry(id).modified))
                .collect();
            cached.sort_by(|a, b| cmp_i64(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::Created => {
            let mut cached: Vec<(u32, i64)> = ids
                .iter()
                .map(|&id| (id, index.entry(id).created))
                .collect();
            cached.sort_by(|a, b| cmp_i64(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::RecentChange => {
            let mut cached: Vec<(u32, i64)> = ids
                .iter()
                .map(|&id| (id, index.recent_change(id).unwrap_or(i64::MIN)))
                .collect();
            cached.sort_by(|a, b| cmp_i64(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::RunCount => {
            let mut cached: Vec<(u32, u64)> = ids
                .iter()
                .map(|&id| (id, u64::from(index.run_count(id))))
                .collect();
            cached.sort_by(|a, b| cmp_u64(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
        SortKey::Accessed => {
            let mut cached: Vec<(u32, i64)> = ids
                .iter()
                .map(|&id| (id, index.entry(id).accessed))
                .collect();
            cached.sort_by(|a, b| cmp_i64(a.1, b.1, ascending));
            for (i, &(id, _)) in cached.iter().enumerate() {
                ids[i] = id;
            }
        }
    }
}

/// A stale [`OrderCache`] is skipped for match sets of at most
/// 1/`DIRECT_SORT_DIVISOR` of the index.
const DIRECT_SORT_DIVISOR: usize = 32;

/// Name and path orders of the whole index, reused across queries. Sorting a
/// query's matches by a cached order is a rank lookup instead of a string sort,
/// which dominates query time for large result sets. The cache merges entries
/// added since it was built, replays recent removals, and rebuilds only when
/// the index was replaced or the removal log no longer reaches back far enough.
#[derive(Debug, Default)]
pub struct OrderCache {
    name: Option<CachedOrder>,
    path: Option<CachedOrder>,
}

#[derive(Debug)]
struct CachedOrder {
    epoch: u64,
    revision: u64,
    ascending: Ranked,
    /// Built on first use: descending keys, ties still in ascending ID order,
    /// matching the stable sort in [`sort_ids`].
    descending: Option<Ranked>,
}

#[derive(Debug)]
struct Ranked {
    /// Every entry ID in sort order.
    order: Vec<u32>,
    /// `rank[id]` is the position of `id` in `order`.
    rank: Vec<u32>,
}

impl Ranked {
    fn new(order: Vec<u32>) -> Self {
        let mut rank = vec![0u32; order.len()];
        for (position, &id) in order.iter().enumerate() {
            let position = entry_id(position);
            rank[id as usize] = position;
        }
        Self { order, rank }
    }

    fn sort(&self, ids: &mut [u32]) {
        // Large result sets: one pass over the cached order picks the matches.
        // Small ones: sort the matches by rank.
        if ids.len() > self.order.len() / 16 {
            let mut matched = vec![0u64; self.order.len().div_ceil(64)];
            for &id in ids.iter() {
                matched[id as usize / 64] |= 1 << (id % 64);
            }
            let hits = self
                .order
                .iter()
                .filter(|&&id| matched[id as usize / 64] & (1 << (id % 64)) != 0);
            for (slot, &id) in ids.iter_mut().zip(hits) {
                *slot = id;
            }
        } else {
            ids.sort_unstable_by_key(|&id| self.rank[id as usize]);
        }
    }
}

/// A sort key as text split into parts, compared as their concatenation
/// (a path is `[parent, "/", name]`), so no path is built to compare it.
type Key<'a> = [&'a str; 3];
type KeyFn = for<'a> fn(EntryRef<'a>) -> Key<'a>;

fn cmp_keys(a: &Key<'_>, b: &Key<'_>) -> Ordering {
    cmp_parts(a, b)
}

impl CachedOrder {
    fn build(index: &Index, key: KeyFn) -> Self {
        let mut keyed: Vec<(u64, u32, Key<'_>)> = index
            .iter()
            .enumerate()
            .map(|(id, entry)| {
                let text = key(entry);
                let mut prefix = [0u8; 8];
                let mut len = 0;
                for part in text {
                    let take = part.len().min(8 - len);
                    prefix[len..len + take].copy_from_slice(&part.as_bytes()[..take]);
                    len += take;
                }
                (u64::from_be_bytes(prefix), entry_id(id), text)
            })
            .collect();
        keyed.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| cmp_keys(&a.2, &b.2))
                .then(a.1.cmp(&b.1))
        });
        Self {
            epoch: index.epoch(),
            revision: index.revision(),
            ascending: Ranked::new(keyed.into_iter().map(|(_, id, _)| id).collect()),
            descending: None,
        }
    }

    /// Merge entries appended since the cache was built.
    fn extend(&mut self, index: &Index, key: KeyFn) {
        let mut added: Vec<u32> =
            (entry_id(self.ascending.order.len())..entry_id(index.count())).collect();
        let old = std::mem::take(&mut self.ascending.order);
        self.merge(index, key, &old, &mut added);
    }

    /// Merge `added` IDs into `old`, an order of every other current entry.
    fn merge(&mut self, index: &Index, key: KeyFn, old: &[u32], added: &mut [u32]) {
        let key_of = |id: u32| key(index.entry(id));
        added.sort_by(|&a, &b| cmp_keys(&key_of(a), &key_of(b)).then(a.cmp(&b)));
        let mut order = Vec::with_capacity(index.count());
        let mut copied = 0;
        for &id in added.iter() {
            let text = key_of(id);
            // Equal keys stay in ascending ID order.
            let at = copied
                + old[copied..].partition_point(|&existing| {
                    match cmp_keys(&key_of(existing), &text) {
                        Ordering::Less => true,
                        Ordering::Equal => existing < id,
                        Ordering::Greater => false,
                    }
                });
            order.extend_from_slice(&old[copied..at]);
            order.push(id);
            copied = at;
        }
        order.extend_from_slice(&old[copied..]);
        self.ascending = Ranked::new(order);
        self.descending = None;
        self.epoch = index.epoch();
        self.revision = index.revision();
    }

    /// Replay `removals` (see [`Index::removals_since`]) onto the cached order:
    /// drop removed IDs and renumber moved ones. Keys never change, so only
    /// ties involving a renumbered ID need reordering, instead of a full sort.
    fn renumber(&mut self, index: &Index, key: KeyFn, removals: &[(u32, u32)]) {
        let key_of = |id: u32| key(index.entry(id));
        // Cached ID -> its current ID, or None once removed.
        let remap = Index::renumbering(removals, entry_id(self.ascending.order.len()));
        let mut order: Vec<u32> = self
            .ascending
            .order
            .iter()
            .filter_map(|&id| remap.get(&id).copied().unwrap_or(Some(id)))
            .collect();

        let count = index.count();
        let mut moved = vec![false; count];
        for &id in remap.values().flatten() {
            moved[id as usize] = true;
        }
        let mut position = 0;
        while position < order.len() {
            if !moved[order[position] as usize] {
                position += 1;
                continue;
            }
            let text = key_of(order[position]);
            let mut start = position;
            while start > 0 && cmp_keys(&key_of(order[start - 1]), &text).is_eq() {
                start -= 1;
            }
            let mut end = position + 1;
            while end < order.len() && cmp_keys(&key_of(order[end]), &text).is_eq() {
                end += 1;
            }
            order[start..end].sort_unstable();
            position = end;
        }

        // Entries appended after the cache was built may have moved into
        // lower slots, so find them by absence rather than by ID range.
        let mut present = vec![false; count];
        for &id in &order {
            present[id as usize] = true;
        }
        let mut added: Vec<u32> = (0..entry_id(count))
            .filter(|&id| !present[id as usize])
            .collect();
        self.merge(index, key, &order, &mut added);
    }

    fn descending(&mut self, index: &Index, key: KeyFn) -> &Ranked {
        self.descending.get_or_insert_with(|| {
            // Reverse the keys, then restore ascending IDs within each tie run.
            let mut order: Vec<u32> = self.ascending.order.iter().rev().copied().collect();
            let mut start = 0;
            while start < order.len() {
                let text = key(index.entry(order[start]));
                let mut end = start + 1;
                while end < order.len() && cmp_keys(&key(index.entry(order[end])), &text).is_eq() {
                    end += 1;
                }
                order[start..end].reverse();
                start = end;
            }
            Ranked::new(order)
        })
    }
}

impl OrderCache {
    /// Sort `ids` (distinct entry IDs in ascending order) exactly like
    /// [`sort_ids`], using a cached whole-index order for name and path keys.
    pub fn sort(&mut self, index: &Index, ids: &mut [u32], key: SortKey, ascending: bool) {
        let (slot, key_fn): (_, KeyFn) = match key {
            SortKey::Name => (&mut self.name, |entry| [entry.name(), "", ""]),
            SortKey::Path => (&mut self.path, |entry| entry.path_parts()),
            _ => return sort_ids(index, ids, key, ascending),
        };
        // Bringing a stale order up to date costs time proportional to the
        // whole index, which a small match set does not repay while the index
        // keeps changing; sort those matches directly and leave the cache for
        // a larger query.
        let current = slot.as_ref().is_some_and(|cached| {
            cached.epoch == index.epoch() && cached.revision == index.revision()
        });
        if !current && ids.len() <= index.count() / DIRECT_SORT_DIVISOR {
            return sort_ids(index, ids, key, ascending);
        }
        match slot {
            Some(cached)
                if cached.epoch == index.epoch()
                    && cached.ascending.order.len() <= index.count() =>
            {
                if cached.revision != index.revision() {
                    cached.extend(index, key_fn);
                }
            }
            // Removals renumber IDs; patch the order rather than re-sorting
            // every entry while the caller holds the index.
            Some(cached) if let Some(removals) = index.removals_since(cached.epoch) => {
                cached.renumber(index, key_fn, removals);
            }
            _ => *slot = Some(CachedOrder::build(index, key_fn)),
        }
        let cached = slot.as_mut().unwrap();
        if ascending {
            cached.ascending.sort(ids);
        } else {
            cached.descending(index, key_fn).sort(ids);
        }
    }
}

#[inline]
fn cmp_str(a: &str, b: &str, ascending: bool) -> Ordering {
    if ascending { a.cmp(b) } else { b.cmp(a) }
}

#[inline]
fn cmp_u64(a: u64, b: u64, ascending: bool) -> Ordering {
    if ascending { a.cmp(&b) } else { b.cmp(&a) }
}

#[inline]
fn cmp_i64(a: i64, b: i64, ascending: bool) -> Ordering {
    if ascending { a.cmp(&b) } else { b.cmp(&a) }
}

#[cfg(test)]
mod tests;
