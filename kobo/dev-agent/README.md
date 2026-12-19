# Ruelle dev agent

SSH access to a Kobo for development. It works in stock Nickel and in Ruelle,
survives restarts, and comes off by deleting one folder over USB. It is never
part of a Ruelle release.

## What it installs

| Path | Purpose |
|---|---|
| `/mnt/onboard/.ruelle-dev/` | Dropbear (static ARM, password login compiled out), your public key, `ruelle-hil-tool`, USB network and restart scripts |
| `/usr/local/ruelle-dev/boot.sh` | Starts the agent; removes itself when the folder above is gone |
| `/etc/udev/rules.d/98-ruelle-dev.rules` | Runs `boot.sh` in the background at start-up |

Stock programs, partitions and the bootloader are not changed. The start runs
detached from the Kobo's own boot, so a fault in the agent cannot hold it up.

## Install

```bash
make dev-agent-pkg             # out/dev-agent/KoboRoot.tgz, with your public key
scripts/kobo/install-agent.sh  # over SSH, or through the USB drive
```

By hand: copy `out/dev-agent/KoboRoot.tgz` to `.kobo/KoboRoot.tgz` on the Kobo
drive and eject. SSH then listens on port 2222, user `root`, keys only.

Nickel turns Wi-Fi off when it sleeps. `ForceWifiOn=true` under
`[DeveloperSettings]` in `.kobo/Kobo/Kobo eReader.conf` keeps it on while the
Kobo is awake.

## USB network

`usbnet.sh up|down|status` gives the Kobo the address `192.168.7.2` over the
cable (RNDIS; the computer gets `192.168.7.1` by DHCP). With the file
`.ruelle-dev/usbnet` present it starts by itself while Ruelle runs.

## Uninstall

Delete the `.ruelle-dev` folder over USB, eject, and restart the Kobo. The next
start removes the two system files. No SSH is needed.

For the daily commands see [scripts/kobo/README.md](../../scripts/kobo/README.md).
