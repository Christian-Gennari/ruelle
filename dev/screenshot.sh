#!/usr/bin/env bash
set -euo pipefail

OUT_ROOT="${1:-out/screens}"
rm -rf "$OUT_ROOT"
mkdir -p "$OUT_ROOT"

for profile in clara-bw libra-colour; do
  cargo run --quiet -p ruelle-sim -- --profile "$profile" --out "$OUT_ROOT/$profile"
done

echo "Screenshots written under $OUT_ROOT/{clara-bw,libra-colour}"
