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
prefix=${3:-/usr}
root=$1$prefix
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

# Search in the GNOME Shell overview and KRunner, answered by toge-ui over D-Bus, and
# "Search in Toge" in Dolphin. D-Bus needs the full path of the program.
service=share/dbus-1/services/io.github.fishdaa.Toge.SearchProvider.service
put 644 "$src/integration/io.github.fishdaa.Toge.SearchProvider.service" "$service"
if [ "$prefix" != /usr ]; then
  program=$prefix/bin/toge-ui
  case $program in
    *[!A-Za-z0-9_./+:@%,-]*)
      # D-Bus splits the line like a shell. Within single quotes only a single quote is
      # special, but dbus-daemon first resolves backslash escapes in the whole line.
      program=$(printf '%s' "$program" | sed "s/\\\\/&&/g; s/'/'\"'\"'/g")
      program="'$program'"
      ;;
  esac
  # Not `awk -v`, which would resolve backslashes as well.
  EXEC_LINE="Exec=$program --search-provider" awk '
    /^Exec=/ { print ENVIRON["EXEC_LINE"]; next }
    { print }' \
    "$src/integration/io.github.fishdaa.Toge.SearchProvider.service" >"$root/$service"
fi
put 644 "$src/integration/io.github.fishdaa.Toge.search-provider.ini" \
  share/gnome-shell/search-providers/io.github.fishdaa.Toge.search-provider.ini
put 644 "$src/integration/toge-krunner.desktop" share/krunner/dbusplugins/toge-krunner.desktop
put 644 "$src/integration/toge-search.desktop" share/kio/servicemenus/toge-search.desktop
