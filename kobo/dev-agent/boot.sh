#!/bin/sh
# Ruelle dev agent boot trigger, started by /etc/udev/rules.d/98-ruelle-dev.rules.
# Detaches at once, so it can never delay or stop the start of Nickel.
#
# Uninstall over USB: delete the .ruelle-dev folder (or only .ruelle-dev/enabled)
# and restart the Kobo. This script then removes itself and its udev rule.

if [ "${1:-}" != "run" ]; then
  if command -v setsid >/dev/null 2>&1; then
    setsid /bin/sh "$0" run </dev/null >/dev/null 2>&1 &
  else
    /bin/sh "$0" run </dev/null >/dev/null 2>&1 &
  fi
  exit 0
fi

# /tmp is empty after every restart, so this directory is a once-per-boot lock.
mkdir /tmp/ruelle-dev-boot.lock 2>/dev/null || exit 0

waited=0
while ! grep -q " /mnt/onboard " /proc/mounts; do
  [ "$waited" -ge 120 ] && exit 0
  sleep 1
  waited=$((waited + 1))
done

if [ -f /mnt/onboard/.ruelle-dev/enabled ]; then
  # Run a copy: an open file on /mnt/onboard would block USB storage mode.
  cp -f /mnt/onboard/.ruelle-dev/start-dev-agent.sh /tmp/ruelle-start-dev-agent.sh || exit 0
  cd /
  exec /bin/sh /tmp/ruelle-start-dev-agent.sh
fi

rm -f /etc/udev/rules.d/98-ruelle-dev.rules /usr/local/ruelle-dev/boot.sh
rmdir /usr/local/ruelle-dev 2>/dev/null
sync
