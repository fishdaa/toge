#!/usr/bin/env bash
# Stage dist/Toge.AppDir from already built release binaries and turn it into an
# AppImage. Set APPIMAGETOOL to use an appimagetool that is not on PATH, and
# APPIMAGE_RUNTIME to embed a local runtime instead of downloading the latest.
# fetch-appimagetool.sh downloads pinned copies of both.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
appdir_only=no
if [[ "${1:-}" == --appdir-only ]]; then
  appdir_only=yes
  shift
fi
bin_dir="${1:-$root/target/release}"
out_dir="${2:-$root/dist}"
if [[ "$#" -gt 2 || "$bin_dir" == -* ]]; then
  printf 'usage: %s [--appdir-only] [bin-dir] [output-dir]\n' "${0##*/}" >&2
  exit 2
fi

tool="${APPIMAGETOOL:-appimagetool}"
if [[ "$appdir_only" == no ]] && ! command -v "$tool" >/dev/null; then
  printf 'appimagetool is required: https://github.com/AppImage/appimagetool\n' >&2
  exit 1
fi

appdir="$out_dir/Toge.AppDir"
rm -rf "$appdir"
mkdir -p "$appdir"
"$root/packaging/install-files.sh" "$appdir" "$bin_dir" /usr
install -m 755 "$root/packaging/appimage/AppRun" "$appdir/AppRun"
# appimagetool reads the desktop entry and its icon from the AppDir root.
install -m 644 "$root/packaging/toge.desktop" "$root/packaging/toge.svg" "$appdir"/
ln -s toge.svg "$appdir/.DirIcon"
[[ "$appdir_only" == no ]] || { printf 'Staged %s\n' "$appdir"; exit 0; }

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n1)"
arch="$(uname -m)"
args=()
[[ -z "${APPIMAGE_RUNTIME:-}" ]] || args+=(--runtime-file "$APPIMAGE_RUNTIME")
# appimagetool is an AppImage itself; extracting it avoids needing FUSE, which
# CI runners and containers lack.
ARCH="$arch" APPIMAGE_EXTRACT_AND_RUN=1 "$tool" "${args[@]}" "$appdir" "$out_dir/toge-${version}-${arch}.AppImage"
