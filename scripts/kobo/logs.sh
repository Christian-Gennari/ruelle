#!/usr/bin/env bash
# Shows the Ruelle logs and the kernel log of the Kobo.
# Usage: logs.sh [lines]   (default 80)
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
LINES_WANTED="${1:-80}"
[[ "$LINES_WANTED" =~ ^[0-9]+$ ]] || { echo "Usage: logs.sh [lines]" >&2; exit 2; }
need_kobo
# Live logs are in /tmp; the copies on the storage are from the last exit.
kobo_ssh "for d in /tmp/ruelle-run/logs /mnt/onboard/.adds/ruelle/logs; do
    ls \$d/*.log >/dev/null 2>&1 && break
done
for f in \$d/*.log /tmp/ruelle-dev-agent.log; do
    [ -f \"\$f\" ] && { echo \"== \$f\"; tail -n $LINES_WANTED \"\$f\"; }
done
echo '== dmesg'; dmesg | tail -n $LINES_WANTED"
