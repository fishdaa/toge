#!/usr/bin/env bash
# Build the .deb, .rpm, and .AppImage for this machine's architecture from
# target/release into dist/, with a <package>.sha256 beside each. Run it after
# package-artifacts.sh, which empties dist/.
#
# Uses APPIMAGETOOL or an appimagetool on PATH, and otherwise downloads the
# pinned one.

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
bin_dir="${1:-$root/target/release}"
out_dir="${2:-$root/dist}"
if [[ "$#" -gt 2 || "$bin_dir" == -* ]]; then
  printf 'usage: %s [bin-dir] [output-dir]\n' "${0##*/}" >&2
  exit 2
fi

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

if [[ -z "${APPIMAGETOOL:-}" ]] && ! command -v appimagetool >/dev/null; then
  "$root/packaging/appimage/fetch-appimagetool.sh" "$work/tools"
  export APPIMAGETOOL="$work/tools/appimagetool" APPIMAGE_RUNTIME="$work/tools/runtime"
fi

packages="$work/packages"
"$root/packaging/deb/build-deb.sh" "$bin_dir" "$packages"
"$root/packaging/rpm/build-rpm.sh" "$bin_dir" "$packages"
"$root/packaging/appimage/build-appimage.sh" "$bin_dir" "$packages"

mkdir -p "$out_dir"
out_dir="$(cd "$out_dir" && pwd)"
cd "$packages"
# A pattern that matches nothing stays literal and fails sha256sum.
for package in *.deb *.rpm *.AppImage; do
  sha256sum "$package" >"$package.sha256"
done
cp -- *.deb *.rpm *.AppImage *.sha256 "$out_dir"/
