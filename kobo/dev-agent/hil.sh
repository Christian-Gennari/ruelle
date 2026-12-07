#!/usr/bin/env bash
# Host-side Hardware-in-the-Loop (HIL) controller for a physical Kobo device.
# Reads gitignored .ruelle-device.env in the repo root.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ENV_FILE="$REPO_ROOT/.ruelle-device.env"

if [[ ! -f "$ENV_FILE" ]]; then
    echo "error: missing $ENV_FILE (copy .ruelle-device.env.example and set KOBO_HOST)" >&2
    exit 1
fi
# shellcheck source=/dev/null
source "$ENV_FILE"

KOBO_HOST="${KOBO_HOST:?KOBO_HOST must be set in .ruelle-device.env}"
KOBO_PORT="${KOBO_PORT:-2222}"
KOBO_USER="${KOBO_USER:-root}"
SSH_OPTS=(-p "$KOBO_PORT" -o StrictHostKeyChecking=accept-new -o ConnectTimeout=8)
SCP_OPTS=(-P "$KOBO_PORT" -o StrictHostKeyChecking=accept-new -o ConnectTimeout=8)
if [[ -n "${KOBO_SSH_KEY:-}" ]]; then
    SSH_OPTS+=(-i "$KOBO_SSH_KEY")
    SCP_OPTS+=(-i "$KOBO_SSH_KEY")
fi

kobo_ssh() { ssh "${SSH_OPTS[@]}" "${KOBO_USER}@${KOBO_HOST}" "$@"; }
kobo_scp() { scp "${SCP_OPTS[@]}" "$@"; }

CMD="${1:-help}"
shift || true

case "$CMD" in
    info)
        kobo_ssh "/mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool info"
        ;;
    deploy)
        "$REPO_ROOT/dev/run.sh" cargo build --release --target arm-unknown-linux-gnueabihf \
            -p ruelle-shell -p ruelled -p ruelle-hil-tool
        kobo_ssh "mkdir -p /mnt/onboard/.adds/ruelle/bin /mnt/onboard/.adds/ruelle/fonts /mnt/onboard/.ruelle-dev/bin"
        kobo_ssh "killall ruelle-shell ruelled 2>/dev/null || true"
        kobo_scp \
            "$REPO_ROOT/target/arm-unknown-linux-gnueabihf/release/ruelle-shell" \
            "$REPO_ROOT/target/arm-unknown-linux-gnueabihf/release/ruelled" \
            "${KOBO_USER}@${KOBO_HOST}:/mnt/onboard/.adds/ruelle/bin/"
        kobo_scp \
            "$REPO_ROOT/target/arm-unknown-linux-gnueabihf/release/ruelle-hil-tool" \
            "${KOBO_USER}@${KOBO_HOST}:/mnt/onboard/.ruelle-dev/bin/"
        kobo_ssh "chmod 755 /mnt/onboard/.adds/ruelle/bin/* /mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool"
        kobo_ssh "nohup /mnt/onboard/.adds/ruelle/bin/ruelled >/tmp/ruelled.log 2>&1 </dev/null &"
        kobo_ssh "nohup /mnt/onboard/.adds/ruelle/bin/ruelle-shell --kobo >/tmp/ruelle-shell.log 2>&1 </dev/null &"
        echo "Deployed & started Ruelle OS on ${KOBO_HOST}"
        ;;
    shot)
        OUT="${1:-$REPO_ROOT/out/kobo/shot.png}"
        mkdir -p "$(dirname "$OUT")"
        kobo_ssh "/mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool screenshot /tmp/ruelle-shot.png"
        kobo_scp "${KOBO_USER}@${KOBO_HOST}:/tmp/ruelle-shot.png" "$OUT"
        echo "Saved Kobo framebuffer screenshot to $OUT"
        ;;
    tap)
        kobo_ssh "/mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool tap ${1:?x} ${2:?y}"
        ;;
    key)
        kobo_ssh "/mnt/onboard/.ruelle-dev/bin/ruelle-hil-tool key ${1:?key}"
        ;;
    logs)
        kobo_ssh "tail -n 80 /tmp/ruelle-shell.log /tmp/ruelled.log /tmp/ruelle-dev-agent.log 2>/dev/null || true"
        ;;
    smoke)
        "$0" deploy
        sleep 2
        "$0" shot "$REPO_ROOT/out/kobo/01-boot.png"
        "$0" tap 800 700
        sleep 1
        "$0" shot "$REPO_ROOT/out/kobo/02-after-tap.png"
        "$0" key page-next
        sleep 1
        "$0" shot "$REPO_ROOT/out/kobo/03-next-page.png"
        echo "HIL smoke screenshots saved under $REPO_ROOT/out/kobo/"
        ;;
    *)
        echo "Usage: $0 {info|deploy|shot [out.png]|tap <x> <y>|key <name>|logs|smoke}"
        ;;
esac
