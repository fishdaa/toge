//! Compact hash tables for the index: a fast integer hasher, the path → ID
//! table and the deduplicated parent-directory table.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

/// The `FxHash` mixing function (as used by rustc): one rotate, xor and
/// multiply per word. Much cheaper than `SipHash` for integer keys that come
/// from the index itself rather than from an adversary.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct FxHasher {
    hash: u64,
}

const FX_SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_SEED);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().expect("8-byte chunk")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut word = [0_u8; 8];
            word[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.add(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.add(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.add(value as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub(crate) type FxHashMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

/// Bytes a `hashbrown` table with `capacity` occupies: one slot of
/// `slot_size` plus one control byte per bucket.
pub(crate) fn hash_table_bytes(capacity: usize, slot_size: usize) -> usize {
    if capacity == 0 {
        return 0;
    }
    let buckets = if capacity < 8 {
        (capacity + 1).next_power_of_two()
    } else {
        (capacity * 8 / 7).next_power_of_two()
    };
    buckets * (slot_size + 1) + 16
}

/// Path → entry ID, as an open-addressing (linear probing) table of
/// `(hash tag, id)` pairs. Entries' paths are not stored here: a probe whose
/// tag matches asks the caller to compare the real path, so distinct paths
/// with equal hashes still resolve correctly. Eight bytes per slot at up to
/// 75% load, against 16 + 1 for a `HashMap<u64, u32>` at up to 87.5%.
#[derive(Debug, Clone, Default)]
pub(crate) struct PathTable {
    slots: Vec<u64>,
    len: usize,
}

const EMPTY: u64 = u64::MAX;

#[inline]
#[allow(
    clippy::cast_possible_truncation,
    reason = "a slot packs the tag in its high 32 bits"
)]
fn tag_of(slot: u64) -> u32 {
    (slot >> 32) as u32
}

#[inline]
#[allow(
    clippy::cast_possible_truncation,
    reason = "a slot packs the ID in its low 32 bits"
)]
fn id_of(slot: u64) -> u32 {
    slot as u32
}

#[inline]
fn pack(tag: u32, id: u32) -> u64 {
    (u64::from(tag) << 32) | u64::from(id)
}

/// Fold a 64-bit path hash into the table's 32-bit tag.
#[inline]
#[allow(
    clippy::cast_possible_truncation,
    reason = "folding keeps the low 32 bits on purpose"
)]
pub(crate) fn path_tag(hash: u64) -> u32 {
    (hash ^ (hash >> 32)) as u32
}

impl PathTable {
    #[inline]
    fn home(&self, tag: u32) -> usize {
        // Multiply-shift maps the tag onto any table size, not just powers of two.
        ((u64::from(tag) * self.slots.len() as u64) >> 32) as usize
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.slots.capacity() * size_of::<u64>()
    }

    /// The slot holding an ID with `tag` for which `matches` holds.
    #[inline]
    pub(crate) fn find(&self, tag: u32, mut matches: impl FnMut(u32) -> bool) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mut slot = self.home(tag);
        loop {
            let value = self.slots[slot];
            if value == EMPTY {
                return None;
            }
            if tag_of(value) == tag && matches(id_of(value)) {
                return Some(slot);
            }
            slot += 1;
            if slot == self.slots.len() {
                slot = 0;
            }
        }
    }

    pub(crate) fn id_at(&self, slot: usize) -> u32 {
        id_of(self.slots[slot])
    }

    pub(crate) fn set_id(&mut self, slot: usize, id: u32) {
        self.slots[slot] = pack(tag_of(self.slots[slot]), id);
    }

    /// Add `id` under `tag`. The caller has checked the path is not present.
    pub(crate) fn insert(&mut self, tag: u32, id: u32) {
        if (self.len + 1) * 4 > self.slots.len() * 3 {
            let target = (self.slots.len() + self.slots.len() / 2).max(self.len * 4 / 3 + 2);
            self.resize(target.max(16));
        }
        self.place(pack(tag, id));
        self.len += 1;
    }

    fn place(&mut self, value: u64) {
        let mut slot = self.home(tag_of(value));
        while self.slots[slot] != EMPTY {
            slot += 1;
            if slot == self.slots.len() {
                slot = 0;
            }
        }
        self.slots[slot] = value;
    }

    /// Remove the pair in `slot`, shifting later pairs of its probe run back
    /// so no tombstones are needed.
    pub(crate) fn remove_at(&mut self, slot: usize) {
        let size = self.slots.len();
        let mut hole = slot;
        let mut next = slot;
        loop {
            next = if next + 1 == size { 0 } else { next + 1 };
            let value = self.slots[next];
            if value == EMPTY {
                break;
            }
            let home = self.home(tag_of(value));
            // `value` may fill the hole if the hole lies on its probe path.
            let to_hole = (hole + size - home) % size;
            let to_next = (next + size - home) % size;
            if to_hole <= to_next {
                self.slots[hole] = value;
                hole = next;
            }
        }
        self.slots[hole] = EMPTY;
        self.len -= 1;
    }

    fn resize(&mut self, size: usize) {
        let old = std::mem::replace(&mut self.slots, vec![EMPTY; size]);
        for value in old {
            if value != EMPTY {
                self.place(value);
            }
        }
    }

    /// Shrink to the smallest table that keeps the load at or below 75%.
    pub(crate) fn shrink_to_fit(&mut self) {
        let size = if self.len == 0 {
            0
        } else {
            (self.len * 4 / 3 + 2).max(16)
        };
        if size < self.slots.len() {
            self.resize(size);
        }
    }
}

