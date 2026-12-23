### Added

- **`toge-slint` CLI flags (#71):** Added `--version`/`-V` and `--help`/`-h` flags to `toge-slint` before Slint backend initialization so headless environments and scripts can inspect the desktop binary without requiring a display server.

### Changed

- **Faster `path:` queries with zero permanent RAM (#72):** Added per-directory straddle pruning (`MEMO_PATH_MAY_STRADDLE`) in `DirMemo`, direct leaf matching for slash-free `path:` filters, scalar-first filter ordering (`file:`, `folder:`, `size:`, `dm:`, `dc:`, `da:`), and zero-allocation unseeded scanning in `match_query` — speeding up `size:`/`dm:` + `path:` queries by 12–23× and bare `path:`/`dupe:`/`fuzzy:` queries by 2–2.8× on a 4M-entry index.
