#!/usr/bin/env bash
# Host-side CI only: verify the exact RPM in a new container, never the build root.
set -euo pipefail
image=${1:?pinned Fedora image required}
packages=$(realpath "${2:?RPM directory required}")
repo=$(cd "$(dirname "$0")/../.." && pwd)
container=$(docker run --detach --init --network bridge -v "$repo:/src:ro" -v "$packages:/out:ro" "$image" sleep infinity)
trap 'docker rm --force "$container" >/dev/null' EXIT
# First check normal package installation and CLI without the test-only GUI tooling.
docker exec "$container" bash -euo pipefail -c '
  cd /out; sha256sum -c SHA256SUMS
  dnf -y install python3 desktop-file-utils ./*.rpm
  rpm -V portico
  desktop-file-validate /usr/share/applications/portico.desktop
  python3 /src/tools/ci-smoke.py /usr/bin/portico
  dnf -y install xorg-x11-server-Xvfb xdotool python3-xlib python3-pillow mesa-libGL mesa-libEGL mesa-dri-drivers
  install -d -m 1777 /tmp/.X11-unix
'
docker network disconnect bridge "$container"
docker exec --user 65534:65534 "$container" env -i PATH=/usr/bin:/bin LANG=C.UTF-8 bash -euo pipefail -c '
  umask 077
  home=$(mktemp -d)
  export HOME=$home XDG_RUNTIME_DIR=$home/run XDG_DATA_HOME=$home/data XDG_CONFIG_HOME=$home/config XDG_CACHE_HOME=$home/cache
  mkdir -m 700 "$XDG_RUNTIME_DIR"
  touch "$home/Xauthority"
  export LIBGL_ALWAYS_SOFTWARE=true
  xvfb-run -a -f "$home/Xauthority" -s "-screen 0 1280x900x24 -nolisten tcp" \
    python3 -I /src/qa/linux-x11-window.py --evidence /tmp/portico-window-evidence
'
# Publish only the evidence from the owned window, not the user's temporary home.
mkdir "$packages/window-qa"
for file in report.json home.png terminal.png; do
  docker cp "$container:/tmp/portico-window-evidence/$file" "$packages/window-qa/$file"
done
