# Agent and contributor workflow

A short reference for people and coding agents changing Toge.
[AGENTS.md](../AGENTS.md) holds the binding rules for UI verification and
[CONTRIBUTING.md](../CONTRIBUTING.md) the pull request process; this guide
explains how to work within them.

## Workspace layout

| Path | Owns | Must not |
| --- | --- | --- |
| `toge-core/` | Index, query parsing, matching, sorting, config, IPC types, watchers | Print, own a process lifecycle, or depend on another workspace crate |
| `toged/` | Daemon lifecycle, index persistence, watching, serving requests | Contain query semantics or presentation |
| `toge/` | CLI output, exit codes, starting the daemon | Read the index directly or reimplement matching |
| `toge-ui/` | Desktop UI, previews, file actions, tray, global shortcuts, desktop search provider | Block the UI thread on IPC, file, or D-Bus work |
| `integrations/` | Launcher plugins that call the `toge` CLI, and file manager menus that start `toge-ui` | Use the IPC protocol directly |
| `packaging/`, `scripts/` | Distribution metadata, installer, release helpers | – |

Where a change belongs:

- New query syntax goes in `toge-core`, so the CLI, desktop client, and
  launchers all gain it together.
- Clients and daemons can be different versions during an upgrade. When changing
  IPC, extend it compatibly and test old and new peers.
- A new CLI flag also needs `usage()`, `toge/README.md`, the shell completions,
  and the man page. The Python suite checks each of them.

## Checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --lib --bins --tests
cargo test --workspace --doc
python3 -m unittest discover -s scripts/tests
```

Run a single crate or test while iterating (`cargo test -p toge-core matcher`),
and the full set before handing off. Tests must not touch the developer's real
configuration, index, or daemon: point `XDG_CONFIG_HOME`, `XDG_STATE_HOME`, and
`TOGE_SOCKET` at a temporary directory.

## Offscreen Slint visual tests

The examples named `toge-ui/examples/*_visual.rs` drive the real
`toge-ui/ui/main.slint` UI. Those with a headless platform render through
Slint's software renderer, without a GPU or display:

```bash
cargo run -p toge-ui --example theme_visual -- visual-test-artifacts/theme
ffmpeg -framerate 2 -i visual-test-artifacts/theme/frame-%04d.ppm visual-test-artifacts/theme.webm
```

Use the frame interval of the example for `-framerate`; `theme_visual` writes a
frame every 500 ms. Frames are uncompressed, so delete them when done.

When writing one:

- Create the window with
  `MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer)`. It repaints the
  whole frame each time. `ReusedBuffer` repaints only dirty regions and assumes
  the buffer still holds that window's previous frame, so clearing the buffer or
  switching between windows leaves stale or missing areas in the recording.
- Assert on state (properties, saved preferences, brightness), not just on
  frames existing, and exit nonzero on failure.
- Set `XDG_CONFIG_HOME`, `TOGE_SOCKET`, and similar variables before starting any
  thread.
- Look at the frames. Passing assertions do not reveal clipping or bad focus.
- Call the result offscreen Slint verification. It is not evidence of native
  window, compositor, or tray behavior.

CI runs `theme_visual` and `shortcuts_visual` and uploads their frames when a
check fails.

## Mock D-Bus portal

`toge-ui/examples/shortcuts_visual.rs` is the reference for testing the
`org.freedesktop.portal.GlobalShortcuts` client:

1. Start a private `dbus-daemon --session --nofork --print-address`.
2. Set `DBUS_SESSION_BUS_ADDRESS` to the printed address before any connection is
   made.
3. Serve a mock at `/org/freedesktop/portal/desktop` and claim
   `org.freedesktop.portal.Desktop`.
4. Kill the bus when the test ends, including on failure.

Never test against the developer's session bus: it can prompt them or change
their real shortcuts. Cover the paths that differ between desktops: a granted key
other than the requested one, `ShortcutsChanged`, a closed session, a version 1
portal without `ConfigureShortcuts`, and no portal at all.

## Cross-desktop checklist

Offscreen tests cannot cover compositor behavior. For changes to windows, focus,
the tray, clipboard, or global shortcuts, check the affected rows natively and
list the desktops you did not test. The notes are expectations to confirm, since
portal and tray support changes between desktop versions.

| Desktop | Global shortcuts | Tray |
| --- | --- | --- |
| KDE Plasma | Portal; the granted key can be changed in System Settings | Built in |
| GNOME | Portal in recent versions (48 and later) | Needs the AppIndicator extension |
| Sway | No portal support; bind `toge-ui --toggle` in the config | Bar with a tray, such as Waybar or swaybar |
| Hyprland | Portal through `xdg-desktop-portal-hyprland`; the key is bound in the Hyprland config | Bar with a tray, such as Waybar |
| niri | No portal support; bind `toge-ui --toggle` with `spawn` | Bar with a tray, such as Waybar or Noctalia |

On each desktop:

- [ ] `toge-ui --toggle` shows, focuses, and hides the window, and typing goes
      to the search field at once
- [ ] The global shortcut works, or Options → Shortcuts shows the fallback command
- [ ] The tray menu works; without a tray, closing the window does not strand a
      hidden process
- [ ] `toge-ui --background` starts without opening a window
- [ ] Copying a path or file pastes into the desktop's file manager
- [ ] Open and Open containing folder launch the default applications
- [ ] System theme follows the desktop, and Light and Dark override it
- [ ] Text is sharp and nothing is clipped at 100% and fractional scaling
- [ ] The window behaves when tiled narrow and when floating

## Release rules

- Pick the release label using the [`0.x` rules](../ROADMAP.md#versioning-during-0x).
- Do not bump versions in feature branches. The `Release PR` workflow does it.
- For a manual bump, run the helper and then refresh the lockfile:

  ```bash
  scripts/release/set-version.sh X.Y.Z
  cargo update --workspace --offline
  git diff --stat Cargo.lock
  ```

  `set-version.sh` updates `Cargo.toml` and the stable packaging versions, but
  not `Cargo.lock`. The `--workspace --offline` flags refresh only this
  workspace's entries; the lockfile diff must show the four Toge crates and no
  third-party change. Packages build with `--locked` and fail on a stale lockfile.
- Keep `release-notes.md` equal to the current version's changelog section.
- Do not commit, push, tag, or publish unless asked to.
