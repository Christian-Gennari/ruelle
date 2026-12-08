#!/bin/sh
# Idempotent, reversible installer for Ruelle OS kiosk takeover.
# Inserts a single guarded line before Kobo's stock Nickel launch in /etc/init.d/rcS.
# Never modifies bootloader, kernel, or partitions.
#
# Installed on the root filesystem at /usr/local/ruelle/install-hook.sh and run
# by udev on every boot (see 99-ruelle-os.rules). It must not depend on
# /mnt/onboard, which is not mounted yet when udev runs it.

set -eu

RCS="${RUELLE_RCS_PATH:-/etc/init.d/rcS}"
BACKUP="${RCS}.ruelle.bak"
LOCK="${RCS}.ruelle.lock"
TMP_RCS="${RCS}.ruelle.tmp"
HOOK='[ -x /mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh ] && /mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh'

log() {
  if command -v logger >/dev/null 2>&1; then
    logger -t ruelle-install-hook "$*" 2>/dev/null || true
  fi
  echo "ruelle-install-hook: $*" >&2
}

[ -f "$RCS" ] || exit 0

if grep -Fq "ruelle-boot.sh" "$RCS"; then
  exit 0
fi

# udev may fire more than one trigger at once; only one run may patch rcS.
if ! mkdir "$LOCK" 2>/dev/null; then
  exit 0
fi
trap 'rm -f "$TMP_RCS"; rmdir "$LOCK" 2>/dev/null || true' EXIT

# Re-check under the lock.
if grep -Fq "ruelle-boot.sh" "$RCS"; then
  exit 0
fi

# Only insert where the hook runs before Nickel starts. Appending it after
# Nickel would start Ruelle alongside the stock UI, so leave rcS untouched.
if ! grep -q "/usr/local/Kobo/nickel" "$RCS"; then
  log "no /usr/local/Kobo/nickel launch line in $RCS; not installing boot hook"
  exit 0
fi

# rcS has no hook, so it is the current stock script. Refresh the backup every
# time we patch, so that after a firmware update replaces rcS, uninstall
# restores the new stock rcS and not the one from the old firmware.
cp -p "$RCS" "$BACKUP"

awk -v hook="$HOOK" '
  !inserted && /\/usr\/local\/Kobo\/nickel/ {
    print "# Ruelle OS kiosk takeover hook (reversible via /mnt/onboard/.adds/ruelle/enabled)"
    print hook
    inserted = 1
  }
  { print }
' "$RCS" > "$TMP_RCS"

chmod 0755 "$TMP_RCS"
mv "$TMP_RCS" "$RCS"
sync
log "installed boot hook in $RCS"
