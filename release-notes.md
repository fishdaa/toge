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
