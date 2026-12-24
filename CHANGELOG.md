# Changelog

All notable changes to this project will be documented in this file.

The format is based on Keep a Changelog and the project follows Semantic Versioning.

## [Unreleased]

### Added

- **Recent changes (`rc:`):** `rc:`, `rc:today`, `rc:last10mins`, `rc:>2026-01-31` and similar find files and folders that the running daemon saw being created, modified, or renamed, without scanning the disk. `sort:recent-change-desc` (or `toge --sort recent-change`) lists the latest first.
- **Run history (`runcount:`):** Files and folders opened from `toge-ui` are counted in `run-history.tsv` in the state directory. `runcount:>0`, `runcount:>=3` and `sort:run-count-desc` (or `toge --sort run-count`) use the counts in both clients. Options → General can turn counting off and clear the history.
- **Custom filters and macros:** Name a search in Options → Filters and use it again from the Filters button, or by typing its macro in any search: with the macro `rust` for `ext:rs;toml`, `rust:parser` finds Rust files named after a parser. Filters may use other filters, show up as removable pills, in suggestions and in the syntax help, and are kept in `toge/filters.toml`. `toge` reads the same file: `toge rust:parser` or `toge -filter "Rust code" parser`.
- **Media metadata filters:** `width:`, `height:`, `aspect:` (`16:9`, `>1.5`), `orientation:`, `duration:` (`3:30`, `>5m`, `1m..10m`), `artist:`, `album:` and `title:` find images, music and videos by what the files say about themselves, and a `!` before them turns them around (`!artist:x`). `toged` reads the headers of PNG, JPEG, GIF, WebP, BMP, TIFF, SVG, MP3, FLAC, Ogg, Opus, WAV, MP4, MOV, Matroska and WebM files while searching, on the same threads without capabilities as `content:`, so the index does not grow. `toge-ui` suggests the filters and shows them as removable pills. A custom filter whose macro has one of these names needs a new macro name.
- **Advanced search dialog:** `Ctrl+Shift+F` (changeable in Options → Shortcuts), a button in the activity rail and one in the syntax help open a form that writes the query for you: words, phrases, alternatives and exclusions, folder, type and extensions, size, date, content, and media metadata. It shows the query while you fill it in, quotes what needs quoting, points out mistakes next to their field, and puts the finished query in the search field.
- **Home search:** Options → General chooses what the window lists while the search is empty: everything (as before), nothing until you type, or a search of your own, each in its own sort order if you like.
- **Thumbnail grid:** A button in the activity rail shows the results as thumbnails in three sizes (**S**, **M**, **L**) instead of a list, for pictures, videos and the first page of PDFs; other files and folders show their icon. The arrow keys, Home, End, PageUp and PageDown move through the grid, and opening, the context menu, renaming, sorting and the preview pane work as in the list. Only the tiles in view are drawn and decoded, in the background and with a cache of up to 32 MiB per window, so large result lists open at once. The choice is remembered.
- **Shift+click:** Highlights the range from the current item to the clicked one, in the list and in the grid.
- **Search from the desktop:** Toge's results appear in the GNOME Shell overview and in KRunner. The desktop starts `toge-ui --search-provider` over D-Bus when you search and it exits 90 seconds after the last one. Searches use the same syntax and custom filters as Toge, put names that start with the text first, and count what you open unless run history is off. In KRunner, each result also has **Open containing folder** and **Search in Toge**.
- **Search below a folder (`under:`):** `under:/home/me/docs` finds everything in that folder and its subfolders, and nothing in `/home/me/Docs`, `/home/me/docs2` or `/backup/home/me/docs`, which `path:` also matches. It takes a full path, and filters added to it cannot widen the search. A custom filter with the macro `under` needs a new macro name.
- **Start `toge-ui` with a search:** `--query <text>` searches for a text and `--in-folder <folder>` searches in a folder and its subfolders. Both can be combined, also with `--new-window`; a running Toge shows the search in its current window.
- **“Search in Toge” for folders:** A context menu entry in Dolphin, installed by the packages and `install.sh`, plus files and instructions for GNOME Files and Thunar in `integrations/file-managers/`.
- **`toge -record-run <path>`:** Lets launchers count what they open, for `runcount:`.
- **Noctalia plugin 0.2.0:** A default sort order in the settings, an **Open in Toge** row below the results, and **Recent changes** and **Most opened** rows while the search is empty. Files opened from the launcher are counted. The plugin now needs plugin API 26.

