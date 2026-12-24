# Toge UI

Linux desktop client for the `toged` daemon. Uses Rust, Slint 1.17.1, Winit and
the software renderer. Release archives include `toge-ui` alongside the CLI
and daemon.

The binary was named `toge-slint` through v0.4.1. Installers and packages keep a
`toge-slint` symlink to `toge-ui`, so existing keybinds and scripts keep working.

Download the archive for your Linux architecture from GitHub Releases, extract
it, and run `./install.sh` for desktop integration (or `./toge-ui` directly).
Keep the bundled `toged` next to it so the client uses a daemon with the matching session protocol.
This guide describes the current checkout; see
[Unreleased](../CHANGELOG.md#unreleased) for features added after the latest
stable tag.

`toged` provides live filesystem updates out of the box via unprivileged
`inotify` watches for normal user trees. For whole-filesystem (`/`) indexing or
very large trees that exceed `fs.inotify.max_user_watches`, upgrade to
`fanotify` by granting the daemon's capabilities with the libcap tools:
`sudo setcap cap_sys_admin,cap_dac_read_search+ep ./toged`, or click
**Enable live updates** in the in-app banner when `toge-ui` detects that
live updates are unavailable (uses Polkit `pkexec` and restarts `toged`, or
click **Dismiss** to hide the banner). Rebuilding or replacing the daemon
removes these capabilities. See the
[daemon guide](../toged/README.md#capabilities) for source-checkout setup.

```bash
make gui                  # isolated development daemon and settings
make gui-release          # same, optimized
```

The launcher rebuilds both binaries and runs the executable paths reported by
Cargo, including custom target directories. It prints both paths before launching
and requires Python 3 to read Cargo's build messages.

The launcher keeps settings in `${XDG_CONFIG_HOME:-$HOME/.config}/toge-dev/slint/toge`
(with `TOGE_DEV_PROFILE` and `TOGE_DEV_CONFIG_ROOT` overrides). The saved index
persists in `${XDG_STATE_HOME:-$HOME/.local/state}/toge-dev/slint/toge/index.bin`;
`TOGE_DEV_STATE_ROOT` overrides the `toge-dev` root. Debug and release launches
share the index within each profile. Cached results are loaded on subsequent
launches while filesystem changes are reconciled in the background. Only the
temporary socket directory is removed on exit, and only the launcher's daemon
is stopped. One launch can use each profile at a time; use a different
`TOGE_DEV_PROFILE` for a concurrent session. The launcher requires `flock`.
After building, the launcher checks the daemon's fanotify capabilities before
starting it. If they
are missing, a native Slint dialog asks whether to enable live updates. Clicking
**Enable live updates** opens the system's Polkit authentication dialog; Toge does
not collect passwords. The launcher verifies access before starting the daemon.
Cancelling setup stops the launch without granting access. Cargo relinking removes
file capabilities, so rebuilt daemons may need approval again.

The approval flow requires libcap tools (`getcap`/`setcap`), `pkexec`, and a running
graphical Polkit authentication agent. An unchanged, already authorized binary
skips the dialog. Manual setup remains available via `scripts/setcap-toged.sh`.

This check verifies file capabilities; kernel policy, containers, or filesystem
restrictions can still prevent fanotify watches at runtime.

To use your normal configuration and daemon:

```bash
cargo build --release -p toge-ui -p toged
./target/release/toge-ui
```

The app connects to `TOGE_SOCKET` or the usual XDG state socket, and starts `toged`
from its executable directory or PATH if absent. An independent daemon keeps
running after the GUI exits.

One GUI process runs per daemon socket. It listens on `toge-slint-<socket-id>.sock` (the
name is kept from before the rename) beside the
daemon socket, and later launches hand their request to it and exit:

```bash
toge-ui                # show the current window
toge-ui --new-window   # open another search window
toge-ui --toggle       # hide the current window, or show it again
toge-ui --hide         # hide the current window
toge-ui --background   # start in the tray/background without opening a window
toge-ui --query "ext:pdf report"             # search for a text
toge-ui --in-folder ~/Documents              # search in a folder and its subfolders
toge-ui --in-folder . --query todo --new-window
```

`--query` replaces the search of the current window, or starts Toge with it, and takes
the text as it is, also when it starts with a dash. `--in-folder` searches for
`under:"/home/you/Documents"`, after following links in the path: only what is in that folder
or its subfolders is found, and filters in `--query` can narrow that but not widen it. Folders with a quotation mark (`"`) in their path are refused,
because the query syntax cannot express them. Wrong options end with status 2. On Wayland
the compositor decides whether a window that is already open gets the focus.

With no GUI running, show, new-window, and toggle start one; hide has no effect;
`--background` starts `toged` and keeps `toge-ui` running hidden in the tray with
global shortcuts registered, without flashing a window on login (if a GUI instance is
already running, `--background` leaves it unchanged).
The commands can also be bound in a compositor (for example niri `spawn`). Ctrl+N
opens a new window from inside the app, Ctrl+, opens Options, Ctrl+Shift+F opens the
advanced search, and Alt+P shows or hides the preview pane. Each window has its own query, results, selection and
daemon session; table sort and column widths are shared. Toggle acts on the most
recently opened window and keeps its query and results while hidden. Closing a
window discards it; the GUI exits when no window, including hidden ones, remains, unless
the tray icon is registered.

The tray icon uses the freedesktop StatusNotifierItem protocol over D-Bus (KDE, most
Wayland panels such as Waybar or Noctalia, and GNOME with the AppIndicator extension).
Clicking it shows the current window; its menu offers Show Window, New Window, Toggle
Window, About Toge, Options… and Quit. While the icon is registered, closing the last window keeps
the GUI running in the tray, and Quit exits. Without a StatusNotifierItem host, or if the
host goes away while no window is open, the GUI exits as before.

## Desktop search

GNOME Shell and KRunner ask Toge for results over D-Bus, at the name
`io.github.fishdaa.Toge.SearchProvider`. The desktop starts `toge-ui --search-provider` for
that; it opens no window, needs no running Toge, and exits after 90 seconds without a
search. The packages and `scripts/install.sh` install its files:

| File in `/usr/share` | For |
| --- | --- |
| `dbus-1/services/io.github.fishdaa.Toge.SearchProvider.service` | D-Bus, to start the program |
| `gnome-shell/search-providers/io.github.fishdaa.Toge.search-provider.ini` | GNOME Shell |
| `krunner/dbusplugins/toge-krunner.desktop` | KRunner |

- A search needs two characters or more and lists up to 20 results: names that start with the
  text first. Searches over 4 KiB find nothing. All query syntax and your custom filters work, for example `ext:pdf report`.
- Opening a result starts its default app and counts for `runcount:`, unless counting is off.
- In KRunner, a result also has **Open containing folder** and **Search in Toge**, which
  opens the search that found it. In
  GNOME, activating the Toge icon beside the results opens the search in Toge.
- `toged` is started if needed, but only once there is an index: open Toge first to
  choose the folders. A search gives up after 1.5 seconds, for example while the index loads.
- Turn it off in GNOME under Settings → Search, or in KDE under System Settings → Plasma
  Search.
- GNOME Shell only reads system folders. After `install.sh` with a prefix in your home folder,
  copy the `.ini` file to `/usr/local/share/gnome-shell/search-providers/` (the installer prints
  the command) and log in again.

To see what the desktop gets, without installing anything:

```bash
toge-ui --search-provider &
gdbus call --session --dest io.github.fishdaa.Toge.SearchProvider \
  --object-path /io/github/fishdaa/Toge/SearchProvider \
  --method org.gnome.Shell.SearchProvider2.GetInitialResultSet "['report']"
```

“Search in Toge” in file managers is described in
[file manager menus](../integrations/file-managers/README.md).

## Build

Build requires Rust and Linux development
libraries for Winit rendering (including fontconfig and xkbcommon).
Use the repository's pinned Rust toolchain; Slint 1.17.1 requires Rust 1.92
or newer.
No Node, WebKit or Qt is needed for the Slint build. Runtime file actions use
`xdg-open` and `gio trash`; the clipboard supports Wayland and X11 directly.

Type the existing query syntax (`ext:pdf`, `folder:`, `path:src`, etc.). Search is
initially debounced by 30 ms; Enter in the search field submits immediately.
Click the clear (`×`) button inside the search field to clear the query and
return focus to the search input. Pressing `Escape` dismisses any open overlay
(query help, context menu, or inline rename) or clears a non-empty search query;
pressing `Escape` a second time when the search field is empty hides/dismisses
the window.

Files and folders you open from Toge, the desktop search or the Noctalia plugin are counted, so that `runcount:>0` finds them again,
also with the `toge` command. `sort:run-count-desc` puts the most opened first; like any
`sort:`, it gives way to a column order chosen in the table. Turn counting off or clear
the counts in Options → General. `rc:last10mins` lists what changed on disk while
the daemon was watching.

The activity rail on the left edge holds, from the top:

- **Search**: focuses the search field
- **Bookmarks**: saves the current search under a name, applies a saved search, or
  deletes one (stored in `toge/bookmarks.toml`; saving an existing name updates it)
- **Filters**: `Everything`, `Audio`, `Compressed`, `Document`, `Executable`, `File`,
  `Folder`, `Picture`, `Video`, or `Code`. A choice replaces the type filters in the
  query and leaves other terms and quoted literals alone. Your own filters follow; choosing
  one puts it in the query or takes it out. Up, Down and Enter work too. **Save search…**
  makes a filter of the current search, and **Manage…** opens them in Options
- **Advanced search** (Ctrl+Shift+F): opens a form that writes the query

and, from the bottom: **Options** (Ctrl+,), **Query syntax help** (which also opens
About), **Export results**, **Preview** (Alt+P, remembered in
`toge/slint-ui.toml`), and **Show as thumbnails** or **Show as list**.

The **advanced search** has fields for words and matching options, folder, type and
extensions, size, date, content, and media metadata, which is folded away at first. The
query appears below them as you type. Words are searched for as text, so `size:` or
`rust:` in them is no filter; quotes keep words together, and `*` and `?` are wildcards.
With **Regular expression**, **This expression** is one expression, while **Any
expression** and **No expression** hold one per word (**Exact phrase** stays plain text).
Folders may start with `~`; with **Include subfolders** on, **Located in** emits `path:`
(matching anywhere that folder path appears in a file’s path, including bare names such as
`src`), while unchecking it emits `parent:` for that exact folder only. Mistakes are shown next to their field and hold back the search. Enter or
**Search** replaces the search in the window the dialog was opened from, Escape or
**Cancel** leaves it alone, and **Reset** empties the form. It keeps what you entered until
Toge exits.

The search field has a switch for each search option: `Aa` match case (`case:`), `ab`
whole words (`ww:`), `.*` regular expression (`regex:`), and `/` match the path
(`path:`). They edit the query, and follow it when you type a modifier yourself.

Filters in the query, such as `ext:`, `dm:`, `size:`, `path:"my dir"` or a chosen file
type, are listed below the search field. A custom filter is one entry with its name. The `×` of a filter removes it from the query.
When nothing matches, **Clear search** empties the search.

Drag the divider beside the preview pane to resize it, or double-click it for the
default width. The width is remembered in `toge/slint-ui.toml`. The pane's header has
buttons to open the file, reveal it in its folder, copy its path, and show Properties;
they act on the file shown, also when more rows are highlighted.

**Show as thumbnails** turns the results into a grid. **S**, **M** and **L** above it set
the size of the tiles, and the headings beside them sort as in the list. The view and size
are remembered as `view_mode` in `toge/slint-ui.toml` (`list`, `grid-small`,
`grid-medium` or `grid-large`) for windows opened later. Left, Right, Up and Down move
between tiles, Home and End go to the first and last result, and PageUp and PageDown move
by the rows that fit. Opening, highlighting a range, renaming, the context menu and the
preview pane work as in the list. Matched text is not tinted in the grid.

Images, SVG, videos and PDFs (the first page) get a thumbnail, with the tools and limits
listed under previews below. Everything else, and a file that cannot be read, shows the
icon of its type. Two threads per window decode the tiles in view and one row on either
side; scrolling on, another search or another size drops what is still waiting. Each
window has a cache for the pixels of up to 32 MiB of thumbnails, from which the least
recently used go first. That is not a limit on all memory: thumbnails just finished or
still on screen, and what the decoders need for the full-size files, can come on top of
it. Nothing is written to disk. A changed file gets a new thumbnail, also when another
file of the same size and time took its place; a desktop thumbnail made before the change
is not used for it.

Matched text is tinted in the Name column, and in the Path column when `path:` is
part of the search, including what a `regex:` search matched. Only rows on screen
are examined, so large result lists scroll as before.

Alt+Up and Alt+Down in the search field step through the last 50 searches and back
to what was being typed. Searches are remembered on Enter or after a short pause,
in `${XDG_STATE_HOME:-$HOME/.local/state}/toge/history.txt`; delete the file to
clear them. Both keys can be changed in Options → Shortcuts.

Typing a filter such as `so` or `dm:` lists matching filters, your own macros first, or common values below
the search field. Tab moves through the list (or inserts its only entry), Enter
inserts the chosen entry, and Escape closes the list. Until Tab chooses an entry,
Enter still searches and Up/Down still move through the results.

While `toged` is building or loading its index on first run, `toge-ui` shows
an indexing progress spinner and live status message until results are ready.
If the watcher is degraded (for example if `inotify` exceeds
`max_user_watches`), an in-app warning banner offers **Enable live updates**
(via Polkit `pkexec`) or **Dismiss**.

An empty search lists all indexed entries, unless **Home search** in Options → General
says otherwise: it can list nothing until you type, or run a search of your own such as
`rc:today`, and sort either list in its own order. Clicking a column heading sorts the
list as usual. The switches in the search field alone still count as an empty search. Use Up/Down in the table, Enter
or double-click to open, and Ctrl+L to return to the search field. Right-click a
row for Open, Open with…, Open folder, Open in terminal, Copy path, Copy filename,
Cut, Copy, Rename, Batch rename (with two or more items highlighted), Delete, Delete
permanently, Exclude folder from index, and Properties. Ctrl+C copies
the file, Ctrl+X cuts it, and Ctrl+Shift+C copies its path. Paste files in your file
manager; Cut moves the source only when pasted. File clipboard formats support
GNOME and KDE file managers. Shift+click, Shift+arrow, Shift+Home/End and
Shift+PageUp/PageDown highlight a range. Actions resolve uncached rows from the daemon, including ranges
larger than the display cache; if the result order changes while loading the
selection, select the items again and retry. F2 or Rename edits the Name cell in place; Enter
saves and Escape cancels. Clicking elsewhere cancels an uncommitted rename.
Delete moves the selected items straight to Trash without confirmation. Restore
them from your file manager’s Trash if needed. Shift+Delete (or **Delete
permanently…**) skips the Trash: it asks for confirmation first, then removes the
file, or a folder with all its contents. Enter confirms and Escape cancels. A
symlink is removed itself, never its target. Rename never replaces an existing
destination, and a successful rename keeps the renamed item selected. After a
rename, trash, or permanent delete, the daemon re-reads the affected paths, so the list updates even
without the filesystem watcher. Open About from the query syntax help or the tray menu.

**Properties** (Alt+Enter, also from the search field) shows the current item's name,
full path, type, size, permissions, owner and group, link target, and created,
modified, and accessed times. **Compute SHA-256** hashes a file in the background;
the same button cancels it, then copies the result. For a symbolic link the dialog
describes the link itself, and the hash is that of the file it points to.

**Batch rename…** replaces text in the names of up to 1,000 highlighted items. The
text is matched literally, including letter case. The dialog lists every name before
and after, and does not rename anything while a new name is invalid, already exists,
or is given to two items. If a rename fails, the earlier ones are undone. Items may
swap or shift names.

**Open with…** shows the desktop's app chooser through the OpenURI portal, or opens
the default app when there is no portal. **Open in terminal** starts `$TERMINAL`,
or else the first installed terminal it knows, in the selected folder or the
folder of the selected file. **Exclude folder from index** adds that folder's path
to the excluded folders in `config.toml` and restarts `toged`; undo it in Options →
Folders. It refuses folders that contain an indexed folder or your home folder.

**Export results** on the rail saves all results, in the order shown, as CSV, TSV or
JSON. The desktop's file chooser (the FileChooser portal) asks where to save.
Cancelling or closing it, or leaving it open for five minutes, cancels the export and
writes nothing. Only when the desktop has no reachable file chooser does the file go
to `toge-export-<time>` in your Downloads folder (`XDG_DOWNLOAD_DIR`, or the home
folder without one). Only you can read the file. Sizes are in bytes. Times are UTC in CSV and TSV, and
Unix seconds in JSON.

Dragging files out to other apps is not available: Slint 1.17.1 only supports
drags within its own windows. Use Copy, then paste in the other app.

Clicking a row moves keyboard focus to the table. Up/Down, PageUp/PageDown and
Home/End then move the selection, loading distant rows as needed.

The resizable right pane previews common images, SVG, PDF pages, DOC, DOCX, ODT,
and RTF documents, folders, and archives. PDFs render at the viewport's physical pixel
width, including display scaling, and re-render after resizing settles.
The visible page appears before adjacent pages are prefetched. Scroll through
pages or use the Previous/Next buttons beside the `Page X / Y` indicator; there
are no zoom or Fit controls.

A line below images and videos shows the source dimensions (and duration for
videos), format, and file size. Dimensions are omitted when the renderer does not
report them, as for SVG.

Folders show how many items, subfolders, and files they contain, the total size of
the files directly inside, and the children, most recently changed first. At most
200 entries are read; counts then end in `+`, and "most recent" covers only those.
Links are listed but not followed.

ZIP, 7z, and TAR archives (plain, gzip, bzip2, xz, or zstd) show the number of
entries, their unpacked size, and the first 200 entries. Nothing is extracted.
Compressed TARs are read only as far as needed for those entries.

Each window keeps up to 24 finished previews, within 32 MiB, in memory. Returning
to an unchanged file shows its preview at once, without the 75 ms wait that lets
keyboard navigation settle. A changed modification time or size discards the entry.
Folder listings are refreshed after the cached one appears. Videos are not cached.

Searches such as `width:>=1920`, `orientation:portrait`, `duration:>5m` or
`artist:"Miles Davis"` find media by their metadata. Suggestions offer common values, each
filter becomes a removable pill, and a `!` before it, as in `!artist:x`, turns it around.
See [Media metadata](../toged/README.md#media-metadata) for the supported formats.

With a `content:` search, a text preview scrolls to the first matching line, tints
it, and names its number above the text. Only the previewed part of the file counts.

Text and code show line numbers and preserve indentation. Code starts with
wrapping off and supports horizontal scrolling; prose starts with wrapping on.
Use the Wrap button to switch, and Copy to copy the preview text. Click inside
the text pane for arrow keys, PageUp/PageDown, Home/End, and Ctrl+C. Selecting
another file resets both scroll directions. Optional `bat`/`batcat` supplies
syntax colors; without it the same view shows plain text. Source text is bounded
to 64 KiB; displayed lines are bounded to 1,024 columns, with a truncation label.

XLSX and ODS show bounded sheet data using Python 3's standard library: up to
eight sheets, 200 rows and 30 columns per sheet. The view shows stored values,
not recalculated formulas or original cell formatting. LibreOffice page rendering
is a fallback when data extraction fails.

Audio files show FFprobe metadata and embedded artwork, without playback.
Videos (including MP4, MKV, WebM, MOV, and AVI) show five sampled still frames in
a repeating cycle. The first frame appears before duration inspection and sample
seeking; it remains visible if sampling fails. The loop stops when selecting another file or hiding the
window. GIFs show one frame. Additional image codecs such as AVIF and HEIC work
when an installed renderer supports them.

Existing freedesktop thumbnails under `$XDG_CACHE_HOME/thumbnails` (normally
`~/.cache/thumbnails`) appear before a fresh render. The cache reader validates
`Thumb::URI`, `Thumb::MTime`, and optional source size, and tries the largest
available thumbnail first. It also handles otherwise unsupported file types
when a valid thumbnail exists. PDF cache images apply only to page one and must
be at least as wide as the viewport. Toge reads this cache without modifying it.

Previews use installed tools:

- PNG, JPEG, GIF, WebP, and BMP images: decoded in the app, without any tool. Files
  that fail to decode go to the tools below.
- Other images: FFmpeg (`ffprobe` and `ffmpeg`), then ImageMagick (`magick` or
  `convert`) or GraphicsMagick (`gm`).
- SVG: `resvg` or `rsvg-convert` first, then the image backends.
- Video stills: FFmpeg decodes the first frame, then five samples once, within 640 × 640 pixels, and
  cycles those images. Audio is not decoded. Large video files have no image
  source-size limit; finite duration and bounded source dimensions are required.
- Audio metadata and cover art: `ffprobe` and `ffmpeg`.
- PDFs: Poppler (`pdftoppm`, with `pdfinfo` for page count), then MuPDF (`mutool`).
- Embedded office thumbnails: `gsf-office-thumbnailer` for DOC, DOCX, and ODT.
  Blank or missing thumbnails fall through to the next backend.
- Office page layout: LibreOffice (`soffice`, `libreoffice`, or `lowriter`)
  converts to a temporary PDF for a first-page preview.
- Office text when page rendering is unavailable: Python 3's standard library,
  then `unzip` with `xmllint` for DOCX/ODT; `catdoc` for DOC/RTF.
- Sheet data: Python 3's standard library.
- ZIP and TAR listings: Python 3's standard library (with `zstd` for `.tar.zst`),
  then `unzip` or `tar`. 7z listings: 7-Zip (`7z`, `7zz`, or `7za`).
- Code colors: optional `bat` or `batcat`; no Rust syntax-parser dependency.
  Fontconfig (`fc-match`) selects the installed monospace font.

Tool availability is detected once per process; restart after installing another
backend. Each backend is optional. Unsupported or unreadable files show a message;
selected-file metadata stays in the footer. Enter or double-click opens the
desktop's default viewer through `xdg-open`.

Conversion runs off the UI thread and cancels when selection changes. Source
limits are 32 MiB for raster images, 4 MiB for SVG, and 64 MiB for PDFs and office
documents. Images fit within 1,200 × 1,200 pixels. PDF bitmap width is bounded to
1,200 pixels. Image/PDF rendering times out after eight seconds, office conversion
after ten, and optional code highlighting after two.

Column headers sort in the daemon, using cached whole-index name and path
orders, so sorting a million matches takes milliseconds. Size and modified time sort numerically.
Sorting clears the selection and returns the list to the top. The sort column
and direction are saved in `toge/slint-ui.toml` under the active XDG configuration
directory and restored, including the header arrow, on launch. Resized Name,
Path and Size column widths are saved to the same file once a drag settles and
restored on launch; Modified fills the remaining width. Selection follows
the full path when search results are replaced or refreshed.

The footer stays on one row. With a selected result it shows the file's name,
size, modified time and parent path, alongside its position and the result
count and total size (for example `1 of 250 | 12.0 MB`). Long details are elided.
Without a selected result it shows the search summary and daemon index status.
Loading, action and error messages use the same status area; unavailable size
metadata is labelled explicitly.

Results live in the daemon. Each search opens a *result session* on its own
connection: the daemon keeps the matching index IDs (4 bytes per match) and the
GUI fetches only the 256-row pages the table displays, plus the adjacent page.
At most 16 pages are kept, so GUI memory does not grow with the match count.
Rows not yet fetched render blank until their page arrives. The exact total is
shown as soon as the query finishes. There is no display cap.

While a session is open the GUI asks the daemon once a second whether the index
changed. Additions are picked up at most once a second, or less often for
expensive queries. Removals always rebuild the results before any more rows are
served, because they renumber index IDs.

Editing a query or closing the GUI immediately shuts down the active session
socket, which discards the daemon's copy of the results. Stale responses are
ignored. The daemon holds its index lock only while answering one request, never
while writing to the socket. Use a daemon built with session support; older
daemons display an instruction to restart or rebuild `toged`.

Connection/indexing errors appear in the status area; Retry resubmits the current
query. Session requests have a 30-second read timeout; status checks have a
two-second timeout and retry while the daemon is busy, within the readiness
deadline.

**Options** (from the rail, tray menu, or Ctrl+,) opens a separate tabbed
`OptionsWindow` with five tabs:

- **General**: choose the UI **Theme** (`System`, `Light`, or `Dark`, saved to
  `toge/slint-ui.toml` and applied live to all windows and syntax-highlighted
  code previews), hide the search window after opening a result (off by default;
  without a tray icon the window closes instead), choose the **Home search**, toggle login autostart (`toge-ui --background` in
  `$XDG_CONFIG_HOME/autostart/toge.desktop`), and configure daemon indexing
  options (such as size metadata indexing) saved to `toge/config.toml`.
- **Folders**: add or remove watched indexing roots and exclusion rules in
  `toge/config.toml` and trigger a reindex.
- **Filters**: name searches to use them again. A filter has a name, an optional macro
  (`rust` for `rust:` and `rust:parser`) and a search, which may use other macros.
  Mistakes are pointed out while typing. Filters are saved to `toge/filters.toml`, only
  readable by you, and apply to open windows at once. If you edited the file by hand and
  part of it is not understood, the other filters keep working and the tab does not
  write the file until you correct it. A filter that another filter or the home search
  uses cannot be deleted. See the [query syntax](../README.md#custom-filters).
- **Shortcuts**: manage **In-app** and **Systemwide** shortcuts. Click Record and
  press a key combination to change one; bindings are saved to
  `toge/shortcuts.conf` under the active XDG configuration directory. Press Escape
  to cancel recording, or click Clear to disable a binding. **Reset defaults**
  restores every binding, which also leaves the systemwide ones unassigned.
  Changes apply to all open windows, including the keys shown in the results
  context menu. Letters, digits, `, . / ; - = [ ]`, F1–F12, and navigation and
  editing keys can be bound. Duplicate bindings in the same scope are rejected.
  Systemwide shortcuts, and in-app ones that also work while typing (focus search,
  advanced search, new window, open options, toggle preview), need Ctrl, Alt, Meta, or a function key.

  Systemwide shortcuts for showing, hiding, toggling, and opening a new search
  window use the desktop Global Shortcuts portal when available. The desktop can
  grant a different key than the requested one; its shortcut settings are
  authoritative. Each row shows the granted key (for example
  `Desktop: Ctrl+Space`) and follows changes made in the desktop's settings. With
  version 2 of the portal, **Configure in Desktop…** opens those settings.

  On desktops without the portal, the tab shows the commands to bind in your
  compositor (`toge-ui --toggle` and `toge-ui --new-window`), each with a
  **Copy command** button. For niri development launches, bind the saved key
  in `~/.config/niri/config.kdl` to the helper, which discovers the launcher's
  temporary socket for the active profile:

```kdl
Ctrl+F10 { spawn "python3" "/path/to/toge/scripts/toggle-slint-dev.py"; }
```

Use the absolute checkout path in the binding. `TOGE_DEV_PROFILE` selects a
nondefault development profile. Niri handles the key even while Toge is hidden.

- **Diagnostics**: the daemon connection, index size, metadata settings, watcher
  backend and watch headroom, capabilities, and shortcuts portal. It refreshes
  while open; **Copy report** copies everything as text for a bug report. The
  report contains folder paths. `toge doctor` is the command-line counterpart.

Toge uses the app ID `toge` on Wayland and X11, matching `toge.desktop`, and
registers it with the desktop portal so that systemwide shortcuts also work when it
is started from a terminal. The portal requires `toge.desktop` to be installed.

Slint is used under its Royalty-free Desktop, Mobile, and Web Applications license;
the About dialog includes the `AboutSlint` attribution. See
[Slint's license notice](https://github.com/slint-ui/slint/blob/v1.17.1/LICENSE.md).
Toge source remains Apache-2.0.

Validation and benchmark results are tracked in [validation.md](validation.md).
