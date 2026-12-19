# Architecture

## 1. Why Kiosk Userspace Takeover (not a Full SD-Card OS Image)

Full Kobo OS replacements (like InkBox / Quill OS) flash a custom kernel and
root filesystem onto the internal microSD card. Modern Kobo devices (Libra
Colour, Clara BW, Clara Colour, Elipsa 2E) enforce **Secure Boot** and often
use soldered eMMC rather than a removable SD card, making full kernel/rootfs
replacements fragile or impossible on current hardware.

Ruelle takes the **kiosk userspace takeover** path:

- Kobo's signed stock kernel, device drivers (EPDC e-ink controller, touch IC,
  page-turn buttons, frontlight PWM, Wi-Fi driver, PMIC/suspend), and recovery
  infrastructure remain untouched.
- A minimal, reversible boot hook (installed via standard `KoboRoot.tgz`,
  living under `/mnt/onboard/.adds/ruelle/` plus one tiny boot shim) launches
  Ruelle's supervisor instead of stock `nickel` at boot.
- When active, `nickel` never starts: Ruelle owns `/dev/fb0` (EPDC), all
  `/dev/input/event*` devices, frontlight sysfs nodes, Wi-Fi power/supplicant,
  USB gadget handoff, and suspend/wake (`mem` sleep + magnetic cover Hall
  sensor).
- **Escape hatch:** Picking "Return to Kobo Nickel" in Settings starts stock
  Nickel. Deleting `/mnt/onboard/.adds/ruelle/enabled` over USB does the same at
  the next restart. Neither deletes books or Ruelle's own data. Both need a
  working Ruelle screen; Ruelle has no hardware button combination for this.

## 2. System Overview

```
┌───────────────────────── Kobo (ARMv7 Linux) ─────────────────────────┐
│ ruelle-supervisor (small init/watchdog script or binary)             │
│   ├─ ruelle-shell (Rust, direct framebuffer + EPDC refresh)          │
│   │    Library · Reader (EPUB/KEPUB/PDF) · Highlights & Margin Notes │
│   │    Sync · Settings · Wi-Fi · Frontlight · First Run              │
│   │          │ Unix domain socket (local IPC)                        │
│   └─ ruelled (Rust, local service)                                   │
│        SQLite store (books, progress, highlights, notes, sync log)   │
│        Nostos sync client · Wi-Fi bring-up/teardown · USB gadget     │
│        Battery/suspend · Signed OTA updater                          │
└──────────────────────────────────────────────────────────────────────┘
                    │ HTTPS (only when user taps Sync)
         ┌──────────┴──────────┐
         │ Nostos Cloud        │  or  Self-hosted Nostos (LAN / Tailscale)
         └─────────────────────┘
```

## 3. Cargo Workspace Layout (Planned)

| Crate / Path | License | Responsibility |
|---|---|---|
| `core/` (`ruelle-core`) | GPL-3.0-or-later | Book metadata, EPUB/PDF rendering adapter (MuPDF/Crengine or pure-Rust EPUB + MuPDF), pagination, highlight anchor math, reading state machine, local SQLite store. Zero OS/display dependencies. |
| `platform/` (`ruelle-platform`) | GPL-3.0-or-later | `Platform` trait abstracting framebuffer/EPDC refresh, touch/button input, frontlight, battery, sleep, and Wi-Fi — with two implementations: `kobo` (real Linux ARMv7 hardware) and `sim` (desktop/headless e-ink simulator). |
| `shell/` (`ruelle-shell`) | GPL-3.0-or-later | Full-screen e-ink UI, typography engine, touch gestures, highlight selection, on-screen keyboard for margin notes, screens. Never touches the network. |
| `daemon/` (`ruelled`) | GPL-3.0-or-later | Local IPC server, Wi-Fi power control, Nostos sync client, USB mass storage toggle, OTA updates. |
| `protocol/` (`ruelle-protocol`) | MIT | Shared wire types for `spec/02-sync-protocol.md` (Nostos + Ruelle). |
| `sim/` (`ruelle-sim`) | GPL-3.0-or-later | Desktop window + headless scripted screenshot/input runner for local development and CI. |
| `kobo/` | GPL-3.0-or-later | `KoboRoot.tgz` packager, boot takeover shim, uninstall trigger, and Kobo dev-harness (Dropbear SSH + FBInk capture + `uinput` injector). |
| `dev/` | GPL-3.0-or-later | Docker build container (Rust + ARMv7 cross-toolchain + `qemu-arm` + test fonts/fixtures). |

## 4. The `Platform` Abstraction

Everything hardware-specific sits behind one narrow trait in `ruelle-platform`:

- **Display:**
  - `dimensions() -> (u32, u32)` & `dpi() -> u16` & `is_color() -> bool`
  - `framebuffer_mut() -> &mut [u8]`
  - `flush(rect, RefreshMode)` where `RefreshMode` is `FastMono` (A2/DU for
    typing/selection), `Partial` (GC16 partial for page turns), or `Full`
    (GC16/GL16 flashing clear for ghosting cleanup & chapter breaks).
