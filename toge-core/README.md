# toge-core

Shared library crate for the Toge workspace.

`toge-core` contains the reusable building blocks behind the daemon, CLI, and
Slint client:

- filesystem walking and exclusion rules
- in-memory indexing and persistence
- query parsing, matching, and result sorting
- config loading
- IPC request and response types
- match highlighting: the matched parts of a result, and ANSI rendering
- Linux watcher abstractions (`InotifyWatcher` unprivileged default, `FanotifyWatcher` with `DirHandleCache`)

## Modules

Public modules currently exposed by the crate:

- `config`
- `db`
- `highlight`
- `index`
- `ipc`
- `matcher`
- `opts`
- `query`
- `sort`
- `sys`
- `walker`

The crate also re-exports `Index` as `toge_core::Index`.

## Usage

Add the crate as a dependency from the workspace:

```toml
[dependencies]
toge-core = { path = "../toge-core" }
```

Example:

```rust
use toge_core::Index;

let index = Index::new();
assert_eq!(index.count(), 0);
```

## Development

Run the crate checks with:

```bash
cargo test -p toge-core
cargo run --release --example bench -p toge-core
cargo run --release --example profile -p toge-core -- insert
```

For the broader project overview, see the repository root [README.md](../README.md).

## Search filters

`parent:/path` (also `infolder:` or `nosubfolders:`) matches entries directly in
that folder, excluding descendants. Quote paths containing spaces, for example
`parent:"/home/user/My Files"`. `under:/path` matches everything below that folder, at
any depth. It takes a full path and compares whole path components from the root on,
always with letter case, so `under:/home/me/docs` finds nothing in `/home/me/Docs`,
`/home/me/docs2` or `/backup/home/me/docs`. Several `under:` filters narrow each other,
and neither they nor a `path:` can widen an earlier one. `depth:` (also `parents:`) counts parent directory
components below `/`: `/file.txt` has depth 0 and `/home/user/file.txt` has depth 2.
It accepts a count, ranges such as `2..4`, and comparisons such as `>=2`.
`attrib:D` selects directories and `attrib:H` selects names beginning with a dot;
`attrib:DH` selects hidden directories. Extension filters ignore extension case
and exclude directories.

A leading `!` excludes names matching a term, for example `report !draft` or
`!*.tmp`. Quote the term to search for a literal `!`, as in `"!important"`.

`fuzzy:term` matches names containing something close to the term: up to one typo
from four characters and two from eight (a missing, extra or wrong character, or two
swapped neighbours), or its characters in order and close together (`fuzzy:mtchr`
finds `matcher.rs`). A bare `fuzzy:` applies to all following terms until
`nofuzzy:`. It combines with every other filter and respects `case:`, `ww:` and
path matching. Terms are limited to 64 characters. Fuzzy terms scan every entry the
other filters leave; add `ext:` or a plain term to narrow large indexes.

`dupe:` keeps matches that share their name with another match, `sizedupe:` files
that share their size with another matching file. Both compare the results of the
other filters, so `ext:jpg sizedupe:` compares images only, and used together they
need one other file with the same name *and* size. Names ignore case unless
`case:` is set. Files of size 0 are never size duplicates, because 0 also stands for
a size that was not indexed; the daemon rejects `sizedupe:` when size indexing is off.

`dm:`, `dc:` and `da:` (date modified, created, accessed) take a day such as
`2025-01-31` or one of `today`, `yesterday`, `thisweek`, `lastweek`, `thismonth` and
`lastmonth`. Weeks start on Monday, and days begin at midnight UTC.

`rc:` keeps entries with a live change recorded in the index
(`Index::record_change`). `toged` records files and folders it sees being created,
modified, or renamed; nothing is read from disk, and the record starts empty with
each daemon. Alone it means any recorded change. It takes the same names as `dm:`,
windows up to now such as `last5mins`, `last1hour`, `last24hours`, or `last3days`, and
comparisons with a day: `rc:>2025-01-31` starts on the first of February, `>=` includes
the day itself.

