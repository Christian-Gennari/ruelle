#!/usr/bin/env bash
# Shared by the scripts in this folder. Source it; do not run it.
# shellcheck shell=bash
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ENV_FILE="$REPO_ROOT/.ruelle-device.env"
# shellcheck source=/dev/null
[[ -f "$ENV_FILE" ]] && source "$ENV_FILE"

# SSH aliases from ~/.ssh/config, tried in order: USB cable, Wi-Fi, Wi-Fi
# through the workstation. The first one that answers is used.
KOBO_HOSTS="${KOBO_HOSTS:-kobo-usb kobo kobo-via-pc}"
# SSH alias of the Windows computer that holds the USB cable.
KOBO_PC="${KOBO_PC:-pc}"
KOBO=""

find_kobo() {
    [[ -n "$KOBO" ]] && return 0
    local host
    for host in $KOBO_HOSTS; do
        if ssh -o BatchMode=yes -o ConnectTimeout=5 "$host" true 2>/dev/null; then
            KOBO="$host"
            return 0
        fi
    done
    return 1
}

need_kobo() {
    find_kobo && return 0
    echo "error: no Kobo answers on: $KOBO_HOSTS" >&2
    echo "Wake the Kobo, then check Wi-Fi (Nickel) or the USB cable (Ruelle)." >&2
    exit 1
}

kobo_ssh() { ssh -o BatchMode=yes "$KOBO" "$@"; }

# Runs the PowerShell script on stdin on the workstation.
pc_powershell() {
    ssh -o BatchMode=yes -o ConnectTimeout=8 "$KOBO_PC" \
        "powershell -NoProfile -ExecutionPolicy Bypass -EncodedCommand $(iconv -t UTF-16LE | base64 -w0)" 2>/dev/null |
        tr -d '\r'
}

# Prints the drive letter of a connected Kobo, or nothing.
kobo_drive() {
    pc_powershell <<'PS'
$d = (Get-Volume | Where-Object FileSystemLabel -eq 'KOBOeReader' | Select-Object -First 1).DriveLetter
if ($d -and (Test-Path "${d}:\.kobo\version")) { "$d" }
PS
}

# Copies a KoboRoot.tgz to the USB drive, verifies it and ejects. Nickel then
# installs it and restarts the Kobo.
install_over_usb() {
    local pkg="$1" drive sum
    drive="$(kobo_drive)"
    if [[ -z "$drive" ]]; then
        echo "error: no Kobo drive on $KOBO_PC. In Nickel, tap Connect on the Kobo." >&2
        return 1
    fi
    sum="$(sha256sum "$pkg" | cut -d' ' -f1)"
    scp -q "$pkg" "$KOBO_PC:$drive:/.kobo/KoboRoot.new"
    scp -q "$REPO_ROOT/scripts/kobo/windows/eject.ps1" "$KOBO_PC:kobo-eject.ps1"
    pc_powershell <<PS | grep -qx verified || { echo "error: copy to the USB drive failed" >&2; return 1; }
\$ErrorActionPreference = 'Stop'
\$new = '$drive:\\.kobo\\KoboRoot.new'
if ((Get-FileHash \$new -Algorithm SHA256).Hash -ne '$sum') { Remove-Item \$new; throw 'bad copy' }
Move-Item -Force \$new '$drive:\\.kobo\\KoboRoot.tgz'
'verified'
PS
    ssh -o BatchMode=yes "$KOBO_PC" \
        "powershell -NoProfile -ExecutionPolicy Bypass -File kobo-eject.ps1 -Drive $drive" 2>/dev/null |
        grep "^ejected" || { echo "error: could not eject $drive:. Eject it by hand." >&2; return 1; }
    echo "The Kobo now installs the package and restarts (about 40 seconds)."
}
