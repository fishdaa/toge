# Roadmap

This file records where Toge is heading. It is a plan, not a promise: scope can
move between milestones, and [CHANGELOG.md](CHANGELOG.md) is the record of what
actually shipped.

## v0.3.0

The theme of `v0.3.0` is daily use: finding things with less typing, seeing what
the daemon is doing, acting on results from the desktop, and installing Toge the
way each distribution expects.

### 1. Search ergonomics

Desktop client improvements that shorten the path from a vague memory to the
right file:

- search history and named, reusable searches
- completion for query modifiers while typing
- highlighting of the matched text in results, including the exact spans matched by
  `regex:` queries

### 2. Power queries and diagnostics

- typo-tolerant matching (`fuzzy:`)
- duplicate finding by name and size (`dupe:`, `sizedupe:`)
- searching inside text files (`content:`)
- calendar date filters: `dm:thisweek`, `dm:lastweek`, `dm:thismonth`, and
  `dm:lastmonth`
- `toge doctor`, which checks the daemon, index, watcher, configuration, and
  desktop portal and explains what is degraded
- `toge update --check`, which reports whether a newer release is available

### 3. Preview optimization and enhancement

- previews that appear faster and never hold up typing, scrolling, or selection
- less repeated work and memory when moving between files
- richer previews for the supported file types

### 4. Desktop actions and launcher flow

- richer file actions on search results
- a File Properties view
- batch actions on several selected results
- exporting results to a location picked in the desktop's own file chooser (XDG
  `FileChooser` portal)
- a faster keyboard-only flow: summon, search, act, dismiss
- results in the GNOME Shell overview and KRunner, and “Search in Toge” in file
  managers
- consistent behavior across KDE, GNOME, Sway, Hyprland, and niri

### 5. Packaging, CI, and docs

- `.deb`, `.rpm`, and `.AppImage` packages for x86_64 and ARM64, with SHA-256
  checksums, attached to every stable release
- an Arch `PKGBUILD`, and the definitions of every package, in
  [packaging/](packaging/README.md)
- shell completions for bash, zsh, and fish, and a `toge(1)` man page
- faster CI that runs each test suite once, with offscreen visual checks and
  packaging validation
- an [agent and contributor workflow guide](docs/agent-workflow.md)

## v0.4.0 and v0.4.1: interface redesign

The desktop client gets one consistent, native-looking interface that is readable
in both Light and Dark.

Shipped in `v0.4.0`:

- a modular Slint UI, semantic `Theme` color tokens, and a set of vector SVG icons
- a slim activity rail beside a full-width search bar with inline search options
- removable pills for the filters in the query
- a custom virtualized results table with file type icons and match highlighting
- a resizable preview pane with quick actions

In `v0.4.1`:

- an Options window with a sidebar, settings grouped into cards, and a live
  updates card that shows its state at a glance
- a status bar with an index health dot and shortcut hints that follow the
  configured keys
- dialogs that share the same surfaces, borders, and spacing, with text at a
  contrast of at least 4.5:1 in both themes

In `v0.4.2`:

- the desktop client is named `toge-ui` instead of `toge-slint`; installers and
  packages keep a `toge-slint` symlink, so existing keybinds keep working

## v0.4.x: everyday power features

Backward-compatible additions, released in small steps. Many are known from
Everything on Windows.

### Phase 1: finding what you just used

- run history: count what is opened from Toge, search it with `runcount:`, and
  sort by it, with a switch and a clear button in Options
- recent changes: `rc:` finds what the running daemon saw being created,
  modified, or renamed, without a disk scan
- custom filters and macros: name a search and use it like a built-in filter
- home search: choose what an empty search shows

### Phase 2: seeing and describing files

- a grid view with thumbnails
- an advanced search dialog that writes the query for you
- filters for media metadata, such as dimensions, duration, artist, and album

## v0.5.x: beyond one live index

### Phase 3

- offline file lists: save and search `.efu` lists, for example of drives that
  are not connected
- named instances, each with its own index and settings
- undo history for renames, moves, and other file actions
- an opt-in HTTP server, and a stable IPC protocol with an SDK

## Toward 1.0

- stabilize the CLI, query syntax, configuration, and IPC protocol
- publish to distribution repositories (AUR, COPR) in addition to release downloads
- keep widening watcher observability

## Versioning during 0.x

Toge follows Semantic Versioning, where a `0.x` release may still change public
interfaces. In practice:

| Bump | Used for |
| --- | --- |
| `0.x.0` (minor) | New features, and any breaking change to the CLI, query syntax, configuration, or IPC |
| `0.x.y` (patch) | Backward-compatible fixes, performance work, and dependency updates |
| `1.0.0` (major) | Declaring the public interfaces stable |

Every pull request carries exactly one release label. When the `Release PR`
workflow runs on `main`, the highest label merged since the last stable tag
decides the next version:

| Label | Next version from `0.2.5` | Changelog section |
| --- | --- | --- |
| `release:patch` | `0.2.6` | Fixed |
| `release:minor` | `0.3.0` | Added |
| `release:major` | `1.0.0` | Changed |
| `release:none` | no release, omitted from the changelog | – |

Because the automation always turns `release:major` into the next whole major
version, **do not use it for a breaking change during `0.x`**. Label the pull
request `release:minor` and describe the break in the changelog. Reserve
`release:major` for the deliberate step to `1.0.0`.

See [CONTRIBUTING.md](CONTRIBUTING.md#release-process) for how a release is cut.
