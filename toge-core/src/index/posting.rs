//! Sorted trigram posting lists, delta-compressed once they grow.
//!
//! Short lists stay as raw sorted IDs. Longer ones are split into blocks of
//! up to [`BLOCK_LEN`] IDs: each block keeps its first ID in a skip table and
//! the gaps to the following IDs as LEB128 varints. Consecutive IDs share a
//! trigram often, so most gaps take one byte instead of four. The skip table
//! lets an intersection gallop over whole blocks and decode only the block a
//! candidate falls in.

/// Lists with at most this many IDs are stored uncompressed.
const SMALL_MAX: usize = 16;
/// IDs per packed block. A block that grows past twice this is split.
const BLOCK_LEN: usize = 16;

#[derive(Debug, Clone)]
pub(crate) enum Posting {
    Small(Vec<u32>),
    Packed(Box<Packed>),
}

impl Default for Posting {
    fn default() -> Self {
        Self::Small(Vec::new())
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Packed {
    len: u32,
    /// Largest ID in the list.
    last: u32,
    /// IDs in the final block.
    last_block_len: u32,
    skips: Vec<Skip>,
    data: Vec<u8>,
}

#[derive(Debug, Clone, Copy)]
struct Skip {
    first: u32,
    /// Start of the block's gaps in `data`; the block ends where the next begins.
    offset: u32,
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "each byte takes the low 7 bits; the last is below 0x80"
)]
fn put_varint(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push((value & 0x7f) as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

#[inline]
fn get_varint(data: &[u8], pos: &mut usize) -> u32 {
    let byte = data[*pos];
    *pos += 1;
    if byte < 0x80 {
        return u32::from(byte);
    }
    let mut value = u32::from(byte & 0x7f);
    let mut shift = 7;
    loop {
        let byte = data[*pos];
        *pos += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return value;
        }
        shift += 7;
    }
}

fn offset_u32(offset: usize) -> u32 {
    u32::try_from(offset).expect("a posting list holds less than 4 GiB")
}

fn len_u32(len: usize) -> u32 {
    u32::try_from(len).expect("a posting list holds fewer than u32::MAX IDs")
}

/// Grow `bytes` by at most 25% (like `push_index_value`) so a large list does
/// not double on the next insert.
fn reserve_bytes(bytes: &mut Vec<u8>, additional: usize) {
    if bytes.capacity() - bytes.len() < additional {
        bytes.reserve_exact((bytes.len() / 4).max(additional).max(16));
    }
}

impl Packed {
    fn from_sorted(ids: &[u32]) -> Self {
        let mut packed = Self::default();
        packed.data.reserve_exact(ids.len());
        packed.skips.reserve_exact(ids.len().div_ceil(BLOCK_LEN));
        for &id in ids {
            packed.push(id);
        }
        packed
    }

    fn push(&mut self, id: u32) {
        if self.skips.is_empty() || self.last_block_len as usize >= BLOCK_LEN {
            if self.skips.len() == self.skips.capacity() {
                self.skips.reserve_exact((self.skips.len() / 4).max(4));
            }
            self.skips.push(Skip {
                first: id,
                offset: offset_u32(self.data.len()),
            });
            self.last_block_len = 1;
        } else {
            debug_assert!(id > self.last, "posting lists stay sorted");
            reserve_bytes(&mut self.data, 5);
            put_varint(&mut self.data, id - self.last);
            self.last_block_len += 1;
        }
        self.last = id;
        self.len += 1;
    }

    fn block_end(&self, block: usize) -> usize {
        self.skips
            .get(block + 1)
            .map_or(self.data.len(), |skip| skip.offset as usize)
    }

    fn decode_block(&self, block: usize, out: &mut Vec<u32>) {
        out.clear();
        let mut value = self.skips[block].first;
        out.push(value);
        let mut pos = self.skips[block].offset as usize;
        let end = self.block_end(block);
        while pos < end {
            value += get_varint(&self.data, &mut pos);
            out.push(value);
        }
    }

    /// The block whose range would hold `id` (the first block for IDs below
    /// every block's first ID).
    fn block_for(&self, id: u32) -> usize {
        self.skips
            .partition_point(|skip| skip.first <= id)
            .saturating_sub(1)
    }

    /// Replace block `block` with `ids` (sorted, possibly empty or longer than
    /// a block), keeping the skip table and tail bookkeeping consistent.
    fn rewrite_block(&mut self, block: usize, ids: &[u32]) {
        let start = self.skips[block].offset as usize;
        let end = self.block_end(block);
        let mut bytes = Vec::new();
        let mut skips = Vec::new();
        let chunk_len = if ids.len() > 2 * BLOCK_LEN {
            BLOCK_LEN
        } else {
            ids.len().max(1)
        };
        for chunk in ids.chunks(chunk_len) {
            skips.push(Skip {
                first: chunk[0],
                offset: offset_u32(start + bytes.len()),
            });
            for pair in chunk.windows(2) {
                put_varint(&mut bytes, pair[1] - pair[0]);
            }
        }
        let shift = bytes.len().cast_signed() - (end - start).cast_signed();
        self.data.splice(start..end, bytes);
        let added = skips.len();
        self.skips.splice(block..=block, skips);
        if shift != 0 {
            for skip in &mut self.skips[block + added..] {
                skip.offset = offset_u32((skip.offset as usize).wrapping_add_signed(shift));
            }
        }
        self.refresh_tail();
    }

    fn refresh_tail(&mut self) {
        let Some(last_block) = self.skips.len().checked_sub(1) else {
            self.last = 0;
            self.last_block_len = 0;
            return;
        };
        let mut ids = Vec::with_capacity(2 * BLOCK_LEN);
        self.decode_block(last_block, &mut ids);
        self.last = *ids.last().expect("a block holds at least one ID");
        self.last_block_len = len_u32(ids.len());
    }

    fn remove(&mut self, id: u32) -> bool {
        if self.len == 0 || id > self.last || id < self.skips[0].first {
            return false;
        }
        let block = self.block_for(id);
        let mut ids = Vec::with_capacity(2 * BLOCK_LEN);
        self.decode_block(block, &mut ids);
        let Ok(position) = ids.binary_search(&id) else {
            return false;
        };
        ids.remove(position);
        self.rewrite_block(block, &ids);
        self.len -= 1;
        true
    }

    fn insert(&mut self, id: u32) {
        if self.len == 0 || id > self.last {
            self.push(id);
            return;
        }
        let block = self.block_for(id);
        let mut ids = Vec::with_capacity(2 * BLOCK_LEN + 1);
        self.decode_block(block, &mut ids);
        let Err(position) = ids.binary_search(&id) else {
            return;
        };
        ids.insert(position, id);
        self.rewrite_block(block, &ids);
        self.len += 1;
    }

    fn to_vec(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.len as usize);
        let mut block = Vec::with_capacity(2 * BLOCK_LEN);
        for index in 0..self.skips.len() {
            self.decode_block(index, &mut block);
            out.extend_from_slice(&block);
        }
        out
    }
}

impl Posting {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Small(ids) => ids.len(),
            Self::Packed(packed) => packed.len as usize,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Append `id`, which must be larger than every ID in the list.
    pub(crate) fn push(&mut self, id: u32) {
        match self {
            Self::Small(ids) => {
                debug_assert!(ids.last().is_none_or(|&last| last < id));
                if ids.len() < SMALL_MAX {
                    if ids.len() == ids.capacity() {
                        ids.reserve_exact(ids.len().clamp(1, 4));
                    }
                    ids.push(id);
                } else {
                    let mut packed = Packed::from_sorted(ids);
                    packed.push(id);
                    *self = Self::Packed(Box::new(packed));
                }
            }
            Self::Packed(packed) => packed.push(id),
        }
    }

