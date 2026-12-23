#!/usr/bin/env bash
# Builds Ruelle for the Kobo, copies it over and starts it.
# Usage: deploy.sh [--no-build] [--usb]
#   --usb  install through the USB drive, also when SSH works
# Without SSH, it uses the USB drive by itself.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/lib.sh"

BUILD=1 USB=0
for arg in "$@"; do
    case "$arg" in
        --no-build) BUILD=0 ;;
        --usb) USB=1 ;;
        *) sed -n '2,5s/^# //p' "$0"; exit 2 ;;
    esac
done

if [[ "$BUILD" -eq 1 ]]; then
    run=("$REPO_ROOT/dev/run.sh")
    command -v lg >/dev/null && run=(lg run -- "${run[@]}")
    "${run[@]}" cargo build --release --target armv7-unknown-linux-musleabihf \
        -p ruelle-shell -p ruelled -p ruelle-hil-tool
    "$REPO_ROOT/dev/run.sh" scripts/build-dictionary.sh
fi

if [[ "$USB" -eq 1 ]] || ! find_kobo; then
    echo "Installing through the USB drive."
    "$REPO_ROOT/kobo/os-pkg/build-os-pkg.sh" "$REPO_ROOT/out/ruelle-os" >/dev/null
    install_over_usb "$REPO_ROOT/out/ruelle-os/KoboRoot.tgz"
    exit 0
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir "$STAGE/bin" "$STAGE/scripts"
cp "$REPO_ROOT"/target/armv7-unknown-linux-musleabihf/release/{ruelle-shell,ruelled,ruelle-hil-tool} "$STAGE/bin/"
cp "$REPO_ROOT"/kobo/os-pkg/scripts/*.sh "$STAGE/scripts/"
# The dictionary is large and rarely changes: send it only when it differs.
DICT="$REPO_ROOT/out/dictionary/en.dict.sqlite"
mkdir "$STAGE/share"
if [[ -f "$DICT" ]] && ! kobo_ssh "sha256sum /mnt/onboard/.adds/ruelle/share/en.dict.sqlite" 2>/dev/null |
    grep -q "^$(sha256sum "$DICT" | cut -d' ' -f1)"; then
    cp "$DICT" "$REPO_ROOT/kobo/dictionary/en.dict.LICENSE.txt" "$STAGE/share/"
fi
(cd "$STAGE" && find bin scripts share -type f -exec sha256sum {} + > SHA256SUMS)

# Unpack next to the live files and verify, so a lost connection breaks nothing.
tar -C "$STAGE" -czf - . | kobo_ssh 'set -e
    cd /mnt/onboard/.adds/ruelle
    rm -rf deploy.new; mkdir deploy.new
    tar xzf - -C deploy.new
    (cd deploy.new && sha256sum -c SHA256SUMS >/dev/null)
    mkdir -p bin scripts share
    mv -f deploy.new/bin/* bin/; mv -f deploy.new/scripts/* scripts/
    for f in deploy.new/share/*; do [ ! -f "$f" ] || mv -f "$f" share/; done
    rm -rf deploy.new; sync'
echo "Copied to $KOBO."
"$REPO_ROOT/scripts/kobo/kobo.sh" ruelle
