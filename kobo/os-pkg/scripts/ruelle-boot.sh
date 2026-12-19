#!/bin/sh
# Ruelle OS boot-time kiosk takeover shim with hang watchdog and crash-loop guard.
#
# Safety guarantees:
#   1. If /mnt/onboard/.adds/ruelle/enabled does not exist (or revert marker exists),
#      returns immediately so stock Kobo Nickel boots untouched.
#   2. Enforces Wi-Fi power-down immediately at boot before launching UI.
#   3. Supervises ruelled + ruelle-shell. A watchdog kills a hung shell. If
#      ruelle-shell exits non-zero, is killed, or exits 0 without clearing
#      `enabled` 3 times within 10 minutes, deletes `enabled`, writes
#      `crash-revert`, stops ruelled, and returns immediately so stock Kobo
#      Nickel boots normally.
#   4. If the user selects Settings -> Return to Kobo Nickel, ruelle-shell exits 0
#      after removing `enabled`; this shim stops ruelled and hands off to Nickel.
#   5. If ruelled dies while the shell runs (not stopped on purpose), Wi-Fi is
#      switched off, the stale socket is removed, and ruelled restarts with an
#      exponential pause and a bounded number of attempts.
#   6. If ruelle-shell exits 4 (an in-app update installed new files), this
#      shim stops ruelled and execs the new shim from storage, without
#      restarting the Kobo. Missing new shims and relaunch loops are bounded.
#   7. If ruelle-shell exits 3 (restart requested, e.g. a KoboRoot.tgz update was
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
CRASH_PAUSE="${RUELLE_CRASH_PAUSE:-1}"
HEARTBEAT_FILE="${RUELLE_HEARTBEAT_FILE:-/tmp/ruelle-heartbeat}"
WATCHDOG_INTERVAL="${RUELLE_WATCHDOG_INTERVAL:-10}"
POLL_INTERVAL="${RUELLE_POLL_INTERVAL:-1}"
GOOD_START_SECS="${RUELLE_GOOD_START_SECS:-20}"
STARTUP_GRACE="${RUELLE_STARTUP_GRACE:-180}"
CLOCK_JUMP_SLACK="${RUELLE_CLOCK_JUMP_SLACK:-5}"
CLOCK_GRACE="${RUELLE_CLOCK_GRACE:-60}"
DAEMON_STOP_TIMEOUT="${RUELLE_DAEMON_STOP_TIMEOUT:-${RUELLE_STOP_TIMEOUT:-${RUELLE_DAEMON_STOP_SECS:-10}}}"
DAEMON_KILL_TIMEOUT="${RUELLE_DAEMON_KILL_TIMEOUT:-2}"
SHELL_STOP_TIMEOUT="${RUELLE_SHELL_STOP_TIMEOUT:-2}"
DAEMON_RESTART_PAUSE="${RUELLE_DAEMON_RESTART_PAUSE:-1}"
DAEMON_MAX_PAUSE="${RUELLE_DAEMON_RESTART_MAX_PAUSE:-60}"
DAEMON_RESTART_LIMIT="${RUELLE_DAEMON_RESTART_LIMIT:-5}"
DAEMON_STABLE_SECS="${RUELLE_DAEMON_STABLE_SECS:-60}"
RELAUNCH_LIMIT="${RUELLE_RELAUNCH_LIMIT:-3}"
LOG_MAX_BYTES="${RUELLE_LOG_MAX_BYTES:-262144}"
LOG_TRIM_INTERVAL="${RUELLE_LOG_TRIM_INTERVAL:-10}"
REBOOT_CMD="${RUELLE_REBOOT_CMD:-reboot -f}"
NICKEL_FIFO="${RUELLE_NICKEL_FIFO:-/tmp/nickel-hardware-status}"
# A deploy creates this file, then ends ruelle-shell: start the new files.
RELAUNCH_FILE="${RUELLE_RELAUNCH_FILE:-/tmp/ruelle-relaunch}"
# Carried across exec of a freshly installed shim to bound relaunch loops.
RELAUNCH_COUNT="${RUELLE_RELAUNCH_COUNT:-0}"

