### Added

- **Search ergonomics (#66, #67):**
  - **Match highlighting:** Visible-row match highlighting in GUI Name and Path columns via the shared `toge-core::highlight::Highlighter` (plain text, case-sensitive, whole-word, wildcards, OR, `path:`, `fuzzy:`, and regex).
  - **Search history & bookmarks:** `Alt+Up`/`Alt+Down` cycles through the last 50 queries (`$XDG_STATE_HOME/toge/history.txt`, mode `0600`), plus a toolbar Bookmarks popover (`toge/bookmarks.toml`) to save, apply, and delete named filters.
  - **Inline filter completion & `Code` preset:** Non-intrusive completion popup for filter prefixes and common values (`Tab`/`Enter`/click/`Escape`), plus a `Code` filter preset in the toolbar dropdown.
- **Power queries & diagnostics (#66, #67):**
  - **`content:` search:** Index-first candidate filtering followed by cancellable multi-threaded text scanning on capability-dropped worker threads (`capset`) with root-relative `openat` (`O_NOFOLLOW`) traversal; auto-scrolls and highlights the first matching line in the GUI text preview.
  - **`fuzzy:`, `dupe:`, `sizedupe:`, and week/month dates:** Typo-tolerant and abbreviation matching (`fuzzy:`), duplicate filename/size queries (`dupe:` / `sizedupe:`), opt-in live recursive folder sizes (`folder_sizes = true`), and `thisweek` / `lastweek` / `thismonth` / `lastmonth` for `dm:` / `dc:` / `da:`.
  - **`toge doctor [--json]` & in-app Diagnostics tab:** Read-only diagnostics for daemon socket, index/DB size, watcher backend & headroom, `toged` capabilities, config validity, and `GlobalShortcuts` portal status.
  - **`toge update --check [--json]`:** Non-mutating check against GitHub Releases.
- **Preview optimization & enhancement (#67):**
  - **Bounded LRU preview cache & in-process raster decoding:** Up to 24 previews / 32 MiB per window with 0 ms settle on cache hits (~1 µs lookup, 2–4 ms display) and in-process PNG/JPEG/GIF/WebP/BMP decoding (up to 10× faster than spawning FFmpeg).
  - **Folder & archive previews:** Read-only summaries and top-200 entry listings for directories and `.zip` / `.tar.*` / `.7z` archives without extracting, plus image/video details footers and a `Page X / Y` PDF scroll indicator.
- **Desktop actions, File Properties, FileChooser export & batch rename (#66, #67):**
  - Right-click **Exclude folder** (routing absolute paths to `Excludes.paths` in `toged`), **Open in terminal**, **Open with…** (XDG OpenURI portal with `xdg-open` fallback), **Copy filename**, **Properties (`Alt+Enter`)** with cancellable background SHA-256, and **Batch rename** (find-and-replace with live preview, swap handling, and rollback).
  - GUI **Export…** uses the XDG `FileChooser` (`SaveFile`) portal with `~/Downloads` fallback when unavailable, mode `0600` atomic writes, and CSV/TSV formula neutralization.
  - **Hide on open** (`hide_on_open`) quick-launcher toggle in Options → General and `toge` desktop App-ID registration for `GlobalShortcuts`.
- **Native Linux packaging, completions, man page & docs (#66, #67):**
  - Added `.deb`, `.rpm`, and `.AppImage` release packaging (`packaging/`, `scripts/release/package-native.sh`), shell completions (`bash`/`zsh`/`fish`), `toge.1` man page, `ROADMAP.md`, and `docs/agent-workflow.md`.

### Changed

- **Faster CI (#66, #67):** Split `cargo test --workspace --lib --bins --tests` + `--doc` in GitHub Actions to eliminate 9× redundant `toge-slint` example test builds while keeping `clippy --all-targets` and explicit offscreen visual checks.

### Fixed

- Fixed right-clicking inside a multi-row selection shrinking the selection before context-menu actions ran, improved partial multi-select Trash reporting, and eliminated a timing race in `busy_daemon_status_does_not_trigger_a_new_launch` (#66, #67).
