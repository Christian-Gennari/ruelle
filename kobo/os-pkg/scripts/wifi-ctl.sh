#!/bin/sh
# Universal Kobo Mark 6–11 Wi-Fi radio gating & network setup script:
#   wifi-ctl.sh {on|off|force-off|status|scan|saved|connect <ssid> [password]}
#
# Supports NXP i.MX6 (sdio_wifi_pwr + dhd/8189fs/8189es),
# Allwinner B300 (8821cs/8723ds), and MediaTek MT8113T (wlan_drv_gen4m).
#
# Strict invariant: when called with `off`, all wireless daemons are stopped,
# the interface is brought down, kernel modules are unloaded (or WMT radio
# powered down on MT8113T), and rfkill is asserted for near-zero standby draw.

set -u

ACTION="${1:-status}"
IFACE="${INTERFACE:-wlan0}"
RUELLE_WPA_CONF="${RUELLE_WPA_CONF:-/mnt/onboard/.adds/ruelle/wpa_supplicant.conf}"
STOCK_WPA_CONF="/etc/wpa_supplicant/wpa_supplicant.conf"
MERGED_WPA_CONF="/tmp/ruelle-wpa.conf"
WMT_DBG=/proc/driver/wmt_dbg
WMT_WIFI=/dev/wmtWifi
# The on/scan/connect that runs now, so force-off can stop it.
BUSY_PID_FILE=/tmp/ruelle-wifi.pid
# Present while the MediaTek driver is stuck and needs a reload.
STUCK_FILE=/tmp/ruelle-wifi-stuck
FAULT_LOG="${0%/*}/../logs/wifi-fault.log"

detect_module_dir() {
  for d in \
    "/drivers/${PLATFORM:-}/mt66xx" \
    /drivers/mt8113t-ntx/mt66xx \
    "/drivers/${PLATFORM:-}/wifi" \
    /drivers/mt8113t-ntx/wifi \
    /drivers/mx6sll-ntx/wifi \
    /drivers/mx6ull-ntx/wifi \
    /drivers/mx6sl-ntx/wifi \
    /drivers/b300-ntx/wifi \
    /drivers/b300-ntx; do
    if [ -d "$d" ]; then
      echo "$d"
      return 0
    fi
  done
  return 1
}

is_mtk_wmt() {
  [ -d /drivers/mt8113t-ntx/mt66xx ] || [ -e /dev/wmtWifi ] || grep -q "^wlan_drv_gen4m " /proc/modules 2>/dev/null
}

# WMT function 9 is the power of the whole MediaTek chip. The first write
# unlocks the debug file. Each write returns when the chip has finished.
wmt_chip_power() {
  [ -e "$WMT_DBG" ] || return 0
  echo "0xDB9DB9" > "$WMT_DBG" 2>/dev/null || true
  echo "7 9 $1" > "$WMT_DBG" 2>/dev/null || true
}

wlan_appears() {
  i=0
  while [ "$i" -lt "$1" ]; do
    [ -d "/sys/class/net/$IFACE" ] && return 0
    usleep 500000 2>/dev/null || sleep 1
    i=$((i + 1))
  done
  [ -d "/sys/class/net/$IFACE" ]
}

wmt_wifi_start() {
  wmt_chip_power 1
  echo 1 > "$WMT_WIFI" 2>/dev/null || true
  wlan_appears 6
}

# True while a crashed chip dumps its memory (about 30s) and resets.
wmt_chip_dumping() {
  dmesg 2>/dev/null | awk '
    /do trigger assert|trigger stp assert succeed|set coredump state\(2\)/ { busy = 1 }
    /whole chip reset end/ { busy = 0 }
    END { exit !busy }'
}

# When the chip firmware crashes, the driver removes $IFACE but still answers
# "WIFI is already power on!" to every start. Power cycles do not help (tested
# on a Clara BW); only a reload of the driver does. Never reload during the
# memory dump: that can hang the whole Kobo.
wmt_recover() {
  waited=0
  while wmt_chip_dumping; do
    if [ "$waited" -ge 45 ]; then
      touch "$STUCK_FILE"
      return 1
    fi
    sleep 1
    waited=$((waited + 1))
  done
  echo "Wi-Fi chip is stuck: reloading wlan_drv_gen4m" >&2
  { date; dmesg | tail -n 400; } > "$FAULT_LOG" 2>/dev/null || true
  wmt_stop
  rmmod wlan_drv_gen4m 2>/dev/null || true
  sleep 1
  insmod_if_missing "$1" wlan_drv_gen4m
  rm -f "$STUCK_FILE"
  wmt_wifi_start
}

