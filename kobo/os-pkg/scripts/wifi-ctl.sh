#!/bin/sh
# Universal Kobo Mark 6-11 Wi-Fi radio gating & network setup script:
#   wifi-ctl.sh {on|off|force-off|status|scan|saved|connect <ssid>}
# The password for `connect` is read from standard input, never from argv.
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
STOCK_WPA_CONF="${RUELLE_STOCK_WPA_CONF:-/etc/wpa_supplicant/wpa_supplicant.conf}"
MERGED_WPA_CONF="${RUELLE_WPA_MERGED_CONF:-/tmp/ruelle-wpa.conf}"
WMT_DBG="${RUELLE_WMT_DBG:-/proc/driver/wmt_dbg}"
WMT_WIFI="${RUELLE_WMT_WIFI:-/dev/wmtWifi}"
# The on/scan/connect that runs now, so force-off can stop it.
BUSY_PID_FILE="${RUELLE_WIFI_BUSY_PID_FILE:-/tmp/ruelle-wifi.pid}"
# Present while the MediaTek driver is stuck and needs a reload.
STUCK_FILE="${RUELLE_WIFI_STUCK_FILE:-/tmp/ruelle-wifi-stuck}"
FAULT_LOG="${RUELLE_WIFI_FAULT_LOG:-${0%/*}/../logs/wifi-fault.log}"
DRIVERS_DIR="${RUELLE_DRIVERS_DIR:-/drivers}"
PROC_MODULES="${RUELLE_PROC_MODULES:-/proc/modules}"
SYS_NET_DIR="${RUELLE_SYS_NET_DIR:-/sys/class/net}"
RFKILL_DIR="${RUELLE_RFKILL_DIR:-/sys/class/rfkill}"
WPA_CTRL_DIR="${RUELLE_WPA_CTRL_DIR:-/var/run/wpa_supplicant}"
DHCPCD_BIN="${RUELLE_DHCPCD_BIN:-/sbin/dhcpcd}"
KOBO_CONF="${RUELLE_KOBO_CONF:-/mnt/onboard/.kobo/Kobo/Kobo eReader.conf}"

PARENT_PID="${RUELLE_WIFI_PARENT_PID:-}"
INITIAL_PPID="${PPID:-}"

proc_ppid() {
  _pp_line=""
  if ! read -r _pp_line < "/proc/$$/stat" 2>/dev/null; then
    echo "${PPID:-0}"
    return 0
  fi
  _pp_rest="${_pp_line##*) }"
  _pp_tail="${_pp_rest#* }"
  echo "${_pp_tail%% *}"
}

# True while the process that started this script has not died or been reaped.
parent_alive() {
  if [ -n "$PARENT_PID" ]; then
    [ -r "/proc/$PARENT_PID/stat" ] || return 1
    _pa_line=""
    read -r _pa_line < "/proc/$PARENT_PID/stat" 2>/dev/null || return 1
    _pa_rest="${_pa_line##*) }"
    _pa_state="${_pa_rest%% *}"
    case "$_pa_state" in Z|X|x) return 1 ;; esac
    kill -0 "$PARENT_PID" 2>/dev/null
    return $?
  fi
  [ -n "$INITIAL_PPID" ] || return 0
  [ "$(proc_ppid)" = "$INITIAL_PPID" ] || return 1
  kill -0 "$INITIAL_PPID" 2>/dev/null
}

detect_module_dir() {
  for d in \
    "$DRIVERS_DIR/${PLATFORM:-}/mt66xx" \
    "$DRIVERS_DIR/mt8113t-ntx/mt66xx" \
    "$DRIVERS_DIR/${PLATFORM:-}/wifi" \
    "$DRIVERS_DIR/mt8113t-ntx/wifi" \
    "$DRIVERS_DIR/mx6sll-ntx/wifi" \
    "$DRIVERS_DIR/mx6ull-ntx/wifi" \
    "$DRIVERS_DIR/mx6sl-ntx/wifi" \
    "$DRIVERS_DIR/b300-ntx/wifi" \
    "$DRIVERS_DIR/b300-ntx"; do
    if [ -d "$d" ]; then
      echo "$d"
      return 0
    fi
  done
  return 1
}

is_mtk_wmt() {
  [ -d "$DRIVERS_DIR/mt8113t-ntx/mt66xx" ] || [ -e "$WMT_WIFI" ] || grep -q "^wlan_drv_gen4m " "$PROC_MODULES" 2>/dev/null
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
    [ -d "$SYS_NET_DIR/$IFACE" ] && return 0
    parent_alive || return 1
    usleep 500000 2>/dev/null || sleep 1
    i=$((i + 1))
  done
  [ -d "$SYS_NET_DIR/$IFACE" ]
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
    parent_alive || return 1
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
  if [ -d "$SYS_NET_DIR/$IFACE" ]; then
    touch "$STUCK_FILE"
  fi
}

