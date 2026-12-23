#!/usr/bin/env bash
# Builds the reversible Ruelle OS Kobo installer package:
#   out/ruelle-os/KoboRoot.tgz
#
# Installs on a supported Kobo by copying KoboRoot.tgz into
# /mnt/onboard/.kobo/KoboRoot.tgz and safely ejecting USB.
# Usage:
#   build-os-pkg.sh [out-dir]
#   build-os-pkg.sh --check <KoboRoot.tgz>
set -euo pipefail
umask 022

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"

# Checks that the archive has only the release files, with mode 0755 for
# directories and programs, mode 0644 for data files, and owner 0/0.
verify_package() {
  local tarball="$1"
  local actual expected
  if [[ ! -f "$tarball" ]]; then
    echo "error: package not found: $tarball" >&2
    return 1
  fi
  actual="$(LC_ALL=C tar --numeric-owner --full-time -tvzf "$tarball" | awk '
    {
      mode = $1
      own = $2
      name = $NF
      type = substr(mode, 1, 1)
      if (type == "-") type = "f"
      print type, substr(mode, 2), own, name
    }' | LC_ALL=C sort)"
  expected="$(LC_ALL=C sort <<'EOF'
d rwxr-xr-x 0/0 etc/
d rwxr-xr-x 0/0 etc/udev/
d rwxr-xr-x 0/0 etc/udev/rules.d/
d rwxr-xr-x 0/0 mnt/
d rwxr-xr-x 0/0 mnt/onboard/
d rwxr-xr-x 0/0 mnt/onboard/.adds/
d rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/
d rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/bin/
d rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/logs/
d rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/
d rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/share/
f rw-r--r-- 0/0 etc/udev/rules.d/99-ruelle-os.rules
f rw-r--r-- 0/0 mnt/onboard/.adds/ruelle/enabled
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/bin/ruelle-hil-tool
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/bin/ruelle-shell
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/bin/ruelled
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/boot-count.sh
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/install-hook.sh
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/uninstall.sh
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/usb-gadget.sh
f rwxr-xr-x 0/0 mnt/onboard/.adds/ruelle/scripts/wifi-ctl.sh
f rw-r--r-- 0/0 mnt/onboard/.adds/ruelle/share/en.dict.LICENSE.txt
f rw-r--r-- 0/0 mnt/onboard/.adds/ruelle/share/en.dict.sqlite
EOF
)"
  if [[ "$actual" != "$expected" ]]; then
    echo "error: package contents, modes or owners do not match the release layout" >&2
    diff <(printf '%s\n' "$expected") <(printf '%s\n' "$actual") >&2 || true
    return 1
  fi
}

if [[ "${1:-}" == "--check" ]]; then
  if [[ "$#" -ne 2 ]]; then
    echo "usage: $0 [out-dir] | --check <KoboRoot.tgz>" >&2
    exit 2
  fi
  verify_package "$2"
  echo "Package listing OK: $2"
  exit 0
fi

OUT_DIR="${1:-$ROOT_DIR/out/ruelle-os}"
STAGE_DIR="$(mktemp -d)"
trap 'rm -rf "$STAGE_DIR"' EXIT

ARM_RELEASE="$ROOT_DIR/target/armv7-unknown-linux-musleabihf/release"
for bin in ruelle-shell ruelled ruelle-hil-tool; do
  if [[ ! -f "$ARM_RELEASE/$bin" ]]; then
    echo "error: missing $ARM_RELEASE/$bin (run 'make arm-build' first)" >&2
    exit 1
  fi
done
DICTIONARY="$ROOT_DIR/out/dictionary/en.dict.sqlite"
if [[ ! -f "$DICTIONARY" ]]; then
  echo "error: missing $DICTIONARY (run 'make dictionary' first)" >&2
  exit 1
fi

mkdir -p "$OUT_DIR"
mkdir -p   "$STAGE_DIR/etc/udev/rules.d"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts"   "$STAGE_DIR/mnt/onboard/.adds/ruelle/logs" \
  "$STAGE_DIR/mnt/onboard/.adds/ruelle/share"
chmod 0755 "$STAGE_DIR" \
  "$STAGE_DIR/etc" "$STAGE_DIR/etc/udev" "$STAGE_DIR/etc/udev/rules.d" \
  "$STAGE_DIR/mnt" "$STAGE_DIR/mnt/onboard" "$STAGE_DIR/mnt/onboard/.adds" \
  "$STAGE_DIR/mnt/onboard/.adds/ruelle" \
  "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin" \
  "$STAGE_DIR/mnt/onboard/.adds/ruelle/logs" \
  "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts" \
  "$STAGE_DIR/mnt/onboard/.adds/ruelle/share"

# 1. ARMv7 universal binaries
for bin in ruelle-shell ruelled ruelle-hil-tool; do
  cp "$ARM_RELEASE/$bin" "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin/$bin"
  chmod 0755 "$STAGE_DIR/mnt/onboard/.adds/ruelle/bin/$bin"
done

# 2. Boot takeover, Wi-Fi gating, USB handoff, and uninstall scripts
cp "$ROOT_DIR/kobo/os-pkg/99-ruelle-os.rules" "$STAGE_DIR/etc/udev/rules.d/99-ruelle-os.rules"
chmod 0644 "$STAGE_DIR/etc/udev/rules.d/99-ruelle-os.rules"
for s in install-hook.sh ruelle-boot.sh boot-count.sh wifi-ctl.sh usb-gadget.sh uninstall.sh; do
  cp "$ROOT_DIR/kobo/os-pkg/scripts/$s" "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts/$s"
  chmod 0755 "$STAGE_DIR/mnt/onboard/.adds/ruelle/scripts/$s"
done

# 3. Enable takeover marker (delete this single file to revert immediately to Nickel)
printf '1
' > "$STAGE_DIR/mnt/onboard/.adds/ruelle/enabled"
chmod 0644 "$STAGE_DIR/mnt/onboard/.adds/ruelle/enabled"

# 4. Fonts (Newsreader + Hanken Grotesk + JetBrains Mono, OFL) are compiled into ruelle-shell.

# 5. English dictionary for Define. A reader's own dictionary in
# /mnt/onboard/dictionaries is separate and comes first.
cp "$DICTIONARY" "$STAGE_DIR/mnt/onboard/.adds/ruelle/share/en.dict.sqlite"
cp "$ROOT_DIR/kobo/dictionary/en.dict.LICENSE.txt" "$STAGE_DIR/mnt/onboard/.adds/ruelle/share/"
chmod 0644 "$STAGE_DIR"/mnt/onboard/.adds/ruelle/share/*

TARBALL="$OUT_DIR/KoboRoot.tgz"
tar --owner=0 --group=0 --numeric-owner -czf "$TARBALL" -C "$STAGE_DIR" etc mnt
if ! verify_package "$TARBALL"; then
  rm -f "$TARBALL"
  exit 1
fi

echo "Built reversible Ruelle OS package: $TARBALL"
tar -tzf "$TARBALL" | sort
