//! Index persistence: save/load binary format.

use crate::index::{Index, entry_id, fnv1a_64, fnv1a_extend};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAGIC: &[u8] = b"NDL1";
const VERSION: u32 = 3;
const MAX_INDEX_FILE_SIZE: usize = 1024 * 1024 * 1024;
const MAX_PATH_SECTION_LEN: usize = 512 * 1024 * 1024;
const MAX_ENTRY_COUNT: usize = 10_000_000;
const MAX_EXT_KEY_LEN: usize = 1024;
const MAX_EXT_VALUE_COUNT: usize = 10_000_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveStats {
    pub entry_count: u32,
    pub bytes_written: u64,
}

// Hash bytes as they are written, excluding the checksum field at offsets 12..20.
// The serialized index never needs to exist as a second in-memory copy.
struct IndexWriter<W> {
    inner: W,
    checksum: u64,
    bytes_written: u64,
}

impl<W: Write> Write for IndexWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        let start = self.bytes_written;
        let end = start + written as u64;
        if start < 12 {
            // `end.min(12) - start` is bounded to 0..=12, so it always fits in a usize.
            let split = usize::try_from(end.min(12) - start).unwrap_or(usize::MAX);
            self.checksum = fnv1a_extend(self.checksum, &buf[..split]);
        }
        if end > 20 {
            // `20 - start` is bounded to 0..=20 here, so it always fits in a usize.
            let skip = usize::try_from(20u64.saturating_sub(start)).unwrap_or(usize::MAX);
            self.checksum = fnv1a_extend(self.checksum, &buf[skip..written]);
        }
        self.bytes_written = end;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

// Each concurrent save owns a different sibling file. A failed save removes
// only its own temporary file; rename still publishes one complete index.
struct SaveTemp(PathBuf);