# Like Nickel: Wi-Fi off first, then the chip itself.
wmt_stop() {
  [ -e "$WMT_DBG" ] || return 0
  echo 0 > "$WMT_WIFI" 2>/dev/null || true
  wmt_chip_power 0
  # A healthy driver removes $IFACE here. A crashed chip ignores the command.
  if [ -d "/sys/class/net/$IFACE" ]; then
    touch "$STUCK_FILE"
  fi
}

read_country_code() {
  kobo_conf="/mnt/onboard/.kobo/Kobo/Kobo eReader.conf"
  if [ -f "$kobo_conf" ]; then
    code="$(sed -n 's/^WifiRegulatoryDomain=\([A-Za-z][A-Za-z]\).*/\1/p' "$kobo_conf" | head -n 1)"
    if [ -n "$code" ]; then
      echo "$code"
      return 0
    fi
  fi
  echo ""
}

insmod_if_missing() {
  mod_dir="$1"
  mod_name="$2"
  if ! grep -q "^${mod_name} " /proc/modules 2>/dev/null; then
    if [ -f "${mod_dir}/${mod_name}.ko" ]; then
      insmod "${mod_dir}/${mod_name}.ko" 2>/dev/null || true
      usleep 250000 2>/dev/null || sleep 1
    fi
  fi
}

# Extract network={ ... } blocks from a wpa_supplicant.conf while stripping
# any `disabled=1` lines that Nickel writes for non-active networks.
append_networks_enabled() {
  src="$1"
  [ -f "$src" ] || return 0
  awk '
    /^[[:space:]]*network[[:space:]]*=/ { in_net = 1 }
    in_net {
      if ($0 ~ /^[[:space:]]*disabled[[:space:]]*=[[:space:]]*1/) next
      print
      if ($0 ~ /^[[:space:]]*\}/) { in_net = 0; print "" }
    }
  ' "$src" >> "$MERGED_WPA_CONF"
}

build_merged_wpa_conf() {
  country="$(read_country_code)"
  {
    echo "ctrl_interface=/var/run/wpa_supplicant"
    echo "update_config=1"
    if [ -n "$country" ]; then
      echo "country=$country"
    fi
    echo ""
  } > "$MERGED_WPA_CONF"
  append_networks_enabled "$RUELLE_WPA_CONF"
  if [ "$RUELLE_WPA_CONF" != "$STOCK_WPA_CONF" ]; then
    append_networks_enabled "$STOCK_WPA_CONF"
  fi
  chmod 600 "$MERGED_WPA_CONF" 2>/dev/null || true
}

# Process helpers: use pidof/killall (match the program basename). BusyBox
# pgrep/pkill -x compare against the full argv[0], so they miss daemons
# started by path such as /sbin/dhcpcd and left stale DHCP clients running.

iface_is_up() {
  [ -d "/sys/class/net/$IFACE" ] && ifconfig "$IFACE" 2>/dev/null | grep -q "UP"
}

wifi_power_off() {
  if [ -x /sbin/dhcpcd ]; then
    /sbin/dhcpcd -k "$IFACE" >/dev/null 2>&1 || true
  fi
  if command -v wpa_cli >/dev/null 2>&1; then
    wpa_cli -i "$IFACE" terminate >/dev/null 2>&1 || true
  fi
  killall wpa_supplicant 2>/dev/null || true
  killall udhcpc 2>/dev/null || true
  killall dhcpcd 2>/dev/null || true

  if command -v ifconfig >/dev/null 2>&1; then
    ifconfig "$IFACE" down 2>/dev/null || true
  elif command -v ip >/dev/null 2>&1; then
    ip link set "$IFACE" down 2>/dev/null || true
  fi

  if is_mtk_wmt; then
    # The modules stay loaded; only wmt_recover reloads the driver.
    wmt_stop
  else
    # Unload Kobo Wi-Fi drivers on i.MX6 / Allwinner B300
    for mod in dhd 8189fs 8189es 8821cs 8723ds moal mlan sdio_wifi_pwr; do
      if grep -q "^${mod} " /proc/modules 2>/dev/null; then
        rmmod "$mod" 2>/dev/null || true
      fi
    done
  fi

  # Assert rfkill soft-block if kernel exposes it
  for rf in /sys/class/rfkill/rfkill*/soft; do
    [ -w "$rf" ] && echo 1 > "$rf" 2>/dev/null || true
  done
}

