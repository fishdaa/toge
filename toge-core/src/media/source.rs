//! Bounded reading at any position of a file.

use std::io::{Read, Seek, SeekFrom};

/// Most bytes read from one file. A read of any size counts as at least
/// [`WINDOW`], which also bounds how many there are.
pub const READ_BUDGET: u64 = 4 * 1024 * 1024;
/// Bytes read at once and kept, as headers are read in small pieces.
const WINDOW: u64 = 4096;

pub(super) struct Source<R> {
    file: R,
    len: u64,
    budget: u64,
    window: Vec<u8>,
    window_start: u64,
}

impl<R: Read + Seek> Source<R> {
    pub fn new(mut file: R) -> Option<Self> {
        let len = file.seek(SeekFrom::End(0)).ok()?;
        Some(Self {
            file,
            len,
            budget: READ_BUDGET,
            window: Vec::new(),
            window_start: 0,
        })
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    /// Fill `buffer` from position `at`, or return `None` if the file ends before
    /// that, cannot be read, or has used up its budget.
    pub fn read_exact(&mut self, at: u64, buffer: &mut [u8]) -> Option<()> {
        let wanted = u64::try_from(buffer.len()).ok()?;
        if at.checked_add(wanted)? > self.len {
            return None;
        }
        if let Some(kept) = self.kept(at, buffer.len()) {
            buffer.copy_from_slice(kept);
            return Some(());
        }
        self.budget = self.budget.checked_sub(wanted.max(WINDOW))?;
        self.file.seek(SeekFrom::Start(at)).ok()?;
        if wanted >= WINDOW {
            return self.file.read_exact(buffer).ok();
        }
        self.window.clear();
        self.window_start = at;
        // The file may have become shorter since it was opened.
        (&mut self.file)
            .take(WINDOW)
            .read_to_end(&mut self.window)
            .ok()?;
        buffer.copy_from_slice(self.kept(at, buffer.len())?);
        Some(())
    }

    fn kept(&self, at: u64, length: usize) -> Option<&[u8]> {
        let start = usize::try_from(at.checked_sub(self.window_start)?).ok()?;
        self.window.get(start..start.checked_add(length)?)
    }

    pub fn array<const N: usize>(&mut self, at: u64) -> Option<[u8; N]> {
        let mut bytes = [0; N];
        self.read_exact(at, &mut bytes)?;
        Some(bytes)
    }

    /// The `length` bytes at `at`. Callers bound `length` themselves; it is also
    /// limited by the budget, before any memory is taken.
    pub fn bytes(&mut self, at: u64, length: u64) -> Option<Vec<u8>> {
        if length > self.budget.max(WINDOW) || at.checked_add(length)? > self.len {
            return None;
        }
        let mut bytes = vec![0; usize::try_from(length).ok()?];
        self.read_exact(at, &mut bytes)?;
        Some(bytes)
    }

    pub fn u8(&mut self, at: u64) -> Option<u8> {
        self.array(at).map(u8::from_be_bytes)
    }

    pub fn u16_be(&mut self, at: u64) -> Option<u16> {
        self.array(at).map(u16::from_be_bytes)
    }

    pub fn u32_be(&mut self, at: u64) -> Option<u32> {
        self.array(at).map(u32::from_be_bytes)
    }

    pub fn u64_be(&mut self, at: u64) -> Option<u64> {
        self.array(at).map(u64::from_be_bytes)
    }

    pub fn u16_le(&mut self, at: u64) -> Option<u16> {
        self.array(at).map(u16::from_le_bytes)
    }

    pub fn u32_le(&mut self, at: u64) -> Option<u32> {
        self.array(at).map(u32::from_le_bytes)
    }
}
