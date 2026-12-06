#!/usr/bin/env bash
# Render headless simulated e-ink screenshots for monochrome and color Kobo profiles.
set -euo pipefail

out_dir="${1:-out/screens}"
mkdir -p "$out_dir"

cargo run --quiet -p ruelle-sim -- --profile clara-bw --out-dir "$out_dir/clara-bw"
cargo run --quiet -p ruelle-sim -- --profile libra-colour --out-dir "$out_dir/libra-colour"

ls -lh "$out_dir/clara-bw" "$out_dir/libra-colour"
