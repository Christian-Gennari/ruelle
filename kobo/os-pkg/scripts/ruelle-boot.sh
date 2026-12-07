#!/bin/sh
# Ruelle OS boot-time kiosk takeover shim with 3-crashes-in-30s crash-loop guard.
#
# Safety guarantees:
#   1. If /mnt/onboard/.adds/ruelle/enabled does not exist (or revert marker exists),
#      returns immediately so stock Kobo Nickel boots untouched.
#   2. Enforces Wi-Fi power-down immediately at boot before launching UI.
#   3. Supervises ruelled + ruelle-shell. If ruelle-shell exits non-zero 3 times
#      within 30 seconds, deletes `enabled`, writes `crash-revert`, stops ruelled,
#      and returns immediately so stock Kobo Nickel boots normally.
#   4. If the user selects Settings -> Return to Kobo Nickel, ruelle-shell exits 0
#      after removing `enabled`; this shim stops ruelled and hands off to Nickel.

set -u

RUELLE_DIR="${RUELLE_DIR:-/mnt/onboard/.adds/ruelle}"
BIN_DIR="${RUELLE_BIN_DIR:-$RUELLE_DIR/bin}"
SCRIPTS_DIR="${RUELLE_SCRIPTS_DIR:-$RUELLE_DIR/scripts}"
BOOKS_DIR="${RUELLE_BOOKS_DIR:-/mnt/onboard/Books}"
SOCKET_PATH="${RUELLE_SOCKET_PATH:-/tmp/ruelled.sock}"
LOG_DIR="${RUELLE_LOG_DIR:-$RUELLE_DIR/logs}"
CRASH_LIMIT="${RUELLE_CRASH_LIMIT:-3}"
CRASH_WINDOW="${RUELLE_CRASH_WINDOW:-30}"

ENABLED_FILE="$RUELLE_DIR/enabled"
REVERT_FILE="$RUELLE_DIR/revert"
CRASH_LOG="$RUELLE_DIR/crash-log"
CRASH_REVERT="$RUELLE_DIR/crash-revert"

# 1. Check takeover gate before touching anything
if [ -f "$REVERT_FILE" ]; then
  rm -f "$ENABLED_FILE" "$REVERT_FILE"
  exit 0
fi

if [ ! -f "$ENABLED_FILE" ]; then
  exit 0
fi

mkdir -p "$LOG_DIR" "$BOOKS_DIR"

# 2. Enforce strict radio-off at boot
if [ -x "$SCRIPTS_DIR/wifi-ctl.sh" ]; then
  "$SCRIPTS_DIR/wifi-ctl.sh" off >> "$LOG_DIR/wifi.log" 2>&1 || true
fi

# 3. Start ruelled (sole owner of network I/O, Wi-Fi gate, USB handoff)
RUELLED_PID=""
if [ -x "$BIN_DIR/ruelled" ]; then
  "$BIN_DIR/ruelled"     --data-dir "$RUELLE_DIR"     --books-dir "$BOOKS_DIR"     --socket "$SOCKET_PATH"     --wifi-script "$SCRIPTS_DIR/wifi-ctl.sh"     >> "$LOG_DIR/ruelled.log" 2>&1 &
  RUELLED_PID="$!"
fi

cleanup_daemon() {
  if [ -n "$RUELLED_PID" ]; then
    kill "$RUELLED_PID" 2>/dev/null || true
    wait "$RUELLED_PID" 2>/dev/null || true
  fi
  rm -f "$SOCKET_PATH"
  if [ -x "$SCRIPTS_DIR/wifi-ctl.sh" ]; then
    "$SCRIPTS_DIR/wifi-ctl.sh" off >> "$LOG_DIR/wifi.log" 2>&1 || true
  fi
}

record_crash_and_check() {
  now="$(date +%s)"
  cutoff=$((now - CRASH_WINDOW))
  tmp_log="${CRASH_LOG}.tmp"
  : > "$tmp_log"

  if [ -f "$CRASH_LOG" ]; then
    while IFS= read -r ts; do
      case "$ts" in
        ''|*[!0-9]*) continue ;;
      esac
      if [ "$ts" -ge "$cutoff" ] && [ "$ts" -le "$now" ]; then
        echo "$ts" >> "$tmp_log"
      fi
    done < "$CRASH_LOG"
  fi

  echo "$now" >> "$tmp_log"
  mv "$tmp_log" "$CRASH_LOG"

  count="$(wc -l < "$CRASH_LOG" | tr -d ' ')"
  if [ "$count" -ge "$CRASH_LIMIT" ]; then
    rm -f "$ENABLED_FILE"
    echo "auto-reverted after $count crashes within ${CRASH_WINDOW}s at $now" > "$CRASH_REVERT"
    sync
    return 1
  fi
  return 0
}

# 4. Supervise ruelle-shell in kiosk loop
while [ -f "$ENABLED_FILE" ] && [ ! -f "$REVERT_FILE" ]; do
  if [ ! -x "$BIN_DIR/ruelle-shell" ]; then
    rm -f "$ENABLED_FILE"
    echo "ruelle-shell missing; reverting to stock Nickel" > "$CRASH_REVERT"
    break
  fi

  "$BIN_DIR/ruelle-shell" --kobo >> "$LOG_DIR/shell.log" 2>&1
  status="$?"

  # Clean exit (e.g. user tapped Return to Kobo Nickel)
  if [ "$status" -eq 0 ]; then
    if [ ! -f "$ENABLED_FILE" ] || [ -f "$REVERT_FILE" ]; then
      rm -f "$ENABLED_FILE" "$REVERT_FILE"
      break
    fi
    # Clean exit without revert requested -> restart cleanly
    continue
  fi

  # Non-zero exit -> evaluate crash-loop guard
  if ! record_crash_and_check; then
    break
  fi
  sleep 1
done

cleanup_daemon
# Returning 0 lets /etc/init.d/rcS continue seamlessly into stock Kobo Nickel
exit 0
