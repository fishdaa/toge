# Toge

**Fast local file search for Linux, built as a daemon-backed Rust workspace.**

Toge is an open source project for indexing local files and searching them through
a CLI, a Slint desktop client, the search of GNOME Shell and KDE Plasma, or a
Noctalia launcher plugin. All clients query the same local daemon. The aim is immediate search with lightweight clients that
work well interactively and in shell scripts and automation.

## Why Toge

- Fast local search without depending on a GUI
- Daemon-backed queries for low-latency repeated lookups
- A CLI workflow designed for piping, scripting, and terminal use
- A desktop client with paged results as a list or a thumbnail grid, file actions, and
  selected-file previews
- A modular Rust codebase with a shared core library

## Status

Toge is under active development. Tagged releases publish Linux binary archives
for the daemon, CLI, and Slint desktop client, along with beta and nightly
prerelease channels.

- Public interfaces may still change before `1.0`
- These guides describe the current checkout. Features added after the latest
  stable tag are listed under [Unreleased in the changelog](CHANGELOG.md#unreleased).

## Workspace

Toge is split into four crates:

- `toge-core`: indexing, matching, sorting, config, and IPC primitives
- `toged`: background daemon that builds and serves the index
- `toge`: command-line client for querying the daemon
- `toge-ui`: Slint desktop client for the daemon (`toge-slint` through v0.4.1)

Repository layout:

```text
.
├── toge-core/     # shared library
├── toged/         # daemon binary sources
├── toge/          # CLI binary sources
├── toge-ui/       # desktop GUI sources
├── integrations/ # Noctalia launcher plugin and file manager menus
├── packaging/    # distribution packages, desktop search files, completions, and man page
├── scripts/      # installer, dev launcher, benchmarks, and release helpers
├── docs/         # contributor and agent guides
└── .github/      # CI, release, and repo automation
```

## Architecture

The runtime model is:

1. `toged` scans and watches configured filesystem roots
2. `toge-core` maintains the in-memory index and query engine
3. `toge` sends search requests over a Unix domain socket and prints results
4. `toge-ui` keeps results in daemon sessions and fetches visible pages
5. The Noctalia plugin invokes `toge` for JSON results and daemon status
6. GNOME Shell and KRunner start `toge-ui --search-provider` over D-Bus, which asks
   `toged` and exits when idle

Each crate's README documents its part of this flow: [toge-core](toge-core/README.md), [toged](toged/README.md), [toge](toge/README.md), and [toge-ui](toge-ui/README.md).
See the [Noctalia integration guide](integrations/noctalia/toge/README.md) for
launcher setup and CLI compatibility requirements.

## Getting Started

### Requirements

- Linux
- The Rust toolchain pinned in `rust-toolchain.toml` (currently 1.97.1).
  Slint 1.17.1 requires at least Rust 1.92.
- Font and keyboard development headers for the Slint client, for example
  `libfontconfig1-dev` and `libxkbcommon-dev` on Debian/Ubuntu
- `python3` and the libcap tools (`getcap`/`setcap`) for `make gui` and the
  launcher tests
- `flock` for development profile locking; `pkexec` and a graphical Polkit
  authentication agent for the launcher's live-update approval dialog

The repository includes `rust-toolchain.toml` so the expected toolchain components are installed consistently for contributors.

### Quick Install

Install the latest Linux release with:

```bash
curl -fsSL https://raw.githubusercontent.com/fishdaa/toge/main/scripts/install.sh | sh
```

Or download the archive for your architecture from [GitHub Releases](https://github.com/fishdaa/toge/releases), extract it, and run `./install.sh`. The installer places the CLI, daemon, desktop client, app icon, and desktop entry in your user directories, and writes `~/.config/toge/config.toml` (preserving an existing config unless you confirm overwrite or pass `--roots`/`--index-size`). From v0.4.3, it also adds the files for [desktop search and Dolphin](#desktop-integration). When run in a terminal without `--yes`, it prompts for directories to index, watcher mode (`inotify` or `fanotify`), login autostart (`toge-ui --background`), and size indexing. Non-interactive flags include `--roots <comma-paths>`, `--watcher <inotify|fanotify>`, `--index-size`, `--no-autostart`, `--no-caps`, `--no-completions`, `--no-man`, and `--yes`. Run `./uninstall.sh` to remove the application files.

From `v0.3.0`, the installer also adds bash, zsh, and fish completions and the
`toge(1)` man page. bash (with the bash-completion package) and fish find them on
their own. For zsh, add the directory to `fpath` before `compinit` in `~/.zshrc`:

```bash
fpath=("${XDG_DATA_HOME:-$HOME/.local/share}/zsh/site-functions" $fpath)
```

Stable releases from `v0.3.0` also attach native packages for x86_64 and ARM64,
each with a `.sha256` file. Download the one for your system from
[GitHub Releases](https://github.com/fishdaa/toge/releases) and install it:

```bash
sudo apt install ./toge_*.deb       # Debian, Ubuntu
sudo dnf install ./toge-*.rpm       # Fedora
chmod +x toge-*.AppImage && ./toge-*.AppImage
```

The packages do not grant `fanotify` capabilities; see
[Live Updates](#live-updates-hybrid-watcher). An Arch `PKGBUILD` and instructions
for building every package are in [packaging/](packaging/README.md).

### Build From Source

```bash
git clone https://github.com/fishdaa/toge.git
cd toge
cargo build --workspace
```

### Desktop GUI

Linux binary archives include `toge-ui`, `toge`, and `toged` for x86_64 and
ARM64. Extract the archive and run `./toge-ui`; keep the bundled daemon beside
it. The client was named `toge-slint` through v0.4.1, and that name stays as a
compatibility symlink so existing keybinds keep working. The client uses Slint's software renderer and does not require Node or
WebKit. See [the Slint guide](toge-ui/README.md) for system dependencies,
keyboard controls, live-update setup, and current limitations. Release assets
also include SHA-256 checksum files.

### Desktop Integration

The packages and `install.sh` also connect Toge to the desktop:

- **GNOME Shell:** results in the Activities overview. GNOME reads these from system
  folders only, so after `install.sh` in your home folder run the command it prints.
- **KDE Plasma:** results in KRunner and the application launcher, and **Search in Toge**
  in Dolphin's menu for folders.
- **GNOME Files and Thunar:** see [file manager menus](integrations/file-managers/README.md).
- **Noctalia:** see the [launcher plugin](integrations/noctalia/toge/README.md).

Your own shortcuts and scripts can start a search with `toge-ui --query "ext:pdf report"`
or `toge-ui --in-folder ~/Documents`. The AppImage installs no files, so it has none of
the entries above. Details are in [the Slint guide](toge-ui/README.md#desktop-search).

### Live Updates (Hybrid Watcher)

`toged` provides live filesystem updates out of the box using a hybrid watcher:

- **Default (`inotify`, unprivileged):** When Linux capabilities are not granted, `toged` automatically falls back to recursive `inotify` watches on configured roots (skipping hidden and excluded directories). Normal `$HOME` setups work immediately with zero `sudo` or `pkexec`.
- **Optional upgrade (`fanotify`):** When `toged` has `CAP_SYS_ADMIN` and `CAP_DAC_READ_SEARCH`, it automatically uses `FAN_MARK_FILESYSTEM` (one mark per filesystem instead of one per directory). Recommended when indexing `/` or trees that exceed `fs.inotify.max_user_watches`.

Grant `fanotify` capabilities after extracting or rebuilding the daemon (or click **Enable live updates** in the Slint client's banner if `inotify` hits the watch limit):

```bash
# From an extracted release archive (requires the libcap tools):
sudo setcap cap_sys_admin,cap_dac_read_search+ep ./toged

# From a source checkout after a debug build:
./scripts/setcap-toged.sh target/debug/toged
```

### Query Syntax

Both `toge` and `toge-ui` share the same Everything-inspired query syntax:

| Syntax | Meaning | Example |
| --- | --- | --- |
| `foo bar` | Match all terms (AND) | `report 2026` |
| `foo\|bar` | Match either term (OR) | `invoice\|receipt` |
| `!term` | Exclude matching names (`"!lit"` for literal) | `report !draft` |
| `*` / `?` | Wildcards | `*.rs`, `img_??.png` |
| `ext:` | Filter by semicolon-separated extensions | `ext:pdf;docx` |
| `file:` / `folder:` | Restrict to files or directories only | `folder: downloads` |
| `path:` / `parent:` | Match path substring or direct parent folder | `path:src`, `parent:/home/u` |
| `under:` | Everything in a folder and its subfolders; takes its full path, always case-sensitive | `under:/home/u/docs` |
| `depth:` | Filter by directory depth (`n`, `min..max`, `>=n`) | `depth:2..4` |
| `size:` | Filter by size (`>10mb`, `1kb..5mb`, `<=512b`) | `size:>100mb` |
| `dm:` / `dc:` / `da:` | Date modified / created / accessed | `dm:today`, `dm:2026-01..2026-12` |
| `dm:` periods | `today`, `yesterday`, `thisweek`, `lastweek`, `thismonth`, `lastmonth` (UTC; weeks start on Monday; also for `dc:` / `da:`) | `dm:lastweek`, `dm:thismonth` |
| `rc:` | Live changes seen by the running daemon (`today`, `yesterday`, `thisweek`, `last5mins`, `last24hours`, `>2026-01-31`; alone: any) | `rc:last10mins` |
| `runcount:` | How often you opened the item from `toge-ui`, the desktop search or the Noctalia plugin (`n`, `min..max`, `>=n`; alone: at least once) | `runcount:>=3` |
| `content:` | Text inside files (up to 10 MB, binary files skipped); combine with other filters to search fewer files | `ext:rs content:todo` |
| `width:` / `height:` | Image and video dimensions in pixels (`n`, `>n`, `<=n`, `min..max`) | `width:>=1920`, `height:<800` |
| `aspect:` / `orientation:` | Width divided by height, as a ratio (within 1%) or a number; `landscape`, `portrait` or `square` | `aspect:16:9`, `aspect:>1.5`, `orientation:portrait` |
| `duration:` | Length of audio and video (`90`, `5m`, `1h30m`, `3:30`, comparisons and ranges) | `duration:>5m`, `duration:1m..10m` |
| `artist:` / `album:` / `title:` | Text in the tags of audio and video | `artist:"Miles Davis"`, `!album:live` |
| `attrib:` | Attributes (`D` directory, `H` hidden) | `attrib:DH` |
| `case:` / `ww:` | Match case / whole word | `case:Makefile`, `ww:test` |
| `regex:` | Regular expression search | `regex:^main\.rs$` |
| `sort:` | Sort order (`name`, `path`, `size`, `modified`, `ext`, `recent-change`, `run-count`, `-asc`/`-desc`) | `sort:modified-desc` |
| Type macros | Built-in extension presets | `audio:`, `doc:`, `pic:`, `video:`, `zip:` |
| Your own macros | Custom filters from `toge/filters.toml`, alone or with a term | `rust:`, `rust:parser` |

In `toge-ui`, **Advanced search** (Ctrl+Shift+F) builds such a query from a form.

Media filters (`width:` to `title:`) read the headers of PNG, JPEG, GIF, WebP, BMP, TIFF,
SVG, MP3, FLAC, Ogg Vorbis, Opus, WAV, MP4/M4A/MOV, Matroska and WebM files while
searching; nothing is added to the index. A `!` before one keeps everything it would
leave out, including files of other types: `pic: !width:>1920`. More in
[Media metadata](toged/README.md#media-metadata).

#### Custom Filters

A custom filter is a named search. Create one in Options → Filters of `toge-ui`, or
in `~/.config/toge/filters.toml`, which both clients read:

```toml
[[filter]]
name = "Rust code"
macro_name = "rust"
query = "ext:rs;toml"
```

`rust:` in a search stands for the filter's query, and `rust:parser` also searches for
`parser`: it is the same as `ext:rs;toml parser`. The macro name is optional, consists of
`a-z`, `0-9`, `_` and `-`, and cannot be that of a built-in filter. A query may use the
macros of other filters, up to eight deep. Quoted text such as `"rust:"` and the
values of other filters, such as `content:rust:`, are searched for as they are. As
everywhere in a search, the last of several `ext:` filters counts.
`toge -filter "Rust code" parser` uses a filter by its name or macro.

### GUI Development Profiles

`make gui` (alias `make slint`) keeps its settings separate from an installed
Toge instance. Its configuration persists under `~/.config/toge-dev/slint/toge`
and its index under `~/.local/state/toge-dev/slint/toge`; only the temporary
socket directory is removed when the development session ends.

Use `make gui-release` for performance testing. It uses the same isolated
development profile, but builds both `toge-ui` and `toged` with Rust
release optimizations.

Use a named profile when you need another independent set of development
settings:

```bash
TOGE_DEV_PROFILE=alternate make gui
```

Set `TOGE_DEV_CONFIG_ROOT` or `TOGE_DEV_STATE_ROOT` to override the parent
directory for all development profiles.

### Development Checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib --bins --tests
cargo test --workspace --doc
python3 -m unittest discover -s scripts/tests
```

### Benchmarks And Profiling

```bash
cargo run --release --example bench -p toge-core
cargo run --release --example profile -p toge-core -- insert
bash scripts/perf.sh run perf substring-miss substring-miss
bash scripts/perf.sh run perf substring-hit substring-hit
bash scripts/bench.sh run baseline
bash scripts/bench.sh compare 5
bash scripts/perf.sh compare perf substring-hit 5
```

The `bench` example prints quick timing summaries. The `profile` example keeps each hot path busy for longer so external profilers can capture useful samples. `substring`, `substring-miss`, and `substring-hit` default to more iterations than the other scenarios so the commands above produce denser captures without extra flags.

`bash scripts/perf.sh run <backend> ...` accepts the `perf`, `time`, and `heaptrack` backends and stores its output under `perf-results/<backend>/`, which is ignored by git. A `perf` run keeps both the binary capture and a text report:

```text
perf-results/perf/substring-miss.data
perf-results/perf/substring-miss.report.txt
```

Both helpers also keep a local timestamped history so you can compare the last `x` runs while iterating on performance work:

```text
bench-results/history/*.tsv
perf-results/history/<backend>/<label>/*.summary.tsv
```

## Project Goals

- Fast filename and path search on Linux
- Low-overhead indexing with room for optional metadata tiers
- Query behavior that works well both interactively and in scripts
- Clear separation between daemon, CLI, and shared core logic
- A contributor-friendly codebase with straightforward automation

## Release Model

Toge follows Semantic Versioning.

- The canonical version is declared in the workspace root `Cargo.toml`
- Stable Git tags use the `vX.Y.Z` format
- Beta prereleases use `vX.Y.Z-beta.N`
- A rolling `nightly` tag backs the nightly prerelease channel
- Pull requests must carry exactly one of `release:major`, `release:minor`, `release:patch`, or `release:none`
- Merging the automated release PR on `main` creates the matching stable tag and triggers release publishing
- GitHub Actions runs reusable checks on pull requests, `main`, `release/*`, and release tags
- Nightly prerelease artifacts are built from `main` on a daily schedule

See [CONTRIBUTING.md](CONTRIBUTING.md) for the contribution workflow and release checklist.

## Roadmap

The next milestone is `v0.3.0`, focused on daily use:

- search ergonomics in the desktop client, including regex match highlighting
- power queries: `fuzzy:`, `dupe:`, `content:`, and week and month date filters
- faster, richer file previews
- desktop actions: file properties, batch actions, and export through the desktop's
  file chooser
- diagnostics with `toge doctor` and `toge update --check`
- `.deb`, `.rpm`, and `.AppImage` release packages, faster CI, and contributor docs

See [ROADMAP.md](ROADMAP.md) for the plan, the path to `1.0`, and how `0.x`
versions relate to the `release:*` pull request labels.

## Contributing

Contributions, bug reports, and design feedback are welcome.

If you want to help:

- read [CONTRIBUTING.md](CONTRIBUTING.md) for the development workflow
- review the crate READMEs and [Slint validation notes](toge-ui/validation.md) for project direction
- open an issue or pull request for focused, well-scoped changes

## Security

For security-sensitive reports, follow the guidance in [SECURITY.md](SECURITY.md).

## License

Toge is licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE) for the full text.
