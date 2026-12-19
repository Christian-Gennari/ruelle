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
#      switched off, the stale socket is removed, and ruelled restarts after a
#      pause that grows to a minute. The shell stays open.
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
WATCHDOG_INTERVAL="${RUELLE_WATCHDOG_INTERVAL:-30}"
GOOD_START_SECS="${RUELLE_GOOD_START_SECS:-20}"
STARTUP_GRACE="${RUELLE_STARTUP_GRACE:-180}"
CLOCK_JUMP_SLACK="${RUELLE_CLOCK_JUMP_SLACK:-5}"
CLOCK_GRACE="${RUELLE_CLOCK_GRACE:-60}"
DAEMON_STOP_TIMEOUT="${RUELLE_DAEMON_STOP_TIMEOUT:-10}"
DAEMON_KILL_TIMEOUT="${RUELLE_DAEMON_KILL_TIMEOUT:-2}"
SHELL_STOP_TIMEOUT="${RUELLE_SHELL_STOP_TIMEOUT:-2}"
DAEMON_RESTART_PAUSE="${RUELLE_DAEMON_RESTART_PAUSE:-1}"
DAEMON_MAX_PAUSE="${RUELLE_DAEMON_RESTART_MAX_PAUSE:-60}"
DAEMON_STABLE_SECS="${RUELLE_DAEMON_STABLE_SECS:-60}"
RELAUNCH_LIMIT="${RUELLE_RELAUNCH_LIMIT:-3}"
LOG_MAX_BYTES="${RUELLE_LOG_MAX_BYTES:-262144}"
LOG_TRIM_INTERVAL="${RUELLE_LOG_TRIM_INTERVAL:-600}"
REBOOT_CMD="${RUELLE_REBOOT_CMD:-reboot -f}"
NICKEL_FIFO="${RUELLE_NICKEL_FIFO:-/tmp/nickel-hardware-status}"
# A deploy creates this file, then ends ruelle-shell: start the new files.
RELAUNCH_FILE="${RUELLE_RELAUNCH_FILE:-/tmp/ruelle-relaunch}"
# Carried across exec of a freshly installed shim to bound relaunch loops.
RELAUNCH_COUNT="${RUELLE_RELAUNCH_COUNT:-0}"
UPDATE_DIR="${RUELLE_UPDATE_DIR:-$RUELLE_DIR/update}"
ROLLBACK_DIR="$UPDATE_DIR/rollback"
ETC_DIR="${RUELLE_ETC_DIR:-/etc}"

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

# Sets NOW_MONO to the seconds since boot, which a clock change cannot move.
NOW_MONO=0
read_mono() {
  _up=""
  read -r _up _ < /proc/uptime 2>/dev/null || true
  case "$_up" in
    ''|*[!0-9.]*) NOW_MONO="$(date +%s)" ;;
    *) NOW_MONO="${_up%%.*}" ;;
  esac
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

# A new shell that runs long enough is healthy: drop the pending update backup.
commit_pending_update() {
  [ -f "$ROLLBACK_DIR/installed" ] || return 0
  rm -f "$ROLLBACK_DIR/prepared" 2>/dev/null || true
  rm -f "$ROLLBACK_DIR/installed" 2>/dev/null || true
  sync 2>/dev/null || true
  rm -rf "$ROLLBACK_DIR" 2>/dev/null || true
  sync 2>/dev/null || true
  return 0
}

