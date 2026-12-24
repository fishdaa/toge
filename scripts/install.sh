#!/bin/sh
set -eu

repo=fishdaa/toge
prefix=${HOME}/.local
autostart=yes
autostart_explicit=no
caps=yes
assume=no
version=
roots=
roots_explicit=no
watcher=
watcher_explicit=no
index_size=false
index_size_explicit=no
completions=yes
man_page=yes

usage() {
  echo 'Usage: install.sh [--prefix DIR] [--roots PATHS] [--watcher inotify|fanotify] [--index-size] [--no-autostart] [--no-caps] [--no-completions] [--no-man] [--yes] [--version TAG]'
}

while [ "$#" -gt 0 ]; do
  case $1 in
    --prefix)
      [ "$#" -ge 2 ] || { usage >&2; exit 2; }
      prefix=$2
      shift 2
      ;;
    --roots)
      [ "$#" -ge 2 ] || { usage >&2; exit 2; }
      roots=$2
      roots_explicit=yes
      shift 2
      ;;
    --watcher)
      [ "$#" -ge 2 ] || { usage >&2; exit 2; }
      case $2 in
        inotify|fanotify) watcher=$2; watcher_explicit=yes ;;
        *) echo "Invalid watcher mode: $2 (expected inotify or fanotify)" >&2; usage >&2; exit 2 ;;
      esac
      shift 2
      ;;
    --index-size)
      index_size=true
      index_size_explicit=yes
      shift
      ;;
    --no-autostart)
      autostart=no
      autostart_explicit=yes
      shift
      ;;
    --no-caps)
      caps=no
      shift
      ;;
    --no-completions)
      completions=no
      shift
      ;;
    --no-man)
      man_page=no
      shift
      ;;
    --yes|-y)
      assume=yes
      shift
      ;;
    --version)
      [ "$#" -ge 2 ] || { usage >&2; exit 2; }
      version=$2
      shift 2
      ;;
    --help|-h)
      usage
      exit 0
      ;;
    *)
      echo "Unknown option: $1" >&2
      usage >&2
      exit 2
      ;;
  esac
done

data_home=${XDG_DATA_HOME:-$HOME/.local/share}
config_home=${XDG_CONFIG_HOME:-$HOME/.config}
cfg="$config_home/toge/config.toml"

trim_ws() {
  printf '%s' "$1" | sed 's/^[[:space:]]*//; s/[[:space:]]*$//'
}

roots_has_root_fs() {
  old_ifs=$IFS
  IFS=,
  set -f
  for item in $1; do
    trimmed=$(trim_ws "$item")
    if [ "$trimmed" = / ]; then
      set +f
      IFS=$old_ifs
      return 0
    fi
  done
  set +f
  IFS=$old_ifs
  return 1
}

format_roots_toml() {
  old_ifs=$IFS
  IFS=,
  set -f
  out=
  for item in $1; do
    trimmed=$(trim_ws "$item")
    [ -n "$trimmed" ] || continue
    escaped=$(printf '%s' "$trimmed" | sed 's/\\/\\\\/g; s/"/\\"/g')
    if [ -n "$out" ]; then
      out="$out, \"$escaped\""
    else
      out="\"$escaped\""
    fi
  done
  set +f
  IFS=$old_ifs
  printf '[%s]' "$out"
}

write_config=no
merge_config=no
if [ ! -e "$cfg" ]; then
  write_config=yes
elif [ "$roots_explicit" = yes ] || [ "$index_size_explicit" = yes ]; then
  merge_config=yes
fi

