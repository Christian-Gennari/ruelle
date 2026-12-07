#!/bin/sh
# Clean USB Mass Storage handoff for Kobo (Mark 6–11).
# Usage: usb-gadget.sh session
#   1. Syncs & unmounts /mnt/onboard cleanly
#   2. Exposes /dev/mmcblk0p3 via stock Kobo USB mass storage gadget
#   3. Waits for host eject / USB cable disconnect
#   4. Unbinds gadget and remounts /mnt/onboard cleanly

set -eu

ACTION="${1:-session}"
MOUNT_POINT="${RUELLE_ONBOARD_MOUNT:-/mnt/onboard}"
BLOCK_DEV="${RUELLE_ONBOARD_DEV:-/dev/mmcblk0p3}"
USB_ONLINE_SYSFS="${RUELLE_USB_ONLINE:-/sys/class/power_supply/usb/online}"

unmount_and_bind() {
  sync
  if mountpoint -q "$MOUNT_POINT" 2>/dev/null; then
    umount "$MOUNT_POINT" || umount -l "$MOUNT_POINT"
  fi

  # Legacy i.MX6 / Sunxi Kobo USB mass storage module
  for ko in     "/drivers/${PLATFORM:-}/usb/gadget/g_file_storage.ko"     "/drivers/${PLATFORM:-}/usb/gadget/g_mass_storage.ko"; do
    if [ -f "$ko" ]; then
      insmod "$ko" file="$BLOCK_DEV" stall=0 removable=1 idVendor=0x2237 idProduct=0x4234 || true
      return 0
    fi
  done

  # ConfigFS UDC gadget (MediaTek Mark 9–11)
  if [ -d /sys/kernel/config/usb_gadget ]; then
    for lun in /sys/kernel/config/usb_gadget/*/functions/mass_storage.*/lun.0/file; do
      if [ -w "$lun" ]; then
        echo "$BLOCK_DEV" > "$lun"
        return 0
      fi
    done
  fi
}

wait_for_disconnect() {
  while [ -f "$USB_ONLINE_SYSFS" ] && [ "$(cat "$USB_ONLINE_SYSFS" 2>/dev/null || echo 0)" = "1" ]; do
    sleep 1
  done
}

unbind_and_remount() {
  for mod in g_file_storage g_mass_storage; do
    if lsmod 2>/dev/null | grep -q "^${mod} "; then
      rmmod "$mod" 2>/dev/null || true
    fi
  done

  if [ -d /sys/kernel/config/usb_gadget ]; then
    for lun in /sys/kernel/config/usb_gadget/*/functions/mass_storage.*/lun.0/file; do
      [ -w "$lun" ] && echo "" > "$lun" 2>/dev/null || true
    done
  fi

  mkdir -p "$MOUNT_POINT"
  if ! mountpoint -q "$MOUNT_POINT" 2>/dev/null; then
    mount -t vfat -o noatime,nodiratime,shortname=mixed,utf8 "$BLOCK_DEV" "$MOUNT_POINT" ||       mount "$BLOCK_DEV" "$MOUNT_POINT"
  fi
  sync
}

case "$ACTION" in
  session)
    unmount_and_bind
    wait_for_disconnect
    unbind_and_remount
    ;;
  unmount) unmount_and_bind ;;
  remount) unbind_and_remount ;;
  *)
    echo "Usage: $0 {session|unmount|remount}" >&2
    exit 2
    ;;
esac