### Changed

- **Unknown `toge-ui` options:** The usage error is now written to stderr with exit status 2.

### Fixed

- **Noctalia plugin:** Rebuilding the index and activating a status row keep the launcher in the plugin.

## [0.4.2] - 2026-12-24

### Changed

- **Renamed desktop client from `toge-slint` to `toge-ui` (#82):** Renamed the desktop crate, workspace folder, and installed binary to `toge-ui` (matching `toge-core`) across the `.desktop` entry, docs, man page, and Noctalia plugin. All packages (`.rpm`, `.deb`, `.AppImage`, `.tar.gz`, `PKGBUILD`) and `install.sh` install a `toge-slint -> toge-ui` compatibility symlink so existing user keybinds continue working without interruption.

## [0.4.1] - 2026-12-23

### Changed

- **Sidebar Options window, polished dialogs & status bar (#80):**
  - **Left-sidebar Options navigation:** Replaced the top tab bar with a 164 px icon-and-label sidebar (`General`, `Folders`, `Shortcuts`, `Diagnostics`), structured setting cards, and an upgraded Live File Updates watcher status pill.
  - **Live health dot & shortcut hints in the status bar:** Added a color-coded index/watcher health indicator dot and dynamic keycap hints reflecting the user's configured shortcuts (automatically hidden on narrow windows or when a notice is active).
  - **Dialog & contrast polish:** Aligned `Properties`, `Batch Rename`, `About`, and `Access` windows with the semantic `Theme` hierarchy, retuned Light status colors to >= 4.58:1 contrast, and fixed Options watcher status reset on daemon disconnect and health dot recovery after brief restarts.

## [0.4.0] - 2026-12-23

### Added

- **Redesigned main window with slim activity rail & hero search bar (#77):**
  - **38 px left activity rail:** Moved Search, Bookmarks, File Type Filter, Preview toggle, Export, Query Syntax Help, and Options onto a slim vertical rail with monochrome vector SVG icons, giving the search bar 100% of the top row.
  - **Hero search bar & removable filter pills:** Inline search-option toggles (`Aa` Match Case, `ab` Whole Word, `.*` Regex, `/` Match Path) tucked inside the search field, plus a removable active filter pills row (`path`, `size`, `ext`, `dm`, type preset) that collapses to 0 px when no filters are active.
  - **Custom virtualized results table & file-type icons:** Crisp KDE Breeze / Libadwaita aligned rows with monochrome file-type SVG icons, match highlighting in Name & Path, and a purposeful zero-results state with one-click **Clear search**.
  - **Resizable preview pane & quick-action header:** Draggable 5 px split-pane divider (persisted in preferences, double-click to reset) and quick-action preview header buttons (**Open**, **Reveal in folder**, **Copy path**, **Properties**).

### Changed

- **Modular Slint UI, semantic `Theme` tokens & SVG icon set (#76):** Split `toge-slint/ui/main.slint` into focused `.slint` modules (`theme.slint`, `types.slint`, `components.slint`, `dialogs.slint`, `options.slint`, `results.slint`, `search.slint`, `main.slint`), introduced a unified WCAG >= 4.5:1 Light & Dark semantic `Theme` palette, and replaced Unicode glyphs with 25 monochrome vector SVG icons.

## [0.3.1] - 2026-12-23

### Added

- **`toge-slint` CLI flags (#71):** Added `--version`/`-V` and `--help`/`-h` flags to `toge-slint` before Slint backend initialization so headless environments and scripts can inspect the desktop binary without requiring a display server.

### Changed

- **Faster `path:` queries with zero permanent RAM (#72):** Added per-directory straddle pruning (`MEMO_PATH_MAY_STRADDLE`) in `DirMemo`, direct leaf matching for slash-free `path:` filters, scalar-first filter ordering (`file:`, `folder:`, `size:`, `dm:`, `dc:`, `da:`), and zero-allocation unseeded scanning in `match_query` — speeding up `size:`/`dm:` + `path:` queries by 12–23× and bare `path:`/`dupe:`/`fuzzy:` queries by 2–2.8× on a 4M-entry index.

## [0.3.0] - 2026-12-23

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

## [0.2.5] - 2026-12-23

### Added

- **Theme setting (`System` / `Light` / `Dark`) (#62):** Added **Appearance → Theme** in `OptionsWindow` → General, persisted in `slint-ui.toml`, applied live across all open windows (`AppWindow`, `OptionsWindow`, `AboutWindow`, `AccessWindow`), and automatically re-rendering syntax-highlighted code/text previews while preserving the user's Wrap toggle.
- **Hotkeys & XDG `GlobalShortcuts` portal v2 improvements (#63):**
  - Track authoritative desktop-granted `trigger_description` values from `BindShortcuts`, `ListShortcuts`, and `ShortcutsChanged`, handle session `Closed` signals, reuse active portal sessions when bindings are unchanged, support portal v2 **Configure in Desktop…** (`ConfigureShortcuts`), and enforce bounded portal request timeouts.
  - Added punctuation & navigation key support (`,`, `.`, `/`, `;`, `-`, `=`, `[`, `]`, `Backspace`, `Left`, `Right`), default shortcuts for **Open options** (`Ctrl+,`) and **Toggle preview pane** (`Alt+P`), modifier guardrails for global and typing-active shortcuts, grouped **In-app** / **Systemwide** sections with **Reset defaults**, copyable compositor fallback commands, and live-synced context-menu shortcut hints.

### Changed

- **Optimized `inotify` performance & smooth `fanotify` transition (#61):** Seeded `inotify` watches from the existing index (skipping a redundant full filesystem walk), added `inotify` watch-count headroom warnings (>80% of `max_user_watches`), surfaced one-click `inotify` → `fanotify` upgrades in Options, replaced the Options toolbar label with a crisp vector settings gear icon, and guarded against startup/reconciliation races and symlink-ancestor watch leaks.
- **Config cleanup (#63):** Removed the unused `[keyboard]` section from `toge-core` (`toge-slint` uses `shortcuts.conf`), while keeping backward-compatible parsing that silently ignores legacy `[keyboard]` sections in existing `config.toml` files.

## [0.2.4] - 2026-12-23

### Added

- **Linux installer & desktop integration (#55, #59):** Bundled `install.sh` (local tarball and one-line remote install with SHA-256 verification), `uninstall.sh`, `.desktop` launcher entry, SVG icon, and interactive setup prompting for watch directories, watcher mode (`inotify` vs `fanotify`), login autostart (`toge-slint --background`), and size indexing.
- **Unprivileged hybrid watcher (#59):** Pure-`libc` `InotifyWatcher` fallback when `toged` starts without `fanotify` capabilities, giving first-time users live updates out of the box while keeping automatic `FanotifyWatcher` upgrade for `/` or large trees.
- **First-run & daily-use Slint UI (#56, #57, #59):** Live initial-indexing spinner/status, in-app "Live updates off" banner with verified sibling-only Polkit capability grants, `toge-slint --background` tray startup, main-window toolbar (Toggle Preview, Query Help `?`, Options), search Clear (`×`) and double-`Escape`, expanded tabbed `OptionsWindow` (General / Folders / Shortcuts), context-menu shortcut hints, and version display in `AboutWindow`.

### Changed

- **UI-to-daemon search latency (#54):** Direct session open with inline first page (`OpenSessionPage`), deferred 15 ms preview emission, 30 ms typing debounce, cached `config.toml` metadata, and zero idle UI wakeups — cutting typed search latency from ~102–129 ms to ~31–58 ms and per-search IPC from 3 connections / 4 requests to 1 / 1.
- Updated `README.md` and crate guides with Quick Install instructions, a query syntax quick reference, hybrid watcher documentation, and current repository links (#55, #59).

### Fixed

- Properly escape and parse `#`, `,`, `"`, and `\` inside `config.toml` string arrays, reload `toged` when saving configuration changes from `OptionsWindow`, and quote desktop `Exec=` paths containing spaces (#57, #59).
- Preserve `inotify` watch descriptors across same-batch directory delete/recreate and repair recursive watch coverage on `IN_Q_OVERFLOW` (#59).

## [0.2.3] - 2026-12-22

### Changed

- **Search & matching speed (#49):** Leapfrog + galloping trigram intersection, SIMD-accelerated case-insensitive substring matching (`memchr2`), stack scratch buffers during indexing, multi-term trigram seeding, and zero-allocation `path:`, `parent:`, and whole-word filters.
- **Indexing & UI speed (#49):** Parallel directory walking with zero-allocation globbing and per-page cached `ModelRc` rows in the Slint client for smoother scrolling and repaints.
- **Compact in-memory index (#51):** Deduplicated parent-directory table, contiguous name arena, block-skip delta-varint trigram posting lists, fast integer hash tables, and streamed `Index::load` — cutting index storage and daemon RSS by ~50% while preserving on-disk format compatibility.
- **Daemon concurrency & fanotify (#51):** Concurrent index reads via `RwLock` with lock-free status counts, and a bounded LRU directory handle cache in the fanotify watcher to reduce syscalls during write bursts.

### Fixed

- Move the filter dropdown beside the search bar and hide redundant option checkboxes in the Slint client (#42).
- Reject duplicate paths and inconsistent extension buckets when loading persisted index files (#51).

## [0.2.2] - 2026-10-01

### Added

- Slint search controls for case, whole-word, path, and regex matching, plus
  file-type presets that edit the raw query and stay in sync with typed modifiers.
- Immediate-parent and depth query filters, quoted filter values, and hidden-name
  attribute matching.
- CLI JSON Lines output (`--json`/`-jsonl`), nonblocking readiness checks
  (`--no-wait`), and `--` to separate query text from options.
- Noctalia launcher plugin with file search, daemon progress, index rebuilding,
  and an optional action to open the Slint client.
- Slint Options window for recording, clearing, and saving application shortcuts,
  plus systemwide window shortcuts through the desktop Global Shortcuts portal.
- Selected-file previews for images, SVG, PDFs, text/code, office documents,
  spreadsheets, audio metadata/artwork, and sampled video stills using optional
  installed tools; reuse of valid freedesktop thumbnails.

### Changed

- PDF previews render at the pane's physical pixel width, load the visible page
  before neighboring pages, and support scrolling through the document.
- Text/code previews show line numbers, wrapping controls, horizontal scrolling,
  keyboard navigation, copying, and optional syntax colors from `bat`/`batcat`.

### Fixed

- Recognized unsupported search filters and attributes report errors instead of
  silently accepting them; regex matching respects the case setting.
- A leading `!` negates search terms instead of matching it literally.
- Extension filters and file-type presets match uppercase extensions, including
  restored indexes; narrow Slint windows retain horizontal result scrolling.
- Video previews display the first frame while samples load and keep it visible
  if duration inspection or sampling fails.
- Slint keeps selected-file details and a compact result summary on one footer
  row, eliding long details to keep status visible.

### Removed

- The unused `exclude_fstypes` (`[roots]`) and `interval_secs` (`[polling]`) config options. Existing config files that set them still load; the values are ignored.
- The CLI flags `-pause`/`-more` and `-config`, which were parsed but had no effect. Passing them is now an unknown-flag error.
- The preview Support button, its popup, and unused diagnostic summary.

## [0.2.1] - 2026-09-28

### Fixed

- fix: reject unrepresentable index paths and enable pedantic clippy lints (#36)

## [0.2.0] - 2026-09-27

### Added

- Experimental Slint Linux desktop client with paged search results, keyboard navigation, file actions (including trash and permanent delete), preferences, multiple windows, and tray integration.
- Daemon result sessions with progressive previews, bounded page fetching, cancellation, and reconciliation after filesystem changes.
- Slint binary and usage guide in x86_64 and ARM64 release archives, alongside the matching CLI and daemon.
- CLI `--stream` for streaming results in index or sorted order with final totals.
- Live-updates access prompt and `scripts/setcap-toged.sh` for granting the daemon's fanotify capabilities.

### Fixed

- Instance isolation for multiple daemon sockets and large selection actions beyond the display cache.
- Search and sorting performance, metadata refresh, and daemon readiness handling.
- Removed stale indexed descendants when a configured root is deleted or moved.
- Prevented stalled preview readers from holding the shared index lock.
- Made concurrent index saves use separate temporary files so published indexes remain complete.

### Changed

- Updated serde to 1.0.229 (#28), serde_json to 1.0.151 (#29), libc to 0.2.189 (#30), and time to 0.3.55 (#33).
- Updated the stale-issue action to v11 (#32).
- CLI and daemon version output now follows the compiled workspace version.

### Removed

- The Tauri desktop GUI and its DEB, RPM, and AppImage packages. The Slint client in the binary archive replaces it; built-in global shortcuts, autostart, settings editing, and diagnostics are not yet available there.

### Notes

- Keep the bundled daemon beside the Slint executable. Older daemons do not support result sessions.

## [0.1.16] - 2026-07-21

### Changed

- chore(deps): Bump regex from 1.13.0 to 1.13.1 (#26)

## [0.1.15] - 2026-07-13

- No notable changes; this release only carried release automation updates.

## [0.1.14] - 2026-07-13

- No notable changes; this release only carried release automation updates.

## [0.1.13] - 2026-07-13

- No notable changes; this release only carried release automation updates.

## [0.1.12] - 2026-07-13

### Changed

- chore(deps): Bump regex from 1.12.4 to 1.13.0 (#19)

This version was released without a Git tag.

## [0.1.11] - 2026-07-10

- No notable changes; this release only carried release automation updates.

## [0.1.10] - 2026-07-06

- No notable changes; this release only carried release automation updates.

## [0.1.9] - 2026-07-06

- No notable changes; this release only carried release automation updates.

## [0.1.8] - 2026-07-06

### Changed

- Adjusted the release workflow (#14)

This version was released without a Git tag.

## [0.1.7] - 2026-07-05

- No notable changes; this release only carried release automation updates.

## [0.1.6] - 2026-07-05

- No notable changes; this release only carried release automation updates.

## [0.1.5] - 2026-07-05

- No notable changes; this release only carried release automation updates.

## [0.1.4] - 2026-07-05

- No notable changes; this release only carried release automation updates.

## [0.1.3] - 2026-07-05

- No notable changes; this release only carried release automation updates.

## [0.1.2] - 2026-07-05

- No notable changes; this release only carried release automation updates.

## [0.1.1] - 2026-07-05

### Changed

- chore(deps): Bump peter-evans/create-pull-request from 7 to 8 (#4)
- chore(deps): Bump actions/github-script from 8 to 9 (#3)
- chore(deps): Bump softprops/action-gh-release from 2 to 3 (#2)
- chore(deps): Bump actions/checkout from 4 to 7 (#1)

### Fixed

- Fixed `needled` readiness semantics so queries fail until the initial index is ready, and taught `ndl` to wait for daemon readiness before issuing search requests
- Moved daemon reindex work out of the global state mutex to avoid blocking all requests during full rebuilds
- Fixed Linux inotify path resolution to use watch descriptors directly, which corrects delete handling and duplicate-basename collisions across watched directories
- Added watcher health reporting to daemon status, including watch coverage, watch failures, and inotify overflow counts
- Triggered full daemon reindex after inotify overflow so stale watcher state is repaired instead of silently persisting
- Reduced watcher startup lock contention and expanded tests around daemon readiness and wd-based watcher resolution

## [0.1.0] - 2026-07-03

- Initial public workspace structure for `needle-core`, `needled`, and `ndl`
- Initial open source project scaffolding

[Unreleased]: https://github.com/fishdaa/toge/compare/v0.4.2...HEAD
[0.4.2]: https://github.com/fishdaa/toge/compare/v0.4.1...v0.4.2
[0.4.1]: https://github.com/fishdaa/toge/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/fishdaa/toge/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/fishdaa/toge/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/fishdaa/toge/compare/v0.2.5...v0.3.0
[0.2.5]: https://github.com/fishdaa/toge/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/fishdaa/toge/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/fishdaa/needle/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/fishdaa/needle/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/fishdaa/needle/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/fishdaa/needle/compare/v0.1.16...v0.2.0
[0.1.16]: https://github.com/fishdaa/needle/compare/v0.1.15...v0.1.16
[0.1.15]: https://github.com/fishdaa/needle/compare/v0.1.14...v0.1.15
[0.1.14]: https://github.com/fishdaa/needle/compare/v0.1.13...v0.1.14
[0.1.13]: https://github.com/fishdaa/needle/compare/v0.1.11...v0.1.13
[0.1.11]: https://github.com/fishdaa/needle/compare/v0.1.10...v0.1.11
[0.1.10]: https://github.com/fishdaa/needle/compare/v0.1.9...v0.1.10
[0.1.9]: https://github.com/fishdaa/needle/compare/v0.1.7...v0.1.9
[0.1.7]: https://github.com/fishdaa/needle/compare/v0.1.6...v0.1.7
[0.1.6]: https://github.com/fishdaa/needle/compare/v0.1.5...v0.1.6
[0.1.5]: https://github.com/fishdaa/needle/compare/v0.1.4...v0.1.5
[0.1.4]: https://github.com/fishdaa/needle/compare/v0.1.3...v0.1.4
[0.1.3]: https://github.com/fishdaa/needle/releases/tag/v0.1.3
