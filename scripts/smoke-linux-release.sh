#!/usr/bin/env bash
set -euo pipefail

deb=artifacts/Catabase-linux-amd64.deb
image="$PWD/artifacts/Catabase-linux-x86_64.AppImage"
test "$(dpkg-deb -f "$deb" Architecture)" = amd64
sudo apt-get install -y "./$deb"

scratch=$(mktemp -d)
chmod +x "$image"
(cd "$scratch" && "$image" --appimage-extract >/dev/null)

# Open each packaged app on a fresh display. Only a visible application
# window counts as a successful launch.
for app in /usr/bin/catabase "$scratch/squashfs-root/AppRun"; do
  GDK_BACKEND=x11 xvfb-run -a dbus-run-session -- bash -eu -c '
    "$1" &
    app_pid=$!
    trap '\''kill "$app_pid" 2>/dev/null || true'\'' EXIT
    timeout 60 xdotool search --sync --onlyvisible --name "^catabase$"
    kill -0 "$app_pid"
  ' bash "$app"
done
