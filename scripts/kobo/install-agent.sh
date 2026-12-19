#!/usr/bin/env bash
# Installs or updates the dev agent (SSH access) on the Kobo: over SSH when the
# Kobo answers, else through the USB drive. Run "make dev-agent-pkg" first.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
PKG="$REPO_ROOT/out/dev-agent/KoboRoot.tgz"
[[ -f "$PKG" ]] || { echo "error: $PKG is missing. Run: make dev-agent-pkg" >&2; exit 1; }
if [[ "${1:-}" != "--usb" ]] && find_kobo; then
    kobo_ssh 'cd / && tar xzf - && sync && cd /tmp/ruelle-dev/bin &&
        for f in usbnet.sh safe-reboot.sh ruelle-hil-tool; do
            cp -f /mnt/onboard/.ruelle-dev/bin/$f $f.new && mv -f $f.new $f
        done' < "$PKG"
    echo "Updated over $KOBO. A new dropbear starts after the next restart."
else
    install_over_usb "$PKG"
fi
