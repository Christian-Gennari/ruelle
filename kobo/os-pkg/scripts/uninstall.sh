#!/bin/sh
# Complete, non-destructive uninstall of Ruelle OS kiosk takeover.
# Restores stock /etc/init.d/rcS and leaves /mnt/onboard/Books & Ruelle-Highlights.md untouched.

set -eu

RUELLE_DIR="${RUELLE_DIR:-/mnt/onboard/.adds/ruelle}"
RCS="${RUELLE_RCS_PATH:-/etc/init.d/rcS}"
BACKUP="${RCS}.ruelle.bak"
UDEV_RULE="${RUELLE_UDEV_RULE_PATH:-/etc/udev/rules.d/99-ruelle-os.rules}"
ROOTFS_DIR="${RUELLE_ROOTFS_DIR:-/usr/local/ruelle}"

rm -f "$RUELLE_DIR/enabled" "$RUELLE_DIR/revert" "$RUELLE_DIR/crash-log" "$RUELLE_DIR/crash-revert"

if [ -f "$BACKUP" ]; then
  mv "$BACKUP" "$RCS"
  chmod 0755 "$RCS"
fi

# Remove the udev rule and installer so nothing re-adds the hook on the next boot.
rm -f "$UDEV_RULE"
rm -rf "$ROOTFS_DIR"
sync
echo "Ruelle OS takeover removed. Stock Kobo Nickel will start on next reboot."