impl Drop for SaveTemp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Remove temporary files left by saves from processes that no longer run,
/// such as a daemon killed mid-save. Saves in progress elsewhere are kept.
fn remove_stale_save_temps(path: &Path) {
    let (Some(dir), Some(filename)) = (path.parent(), path.file_name()) else {
        return;
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let filename = filename.to_string_lossy();
    let prefix = format!("{filename}.");
    // Releases before 0.2.0 saved through one fixed temporary name.
    let legacy = format!("{filename}.tmp");
    let own_pid = std::process::id();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let stale = name == legacy
            || name
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(".tmp"))
                .and_then(|rest| rest.split_once('.'))
                .is_some_and(|(pid, counter)| {
                    counter.parse::<u64>().is_ok()
                        && pid
                            .parse::<u32>()
                            .is_ok_and(|pid| pid != own_pid && !process_running(pid))
                });
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Whether `pid` names a running process. Assumes it does when that cannot
/// be checked, so a live save is never disturbed.
fn process_running(pid: u32) -> bool {
    let proc = Path::new("/proc");
    !proc.is_dir() || proc.join(pid.to_string()).exists()
}

fn create_save_temp(path: &Path) -> io::Result<(SaveTemp, fs::File)> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let filename = path
        .file_name()
        .ok_or_else(|| io::Error::other("missing index filename"))?;
    loop {
        let mut name = filename.to_os_string();
        name.push(format!(
            ".{}.{}.tmp",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        let temporary = path.with_file_name(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&temporary) {
            Ok(file) => return Ok((SaveTemp(temporary), file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Buffered reader over the index body that hashes every byte it hands out,
/// so the checksum is verified without holding the file in memory.
struct Input<R> {
    reader: R,
    checksum: u64,
    /// File bytes not yet read.
    remaining: u64,
}

impl<R: BufRead> Input<R> {
    /// Read exactly `buf.len()` bytes, failing with `what` if the file ends first.
    fn read_exact(&mut self, buf: &mut [u8], what: &'static str) -> io::Result<()> {
        if buf.len() as u64 > self.remaining {
            return Err(invalid(what));
        }
        self.reader.read_exact(buf).map_err(|error| {
            if error.kind() == io::ErrorKind::UnexpectedEof {
                invalid(what)
            } else {
                error
            }
        })?;
        self.checksum = fnv1a_extend(self.checksum, buf);
        self.remaining -= buf.len() as u64;
        Ok(())
    }

    fn u32(&mut self, what: &'static str) -> io::Result<u32> {
        let mut bytes = [0; 4];
        self.read_exact(&mut bytes, what)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn u64(&mut self, what: &'static str) -> io::Result<u64> {
        let mut bytes = [0; 8];
        self.read_exact(&mut bytes, what)?;
        Ok(u64::from_le_bytes(bytes))
    }

    /// Append bytes to `out` up to the next NUL (consumed, not appended) or
    /// until `*section` bytes are used up. Returns whether a NUL ended it.
    fn read_until_nul(&mut self, section: &mut u64, out: &mut Vec<u8>) -> io::Result<bool> {
        while *section > 0 {
            let available = self.reader.fill_buf()?;
            if available.is_empty() {
                return Err(invalid("path section overrun"));
            }
            let window =
                usize::try_from(*section).map_or(available.len(), |left| left.min(available.len()));
            let window = &available[..window];
            let (taken, found) = match memchr::memchr(0, window) {
                Some(at) => (at + 1, true),
                None => (window.len(), false),
            };
            out.extend_from_slice(&window[..taken - usize::from(found)]);
            self.checksum = fnv1a_extend(self.checksum, &window[..taken]);
            self.reader.consume(taken);
            *section -= taken as u64;
            self.remaining = self.remaining.saturating_sub(taken as u64);
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Hash the rest of the file.
    fn drain(&mut self) -> io::Result<()> {
        loop {
            let available = self.reader.fill_buf()?;
            if available.is_empty() {
                return Ok(());
            }
            let len = available.len();
            self.checksum = fnv1a_extend(self.checksum, available);
            self.reader.consume(len);
            self.remaining = self.remaining.saturating_sub(len as u64);
        }
    }
}

/// Parse the sections after the header straight into a new index.
fn parse_body<R: BufRead>(input: &mut Input<R>, entry_count: usize) -> io::Result<Index> {
    let mut index = Index::new();

    // Section 1: paths (NUL-separated; empty segments are skipped).
    let path_section_len = input.u64("truncated path section")?;
    // Reject values that don't fit in a usize rather than silently truncating them on
    // 32-bit targets, which could otherwise bypass the length check below.
    let path_section_len_usize =
        usize::try_from(path_section_len).map_err(|_| invalid("path section exceeds limit"))?;
    if path_section_len_usize > MAX_PATH_SECTION_LEN {
        return Err(invalid("path section exceeds limit"));
    }
    if path_section_len > input.remaining {
        return Err(invalid("path section overrun"));
    }
    let mut section_left = path_section_len;
    let mut path = Vec::new();
    while section_left > 0 {
        path.clear();
        input.read_until_nul(&mut section_left, &mut path)?;
        if path.is_empty() {
            continue;
        }
        if index.count() == entry_count {
            return Err(invalid("entry count mismatch"));
        }
        let path = std::str::from_utf8(&path).map_err(|_| invalid("invalid utf8 path"))?;
        if !Index::storable(path, true) {
            return Err(invalid("entry offset outside its path"));
        }
        if index.id_by_path(path).is_some() {
            return Err(invalid("duplicate path"));
        }
        index
            .append(path, fnv1a_64(path.as_bytes()), false, (0, 0, 0, 0), false)
            .ok_or_else(|| invalid("index names exceed limit"))?;
    }
    if index.count() != entry_count {
        return Err(invalid("entry count mismatch"));
    }

    // Section 2: name/extension offsets and the directory flag.
    let metadata_size = entry_count
        .checked_mul(5)
        .ok_or_else(|| invalid("metadata overflow"))?;
    if metadata_size as u64 > input.remaining {
        return Err(invalid("truncated metadata section"));
    }
    for id in 0..entry_id(entry_count) {
        let mut meta = [0; 5];
        input.read_exact(&mut meta, "truncated metadata section")?;
        let name_off = usize::from(u16::from_le_bytes([meta[0], meta[1]]));
        let ext_off = usize::from(u16::from_le_bytes([meta[2], meta[3]]));
        let entry = index.entry(id);
        // Offsets are derived from the path; the stored ones are only checked.
        if !entry.is_char_boundary(name_off)
            || (ext_off > name_off && !entry.is_char_boundary(ext_off))
        {
            return Err(invalid("entry offset outside its path"));
        }
        if meta[4] != 0 {
            index.mark_dir(id);
        } else if u16::try_from(index.entry(id).ext_offset()).is_err() {
            return Err(invalid("entry offset outside its path"));
        }
    }

    // Section 2b: optional metadata fields (size, modified, created, accessed).
    let meta2_size = entry_count
        .checked_mul(32)
        .ok_or_else(|| invalid("metadata section overflow"))?;
    if meta2_size as u64 <= input.remaining {
        for id in 0..entry_id(entry_count) {
            let mut fields = [0; 32];
            input.read_exact(&mut fields, "truncated metadata section")?;
            let word = |at: usize| -> [u8; 8] { fields[at..at + 8].try_into().expect("8 bytes") };
            index.set_metadata_by_id(
                id,
                (
                    u64::from_le_bytes(word(0)),
                    i64::from_le_bytes(word(8)),
                    i64::from_le_bytes(word(16)),
                    i64::from_le_bytes(word(24)),
                ),
            );
        }
    }

    // Section 3: by_ext map.
    let ext_count = input.u32("truncated ext section")? as usize;
    for _ in 0..ext_count {
        let key_len = input.u32("truncated ext key")? as usize;
        if key_len > MAX_EXT_KEY_LEN {
            return Err(invalid("ext key exceeds limit"));
        }
        let mut key = vec![0; key_len];
        input.read_exact(&mut key, "ext key overrun")?;
        let key = String::from_utf8(key).map_err(|_| invalid("invalid utf8 ext"))?;

        let value_count = input.u32("truncated ext values")? as usize;
        if value_count > MAX_EXT_VALUE_COUNT {
            return Err(invalid("ext value count exceeds limit"));
        }
        let values_size = value_count
            .checked_mul(4)
            .ok_or_else(|| invalid("ext values overflow"))?;
        if values_size as u64 > input.remaining {
            return Err(invalid("ext values overrun"));
        }
        // Older indexes kept separate buckets for PDF, Pdf and pdf.
        let key_lower = key.to_lowercase();
        let mut parsed = Vec::with_capacity(value_count);
        for _ in 0..value_count {
            let id = input.u32("ext values overrun")?;
            if id as usize >= entry_count {
                return Err(invalid("ext entry out of range"));
            }
            let entry = index.entry(id);
            if entry.is_dir || entry.extension().to_lowercase() != key_lower {
                return Err(invalid("ext entry mismatch"));
            }
            parsed.push(id);
        }
        index.by_ext.entry(key_lower).or_default().extend(parsed);
    }
    for ids in index.by_ext.values_mut() {
        ids.sort_unstable();
        ids.dedup();
    }
    Ok(index)
}

impl Index {
    pub fn save(&self, path: &Path) -> io::Result<SaveStats> {
        let mut header = Vec::new();

        // Header placeholder.
        header.extend_from_slice(MAGIC);
        header.extend_from_slice(&VERSION.to_le_bytes());
        let entry_count = u32::try_from(self.count()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "too many entries to serialize")
        })?;
        header.extend_from_slice(&entry_count.to_le_bytes());
        header.extend_from_slice(&0u64.to_le_bytes()); // checksum placeholder
        header.extend_from_slice(&0u32.to_le_bytes()); // tier flags
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            .cast_signed();
        header.extend_from_slice(&timestamp.to_le_bytes());
        header.resize(64, 0); // pad header to 64 bytes

        remove_stale_save_temps(path);
        let (temporary, file) = create_save_temp(path)?;
        let mut data = IndexWriter {
            inner: BufWriter::new(file),
            checksum: fnv1a_64(&[]),
            bytes_written: 0,
        };
        data.write_all(&header)?;

        // Section 1: paths (null-separated).
        let path_len: u64 = self.iter().map(|entry| entry.path_len() as u64 + 1).sum();
        data.write_all(&path_len.to_le_bytes())?;
        for entry in self.iter() {
            for part in entry.path_parts() {
                data.write_all(part.as_bytes())?;
            }
            data.write_all(&[0])?;
        }

        let overflow_err =
            || io::Error::new(io::ErrorKind::InvalidData, "section too large to serialize");
        // Section 2: metadata.
        for entry in self.iter() {
            let name_off = u16::try_from(entry.name_offset()).map_err(|_| overflow_err())?;
            let ext_off = u16::try_from(entry.ext_offset()).map_err(|_| overflow_err())?;
            data.write_all(&name_off.to_le_bytes())?;
            data.write_all(&ext_off.to_le_bytes())?;
            data.write_all(&[u8::from(entry.is_dir)])?;
        }
        // Section 2b: optional metadata fields (size, modified, created, accessed).
        for entry in self.iter() {
            data.write_all(&entry.size.to_le_bytes())?;
            data.write_all(&entry.modified.to_le_bytes())?;
            data.write_all(&entry.created.to_le_bytes())?;
            data.write_all(&entry.accessed.to_le_bytes())?;
        }

        // Section 3: by_ext map.
        let mut ext_entries: Vec<_> = self.by_ext.iter().collect();
        ext_entries.sort_by_key(|(k, _)| *k);
        let ext_entries_count = u32::try_from(ext_entries.len()).map_err(|_| overflow_err())?;
        data.write_all(&ext_entries_count.to_le_bytes())?;
        for (ext, ids) in ext_entries {
            let ext_len = u32::try_from(ext.len()).map_err(|_| overflow_err())?;
            data.write_all(&ext_len.to_le_bytes())?;
            data.write_all(ext.as_bytes())?;
            let ids_count = u32::try_from(ids.len()).map_err(|_| overflow_err())?;
            data.write_all(&ids_count.to_le_bytes())?;
            for id in ids {
                data.write_all(&id.to_le_bytes())?;
            }
        }

        let bytes_written = data.bytes_written;
        let checksum = data.checksum;
        data.flush()?;
        let mut file = data
            .inner
            .into_inner()
            .map_err(std::io::IntoInnerError::into_error)?;
        file.seek(SeekFrom::Start(12))?;
        file.write_all(&checksum.to_le_bytes())?;
        file.sync_all()?;
        drop(file);

        fs::rename(&temporary.0, path)?;

        Ok(SaveStats {
            entry_count,
            bytes_written,
        })
    }

    /// Load an index saved by [`Index::save`]. The file is streamed through
    /// a small buffer straight into the index's compact structures, so the
    /// serialized bytes never sit in memory beside the decoded index.
    pub fn load(path: &Path) -> io::Result<Index> {
        let file = fs::File::open(path)?;
        let file_len = file.metadata()?.len();
        if file_len > MAX_INDEX_FILE_SIZE as u64 {
            return Err(invalid("index file too large"));
        }
        if file_len < 64 {
            return Err(invalid("file too short"));
        }
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut header = [0; 64];
        reader
            .read_exact(&mut header)
            .map_err(|_| invalid("file too short"))?;
        if &header[0..4] != MAGIC {
            return Err(invalid("bad magic"));
        }
        let version = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
        if version != VERSION {
            return Err(invalid("unsupported version"));
        }
        let entry_count =
            u32::from_le_bytes([header[8], header[9], header[10], header[11]]) as usize;
        if entry_count > MAX_ENTRY_COUNT {
            return Err(invalid("entry count exceeds limit"));
        }
        let stored_checksum =
            u64::from_le_bytes(header[12..20].try_into().expect("8 checksum bytes"));

        let mut input = Input {
            reader,
            checksum: fnv1a_extend(fnv1a_64(&header[..12]), &header[20..]),
            remaining: file_len - 64,
        };
        let parsed = parse_body(&mut input, entry_count);
        // A damaged file reports the checksum mismatch, whatever the parser
        // made of it.
        input.drain()?;
        if input.checksum != stored_checksum {
            return Err(invalid("checksum mismatch"));
        }
        let mut index = parsed?;
        index.compact();
        Ok(index)
    }
}

#[cfg(test)]
mod tests;
