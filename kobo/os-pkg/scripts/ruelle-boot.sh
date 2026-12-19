#!/bin/sh
# Ruelle OS boot-time kiosk takeover shim with hang watchdog and crash-loop guard.
#
# Safety guarantees:
#   1. If /mnt/onboard/.adds/ruelle/enabled does not exist (or revert marker exists),
#      returns immediately so stock Kobo Nickel boots untouched.
#   2. Enforces Wi-Fi power-down immediately at boot before launching UI.
#   3. Supervises ruelled + ruelle-shell. A watchdog kills a hung shell. If
#      ruelle-shell exits non-zero (or is killed) 3 times within 10 minutes, deletes `enabled`, writes `crash-revert`, stops ruelled,
#      and returns immediately so stock Kobo Nickel boots normally.
#   4. If the user selects Settings -> Return to Kobo Nickel, ruelle-shell exits 0
#      after removing `enabled`; this shim stops ruelled and hands off to Nickel.
#   6. If ruelle-shell exits 4 (an in-app update installed new files), this
#      shim stops ruelled and execs the new shim from storage, without
#      restarting the Kobo.
#   5. If ruelle-shell exits 3 (restart requested, e.g. a KoboRoot.tgz update was
#      copied over USB), this shim stops ruelled, syncs, and restarts the Kobo.
#      BusyBox init ignores `reboot` while rcS is still running this shim, so the
#      restart is forced (`reboot -f`) after the filesystems are synced.

set -u

