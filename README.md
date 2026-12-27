<p align="center">
  <img src="brand/ruelle-mark-primary.svg" width="96" height="96" alt="Ruelle mark">
</p>

<h1 align="center">Ruelle OS</h1>

<p align="center">
  <strong>Your Kobo. Just for reading.</strong>
</p>

<p align="center">
  A free, open-source e-reader environment for Kobo devices. Ruelle OS replaces
  the stock store-first Kobo interface with a calm, single-purpose reading
  shell that owns the screen, keeps Wi-Fi off until you sync, and connects
  natively to <a href="https://nostos.page">Nostos</a>.
</p>

<p align="center">
  <a href="https://ruelle.nostos.page">Website</a> ·
  <a href="https://www.youtube.com/watch?v=ezVPgTq4E3o">Watch the film (0:29)</a> ·
  <a href="#get-ruelle-os">Download</a> ·
  <a href="https://github.com/Christian-Gennari/ruelle/releases">Releases</a>
</p>

<p align="center">
  <a href="https://www.youtube.com/watch?v=ezVPgTq4E3o">
    <img src="https://img.youtube.com/vi/ezVPgTq4E3o/maxresdefault.jpg" alt="Watch the Ruelle OS film: your Kobo, just for reading (0:29)" width="860">
  </a>
  <br>
  <em>Watch the film on <a href="https://www.youtube.com/watch?v=ezVPgTq4E3o">YouTube (0:29)</a> or at <a href="https://ruelle.nostos.page">ruelle.nostos.page</a>.</em>
</p>

## Why Ruelle

- **One app owns the screen.** No Kobo store, Discover feed, recommendations,
  browser, ads, or Kobo account login.
- **Offline until you sync.** Wi-Fi powers down at boot and immediately after
  every sync. Nothing runs in the background on the network.
- **Calm reading typography.** Ships with **Libron** as the default reading
  typeface (plus Newsreader, Hanken Grotesk, and JetBrains Mono for code),
  light and dark themes, balanced margins, tappable EPUB note links, PDF
  support, in-book search, and an optional quiet progress footer (`Off`,
  `Book`, or `Chapter`).
- **Nothing is lost.** Every highlight, margin note, bookmark, and reading
  position is committed locally to SQLite (`WAL`, `synchronous = FULL`). A
  sudden power loss, crash, or reboot keeps your place and annotations.
- **Highlights, notes, and offline definitions.** Four Nostos highlight pens
  (`sage`, `amber`, `blue`, `rose`), margin notes with `[[Topic]]` linking and
  offline topic search, and long-press **Define** backed by a built-in English
  dictionary with zero network use.
- **Your books and notes stay yours.** Books stay ordinary EPUB and PDF files
  on the Kobo drive, readable over USB from any computer. Export all highlights
  and notes to `Ruelle-Highlights.md` with no account and no network.
- **Reversible.** Leaves the bootloader, signed stock kernel, and partition
  layout as they are. Return to stock Kobo Nickel in two taps (**Settings →
  Return to Kobo Nickel**), by deleting `.adds/ruelle/enabled` over USB and
  restarting, or automatically via the crash-loop guard (3 crashes or hangs
  within 10 minutes).
- **No AI reads or writes for you.** The device never summarizes books,
  rewrites passages, or chats about the text.

## Kobo models

| Status | Models |
|---|---|
| **Tested on hardware** | Clara BW |
| **Expected to work, not tested** | Clara HD, Clara Colour, Libra H2O, Libra Colour, Forma, Elipsa 2E |
| **Not supported yet, do not install** | Clara 2E, Libra 2, Sage, Elipsa, Nia, Glo HD, Aura ONE, Aura H2O Edition 2, Touch 2.0 |

On a model that is not supported yet, the screen can stay blank. Every way back
to the stock software except the crash guard needs a working Ruelle screen. See
[spec/04-hardware.md](spec/04-hardware.md) for the reasons behind each group.