wifi_bringup_radio() {
  # Unblock rfkill if present
  for rf in /sys/class/rfkill/rfkill*/soft; do
    [ -w "$rf" ] && echo 0 > "$rf" 2>/dev/null || true
  done

  WIFI_DIR="$(detect_module_dir || true)"
  if is_mtk_wmt; then
    MTK_DIR="${WIFI_DIR:-/drivers/mt8113t-ntx/mt66xx}"
    insmod_if_missing "$MTK_DIR" wmt_drv
    insmod_if_missing "$MTK_DIR" wmt_chrdev_wifi
    insmod_if_missing "$MTK_DIR" wmt_cdev_bt
    insmod_if_missing "$MTK_DIR" wlan_drv_gen4m

    # wmt_loader sets up the chip once per boot and creates $WMT_DBG.
    # wmt_launcher must keep running: it gives the kernel the chip firmware.
    if [ ! -e "$WMT_DBG" ] && [ -x /usr/bin/wmt_loader ]; then
      /usr/bin/wmt_loader >/dev/null 2>&1 &
      w=0
      while [ "$w" -lt 20 ] && [ ! -e "$WMT_DBG" ]; do
        usleep 250000 2>/dev/null || sleep 1
        w=$((w + 1))
      done
    fi
    if [ -x /usr/bin/wmt_launcher ] && ! pidof wmt_launcher >/dev/null 2>&1; then
      /usr/bin/wmt_launcher -p /lib/firmware >/dev/null 2>&1 &
      sleep 1
    fi

    # No "7 9 0" here: wmt_launcher starts the chip itself, and a power-off now
    # would cancel that. "7 9 1" waits until the chip is on.
    if [ -e "$STUCK_FILE" ]; then
      wmt_recover "$MTK_DIR" || true
    elif ! iface_is_up; then
      wmt_wifi_start || wmt_recover "$MTK_DIR" || true
    fi
  elif [ -n "$WIFI_DIR" ]; then
    insmod_if_missing "$WIFI_DIR" sdio_wifi_pwr
    for mod in dhd 8189fs 8189es 8821cs 8723ds mlan moal; do
      insmod_if_missing "$WIFI_DIR" "$mod"
    done
  fi

  if ! wlan_appears 12; then
    echo "wireless interface $IFACE not available" >&2
    return 1
  fi

  country="$(read_country_code)"
  if [ -n "$country" ] && command -v iw >/dev/null 2>&1; then
    iw reg set "$country" 2>/dev/null || true
  fi

  if command -v ifconfig >/dev/null 2>&1; then
    ifconfig "$IFACE" up 2>/dev/null || true
  elif command -v ip >/dev/null 2>&1; then
    ip link set "$IFACE" up 2>/dev/null || true
  fi

  build_merged_wpa_conf
  mkdir -p /var/run/wpa_supplicant

  if command -v wpa_supplicant >/dev/null 2>&1; then
    # Restart wpa_supplicant cleanly so merged networks + country take effect
    if pidof wpa_supplicant >/dev/null 2>&1; then
      if command -v wpa_cli >/dev/null 2>&1; then
        wpa_cli -i "$IFACE" terminate >/dev/null 2>&1 || true
      fi
      killall wpa_supplicant 2>/dev/null || true
      usleep 250000 2>/dev/null || sleep 1
    fi
    wpa_supplicant -D nl80211 -s -i "$IFACE" -c "$MERGED_WPA_CONF" -C /var/run/wpa_supplicant -B >/dev/null 2>&1 || \
      wpa_supplicant -D nl80211,wext -i "$IFACE" -c "$MERGED_WPA_CONF" -C /var/run/wpa_supplicant -B >/dev/null 2>&1 || \
      wpa_supplicant -D wext -i "$IFACE" -c "$MERGED_WPA_CONF" -C /var/run/wpa_supplicant -B >/dev/null 2>&1 || true

    # Wait briefly for wpa_supplicant control socket
    k=0
    while [ "$k" -lt 10 ]; do
      if command -v wpa_cli >/dev/null 2>&1 && wpa_cli -i "$IFACE" ping >/dev/null 2>&1; then
        break
      fi
      usleep 250000 2>/dev/null || sleep 1
      k=$((k + 1))
    done

    if command -v wpa_cli >/dev/null 2>&1; then
      if [ -n "$country" ]; then
        wpa_cli -i "$IFACE" set country "$country" >/dev/null 2>&1 || true
      fi
      wpa_cli -i "$IFACE" enable_network all >/dev/null 2>&1 || true
      wpa_cli -i "$IFACE" scan >/dev/null 2>&1 || true
      wpa_cli -i "$IFACE" reassociate >/dev/null 2>&1 || true
    fi
  fi
  return 0
}

