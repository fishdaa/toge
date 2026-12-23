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
- highlighting of the matched text in results

### 2. Power queries and diagnostics

- typo-tolerant matching (`fuzzy:`)
- duplicate finding by name and size (`dupe:`, `sizedupe:`)
- `toge doctor`, which checks the daemon, index, watcher, configuration, and
  desktop portal and explains what is degraded

### 3. Desktop actions and launcher flow

- richer file actions on search results
- a faster keyboard-only flow: summon, search, act, dismiss
- consistent behavior across KDE, GNOME, Sway, Hyprland, and niri

### 4. Packaging, CI, and docs

- RPM, Debian, Arch, and AppImage packaging definitions in
  [packaging/](packaging/README.md)
- shell completions for bash, zsh, and fish, and a `toge(1)` man page
- faster CI with offscreen visual checks and packaging validation
- an [agent and contributor workflow guide](docs/agent-workflow.md)

## Toward 1.0

- stabilize the CLI, query syntax, configuration, and IPC protocol
- publish the native packages with each release instead of building them by hand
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