ENABLED_FILE="$RUELLE_DIR/enabled"
REVERT_FILE="$RUELLE_DIR/revert"
CRASH_LOG="$RUELLE_DIR/crash-log"
CRASH_REVERT="$RUELLE_DIR/crash-revert"

# 1. Check takeover gate before touching anything
if [ -f "$REVERT_FILE" ]; then
  rm -f "$ENABLED_FILE" "$REVERT_FILE" 2>/dev/null || true
  exit 0
fi

if [ ! -f "$ENABLED_FILE" ]; then
  exit 0
fi

mkdir -p "$LOG_DIR" "$BOOKS_DIR" 2>/dev/null || true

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

# True only while the process exists and is not a zombie. A child's PID is not
# reused until wait reaps it, so this also closes the early-exit PID-reuse race.
process_alive() {
  _pa_pid="$1"
  case "$_pa_pid" in ''|*[!0-9]*) return 1 ;; esac
  if [ -r "/proc/$_pa_pid/stat" ]; then
    _pa_state=""
    if read -r _pa_line < "/proc/$_pa_pid/stat" 2>/dev/null; then
      _pa_rest="${_pa_line##*) }"
      _pa_state="${_pa_rest%% *}"
    fi
    case "$_pa_state" in
      ''|Z|X|x) return 1 ;;
      *) return 0 ;;
    esac
  fi
  kill -0 "$_pa_pid" 2>/dev/null
}

# Seconds since boot (or a test clock), immune to wall-clock jumps from a sync.
mono_now() {
  if [ -n "${RUELLE_MONO_CMD:-}" ]; then
    sh -c "$RUELLE_MONO_CMD" 2>/dev/null || date +%s
    return 0
  fi
  if [ -r /proc/uptime ]; then
    _mono_up=""
    read -r _mono_up _ < /proc/uptime 2>/dev/null || true
    case "$_mono_up" in
      ''|*[!0-9.]*) date +%s ;;
      *.*) echo "${_mono_up%%.*}" ;;
      *) echo "$_mono_up" ;;
    esac
    return 0
  fi
  date +%s
}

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

# Logs live in tmpfs; cap each one in place because the writers keep the file
# open with O_APPEND, so renaming would leave them writing to the old inode.
trim_log() {
  _log="$1"
  [ -f "$_log" ] || return 0
  _size="$(wc -c < "$_log" 2>/dev/null | tr -d ' ')"
  case "$_size" in ''|*[!0-9]*) return 0 ;; esac
  [ "$_size" -gt "$LOG_MAX_BYTES" ] || return 0
  _keep=$((LOG_MAX_BYTES / 2))
  [ "$_keep" -gt 0 ] || _keep=1
  _tmp="$_log.trim.$$"
  if tail -c "$_keep" "$_log" > "$_tmp" 2>/dev/null; then
    cat "$_tmp" > "$_log" 2>/dev/null || true
  fi
  rm -f "$_tmp" 2>/dev/null || true
}

trim_logs() {
  trim_log "$RUN_LOG_DIR/shell.log"
  trim_log "$RUN_LOG_DIR/ruelled.log"
  trim_log "$RUN_LOG_DIR/wifi.log"
}

