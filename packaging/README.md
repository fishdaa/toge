# Packaging

Packaging definitions for Linux distributions. They build from `v0.3.0` onward,
the first release whose source contains the files below. Stable releases attach the
`.deb`, `.rpm`, and `.AppImage` for x86_64 and ARM64, each with a `.sha256` file,
beside the binary archives. Beta and nightly releases carry the archives only.

| Path | Purpose |
| --- | --- |
| `install-files.sh` | Installs binaries, the `toge-slint` compatibility symlink to `toge-ui`, desktop entry, icon, completions, man page, and desktop integration below a destination root. Every package uses it, so the layout is defined once. |
| `completions/`, `man/` | Shell completions and `toge(1)`, also shipped in the release archive and installed by `scripts/install.sh` |
| `integration/` | D-Bus service, GNOME Shell and KRunner search provider descriptors, and the Dolphin service menu, also shipped in the release archive |
| `toge.spec` | RPM spec; builds from the tagged source, or packages existing binaries `--with prebuilt` |
| `rpm/build-rpm.sh` | Builds an `.rpm` from release binaries |
| `deb/build-deb.sh` | Builds a `.deb` from release binaries |
| `aur/PKGBUILD` | Arch User Repository recipe |
| `appimage/build-appimage.sh` | Stages an AppDir and runs `appimagetool` |
| `appimage/fetch-appimagetool.sh` | Downloads `appimagetool` and its runtime, pinned by version and SHA-256 |

## Build

Everything a release publishes for this machine's architecture, into `dist/`:

```bash
cargo build --release --locked -p toge -p toged -p toge-ui
scripts/release/package-native.sh   # needs dpkg-dev, rpmbuild, desktop-file-utils
```

It downloads the pinned `appimagetool` unless one is on `PATH` or `APPIMAGETOOL`
is set. Release workflows run it on Ubuntu 22.04, which sets the minimum glibc.

RPM from source (downloads the tagged source and crates, so it needs network access):

```bash
spectool -g -R packaging/toge.spec
rpmbuild -bb packaging/toge.spec
```

The other package scripts wrap existing binaries. Build them on the oldest
distribution you want to support, because they inherit its glibc requirement:

```bash
cargo build --release --locked -p toge -p toged -p toge-ui
packaging/deb/build-deb.sh            # needs dpkg-dev
packaging/rpm/build-rpm.sh            # needs rpmbuild and desktop-file-utils
packaging/appimage/build-appimage.sh  # needs appimagetool, or APPIMAGETOOL=<path>
```

Arch, after the release is tagged:

```bash
cd packaging/aur
updpkgsums
makepkg --printsrcinfo > .SRCINFO
makepkg -s
```

Commit the resulting checksum and `.SRCINFO` to the AUR repository, not here.

## Rules

- `scripts/release/set-version.sh` updates the spec and `PKGBUILD` for stable
  versions. Prerelease versions leave them alone.
- Packages do not grant `toged` file capabilities. Live updates work through
  `inotify`; `fanotify` stays opt-in, and has to be granted again after each
  upgrade because replacing the binary drops the capabilities.
- An AppImage cannot hold file capabilities, so it always uses `inotify`. It
  relies on the host's fontconfig, xkbcommon, and Wayland or X11 libraries. Run
  it through a symlink named `toge` to get the CLI.
- When a CLI flag changes, update all three completions and the man page.
  `scripts/tests/test_packaging.py` fails when one is missing.
