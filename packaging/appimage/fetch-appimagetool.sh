#!/usr/bin/env bash
# Download the pinned appimagetool and AppImage runtime for this machine into a
# directory, verifying both. The runtime is pinned too because appimagetool
# otherwise downloads the latest one on every run.
#
# To update, change the versions and take the checksums from the release assets.

set -euo pipefail

if [[ "$#" -ne 1 || "$1" == -* ]]; then
  printf 'usage: %s <output-dir>\n' "${0##*/}" >&2
  exit 2
fi
out_dir="$1"

tool_version=1.9.1
runtime_version=20251108
arch="$(uname -m)"
case "$arch" in
  x86_64)
    tool_sha256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
    runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
    ;;
  aarch64)
    tool_sha256=f0837e7448a0c1e4e650a93bb3e85802546e60654ef287576f46c71c126a9158
    runtime_sha256=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
    ;;
  *)
    printf 'no pinned appimagetool for %s\n' "$arch" >&2
    exit 1
    ;;
esac

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# fetch URL SHA256 NAME: only a verified file reaches the output directory.
fetch() {
  curl -fsSL --retry 3 -o "$work/$3" "$1"
  printf '%s  %s\n' "$2" "$work/$3" | sha256sum -c - >&2
}

base=https://github.com/AppImage
fetch "$base/appimagetool/releases/download/$tool_version/appimagetool-$arch.AppImage" \
  "$tool_sha256" appimagetool
fetch "$base/type2-runtime/releases/download/$runtime_version/runtime-$arch" \
  "$runtime_sha256" runtime

mkdir -p "$out_dir"
install -m 755 "$work/appimagetool" "$out_dir/appimagetool"
install -m 644 "$work/runtime" "$out_dir/runtime"
