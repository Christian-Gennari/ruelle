#!/bin/sh
# Clean USB Mass Storage handoff for Kobo (Mark 6-11).
# Usage: usb-gadget.sh session
#   1. Syncs & unmounts /mnt/onboard cleanly
#   2. Exposes onboard storage via stock Kobo USB mass storage gadget
#      (legacy g_file_storage / g_mass_storage on Mark 6-8, or ConfigFS mtu3 on Mark 9-11)
#   3. Waits for host eject (lun cleared) OR USB cable disconnect
#   4. Unbinds gadget and remounts /mnt/onboard cleanly

set -eu

ACTION="${1:-session}"
MOUNT_POINT="${RUELLE_ONBOARD_MOUNT:-/mnt/onboard}"
PROC_MOUNTS="${RUELLE_PROC_MOUNTS:-/proc/mounts}"
DRIVERS_DIR="${RUELLE_DRIVERS_DIR:-/drivers}"
GADGET_ROOT="${RUELLE_USB_GADGET_ROOT:-/sys/kernel/config/usb_gadget}"
UDC_ROOT="${RUELLE_UDC_ROOT:-/sys/class/udc}"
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
GADGET_DIR="$GADGET_ROOT/ruelle_ums"
ACTIVE_LUN_FILE=""
ACTIVE_GADGET=""
BOUND_UDC=""
PARENT_PID="${RUELLE_USB_PARENT_PID:-}"

parent_alive() {
  [ -n "$PARENT_PID" ] || return 0
  [ -r "/proc/$PARENT_PID/stat" ] || return 1
  _pa_line=""
  read -r _pa_line < "/proc/$PARENT_PID/stat" 2>/dev/null || return 1
  _pa_rest="${_pa_line##*) }"
  _pa_state="${_pa_rest%% *}"
  case "$_pa_state" in
    Z|X|x) return 1 ;;
  esac
  kill -0 "$PARENT_PID" 2>/dev/null
}

wait_one_second() {
  if usleep 250000 2>/dev/null; then
    _ws_n=0
    while [ "$_ws_n" -lt 4 ]; do
      parent_alive || return 1
      usleep 250000 2>/dev/null || sleep 1
      _ws_n=$((_ws_n + 1))
    done
  else
    sleep 1
    parent_alive || return 1
  fi
  return 0
}

usb_online() {
  [ -r "$USB_ONLINE_SYSFS" ] || return 1
  _uo="$(cat "$USB_ONLINE_SYSFS" 2>/dev/null || echo 0)"
  [ -n "$_uo" ] && [ "$_uo" != "0" ]
}

first_udc() {
  for d in "$UDC_ROOT"/*; do
    [ -d "$d" ] || continue
    n="${d##*/}"
    [ -n "$n" ] && { echo "$n"; return 0; }
  done
  return 0
}

