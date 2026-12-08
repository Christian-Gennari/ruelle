#!/usr/bin/env bash
# Builds the universal, reversible Ruelle OS Kobo installer package:
#   out/ruelle-os/KoboRoot.tgz
#
# Installs onto any Kobo (Mark 6–11) by copying KoboRoot.tgz into
# /mnt/onboard/.kobo/KoboRoot.tgz and safely ejecting USB.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
OUT_DIR="${1:-$ROOT_DIR/out/ruelle-os}"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

ARM_RELEASE="$ROOT_DIR/target/arm-unknown-linux-gnueabihf/release"
for bin in ruelle-shell ruelled ruelle-hil-tool; do
  if [[ ! -f "$ARM_RELEASE/$bin" ]]; then
    echo "error: missing $ARM_RELEASE/$bin (run 'make arm-build' first)" >&2
    exit 1
  fi
done

mkdir -p "$OUT_DIR"
mkdir -p   "$STAGE_DIR/etc/udev/rules.d"   "$STAGE_DIR/usr/local/ruelle"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/fonts"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/logs"

# 1. ARMv7 universal binaries
for bin in ruelle-shell ruelled ruelle-hil-tool; do
  cp "$ARM_RELEASE/$bin" "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin/$bin"
  chmod 0755 "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin/$bin"
done

# 2. Boot takeover, Wi-Fi gating, USB handoff, and uninstall scripts
cp "$ROOT_DIR/kobo/os-pkg/99-ruelle-os.rules" "$STAGE_DIR/etc/udev/rules.d/99-ruelle-os.rules"
# The rcS hook installer must live on the root filesystem: udev runs it before
# /mnt/onboard is mounted (see 99-ruelle-os.rules).
cp "$ROOT_DIR/kobo/os-pkg/scripts/install-hook.sh" "$STAGE_DIR/usr/local/ruelle/install-hook.sh"
chmod 0755 "$STAGE_DIR/usr/local/ruelle/install-hook.sh"
for s in ruelle-boot.sh wifi-ctl.sh usb-gadget.sh uninstall.sh; do
  cp "$ROOT_DIR/kobo/os-pkg/scripts/$s" "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts/$s"
  chmod 0755 "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts/$s"
done

# 3. Enable takeover marker (delete this single file to revert immediately to Nickel)
printf '1
' > "$STAGE_DIR/mnt/onboard/.adds/ruelle/enabled"

# 4. Bundle crisp open-source reading & UI fonts so Ruelle works cleanly on every Kobo
copy_font_if_found() {
  local dest_name="$1"
  shift
  for src in "$@"; do
    if [[ -f "$src" ]]; then
      cp "$src" "$STAGE_DIR/mnt/onboard/.adds/ruelle/fonts/$dest_name"
      return 0
    fi
  done
  return 0
}

copy_font_if_found "EBGaramond12-Regular.otf"   /usr/share/fonts/opentype/ebgaramond/EBGaramond12-Regular.otf   /usr/share/fonts/truetype/ebgaramond/EBGaramond12-Regular.ttf
copy_font_if_found "DejaVuSans.ttf"   /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
copy_font_if_found "DejaVuSans-Bold.ttf"   /usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf

TARBALL="$OUT_DIR/KoboRoot.tgz"
# The Kobo unpacks this archive over / as root, and the entries for ./, ./etc,
# ./usr, ... overwrite the ownership and mode of those real directories. mktemp
# creates the stage dir as 0700, so normalise every directory to 0755 and store
# everything as root:root instead of the build user's uid.
find "$STAGE_DIR" -type d -exec chmod 0755 {} +
tar --owner=0 --group=0 --numeric-owner -czf "$TARBALL" -C "$STAGE_DIR" .

echo "Built universal reversible Ruelle OS package: $TARBALL"
tar -tzf "$TARBALL" | sort
