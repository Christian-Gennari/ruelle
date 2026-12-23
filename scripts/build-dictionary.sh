#!/usr/bin/env bash
# Builds the English dictionary that ships with Ruelle:
#   out/dictionary/en.dict.sqlite
#
# Downloads the pinned Open English WordNet release once, then adds Ruelle's
# own entries for function words and old forms. Does nothing when the
# dictionary is newer than its sources.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_DIR="$ROOT_DIR/out/dictionary"
RELEASE="english-wordnet-2026-json.zip"
URL="https://github.com/globalwordnet/english-wordnet/releases/download/2026-edition/$RELEASE"
SHA256="126d271824ccfb57a991bbdfdf4d73b2662bda54b461a010b1aed83eb2a04597"
EXTRA="$ROOT_DIR/kobo/dictionary/en-extra.tsv"
BUILDER="$ROOT_DIR/scripts/build-en-dict.py"
DICT="$OUT_DIR/en.dict.sqlite"

mkdir -p "$OUT_DIR"
if ! echo "$SHA256  $OUT_DIR/$RELEASE" | sha256sum -c --status 2>/dev/null; then
  curl -sSfL "$URL" -o "$OUT_DIR/$RELEASE.part"
  echo "$SHA256  $OUT_DIR/$RELEASE.part" | sha256sum -c --quiet
  mv -f "$OUT_DIR/$RELEASE.part" "$OUT_DIR/$RELEASE"
fi

if [[ "$DICT" -nt "$EXTRA" && "$DICT" -nt "$BUILDER" && "$DICT" -nt "${BASH_SOURCE[0]}" ]]; then
  echo "Dictionary is up to date: $DICT"
  exit 0
fi
python3 "$BUILDER" \
  --input "$EXTRA" --input "$OUT_DIR/$RELEASE" \
  --output "$DICT.new" \
  --name "Open English WordNet 2026" --license "CC-BY-4.0" >/dev/null
mv -f "$DICT.new" "$DICT"
echo "Built $DICT"