desktop_exec_arg() {
  if printf '%s' "$1" | LC_ALL=C grep -Eq '[[:space:]"''\\`$><~|&;*?#()=]'; then
    escaped=$(printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g; s/`/\\`/g; s/\$/\\$/g')
    printf '"%s"' "$escaped"
  else
    printf '%s' "$1"
  fi
}

upsert_toml_key() {
  file=$1
  section=$2
  key=$3
  val=$4
  tmp_cfg="${file}.tmp.$$"
  awk -v sec="[$section]" -v k="$key" -v v="$val" '
    BEGIN { in_sec = 0; found_sec = 0; updated = 0 }
    /^[[:space:]]*\[.*\][[:space:]]*$/ {
      if (in_sec && !updated) {
        print k " = " v
        updated = 1
      }
      trimmed = $0
      gsub(/^[[:space:]]+|[[:space:]]+$/, "", trimmed)
      if (trimmed == sec) {
        in_sec = 1
        found_sec = 1
      } else {
        in_sec = 0
      }
      print
      next
    }
    {
      if (in_sec && $0 ~ "^[[:space:]]*" k "[[:space:]]*=") {
        print k " = " v
        updated = 1
        next
      }
      print
    }
    END {
      if (!found_sec) {
        print ""
        print sec
        print k " = " v
      } else if (in_sec && !updated) {
        print k " = " v
      }
    }
  ' "$file" > "$tmp_cfg" && mv "$tmp_cfg" "$file"
}

if [ "$assume" != yes ] && [ -t 0 ]; then
  if [ "$roots_explicit" != yes ]; then
    printf '1. Directories to watch/index [%s] (comma-separated paths or /): ' "$HOME"
    IFS= read -r answer || answer=
    if [ -n "$answer" ]; then
      roots=$answer
    else
      roots=$HOME
    fi
  fi

  if [ "$watcher_explicit" != yes ]; then
    if roots_has_root_fs "$roots"; then
      default_watcher=2
    else
      default_watcher=1
    fi
    echo '2. Watcher mode:'
    echo '   [1] Standard (inotify, no admin password - default for $HOME)'
    echo '   [2] System-wide (fanotify, requires setcap - recommended for / or huge trees)'
    printf '   Choose [1/2, default %s]: ' "$default_watcher"
    IFS= read -r answer || answer=
    [ -n "$answer" ] || answer=$default_watcher
    case $answer in
      2|fanotify) watcher=fanotify ;;
      1|inotify) watcher=inotify ;;
      *) watcher=inotify ;;
    esac
  fi

  if [ "$autostart_explicit" != yes ]; then
    printf '3. Start on login (toge-ui --background)? [Y/n]: '
    IFS= read -r answer || answer=
    case $answer in
      [nN]*) autostart=no ;;
      *) autostart=yes ;;
    esac
  fi

  if [ "$index_size_explicit" != yes ]; then
    printf '4. Index file sizes? [y/N]: '
    IFS= read -r answer || answer=
    case $answer in
      [yY]*) index_size=true ;;
      *) index_size=false ;;
    esac
  fi

  if [ -e "$cfg" ] && [ "$write_config" != yes ]; then
    printf 'Existing config found at %s. Overwrite? [y/N]: ' "$cfg"
    IFS= read -r answer || answer=
    case $answer in
      [yY]*) write_config=yes ;;
    esac
  fi
fi

[ -n "$roots" ] || roots=$HOME
[ -n "$watcher" ] || watcher=inotify

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cleanup() { [ -z "${tmp:-}" ] || rm -rf "$tmp"; }
trap cleanup EXIT HUP INT TERM

# Releases through v0.4.1 ship the desktop client as toge-slint, and this script can
# install any release with --version.
ui_source() {
  if [ -x "$script_dir/toge-ui" ]; then echo toge-ui; else echo toge-slint; fi
}