iface_ipv4() {
  ifconfig "$IFACE" 2>/dev/null | sed -n 's/.*inet addr:\([0-9.]*\).*/\1/p' | head -n 1
}

# Obtain (or reuse) a DHCP lease on $IFACE. Idempotent: when a DHCP client is
# already running and the interface holds an address, reuse it instead of
# starting a second client (dhcpcd exits non-zero with "already running").
dhcp_lease() {
  if [ -n "$(iface_ipv4)" ] && { pidof dhcpcd >/dev/null 2>&1 || pidof udhcpc >/dev/null 2>&1; }; then
    return 0
  fi
  # A client without an address is stale (e.g. left over after a crash).
  if [ -x /sbin/dhcpcd ]; then
    /sbin/dhcpcd -x "$IFACE" >/dev/null 2>&1 || true
  fi
  killall dhcpcd 2>/dev/null || true
  killall udhcpc 2>/dev/null || true
  # Wait (max ~5s) for the old client to exit, or the new one refuses to start.
  waited=0
  while { pidof dhcpcd >/dev/null 2>&1 || pidof udhcpc >/dev/null 2>&1; } && [ "$waited" -lt 10 ]; do
    usleep 500000 2>/dev/null || sleep 1
    waited=$((waited + 1))
  done
  killall -9 dhcpcd 2>/dev/null || true
  killall -9 udhcpc 2>/dev/null || true
  rm -f "/var/run/dhcpcd-$IFACE.pid" 2>/dev/null || true

  dhcpcd_bin=""
  if [ -x /sbin/dhcpcd ]; then
    dhcpcd_bin=/sbin/dhcpcd
  elif command -v dhcpcd >/dev/null 2>&1; then
    dhcpcd_bin=dhcpcd
  fi
  if [ -n "$dhcpcd_bin" ]; then
    "$dhcpcd_bin" -d -t 20 -w "$IFACE" >/dev/null 2>&1 || true
  elif command -v udhcpc >/dev/null 2>&1; then
    if [ -x /etc/udhcpc.d/default.script ]; then
      udhcpc -i "$IFACE" -s /etc/udhcpc.d/default.script -n -q -t 8 -T 2 >/dev/null 2>&1 || true
    else
      udhcpc -i "$IFACE" -n -q -t 8 -T 2 >/dev/null 2>&1 || true
    fi
  else
    echo "no DHCP client found (dhcpcd/udhcpc)" >&2
    return 1
  fi
  waited=0
  while [ -z "$(iface_ipv4)" ] && [ "$waited" -lt 10 ]; do
    usleep 500000 2>/dev/null || sleep 1
    waited=$((waited + 1))
  done
  if [ -z "$(iface_ipv4)" ]; then
    echo "dhcp lease failed on $IFACE" >&2
    return 1
  fi
  return 0
}

# A crashed chip sees no networks at all. Power off; if the driver is stuck,
# the next bring-up reloads it, so one retry is worth it.
chip_crashed() {
  wifi_power_off
  [ -e "$STUCK_FILE" ]
}

wifi_power_on() {
  if wifi_try_on "$@"; then
    return 0
  fi
  if [ -z "$seen" ] && chip_crashed; then
    wifi_try_on "$@"
    return $?
  fi
  return 1
}

