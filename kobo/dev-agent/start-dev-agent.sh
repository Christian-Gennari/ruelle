#!/bin/sh
# Ruelle dev agent launcher. Runs only while /mnt/onboard/.ruelle-dev/enabled exists.
# Starts dropbear on port 2222: public keys only, no password login. It listens
# on every interface, so it answers as soon as Wi-Fi is up, in Nickel or Ruelle.
set -u

DEV_DIR="/mnt/onboard/.ruelle-dev"
RUN_DIR="/tmp/ruelle-dev"
LOG_FILE="/tmp/ruelle-dev-agent.log"

[ -f "$DEV_DIR/enabled" ] || exit 0

# The USB network runs only with Ruelle: Nickel needs the USB controller for
# storage. Delete .ruelle-dev/usbnet to turn the USB network off.
start_usbnet() {
  if [ -f "$DEV_DIR/usbnet" ] && [ -f /mnt/onboard/.adds/ruelle/enabled ] &&
    ! pidof nickel >/dev/null 2>&1 && mkdir "$RUN_DIR/usbnet.lock" 2>/dev/null; then
    (cd / && /bin/sh "$RUN_DIR/bin/usbnet.sh" watch </dev/null >>"$LOG_FILE" 2>&1
      rmdir "$RUN_DIR/usbnet.lock") &
  fi
}

if pidof dropbear >/dev/null 2>&1; then
  start_usbnet
  exit 0
fi

# Everything runs from tmpfs: an open file on /mnt/onboard blocks USB storage mode.
mkdir -p "$RUN_DIR/bin" "$RUN_DIR/auth" "$DEV_DIR/keys"
chmod 700 "$RUN_DIR" "$RUN_DIR/auth"
cp -f "$DEV_DIR"/bin/* "$RUN_DIR/bin/"
chmod 755 "$RUN_DIR/bin" "$RUN_DIR"/bin/*
for name in dropbear dropbearkey scp; do
  ln -sf dropbearmulti "$RUN_DIR/bin/$name"
done
# FAT has no file modes, and dropbear refuses a key file when others can write
# the file or a folder above it (build-dropbear.sh exempts /tmp itself).
cp -f "$DEV_DIR/authorized_keys" "$RUN_DIR/auth/authorized_keys"
chmod 600 "$RUN_DIR/auth/authorized_keys"

# Keep one host key across restarts. Generate it in tmpfs, then copy it.
KEY_NAME="dropbear_ed25519_host_key"
if [ ! -s "$DEV_DIR/keys/$KEY_NAME" ]; then
  "$RUN_DIR/bin/dropbearkey" -t ed25519 -f "$RUN_DIR/$KEY_NAME" >>"$LOG_FILE" 2>&1
  cp -f "$RUN_DIR/$KEY_NAME" "$DEV_DIR/keys/$KEY_NAME"
  sync
else
  cp -f "$DEV_DIR/keys/$KEY_NAME" "$RUN_DIR/$KEY_NAME"
fi
chmod 600 "$RUN_DIR/$KEY_NAME"

cd /
"$RUN_DIR/bin/dropbear" -E -p 2222 -K 30 -D "$RUN_DIR/auth" -r "$RUN_DIR/$KEY_NAME" \
  -P "$RUN_DIR/dropbear.pid" </dev/null >>"$LOG_FILE" 2>&1
echo "$(date) dropbear start status $?" >>"$LOG_FILE"
start_usbnet