if [ ! -x "$script_dir/$(ui_source)" ] || [ ! -x "$script_dir/toge" ] || [ ! -x "$script_dir/toged" ]; then
  command -v curl >/dev/null 2>&1 || { echo 'curl is required for remote installation' >&2; exit 1; }
  command -v tar >/dev/null 2>&1 || { echo 'tar is required' >&2; exit 1; }
  arch=$(uname -m)
  case $arch in
    x86_64|amd64) target=linux-x86_64 ;;
    aarch64|arm64) target=linux-aarch64 ;;
    *) echo "Unsupported architecture: $arch" >&2; exit 1 ;;
  esac
  if [ -z "$version" ]; then
    version=$(curl -fsSL "https://api.github.com/repos/$repo/releases/latest" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' | head -n 1)
  fi
  [ -n "$version" ] || { echo 'Could not determine release version' >&2; exit 1; }
  name="toge-${version}-${target}"
  tmp=$(mktemp -d)
  base="https://github.com/$repo/releases/download/$version/$name"
  curl -fL "$base.tar.gz" -o "$tmp/$name.tar.gz"
  curl -fL "$base.sha256" -o "$tmp/$name.sha256"
  (cd "$tmp" && awk -v f="$name.tar.gz" '{print $1 "  " f}' "$name.sha256" | sha256sum -c -)
  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  script_dir="$tmp/$name"
fi

mkdir -p "$prefix/bin" "$data_home/icons/hicolor/scalable/apps" "$data_home/applications"
for bin in toge toged; do
  install -m 755 "$script_dir/$bin" "$prefix/bin/$bin"
done
install -m 755 "$script_dir/$(ui_source)" "$prefix/bin/toge-ui"
# The former name keeps existing keybinds and scripts working.
ln -sf toge-ui "$prefix/bin/toge-slint"
install -m 644 "$script_dir/toge.svg" "$data_home/icons/hicolor/scalable/apps/toge.svg"
install -m 644 "$script_dir/toge.desktop" "$data_home/applications/toge.desktop"
ui_bin="$prefix/bin/toge-ui"
ui_exec=$(desktop_exec_arg "$ui_bin")
awk -v try_exec="$ui_bin" -v exec_val="$ui_exec" '
  /^TryExec=/ { print "TryExec=" try_exec; next }
  /^Exec=/ { print "Exec=" exec_val; next }
  { print }
' "$data_home/applications/toge.desktop" > "$data_home/applications/.toge.desktop.tmp"
mv "$data_home/applications/.toge.desktop.tmp" "$data_home/applications/toge.desktop"

# Releases before v0.3.0 ship neither completions nor a man page, and this script
# can install any release with --version, so missing files are skipped.
install_optional() {
  [ -f "$script_dir/$1" ] || return 0
  mkdir -p "$(dirname -- "$2")"
  install -m 644 "$script_dir/$1" "$2"
}
if [ "$completions" = yes ]; then
  install_optional completions/toge.bash "$data_home/bash-completion/completions/toge"
  install_optional completions/_toge "$data_home/zsh/site-functions/_toge"
  install_optional completions/toge.fish "$data_home/fish/vendor_completions.d/toge.fish"
fi
if [ "$man_page" = yes ]; then
  install_optional man/toge.1 "$prefix/share/man/man1/toge.1"
fi

# Desktop search (GNOME Shell and KRunner) and the Dolphin menu, from v0.4.3. The
# installed files name the full path of toge-ui, which may not be on the PATH of the
# session.
# install_with_exec MODE SOURCE TARGET ARGUMENTS
install_with_exec() {
  [ -f "$script_dir/integration/$2" ] || return 0
  mkdir -p "$(dirname -- "$3")"
  # Not `awk -v`, which would read the backslashes in a quoted path.
  EXEC_LINE="Exec=$ui_exec $4" awk '
    /^Exec=/ { print ENVIRON["EXEC_LINE"]; next }
    { print }
  ' "$script_dir/integration/$2" > "$3.tmp"
  chmod "$1" "$3.tmp"
  mv "$3.tmp" "$3"
}
service=io.github.fishdaa.Toge.SearchProvider.service
install_with_exec 644 "$service" "$data_home/dbus-1/services/$service" --search-provider
# Dolphin only trusts menus in the home folder that are executable.
install_with_exec 755 toge-search.desktop "$data_home/kio/servicemenus/toge-search.desktop" '--in-folder %f'
install_optional integration/toge-krunner.desktop "$data_home/krunner/dbusplugins/toge-krunner.desktop"
gnome_provider=io.github.fishdaa.Toge.search-provider.ini
install_optional "integration/$gnome_provider" "$prefix/share/gnome-shell/search-providers/$gnome_provider"

if [ "$autostart" = yes ]; then
  mkdir -p "$config_home/autostart"
  printf '[Desktop Entry]\nType=Application\nName=Toge\nComment=Start Toge hidden at login\nTryExec=%s\nExec=%s --background\nIcon=toge\nTerminal=false\nX-GNOME-Autostart-enabled=true\n' "$ui_bin" "$ui_exec" > "$config_home/autostart/toge.desktop"
else
  rm -f "$config_home/autostart/toge.desktop"
fi

mkdir -p "$config_home/toge"
if [ "$write_config" = yes ]; then
  roots_toml=$(format_roots_toml "$roots")
  printf '[index]\nsize = %s\n\n[roots]\nauto_detect = false\ninclude = %s\n' "$index_size" "$roots_toml" > "$cfg"
elif [ "$merge_config" = yes ]; then
  if [ "$index_size_explicit" = yes ]; then
    upsert_toml_key "$cfg" index size "$index_size"
  fi
  if [ "$roots_explicit" = yes ]; then
    roots_toml=$(format_roots_toml "$roots")
    upsert_toml_key "$cfg" roots auto_detect false
    upsert_toml_key "$cfg" roots include "$roots_toml"
  fi
fi

if [ "$caps" = yes ] && [ "$watcher" = fanotify ]; then
  if command -v setcap >/dev/null 2>&1; then
    if command -v pkexec >/dev/null 2>&1 && [ "$assume" != yes ]; then
      pkexec setcap cap_sys_admin,cap_dac_read_search+ep "$prefix/bin/toged" || echo 'Capability grant declined or failed; run sudo setcap cap_sys_admin,cap_dac_read_search+ep toged to enable fanotify.' >&2
    elif command -v sudo >/dev/null 2>&1; then
      sudo setcap cap_sys_admin,cap_dac_read_search+ep "$prefix/bin/toged" || echo 'Could not grant daemon capabilities; falling back to inotify.' >&2
    else
      echo 'No pkexec/sudo available; run setcap cap_sys_admin,cap_dac_read_search+ep toged to enable fanotify.' >&2
    fi
  else
    echo 'setcap is missing; install libcap tools and grant toged capabilities to enable fanotify.' >&2
  fi
fi

command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database "$data_home/applications" >/dev/null 2>&1 || :
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t "$data_home/icons/hicolor" >/dev/null 2>&1 || :
case :${PATH}: in
  *:"$prefix/bin":*) : ;;
  *) echo "Warning: $prefix/bin is not on PATH." >&2 ;;
esac
# GNOME Shell reads search providers from system folders only.
if [ -f "$prefix/share/gnome-shell/search-providers/$gnome_provider" ] && command -v gnome-shell >/dev/null 2>&1; then
  case $prefix in
    /usr|/usr/local) : ;;
    *)
      echo 'To see Toge results in the GNOME overview, run this and log in again:'
      echo "  sudo install -Dm644 \"$prefix/share/gnome-shell/search-providers/$gnome_provider\" -t /usr/local/share/gnome-shell/search-providers"
      ;;
  esac
fi
echo "Toge installed to $prefix/bin"
