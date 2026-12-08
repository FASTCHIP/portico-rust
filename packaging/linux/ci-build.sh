#!/usr/bin/env bash
# Runs only in the disposable Fedora build container. /src is read-only.
set -euo pipefail
export LANG=C.UTF-8
work=$(mktemp -d)
export HOME="$work/home" CARGO_HOME="$work/cargo"
mkdir -p "$HOME" "$CARGO_HOME" "$work/source" "$work/rpm/SOURCES" "$work/inputs"
dnf -y install git cargo rust gcc gcc-c++ make cmake clang pkgconf-pkg-config \
  libxkbcommon-devel wayland-devel libX11-devel zlib-devel desktop-file-utils \
  redhat-rpm-config rpm-build python3 tar gzip findutils diffutils
cd "$work/source"
git -c safe.directory=/src -C /src archive HEAD | tar -xf -
python3 tools/prepare-rdp-deps.py --download
python3 tools/prepare-rdp-deps.py --check
python3 -m unittest discover -s qa/tests -p test_linux_inputs.py
python3 -m unittest discover -s qa/tests -p test_notice_cache.py
python3 tools/linux-source-archive.py "$work/rpm/SOURCES/portico-src.tar.gz"
cargo vendor --locked --versioned-dirs "$work/inputs/vendor" >/dev/null
python3 tools/ci-notices.py x86_64-unknown-linux-gnu "$work/inputs/notices"
# Vendor is just a transport between connected preparation and the frozen rpmbuild.
tar -C "$work/inputs" -cf - vendor | gzip -1 > "$work/rpm/SOURCES/portico-vendor.tar.gz"
tar -C "$work/inputs" -czf "$work/rpm/SOURCES/portico-notices.tar.gz" notices
# The CI artifact contains the installable application, not debuginfo/debugsource.
# Leave the spec's distribution defaults intact for packagers building those RPMs.
rpmbuild -bb --define "_topdir $work/rpm" --define 'debug_package %{nil}' packaging/linux/portico.spec
shopt -s nullglob
packages=("$work/rpm/RPMS/x86_64"/portico-[0-9]*.x86_64.rpm)
[[ ${#packages[@]} == 1 ]]
rpm -K "${packages[0]}"
[[ $(rpm -qp --qf '%{NAME} %{ARCH}' "${packages[0]}") == 'portico x86_64' ]]
rpm -qpl "${packages[0]}" > "$work/files"
grep -Fx /usr/bin/portico "$work/files"
grep -Fx /usr/share/applications/portico.desktop "$work/files"
grep -E '/notices/INDEX\.json$' "$work/files"
install -m 0644 "${packages[0]}" /out/
cd /out
sha256sum -- *.rpm > SHA256SUMS