# If invoked directly from /mnt/onboard, re-exec from /tmp so /bin/sh holds
# zero open file descriptors on /mnt/onboard during USB Mass Storage handoff.
case "$0" in
  /mnt/onboard/*)
    if [ -d /tmp ]; then
      cp -f "$0" /tmp/ruelle-boot.sh 2>/dev/null && \
        chmod 0755 /tmp/ruelle-boot.sh 2>/dev/null && \
        exec /bin/sh /tmp/ruelle-boot.sh "$@"
    fi
    ;;
esac

RUELLE_DIR="${RUELLE_DIR:-/mnt/onboard/.adds/ruelle}"
BIN_DIR="${RUELLE_BIN_DIR:-$RUELLE_DIR/bin}"
SCRIPTS_DIR="${RUELLE_SCRIPTS_DIR:-$RUELLE_DIR/scripts}"
BOOKS_DIR="${RUELLE_BOOKS_DIR:-/mnt/onboard/Books}"
SOCKET_PATH="${RUELLE_SOCKET_PATH:-/tmp/ruelled.sock}"
LOG_DIR="${RUELLE_LOG_DIR:-$RUELLE_DIR/logs}"
CRASH_LIMIT="${RUELLE_CRASH_LIMIT:-3}"
# Long enough that a slow crash loop (e.g. killed while loading) still trips it.
CRASH_WINDOW="${RUELLE_CRASH_WINDOW:-600}"
HEARTBEAT_FILE="${RUELLE_HEARTBEAT_FILE:-/tmp/ruelle-heartbeat}"
WATCHDOG_INTERVAL="${RUELLE_WATCHDOG_INTERVAL:-10}"
REBOOT_CMD="${RUELLE_REBOOT_CMD:-reboot -f}"
NICKEL_FIFO="${RUELLE_NICKEL_FIFO:-/tmp/nickel-hardware-status}"
# A deploy creates this file, then ends ruelle-shell: start the new files.
RELAUNCH_FILE="${RUELLE_RELAUNCH_FILE:-/tmp/ruelle-relaunch}"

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

# Stop stock Kobo boot-progress animation so it never paints over Ruelle
killall -q on-animator.sh 2>/dev/null || true

# Stage runtime binaries and scripts into tmpfs when running on real Kobo so
# /mnt/onboard has zero open executable/script descriptors during USB handoff.
# Fonts are compiled into ruelle-shell; remove the font folder older packages left.
rm -rf "$RUELLE_DIR/fonts" 2>/dev/null || true
RUN_BIN_DIR="$BIN_DIR"
RUN_SCRIPTS_DIR="$SCRIPTS_DIR"
RUN_LOG_DIR="$LOG_DIR"
if [ "$RUELLE_DIR" = "/mnt/onboard/.adds/ruelle" ] && [ -d /tmp ]; then
  cd /tmp 2>/dev/null || true
  RUN_ROOT="/tmp/ruelle-run"
  rm -rf "$RUN_ROOT"
  mkdir -p "$RUN_ROOT/bin" "$RUN_ROOT/scripts" "$RUN_ROOT/logs"
  cp -f "$BIN_DIR"/* "$RUN_ROOT/bin/" 2>/dev/null || true
  cp -f "$SCRIPTS_DIR"/* "$RUN_ROOT/scripts/" 2>/dev/null || true
  chmod 0755 "$RUN_ROOT/bin"/* "$RUN_ROOT/scripts"/* 2>/dev/null || true
  RUN_BIN_DIR="$RUN_ROOT/bin"
  RUN_SCRIPTS_DIR="$RUN_ROOT/scripts"
  RUN_LOG_DIR="$RUN_ROOT/logs"
  export RUELLE_USB_SCRIPT="$RUN_SCRIPTS_DIR/usb-gadget.sh"
fi

ONBOARD_MOUNT="${RUELLE_ONBOARD_MOUNT:-/mnt/onboard}"

# Make /mnt/onboard safe for a forced restart: a read-only remount writes the
# FAT clean (clears its dirty flag); unmounting does the same. Fails when a
# process still writes to it. RUELLE_SEAL_CMD replaces this in tests.
seal_onboard() {
  if [ -n "${RUELLE_SEAL_CMD:-}" ]; then
    sh -c "$RUELLE_SEAL_CMD"
    return $?
  fi
  [ "$RUELLE_DIR" = "/mnt/onboard/.adds/ruelle" ] || return 0
  cd / 2>/dev/null || true
  sync
  mount -o remount,ro "$ONBOARD_MOUNT" 2>/dev/null || umount "$ONBOARD_MOUNT" 2>/dev/null || true
  # Trust /proc/mounts, not the exit codes: sealed means unmounted or ro.
  awk -v mp="$ONBOARD_MOUNT" '
    $2 == mp { mounted = 1; n = split($4, o, ","); for (i = 1; i <= n; i++) if (o[i] == "ro") ro = 1 }
    END { exit !(!mounted || ro) }' /proc/mounts
}

unseal_onboard() {
  [ -z "${RUELLE_SEAL_CMD:-}" ] || return 0
  [ "$RUELLE_DIR" = "/mnt/onboard/.adds/ruelle" ] || return 0
  mount -o remount,rw "$ONBOARD_MOUNT" 2>/dev/null || true
}

# Kobo's udev scripts write each USB plug event to NICKEL_FIFO. While Ruelle
# runs nothing reads it, so every writer waits, and Nickel would get all the old
# events at once, in any order: it then shows "connected" with no cable. Let the
# waiting writers finish into the old pipe, and give Nickel a new, empty one.
# Nickel reads the present cable state itself when it starts.
reset_nickel_events() {
  [ -p "$NICKEL_FIFO" ] || return 0
  (
    # Opening a pipe for read and write never blocks and wakes all writers.
    exec 3<>"$NICKEL_FIFO" || exit 0
    sleep 1
    rm -f "$NICKEL_FIFO"
    mkfifo "$NICKEL_FIFO"
  )
}

flush_logs_to_onboard() {
  if [ "$RUN_LOG_DIR" != "$LOG_DIR" ] && [ -d "$LOG_DIR" ]; then
    cp -f "$RUN_LOG_DIR"/*.log "$LOG_DIR/" 2>/dev/null || true
  fi
}

# 2. Enforce strict radio-off at boot
if [ -x "$RUN_SCRIPTS_DIR/wifi-ctl.sh" ]; then
  "$RUN_SCRIPTS_DIR/wifi-ctl.sh" off >> "$RUN_LOG_DIR/wifi.log" 2>&1 || true
fi

# Optional non-destructive developer HIL agent (inert unless .ruelle-dev/enabled exists)
if [ -f /mnt/onboard/.ruelle-dev/enabled ] && [ -x /mnt/onboard/.ruelle-dev/start-dev-agent.sh ]; then
  cp -f /mnt/onboard/.ruelle-dev/start-dev-agent.sh /tmp/ruelle-start-dev-agent.sh 2>/dev/null || true
  chmod 0755 /tmp/ruelle-start-dev-agent.sh 2>/dev/null || true
  /bin/sh /tmp/ruelle-start-dev-agent.sh >/dev/null 2>&1 &
fi

# 3. Start ruelled (sole owner of network I/O, Wi-Fi gate, USB handoff)
RUELLED_PID=""
if [ -x "$RUN_BIN_DIR/ruelled" ]; then
  "$RUN_BIN_DIR/ruelled" \
    --data-dir "$RUELLE_DIR" \
    --books-dir "$BOOKS_DIR" \
    --socket "$SOCKET_PATH" \
    --wifi-script "$RUN_SCRIPTS_DIR/wifi-ctl.sh" \
    >> "$RUN_LOG_DIR/ruelled.log" 2>&1 &
  RUELLED_PID="$!"
fi

cleanup_daemon() {
  if [ -n "$RUELLED_PID" ]; then
    kill "$RUELLED_PID" 2>/dev/null || true
    wait "$RUELLED_PID" 2>/dev/null || true
  fi
  rm -f "$SOCKET_PATH"
  if [ -x "$RUN_SCRIPTS_DIR/wifi-ctl.sh" ]; then
    "$RUN_SCRIPTS_DIR/wifi-ctl.sh" off >> "$RUN_LOG_DIR/wifi.log" 2>&1 || true
  fi
  flush_logs_to_onboard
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
    flush_logs_to_onboard
    sync
    return 1
  fi
  return 0
}

# Kill a shell that stopped responding. ruelle-shell keeps HEARTBEAT_FILE set
# to the Unix time until which it promises to be alive (raised before long
# syncs, USB sessions and sleep). A wall-clock jump larger than three check
# intervals means the Kobo was suspended, so that round is skipped.
watch_shell() {
  pid="$1"
  last="$(date +%s)"
  while kill -0 "$pid" 2>/dev/null; do
    sleep "$WATCHDOG_INTERVAL"
    now="$(date +%s)"
    if [ $((now - last)) -gt $((WATCHDOG_INTERVAL * 3)) ]; then
      last="$now"
      continue
    fi
    last="$now"
    deadline="$(cat "$HEARTBEAT_FILE" 2>/dev/null || echo 0)"
    case "$deadline" in ''|*[!0-9]*) deadline=0 ;; esac
    if [ "$deadline" -gt 0 ] && [ "$now" -gt "$deadline" ]; then
      echo "$(date) watchdog: ruelle-shell unresponsive (deadline $deadline, now $now); killing" >> "$RUN_LOG_DIR/shell.log"
      kill -9 "$pid" 2>/dev/null || true
      return
    fi
  done
}

# A start counts as good once the shell has run for a while. Nickel does the
# same; without it the Kobo offers to erase itself after 5 starts.
confirm_good_start() {
  sleep "${RUELLE_GOOD_START_SECS:-20}"
  kill -0 "$1" 2>/dev/null || return 0
  "$RUN_SCRIPTS_DIR/boot-count.sh" reset >> "$RUN_LOG_DIR/shell.log" 2>&1
}

# 4. Supervise ruelle-shell in kiosk loop
while [ -f "$ENABLED_FILE" ] && [ ! -f "$REVERT_FILE" ]; do
  if [ ! -x "$RUN_BIN_DIR/ruelle-shell" ]; then
    rm -f "$ENABLED_FILE"
    echo "ruelle-shell missing; reverting to stock Nickel" > "$CRASH_REVERT"
    break
  fi

  # Startup deadline until the shell writes its own heartbeat.
  echo $(( $(date +%s) + ${RUELLE_STARTUP_GRACE:-180} )) > "$HEARTBEAT_FILE" 2>/dev/null || true
  "$RUN_BIN_DIR/ruelle-shell" --kobo >> "$RUN_LOG_DIR/shell.log" 2>&1 &
  SHELL_PID="$!"
  watch_shell "$SHELL_PID" &
  WATCH_PID="$!"
  confirm_good_start "$SHELL_PID" &
  wait "$SHELL_PID"
  status="$?"
  kill "$WATCH_PID" 2>/dev/null || true
  wait "$WATCH_PID" 2>/dev/null || true
  echo "$(date) ruelle-shell exited with status $status" >> "$RUN_LOG_DIR/shell.log"
  flush_logs_to_onboard
  if [ -f "$RELAUNCH_FILE" ]; then
    rm -f "$RELAUNCH_FILE"
    status=4
  fi

  # Clean exit (e.g. user tapped Return to Kobo Nickel)
  if [ "$status" -eq 0 ]; then
    if [ ! -f "$ENABLED_FILE" ] || [ -f "$REVERT_FILE" ]; then
      rm -f "$ENABLED_FILE" "$REVERT_FILE"
      break
    fi
    # Clean exit without revert requested -> restart cleanly
    continue
  fi

  # Restart requested (install a KoboRoot.tgz update, like Nickel does).
  # `reboot -f` skips unmounting, and a Kobo that finds a dirty or damaged
  # /mnt/onboard at boot can format it (every book and setting lost). So
  # restart only when the storage is sealed (read-only or unmounted);
  # otherwise hand off to Nickel and let the next normal restart install.
  if [ "$status" -eq 3 ]; then
    cleanup_daemon
    sync
    if seal_onboard; then
      sync
      $REBOOT_CMD
      # Only reached when the restart failed: make the storage writable for Nickel.
      unseal_onboard
    else
      echo "$(date) restart skipped: $ONBOARD_MOUNT is still busy; starting Nickel instead" >> "$RUN_LOG_DIR/shell.log"
      flush_logs_to_onboard
    fi
    break
  fi

  # Relaunch requested (an in-app update installed new Ruelle files, #89):
  # stop services and start the new boot shim from storage, which stages the
  # new binaries and scripts. The Kobo itself does not restart, so the
  # storage partition stays mounted and is never left dirty.
  if [ "$status" -eq 4 ]; then
    cleanup_daemon
    sync
    NEW_SHIM="$SCRIPTS_DIR/ruelle-boot.sh"
    if [ -f "$NEW_SHIM" ]; then
      echo "$(date) relaunching after an update" >> "$RUN_LOG_DIR/shell.log"
      flush_logs_to_onboard
      exec /bin/sh "$NEW_SHIM"
    fi
    continue
  fi

  # Non-zero exit -> evaluate crash-loop guard
  if ! record_crash_and_check; then
    break
  fi
  sleep 1
done

cleanup_daemon
reset_nickel_events
# Returning 0 lets /etc/init.d/rcS continue seamlessly into stock Kobo Nickel
exit 0
