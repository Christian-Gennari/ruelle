#!/bin/sh
# Idempotent, reversible installer for Ruelle OS kiosk takeover.
# Inserts a single guarded line before Kobo's stock Nickel launch in /etc/init.d/rcS.
# Never modifies bootloader, kernel, or partitions. Unknown Kobo models stay in Nickel.

set -eu

RCS="${RUELLE_RCS_PATH:-/etc/init.d/rcS}"
RUELLE_DIR="${RUELLE_DIR:-/mnt/onboard/.adds/ruelle}"
BOOT_SCRIPT="$RUELLE_DIR/scripts/ruelle-boot.sh"
VERSION_FILE="${RUELLE_KOBO_VERSION_FILE:-/mnt/onboard/.kobo/version}"
CONFIG_FILE="${RUELLE_KOBO_CONFIG_FILE:-/bin/kobo_config.sh}"
BACKUP="${RCS}.ruelle.bak"
HOOK="[ -x '$BOOT_SCRIPT' ] && '$BOOT_SCRIPT' || true"

[ -f "$RCS" ] || exit 0

# Only the models listed in kobo/os-pkg/README.md are supported.
# Returns 0 for a supported model, 1 for a model that is known and not
# supported, and 2 when the model cannot be read. udev can run this script
# before /mnt/onboard is mounted, so "cannot be read" is not "unsupported".
model_state() {
  if [ -r "$VERSION_FILE" ]; then
    last="$(tr -d '\r' < "$VERSION_FILE" | awk -F, 'NF { print $NF }' | tail -n 1 | tr -d '[:space:]')"
    digits="${last##*-}"
    case "$digits" in
      ''|*[!0-9]*) ;;
      *)
        while [ "${digits#0}" != "$digits" ]; do digits="${digits#0}"; done
        case "$digits" in
          376|377|384|389|390|391|393|395) return 0 ;;
          *) return 1 ;;
        esac
        ;;
    esac
  fi
  if [ -r "$CONFIG_FILE" ]; then
    name="$(awk '
      /^[[:space:]]*PRODUCT=/ {
        sub(/^[[:space:]]*PRODUCT=/, "")
        gsub(/["\047]/, "")
        sub(/[[:space:]]+$/, "")
        print
        exit
      }
      /^[[:space:]]*echo[[:space:]]/ {
        sub(/^[[:space:]]*echo[[:space:]]+/, "")
        gsub(/["\047]/, "")
        sub(/[[:space:]]+$/, "")
        print
        exit
      }
    ' "$CONFIG_FILE" | tr '[:upper:]' '[:lower:]')"
    case "$name" in
      spabw|spakobobw|spatolinobw|spabwtpv|spacolour|spacolor|monza|nova|storm|frost|condor) return 0 ;;
      alyssum|daylight|snow|luna|cadmus|goldfinch|europa|io) return 1 ;;
    esac
  fi
  return 2
}

TMP_RCS="${RCS}.ruelle.tmp.$$"
TMP_BAK="${BACKUP}.tmp.$$"
cleanup() {
  rm -f "$TMP_RCS" "$TMP_BAK" 2>/dev/null || true
}
trap cleanup EXIT HUP INT TERM

MODEL=0
model_state || MODEL=$?

# An unknown model changes nothing: no new hook, and an installed one stays.
[ "$MODEL" -ne 2 ] || exit 0

if [ "$MODEL" -eq 1 ]; then
  # An older release installed the hook on every model. Remove Ruelle's hook
  # lines so an unsupported model stays in stock Nickel.
  if grep -Fq "ruelle-boot.sh" "$RCS"; then
    awk '
      /Ruelle OS kiosk takeover hook/ { next }
      index($0, "ruelle-boot.sh") { next }
      { print }
    ' "$RCS" > "$TMP_RCS"
    if [ -s "$TMP_RCS" ] \
      && ! grep -Fq "ruelle-boot.sh" "$TMP_RCS" \
      && { ! grep -q "/usr/local/Kobo/nickel" "$RCS" || grep -Fq "/usr/local/Kobo/nickel" "$TMP_RCS"; } \
      && sh -n "$TMP_RCS" 2>/dev/null; then
      chmod 0755 "$TMP_RCS"
      mv -f "$TMP_RCS" "$RCS"
      sync
    fi
  fi
  exit 0
fi

validate_tmp_rcs() {
  [ -s "$TMP_RCS" ] || return 1
  grep -Fq "ruelle-boot.sh" "$TMP_RCS" || return 1
  grep -Fxq "$HOOK" "$TMP_RCS" || return 1
  if grep -q "/usr/local/Kobo/nickel" "$RCS"; then
    grep -Fq "/usr/local/Kobo/nickel" "$TMP_RCS" || return 1
  fi
  sh -n "$TMP_RCS" 2>/dev/null || return 1
  chmod 0755 "$TMP_RCS"
}

if grep -Fq "ruelle-boot.sh" "$RCS"; then
  if grep -Fxq "$HOOK" "$RCS"; then
    exit 0
  fi
  # Upgrade an older hook line (from an earlier release) in place, keeping
  # the stock backup and the single hook position.
  awk -v hook="$HOOK" '
    index($0, "ruelle-boot.sh") {
      if (!done) {
        print hook
        done = 1
      }
      next
    }
    { print }
  ' "$RCS" > "$TMP_RCS"
  validate_tmp_rcs || exit 1
  mv -f "$TMP_RCS" "$RCS"
  sync
  exit 0
fi

# Only patch when the boot files are present and the shim parses. A partly
# extracted package then leaves stock Nickel untouched.
[ -s "$BOOT_SCRIPT" ] || exit 0
[ -s "$RUELLE_DIR/bin/ruelle-shell" ] || exit 0
[ -s "$RUELLE_DIR/bin/ruelled" ] || exit 0
sh -n "$BOOT_SCRIPT" 2>/dev/null || exit 0

if grep -q "/usr/local/Kobo/nickel" "$RCS"; then
  awk -v hook="$HOOK" '
    !inserted && /\/usr\/local\/Kobo\/nickel/ {
      print "# Ruelle OS kiosk takeover hook (reversible via /mnt/onboard/.adds/ruelle/enabled)"
      print hook
      inserted = 1
    }
    { print }
  ' "$RCS" > "$TMP_RCS"
else
  cat "$RCS" > "$TMP_RCS"
  printf '\n# Ruelle OS kiosk takeover hook (reversible via /mnt/onboard/.adds/ruelle/enabled)\n%s\n' "$HOOK" >> "$TMP_RCS"
fi

# Disk-full or a failed write must never replace rcS with a partial file.
validate_tmp_rcs || exit 1

# Keep a complete backup of the stock script; replace an old truncated one.
cp -p "$RCS" "$TMP_BAK"
cmp -s "$RCS" "$TMP_BAK" || exit 1
sync
mv -f "$TMP_BAK" "$BACKUP"
sync

mv -f "$TMP_RCS" "$RCS"
sync
