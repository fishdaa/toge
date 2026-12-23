# Packaging

Packaging definitions for Linux distributions. They build from `v0.3.0` onward,
the first release whose source contains the files below. Release workflows do not
publish these packages yet; the supported download is still the binary archive.

| Path | Purpose |
| --- | --- |
| `install-files.sh` | Installs binaries, desktop entry, icon, completions, and man page below a destination root. Every package uses it, so the layout is defined once. |
| `completions/`, `man/` | Shell completions and `toge(1)`, also shipped in the release archive and installed by `scripts/install.sh` |
| `toge.spec` | RPM spec |
| `deb/build-deb.sh` | Builds a `.deb` from release binaries |
| `aur/PKGBUILD` | Arch User Repository recipe |
| `appimage/build-appimage.sh` | Stages an AppDir and runs `appimagetool` |

## Build

RPM (downloads the tagged source and crates, so it needs network access):

```bash
spectool -g -R packaging/toge.spec
rpmbuild -bb packaging/toge.spec
```

Debian and AppImage packages wrap existing binaries. Build them on the oldest
distribution you want to support, because they inherit its glibc requirement:

```bash
cargo build --release --locked -p toge -p toged -p toge-slint
packaging/deb/build-deb.sh            # needs dpkg-dev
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