read_country_code() {
  if [ -f "$KOBO_CONF" ]; then
    code="$(sed -n 's/^WifiRegulatoryDomain=\([A-Za-z][A-Za-z]\).*/\1/p' "$KOBO_CONF" | head -n 1)"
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
  if ! grep -q "^${mod_name} " "$PROC_MODULES" 2>/dev/null; then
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
    echo "ctrl_interface=$WPA_CTRL_DIR"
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
  [ -d "$SYS_NET_DIR/$IFACE" ] && ifconfig "$IFACE" 2>/dev/null | grep -q "UP"
}

stop_process() {
  _sp_name="$1"
  killall "$_sp_name" 2>/dev/null || true
  if command -v pidof >/dev/null 2>&1; then
    _sp_i=0
    while pidof "$_sp_name" >/dev/null 2>&1 && [ "$_sp_i" -lt 4 ]; do
      usleep 250000 2>/dev/null || sleep 1
      _sp_i=$((_sp_i + 1))
    done
    if pidof "$_sp_name" >/dev/null 2>&1; then
      killall -9 "$_sp_name" 2>/dev/null || true
    fi
  fi
}

wifi_power_off() {
  if [ -n "$DHCPCD_BIN" ] && [ -x "$DHCPCD_BIN" ]; then
    "$DHCPCD_BIN" -k "$IFACE" >/dev/null 2>&1 || true
  fi
  if command -v wpa_cli >/dev/null 2>&1; then
    wpa_cli -i "$IFACE" terminate >/dev/null 2>&1 || true
  fi
  stop_process wpa_supplicant
  stop_process udhcpc
  stop_process dhcpcd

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
      if grep -q "^${mod} " "$PROC_MODULES" 2>/dev/null; then
        rmmod "$mod" 2>/dev/null || true
      fi
    done
  fi

  # Assert rfkill soft-block if kernel exposes it
  for rf in "$RFKILL_DIR"/rfkill*/soft; do
    if [ -w "$rf" ]; then
      echo 1 > "$rf" 2>/dev/null || true
    fi
  done
}

wifi_bringup_radio() {
  parent_alive || return 1
  # Unblock rfkill if present
  for rf in "$RFKILL_DIR"/rfkill*/soft; do
    if [ -w "$rf" ]; then
      echo 0 > "$rf" 2>/dev/null || true
    fi
  done

  WIFI_DIR="$(detect_module_dir || true)"
  if is_mtk_wmt; then
    MTK_DIR="${WIFI_DIR:-$DRIVERS_DIR/mt8113t-ntx/mt66xx}"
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
        parent_alive || return 1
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
  mkdir -p "$WPA_CTRL_DIR"

  if command -v wpa_supplicant >/dev/null 2>&1; then
    # Restart wpa_supplicant cleanly so merged networks + country take effect
    if pidof wpa_supplicant >/dev/null 2>&1; then
      if command -v wpa_cli >/dev/null 2>&1; then
        wpa_cli -i "$IFACE" terminate >/dev/null 2>&1 || true
      fi
      killall wpa_supplicant 2>/dev/null || true
      usleep 250000 2>/dev/null || sleep 1
    fi
    wpa_supplicant -D nl80211 -s -i "$IFACE" -c "$MERGED_WPA_CONF" -C "$WPA_CTRL_DIR" -B >/dev/null 2>&1 || \
      wpa_supplicant -D nl80211,wext -i "$IFACE" -c "$MERGED_WPA_CONF" -C "$WPA_CTRL_DIR" -B >/dev/null 2>&1 || \
      wpa_supplicant -D wext -i "$IFACE" -c "$MERGED_WPA_CONF" -C "$WPA_CTRL_DIR" -B >/dev/null 2>&1 || true

    # Wait briefly for wpa_supplicant control socket
    k=0
    while [ "$k" -lt 10 ]; do
      parent_alive || return 1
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
  if [ -n "$DHCPCD_BIN" ] && [ -x "$DHCPCD_BIN" ]; then
    "$DHCPCD_BIN" -x "$IFACE" >/dev/null 2>&1 || true
  fi
  stop_process dhcpcd
  stop_process udhcpc
  rm -f "/var/run/dhcpcd-$IFACE.pid" 2>/dev/null || true

  dhcpcd_bin=""
  if [ -n "$DHCPCD_BIN" ] && [ -x "$DHCPCD_BIN" ]; then
    dhcpcd_bin="$DHCPCD_BIN"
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
    parent_alive || return 1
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
      parent_alive || return 1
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
  parent_alive || return 1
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
  parent_alive || return 1
  if iface_is_up && command -v wpa_cli >/dev/null 2>&1 && wpa_cli -i "$IFACE" ping >/dev/null 2>&1; then
    :
  else
    wifi_bringup_radio || return 1
  fi

  if command -v wpa_cli >/dev/null 2>&1; then
    found="$(scan_results)" || return 1
    if [ -z "$found" ] && chip_crashed; then
      wifi_bringup_radio || return 1
      found="$(scan_results)" || return 1
    fi
    if [ -n "$found" ]; then
      printf '%s\n' "$found"
    fi
  fi
  return 0
}

