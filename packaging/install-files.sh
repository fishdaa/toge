#!/bin/sh
# Install Toge's files below DESTDIR. Shared by the RPM, Debian, Arch, and
# AppImage packaging so the installed layout is defined only here.
#
# Package builds deliberately do not grant toged file capabilities: live updates
# work through inotify, and fanotify stays an explicit opt-in by the user.
set -eu

if [ "$#" -lt 2 ] || [ "$#" -gt 3 ]; then
  echo "Usage: ${0##*/} DESTDIR BIN_DIR [PREFIX]" >&2
  exit 2
fi
bin_dir=$2
root=$1${3:-/usr}
src=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

for bin in toge toged toge-ui; do
  [ -f "$bin_dir/$bin" ] || { echo "Missing binary: $bin_dir/$bin" >&2; exit 1; }
done

# put MODE SOURCE TARGET; plain mkdir keeps this independent of GNU `install -D`.
put() {
  mkdir -p "$(dirname -- "$root/$3")"
  install -m "$1" "$2" "$root/$3"
}

# toge and toge-ui prefer the toged beside them, so all three share bin/.
for bin in toge toged toge-ui; do
  put 755 "$bin_dir/$bin" "bin/$bin"
done
# The former name of toge-ui keeps existing keybinds and scripts working.
ln -sf toge-ui "$root/bin/toge-slint"
put 644 "$src/toge.desktop" share/applications/toge.desktop
put 644 "$src/toge.svg" share/icons/hicolor/scalable/apps/toge.svg
put 644 "$src/completions/toge.bash" share/bash-completion/completions/toge
put 644 "$src/completions/_toge" share/zsh/site-functions/_toge
put 644 "$src/completions/toge.fish" share/fish/vendor_completions.d/toge.fish
put 644 "$src/man/toge.1" share/man/man1/toge.1
