<p align="center">
  <img src="brand/ruelle-mark-primary.svg" width="96" height="96" alt="Ruelle mark">
</p>

# Ruelle OS

**Your Kobo, just for reading — built for Nostos.**

Ruelle OS is a free, open-source e-reader environment for Kobo devices. It is a
preview, and the Clara BW is the only model it has run on so far (see
[Kobo models](#kobo-models)). It replaces the stock store-first Kobo interface
with a calm, single-purpose
reading shell that owns the entire screen, keeps Wi-Fi powered down until you
sync, and connects natively to [Nostos](https://nostos.page) so your books,
reading progress, highlights, margin notes, and topics flow seamlessly back and
forth — and straight into [Carrel OS](https://carrel.nostos.page)'s `@` quote
palette.

## Kobo models

| Status | Models |
|---|---|
| **Tested on hardware** | Clara BW |
| **Expected to work, not tested** | Clara HD, Clara Colour, Libra H2O, Libra Colour, Forma, Elipsa 2E |
| **Not supported yet, do not install** | Clara 2E, Libra 2, Sage, Elipsa, Nia, Glo HD, Aura ONE, Aura H2O Edition 2, Touch 2.0 |

On a model that is not supported yet, the screen can stay blank. Every way back
to the stock software except the crash guard needs a working Ruelle screen. See
[spec/04-hardware.md](spec/04-hardware.md) for the reasons behind each group.

## Core capabilities

- **Single ARMv7 binary:** Runtime hardware detection, with display drivers for
  NXP i.MX6 (`mxcfb`), Allwinner B300 (`sunxi`), and MediaTek MT8113T
  (`hwtcon` + Kaleido 3 `GCC16` color). Only the `hwtcon` driver has run on a real
  Kobo. The bootloader, kernel, and partition layout stay as they are.
- **Native Nostos highlights & margin notes:** Four Nostos highlight pens
  (`sage`, `amber`, `blue`, `rose`), EPUB CFI & PDF page anchors, offline SQLite
  WAL durability (`synchronous = FULL`), lossless conflict merge, and immediate
  availability in Nostos & Carrel's `@` quote palette.
- **First-class Nostos Topics & TopicKinds:** Offline FTS5 search, inline topic
  creation with Nostos `TopicKind` chips, `[[Topic]]` wikilink autocomplete, and
  canonical Unicode NFC deduplication with UUID remapping on sync.
- **Automatic two-way reading progress sync:** Syncs EPUB CFI / PDF page,
  percent, and `reading_status` on book close and pre-sleep, with a calm,
  non-blocking "Sync to X%?" banner when Nostos has newer web progress.
- **Strict Wi-Fi radio gating & reversible revert:** Wi-Fi powers off at boot
  and immediately after every sync. Return to stock Kobo Nickel with two taps in
  **Settings → Return to Kobo Nickel**, by deleting `.adds/ruelle/enabled` over USB
  and restarting, or automatically via the boot watchdog and crash-loop guard
  (3 crashes or hangs within 10 minutes).

## Quick start: install on a Kobo (3 steps)

> **Back up your books and settings first.** Copy the whole Kobo drive to your
> computer, including the hidden `.kobo` and `.adds` folders. Earlier previews
> led to a test Kobo formatting its storage during an update, and every book and
> setting on it was lost ([#84](https://github.com/Christian-Gennari/ruelle/issues/84),
> [#90](https://github.com/Christian-Gennari/ruelle/issues/90)). The exact cause
> was not proven. Fixes shipped in 0.2.13 and 0.3.2. If you update from a version
> before 0.3.2, copy the file from the stock Kobo software, not from Ruelle's
> USB mode.

1. Build the universal reversible installer package:
   ```bash
   make kobo-package
   ```
   This produces `out/ruelle-os/KoboRoot.tgz` bundling the ARMv7 binaries
   (`ruelle-shell`, `ruelled`, `ruelle-hil-tool`), the embedded Newsreader + Hanken Grotesk fonts,
   boot takeover shim, Wi-Fi gate, and USB handoff scripts.
2. Connect your Kobo over USB and copy `out/ruelle-os/KoboRoot.tgz` to:
   ```text
   /mnt/onboard/.kobo/KoboRoot.tgz
   ```
3. Safely eject your Kobo. It installs cleanly, reboots into **Ruelle OS**, and
   prompts you to pair with your Nostos server using a 6-character code at
   `https://<your-nostos>/pair` (managed in **Settings → Devices**, supported by
   `Christian-Gennari/Nostos#1865`).

See [kobo/os-pkg/README.md](kobo/os-pkg/README.md) for revert & uninstall details
and [kobo/dev-agent/README.md](kobo/dev-agent/README.md) for live SSH / screenshot
hardware-in-the-loop (HIL) development (`make dev-agent-pkg`, `make kobo-deploy`,
`make kobo-shot`).

## Development & verification gate

All checks run reproducibly inside the pinned Docker toolchain (`dev/run.sh`):

```bash
make gate
```

This verifies:
- `cargo fmt --all -- --check` & `cargo clippy --workspace --all-targets -- -D warnings`
- Full unit, crash-durability (`SIGKILL`), sync E2E, POSIX boot-shim, and Nostos
  wire-contract test suites (`cargo test --workspace`)
- Simulated e-ink UI screenshots (`clara-bw` + `libra-colour`) in `out/screens/`
- ARMv7 release cross-compilation (`ruelle-shell`, `ruelled`, `ruelle-hil-tool`)
  and `qemu-arm` smoke runs
- Reversible Kobo package builds: `out/dev-agent/KoboRoot.tgz` & `out/ruelle-os/KoboRoot.tgz`

## Architecture & specifications

- [spec/00-rules.md](spec/00-rules.md) — The 10 product rules.
- [spec/01-architecture.md](spec/01-architecture.md) — Process split (`ruelle-shell`
  zero-network UI + `ruelled` sync/radio/USB daemon), `Platform` trait, and HIL.
- [spec/02-sync-protocol.md](spec/02-sync-protocol.md) — `/ruelle/v1` Nostos sync protocol.
- [spec/03-ui.md](spec/03-ui.md) — E-ink screen layouts, refresh budget, and gestures.
- [spec/04-hardware.md](spec/04-hardware.md) — Kobo models, hardware detection, and drivers.
- [spec/05-phases.md](spec/05-phases.md) — Work packages WP0–WP7 (all complete).
- [brand/README.md](brand/README.md) — Brand mark geometry and palette.

## License

- GPL-3.0-or-later for the reader OS, shell, daemon, and Kobo tooling ([LICENSE](LICENSE)).
- MIT for `protocol/` so third-party servers and tools can implement `/ruelle/v1`.
