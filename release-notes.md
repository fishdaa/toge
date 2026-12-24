### Changed

- **Renamed desktop client from `toge-slint` to `toge-ui` (#82):** Renamed the desktop crate, workspace folder, and installed binary to `toge-ui` (matching `toge-core`) across the `.desktop` entry, docs, man page, and Noctalia plugin. All packages (`.rpm`, `.deb`, `.AppImage`, `.tar.gz`, `PKGBUILD`) and `install.sh` install a `toge-slint -> toge-ui` compatibility symlink so existing user keybinds continue working without interruption.
