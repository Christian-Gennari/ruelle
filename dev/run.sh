#!/usr/bin/env bash
# Run a command inside the Ruelle dev container with the repo mounted at /work.
# Usage: dev/run.sh <command...>   (no args: interactive shell)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
image="ruelle-dev:$(sha256sum "$root/dev/Dockerfile" | cut -c1-12)"

if ! docker image inspect "$image" >/dev/null 2>&1; then
  docker build -t "$image" "$root/dev" >&2
fi

args=(
  --rm --init
  -v "$root:/work"
  -w /work
  -v ruelle-cargo-registry:/opt/cargo/registry
  -v ruelle-cargo-git:/opt/cargo/git
  -e CARGO_TARGET_DIR=/work/target
  -e HOME=/tmp
  --user "$(id -u):$(id -g)"
)

[ -t 0 ] && args+=(-it)
if [ $# -eq 0 ]; then
  set -- bash
fi

exec docker run "${args[@]}" "$image" "$@"