find_existing_lun() {
  for lun in "$GADGET_ROOT"/*/functions/mass_storage.*/lun.0/file; do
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

onboard_readonly() {
  awk -v mp="$MOUNT_POINT" '
    $2 == mp {
      n = split($4, options, ",")
      for (i = 1; i <= n; i++) if (options[i] == "ro") ro = 1
    }
    END { exit !ro }' "$PROC_MOUNTS"
}

detach_gadget() {
  _dg_rc=0
  for mod in g_file_storage g_mass_storage; do
    if lsmod 2>/dev/null | grep -q "^${mod} "; then
      if ! rmmod "$mod" 2>/dev/null; then
        echo "cannot unload USB mass storage module $mod" >&2
        _dg_rc=1
      fi
    fi
  done
  if [ -d "$GADGET_ROOT" ]; then
    if [ -d "$GADGET_DIR" ]; then
      if [ -w "$GADGET_DIR/UDC" ]; then
        echo "" > "$GADGET_DIR/UDC" 2>/dev/null || true
      fi
      _lun="$GADGET_DIR/functions/mass_storage.0/lun.0/file"
      if [ -w "$_lun" ]; then
        echo "" > "$_lun" 2>/dev/null || true
      fi
      rm -f "$GADGET_DIR/configs/c.1/mass_storage.0" 2>/dev/null || true
      rmdir "$GADGET_DIR/configs/c.1/strings/0x409" 2>/dev/null || true
      rmdir "$GADGET_DIR/configs/c.1" 2>/dev/null || true
      rmdir "$GADGET_DIR/functions/mass_storage.0" 2>/dev/null || true
      rmdir "$GADGET_DIR/strings/0x409" 2>/dev/null || true
      rmdir "$GADGET_DIR" 2>/dev/null || true
    fi
    if [ -n "$ACTIVE_LUN_FILE" ] && [ -w "$ACTIVE_LUN_FILE" ]; then
      echo "" > "$ACTIVE_LUN_FILE" 2>/dev/null || true
    fi
  fi
  [ "$_dg_rc" -eq 0 ]
}

unmount_and_bind() {
  sync 2>/dev/null || true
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
  detach_gadget || {
    echo "cannot detach the old USB gadget" >&2
    return 1
  }

  # 1. Legacy i.MX6 / Sunxi Kobo USB mass storage module
  for ko in \
    "$DRIVERS_DIR/${PLATFORM:-}/usb/gadget/g_file_storage.ko" \
    "$DRIVERS_DIR/${PLATFORM:-}/usb/gadget/g_mass_storage.ko"; do
    if [ -f "$ko" ]; then
      if ! insmod "$ko" file="$BLOCK_DEV" stall=0 removable=1 idVendor=0x2237 idProduct=0x4234; then
        echo "cannot load USB mass storage module" >&2
        return 1
      fi
      ACTIVE_GADGET="legacy"
      return 0
    fi
  done

  # 2. ConfigFS UDC gadget (MediaTek Mark 9-11, e.g. mtu3)
  if [ -d "$GADGET_ROOT" ]; then
    existing="$(find_existing_lun || true)"
    if [ -n "$existing" ]; then
      if ! echo "$BLOCK_DEV" > "$existing" 2>/dev/null; then
        echo "cannot set the USB storage file" >&2
        return 1
      fi
      ACTIVE_LUN_FILE="$existing"
      ACTIVE_GADGET="configfs"
      _gdir="${existing%%/functions/*}"
      if [ -f "$_gdir/UDC" ]; then
        BOUND_UDC="$(cat "$_gdir/UDC" 2>/dev/null || true)"
      fi
      return 0
    fi

    udc="$(first_udc)"
    if [ -z "$udc" ]; then
      echo "no USB UDC controller available" >&2
      return 1
    fi

    # Detach any other ConfigFS gadget currently holding the UDC
    for other_udc in "$GADGET_ROOT"/*/UDC; do
      if [ -w "$other_udc" ]; then
        echo "" > "$other_udc" 2>/dev/null || true
      fi
    done

    if ! mkdir -p "$GADGET_DIR/strings/0x409" \
      || ! mkdir -p "$GADGET_DIR/configs/c.1/strings/0x409" \
      || ! mkdir -p "$GADGET_DIR/functions/mass_storage.0"; then
      echo "cannot create the USB gadget" >&2
      return 1
    fi
    echo 0x2237 > "$GADGET_DIR/idVendor" || return 1
    echo 0x4237 > "$GADGET_DIR/idProduct" || return 1
    echo 0x0409 > "$GADGET_DIR/bcdDevice" || return 1
    echo 0x0200 > "$GADGET_DIR/bcdUSB" || return 1

    echo "RuelleOS" > "$GADGET_DIR/strings/0x409/serialnumber" || return 1
    echo "Kobo" > "$GADGET_DIR/strings/0x409/manufacturer" || return 1
    echo "Ruelle eReader" > "$GADGET_DIR/strings/0x409/product" || return 1

    echo "Mass Storage" > "$GADGET_DIR/configs/c.1/strings/0x409/configuration" || return 1
    echo 500 > "$GADGET_DIR/configs/c.1/MaxPower" || return 1

    echo 1 > "$GADGET_DIR/functions/mass_storage.0/lun.0/removable" || return 1
    echo 0 > "$GADGET_DIR/functions/mass_storage.0/lun.0/ro" || return 1
    echo "$BLOCK_DEV" > "$GADGET_DIR/functions/mass_storage.0/lun.0/file" || return 1
    ln -sf "$GADGET_DIR/functions/mass_storage.0" "$GADGET_DIR/configs/c.1/mass_storage.0" || return 1
    echo "$udc" > "$GADGET_DIR/UDC" || return 1

    ACTIVE_LUN_FILE="$GADGET_DIR/functions/mass_storage.0/lun.0/file"
    ACTIVE_GADGET="configfs"
    BOUND_UDC="$udc"
    return 0
  fi
  echo "no USB mass storage gadget available" >&2
  return 1
}

# ConfigFS gadgets report enumeration in /sys/class/udc/<udc>/state. If the
# computer never configures the Kobo (bad cable, charger-only port, gadget not
# accepted), give up instead of keeping /mnt/onboard unmounted forever.
ENUM_TIMEOUT="${RUELLE_USB_ENUM_TIMEOUT:-30}"
wait_for_enumeration() {
  if [ "$ACTIVE_GADGET" = "configfs" ]; then
    state_file="$UDC_ROOT/$BOUND_UDC/state"
  else
    udc="$(first_udc)"
    state_file="$UDC_ROOT/$udc/state"
    if [ -z "$udc" ] || [ ! -f "$state_file" ]; then
      return 0
    fi
    BOUND_UDC="$udc"
  fi
  waited=0
  while :; do
    if [ -n "$BOUND_UDC" ] && [ "$(cat "$state_file" 2>/dev/null || true)" = "configured" ]; then
      return 0
    fi
    if ! parent_alive; then
      echo "parent process exited; ending USB session" >&2
      return 1
    fi
    if ! usb_online; then
      echo "USB cable disconnected before the computer connected" >&2
      return 1
    fi
    if [ "$waited" -ge "$ENUM_TIMEOUT" ]; then
      break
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
  while usb_online; do
    if ! parent_alive; then
      echo "parent process exited; ending USB session" >&2
      return 1
    fi
    if [ -n "$ACTIVE_LUN_FILE" ] && [ -f "$ACTIVE_LUN_FILE" ]; then
      cur="$(cat "$ACTIVE_LUN_FILE" 2>/dev/null || true)"
      if [ -z "$cur" ]; then
        # Host sent SCSI eject (START STOP UNIT)
        break
      fi
    fi
    if ! wait_one_second; then
      echo "parent process exited; ending USB session" >&2
      return 1
    fi
  done
  return 0
}

unbind_and_remount() {
  _ur_rc=0
  if ! detach_gadget; then
    _ur_rc=1
    echo "cannot detach USB gadget; not remounting $MOUNT_POINT" >&2
  else
    mkdir -p "$MOUNT_POINT" 2>/dev/null || true
    if ! onboard_mounted; then
      mount -t vfat -o noatime,nodiratime,shortname=mixed,utf8 "$BLOCK_DEV" "$MOUNT_POINT" 2>/dev/null || \
        mount "$BLOCK_DEV" "$MOUNT_POINT" 2>/dev/null || true
    fi
    if ! onboard_mounted; then
      echo "failed to remount $MOUNT_POINT" >&2
      _ur_rc=1
    elif onboard_readonly; then
      mount -o remount,rw "$MOUNT_POINT" 2>/dev/null || true
      if onboard_readonly; then
        echo "$MOUNT_POINT is read-only" >&2
        _ur_rc=1
      fi
    fi
  fi
  sync 2>/dev/null || true
  [ "$_ur_rc" -eq 0 ]
}

CLEANUP_DONE=0
session_exit() {
  _se_rc=$?
  if [ "$CLEANUP_DONE" -ne 0 ]; then
    exit "$_se_rc"
  fi
  CLEANUP_DONE=1
  trap '' INT TERM HUP
  if ! unbind_and_remount; then
    if [ "$_se_rc" -eq 0 ]; then
      _se_rc=1
    fi
  fi
  exit "$_se_rc"
}

case "$ACTION" in
  session)
    # Always unbind and remount /mnt/onboard, whatever fails in between.
    trap session_exit EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    unmount_and_bind || exit 1
    if wait_for_enumeration; then
      wait_for_disconnect || exit 1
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
