Name:           portico
Version:        0.1.0~alpha.1
Release:        1%{?dist}
Summary:        Native remote session client (preview)
License:        MIT AND OFL-1.1
ExclusiveArch:  x86_64
Source0:        portico-src.tar.gz
# Generated with cargo vendor --locked --versioned-dirs vendor on the build host.
Source1:        portico-vendor.tar.gz
# Locked target dependency inventory and original notices from tools/ci-notices.py.
Source2:        portico-notices.tar.gz
BuildRequires:  cargo >= 1.94
BuildRequires:  rust >= 1.94
BuildRequires:  gcc, gcc-c++, pkgconfig, cmake, make, clang
BuildRequires:  pkgconfig(xkbcommon), pkgconfig(wayland-client), pkgconfig(x11), pkgconfig(zlib)
BuildRequires:  desktop-file-utils
Requires:       libxkbcommon.so.0()(64bit), libX11.so.6()(64bit), libXcursor.so.1()(64bit)
Requires:       libXi.so.6()(64bit), libXrandr.so.2()(64bit), libGL.so.1()(64bit)
Requires:       libwayland-client.so.0()(64bit), libEGL.so.1()(64bit), libxkbcommon-x11.so.0()(64bit)

%description
Native SSH/SFTP, terminal and RDP preview. Linux secure credential storage
is not qualified: this preview does not fall back to plaintext credentials.

%prep
%setup -q -n portico-src -a 1 -a 2
test -d vendor && test -s notices/THIRD-PARTY.txt
mkdir -p .cargo
printf '%s\n' '[source.crates-io]' 'replace-with = "vendored-sources"' '[source.vendored-sources]' 'directory = "vendor"' > .cargo/config.toml

%build
export CARGO_HOME="$PWD/.rpm-cargo-home"
export CARGO_NET_OFFLINE=true
cargo build --frozen --release --bin portico -p portico-app

%install
install -Dm755 target/release/portico %{buildroot}%{_bindir}/portico
install -Dm644 packaging/linux/portico.desktop %{buildroot}%{_datadir}/applications/portico.desktop

%check
desktop-file-validate packaging/linux/portico.desktop
target/release/portico --version

%files
%license LICENSE crates/portico-desktop/assets/fonts/LICENSE-OFL-1.1.txt notices/
%{_bindir}/portico
%{_datadir}/applications/portico.desktop