flush_logs_to_onboard() {
  if [ "$RUN_LOG_DIR" != "$LOG_DIR" ] && [ -d "$LOG_DIR" ]; then
    cp -f "$RUN_LOG_DIR"/*.log "$LOG_DIR/" 2>/dev/null || true
  fi
}

# Persist only the small crash-log write, not unrelated log traffic.
sync_file() {
  sync "$1" 2>/dev/null || sync 2>/dev/null || true
}

RUELLED_PID=""
SHELL_PID=""
DAEMON_ENABLED=0
DAEMON_CLEANED=0
DAEMON_STARTED_MONO=0
DAEMON_DEATHS=0
DAEMON_RESTART_AT=0
DAEMON_RESTART_PENDING=0
MEM_LOADED=0
MEM_CRASH_MONO=""

start_daemon() {
  [ -x "$RUN_BIN_DIR/ruelled" ] || return 1
  # Remove a stale socket left by a crashed daemon so the new bind succeeds.
  rm -f "$SOCKET_PATH" 2>/dev/null || true
  "$RUN_BIN_DIR/ruelled" \
    --data-dir "$RUELLE_DIR" \
    --books-dir "$BOOKS_DIR" \
    --socket "$SOCKET_PATH" \
    --wifi-script "$RUN_SCRIPTS_DIR/wifi-ctl.sh" \
    >> "$RUN_LOG_DIR/ruelled.log" 2>&1 &
  RUELLED_PID="$!"
  DAEMON_STARTED_MONO="$(mono_now)"
  DAEMON_RESTART_PENDING=0
  DAEMON_CLEANED=0
  return 0
}

# Short poll for bounded stops; fractional sleep may be missing on old BusyBox.
if sleep 0.0 2>/dev/null; then
  SHORT_SLEEP=1
else
  SHORT_SLEEP=0
fi
poll_sleep() {
  if [ "$SHORT_SLEEP" -eq 1 ]; then
    sleep 0.1
  else
    sleep 1
  fi
}

# Terminate a child with a bounded TERM wait, then SIGKILL. process_alive sees
# zombies as gone, so a child that exits early never waits for the timeout.
stop_pid() {
  _sp_pid="$1"
  _sp_timeout="$2"
  [ -n "$_sp_pid" ] || return 0
  if ! process_alive "$_sp_pid"; then
    wait "$_sp_pid" 2>/dev/null || true
    return 0
  fi
  if [ "$SHORT_SLEEP" -eq 1 ]; then
    _sp_limit=$((_sp_timeout * 10))
  else
    _sp_limit="$_sp_timeout"
  fi
  kill "$_sp_pid" 2>/dev/null || true
  _sp_waited=0
  while process_alive "$_sp_pid" && [ "$_sp_waited" -lt "$_sp_limit" ]; do
    poll_sleep
    _sp_waited=$((_sp_waited + 1))
  done
  if process_alive "$_sp_pid"; then
    kill -9 "$_sp_pid" 2>/dev/null || true
    if [ "$SHORT_SLEEP" -eq 1 ]; then
      _sp_limit=$((DAEMON_KILL_TIMEOUT * 10))
    else
      _sp_limit="$DAEMON_KILL_TIMEOUT"
    fi
    _sp_waited=0
    while process_alive "$_sp_pid" && [ "$_sp_waited" -lt "$_sp_limit" ]; do
      poll_sleep
      _sp_waited=$((_sp_waited + 1))
    done
  fi
  if ! process_alive "$_sp_pid"; then
    wait "$_sp_pid" 2>/dev/null || true
  fi
  return 0
}

cleanup_daemon() {
  if [ "$DAEMON_CLEANED" -eq 1 ] && [ -z "$RUELLED_PID" ]; then
    return 0
  fi
  DAEMON_RESTART_PENDING=0
  if [ -n "$RUELLED_PID" ]; then
    stop_pid "$RUELLED_PID" "$DAEMON_STOP_TIMEOUT"
    RUELLED_PID=""
  fi
  rm -f "$SOCKET_PATH" 2>/dev/null || true
  if [ -x "$RUN_SCRIPTS_DIR/wifi-ctl.sh" ]; then
    "$RUN_SCRIPTS_DIR/wifi-ctl.sh" off >> "$RUN_LOG_DIR/wifi.log" 2>&1 || true
  fi
  trim_logs
  flush_logs_to_onboard
  DAEMON_CLEANED=1
}

revert_to_nickel() {
  _reason="$1"
  rm -f "$ENABLED_FILE" 2>/dev/null || true
  echo "$_reason" > "$CRASH_REVERT" 2>/dev/null || true
  echo "$(date) $_reason" >> "$RUN_LOG_DIR/shell.log" 2>/dev/null || true
  trim_logs
  flush_logs_to_onboard
  sync 2>/dev/null || true
}

# Keep the crash window on a monotonic clock so a wall-clock sync cannot drop
# earlier entries. Persisted lines stay wall timestamps in the latest clock
# frame, and the in-memory list still counts when storage writes fail.
record_crash_and_check() {
  _rc_now_mono="$(mono_now)"
  _rc_now_wall="$(date +%s)"

  if [ "$MEM_LOADED" -eq 0 ]; then
    MEM_LOADED=1
    if [ -f "$CRASH_LOG" ] && [ -r "$CRASH_LOG" ]; then
      while IFS= read -r _rc_ts || [ -n "$_rc_ts" ]; do
        case "$_rc_ts" in ''|*[!0-9]*) continue ;; esac
        _rc_age=$((_rc_now_wall - _rc_ts))
        if [ "$_rc_age" -le "$CRASH_WINDOW" ] && [ "$_rc_age" -ge "-$CRASH_WINDOW" ]; then
          if [ "$_rc_age" -lt 0 ]; then
            MEM_CRASH_MONO="$MEM_CRASH_MONO $_rc_now_mono"
          else
            MEM_CRASH_MONO="$MEM_CRASH_MONO $((_rc_now_mono - _rc_age))"
          fi
        fi
      done < "$CRASH_LOG" 2>/dev/null || true
    fi
  fi

  _rc_cutoff=$((_rc_now_mono - CRASH_WINDOW))
  _rc_recent=""
  _rc_count=0
  # Word splitting is intentional: the list is space-separated numeric times.
  for _rc_ts in $MEM_CRASH_MONO; do
    case "$_rc_ts" in ''|*[!0-9]*) continue ;; esac
    if [ "$_rc_ts" -ge "$_rc_cutoff" ] && [ "$_rc_ts" -le "$_rc_now_mono" ]; then
      _rc_recent="$_rc_recent $_rc_ts"
      _rc_count=$((_rc_count + 1))
    fi
  done
  _rc_recent="$_rc_recent $_rc_now_mono"
  _rc_count=$((_rc_count + 1))
  MEM_CRASH_MONO="$_rc_recent"

  _rc_persisted=0
  if [ ! -d "$CRASH_LOG" ]; then
    _rc_tmp="${CRASH_LOG}.tmp"
    if ( : > "$_rc_tmp" ) 2>/dev/null; then
      _rc_ok=1
      for _rc_ts in $_rc_recent; do
        _rc_age=$((_rc_now_mono - _rc_ts))
        if ! { printf '%s\n' "$((_rc_now_wall - _rc_age))" >> "$_rc_tmp"; } 2>/dev/null; then
          _rc_ok=0
          break
        fi
      done
      if [ "$_rc_ok" -eq 1 ] && mv -f "$_rc_tmp" "$CRASH_LOG" 2>/dev/null; then
        _rc_persisted=1
      else
        rm -f "$_rc_tmp" 2>/dev/null || true
      fi
    fi
  fi

  if [ "$_rc_count" -ge "$CRASH_LIMIT" ]; then
    rm -f "$ENABLED_FILE" 2>/dev/null || true
    echo "auto-reverted after $_rc_count crashes within ${CRASH_WINDOW}s at $_rc_now_mono" > "$CRASH_REVERT" 2>/dev/null || true
    trim_logs
    flush_logs_to_onboard
    sync 2>/dev/null || true
    return 1
  fi
  if [ "$_rc_persisted" -eq 1 ]; then
    sync_file "$CRASH_LOG"
  fi
  return 0
}

# shellcheck disable=SC2317 # invoked through the trap below
on_signal() {
  trap '' TERM INT HUP
  echo "$(date) boot shim interrupted; stopping services" >> "$RUN_LOG_DIR/shell.log" 2>/dev/null || true
  if [ -n "${SHELL_PID:-}" ]; then
    stop_pid "$SHELL_PID" "$SHELL_STOP_TIMEOUT"
    SHELL_PID=""
  fi
  cleanup_daemon
  reset_nickel_events
  exit 0
}
trap on_signal TERM INT HUP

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
if [ -x "$RUN_BIN_DIR/ruelled" ]; then
  DAEMON_ENABLED=1
  start_daemon || true
fi

# 4. Supervise ruelle-shell in kiosk loop. Watchdog, good-start check and
# daemon supervision run here in the foreground so shell exit stops all
# background sleepers and leaves no descriptor on storage.
while [ -f "$ENABLED_FILE" ] && [ ! -f "$REVERT_FILE" ]; do
  if [ ! -x "$RUN_BIN_DIR/ruelle-shell" ]; then
    revert_to_nickel "ruelle-shell missing; reverting to stock Nickel"
    break
  fi

  # Startup deadline until the shell writes its own heartbeat.
  printf '%s\n' "$(( $(date +%s) + STARTUP_GRACE ))" > "$HEARTBEAT_FILE" 2>/dev/null || true
  "$RUN_BIN_DIR/ruelle-shell" --kobo >> "$RUN_LOG_DIR/shell.log" 2>&1 &
  SHELL_PID="$!"
  shell_started_mono="$(mono_now)"
  shell_started_wall="$(date +%s)"
  last_wall="$shell_started_wall"
  last_mono="$shell_started_mono"
  last_watch_mono="$shell_started_mono"
  last_trim_mono="$shell_started_mono"
  hb_deadline_mono=$((shell_started_mono + STARTUP_GRACE))
  hb_raw_prev="$(cat "$HEARTBEAT_FILE" 2>/dev/null || echo 0)"
  case "$hb_raw_prev" in ''|*[!0-9]*) hb_raw_prev=0 ;; esac
  good_start_done=0
  forced_revert=0

  while :; do
    sleep "$POLL_INTERVAL"
    now_mono="$(mono_now)"
    if ! process_alive "$SHELL_PID"; then
      break
    fi
    now_wall="$(date +%s)"

    # Heartbeat deadlines are wall-clock values written by ruelle-shell. Map a
    # fresh deadline onto the monotonic clock; if the wall clock jumps, let the
    # shell publish a fresh deadline within a grace window instead of killing it.
    wall_delta=$((now_wall - last_wall))
    mono_delta=$((now_mono - last_mono))
    drift=$((wall_delta - mono_delta))
    raw="$(cat "$HEARTBEAT_FILE" 2>/dev/null || echo 0)"
    case "$raw" in ''|*[!0-9]*) raw=0 ;; esac
    if [ "$drift" -gt "$CLOCK_JUMP_SLACK" ] || [ "$drift" -lt "-$CLOCK_JUMP_SLACK" ]; then
      # A deadline already mapped to the monotonic clock stays valid. If a
      # fresh heartbeat may have crossed the jump, allow a grace window and
      # never shorten an existing promise (e.g. sleep's long deadline).
      if [ "$raw" != "$hb_raw_prev" ]; then
        _grace_deadline=$((now_mono + CLOCK_GRACE))
        if [ "$hb_deadline_mono" -lt "$_grace_deadline" ]; then
          hb_deadline_mono="$_grace_deadline"
        fi
      fi
      hb_raw_prev="$raw"
    elif [ "$raw" != "$hb_raw_prev" ]; then
      hb_raw_prev="$raw"
      if [ "$raw" -gt 0 ]; then
        hb_deadline_mono=$((now_mono + raw - now_wall))
      fi
    fi
    last_wall="$now_wall"
    last_mono="$now_mono"

    if [ "$good_start_done" -eq 0 ] && [ $((now_mono - shell_started_mono)) -ge "$GOOD_START_SECS" ]; then
      good_start_done=1
      if [ -x "$RUN_SCRIPTS_DIR/boot-count.sh" ]; then
        "$RUN_SCRIPTS_DIR/boot-count.sh" reset >> "$RUN_LOG_DIR/shell.log" 2>&1 || true
      fi
      RELAUNCH_COUNT=0
    fi

    if [ "$DAEMON_ENABLED" -eq 1 ]; then
      if [ -n "$RUELLED_PID" ]; then
        if ! process_alive "$RUELLED_PID"; then
          wait "$RUELLED_PID" 2>/dev/null
          dstatus="$?"
          RUELLED_PID=""
          echo "$(date) ruelled exited with status $dstatus" >> "$RUN_LOG_DIR/shell.log"
          # Strict radio-off: a sync may have had Wi-Fi powered when it died.
          if [ -x "$RUN_SCRIPTS_DIR/wifi-ctl.sh" ]; then
            "$RUN_SCRIPTS_DIR/wifi-ctl.sh" off >> "$RUN_LOG_DIR/wifi.log" 2>&1 || true
          fi
          rm -f "$SOCKET_PATH" 2>/dev/null || true
          if [ "$DAEMON_DEATHS" -gt 0 ] && [ $((now_mono - DAEMON_STARTED_MONO)) -ge "$DAEMON_STABLE_SECS" ]; then
            DAEMON_DEATHS=0
          fi
          DAEMON_DEATHS=$((DAEMON_DEATHS + 1))
          if [ "$DAEMON_RESTART_LIMIT" -gt 0 ] && [ "$DAEMON_DEATHS" -gt "$DAEMON_RESTART_LIMIT" ]; then
            echo "$(date) ruelled died $DAEMON_DEATHS times; reverting to stock Nickel" >> "$RUN_LOG_DIR/shell.log"
            revert_to_nickel "auto-reverted after $DAEMON_DEATHS ruelled crashes"
            stop_pid "$SHELL_PID" "$SHELL_STOP_TIMEOUT"
            SHELL_PID=""
            forced_revert=1
            break
          fi
          pause="$DAEMON_RESTART_PAUSE"
          backoff_i=1
          while [ "$backoff_i" -lt "$DAEMON_DEATHS" ] && [ "$pause" -lt "$DAEMON_MAX_PAUSE" ]; do
            pause=$((pause * 2))
            backoff_i=$((backoff_i + 1))
          done
          if [ "$pause" -gt "$DAEMON_MAX_PAUSE" ]; then
            pause="$DAEMON_MAX_PAUSE"
          fi
          DAEMON_RESTART_AT=$((now_mono + pause))
          DAEMON_RESTART_PENDING=1
          echo "$(date) restarting ruelled in ${pause}s" >> "$RUN_LOG_DIR/shell.log"
        fi
      elif [ "$DAEMON_RESTART_PENDING" -eq 1 ] && [ "$now_mono" -ge "$DAEMON_RESTART_AT" ]; then
        if start_daemon; then
          echo "$(date) ruelled restarted (pid $RUELLED_PID)" >> "$RUN_LOG_DIR/shell.log"
        else
          DAEMON_RESTART_PENDING=0
        fi
      fi
    fi

    if [ $((now_mono - last_watch_mono)) -ge "$WATCHDOG_INTERVAL" ]; then
      last_watch_mono="$now_mono"
      if [ "$hb_deadline_mono" -gt 0 ] && [ "$now_mono" -gt "$hb_deadline_mono" ]; then
        echo "$(date) watchdog: ruelle-shell unresponsive (deadline $raw, now $now_wall); killing" >> "$RUN_LOG_DIR/shell.log"
        kill -9 "$SHELL_PID" 2>/dev/null || true
        break
      fi
      trim_logs
      last_trim_mono="$now_mono"
    fi

    if [ $((now_mono - last_trim_mono)) -ge "$LOG_TRIM_INTERVAL" ]; then
      trim_logs
      last_trim_mono="$now_mono"
    fi
  done

  if [ "$forced_revert" -eq 1 ]; then
    break
  fi

  wait "$SHELL_PID" 2>/dev/null
  status="$?"
  echo "$(date) ruelle-shell exited with status $status" >> "$RUN_LOG_DIR/shell.log"
  trim_logs
  flush_logs_to_onboard
  if [ -f "$RELAUNCH_FILE" ]; then
    rm -f "$RELAUNCH_FILE" 2>/dev/null || true
    status=4
  fi

  # Clean exit (e.g. user tapped Return to Kobo Nickel)
  if [ "$status" -eq 0 ]; then
    if [ ! -f "$ENABLED_FILE" ] || [ -f "$REVERT_FILE" ]; then
      rm -f "$ENABLED_FILE" "$REVERT_FILE" 2>/dev/null || true
      break
    fi
    # Clean exit without revert requested -> count it in the crash loop guard.
    echo "$(date) ruelle-shell exited 0 without clearing enabled; counting as restart" >> "$RUN_LOG_DIR/shell.log"
    if ! record_crash_and_check; then
      break
    fi
    sleep "$CRASH_PAUSE"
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
      # shellcheck disable=SC2086
      $REBOOT_CMD
      # Only reached when the restart failed: make the storage writable for Nickel.
      unseal_onboard
    else
      echo "$(date) restart skipped: $ONBOARD_MOUNT is still busy; starting Nickel instead" >> "$RUN_LOG_DIR/shell.log"
      trim_logs
      flush_logs_to_onboard
    fi
    break
  fi

  # Relaunch requested (an in-app update installed new Ruelle files, #89):
  # stop services and start the new boot shim from storage, which stages the
  # new binaries and scripts. The Kobo itself does not restart, so the
  # storage partition stays mounted and is never left dirty.
  if [ "$status" -eq 4 ]; then
    RELAUNCH_COUNT=$((RELAUNCH_COUNT + 1))
    if [ "$RELAUNCH_COUNT" -gt "$RELAUNCH_LIMIT" ]; then
      echo "$(date) relaunch limit ($RELAUNCH_LIMIT) reached; reverting to stock Nickel" >> "$RUN_LOG_DIR/shell.log"
      revert_to_nickel "auto-reverted after relaunch loop ($RELAUNCH_COUNT requests)"
      break
    fi
    cleanup_daemon
    sync
    NEW_SHIM="$SCRIPTS_DIR/ruelle-boot.sh"
    if [ -f "$NEW_SHIM" ]; then
      echo "$(date) relaunching after an update" >> "$RUN_LOG_DIR/shell.log"
      trim_logs
      flush_logs_to_onboard
      export RUELLE_RELAUNCH_COUNT="$RELAUNCH_COUNT"
      exec /bin/sh "$NEW_SHIM"
    fi
    echo "$(date) relaunch shim missing; restarting daemon and shell" >> "$RUN_LOG_DIR/shell.log"
    trim_logs
    flush_logs_to_onboard
    if [ "$DAEMON_ENABLED" -eq 1 ]; then
      DAEMON_DEATHS=0
      DAEMON_RESTART_PENDING=0
      start_daemon || true
    fi
    continue
  fi

  # Non-zero exit -> evaluate crash-loop guard
  if ! record_crash_and_check; then
    break
  fi
  sleep "$CRASH_PAUSE"
done

cleanup_daemon
reset_nickel_events
# Returning 0 lets /etc/init.d/rcS continue seamlessly into stock Kobo Nickel
exit 0