`runcount:` compares how often entries were opened (`Index::set_run_counts`) with a
count, a range such as `2..5`, or a comparison such as `>=3`. Alone it means at least
once, and `runcount:0` finds entries never opened. `run_history::RunHistory` keeps the
counts in a file, up to 5,000 paths. `sort:recent-change-desc` and `sort:run-count-desc`
list the latest changes and the most opened entries first.

`content:text` keeps files containing the text; quote it when it has spaces, as in
`content:"exact phrase"`. It is taken literally, ignores letter case unless `case:` is
set, and may be repeated to require several texts, each up to 1,024 bytes. The index
holds no contents, so `matcher` functions ignore this filter (`Query::filters_content`
tells): read the matching files and test them with `matcher::ContentMatcher`, as the
daemon does. See the [toged README](../toged/README.md#content-search) for which files
it reads.

`width:`, `height:`, `aspect:`, `orientation:`, `duration:`, `artist:`, `album:` and
`title:` test the metadata of media files. They may be repeated, and all must hold.

- `width:` and `height:` take pixels: `1920`, `>1000`, `<=1080`, `1000..2000` or
  `1000-2000`.
- `aspect:` compares width divided by height with a ratio (`16:9`) or a number (`1.77`),
  also as in `>1.5` or `1.3..1.8`. A single value matches within 1%, so 1366x768 is `16:9`.
- `orientation:` is `landscape`, `portrait` or `square`, which is exact.
- `duration:` takes `90`, `90s`, `5m`, `1h30m`, `3:30` or `1:02:03`, comparisons and ranges.
  Durations are rounded to whole seconds first, so `3:30` finds a song of 210.4 seconds.
- `artist:`, `album:` and `title:` look for text in a tag, taken literally like that of
  `content:` and with the same rules for letter case and length.

A `!` before a media filter keeps exactly what the filter would leave out: `!width:>1920`
also matches folders, text files, and images whose width cannot be read. `!"width:5"`
excludes names with that text instead.

The index holds no metadata. `matcher` functions only drop entries whose type rules
them out (`Query::filters_media` tells): read the other matches with `media::read`, which
takes any `Read + Seek`, and test them with `media::MediaMatcher`. The parser is written in
Rust without further dependencies, reads at most 4 MiB of a file, and returns what it
found before anything damaged. The formats are listed in the
[toged README](../toged/README.md#media-metadata).

Custom filters are not part of `Query::parse`: `filters::parse` replaces the macros of
the user's `filters::FilterFile` first, and `filters::expand` returns the replaced text
for the daemon, which knows built-in filters only. A filter's query is read as if it
stood alone, so its `regex:` does not affect the words around it, but `case:` and `ww:`
apply to the whole search as always. `filters::save_filter` and `remove_filter` refuse
to rewrite a file with parts they do not understand.

`child:`, `empty:`, `diacritics:`, and readonly/system attribute filters return
explicit unsupported-filter errors. The current index does not store the
information needed to evaluate them reliably. Empty extension filters and
unterminated quoted values also return errors. Regex matching respects `case:`
and `nocase:`.

## Highlighting

`highlight::match_spans(text, &query, is_path)` returns the byte ranges of a name or
path that a query matched, sorted, merged and always on character boundaries. It
covers plain, whole-word, wildcard, `fuzzy:` and regex terms as well as the text of a
`path:` filter. Build a `highlight::Highlighter` once to mark many results:

```rust
use toge_core::{highlight::match_spans, query::Query};

let query = Query::parse(r"regex:\d+").unwrap();
assert_eq!(match_spans("img-042.png", &query, false), [(4, 7)]);
```

For a path split over several columns, pass the whole path with `is_path` set and cut
the ranges at the column borders, since a match may run across a `/`.

## Streaming queries

For a local index, `matcher::iter_query` yields IDs lazily in index order:

```rust
use toge_core::{Index, matcher::iter_query, query::Query};

let index = Index::new();
let query = Query::parse("ext:rs").unwrap();
for id in iter_query(&index, &query).take(100) {
    println!("{}", index.entries[id as usize].path);
}
```

This iterator scans the index and reads stored metadata. It does not sort or
apply result limits itself; use iterator adapters such as `skip` and `take`.
Dropping it cancels the scan. `QueryMatcher` also supports incremental matching
when the caller needs to refresh metadata between entries. Queries with `dupe:` or
`sizedupe:` collect their matches first; after using `QueryMatcher`, pass them to
`matcher::retain_duplicates`.

For a daemon connection, `ipc::stream_query` invokes a callback for each batch:

```rust,no_run
use std::os::unix::net::UnixStream;
use toge_core::ipc::{stream_query, OutputFormat, QueryRequest, StreamOrder, StreamQueryRequest};

let mut socket = UnixStream::connect("/path/to/toged.sock")?;
let request = StreamQueryRequest {
    query: QueryRequest {
        id: 1, raw: "ext:rs".into(), max_results: usize::MAX,
        offset: 0, format: OutputFormat::Default, highlight: false,
    },
    order: StreamOrder::Index,
};
let summary = stream_query(&mut socket, &request, |rows| {
    for row in rows { println!("{}", row.path); }
    Ok(())
})?;
println!("{} matches", summary.total_count);
# Ok::<(), std::io::Error>(())
```

Batches contain at most 128 rows, and client frames are limited to 4 MiB. A final
`StreamSummary` reports the full match count, total size, and returned row count.
EOF without that summary is an interrupted stream, not successful completion.
A callback error stops consumption; close/drop the socket to cancel the daemon.

`StreamOrder::Index` explicitly ignores sorting and never buffers or sorts
matches, except for `dupe:` and `sizedupe:`, which need all of them, and filters that read files. Queries with a selective seed (an `ext:` filter or a substring of three
or more characters) first collect candidate IDs from the extension and trigram
posting lists via `matcher::candidate_ids`, so their extra memory grows with the
number of candidates. Seedless queries, like `matcher::iter_query`, use O(1)
extra memory with respect to the number of files: one batch, one encoded frame,
and matcher state.
`StreamOrder::Sorted` honors `Query.sort` and retains O(M) IDs for M matches,
while result-row serialization stays bounded to one batch.
Both modes honor the request's offset and limit, and scan all matches to produce
exact final totals. The pre-existing `Request::Query` protocol is unchanged.

Result sessions (`ipc::session`) keep a query's results on the daemon so a
client can fetch pages, resort, locate a path, and reconcile paths it changed on
disk without re-running the query. `Request::OpenSessionPage` opens a session
and returns the first page of sorted rows in the initial response (saving a
round trip) while emitting provisional previews only when a query exceeds ~15 ms.
See the [toged README](../toged/README.md) for the request types, `RwLock`
concurrent read model, and limits.

## Filesystem Watchers (`sys`)

On Linux, `toge_core::sys` provides two `FsWatcher` implementations:

- `InotifyWatcher` (`sys::inotify`): unprivileged recursive `inotify` watcher
  that skips hidden and excluded directories (`walker::Excludes`), auto-watches
  newly created subdirectories, pairs rename cookies, emits `WatchEvent::Overflow`
  on `IN_Q_OVERFLOW`, and reports `ENOSPC` when `fs.inotify.max_user_watches` is
  exhausted.
- `FanotifyWatcher` (`sys::fanotify`): filesystem-level `FAN_MARK_FILESYSTEM`
  watcher using one kernel mark per filesystem (with btrfs subvolume root
  translation) and a bounded `DirHandleCache` to avoid repeated
  `open_by_handle_at` syscalls during bursts of events in the same directory.
  Renames are one `WatchEvent::Move` (`FAN_RENAME`, or paired halves before Linux 5.17).
  Requires `CAP_SYS_ADMIN` and `CAP_DAC_READ_SEARCH`.
