use super::*;
use std::fs;

fn sample_index() -> Index {
    let mut idx = Index::new();
    idx.insert("/home/alice/docs/foo.txt", false);
    idx.insert("/home/alice/docs/bar.rs", false);
    idx.insert("/home/alice/docs/dir1", true);
    idx.insert("/home/bob/music/song.mp3", false);
    idx
}

#[test]
fn loading_older_case_sensitive_extension_buckets_merges_and_repairs_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");
    let mut original = Index::new();
    original.insert("/fixture/upper.PDF", false);
    original.insert("/fixture/mixed.Pdf", false);
    original.insert("/fixture/lower.pdf", false);
    // Reproduce the secondary-index layout written before normalization.
    original.by_ext.clear();
    original.by_ext.insert("PDF".into(), vec![0]);
    original.by_ext.insert("Pdf".into(), vec![1]);
    original.by_ext.insert("pdf".into(), vec![2]);
    original.save(&path).unwrap();
    let mut loaded = Index::load(&path).unwrap();
    assert_eq!(loaded.by_extension("PDF").unwrap(), &[0, 1, 2]);
    loaded.remove("/fixture/mixed.Pdf");
    assert_eq!(loaded.by_extension("pdf").unwrap(), &[0, 1]);
    loaded.save(&path).unwrap();
    let loaded = Index::load(&path).unwrap();
    assert_eq!(loaded.by_extension("pdf").unwrap(), &[0, 1]);
}

#[test]
fn test_save_and_load_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");

    let original = sample_index();
    original.save(&path).unwrap();
    assert!(path.exists());

    let loaded = Index::load(&path).unwrap();
    assert_eq!(loaded.count(), original.count());

    for id in 0..entry_id(original.count()) {
        assert_eq!(
            loaded.get_path(id),
            original.get_path(id),
            "path mismatch at id {id}"
        );
    }
}

#[test]
fn test_load_missing_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing.bin");
    assert!(Index::load(&path).is_err());
}

#[test]
fn test_load_corrupt_file_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("corrupt.bin");
    fs::write(&path, b"NOTANINDEX").unwrap();
    assert!(Index::load(&path).is_err());
}

#[test]
fn test_save_is_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");

    let original = sample_index();
    original.save(&path).unwrap();

    // There should never be a partial .tmp file left behind.
    let mut found_tmp = false;
    for entry in fs::read_dir(dir.path()).unwrap() {
        let name = entry.unwrap().file_name();
        if name.to_string_lossy().contains(".tmp") {
            found_tmp = true;
            break;
        }
    }
    assert!(!found_tmp, "atomic save left a temp file behind");
}

#[test]
fn test_save_removes_temp_files_of_dead_processes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");
    let mut child = std::process::Command::new("true").spawn().unwrap();
    let dead_pid = child.id();
    child.wait().unwrap();
    let dead = dir.path().join(format!("index.bin.{dead_pid}.0.tmp"));
    let legacy = dir.path().join("index.bin.tmp");
    // Another live save in this process, and an unrelated file.
    let live = dir
        .path()
        .join(format!("index.bin.{}.99.tmp", std::process::id()));
    let other = dir.path().join("notes.1.2.tmp");
    for file in [&dead, &legacy, &live, &other] {
        fs::write(file, b"partial").unwrap();
    }

    sample_index().save(&path).unwrap();

    assert!(!dead.exists(), "a dead save's temp file was kept");
    assert!(!legacy.exists(), "the legacy temp file was kept");
    assert!(live.exists(), "a live save's temp file was removed");
    assert!(other.exists(), "an unrelated file was removed");
}

#[test]
fn test_metadata_size_reported_by_saved_index() {
    let idx = sample_index();
    assert!(idx.metadata_size() > 0);
}

#[test]
fn test_load_rejects_huge_path_section_length() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("huge-paths.bin");

    let mut data = Vec::new();
    data.extend_from_slice(b"NDL1");
    data.extend_from_slice(&VERSION.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0i64.to_le_bytes());
    data.resize(64, 0);
    data.extend_from_slice(&((MAX_PATH_SECTION_LEN as u64) + 1).to_le_bytes());
    let checksum = crate::index::fnv1a_64(&[&data[..12], &data[20..]].concat());
    data[12..20].copy_from_slice(&checksum.to_le_bytes());

    fs::write(&path, data).unwrap();
    let err = Index::load(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("path section exceeds limit"));
}

