### Changed

- **Search & matching speed (#49):** Leapfrog + galloping trigram intersection, SIMD-accelerated case-insensitive substring matching (`memchr2`), stack scratch buffers during indexing, multi-term trigram seeding, and zero-allocation `path:`, `parent:`, and whole-word filters.
- **Indexing & UI speed (#49):** Parallel directory walking with zero-allocation globbing and per-page cached `ModelRc` rows in the Slint client for smoother scrolling and repaints.
- **Compact in-memory index (#51):** Deduplicated parent-directory table, contiguous name arena, block-skip delta-varint trigram posting lists, fast integer hash tables, and streamed `Index::load` — cutting index storage and daemon RSS by ~50% while preserving on-disk format compatibility.
- **Daemon concurrency & fanotify (#51):** Concurrent index reads via `RwLock` with lock-free status counts, and a bounded LRU directory handle cache in the fanotify watcher to reduce syscalls during write bursts.

### Fixed

- Move the filter dropdown beside the search bar and hide redundant option checkboxes in the Slint client (#42).
- Reject duplicate paths and inconsistent extension buckets when loading persisted index files (#51).
