#!/bin/sh
# Complete, non-destructive uninstall of Ruelle OS kiosk takeover.
# Restores stock /etc/init.d/rcS and removes the udev rule. It keeps
# /mnt/onboard/Books, Ruelle-Highlights.md, and the reader's data in
# /mnt/onboard/.adds/ruelle (including ruelle.db with notes and places).

set -eu

RUELLE_DIR="${RUELLE_DIR:-/mnt/onboard/.adds/ruelle}"
RCS="${RUELLE_RCS_PATH:-/etc/init.d/rcS}"
BACKUP="${RCS}.ruelle.bak"
UDEV_RULE="${RUELLE_UDEV_RULE:-/etc/udev/rules.d/99-ruelle-os.rules}"

rm -f "$RUELLE_DIR/enabled" "$RUELLE_DIR/revert" "$RUELLE_DIR/crash-log" "$RUELLE_DIR/crash-revert"

if [ -f "$BACKUP" ]; then
  if [ -s "$BACKUP" ] && sh -n "$BACKUP" 2>/dev/null; then
    mv -f "$BACKUP" "$RCS"
    chmod 0755 "$RCS"
  else
    echo "uninstall: saved rcS backup is damaged; leaving rcS as is" >&2
  fi
fi

rm -f "$UDEV_RULE"
rm -f "${RCS}.ruelle.tmp" "${RCS}".ruelle.tmp.*
sync
echo "Ruelle OS takeover removed. Stock Kobo Nickel will start on next reboot."
