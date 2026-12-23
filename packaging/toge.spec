# Version is updated by scripts/release/set-version.sh for stable releases.
#
# The build downloads crates from crates.io, so it needs network access
# (for example `mock --enable-network` or COPR's "Enable internet access").

# The release profile carries no debug information to split out.
%global debug_package %{nil}

Name:           toge
Version:        0.2.5
Release:        1%{?dist}
Summary:        Fast local file search with a daemon, CLI, and desktop client
License:        Apache-2.0
URL:            https://github.com/fishdaa/toge
Source0:        %{url}/archive/refs/tags/v%{version}/%{name}-%{version}.tar.gz
ExclusiveArch:  x86_64 aarch64

BuildRequires:  cargo >= 1.92
BuildRequires:  rust >= 1.92
BuildRequires:  gcc
BuildRequires:  desktop-file-utils
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(xkbcommon)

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
%autosetup

%build
cargo build --release --locked --target-dir target -p toge -p toged -p toge-slint

%install
sh packaging/install-files.sh %{buildroot} target/release %{_prefix}

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/toge.desktop
%{buildroot}%{_bindir}/toge --version

%files
%license LICENSE
%doc README.md CHANGELOG.md
%{_bindir}/toge
%{_bindir}/toged
%{_bindir}/toge-slint
%{_datadir}/applications/toge.desktop
%{_datadir}/icons/hicolor/scalable/apps/toge.svg
%{_datadir}/bash-completion/completions/toge
%{_datadir}/zsh/site-functions/_toge
%{_datadir}/fish/vendor_completions.d/toge.fish
%{_mandir}/man1/toge.1*