#[test]
fn test_save_restricts_index_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");

    sample_index().save(&path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn test_load_rejects_excessive_entry_count() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("too-many-entries.bin");

    let mut data = Vec::new();
    data.extend_from_slice(b"NDL1");
    data.extend_from_slice(&VERSION.to_le_bytes());
    data.extend_from_slice(&(entry_id(MAX_ENTRY_COUNT) + 1).to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0i64.to_le_bytes());
    data.resize(64, 0);
    let checksum = crate::index::fnv1a_64(&[&data[..12], &data[20..]].concat());
    data[12..20].copy_from_slice(&checksum.to_le_bytes());

    fs::write(&path, data).unwrap();
    let err = Index::load(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("entry count exceeds limit"));
}

#[test]
fn test_load_rejects_excessive_ext_key_length() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ext-key-too-large.bin");

    let mut data = Vec::new();
    data.extend_from_slice(b"NDL1");
    data.extend_from_slice(&VERSION.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0i64.to_le_bytes());
    data.resize(64, 0);
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&1u32.to_le_bytes());
    data.extend_from_slice(&(u32::try_from(MAX_EXT_KEY_LEN).unwrap() + 1).to_le_bytes());
    let checksum = crate::index::fnv1a_64(&[&data[..12], &data[20..]].concat());
    data[12..20].copy_from_slice(&checksum.to_le_bytes());

    fs::write(&path, data).unwrap();
    let err = Index::load(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("ext key exceeds limit"));
}

#[test]
fn test_load_rejects_legacy_index_version() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy-version.bin");

    let mut data = Vec::new();
    data.extend_from_slice(b"NDL1");
    data.extend_from_slice(&(VERSION - 1).to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    data.extend_from_slice(&0i64.to_le_bytes());
    data.resize(64, 0);
    data.extend_from_slice(&0u64.to_le_bytes());
    data.extend_from_slice(&0u32.to_le_bytes());
    let checksum = crate::index::fnv1a_64(&[&data[..12], &data[20..]].concat());
    data[12..20].copy_from_slice(&checksum.to_le_bytes());

    fs::write(&path, data).unwrap();
    let err = Index::load(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("unsupported version"));
}

#[test]
fn streamed_save_keeps_v3_checksum_metadata_and_search_indexes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");
    let mut original = sample_index();
    original.insert_with_metadata("/tmp/日本語.txt", false, 123, 456, 789, 1011);
    let stats = original.save(&path).unwrap();
    let data = fs::read(&path).unwrap();
    assert_eq!(stats.bytes_written, data.len() as u64);
    assert_eq!(stats.entry_count as usize, original.count());
    let legacy_checksum = fnv1a_64(&[&data[..12], &data[20..]].concat());
    assert_eq!(&data[12..20], &legacy_checksum.to_le_bytes());
    let loaded = Index::load(&path).unwrap();
    let snapshot = |index: &Index| -> Vec<_> {
        index
            .iter()
            .map(|entry| {
                (
                    entry.path(),
                    entry.name().to_string(),
                    entry.extension().to_string(),
                    entry.is_dir,
                    entry.metadata(),
                )
            })
            .collect()
    };
    assert_eq!(snapshot(&loaded), snapshot(&original));
    for term in ["foo", "日本語", "song"] {
        assert_eq!(
            loaded.search_substring(term),
            original.search_substring(term)
        );
    }
    assert_eq!(loaded.search_prefix("bar"), original.search_prefix("bar"));
    assert_eq!(loaded.by_extension("txt"), original.by_extension("txt"));
    let mut corrupt = data;
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&path, corrupt).unwrap();
    assert!(
        Index::load(&path)
            .unwrap_err()
            .to_string()
            .contains("checksum mismatch")
    );
}

