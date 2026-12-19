#!/bin/sh
# Restarts the Kobo only after /mnt/onboard is unmounted. A Kobo that finds a
# dirty or damaged /mnt/onboard at boot can format it (issues #84 and #90).
# Run it detached: it ends Ruelle or Nickel, and the SSH session with them.
set -u
cd /

# Stop the Ruelle boot script first, or it starts Ruelle or Nickel again.
IN_RUELLE=0
for p in /proc/[0-9]*; do
  if tr '\0' ' ' <"$p/cmdline" 2>/dev/null | grep -q "^/bin/sh /tmp/ruelle-boot.sh"; then
    kill -STOP "${p#/proc/}" 2>/dev/null
    IN_RUELLE=1
  fi
done
killall ruelle-shell ruelled hindenburg sickel nickel fontickel adobehost 2>/dev/null

tries=0
while grep -q " /mnt/onboard " /proc/mounts; do
  sync
  umount /mnt/onboard 2>/dev/null && continue
  tries=$((tries + 1))
  if [ "$tries" -ge 15 ]; then
    echo "/mnt/onboard is busy; not restarting:" >&2
    fuser -m /mnt/onboard >&2
    exit 1
  fi
  [ "$tries" -eq 8 ] && killall -9 ruelle-shell ruelled nickel sickel fontickel adobehost 2>/dev/null
  sleep 1
done
sync
# init ignores a normal reboot while rcS still runs the Ruelle boot script.
if [ "$IN_RUELLE" -eq 1 ]; then reboot -f; else reboot; fi