    /// Insert `id` at its sorted position (no-op when present).
    pub(crate) fn insert(&mut self, id: u32) {
        match self {
            Self::Small(ids) => {
                if let Err(position) = ids.binary_search(&id) {
                    if ids.len() < SMALL_MAX {
                        ids.insert(position, id);
                    } else {
                        let mut packed = Packed::from_sorted(ids);
                        packed.insert(id);
                        *self = Self::Packed(Box::new(packed));
                    }
                }
            }
            Self::Packed(packed) => packed.insert(id),
        }
    }

    pub(crate) fn remove(&mut self, id: u32) -> bool {
        match self {
            Self::Small(ids) => match ids.binary_search(&id) {
                Ok(position) => {
                    ids.remove(position);
                    true
                }
                Err(_) => false,
            },
            Self::Packed(packed) => packed.remove(id),
        }
    }

    /// Renumber `old_id` to `new_id`, keeping the list sorted.
    pub(crate) fn replace(&mut self, old_id: u32, new_id: u32) {
        if old_id != new_id && self.remove(old_id) {
            self.insert(new_id);
        }
    }

    pub(crate) fn to_vec(&self) -> Vec<u32> {
        match self {
            Self::Small(ids) => ids.clone(),
            Self::Packed(packed) => packed.to_vec(),
        }
    }

