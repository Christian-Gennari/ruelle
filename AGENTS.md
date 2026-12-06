# AGENTS.md — Ruelle OS

Read `spec/00-rules.md` first, then `spec/01-architecture.md` and your work
package in `spec/05-phases.md`. The specs win over ad-hoc ideas; if a spec is
wrong or impossible on real Kobo hardware, document why in your summary and
choose the smallest change that keeps all 10 rules intact.

## Environment

- Build, simulate, and cross-compile inside the dev container once introduced:
  `dev/run.sh <command>` (repo mounted at `/work`). Add build/toolchain
  packages to `dev/Dockerfile`, never to the host.
- Never leave containers, emulators, SSH tunnels, or watchers running when you
  finish.

## Code

- Rust stable, edition 2021, one Cargo workspace at the repo root.
- `cargo fmt --check` and `cargo clippy -- -D warnings` must pass for all
  workspace crates.
- Keep reader core, typography/layout, storage, and sync protocol completely
  decoupled from Linux framebuffer/EPDC ioctls via the `Platform` trait so
  every screen runs identically in the Simulated E-Ink Backend and on real
  Kobo hardware.
- No network access from `ruelle-shell`, ever. All network I/O lives in the
  sync worker / daemon (`ruelled`) and runs only on explicit user action.
- Licenses: `protocol/` MIT; everything else GPL-3.0-or-later.

## Hardware-in-the-loop (Kobo)

- Never run destructive partition or bootloader commands on a connected Kobo.
- Real-device tests deploy only into `/mnt/onboard/.adds/ruelle/` (or
  `/mnt/onboard/.ruelle-dev/`), never overwrite stock Nickel partitions.

## Git

- Remote: GitHub repo `Christian-Gennari/ruelle`.
- Once Phase 1 begins, work on a branch/worktree, open a PR to `main`, and
  verify the work package **Gate** before marking work done.
- Never commit build outputs (`target/`, `out/`, `.tgz` packages, device keys,
  or `.ruelle-device.env`).
