#!/bin/sh
set -eu
repo=fishdaa/toge
prefix=${HOME}/.local
autostart=yes caps=yes assume=no version=
usage() { echo 'Usage: install.sh [--prefix DIR] [--no-autostart] [--no-caps] [--yes] [--version TAG]'; }
while [ "$#" -gt 0 ]; do
  case $1 in
    --prefix) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; prefix=$2; shift 2 ;;
    --no-autostart) autostart=no; shift ;;
    --no-caps) caps=no; shift ;;
    --yes|-y) assume=yes; shift ;;
    --version) [ "$#" -ge 2 ] || { usage >&2; exit 2; }; version=$2; shift 2 ;;
    --help|-h) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 2 ;;
  esac
done
data_home=${XDG_DATA_HOME:-$HOME/.local/share}
config_home=${XDG_CONFIG_HOME:-$HOME/.config}
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cleanup() { [ -z "${tmp:-}" ] || rm -rf "$tmp"; }
trap cleanup EXIT HUP INT TERM
if [ ! -x "$script_dir/toge-slint" ] || [ ! -x "$script_dir/toge" ] || [ ! -x "$script_dir/toged" ]; then
  command -v curl >/dev/null 2>&1 || { echo 'curl is required for remote installation' >&2; exit 1; }
  command -v tar >/dev/null 2>&1 || { echo 'tar is required' >&2; exit 1; }
  arch=$(uname -m); case $arch in x86_64|amd64) target=linux-x86_64 ;; aarch64|arm64) target=linux-aarch64 ;; *) echo "Unsupported architecture: $arch" >&2; exit 1 ;; esac
  if [ -z "$version" ]; then version=$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1); fi
  [ -n "$version" ] || { echo 'Could not determine release version' >&2; exit 1; }
  name="toge-${version}-${target}"; tmp=$(mktemp -d); base="https://github.com/$repo/releases/download/$version/$name"
  curl -fL "$base.tar.gz" -o "$tmp/$name.tar.gz"
  curl -fL "$base.sha256" -o "$tmp/$name.sha256"
  (cd "$tmp" && awk -v f="$name.tar.gz" '{print $1 "  " f}' "$name.sha256" | sha256sum -c -)
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"; script_dir="$tmp/$name"
fi
mkdir -p "$prefix/bin" "$data_home/icons/hicolor/scalable/apps" "$data_home/applications"
for bin in toge toged toge-slint; do install -m 755 "$script_dir/$bin" "$prefix/bin/$bin"; done
install -m 644 "$script_dir/toge.svg" "$data_home/icons/hicolor/scalable/apps/toge.svg"
install -m 644 "$script_dir/toge.desktop" "$data_home/applications/toge.desktop"
sed "s|^TryExec=.*|TryExec=$prefix/bin/toge-slint|; s|^Exec=.*|Exec=$prefix/bin/toge-slint|" "$data_home/applications/toge.desktop" > "$data_home/applications/.toge.desktop.tmp"
mv "$data_home/applications/.toge.desktop.tmp" "$data_home/applications/toge.desktop"
if [ "$autostart" = yes ]; then
  mkdir -p "$config_home/autostart"
  printf '[Desktop Entry]\nType=Application\nName=Toge\nComment=Start Toge hidden at login\nTryExec=%s/bin/toge-slint\nExec=%s/bin/toge-slint --hide\nIcon=toge\nTerminal=false\nX-GNOME-Autostart-enabled=true\n' "$prefix" "$prefix" > "$config_home/autostart/toge.desktop"
fi
if [ "$caps" = yes ]; then
  if command -v setcap >/dev/null 2>&1; then
    if command -v pkexec >/dev/null 2>&1 && [ "$assume" != yes ]; then pkexec setcap cap_sys_admin,cap_dac_read_search+ep "$prefix/bin/toged" || echo 'Capability grant declined or failed; run sudo setcap cap_sys_admin,cap_dac_read_search+ep toged to enable live updates.' >&2
    elif command -v sudo >/dev/null 2>&1; then sudo setcap cap_sys_admin,cap_dac_read_search+ep "$prefix/bin/toged" || echo 'Could not grant daemon capabilities; live updates may be unavailable.' >&2
    else echo 'No pkexec/sudo available; run setcap cap_sys_admin,cap_dac_read_search+ep toged to enable live updates.' >&2; fi
  else echo 'setcap is missing; install libcap tools and grant toged capabilities to enable live updates.' >&2; fi
fi
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$data_home/applications" >/dev/null 2>&1 || :
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$data_home/icons/hicolor" >/dev/null 2>&1 || :
case :${PATH}: in *:"$prefix/bin":*) : ;; *) echo "Warning: $prefix/bin is not on PATH." >&2 ;; esac
echo "Toge installed to $prefix/bin"