- **Input:** unified stream of `TouchDown`, `TouchMove`, `TouchUp`,
  `ButtonPress(PageNext | PagePrev | Power)`, `CoverClosed`, `CoverOpened`.
- **Hardware controls:** frontlight brightness (`0..=100`), warmth (`0..=100`),
  battery percent/charging, suspend-to-RAM, Wi-Fi on/off.

On real Kobo hardware (`kobo` backend), `Display` talks to `/dev/fb0` and the
Kobo EPDC ioctls (via FBInk FFI or native Rust ioctl wrappers supporting Mark 6,
Mark 7, Mark 8/MTK, and Kaleido 3 color panels).

## 5. Two-Tier Testing & Iteration Loop

Full `qemu-system-arm` system emulation does not emulate Kobo's proprietary
EPDC e-ink controller, frontlight PWM, or touch drivers, and is too slow for
daily UI iteration. Instead, Ruelle uses a fast, deterministic two-tier loop:

### Tier 1 — Local Emulation on Dev Machine (95% of daily work + CI)

1. **Simulated E-Ink Backend (`ruelle-sim`):**
   - Compiles the exact same `ruelle-core` + `ruelle-shell` natively on x86_64
     Linux.
   - Ships accurate Kobo device profiles:
     - `clara-bw`: `1072 × 1448`, 300 DPI, 16-level grayscale
     - `libra-2`: `1264 × 1680`, 300 DPI, 16-level grayscale, physical page
       buttons
     - `libra-colour`: `1264 × 1680`, 300 DPI B&W / 150 DPI Kaleido 3 color LUT,
       physical page buttons
     - `elipsa-2e`: `1404 × 1872`, 227 DPI, 16-level grayscale
   - Simulates 4-bit grayscale quantization, optional subtle ghosting on
     `FastMono` / `Partial` refreshes until a `Full` refresh clears the buffer,
     and frontlight warmth preview.
   - **Headless script runner (`dev/screenshot.sh`):** feeds scripted touch,
     swipe, highlight-drag, and button events into `ruelle-shell`, asserts
     state invariants, and dumps pixel-exact PNG screenshots into `out/` for
     visual review and regression checks.
2. **ARMv7 Cross-Compile + `qemu-arm` Verification (`dev/Dockerfile`):**
   - Cross-compiles the actual `arm-unknown-linux-gnueabihf` (or `musleabihf`)
     release binary inside Docker.
   - Runs core + protocol + CLI smoke tests under `qemu-arm` to catch
     32-bit ARM alignment, endianness, glibc version, and native library
     linkage bugs before ever deploying to a Kobo.

### Tier 2 — Real Kobo Hardware-in-the-Loop (HIL)

For validating real e-ink waveforms, touch latency, ghosting, frontlight
curves, Hall-sensor sleep/wake, and Wi-Fi bring-up on a physical Kobo:

1. **One-time dev helper on the Kobo (`kobo/dev-agent/`):**
   - Lightweight **Dropbear SSH** server (key-only auth, disabled in release
     builds) reachable over local Wi-Fi / Tailscale or USBNet (`usb0`).
   - `fbgrab` / FBInk PNG framebuffer dump over SSH.
   - Tiny `uinput` event injector so the dev machine can script real taps,
     swipes, and page-turn presses on the Kobo.
2. **Automated iterate command (`make kobo-deploy` / `make kobo-shot`):**
   - Cross-compile ARM binary in Docker → `scp` to `/mnt/onboard/.adds/ruelle/`
     → restart `ruelle-shell` over SSH → inject test gesture → pull back live
     framebuffer screenshot and daemon logs directly to `out/kobo/`.
   - Connections use SSH aliases from `~/.ssh/config`; see
     `scripts/kobo/README.md`.

## 6. Local Durability & Storage

- All user books live in `/mnt/onboard/Books/` (visible over USB mass storage).
- Ruelle metadata lives in `/mnt/onboard/.adds/ruelle/data/ruelle.db` (SQLite
  with `WAL` mode, `synchronous = NORMAL` + explicit `wal_checkpoint` /
  `fdatasync` on highlight/note writes and before sleep).
- Every highlight stores:
  - `highlight_id` (UUIDv7), `book_id`, `cfi` / chapter+offset anchor,
    `quote_text`, `context_before`, `context_after`, `note_markdown`,
    `color` (for Kaleido 3 / Nostos highlight tag), `created_at`, `updated_at`,
    `deleted_at`.
- Reading progress stores: `book_id`, `locator` (EPUB CFI / PDF page),
  `percent`, `updated_at`, `device_id`.
- On USB mount request, Ruelle cleanly flushes SQLite, closes open file handles
  on `/mnt/onboard`, hands the partition to Linux USB mass storage, and
  re-indexes new/changed books on disconnect.
