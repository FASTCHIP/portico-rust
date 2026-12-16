Name:           ptsr
Version:        0.1.0~alpha.1
Release:        1%{?dist}
Summary:        PTSR — Personal Terminal for Sessions and Resources
License:        MIT AND OFL-1.1
ExclusiveArch:  x86_64
Source0:        ptsr-src.tar.gz
# Generated with cargo vendor --locked --versioned-dirs vendor on the build host.
Source1:        ptsr-vendor.tar.gz
# A distribution-reviewed Linux bundled license inventory and full license texts.
Source2:        ptsr-notices.tar.gz
BuildRequires:  cargo >= 1.94
BuildRequires:  rust >= 1.94
BuildRequires:  gcc, gcc-c++, pkgconfig, cmake, make, clang
BuildRequires:  pkgconfig(xkbcommon), pkgconfig(wayland-client), pkgconfig(x11)
BuildRequires:  desktop-file-utils
Requires:       libxkbcommon, libX11, libXcursor, libXi, libXrandr, libGL

%description
Native SSH/SFTP, terminal and RDP preview. Linux secure credential storage
is not qualified: this preview does not fall back to plaintext credentials.

%prep
%setup -q -n ptsr-src -a 1 -a 2
test -d vendor && test -s notices/THIRD-PARTY.txt
mkdir -p .cargo
printf '%s\n' '[source.crates-io]' 'replace-with = "vendored-sources"' '[source.vendored-sources]' 'directory = "vendor"' > .cargo/config.toml

%build
export CARGO_HOME="$PWD/.rpm-cargo-home"
export CARGO_NET_OFFLINE=true
cargo build --frozen --release --bin ptsr -p ptsr-app

%install
install -Dm755 target/release/ptsr %{buildroot}%{_bindir}/ptsr
install -Dm644 packaging/linux/ptsr.desktop %{buildroot}%{_datadir}/applications/ptsr.desktop

install -Dm644 crates/ptsr-desktop/assets/ptsr.png %{buildroot}%{_datadir}/icons/hicolor/256x256/apps/ptsr.png

%check
desktop-file-validate packaging/linux/ptsr.desktop
target/release/ptsr --version

%files
%license LICENSE crates/ptsr-desktop/assets/fonts/LICENSE-OFL-1.1.txt notices/
%{_bindir}/ptsr
%{_datadir}/applications/ptsr.desktop
%{_datadir}/icons/hicolor/256x256/apps/ptsr.png
