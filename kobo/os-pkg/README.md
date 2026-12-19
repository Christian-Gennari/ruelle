# Ruelle OS — Kobo Kiosk Package (`KoboRoot.tgz`)

A single ARMv7 package that turns a Kobo into a dedicated **Ruelle OS** e-reader. It
does not change the bootloader, the signed stock kernel, or the partition layout. On
the stock root filesystem it adds one udev rule (`/etc/udev/rules.d/99-ruelle-os.rules`)
and a two-line hook in `/etc/init.d/rcS`, and it keeps a copy of the original script.

## Kobo models

| Status | Models |
|---|---|
| **Tested on hardware** | Clara BW |
| **Expected to work, not tested** | Clara HD, Clara Colour, Libra H2O, Libra Colour, Forma, Elipsa 2E |
| **Not supported yet, do not install** | Clara 2E, Libra 2, Sage, Elipsa, Nia, Glo HD, Aura ONE, Aura H2O Edition 2, Touch 2.0 |

See [spec/04-hardware.md](../../spec/04-hardware.md) for the reasons behind each group.

## Install (3 Steps)

> **Back up your books and settings first.** Copy the whole Kobo drive to your
> computer, including the hidden `.kobo` and `.adds` folders. Earlier previews
> led to a test Kobo formatting its storage during an update, and every book and
> setting on it was lost ([#84](https://github.com/Christian-Gennari/ruelle/issues/84),
> [#90](https://github.com/Christian-Gennari/ruelle/issues/90)). The exact cause
> was not proven. Fixes shipped in 0.2.13 and 0.3.2. If you update from a version
> before 0.3.2, copy the file from the stock Kobo software, not from Ruelle's
> USB mode.

1. Build the package:
   ```bash
   make kobo-package
   ```
   This produces `out/ruelle-os/KoboRoot.tgz`.
2. Connect your Kobo over USB and copy `out/ruelle-os/KoboRoot.tgz` to:
   ```text
   /mnt/onboard/.kobo/KoboRoot.tgz
   ```
3. Safely eject your Kobo. On a supported model it will unpack `KoboRoot.tgz`,
   reboot once, install the guarded `/etc/init.d/rcS` hook (saving
   `/etc/init.d/rcS.ruelle.bak`), power down Wi-Fi, and boot straight into
   **Ruelle OS**. On an unsupported or unrecognized model the hook is not
   installed and stock Nickel starts.

## Safety & Reversible Revert to Stock Kobo Nickel

- **Revert from Settings:** Tap **Settings → Return to Kobo Nickel**, then tap again to
  confirm. Ruelle removes `/mnt/onboard/.adds/ruelle/enabled`, closes, and stock Nickel
  starts.
- **USB trigger revert:** In Ruelle, open **Settings → Connect to computer**.
  Delete `/mnt/onboard/.adds/ruelle/enabled` (or create
  an empty file `/mnt/onboard/.adds/ruelle/revert`) and reboot.
  Nickel is not running, so this needs a Ruelle screen that works.
- **Automatic crash-loop guard:** If `ruelle-shell` crashes, hangs and is
  killed by the watchdog, or exits 0 without clearing `enabled`, 3 times within
  10 minutes, `ruelle-boot.sh` pauses between restarts, then removes `enabled`,
  writes `/mnt/onboard/.adds/ruelle/crash-revert`, powers off Wi-Fi, and hands
  off straight to stock Kobo Nickel. It does not detect a Ruelle that runs but draws
  nothing on the screen.
- **In-app update safety:** An in-app update keeps a complete copy of the
  previous files under `/mnt/onboard/.adds/ruelle/update/rollback` until the new
  shell runs for 20 seconds. If the new version crashes at start 3 times, the
  boot shim restores the previous files and starts the previous Ruelle instead
  of staying on a broken version. Reader data (books, notes, places) is never
  part of the replaced files. A power loss during the file swap restores the
  old files on the next start, and leftover downloads and staging files are
  cleaned.
- **Daemon and relaunch supervision:** If `ruelled` dies while the shell runs
  (not stopped by the boot shim), Wi-Fi is powered off, the stale socket is
  removed, and `ruelled` restarts after a pause that grows to 60 s. The shell
  stays open. A relaunch (exit 4) whose new boot shim is
  missing restarts `ruelled` before the next shell start, and repeated relaunch
  requests are bounded without counting as crashes.
- **Log size cap:** `shell.log`, `ruelled.log`, and `wifi.log` in `/tmp` are
  truncated in place to keep each below 256 KB, keeping the newest part.
- **Full uninstall:** Run `/mnt/onboard/.adds/ruelle/scripts/uninstall.sh` in a shell
  on the Kobo (SSH). It restores the saved `rcS`, removes the udev rule, and removes
  Ruelle's takeover markers. It does not touch `Books/`, `Ruelle-Highlights.md`, or
  the files in `.adds/ruelle` (including `ruelle.db` with notes and reading places).
  Running it twice is harmless. If the saved `rcS` backup is missing or damaged, it
  leaves `rcS` as is and removes `enabled`, so stock Nickel still starts. The release
  package has no SSH server; see [the dev agent](../dev-agent/README.md).
- **If you delete `.adds/ruelle` instead:** Nickel starts, but the hook and the udev rule
  stay on the Kobo and do nothing. This also deletes `ruelle.db`, which holds your
  highlights, notes, and reading places. Export or sync them first.
