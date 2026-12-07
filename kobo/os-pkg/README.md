# Ruelle OS — Universal Kobo Kiosk Package (`KoboRoot.tgz`)

A single ARMv7 package that turns any Kobo (Mark 6–11: Glo HD, Clara HD/2E/BW/Colour,
Libra H2O/2/Colour, Forma, Sage, Elipsa/2E, Nia) into a dedicated **Ruelle OS**
e-reader while keeping Kobo's stock signed kernel, Secure Boot, and partitions untouched.

## Install (3 Steps)

1. Build the package:
   ```bash
   make kobo-package
   ```
   This produces `out/ruelle-os/KoboRoot.tgz`.
2. Connect your Kobo over USB and copy `out/ruelle-os/KoboRoot.tgz` to:
   ```text
   /mnt/onboard/.kobo/KoboRoot.tgz
   ```
3. Safely eject your Kobo. It will unpack `KoboRoot.tgz`, reboot once, install
   the guarded `/etc/init.d/rcS` hook (saving `/etc/init.d/rcS.ruelle.bak`),
   power down Wi-Fi, and boot straight into **Ruelle OS**.

## Safety & Reversible Revert to Stock Kobo Nickel

- **One-tap revert:** Open **Settings → Return to Kobo Nickel**. Ruelle removes
  `/mnt/onboard/.adds/ruelle/enabled` and boots cleanly back into stock Nickel.
- **USB trigger revert:** Delete `/mnt/onboard/.adds/ruelle/enabled` (or create
  an empty file `/mnt/onboard/.adds/ruelle/revert`) and reboot.
- **Automatic crash-loop guard:** If `ruelle-shell` ever exits non-zero 3 times
  within 30 seconds at boot, `ruelle-boot.sh` automatically removes `enabled`,
  writes `/mnt/onboard/.adds/ruelle/crash-revert`, powers off Wi-Fi, and hands
  off straight to stock Kobo Nickel.
- **Full uninstall:** Run `/mnt/onboard/.adds/ruelle/scripts/uninstall.sh` over
  SSH (or remove `.adds/ruelle`). Your `Books/` and `Ruelle-Highlights.md` are
  never touched.
