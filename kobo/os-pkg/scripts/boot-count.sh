#!/bin/sh
# The stock start script (rcS) counts every start in the first sector of the
# internal storage. Nickel sets the count back when it runs. After 5 starts
# without that, the next start shows a warning triangle and a button that
# erases the Kobo. Ruelle runs instead of Nickel, so it must do the same.
#
#   boot-count.sh show    prints the count, or "unknown"
#   boot-count.sh reset   sets it to 0
#
# Layout, from /usr/local/Kobo/pickel-mtk: 4 check bytes at offset 307, then the
# count. "reset" writes only the 5 bytes that pickel writes for count 0, and
# only when the sector holds one of pickel's own values.
set -u
DEV="${RUELLE_BOOT_COUNT_DEV:-/dev/mmcblk0}"
OFFSET=307

bytes() { dd if="$DEV" bs=1 skip="$1" count="$2" 2>/dev/null | od -An -tx1 | tr -d ' \n'; }

count() {
  [ "$(bytes 510 2)" = 55aa ] || { echo unknown; return; }
  case "$(bytes $OFFSET 5)" in
    8def02d200) echo 0 ;;
    1bdf05a501) echo 1 ;;
    a18e0c3c02) echo 2 ;;
    37be0b4b03) echo 3 ;;
    50524f4404) echo 4 ;;
    *) echo unknown ;;
  esac
}

case "${1:-}" in
  show) count ;;
  reset)
    # Firmware 5 keeps the count elsewhere and has its own tool.
    if command -v bootcount-ctl >/dev/null 2>&1; then
      bootcount-ctl reset
      exit
    fi
    old="$(count)"
    case "$old" in
      0) exit 0 ;;
      unknown) echo "boot count: format not recognised, not changed" >&2; exit 1 ;;
    esac
    printf '\215\357\002\322\000' | dd of="$DEV" bs=1 seek=$OFFSET conv=notrunc 2>/dev/null
    sync
    [ "$(count)" = 0 ] || { echo "boot count: reset failed" >&2; exit 1; }
    echo "boot count: $old -> 0"
    ;;
  *) echo "usage: boot-count.sh show|reset" >&2; exit 2 ;;
esac