save_network_to_ruelle_conf() {
  target_ssid="$1"
  target_psk="$2"
  conf_dir="$(dirname "$RUELLE_WPA_CONF")"
  mkdir -p "$conf_dir" || return 1
  tmp_conf="${RUELLE_WPA_CONF}.tmp.$$"

  # Escape backslashes and double quotes for wpa_supplicant string literals
  esc_ssid="$(printf '%s' "$target_ssid" | sed 's/\\/\\\\/g; s/"/\\"/g')"
  esc_psk="$(printf '%s' "$target_psk" | sed 's/\\/\\\\/g; s/"/\\"/g')"

  if ! {
    echo "ctrl_interface=$WPA_CTRL_DIR"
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
  } > "$tmp_conf"; then
    rm -f "$tmp_conf" 2>/dev/null || true
    return 1
  fi
  if ! mv -f "$tmp_conf" "$RUELLE_WPA_CONF"; then
    rm -f "$tmp_conf" 2>/dev/null || true
    return 1
  fi
  chmod 600 "$RUELLE_WPA_CONF" 2>/dev/null || true
  sync
}

wifi_connect() {
  ssid="${2:-}"
  if [ -z "$ssid" ]; then
    echo "Usage: $0 connect <ssid> (password on stdin)" >&2
    exit 2
  fi
  if [ "$#" -gt 2 ]; then
    echo "Usage: $0 connect <ssid> (password on stdin)" >&2
    exit 2
  fi
  pass=""
  if ! IFS= read -r pass; then
    pass=""
  fi
  # When password is left blank for an already-saved network, preserve its saved
  # PSK instead of overwriting it with key_mgmt=NONE.
  already_saved=0
  if wifi_saved | grep -Fxq "$ssid"; then
    already_saved=1
  fi
  if [ -n "$pass" ] || [ "$already_saved" -eq 0 ]; then
    if ! save_network_to_ruelle_conf "$ssid" "$pass"; then
      echo "cannot save Wi-Fi network" >&2
      return 1
    fi
  fi
  pass=""
  wifi_power_off
  if ! wifi_power_on "$ssid"; then
    return 1
  fi
  ip="$(iface_ipv4)"
  wifi_power_off
  cleanup_active=0
  echo "connected:${ssid}:${ip:-ok}"
  return 0
}

# Stop a running on/scan/connect, then power off. Used before sleep, when a
# sync may still hold the radio.
wifi_force_off() {
  pid="$(cat "$BUSY_PID_FILE" 2>/dev/null || true)"
  case "$pid" in
    ''|*[!0-9]*) pid="" ;;
  esac
  if [ -n "$pid" ] && grep -q wifi-ctl "/proc/$pid/cmdline" 2>/dev/null; then
    kill "$pid" 2>/dev/null || true
    # A chip command in progress must finish first.
    waited=0
    while [ -d "/proc/$pid" ] && [ "$waited" -lt 20 ]; do
      usleep 500000 2>/dev/null || sleep 1
      waited=$((waited + 1))
    done
    if [ -d "/proc/$pid" ]; then
      kill -9 "$pid" 2>/dev/null || true
    fi
  fi
  rm -f "$BUSY_PID_FILE"
  wifi_power_off
}

cleanup_active=0
leave_radio_on=0
wifi_cleanup() {
  _wc_rc=$?
  trap '' INT TERM HUP
  if [ "$cleanup_active" -eq 1 ] && [ "$leave_radio_on" -eq 0 ]; then
    cleanup_active=0
    wifi_power_off
  fi
  rm -f "$BUSY_PID_FILE" 2>/dev/null || true
  exit "$_wc_rc"
}

case "$ACTION" in
  on|scan|connect)
    echo $$ > "$BUSY_PID_FILE" 2>/dev/null || true
    cleanup_active=1
    trap wifi_cleanup EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    ;;
esac

case "$ACTION" in
  on)
    # The caller treats a failure as "off", so never leave the radio on.
    if ! wifi_power_on; then
      exit 1
    fi
    leave_radio_on=1
    exit 0
    ;;
  force-off) wifi_force_off ;;
  off)
    wifi_power_off
    exit 0
    ;;
  scan)
    if ! wifi_scan; then
      exit 1
    fi
    exit 0
    ;;
  saved) wifi_saved ;;
  connect)
    if ! wifi_connect "$@"; then
      exit 1
    fi
    exit 0
    ;;
  status)
    if iface_is_up; then
      echo "up:$IFACE"
    else
      echo "off"
    fi
    ;;
  *)
    echo "Usage: $0 {on|off|force-off|status|scan|saved|connect <ssid>}" >&2
    exit 2
    ;;
esac
