#!/bin/sh
# Ruelle Dev Agent launcher — runs ONLY when /mnt/onboard/.ruelle-dev/enabled exists.
# Starts key-only Dropbear SSH (no passwords) and optional USBNet / Tailscale.
set -eu

DEV_DIR="/mnt/onboard/.ruelle-dev"
LOG_FILE="/tmp/ruelle-dev-agent.log"

[ -f "$DEV_DIR/enabled" ] || exit 0
mkdir -p "$DEV_DIR/keys" /root/.ssh
chmod 700 /root/.ssh

if [ -f "$DEV_DIR/authorized_keys" ]; then
    cp "$DEV_DIR/authorized_keys" /root/.ssh/authorized_keys
    chmod 600 /root/.ssh/authorized_keys
fi

# Optional USBNet gadget (192.168.7.2/24) when marker file is present
if [ -f "$DEV_DIR/usbnet" ]; then
    modprobe g_ether 2>/dev/null || true
    ifconfig usb0 192.168.7.2 netmask 255.255.255.0 up 2>/dev/null || true
fi

# Optional Tailscale daemon if binary is placed in $DEV_DIR/bin/tailscaled
if [ -x "$DEV_DIR/bin/tailscaled" ] && ! pidof tailscaled >/dev/null 2>&1; then
    "$DEV_DIR/bin/tailscaled" --tun=userspace-networking --state="$DEV_DIR/tailscale.state" >>"$LOG_FILE" 2>&1 &
fi

# Start key-only Dropbear SSH on port 2222 (password auth & root password disabled: -s -g)
DROPBEAR_BIN=""
for cand in "$DEV_DIR/bin/dropbear" /usr/sbin/dropbear /usr/bin/dropbear /mnt/onboard/.adds/koreader/dropbear; do
    if [ -x "$cand" ]; then
        DROPBEAR_BIN="$cand"
        break
    fi
done

if [ -n "$DROPBEAR_BIN" ] && ! pidof dropbear >/dev/null 2>&1; then
    HOST_KEY="$DEV_DIR/keys/dropbear_ed25519_host_key"
    if [ ! -f "$HOST_KEY" ] && command -v dropbearkey >/dev/null 2>&1; then
        dropbearkey -t ed25519 -f "$HOST_KEY" >>"$LOG_FILE" 2>&1 || true
    fi
    "$DROPBEAR_BIN" -E -s -g -p 2222 -r "$HOST_KEY" >>"$LOG_FILE" 2>&1 &
    echo "$(date): ruelle-dev-agent started dropbear on :2222" >>"$LOG_FILE"
fi
