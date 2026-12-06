# Phases and work packages

Each work package (WP) is one branch and one PR. A WP is done only when its
**Gate** passes cleanly.

## Phase 1 — Dev Environment, E-Ink Simulator & Reader Core

### WP1 · Dev container, Cargo workspace & Simulated E-Ink Backend (`sim`)
- `dev/Dockerfile` + `dev/run.sh`: Rust stable, `arm-unknown-linux-gnueabihf`
  cross-toolchain, `qemu-arm`, MuPDF/HarfBuzz/FreeType dev libs, fonts
  (Newsreader, Literata, Hanken Grotesk).
- Cargo workspace (`Cargo.toml`) with `ruelle-core`, `ruelle-platform`,
  `ruelle-shell`, `ruelle-protocol`, `ruelled`, `ruelle-sim`.
- `Platform` trait + `sim` backend with device profiles (`clara-bw`, `libra-2`,
  `libra-colour`, `elipsa-2e`), 16-level grayscale / Kaleido 3 LUT, refresh
  mode tracking, and headless PNG screenshot + scripted input runner
  (`dev/screenshot.sh`).
- **Gate:** `dev/run.sh cargo test --workspace`, headless simulator renders the
  Ruelle brand mark + first-run screen to `out/sim-smoke.png`, and
  `dev/run.sh cargo build --release --target arm-unknown-linux-gnueabihf`
  succeeds.

### WP2 · Reader Engine & Local Durability (`core` + `shell`)
- EPUB + PDF rendering and pagination in `ruelle-core` (clean typography,
  adjustable size/margins/line-height, Newsreader/Literata/Hanken Grotesk).
- Durable SQLite store (`books`, `progress`, `highlights`, `notes`) with crash
  safety tests.
- Core e-ink UI screens: Library shelf, Reader (tap/swipe/button page turns,
  table of contents, typography sheet), Highlight selection + on-screen keyboard
  for margin notes, Highlights review screen.
- **Gate:** `dev/run.sh cargo test -p ruelle-core -p ruelle-shell` including
  SIGKILL durability test + scripted UI tour generating screenshots of every
  screen in `out/screens/` for `clara-bw` and `libra-colour`.

### WP3 · Nostos Sync Protocol & Client (`protocol` + `daemon`)
- `ruelle-protocol` (MIT) implementing `spec/02-sync-protocol.md`.
- `ruelled` sync client + mock Nostos test server covering pairing, book
  download with `Range` resume, bidirectional progress, and bidirectional
  highlights/notes with conflict preservation.
- **Gate:** `dev/run.sh cargo test -p ruelle-protocol -p ruelled` passing full
  end-to-end sync scenarios (pair, pull library, download book, highlight
  offline, push, conflict edit, delete, interrupted resume).

## Phase 2 — Real Kobo Bring-Up & Hardware-in-the-Loop

### WP4 · Kobo Platform Backend (`platform/kobo`)
- Real Linux framebuffer + EPDC refresh driver (Mark 6 / 7 / 8 / Kaleido 3),
  `/dev/input/event*` touch & page-button mapping (orientation-aware),
  frontlight + warmth sysfs control, battery monitor, and Hall-sensor suspend.
- **Gate:** Binary boots and runs via `qemu-arm` smoke test + passes manual
  and scripted smoke run on real Kobo hardware.

### WP5 · Kobo Dev Agent & Live HIL Harness (`kobo/dev-agent`)
- Reversible `KoboRoot.tgz` dev bundle with key-only Dropbear SSH (Wi-Fi /
  Tailscale / USBNet), framebuffer screenshot capture, and `uinput` gesture
  injector.
- `make kobo-deploy`, `make kobo-shot`, and `make kobo-logs` workflows.
- **Gate:** Single command cross-compiles, deploys to physical Kobo, turns
  pages, creates a highlight, and returns verified framebuffer PNGs to
  `out/kobo/`.

## Phase 3 — Kiosk Takeover, Nostos Integration & Polish

### WP6 · Boot Takeover, Wi-Fi Control, USB Handoff & Safe Revert
- Clean boot-time kiosk takeover (Nickel never starts unless reverted),
  explicit Wi-Fi bring-up/teardown strictly scoped to sync/pairing, clean USB
  mass storage handoff, and one-tap return to stock Nickel.
- **Gate:** Cold boot → Ruelle in <10 s, cover-open wake in <1 s, Wi-Fi proven
  off outside sync, clean USB transfer, and verified one-step revert to Nickel.

### WP7 · Nostos Backend & Web UI Support (`Christian-Gennari/Nostos`)
- Add `/ruelle/v1` endpoints to Nostos (reusing Carrel pairing infrastructure),
  device management entry in `Settings → Devices`, and automatic flow of Ruelle
  highlights/notes into Nostos books and Carrel's `@` quote palette.
- **Gate:** End-to-end sync between physical Kobo running Ruelle OS and a live
  Nostos instance (both self-hosted and Nostos Cloud).