/// Deduplicated parent directories: every entry refers to its parent by ID
/// instead of repeating the parent's path. Slots are reference counted and
/// reused once their last entry is removed.
#[derive(Debug, Clone, Default)]
pub(crate) struct Dirs {
    paths: Vec<Box<str>>,
    refs: Vec<u32>,
    free: Vec<u32>,
    lookup: FxHashMap<u64, u32>,
}

impl Dirs {
    #[inline]
    pub(crate) fn get(&self, id: u32) -> &str {
        &self.paths[id as usize]
    }

    pub(crate) fn slot_count(&self) -> usize {
        self.paths.len()
    }

    pub(crate) fn live_paths(&self) -> impl Iterator<Item = &str> {
        self.paths
            .iter()
            .zip(&self.refs)
            .filter_map(|(path, &refs)| (refs > 0).then_some(path.as_ref()))
    }

    /// The ID for `dir`, adding a reference to it, and whether the ID was
    /// newly assigned (a new or reused slot).
    pub(crate) fn intern(&mut self, dir: &str) -> (u32, bool) {
        let hash = super::fnv1a_64(dir.as_bytes());
        if let Some(&id) = self.lookup.get(&hash)
            && *self.paths[id as usize] == *dir
        {
            self.refs[id as usize] += 1;
            return (id, false);
        }
        let id = if let Some(id) = self.free.pop() {
            self.paths[id as usize] = dir.into();
            self.refs[id as usize] = 1;
            id
        } else {
            let id = u32::try_from(self.paths.len()).expect("fewer than u32::MAX directories");
            super::push_index_value(&mut self.paths, dir.into());
            super::push_index_value(&mut self.refs, 1);
            id
        };
        // On the (unlikely) 64-bit hash collision the first directory keeps
        // the lookup slot; the second is simply not deduplicated.
        self.lookup.entry(hash).or_insert(id);
        (id, true)
    }

    /// Drop one reference to `id`, freeing the slot after the last one.
    pub(crate) fn release(&mut self, id: u32) {
        let refs = &mut self.refs[id as usize];
        *refs -= 1;
        if *refs == 0 {
            let path = std::mem::take(&mut self.paths[id as usize]);
            let hash = super::fnv1a_64(path.as_bytes());
            if self.lookup.get(&hash) == Some(&id) {
                self.lookup.remove(&hash);
            }
            self.free.push(id);
        }
    }

    pub(crate) fn shrink_to_fit(&mut self) {
        // Trailing free slots can be dropped without renumbering anything.
        while self.refs.last() == Some(&0) {
            self.paths.pop();
            self.refs.pop();
        }
        let live = self.paths.len();
        self.free.retain(|&id| (id as usize) < live);
        self.paths.shrink_to_fit();
        self.refs.shrink_to_fit();
        self.free.shrink_to_fit();
        self.lookup.shrink_to_fit();
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        self.paths.capacity() * size_of::<Box<str>>()
            + self.paths.iter().map(|path| path.len()).sum::<usize>()
            + self.refs.capacity() * size_of::<u32>()
            + self.free.capacity() * size_of::<u32>()
            + hash_table_bytes(self.lookup.capacity(), size_of::<(u64, u32)>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_table_resolves_colliding_tags_and_survives_removals() {
        let mut table = PathTable::default();
        // Many IDs share a handful of tags, forcing long probe runs.
        for id in 0..2_000 {
            table.insert(id % 7, id);
        }
        assert_eq!(table.len(), 2_000);
        for id in (0..2_000).step_by(3) {
            let slot = table.find(id % 7, |candidate| candidate == id).unwrap();
            table.remove_at(slot);
        }
        for id in 0..2_000 {
            let found = table.find(id % 7, |candidate| candidate == id);
            assert_eq!(found.is_some(), id % 3 != 0, "id {id}");
        }
        table.shrink_to_fit();
        for id in 0..2_000 {
            let found = table.find(id % 7, |candidate| candidate == id);
            assert_eq!(found.is_some(), id % 3 != 0, "id {id} after shrink");
        }
        let slot = table.find(1, |candidate| candidate == 1).unwrap();
        table.set_id(slot, 9_999);
        assert_eq!(table.id_at(slot), 9_999);
        assert!(table.find(1, |candidate| candidate == 9_999).is_some());
    }

    #[test]
    fn dirs_are_shared_and_freed_after_the_last_reference() {
        let mut dirs = Dirs::default();
        let (a, new) = dirs.intern("/home/a");
        assert!(new);
        assert_eq!(dirs.intern("/home/a"), (a, false));
        let (b, _) = dirs.intern("/home/b");
        assert_ne!(a, b);
        dirs.release(a);
        assert_eq!(dirs.get(a), "/home/a");
        dirs.release(a);
        // The freed slot is reused for the next new directory.
        assert_eq!(dirs.intern("/home/c"), (a, true));
        assert_eq!(dirs.get(a), "/home/c");
        assert_eq!(dirs.intern("/home/b"), (b, false));
    }
}
