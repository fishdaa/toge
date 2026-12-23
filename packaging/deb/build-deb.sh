#!/usr/bin/env bash
# Build dist/toge_<version>_<arch>.deb from already built release binaries.
# Requires dpkg-deb and dpkg-shlibdeps (Debian/Ubuntu package: dpkg-dev).

set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
bin_dir="${1:-$root/target/release}"
out_dir="${2:-$root/dist}"

if [[ "$#" -gt 2 || "$bin_dir" == -* ]]; then
  printf 'usage: %s [bin-dir] [output-dir]\n' "${0##*/}" >&2
  exit 2
fi
for tool in dpkg dpkg-deb dpkg-shlibdeps; do
  command -v "$tool" >/dev/null || { printf '%s is required (dpkg-dev)\n' "$tool" >&2; exit 1; }
done

version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -n1)"
# `~` sorts before the final release, unlike the `-` of a SemVer prerelease.
version="$(sed 's/-/~/' <<<"$version")"
arch="$(dpkg --print-architecture)"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkg="$work/toge"
mkdir "$pkg"
chmod 755 "$pkg"
umask 022

"$root/packaging/install-files.sh" "$pkg" "$bin_dir" /usr
gzip -9n "$pkg/usr/share/man/man1/toge.1"
doc="$pkg/usr/share/doc/toge"
mkdir -p "$doc"
install -m 644 "$root/packaging/deb/copyright" "$doc/copyright"
gzip -9nc "$root/CHANGELOG.md" >"$doc/changelog.gz"

# dpkg-shlibdeps derives versioned library dependencies, including the minimum
# glibc, but insists on running beside a debian/control file.
mkdir "$work/debian"
printf 'Source: toge\n\nPackage: toge\nArchitecture: any\n' >"$work/debian/control"
shlibs="$(cd "$work" && dpkg-shlibdeps -O toge/usr/bin/toge toge/usr/bin/toged toge/usr/bin/toge-slint)"
shlibs="${shlibs#shlibs:Depends=}"
[[ -n "$shlibs" ]] || { printf 'could not determine library dependencies\n' >&2; exit 1; }

installed_size="$(du -sk "$pkg/usr" | cut -f1)"
mkdir "$pkg/DEBIAN"
sed -e "s|@VERSION@|$version|" -e "s|@ARCH@|$arch|" \
  -e "s|@INSTALLED_SIZE@|$installed_size|" -e "s/@SHLIBS@/$shlibs/" \
  "$root/packaging/deb/control.in" >"$pkg/DEBIAN/control"

mkdir -p "$out_dir"
deb="$out_dir/toge_${version}_${arch}.deb"
dpkg-deb --root-owner-group --build "$pkg" "$deb"
