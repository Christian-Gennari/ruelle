# Ruelle OS — Universal Kobo Kiosk Package (`KoboRoot.tgz`)

A single ARMv7 package that turns any Kobo (Mark 6–11: Glo HD, Clara HD/2E/BW/Colour,
Libra H2O/2/Colour, Forma, Sage, Elipsa/2E, Nia) into a dedicated **Ruelle OS**
e-reader while keeping Kobo's stock signed kernel, Secure Boot, and partitions untouched.

## Install

1. Build the package:
   ```bash
   make kobo-package
   ```
   This produces `out/ruelle-os/KoboRoot.tgz`.
2. Connect your Kobo over USB and copy `out/ruelle-os/KoboRoot.tgz` to:
   ```text
   /mnt/onboard/.kobo/KoboRoot.tgz
   ```
3. Safely eject your Kobo. It unpacks `KoboRoot.tgz` and reboots. During that
   boot, udev runs `/usr/local/ruelle/install-hook.sh`, which adds the guarded
   `/etc/init.d/rcS` hook (saving `/etc/init.d/rcS.ruelle.bak`). That boot is
   already past the hook point, so it still shows stock Nickel.
4. Restart the Kobo once more. It powers down Wi-Fi and boots into **Ruelle OS**.

### How the boot hook gets installed

`KoboRoot.tgz` can only drop files; it cannot run anything. It installs:

- `/etc/udev/rules.d/99-ruelle-os.rules`, which runs the installer on every boot.
- `/usr/local/ruelle/install-hook.sh`, the installer itself. It lives on the root
  filesystem because udev runs it before `/mnt/onboard` is mounted; a script
  on `/mnt/onboard` would not exist yet at that point.

The installer is idempotent. Because it runs every boot, it puts the hook back
after a Kobo firmware update replaces `rcS`, and refreshes the stock backup so
uninstall restores the current firmware's `rcS`. If `rcS` has no
`/usr/local/Kobo/nickel` line, it leaves `rcS` untouched and logs to syslog
(`ruelle-install-hook`) rather than adding a hook that would run after Nickel.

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
  SSH. It restores the stock `rcS` and removes the udev rule and
  `/usr/local/ruelle`. (Deleting `.adds/ruelle` alone also stops the takeover,
  since the hook checks for `ruelle-boot.sh` before running it.) Your `Books/` and `Ruelle-Highlights.md` are
  never touched.
