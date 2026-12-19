# Kobo Hardware Specification

One ARMv7 (`armv7-unknown-linux-musleabihf`) Ruelle binary uses **runtime hardware
detection**, with no device-specific builds or manual model configuration.

## 1. Kobo Models

This table is the one model list. `README.md`, `kobo/os-pkg/README.md`, and
ruelle.nostos.page repeat it. Change all of them together, and move a model to
"Tested on hardware" only after Ruelle has run on a real one.

| Status | Models |
|---|---|
| **Tested on hardware** | Clara BW |
| **Expected to work, not tested** | Clara HD, Clara Colour, Libra H2O, Libra Colour, Forma, Elipsa 2E |
| **Not supported yet, do not install** | Clara 2E, Libra 2, Sage, Elipsa, Nia, Glo HD, Aura ONE, Aura H2O Edition 2, Touch 2.0 |

- **Expected to work, not tested:** the model has its own profile in
  `platform/src/kobo/detect.rs`, and that profile selects the display driver its
  kernel uses: `hwtcon` for Clara Colour, Libra Colour, and Elipsa 2E; `mxcfb` for
  Clara HD, Libra H2O, and Forma.
- **Clara 2E and Libra 2** are i.MX6 (`mxcfb`) devices in KOReader's device table, but
  their Ruelle profiles select `hwtcon` and `sunxi`.
- **Sage and Elipsa** use the Allwinner `sunxi` display. The update call in
  `platform/src/kobo/epdc.rs` does not match the kernel interface in FBInk's
  `sunxi-kobo.h` (`DISP_EINK_UPDATE2`, `0x0406`).
- **Nia, Glo HD, Aura ONE, Aura H2O Edition 2, and Touch 2.0** have no profile of their
  own and get a generic Clara-sized one.

When a display update fails, Ruelle logs the error and keeps running, so the
crash-loop guard does not return the Kobo to Nickel.

Ruelle runs as a userspace kiosk takeover on top of Kobo's stock signed Linux
kernel and does not change the bootloader. This works on the Clara BW. It is the
reason to expect no conflict with Secure Boot on other models, but that is not tested.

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
- **Never suspend a MediaTek Kobo on external power.** The kernel hangs on
  resume and the Kobo restarts (seen on a Clara BW; KOReader has the same
  guard). After five such restarts the stock boot script shows the erase screen.
  While the battery status is not `Discharging`, Ruelle stays on behind the
  sleep screen and suspends when the cable is gone.
- **Auto sleep:** after 15 minutes without a touch or button press, except
  during a sync the reader started.
- **Wake:** Kernel resumes directly into `ruelle-shell`, restores frontlight
  smoothly, and redraws the open page in under 1 second.
- **Wi-Fi gating:** Outside user-initiated Sync, Pairing, or Wi-Fi Settings,
  `ruelled` tears down `wpa_supplicant`/`dhcpcd` and unloads/powers off the
  Kobo Wi-Fi module using Kobo's standard power hooks (`ntx_io` / `wifi_off`
  power rail) so idle standby battery life matches or exceeds stock firmware
  (weeks per charge).
- **Radio off before sleep:** `ruelle-shell` asks `ruelled` for `RadioOff` before
  every suspend, also while a sync or connect runs. The kernel refuses to
  suspend, or wakes at once, with the MediaTek Wi-Fi on.
- **MediaTek chip crash (`wlan_drv_gen4m`):** After a firmware crash the driver
  removes `wlan0` but answers "WIFI is already power on!" to every start. Power
  cycles do not help. `wifi-ctl.sh` waits for the chip's memory dump to end
  (about 30 s; a reload during the dump can hang the Kobo), then reloads only
  `wlan_drv_gen4m`. The kernel log goes to `logs/wifi-fault.log`.

## 5. USB Mass Storage & Safe Revert

- **USB Mass Storage:** When plugged into a computer and the user confirms
  "Connect to computer", `ruelled` closes all handles on `/mnt/onboard`,
  unmounts `/mnt/onboard`, binds the stock USB mass storage gadget (`g_file_storage`
  / ConfigFS), and remounts + re-indexes `/mnt/onboard/Books/` on disconnect.
- **Return to Nickel:** udev scripts block on `/tmp/nickel-hardware-status` while
  Nickel is not running. The boot shim empties that fifo before it starts Nickel,
  or Nickel shows "connected to computer" for a cable removed long ago.
- **Start counter:** The stock `rcS` runs `pickel should-factory-reset`, which
  counts starts in sector 0 of `/dev/mmcblk0` (bytes 307-311). Nickel sets the
  count back. After 5 starts without that, the next start shows a warning
  triangle and a button that erases the Kobo. `boot-count.sh reset` sets the
  count back once the shell has run for 20 s. A start that fails still counts, so
  the stock recovery keeps working.
- **Reversible install & emergency escape:**
  - Installed via standard `/mnt/onboard/.kobo/KoboRoot.tgz`.
  - All Ruelle binaries and state live under `/mnt/onboard/.adds/ruelle/`. On the
    stock root filesystem, Ruelle adds one udev rule and a guarded hook in
    `/etc/init.d/rcS` (original kept as `rcS.ruelle.bak`).
  - Boot shim checks `/mnt/onboard/.adds/ruelle/enabled`. If missing, or if
    the user taps **Settings → Return to Kobo Nickel**, or if Ruelle crashes
    or hangs 3 times within 10 minutes (crash-loop guard), the boot shim
    automatically disables takeover and boots straight into stock Nickel.