wifi_try_on() {
  seen=""
  target_ssid="${1:-}"
  wifi_bringup_radio || return 1

  # Wait up to 20s for WPA association before requesting DHCP lease
  if command -v wpa_cli >/dev/null 2>&1; then
    target_id=""
    if [ -n "$target_ssid" ]; then
      target_id="$(wpa_cli -i "$IFACE" list_networks 2>/dev/null | awk -F'\t' -v want="$target_ssid" 'NR>1 && $2==want {print $1; exit}')"
      if [ -z "$target_id" ]; then
        echo "Wi-Fi network '$target_ssid' not found in config" >&2
        return 1
      fi
      wpa_cli -i "$IFACE" select_network "$target_id" >/dev/null 2>&1 || true
      wpa_cli -i "$IFACE" scan >/dev/null 2>&1 || true
      wpa_cli -i "$IFACE" reassociate >/dev/null 2>&1 || true
    fi

    state=""
    cur_ssid=""
    tries=0
    while [ "$tries" -lt 40 ]; do
      st_out="$(wpa_cli -i "$IFACE" status 2>/dev/null || true)"
      state="$(printf '%s\n' "$st_out" | sed -n 's/^wpa_state=//p' | head -n 1)"
      cur_ssid="$(printf '%s\n' "$st_out" | sed -n 's/^ssid=//p' | head -n 1)"
      if [ "$state" = "COMPLETED" ]; then
        if [ -z "$target_ssid" ] || [ "$cur_ssid" = "$target_ssid" ]; then
          break
        fi
      fi
      if [ "$tries" -eq 12 ] || [ "$tries" -eq 24 ]; then
        wpa_cli -i "$IFACE" scan >/dev/null 2>&1 || true
        if [ -n "$target_id" ]; then
          wpa_cli -i "$IFACE" select_network "$target_id" >/dev/null 2>&1 || true
        else
          wpa_cli -i "$IFACE" enable_network all >/dev/null 2>&1 || true
        fi
        wpa_cli -i "$IFACE" reassociate >/dev/null 2>&1 || true
      fi
      usleep 500000 2>/dev/null || sleep 1
      tries=$((tries + 1))
    done
    if [ "$state" != "COMPLETED" ] || { [ -n "$target_ssid" ] && [ "$cur_ssid" != "$target_ssid" ]; }; then
      seen="$(wpa_cli -i "$IFACE" scan_results 2>/dev/null | awk -F'\t' 'NR>1 && $5!="" {print $5}' | sort -u | head -n 5 | tr '\n' ',' | sed 's/,$//')"
      if [ -n "$target_ssid" ]; then
        echo "Could not connect to '$target_ssid' (state=${state:-unknown}; visible=${seen:-none})" >&2
      else
        echo "Wi-Fi did not connect (state=${state:-unknown}; visible=${seen:-none})" >&2
      fi
      return 1
    fi
  fi

  dhcp_lease || return 1

  return 0
}

wifi_saved() {
  {
    [ -f "$RUELLE_WPA_CONF" ] && sed -n 's/^[[:space:]]*ssid="\([^"]*\)".*/\1/p' "$RUELLE_WPA_CONF"
    [ -f "$STOCK_WPA_CONF" ] && sed -n 's/^[[:space:]]*ssid="\([^"]*\)".*/\1/p' "$STOCK_WPA_CONF"
  } | awk '!seen[$0]++ && length($0) > 0'
}

# Format: SSID<TAB>SIGNAL_DBM<TAB>FLAGS (deduplicated by strongest signal)
scan_results() {
  wpa_cli -i "$IFACE" scan >/dev/null 2>&1 || true
  sleep 3
  wpa_cli -i "$IFACE" scan_results 2>/dev/null | awk -F'\t' '
    NR > 1 && length($5) > 0 {
      ssid = $5
      sig = $3 + 0
      flags = $4
      if (!(ssid in best) || sig > best[ssid]) {
        best[ssid] = sig
        sec[ssid] = (flags ~ /WPA|WEP|RSN/) ? "1" : "0"
      }
    }
    END {
      for (s in best) {
        printf "%d\t%s\t%s\n", best[s], s, sec[s]
      }
    }
  ' | sort -rn | awk -F'\t' '{ printf "%s\t%s\t%s\n", $2, $1, $3 }'
}

wifi_scan() {
  was_up=0
  if iface_is_up && command -v wpa_cli >/dev/null 2>&1 && wpa_cli -i "$IFACE" ping >/dev/null 2>&1; then
    was_up=1
  else
    if ! wifi_bringup_radio; then
      wifi_power_off
      return 1
    fi
  fi

  if command -v wpa_cli >/dev/null 2>&1; then
    found="$(scan_results)"
    if [ -z "$found" ] && chip_crashed; then
      was_up=0
      if ! wifi_bringup_radio; then
        wifi_power_off
        return 1
      fi
      found="$(scan_results)"
    fi
    if [ -n "$found" ]; then
      printf '%s\n' "$found"
    fi
  fi

  if [ "$was_up" -eq 0 ]; then
    wifi_power_off
  fi
  return 0
}