#[test]
fn streaming_checksum_handles_partial_writes_across_header_boundaries() {
    struct PartialWriter(Vec<u8>);
    impl Write for PartialWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let len = buf.len().min(7);
            self.0.extend_from_slice(&buf[..len]);
            Ok(len)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let bytes: Vec<u8> = (0..100).collect();
    let mut writer = IndexWriter {
        inner: PartialWriter(Vec::new()),
        checksum: fnv1a_64(&[]),
        bytes_written: 0,
    };
    writer.write_all(&bytes).unwrap();
    assert_eq!(writer.inner.0, bytes);
    assert_eq!(writer.bytes_written, bytes.len() as u64);
    assert_eq!(
        writer.checksum,
        fnv1a_64(&[&bytes[..12], &bytes[20..]].concat())
    );
}

#[test]
fn concurrent_saves_publish_one_complete_index_without_temp_collisions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.bin");
    let writers = 8;
    let barrier = std::sync::Barrier::new(writers);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for writer in 0..writers {
            let (barrier, path) = (&barrier, &path);
            handles.push(scope.spawn(move || {
                let mut index = Index::new();
                for row in 0..2_000 {
                    index.insert(&format!("/writer-{writer}/row-{row:05}.txt"), false);
                }
                barrier.wait();
                index.save(path).unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
    });
    let loaded = Index::load(&path).unwrap();
    assert_eq!(loaded.count(), 2_000);
    let first = loaded.entry(0).path();
    let prefix = first.split('/').nth(1).unwrap();
    assert!(
        loaded
            .iter()
            .all(|entry| entry.path().split('/').nth(1) == Some(prefix))
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn test_load_rejects_entry_offsets_outside_their_path() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-offsets.bin");

    for (name_off, ext_off) in [(2_u16, 0_u16), (500, 0), (1, 2)] {
        let mut idx = Index::new();
        idx.insert("/é.txt", false).unwrap();
        idx.save(&path).unwrap();
        // Overwrite the stored offsets (section 2 follows the header, the
        // path section length and the path itself) and fix the checksum.
        let mut data = fs::read(&path).unwrap();
        let meta = 64 + 8 + "/é.txt".len() + 1;
        data[meta..meta + 2].copy_from_slice(&name_off.to_le_bytes());
        data[meta + 2..meta + 4].copy_from_slice(&ext_off.to_le_bytes());
        let checksum = fnv1a_64(&[&data[..12], &data[20..]].concat());
        data[12..20].copy_from_slice(&checksum.to_le_bytes());
        fs::write(&path, data).unwrap();

        let err = Index::load(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("entry offset outside its path"));
    }
}

#[test]
fn test_load_rejects_duplicate_paths() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("dup.bin");

    let mut idx = Index::new();
    idx.insert("/a/one.txt", false).unwrap();
    idx.insert("/a/two.txt", false).unwrap();
    idx.save(&path).unwrap();

    let mut data = fs::read(&path).unwrap();
    // Overwrite "/a/two.txt" with "/a/one.txt" (same byte length) and recompute checksum.
    let needle = b"/a/two.txt";
    let pos = data
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("second path present");
    data[pos..pos + needle.len()].copy_from_slice(b"/a/one.txt");
    let checksum = fnv1a_64(&[&data[..12], &data[20..]].concat());
    data[12..20].copy_from_slice(&checksum.to_le_bytes());
    fs::write(&path, data).unwrap();

    let err = Index::load(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("duplicate path"));
}

#[test]
fn test_load_rejects_inconsistent_extension_entries() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad-ext.bin");

    let mut idx = Index::new();
    idx.insert("/a/one.txt", false).unwrap();
    idx.insert("/a/two.log", false).unwrap();
    idx.save(&path).unwrap();

    let mut data = fs::read(&path).unwrap();
    // Replace extension bucket key "log" with "xyz" (same byte length) so entry 1 no longer matches.
    let needle = b"log";
    let pos = data
        .windows(needle.len())
        .rposition(|w| w == needle)
        .expect("ext key present");
    data[pos..pos + needle.len()].copy_from_slice(b"xyz");
    let checksum = fnv1a_64(&[&data[..12], &data[20..]].concat());
    data[12..20].copy_from_slice(&checksum.to_le_bytes());
    fs::write(&path, data).unwrap();

    let err = Index::load(&path).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    assert!(err.to_string().contains("ext entry mismatch"));
}
