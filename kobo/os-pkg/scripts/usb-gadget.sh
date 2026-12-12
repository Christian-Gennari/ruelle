#!/bin/sh
# Clean USB Mass Storage handoff for Kobo (Mark 6–11).
# Usage: usb-gadget.sh session
#   1. Syncs & unmounts /mnt/onboard cleanly
#   2. Exposes onboard storage via stock Kobo USB mass storage gadget
#      (legacy g_file_storage / g_mass_storage on Mark 6–8, or ConfigFS mtu3 on Mark 9–11)
#   3. Waits for host eject (lun cleared) OR USB cable disconnect
#   4. Unbinds gadget and remounts /mnt/onboard cleanly

set -eu

ACTION="${1:-session}"
MOUNT_POINT="${RUELLE_ONBOARD_MOUNT:-/mnt/onboard}"
PROC_MOUNTS="${RUELLE_PROC_MOUNTS:-/proc/mounts}"
DRIVERS_DIR="${RUELLE_DRIVERS_DIR:-/drivers}"
if [ -n "${RUELLE_ONBOARD_DEV:-}" ]; then
  BLOCK_DEV="$RUELLE_ONBOARD_DEV"
else
  BLOCK_DEV="$(awk -v mp="$MOUNT_POINT" '$2 == mp { print $1; exit }' "$PROC_MOUNTS" 2>/dev/null || true)"
  if [ -z "$BLOCK_DEV" ]; then
    if [ "${PLATFORM:-}" = "mt8113t-ntx" ] || [ -b /dev/mmcblk0p12 ]; then
      BLOCK_DEV="/dev/mmcblk0p12"
    else
      BLOCK_DEV="/dev/mmcblk0p3"
    fi
  fi
fi

detect_usb_online_sysfs() {
  if [ -n "${RUELLE_USB_ONLINE:-}" ]; then
    echo "$RUELLE_USB_ONLINE"
    return 0
  fi
  for p in \
    /sys/class/power_supply/usb/online \
    /sys/class/power_supply/bd71827_ac/online \
    /sys/class/power_supply/mc13892_charger/online \
    /sys/class/power_supply/rn5t618-usb/online \
    /sys/class/power_supply/axp20x-usb/online; do
    if [ -f "$p" ]; then
      echo "$p"
      return 0
    fi
  done
  echo "/sys/class/power_supply/usb/online"
}

USB_ONLINE_SYSFS="$(detect_usb_online_sysfs)"
GADGET_DIR="/sys/kernel/config/usb_gadget/ruelle_ums"
ACTIVE_LUN_FILE=""

find_existing_lun() {
  for lun in /sys/kernel/config/usb_gadget/*/functions/mass_storage.*/lun.0/file; do
    if [ -w "$lun" ]; then
      echo "$lun"
      return 0
    fi
  done
  return 1
}

# True while the mount point, or the storage partition anywhere, is mounted.
# Reads /proc/mounts directly: Kobo BusyBox builds do not all have
# `mountpoint`, and a missing applet must never read as "not mounted".
onboard_mounted() {
  awk -v mp="$MOUNT_POINT" -v dev="$BLOCK_DEV" \
    '$2 == mp || $1 == dev { found = 1 } END { exit !found }' "$PROC_MOUNTS"
}

