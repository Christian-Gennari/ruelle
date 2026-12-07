#!/bin/sh
# Idempotent, reversible installer for Ruelle OS kiosk takeover.
# Inserts a single guarded line before Kobo's stock Nickel launch in /etc/init.d/rcS.
# Never modifies bootloader, kernel, or partitions.

set -eu

RCS="${RUELLE_RCS_PATH:-/etc/init.d/rcS}"
BACKUP="${RCS}.ruelle.bak"
HOOK='[ -x /mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh ] && /mnt/onboard/.adds/ruelle/scripts/ruelle-boot.sh'

[ -f "$RCS" ] || exit 0

if grep -Fq "ruelle-boot.sh" "$RCS"; then
  exit 0
fi

# Preserve stock rcS exactly once for clean uninstall
if [ ! -f "$BACKUP" ]; then
  cp -p "$RCS" "$BACKUP"
fi

TMP_RCS="${RCS}.ruelle.tmp"
if grep -q "/usr/local/Kobo/nickel" "$RCS"; then
  awk -v hook="$HOOK" '
    !inserted && /\/usr\/local\/Kobo\/nickel/ {
      print "# Ruelle OS kiosk takeover hook (reversible via /mnt/onboard/.adds/ruelle/enabled)"
      print hook
      inserted = 1
    }
    { print }
  ' "$RCS" > "$TMP_RCS"
else
  cat "$RCS" > "$TMP_RCS"
  printf '
# Ruelle OS kiosk takeover hook (reversible via /mnt/onboard/.adds/ruelle/enabled)
%s
' "$HOOK" >> "$TMP_RCS"
fi

chmod 0755 "$TMP_RCS"
mv "$TMP_RCS" "$RCS"
sync
