#!/usr/bin/env bash
# Builds a static ARMv7 dropbear (server, dropbearkey, scp) for the dev agent.
# Run inside the dev container: dev/run.sh kobo/dev-agent/build-dropbear.sh
# Password login is compiled out; only public keys can log in.
set -euo pipefail

VERSION="2026.95"
SHA256="931b8ed5e8f5493951af656bf0e52164e7cc49a073f8942fabb580472680ad36"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WORK="$REPO_ROOT/target/dropbear"
OUT="$WORK/dropbearmulti"
STAMP="$WORK/stamp"
WANT="$(sha256sum "${BASH_SOURCE[0]}" | cut -d' ' -f1)"

if [[ -f "$OUT" && "$(cat "$STAMP" 2>/dev/null || true)" == "$WANT" ]]; then
    echo "dropbear $VERSION already built: $OUT"
    exit 0
fi

mkdir -p "$WORK"
cd "$WORK"
TARBALL="dropbear-$VERSION.tar.bz2"
[[ -f "$TARBALL" ]] || curl -sSfL -o "$TARBALL" "https://matt.ucc.asn.au/dropbear/releases/$TARBALL"
echo "$SHA256  $TARBALL" | sha256sum -c -

rm -rf "dropbear-$VERSION"
tar -xjf "$TARBALL"
cd "dropbear-$VERSION"
# dropbear refuses a key file when any parent folder, up to /, is writable by
# others, and /tmp is. The launcher makes the key folder itself root-only (0700)
# and Kobo software runs as root, so only the parent walk is unwanted here.
grep -q '^static int checkfileperm(char \* filename) {' src/svr-authpubkey.c
sed -i '/^static int checkfileperm(char \* filename) {/a\	if (strcmp(filename, "/tmp") == 0) { return DROPBEAR_SUCCESS; }' src/svr-authpubkey.c
cat > localoptions.h <<'OPTS'
#define DROPBEAR_SVR_PASSWORD_AUTH 0
#define DROPBEAR_SVR_PAM_AUTH 0
#define DROPBEAR_SFTPSERVER 0
#define DO_MOTD 0
#define DEFAULT_ROOT_PATH "/tmp/ruelle-dev/bin:/usr/sbin:/usr/bin:/sbin:/bin"
#define DEFAULT_PATH "/tmp/ruelle-dev/bin:/usr/bin:/bin"
OPTS
./configure --host=armv7l-linux-musleabihf --enable-static \
    --disable-zlib --disable-lastlog --disable-utmp --disable-utmpx \
    --disable-wtmp --disable-wtmpx >configure.log 2>&1 || { tail -30 configure.log >&2; exit 1; }
make -j4 PROGRAMS="dropbear dropbearkey scp" MULTI=1 STATIC=1 >make.log 2>&1 || { tail -30 make.log >&2; exit 1; }
armv7l-linux-musleabihf-strip -o "$OUT" dropbearmulti
echo "$WANT" > "$STAMP"
ls -l "$OUT"