    pub(crate) fn cursor(&self) -> Cursor<'_> {
        match self {
            Self::Small(ids) => Cursor::Small { ids, pos: 0 },
            Self::Packed(packed) => {
                let mut cursor = PackedCursor {
                    packed,
                    block: 0,
                    pos: 0,
                    end: 0,
                    value: 0,
                };
                cursor.enter(0);
                Cursor::Packed(cursor)
            }
        }
    }

    /// Heap bytes owned by the list, including spare capacity.
    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::Small(ids) => ids.capacity() * size_of::<u32>(),
            Self::Packed(packed) => {
                size_of::<Packed>()
                    + packed.data.capacity()
                    + packed.skips.capacity() * size_of::<Skip>()
            }
        }
    }

    /// Release spare capacity; short packed lists go back to raw IDs.
    pub(crate) fn shrink_to_fit(&mut self) {
        match self {
            Self::Small(ids) => ids.shrink_to_fit(),
            Self::Packed(packed) if packed.len as usize <= SMALL_MAX => {
                let mut ids = packed.to_vec();
                ids.shrink_to_fit();
                *self = Self::Small(ids);
            }
            Self::Packed(packed) => {
                packed.data.shrink_to_fit();
                packed.skips.shrink_to_fit();
            }
        }
    }
}

/// A forward-only position in a posting list.
pub(crate) enum Cursor<'a> {
    Small { ids: &'a [u32], pos: usize },
    Packed(PackedCursor<'a>),
}

pub(crate) struct PackedCursor<'a> {
    packed: &'a Packed,
    block: usize,
    /// Next undecoded byte of the current block, and where the block ends.
    pos: usize,
    end: usize,
    /// The current ID (valid while `block` is in range).
    value: u32,
}

impl PackedCursor<'_> {
    fn enter(&mut self, block: usize) {
        self.block = block;
        if let Some(skip) = self.packed.skips.get(block) {
            self.value = skip.first;
            self.pos = skip.offset as usize;
            self.end = self.packed.block_end(block);
        }
    }

    #[inline]
    fn seek(&mut self, target: u32) -> Option<u32> {
        let skips = &self.packed.skips;
        if self.block >= skips.len() {
            return None;
        }
        if self.value >= target {
            return Some(self.value);
        }
        let next = self.block + 1;
        if next < skips.len() && skips[next].first <= target {
            // Gallop over blocks that end before `target`.
            let ahead = &skips[next..];
            let mut high = 1;
            while high < ahead.len() && ahead[high].first <= target {
                high *= 2;
            }
            let low = high / 2;
            let high = high.min(ahead.len());
            let count = low + 1 + ahead[low + 1..high].partition_point(|skip| skip.first <= target);
            self.enter(next + count - 1);
            if self.value >= target {
                return Some(self.value);
            }
        }
        let data = &self.packed.data;
        while self.pos < self.end {
            self.value += get_varint(data, &mut self.pos);
            if self.value >= target {
                return Some(self.value);
            }
        }
        // The next block starts above `target`, or it would have been entered.
        self.enter(self.block + 1);
        (self.block < skips.len()).then_some(self.value)
    }
}

