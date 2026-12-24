# toge

Command-line client for querying the Toge search daemon.

`toge` connects to `toged` over a Unix domain socket, starts the daemon when
needed, sends search or maintenance requests, and prints the results in
terminal-friendly formats.

This guide describes the current checkout. JSON Lines output, `--no-wait`, and
`--` were added after stable `v0.2.1`; see
[Unreleased](../CHANGELOG.md#unreleased) before using them with a tagged build.

## Features

- daemon-backed local file search
- plain text, CSV, TSV, TXT, and EFU-style output modes
- optional ANSI highlighting for matches
- status, save, and reindex commands
- search inside files with `content:`
- find images, music and videos by size, length and tags (`width:`, `duration:`, `artist:`)
- a check for newer releases (`toge update --check`)
- custom filters and their macros, shared with `toge-ui`
- streamed results for large result sets (`--stream`)

## CLI

```text
toge [options] <search text>
toge doctor [--json]
toge update --check [--json]

Search options:
  -r, -regex <search>   Regex search
  -i, -case             Match case
  -w, -ww               Match whole word
  -p, -match-path       Match full path
  -o, -offset <n>       Start from result n
  -n, -max-results <n>  Max results
  -filter <name>        Search within a custom filter (repeatable)
  --stream             Stream results in index order (--sort enables sorting)

Search text may contain filters, for example:
  fuzzy:reprot          Names close to a word, allowing typos and abbreviations
  content:todo          Files containing a text (read after all other filters)
  width:>=1920          Images and videos by size; also height:, aspect:16:9
  orientation:portrait  Images and videos by shape; also landscape, square
  duration:>5m          Audio and video by length; also 3:30, <30s, 1m..10m
  artist:miles          Audio and video by tag; also album: and title:
  dm:thisweek           Modified this week; also lastweek, thismonth, lastmonth
  rc:last10mins         Changes seen by the daemon; also rc:today, rc:last1hour
  runcount:>0           Opened from Toge before; sort with --sort run-count
  dupe:                 Matches that share their name with another match
  sizedupe:             Files that share their size with another match
  rust:parser           Your own filter with the macro rust, and a term
                        (edit in toge-ui or ~/.config/toge/filters.toml)

Output:
  --json                JSON Lines output (one object per result or status)
  --no-wait             Exit with code 10 instead of waiting for the index
  --                    Treat all following arguments as search text

Info:
  -status               Daemon status
  -save-db              Force daemon to save index
  -reindex              Force daemon to rebuild index
  -record-run <path>    Count a file or folder as opened (repeatable)
  doctor [--json]       Check the daemon, index, watcher, config and desktop portal
                        (search for the word itself with: toge -- doctor)
  update --check [--json]
                        Ask GitHub whether a newer release is available
  -h, -help             Show this help
  -v, -version          Show version
```

## Running

From the workspace:

```bash
cargo run -p toge -- --help
cargo run -p toge -- report
```

If the daemon does not answer a status request, `toge` starts `toged`
(preferring a `toged` binary next to `toge`, then one on `PATH`) with the same
`--socket` path before querying.

The socket defaults to `$XDG_STATE_HOME/toge/toged.sock` (falling back to
`~/.local/state/toge/toged.sock`). Set `TOGE_SOCKET` to use another path.

### Additional options

The parser accepts more Everything-style flags than the short help lists. A
flag may be written with one or two leading dashes.

```text
Search:
  -whole-word              Same as -w
  -a, -diacritics          Match diacritics
  -path <path>             Restrict results to a path
  -s                       Sort by path
  -sort <key>              Sort by key, for example name-asc, size-desc,
                           recent-change or run-count
  -sort-ascending, -sort-descending
  /ad, /a-d                Folders only, files only
  /oN /o-N /oS /o-S /oE /o-E /oD /o-D
                           Sort by name, size, extension, or date modified

Columns and output:
  -size, -dm, -dc, -ext    Show size, date modified, date created, extension
                           (long forms: -date-modified, -date-created,
                           -extension)
  -csv, -tsv, -txt, -efu   Output format
  -export-csv <file>       Write results to a file (also -export-tsv,
                           -export-txt, -export-efu)
  -no-header               Omit the header row
  -highlight               Highlight matches with ANSI colors
  -highlight-color <n>     ANSI color number for highlights (default 2)

Totals and exit status:
  -get-result-count        Print only the number of matches
  -get-total-size          Print only the total size of the matches
  -no-result-error         Exit with an error when nothing matches
  -hide-empty-search-results
                           Print nothing when there are no results
```

### Machine-readable output

`--json` (alias `-jsonl`) prints one JSON object per result:

```json
{"path":"/home/u/docs/a.pdf","name":"a.pdf","parent":"/home/u/docs","ext":"pdf","is_dir":false,"size":1024,"modified":1700000000}
```

With `--status`, it prints one object instead:
`{"status":"ready","ready":true,"message":…,"indexed_count":…,"watcher_healthy":…,"watched_dir_count":…,"build_duration_ms":…}`.

Normally a query waits up to 30 seconds for the daemon to finish loading or
indexing. With `--no-wait`, `toge` exits right away with code 10 instead; with
`--json`, it also prints the status object. Launchers and other interactive
callers can then show progress instead of blocking. Everything after `--` is
search text, even when it starts with `-` or `/`. When `toge` starts `toged`
itself, the daemon runs in its own process group.

Any sort request (`-sort`, `-s`, `/o…`, or an inline `sort:` modifier) makes
`--stream` emit results in sorted order instead of index order.

### Run history from launchers

`toge -record-run <path>` counts a file or folder as opened, so that `runcount:` finds it
and `--sort run-count` ranks it. It is meant for launchers that list results with `toge`
and open them on their own, such as the Noctalia plugin. Nothing is counted while run
history is turned off in Options → General of `toge-ui`. The command does not start the
daemon, and exits with code 1 when the daemon does not answer.

### Diagnostics

`toge doctor` reports on the daemon and its socket, the index and its file, the
watcher backend with its remaining inotify watches and file capabilities, the config
file with its roots and excludes, and the desktop's `GlobalShortcuts` portal, followed
by hints for whatever is degraded. It never starts the daemon. It exits with code 1
when something is broken (for example, the daemon is not running or the config is
invalid) and 0 otherwise, even with warnings. `--json` prints the report as one
object, with `null` for anything that could not be determined.

Only `doctor` on its own (or with `--json`) is the command: `toge doctor who` is still
a search, and `toge -- doctor` searches for the word.

### Searching file contents

`toge 'content:"exact phrase"' ext:md` finds files containing a text. The shell must
pass the inner quotes on, hence the outer ones. The daemon reads every file the other
filters leave, so add `ext:`, `path:` or a name to keep it quick; Ctrl+C stops it. See
[Content search](../toged/README.md#content-search) for the files it skips.

### Searching media metadata

`width:`, `height:`, `aspect:`, `orientation:`, `duration:`, `artist:`, `album:` and
`title:` look at what images, audio and video files say about themselves, as in
`toge 'width:>=3840' path:Pictures` or `toge 'artist:"Miles Davis"' '!album:live'`.
Quote `>`, `<` and `!`, which mean something to the shell. A `!` keeps everything
the filter would leave out, so add `pic:`, `audio:` or `video:` to list media only. The
daemon reads the headers of the files that the other filters leave. See
[Media metadata](../toged/README.md#media-metadata) for the formats it knows.

### Checking for updates

`toge update --check` asks GitHub for the latest release and prints whether it is newer
than this version, with a link to it. It only reports: nothing is downloaded or
installed, and it is the only command that uses the network. It needs `curl`, gives up
after five seconds, and exits with code 1 when the check fails and 0 otherwise, also
when there is an update. With `--json` it prints one object:

```json
{"current":"0.2.5","latest":"0.3.0","update_available":true,"url":"https://github.com/fishdaa/toge/releases/tag/v0.3.0"}
```

Only `update` with `--check` is the command: `toge update` and `toge -- update` search
for the word.

## Relationship To Other Crates

- `toged` owns indexing and request handling
- `toge-core` provides shared parsing, IPC, and rendering helpers

For the overall project overview, see the repository root [README.md](../README.md).
