#!/usr/bin/env bash
# Builds a reversible KoboRoot.tgz dev-agent bundle in out/dev-agent/KoboRoot.tgz.
# Strictly non-destructive: installs ONLY under /mnt/onboard/.ruelle-dev/ and
# /etc/udev/rules.d/98-ruelle-dev.rules (never overwrites Nickel or bootloader).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT_DIR="${1:-$REPO_ROOT/out/dev-agent}"
HIL_BIN="$REPO_ROOT/target/armv7-unknown-linux-musleabihf/release/ruelle-hil-tool"

if [[ ! -f "$HIL_BIN" ]]; then
    echo "error: ARMv7 ruelle-hil-tool binary not built yet (run: make arm-build)" >&2
    exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

mkdir -p "$STAGE/mnt/onboard/.ruelle-dev/bin" \
         "$STAGE/etc/udev/rules.d"

cp "$HIL_BIN" "$STAGE/mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool"
chmod 755 "$STAGE/mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool"

cp "$REPO_ROOT/kobo/dev-agent/start-dev-agent.sh" "$STAGE/mnt/onboard/.ruelle-dev/start-dev-agent.sh"
chmod 755 "$STAGE/mnt/onboard/.ruelle-dev/start-dev-agent.sh"

cp "$REPO_ROOT/kobo/dev-agent/98-ruelle-dev.rules" "$STAGE/etc/udev/rules.d/98-ruelle-dev.rules"
chmod 644 "$STAGE/etc/udev/rules.d/98-ruelle-dev.rules"

touch "$STAGE/mnt/onboard/.ruelle-dev/enabled"

cat <<'UNINSTALL' > "$STAGE/mnt/onboard/.ruelle-dev/uninstall.sh"
#!/bin/sh
rm -f /mnt/onboard/.ruelle-dev/enabled /etc/udev/rules.d/98-ruelle-dev.rules
killall dropbear 2>/dev/null || true
echo "Ruelle Dev Agent removed cleanly."
UNINSTALL
chmod 755 "$STAGE/mnt/onboard/.ruelle-dev/uninstall.sh"

if [[ -n "${RUELLE_DEV_PUBKEY:-}" ]]; then
    printf '%s\n' "$RUELLE_DEV_PUBKEY" > "$STAGE/mnt/onboard/.ruelle-dev/authorized_keys"
    chmod 600 "$STAGE/mnt/onboard/.ruelle-dev/authorized_keys"
elif [[ -f "${HOME:-}/.ssh/id_ed25519.pub" ]]; then
    cp "${HOME}/.ssh/id_ed25519.pub" "$STAGE/mnt/onboard/.ruelle-dev/authorized_keys"
    chmod 600 "$STAGE/mnt/onboard/.ruelle-dev/authorized_keys"
else
    printf '# Add your SSH ed25519 public key here before booting\n' > "$STAGE/mnt/onboard/.ruelle-dev/authorized_keys"
    chmod 600 "$STAGE/mnt/onboard/.ruelle-dev/authorized_keys"
fi

chmod 0755 "$STAGE"
mkdir -p "$OUT_DIR"
PKG="$OUT_DIR/KoboRoot.tgz"
tar --owner=0 --group=0 -C "$STAGE" -czf "$PKG" etc mnt

echo "Built reversible Kobo Dev Agent package: $PKG"
tar -tzf "$PKG" | sort