impl Cursor<'_> {
    /// The first ID at or after the cursor that is `>= target`, moving the
    /// cursor there, or `None` when the list is exhausted.
    #[inline]
    pub(crate) fn seek(&mut self, target: u32) -> Option<u32> {
        match self {
            Self::Small { ids, pos } => {
                *pos = super::gallop(ids, *pos, target);
                ids.get(*pos).copied()
            }
            Self::Packed(cursor) => cursor.seek(target),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lcg(seed: &mut u64) -> u32 {
        *seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (*seed >> 33) as u32
    }

    #[test]
    fn varints_round_trip() {
        for value in [0, 1, 127, 128, 16_383, 16_384, u32::MAX - 1, u32::MAX] {
            let mut bytes = Vec::new();
            put_varint(&mut bytes, value);
            let mut pos = 0;
            assert_eq!(get_varint(&bytes, &mut pos), value);
            assert_eq!(pos, bytes.len());
        }
    }

    #[test]
    fn edits_keep_lists_sorted_and_compressed() {
        let mut posting = Posting::default();
        let mut model = Vec::new();
        for id in (0..5_000).step_by(3) {
            posting.push(id);
            model.push(id);
        }
        assert!(matches!(posting, Posting::Packed(_)));
        let mut seed = 7;
        for _ in 0..3_000 {
            let id = lcg(&mut seed) % 6_000;
            if lcg(&mut seed).is_multiple_of(2) {
                posting.insert(id);
                if let Err(at) = model.binary_search(&id) {
                    model.insert(at, id);
                }
            } else {
                assert_eq!(posting.remove(id), model.binary_search(&id).is_ok());
                model.retain(|&other| other != id);
            }
            if lcg(&mut seed).is_multiple_of(97) {
                let (old, new) = (lcg(&mut seed) % 6_000, lcg(&mut seed) % 6_000);
                if model.binary_search(&new).is_err() {
                    posting.replace(old, new);
                    if let Ok(at) = model.binary_search(&old) {
                        model.remove(at);
                        let at = model.binary_search(&new).unwrap_err();
                        model.insert(at, new);
                    }
                }
            }
        }
        assert_eq!(posting.to_vec(), model);
        assert_eq!(posting.len(), model.len());
        assert!(model.windows(2).all(|pair| pair[0] < pair[1]));
        // Appends after mid-list edits continue from the true maximum.
        let next = model.last().map_or(0, |&last| last + 1);
        posting.push(next);
        model.push(next);
        assert_eq!(posting.to_vec(), model);
    }

    #[test]
    fn cursor_seeks_like_a_binary_search() {
        let ids: Vec<u32> = (0..10_000).map(|i| i * 7 + i % 3).collect();
        let posting = {
            let mut posting = Posting::default();
            for &id in &ids {
                posting.push(id);
            }
            posting
        };
        let mut seed = 11;
        let mut targets: Vec<u32> = (0..500).map(|_| lcg(&mut seed) % 72_000).collect();
        targets.sort_unstable();
        let mut cursor = posting.cursor();
        for target in targets {
            let expected = ids.get(ids.partition_point(|&id| id < target)).copied();
            assert_eq!(cursor.seek(target), expected, "target {target}");
        }
    }

    #[test]
    fn shrinking_a_short_packed_list_returns_raw_ids() {
        let mut posting = Posting::default();
        for id in 0..40 {
            posting.push(id);
        }
        for id in 0..30 {
            assert!(posting.remove(id));
        }
        posting.shrink_to_fit();
        assert!(matches!(&posting, Posting::Small(ids) if ids == &(30..40).collect::<Vec<_>>()));
    }
}
