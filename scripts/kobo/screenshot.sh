#!/usr/bin/env bash
# Saves the Kobo screen as an upright PNG.
# Usage: screenshot.sh [out.png]   (default out/kobo/shot.png)
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"
OUT="${1:-$REPO_ROOT/out/kobo/shot.png}"
need_kobo
mkdir -p "$(dirname "$OUT")"
kobo_ssh 'ruelle-hil-tool screenshot /tmp/shot.png >&2 && cat /tmp/shot.png; rm -f /tmp/shot.png' > "$OUT.tmp"
[[ -s "$OUT.tmp" ]] || { rm -f "$OUT.tmp"; echo "error: no image" >&2; exit 1; }
mv "$OUT.tmp" "$OUT"
echo "$OUT"
