#!/bin/sh
# Universal Kobo Mark 6–11 Wi-Fi radio gating script (on | off | status).
# Supports NXP i.MX6 (sdio_wifi_pwr + dhd/8189fs/8189es),
# Allwinner B300 (8821cs/8723ds), and MediaTek MT8113T (wlan_drv_gen4m).
#
# Strict invariant: when called with `off`, all wireless daemons are stopped,
# the interface is brought down, kernel modules are unloaded, and Kobo's power
# rail is disabled so idle standby draws near-zero radio current.

set -u

ACTION="${1:-status}"
IFACE="${INTERFACE:-wlan0}"
WPA_CONF="${RUELLE_WPA_CONF:-/etc/wpa_supplicant/wpa_supplicant.conf}"
if [ -f "/mnt/onboard/.adds/ruelle/wpa_supplicant.conf" ]; then
  WPA_CONF="/mnt/onboard/.adds/ruelle/wpa_supplicant.conf"
fi

detect_module_dir() {
  for d in "/drivers/${PLATFORM:-}" /drivers/mt8113t-ntx /drivers/mx6sll-ntx /drivers/mx6ull-ntx /drivers/mx6sl-ntx /drivers/b300-ntx; do
    if [ -d "$d/wifi" ]; then
      echo "$d/wifi"
      return 0
    fi
  done
  return 1
}

wifi_power_off() {
  pkill -x wpa_supplicant 2>/dev/null || true
  pkill -x udhcpc 2>/dev/null || true
  pkill -x dhcpcd 2>/dev/null || true

  if command -v wpa_cli >/dev/null 2>&1; then
    wpa_cli -i "$IFACE" terminate >/dev/null 2>&1 || true
  fi
  if command -v ifconfig >/dev/null 2>&1; then
    ifconfig "$IFACE" down 2>/dev/null || true
  elif command -v ip >/dev/null 2>&1; then
    ip link set "$IFACE" down 2>/dev/null || true
  fi

  # Unload Kobo Wi-Fi drivers across Mark 6–11
  for mod in wlan_drv_gen4m dhd 8189fs 8189es 8821cs 8723ds moal mlan sdio_wifi_pwr; do
    if lsmod 2>/dev/null | grep -q "^${mod} "; then
      rmmod "$mod" 2>/dev/null || true
    fi
  done

  # Assert rfkill soft-block if kernel exposes it
  for rf in /sys/class/rfkill/rfkill*/soft; do
    [ -w "$rf" ] && echo 1 > "$rf" 2>/dev/null || true
  done
  exit 0
}

wifi_power_on() {
  # Unblock rfkill if present
  for rf in /sys/class/rfkill/rfkill*/soft; do
    [ -w "$rf" ] && echo 0 > "$rf" 2>/dev/null || true
  done

  WIFI_DIR="$(detect_module_dir || true)"
  if [ -n "$WIFI_DIR" ]; then
    [ -f "$WIFI_DIR/sdio_wifi_pwr.ko" ] && insmod "$WIFI_DIR/sdio_wifi_pwr.ko" 2>/dev/null || true
    for ko in dhd.ko 8189fs.ko 8189es.ko 8821cs.ko 8723ds.ko wlan_drv_gen4m.ko; do
      if [ -f "$WIFI_DIR/$ko" ]; then
        insmod "$WIFI_DIR/$ko" 2>/dev/null || true
      fi
    done
  fi

  # Wait up to 4s for wireless interface to appear
  i=0
  while [ "$i" -lt 8 ]; do
    if [ -d "/sys/class/net/$IFACE" ]; then
      break
    fi
    sleep 0.5 2>/dev/null || sleep 1
    i=$((i + 1))
  done

  if [ ! -d "/sys/class/net/$IFACE" ]; then
    echo "wireless interface $IFACE not available" >&2
    exit 1
  fi

  if command -v ifconfig >/dev/null 2>&1; then
    ifconfig "$IFACE" up 2>/dev/null || true
  elif command -v ip >/dev/null 2>&1; then
    ip link set "$IFACE" up 2>/dev/null || true
  fi

  if [ -f "$WPA_CONF" ] && command -v wpa_supplicant >/dev/null 2>&1; then
    wpa_supplicant -D nl80211,wext -i "$IFACE" -c "$WPA_CONF" -B >/dev/null 2>&1 ||       wpa_supplicant -D wext -i "$IFACE" -c "$WPA_CONF" -B >/dev/null 2>&1 || true
  fi

  if command -v udhcpc >/dev/null 2>&1; then
    udhcpc -i "$IFACE" -n -q -t 8 -T 2 >/dev/null 2>&1 || {
      echo "dhcp lease failed on $IFACE" >&2
      exit 1
    }
  elif command -v dhcpcd >/dev/null 2>&1; then
    dhcpcd -1 -t 16 "$IFACE" >/dev/null 2>&1 || {
      echo "dhcp lease failed on $IFACE" >&2
      exit 1
    }
  fi

  exit 0
}

case "$ACTION" in
  on) wifi_power_on ;;
  off) wifi_power_off ;;
  status)
    if [ -d "/sys/class/net/$IFACE" ]; then
      echo "up:$IFACE"
    else
      echo "off"
    fi
    ;;
  *)
    echo "Usage: $0 {on|off|status}" >&2
    exit 2
    ;;
esac
