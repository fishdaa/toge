#!/bin/sh
set -eu
prefix=${HOME}/.local; purge=no
while [ "$#" -gt 0 ]; do case $1 in --prefix) [ "$#" -ge 2 ] || exit 2; prefix=$2; shift 2 ;; --purge) purge=yes; shift ;; --help|-h) echo 'Usage: uninstall.sh [--prefix DIR] [--purge]'; exit 0 ;; *) echo "Unknown option: $1" >&2; exit 2 ;; esac; done
data_home=${XDG_DATA_HOME:-$HOME/.local/share}; config_home=${XDG_CONFIG_HOME:-$HOME/.config}
rm -f "$prefix/bin/toge" "$prefix/bin/toged" "$prefix/bin/toge-ui" "$prefix/bin/toge-slint" "$data_home/applications/toge.desktop" "$data_home/icons/hicolor/scalable/apps/toge.svg" "$config_home/autostart/toge.desktop"
rm -f "$data_home/bash-completion/completions/toge" "$data_home/zsh/site-functions/_toge" "$data_home/fish/vendor_completions.d/toge.fish" "$prefix/share/man/man1/toge.1"
rm -f "$data_home/dbus-1/services/io.github.fishdaa.Toge.SearchProvider.service" "$data_home/kio/servicemenus/toge-search.desktop" "$data_home/krunner/dbusplugins/toge-krunner.desktop" "$prefix/share/gnome-shell/search-providers/io.github.fishdaa.Toge.search-provider.ini"
if [ "$purge" = yes ]; then rm -rf "$config_home/toge" "${XDG_STATE_HOME:-$HOME/.local/state}/toge"; fi
echo 'Toge application files removed.'