save_network_to_ruelle_conf() {
  target_ssid="$1"
  target_psk="$2"
  conf_dir="$(dirname "$RUELLE_WPA_CONF")"
  mkdir -p "$conf_dir"
  tmp_conf="${RUELLE_WPA_CONF}.tmp"

  # Escape backslashes and double quotes for wpa_supplicant string literals
  esc_ssid="$(printf '%s' "$target_ssid" | sed 's/\\/\\\\/g; s/"/\\"/g')"
  esc_psk="$(printf '%s' "$target_psk" | sed 's/\\/\\\\/g; s/"/\\"/g')"

  {
    echo "ctrl_interface=/var/run/wpa_supplicant"
    echo "update_config=1"
    echo ""
    # Preserve any previously saved Ruelle networks with a different SSID
    if [ -f "$RUELLE_WPA_CONF" ]; then
      awk -v target="ssid=\"$esc_ssid\"" '
        /^[[:space:]]*network[[:space:]]*=/ {
          in_net = 1
          buf = $0 "\n"
          matched = 0
          next
        }
        in_net {
          buf = buf $0 "\n"
          if (index($0, target) > 0) matched = 1
          if ($0 ~ /^[[:space:]]*\}/) {
            if (!matched) printf "%s\n", buf
            in_net = 0
            buf = ""
          }
        }
      ' "$RUELLE_WPA_CONF"
    fi

    echo "network={"
    echo "    ssid=\"$esc_ssid\""
    if [ -n "$target_psk" ]; then
      echo "    psk=\"$esc_psk\""
    else
      echo "    key_mgmt=NONE"
    fi
    echo "    priority=10"
    echo "}"
  } > "$tmp_conf"
  mv "$tmp_conf" "$RUELLE_WPA_CONF"
  chmod 600 "$RUELLE_WPA_CONF" 2>/dev/null || true
  sync
}

wifi_connect() {
  ssid="${2:-}"
  pass="${3:-}"
  if [ -z "$ssid" ]; then
    echo "Usage: $0 connect <ssid> [password]" >&2
    exit 2
  fi
  # When password is left blank for an already-saved network, preserve its saved
  # PSK instead of overwriting it with key_mgmt=NONE.
  already_saved=0
  if wifi_saved | grep -Fxq "$ssid"; then
    already_saved=1
  fi
  if [ -n "$pass" ] || [ "$already_saved" -eq 0 ]; then
    save_network_to_ruelle_conf "$ssid" "$pass"
  fi
  wifi_power_off
  if ! wifi_power_on "$ssid"; then
    wifi_power_off
    exit 1
  fi
  ip="$(iface_ipv4)"
  wifi_power_off
  echo "connected:${ssid}:${ip:-ok}"
  exit 0
}

# Stop a running on/scan/connect, then power off. Used before sleep, when a
# sync may still hold the radio.
wifi_force_off() {
  pid="$(cat "$BUSY_PID_FILE" 2>/dev/null || true)"
  if [ -n "$pid" ] && grep -q wifi-ctl "/proc/$pid/cmdline" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    # A chip command in progress must finish first.
    waited=0
    while [ -d "/proc/$pid" ] && [ "$waited" -lt 20 ]; do
      usleep 500000 2>/dev/null || sleep 1
      waited=$((waited + 1))
    done
  fi
  rm -f "$BUSY_PID_FILE"
  wifi_power_off
}

case "$ACTION" in
  on|scan|connect)
    echo $$ > "$BUSY_PID_FILE" 2>/dev/null || true
    trap 'rm -f "$BUSY_PID_FILE"' EXIT
    ;;
esac

case "$ACTION" in
  on)
    # The caller treats a failure as "off", so never leave the radio on.
    if ! wifi_power_on; then
      wifi_power_off
      exit 1
    fi
    exit 0
    ;;
  force-off) wifi_force_off ;;
  off)
    wifi_power_off
    exit 0
    ;;
  scan) wifi_scan ;;
  saved) wifi_saved ;;
  connect) wifi_connect "$@" ;;
  status)
    if iface_is_up; then
      echo "up:$IFACE"
    else
      echo "off"
    fi
    ;;
  *)
    echo "Usage: $0 {on|off|force-off|status|scan|saved|connect <ssid> [password]}" >&2
    exit 2
    ;;
esac
