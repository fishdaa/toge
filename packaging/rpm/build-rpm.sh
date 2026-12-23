#!/usr/bin/env bash
# Build dist/toge-<version>-1.<arch>.rpm from already built release binaries,
# using packaging/toge.spec in its `prebuilt` mode. Requires rpmbuild and
# desktop-file-validate (rpm-build and desktop-file-utils; `rpm` on Debian/Ubuntu).

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
bin_dir="${1:-$root/target/release}"
out_dir="${2:-$root/dist}"

if [[ "$#" -gt 2 || "$bin_dir" == -* ]]; then
  printf 'usage: %s [bin-dir] [output-dir]\n' "${0##*/}" >&2
  exit 2
fi
for tool in rpmbuild desktop-file-validate; do
  command -v "$tool" >/dev/null || { printf '%s is required\n' "$tool" >&2; exit 1; }
done
for bin in toge toged toge-slint; do
  [[ -f "$bin_dir/$bin" ]] || { printf 'Missing binary: %s\n' "$bin_dir/$bin" >&2; exit 1; }
done
bin_dir="$(cd "$bin_dir" && pwd)"

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n1)"
# `-` is not allowed in an RPM version, and `~` sorts before the final release.
version="${version//-/\~}"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
umask 022
# Prerelease versions are not written to the spec, so set the version here.
sed "s/^\(Version:  *\).*/\1$version/" "$root/packaging/toge.spec" >"$work/toge.spec"

# An empty dist tag: the binaries are not tied to the building distribution.
rpmbuild -bb --with prebuilt \
  --define "_topdir $work/rpmbuild" \
  --define "dist %{nil}" \
  --define "toge_root $root" \
  --define "toge_bin_dir $bin_dir" \
  "$work/toge.spec"

mkdir -p "$out_dir"
find "$work/rpmbuild/RPMS" -name '*.rpm' -exec install -m 644 -t "$out_dir" {} +