# Restore the files of the previous version if the new one keeps crashing at
# start. The backups stay until every copy succeeded, so a power loss repeats.
rollback_pending_update() {
  [ -f "$ROLLBACK_DIR/installed" ] || return 1
  [ -f "$ROLLBACK_DIR/files" ] || return 1
  _rb_ok=1
  while IFS= read -r _rb_entry; do
    [ -n "$_rb_entry" ] || continue
    _rb_kind="${_rb_entry%%/*}"
    _rb_rel="${_rb_entry#*/}"
    case "$_rb_kind" in
      data|etc) ;;
      *) continue ;;
    esac
    case "$_rb_rel" in
      ''|/*|..|../*|*/..|*/../*) continue ;;
    esac
    case "$_rb_kind" in
      data)
        _rb_live="$RUELLE_DIR/$_rb_rel"
        _rb_mode=0755
        ;;
      etc)
        _rb_live="$ETC_DIR/$_rb_rel"
        _rb_mode=0644
        ;;
    esac
    _rb_backup="$ROLLBACK_DIR/$_rb_kind/$_rb_rel"
    if [ -f "$_rb_backup" ]; then
      _rb_parent="${_rb_live%/*}"
      [ -d "$_rb_parent" ] || mkdir -p "$_rb_parent" 2>/dev/null || true
      # Replace by rename: this shim is one of the files, and sh still reads
      # it. With no space for a second copy, write in place.
      if ! { cp -f "$_rb_backup" "$_rb_live.rb" 2>/dev/null \
        && mv -f "$_rb_live.rb" "$_rb_live" 2>/dev/null; }; then
        rm -f "$_rb_live.rb" 2>/dev/null || true
        if ! cp -f "$_rb_backup" "$_rb_live" 2>/dev/null; then
          _rb_ok=0
          break
        fi
      fi
      chmod "$_rb_mode" "$_rb_live" 2>/dev/null || true
    else
      rm -f "$_rb_live" 2>/dev/null || true
    fi
  done < "$ROLLBACK_DIR/files"
  if [ "$_rb_ok" -ne 1 ]; then
    return 1
  fi
  sync 2>/dev/null || true
  rm -f "$ROLLBACK_DIR/prepared" 2>/dev/null || true
  rm -f "$ROLLBACK_DIR/installed" 2>/dev/null || true
  sync 2>/dev/null || true
  rm -rf "$ROLLBACK_DIR" 2>/dev/null || true
  sync 2>/dev/null || true
  return 0
}

relaunch_previous_ruelle() {
  cleanup_daemon
  sync
  _rp_shim="$SCRIPTS_DIR/ruelle-boot.sh"
  if [ -f "$_rp_shim" ]; then
    echo "$(date) starting the previous Ruelle after update rollback" >> "$RUN_LOG_DIR/shell.log"
    trim_logs
    flush_logs_to_onboard
    export RUELLE_RELAUNCH_COUNT=0
    exec /bin/sh "$_rp_shim"
  fi
  return 1
}

# Persist only the small crash-log write, not unrelated log traffic.
sync_file() {
  sync "$1" 2>/dev/null || sync 2>/dev/null || true
}

SHELL_PID=""
WATCH_PID=""
DAEMON_PID="" # run_daemon, not ruelled itself
MEM_LOADED=0
MEM_CRASH_MONO=""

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
  _sp_waited=0
  while process_alive "$_sp_pid" && [ "$_sp_waited" -lt "$_sp_limit" ]; do
    # Again each round: a child that has only just been forked still has the
    # traps of this shell and loses the signal.
    kill "$_sp_pid" 2>/dev/null || true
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

# Sleep that a trapped signal ends at once. The trap must stop "$!".
nap() {
  sleep "$1" &
  wait "$!"
}

# Background job: runs ruelled and starts it again when it dies. TERM stops
# both. The pause grows to DAEMON_MAX_PAUSE; reading works without ruelled, so
# it never gives up and never takes the open book away.
run_daemon() {
  trap 'trap "" TERM; stop_pid "$!" "$DAEMON_STOP_TIMEOUT"; exit 0' TERM
  trap - INT HUP
  _rd_pause="$DAEMON_RESTART_PAUSE"
  while :; do
    # A socket left by a dead ruelled would block the new one.
    rm -f "$SOCKET_PATH" 2>/dev/null || true
    read_mono
    _rd_started="$NOW_MONO"
    "$RUN_BIN_DIR/ruelled" \
      --data-dir "$RUELLE_DIR" \
      --books-dir "$BOOKS_DIR" \
      --socket "$SOCKET_PATH" \
      --wifi-script "$RUN_SCRIPTS_DIR/wifi-ctl.sh" \
      >> "$RUN_LOG_DIR/ruelled.log" 2>&1 &
    wait "$!"
    _rd_status="$?"
    # A sync may have had Wi-Fi on when ruelled died.
    wifi_off
    read_mono
    if [ $((NOW_MONO - _rd_started)) -ge "$DAEMON_STABLE_SECS" ]; then
      _rd_pause="$DAEMON_RESTART_PAUSE"
    fi
    echo "$(date) ruelled exited with status $_rd_status; restarting ruelled in ${_rd_pause}s" >> "$RUN_LOG_DIR/shell.log"
    nap "$_rd_pause"
    _rd_pause=$((_rd_pause * 2))
    [ "$_rd_pause" -le "$DAEMON_MAX_PAUSE" ] || _rd_pause="$DAEMON_MAX_PAUSE"
  done
}

start_daemon() {
  [ -x "$RUN_BIN_DIR/ruelled" ] || return 0
  run_daemon &
  DAEMON_PID="$!"
}

wifi_off() {
  if [ -x "$RUN_SCRIPTS_DIR/wifi-ctl.sh" ]; then
    "$RUN_SCRIPTS_DIR/wifi-ctl.sh" off >> "$RUN_LOG_DIR/wifi.log" 2>&1 || true
  fi
}

cleanup_daemon() {
  if [ -n "$DAEMON_PID" ]; then
    # run_daemon limits its own wait; the rest is room for a Wi-Fi stop.
    stop_pid "$DAEMON_PID" $((DAEMON_STOP_TIMEOUT + DAEMON_KILL_TIMEOUT + 30))
    DAEMON_PID=""
  fi
  rm -f "$SOCKET_PATH" 2>/dev/null || true
  wifi_off
  trim_logs
  flush_logs_to_onboard
}

# Background job: kills a shell that stopped responding, confirms a good start
# and trims the logs. ruelle-shell keeps HEARTBEAT_FILE set to the Unix time
# until which it promises to be alive (raised before sleep). That deadline is
# kept in seconds since boot, so setting the clock cannot expire it.
watch_shell() {
  trap 'trap "" TERM; stop_pid "$!" 2; exit 0' TERM
  trap - INT HUP
  _ws_pid="$1"
  _ws_raw_prev="$2"
  read_mono
  _ws_started="$NOW_MONO"
  _ws_last_mono="$NOW_MONO"
  _ws_last_trim="$NOW_MONO"
  _ws_last_wall="$(date +%s)"
  _ws_deadline=$((NOW_MONO + STARTUP_GRACE))
  _ws_good=0
  _ws_nap="$WATCHDOG_INTERVAL"
  [ "$_ws_nap" -le "$GOOD_START_SECS" ] || _ws_nap="$GOOD_START_SECS"
  while :; do
    nap "$_ws_nap"
    process_alive "$_ws_pid" || exit 0
    read_mono
    _ws_wall="$(date +%s)"
    _ws_mono_step=$((NOW_MONO - _ws_last_mono))
    _ws_drift=$((_ws_wall - _ws_last_wall - _ws_mono_step))
    _ws_last_mono="$NOW_MONO"
    _ws_last_wall="$_ws_wall"

    # A start counts as good once the shell has run for a while. Nickel does
    # the same; without it the Kobo offers to erase itself after 5 starts.
    if [ "$_ws_good" -eq 0 ] && [ $((NOW_MONO - _ws_started)) -ge "$GOOD_START_SECS" ]; then
      _ws_good=1
      _ws_nap="$WATCHDOG_INTERVAL"
      if [ -x "$RUN_SCRIPTS_DIR/boot-count.sh" ]; then
        "$RUN_SCRIPTS_DIR/boot-count.sh" reset >> "$RUN_LOG_DIR/shell.log" 2>&1 || true
      fi
      commit_pending_update
    fi

    _ws_raw=0
    read -r _ws_raw < "$HEARTBEAT_FILE" 2>/dev/null || true
    case "$_ws_raw" in ''|*[!0-9]*) _ws_raw=0 ;; esac
    if [ "$_ws_raw" -gt 0 ] && [ "$_ws_raw" != "$_ws_raw_prev" ]; then
      _ws_raw_prev="$_ws_raw"
      if [ "$_ws_drift" -gt "$CLOCK_JUMP_SLACK" ] || [ "$_ws_drift" -lt "-$CLOCK_JUMP_SLACK" ]; then
        # Written before or after the clock change: unknown. Wait for the next
        # one, and never shorten the present promise.
        _ws_grace=$((NOW_MONO + CLOCK_GRACE))
        [ "$_ws_deadline" -ge "$_ws_grace" ] || _ws_deadline="$_ws_grace"
      else
        _ws_deadline=$((NOW_MONO + _ws_raw - _ws_wall))
      fi
    fi

    # A step much longer than the nap means the Kobo slept: give the shell one
    # round to write again.
    if [ "$_ws_mono_step" -le $((WATCHDOG_INTERVAL * 3)) ] && [ "$NOW_MONO" -gt "$_ws_deadline" ]; then
      echo "$(date) watchdog: ruelle-shell unresponsive (deadline $_ws_raw, now $_ws_wall); killing" >> "$RUN_LOG_DIR/shell.log"
      kill -9 "$_ws_pid" 2>/dev/null || true
      exit 0
    fi

    if [ $((NOW_MONO - _ws_last_trim)) -ge "$LOG_TRIM_INTERVAL" ]; then
      _ws_last_trim="$NOW_MONO"
      trim_logs
    fi
  done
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
  read_mono
  # The offset keeps crashes from before this boot above zero.
  _rc_now_mono=$((NOW_MONO + CRASH_WINDOW))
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
    # A pending in-app update gets one rollback to the previous version before
    # falling back to stock Nickel.
    if [ -f "$ROLLBACK_DIR/installed" ] && rollback_pending_update; then
      rm -f "$CRASH_LOG" 2>/dev/null || true
      MEM_LOADED=0
      MEM_CRASH_MONO=""
      echo "$(date) rolled back the last update after $_rc_count failed starts" >> "$RUN_LOG_DIR/shell.log" 2>/dev/null || true
      trim_logs
      flush_logs_to_onboard
      sync 2>/dev/null || true
      return 2
    fi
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

stop_watch() {
  [ -n "$WATCH_PID" ] || return 0
  stop_pid "$WATCH_PID" 10
  WATCH_PID=""
}

# shellcheck disable=SC2317 # invoked through the trap below
on_signal() {
  trap '' TERM INT HUP
  echo "$(date) boot shim interrupted; stopping services" >> "$RUN_LOG_DIR/shell.log" 2>/dev/null || true
  if [ -n "${SHELL_PID:-}" ]; then
    stop_pid "$SHELL_PID" "$SHELL_STOP_TIMEOUT"
    SHELL_PID=""
  fi
  stop_watch
  cleanup_daemon
  reset_nickel_events
  exit 0
}
trap on_signal TERM INT HUP

# 2. Enforce strict radio-off at boot
wifi_off

# Optional non-destructive developer HIL agent (inert unless .ruelle-dev/enabled exists)
if [ -f /mnt/onboard/.ruelle-dev/enabled ] && [ -x /mnt/onboard/.ruelle-dev/start-dev-agent.sh ]; then
  cp -f /mnt/onboard/.ruelle-dev/start-dev-agent.sh /tmp/ruelle-start-dev-agent.sh 2>/dev/null || true
  chmod 0755 /tmp/ruelle-start-dev-agent.sh 2>/dev/null || true
  /bin/sh /tmp/ruelle-start-dev-agent.sh >/dev/null 2>&1 &
fi

# 3. Start ruelled (sole owner of network I/O, Wi-Fi gate, USB handoff)
start_daemon

# 4. Supervise ruelle-shell in kiosk loop. Nothing here polls: an idle Kobo
# only wakes for the watchdog.
while [ -f "$ENABLED_FILE" ] && [ ! -f "$REVERT_FILE" ]; do
  if [ ! -x "$RUN_BIN_DIR/ruelle-shell" ]; then
    if [ -f "$ROLLBACK_DIR/installed" ] && rollback_pending_update; then
      relaunch_previous_ruelle || {
        revert_to_nickel "previous Ruelle missing after update rollback"
        break
      }
    fi
    revert_to_nickel "ruelle-shell missing; reverting to stock Nickel"
    break
  fi

  # Startup deadline until the shell writes its own heartbeat.
  start_deadline=$(( $(date +%s) + STARTUP_GRACE ))
  echo "$start_deadline" > "$HEARTBEAT_FILE" 2>/dev/null || true
  read_mono
  shell_started="$NOW_MONO"
  "$RUN_BIN_DIR/ruelle-shell" --kobo >> "$RUN_LOG_DIR/shell.log" 2>&1 &
  SHELL_PID="$!"
  watch_shell "$SHELL_PID" "$start_deadline" &
  WATCH_PID="$!"
  wait "$SHELL_PID" 2>/dev/null
  status="$?"
  SHELL_PID=""
  stop_watch
  read_mono
  if [ $((NOW_MONO - shell_started)) -ge "$GOOD_START_SECS" ]; then
    RELAUNCH_COUNT=0
  fi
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
      commit_pending_update
      rm -f "$ENABLED_FILE" "$REVERT_FILE" 2>/dev/null || true
      break
    fi
    # Clean exit without revert requested -> count it in the crash loop guard.
    echo "$(date) ruelle-shell exited 0 without clearing enabled; counting as restart" >> "$RUN_LOG_DIR/shell.log"
    record_crash_and_check
    crash_rc=$?
    if [ "$crash_rc" -eq 2 ]; then
      relaunch_previous_ruelle || {
        revert_to_nickel "previous Ruelle missing after update rollback"
        break
      }
    fi
    if [ "$crash_rc" -ne 0 ]; then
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
    start_daemon
    continue
  fi

  # Non-zero exit -> evaluate crash-loop guard
  record_crash_and_check
  crash_rc=$?
  if [ "$crash_rc" -eq 2 ]; then
    relaunch_previous_ruelle || {
      revert_to_nickel "previous Ruelle missing after update rollback"
      break
    }
  fi
  if [ "$crash_rc" -ne 0 ]; then
    break
  fi
  sleep "$CRASH_PAUSE"
done

cleanup_daemon
reset_nickel_events
# Returning 0 lets /etc/init.d/rcS continue seamlessly into stock Kobo Nickel
exit 0