unmount_and_bind() {
  sync
  # Never lazy-unmount (umount -l): the kernel would keep writing the FAT
  # while the computer writes the same partition, which damages it, and a
  # Kobo that finds damaged storage at boot formats it. Refuse instead.
  if onboard_mounted; then
    if ! umount "$MOUNT_POINT"; then
      echo "storage is busy; not sharing it with the computer" >&2
      fuser -m "$MOUNT_POINT" >&2 2>/dev/null || true
      return 1
    fi
  fi
  # Share the partition only when the Kobo has really let go of it.
  if onboard_mounted; then
    echo "storage is still mounted; not sharing it with the computer" >&2
    return 1
  fi

  # 1. Legacy i.MX6 / Sunxi Kobo USB mass storage module
  for ko in \
    "$DRIVERS_DIR/${PLATFORM:-}/usb/gadget/g_file_storage.ko" \
    "$DRIVERS_DIR/${PLATFORM:-}/usb/gadget/g_mass_storage.ko"; do
    if [ -f "$ko" ]; then
      insmod "$ko" file="$BLOCK_DEV" stall=0 removable=1 idVendor=0x2237 idProduct=0x4234 || true
      return 0
    fi
  done

  # 2. ConfigFS UDC gadget (MediaTek Mark 9–11, e.g. mtu3)
  if [ -d /sys/kernel/config/usb_gadget ]; then
    existing="$(find_existing_lun || true)"
    if [ -n "$existing" ]; then
      echo "$BLOCK_DEV" > "$existing"
      ACTIVE_LUN_FILE="$existing"
      return 0
    fi

    udc="$(ls /sys/class/udc 2>/dev/null | head -n 1 || true)"
    if [ -z "$udc" ]; then
      echo "no USB UDC controller available" >&2
      return 1
    fi

    # Detach any other ConfigFS gadget currently holding the UDC
    for other_udc in /sys/kernel/config/usb_gadget/*/UDC; do
      [ -w "$other_udc" ] && echo "" > "$other_udc" 2>/dev/null || true
    done

    mkdir -p "$GADGET_DIR"
    echo 0x2237 > "$GADGET_DIR/idVendor"
    echo 0x4237 > "$GADGET_DIR/idProduct"
    echo 0x0409 > "$GADGET_DIR/bcdDevice"
    echo 0x0200 > "$GADGET_DIR/bcdUSB"

    mkdir -p "$GADGET_DIR/strings/0x409"
    echo "RuelleOS" > "$GADGET_DIR/strings/0x409/serialnumber"
    echo "Kobo" > "$GADGET_DIR/strings/0x409/manufacturer"
    echo "Ruelle eReader" > "$GADGET_DIR/strings/0x409/product"

    mkdir -p "$GADGET_DIR/configs/c.1/strings/0x409"
    echo "Mass Storage" > "$GADGET_DIR/configs/c.1/strings/0x409/configuration"
    echo 500 > "$GADGET_DIR/configs/c.1/MaxPower"

    mkdir -p "$GADGET_DIR/functions/mass_storage.0"
    echo 1 > "$GADGET_DIR/functions/mass_storage.0/lun.0/removable"
    echo 0 > "$GADGET_DIR/functions/mass_storage.0/lun.0/ro"
    echo "$BLOCK_DEV" > "$GADGET_DIR/functions/mass_storage.0/lun.0/file"
    ln -sf "$GADGET_DIR/functions/mass_storage.0" "$GADGET_DIR/configs/c.1/"
    echo "$udc" > "$GADGET_DIR/UDC"

    ACTIVE_LUN_FILE="$GADGET_DIR/functions/mass_storage.0/lun.0/file"
    return 0
  fi
}

# ConfigFS gadgets report enumeration in /sys/class/udc/<udc>/state. If the
# computer never configures the Kobo (bad cable, charger-only port, gadget not
# accepted), give up instead of keeping /mnt/onboard unmounted forever.
ENUM_TIMEOUT="${RUELLE_USB_ENUM_TIMEOUT:-30}"
wait_for_enumeration() {
  udc="$(ls /sys/class/udc 2>/dev/null | head -n 1 || true)"
  state_file="/sys/class/udc/$udc/state"
  [ -n "$udc" ] && [ -f "$state_file" ] || return 0
  waited=0
  while [ "$waited" -lt "$ENUM_TIMEOUT" ]; do
    if [ "$(cat "$state_file" 2>/dev/null || true)" = "configured" ]; then
      return 0
    fi
    sleep 1
    waited=$((waited + 1))
  done
  echo "computer did not connect to the Kobo within ${ENUM_TIMEOUT}s" >&2
  return 1
}

wait_for_disconnect() {
  # Give host a moment to enumerate before checking eject status
  sleep 2
  while [ -f "$USB_ONLINE_SYSFS" ] && [ "$(cat "$USB_ONLINE_SYSFS" 2>/dev/null || echo 0)" != "0" ]; do
    if [ -n "$ACTIVE_LUN_FILE" ] && [ -f "$ACTIVE_LUN_FILE" ]; then
      cur="$(cat "$ACTIVE_LUN_FILE" 2>/dev/null || true)"
      if [ -z "$cur" ]; then
        # Host sent SCSI eject (START STOP UNIT)
        break
      fi
    fi
    sleep 1
  done
}

unbind_and_remount() {
  for mod in g_file_storage g_mass_storage; do
    if lsmod 2>/dev/null | grep -q "^${mod} "; then
      rmmod "$mod" 2>/dev/null || true
    fi
  done

  if [ -d "$GADGET_DIR" ]; then
    [ -w "$GADGET_DIR/UDC" ] && echo "" > "$GADGET_DIR/UDC" 2>/dev/null || true
    [ -w "$GADGET_DIR/functions/mass_storage.0/lun.0/file" ] && echo "" > "$GADGET_DIR/functions/mass_storage.0/lun.0/file" 2>/dev/null || true
    rm -f "$GADGET_DIR/configs/c.1/mass_storage.0" 2>/dev/null || true
    rmdir "$GADGET_DIR/configs/c.1/strings/0x409" 2>/dev/null || true
    rmdir "$GADGET_DIR/configs/c.1" 2>/dev/null || true
    rmdir "$GADGET_DIR/functions/mass_storage.0" 2>/dev/null || true
    rmdir "$GADGET_DIR/strings/0x409" 2>/dev/null || true
    rmdir "$GADGET_DIR" 2>/dev/null || true
  elif [ -d /sys/kernel/config/usb_gadget ]; then
    for lun in /sys/kernel/config/usb_gadget/*/functions/mass_storage.*/lun.0/file; do
      [ -w "$lun" ] && echo "" > "$lun" 2>/dev/null || true
    done
  fi

  mkdir -p "$MOUNT_POINT"
  if ! onboard_mounted; then
    mount -t vfat -o noatime,nodiratime,shortname=mixed,utf8 "$BLOCK_DEV" "$MOUNT_POINT" || \
      mount "$BLOCK_DEV" "$MOUNT_POINT"
  fi
  sync
}

case "$ACTION" in
  session)
    # Always remount /mnt/onboard, whatever fails in between.
    trap 'unbind_and_remount' EXIT
    unmount_and_bind || exit 1
    if wait_for_enumeration; then
      wait_for_disconnect
    else
      exit 1
    fi
    ;;
  unmount) unmount_and_bind ;;
  remount) unbind_and_remount ;;
  *)
    echo "Usage: $0 {session|unmount|remount}" >&2
    exit 2
    ;;
esac
