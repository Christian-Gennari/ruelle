#!/usr/bin/env bash
# Sign a KoboRoot.tgz for Ruelle's in-app update (Settings -> software update).
#
# Usage: kobo/release/sign-ota.sh <version> <KoboRoot.tgz> [private-key.pem]
#
# Prints the hex `ota_signature` for ruelle-site's release.json. ruelled only
# installs a package whose version, sha256 and size match this signature,
# verified with the ed25519 public key compiled into daemon/src/update.rs.
# The default key path is ~/.config/ruelle/ota-signing-ed25519.pem.
set -euo pipefail

if [ "$#" -lt 2 ]; then
  echo "usage: $0 <version> <KoboRoot.tgz> [private-key.pem]" >&2
  exit 2
fi
version="$1"
package="$2"
key="${3:-$HOME/.config/ruelle/ota-signing-ed25519.pem}"

if [[ ! "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "error: version must be x.y.z (got: $version)" >&2
  exit 2
fi
if [[ ! -f "$package" ]]; then
  echo "error: package not found: $package" >&2
  exit 1
fi
if [[ ! -f "$key" ]]; then
  echo "error: signing key not found: $key" >&2
  exit 1
fi

hex() {
  od -An -v -tx1 | tr -d ' \n' | tr 'A-F' 'a-f'
}

sha=$(sha256sum "$package" | cut -d' ' -f1)
size=$(stat -c %s "$package")
statement=$(mktemp)
sig=$(mktemp)
trap 'rm -f "$statement" "$sig"' EXIT
printf 'ruelle-ota-v1\n%s\n%s\n%s\n' "$version" "$sha" "$size" >"$statement"
openssl pkeyutl -sign -inkey "$key" -rawin -in "$statement" -out "$sig"

# Check the signature against the public key that ships in ruelled.
expected=$(grep -A1 'pub const OTA_PUBLIC_KEY_HEX' \
  "$(dirname "$0")/../../daemon/src/update.rs" | grep -o '"[0-9a-f]\{64\}"' | tr -d '"')
actual=$(openssl pkey -in "$key" -pubout -outform DER | tail -c 32 | hex)
if [ "$expected" != "$actual" ]; then
  echo "this key does not match OTA_PUBLIC_KEY_HEX in daemon/src/update.rs" >&2
  exit 1
fi

echo "version:       $version"
echo "sha256:        $sha"
echo "size_bytes:    $size"
echo "ota_signature: $(hex < "$sig")"
