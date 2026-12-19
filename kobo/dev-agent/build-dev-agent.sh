#!/usr/bin/env bash
# Builds the reversible dev agent package: out/dev-agent/KoboRoot.tgz.
# It adds .ruelle-dev/ on the USB drive, one udev rule and one small boot
# script. It replaces no stock file.
#
# Login key: RUELLE_DEV_PUBKEY (text), else ~/.ssh/kobo_ed25519.pub.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT_DIR="${1:-$REPO_ROOT/out/dev-agent}"
SRC="$REPO_ROOT/kobo/dev-agent"
HIL_BIN="$REPO_ROOT/target/armv7-unknown-linux-musleabihf/release/ruelle-hil-tool"
DROPBEAR_BIN="$REPO_ROOT/target/dropbear/dropbearmulti"

for f in "$HIL_BIN" "$DROPBEAR_BIN"; do
    [[ -f "$f" ]] || { echo "error: $f is missing (run: make dev-agent-pkg)" >&2; exit 1; }
done

PUBKEY="${RUELLE_DEV_PUBKEY:-}"
if [[ -z "$PUBKEY" && -f "${HOME:-}/.ssh/kobo_ed25519.pub" ]]; then
    PUBKEY="$(cat "$HOME/.ssh/kobo_ed25519.pub")"
fi
if [[ -z "$PUBKEY" ]]; then
    echo "error: no login key. Run: ssh-keygen -t ed25519 -f ~/.ssh/kobo_ed25519" >&2
    exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
DEV="$STAGE/mnt/onboard/.ruelle-dev"

install -Dm755 "$HIL_BIN" "$DEV/bin/ruelle-hil-tool"
install -Dm755 "$DROPBEAR_BIN" "$DEV/bin/dropbearmulti"
install -Dm755 "$SRC/usbnet.sh" "$DEV/bin/usbnet.sh"
install -Dm755 "$SRC/safe-reboot.sh" "$DEV/bin/safe-reboot.sh"
install -Dm755 "$SRC/start-dev-agent.sh" "$DEV/start-dev-agent.sh"
printf '%s\n' "$PUBKEY" > "$DEV/authorized_keys"
touch "$DEV/enabled" "$DEV/usbnet"
install -Dm755 "$SRC/boot.sh" "$STAGE/usr/local/ruelle-dev/boot.sh"
install -Dm644 "$SRC/98-ruelle-dev.rules" "$STAGE/etc/udev/rules.d/98-ruelle-dev.rules"

# List files only: directory entries would reset the modes of stock folders.
mkdir -p "$OUT_DIR"
PKG="$OUT_DIR/KoboRoot.tgz"
(cd "$STAGE" && find . -type f | sed 's|^\./||' | LC_ALL=C sort) |
    tar --owner=0 --group=0 -C "$STAGE" -czf "$PKG" -T -

echo "Built $PKG"
tar -tvzf "$PKG"
