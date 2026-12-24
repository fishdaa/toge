# toged

Background daemon for the Toge local file search workspace.

`toged` builds the filesystem index, serves search requests over a Unix domain
socket, persists index state, and keeps watch over indexed directories.

## Responsibilities

- load config and discover indexing roots
- build or restore the on-disk index
- answer query, streaming query, result session, status, save, reindex, and
  shutdown requests
- watch indexed directories using a hybrid watcher: `FanotifyWatcher` when
  capabilities are available, automatically falling back to unprivileged
  `InotifyWatcher` otherwise, skipping its own state and config directories and
  configured excludes

## CLI

```text
toged [options]

Options:
  --socket <path>     Unix domain socket path
  --config <path>     Config file path
  --state-dir <path>  State directory (for index.bin)
  --clean             Delete old index before starting
  -h, --help          Show this help
  -v, --version       Show version
```

## Running

Start the daemon directly from the workspace:

```bash
cargo run -p toged -- --help
cargo run -p toged
```

Default locations:

- config: `$XDG_CONFIG_HOME/toge/config.toml` (fallback
  `~/.config/toge/config.toml`); a missing or unreadable config falls back to
  built-in defaults
- state directory: `$XDG_STATE_HOME/toge` (fallback `~/.local/state/toge`),
  holding `index.bin` and the `toged.sock` socket

The state directory is created owner-only, and the daemon rejects socket peers
whose UID differs from its own.

### Folder sizes

Set `folder_sizes = true` under `[index]` to give each folder the total size of the
indexed files below it, so `folder: sort:size-desc` lists the largest folders and
`size:` filters apply to them. The totals follow file changes as they are watched.
It is off by default and turns on size indexing. Hidden and excluded files are not
indexed and so not counted. Result size totals add up files only while it is on,
since a folder's total already includes its files. Restart `toged` after changing it.

### Capabilities

`toged` automatically selects the best available Linux watcher at startup:

1. **`FanotifyWatcher` (privileged auto-upgrade):** Preferred when `toged` has
   `cap_sys_admin` and `cap_dac_read_search`. Uses `FAN_MARK_FILESYSTEM` (one
   mark per filesystem) and a `DirHandleCache` to resolve parent directory
   handles efficiently during event bursts.
2. **`InotifyWatcher` (unprivileged default):** When `fanotify` returns
   `EPERM`/`EACCES`, `toged` automatically falls back to recursive `inotify`
   watches on configured roots (skipping hidden and excluded directories) and
   marks the watcher healthy with zero extra privileges. If `inotify` hits the
   kernel watch limit (`ENOSPC` / `fs.inotify.max_user_watches`), `toged`
   reports the watcher as degraded and recommends enabling `fanotify`.

Rebuilding the binary with Cargo drops file capabilities, so grant them again
after each build when using `fanotify`:

```bash
./scripts/setcap-toged.sh target/debug/toged
```

The helper invokes `sudo` for `setcap`. Release archives contain the daemon but
not the helper; from an extracted archive, use
`sudo setcap cap_sys_admin,cap_dac_read_search+ep ./toged` instead.

`toge -status` prints a hint when the watcher is not healthy.

## Relationship To Other Crates

- `toge-core` provides indexing, query, IPC, and watcher primitives
- `toge` acts as the user-facing command-line client
- `toge-ui` uses result sessions for the desktop search interface

For the overall architecture, see the repository root [README.md](../README.md).

## Content search

A `content:` query is answered from the index first: every other filter (`ext:`,
`path:`, `size:`, `dm:`, name terms and so on) selects candidates, and only those files
are read, by up to eight threads. Narrow large searches this way, for example
`ext:rs path:src content:"todo"`; `content:` alone reads every indexed file.

Skipped are folders, symbolic links (the index does not hold them, and following one
could leave the indexed folders), other special files, files larger than 10 MiB, files
with a NUL byte in their first 8 KiB, which are taken to be binary, and files the user
may not read: the threads that read files first give up the capabilities `toged` may
have been granted for `fanotify`. Reading does not change access times of files the user owns.

The index is not locked while files are read, so other queries and live updates go on.
Sessions send previews as matches are found, while plain and streaming queries answer
when all files have been read. Closing the connection stops the scan. An open session
reads the files again after index changes, but at most every ten seconds and with
pauses of 20 times the last scan's duration; removed files leave its results at once.

## Media metadata

`width:`, `height:`, `aspect:`, `orientation:`, `duration:`, `artist:`, `album:` and
`title:` work like `content:`: the index selects candidates by all other filters, and the
same threads without capabilities read them, never through symbolic links. Nothing is
kept, so these filters take no memory while they are not used, and every search reads the
files again. Everything said above about previews, cancelling and open sessions applies.

