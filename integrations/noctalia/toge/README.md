# Toge File Search

Search the [toge](https://github.com/fishdaa/toge) file index from the
Noctalia launcher. The toge daemon keeps the index up to date, so results show
up as you type, even across hundreds of thousands of files.

## Plugin

| Field | Value |
| --- | --- |
| ID | `fishdaa/toge` |
| Entries | Launcher provider: `launcher` |
| Launcher Prefix | `/toge` |

## Requirements

- Noctalia with plugin API 26, first in `v5.0.0-beta.9`.
- `toge` on `PATH`, `v0.3.0` or newer. With an older one, the launcher shows
  "toge is too old for this plugin" instead of results. Recent changes, run counts, custom
  filters, media filters and **Open in Toge** need a version after `v0.4.2`.
- `toged`, the toge daemon, on `PATH` or installed next to `toge`. `toge`
  starts it on first use. The DEB and RPM packages, the PKGBUILD and the binary
  archives of a [release](https://github.com/fishdaa/toge/releases) include
  `toge`, `toged` and `toge-ui`.
- Optional: `toge-ui`, the Toge window, for the **Open Toge** and **Open in Toge** rows.
- `xdg-open`, used to open results.
- `sleep`, used as a one-second timer while the index is still building.

## Usage

Open the launcher and type `/toge` followed by a query:

```
/toge report ext:pdf
/toge folder: src
/toge regex:^main\.rs$ sort:modified-desc
/toge rc:last10mins
/toge pic: width:>=1920 orientation:landscape
```

Activating a result opens it with `xdg-open`. Folders open in the file manager.
What you open is counted, so `runcount:` and **Most opened** find it again, unless
counting is turned off in the options of `toge-ui`.

The last row, **Open in Toge**, opens the same search in the Toge window. It appears once
a search has finished, when `toge-ui` is installed.

Queries use toge's own syntax. Terms are combined with a space (and), `|` (or) and
`!` (not); `*` and `?` are wildcards, and quotes keep words together.

| Modifiers | Find |
| --- | --- |
| `file:` `folder:` | Only files, or only folders |
| `ext:pdf;docx` | Extensions |
| `audio:` `doc:` `exe:` `pic:` `video:` `zip:` | Kinds of files |
| `path:` `nopath:` `parent:` `under:` `depth:` | By where they are |
| `size:` `attrib:` | By size (`>10mb`), directory (`D`) or hidden (`H`) |
| `dm:` `dc:` `da:` | Modified, created or accessed (`today`, `lastweek`, `2026-01..2026-06`) |
| `rc:` | Changed while toged was watching (`rc:today`, `rc:last10mins`) |
| `runcount:` | Opened from Toge or this plugin (`runcount:>=3`) |
| `content:` | Text inside files |
| `width:` `height:` `aspect:` `orientation:` `duration:` | Images, audio and video by their shape or length |
| `artist:` `album:` `title:` | Audio and video by their tags |
| `fuzzy:` | Names close to a word, allowing typos and abbreviations |
| `dupe:` `sizedupe:` | Matches that share their name, or files that share their size, with another match |
| `case:` `ww:` `regex:` | Match case, whole words, or a regular expression |
| `sort:` | Order: `name`, `path`, `size`, `modified`, `ext`, `recent-change`, `run-count`, with `-asc` or `-desc` |
| `rust:` | A custom filter of yours with the macro `rust`, from `toge/filters.toml` or the options of `toge-ui` |

The [query syntax](../../../README.md#query-syntax) has the details.

With an empty query, the launcher shows the index status and these rows:

- **Recent changes** lists what changed while toged was watching, latest first.
- **Most opened** lists the files and folders you open most.
- **Rebuild index** runs `toge --reindex`.
- **Open Toge** starts the Toge GUI. This row appears only when the GUI is
  installed.

While the daemon is still loading or indexing, a progress row appears in place
of results. The plugin retries once a second, up to 120 attempts, while the
query remains current.

## Settings

| Setting | Type | Default | Description |
| --- | --- | --- | --- |
| `max_results` | `int` | `20` | Maximum rows listed per query (5–100). |
| `default_sort` | `select` | `none` | Order of the results when the query has no `sort:`: `name`, `modified`, `recent-change`, `run-count` or `size`. `none` keeps the order of toge. |
| `toge_command` | `string` | `toge` | Name or path of the toge CLI. |
| `gui_command` | `string` | `toge-ui` | Program started by the **Open Toge** and **Open in Toge** rows. The default falls back to `toge-slint`, its name through v0.4.1, which cannot open a search. |

## IPC

Rebuild the index, for example from a keybind:

```sh
noctalia msg plugin fishdaa/toge:launcher all reindex
```

## Notes

- For each query, the plugin runs `toge --json --no-wait -n <max> -- <query>`,
  with `--sort <order>` for a default order.
  The query goes to toge as a single argument, so no shell ever parses it.
- For an empty query, it runs `toge --status --json`.
- It also runs `toge --reindex`, `xdg-open <path>`, then `toge --record-run <path>`, the
  GUI command, with `--query <query>` for **Open in Toge**, and `sleep 1` while the
  index is still building.
- The plugin itself writes no files and makes no network requests. The index and its
  settings belong to toge (`~/.config/toge/config.toml`).
- To develop against a local checkout, symlink it to
  `~/.local/share/noctalia/plugins/toge` and run
  `noctalia msg plugins enable fishdaa/toge`. Check the
  manifest with `noctalia plugins lint .`. The unit tests run with any Lua 5.1+
  interpreter: `luajit tests/results_test.lua` and `luajit tests/launcher_test.lua`.
