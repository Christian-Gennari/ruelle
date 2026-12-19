#!/bin/sh
# USB network (RNDIS) between the Kobo and a computer: Kobo 192.168.7.2,
# computer 192.168.7.1 by DHCP. Needs a ConfigFS kernel (Mark 9-11).
# Usage: usbnet.sh {up|down|status|watch}
#
# The Kobo has one USB controller, so USB storage and USB network exclude each
# other. `watch` runs during Ruelle only: it gives the controller up when Nickel
# starts, and takes it again after a Ruelle USB storage session.
set -u

GADGETS=/sys/kernel/config/usb_gadget
G="$GADGETS/ruelle_net"
HIL=/tmp/ruelle-dev/bin/ruelle-hil-tool
PID_FILE=/tmp/ruelle-dev/dhcp.pid
KOBO_IP=192.168.7.2
HOST_IP=192.168.7.1

controller_in_use() {
  cat "$GADGETS"/*/UDC 2>/dev/null | grep -q .
}

up() {
  udc="$(ls /sys/class/udc 2>/dev/null | head -n 1)"
  if [ ! -d "$GADGETS" ] || [ -z "$udc" ]; then
    echo "no ConfigFS USB controller" >&2
    return 1
  fi
  [ "$(cat "$G/UDC" 2>/dev/null)" = "$udc" ] && return 0
  if controller_in_use; then
    echo "USB controller is in use (USB storage?)" >&2
    return 1
  fi
  mkdir -p "$G/strings/0x409" "$G/configs/c.1/strings/0x409" "$G/functions/rndis.usb0" || return 1
  echo 0x0525 > "$G/idVendor"
  echo 0xa4a2 > "$G/idProduct"
  echo 0x0200 > "$G/bcdUSB"
  echo Ruelle > "$G/strings/0x409/manufacturer"
  echo "Ruelle USB network" > "$G/strings/0x409/product"
  echo ruelle-dev > "$G/strings/0x409/serialnumber"
  echo RNDIS > "$G/configs/c.1/strings/0x409/configuration"
  # Fixed addresses: Windows keeps one network adapter for the Kobo.
  echo 02:72:75:65:6c:01 > "$G/functions/rndis.usb0/dev_addr"
  echo 02:72:75:65:6c:02 > "$G/functions/rndis.usb0/host_addr"
  # These descriptors make Windows load its own RNDIS driver.
  if [ -d "$G/os_desc" ]; then
    echo 1 > "$G/os_desc/use"
    echo 0xcd > "$G/os_desc/b_vendor_code"
    echo MSFT100 > "$G/os_desc/qw_sign"
    for d in "$G"/functions/rndis.usb0/os_desc/interface.*; do
      echo RNDIS > "$d/compatible_id"
      echo 5162001 > "$d/sub_compatible_id"
    done
    ln -s "$G/configs/c.1" "$G/os_desc/" 2>/dev/null
  fi
  ln -s "$G/functions/rndis.usb0" "$G/configs/c.1/" 2>/dev/null
  echo "$udc" > "$G/UDC" || return 1
  iface="$(cat "$G/functions/rndis.usb0/ifname")"
  ifconfig "$iface" "$KOBO_IP" netmask 255.255.255.0 up || return 1
  "$HIL" dhcp-serve "$iface" "$KOBO_IP" "$HOST_IP" </dev/null >/tmp/ruelle-dev-dhcp.log 2>&1 &
  echo $! > "$PID_FILE"
}

down() {
  if [ -f "$PID_FILE" ]; then
    kill "$(cat "$PID_FILE")" 2>/dev/null
    rm -f "$PID_FILE"
  fi
  [ -d "$G" ] || return 0
  echo "" > "$G/UDC" 2>/dev/null
  rm -f "$G/os_desc/c.1" "$G/configs/c.1/rndis.usb0"
  rmdir "$G/configs/c.1/strings/0x409" "$G/configs/c.1" "$G/functions/rndis.usb0" \
    "$G/strings/0x409" "$G" 2>/dev/null
  [ ! -d "$G" ]
}

case "${1:-}" in
  up) up ;;
  down) down ;;
  status)
    if grep -q . "$G/UDC" 2>/dev/null; then
      echo "up $(cat /sys/class/udc/*/state)"
    else
      echo down
    fi
    ;;
  watch)
    free=1
    while ! pidof nickel >/dev/null 2>&1; do
      if grep -q . "$G/UDC" 2>/dev/null || controller_in_use; then
        free=0
      else
        # Free for two checks in a row: a storage session that is about to
        # start frees the controller for a moment before it takes it.
        free=$((free + 1))
        [ "$free" -ge 2 ] && { down; up; free=0; }
      fi
      sleep 3
    done
    down
    ;;
  *)
    echo "Usage: $0 {up|down|status|watch}" >&2
    exit 2
    ;;
esac