The file name extension decides which files are read; the format is then told from the
contents. Of each file only the headers are read, usually a few KiB and at most 4 MiB:

| Files | Dimensions | Duration | Tags |
| --- | --- | --- | --- |
| PNG, JPEG, GIF, WebP, BMP, TIFF, SVG | yes | | |
| MP3 (ID3v1, ID3v2), FLAC, Ogg Vorbis, Opus, WAV, M4A, M4B, MKA | | yes | yes |
| MP4, M4V, MOV, 3GP, MKV, WebM | yes | yes | yes |

- Dimensions are those shown: JPEG and TIFF images, and MP4 videos, that are marked as
  turned on their side have width and height swapped. An SVG has the size it asks for, or
  else that of its `viewBox`.
- The duration of an MP3 file with a variable bitrate but no frame count is an estimate.
  Files recorded in fragments or live may not tell their duration.
- Other formats, such as HEIC, AVIF, AVI and WMA, have no metadata here.

`!width:>1920` matches whatever `width:>1920` does not. Folders and files without
dimensions match it without being read, and so do files that cannot be read.

## Recent changes and run history

Entries the watcher sees being created, modified, or renamed get a time, which `rc:` and
`sort:recent-change-desc` search and sort by. The times are kept in memory only: they
cost nothing until something changes, and are gone when the daemon stops. A folder that
was renamed or moved in counts as changed, the items in it do not. Changes found by a scan, such as those
made while the daemon was not running, have no time.

`Request::RecordRun` counts one opening of each path it names (up to 1,024), and
`Request::ClearRunHistory` forgets all counts. They are kept in `run-history.tsv` in the
state directory, readable only by you, for up to 5,000 paths; the least opened and oldest
make room for new ones. `toge-ui`, the desktop search and the Noctalia plugin record what
they open, and `runcount:` and `sort:run-count-desc` work in every client. Older daemons answer these requests with
`unknown request type`.

## Streaming results

The daemon accepts `Request::StreamQuery` on one connection and emits bounded
`StreamEvent::Rows` batches followed by `StreamEvent::Done` with final totals.
Parse/readiness failures produce `StreamEvent::Error`. Use
`toge_core::ipc::stream_query` to consume the frames without collecting them.

The CLI can use this directly:

```bash
toge --stream ext:rs
toge --stream --sort name-asc ext:rs
toge --stream --export-csv results.csv ext:rs
toge --stream --get-result-count ext:rs
```

`--stream` uses index order unless a sort is requested (`--sort`, `-s`, `/o…`,
or an inline `sort:` modifier), in which case it streams sorted results.
Index-order streams never buffer or sort matches (except for `dupe:` and
`sizedupe:`, which compare all of them, and `content:` and media filters, which read all
candidate files first), but selective queries (`ext:`
filters or substrings of three or more characters) first collect candidate IDs
from the posting lists. Sorted streams collect all matching IDs before emitting
results.

## Result sessions

`Request::OpenSession`, `Request::OpenSessionPreview` and
`Request::OpenSessionPage` keep a query's results on the daemon for the lifetime
of the connection. `OpenSessionPage` returns the first page of sorted rows with
the initial state, saving a round trip, and sends provisional previews only when
the query takes longer than about 15 ms. The client then sends
`toge_core::ipc::session::SessionRequest` messages: `Fetch` a page of rows,
`Resort`, `Locate` a path, `Sync` after index changes, or `Reconcile` paths the
client changed on disk (for example after a rename, trash, or permanent delete).
Every response carries the session generation and totals. Fetches return at most
1,024 rows, previews at most 256, and one reconcile at most 256 paths. The Slint
client uses sessions for paging and sorting.

## Concurrency and Locking

The in-memory index sits behind an `RwLock` (`IndexLock`) with an atomic entry
count and a separate status mutex:

- Queries, streaming queries, result sessions, and index saves take shared read
  locks and run concurrently without blocking each other or status polls.
- Watcher updates, reconciliation batches, and metadata refreshes take brief
  exclusive write locks.
- Streams release the shared read lock between batches while writing to the
  socket and follow concurrent removals via index epoch renumbering, so a slow
  reader never stalls other queries or watcher updates. Writes have a 60-second
  lock budget checked during scanning; drop the connection to cancel, and
  clients must receive the final `StreamEvent::Done` summary before treating
  output as complete.

CLI output is written/flushed one batch at a time. Streamed exports use a temporary
file and replace the destination only after successful completion.
