# Universal Kobo Hardware Specification

One universal ARMv7 (`arm-unknown-linux-gnueabihf`) Ruelle binary supports the
entire modern and legacy Kobo lineup via **runtime hardware detection** — no
device-specific builds or manual model configuration.

## 1. Supported Hardware Generations

| Generation | SoC Family | Example Models | Display / Notes |
|---|---|---|---|
| **Mark 6 / 7** | NXP i.MX6 (SoloLite / SLL) | Glo HD, Touch 2.0, Aura ONE, Aura H2O Ed. 2, Clara HD, Forma, Libra H2O, Nia | Grayscale EPDC (`mxcfb` v1/v2); Forma/Libra H2O have physical page buttons |
| **Mark 8** | Allwinner B300 (`sunxi`) | Elipsa, Sage, Libra 2 | Grayscale EPDC (`sunxi` disp2/eink2); Libra 2 & Sage have physical page buttons |
| **Mark 9 / 10 / 11** | MediaTek (`mt8113t` / `mt8113t-ntx`) | Clara 2E, Elipsa 2E, Clara BW, Clara Colour, Libra Colour | Grayscale & **Kaleido 3 color** EPDC (`mtk` / `hwtcon`); Secure Boot enforced on stock firmware |

Because Ruelle runs as a userspace kiosk takeover on top of Kobo's stock signed
Linux kernel, **Secure Boot and soldered eMMC on Mark 9–11 devices work out of
the box** with zero bootloader modification.

## 2. Runtime Device Detection

At startup, `ruelle-platform::kobo::detect()` identifies the device without
external dependencies:

1. Read `/mnt/onboard/.kobo/version` (last comma-separated field = Kobo model
   ID, e.g. `00000000-0000-0000-0000-000000000390`) and `/bin/kobo_config.sh`
   codename (`PRODUCT`, e.g. `monza`, `spaBW`, `spaColour`, `io`, `cadmus`,
   `europa`, `frost`, `nova`, `storm`, `snow`).
2. Inspect `/dev/fb0` (`FBIOGET_VSCREENINFO` / `FBIOGET_FSCREENINFO`) for real
   panel resolution, stride, bit depth, and rotation.
3. Probe `/dev/input/event*` via `EVIOCGNAME` / `EVIOCGBIT` to bind:
   - Capacitive touchscreen (`ABS_MT_POSITION_X/Y` + model-specific axis swap /
     inversion table)
   - Physical page-turn buttons (`KEY_F23`/`KEY_F24` / `KEY_PAGEUP`/`KEY_PAGEDOWN`
     depending on generation)
   - Power button (`KEY_POWER`) and magnetic sleep-cover Hall sensor (`SW_LID`
     / `KEY_SLEEP` / `KEY_WAKEUP`)
4. Detect frontlight sysfs path(s):
   - Legacy single-channel PWM (`/sys/class/backlight/mxc_msp430.0/brightness`
     or `/dev/ntx_io`)
   - Dual-channel white/amber ComfortLight PRO (`/sys/class/backlight/*` or
     MediaTek LED controllers)

## 3. Display & EPDC Refresh Abstraction

`ruelle-platform::kobo::Display` wraps the kernel EPDC driver (using FBInk's
proven cross-generation ioctl matrix or equivalent native Rust ioctl dispatch
for `mxcfb`, `sunxi`, and `mtk/hwtcon`):

- Maps Ruelle's three logical refresh intents (`FastMono`, `Partial`, `Full`)
  to each generation's optimal hardware waveform (`A2`/`DU`, `GC16` partial,
  `GC16`/`GL16` full, and `GCC16` color waveform on Kaleido 3).
- Respects panel orientation (portrait + 180° left-handed flip on button
  models like Libra 2 / Libra Colour / Forma / Sage).

## 4. Power, Sleep & Radio Gating

- **Sleep:** On power button tap or magnetic cover close, `ruelle-shell`
  flushes SQLite, renders the sleep screen (current book cover or monochrome
  `r.` mark) with a `Full` refresh, turns off the frontlight, ensures Wi-Fi is
  powered down, and writes `mem` to `/sys/power/state`.
- **Wake:** Kernel resumes directly into `ruelle-shell`, restores frontlight
  smoothly, and redraws the open page in under 1 second.
- **Wi-Fi gating:** Outside user-initiated Sync, Pairing, or Wi-Fi Settings,
  `ruelled` tears down `wpa_supplicant`/`dhcpcd` and unloads/powers off the
  Kobo Wi-Fi module using Kobo's standard power hooks (`ntx_io` / `wifi_off`
  power rail) so idle standby battery life matches or exceeds stock firmware
  (weeks per charge).

## 5. USB Mass Storage & Safe Revert

- **USB Mass Storage:** When plugged into a computer and the user confirms
  "Connect to computer", `ruelled` closes all handles on `/mnt/onboard`,
  unmounts `/mnt/onboard`, binds the stock USB mass storage gadget (`g_file_storage`
  / ConfigFS), and remounts + re-indexes `/mnt/onboard/Books/` on disconnect.
- **Reversible install & emergency escape:**
  - Installed via standard `/mnt/onboard/.kobo/KoboRoot.tgz`.
  - All Ruelle binaries and state live under `/mnt/onboard/.adds/ruelle/`.
  - Boot shim checks `/mnt/onboard/.adds/ruelle/enabled`. If missing, or if
    the user taps **Settings → Return to Kobo Nickel**, or if Ruelle crashes
    3 times within 30 seconds at boot (crash-loop guard), the boot shim
    automatically disables takeover and boots straight into stock Nickel.
