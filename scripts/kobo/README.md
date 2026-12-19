# Working on a real Kobo

Scripts that build, install, inspect and drive Ruelle on a connected Kobo from a
headless machine. They need the [dev agent](../../kobo/dev-agent/README.md) on
the Kobo; `deploy.sh` can also install over USB without it.

| Command | What it does |
|---|---|
| `deploy.sh` | Cross-compiles, copies Ruelle over SSH and restarts it. `--no-build` uses the existing build. |
| `deploy.sh --usb` | Installs through the USB drive. Used automatically when SSH does not answer. |
| `logs.sh [lines]` | Ruelle's logs and the kernel log. |
| `screenshot.sh [file]` | Saves the screen as an upright PNG (default `out/kobo/shot.png`). |
| `kobo.sh info` | Model, firmware, kernel, Wi-Fi chip and USB state. |
| `kobo.sh ruelle` / `nickel` | Switches to Ruelle or to the stock software. |
| `kobo.sh tap X Y`, `swipe …`, `key NAME` | Sends input. |
| `kobo.sh sh [command]` | A shell on the Kobo, or one command. |
| `kobo.sh reboot` | Unmounts the storage, then restarts. |
| `kobo.sh smoke` | Deploys, taps, turns a page and takes screenshots. |
| `install-agent.sh` | Installs or updates the dev agent. |

`make kobo-deploy`, `kobo-shot`, `kobo-logs` and `kobo-hil-smoke` call the same
scripts.

## Connection

The scripts try these SSH aliases in order and use the first that answers. Set
`KOBO_HOSTS` or `KOBO_PC` in `.ruelle-device.env` (gitignored) to change them.

| Alias | Route | Works when |
|---|---|---|
| `kobo-usb` | USB network, through the computer with the cable | Ruelle runs, or after `usbnet.sh up` |
| `kobo` | Wi-Fi | the Kobo is awake with Wi-Fi on |
| `kobo-via-pc` | Wi-Fi, through the computer | as above, from another network |

Example for `~/.ssh/config`:

```text
Host kobo
    HostName 192.168.1.42
Host kobo-via-pc
    HostName 192.168.1.42
    ProxyJump pc
Host kobo-usb
    HostName 192.168.7.2
    ProxyJump pc
Host kobo kobo-via-pc kobo-usb
    Port 2222
    User root
    IdentityFile ~/.ssh/kobo_ed25519
    IdentitiesOnly yes
    HostKeyAlias kobo
```

`pc` is the Windows computer with the USB cable. It needs OpenSSH Server and no
administrator rights. Ruelle keeps Wi-Fi off outside a sync, so use the cable
while Ruelle runs. Nickel needs the USB controller for its own drive mode, so
there the USB network starts only with
`kobo.sh sh /tmp/ruelle-dev/bin/usbnet.sh up`.

## Installing without SSH

1. In Nickel, connect the cable and tap **Connect**.
2. Run `deploy.sh --usb`. It copies `KoboRoot.tgz`, checks the copy and ejects.
3. The Kobo installs it and restarts.

## Storage safety

A restart with the storage mounted and busy can damage the file system, and
Nickel then offers to format it. Use `kobo.sh reboot`, never a plain `reboot`.
Run tests that can hang the kernel (Wi-Fi driver, suspend) only with
`/mnt/onboard` unmounted.

## The warning triangle

A white triangle above a round-arrow button is the stock factory-reset screen.
**Do not tap the button: it erases the Kobo.** Hold the power button until the
Kobo is off, then press it briefly. The screen appears after 5 starts that
neither Nickel nor Ruelle confirmed (see `boot-count.sh`); `kobo.sh` sets the
counter back before each restart.
