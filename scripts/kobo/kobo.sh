#!/usr/bin/env bash
# Small Kobo commands for development.
#   kobo.sh info                 model, firmware, kernel, Wi-Fi chip, USB state
#   kobo.sh ruelle | nickel      start (or restart into) Ruelle or Nickel
#   kobo.sh reboot               restart the Kobo after a clean unmount
#   kobo.sh tap X Y | swipe X1 Y1 X2 Y2 | key NAME
#   kobo.sh sh [command...]      shell on the Kobo, or one command
#   kobo.sh smoke                deploy, tap and turn a page, with screenshots
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
HERE="$REPO_ROOT/scripts/kobo"
RUELLE=/mnt/onboard/.adds/ruelle

boot_id() { kobo_ssh 'cat /proc/sys/kernel/random/boot_id'; }

# Restarts, then waits until the Kobo answers with a new boot ID.
restart() {
    local old new end=$((SECONDS + 90))
    # At 4, the next start shows the factory-reset screen (see boot-count.sh).
    if ! kobo_ssh 'sh -s reset' < "$REPO_ROOT/kobo/os-pkg/scripts/boot-count.sh"; then
        echo "error: cannot reset the start counter of the Kobo; not restarting" >&2
        return 1
    fi
    old="$(boot_id)"
    kobo_ssh 'cp -f /mnt/onboard/.ruelle-dev/bin/safe-reboot.sh /tmp/safe-reboot.sh &&
        { setsid /bin/sh /tmp/safe-reboot.sh </dev/null >/tmp/safe-reboot.log 2>&1 & }'
    sleep 12
    while ((SECONDS < end)); do
        KOBO=""
        if find_kobo && new="$(boot_id)"; then
            if [[ "$new" != "$old" ]]; then
                echo "Kobo restarted and answers on $KOBO."
                return 0
            fi
            kobo_ssh 'cat /tmp/safe-reboot.log' | grep . && return 1
        fi
        sleep 2
    done
    echo "error: the Kobo did not restart and answer in 90 seconds" >&2
    return 1
}

cmd="${1:-help}"
shift || true
case "$cmd" in
    info)
        need_kobo
        kobo_ssh 'ruelle-hil-tool info
            echo "version:  $(cat /mnt/onboard/.kobo/version)"
            echo "kernel:   $(uname -rv)"
            echo "soc:      $(sed -n "s/^Hardware.*: //p" /proc/cpuinfo)"
            for p in $(pidof nickel ruelle-shell); do
                tr "\0" "\n" </proc/$p/environ | grep -E "^(PLATFORM|PRODUCT|WIFI_MODULE|INTERFACE)="
                break
            done
            echo "modules:  $(cut -d" " -f1 /proc/modules | tr "\n" " ")"
            echo "drivers:  $(find /drivers -name "*.ko" | tr "\n" " ")"
            echo "usb net:  $(usbnet.sh status)"
            echo "wlan0:    $(ifconfig wlan0 2>/dev/null | sed -n "s/.*inet addr:\([0-9.]*\).*/\1/p")"
            pidof nickel >/dev/null && echo "running:  Nickel"
            pidof ruelle-shell >/dev/null && echo "running:  Ruelle"; true'
        ;;
    ruelle)
        need_kobo
        # A relaunch needs no restart when the boot script supports it.
        if kobo_ssh "pidof ruelle-shell >/dev/null && grep -q ruelle-relaunch /tmp/ruelle-boot.sh"; then
            kobo_ssh 'touch /tmp/ruelle-relaunch; killall ruelle-shell'
            echo "Relaunched Ruelle."
        else
            kobo_ssh "rm -f $RUELLE/revert; echo 1 > $RUELLE/enabled; sync"
            restart
        fi
        ;;
    nickel)
        need_kobo
        kobo_ssh "rm -f $RUELLE/enabled; sync"
        restart
        ;;
    reboot) need_kobo; restart ;;
    tap | swipe | key)
        need_kobo
        kobo_ssh "ruelle-hil-tool $cmd $*"
        ;;
    sh) need_kobo; kobo_ssh "$@" ;;
    smoke)
        "$HERE/deploy.sh"
        sleep 4
        "$HERE/screenshot.sh" "$REPO_ROOT/out/kobo/01-boot.png"
        "$HERE/kobo.sh" tap 800 700
        sleep 2
        "$HERE/screenshot.sh" "$REPO_ROOT/out/kobo/02-after-tap.png"
        "$HERE/kobo.sh" key page-next
        sleep 2
        "$HERE/screenshot.sh" "$REPO_ROOT/out/kobo/03-next-page.png"
        ;;
    *) sed -n '2,9s/^# \{0,1\}//p' "$0" ;;
esac
