# Ruelle Kobo Dev Agent & Live HIL Harness

Safe, 100% reversible hardware-in-the-loop setup for any Kobo (Mark 6–11, including Secure Boot / soldered-eMMC models like Libra Colour, Clara BW/Colour, Elipsa 2E).

## 1. Build the reversible Dev Agent bundle

```bash
make dev-agent-pkg
```

This creates `out/dev-agent/KoboRoot.tgz` containing only:
- `/mnt/onboard/.ruelle-dev/` (`ruelle-hil-tool`, key-only Dropbear launcher, your SSH public key, uninstaller)
- `/etc/udev/rules.d/98-ruelle-dev.rules`

Stock Nickel and the Kobo bootloader are never modified.

## 2. Install on your Kobo

1. Plug Kobo over USB and copy `out/dev-agent/KoboRoot.tgz` into `.kobo/KoboRoot.tgz`.
2. Eject cleanly — Kobo unpacks the tarball and reboots.
3. Connect Kobo to Wi-Fi (or touch `.ruelle-dev/usbnet` for USBNet `192.168.7.2`), then copy `.ruelle-device.env.example` to `.ruelle-device.env` with your Kobo's IP.

## 3. Iterate live from your machine

```bash
make kobo-deploy     # cross-compile ARMv7 & push to /mnt/onboard/.adds/ruelle/
make kobo-shot       # capture /dev/fb0 -> out/kobo/shot.png
make kobo-logs       # inspect live logs
make kobo-hil-smoke  # deploy + tap + page-turn + capture verified PNGs
```

To remove the dev agent completely at any time, delete `/mnt/onboard/.ruelle-dev/enabled` over USB or run `/mnt/onboard/.ruelle-dev/uninstall.sh`.