## Get Ruelle OS

> **Back up your books and settings first.** Copy the whole Kobo drive to your
> computer, including the hidden `.kobo` and `.adds` folders. Earlier previews
> led to a test Kobo formatting its storage during an update, and every book and
> setting on it was lost ([#84](https://github.com/Christian-Gennari/ruelle/issues/84),
> [#90](https://github.com/Christian-Gennari/ruelle/issues/90)). The exact cause
> was not proven. Fixes shipped in 0.2.13 and 0.3.2. If you update from a version
> before 0.3.2, copy `KoboRoot.tgz` from the stock Kobo software, not from
> Ruelle's USB mode.

**Already on Ruelle 0.3.2 or later?** Open **Settings → Check for update**, then
install the newer release. Updates keep a rollback copy until the new version
runs cleanly for 20 seconds, and restore the previous version if it crashes at
start 3 times.

**First install (or updating from before 0.3.2):**

1. Download `KoboRoot.tgz` from [ruelle.nostos.page](https://ruelle.nostos.page)
   or [GitHub Releases](https://github.com/Christian-Gennari/ruelle/releases).
   Verify it with the release's `.sha256`, `.asc`, and `ruelle-release-key.asc`
   files:
   ```sh
   sha256sum -c KoboRoot.tgz.sha256
   gpg --import ruelle-release-key.asc && gpg --verify KoboRoot.tgz.asc KoboRoot.tgz
   ```
2. In the stock Kobo software, connect your Kobo over USB and copy
   `KoboRoot.tgz` (without unpacking it) to `.kobo/KoboRoot.tgz`
   (`/mnt/onboard/.kobo/KoboRoot.tgz`).
3. Safely eject your Kobo. On a supported model it installs, reboots into
   **Ruelle OS**, and offers to pair with Nostos or stay offline over USB. On
   an unsupported or unrecognized model the hook is not installed and stock
   Nickel starts.

**Dictionary:** Long-press a word and tap **Define**. An English dictionary
([Open English WordNet](https://github.com/globalwordnet/english-wordnet)) comes
with Ruelle and works offline. To use a different one, copy it to
`dictionaries/en.dict.sqlite` (`/mnt/onboard/dictionaries/en.dict.sqlite`) over
USB. Build one from TSV or Kaikki/Wiktionary JSONL with
[`scripts/build-en-dict.py`](scripts/build-en-dict.py).

See [kobo/os-pkg/README.md](kobo/os-pkg/README.md) for revert, update rollback,
and full uninstall details.

## Works best with Nostos

[Nostos](https://nostos.page) is a library for the books you read. Pairing with
Nostos (Cloud or self-hosted) syncs your books, reading progress, highlights,
margin notes, and topics both ways — and sends your passages straight into
[Carrel OS](https://carrel.nostos.page)'s `@` quote palette.

When you tap **Sync**, Ruelle turns Wi-Fi on, syncs progress (with a quiet
"Sync to X%?" prompt when Nostos has newer web progress), merges highlights and
notes without losing edits, updates topics, and powers Wi-Fi back off. Pair once
with a 6-character code at `https://<your-nostos>/pair` (managed in **Settings →
Devices**).

Ruelle works completely without any account or server: sideload books and export
highlights over USB. The wire format is documented in
[spec/02-sync-protocol.md](spec/02-sync-protocol.md).

See how Ruelle OS, [Nostos](https://github.com/Christian-Gennari/Nostos) and
[Carrel OS](https://github.com/Christian-Gennari/carrel) work together in the
[Nostos overview film (0:53)](https://www.youtube.com/watch?v=dfCgDKaawdk), or
watch the [Carrel OS film (0:29)](https://www.youtube.com/watch?v=-vKAnVZPSN4)
and more on [YouTube (@nostosapp)](https://www.youtube.com/@nostosapp).

## Status

Ruelle OS 0.3.10 is a preview release. The **Clara BW** is the only model it has
run on so far; the binary detects hardware at runtime with drivers for `hwtcon`
(tested), `mxcfb`, and `sunxi`.

Known limits:

- Tested on a Clara BW only (see [Kobo models](#kobo-models)).
- No Chinese or Japanese font is bundled yet; those characters render as empty
  boxes.

## Build from source

Docker is only the build environment (`dev/run.sh`): it holds the Rust
toolchain, ARMv7 cross-compiler, and `qemu-arm`.

```sh
make kobo-package  # build out/ruelle-os/KoboRoot.tgz (ARMv7 release + boot shim)
make gate          # fmt, clippy, workspace tests, sim screenshots, arm-smoke, packages
```

`make gate` runs:

- `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings`
- Unit, crash-durability (`SIGKILL`), sync E2E, POSIX boot-shim, and Nostos
  wire-contract tests (`cargo test --workspace`)
- Simulated e-ink UI screenshots (`clara-bw` and `libra-colour`) in `out/screens/`
- ARMv7 release cross-compilation (`ruelle-shell`, `ruelled`, `ruelle-hil-tool`)
  and `qemu-arm` smoke runs
- Reversible Kobo packages: `out/dev-agent/KoboRoot.tgz` and
  `out/ruelle-os/KoboRoot.tgz`

For development on a real Kobo over SSH (`make kobo-deploy`, `make kobo-logs`,
`make kobo-shot`, `make kobo-hil-smoke`), see
[scripts/kobo/README.md](scripts/kobo/README.md) and
[kobo/dev-agent/README.md](kobo/dev-agent/README.md).

## Project layout

| Path | What |
|---|---|
| `core/` | `ruelle-core`: EPUB/PDF engine, layout, offline dictionary, SQLite store. |
| `platform/` | `ruelle-platform`: `Platform` trait with Kobo hardware (`mxcfb`, `sunxi`, `hwtcon`) and simulator backends. |
| `shell/` | `ruelle-shell`: full-screen e-ink UI and embedded [fonts](shell/fonts/README.md). No network access. |
| `daemon/` | `ruelled`: local IPC, Wi-Fi power control, Nostos sync, USB storage, and signed updates. |
| [`protocol/`](protocol/) | `ruelle-protocol` (MIT): shared `/ruelle/v1` sync wire types. |
| `sim/` | `ruelle-sim`: desktop/headless e-ink simulator and screenshot runner. |
| [`kobo/`](kobo/os-pkg/README.md) | `KoboRoot.tgz` kiosk packager, [dev agent](kobo/dev-agent/README.md), `ruelle-hil-tool`, and OTA signing. |
| [`scripts/`](scripts/kobo/README.md) | Real-Kobo SSH/USB scripts and `build-en-dict.py`. |
| [`brand/`](brand/README.md) | The Ruelle mark geometry and palette. |
| `spec/` | [Rules](spec/00-rules.md), [architecture](spec/01-architecture.md), [sync protocol](spec/02-sync-protocol.md), [UI](spec/03-ui.md), [hardware](spec/04-hardware.md), and [phases (WP1–WP7)](spec/05-phases.md). |
| `dev/` | Docker build environment and screenshot runner. |

To contribute, read [AGENTS.md](AGENTS.md) and the ten product rules in
[spec/00-rules.md](spec/00-rules.md).

## License

- GPL-3.0-or-later for the reader OS, shell, daemon, simulator, and Kobo
  tooling ([LICENSE](LICENSE)).
- MIT for `protocol/` ([protocol/LICENSE](protocol/LICENSE)) so third-party
  servers and tools can implement `/ruelle/v1`.
- Bundled fonts are under SIL OFL 1.1 and Bitstream Vera licenses
  ([shell/fonts/README.md](shell/fonts/README.md)).
- The dictionary data is under CC BY 4.0 and the WordNet license
  ([kobo/dictionary/en.dict.LICENSE.txt](kobo/dictionary/en.dict.LICENSE.txt)).
