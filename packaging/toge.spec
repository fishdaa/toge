# Version is updated by scripts/release/set-version.sh for stable releases.
#
# The build downloads crates from crates.io, so it needs network access
# (for example `mock --enable-network` or COPR's "Enable internet access").
#
# `--with prebuilt` packages existing binaries instead; packaging/rpm/build-rpm.sh
# uses it and defines toge_root (the checkout) and toge_bin_dir.
%bcond_with prebuilt

# The release profile carries no debug information to split out.
%global debug_package %{nil}

Name:           toge
Version:        0.4.2
Release:        1%{?dist}
Summary:        Fast local file search with a daemon, CLI, and desktop client
License:        Apache-2.0
URL:            https://github.com/fishdaa/toge
%if %{without prebuilt}
Source0:        %{url}/archive/refs/tags/v%{version}/%{name}-%{version}.tar.gz
%endif
ExclusiveArch:  x86_64 aarch64

%if %{without prebuilt}
BuildRequires:  cargo >= 1.92
BuildRequires:  rust >= 1.92
BuildRequires:  gcc
BuildRequires:  desktop-file-utils
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(xkbcommon)
%endif

# Loaded at run time by the desktop client, so not detected automatically.
Requires:       libwayland-client
Requires:       libxkbcommon
Requires:       hicolor-icon-theme
Requires:       xdg-utils
Recommends:     libX11
Recommends:     libXcursor
Recommends:     libXi
Recommends:     libxkbcommon-x11
# "Enable live updates" grants toged capabilities with pkexec and setcap.
Recommends:     libcap
Recommends:     polkit
# File previews.
Recommends:     poppler-utils
Suggests:       ffmpeg-free

%description
Toge indexes local files in a background daemon and searches them instantly
from a command line client or a Slint desktop client.

%prep
%if %{with prebuilt}
%setup -q -c -T
cp -R "%{toge_root}/packaging" .
cp "%{toge_root}/LICENSE" "%{toge_root}/README.md" "%{toge_root}/CHANGELOG.md" .
%else
%autosetup
%endif

%build
%if %{without prebuilt}
gui_pkg=toge-ui
[ -d toge-ui ] || gui_pkg=toge-slint
cargo build --release --locked --target-dir target -p toge -p toged -p "$gui_pkg"
%endif

%install
sh packaging/install-files.sh %{buildroot} "%{?toge_bin_dir}%{!?toge_bin_dir:target/release}" %{_prefix}
if [ ! -e "%{buildroot}%{_bindir}/toge-ui" ] && [ -e "%{buildroot}%{_bindir}/toge-slint" ]; then
  mv "%{buildroot}%{_bindir}/toge-slint" "%{buildroot}%{_bindir}/toge-ui"
  ln -s toge-ui "%{buildroot}%{_bindir}/toge-slint"
fi

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/toge.desktop
%{buildroot}%{_bindir}/toge --version
%{buildroot}%{_bindir}/toge-ui --version
%{buildroot}%{_bindir}/toge-slint --version

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/toge
%{_bindir}/toged
%{_bindir}/toge-ui
# Compatibility symlink to toge-ui.
%{_bindir}/toge-slint
%{_datadir}/applications/toge.desktop
%{_datadir}/icons/hicolor/scalable/apps/toge.svg
%{_datadir}/bash-completion/completions/toge
%{_datadir}/zsh/site-functions/_toge
%{_datadir}/fish/vendor_completions.d/toge.fish
%{_mandir}/man1/toge.1*
# Desktop search and the Dolphin menu. The folders belong to desktops that may not be
# installed.
%{_datadir}/dbus-1/services/io.github.fishdaa.Toge.SearchProvider.service
%dir %{_datadir}/gnome-shell
%dir %{_datadir}/gnome-shell/search-providers
%{_datadir}/gnome-shell/search-providers/io.github.fishdaa.Toge.search-provider.ini
%dir %{_datadir}/krunner
%dir %{_datadir}/krunner/dbusplugins
%{_datadir}/krunner/dbusplugins/toge-krunner.desktop
%dir %{_datadir}/kio
%dir %{_datadir}/kio/servicemenus
%{_datadir}/kio/servicemenus/toge-search.desktop
